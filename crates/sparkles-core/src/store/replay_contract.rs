//! Store wiring for the unified retained-position, replay fence, and write/publication
//! baseline contract (Wave D item 2: history `52`, replication `74`, CDC/outbox `467`/`339`,
//! and write baseline `X06`/`600`/`1490`/`996`/`421`).
//!
//! # Lock order and hot-path cost
//!
//! - Ordinary writes (`Store::publish_committed`, `store/group.rs`) never acquire
//!   `replay_fences.state`.
//! - `HistoryState::needed` reads only the lock-free `ArcSwap<ReplayFenceSnapshot>`, and
//!   `ChangeLog::enforce_locked` reads only the shared `AtomicU64` floor (`u64::MAX` when
//!   no fence is active).
//! - Fence acquisition publishes the tentative protection before verifying readability
//!   under `history` / `mem_history` / `changelog` locks (matching `store/holds.rs`),
//!   so a concurrent compaction or retention pass cannot prune the pinned commit during
//!   acquisition.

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

/// Cloneable lock-free handle held by `HistoryState` to observe active replay fences
/// without taking any fence mutex.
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
}

impl Default for ReplayFences {
    fn default() -> Self {
        Self {
            state: Mutex::new(BTreeMap::new()),
            view: ReplayFenceView::default(),
            floor: Arc::new(AtomicU64::new(u64::MAX)),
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

    fn publish_locked(&self, map: &BTreeMap<uuid::Uuid, ReplayFence>, now_ms: i64) {
        let snap = ReplayFenceSnapshot::from_records(map.values());
        let floor = snap.floor_at(now_ms).unwrap_or(u64::MAX);
        self.view.snapshot.store(Arc::new(snap));
        self.floor.store(floor, Ordering::Release);
    }
}

/// Reverts tentative fence publication if readability verification fails during
/// [`Store::pin_replay_fence`].
struct UnpublishedFence<'a> {
    fences: &'a ReplayFences,
    previous_view: Option<Arc<ReplayFenceSnapshot>>,
    previous_floor: u64,
}

impl Drop for UnpublishedFence<'_> {
    fn drop(&mut self) {
        if let Some(prev) = self.previous_view.take() {
            self.fences.view.snapshot.store(prev);
            self.fences
                .floor
                .store(self.previous_floor, Ordering::Release);
        }
    }
}

/// Result of a validated replay step over [`Store::replay_changes`].
pub struct ReplayPage {
    /// The validated cursor this page started after.
    pub after: ReplayCursor,
    /// The cursor to persist after processing `commits` (unchanged when caught up).
    pub next_cursor: ReplayCursor,
    /// Encoded opaque token for `next_cursor`.
    pub next_token: ReplayToken,
    /// The store's published head coordinate when this page was read.
    pub head_position: RetainedPosition,
    /// Ordered business commits replayed after `after.position.commit_seq`.
    pub commits: Vec<CommitChanges>,
    /// Which storage source served `commits` (`None` when caught up or control-only).
    pub source: Option<ReplaySource>,
    /// Whether `next_cursor` has reached `head_position` on both business commits and
    /// tracked control frames.
    pub caught_up: bool,
    /// When business commits are caught up but control-only frames (`follows == head`)
    /// are available after `after.position.control_seq`, holds `Some((from, through))`.
    pub control_frames_available: Option<(u64, u64)>,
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
    /// flushing any pending change-log queue first when `from_commit` falls below the
    /// live head so recently published commits are visible without false gaps.
    pub fn retained_window(
        &self,
        control_epoch: Option<u64>,
        inspect_from: Option<u64>,
    ) -> Result<RetainedWindow> {
        let now = self.now_ms();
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

        let mut changelog_range = None;
        let mut changelog_gaps = Vec::new();
        if let Some(log) = self.changelog.as_ref().filter(|l| l.is_enabled()) {
            log.flush(false)?;
            let status = log.status();
            if let (Some(first), Some(last)) = (status.first, status.last) {
                changelog_range = Some((first, last));
                let scan_from = inspect_from.unwrap_or(first).max(first);
                let scan_to = head_commit.min(last);
                if scan_from <= scan_to {
                    for hole in log.unrecorded_in(scan_from, scan_to)? {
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

        Ok(RetainedWindow {
            epoch: self.position_epoch(control_epoch),
            head_commit,
            head_control_seq: control.as_ref().map(|c| c.seq),
            control_follows: control.as_ref().map(|c| c.follows),
            generation,
            reconstructable,
            changelog_range,
            changelog_gaps,
            active_fence_floor,
        })
    }

    /// Pin commit `pinned_commit` (and the contiguous replay suffix through head) under a
    /// bounded retention fence so neither generation GC nor change-log pruning evicts
    /// unread commits while the fence is live and unexpired.
    ///
    /// Re-pinning the same `id` with identical `(domain, label, pinned_commit,
    /// control_seq)` is idempotent and refreshes its expiry (`created: false`).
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
        let now = self.now_ms();
        let expires_ms = ttl_ms.map(|ttl| now.saturating_add(ttl.min(i64::MAX as u64) as i64));

        let mut map = self.replay_fences.state.lock();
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
        }

        if let Some(existing) = map.get_mut(&id) {
            if existing.domain == domain
                && existing.label == label
                && existing.pinned_commit == pinned_commit
                && existing.control_seq == control_seq
            {
                existing.updated_ms = now;
                existing.expires_ms = expires_ms;
                let out = existing.clone();
                self.replay_fences.publish_locked(&map, now);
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

        // Publish protection before verifying readability, rolling back on refusal.
        let mut next = map.clone();
        next.insert(id, fence.clone());
        let mut undo = UnpublishedFence {
            fences: &self.replay_fences,
            previous_view: Some(self.replay_fences.view.snapshot.load_full()),
            previous_floor: self.replay_fences.floor.load(Ordering::Acquire),
        };
        self.replay_fences.publish_locked(&next, now);

        self.verify_replay_pin_readable(pinned_commit, control_seq)?;

        undo.previous_view = None;
        *map = next;
        Ok((fence, true))
    }

    /// Monotonically advance an existing replay fence to `next_commit` (and optional
    /// `next_control_seq`), refreshing its TTL if provided. Refuses backward movement.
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
        let now = self.now_ms();
        let control = self.control_state();
        let head = self.snapshot().commit;
        if next_commit > head {
            return Err(Error::NotFound(format!(
                "no commit {next_commit} (head is {head})"
            )));
        }
        if let Some(req_ctrl) = next_control_seq {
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
        }

        let updated = {
            let mut map = self.replay_fences.state.lock();
            let Some(fence) = map.get_mut(&id) else {
                return Err(ReplayRefusal::FenceMissing { fence_id: id }.into_error());
            };
            if fence.expires_ms.is_some_and(|e| e <= now) {
                map.remove(&id);
                self.replay_fences.publish_locked(&map, now);
                return Err(ReplayRefusal::FenceMissing { fence_id: id }.into_error());
            }
            if next_commit < fence.pinned_commit {
                return Err(Error::Conflict(format!(
                    "replay fence {id} cannot regress from commit {} to {next_commit}",
                    fence.pinned_commit
                )));
            }
            match (fence.control_seq, next_control_seq) {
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
            fence.pinned_commit = next_commit;
            fence.control_seq = next_control_seq;
            fence.updated_ms = now;
            if let Some(ttl) = ttl_ms {
                fence.expires_ms = Some(now.saturating_add(ttl.min(i64::MAX as u64) as i64));
            }
            let out = fence.clone();
            self.replay_fences.publish_locked(&map, now);
            out
        };
        self.settle_mem_replay_holds(now);
        Ok(updated)
    }

    /// Release an active replay fence and allow reclaimed generations to be collected.
    pub fn release_replay_fence(&self, id: uuid::Uuid) -> bool {
        let now = self.now_ms();
        let removed = {
            let mut map = self.replay_fences.state.lock();
            let existed = map.remove(&id).is_some();
            if existed {
                self.replay_fences.publish_locked(&map, now);
            }
            existed
        };
        if removed {
            self.settle_mem_replay_holds(now);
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
            self.settle_mem_replay_holds(now_ms);
        }
        expired
    }

    /// List currently live (unexpired) replay retention fences on this store.
    pub fn replay_fences(&self) -> Vec<ReplayFence> {
        let now = self.now_ms();
        self.replay_fences
            .state
            .lock()
            .values()
            .filter(|f| f.expires_ms.is_none_or(|e| e > now))
            .cloned()
            .collect()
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
        if policy.require_live_fence
            && let Some(fence_id) = cursor.fence_id
        {
            let now = self.now_ms();
            let live = self
                .replay_fences
                .state
                .lock()
                .get(&fence_id)
                .is_some_and(|f| f.expires_ms.is_none_or(|e| e > now));
            if !live {
                return Err(ReplayRefusal::FenceMissing { fence_id }.into_error());
            }
        }
        let inspect_from = Some(cursor.position.commit_seq.saturating_add(1));
        let window = self.retained_window(control_epoch, inspect_from)?;
        window
            .evaluate(cursor, policy)
            .map_err(ReplayRefusal::into_error)
    }

    /// Replay a bounded page of business changes using the unified [`ReplayCursor`]
    /// contract. Validates lineage/epoch/domain/scope, refuses pruned positions and
    /// disallowed gaps, handles idempotent caught-up and control-only frames, and returns
    /// an encoded [`ReplayToken`] for the next position.
    pub fn replay_changes(
        &self,
        cursor: &ReplayCursor,
        options: &ChangesOptions,
        policy: &ReplayPolicy,
        control_epoch: Option<u64>,
    ) -> Result<ReplayPage> {
        let decision = self.validate_replay_cursor(cursor, policy, control_epoch)?;
        let head_position = self.retained_position(control_epoch);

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
                business_head,
            } => {
                let mut next_pos = cursor.position;
                next_pos.commit_seq = business_head;
                next_pos.control_seq = Some(through_control_seq);
                next_pos.generation = head_position.generation;
                next_pos.event_ordinal = 0;
                let next_cursor = cursor.advance_to(next_pos)?;
                let next_token = next_cursor.encode_token()?;
                let caught_up = head_position.commit_seq == business_head
                    && head_position
                        .control_seq
                        .is_none_or(|h| h <= through_control_seq);
                Ok(ReplayPage {
                    after: cursor.clone(),
                    next_cursor,
                    next_token,
                    head_position,
                    commits: Vec::new(),
                    source: None,
                    caught_up,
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
                let page = self.changes(cursor.position.commit_seq, &bounded_opts)?;
                if !policy.allow_summary_commits
                    && let Some(incomplete) = page.commits.iter().find(|c| !c.complete())
                {
                    let window =
                        self.retained_window(control_epoch, Some(incomplete.commit.seq))?;
                    return Err(ReplayRefusal::GapDetected {
                        from_commit: incomplete.commit.seq,
                        to_commit: incomplete.commit.seq,
                        reason: GapKind::Summary,
                        head_commit: window.head_commit,
                        reconstructable: window.reconstructable,
                    }
                    .into_error());
                }

                let last_seq = page.next();
                let mut next_pos = cursor.position;
                next_pos.commit_seq = last_seq;
                next_pos.generation = head_position.generation;
                next_pos.event_ordinal = 0;
                // Only advance control_seq once business commits catch up to the head
                // observed alongside control_state, keeping control tracking conservative
                // across partial multi-page replays.
                if cursor.position.control_seq.is_some() && last_seq >= head_position.commit_seq {
                    next_pos.control_seq = head_position.control_seq;
                }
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
                    commits: page.commits,
                    source: Some(source),
                    caught_up,
                    control_frames_available: None,
                })
            }
        }
    }

    fn verify_replay_pin_readable(
        &self,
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
        }

        if let Some(hist) = &self.history {
            let h = hist.lock();
            let current = commit::generation_number(&live.generation.name);
            let in_gens = h
                .reconstructable(current, head)
                .iter()
                .any(|(a, b)| *a <= pinned_commit && pinned_commit <= *b);
            if in_gens {
                return Ok(());
            }
            // If generations no longer hold `pinned_commit`, allow pinning when the
            // change log still holds `pinned_commit + 1` (or `pinned_commit == head`).
            if let Some(log) = self.changelog.as_ref().filter(|l| l.is_enabled()) {
                log.flush(false)?;
                let st = log.status();
                let next = pinned_commit.saturating_add(1);
                if let (Some(first), Some(last)) = (st.first, st.last)
                    && first <= next
                    && next <= last
                {
                    return Ok(());
                }
            }
            let metadata = self.catalog.lock().get(pinned_commit);
            return Err(self.history_gone(&h, pinned_commit, head, None, metadata));
        }

        if let Some(mem) = &self.mem_history {
            let mut m = mem.lock();
            if m.replay_held.contains_key(&pinned_commit) {
                return Ok(());
            }
            let state = if live.commit == pinned_commit {
                Some(Arc::new(super::mem_history::past(&live)))
            } else {
                m.get(pinned_commit)
            };
            let metadata = m
                .kept_commit(pinned_commit)
                .or_else(|| self.catalog.lock().get(pinned_commit));
            match (state, metadata) {
                (Some(state), Some(commit)) => {
                    m.replay_held.insert(pinned_commit, (commit, state));
                    return Ok(());
                }
                (_, metadata) => {
                    drop(m);
                    // Allow pinning against the in-memory change log if it covers `next`.
                    if let Some(log) = self.changelog.as_ref().filter(|l| l.is_enabled()) {
                        log.flush(false)?;
                        let st = log.status();
                        let next = pinned_commit.saturating_add(1);
                        if let (Some(first), Some(last)) = (st.first, st.last)
                            && first <= next
                            && next <= last
                        {
                            return Ok(());
                        }
                    }
                    return Err(self.mem_gone(pinned_commit, head, None, metadata));
                }
            }
        }

        Ok(())
    }

    fn settle_mem_replay_holds(&self, now_ms: i64) {
        let Some(mem) = &self.mem_history else {
            return;
        };
        let floor = self.replay_fences.view.floor_at(now_ms);
        let head = self.snapshot().commit;
        let mut m = mem.lock();
        match floor {
            Some(min_seq) => m.replay_held.retain(|seq, _| *seq >= min_seq),
            None => m.replay_held.clear(),
        }
        let cat = self.catalog.lock();
        let ts = |s: u64| cat.get(s).map(|c| c.timestamp_ms);
        m.trim(head, now_ms, &ts);
    }
}
