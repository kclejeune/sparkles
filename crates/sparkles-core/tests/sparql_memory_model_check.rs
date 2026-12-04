//! Bounded BFS state-space model checker and concrete `Store`/SPARQL fault-injection
//! suite for the SPARQL memory-admission ledger (`FastMemory`, `QueryMemoryLedger`,
//! `PoolGrant`/`QueryPool`) and spill-capable cursor operators (`ORDER BY`, `GROUP BY`,
//! `DISTINCT`, `JOIN`).
//!
//! Structure:
//! 1. **Bounded BFS Model Checker (`model`)**: exhaustively explores interleaved
//!    `reserve`, `grow`, `shrink`, `release`, fast-to-ledger promotion, cursor-mode
//!    transition, optional prefetch pin/reclaim, multi-step spill handoff (staging,
//!    commit, fault abort, reload, finish), cancellation, and panic/unwind transitions,
//!    verifying exact charge conservation, monotonic ceiling-bounded peak, atomic
//!    RAM-to-disk spill handoff, and 100% cleanup on completion or unwind.
//! 2. **Concrete Ledger & Spill Trace Replay**: replays representative BFS traces
//!    (including fast-to-ledger promotion, nested `memory_parent()` children, panic
//!    unwinds, and `SpillWriter`/`SpillRun` handoffs) against the real `Ctx`, `Charge`,
//!    `QueryPool`, `PoolGrant`, and `Spill` implementations.
//! 3. **Concrete `Store`/SPARQL Fault-Injection Suite**: exercises tight `mem_limit`
//!    ceilings, `QueryPool` limits, `Spill` faults (`Reserve`, `Write`, `Read`),
//!    disk-budget exhaustion, cancellation, early drop, and panic unwinds across
//!    `ORDER BY`, `GROUP BY`, `DISTINCT`, `JOIN`, and combined pipelines.

use oxrdfio::RdfFormat;
use rustc_hash::FxHashMap;
use sparkles_core::id::Id;
use sparkles_core::io::Source;
use sparkles_core::sparql::pool::QueryPool;
use sparkles_core::sparql::{
    Ctx, CursorOptions, CursorStatus, FallbackPolicy, QueryOptions, query, select_cursor,
};
use sparkles_core::spill::{Fault, Spill, SpillKind, SpillOptions};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::{BudgetKind, Error};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

// ============================================================================
// Section 1: Bounded BFS State-Space Model Checker
// ============================================================================

mod model {
    use super::*;

    /// Execution/accounting mode of the query memory ledger, mirroring
    /// `FastMemory` -> `QueryMemoryLedger` (eager) -> `QueryMemoryLedger` (cursor).
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum LedgerMode {
        /// Lock-free `FastMemory` account before ledger promotion.
        FastEager,
        /// Promoted `QueryMemoryLedger` in eager mode (grant retains high-water mark).
        PromotedEager,
        /// Promoted `QueryMemoryLedger` in cursor mode (grant tracks live bytes in steps,
        /// and optional prefetch headroom is reclaimable when unpinned).
        Cursor,
    }

    /// Lifecycle state of one operator actor participating in the query.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum OpStatus {
        Idle,
        Active,
        SpillStaging,
        Spilled,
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
        /// Committed disk spill reservation (`SpillRun`).
        pub disk_bytes: u64,
        /// Uncommitted disk spill reservation (`SpillWriter`) during `SpillStaging`.
        pub staged_disk: u64,
    }

    impl OpState {
        pub const fn idle() -> Self {
            Self {
                status: OpStatus::Idle,
                ram_bytes: 0,
                staging_ram: 0,
                disk_bytes: 0,
                staged_disk: 0,
            }
        }

        pub const fn total_ram(self) -> u64 {
            self.ram_bytes + self.staging_ram
        }

        pub const fn total_disk(self) -> u64 {
            self.disk_bytes + self.staged_disk
        }

        pub const fn is_terminal(self) -> bool {
            matches!(
                self.status,
                OpStatus::Idle | OpStatus::Done | OpStatus::Unwound
            )
        }
    }

    /// Complete canonical state explored by the bounded BFS model checker.
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub struct LedgerState<const N: usize> {
        pub mode: LedgerMode,
        pub live_bytes: u64,
        pub peak_bytes: u64,
        /// Grant reservation held from the server pool.
        pub eager_reserved: u64,
        /// Optional cursor prefetch envelope bytes (reclaimable when `!prefetch_active`).
        pub prefetch_bytes: u64,
        /// Whether an active prefetch scope currently pins `prefetch_bytes`.
        pub prefetch_active: bool,
        pub disk_reserved: u64,
        pub disk_peak: u64,
        pub cancelled: bool,
        pub ops: [OpState; N],
    }

    impl<const N: usize> LedgerState<N> {
        pub fn initial() -> Self {
            Self {
                mode: LedgerMode::FastEager,
                live_bytes: 0,
                peak_bytes: 0,
                eager_reserved: 0,
                prefetch_bytes: 0,
                prefetch_active: false,
                disk_reserved: 0,
                disk_peak: 0,
                cancelled: false,
                ops: [OpState::idle(); N],
            }
        }

        pub fn sum_op_ram(&self) -> u64 {
            self.ops.iter().map(|o| o.total_ram()).sum()
        }

        pub fn sum_op_disk(&self) -> u64 {
            self.ops.iter().map(|o| o.total_disk()).sum()
        }

        pub fn all_ops_terminal(&self) -> bool {
            self.ops.iter().all(|o| o.is_terminal())
        }
    }

    /// Transitions explored across interleaved operator/ledger steps.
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
        PromoteToLedger,
        EnterCursorMode,
        AdmitPrefetch {
            bytes: u64,
        },
        EndPrefetch,
        ReleaseDecodeEnvelope,
        BeginSpill {
            op: usize,
            staging_ram: u64,
            disk_bytes: u64,
        },
        CommitSpill {
            op: usize,
        },
        AbortSpillFault {
            op: usize,
        },
        SpillReload {
            op: usize,
            frame_ram: u64,
        },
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
    }

    /// Deliberate bug injection used to validate that the BFS invariant checker
    /// detects real violations and reports shortest counterexample traces.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum InjectedBug {
        None,
        /// Spill commit forgets to release the original payload RAM charge (double-charge).
        SpillCommitDoubleCharge,
        /// Spill commit under-charges by dropping staging before committing disk or
        /// leaving live bytes out of sync with active charges.
        SpillCommitUnderChargeDrift,
        /// Panic unwind leaks one unit of RAM charge instead of releasing 100%.
        PanicUnwindLeak,
        /// Refused over-budget allocation still mutates `peak_bytes` above `mem_limit`.
        RefusedChargeOverBudgetPeak,
    }

    #[derive(Clone, Copy, Debug)]
    pub struct ModelConfig {
        pub mem_limit: u64,
        pub pool_limit: u64,
        pub spill_limit: u64,
        pub live_step: u64,
        pub live_slack: u64,
        pub max_depth: usize,
        pub max_states: usize,
        pub bug: InjectedBug,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum StepOutcome {
        Admitted,
        Rejected,
    }

    /// Coverage counters proving the BFS genuinely explored every critical transition family.
    #[derive(Clone, Debug, Default)]
    pub struct BfsReport {
        pub states_explored: usize,
        pub transitions_checked: usize,
        pub rejections_verified: usize,
        pub promotions_verified: usize,
        pub cursor_transitions_verified: usize,
        pub prefetch_reclaims_verified: usize,
        pub spill_commits_verified: usize,
        pub spill_fault_aborts_verified: usize,
        pub cancellations_verified: usize,
        pub panic_unwinds_verified: usize,
        pub terminal_zero_states: usize,
        pub max_depth_reached: usize,
        /// Representative concrete traces harvested during BFS for replay against real `Ctx`/`Spill`.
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

    /// Try to reclaim idle optional prefetch bytes in cursor mode when a required
    /// charge would otherwise exceed `mem_limit` or `pool_limit`.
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
        if state.eager_reserved > state.live_bytes {
            // Mirrors `reclaim_idle_prefetch_since`: return excess backing so
            // optional prefetch never strands behind `LIVE_SLACK`.
            state.eager_reserved = state.live_bytes.min(cfg.pool_limit);
        }
        true
    }

    /// Admit `bytes` of required RAM under `mem_limit` and `pool_limit`, updating
    /// `live_bytes`, `peak_bytes`, and `eager_reserved` atomically or returning `false`
    /// with zero state change (except if idle prefetch was reclaimed before still failing).
    fn try_admit_ram<const N: usize>(
        state: &mut LedgerState<N>,
        cfg: &ModelConfig,
        bytes: u64,
        allow_reclaim: bool,
        reclaimed_flag: &mut bool,
    ) -> bool {
        if bytes == 0 {
            return true;
        }
        for attempt in 0..2 {
            let next_live = match state.live_bytes.checked_add(bytes) {
                Some(v) => v,
                None => return false,
            };
            let local_ok = next_live <= cfg.mem_limit;
            let pool_ok = next_live <= cfg.pool_limit;
            if local_ok && pool_ok {
                // Grow grant reservation according to mode:
                // - Eager: monotonic high-water mark capped by pool_limit.
                // - Cursor: step ahead by `live_step` when pool allows, else exact.
                let next_eager = if next_live <= state.eager_reserved {
                    state.eager_reserved
                } else {
                    match state.mode {
                        LedgerMode::FastEager | LedgerMode::PromotedEager => next_live
                            .next_multiple_of(cfg.live_step.max(1))
                            .min(cfg.mem_limit)
                            .min(cfg.pool_limit)
                            .max(next_live),
                        LedgerMode::Cursor => {
                            let step = next_live.next_multiple_of(cfg.live_step.max(1));
                            if step <= cfg.pool_limit {
                                step
                            } else {
                                next_live
                            }
                        }
                    }
                };
                state.live_bytes = next_live;
                state.peak_bytes = state.peak_bytes.max(next_live);
                state.eager_reserved = next_eager;
                return true;
            }
            if attempt == 0 && allow_reclaim && try_reclaim_idle_prefetch(state, cfg) {
                *reclaimed_flag = true;
                continue;
            }
            if cfg.bug == InjectedBug::RefusedChargeOverBudgetPeak && !local_ok {
                state.peak_bytes = state.peak_bytes.max(next_live);
            }
            return false;
        }
        false
    }

    /// Release `bytes` of live RAM and shrink cursor grant reservation past `live_slack`.
    fn release_ram<const N: usize>(state: &mut LedgerState<N>, cfg: &ModelConfig, bytes: u64) {
        if bytes == 0 {
            return;
        }
        state.live_bytes = state
            .live_bytes
            .checked_sub(bytes)
            .expect("released RAM covered by live_bytes");
        if state.mode == LedgerMode::Cursor
            && state.eager_reserved.saturating_sub(state.live_bytes) > cfg.live_slack
        {
            let keep = state
                .live_bytes
                .next_multiple_of(cfg.live_step.max(1))
                .min(state.eager_reserved);
            state.eager_reserved = keep;
        }
    }

    /// Apply one enabled action to `prev`, returning the successor state, whether it
    /// was admitted or rejected, and whether idle prefetch reclamation fired.
    pub fn step<const N: usize>(
        prev: &LedgerState<N>,
        action: Action,
        cfg: &ModelConfig,
    ) -> (LedgerState<N>, StepOutcome, bool) {
        let mut next = prev.clone();
        let mut reclaimed = false;

        match action {
            Action::Reserve { op, bytes } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::Idle);
                if try_admit_ram(&mut next, cfg, bytes, true, &mut reclaimed) {
                    next.ops[op].status = OpStatus::Active;
                    next.ops[op].ram_bytes = bytes;
                    (next, StepOutcome::Admitted, reclaimed)
                } else {
                    (next, StepOutcome::Rejected, reclaimed)
                }
            }
            Action::Grow { op, delta } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::Active);
                if try_admit_ram(&mut next, cfg, delta, true, &mut reclaimed) {
                    next.ops[op].ram_bytes += delta;
                    (next, StepOutcome::Admitted, reclaimed)
                } else {
                    (next, StepOutcome::Rejected, reclaimed)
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
            Action::PromoteToLedger => {
                debug_assert_eq!(next.mode, LedgerMode::FastEager);
                // Hand-over preserves live, peak, and eager_reserved identically.
                next.mode = LedgerMode::PromotedEager;
                (next, StepOutcome::Admitted, false)
            }
            Action::EnterCursorMode => {
                debug_assert_eq!(next.mode, LedgerMode::PromotedEager);
                // Mirrors `QueryMemoryLedger::cursor_mode`: retire `eager - live` excess.
                next.eager_reserved = next.live_bytes;
                next.mode = LedgerMode::Cursor;
                (next, StepOutcome::Admitted, false)
            }
            Action::AdmitPrefetch { bytes } => {
                debug_assert_eq!(next.mode, LedgerMode::Cursor);
                debug_assert!(!next.prefetch_active);
                let need_extra = bytes.saturating_sub(next.prefetch_bytes);
                if need_extra == 0 {
                    next.prefetch_active = true;
                    (next, StepOutcome::Admitted, false)
                } else if try_admit_ram(&mut next, cfg, need_extra, false, &mut reclaimed) {
                    next.prefetch_bytes += need_extra;
                    next.prefetch_active = true;
                    (next, StepOutcome::Admitted, false)
                } else {
                    (next, StepOutcome::Rejected, false)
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
                release_ram(&mut next, cfg, bytes);
                if next.mode == LedgerMode::Cursor && next.eager_reserved > next.live_bytes {
                    next.eager_reserved = next.live_bytes;
                }
                (next, StepOutcome::Admitted, false)
            }
            Action::BeginSpill {
                op,
                staging_ram,
                disk_bytes,
            } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::Active);
                debug_assert!(next.ops[op].ram_bytes > 0 && disk_bytes > 0);
                let next_disk = next.disk_reserved.saturating_add(disk_bytes);
                if next_disk > cfg.spill_limit {
                    (next, StepOutcome::Rejected, false)
                } else if !try_admit_ram(&mut next, cfg, staging_ram, true, &mut reclaimed) {
                    (next, StepOutcome::Rejected, reclaimed)
                } else {
                    next.ops[op].status = OpStatus::SpillStaging;
                    next.ops[op].staging_ram = staging_ram;
                    next.ops[op].staged_disk = disk_bytes;
                    next.disk_reserved = next_disk;
                    next.disk_peak = next.disk_peak.max(next_disk);
                    (next, StepOutcome::Admitted, reclaimed)
                }
            }
            Action::CommitSpill { op } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::SpillStaging);
                let old_ram = next.ops[op].ram_bytes;
                let staging = next.ops[op].staging_ram;
                let disk = next.ops[op].staged_disk;
                next.ops[op].staged_disk = 0;
                next.ops[op].disk_bytes = disk;
                next.ops[op].staging_ram = 0;
                next.ops[op].status = OpStatus::Spilled;
                match cfg.bug {
                    InjectedBug::SpillCommitDoubleCharge => {
                        // Bug: releases staging RAM, forgets to release payload RAM.
                        release_ram(&mut next, cfg, staging);
                    }
                    InjectedBug::SpillCommitUnderChargeDrift => {
                        // Bug: drops payload RAM from OpState without releasing from live_bytes.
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
            Action::AbortSpillFault { op } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::SpillStaging);
                let staging = next.ops[op].staging_ram;
                let staged_disk = next.ops[op].staged_disk;
                next.ops[op].staging_ram = 0;
                next.ops[op].staged_disk = 0;
                next.ops[op].status = OpStatus::Active;
                next.disk_reserved = next
                    .disk_reserved
                    .checked_sub(staged_disk)
                    .expect("staged disk covered by disk_reserved");
                release_ram(&mut next, cfg, staging);
                (next, StepOutcome::Admitted, false)
            }
            Action::SpillReload { op, frame_ram } => {
                debug_assert_eq!(next.ops[op].status, OpStatus::Spilled);
                if try_admit_ram(&mut next, cfg, frame_ram, true, &mut reclaimed) {
                    next.ops[op].status = OpStatus::SpillReloading;
                    next.ops[op].ram_bytes = frame_ram;
                    (next, StepOutcome::Admitted, reclaimed)
                } else {
                    (next, StepOutcome::Rejected, reclaimed)
                }
            }
            Action::FinishSpill { op } => {
                debug_assert!(matches!(
                    next.ops[op].status,
                    OpStatus::Spilled | OpStatus::SpillReloading
                ));
                let ram = next.ops[op].ram_bytes;
                let disk = next.ops[op].disk_bytes;
                next.ops[op].ram_bytes = 0;
                next.ops[op].disk_bytes = 0;
                next.ops[op].status = OpStatus::Done;
                next.disk_reserved = next
                    .disk_reserved
                    .checked_sub(disk)
                    .expect("disk run covered by disk_reserved");
                release_ram(&mut next, cfg, ram);
                (next, StepOutcome::Admitted, false)
            }
            Action::CancelOp { op } => {
                next.cancelled = true;
                let ram = next.ops[op].total_ram();
                let disk = next.ops[op].total_disk();
                next.ops[op] = OpState {
                    status: OpStatus::Unwound,
                    ram_bytes: 0,
                    staging_ram: 0,
                    disk_bytes: 0,
                    staged_disk: 0,
                };
                next.disk_reserved = next
                    .disk_reserved
                    .checked_sub(disk)
                    .expect("cancelled op disk covered by disk_reserved");
                release_ram(&mut next, cfg, ram);
                (next, StepOutcome::Admitted, false)
            }
            Action::PanicUnwind { op } => {
                let ram = next.ops[op].total_ram();
                let disk = next.ops[op].total_disk();
                next.ops[op] = OpState {
                    status: OpStatus::Unwound,
                    ram_bytes: 0,
                    staging_ram: 0,
                    disk_bytes: 0,
                    staged_disk: 0,
                };
                next.disk_reserved = next
                    .disk_reserved
                    .checked_sub(disk)
                    .expect("panicked op disk covered by disk_reserved");
                if cfg.bug == InjectedBug::PanicUnwindLeak && ram > 0 {
                    release_ram(&mut next, cfg, ram - 1);
                } else {
                    release_ram(&mut next, cfg, ram);
                }
                // A panic unwinding a prefetch scope drops `PrefetchScratch`, unpinning it.
                next.prefetch_active = false;
                (next, StepOutcome::Admitted, false)
            }
            Action::CancelQuery => {
                next.cancelled = true;
                next.prefetch_active = false;
                let mut total_ram = next.prefetch_bytes;
                next.prefetch_bytes = 0;
                let mut total_disk = 0u64;
                for op in &mut next.ops {
                    total_ram += op.total_ram();
                    total_disk += op.total_disk();
                    if !op.is_terminal() {
                        *op = OpState {
                            status: OpStatus::Unwound,
                            ram_bytes: 0,
                            staging_ram: 0,
                            disk_bytes: 0,
                            staged_disk: 0,
                        };
                    }
                }
                next.disk_reserved = next
                    .disk_reserved
                    .checked_sub(total_disk)
                    .expect("query disk covered by disk_reserved");
                release_ram(&mut next, cfg, total_ram);
                if next.mode == LedgerMode::Cursor {
                    next.eager_reserved = next.live_bytes;
                }
                (next, StepOutcome::Admitted, false)
            }
        }
    }

    /// Check all state-level and transition-level memory-admission invariants.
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

        // I2: Disk spill reservation exact conservation.
        let expected_disk = next.sum_op_disk();
        if next.disk_reserved != expected_disk {
            return Err((
                "I2_DISK_CONSERVATION",
                format!(
                    "disk_reserved={} != sum_op_disk({}) after {action:?}",
                    next.disk_reserved, expected_disk
                ),
            ));
        }

        // I3: Hard ceilings (zero silent over-budget allocations).
        let effective_ram_ceiling = cfg.mem_limit.min(cfg.pool_limit);
        if next.live_bytes > effective_ram_ceiling {
            return Err((
                "I3_LIVE_CEILING",
                format!(
                    "live_bytes={} exceeded ceiling={} (mem_limit={}, pool_limit={}) after {action:?}",
                    next.live_bytes, effective_ram_ceiling, cfg.mem_limit, cfg.pool_limit
                ),
            ));
        }
        if next.peak_bytes > effective_ram_ceiling {
            return Err((
                "I3_PEAK_CEILING",
                format!(
                    "peak_bytes={} exceeded ceiling={} after {action:?}",
                    next.peak_bytes, effective_ram_ceiling
                ),
            ));
        }
        if next.disk_reserved > cfg.spill_limit || next.disk_peak > cfg.spill_limit {
            return Err((
                "I3_DISK_CEILING",
                format!(
                    "disk_reserved={}/disk_peak={} exceeded spill_limit={} after {action:?}",
                    next.disk_reserved, next.disk_peak, cfg.spill_limit
                ),
            ));
        }

        // I4: Peak monotonicity and zero phantom mutation on rejected admissions.
        if next.peak_bytes < prev.peak_bytes {
            return Err((
                "I4_PEAK_MONOTONIC",
                format!(
                    "peak_bytes regressed from {} to {} after {action:?}",
                    prev.peak_bytes, next.peak_bytes
                ),
            ));
        }
        if next.peak_bytes < next.live_bytes {
            return Err((
                "I4_PEAK_GE_LIVE",
                format!(
                    "peak_bytes={} < live_bytes={} after {action:?}",
                    next.peak_bytes, next.live_bytes
                ),
            ));
        }
        if outcome == StepOutcome::Rejected {
            if next.peak_bytes != prev.peak_bytes {
                return Err((
                    "I4_REJECTED_PEAK_MUTATION",
                    format!(
                        "rejected {action:?} mutated peak_bytes {} -> {}",
                        prev.peak_bytes, next.peak_bytes
                    ),
                ));
            }
            if !reclaimed && next.live_bytes != prev.live_bytes {
                return Err((
                    "I4_REJECTED_LIVE_MUTATION",
                    format!(
                        "rejected {action:?} mutated live_bytes {} -> {}",
                        prev.live_bytes, next.live_bytes
                    ),
                ));
            }
            if next.ops != prev.ops || next.disk_reserved != prev.disk_reserved {
                return Err((
                    "I4_REJECTED_OP_MUTATION",
                    format!("rejected {action:?} mutated operator or disk state"),
                ));
            }
        }

        // I5: Grant reservation always covers live bytes and never exceeds pool ceiling.
        if next.eager_reserved < next.live_bytes {
            return Err((
                "I5_GRANT_UNDERFLOW",
                format!(
                    "eager_reserved={} < live_bytes={} after {action:?}",
                    next.eager_reserved, next.live_bytes
                ),
            ));
        }
        if next.eager_reserved > cfg.pool_limit {
            return Err((
                "I5_GRANT_CEILING",
                format!(
                    "eager_reserved={} > pool_limit={} after {action:?}",
                    next.eager_reserved, cfg.pool_limit
                ),
            ));
        }

        // I6: Spill transition atomicity (no double-charging, no under-charging).
        for (idx, op) in next.ops.iter().enumerate() {
            match op.status {
                OpStatus::SpillStaging => {
                    if op.ram_bytes == 0 || op.staged_disk == 0 || op.disk_bytes != 0 {
                        return Err((
                            "I6_SPILL_STAGING_SHAPE",
                            format!("op[{idx}] invalid SpillStaging state: {op:?}"),
                        ));
                    }
                }
                OpStatus::Spilled => {
                    if op.ram_bytes != 0
                        || op.staging_ram != 0
                        || op.staged_disk != 0
                        || op.disk_bytes == 0
                    {
                        return Err((
                            "I6_SPILLED_RAM_DOUBLE_CHARGE",
                            format!("op[{idx}] in Spilled state retained RAM or lost disk: {op:?}"),
                        ));
                    }
                }
                OpStatus::SpillReloading => {
                    if op.staging_ram != 0 || op.staged_disk != 0 || op.disk_bytes == 0 {
                        return Err((
                            "I6_SPILL_RELOAD_SHAPE",
                            format!("op[{idx}] invalid SpillReloading state: {op:?}"),
                        ));
                    }
                }
                OpStatus::Done | OpStatus::Unwound | OpStatus::Idle => {
                    if op.total_ram() != 0 || op.total_disk() != 0 {
                        return Err((
                            "I8_TERMINAL_OP_LEAK",
                            format!("terminal op[{idx}] retained resources: {op:?}"),
                        ));
                    }
                }
                OpStatus::Active => {
                    if op.staging_ram != 0 || op.staged_disk != 0 || op.disk_bytes != 0 {
                        return Err((
                            "I6_ACTIVE_STALE_SPILL",
                            format!("active op[{idx}] retained stale spill resources: {op:?}"),
                        ));
                    }
                }
            }
        }
        if let Action::CommitSpill { op } = action {
            let before = prev.ops[op];
            let after = next.ops[op];
            let expected_ram_drop = before.ram_bytes + before.staging_ram;
            let actual_ram_drop = prev.live_bytes.saturating_sub(next.live_bytes);
            if actual_ram_drop != expected_ram_drop || after.disk_bytes != before.staged_disk {
                return Err((
                    "I6_SPILL_COMMIT_ATOMICITY",
                    format!(
                        "CommitSpill(op={op}) ram_drop={actual_ram_drop} expected={expected_ram_drop}, disk={} expected={}",
                        after.disk_bytes, before.staged_disk
                    ),
                ));
            }
        }
        if let Action::AbortSpillFault { op } = action {
            let before = prev.ops[op];
            let after = next.ops[op];
            if after.ram_bytes != before.ram_bytes
                || prev.live_bytes.saturating_sub(next.live_bytes) != before.staging_ram
                || prev.disk_reserved.saturating_sub(next.disk_reserved) != before.staged_disk
            {
                return Err((
                    "I6_SPILL_ABORT_ATOMICITY",
                    format!("AbortSpillFault(op={op}) leaked staging RAM or disk"),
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

        // I8: Terminal query state releases 100% of live bytes and disk reservations.
        if next.all_ops_terminal()
            && next.prefetch_bytes == 0
            && (next.live_bytes != 0 || next.disk_reserved != 0)
        {
            return Err((
                "I8_TERMINAL_QUERY_LEAK",
                format!(
                    "all operators terminal with live_bytes={}, disk_reserved={}",
                    next.live_bytes, next.disk_reserved
                ),
            ));
        }

        Ok(())
    }

    /// Enumerate all enabled actions from `state` (chosen to hit boundary conditions:
    /// sub-ceiling, exact-ceiling, over-ceiling, half-shrink, spill staging, faults,
    /// promotion, cursor mode, prefetch pin/reclaim, cancellation, and panic unwind).
    fn enabled_actions<const N: usize>(state: &LedgerState<N>, cfg: &ModelConfig) -> Vec<Action> {
        let mut out = Vec::new();
        let mem = cfg.mem_limit;

        // Ledger mode transitions.
        if state.mode == LedgerMode::FastEager {
            out.push(Action::PromoteToLedger);
        }
        if state.mode == LedgerMode::PromotedEager {
            out.push(Action::EnterCursorMode);
        }

        // Optional cursor prefetch transitions.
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

        // Per-operator transitions.
        for op in 0..N {
            let s = state.ops[op];
            match s.status {
                OpStatus::Idle => {
                    // Representative allocation sizes: small (2), half-limit, and boundary+1.
                    out.push(Action::Reserve { op, bytes: 2 });
                    let medium = (mem / 2).max(3);
                    if medium != 2 {
                        out.push(Action::Reserve { op, bytes: medium });
                    }
                    // Intentional over-ceiling probe to verify refusal atomicity.
                    out.push(Action::Reserve { op, bytes: mem + 1 });
                }
                OpStatus::Active => {
                    out.push(Action::Grow { op, delta: 2 });
                    out.push(Action::Grow { op, delta: 3 });
                    if s.ram_bytes > 1 {
                        out.push(Action::Shrink {
                            op,
                            delta: s.ram_bytes / 2,
                        });
                    }
                    out.push(Action::Release { op });
                    // Spill handoff: staging RAM (1 or 2) + disk extent (ram_bytes or oversized).
                    out.push(Action::BeginSpill {
                        op,
                        staging_ram: 1,
                        disk_bytes: s.ram_bytes,
                    });
                    out.push(Action::BeginSpill {
                        op,
                        staging_ram: 2,
                        disk_bytes: cfg.spill_limit + 1,
                    });
                    out.push(Action::CancelOp { op });
                    out.push(Action::PanicUnwind { op });
                }
                OpStatus::SpillStaging => {
                    out.push(Action::CommitSpill { op });
                    out.push(Action::AbortSpillFault { op });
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

        // Whole-query cancellation whenever anything is active or prefetch is held.
        if !state.all_ops_terminal() || state.prefetch_bytes > 0 {
            out.push(Action::CancelQuery);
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

    /// Run bounded breadth-first state-space exploration, verifying every invariant
    /// across all reachable states and transitions up to `(max_depth, max_states)`.
    pub fn explore_bfs<const N: usize>(cfg: &ModelConfig) -> Result<BfsReport, Counterexample<N>> {
        let initial = LedgerState::<N>::initial();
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

        while let Some(idx) = queue.pop_front() {
            let depth = nodes[idx].depth;
            report.max_depth_reached = report.max_depth_reached.max(depth);
            let cur = nodes[idx].state.clone();

            if cur.all_ops_terminal() && cur.prefetch_bytes == 0 {
                report.terminal_zero_states += 1;
            }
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
                    return Err(Counterexample {
                        invariant: inv,
                        detail,
                        trace,
                        final_state: next,
                    });
                }

                if outcome == StepOutcome::Rejected {
                    report.rejections_verified += 1;
                    if cur.mode != LedgerMode::Cursor && matches!(action, Action::Grow { .. }) {
                        record_witness(
                            &mut report,
                            &nodes,
                            "grow_rejected_at_ceiling",
                            idx,
                            action,
                        );
                    }
                }
                if reclaimed {
                    report.prefetch_reclaims_verified += 1;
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
                    }
                    Action::CommitSpill { .. } if outcome == StepOutcome::Admitted => {
                        report.spill_commits_verified += 1;
                        if cur.mode != LedgerMode::Cursor {
                            record_witness(
                                &mut report,
                                &nodes,
                                "spill_commit_handoff",
                                idx,
                                action,
                            );
                        }
                    }
                    Action::AbortSpillFault { .. } if outcome == StepOutcome::Admitted => {
                        report.spill_fault_aborts_verified += 1;
                        if cur.mode != LedgerMode::Cursor {
                            record_witness(&mut report, &nodes, "spill_fault_abort", idx, action);
                        }
                    }
                    Action::FinishSpill { .. } if outcome == StepOutcome::Admitted => {
                        if cur.mode != LedgerMode::Cursor {
                            record_witness(
                                &mut report,
                                &nodes,
                                "spill_finish_lifecycle",
                                idx,
                                action,
                            );
                        }
                    }
                    Action::CancelOp { .. } | Action::CancelQuery => {
                        report.cancellations_verified += 1;
                        if cur.mode != LedgerMode::Cursor && cur.disk_reserved > 0 {
                            record_witness(
                                &mut report,
                                &nodes,
                                "cancel_with_active_spill",
                                idx,
                                action,
                            );
                        }
                    }
                    Action::PanicUnwind { .. } => {
                        report.panic_unwinds_verified += 1;
                        if cur.mode != LedgerMode::Cursor && cur.disk_reserved > 0 {
                            record_witness(
                                &mut report,
                                &nodes,
                                "panic_unwind_with_active_spill",
                                idx,
                                action,
                            );
                        }
                    }
                    _ => {}
                }

                if !seen.contains_key(&next) && nodes.len() < cfg.max_states {
                    let next_idx = nodes.len();
                    seen.insert(next.clone(), next_idx);
                    nodes.push(Node {
                        state: next,
                        parent: Some((idx, action)),
                        depth: depth + 1,
                    });
                    report.states_explored += 1;
                    queue.push_back(next_idx);
                }
            }
        }

        Ok(report)
    }
}

#[test]
fn bfs_model_check_full_lifecycle_two_operators() {
    let cfg = model::ModelConfig {
        mem_limit: 8,
        pool_limit: 8,
        spill_limit: 8,
        live_step: 2,
        live_slack: 2,
        max_depth: 7,
        max_states: 25_000,
        bug: model::InjectedBug::None,
    };
    let report = model::explore_bfs::<2>(&cfg).unwrap_or_else(|ce| {
        panic!(
            "BFS counterexample for {}: {}\ntrace: {:?}\nfinal: {:?}",
            ce.invariant, ce.detail, ce.trace, ce.final_state
        )
    });
    eprintln!("BFS 2-op full lifecycle: {report:?}");
    assert!(report.states_explored >= 1_000, "{report:?}");
    assert!(report.transitions_checked >= 10_000, "{report:?}");
    assert!(report.rejections_verified > 0, "{report:?}");
    assert!(report.promotions_verified > 0, "{report:?}");
    assert!(report.cursor_transitions_verified > 0, "{report:?}");
    assert!(report.prefetch_reclaims_verified > 0, "{report:?}");
    assert!(report.spill_commits_verified > 0, "{report:?}");
    assert!(report.spill_fault_aborts_verified > 0, "{report:?}");
    assert!(report.cancellations_verified > 0, "{report:?}");
    assert!(report.panic_unwinds_verified > 0, "{report:?}");
    assert!(report.terminal_zero_states > 0, "{report:?}");
}

#[test]
fn bfs_model_check_tight_pool_below_mem_limit() {
    let cfg = model::ModelConfig {
        mem_limit: 8,
        pool_limit: 5,
        spill_limit: 6,
        live_step: 2,
        live_slack: 2,
        max_depth: 7,
        max_states: 15_000,
        bug: model::InjectedBug::None,
    };
    let report = model::explore_bfs::<2>(&cfg).unwrap_or_else(|ce| {
        panic!(
            "BFS tight-pool counterexample for {}: {}\ntrace: {:?}",
            ce.invariant, ce.detail, ce.trace
        )
    });
    eprintln!("BFS tight pool (pool=5 < mem=8): {report:?}");
    assert!(report.states_explored >= 500, "{report:?}");
    assert!(report.rejections_verified > 0, "{report:?}");
    assert!(report.spill_commits_verified > 0, "{report:?}");
    assert!(report.prefetch_reclaims_verified > 0, "{report:?}");
}

#[test]
fn bfs_model_check_three_operator_contention() {
    let cfg = model::ModelConfig {
        mem_limit: 6,
        pool_limit: 6,
        spill_limit: 6,
        live_step: 2,
        live_slack: 2,
        max_depth: 5,
        max_states: 20_000,
        bug: model::InjectedBug::None,
    };
    let report = model::explore_bfs::<3>(&cfg).unwrap_or_else(|ce| {
        panic!(
            "BFS 3-op counterexample for {}: {}\ntrace: {:?}",
            ce.invariant, ce.detail, ce.trace
        )
    });
    eprintln!("BFS 3-op contention: {report:?}");
    assert!(report.states_explored >= 1_000, "{report:?}");
    assert!(report.spill_commits_verified > 0, "{report:?}");
    assert!(report.cancellations_verified > 0, "{report:?}");
    assert!(report.panic_unwinds_verified > 0, "{report:?}");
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
        (model::InjectedBug::PanicUnwindLeak, "I1_LIVE_CONSERVATION"),
        (
            model::InjectedBug::RefusedChargeOverBudgetPeak,
            "I3_PEAK_CEILING",
        ),
    ];
    for (bug, expected_invariant) in cases {
        let cfg = model::ModelConfig {
            mem_limit: 6,
            pool_limit: 6,
            spill_limit: 6,
            live_step: 2,
            live_slack: 2,
            max_depth: 6,
            max_states: 10_000,
            bug,
        };
        let err = model::explore_bfs::<2>(&cfg)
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
// Section 2: Concrete Trace Replay against Real Ctx / Charge / Pool / Spill
// ============================================================================

/// Read exact `live_bytes` from a `Ctx` whose `mem_limit` and charges are multiples
/// of 8 bytes (via `Ctx::rows_within_budget(1)` where `table_bytes(1, 1) == 8`).
fn exact_ctx_live_bytes(ctx: &Ctx) -> u64 {
    debug_assert_eq!(ctx.mem_limit % 8, 0);
    let remaining_rows = ctx.rows_within_budget(1) as u64;
    ctx.mem_limit.saturating_sub(remaining_rows * 8)
}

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

/// Names of non-marker files left in spill process directories.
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

/// Replay a sequence of concrete `Ctx` + `Charge` + `PoolGrant` + `ParentHandle` +
/// `SpillWriter`/`SpillRun` operations covering fast-path admission, over-budget
/// rejection, promotion to `QueryMemoryLedger`, nested child accounting, spill handoff,
/// spill fault abort, and panic/unwind cleanup.
#[test]
fn concrete_ledger_trace_replay_promotion_spill_and_panic_unwind() {
    const UNIT: u64 = 4096;
    const MEM_LIMIT: u64 = 8 * UNIT; // 32 KiB
    const POOL_CAP: u64 = 16 << 20;

    let store = Store::in_memory(StoreOptions::default());
    let pool = QueryPool::new(POOL_CAP);
    let grant = Arc::new(pool.empty_grant());
    let tmp = tempfile::tempdir().unwrap();
    let spill = open_spill(tmp.path(), 64 << 20, false);

    let mut ctx = Ctx::new(store.snapshot());
    ctx.set_grant(Some(grant.clone()));
    ctx.mem_limit = MEM_LIMIT;

    // 1. Fast-path reserve + grow + boundary rejection.
    let c1 = ctx.charge(3 * UNIT).unwrap();
    assert_eq!(exact_ctx_live_bytes(&ctx), 3 * UNIT);
    assert_eq!(ctx.mem_peak(), 3 * UNIT);

    let c2 = ctx.charge(2 * UNIT).unwrap();
    assert_eq!(exact_ctx_live_bytes(&ctx), 5 * UNIT);
    assert_eq!(ctx.mem_peak(), 5 * UNIT);

    // Over-budget grow must be refused atomically without changing live or peak.
    let err = c2.add(4 * UNIT).unwrap_err();
    assert!(
        matches!(err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Memory),
        "{err:?}"
    );
    assert_eq!(exact_ctx_live_bytes(&ctx), 5 * UNIT);
    assert_eq!(ctx.mem_peak(), 5 * UNIT);

    // 2. Promote fast account -> QueryMemoryLedger via `memory_parent()` while c1 & c2 live.
    let parent_handle = ctx.memory_parent().unwrap();
    assert_eq!(exact_ctx_live_bytes(&ctx), 5 * UNIT);
    assert_eq!(ctx.mem_peak(), 5 * UNIT);

    // Nested child context shares the outer query's live total & ceiling.
    let mut child = Ctx::new(store.snapshot());
    child.set_grant(Some(grant.clone()));
    child.mem_limit = MEM_LIMIT;
    child.set_memory_parent(parent_handle).unwrap();

    let child_charge = child.charge(2 * UNIT).unwrap();
    assert_eq!(exact_ctx_live_bytes(&ctx), 7 * UNIT);
    assert_eq!(ctx.mem_peak(), 7 * UNIT);

    // Child over-budget attempt fails cleanly without leaking or bumping peak past ceiling.
    let child_err = child_charge.add(2 * UNIT).unwrap_err();
    assert!(
        matches!(child_err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Memory),
        "{child_err:?}"
    );
    assert_eq!(exact_ctx_live_bytes(&ctx), 7 * UNIT);
    assert_eq!(ctx.mem_peak(), 7 * UNIT);

    // Drop child charge: child's own live bytes drop to 0, while eager child accounting
    // retains its admitted high-water mark on the parent until `child` drops (X14 stage 4).
    drop(child_charge);
    assert_eq!(exact_ctx_live_bytes(&child), 0);
    assert_eq!(exact_ctx_live_bytes(&ctx), 7 * UNIT);
    drop(child);
    assert_eq!(exact_ctx_live_bytes(&ctx), 5 * UNIT);

    // 3. Concrete RAM-to-disk spill handoff (staging -> commit -> reload -> finish)
    //    and mid-handoff fault abort.
    let qspill = Arc::new(spill.query(None));
    let ids: Vec<Id> = (0..128).map(|i| Id::from_i64(i).unwrap()).collect();

    // 3a. Fault abort mid-handoff: staging charge + writer drop cleanly, c1 stays intact.
    spill.inject_fault(Fault::Write, 1);
    {
        let _staging = ctx.charge(UNIT).unwrap();
        assert_eq!(exact_ctx_live_bytes(&ctx), 6 * UNIT);
        let mut writer = qspill.create(SpillKind::SortRun, 1).unwrap();
        let write_err = writer.write(&[ids.as_slice()], ids.len()).unwrap_err();
        assert!(
            matches!(write_err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Spill),
            "{write_err:?}"
        );
        // Drop writer & _staging on abort path.
    }
    assert_eq!(exact_ctx_live_bytes(&ctx), 5 * UNIT);
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(spill_leftovers(tmp.path()).is_empty());

    // 3b. Successful spill commit: stage -> write -> finish -> release c1 + staging.
    let run = {
        let staging = ctx.charge(UNIT).unwrap();
        assert_eq!(exact_ctx_live_bytes(&ctx), 6 * UNIT);
        let mut writer = qspill.create(SpillKind::SortRun, 1).unwrap();
        writer.write(&[ids.as_slice()], ids.len()).unwrap();
        let run = Arc::new(writer.finish().unwrap());
        // Trade RAM payload + staging for committed disk run atomically.
        drop(staging);
        drop(c1);
        run
    };
    assert_eq!(exact_ctx_live_bytes(&ctx), 2 * UNIT); // only c2 remains
    assert!(spill.reserved_bytes() > 0);
    assert_eq!(run.rows(), ids.len() as u64);

    // 3c. Reload frame from disk, then drop run -> disk & frame RAM both return to 0.
    {
        let _frame_charge = ctx.charge(UNIT).unwrap();
        assert_eq!(exact_ctx_live_bytes(&ctx), 3 * UNIT);
        let mut reader = run.reader().unwrap();
        let (cols, len) = reader.next_frame().unwrap().unwrap();
        assert_eq!(len, ids.len());
        assert_eq!(cols[0], ids);
    }
    drop(run);
    drop(qspill);
    assert_eq!(exact_ctx_live_bytes(&ctx), 2 * UNIT);
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(spill_leftovers(tmp.path()).is_empty());

    // 4. Panic unwind while holding multiple live charges & an active spill writer.
    let panic_result = catch_unwind(AssertUnwindSafe(|| {
        let _p1 = ctx.charge(2 * UNIT).unwrap();
        let _p2 = ctx.charge(UNIT).unwrap();
        assert_eq!(exact_ctx_live_bytes(&ctx), 5 * UNIT);
        let qs = Arc::new(spill.query(None));
        let mut writer = qs.create(SpillKind::JoinPartition, 1).unwrap();
        writer.write(&[ids.as_slice()], ids.len()).unwrap();
        panic!("injected mid-operator panic");
    }));
    assert!(panic_result.is_err());
    // Both panicked charges and the open SpillWriter must be 100% released.
    assert_eq!(exact_ctx_live_bytes(&ctx), 2 * UNIT);
    assert!(ctx.mem_peak() <= MEM_LIMIT);
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(spill_leftovers(tmp.path()).is_empty());

    // 5. Final drop releases 100% of live bytes, grant usage, and pool grants.
    drop(c2);
    assert_eq!(exact_ctx_live_bytes(&ctx), 0);
    drop(ctx);
    assert_eq!(grant.used(), 0);
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

/// Multi-threaded concurrent charge/grow/drop racing `FastMemory` -> `QueryMemoryLedger`
/// promotion under a tight `mem_limit`, verifying zero drift, zero over-budget peaks,
/// and 100% release on completion.
#[test]
fn concrete_concurrent_charges_under_tight_ceiling_and_promotion() {
    const UNIT: u64 = 1024;
    const MEM_LIMIT: u64 = 64 * UNIT;

    let store = Store::in_memory(StoreOptions::default());
    let pool = QueryPool::new(16 << 20);
    let grant = Arc::new(pool.empty_grant());

    let mut ctx = Ctx::new(store.snapshot());
    ctx.set_grant(Some(grant.clone()));
    ctx.mem_limit = MEM_LIMIT;
    let ctx = Arc::new(ctx);

    let barrier = Arc::new(std::sync::Barrier::new(5));
    let admitted_count = Arc::new(AtomicU64::new(0));
    let refused_count = Arc::new(AtomicU64::new(0));

    let threads: Vec<_> = (0..4)
        .map(|tid| {
            let ctx = ctx.clone();
            let barrier = barrier.clone();
            let admitted = admitted_count.clone();
            let refused = refused_count.clone();
            std::thread::spawn(move || {
                barrier.wait();
                for step in 0..400u64 {
                    let req = (1 + ((step + tid * 7) % 24)) * UNIT;
                    match ctx.charge(req) {
                        Ok(c) => {
                            admitted.fetch_add(1, Ordering::Relaxed);
                            let live = exact_ctx_live_bytes(&ctx);
                            assert!(live <= MEM_LIMIT, "live={live} > limit={MEM_LIMIT}");
                            let grow = (1 + ((step * 3 + tid) % 16)) * UNIT;
                            if c.add(grow).is_err() {
                                refused.fetch_add(1, Ordering::Relaxed);
                            }
                            let live_after = exact_ctx_live_bytes(&ctx);
                            assert!(
                                live_after <= MEM_LIMIT,
                                "live_after={live_after} > limit={MEM_LIMIT}"
                            );
                            drop(c);
                        }
                        Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory => {
                            refused.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(other) => panic!("unexpected error: {other:?}"),
                    }
                }
            })
        })
        .collect();

    barrier.wait();
    // Promote `FastMemory` -> `QueryMemoryLedger` mid-flight while 4 threads contend.
    let _parent = ctx.memory_parent().unwrap();
    for handle in threads {
        handle.join().unwrap();
    }

    assert!(admitted_count.load(Ordering::Relaxed) > 0);
    assert!(refused_count.load(Ordering::Relaxed) > 0);
    assert_eq!(exact_ctx_live_bytes(&ctx), 0);
    assert!(ctx.mem_peak() <= MEM_LIMIT, "peak={}", ctx.mem_peak());
    drop(_parent);
    drop(ctx);
    assert_eq!(grant.used(), 0);
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

/// Harvest witness traces directly from the bounded BFS model checker and replay every
/// action step-by-step against the real `Ctx`, `Charge`, `QueryPool`, `PoolGrant`, and
/// `Spill` implementations, checking exact lockstep equality of `live_bytes`, `peak_bytes`,
/// and disk reservation presence at every step and 100% cleanup at trace end.
#[test]
fn bfs_harvest_and_replay_witness_traces_against_real_ctx_and_spill() {
    use model::{Action, InjectedBug, LedgerState, ModelConfig, StepOutcome};
    use sparkles_core::sparql::ctx::Charge;
    use sparkles_core::spill::{SpillRun, SpillWriter};

    const UNIT: u64 = 4096;
    let cfg = ModelConfig {
        mem_limit: 8,
        pool_limit: 8,
        spill_limit: 8,
        live_step: 2,
        live_slack: 2,
        max_depth: 6,
        max_states: 15_000,
        bug: InjectedBug::None,
    };
    let report = model::explore_bfs::<2>(&cfg).unwrap();
    assert!(
        report.witness_traces.len() >= 6,
        "expected >= 6 witness traces, got {:?}",
        report
            .witness_traces
            .iter()
            .map(|(t, _)| *t)
            .collect::<Vec<_>>()
    );

    let store = Store::in_memory(StoreOptions::default());
    let sample_ids: Vec<Id> = (0..64).map(|i| Id::from_i64(i).unwrap()).collect();

    for (tag, trace) in &report.witness_traces {
        let pool = QueryPool::new(16 << 20);
        let grant = Arc::new(pool.empty_grant());
        let tmp = tempfile::tempdir().unwrap();
        let spill = open_spill(tmp.path(), 64 << 20, false);
        let qspill = Arc::new(spill.query(None));

        let mut ctx = Ctx::new(store.snapshot());
        ctx.set_grant(Some(grant.clone()));
        ctx.mem_limit = cfg.mem_limit * UNIT;

        struct ConcreteOp<'a> {
            ram: Option<Charge<'a>>,
            staging: Option<Charge<'a>>,
            writer: Option<SpillWriter>,
            run: Option<Arc<SpillRun>>,
        }

        let mut ops: [ConcreteOp<'_>; 2] = [
            ConcreteOp {
                ram: None,
                staging: None,
                writer: None,
                run: None,
            },
            ConcreteOp {
                ram: None,
                staging: None,
                writer: None,
                run: None,
            },
        ];
        let mut parent_handles = Vec::new();
        let mut model_state = LedgerState::<2>::initial();

        for &action in trace {
            let (next_model, expected_outcome, _) = model::step(&model_state, action, &cfg);
            match action {
                Action::Reserve { op, bytes } => {
                    let res = ctx.charge(bytes * UNIT);
                    match expected_outcome {
                        StepOutcome::Admitted => ops[op].ram = Some(res.unwrap()),
                        StepOutcome::Rejected => assert!(
                            matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                            "{tag}: expected memory refusal on Reserve"
                        ),
                    }
                }
                Action::Grow { op, delta } => {
                    let res = ops[op].ram.as_ref().unwrap().add(delta * UNIT);
                    match expected_outcome {
                        StepOutcome::Admitted => res.unwrap(),
                        StepOutcome::Rejected => assert!(
                            matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                            "{tag}: expected memory refusal on Grow"
                        ),
                    }
                }
                Action::Shrink { op, delta } => {
                    // Simulate shrink via exact replacement charge on the real `Ctx`
                    // (since `Charge::resize` is `pub(crate)`): drop old and acquire shrunk.
                    let cur_units = model_state.ops[op].ram_bytes;
                    let new_units = cur_units - delta;
                    ops[op].ram = None;
                    ops[op].ram = Some(ctx.charge(new_units * UNIT).unwrap());
                }
                Action::Release { op } => {
                    ops[op].ram = None;
                }
                Action::PromoteToLedger => {
                    parent_handles.push(ctx.memory_parent().unwrap());
                }
                Action::BeginSpill {
                    op,
                    staging_ram,
                    disk_bytes,
                } => {
                    if disk_bytes > cfg.spill_limit {
                        // Oversized disk reservation is refused before mutating state.
                        assert_eq!(expected_outcome, StepOutcome::Rejected);
                    } else {
                        let res = ctx.charge(staging_ram * UNIT);
                        match expected_outcome {
                            StepOutcome::Admitted => {
                                ops[op].staging = Some(res.unwrap());
                                let mut w = qspill.create(SpillKind::SortRun, 1).unwrap();
                                w.write(&[sample_ids.as_slice()], sample_ids.len()).unwrap();
                                ops[op].writer = Some(w);
                            }
                            StepOutcome::Rejected => assert!(
                                matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                                "{tag}: expected memory refusal on BeginSpill"
                            ),
                        }
                    }
                }
                Action::CommitSpill { op } => {
                    let run = Arc::new(ops[op].writer.take().unwrap().finish().unwrap());
                    ops[op].run = Some(run);
                    ops[op].staging = None;
                    ops[op].ram = None;
                }
                Action::AbortSpillFault { op } => {
                    ops[op].writer = None;
                    ops[op].staging = None;
                }
                Action::SpillReload { op, frame_ram } => {
                    let res = ctx.charge(frame_ram * UNIT);
                    match expected_outcome {
                        StepOutcome::Admitted => {
                            ops[op].ram = Some(res.unwrap());
                            let mut reader = ops[op].run.as_ref().unwrap().reader().unwrap();
                            let (_, len) = reader.next_frame().unwrap().unwrap();
                            assert_eq!(len, sample_ids.len());
                        }
                        StepOutcome::Rejected => assert!(
                            matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                            "{tag}: expected memory refusal on SpillReload"
                        ),
                    }
                }
                Action::FinishSpill { op } => {
                    ops[op].ram = None;
                    ops[op].run = None;
                }
                Action::CancelOp { op } => {
                    ops[op].ram = None;
                    ops[op].staging = None;
                    ops[op].writer = None;
                    ops[op].run = None;
                }
                Action::PanicUnwind { op } => {
                    let slot = &mut ops[op];
                    let ram = slot.ram.take();
                    let staging = slot.staging.take();
                    let writer = slot.writer.take();
                    let run = slot.run.take();
                    let unwound = catch_unwind(AssertUnwindSafe(move || {
                        let _guards = (ram, staging, writer, run);
                        panic!("replay panic unwind for {tag}");
                    }));
                    assert!(unwound.is_err());
                }
                Action::CancelQuery => {
                    for slot in &mut ops {
                        slot.ram = None;
                        slot.staging = None;
                        slot.writer = None;
                        slot.run = None;
                    }
                }
                Action::EnterCursorMode
                | Action::AdmitPrefetch { .. }
                | Action::EndPrefetch
                | Action::ReleaseDecodeEnvelope => {
                    unreachable!("witness filter only harvests non-cursor traces")
                }
            }

            // Lockstep invariant verification between BFS model and real `Ctx`/`Spill`!
            assert_eq!(
                exact_ctx_live_bytes(&ctx),
                next_model.live_bytes * UNIT,
                "{tag}: live_bytes mismatch after {action:?}"
            );
            assert_eq!(
                ctx.mem_peak(),
                next_model.peak_bytes * UNIT,
                "{tag}: peak_bytes mismatch after {action:?}"
            );
            assert!(
                ctx.mem_peak() <= ctx.mem_limit,
                "{tag}: peak exceeded mem_limit after {action:?}"
            );
            assert_eq!(
                spill.reserved_bytes() > 0,
                next_model.disk_reserved > 0,
                "{tag}: spill disk presence mismatch after {action:?}"
            );

            model_state = next_model;
        }

        // Teardown all remaining resources and assert 100% release.
        drop(ops);
        drop(parent_handles);
        assert_eq!(
            exact_ctx_live_bytes(&ctx),
            0,
            "{tag}: live leak at teardown"
        );
        drop(ctx);
        drop(qspill);
        assert_eq!(grant.used(), 0, "{tag}: grant leak at teardown");
        drop(grant);
        assert_eq!(pool.granted(), 0, "{tag}: pool leak at teardown");
        assert_eq!(spill.reserved_bytes(), 0, "{tag}: spill leak at teardown");
        assert!(
            spill_leftovers(tmp.path()).is_empty(),
            "{tag}: spill leftovers"
        );
    }
}

// ============================================================================
// Section 3: Concrete Store/SPARQL Tight-Budget & Fault-Injection Suite
// ============================================================================

/// Build a deterministic synthetic RDF store large enough that `ORDER BY`, `GROUP BY`,
/// `DISTINCT`, and `JOIN` exceed a 1 MiB budget without spill, while completing quickly.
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

fn plan_counter(plan_json: &str, name: &str) -> Option<u64> {
    let needle = format!("\"{name}\":");
    let at = plan_json.find(&needle)? + needle.len();
    plan_json[at..]
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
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
    plan: String,
    peak: u64,
}

/// Run a strict cursor query, monitoring `meter.live_bytes()` and monotonic `mem_peak_bytes`
/// on every batch pull, and asserting zero leaked operator charges on cursor drop and
/// `grant.used() == 0`, `pool.granted() == 0`, and `spill.reserved_bytes() == 0` once the
/// query context drops.
///
/// When `allows_ctx_value_cache` is `false`, `meter.live_bytes()` must drop to `0`
/// immediately upon `drop(cursor)`. When `true` (queries whose `ORDER BY` decodes
/// dictionary IRIs/strings into `Ctx::values`), `meter.live_bytes()` may retain only the
/// `Ctx`-scoped `ValueCache` (`<= mem_limit / 8`) while `meter` keeps `Arc<Ctx>` alive,
/// and `grant.used()` + `pool.granted()` must drop to `0` when `meter` drops.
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

    let mut cursor = select_cursor(store.snapshot(), q, &opts, &cursor_opts)?;
    drop(opts);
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
                "mem_peak_bytes={} exceeded mem_limit={mem_limit} for {q}",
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
        stats.mem_peak_bytes <= mem_limit,
        "final mem_peak_bytes={} exceeded mem_limit={mem_limit} for {q}",
        stats.mem_peak_bytes
    );
    assert!(
        stats.mem_peak_bytes >= prev_peak,
        "final mem_peak_bytes regressed {} -> {} for {q}",
        prev_peak,
        stats.mem_peak_bytes
    );

    let plan = cursor.plan_json().unwrap_or_default();
    let status = cursor.status();
    cursor.close();
    drop(cursor);

    // Every operator charge must be released once the cursor closes/drops.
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

    // Once `Ctx` itself drops at query end, 100% of grant usage and pool reservations
    // (including any `ValueCache` reservation) must return to 0.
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
/// 1. Unlimited run peaks well above `tight_limit`.
/// 2. Without spill, `tight_limit` fails with `BudgetKind::Memory` and leaks 0 bytes.
/// 3. With spill (plain and encrypted), `tight_limit` succeeds, stays `<= tight_limit`,
///    actually spills (`spilledBytes > 0`), matches eager output, and leaks 0 RAM/disk/pool.
fn verify_operator_tight_budget_and_spill(
    store: &Store,
    label: &str,
    q: &str,
    tight_limit: u64,
    keep_order: bool,
    allows_ctx_value_cache: bool,
) {
    let pool = QueryPool::new(128 << 20);
    let expected = eager_rows(store, q, keep_order);
    assert!(!expected.is_empty(), "{label}: empty expected rows");

    // 1. Unlimited run must exceed tight_limit so that the tight ceiling genuinely binds.
    let unlimited = run_checked_cursor(
        store,
        q,
        64 << 20,
        &pool,
        None,
        None,
        4096,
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

    // 2. Tight ceiling without spill must fail cleanly with Memory budget error and 0 leak.
    let refused = run_checked_cursor(
        store,
        q,
        tight_limit,
        &pool,
        None,
        None,
        4096,
        allows_ctx_value_cache,
    );
    assert!(
        matches!(&refused, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
        "{label}: expected Memory refusal without spill, got {:?}",
        refused.err()
    );
    assert_eq!(pool.granted(), 0, "{label}: pool leaked after refusal");

    // 3. Tight ceiling with spill (plain & encrypted) must succeed within ceiling.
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
            1024,
            allows_ctx_value_cache,
        )
        .unwrap_or_else(|e| panic!("{label} (encrypted={encrypted}) failed: {e:?}"));

        assert!(
            spilled.peak <= tight_limit,
            "{label}: peak={} > tight_limit={tight_limit}",
            spilled.peak
        );
        assert!(
            plan_counter(&spilled.plan, "spilledBytes").is_some_and(|b| b > 0),
            "{label}: expected spilledBytes > 0 in plan: {}",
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
    // Inline-integer sort keys never populate `ValueCache`, so `meter.live_bytes() == 0`
    // immediately on cursor drop.
    verify_operator_tight_budget_and_spill(
        &store,
        "ORDER BY (inline)",
        Q_ORDER_BY_INT,
        1 << 20,
        true,
        false,
    );
    // Vocabulary IRI tie-breaker exercises `ValueCache` retention bounded by `mem_limit / 8`
    // and full `grant.used() == 0` release when `Ctx` drops.
    verify_operator_tight_budget_and_spill(
        &store,
        "ORDER BY (IRI)",
        Q_ORDER_BY_IRI,
        1 << 20,
        true,
        true,
    );
}

#[test]
fn concrete_group_by_tight_budget_spill_and_refusal() {
    let store = build_test_store(25_000);
    verify_operator_tight_budget_and_spill(&store, "GROUP BY", Q_GROUP_BY, 1 << 20, false, false);
}

#[test]
fn concrete_distinct_tight_budget_spill_and_refusal() {
    let store = build_test_store(30_000);
    verify_operator_tight_budget_and_spill(&store, "DISTINCT", Q_DISTINCT, 1 << 20, false, false);
}

#[test]
fn concrete_hash_join_tight_budget_spill_and_refusal() {
    let store = build_test_store(20_000);
    verify_operator_tight_budget_and_spill(&store, "HASH JOIN", Q_HASH_JOIN, 1 << 20, false, false);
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
    assert!(
        plan_counter(&res.plan, "spilledBytes").is_some_and(|b| b > 0),
        "expected combined pipeline to spill: {}",
        res.plan
    );
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(spill_leftovers(tmp.path()).is_empty());
    assert_eq!(pool.granted(), 0);
}

/// Inject `Fault::Reserve`, `Fault::Write`, `Fault::Read`, and tight `max_spill_bytes`
/// across all four spill-capable operators (`ORDER BY`, `GROUP BY`, `DISTINCT`, `JOIN`),
/// verifying clean error propagation, `mem_peak_bytes <= mem_limit`, `live_bytes == 0`,
/// `pool.granted() == 0`, and zero leftover spill files.
#[test]
fn concrete_spill_fault_injection_across_all_operators() {
    let store = build_test_store(25_000);
    let pool = QueryPool::new(128 << 20);
    let tight_limit = 1 << 20;

    let operators = [
        ("ORDER BY", Q_ORDER_BY_INT, false),
        ("ORDER BY (IRI)", Q_ORDER_BY_IRI, true),
        ("GROUP BY", Q_GROUP_BY, false),
        ("DISTINCT", Q_DISTINCT, false),
        ("HASH JOIN", Q_HASH_JOIN, false),
    ];

    for (label, q, allows_cache) in operators {
        let tmp = tempfile::tempdir().unwrap();
        let spill = open_spill(tmp.path(), 1 << 30, false);

        // 1. Tight query disk spill ceiling -> BudgetExceeded(Spill).
        let disk_err = run_checked_cursor(
            &store,
            q,
            tight_limit,
            &pool,
            Some(spill.clone()),
            Some(4 << 10),
            1024,
            allows_cache,
        )
        .unwrap_err();
        assert!(
            matches!(&disk_err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Spill),
            "{label} max_spill_bytes: expected Spill refusal, got {disk_err:?}"
        );
        assert!(spill_leftovers(tmp.path()).is_empty(), "{label} leftovers");

        // 2. Fault::Reserve on 1st extent -> BudgetExceeded(Spill).
        spill.inject_fault(Fault::Reserve, 1);
        let reserve_err = run_checked_cursor(
            &store,
            q,
            tight_limit,
            &pool,
            Some(spill.clone()),
            None,
            1024,
            allows_cache,
        )
        .unwrap_err();
        assert!(
            matches!(&reserve_err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Spill),
            "{label} Fault::Reserve: expected Spill refusal, got {reserve_err:?}"
        );
        assert!(spill_leftovers(tmp.path()).is_empty(), "{label} leftovers");

        // 3. Fault::Write on 1st frame -> BudgetExceeded(Spill).
        spill.inject_fault(Fault::Write, 1);
        let write_err = run_checked_cursor(
            &store,
            q,
            tight_limit,
            &pool,
            Some(spill.clone()),
            None,
            1024,
            allows_cache,
        )
        .unwrap_err();
        assert!(
            matches!(&write_err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Spill),
            "{label} Fault::Write: expected Spill refusal, got {write_err:?}"
        );
        assert!(spill_leftovers(tmp.path()).is_empty(), "{label} leftovers");

        // 4. Fault::Read on 1st frame -> Error::Corrupt.
        spill.inject_fault(Fault::Read, 1);
        let read_err = run_checked_cursor(
            &store,
            q,
            tight_limit,
            &pool,
            Some(spill.clone()),
            None,
            1024,
            allows_cache,
        )
        .unwrap_err();
        assert!(
            matches!(&read_err, Error::Corrupt(_)),
            "{label} Fault::Read: expected Corrupt, got {read_err:?}"
        );
        assert_eq!(spill.reserved_bytes(), 0, "{label}");
        assert!(spill_leftovers(tmp.path()).is_empty(), "{label} leftovers");
        assert_eq!(pool.granted(), 0, "{label}");
    }
}

/// Exercise cancellation (pre-pull and mid-stream), early cursor drop, and tight
/// `QueryPool` exhaustion (`ServerMemory`) across all four spill-capable operators,
/// asserting 100% release of `live_bytes`, `grant.used()`, `pool.granted()`, and spill files.
#[test]
fn concrete_cancellation_early_drop_and_server_pool_unwind() {
    let store = build_test_store(25_000);
    let tight_limit = 1 << 20;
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
                max_memory_bytes: Some(tight_limit),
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
                    assert!(c.stats().mem_peak_bytes <= tight_limit);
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
                max_memory_bytes: Some(tight_limit),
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
            assert!(meter.live_bytes() <= tight_limit);
            drop(first);

            cancel.store(true, Ordering::Relaxed);
            let next = c.next_batch();
            assert!(
                matches!(next, Err(Error::Cancelled)),
                "{label} mid-cancel: expected Cancelled, got {:?}",
                next.err()
            );
            assert!(c.stats().mem_peak_bytes <= tight_limit);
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
                max_memory_bytes: Some(tight_limit),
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
            assert!(c.stats().mem_peak_bytes <= tight_limit);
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
        //    must fail with `ServerMemory` and leave zero live/pool bytes.
        {
            let tiny_pool = QueryPool::new(256 << 10);
            let err = run_checked_cursor(&store, q, 64 << 20, &tiny_pool, None, None, 1024, false)
                .unwrap_err();
            assert!(
                matches!(&err, Error::BudgetExceeded(b) if b.kind == BudgetKind::ServerMemory),
                "{label} tiny pool: expected ServerMemory, got {err:?}"
            );
            assert_eq!(tiny_pool.granted(), 0, "{label} tiny pool leak");
        }
    }
}

/// Panic while consuming a spilling cursor (with an active `QueryBatch` held on the
/// unwinding stack) across all four operators, verifying `Drop` unwinds 100% of live
/// memory charges, pool grants, and spill files.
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
        let meter = cursor.memory_meter();

        let unwound = catch_unwind(AssertUnwindSafe(move || {
            let batch = cursor.next_batch().unwrap().expect("first batch");
            assert!(!batch.is_empty());
            assert!(cursor.stats().mem_peak_bytes <= tight_limit);
            // Panic while both `batch` and `cursor` (with open spill readers) are live.
            panic!("simulated consumer panic on {label}");
        }));
        assert!(unwound.is_err(), "{label}: expected panic unwind");
        assert_eq!(
            meter.live_bytes(),
            0,
            "{label}: live_bytes leaked across panic unwind"
        );
        drop(meter);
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
