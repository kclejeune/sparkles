//! The memory of one run, against [`crate::ReasonOptions::max_memory`].
//!
//! A run has one [`Budget`], shared by its threads and by every structure the run owns:
//! the derived tier and its indexes, the local term table, the candidate buffers and
//! caches of rule evaluation, the merge's working buffers, the previous closure of an
//! incremental run and its maintenance state, the buffers that write the inferred
//! graph, and the closure kept for the next run. The store's block cache, shared with
//! queries, is not part of it.
//!
//! Structures are charged by their allocated capacity, worked out from the sizes of
//! their elements and the growth rules of `Vec` and of hashbrown's tables
//! ([`table_bytes`]), not by counting allocator calls, so the figures are estimates of
//! the reasoner's own heap. Growth is charged before it is allocated, the old and the
//! new allocation together while a buffer or table is resized, and released after the
//! old one is freed. A charge that would pass the limit fails the run at that point.
//! Memory that is already allocated when it is found, such as a term read from the
//! store, is charged at once and checked at the next charge that can fail.
//!
//! The peak is the highest total charged at any time, which the run reports as
//! `peakBytes`.
//!
//! Each holder takes its charges from the budget in steps, of 16 KiB or a 16,384th of
//! the limit when that is smaller, and keeps up to two steps of what it frees. The
//! steps held unused count against the limit and in the peak.

use parking_lot::Mutex;
use sparkles_budget::{DomainId, MemoryLease, ParentHandle, ParentRefused, Scope};
use sparkles_core::sparql::pool::{QueryPool, ReleaseWakes};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A run went over its memory limit.
#[derive(Debug, Clone, thiserror::Error)]
#[error("reasoning exceeded the memory limit of {limit} bytes{context}")]
pub struct MemoryExceeded {
    pub limit: usize,
    /// what was being done, for the message (with a leading space), or empty
    pub context: String,
}

impl MemoryExceeded {
    pub fn with_context(mut self, context: String) -> MemoryExceeded {
        if self.context.is_empty() {
            self.context = context;
        }
        self
    }
}

/// Private failure preserves the public local error's downcast and the exact
/// parent scope. It deliberately has no StdError implementation: conversion into
/// anyhow unwraps Local instead of hiding it behind a new public root error.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
struct ParentFailureContext(String);

#[derive(Debug, Clone)]
pub(crate) enum BudgetFailure {
    Local(MemoryExceeded),
    Parent {
        refusal: ParentRefused,
        context: String,
    },
}
impl BudgetFailure {
    pub fn local(limit: usize, context: String) -> Self {
        Self::Local(MemoryExceeded { limit, context })
    }
    pub fn with_context(mut self, context: String) -> Self {
        match &mut self {
            Self::Local(error) => {
                if error.context.is_empty() {
                    error.context = context;
                }
            }
            Self::Parent { context: first, .. } => {
                if first.is_empty() {
                    *first = context;
                }
            }
        }
        self
    }

    pub fn parent(refusal: ParentRefused) -> Self {
        Self::Parent {
            refusal,
            context: String::new(),
        }
    }

    pub fn core_error(&self) -> Option<sparkles_core::Error> {
        let Self::Parent {
            refusal:
                ParentRefused::Limit {
                    limit,
                    requested,
                    scope,
                },
            ..
        } = self
        else {
            return None;
        };
        Some(sparkles_core::Error::BudgetExceeded(
            sparkles_core::Budget {
                kind: match scope {
                    Scope::Local => sparkles_core::BudgetKind::Memory,
                    Scope::Work | Scope::Retained => sparkles_core::BudgetKind::ServerMemory,
                },
                limit: *limit,
                requested: *requested,
            },
        ))
    }

    /// Recover a typed budget error from an anyhow chain without string matching.
    pub fn from_anyhow(error: &anyhow::Error) -> Option<Self> {
        if let Some(local) = error.downcast_ref::<MemoryExceeded>() {
            return Some(Self::Local(local.clone()));
        }
        error
            .downcast_ref::<ParentRefused>()
            .copied()
            .map(|refusal| Self::Parent {
                refusal,
                context: error
                    .downcast_ref::<ParentFailureContext>()
                    .map_or_else(String::new, |c| c.0.clone()),
            })
    }
}
impl From<MemoryExceeded> for BudgetFailure {
    fn from(error: MemoryExceeded) -> Self {
        Self::Local(error)
    }
}
impl std::fmt::Display for BudgetFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local(error) => error.fmt(f),
            Self::Parent { refusal, context } => write!(f, "{refusal}{context}"),
        }
    }
}
impl From<BudgetFailure> for anyhow::Error {
    fn from(error: BudgetFailure) -> Self {
        let build = move || {
            let core = error.core_error();
            match error {
                BudgetFailure::Local(local) => anyhow::Error::new(local),
                BudgetFailure::Parent { refusal, context } => {
                    let mut error = anyhow::Error::new(refusal);
                    if let Some(core) = core {
                        error = error.context(core);
                    }
                    if !context.is_empty() {
                        error = error.context(ParentFailureContext(context));
                    }
                    error
                }
            }
        };
        #[cfg(test)]
        {
            crate::alloc_probe::without_counting(build)
        }
        #[cfg(not(test))]
        {
            build()
        }
    }
}

/// The memory a run has charged, its peak and its limit.
pub(crate) struct Budget {
    limit: usize,
    /// the bytes a holder takes at once, see [`MAX_STEP`]
    step: usize,
    used: AtomicUsize,
    peak: AtomicUsize,
    /// Suppress parent-lease trimming across an in-place transfer whose retained credit is
    /// immediately parked for rollback.
    trim_paused: AtomicBool,
    parent: Option<Backing>,
}

/// One owned parent reservation. The atomic is the fast-path published coverage;
/// the mutex serializes extensions and detaching retired credit, never its release.
struct Backing {
    parent: ParentHandle,
    domain: DomainId,
    reserved: AtomicUsize,
    lease: Mutex<MemoryLease>,
    /// The release-wake deferral open where the run began. A rayon worker does not
    /// inherit the root thread's deferral, so every parent release goes through it,
    /// whichever thread runs it. Query wake callbacks then wait for the run's scope
    /// to leave its writer lock and permit. A [retained](Budget::retained) budget has
    /// none and defers into the releasing thread's deferral.
    wakes: Option<ReleaseWakes>,
}

impl Backing {
    fn release(wakes: Option<&ReleaseWakes>, retired: impl Sized) {
        match wakes {
            Some(wakes) => wakes.run(move || drop(retired)),
            None => drop(retired),
        }
    }
}

impl Drop for Budget {
    fn drop(&mut self) {
        if let Some(backing) = self.parent.take() {
            let wakes = backing.wakes.clone();
            Backing::release(wakes.as_ref(), backing);
        }
    }
}

const PARENT_STEP: usize = 64 << 10;
const PARENT_SLACK: usize = 1 << 20;

impl std::fmt::Debug for Budget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Budget")
            .field("limit", &self.limit)
            .field("used", &self.used())
            .field("peak", &self.peak())
            .field("domain", &self.parent.as_ref().map(|p| &p.domain))
            .finish()
    }
}

impl Budget {
    pub fn new(limit: Option<usize>) -> Arc<Budget> {
        Self::with_parent(limit, None)
    }

    pub fn with_parent(limit: Option<usize>, parent: Option<ParentHandle>) -> Arc<Budget> {
        Self::backed(limit, parent, QueryPool::capture_release_wakes)
    }

    /// Build a run's budget from [`crate::ReasonOptions::max_memory`] and
    /// [`crate::ReasonOptions::memory_parent`]. When both are absent, checks
    /// `SPARKLES_REASONER_MAX_MEMORY` (where `0` opts out) and otherwise applies a
    /// cgroup- and host-memory-aware default ceiling estimated as 70% of total process
    /// memory capacity (`min(cgroup v2 memory.max, MemTotal)` on Linux, not live free
    /// RAM), falling back to no local limit when capacity cannot be read.
    pub fn for_run(limit: Option<usize>, parent: Option<ParentHandle>) -> Arc<Budget> {
        let effective = effective_max_memory(limit, parent.as_ref());
        Self::with_parent(effective, parent)
    }

    /// A budget that outlives the run creating it, such as a cache's. Another run can
    /// release it while the creating run is still open or after it closes, so its
    /// releases defer into the deferral of the thread that releases them.
    pub fn retained(limit: Option<usize>, parent: Option<ParentHandle>) -> Arc<Budget> {
        Self::backed(limit, parent, || None)
    }

    fn backed(
        limit: Option<usize>,
        parent: Option<ParentHandle>,
        wakes: impl FnOnce() -> Option<ReleaseWakes>,
    ) -> Arc<Budget> {
        Arc::new(Budget {
            limit: limit.unwrap_or(usize::MAX),
            step: limit.map_or(MAX_STEP, |l| (l >> STEP_SHIFT).min(MAX_STEP)),
            used: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            trim_paused: AtomicBool::new(false),
            parent: parent.map(|parent| Backing {
                domain: parent.domain(),
                // ParentHandle has no public backend implementation; zero never invokes
                // a backend and cannot refuse or allocate reservation credit.
                lease: Mutex::new(parent.reserve(0).expect("zero reservation")),
                reserved: AtomicUsize::new(0),
                wakes: wakes(),
                parent,
            }),
        })
    }

    pub fn unlimited() -> Arc<Budget> {
        Budget::new(None)
    }
    pub fn used(&self) -> usize {
        self.used.load(Ordering::SeqCst)
    }
    pub fn available(&self) -> usize {
        self.limit.saturating_sub(self.used())
    }
    pub fn peak(&self) -> usize {
        self.peak.load(Ordering::Relaxed)
    }
    pub fn parent(&self) -> Option<ParentHandle> {
        self.parent.as_ref().map(|p| p.parent.clone())
    }
    pub fn has_parent(&self) -> bool {
        self.parent.is_some()
    }
    pub fn local_limit(&self) -> Option<usize> {
        (self.limit != usize::MAX).then_some(self.limit)
    }
    /// Back a query's checked preparation by this run's live allowance. Its ledger
    /// has no independent grant, so the preparation belongs to the unpooled domain.
    pub fn query_parent(self: &Arc<Self>) -> ParentHandle {
        let take = self.clone();
        let give = self.clone();
        sparkles_budget::MemoryDomain::unpooled().parent(
            move |bytes| {
                take.try_charge(usize::try_from(bytes).map_err(|_| ParentRefused::Overflow)?)
                    .map_err(|err| match err {
                        BudgetFailure::Local(err) => ParentRefused::Limit {
                            limit: err.limit as u64,
                            requested: (take.used() as u64).saturating_add(bytes),
                            scope: Scope::Local,
                        },
                        BudgetFailure::Parent { refusal, .. } => refusal,
                    })
            },
            move |bytes| give.release(bytes as usize),
        )
    }

    pub fn domain(&self) -> DomainId {
        self.parent.as_ref().map_or_else(
            || sparkles_budget::MemoryDomain::unpooled().id(),
            |p| p.domain.clone(),
        )
    }
    fn exceeded(&self) -> BudgetFailure {
        BudgetFailure::Local(MemoryExceeded {
            limit: self.limit,
            context: String::new(),
        })
    }
    pub(crate) fn overflow(&self) -> BudgetFailure {
        if self.parent.is_some() {
            BudgetFailure::parent(ParentRefused::Overflow)
        } else {
            self.exceeded()
        }
    }
    fn add_usage(&self, n: usize, strict: bool) -> Result<usize, BudgetFailure> {
        let mut cur = self.used.load(Ordering::SeqCst);
        loop {
            let next = cur.checked_add(n).ok_or_else(|| self.overflow())?;
            if strict && next > self.limit {
                return Err(self.exceeded());
            }
            match self
                .used
                .compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return Ok(next),
                Err(now) => cur = now,
            }
        }
    }
    /// Charge before allocation. Parent-backed usage is covered before acceptance.
    pub fn try_charge(&self, n: usize) -> Result<(), BudgetFailure> {
        if n == 0 {
            return Ok(());
        }
        let next = self.add_usage(n, true)?;
        if let Some(parent) = &self.parent
            && next > parent.reserved.load(Ordering::SeqCst)
        {
            self.used.fetch_sub(n, Ordering::SeqCst);
            let mut lease = parent.lease.lock();
            let next = self.add_usage(n, true)?;
            if let Err(error) = self.grow_locked(parent, &mut lease, next) {
                self.used.fetch_sub(n, Ordering::SeqCst);
                return Err(BudgetFailure::parent(error));
            }
            self.peak.fetch_max(next, Ordering::Relaxed);
            return Ok(());
        }
        self.peak.fetch_max(next, Ordering::Relaxed);
        Ok(())
    }
    fn grow_locked(
        &self,
        parent: &Backing,
        lease: &mut MemoryLease,
        need: usize,
    ) -> Result<(), ParentRefused> {
        let need = need.max(self.used.load(Ordering::SeqCst));
        let cur = parent.reserved.load(Ordering::SeqCst);
        if need <= cur {
            return Ok(());
        }
        let ahead = need.checked_next_multiple_of(PARENT_STEP).unwrap_or(need);
        let grow = |lease: &mut MemoryLease, target: usize| {
            lease.try_grow(u64::try_from(target - cur).map_err(|_| ParentRefused::Overflow)?)
        };
        let target = match grow(lease, ahead) {
            Ok(()) => ahead,
            Err(ParentRefused::Limit { .. } | ParentRefused::Overflow) if ahead > need => {
                grow(lease, need)?;
                need
            }
            Err(error) => return Err(error),
        };
        parent.reserved.store(target, Ordering::SeqCst);
        Ok(())
    }
    /// Compatibility accounting for already allocated unpooled state. A parent
    /// always requires strict pre-admission; its refusal must be propagated.
    pub fn charge(&self, n: usize) -> Result<(), BudgetFailure> {
        if self.parent.is_some() {
            return self.try_charge(n);
        }
        let next = self.add_usage(n, false)?;
        self.peak.fetch_max(next, Ordering::Relaxed);
        Ok(())
    }
    /// Pause or resume automatic parent-lease trimming during a release. Used while
    /// parking already-reserved retained cache credit across a transfer.
    pub(crate) fn pause_trim(&self, paused: bool) {
        self.trim_paused.store(paused, Ordering::SeqCst);
    }

    pub fn release(&self, n: usize) {
        if n == 0 {
            return;
        }
        let prior = self.used.fetch_sub(n, Ordering::SeqCst);
        assert!(prior >= n, "release only owned reasoning bytes");
        if let Some(parent) = &self.parent
            && !self.trim_paused.load(Ordering::SeqCst)
            && parent.reserved.load(Ordering::SeqCst)
                > (prior - n).saturating_add(PARENT_SLACK + PARENT_STEP)
        {
            self.trim(parent);
        }
    }
    fn trim(&self, parent: &Backing) {
        let mut lease = parent.lease.lock();
        let cur = parent.reserved.load(Ordering::SeqCst);
        let keep = |used: usize| {
            used.checked_next_multiple_of(PARENT_STEP)
                .unwrap_or(cur)
                .min(cur)
        };
        let first = keep(self.used.load(Ordering::SeqCst));
        if first >= cur {
            return;
        }
        // Sequentially consistent publication/read pairing with fast chargers.
        parent.reserved.store(first, Ordering::SeqCst);
        let final_keep = keep(self.used.load(Ordering::SeqCst)).max(first);
        parent.reserved.store(final_keep, Ordering::SeqCst);
        let retired = lease
            .split(u64::try_from(cur - final_keep).expect("backed credit fits u64"))
            .expect("split only owned parent credit");
        drop(lease);
        Backing::release(parent.wakes.as_ref(), retired);
    }
    pub fn check(&self) -> Result<(), BudgetFailure> {
        if self.used() > self.limit {
            return Err(self.exceeded());
        }
        Ok(())
    }
    pub fn check_peak(&self) -> Result<(), BudgetFailure> {
        if self.peak() > self.limit {
            return Err(self.exceeded());
        }
        Ok(())
    }

    /// Fail fast when `(used - reclaimable) + needed` already exceeds a finite local
    /// memory limit, without reserving or holding the bytes. `reclaimable` accounts for
    /// temporary scratch and idle step credit already in `used` that are released or
    /// reused before the `needed` retained bytes are committed.
    pub fn check_fit_after(&self, reclaimable: usize, needed: usize) -> Result<(), BudgetFailure> {
        if self.limit == usize::MAX || needed == 0 {
            return Ok(());
        }
        let committed = self.used().saturating_sub(reclaimable);
        if committed
            .checked_add(needed)
            .is_none_or(|total| total > self.limit)
        {
            return Err(self.exceeded());
        }
        Ok(())
    }
}

/// Work that the facade prepares before commit and may retain after the run.
pub struct PreparationMemory<'a> {
    budget: &'a Budget,
    detached: usize,
}

impl<'a> PreparationMemory<'a> {
    pub(crate) fn new(budget: &'a Budget) -> Self {
        Self {
            budget,
            detached: 0,
        }
    }

    /// Charge the live request before allocation. Split the exact parent bytes
    /// so the result can outlive the run without retaining its remaining grant.
    pub fn reserve(&mut self, bytes: usize) -> Result<Option<MemoryLease>, ParentRefused> {
        self.budget
            .try_charge(bytes)
            .map_err(|failure| match failure {
                BudgetFailure::Local(error) => ParentRefused::Limit {
                    limit: error.limit as u64,
                    requested: (self.budget.used() as u64).saturating_add(bytes as u64),
                    scope: Scope::Local,
                },
                BudgetFailure::Parent { refusal, .. } => refusal,
            })?;
        self.detached += bytes;
        Ok(self.budget.parent.as_ref().map(|backing| {
            backing
                .lease
                .lock()
                .split(bytes as u64)
                .expect("admitted preparation")
        }))
    }
}

impl Drop for PreparationMemory<'_> {
    fn drop(&mut self) {
        if self.detached == 0 {
            return;
        }
        // Until the report is complete, used and reserved include the exact
        // leases handed to the facade. The remaining backing covers the rest.
        if let Some(backing) = &self.budget.parent {
            let _guard = backing.lease.lock();
            backing.reserved.fetch_sub(self.detached, Ordering::SeqCst);
            self.budget.used.fetch_sub(self.detached, Ordering::SeqCst);
        } else {
            self.budget.release(self.detached);
        }
    }
}

/// Bytes charged to a budget, released on drop.
pub(crate) struct Held {
    budget: Arc<Budget>,
    bytes: usize,
    /// charged to the budget and not used yet, see [`MAX_STEP`]
    credit: usize,
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Held({})", self.bytes)
    }
}

/// The bytes a holder takes from the budget at once when a charge does not fit what
/// it took before: 16 KiB, or a 16,384th of the limit when that is smaller. Small
/// charges then do not each update the counter all threads share. A holder keeps at
/// most two steps unused.
const MAX_STEP: usize = 16 << 10;

/// A step is the limit shifted right by this many bits, when that is under
/// [`MAX_STEP`].
const STEP_SHIFT: u32 = 14;

impl Held {
    pub fn new(budget: &Arc<Budget>) -> Held {
        Held {
            budget: budget.clone(),
            bytes: 0,
            credit: 0,
        }
    }

    /// `n` bytes charged, or the error when they do not fit.
    pub fn try_new(budget: &Arc<Budget>, n: usize) -> Result<Held, BudgetFailure> {
        let mut h = Held::new(budget);
        h.try_grow(n)?;
        Ok(h)
    }

    /// Exact prepared ownership, without adding a holder-credit layer. Used to
    /// prepare a complete migration or publication before touching its old owner.
    pub fn try_new_exact(budget: &Arc<Budget>, n: usize) -> Result<Held, BudgetFailure> {
        Self::new_exact_mode(budget, n, true)
    }

    pub fn new_exact_mode(
        budget: &Arc<Budget>,
        n: usize,
        strict: bool,
    ) -> Result<Held, BudgetFailure> {
        if strict {
            budget.try_charge(n)?;
        } else {
            budget.charge(n)?;
        }
        Ok(Held {
            budget: budget.clone(),
            bytes: n,
            credit: 0,
        })
    }

    /// Hand already charged bytes to another counter of the identical budget.
    /// Call only after publication, outside locks if unused credit can return.
    pub fn into_bytes(mut self) -> usize {
        self.budget.release(std::mem::take(&mut self.credit));
        std::mem::take(&mut self.bytes)
    }

    /// Finish a private budget once its work is gone. Detach only the credit
    /// for the published payload and return the remaining parent reservation.
    pub fn into_parent_lease(mut self, bytes: usize) -> Option<MemoryLease> {
        assert!(bytes <= self.bytes);
        let budget = Arc::get_mut(&mut self.budget).expect("exclusive finishing budget");
        debug_assert_eq!(budget.used(), self.bytes + self.credit);
        self.bytes = 0;
        self.credit = 0;
        let backing = budget.parent.take()?;
        let wakes = backing.wakes.clone();
        let mut lease = backing.lease.into_inner();
        let published = (bytes != 0).then(|| {
            lease
                .split(u64::try_from(bytes).expect("backed credit fits u64"))
                .expect("published bytes are already backed")
        });
        // the remaining reservation goes back through the run's deferral
        Backing::release(wakes.as_ref(), (lease, backing.parent));
        published
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn credit(&self) -> usize {
        self.credit
    }

    pub fn reserved(&self) -> usize {
        self.bytes.saturating_add(self.credit)
    }

    pub fn budget(&self) -> &Arc<Budget> {
        &self.budget
    }

    pub fn try_grow(&mut self, n: usize) -> Result<(), BudgetFailure> {
        let next = self
            .bytes
            .checked_add(n)
            .ok_or_else(|| self.budget.overflow())?;
        if n > self.credit {
            take(&self.budget, n, &mut self.credit)?;
        }
        self.credit -= n;
        self.bytes = next;
        Ok(())
    }

    pub fn grow(&mut self, n: usize) -> Result<(), BudgetFailure> {
        let next = self
            .bytes
            .checked_add(n)
            .ok_or_else(|| self.budget.overflow())?;
        if n > self.credit {
            self.budget.charge(n - self.credit)?;
            self.credit = n;
        }
        self.credit -= n;
        self.bytes = next;
        Ok(())
    }

    pub fn shrink(&mut self, n: usize) {
        let n = n.min(self.bytes);
        self.bytes -= n;
        self.credit += n;
        give_back(&self.budget, &mut self.credit);
    }

    /// Hold `n` bytes: grow (even past the limit) or shrink to it.
    pub fn set(&mut self, n: usize) -> Result<(), BudgetFailure> {
        if n > self.bytes {
            self.grow(n - self.bytes)?;
        } else {
            self.shrink(self.bytes - n);
        }
        Ok(())
    }

    /// [`set`](Self::set), failing without growing when the growth does not fit.
    pub fn try_set(&mut self, n: usize) -> Result<(), BudgetFailure> {
        if n > self.bytes {
            self.try_grow(n - self.bytes)
        } else {
            self.shrink(self.bytes - n);
            Ok(())
        }
    }

    /// Move `n` of these bytes into a new holder.
    pub fn split(&mut self, n: usize) -> Held {
        let n = n.min(self.bytes);
        self.bytes -= n;
        Held {
            budget: self.budget.clone(),
            bytes: n,
            credit: 0,
        }
    }

    /// Transfer actual owned bytes between holders of the identical budget.
    /// Failure leaves both holders unchanged; their payloads still have credit.
    pub fn try_merge(&mut self, other: &mut Held) -> Result<(), BudgetFailure> {
        if !Arc::ptr_eq(&self.budget, &other.budget) {
            return Err(BudgetFailure::parent(ParentRefused::DifferentParent));
        }
        let total = self
            .bytes
            .checked_add(other.bytes)
            .ok_or_else(|| self.budget.overflow())?;
        self.bytes = total;
        other.bytes = 0;
        Ok(())
    }

    /// Take the bytes of `other` over.
    pub fn absorb(&mut self, mut other: Held) {
        self.bytes += std::mem::take(&mut other.bytes);
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.budget.release(self.bytes + self.credit);
    }
}

/// Charge `n` bytes more than `credit` holds, with a step beyond when that fits, and
/// add them to `credit`.
#[inline]
fn take(budget: &Budget, n: usize, credit: &mut usize) -> Result<(), BudgetFailure> {
    let need = n - *credit;
    let want = need.checked_add(budget.step).unwrap_or(need);
    if budget.try_charge(want).is_ok() {
        *credit += want;
    } else {
        budget.try_charge(need)?;
        *credit += need;
    }
    Ok(())
}

/// Give back what `credit` holds beyond two steps.
#[inline]
fn give_back(budget: &Budget, credit: &mut usize) {
    if *credit > 2 * budget.step {
        budget.release(*credit - budget.step);
        *credit = budget.step;
    }
}

impl Held {
    /// Take over `n` bytes already charged to this holder's budget (by a [`Meter`]).
    pub fn adopt(&mut self, n: usize) {
        self.bytes += n;
    }
}

/// The charges of one task, as a count, for the threads of a parallel step: a
/// [`Held`] without its own reference to the budget. What it holds when dropped is
/// released, unless [`into_bytes`](Self::into_bytes) hands it to a [`Held`].
pub(crate) struct Meter<'b> {
    budget: &'b Budget,
    /// charges fail past the limit; otherwise they are made anyway
    strict: bool,
    bytes: usize,
    /// charged to the budget and not used yet, see [`MAX_STEP`]
    credit: usize,
}

impl<'b> Meter<'b> {
    pub fn new(budget: &'b Budget, strict: bool) -> Meter<'b> {
        Meter {
            budget,
            strict,
            bytes: 0,
            credit: 0,
        }
    }

    #[inline]
    pub fn add(&mut self, n: usize) -> Result<(), BudgetFailure> {
        let next = self
            .bytes
            .checked_add(n)
            .ok_or_else(|| self.budget.overflow())?;
        if n > self.credit {
            if self.strict {
                take(self.budget, n, &mut self.credit)?;
            } else {
                self.budget.charge(n - self.credit)?;
                self.credit = n;
            }
        }
        self.credit -= n;
        self.bytes = next;
        Ok(())
    }

    pub fn sub(&mut self, n: usize) {
        let n = n.min(self.bytes);
        self.bytes -= n;
        self.credit += n;
        give_back(self.budget, &mut self.credit);
    }

    pub fn budget(&self) -> &'b Budget {
        self.budget
    }

    pub fn strict(&self) -> bool {
        self.strict
    }

    /// Take over `n` bytes already charged to the same budget.
    pub fn adopt(&mut self, n: usize) {
        self.bytes += n;
    }

    /// The bytes charged, for a [`Held::adopt`] of the same budget; what it took
    /// beyond them is given back.
    pub fn into_bytes(mut self) -> usize {
        self.budget.release(std::mem::take(&mut self.credit));
        std::mem::take(&mut self.bytes)
    }
}

impl Drop for Meter<'_> {
    fn drop(&mut self) {
        self.budget.release(self.bytes + self.credit);
    }
}

// ---------------------------------------------------- default process memory cap ----

/// Fraction of total process memory capacity (the minimum of Linux cgroup v2 `memory.max`
/// and `/proc/meminfo` `MemTotal`, not live free RAM) used as a total-capacity estimate
/// for the default reasoner safety ceiling when neither `max_memory` nor `memory_parent`
/// is configured: 70%, leaving headroom for the store snapshot, block cache, allocator
/// fragmentation, and OS overhead so runaway materializations return [`MemoryExceeded`]
/// cleanly before the kernel OOM killer fires.
const DEFAULT_CAP_NUM: u64 = 7;
const DEFAULT_CAP_DEN: u64 = 10;

/// Resolve the effective local memory limit for a run.
///
/// Precedence when `explicit` and `parent` are both `None`:
/// 1. `SPARKLES_REASONER_MAX_MEMORY`, when set and parseable as `usize` (`0` disables the
///    local ceiling; positive values set the byte cap directly).
/// 2. 70% of total process memory capacity (Linux cgroup v2 `memory.max` and `MemTotal`).
/// 3. `None` (no local limit) when capacity cannot be read.
pub(crate) fn effective_max_memory(
    explicit: Option<usize>,
    parent: Option<&ParentHandle>,
) -> Option<usize> {
    if explicit.is_some() || parent.is_some() {
        return explicit;
    }
    if let Ok(raw) = std::env::var("SPARKLES_REASONER_MAX_MEMORY")
        && let Ok(bytes) = raw.trim().parse::<usize>()
    {
        return (bytes > 0).then_some(bytes);
    }
    default_memory_cap_from(total_memory_capacity())
}

fn default_memory_cap_from(capacity: Option<u64>) -> Option<usize> {
    let cap_bytes = capacity?;
    let cap = (cap_bytes / DEFAULT_CAP_DEN).saturating_mul(DEFAULT_CAP_NUM);
    (cap > 0).then(|| usize::try_from(cap).unwrap_or(usize::MAX - 1))
}

/// Total memory capacity visible to the process: the minimum of its cgroup v2 `memory.max`
/// ceiling (when resolved and finite) and physical `MemTotal`, or `None` when neither is
/// known. This measures total capacity rather than live free RAM.
fn total_memory_capacity() -> Option<u64> {
    let proc_cgroup = std::fs::read("/proc/self/cgroup").ok();
    let mountinfo = std::fs::read("/proc/self/mountinfo").ok();
    let limit = proc_cgroup.as_deref().and_then(|cg| {
        cgroup_memory_limit(cg, mountinfo.as_deref(), |p| {
            std::fs::read_to_string(p).ok()
        })
    });
    let physical = std::fs::read_to_string("/proc/meminfo").ok().and_then(|s| {
        s.lines()
            .find_map(|l| l.strip_prefix("MemTotal:"))
            .and_then(|r| r.split_whitespace().next()?.parse::<u64>().ok())
            .map(|kb| kb << 10)
    });
    match (limit, physical) {
        (Some(l), Some(p)) => Some(l.min(p)),
        (l, p) => l.or(p),
    }
}

#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> std::path::PathBuf {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    std::path::PathBuf::from(OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> std::path::PathBuf {
    std::path::PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

fn strip_trailing_slashes(mut s: &[u8]) -> &[u8] {
    while let Some(rest) = s.strip_suffix(b"/") {
        s = rest;
    }
    s
}

fn has_dotdot_component(path: &[u8]) -> bool {
    path.split(|&b| b == b'/').any(|c| c == b"..")
}

/// Depth of a pure parent-traversal cgroup path (`""` -> `Some(0)`, `"/.."` -> `Some(1)`,
/// `"/../.."` -> `Some(2)`), or `None` when any component is not `".."`.
fn dotdot_depth(path: &[u8]) -> Option<usize> {
    if path.is_empty() {
        return Some(0);
    }
    let rest = path.strip_prefix(b"/")?;
    let mut depth = 0usize;
    for comp in rest.split(|&b| b == b'/') {
        if comp == b".." {
            depth += 1;
        } else {
            return None;
        }
    }
    Some(depth)
}

/// Resolve the process's `cgroup` path (trailing slashes stripped, raw bytes preserved)
/// relative to a cgroup2 mount's `root` (trailing slashes stripped).
///
/// - Normal prefix match: `cgroup` is at or below `root` with no `..` components in the
///   remaining suffix -> returns `Some(below)`.
/// - Namespace-relative ancestor mount: `root` consists solely of `/..` components strictly
///   above `cgroup` (for example `root = "/.."` while `cgroup = ""` or `"/app"`), meaning
///   `mountpoint` is an ancestor of this process's cgroup -> returns `Some(b"")` so the
///   ancestor's `memory.max` is still enforced without guessing missing path segments.
/// - Unrelated mount (sibling such as `"/../other"`, descendant mount, or unresolved
///   cgroup outside the mount) -> returns `None`.
fn resolve_mount_subpath<'a>(cgroup: &'a [u8], root: &[u8]) -> Option<&'a [u8]> {
    if let Some(below) = cgroup.strip_prefix(root)
        && (below.is_empty() || below.starts_with(b"/"))
        && !has_dotdot_component(below)
    {
        return Some(below);
    }
    if let Some(root_up) = dotdot_depth(root)
        && root_up > 0
    {
        let cg_up = dotdot_depth(cgroup);
        if cg_up.is_some_and(|u| root_up > u) || !has_dotdot_component(cgroup) {
            return Some(b"");
        }
    }
    None
}

/// The smallest `memory.max` of the cgroup v2 group named by `/proc/self/cgroup` and its
/// visible ancestors under any matching cgroup2 mount in `/proc/self/mountinfo`.
///
/// Preserves cgroup path bytes verbatim (stripping only line-ending `\n`, never
/// `\r` or spaces) and handles namespace-relative mount roots (`/..`).
fn cgroup_memory_limit(
    proc_cgroup: &[u8],
    mountinfo: Option<&[u8]>,
    read: impl Fn(&std::path::Path) -> Option<String>,
) -> Option<u64> {
    let raw_cg = proc_cgroup
        .split(|&b| b == b'\n')
        .find_map(|line| line.strip_prefix(b"0::"))?;
    // A valid cgroup v2 path starts with `/`. Treat anything else as unresolved.
    if !raw_cg.starts_with(b"/") {
        return None;
    }
    let cgroup = strip_trailing_slashes(raw_cg);
    let mounts: Vec<(Vec<u8>, Vec<u8>)> = match mountinfo {
        None => {
            if has_dotdot_component(cgroup) {
                return None;
            }
            vec![(b"/sys/fs/cgroup".to_vec(), cgroup.to_vec())]
        }
        Some(info) => info
            .split(|&b| b == b'\n')
            .filter_map(|line| {
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                cgroup2_mount(line)
            })
            .filter_map(|(root, mountpoint)| {
                let root = strip_trailing_slashes(&root);
                let below = resolve_mount_subpath(cgroup, root)?;
                Some((mountpoint, below.to_vec()))
            })
            .collect(),
    };
    let mut limit = None;
    for (mountpoint, mut path) in mounts {
        loop {
            let mut buf = Vec::with_capacity(mountpoint.len() + path.len() + b"/memory.max".len());
            buf.extend_from_slice(&mountpoint);
            buf.extend_from_slice(&path);
            buf.extend_from_slice(b"/memory.max");
            let file = path_from_bytes(&buf);
            if let Some(v) = read(&file)
                && let Ok(n) = v.trim().parse::<u64>()
            {
                limit = Some(limit.map_or(n, |l: u64| l.min(n)));
            }
            match path.iter().rposition(|&b| b == b'/') {
                Some(i) => path.truncate(i),
                None => break,
            }
        }
    }
    limit
}

fn cgroup2_mount(line: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let sep = line.windows(3).position(|w| w == b" - ")?;
    let head = &line[..sep];
    let tail = &line[sep + 3..];
    let fs_type = tail.split(|&b| b == b' ').find(|s| !s.is_empty())?;
    if fs_type != b"cgroup2" {
        return None;
    }
    let mut fields = head.split(|&b| b == b' ').filter(|s| !s.is_empty()).skip(3);
    let root = unescape_mountinfo(fields.next()?);
    let mountpoint = unescape_mountinfo(fields.next()?);
    let mp = strip_trailing_slashes(&mountpoint).to_vec();
    Some((root, mp))
}

fn unescape_mountinfo(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let octal = b
            .get(i + 1..i + 4)
            .filter(|d| d.iter().all(|c| (b'0'..=b'7').contains(c)) && d[0] <= b'3');
        if b[i] == b'\\'
            && let Some(d) = octal
        {
            out.push((d[0] - b'0') * 64 + (d[1] - b'0') * 8 + (d[2] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

// ------------------------------------------------------------ allocation sizes ----

pub(crate) use sparkles_budget::sizes::{table_bytes, table_capacity, table_grown};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charges_fail_at_the_limit_and_track_the_peak() {
        let b = Budget::new(Some(100));
        let mut h = Held::try_new(&b, 60).unwrap();
        assert!(Held::try_new(&b, 41).is_err());
        assert_eq!(b.used(), 60);
        h.try_grow(40).unwrap();
        assert_eq!(b.peak(), 100);
        // a limit this small gives steps of 0 bytes: what a holder frees is released
        h.shrink(90);
        assert_eq!(b.used(), 10);
        h.try_grow(90).unwrap();
        assert_eq!(b.used(), 100);
        b.charge(200).unwrap();
        assert!(b.check().is_err());
        b.release(200);
        drop(h);
        assert_eq!((b.used(), b.peak()), (0, 300));
    }

    /// Small charges take a step from the budget when it fits, and a holder gives back
    /// what it does not use beyond two steps.
    #[test]
    fn charges_take_steps() {
        let b = Budget::unlimited();
        let mut h = Held::new(&b);
        h.try_grow(10).unwrap();
        assert_eq!(b.used(), 10 + MAX_STEP);
        h.try_grow(MAX_STEP).unwrap();
        assert_eq!(b.used(), 10 + MAX_STEP);
        h.try_grow(1).unwrap();
        assert_eq!(b.used(), 11 + 2 * MAX_STEP);
        // all of it freed: one step stays
        h.shrink(MAX_STEP + 11);
        assert_eq!(b.used(), MAX_STEP);
        let mut m = Meter::new(&b, true);
        m.add(5).unwrap();
        assert_eq!(b.used(), 2 * MAX_STEP + 5);
        assert_eq!(m.into_bytes(), 5);
        assert_eq!(b.used(), MAX_STEP + 5);
        b.release(5);
        drop(h);
        assert_eq!(b.used(), 0);
    }

    #[test]
    fn steps_scale_with_the_limit() {
        assert_eq!(Budget::new(Some(1 << 20)).step, 64);
        assert_eq!(Budget::new(Some(1 << 30)).step, 16 << 10);
        assert_eq!(Budget::new(None).step, 16 << 10);
        let b = Budget::new(Some(10_000));
        assert_eq!(b.step, 0);
        let mut h = Held::new(&b);
        h.try_grow(10).unwrap();
        assert_eq!(b.used(), 10);
        h.shrink(10);
        assert_eq!(b.used(), 0);
    }

    #[test]
    fn absurd_charges_fail() {
        let b = Budget::new(Some(1 << 20));
        assert!(Held::new(&b).try_grow(usize::MAX).is_err());
        assert_eq!(b.used(), 0);
        assert!(Meter::new(&b, true).add(usize::MAX).is_err());
        assert_eq!(b.used(), 0);
    }

    #[test]
    fn check_fit_enforces_local_limit_without_charging() {
        let b = Budget::new(Some(1000));
        let h = Held::try_new(&b, 400).unwrap();
        assert!(b.check_fit_after(0, 600).is_ok());
        assert_eq!(b.used(), 400);
        assert!(b.check_fit_after(0, 601).is_err());
        assert_eq!(b.used(), 400);
        assert!(b.check_fit_after(0, usize::MAX).is_err());
        // Reclaimable temporary scratch is subtracted before testing retained growth.
        assert!(b.check_fit_after(200, 800).is_ok());
        assert!(b.check_fit_after(200, 801).is_err());
        assert!(b.check_fit_after(0, 0).is_ok());
        drop(h);

        let unlim = Budget::unlimited();
        assert!(unlim.check_fit_after(0, usize::MAX).is_ok());
    }

    #[test]
    fn cgroup_memory_limit_and_default_cap() {
        let mount = b"30 25 0:26 / /sys/fs/cgroup rw - cgroup2 cgroup2 rw\n";
        let read = |p: &std::path::Path| match p.to_str()? {
            "/sys/fs/cgroup/user.slice/scope/memory.max" => Some("12884901888\n".into()),
            "/sys/fs/cgroup/user.slice/memory.max" => Some("max\n".into()),
            "/sys/fs/cgroup/memory.max" => Some("max\n".into()),
            _ => None,
        };
        assert_eq!(
            cgroup_memory_limit(b"0::/user.slice/scope\n", Some(mount), read),
            Some(12_884_901_888)
        );
        // Tighter ancestor limit wins.
        let read_ancestor = |p: &std::path::Path| match p.to_str()? {
            "/sys/fs/cgroup/user.slice/scope/memory.max" => Some("12884901888\n".into()),
            "/sys/fs/cgroup/user.slice/memory.max" => Some("4294967296\n".into()),
            _ => None,
        };
        assert_eq!(
            cgroup_memory_limit(b"0::/user.slice/scope\n", Some(mount), read_ancestor),
            Some(4_294_967_296)
        );
        // Trailing spaces in cgroup directory names are preserved verbatim (never trimmed).
        let read_trailing_space = |p: &std::path::Path| match p.to_str()? {
            "/sys/fs/cgroup/tenant /memory.max" => Some("2147483648\n".into()),
            "/sys/fs/cgroup/tenant/memory.max" => Some("9999999999\n".into()),
            "/sys/fs/cgroup/memory.max" => Some("max\n".into()),
            _ => None,
        };
        assert_eq!(
            cgroup_memory_limit(b"0::/tenant \n", Some(mount), read_trailing_space),
            Some(2_147_483_648)
        );
        // Trailing `\r` in cgroup directory names is preserved verbatim (Linux `/proc/self/cgroup`
        // is `\n`-delimited and `\r` is a valid cgroup name byte).
        let read_trailing_cr = |p: &std::path::Path| match p.to_str()? {
            "/sys/fs/cgroup/tenant\r/memory.max" => Some("1610612736\n".into()),
            "/sys/fs/cgroup/tenant/memory.max" => Some("9999999999\n".into()),
            "/sys/fs/cgroup/memory.max" => Some("max\n".into()),
            _ => None,
        };
        assert_eq!(
            cgroup_memory_limit(b"0::/tenant\r\n", Some(mount), read_trailing_cr),
            Some(1_610_612_736)
        );
        // Trailing-space mount root escaped as `\040` in mountinfo also matches verbatim.
        let mount_space_root = b"30 25 0:26 /tenant\\040 /sys/fs/cgroup rw - cgroup2 cgroup2 rw\n";
        let read_space_root = |p: &std::path::Path| match p.to_str()? {
            "/sys/fs/cgroup/sub/memory.max" => Some("1073741824\n".into()),
            "/sys/fs/cgroup/memory.max" => Some("max\n".into()),
            _ => None,
        };
        assert_eq!(
            cgroup_memory_limit(
                b"0::/tenant /sub\n",
                Some(mount_space_root),
                read_space_root
            ),
            Some(1_073_741_824)
        );
        // Namespace-relative ancestor mount (`root = /..` while `/proc/self/cgroup` is `/`
        // or `/sub`): enforce the ancestor mountpoint's `memory.max` without guessing
        // unrelated sibling paths under `mountpoint`.
        let mount_ns_parent = b"30 25 0:26 /.. /sys/fs/cgroup rw - cgroup2 cgroup2 rw\n";
        let read_ns_parent = |p: &std::path::Path| match p.to_str()? {
            "/sys/fs/cgroup/memory.max" => Some("3221225472\n".into()),
            "/sys/fs/cgroup/sub/memory.max" => Some("1048576\n".into()),
            _ => None,
        };
        assert_eq!(
            cgroup_memory_limit(b"0::/\n", Some(mount_ns_parent), read_ns_parent),
            Some(3_221_225_472)
        );
        assert_eq!(
            cgroup_memory_limit(b"0::/sub\n", Some(mount_ns_parent), read_ns_parent),
            Some(3_221_225_472)
        );
        // Unrelated sibling mount (`root = /../other`) and unresolved outside-mount cgroup
        // (`0::/../outside` against `root = /`) are ignored cleanly instead of traversing `..`.
        let mount_sibling = b"30 25 0:26 /../other /sys/fs/cgroup rw - cgroup2 cgroup2 rw\n";
        assert_eq!(
            cgroup_memory_limit(b"0::/\n", Some(mount_sibling), read_ns_parent),
            None
        );
        assert_eq!(
            cgroup_memory_limit(b"0::/../outside\n", Some(mount), read_ns_parent),
            None
        );
        // 70% safety ceiling of 12 GiB.
        assert_eq!(
            default_memory_cap_from(Some(12 << 30)),
            Some(((12u64 << 30) / 10 * 7) as usize)
        );
        assert_eq!(default_memory_cap_from(None), None);
    }
}

#[cfg(test)]
mod parent_tests;

mod warnings;
pub(crate) use warnings::{WorkingWarnings, format_len};
