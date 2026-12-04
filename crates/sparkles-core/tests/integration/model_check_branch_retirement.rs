//! Bounded state-space model checks, lock-order acyclicity verification, and
//! real-store schedule tests for branch retirement, forced deletion, queued
//! group-commit writers, compaction, and pinned readers.

use oxrdf::{GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term};
use sparkles_core::branch::{BranchOptions, DeleteOptions};
use sparkles_core::commit::CommitKind;
use sparkles_core::error::Error;
use sparkles_core::guard::WriteOptions;
use sparkles_core::id::Id;
use sparkles_core::store::{Snapshot, Store, StoreOptions};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Barrier};
use tempfile::TempDir;

// ============================================================================
// Part 1: Deterministic BFS Model — Branch Retirement, Forced Delete, Queued
//         Writers, Compaction, Pinned Readers, and Same-Name Recreation
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Actor {
    Writer1,
    Writer2,
    Compactor,
    Deleter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum WriterPc {
    /// Not started yet.
    Init,
    /// Holding `writer` lock after passing `raw_writer` / `check_branch_writable`.
    Admitted,
    /// Grouped commit enqueued into `group.queue` and released `writer`; waiting for fence.
    GroupedQueued { seq: u8 },
    /// Grouped leader sealed batch (`group.syncing`) and is about to acquire `publish_fence.read`.
    GroupedSealing { batch_end: u8 },
    /// Holding `publish_fence.read`, executing WAL sync (`write_prefix`).
    GroupedSyncing { batch_end: u8 },
    /// WAL sync succeeded and `publish_fence.read` dropped; moving to `group.publishing`.
    GroupedPublishing { batch_end: u8 },
    /// Solo/memory commit holding `writer` + `publish_fence.read`, about to write & publish.
    SoloWriting { seq: u8 },
    /// Finished with `Ok(Receipt(seq))`.
    Committed { seq: u8 },
    /// Finished with `Err(no_such_branch)` / `Err(Poisoned)`.
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum CompactorPc {
    Idle,
    /// `compaction.running = true`, building candidate generation G1 outside writer lock.
    Building,
    /// Holding `writer`, about to acquire `publish_fence.read` and switch `CURRENT` to G1.
    SwitchAcquiringFence,
    /// Holding `writer` + `publish_fence.read`, checked `!deleted && !retired`, switching `CURRENT`.
    SwitchingCurrent,
    /// Switched `CURRENT` to G1 and dropped `publish_fence.read` before `CommitGuard::rekey`.
    RekeyingGuard,
    /// Abandoned cleanly (branch deleted/retired).
    Abandoned,
    /// Switched cleanly and cleared `compaction.running`.
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum DeleterPc {
    Init,
    /// Holding `holds.publishing` (+ optional `writer` if `!force`), `holds.state`,
    /// `metadata_publish_gate`, `table`, acquiring `publish_fence.write`.
    CommitAcquiringFence,
    /// Holding `publish_fence.write`, committing `branches.json` and setting `retired`/`deleted`.
    CommitPoint,
    /// Released table/fences; draining `writer` & `group` (and waiting for `!compaction.running`
    /// if `!retire`).
    DrainingWriter,
    /// Waiting for `compaction.running == false` before removing directory (non-retire only).
    WaitingCompaction,
    /// Directory renamed/removed (or kept read-only if retired); optionally recreate same name.
    ReadyToRecreate,
    /// Completed deletion and recreated a fresh branch under the same name.
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct DeleteScenario {
    force: bool,
    retire: bool,
    w1_grouped: bool,
    w2_grouped: bool,
    /// True = real `sparkles-core` protocol with `publish_fence`; false = pre-fix A2 negative control.
    enforce_publish_fence: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct BranchModelState {
    // Actors
    w1: WriterPc,
    w2: WriterPc,
    compactor: CompactorPc,
    deleter: DeleterPc,
    // Locks
    writer_holder: Option<Actor>,
    table_holder: Option<Actor>,
    publish_fence_readers: u8,
    publish_fence_writer: bool,
    // Branch & storage state
    table_live: bool,
    table_retired: bool,
    flag_deleted: bool,
    flag_retired: bool,
    writer_poisoned: bool,
    compaction_running: bool,
    dir_removed: bool,
    // Group coordinator state
    group_queued: u8,
    group_syncing: bool,
    group_publishing: bool,
    group_failed: bool,
    // Heads & generations
    speculative_head: u8,
    durable_wal_head: u8,
    published_head: u8,
    current_gen: u8,
    /// Commit sequence frozen at the moment `branches.json` committed deletion/retirement
    /// (excluding writes whose `publish_fence.read` already linearized before the commit point).
    committed_before_delete: BTreeSet<u8>,
    /// Commits that linearized durable writes AFTER the `branches.json` commit point (must stay empty!).
    published_after_delete: bool,
    /// Compaction switch that linearized AFTER the `branches.json` commit point (must stay false!).
    compacted_after_delete: bool,
    /// Pinned reader at `(gen = 0, commit = 0)`: `true` while its pinned generation remains intact.
    pinned_reader_intact: bool,
    /// Recreated same-name branch state: `Some((new_id, head))`.
    recreated_branch: Option<(u8, u8)>,
}

impl BranchModelState {
    fn initial() -> Self {
        Self {
            w1: WriterPc::Init,
            w2: WriterPc::Init,
            compactor: CompactorPc::Idle,
            deleter: DeleterPc::Init,
            writer_holder: None,
            table_holder: None,
            publish_fence_readers: 0,
            publish_fence_writer: false,
            table_live: true,
            table_retired: false,
            flag_deleted: false,
            flag_retired: false,
            writer_poisoned: false,
            compaction_running: false,
            dir_removed: false,
            group_queued: 0,
            group_syncing: false,
            group_publishing: false,
            group_failed: false,
            speculative_head: 0,
            durable_wal_head: 0,
            published_head: 0,
            current_gen: 0,
            committed_before_delete: BTreeSet::new(),
            published_after_delete: false,
            compacted_after_delete: false,
            pinned_reader_intact: true,
            recreated_branch: None,
        }
    }

    fn is_terminal(&self) -> bool {
        matches!(self.w1, WriterPc::Committed { .. } | WriterPc::Rejected)
            && matches!(self.w2, WriterPc::Committed { .. } | WriterPc::Rejected)
            && matches!(self.compactor, CompactorPc::Abandoned | CompactorPc::Done)
            && self.deleter == DeleterPc::Done
    }

    fn branch_stopped(&self) -> bool {
        self.flag_deleted || self.flag_retired
    }
}

fn check_branch_invariants(
    st: &BranchModelState,
    cfg: DeleteScenario,
    trace: &[&str],
) -> Result<(), String> {
    let ctx = || trace.join(" -> ");

    // Invariant 1: No writer may publish or durably commit after the delete/retire commit point.
    if st.published_after_delete {
        return Err(format!(
            "{}: writer durably committed/published AFTER branch deletion/retirement commit point",
            ctx()
        ));
    }

    // Invariant 2: No compaction may switch CURRENT after the delete/retire commit point.
    if st.compacted_after_delete {
        return Err(format!(
            "{}: compaction switched CURRENT AFTER branch deletion/retirement commit point",
            ctx()
        ));
    }

    // Invariant 3: Directory removal NEVER occurs while any writer, group stage, or compaction
    // is still active on the branch, and NEVER occurs for a retired branch (child history).
    if st.dir_removed {
        if cfg.retire {
            return Err(format!(
                "{}: retired branch directory was removed despite surviving child",
                ctx()
            ));
        }
        if st.publish_fence_readers > 0
            || st.group_syncing
            || st.group_publishing
            || st.compaction_running
        {
            return Err(format!(
                "{}: directory removed while work still active \
                 (fence_readers={}, syncing={}, publishing={}, compacting={})",
                ctx(),
                st.publish_fence_readers,
                st.group_syncing,
                st.group_publishing,
                st.compaction_running
            ));
        }
    }

    // Invariant 4: Every acknowledged commit must be <= durable_wal_head and <= published_head,
    // and must have linearized before deletion/retirement.
    for (name, pc) in [("w1", st.w1), ("w2", st.w2)] {
        if let WriterPc::Committed { seq } = pc {
            if seq > st.durable_wal_head || seq > st.published_head {
                return Err(format!(
                    "{}: {name} acknowledged seq {seq} ahead of durable={} / published={}",
                    ctx(),
                    st.durable_wal_head,
                    st.published_head
                ));
            }
            if !st.committed_before_delete.contains(&seq) && !st.table_live {
                return Err(format!(
                    "{}: {name} acknowledged seq {seq} not linearized before deletion",
                    ctx()
                ));
            }
        }
    }

    // Invariant 5: Pinned reader never sees torn state and always retains its original graph.
    if !st.pinned_reader_intact {
        return Err(format!(
            "{}: pinned reader observed torn/missing state",
            ctx()
        ));
    }

    // Invariant 6: Recreated branch with same name never inherits retired/deleted writes.
    if let Some((new_id, new_head)) = st.recreated_branch
        && (new_id != 2 || new_head != 0)
    {
        return Err(format!(
            "{}: recreated same-name branch inherited stale identity/head ({new_id}, {new_head})",
            ctx()
        ));
    }

    // Invariant 7: Mutual exclusion of publish_fence RwLock.
    if st.publish_fence_writer && st.publish_fence_readers > 0 {
        return Err(format!("{}: publish_fence RwLock violation", ctx()));
    }

    Ok(())
}

fn step_writer(
    st: &BranchModelState,
    actor: Actor,
    grouped: bool,
    cfg: DeleteScenario,
    out: &mut Vec<(BranchModelState, &'static str)>,
) {
    let pc = match actor {
        Actor::Writer1 => st.w1,
        Actor::Writer2 => st.w2,
        _ => unreachable!(),
    };
    let set_pc = |s: &mut BranchModelState, npc: WriterPc| match actor {
        Actor::Writer1 => s.w1 = npc,
        Actor::Writer2 => s.w2 = npc,
        _ => unreachable!(),
    };
    let tag = |w1_s: &'static str, w2_s: &'static str| {
        if actor == Actor::Writer1 { w1_s } else { w2_s }
    };

    match pc {
        WriterPc::Init => {
            if st.writer_holder.is_none() {
                let mut next = st.clone();
                if next.flag_deleted || next.flag_retired || next.writer_poisoned {
                    set_pc(&mut next, WriterPc::Rejected);
                    out.push((next, tag("w1_refused_init", "w2_refused_init")));
                } else {
                    next.writer_holder = Some(actor);
                    set_pc(&mut next, WriterPc::Admitted);
                    out.push((next, tag("w1_admit", "w2_admit")));
                }
            }
        }
        WriterPc::Admitted => {
            // Re-check branch writability and poison under writer lock.
            if st.branch_stopped() || st.writer_poisoned || (grouped && st.group_failed) {
                let mut next = st.clone();
                next.writer_holder = None;
                set_pc(&mut next, WriterPc::Rejected);
                out.push((next, tag("w1_refused_commit", "w2_refused_commit")));
                return;
            }
            if grouped {
                // Grouped commit: advance speculative head, enqueue into group.queue, release writer!
                let mut next = st.clone();
                next.speculative_head += 1;
                let seq = next.speculative_head;
                next.group_queued += 1;
                next.writer_holder = None;
                set_pc(&mut next, WriterPc::GroupedQueued { seq });
                out.push((next, tag("w1_enqueue", "w2_enqueue")));
            } else {
                // Solo/memory commit: wait for group idle (drain_predecessors), then acquire
                // publish_fence.read while holding writer!
                if st.group_queued == 0 && !st.group_syncing && !st.group_publishing {
                    if !cfg.enforce_publish_fence || !st.publish_fence_writer {
                        let mut next = st.clone();
                        if cfg.enforce_publish_fence {
                            next.publish_fence_readers += 1;
                        }
                        if cfg.enforce_publish_fence && next.branch_stopped() {
                            next.publish_fence_readers -= 1;
                            next.writer_holder = None;
                            set_pc(&mut next, WriterPc::Rejected);
                            out.push((next, tag("w1_solo_fenced", "w2_solo_fenced")));
                        } else {
                            next.speculative_head += 1;
                            let seq = next.speculative_head;
                            set_pc(&mut next, WriterPc::SoloWriting { seq });
                            out.push((next, tag("w1_solo_lock_fence", "w2_solo_lock_fence")));
                        }
                    }
                } else if !st.group_syncing && st.group_queued > 0 && !st.group_failed {
                    // Drain queued predecessors from other writer (fail or let leader finish).
                    // Modeled by letting the queued waiter drive its own fence.
                }
            }
        }
        WriterPc::GroupedQueued { seq } => {
            if st.published_head >= seq {
                // Another leader already synced & published our batch!
                let mut next = st.clone();
                set_pc(&mut next, WriterPc::Committed { seq });
                out.push((next, tag("w1_ticket_ok", "w2_ticket_ok")));
                return;
            }
            if st.group_failed && !st.group_syncing && !st.group_publishing {
                let mut next = st.clone();
                set_pc(&mut next, WriterPc::Rejected);
                out.push((next, tag("w1_ticket_failed", "w2_ticket_failed")));
                return;
            }
            // If no fence is currently syncing and queue is non-empty, lead the fence!
            if !st.group_syncing && !st.group_failed && st.group_queued > 0 {
                let mut next = st.clone();
                let batch_end = next.speculative_head;
                next.group_queued = 0;
                next.group_syncing = true;
                set_pc(&mut next, WriterPc::GroupedSealing { batch_end });
                out.push((next, tag("w1_seal_group", "w2_seal_group")));
            }
        }
        WriterPc::GroupedSealing { batch_end } => {
            // `write_prefix` acquires `publish_fence.read` and checks `check_branch_writable`.
            if !cfg.enforce_publish_fence || !st.publish_fence_writer {
                let mut next = st.clone();
                if cfg.enforce_publish_fence {
                    next.publish_fence_readers += 1;
                }
                if cfg.enforce_publish_fence && next.branch_stopped() {
                    next.publish_fence_readers -= 1;
                    next.group_syncing = false;
                    next.group_failed = true;
                    next.group_queued = 0;
                    set_pc(&mut next, WriterPc::Rejected);
                    out.push((
                        next,
                        tag("w1_write_prefix_fenced", "w2_write_prefix_fenced"),
                    ));
                } else {
                    set_pc(&mut next, WriterPc::GroupedSyncing { batch_end });
                    out.push((next, tag("w1_write_prefix_enter", "w2_write_prefix_enter")));
                }
            }
        }
        WriterPc::GroupedSyncing { batch_end } => {
            // WAL durability point!
            let mut next = st.clone();
            if !next.table_live {
                // Buggy negative-control detection: wrote to WAL after branch delete commit point!
                next.published_after_delete = true;
            } else {
                for s in (next.durable_wal_head + 1)..=batch_end {
                    next.committed_before_delete.insert(s);
                }
            }
            next.durable_wal_head = next.durable_wal_head.max(batch_end);
            if cfg.enforce_publish_fence {
                next.publish_fence_readers -= 1;
            }
            set_pc(&mut next, WriterPc::GroupedPublishing { batch_end });
            out.push((next, tag("w1_wal_synced", "w2_wal_synced")));
        }
        WriterPc::GroupedPublishing { batch_end } => {
            // Transition syncing -> publishing once any previous publisher finished.
            if !st.group_publishing {
                let mut next = st.clone();
                next.group_syncing = false;
                next.group_publishing = true;
                next.published_head = next.published_head.max(batch_end);
                // Publish completes and releases publishing stage.
                next.group_publishing = false;
                set_pc(&mut next, WriterPc::Committed { seq: batch_end });
                out.push((next, tag("w1_group_published", "w2_group_published")));
            }
        }
        WriterPc::SoloWriting { seq } => {
            let mut next = st.clone();
            if !next.table_live {
                next.published_after_delete = true;
            } else {
                next.committed_before_delete.insert(seq);
            }
            next.durable_wal_head = next.durable_wal_head.max(seq);
            next.published_head = next.published_head.max(seq);
            if cfg.enforce_publish_fence {
                next.publish_fence_readers -= 1;
            }
            next.writer_holder = None;
            set_pc(&mut next, WriterPc::Committed { seq });
            out.push((next, tag("w1_solo_published", "w2_solo_published")));
        }
        WriterPc::Committed { .. } | WriterPc::Rejected => {}
    }
}

fn step_compactor(
    st: &BranchModelState,
    cfg: DeleteScenario,
    out: &mut Vec<(BranchModelState, &'static str)>,
) {
    match st.compactor {
        CompactorPc::Idle => {
            let mut next = st.clone();
            if next.branch_stopped() || next.writer_poisoned {
                next.compactor = CompactorPc::Abandoned;
                out.push((next, "compact_skip_stopped"));
            } else {
                next.compaction_running = true;
                next.compactor = CompactorPc::Building;
                out.push((next, "compact_start"));
            }
        }
        CompactorPc::Building => {
            // Acquire writer lock to switch generation once group is drained/settled.
            if st.writer_holder.is_none()
                && st.group_queued == 0
                && !st.group_syncing
                && !st.group_publishing
            {
                let mut next = st.clone();
                if next.branch_stopped() || next.writer_poisoned || next.group_failed {
                    next.compaction_running = false;
                    next.compactor = CompactorPc::Abandoned;
                    out.push((next, "compact_abandon_pre_switch"));
                } else {
                    next.writer_holder = Some(Actor::Compactor);
                    next.compactor = CompactorPc::SwitchAcquiringFence;
                    out.push((next, "compact_lock_writer"));
                }
            }
        }
        CompactorPc::SwitchAcquiringFence => {
            if !cfg.enforce_publish_fence || !st.publish_fence_writer {
                let mut next = st.clone();
                if cfg.enforce_publish_fence {
                    next.publish_fence_readers += 1;
                }
                if next.branch_stopped() || next.writer_poisoned {
                    if cfg.enforce_publish_fence {
                        next.publish_fence_readers -= 1;
                    }
                    next.writer_holder = None;
                    next.compaction_running = false;
                    next.compactor = CompactorPc::Abandoned;
                    out.push((next, "compact_abandon_at_fence"));
                } else {
                    next.compactor = CompactorPc::SwitchingCurrent;
                    out.push((next, "compact_lock_fence"));
                }
            }
        }
        CompactorPc::SwitchingCurrent => {
            let mut next = st.clone();
            if !next.table_live {
                next.compacted_after_delete = true;
            }
            next.current_gen = 1;
            // Drop publish_fence immediately after `CURRENT` and `self.current` switch,
            // BEFORE `CommitGuard::rekey` (preserving lock hierarchy).
            if cfg.enforce_publish_fence {
                next.publish_fence_readers -= 1;
            }
            next.compactor = CompactorPc::RekeyingGuard;
            out.push((next, "compact_switch_current"));
        }
        CompactorPc::RekeyingGuard => {
            // `CommitGuard::rekey` runs under writer lock without holding publish_fence.
            // Pinned reader on generation 0 remains intact because generation GC honors pins.
            let mut next = st.clone();
            next.writer_holder = None;
            next.compaction_running = false;
            next.compactor = CompactorPc::Done;
            out.push((next, "compact_done"));
        }
        CompactorPc::Abandoned | CompactorPc::Done => {}
    }
}

fn step_deleter(
    st: &BranchModelState,
    cfg: DeleteScenario,
    out: &mut Vec<(BranchModelState, &'static str)>,
) {
    match st.deleter {
        DeleterPc::Init => {
            if cfg.force {
                // Force delete skips writer try_lock, acquires table directly.
                if st.table_holder.is_none() {
                    let mut next = st.clone();
                    next.table_holder = Some(Actor::Deleter);
                    next.deleter = DeleterPc::CommitAcquiringFence;
                    out.push((next, "delete_force_lock_table"));
                }
            } else {
                // Non-force delete uses non-blocking `writer.try_lock()` and requires idle group!
                if st.writer_holder.is_none()
                    && st.group_queued == 0
                    && !st.group_syncing
                    && !st.group_publishing
                    && st.table_holder.is_none()
                {
                    let mut next = st.clone();
                    next.writer_holder = Some(Actor::Deleter);
                    next.table_holder = Some(Actor::Deleter);
                    next.deleter = DeleterPc::CommitAcquiringFence;
                    out.push((next, "delete_checked_lock_writer_table"));
                }
            }
        }
        DeleterPc::CommitAcquiringFence => {
            if !cfg.enforce_publish_fence || st.publish_fence_readers == 0 {
                let mut next = st.clone();
                if cfg.enforce_publish_fence {
                    next.publish_fence_writer = true;
                }
                next.deleter = DeleterPc::CommitPoint;
                out.push((next, "delete_lock_publish_fence"));
            }
        }
        DeleterPc::CommitPoint => {
            // `branches.json` commit point + set retired/deleted flags BEFORE releasing fence/table.
            let mut next = st.clone();
            next.table_live = false;
            if cfg.retire {
                next.table_retired = true;
                next.flag_retired = true;
            } else {
                next.flag_deleted = true;
                if next.writer_holder == Some(Actor::Deleter) {
                    next.writer_poisoned = true;
                }
            }
            if cfg.enforce_publish_fence {
                next.publish_fence_writer = false;
            }
            next.table_holder = None;
            next.deleter = DeleterPc::DrainingWriter;
            out.push((next, "delete_commit_point"));
        }
        DeleterPc::DrainingWriter => {
            // Release already-held writer (if non-force) or acquire writer + drain group.
            if st.writer_holder == Some(Actor::Deleter) {
                // Non-force already held writer; release it without taking `opening` under writer!
                let mut next = st.clone();
                next.writer_holder = None;
                next.deleter = if cfg.retire {
                    DeleterPc::ReadyToRecreate
                } else {
                    DeleterPc::WaitingCompaction
                };
                out.push((next, "delete_release_checked_writer"));
            } else if st.writer_holder.is_none() {
                // Force delete acquires writer, waits for active group fences (`drain_group`)!
                if !st.group_syncing && !st.group_publishing {
                    let mut next = st.clone();
                    if next.group_queued > 0 {
                        // Drain queued batch: since deleted/retired is set, write_prefix fails it.
                        next.group_queued = 0;
                        next.group_failed = true;
                    }
                    if !cfg.retire {
                        next.writer_poisoned = true;
                    }
                    next.deleter = if cfg.retire {
                        DeleterPc::ReadyToRecreate
                    } else {
                        DeleterPc::WaitingCompaction
                    };
                    out.push((next, "delete_drain_writer_and_group"));
                }
            }
        }
        DeleterPc::WaitingCompaction => {
            // Wait until `compaction.running == false`, then remove branch directory.
            if !st.compaction_running {
                let mut next = st.clone();
                next.dir_removed = true;
                next.deleter = DeleterPc::ReadyToRecreate;
                out.push((next, "delete_remove_dir"));
            }
        }
        DeleterPc::ReadyToRecreate => {
            // Recreate a new branch with the same name (`branch_id = 2, head = 0`).
            let mut next = st.clone();
            next.recreated_branch = Some((2, 0));
            next.deleter = DeleterPc::Done;
            out.push((next, "recreate_same_name_branch"));
        }
        DeleterPc::Done => {}
    }
}

#[derive(Debug)]
struct BranchBfsStats {
    states: usize,
    transitions: usize,
    terminal_states: usize,
}

fn explore_branch_scenario(cfg: DeleteScenario) -> Result<BranchBfsStats, String> {
    let init = BranchModelState::initial();
    let mut visited: BTreeSet<BranchModelState> = BTreeSet::new();
    let mut queue: VecDeque<(BranchModelState, Vec<&'static str>)> = VecDeque::new();
    visited.insert(init.clone());
    queue.push_back((init, Vec::new()));

    let mut transitions = 0usize;
    let mut terminal_states = 0usize;

    while let Some((st, trace)) = queue.pop_front() {
        check_branch_invariants(&st, cfg, &trace)?;

        if st.is_terminal() {
            terminal_states += 1;
            continue;
        }

        let mut next_states: Vec<(BranchModelState, &'static str)> = Vec::new();
        step_writer(&st, Actor::Writer1, cfg.w1_grouped, cfg, &mut next_states);
        step_writer(&st, Actor::Writer2, cfg.w2_grouped, cfg, &mut next_states);
        step_compactor(&st, cfg, &mut next_states);
        step_deleter(&st, cfg, &mut next_states);

        if next_states.is_empty() {
            return Err(format!(
                "DEADLOCK detected at non-terminal state after [{}]: {st:?}",
                trace.join(" -> ")
            ));
        }

        for (next, label) in next_states {
            transitions += 1;
            if visited.insert(next.clone()) {
                let mut next_trace = trace.clone();
                next_trace.push(label);
                queue.push_back((next, next_trace));
            }
        }
    }

    Ok(BranchBfsStats {
        states: visited.len(),
        transitions,
        terminal_states,
    })
}

#[test]
fn model_check_branch_retirement_and_forced_deletion_exhaustive_bfs() {
    let mut total_states = 0usize;
    let mut total_transitions = 0usize;
    let mut total_terminals = 0usize;
    let mut scenarios = 0usize;

    // Explore all 16 combinations of:
    //   force ∈ {false, true} × retire ∈ {false, true} × w1_grouped ∈ {false, true} × w2_grouped ∈ {false, true}
    for force in [false, true] {
        for retire in [false, true] {
            for w1_grouped in [false, true] {
                for w2_grouped in [false, true] {
                    let cfg = DeleteScenario {
                        force,
                        retire,
                        w1_grouped,
                        w2_grouped,
                        enforce_publish_fence: true,
                    };
                    let stats = explore_branch_scenario(cfg).unwrap_or_else(|e| {
                        panic!("invariant/deadlock failure on {cfg:?}: {e}");
                    });
                    assert!(
                        stats.terminal_states > 0,
                        "scenario {cfg:?} reached zero terminal states"
                    );
                    total_states += stats.states;
                    total_transitions += stats.transitions;
                    total_terminals += stats.terminal_states;
                    scenarios += 1;
                }
            }
        }
    }

    assert_eq!(scenarios, 16);
    assert!(
        total_states > 1_000,
        "expected rich explored schedule state space, got {total_states}"
    );
    eprintln!(
        "[model_check_branch_retirement] exhaustive schedule BFS: {scenarios} scenarios, \
         {total_states} unique states, {total_transitions} transitions, {total_terminals} terminal states, 0 deadlocks"
    );

    // Negative control (A2): removing `publish_fence` on forced deletion MUST be caught!
    let buggy_a2 = DeleteScenario {
        force: true,
        retire: false,
        w1_grouped: true,
        w2_grouped: false,
        enforce_publish_fence: false,
    };
    let err = explore_branch_scenario(buggy_a2)
        .expect_err("un-fenced forced-deletion model must catch post-delete publication");
    assert!(
        err.contains("AFTER branch deletion/retirement commit point"),
        "unexpected A2 negative-control error: {err}"
    );
}

// ============================================================================
// Part 2: Exhaustive Lock-Order Graph Acyclicity Verification (DFS)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum LockId {
    FamilyGate,
    HoldsPublishing,
    Opening,
    Writer,
    HoldsState,
    MetadataPublishGate,
    Table,
    Stores,
    PublishFence,
    GroupState,
    GroupVocab,
    SidecarFence,
    History,
    Catalog,
    Replication,
    Annotations,
}

fn find_cycle(edges: &BTreeMap<LockId, BTreeSet<LockId>>) -> Option<Vec<LockId>> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Color {
        Unvisited,
        Visiting,
        Visited,
    }
    let mut color: BTreeMap<LockId, Color> = BTreeMap::new();
    let mut stack: Vec<LockId> = Vec::new();

    fn dfs(
        node: LockId,
        edges: &BTreeMap<LockId, BTreeSet<LockId>>,
        color: &mut BTreeMap<LockId, Color>,
        stack: &mut Vec<LockId>,
    ) -> Option<Vec<LockId>> {
        color.insert(node, Color::Visiting);
        stack.push(node);
        if let Some(neighbors) = edges.get(&node) {
            for &next in neighbors {
                match color.get(&next).copied().unwrap_or(Color::Unvisited) {
                    Color::Visiting => {
                        let start = stack.iter().position(|&n| n == next).unwrap();
                        let mut cycle = stack[start..].to_vec();
                        cycle.push(next);
                        return Some(cycle);
                    }
                    Color::Unvisited => {
                        if let Some(cycle) = dfs(next, edges, color, stack) {
                            return Some(cycle);
                        }
                    }
                    Color::Visited => {}
                }
            }
        }
        stack.pop();
        color.insert(node, Color::Visited);
        None
    }

    for &node in edges.keys() {
        if color.get(&node).copied().unwrap_or(Color::Unvisited) == Color::Unvisited
            && let Some(cycle) = dfs(node, edges, &mut color, &mut stack)
        {
            return Some(cycle);
        }
    }
    None
}

/// Build the directed blocking lock-acquisition graph matching `sparkles-core`'s actual
/// branch, group-commit, compaction, sidecar, and replication paths.
fn build_core_lock_graph(
    include_legacy_retire_writer_to_opening: bool,
) -> BTreeMap<LockId, BTreeSet<LockId>> {
    use LockId::*;
    // Each chain `[L1, L2, ..., Lk]` represents a real code path that holds `Li` while
    // blocking on `Lj` (for `i < j`). Non-blocking `try_lock()` calls cannot block and
    // therefore do not add blocking wait-for edges.
    let mut chains: Vec<(&'static str, Vec<LockId>)> = vec![
        // `delete_branch_with_checked_id` commit phase (`branching.rs:4442-4623`)
        // (Note: `writer` is `try_lock()`, non-blocking; `stores` is dropped before `publish_fence`).
        (
            "delete_branch_commit",
            vec![
                FamilyGate,
                HoldsPublishing,
                HoldsState,
                MetadataPublishGate,
                Table,
                PublishFence,
            ],
        ),
        (
            "delete_branch_commit_stores",
            vec![
                FamilyGate,
                HoldsPublishing,
                HoldsState,
                MetadataPublishGate,
                Table,
                Stores,
            ],
        ),
        // `delete_branch` cleanup phase (`branching.rs:4626-4688`): `opening` is dropped
        // BEFORE locking `writer`, and `sidecar_fence` is acquired under `writer`.
        (
            "delete_branch_cleanup_open",
            vec![FamilyGate, Opening, Stores],
        ),
        (
            "delete_branch_cleanup_drain",
            vec![FamilyGate, Writer, GroupState],
        ),
        (
            "delete_branch_cleanup_sidecar",
            vec![FamilyGate, Writer, SidecarFence],
        ),
        // `create_branch` (`branching.rs:3712-3825`)
        ("create_branch_table", vec![FamilyGate, Opening, Table]),
        (
            "create_branch_refresh_holds",
            vec![FamilyGate, Opening, Stores],
        ),
        (
            "create_branch_install_holds",
            vec![FamilyGate, Opening, History],
        ),
        // `open_store_with_mode` (`branching.rs:1261-1356`)
        ("open_store", vec![Opening, Table, Stores]),
        // `WriteTxn::commit` solo/memory path (`store.rs:10686-10990`, `publish.rs:120-185`):
        // `publish_fence` and `metadata_publish_gate` drop BEFORE `CommitGuard::committed`.
        (
            "write_txn_solo_fences",
            vec![FamilyGate, Writer, MetadataPublishGate, PublishFence],
        ),
        (
            "write_txn_solo_publish",
            vec![FamilyGate, Writer, PublishFence, Catalog],
        ),
        (
            "write_txn_solo_group_drive",
            vec![FamilyGate, Writer, PublishFence, GroupVocab],
        ),
        // `WriteTxn::commit` grouped path (`group.rs:541-557`, `741-755`, `1271-1295`):
        // Enqueue releases `writer` BEFORE `drive_sealed`; `drive_sealed` acquires
        // `publish_fence.read()` BEFORE `self.vocab.lock()`, matching the solo lock order
        // `PublishFence -> GroupVocab`.
        ("group_enqueue", vec![FamilyGate, Writer, GroupState]),
        ("group_write_prefix", vec![PublishFence, GroupVocab]),
        // `compact_inner` + `Publication::Switch` (`compaction.rs:1400-1495`, `publish.rs:97-116`):
        // `publish_fence` drops right after `current.store` BEFORE `CommitGuard::rekey`.
        ("compact_switch", vec![FamilyGate, Writer, PublishFence]),
        ("compact_history", vec![FamilyGate, Writer, History]),
        // `apply_replicated_envelopes` / `promote` / `adopt_lineage` (`store/replication.rs`)
        (
            "replication_apply_meta",
            vec![FamilyGate, Writer, PublishFence, Replication],
        ),
        (
            "replication_apply_anns",
            vec![FamilyGate, Writer, PublishFence, Annotations],
        ),
        (
            "replication_apply_cat",
            vec![FamilyGate, Writer, PublishFence, Catalog],
        ),
        ("replication_history", vec![FamilyGate, Writer, History]),
        // `with_sidecar_write_fence` (`branching.rs:2157-2182`)
        // Wait: `with_sidecar_write_fence` acquires `SidecarFence` -> `Table`!
        // Notice `delete_branch` drops `Table` BEFORE taking `SidecarFence` (lines 4620 vs 4640/4677).
        ("sidecar_write_fence", vec![SidecarFence, Table]),
        // `CommitGuard::committed` / `CommitGuard::rekey` (runs with `Writer` held, AFTER
        // dropping `MetadataPublishGate` and `PublishFence`): may read `HoldsState`.
        ("guard_callback_holds", vec![FamilyGate, Writer, HoldsState]),
    ];

    if include_legacy_retire_writer_to_opening {
        // Pre-fix `branching.rs:4632`: held `Writer` while locking `Opening`, alongside
        // `open_store`'s `Opening -> Table` and a `Opening -> Writer` wait path.
        chains.push(("legacy_retire_writer_opening", vec![Writer, Opening]));
        chains.push(("open_store_poison_writer", vec![Opening, Table, Writer]));
    }

    let mut graph: BTreeMap<LockId, BTreeSet<LockId>> = BTreeMap::new();
    for (_, chain) in chains {
        for i in 0..chain.len() {
            graph.entry(chain[i]).or_default();
            for j in (i + 1)..chain.len() {
                graph.entry(chain[i]).or_default().insert(chain[j]);
            }
        }
    }
    graph
}

#[test]
fn model_check_branch_lock_graph_acyclicity_dfs() {
    let graph = build_core_lock_graph(false);
    let edge_count: usize = graph.values().map(BTreeSet::len).sum();
    if let Some(cycle) = find_cycle(&graph) {
        panic!("Lock-order cycle detected in sparkles-core lock graph: {cycle:?}");
    }
    assert!(edge_count > 30);
    eprintln!(
        "[model_check_branch_retirement] lock-order DFS: {} locks, {} directed edges, strictly acyclic (0 cycles)",
        graph.len(),
        edge_count
    );

    // Negative control 1: re-introducing the pre-fix `Writer -> Opening` nesting with
    // `Opening -> Table -> Writer` MUST be flagged as a cycle!
    let cyclic = build_core_lock_graph(true);
    let cycle = find_cycle(&cyclic).expect("cyclic lock graph must be detected by DFS");
    assert!(
        cycle.contains(&LockId::Writer) && cycle.contains(&LockId::Opening),
        "expected Writer <-> Opening cycle, got {cycle:?}"
    );

    // Negative control 2: re-introducing the pre-fix `GroupVocab -> PublishFence` inversion
    // discovered by this model checker in `group.rs::write_prefix` MUST be flagged as a cycle!
    let mut vocab_inverted = build_core_lock_graph(false);
    vocab_inverted
        .entry(LockId::GroupVocab)
        .or_default()
        .insert(LockId::PublishFence);
    let vocab_cycle =
        find_cycle(&vocab_inverted).expect("GroupVocab <-> PublishFence inversion must be caught");
    assert!(
        vocab_cycle.contains(&LockId::PublishFence) && vocab_cycle.contains(&LockId::GroupVocab),
        "expected PublishFence <-> GroupVocab cycle, got {vocab_cycle:?}"
    );
}

// ============================================================================
// Part 3: Real-Store Branch Retirement, Forced Deletion & Pinned Reader Matrix
// ============================================================================

fn ex(local: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("http://example.org/{local}"))
}

fn quad(s: &str, p: &str, o: &str) -> Quad {
    Quad::new(
        NamedOrBlankNode::NamedNode(ex(s)),
        ex(p),
        Term::Literal(Literal::new_simple_literal(o)),
        GraphName::DefaultGraph,
    )
}

fn snap_quads(snap: &Snapshot) -> BTreeSet<String> {
    let mut rows = BTreeSet::new();
    snap.for_each_quad(|q| {
        rows.insert(snap.quad_to_terms(q).unwrap().to_string());
        Ok(())
    })
    .unwrap();
    rows
}

fn insert_one(store: &Store, kind: CommitKind, q: &Quad) -> Result<u64, Error> {
    let mut tx = store.try_write_with(kind, WriteOptions::default())?;
    let ids = [
        tx.intern(&q.subject.clone().into())?,
        tx.intern(&q.predicate.clone().into())?,
        tx.intern(&q.object)?,
        Id::DEFAULT_GRAPH,
    ];
    tx.insert(ids)?;
    Ok(tx.commit()?.commit.seq)
}

#[test]
fn real_store_branch_retirement_and_forced_deletion_fence_all_writers_and_preserve_readers() {
    for mode in ["in-memory", "persistent-solo", "persistent-grouped"] {
        let dir = TempDir::new().unwrap();
        let main = Arc::new(match mode {
            "in-memory" => Store::in_memory(StoreOptions::default()),
            "persistent-solo" => Store::open(
                dir.path(),
                StoreOptions {
                    group_commit: false,
                    ..StoreOptions::default()
                },
            )
            .unwrap(),
            "persistent-grouped" => Store::open(
                dir.path(),
                StoreOptions {
                    group_commit: true,
                    ..StoreOptions::default()
                },
            )
            .unwrap(),
            _ => unreachable!(),
        });

        insert_one(&main, CommitKind::Update, &quad("base", "p", "0")).unwrap();

        // --- Sub-scenario A: Retirement (`reparent: true` with child branch) ---
        // Test fresh transactions AND already-admitted transactions across Update, Merge, Embed.
        for kind in [CommitKind::Update, CommitKind::Merge, CommitKind::Embed] {
            let bname = format!("retire-{kind:?}");
            let cname = format!("child-{kind:?}");
            main.create_branch(&bname, &BranchOptions::default())
                .unwrap();
            let retained = main.branch(&bname).unwrap();
            let old_id = retained.dataset_id();
            insert_one(&retained, CommitKind::Update, &quad("pre", "p", "1")).unwrap();
            let pinned_reader = retained.snapshot();
            let pinned_expected = snap_quads(&pinned_reader);

            // Create a child branch so deleting `bname` with `reparent: true` RETIRES it.
            main.create_branch(
                &cname,
                &BranchOptions {
                    from: bname.clone(),
                    ..BranchOptions::default()
                },
            )
            .unwrap();

            // Admit a WriteTxn on `retained` BEFORE retirement (not yet committed).
            // Retire `bname` from another thread if non-force, or with `force: true`!
            // Note: because `try_write_with` holds `retained.writer`, we test BOTH:
            // (1) Retire `bname` while no txn is active, then attempt fresh writes of `kind`.
            // (2) Admit a txn before forced retirement (`force: true, reparent: true`), commit after!
            let mut admitted = retained
                .try_write_with(kind, WriteOptions::default())
                .unwrap();
            let q_after = quad("after-admitted", "p", "bad");
            let ids = [
                admitted.intern(&q_after.subject.clone().into()).unwrap(),
                admitted.intern(&q_after.predicate.clone().into()).unwrap(),
                admitted.intern(&q_after.object).unwrap(),
                Id::DEFAULT_GRAPH,
            ];
            admitted.insert(ids).unwrap();

            // Delete with `force: true, reparent: true` on another thread while `admitted` holds
            // `retained.writer`: its commit point runs BEFORE `admitted` finishes, then drains writer!
            let main_c = Arc::clone(&main);
            let bname_c = bname.clone();
            let del_thread = std::thread::spawn(move || {
                main_c.delete_branch_with(
                    &bname_c,
                    &DeleteOptions {
                        force: true,
                        reparent: true,
                        release_holds: false,
                    },
                )
            });

            // Wait until the retirement commit point flips `retired` / removes name from live table.
            while main.branch(&bname).is_ok() {
                std::thread::yield_now();
            }

            // Now `admitted` attempts to commit AFTER retirement commit point: MUST BE REFUSED!
            let commit_res = admitted.commit();
            assert!(
                commit_res.is_err(),
                "mode={mode} kind={kind:?}: already-admitted txn must NOT commit after retirement commit point"
            );
            del_thread.join().unwrap().unwrap();

            // Fresh write of `kind` on the retained handle must ALSO be refused!
            let fresh_res = insert_one(&retained, kind, &quad("fresh", "p", "bad"));
            assert!(
                fresh_res.is_err(),
                "mode={mode} kind={kind:?}: fresh txn on retired handle must be refused"
            );

            // Pinned reader retains its exact pre-retirement graph without torn state!
            assert_eq!(snap_quads(&pinned_reader), pinned_expected);
            assert_eq!(snap_quads(&retained.snapshot()), pinned_expected);

            // Recreate a new branch with the EXACT SAME NAME: must get fresh UUID and stay clean!
            main.create_branch(&bname, &BranchOptions::default())
                .unwrap();
            let recreated = main.branch(&bname).unwrap();
            assert_ne!(recreated.dataset_id(), old_id);
            assert_eq!(recreated.head_commit().seq, main.head_commit().seq);
            assert!(
                insert_one(&retained, kind, &quad("stale-handle", "p", "bad")).is_err(),
                "retired handle must never write into recreated same-name branch"
            );
            assert_eq!(recreated.head_commit().seq, main.head_commit().seq);

            // Clean up child and recreated branch.
            main.delete_branch_with(
                &cname,
                &DeleteOptions {
                    force: true,
                    reparent: false,
                    release_holds: false,
                },
            )
            .unwrap();
            main.delete_branch_with(
                &bname,
                &DeleteOptions {
                    force: true,
                    reparent: false,
                    release_holds: false,
                },
            )
            .unwrap();
        }

        // --- Sub-scenario B: Concurrent queued writers + pinned reader vs forced deletion ---
        for round in 0..6u32 {
            let bname = format!("race-{round}");
            main.create_branch(&bname, &BranchOptions::default())
                .unwrap();
            let branch = main.branch(&bname).unwrap();
            let old_id = branch.dataset_id();
            insert_one(&branch, CommitKind::Update, &quad("init", "p", "0")).unwrap();
            let pinned = branch.snapshot();
            let pinned_quads = snap_quads(&pinned);

            let barrier = Barrier::new(3);
            let (seqs1, seqs2) = std::thread::scope(|s| {
                let b1 = &branch;
                let bar1 = &barrier;
                let t1 = s.spawn(move || {
                    bar1.wait();
                    let mut ok_seqs = Vec::new();
                    for i in 0..4u32 {
                        match insert_one(
                            b1,
                            CommitKind::Update,
                            &quad(&format!("w1-{round}-{i}"), "p", "1"),
                        ) {
                            Ok(seq) => ok_seqs.push(seq),
                            Err(_) => break,
                        }
                    }
                    ok_seqs
                });

                let b2 = &branch;
                let bar2 = &barrier;
                let t2 = s.spawn(move || {
                    bar2.wait();
                    let mut ok_seqs = Vec::new();
                    for i in 0..4u32 {
                        match insert_one(
                            b2,
                            CommitKind::Update,
                            &quad(&format!("w2-{round}-{i}"), "p", "2"),
                        ) {
                            Ok(seq) => ok_seqs.push(seq),
                            Err(_) => break,
                        }
                    }
                    ok_seqs
                });

                barrier.wait();
                main.delete_branch_with(
                    &bname,
                    &DeleteOptions {
                        force: true,
                        reparent: false,
                        release_holds: false,
                    },
                )
                .unwrap();

                (t1.join().unwrap(), t2.join().unwrap())
            });
            // After forced deletion completes, NO write on the retained handle may ever succeed!
            assert!(
                insert_one(&branch, CommitKind::Update, &quad("post-del", "p", "bad")).is_err()
            );
            assert!(
                insert_one(&branch, CommitKind::Merge, &quad("post-del-m", "p", "bad")).is_err()
            );
            assert!(
                insert_one(&branch, CommitKind::Embed, &quad("post-del-e", "p", "bad")).is_err()
            );
            // All acknowledged commits must have distinct sequences strictly <= final head.
            let mut all_seqs: Vec<u64> = seqs1.into_iter().chain(seqs2).collect();
            all_seqs.sort_unstable();
            let unique: BTreeSet<u64> = all_seqs.iter().copied().collect();
            assert_eq!(unique.len(), all_seqs.len());
            if let Some(&max_seq) = all_seqs.last() {
                assert!(max_seq <= branch.head_commit().seq);
            }
            // Pinned reader still sees its exact original graph!
            assert_eq!(snap_quads(&pinned), pinned_quads);

            // Recreate same name immediately after forced delete.
            main.create_branch(&bname, &BranchOptions::default())
                .unwrap();
            let fresh = main.branch(&bname).unwrap();
            assert_ne!(fresh.dataset_id(), old_id);
            assert_eq!(fresh.head_commit().seq, main.head_commit().seq);
            main.delete_branch_with(
                &bname,
                &DeleteOptions {
                    force: true,
                    reparent: false,
                    release_holds: false,
                },
            )
            .unwrap();
        }
    }
}
