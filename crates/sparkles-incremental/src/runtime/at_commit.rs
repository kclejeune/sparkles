//! Table views maintained inside the commit (spec F13 §3.3).
//!
//! The store calls the runtime under its writer lock, once a commit has passed its guard
//! and before anything of it is written ([`CommitViews::maintain`]). The passes run over
//! the candidate state and the circuits stay locked until the commit is published, so a
//! reader of the new commit waits for the view of that commit. What the passes changed is
//! reported and published after the commit is, so a commit that fails leaves no trace of
//! itself. Its circuits are discarded and evaluated again at the state that stayed.
//!
//! A view that is still building, waits for a rebuild or is suspended runs no pass and
//! refuses no commit. The runtime's worker brings it to the head like any other view.
//!
//! The writer lock is held throughout, so nothing here waits for the registry lock, whose
//! holders may wait for the writer. A circuit's lock is waited for at most the pass
//! timeout.

use super::round::{Deltas, PassRan, SharedDelta, failure};
use super::*;
use crate::DeltaSet;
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

/// A circuit whose pass has run for a commit that is not published yet.
struct Advanced {
    cell: Arc<Cell>,
    state: parking_lot::ArcMutexGuard<parking_lot::RawMutex, Slot>,
    ran: PassRan,
}

/// The passes of one commit. The locked circuits drop before what they detached.
struct CommitPass {
    advanced: Vec<Advanced>,
    deferred: DeferredDrops,
    runtime: Arc<Runtime>,
}

impl CommitViewPass for CommitPass {
    fn published(mut self: Box<Self>, snapshot: &Arc<Snapshot>) {
        let _operation = Operation::enter();
        let runtime = self.runtime.clone();
        for Advanced {
            cell,
            mut state,
            ran,
        } in std::mem::take(&mut self.advanced)
        {
            state.circuit.adopt_published(snapshot);
            runtime.finish_pass(&cell, &mut state, ran, &mut self.deferred);
            self.deferred.retired.extend(state.circuit.drain_retired());
        }
        // readers that found a circuit locked look again
        runtime.complete_round();
    }
}

impl Drop for CommitPass {
    fn drop(&mut self) {
        if self.advanced.is_empty() {
            return;
        }
        let _operation = Operation::enter();
        for Advanced {
            cell,
            mut state,
            ran,
        } in std::mem::take(&mut self.advanced)
        {
            drop(ran);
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
    /// commit's changes apply. `false` when it does not get there and runs no pass.
    fn catch_up(
        &self,
        store: &Store,
        cell: &Cell,
        st: &mut Slot,
        base: u64,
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
            self.build(store, cell, st, deferred);
        }
        if cell.info.lock().status_ready() && st.circuit.applied < base {
            // The change feed waits for the writer lock, which this commit holds, so the
            // worker applies changes that are no longer in memory.
            if !store.recent_deltas_reach(st.circuit.applied) {
                self.kick();
                return false;
            }
            self.advance(store, cell, st, &Deltas::default(), deferred);
        }
        cell.info.lock().status_ready() && st.circuit.applied == base
    }
}

/// The refusal of a write by the views of `st`. It names the views and the kind of the
/// failure, and the log has the rest, since the writer may not be allowed to read them.
fn refusal(st: &Slot, code: &str) -> Error {
    let mut names: Vec<_> = st.view_limits.keys().map(|n| format!("{n:?}")).collect();
    names.sort_unstable();
    crate::error(
        "view-maintenance",
        format!(
            "the write was refused: the view {}, maintained at commit with onFailure reject, could not apply it ({code})",
            names.join(", ")
        ),
    )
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
        let mut pass = Box::new(CommitPass {
            advanced: Vec::new(),
            deferred: DeferredDrops::default(),
            runtime,
        });
        let cells: Vec<_> = self
            .at_commit
            .read()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        let until = Instant::now() + self.opts.read().pass_timeout;
        let mut delta = None;
        for cell in cells {
            // A build runs under the circuit's lock, so its status is read first: a
            // commit does not wait for the first evaluation of a view.
            let building = cell.info.lock().status == Status::Building;
            if building && !cell.discarded.load(Ordering::Acquire) {
                continue;
            }
            let reject = cell.schedule == Schedule::Commit { reject: true };
            let Some(mut state) = cell.state.try_lock_arc_until(until) else {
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
            let st = &mut *state;
            if !self.catch_up(store, &cell, st, candidate.base.commit, &mut pass.deferred) {
                pass.deferred.retired.extend(st.circuit.drain_retired());
                continue;
            }
            let delta =
                delta.get_or_insert_with(|| SharedDelta::new(DeltaSet::candidate(candidate)));
            match self.run_pass(st, &delta.delta, delta.predicates.as_ref()) {
                Ok(ran) => pass.advanced.push(Advanced { cell, state, ran }),
                Err(e) => {
                    let (code, message) = failure(&e);
                    if reject {
                        tracing::warn!(
                            target: "sparkles::incr::runtime",
                            "a view maintained at commit refused a write ({code}): {e}"
                        );
                        let refused = refusal(st, &code);
                        discard(&cell, st);
                        pass.deferred.retired.extend(st.circuit.drain_retired());
                        drop(state);
                        self.kick();
                        return Err(refused);
                    }
                    self.fail_as(
                        &cell,
                        st,
                        &e,
                        ("pass-failed".into(), format!("{code}: {message}")),
                        None,
                        &mut pass.deferred,
                    );
                    pass.deferred.retired.extend(st.circuit.drain_retired());
                }
            }
        }
        Ok(pass)
    }
}
