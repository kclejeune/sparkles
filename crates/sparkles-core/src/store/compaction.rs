//! Compaction in the background, and the policy that decides when it is due.
//!
//! [`Store::compact_with`] builds a new generation from a snapshot without the writer
//! lock. Writes go on meanwhile. While a compaction runs, each commit also leaves its
//! changes in a tap (`WriterState::tap`), which the compaction drains and carries into
//! the new generation: the ids are translated into the new generation's, the changes are
//! applied to its delta, and each commit is written to its log under its own number. The
//! writer lock is held only for the last, short round of that catch-up and the switch of
//! `CURRENT`.
//!
//! [`CompactionPolicy`] says from [`CompactionMeasures`] whether a compaction is due. A
//! dataset's own settings ([`CompactionSettings`]) live in `compaction.json`. The server
//! runs the policy; the C13 spec has the design.

mod scheduler;
pub use scheduler::{AutoCompactionOptions, CompactionScheduler};

use super::link::{LINK_FILE, LinkFile, OVERLAY_FILE, Overlay, Segment};
use super::partial::{self, PartialMode};
use super::*;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, AtomicUsize};
use std::time::{Duration, Instant};

/// The file in a dataset directory that holds the dataset's own compaction settings.
pub const COMPACTION_FILE: &str = "compaction.json";

/// The file that marks a generation directory as a compaction's unfinished build.
const BUILDING_FILE: &str = "compacting";

/// Limit speculative replay under the writer lock. Larger queues drain unlocked.
/// The time allowance applies only to replay, not the durable publication itself.
const LAST_BYTES: usize = 4 << 10;
const WRITER_REPLAY: Duration = Duration::from_millis(2);
/// Catch-up rounds without the writer lock, at most.
const MAX_ROUNDS: usize = 16;
/// Builder temporary files per quad, for the free-space estimate.
const TEMP_BYTES_PER_QUAD: u64 = 32;

fn paced_bytes(meter: &crate::disk::WriteMeter, dir: &Path) -> u64 {
    meter
        .written()
        .max(super::directory_bytes(dir, &|_| false, true))
}

/// The disk a rebuild that writes `quads` quads needs at its peak, estimated from a
/// generation of `bytes` bytes that holds `generation_quads` quads: that generation scaled
/// to the quads written, plus the builder's temporary files (spec C13 §4.7).
pub(super) fn rebuild_disk_need(bytes: u64, generation_quads: u64, quads: u64) -> u64 {
    let base = generation_quads.max(1);
    let scaled = (bytes as f64 * quads as f64 / base as f64) as u64;
    scaled.saturating_add(quads.saturating_mul(TEMP_BYTES_PER_QUAD))
}
/// No timestamp yet.
const NONE: i64 = i64::MIN;

// ------------------------------------------------------------------- policy ------

/// When a dataset is compacted automatically. `0` turns off the size, idle and age
/// triggers it is the limit of.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionPolicy {
    pub enabled: bool,
    /// neither the relative trigger nor the idle trigger fires with a smaller delta (the
    /// age trigger does)
    pub min_delta_quads: u64,
    /// the relative trigger: `min_delta_quads + delta_ratio × base quads`
    pub delta_ratio: f64,
    /// the absolute trigger, whatever the base
    pub max_delta_quads: u64,
    /// the estimated memory of the delta and its new terms, in MiB
    pub max_delta_mb: u64,
    /// the write-ahead log of the current generation, in MiB
    pub max_wal_mb: u64,
    /// no commit for this long, with at least `min_delta_quads` in the delta
    pub idle_seconds: u64,
    /// the oldest commit not yet compacted is older than this
    pub max_age_seconds: u64,
    /// no automatic compaction starts sooner than this after the previous one ended
    pub min_interval_seconds: u64,
    /// whether a compaction may rewrite only the blocks the delta touches
    #[serde(default)]
    pub partial: PartialMode,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        CompactionPolicy {
            enabled: true,
            min_delta_quads: 10_000,
            delta_ratio: 0.05,
            max_delta_quads: 1_000_000,
            max_delta_mb: 512,
            max_wal_mb: 1024,
            idle_seconds: 300,
            max_age_seconds: 86_400,
            min_interval_seconds: 60,
            partial: PartialMode::Auto,
        }
    }
}

/// A dataset's own compaction settings: each one set overrides the server's.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompactionSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_delta_quads: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_delta_quads: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_delta_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wal_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_interval_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<PartialMode>,
}

/// The setting names, as JSON keys and `key=value` arguments.
pub const SETTING_NAMES: [&str; 10] = [
    "enabled",
    "minDeltaQuads",
    "deltaRatio",
    "maxDeltaQuads",
    "maxDeltaMb",
    "maxWalMb",
    "idleSeconds",
    "maxAgeSeconds",
    "minIntervalSeconds",
    "partial",
];

impl CompactionSettings {
    pub fn is_empty(&self) -> bool {
        *self == CompactionSettings::default()
    }

    /// Settings from a JSON object of setting names (a `format` member is ignored).
    pub fn from_json(v: &serde_json::Value) -> Result<CompactionSettings> {
        let mut v = v.clone();
        let Some(o) = v.as_object_mut() else {
            return Err(Error::invalid(
                "compaction settings must be a JSON object of settings",
            ));
        };
        o.remove("format");
        let s: CompactionSettings = serde_json::from_value(v).map_err(|e| {
            Error::invalid(format!(
                "compaction settings: {e} (the settings are {})",
                SETTING_NAMES.join(", ")
            ))
        })?;
        s.validate()?;
        Ok(s)
    }

    /// Set one setting from `key=value` text (`sparkles compaction --set`). A value
    /// that is not valid leaves the settings as they were.
    pub fn set(&mut self, key: &str, value: &str) -> Result<()> {
        let mut next = self.clone();
        next.set_unchecked(key, value)?;
        next.validate()?;
        *self = next;
        Ok(())
    }

    fn set_unchecked(&mut self, key: &str, value: &str) -> Result<()> {
        let n = || {
            value.trim().replace('_', "").parse::<u64>().map_err(|_| {
                Error::invalid(format!("{key}: expected a whole number, not {value:?}"))
            })
        };
        match key {
            "enabled" => {
                self.enabled = Some(match value.trim() {
                    "true" | "on" | "yes" | "1" => true,
                    "false" | "off" | "no" | "0" => false,
                    _ => {
                        return Err(Error::invalid(format!(
                            "enabled: expected true or false, not {value:?}"
                        )));
                    }
                })
            }
            "minDeltaQuads" => self.min_delta_quads = Some(n()?),
            "deltaRatio" => {
                self.delta_ratio = Some(value.trim().parse::<f64>().map_err(|_| {
                    Error::invalid(format!("deltaRatio: expected a number, not {value:?}"))
                })?)
            }
            "maxDeltaQuads" => self.max_delta_quads = Some(n()?),
            "maxDeltaMb" => self.max_delta_mb = Some(n()?),
            "maxWalMb" => self.max_wal_mb = Some(n()?),
            "idleSeconds" => self.idle_seconds = Some(n()?),
            "maxAgeSeconds" => self.max_age_seconds = Some(n()?),
            "minIntervalSeconds" => self.min_interval_seconds = Some(n()?),
            "partial" => {
                self.partial = Some(PartialMode::parse(value).ok_or_else(|| {
                    Error::invalid(format!(
                        "partial: expected auto, off or always, not {value:?}"
                    ))
                })?)
            }
            _ => {
                return Err(Error::invalid(format!(
                    "unknown compaction setting {key:?} (the settings are {})",
                    SETTING_NAMES.join(", ")
                )));
            }
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(r) = self.delta_ratio
            && !(r.is_finite() && (0.0..=1000.0).contains(&r))
        {
            return Err(Error::invalid(format!(
                "deltaRatio must be a number from 0 to 1000, not {r}"
            )));
        }
        Ok(())
    }
}

impl CompactionPolicy {
    /// This policy with a dataset's own settings applied.
    pub fn with(&self, own: &CompactionSettings) -> CompactionPolicy {
        CompactionPolicy {
            enabled: own.enabled.unwrap_or(self.enabled),
            min_delta_quads: own.min_delta_quads.unwrap_or(self.min_delta_quads),
            delta_ratio: own.delta_ratio.unwrap_or(self.delta_ratio),
            max_delta_quads: own.max_delta_quads.unwrap_or(self.max_delta_quads),
            max_delta_mb: own.max_delta_mb.unwrap_or(self.max_delta_mb),
            max_wal_mb: own.max_wal_mb.unwrap_or(self.max_wal_mb),
            idle_seconds: own.idle_seconds.unwrap_or(self.idle_seconds),
            max_age_seconds: own.max_age_seconds.unwrap_or(self.max_age_seconds),
            min_interval_seconds: own
                .min_interval_seconds
                .unwrap_or(self.min_interval_seconds),
            partial: own.partial.unwrap_or(self.partial),
        }
    }

    /// The upper bound on the relative trigger for a base of `base_quads`
    /// (capped by the absolute trigger).
    pub fn threshold(&self, base_quads: u64) -> u64 {
        let rel = self
            .min_delta_quads
            .saturating_add((self.delta_ratio * base_quads as f64) as u64)
            .max(1);
        match self.max_delta_quads {
            0 => rel,
            max => rel.min(max),
        }
    }

    /// Count deletions twice and allow for one more scheduler tick of writes.
    /// The estimate uses net delta growth since the first pending commit, only
    /// for a stream of commits still active in the last second. A single large
    /// transaction or a missing clock is not evidence of sustained pressure.
    /// Each adjustment can consume at most half the room above the floor.
    pub fn effective_threshold(&self, m: &CompactionMeasures) -> u64 {
        let ceiling = self.threshold(m.base_quads);
        let room = ceiling.saturating_sub(self.min_delta_quads.max(1));
        let deletes = m.delta_deletes.min(m.delta_quads).min(room / 2);
        let growth = match (m.oldest_change_ms, m.idle_ms) {
            (Some(age), Some(idle)) if idle < 1000 && m.head.saturating_sub(m.base_seq) >= 2 => {
                (u128::from(m.delta_quads) * 1000 / u128::from(age.max(1000))) as u64
            }
            _ => 0,
        };
        ceiling - deletes - growth.min((room - deletes) / 2)
    }

    /// Whether a compaction is due, and why (the first trigger that fires). It does not
    /// look at `enabled`.
    pub fn verdict(&self, m: &CompactionMeasures) -> Option<Trigger> {
        let delta = m.delta_quads;
        let pending = delta > 0 || m.head > m.base_seq;
        if !pending {
            return None;
        }
        let t = |kind, detail: String| Some(Trigger { kind, detail });
        if self.max_delta_quads > 0 && delta >= self.max_delta_quads {
            return t(
                TriggerKind::MaxDelta,
                format!(
                    "delta of {delta} quads reached maxDeltaQuads {}",
                    self.max_delta_quads
                ),
            );
        }
        let threshold = self.effective_threshold(m);
        if delta >= threshold {
            return t(
                TriggerKind::Ratio,
                format!(
                    "delta of {delta} quads reached {threshold} ({} deletes, {} base quads, ceiling {})",
                    m.delta_deletes,
                    m.base_quads,
                    self.threshold(m.base_quads)
                ),
            );
        }
        if self.max_delta_mb > 0 && m.delta_bytes >> 20 >= self.max_delta_mb {
            return t(
                TriggerKind::DeltaBytes,
                format!(
                    "delta of about {} reached maxDeltaMb {}",
                    crate::error::human_bytes(m.delta_bytes),
                    self.max_delta_mb
                ),
            );
        }
        if self.max_wal_mb > 0 && m.wal_bytes >> 20 >= self.max_wal_mb {
            return t(
                TriggerKind::WalBytes,
                format!(
                    "write-ahead log of {} reached maxWalMb {}",
                    crate::error::human_bytes(m.wal_bytes),
                    self.max_wal_mb
                ),
            );
        }
        let floor = delta >= self.min_delta_quads.max(1);
        if self.idle_seconds > 0
            && floor
            && m.idle_ms.is_some_and(|i| i / 1000 >= self.idle_seconds)
        {
            return t(
                TriggerKind::Idle,
                format!(
                    "no commit for {} s, with a delta of {delta} quads",
                    m.idle_ms.unwrap_or(0) / 1000
                ),
            );
        }
        if self.max_age_seconds > 0
            && m.head > m.base_seq
            && m.oldest_change_ms
                .is_some_and(|a| a / 1000 >= self.max_age_seconds)
        {
            return t(
                TriggerKind::Age,
                format!(
                    "the oldest change not compacted is {} s old",
                    m.oldest_change_ms.unwrap_or(0) / 1000
                ),
            );
        }
        None
    }
}

/// What made a compaction due.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Trigger {
    pub kind: TriggerKind,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TriggerKind {
    MaxDelta,
    Ratio,
    DeltaBytes,
    WalBytes,
    Idle,
    Age,
}

impl TriggerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TriggerKind::MaxDelta => "max-delta",
            TriggerKind::Ratio => "ratio",
            TriggerKind::DeltaBytes => "delta-bytes",
            TriggerKind::WalBytes => "wal-bytes",
            TriggerKind::Idle => "idle",
            TriggerKind::Age => "age",
        }
    }
}

/// What the policy looks at, measured without the writer lock.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionMeasures {
    /// the current generation
    pub generation: String,
    /// the commit its base index holds
    pub base_seq: u64,
    pub head: u64,
    pub base_quads: u64,
    /// inserted plus deleted quads in the delta
    pub delta_quads: u64,
    pub delta_inserts: u64,
    pub delta_deletes: u64,
    /// estimated memory of the delta and the terms it added
    pub delta_bytes: u64,
    /// bytes of the current generation's write-ahead log (0 in memory)
    pub wal_bytes: u64,
    /// milliseconds since the last commit (`None`: not known)
    pub idle_ms: Option<u64>,
    /// age of the oldest commit not yet compacted, in milliseconds
    pub oldest_change_ms: Option<u64>,
    /// a compaction of the store is running
    pub compacting: bool,
}

/// Why a due compaction should wait, as far as the store can tell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Blocker {
    /// `running`, `bulk-load`, `backup`, `history`, `disk` or `quota`
    pub reason: &'static str,
    pub detail: String,
}

// -------------------------------------------------------------- tracking ------

/// A commit's changes, kept for a compaction that runs while it is made.
pub(crate) struct TapCommit {
    pub info: CommitInfo,
    /// the blank-node counter after the commit
    pub next_bnode: u64,
    pub changes: Vec<(u8, [Id; 4])>,
    pub configuration: crate::history::ConfigurationBinding,
}

/// A run owns its tap through an identity token. Cancellation can disable it
/// without waiting for a transaction that retained the writer mutex.
pub(crate) struct Tap {
    pub active: Arc<AtomicBool>,
    pub commits: Vec<TapCommit>,
    pub queued_bytes: usize,
}

impl Tap {
    pub fn push(&mut self, commit: TapCommit) {
        // Charge even empty commits for their seal. Include a possible binding
        // record so the estimate is conservative for every log version.
        let bytes = commit
            .changes
            .len()
            .saturating_add(2)
            .saturating_mul(WAL_REC);
        self.queued_bytes = self.queued_bytes.saturating_add(bytes);
        self.commits.push(commit);
    }

    fn drain(&mut self) -> (Vec<TapCommit>, usize) {
        (
            std::mem::take(&mut self.commits),
            std::mem::take(&mut self.queued_bytes),
        )
    }
}

/// What the store tracks for the compaction policy, readable without the writer lock.
pub(crate) struct Track {
    /// the commit the current generation's base holds
    base_seq: AtomicU64,
    /// when the oldest commit not yet compacted was made (`NONE`: no such commit)
    oldest_change_ms: AtomicI64,
    /// when the last commit was made (`NONE`: not known)
    last_commit_ms: AtomicI64,
    /// how many bulk commits are rebuilding the generation (see [`Rebuilding`])
    pub rebuilding: AtomicUsize,
    /// a compaction is running
    pub running: AtomicBool,
    // A one-shot test estimate follows this store onto its build pool.
    #[cfg(test)]
    node_set_estimate: AtomicU64,
    /// the generation number a background compaction builds (0: none)
    pub reserved: AtomicU32,
    /// Only the embedded scheduler holds a strong registration.
    scheduler: Mutex<std::sync::Weak<()>>,
    /// the dataset's own settings
    pub settings: Mutex<CompactionSettings>,
    /// the published rebuilds since the store was opened
    pub rebuilds: RebuildStats,
}

impl Track {
    pub fn new(base_seq: u64, oldest: Option<i64>, last: Option<i64>) -> Track {
        Track {
            base_seq: AtomicU64::new(base_seq),
            oldest_change_ms: AtomicI64::new(oldest.unwrap_or(NONE)),
            last_commit_ms: AtomicI64::new(last.unwrap_or(NONE)),
            rebuilding: AtomicUsize::new(0),
            running: AtomicBool::new(false),
            #[cfg(test)]
            node_set_estimate: AtomicU64::new(0),
            reserved: AtomicU32::new(0),
            scheduler: Mutex::default(),
            settings: Mutex::new(CompactionSettings::default()),
            rebuilds: RebuildStats::default(),
        }
    }

    /// A commit was published to the delta at `ts`.
    pub fn committed(&self, ts: i64) {
        self.last_commit_ms.store(ts, Ordering::Relaxed);
        let _ =
            self.oldest_change_ms
                .compare_exchange(NONE, ts, Ordering::Relaxed, Ordering::Relaxed);
    }

    /// A new generation holds commit `base_seq`; `oldest` is the first commit after it,
    /// if there is one.
    pub fn rebased(&self, base_seq: u64, oldest: Option<i64>) {
        self.base_seq.store(base_seq, Ordering::Relaxed);
        self.oldest_change_ms
            .store(oldest.unwrap_or(NONE), Ordering::Relaxed);
    }

    /// A bulk commit was made at `ts` (its generation holds it), after a rebuild of
    /// `took`.
    pub fn bulk_committed(&self, base_seq: u64, ts: i64, took: Duration) {
        self.last_commit_ms.store(ts, Ordering::Relaxed);
        self.rebased(base_seq, None);
        self.rebuilds.record(RebuildReason::Bulk, took);
    }
}

/// Upper bounds, in seconds, of the rebuild duration histogram, without `+Inf`.
pub const REBUILD_BUCKETS: [f64; 13] = [
    0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 300.0, 900.0, 1800.0, 3600.0,
];

/// What made a new generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RebuildReason {
    /// a compaction, background or not
    Compact,
    /// a bulk commit, which writes its data into a new generation
    Bulk,
}

impl RebuildReason {
    pub const ALL: [RebuildReason; 2] = [RebuildReason::Compact, RebuildReason::Bulk];

    pub fn as_str(self) -> &'static str {
        match self {
            RebuildReason::Compact => "compact",
            RebuildReason::Bulk => "bulk",
        }
    }
}

/// The published rebuilds of one reason since the store was opened, by duration.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RebuildHistogram {
    /// rebuilds per bucket of [`REBUILD_BUCKETS`], not cumulative; the last is `+Inf`
    pub buckets: [u64; REBUILD_BUCKETS.len() + 1],
    pub sum_seconds: f64,
}

impl RebuildHistogram {
    pub fn count(&self) -> u64 {
        self.buckets.iter().sum()
    }
}

#[derive(Default)]
pub(crate) struct RebuildCounter {
    buckets: [AtomicU64; REBUILD_BUCKETS.len() + 1],
    sum_micros: AtomicU64,
}

/// Rebuild counts and durations per [`RebuildReason`], kept in memory.
#[derive(Default)]
pub(crate) struct RebuildStats([RebuildCounter; 2]);

impl RebuildStats {
    pub fn record(&self, reason: RebuildReason, d: Duration) {
        let c = &self.0[reason as usize];
        let s = d.as_secs_f64();
        let i = REBUILD_BUCKETS
            .iter()
            .position(|b| s <= *b)
            .unwrap_or(REBUILD_BUCKETS.len());
        c.buckets[i].fetch_add(1, Ordering::Relaxed);
        c.sum_micros.fetch_add(
            u64::try_from(d.as_micros()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    pub fn get(&self, reason: RebuildReason) -> RebuildHistogram {
        let c = &self.0[reason as usize];
        RebuildHistogram {
            buckets: std::array::from_fn(|i| c.buckets[i].load(Ordering::Relaxed)),
            sum_seconds: c.sum_micros.load(Ordering::Relaxed) as f64 / 1e6,
        }
    }
}

/// Counts one bulk rebuild in `Track::rebuilding` while it lives. Rebuilds can overlap
/// (staged loads build outside the writer lock), so the bulk-load blocker stays active
/// until the last of them ends, however it ends.
pub(crate) struct Rebuilding<'a>(&'a AtomicUsize);

impl<'a> Rebuilding<'a> {
    pub(crate) fn start(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Rebuilding(count)
    }
}

impl Drop for Rebuilding<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

// --------------------------------------------------------------- compact ------

/// The fraction of a controlled compaction before its build merges the permutations, and
/// after. The parts of the build have the weights of a staged load's merge, and the
/// whole build ends at 0.75.
const MERGE_PERMUTATIONS: (f32, f32) = (0.19, 0.56);

/// Turns the messages of a compaction's build into fractions that never decrease.
struct BuildProgress {
    progress: crate::task::Progress,
    /// the last fraction, and when the merged rows were last reported
    last: Mutex<(f32, Option<Instant>)>,
}

impl BuildProgress {
    fn new(progress: crate::task::Progress) -> BuildProgress {
        BuildProgress {
            progress,
            last: Mutex::new((0.0, None)),
        }
    }

    /// The build starts the step that `message` names. A build without known steps, such
    /// as a partial one, keeps the fraction where it is.
    fn step(&self, message: &str) {
        let step = message.strip_prefix("streaming full compaction: ");
        let fraction = match step.unwrap_or_default() {
            s if s.starts_with("merging vocabulary") => 0.08,
            s if s.contains("merging permutations") => MERGE_PERMUTATIONS.0,
            s if s.starts_with("counting node sets") => MERGE_PERMUTATIONS.1,
            s if s.starts_with("writing predicate patterns") => 0.64,
            s if s.starts_with("writing reifier index") => 0.71,
            "complete" => 0.74,
            _ => 0.1,
        };
        let mut last = self.last.lock();
        last.0 = last.0.max(fraction);
        self.progress.report(last.0, message);
    }

    /// `done` of the `total` rows of all permutations are merged. A report within 200 ms
    /// of another one is dropped.
    fn merged(&self, done: u64, total: u64) {
        const EVERY: Duration = Duration::from_millis(200);
        let Some(mut last) = self.last.try_lock() else {
            return;
        };
        if last.1.is_some_and(|at| at.elapsed() < EVERY) {
            return;
        }
        let (from, to) = MERGE_PERMUTATIONS;
        let part = (done as f64 / total.max(1) as f64).min(1.0) as f32;
        *last = (last.0.max(from + part * (to - from)), Some(Instant::now()));
        let phase = "streaming full compaction: merging permutations";
        self.progress
            .report(last.0, &crate::task::counted(phase, done, total, "rows"));
    }
}

/// How [`Store::compact_with`] builds.
#[derive(Clone, Default)]
pub struct CompactOptions {
    /// Convert to the `partitioned` format. Only a partitioned base can share its
    /// immutable ranges.
    pub format6: bool,
    /// threads for the build (`None` uses the background CPU policy)
    pub threads: Option<usize>,
    /// lower the build threads' priority (Linux: nice 10)
    pub low_priority: bool,
    /// the average rate at which the build may write, in bytes per second
    pub io_bytes_per_sec: Option<u64>,
    /// stops the build ([`Error::Cancelled`]) when set
    pub cancel: Option<Arc<AtomicBool>>,
    pub progress: Option<crate::builder::MessageFn>,
    /// whether it may rewrite only the blocks the delta touches (`None`: the dataset's
    /// own setting, else [`PartialMode::Auto`])
    pub partial: Option<PartialMode>,
    /// force full compaction through the reference bulk-builder path instead of the
    /// streaming remapped path (for differential tests)
    #[cfg(any(test, feature = "failpoints"))]
    #[doc(hidden)]
    pub force_reference_full: bool,
    /// Binding working-set memory ceiling in bytes. Selects the admitted full builder.
    #[doc(hidden)]
    pub max_memory_bytes: Option<u64>,
    /// Hears the rows of the old permutations that a streaming full compaction has merged,
    /// and their total, once per block. The build threads call it at the same time.
    #[doc(hidden)]
    pub merged_rows: Option<Arc<dyn Fn(u64, u64) + Send + Sync>>,
}

impl CompactOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_format6(mut self, format6: bool) -> Self {
        self.format6 = format6;
        self
    }

    pub fn with_threads(mut self, threads: usize) -> Self {
        self.threads = Some(threads);
        self
    }

    pub fn with_low_priority(mut self, low_priority: bool) -> Self {
        self.low_priority = low_priority;
        self
    }

    pub fn with_partial(mut self, partial: PartialMode) -> Self {
        self.partial = Some(partial);
        self
    }

    pub fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    pub fn with_progress(mut self, progress: crate::builder::MessageFn) -> Self {
        self.progress = Some(progress);
        self
    }
}

/// What a compaction did.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactReport {
    /// the generation it published (the current one when abandoned)
    pub generation: String,
    pub quads: u64,
    /// the commit the new generation's base holds
    pub base_commit: u64,
    /// commits made during the build and carried into the new generation
    pub caught_up_commits: u64,
    /// why it published nothing (a bulk commit rebuilt the dataset meanwhile)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abandoned: Option<String>,
    /// `full`, or `partial` when it rewrote only the blocks the delta touched
    pub mode: String,
    /// why a compaction that could have been partial rebuilt everything
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_reason: Option<String>,
    /// blocks of the old permutations that a partial compaction rewrote, and those it
    /// copied as they were
    pub blocks_rewritten: u64,
    pub blocks_copied: u64,
    /// how long the switch held the writer lock
    pub lock_ms: f64,
    pub build_ms: f64,
    pub total_ms: f64,
}

/// The threads that run a compaction or one of its callbacks, with the dataset compacted.
/// Compactions are rare, so one shared list costs less than a thread-local one, whose
/// storage is scarce in the language bindings.
static ACTIVE_COMPACTIONS: parking_lot::Mutex<Vec<(std::thread::ThreadId, uuid::Uuid)>> =
    parking_lot::Mutex::new(Vec::new());

/// RAII registration of an active compaction on the current thread so same-thread or
/// worker-thread callbacks (including Rayon build workers) cannot self-deadlock by
/// force-deleting the branch being compacted.
struct ActiveCompactionGuard(std::thread::ThreadId, uuid::Uuid);

impl ActiveCompactionGuard {
    fn enter(id: uuid::Uuid) -> Self {
        let thread = std::thread::current().id();
        ACTIVE_COMPACTIONS.lock().push((thread, id));
        Self(thread, id)
    }
}

impl Drop for ActiveCompactionGuard {
    fn drop(&mut self) {
        let mut active = ACTIVE_COMPACTIONS.lock();
        if let Some(pos) = active.iter().rposition(|a| *a == (self.0, self.1)) {
            active.remove(pos);
        }
    }
}

/// Whether the current thread is actively executing a compaction on `store`.
pub(super) fn owns_compaction(store: &Store) -> bool {
    let active = (std::thread::current().id(), store.dataset_id());
    ACTIVE_COMPACTIONS.lock().contains(&active)
}

/// Undoes what an unfinished compaction set up: the tap, the reserved number, the
/// quota's exclusion and the new generation's directory.
struct Run<'a> {
    store: &'a Store,
    _caller_guard: ActiveCompactionGuard,
    dir: Option<PathBuf>,
    published: bool,
    started: bool,
    active: Arc<AtomicBool>,
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        let s = self.store;
        if !self.published && self.started {
            self.active.store(false, Ordering::Release);
            s.request_writer_cleanup();
            s.failpoint("compact-unpublished-cleanup");
            if let Some(dir) = &self.dir {
                let _ = std::fs::remove_dir_all(dir);
            }
            s.release_link_if_rebuilt();
        }
        s.compaction.reserved.store(0, Ordering::Relaxed);
        if self.dir.is_some() {
            s.quota.exclude(s.dataset_id(), None);
        }
        s.compaction.running.store(false, Ordering::Release);
    }
}

/// The `commit.json` of a compaction's generation from when it is written until
/// `CURRENT` switches to the generation, under the writer lock throughout. When the
/// compaction stops before the switch, the guard unlinks the record and syncs its
/// directory before releasing the lock. If either step fails, the writer must durably
/// retire the directory before another generation can publish.
struct UnswitchedRecord<'a> {
    writer: &'a mut WriterState,
    dir: Option<PathBuf>,
}

impl Drop for UnswitchedRecord<'_> {
    fn drop(&mut self) {
        let Some(dir) = self.dir.take() else {
            return;
        };
        let removed = match std::fs::remove_file(dir.join("commit.json")) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::from(e)),
        }
        .and_then(|()| sync_dir(&dir));
        if let Err(e) = removed {
            tracing::warn!(
                target: "sparkles::store",
                "compaction cleanup in {} was not durable: {e}", dir.display()
            );
            self.writer.pending_compaction_cleanup = Some(dir);
        }
    }
}

impl WriterState {
    /// Retire a failed build before its name can be reused or CURRENT can advance.
    /// Run's off-lock cleanup may already have unlinked the directory. Even then,
    /// sync its parent before forgetting the failure.
    pub(super) fn settle_compaction_cleanup(&mut self, root: &Path) -> Result<()> {
        if let Some(dir) = &self.pending_compaction_cleanup {
            match std::fs::symlink_metadata(dir) {
                Ok(_) => {
                    if let Some(retired) = crate::history::retire_generation(root, dir)? {
                        // The rename is durable. Open finishes any remaining deletion.
                        let _ = std::fs::remove_dir_all(retired);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => sync_dir(root)?,
                Err(e) => return Err(e.into()),
            }
            self.pending_compaction_cleanup = None;
        }
        Ok(())
    }
}

/// The commits made during a build, carried into the new generation.
struct CatchUp {
    gen_: Arc<Generation>,
    cache: Arc<BlockCache>,
    delta: Delta,
    wal: Option<BufWriter<File>>,
    wal_len: u64,
    index: wal::WalIndex,
    /// old ids to new ones
    ids: rustc_hash::FxHashMap<u64, Id>,
    last: u64,
    commits: u64,
    next_bnode: u64,
    /// the timestamp of the first commit carried over
    oldest_ms: Option<i64>,
}

struct RelinkSource {
    segment: Segment,
    generation: Arc<Generation>,
    _lease: LeaseGuard,
}

impl CatchUp {
    fn translate(&mut self, id: Id, view: &Snapshot) -> Result<Id> {
        if !matches!(id.tag(), Tag::Vocab | Tag::Delta) {
            return Ok(id);
        }
        if let Some(&n) = self.ids.get(&id.0) {
            return Ok(n);
        }
        let key = view
            .key(id)
            .ok_or_else(|| Error::Corrupt(format!("compaction: dangling id {id:?}")))?;
        let n = self.gen_.intern_key(&key)?;
        self.ids.insert(id.0, n);
        Ok(n)
    }

    /// Carry `batch` (in commit order) over; `view` is a snapshot of the old generation
    /// that knows every term the batch names.
    fn apply(&mut self, batch: &[TapCommit], view: &Snapshot, o: &CompactOptions) -> Result<()> {
        for c in batch {
            if o.cancel
                .as_ref()
                .is_some_and(|cancel| cancel.load(Ordering::Relaxed))
            {
                return Err(Error::Cancelled);
            }
            if c.info.seq != self.last + 1 {
                return Err(Error::Corrupt(format!(
                    "compaction: commit {} follows commit {}",
                    c.info.seq, self.last
                )));
            }
            // the commit's operations in the new generation's ids, applied to its delta
            let mut translated = Vec::with_capacity(c.changes.len());
            for (i, (op, q)) in c.changes.iter().enumerate() {
                if i % 1024 == 0
                    && o.cancel
                        .as_ref()
                        .is_some_and(|cancel| cancel.load(Ordering::Relaxed))
                {
                    return Err(Error::Cancelled);
                }
                let n = [
                    self.translate(q[0], view)?,
                    self.translate(q[1], view)?,
                    self.translate(q[2], view)?,
                    self.translate(q[3], view)?,
                ];
                let in_base = self
                    .gen_
                    .perm(Perm::Spo)
                    .contains(&self.cache, &Perm::Spo.to_key(&n))?;
                apply(&self.gen_, &mut self.delta, &n, *op == WAL_INSERT, in_base);
                translated.push((*op, n));
            }
            // WAL_FLAG_ANNOTATED is not carried: the commits copied here were durable,
            // annotation included, before the compaction took the writer lock. Nothing
            // before a copied commit is unfenced either.
            let data = wal::encode_txn(
                &translated,
                c.configuration,
                c.next_bnode,
                wal::Seal::of(&c.info, 0, 0),
            )?;
            if let Some(w) = self.wal.as_mut() {
                w.write_all(&data)?;
                self.wal_len += data.len() as u64;
                self.index.note(wal::WalPoint {
                    seq: c.info.seq,
                    offset: self.wal_len,
                });
            }
            self.last = c.info.seq;
            self.commits += 1;
            self.next_bnode = self.next_bnode.max(c.next_bnode);
            self.oldest_ms.get_or_insert(c.info.timestamp_ms);
        }
        Ok(())
    }

    /// Make the carried commits and their new terms durable, the terms on the store
    /// writer's vocabulary-sync `worker` while the log syncs.
    fn sync(&mut self, worker: &mut crate::vocab::LazySync) -> Result<()> {
        match self.wal.as_mut() {
            Some(w) => {
                w.flush()?;
                if self.gen_.dvocab.needs_sync() {
                    self.gen_.dvocab.flush()?;
                }
                sync_commit_reused(w.get_ref(), &self.gen_.dvocab, worker, u64::MAX)
            }
            None => Ok(()),
        }
    }
}

/// How a compaction wrote the new generation.
enum How {
    /// in full, and why not partially
    Full(String),
    Partial {
        rewritten: u64,
        copied: u64,
    },
    Relink,
}

impl How {
    fn mode(&self) -> &'static str {
        match self {
            How::Full(_) => "full",
            How::Partial { .. } => "partial",
            How::Relink => "relink",
        }
    }
    fn full_reason(&self) -> Option<String> {
        match self {
            How::Full(why) => Some(why.clone()),
            How::Partial { .. } | How::Relink => None,
        }
    }
    fn rewritten(&self) -> u64 {
        match self {
            How::Full(_) | How::Relink => 0,
            How::Partial { rewritten, .. } => *rewritten,
        }
    }
    fn copied(&self) -> u64 {
        match self {
            How::Full(_) | How::Relink => 0,
            How::Partial { copied, .. } => *copied,
        }
    }
}

/// Lower the calling thread's CPU priority (a build thread of a background compaction).
fn lower_priority() {
    #[cfg(target_os = "linux")]
    {
        // On Linux a thread ID here sets the niceness of that thread alone. A failure is
        // ignored, since the build then only runs at its normal priority.
        let _ = rustix::process::setpriority_process(Some(rustix::thread::gettid()), 10);
    }
}

impl Store {
    /// Move a persistent linked branch onto main's current immutable index, while
    /// preserving its state, identity, commits and historical pins. This explicit
    /// operation shares index files and stores only a translated sparse base overlay;
    /// ordinary compaction continues to build an independent index. Concurrent writes
    /// are caught up before publication, as in [`compact_with`](Self::compact_with).
    pub fn relink_branch(&self, name: &str, o: &CompactOptions) -> Result<CompactReport> {
        self.owned_set()?;
        if name == crate::branch::MAIN || self.root.is_none() {
            return Err(Error::Unsupported(
                "relinking requires a persistent linked branch".into(),
            ));
        }
        let target = self.branch(name)?;
        if target.snapshot().generation.linked().is_none() {
            return Err(Error::Unsupported(
                "the branch already owns its index".into(),
            ));
        }
        let source = {
            let _w = self.lock_writer(&crate::guard::WriteOptions {
                cancel: o.cancel.clone(),
                ..Default::default()
            })?;
            let snapshot = self.snapshot();
            let generation = snapshot.generation.clone();
            let dir = generation.dir.as_ref().ok_or_else(|| {
                Error::Unsupported("relinking requires a persistent upstream".into())
            })?;
            let (_, base, _) = commit::read_gen_commit(dir)?
                .ok_or_else(|| Error::Corrupt("upstream generation lacks a base commit".into()))?;
            let number = commit::generation_number(&generation.name);
            let history = self
                .history
                .as_ref()
                .expect("a persistent store has history");
            let id = history.lock().lease_for(number, "relink", true);
            let collector = self.collector();
            RelinkSource {
                segment: Segment {
                    branch_id: self.dataset_id(),
                    generation: generation.name.clone(),
                    path: generation.name.clone(),
                    base_seq: base.seq,
                    end_seq: base.seq,
                    wal_end: 0,
                    dvocab_len: 0,
                },
                generation,
                _lease: LeaseGuard {
                    generation: number,
                    label: "relink".into(),
                    release: Some(Box::new(move || {
                        if let Some(c) = collector {
                            c.release(id);
                        }
                    })),
                },
            }
        };
        target.compact_inner(o, Some((self, source)), None, false)
    }

    /// The dataset's own compaction settings (`compaction.json` of a persistent store).
    pub fn compaction_settings(&self) -> CompactionSettings {
        self.compaction.settings.lock().clone()
    }

    /// Replace the dataset's own compaction settings (`None` or empty: remove them, so
    /// that the server's apply). A persistent store keeps them in `compaction.json`.
    pub fn set_compaction_settings(&self, s: Option<CompactionSettings>) -> Result<()> {
        let s = s.unwrap_or_default();
        s.validate()?;
        let _fence = self.lock_branch_publish_fence()?;
        let mut cur = self.compaction.settings.lock();
        if let Some(root) = &self.root {
            let path = root.join(COMPACTION_FILE);
            if s.is_empty() {
                match std::fs::remove_file(&path) {
                    Ok(()) => sync_dir(root)?,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            } else {
                let mut v = serde_json::to_value(&s).expect("settings serialize");
                crate::formats::stamp_settings(COMPACTION_FILE, &mut v);
                let mut bytes = serde_json::to_vec_pretty(&v).expect("json serializes");
                bytes.push(b'\n');
                write_atomic(&path, &bytes)?;
            }
        }
        *cur = s;
        Ok(())
    }

    /// The rebuilds this store published since it was opened, with their durations:
    /// compactions and bulk commits. They are counted in memory only.
    pub fn rebuilds(&self, reason: RebuildReason) -> RebuildHistogram {
        self.compaction.rebuilds.get(reason)
    }

    /// What the compaction policy looks at, measured without the writer lock.
    pub fn compaction_measures(&self) -> CompactionMeasures {
        let snap = self.snapshot();
        let now = self.now_ms();
        let t = &self.compaction;
        let since = |ms: i64| (ms != NONE).then(|| now.saturating_sub(ms).max(0) as u64);
        // a linked branch counts its own changes, those since its starting commit, for
        // the delta-size triggers: the delta it inherited is not its to compact away
        let (inherited_inserts, inherited_deletes) = snap.generation.linked().map_or((0, 0), |l| {
            (l.base_delta.inserts() as u64, l.base_delta.deletes() as u64)
        });
        CompactionMeasures {
            generation: snap.generation.name.clone(),
            base_seq: t.base_seq.load(Ordering::Relaxed),
            head: snap.commit,
            base_quads: snap.generation.meta.quads,
            delta_quads: ((snap.delta.inserts() + snap.delta.deletes()) as u64)
                .saturating_sub(inherited_inserts + inherited_deletes),
            delta_inserts: (snap.delta.inserts() as u64).saturating_sub(inherited_inserts),
            delta_deletes: (snap.delta.deletes() as u64).saturating_sub(inherited_deletes),
            delta_bytes: delta_bytes(&snap.delta)
                + snap.generation.dvocab.with(|v| v.bytes()) as u64,
            wal_bytes: self.wal_bytes(),
            idle_ms: since(t.last_commit_ms.load(Ordering::Relaxed)),
            oldest_change_ms: since(t.oldest_change_ms.load(Ordering::Relaxed)),
            compacting: t.running.load(Ordering::Relaxed),
        }
    }

    /// Why a compaction should not start now, as far as the store can tell: one is
    /// running, a bulk commit is rebuilding, a backup leases the current generation, the
    /// retention window would lose a generation it covers, or (with `disk`) the file
    /// system lacks room for the new generation and the free-space reserve.
    pub fn compaction_blocker(&self, disk: bool) -> Option<Blocker> {
        let b = |reason, detail: String| Some(Blocker { reason, detail });
        if self.compaction.running.load(Ordering::Relaxed) {
            return b("running", "a compaction is running".into());
        }
        if self.compaction.rebuilding.load(Ordering::Acquire) > 0 {
            return b(
                "bulk-load",
                "a bulk commit is rebuilding the dataset".into(),
            );
        }
        let (Some(root), Some(hist)) = (&self.root, &self.history) else {
            return None;
        };
        let snap = self.snapshot();
        let current = commit::generation_number(&snap.generation.name);
        // the first rebuild of a linked branch adds a full index to the dataset
        if snap.generation.link.is_some()
            && let Some(limit) = self.quota.limit()
        {
            let projected = self.quota.used() + self.compaction_disk_need(&snap);
            if projected > limit {
                return b(
                    "quota",
                    format!(
                        "the branch's own index would take the dataset to about {}, over its quota of {}",
                        crate::error::human_bytes(projected),
                        crate::error::human_bytes(limit)
                    ),
                );
            }
        }
        {
            let h = hist.lock();
            if let Some(l) = h.leases.values().find(|l| l.generation == current) {
                return b(
                    "backup",
                    format!("{} is reading {}", l.label, snap.generation.name),
                );
            }
            if let Some(no) = self.window_would_drop(&h, current, snap.commit) {
                return b(
                    "history",
                    format!(
                        "the retention window would drop gen-{no:04}: it keeps at most {} generations{}",
                        self.opts.history_max_generations,
                        h.retention
                            .max_bytes
                            .map(|m| format!(" and {}", crate::error::human_bytes(m)))
                            .unwrap_or_default()
                    ),
                );
            }
        }
        if disk {
            let need = self.compaction_disk_need(&snap);
            let reserve = self.opts.min_free_disk_bytes.unwrap_or(0);
            if let Err(e) = crate::disk::check_reserve(root, reserve, need, true) {
                return b("disk", e.to_string());
            }
        }
        None
    }

    /// The disk a compaction of `snap` needs at its peak, estimated: the current base
    /// scaled to the quads it will hold, plus the builder's temporary files.
    fn compaction_disk_need(&self, snap: &Snapshot) -> u64 {
        rebuild_disk_need(
            snap.generation.rebuilt_bytes(),
            snap.generation.meta.quads,
            snap.len(),
        )
    }

    /// A generation that the retention window keeps now but would drop if the current
    /// generation were compacted at `head`, because of its generation or byte limit.
    fn window_would_drop(
        &self,
        h: &crate::history::HistoryState,
        current: u32,
        head: u64,
    ) -> Option<u32> {
        let r = h.retention;
        if r.keep_commits.is_none_or(|n| n == 0) && r.keep_age_ms.is_none() {
            return None;
        }
        let cat = self.catalog.lock();
        let ts = |s: u64| cat.get(s).map(|c| c.timestamp_ms);
        let now = self.now_ms();
        let max = self.opts.history_max_generations;
        let lost = |s: &crate::history::HistoryState, cur: u32| {
            let kept = s.needed(cur, head, now, &ts, max);
            let mut all = s.clone_for_simulation();
            all.retention.max_bytes = None;
            let wanted = all.needed(cur, head, now, &ts, usize::MAX);
            wanted
                .into_keys()
                .filter(|no| !kept.contains_key(no))
                .collect::<Vec<u32>>()
        };
        let before = lost(h, current);
        let mut after = h.clone_for_simulation();
        let next = current + 1;
        if let Some(g) = after.gens.get_mut(&current) {
            g.end = head;
            g.shared.take();
            g.bytes = dir_size(&g.dir);
            let base = CommitInfo {
                seq: head,
                ..g.base
            };
            let entry = crate::history::GenEntry {
                // No links are guaranteed before the build. A full fold or a
                // copy fallback can leave every old member in history alone.
                shared: std::sync::OnceLock::from(Vec::new()),
                name: format!("gen-{next:04}"),
                dir: g.dir.clone(),
                base,
                end: head,
                bytes: 0,
            };
            after.gens.insert(next, entry);
        }
        lost(&after, next)
            .into_iter()
            .find(|no| !before.contains(no))
    }

    /// Compact: merge the base and the delta into a new generation, without stopping
    /// writes. The build reads a snapshot without the writer lock. The commits made
    /// meanwhile are carried into the new generation, and the writer lock is held only
    /// for the last of them and the switch. The data and the head do not change.
    ///
    /// A bulk commit during the build makes the compaction moot: it publishes nothing
    /// and says why in [`CompactReport::abandoned`]. Only one compaction of a store runs
    /// at a time ([`Error::Conflict`] otherwise).
    pub fn compact_with(&self, o: &CompactOptions) -> Result<CompactReport> {
        self.compact_inner(o, None, None, false)
    }

    /// Report progress at the unlocked build, index preparation and replay
    /// boundaries. Only publication earns a completion event.
    pub fn compact_controlled(
        &self,
        options: &CompactOptions,
        ctl: &crate::task::Control,
    ) -> Result<CompactReport> {
        ctl.check()?;
        let mut opts = options.clone();
        opts.cancel = Some(ctl.cancel.flag());
        ctl.progress.report(0.0, "compacting");
        if ctl.progress.is_some() {
            let build = Arc::new(BuildProgress::new(ctl.progress.clone()));
            let steps = build.clone();
            opts.progress = Some(Arc::new(move |message| steps.step(message)));
            opts.merged_rows = Some(Arc::new(move |done, total| build.merged(done, total)));
        }
        ctl.check()?;
        let report = self.compact_inner(&opts, None, Some(ctl), false)?;
        if report.abandoned.is_none() {
            ctl.progress.report(1.0, "compacted");
        }
        Ok(report)
    }

    /// Rebuild one retained RDF state as a base-only generation. Reserve the
    /// number immediately below a new CURRENT, so the normal scanner, leases,
    /// retention and offline tools all use the existing generation format.
    pub fn rebase_snapshot(
        &self,
        name: &str,
        ctl: &crate::task::Control,
    ) -> Result<crate::history::NamedSnapshot> {
        use crate::history::{At, HistoryOptions};
        ctl.check()?;
        let (Some(root), Some(hist)) = (&self.root, &self.history) else {
            return Err(Error::HistoryUnsupported(
                "rebasing needs a persistent dataset".into(),
            ));
        };
        let pin = self
            .named_snapshot(name)
            .ok_or_else(|| Error::invalid("unknown snapshot"))?;
        let controls = HistoryOptions {
            cancel: Some(ctl.cancel.flag()),
            deadline: ctl.deadline,
        };
        let (snap, resolved) = self.snapshot_at(&At::Snapshot(name.to_owned()), &controls)?;
        let base = resolved.commit;
        if base.seq != pin.seq {
            return Err(Error::Conflict("snapshot changed before rebase".into()));
        }
        let next_bnode = {
            let w = self.lock_writer_writable(&crate::guard::WriteOptions {
                cancel: controls.cancel.clone(),
                deadline: ctl.deadline,
                ..Default::default()
            })?;
            let h = hist.lock();
            let current = commit::generation_number(&self.snapshot().generation.name);
            if let Some(owner) = h.owner(pin.seq, current, w.head.seq)
                && h.gens
                    .get(&owner)
                    .is_some_and(|g| g.base.seq == pin.seq && g.end == pin.seq)
                && (owner != current || w.head.seq == pin.seq)
            {
                return Ok(pin);
            }
            w.next_bnode
        };
        // Build before switching CURRENT. No published path names partial files.
        ctl.progress.report(0.05, "building snapshot");
        let (mut seen, total) = (0u64, snap.len().max(1));
        let stage = tempfile::Builder::new()
            .prefix(".rebase-")
            .tempdir_in(root)?;
        let dir = stage.path().join("base");
        self.build_from_snapshot(
            &dir,
            &snap,
            None,
            next_bnode,
            self.opts.min_free_disk_bytes,
            self.prefixes(),
            |_| {
                ctl.check()?;
                seen += 1;
                if seen.is_multiple_of(65_536) {
                    ctl.progress.report(
                        0.05 + 0.3 * (seen as f32 / total as f32),
                        &crate::task::counted("building snapshot", seen, total, "quads"),
                    );
                }
                Ok(true)
            },
            || ctl.progress.report(0.35, "indexing snapshot"),
            None,
        )?;
        drop(snap);
        ctl.check()?;
        ctl.progress.report(0.55, "compacting live data");
        let report = self.compact_inner(
            &CompactOptions {
                cancel: controls.cancel.clone(),
                ..Default::default()
            },
            None,
            Some(ctl),
            true,
        )?;
        if let Some(why) = report.abandoned {
            return Err(Error::Conflict(why));
        }
        let number = commit::generation_number(&report.generation) - 1;
        let generation = commit::generation_name(number);
        let dst = root.join(&generation);
        let activated = self.configuration_activated();
        let binding = if activated {
            let prep = crate::access::Preparation::new(ctl.clone(), 64 << 20)?;
            self.configuration_binding_at(pin.seq, &prep)?
        } else {
            crate::history::ConfigurationBinding::LegacyUnbound
        };
        write_synced(
            &dir.join("commit.json"),
            &commit::gen_commit_bytes_for(
                self.dataset_id(),
                "compaction",
                &base,
                activated,
                binding,
            ),
        )?;
        sync_dir(&dir)?;
        let bytes = dir_size(&dir);
        ctl.progress.report(0.95, "publishing snapshot");
        let w = self.lock_writer_writable(&crate::guard::WriteOptions {
            cancel: controls.cancel,
            deadline: ctl.deadline,
            ..Default::default()
        })?;
        let current = commit::generation_number(&self.snapshot().generation.name);
        let mut h = hist.lock();
        let Some(p) = h.pins.get(name) else {
            return Err(Error::Conflict("snapshot removed during rebase".into()));
        };
        if p.seq != pin.seq
            || p.created_ms != pin.created_ms
            || activated != self.configuration_activated()
            || current != number + 1
            || dst.try_exists()?
            || h.gens.contains_key(&number)
        {
            return Err(Error::Conflict(
                "snapshot or generation changed during rebase".into(),
            ));
        }
        if report.base_commit == pin.seq {
            // Compaction itself made the requested commit a base.
            return Ok(self.named(&h, name, p, current, w.head.seq));
        }
        let mut owners = h
            .pins
            .values()
            .filter(|p| p.seq != pin.seq)
            .filter_map(|p| h.owner(p.seq, current, w.head.seq))
            .filter(|o| *o != current)
            .collect::<BTreeSet<_>>();
        owners.insert(number);
        if owners.len() > self.opts.history_max_generations {
            return Err(Error::Conflict(
                "history-limit: rebase would retain too many generations".into(),
            ));
        }
        ctl.check()?;
        std::fs::rename(&dir, &dst)?;
        h.gens.insert(
            number,
            crate::history::GenEntry {
                shared: Default::default(),
                name: generation,
                dir: dst,
                base,
                end: pin.seq,
                bytes,
            },
        );
        // Only release the old owner's hold after the new directory is durable.
        sync_dir(root)?;
        let result = self.named(&h, name, &h.pins[name], current, w.head.seq);
        let retired = self.retire_locked(&mut h, current, w.head.seq);
        drop(h);
        drop(w);
        for d in retired {
            let _ = std::fs::remove_dir_all(d);
        }
        ctl.progress.report(1.0, "rebased snapshot");
        Ok(result)
    }

    fn compact_inner(
        &self,
        o: &CompactOptions,
        relink: Option<(&Store, RelinkSource)>,
        control: Option<&crate::task::Control>,
        reserve_pin: bool,
    ) -> Result<CompactReport> {
        let t0 = Instant::now();
        self.check_branch_writable()?;
        if self.compaction.running.swap(true, Ordering::Acquire) {
            return Err(Error::Conflict(
                "a compaction of this dataset is already running".into(),
            ));
        }
        let id = self.dataset_id();
        let mut run = Run {
            store: self,
            _caller_guard: ActiveCompactionGuard::enter(id),
            dir: None,
            published: false,
            started: false,
            active: Arc::new(AtomicBool::new(true)),
        };
        // Wrap the user's callbacks so invocations from Rayon build-pool workers or
        // helper threads also carry the active-compaction registration.
        let wrapped_opts = (o.progress.is_some() || o.merged_rows.is_some()).then(|| {
            let mut cloned = o.clone();
            if let Some(p) = cloned.progress.take() {
                cloned.progress = Some(Arc::new(move |msg: &str| {
                    let _guard = ActiveCompactionGuard::enter(id);
                    p(msg);
                }));
            }
            if let Some(f) = cloned.merged_rows.take() {
                cloned.merged_rows = Some(Arc::new(move |rows, total| {
                    let _guard = ActiveCompactionGuard::enter(id);
                    f(rows, total);
                }));
            }
            cloned
        });
        let o = wrapped_opts.as_ref().unwrap_or(o);
        let cancelled = || o.cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed));
        // start: the snapshot to build, with the tap on from its commit
        let (snap0, base, base_configuration, next_bnode, name, dir, tmp) = {
            let mut w = self.lock_writer_writable(&crate::guard::WriteOptions {
                cancel: o.cancel.clone(),
                deadline: control.and_then(|ctl| ctl.deadline),
                ..Default::default()
            })?;
            if w.poisoned {
                return Err(Error::Poisoned);
            }
            self.check_branch_writable()?;
            // the commits up to here are durable in the catalog, and the full-text index
            // at its position, before the old generation's log can go
            self.catalog.lock().sync()?;
            #[cfg(feature = "text")]
            if let Some(ti) = self.text.load_full() {
                // the writer lock is held with the group drained (X09 section 17.3), so
                // the index holds no commit above the published head. A leader that failed
                // between the apply and the publication can leave one durable commit
                // applied but unpublished, which is why a failed group is exempt.
                debug_assert!(
                    self.group.as_ref().is_some_and(|g| g.failed())
                        || ti.applied() <= self.current.load().commit
                );
                ti.checkpoint()?;
            }
            let snap = self.snapshot().asserted();
            // The base keeps the original data commit's admission, even when a
            // newer configuration was installed while that commit stayed Head.
            let base_configuration = if matches!(self.managed_state_shared().as_deref(),
                Some(crate::managed::ManagedState::Installed(i)) if i.configuration_history.is_some())
            {
                let control = o
                    .cancel
                    .as_ref()
                    .map_or_else(crate::task::Control::none, |flag| {
                        crate::task::Control::with_cancel(flag.clone())
                    });
                let preparation = crate::access::Preparation::new(control, 64 << 20)?;
                self.configuration_binding_at(w.head.seq, &preparation)?
            } else {
                crate::history::ConfigurationBinding::LegacyUnbound
            };
            let (dir, name, tmp) = match &self.root {
                Some(root) => {
                    w.settle_compaction_cleanup(root)?;
                    let cur = commit::generation_number(&snap.generation.name);
                    let n = cur
                        .max(self.compaction.reserved.load(Ordering::Relaxed))
                        .checked_add(if reserve_pin { 2 } else { 1 })
                        .ok_or_else(|| Error::invalid("generation number overflow"))?;
                    let name = format!("gen-{n:04}");
                    let dir = root.join(&name);
                    // Open may have failed to set aside a foreign generation.
                    // Claim the name before reserving it or arming Run's cleanup.
                    std::fs::create_dir(&dir)?;
                    run.dir = Some(dir.clone());
                    self.compaction.reserved.store(n, Ordering::Relaxed);
                    (dir, name, None)
                }
                None => {
                    let t = tempfile::Builder::new().prefix("sparkles-mem-").tempdir()?;
                    (t.path().to_path_buf(), "mem".to_string(), Some(t))
                }
            };
            w.tap = Some(Tap {
                active: run.active.clone(),
                queued_bytes: 0,
                commits: Vec::new(),
            });
            run.started = true;
            (
                snap,
                w.head,
                base_configuration,
                w.next_bnode,
                name,
                dir,
                tmp,
            )
        };
        let _volume = if relink.is_none() {
            Some(
                crate::disk::Reservation::new(
                    self.root.as_deref().unwrap_or(&dir),
                    self.opts.min_free_disk_bytes.unwrap_or(0),
                    self.compaction_disk_need(&snap0),
                )?
                .building(&dir),
            )
        } else {
            None
        };
        let partitioned;
        let o = if !o.format6
            && self.builds_partitioned(&snap0.generation, o.max_memory_bytes)
            && relink.is_none()
        {
            partitioned = o.clone().with_format6(true);
            &partitioned
        } else {
            if !o.format6 && relink.is_none() && snap0.generation.meta.directory.is_some() {
                tracing::warn!(
                    target: "sparkles::store::compaction",
                    limit = o.max_memory_bytes,
                    "the memory limit is below the smallest partitioned build, so this \
                     compaction writes a flat generation"
                );
            }
            o
        };
        let build = (relink.is_none()).then(|| self.build_options(&snap0.generation));
        if self.root.is_some() {
            self.check_branch_writable()?;
            self.quota.exclude(self.dataset_id(), Some(&dir));
            // Identify this dataset's unfinished build for open-time settlement.
            std::fs::write(dir.join(BUILDING_FILE), self.dataset_id().to_string())?;
        }
        self.failpoint("compact-started");
        let tb = Instant::now();
        let threads = o
            .threads
            .map_or_else(|| self.opts.build.worker_limit(true), |n| n.max(1));
        let pool = build_pool(o, threads)?;
        let mode = o
            .partial
            .unwrap_or_else(|| self.compaction.settings.lock().partial.unwrap_or_default());
        let (meta, how) = match &relink {
            Some((main, source)) => self
                .build_relinked(main, source, &snap0, &dir, &name, next_bnode, o)
                .map(|meta| (meta, How::Relink)),
            None => {
                let mut build = build.expect("a rebuild has captured build options");
                build.threads = threads;
                pool.install(|| self.build_new(&snap0, &dir, next_bnode, o, mode, build))
            }
        }?;
        let mut build = tb.elapsed();
        self.failpoint("compact-built");
        if let Some(ctl) = control {
            ctl.progress.report(0.75, "opening compacted indexes");
            ctl.check()?;
        }
        if relink.is_some()
            && let Some(p) = &o.progress
        {
            p(RELINK_CATCHING_UP);
        }
        // the first rebuild of a linked branch adds a full index: refused over the quota
        if snap0.generation.link.is_some() {
            self.quota.check_linked_compaction(self.dataset_id())?;
        }
        let persistent = self.root.is_some();
        let mut gen_ = match super::link::read_link(&dir)? {
            Some(file) => Generation::open_linked(
                &dir,
                &name,
                self.root.as_ref().expect("relinking is persistent"),
                file,
                false,
                &self.cache,
            )?,
            None => Generation::open(&dir, &name, persistent)?,
        };
        if let Some((_, source)) = &relink {
            gen_.share_blocks_with(&source.generation);
        }
        gen_._tmp = tmp;
        // checked here, so that no query after the switch waits for it
        if let Some(check) = gen_.stats.sets_check() {
            check(&cancelled);
        }
        let gen_ = Arc::new(gen_);
        // the spatial index base of the new generation, built now rather than at the
        // switch: it depends on the generation alone, and the switch adds the overlay of
        // the commits carried over
        let prepare_geo = || {
            let base_only = self.base_snapshot(&gen_, base.seq);
            let stop = || cancelled();
            pool.install(|| self.prebuild_geo(&base_only, &snap0, &stop))
        };
        let tg = Instant::now();
        let geo = prepare_geo();
        build += tg.elapsed();
        // the vector indexes too: carried over from the old generation's, so searches
        // after the switch use a graph at once
        {
            let tv = Instant::now();
            let base_only = self.base_snapshot(&gen_, base.seq);
            let stop = || cancelled();
            pool.install(|| self.prebuild_vectors(&base_only, &snap0, base.seq, &stop));
            build += tv.elapsed();
        }
        self.failpoint("compact-indexed");
        if let Some(ctl) = control {
            ctl.progress.report(0.9, "replaying concurrent commits");
            ctl.check()?;
        }
        if cancelled() {
            return Err(Error::Cancelled);
        }
        // A reconfiguration during the spatial or vector build would otherwise
        // force a full scan while holding the writer lock. Retry once, releasing
        // the old base and its lease first. The switch still checks the owner
        // and epoch under the lock, so another race cannot publish a stale base.
        #[cfg(feature = "geo")]
        let geo = if self.geo.load().is_some()
            && geo
                .as_ref()
                .is_none_or(|pre| !self.geo_prebuild_current(pre))
        {
            drop(geo);
            let tg = Instant::now();
            let fresh = prepare_geo();
            build += tg.elapsed();
            self.failpoint("compact-geo-restaged");
            if cancelled() {
                return Err(Error::Cancelled);
            }
            fresh
        } else {
            geo
        };
        // The version of the new log. A keyspace enabled during the build needs a log of
        // version 3, so the compaction is then abandoned and runs again (spec C26 §7).
        let candidate_version =
            wal::version_with(self.configuration_activated(), self.control_enabled());
        let mut cu = CatchUp {
            gen_: gen_.clone(),
            cache: self.cache.clone(),
            delta: gen_.base_delta(),
            wal: if persistent {
                Some(BufWriter::new(wal::open_for_append(
                    &dir.join("wal.log"),
                    candidate_version,
                )?))
            } else {
                None
            },
            // a new log holds its header record
            wal_len: if persistent { wal::HEADER_BYTES } else { 0 },
            index: wal::WalIndex::new(base.seq),
            ids: Default::default(),
            last: base.seq,
            commits: 0,
            next_bnode: meta.next_bnode,
            oldest_ms: None,
        };
        let superseded = |w: &WriterState| -> Option<String> {
            if self.snapshot().generation.uid != snap0.generation.uid
                || !w
                    .tap
                    .as_ref()
                    .is_some_and(|tap| Arc::ptr_eq(&tap.active, &run.active))
            {
                Some("a bulk commit rebuilt the dataset during the build".into())
            } else if w.poisoned
                || self.branching.deleted.load(Ordering::Acquire)
                || self.branching.retired.load(Ordering::Acquire)
            {
                Some("the store stopped taking writes".into())
            } else if persistent
                && self.control_enabled()
                && candidate_version < crate::formats::WAL_CONTROL_VERSION
            {
                Some("the control keyspace was enabled during the build".into())
            } else {
                None
            }
        };
        let abandoned = |why: String| CompactReport {
            generation: self.snapshot().generation.name.clone(),
            abandoned: Some(why),
            mode: how.mode().into(),
            build_ms: build.as_secs_f64() * 1e3,
            total_ms: t0.elapsed().as_secs_f64() * 1e3,
            ..Default::default()
        };
        // catch-up rounds without the writer lock
        for _ in 0..MAX_ROUNDS {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            self.failpoint("compact-catching-up");
            let (batch, bytes, view) = {
                let mut w = match self.lock_writer_writable(&crate::guard::WriteOptions {
                    cancel: o.cancel.clone(),
                    deadline: control.and_then(|ctl| ctl.deadline),
                    ..Default::default()
                }) {
                    Ok(w) => w,
                    Err(_)
                        if self.branching.deleted.load(Ordering::Acquire)
                            || self.branching.retired.load(Ordering::Acquire) =>
                    {
                        return Ok(abandoned("the store stopped taking writes".into()));
                    }
                    Err(e) => return Err(e),
                };
                if let Some(why) = superseded(&w) {
                    return Ok(abandoned(why));
                }
                let (batch, bytes) = w.tap.as_mut().expect("checked above").drain();
                (batch, bytes, self.snapshot())
            };
            cu.apply(&batch, &view, o)?;
            if bytes <= LAST_BYTES {
                break;
            }
        }
        self.failpoint("compact-caught-up");
        // the commits up to the new base are in the old generation's log only: the change
        // log must hold them durably before that log can go
        self.sync_change_log()?;
        // Evaluate user-supplied `prefix_filter` OUTSIDE the writer lock and OUTSIDE
        // `publish_fence` on a single snapshot of `removed_prefixes` and `prefixes`,
        // skipping any names already bound or removed so a filter that reads
        // `head_commit()` cannot self-deadlock on `writer`, existing bindings are never
        // re-filtered, and no newly unbound name can slip past the filter at switch time.
        let prefix_eval = self.evaluate_prefix_filter(&meta.prefixes);
        // Recheck the queue after the fence drains. A large commit may have
        // arrived even after an empty round. After bounded retries, keep
        // the lock to guarantee progress even if writers continually refill the tap.
        let mut rounds = 0;
        let (mut w, view, tl) = loop {
            // the switch, under the writer lock
            let mut w = match self.lock_writer_writable(&crate::guard::WriteOptions {
                cancel: o.cancel.clone(),
                deadline: control.and_then(|ctl| ctl.deadline),
                ..Default::default()
            }) {
                Ok(w) => w,
                Err(_)
                    if self.branching.deleted.load(Ordering::Acquire)
                        || self.branching.retired.load(Ordering::Acquire) =>
                {
                    return Ok(abandoned("the store stopped taking writes".into()));
                }
                Err(e) => return Err(e),
            };
            let tl = Instant::now();
            if let Some(why) = superseded(&w) {
                return Ok(abandoned(why));
            }
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let tap = w.tap.as_mut().expect("checked above");
            if tap.commits.is_empty() {
                break (w, self.snapshot(), tl);
            }
            let (rest, bytes) = tap.drain();
            let view = self.snapshot();
            if rounds == MAX_ROUNDS {
                cu.apply(&rest, &view, o)?;
                break (w, view, tl);
            }
            rounds += 1;
            let mut done = 0;
            if bytes <= LAST_BYTES {
                while done < rest.len() && tl.elapsed() < WRITER_REPLAY {
                    cu.apply(&rest[done..=done], &view, o)?;
                    done += 1;
                }
                if done == rest.len() {
                    break (w, view, tl);
                }
            }
            drop(w);
            self.failpoint("compact-draining-tail");
            cu.apply(&rest[done..], &view, o)?;
        };
        if cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(g) = &self.group {
            cu.sync(&mut g.vocab.lock())?;
        }
        w.next_bnode = w.next_bnode.max(cu.next_bnode);
        let new_no = commit::generation_number(&name);
        // Declared after the writer lock, so that it drops first: a switch that fails
        // takes the commit record back while the lock is still held.
        let mut record = UnswitchedRecord {
            writer: &mut w,
            dir: None,
        };
        if let Some(root) = &self.root {
            // the new generation's files, its log and its base commit are durable before
            // CURRENT names it; a crash before the switch leaves the old one current
            std::fs::remove_file(dir.join(BUILDING_FILE))?;
            record.dir = Some(dir.clone());
            write_synced(
                &dir.join("commit.json"),
                &commit::gen_commit_bytes_for(
                    self.dataset_id(),
                    "compaction",
                    &base,
                    self.configuration_activated(),
                    base_configuration,
                ),
            )?;
            sync_dir(&dir)?;
            sync_dir(root)?;
            self.failpoint("compact-before-current");
            if let Some(why) = superseded(record.writer) {
                return Ok(abandoned(why));
            }
            if let Some((main, source)) = &relink {
                main.add_relink_hold(self.dataset_id(), &source.segment)?;
                self.failpoint("relink-held");
                if cancelled() {
                    return Err(Error::Cancelled);
                }
            }
        }
        // Serialize the final liveness check and the durable (`CURRENT`) + in-memory
        // snapshot switch against branch deletion/retirement under this branch's
        // per-branch `publish_fence`. `Publication::Switch` releases the fence right
        // after `self.current.store` and before `CommitGuard::rekey`, `vectors_switched`,
        // and history collection so neither callbacks nor hold/table locks run under it.
        let switch_fence = if self.branching.ident.is_some() {
            Some(self.branch_publish_fence())
        } else {
            None
        };
        if let Some(why) = superseded(record.writer) {
            return Ok(abandoned(why));
        }
        if let Some(ctl) = control {
            ctl.check()?;
        }
        if let Some(root) = &self.root {
            if let Err(f) = self.switch_generation(record.writer, root, &gen_) {
                if f.maybe_switched {
                    // CURRENT may name it: its record stays
                    record.dir = None;
                    record.writer.tap = None;
                    run.published = true;
                }
                return Err(f.error);
            }
            record.dir = None;
            run.published = true;
            if relink.is_some() {
                self.failpoint("relink-current");
            }
            let index = std::mem::replace(&mut cu.index, wal::WalIndex::new(base.seq));
            self.adopt_generation_log(
                record.writer,
                &gen_,
                NextLog {
                    wal: Arc::new(
                        cu.wal
                            .take()
                            .expect("a persistent store has a log")
                            .into_inner()
                            .map_err(|e| e.into_error())?,
                    ),
                    tail: wal::Tail::new(cu.wal_len, cu.wal_len),
                    len: cu.wal_len,
                    index,
                    vocab_preallocated: cu.gen_.dvocab.preallocated(),
                },
            );
        }
        drop(record);
        w.tap = None;
        run.published = true;
        if let Err(e) = self.add_prefixes_already_fenced(&meta.prefixes, &prefix_eval) {
            w.poisoned = true;
            return Err(e);
        }
        // The new generation at the commit the store already has, with the carried
        // commits in its delta and the full-text view as it was. The switch below gives
        // it its spatial view.
        let mut new_snap = self
            .snapshot_of(gen_, view.commit)
            .delta(std::mem::take(&mut cu.delta))
            .version(view.version + 1)
            .text(view.text.clone())
            .build();
        #[cfg(feature = "text")]
        if let Some(job) = self.text_recovery.load_full().filter(|j| j.pending()) {
            job.changed_generation();
            if self.text.load().is_none() {
                new_snap.text = Some(job.view(new_snap.commit));
            }
        }
        self.switch_geo_locked(&mut new_snap, &view, geo);
        let quads = new_snap.len();
        self.publish_committed(Publication::Switch {
            previous: &view,
            snapshot: Arc::new(new_snap),
            release_fence: switch_fence,
        });
        // the switch is published: the writer that `switch_generation` armed is usable
        self.disarm_switch(&mut w);
        self.vectors_switched(&view);
        self.compaction.rebased(base.seq, cu.oldest_ms);
        self.compaction
            .rebuilds
            .record(RebuildReason::Compact, t0.elapsed());
        let mut retired = Vec::new();
        if let (Some(root), Some(h), Some(old)) = (&self.root, &self.history, &view.generation.dir)
            && old.starts_with(root)
        {
            let mut h = h.lock();
            let old_no = commit::generation_number(&view.generation.name);
            if let Some(g) = h.gens.get_mut(&old_no) {
                g.end = view.commit;
                g.shared.take();
                g.bytes = dir_size(&g.dir);
            }
            h.gens.insert(
                new_no,
                crate::history::GenEntry {
                    shared: Default::default(),
                    name: name.clone(),
                    dir: dir.clone(),
                    base,
                    end: view.commit,
                    bytes: 0,
                },
            );
            // Do not force a late mapping of every old range just to retire
            // our own temporary snapshot references.
            let head = view.commit;
            drop(view);
            drop(snap0);
            retired = self.retire_locked(&mut h, new_no, head);
        }
        let lock = tl.elapsed();
        drop(w);
        drop(run);
        // the old generation's files go after the writer lock is released (an open
        // finishes the deletion after a crash)
        for d in retired {
            let _ = std::fs::remove_dir_all(d);
        }
        self.quota.invalidate();
        self.release_link_if_rebuilt();
        // CURRENT and the local closure are durable. A tier failure cannot
        // roll back the switch or turn a committed compaction into an error.
        if o.format6
            && self.tier_binding.as_ref().is_some_and(|b| !b.deferred())
            && relink.is_none()
            && self.check_writable_role().is_ok()
            && self.hold_main_role().is_ok()
        {
            let control = o.cancel.clone().map_or_else(
                crate::task::Control::none,
                crate::task::Control::with_cancel,
            );
            if let Err(error) = self.tier_current_with(&control, &mut Default::default()) {
                tracing::warn!(target: "sparkles::store::compaction", %error, "segment transfer incomplete, retry with tier_current");
            }
        }
        Ok(CompactReport {
            generation: name,
            quads,
            base_commit: base.seq,
            caught_up_commits: cu.commits,
            abandoned: None,
            mode: how.mode().into(),
            full_reason: how.full_reason(),
            blocks_rewritten: how.rewritten(),
            blocks_copied: how.copied(),
            lock_ms: lock.as_secs_f64() * 1e3,
            build_ms: build.as_secs_f64() * 1e3,
            total_ms: t0.elapsed().as_secs_f64() * 1e3,
        })
    }

    /// Write the generation of `snap` to `dir`: partially when `mode` allows it and the
    /// delta suits it, else in full.
    #[allow(clippy::too_many_arguments)]
    fn build_new(
        &self,
        snap: &Snapshot,
        dir: &Path,
        next_bnode: u64,
        o: &CompactOptions,
        mode: PartialMode,
        mut build: crate::builder::BuildOptions,
    ) -> Result<(IndexMeta, How)> {
        let grant = Builder::admit_merge(&mut build, self.bulk_pool())?;
        let codec = snap.generation.vocab_codec();
        let why = match mode {
            _ if o.format6 && snap.generation.meta.directory.is_none() => {
                "conversion to partitioned requires a full build".into()
            }
            _ if *crate::format6::WRITE_DEFAULT_GSPO
                && !snap.generation.meta.virtual_gspo()
                && snap
                    .generation
                    .stats
                    .graphs
                    .iter()
                    .all(|(g, _)| *g == crate::id::Id::DEFAULT_GRAPH.0) =>
            {
                "conversion to virtual GSPO requires a full build".into()
            }
            PartialMode::Off => "partial compaction is off".to_string(),
            _ if o.max_memory_bytes.is_some()
                || self.private_memory.is_some()
                || !partial::fits(snap, &build) =>
            {
                "a memory limit requires an admitted full build".into()
            }
            _ if build.vocab_codec != Some(codec) => format!(
                "the vocabulary codec changes from {codec} to {}",
                build.vocab_codec.expect("the build has a vocabulary codec")
            ),
            _ if !partial::can_update_patterns(snap, &build) => {
                "the previous generation has no predicate patterns to update".into()
            }
            _ if o.format6 => {
                let interrupt = self.compaction_interrupt(o, dir);
                match partial::compact_six(self, snap, dir, next_bnode, &build, &interrupt) {
                    Ok(Ok((meta, rewritten, copied))) => {
                        interrupt()?;
                        return Ok((meta, How::Partial { rewritten, copied }));
                    }
                    Ok(Err(reason)) => reason,
                    // The working set outgrew the build budget, possibly after some
                    // members were written. The full build spills within the same
                    // budget, and it starts from an empty directory.
                    Err(Error::BudgetExceeded(budget))
                        if budget.kind == crate::error::BudgetKind::Memory =>
                    {
                        streaming_full::cleanup_dir_except_marker(dir)?;
                        format!(
                            "the partial compaction needs more memory than its limit allows \
                             ({} bytes requested, {} allowed)",
                            budget.requested, budget.limit
                        )
                    }
                    Err(e) => return Err(e),
                }
            }
            _ => match partial::plan_checked(snap, &*self.compaction_interrupt(o, dir))? {
                Err(why) => why,
                Ok(plan)
                    if let Some(why) = (mode == PartialMode::Auto)
                        .then(|| plan.auto_refusal())
                        .flatten() =>
                {
                    why
                }
                Ok(plan) => {
                    if let Some(p) = &o.progress {
                        p(&format!(
                            "partial compaction: rewriting {} of {} blocks",
                            plan.rewritten, plan.blocks
                        ));
                    }
                    let interrupt = self.compaction_interrupt(o, dir);
                    let meta = partial::write(
                        snap,
                        &plan,
                        dir,
                        next_bnode,
                        self.prefixes(),
                        &build,
                        &interrupt,
                    )?;
                    interrupt()?;
                    return Ok((
                        meta,
                        How::Partial {
                            rewritten: plan.rewritten,
                            copied: plan.blocks - plan.rewritten,
                        },
                    ));
                }
            },
        };
        // The full path reserves its own worker grant, including when it
        // falls back to the reference builder.
        drop(grant);
        let meta = self.build_compacted(snap, dir, next_bnode, o, build)?;
        Ok((meta, How::Full(why)))
    }

    #[allow(clippy::too_many_arguments)]
    fn build_relinked(
        &self,
        main: &Store,
        source: &RelinkSource,
        snapshot: &Snapshot,
        dir: &Path,
        name: &str,
        next_bnode: u64,
        o: &CompactOptions,
    ) -> Result<IndexMeta> {
        let interrupt = self.compaction_interrupt(o, dir);
        interrupt()?;
        if let Some(p) = &o.progress {
            p(RELINK_READING);
        }
        if source
            .generation
            .perms
            .iter()
            .any(PermIndex::has_cold_ranges)
        {
            self.require_tier()?;
        }
        self.require_generation_reader(
            source
                .generation
                .meta
                .required_reader(source.generation.stats.has_mapped_sets()),
        )?;
        let changes = main.toggles(
            main.owned_set()?,
            crate::branch::CommitRef {
                branch_id: source.segment.branch_id,
                seq: source.segment.base_seq,
            },
            crate::branch::CommitRef {
                branch_id: self.dataset_id(),
                seq: snapshot.commit,
            },
            &super::diff::DiffOptions {
                cancel: o.cancel.clone(),
                ..Default::default()
            },
        )?;
        write_synced(&dir.join("delta.vocab"), &[])?;
        let mut file = LinkFile {
            format: 1,
            base_seq: snapshot.commit,
            segments: vec![source.segment.clone()],
            overlay: None,
        };
        let generation = Generation::open_linked(
            dir,
            name,
            self.root.as_ref().expect("persistent branch"),
            file.clone(),
            false,
            &self.cache,
        )?;
        if let Some(p) = &o.progress {
            p(&format!("{RELINK_WRITING} ({} quads)", changes.len()));
        }
        let mut changes: Vec<_> = changes.into_iter().collect();
        changes.sort_unstable_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
        let mut bytes = Vec::with_capacity(changes.len() * WAL_REC);
        for (i, (key, insert)) in changes.into_iter().enumerate() {
            if i % 4096 == 0 {
                interrupt()?;
            }
            let ids = [
                relink_id(&generation, &key[1])?,
                relink_id(&generation, &key[2])?,
                relink_id(&generation, &key[3])?,
                relink_id(&generation, &key[0])?,
            ];
            bytes.push(if insert { WAL_INSERT } else { WAL_DELETE });
            for id in ids {
                bytes.extend_from_slice(&id.0.to_le_bytes());
            }
        }
        generation.dvocab.sync()?;
        file.format = 2;
        file.overlay = Some(Overlay {
            bytes: bytes.len() as u64,
            sha256: super::link::overlay_checksum(&bytes),
            next_bnode,
        });
        write_synced(&dir.join(OVERLAY_FILE), &bytes)?;
        write_synced(
            &dir.join(LINK_FILE),
            &serde_json::to_vec_pretty(&file).expect("serializes"),
        )?;
        interrupt()?;
        let mut meta = generation.meta.clone();
        meta.next_bnode = next_bnode;
        meta.prefixes = self.prefixes();
        Ok(meta)
    }

    /// Build the generation of `snap` in `dir`, under the build limits of `o`.
    fn build_compacted(
        &self,
        snap: &Snapshot,
        dir: &Path,
        next_bnode: u64,
        o: &CompactOptions,
        mut bopts: crate::builder::BuildOptions,
    ) -> Result<IndexMeta> {
        bopts.first_bnode = next_bnode;
        let peer_stop = Arc::new(AtomicBool::new(false));
        #[cfg(any(test, feature = "failpoints"))]
        let (pos_pacing_state, on_pacing_enter) = {
            if self
                .failpoints
                .lock()
                .contains_key("streaming-full-pos-pacing-enter")
            {
                let state = Arc::new((
                    Mutex::new(streaming_full::PosPacingState::default()),
                    parking_lot::Condvar::new(),
                ));
                let state_cb = state.clone();
                // Pace only the armed Pos worker. At the test's one byte per
                // second, even the vocabulary would stall the handshake.
                let hook: Arc<dyn Fn(Instant) -> bool + Send + Sync> = Arc::new(move |deadline| {
                    if streaming_full::current_perm() != Some(Perm::Pos) {
                        return false;
                    }
                    let mut st = state_cb.0.lock();
                    if st.armed {
                        st.entered_deadline = Some(deadline);
                        state_cb.1.notify_all();
                    }
                    st.armed
                });
                (Some(state), Some(hook))
            } else {
                (None, None)
            }
        };
        #[cfg(not(any(test, feature = "failpoints")))]
        let on_pacing_enter = None;
        let interrupt =
            self.compaction_interrupt_with_hooks(o, dir, Some(peer_stop.clone()), on_pacing_enter);
        #[cfg(any(test, feature = "failpoints"))]
        let force_reference_full = o.force_reference_full;
        #[cfg(not(any(test, feature = "failpoints")))]
        let force_reference_full = false;
        if !force_reference_full && !o.format6 {
            let mut bopts = bopts.clone();
            let _grant = Builder::admit_merge(&mut bopts, self.bulk_pool())?;
            match streaming_full::try_build(
                self,
                snap,
                dir,
                next_bnode,
                o,
                &bopts,
                &peer_stop,
                &interrupt,
                #[cfg(any(test, feature = "failpoints"))]
                pos_pacing_state.as_deref(),
            )
            .or_else(|e| streaming_full::retry_with_builder(e, self, o, &bopts))?
            {
                streaming_full::Outcome::Built(meta) => return Ok(meta),
                streaming_full::Outcome::Fallback(reason) => {
                    tracing::debug!(
                        target: "sparkles::store::compaction",
                        "streaming full compaction falling back to reference builder: {reason}"
                    );
                    streaming_full::cleanup_dir_except_marker(dir)?;
                    peer_stop.store(false, Ordering::Release);
                }
            }
        }
        self.build_compacted_reference(snap, dir, o, bopts, interrupt)
    }

    /// Write the generation of `snap`, a base with a delta, to `dir` the way a
    /// compaction does, without decoding the rows the delta leaves alone through the
    /// reference builder: a partial rewrite when the delta adds no terms and the store's
    /// partial-compaction setting accepts its plan, else the streaming full build, which
    /// remaps the base blocks. Returns how it built, or `None` when neither applies and
    /// `dir` is gone, so that the caller builds with the reference builder. A staged
    /// incremental load merges its quads into the head this way (see `staged_load`).
    /// The streaming build reports each of its steps to `progress`.
    pub(super) fn build_merged(
        &self,
        snap: &Snapshot,
        dir: &Path,
        next_bnode: u64,
        interrupt: &crate::builder::InterruptFn,
        bopts: &crate::builder::BuildOptions,
        progress: Option<crate::builder::MessageFn>,
    ) -> Result<Option<(IndexMeta, &'static str)>> {
        let mode = self.compaction.settings.lock().partial.unwrap_or_default();
        let codec = snap.generation.vocab_codec();
        if mode != PartialMode::Off
            && bopts.vocab_codec == Some(codec)
            && partial::can_update_patterns(snap, bopts)
            && partial::fits(snap, bopts)
            && let Ok(plan) = partial::plan_checked(snap, &**interrupt)?
            && (mode != PartialMode::Auto || plan.auto_refusal().is_none())
        {
            let meta = partial::write(
                snap,
                &plan,
                dir,
                next_bnode,
                self.prefixes(),
                bopts,
                interrupt,
            )?;
            interrupt()?;
            return Ok(Some((meta, "partial")));
        }
        let peer_stop = AtomicBool::new(false);
        let options = CompactOptions {
            progress,
            ..CompactOptions::default()
        };
        match streaming_full::try_build(
            self,
            snap,
            dir,
            next_bnode,
            &options,
            bopts,
            &peer_stop,
            interrupt,
            #[cfg(any(test, feature = "failpoints"))]
            None,
        )
        .or_else(|e| streaming_full::retry_with_builder(e, self, &options, bopts))?
        {
            streaming_full::Outcome::Built(meta) => {
                interrupt()?;
                Ok(Some((meta, "streaming")))
            }
            streaming_full::Outcome::Fallback(reason) => {
                tracing::debug!(
                    target: "sparkles::store::compaction",
                    "staged load merge falling back to the reference builder: {reason}"
                );
                if dir.exists() {
                    for entry in std::fs::read_dir(dir)? {
                        let entry = entry?;
                        if entry.file_name() == super::staged_load::STAGE_MARKER {
                            continue;
                        }
                        let p = entry.path();
                        if entry.file_type()?.is_dir() {
                            std::fs::remove_dir_all(&p)?;
                        } else {
                            std::fs::remove_file(&p)?;
                        }
                    }
                }
                Ok(None)
            }
        }
    }

    pub(super) fn require_generation_reader(&self, reader: u32) -> Result<()> {
        if let Some(root) = self.managed_root() {
            commit::require_reader(&root, reader)?;
        }
        if self.is_branch()
            && let Some(root) = &self.root
        {
            commit::require_reader(root, reader)?;
        }
        Ok(())
    }

    /// Whether the generation that replaces `base` is partitioned (`partitioned` or
    /// `lsm`). A persistent dataset keeps a partitioned base's layout, even once the base
    /// holds nothing, and a flat base's while it holds data. An empty flat base, which
    /// every new dataset starts with, takes
    /// [`BuildOptions::index_format`](crate::builder::BuildOptions::index_format).
    /// A memory limit below the smallest partitioned build plan selects the streaming
    /// flat build, which can honour it, whatever the base's layout is. The exceptions are
    /// a process-wide writer switch and an `lsm` base, which require a partitioned build.
    pub(super) fn builds_partitioned(&self, base: &Generation, limit: Option<u64>) -> bool {
        let meta = &base.meta;
        if *crate::format6::WRITE_DEFAULT_GSPO
            || *crate::format6::runs::WRITE
            || meta.format_version == crate::format6::runs::VERSION
        {
            return true;
        }
        let empty = meta.quads == 0 && meta.terms == 0;
        self.root.is_some()
            && limit.is_none_or(|bytes| bytes >= crate::builder::MIN_PLAN_BYTES)
            && (meta.directory.is_some() || (empty && self.default_partitioned()))
    }

    /// Whether a partitioned build that replaces `base` prefers virtual GSPO, which needs
    /// dataset reader 19. A partitioned base keeps the layout it has. A flat base says
    /// nothing about its family, since a branch can stay linked to the empty first
    /// generation while the main line builds physical GSPO. The family's reader floor
    /// decides there: from the first reader of partitioned bases on, releases that cannot
    /// project GSPO may open the dataset, and the default does not lock them out. The
    /// process-wide writer switches convert either kind of base.
    pub(super) fn prefers_virtual_gspo(&self, base: &Generation) -> Result<bool> {
        use crate::format6::{DEFAULT_GSPO_READER, READER, WRITE_DEFAULT_GSPO, runs};
        let meta = &base.meta;
        if meta.virtual_gspo() || *WRITE_DEFAULT_GSPO || *runs::WRITE {
            return Ok(true);
        }
        if meta.directory.is_some() || !crate::format6::new_base_prefers_virtual_gspo() {
            return Ok(false);
        }
        for root in [self.managed_root(), self.root.clone()]
            .into_iter()
            .flatten()
        {
            if let Some(versions) = commit::read_dataset_versions(&root)?
                && (READER..DEFAULT_GSPO_READER).contains(&versions.minimum_reader)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether a new persistent dataset starts with a partitioned base (`partitioned` or
    /// `lsm`).
    pub(super) fn default_partitioned(&self) -> bool {
        self.opts
            .build
            .index_format
            .unwrap_or_else(crate::builder::IndexFormat::process_default)
            != crate::builder::IndexFormat::Flat
    }

    /// Reference full-compaction path through [`Builder`] and [`write_snapshot`].
    fn build_compacted_reference(
        &self,
        snap: &Snapshot,
        dir: &Path,
        o: &CompactOptions,
        bopts: crate::builder::BuildOptions,
        interrupt: crate::builder::InterruptFn,
    ) -> Result<IndexMeta> {
        // Partitioned output uses the bulk builder's bounded phase plan.
        // Reserve the smallest plan on private stores before allocating it.
        let mut bopts = bopts;
        let mut private_grant = None;
        if o.format6 {
            if let Some(limit) = o.max_memory_bytes {
                bopts.memory_budget = Some(bopts.memory_budget.map_or(limit, |n| n.min(limit)));
            }
            if let Some(private) = &self.private_memory {
                let bytes = bopts.memory_budget.unwrap_or(u64::MAX).min(128 << 20);
                bopts.memory_budget = Some(bytes);
                private_grant = Some(
                    private
                        .lock()
                        .parent()
                        .reserve(bytes)
                        .map_err(crate::access::preparation::parent_error)?,
                );
            }
        } else if o.max_memory_bytes.is_some() || self.private_memory.is_some() {
            let limit = o.max_memory_bytes.unwrap_or_else(|| {
                self.private_memory
                    .as_ref()
                    .map_or(0, |pm| pm.lock().reserved())
            });
            return Err(Error::BudgetExceeded(crate::error::Budget {
                kind: crate::error::BudgetKind::Memory,
                limit,
                requested: limit.saturating_add(1),
            }));
        }
        let mut builder =
            Builder::admitted(dir, bopts, self.bulk_pool())?.with_interrupt(interrupt.clone());
        if let Some(p) = &o.progress {
            builder = builder.with_progress(p.clone());
        }
        write_snapshot(&builder, snap, None, |_| Ok(true), &[])?;
        let origin = o.format6.then(|| {
            let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
            (self.dataset_id(), commit::generation_number(name))
        });
        let prefer_virtual = o.format6 && self.prefers_virtual_gspo(&snap.generation)?;
        let meta = builder.finish_with_prefixes_of(self, origin, prefer_virtual)?;
        if o.format6 {
            self.require_generation_reader(meta.required_reader(false))?;
        }
        drop(private_grant);
        interrupt()?;
        Ok(meta)
    }

    /// A snapshot of `gen_` alone, with an empty delta, at commit `seq` (what a
    /// compaction's new generation holds before the commits carried over).
    pub(super) fn base_snapshot(&self, gen_: &Arc<Generation>, seq: u64) -> Snapshot {
        self.snapshot_of(gen_.clone(), seq)
            .delta(gen_.base_delta())
            .change_log(None)
            .build()
    }

    /// What stops or paces a compaction's build: its cancel flag, the free-space reserve,
    /// and its write rate.
    fn compaction_interrupt(&self, o: &CompactOptions, dir: &Path) -> crate::builder::InterruptFn {
        self.compaction_interrupt_with_stop(o, dir, None)
    }

    /// Variant of [`Self::compaction_interrupt`] that also breaks out of write-rate pacing
    /// early (returning `Ok(())`, distinct from [`Error::Cancelled`]) when a sibling worker
    /// sets `peer_stop`.
    fn compaction_interrupt_with_stop(
        &self,
        o: &CompactOptions,
        dir: &Path,
        peer_stop: Option<Arc<AtomicBool>>,
    ) -> crate::builder::InterruptFn {
        self.compaction_interrupt_with_hooks(o, dir, peer_stop, None)
    }

    fn compaction_interrupt_with_hooks(
        &self,
        o: &CompactOptions,
        dir: &Path,
        peer_stop: Option<Arc<AtomicBool>>,
        on_pacing_enter: Option<Arc<dyn Fn(Instant) -> bool + Send + Sync>>,
    ) -> crate::builder::InterruptFn {
        let cancel = o.cancel.clone();
        let reserve = self
            .root
            .as_ref()
            .map(|_| self.opts.min_free_disk_bytes.unwrap_or(0));
        let rate = o
            .io_bytes_per_sec
            .filter(|r| *r > 0)
            .map(|r| (r, crate::disk::WriteMeter::start(dir)));
        let dir = dir.to_path_buf();
        let start = Instant::now();
        Arc::new(move || {
            let stop = || cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed));
            if stop() {
                return Err(Error::Cancelled);
            }
            if let Some(r) = reserve {
                drop(crate::disk::Reservation::new(&dir, r, 0)?);
            }
            if let Some((rate, meter)) = &rate {
                // The counter survives removal of temporary output and a
                // fallback rebuild. Include unmetered sidecars without charging
                // the same data files twice.
                let written = paced_bytes(meter, &dir);
                let due = Duration::from_secs_f64(written as f64 / *rate as f64);
                let deadline = start + due;
                let mut notified = false;
                while start.elapsed() < due {
                    if !notified {
                        notified = true;
                        if on_pacing_enter.as_ref().is_some_and(|hook| !hook(deadline)) {
                            return Ok(());
                        }
                    }
                    if stop() {
                        return Err(Error::Cancelled);
                    }
                    if peer_stop
                        .as_ref()
                        .is_some_and(|p| p.load(Ordering::Acquire))
                    {
                        return Ok(());
                    }
                    let slice = if peer_stop.is_some() {
                        Duration::from_millis(25)
                    } else {
                        Duration::from_millis(100)
                    };
                    let remaining = due.saturating_sub(start.elapsed());
                    if remaining.is_zero() {
                        break;
                    }
                    std::thread::sleep(remaining.min(slice));
                }
            }
            Ok(())
        })
    }
}

/// Keep parallel iterators within the same limit as the compaction workers.
fn build_pool(o: &CompactOptions, threads: usize) -> Result<rayon::ThreadPool> {
    let low = o.low_priority;
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(|i| format!("compact-{i}"))
        .start_handler(move |_| {
            if low {
                lower_priority();
            }
        })
        .build()
        .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))
}

/// The progress messages of a relink, in the order it reports them.
pub const RELINK_READING: &str = "relink: reading the branch's changes from main's index";
/// See [`RELINK_READING`].
pub const RELINK_WRITING: &str = "relink: writing the branch's changes as an overlay";
/// See [`RELINK_READING`].
pub const RELINK_CATCHING_UP: &str = "relink: catching up concurrent commits and publishing";

/// Translate a vocabulary key into the relinked generation without renumbering
/// stored blank nodes or canonical inline literals.
fn relink_id(generation: &Generation, key: &[u8]) -> Result<Id> {
    if key.is_empty() {
        return Ok(Id::DEFAULT_GRAPH);
    }
    if key[0] == b'_' {
        let bytes: [u8; 8] = key
            .get(1..9)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| Error::Corrupt("invalid stored blank-node key".into()))?;
        return Ok(Id::new(Tag::BNode, u64::from_be_bytes(bytes)));
    }
    if key[0] == b'"'
        && let Some(id) = crate::id::inline_id(&crate::id::key_to_term(key))
    {
        return Ok(id);
    }
    generation.intern_key(key)
}

/// Read a dataset's `compaction.json` (`None` without one).
pub(crate) fn read_settings(root: &Path) -> Result<CompactionSettings> {
    match std::fs::read(root.join(COMPACTION_FILE)) {
        Ok(b) => {
            let v: serde_json::Value = serde_json::from_slice(&b)
                .map_err(|e| Error::Corrupt(format!("{COMPACTION_FILE}: {e}")))?;
            crate::formats::check_settings(COMPACTION_FILE, &v)?;
            CompactionSettings::from_json(&v)
                .map_err(|e| Error::Corrupt(format!("{COMPACTION_FILE}: {e}")))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(CompactionSettings::default()),
        Err(e) => Err(e.into()),
    }
}

/// Streaming remapped full compaction (EXT-16).
///
/// Full compaction must build a fresh base vocabulary whenever the delta adds terms,
/// changes the vocabulary codec, or otherwise cannot take the partial-compaction path.
/// Because the old base vocabulary's ids are assigned in strict key order, merging the
/// surviving base vocabulary with the sorted live delta terms produces a strictly
/// monotonic remapping on surviving base vocabulary ids, while inline values, blank
/// nodes, and `Id::DEFAULT_GRAPH` retain their tag and payload verbatim.
///
/// That monotonicity preserves the lexicographic order of every surviving base key across
/// all seven permutations (`Perm::ALL`). Instead of decoding every base quad back to raw
/// term keys and re-sorting the entire dataset through [`Builder`], this module subtracts
/// tombstones in old id order, streams and remaps each base permutation in place, merges
/// the separately sorted remapped delta inserts, and rebuilds statistics, correlations,
/// predicate patterns, reifier index, and generation metadata for the exact same
/// snapshot. Whenever any tag, ordering, or memory-admission invariant fails to hold, it
/// cleans up partial outputs and falls back cleanly to [`Store::build_compacted_reference`].
mod streaming_full {
    use super::*;
    use crate::builder::correlations;
    use crate::builder::stats_collector::{
        StatsCollector, StatsCredit, admit_vec_grow, round_pow2,
    };
    use crate::builder::{
        BuildOptions, INTERRUPT_EVERY, IndexMeta, InterruptFn, Stats, VocabCodec, has_stats,
    };
    use crate::index::PermWriter;
    use crate::vocab::{FC_BLOCK, Vocab, VocabWriter, fsst};
    use rayon::prelude::*;
    use rustc_hash::{FxHashMap, FxHashSet};
    /// Blocks sampled per key kind for FSST table training.
    const FSST_TRAIN_BLOCKS: usize = 64;
    /// Live base vocab ids decoded per chunk during the vocabulary merge.
    const VOCAB_CHUNK_IDS: usize = 4096;
    /// Delta vocab ids resolved per read-lock chunk.
    const DELTA_KEY_CHUNK: usize = 4096;
    /// Maximum delta key payload bytes resolved while holding `dvocab`'s read lock once.
    const DELTA_KEY_CHUNK_BYTES: u64 = 4 << 20;
    /// Poll `interrupt` during vocab merge every this many emitted keys or key bytes.
    const VOCAB_POLL_KEYS: u64 = 1024;
    const VOCAB_POLL_BYTES: u64 = 1 << 20;
    /// Poll `interrupt` inside checked in-place sorts every this many sift steps.
    const SORT_POLL_EVERY: u64 = 4096;
    /// Fixed `BufWriter` and scratch footprint of [`VocabWriter`] (`1 MiB` data + `8 KiB`
    /// offsets + `2 * 1 MiB` `NumWriter` kinds/values buffers + `256 B` initial `buf`).
    const VOCAB_WRITER_FIXED_BYTES: u64 = (3 << 20) + (8 << 10) + 256;
    /// Fixed entry buffer footprint of FSST [`VocabWriter`] (`FC_BLOCK * 4096 * 8 = 512 KiB`).
    const FSST_WRITER_ENTS_BYTES: u64 = (FC_BLOCK * 4096 * 8) as u64;
    /// Maximum buffered suffix bytes before FSST [`VocabWriter`] flushes a batch.
    const FSST_WRITER_BATCH_CAP: usize = 64 << 20;
    /// Conservative training scratch for `fsst-rs` 0.6.0 (`512 × 512` `usize` counters = 2 MiB +
    /// `65,536 × 16 B` candidate heap = 1 MiB + symbol/hash tables ≈ 4 MiB total).
    const FSST_TRAIN_SCRATCH_BYTES: u64 = 4 << 20;
    /// Sparse vocabulary index stride (`FC_BLOCK * IDX_BLOCKS` = `16 * 64`).
    const VOCAB_SPARSE_STRIDE: u64 = (FC_BLOCK * 64) as u64;
    /// Fixed `BufWriter` footprint of [`PermWriter`] (`1 MiB` data + `64 KiB` seg).
    const PERM_WRITER_FIXED_BYTES: u64 = (1 << 20) + (64 << 10);
    /// Heap hash table allocated by `lz4_flex` block compression (`8 KiB` U16 / `16 KiB` U32).
    const LZ4_HASH_TABLE_BYTES: u64 = 16 << 10;
    /// Fixed `BufWriter` footprint of [`crate::patterns::PatternCollector`].
    const PATTERN_WRITER_FIXED_BYTES: u64 = 1 << 20;
    /// Output writer + reader buffers used during [`crate::patterns::PatternCollector::finish`].
    const PATTERN_FINISH_WRITER_BYTES: u64 = (1 << 20) + (64 << 10);
    /// Maximum entries held in `reifiers::build`'s in-memory sort chunk (`1 << 20` keys).
    const REIFIER_SORT_CHUNK_ENTRIES: u64 = 1 << 20;

    /// Progress line emitted only after streaming full compaction completes, cleans up
    /// scratch files, and syncs the generation directory.
    pub(super) const STREAMING_FULL_COMPLETE: &str = "streaming full compaction: complete";

    const DEAD_U32: u32 = u32::MAX;
    const DEAD_U64: u64 = u64::MAX;

    pub(super) enum Outcome {
        Built(IndexMeta),
        Fallback(&'static str),
    }

    /// The streaming estimates can exceed the grant even when the spilling
    /// builder fits. Its caller cleans the scratch directory and releases the
    /// merge grant before admitting that builder against the same budget.
    /// Only streaming can enforce an independent compaction or private cap.
    pub(super) fn retry_with_builder(
        error: Error,
        store: &Store,
        o: &CompactOptions,
        bopts: &BuildOptions,
    ) -> Result<Outcome> {
        if let Error::BudgetExceeded(budget) = &error
            && budget.kind == crate::error::BudgetKind::Memory
            && bopts.memory_budget.is_some()
            && o.max_memory_bytes.is_none()
            && store.private_memory.is_none()
        {
            return Ok(Outcome::Fallback(
                "streaming merge exceeded its build allowance",
            ));
        }
        Err(error)
    }

    enum MergeAbort {
        Error(Error),
        NonMonotonic(&'static str),
    }

    enum PermStreamResult<'a> {
        Done(Perm, Option<Box<StreamingStatsCollector<'a>>>, u64),
        Fallback(&'static str),
        PeerStopped,
    }

    enum PermSortAbort {
        Error(Error),
        PeerStopped,
    }

    enum AdmitFailure {
        /// Only the non-binding merge working-set ceiling was exceeded.
        HeuristicFallback,
        /// A binding memory limit (`max_memory_bytes` or `private_memory`) refused admission.
        Binding(Error),
    }

    impl AdmitFailure {
        fn into_outcome(self, reason: &'static str) -> Result<Outcome> {
            match self {
                AdmitFailure::HeuristicFallback => Ok(Outcome::Fallback(reason)),
                AdmitFailure::Binding(e) => Err(e),
            }
        }

        fn into_merge_abort(self, reason: &'static str) -> MergeAbort {
            match self {
                AdmitFailure::HeuristicFallback => MergeAbort::NonMonotonic(reason),
                AdmitFailure::Binding(e) => MergeAbort::Error(e),
            }
        }
    }

    #[cfg(any(test, feature = "failpoints"))]
    #[derive(Default)]
    pub(super) struct PosPacingState {
        pub(super) armed: bool,
        pub(super) entered_deadline: Option<Instant>,
    }

    #[cfg(any(test, feature = "failpoints"))]
    static POS_PACING_DEADLINES: std::sync::LazyLock<Mutex<FxHashMap<usize, Instant>>> =
        std::sync::LazyLock::new(|| Mutex::new(FxHashMap::default()));

    #[cfg(any(test, feature = "failpoints"))]
    fn record_pos_pacing_deadline(store: &Store, deadline: Instant) {
        POS_PACING_DEADLINES
            .lock()
            .insert(store as *const Store as usize, deadline);
    }

    #[cfg(any(test, feature = "failpoints"))]
    impl Store {
        #[doc(hidden)]
        pub fn take_streaming_pacing_deadline(&self) -> Option<Instant> {
            POS_PACING_DEADLINES
                .lock()
                .remove(&(self as *const Store as usize))
        }
    }

    #[cfg(any(test, feature = "failpoints"))]
    std::thread_local! {
        static CURRENT_PERM: std::cell::Cell<Option<Perm>> = const { std::cell::Cell::new(None) };
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub(super) fn current_perm() -> Option<Perm> {
        CURRENT_PERM.with(|c| c.get())
    }

    #[cfg(any(test, feature = "failpoints"))]
    struct PermScopeGuard(Option<Perm>);

    #[cfg(any(test, feature = "failpoints"))]
    impl PermScopeGuard {
        fn enter(perm: Perm) -> Self {
            let prev = CURRENT_PERM.with(|c| c.replace(Some(perm)));
            Self(prev)
        }
    }

    #[cfg(any(test, feature = "failpoints"))]
    impl Drop for PermScopeGuard {
        fn drop(&mut self) {
            CURRENT_PERM.with(|c| c.set(self.0));
        }
    }

    /// Peak heap bytes of an insert-only hashbrown table holding `entries` elements of `T`,
    /// covering the final table plus the previous half-size table live during its final rehash.
    fn hash_table_peak_bytes<T>(entries: usize) -> u64 {
        if entries == 0 {
            return 0;
        }
        let cap = sparkles_budget::sizes::table_capacity(entries);
        let nominal = sparkles_budget::sizes::table_bytes_for::<T>(cap) as u64;
        nominal.saturating_add(nominal / 2)
    }

    /// Peak heap bytes of a hashbrown table subject to deletions/evictions holding up to
    /// `entries` live elements of `T`, covering tombstone-driven bucket doubling (`old` nominal
    /// table + `2x` reallocated table).
    fn hash_table_tombstone_peak_bytes<T>(entries: usize) -> u64 {
        if entries == 0 {
            return 0;
        }
        let cap = sparkles_budget::sizes::table_capacity(entries);
        let nominal = sparkles_budget::sizes::table_bytes_for::<T>(cap) as u64;
        let doubled = sparkles_budget::sizes::table_bytes_for::<T>(cap.saturating_mul(2)) as u64;
        nominal.saturating_add(doubled)
    }

    /// Exact unsigned LEB128 varint length of `v` (matching `vocab::write_varint`).
    #[inline]
    fn varint_len(mut v: u64) -> usize {
        let mut n = 1usize;
        while v >= 0x80 {
            v >>= 7;
            n += 1;
        }
        n
    }

    #[cfg(any(test, feature = "failpoints"))]
    fn take_failpoint(store: &Store, name: &'static str) -> bool {
        let hook = store.failpoints.lock().get(name).cloned();
        if let Some(h) = hook {
            h(store);
            true
        } else {
            false
        }
    }

    #[cfg(not(any(test, feature = "failpoints")))]
    fn take_failpoint(_store: &Store, _name: &'static str) -> bool {
        false
    }

    #[cfg(any(test, feature = "failpoints"))]
    fn get_failpoint(store: &Store, name: &'static str) -> Option<super::backup::Failpoint> {
        store.failpoints.lock().get(name).cloned()
    }

    /// Verify that no temporary scratch files (`*.tmp` or `tmp`) remain in the generation
    /// root before publishing, removing any stragglers with checked error propagation.
    pub(super) fn verify_no_root_scratch_files(dir: &Path) -> Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let is_scratch = name == "tmp" || name.to_str().is_some_and(|s| s.ends_with(".tmp"));
            if !is_scratch {
                continue;
            }
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            let res = if file_type.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            match res {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Removes the temporary scratch directory on explicit completion or best-effort drop.
    struct TmpDirGuard(Option<PathBuf>);

    impl TmpDirGuard {
        fn new(path: PathBuf) -> Self {
            Self(Some(path))
        }

        /// Remove the scratch directory and surface any I/O error other than `NotFound`.
        fn remove_checked(mut self) -> Result<()> {
            if let Some(path) = self.0.take() {
                match std::fs::remove_dir_all(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Ok(())
        }
    }

    impl Drop for TmpDirGuard {
        fn drop(&mut self) {
            if let Some(path) = self.0.take() {
                let _ = std::fs::remove_dir_all(path);
            }
        }
    }

    /// Remove everything streaming compaction wrote inside `dir` except `BUILDING_FILE`,
    /// so a fallback to [`Builder`] starts from a clean generation directory.
    pub(super) fn cleanup_dir_except_marker(dir: &Path) -> Result<()> {
        let rd = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        for entry in rd {
            let entry = entry?;
            if entry.file_name() == BUILDING_FILE {
                continue;
            }
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            let res = if file_type.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            match res {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Whether a raw 4-bit tag passes through full compaction unchanged (same tag and
    /// same 60-bit payload).
    #[inline]
    pub(super) const fn is_unchanged_base_tag(tag_bits: u64) -> bool {
        tag_bits == Tag::Special as u64
            || tag_bits == Tag::Bool as u64
            || tag_bits == Tag::Int as u64
            || tag_bits == Tag::Double as u64
            || tag_bits == Tag::BNode as u64
            || tag_bits == Tag::Decimal as u64
            || tag_bits == Tag::DateTime as u64
            || tag_bits == Tag::Date as u64
    }

    /// The merge visits surviving old ids in increasing order. This bounds
    /// sparse pairs by the live count, and discontinuities in the sequence
    /// of output ids by the number of new terms interleaved with survivors.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum RemapPlan {
        Dense(bool),
        Sparse,
        RankSelect,
    }

    impl RemapPlan {
        pub(super) fn choose(
            len: usize,
            live: usize,
            delta: usize,
            narrow: bool,
        ) -> Result<(Self, u64)> {
            let dense = len.checked_mul(if narrow { 4 } else { 8 });
            let sparse = live.checked_mul(size_of::<(usize, u64)>());
            let ranked = len
                .div_ceil(64)
                .checked_add(live.min(delta))
                .and_then(|n| n.checked_mul(size_of::<(u64, u64)>()));
            [
                (Self::Dense(narrow), dense),
                (Self::Sparse, sparse),
                (Self::RankSelect, ranked),
            ]
            .into_iter()
            .filter_map(|(plan, bytes)| Some((plan, bytes? as u64)))
            .filter(|&(_, bytes)| bytes <= isize::MAX as u64)
            .min_by_key(|&(_, bytes)| bytes)
            .ok_or_else(|| Error::invalid("vocabulary remap size overflow"))
        }

        pub(super) fn allocate(self, len: usize, live: usize, delta: usize) -> RemapTable {
            match self {
                Self::Dense(narrow) => RemapTable::new(len, narrow),
                Self::Sparse => RemapTable::Sparse(Vec::with_capacity(live)),
                Self::RankSelect => RemapTable::RankSelect {
                    ranks: vec![(0, 0); len.div_ceil(64)],
                    gaps: Vec::with_capacity(live.min(delta)),
                    count: 0,
                },
            }
        }
    }

    pub(super) enum RemapTable {
        U32(Vec<u32>),
        U64(Vec<u64>),
        Sparse(Vec<(usize, u64)>),
        RankSelect {
            // Per word, the live mask and the number of survivors before it.
            ranks: Vec<(u64, u64)>,
            // Select the output id by adding the cumulative gap at this rank.
            gaps: Vec<(u64, u64)>,
            count: u64,
        },
    }

    impl RemapTable {
        pub(super) fn new(len: usize, use_u32: bool) -> Self {
            if use_u32 {
                RemapTable::U32(vec![DEAD_U32; len])
            } else {
                RemapTable::U64(vec![DEAD_U64; len])
            }
        }

        #[inline]
        pub(super) fn set(&mut self, old: usize, new_id: u64) {
            match self {
                RemapTable::U32(v) => v[old] = new_id as u32,
                RemapTable::U64(v) => v[old] = new_id,
                Self::Sparse(pairs) => pairs.push((old, new_id)),
                Self::RankSelect { ranks, gaps, count } => {
                    let (mask, prefix) = &mut ranks[old / 64];
                    if *mask == 0 {
                        *prefix = *count;
                    }
                    *mask |= 1u64 << (old % 64);
                    let gap = new_id - *count;
                    if gaps.last().map_or(0, |p| p.1) != gap {
                        gaps.push((*count, gap));
                    }
                    *count += 1;
                }
            }
        }

        #[inline]
        pub(super) fn get(&self, old: usize) -> Option<u64> {
            match self {
                RemapTable::U32(v) => v
                    .get(old)
                    .copied()
                    .filter(|&x| x != DEAD_U32)
                    .map(u64::from),
                RemapTable::U64(v) => v.get(old).copied().filter(|&x| x != DEAD_U64),
                Self::Sparse(pairs) => pairs
                    .binary_search_by_key(&old, |p| p.0)
                    .ok()
                    .map(|i| pairs[i].1),
                Self::RankSelect { ranks, gaps, .. } => {
                    let &(mask, prefix) = ranks.get(old / 64)?;
                    let bit = 1u64 << (old % 64);
                    if mask & bit == 0 {
                        return None;
                    }
                    let rank = prefix + u64::from((mask & (bit - 1)).count_ones());
                    let i = gaps.partition_point(|p| p.0 <= rank);
                    Some(rank + if i == 0 { 0 } else { gaps[i - 1].1 })
                }
            }
        }

        /// Verify that every live base vocabulary id maps to a valid 60-bit payload in
        /// strictly increasing order.
        pub(super) fn is_strictly_monotonic_for(
            &self,
            live_bits: &[u64],
            len: usize,
            check: &dyn Fn() -> Result<()>,
        ) -> Result<bool> {
            let mut prev: Option<u64> = None;
            for (w_idx, &word) in live_bits.iter().enumerate() {
                if w_idx.is_multiple_of(64) {
                    check()?;
                }
                let mut w = word;
                while w != 0 {
                    let bit = w.trailing_zeros() as usize;
                    w &= w - 1;
                    let old = w_idx * 64 + bit;
                    if old >= len {
                        return Ok(false);
                    }
                    let Some(new_id) = self.get(old) else {
                        return Ok(false);
                    };
                    if new_id > crate::id::PAYLOAD_MASK {
                        return Ok(false);
                    }
                    if prev.is_some_and(|p| new_id <= p) {
                        return Ok(false);
                    }
                    prev = Some(new_id);
                }
            }
            Ok(true)
        }

        /// Translate one id from a surviving base quad; returns `None` for any unmapped
        /// or non-monotonic tag.
        #[inline]
        pub(super) fn remap_base_id(
            &self,
            source: crate::vocab::VocabIds,
            raw: u64,
        ) -> Option<u64> {
            let tag_bits = raw >> crate::id::PAYLOAD_BITS;
            if tag_bits == Tag::Vocab as u64 {
                let new_payload = self.get(source.rank(Id(raw))?.0 as usize)?;
                crate::vocab::VocabRank(new_payload)
                    .format5_id()
                    .map(|id| id.0)
            } else if is_unchanged_base_tag(tag_bits) {
                Some(raw)
            } else {
                None
            }
        }

        #[inline]
        pub(super) fn remap_base_key(&self, source: crate::vocab::VocabIds, k: Key) -> Option<Key> {
            Some([
                self.remap_base_id(source.clone(), k[0])?,
                self.remap_base_id(source.clone(), k[1])?,
                self.remap_base_id(source.clone(), k[2])?,
                self.remap_base_id(source.clone(), k[3])?,
            ])
        }

        #[inline]
        fn remap_delta_id(
            &self,
            source: crate::vocab::VocabIds,
            delta_remap: &FxHashMap<u64, u64>,
            raw: u64,
        ) -> Option<u64> {
            let tag_bits = raw >> crate::id::PAYLOAD_BITS;
            if tag_bits == Tag::Vocab as u64 {
                let new_payload = self.get(source.rank(Id(raw))?.0 as usize)?;
                crate::vocab::VocabRank(new_payload)
                    .format5_id()
                    .map(|id| id.0)
            } else if tag_bits == Tag::Delta as u64 {
                let new_payload = *delta_remap.get(&(raw & crate::id::PAYLOAD_MASK))?;
                crate::vocab::VocabRank(new_payload)
                    .format5_id()
                    .map(|id| id.0)
            } else if is_unchanged_base_tag(tag_bits) {
                Some(raw)
            } else {
                None
            }
        }
    }

    /// Memory admission tracker for streaming compaction working sets.
    ///
    /// Separates the non-binding merge ceiling (which may fall
    /// back to `Builder`) from binding limits (`store.opts.max_memory_bytes` and
    /// `store.private_memory`, whose refusals return `Error::BudgetExceeded`).
    pub(super) struct StreamingMemory {
        heuristic_limit: u64,
        binding_limit: Option<u64>,
        used: u64,
        lease: Option<sparkles_budget::MemoryLease>,
    }

    impl StreamingMemory {
        pub(super) fn new(
            heuristic_limit: u64,
            binding_limit: Option<u64>,
            private_memory: Option<&Mutex<sparkles_budget::LiveCredit>>,
        ) -> Result<Self> {
            let lease = match private_memory {
                Some(pm) => Some(
                    pm.lock()
                        .parent()
                        .reserve(0)
                        .map_err(crate::access::preparation::parent_error)?,
                ),
                None => None,
            };
            Ok(StreamingMemory {
                heuristic_limit,
                binding_limit,
                used: 0,
                lease,
            })
        }

        fn has_binding(&self) -> bool {
            self.binding_limit.is_some() || self.lease.is_some()
        }

        fn effective_limit(&self) -> u64 {
            self.binding_limit
                .map_or(self.heuristic_limit, |b| self.heuristic_limit.min(b))
        }

        fn available(&self) -> u64 {
            self.effective_limit().saturating_sub(self.used)
        }

        fn try_admit(&mut self, bytes: u64) -> std::result::Result<(), AdmitFailure> {
            if bytes == 0 {
                return Ok(());
            }
            let Some(next) = self.used.checked_add(bytes) else {
                if let Some(limit) = self.binding_limit {
                    return Err(AdmitFailure::Binding(Error::BudgetExceeded(
                        crate::error::Budget {
                            kind: crate::error::BudgetKind::Memory,
                            limit,
                            requested: u64::MAX,
                        },
                    )));
                }
                if let Some(lease) = &mut self.lease
                    && let Err(e) = lease.try_grow(bytes)
                {
                    return Err(AdmitFailure::Binding(
                        crate::access::preparation::parent_error(e),
                    ));
                }
                return Err(AdmitFailure::HeuristicFallback);
            };
            if let Some(limit) = self.binding_limit
                && next > limit
            {
                return Err(AdmitFailure::Binding(Error::BudgetExceeded(
                    crate::error::Budget {
                        kind: crate::error::BudgetKind::Memory,
                        limit,
                        requested: next,
                    },
                )));
            }
            if let Some(lease) = &mut self.lease {
                lease.try_grow(bytes).map_err(|e| {
                    AdmitFailure::Binding(crate::access::preparation::parent_error(e))
                })?;
            }
            if next > self.heuristic_limit {
                if let Some(lease) = &mut self.lease {
                    let _ = lease.shrink(bytes);
                }
                return Err(AdmitFailure::HeuristicFallback);
            }
            self.used = next;
            Ok(())
        }

        fn release(&mut self, bytes: u64) {
            let drop_bytes = bytes.min(self.used);
            self.used -= drop_bytes;
            if let Some(lease) = &mut self.lease {
                let _ = lease.shrink(drop_bytes);
            }
        }

        /// Charge `bytes` against binding memory limits only (`CompactOptions::max_memory_bytes`,
        /// explicit `BuildOptions::memory_budget`, and `private_memory`), returning `Ok(false)`
        /// when no binding limit is active.
        pub(super) fn try_admit_binding_only(&mut self, bytes: u64) -> Result<bool> {
            if bytes == 0 || !self.has_binding() {
                return Ok(false);
            }
            let Some(next) = self.used.checked_add(bytes) else {
                if let Some(limit) = self.binding_limit {
                    return Err(Error::BudgetExceeded(crate::error::Budget {
                        kind: crate::error::BudgetKind::Memory,
                        limit,
                        requested: u64::MAX,
                    }));
                }
                if let Some(lease) = &mut self.lease {
                    lease
                        .try_grow(bytes)
                        .map_err(crate::access::preparation::parent_error)?;
                }
                return Ok(false);
            };
            if let Some(limit) = self.binding_limit
                && next > limit
            {
                return Err(Error::BudgetExceeded(crate::error::Budget {
                    kind: crate::error::BudgetKind::Memory,
                    limit,
                    requested: next,
                }));
            }
            if let Some(lease) = &mut self.lease {
                lease
                    .try_grow(bytes)
                    .map_err(crate::access::preparation::parent_error)?;
            }
            self.used = next;
            Ok(true)
        }
    }

    /// RAII guard that releases admitted bytes back to [`StreamingMemory`] on drop.
    struct AdmitGuard<'a> {
        mem: &'a Mutex<StreamingMemory>,
        bytes: u64,
    }

    impl<'a> AdmitGuard<'a> {
        fn new(mem: &'a Mutex<StreamingMemory>) -> Self {
            Self { mem, bytes: 0 }
        }

        fn try_admit(&mut self, bytes: u64) -> std::result::Result<(), AdmitFailure> {
            if bytes == 0 {
                return Ok(());
            }
            self.mem.lock().try_admit(bytes)?;
            self.bytes = self.bytes.saturating_add(bytes);
            Ok(())
        }

        fn try_admit_binding_only(&mut self, bytes: u64) -> Result<()> {
            if self.mem.lock().try_admit_binding_only(bytes)? {
                self.bytes = self.bytes.saturating_add(bytes);
            }
            Ok(())
        }

        fn transfer_to(&mut self, dst: &mut AdmitGuard<'a>) {
            let moved = std::mem::take(&mut self.bytes);
            dst.bytes = dst.bytes.saturating_add(moved);
        }

        fn release_some(&mut self, bytes: u64) {
            let drop_bytes = bytes.min(self.bytes);
            if drop_bytes > 0 {
                self.mem.lock().release(drop_bytes);
                self.bytes -= drop_bytes;
            }
        }

        fn release_all(&mut self) {
            let all = std::mem::take(&mut self.bytes);
            if all > 0 {
                self.mem.lock().release(all);
            }
        }
    }

    impl Drop for AdmitGuard<'_> {
        fn drop(&mut self) {
            self.release_all();
        }
    }

    /// Checked in-place sort polling `interrupt` every [`SORT_POLL_EVERY`] sift steps.
    fn sort_checked_interrupted<T: Ord>(values: &mut [T], interrupt: &InterruptFn) -> Result<()> {
        let mut steps = 0u64;
        sparkles_budget::sort_checked(values, || {
            steps += 1;
            if steps.is_multiple_of(SORT_POLL_EVERY) {
                interrupt()?;
            }
            Ok(())
        })
    }

    #[inline]
    fn poll_vocab_work(
        keys: &mut u64,
        bytes: &mut u64,
        key_len: usize,
        interrupt: &InterruptFn,
    ) -> std::result::Result<(), MergeAbort> {
        *keys += 1;
        *bytes = bytes.saturating_add(key_len as u64);
        if *keys >= VOCAB_POLL_KEYS || *bytes >= VOCAB_POLL_BYTES {
            *keys = 0;
            *bytes = 0;
            interrupt().map_err(MergeAbort::Error)?;
        }
        Ok(())
    }

    #[inline]
    fn bit_is_set(bits: &[u64], id: usize) -> bool {
        (bits[id >> 6] >> (id & 63)) & 1 != 0
    }

    #[inline]
    fn set_bit(bits: &mut [u64], id: usize) {
        bits[id >> 6] |= 1u64 << (id & 63);
    }

    type StreamingStatsCollector<'a> = StatsCollector<AdmitGuard<'a>>;

    impl StatsCredit for AdmitGuard<'_> {
        type Failure = AdmitFailure;

        fn try_admit(&mut self, bytes: u64) -> std::result::Result<(), AdmitFailure> {
            self.try_admit(bytes)
        }

        fn release_some(&mut self, bytes: u64) {
            self.release_some(bytes);
        }
    }

    /// Train an FSST encoder on bounded suffix samples of the live base vocabulary and
    /// live delta keys, charging all sample, prefix, and decoder scratch to `mem`.
    fn train_fsst_encoder(
        vocab: &Vocab,
        live_base: &[u64],
        base_vocab_len: usize,
        delta_entries: &[(Vec<u8>, u64)],
        mem: &Mutex<StreamingMemory>,
        read_ahead: bool,
        interrupt: &InterruptFn,
    ) -> std::result::Result<fsst::Encoder, MergeAbort> {
        let mut scratch_guard = AdmitGuard::new(mem);
        let ids_cap = FSST_TRAIN_BLOCKS * FC_BLOCK;
        let ids_bytes = (ids_cap as u64).saturating_mul(8);
        scratch_guard
            .try_admit(ids_bytes)
            .map_err(|f| f.into_merge_abort("memory budget exceeded training FSST encoder"))?;
        let mut ids = Vec::with_capacity(ids_cap);

        let mut samples: [Vec<Vec<u8>>; 2] = [Vec::new(), Vec::new()];
        let mut samples_cap_bytes = [0u64; 2];
        let mut sample_bytes = [0usize; 2];
        let split = (vocab.first_triple() as usize).min(base_vocab_len);
        let ranges = [(0usize, split, 0usize), (split, base_vocab_len, 1usize)];
        for (lo, hi, kind) in ranges {
            interrupt().map_err(MergeAbort::Error)?;
            if lo >= hi {
                continue;
            }
            let first_blk = lo / FC_BLOCK;
            let end_blk = hi.div_ceil(FC_BLOCK);
            let n_blks = end_blk.saturating_sub(first_blk);
            let step = n_blks.div_ceil(FSST_TRAIN_BLOCKS).max(1);
            ids.clear();
            let mut blk = first_blk;
            while blk < end_blk {
                let b_lo = (blk * FC_BLOCK).max(lo);
                let b_hi = ((blk + 1) * FC_BLOCK).min(hi);
                for id in b_lo..b_hi {
                    if bit_is_set(live_base, id) {
                        ids.push(id as u64);
                    }
                }
                blk += step;
            }
            if ids.is_empty() {
                continue;
            }
            let mut prev: Vec<u8> = Vec::new();
            let mut prev_cap_bytes = 0u64;
            let mut count_in_group = 0usize;
            let mut decoder_guard = AdmitGuard::new(mem);
            let mut decoder_admitted = 0u64;
            vocab.get_sorted_checked_in(
                &ids,
                &mut Vec::new(),
                read_ahead,
                |new_cap| -> std::result::Result<(), MergeAbort> {
                    let target = new_cap as u64;
                    if target > decoder_admitted {
                        // Model simultaneous old + new buffer overlap while Vec reallocates.
                        decoder_guard.try_admit(target).map_err(|f| {
                            f.into_merge_abort(
                                "memory budget exceeded decoding vocabulary for FSST training",
                            )
                        })?;
                        let old = decoder_admitted;
                        decoder_admitted = target;
                        decoder_guard.release_some(old);
                    }
                    Ok(())
                },
                |_, key| -> std::result::Result<(), MergeAbort> {
                    if sample_bytes[kind] >= fsst::TRAIN_BYTES {
                        return Ok(());
                    }
                    if usize::from(!fsst::is_first_kind(key)) != kind {
                        return Ok(());
                    }
                    if count_in_group > 0 && !prev.is_empty() {
                        let shared = prev.iter().zip(key).take_while(|(a, b)| a == b).count();
                        let suffix = &key[shared..];
                        let rem = fsst::TRAIN_BYTES.saturating_sub(sample_bytes[kind]);
                        let take = suffix.len().min(rem);
                        if take > 0 {
                            admit_vec_grow(
                                &mut samples[kind],
                                &mut samples_cap_bytes[kind],
                                &mut scratch_guard,
                                1,
                            )
                            .map_err(|f| {
                                f.into_merge_abort("memory budget exceeded collecting FSST samples")
                            })?;
                            scratch_guard.try_admit(take as u64).map_err(|f| {
                                f.into_merge_abort("memory budget exceeded collecting FSST samples")
                            })?;
                            let mut copy = Vec::with_capacity(take);
                            copy.extend_from_slice(&suffix[..take]);
                            sample_bytes[kind] += take;
                            samples[kind].push(copy);
                        }
                    }
                    let prev_take = key.len().min(fsst::TRAIN_BYTES);
                    prev.clear();
                    admit_vec_grow(
                        &mut prev,
                        &mut prev_cap_bytes,
                        &mut scratch_guard,
                        prev_take,
                    )
                    .map_err(|f| {
                        f.into_merge_abort("memory budget exceeded collecting FSST samples")
                    })?;
                    prev.extend_from_slice(&key[..prev_take]);
                    count_in_group = (count_in_group + 1) % FC_BLOCK;
                    Ok(())
                },
            )?;
            drop(prev);
            scratch_guard.release_some(prev_cap_bytes);
            drop(decoder_guard);
        }
        drop(ids);
        scratch_guard.release_some(ids_bytes);

        // Top up from sorted live delta keys when the base sample was small.
        let mut prev_delta: [Option<&[u8]>; 2] = [None, None];
        for (i, (key, _)) in delta_entries.iter().enumerate() {
            if i.is_multiple_of(4096) {
                interrupt().map_err(MergeAbort::Error)?;
            }
            let kind = usize::from(!fsst::is_first_kind(key));
            if sample_bytes[kind] >= fsst::TRAIN_BYTES {
                continue;
            }
            if let Some(prev) = prev_delta[kind] {
                let shared = prev
                    .iter()
                    .zip(key.as_slice())
                    .take_while(|(a, b)| a == b)
                    .count();
                let suffix = &key[shared..];
                let rem = fsst::TRAIN_BYTES.saturating_sub(sample_bytes[kind]);
                let take = suffix.len().min(rem);
                if take > 0 {
                    admit_vec_grow(
                        &mut samples[kind],
                        &mut samples_cap_bytes[kind],
                        &mut scratch_guard,
                        1,
                    )
                    .map_err(|f| {
                        f.into_merge_abort("memory budget exceeded collecting FSST samples")
                    })?;
                    scratch_guard.try_admit(take as u64).map_err(|f| {
                        f.into_merge_abort("memory budget exceeded collecting FSST samples")
                    })?;
                    let mut copy = Vec::with_capacity(take);
                    copy.extend_from_slice(&suffix[..take]);
                    sample_bytes[kind] += take;
                    samples[kind].push(copy);
                }
            }
            prev_delta[kind] = Some(key.as_slice());
        }
        let ref_size = std::mem::size_of::<&[u8]>() as u64;
        let slice_vec_bytes =
            ((samples[0].len() + samples[1].len()) as u64).saturating_mul(ref_size);
        // `fsst::Encoder::train` collects a second filtered `Vec<&[u8]>` per corpus via
        // `Iterator::filter().collect()`, which grows by doubling (up to 2x `round_pow2` overlap).
        let filtered_ref_bytes = (round_pow2(samples[0].len() as u64)
            .saturating_add(round_pow2(samples[1].len() as u64)))
        .saturating_mul(ref_size)
        .saturating_mul(2);
        scratch_guard
            .try_admit(
                slice_vec_bytes
                    .saturating_add(filtered_ref_bytes)
                    .saturating_add(FSST_TRAIN_SCRATCH_BYTES),
            )
            .map_err(|f| f.into_merge_abort("memory budget exceeded training FSST encoder"))?;
        let s0: Vec<&[u8]> = samples[0].iter().map(Vec::as_slice).collect();
        let s1: Vec<&[u8]> = samples[1].iter().map(Vec::as_slice).collect();
        Ok(fsst::Encoder::train([&s0, &s1]))
    }

    #[allow(clippy::too_many_arguments)]
    fn stream_remap_perm<'a>(
        store: &Store,
        dir: &Path,
        tmp: &Path,
        g: &Generation,
        perm: Perm,
        del: &KeySet,
        base_remap: &RemapTable,
        delta_ins_quads: &[[u64; 4]],
        rdf_type: Option<u64>,
        bopts: &BuildOptions,
        pattern_budget: usize,
        mem: &'a Mutex<StreamingMemory>,
        peer_stop: &AtomicBool,
        interrupt: &InterruptFn,
        merged: &(dyn Fn(u64) + Sync),
        #[cfg(any(test, feature = "failpoints"))] pos_pacing_state: Option<&(
            Mutex<PosPacingState>,
            parking_lot::Condvar,
        )>,
    ) -> Result<PermStreamResult<'a>> {
        #[cfg(any(test, feature = "failpoints"))]
        let _perm_scope = PermScopeGuard::enter(perm);
        let check_stop = || -> Result<bool> {
            if peer_stop.load(Ordering::Acquire) {
                return Ok(true);
            }
            if let Err(e) = interrupt() {
                peer_stop.store(true, Ordering::Release);
                return Err(e);
            }
            if peer_stop.load(Ordering::Acquire) {
                return Ok(true);
            }
            Ok(false)
        };

        if check_stop()? {
            return Ok(PermStreamResult::PeerStopped);
        }
        let mut ins_keys: Vec<Key> = Vec::with_capacity(delta_ins_quads.len());
        if !delta_ins_quads.is_empty() {
            let order = perm.order();
            for (i, q) in delta_ins_quads.iter().enumerate() {
                if i.is_multiple_of(INTERRUPT_EVERY as usize) && check_stop()? {
                    return Ok(PermStreamResult::PeerStopped);
                }
                ins_keys.push([q[order[0]], q[order[1]], q[order[2]], q[order[3]]]);
            }
            let mut steps = 0u64;
            match sparkles_budget::sort_checked(&mut ins_keys, || {
                steps += 1;
                if steps.is_multiple_of(SORT_POLL_EVERY) {
                    if peer_stop.load(Ordering::Acquire) {
                        return Err(PermSortAbort::PeerStopped);
                    }
                    interrupt().map_err(PermSortAbort::Error)?;
                    if peer_stop.load(Ordering::Acquire) {
                        return Err(PermSortAbort::PeerStopped);
                    }
                }
                Ok(())
            }) {
                Ok(()) => {}
                Err(PermSortAbort::PeerStopped) => return Ok(PermStreamResult::PeerStopped),
                Err(PermSortAbort::Error(e)) => {
                    peer_stop.store(true, Ordering::Release);
                    return Err(e);
                }
            }
            ins_keys.dedup();
            if check_stop()? {
                return Ok(PermStreamResult::PeerStopped);
            }
        }
        let mut w = match PermWriter::create(dir, perm) {
            Ok(w) => w,
            Err(e) => {
                peer_stop.store(true, Ordering::Release);
                return Err(e);
            }
        };
        if perm == Perm::Pso {
            #[cfg(any(test, feature = "failpoints"))]
            if let Some((lock, cv)) = pos_pacing_state {
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut st = lock.lock();
                while st.entered_deadline.is_none() {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    cv.wait_for(&mut st, deadline - now);
                }
                let entered_deadline = st.entered_deadline;
                drop(st);
                if let Some(d) = entered_deadline {
                    record_pos_pacing_deadline(store, d);
                    store.failpoint("streaming-full-pos-pacing-enter");
                }
            }
            if take_failpoint(store, "streaming-full-mid-perm-io-error") {
                peer_stop.store(true, Ordering::Release);
                return Err(Error::Io(std::io::Error::other(
                    "injected mid-permutation io error",
                )));
            }
        }
        let mut col = has_stats(perm).then(|| {
            let mut c = StreamingStatsCollector::new(perm, rdf_type, AdmitGuard::new(mem));
            if perm == Perm::Spo && bopts.patterns {
                c.patterns = Some(crate::patterns::PatternCollector::new(tmp, pattern_budget));
            }
            c
        });
        let idx = g.perm(perm);
        let mut del_iter = del.iter().peekable();
        let mut ins_i = 0usize;
        let mut prev_base: Option<Key> = None;
        let mut last_emitted: Option<Key> = None;
        let mut emitted_since_poll = 0u64;

        enum EmitAbort {
            Error(Error),
            Fallback(&'static str),
        }

        let mut emit = |k: Key,
                        w: &mut PermWriter,
                        col: &mut Option<StreamingStatsCollector<'a>>|
         -> std::result::Result<(), EmitAbort> {
            if last_emitted == Some(k) {
                return Ok(());
            }
            debug_assert!(
                last_emitted.is_none_or(|l| l < k),
                "merged keys out of order"
            );
            last_emitted = Some(k);
            if let Some(c) = col.as_mut() {
                c.push(&k).map_err(|f| match f {
                    AdmitFailure::HeuristicFallback => {
                        EmitAbort::Fallback("memory budget exceeded collecting permutation stats")
                    }
                    AdmitFailure::Binding(e) => EmitAbort::Error(e),
                })?;
            }
            w.push(k).map_err(EmitAbort::Error)
        };

        macro_rules! try_emit {
            ($k:expr) => {
                match emit($k, &mut w, &mut col) {
                    Ok(()) => {}
                    Err(EmitAbort::Error(e)) => {
                        peer_stop.store(true, Ordering::Release);
                        return Err(e);
                    }
                    Err(EmitAbort::Fallback(why)) => {
                        peer_stop.store(true, Ordering::Release);
                        return Ok(PermStreamResult::Fallback(why));
                    }
                }
            };
        }

        if perm == Perm::Pos {
            store.failpoint("streaming-full-before-pos-loop");
            #[cfg(any(test, feature = "failpoints"))]
            if let Some((lock, _)) = pos_pacing_state {
                lock.lock().armed = true;
            }
        }
        for b in 0..idx.blocks.len() {
            if b.is_multiple_of(16) && check_stop()? {
                return Ok(PermStreamResult::PeerStopped);
            }
            let block = match idx.decode_block(b) {
                Ok(block) => block,
                Err(e) => {
                    peer_stop.store(true, Ordering::Release);
                    return Err(e);
                }
            };
            let n = block.len();
            merged(n as u64);
            let c0 = &block.cols[0][..n];
            let c1 = &block.cols[1][..n];
            let c2 = &block.cols[2][..n];
            let c3 = &block.cols[3][..n];
            let block_last = idx.blocks[b].last;
            let has_dels_in_block = del_iter.peek().is_some_and(|d| **d <= block_last);
            if !has_dels_in_block {
                for i in 0..n {
                    let old_k = [c0[i], c1[i], c2[i], c3[i]];
                    let Some(new_k) = base_remap.remap_base_key(g.vocab.ids(), old_k) else {
                        peer_stop.store(true, Ordering::Release);
                        return Ok(PermStreamResult::Fallback(
                            "base permutation holds an unmapped or non-monotonic id",
                        ));
                    };
                    if prev_base.is_some_and(|p| new_k <= p) {
                        peer_stop.store(true, Ordering::Release);
                        return Ok(PermStreamResult::Fallback(
                            "remapped base permutation is not strictly increasing",
                        ));
                    }
                    prev_base = Some(new_k);
                    while ins_i < ins_keys.len() && ins_keys[ins_i] < new_k {
                        try_emit!(ins_keys[ins_i]);
                        ins_i += 1;
                        emitted_since_poll += 1;
                        if emitted_since_poll.is_multiple_of(INTERRUPT_EVERY) && check_stop()? {
                            return Ok(PermStreamResult::PeerStopped);
                        }
                    }
                    if ins_i < ins_keys.len() && ins_keys[ins_i] == new_k {
                        ins_i += 1;
                    }
                    try_emit!(new_k);
                }
            } else {
                for i in 0..n {
                    let old_k = [c0[i], c1[i], c2[i], c3[i]];
                    if let Some(d) = del_iter.peek() {
                        if **d < old_k {
                            peer_stop.store(true, Ordering::Release);
                            return Err(Error::Corrupt(format!(
                                "{}: deleted key {d:?} is not in block {b}",
                                perm.name()
                            )));
                        }
                        if **d == old_k {
                            del_iter.next();
                            continue;
                        }
                    }
                    let Some(new_k) = base_remap.remap_base_key(g.vocab.ids(), old_k) else {
                        peer_stop.store(true, Ordering::Release);
                        return Ok(PermStreamResult::Fallback(
                            "base permutation holds an unmapped or non-monotonic id",
                        ));
                    };
                    if prev_base.is_some_and(|p| new_k <= p) {
                        peer_stop.store(true, Ordering::Release);
                        return Ok(PermStreamResult::Fallback(
                            "remapped base permutation is not strictly increasing",
                        ));
                    }
                    prev_base = Some(new_k);
                    while ins_i < ins_keys.len() && ins_keys[ins_i] < new_k {
                        try_emit!(ins_keys[ins_i]);
                        ins_i += 1;
                        emitted_since_poll += 1;
                        if emitted_since_poll.is_multiple_of(INTERRUPT_EVERY) && check_stop()? {
                            return Ok(PermStreamResult::PeerStopped);
                        }
                    }
                    if ins_i < ins_keys.len() && ins_keys[ins_i] == new_k {
                        ins_i += 1;
                    }
                    try_emit!(new_k);
                }
                if let Some(d) = del_iter.peek().filter(|d| ***d <= block_last) {
                    peer_stop.store(true, Ordering::Release);
                    return Err(Error::Corrupt(format!(
                        "{}: deleted key {d:?} is not in block {b}",
                        perm.name()
                    )));
                }
            }
        }
        if del_iter.peek().is_some() {
            peer_stop.store(true, Ordering::Release);
            return Err(Error::Corrupt(format!(
                "{}: deleted keys past the last block",
                perm.name()
            )));
        }
        while ins_i < ins_keys.len() {
            if emitted_since_poll.is_multiple_of(INTERRUPT_EVERY) && check_stop()? {
                return Ok(PermStreamResult::PeerStopped);
            }
            try_emit!(ins_keys[ins_i]);
            ins_i += 1;
            emitted_since_poll += 1;
        }
        if let Some(c) = col.as_mut() {
            match c.flush() {
                Ok(()) => {}
                Err(AdmitFailure::HeuristicFallback) => {
                    peer_stop.store(true, Ordering::Release);
                    return Ok(PermStreamResult::Fallback(
                        "memory budget exceeded finalizing permutation stats",
                    ));
                }
                Err(AdmitFailure::Binding(e)) => {
                    peer_stop.store(true, Ordering::Release);
                    return Err(e);
                }
            }
        }
        let rows = match w.finish(dir, perm) {
            Ok(rows) => rows,
            Err(e) => {
                peer_stop.store(true, Ordering::Release);
                return Err(e);
            }
        };
        if perm == Perm::Spo {
            store.failpoint("streaming-full-after-spo-finish");
        }
        Ok(PermStreamResult::Done(perm, col.map(Box::new), rows))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_build(
        store: &Store,
        snap: &Snapshot,
        dir: &Path,
        next_bnode: u64,
        o: &CompactOptions,
        bopts: &BuildOptions,
        peer_stop: &AtomicBool,
        interrupt: &InterruptFn,
        #[cfg(any(test, feature = "failpoints"))] pos_pacing_state: Option<&(
            Mutex<PosPacingState>,
            parking_lot::Condvar,
        )>,
    ) -> Result<Outcome> {
        interrupt()?;
        if snap.mask.is_some() {
            return Ok(Outcome::Fallback("snapshot carries a visibility mask"));
        }
        let g = &snap.generation;
        let Ok(base_vocab_len) = usize::try_from(g.vocab.len()) else {
            return Ok(Outcome::Fallback("base vocabulary length exceeds usize"));
        };
        if g.vocab.len() > crate::id::PAYLOAD_MASK {
            return Ok(Outcome::Fallback("base vocabulary exceeds 60-bit payload"));
        }

        let heuristic_limit = if bopts.memory_budget.is_some() {
            crate::builder::merge_memory_bytes_checked(bopts)?
        } else {
            crate::builder::merge_memory_bytes_checked(bopts).unwrap_or(0)
        };
        let binding_limit = match (o.max_memory_bytes, bopts.memory_budget) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let mem = Mutex::new(StreamingMemory::new(
            heuristic_limit,
            binding_limit,
            store.private_memory.as_ref(),
        )?);
        if g.perm(Perm::Spo).blocks.is_empty() && !mem.lock().has_binding() {
            return Ok(Outcome::Fallback("base generation has no blocks to remap"));
        }

        // ---- 1. Liveness scan (tombstones subtracted before translation) & tag proof ----
        let bitset_words = base_vocab_len.div_ceil(64);
        let bitset_bytes = (bitset_words as u64)
            .checked_mul(8)
            .ok_or_else(|| Error::invalid("vocabulary bitset size overflow"))?;
        let mut bitset_guard = AdmitGuard::new(&mem);
        if let Err(abort) = bitset_guard.try_admit(bitset_bytes) {
            return abort.into_outcome("memory budget exceeded by base vocabulary liveness bitset");
        }
        let mut live_base = vec![0u64; bitset_words];
        let mut surviving_base_quads = 0u64;
        {
            let spo = g.perm(Perm::Spo);
            let max_spo_rows = spo.blocks.iter().map(|b| b.rows as u64).max().unwrap_or(0);
            let mut spo_decode_guard = AdmitGuard::new(&mem);
            // Decoded 4-column block (32 B/row) plus 3x non-pow2 growth bound on thread-local
            // LZ4/varint decode scratch (`10 B/row`).
            let spo_decode_bytes = max_spo_rows
                .saturating_mul(32)
                .saturating_add(max_spo_rows.saturating_mul(10).saturating_mul(3));
            if let Err(abort) = spo_decode_guard.try_admit(spo_decode_bytes) {
                return abort.into_outcome("memory budget exceeded by SPO liveness decode buffer");
            }
            let mut del = snap.delta.del[Perm::Spo.index()].iter().peekable();
            for b in 0..spo.blocks.len() {
                if b.is_multiple_of(16) {
                    interrupt()?;
                }
                let block = spo.decode_block(b)?;
                let n = block.len();
                let c0 = &block.cols[0][..n];
                let c1 = &block.cols[1][..n];
                let c2 = &block.cols[2][..n];
                let c3 = &block.cols[3][..n];
                let block_last = spo.blocks[b].last;
                let has_dels = del.peek().is_some_and(|d| **d <= block_last);
                for i in 0..n {
                    let k = [c0[i], c1[i], c2[i], c3[i]];
                    if has_dels && let Some(d) = del.peek() {
                        if **d < k {
                            return Err(Error::Corrupt(format!(
                                "spo: deleted key {d:?} is not in block {b}"
                            )));
                        }
                        if **d == k {
                            del.next();
                            continue;
                        }
                    }
                    surviving_base_quads += 1;
                    for raw in k {
                        let tag_bits = raw >> crate::id::PAYLOAD_BITS;
                        if tag_bits == Tag::Vocab as u64 {
                            let rank = g.vocab.rank(Id(raw)).ok_or_else(|| {
                                Error::Corrupt(format!("dangling id {:?}", Id(raw)))
                            })?;
                            set_bit(&mut live_base, rank.0 as usize);
                        } else if !is_unchanged_base_tag(tag_bits) {
                            return Ok(Outcome::Fallback(
                                "base permutation contains a non-monotonic or unsupported tag",
                            ));
                        }
                    }
                }
                if has_dels && let Some(d) = del.peek().filter(|d| ***d <= block_last) {
                    return Err(Error::Corrupt(format!(
                        "spo: deleted key {d:?} is not in block {b}"
                    )));
                }
            }
            if del.peek().is_some() {
                return Err(Error::Corrupt(
                    "spo: deleted keys past the last block".into(),
                ));
            }
        }

        // Collect live vocab & delta ids referenced by delta inserts, pre-admitting table
        // growth BEFORE reallocating `live_delta_set`.
        let delta_ins_spo = &snap.delta.ins[Perm::Spo.index()];
        let delta_ins_count = delta_ins_spo.len() as u64;
        let mut live_delta_set: FxHashSet<u64> = FxHashSet::default();
        let mut delta_set_guard = AdmitGuard::new(&mem);
        let mut delta_set_cap_bytes = 0u64;
        for (i, k) in delta_ins_spo.iter().enumerate() {
            if i.is_multiple_of(4096) {
                interrupt()?;
            }
            for &raw in k {
                let tag_bits = raw >> crate::id::PAYLOAD_BITS;
                if tag_bits == Tag::Vocab as u64 {
                    let rank = g
                        .vocab
                        .rank(Id(raw))
                        .ok_or_else(|| Error::Corrupt(format!("dangling id {:?}", Id(raw))))?;
                    set_bit(&mut live_base, rank.0 as usize);
                } else if tag_bits == Tag::Delta as u64 {
                    let payload = raw & crate::id::PAYLOAD_MASK;
                    if payload >= snap.dvocab_len {
                        return Err(Error::Corrupt(format!("dangling id {:?}", Id(raw))));
                    }
                    if !live_delta_set.contains(&payload) {
                        let old_cap = live_delta_set.capacity();
                        if live_delta_set.len() == old_cap {
                            let next_cap = sparkles_budget::sizes::table_grown(
                                old_cap,
                                live_delta_set.len(),
                                1,
                            );
                            let next_bytes =
                                sparkles_budget::sizes::table_bytes_for::<u64>(next_cap) as u64;
                            if let Err(abort) = delta_set_guard.try_admit(next_bytes) {
                                return abort.into_outcome(
                                    "memory budget exceeded collecting live delta terms",
                                );
                            }
                            live_delta_set.reserve(1);
                            delta_set_guard.release_some(delta_set_cap_bytes);
                            delta_set_cap_bytes = next_bytes;
                        }
                        live_delta_set.insert(payload);
                    }
                } else if !is_unchanged_base_tag(tag_bits) {
                    return Ok(Outcome::Fallback(
                        "delta insert contains an unsupported tag",
                    ));
                }
            }
        }

        // Pre-admit `live_delta_ids` while `live_delta_set` is still resident, then drain and
        // release the hash set.
        let live_delta_count = live_delta_set.len() as u64;
        let ids_bytes = live_delta_count.saturating_mul(8);
        let mut live_delta_ids_guard = AdmitGuard::new(&mem);
        if let Err(abort) = live_delta_ids_guard.try_admit(ids_bytes) {
            return abort.into_outcome("memory budget exceeded by live delta id list");
        }
        let mut live_delta_ids: Vec<u64> = Vec::with_capacity(live_delta_set.len());
        live_delta_ids.extend(live_delta_set);
        drop(delta_set_guard);
        sort_checked_interrupted(&mut live_delta_ids, interrupt)?;

        // Resolve live delta keys in chunks bounded by both key count and payload bytes,
        // pre-admitting each key's bytes BEFORE copying it out of `dvocab`.
        let entry_overhead = std::mem::size_of::<(Vec<u8>, u64)>() as u64;
        let mut delta_entries_guard = AdmitGuard::new(&mem);
        if let Err(abort) =
            delta_entries_guard.try_admit(live_delta_count.saturating_mul(entry_overhead))
        {
            return abort.into_outcome("memory budget exceeded by live delta entries");
        }
        let mut delta_entries: Vec<(Vec<u8>, u64)> = Vec::with_capacity(live_delta_ids.len());
        let mut resolve_idx = 0usize;
        while resolve_idx < live_delta_ids.len() {
            interrupt()?;
            enum ResolveStop {
                Done,
                EmptyKey,
                Admit(AdmitFailure),
                Error(Error),
            }
            let stop = g.dvocab.with(|d| {
                let mut chunk_count = 0usize;
                let mut chunk_bytes = 0u64;
                while resolve_idx < live_delta_ids.len() {
                    let did = live_delta_ids[resolve_idx];
                    let Some(key) = d.get(did) else {
                        return ResolveStop::Error(Error::Corrupt(format!(
                            "dangling id {:?}",
                            Id::delta(did)
                        )));
                    };
                    if key.is_empty() {
                        return ResolveStop::EmptyKey;
                    }
                    let klen = key.len() as u64;
                    if let Err(abort) = delta_entries_guard.try_admit(klen) {
                        return ResolveStop::Admit(abort);
                    }
                    let mut copy = Vec::with_capacity(key.len());
                    copy.extend_from_slice(key);
                    delta_entries.push((copy, did));
                    resolve_idx += 1;
                    chunk_count += 1;
                    chunk_bytes = chunk_bytes.saturating_add(klen);
                    if chunk_count >= DELTA_KEY_CHUNK || chunk_bytes >= DELTA_KEY_CHUNK_BYTES {
                        break;
                    }
                }
                ResolveStop::Done
            });
            match stop {
                ResolveStop::Done => {}
                ResolveStop::EmptyKey => {
                    return Ok(Outcome::Fallback("delta vocabulary contains an empty key"));
                }
                ResolveStop::Admit(abort) => {
                    return abort.into_outcome("memory budget exceeded by live delta key bytes");
                }
                ResolveStop::Error(e) => return Err(e),
            }
        }
        drop(live_delta_ids);
        drop(live_delta_ids_guard);
        sort_checked_interrupted(&mut delta_entries, interrupt)?;

        // Pre-check memory admission for remap tables, vocabulary writer, and at least one
        // permutation worker BEFORE creating any files in `dir`.
        let mut live_base_count = 0u64;
        for words in live_base.chunks(4096) {
            interrupt()?;
            live_base_count += words.iter().map(|w| u64::from(w.count_ones())).sum::<u64>();
        }
        let max_new_terms = live_base_count
            .checked_add(live_delta_count)
            .ok_or_else(|| Error::invalid("merged vocabulary length overflow"))?;
        let use_u32 = max_new_terms < u64::from(DEAD_U32);
        let (remap_plan, base_remap_bytes) = RemapPlan::choose(
            base_vocab_len,
            live_base_count as usize,
            live_delta_count as usize,
            use_u32,
        )?;
        let delta_remap_bytes = if live_delta_count == 0 {
            0
        } else {
            sparkles_budget::sizes::table_bytes_for::<(u64, u64)>(
                sparkles_budget::sizes::table_capacity(live_delta_count as usize),
            ) as u64
        };
        let delta_ins_quads_bytes = delta_ins_count.saturating_mul(32);
        let one_perm_delta_bytes = delta_ins_count.saturating_mul(32);

        let est_rows = surviving_base_quads.saturating_add(delta_ins_count);
        let max_base_block_rows = Perm::ALL
            .iter()
            .flat_map(|&p| g.perm(p).blocks.iter().map(|b| b.rows as u64))
            .max()
            .unwrap_or(0);
        let writer_block_rows = est_rows.min(crate::index::BLOCK_ROWS as u64);
        // Four output columns grow via Vec doubling (1.5x peak during reallocation).
        let writer_buf_bytes = round_pow2(writer_block_rows).saturating_mul(48);
        // Exact worst-case LZ4 frame size (`get_maximum_output_size(seg_rows * 10) + 4`),
        // pinned LZ4 heap hash table (`LZ4_HASH_TABLE_BYTES`), and 3x non-pow2 growth bounds
        // for `scratch`, accumulated `enc`, and `lens` vectors.
        let seg_rows = writer_block_rows.min(crate::index::SEG_ROWS as u64) as usize;
        let seg_max_varints = seg_rows.saturating_mul(10);
        let seg_max_frame = if seg_rows == 0 {
            0
        } else {
            (lz4_flex::block::get_maximum_output_size(seg_max_varints) + 4) as u64
        };
        let n_segs = writer_block_rows.div_ceil(crate::index::SEG_ROWS as u64);
        let total_enc_len = n_segs.saturating_mul(seg_max_frame);
        let writer_encode_bytes = (seg_max_varints as u64)
            .saturating_mul(3)
            .saturating_add(total_enc_len.saturating_mul(3))
            .saturating_add(seg_max_frame)
            .saturating_add(LZ4_HASH_TABLE_BYTES)
            .saturating_add(n_segs.saturating_mul(16).saturating_mul(3));
        let raw_meta_bytes = est_rows
            .div_ceil(crate::index::BLOCK_ROWS as u64)
            .saturating_mul(crate::index::META_BYTES as u64);
        let perm_meta_bytes = raw_meta_bytes.saturating_mul(3);
        // Decoded 4-column block (32 B/row) plus 3x non-pow2 growth bound on thread-local
        // LZ4/varint decode scratch (`10 B/row`).
        let decode_block_bytes = max_base_block_rows
            .saturating_mul(32)
            .saturating_add(max_base_block_rows.saturating_mul(10).saturating_mul(3));
        let one_perm_worker_bytes = PERM_WRITER_FIXED_BYTES
            .saturating_add(writer_buf_bytes)
            .saturating_add(writer_encode_bytes)
            .saturating_add(perm_meta_bytes)
            .saturating_add(decode_block_bytes)
            .saturating_add(one_perm_delta_bytes);
        let spo_pattern_fixed_bytes = if bopts.patterns {
            PATTERN_WRITER_FIXED_BYTES
        } else {
            0
        };

        let mut base_remap_guard = AdmitGuard::new(&mem);
        if let Err(abort) = base_remap_guard.try_admit(base_remap_bytes) {
            return abort.into_outcome("memory budget exceeded by vocabulary remap table");
        }
        let mut delta_remap_guard = AdmitGuard::new(&mem);
        if let Err(abort) = delta_remap_guard.try_admit(delta_remap_bytes) {
            return abort.into_outcome("memory budget exceeded by delta vocabulary remap table");
        }

        let codec = bopts.vocab_codec.unwrap_or_default();
        let vocab_num_meta_bytes = max_new_terms.div_ceil(FC_BLOCK as u64).saturating_mul(16);
        let vocab_writer_fixed_bytes = VOCAB_WRITER_FIXED_BYTES
            .saturating_add(vocab_num_meta_bytes)
            .saturating_add(if codec == VocabCodec::Fsst {
                FSST_WRITER_ENTS_BYTES
            } else {
                0
            });
        let id_chunk_bytes = (VOCAB_CHUNK_IDS as u64).saturating_mul(8);
        let mut vocab_writer_guard = AdmitGuard::new(&mem);
        if let Err(abort) = vocab_writer_guard.try_admit(vocab_writer_fixed_bytes) {
            return abort.into_outcome("memory budget exceeded by vocabulary writer buffers");
        }
        let mut id_chunk_guard = AdmitGuard::new(&mem);
        if let Err(abort) = id_chunk_guard.try_admit(id_chunk_bytes) {
            return abort.into_outcome("memory budget exceeded by vocabulary chunk buffer");
        }

        // Verify that the minimum permutation phase footprint (base remap + translated delta
        // inserts + 1 permutation worker + SPO pattern BufWriter) fits before creating files.
        let perm_phase_min = base_remap_bytes
            .saturating_add(delta_ins_quads_bytes)
            .saturating_add(one_perm_worker_bytes)
            .saturating_add(spo_pattern_fixed_bytes);
        {
            let mut m = mem.lock();
            if perm_phase_min > m.used {
                let probe = perm_phase_min - m.used;
                if let Err(abort) = m.try_admit(probe) {
                    return abort
                        .into_outcome("memory budget exceeded by permutation worker working set");
                }
                m.release(probe);
            }
        }

        // ---- 2. Merge live base vocab with sorted live delta keys ----
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join("tmp");
        std::fs::create_dir_all(&tmp)?;
        let tmp_guard = TmpDirGuard::new(tmp.clone());

        if let Some(p) = &o.progress {
            p(&format!(
                "streaming full compaction: merging vocabulary ({surviving_base_quads} base quads, {delta_ins_count} delta inserts)"
            ));
        }
        interrupt()?;

        // Neither FSST training nor the merge reserves the block list for
        // sparse read-ahead. Skip speculative hints in both under a binding limit.
        let read_ahead = !mem.lock().has_binding();
        let mut vw = match codec {
            VocabCodec::Front => VocabWriter::create(dir)?,
            VocabCodec::Fsst => {
                let enc = match train_fsst_encoder(
                    &g.vocab,
                    &live_base,
                    base_vocab_len,
                    &delta_entries,
                    &mem,
                    read_ahead,
                    interrupt,
                ) {
                    Ok(enc) => enc,
                    Err(MergeAbort::Error(e)) => return Err(e),
                    Err(MergeAbort::NonMonotonic(why)) => return Ok(Outcome::Fallback(why)),
                };
                let writer = VocabWriter::create_fsst(dir, enc)?;
                store.failpoint("streaming-full-after-fsst-train");
                writer
            }
        };

        let mut base_remap = remap_plan.allocate(
            base_vocab_len,
            live_base_count as usize,
            live_delta_count as usize,
        );
        let mut delta_remap: FxHashMap<u64, u64> =
            FxHashMap::with_capacity_and_hasher(live_delta_count as usize, Default::default());
        let mut di = 0usize;
        let mut prev_key: Vec<u8> = Vec::new();
        let mut vocab_scratch_guard = AdmitGuard::new(&mem);
        let mut has_emitted = false;
        let mut prev_base_new_id: Option<u64> = None;
        let mut vocab_work_keys = 0u64;
        let mut vocab_work_bytes = 0u64;
        #[cfg(any(test, feature = "failpoints"))]
        let lower_delta_hook = get_failpoint(store, "streaming-full-after-lower-delta-vocab");
        #[cfg(any(test, feature = "failpoints"))]
        let fsst_key_hook = get_failpoint(store, "streaming-full-after-fsst-key");
        #[cfg(any(test, feature = "failpoints"))]
        let fsst_batch_refused_hook = get_failpoint(store, "streaming-full-fsst-batch-refused");
        #[cfg(any(test, feature = "failpoints"))]
        let fsst_flush_refused_hook = get_failpoint(store, "streaming-full-fsst-flush-refused");
        #[cfg(any(test, feature = "failpoints"))]
        let fsst_mid_flush_hook = get_failpoint(store, "streaming-full-after-fsst-mid-flush");

        struct VocabPushState {
            is_fsst: bool,
            threads: u64,
            pushed: u64,
            max_vocab_key_bytes: u64,
            // Exact admitted bytes currently held in `vocab_scratch_guard` for each live
            // scratch buffer (settled against `.capacity()`, `vw.prev_capacity()`, `vw.buf_capacity()`).
            prev_key_admitted: u64,
            vw_prev_admitted: u64,
            vw_buf_admitted: u64,
            sparse_entries: u64,
            sparse_keys_bytes: u64,
            fsst_ents_in_batch: usize,
            fsst_cur_batch_bytes: usize,
            fsst_bytes_cap: usize,
            fsst_finished_blocks_cap: u64,
            fsst_cur_block_bytes: usize,
            fsst_max_block_cap: u64,
            fsst_max_suffix: u64,
            fsst_batch_admitted: u64,
        }

        let mut push_state = VocabPushState {
            is_fsst: codec == VocabCodec::Fsst,
            // `VocabWriter::flush_fsst` runs on the active Rayon pool (global or `build_pool`).
            threads: rayon::current_num_threads().max(1) as u64,
            pushed: 0,
            max_vocab_key_bytes: 0,
            prev_key_admitted: 0,
            vw_prev_admitted: 0,
            vw_buf_admitted: 0,
            sparse_entries: 0,
            sparse_keys_bytes: 0,
            fsst_ents_in_batch: 0,
            fsst_cur_batch_bytes: 0,
            fsst_bytes_cap: 0,
            fsst_finished_blocks_cap: 0,
            fsst_cur_block_bytes: 0,
            fsst_max_block_cap: 1024,
            fsst_max_suffix: 0,
            fsst_batch_admitted: 0,
        };

        let push_vocab_key = |key: &[u8],
                              vw: &mut VocabWriter,
                              prev_key: &mut Vec<u8>,
                              vocab_scratch_guard: &mut AdmitGuard<'_>,
                              vocab_writer_guard: &mut AdmitGuard<'_>,
                              st: &mut VocabPushState|
         -> std::result::Result<u64, MergeAbort> {
            st.max_vocab_key_bytes = st.max_vocab_key_bytes.max(key.len() as u64);
            let cur_buf_cap = vw.buf_capacity();
            // Skip scanning the shared prefix in Front-coded mode when even the uncompressed key
            // plus both worst-case varints (<= 20 B) already fits inside `vw.buf`.
            let need_shared = st.is_fsst || key.len().saturating_add(20) > cur_buf_cap;
            let shared = if !need_shared || (st.pushed as usize).is_multiple_of(FC_BLOCK) {
                0
            } else {
                prev_key.iter().zip(key).take_while(|(a, b)| a == b).count()
            };
            let suffix_len = key.len().saturating_sub(shared);
            // Pre-admit physical Vec capacity growth (with simultaneous old+new reallocation
            // overlap) directly from the live capacities of `prev_key`, `vw.prev`, and `vw.buf`.
            let cur_prev_key_cap = prev_key.capacity();
            let mut prev_key_pre_admit = 0u64;
            if key.len() > cur_prev_key_cap {
                let next_cap = sparkles_budget::sizes::vec_grown(cur_prev_key_cap, 0, key.len(), 1);
                prev_key_pre_admit = next_cap as u64;
                vocab_scratch_guard
                    .try_admit(prev_key_pre_admit)
                    .map_err(|f| {
                        f.into_merge_abort("memory budget exceeded by vocabulary key scratch")
                    })?;
            }
            let cur_vw_prev_cap = vw.prev_capacity();
            let mut vw_prev_pre_admit = 0u64;
            if key.len() > cur_vw_prev_cap {
                let next_cap = sparkles_budget::sizes::vec_grown(cur_vw_prev_cap, 0, key.len(), 1);
                vw_prev_pre_admit = next_cap as u64;
                vocab_scratch_guard
                    .try_admit(vw_prev_pre_admit)
                    .map_err(|f| {
                        f.into_merge_abort("memory budget exceeded by vocabulary key scratch")
                    })?;
            }
            let mut vw_buf_pre_admit = 0u64;
            if !st.is_fsst && need_shared {
                // `VocabWriter::push` clears `buf`, writes varint(shared) + varint(suffix_len)
                // byte-by-byte, then extends with the exact suffix (`&key[shared..]`).
                let varints_len = varint_len(shared as u64) + varint_len(suffix_len as u64);
                let cap1 = sparkles_budget::sizes::vec_grown(cur_buf_cap, 0, varints_len, 1);
                let cap2 = sparkles_budget::sizes::vec_grown(cap1, varints_len, suffix_len, 1);
                if cap2 > cur_buf_cap {
                    // Cover `old + cap2` (or `cap1 + cap2` when both steps reallocate).
                    vw_buf_pre_admit = if cap1 > cur_buf_cap && cap2 > cap1 {
                        (cap1 as u64).saturating_add(cap2 as u64)
                    } else {
                        cap2 as u64
                    };
                    vocab_scratch_guard
                        .try_admit(vw_buf_pre_admit)
                        .map_err(|f| {
                            f.into_merge_abort("memory budget exceeded by vocabulary key scratch")
                        })?;
                }
            }
            // Group heads stream to disk. Keep counts for the reopened index.
            if st.pushed.is_multiple_of(VOCAB_SPARSE_STRIDE) {
                st.sparse_entries += 1;
                st.sparse_keys_bytes = st.sparse_keys_bytes.saturating_add(key.len() as u64);
            }
            if st.is_fsst {
                let next_bytes = st.fsst_cur_batch_bytes.saturating_add(suffix_len);
                let next_cap = sparkles_budget::sizes::vec_grown(
                    st.fsst_bytes_cap,
                    st.fsst_cur_batch_bytes,
                    suffix_len,
                    1,
                );
                let next_ents = st.fsst_ents_in_batch + 1;
                let n_blocks = next_ents.div_ceil(FC_BLOCK) as u64;
                let key_wire = suffix_len.saturating_add(20);
                let next_block_bytes = st.fsst_cur_block_bytes.saturating_add(key_wire);
                // Any sequence of `write_varint` + `extend_from_slice` on a `Vec::with_capacity(1024)`
                // satisfies `cap <= max(1024, 2 * len)` unconditionally (even when varints and
                // suffix trigger back-to-back doublings or FSST compresses earlier entries).
                let next_block_cap = (next_block_bytes as u64).saturating_mul(2).max(1024);
                let max_block_cap = st.fsst_max_block_cap.max(next_block_cap);
                let max_suffix = st.fsst_max_suffix.max(suffix_len as u64);
                let triggers_mid_flush = next_ents == FC_BLOCK * 4096
                    || (next_bytes >= FSST_WRITER_BATCH_CAP && next_ents.is_multiple_of(FC_BLOCK));
                // Conservative FSST flush-overlap bound:
                // - input `f.bytes` capacity + Vec doubling overlap on growth
                // - sum of per-block `out: Vec<u8>` capacity upper bounds + `blocks` spine
                // - simultaneous `out` reallocation overlap across active Rayon threads
                // - both encoder buffers per active Rayon thread (`c` temporary <= 2x suffix +
                //   retained `codes` vec <= 2x suffix = 4x suffix per thread).
                let growth_overlap = if next_cap > st.fsst_bytes_cap {
                    st.fsst_bytes_cap as u64
                } else {
                    0
                };
                let blocks_out_cap = st
                    .fsst_finished_blocks_cap
                    .saturating_add(next_block_cap)
                    .saturating_add(n_blocks.saturating_mul(std::mem::size_of::<Vec<u8>>() as u64));
                let output_est = blocks_out_cap
                    .saturating_add(max_block_cap.saturating_mul(st.threads))
                    .saturating_add(max_suffix.saturating_mul(4).saturating_mul(st.threads));
                let want_fsst_batch = (next_cap as u64)
                    .saturating_add(growth_overlap)
                    .saturating_add(output_est);
                if want_fsst_batch > st.fsst_batch_admitted {
                    let grow = want_fsst_batch - st.fsst_batch_admitted;
                    vocab_writer_guard.try_admit(grow).map_err(|f| {
                        #[cfg(any(test, feature = "failpoints"))]
                        if let Some(hook) = &fsst_batch_refused_hook {
                            hook(store);
                        }
                        #[cfg(any(test, feature = "failpoints"))]
                        if triggers_mid_flush && let Some(hook) = &fsst_flush_refused_hook {
                            hook(store);
                        }
                        f.into_merge_abort("memory budget exceeded by FSST vocabulary batch")
                    })?;
                    st.fsst_batch_admitted = want_fsst_batch;
                }
                st.fsst_bytes_cap = next_cap;
                st.fsst_cur_batch_bytes = next_bytes;
                st.fsst_ents_in_batch = next_ents;
                st.fsst_max_suffix = max_suffix;
                st.fsst_max_block_cap = max_block_cap;
                if next_ents.is_multiple_of(FC_BLOCK) {
                    st.fsst_finished_blocks_cap =
                        st.fsst_finished_blocks_cap.saturating_add(next_block_cap);
                    st.fsst_cur_block_bytes = 0;
                } else {
                    st.fsst_cur_block_bytes = next_block_bytes;
                }
                if triggers_mid_flush {
                    st.fsst_ents_in_batch = 0;
                    st.fsst_cur_batch_bytes = 0;
                    st.fsst_finished_blocks_cap = 0;
                    st.fsst_cur_block_bytes = 0;
                    st.fsst_max_block_cap = 1024;
                    st.fsst_max_suffix = 0;
                }
            }
            st.pushed += 1;
            let flushes_before = vw.fsst_flushes();
            let new_id = vw.push(key).map_err(MergeAbort::Error)?;
            let _did_mid_flush = vw.fsst_flushes() > flushes_before;
            // Settle scratch guard against the writer's actual post-push capacities.
            let vw_prev_held = st.vw_prev_admitted.saturating_add(vw_prev_pre_admit);
            let actual_vw_prev = vw.prev_capacity() as u64;
            if vw_prev_held > actual_vw_prev {
                vocab_scratch_guard.release_some(vw_prev_held - actual_vw_prev);
            }
            st.vw_prev_admitted = actual_vw_prev.min(vw_prev_held);
            if !st.is_fsst {
                let vw_buf_held = st.vw_buf_admitted.saturating_add(vw_buf_pre_admit);
                let actual_vw_buf = vw.buf_capacity() as u64;
                if vw_buf_held > actual_vw_buf {
                    vocab_scratch_guard.release_some(vw_buf_held - actual_vw_buf);
                }
                st.vw_buf_admitted = actual_vw_buf.min(vw_buf_held);
            }
            #[cfg(any(test, feature = "failpoints"))]
            if st.is_fsst {
                if let Some(hook) = &fsst_key_hook {
                    hook(store);
                }
                if _did_mid_flush && let Some(hook) = &fsst_mid_flush_hook {
                    hook(store);
                }
            }
            if new_id > crate::id::PAYLOAD_MASK {
                return Err(MergeAbort::NonMonotonic(
                    "vocabulary exceeded 60-bit payload",
                ));
            }
            prev_key.clear();
            prev_key.extend_from_slice(key);
            let prev_key_held = st.prev_key_admitted.saturating_add(prev_key_pre_admit);
            let actual_prev_key = prev_key.capacity() as u64;
            if prev_key_held > actual_prev_key {
                vocab_scratch_guard.release_some(prev_key_held - actual_prev_key);
            }
            st.prev_key_admitted = actual_prev_key.min(prev_key_held);
            Ok(new_id)
        };

        let emit_delta = |delta_entries: &[(Vec<u8>, u64)],
                          di: &mut usize,
                          vw: &mut VocabWriter,
                          delta_remap: &mut FxHashMap<u64, u64>,
                          prev_key: &mut Vec<u8>,
                          vocab_scratch_guard: &mut AdmitGuard<'_>,
                          vocab_writer_guard: &mut AdmitGuard<'_>,
                          push_state: &mut VocabPushState,
                          has_emitted: &mut bool,
                          vocab_work_keys: &mut u64,
                          vocab_work_bytes: &mut u64|
         -> std::result::Result<(), MergeAbort> {
            let key = &delta_entries[*di].0;
            if *has_emitted && key.as_slice() <= prev_key.as_slice() {
                return Err(MergeAbort::NonMonotonic(
                    "delta vocabulary keys are not strictly increasing",
                ));
            }
            let new_id = push_vocab_key(
                key,
                vw,
                prev_key,
                vocab_scratch_guard,
                vocab_writer_guard,
                push_state,
            )?;
            *has_emitted = true;
            while *di < delta_entries.len()
                && delta_entries[*di].0.as_slice() == prev_key.as_slice()
            {
                delta_remap.insert(delta_entries[*di].1, new_id);
                *di += 1;
            }
            poll_vocab_work(vocab_work_keys, vocab_work_bytes, prev_key.len(), interrupt)
        };

        let mut id_chunk: Vec<u64> = Vec::with_capacity(VOCAB_CHUNK_IDS);
        let mut decoder_guard = AdmitGuard::new(&mem);
        let mut decoder_admitted = 0u64;
        let mut decoder_key = Vec::new();
        let mut process_chunk = |chunk: &[u64]| -> Result<Option<&'static str>> {
            interrupt()?;
            let res = g.vocab.get_sorted_checked_in(
                chunk,
                &mut decoder_key,
                read_ahead,
                |new_cap| -> std::result::Result<(), MergeAbort> {
                    let target = new_cap as u64;
                    if target > decoder_admitted {
                        // Model simultaneous old + new buffer overlap while Vec reallocates.
                        decoder_guard.try_admit(target).map_err(|f| {
                            f.into_merge_abort("memory budget exceeded decoding base vocabulary")
                        })?;
                        let old = decoder_admitted;
                        decoder_admitted = target;
                        decoder_guard.release_some(old);
                    }
                    Ok(())
                },
                |old_id, base_key| -> std::result::Result<(), MergeAbort> {
                    if base_key.is_empty() {
                        return Err(MergeAbort::NonMonotonic("empty base vocabulary key"));
                    }
                    while di < delta_entries.len() && delta_entries[di].0.as_slice() < base_key {
                        emit_delta(
                            &delta_entries,
                            &mut di,
                            &mut vw,
                            &mut delta_remap,
                            &mut prev_key,
                            &mut vocab_scratch_guard,
                            &mut vocab_writer_guard,
                            &mut push_state,
                            &mut has_emitted,
                            &mut vocab_work_keys,
                            &mut vocab_work_bytes,
                        )?;
                        #[cfg(any(test, feature = "failpoints"))]
                        if let Some(hook) = &lower_delta_hook {
                            hook(store);
                        }
                    }
                    if has_emitted && base_key <= prev_key.as_slice() {
                        return Err(MergeAbort::NonMonotonic(
                            "base vocabulary keys are not strictly increasing",
                        ));
                    }
                    let new_id = push_vocab_key(
                        base_key,
                        &mut vw,
                        &mut prev_key,
                        &mut vocab_scratch_guard,
                        &mut vocab_writer_guard,
                        &mut push_state,
                    )?;
                    if prev_base_new_id.is_some_and(|prev| new_id <= prev) {
                        return Err(MergeAbort::NonMonotonic(
                            "base vocabulary remapping is not strictly monotonic",
                        ));
                    }
                    prev_base_new_id = Some(new_id);
                    base_remap.set(old_id as usize, new_id);
                    has_emitted = true;
                    while di < delta_entries.len() && delta_entries[di].0.as_slice() == base_key {
                        delta_remap.insert(delta_entries[di].1, new_id);
                        di += 1;
                    }
                    poll_vocab_work(
                        &mut vocab_work_keys,
                        &mut vocab_work_bytes,
                        base_key.len(),
                        interrupt,
                    )
                },
            );
            match res {
                Ok(()) => Ok(None),
                Err(MergeAbort::Error(e)) => Err(e),
                Err(MergeAbort::NonMonotonic(why)) => Ok(Some(why)),
            }
        };

        for (w_idx, &word) in live_base.iter().enumerate() {
            if w_idx.is_multiple_of(4096) {
                interrupt()?;
            }
            // Never split a front-coded block across consecutive decodes.
            if id_chunk.len() + word.count_ones() as usize > VOCAB_CHUNK_IDS {
                if let Some(why) = process_chunk(&id_chunk)? {
                    return Ok(Outcome::Fallback(why));
                }
                id_chunk.clear();
            }
            let mut w = word;
            while w != 0 {
                let bit = w.trailing_zeros() as usize;
                w &= w - 1;
                let id = w_idx * 64 + bit;
                if id < base_vocab_len {
                    id_chunk.push(id as u64);
                }
            }
        }
        if !id_chunk.is_empty()
            && let Some(why) = process_chunk(&id_chunk)?
        {
            return Ok(Outcome::Fallback(why));
        }
        drop(decoder_key);
        drop(decoder_guard);
        drop(id_chunk);
        drop(id_chunk_guard);

        while di < delta_entries.len() {
            match emit_delta(
                &delta_entries,
                &mut di,
                &mut vw,
                &mut delta_remap,
                &mut prev_key,
                &mut vocab_scratch_guard,
                &mut vocab_writer_guard,
                &mut push_state,
                &mut has_emitted,
                &mut vocab_work_keys,
                &mut vocab_work_bytes,
            ) {
                Ok(()) => {}
                Err(MergeAbort::Error(e)) => return Err(e),
                Err(MergeAbort::NonMonotonic(why)) => return Ok(Outcome::Fallback(why)),
            }
        }
        drop(prev_key);
        vocab_scratch_guard.release_some(push_state.prev_key_admitted);
        drop(delta_entries);
        drop(delta_entries_guard);

        if !base_remap.is_strictly_monotonic_for(&live_base, base_vocab_len, &**interrupt)? {
            return Ok(Outcome::Fallback(
                "base vocabulary remapping failed monotonicity verification",
            ));
        }
        drop(live_base);
        drop(bitset_guard);

        let max_vocab_key_bytes = push_state.max_vocab_key_bytes;
        let sparse_entries = push_state.sparse_entries;
        let sparse_keys_bytes = push_state.sparse_keys_bytes;
        let sparse_wire_bytes = (crate::vocab::IDX_HEADER as u64)
            .saturating_add(sparse_entries.saturating_mul(12))
            .saturating_add(sparse_keys_bytes);
        let terms = vw.finish()?;
        drop(vocab_scratch_guard);
        drop(vocab_writer_guard);
        interrupt()?;
        if take_failpoint(store, "streaming-full-force-late-fallback") {
            return Ok(Outcome::Fallback("injected late fallback"));
        }

        // ---- 3. Translate delta insert quads once into new ids ----
        let mut delta_ins_quads_guard = AdmitGuard::new(&mem);
        if let Err(abort) = delta_ins_quads_guard.try_admit(delta_ins_quads_bytes) {
            return abort.into_outcome("memory budget exceeded by translated delta inserts");
        }
        let mut delta_ins_quads: Vec<[u64; 4]> = Vec::with_capacity(delta_ins_count as usize);
        for (i, k) in delta_ins_spo.iter().enumerate() {
            if i.is_multiple_of(4096) {
                interrupt()?;
            }
            let Some(s) = base_remap.remap_delta_id(g.vocab.ids(), &delta_remap, k[0]) else {
                return Ok(Outcome::Fallback("unmapped delta insert subject"));
            };
            let Some(p) = base_remap.remap_delta_id(g.vocab.ids(), &delta_remap, k[1]) else {
                return Ok(Outcome::Fallback("unmapped delta insert predicate"));
            };
            let Some(obj) = base_remap.remap_delta_id(g.vocab.ids(), &delta_remap, k[2]) else {
                return Ok(Outcome::Fallback("unmapped delta insert object"));
            };
            let Some(gr) = base_remap.remap_delta_id(g.vocab.ids(), &delta_remap, k[3]) else {
                return Ok(Outcome::Fallback("unmapped delta insert graph"));
            };
            delta_ins_quads.push([s, p, obj, gr]);
        }
        drop(delta_remap);
        drop(delta_remap_guard);

        let fsst = codec == VocabCodec::Fsst;
        let mut new_vocab_guard = AdmitGuard::new(&mem);
        let idx_wire_bytes = std::fs::metadata(dir.join("vocab.idx"))
            .map(|m| m.len())
            .unwrap_or(sparse_wire_bytes);
        let decoded_sparse_peak = round_pow2(sparse_keys_bytes)
            .saturating_mul(2)
            .saturating_add(sparse_entries.saturating_mul(16))
            .saturating_add(sparse_entries.div_ceil(64).saturating_mul(8))
            .saturating_add(64 << 10)
            .saturating_add(vocab_num_meta_bytes)
            .saturating_add(if fsst { 64 << 10 } else { 0 });
        let vocab_open_peak = idx_wire_bytes.saturating_add(decoded_sparse_peak);
        if let Err(abort) = new_vocab_guard.try_admit(vocab_open_peak) {
            return abort.into_outcome("memory budget exceeded opening rebuilt vocabulary");
        }
        let new_vocab = if mem.lock().has_binding() {
            let hist_opts = crate::history::HistoryOptions {
                cancel: o.cancel.clone(),
                deadline: None,
            };
            let mut cold_budget = super::cold::ColdBudget::new(crate::history::ReadLimit {
                options: &hist_opts,
                memory: Some(vocab_open_peak),
                held: 0,
            })?;
            let loaded = Vocab::open_with(dir, fsst, &mut cold_budget)?;
            // Release transient wire-file and decode-growth overhead, keeping exact live charge.
            let retain = loaded.charge.min(vocab_open_peak);
            new_vocab_guard.release_some(vocab_open_peak.saturating_sub(retain));
            loaded.value
        } else {
            let v = Vocab::open_codec(dir, fsst)?;
            new_vocab_guard.release_some(idx_wire_bytes);
            v
        };
        let rdf_type = new_vocab
            .find_id(&crate::id::iri_key(oxrdf::vocab::rdf::TYPE.as_str()))
            .map(|id| id.0);
        let rdf_reifies = new_vocab.find_id(crate::reifiers::RDF_REIFIES_KEY);

        // ---- 4. Stream-remap and merge all 7 permutations ----
        if let Some(p) = &o.progress {
            p("streaming full compaction: remapping and merging permutations");
        }
        let (rows_merged, rows_total) = (
            AtomicU64::new(0),
            g.meta.quads.saturating_mul(Perm::ALL.len() as u64),
        );
        let merged = |rows: u64| {
            if let Some(f) = &o.merged_rows {
                f(
                    rows_merged.fetch_add(rows, Ordering::Relaxed) + rows,
                    rows_total,
                );
            }
        };
        interrupt()?;

        let mut pattern_guard = AdmitGuard::new(&mem);
        let mut pattern_budget = 0usize;
        if bopts.patterns {
            if let Err(abort) = pattern_guard.try_admit(spo_pattern_fixed_bytes) {
                return abort.into_outcome("memory budget exceeded by pattern collector writer");
            }
            let max_possible_pattern_bytes = est_rows.saturating_mul(80).max(4096);
            let avail_for_patterns = mem.lock().available().saturating_sub(one_perm_worker_bytes);
            let mut want_pattern_bytes = (bopts.pattern_bytes as u64)
                .min(max_possible_pattern_bytes)
                .min(avail_for_patterns);
            while want_pattern_bytes > 0 {
                // Reserve 1.5x to cover `ids` and `counts` (`sets` growth is metered per-push).
                let total_pattern_bytes = want_pattern_bytes.saturating_add(want_pattern_bytes / 2);
                if pattern_guard.try_admit(total_pattern_bytes).is_ok() {
                    pattern_budget = want_pattern_bytes as usize;
                    break;
                }
                want_pattern_bytes /= 2;
            }
        }

        let max_threads = bopts.threads.max(1).min(Perm::ALL.len());
        let mut built: Vec<(Perm, Option<Box<StreamingStatsCollector<'_>>>, u64)> =
            Vec::with_capacity(Perm::ALL.len());
        let mut perm_idx = 0usize;
        while perm_idx < Perm::ALL.len() {
            interrupt()?;
            let remaining = Perm::ALL.len() - perm_idx;
            let avail = mem.lock().available();
            let mut batch_len = ((avail / one_perm_worker_bytes.max(1)) as usize)
                .clamp(1, max_threads.min(remaining));
            let mut chunk_guard = AdmitGuard::new(&mem);
            loop {
                let chunk_bytes = (batch_len as u64).saturating_mul(one_perm_worker_bytes);
                match chunk_guard.try_admit(chunk_bytes) {
                    Ok(()) => break,
                    Err(_) if batch_len > 1 => {
                        batch_len = (batch_len / 2).max(1);
                    }
                    Err(abort) => {
                        return abort
                            .into_outcome("memory budget exceeded during permutation merge");
                    }
                }
            }
            let chunk = &Perm::ALL[perm_idx..perm_idx + batch_len];
            peer_stop.store(false, Ordering::Release);
            let results: Vec<Result<PermStreamResult<'_>>> = chunk
                .par_iter()
                .map(|&perm| {
                    stream_remap_perm(
                        store,
                        dir,
                        &tmp,
                        g,
                        perm,
                        &snap.delta.del[perm.index()],
                        &base_remap,
                        &delta_ins_quads,
                        rdf_type,
                        bopts,
                        pattern_budget,
                        &mem,
                        peer_stop,
                        interrupt,
                        &merged,
                        #[cfg(any(test, feature = "failpoints"))]
                        pos_pacing_state,
                    )
                })
                .collect();
            drop(chunk_guard);
            let mut first_err: Option<Error> = None;
            let mut fallback: Option<&'static str> = None;
            for res in results {
                match res {
                    Ok(PermStreamResult::Done(perm, col, rows)) => built.push((perm, col, rows)),
                    Ok(PermStreamResult::Fallback(why)) => {
                        fallback.get_or_insert(why);
                    }
                    Ok(PermStreamResult::PeerStopped) => {}
                    Err(e) => {
                        first_err.get_or_insert(e);
                    }
                }
            }
            if let Some(err) = first_err {
                return Err(err);
            }
            if let Some(why) = fallback {
                return Ok(Outcome::Fallback(why));
            }
            perm_idx += batch_len;
        }
        drop(delta_ins_quads);
        drop(delta_ins_quads_guard);
        drop(base_remap);
        drop(base_remap_guard);

        // ---- 5. Finalize statistics, correlations, patterns, reifiers, metadata ----
        built.sort_by_key(|(p, _, _)| p.index());
        let mut node_sets_seen = bopts.node_sets_seen;
        let subject_items = built
            .iter()
            .find_map(|(_, col, _)| col.as_ref()?.subject_item_bound())
            .expect("POS statistics");
        let mut stats = Stats::default();
        let mut stats_guard = AdmitGuard::new(&mem);
        let mut patterns = None;
        for (perm, col, n) in built {
            if let Some(col) = col {
                node_sets_seen = col.node_set_limit(node_sets_seen);
                let (transient_bytes, retained_delta) = col.finalization_bytes(subject_items);
                stats_guard.try_admit_binding_only(retained_delta)?;
                let mut fin_guard = AdmitGuard::new(&mem);
                fin_guard.try_admit_binding_only(transient_bytes)?;
                let (collector, mut credit) = col.finish(&mut stats);
                credit.transfer_to(&mut stats_guard);
                if let Some(p) = collector {
                    patterns = Some(p);
                }
                drop(fin_guard);
            }
            stats.record_permutation(perm, n)?;
        }
        let rows = stats.quads;
        stats.predicates.sort_by_key(|p| p.p);

        if let Some(c) = stats.correlations.get_mut() {
            interrupt()?;
            if let Some(p) = &o.progress {
                p("streaming full compaction: counting node sets");
            }
            // Sketch width matches `correlations::node_sets_seen`: `((rows*2)/4).clamp(2^10, 2^20)`,
            // 4 rows of `AtomicU64` (up to 32 MiB), plus per-thread SPO/OPS block decode scratch,
            // per-thread `NodeTally`, per-piece remainder maps, and signature/set working space.
            let sketch_width = ((rows.saturating_mul(2) / 4) as usize)
                .clamp(1 << 10, 1 << 20)
                .next_power_of_two();
            let sketch_bytes = (sketch_width as u64).saturating_mul(4 * 8);
            let block_rows_clamped = rows.min(crate::index::BLOCK_ROWS as u64);
            let row_block_bytes = block_rows_clamped
                .saturating_mul(32)
                .saturating_add(block_rows_clamped.saturating_mul(10).saturating_mul(3))
                .saturating_mul(2);
            let max_sig_width = (stats.predicates.len() as u64)
                .saturating_mul(2)
                .saturating_add(stats.classes.len() as u64);
            let total_nodes = stats
                .distinct_subjects
                .saturating_add(stats.distinct_objects);
            let admitted_cap = total_nodes.min(node_sets_seen as u64);
            let per_piece_rest = if max_sig_width == 0 {
                0
            } else {
                sparkles_budget::sizes::table_bytes_for::<(u64, (i64, i64))>(
                    sparkles_budget::sizes::table_capacity(max_sig_width as usize),
                ) as u64
            };
            // Include class storage, the flattened signature, its counts,
            // the cached ranking key and overlap while vectors grow.
            let per_thread_tally = round_pow2(max_sig_width).saturating_mul(128);
            // Shared `Admitted` (`sigs` hashbrown table + `ranked` binary heap, holding 2 copies
            // of each signature) plus the insert-only merged `SetMap` and final `Vec<CharSet>`.
            // Apply the tombstone-doubling bound only to tables that can actually evict/prune
            // (`total_nodes > node_sets_seen`).
            let can_evict = total_nodes > node_sets_seen as u64;
            // Every quad contributes an outgoing predicate and an incoming
            // item. A type edge can also contribute its class.
            let item_bound = rows.saturating_mul(2).saturating_add(
                stats
                    .predicates
                    .iter()
                    .find(|p| Some(p.p) == rdf_type)
                    .map_or(0, |p| p.count),
            );
            let shared_sig_items = item_bound.min(admitted_cap.saturating_mul(max_sig_width));
            let admitted_cap_usize = usize::try_from(admitted_cap).unwrap_or(usize::MAX);
            let shared_sigs_bytes = if can_evict {
                hash_table_tombstone_peak_bytes::<Box<[u64]>>(admitted_cap_usize)
            } else {
                hash_table_peak_bytes::<Box<[u64]>>(admitted_cap_usize)
            };
            let shared_sets_bytes = shared_sigs_bytes
                .saturating_add(round_pow2(admitted_cap).saturating_mul(48))
                .saturating_add(hash_table_peak_bytes::<(Box<[u64]>, (u64, Vec<u64>))>(
                    admitted_cap_usize,
                ))
                .saturating_add(
                    admitted_cap
                        .saturating_mul(std::mem::size_of::<crate::builder::CharSet>() as u64),
                )
                .saturating_add(shared_sig_items.saturating_mul(32));
            #[cfg(test)]
            let shared_sets_bytes = shared_sets_bytes.max(
                store
                    .compaction
                    .node_set_estimate
                    .swap(0, Ordering::Relaxed),
            );
            let per_worker_entries =
                usize::try_from(total_nodes.min(admitted_cap.saturating_mul(2)))
                    .unwrap_or(usize::MAX);
            let per_worker_table_bytes = if can_evict {
                hash_table_tombstone_peak_bytes::<(Box<[u64]>, (u64, Vec<u64>))>(per_worker_entries)
            } else {
                hash_table_peak_bytes::<(Box<[u64]>, (u64, Vec<u64>))>(per_worker_entries)
            };
            let est_blocks = rows.div_ceil(crate::index::BLOCK_ROWS as u64).max(1);
            let mut node_sets_threads = bopts.threads.max(1);
            let mut node_sets_guard = AdmitGuard::new(&mem);
            loop {
                let t = node_sets_threads as u64;
                let pieces = t.saturating_mul(8).min(est_blocks.saturating_mul(2)).max(1);
                // Each worker's `Piece::sets` hashbrown table can hold up to `2 * admitted_cap`
                // entries before `prune`, with owned `(Box<[u64]>, Vec<u64>)` payloads bounded
                // across all workers by total `(node, item)` occurrences, including classes.
                let worker_cap = t.saturating_mul(admitted_cap.saturating_mul(2));
                let worker_sig_items = item_bound.min(worker_cap.saturating_mul(max_sig_width));
                let worker_sets_bytes = t
                    .saturating_mul(per_worker_table_bytes)
                    .saturating_add(worker_sig_items.saturating_mul(16));
                let want = sketch_bytes
                    .saturating_add(correlations::links::scratch(rows, stats.predicates.len()))
                    .saturating_add(shared_sets_bytes)
                    .saturating_add(worker_sets_bytes)
                    .saturating_add(pieces.saturating_mul(per_piece_rest))
                    .saturating_add(
                        t.saturating_mul(row_block_bytes.saturating_add(per_thread_tally)),
                    );
                match node_sets_guard.try_admit_binding_only(want) {
                    Ok(()) => break,
                    Err(_) if node_sets_threads > 1 => {
                        node_sets_threads = (node_sets_threads / 2).max(1);
                    }
                    Err(e) => return Err(e),
                }
            }
            let (sets, rest, links) = correlations::node_sets_with_links(
                dir,
                rdf_type,
                node_sets_threads,
                node_sets_seen,
                &stats.predicates,
                bopts,
                &|| interrupt(),
            )?;
            // Account for the exact physical capacities of returned vectors (including `keep_top`'s
            // unshrunk `sets.capacity()`).
            let node_retained_bytes: u64 = (sets.capacity() as u64)
                .saturating_mul(std::mem::size_of::<crate::builder::CharSet>() as u64)
                .saturating_add(
                    sets.iter()
                        .map(|cs| {
                            (cs.preds.capacity() as u64)
                                .saturating_mul(8)
                                .saturating_add((cs.triples.capacity() as u64).saturating_mul(8))
                        })
                        .sum::<u64>(),
                )
                .saturating_add(rest.heap_bytes())
                .saturating_add(links.heap_bytes());
            drop(node_sets_guard);
            stats_guard.try_admit_binding_only(node_retained_bytes)?;
            c.node_sets = sets.into();
            c.node_rest = rest;
            c.links = Some(links);
        }

        let patterns = match patterns {
            Some(p) => {
                interrupt()?;
                if !p.is_skipped() {
                    if let Some(pr) = &o.progress {
                        pr("streaming full compaction: writing predicate patterns");
                    }
                    // Cover output `PatternWriter` + `BufReader`, `sets`/`renumber`/`order`
                    // reorder arrays, and `FileWriter::table`'s subject-block index + reused
                    // serialized `out` buffer (64 B/block covers index + 0.75x->1.5x `out` growth).
                    let pat_blocks = stats
                        .distinct_subjects
                        .div_ceil(crate::patterns::BLOCK_SUBJECTS as u64);
                    let pat_index_bytes = round_pow2(pat_blocks).saturating_mul(64);
                    pattern_guard.try_admit_binding_only(
                        PATTERN_FINISH_WRITER_BYTES
                            .saturating_add(pattern_budget as u64)
                            .saturating_add(pat_index_bytes),
                    )?;
                }
                let info = p.finish(dir)?;
                drop(pattern_guard);
                info
            }
            None => {
                drop(pattern_guard);
                crate::patterns::PatternInfo::skipped(crate::patterns::DISABLED_FOR_BUILD)
            }
        };

        let reifiers = if rdf_reifies.is_some() {
            interrupt()?;
            if let Some(pr) = &o.progress {
                pr("streaming full compaction: writing reifier index");
            }
            // Cover:
            // - up to 2 x 32 B keys per reified row plus Vec doubling overlap (`old + new` = 48 B/entry,
            //   rounded to pow2, capped at `REIFIER_SORT_CHUNK_ENTRIES`)
            // - POS `PermIndex` metadata + full block decoding (4 columns + 3x non-pow2 decode scratch)
            // - vocabulary reconstruction scratch for the largest key in `new_vocab` (3x growth bound)
            // - `BufWriter`s for spill runs and final output.
            let max_reifier_keys = rows.saturating_mul(2).min(REIFIER_SORT_CHUNK_ENTRIES);
            let pos_block_rows = rows.min(crate::index::BLOCK_ROWS as u64);
            let pos_decode_bytes = pos_block_rows
                .saturating_mul(32)
                .saturating_add(pos_block_rows.saturating_mul(10).saturating_mul(3));
            let vocab_reconstruct_bytes =
                max_vocab_key_bytes.saturating_add(4096).saturating_mul(3);
            let reifier_bytes = round_pow2(max_reifier_keys)
                .saturating_mul(48)
                .saturating_add(pos_decode_bytes)
                .saturating_add(vocab_reconstruct_bytes)
                .saturating_add(perm_meta_bytes)
                .saturating_add(512 << 10);
            let mut reifier_guard = AdmitGuard::new(&mem);
            reifier_guard.try_admit_binding_only(reifier_bytes)?;
            let pos = crate::index::PermIndex::open(dir, Perm::Pos)?;
            let info = crate::reifiers::build(dir, &new_vocab, &pos, rdf_reifies, &|| interrupt())?;
            drop(reifier_guard);
            info
        } else {
            crate::reifiers::ReifierInfo::empty()
        };
        drop(new_vocab);
        drop(new_vocab_guard);

        let meta = IndexMeta::generation(
            rows,
            terms,
            next_bnode.max(g.meta.next_bnode),
            store.prefixes(),
            codec.features(),
            patterns,
            reifiers,
        );
        let mut stats_buffer = AdmitGuard::new(&mem);
        stats_buffer.try_admit_binding_only(crate::builder::binary::BUFFER as u64)?;
        stats.write_files(dir)?;
        drop(stats_buffer);
        drop(stats_guard);
        meta.sync_flat_compaction(dir, || {
            tmp_guard.remove_checked()?;
            verify_no_root_scratch_files(dir)
        })?;
        interrupt()?;
        if let Some(p) = &o.progress {
            p(STREAMING_FULL_COMPLETE);
        }
        Ok(Outcome::Built(meta))
    }
}

// Writer selection is process-wide. Re-run only this test in a fresh
// process when the invoking suite selected the other profile.
#[cfg(test)]
pub(super) fn in_writer_profile(partitioned: bool) -> bool {
    if *crate::format6::runs::WRITE == partitioned && !*crate::format6::WRITE_DEFAULT_GSPO {
        return true;
    }
    // A child that did not get its profile would start another one without end.
    const CHILD: &str = "SPARKLES_TEST_WRITER_PROFILE";
    let profile = if partitioned { "lsm" } else { "default" };
    assert_ne!(
        std::env::var(CHILD).as_deref(),
        Ok(profile),
        "the writer profile did not take effect"
    );
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(CHILD, profile)
        .env("SPARKLES_FORMAT6_DEFAULT_GSPO", "0");
    // Either the name or the older switch selects the lsm writer, so neither may be
    // inherited by a child of the other profile.
    if partitioned {
        child
            .env("SPARKLES_INDEX_FORMAT", "lsm")
            .env_remove("SPARKLES_FORMAT7_LSM");
    } else {
        child
            .env_remove("SPARKLES_INDEX_FORMAT")
            .env("SPARKLES_FORMAT7_LSM", "0");
    }
    assert!(child.status().unwrap().success());
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(base: u64, delta: u64) -> CompactionMeasures {
        CompactionMeasures {
            base_quads: base,
            delta_quads: delta,
            head: if delta > 0 { 1 } else { 0 },
            ..Default::default()
        }
    }

    #[test]
    fn the_relative_trigger_fires_at_its_threshold() {
        let p = CompactionPolicy::default();
        assert_eq!(p.threshold(100_000), 15_000);
        assert_eq!(p.verdict(&m(100_000, 14_999)), None);
        let t = p.verdict(&m(100_000, 15_000)).unwrap();
        assert_eq!(t.kind, TriggerKind::Ratio, "{t:?}");
        // a huge base is capped by the absolute trigger
        assert_eq!(p.threshold(1_000_000_000), 1_000_000);
        let t = p.verdict(&m(1_000_000_000, 1_000_000)).unwrap();
        assert_eq!(t.kind, TriggerKind::MaxDelta);
        // nothing to compact
        assert_eq!(p.verdict(&m(0, 0)), None);
    }

    #[test]
    fn pressure_and_deletions_reduce_only_the_room_above_the_floor() {
        let p = CompactionPolicy::default();
        for (base, ceiling) in [(0, 10_000), (1_000_000, 60_000), (1_000_000_000, 1_000_000)] {
            let mut x = m(base, (10_000 + ceiling) / 2);
            assert_eq!(p.effective_threshold(&x), ceiling);
            assert_eq!(p.verdict(&x).is_some(), base == 0);
            x.delta_deletes = x.delta_quads;
            assert_eq!(p.effective_threshold(&x), x.delta_quads);
            assert_eq!(p.verdict(&x).unwrap().kind, TriggerKind::Ratio);
            x.delta_deletes = 0;
            x.oldest_change_ms = Some(900);
            x.idle_ms = Some(0);
            assert_eq!(p.effective_threshold(&x), ceiling);
            x.head = 2;
            assert_eq!(p.effective_threshold(&x), x.delta_quads);
            assert!(p.verdict(&x).is_some());
            x.idle_ms = Some(1000);
            assert_eq!(p.effective_threshold(&x), ceiling);
        }
        let mut x = m(u64::MAX, 5);
        x.delta_deletes = 5;
        let capped = p.with(&CompactionSettings {
            max_delta_quads: Some(5),
            ..Default::default()
        });
        assert_eq!(capped.effective_threshold(&x), 5);
        assert_eq!(capped.verdict(&x).unwrap().kind, TriggerKind::MaxDelta);
        x.delta_quads = 9_999;
        assert!(p.verdict(&x).is_none());
        let unlimited = p.with(&CompactionSettings {
            max_delta_quads: Some(0),
            ..Default::default()
        });
        assert_eq!(
            unlimited.effective_threshold(&x),
            unlimited.threshold(x.base_quads) - 5
        );
    }

    #[test]
    fn idle_needs_the_floor_and_age_does_not() {
        let p = CompactionPolicy::default();
        let mut x = m(1_000_000, 9_999);
        x.idle_ms = Some(3_600_000);
        assert_eq!(p.verdict(&x), None);
        x.delta_quads = 10_000;
        assert_eq!(p.verdict(&x).unwrap().kind, TriggerKind::Idle);
        let mut y = m(1_000_000, 1);
        y.oldest_change_ms = Some(86_400_000);
        assert_eq!(p.verdict(&y).unwrap().kind, TriggerKind::Age);
        y.oldest_change_ms = Some(86_399_999);
        assert_eq!(p.verdict(&y), None);
        // turned off
        let off = p.with(&CompactionSettings {
            max_age_seconds: Some(0),
            idle_seconds: Some(0),
            ..Default::default()
        });
        y.oldest_change_ms = Some(u64::MAX / 2);
        x.idle_ms = Some(u64::MAX / 2);
        assert_eq!(off.verdict(&y), None);
        assert_eq!(off.verdict(&x), None);
    }

    #[test]
    fn size_triggers() {
        let p = CompactionPolicy::default();
        let mut x = m(1_000_000_000, 100);
        x.wal_bytes = 1024 << 20;
        assert_eq!(p.verdict(&x).unwrap().kind, TriggerKind::WalBytes);
        x.wal_bytes = 0;
        x.delta_bytes = 512 << 20;
        assert_eq!(p.verdict(&x).unwrap().kind, TriggerKind::DeltaBytes);
    }

    #[test]
    fn large_compaction_thresholds_do_not_wrap() {
        let p = CompactionPolicy {
            max_wal_mb: 1 << 44,
            max_delta_mb: 1 << 44,
            idle_seconds: u64::MAX,
            max_age_seconds: u64::MAX,
            ..Default::default()
        };
        let mut x = m(1_000_000, 10_000);
        x.wal_bytes = u64::MAX;
        x.delta_bytes = u64::MAX;
        x.idle_ms = Some(u64::MAX);
        x.oldest_change_ms = Some(u64::MAX);
        assert_eq!(p.verdict(&x), None);
    }

    #[test]
    fn settings_parse_validate_and_override() {
        let mut s = CompactionSettings::default();
        s.set("deltaRatio", "0.02").unwrap();
        s.set("enabled", "off").unwrap();
        s.set("minDeltaQuads", "5_000").unwrap();
        assert!(s.set("deltaRatio", "-1").is_err());
        assert!(s.set("nope", "1").is_err());
        let p = CompactionPolicy::default().with(&s);
        assert!(!p.enabled);
        assert_eq!((p.delta_ratio, p.min_delta_quads), (0.02, 5_000));
        let j = serde_json::json!({"format": 1, "deltaRatio": 0.5});
        let t = CompactionSettings::from_json(&j).unwrap();
        assert_eq!(t.delta_ratio, Some(0.5));
        assert!(CompactionSettings::from_json(&serde_json::json!({"ratio": 1})).is_err());
        assert!(CompactionSettings::from_json(&serde_json::json!([1])).is_err());
    }

    #[test]
    fn a_newer_compaction_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let newer = crate::formats::settings_file(COMPACTION_FILE)
            .unwrap()
            .writes
            + 1;
        std::fs::write(
            dir.path().join(COMPACTION_FILE),
            format!(r#"{{"format": {newer}, "deltaRatio": 0.5}}"#),
        )
        .unwrap();
        assert!(matches!(
            read_settings(dir.path()),
            Err(Error::Unsupported(_))
        ));
        std::fs::write(dir.path().join(COMPACTION_FILE), r#"{"deltaRatio": 0.5}"#).unwrap();
        assert_eq!(read_settings(dir.path()).unwrap().delta_ratio, Some(0.5));
    }

    #[test]
    fn streaming_full_remap_costs_and_ranks_match_dense_at_word_boundaries() {
        use streaming_full::RemapPlan::{self, Dense, RankSelect, Sparse};
        let len = 65_537;
        let cases = [(1, 7, RankSelect), (997, 7, Sparse), (1, len, Dense(true))];
        for (step, delta, expected) in cases {
            let live = (0..len).step_by(step).count();
            let (chosen, bytes) = RemapPlan::choose(len, live, delta, true).unwrap();
            assert_eq!(chosen, expected);
            let mut dense = Dense(true).allocate(len, live, delta);
            let mut sparse = Sparse.allocate(len, live, delta);
            let mut ranked = RankSelect.allocate(len, live, delta);
            for (rank, old) in (0..len).step_by(step).enumerate() {
                let id = (rank + (1 + rank / 64).min(delta)) as u64;
                for map in [&mut dense, &mut sparse, &mut ranked] {
                    map.set(old, id);
                }
            }
            for old in 0..=len {
                assert_eq!(sparse.get(old), dense.get(old));
                assert_eq!(ranked.get(old), dense.get(old));
            }
            let actual = |map: &streaming_full::RemapTable| {
                use streaming_full::RemapTable::*;
                match map {
                    U32(v) => v.capacity() * 4,
                    U64(v) => v.capacity() * 8,
                    Sparse(v) => v.capacity() * size_of::<(usize, u64)>(),
                    RankSelect { ranks, gaps, .. } => (ranks.capacity() + gaps.capacity()) * 16,
                }
            };
            let sizes = [actual(&dense), actual(&sparse), actual(&ranked)];
            assert_eq!(bytes as usize, *sizes.iter().min().unwrap());
            eprintln!(
                "remap len {len}, live {live}, delta bound {delta}, heap bytes dense/sparse/rank-select {sizes:?}, selected {chosen:?}"
            );
        }
    }

    #[test]
    fn streaming_full_unchanged_tags_and_monotonicity_proof() {
        for tag in [
            Tag::Special,
            Tag::Bool,
            Tag::Int,
            Tag::Double,
            Tag::BNode,
            Tag::Decimal,
            Tag::DateTime,
            Tag::Date,
        ] {
            assert!(
                streaming_full::is_unchanged_base_tag(tag as u64),
                "{tag:?} must pass through unchanged"
            );
        }
        for tag_bits in [
            Tag::Undef as u64,
            Tag::Vocab as u64,
            Tag::Delta as u64,
            Tag::Local as u64,
            12,
            13,
            14,
            15,
        ] {
            assert!(
                !streaming_full::is_unchanged_base_tag(tag_bits),
                "tag bits {tag_bits} must not be treated as unchanged"
            );
        }

        for use_u32 in [true, false] {
            let live_bits = [0b1011_0101u64]; // live ids: 0, 2, 4, 5, 7
            let mut remap = streaming_full::RemapTable::new(8, use_u32);
            remap.set(0, 1);
            remap.set(2, 4);
            remap.set(4, 5);
            remap.set(5, 9);
            remap.set(7, 12);
            assert!(
                remap
                    .is_strictly_monotonic_for(&live_bits, 8, &|| Ok(()))
                    .unwrap()
            );

            // Surviving base ids stay strictly ordered across tags and remapped vocab ids.
            let sample = [
                Id::DEFAULT_GRAPH.0,
                Id::from_bool(false).0,
                Id::from_bool(true).0,
                Id::from_i64(0).unwrap().0,
                Id::from_i64(42).unwrap().0,
                Id::bnode(7).0,
                Id::new(crate::id::Tag::Vocab, 0).0,
                Id::new(crate::id::Tag::Vocab, 2).0,
                Id::new(crate::id::Tag::Vocab, 4).0,
                Id::new(crate::id::Tag::Vocab, 5).0,
                Id::new(crate::id::Tag::Vocab, 7).0,
                Id::new(Tag::Decimal, 1).0,
                Id::new(Tag::DateTime, 2).0,
                Id::new(Tag::Date, 3).0,
            ];
            let remapped: Vec<u64> = sample
                .iter()
                .map(|&raw| {
                    remap
                        .remap_base_id(crate::vocab::VocabIds::format5(8), raw)
                        .expect("valid surviving base id")
                })
                .collect();
            for pair in remapped.windows(2) {
                assert!(pair[0] < pair[1], "order broke: {} >= {}", pair[0], pair[1]);
            }

            // Dead vocab id, Delta, Local, Undef, and unknown tags are rejected.
            assert_eq!(
                remap.remap_base_id(
                    crate::vocab::VocabIds::format5(8),
                    Id::new(crate::id::Tag::Vocab, 1).0
                ),
                None
            );
            assert_eq!(
                remap.remap_base_id(crate::vocab::VocabIds::format5(8), Id::delta(0).0),
                None
            );
            assert_eq!(
                remap.remap_base_id(crate::vocab::VocabIds::format5(8), Id::local(0).0),
                None
            );
            assert_eq!(
                remap.remap_base_id(crate::vocab::VocabIds::format5(8), Id::UNDEF.0),
                None
            );
            assert_eq!(
                remap.remap_base_id(
                    crate::vocab::VocabIds::format5(8),
                    0xFu64 << crate::id::PAYLOAD_BITS
                ),
                None
            );

            // Equal target id breaks strict monotonicity.
            let mut equal = streaming_full::RemapTable::new(8, use_u32);
            equal.set(0, 1);
            equal.set(2, 4);
            equal.set(4, 4);
            equal.set(5, 9);
            equal.set(7, 12);
            assert!(
                !equal
                    .is_strictly_monotonic_for(&live_bits, 8, &|| Ok(()))
                    .unwrap()
            );

            // Reversed target id breaks strict monotonicity.
            let mut reversed = streaming_full::RemapTable::new(8, use_u32);
            reversed.set(0, 1);
            reversed.set(2, 6);
            reversed.set(4, 5);
            reversed.set(5, 9);
            reversed.set(7, 12);
            assert!(
                !reversed
                    .is_strictly_monotonic_for(&live_bits, 8, &|| Ok(()))
                    .unwrap()
            );

            // Missing live mapping fails verification.
            let mut missing = streaming_full::RemapTable::new(8, use_u32);
            missing.set(0, 1);
            missing.set(2, 4);
            missing.set(5, 9);
            missing.set(7, 12);
            assert!(
                !missing
                    .is_strictly_monotonic_for(&live_bits, 8, &|| Ok(()))
                    .unwrap()
            );
        }

        // Payload exceeding 60 bits fails verification.
        let mut overflow = streaming_full::RemapTable::new(2, false);
        overflow.set(0, crate::id::PAYLOAD_MASK + 1);
        assert!(
            !overflow
                .is_strictly_monotonic_for(&[1u64], 2, &|| Ok(()))
                .unwrap()
        );
    }

    #[test]
    fn streaming_full_cleanup_preserves_building_marker() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(BUILDING_FILE), b"marker").unwrap();
        std::fs::write(dir.path().join("vocab.dat"), b"partial").unwrap();
        std::fs::create_dir_all(dir.path().join("tmp")).unwrap();
        std::fs::write(dir.path().join("tmp/patterns.run"), b"scratch").unwrap();

        streaming_full::cleanup_dir_except_marker(dir.path()).unwrap();

        assert!(dir.path().join(BUILDING_FILE).is_file());
        assert!(!dir.path().join("vocab.dat").exists());
        assert!(!dir.path().join("tmp").exists());

        // Missing directory is treated as already clean, while non-NotFound errors surface.
        streaming_full::cleanup_dir_except_marker(&dir.path().join("missing-dir")).unwrap();
        let not_a_dir = dir.path().join("regular-file");
        std::fs::write(&not_a_dir, b"x").unwrap();
        let err = streaming_full::cleanup_dir_except_marker(&not_a_dir).unwrap_err();
        assert!(matches!(err, Error::Io(_)), "expected Io error, got {err}");

        // Root-level scratch verification removes leftover `.tmp` / `tmp` entries while
        // preserving published generation files and `BUILDING_FILE`.
        let pub_dir = tempfile::tempdir().unwrap();
        std::fs::write(pub_dir.path().join(BUILDING_FILE), b"marker").unwrap();
        std::fs::write(pub_dir.path().join("vocab.dat"), b"data").unwrap();
        std::fs::write(pub_dir.path().join("meta.json"), b"{}").unwrap();
        std::fs::write(pub_dir.path().join("vocab.num.values.tmp"), b"stale").unwrap();
        std::fs::write(pub_dir.path().join("reifiers.idx.run.0.tmp"), b"stale").unwrap();
        std::fs::create_dir_all(pub_dir.path().join("tmp")).unwrap();
        streaming_full::verify_no_root_scratch_files(pub_dir.path()).unwrap();
        assert!(pub_dir.path().join(BUILDING_FILE).is_file());
        assert!(pub_dir.path().join("vocab.dat").is_file());
        assert!(pub_dir.path().join("meta.json").is_file());
        assert!(!pub_dir.path().join("vocab.num.values.tmp").exists());
        assert!(!pub_dir.path().join("reifiers.idx.run.0.tmp").exists());
        assert!(!pub_dir.path().join("tmp").exists());
    }

    #[test]
    fn streaming_full_pre_admits_delta_keys_and_enforces_binding_private_memory_budget() {
        if in_writer_profile(false) {
            private_compaction_budget(false);
        }
    }

    #[cfg(unix)]
    #[test]
    fn format7_private_partitioned_builder_obeys_binding_budget() {
        if in_writer_profile(true) {
            private_compaction_budget(true);
        }
    }

    fn private_compaction_budget(partitioned: bool) {
        let limit = Arc::new(std::sync::atomic::AtomicU64::new(64 << 20));
        let live = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let peak = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let refused = Arc::new(std::sync::atomic::AtomicU64::new(0));

        let parent = sparkles_budget::MemoryDomain::new().parent(
            {
                let limit = limit.clone();
                let live = live.clone();
                let peak = peak.clone();
                let refused = refused.clone();
                move |bytes| {
                    let lim = limit.load(Ordering::SeqCst);
                    loop {
                        let cur = live.load(Ordering::SeqCst);
                        let next = cur.saturating_add(bytes);
                        if next > lim {
                            refused.fetch_add(1, Ordering::SeqCst);
                            return Err(sparkles_budget::ParentRefused::Limit {
                                limit: lim,
                                requested: next,
                                scope: sparkles_budget::Scope::Local,
                            });
                        }
                        if live
                            .compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                        {
                            peak.fetch_max(next, Ordering::SeqCst);
                            return Ok(());
                        }
                    }
                }
            },
            {
                let live = live.clone();
                move |bytes| {
                    live.fetch_sub(bytes, Ordering::SeqCst);
                }
            },
        );

        let store = Store::private_memory(crate::store::flat_options(), Some(parent)).unwrap();
        let mut nt = String::new();
        for i in 0..20 {
            nt.push_str(&format!("<urn:s{i}> <urn:p> \"v{i}\" .\n"));
        }
        store
            .load(&[crate::io::Source::from_bytes(
                nt.into_bytes(),
                crate::io::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        if partitioned {
            // The smallest partitioned plan requires a 128 MiB parent grant.
            let opts = CompactOptions {
                partial: Some(PartialMode::Off),
                force_reference_full: true,
                ..Default::default()
            };
            let before = live.load(Ordering::SeqCst);
            assert!(matches!(
                store.compact_with(&opts),
                Err(Error::BudgetExceeded(_))
            ));
            assert_eq!(live.load(Ordering::SeqCst), before);
            limit.store(256 << 20, Ordering::SeqCst);
            assert!(matches!(
                store.compact_with(&CompactOptions {
                    max_memory_bytes: Some(64 << 20),
                    ..opts
                }),
                Err(Error::BudgetExceeded(_))
            ));
            assert_eq!(live.load(Ordering::SeqCst), before);
        }
        // A generous parent admits the bounded partitioned reference builder.
        store
            .compact_with(&CompactOptions {
                force_reference_full: partitioned,
                partial: Some(PartialMode::Off),
                ..Default::default()
            })
            .unwrap();

        if partitioned {
            assert_eq!(
                store.snapshot().generation.meta.format_version,
                crate::format6::runs::VERSION
            );
            assert!(peak.load(Ordering::SeqCst) >= 128 << 20);
        }
        // Insert an oversized 512 KiB live delta literal under the generous limit.
        let big = "x".repeat(512 << 10);
        crate::sparql::update::update(
            &store,
            &format!("INSERT DATA {{ <urn:big> <urn:p> \"{big}\" }}"),
            &crate::sparql::QueryOptions::default(),
        )
        .unwrap();

        let live_before = live.load(Ordering::SeqCst);
        let tight_limit = live_before.saturating_add(128 << 10);
        limit.store(tight_limit, Ordering::SeqCst);
        peak.store(live_before, Ordering::SeqCst);
        refused.store(0, Ordering::SeqCst);

        let err = store
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Off),
                ..Default::default()
            })
            .unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "binding private_memory refusal must return BudgetExceeded, got {err}"
        );
        assert!(
            refused.load(Ordering::SeqCst) > 0,
            "expected parent budget refusal"
        );
        assert!(
            peak.load(Ordering::SeqCst) <= tight_limit,
            "peak {} exceeded tight limit {tight_limit}",
            peak.load(Ordering::SeqCst)
        );
        assert_eq!(
            live.load(Ordering::SeqCst),
            live_before,
            "compaction must release all leased bytes on failure"
        );
    }

    #[test]
    fn streaming_full_mixed_heuristic_and_binding_never_bypasses_and_preserves_store_opts_contract()
    {
        if !in_writer_profile(false) {
            return;
        }
        // 1. A small sort and a binding compaction limit
        // must NOT bypass into the unadmitted reference builder.
        let dir = tempfile::tempdir().unwrap();
        let mixed_root = dir.path().join("mixed-binding");
        let mixed = Store::open(
            &mixed_root,
            StoreOptions {
                bulk_threshold: 0,
                build: crate::builder::BuildOptions {
                    sort_mem_quads: Some(1),
                    ..crate::store::flat_options().build
                },
                ..crate::store::flat_options()
            },
        )
        .unwrap();
        let mut nt = String::new();
        for i in 0..40 {
            nt.push_str(&format!("<urn:s{i}> <urn:p> \"v{i}\" .\n"));
        }
        mixed
            .load(&[crate::io::Source::from_bytes(
                nt.as_bytes().to_vec(),
                crate::io::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        crate::sparql::update::update(
            &mixed,
            "INSERT DATA { <urn:new> <urn:p> \"d\" }",
            &crate::sparql::QueryOptions::default(),
        )
        .unwrap();
        let msgs: Arc<Mutex<Vec<String>>> = Default::default();
        let err = mixed
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Off),
                max_memory_bytes: Some(1024),
                progress: Some(Arc::new({
                    let msgs = msgs.clone();
                    move |m: &str| msgs.lock().push(m.to_string())
                })),
                ..Default::default()
            })
            .unwrap_err();
        let collected = msgs.lock().clone();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "mixed heuristic+binding must return BudgetExceeded, got {err}"
        );
        assert!(
            !collected
                .iter()
                .any(|m| m.starts_with("merging ") || m.starts_with("building permutations")),
            "binding limit must never fall back to unadmitted Builder, saw {collected:?}"
        );

        // 2. A generous private pool admits streaming even with a one-row sort.
        let parent = sparkles_budget::MemoryDomain::new().parent(|_| Ok(()), |_| {});
        let priv_store = Store::private_memory(
            StoreOptions {
                build: crate::builder::BuildOptions {
                    sort_mem_quads: Some(1),
                    ..crate::store::flat_options().build
                },
                ..crate::store::flat_options()
            },
            Some(parent),
        )
        .unwrap();
        crate::sparql::update::update(
            &priv_store,
            "INSERT DATA { <urn:a> <urn:p> \"b\" }",
            &crate::sparql::QueryOptions::default(),
        )
        .unwrap();
        let report = priv_store
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Off),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(report.quads, 1);
        crate::sparql::update::update(
            &priv_store,
            "INSERT DATA { <urn:b> <urn:p> \"c\" }",
            &crate::sparql::QueryOptions::default(),
        )
        .unwrap();

        // 3. `force_reference_full: true` must NOT bypass binding compaction limits (either
        // `CompactOptions::max_memory_bytes` or `private_memory`).
        let msgs: Arc<Mutex<Vec<String>>> = Default::default();
        let err = mixed
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Off),
                force_reference_full: true,
                max_memory_bytes: Some(32 << 20),
                progress: Some(Arc::new({
                    let msgs = msgs.clone();
                    move |m: &str| msgs.lock().push(m.to_string())
                })),
                ..Default::default()
            })
            .unwrap_err();
        let collected = msgs.lock().clone();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "force_reference_full with max_memory_bytes must return BudgetExceeded, got {err}"
        );
        assert!(
            collected.is_empty(),
            "force_reference_full with binding limit must not start Builder, saw {collected:?}"
        );
        let err = priv_store
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Off),
                force_reference_full: true,
                ..Default::default()
            })
            .unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "force_reference_full with private_memory must return BudgetExceeded, got {err}"
        );

        // 4. Persistent store with `StoreOptions::max_memory_bytes` (documented as an in-memory
        // commit data-size ceiling) and no explicit compaction limit must still compact normally.
        let persist_root = dir.path().join("persist-store-opt");
        let persist = Store::open(
            &persist_root,
            StoreOptions {
                bulk_threshold: 0,
                max_memory_bytes: Some(256 << 10),
                ..crate::store::flat_options()
            },
        )
        .unwrap();
        persist
            .load(&[crate::io::Source::from_bytes(
                nt.into_bytes(),
                crate::io::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        crate::sparql::update::update(
            &persist,
            "DELETE DATA { <urn:s0> <urn:p> \"v0\" }",
            &crate::sparql::QueryOptions::default(),
        )
        .unwrap();
        let msgs: Arc<Mutex<Vec<String>>> = Default::default();
        let rep = persist
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Off),
                progress: Some(Arc::new({
                    let msgs = msgs.clone();
                    move |m: &str| msgs.lock().push(m.to_string())
                })),
                ..Default::default()
            })
            .unwrap();
        let collected = msgs.lock().clone();
        assert_eq!(rep.mode, "full");
        assert_eq!(rep.quads, 39);
        assert_eq!(
            collected.last().map(String::as_str),
            Some(streaming_full::STREAMING_FULL_COMPLETE),
            "persistent store should ignore in-memory-only StoreOptions::max_memory_bytes, saw {collected:?}"
        );
    }

    #[test]
    fn streaming_full_accounts_for_delete_only_worker_scratch_and_empty_base_binding_budget() {
        if !in_writer_profile(false) {
            return;
        }
        // 1. Delete-only compaction on a full-block dataset (33,000 rows, patterns off) under a
        // 3.5 MiB binding compaction budget: passes vocabulary preflight (~3.1 MiB) and trips
        // specifically on permutation worker scratch admission (~4.1 MiB).
        let dir = tempfile::tempdir().unwrap();
        let del_root = dir.path().join("del-perm-budget");
        let store = Store::open(
            &del_root,
            StoreOptions {
                bulk_threshold: 0,
                build: crate::builder::BuildOptions {
                    patterns: false,
                    ..crate::store::flat_options().build
                },
                ..crate::store::flat_options()
            },
        )
        .unwrap();
        let mut nt = String::with_capacity(33_000 * 44);
        for i in 0..33_000 {
            nt.push_str(&format!(
                "<urn:s{:03}> <urn:p{:03}> \"v{i}\" .\n",
                i % 200,
                (i / 200) % 200
            ));
        }
        store
            .load(&[crate::io::Source::from_bytes(
                nt.into_bytes(),
                crate::io::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        crate::sparql::update::update(
            &store,
            "DELETE DATA { <urn:s000> <urn:p000> \"v0\" . <urn:s001> <urn:p000> \"v1\" }",
            &crate::sparql::QueryOptions::default(),
        )
        .unwrap();
        let err = store
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Off),
                threads: Some(4),
                max_memory_bytes: Some(3_600_000),
                ..Default::default()
            })
            .unwrap_err();
        match err {
            Error::BudgetExceeded(b) => {
                assert_eq!(b.limit, 3_600_000);
                assert!(
                    b.requested > 4_000_000,
                    "expected permutation-worker refusal (>4 MiB), got {b:?}"
                );
            }
            other => panic!("expected BudgetExceeded at permutation worker admission, got {other}"),
        }

        // 2. Under an 8 MiB binding budget with 7 threads requested, permutation workers clamp to
        // 1 (~5.7 MiB) and finish, then Step 5 node set and link sample admission
        // refuses cleanly instead of overrunning the limit.
        let err = store
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Off),
                threads: Some(7),
                max_memory_bytes: Some(8 << 20),
                ..Default::default()
            })
            .unwrap_err();
        match err {
            Error::BudgetExceeded(b) => {
                assert_eq!(b.limit, 8 << 20);
                assert!(
                    b.requested > 14_000_000,
                    "expected Step 5 node_sets_seen refusal (>14 MB), got {b:?}"
                );
            }
            other => panic!("expected BudgetExceeded at Step 5 node_sets_seen, got {other}"),
        }

        // 3. The link sample adds about 4 MiB to the single-worker node set peak.
        // The old 24 MiB budget must refuse cleanly. With 28 MiB the build still
        // has to clamp both permutation and node set concurrency to finish.
        let err = store
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Off),
                threads: Some(7),
                max_memory_bytes: Some(24 << 20),
                ..Default::default()
            })
            .unwrap_err();
        match err {
            Error::BudgetExceeded(b) => {
                assert_eq!(b.limit, 24 << 20);
                assert!(b.requested > b.limit && b.requested <= 28 << 20, "{b:?}");
            }
            other => panic!("expected BudgetExceeded for node sets and links, got {other}"),
        }
        let msgs: Arc<Mutex<Vec<String>>> = Default::default();
        let rep = store
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Off),
                threads: Some(7),
                max_memory_bytes: Some(28 << 20),
                progress: Some(Arc::new({
                    let msgs = msgs.clone();
                    move |m: &str| msgs.lock().push(m.to_string())
                })),
                ..Default::default()
            })
            .unwrap();
        let collected = msgs.lock().clone();
        assert_eq!(rep.mode, "full");
        assert_eq!(rep.quads, 32_998);
        assert_eq!(
            collected.last().map(String::as_str),
            Some(streaming_full::STREAMING_FULL_COMPLETE),
            "expected streaming completion, saw {collected:?}"
        );
        let check = crate::check::check(&del_root, &Default::default()).unwrap();
        assert_eq!(
            check.status,
            crate::check::Status::Ok,
            "{}",
            check.to_text()
        );

        // 4. Empty-base store with a binding compaction budget must not bypass checked admission.
        let empty_base_root = dir.path().join("empty-base-tight");
        let empty_base = Store::open(
            &empty_base_root,
            StoreOptions {
                bulk_threshold: 1_000_000,
                ..crate::store::flat_options()
            },
        )
        .unwrap();
        crate::sparql::update::update(
            &empty_base,
            "INSERT DATA { <urn:a> <urn:p> \"hello\" }",
            &crate::sparql::QueryOptions::default(),
        )
        .unwrap();
        let err = empty_base
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Off),
                max_memory_bytes: Some(256 << 10),
                ..Default::default()
            })
            .unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "empty-base binding budget must return BudgetExceeded, got {err}"
        );
    }

    #[test]
    fn pacing_counts_discarded_writes_and_cancels_inside_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::in_memory(StoreOptions::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let interrupt = store.compaction_interrupt_with_hooks(
            &CompactOptions {
                io_bytes_per_sec: Some(1),
                cancel: Some(cancel),
                ..Default::default()
            },
            dir.path(),
            None,
            Some(Arc::new(move |_| {
                flag.store(true, Ordering::Release);
                true
            })),
        );
        let path = dir.path().join("discarded");
        let mut out = crate::disk::WritebackFile::output(dir.path(), File::create(&path).unwrap());
        out.write_all(&[0; 128]).unwrap();
        drop(out);
        std::fs::remove_file(path).unwrap();
        assert!(matches!(interrupt(), Err(Error::Cancelled)));
    }

    #[test]
    fn pacing_deadline_can_pass_inside_the_hook() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), crate::store::flat_options()).unwrap();
        let output = dir.path().join("gen");
        std::fs::create_dir(&output).unwrap();
        std::fs::write(output.join("data"), [0; 100]).unwrap();
        let entered = Arc::new(AtomicBool::new(false));
        let marker = entered.clone();
        let interrupt = store.compaction_interrupt_with_hooks(
            &CompactOptions {
                io_bytes_per_sec: Some(1000),
                ..Default::default()
            },
            &output,
            None,
            Some(Arc::new(move |deadline| {
                marker.store(true, Ordering::Relaxed);
                std::thread::sleep(
                    deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(1),
                );
                true
            })),
        );
        interrupt().unwrap();
        assert!(entered.load(Ordering::Relaxed));
    }

    #[test]
    fn streaming_full_peer_stop_wakes_write_rate_pacing_without_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        let gen_dir = dir.path().join("gen");
        std::fs::create_dir_all(&gen_dir).unwrap();
        // 100 KiB at 1 byte/sec -> >100,000 s pacing backlog unless `peer_stop` breaks out.
        std::fs::write(gen_dir.join("data.bin"), vec![0u8; 100 << 10]).unwrap();
        let store = Store::open(&db, crate::store::flat_options()).unwrap();
        let peer_stop = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let interrupt = store.compaction_interrupt_with_hooks(
            &CompactOptions {
                io_bytes_per_sec: Some(1),
                cancel: Some(cancel.clone()),
                ..Default::default()
            },
            &gen_dir,
            Some(peer_stop.clone()),
            Some(Arc::new(move |_| {
                let _ = entered_tx.send(());
                true
            })),
        );
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let res = interrupt();
            let _ = done_tx.send(res);
        });
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker thread did not enter write-rate pacing wait within 2s");
        let t0 = Instant::now();
        peer_stop.store(true, Ordering::Release);
        let res = match done_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(res) => res,
            Err(_) => {
                // Best-effort bounded cleanup via `cancel`: never block forever in `handle.join()`
                // if a regression breaks cancellation too.
                cancel.store(true, Ordering::SeqCst);
                if done_rx.recv_timeout(Duration::from_secs(1)).is_ok() {
                    let _ = handle.join();
                }
                panic!("peer_stop failed to wake write-rate pacing within 2s");
            }
        };
        handle.join().unwrap();
        let elapsed = t0.elapsed();
        assert!(
            res.is_ok(),
            "peer_stop must exit write-rate pacing with Ok(()), not Cancelled; got {res:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "peer_stop failed to wake write-rate pacing promptly ({elapsed:?})"
        );
    }

    #[test]
    fn binding_merge_skips_unadmitted_sparse_prefetch() {
        check_binding_sparse_prefetch(crate::builder::VocabCodec::Front, 4 << 20);
    }

    #[test]
    fn binding_fsst_training_skips_unadmitted_sparse_prefetch() {
        // Allow the extra FSST training scratch alongside the vocabulary writer.
        check_binding_sparse_prefetch(crate::builder::VocabCodec::Fsst, 8 << 20);
    }

    fn check_binding_sparse_prefetch(codec: crate::builder::VocabCodec, limit: u64) {
        if !in_writer_profile(false) {
            return;
        }
        if !crate::index::io_hints() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                bulk_threshold: 0,
                build: crate::builder::BuildOptions {
                    vocab_codec: Some(codec),
                    threads: 1,
                    ..crate::store::flat_options().build
                },
                ..crate::store::flat_options()
            },
        )
        .unwrap();
        let data = b"<urn:a> <urn:p> <urn:b> .\n<urn:c> <urn:p> <urn:d> .\n";
        store
            .load(&[crate::io::Source::from_bytes(
                data.to_vec(),
                crate::io::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        crate::sparql::update::update(
            &store,
            "DELETE DATA { <urn:c> <urn:p> <urn:d> }",
            &Default::default(),
        )
        .unwrap();
        // Three surviving ids take the sparse path. The old generation's
        // bitmap records any speculative block-index allocation.
        let old = store.snapshot();
        let vocab = &old.generation.vocab;
        assert!(!vocab.prefetch_would_skip([0].into_iter()));
        let trained = Arc::new(AtomicBool::new(false));
        store.set_failpoint(
            "streaming-full-after-fsst-train",
            Some(Arc::new({
                let trained = trained.clone();
                let vocab = vocab.clone();
                move |_| {
                    assert!(
                        !vocab.prefetch_would_skip([0].into_iter()),
                        "unadmitted sparse prefetch during FSST training"
                    );
                    trained.store(true, Ordering::SeqCst);
                }
            })),
        );
        let report = store
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Off),
                max_memory_bytes: Some(limit),
                ..Default::default()
            })
            .unwrap();
        let fsst = codec == crate::builder::VocabCodec::Fsst;
        assert_eq!(trained.load(Ordering::SeqCst), fsst);
        assert_eq!(store.snapshot().generation.vocab.is_fsst(), fsst);
        assert_eq!(report.quads, 1);
        assert_eq!(store.snapshot().generation.vocab.len(), 3);
        assert!(
            !vocab.prefetch_would_skip([0].into_iter()),
            "unadmitted sparse prefetch"
        );
    }

    #[test]
    fn streaming_full_admits_merge_independently_of_sort_capacity() {
        if !in_writer_profile(false) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let opts = StoreOptions {
            bulk_threshold: 0,
            build: crate::builder::BuildOptions {
                sort_mem_quads: Some(1),
                ..crate::store::flat_options().build
            },
            ..crate::store::flat_options()
        };
        let store = Store::open(&root, opts).unwrap();
        let mut nt = String::new();
        for i in 0..50 {
            nt.push_str(&format!("<urn:s{i}> <urn:p> \"v{i}\" .\n"));
        }
        store
            .load(&[crate::io::Source::from_bytes(
                nt.into_bytes(),
                crate::io::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:new> <urn:p> \"delta\" } ; DELETE DATA { <urn:s0> <urn:p> \"v0\" }",
            &crate::sparql::QueryOptions::default(),
        )
        .unwrap();
        let msgs: Arc<Mutex<Vec<String>>> = Default::default();
        let report = store
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Off),
                progress: Some(Arc::new({
                    let msgs = msgs.clone();
                    move |m: &str| msgs.lock().push(m.to_string())
                })),
                ..Default::default()
            })
            .unwrap();
        let collected = msgs.lock().clone();
        assert_eq!(report.mode, "full");
        assert_eq!(report.quads, 50);
        assert!(
            collected
                .iter()
                .any(|m| m == streaming_full::STREAMING_FULL_COMPLETE),
            "a one-row sort must still admit the streaming merge, saw {collected:?}"
        );
        let check = crate::check::check(&root, &Default::default()).unwrap();
        assert_eq!(
            check.status,
            crate::check::Status::Ok,
            "{}",
            check.to_text()
        );
    }

    #[test]
    fn explicit_memory_budget_admits_streaming_compaction() {
        if !in_writer_profile(false) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let opts = StoreOptions {
            bulk_threshold: 0,
            build: crate::store::flat_options()
                .build
                .with_memory_budget(128 << 20),
            ..Default::default()
        };
        let store = Store::open(&root, opts).unwrap();
        let mut nt = String::new();
        for i in 0..40 {
            nt.push_str(&format!("<urn:s{i}> <urn:p> \"v{i}\" .\n"));
        }
        store
            .load(&[crate::io::Source::from_bytes(
                nt.into_bytes(),
                crate::io::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        // Deleting an existing triple adds no new terms, so partial rewrite would
        // normally qualify under `PartialMode::Always`.
        crate::sparql::update::update(
            &store,
            "DELETE DATA { <urn:s0> <urn:p> \"v0\" }",
            &crate::sparql::QueryOptions::default(),
        )
        .unwrap();

        let snap = store.snapshot();
        let merge_dir = dir.path().join("merge-out");
        let interrupt: crate::builder::InterruptFn = Arc::new(|| Ok(()));
        assert!(
            store
                .build_merged(
                    &snap,
                    &merge_dir,
                    0,
                    &interrupt,
                    &store.build_options(&snap.generation),
                    None
                )
                .unwrap()
                .is_some_and(|(_, kind)| kind == "streaming"),
            "a small merge fits the explicit budget"
        );

        let msgs: Arc<Mutex<Vec<String>>> = Default::default();
        let report = store
            .compact_with(&CompactOptions {
                partial: Some(PartialMode::Always),
                progress: Some(Arc::new({
                    let msgs = msgs.clone();
                    move |m: &str| msgs.lock().push(m.to_string())
                })),
                ..Default::default()
            })
            .unwrap();
        let collected = msgs.lock().clone();
        assert_eq!(report.mode, "full");
        assert!(
            report
                .full_reason
                .as_deref()
                .is_some_and(|r| r.contains("memory limit")),
            "expected memory-limit reason for skipping partial compaction, got {:?}",
            report.full_reason
        );
        assert!(
            collected
                .iter()
                .any(|m| m == streaming_full::STREAMING_FULL_COMPLETE),
            "expected admitted streaming merge, saw {collected:?}"
        );
        assert_eq!(report.quads, 39);
        let check = crate::check::check(&root, &Default::default()).unwrap();
        assert_eq!(
            check.status,
            crate::check::Status::Ok,
            "{}",
            check.to_text()
        );
    }

    #[test]
    fn streaming_node_estimate_can_fall_back_only_to_an_admitted_builder() {
        if !in_writer_profile(false) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let store = Store::open(
            &root,
            StoreOptions {
                bulk_threshold: 0,
                build: crate::store::flat_options()
                    .build
                    .with_memory_budget(192 << 20),
                ..Default::default()
            },
        )
        .unwrap();
        store
            .load(&[crate::io::Source::from_bytes(
                b"<urn:s> <urn:p> <urn:o> .\n".to_vec(),
                crate::io::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:new> <urn:p> <urn:o> }",
            &Default::default(),
        )
        .unwrap();
        // Reproduce a high distinct-node estimate after writing the permutations
        // without constructing a million-row fixture for every test run.
        let snap = store.snapshot();
        let out = dir.path().join("stage");
        let interrupt: crate::builder::InterruptFn = Arc::new(|| Ok(()));
        let estimate = &store.compaction.node_set_estimate;
        estimate.store(256 << 20, Ordering::Relaxed);
        assert!(
            store
                .build_merged(
                    &snap,
                    &out,
                    0,
                    &interrupt,
                    &store.build_options(&snap.generation),
                    None
                )
                .unwrap()
                .is_none()
        );
        assert_eq!(estimate.load(Ordering::Relaxed), 0);
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
        estimate.store(256 << 20, Ordering::Relaxed);
        let options = CompactOptions {
            partial: Some(PartialMode::Off),
            ..Default::default()
        };
        assert!(matches!(
            store.compact_with(&CompactOptions {
                max_memory_bytes: Some(512 << 20),
                ..options.clone()
            }),
            Err(Error::BudgetExceeded(_))
        ));
        assert_eq!(estimate.load(Ordering::Relaxed), 0);
        assert_eq!(snap.commit, store.snapshot().commit);
        estimate.store(256 << 20, Ordering::Relaxed);
        assert_eq!(store.compact_with(&options).unwrap().quads, 2);
        assert_eq!(estimate.load(Ordering::Relaxed), 0);
        assert_eq!(
            crate::check::check(&root, &Default::default())
                .unwrap()
                .status,
            crate::check::Status::Ok
        );
    }

    #[test]
    fn explicit_memory_budget_is_binding_in_streaming_full_and_helpers() {
        if !in_writer_profile(false) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let store = Store::open(
            &root,
            StoreOptions {
                bulk_threshold: 0,
                ..crate::store::flat_options()
            },
        )
        .unwrap();
        let mut nt = String::new();
        for i in 0..40 {
            nt.push_str(&format!("<urn:s{i}> <urn:p> \"v{i}\" .\n"));
        }
        store
            .load(&[crate::io::Source::from_bytes(
                nt.into_bytes(),
                crate::io::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:new> <urn:p> \"delta\" }",
            &crate::sparql::QueryOptions::default(),
        )
        .unwrap();

        // When streaming_full runs with an explicit `bopts.memory_budget` (e.g., alongside
        // a generous `CompactOptions::max_memory_bytes`), `bopts.memory_budget` must act as
        // a binding limit rather than falling back or bypassing finalization checks.
        let snap = store.snapshot();
        let out_dir = dir.path().join("streaming-bound");
        std::fs::create_dir_all(&out_dir).unwrap();
        let peer_stop = AtomicBool::new(false);
        let interrupt: crate::builder::InterruptFn = Arc::new(|| Ok(()));
        let tight_bopts = crate::builder::BuildOptions::default().with_memory_budget(1024);
        let err = match streaming_full::try_build(
            &store,
            &snap,
            &out_dir,
            0,
            &CompactOptions {
                partial: Some(PartialMode::Off),
                max_memory_bytes: Some(1 << 30),
                ..Default::default()
            },
            &tight_bopts,
            &peer_stop,
            &interrupt,
            None,
        ) {
            Err(err) => err,
            Ok(streaming_full::Outcome::Built(_)) => {
                panic!("streaming_full must not succeed under a 1024-byte explicit memory_budget")
            }
            Ok(streaming_full::Outcome::Fallback(reason)) => {
                panic!("streaming_full must fail with BudgetExceeded, not fallback ({reason})")
            }
        };
        assert!(
            matches!(
                err,
                Error::BudgetExceeded(b)
                    if b.kind == crate::BudgetKind::Memory && b.limit == 1024
            ),
            "streaming_full must enforce explicit bopts.memory_budget as a binding limit, got {err}"
        );

        // `StreamingMemory::try_admit_binding_only` must strictly enforce an explicit
        // `bopts.memory_budget` during finalization rather than treating it as heuristic-only.
        let mut mem =
            streaming_full::StreamingMemory::new(112 << 20, Some(128 << 20), None).unwrap();
        assert!(mem.try_admit_binding_only(64 << 20).unwrap());
        assert!(matches!(
            mem.try_admit_binding_only(65 << 20),
            Err(Error::BudgetExceeded(b))
                if b.kind == crate::BudgetKind::Memory && b.limit == (128 << 20)
        ));

        // `correlations::node_sets_with_links` must derive its budget from `bopts` instead
        // of host defaults.
        let gen_dir = snap.generation.dir.as_deref().unwrap();
        let err = crate::builder::correlations::node_sets_with_links(
            gen_dir,
            None,
            1,
            crate::builder::correlations::MAX_NODE_SETS_SEEN,
            &[],
            &tight_bopts,
            &|| Ok(()),
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(b) if b.kind == crate::BudgetKind::Memory),
            "node_sets_with_links must enforce explicit BuildOptions::memory_budget, got {err}"
        );

        // `stats_collector::incremental_pool_for` must scale its grant from `bopts` instead
        // of host defaults.
        let small_pool = crate::builder::stats_collector::incremental_pool_for(
            &crate::builder::BuildOptions::default().with_memory_budget(128 << 20),
        )
        .unwrap();
        let large_pool = crate::builder::stats_collector::incremental_pool_for(
            &crate::builder::BuildOptions::default().with_memory_budget(4 << 30),
        )
        .unwrap();
        let Err(sparkles_budget::ParentRefused::Limit {
            limit: small_limit, ..
        }) = small_pool.reserve(u64::MAX)
        else {
            panic!("expected finite grant for 128 MiB incremental pool");
        };
        let Err(sparkles_budget::ParentRefused::Limit {
            limit: large_limit, ..
        }) = large_pool.reserve(u64::MAX)
        else {
            panic!("expected finite grant for 4 GiB incremental pool");
        };
        assert!(
            small_limit < large_limit && small_limit <= (64 << 20),
            "incremental_pool_for must scale with memory_budget (small={small_limit}, large={large_limit})"
        );
        assert!(matches!(
            crate::builder::stats_collector::incremental_pool_for(&tight_bopts),
            Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory
        ));
    }
}

#[cfg(all(test, unix))]
#[test]
fn format7_pacing_counts_copies_but_not_links() {
    let tmp = tempfile::tempdir().unwrap();
    let seed = tmp.path().join("seed");
    std::fs::write(&seed, [0; 8192]).unwrap();
    let dir = tmp.path().join("candidate");
    std::fs::create_dir(&dir).unwrap();
    let meter = crate::disk::WriteMeter::start(&dir);
    std::fs::hard_link(&seed, dir.join("link")).unwrap();
    std::fs::copy(&seed, dir.join("copy")).unwrap();
    std::fs::write(dir.join("new"), [0; 128]).unwrap();
    assert_eq!(paced_bytes(&meter, &dir), 8192 + 128);
}
