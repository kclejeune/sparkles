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

use super::link::{LINK_FILE, LinkFile, OVERLAY_FILE, Overlay, Segment};
use super::partial::{self, PartialMode};
use super::*;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64};
use std::time::{Duration, Instant};

/// The file in a dataset directory that holds the dataset's own compaction settings.
pub const COMPACTION_FILE: &str = "compaction.json";

/// The file that marks a generation directory as a compaction's unfinished build.
const BUILDING_FILE: &str = "compacting";

/// A catch-up round that finds fewer commits than this is the last one, and runs under
/// the writer lock.
const LAST_ROUND: usize = 64;
/// Catch-up rounds without the writer lock, at most.
const MAX_ROUNDS: usize = 16;
/// Builder temporary files per quad, for the free-space estimate.
const TEMP_BYTES_PER_QUAD: u64 = 32;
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

    /// The delta size at which the relative trigger fires for a base of `base_quads`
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
        let threshold = self.threshold(m.base_quads);
        if delta >= threshold {
            return t(
                TriggerKind::Ratio,
                format!(
                    "delta of {delta} quads reached {threshold} ({} + {} x {} base quads)",
                    self.min_delta_quads, self.delta_ratio, m.base_quads
                ),
            );
        }
        if self.max_delta_mb > 0 && m.delta_bytes >= self.max_delta_mb << 20 {
            return t(
                TriggerKind::DeltaBytes,
                format!(
                    "delta of about {} reached maxDeltaMb {}",
                    crate::error::human_bytes(m.delta_bytes),
                    self.max_delta_mb
                ),
            );
        }
        if self.max_wal_mb > 0 && m.wal_bytes >= self.max_wal_mb << 20 {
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
            && m.idle_ms.is_some_and(|i| i >= self.idle_seconds * 1000)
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
                .is_some_and(|a| a >= self.max_age_seconds * 1000)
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
    /// `running`, `bulk-load`, `backup`, `history` or `disk`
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
}

/// What the store tracks for the compaction policy, readable without the writer lock.
pub(crate) struct Track {
    /// the commit the current generation's base holds
    base_seq: AtomicU64,
    /// when the oldest commit not yet compacted was made (`NONE`: no such commit)
    oldest_change_ms: AtomicI64,
    /// when the last commit was made (`NONE`: not known)
    last_commit_ms: AtomicI64,
    /// a bulk commit is rebuilding the generation
    pub rebuilding: AtomicBool,
    /// a compaction is running
    pub running: AtomicBool,
    /// the generation number a background compaction builds (0: none)
    pub reserved: AtomicU32,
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
            rebuilding: AtomicBool::new(false),
            running: AtomicBool::new(false),
            reserved: AtomicU32::new(0),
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

/// Clears `Track::rebuilding` when a bulk rebuild ends, however it ends.
pub(crate) struct Rebuilding<'a>(pub &'a AtomicBool);

impl Drop for Rebuilding<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

// --------------------------------------------------------------- compact ------

/// How [`Store::compact_with`] builds.
#[derive(Clone, Default)]
pub struct CompactOptions {
    /// threads for the build (`None`: the global pool, every core)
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
    /// build the spatial index base under the writer lock at the switch, as before it
    /// was built with the generation (for measurements)
    #[doc(hidden)]
    pub geo_at_switch: bool,
    /// force full compaction through the reference bulk-builder path instead of the
    /// streaming remapped path (for differential tests and measurements)
    #[doc(hidden)]
    pub force_reference_full: bool,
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

thread_local! {
    static ACTIVE_COMPACTIONS: std::cell::RefCell<Vec<uuid::Uuid>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// RAII registration of an active compaction on the current thread so same-thread or
/// worker-thread callbacks (including Rayon build workers) cannot self-deadlock by
/// force-deleting the branch being compacted.
struct ActiveCompactionGuard(uuid::Uuid);

impl ActiveCompactionGuard {
    fn enter(id: uuid::Uuid) -> Self {
        ACTIVE_COMPACTIONS.with(|active| active.borrow_mut().push(id));
        Self(id)
    }
}

impl Drop for ActiveCompactionGuard {
    fn drop(&mut self) {
        ACTIVE_COMPACTIONS.with(|active| {
            let mut active = active.borrow_mut();
            if let Some(pos) = active.iter().rposition(|id| *id == self.0) {
                active.remove(pos);
            }
        });
    }
}

/// Whether the current thread is actively executing a compaction on `store`.
pub(super) fn owns_compaction(store: &Store) -> bool {
    let id = store.dataset_id();
    ACTIVE_COMPACTIONS.with(|active| active.borrow().contains(&id))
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
        let n = match self.gen_.vocab.find(&key) {
            Ok(i) => Id::vocab(i),
            Err(_) => self.gen_.intern_delta_key(&key)?,
        };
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
    // SAFETY: gettid has no preconditions; setpriority only reads its arguments, and
    // its failure (an unprivileged caller may only lower priority) is ignored
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS, tid, 10);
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
        target.compact_inner(o, Some((self, source)))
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

    /// What the compaction policy looks at, measured without the writer lock.
    /// The rebuilds this store published since it was opened, with their durations:
    /// compactions and bulk commits. They are counted in memory only.
    pub fn rebuilds(&self, reason: RebuildReason) -> RebuildHistogram {
        self.compaction.rebuilds.get(reason)
    }

    pub fn compaction_measures(&self) -> CompactionMeasures {
        let snap = self.snapshot();
        let now = self.now_ms();
        let t = &self.compaction;
        let since = |ms: i64| (ms != NONE).then(|| now.saturating_sub(ms).max(0) as u64);
        // a linked branch counts its own changes, those since its starting commit, for
        // the delta-size triggers: the delta it inherited is not its to compact away
        let inherited = snap.generation.linked().map_or(0, |l| {
            (l.base_delta.inserts() + l.base_delta.deletes()) as u64
        });
        CompactionMeasures {
            generation: snap.generation.name.clone(),
            base_seq: t.base_seq.load(Ordering::Relaxed),
            head: snap.commit,
            base_quads: snap.generation.meta.quads,
            delta_quads: ((snap.delta.inserts() + snap.delta.deletes()) as u64)
                .saturating_sub(inherited),
            delta_inserts: snap.delta.inserts() as u64,
            delta_deletes: snap.delta.deletes() as u64,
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
        if self.compaction.rebuilding.load(Ordering::Relaxed) {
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
        let quads = snap.len();
        let base = snap.generation.meta.quads.max(1);
        let scaled = (snap.generation.disk_bytes() as f64 * quads as f64 / base as f64) as u64;
        scaled + quads * TEMP_BYTES_PER_QUAD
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
            g.bytes = dir_size(&g.dir);
            let base = CommitInfo {
                seq: head,
                ..g.base
            };
            let entry = crate::history::GenEntry {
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
        self.compact_inner(o, None)
    }

    fn compact_inner(
        &self,
        o: &CompactOptions,
        relink: Option<(&Store, RelinkSource)>,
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
        // Wrap any user progress callback so invocations from Rayon build-pool workers
        // or helper threads also carry the active-compaction registration.
        let wrapped_opts = o.progress.as_ref().map(|p| {
            let p = p.clone();
            let mut cloned = o.clone();
            cloned.progress = Some(Arc::new(move |msg: &str| {
                let _guard = ActiveCompactionGuard::enter(id);
                p(msg);
            }));
            cloned
        });
        let o = wrapped_opts.as_ref().unwrap_or(o);
        let cancelled = || o.cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed));
        // start: the snapshot to build, with the tap on from its commit
        let (snap0, base, base_configuration, next_bnode, name, dir, tmp) = {
            let mut w = self.lock_writer_writable(&crate::guard::WriteOptions {
                cancel: o.cancel.clone(),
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
            let snap = self.snapshot();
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
                    let cur = commit::generation_number(&snap.generation.name);
                    let n = cur.max(self.compaction.reserved.load(Ordering::Relaxed)) + 1;
                    self.compaction.reserved.store(n, Ordering::Relaxed);
                    let name = format!("gen-{n:04}");
                    let dir = root.join(&name);
                    if dir.exists() {
                        std::fs::remove_dir_all(&dir)?;
                    }
                    (dir, name, None)
                }
                None => {
                    let t = tempfile::Builder::new().prefix("sparkles-mem-").tempdir()?;
                    (t.path().to_path_buf(), "mem".to_string(), Some(t))
                }
            };
            w.tap = Some(Tap {
                active: run.active.clone(),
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
        let build = (relink.is_none()).then(|| self.build_options(&snap0.generation));
        if self.root.is_some() {
            self.check_branch_writable()?;
            run.dir = Some(dir.clone());
            self.quota.exclude(self.dataset_id(), Some(&dir));
            // Marks the directory as this dataset's unfinished build. Earlier releases
            // remove a marked directory at open, and this one removes every
            // generation newer than CURRENT (see `history::remove_newer_generations`).
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join(BUILDING_FILE), self.dataset_id().to_string())?;
        }
        self.failpoint("compact-started");
        let tb = Instant::now();
        let pool = build_pool(o, self.opts.build.threads)?;
        let mode = o
            .partial
            .unwrap_or_else(|| self.compaction.settings.lock().partial.unwrap_or_default());
        let (meta, how) = match &relink {
            Some((main, source)) => self
                .build_relinked(main, source, &snap0, &dir, &name, next_bnode, o)
                .map(|meta| (meta, How::Relink)),
            None => {
                let build = build.expect("a rebuild has captured build options");
                let write = || self.build_new(&snap0, &dir, next_bnode, o, mode, build);
                match &pool {
                    Some(p) => p.install(write),
                    None => write(),
                }
            }
        }?;
        let mut build = tb.elapsed();
        self.failpoint("compact-built");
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
        let gen_ = Arc::new(gen_);
        // the spatial index base of the new generation, built now rather than at the
        // switch: it depends on the generation alone, and the switch adds the overlay of
        // the commits carried over
        let geo = if o.geo_at_switch {
            None
        } else {
            let tg = Instant::now();
            let base_only = self.base_snapshot(&gen_, base.seq);
            let stop = || cancelled();
            let pre = match &pool {
                Some(p) => p.install(|| self.prebuild_geo(&base_only, &snap0, &stop)),
                None => self.prebuild_geo(&base_only, &snap0, &stop),
            };
            build += tg.elapsed();
            pre
        };
        // the vector indexes too: carried over from the old generation's, so searches
        // after the switch use a graph at once
        {
            let tv = Instant::now();
            let base_only = self.base_snapshot(&gen_, base.seq);
            let stop = || cancelled();
            match &pool {
                Some(p) => p.install(|| self.prebuild_vectors(&base_only, &snap0, base.seq, &stop)),
                None => self.prebuild_vectors(&base_only, &snap0, base.seq, &stop),
            }
            build += tv.elapsed();
        }
        self.failpoint("compact-indexed");
        if cancelled() {
            return Err(Error::Cancelled);
        }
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
            let (batch, view) = {
                let mut w = match self.lock_writer_writable(&crate::guard::WriteOptions {
                    cancel: o.cancel.clone(),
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
                let batch = std::mem::take(&mut w.tap.as_mut().expect("checked above").commits);
                (batch, self.snapshot())
            };
            cu.apply(&batch, &view, o)?;
            if batch.len() < LAST_ROUND {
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
        // the switch, under the writer lock
        let mut w = match self.lock_writer_writable(&crate::guard::WriteOptions {
            cancel: o.cancel.clone(),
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
        let rest = std::mem::take(&mut w.tap.as_mut().expect("checked above").commits);
        let view = self.snapshot();
        cu.apply(&rest, &view, o)?;
        if cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(g) = &self.group {
            cu.sync(&mut g.vocab.lock())?;
        }
        w.next_bnode = w.next_bnode.max(cu.next_bnode);
        let new_no = commit::generation_number(&name);
        if let Some(root) = &self.root {
            // the new generation's files, its log and its base commit are durable before
            // CURRENT names it; a crash before the switch leaves the old one current
            std::fs::remove_file(dir.join(BUILDING_FILE))?;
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
            if let Some(why) = superseded(&w) {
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
            Some(self.branching.publish_fence.read_arc())
        } else {
            None
        };
        if let Some(why) = superseded(&w) {
            return Ok(abandoned(why));
        }
        if let Some(root) = &self.root {
            if let Err(f) = self.switch_generation(&mut w, root, &name) {
                if f.maybe_switched {
                    w.tap = None;
                    run.published = true;
                }
                return Err(f.error);
            }
            run.published = true;
            if relink.is_some() {
                self.failpoint("relink-current");
            }
            let index = std::mem::replace(&mut cu.index, wal::WalIndex::new(base.seq));
            self.adopt_generation_log(
                &mut w,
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
                g.bytes = dir_size(&g.dir);
            }
            h.gens.insert(
                new_no,
                crate::history::GenEntry {
                    name: name.clone(),
                    dir: dir.clone(),
                    base,
                    end: view.commit,
                    bytes: 0,
                },
            );
            retired = self.retire_locked(&mut h, new_no, view.commit);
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
        build: crate::builder::BuildOptions,
    ) -> Result<(IndexMeta, How)> {
        let codec = snap.generation.vocab_codec();
        let why = match mode {
            PartialMode::Off => "partial compaction is off".to_string(),
            // a partial compaction copies the vocabulary as it is
            _ if build.vocab_codec != Some(codec) => format!(
                "the vocabulary codec changes from {codec} to {}",
                build.vocab_codec.expect("the build has a vocabulary codec")
            ),
            _ if build.patterns
                && snap.generation.patterns.file.is_none()
                && (snap.generation.meta.patterns.is_none()
                    || snap.generation.patterns.missing.as_deref()
                        == Some(crate::patterns::DISABLED_FOR_BUILD)) =>
            {
                "the previous generation has no predicate patterns to update".into()
            }
            _ => match partial::plan(snap) {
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
                        build.patterns,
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
        if let Some(t) = o.threads {
            bopts.threads = t.max(1);
        }
        let interrupt = self.compaction_interrupt(o, dir);
        if !o.force_reference_full {
            match streaming_full::try_build(self, snap, dir, next_bnode, o, &bopts, &interrupt)? {
                streaming_full::Outcome::Built(meta) => return Ok(meta),
                streaming_full::Outcome::Fallback(reason) => {
                    tracing::debug!(
                        target: "sparkles::store::compaction",
                        "streaming full compaction falling back to reference builder: {reason}"
                    );
                    streaming_full::cleanup_dir_except_marker(dir)?;
                }
            }
        }
        self.build_compacted_reference(snap, dir, o, bopts, interrupt)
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
        let mut builder = Builder::new(dir, bopts)?.with_interrupt(interrupt.clone());
        if let Some(p) = &o.progress {
            builder = builder.with_progress(p.clone());
        }
        write_snapshot(&builder, snap, None, |_| Ok(true), &[])?;
        builder.add_prefixes(self.prefixes());
        let meta = builder.finish()?;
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
        let cancel = o.cancel.clone();
        let reserve = self.root.as_ref().and(self.opts.min_free_disk_bytes);
        let rate = o.io_bytes_per_sec.filter(|r| *r > 0);
        let dir = dir.to_path_buf();
        let start = Instant::now();
        Arc::new(move || {
            let stop = || cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed));
            if stop() {
                return Err(Error::Cancelled);
            }
            if let Some(r) = reserve {
                crate::disk::check_reserve(&dir, r, 0, false)?;
            }
            if let Some(rate) = rate {
                // ahead of the rate: wait until the bytes written so far are due
                let due = Duration::from_secs_f64(dir_size(&dir) as f64 / rate as f64);
                while start.elapsed() < due {
                    if stop() {
                        return Err(Error::Cancelled);
                    }
                    std::thread::sleep((due - start.elapsed()).min(Duration::from_millis(100)));
                }
            }
            Ok(())
        })
    }
}

/// The thread pool a compaction builds in: its own when `o` limits the threads or
/// lowers their priority (`None`: the global pool). `threads` is the default count.
fn build_pool(o: &CompactOptions, threads: usize) -> Result<Option<rayon::ThreadPool>> {
    if o.threads.is_none() && !o.low_priority {
        return Ok(None);
    }
    let low = o.low_priority;
    rayon::ThreadPoolBuilder::new()
        .num_threads(o.threads.unwrap_or(threads).max(1))
        .thread_name(|i| format!("compact-{i}"))
        .start_handler(move |_| {
            if low {
                lower_priority();
            }
        })
        .build()
        .map(Some)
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
    if let Ok(id) = generation.vocab.find(key) {
        return Ok(Id::vocab(id));
    }
    generation.intern_delta_key(key)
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
    use crate::builder::correlations::{self, RestTally};
    use crate::builder::{
        BuildOptions, FEATURE_FSST_VOCAB, FORMAT_VERSION, INTERRUPT_EVERY, IndexMeta, InterruptFn,
        MAX_CHARSETS, PredicateStat, Stats, VocabCodec, class_item, now_rfc3339,
    };
    use crate::index::PermWriter;
    use crate::vocab::{FC_BLOCK, Vocab, VocabWriter, fsst};
    use rayon::prelude::*;
    use rustc_hash::{FxHashMap, FxHashSet};
    use std::cmp::Reverse;

    /// Distinct characteristic sets counted while streaming SPO, matching `builder.rs`.
    const MAX_CHARSETS_SEEN: usize = 1 << 20;
    /// Blocks sampled per key kind for FSST table training.
    const FSST_TRAIN_BLOCKS: usize = 64;
    /// Live base vocab ids decoded per chunk during the vocabulary merge.
    const VOCAB_CHUNK_IDS: usize = 4096;
    /// Delta vocab ids resolved per read-lock chunk.
    const DELTA_KEY_CHUNK: usize = 4096;

    const DEAD_U32: u32 = u32::MAX;
    const DEAD_U64: u64 = u64::MAX;

    pub(super) enum Outcome {
        Built(IndexMeta),
        Fallback(&'static str),
    }

    enum MergeAbort {
        Error(Error),
        NonMonotonic(&'static str),
    }

    enum PermStreamResult {
        Done(Perm, Option<Box<StreamingStatsCollector>>, u64),
        Fallback(&'static str),
    }

    /// Removes the temporary scratch directory on drop (normal finish, fallback, or error).
    struct TmpDirGuard(PathBuf);

    impl Drop for TmpDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Remove everything streaming compaction wrote inside `dir` except `BUILDING_FILE`,
    /// so a fallback to [`Builder`] starts from a clean generation directory.
    pub(super) fn cleanup_dir_except_marker(dir: &Path) -> Result<()> {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return Ok(());
        };
        for entry in rd {
            let entry = entry?;
            if entry.file_name() == BUILDING_FILE {
                continue;
            }
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                std::fs::remove_dir_all(path)?;
            } else {
                std::fs::remove_file(path)?;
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

    /// Compact `old_vocab_id -> new_vocab_id` table.
    pub(super) enum RemapTable {
        U32(Vec<u32>),
        U64(Vec<u64>),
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
            }
        }

        /// Verify that every live base vocabulary id maps to a valid 60-bit payload in
        /// strictly increasing order.
        pub(super) fn is_strictly_monotonic_for(&self, live_bits: &[u64], len: usize) -> bool {
            let mut prev: Option<u64> = None;
            for (w_idx, &word) in live_bits.iter().enumerate() {
                let mut w = word;
                while w != 0 {
                    let bit = w.trailing_zeros() as usize;
                    w &= w - 1;
                    let old = w_idx * 64 + bit;
                    if old >= len {
                        return false;
                    }
                    let Some(new_id) = self.get(old) else {
                        return false;
                    };
                    if new_id > crate::id::PAYLOAD_MASK {
                        return false;
                    }
                    if prev.is_some_and(|p| new_id <= p) {
                        return false;
                    }
                    prev = Some(new_id);
                }
            }
            true
        }

        /// Translate one id from a surviving base quad; returns `None` for any unmapped
        /// or non-monotonic tag.
        #[inline]
        pub(super) fn remap_base_id(&self, raw: u64) -> Option<u64> {
            let tag_bits = raw >> crate::id::PAYLOAD_BITS;
            if tag_bits == Tag::Vocab as u64 {
                let new_payload = self.get((raw & crate::id::PAYLOAD_MASK) as usize)?;
                (new_payload <= crate::id::PAYLOAD_MASK).then(|| Id::vocab(new_payload).0)
            } else if is_unchanged_base_tag(tag_bits) {
                Some(raw)
            } else {
                None
            }
        }

        #[inline]
        pub(super) fn remap_base_key(&self, k: Key) -> Option<Key> {
            Some([
                self.remap_base_id(k[0])?,
                self.remap_base_id(k[1])?,
                self.remap_base_id(k[2])?,
                self.remap_base_id(k[3])?,
            ])
        }

        #[inline]
        fn remap_delta_id(&self, delta_remap: &FxHashMap<u64, u64>, raw: u64) -> Option<u64> {
            let tag_bits = raw >> crate::id::PAYLOAD_BITS;
            if tag_bits == Tag::Vocab as u64 {
                let new_payload = self.get((raw & crate::id::PAYLOAD_MASK) as usize)?;
                (new_payload <= crate::id::PAYLOAD_MASK).then(|| Id::vocab(new_payload).0)
            } else if tag_bits == Tag::Delta as u64 {
                let new_payload = *delta_remap.get(&(raw & crate::id::PAYLOAD_MASK))?;
                (new_payload <= crate::id::PAYLOAD_MASK).then(|| Id::vocab(new_payload).0)
            } else if is_unchanged_base_tag(tag_bits) {
                Some(raw)
            } else {
                None
            }
        }
    }

    /// Memory admission tracker for streaming compaction working sets.
    struct StreamingMemory {
        limit: u64,
        used: u64,
        lease: Option<sparkles_budget::MemoryLease>,
    }

    impl StreamingMemory {
        fn new(
            limit: u64,
            private_memory: Option<&Mutex<sparkles_budget::LiveCredit>>,
        ) -> Option<Self> {
            let lease = match private_memory {
                Some(pm) => Some(pm.lock().parent().reserve(0).ok()?),
                None => None,
            };
            Some(StreamingMemory {
                limit,
                used: 0,
                lease,
            })
        }

        fn try_admit(&mut self, bytes: u64) -> bool {
            let Some(next) = self.used.checked_add(bytes) else {
                return false;
            };
            if next > self.limit {
                return false;
            }
            if let Some(lease) = &mut self.lease
                && lease.try_grow(bytes).is_err()
            {
                return false;
            }
            self.used = next;
            true
        }

        fn release(&mut self, bytes: u64) {
            let drop_bytes = bytes.min(self.used);
            self.used -= drop_bytes;
            if let Some(lease) = &mut self.lease {
                let _ = lease.shrink(drop_bytes);
            }
        }
    }

    #[inline]
    fn bit_is_set(bits: &[u64], id: usize) -> bool {
        (bits[id >> 6] >> (id & 63)) & 1 != 0
    }

    #[inline]
    fn set_bit(bits: &mut [u64], id: usize) {
        bits[id >> 6] |= 1u64 << (id & 63);
    }

    fn has_stats(perm: Perm) -> bool {
        matches!(
            perm,
            Perm::Spo | Perm::Osp | Perm::Pso | Perm::Pos | Perm::Gspo
        )
    }

    /// Collects planner statistics while a permutation is streamed in sorted order,
    /// matching `builder::StatsCollector`.
    struct StreamingStatsCollector {
        perm: Perm,
        rdf_type: Option<u64>,
        prev: Option<Key>,
        distinct0: u64,
        runs: bool,
        run_count: u64,
        run_distinct1: u64,
        out: Vec<(u64, u64, u64)>,
        classes: Vec<(u64, u64)>,
        class_cur: Option<(u64, u64, u64)>,
        cs_cur: Vec<(u64, u64)>,
        cs_classes: Vec<(u64, u64)>,
        cs_preds: Vec<u64>,
        charsets: FxHashMap<Box<[u64]>, (u64, Vec<u64>)>,
        cs_others: u64,
        cs_rest: RestTally,
        patterns: Option<crate::patterns::PatternCollector>,
    }

    impl StreamingStatsCollector {
        fn new(perm: Perm, rdf_type: Option<u64>) -> Self {
            StreamingStatsCollector {
                perm,
                rdf_type,
                prev: None,
                distinct0: 0,
                runs: matches!(perm, Perm::Pso | Perm::Pos | Perm::Gspo),
                run_count: 0,
                run_distinct1: 0,
                out: Vec::new(),
                classes: Vec::new(),
                class_cur: None,
                cs_cur: Vec::new(),
                cs_classes: Vec::new(),
                cs_preds: Vec::new(),
                charsets: FxHashMap::default(),
                cs_others: 0,
                cs_rest: Default::default(),
                patterns: None,
            }
        }

        fn charset_done(&mut self) {
            if self.cs_cur.is_empty() {
                return;
            }
            self.cs_cur.append(&mut self.cs_classes);
            self.cs_preds.clear();
            self.cs_preds.extend(self.cs_cur.iter().map(|&(p, _)| p));
            let room = self.charsets.len() < MAX_CHARSETS_SEEN;
            match self.charsets.get_mut(&self.cs_preds[..]) {
                Some((n, t)) => {
                    *n += 1;
                    for (x, &(_, c)) in t.iter_mut().zip(&self.cs_cur) {
                        *x += c;
                    }
                }
                None if room => {
                    self.charsets.insert(
                        self.cs_preds.clone().into_boxed_slice(),
                        (1, self.cs_cur.iter().map(|&(_, c)| c).collect()),
                    );
                }
                None => {
                    self.cs_others += 1;
                    let counts: Vec<u64> = self.cs_cur.iter().map(|&(_, c)| c).collect();
                    self.cs_rest.add(1, &self.cs_preds, &counts, 1);
                }
            }
            self.cs_cur.clear();
        }

        #[inline]
        fn push(&mut self, k: &Key) {
            let new0 = self.prev.is_none_or(|p| p[0] != k[0]);
            if new0 {
                if let Some(p) = self.prev
                    && self.runs
                {
                    self.out.push((p[0], self.run_count, self.run_distinct1));
                }
                self.distinct0 += 1;
                self.run_count = 0;
                self.run_distinct1 = 0;
            }
            if new0 || self.prev.is_some_and(|p| p[1] != k[1]) {
                self.run_distinct1 += 1;
            }
            self.run_count += 1;
            if self.perm == Perm::Spo {
                if let Some(p) = &mut self.patterns {
                    p.push(k);
                }
                if new0 {
                    self.charset_done();
                }
                match self.cs_cur.last_mut() {
                    Some((p, c)) if *p == k[1] => *c += 1,
                    _ => self.cs_cur.push((k[1], 1)),
                }
                if Some(k[1]) == self.rdf_type
                    && let Some(item) = class_item(k[2])
                {
                    match self.cs_classes.last_mut() {
                        Some((x, c)) if *x == item => *c += 1,
                        _ => self.cs_classes.push((item, 1)),
                    }
                }
            }
            if self.perm == Perm::Pos && Some(k[0]) == self.rdf_type {
                match &mut self.class_cur {
                    Some((c, n, last)) if *c == k[1] => {
                        if *last != k[2] {
                            *n += 1;
                            *last = k[2];
                        }
                    }
                    cur => {
                        if let Some((c, n, _)) = cur.take() {
                            self.classes.push((c, n));
                        }
                        *cur = Some((k[1], 1, k[2]));
                    }
                }
            }
            self.prev = Some(*k);
        }

        fn finish(mut self, stats: &mut Stats) -> Option<crate::patterns::PatternCollector> {
            if let Some(p) = self.prev
                && self.runs
            {
                self.out.push((p[0], self.run_count, self.run_distinct1));
            }
            if let Some((c, n, _)) = self.class_cur.take() {
                self.classes.push((c, n));
            }
            self.charset_done();
            match self.perm {
                Perm::Spo => {
                    stats.distinct_subjects = self.distinct0;
                    let mut rest = std::mem::take(&mut self.cs_rest);
                    let sets = correlations::keep_top(
                        std::mem::take(&mut self.charsets),
                        MAX_CHARSETS,
                        &mut rest,
                    );
                    stats.charsets = sets;
                    stats.charset_others = rest.n as u64;
                    debug_assert!(rest.n as u64 >= self.cs_others);
                    stats.correlations = correlations::CorrelationSlot::Present(Box::new(
                        correlations::Correlations {
                            version: correlations::VERSION,
                            subject_rest: rest.finish(),
                            ..Default::default()
                        },
                    ));
                }
                Perm::Osp => stats.distinct_objects = self.distinct0,
                Perm::Pso => {
                    stats.distinct_predicates = self.distinct0;
                    stats.predicates = self
                        .out
                        .iter()
                        .map(|&(p, count, ds)| PredicateStat {
                            p,
                            count,
                            distinct_subjects: ds,
                            distinct_objects: 0,
                        })
                        .collect();
                }
                Perm::Pos => {
                    let m: FxHashMap<u64, u64> = self.out.iter().map(|&(p, _, d)| (p, d)).collect();
                    for ps in &mut stats.predicates {
                        ps.distinct_objects = m.get(&ps.p).copied().unwrap_or(0);
                    }
                    self.classes.sort_by_key(|&(_, n)| Reverse(n));
                    stats.classes = self.classes;
                }
                Perm::Gspo => {
                    stats.graphs = self.out.iter().map(|&(g, n, _)| (g, n)).collect();
                }
                _ => {}
            }
            self.patterns.take()
        }
    }

    /// Train an FSST encoder on bounded suffix samples of the live base vocabulary and
    /// live delta keys.
    fn train_fsst_encoder(
        vocab: &Vocab,
        live_base: &[u64],
        base_vocab_len: usize,
        delta_entries: &[(Vec<u8>, u64)],
        interrupt: &InterruptFn,
    ) -> Result<fsst::Encoder> {
        let mut samples: [Vec<Vec<u8>>; 2] = [Vec::new(), Vec::new()];
        let mut sample_bytes = [0usize; 2];
        let split = (vocab.first_triple() as usize).min(base_vocab_len);
        let ranges = [(0usize, split, 0usize), (split, base_vocab_len, 1usize)];
        let mut ids = Vec::with_capacity(FSST_TRAIN_BLOCKS * FC_BLOCK);
        for (lo, hi, kind) in ranges {
            interrupt()?;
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
            let mut prev = Vec::new();
            let mut count_in_group = 0usize;
            vocab.get_sorted_checked(
                &ids,
                |_| Ok(()),
                |_, key| -> Result<()> {
                    if sample_bytes[kind] >= fsst::TRAIN_BYTES {
                        return Ok(());
                    }
                    if usize::from(!fsst::is_first_kind(key)) != kind {
                        return Ok(());
                    }
                    if count_in_group > 0 && !prev.is_empty() {
                        let shared = prev.iter().zip(key).take_while(|(a, b)| a == b).count();
                        let suffix = &key[shared..];
                        if !suffix.is_empty() {
                            sample_bytes[kind] += suffix.len();
                            samples[kind].push(suffix.to_vec());
                        }
                    }
                    prev.clear();
                    prev.extend_from_slice(key);
                    count_in_group = (count_in_group + 1) % FC_BLOCK;
                    Ok(())
                },
            )?;
        }
        // Top up from sorted live delta keys when the base sample was small.
        let mut prev_delta: [Option<&[u8]>; 2] = [None, None];
        for (i, (key, _)) in delta_entries.iter().enumerate() {
            if i.is_multiple_of(4096) {
                interrupt()?;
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
                if !suffix.is_empty() {
                    sample_bytes[kind] += suffix.len();
                    samples[kind].push(suffix.to_vec());
                }
            }
            prev_delta[kind] = Some(key.as_slice());
        }
        let s0: Vec<&[u8]> = samples[0].iter().map(Vec::as_slice).collect();
        let s1: Vec<&[u8]> = samples[1].iter().map(Vec::as_slice).collect();
        Ok(fsst::Encoder::train([&s0, &s1]))
    }

    #[allow(clippy::too_many_arguments)]
    fn stream_remap_perm(
        dir: &Path,
        tmp: &Path,
        g: &Generation,
        perm: Perm,
        del: &KeySet,
        base_remap: &RemapTable,
        delta_ins_quads: &[[u64; 4]],
        rdf_type: Option<u64>,
        bopts: &BuildOptions,
        interrupt: &InterruptFn,
    ) -> Result<PermStreamResult> {
        interrupt()?;
        let mut ins_keys: Vec<Key> = Vec::with_capacity(delta_ins_quads.len());
        if !delta_ins_quads.is_empty() {
            let order = perm.order();
            for (i, q) in delta_ins_quads.iter().enumerate() {
                if i.is_multiple_of(INTERRUPT_EVERY as usize) {
                    interrupt()?;
                }
                ins_keys.push([q[order[0]], q[order[1]], q[order[2]], q[order[3]]]);
            }
            ins_keys.sort_unstable();
            ins_keys.dedup();
            interrupt()?;
        }
        let mut w = PermWriter::create(dir, perm)?;
        let mut col = has_stats(perm).then(|| {
            let mut c = StreamingStatsCollector::new(perm, rdf_type);
            if perm == Perm::Spo && bopts.patterns {
                c.patterns = Some(crate::patterns::PatternCollector::new(
                    tmp,
                    bopts.pattern_bytes,
                ));
            }
            c
        });
        let idx = g.perm(perm);
        let mut del_iter = del.iter().peekable();
        let mut ins_i = 0usize;
        let mut prev_base: Option<Key> = None;
        let mut last_emitted: Option<Key> = None;
        let mut emitted_since_poll = 0u64;
        let mut emit =
            |k: Key, w: &mut PermWriter, col: &mut Option<StreamingStatsCollector>| -> Result<()> {
                if last_emitted == Some(k) {
                    return Ok(());
                }
                debug_assert!(
                    last_emitted.is_none_or(|l| l < k),
                    "merged keys out of order"
                );
                last_emitted = Some(k);
                if let Some(c) = col.as_mut() {
                    c.push(&k);
                }
                w.push(k)
            };
        for b in 0..idx.blocks.len() {
            if b.is_multiple_of(16) {
                interrupt()?;
            }
            let block = idx.decode_block(b)?;
            let n = block.len();
            let c0 = &block.cols[0][..n];
            let c1 = &block.cols[1][..n];
            let c2 = &block.cols[2][..n];
            let c3 = &block.cols[3][..n];
            let block_last = idx.blocks[b].last;
            let has_dels_in_block = del_iter.peek().is_some_and(|d| **d <= block_last);
            if !has_dels_in_block {
                for i in 0..n {
                    let old_k = [c0[i], c1[i], c2[i], c3[i]];
                    let Some(new_k) = base_remap.remap_base_key(old_k) else {
                        return Ok(PermStreamResult::Fallback(
                            "base permutation holds an unmapped or non-monotonic id",
                        ));
                    };
                    if prev_base.is_some_and(|p| new_k <= p) {
                        return Ok(PermStreamResult::Fallback(
                            "remapped base permutation is not strictly increasing",
                        ));
                    }
                    prev_base = Some(new_k);
                    while ins_i < ins_keys.len() && ins_keys[ins_i] < new_k {
                        emit(ins_keys[ins_i], &mut w, &mut col)?;
                        ins_i += 1;
                        emitted_since_poll += 1;
                        if emitted_since_poll.is_multiple_of(INTERRUPT_EVERY) {
                            interrupt()?;
                        }
                    }
                    if ins_i < ins_keys.len() && ins_keys[ins_i] == new_k {
                        ins_i += 1;
                    }
                    emit(new_k, &mut w, &mut col)?;
                }
            } else {
                for i in 0..n {
                    let old_k = [c0[i], c1[i], c2[i], c3[i]];
                    if let Some(d) = del_iter.peek() {
                        if **d < old_k {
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
                    let Some(new_k) = base_remap.remap_base_key(old_k) else {
                        return Ok(PermStreamResult::Fallback(
                            "base permutation holds an unmapped or non-monotonic id",
                        ));
                    };
                    if prev_base.is_some_and(|p| new_k <= p) {
                        return Ok(PermStreamResult::Fallback(
                            "remapped base permutation is not strictly increasing",
                        ));
                    }
                    prev_base = Some(new_k);
                    while ins_i < ins_keys.len() && ins_keys[ins_i] < new_k {
                        emit(ins_keys[ins_i], &mut w, &mut col)?;
                        ins_i += 1;
                        emitted_since_poll += 1;
                        if emitted_since_poll.is_multiple_of(INTERRUPT_EVERY) {
                            interrupt()?;
                        }
                    }
                    if ins_i < ins_keys.len() && ins_keys[ins_i] == new_k {
                        ins_i += 1;
                    }
                    emit(new_k, &mut w, &mut col)?;
                }
                if let Some(d) = del_iter.peek().filter(|d| ***d <= block_last) {
                    return Err(Error::Corrupt(format!(
                        "{}: deleted key {d:?} is not in block {b}",
                        perm.name()
                    )));
                }
            }
        }
        if del_iter.peek().is_some() {
            return Err(Error::Corrupt(format!(
                "{}: deleted keys past the last block",
                perm.name()
            )));
        }
        while ins_i < ins_keys.len() {
            if emitted_since_poll.is_multiple_of(INTERRUPT_EVERY) {
                interrupt()?;
            }
            emit(ins_keys[ins_i], &mut w, &mut col)?;
            ins_i += 1;
            emitted_since_poll += 1;
        }
        let rows = w.finish(dir, perm)?;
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
        interrupt: &InterruptFn,
    ) -> Result<Outcome> {
        interrupt()?;
        if snap.mask.is_some() {
            return Ok(Outcome::Fallback("snapshot carries a visibility mask"));
        }
        let g = &snap.generation;
        if g.perm(Perm::Spo).blocks.is_empty() {
            return Ok(Outcome::Fallback("base generation has no blocks to remap"));
        }
        let Ok(base_vocab_len) = usize::try_from(g.vocab.len()) else {
            return Ok(Outcome::Fallback("base vocabulary length exceeds usize"));
        };
        if g.vocab.len() > crate::id::PAYLOAD_MASK {
            return Ok(Outcome::Fallback("base vocabulary exceeds 60-bit payload"));
        }

        let mut mem_limit = (bopts.sort_mem_quads as u64).saturating_mul(32);
        if let Some(max) = store.opts.max_memory_bytes {
            mem_limit = mem_limit.min(max);
        }
        let Some(mut mem) = StreamingMemory::new(mem_limit, store.private_memory.as_ref()) else {
            return Ok(Outcome::Fallback("private memory admission refused"));
        };

        // ---- 1. Liveness scan (tombstones subtracted before translation) & tag proof ----
        let bitset_words = base_vocab_len.div_ceil(64);
        let bitset_bytes = (bitset_words as u64).saturating_mul(8);
        if !mem.try_admit(bitset_bytes) {
            return Ok(Outcome::Fallback(
                "memory budget exceeded by base vocabulary liveness bitset",
            ));
        }
        let mut live_base = vec![0u64; bitset_words];
        let mut surviving_base_quads = 0u64;
        {
            let spo = g.perm(Perm::Spo);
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
                            let payload = (raw & crate::id::PAYLOAD_MASK) as usize;
                            if payload >= base_vocab_len {
                                return Err(Error::Corrupt(format!("dangling id {:?}", Id(raw))));
                            }
                            set_bit(&mut live_base, payload);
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

        // Collect live vocab & delta ids referenced by delta inserts.
        let delta_ins_spo = &snap.delta.ins[Perm::Spo.index()];
        let delta_ins_count = delta_ins_spo.len() as u64;
        let mut live_delta_set: FxHashSet<u64> = FxHashSet::default();
        let mut delta_set_admitted = 0u64;
        for (i, k) in delta_ins_spo.iter().enumerate() {
            if i.is_multiple_of(4096) {
                interrupt()?;
            }
            for &raw in k {
                let tag_bits = raw >> crate::id::PAYLOAD_BITS;
                if tag_bits == Tag::Vocab as u64 {
                    let payload = (raw & crate::id::PAYLOAD_MASK) as usize;
                    if payload >= base_vocab_len {
                        return Err(Error::Corrupt(format!("dangling id {:?}", Id(raw))));
                    }
                    set_bit(&mut live_base, payload);
                } else if tag_bits == Tag::Delta as u64 {
                    let payload = raw & crate::id::PAYLOAD_MASK;
                    if payload >= snap.dvocab_len {
                        return Err(Error::Corrupt(format!("dangling id {:?}", Id(raw))));
                    }
                    let old_cap = live_delta_set.capacity();
                    if live_delta_set.insert(payload) {
                        let new_cap = live_delta_set.capacity();
                        if new_cap > old_cap {
                            let grow = sparkles_budget::sizes::table_bytes_for::<u64>(new_cap)
                                .saturating_sub(sparkles_budget::sizes::table_bytes_for::<u64>(
                                    old_cap,
                                )) as u64;
                            if !mem.try_admit(grow) {
                                return Ok(Outcome::Fallback(
                                    "memory budget exceeded collecting live delta terms",
                                ));
                            }
                            delta_set_admitted = delta_set_admitted.saturating_add(grow);
                        }
                    }
                } else if !is_unchanged_base_tag(tag_bits) {
                    return Ok(Outcome::Fallback(
                        "delta insert contains an unsupported tag",
                    ));
                }
            }
        }

        // Resolve live delta keys in chunks so we do not hold dvocab's read lock across
        // long stretches and can poll cancellation.
        let mut live_delta_ids: Vec<u64> = live_delta_set.into_iter().collect();
        mem.release(delta_set_admitted);
        let live_delta_count = live_delta_ids.len() as u64;
        let ids_bytes = live_delta_count.saturating_mul(8);
        if !mem.try_admit(ids_bytes) {
            return Ok(Outcome::Fallback(
                "memory budget exceeded by live delta id list",
            ));
        }
        live_delta_ids.sort_unstable();

        let entry_overhead = std::mem::size_of::<(Vec<u8>, u64)>() as u64;
        let mut delta_entries_admitted = live_delta_count.saturating_mul(entry_overhead);
        if !mem.try_admit(delta_entries_admitted) {
            return Ok(Outcome::Fallback(
                "memory budget exceeded by live delta entries",
            ));
        }
        let mut delta_entries: Vec<(Vec<u8>, u64)> = Vec::with_capacity(live_delta_ids.len());
        for chunk in live_delta_ids.chunks(DELTA_KEY_CHUNK) {
            interrupt()?;
            let mut key_bytes = 0u64;
            let mut empty_key = false;
            let resolved: Result<Vec<(Vec<u8>, u64)>> = g.dvocab.with(|d| {
                let mut out = Vec::with_capacity(chunk.len());
                for &did in chunk {
                    let key = d.get(did).ok_or_else(|| {
                        Error::Corrupt(format!("dangling id {:?}", Id::delta(did)))
                    })?;
                    if key.is_empty() {
                        empty_key = true;
                        break;
                    }
                    key_bytes = key_bytes.saturating_add(key.len() as u64);
                    out.push((key.to_vec(), did));
                }
                Ok(out)
            });
            if empty_key {
                return Ok(Outcome::Fallback("delta vocabulary contains an empty key"));
            }
            let batch = resolved?;
            if !mem.try_admit(key_bytes) {
                return Ok(Outcome::Fallback(
                    "memory budget exceeded by live delta key bytes",
                ));
            }
            delta_entries_admitted = delta_entries_admitted.saturating_add(key_bytes);
            delta_entries.extend(batch);
        }
        drop(live_delta_ids);
        mem.release(ids_bytes);
        delta_entries.sort_unstable();

        // Pre-check memory admission for remap tables and permutation delta merge buffers
        // BEFORE creating any files in `dir`.
        let live_base_count: u64 = live_base.iter().map(|w| u64::from(w.count_ones())).sum();
        let max_new_terms = live_base_count.saturating_add(live_delta_count);
        let use_u32 = max_new_terms < u64::from(DEAD_U32);
        let base_remap_bytes = (base_vocab_len as u64).saturating_mul(if use_u32 { 4 } else { 8 });
        let delta_remap_bytes = if live_delta_count == 0 {
            0
        } else {
            sparkles_budget::sizes::table_bytes_for::<(u64, u64)>(
                sparkles_budget::sizes::table_capacity(live_delta_count as usize),
            ) as u64
        };
        let delta_ins_quads_bytes = delta_ins_count.saturating_mul(32);
        let one_perm_delta_bytes = delta_ins_count.saturating_mul(32);

        if !mem.try_admit(base_remap_bytes.saturating_add(delta_remap_bytes)) {
            return Ok(Outcome::Fallback(
                "memory budget exceeded by vocabulary remap table",
            ));
        }
        let perm_phase_base = base_remap_bytes.saturating_add(delta_ins_quads_bytes);
        if delta_ins_count > 0 && perm_phase_base.saturating_add(one_perm_delta_bytes) > mem.limit {
            return Ok(Outcome::Fallback(
                "memory budget exceeded by delta insert sort buffer",
            ));
        }
        let max_threads = bopts.threads.max(1).min(Perm::ALL.len());
        let perm_concurrency = if delta_ins_count == 0 {
            max_threads
        } else {
            let avail = mem.limit.saturating_sub(perm_phase_base);
            ((avail / one_perm_delta_bytes) as usize).clamp(1, max_threads)
        };

        // ---- 2. Merge live base vocab with sorted live delta keys ----
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join("tmp");
        std::fs::create_dir_all(&tmp)?;
        let tmp_guard = TmpDirGuard(tmp.clone());

        if let Some(p) = &o.progress {
            p(&format!(
                "streaming full compaction: merging vocabulary ({surviving_base_quads} base quads, {delta_ins_count} delta inserts)"
            ));
        }
        interrupt()?;

        let codec = bopts.vocab_codec.unwrap_or_default();
        let mut vw = match codec {
            VocabCodec::Front => VocabWriter::create(dir)?,
            VocabCodec::Fsst => {
                let enc = train_fsst_encoder(
                    &g.vocab,
                    &live_base,
                    base_vocab_len,
                    &delta_entries,
                    interrupt,
                )?;
                VocabWriter::create_fsst(dir, enc)?
            }
        };

        let mut base_remap = RemapTable::new(base_vocab_len, use_u32);
        let mut delta_remap: FxHashMap<u64, u64> =
            FxHashMap::with_capacity_and_hasher(live_delta_count as usize, Default::default());
        let mut di = 0usize;
        let mut prev_key: Vec<u8> = Vec::new();
        let mut has_emitted = false;
        let mut prev_base_new_id: Option<u64> = None;

        let emit_delta = |delta_entries: &[(Vec<u8>, u64)],
                          di: &mut usize,
                          vw: &mut VocabWriter,
                          delta_remap: &mut FxHashMap<u64, u64>,
                          prev_key: &mut Vec<u8>,
                          has_emitted: &mut bool|
         -> std::result::Result<(), MergeAbort> {
            let key = &delta_entries[*di].0;
            if *has_emitted && key.as_slice() <= prev_key.as_slice() {
                return Err(MergeAbort::NonMonotonic(
                    "delta vocabulary keys are not strictly increasing",
                ));
            }
            let new_id = vw.push(key).map_err(MergeAbort::Error)?;
            if new_id > crate::id::PAYLOAD_MASK {
                return Err(MergeAbort::NonMonotonic(
                    "vocabulary exceeded 60-bit payload",
                ));
            }
            prev_key.clear();
            prev_key.extend_from_slice(key);
            *has_emitted = true;
            while *di < delta_entries.len()
                && delta_entries[*di].0.as_slice() == prev_key.as_slice()
            {
                delta_remap.insert(delta_entries[*di].1, new_id);
                *di += 1;
            }
            Ok(())
        };

        let mut id_chunk: Vec<u64> = Vec::with_capacity(VOCAB_CHUNK_IDS);
        let mut process_chunk = |chunk: &[u64]| -> Result<Option<&'static str>> {
            interrupt()?;
            match g.vocab.get_sorted_checked(
                chunk,
                |_| Ok(()),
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
                            &mut has_emitted,
                        )?;
                    }
                    if has_emitted && base_key <= prev_key.as_slice() {
                        return Err(MergeAbort::NonMonotonic(
                            "base vocabulary keys are not strictly increasing",
                        ));
                    }
                    let new_id = vw.push(base_key).map_err(MergeAbort::Error)?;
                    if new_id > crate::id::PAYLOAD_MASK {
                        return Err(MergeAbort::NonMonotonic(
                            "vocabulary exceeded 60-bit payload",
                        ));
                    }
                    if prev_base_new_id.is_some_and(|prev| new_id <= prev) {
                        return Err(MergeAbort::NonMonotonic(
                            "base vocabulary remapping is not strictly monotonic",
                        ));
                    }
                    prev_base_new_id = Some(new_id);
                    base_remap.set(old_id as usize, new_id);
                    prev_key.clear();
                    prev_key.extend_from_slice(base_key);
                    has_emitted = true;
                    while di < delta_entries.len() && delta_entries[di].0.as_slice() == base_key {
                        delta_remap.insert(delta_entries[di].1, new_id);
                        di += 1;
                    }
                    Ok(())
                },
            ) {
                Ok(()) => Ok(None),
                Err(MergeAbort::Error(e)) => Err(e),
                Err(MergeAbort::NonMonotonic(why)) => Ok(Some(why)),
            }
        };

        for (w_idx, &word) in live_base.iter().enumerate() {
            let mut w = word;
            while w != 0 {
                let bit = w.trailing_zeros() as usize;
                w &= w - 1;
                let id = w_idx * 64 + bit;
                if id < base_vocab_len {
                    id_chunk.push(id as u64);
                    if id_chunk.len() == VOCAB_CHUNK_IDS {
                        if let Some(why) = process_chunk(&id_chunk)? {
                            return Ok(Outcome::Fallback(why));
                        }
                        id_chunk.clear();
                    }
                }
            }
        }
        if !id_chunk.is_empty()
            && let Some(why) = process_chunk(&id_chunk)?
        {
            return Ok(Outcome::Fallback(why));
        }
        drop(id_chunk);

        let mut tail_steps = 0u64;
        while di < delta_entries.len() {
            if tail_steps.is_multiple_of(4096) {
                interrupt()?;
            }
            match emit_delta(
                &delta_entries,
                &mut di,
                &mut vw,
                &mut delta_remap,
                &mut prev_key,
                &mut has_emitted,
            ) {
                Ok(()) => {}
                Err(MergeAbort::Error(e)) => return Err(e),
                Err(MergeAbort::NonMonotonic(why)) => return Ok(Outcome::Fallback(why)),
            }
            tail_steps += 1;
        }
        drop(prev_key);
        drop(delta_entries);
        mem.release(delta_entries_admitted);

        if !base_remap.is_strictly_monotonic_for(&live_base, base_vocab_len) {
            return Ok(Outcome::Fallback(
                "base vocabulary remapping failed monotonicity verification",
            ));
        }
        drop(live_base);
        mem.release(bitset_bytes);

        let terms = vw.finish()?;
        interrupt()?;

        // ---- 3. Translate delta insert quads once into new ids ----
        if !mem.try_admit(delta_ins_quads_bytes) {
            return Ok(Outcome::Fallback(
                "memory budget exceeded by translated delta inserts",
            ));
        }
        let mut delta_ins_quads: Vec<[u64; 4]> = Vec::with_capacity(delta_ins_count as usize);
        for (i, k) in delta_ins_spo.iter().enumerate() {
            if i.is_multiple_of(4096) {
                interrupt()?;
            }
            let Some(s) = base_remap.remap_delta_id(&delta_remap, k[0]) else {
                return Ok(Outcome::Fallback("unmapped delta insert subject"));
            };
            let Some(p) = base_remap.remap_delta_id(&delta_remap, k[1]) else {
                return Ok(Outcome::Fallback("unmapped delta insert predicate"));
            };
            let Some(obj) = base_remap.remap_delta_id(&delta_remap, k[2]) else {
                return Ok(Outcome::Fallback("unmapped delta insert object"));
            };
            let Some(gr) = base_remap.remap_delta_id(&delta_remap, k[3]) else {
                return Ok(Outcome::Fallback("unmapped delta insert graph"));
            };
            delta_ins_quads.push([s, p, obj, gr]);
        }
        drop(delta_remap);
        mem.release(delta_remap_bytes);

        let fsst = codec == VocabCodec::Fsst;
        let new_vocab = Vocab::open_codec(dir, fsst)?;
        let rdf_type = new_vocab
            .find(&crate::id::iri_key(oxrdf::vocab::rdf::TYPE.as_str()))
            .ok()
            .map(|i| Id::vocab(i).0);
        let rdf_reifies = new_vocab
            .find(crate::reifiers::RDF_REIFIES_KEY)
            .ok()
            .map(Id::vocab);

        // ---- 4. Stream-remap and merge all 7 permutations ----
        if let Some(p) = &o.progress {
            p("streaming full compaction: remapping and merging permutations");
        }
        interrupt()?;

        let mut built: Vec<(Perm, Option<Box<StreamingStatsCollector>>, u64)> =
            Vec::with_capacity(Perm::ALL.len());
        for chunk in Perm::ALL.chunks(perm_concurrency) {
            interrupt()?;
            let chunk_bytes = (chunk.len() as u64).saturating_mul(one_perm_delta_bytes);
            if !mem.try_admit(chunk_bytes) {
                return Ok(Outcome::Fallback(
                    "memory budget exceeded during permutation merge",
                ));
            }
            let results: Vec<Result<PermStreamResult>> = chunk
                .par_iter()
                .map(|&perm| {
                    stream_remap_perm(
                        dir,
                        &tmp,
                        g,
                        perm,
                        &snap.delta.del[perm.index()],
                        &base_remap,
                        &delta_ins_quads,
                        rdf_type,
                        bopts,
                        interrupt,
                    )
                })
                .collect();
            mem.release(chunk_bytes);
            let mut fallback: Option<&'static str> = None;
            for res in results {
                match res? {
                    PermStreamResult::Done(perm, col, rows) => built.push((perm, col, rows)),
                    PermStreamResult::Fallback(why) => {
                        fallback.get_or_insert(why);
                    }
                }
            }
            if let Some(why) = fallback {
                return Ok(Outcome::Fallback(why));
            }
        }
        drop(delta_ins_quads);
        mem.release(delta_ins_quads_bytes);
        drop(base_remap);
        mem.release(base_remap_bytes);

        // ---- 5. Finalize statistics, correlations, patterns, reifiers, metadata ----
        built.sort_by_key(|(p, _, _)| p.index());
        let mut stats = Stats::default();
        let mut rows = 0u64;
        let mut patterns = None;
        for (perm, col, n) in built {
            if let Some(col) = col
                && let Some(p) = col.finish(&mut stats)
            {
                patterns = Some(p);
            }
            if perm == Perm::Spo {
                rows = n;
            } else if n != rows {
                return Err(Error::Corrupt(format!(
                    "permutation {} has {n} rows, spo {rows}",
                    perm.name()
                )));
            }
        }
        stats.quads = rows;
        stats.predicates.sort_by_key(|p| p.p);

        if let Some(c) = stats.correlations.get_mut() {
            interrupt()?;
            if let Some(p) = &o.progress {
                p("streaming full compaction: counting node sets");
            }
            let (sets, rest) = correlations::node_sets_seen(
                dir,
                rdf_type,
                bopts.threads,
                bopts.node_sets_seen,
                &|| interrupt(),
            )?;
            c.node_sets = sets;
            c.node_rest = rest;
        }

        let patterns = match patterns {
            Some(p) => {
                interrupt()?;
                if let Some(pr) = &o.progress {
                    pr("streaming full compaction: writing predicate patterns");
                }
                p.finish(dir)?
            }
            None => crate::patterns::PatternInfo::skipped(crate::patterns::DISABLED_FOR_BUILD),
        };

        let reifiers = if rdf_reifies.is_some() {
            interrupt()?;
            if let Some(pr) = &o.progress {
                pr("streaming full compaction: writing reifier index");
            }
            let pos = crate::index::PermIndex::open(dir, Perm::Pos)?;
            crate::reifiers::build(dir, &new_vocab, &pos, rdf_reifies, &|| interrupt())?
        } else {
            crate::reifiers::ReifierInfo::empty()
        };
        drop(new_vocab);

        let features: Vec<String> = match codec {
            VocabCodec::Front => Vec::new(),
            VocabCodec::Fsst => vec![FEATURE_FSST_VOCAB.into()],
        };
        let meta = IndexMeta {
            format_version: FORMAT_VERSION,
            features,
            quads: rows,
            terms,
            next_bnode: next_bnode.max(g.meta.next_bnode),
            prefixes: store.prefixes(),
            created: now_rfc3339(),
            patterns: Some(patterns),
            reifiers: Some(reifiers),
        };
        write_synced(
            &dir.join("stats.json"),
            &serde_json::to_vec(&stats).unwrap(),
        )?;
        write_synced(
            &dir.join("meta.json"),
            &serde_json::to_vec_pretty(&meta).unwrap(),
        )?;
        drop(tmp_guard);
        sync_dir(dir)?;
        interrupt()?;
        Ok(Outcome::Built(meta))
    }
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
            assert!(remap.is_strictly_monotonic_for(&live_bits, 8));

            // Surviving base ids stay strictly ordered across tags and remapped vocab ids.
            let sample = [
                Id::DEFAULT_GRAPH.0,
                Id::from_bool(false).0,
                Id::from_bool(true).0,
                Id::from_i64(0).unwrap().0,
                Id::from_i64(42).unwrap().0,
                Id::bnode(7).0,
                Id::vocab(0).0,
                Id::vocab(2).0,
                Id::vocab(4).0,
                Id::vocab(5).0,
                Id::vocab(7).0,
                Id::new(Tag::Decimal, 1).0,
                Id::new(Tag::DateTime, 2).0,
                Id::new(Tag::Date, 3).0,
            ];
            let remapped: Vec<u64> = sample
                .iter()
                .map(|&raw| remap.remap_base_id(raw).expect("valid surviving base id"))
                .collect();
            for pair in remapped.windows(2) {
                assert!(pair[0] < pair[1], "order broke: {} >= {}", pair[0], pair[1]);
            }

            // Dead vocab id, Delta, Local, Undef, and unknown tags are rejected.
            assert_eq!(remap.remap_base_id(Id::vocab(1).0), None);
            assert_eq!(remap.remap_base_id(Id::delta(0).0), None);
            assert_eq!(remap.remap_base_id(Id::local(0).0), None);
            assert_eq!(remap.remap_base_id(Id::UNDEF.0), None);
            assert_eq!(remap.remap_base_id(0xFu64 << crate::id::PAYLOAD_BITS), None);

            // Equal target id breaks strict monotonicity.
            let mut equal = streaming_full::RemapTable::new(8, use_u32);
            equal.set(0, 1);
            equal.set(2, 4);
            equal.set(4, 4);
            equal.set(5, 9);
            equal.set(7, 12);
            assert!(!equal.is_strictly_monotonic_for(&live_bits, 8));

            // Reversed target id breaks strict monotonicity.
            let mut reversed = streaming_full::RemapTable::new(8, use_u32);
            reversed.set(0, 1);
            reversed.set(2, 6);
            reversed.set(4, 5);
            reversed.set(5, 9);
            reversed.set(7, 12);
            assert!(!reversed.is_strictly_monotonic_for(&live_bits, 8));

            // Missing live mapping fails verification.
            let mut missing = streaming_full::RemapTable::new(8, use_u32);
            missing.set(0, 1);
            missing.set(2, 4);
            missing.set(5, 9);
            missing.set(7, 12);
            assert!(!missing.is_strictly_monotonic_for(&live_bits, 8));
        }

        // Payload exceeding 60 bits fails verification.
        let mut overflow = streaming_full::RemapTable::new(2, false);
        overflow.set(0, crate::id::PAYLOAD_MASK + 1);
        assert!(!overflow.is_strictly_monotonic_for(&[1u64], 2));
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
    }

    #[test]
    fn streaming_full_falls_back_cleanly_on_tight_memory_budget() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let opts = StoreOptions {
            bulk_threshold: 0,
            build: crate::builder::BuildOptions {
                sort_mem_quads: 1, // 32 bytes -> forces streaming memory admission fallback
                ..Default::default()
            },
            ..Default::default()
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
        assert_eq!(report.mode, "full");
        assert_eq!(report.quads, 50);
        assert!(
            !msgs
                .lock()
                .iter()
                .any(|m| m.starts_with("streaming full compaction:")),
            "tight sort_mem_quads should fall back to reference builder, saw {:?}",
            *msgs.lock()
        );
        let check = crate::check::check(&root, &Default::default()).unwrap();
        assert_eq!(
            check.status,
            crate::check::Status::Ok,
            "{}",
            check.to_text()
        );
    }
}
