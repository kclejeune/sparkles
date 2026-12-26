//! Table views maintained inside the commit (spec F13 §3.3).
//!
//! The store calls the runtime under its writer lock, once a commit has passed its guard
//! and before anything of it is written ([`CommitViews::maintain`]). The passes run over
//! the candidate state and the circuits stay locked until the commit is published, so a
//! reader of the new commit waits for the view of that commit. What the passes changed is
//! reported and published after the commit is, so a commit that fails leaves no trace of
//! itself. Its circuits are discarded and evaluated again at the state that stayed. This
//! includes a circuit whose pass failed: its view is suspended only when the commit is
//! published.
//!
//! The writer's cancellation and deadline end the waits and the passes. The write then
//! fails with the writer's error, and no view is suspended for it.
//!
//! A view that is still building, waits for a rebuild or is suspended runs no pass and
//! refuses no commit. The runtime's worker brings it to the head like any other view. A
//! view whose state an abandoned commit discarded, or that an open could not bring to the
//! head in time, is evaluated by the next commit instead. If only the worker can do that,
//! a rejecting view refuses the commit.
//!
//! The writer lock is held throughout, so nothing here waits for the registry lock, whose
//! holders may wait for the writer. A circuit's lock is waited for at most the pass
//! timeout.

use super::round::{Deltas, Inside, PassRan, SharedDelta, failure};
use super::*;
use crate::DeltaSet;
use sparkles_core::guard::WriteOptions;
use sparkles_core::store::{CommitCandidate, CommitViewPass, CommitViews, Snapshot};

/// The status code of a view whose query or access cannot be maintained at commit.
pub(super) const UNSUPPORTED: &str = "commit-maintenance";

fn unsupported(why: impl std::fmt::Display) -> Error {
    crate::error(
        UNSUPPORTED,
        format!("the view cannot be maintained at commit: {why}; use asynchronous maintenance"),
    )
}

/// Whether a view of `q` read with `access` can be maintained at commit: every operator
/// has to compute its change from the commit's net changes.
pub(super) fn check(
    q: &Query,
    access: Option<&Arc<GraphAccess>>,
    inference: Option<&Inference>,
    snap: &Snapshot,
) -> Result<()> {
    if let Some(why) = whole_reason_on(access, snap).or(inference.map(Inference::reason)) {
        return Err(unsupported(format!(
            "it evaluates its whole query again because of {why}"
        )));
    }
    let circuit = Circuit::new(compile(q, None)?, access.cloned());
    if circuit.plan().has_recompute() {
        return Err(unsupported("its plan has a recompute operator"));
    }
    Ok(())
}

/// Whether the circuit of `cell` still computes its changes from the commit's, which a
/// change of the dataset's inference ends.
pub(super) fn check_mode(cell: &Cell, st: &Slot) -> Result<()> {
    if !cell.schedule.at_commit() {
        return Ok(());
    }
    match st.whole_reason(st.circuit.inference.as_deref()) {
        Some(why) => Err(unsupported(format!(
            "it evaluates its whole query again because of {why}"
        ))),
        None => Ok(()),
    }
}

/// What a commit did to a circuit so far.
enum Outcome {
    /// the circuit is at the state the commit starts from, or its pass is running
    Running,
    /// its pass has run
    Ran(PassRan),
    /// Its state is gone. The view is suspended with the status `(code, message)` once
    /// the commit is published.
    Failed(Error, (String, String)),
}

type SlotGuard = parking_lot::ArcMutexGuard<parking_lot::RawMutex, Slot>;

/// A circuit locked for a commit that is not published yet.
struct Held {
    cell: Arc<Cell>,
    state: SlotGuard,
    outcome: Outcome,
}

/// The passes of one commit. The locked circuits drop before what they detached.
struct CommitPass {
    held: Vec<Held>,
    deferred: DeferredDrops,
    runtime: Arc<Runtime>,
}

impl CommitViewPass for CommitPass {
    fn published(mut self: Box<Self>, snapshot: &Arc<Snapshot>) {
        let _operation = Operation::enter();
        let runtime = self.runtime.clone();
        for Held {
            cell,
            mut state,
            outcome,
        } in std::mem::take(&mut self.held)
        {
            let st = &mut *state;
            match outcome {
                Outcome::Running => debug_assert!(false, "a pass that never ended"),
                Outcome::Ran(ran) => {
                    st.circuit.adopt_published(snapshot);
                    runtime.finish_pass(&cell, st, ran, &mut self.deferred);
                }
                Outcome::Failed(e, status) => {
                    runtime.fail_as(&cell, st, &e, status, None, &mut self.deferred);
                }
            }
            self.deferred.retired.extend(st.circuit.drain_retired());
        }
        // readers that found a circuit locked look again
        runtime.wake_readers();
    }
}

impl Drop for CommitPass {
    fn drop(&mut self) {
        if self.held.is_empty() {
            return;
        }
        let _operation = Operation::enter();
        for Held {
            cell,
            mut state,
            outcome,
        } in std::mem::take(&mut self.held)
        {
            drop(outcome);
            discard(&cell, &mut state);
            self.deferred.retired.extend(state.circuit.drain_retired());
        }
        self.runtime.kick();
    }
}

/// Forget a state that followed a commit that failed. The view is building until the
/// next commit or round evaluates it at the published state.
fn discard(cell: &Cell, st: &mut Slot) {
    st.clear_history();
    st.circuit.clear_state();
    cell.discarded.store(true, Ordering::Release);
    let mut info = cell.info.lock();
    info.status = Status::Building;
    info.publication = None;
    info.rows = 0;
    info.bytes = 0;
}

/// Make the next commit evaluate the view of `cell` itself instead of skipping it, after
/// an open that could not bring the view to the head.
pub(super) fn owe_evaluation(cell: &Cell) {
    let info = cell.info.lock();
    if !matches!(info.status, Status::Failed { .. }) {
        cell.discarded.store(true, Ordering::Release);
    }
}

impl Runtime {
    /// List the circuits of the views maintained at commit after a change of the
    /// registry's views. A listed circuit that has lost its views is skipped by commits,
    /// so only an addition has to be listed at once.
    pub(super) fn list_commit_cells(&self, reg: &Registry) {
        let mut cells: Vec<&Arc<Cell>> = reg
            .views
            .values()
            .filter_map(|e| e.cell.as_ref())
            .filter(|c| c.schedule.at_commit())
            .collect();
        cells.sort_unstable_by_key(|c| c.key);
        cells.dedup_by_key(|c| c.key);
        let mut listed = self.at_commit.write();
        *listed = cells.into_iter().map(Arc::downgrade).collect();
        self.commit_views
            .store(!listed.is_empty(), Ordering::Release);
    }

    /// Attach the views without a round.
    #[cfg(test)]
    pub(crate) fn attach_for_test(&self, store: &Store) {
        self.attach_pending(store);
    }

    /// Bring the locked circuit of `cell` to the published state `base`, on which the
    /// commit's changes apply. `false` when it does not get there and runs no pass, with
    /// the reason kept in `inside` when it failed.
    fn catch_up(
        &self,
        store: &Store,
        cell: &Cell,
        st: &mut Slot,
        base: u64,
        inside: &Inside,
        deferred: &mut DeferredDrops,
    ) -> bool {
        // A circuit of an older mode, or one whose replaced state is being released, is
        // the worker's to switch and build.
        if st.view_limits.is_empty()
            || st.pending_retirement().is_some()
            || st.mode_gen < self.mode_gen.load(Ordering::Acquire)
        {
            return false;
        }
        if cell.discarded.load(Ordering::Acquire) {
            self.build(store, cell, st, Some(inside), deferred);
            if inside.has_failed() {
                return false;
            }
        }
        if cell.info.lock().status_ready() && st.circuit.applied < base {
            // The change feed waits for the writer lock, which this commit holds, so the
            // worker applies changes that are no longer in memory.
            if !store.recent_deltas_reach(st.circuit.applied) {
                self.kick();
                return false;
            }
            self.advance(store, cell, st, &Deltas::default(), Some(inside), deferred);
            if inside.has_failed() {
                return false;
            }
        }
        cell.info.lock().status_ready() && st.circuit.applied == base
    }
}

/// The refusal of a write by `views`. It names the views and the kind of the failure, and
/// the log has the rest, since the writer may not be allowed to read them.
fn refuse<'a>(
    views: impl IntoIterator<Item = &'a String>,
    code: &str,
    why: &dyn std::fmt::Display,
) -> Error {
    tracing::warn!(
        target: "sparkles::incr::runtime",
        "a view maintained at commit refused a write ({code}): {why}"
    );
    let mut names: Vec<_> = views.into_iter().map(|n| format!("{n:?}")).collect();
    names.sort_unstable();
    crate::error(
        "view-maintenance",
        format!(
            "the write was refused: the view {}, maintained at commit with onFailure reject, could not apply it ({code})",
            names.join(", ")
        ),
    )
}

/// Lock the state of `cell`, or `None` when it stays busy until `until`. An error is the
/// writer's cancellation or deadline.
fn lock_until(cell: &Cell, until: Instant, opts: &WriteOptions) -> Result<Option<SlotGuard>> {
    loop {
        opts.check()?;
        let now = Instant::now();
        let mut step = until.min(now + read::WAIT_STEP);
        if let Some(deadline) = opts.deadline {
            step = step.min(deadline);
        }
        if let Some(state) = cell.state.try_lock_arc_until(step) {
            return Ok(Some(state));
        }
        if now >= until {
            return Ok(None);
        }
    }
}

impl Runtime {
    /// The net changes of the commit, whose memory the views' pool has to grant. Without
    /// it the views evaluate their queries again under their own budgets.
    fn candidate_delta(&self, candidate: &CommitCandidate<'_>) -> Result<Arc<SharedDelta>> {
        let parent = self.circuit_parent();
        let mut lease: Option<MemoryLease> = None;
        let delta = DeltaSet::candidate(candidate, &mut |bytes| match (&parent, &mut lease) {
            (None, _) => true,
            (Some(parent), None) => match parent.reserve(bytes) {
                Ok(granted) => {
                    lease = Some(granted);
                    true
                }
                Err(_) => false,
            },
            (Some(_), Some(lease)) => {
                let held = lease.bytes();
                if bytes > held {
                    lease.try_grow(bytes - held).is_ok()
                } else {
                    lease.shrink(held - bytes).is_ok()
                }
            }
        })?;
        let lease = lease.filter(|_| delta.complete);
        Ok(SharedDelta::held(delta, lease))
    }
}

impl CommitViews for Runtime {
    fn active(&self) -> bool {
        self.commit_views.load(Ordering::Acquire) && !self.is_closed()
    }

    fn maintain(
        &self,
        store: &Store,
        candidate: &CommitCandidate<'_>,
    ) -> Result<Box<dyn CommitViewPass>> {
        let _operation = Operation::enter();
        let Some(runtime) = self.me.upgrade() else {
            return Err(Error::invalid("the views of this dataset are closing"));
        };
        // an early return drops the pass, which discards what the circuits have applied
        let mut pass = Box::new(CommitPass {
            held: Vec::new(),
            deferred: DeferredDrops::default(),
            runtime,
        });
        let cells: Vec<_> = self
            .at_commit
            .read()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        let opts = candidate.opts;
        let inside = Inside::new(opts);
        let until = Instant::now() + self.opts.read().pass_timeout;
        let mut delta = None;
        for cell in cells {
            // A build runs under the circuit's lock, so its status is read first: a
            // commit does not wait for the first evaluation of a view. It does wait for
            // the evaluation that replaces a discarded state. That one ends with the
            // status and then the flag, so the flag is read before the status.
            let discarded = cell.discarded.load(Ordering::Acquire);
            if !discarded && cell.info.lock().status == Status::Building {
                continue;
            }
            let reject = cell.schedule == Schedule::Commit { reject: true };
            let Some(state) = lock_until(&cell, until, opts)? else {
                tracing::warn!(
                    target: "sparkles::incr::runtime",
                    "a view maintained at commit stayed busy for the pass timeout: commit {} does not wait for it",
                    candidate.snapshot.commit
                );
                if reject {
                    return Err(crate::error(
                        "view-maintenance",
                        "the write was refused: a view maintained at commit with onFailure reject was busy (pass-timeout)",
                    ));
                }
                continue;
            };
            let CommitPass { held, deferred, .. } = &mut *pass;
            held.push(Held {
                cell,
                state,
                outcome: Outcome::Running,
            });
            let Held {
                cell,
                state,
                outcome,
            } = held.last_mut().expect("pushed above");
            let st = &mut **state;
            let ready = self.catch_up(store, cell, st, candidate.base.commit, &inside, deferred);
            if let Some(e) = inside.take_failure() {
                opts.check()?;
                let status = failure(&e);
                if reject {
                    // The view is not at the published state, so nobody knows whether
                    // it could follow the write. The worker's next round brings it there
                    // or suspends it.
                    return Err(refuse(st.view_limits.keys(), &status.0, &e));
                }
                *outcome = Outcome::Failed(e, status);
                continue;
            }
            if !ready {
                deferred.retired.extend(st.circuit.drain_retired());
                // A view that owes its evaluation and that only the worker can bring to
                // the published state holds the write back until then.
                let owes =
                    reject && !st.view_limits.is_empty() && cell.discarded.load(Ordering::Acquire);
                let refused = owes.then(|| {
                    let why = "the view is not evaluated yet".to_string();
                    refuse(st.view_limits.keys(), &("view-behind".into(), why))
                });
                held.pop();
                if let Some(refused) = refused {
                    self.kick();
                    return Err(refused);
                }
                continue;
            }
            let delta = match &delta {
                Some(delta) => delta,
                None => delta.insert(self.candidate_delta(candidate)?),
            };
            match self.run_pass(st, &delta.delta, delta.predicates.as_ref(), Some(&inside)) {
                Ok(ran) => {
                    if reject {
                        // The circuit runs under the largest budget of its views.
                        let bytes = st.circuit.bytes();
                        let over: Vec<_> = st
                            .view_limits
                            .iter()
                            .filter(|&(_, &(limit, _))| bytes > limit)
                            .map(|(name, _)| name)
                            .collect();
                        if !over.is_empty() {
                            let why = format!("the state would take {bytes} bytes");
                            return Err(refuse(over, "over-budget", &why));
                        }
                    }
                    *outcome = Outcome::Ran(ran);
                }
                Err(e) => {
                    opts.check()?;
                    let status = failure(&e);
                    if reject {
                        return Err(refuse(st.view_limits.keys(), &status.0, &e));
                    }
                    let (code, message) = status;
                    st.clear_history();
                    st.circuit.clear_state();
                    *outcome =
                        Outcome::Failed(e, ("pass-failed".into(), format!("{code}: {message}")));
                }
            }
        }
        Ok(pass)
    }
}

#[cfg(test)]
#[path = "at_commit_tests.rs"]
mod tests;
