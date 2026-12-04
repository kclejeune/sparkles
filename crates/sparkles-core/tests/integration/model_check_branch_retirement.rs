//! Bounded state-space model checks, lock-order acyclicity verification, and
//! real-store failpoint schedule tests for branch retirement, forced deletion,
//! queued group-commit writers (with concurrent publishing + syncing stages),
//! compaction, and pinned readers.

use oxrdf::{GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term};
use sparkles_core::branch::{BranchOptions, DeleteOptions};
use sparkles_core::commit::CommitKind;
use sparkles_core::error::Error;
use sparkles_core::guard::WriteOptions;
use sparkles_core::id::Id;
use sparkles_core::store::{Snapshot, Store, StoreOptions};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;

// ============================================================================
// Part 1: Deterministic BFS Model — Branch Retirement, Forced Delete, Queued
//         Writers (Split Publishing + Syncing), Compaction, Pinned Readers,
//         and Same-Name Branch Recreation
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
    /// WAL sync succeeded and `publish_fence.read` dropped; waiting for any prior publishing
    /// stage to clear so this prefix can enter `group.publishing`.
    GroupedSyncedWaitingToPublish { batch_end: u8 },
    /// Actively holding `group.publishing` while publishing commits (`group.syncing` is free,
    /// so a second prefix can seal and sync concurrently!).
    GroupedPublishingActive { batch_end: u8 },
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
    /// Negative control: if true, compaction GC drops generation 0 without respecting pinned readers.
    buggy_unpinned_gen_gc: bool,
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
    // Branch & storage state for branch slot 0 (old branch, id=1) and slot 1 (recreated, id=2).
    live_name_branch_id: Option<u8>,
    table_live: bool,
    table_retired: bool,
    flag_deleted: bool,
    flag_retired: bool,
    writer_poisoned: bool,
    compaction_running: bool,
    dir_removed: bool,
    // Group coordinator state (with independent syncing and publishing stages!)
    group_queued: u8,
    group_syncing: bool,
    group_publishing: bool,
    group_failed: bool,
    // Heads & generations for old branch (slot 0) and recreated same-name branch (slot 1).
    speculative_head: u8,
    durable_wal_head: u8,
    published_heads: [u8; 2],
    current_gen: u8,
    /// Whether generation 0's immutable state (pinned by `PinnedReader` at commit 0) remains
    /// readable and unmodified.
    gen0_files_alive: bool,
    gen0_content_version: u8,
    /// Pinned reader state: pinned to `(branch=0, gen=0, commit=0, expected_content=0)`.
    pinned_reader_holding: bool,
    /// Commits linearized BEFORE the `branches.json` commit point.
    committed_before_delete: BTreeSet<u8>,
    /// Commits that linearized durable writes AFTER the `branches.json` commit point (must stay false).
    published_after_delete: bool,
    /// Compaction switch that linearized AFTER the `branches.json` commit point (must stay false).
    compacted_after_delete: bool,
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
            live_name_branch_id: Some(1),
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
            published_heads: [0, 0],
            current_gen: 0,
            gen0_files_alive: true,
            gen0_content_version: 0,
            pinned_reader_holding: true,
            committed_before_delete: BTreeSet::new(),
            published_after_delete: false,
            compacted_after_delete: false,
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

    // Invariant 4: Every acknowledged commit must be <= durable_wal_head and <= published_heads[0],
    // and must have linearized before deletion/retirement.
    for (name, pc) in [("w1", st.w1), ("w2", st.w2)] {
        if let WriterPc::Committed { seq } = pc {
            if seq > st.durable_wal_head || seq > st.published_heads[0] {
                return Err(format!(
                    "{}: {name} acknowledged seq {seq} ahead of durable={} / published={}",
                    ctx(),
                    st.durable_wal_head,
                    st.published_heads[0]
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

    // Invariant 5: Pinned reader on generation 0 ALWAYS sees alive, unmodified generation-0 data.
    if st.pinned_reader_holding && (!st.gen0_files_alive || st.gen0_content_version != 0) {
        return Err(format!(
            "{}: pinned reader lost generation 0 or observed mutated content \
             (alive={}, version={})",
            ctx(),
            st.gen0_files_alive,
            st.gen0_content_version
        ));
    }

    // Invariant 6: Recreated branch with the same name (slot 1, id=2) must never inherit
    // writes or state from retained handles to the retired/deleted branch (slot 0, id=1).
    if st.live_name_branch_id == Some(2) && st.published_heads[1] != 0 {
        return Err(format!(
            "{}: recreated same-name branch (id=2) mutated by stale handle (head={})",
            ctx(),
            st.published_heads[1]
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
                if st.group_queued == 0
                    && !st.group_syncing
                    && !st.group_publishing
                    && (!cfg.enforce_publish_fence || !st.publish_fence_writer)
                {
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
            }
        }
        WriterPc::GroupedQueued { seq } => {
            if st.published_heads[0] >= seq {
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
            // If no fence is currently syncing (EVEN IF an earlier fence is actively publishing!)
            // and the queue is non-empty, seal and lead the next fence concurrently!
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
            // `drive_sealed` acquires `publish_fence.read` BEFORE `self.vocab.lock()`.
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
            set_pc(
                &mut next,
                WriterPc::GroupedSyncedWaitingToPublish { batch_end },
            );
            out.push((next, tag("w1_wal_synced", "w2_wal_synced")));
        }
        WriterPc::GroupedSyncedWaitingToPublish { batch_end } => {
            // Enter `s.publishing` and free `s.syncing` so a second prefix can seal & sync
            // concurrently while this prefix publishes!
            if !st.group_publishing {
                let mut next = st.clone();
                next.group_syncing = false;
                next.group_publishing = true;
                set_pc(&mut next, WriterPc::GroupedPublishingActive { batch_end });
                out.push((
                    next,
                    tag("w1_enter_group_publishing", "w2_enter_group_publishing"),
                ));
            }
        }
        WriterPc::GroupedPublishingActive { batch_end } => {
            // Finish publishing commits in order and release `s.publishing`.
            let mut next = st.clone();
            next.published_heads[0] = next.published_heads[0].max(batch_end);
            next.group_publishing = false;
            set_pc(&mut next, WriterPc::Committed { seq: batch_end });
            out.push((
                next,
                tag("w1_finish_group_publishing", "w2_finish_group_publishing"),
            ));
        }
        WriterPc::SoloWriting { seq } => {
            let mut next = st.clone();
            if !next.table_live {
                next.published_after_delete = true;
            } else {
                next.committed_before_delete.insert(seq);
            }
            next.durable_wal_head = next.durable_wal_head.max(seq);
            next.published_heads[0] = next.published_heads[0].max(seq);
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
            if cfg.enforce_publish_fence {
                next.publish_fence_readers -= 1;
            }
            next.compactor = CompactorPc::RekeyingGuard;
            out.push((next, "compact_switch_current"));
        }
        CompactorPc::RekeyingGuard => {
            // `CommitGuard::rekey` + history GC run under writer lock without `publish_fence`.
            // Correct GC retains generation 0 while any pinned reader holds it; buggy GC unlinks it!
            let mut next = st.clone();
            if cfg.buggy_unpinned_gen_gc {
                next.gen0_files_alive = false;
            }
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
                if st.table_holder.is_none() {
                    let mut next = st.clone();
                    next.table_holder = Some(Actor::Deleter);
                    next.deleter = DeleterPc::CommitAcquiringFence;
                    out.push((next, "delete_force_lock_table"));
                }
            } else if st.writer_holder.is_none()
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
            next.live_name_branch_id = None;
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
            if st.writer_holder == Some(Actor::Deleter) {
                let mut next = st.clone();
                next.writer_holder = None;
                next.deleter = if cfg.retire {
                    DeleterPc::ReadyToRecreate
                } else {
                    DeleterPc::WaitingCompaction
                };
                out.push((next, "delete_release_checked_writer"));
            } else if st.writer_holder.is_none() && !st.group_syncing && !st.group_publishing {
                let mut next = st.clone();
                if next.group_queued > 0 {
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
        DeleterPc::WaitingCompaction => {
            if !st.compaction_running {
                let mut next = st.clone();
                next.dir_removed = true;
                // Note: POSIX unlinked open FDs / pinned Snapshot handles keep gen0_files_alive
                // true until the pinned reader drops its Snapshot.
                next.deleter = DeleterPc::ReadyToRecreate;
                out.push((next, "delete_remove_dir"));
            }
        }
        DeleterPc::ReadyToRecreate => {
            // Recreate a new branch with the same name -> binds name to fresh branch slot 1 (id=2).
            let mut next = st.clone();
            next.live_name_branch_id = Some(2);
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
    concurrent_publish_and_sync_states: usize,
    delete_during_publish_and_sync_states: usize,
}

fn explore_branch_scenario(cfg: DeleteScenario) -> Result<BranchBfsStats, String> {
    let init = BranchModelState::initial();
    let mut visited: BTreeSet<BranchModelState> = BTreeSet::new();
    let mut queue: VecDeque<(BranchModelState, Vec<&'static str>)> = VecDeque::new();
    visited.insert(init.clone());
    queue.push_back((init, Vec::new()));

    let mut transitions = 0usize;
    let mut terminal_states = 0usize;
    let mut concurrent_publish_and_sync_states = 0usize;
    let mut delete_during_publish_and_sync_states = 0usize;

    while let Some((st, trace)) = queue.pop_front() {
        check_branch_invariants(&st, cfg, &trace)?;

        if st.group_publishing && st.group_syncing {
            concurrent_publish_and_sync_states += 1;
            if st.deleter != DeleterPc::Init {
                delete_during_publish_and_sync_states += 1;
            }
        }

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
        concurrent_publish_and_sync_states,
        delete_during_publish_and_sync_states,
    })
}

#[test]
fn model_check_branch_retirement_and_forced_deletion_exhaustive_bfs() {
    let mut total_states = 0usize;
    let mut total_transitions = 0usize;
    let mut total_terminals = 0usize;
    let mut total_concurrent_pub_sync = 0usize;
    let mut total_delete_during_pub_sync = 0usize;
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
                        buggy_unpinned_gen_gc: false,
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
                    total_concurrent_pub_sync += stats.concurrent_publish_and_sync_states;
                    total_delete_during_pub_sync += stats.delete_during_publish_and_sync_states;
                    scenarios += 1;
                }
            }
        }
    }

    assert_eq!(scenarios, 16);
    assert!(
        total_states > 5_000,
        "expected rich explored schedule state space with split publishing stage, got {total_states}"
    );
    assert!(
        total_concurrent_pub_sync > 0 && total_delete_during_pub_sync > 0,
        "BFS must explore deletion against simultaneous group publishing + syncing \
         (pub+sync={total_concurrent_pub_sync}, delete+pub+sync={total_delete_during_pub_sync})"
    );
    eprintln!(
        "[model_check_branch_retirement] exhaustive schedule BFS: {scenarios} scenarios, \
         {total_states} unique states, {total_transitions} transitions, {total_terminals} terminal states, \
         {total_concurrent_pub_sync} simultaneous publish+sync states \
         ({total_delete_during_pub_sync} with active deletion), 0 deadlocks"
    );

    // Negative control 1 (A2): removing `publish_fence` on forced deletion MUST be caught!
    let buggy_a2 = DeleteScenario {
        force: true,
        retire: false,
        w1_grouped: true,
        w2_grouped: false,
        enforce_publish_fence: false,
        buggy_unpinned_gen_gc: false,
    };
    let err = explore_branch_scenario(buggy_a2)
        .expect_err("un-fenced forced-deletion model must catch post-delete publication");
    assert!(
        err.contains("AFTER branch deletion/retirement commit point"),
        "unexpected A2 negative-control error: {err}"
    );

    // Negative control 2 (pinned-reader GC): dropping generation 0 while pinned MUST be caught!
    let buggy_gc = DeleteScenario {
        force: true,
        retire: false,
        w1_grouped: false,
        w2_grouped: false,
        enforce_publish_fence: true,
        buggy_unpinned_gen_gc: true,
    };
    let gc_err = explore_branch_scenario(buggy_gc)
        .expect_err("unpinned generation GC must be caught by pinned-reader invariant");
    assert!(
        gc_err.contains("pinned reader lost generation 0"),
        "unexpected pinned-reader negative-control error: {gc_err}"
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
    /// Writer mutex of a live, already-cached branch store in `BranchSet::stores`.
    LiveBranchWriter,
    /// Writer mutex of a freshly opened, uncached branch store private to `open_store_with_mode`
    /// before publication into `BranchSet::stores` (`branching.rs:1338-1341`).
    FreshUncachedWriter,
    HoldsState,
    MetadataPublishGate,
    Table,
    PublishFence,
    Stores,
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

/// Check whether `target` is reachable from `start` via one or more directed edges in `edges`.
fn is_reachable(edges: &BTreeMap<LockId, BTreeSet<LockId>>, start: LockId, target: LockId) -> bool {
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    if let Some(nbrs) = edges.get(&start) {
        for &n in nbrs {
            if visited.insert(n) {
                queue.push_back(n);
            }
        }
    }
    while let Some(u) = queue.pop_front() {
        if u == target {
            return true;
        }
        if let Some(nbrs) = edges.get(&u) {
            for &n in nbrs {
                if visited.insert(n) {
                    queue.push_back(n);
                }
            }
        }
    }
    false
}

/// Build the directed blocking lock-acquisition graph matching `sparkles-core`'s actual
/// branch, group-commit, compaction, sidecar, and replication paths.
fn build_core_lock_graph() -> BTreeMap<LockId, BTreeSet<LockId>> {
    use LockId::*;
    // Each chain `[L1, L2, ..., Lk]` represents a real production code path that holds `Li`
    // while blocking on `Lj` (for `i < j`). Non-blocking `try_lock()` calls cannot block and
    // therefore do not add blocking wait-for edges.
    let chains: Vec<(&'static str, Vec<LockId>)> = vec![
        // `delete_branch_with_checked_id` commit phase (`branching.rs:4442-4623`):
        // holds `Table`, acquires `PublishFence`, and while STILL holding `PublishFence`
        // locks `Stores` (`branching.rs:4596`) to mark open handles retired/deleted!
        (
            "delete_branch_commit",
            vec![
                FamilyGate,
                HoldsPublishing,
                HoldsState,
                MetadataPublishGate,
                Table,
                PublishFence,
                Stores,
            ],
        ),
        // `delete_branch` cleanup phase (`branching.rs:4626-4688`): `Opening` is never taken
        // while holding `LiveBranchWriter`; `Opening` is dropped before locking `LiveBranchWriter`.
        (
            "delete_branch_cleanup_open",
            vec![FamilyGate, Opening, Stores],
        ),
        (
            "delete_branch_cleanup_drain",
            vec![FamilyGate, LiveBranchWriter, GroupState],
        ),
        (
            "delete_branch_cleanup_sidecar",
            vec![FamilyGate, LiveBranchWriter, SidecarFence],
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
        // `open_store_with_mode` (`branching.rs:1261-1356`):
        // holds `Opening -> Table -> Stores` when caching, or `Opening -> Table ->
        // FreshUncachedWriter` when poisoning a freshly opened, never-published store whose
        // branch was deleted during the cold open.
        ("open_store_cache", vec![Opening, Table, Stores]),
        (
            "open_store_abort_uncached",
            vec![Opening, Table, FreshUncachedWriter],
        ),
        // `WriteTxn::commit` solo/memory path (`store.rs:10686-10990`, `publish.rs:120-185`):
        // `PublishFence` and `MetadataPublishGate` drop BEFORE `CommitGuard::committed`.
        (
            "write_txn_solo_fences",
            vec![
                FamilyGate,
                LiveBranchWriter,
                MetadataPublishGate,
                PublishFence,
            ],
        ),
        (
            "write_txn_solo_publish",
            vec![FamilyGate, LiveBranchWriter, PublishFence, Catalog],
        ),
        (
            "write_txn_solo_group_drive",
            vec![FamilyGate, LiveBranchWriter, PublishFence, GroupVocab],
        ),
        // `WriteTxn::commit` grouped path (`group.rs:541-557`, `741-755`, `1271-1295`):
        // Enqueue releases `LiveBranchWriter` BEFORE `drive_sealed`; `drive_sealed` acquires
        // `PublishFence` BEFORE `GroupVocab`, matching the solo lock order.
        (
            "group_enqueue",
            vec![FamilyGate, LiveBranchWriter, GroupState],
        ),
        ("group_write_prefix", vec![PublishFence, GroupVocab]),
        // `compact_inner` + `Publication::Switch` (`compaction.rs:1400-1495`, `publish.rs:97-116`):
        // `PublishFence` drops right after `current.store` BEFORE `CommitGuard::rekey`.
        (
            "compact_switch",
            vec![FamilyGate, LiveBranchWriter, PublishFence],
        ),
        (
            "compact_history",
            vec![FamilyGate, LiveBranchWriter, History],
        ),
        // `apply_replicated_envelopes` / `promote` / `adopt_lineage` (`store/replication.rs`)
        (
            "replication_apply_meta",
            vec![FamilyGate, LiveBranchWriter, PublishFence, Replication],
        ),
        (
            "replication_apply_anns",
            vec![FamilyGate, LiveBranchWriter, PublishFence, Annotations],
        ),
        (
            "replication_apply_cat",
            vec![FamilyGate, LiveBranchWriter, PublishFence, Catalog],
        ),
        (
            "replication_history",
            vec![FamilyGate, LiveBranchWriter, History],
        ),
        // `with_sidecar_write_fence` (`branching.rs:2157-2182`): acquires `SidecarFence -> Table`.
        // `delete_branch` drops `Table` before taking `SidecarFence` (`branching.rs:4620, 4640`).
        ("sidecar_write_fence", vec![SidecarFence, Table]),
        // `CommitGuard::committed` / `CommitGuard::rekey` (runs under `LiveBranchWriter` AFTER
        // dropping `MetadataPublishGate` and `PublishFence`): may read `HoldsState`.
        (
            "guard_callback_holds",
            vec![FamilyGate, LiveBranchWriter, HoldsState],
        ),
    ];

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
    let graph = build_core_lock_graph();
    // Explicitly assert the production `PublishFence -> Stores`, `PublishFence -> GroupVocab`,
    // and `Opening -> Table -> FreshUncachedWriter` edges are present in the verified graph.
    assert!(
        graph
            .get(&LockId::PublishFence)
            .is_some_and(|s| s.contains(&LockId::Stores)),
        "PublishFence -> Stores edge from delete_branch must be modeled"
    );
    assert!(
        graph
            .get(&LockId::PublishFence)
            .is_some_and(|s| s.contains(&LockId::GroupVocab)),
        "PublishFence -> GroupVocab edge from drive_sealed must be modeled"
    );
    assert!(
        graph
            .get(&LockId::Table)
            .is_some_and(|s| s.contains(&LockId::FreshUncachedWriter)),
        "Opening -> Table -> FreshUncachedWriter edge from cold open must be modeled"
    );
    // Directly assert the lock-hierarchy invariant that no production path nests `Opening`
    // inside `LiveBranchWriter` (verified directly on real stores in
    // `store::branching::tests::checked_and_forced_branch_retirement_do_not_acquire_opening_under_writer`).
    assert!(
        !is_reachable(&graph, LockId::LiveBranchWriter, LockId::Opening),
        "LiveBranchWriter must never reach Opening in the production lock graph"
    );
    let edge_count: usize = graph.values().map(BTreeSet::len).sum();
    if let Some(cycle) = find_cycle(&graph) {
        panic!("Lock-order cycle detected in sparkles-core lock graph: {cycle:?}");
    }
    assert!(edge_count > 35);
    eprintln!(
        "[model_check_branch_retirement] lock-order DFS: {} locks, {} directed edges, strictly acyclic (0 cycles)",
        graph.len(),
        edge_count
    );

    // Negative control 1 (zero fabricated edges): re-introducing the pre-fix
    // `GroupVocab -> PublishFence` inversion from `group.rs::drive_sealed` forms a cycle
    // directly against the production `write_txn_solo_group_drive` path (`PublishFence -> GroupVocab`).
    let mut vocab_inverted = build_core_lock_graph();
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

    // Negative control 2 (zero fabricated edges): re-introducing a `CommitGuard` callback
    // reading `HoldsState` while `PublishFence` is still held forms a cycle directly against
    // the production `delete_branch_commit` path (`HoldsState -> MetadataPublishGate -> Table -> PublishFence`).
    let mut guard_inverted = build_core_lock_graph();
    guard_inverted
        .entry(LockId::PublishFence)
        .or_default()
        .insert(LockId::HoldsState);
    let guard_cycle =
        find_cycle(&guard_inverted).expect("PublishFence <-> HoldsState inversion must be caught");
    assert!(
        guard_cycle.contains(&LockId::PublishFence) && guard_cycle.contains(&LockId::HoldsState),
        "expected PublishFence <-> HoldsState cycle, got {guard_cycle:?}"
    );
}

// ============================================================================
// Part 3: Real-Store Branch Retirement, Forced Deletion, Compaction &
//         Deterministic Failpoint Schedule Matrix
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

/// Reusable panic-safe, bounded one-shot gate for deterministic failpoint schedules.
struct FailpointGate {
    state: Mutex<(bool, bool)>, // (entered, released)
    cv: Condvar,
}

impl FailpointGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new((false, false)),
            cv: Condvar::new(),
        })
    }

    fn enter_and_wait(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.0 = true;
        self.cv.notify_all();
        while !g.1 {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (next, res) = self
                .cv
                .wait_timeout(g, rem)
                .unwrap_or_else(|e| e.into_inner());
            g = next;
            if res.timed_out() {
                break;
            }
        }
    }

    fn wait_entered(&self, label: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !g.0 {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                panic!("timed out after {timeout:?} waiting for failpoint gate: {label}");
            };
            let (next, res) = self
                .cv
                .wait_timeout(g, rem)
                .unwrap_or_else(|e| e.into_inner());
            g = next;
            if res.timed_out() && !g.0 {
                panic!("timed out after {timeout:?} waiting for failpoint gate: {label}");
            }
        }
    }

    fn release(&self) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.1 = true;
        self.cv.notify_all();
    }
}

/// Releases all registered failpoint gates on drop (including unwind), placed INSIDE
/// `std::thread::scope` closures so parked worker threads are unblocked BEFORE the scope joins.
struct ReleaseGatesOnDrop(Vec<Arc<FailpointGate>>);

impl Drop for ReleaseGatesOnDrop {
    fn drop(&mut self) {
        for g in &self.0 {
            g.release();
        }
    }
}

/// Clears failpoints on drop (including unwind).
struct ClearFailpointsOnDrop<'a> {
    entries: Vec<(&'a Store, &'static str)>,
}

impl Drop for ClearFailpointsOnDrop<'_> {
    fn drop(&mut self) {
        for (store, name) in &self.entries {
            store.set_failpoint(name, None);
        }
    }
}

/// Wait for `delete_branch_with` to cross its `branch-delete-committed` commit point using a
/// non-blocking channel signal (never acquiring `set.table` on the test thread), failing fast
/// if `deleter_finished` returns true before the signal or if `timeout` elapses.
fn wait_until_delete_committed(
    rx: &std::sync::mpsc::Receiver<()>,
    name: &str,
    deleter_finished: impl Fn() -> bool,
    timeout: Duration,
) {
    let deadline = Instant::now() + timeout;
    loop {
        if rx.try_recv().is_ok() {
            return;
        }
        if deleter_finished() {
            if rx.try_recv().is_ok() {
                return;
            }
            panic!("deleter finished before reaching branch-delete-committed for {name:?}");
        }
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            panic!("timed out after {timeout:?} waiting for branch-delete-committed on {name:?}");
        };
        let step = rem.min(Duration::from_millis(10));
        match rx.recv_timeout(step) {
            Ok(()) => return,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("branch-delete-committed channel disconnected for {name:?}");
            }
        }
    }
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

            main.create_branch(
                &cname,
                &BranchOptions {
                    from: bname.clone(),
                    ..BranchOptions::default()
                },
            )
            .unwrap();

            let (del_tx, del_rx) = std::sync::mpsc::channel();
            main.set_failpoint(
                "branch-delete-committed",
                Some(Arc::new(move |_| {
                    let _ = del_tx.send(());
                })),
            );
            let _clear_del_fp = ClearFailpointsOnDrop {
                entries: vec![(&*main, "branch-delete-committed")],
            };

            let (commit_res, del_res) = std::thread::scope(|s| {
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

                let main_c = Arc::clone(&main);
                let bname_c = bname.clone();
                let del_thread = s.spawn(move || {
                    main_c.delete_branch_with(
                        &bname_c,
                        &DeleteOptions {
                            force: true,
                            reparent: true,
                            release_holds: false,
                        },
                    )
                });

                wait_until_delete_committed(
                    &del_rx,
                    &bname,
                    || del_thread.is_finished(),
                    Duration::from_secs(10),
                );

                let commit_res = admitted.commit();
                (commit_res, del_thread.join().unwrap())
            });
            drop(_clear_del_fp);

            assert!(
                commit_res.is_err(),
                "mode={mode} kind={kind:?}: already-admitted txn must NOT commit after retirement commit point"
            );
            del_res.unwrap();

            let fresh_res = insert_one(&retained, kind, &quad("fresh", "p", "bad"));
            assert!(
                fresh_res.is_err(),
                "mode={mode} kind={kind:?}: fresh txn on retired handle must be refused"
            );

            assert_eq!(snap_quads(&pinned_reader), pinned_expected);
            assert_eq!(snap_quads(&retained.snapshot()), pinned_expected);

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
        for round in 0..4u32 {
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
            assert!(
                insert_one(&branch, CommitKind::Update, &quad("post-del", "p", "bad")).is_err()
            );
            assert!(
                insert_one(&branch, CommitKind::Merge, &quad("post-del-m", "p", "bad")).is_err()
            );
            assert!(
                insert_one(&branch, CommitKind::Embed, &quad("post-del-e", "p", "bad")).is_err()
            );
            let mut all_seqs: Vec<u64> = seqs1.into_iter().chain(seqs2).collect();
            all_seqs.sort_unstable();
            let unique: BTreeSet<u64> = all_seqs.iter().copied().collect();
            assert_eq!(unique.len(), all_seqs.len());
            if let Some(&max_seq) = all_seqs.last() {
                assert!(max_seq <= branch.head_commit().seq);
            }
            assert_eq!(snap_quads(&pinned), pinned_quads);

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

/// Production failpoint schedules covering concurrent group stages, retirement, and compaction:
/// 1. Hold grouped prefix 1 at `group-published` (actively publishing) while grouped prefix 2
///    seals at `group-sealed`, then force-delete the branch while BOTH stages are live —
///    proving simultaneous publish+sync fencing without deadlock (the `PublishFence -> GroupVocab`
///    lock acquisition order itself is directly observed in
///    `store::group::tests::grouped_drive_sealed_acquires_publish_fence_before_group_vocab`).
/// 2. Compact with a pinned reader, then synchronize checked non-force retirement at
///    `branch-delete-committed` against `create_branch` at `branch-create-before-table-insert`
///    (the no-`writer -> opening` ordering itself is directly observed in
///    `store::branching::tests::checked_and_forced_branch_retirement_do_not_acquire_opening_under_writer`).
/// 3. Hold branch compaction at `compact-before-current` while force-deleting the branch —
///    proving compaction abandons cleanly without switching `CURRENT` or deadlocking.
#[test]
fn real_store_production_failpoint_schedules_publish_sync_retire_and_compaction() {
    let dir = TempDir::new().unwrap();
    let main = Arc::new(
        Store::open(
            dir.path(),
            StoreOptions {
                group_commit: true,
                ..StoreOptions::default()
            },
        )
        .unwrap(),
    );
    insert_one(&main, CommitKind::Update, &quad("root", "p", "0")).unwrap();

    // --- Schedule 1: Concurrent `group-published` (prefix 1) + `group-sealed` (prefix 2) +
    //                 forced deletion ---
    {
        main.create_branch("pub-sync", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("pub-sync").unwrap();
        insert_one(&dev, CommitKind::Update, &quad("pre", "p", "0")).unwrap();
        let pinned = dev.snapshot();
        let pinned_quads = snap_quads(&pinned);

        let pub_gate = FailpointGate::new();
        let pub_once = Arc::new(AtomicBool::new(false));
        let pub_gate_c = Arc::clone(&pub_gate);
        let pub_once_c = Arc::clone(&pub_once);
        dev.set_failpoint(
            "group-published",
            Some(Arc::new(move |_| {
                if !pub_once_c.swap(true, Ordering::SeqCst) {
                    pub_gate_c.enter_and_wait(Duration::from_secs(15));
                }
            })),
        );

        let seal_gate = FailpointGate::new();
        let seal_armed = Arc::new(AtomicBool::new(false));
        let seal_gate_c = Arc::clone(&seal_gate);
        let seal_armed_c = Arc::clone(&seal_armed);
        dev.set_failpoint(
            "group-sealed",
            Some(Arc::new(move |_| {
                if seal_armed_c.swap(false, Ordering::SeqCst) {
                    seal_gate_c.enter_and_wait(Duration::from_secs(15));
                }
            })),
        );
        let (del_tx, del_rx) = std::sync::mpsc::channel();
        main.set_failpoint(
            "branch-delete-committed",
            Some(Arc::new(move |_| {
                let _ = del_tx.send(());
            })),
        );
        let _clear_fps = ClearFailpointsOnDrop {
            entries: vec![
                (&*dev, "group-published"),
                (&*dev, "group-sealed"),
                (&*main, "branch-delete-committed"),
            ],
        };

        let (r1, r2, del_res) = std::thread::scope(|s| {
            let _release_gates =
                ReleaseGatesOnDrop(vec![Arc::clone(&pub_gate), Arc::clone(&seal_gate)]);
            let d1 = &dev;
            let t1 = s.spawn(move || insert_one(d1, CommitKind::Update, &quad("p1", "p", "1")));

            // Wait until prefix 1 is actively inside `s.publishing`!
            pub_gate.wait_entered("group-published (prefix 1)", Duration::from_secs(10));

            // Arm `group-sealed` for prefix 2, then launch W2 so BOTH `s.publishing` (prefix 1)
            // AND `s.syncing` (prefix 2) are live simultaneously!
            seal_armed.store(true, Ordering::SeqCst);
            let d2 = &dev;
            let t2 = s.spawn(move || insert_one(d2, CommitKind::Update, &quad("p2", "p", "2")));
            seal_gate.wait_entered("group-sealed (prefix 2)", Duration::from_secs(10));

            // Now force-delete `pub-sync` while prefix 1 is publishing and prefix 2 is sealed!
            let m = Arc::clone(&main);
            let td = s.spawn(move || {
                m.delete_branch_with(
                    "pub-sync",
                    &DeleteOptions {
                        force: true,
                        reparent: false,
                        release_holds: false,
                    },
                )
            });

            // Wait via non-blocking commit-point signal until `pub-sync` is committed removed.
            wait_until_delete_committed(
                &del_rx,
                "pub-sync",
                || td.is_finished(),
                Duration::from_secs(10),
            );

            // Release prefix 2 (must fail at `lock_branch_publish_fence()`) and prefix 1
            // (must finish publishing cleanly).
            seal_gate.release();
            pub_gate.release();

            (t1.join().unwrap(), t2.join().unwrap(), td.join().unwrap())
        });
        drop(_clear_fps);

        assert!(
            r1.is_ok(),
            "prefix 1 linearized before delete commit point and must succeed: {r1:?}"
        );
        assert!(
            r2.is_err(),
            "prefix 2 sealed before delete but fenced after delete commit point must fail: {r2:?}"
        );
        del_res.unwrap();
        assert_eq!(snap_quads(&pinned), pinned_quads);
        assert!(insert_one(&dev, CommitKind::Update, &quad("late", "p", "3")).is_err());
    }

    // --- Schedule 2: Compaction + pinned reader + non-force retirement at
    //                 `branch-delete-committed` synchronized with `create_branch` ---
    {
        main.create_branch("retire-checked", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("retire-checked").unwrap();
        insert_one(&dev, CommitKind::Update, &quad("rc1", "p", "1")).unwrap();
        let pinned_pre_compact = dev.snapshot();
        let expected_pre_compact = snap_quads(&pinned_pre_compact);

        // Compact the branch while `pinned_pre_compact` holds generation 1.
        let report = dev.compact_with(&Default::default()).unwrap();
        assert!(
            report.abandoned.is_none(),
            "compaction on live branch should succeed"
        );
        assert_eq!(snap_quads(&pinned_pre_compact), expected_pre_compact);

        // Create a child from `retire-checked` at its head so non-force retirement succeeds
        // (`kept == head`!).
        main.create_branch(
            "retire-child",
            &BranchOptions {
                from: "retire-checked".into(),
                ..BranchOptions::default()
            },
        )
        .unwrap();

        let del_gate = FailpointGate::new();
        let del_gate_c = Arc::clone(&del_gate);
        main.set_failpoint(
            "branch-delete-committed",
            Some(Arc::new(move |_| {
                del_gate_c.enter_and_wait(Duration::from_secs(15));
            })),
        );
        let create_gate = FailpointGate::new();
        let create_gate_c = Arc::clone(&create_gate);
        main.set_failpoint(
            "branch-create-before-table-insert",
            Some(Arc::new(move |_| {
                create_gate_c.enter_and_wait(Duration::from_secs(15));
            })),
        );
        let _clear_fps = ClearFailpointsOnDrop {
            entries: vec![
                (&*main, "branch-delete-committed"),
                (&*main, "branch-create-before-table-insert"),
            ],
        };

        let (del_res, create_res) = std::thread::scope(|s| {
            let _release_gates =
                ReleaseGatesOnDrop(vec![Arc::clone(&del_gate), Arc::clone(&create_gate)]);
            let m1 = Arc::clone(&main);
            let td = s.spawn(move || {
                m1.delete_branch_with(
                    "retire-checked",
                    &DeleteOptions {
                        force: false,
                        reparent: true,
                        release_holds: false,
                    },
                )
            });

            // Non-force retirement now holds `dev.writer` right at `branch-delete-committed`,
            // directly before the retire finalization block.
            del_gate.wait_entered("branch-delete-committed", Duration::from_secs(10));

            // Synchronize `create_branch` right before `set.opening.lock()` and release both.
            let m2 = Arc::clone(&main);
            let tc = s.spawn(move || m2.create_branch("sibling-open", &BranchOptions::default()));
            create_gate.wait_entered("branch-create-before-table-insert", Duration::from_secs(10));
            create_gate.release();
            del_gate.release();

            (td.join().unwrap(), tc.join().unwrap())
        });
        drop(_clear_fps);

        del_res.unwrap();
        create_res.unwrap();
        assert_eq!(snap_quads(&pinned_pre_compact), expected_pre_compact);
        assert!(insert_one(&dev, CommitKind::Update, &quad("post-retire", "p", "2")).is_err());

        // Cleanup
        main.delete_branch_with(
            "retire-child",
            &DeleteOptions {
                force: true,
                reparent: false,
                release_holds: false,
            },
        )
        .unwrap();
        main.delete_branch_with(
            "sibling-open",
            &DeleteOptions {
                force: true,
                reparent: false,
                release_holds: false,
            },
        )
        .unwrap();
    }

    // --- Schedule 3: Compaction paused at `compact-before-current` vs forced deletion ---
    {
        main.create_branch("compact-race", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("compact-race").unwrap();
        insert_one(&dev, CommitKind::Update, &quad("cr1", "p", "1")).unwrap();
        let pinned = dev.snapshot();
        let pinned_quads = snap_quads(&pinned);

        let cmp_gate = FailpointGate::new();
        let cmp_gate_c = Arc::clone(&cmp_gate);
        dev.set_failpoint(
            "compact-before-current",
            Some(Arc::new(move |_| {
                cmp_gate_c.enter_and_wait(Duration::from_secs(15));
            })),
        );
        let (del_tx, del_rx) = std::sync::mpsc::channel();
        main.set_failpoint(
            "branch-delete-committed",
            Some(Arc::new(move |_| {
                let _ = del_tx.send(());
            })),
        );
        let _clear_fps = ClearFailpointsOnDrop {
            entries: vec![
                (&*dev, "compact-before-current"),
                (&*main, "branch-delete-committed"),
            ],
        };

        let (cmp_res, del_res) = std::thread::scope(|s| {
            let _release_gates = ReleaseGatesOnDrop(vec![Arc::clone(&cmp_gate)]);
            let d = &dev;
            let tc = s.spawn(move || d.compact_with(&Default::default()));
            cmp_gate.wait_entered("compact-before-current", Duration::from_secs(10));

            let m = Arc::clone(&main);
            let td = s.spawn(move || {
                m.delete_branch_with(
                    "compact-race",
                    &DeleteOptions {
                        force: true,
                        reparent: false,
                        release_holds: false,
                    },
                )
            });

            // Wait via non-blocking commit-point signal until `compact-race` is committed removed
            // while compaction is paused right before `CURRENT` switch.
            wait_until_delete_committed(
                &del_rx,
                "compact-race",
                || td.is_finished(),
                Duration::from_secs(10),
            );
            cmp_gate.release();

            (tc.join().unwrap(), td.join().unwrap())
        });
        drop(_clear_fps);

        let report = cmp_res.unwrap();
        assert!(
            report.abandoned.is_some(),
            "compaction paused before CURRENT switch must abandon after forced deletion: {report:?}"
        );
        del_res.unwrap();
        assert_eq!(snap_quads(&pinned), pinned_quads);
    }
}
