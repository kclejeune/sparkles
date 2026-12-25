//! Store wiring for the unified retained-position, replay fence, and write/publication
//! baseline contract (Wave D item 2: history `52`, replication `74`, CDC/outbox `467`/`339`,
//! and write baseline `X06`/`600`/`1490`/`996`/`421`).
//!
//! # Lock order and hot-path cost
//!
//! - Ordinary writes (`Store::publish_committed`, `store/group.rs`) never acquire
//!   `replay_fences.state`. In-memory writes with retention windows disabled and no
//!   active fences check one `AtomicBool` (`replay_fences.has_any()`) before consulting
//!   the clock or loading the `ArcSwap` fence view.
//! - `HistoryState::needed` reads only the lock-free `ArcSwap<ReplayFenceSnapshot>`, and
//!   `ChangeLog::enforce_locked` reads only the shared `AtomicU64` floor (`u64::MAX` when
//!   no fence is active).
//! - Lock order across the store is strictly:
//!   `writer` -> `replay_fences.state` -> `history` / `mem_history` / `changelog` -> `catalog`.
//!   Fence admission never acquires `writer`; destructive in-memory settlement acquires
//!   `writer` only after releasing `replay_fences.state`.
//! - Fence acquisition and renewal sample the clock under `replay_fences.state`, publish
//!   tentative protection before verifying full contiguous replay-suffix readability
//!   under retention locks, and roll back if verification fails or the fence TTL elapsed
//!   during admission.

use super::changelog::UnrecordedReason;
use super::changes::{ChangesOptions, CommitChanges};
use super::commit_stats::CommitMetrics;
use super::*;
use crate::commit::WritePathMode;
use crate::history::replay::{
    GapKind, MAX_REPLAY_FENCES, PositionEpoch, ReplayCursor, ReplayDomain, ReplayFenceSummary,
    ReplayGap, ReplayPolicy, ReplayRefusal, ReplaySource, ReplayToken, ResumeDecision,
    RetainedPosition, RetainedWindow, valid_fence_label,
};
use std::collections::BTreeMap;

/// An active retention fence pinning history and change-log retention for a replay
/// consumer (history feed, outbox/CDC connector, or replica).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayFence {
    pub id: uuid::Uuid,
    pub domain: ReplayDomain,
    pub label: String,
    pub pinned_commit: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_seq: Option<u64>,
    pub created_ms: i64,
    pub updated_ms: i64,
    /// Optional expiry instant (milliseconds since Unix epoch) preventing abandoned
    /// consumers from pinning disk indefinitely.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<i64>,
}

/// Lock-free snapshot of active replay fences read by `HistoryState::needed` and
/// `Store::publication_baseline`.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReplayFenceSnapshot {
    entries: Vec<(u64, String, Option<i64>)>,
}

impl ReplayFenceSnapshot {
    fn from_records<'a>(fences: impl Iterator<Item = &'a ReplayFence>) -> Self {
        let mut entries: Vec<(u64, String, Option<i64>)> = fences
            .map(|f| (f.pinned_commit, f.label.clone(), f.expires_ms))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        Self { entries }
    }

    fn floor_at(&self, now_ms: i64) -> Option<u64> {
        self.entries
            .iter()
            .filter(|(_, _, exp)| exp.is_none_or(|e| e > now_ms))
            .map(|(seq, _, _)| *seq)
            .min()
    }
}

/// Cloneable lock-free handle held by `HistoryState` and `MemHistory` to observe active
/// replay fences without taking any fence mutex.
#[derive(Clone)]
pub(crate) struct ReplayFenceView {
    snapshot: Arc<arc_swap::ArcSwap<ReplayFenceSnapshot>>,
}

impl Default for ReplayFenceView {
    fn default() -> Self {
        Self {
            snapshot: Arc::new(arc_swap::ArcSwap::from_pointee(
                ReplayFenceSnapshot::default(),
            )),
        }
    }
}

#[cfg(test)]
impl ReplayFenceView {
    /// Publish `fences` as `(pinned_commit, expires_ms)` pairs, for history models.
    pub(crate) fn set_for_test(&self, fences: &[(u64, Option<i64>)]) {
        let entries = fences
            .iter()
            .enumerate()
            .map(|(i, (seq, expires))| (*seq, format!("test:{i}"), *expires))
            .collect();
        self.snapshot
            .store(Arc::new(ReplayFenceSnapshot { entries }));
    }
}

impl ReplayFenceView {
    /// Active (unexpired at `now_ms`) `(pinned_commit, label)` pairs.
    pub(crate) fn active_at(&self, now_ms: i64) -> Vec<(u64, String)> {
        let snap = self.snapshot.load();
        snap.entries
            .iter()
            .filter(|(_, _, exp)| exp.is_none_or(|e| e > now_ms))
            .map(|(seq, label, _)| (*seq, label.clone()))
            .collect()
    }

    /// Lowest active pinned commit at `now_ms`.
    pub(crate) fn floor_at(&self, now_ms: i64) -> Option<u64> {
        self.snapshot.load().floor_at(now_ms)
    }

    /// Summary of active fences at `now_ms`.
    pub(crate) fn summary(&self, now_ms: i64) -> ReplayFenceSummary {
        let snap = self.snapshot.load();
        let mut active_fences = 0usize;
        let mut oldest_pinned_commit: Option<u64> = None;
        for (seq, _, exp) in &snap.entries {
            if exp.is_some_and(|e| e <= now_ms) {
                continue;
            }
            active_fences += 1;
            oldest_pinned_commit = Some(oldest_pinned_commit.map_or(*seq, |cur| cur.min(*seq)));
        }
        ReplayFenceSummary {
            active_fences,
            oldest_pinned_commit,
        }
    }
}

/// One WAL-embedded control frame's position inside a generation's `wal.log`.
#[derive(Clone, Copy, Debug)]
pub(super) struct WalControlEntry {
    pub frame_seq: u64,
    pub follows: u64,
    pub commit_seq: u64,
    pub prev_point: super::wal::WalPoint,
}

/// Incremental per-generation control-frame index over `wal.log` so repeated, early, or
/// late control replay pages resume from the last scanned WAL offset without cloning the
/// full entry vector or preparing irrelevant generations.
#[derive(Clone, Debug)]
pub(super) struct GenControlIndex {
    pub base_seq: u64,
    pub dir: std::path::PathBuf,
    /// Highest commit through which this generation has been authenticated as a sealed
    /// generation via `history_generation_with_proven`. Always `None` while live so compaction
    /// never bypasses sealed-generation authentication.
    pub sealed_authenticated_through: Option<u64>,
    pub indexed_point: super::wal::WalPoint,
    pub entries: Vec<WalControlEntry>,
}

/// Per-store registry of live replay retention fences.
pub(crate) struct ReplayFences {
    state: Mutex<BTreeMap<uuid::Uuid, ReplayFence>>,
    view: ReplayFenceView,
    /// Shared with `ChangeLog` so segment pruning respects pinned replay floors without
    /// locking `state` (`u64::MAX` when no fence is active).
    floor: Arc<AtomicU64>,
    /// Fast-path indicator checked by in-memory writes before loading the `ArcSwap` view
    /// or acquiring the clock mutex.
    has_fences: AtomicBool,
    /// Telemetry / regression counters for bounded control-frame scanning.
    control_wal_txns_scanned: AtomicU64,
    control_frames_materialized: AtomicU64,
    control_gens_prepared: AtomicU64,
    control_index_entries_copied: AtomicU64,
    /// Leaf cache of incremental per-generation WAL control indices (never locked while
    /// holding `history`, `writer`, `state`, or `catalog`).
    control_wal_index: Mutex<BTreeMap<u32, GenControlIndex>>,
}

impl Default for ReplayFences {
    fn default() -> Self {
        Self {
            state: Mutex::new(BTreeMap::new()),
            view: ReplayFenceView::default(),
            floor: Arc::new(AtomicU64::new(u64::MAX)),
            has_fences: AtomicBool::new(false),
            control_wal_txns_scanned: AtomicU64::new(0),
            control_frames_materialized: AtomicU64::new(0),
            control_gens_prepared: AtomicU64::new(0),
            control_index_entries_copied: AtomicU64::new(0),
            control_wal_index: Mutex::new(BTreeMap::new()),
        }
    }
}

impl ReplayFences {
    pub(crate) fn view(&self) -> ReplayFenceView {
        self.view.clone()
    }

    pub(crate) fn floor_atomic(&self) -> Arc<AtomicU64> {
        self.floor.clone()
    }

    /// Whether any replay fence is currently published on this store.
    #[inline]
    pub(crate) fn has_any(&self) -> bool {
        self.has_fences.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn record_wal_control_txn(&self) {
        self.control_wal_txns_scanned
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn record_control_frame_materialized(&self) {
        self.control_frames_materialized
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn record_control_gen_prepared(&self) {
        self.control_gens_prepared.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn record_control_index_entries_copied(&self, count: u64) {
        if count > 0 {
            self.control_index_entries_copied
                .fetch_add(count, Ordering::Relaxed);
        }
    }

    pub(crate) fn control_scan_stats(&self) -> (u64, u64) {
        (
            self.control_wal_txns_scanned.load(Ordering::Relaxed),
            self.control_frames_materialized.load(Ordering::Relaxed),
        )
    }

    pub(crate) fn control_gens_prepared(&self) -> u64 {
        self.control_gens_prepared.load(Ordering::Relaxed)
    }

    pub(crate) fn control_index_entries_copied(&self) -> u64 {
        self.control_index_entries_copied.load(Ordering::Relaxed)
    }

    pub(super) fn control_wal_index(&self) -> &Mutex<BTreeMap<u32, GenControlIndex>> {
        &self.control_wal_index
    }

    fn publish_locked(&self, map: &BTreeMap<uuid::Uuid, ReplayFence>, now_ms: i64) {
        let snap = ReplayFenceSnapshot::from_records(map.values());
        let floor = snap.floor_at(now_ms).unwrap_or(u64::MAX);
        let has_any = !snap.entries.is_empty();
        self.view.snapshot.store(Arc::new(snap));
        self.floor.store(floor, Ordering::Release);
        self.has_fences.store(has_any, Ordering::Release);
    }
}

/// Reverts tentative fence publication if readability verification or TTL confirmation
/// fails during [`Store::pin_replay_fence`] or [`Store::advance_replay_fence`].
struct UnpublishedFence<'a> {
    fences: &'a ReplayFences,
    previous_view: Option<Arc<ReplayFenceSnapshot>>,
    previous_floor: u64,
}

impl Drop for UnpublishedFence<'_> {
    fn drop(&mut self) {
        if let Some(prev) = self.previous_view.take() {
            let has_any = !prev.entries.is_empty();
            self.fences.view.snapshot.store(prev);
            self.fences
                .floor
                .store(self.previous_floor, Ordering::Release);
            self.fences.has_fences.store(has_any, Ordering::Release);
        }
    }
}

/// Runs in-memory fence settlement after `replay_fences.state` is released, ensuring
/// opportunistic expiry purges settle memory even on error returns.
struct SettleMemOnDrop<'a> {
    store: &'a Store,
    needed: bool,
}

impl Drop for SettleMemOnDrop<'_> {
    fn drop(&mut self) {
        if self.needed {
            self.store.settle_mem_replay_holds();
        }
    }
}

/// Result of a validated business replay step over [`Store::replay_changes`].
///
/// `replay_changes` delivers business commits only; it never advances
/// `next_cursor.position.control_seq`. Callers tracking control frames inspect
/// `head_position.control_seq` / `control_frames_available` and consume retained control
/// frames through [`Store::replay_control_frames`].
pub struct ReplayPage {
    /// The validated cursor this page started after.
    pub after: ReplayCursor,
    /// The cursor to persist after processing `commits` (unchanged when caught up or
    /// when only control frames are pending).
    pub next_cursor: ReplayCursor,
    /// Encoded opaque token for `next_cursor`.
    pub next_token: ReplayToken,
    /// The store's published head coordinate (including head control watermark) when this
    /// page was read.
    pub head_position: RetainedPosition,
    /// Ordered, contiguous business commits replayed after `after.position.commit_seq`.
    pub commits: Vec<CommitChanges>,
    /// Which storage source actually served `commits` (`None` when caught up or control-only).
    pub source: Option<ReplaySource>,
    /// Whether `next_cursor` has reached `head_position` on both business commits and
    /// tracked control frames.
    pub caught_up: bool,
    /// When business commits are caught up and a verified retained interval of unread
    /// control frames is available after `after.position.control_seq`, holds
    /// `Some((from, through))`.
    pub control_frames_available: Option<(u64, u64)>,
}

/// Result of delivering retained control keyspace frames through
/// [`Store::replay_control_frames`].
pub struct ControlReplayPage {
    /// The validated cursor this page started after.
    pub after: ReplayCursor,
    /// The cursor to persist after processing `frames` (`control_seq` advances only
    /// through frames actually delivered in `frames`).
    pub next_cursor: ReplayCursor,
    /// Encoded opaque token for `next_cursor`.
    pub next_token: ReplayToken,
    /// The store's published head coordinate when this page was read.
    pub head_position: RetainedPosition,
    /// Ordered, contiguous retained control frames delivered after
    /// `after.position.control_seq`, each with `frame.follows <= after.position.commit_seq`.
    pub frames: Vec<crate::control::Frame>,
    /// Whether `next_cursor` has reached `head_position` on both business commits and
    /// control frames.
    pub caught_up: bool,
}

/// Consistent snapshot of the store's write, control, retention-fence and publication
/// baseline (`X06`, `600`, `1490`, `996`, `339`, `421`).
#[derive(Clone, Debug)]
pub struct PublicationBaseline {
    pub position: RetainedPosition,
    pub control_enabled: bool,
    pub control_follows: Option<u64>,
    pub group_commit_enabled: bool,
    pub default_write_mode: WritePathMode,
    pub replay_fences: ReplayFenceSummary,
    pub commit_metrics: CommitMetrics,
}

/// Return the strictly longer (more protective) of two optional fence expiries
/// (`None` means no expiry and dominates any finite deadline).
fn longer_expiry(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (None, _) | (_, None) => None,
        (Some(x), Some(y)) => Some(x.max(y)),
    }
}

/// What change-log metadata [`Store::retained_window_internal`] needs to inspect.
#[derive(Clone, Copy)]
enum ChangelogInspection {
    /// Do not touch the change log.
    None,
    /// Always inspect the change log (subject to `inspect_from..=inspect_to`).
    Always,
    /// Inspect the change log only when `reconstructable` from the same snapshot does not
    /// already cover `after..=through.min(head_commit)`.
    IfUncovered { after: u64, through: u64 },
}

/// High-level request for control-frame metadata inspection resolved against the single
/// C26 §7.1 `(control, snapshot)` pair loaded inside [`Store::retained_window_internal`].
#[derive(Clone, Copy)]
enum ControlInspectionRequest {
    None,
    Full,
    ForCursor { commit_seq: u64, control_seq: u64 },
}

/// What control-frame metadata (never full op payloads) [`Store::inspect_control_metadata`]
/// needs to inspect.
#[derive(Clone, Copy)]
enum ControlInspection {
    /// Do not touch `control.log`, `control.bin`, or WALs (no control tracking or already
    /// caught up at `head_control_seq`).
    None,
    /// Only look up `follows(req_ctrl)` when `req_ctrl < head_ctrl` and
    /// `cursor.commit_seq < head_follows` (stops as soon as `req_ctrl` is located).
    FollowsOnly { req_ctrl: u64 },
    /// Check contiguous retained coverage over `min_seq..=max_seq` (metadata only, no
    /// payload materialization) and optionally check `follows` of `check_follows_of`.
    Coverage {
        min_seq: u64,
        max_seq: u64,
        check_follows_of: Option<u64>,
    },
}

struct ControlMetadata {
    /// `(seq -> follows)` for inspected control frames (no op payloads stored).
    follows_by_seq: BTreeMap<u64, u64>,
    checkpoint: Option<(u64, u64)>,
}

impl ControlMetadata {
    fn empty() -> Self {
        Self {
            follows_by_seq: BTreeMap::new(),
            checkpoint: None,
        }
    }

    fn retained_range(&self, head_ctrl: u64) -> Option<(u64, u64)> {
        if head_ctrl == 0 || !self.follows_by_seq.contains_key(&head_ctrl) {
            return None;
        }
        let mut first = head_ctrl;
        for (&seq, _) in self.follows_by_seq.range(..head_ctrl).rev() {
            if seq + 1 == first {
                first = seq;
            } else {
                break;
            }
        }
        Some((first, head_ctrl))
    }

    fn known_follows(&self, seq: u64, head_ctrl: u64, head_follows: u64) -> Option<u64> {
        if seq == head_ctrl {
            Some(head_follows)
        } else if let Some(&follows) = self.follows_by_seq.get(&seq) {
            Some(follows)
        } else if let Some((ckp_seq, ckp_follows)) = self.checkpoint
            && seq == ckp_seq
        {
            Some(ckp_follows)
        } else {
            None
        }
    }
}

/// Compute maximal ascending uncovered commit sub-ranges of `(pinned_commit + 1)..=head`
/// that are NOT replayable from `covered_ranges` (a commit `s` is replayable from
/// `covered_ranges` iff some `(a, b)` covers both `s - 1` and `s`, i.e. `a < s && s <= b`).
fn uncovered_suffix_ranges(
    pinned_commit: u64,
    head: u64,
    covered_ranges: &[(u64, u64)],
) -> Vec<(u64, u64)> {
    if pinned_commit >= head {
        return Vec::new();
    }
    let start = pinned_commit + 1;
    let mut covered_deltas: Vec<(u64, u64)> = covered_ranges
        .iter()
        .filter_map(|&(a, b)| {
            if b <= a || b < start || a >= head {
                return None;
            }
            Some(((a + 1).max(start), b.min(head)))
        })
        .collect();
    covered_deltas.sort_unstable();
    let mut uncovered = Vec::new();
    let mut cursor = start;
    for (c_from, c_to) in covered_deltas {
        if c_from > cursor {
            uncovered.push((cursor, c_from - 1));
        }
        if c_to >= cursor {
            if c_to >= head {
                return uncovered;
            }
            cursor = c_to + 1;
        }
    }
    if cursor <= head {
        uncovered.push((cursor, head));
    }
    uncovered
}

impl Store {
    /// Current stream epoch for this store, optionally fenced to a caller-supplied
    /// `control_epoch` (such as C26's process boot epoch).
    pub fn position_epoch(&self, control_epoch: Option<u64>) -> PositionEpoch {
        let mut epoch = PositionEpoch::new(self.owner_dataset_id(), self.branch_id());
        if let Some(ce) = control_epoch {
            epoch = epoch.with_control_epoch(ce);
        }
        epoch
    }

    /// Capture the store's current published [`RetainedPosition`].
    ///
    /// Follows C26 §7.1 load ordering: loads the immutable control state *before* the
    /// current data snapshot, so whenever the control keyspace is enabled the returned
    /// `commit_seq` is guaranteed to cover `control_state.follows`.
    pub fn retained_position(&self, control_epoch: Option<u64>) -> RetainedPosition {
        let control = self.control_state();
        let snap = self.snapshot();
        let gen_num = commit::generation_number(&snap.generation.name);
        let mut pos = RetainedPosition::at_commit(self.position_epoch(control_epoch), snap.commit);
        if let Some(ctrl) = control {
            pos = pos.with_control_seq(ctrl.seq);
        }
        if gen_num > 0 {
            pos = pos.with_generation(gen_num);
        }
        pos
    }

    /// Capture a consistent [`PublicationBaseline`] without taking any writer or replay
    /// fence mutex.
    pub fn publication_baseline(&self, control_epoch: Option<u64>) -> PublicationBaseline {
        let control = self.control_state();
        let snap = self.snapshot();
        let gen_num = commit::generation_number(&snap.generation.name);
        let mut position =
            RetainedPosition::at_commit(self.position_epoch(control_epoch), snap.commit);
        if let Some(ctrl) = &control {
            position = position.with_control_seq(ctrl.seq);
        }
        if gen_num > 0 {
            position = position.with_generation(gen_num);
        }
        let group_commit_enabled = self.group_commit_enabled();
        PublicationBaseline {
            position,
            control_enabled: control.is_some(),
            control_follows: control.map(|c| c.follows),
            group_commit_enabled,
            default_write_mode: if group_commit_enabled {
                WritePathMode::GroupCommit
            } else {
                WritePathMode::Serial
            },
            replay_fences: self.replay_fences.view.summary(self.now_ms()),
            commit_metrics: self.commit_metrics(),
        }
    }

    /// Cumulative `(wal_txns_scanned, control_frames_materialized)` during control-frame
    /// replay and inspection (diagnostics / regression tests).
    #[doc(hidden)]
    pub fn control_scan_stats(&self) -> (u64, u64) {
        self.replay_fences.control_scan_stats()
    }

    /// Cumulative number of sealed generations prepared/authenticated during control-frame
    /// WAL inspection (diagnostics / regression tests).
    #[doc(hidden)]
    pub fn control_gens_prepared(&self) -> u64 {
        self.replay_fences.control_gens_prepared()
    }

    /// Cumulative number of `WalControlEntry` items copied out of or appended into the
    /// per-generation WAL control index (diagnostics / regression tests).
    #[doc(hidden)]
    pub fn control_index_entries_copied(&self) -> u64 {
        self.replay_fences.control_index_entries_copied()
    }

    /// Capture a consistent [`RetainedWindow`] of what this store retains right now,
    /// flushing any pending change-log queue first when `inspect_from` falls below the
    /// live head so recently published commits are visible without false gaps.
    pub fn retained_window(
        &self,
        control_epoch: Option<u64>,
        inspect_from: Option<u64>,
    ) -> Result<RetainedWindow> {
        let opts = ChangesOptions::default();
        let (window, _) = self.retained_window_internal(
            control_epoch,
            inspect_from,
            None,
            ChangelogInspection::Always,
            ControlInspectionRequest::Full,
            &opts,
        )?;
        Ok(window)
    }

    /// Read up to `buf.len()` bytes, retrying `Interrupted`, stopping only at EOF, and
    /// propagating every non-EOF I/O error.
    fn read_exact_or_eof(reader: &mut impl std::io::Read, buf: &mut [u8]) -> Result<usize> {
        let mut got = 0usize;
        while got < buf.len() {
            match reader.read(&mut buf[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(got)
    }

    /// Derive `(first_missing, last_missing, missing_count)` inside `min_seq..=max_seq`
    /// directly from the sorted keys already present in `present`, scaling only with
    /// retained keys in range (O(1) when empty) and polling `check()?` cooperatively.
    fn missing_bounds_in_sorted<V>(
        present: &BTreeMap<u64, V>,
        min_seq: u64,
        max_seq: u64,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<(u64, u64, u64)>> {
        check()?;
        if min_seq > max_seq {
            return Ok(None);
        }
        let total = max_seq - min_seq + 1;
        let mut first_missing = min_seq;
        let mut present_count = 0u64;
        for (&k, _) in present.range(min_seq..=max_seq) {
            if present_count & 0xff == 0 {
                check()?;
            }
            present_count += 1;
            if k == first_missing {
                first_missing = first_missing.saturating_add(1);
            }
        }
        if present_count >= total {
            return Ok(None);
        }
        let mut last_missing = max_seq;
        for (steps, (&k, _)) in present.range(min_seq..=max_seq).rev().enumerate() {
            if steps & 0xff == 0 {
                check()?;
            }
            if k == last_missing {
                last_missing -= 1;
            } else {
                break;
            }
        }
        Ok(Some((first_missing, last_missing, total - present_count)))
    }

    /// Streaming equivalent of `control::read_log`'s damaged-record check (spec C26 §7.2):
    /// only zeros may follow a complete damaged record, and no complete valid record may
    /// follow a damaged record at byte `at`. Propagates non-EOF I/O errors and checks
    /// cancellation in bounded 64 KiB chunks.
    fn verify_torn_control_tail(
        mut file: File,
        file_len: u64,
        at: u64,
        complete_end: Option<u64>,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        use std::io::{Seek, SeekFrom};

        const CHUNK: usize = 64 << 10;
        const PREFIX: usize = 8 + 5; // len(4) + crc(4) + frame_version(1) + frame_len(4)

        let corrupt_mid = || {
            Error::Corrupt(format!(
                "control keyspace: {} has a damaged record at byte {at} before later records",
                crate::control::LOG_FILE
            ))
        };

        // 1. After a complete damaged record (`len <= MAX_FRAME && end <= file_len`), any
        //    non-zero trailing byte proves corruption rather than a torn tail.
        let mut buf = vec![0u8; CHUNK];
        if let Some(end) = complete_end
            && end < file_len
        {
            file.seek(SeekFrom::Start(end))?;
            let mut pos = end;
            while pos < file_len {
                check()?;
                let want = ((file_len - pos) as usize).min(buf.len());
                let n = Self::read_exact_or_eof(&mut file, &mut buf[..want])?;
                if n == 0 {
                    break;
                }
                if buf[..n].iter().any(|b| *b != 0) {
                    return Err(corrupt_mid());
                }
                pos += n as u64;
            }
        }

        // 2. Scan `at + 1 .. file_len` with bounded memory for any complete, valid later
        //    record (`later_record` in `control.rs`), verifying CRC in streaming chunks
        //    only when the cheap 13-byte header filter matches.
        let scan_start = at.saturating_add(1);
        if scan_start.saturating_add(PREFIX as u64) > file_len {
            return Ok(());
        }
        let mut window = vec![0u8; CHUNK + PREFIX - 1];
        let mut carry = 0usize;
        let mut scan_pos = scan_start;
        let mut crc_buf = vec![0u8; CHUNK];
        while scan_pos < file_len {
            check()?;
            file.seek(SeekFrom::Start(scan_pos))?;
            let want = ((file_len - scan_pos) as usize).min(CHUNK);
            let n = Self::read_exact_or_eof(&mut file, &mut window[carry..carry + want])?;
            if n == 0 {
                break;
            }
            let total = carry + n;
            let base_offset = scan_pos - carry as u64;
            if total >= PREFIX {
                for off in 0..=(total - PREFIX) {
                    if off & 0xfff == 0 {
                        check()?;
                    }
                    let slice = &window[off..off + PREFIX];
                    let len = u32::from_le_bytes(slice[0..4].try_into().unwrap()) as usize;
                    let p = base_offset + off as u64;
                    let end = p.saturating_add(8).saturating_add(len as u64);
                    if len > 5
                        && len <= crate::control::MAX_FRAME
                        && end <= file_len
                        && slice[8] == crate::control::FRAME_VERSION
                        && u32::from_le_bytes(slice[9..13].try_into().unwrap()) as usize == len
                    {
                        let expected_crc = u32::from_le_bytes(slice[4..8].try_into().unwrap());
                        file.seek(SeekFrom::Start(p + 8))?;
                        let mut crc = flate2::Crc::new();
                        let mut rem = len;
                        while rem > 0 {
                            check()?;
                            let take = rem.min(crc_buf.len());
                            let got = Self::read_exact_or_eof(&mut file, &mut crc_buf[..take])?;
                            if got < take {
                                break;
                            }
                            crc.update(&crc_buf[..got]);
                            rem -= got;
                        }
                        if rem == 0 && crc.sum() == expected_crc {
                            return Err(corrupt_mid());
                        }
                    }
                }
            }
            scan_pos += n as u64;
            let keep = total.min(PREFIX - 1);
            window.copy_within(total - keep..total, 0);
            carry = keep;
        }
        Ok(())
    }

    /// Stream records from `control.log` in ascending sequence order, polling `check`
    /// before each record, stopping as soon as `frame_seq > max_seq` or `visit` returns
    /// `Ok(false)`, and only decoding full frame operations when `need_payload` is true.
    ///
    /// Preserves the `control::read_log` distinction between a torn tail at EOF (stops
    /// cleanly) and a damaged middle record before later records (`Error::Corrupt`), and
    /// propagates all non-EOF I/O errors.
    fn visit_control_log_frames(
        &self,
        min_seq: u64,
        max_seq: u64,
        need_payload: bool,
        check: &mut dyn FnMut() -> Result<()>,
        visit: &mut dyn FnMut(u64, u64, Option<crate::control::Frame>) -> Result<bool>,
    ) -> Result<()> {
        use std::io::BufReader;
        check()?;
        if min_seq > max_seq {
            return Ok(());
        }
        let Some(root) = self.root.as_deref() else {
            return Ok(());
        };
        let log_path = root.join(crate::control::LOG_FILE);
        let file = match File::open(&log_path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let file_len = file.metadata()?.len();
        let mut reader = BufReader::new(file);
        let mut hdr = [0u8; crate::control::LOG_HEADER_BYTES as usize];
        let hdr_got = Self::read_exact_or_eof(&mut reader, &mut hdr)?;
        if hdr_got < hdr.len() || hdr[..8] != crate::control::LOG_MAGIC {
            return Err(Error::Corrupt(format!(
                "control keyspace: {} has no header",
                crate::control::LOG_FILE
            )));
        }
        let version = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
        crate::formats::CONTROL_LOG.check(crate::control::LOG_FILE, version, None)?;
        if hdr[12..16] != [0; 4] {
            return Err(Error::Corrupt(format!(
                "control keyspace: {} header has non-zero reserved bytes",
                crate::control::LOG_FILE
            )));
        }
        let mut at = crate::control::LOG_HEADER_BYTES;
        let mut rec_hdr = [0u8; 8];
        let mut buf: Vec<u8> = Vec::new();
        loop {
            check()?;
            let got = Self::read_exact_or_eof(&mut reader, &mut rec_hdr)?;
            if got == 0 {
                return Ok(());
            }
            if got < 8 {
                return Self::verify_torn_control_tail(
                    reader.into_inner(),
                    file_len,
                    at,
                    None,
                    check,
                );
            }
            let len = u32::from_le_bytes(rec_hdr[..4].try_into().unwrap()) as usize;
            let crc = u32::from_le_bytes(rec_hdr[4..8].try_into().unwrap());
            let end = at.saturating_add(8).saturating_add(len as u64);
            let complete = len <= crate::control::MAX_FRAME && end <= file_len;
            if !complete || len == 0 {
                return Self::verify_torn_control_tail(
                    reader.into_inner(),
                    file_len,
                    at,
                    complete.then_some(end),
                    check,
                );
            }
            buf.resize(len, 0);
            let body_got = Self::read_exact_or_eof(&mut reader, &mut buf)?;
            if body_got < len {
                return Self::verify_torn_control_tail(
                    reader.into_inner(),
                    file_len,
                    at,
                    None,
                    check,
                );
            }
            if crate::commit::crc32_of(&[&buf]) != crc {
                return Self::verify_torn_control_tail(
                    reader.into_inner(),
                    file_len,
                    at,
                    Some(end),
                    check,
                );
            }
            at = end;
            if buf.len() < crate::control::FRAME_HEADER || buf[0] != crate::control::FRAME_VERSION {
                let _ = crate::control::Frame::decode(&buf)?;
            }
            let frame_seq = u64::from_le_bytes(buf[5..13].try_into().unwrap());
            let frame_follows = u64::from_le_bytes(buf[13..21].try_into().unwrap());
            if frame_seq > max_seq {
                return Ok(());
            }
            if frame_seq >= min_seq {
                if need_payload {
                    let frame = crate::control::Frame::decode(&buf)?;
                    self.replay_fences.record_control_frame_materialized();
                    if !visit(frame.seq, frame.follows, Some(frame))? {
                        return Ok(());
                    }
                } else if !visit(frame_seq, frame_follows, None)? {
                    return Ok(());
                }
            }
        }
    }

    /// Stream-verify `control.bin` magic, version, and full SHA-256 digest in bounded
    /// 64 KiB chunks with cooperative `check()?` polling, returning `(seq, follows)`
    /// without allocating or decoding any checkpoint key/value entries.
    fn read_control_checkpoint_meta(
        &self,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<(u64, u64)>> {
        use sha2::Digest;

        check()?;
        let Some(root) = self.root.as_deref() else {
            return Ok(None);
        };
        let ckp_path = root.join(crate::control::CHECKPOINT_FILE);
        let mut file = match File::open(&ckp_path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let file_len = file.metadata()?.len();
        let mut hdr = [0u8; 16];
        let hdr_got = Self::read_exact_or_eof(&mut file, &mut hdr)?;
        if hdr_got < 16 || hdr[..8] != crate::control::CHECKPOINT_MAGIC {
            return Err(Error::Corrupt(format!(
                "control keyspace: {} has no header",
                crate::control::CHECKPOINT_FILE
            )));
        }
        let version = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
        crate::formats::CONTROL_CHECKPOINT.check(crate::control::CHECKPOINT_FILE, version, None)?;
        if file_len < 40 + 32 {
            return Err(Error::Corrupt(format!(
                "control keyspace: {} ends early",
                crate::control::CHECKPOINT_FILE
            )));
        }
        let mut meta = [0u8; 24];
        if Self::read_exact_or_eof(&mut file, &mut meta)? < 24 {
            return Err(Error::Corrupt(format!(
                "control keyspace: {} ends early",
                crate::control::CHECKPOINT_FILE
            )));
        }
        let seq = u64::from_le_bytes(meta[0..8].try_into().unwrap());
        let follows = u64::from_le_bytes(meta[8..16].try_into().unwrap());

        let mut hasher = sha2::Sha256::new();
        hasher.update(hdr);
        hasher.update(meta);
        let mut remaining_body = file_len - 32 - 40;
        let mut chunk = vec![0u8; 64 << 10];
        while remaining_body > 0 {
            check()?;
            let want = (remaining_body as usize).min(chunk.len());
            let got = Self::read_exact_or_eof(&mut file, &mut chunk[..want])?;
            if got < want {
                return Err(Error::Corrupt(format!(
                    "control keyspace: {} ends early",
                    crate::control::CHECKPOINT_FILE
                )));
            }
            hasher.update(&chunk[..got]);
            remaining_body -= got as u64;
        }
        let mut expected_digest = [0u8; 32];
        if Self::read_exact_or_eof(&mut file, &mut expected_digest)? < 32 {
            return Err(Error::Corrupt(format!(
                "control keyspace: {} ends early",
                crate::control::CHECKPOINT_FILE
            )));
        }
        if hasher.finalize().as_slice() != expected_digest {
            return Err(Error::Corrupt(format!(
                "control keyspace: {} fails its digest",
                crate::control::CHECKPOINT_FILE
            )));
        }
        Ok(Some((seq, follows)))
    }

    /// Look up `follows(req_ctrl)` without materializing any frame operation payloads.
    fn control_frame_follows(
        &self,
        head_commit: u64,
        head_ctrl: u64,
        head_follows: u64,
        req_ctrl: u64,
        options: &ChangesOptions,
    ) -> Result<Option<u64>> {
        if req_ctrl == head_ctrl {
            return Ok(Some(head_follows));
        }
        if req_ctrl == 0 || req_ctrl > head_ctrl || self.root.is_none() {
            return Ok(None);
        }
        let mut found: Option<u64> = None;
        self.visit_control_log_frames(
            req_ctrl,
            req_ctrl,
            false,
            &mut || options.check(),
            &mut |seq, follows, _| {
                if seq == req_ctrl {
                    found = Some(follows);
                    return Ok(false);
                }
                Ok(true)
            },
        )?;
        if found.is_some() {
            return Ok(found);
        }
        self.visit_retained_wal_control_frames(
            head_commit,
            head_ctrl,
            head_follows,
            req_ctrl,
            req_ctrl,
            false,
            options,
            &mut |seq, follows, _| {
                if seq == req_ctrl {
                    found = Some(follows);
                    return Ok(false);
                }
                Ok(true)
            },
        )?;
        if found.is_some() {
            return Ok(found);
        }
        if let Some((ckp_seq, ckp_follows)) =
            self.read_control_checkpoint_meta(&mut || options.check())?
            && req_ctrl == ckp_seq
        {
            return Ok(Some(ckp_follows));
        }
        Ok(None)
    }

    /// Inspect control-frame metadata (never op payloads) according to `mode`, stopping
    /// early as soon as all required sequences are located.
    fn inspect_control_metadata(
        &self,
        head_commit: u64,
        head_ctrl: u64,
        head_follows: u64,
        mode: ControlInspection,
        options: &ChangesOptions,
    ) -> Result<ControlMetadata> {
        options.check()?;
        if head_ctrl == 0 || self.root.is_none() {
            return Ok(ControlMetadata::empty());
        }
        match mode {
            ControlInspection::None => Ok(ControlMetadata::empty()),
            ControlInspection::FollowsOnly { req_ctrl } => {
                let mut out = ControlMetadata::empty();
                if let Some(follows) = self.control_frame_follows(
                    head_commit,
                    head_ctrl,
                    head_follows,
                    req_ctrl,
                    options,
                )? {
                    out.follows_by_seq.insert(req_ctrl, follows);
                }
                Ok(out)
            }
            ControlInspection::Coverage {
                min_seq,
                max_seq,
                check_follows_of,
            } => {
                let capped_max = max_seq.min(head_ctrl);
                let capped_min = min_seq.max(1);
                let scan_min = match check_follows_of {
                    Some(req) if req > 0 => capped_min.min(req),
                    _ => capped_min,
                };
                if scan_min > capped_max {
                    return Ok(ControlMetadata::empty());
                }
                let mut out = ControlMetadata::empty();
                self.visit_control_log_frames(
                    scan_min,
                    capped_max,
                    false,
                    &mut || options.check(),
                    &mut |seq, follows, _| {
                        out.follows_by_seq.insert(seq, follows);
                        Ok(true)
                    },
                )?;
                // Compute missing bounds directly from retained keys in `out.follows_by_seq`
                // without iterating `1..=head_ctrl`.
                let mut wal_min: Option<u64> = None;
                let mut wal_max: u64 = 0;
                let mut missing: u64 = 0;
                if let Some(req) = check_follows_of
                    && req > 0
                    && req <= capped_max
                    && !out.follows_by_seq.contains_key(&req)
                {
                    wal_min = Some(req);
                    wal_max = req;
                    missing += 1;
                }
                if let Some((m_min, m_max, m_count)) = Self::missing_bounds_in_sorted(
                    &out.follows_by_seq,
                    capped_min,
                    capped_max,
                    &mut || options.check(),
                )? {
                    wal_min = Some(wal_min.map_or(m_min, |cur| cur.min(m_min)));
                    wal_max = wal_max.max(m_max);
                    missing = missing.saturating_add(m_count);
                }
                if let Some(w_min) = wal_min {
                    self.visit_retained_wal_control_frames(
                        head_commit,
                        head_ctrl,
                        head_follows,
                        w_min,
                        wal_max,
                        false,
                        options,
                        &mut |seq, follows, _| {
                            if out.follows_by_seq.insert(seq, follows).is_none()
                                && ((seq >= capped_min && seq <= capped_max)
                                    || check_follows_of == Some(seq))
                            {
                                missing = missing.saturating_sub(1);
                            }
                            Ok(missing > 0)
                        },
                    )?;
                }
                if let Some(req) = check_follows_of
                    && req > 0
                    && !out.follows_by_seq.contains_key(&req)
                {
                    out.checkpoint = self.read_control_checkpoint_meta(&mut || options.check())?;
                }
                Ok(out)
            }
        }
    }

    fn retained_window_internal(
        &self,
        control_epoch: Option<u64>,
        inspect_from: Option<u64>,
        inspect_to: Option<u64>,
        changelog_mode: ChangelogInspection,
        control_req: ControlInspectionRequest,
        options: &ChangesOptions,
    ) -> Result<(RetainedWindow, Option<ControlMetadata>)> {
        options.check()?;
        // C26 §7.1 load ordering: load control state before data snapshot.
        let control = self.control_state();
        let snap = self.snapshot();
        self.retained_window_from_snapshot(
            control,
            snap,
            control_epoch,
            inspect_from,
            inspect_to,
            changelog_mode,
            control_req,
            options,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn retained_window_from_snapshot(
        &self,
        control: Option<Arc<crate::control::ControlState>>,
        snap: Arc<Snapshot>,
        control_epoch: Option<u64>,
        inspect_from: Option<u64>,
        inspect_to: Option<u64>,
        changelog_mode: ChangelogInspection,
        control_req: ControlInspectionRequest,
        options: &ChangesOptions,
    ) -> Result<(RetainedWindow, Option<ControlMetadata>)> {
        options.check()?;
        let now = self.now_ms();
        let head_commit = snap.commit;
        let gen_num = commit::generation_number(&snap.generation.name);
        let generation = (gen_num > 0).then_some(gen_num);

        // Use metadata-aware ranges for in-memory stores so evicted commit-ring entries
        // are not misclassified as exact-state reconstructable.
        let reconstructable = if let Some(hist) = &self.history {
            hist.lock().reconstructable(gen_num, head_commit)
        } else if let Some(mem) = &self.mem_history {
            let m = mem.lock();
            let cat = self.catalog.lock();
            self.mem_reconstructable_with_metadata(&m, &cat, &snap, head_commit)
        } else {
            vec![(head_commit, head_commit)]
        };

        let control_meta = if let Some(ctrl) = &control
            && ctrl.seq > 0
        {
            let control_mode = match control_req {
                ControlInspectionRequest::None => ControlInspection::None,
                ControlInspectionRequest::Full => ControlInspection::Coverage {
                    min_seq: 1,
                    max_seq: ctrl.seq,
                    check_follows_of: None,
                },
                ControlInspectionRequest::ForCursor {
                    commit_seq,
                    control_seq: req_ctrl,
                } => {
                    if req_ctrl >= ctrl.seq {
                        // Caught up or ahead of head: `control_follows` from `ControlState`
                        // is already in memory, so zero log or WAL inspection is required.
                        ControlInspection::None
                    } else {
                        let check_follows_of = (commit_seq < ctrl.follows).then_some(req_ctrl);
                        if commit_seq >= head_commit {
                            ControlInspection::Coverage {
                                min_seq: req_ctrl.saturating_add(1),
                                max_seq: ctrl.seq,
                                check_follows_of,
                            }
                        } else if let Some(req) = check_follows_of {
                            ControlInspection::FollowsOnly { req_ctrl: req }
                        } else {
                            // `commit_seq >= ctrl.follows` and `follows` is monotonic, so
                            // `follows(req_ctrl) <= ctrl.follows <= commit_seq` without I/O.
                            ControlInspection::None
                        }
                    }
                }
            };
            if matches!(control_mode, ControlInspection::None) {
                None
            } else {
                options.check()?;
                Some(self.inspect_control_metadata(
                    head_commit,
                    ctrl.seq,
                    ctrl.follows,
                    control_mode,
                    options,
                )?)
            }
        } else {
            None
        };
        let control_retained_range = match (&control, &control_meta) {
            (Some(ctrl), Some(cm)) => cm.retained_range(ctrl.seq),
            _ => None,
        };

        let inspect_changelog = match changelog_mode {
            ChangelogInspection::None => false,
            ChangelogInspection::Always => true,
            ChangelogInspection::IfUncovered { after, through } => {
                if after >= head_commit {
                    false
                } else {
                    let target_end = through.min(head_commit);
                    !reconstructable
                        .iter()
                        .any(|(a, b)| *a <= after && target_end <= *b)
                }
            }
        };

        let mut changelog_range = None;
        let mut changelog_gaps = Vec::new();
        if inspect_changelog && let Some(log) = self.changelog.as_ref().filter(|l| l.is_enabled()) {
            options.check()?;
            log.flush(false)?;
            if let Some((first, last)) = log.commit_bounds() {
                let scan_from = inspect_from.unwrap_or(first).max(first);
                let scan_cap = inspect_to.map_or(head_commit, |t| t.min(head_commit));
                let scan_to = scan_cap.min(last);
                // When bounded to a page or captured head, clamp the reported upper range
                // bound to the inspected ceiling so evaluate() never claims gap-free
                // coverage past what unrecorded_in_checked() actually verified.
                let effective_last = if first <= scan_cap {
                    last.min(scan_cap)
                } else {
                    last
                };
                changelog_range = Some((first, effective_last));
                if scan_from <= scan_to {
                    for hole in
                        log.unrecorded_in_checked(scan_from, scan_to, &mut || options.check())?
                    {
                        changelog_gaps.push(ReplayGap {
                            from: hole.from,
                            to: hole.to,
                            kind: match hole.reason {
                                UnrecordedReason::BeforeLog => GapKind::BeforeLog,
                                UnrecordedReason::Gap => GapKind::Gap,
                                UnrecordedReason::Bulk => GapKind::Summary,
                            },
                        });
                    }
                }
            }
        }

        let active_fence_floor = self.replay_fences.view.floor_at(now);

        Ok((
            RetainedWindow {
                epoch: self.position_epoch(control_epoch),
                head_commit,
                head_control_seq: control.as_ref().map(|c| c.seq),
                control_follows: control.as_ref().map(|c| c.follows),
                control_retained_range,
                generation,
                reconstructable,
                changelog_range,
                changelog_gaps,
                active_fence_floor,
            },
            control_meta,
        ))
    }

    /// Pin commit `pinned_commit` (and the contiguous replay suffix through head) under a
    /// bounded retention fence so neither generation GC nor change-log pruning evicts
    /// unread commits while the fence is live and unexpired.
    ///
    /// Re-pinning the same `id` with identical `(domain, label, pinned_commit,
    /// control_seq)` refreshes its expiry (`created: false`) after reverifying that the
    /// pinned replay suffix is still protected and readable.
    /// Re-pinning `id` with different parameters fails with [`Error::Conflict`].
    pub fn pin_replay_fence(
        &self,
        id: uuid::Uuid,
        domain: ReplayDomain,
        label: impl Into<String>,
        pinned_commit: u64,
        control_seq: Option<u64>,
        ttl_ms: Option<u64>,
    ) -> Result<(ReplayFence, bool)> {
        if id.is_nil() {
            return Err(Error::invalid("replay fence id must not be a nil UUID"));
        }
        let label = label.into();
        if !valid_fence_label(&label) {
            return Err(Error::invalid(format!(
                "invalid replay fence label {label:?}"
            )));
        }
        if ttl_ms == Some(0) {
            return Err(Error::invalid("replay fence TTL must be greater than zero"));
        }

        self.failpoint("replay-fence-before-lock");

        // Declared before `map` so any memory settlement runs after `replay_fences.state`
        // is released, including on error returns.
        let mut settle = SettleMemOnDrop {
            store: self,
            needed: false,
        };
        let mut map = self.replay_fences.state.lock();
        // Sample the clock under the fence lock so expiry and renewal linearize cleanly.
        let now = self.now_ms();
        let expires_ms = ttl_ms.map(|ttl| now.saturating_add(ttl.min(i64::MAX as u64) as i64));

        // Opportunistically purge expired fences so capacity accounts only for live ones.
        let mut purged = false;
        map.retain(|_, f| {
            let live = f.expires_ms.is_none_or(|e| e > now);
            if !live {
                purged = true;
            }
            live
        });
        if purged {
            self.replay_fences.publish_locked(&map, now);
            settle.needed = true;
        }

        if let Some(existing) = map.get(&id).cloned() {
            if existing.domain == domain
                && existing.label == label
                && existing.pinned_commit == pinned_commit
                && existing.control_seq == control_seq
            {
                let mut next = map.clone();
                let renewed = next.get_mut(&id).expect("present");
                renewed.updated_ms = now;
                renewed.expires_ms = expires_ms;
                let out = renewed.clone();

                // Preserve the original expiry lifetime while verifying so a concurrent
                // collection cannot drop the original live fence's protection if this
                // shorter-TTL renewal rolls back.
                let mut tentative = map.clone();
                if let Some(fence) = tentative.get_mut(&id) {
                    fence.updated_ms = out.updated_ms;
                    fence.expires_ms = longer_expiry(existing.expires_ms, out.expires_ms);
                }

                let mut undo = UnpublishedFence {
                    fences: &self.replay_fences,
                    previous_view: Some(self.replay_fences.view.snapshot.load_full()),
                    previous_floor: self.replay_fences.floor.load(Ordering::Acquire),
                };
                settle.needed = true;
                self.replay_fences.publish_locked(&tentative, now);
                self.failpoint("replay-fence-before-verify");
                self.verify_replay_pin_readable(domain, pinned_commit, control_seq)?;
                let post_verify = self.now_ms();
                if out.expires_ms.is_some_and(|e| e <= post_verify) {
                    return Err(ReplayRefusal::FenceMissing { fence_id: id }.into_error());
                }
                self.replay_fences.publish_locked(&next, post_verify);
                undo.previous_view = None;
                settle.needed = purged;
                *map = next;
                return Ok((out, false));
            }
            return Err(Error::Conflict(format!(
                "replay fence {id} already pins commit {} for {}",
                existing.pinned_commit, existing.label
            )));
        }

        if map.len() >= MAX_REPLAY_FENCES {
            return Err(Error::Conflict(format!(
                "replay-fence-limit: at most {MAX_REPLAY_FENCES} active fences"
            )));
        }

        let fence = ReplayFence {
            id,
            domain,
            label,
            pinned_commit,
            control_seq,
            created_ms: now,
            updated_ms: now,
            expires_ms,
        };

        // Publish protection before verifying readability, rolling back on refusal or
        // if a short TTL already elapsed during admission. Keep `settle.needed = true`
        // across tentative publication so any write-side in-memory holds captured during
        // the tentative window are trimmed immediately if admission rolls back.
        let mut next = map.clone();
        next.insert(id, fence.clone());
        let mut undo = UnpublishedFence {
            fences: &self.replay_fences,
            previous_view: Some(self.replay_fences.view.snapshot.load_full()),
            previous_floor: self.replay_fences.floor.load(Ordering::Acquire),
        };
        settle.needed = true;
        self.replay_fences.publish_locked(&next, now);

        self.failpoint("replay-fence-before-verify");
        self.verify_replay_pin_readable(domain, pinned_commit, control_seq)?;
        let post_verify = self.now_ms();
        if fence.expires_ms.is_some_and(|e| e <= post_verify) {
            return Err(ReplayRefusal::FenceMissing { fence_id: id }.into_error());
        }

        undo.previous_view = None;
        settle.needed = purged;
        *map = next;
        Ok((fence, true))
    }

    /// Monotonically advance an existing replay fence to `next_commit` (and optional
    /// `next_control_seq`), refreshing its TTL if provided. Refuses backward movement,
    /// expired fences, and advances whose target replay suffix is not readable.
    pub fn advance_replay_fence(
        &self,
        id: uuid::Uuid,
        next_commit: u64,
        next_control_seq: Option<u64>,
        ttl_ms: Option<u64>,
    ) -> Result<ReplayFence> {
        if ttl_ms == Some(0) {
            return Err(Error::invalid("replay fence TTL must be greater than zero"));
        }

        self.failpoint("replay-fence-before-lock");

        let mut settle = SettleMemOnDrop {
            store: self,
            needed: false,
        };
        let mut map = self.replay_fences.state.lock();
        let now = self.now_ms();

        let Some(existing) = map.get(&id).cloned() else {
            return Err(ReplayRefusal::FenceMissing { fence_id: id }.into_error());
        };
        if existing.expires_ms.is_some_and(|e| e <= now) {
            map.remove(&id);
            self.replay_fences.publish_locked(&map, now);
            settle.needed = true;
            return Err(ReplayRefusal::FenceMissing { fence_id: id }.into_error());
        }
        if next_commit < existing.pinned_commit {
            return Err(Error::Conflict(format!(
                "replay fence {id} cannot regress from commit {} to {next_commit}",
                existing.pinned_commit
            )));
        }
        match (existing.control_seq, next_control_seq) {
            (Some(cur), Some(next)) if next < cur => {
                return Err(Error::Conflict(format!(
                    "replay fence {id} cannot regress from control frame {cur} to {next}"
                )));
            }
            (Some(_), None) => {
                return Err(Error::Conflict(format!(
                    "replay fence {id} cannot drop control sequence tracking"
                )));
            }
            _ => {}
        }

        let mut next = map.clone();
        let updated = {
            let fence = next.get_mut(&id).expect("present");
            fence.pinned_commit = next_commit;
            fence.control_seq = next_control_seq;
            fence.updated_ms = now;
            if let Some(ttl) = ttl_ms {
                fence.expires_ms = Some(now.saturating_add(ttl.min(i64::MAX as u64) as i64));
            }
            fence.clone()
        };

        // Tentatively preserve both the stricter old commit floor AND the longer expiry
        // lifetime so a failed or shorter-TTL advance never exposes the original live
        // fence's history to concurrent collection before rollback.
        let mut tentative = map.clone();
        if let Some(fence) = tentative.get_mut(&id) {
            fence.pinned_commit = existing.pinned_commit.min(next_commit);
            fence.updated_ms = updated.updated_ms;
            fence.expires_ms = longer_expiry(existing.expires_ms, updated.expires_ms);
        }

        let mut undo = UnpublishedFence {
            fences: &self.replay_fences,
            previous_view: Some(self.replay_fences.view.snapshot.load_full()),
            previous_floor: self.replay_fences.floor.load(Ordering::Acquire),
        };
        settle.needed = true;
        self.replay_fences.publish_locked(&tentative, now);

        self.failpoint("replay-fence-before-verify");
        self.verify_replay_pin_readable(updated.domain, next_commit, next_control_seq)?;
        let post_verify = self.now_ms();
        if updated.expires_ms.is_some_and(|e| e <= post_verify) {
            return Err(ReplayRefusal::FenceMissing { fence_id: id }.into_error());
        }

        self.replay_fences.publish_locked(&next, post_verify);
        undo.previous_view = None;
        *map = next;
        settle.needed = true;
        Ok(updated)
    }

    /// Release an active replay fence and allow reclaimed generations to be collected.
    pub fn release_replay_fence(&self, id: uuid::Uuid) -> bool {
        let removed = {
            let mut map = self.replay_fences.state.lock();
            let now = self.now_ms();
            let existed = map.remove(&id).is_some();
            if existed {
                self.replay_fences.publish_locked(&map, now);
            }
            existed
        };
        if removed {
            self.settle_mem_replay_holds();
            self.try_collect_history();
        }
        removed
    }

    /// Expire all replay fences whose TTL has elapsed as of the store's current clock.
    pub fn expire_replay_fences(&self) -> Vec<uuid::Uuid> {
        self.expire_replay_fences_at(self.now_ms())
    }

    pub(super) fn expire_replay_fences_at(&self, now_ms: i64) -> Vec<uuid::Uuid> {
        let expired = {
            let mut map = self.replay_fences.state.lock();
            let expired: Vec<uuid::Uuid> = map
                .iter()
                .filter(|(_, f)| f.expires_ms.is_some_and(|e| e <= now_ms))
                .map(|(id, _)| *id)
                .collect();
            if !expired.is_empty() {
                for id in &expired {
                    map.remove(id);
                }
                self.replay_fences.publish_locked(&map, now_ms);
            }
            expired
        };
        if !expired.is_empty() {
            self.settle_mem_replay_holds();
        }
        expired
    }

    /// List currently live (unexpired) replay retention fences on this store.
    pub fn replay_fences(&self) -> Vec<ReplayFence> {
        let map = self.replay_fences.state.lock();
        let now = self.now_ms();
        map.values()
            .filter(|f| f.expires_ms.is_none_or(|e| e > now))
            .cloned()
            .collect()
    }

    /// Verify that no live replay fence depends on the change log as its sole source for
    /// its pinned suffix, returning the fence mutex guard so `set_change_log_settings`
    /// can disable and remove the log atomically with respect to fence admission.
    ///
    /// Caller holds `writer`. Lock order: `writer` -> `replay_fences.state` ->
    /// `history`/`mem_history` -> `catalog`.
    pub(super) fn lock_fences_for_changelog_disable(
        &self,
        head: u64,
    ) -> Result<parking_lot::MutexGuard<'_, BTreeMap<uuid::Uuid, ReplayFence>>> {
        let mut map = self.replay_fences.state.lock();
        let now = self.now_ms();
        let mut purged = false;
        map.retain(|_, f| {
            let live = f.expires_ms.is_none_or(|e| e > now);
            if !live {
                purged = true;
            }
            live
        });
        if purged {
            self.replay_fences.publish_locked(&map, now);
        }
        if map.is_empty() {
            return Ok(map);
        }

        let live = self.snapshot();
        let covered_without_log: Vec<(u64, u64)> = if let Some(hist) = &self.history {
            let current = commit::generation_number(&live.generation.name);
            hist.lock().reconstructable(current, head)
        } else if let Some(mem) = &self.mem_history {
            let m = mem.lock();
            let cat = self.catalog.lock();
            self.mem_reconstructable_with_metadata(&m, &cat, &live, head)
        } else {
            vec![(head, head)]
        };

        for fence in map.values() {
            let uncovered =
                uncovered_suffix_ranges(fence.pinned_commit, head, &covered_without_log);
            if !uncovered.is_empty() {
                return Err(Error::Conflict(format!(
                    "replay-fence-active: cannot disable change log while replay fence {} ({}) depends on it for commit {}",
                    fence.id, fence.label, fence.pinned_commit
                )));
            }
        }
        Ok(map)
    }

    fn validate_live_fence_for_cursor(&self, cursor: &ReplayCursor) -> Result<()> {
        let Some(fence_id) = cursor.fence_id else {
            return Ok(());
        };
        let map = self.replay_fences.state.lock();
        let now = self.now_ms();
        let Some(fence) = map
            .get(&fence_id)
            .filter(|f| f.expires_ms.is_none_or(|e| e > now))
        else {
            return Err(ReplayRefusal::FenceMissing { fence_id }.into_error());
        };
        if fence.domain != cursor.domain {
            return Err(ReplayRefusal::FenceDomainMismatch {
                fence_id,
                fence_domain: fence.domain,
                cursor_domain: cursor.domain,
            }
            .into_error());
        }
        if cursor.position.commit_seq < fence.pinned_commit {
            return Err(ReplayRefusal::FenceFloorAdvanced {
                fence_id,
                fence_commit: fence.pinned_commit,
                cursor_commit: cursor.position.commit_seq,
            }
            .into_error());
        }
        if let Some(fence_ctrl) = fence.control_seq
            && cursor.position.control_seq.is_none_or(|c| c < fence_ctrl)
        {
            return Err(ReplayRefusal::FenceControlAdvanced {
                fence_id,
                fence_control_seq: fence_ctrl,
                cursor_control_seq: cursor.position.control_seq,
            }
            .into_error());
        }
        Ok(())
    }

    fn check_control_coordinate_consistency(
        cursor: &ReplayCursor,
        window: &RetainedWindow,
        control_meta: Option<&ControlMetadata>,
    ) -> Result<()> {
        let Some(req_ctrl) = cursor.position.control_seq else {
            return Ok(());
        };
        let (Some(head_ctrl), Some(head_follows)) =
            (window.head_control_seq, window.control_follows)
        else {
            return Ok(());
        };
        if req_ctrl > head_ctrl {
            return Ok(());
        }
        let known_follows = match control_meta {
            Some(cm) => cm.known_follows(req_ctrl, head_ctrl, head_follows),
            None if req_ctrl == head_ctrl => Some(head_follows),
            None => None,
        };
        if let Some(follows) = known_follows
            && cursor.position.commit_seq < follows
        {
            return Err(ReplayRefusal::ControlCoordinateMismatch {
                commit_seq: cursor.position.commit_seq,
                control_seq: req_ctrl,
                required_commit_seq: follows,
            }
            .into_error());
        }
        Ok(())
    }

    /// Validate `cursor` against this store's current [`RetainedWindow`] and active
    /// fences under `policy`.
    pub fn validate_replay_cursor(
        &self,
        cursor: &ReplayCursor,
        policy: &ReplayPolicy,
        control_epoch: Option<u64>,
    ) -> Result<ResumeDecision> {
        cursor.validate()?;
        if policy.require_live_fence {
            self.validate_live_fence_for_cursor(cursor)?;
        }
        let inspect_from = Some(cursor.position.commit_seq.saturating_add(1));
        let control_req = match cursor.position.control_seq {
            Some(control_seq) => ControlInspectionRequest::ForCursor {
                commit_seq: cursor.position.commit_seq,
                control_seq,
            },
            None => ControlInspectionRequest::None,
        };
        let changelog_mode = if policy.require_exact_state {
            ChangelogInspection::None
        } else {
            ChangelogInspection::Always
        };
        let opts = ChangesOptions::default();
        let (window, control_meta) = self.retained_window_internal(
            control_epoch,
            inspect_from,
            None,
            changelog_mode,
            control_req,
            &opts,
        )?;
        Self::check_control_coordinate_consistency(cursor, &window, control_meta.as_ref())?;
        window
            .evaluate(cursor, policy)
            .map_err(ReplayRefusal::into_error)
    }

    /// Replay a bounded page of business changes using the unified [`ReplayCursor`]
    /// contract. Validates lineage/epoch/domain/scope, refuses pruned positions,
    /// disallowed gaps and nonzero intra-commit ordinals, strictly honors the selected
    /// source and `max_quads` budget, and returns an encoded [`ReplayToken`] for the
    /// next business position.
    ///
    /// Because this method delivers business commits only, it never advances
    /// `next_cursor.position.control_seq`. Callers tracking control frames read retained
    /// control frames through [`Store::replay_control_frames`].
    pub fn replay_changes(
        &self,
        cursor: &ReplayCursor,
        options: &ChangesOptions,
        policy: &ReplayPolicy,
        control_epoch: Option<u64>,
    ) -> Result<ReplayPage> {
        options.check()?;
        cursor.validate()?;
        Self::check_change_feed_triple_admission(options)?;
        // Bound the replay head BEFORE evaluating family evidence visibility (matching
        // `Store::changes` and C26 §7.1 control-before-data load ordering). Both WAL and
        // change-log readers stay bounded by `snap.commit` (`window.head_commit`).
        let control = self.control_state();
        let snap = self.snapshot();
        self.check_change_feed_evidence_admission(options)?;
        if policy.require_live_fence {
            self.validate_live_fence_for_cursor(cursor)?;
        }

        let after = cursor.position.commit_seq;
        let max_commits = options.max_commits.max(1) as u64;
        let inspect_from = after.saturating_add(1);
        let inspect_to = after.saturating_add(max_commits);

        let changelog_mode = if policy.require_exact_state {
            ChangelogInspection::None
        } else {
            ChangelogInspection::IfUncovered {
                after,
                through: inspect_to,
            }
        };
        let control_req = match cursor.position.control_seq {
            Some(control_seq) => ControlInspectionRequest::ForCursor {
                commit_seq: after,
                control_seq,
            },
            None => ControlInspectionRequest::None,
        };
        let (window, control_meta) = self.retained_window_from_snapshot(
            control,
            snap,
            control_epoch,
            Some(inspect_from),
            Some(inspect_to),
            changelog_mode,
            control_req,
            options,
        )?;
        Self::check_control_coordinate_consistency(cursor, &window, control_meta.as_ref())?;
        let decision = window
            .evaluate(cursor, policy)
            .map_err(ReplayRefusal::into_error)?;
        let head_position = window.head_position();

        self.failpoint("replay-after-validate");

        match decision {
            ResumeDecision::CaughtUp { position } => {
                let next_token = cursor.encode_token()?;
                Ok(ReplayPage {
                    after: cursor.clone(),
                    next_cursor: cursor.clone(),
                    next_token,
                    head_position: position,
                    commits: Vec::new(),
                    source: None,
                    caught_up: true,
                    control_frames_available: None,
                })
            }
            ResumeDecision::ReplayControl {
                from_control_seq,
                through_control_seq,
                business_head: _,
            } => {
                // Do NOT advance control_seq here: this entry point does not deliver
                // control frame payloads. Preserve the last processed control sequence
                // and expose the head watermark plus verified retained control interval.
                let next_token = cursor.encode_token()?;
                Ok(ReplayPage {
                    after: cursor.clone(),
                    next_cursor: cursor.clone(),
                    next_token,
                    head_position,
                    commits: Vec::new(),
                    source: None,
                    caught_up: false,
                    control_frames_available: Some((from_control_seq, through_control_seq)),
                })
            }
            ResumeDecision::Replay {
                from_commit,
                through_commit,
                source,
            } => {
                let span = (through_commit - from_commit + 1).min(usize::MAX as u64) as usize;
                let bounded_opts = ChangesOptions {
                    max_commits: options.max_commits.max(1).min(span),
                    ..options.clone()
                };
                let target_last = through_commit
                    .min(window.head_commit)
                    .min(after.saturating_add(bounded_opts.max_commits as u64));

                let commits = match source {
                    ReplaySource::RetainedGenerations => self.replay_page_from_generations(
                        after,
                        target_last,
                        &bounded_opts,
                        policy.allow_summary_commits,
                    )?,
                    ReplaySource::ChangeLog => {
                        match self.replay_page_from_changelog(
                            after,
                            target_last,
                            &bounded_opts,
                            policy.allow_summary_commits,
                        )? {
                            Some(commits) => commits,
                            None => {
                                return Err(ReplayRefusal::PositionPruned {
                                    requested_commit: from_commit,
                                    oldest_retained: window.oldest_retained_commit(),
                                    head_commit: window.head_commit,
                                    reconstructable: window.reconstructable,
                                }
                                .into_error());
                            }
                        }
                    }
                };

                // Strictly verify non-empty, contiguous business commit sequences before
                // issuing any advanced resume token.
                if commits.is_empty() {
                    return Err(ReplayRefusal::PositionPruned {
                        requested_commit: from_commit,
                        oldest_retained: window.oldest_retained_commit(),
                        head_commit: window.head_commit,
                        reconstructable: window.reconstructable,
                    }
                    .into_error());
                }
                for (idx, cc) in commits.iter().enumerate() {
                    let expected_seq = after + 1 + idx as u64;
                    if cc.commit.seq != expected_seq {
                        return Err(ReplayRefusal::PositionPruned {
                            requested_commit: expected_seq,
                            oldest_retained: window.oldest_retained_commit(),
                            head_commit: window.head_commit,
                            reconstructable: window.reconstructable,
                        }
                        .into_error());
                    }
                    if !policy.allow_summary_commits && !cc.complete() {
                        return Err(ReplayRefusal::GapDetected {
                            from_commit: cc.commit.seq,
                            to_commit: cc.commit.seq,
                            reason: GapKind::Summary,
                            head_commit: window.head_commit,
                            reconstructable: window.reconstructable,
                        }
                        .into_error());
                    }
                }

                let last_seq = commits.last().expect("non-empty").commit.seq;
                let mut next_pos = cursor.position;
                next_pos.commit_seq = last_seq;
                next_pos.generation = head_position.generation;
                next_pos.event_ordinal = 0;
                // Preserve cursor.position.control_seq unchanged: business replay never
                // acknowledges control frames it did not deliver.
                let next_cursor = cursor.advance_to(next_pos)?;
                let next_token = next_cursor.encode_token()?;
                let caught_up = next_cursor.position.commit_seq >= head_position.commit_seq
                    && match (next_cursor.position.control_seq, head_position.control_seq) {
                        (Some(c), Some(h)) => c >= h,
                        _ => true,
                    };
                Ok(ReplayPage {
                    after: cursor.clone(),
                    next_cursor,
                    next_token,
                    head_position,
                    commits,
                    source: Some(source),
                    caught_up,
                    control_frames_available: None,
                })
            }
        }
    }

    /// Replay up to `max_frames` retained control keyspace frames after
    /// `cursor.position.control_seq`, delivering only contiguous frames whose
    /// `frame.follows <= cursor.position.commit_seq` and advancing
    /// `next_cursor.position.control_seq` strictly to the last delivered frame.
    ///
    /// Refuses with [`Error::HistoryGone`] when the next required control frame was
    /// discarded (for example by `checkpoint_control` during compaction or on an
    /// in-memory store without a retained control frame log).
    pub fn replay_control_frames(
        &self,
        cursor: &ReplayCursor,
        max_frames: usize,
        policy: &ReplayPolicy,
        control_epoch: Option<u64>,
    ) -> Result<ControlReplayPage> {
        self.replay_control_frames_with_options(
            cursor,
            max_frames,
            &ChangesOptions::default(),
            policy,
            control_epoch,
        )
    }

    /// Like [`Self::replay_control_frames`], polling cooperative cancellation and
    /// deadline controls from `options` throughout `control.log` and WAL scans.
    pub fn replay_control_frames_with_options(
        &self,
        cursor: &ReplayCursor,
        max_frames: usize,
        options: &ChangesOptions,
        policy: &ReplayPolicy,
        control_epoch: Option<u64>,
    ) -> Result<ControlReplayPage> {
        options.check()?;
        cursor.validate()?;
        if policy.require_live_fence {
            self.validate_live_fence_for_cursor(cursor)?;
        }
        let Some(req_ctrl) = cursor.position.control_seq else {
            return Err(Error::invalid(
                "control frame replay requires a cursor with controlSeq",
            ));
        };
        // Capture head state without scanning any control log or WAL yet; caught-up
        // cursors and invalid headers return immediately with zero control I/O.
        let (window, _) = self.retained_window_internal(
            control_epoch,
            None,
            None,
            ChangelogInspection::None,
            ControlInspectionRequest::None,
            options,
        )?;
        // Enforce domain, stream identity, epoch, scope digest, event_ordinal == 0,
        // head bounds and control_follows consistency.
        if let Some(expected) = policy.expected_domain
            && cursor.domain != expected
        {
            return Err(ReplayRefusal::DomainMismatch {
                expected,
                got: cursor.domain,
            }
            .into_error());
        }
        if cursor.position.epoch.dataset_id != window.epoch.dataset_id {
            return Err(ReplayRefusal::DatasetMismatch {
                expected: window.epoch.dataset_id,
                got: cursor.position.epoch.dataset_id,
            }
            .into_error());
        }
        if cursor.position.epoch.branch_id != window.epoch.branch_id {
            return Err(ReplayRefusal::BranchMismatch {
                expected: window.epoch.branch_id,
                got: cursor.position.epoch.branch_id,
            }
            .into_error());
        }
        if cursor.position.epoch.lineage_id != window.epoch.lineage_id {
            return Err(ReplayRefusal::LineageMismatch {
                expected: window.epoch.lineage_id,
                got: cursor.position.epoch.lineage_id,
            }
            .into_error());
        }
        if policy.require_control_epoch {
            if window.epoch.control_epoch.is_none()
                || cursor.position.epoch.control_epoch != window.epoch.control_epoch
            {
                return Err(ReplayRefusal::ControlEpochMismatch {
                    expected: window.epoch.control_epoch,
                    got: cursor.position.epoch.control_epoch,
                }
                .into_error());
            }
        } else if cursor.position.epoch.control_epoch != window.epoch.control_epoch {
            return Err(ReplayRefusal::ControlEpochMismatch {
                expected: window.epoch.control_epoch,
                got: cursor.position.epoch.control_epoch,
            }
            .into_error());
        }
        if let Some(expected_digest) = &policy.expected_resume_digest
            && cursor.resume_digest.as_deref() != Some(expected_digest.as_str())
        {
            return Err(ReplayRefusal::ScopeDigestMismatch.into_error());
        }
        if cursor.position.event_ordinal != 0 {
            return Err(ReplayRefusal::UnsupportedEventOrdinal {
                event_ordinal: cursor.position.event_ordinal,
            }
            .into_error());
        }
        if cursor.position.commit_seq > window.head_commit {
            return Err(ReplayRefusal::AheadOfHead {
                requested_commit: cursor.position.commit_seq,
                head_commit: window.head_commit,
            }
            .into_error());
        }
        let Some(head_ctrl) = window.head_control_seq else {
            return Err(ReplayRefusal::ControlUnavailable.into_error());
        };
        let head_follows = window.control_follows.unwrap_or(0);
        if req_ctrl > head_ctrl {
            return Err(ReplayRefusal::ControlAheadOfHead {
                requested_control_seq: req_ctrl,
                head_control_seq: Some(head_ctrl),
            }
            .into_error());
        }
        if req_ctrl == head_ctrl && cursor.position.commit_seq < head_follows {
            return Err(ReplayRefusal::ControlCoordinateMismatch {
                commit_seq: cursor.position.commit_seq,
                control_seq: req_ctrl,
                required_commit_seq: head_follows,
            }
            .into_error());
        }

        let head_position = window.head_position();
        if req_ctrl == head_ctrl {
            let next_token = cursor.encode_token()?;
            return Ok(ControlReplayPage {
                after: cursor.clone(),
                next_cursor: cursor.clone(),
                next_token,
                head_position,
                frames: Vec::new(),
                caught_up: cursor.position.commit_seq >= window.head_commit,
            });
        }

        // Verify `follows(req_ctrl) <= cursor.commit_seq` only when `cursor.commit_seq`
        // lags `head_follows` (monotonicity guarantees it otherwise with zero I/O).
        if cursor.position.commit_seq < head_follows
            && let Some(follows) = self.control_frame_follows(
                window.head_commit,
                head_ctrl,
                head_follows,
                req_ctrl,
                options,
            )?
            && cursor.position.commit_seq < follows
        {
            return Err(ReplayRefusal::ControlCoordinateMismatch {
                commit_seq: cursor.position.commit_seq,
                control_seq: req_ctrl,
                required_commit_seq: follows,
            }
            .into_error());
        }

        // Bound frame materialization strictly to the requested page window
        // `target_from..=target_to` (at most `max_frames.max(1)` frames).
        let limit = max_frames.max(1);
        let target_from = req_ctrl.saturating_add(1);
        let target_to = req_ctrl.saturating_add(limit as u64).min(head_ctrl);
        let target_count = (target_to - target_from + 1) as usize;
        let mut page_frames: BTreeMap<u64, crate::control::Frame> = BTreeMap::new();

        self.visit_control_log_frames(
            target_from,
            target_to,
            true,
            &mut || options.check(),
            &mut |seq, _follows, frame| {
                if let Some(f) = frame {
                    page_frames.insert(seq, f);
                }
                Ok(page_frames.len() < target_count)
            },
        )?;

        // Only scan retained WALs for the exact sub-range of target sequences still
        // missing after `control.log`, stopping immediately once all are found.
        if page_frames.len() < target_count
            && let Some((w_min, wal_max, _)) =
                Self::missing_bounds_in_sorted(&page_frames, target_from, target_to, &mut || {
                    options.check()
                })?
        {
            self.visit_retained_wal_control_frames(
                window.head_commit,
                head_ctrl,
                head_follows,
                w_min,
                wal_max,
                true,
                options,
                &mut |seq, _follows, frame| {
                    if let Some(f) = frame {
                        page_frames.insert(seq, f);
                    }
                    Ok(page_frames.len() < target_count)
                },
            )?;
        }

        let mut delivered = Vec::with_capacity(limit.min(page_frames.len()));
        for seq in target_from..=target_to {
            if delivered.len() & 0xff == 0 {
                options.check()?;
            }
            let Some(frame) = page_frames.remove(&seq) else {
                if delivered.is_empty() {
                    return Err(ReplayRefusal::ControlPruned {
                        requested_control_seq: seq,
                        oldest_retained_control_seq: None,
                        head_control_seq: head_ctrl,
                        head_commit: window.head_commit,
                        reconstructable: window.reconstructable,
                    }
                    .into_error());
                }
                break;
            };
            // Never deliver a control frame whose business dependency has not been
            // reached by the consumer's business commit cursor.
            if frame.follows > cursor.position.commit_seq {
                break;
            }
            delivered.push(frame);
            if delivered.len() >= limit {
                break;
            }
        }

        let next_cursor = if let Some(last_frame) = delivered.last() {
            let mut next_pos = cursor.position;
            next_pos.control_seq = Some(last_frame.seq);
            next_pos.generation = head_position.generation;
            next_pos.event_ordinal = 0;
            cursor.advance_to(next_pos)?
        } else {
            cursor.clone()
        };
        let next_token = next_cursor.encode_token()?;
        let caught_up = next_cursor.position.commit_seq >= head_position.commit_seq
            && next_cursor
                .position
                .control_seq
                .is_some_and(|c| c >= head_ctrl);
        Ok(ControlReplayPage {
            after: cursor.clone(),
            next_cursor,
            next_token,
            head_position,
            frames: delivered,
            caught_up,
        })
    }

    fn verify_changelog_covers_uncovered(
        &self,
        uncovered: &[(u64, u64)],
        allow_summary: bool,
        head: u64,
        reconstructable: Vec<(u64, u64)>,
    ) -> Result<()> {
        let Some(log) = self.changelog.as_ref().filter(|l| l.is_enabled()) else {
            let first_missing = uncovered[0].0;
            return Err(ReplayRefusal::PositionPruned {
                requested_commit: first_missing,
                oldest_retained: reconstructable.first().map(|(a, _)| *a),
                head_commit: head,
                reconstructable,
            }
            .into_error());
        };
        log.flush(false)?;
        let oldest_log = log.commit_bounds().map(|(first, _)| first);
        for &(from, to) in uncovered {
            for hole in log.unrecorded_in(from, to)? {
                match hole.reason {
                    UnrecordedReason::BeforeLog => {
                        let oldest = match (reconstructable.first().map(|(a, _)| *a), oldest_log) {
                            (Some(a), Some(b)) => Some(a.min(b)),
                            (a, b) => a.or(b),
                        };
                        return Err(ReplayRefusal::PositionPruned {
                            requested_commit: hole.from,
                            oldest_retained: oldest,
                            head_commit: head,
                            reconstructable,
                        }
                        .into_error());
                    }
                    UnrecordedReason::Gap => {
                        return Err(ReplayRefusal::GapDetected {
                            from_commit: hole.from,
                            to_commit: hole.to,
                            reason: GapKind::Gap,
                            head_commit: head,
                            reconstructable,
                        }
                        .into_error());
                    }
                    UnrecordedReason::Bulk if !allow_summary => {
                        return Err(ReplayRefusal::GapDetected {
                            from_commit: hole.from,
                            to_commit: hole.to,
                            reason: GapKind::Summary,
                            head_commit: head,
                            reconstructable,
                        }
                        .into_error());
                    }
                    UnrecordedReason::Bulk => {}
                }
            }
        }
        Ok(())
    }

    fn mem_state_for_promotion(
        m: &crate::history::MemHistory,
        live: &Snapshot,
        seq: u64,
    ) -> Option<Arc<Snapshot>> {
        if seq == live.commit {
            return Some(Arc::new(super::mem_history::past(live)));
        }
        if let Some((_, s)) = m.branch_bases.get(&seq) {
            return Some(s.clone());
        }
        if let Some((_, s)) = m.held.get(&seq) {
            return Some(s.clone());
        }
        if let Some((_, s)) = m.replay_held.get(&seq) {
            return Some(s.clone());
        }
        if let Ok(i) = m.window.binary_search_by_key(&seq, |s| s.commit) {
            return Some(m.window[i].clone());
        }
        m.pins
            .values()
            .find(|(_, s)| s.commit == seq)
            .map(|(_, s)| s.clone())
    }

    /// Compute ascending disjoint ranges of in-memory commits that have both a retained
    /// state and retained `CommitInfo` metadata. Uses membership in the enumerated state
    /// collections directly (never calling linear `MemHistory::get` per snapshot).
    fn mem_reconstructable_with_metadata(
        &self,
        m: &crate::history::MemHistory,
        cat: &crate::commit::Catalog,
        live: &Snapshot,
        head: u64,
    ) -> Vec<(u64, u64)> {
        let mut seqs: Vec<u64> = Vec::with_capacity(
            m.window.len()
                + m.pins.len()
                + m.branch_bases.len()
                + m.held.len()
                + m.replay_held.len()
                + 1,
        );
        // `branch_bases`, `held`, and `replay_held` unconditionally carry both state and
        // `CommitInfo`.
        seqs.extend(m.branch_bases.keys().copied());
        seqs.extend(m.held.keys().copied());
        seqs.extend(m.replay_held.keys().copied());
        // `window`, `pins`, and the live head already establish state availability, so
        // only metadata presence needs to be checked.
        for seq in m
            .window
            .iter()
            .map(|s| s.commit)
            .chain(m.pins.values().map(|p| p.1.commit))
            .chain((head == live.commit).then_some(head))
        {
            if m.kept_commit(seq).is_some() || cat.get(seq).is_some() {
                seqs.push(seq);
            }
        }
        seqs.sort_unstable();
        seqs.dedup();
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        for seq in seqs {
            if let Some(last) = ranges.last_mut()
                && seq <= last.1 + 1
            {
                last.1 = last.1.max(seq);
            } else {
                ranges.push((seq, seq));
            }
        }
        ranges
    }

    fn verify_replay_pin_readable(
        &self,
        domain: ReplayDomain,
        pinned_commit: u64,
        control_seq: Option<u64>,
    ) -> Result<()> {
        let control = self.control_state();
        let live = self.snapshot();
        let head = live.commit;
        if pinned_commit > head {
            return Err(Error::NotFound(format!(
                "no commit {pinned_commit} (head is {head})"
            )));
        }
        if let Some(req_ctrl) = control_seq {
            let Some(ctrl) = &control else {
                return Err(ReplayRefusal::ControlUnavailable.into_error());
            };
            if req_ctrl > ctrl.seq {
                return Err(ReplayRefusal::ControlAheadOfHead {
                    requested_control_seq: req_ctrl,
                    head_control_seq: Some(ctrl.seq),
                }
                .into_error());
            }
            if req_ctrl == ctrl.seq && pinned_commit < ctrl.follows {
                return Err(ReplayRefusal::ControlCoordinateMismatch {
                    commit_seq: pinned_commit,
                    control_seq: req_ctrl,
                    required_commit_seq: ctrl.follows,
                }
                .into_error());
            }
            if req_ctrl < ctrl.seq
                && pinned_commit < ctrl.follows
                && let Some(follows) = self.control_frame_follows(
                    head,
                    ctrl.seq,
                    ctrl.follows,
                    req_ctrl,
                    &ChangesOptions::default(),
                )?
                && pinned_commit < follows
            {
                return Err(ReplayRefusal::ControlCoordinateMismatch {
                    commit_seq: pinned_commit,
                    control_seq: req_ctrl,
                    required_commit_seq: follows,
                }
                .into_error());
            }
        }

        let allow_summary = matches!(domain, ReplayDomain::History);

        if let Some(hist) = &self.history {
            let (ranges, uncovered) = {
                let h = hist.lock();
                let current = commit::generation_number(&live.generation.name);
                let ranges = h.reconstructable(current, head);
                if pinned_commit == head {
                    return Ok(());
                }
                let uncovered = uncovered_suffix_ranges(pinned_commit, head, &ranges);
                if uncovered.is_empty() {
                    return Ok(());
                }
                if self.changelog.as_ref().is_none_or(|l| !l.is_enabled()) {
                    let missing = uncovered[0].0;
                    let metadata = self.catalog.lock().get(missing);
                    return Err(self.history_gone(&h, missing, head, None, metadata));
                }
                (ranges, uncovered)
            };
            return self.verify_changelog_covers_uncovered(&uncovered, allow_summary, head, ranges);
        }

        if let Some(mem) = &self.mem_history {
            let (ranges, uncovered) = {
                let mut m = mem.lock();
                let cat = self.catalog.lock();
                if pinned_commit == head {
                    if let Some(meta) = m.kept_commit(head).or_else(|| cat.get(head)) {
                        m.replay_held
                            .entry(head)
                            .or_insert_with(|| (meta, Arc::new(super::mem_history::past(&live))));
                        return Ok(());
                    }
                    drop(cat);
                    drop(m);
                    return Err(self.mem_gone(head, head, None, None));
                }
                let ranges = self.mem_reconstructable_with_metadata(&m, &cat, &live, head);
                let uncovered = uncovered_suffix_ranges(pinned_commit, head, &ranges);
                if uncovered.is_empty() {
                    // Promote every commit in the pinned suffix into `replay_held` with
                    // its `CommitInfo` so later commit-ring evictions never orphan its
                    // metadata while the fence is live.
                    for seq in pinned_commit..=head {
                        if m.replay_held.contains_key(&seq) {
                            continue;
                        }
                        let state = Self::mem_state_for_promotion(&m, &live, seq);
                        let meta = m.kept_commit(seq).or_else(|| cat.get(seq));
                        if let (Some(state), Some(commit)) = (state, meta) {
                            m.replay_held.insert(seq, (commit, state));
                        }
                    }
                    return Ok(());
                }
                (ranges, uncovered)
            };

            if self.changelog.as_ref().is_none_or(|l| !l.is_enabled()) {
                let missing = uncovered[0].0;
                let metadata = self.commit(missing);
                return Err(self.mem_gone(missing, head, None, metadata));
            }
            self.verify_changelog_covers_uncovered(&uncovered, allow_summary, head, ranges)?;

            // Promote any commits in the suffix that ARE in memory so their metadata
            // remains available alongside the change log.
            let mut m = mem.lock();
            let cat = self.catalog.lock();
            for seq in pinned_commit..=head {
                if m.replay_held.contains_key(&seq) {
                    continue;
                }
                let state = Self::mem_state_for_promotion(&m, &live, seq);
                let meta = m.kept_commit(seq).or_else(|| cat.get(seq));
                if let (Some(state), Some(commit)) = (state, meta) {
                    m.replay_held.insert(seq, (commit, state));
                }
            }
            return Ok(());
        }

        Ok(())
    }

    fn settle_mem_replay_holds(&self) {
        if self.mem_history.is_none() {
            return;
        }
        self.failpoint("replay-settle-before-lock");
        // Acquire the writer lock in the standard writer -> mem_history -> catalog order
        // so settlement never races with in-flight commit publication or reads a stale
        // head or fence floor.
        // A transaction that waits for application code may be waiting for this thread, and
        // refuses it the lock. The mark is set first, so the refusal proves that the
        // transaction is still open and settles when it ends (see `WriterGuard`).
        self.replay_settlement_due.store(true, Ordering::SeqCst);
        if let Ok(w) = self.admitted_writer() {
            self.settle_due_replay_holds(w.head.seq);
        }
    }

    /// Drop what `mem_history` keeps for replay fences that are gone, if that is due
    /// (writer lock held, with `head` its head).
    pub(super) fn settle_due_replay_holds(&self, head: u64) {
        if !self.replay_settlement_due.load(Ordering::SeqCst)
            || !self.replay_settlement_due.swap(false, Ordering::SeqCst)
        {
            return;
        }
        let Some(mem) = &self.mem_history else {
            return;
        };
        let now = self.now_ms();
        let mut m = mem.lock();
        let cat = self.catalog.lock();
        let ts = |s: u64| cat.get(s).map(|c| c.timestamp_ms);
        m.trim(head, now, &ts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{At, Retention};
    use oxrdf::{GraphName, NamedNode, Quad};
    use std::sync::Barrier;
    use std::sync::atomic::AtomicI64;

    fn write_one(store: &Store, tag: &str) -> commit::Receipt {
        let mut txn = store.write_with(commit::CommitKind::Update, Default::default());
        let q = Quad::new(
            NamedNode::new(format!("urn:r:{tag}")).unwrap(),
            NamedNode::new("urn:p").unwrap(),
            NamedNode::new(format!("urn:o:{tag}")).unwrap(),
            GraphName::DefaultGraph,
        );
        let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
        assert!(txn.insert(ids).unwrap());
        txn.commit().unwrap()
    }

    /// P1-2: Collection between validation/precheck and plan/execution when both
    /// comparison endpoints stay readable must fail closed (never skip commit 2).
    #[test]
    fn collection_between_validation_and_plan_never_skips_commits() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                group_commit: false,
                change_log: false,
                ..Default::default()
            },
        )
        .unwrap();

        // Keep generation ranges [0, 1] (named pin at 0), [1, 3] (retention window),
        // and [3, 4] (current generation).
        store.create_snapshot("pin0", &At::Commit(0), None).unwrap();
        write_one(&store, "c1"); // commit 1 in gen-1 ([0, 1])
        store
            .set_retention(Retention {
                keep_commits: Some(4),
                ..Default::default()
            })
            .unwrap();
        store.compact().unwrap(); // gen-2 starts at 1
        write_one(&store, "c2"); // commit 2 in gen-2
        write_one(&store, "c3"); // commit 3 in gen-2 ([1, 3])
        store.compact().unwrap(); // gen-3 starts at 3
        write_one(&store, "c4"); // commit 4 in gen-3 ([3, 4])

        // Verify all three generations exist before replay.
        assert_eq!(store.history().generations.len(), 3);

        // Between validate_replay_cursor and execution, remove the retention window so
        // middle generation [1, 3] is collected while [0, 1] and [3, 4] stay readable.
        store.set_failpoint(
            "replay-after-validate",
            Some(Arc::new(|s: &Store| {
                s.set_retention(Retention::default()).unwrap();
            })),
        );

        let cursor = ReplayCursor::new(
            ReplayDomain::Replication,
            RetainedPosition::at_commit(store.position_epoch(None), 1),
        );
        let err = store.replay_changes(
            &cursor,
            &ChangesOptions::default(),
            &ReplayPolicy::replication(),
            None,
        );
        store.set_failpoint("replay-after-validate", None);
        assert!(
            matches!(err, Err(Error::HistoryGone(_))),
            "expected HistoryGone when middle generation [1, 3] is collected before plan, got {}",
            match err {
                Ok(p) => format!(
                    "Ok(commits={:?}, next={})",
                    p.commits.iter().map(|c| c.commit.seq).collect::<Vec<_>>(),
                    p.next_cursor.position.commit_seq
                ),
                Err(e) => format!("Err({e})"),
            }
        );

        // Direct Store::changes from commit 1 must also fail closed rather than emit
        // Compare { a: 1, b: 3 } as commit 3.
        assert!(matches!(
            store.changes(1, &ChangesOptions::default()),
            Err(Error::HistoryGone(_))
        ));
    }

    /// P1-4: Barrier-driven test with two fences and an intervening publication ensures
    /// releasing fence B never trims snapshot N while fence A still protects it.
    #[test]
    fn in_memory_fence_settlement_preserves_other_live_fence_across_publication() {
        let store = Arc::new(Store::in_memory(StoreOptions {
            change_log: false,
            ..Default::default()
        }));

        write_one(&store, "c1"); // commit 1
        let fence_a = uuid::Uuid::new_v4();
        store
            .pin_replay_fence(fence_a, ReplayDomain::History, "fence:a", 1, None, None)
            .unwrap();
        write_one(&store, "c2"); // commit 2 (N)
        let fence_b = uuid::Uuid::new_v4();
        store
            .pin_replay_fence(fence_b, ReplayDomain::History, "fence:b", 2, None, None)
            .unwrap();

        let entered = Arc::new(Barrier::new(2));
        let proceed = Arc::new(Barrier::new(2));
        let e_hook = entered.clone();
        let p_hook = proceed.clone();
        store.set_failpoint(
            "replay-settle-before-lock",
            Some(Arc::new(move |_| {
                e_hook.wait();
                p_hook.wait();
            })),
        );

        let s_rel = store.clone();
        let releaser = std::thread::spawn(move || {
            assert!(s_rel.release_replay_fence(fence_b));
        });

        // Wait until settlement is paused right before acquiring the writer/mem lock,
        // then publish commit 3 (N + 1) and let settlement finish.
        entered.wait();
        write_one(&store, "c3"); // commit 3 (N + 1)
        proceed.wait();
        releaser.join().unwrap();
        store.set_failpoint("replay-settle-before-lock", None);

        // Fence A is still live, and commits 2..=3 must both remain replayable with no hole.
        assert_eq!(store.replay_fences().len(), 1);
        let cursor = ReplayCursor::new(
            ReplayDomain::History,
            RetainedPosition::at_commit(store.position_epoch(None), 1),
        )
        .with_fence(fence_a);
        let mut policy = ReplayPolicy::history_feed();
        policy.require_live_fence = true;
        policy.require_exact_state = true;
        let page = store
            .replay_changes(&cursor, &ChangesOptions::default(), &policy, None)
            .unwrap();
        let seqs: Vec<u64> = page.commits.iter().map(|c| c.commit.seq).collect();
        assert_eq!(seqs, vec![2, 3]);
        assert!(page.caught_up);
    }

    /// P1-6: Controlled clock + barriers verify that neither same-ID re-pin nor
    /// unchanged-position advance can revive an expired fence after compaction collected
    /// its generation, and a new pin whose short TTL elapses before verification ends is
    /// rolled back.
    #[test]
    fn expired_fence_renewal_cannot_revive_after_compaction_and_short_ttl_rolls_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(
            Store::open(
                dir.path(),
                StoreOptions {
                    group_commit: false,
                    change_log: false,
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let clock = Arc::new(AtomicI64::new(1_000_000));
        let clk_ref = clock.clone();
        store.set_clock(Arc::new(move || clk_ref.load(Ordering::SeqCst)));

        write_one(&store, "c1");
        let fence_a = uuid::Uuid::new_v4();
        store
            .pin_replay_fence(
                fence_a,
                ReplayDomain::Replication,
                "replica:renew-pin",
                1,
                None,
                Some(10_000),
            )
            .unwrap();
        write_one(&store, "c2");
        store.compact().unwrap(); // gen-1 ([0, 2]) is kept solely by fence_a
        write_one(&store, "c3");

        // 1. Pause same-ID re-pin renewal before lock; expire TTL and compact gen-1 away.
        let entered = Arc::new(Barrier::new(2));
        let proceed = Arc::new(Barrier::new(2));
        let e_hook = entered.clone();
        let p_hook = proceed.clone();
        store.set_failpoint(
            "replay-fence-before-lock",
            Some(Arc::new(move |_| {
                e_hook.wait();
                p_hook.wait();
            })),
        );
        let s_renew = store.clone();
        let renewer = std::thread::spawn(move || {
            s_renew.pin_replay_fence(
                fence_a,
                ReplayDomain::Replication,
                "replica:renew-pin",
                1,
                None,
                Some(60_000),
            )
        });
        entered.wait();
        clock.store(1_020_000, Ordering::SeqCst);
        store.compact().unwrap(); // collects gen-1!
        proceed.wait();
        let res = renewer.join().unwrap();
        store.set_failpoint("replay-fence-before-lock", None);
        assert!(
            matches!(res, Err(Error::HistoryGone(_))),
            "expired same-ID re-pin must fail after gen-1 collection, got {res:?}"
        );
        assert!(store.replay_fences().is_empty());

        // 2. Pause unchanged-position advance before lock; expire TTL and compact gen away.
        let base_head = store.head_commit().seq;
        let fence_b = uuid::Uuid::new_v4();
        store
            .pin_replay_fence(
                fence_b,
                ReplayDomain::Replication,
                "replica:renew-adv",
                base_head,
                None,
                Some(10_000),
            )
            .unwrap();
        write_one(&store, "c4");
        store.compact().unwrap();
        write_one(&store, "c5");

        let entered = Arc::new(Barrier::new(2));
        let proceed = Arc::new(Barrier::new(2));
        let e_hook = entered.clone();
        let p_hook = proceed.clone();
        store.set_failpoint(
            "replay-fence-before-lock",
            Some(Arc::new(move |_| {
                e_hook.wait();
                p_hook.wait();
            })),
        );
        let s_adv = store.clone();
        let advancer = std::thread::spawn(move || {
            s_adv.advance_replay_fence(fence_b, base_head, None, Some(60_000))
        });
        entered.wait();
        clock.store(1_040_000, Ordering::SeqCst);
        store.compact().unwrap();
        proceed.wait();
        let adv_res = advancer.join().unwrap();
        store.set_failpoint("replay-fence-before-lock", None);
        assert!(
            matches!(adv_res, Err(Error::PreconditionFailed(_))),
            "expired unchanged-position advance must fail with FenceMissing, got {adv_res:?}"
        );
        assert!(store.replay_fences().is_empty());

        // 3. A new pin whose short TTL elapses during verification must roll back.
        let clk_short = clock.clone();
        store.set_failpoint(
            "replay-fence-before-verify",
            Some(Arc::new(move |_| {
                clk_short.fetch_add(500, Ordering::SeqCst);
            })),
        );
        let fence_c = uuid::Uuid::new_v4();
        let cur_head = store.head_commit().seq;
        let short_res = store.pin_replay_fence(
            fence_c,
            ReplayDomain::Replication,
            "replica:short-ttl",
            cur_head,
            None,
            Some(100),
        );
        store.set_failpoint("replay-fence-before-verify", None);
        assert!(
            matches!(short_res, Err(Error::PreconditionFailed(_))),
            "short TTL expiring during verification must be refused and rolled back, got {short_res:?}"
        );
        assert!(store.replay_fences().is_empty());
    }

    /// P2-1: Advancing a live fence into an interval (`next_commit <= head`) that has an
    /// unreadable gap must fail closed with `HistoryGone` and preserve the prior fence.
    #[test]
    fn advance_replay_fence_into_unreadable_interval_fails_closed_and_rolls_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                group_commit: false,
                change_log: false,
                ..Default::default()
            },
        )
        .unwrap();

        write_one(&store, "c1"); // gen-1: [0, 1]
        let fence_id = uuid::Uuid::new_v4();
        store
            .pin_replay_fence(
                fence_id,
                ReplayDomain::Replication,
                "replica:gap-advance",
                1,
                None,
                None,
            )
            .unwrap();
        store.compact().unwrap(); // gen-2: [1, 3]
        write_one(&store, "c2");
        write_one(&store, "c3");
        store.compact().unwrap(); // gen-3: [3, 4]
        write_one(&store, "c4");

        // Simulate missing middle generation [1, 3] (leaving [0, 1] and [3, 4] with commit 2 gone).
        {
            let mut h = store.history.as_ref().unwrap().lock();
            let middle_gen = h
                .gens
                .iter()
                .find(|(_, g)| g.base.seq == 1 && g.end == 3)
                .map(|(&no, _)| no)
                .expect("middle generation [1, 3]");
            h.gens.remove(&middle_gen);
        }

        // Advancing the fence to commit 1 (same commit) or commit 2 (inside unreadable
        // interval 2..=3) must fail closed with HistoryGone and keep the fence at 1.
        assert!(matches!(
            store.advance_replay_fence(fence_id, 2, None, None),
            Err(Error::HistoryGone(_))
        ));
        assert_eq!(store.replay_fences()[0].pinned_commit, 1);

        // Advancing past the gap to commit 3 (where 3..=4 IS readable in current gen-3) succeeds.
        let adv = store.advance_replay_fence(fence_id, 3, None, None).unwrap();
        assert_eq!(adv.pinned_commit, 3);
    }

    /// Round 2 P1 #1: Tentative same-ID re-pin or advance with a shorter TTL must
    /// preserve the original live fence's expiry (and commit floor) until verification
    /// succeeds, so concurrent collection cannot drop the original fence's generation
    /// before rollback.
    #[test]
    fn shorter_ttl_renewal_or_advance_preserves_original_fence_protection_on_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(
            Store::open(
                dir.path(),
                StoreOptions {
                    group_commit: false,
                    change_log: false,
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let clock = Arc::new(AtomicI64::new(1_000_000));
        let clk_ref = clock.clone();
        store.set_clock(Arc::new(move || clk_ref.load(Ordering::SeqCst)));

        write_one(&store, "s1"); // commit 1
        let fence_id = uuid::Uuid::new_v4();
        let (orig, created) = store
            .pin_replay_fence(
                fence_id,
                ReplayDomain::Replication,
                "replica:long-ttl",
                1,
                None,
                Some(60_000),
            )
            .unwrap();
        assert!(created);
        assert_eq!(orig.expires_ms, Some(1_060_000));

        write_one(&store, "s2"); // commit 2
        store.compact().unwrap(); // gen-1 [0, 2] kept solely by fence_id
        write_one(&store, "s3"); // commit 3 in gen-2 [2, 3]

        // 1. Same-ID re-pin with a shorter TTL (100 ms) paused before verification.
        let entered = Arc::new(Barrier::new(2));
        let proceed = Arc::new(Barrier::new(2));
        let e_hook = entered.clone();
        let p_hook = proceed.clone();
        store.set_failpoint(
            "replay-fence-before-verify",
            Some(Arc::new(move |_| {
                e_hook.wait();
                p_hook.wait();
            })),
        );

        let s_repin = store.clone();
        let repinner = std::thread::spawn(move || {
            s_repin.pin_replay_fence(
                fence_id,
                ReplayDomain::Replication,
                "replica:long-ttl",
                1,
                None,
                Some(100),
            )
        });
        entered.wait();
        // Advance past the shorter 100 ms tentative TTL while staying well inside the
        // original 60_000 ms TTL, then trigger history collection concurrently.
        clock.store(1_000_500, Ordering::SeqCst);
        store.set_retention(Retention::default()).unwrap();
        proceed.wait();
        let repin_res = repinner.join().unwrap();
        store.set_failpoint("replay-fence-before-verify", None);
        assert!(
            matches!(repin_res, Err(Error::PreconditionFailed(_))),
            "shorter-TTL re-pin that expired during verify must roll back, got {repin_res:?}"
        );

        // Original fence and gen-1 must both still be intact and replayable.
        let fences = store.replay_fences();
        assert_eq!(fences.len(), 1);
        assert_eq!(fences[0].pinned_commit, 1);
        assert_eq!(fences[0].expires_ms, Some(1_060_000));

        let cursor = ReplayCursor::new(
            ReplayDomain::Replication,
            RetainedPosition::at_commit(store.position_epoch(None), 1),
        )
        .with_fence(fence_id);
        let mut policy = ReplayPolicy::replication();
        policy.require_live_fence = true;
        policy.require_exact_state = true;
        let page = store
            .replay_changes(&cursor, &ChangesOptions::default(), &policy, None)
            .unwrap();
        let seqs: Vec<u64> = page.commits.iter().map(|c| c.commit.seq).collect();
        assert_eq!(seqs, vec![2, 3]);

        // 2. Advance to commit 3 with a shorter TTL (100 ms) paused before verification.
        clock.store(1_010_000, Ordering::SeqCst);
        let entered = Arc::new(Barrier::new(2));
        let proceed = Arc::new(Barrier::new(2));
        let e_hook = entered.clone();
        let p_hook = proceed.clone();
        store.set_failpoint(
            "replay-fence-before-verify",
            Some(Arc::new(move |_| {
                e_hook.wait();
                p_hook.wait();
            })),
        );

        let s_adv = store.clone();
        let advancer =
            std::thread::spawn(move || s_adv.advance_replay_fence(fence_id, 3, None, Some(100)));
        entered.wait();
        clock.store(1_010_500, Ordering::SeqCst);
        store.set_retention(Retention::default()).unwrap();
        proceed.wait();
        let adv_res = advancer.join().unwrap();
        store.set_failpoint("replay-fence-before-verify", None);
        assert!(
            matches!(adv_res, Err(Error::PreconditionFailed(_))),
            "shorter-TTL advance that expired during verify must roll back, got {adv_res:?}"
        );

        let fences = store.replay_fences();
        assert_eq!(fences.len(), 1);
        assert_eq!(fences[0].pinned_commit, 1);
        assert_eq!(fences[0].expires_ms, Some(1_060_000));

        let page2 = store
            .replay_changes(&cursor, &ChangesOptions::default(), &policy, None)
            .unwrap();
        let seqs2: Vec<u64> = page2.commits.iter().map(|c| c.commit.seq).collect();
        assert_eq!(seqs2, vec![2, 3]);
    }

    /// Round 2 P2 #1: Rolling back a tentative in-memory fence must immediately settle
    /// any `replay_held` snapshots captured by concurrent writes during the tentative window.
    #[test]
    fn rolled_back_tentative_in_memory_fence_settles_replay_held_immediately() {
        let store = Arc::new(Store::in_memory(StoreOptions {
            change_log: false,
            ..Default::default()
        }));
        let clock = Arc::new(AtomicI64::new(1_000_000));
        let clk_ref = clock.clone();
        store.set_clock(Arc::new(move || clk_ref.load(Ordering::SeqCst)));

        write_one(&store, "m1"); // commit 1

        let entered = Arc::new(Barrier::new(2));
        let proceed = Arc::new(Barrier::new(2));
        let e_hook = entered.clone();
        let p_hook = proceed.clone();
        store.set_failpoint(
            "replay-fence-before-verify",
            Some(Arc::new(move |_| {
                e_hook.wait();
                p_hook.wait();
            })),
        );

        let fence_id = uuid::Uuid::new_v4();
        let s_pin = store.clone();
        let pinner = std::thread::spawn(move || {
            s_pin.pin_replay_fence(
                fence_id,
                ReplayDomain::History,
                "mem:tentative-rollback",
                1,
                None,
                Some(100),
            )
        });

        entered.wait();
        // While tentative fence is live in the atomic view, commit 2 records commit 1
        // into `mem_history.replay_held`.
        write_one(&store, "m2"); // commit 2
        // Now expire the tentative short TTL so admission rolls back.
        clock.store(1_000_500, Ordering::SeqCst);
        proceed.wait();
        let res = pinner.join().unwrap();
        store.set_failpoint("replay-fence-before-verify", None);
        assert!(matches!(res, Err(Error::PreconditionFailed(_))));
        assert!(store.replay_fences().is_empty());

        // Immediately after refusal (with no further write or history_tick), commit 1
        // must no longer be pinned in `replay_held`.
        let cursor = ReplayCursor::new(
            ReplayDomain::History,
            RetainedPosition::at_commit(store.position_epoch(None), 1),
        );
        assert!(matches!(
            store.replay_changes(
                &cursor,
                &ChangesOptions::default(),
                &ReplayPolicy::history_feed(),
                None
            ),
            Err(Error::HistoryGone(_))
        ));
    }

    /// A fence that is released while a transaction waits for a callback is settled when
    /// the transaction ends, also when it rolls back and nothing is written after it.
    #[test]
    fn a_fence_released_during_a_callback_settles_when_the_transaction_ends() {
        for commits in [false, true] {
            let store = Store::in_memory(StoreOptions {
                change_log: false,
                ..Default::default()
            });
            write_one(&store, "m1"); // commit 1
            let fence = uuid::Uuid::new_v4();
            store
                .pin_replay_fence(
                    fence,
                    ReplayDomain::History,
                    "mem:callback",
                    1,
                    None,
                    Some(60_000),
                )
                .unwrap();
            write_one(&store, "m2"); // commit 2 keeps the state of commit 1
            let held = || {
                let mem = store.mem_history.as_ref().unwrap().lock();
                mem.replay_held.contains_key(&1)
            };
            assert!(held());

            let txn = store.write_with(commit::CommitKind::Update, Default::default());
            store.writer_callbacks.fetch_add(1, Ordering::SeqCst);
            assert!(store.release_replay_fence(fence));
            store.writer_callbacks.fetch_sub(1, Ordering::SeqCst);
            // the transaction may commit, so its writer lock still covers the history
            assert!(held());
            if commits {
                txn.commit().unwrap(); // an empty commit
            } else {
                drop(txn);
            }
            assert!(!held());
            assert!(matches!(
                store.snapshot_at(&At::Commit(1), &Default::default()),
                Err(Error::HistoryGone(_))
            ));
        }
    }

    /// Round 2 P2 #4: Cooperative cancellation stops WAL control-frame scans mid-scan
    /// (on both `replay_control_frames_with_options` and `replay_changes`) rather than
    /// finishing the entire WAL history first.
    #[test]
    fn wal_control_scan_honors_cooperative_cancellation_mid_scan() {
        use std::sync::atomic::AtomicBool;

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                group_commit: false,
                change_log: false,
                ..Default::default()
            },
        )
        .unwrap();
        store.enable_control().unwrap();
        let cap = store
            .control_writer(crate::store::ControlOwner::Jobs)
            .unwrap();

        for i in 1..=6 {
            let mut txn = store.write_with(commit::CommitKind::Transaction, Default::default());
            txn.set_control(cap).unwrap();
            let q = Quad::new(
                NamedNode::new(format!("urn:wscan:s{i}")).unwrap(),
                NamedNode::new("urn:p").unwrap(),
                NamedNode::new(format!("urn:wscan:o{i}")).unwrap(),
                GraphName::DefaultGraph,
            );
            let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
            assert!(txn.insert(ids).unwrap());
            txn.control_put(format!("jobs/k{i}").as_bytes(), Arc::from(b"v".as_slice()))
                .unwrap();
            txn.commit().unwrap();
        }

        // 1. Cancel on the first WAL txn visited by `replay_control_frames_with_options`.
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_hook = cancel.clone();
        store.set_failpoint(
            "replay-wal-control-scan",
            Some(Arc::new(move |_| {
                cancel_hook.store(true, Ordering::SeqCst);
            })),
        );
        let (wal_before, _) = store.control_scan_stats();
        let cursor = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(store.position_epoch(Some(1)), 6).with_control_seq(0),
        );
        let opts = ChangesOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let err = store.replay_control_frames_with_options(
            &cursor,
            6,
            &opts,
            &ReplayPolicy::change_delivery(),
            Some(1),
        );
        store.set_failpoint("replay-wal-control-scan", None);
        assert!(matches!(err, Err(Error::Cancelled)));
        let (wal_after, _) = store.control_scan_stats();
        assert_eq!(
            wal_after - wal_before,
            1,
            "WAL control scan must stop immediately after cancellation on the first txn"
        );

        // 2. Cancel on the first WAL txn visited by `replay_changes` (`FollowsOnly` lookup).
        let cancel2 = Arc::new(AtomicBool::new(false));
        let cancel2_hook = cancel2.clone();
        store.set_failpoint(
            "replay-wal-control-scan",
            Some(Arc::new(move |_| {
                cancel2_hook.store(true, Ordering::SeqCst);
            })),
        );
        let (wal_before2, _) = store.control_scan_stats();
        let cursor2 = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(store.position_epoch(Some(1)), 2).with_control_seq(2),
        );
        let opts2 = ChangesOptions {
            cancel: Some(cancel2),
            ..Default::default()
        };
        let err2 =
            store.replay_changes(&cursor2, &opts2, &ReplayPolicy::change_delivery(), Some(1));
        store.set_failpoint("replay-wal-control-scan", None);
        assert!(matches!(err2, Err(Error::Cancelled)));
        let (wal_after2, _) = store.control_scan_stats();
        assert_eq!(
            wal_after2 - wal_before2,
            1,
            "replay_changes WAL control-follows scan must stop immediately after cancellation"
        );
    }

    /// Round 3 P2 #2: Missing-span derivation scales only with retained keys (O(1) on huge
    /// discarded ranges), and streaming checkpoint metadata checks cancellation and SHA-256
    /// integrity without decoding checkpoint key/value entries.
    #[test]
    fn missing_bounds_and_streaming_checkpoint_meta_respect_bounds_and_cancellation() {
        // 1. O(1) missing bounds on a trillion-wide discarded range with empty/sparse map.
        let empty: BTreeMap<u64, u64> = BTreeMap::new();
        assert_eq!(
            Store::missing_bounds_in_sorted(&empty, 1, 1_000_000_000_000, &mut || Ok(())).unwrap(),
            Some((1, 1_000_000_000_000, 1_000_000_000_000))
        );
        let mut sparse: BTreeMap<u64, u64> = BTreeMap::new();
        sparse.insert(1, 0);
        sparse.insert(2, 0);
        sparse.insert(1_000_000_000_000, 5);
        assert_eq!(
            Store::missing_bounds_in_sorted(&sparse, 1, 1_000_000_000_000, &mut || Ok(())).unwrap(),
            Some((3, 999_999_999_999, 999_999_999_997))
        );
        let mut full: BTreeMap<u64, u64> = BTreeMap::new();
        for s in 5..=8 {
            full.insert(s, 1);
        }
        assert_eq!(
            Store::missing_bounds_in_sorted(&full, 5, 8, &mut || Ok(())).unwrap(),
            None
        );

        // 2. Streaming control.bin metadata check: valid read, cancellation, and tamper detection.
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                group_commit: false,
                change_log: false,
                ..Default::default()
            },
        )
        .unwrap();
        store.enable_control().unwrap();
        let cap = store
            .control_writer(crate::store::ControlOwner::Jobs)
            .unwrap();
        write_one(&store, "ckp-biz");
        {
            let mut txn = store.write_with(commit::CommitKind::Transaction, Default::default());
            txn.set_control(cap).unwrap();
            txn.control_put(
                b"jobs/big",
                Arc::from(vec![b'x'; 80_000].into_boxed_slice()),
            )
            .unwrap();
            txn.commit().unwrap();
        }
        // Compaction writes control.bin checkpoint.
        store.compact().unwrap();

        assert_eq!(
            store.read_control_checkpoint_meta(&mut || Ok(())).unwrap(),
            Some((1, 1))
        );
        // Cancellation stops streaming digest immediately.
        let mut polls = 0usize;
        let cancelled = store.read_control_checkpoint_meta(&mut || {
            polls += 1;
            if polls >= 2 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(cancelled, Err(Error::Cancelled)));

        // Corrupting a payload byte inside control.bin fails SHA-256 verification.
        let ckp_path = dir.path().join(crate::control::CHECKPOINT_FILE);
        let mut bytes = std::fs::read(&ckp_path).unwrap();
        bytes[45] ^= 0xff;
        std::fs::write(&ckp_path, &bytes).unwrap();
        assert!(matches!(
            store.read_control_checkpoint_meta(&mut || Ok(())),
            Err(Error::Corrupt(_))
        ));
    }

    /// Round 6 P2: A narrower concurrent bounded reader that proves a sealed generation
    /// through its own cap (5) and publishes after a wider reader (1..=10) must preserve
    /// the wider reader's watermark, cursor, and entries without creating a prefix hole.
    #[test]
    fn concurrent_narrow_sealed_control_reader_never_erases_wider_index() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(
            Store::open(
                dir.path(),
                StoreOptions {
                    group_commit: false,
                    change_log: false,
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        store.enable_control().unwrap();
        store
            .set_retention(Retention {
                keep_commits: Some(50),
                ..Default::default()
            })
            .unwrap();
        let cap = store
            .control_writer(crate::store::ControlOwner::Jobs)
            .unwrap();

        let write_ctrl_commit = |s: &Store, i: u64| {
            let mut txn = s.write_with(commit::CommitKind::Transaction, Default::default());
            txn.set_control(cap).unwrap();
            let q = Quad::new(
                NamedNode::new(format!("urn:r6race:s{i}")).unwrap(),
                NamedNode::new("urn:p").unwrap(),
                NamedNode::new(format!("urn:r6race:o{i}")).unwrap(),
                GraphName::DefaultGraph,
            );
            let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
            assert!(txn.insert(ids).unwrap());
            txn.control_put(format!("jobs/r{i}").as_bytes(), Arc::from(b"ok".as_slice()))
                .unwrap();
            txn.commit().unwrap();
        };

        // 1. Write commits 1..=2 and warm the live index through commit 2.
        for i in 1..=2 {
            write_ctrl_commit(&store, i);
        }
        let policy = ReplayPolicy::change_delivery();
        let epoch = store.position_epoch(Some(1));
        let warm_cursor = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(epoch, 2).with_control_seq(0),
        );
        let warm = store
            .replay_control_frames(&warm_cursor, 2, &policy, Some(1))
            .unwrap();
        assert_eq!(
            warm.frames.iter().map(|f| f.seq).collect::<Vec<_>>(),
            vec![1, 2]
        );

        // 2. Write commits 3..=5 while still live.
        for i in 3..=5 {
            write_ctrl_commit(&store, i);
        }

        // 3. Synchronize Reader A (cap 5) around generation sampling and cache publication.
        let sample_entered = Arc::new(Barrier::new(2));
        let sample_proceed = Arc::new(Barrier::new(2));
        let publish_entered = Arc::new(Barrier::new(2));
        let publish_proceed = Arc::new(Barrier::new(2));

        let se = sample_entered.clone();
        let sp = sample_proceed.clone();
        let sample_fired = Arc::new(AtomicBool::new(false));
        let sf = sample_fired.clone();
        store.set_failpoint(
            "replay-wal-control-before-sample",
            Some(Arc::new(move |_| {
                if !sf.swap(true, Ordering::SeqCst) {
                    se.wait();
                    sp.wait();
                }
            })),
        );

        let pe = publish_entered.clone();
        let pp = publish_proceed.clone();
        let publish_fired = Arc::new(AtomicBool::new(false));
        let pf = publish_fired.clone();
        store.set_failpoint(
            "replay-wal-control-before-publish",
            Some(Arc::new(move |_| {
                if !pf.swap(true, Ordering::SeqCst) {
                    pe.wait();
                    pp.wait();
                }
            })),
        );

        let store_a = store.clone();
        let policy_a = policy.clone();
        let cursor_a = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(epoch, 5).with_control_seq(0),
        );
        let reader_a = std::thread::spawn(move || {
            store_a.replay_control_frames(&cursor_a, 5, &policy_a, Some(1))
        });

        // Wait until Reader A captured head=5, then write 6..=10 and seal gen-0001.
        sample_entered.wait();
        for i in 6..=10 {
            write_ctrl_commit(&store, i);
        }
        store.compact().unwrap();
        sample_proceed.wait();

        // Wait until Reader A proved through cap 5 and scanned 3..=5, pausing before publish.
        publish_entered.wait();
        store.set_failpoint("replay-wal-control-before-sample", None);
        store.set_failpoint("replay-wal-control-before-publish", None);

        // Reader B proves and publishes full sealed gen-0001 (1..=10) before Reader A publishes.
        let cursor_b = ReplayCursor::new(
            ReplayDomain::ChangeDelivery,
            RetainedPosition::at_commit(epoch, 10).with_control_seq(0),
        );
        let page_b = store
            .replay_control_frames(&cursor_b, 10, &policy, Some(1))
            .unwrap();
        assert_eq!(
            page_b.frames.iter().map(|f| f.seq).collect::<Vec<_>>(),
            (1..=10).collect::<Vec<_>>()
        );

        // Let Reader A publish last.
        publish_proceed.wait();
        let page_a = reader_a.join().unwrap().unwrap();
        assert_eq!(
            page_a.frames.iter().map(|f| f.seq).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5]
        );

        // Both readers' ranges (1..=2 and 1..=10) and the wider proof watermark (10) must
        // remain intact without requiring re-authentication or returning HistoryGone.
        let gens_before = store.control_gens_prepared();
        let win = store.retained_window(Some(1), None).unwrap();
        assert_eq!(win.control_retained_range, Some((1, 10)));
        let page_after = store
            .replay_control_frames(&cursor_b, 10, &policy, Some(1))
            .unwrap();
        assert_eq!(
            page_after.frames.iter().map(|f| f.seq).collect::<Vec<_>>(),
            (1..=10).collect::<Vec<_>>()
        );
        assert_eq!(
            store.control_gens_prepared(),
            gens_before,
            "narrow reader publishing last must preserve the wider sealed proof watermark"
        );
    }
}
