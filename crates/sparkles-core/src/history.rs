//! Point-in-time reads and named snapshots.
//!
//! A past commit is readable while some *retained* generation covers it: the current
//! one, or an older `gen-NNNN` kept because a named snapshot (a pin) or the retention
//! window needs it. Its state is that generation's base index plus its write-ahead log
//! replayed through the commit. Nothing is added to the write path: history is the
//! durable state a store already has, kept a little longer.
//!
//! `<root>/history.json` holds the pins (by commit, never by generation) and the
//! retention window. Garbage collection renames an unneeded generation to
//! `gen-NNNN.deleting` before removing it, so an interrupted collection is finished at
//! the next open, and a directory it cannot attribute to this dataset is left alone.

use crate::commit::{self, CommitInfo};
use crate::error::{Error, Result};
use crate::store::{Generation, Snapshot};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) mod capture;
mod configuration;
pub mod replay;
pub(crate) use configuration::{
    BranchConfigurationOrigin, ConfigurationSelector, PinnedConfiguration,
};
pub use configuration::{ConfigurationBinding, ConfigurationIdentity};
pub use replay::{
    GapKind, IdempotentOutcome, MAX_FENCE_LABEL_BYTES, MAX_REPLAY_FENCES, MAX_REPLAY_TOKEN_BYTES,
    PositionEpoch, REPLAY_CURSOR_FORMAT, REPLAY_TOKEN_PREFIX, ReplayCursor, ReplayDomain,
    ReplayFenceSummary, ReplayGap, ReplayPolicy, ReplayRefusal, ReplaySource, ReplayToken,
    ResumeConflict, ResumeDecision, RetainedPosition, RetainedWindow, classify_resume,
    valid_fence_label,
};

/// Which state of a dataset to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum At {
    Head,
    Commit(u64),
    /// the last commit at or before this instant (milliseconds since the epoch)
    Time(i64),
    Snapshot(String),
}

impl std::str::FromStr for At {
    type Err = Error;

    /// `head`, `42`, `commit:42`, `time:<RFC 3339>` or `snapshot:<name>`.
    fn from_str(s: &str) -> Result<At> {
        let bad = || {
            Error::invalid(format!(
                "invalid at '{s}': expected head, N, commit:N, time:<RFC 3339> or snapshot:<name>"
            ))
        };
        let seq = |n: &str| {
            (!n.is_empty() && n.len() <= 20 && n.bytes().all(|b| b.is_ascii_digit()))
                .then(|| n.parse::<u64>().ok())
                .flatten()
                .ok_or_else(bad)
        };
        if s == "head" {
            Ok(At::Head)
        } else if let Some(n) = s.strip_prefix("commit:") {
            Ok(At::Commit(seq(n)?))
        } else if let Some(t) = s.strip_prefix("time:") {
            commit::parse_rfc3339_offset(t)
                .map(At::Time)
                .ok_or_else(bad)
        } else if let Some(n) = s.strip_prefix("snapshot:") {
            valid_name(n)
                .then(|| At::Snapshot(n.to_string()))
                .ok_or_else(bad)
        } else {
            Ok(At::Commit(seq(s)?))
        }
    }
}

impl std::fmt::Display for At {
    /// The canonical form: `head`, `commit:N`, `time:<RFC 3339 ms Z>`, `snapshot:NAME`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            At::Head => write!(f, "head"),
            At::Commit(n) => write!(f, "commit:{n}"),
            At::Time(ms) => write!(f, "time:{}", commit::rfc3339_ms(*ms)),
            At::Snapshot(n) => write!(f, "snapshot:{n}"),
        }
    }
}

/// A snapshot name: `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`.
pub fn valid_name(n: &str) -> bool {
    let b = n.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// A selector resolved against the commit catalog.
#[derive(Clone, Debug)]
pub struct Resolved {
    pub at: At,
    pub commit: CommitInfo,
    pub head: u64,
    /// not the live state
    pub historical: bool,
}

/// A named snapshot.
#[derive(Clone, Debug)]
pub struct NamedSnapshot {
    pub name: String,
    /// the pinned commit (metadata `None` if the catalog no longer has it)
    pub seq: u64,
    pub commit: Option<CommitInfo>,
    pub created_ms: i64,
    pub note: Option<String>,
    /// when the pin lapses (milliseconds since the epoch)
    pub expires_ms: Option<i64>,
    /// the generation that would serve it now
    pub generation: Option<String>,
    /// false only after external damage (its generation is gone)
    pub reconstructable: bool,
    /// kept materialized (see [`SnapshotOptions::warm`])
    pub warm: bool,
    /// Disk space held by this snapshot's full-text index, when requested.
    pub text_bytes: u64,
}

/// Options of a named snapshot ([`Store::create_snapshot_opts`](crate::store::Store::create_snapshot_opts)).
#[derive(Clone, Debug, Default)]
pub struct SnapshotOptions {
    pub note: Option<String>,
    /// when the pin lapses (milliseconds since the epoch)
    pub expires_ms: Option<i64>,
    /// Keep the pinned state materialized: it is built when the pin is made and by the
    /// history upkeep (after a restart, say), and the history cache evicts it only when
    /// warm states alone pass its budget. An in-memory dataset keeps every pinned state
    /// in memory anyway.
    pub warm: bool,
}

/// The retention window: the states that were the head within the last `keep_commits`
/// commits or `keep_age_ms` milliseconds stay readable. `max_bytes` caps the disk the
/// generations kept only by the window may use: the oldest go first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Retention {
    pub keep_commits: Option<u64>,
    pub keep_age_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

impl Retention {
    /// Whether the window keeps anything.
    pub fn is_on(&self) -> bool {
        self.keep_commits.is_some_and(|n| n > 0) || self.keep_age_ms.is_some()
    }
}

/// How long the commit catalog keeps the metadata of commits whose state can no longer
/// be read: the last `keep_commits` commits, and the commits made in the last
/// `keep_age_ms` milliseconds. Records older than both the readable history and the
/// horizon are pruned. With neither set, nothing is pruned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogHorizon {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_commits: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_age_ms: Option<u64>,
}

impl CatalogHorizon {
    /// Whether the catalog is pruned at all.
    pub fn is_on(&self) -> bool {
        self.keep_commits.is_some() || self.keep_age_ms.is_some()
    }

    fn is_off(&self) -> bool {
        !self.is_on()
    }

    /// The oldest commit the horizon keeps (`head` is the newest commit, and
    /// `made_since(ms)` the first commit made at or after `ms`). A commit is kept if
    /// either limit keeps it; `None` when the horizon is off.
    pub fn cutoff(
        &self,
        head: u64,
        now_ms: i64,
        made_since: &dyn Fn(i64) -> Option<u64>,
    ) -> Option<u64> {
        let by_count = self
            .keep_commits
            .map(|n| head.saturating_sub(n.saturating_sub(1)));
        let by_age = self.keep_age_ms.map(|age| {
            made_since(now_ms.saturating_sub(age.min(i64::MAX as u64) as i64)).unwrap_or(head)
        });
        match (by_count, by_age) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

/// A scheduled pin: every `every_ms`, the head is pinned as `<prefix><UTC time>`
/// (unless the newest such pin already holds it), and only the newest `keep_last` pins
/// of the prefix are kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    pub prefix: String,
    pub every_ms: u64,
    pub keep_last: u32,
}

impl Schedule {
    /// Check a schedule: a prefix that starts a valid snapshot name (at most 40 bytes),
    /// an interval of at least a minute, and at least one pin to keep.
    pub fn validate(&self) -> Result<()> {
        let p = &self.prefix;
        if p.len() > 40 || !valid_name(&format!("{p}0")) {
            return Err(Error::invalid(format!(
                "invalid schedule prefix {p:?}: letters, digits, '.', '_' and '-', at most 40, starting with a letter or digit"
            )));
        }
        if self.every_ms < 60_000 {
            return Err(Error::invalid(
                "a schedule's interval is at least 60 seconds",
            ));
        }
        if self.keep_last == 0 {
            return Err(Error::invalid("a schedule keeps at least one snapshot"));
        }
        Ok(())
    }

    /// The name of the pin made at `ms`: the prefix and a compact UTC time.
    pub fn name_at(&self, ms: i64) -> String {
        let t: String = commit::rfc3339_ms(ms)
            .chars()
            .filter(|c| c.is_ascii_digit() || *c == 'T')
            .take(15)
            .collect();
        format!("{}{t}Z", self.prefix)
    }
}

/// What a history tick did ([`Store::history_tick`](crate::store::Store::history_tick)).
#[derive(Clone, Debug, Default)]
pub struct TickReport {
    pub created: Vec<String>,
    pub expired: Vec<String>,
    pub rotated: Vec<String>,
    /// warm pins materialized
    pub warmed: usize,
    /// commit records pruned from the catalog
    pub pruned: u64,
}

/// Why a generation is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hold {
    Head,
    Snapshot(String),
    Retention,
    /// a backup reading the generation (a lease, by backup name)
    Lease(String),
    /// a clone copying the generation's files (a lease, by the clone's name)
    Clone(String),
    /// a branch whose linked generation reads the generation's files (by branch name)
    Branch(String),
    /// a branch's starting commit, kept readable for merges (by branch name)
    BranchBase(String),
    /// durable source holds on its commits (see [`crate::holds`]), or every past state
    /// while the holds cannot be read
    Source,
    /// active replay retention fence pinning commits for history, CDC/outbox or replication
    Replay(String),
    /// active read-replica hold keeping commits after the follower's applied head (F10 §2.3.3)
    Replica(String),
    /// active replication capture lease pinning a generation during download (F10 §2.3.2)
    Capture(String),
}

impl std::fmt::Display for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Hold::Head => write!(f, "head"),
            Hold::Snapshot(n) => write!(f, "snapshot:{n}"),
            Hold::Retention => write!(f, "retention"),
            Hold::Lease(n) => write!(f, "backup:{n}"),
            Hold::Clone(n) => write!(f, "clone:{n}"),
            Hold::Branch(n) => write!(f, "branch:{n}"),
            Hold::BranchBase(n) => write!(f, "branch-base:{n}"),
            Hold::Source => write!(f, "source-holds"),
            Hold::Replay(n) => write!(f, "replay:{n}"),
            Hold::Replica(n) => write!(f, "replica:{n}"),
            Hold::Capture(n) => write!(f, "capture:{n}"),
        }
    }
}

/// Active read-replica hold published lock-free to [`HistoryState`] (spec F10 §2.3.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReplicaHold {
    pub name: String,
    pub applied: u64,
    pub expires_ms: i64,
}

#[derive(Clone, Debug)]
pub struct HistoryGeneration {
    pub name: String,
    pub base_seq: u64,
    pub end_seq: u64,
    pub bytes: u64,
    pub current: bool,
    pub held_by: Vec<Hold>,
}

#[derive(Clone, Debug)]
pub struct HistoryStatus {
    pub head: u64,
    /// ascending, disjoint, inclusive
    pub reconstructable: Vec<(u64, u64)>,
    pub generations: Vec<HistoryGeneration>,
    /// bytes of retained non-current generations
    pub bytes: u64,
    pub retention: Retention,
    pub snapshots: usize,
    /// how long the commit catalog keeps metadata
    pub catalog: CatalogHorizon,
    /// the oldest commit whose metadata the catalog keeps
    pub first_commit: u64,
    pub cache_entries: usize,
    pub cache_bytes: u64,
    pub hits: u64,
    pub misses: u64,
    pub materializations: u64,
    /// time spent materializing past states
    pub materialize_seconds: f64,
}

impl HistoryStatus {
    pub fn oldest_reconstructable(&self) -> Option<u64> {
        self.reconstructable.first().map(|r| r.0)
    }
}

/// The detail of a `410 history-gone`.
#[derive(Clone, Debug)]
pub struct HistoryGone {
    pub message: String,
    /// The selected commit when its identity can still be resolved.
    pub seq: Option<u64>,
    /// The original selector when retained metadata cannot resolve its commit.
    pub at: Option<At>,
    pub head: u64,
    pub snapshot: Option<String>,
    pub reconstructable: Vec<(u64, u64)>,
    pub metadata: Option<CommitInfo>,
}

impl std::fmt::Display for HistoryGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Options of a past-state read.
#[derive(Clone, Default)]
pub struct HistoryOptions {
    pub cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub deadline: Option<std::time::Instant>,
}

// A prepared scan must poll the complete same-root control view, including
// composed query cancellation, inside decoders and their lock waits. Ordinary
// historical readers keep the existing HistoryOptions behavior unchanged.
pub(crate) trait ReadControl {
    fn check_read(&self) -> Result<()>;
    fn no_wait(&self) -> bool {
        false
    }
    /// A leader dropping a reconstruction cannot fail a second time.
    /// Allow an interruptible reader to defer contended flight cleanup.
    fn no_wait_on_settle(&self) -> bool {
        self.no_wait()
    }
    /// A freshness proof needs current retained evidence even for a reused
    /// state. Its replay cannot depend on transactions after the selector.
    fn require_retained_prefix(&self) -> bool {
        false
    }
    /// Whether a commit that no retained generation holds may be reconstructed from the
    /// change log. A reader that proves or compares retained states leaves it off.
    fn reconstructs_from_log(&self) -> bool {
        false
    }
    /// Optional external memory admission hook for callers whose memory budget is
    /// enforced outside [`ReadLimit::memory`] (such as [`Store::changed_ids_metered`]).
    /// `bytes` is the total live bytes required under this `ReadLimit` tree.
    fn admit_read_bytes(&self, _bytes: u64) -> Result<()> {
        Ok(())
    }
    /// Optional release hook paired with [`Self::admit_read_bytes`] to lower live
    /// externally admitted bytes when temporary buffers are freed or dropped.
    fn sync_read_bytes(&self, _bytes: u64) {}
    /// Transfer `bytes` currently accounted under a live temporary `Preparation`
    /// into this control's parent `ReadLimit` charge (`new_total`), without
    /// double-admitting or briefly releasing external credit.
    fn adopt_temporary_bytes(&self, new_total: u64, _bytes: u64) -> Result<()> {
        self.admit_read_bytes(new_total)
    }
    /// A synchronous temporary preparation with this read's complete controls
    /// and its own allowance, for a cold check that needs a Preparation.
    fn temporary(&self, memory_bytes: u64) -> Result<crate::access::Preparation>;
}

impl ReadControl for HistoryOptions {
    fn check_read(&self) -> Result<()> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(Error::Cancelled);
        }
        if self
            .deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    fn reconstructs_from_log(&self) -> bool {
        true
    }

    fn temporary(&self, memory_bytes: u64) -> Result<crate::access::Preparation> {
        crate::access::Preparation::new(
            crate::task::Control {
                cancel: self
                    .cancel
                    .clone()
                    .map(crate::task::Cancel::from_flag)
                    .unwrap_or_default(),
                deadline: self.deadline,
                ..Default::default()
            },
            memory_bytes,
        )
    }
}

impl ReadControl for crate::access::Preparation {
    fn check_read(&self) -> Result<()> {
        self.check()
    }

    fn temporary(&self, memory_bytes: u64) -> Result<crate::access::Preparation> {
        self.temporary_with_controls(memory_bytes)
    }

    fn no_wait(&self) -> bool {
        self.refuses_wait()
    }
}

/// The controls of `inner`, with its choice of reconstructing expired commits from the
/// change log replaced by `from_log`.
pub(crate) struct LogStates<'a> {
    pub(crate) inner: &'a dyn ReadControl,
    pub(crate) from_log: bool,
}

impl ReadControl for LogStates<'_> {
    fn check_read(&self) -> Result<()> {
        self.inner.check_read()
    }

    fn no_wait(&self) -> bool {
        self.inner.no_wait()
    }

    fn no_wait_on_settle(&self) -> bool {
        self.inner.no_wait_on_settle()
    }

    fn require_retained_prefix(&self) -> bool {
        self.inner.require_retained_prefix()
    }

    fn reconstructs_from_log(&self) -> bool {
        self.from_log
    }

    fn admit_read_bytes(&self, bytes: u64) -> Result<()> {
        self.inner.admit_read_bytes(bytes)
    }

    fn sync_read_bytes(&self, bytes: u64) {
        self.inner.sync_read_bytes(bytes);
    }

    fn adopt_temporary_bytes(&self, new_total: u64, bytes: u64) -> Result<()> {
        self.inner.adopt_temporary_bytes(new_total, bytes)
    }

    fn temporary(&self, memory_bytes: u64) -> Result<crate::access::Preparation> {
        self.inner.temporary(memory_bytes)
    }
}

/// Fixed selector/result/error metadata, including bounded snapshot names.
pub(crate) const READ_METADATA_BYTES: u64 = 1024;

/// The value of a reader that cannot fail without an accounting control.
#[inline]
pub(crate) fn uncontrolled<T>(value: Result<T>) -> T {
    match value {
        Ok(value) => value,
        Err(_) => unreachable!("a reader without an accounting control does not fail"),
    }
}

/// `ranges` sorted, with the ranges that overlap or touch merged, as ascending disjoint
/// ranges. Under an accounting control the merge builds and sorts the ranges in one
/// vector, checks the control before each growth and at each step of an in-place heap
/// sort, and refuses an allocation the system refuses, since an error's metadata is
/// preparation too. Without one it checks nothing and cannot fail.
pub(crate) fn merge_ranges<C: crate::budgeted::Control>(
    ranges: impl Iterator<Item = (u64, u64)>,
    limit: &C,
) -> Result<Vec<(u64, u64)>> {
    let check = |held: usize| -> Result<()> {
        if C::ACCOUNTS {
            limit.check((held as u64).saturating_mul(16).saturating_add(1024))
        } else {
            Ok(())
        }
    };
    let mut result: Vec<(u64, u64)> = Vec::new();
    for range in ranges {
        if C::ACCOUNTS {
            check(result.capacity())?;
            if result.len() == result.capacity() {
                let next = result.capacity().saturating_mul(2).max(1);
                check(result.capacity().saturating_add(next))?;
                result
                    .try_reserve_exact(next - result.len())
                    .map_err(|_| limit.refused())?;
            }
        }
        result.push(range);
    }
    let sift = |values: &mut [(u64, u64)], mut root: usize, end: usize| -> Result<()> {
        loop {
            check(values.len())?;
            let left = root.saturating_mul(2).saturating_add(1);
            if left >= end {
                return Ok(());
            }
            let child = if left + 1 < end && values[left] < values[left + 1] {
                left + 1
            } else {
                left
            };
            if values[root] >= values[child] {
                return Ok(());
            }
            values.swap(root, child);
            root = child;
        }
    };
    let len = result.len();
    for root in (0..len / 2).rev() {
        sift(&mut result, root, len)?;
    }
    for end in (1..len).rev() {
        result.swap(0, end);
        sift(&mut result, 0, end)?;
    }
    let mut kept = 0;
    for index in 0..len {
        check(result.capacity())?;
        let (begin, end) = result[index];
        if kept > 0 && begin <= result[kept - 1].1.saturating_add(1) {
            result[kept - 1].1 = result[kept - 1].1.max(end);
        } else {
            result[kept] = (begin, end);
            kept += 1;
        }
    }
    result.truncate(kept);
    Ok(result)
}

/// One read's preparation limit. This does not resize the shared history cache.
#[derive(Clone, Copy)]
pub(crate) struct ReadLimit<'a> {
    pub(crate) options: &'a dyn ReadControl,
    pub(crate) memory: Option<u64>,
    pub(crate) held: u64,
}

impl ReadLimit<'_> {
    pub(crate) fn check(&self, bytes: u64) -> Result<()> {
        self.options.check_read()?;
        let total = bytes.saturating_add(self.held);
        if let Some(limit) = self.memory
            && total > limit
        {
            return Err(Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Memory,
                limit,
                // Physical/control cardinalities are not part of this error API.
                requested: limit.saturating_add(1),
            }));
        }
        self.options.admit_read_bytes(total)
    }

    pub(crate) fn remaining(&self) -> u64 {
        self.memory.unwrap_or(u64::MAX).saturating_sub(self.held)
    }

    pub(crate) fn holding(self, bytes: u64) -> Result<Self> {
        self.check(bytes)?;
        Ok(Self {
            held: self.held.saturating_add(bytes),
            ..self
        })
    }

    pub(crate) fn read_lock<'m, T>(
        &self,
        lock: &'m parking_lot::RwLock<T>,
    ) -> Result<parking_lot::RwLockReadGuard<'m, T>> {
        if self.options.no_wait() {
            self.check(0)?;
            let held = lock.try_read().ok_or_else(|| {
                Error::invalid("controlled view preparation would wait (no_wait)")
            })?;
            self.check(0)?;
            return Ok(held);
        }
        crate::task::read_lock(lock, || self.check(0))
    }

    pub(crate) fn lock<'m, T>(
        &self,
        mutex: &'m parking_lot::Mutex<T>,
    ) -> Result<parking_lot::MutexGuard<'m, T>> {
        loop {
            self.check(0)?;
            if self.options.no_wait() {
                let held = mutex.try_lock().ok_or_else(|| {
                    Error::invalid("controlled view preparation would wait (no_wait)")
                })?;
                self.check(0)?;
                return Ok(held);
            }
            if let Some(guard) = mutex.try_lock_for(std::time::Duration::from_millis(10)) {
                self.check(0)?;
                return Ok(guard);
            }
        }
    }
}

// -------------------------------------------------------------- history.json ------

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryFile {
    format: u32,
    dataset_id: uuid::Uuid,
    #[serde(default)]
    retention: Retention,
    #[serde(default)]
    snapshots: Vec<PinFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    schedules: Vec<Schedule>,
    #[serde(default, skip_serializing_if = "CatalogHorizon::is_off")]
    catalog: CatalogHorizon,
}

#[derive(Serialize, Deserialize)]
struct PinFile {
    name: String,
    seq: u64,
    created: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    warm: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    configuration: Option<PinnedConfiguration>,
    #[serde(default, rename = "textIndex", skip_serializing_if = "Option::is_none")]
    text_index: Option<uuid::Uuid>,
}

#[derive(Clone, Debug)]
pub(crate) struct Pin {
    pub seq: u64,
    pub created_ms: i64,
    pub note: Option<String>,
    pub expires_ms: Option<i64>,
    /// kept materialized in the history cache
    pub warm: bool,
    pub configuration: Option<PinnedConfiguration>,
    pub text_index: Option<uuid::Uuid>,
    /// Derived index bytes, observed from its independently versioned directory.
    pub text_bytes: u64,
}

/// What `history.json` holds.
#[derive(Default)]
pub(crate) struct HistoryConfig {
    pub pins: BTreeMap<String, Pin>,
    pub retention: Retention,
    pub schedules: Vec<Schedule>,
    pub catalog: CatalogHorizon,
}

fn read_bytes(root: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(root.join("history.json")) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Pins, retention, schedules and the catalog horizon from `history.json` (none if the
/// file is missing), checked against the selected store's actual identity.
pub(crate) fn read_file(root: &Path, dataset_id: uuid::Uuid) -> Result<HistoryConfig> {
    let Some(bytes) = read_bytes(root)? else {
        return Ok(HistoryConfig::default());
    };
    decode_file_with(&bytes, dataset_id, &mut crate::budgeted::Unlimited)
}

/// Read `history.json` under `budget` without opening the store.
pub(crate) fn read_file_controlled(
    root: &Path,
    dataset_id: uuid::Uuid,
    budget: &mut crate::store::cold::ColdBudget<'_>,
) -> Result<HistoryConfig> {
    let bytes = match budget.read_file(&root.join("history.json")) {
        Ok(b) => b,
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(HistoryConfig::default());
        }
        Err(e) => return Err(e),
    };
    decode_file_with(&bytes, dataset_id, budget)
}

/// Validate current history metadata without startup writers or recovery cleanup.
/// A legacy directory without history needs no recorded identity. A present
/// identity-bearing history requires its own dataset.json, never a fabricated ID.
pub(crate) fn preflight_file(root: &Path) -> Result<()> {
    let Some(bytes) = read_bytes(root)? else {
        return Ok(());
    };
    let v: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| Error::Corrupt(format!("history.json: {e}")))?;
    crate::formats::check_settings("history.json", &v)?;
    let f: HistoryFile =
        serde_json::from_value(v).map_err(|e| Error::Corrupt(format!("history.json: {e}")))?;
    let dataset_id = commit::read_dataset_file(root)?.ok_or_else(|| {
        Error::Corrupt("history.json requires its recorded dataset.json identity".into())
    })?;
    checked_document(&f, &bytes, dataset_id, &crate::budgeted::Unlimited)
}

// The capture reader uses the same legacy semantics and format2 validation as
// ordinary open. Its caller retains a real Preparation loan across all decoded
// containers; no decoded metadata escapes that loan.
fn decode_file_with<C: crate::budgeted::BudgetControl>(
    bytes: &[u8],
    dataset_id: uuid::Uuid,
    control: &mut C,
) -> Result<HistoryConfig> {
    let raw: crate::store::cold::Loaded<serde_json::Value> = control.json(bytes, "history.json")?;
    crate::formats::check_settings("history.json", &raw.value)?;
    let f: HistoryFile = control.value(raw.value, "history.json")?;
    checked_file(f, bytes, dataset_id, control)
}

fn checked_document<C: crate::budgeted::Control>(
    f: &HistoryFile,
    bytes: &[u8],
    dataset_id: uuid::Uuid,
    control: &C,
) -> Result<()> {
    control.check(0)?;
    if f.format == 1 && f.snapshots.iter().any(|pin| pin.configuration.is_some()) {
        return Err(Error::Corrupt(
            "legacy history cannot certify a configuration binding".into(),
        ));
    }
    if f.format < 3 && f.snapshots.iter().any(|pin| pin.text_index.is_some()) {
        return Err(Error::Corrupt(
            "older history format contains a text index reference".into(),
        ));
    }
    let has_bindings = f.format == 2 || f.snapshots.iter().any(|pin| pin.configuration.is_some());
    if f.format >= 2 {
        if (has_bindings && bytes.len() > super::store::managed_history::MAX_BYTES)
            || serde_json::to_vec_pretty(f)
                .map_err(|_| Error::Corrupt("history metadata does not encode".into()))?
                != bytes
        {
            return Err(Error::Corrupt(
                "invalid canonical history configuration bindings".into(),
            ));
        }
        let mut names = std::collections::BTreeSet::new();
        let mut text_indexes = std::collections::BTreeSet::new();
        for pin in &f.snapshots {
            control.check(0)?;
            if let Some(configuration) = &pin.configuration {
                let family = configuration
                    .binding
                    .configuration()
                    .map_or(dataset_id, |identity| identity.dataset_id());
                configuration.validate(family)?;
            } else if has_bindings {
                return Err(Error::Corrupt(
                    "named snapshot configuration binding is missing".into(),
                ));
            }
            if pin
                .text_index
                .is_some_and(|id| id.is_nil() || !text_indexes.insert(id))
                || !valid_name(&pin.name)
                || !names.insert(pin.name.as_str())
                || pin.note.as_ref().is_some_and(|note| note.len() > 1024)
                || pin.created.len() > 64
                || pin.expires.as_ref().is_some_and(|date| date.len() > 64)
                || commit::parse_rfc3339_ms(&pin.created).is_none()
                || pin
                    .expires
                    .as_ref()
                    .is_some_and(|date| commit::parse_rfc3339_ms(date).is_none())
            {
                return Err(Error::Corrupt("invalid named snapshot metadata".into()));
            }
        }
    }
    if f.dataset_id != dataset_id {
        return Err(Error::Corrupt(format!(
            "history.json belongs to dataset {}, not {dataset_id}",
            f.dataset_id
        )));
    }
    control.check(0)
}

fn checked_file<C: crate::budgeted::Control>(
    f: HistoryFile,
    bytes: &[u8],
    dataset_id: uuid::Uuid,
    control: &C,
) -> Result<HistoryConfig> {
    checked_document(&f, bytes, dataset_id, control)?;
    let mut pins = BTreeMap::new();
    for p in f.snapshots {
        control.check(0)?;
        let created_ms = commit::parse_rfc3339_ms(&p.created).unwrap_or(0);
        pins.insert(
            p.name,
            Pin {
                seq: p.seq,
                created_ms,
                note: p.note,
                expires_ms: p.expires.as_deref().and_then(commit::parse_rfc3339_ms),
                warm: p.warm,
                configuration: p.configuration,
                text_index: p.text_index,
                text_bytes: 0,
            },
        );
    }
    control.check(0)?;
    Ok(HistoryConfig {
        pins,
        retention: f.retention,
        schedules: f.schedules,
        catalog: f.catalog,
    })
}

/// Write `history.json` durably (before anything relies on it).
pub(crate) fn write_file(
    root: &Path,
    dataset_id: uuid::Uuid,
    pins: &BTreeMap<String, Pin>,
    retention: Retention,
    schedules: &[Schedule],
    catalog: CatalogHorizon,
) -> Result<()> {
    let has_bindings = pins.values().any(|pin| pin.configuration.is_some());
    let format = if pins.values().any(|pin| pin.text_index.is_some()) {
        3
    } else if has_bindings {
        2
    } else {
        1
    };
    let f = HistoryFile {
        format,
        dataset_id,
        retention,
        snapshots: pins
            .iter()
            .map(|(name, p)| PinFile {
                name: name.clone(),
                seq: p.seq,
                created: commit::rfc3339_ms(p.created_ms),
                note: p.note.clone(),
                expires: p.expires_ms.map(commit::rfc3339_ms),
                warm: p.warm,
                configuration: if has_bindings {
                    Some(
                        p.configuration
                            .clone()
                            .unwrap_or_else(PinnedConfiguration::legacy),
                    )
                } else {
                    None
                },
                text_index: p.text_index,
            })
            .collect(),
        schedules: schedules.to_vec(),
        catalog,
    };
    let bytes = serde_json::to_vec_pretty(&f).expect("history serializes");
    if format >= 2
        && ((has_bindings && bytes.len() > super::store::managed_history::MAX_BYTES)
            || pins.values().any(|pin| {
                commit::parse_rfc3339_ms(&commit::rfc3339_ms(pin.created_ms))
                    != Some(pin.created_ms)
                    || pin.expires_ms.is_some_and(|expiry| {
                        commit::parse_rfc3339_ms(&commit::rfc3339_ms(expiry)) != Some(expiry)
                    })
            }))
    {
        return Err(Error::invalid(
            "history configuration metadata exceeds its format limits",
        ));
    }
    if has_bindings {
        crate::commit::require_reader(root, super::store::managed_history::READER)?;
    }
    crate::store::write_atomic(&root.join("history.json"), &bytes)
}

/// Give `history.json` (if any) the dataset id `new` in place of `old` (a restore or
/// promotion that takes a new identity; pins are by commit, which it keeps). Idempotent
/// if `history.json` already carries `new`.
pub(crate) fn reidentify_file(root: &Path, old: uuid::Uuid, new: uuid::Uuid) -> Result<()> {
    if !root.join("history.json").exists() {
        return Ok(());
    }
    if read_file(root, new).is_ok() {
        return Ok(());
    }
    let mut c = read_file(root, old)?;
    for pin in c.pins.values_mut() {
        pin.text_index = None;
        pin.text_bytes = 0;
        if let Some(configuration) = &mut pin.configuration
            && let ConfigurationBinding::Known {
                configuration: source,
            } = configuration.binding
        {
            configuration.binding = ConfigurationBinding::ImportedUnbound { source };
        }
    }
    write_file(root, new, &c.pins, c.retention, &c.schedules, c.catalog)
}

/// Which operation owns an in-memory generation [`Lease`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeaseKind {
    Backup,
    Clone,
    Capture,
}

// ------------------------------------------------------------ generation table ------

/// One generation directory that belongs to this dataset.
#[derive(Clone, Debug)]
pub(crate) struct GenEntry {
    // Immutable member identities shared with other generations. The
    // inventory is discarded when the head becomes a history generation.
    pub shared: std::sync::OnceLock<Vec<((u64, u64), u64)>>,
    pub name: String,
    pub dir: PathBuf,
    /// the commit its base index holds
    pub base: CommitInfo,
    /// the last commit in its WAL (for the current generation: kept at the head)
    pub end: u64,
    /// the size of its directory, 0 for the current generation
    pub bytes: u64,
}

impl GenEntry {
    pub(crate) fn additional_bytes(&self, seen: &mut std::collections::HashSet<(u64, u64)>) -> u64 {
        let files = self.shared.get_or_init(|| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                std::fs::read_dir(&self.dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter_map(|e| crate::fsutil::entry_metadata(&e).ok())
                    .filter(|md| md.is_file() && md.nlink() > 1)
                    .map(|md| ((md.dev(), md.ino()), md.len()))
                    .collect()
            }
            #[cfg(not(unix))]
            Vec::new()
        });
        files.iter().fold(self.bytes, |n, &(id, bytes)| {
            if seen.insert(id) {
                n
            } else {
                n.saturating_sub(bytes)
            }
        })
    }
}

/// A backup's, clone's or replication capture's hold on a generation directory: kept,
/// whatever else needs it, until released. In memory only (never in `history.json`).
#[derive(Clone, Debug)]
pub(crate) struct Lease {
    pub generation: u32,
    pub label: String,
    pub kind: LeaseKind,
}

/// A materialized past state in the history cache.
pub(crate) struct Cached {
    /// the generation that served it, or [`LOG_GENERATION`]
    pub generation: u32,
    pub seq: u64,
    pub snap: Arc<Snapshot>,
    /// the memory its delta is estimated to take
    pub bytes: u64,
    /// where its commit ends in the generation's log: a later read of a nearby commit
    /// starts from this state
    pub end: crate::store::wal::WalPoint,
}

/// The generation number of a cached state that the change log reconstructed. No
/// generation serves it, and generation numbers never reach this value.
pub(crate) const LOG_GENERATION: u32 = u32::MAX;

/// One reconstruction of a past state in progress. The reader that starts it replays
/// the log outside the history lock, and other readers of the same state wait on the
/// flight instead of replaying the log again. Readers of other states, and the writers
/// and collectors that take the history lock, do not wait for it.
///
/// Readers observe the outcome without taking a lock. A no-wait leader skips the
/// parking queue entirely. Other leaders notify sleeping waiters. Each waiter also
/// checks the outcome at intervals of at most 10 ms to handle a missed notification.
#[derive(Default)]
pub(crate) struct Flight {
    outcome: std::sync::OnceLock<Settled>,
    gate: parking_lot::Mutex<()>,
    done: parking_lot::Condvar,
}

/// The outcome of a [`Flight`].
#[derive(Default, Clone)]
pub(crate) enum FlightOutcome {
    /// the reconstruction still runs
    #[default]
    Pending,
    /// the reconstructed state, which the cache may or may not hold
    Built(Arc<Snapshot>),
    /// The reconstruction failed, was cancelled or ran out of its reader's budget. Each
    /// waiter tries again under its own limits, since the failure may be the first
    /// reader's alone.
    Failed,
}

/// How a [`Flight`] settled.
enum Settled {
    /// the reconstructed state, held by the flight
    Built(Arc<Snapshot>),
    /// The reconstructed state of a flight that its leader could not retire from the
    /// table. The table keeps such a flight until a later reader or collection finds it,
    /// so the flight holds the state only weakly: it is shared while its leader or
    /// another reader still holds it, and otherwise each waiter builds it again.
    Shared(std::sync::Weak<Snapshot>),
    Failed,
}

impl Flight {
    /// Publish the outcome to every waiter. A flight settles once, so a later call
    /// changes nothing. With `retained`, the flight stays in the table after this, so a
    /// built state is held only weakly (see [`Settled::Shared`]). A no-wait leader
    /// leaves waiters to observe the outcome at their next timed check.
    pub(crate) fn settle(&self, outcome: FlightOutcome, retained: bool, no_wait: bool) {
        let settled = match outcome {
            FlightOutcome::Pending => return,
            FlightOutcome::Built(snap) if retained => Settled::Shared(Arc::downgrade(&snap)),
            FlightOutcome::Built(snap) => Settled::Built(snap),
            FlightOutcome::Failed => Settled::Failed,
        };
        let _ = self.outcome.set(settled);
        // A waiter that holds the gate is between its check and its sleep, and finds the
        // outcome at its next timed check.
        if !no_wait {
            let _gate = self.gate.try_lock();
            self.done.notify_all();
        }
    }

    /// The outcome once the flight settled, `None` while it runs. This never blocks.
    pub(crate) fn settled(&self) -> Option<FlightOutcome> {
        self.outcome.get().map(|s| match s {
            Settled::Built(snap) => FlightOutcome::Built(snap.clone()),
            Settled::Shared(weak) => weak
                .upgrade()
                .map_or(FlightOutcome::Failed, FlightOutcome::Built),
            Settled::Failed => FlightOutcome::Failed,
        })
    }

    /// Wait until the flight settles. `check` runs between waits of at most 10 ms, so
    /// the waiter's own cancellation and deadline end the wait, and the flight is left
    /// as it is.
    pub(crate) fn wait(&self, mut check: impl FnMut() -> Result<()>) -> Result<FlightOutcome> {
        loop {
            if let Some(outcome) = self.settled() {
                return Ok(outcome);
            }
            check()?;
            let Some(mut gate) = self.gate.try_lock_for(std::time::Duration::from_millis(10))
            else {
                continue;
            };
            if let Some(outcome) = self.settled() {
                return Ok(outcome);
            }
            self.done
                .wait_for(&mut gate, std::time::Duration::from_millis(10));
        }
    }
}

/// The reconstructions of past states that readers lead outside the history lock.
#[derive(Default)]
pub(crate) struct Flights {
    /// reconstructions in progress, by generation and commit
    pub(crate) inflight: BTreeMap<(u32, u64), Arc<Flight>>,
    /// Generations that reconstructions read outside the history lock, with the number of
    /// reconstructions reading each. Collection keeps them until the count drops to zero,
    /// and the next collection point removes them.
    pub(crate) reading: BTreeMap<u32, usize>,
}

impl Flights {
    /// Remove `flight` from the table, when it is the one registered under `key`, and
    /// release its hold on the generation. A registration is retired once, by its
    /// leader or by whoever finds it settled, since only the one that finds it in the
    /// table under this lock removes it.
    pub(crate) fn retire(&mut self, key: (u32, u64), flight: &Arc<Flight>) -> bool {
        if !self
            .inflight
            .get(&key)
            .is_some_and(|x| Arc::ptr_eq(x, flight))
        {
            return false;
        }
        self.inflight.remove(&key);
        if let std::collections::btree_map::Entry::Occupied(mut readers) = self.reading.entry(key.0)
        {
            *readers.get_mut() -= 1;
            if *readers.get() == 0 {
                readers.remove();
            }
        }
        true
    }

    /// Retire the flights that their leaders settled without taking this table's lock (a
    /// `no_wait` reader that found it held).
    pub(crate) fn prune_settled(&mut self) {
        let settled: Vec<((u32, u64), Arc<Flight>)> = self
            .inflight
            .iter()
            .filter(|(_, f)| f.settled().is_some())
            .map(|(k, f)| (*k, f.clone()))
            .collect();
        for (key, flight) in settled {
            self.retire(key, &flight);
        }
    }
}

/// The in-memory history state of a persistent store.
pub(crate) struct HistoryState {
    pub pins: BTreeMap<String, Pin>,
    pub retention: Retention,
    pub schedules: Vec<Schedule>,
    pub catalog: CatalogHorizon,
    /// backup leases by lease id
    pub leases: BTreeMap<u64, Lease>,
    /// the id of the next lease
    pub next_lease: u64,
    /// by generation number, the current one included
    pub gens: BTreeMap<u32, GenEntry>,
    /// generations superseded by a same-head replication replacement (below
    /// `min_history_generation`). Ineligible for main history reads, diffs, and
    /// cascade reconstruction, but kept on disk while held by a linked branch or
    /// active lease and retired once all holds clear.
    pub superseded_gens: BTreeMap<u32, PathBuf>,
    /// sealed generations open for reading, most recent first
    pub open: Vec<(u32, Arc<Generation>)>,
    /// materialized past states, most recent first
    pub cache: Vec<Cached>,
    pub hits: u64,
    pub misses: u64,
    pub materializations: u64,
    pub materialize_nanos: u64,
    /// generations that branches' linked generations read (by generation number)
    pub branch_gens: Vec<(u32, Hold)>,
    /// commits branches keep readable (their starting commits)
    pub branch_pins: Vec<(u64, Hold)>,
    /// the durable source holds on this store's commits, read when collecting
    pub(crate) held: Option<crate::holds::HeldView>,
    /// live replay retention fences on this store, read lock-free when collecting
    pub(crate) replay_fences: Option<crate::store::replay_contract::ReplayFenceView>,
    /// active read-replica holds on this primary, read lock-free when collecting (F10 §2.3.3)
    pub(crate) replica_holds: Option<Arc<arc_swap::ArcSwap<Vec<ReplicaHold>>>>,
    /// Reconstructions of past states in progress and the generations they read. The
    /// table has its own lock, which is held only to read or change it and never while
    /// waiting for anything else, so a reconstruction settles its flight and releases
    /// its generation without waiting for the history lock (see [`Flights`]). Lock
    /// order: the history lock, then this one.
    pub(crate) flights: Arc<parking_lot::Mutex<Flights>>,
    /// the byte budget the cached states are charged to, shared with other stores when
    /// the server shares its caches. Individual cached snapshots own a
    /// [`BudgetHold`](crate::store::caches::BudgetHold) against this budget so evicted
    /// states stay accounted while any view pins them.
    pub budget: Arc<crate::store::caches::ByteBudget>,
}

impl HistoryState {
    /// Charge newly cached states to `budget` from now on.
    pub fn use_budget(&mut self, budget: Arc<crate::store::caches::ByteBudget>) {
        debug_assert!(self.cache.is_empty());
        self.budget = budget;
    }

    pub fn new(pins: BTreeMap<String, Pin>, retention: Retention) -> HistoryState {
        HistoryState {
            pins,
            retention,
            schedules: Vec::new(),
            catalog: CatalogHorizon::default(),
            leases: BTreeMap::new(),
            next_lease: 1,
            gens: BTreeMap::new(),
            superseded_gens: BTreeMap::new(),
            open: Vec::new(),
            cache: Vec::new(),
            hits: 0,
            misses: 0,
            materializations: 0,
            materialize_nanos: 0,
            branch_gens: Vec::new(),
            branch_pins: Vec::new(),
            held: None,
            replay_fences: None,
            replica_holds: None,
            flights: Default::default(),
            budget: Arc::new(crate::store::caches::ByteBudget::new(u64::MAX)),
        }
    }

    /// A copy of what decides which generations are kept (pins, retention, leases and
    /// the generation table), without the open generations and cached states, for
    /// working out what a change would keep.
    pub fn clone_for_simulation(&self) -> HistoryState {
        let mut h = HistoryState::new(self.pins.clone(), self.retention);
        h.leases = self.leases.clone();
        h.gens = self.gens.clone();
        h.branch_gens = self.branch_gens.clone();
        h.branch_pins = self.branch_pins.clone();
        h.held = self.held.clone();
        h.replay_fences = self.replay_fences.clone();
        h.replica_holds = self.replica_holds.clone();
        h
    }

    /// Generation ranges `(number, base, end)`; the current generation ends at `head`.
    fn ranges(&self, current: u32, head: u64) -> Vec<(u32, u64, u64)> {
        self.gens
            .iter()
            .map(|(&no, g)| (no, g.base.seq, if no == current { head } else { g.end }))
            .collect()
    }

    /// Drop the cached states of generation `no`, which is leaving the history. States
    /// reconstructed from the change log go with it, since one may be built on it and
    /// would keep its files open.
    pub(crate) fn forget_states(&mut self, no: u32) {
        self.cache
            .retain(|c| c.generation != no && c.generation != LOG_GENERATION);
    }

    /// The generation that serves commit `seq`: the newest retained one covering it.
    pub fn owner(&self, seq: u64, current: u32, head: u64) -> Option<u32> {
        self.owner_with(seq, current, head, &crate::budgeted::Unlimited)
            .ok()
            .flatten()
    }

    /// [`owner`](Self::owner) under `limit`, which an accounting control checks at each
    /// generation.
    pub(crate) fn owner_with<C: crate::budgeted::Control>(
        &self,
        seq: u64,
        current: u32,
        head: u64,
        limit: &C,
    ) -> Result<Option<u32>> {
        for (&number, generation) in self.gens.iter().rev() {
            if C::ACCOUNTS {
                limit.check(0)?;
            }
            let end = if number == current {
                head
            } else {
                generation.end
            };
            if generation.base.seq <= seq && seq <= end {
                return Ok(Some(number));
            }
        }
        Ok(None)
    }

    /// The readable commits, as ascending disjoint ranges.
    pub fn reconstructable(&self, current: u32, head: u64) -> Vec<(u64, u64)> {
        uncontrolled(self.reconstructable_with(current, head, &crate::budgeted::Unlimited))
    }

    /// [`reconstructable`](Self::reconstructable) under `limit`, which an accounting
    /// control checks as [`merge_ranges`] says.
    pub(crate) fn reconstructable_with<C: crate::budgeted::Control>(
        &self,
        current: u32,
        head: u64,
        limit: &C,
    ) -> Result<Vec<(u64, u64)>> {
        merge_ranges(
            self.gens
                .iter()
                .map(|(&no, g)| (g.base.seq, if no == current { head } else { g.end })),
            limit,
        )
    }

    /// The protected commits as inclusive ranges with what protects them: the head,
    /// every pin, and the retention window (`ts(s)` gives a commit's timestamp).
    fn protected(
        &self,
        head: u64,
        now_ms: i64,
        ts: &dyn Fn(u64) -> Option<i64>,
    ) -> Vec<(u64, u64, Hold)> {
        let mut p = vec![(head, head, Hold::Head)];
        for (name, pin) in &self.pins {
            p.push((pin.seq, pin.seq, Hold::Snapshot(name.clone())));
        }
        for (seq, hold) in &self.branch_pins {
            p.push((*seq, *seq, hold.clone()));
        }
        if let Some(view) = &self.replay_fences {
            for (seq, label) in view.active_at(now_ms) {
                p.push((seq.min(head), head, Hold::Replay(label)));
            }
        }
        if let Some(holds) = &self.replica_holds {
            for h in holds.load().iter() {
                if h.expires_ms > now_ms && h.applied < head {
                    let from = h.applied.saturating_add(1).min(head);
                    p.push((from, head, Hold::Replica(h.name.clone())));
                }
            }
        }
        if let Some(n) = self.retention.keep_commits
            && n > 0
        {
            p.push((head.saturating_sub(n - 1), head, Hold::Retention));
        }
        if let Some(age) = self.retention.keep_age_ms {
            // s was the head until ts(s + 1): inside the window if that is recent
            let cutoff = now_ms.saturating_sub(age.min(i64::MAX as u64) as i64);
            let mut s = head;
            while s > 0 && ts(s).is_some_and(|t| t > cutoff) {
                s -= 1;
            }
            p.push((s, head, Hold::Retention));
        }
        p
    }

    /// Add a lease on generation `generation`; returns its id.
    pub fn lease(&mut self, generation: u32, label: &str) -> u64 {
        self.lease_for(generation, label, false)
    }

    /// Add a lease on generation `generation` for a backup, or for a clone (`clone`);
    /// returns its id.
    pub(crate) fn lease_for(&mut self, generation: u32, label: &str, clone: bool) -> u64 {
        let kind = if clone {
            LeaseKind::Clone
        } else {
            LeaseKind::Backup
        };
        self.lease_kind(generation, label, kind)
    }

    /// Add a lease of `kind` on `generation`; returns its id.
    pub(crate) fn lease_kind(&mut self, generation: u32, label: &str, kind: LeaseKind) -> u64 {
        let id = self.next_lease;
        self.next_lease += 1;
        self.leases.insert(
            id,
            Lease {
                generation,
                label: label.to_string(),
                kind,
            },
        );
        id
    }

    /// The leases on generation `no`, and the branches that read it, as holds.
    pub fn lease_holds(&self, no: u32) -> impl Iterator<Item = Hold> + '_ {
        self.leases
            .values()
            .filter(move |l| l.generation == no)
            .map(|l| match l.kind {
                LeaseKind::Clone => Hold::Clone(l.label.clone()),
                LeaseKind::Capture => Hold::Capture(l.label.clone()),
                LeaseKind::Backup => Hold::Lease(l.label.clone()),
            })
            .chain(
                self.branch_gens
                    .iter()
                    .filter(move |(g, _)| *g == no)
                    .map(|(_, h)| h.clone()),
            )
    }

    /// The non-current generations to keep, with what holds each: a generation is
    /// needed if it is the newest retained one covering some protected commit, or if a
    /// backup leases it. At most `max_gens` are kept for the retention window alone
    /// (oldest dropped first); pins and leases always win.
    pub fn needed(
        &self,
        current: u32,
        head: u64,
        now_ms: i64,
        ts: &dyn Fn(u64) -> Option<i64>,
        max_gens: usize,
    ) -> BTreeMap<u32, Vec<Hold>> {
        let protected = self.protected(head, now_ms, ts);
        // `None` keeps every generation: the holds cannot be read
        let held: Option<Arc<[u64]>> = match &self.held {
            None => Some(Arc::from(Vec::new())),
            Some(v) => v.held(),
        };
        let ranges = self.ranges(current, head);
        let mut covered: Vec<(u64, u64)> = ranges
            .iter()
            .filter(|r| r.0 == current)
            .map(|r| (r.1, r.2))
            .collect();
        let mut out: BTreeMap<u32, Vec<Hold>> = BTreeMap::new();
        for &(no, b, e) in ranges.iter().rev() {
            if no == current {
                continue;
            }
            let mut holds: Vec<Hold> = Vec::new();
            for (pb, pe, hold) in &protected {
                let (lo, hi) = ((*pb).max(b), (*pe).min(e));
                if lo <= hi && !fully_covered(lo, hi, &covered) && !holds.contains(hold) {
                    holds.push(hold.clone());
                }
            }
            let source = match &held {
                None => true,
                Some(seqs) => {
                    let from = seqs.partition_point(|s| *s < b);
                    seqs[from..]
                        .iter()
                        .take_while(|s| **s <= e)
                        .any(|s| !fully_covered(*s, *s, &covered))
                }
            };
            if source {
                holds.push(Hold::Source);
            }
            if !holds.is_empty() {
                out.insert(no, holds);
                covered.push((b, e));
            }
        }
        // the retention window and replica holds share `max_gens`; pins and leases always win
        let window_only: Vec<u32> = out
            .iter()
            .filter(|(_, h)| {
                h.iter()
                    .all(|h| *h == Hold::Retention || matches!(h, Hold::Replica(_)))
            })
            .map(|(&no, _)| no)
            .collect();
        let pinned = out.len() - window_only.len();
        let allowed = max_gens.saturating_sub(pinned);
        let mut dropped = 0;
        if window_only.len() > allowed {
            dropped = window_only.len() - allowed;
            for no in &window_only[..dropped] {
                out.remove(no);
            }
        }
        // and at most `max_bytes` of disk, counting every kept generation
        if let Some(max) = self.retention.max_bytes {
            // Charge each inode to its last survivor in eviction order.
            // The head already owns its members outside the history cap.
            let mut seen = std::collections::HashSet::new();
            if let Some(g) = self.gens.get(&current) {
                g.additional_bytes(&mut seen);
            }
            let mut charges = BTreeMap::new();
            for no in out
                .keys()
                .filter(|n| window_only.binary_search(n).is_err())
                .chain(window_only[dropped..].iter().rev())
            {
                if let Some(g) = self.gens.get(no) {
                    charges.insert(*no, g.additional_bytes(&mut seen));
                }
            }
            let size = |no: &u32| charges.get(no).copied().unwrap_or(0);
            let pinned_text: u64 = self
                .pins
                .values()
                .map(|pin| pin.text_bytes)
                .try_fold(0u64, u64::checked_add)
                .unwrap_or(u64::MAX);
            let mut total: u64 = out
                .keys()
                .map(size)
                .try_fold(pinned_text, u64::checked_add)
                .unwrap_or(u64::MAX);
            for no in &window_only[dropped..] {
                if total <= max {
                    break;
                }
                total -= size(no);
                out.remove(no);
            }
        }
        // a leased generation is kept whatever covers its commits (a compaction's new
        // generation covers the leased head), and outside the limit
        for (&no, _) in self.gens.iter().filter(|(no, _)| **no != current) {
            for hold in self.lease_holds(no) {
                let holds = out.entry(no).or_default();
                if !holds.contains(&hold) {
                    holds.push(hold);
                }
            }
        }
        out
    }
}

/// The history of an in-memory store: the past states that pins and the retention
/// window keep, as snapshots. Snapshots share their structure, so a state costs only
/// the delta changes since the one before it, plus the old index while a compaction's
/// predecessor is kept.
#[derive(Default)]
pub(crate) struct MemHistory {
    pub branch_bases: BTreeMap<u64, (crate::commit::CommitInfo, Arc<Snapshot>)>,
    pub pins: BTreeMap<String, (Pin, Arc<Snapshot>)>,
    /// the states durable source holds keep (see [`crate::holds`]) with their commit
    /// metadata, which the commit ring may have dropped, by commit
    pub held: BTreeMap<u64, (CommitInfo, Arc<Snapshot>)>,
    /// states pinned by active replay retention fences on an in-memory store
    pub replay_held: BTreeMap<u64, (CommitInfo, Arc<Snapshot>)>,
    /// lock-free view of active replay retention fences on this store
    pub(crate) replay_fences: Option<crate::store::replay_contract::ReplayFenceView>,
    pub retention: Retention,
    /// past states kept by the window, oldest first (never the head)
    pub window: std::collections::VecDeque<Arc<Snapshot>>,
    pub schedules: Vec<Schedule>,
    pub hits: u64,
    /// Primary in-memory publication bindings, kept only with live/retained data.
    /// Named pins carry their selected semantic binding separately: Head at a
    /// sequence can differ from that data commit's original admission.
    ///
    /// Every key is the configuration head or a commit that the window, a pin, a
    /// branch base, a source hold or a replay fence keeps. The map is kept exact
    /// incrementally: whatever drops one of those owners passes the commits it dropped
    /// to [`release_configurations`](Self::release_configurations), and a moved head
    /// releases the old one, so no publication sweeps the whole map.
    pub configurations: BTreeMap<u64, ConfigurationBinding>,
    /// The head the configuration map was last trimmed against.
    config_head: u64,
    /// The commit whose state the store shows. A publication trims history against
    /// its new head before it swaps the snapshot, so the head it replaces stays an
    /// owner until [`show_head`](Self::show_head) runs with the swap.
    visible_head: u64,
    /// Commits whose states forks in progress have captured, with the number of forks
    /// that hold each. A fork holds the commit from its capture until its branch base
    /// is installed, so the commit keeps its original binding meanwhile.
    fork_holds: BTreeMap<u64, usize>,
    /// The expiry order of the window states that only age retention can still keep,
    /// which lets an age trim retire the expired states without reading the others.
    aged: AgeIndex,
    /// The owner and window entries that trims and releases have inspected, so tests
    /// can bound the work of an operation without timing it.
    #[cfg(test)]
    pub(crate) inspected: usize,
}

/// The window states that age retention decides, ordered by the time each stopped
/// being the head, so an age trim reads only the states that expire.
///
/// A window state `s` is indexed once `s + 1` is below the trim's head and the count
/// policy no longer keeps it. Its key is then the catalog timestamp of `s + 1`, which no
/// later trim reads differently: the head is the only commit whose timestamp a trim
/// overrides with the clock, and only a move of the head back can rewrite a commit, which
/// first lowers [`upto`](Self::upto) past it. The state just below the head, and the
/// states the count keeps, stay out of the index and are decided at each trim, so a
/// state enters it at most once per head move past it.
///
/// The index costs two ordered-map entries per window state while age retention is on
/// and nothing while it is off. It is valid only while age retention is on: a trim
/// without it clears the index, and the next age trim rebuilds it from the window.
#[derive(Default)]
struct AgeIndex {
    /// Every window state below this commit is indexed, and none at or past it.
    upto: u64,
    /// The newest window commit the last age trim saw, so that a state pushed below
    /// `upto` since then is noticed and indexed.
    last_back: Option<u64>,
    /// the key of each indexed state, by commit
    by_seq: BTreeMap<u64, i64>,
    /// the indexed states by key, then commit
    by_expiry: std::collections::BTreeSet<(i64, u64)>,
    /// commits the trim retires, reused while age retention is on (retains its
    /// high-water capacity until `clear` releases it)
    scratch: Vec<u64>,
}

impl AgeIndex {
    fn clear(&mut self) {
        self.upto = 0;
        self.last_back = None;
        self.by_seq.clear();
        self.by_expiry.clear();
        self.scratch = Vec::new();
    }

    fn is_clear(&self) -> bool {
        self.upto == 0 && self.last_back.is_none() && self.by_seq.is_empty()
    }

    /// Index commit `seq` under `key`, replacing an earlier key it had.
    fn insert(&mut self, seq: u64, key: i64) {
        if let Some(old) = self.by_seq.insert(seq, key) {
            self.by_expiry.remove(&(old, seq));
        }
        self.by_expiry.insert((key, seq));
    }

    fn remove(&mut self, seq: u64) {
        if let Some(key) = self.by_seq.remove(&seq) {
            self.by_expiry.remove(&(key, seq));
        }
    }
}

/// The commits a trim retires. They are collected only while bindings exist, and the
/// first is kept inline, so a publication that evicts one state allocates nothing.
struct Retired {
    track: bool,
    first: Option<u64>,
    rest: Vec<u64>,
}

impl Retired {
    fn new(track: bool) -> Self {
        Self {
            track,
            first: None,
            rest: Vec::new(),
        }
    }

    fn push(&mut self, seq: u64) {
        if !self.track {
            return;
        }
        match self.first {
            None => self.first = Some(seq),
            Some(_) => self.rest.push(seq),
        }
    }

    fn commits(self) -> impl Iterator<Item = u64> {
        self.first.into_iter().chain(self.rest)
    }
}

impl MemHistory {
    /// Move the configuration head to `head`, releasing the binding of the old head
    /// unless something else keeps it. This costs nothing when the head has not moved,
    /// so the second call of a publication, after its retention trim, does no work.
    pub(crate) fn trim_configurations(&mut self, head: u64) {
        let old = std::mem::replace(&mut self.config_head, head);
        if old != head {
            self.release_configurations([old]);
        }
    }

    /// Record that the store now shows commit `head`, releasing the binding of the
    /// commit it showed before unless something else keeps it. A publication calls
    /// this under the history lock together with the snapshot swap, so a reader that
    /// loads the live snapshot under that lock finds its commit bound.
    pub(crate) fn show_head(&mut self, head: u64) {
        let old = std::mem::replace(&mut self.visible_head, head);
        if old != head {
            self.release_configurations([old]);
        }
    }

    /// Whether any owner keeps the state or the binding of `seq`: a pin, the
    /// configuration head, the shown head or a kept state.
    pub(crate) fn keeps(&self, seq: u64) -> bool {
        self.owns_configuration(seq) || self.pins.values().any(|(pin, _)| pin.seq == seq)
    }

    /// Hold commit `seq` for a fork that captured its state, until
    /// [`release_fork_base`](Self::release_fork_base).
    pub(crate) fn hold_fork_base(&mut self, seq: u64) {
        *self.fork_holds.entry(seq).or_default() += 1;
    }

    /// Release one fork's hold of commit `seq`, and its binding when nothing else
    /// keeps it.
    pub(crate) fn release_fork_base(&mut self, seq: u64) {
        let std::collections::btree_map::Entry::Occupied(mut entry) = self.fork_holds.entry(seq)
        else {
            return;
        };
        *entry.get_mut() -= 1;
        if *entry.get() == 0 {
            entry.remove();
            self.release_configurations([seq]);
        }
    }

    #[inline]
    fn count_inspected(&mut self, n: usize) {
        #[cfg(test)]
        {
            self.inspected += n;
        }
        #[cfg(not(test))]
        let _ = n;
    }

    /// Whether any commit currently has a recorded configuration binding.
    pub(crate) fn has_configurations(&self) -> bool {
        !self.configurations.is_empty()
    }

    /// Drop the bindings of `released` commits that no owner keeps any more. Callers
    /// pass every commit whose owner they removed, so the map stays exact without a
    /// full sweep.
    pub(crate) fn release_configurations(&mut self, released: impl IntoIterator<Item = u64>) {
        if self.configurations.is_empty() {
            return;
        }
        let mut released = released.into_iter().peekable();
        if released.peek().is_none() {
            return;
        }
        // A burst of releases (a retention shrink, a cleared window) looks up the pins
        // once instead of once per commit.
        let mut pinned: Option<std::collections::HashSet<u64>> = None;
        let mut checked = 0usize;
        for seq in released {
            self.count_inspected(1);
            if !self.configurations.contains_key(&seq) || self.owns_configuration(seq) {
                continue;
            }
            checked += 1;
            if checked <= 8 {
                // a linear scan below the threshold, the set's build at it
                self.count_inspected(self.pins.len());
            }
            if checked == 8 {
                pinned = Some(self.pins.values().map(|(pin, _)| pin.seq).collect());
            }
            let pinned_here = match &pinned {
                Some(set) => set.contains(&seq),
                None => self.pins.values().any(|(pin, _)| pin.seq == seq),
            };
            if !pinned_here {
                self.configurations.remove(&seq);
            }
        }
    }

    /// Whether a head, a fork in progress or a kept state other than a pin owns the
    /// binding of `seq`.
    fn owns_configuration(&self, seq: u64) -> bool {
        seq == self.config_head
            || seq == self.visible_head
            || self.fork_holds.contains_key(&seq)
            || self.branch_bases.contains_key(&seq)
            || self.held.contains_key(&seq)
            || self.replay_held.contains_key(&seq)
            || self.window.binary_search_by_key(&seq, |s| s.commit).is_ok()
    }

    /// Remove pin `name` and release its commit's binding when nothing else keeps it.
    pub(crate) fn remove_pin(&mut self, name: &str) -> Option<(Pin, Arc<Snapshot>)> {
        let removed = self.pins.remove(name)?;
        self.release_configurations([removed.0.seq]);
        Some(removed)
    }

    /// Remove the pins that have expired at `now_ms` and return their names. The pins
    /// go first and their commits are released together, so many pins that expire at
    /// once cost one scan of the pins that remain instead of one scan each.
    pub(crate) fn expire_pins(&mut self, now_ms: i64) -> Vec<String> {
        let mut names = Vec::new();
        let mut released = Vec::new();
        self.pins.retain(|name, (pin, _)| {
            let expired = pin.expires_ms.is_some_and(|t| t <= now_ms);
            if expired {
                names.push(name.clone());
                released.push(pin.seq);
            }
            !expired
        });
        self.count_inspected(self.pins.len() + names.len());
        self.release_configurations(released);
        names
    }

    /// Keep only the source holds `keep` accepts, releasing the bindings they kept.
    pub(crate) fn retain_held(&mut self, mut keep: impl FnMut(u64) -> bool) {
        let mut released = Vec::new();
        self.held.retain(|seq, _| {
            let kept = keep(*seq);
            if !kept {
                released.push(*seq);
            }
            kept
        });
        self.release_configurations(released);
    }

    /// Replace the branch bases, releasing the bindings of the bases that are gone.
    pub(crate) fn set_branch_bases(&mut self, bases: BTreeMap<u64, (CommitInfo, Arc<Snapshot>)>) {
        let old = std::mem::replace(&mut self.branch_bases, bases);
        let released: Vec<u64> = old
            .into_keys()
            .filter(|seq| !self.branch_bases.contains_key(seq))
            .collect();
        self.release_configurations(released);
    }

    /// Drop every window and replay-held state, as when retention and replay fences are
    /// off, and move the configuration head to `head`.
    pub(crate) fn clear_past(&mut self, head: u64) {
        let window = std::mem::take(&mut self.window);
        let replay = std::mem::take(&mut self.replay_held);
        self.aged.clear();
        self.trim_configurations(head);
        self.release_configurations(window.iter().map(|s| s.commit).chain(replay.into_keys()));
    }

    /// The bindings a full sweep would keep at the configuration head: what
    /// [`release_configurations`](Self::release_configurations) maintains incrementally.
    #[cfg(test)]
    pub(crate) fn swept_configurations(&self) -> BTreeMap<u64, ConfigurationBinding> {
        self.configurations
            .iter()
            .filter(|(seq, _)| {
                self.owns_configuration(**seq)
                    || self.pins.values().any(|(pin, _)| pin.seq == **seq)
            })
            .map(|(seq, binding)| (*seq, *binding))
            .collect()
    }

    /// The kept state of commit `seq`.
    pub fn get(&self, seq: u64) -> Option<Arc<Snapshot>> {
        self.get_with(seq, &crate::budgeted::Unlimited)
            .ok()
            .flatten()
    }

    /// [`get`](Self::get) under `limit`, which an accounting control checks at each kept
    /// state it compares.
    pub(crate) fn get_with<C: crate::budgeted::Control>(
        &self,
        seq: u64,
        limit: &C,
    ) -> Result<Option<Arc<Snapshot>>> {
        self.get_checked(seq, &|| if C::ACCOUNTS { limit.check(0) } else { Ok(()) })
    }

    /// Check before the map lookups and before each window or pin entry compared.
    pub(crate) fn get_checked(
        &self,
        seq: u64,
        check: &impl Fn() -> Result<()>,
    ) -> Result<Option<Arc<Snapshot>>> {
        check()?;
        if let Some((_, snapshot)) = self.branch_bases.get(&seq) {
            return Ok(Some(snapshot.clone()));
        }
        if let Some((_, snapshot)) = self.held.get(&seq) {
            return Ok(Some(snapshot.clone()));
        }
        if let Some((_, snapshot)) = self.replay_held.get(&seq) {
            return Ok(Some(snapshot.clone()));
        }
        let mut low = 0;
        let mut high = self.window.len();
        while low < high {
            check()?;
            let mid = low + (high - low) / 2;
            let snapshot = &self.window[mid];
            match snapshot.commit.cmp(&seq) {
                Ordering::Less => low = mid + 1,
                Ordering::Greater => high = mid,
                Ordering::Equal => return Ok(Some(snapshot.clone())),
            }
        }
        for (_, snapshot) in self.pins.values() {
            check()?;
            if snapshot.commit == seq {
                return Ok(Some(snapshot.clone()));
            }
        }
        Ok(None)
    }

    /// The metadata of commit `seq` that a branch base, source hold or replay fence keeps
    /// beside its state.
    pub(crate) fn kept_commit(&self, seq: u64) -> Option<CommitInfo> {
        self.branch_bases
            .get(&seq)
            .map(|(c, _)| *c)
            .or_else(|| self.held.get(&seq).map(|(c, _)| *c))
            .or_else(|| self.replay_held.get(&seq).map(|(c, _)| *c))
    }

    /// The readable commits, the head included, as ascending disjoint ranges.
    pub fn reconstructable(&self, head: u64) -> Vec<(u64, u64)> {
        uncontrolled(self.reconstructable_with(head, &crate::budgeted::Unlimited))
    }

    /// [`reconstructable`](Self::reconstructable) under `limit`, which an accounting
    /// control checks as [`merge_ranges`] says.
    pub(crate) fn reconstructable_with<C: crate::budgeted::Control>(
        &self,
        head: u64,
        limit: &C,
    ) -> Result<Vec<(u64, u64)>> {
        merge_ranges(
            self.window
                .iter()
                .map(|s| s.commit)
                .chain(self.pins.values().map(|p| p.1.commit))
                .chain(self.branch_bases.keys().copied())
                .chain(self.held.keys().copied())
                .chain(self.replay_held.keys().copied())
                .chain(std::iter::once(head))
                .map(|seq| (seq, seq)),
            limit,
        )
    }

    /// Drop the window's and replay-held states that retention and active replay fences
    /// no longer cover (`ts(s)` gives a commit's timestamp).
    ///
    /// Both are ordered by commit, so this retires only the states that leave them:
    /// replay-held states below the fence floor, window states at or past `head`, and
    /// the window states retention no longer keeps. A count keeps a suffix of the
    /// window, so under count-only retention the first state it keeps ends the
    /// eviction. Age retention reads commit timestamps, which stamped commits and a
    /// clock that steps back can leave out of order, so it keeps the states the count
    /// does not in an [`AgeIndex`] ordered by the time each stopped being the head, and
    /// retires the expired ones from its front. Only the commits that left release
    /// their configuration bindings.
    ///
    /// `ts` gives a commit's timestamp for a contiguous run of commits that reaches the
    /// head, as the catalog does. A commit outside the run expires the state before it,
    /// and the run's start only rises, so those states are a prefix of the index.
    pub fn trim(&mut self, head: u64, now_ms: i64, ts: &dyn Fn(u64) -> Option<i64>) {
        let r = self.retention;
        let fence_floor = self
            .replay_fences
            .as_ref()
            .and_then(|view| view.floor_at(now_ms));
        // Nothing is bound when configuration history is off, so the retired commits
        // need not be collected.
        let mut released = Retired::new(!self.configurations.is_empty());
        let mut inspected = 0usize;
        match fence_floor {
            Some(floor) => {
                while let Some(entry) = self.replay_held.first_entry() {
                    inspected += 1;
                    if *entry.key() >= floor {
                        break;
                    }
                    released.push(entry.remove_entry().0);
                }
            }
            None => {
                let replay = std::mem::take(&mut self.replay_held);
                inspected += replay.len();
                for seq in replay.into_keys() {
                    released.push(seq);
                }
            }
        }
        // the window is ascending: the states at or past the head are its suffix
        while let Some(s) = self.window.back()
            && s.commit >= head
        {
            inspected += 1;
            released.push(s.commit);
            self.window.pop_back();
        }
        let by_count = |s: u64| {
            r.keep_commits
                .is_some_and(|n| n > 0 && s.saturating_add(n) > head)
        };
        match r.keep_age_ms {
            None => {
                if !self.aged.is_clear() {
                    self.aged.clear();
                }
                while let Some(s) = self.window.front() {
                    inspected += 1;
                    if by_count(s.commit) {
                        break;
                    }
                    released.push(s.commit);
                    self.window.pop_front();
                }
            }
            Some(age) => {
                inspected += self.trim_by_age(head, now_ms, age, ts, &mut released);
            }
        }
        self.count_inspected(inspected);
        self.trim_configurations(head);
        self.release_configurations(released.commits());
    }

    /// The age half of [`trim`](Self::trim), once the window holds no state at or past
    /// `head`: retire the window states that neither the count nor `age` keeps, and
    /// return the index and window entries inspected.
    ///
    /// A state `s` was the head until `ts(s + 1)`, and age keeps it while that time is
    /// after `now_ms - age`. The states the count keeps are a suffix of the window, and
    /// the state just below the head is read through the head's timestamp, which a
    /// publication takes from its clock. The other states are in the index, which
    /// first follows the head and the count to the states they now leave to age.
    fn trim_by_age(
        &mut self,
        head: u64,
        now_ms: i64,
        age: u64,
        ts: &dyn Fn(u64) -> Option<i64>,
        released: &mut Retired,
    ) -> usize {
        let n = self.retention.keep_commits.filter(|n| *n > 0);
        let by_count = |s: u64| n.is_some_and(|n| s.saturating_add(n) > head);
        let cutoff = now_ms.saturating_sub(age.min(i64::MAX as u64) as i64);
        let expired = |key: i64| key <= cutoff;
        // the states below `upto` are the ones age alone decides, the head's
        // predecessor excepted
        let upto = match n {
            Some(n) if head < n => 0,
            Some(n) => head - n + 1,
            None => u64::MAX,
        }
        .min(head.saturating_sub(1));
        let mut inspected = 0usize;
        let aged = &mut self.aged;
        // A state pushed below `upto` since the last age trim, which a publication
        // never does, is indexed below. Fast-path steady single-commit appends in O(1).
        match aged.last_back {
            Some(back) => {
                if let Some(last) = self.window.back()
                    && last.commit > back
                {
                    let len = self.window.len();
                    if len >= 2 && self.window[len - 2].commit == back {
                        aged.upto = aged.upto.min(last.commit);
                    } else {
                        let first_new = self.window.partition_point(|s| {
                            inspected += 1;
                            s.commit <= back
                        });
                        if let Some(s) = self.window.get(first_new) {
                            aged.upto = aged.upto.min(s.commit);
                        }
                    }
                }
            }
            None => {
                if let Some(s) = self.window.front() {
                    aged.upto = aged.upto.min(s.commit);
                }
            }
        }
        // A head moved back or a count widened takes states from age, and a head moved
        // back can rewrite the commits past it.
        if aged.upto > upto {
            for (seq, key) in aged.by_seq.split_off(&upto) {
                inspected += 1;
                aged.by_expiry.remove(&(key, seq));
            }
            aged.upto = upto;
        }
        let mut gone = std::mem::take(&mut aged.scratch);
        gone.clear();
        if aged.upto < upto {
            let len = self.window.len();
            let from = if len == 0 || self.window[len - 1].commit < aged.upto {
                len
            } else {
                // Fast-path O(1) lookup when window commits near the tail are contiguous.
                let last_c = self.window[len - 1].commit;
                let back_off = (last_c - aged.upto).min(len as u64) as usize;
                let guess = len.saturating_sub(back_off + 1);
                if guess < len
                    && self.window[guess].commit >= aged.upto
                    && (guess == 0 || self.window[guess - 1].commit < aged.upto)
                {
                    guess
                } else {
                    self.window.partition_point(|s| {
                        inspected += 1;
                        s.commit < aged.upto
                    })
                }
            };
            for s in self.window.range(from..) {
                if s.commit >= upto {
                    break;
                }
                inspected += 1;
                match ts(s.commit + 1) {
                    Some(key) if !expired(key) => aged.insert(s.commit, key),
                    _ => gone.push(s.commit),
                }
            }
            aged.upto = upto;
        }
        // commits the catalog no longer has expire the states before them
        while let Some((&seq, _)) = aged.by_seq.first_key_value() {
            inspected += 1;
            if ts(seq + 1).is_some() {
                break;
            }
            aged.remove(seq);
            gone.push(seq);
        }
        if aged
            .by_expiry
            .last()
            .is_some_and(|&(max_key, _)| expired(max_key))
        {
            for &seq in aged.by_seq.keys() {
                inspected += 1;
                gone.push(seq);
            }
            aged.by_seq.clear();
            aged.by_expiry.clear();
        } else {
            while let Some(&(key, seq)) = aged.by_expiry.first() {
                inspected += 1;
                if !expired(key) {
                    break;
                }
                aged.remove(seq);
                gone.push(seq);
            }
        }
        if let Some(s) = self.window.back()
            && s.commit >= upto
            && !by_count(s.commit)
        {
            inspected += 1;
            if ts(s.commit + 1).is_none_or(expired) {
                gone.push(s.commit);
            }
        }
        inspected += self.remove_window_commits(&mut gone, released);
        self.aged.scratch = gone;
        self.aged.last_back = self.window.back().map(|s| s.commit);
        inspected
    }

    /// Remove the window states of the commits in `gone`, which it may leave unsorted,
    /// and pass the ones the window had to `released`. States at either end leave in
    /// constant time each. States in the middle, which only out-of-order timestamps
    /// expire, are removed one at a time while few, and by one pass of the window when
    /// many. Returns the window entries inspected beyond the removed ones.
    fn remove_window_commits(&mut self, gone: &mut [u64], released: &mut Retired) -> usize {
        if gone.is_empty() {
            return 0;
        }
        gone.sort_unstable();
        let mut lo = 0;
        while lo < gone.len() && self.window.front().is_some_and(|s| s.commit == gone[lo]) {
            released.push(gone[lo]);
            self.window.pop_front();
            lo += 1;
        }
        let mut hi = gone.len();
        while hi > lo && self.window.back().is_some_and(|s| s.commit == gone[hi - 1]) {
            released.push(gone[hi - 1]);
            self.window.pop_back();
            hi -= 1;
        }
        let middle = &gone[lo..hi];
        if middle.is_empty() {
            return 0;
        }
        if middle.len() <= 8 {
            let mut inspected = 0;
            for &seq in middle {
                if let Ok(i) = self.window.binary_search_by_key(&seq, |s| s.commit) {
                    inspected += i.min(self.window.len() - i);
                    released.push(seq);
                    self.window.remove(i);
                }
            }
            return inspected;
        }
        let inspected = self.window.len();
        let mut cursor = 0usize;
        self.window.retain(|s| {
            while cursor < middle.len() && middle[cursor] < s.commit {
                cursor += 1;
            }
            let leaves = cursor < middle.len() && middle[cursor] == s.commit;
            if leaves {
                while cursor < middle.len() && middle[cursor] == s.commit {
                    cursor += 1;
                }
                released.push(s.commit);
            }
            !leaves
        });
        inspected
    }

    #[cfg(test)]
    pub(crate) fn age_scratch_capacity(&self) -> usize {
        self.aged.scratch.capacity()
    }
}

/// Whether `[lo, hi]` lies inside the union of `covered`.
fn fully_covered(lo: u64, hi: u64, covered: &[(u64, u64)]) -> bool {
    let mut c: Vec<(u64, u64)> = covered.to_vec();
    c.sort_unstable();
    let mut next = lo;
    for (b, e) in c {
        if b > next {
            break;
        }
        if e >= next {
            if e >= hi {
                return true;
            }
            next = e + 1;
        }
    }
    false
}

/// Generation directories of `root` that belong to `dataset_id` (by their
/// `commit.json`), with the ones that cannot be attributed reported as warnings.
pub(crate) fn scan_generations(
    root: &Path,
    dataset_id: uuid::Uuid,
) -> Result<Vec<(u32, String, CommitInfo)>> {
    scan_generations_to(root, dataset_id, 0)
}

/// [`scan_generations`], failing on a generation numbered from 1 to `known` whose
/// `commit.json` is missing, cannot be read or names another dataset, since what it holds
/// is then unknown.
fn scan_generations_to(
    root: &Path,
    dataset_id: uuid::Uuid,
    known: u32,
) -> Result<Vec<(u32, String, CommitInfo)>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(root)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(num) = name.strip_prefix("gen-") else {
            continue;
        };
        if !e.file_type()?.is_dir() || !num.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let no = commit::generation_number(&name);
        let required = (1..=known).contains(&no);
        match commit::read_gen_commit(&e.path()) {
            Ok(Some((id, c, _))) if id == dataset_id => out.push((no, name, c)),
            Ok(Some((id, _, _))) if required => {
                return Err(Error::Corrupt(format!(
                    "{name}/commit.json belongs to dataset {id}, not {dataset_id}"
                )));
            }
            Ok(None) if required => {
                return Err(Error::Corrupt(format!("{name}/commit.json is missing")));
            }
            Err(Error::Io(e)) if required => {
                return Err(Error::Io(std::io::Error::new(
                    e.kind(),
                    format!("{name}/commit.json: {e}"),
                )));
            }
            Err(e) if required => return Err(e),
            _ => tracing::warn!(
                target: "sparkles::history",
                "{}: not a generation of this dataset; left alone",
                e.path().display()
            ),
        }
    }
    out.sort_by_key(|g| g.0);
    Ok(out)
}

/// The non-current generations that named snapshots or the retention window keep,
/// with what holds each, computed from the files alone (for read-only tools such as
/// `sparkles check`), with the default generation limit. An error means that what is kept
/// could not be determined, so no generation may be taken for one that nothing keeps.
pub fn retained_offline(
    root: &Path,
    dataset_id: uuid::Uuid,
    current: u32,
) -> Result<BTreeMap<u32, Vec<Hold>>> {
    let HistoryConfig {
        pins, retention, ..
    } = read_file(root, dataset_id)?;
    let held = offline_holds(root, dataset_id);
    if pins.is_empty()
        && retention == Retention::default()
        && held.as_ref().is_some_and(|h| h.is_empty())
    {
        return Ok(BTreeMap::new());
    }
    let recs = commit::read_catalog(&root.join("commits.bin"))?
        .map(|(_, r)| r)
        .unwrap_or_default();
    let head = recs.last().map_or(0, |c| c.seq);
    let mut h = HistoryState::new(pins, retention);
    for (no, name, base) in scan_generations_to(root, dataset_id, current)? {
        if no > current {
            continue;
        }
        let dir = root.join(&name);
        let end = if no == current {
            head
        } else {
            match recs.iter().rev().find(|c| c.generation == no) {
                Some(c) => c.seq.max(base.seq),
                None => crate::store::wal_end(&dir, &base)?,
            }
        };
        h.gens.insert(
            no,
            GenEntry {
                shared: Default::default(),
                name,
                dir,
                base,
                end,
                bytes: 0,
            },
        );
    }
    let first = recs.first().map_or(0, |c| c.seq);
    let ts = |s: u64| {
        s.checked_sub(first)
            .and_then(|i| recs.get(i as usize))
            .map(|c| c.timestamp_ms)
    };
    let max_gens = crate::store::StoreOptions::default().history_max_generations;
    let index = match held {
        Some(seqs) => {
            let mut by = std::collections::HashMap::new();
            by.insert(dataset_id, seqs);
            crate::holds::HeldIndex::with(by)
        }
        None => crate::holds::HeldIndex::unreadable("holds.json cannot be read".into()),
    };
    h.held = Some(crate::holds::HeldView {
        index: Arc::new(arc_swap::ArcSwap::from_pointee(index)),
        store: dataset_id,
    });
    Ok(h.needed(current, head, commit::now_ms(), &ts, max_gens))
}

/// The commits held on the store at `root`, whose id is `store`, from the dataset's
/// `holds.json` alone: at `root` for the dataset's own store, two levels up for a
/// branch's, which has a branch descriptor. `None` when the holds cannot be read.
fn offline_holds(root: &Path, store: uuid::Uuid) -> Option<Arc<[u64]>> {
    let dataset_root = match root.parent() {
        Some(p)
            if p.file_name()
                .is_some_and(|n| n == crate::store::BRANCHES_DIR)
                && root
                    .join(crate::store::BRANCH_FILE_NAME)
                    .try_exists()
                    .ok()? =>
        {
            p.parent()?.to_path_buf()
        }
        _ => root.to_path_buf(),
    };
    let dataset_id = if dataset_root == root {
        store
    } else {
        commit::read_dataset_file(&dataset_root).ok().flatten()?
    };
    crate::holds::held_offline(&dataset_root, dataset_id, store)
}

/// The readable commits of a database, from its files alone (no lock): the ranges of
/// the current generation and of the older ones still on disk. A generation that the
/// next collection would remove still counts. A missing `CURRENT` leaves none, and one
/// that cannot be read or names no generation is an error.
pub fn reconstructable_offline(root: &Path, dataset_id: uuid::Uuid) -> Result<Vec<(u64, u64)>> {
    let current = match std::fs::read(root.join("CURRENT")) {
        Ok(b) => {
            let text = String::from_utf8_lossy(&b);
            let name = text.trim();
            if !crate::store::valid_generation_name(name) {
                return Err(Error::Corrupt(format!(
                    "CURRENT names an invalid generation {name:?}"
                )));
            }
            commit::generation_number(name)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e.into()),
    };
    let recs = commit::read_catalog(&root.join("commits.bin"))?
        .map(|(_, r)| r)
        .unwrap_or_default();
    let head = recs.last().map_or(0, |c| c.seq);
    let mut h = HistoryState::new(BTreeMap::new(), Retention::default());
    for (no, name, base) in scan_generations(root, dataset_id)? {
        if no > current {
            continue;
        }
        let dir = root.join(&name);
        // a generation whose commits a compaction carried over has none of its own
        let end = match recs.iter().rev().find(|c| c.generation == no) {
            Some(c) => c.seq.max(base.seq),
            None => crate::store::wal_end(&dir, &base)?,
        };
        h.gens.insert(
            no,
            GenEntry {
                shared: Default::default(),
                dir,
                name,
                base,
                end,
                bytes: 0,
            },
        );
    }
    Ok(h.reconstructable(current, head))
}

/// Finish interrupted collections: remove `gen-*.deleting` directories.
pub(crate) fn remove_deleting(root: &Path) -> Result<()> {
    for e in std::fs::read_dir(root)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("gen-") && name.ends_with(".deleting") {
            std::fs::remove_dir_all(e.path())?;
        }
    }
    Ok(())
}

/// What open does with a generation directory above the one `CURRENT` names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Newer {
    /// An unfinished build of this dataset, deleted.
    Removed(String),
    /// Anything else, renamed to the second name and kept.
    SetAside(String, String),
}

/// The infix of the name a generation above `CURRENT` gets when open keeps it aside.
pub(crate) const SET_ASIDE: &str = ".set-aside-";

#[cfg(test)]
thread_local! {
    // Let a test occupy the exact destination of the next set-aside rename.
    pub(crate) static NEXT_SET_ASIDE_MS: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

/// Whether `dir`, a generation above `CURRENT`, is an unfinished build of this dataset, and
/// why not when it is not. A build is unfinished when its compaction marker is empty or
/// names this dataset, or when it has no marker and its `commit.json` is missing, empty or
/// all zeros, which is how a power loss leaves the files that a rebuild writes last. A
/// missing `commit.json` counts only when the current generation has one, so that a
/// dataset written by a release before commit metadata keeps its generations. A complete
/// build of this dataset that a power loss kept `CURRENT` from switching to counts as
/// well when neither its base commit nor any commit in its log is past `head`, the head
/// recovered from the current generation, so it holds nothing the store lacks. A log that
/// cannot be read may hold such a commit, so it does not count. Every other case may
/// be data that a wrong or restored `CURRENT` hides.
fn unfinished(
    dir: &Path,
    dataset_id: uuid::Uuid,
    modern: bool,
    head: u64,
) -> std::result::Result<(), String> {
    let blank = |b: &[u8]| b.iter().all(|c| *c == 0 || c.is_ascii_whitespace());
    // A retirement unpublishes commit.json before draining the tree.
    // Recovery has already reclaimed verified retirements. Keep any
    // remaining nonblank record out of the unfinished-build path, even
    // if the tree also contains a stale compaction marker.
    #[cfg(any(windows, test))]
    match crate::fsutil::windows::retirement_record(dir) {
        Ok(Some(bytes)) if !blank(&bytes) => {
            return Err("its retirement record could not be attributed to this generation".into());
        }
        Err(e) => return Err(format!("its retirement record cannot be read: {e}")),
        _ => {}
    }
    match std::fs::read(dir.join("compacting")) {
        Ok(b) if blank(&b) || String::from_utf8_lossy(&b).trim() == dataset_id.to_string() => {
            return Ok(());
        }
        Ok(_) => return Err("its compaction marker names another dataset".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("its compaction marker cannot be read: {e}")),
    }
    match std::fs::read(dir.join("commit.json")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && modern => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err("it has no commit.json, like the generations of this older dataset".into())
        }
        Err(e) => Err(format!("its commit.json cannot be read: {e}")),
        Ok(b) if blank(&b) => Ok(()),
        Ok(_) => match commit::read_gen_commit(dir) {
            Ok(Some((id, c, _))) if id == dataset_id => {
                let end = crate::store::wal_end(dir, &c)
                    .map_err(|e| format!("its log cannot be read: {e}"))?;
                if c.seq <= head && end <= head {
                    Ok(())
                } else {
                    Err(format!(
                        "it is a complete generation of this dataset with commits up to {end}, past the head {head} of the current one"
                    ))
                }
            }
            Ok(Some((id, _, _))) => Err(format!("it belongs to dataset {id}")),
            Ok(None) => Err("its commit.json disappeared".into()),
            Err(e) => Err(format!("its commit.json is damaged: {e}")),
        },
    }
}

/// Settle the generation directories newer than `current`, the generation `CURRENT`
/// names. `modern` says whether the current generation had a `commit.json` when the open
/// began, before the open recorded a baseline in it. Only the open that holds the dataset's exclusive lock calls this, so no rebuild
/// can be writing one. An unfinished build of this dataset (see [`unfinished`]) is a
/// rebuild that a crash or a power loss interrupted before `CURRENT` switched to it, and
/// it is renamed to `*.deleting`, the root synced, and deleted, so a crash part way leaves
/// what the next open finishes. Any other directory may hold data that a wrong or restored
/// `CURRENT` no longer names, so it is renamed to `gen-NNNN.set-aside-<ms>` and kept with a
/// warning, out of the way of the next rebuild, which would replace a directory of its
/// number. Only directories named `gen-` and digits whose number is above `current` are
/// touched, and nothing is touched when `current` is not a generation number.
pub(crate) fn settle_newer_generations(
    root: &Path,
    dataset_id: uuid::Uuid,
    current: u32,
    head: u64,
    modern: bool,
) -> Vec<Newer> {
    settle_newer_generations_except(root, dataset_id, current, head, modern, None, false)
        .unwrap_or_default()
}

/// [`settle_newer_generations`] for a store that is open, with its writer lock held so
/// that no rebuild is writing a generation, except the directory named `keep`, which a
/// running compaction reserved and may still be building. Every other generation above
/// `current` is a rebuild that failed before `CURRENT` switched to it, and a publication
/// that takes a higher number settles it first: a `commit.json` it wrote must never sit
/// below `CURRENT`, where the next open would read it as a committed historical
/// generation. The current generation has a `commit.json` once the store is open.
///
/// Unlike the open's settlement, this one fails when it cannot list the dataset
/// directory or one of its entries, or when a generation above `current` can be neither
/// removed nor set aside. Every spelling of a number counts (`gen-0002` and `gen-00002`
/// are both generation 2), so the publisher refuses rather than leave one below the
/// generation it publishes.
pub(crate) fn settle_unpublished_generations(
    root: &Path,
    dataset_id: uuid::Uuid,
    current: u32,
    head: u64,
    keep: Option<&str>,
) -> Result<Vec<Newer>> {
    settle_newer_generations_except(root, dataset_id, current, head, true, keep, true)
}

/// The settlement both callers share. With `strict`, the first failure to enumerate or
/// to move a generation out of the way is returned; without it, each is logged and the
/// rest are settled.
fn settle_newer_generations_except(
    root: &Path,
    dataset_id: uuid::Uuid,
    current: u32,
    head: u64,
    modern: bool,
    keep: Option<&str>,
    strict: bool,
) -> Result<Vec<Newer>> {
    let mut out = Vec::new();
    if current == 0 {
        return Ok(out);
    }
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if strict => return Err(e.into()),
        Err(_) => return Ok(out),
    };
    let mut newer: Vec<(u32, String)> = Vec::new();
    for e in entries {
        let e = match e {
            Ok(e) => e,
            Err(e) if strict => return Err(e.into()),
            Err(_) => continue,
        };
        let Ok(name) = e.file_name().into_string() else {
            continue;
        };
        let Some(num) = name.strip_prefix("gen-") else {
            continue;
        };
        if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        match e.file_type() {
            Ok(t) if t.is_dir() => {}
            Ok(_) => continue,
            Err(e) if strict => return Err(e.into()),
            Err(_) => continue,
        }
        // a number too large for a generation is not one that a publication can take
        let Ok(no) = num.parse::<u32>() else {
            continue;
        };
        if no > current && Some(name.as_str()) != keep {
            newer.push((no, name));
        }
    }
    newer.sort();
    for (_, name) in newer {
        let dir = root.join(&name);
        match unfinished(&dir, dataset_id, modern, head) {
            Ok(()) => match retire_generation(root, &dir) {
                Ok(doomed) => {
                    if let Some(doomed) = doomed
                        && let Err(e) = std::fs::remove_dir_all(&doomed)
                    {
                        // renamed out of the generation names: the next open finishes it
                        tracing::warn!(
                            target: "sparkles::store",
                            "could not finish removing {}: {e}",
                            doomed.display()
                        );
                    }
                    tracing::warn!(
                        target: "sparkles::store",
                        "removed {name}, an unfinished rebuild above the current generation that a crash interrupted"
                    );
                    out.push(Newer::Removed(name));
                }
                Err(e) => {
                    tracing::warn!(
                        target: "sparkles::store",
                        "could not remove {name}, an unfinished rebuild above the current generation: {e}"
                    );
                    if strict {
                        return Err(Error::Conflict(format!(
                            "{name} is an unpublished generation that could not be removed: {e}"
                        )));
                    }
                }
            },
            Err(why) => {
                let ms = commit::now_ms();
                #[cfg(test)]
                let ms = NEXT_SET_ASIDE_MS.take().unwrap_or(ms);
                let aside = format!("{name}{SET_ASIDE}{ms}");
                #[cfg(windows)]
                let moved = crate::fsutil::windows::set_aside_generation(root, &name, &aside);
                #[cfg(not(windows))]
                let moved = std::fs::rename(&dir, root.join(&aside));
                let moved = moved
                    .map_err(crate::error::Error::from)
                    .and_then(|_| crate::store::sync_dir(root));
                match moved {
                    Ok(()) => {
                        tracing::warn!(
                            target: "sparkles::store",
                            "{name} is above the generation CURRENT names, but {why}; kept as {aside}. Inspect it with `sparkles check`, then rename it back and point CURRENT at it, or delete it"
                        );
                        out.push(Newer::SetAside(name, aside));
                    }
                    Err(e) => {
                        tracing::warn!(
                            target: "sparkles::store",
                            "{name} is above the generation CURRENT names, but {why}, and it could not be set aside: {e}"
                        );
                        if strict {
                            return Err(Error::Conflict(format!(
                                "{name} is an unpublished generation that could not be set aside: {e}"
                            )));
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

/// The temporary files of the atomic replacements (`write_atomic`) that the store makes
/// at the dataset root under its writer lock: `CURRENT`, `dataset.json`, `commits.bin`
/// and `annotations.bin`. Settings files that a server or the reasoner may write without
/// the store's lock are not among them.
pub(crate) const STORE_TEMP_FILES: &[&str] = &[
    "CURRENT.tmp",
    "dataset.tmp",
    "commits.tmp",
    "annotations.tmp",
    crate::store::INDEX_SETTINGS_TEMP_FILE,
];

/// Remove the [`STORE_TEMP_FILES`] of the dataset root that are regular files, and return
/// their names. Each is the copy of an atomic replacement that a crash interrupted before
/// or after its rename. The file it was to replace is intact in either case, so the copy
/// is never needed. Only the open that holds the dataset's exclusive lock calls this, so
/// no such replacement can be in progress. Other `.tmp` files stay.
pub(crate) fn remove_temp_files(root: &Path) -> Vec<String> {
    let mut removed = Vec::new();
    for name in STORE_TEMP_FILES {
        let path = root.join(name);
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => removed.push(name.to_string()),
            Err(err) => tracing::warn!(
                target: "sparkles::store",
                "could not remove {name}, the temporary file of an interrupted write: {err}"
            ),
        }
    }
    removed
}

/// Retire a generation directory crash-safely: rename it to `*.deleting` and sync the
/// parent. The caller deletes the returned directory, perhaps later, and an
/// open finishes the deletion after a crash.
pub(crate) fn retire_generation(root: &Path, dir: &Path) -> Result<Option<PathBuf>> {
    let Some(name) = dir.file_name() else {
        return Ok(None);
    };
    let doomed = root.join(format!("{}.deleting", name.to_string_lossy()));
    crate::index::ranges::pin_before_unlink(dir)?;
    #[cfg(windows)]
    crate::fsutil::windows::retire_generation(dir, &doomed)?;
    #[cfg(not(windows))]
    std::fs::rename(dir, &doomed)?;
    crate::store::sync_dir(root)?;
    Ok(Some(doomed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commit::CommitKind;

    fn c(seq: u64) -> CommitInfo {
        CommitInfo {
            seq,
            timestamp_ms: seq as i64 * 1000,
            kind: CommitKind::Update,
            inserted: 0,
            deleted: 0,
            quads: 0,
            generation: 0,
            bulk: false,
            exact: true,
            reconstructed: false,
            default_graph: true,
            unvalidated: false,
        }
    }

    fn state(gens: &[(u32, u64, u64)]) -> HistoryState {
        let mut h = HistoryState::new(BTreeMap::new(), Retention::default());
        for &(no, b, e) in gens {
            h.gens.insert(
                no,
                GenEntry {
                    shared: Default::default(),
                    name: commit::generation_name(no),
                    dir: PathBuf::new(),
                    base: c(b),
                    end: e,
                    bytes: 0,
                },
            );
        }
        h
    }

    #[test]
    fn selectors_parse_and_print() {
        for (s, want) in [
            ("head", At::Head),
            ("42", At::Commit(42)),
            ("commit:7", At::Commit(7)),
            ("snapshot:rel-1.0", At::Snapshot("rel-1.0".into())),
            ("time:1970-01-01T00:00:02.500Z", At::Time(2500)),
            ("time:1970-01-01T01:00:02+01:00", At::Time(2000)),
            ("time:1970-01-01T01:00:02 01:00", At::Time(2000)),
            ("time:1969-12-31T23:00:02-01:00", At::Time(2000)),
        ] {
            assert_eq!(s.parse::<At>().unwrap(), want, "{s}");
        }
        for s in [
            "",
            "abc",
            "commit:-1",
            "commit:",
            "snapshot:a/b",
            "time:yesterday",
        ] {
            assert!(s.parse::<At>().is_err(), "{s}");
        }
        assert_eq!(At::Time(2500).to_string(), "time:1970-01-01T00:00:02.500Z");
    }

    #[test]
    fn owners_and_ranges() {
        // gen 1: 0..=5 (sealed), gen 2: 5..=9 (compaction), gen 3: 10.. (bulk), current
        let h = state(&[(1, 0, 5), (2, 5, 9), (3, 10, 10)]);
        assert_eq!(h.owner(3, 3, 12), Some(1));
        assert_eq!(h.owner(5, 3, 12), Some(2));
        assert_eq!(h.owner(12, 3, 12), Some(3));
        assert_eq!(h.owner(13, 3, 12), None);
        assert_eq!(h.reconstructable(3, 12), [(0, 12)]);
        let h = state(&[(1, 0, 3), (3, 10, 10)]);
        assert_eq!(h.reconstructable(3, 12), [(0, 3), (10, 12)]);
    }

    #[test]
    fn oversized_age_preserves_unpinned_generations() {
        let mut h = state(&[(1, 0, 5), (2, 5, 9), (3, 9, 9)]);
        let ts = |s: u64| Some(s as i64 * 1000);
        for age in [i64::MAX as u64 + 1, u64::MAX] {
            h.retention.keep_age_ms = Some(age);
            let needed = h.needed(3, 12, 12_000, &ts, 8);
            assert_eq!(needed.keys().copied().collect::<Vec<_>>(), [1, 2]);
        }
    }

    #[test]
    fn needed_generations() {
        let ts = |s: u64| Some(s as i64 * 1000);
        let mut h = state(&[(1, 0, 5), (2, 5, 9), (3, 9, 9)]);
        // nothing pinned: only the current generation stays
        assert!(h.needed(3, 12, 0, &ts, 8).is_empty());
        // a pin at 3 holds gen 1; a pin at 5 is served by gen 2
        h.pins.insert(
            "a".into(),
            Pin {
                seq: 3,
                created_ms: 0,
                note: None,
                expires_ms: None,
                warm: false,
                configuration: None,
                text_index: None,
                text_bytes: 0,
            },
        );
        h.pins.insert(
            "b".into(),
            Pin {
                seq: 5,
                created_ms: 0,
                note: None,
                expires_ms: None,
                warm: false,
                configuration: None,
                text_index: None,
                text_bytes: 0,
            },
        );
        let n = h.needed(3, 12, 0, &ts, 8);
        assert_eq!(n.keys().copied().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(n[&1], [Hold::Snapshot("a".into())]);
        // a pin at the head of a compacted generation needs nothing more
        h.pins.clear();
        h.pins.insert(
            "c".into(),
            Pin {
                seq: 9,
                created_ms: 0,
                note: None,
                expires_ms: None,
                warm: false,
                configuration: None,
                text_index: None,
                text_bytes: 0,
            },
        );
        assert!(h.needed(3, 12, 0, &ts, 8).is_empty());
        // the commit window
        h.pins.clear();
        h.retention.keep_commits = Some(5); // 8..=12
        assert_eq!(
            h.needed(3, 12, 0, &ts, 8)
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            [2]
        );
        // the age window: commits whose successor came after the cutoff
        h.retention = Retention {
            keep_commits: None,
            keep_age_ms: Some(7_500),
            max_bytes: None,
        };
        // now 12 000, cutoff 4 500: s with ts(s) > 4500 → s ≥ 5, so s from 4 is kept
        assert_eq!(
            h.needed(3, 12, 12_000, &ts, 8)
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            [1, 2]
        );
        // at most one window-only generation: the oldest is dropped
        assert_eq!(
            h.needed(3, 12, 12_000, &ts, 1)
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            [2]
        );
        // at most `max_bytes` of kept generations: the oldest window-only ones go first
        h.gens.get_mut(&1).unwrap().bytes = 100;
        h.gens.get_mut(&2).unwrap().bytes = 50;
        let keep = |h: &HistoryState| {
            h.needed(3, 12, 12_000, &ts, 8)
                .keys()
                .copied()
                .collect::<Vec<_>>()
        };
        h.retention.max_bytes = Some(150);
        assert_eq!(keep(&h), [1, 2]);
        h.retention.max_bytes = Some(149);
        assert_eq!(keep(&h), [2]);
        h.retention.max_bytes = Some(10);
        assert!(keep(&h).is_empty());
        // a pin wins over the byte limit
        h.pins.insert(
            "p".into(),
            Pin {
                seq: 2,
                created_ms: 0,
                note: None,
                expires_ms: None,
                warm: false,
                configuration: None,
                text_index: None,
                text_bytes: 0,
            },
        );
        assert_eq!(keep(&h), [1]);
    }

    #[test]
    fn the_catalog_horizon_keeps_either_limit() {
        // commit s was made at 1000·s
        let made_since = |ms: i64| Some(((ms.max(0) + 999) / 1000) as u64).filter(|s| *s <= 50);
        let h = |n: Option<u64>, a: Option<u64>| CatalogHorizon {
            keep_commits: n,
            keep_age_ms: a,
        };
        assert_eq!(h(None, None).cutoff(50, 50_000, &made_since), None);
        assert_eq!(h(Some(5), None).cutoff(50, 50_000, &made_since), Some(46));
        assert_eq!(h(Some(500), None).cutoff(50, 50_000, &made_since), Some(0));
        assert_eq!(
            h(None, Some(10_000)).cutoff(50, 50_000, &made_since),
            Some(40)
        );
        // nothing made recently: only the head
        assert_eq!(h(None, Some(10)).cutoff(50, 90_000, &made_since), Some(50));
        // both: what either keeps
        assert_eq!(
            h(Some(5), Some(10_000)).cutoff(50, 50_000, &made_since),
            Some(40)
        );
        assert_eq!(
            h(Some(20), Some(1_000)).cutoff(50, 50_000, &made_since),
            Some(31)
        );
    }

    #[test]
    fn leases_keep_generations() {
        let ts = |s: u64| Some(s as i64 * 1000);
        // gen 2 is compacted into gen 3 at its head 9: nothing needs it by commits
        let mut h = state(&[(1, 0, 5), (2, 5, 9), (3, 9, 9)]);
        assert!(h.needed(3, 12, 0, &ts, 8).is_empty());
        let a = h.lease(2, "nightly");
        let b = h.lease(2, "hourly");
        h.lease(3, "now");
        let n = h.needed(3, 12, 0, &ts, 8);
        assert_eq!(n.keys().copied().collect::<Vec<_>>(), [2]);
        assert_eq!(
            n[&2],
            [Hold::Lease("nightly".into()), Hold::Lease("hourly".into())]
        );
        assert_eq!(n[&2][0].to_string(), "backup:nightly");
        // next to the retention window, and outside the generation limit
        h.retention.keep_commits = Some(20);
        let n = h.needed(3, 12, 0, &ts, 8);
        assert_eq!(n.keys().copied().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(n[&2].len(), 3);
        assert_eq!(n[&2][0], Hold::Retention);
        let n = h.needed(3, 12, 0, &ts, 0);
        assert_eq!(n.keys().copied().collect::<Vec<_>>(), [2]);
        assert_eq!(n[&2].len(), 2);
        h.leases.remove(&a);
        h.leases.remove(&b);
        assert!(h.needed(3, 12, 0, &ts, 0).is_empty());
        assert_eq!(h.lease_holds(3).count(), 1);
    }

    #[test]
    fn pin_text_version_does_not_activate_configuration_history() {
        for already_activated in [false, true] {
            for (text, bindings, expected_format) in [
                (false, false, 1),
                (false, true, 2),
                (true, false, 3),
                (true, true, 3),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path();
                let store = crate::store::Store::open(root, Default::default()).unwrap();
                let dataset_id = store.dataset_id();
                drop(store);
                let reader = crate::store::managed_history::READER;
                if already_activated {
                    crate::commit::require_reader(root, reader).unwrap();
                }
                let before = crate::commit::read_dataset_versions(root)
                    .unwrap()
                    .unwrap()
                    .minimum_reader;
                let pin = Pin {
                    seq: 0,
                    created_ms: 0,
                    note: None,
                    expires_ms: None,
                    warm: false,
                    configuration: bindings.then(PinnedConfiguration::legacy),
                    text_index: text.then(uuid::Uuid::new_v4),
                    text_bytes: 0,
                };
                let pins = BTreeMap::from([("example".into(), pin)]);
                write_file(
                    root,
                    dataset_id,
                    &pins,
                    Default::default(),
                    &[],
                    Default::default(),
                )
                .unwrap();
                let after = crate::commit::read_dataset_versions(root)
                    .unwrap()
                    .unwrap()
                    .minimum_reader;
                assert_eq!(after, if bindings { reader.max(before) } else { before });
                let serialized = std::fs::read(root.join("history.json")).unwrap();
                let value: serde_json::Value = serde_json::from_slice(&serialized).unwrap();
                assert_eq!(value["format"], expected_format);
                let decoded = read_file(root, dataset_id).unwrap();
                assert_eq!(
                    decoded.pins["example"].text_index,
                    pins["example"].text_index
                );
                if text && !bindings {
                    assert!(decoded.pins["example"].configuration.is_none());
                }
            }
        }
    }

    #[test]
    fn a_newer_history_file_is_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("history.json"), br#"{"format": 4}"#).unwrap();
        let e = read_file(dir.path(), uuid::Uuid::nil())
            .err()
            .expect("refused");
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
    }

    #[test]
    fn a_known_history_file_still_requires_its_payload() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("history.json"), br#"{"format": 2}"#).unwrap();
        let error = read_file(dir.path(), uuid::Uuid::nil())
            .err()
            .expect("refused");
        assert!(matches!(error, Error::Corrupt(_)), "{error:?}");
    }

    #[test]
    fn decode_file_with_matches_unlimited_and_cold_budget_and_refuses_cancel() {
        use crate::store::cold::ColdBudget;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let dir = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4();
        let mut pins = BTreeMap::new();
        pins.insert(
            "release-1".to_string(),
            Pin {
                seq: 3,
                created_ms: 1_700_000_000_000,
                note: Some("baseline".to_string()),
                expires_ms: None,
                warm: true,
                configuration: None,
                text_index: None,
                text_bytes: 0,
            },
        );
        write_file(
            dir.path(),
            id,
            &pins,
            Retention::default(),
            &[],
            CatalogHorizon::default(),
        )
        .unwrap();
        let bytes = std::fs::read(dir.path().join("history.json")).unwrap();

        let plain = decode_file_with(&bytes, id, &mut crate::budgeted::Unlimited).unwrap();
        let options = HistoryOptions::default();
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(1 << 20),
            held: 0,
        })
        .unwrap();
        let controlled = decode_file_with(&bytes, id, &mut budget).unwrap();
        assert_eq!(plain.pins.len(), controlled.pins.len());
        assert_eq!(
            plain.pins["release-1"].seq,
            controlled.pins["release-1"].seq
        );

        let mut tiny = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(16),
            held: 0,
        })
        .unwrap();
        assert!(matches!(
            decode_file_with(&bytes, id, &mut tiny),
            Err(Error::BudgetExceeded(_))
        ));

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_opts = HistoryOptions {
            cancel: Some(cancel.clone()),
            deadline: None,
        };
        let mut cancelled = ColdBudget::new(ReadLimit {
            options: &cancel_opts,
            memory: None,
            held: 0,
        })
        .unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            decode_file_with(&bytes, id, &mut cancelled),
            Err(Error::Cancelled)
        ));

        struct SwitchTimeout(AtomicBool);
        impl ReadControl for SwitchTimeout {
            fn check_read(&self) -> Result<()> {
                if self.0.load(Ordering::Relaxed) {
                    Err(Error::Timeout)
                } else {
                    Ok(())
                }
            }

            fn temporary(&self, memory_bytes: u64) -> Result<crate::access::Preparation> {
                crate::access::Preparation::new(crate::task::Control::none(), memory_bytes)
            }
        }
        let timeout = SwitchTimeout(AtomicBool::new(false));
        let mut timed_out = ColdBudget::new(ReadLimit {
            options: &timeout,
            memory: None,
            held: 0,
        })
        .unwrap();
        timeout.0.store(true, Ordering::Relaxed);
        assert!(matches!(
            decode_file_with(&bytes, id, &mut timed_out),
            Err(Error::Timeout)
        ));
        assert_eq!(timed_out.used(), 0);
    }

    #[test]
    fn a_blocked_flight_waiter_rechecks_its_stop_at_the_gate() {
        let flight = Flight::default();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let held = flight.gate.lock();
            scope.spawn(|| {
                let mut first = true;
                let r = flight.wait(|| {
                    if std::mem::take(&mut first) {
                        Ok(())
                    } else {
                        Err(Error::Cancelled)
                    }
                });
                tx.send(matches!(r, Err(Error::Cancelled))).unwrap();
            });
            let result = rx.recv_timeout(std::time::Duration::from_secs(3));
            drop(held);
            assert_eq!(result, Ok(true));
        });
    }

    /// A no-wait reader reads a flight's outcome, and its leader settles it, while a
    /// waiter holds the flight's gate between its check and its sleep: neither parks.
    #[test]
    fn a_flight_settles_and_reads_without_waiting_for_its_waiters() {
        let flight = Arc::new(Flight::default());
        let held = flight.gate.lock();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let f = flight.clone();
            scope.spawn(move || {
                let before = f.settled().is_none();
                f.settle(FlightOutcome::Failed, false, true);
                let after = matches!(f.settled(), Some(FlightOutcome::Failed));
                let _ = tx.send((before, after));
            });
            let (before, after) = rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("settling and reading never wait for the gate");
            assert!(before && after);
            drop(held);
        });
        // a waiter sleeping on the flight wakes once it settles
        let flight = Arc::new(Flight::default());
        std::thread::scope(|scope| {
            let f = flight.clone();
            let waiter = scope.spawn(move || f.wait(|| Ok(())));
            std::thread::sleep(std::time::Duration::from_millis(30));
            flight.settle(FlightOutcome::Failed, false, false);
            assert!(matches!(
                waiter.join().unwrap().unwrap(),
                FlightOutcome::Failed
            ));
        });
    }

    #[test]
    fn only_waiting_history_leaders_notify_the_parking_queue() {
        for no_wait in [true, false] {
            let flight = Flight::default();
            let (ready, registered) = std::sync::mpsc::channel();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let mut gate = flight.gate.lock();
                    ready.send(()).unwrap();
                    flight.done.wait(&mut gate);
                });
                registered.recv().unwrap();
                // Acquiring the gate now proves the waiter entered the queue.
                let _gate = flight.gate.lock();
                flight.settle(FlightOutcome::Failed, false, no_wait);
                assert!(matches!(flight.settled(), Some(FlightOutcome::Failed)));
                assert_eq!(flight.done.notify_one(), no_wait);
            });
        }
    }

    /// A flight that stays in the table after it settled holds its state only weakly:
    /// it is shared while someone holds it, and the table keeps nothing alive after.
    #[test]
    fn a_retained_flight_keeps_only_a_completion_record() {
        let store = crate::store::Store::in_memory(Default::default());
        let snap = store.snapshot();
        let strong = Arc::strong_count(&snap);
        let flight = Flight::default();
        flight.settle(FlightOutcome::Built(snap.clone()), true, true);
        assert_eq!(
            Arc::strong_count(&snap),
            strong,
            "the flight holds no strong reference"
        );
        match flight.settled() {
            Some(FlightOutcome::Built(s)) => assert!(Arc::ptr_eq(&s, &snap)),
            _ => panic!("shared while held"),
        }
        drop(snap);
        drop(store);
        assert!(matches!(flight.settled(), Some(FlightOutcome::Failed)));
        // a flight retired from the table holds its state for the waiters that hold it
        let store = crate::store::Store::in_memory(Default::default());
        let snap = store.snapshot();
        let flight = Flight::default();
        flight.settle(FlightOutcome::Built(snap.clone()), false, false);
        let weak = Arc::downgrade(&snap);
        drop(snap);
        drop(store);
        assert!(weak.upgrade().is_some());
        assert!(matches!(flight.settled(), Some(FlightOutcome::Built(_))));
    }
}
