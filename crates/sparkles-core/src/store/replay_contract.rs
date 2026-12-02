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
}

impl Default for ReplayFences {
    fn default() -> Self {
        Self {
            state: Mutex::new(BTreeMap::new()),
            view: ReplayFenceView::default(),
            floor: Arc::new(AtomicU64::new(u64::MAX)),
            has_fences: AtomicBool::new(false),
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

struct RetainedControlFrames {
    frames: BTreeMap<u64, crate::control::Frame>,
    checkpoint: Option<(u64, u64)>,
}

impl RetainedControlFrames {
    fn empty() -> Self {
        Self {
            frames: BTreeMap::new(),
            checkpoint: None,
        }
    }

    /// Contiguous retained control frame suffix ending at `head_ctrl`, if retained.
    fn retained_range(&self, head_ctrl: u64) -> Option<(u64, u64)> {
        if head_ctrl == 0 || !self.frames.contains_key(&head_ctrl) {
            return None;
        }
        let mut first = head_ctrl;
        while first > 1 && self.frames.contains_key(&(first - 1)) {
            first -= 1;
        }
        Some((first, head_ctrl))
    }

    /// Known business commit that control frame `seq` followed, when provable from
    /// head state, retained frames, or the control checkpoint.
    fn known_follows(&self, seq: u64, head_ctrl: u64, head_follows: u64) -> Option<u64> {
        if seq == head_ctrl {
            Some(head_follows)
        } else if let Some(frame) = self.frames.get(&seq) {
            Some(frame.follows)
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

    /// Capture a consistent [`RetainedWindow`] of what this store retains right now,
    /// flushing any pending change-log queue first when `inspect_from` falls below the
    /// live head so recently published commits are visible without false gaps.
    pub fn retained_window(
        &self,
        control_epoch: Option<u64>,
        inspect_from: Option<u64>,
    ) -> Result<RetainedWindow> {
        let (window, _) = self.retained_window_internal(
            control_epoch,
            inspect_from,
            None,
            true,
            true,
            &mut || Ok(()),
        )?;
        Ok(window)
    }

    fn collect_retained_control_frames(
        &self,
        head_commit: u64,
        head_ctrl: u64,
    ) -> Result<RetainedControlFrames> {
        if head_ctrl == 0 {
            return Ok(RetainedControlFrames::empty());
        }
        let Some(root) = self.root.as_deref() else {
            // In-memory stores retain only the materialized ControlState, not historical
            // frame logs, so control-frame replay intervals cannot be proven retained.
            return Ok(RetainedControlFrames::empty());
        };
        let mut out = RetainedControlFrames::empty();
        let ckp_path = root.join(crate::control::CHECKPOINT_FILE);
        match std::fs::read(&ckp_path) {
            Ok(bytes) => {
                let ckp = crate::control::decode_checkpoint(&bytes)?;
                out.checkpoint = Some((ckp.seq, ckp.follows));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let log_path = root.join(crate::control::LOG_FILE);
        match std::fs::read(&log_path) {
            Ok(bytes) => {
                let read = crate::control::read_log(&bytes)?;
                for frame in read.frames {
                    if frame.seq <= head_ctrl {
                        out.frames.insert(frame.seq, frame);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        for frame in self.read_retained_wal_control_frames(head_commit)? {
            if frame.seq <= head_ctrl {
                out.frames.insert(frame.seq, frame);
            }
        }
        Ok(out)
    }

    fn retained_window_internal(
        &self,
        control_epoch: Option<u64>,
        inspect_from: Option<u64>,
        inspect_to: Option<u64>,
        inspect_changelog: bool,
        inspect_control: bool,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<(RetainedWindow, Option<RetainedControlFrames>)> {
        check()?;
        let now = self.now_ms();
        // C26 §7.1 load ordering: load control state before data snapshot.
        let control = self.control_state();
        let snap = self.snapshot();
        let head_commit = snap.commit;
        let gen_num = commit::generation_number(&snap.generation.name);
        let generation = (gen_num > 0).then_some(gen_num);

        let reconstructable = if let Some(hist) = &self.history {
            hist.lock().reconstructable(gen_num, head_commit)
        } else if let Some(mem) = &self.mem_history {
            mem.lock().reconstructable(head_commit)
        } else {
            vec![(head_commit, head_commit)]
        };

        let control_frames = if inspect_control
            && let Some(ctrl) = &control
            && ctrl.seq > 0
        {
            check()?;
            Some(self.collect_retained_control_frames(head_commit, ctrl.seq)?)
        } else {
            None
        };
        let control_retained_range = match (&control, &control_frames) {
            (Some(ctrl), Some(cf)) => cf.retained_range(ctrl.seq),
            _ => None,
        };

        let mut changelog_range = None;
        let mut changelog_gaps = Vec::new();
        if inspect_changelog && let Some(log) = self.changelog.as_ref().filter(|l| l.is_enabled()) {
            check()?;
            log.flush(false)?;
            let status = log.status();
            if let (Some(first), Some(last)) = (status.first, status.last) {
                let scan_from = inspect_from.unwrap_or(first).max(first);
                let scan_cap = inspect_to.map_or(head_commit, |t| t.min(head_commit));
                let scan_to = scan_cap.min(last);
                // When bounded to a page, clamp the reported upper range bound to the
                // inspected ceiling so evaluate() never claims gap-free coverage past
                // what unrecorded_in_checked() actually verified.
                let effective_last = match inspect_to {
                    Some(cap) if first <= cap => last.min(cap),
                    _ => last,
                };
                changelog_range = Some((first, effective_last));
                if scan_from <= scan_to {
                    for hole in log.unrecorded_in_checked(scan_from, scan_to, check)? {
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
            control_frames,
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

        if let Some(existing) = map.get(&id) {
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

                let mut undo = UnpublishedFence {
                    fences: &self.replay_fences,
                    previous_view: Some(self.replay_fences.view.snapshot.load_full()),
                    previous_floor: self.replay_fences.floor.load(Ordering::Acquire),
                };
                self.replay_fences.publish_locked(&next, now);
                self.failpoint("replay-fence-before-verify");
                self.verify_replay_pin_readable(domain, pinned_commit, control_seq)?;
                let post_verify = self.now_ms();
                if out.expires_ms.is_some_and(|e| e <= post_verify) {
                    return Err(ReplayRefusal::FenceMissing { fence_id: id }.into_error());
                }
                undo.previous_view = None;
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
        // if a short TTL already elapsed during admission.
        let mut next = map.clone();
        next.insert(id, fence.clone());
        let mut undo = UnpublishedFence {
            fences: &self.replay_fences,
            previous_view: Some(self.replay_fences.view.snapshot.load_full()),
            previous_floor: self.replay_fences.floor.load(Ordering::Acquire),
        };
        self.replay_fences.publish_locked(&next, now);

        self.failpoint("replay-fence-before-verify");
        self.verify_replay_pin_readable(domain, pinned_commit, control_seq)?;
        let post_verify = self.now_ms();
        if fence.expires_ms.is_some_and(|e| e <= post_verify) {
            return Err(ReplayRefusal::FenceMissing { fence_id: id }.into_error());
        }

        undo.previous_view = None;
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

        // Tentatively keep the stricter old commit floor while publishing the refreshed
        // expiry so a failed advance never exposes commits in `existing..next_commit` to
        // concurrent collection before rollback.
        let mut tentative = map.clone();
        if let Some(fence) = tentative.get_mut(&id) {
            fence.updated_ms = updated.updated_ms;
            fence.expires_ms = updated.expires_ms;
        }

        let mut undo = UnpublishedFence {
            fences: &self.replay_fences,
            previous_view: Some(self.replay_fences.view.snapshot.load_full()),
            previous_floor: self.replay_fences.floor.load(Ordering::Acquire),
        };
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
        control_frames: Option<&RetainedControlFrames>,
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
        let known_follows = match control_frames {
            Some(cf) => cf.known_follows(req_ctrl, head_ctrl, head_follows),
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
        let inspect_control = cursor.position.control_seq.is_some();
        let (window, control_frames) = self.retained_window_internal(
            control_epoch,
            inspect_from,
            None,
            !policy.require_exact_state,
            inspect_control,
            &mut || Ok(()),
        )?;
        Self::check_control_coordinate_consistency(cursor, &window, control_frames.as_ref())?;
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
        if policy.require_live_fence {
            self.validate_live_fence_for_cursor(cursor)?;
        }

        let after = cursor.position.commit_seq;
        let max_commits = options.max_commits.max(1) as u64;
        let inspect_from = after.saturating_add(1);
        let inspect_to = after.saturating_add(max_commits);

        // Determine cheaply whether retained generations already cover the requested page
        // so we avoid locking or scanning the change log when generations serve it.
        let need_changelog = if policy.require_exact_state {
            false
        } else {
            let snap = self.snapshot();
            if after >= snap.commit {
                false
            } else {
                let target_end = inspect_to.min(snap.commit);
                let gen_ranges = if let Some(hist) = &self.history {
                    let current = commit::generation_number(&snap.generation.name);
                    hist.lock().reconstructable(current, snap.commit)
                } else if let Some(mem) = &self.mem_history {
                    mem.lock().reconstructable(snap.commit)
                } else {
                    vec![(snap.commit, snap.commit)]
                };
                !gen_ranges
                    .iter()
                    .any(|(a, b)| *a <= after && target_end <= *b)
            }
        };

        let inspect_control = cursor.position.control_seq.is_some();
        let (window, control_frames) = self.retained_window_internal(
            control_epoch,
            Some(inspect_from),
            Some(inspect_to),
            need_changelog,
            inspect_control,
            &mut || options.check(),
        )?;
        Self::check_control_coordinate_consistency(cursor, &window, control_frames.as_ref())?;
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
                let target_last =
                    through_commit.min(after.saturating_add(bounded_opts.max_commits as u64));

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
        cursor.validate()?;
        if policy.require_live_fence {
            self.validate_live_fence_for_cursor(cursor)?;
        }
        let Some(req_ctrl) = cursor.position.control_seq else {
            return Err(Error::invalid(
                "control frame replay requires a cursor with controlSeq",
            ));
        };
        let (window, control_frames) =
            self.retained_window_internal(control_epoch, None, None, false, true, &mut || Ok(()))?;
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
        if req_ctrl > head_ctrl {
            return Err(ReplayRefusal::ControlAheadOfHead {
                requested_control_seq: req_ctrl,
                head_control_seq: Some(head_ctrl),
            }
            .into_error());
        }
        Self::check_control_coordinate_consistency(cursor, &window, control_frames.as_ref())?;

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

        let cf = control_frames.unwrap_or_else(RetainedControlFrames::empty);
        let limit = max_frames.max(1);
        let mut delivered = Vec::new();
        for seq in (req_ctrl + 1)..=head_ctrl {
            let Some(frame) = cf.frames.get(&seq) else {
                if delivered.is_empty() {
                    return Err(ReplayRefusal::ControlPruned {
                        requested_control_seq: seq,
                        oldest_retained_control_seq: window.control_retained_range.map(|(a, _)| a),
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
            delivered.push(frame.clone());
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
        let oldest_log = log.status().first;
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

    fn mem_reconstructable_with_metadata(
        &self,
        m: &crate::history::MemHistory,
        cat: &crate::commit::Catalog,
        live: &Snapshot,
        head: u64,
    ) -> Vec<(u64, u64)> {
        let mut seqs: Vec<u64> = m
            .window
            .iter()
            .map(|s| s.commit)
            .chain(m.pins.values().map(|p| p.1.commit))
            .chain(m.branch_bases.keys().copied())
            .chain(m.held.keys().copied())
            .chain(m.replay_held.keys().copied())
            .chain(std::iter::once(head))
            .filter(|&seq| {
                let has_state = seq == live.commit || m.get(seq).is_some();
                let has_meta = m.kept_commit(seq).is_some() || cat.get(seq).is_some();
                has_state && has_meta
            })
            .collect();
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
            if req_ctrl < ctrl.seq && pinned_commit < ctrl.follows {
                let cf = self.collect_retained_control_frames(head, ctrl.seq)?;
                if let Some(follows) = cf.known_follows(req_ctrl, ctrl.seq, ctrl.follows)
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
                        let state = if seq == live.commit {
                            Some(Arc::new(super::mem_history::past(&live)))
                        } else {
                            m.get(seq)
                        };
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
                let state = if seq == live.commit {
                    Some(Arc::new(super::mem_history::past(&live)))
                } else {
                    m.get(seq)
                };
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
        let Some(mem) = &self.mem_history else {
            return;
        };
        self.failpoint("replay-settle-before-lock");
        // Acquire the writer lock in the standard writer -> mem_history -> catalog order
        // so settlement never races with in-flight commit publication or reads a stale
        // head or fence floor.
        let w = self.guarded_writer();
        let head = w.head.seq;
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
}
