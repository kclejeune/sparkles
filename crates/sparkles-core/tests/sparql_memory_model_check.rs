//! Bounded BFS state-space model checker and concrete `Store`/SPARQL fault-injection
//! suite for the SPARQL memory-admission ledger (`FastMemory`, `QueryMemoryLedger`,
//! `PoolGrant`/`QueryPool`) and spill-capable cursor operators (`ORDER BY`, `GROUP BY`,
//! `DISTINCT`, `JOIN`).
//!
//! Scope: this suite verifies Sparkles' engine-level memory ledger charge estimates,
//! server pool granule reservations, and disk spill accounting boundaries. Global
//! allocator / OS RSS pre-admission auditing lives in the separate `heap_audit` and
//! `global_alloc_audit` suites and is outside this file's scope.
//!
//! Structure:
//! 1. **Bounded BFS Model Checker (`model`)**: exhaustively explores interleaved
//!    `reserve`, `grow`, `shrink`, `release`, `check_output`, fast-to-ledger promotion,
//!    cursor-mode transition, optional prefetch pin/reclaim, sibling-grant pool pressure,
//!    multi-step spill handoff (`BeginSpillStage` -> `SpillWriteFrame` -> `FinishSpillWriter`
//!    -> `ReleaseSourceAfterSpill` -> `SpillReload` -> `FinishSpill` plus mid-write
//!    `AbortSpillFault`), cancellation, panic/unwind, and explicit `Teardown`.
//! 2. **Concrete Ledger, Pool & Spill Replay**: replays BFS-harvested witness traces
//!    (including live cursor transition, pinned-then-idle prefetch reclaim, sibling-grant
//!    pool-only refusal with local headroom, multi-step spill handoff with exact file
//!    bytes and rounded server extents, cancellation, panic unwind, and teardown) directly
//!    against real `Ctx`, `Charge`, `QueryPool`, `PoolGrant`, and `Spill` implementations.
//! 3. **Concrete `Store`/SPARQL Fault-Injection Suite**: exercises tight `mem_limit`
//!    ceilings, `QueryPool` limits, `Spill` faults (`Reserve`, `Write`, `Read`) with
//!    matched non-faulted controls, disk-budget exhaustion, cancellation, early drop,
//!    and verified-payload panic unwinds across `ORDER BY`, `GROUP BY`, `DISTINCT`,
//!    `JOIN`, and combined pipelines.

use oxrdfio::RdfFormat;
use rustc_hash::FxHashMap;
use sparkles_core::id::Id;
use sparkles_core::io::Source;
use sparkles_core::sparql::pool::{GRANULE, QueryPool};
use sparkles_core::sparql::{
    Ctx, CursorOptions, CursorPlan, CursorStatus, FallbackPolicy, QueryOptions, query,
    select_cursor,
};
use sparkles_core::spill::{EXTENT, Fault, Spill, SpillKind, SpillOptions};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::{BudgetKind, Error};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Dedicated panic payload marker so tests never mistake an accidental assertion panic
/// for an intentionally injected unwind.
#[derive(Debug, PartialEq, Eq)]
struct InjectedUnwind(&'static str);

fn assert_injected_unwind(
    result: std::thread::Result<()>,
    expected_tag: &'static str,
    context: &str,
) {
    let payload = result.expect_err(&format!("{context}: expected injected panic unwind"));
    let marker = payload.downcast_ref::<InjectedUnwind>().unwrap_or_else(|| {
        panic!(
            "{context}: caught unexpected panic payload instead of InjectedUnwind({expected_tag:?})"
        )
    });
    assert_eq!(
        marker,
        &InjectedUnwind(expected_tag),
        "{context}: injected panic marker mismatch"
    );
}

// ============================================================================
// Section 1: Bounded BFS State-Space Model Checker
// ============================================================================

mod model {
    use super::*;

    /// Execution/accounting mode of the query memory ledger, mirroring
    /// `FastMemory` -> `QueryMemoryLedger` (eager) -> `QueryMemoryLedger` (cursor).
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum LedgerMode {
        /// Lock-free `FastMemory` account before ledger promotion: grows grant in
        /// `eager_step` increments capped by `mem_limit` with exact fallback.
        FastEager,
        /// Promoted `QueryMemoryLedger` in eager mode: grows grant by exact
        /// `own_live - account.eager` without step-ahead.
        PromotedEager,
        /// Promoted `QueryMemoryLedger` in cursor mode: grows grant in `live_step`
        /// increments with exact fallback, shrinks past `live_slack`, and allows
        /// required charges to reclaim idle optional prefetch.
        Cursor,
    }

    /// Lifecycle state of one operator actor participating in the query.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum OpStatus {
        Idle,
        Active,
        /// Staging buffer RAM is charged; no spill file bytes written yet.
        SpillStaging,
        /// One or more frames written to `SpillWriter`; source RAM MUST still be held.
        SpillWriting,
        /// `SpillWriter::finish` committed a readable `SpillRun`; source RAM is still held
        /// until `ReleaseSourceAfterSpill` explicitly drops it.
        SpillRunReady,
        /// Source RAM and staging RAM released after `SpillRun` became readable.
        Spilled,
        /// Reading frames back from the committed `SpillRun` into bounded frame RAM.
        SpillReloading,
        Done,
        Unwound,
    }

    /// Per-operator memory and disk ownership record.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct OpState {
        pub status: OpStatus,
        /// Live in-memory payload charge (`Charge` / `OwnedCharge` / `RetainedCharge`).
        pub ram_bytes: u64,
        /// Temporary staging RAM charge held while writing a spill run/partition.
        pub staging_ram: u64,
        /// Uncommitted bytes written to an open `SpillWriter`.
        pub writer_file_bytes: u64,
        /// Committed bytes owned by a readable `SpillRun`.
        pub run_file_bytes: u64,
    }

    impl OpState {
        pub const fn idle() -> Self {
            Self {
                status: OpStatus::Idle,
                ram_bytes: 0,
                staging_ram: 0,
                writer_file_bytes: 0,
                run_file_bytes: 0,
            }
        }

        pub const fn total_ram(self) -> u64 {
            self.ram_bytes + self.staging_ram
        }

        pub const fn total_disk_bytes(self) -> u64 {
            self.writer_file_bytes + self.run_file_bytes
        }

        pub const fn is_terminal(self) -> bool {
            matches!(
                self.status,
                OpStatus::Idle | OpStatus::Done | OpStatus::Unwound
            )
        }
    }

    /// Complete canonical state explored by the bounded BFS model checker, separating:
    /// - per-query live charges (`live_bytes`),
    /// - admitted high-water peak (`admitted_peak`) vs attempted-output peak (`attempted_peak`),
    /// - per-account grant contribution (`account_eager`),
    /// - `PoolGrant::used()` (`grant_used`) and physical `PoolGrant::granted()` (`grant_granted`),
    /// - sibling grant physical reservation (`sibling_granted`) and `QueryPool::granted()` (`pool_granted`),
    /// - exact disk file bytes (`disk_file_bytes`) and rounded server spill extents (`disk_reserved_extents`).
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub struct LedgerState<const N: usize> {
        pub mode: LedgerMode,
        pub live_bytes: u64,
        /// Monotonic high-water mark of actually admitted `live_bytes` (`<= mem_limit`).
        pub admitted_peak: u64,
        /// Monotonic high-water mark of attempted estimates (including refused `CheckOutput`).
        pub attempted_peak: u64,
        /// Per-account contribution charged against the query's `PoolGrant`.
        pub account_eager: u64,
        /// `PoolGrant::used()`.
        pub grant_used: u64,
        /// Physical granules reserved by this query's `PoolGrant` (`PoolGrant::granted()`).
        pub grant_granted: u64,
        /// Physical granules reserved by an independent sibling `PoolGrant` on the same pool.
        pub sibling_granted: u64,
        /// Total server `QueryPool::granted()`.
        pub pool_granted: u64,
        /// Optional cursor prefetch envelope bytes (reclaimable when `!prefetch_active`).
        pub prefetch_bytes: u64,
        /// Whether an active prefetch scope currently pins `prefetch_bytes`.
        pub prefetch_active: bool,
        /// Exact bytes currently written across open spill writers and live runs.
        pub disk_file_bytes: u64,
        /// Rounded server spill extent reservation (`disk_file_bytes.div_ceil(extent) * extent`).
        pub disk_reserved_extents: u64,
        pub disk_peak_bytes: u64,
        pub disk_peak_extents: u64,
        pub cancelled: bool,
        pub had_work: bool,
        pub closed: bool,
        pub ops: [OpState; N],
    }

    impl<const N: usize> LedgerState<N> {
        pub fn initial(cfg: &ModelConfig) -> Self {
            Self {
                mode: LedgerMode::FastEager,
                live_bytes: 0,
                admitted_peak: 0,
                attempted_peak: 0,
                account_eager: 0,
                grant_used: 0,
                grant_granted: 0,
                sibling_granted: cfg.initial_sibling_granted,
                pool_granted: cfg.initial_sibling_granted,
                prefetch_bytes: 0,
                prefetch_active: false,
                disk_file_bytes: 0,
                disk_reserved_extents: 0,
                disk_peak_bytes: 0,
                disk_peak_extents: 0,
                cancelled: false,
                had_work: false,
                closed: false,
                ops: [OpState::idle(); N],
            }
        }

        pub fn sum_op_ram(&self) -> u64 {
            self.ops.iter().map(|o| o.total_ram()).sum()
        }

        pub fn sum_op_disk_bytes(&self) -> u64 {
            self.ops.iter().map(|o| o.total_disk_bytes()).sum()
        }

        pub fn all_ops_terminal(&self) -> bool {
            self.ops.iter().all(|o| o.is_terminal())
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum RefusalKind {
        LocalMemory,
        ServerMemory,
        SpillDisk,
        Cancelled,
        Closed,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum StepOutcome {
        Admitted,
        Rejected(RefusalKind),
    }

    /// Transitions explored across interleaved operator/ledger/pool/spill steps.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum Action {
        Reserve {
            op: usize,
            bytes: u64,
        },
        Grow {
            op: usize,
            delta: u64,
        },
        Shrink {
            op: usize,
            delta: u64,
        },
        Release {
            op: usize,
        },
        /// Models `Ctx::check_output`: checks transient output estimate without holding
        /// live bytes, recording `attempted_peak` even on refusal.
        CheckOutput {
            bytes: u64,
        },
        PromoteToLedger,
        EnterCursorMode,
        AdmitPrefetch {
            bytes: u64,
        },
        EndPrefetch,
        ReleaseDecodeEnvelope,
        /// Sibling grant acquires or releases a physical pool granule on the shared `QueryPool`.
        SiblingAcquire,
        SiblingRelease,
        /// Multi-step spill protocol:
        /// 1. Stage RAM buffer (`Active -> SpillStaging`).
        BeginSpillStage {
            op: usize,
            staging_ram: u64,
        },
        /// 2. Write frame(s) & reserve disk extents incrementally (`SpillStaging|SpillWriting -> SpillWriting`).
        SpillWriteFrame {
            op: usize,
            frame_bytes: u64,
        },
        /// 3. Inject disk/write fault after staging or partial reservation (`SpillStaging|SpillWriting -> Active`).
        AbortSpillFault {
            op: usize,
        },
        /// 4. Commit writer into a readable `SpillRun` (`SpillWriting -> SpillRunReady`; source RAM still held).
        FinishSpillWriter {
            op: usize,
        },
        /// 5. Release source + staging RAM after replacement run is readable (`SpillRunReady -> Spilled`).
        ReleaseSourceAfterSpill {
            op: usize,
        },
        /// 6. Reload bounded frame RAM from readable run (`Spilled -> SpillReloading`).
        SpillReload {
            op: usize,
            frame_ram: u64,
        },
        /// 7. Finish reading run & release frame RAM + disk run (`Spilled|SpillReloading -> Done`).
        FinishSpill {
            op: usize,
        },
        CancelOp {
            op: usize,
        },
        PanicUnwind {
            op: usize,
        },
        CancelQuery,
        /// Explicit terminal query teardown (`Drop` of `Ctx` + `PoolGrant`), releasing
        /// all remaining eager grant reservations and closing the query to new work.
        Teardown,
    }

    /// Deliberate bug injection used to validate that the BFS invariant checker
    /// detects real violations and reports shortest counterexample traces.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum InjectedBug {
        None,
        /// `ReleaseSourceAfterSpill` forgets to release source payload RAM (double-charge).
        SpillCommitDoubleCharge,
        /// `ReleaseSourceAfterSpill` clears `op.ram_bytes` without releasing `live_bytes` (drift).
        SpillCommitUnderChargeDrift,
        /// `SpillWriteFrame` prematurely drops source RAM before the replacement run is readable.
        PrematureSourceReleaseBeforeSpillReadable,
        /// `SpillWriteFrame` omits updating `disk_peak_bytes` / `disk_peak_extents`.
        DroppedDiskPeakUpdate,
        /// `PanicUnwind` leaks one unit of RAM charge instead of releasing 100%.
        PanicUnwindLeak,
        /// Refused over-budget `Reserve`/`Grow` mutates `admitted_peak` above `mem_limit`.
        RefusedChargeOverBudgetPeak,
    }

    #[derive(Clone, Copy, Debug)]
    pub struct ModelConfig {
        pub mem_limit: u64,
        pub pool_capacity: u64,
        pub initial_sibling_granted: u64,
        pub allow_sibling_churn: bool,
        pub eager_step: u64,
        pub live_step: u64,
        pub live_slack: u64,
        pub granule: u64,
        pub initial_grant_floor: u64,
        pub shrink_slack: u64,
        pub spill_limit_bytes: u64,
        pub spill_extent: u64,
        pub max_depth: usize,
        pub max_states: usize,
        pub bug: InjectedBug,
    }

    /// Coverage counters proving the BFS genuinely explored every critical transition family.
    #[derive(Clone, Debug, Default)]
    pub struct BfsReport {
        pub states_explored: usize,
        pub transitions_checked: usize,
        pub truncated: bool,
        pub local_refusals_verified: usize,
        pub server_pool_refusals_verified: usize,
        pub spill_disk_refusals_verified: usize,
        pub cancelled_rejections_verified: usize,
        pub closed_rejections_verified: usize,
        pub check_output_refusals_verified: usize,
        pub promotions_verified: usize,
        pub cursor_transitions_verified: usize,
        pub prefetch_reclaims_verified: usize,
        pub spill_writes_verified: usize,
        pub spill_run_commits_verified: usize,
        pub spill_source_releases_verified: usize,
        pub spill_fault_aborts_verified: usize,
        pub cancellations_verified: usize,
        pub panic_unwinds_verified: usize,
        pub nonempty_teardowns_verified: usize,
        pub max_depth_reached: usize,
        /// Representative traces harvested during BFS for lockstep replay against real `Ctx`/`Spill`.
        pub witness_traces: Vec<(&'static str, Vec<Action>)>,
    }

    /// Shortest failing trace returned when an invariant is violated.
    #[derive(Clone, Debug)]
    pub struct Counterexample<const N: usize> {
        pub invariant: &'static str,
        pub detail: String,
        pub trace: Vec<Action>,
        pub final_state: LedgerState<N>,
    }

    pub fn round_up_granule(bytes: u64, granule: u64) -> u64 {
        if bytes == 0 {
            0
        } else {
            bytes.div_ceil(granule).saturating_mul(granule)
        }
    }

    pub fn round_up_extent(bytes: u64, extent: u64) -> u64 {
        if bytes == 0 {
            0
        } else {
            bytes.div_ceil(extent).saturating_mul(extent)
        }
    }

    /// Models `PoolGrant::charge(delta)` against `QueryPool` (`pool.rs:516-599`).
    fn pool_grant_charge<const N: usize>(
        state: &mut LedgerState<N>,
        cfg: &ModelConfig,
        delta: u64,
    ) -> bool {
        if delta == 0 {
            return true;
        }
        let Some(next_used) = state.grant_used.checked_add(delta) else {
            return false;
        };
        if next_used <= state.grant_granted {
            state.grant_used = next_used;
            return true;
        }
        if next_used > cfg.pool_capacity {
            return false;
        }
        let target = round_up_granule(next_used, cfg.granule).min(cfg.pool_capacity);
        let add_granules = target.saturating_sub(state.grant_granted);
        if state.pool_granted.saturating_add(add_granules) > cfg.pool_capacity {
            return false;
        }
        state.grant_used = next_used;
        state.grant_granted = target;
        state.pool_granted += add_granules;
        true
    }

    /// Models `PoolGrant::release(delta)` and `trim_slow` (`pool.rs:560-626`).
    fn pool_grant_release<const N: usize>(
        state: &mut LedgerState<N>,
        cfg: &ModelConfig,
        delta: u64,
    ) {
        if delta == 0 {
            return;
        }
        state.grant_used = state
            .grant_used
            .checked_sub(delta)
            .expect("grant_used covers release");
        let cur = state.grant_granted;
        if cur
            > state
                .grant_used
                .saturating_add(cfg.shrink_slack + cfg.granule)
        {
            let keep = round_up_granule(state.grant_used, cfg.granule)
                .max(cfg.initial_grant_floor.min(cur))
                .min(cur);
            if keep < cur {
                let returned = cur - keep;
                state.grant_granted = keep;
                state.pool_granted = state
                    .pool_granted
                    .checked_sub(returned)
                    .expect("pool_granted covers trim");
            }
        }
    }

    /// Reclaim idle optional prefetch bytes in cursor mode when a required charge
    /// would otherwise be refused (`query_memory.rs:1362-1470`).
    fn try_reclaim_idle_prefetch<const N: usize>(
        state: &mut LedgerState<N>,
        cfg: &ModelConfig,
    ) -> bool {
        if state.mode != LedgerMode::Cursor || state.prefetch_active || state.prefetch_bytes == 0 {
            return false;
        }
        let reclaimed = state.prefetch_bytes;
        state.prefetch_bytes = 0;
        state.live_bytes = state
            .live_bytes
            .checked_sub(reclaimed)
            .expect("prefetch bytes covered by live_bytes");
        if state.account_eager > state.live_bytes {
            let excess = state.account_eager - state.live_bytes;
            state.account_eager = state.live_bytes;
            pool_grant_release(state, cfg, excess);
        }
        true
    }

    /// Admit `bytes` of required (or optional prefetch when `!allow_reclaim`) RAM,
    /// mirroring `FastMemory::fast_grow`, `QueryMemoryLedger::admit_with_credit`, and
    /// `Account::reserve_live` (`ctx.rs:1830-1868`, `query_memory.rs:100-116,1511-1518`).
    fn try_admit_ram<const N: usize>(
        state: &mut LedgerState<N>,
        cfg: &ModelConfig,
        bytes: u64,
        allow_reclaim: bool,
        reclaimed_flag: &mut bool,
    ) -> Result<(), RefusalKind> {
        if bytes == 0 {
            return Ok(());
        }
        for attempt in 0..2 {
            let Some(next_live) = state.live_bytes.checked_add(bytes) else {
                return Err(RefusalKind::LocalMemory);
            };
            if next_live > cfg.mem_limit {
                if attempt == 0 && allow_reclaim && try_reclaim_idle_prefetch(state, cfg) {
                    *reclaimed_flag = true;
                    continue;
                }
                if cfg.bug == InjectedBug::RefusedChargeOverBudgetPeak {
                    state.admitted_peak = state.admitted_peak.max(next_live);
                }
                return Err(RefusalKind::LocalMemory);
            }

            // Local limit passed; now grow per-account grant contribution if `next_live > account_eager`.
            if next_live > state.account_eager {
                let exact_delta = next_live - state.account_eager;
                let step_target = match state.mode {
                    LedgerMode::FastEager => next_live
                        .next_multiple_of(cfg.eager_step.max(1))
                        .min(cfg.mem_limit)
                        .max(next_live),
                    LedgerMode::PromotedEager => next_live,
                    LedgerMode::Cursor => next_live
                        .next_multiple_of(cfg.live_step.max(1))
                        .max(next_live),
                };
                let step_delta = step_target - state.account_eager;
                let admitted_target =
                    if step_delta > exact_delta && pool_grant_charge(state, cfg, step_delta) {
                        Some(step_target)
                    } else if pool_grant_charge(state, cfg, exact_delta) {
                        Some(next_live)
                    } else {
                        None
                    };
                match admitted_target {
                    Some(target) => {
                        state.account_eager = target;
                    }
                    None => {
                        if attempt == 0 && allow_reclaim && try_reclaim_idle_prefetch(state, cfg) {
                            *reclaimed_flag = true;
                            continue;
                        }
                        return Err(RefusalKind::ServerMemory);
                    }
                }
            }

            state.live_bytes = next_live;
            state.admitted_peak = state.admitted_peak.max(next_live);
            state.attempted_peak = state.attempted_peak.max(next_live);
            state.had_work = true;
            return Ok(());
        }
        Err(RefusalKind::LocalMemory)
    }

    /// Release `bytes` of live RAM and apply cursor `shrink_live` when slack exceeds `live_slack`.
    fn release_ram<const N: usize>(state: &mut LedgerState<N>, cfg: &ModelConfig, bytes: u64) {
        if bytes == 0 {
            return;
        }
        state.live_bytes = state
            .live_bytes
            .checked_sub(bytes)
            .expect("released RAM covered by live_bytes");
        if state.mode == LedgerMode::Cursor
            && state.account_eager.saturating_sub(state.live_bytes) > cfg.live_slack
        {
            let keep = state
                .live_bytes
                .next_multiple_of(cfg.live_step.max(1))
                .min(state.account_eager);
            let returned = state.account_eager - keep;
            state.account_eager = keep;
            pool_grant_release(state, cfg, returned);
        }
    }

    /// Recompute exact disk file bytes and rounded server extents from operator states.
    fn sync_disk_after_release<const N: usize>(state: &mut LedgerState<N>, cfg: &ModelConfig) {
        let total = state.sum_op_disk_bytes();
        state.disk_file_bytes = total;
        state.disk_reserved_extents = round_up_extent(total, cfg.spill_extent);
    }

    /// Apply one enabled action to `prev`, returning `(next, outcome, reclaimed_prefetch)`.
    pub fn step<const N: usize>(
        prev: &LedgerState<N>,
        action: Action,
        cfg: &ModelConfig,
    ) -> (LedgerState<N>, StepOutcome, bool) {
        let mut next = prev.clone();
        let mut reclaimed = false;

        if next.closed {
            return (next, StepOutcome::Rejected(RefusalKind::Closed), false);
        }

        match action {
            Action::Reserve { op, bytes } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::Idle);
                if next.cancelled {
                    return (next, StepOutcome::Rejected(RefusalKind::Cancelled), false);
                }
                match try_admit_ram(&mut next, cfg, bytes, true, &mut reclaimed) {
                    Ok(()) => {
                        next.ops[op].status = OpStatus::Active;
                        next.ops[op].ram_bytes = bytes;
                        (next, StepOutcome::Admitted, reclaimed)
                    }
                    Err(kind) => (next, StepOutcome::Rejected(kind), reclaimed),
                }
            }
            Action::Grow { op, delta } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::Active);
                if next.cancelled {
                    return (next, StepOutcome::Rejected(RefusalKind::Cancelled), false);
                }
                match try_admit_ram(&mut next, cfg, delta, true, &mut reclaimed) {
                    Ok(()) => {
                        next.ops[op].ram_bytes += delta;
                        (next, StepOutcome::Admitted, reclaimed)
                    }
                    Err(kind) => (next, StepOutcome::Rejected(kind), reclaimed),
                }
            }
            Action::Shrink { op, delta } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::Active);
                debug_assert!(delta > 0 && delta < next.ops[op].ram_bytes);
                next.ops[op].ram_bytes -= delta;
                release_ram(&mut next, cfg, delta);
                (next, StepOutcome::Admitted, false)
            }
            Action::Release { op } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::Active);
                let ram = next.ops[op].ram_bytes;
                next.ops[op].ram_bytes = 0;
                next.ops[op].status = OpStatus::Done;
                release_ram(&mut next, cfg, ram);
                (next, StepOutcome::Admitted, false)
            }
            Action::CheckOutput { bytes } => {
                if next.cancelled {
                    return (next, StepOutcome::Rejected(RefusalKind::Cancelled), false);
                }
                // `QueryMemoryLedger::check_output` retries after reclaiming idle prefetch,
                // and updates `peak` with the final `budget.requested` (`query_memory.rs:2018-2034`).
                let mut need = next.live_bytes.saturating_add(bytes);
                if need > cfg.mem_limit {
                    if try_reclaim_idle_prefetch(&mut next, cfg) {
                        reclaimed = true;
                        need = next.live_bytes.saturating_add(bytes);
                    }
                    if need > cfg.mem_limit {
                        next.attempted_peak = next.attempted_peak.max(need);
                        return (
                            next,
                            StepOutcome::Rejected(RefusalKind::LocalMemory),
                            reclaimed,
                        );
                    }
                }
                let final_need = need;
                // Under eager modes, `check_output` may grow `account_eager`; under cursor
                // mode it only checks transient pool capacity (`cover_transient`).
                match next.mode {
                    LedgerMode::FastEager => {
                        let cur_eager = next.account_eager;
                        if final_need > cur_eager {
                            let step = final_need
                                .next_multiple_of(cfg.eager_step.max(1))
                                .min(cfg.mem_limit)
                                .max(final_need);
                            if pool_grant_charge(&mut next, cfg, step - cur_eager) {
                                next.account_eager = step;
                            } else if pool_grant_charge(&mut next, cfg, final_need - cur_eager) {
                                next.account_eager = final_need;
                            } else {
                                next.attempted_peak = next.attempted_peak.max(final_need);
                                return (
                                    next,
                                    StepOutcome::Rejected(RefusalKind::ServerMemory),
                                    reclaimed,
                                );
                            }
                        }
                    }
                    LedgerMode::PromotedEager => {
                        let cur_eager = next.account_eager;
                        if final_need > cur_eager {
                            if pool_grant_charge(&mut next, cfg, final_need - cur_eager) {
                                next.account_eager = final_need;
                            } else {
                                next.attempted_peak = next.attempted_peak.max(final_need);
                                return (
                                    next,
                                    StepOutcome::Rejected(RefusalKind::ServerMemory),
                                    reclaimed,
                                );
                            }
                        }
                    }
                    LedgerMode::Cursor => {
                        let transient_need = next.grant_used.saturating_add(bytes);
                        if transient_need > next.grant_granted {
                            let target = round_up_granule(transient_need, cfg.granule)
                                .min(cfg.pool_capacity);
                            let add = target.saturating_sub(next.grant_granted);
                            if transient_need > cfg.pool_capacity
                                || next.pool_granted.saturating_add(add) > cfg.pool_capacity
                            {
                                next.attempted_peak = next.attempted_peak.max(final_need);
                                return (
                                    next,
                                    StepOutcome::Rejected(RefusalKind::ServerMemory),
                                    reclaimed,
                                );
                            }
                            next.grant_granted = target;
                            next.pool_granted += add;
                        }
                    }
                }
                next.attempted_peak = next.attempted_peak.max(final_need);
                next.had_work = true;
                (next, StepOutcome::Admitted, reclaimed)
            }
            Action::PromoteToLedger => {
                debug_assert_eq!(next.mode, LedgerMode::FastEager);
                next.mode = LedgerMode::PromotedEager;
                (next, StepOutcome::Admitted, false)
            }
            Action::EnterCursorMode => {
                debug_assert_eq!(next.mode, LedgerMode::PromotedEager);
                let excess = next
                    .account_eager
                    .checked_sub(next.live_bytes)
                    .expect("eager covers live");
                next.account_eager = next.live_bytes;
                pool_grant_release(&mut next, cfg, excess);
                next.mode = LedgerMode::Cursor;
                (next, StepOutcome::Admitted, false)
            }
            Action::AdmitPrefetch { bytes } => {
                debug_assert_eq!(next.mode, LedgerMode::Cursor);
                debug_assert!(!next.prefetch_active);
                if next.cancelled {
                    return (next, StepOutcome::Rejected(RefusalKind::Cancelled), false);
                }
                let need_extra = bytes.saturating_sub(next.prefetch_bytes);
                if need_extra == 0 {
                    next.prefetch_active = true;
                    return (next, StepOutcome::Admitted, false);
                }
                match try_admit_ram(&mut next, cfg, need_extra, false, &mut reclaimed) {
                    Ok(()) => {
                        next.prefetch_bytes += need_extra;
                        next.prefetch_active = true;
                        (next, StepOutcome::Admitted, false)
                    }
                    Err(kind) => (next, StepOutcome::Rejected(kind), false),
                }
            }
            Action::EndPrefetch => {
                debug_assert!(next.prefetch_active);
                next.prefetch_active = false;
                (next, StepOutcome::Admitted, false)
            }
            Action::ReleaseDecodeEnvelope => {
                debug_assert!(!next.prefetch_active && next.prefetch_bytes > 0);
                let bytes = next.prefetch_bytes;
                next.prefetch_bytes = 0;
                next.live_bytes = next
                    .live_bytes
                    .checked_sub(bytes)
                    .expect("prefetch covered by live_bytes");
                // Mirrors `release_envelope_locked` (`query_memory.rs:1951-1954`):
                // return excess eager backing above live so prefetch is not stranded behind `LIVE_SLACK`.
                if next.mode == LedgerMode::Cursor && next.account_eager > next.live_bytes {
                    let excess = next.account_eager - next.live_bytes;
                    next.account_eager = next.live_bytes;
                    pool_grant_release(&mut next, cfg, excess);
                }
                (next, StepOutcome::Admitted, false)
            }
            Action::SiblingAcquire => {
                if next.pool_granted.saturating_add(cfg.granule) <= cfg.pool_capacity {
                    next.sibling_granted += cfg.granule;
                    next.pool_granted += cfg.granule;
                    (next, StepOutcome::Admitted, false)
                } else {
                    (
                        next,
                        StepOutcome::Rejected(RefusalKind::ServerMemory),
                        false,
                    )
                }
            }
            Action::SiblingRelease => {
                debug_assert!(next.sibling_granted >= cfg.granule);
                next.sibling_granted -= cfg.granule;
                next.pool_granted -= cfg.granule;
                (next, StepOutcome::Admitted, false)
            }
            Action::BeginSpillStage { op, staging_ram } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::Active);
                debug_assert!(next.ops[op].ram_bytes > 0);
                if next.cancelled {
                    return (next, StepOutcome::Rejected(RefusalKind::Cancelled), false);
                }
                match try_admit_ram(&mut next, cfg, staging_ram, true, &mut reclaimed) {
                    Ok(()) => {
                        next.ops[op].status = OpStatus::SpillStaging;
                        next.ops[op].staging_ram = staging_ram;
                        (next, StepOutcome::Admitted, reclaimed)
                    }
                    Err(kind) => (next, StepOutcome::Rejected(kind), reclaimed),
                }
            }
            Action::SpillWriteFrame { op, frame_bytes } => {
                debug_assert!(matches!(
                    next.ops[op].status,
                    OpStatus::SpillStaging | OpStatus::SpillWriting
                ));
                debug_assert!(frame_bytes > 0);
                if next.cancelled {
                    return (next, StepOutcome::Rejected(RefusalKind::Cancelled), false);
                }
                let next_file_bytes = next.disk_file_bytes.saturating_add(frame_bytes);
                let next_extents = round_up_extent(next_file_bytes, cfg.spill_extent);
                if next_file_bytes > cfg.spill_limit_bytes || next_extents > cfg.spill_limit_bytes {
                    return (next, StepOutcome::Rejected(RefusalKind::SpillDisk), false);
                }
                next.ops[op].status = OpStatus::SpillWriting;
                next.ops[op].writer_file_bytes += frame_bytes;
                next.disk_file_bytes = next_file_bytes;
                next.disk_reserved_extents = next_extents;
                if cfg.bug != InjectedBug::DroppedDiskPeakUpdate {
                    next.disk_peak_bytes = next.disk_peak_bytes.max(next_file_bytes);
                    next.disk_peak_extents = next.disk_peak_extents.max(next_extents);
                }
                if cfg.bug == InjectedBug::PrematureSourceReleaseBeforeSpillReadable {
                    // Bug: releases source RAM before `FinishSpillWriter` produces a readable run!
                    let premature = next.ops[op].ram_bytes;
                    next.ops[op].ram_bytes = 0;
                    release_ram(&mut next, cfg, premature);
                }
                (next, StepOutcome::Admitted, false)
            }
            Action::AbortSpillFault { op } => {
                debug_assert!(matches!(
                    next.ops[op].status,
                    OpStatus::SpillStaging | OpStatus::SpillWriting
                ));
                let staging = next.ops[op].staging_ram;
                next.ops[op].staging_ram = 0;
                next.ops[op].writer_file_bytes = 0;
                next.ops[op].status = OpStatus::Active;
                sync_disk_after_release(&mut next, cfg);
                release_ram(&mut next, cfg, staging);
                (next, StepOutcome::Admitted, false)
            }
            Action::FinishSpillWriter { op } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::SpillWriting);
                let written = next.ops[op].writer_file_bytes;
                next.ops[op].writer_file_bytes = 0;
                next.ops[op].run_file_bytes = written;
                next.ops[op].status = OpStatus::SpillRunReady;
                (next, StepOutcome::Admitted, false)
            }
            Action::ReleaseSourceAfterSpill { op } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::SpillRunReady);
                let old_ram = next.ops[op].ram_bytes;
                let staging = next.ops[op].staging_ram;
                next.ops[op].staging_ram = 0;
                next.ops[op].status = OpStatus::Spilled;
                match cfg.bug {
                    InjectedBug::SpillCommitDoubleCharge => {
                        // Bug: releases staging RAM, forgets to release source payload RAM.
                        release_ram(&mut next, cfg, staging);
                    }
                    InjectedBug::SpillCommitUnderChargeDrift => {
                        // Bug: drops source RAM from OpState without releasing live_bytes.
                        next.ops[op].ram_bytes = 0;
                        release_ram(&mut next, cfg, staging);
                    }
                    _ => {
                        next.ops[op].ram_bytes = 0;
                        release_ram(&mut next, cfg, old_ram + staging);
                    }
                }
                (next, StepOutcome::Admitted, false)
            }
            Action::SpillReload { op, frame_ram } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::Spilled);
                if next.cancelled {
                    return (next, StepOutcome::Rejected(RefusalKind::Cancelled), false);
                }
                match try_admit_ram(&mut next, cfg, frame_ram, true, &mut reclaimed) {
                    Ok(()) => {
                        next.ops[op].status = OpStatus::SpillReloading;
                        next.ops[op].ram_bytes = frame_ram;
                        (next, StepOutcome::Admitted, reclaimed)
                    }
                    Err(kind) => (next, StepOutcome::Rejected(kind), reclaimed),
                }
            }
            Action::FinishSpill { op } => {
                debug_assert!(matches!(
                    next.ops[op].status,
                    OpStatus::Spilled | OpStatus::SpillReloading
                ));
                let ram = next.ops[op].ram_bytes;
                next.ops[op].ram_bytes = 0;
                next.ops[op].run_file_bytes = 0;
                next.ops[op].status = OpStatus::Done;
                sync_disk_after_release(&mut next, cfg);
                release_ram(&mut next, cfg, ram);
                (next, StepOutcome::Admitted, false)
            }
            Action::CancelOp { op } => {
                next.cancelled = true;
                let ram = next.ops[op].total_ram();
                next.ops[op] = OpState {
                    status: OpStatus::Unwound,
                    ram_bytes: 0,
                    staging_ram: 0,
                    writer_file_bytes: 0,
                    run_file_bytes: 0,
                };
                sync_disk_after_release(&mut next, cfg);
                release_ram(&mut next, cfg, ram);
                (next, StepOutcome::Admitted, false)
            }
            Action::PanicUnwind { op } => {
                let ram = next.ops[op].total_ram();
                next.ops[op] = OpState {
                    status: OpStatus::Unwound,
                    ram_bytes: 0,
                    staging_ram: 0,
                    writer_file_bytes: 0,
                    run_file_bytes: 0,
                };
                sync_disk_after_release(&mut next, cfg);
                if cfg.bug == InjectedBug::PanicUnwindLeak && ram > 0 {
                    release_ram(&mut next, cfg, ram - 1);
                } else {
                    release_ram(&mut next, cfg, ram);
                }
                // Unwinding drops any pinned `PrefetchScratch`, unpinning it.
                next.prefetch_active = false;
                (next, StepOutcome::Admitted, false)
            }
            Action::CancelQuery => {
                next.cancelled = true;
                next.prefetch_active = false;
                let mut total_ram = next.prefetch_bytes;
                next.prefetch_bytes = 0;
                for op in &mut next.ops {
                    total_ram += op.total_ram();
                    if !op.is_terminal() {
                        *op = OpState {
                            status: OpStatus::Unwound,
                            ram_bytes: 0,
                            staging_ram: 0,
                            writer_file_bytes: 0,
                            run_file_bytes: 0,
                        };
                    }
                }
                sync_disk_after_release(&mut next, cfg);
                release_ram(&mut next, cfg, total_ram);
                if next.mode == LedgerMode::Cursor && next.account_eager > next.live_bytes {
                    let excess = next.account_eager - next.live_bytes;
                    next.account_eager = next.live_bytes;
                    pool_grant_release(&mut next, cfg, excess);
                }
                (next, StepOutcome::Admitted, false)
            }
            Action::Teardown => {
                debug_assert!(next.all_ops_terminal() && !next.prefetch_active);
                // Drop remaining idle prefetch, ledger (`account_eager`), and `PoolGrant` (`grant_granted`).
                if next.prefetch_bytes > 0 {
                    let pf = next.prefetch_bytes;
                    next.prefetch_bytes = 0;
                    next.live_bytes = next
                        .live_bytes
                        .checked_sub(pf)
                        .expect("prefetch covered by live_bytes");
                }
                if next.account_eager > 0 {
                    let rem = next.account_eager;
                    next.account_eager = 0;
                    pool_grant_release(&mut next, cfg, rem);
                }
                if next.grant_granted > 0 {
                    let g = next.grant_granted;
                    next.grant_granted = 0;
                    next.pool_granted = next
                        .pool_granted
                        .checked_sub(g)
                        .expect("pool_granted covers grant drop");
                }
                next.closed = true;
                (next, StepOutcome::Admitted, false)
            }
        }
    }

    /// Check all state-level and transition-level invariants.
    pub fn check_invariants<const N: usize>(
        prev: &LedgerState<N>,
        action: Action,
        next: &LedgerState<N>,
        outcome: StepOutcome,
        reclaimed: bool,
        cfg: &ModelConfig,
    ) -> Result<(), (&'static str, String)> {
        // I1: Live bytes exact conservation (never negative or drifting from active charges).
        let expected_live = next.sum_op_ram() + next.prefetch_bytes;
        if next.live_bytes != expected_live {
            return Err((
                "I1_LIVE_CONSERVATION",
                format!(
                    "live_bytes={} != sum_op_ram({}) + prefetch({}) after {action:?}",
                    next.live_bytes,
                    next.sum_op_ram(),
                    next.prefetch_bytes
                ),
            ));
        }

        // I2: Exact disk file bytes and rounded server spill extents conservation.
        let expected_disk = next.sum_op_disk_bytes();
        let expected_extents = round_up_extent(expected_disk, cfg.spill_extent);
        if next.disk_file_bytes != expected_disk || next.disk_reserved_extents != expected_extents {
            return Err((
                "I2_DISK_CONSERVATION",
                format!(
                    "disk_file_bytes={} (exp {}), extents={} (exp {}) after {action:?}",
                    next.disk_file_bytes,
                    expected_disk,
                    next.disk_reserved_extents,
                    expected_extents
                ),
            ));
        }

        // I3: Hard ceilings (zero silent over-budget admissions).
        if next.live_bytes > cfg.mem_limit {
            return Err((
                "I3_LIVE_CEILING",
                format!(
                    "live_bytes={} > mem_limit={} after {action:?}",
                    next.live_bytes, cfg.mem_limit
                ),
            ));
        }
        if next.admitted_peak > cfg.mem_limit {
            return Err((
                "I3_PEAK_CEILING",
                format!(
                    "admitted_peak={} > mem_limit={} after {action:?}",
                    next.admitted_peak, cfg.mem_limit
                ),
            ));
        }
        if next.pool_granted != next.grant_granted + next.sibling_granted
            || next.pool_granted > cfg.pool_capacity
        {
            return Err((
                "I3_POOL_CONSERVATION_AND_CEILING",
                format!(
                    "pool_granted={} != grant({}) + sibling({}) or > cap({}) after {action:?}",
                    next.pool_granted, next.grant_granted, next.sibling_granted, cfg.pool_capacity
                ),
            ));
        }
        if next.disk_file_bytes > cfg.spill_limit_bytes
            || next.disk_reserved_extents > cfg.spill_limit_bytes
            || next.disk_peak_bytes > cfg.spill_limit_bytes
            || next.disk_peak_extents > cfg.spill_limit_bytes
        {
            return Err((
                "I3_DISK_CEILING",
                format!(
                    "disk bytes/extents/peak ({}/{}/{}/{}) exceeded spill_limit={} after {action:?}",
                    next.disk_file_bytes,
                    next.disk_reserved_extents,
                    next.disk_peak_bytes,
                    next.disk_peak_extents,
                    cfg.spill_limit_bytes
                ),
            ));
        }

        // I4: Peak monotonicity (both admitted RAM peak, attempted peak, and disk peaks).
        if next.admitted_peak < prev.admitted_peak || next.admitted_peak < next.live_bytes {
            return Err((
                "I4_ADMITTED_PEAK_MONOTONIC",
                format!(
                    "admitted_peak {} -> {} (live={}) after {action:?}",
                    prev.admitted_peak, next.admitted_peak, next.live_bytes
                ),
            ));
        }
        if next.attempted_peak < prev.attempted_peak || next.attempted_peak < next.admitted_peak {
            return Err((
                "I4_ATTEMPTED_PEAK_MONOTONIC",
                format!(
                    "attempted_peak {} -> {} (admitted={}) after {action:?}",
                    prev.attempted_peak, next.attempted_peak, next.admitted_peak
                ),
            ));
        }
        if next.disk_peak_bytes < prev.disk_peak_bytes
            || next.disk_peak_bytes < next.disk_file_bytes
            || next.disk_peak_extents < prev.disk_peak_extents
            || next.disk_peak_extents < next.disk_reserved_extents
        {
            return Err((
                "I4_DISK_PEAK_GE_USED",
                format!(
                    "disk peak ({}/{}) failed to cover ({}/{}) after {action:?}",
                    next.disk_peak_bytes,
                    next.disk_peak_extents,
                    next.disk_file_bytes,
                    next.disk_reserved_extents
                ),
            ));
        }

        // I5: Separate account contribution, PoolGrant::used(), and PoolGrant::granted().
        if next.grant_used != next.account_eager {
            return Err((
                "I5_GRANT_USED_ACCOUNT_DRIFT",
                format!(
                    "grant_used={} != account_eager={} after {action:?}",
                    next.grant_used, next.account_eager
                ),
            ));
        }
        if next.account_eager < next.live_bytes {
            return Err((
                "I5_ACCOUNT_UNDERFLOW",
                format!(
                    "account_eager={} < live_bytes={} after {action:?}",
                    next.account_eager, next.live_bytes
                ),
            ));
        }
        if next.grant_granted < next.grant_used {
            return Err((
                "I5_GRANT_GRANULES_UNDERFLOW",
                format!(
                    "grant_granted={} < grant_used={} after {action:?}",
                    next.grant_granted, next.grant_used
                ),
            ));
        }
        if matches!(action, Action::EnterCursorMode) {
            let expected_return = prev.account_eager - prev.live_bytes;
            if next.account_eager != next.live_bytes
                || prev.grant_used.saturating_sub(next.grant_used) != expected_return
            {
                return Err((
                    "I5_CURSOR_TRANSITION_RETURN",
                    format!(
                        "EnterCursorMode returned {} of expected {} credit",
                        prev.grant_used.saturating_sub(next.grant_used),
                        expected_return
                    ),
                ));
            }
        }

        // Rejection atomicity and typed refusal verification.
        if let StepOutcome::Rejected(kind) = outcome {
            if next.admitted_peak != prev.admitted_peak {
                return Err((
                    "I4_REJECTED_PEAK_MUTATION",
                    format!(
                        "rejected {action:?} ({kind:?}) mutated admitted_peak {} -> {}",
                        prev.admitted_peak, next.admitted_peak
                    ),
                ));
            }
            if !reclaimed
                && (next.live_bytes != prev.live_bytes
                    || next.grant_used != prev.grant_used
                    || next.grant_granted != prev.grant_granted)
            {
                return Err((
                    "I4_REJECTED_LIVE_OR_GRANT_MUTATION",
                    format!("rejected {action:?} ({kind:?}) mutated live or grant state"),
                ));
            }
            if next.ops != prev.ops || next.disk_file_bytes != prev.disk_file_bytes {
                return Err((
                    "I4_REJECTED_OP_MUTATION",
                    format!("rejected {action:?} ({kind:?}) mutated operator or disk state"),
                ));
            }
            // Verify refusal classification matches local vs pool vs cancelled vs closed.
            match kind {
                RefusalKind::Closed => {
                    if !prev.closed {
                        return Err(("I5_TYPED_REFUSAL", "Closed refusal while open".into()));
                    }
                }
                RefusalKind::Cancelled => {
                    if !prev.cancelled {
                        return Err((
                            "I5_TYPED_REFUSAL",
                            "Cancelled refusal while not cancelled".into(),
                        ));
                    }
                }
                RefusalKind::ServerMemory => {
                    if let Action::Reserve { bytes: req, .. }
                    | Action::Grow { delta: req, .. }
                    | Action::BeginSpillStage {
                        staging_ram: req, ..
                    }
                    | Action::SpillReload { frame_ram: req, .. } = action
                        && next.live_bytes + req > cfg.mem_limit
                    {
                        return Err((
                            "I5_TYPED_REFUSAL",
                            "ServerMemory refusal when local mem_limit was exceeded".into(),
                        ));
                    }
                }
                RefusalKind::LocalMemory | RefusalKind::SpillDisk => {}
            }
        }

        // I6: Multi-step spill handoff atomicity (no premature release, no double-charge, no drift).
        for (idx, op) in next.ops.iter().enumerate() {
            match op.status {
                OpStatus::SpillStaging => {
                    if op.ram_bytes == 0 || op.writer_file_bytes != 0 || op.run_file_bytes != 0 {
                        return Err((
                            "I6_SPILL_STAGING_SHAPE",
                            format!("op[{idx}] invalid SpillStaging: {op:?}"),
                        ));
                    }
                }
                OpStatus::SpillWriting => {
                    if op.ram_bytes == 0 {
                        return Err((
                            "I6_PREMATURE_SOURCE_RELEASE",
                            format!(
                                "op[{idx}] released source RAM during SpillWriting before run was readable: {op:?}"
                            ),
                        ));
                    }
                    if op.writer_file_bytes == 0 || op.run_file_bytes != 0 {
                        return Err((
                            "I6_SPILL_WRITING_SHAPE",
                            format!("op[{idx}] invalid SpillWriting: {op:?}"),
                        ));
                    }
                }
                OpStatus::SpillRunReady => {
                    if op.ram_bytes == 0 || op.writer_file_bytes != 0 || op.run_file_bytes == 0 {
                        return Err((
                            "I6_SPILL_RUN_READY_SHAPE",
                            format!("op[{idx}] invalid SpillRunReady: {op:?}"),
                        ));
                    }
                }
                OpStatus::Spilled => {
                    if op.ram_bytes != 0
                        || op.staging_ram != 0
                        || op.writer_file_bytes != 0
                        || op.run_file_bytes == 0
                    {
                        return Err((
                            "I6_SPILLED_RAM_DOUBLE_CHARGE",
                            format!("op[{idx}] in Spilled retained RAM or lost run: {op:?}"),
                        ));
                    }
                }
                OpStatus::SpillReloading => {
                    if op.staging_ram != 0 || op.writer_file_bytes != 0 || op.run_file_bytes == 0 {
                        return Err((
                            "I6_SPILL_RELOAD_SHAPE",
                            format!("op[{idx}] invalid SpillReloading: {op:?}"),
                        ));
                    }
                }
                OpStatus::Active => {
                    if op.staging_ram != 0 || op.writer_file_bytes != 0 || op.run_file_bytes != 0 {
                        return Err((
                            "I6_ACTIVE_STALE_SPILL",
                            format!("active op[{idx}] retained stale spill state: {op:?}"),
                        ));
                    }
                }
                OpStatus::Idle | OpStatus::Done | OpStatus::Unwound => {
                    if op.total_ram() != 0 || op.total_disk_bytes() != 0 {
                        return Err((
                            "I8_TERMINAL_OP_LEAK",
                            format!("terminal op[{idx}] retained resources: {op:?}"),
                        ));
                    }
                }
            }
        }
        if let Action::ReleaseSourceAfterSpill { op } = action {
            let before = prev.ops[op];
            let after = next.ops[op];
            let expected_ram_drop = before.ram_bytes + before.staging_ram;
            let actual_ram_drop = prev.live_bytes.saturating_sub(next.live_bytes);
            if actual_ram_drop != expected_ram_drop || after.run_file_bytes != before.run_file_bytes
            {
                return Err((
                    "I6_SPILL_RELEASE_ATOMICITY",
                    format!(
                        "ReleaseSourceAfterSpill(op={op}) ram_drop={actual_ram_drop} expected={expected_ram_drop}"
                    ),
                ));
            }
        }
        if let Action::AbortSpillFault { op } = action {
            let before = prev.ops[op];
            let after = next.ops[op];
            if after.ram_bytes != before.ram_bytes
                || prev.live_bytes.saturating_sub(next.live_bytes) != before.staging_ram
                || prev.disk_file_bytes.saturating_sub(next.disk_file_bytes)
                    != before.writer_file_bytes
            {
                return Err((
                    "I6_SPILL_ABORT_ATOMICITY",
                    format!("AbortSpillFault(op={op}) leaked staging RAM or writer disk bytes"),
                ));
            }
        }

        // I7: Prefetch pin safety — never reclaim pinned prefetch bytes.
        if prev.prefetch_active
            && !matches!(
                action,
                Action::EndPrefetch | Action::CancelQuery | Action::PanicUnwind { .. }
            )
            && next.prefetch_bytes < prev.prefetch_bytes
        {
            return Err((
                "I7_PREFETCH_PIN_VIOLATION",
                format!(
                    "pinned prefetch dropped {} -> {} during {action:?}",
                    prev.prefetch_bytes, next.prefetch_bytes
                ),
            ));
        }

        // I8: Teardown releases 100% of ledger, grant, pool, and disk ownership.
        if next.closed
            && (next.live_bytes != 0
                || next.account_eager != 0
                || next.grant_used != 0
                || next.grant_granted != 0
                || next.pool_granted != next.sibling_granted
                || next.disk_file_bytes != 0
                || next.disk_reserved_extents != 0)
        {
            return Err((
                "I8_TEARDOWN_LEAK",
                format!("torn-down query retained resources: {next:?}"),
            ));
        }

        Ok(())
    }

    fn enabled_actions<const N: usize>(state: &LedgerState<N>, cfg: &ModelConfig) -> Vec<Action> {
        let mut out = Vec::new();
        if state.closed {
            // Probe that post-teardown work is rejected cleanly.
            out.push(Action::Reserve { op: 0, bytes: 1 });
            return out;
        }

        if state.mode == LedgerMode::FastEager {
            out.push(Action::PromoteToLedger);
        }
        if state.mode == LedgerMode::PromotedEager {
            out.push(Action::EnterCursorMode);
        }
        if state.mode == LedgerMode::Cursor {
            if !state.prefetch_active {
                if state.prefetch_bytes < 2 {
                    out.push(Action::AdmitPrefetch { bytes: 2 });
                }
                if state.prefetch_bytes > 0 {
                    out.push(Action::ReleaseDecodeEnvelope);
                }
            } else {
                out.push(Action::EndPrefetch);
            }
        }
        if cfg.allow_sibling_churn {
            if state.pool_granted + cfg.granule <= cfg.pool_capacity {
                out.push(Action::SiblingAcquire);
            }
            if state.sibling_granted >= cfg.granule {
                out.push(Action::SiblingRelease);
            }
        }

        // Attempted output check (probes attempted_peak > mem_limit refusal path).
        if state.live_bytes > 0 && state.attempted_peak <= cfg.mem_limit {
            out.push(Action::CheckOutput {
                bytes: cfg.mem_limit + 1,
            });
        }

        for op in 0..N {
            let s = state.ops[op];
            match s.status {
                OpStatus::Idle => {
                    out.push(Action::Reserve { op, bytes: 2 });
                    out.push(Action::Reserve { op, bytes: 4 });
                    out.push(Action::Reserve {
                        op,
                        bytes: cfg.mem_limit + 1,
                    });
                }
                OpStatus::Active => {
                    out.push(Action::Grow { op, delta: 2 });
                    if s.ram_bytes > 1 {
                        out.push(Action::Shrink {
                            op,
                            delta: s.ram_bytes / 2,
                        });
                    }
                    out.push(Action::Release { op });
                    out.push(Action::BeginSpillStage { op, staging_ram: 1 });
                    out.push(Action::CancelOp { op });
                    out.push(Action::PanicUnwind { op });
                }
                OpStatus::SpillStaging => {
                    out.push(Action::SpillWriteFrame { op, frame_bytes: 2 });
                    out.push(Action::SpillWriteFrame {
                        op,
                        frame_bytes: cfg.spill_limit_bytes + 1,
                    });
                    out.push(Action::AbortSpillFault { op });
                    out.push(Action::CancelOp { op });
                    out.push(Action::PanicUnwind { op });
                }
                OpStatus::SpillWriting => {
                    // Incremental second frame write, mid-write fault, or commit to readable run.
                    if s.writer_file_bytes < 4 {
                        out.push(Action::SpillWriteFrame { op, frame_bytes: 2 });
                    }
                    out.push(Action::AbortSpillFault { op });
                    out.push(Action::FinishSpillWriter { op });
                    out.push(Action::CancelOp { op });
                    out.push(Action::PanicUnwind { op });
                }
                OpStatus::SpillRunReady => {
                    out.push(Action::ReleaseSourceAfterSpill { op });
                    out.push(Action::CancelOp { op });
                    out.push(Action::PanicUnwind { op });
                }
                OpStatus::Spilled => {
                    out.push(Action::SpillReload { op, frame_ram: 2 });
                    out.push(Action::FinishSpill { op });
                    out.push(Action::CancelOp { op });
                    out.push(Action::PanicUnwind { op });
                }
                OpStatus::SpillReloading => {
                    out.push(Action::FinishSpill { op });
                    out.push(Action::CancelOp { op });
                    out.push(Action::PanicUnwind { op });
                }
                OpStatus::Done | OpStatus::Unwound => {}
            }
        }

        if !state.all_ops_terminal() || state.prefetch_bytes > 0 {
            out.push(Action::CancelQuery);
        }
        if state.all_ops_terminal() && !state.prefetch_active && state.had_work {
            out.push(Action::Teardown);
        }

        out
    }

    struct Node<const N: usize> {
        state: LedgerState<N>,
        parent: Option<(usize, Action)>,
        depth: usize,
    }

    fn reconstruct_trace<const N: usize>(nodes: &[Node<N>], mut idx: usize) -> Vec<Action> {
        let mut rev = Vec::new();
        while let Some((p, act)) = nodes[idx].parent {
            rev.push(act);
            idx = p;
        }
        rev.reverse();
        rev
    }

    fn record_witness<const N: usize>(
        report: &mut BfsReport,
        nodes: &[Node<N>],
        tag: &'static str,
        idx: usize,
        action: Action,
    ) {
        if !report.witness_traces.iter().any(|(t, _)| *t == tag) {
            let mut trace = reconstruct_trace(nodes, idx);
            trace.push(action);
            report.witness_traces.push((tag, trace));
        }
    }

    /// Run bounded breadth-first state-space exploration, verifying every invariant
    /// across all reachable states and transitions up to `(max_depth, max_states)`.
    /// Sets `report.truncated = true` whenever any unseen successor state is skipped
    /// because `max_states` was reached.
    pub fn explore_bfs<const N: usize>(
        cfg: &ModelConfig,
    ) -> Result<BfsReport, Box<Counterexample<N>>> {
        let initial = LedgerState::<N>::initial(cfg);
        let mut nodes = vec![Node {
            state: initial.clone(),
            parent: None,
            depth: 0,
        }];
        let mut seen: FxHashMap<LedgerState<N>, usize> = FxHashMap::default();
        seen.insert(initial, 0);
        let mut queue = VecDeque::new();
        queue.push_back(0usize);

        let mut report = BfsReport {
            states_explored: 1,
            ..Default::default()
        };

        while let Some(idx) = queue.pop_front() {
            let depth = nodes[idx].depth;
            report.max_depth_reached = report.max_depth_reached.max(depth);
            let cur = nodes[idx].state.clone();

            if depth >= cfg.max_depth {
                continue;
            }

            let actions = enabled_actions(&cur, cfg);
            for action in actions {
                let (next, outcome, reclaimed) = step(&cur, action, cfg);
                report.transitions_checked += 1;

                if let Err((inv, detail)) =
                    check_invariants(&cur, action, &next, outcome, reclaimed, cfg)
                {
                    let mut trace = reconstruct_trace(&nodes, idx);
                    trace.push(action);
                    return Err(Box::new(Counterexample {
                        invariant: inv,
                        detail,
                        trace,
                        final_state: next,
                    }));
                }

                match outcome {
                    StepOutcome::Rejected(RefusalKind::LocalMemory) => {
                        report.local_refusals_verified += 1;
                        if matches!(action, Action::CheckOutput { .. }) {
                            report.check_output_refusals_verified += 1;
                            record_witness(
                                &mut report,
                                &nodes,
                                "check_output_refused",
                                idx,
                                action,
                            );
                        } else if matches!(action, Action::Grow { .. }) {
                            record_witness(
                                &mut report,
                                &nodes,
                                "grow_rejected_at_ceiling",
                                idx,
                                action,
                            );
                        }
                    }
                    StepOutcome::Rejected(RefusalKind::ServerMemory) => {
                        report.server_pool_refusals_verified += 1;
                        if matches!(action, Action::Reserve { .. } | Action::Grow { .. }) {
                            record_witness(
                                &mut report,
                                &nodes,
                                "pool_refusal_with_local_headroom",
                                idx,
                                action,
                            );
                        }
                    }
                    StepOutcome::Rejected(RefusalKind::SpillDisk) => {
                        report.spill_disk_refusals_verified += 1;
                    }
                    StepOutcome::Rejected(RefusalKind::Cancelled) => {
                        report.cancelled_rejections_verified += 1;
                    }
                    StepOutcome::Rejected(RefusalKind::Closed) => {
                        report.closed_rejections_verified += 1;
                    }
                    StepOutcome::Admitted => {}
                }

                if reclaimed {
                    report.prefetch_reclaims_verified += 1;
                    record_witness(&mut report, &nodes, "cursor_prefetch_reclaim", idx, action);
                }

                match action {
                    Action::PromoteToLedger if outcome == StepOutcome::Admitted => {
                        report.promotions_verified += 1;
                        if cur.live_bytes > 0 {
                            record_witness(
                                &mut report,
                                &nodes,
                                "promote_with_live_charges",
                                idx,
                                action,
                            );
                        }
                    }
                    Action::EnterCursorMode if outcome == StepOutcome::Admitted => {
                        report.cursor_transitions_verified += 1;
                        if cur.account_eager > cur.live_bytes {
                            record_witness(
                                &mut report,
                                &nodes,
                                "cursor_transition_returns_excess",
                                idx,
                                action,
                            );
                        }
                    }
                    Action::SpillWriteFrame { .. } if outcome == StepOutcome::Admitted => {
                        report.spill_writes_verified += 1;
                    }
                    Action::FinishSpillWriter { .. } if outcome == StepOutcome::Admitted => {
                        report.spill_run_commits_verified += 1;
                    }
                    Action::ReleaseSourceAfterSpill { .. } if outcome == StepOutcome::Admitted => {
                        report.spill_source_releases_verified += 1;
                        record_witness(
                            &mut report,
                            &nodes,
                            "spill_handoff_release_after_readable",
                            idx,
                            action,
                        );
                    }
                    Action::AbortSpillFault { op } if outcome == StepOutcome::Admitted => {
                        report.spill_fault_aborts_verified += 1;
                        if cur.ops[op].writer_file_bytes > 0 {
                            record_witness(
                                &mut report,
                                &nodes,
                                "spill_fault_abort_after_partial_write",
                                idx,
                                action,
                            );
                        }
                    }
                    Action::FinishSpill { op } if outcome == StepOutcome::Admitted => {
                        if cur.ops[op].status == OpStatus::SpillReloading {
                            record_witness(
                                &mut report,
                                &nodes,
                                "spill_finish_after_reload",
                                idx,
                                action,
                            );
                        }
                    }
                    Action::CancelOp { .. } | Action::CancelQuery
                        if outcome == StepOutcome::Admitted =>
                    {
                        report.cancellations_verified += 1;
                        if cur.disk_file_bytes > 0 {
                            record_witness(
                                &mut report,
                                &nodes,
                                "cancel_with_active_spill",
                                idx,
                                action,
                            );
                        }
                    }
                    Action::PanicUnwind { .. } if outcome == StepOutcome::Admitted => {
                        report.panic_unwinds_verified += 1;
                        if cur.disk_file_bytes > 0 {
                            record_witness(
                                &mut report,
                                &nodes,
                                "panic_unwind_with_active_spill",
                                idx,
                                action,
                            );
                        }
                    }
                    Action::Teardown if outcome == StepOutcome::Admitted => {
                        report.nonempty_teardowns_verified += 1;
                        record_witness(&mut report, &nodes, "nonempty_teardown", idx, action);
                    }
                    _ => {}
                }

                if !seen.contains_key(&next) {
                    if nodes.len() < cfg.max_states {
                        let next_idx = nodes.len();
                        seen.insert(next.clone(), next_idx);
                        nodes.push(Node {
                            state: next,
                            parent: Some((idx, action)),
                            depth: depth + 1,
                        });
                        report.states_explored += 1;
                        queue.push_back(next_idx);
                    } else {
                        report.truncated = true;
                    }
                }
            }
        }

        Ok(report)
    }
}

#[test]
fn bfs_model_check_full_lifecycle_exhaustive_to_depth() {
    // Single-operator full lifecycle explores the entire multi-step spill, cursor-transition,
    // prefetch-reclaim, cancellation, panic-unwind, check-output, and teardown state space
    // exhaustively to depth 7 without truncating the frontier.
    let cfg = model::ModelConfig {
        mem_limit: 8,
        pool_capacity: 8,
        initial_sibling_granted: 0,
        allow_sibling_churn: false,
        eager_step: 4,
        live_step: 2,
        live_slack: 2,
        granule: 4,
        initial_grant_floor: 4,
        shrink_slack: 4,
        spill_limit_bytes: 8,
        spill_extent: 4,
        max_depth: 7,
        max_states: 60_000,
        bug: model::InjectedBug::None,
    };
    let report = model::explore_bfs::<1>(&cfg).unwrap_or_else(|ce| {
        panic!(
            "BFS counterexample for {}: {}\ntrace: {:?}\nfinal: {:?}",
            ce.invariant, ce.detail, ce.trace, ce.final_state
        )
    });
    eprintln!(
        "BFS 1-op exhaustive (depth 7): states={}, transitions={}, truncated={}",
        report.states_explored, report.transitions_checked, report.truncated
    );
    assert!(
        !report.truncated,
        "exhaustive-to-depth BFS must not truncate: {report:?}"
    );
    assert!(report.local_refusals_verified > 0, "{report:?}");
    assert!(report.spill_disk_refusals_verified > 0, "{report:?}");
    assert!(report.cancelled_rejections_verified > 0, "{report:?}");
    assert!(report.closed_rejections_verified > 0, "{report:?}");
    assert!(report.check_output_refusals_verified > 0, "{report:?}");
    assert!(report.promotions_verified > 0, "{report:?}");
    assert!(report.cursor_transitions_verified > 0, "{report:?}");
    assert!(report.prefetch_reclaims_verified > 0, "{report:?}");
    assert!(report.spill_writes_verified > 0, "{report:?}");
    assert!(report.spill_run_commits_verified > 0, "{report:?}");
    assert!(report.spill_source_releases_verified > 0, "{report:?}");
    assert!(report.spill_fault_aborts_verified > 0, "{report:?}");
    assert!(report.cancellations_verified > 0, "{report:?}");
    assert!(report.panic_unwinds_verified > 0, "{report:?}");
    assert!(report.nonempty_teardowns_verified > 0, "{report:?}");
}

#[test]
fn bfs_model_check_sibling_grant_pool_pressure_exhaustive_to_depth() {
    // 2 operators sharing mem_limit=8 while a sibling grant holds 4 of 8 pool units:
    // exercises pool-only refusals with local headroom (`live + need <= 8` yet pool has only 4 free),
    // exact fallback when step-ahead exceeds pool, and dynamic sibling churn.
    let cfg = model::ModelConfig {
        mem_limit: 8,
        pool_capacity: 8,
        initial_sibling_granted: 4,
        allow_sibling_churn: true,
        eager_step: 4,
        live_step: 2,
        live_slack: 2,
        granule: 4,
        initial_grant_floor: 4,
        shrink_slack: 4,
        spill_limit_bytes: 8,
        spill_extent: 4,
        max_depth: 5,
        max_states: 80_000,
        bug: model::InjectedBug::None,
    };
    let report = model::explore_bfs::<2>(&cfg).unwrap_or_else(|ce| {
        panic!(
            "BFS sibling-pool counterexample for {}: {}\ntrace: {:?}",
            ce.invariant, ce.detail, ce.trace
        )
    });
    eprintln!(
        "BFS 2-op sibling-grant (depth 5): states={}, transitions={}, server_pool_refusals={}, truncated={}",
        report.states_explored,
        report.transitions_checked,
        report.server_pool_refusals_verified,
        report.truncated
    );
    assert!(
        !report.truncated,
        "exhaustive-to-depth sibling-grant BFS must not truncate"
    );
    assert!(report.server_pool_refusals_verified > 0, "{report:?}");
    assert!(report.local_refusals_verified > 0, "{report:?}");
    assert!(report.promotions_verified > 0, "{report:?}");
    assert!(report.cursor_transitions_verified > 0, "{report:?}");
    assert!(report.nonempty_teardowns_verified > 0, "{report:?}");
    assert!(
        report
            .witness_traces
            .iter()
            .any(|(t, _)| *t == "pool_refusal_with_local_headroom"),
        "expected named witness for pool-only refusal with local headroom"
    );
}

#[test]
fn bfs_model_check_three_operator_contention_exhaustive_to_depth() {
    let cfg = model::ModelConfig {
        mem_limit: 6,
        pool_capacity: 8,
        initial_sibling_granted: 0,
        allow_sibling_churn: false,
        eager_step: 2,
        live_step: 2,
        live_slack: 2,
        granule: 4,
        initial_grant_floor: 4,
        shrink_slack: 4,
        spill_limit_bytes: 8,
        spill_extent: 4,
        max_depth: 4,
        max_states: 80_000,
        bug: model::InjectedBug::None,
    };
    let report = model::explore_bfs::<3>(&cfg).unwrap_or_else(|ce| {
        panic!(
            "BFS 3-op counterexample for {}: {}\ntrace: {:?}",
            ce.invariant, ce.detail, ce.trace
        )
    });
    eprintln!(
        "BFS 3-op contention (depth 4): states={}, transitions={}, truncated={}",
        report.states_explored, report.transitions_checked, report.truncated
    );
    assert!(!report.truncated, "3-op BFS must not truncate at depth 4");
    assert!(report.local_refusals_verified > 0, "{report:?}");
    assert!(report.cancellations_verified > 0, "{report:?}");
    assert!(report.panic_unwinds_verified > 0, "{report:?}");
    assert!(report.nonempty_teardowns_verified > 0, "{report:?}");
}

#[test]
fn bfs_model_check_reports_truncation_when_state_cap_hit() {
    let cfg = model::ModelConfig {
        mem_limit: 8,
        pool_capacity: 8,
        initial_sibling_granted: 0,
        allow_sibling_churn: false,
        eager_step: 4,
        live_step: 2,
        live_slack: 2,
        granule: 4,
        initial_grant_floor: 4,
        shrink_slack: 4,
        spill_limit_bytes: 8,
        spill_extent: 4,
        max_depth: 6,
        max_states: 25,
        bug: model::InjectedBug::None,
    };
    let report = model::explore_bfs::<2>(&cfg).unwrap();
    assert!(
        report.truncated,
        "BFS hitting max_states cap must report truncated=true"
    );
    assert_eq!(report.states_explored, 25);
}

#[test]
fn bfs_model_check_negative_mutation_detects_all_bug_classes() {
    let cases = [
        (
            model::InjectedBug::SpillCommitDoubleCharge,
            "I6_SPILLED_RAM_DOUBLE_CHARGE",
        ),
        (
            model::InjectedBug::SpillCommitUnderChargeDrift,
            "I1_LIVE_CONSERVATION",
        ),
        (
            model::InjectedBug::PrematureSourceReleaseBeforeSpillReadable,
            "I6_PREMATURE_SOURCE_RELEASE",
        ),
        (
            model::InjectedBug::DroppedDiskPeakUpdate,
            "I4_DISK_PEAK_GE_USED",
        ),
        (model::InjectedBug::PanicUnwindLeak, "I1_LIVE_CONSERVATION"),
        (
            model::InjectedBug::RefusedChargeOverBudgetPeak,
            "I3_PEAK_CEILING",
        ),
    ];
    for (bug, expected_invariant) in cases {
        let cfg = model::ModelConfig {
            mem_limit: 6,
            pool_capacity: 8,
            initial_sibling_granted: 0,
            allow_sibling_churn: false,
            eager_step: 2,
            live_step: 2,
            live_slack: 2,
            granule: 4,
            initial_grant_floor: 4,
            shrink_slack: 4,
            spill_limit_bytes: 8,
            spill_extent: 4,
            max_depth: 6,
            max_states: 30_000,
            bug,
        };
        let err = model::explore_bfs::<1>(&cfg)
            .expect_err(&format!("expected counterexample for {bug:?}"));
        assert_eq!(
            err.invariant, expected_invariant,
            "bug {bug:?} trace={:?} detail={}",
            err.trace, err.detail
        );
        assert!(!err.trace.is_empty());
    }
}

// ============================================================================
// Section 2: Concrete Ledger, Pool & Spill Replay against Real Ctx/Pool/Spill
// ============================================================================

fn open_spill(dir: &Path, max_bytes: u64, encrypted: bool) -> Arc<Spill> {
    Spill::open(&SpillOptions {
        dir: dir.to_path_buf(),
        max_bytes,
        query_bytes: max_bytes,
        min_free_bytes: 0,
        encrypted,
    })
    .unwrap()
}

fn spill_leftovers(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            for f in std::fs::read_dir(&path).unwrap() {
                let name = f.unwrap().file_name().to_string_lossy().into_owned();
                if name != "SPARKLES-SPILL" {
                    names.push(name);
                }
            }
        }
    }
    names
}

fn expected_spill_extents(file_bytes: u64) -> u64 {
    if file_bytes == 0 {
        0
    } else {
        file_bytes.div_ceil(EXTENT) * EXTENT
    }
}

/// Replay a live fast-to-promoted-to-cursor transition, pinned-vs-idle prefetch reclaim,
/// attempted-output vs admitted-charge peak semantics, AND sibling-grant pool-only refusal
/// with local headroom directly against real `Ctx`, `Charge`, `QueryPool`, and `PoolGrant`.
#[test]
fn concrete_cursor_transition_prefetch_reclaim_and_sibling_grant_replay() {
    const MIB: u64 = 1 << 20;
    const KIB: u64 = 1 << 10;

    let store = Store::in_memory(StoreOptions::default());
    // Pool holds exactly 2 granules (8 MiB). A sibling grant takes 1 granule (4 MiB),
    // leaving 1 granule (4 MiB) for the test query whose local `mem_limit` is 6 MiB.
    let pool = QueryPool::new(2 * GRANULE);
    let sibling = Arc::new(pool.empty_grant());
    sibling.charge(GRANULE).unwrap();
    assert_eq!(sibling.used(), GRANULE);
    assert_eq!(sibling.granted(), GRANULE);
    assert_eq!(pool.granted(), GRANULE);

    let grant = Arc::new(pool.empty_grant());
    let mut ctx = Ctx::new(store.snapshot());
    ctx.set_grant(Some(grant.clone()));
    ctx.mem_limit = 6 * MIB;

    // 1. FastEager charge of 100 KiB: FastMemory steps `eager` ahead by EAGER_STEP (64 KiB)
    //    to 128 KiB, while `PoolGrant` rounds physical reservation up to 1 GRANULE (4 MiB).
    let c1 = ctx.charge(100 * KIB).unwrap();
    assert_eq!(ctx.live_bytes_direct(), 100 * KIB);
    assert_eq!(ctx.mem_peak(), 100 * KIB);
    assert_eq!(grant.used(), 128 * KIB);
    assert_eq!(grant.granted(), GRANULE);
    assert_eq!(pool.granted(), 2 * GRANULE);

    // 2. Refused `charge` (over local mem_limit) leaves both live_bytes and mem_peak unchanged.
    let err = ctx
        .charge(6 * MIB)
        .err()
        .expect("expected local memory refusal");
    assert!(
        matches!(err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Memory && b.limit == 6 * MIB && b.requested > b.limit),
        "{err:?}"
    );
    assert_eq!(ctx.live_bytes_direct(), 100 * KIB);
    assert_eq!(ctx.mem_peak(), 100 * KIB);

    // 3. Refused `check_output` (attempted-output contract) records attempted peak > mem_limit
    //    while admitting 0 live bytes and leaving `grant.used()` unchanged.
    let out_rows = (7 * MIB / 8) as usize;
    let out_err = ctx.check_output(out_rows, 1).unwrap_err();
    assert!(
        matches!(out_err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Memory && b.limit == 6 * MIB),
        "{out_err:?}"
    );
    assert_eq!(ctx.live_bytes_direct(), 100 * KIB);
    assert_eq!(ctx.mem_peak(), 100 * KIB + 7 * MIB);
    assert_eq!(grant.used(), 128 * KIB);

    // 4. Promote FastEager -> PromotedEager via `memory_parent()`; PromotedEager grows
    //    `grant.used()` EXACTLY (`own_live - account.eager`), without EAGER_STEP step-ahead.
    let parent = ctx.memory_parent().unwrap();
    let c2 = ctx.charge(40 * KIB).unwrap(); // live = 140 KiB > eager 128 KiB -> exact +12 KiB!
    assert_eq!(ctx.live_bytes_direct(), 140 * KIB);
    assert_eq!(grant.used(), 140 * KIB);
    assert_eq!(grant.granted(), GRANULE);

    // Release c2 while still PromotedEager: eager retains 140 KiB > live 100 KiB.
    drop(c2);
    assert_eq!(ctx.live_bytes_direct(), 100 * KIB);
    assert_eq!(grant.used(), 140 * KIB);

    // 5. Live cursor transition (`cursor_mode`): returns exact `eager - live` (40 KiB)
    //    from `grant.used()` down to `100 KiB` while `c1` stays live!
    ctx.enter_cursor_mode_for_test().unwrap();
    assert_eq!(ctx.live_bytes_direct(), 100 * KIB);
    assert_eq!(grant.used(), 100 * KIB);
    assert_eq!(grant.granted(), GRANULE);
    assert_eq!(pool.granted(), 2 * GRANULE);

    // 6. Pinned-then-idle optional prefetch reclaim under cursor mode:
    //    Admit 2 MiB of optional prefetch (pinned), then attempt a required charge that
    //    needs room inside the 4 MiB pool granule (so `live + 2.5 MiB` fits mem_limit=6 MiB,
    //    but `2 MiB prefetch + 100 KiB + 2.5 MiB > 4 MiB` available pool!).
    //    While pinned, reclaim MUST NOT steal prefetch -> ServerMemory refusal!
    let pin = ctx.admit_prefetch_for_test(2 * MIB).unwrap();
    assert_eq!(ctx.prefetch_envelope_bytes_for_test(), 2 * MIB);
    assert_eq!(ctx.live_bytes_direct(), 100 * KIB + 2 * MIB);
    assert!(grant.used() >= ctx.live_bytes_direct());

    let pinned_refusal = ctx
        .charge(2 * MIB + 512 * KIB)
        .err()
        .expect("expected refusal while prefetch pinned");
    assert!(
        matches!(pinned_refusal, Error::BudgetExceeded(b) if b.kind == BudgetKind::ServerMemory && b.limit == 2 * GRANULE),
        "expected ServerMemory refusal while prefetch is pinned, got {pinned_refusal:?}"
    );
    assert_eq!(ctx.prefetch_envelope_bytes_for_test(), 2 * MIB);
    assert_eq!(ctx.live_bytes_direct(), 100 * KIB + 2 * MIB);

    // Unpin prefetch (now idle): the EXACT SAME required charge reclaims the idle 2 MiB
    // prefetch envelope and succeeds within the 4 MiB pool granule!
    drop(pin);
    let c3 = ctx.charge(2 * MIB + 512 * KIB).unwrap();
    assert_eq!(ctx.prefetch_envelope_bytes_for_test(), 0);
    assert_eq!(ctx.live_bytes_direct(), 100 * KIB + 2 * MIB + 512 * KIB);
    assert!(grant.used() >= ctx.live_bytes_direct() && grant.used() <= GRANULE);
    assert_eq!(grant.granted(), GRANULE);
    assert_eq!(pool.granted(), 2 * GRANULE);

    // 7. Pool-only refusal with local headroom: live is ~2.6 MiB < mem_limit=6 MiB, so
    //    +2 MiB fits local mem_limit (~4.6 MiB <= 6 MiB), yet sibling still holds the other
    //    4 MiB granule -> must fail with `BudgetKind::ServerMemory` and mutate nothing!
    let live_before = ctx.live_bytes_direct();
    let used_before = grant.used();
    let pool_err = ctx
        .charge(2 * MIB)
        .err()
        .expect("expected ServerMemory refusal");
    assert!(
        matches!(pool_err, Error::BudgetExceeded(b) if b.kind == BudgetKind::ServerMemory && b.limit == 2 * GRANULE),
        "expected pool-only ServerMemory refusal with local headroom, got {pool_err:?}"
    );
    assert_eq!(ctx.live_bytes_direct(), live_before);
    assert_eq!(grant.used(), used_before);
    assert_eq!(grant.granted(), GRANULE);
    assert_eq!(pool.granted(), 2 * GRANULE);

    // 8. Sibling releases its granule and drops: now the same +2 MiB charge succeeds and
    //    physically expands `grant.granted()` to 2 granules (`8 MiB`)!
    sibling.release(GRANULE);
    drop(sibling);
    assert_eq!(pool.granted(), GRANULE);
    let c4 = ctx.charge(2 * MIB).unwrap();
    assert_eq!(ctx.live_bytes_direct(), live_before + 2 * MIB);
    assert_eq!(grant.granted(), 2 * GRANULE);
    assert_eq!(pool.granted(), 2 * GRANULE);

    // 9. Clean teardown returns 100% of live bytes, grant usage, and pool grants.
    drop(c4);
    drop(c3);
    drop(c1);
    drop(parent);
    ctx.release_cursor_work_for_test();
    assert_eq!(ctx.live_bytes_direct(), 0);
    drop(ctx);
    assert_eq!(grant.used(), 0);
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

/// Replay multi-step spill staging, incremental frame writes, exact file bytes vs rounded
/// server extent accounting, fault abort after partial reservation, readable-run handoff,
/// source RAM release after readable run, nested child accounting, and verified panic unwind.
#[test]
fn concrete_ledger_trace_replay_promotion_spill_and_panic_unwind() {
    const UNIT: u64 = 4096;
    const MEM_LIMIT: u64 = 8 * UNIT; // 32 KiB
    const POOL_CAP: u64 = 4 * GRANULE;

    let store = Store::in_memory(StoreOptions::default());
    let pool = QueryPool::new(POOL_CAP);
    let grant = Arc::new(pool.empty_grant());
    let tmp = tempfile::tempdir().unwrap();
    let spill = open_spill(tmp.path(), 4 * EXTENT, false);

    let mut ctx = Ctx::new(store.snapshot());
    ctx.set_grant(Some(grant.clone()));
    ctx.mem_limit = MEM_LIMIT;

    // 1. Fast-path reserve + grow + boundary rejection (direct live meter).
    let c1 = ctx.charge(3 * UNIT).unwrap();
    assert_eq!(ctx.live_bytes_direct(), 3 * UNIT);
    assert_eq!(ctx.mem_peak(), 3 * UNIT);

    let c2 = ctx.charge(2 * UNIT).unwrap();
    assert_eq!(ctx.live_bytes_direct(), 5 * UNIT);
    assert_eq!(ctx.mem_peak(), 5 * UNIT);

    let err = c2.add(4 * UNIT).unwrap_err();
    assert!(
        matches!(err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Memory && b.limit == MEM_LIMIT && b.requested == 9 * UNIT),
        "{err:?}"
    );
    assert_eq!(ctx.live_bytes_direct(), 5 * UNIT);
    assert_eq!(ctx.mem_peak(), 5 * UNIT);

    // 2. Promote fast account -> QueryMemoryLedger via `memory_parent()` while c1 & c2 live.
    let parent_handle = ctx.memory_parent().unwrap();
    assert_eq!(ctx.live_bytes_direct(), 5 * UNIT);

    let mut child = Ctx::new(store.snapshot());
    child.set_grant(Some(grant.clone()));
    child.mem_limit = MEM_LIMIT;
    child.set_memory_parent(parent_handle).unwrap();

    let child_charge = child.charge(2 * UNIT).unwrap();
    assert_eq!(child.live_bytes_direct(), 2 * UNIT);
    assert_eq!(ctx.live_bytes_direct(), 7 * UNIT);
    assert_eq!(ctx.mem_peak(), 7 * UNIT);

    let child_err = child_charge.add(2 * UNIT).unwrap_err();
    assert!(
        matches!(child_err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Memory),
        "{child_err:?}"
    );
    assert_eq!(ctx.live_bytes_direct(), 7 * UNIT);
    assert_eq!(ctx.mem_peak(), 7 * UNIT);

    // Drop child charge: child's own live drops to 0, while eager child retains its
    // admitted high-water mark on parent until `child` drops (X14 stage 4).
    drop(child_charge);
    assert_eq!(child.live_bytes_direct(), 0);
    assert_eq!(ctx.live_bytes_direct(), 7 * UNIT);
    drop(child);
    assert_eq!(ctx.live_bytes_direct(), 5 * UNIT);

    // 3. Multi-step concrete spill handoff with exact file bytes + rounded server extents.
    let qspill = Arc::new(spill.query(None));
    let frame1: Vec<Id> = (0..64).map(|i| Id::from_i64(i).unwrap()).collect();
    let frame2: Vec<Id> = (64..128).map(|i| Id::from_i64(i).unwrap()).collect();

    // 3a. Fault abort AFTER partial reservation (1st frame succeeds, 2nd frame faults):
    //     both writer bytes and rounded server extents must drop back to 0 while c1 stays intact.
    spill.inject_fault(Fault::Write, 2);
    {
        let _staging = ctx.charge(UNIT).unwrap();
        assert_eq!(ctx.live_bytes_direct(), 6 * UNIT);
        let mut writer = qspill.create(SpillKind::SortRun, 1).unwrap();
        writer.set_frame_rows(64);
        writer.write(&[frame1.as_slice()], frame1.len()).unwrap();
        let partial_bytes = writer.bytes();
        assert!(partial_bytes > 0);
        assert_eq!(qspill.written_bytes(), partial_bytes);
        assert_eq!(
            spill.reserved_bytes(),
            expected_spill_extents(partial_bytes)
        );
        // Source c1 MUST still be live during partial write.
        assert_eq!(ctx.live_bytes_direct(), 6 * UNIT);

        let write_err = writer
            .write(&[frame2.as_slice()], frame2.len())
            .unwrap_err();
        assert!(
            matches!(write_err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Spill),
            "{write_err:?}"
        );
    }
    assert_eq!(ctx.live_bytes_direct(), 5 * UNIT);
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(spill_leftovers(tmp.path()).is_empty());

    // 3b. Full multi-step spill handoff: stage -> incremental writes -> finish (readable run
    //     while source RAM c1 is STILL held!) -> release source + staging -> reload & verify.
    let staging = ctx.charge(UNIT).unwrap();
    assert_eq!(ctx.live_bytes_direct(), 6 * UNIT);
    let mut writer = qspill.create(SpillKind::SortRun, 1).unwrap();
    writer.set_frame_rows(64);
    writer.write(&[frame1.as_slice()], frame1.len()).unwrap();
    let after_f1 = writer.bytes();
    assert!(after_f1 > 0);
    assert_eq!(spill.reserved_bytes(), expected_spill_extents(after_f1));

    writer.write(&[frame2.as_slice()], frame2.len()).unwrap();
    let after_f2 = writer.bytes();
    assert!(after_f2 > after_f1);
    assert_eq!(spill.reserved_bytes(), expected_spill_extents(after_f2));

    // Commit writer -> readable SpillRun BEFORE dropping source charge c1!
    let run = Arc::new(writer.finish().unwrap());
    let run_bytes = run.bytes();
    assert_eq!(run_bytes, after_f2);
    assert_eq!(run.rows(), (frame1.len() + frame2.len()) as u64);
    assert_eq!(spill.reserved_bytes(), expected_spill_extents(run_bytes));
    // Source c1 and staging are STILL charged until explicitly released after commit.
    assert_eq!(ctx.live_bytes_direct(), 6 * UNIT);

    // Now atomically trade source RAM + staging RAM for the committed readable run.
    drop(staging);
    drop(c1);
    assert_eq!(ctx.live_bytes_direct(), 2 * UNIT); // only c2 remains
    assert_eq!(spill.reserved_bytes(), expected_spill_extents(run_bytes));

    // Reload BOTH frames from disk and verify exact data parity, then drop run.
    {
        let _frame_charge = ctx.charge(UNIT).unwrap();
        assert_eq!(ctx.live_bytes_direct(), 3 * UNIT);
        let mut reader = run.reader().unwrap();
        let mut read_back = Vec::new();
        while let Some((cols, len)) = reader.next_frame().unwrap() {
            assert_eq!(cols[0].len(), len);
            read_back.extend_from_slice(&cols[0]);
        }
        let mut expected_ids = frame1.clone();
        expected_ids.extend_from_slice(&frame2);
        assert_eq!(read_back, expected_ids);
    }
    drop(run);
    drop(qspill);
    assert_eq!(ctx.live_bytes_direct(), 2 * UNIT);
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(spill_leftovers(tmp.path()).is_empty());

    // 4. Dedicated-payload panic unwind while holding multiple live charges & open writer.
    let panic_result = catch_unwind(AssertUnwindSafe(|| {
        let _p1 = ctx.charge(2 * UNIT).unwrap();
        let _p2 = ctx.charge(UNIT).unwrap();
        assert_eq!(ctx.live_bytes_direct(), 5 * UNIT);
        let qs = Arc::new(spill.query(None));
        let mut w = qs.create(SpillKind::JoinPartition, 1).unwrap();
        w.write(&[frame1.as_slice()], frame1.len()).unwrap();
        assert_eq!(spill.reserved_bytes(), expected_spill_extents(w.bytes()));
        panic_any(InjectedUnwind("ledger_replay_mid_spill"));
    }));
    assert_injected_unwind(panic_result, "ledger_replay_mid_spill", "concrete replay");
    assert_eq!(ctx.live_bytes_direct(), 2 * UNIT);
    assert!(ctx.mem_peak() <= MEM_LIMIT);
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(spill_leftovers(tmp.path()).is_empty());

    // 5. Final drop releases 100% of live bytes, grant usage, and pool grants.
    drop(c2);
    assert_eq!(ctx.live_bytes_direct(), 0);
    drop(ctx);
    assert_eq!(grant.used(), 0);
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

/// Harvest witness traces directly from the bounded BFS model checker (covering promotion,
/// cursor transition, prefetch reclaim, pool-only refusal with local headroom, multi-step
/// spill handoff, partial-write fault abort, spill finish after reload, cancel, panic unwind,
/// check-output refusal, and teardown) and replay EVERY step against real `Ctx`, `Charge`,
/// `QueryPool`, `PoolGrant` (with sibling grant), and `Spill`.
#[test]
fn bfs_harvest_and_replay_witness_traces_against_real_ctx_and_spill() {
    use model::{Action, InjectedBug, LedgerState, ModelConfig, RefusalKind, StepOutcome};
    use sparkles_core::sparql::ctx::{Charge, PrefetchPinForTest};
    use sparkles_core::spill::{SpillRun, SpillWriter};

    // Scale 1 model unit = 1 MiB so model `granule = 4` matches real `pool::GRANULE = 4 MiB`!
    const UNIT: u64 = 1 << 20;

    let cfg_main = ModelConfig {
        mem_limit: 8,
        pool_capacity: 8,
        initial_sibling_granted: 0,
        allow_sibling_churn: false,
        eager_step: 4,
        live_step: 2,
        live_slack: 2,
        granule: 4,
        initial_grant_floor: 4,
        shrink_slack: 4,
        spill_limit_bytes: 8,
        spill_extent: 4,
        max_depth: 7,
        max_states: 60_000,
        bug: InjectedBug::None,
    };
    let report_main = model::explore_bfs::<1>(&cfg_main).unwrap();
    assert!(!report_main.truncated);

    let cfg_sibling = ModelConfig {
        mem_limit: 8,
        pool_capacity: 8,
        initial_sibling_granted: 4,
        allow_sibling_churn: true,
        eager_step: 4,
        live_step: 2,
        live_slack: 2,
        granule: 4,
        initial_grant_floor: 4,
        shrink_slack: 4,
        spill_limit_bytes: 8,
        spill_extent: 4,
        max_depth: 4,
        max_states: 80_000,
        bug: InjectedBug::None,
    };
    let report_sibling = model::explore_bfs::<2>(&cfg_sibling).unwrap();
    assert!(!report_sibling.truncated);

    let mut to_replay: Vec<(&'static str, Vec<Action>, ModelConfig)> = Vec::new();
    for (tag, trace) in report_main.witness_traces {
        to_replay.push((tag, trace, cfg_main));
    }
    if let Some((tag, trace)) = report_sibling
        .witness_traces
        .into_iter()
        .find(|(t, _)| *t == "pool_refusal_with_local_headroom")
    {
        to_replay.push((tag, trace, cfg_sibling));
    } else {
        panic!("missing pool_refusal_with_local_headroom witness");
    }

    for expected_tag in [
        "promote_with_live_charges",
        "cursor_transition_returns_excess",
        "cursor_prefetch_reclaim",
        "spill_handoff_release_after_readable",
        "spill_fault_abort_after_partial_write",
        "spill_finish_after_reload",
        "cancel_with_active_spill",
        "panic_unwind_with_active_spill",
        "check_output_refused",
        "nonempty_teardown",
        "pool_refusal_with_local_headroom",
    ] {
        assert!(
            to_replay.iter().any(|(t, _, _)| *t == expected_tag),
            "missing witness trace {expected_tag}; harvested={:?}",
            to_replay.iter().map(|(t, _, _)| *t).collect::<Vec<_>>()
        );
    }

    let store = Store::in_memory(StoreOptions::default());
    let sample_ids: Vec<Id> = (0..64).map(|i| Id::from_i64(i).unwrap()).collect();

    for (tag, trace, cfg) in to_replay {
        let pool = QueryPool::new(cfg.pool_capacity * UNIT);
        let sibling = Arc::new(pool.empty_grant());
        if cfg.initial_sibling_granted > 0 {
            sibling.charge(cfg.initial_sibling_granted * UNIT).unwrap();
        }
        let grant = Arc::new(pool.empty_grant());
        let tmp = tempfile::tempdir().unwrap();
        let spill = open_spill(tmp.path(), 4 * EXTENT, false);
        let qspill = Arc::new(spill.query(None));

        let mut ctx = Ctx::new(store.snapshot());
        ctx.set_grant(Some(grant.clone()));
        ctx.mem_limit = cfg.mem_limit * UNIT;

        struct ConcreteOp<'a> {
            ram: Option<Charge<'a>>,
            staging: Option<Charge<'a>>,
            writer: Option<SpillWriter>,
            run: Option<Arc<SpillRun>>,
            written_frames: usize,
        }

        let mut ops: [ConcreteOp<'_>; 2] = [
            ConcreteOp {
                ram: None,
                staging: None,
                writer: None,
                run: None,
                written_frames: 0,
            },
            ConcreteOp {
                ram: None,
                staging: None,
                writer: None,
                run: None,
                written_frames: 0,
            },
        ];
        let mut prefetch_pin: Option<PrefetchPinForTest<'_>> = None;
        let mut parent_handles = Vec::new();
        let mut model_state = LedgerState::<2>::initial(&cfg);

        for &action in &trace {
            let (next_model, expected_outcome, _) = model::step(&model_state, action, &cfg);
            match action {
                Action::Reserve { op, bytes } => {
                    let res = ctx.charge(bytes * UNIT);
                    match expected_outcome {
                        StepOutcome::Admitted => ops[op].ram = Some(res.unwrap()),
                        StepOutcome::Rejected(RefusalKind::LocalMemory) => assert!(
                            matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                            "{tag}: expected Memory refusal on Reserve"
                        ),
                        StepOutcome::Rejected(RefusalKind::ServerMemory) => assert!(
                            matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
                            "{tag}: expected ServerMemory refusal on Reserve, got {:?}",
                            res.err()
                        ),
                        StepOutcome::Rejected(other) => {
                            panic!("{tag}: unexpected Reserve refusal {other:?}")
                        }
                    }
                }
                Action::Grow { op, delta } => {
                    let res = ops[op].ram.as_ref().unwrap().add(delta * UNIT);
                    match expected_outcome {
                        StepOutcome::Admitted => res.unwrap(),
                        StepOutcome::Rejected(RefusalKind::LocalMemory) => assert!(
                            matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                            "{tag}: expected Memory refusal on Grow"
                        ),
                        StepOutcome::Rejected(RefusalKind::ServerMemory) => assert!(
                            matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
                            "{tag}: expected ServerMemory refusal on Grow, got {:?}",
                            res.err()
                        ),
                        StepOutcome::Rejected(other) => {
                            panic!("{tag}: unexpected Grow refusal {other:?}")
                        }
                    }
                }
                Action::Shrink { op, delta } => {
                    let new_units = model_state.ops[op].ram_bytes - delta;
                    ops[op]
                        .ram
                        .as_ref()
                        .unwrap()
                        .resize_for_test(new_units * UNIT)
                        .unwrap();
                }
                Action::Release { op } => {
                    ops[op].ram = None;
                }
                Action::CheckOutput { bytes } => {
                    let rows = ((bytes * UNIT) / 8) as usize;
                    let res = ctx.check_output(rows, 1);
                    match expected_outcome {
                        StepOutcome::Admitted => res.unwrap(),
                        StepOutcome::Rejected(RefusalKind::LocalMemory) => assert!(
                            matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                            "{tag}: expected Memory refusal on CheckOutput"
                        ),
                        StepOutcome::Rejected(RefusalKind::ServerMemory) => assert!(
                            matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
                            "{tag}: expected ServerMemory refusal on CheckOutput"
                        ),
                        StepOutcome::Rejected(other) => {
                            panic!("{tag}: unexpected CheckOutput refusal {other:?}")
                        }
                    }
                }
                Action::PromoteToLedger => {
                    parent_handles.push(ctx.memory_parent().unwrap());
                }
                Action::EnterCursorMode => {
                    ctx.enter_cursor_mode_for_test().unwrap();
                }
                Action::AdmitPrefetch { bytes } => {
                    let res = ctx.admit_prefetch_for_test(bytes * UNIT);
                    match expected_outcome {
                        StepOutcome::Admitted => prefetch_pin = Some(res.unwrap()),
                        StepOutcome::Rejected(RefusalKind::LocalMemory) => assert!(
                            matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                            "{tag}: expected Memory refusal on AdmitPrefetch"
                        ),
                        StepOutcome::Rejected(RefusalKind::ServerMemory) => assert!(
                            matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
                            "{tag}: expected ServerMemory refusal on AdmitPrefetch"
                        ),
                        StepOutcome::Rejected(other) => {
                            panic!("{tag}: unexpected AdmitPrefetch refusal {other:?}")
                        }
                    }
                }
                Action::EndPrefetch => {
                    prefetch_pin = None;
                }
                Action::ReleaseDecodeEnvelope => {
                    ctx.release_cursor_work_for_test();
                }
                Action::SiblingAcquire => {
                    sibling.charge(cfg.granule * UNIT).unwrap();
                }
                Action::SiblingRelease => {
                    sibling.release(cfg.granule * UNIT);
                }
                Action::BeginSpillStage { op, staging_ram } => {
                    let res = ctx.charge(staging_ram * UNIT);
                    match expected_outcome {
                        StepOutcome::Admitted => ops[op].staging = Some(res.unwrap()),
                        StepOutcome::Rejected(RefusalKind::LocalMemory) => assert!(
                            matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                            "{tag}: expected Memory refusal on BeginSpillStage"
                        ),
                        StepOutcome::Rejected(RefusalKind::ServerMemory) => assert!(
                            matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
                            "{tag}: expected ServerMemory refusal on BeginSpillStage"
                        ),
                        StepOutcome::Rejected(other) => {
                            panic!("{tag}: unexpected BeginSpillStage refusal {other:?}")
                        }
                    }
                }
                Action::SpillWriteFrame { op, frame_bytes } => {
                    if frame_bytes > cfg.spill_limit_bytes {
                        assert_eq!(
                            expected_outcome,
                            StepOutcome::Rejected(RefusalKind::SpillDisk)
                        );
                    } else {
                        if ops[op].writer.is_none() {
                            let mut w = qspill.create(SpillKind::SortRun, 1).unwrap();
                            w.set_frame_rows(sample_ids.len());
                            ops[op].writer = Some(w);
                        }
                        let w = ops[op].writer.as_mut().unwrap();
                        w.write(&[sample_ids.as_slice()], sample_ids.len()).unwrap();
                        ops[op].written_frames += 1;
                    }
                }
                Action::AbortSpillFault { op } => {
                    ops[op].writer = None;
                    ops[op].written_frames = 0;
                    ops[op].staging = None;
                }
                Action::FinishSpillWriter { op } => {
                    // Commit writer to readable run while keeping source RAM charged!
                    let run = Arc::new(ops[op].writer.take().unwrap().finish().unwrap());
                    assert_eq!(
                        run.rows(),
                        (ops[op].written_frames * sample_ids.len()) as u64
                    );
                    ops[op].run = Some(run);
                    assert!(
                        ops[op].ram.is_some(),
                        "{tag}: source RAM must remain held until ReleaseSourceAfterSpill"
                    );
                }
                Action::ReleaseSourceAfterSpill { op } => {
                    ops[op].staging = None;
                    ops[op].ram = None;
                }
                Action::SpillReload { op, frame_ram } => {
                    let res = ctx.charge(frame_ram * UNIT);
                    match expected_outcome {
                        StepOutcome::Admitted => {
                            ops[op].ram = Some(res.unwrap());
                            let mut reader = ops[op].run.as_ref().unwrap().reader().unwrap();
                            let mut total_rows = 0usize;
                            while let Some((cols, len)) = reader.next_frame().unwrap() {
                                assert_eq!(cols[0], sample_ids);
                                total_rows += len;
                            }
                            assert_eq!(total_rows, ops[op].written_frames * sample_ids.len());
                        }
                        StepOutcome::Rejected(_) => assert!(res.is_err()),
                    }
                }
                Action::FinishSpill { op } => {
                    // Always verify the committed run is readable before releasing it.
                    if let Some(run) = ops[op].run.as_ref() {
                        let mut reader = run.reader().unwrap();
                        let mut total_rows = 0usize;
                        while let Some((cols, len)) = reader.next_frame().unwrap() {
                            assert_eq!(cols[0], sample_ids);
                            total_rows += len;
                        }
                        assert_eq!(total_rows, ops[op].written_frames * sample_ids.len());
                    }
                    ops[op].ram = None;
                    ops[op].run = None;
                    ops[op].written_frames = 0;
                }
                Action::CancelOp { op } => {
                    ops[op].ram = None;
                    ops[op].staging = None;
                    ops[op].writer = None;
                    ops[op].run = None;
                    ops[op].written_frames = 0;
                }
                Action::PanicUnwind { op } => {
                    let slot = &mut ops[op];
                    let ram = slot.ram.take();
                    let staging = slot.staging.take();
                    let writer = slot.writer.take();
                    let run = slot.run.take();
                    slot.written_frames = 0;
                    let pin = prefetch_pin.take();
                    let unwound = catch_unwind(AssertUnwindSafe(move || {
                        let _guards = (ram, staging, writer, run, pin);
                        panic_any(InjectedUnwind(tag));
                    }));
                    assert_injected_unwind(unwound, tag, "BFS witness replay");
                }
                Action::CancelQuery => {
                    prefetch_pin = None;
                    ctx.release_cursor_work_for_test();
                    for slot in &mut ops {
                        slot.ram = None;
                        slot.staging = None;
                        slot.writer = None;
                        slot.run = None;
                        slot.written_frames = 0;
                    }
                }
                Action::Teardown => {
                    prefetch_pin = None;
                    ctx.release_cursor_work_for_test();
                    for slot in &mut ops {
                        slot.ram = None;
                        slot.staging = None;
                        slot.writer = None;
                        slot.run = None;
                        slot.written_frames = 0;
                    }
                }
            }

            // Lockstep verification of live_bytes, attempted peak, physical pool reservation,
            // and exact disk file bytes vs rounded server extents after EVERY step!
            assert_eq!(
                ctx.live_bytes_direct(),
                next_model.live_bytes * UNIT,
                "{tag}: live_bytes mismatch after {action:?}"
            );
            assert_eq!(
                ctx.mem_peak(),
                next_model.attempted_peak * UNIT,
                "{tag}: peak_bytes mismatch after {action:?}"
            );
            assert_eq!(
                ctx.prefetch_envelope_bytes_for_test(),
                next_model.prefetch_bytes * UNIT,
                "{tag}: prefetch envelope mismatch after {action:?}"
            );
            assert_eq!(
                pool.granted(),
                grant.granted() + sibling.granted(),
                "{tag}: pool.granted() != grant + sibling after {action:?}"
            );
            assert!(
                pool.granted() <= pool.capacity(),
                "{tag}: pool.granted() exceeded capacity after {action:?}"
            );

            // Exact file bytes and rounded server extents check.
            let actual_file_bytes: u64 = ops
                .iter()
                .map(|o| {
                    o.writer.as_ref().map_or(0, |w| w.bytes())
                        + o.run.as_ref().map_or(0, |r| r.bytes())
                })
                .sum();
            assert_eq!(
                spill.reserved_bytes(),
                expected_spill_extents(actual_file_bytes),
                "{tag}: spill.reserved_bytes() != rounded extents of {actual_file_bytes} after {action:?}"
            );
            assert_eq!(
                actual_file_bytes > 0,
                next_model.disk_file_bytes > 0,
                "{tag}: disk presence mismatch after {action:?}"
            );

            model_state = next_model;
        }

        // Complete teardown: release query, sibling, and spill; assert 100% return to 0.
        drop(prefetch_pin);
        drop(ops);
        drop(parent_handles);
        ctx.release_cursor_work_for_test();
        assert_eq!(ctx.live_bytes_direct(), 0, "{tag}: live leak at teardown");
        drop(ctx);
        drop(qspill);
        assert_eq!(grant.used(), 0, "{tag}: grant leak at teardown");
        drop(grant);
        let sib_used = sibling.used();
        if sib_used > 0 {
            sibling.release(sib_used);
        }
        drop(sibling);
        assert_eq!(pool.granted(), 0, "{tag}: pool leak at teardown");
        assert_eq!(spill.reserved_bytes(), 0, "{tag}: spill leak at teardown");
        assert!(spill_leftovers(tmp.path()).is_empty(), "{tag}: leftovers");
    }
}

/// Deterministic two-phase concurrent test that guarantees:
/// - Phase 1 (barrier-synchronized, 100% deterministic even under `taskset -c 0`):
///   4 threads fill `MEM_LIMIT` on the fast path, hold all 4 fast-path charges alive
///   across `FastMemory` -> `QueryMemoryLedger` promotion, then each thread attempts a
///   grow that deterministically fails with `BudgetKind::Memory` (`limit == MEM_LIMIT`).
/// - Phase 2: high-contention concurrent reserve/grow/resize/drop loop asserting every
///   refusal on both `charge` and `add` is strictly `BudgetKind::Memory` and `live_bytes <= MEM_LIMIT`.
#[test]
fn concrete_concurrent_charges_under_tight_ceiling_and_promotion() {
    const UNIT: u64 = 1024;
    const WORKERS: usize = 4;
    const MEM_LIMIT: u64 = 64 * UNIT;
    const PER_WORKER: u64 = MEM_LIMIT / WORKERS as u64; // 16 * UNIT each -> exact ceiling

    let store = Store::in_memory(StoreOptions::default());
    let pool = QueryPool::new(4 * GRANULE);
    let grant = Arc::new(pool.empty_grant());

    let mut ctx = Ctx::new(store.snapshot());
    ctx.set_grant(Some(grant.clone()));
    ctx.mem_limit = MEM_LIMIT;
    let ctx = Arc::new(ctx);

    let barrier_full = Arc::new(std::sync::Barrier::new(WORKERS + 1));
    let barrier_promoted = Arc::new(std::sync::Barrier::new(WORKERS + 1));
    let barrier_refused = Arc::new(std::sync::Barrier::new(WORKERS + 1));
    let admitted_count = Arc::new(AtomicU64::new(0));
    let refused_count = Arc::new(AtomicU64::new(0));
    let deterministic_refusals = Arc::new(AtomicU64::new(0));

    let threads: Vec<_> = (0..WORKERS as u64)
        .map(|tid| {
            let ctx = ctx.clone();
            let barrier_full = barrier_full.clone();
            let barrier_promoted = barrier_promoted.clone();
            let barrier_refused = barrier_refused.clone();
            let admitted = admitted_count.clone();
            let refused = refused_count.clone();
            let det_refused = deterministic_refusals.clone();
            std::thread::spawn(move || {
                // Phase 1: fill MEM_LIMIT on fast path and hold across promotion.
                let held = ctx.charge(PER_WORKER).unwrap();
                admitted.fetch_add(1, Ordering::Relaxed);
                barrier_full.wait();
                barrier_promoted.wait();

                // All 4 charges (total == MEM_LIMIT) are live on the promoted ledger:
                // every worker's grow MUST fail with BudgetKind::Memory even on 1 CPU.
                let grow_err = held.add(UNIT).unwrap_err();
                assert!(
                    matches!(grow_err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Memory && b.limit == MEM_LIMIT && b.requested > MEM_LIMIT),
                    "worker {tid}: expected deterministic Memory refusal, got {grow_err:?}"
                );
                det_refused.fetch_add(1, Ordering::Relaxed);
                refused.fetch_add(1, Ordering::Relaxed);
                assert_eq!(ctx.live_bytes_direct(), MEM_LIMIT);

                barrier_refused.wait();
                drop(held);

                // Phase 2: concurrent contention stress loop.
                for step in 0..300u64 {
                    let req = (1 + ((step + tid * 7) % 24)) * UNIT;
                    match ctx.charge(req) {
                        Ok(c) => {
                            admitted.fetch_add(1, Ordering::Relaxed);
                            let live = ctx.live_bytes_direct();
                            assert!(live <= MEM_LIMIT, "live={live} > limit={MEM_LIMIT}");
                            let grow = (1 + ((step * 3 + tid) % 16)) * UNIT;
                            match c.add(grow) {
                                Ok(()) => {}
                                Err(Error::BudgetExceeded(b))
                                    if b.kind == BudgetKind::Memory && b.limit == MEM_LIMIT =>
                                {
                                    refused.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(other) => panic!("worker {tid}: unexpected add error {other:?}"),
                            }
                            if step.is_multiple_of(5) {
                                c.resize_for_test(UNIT).unwrap();
                            }
                            let live_after = ctx.live_bytes_direct();
                            assert!(
                                live_after <= MEM_LIMIT,
                                "live_after={live_after} > limit={MEM_LIMIT}"
                            );
                            drop(c);
                        }
                        Err(Error::BudgetExceeded(b))
                            if b.kind == BudgetKind::Memory && b.limit == MEM_LIMIT =>
                        {
                            refused.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(other) => panic!("worker {tid}: unexpected charge error {other:?}"),
                    }
                }
            })
        })
        .collect();

    // Wait until all 4 workers hold fast-path charges filling MEM_LIMIT.
    barrier_full.wait();
    assert_eq!(ctx.live_bytes_direct(), MEM_LIMIT);
    assert_eq!(ctx.mem_peak(), MEM_LIMIT);

    // Promote FastMemory -> QueryMemoryLedger while all 4 fast-path charges are live.
    let parent = ctx.memory_parent().unwrap();
    assert_eq!(ctx.live_bytes_direct(), MEM_LIMIT);
    assert_eq!(ctx.mem_peak(), MEM_LIMIT);
    barrier_promoted.wait();

    // Wait for all 4 deterministic post-promotion refusals before letting workers drop.
    barrier_refused.wait();
    assert_eq!(
        deterministic_refusals.load(Ordering::Acquire),
        WORKERS as u64
    );

    for handle in threads {
        handle.join().unwrap();
    }

    assert!(admitted_count.load(Ordering::Relaxed) >= WORKERS as u64);
    assert!(refused_count.load(Ordering::Relaxed) >= WORKERS as u64);
    assert_eq!(ctx.live_bytes_direct(), 0);
    assert_eq!(ctx.mem_peak(), MEM_LIMIT);
    drop(parent);
    drop(ctx);
    assert_eq!(grant.used(), 0);
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

// ============================================================================
// Section 3: Concrete Store/SPARQL Tight-Budget & Fault-Injection Suite
// ============================================================================

fn build_test_store(n: usize) -> Store {
    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::with_capacity(n * 160);
    for i in 0..n {
        let a = (i * 7919) % n;
        let k = (a * 31) % (n / 2).max(1);
        let g = (a * 17) % n;
        let v = (a * 13) % 97;
        data.push_str(&format!(
            "<urn:a:{a}> <urn:k> <urn:key:{k}> ; <urn:g> {g} ; <urn:v> {v} .\n"
        ));
        let b = (i * 104_729) % n;
        let bk = (b * 29) % (n / 2).max(1);
        let w = (b * 19) % 89;
        data.push_str(&format!(
            "<urn:b:{b}> <urn:bk> <urn:key:{bk}> ; <urn:w> {w} ; <urn:x1> {} ; <urn:x2> {} .\n",
            b * 3,
            b * 5
        ));
    }
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store
}

const Q_ORDER_BY_INT: &str =
    "SELECT ?a ?g ?v { ?a <urn:g> ?g . ?a <urn:v> ?v } ORDER BY DESC(?v) ?g";

const Q_ORDER_BY_IRI: &str =
    "SELECT ?a ?g ?v { ?a <urn:g> ?g . ?a <urn:v> ?v } ORDER BY DESC(?v) ?g ?a";

const Q_GROUP_BY: &str =
    "SELECT ?g (COUNT(*) AS ?c) (SUM(?v) AS ?s) { ?a <urn:g> ?g . ?a <urn:v> ?v } GROUP BY ?g";

const Q_DISTINCT: &str = "SELECT DISTINCT ?g ?v { { ?a <urn:g> ?g . ?a <urn:v> ?v } UNION { ?a <urn:g> ?g . ?a <urn:v> ?v FILTER(?v > 10) } }";

const Q_HASH_JOIN: &str = "SELECT ?a ?v ?b ?w ?k { ?a <urn:v> ?v . ?a <urn:k> ?k . ?b <urn:bk> ?k . ?b <urn:w> ?w . ?b <urn:x1> ?x1 . ?b <urn:x2> ?x2 }";

const Q_COMBINED: &str = "SELECT ?k (COUNT(*) AS ?c) (SUM(?w) AS ?sw) { ?a <urn:v> ?v . ?a <urn:k> ?k . ?b <urn:bk> ?k . ?b <urn:w> ?w . ?b <urn:x1> ?x1 } GROUP BY ?k ORDER BY DESC(?sw) ?k";

/// Walk the typed `CursorPlan` tree and return counter `counter_name` from the intended
/// operator node (matching `operator_name`), rather than scanning plan JSON text.
fn node_counter(plan: &CursorPlan, operator_name: &str, counter_name: &str) -> Option<u64> {
    if plan.operator.operator == operator_name
        && let Some(val) = plan
            .operator
            .counters
            .as_ref()
            .and_then(|m| m.get(counter_name))
            .and_then(|v| v.as_u64())
    {
        return Some(val);
    }
    for child in &plan.children {
        if let Some(val) = node_counter(child, operator_name, counter_name) {
            return Some(val);
        }
    }
    None
}

fn sorted_rows(mut rows: Vec<String>) -> Vec<String> {
    rows.sort();
    rows
}

fn eager_rows(store: &Store, q: &str, keep_order: bool) -> Vec<String> {
    let res = query(
        store.snapshot(),
        q,
        &QueryOptions {
            no_cache: true,
            ..Default::default()
        },
    )
    .unwrap();
    let rows: Vec<String> = res
        .rows()
        .unwrap()
        .into_iter()
        .map(|r| format!("{r:?}"))
        .collect();
    if keep_order { rows } else { sorted_rows(rows) }
}

#[derive(Debug)]
struct CursorRun {
    rows: Vec<String>,
    plan: CursorPlan,
    peak: u64,
}

/// Run a strict cursor query, monitoring `meter.live_bytes()` and monotonic `mem_peak_bytes`
/// on every batch pull, and asserting zero leaked charges, `grant.used() == 0`,
/// `pool.granted() == 0`, and `spill.reserved_bytes() == 0` on EVERY exit path (including
/// preparation refusal inside `select_cursor`, mid-stream refusal, and normal completion).
#[allow(clippy::too_many_arguments)]
fn run_checked_cursor(
    store: &Store,
    q: &str,
    mem_limit: u64,
    pool: &Arc<QueryPool>,
    spill: Option<Arc<Spill>>,
    max_spill_bytes: Option<u64>,
    batch_rows: usize,
    allows_ctx_value_cache: bool,
) -> Result<CursorRun, Error> {
    let grant = Arc::new(pool.empty_grant());
    let opts = QueryOptions {
        max_memory_bytes: Some(mem_limit),
        grant: Some(grant.clone()),
        spill: spill.clone(),
        max_spill_bytes,
        no_cache: true,
        ..Default::default()
    };
    let cursor_opts = CursorOptions {
        batch_rows,
        fallback: FallbackPolicy::RejectMaterialization,
        ..Default::default()
    };

    let select_res = select_cursor(store.snapshot(), q, &opts, &cursor_opts);
    drop(opts);

    let mut cursor = match select_res {
        Ok(cursor) => cursor,
        Err(err) => {
            // Even on early refusal in `select_cursor`, verify 0 grant/pool/spill leaks
            // BEFORE dropping `PoolGrant`!
            assert_eq!(
                grant.used(),
                0,
                "grant.used() leaked after select_cursor error ({err:?}) for {q}"
            );
            drop(grant);
            assert_eq!(
                pool.granted(),
                0,
                "pool.granted() leaked after select_cursor error ({err:?}) for {q}"
            );
            if let Some(sp) = &spill {
                assert_eq!(
                    sp.reserved_bytes(),
                    0,
                    "spill.reserved_bytes() leaked after select_cursor error ({err:?}) for {q}"
                );
            }
            return Err(err);
        }
    };

    let meter = cursor.memory_meter();
    let mut rows = Vec::new();
    let mut prev_peak = 0u64;

    let pull_res: Result<(), Error> = (|| {
        while let Some(batch) = cursor.next_batch()? {
            let live = meter.live_bytes();
            let stats = cursor.stats();
            assert!(
                live <= mem_limit,
                "live_bytes={live} exceeded mem_limit={mem_limit} mid-stream for {q}"
            );
            assert!(
                stats.mem_peak_bytes <= mem_limit,
                "mem_peak_bytes={} exceeded mem_limit={mem_limit} while streaming for {q}",
                stats.mem_peak_bytes
            );
            assert!(
                stats.mem_peak_bytes >= prev_peak,
                "mem_peak_bytes regressed {} -> {} for {q}",
                prev_peak,
                stats.mem_peak_bytes
            );
            prev_peak = stats.mem_peak_bytes;

            for i in 0..batch.len() {
                let row = batch.row(i).unwrap().values().to_vec();
                rows.push(format!("{row:?}"));
            }
            drop(batch);
        }
        Ok(())
    })();

    let stats = cursor.stats();
    assert!(
        stats.mem_peak_bytes >= prev_peak,
        "final mem_peak_bytes regressed {} -> {} for {q}",
        prev_peak,
        stats.mem_peak_bytes
    );
    // On successful completion (or non-output-check refusal), admitted peak is bounded by
    // `mem_limit`. On `BudgetExceeded(Memory)` from an attempted-output check, `stats.mem_peak_bytes`
    // may reflect the attempted output estimate (`>= mem_limit`), never admitting live bytes.
    if pull_res.is_ok() {
        assert!(
            stats.mem_peak_bytes <= mem_limit,
            "completed mem_peak_bytes={} exceeded mem_limit={mem_limit} for {q}",
            stats.mem_peak_bytes
        );
    }

    let plan = cursor.plan().clone();
    let status = cursor.status();
    cursor.close();
    drop(cursor);

    let residual = meter.live_bytes();
    if allows_ctx_value_cache {
        let value_cache_cap = (mem_limit / 8).min(64 << 20);
        assert!(
            residual <= value_cache_cap,
            "residual live_bytes={residual} exceeded ValueCache cap={value_cache_cap} after cursor drop for {q}"
        );
    } else {
        assert_eq!(
            residual, 0,
            "live_bytes leaked after cursor drop (result={pull_res:?}) for {q}"
        );
    }
    drop(meter);

    assert_eq!(
        grant.used(),
        0,
        "grant.used() leaked after query end for {q}"
    );
    drop(grant);
    assert_eq!(
        pool.granted(),
        0,
        "pool.granted() leaked after query drop for {q}"
    );
    if let Some(sp) = &spill {
        assert_eq!(
            sp.reserved_bytes(),
            0,
            "spill.reserved_bytes() leaked after query drop for {q}"
        );
    }

    pull_res?;
    assert_eq!(status, CursorStatus::Complete);
    Ok(CursorRun {
        rows,
        plan,
        peak: stats.mem_peak_bytes,
    })
}

/// Shared assertion helper for one spill-capable operator under a tight `mem_limit`:
/// 1. Unlimited run (with matched batch size) peaks above `tight_limit`.
/// 2. Without spill, `tight_limit` fails with structured `BudgetKind::Memory` (`limit == tight_limit`)
///    and leaks 0 bytes.
/// 3. With spill (plain & encrypted), `tight_limit` succeeds, stays `<= tight_limit`,
///    reports `spilledBytes > 0` on the intended plan node (`plan_op`), matches eager output,
///    and leaks 0 RAM/disk/pool.
#[allow(clippy::too_many_arguments)]
fn verify_operator_tight_budget_and_spill(
    store: &Store,
    label: &str,
    plan_op: &str,
    q: &str,
    tight_limit: u64,
    keep_order: bool,
    allows_ctx_value_cache: bool,
) {
    const BATCH_ROWS: usize = 1024;
    let pool = QueryPool::new(128 << 20);
    let expected = eager_rows(store, q, keep_order);
    assert!(!expected.is_empty(), "{label}: empty expected rows");

    // 1. Matched non-spilling unlimited control run must peak above `tight_limit`.
    let unlimited = run_checked_cursor(
        store,
        q,
        64 << 20,
        &pool,
        None,
        None,
        BATCH_ROWS,
        allows_ctx_value_cache,
    )
    .unwrap();
    assert!(
        unlimited.peak > tight_limit,
        "{label}: unlimited peak={} must exceed tight_limit={tight_limit}",
        unlimited.peak
    );
    let unlimited_cmp = if keep_order {
        unlimited.rows
    } else {
        sorted_rows(unlimited.rows)
    };
    assert_eq!(unlimited_cmp, expected, "{label}: unlimited mismatch");

    // 2. Tight ceiling without spill fails with structured Memory budget error and 0 leak.
    let refused = run_checked_cursor(
        store,
        q,
        tight_limit,
        &pool,
        None,
        None,
        BATCH_ROWS,
        allows_ctx_value_cache,
    );
    assert!(
        matches!(&refused, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory && b.limit == tight_limit && b.requested > tight_limit),
        "{label}: expected structured Memory refusal (limit={tight_limit}), got {:?}",
        refused.err()
    );
    assert_eq!(pool.granted(), 0, "{label}: pool leaked after refusal");

    // 3. Tight ceiling with spill (plain & encrypted) succeeds within ceiling and reports
    //    `spilledBytes > 0` on the intended operator node in `CursorPlan`.
    for encrypted in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let spill = open_spill(tmp.path(), 1 << 30, encrypted);
        let spilled = run_checked_cursor(
            store,
            q,
            tight_limit,
            &pool,
            Some(spill.clone()),
            None,
            BATCH_ROWS,
            allows_ctx_value_cache,
        )
        .unwrap_or_else(|e| panic!("{label} (encrypted={encrypted}) failed: {e:?}"));

        assert!(
            spilled.peak <= tight_limit,
            "{label}: peak={} > tight_limit={tight_limit}",
            spilled.peak
        );
        assert!(
            node_counter(&spilled.plan, plan_op, "spilledBytes").is_some_and(|b| b > 0),
            "{label}: expected spilledBytes > 0 on {plan_op} node; plan={:?}",
            spilled.plan
        );
        let spilled_cmp = if keep_order {
            spilled.rows
        } else {
            sorted_rows(spilled.rows)
        };
        assert_eq!(
            spilled_cmp, expected,
            "{label} (encrypted={encrypted}): spilled rows mismatch"
        );
        assert_eq!(spill.reserved_bytes(), 0);
        assert!(spill_leftovers(tmp.path()).is_empty());
        assert_eq!(pool.granted(), 0);
    }
}

#[test]
fn concrete_order_by_tight_budget_spill_and_refusal() {
    let store = build_test_store(20_000);
    verify_operator_tight_budget_and_spill(
        &store,
        "ORDER BY (inline)",
        "OrderBy",
        Q_ORDER_BY_INT,
        1 << 20,
        true,
        false,
    );
    verify_operator_tight_budget_and_spill(
        &store,
        "ORDER BY (IRI)",
        "OrderBy",
        Q_ORDER_BY_IRI,
        1 << 20,
        true,
        true,
    );
}

#[test]
fn concrete_group_by_tight_budget_spill_and_refusal() {
    let store = build_test_store(25_000);
    verify_operator_tight_budget_and_spill(
        &store,
        "GROUP BY",
        "GroupBy",
        Q_GROUP_BY,
        1 << 20,
        false,
        false,
    );
}

#[test]
fn concrete_distinct_tight_budget_spill_and_refusal() {
    let store = build_test_store(30_000);
    verify_operator_tight_budget_and_spill(
        &store,
        "DISTINCT",
        "Distinct",
        Q_DISTINCT,
        1 << 20,
        false,
        false,
    );
}

#[test]
fn concrete_hash_join_tight_budget_spill_and_refusal() {
    let store = build_test_store(20_000);
    verify_operator_tight_budget_and_spill(
        &store,
        "HASH JOIN",
        "HashJoin",
        Q_HASH_JOIN,
        1 << 20,
        false,
        false,
    );
}

#[test]
fn concrete_combined_pipeline_under_tight_shared_budget() {
    let store = build_test_store(20_000);
    let pool = QueryPool::new(128 << 20);
    let tmp = tempfile::tempdir().unwrap();
    let spill = open_spill(tmp.path(), 1 << 30, false);
    let expected = eager_rows(&store, Q_COMBINED, true);
    assert!(!expected.is_empty());

    let tight_limit = 2 << 20;
    let res = run_checked_cursor(
        &store,
        Q_COMBINED,
        tight_limit,
        &pool,
        Some(spill.clone()),
        None,
        512,
        true,
    )
    .unwrap();
    assert_eq!(res.rows, expected);
    assert!(res.peak <= tight_limit, "peak={}", res.peak);
    let join_spilled = node_counter(&res.plan, "HashJoin", "spilledBytes").unwrap_or(0);
    let group_spilled = node_counter(&res.plan, "GroupBy", "spilledBytes").unwrap_or(0);
    let order_spilled = node_counter(&res.plan, "OrderBy", "spilledBytes").unwrap_or(0);
    assert!(
        join_spilled + group_spilled + order_spilled > 0,
        "expected at least one blocking operator in combined pipeline to spill: {:?}",
        res.plan
    );
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(spill_leftovers(tmp.path()).is_empty());
    assert_eq!(pool.granted(), 0);
}

/// Inject `Fault::Reserve`, `Fault::Write`, `Fault::Read`, and tight `max_spill_bytes`
/// across all spill-capable operators with matched non-faulted controls before and after
/// each fault (proving the exact injected fault fired and was consumed), checking structured
/// budget limits, `live_bytes == 0`, `grant.used() == 0`, `pool.granted() == 0`, and zero
/// leftover spill files.
#[test]
fn concrete_spill_fault_injection_across_all_operators() {
    const BATCH_ROWS: usize = 1024;
    const TIGHT_LIMIT: u64 = 1 << 20;
    const TINY_DISK_LIMIT: u64 = 4 << 10;

    let store = build_test_store(25_000);
    let pool = QueryPool::new(128 << 20);

    let operators = [
        ("ORDER BY", "OrderBy", Q_ORDER_BY_INT, false),
        ("ORDER BY (IRI)", "OrderBy", Q_ORDER_BY_IRI, true),
        ("GROUP BY", "GroupBy", Q_GROUP_BY, false),
        ("DISTINCT", "Distinct", Q_DISTINCT, false),
        ("HASH JOIN", "HashJoin", Q_HASH_JOIN, false),
    ];

    for (label, plan_op, q, allows_cache) in operators {
        let tmp = tempfile::tempdir().unwrap();
        let spill = open_spill(tmp.path(), 1 << 30, false);

        // Matched non-faulted control: proves this exact config succeeds and spills on `plan_op`.
        let control = run_checked_cursor(
            &store,
            q,
            TIGHT_LIMIT,
            &pool,
            Some(spill.clone()),
            None,
            BATCH_ROWS,
            allows_cache,
        )
        .unwrap_or_else(|e| panic!("{label} non-faulted control failed: {e:?}"));
        assert!(
            node_counter(&control.plan, plan_op, "spilledBytes").is_some_and(|b| b > 0),
            "{label} control must spill on {plan_op}"
        );

        // 1. Tight query disk spill ceiling -> structured BudgetExceeded(Spill) with limit == TINY_DISK_LIMIT.
        let disk_err = run_checked_cursor(
            &store,
            q,
            TIGHT_LIMIT,
            &pool,
            Some(spill.clone()),
            Some(TINY_DISK_LIMIT),
            BATCH_ROWS,
            allows_cache,
        )
        .unwrap_err();
        assert!(
            matches!(&disk_err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Spill && b.limit == TINY_DISK_LIMIT && b.requested > TINY_DISK_LIMIT),
            "{label} max_spill_bytes: expected structured Spill refusal (limit={TINY_DISK_LIMIT}), got {disk_err:?}"
        );
        assert!(spill_leftovers(tmp.path()).is_empty(), "{label} leftovers");

        // 2-4. One-shot faults: after each faulted run fails with the expected error, a
        //      matched non-faulted control on the SAME `Spill` must succeed, proving the
        //      one-shot fault actually fired and was consumed (not masked by another error).
        for (fault, expect_corrupt) in [
            (Fault::Reserve, false),
            (Fault::Write, false),
            (Fault::Read, true),
        ] {
            spill.inject_fault(fault, 1);
            let err = run_checked_cursor(
                &store,
                q,
                TIGHT_LIMIT,
                &pool,
                Some(spill.clone()),
                None,
                BATCH_ROWS,
                allows_cache,
            )
            .unwrap_err();
            if expect_corrupt {
                assert!(
                    matches!(&err, Error::Corrupt(_)),
                    "{label} {fault:?}: expected Corrupt, got {err:?}"
                );
            } else {
                assert!(
                    matches!(&err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Spill),
                    "{label} {fault:?}: expected Spill refusal, got {err:?}"
                );
            }
            assert_eq!(spill.reserved_bytes(), 0, "{label} {fault:?}");
            assert!(spill_leftovers(tmp.path()).is_empty(), "{label} {fault:?}");
            assert_eq!(pool.granted(), 0, "{label} {fault:?}");

            // Post-fault control proves the one-shot fault was consumed by the faulted run.
            let post = run_checked_cursor(
                &store,
                q,
                TIGHT_LIMIT,
                &pool,
                Some(spill.clone()),
                None,
                BATCH_ROWS,
                allows_cache,
            )
            .unwrap_or_else(|e| {
                panic!("{label} post-{fault:?} control failed (fault did not fire?): {e:?}")
            });
            assert_eq!(
                post.rows.len(),
                control.rows.len(),
                "{label} post-{fault:?}"
            );
        }
    }
}

/// Exercise cancellation (pre-pull and mid-stream), early cursor drop, and tight
/// `QueryPool` exhaustion (`ServerMemory`) across all four spill-capable operators,
/// asserting 100% release of `live_bytes`, `grant.used()`, `pool.granted()`, and spill files.
#[test]
fn concrete_cancellation_early_drop_and_server_pool_unwind() {
    const TIGHT_LIMIT: u64 = 1 << 20;
    const TINY_POOL_CAP: u64 = 256 << 10;

    let store = build_test_store(25_000);
    let cursor_opts = CursorOptions {
        batch_rows: 128,
        fallback: FallbackPolicy::RejectMaterialization,
        ..Default::default()
    };

    let operators = [
        ("ORDER BY", Q_ORDER_BY_INT),
        ("GROUP BY", Q_GROUP_BY),
        ("DISTINCT", Q_DISTINCT),
        ("HASH JOIN", Q_HASH_JOIN),
    ];

    for (label, q) in operators {
        let pool = QueryPool::new(128 << 20);
        let tmp = tempfile::tempdir().unwrap();
        let spill = open_spill(tmp.path(), 1 << 30, false);

        // A. Pre-pull cancellation.
        {
            let grant = Arc::new(pool.empty_grant());
            let cancel = Arc::new(AtomicBool::new(true));
            let opts = QueryOptions {
                max_memory_bytes: Some(TIGHT_LIMIT),
                grant: Some(grant.clone()),
                spill: Some(spill.clone()),
                cancel: Some(cancel),
                no_cache: true,
                ..Default::default()
            };
            let res = select_cursor(store.snapshot(), q, &opts, &cursor_opts);
            drop(opts);
            match res {
                Err(Error::Cancelled) => {}
                Ok(mut c) => {
                    let meter = c.memory_meter();
                    let next = c.next_batch();
                    assert!(
                        matches!(next, Err(Error::Cancelled)),
                        "{label}: expected Cancelled, got {:?}",
                        next.err()
                    );
                    assert!(c.stats().mem_peak_bytes <= TIGHT_LIMIT);
                    drop(c);
                    assert_eq!(meter.live_bytes(), 0, "{label} pre-cancel leak");
                }
                Err(other) => panic!("{label}: unexpected pre-cancel error {other:?}"),
            }
            assert_eq!(grant.used(), 0, "{label} pre-cancel grant leak");
            drop(grant);
            assert_eq!(pool.granted(), 0, "{label} pre-cancel pool leak");
            assert_eq!(spill.reserved_bytes(), 0, "{label} pre-cancel spill leak");
            assert!(spill_leftovers(tmp.path()).is_empty(), "{label}");
        }

        // B. Mid-stream cancellation after pulling the first batch.
        {
            let grant = Arc::new(pool.empty_grant());
            let cancel = Arc::new(AtomicBool::new(false));
            let opts = QueryOptions {
                max_memory_bytes: Some(TIGHT_LIMIT),
                grant: Some(grant.clone()),
                spill: Some(spill.clone()),
                cancel: Some(cancel.clone()),
                no_cache: true,
                ..Default::default()
            };
            let mut c = select_cursor(store.snapshot(), q, &opts, &cursor_opts).unwrap();
            drop(opts);
            let meter = c.memory_meter();
            let first = c.next_batch().unwrap();
            assert!(first.is_some(), "{label}: expected first batch");
            assert!(meter.live_bytes() <= TIGHT_LIMIT);
            drop(first);

            cancel.store(true, Ordering::Relaxed);
            let next = c.next_batch();
            assert!(
                matches!(next, Err(Error::Cancelled)),
                "{label} mid-cancel: expected Cancelled, got {:?}",
                next.err()
            );
            assert!(c.stats().mem_peak_bytes <= TIGHT_LIMIT);
            drop(c);
            assert_eq!(meter.live_bytes(), 0, "{label} mid-cancel leak");
            drop(meter);
            assert_eq!(grant.used(), 0, "{label} mid-cancel grant leak");
            drop(grant);
            assert_eq!(pool.granted(), 0, "{label} mid-cancel pool leak");
            assert_eq!(spill.reserved_bytes(), 0, "{label} mid-cancel spill leak");
            assert!(spill_leftovers(tmp.path()).is_empty(), "{label}");
        }

        // C. Early drop right after pulling the first batch (without calling `close`).
        {
            let grant = Arc::new(pool.empty_grant());
            let opts = QueryOptions {
                max_memory_bytes: Some(TIGHT_LIMIT),
                grant: Some(grant.clone()),
                spill: Some(spill.clone()),
                no_cache: true,
                ..Default::default()
            };
            let mut c = select_cursor(store.snapshot(), q, &opts, &cursor_opts).unwrap();
            drop(opts);
            let meter = c.memory_meter();
            let first = c.next_batch().unwrap();
            assert!(first.is_some(), "{label}: expected first batch");
            drop(first);
            assert!(c.stats().mem_peak_bytes <= TIGHT_LIMIT);
            drop(c);
            assert_eq!(meter.live_bytes(), 0, "{label} early-drop leak");
            drop(meter);
            assert_eq!(grant.used(), 0, "{label} early-drop grant leak");
            drop(grant);
            assert_eq!(pool.granted(), 0, "{label} early-drop pool leak");
            assert_eq!(spill.reserved_bytes(), 0, "{label} early-drop spill leak");
            assert!(spill_leftovers(tmp.path()).is_empty(), "{label}");
        }

        // D. Tight server `QueryPool` ceiling below `max_memory_bytes` (no spill):
        //    must fail with structured `ServerMemory` (`limit == TINY_POOL_CAP`) and zero leaks.
        {
            let tiny_pool = QueryPool::new(TINY_POOL_CAP);
            let err = run_checked_cursor(&store, q, 64 << 20, &tiny_pool, None, None, 1024, false)
                .unwrap_err();
            assert!(
                matches!(&err, Error::BudgetExceeded(b) if b.kind == BudgetKind::ServerMemory && b.limit == TINY_POOL_CAP && b.requested > TINY_POOL_CAP),
                "{label} tiny pool: expected structured ServerMemory (limit={TINY_POOL_CAP}), got {err:?}"
            );
            assert_eq!(tiny_pool.granted(), 0, "{label} tiny pool leak");
        }
    }
}

/// Panic while consuming a spilling cursor across all four operators, verifying the
/// preconditions (nonempty held `QueryBatch`, positive `meter.live_bytes()`, AND positive
/// active `spill.reserved_bytes()`) right before injecting a dedicated `InjectedUnwind`
/// payload, and verifying 100% release of RAM, grant, pool, and spill files after unwind.
#[test]
fn concrete_panic_unwind_during_cursor_consumption_releases_all_charges() {
    let store = build_test_store(25_000);
    let tight_limit = 1 << 20;
    let cursor_opts = CursorOptions {
        batch_rows: 128,
        fallback: FallbackPolicy::RejectMaterialization,
        ..Default::default()
    };

    for (label, q) in [
        ("ORDER BY", Q_ORDER_BY_INT),
        ("GROUP BY", Q_GROUP_BY),
        ("DISTINCT", Q_DISTINCT),
        ("HASH JOIN", Q_HASH_JOIN),
    ] {
        let pool = QueryPool::new(128 << 20);
        let grant = Arc::new(pool.empty_grant());
        let tmp = tempfile::tempdir().unwrap();
        let spill = open_spill(tmp.path(), 1 << 30, false);
        let opts = QueryOptions {
            max_memory_bytes: Some(tight_limit),
            grant: Some(grant.clone()),
            spill: Some(spill.clone()),
            no_cache: true,
            ..Default::default()
        };

        let mut cursor = select_cursor(store.snapshot(), q, &opts, &cursor_opts).unwrap();
        drop(opts);
        let meter_outer = cursor.memory_meter();
        let meter = cursor.memory_meter();
        let spill_check = spill.clone();

        let unwound = catch_unwind(AssertUnwindSafe(move || {
            // Pull until spill is actively open on disk while holding a nonempty batch.
            let mut active_batch = None;
            while let Some(batch) = cursor.next_batch().unwrap() {
                assert!(!batch.is_empty(), "{label}: empty batch");
                if spill_check.reserved_bytes() > 0 {
                    active_batch = Some(batch);
                    break;
                }
            }
            let held_batch = active_batch.unwrap_or_else(|| {
                panic!("{label}: cursor completed without ever holding an active spill reservation")
            });
            assert!(
                !held_batch.is_empty(),
                "{label}: held batch must be nonempty"
            );
            assert!(
                meter.live_bytes() > 0,
                "{label}: live_bytes must be positive right before panic unwind"
            );
            assert!(
                spill_check.reserved_bytes() > 0,
                "{label}: spill.reserved_bytes() must be positive right before panic unwind"
            );
            assert!(cursor.stats().mem_peak_bytes <= tight_limit);
            // Panic with dedicated marker while `held_batch` and `cursor` (with open spill
            // files) are live on the unwinding stack.
            let _keep_alive = (&held_batch, &cursor);
            panic_any(InjectedUnwind(label));
        }));
        assert_injected_unwind(unwound, label, label);

        assert_eq!(
            meter_outer.live_bytes(),
            0,
            "{label}: live_bytes leaked across panic unwind"
        );
        drop(meter_outer);
        assert_eq!(
            grant.used(),
            0,
            "{label}: grant.used() leaked across panic unwind"
        );
        drop(grant);
        assert_eq!(
            pool.granted(),
            0,
            "{label}: pool.granted() leaked across panic unwind"
        );
        assert_eq!(
            spill.reserved_bytes(),
            0,
            "{label}: spill.reserved_bytes() leaked across panic unwind"
        );
        assert!(spill_leftovers(tmp.path()).is_empty(), "{label}");
    }
}
