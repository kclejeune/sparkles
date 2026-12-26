//! A round of passes after commits (spec F13 §3.3), with budgets, collection and
//! checkpoints.

use super::*;

use crate::footprint::PredicateIndex;

pub(super) struct SharedDelta {
    pub(super) delta: DeltaSet,
    pub(super) predicates: Option<PredicateIndex>,
    /// the memory of a commit's net changes, returned after them
    _held: Option<MemoryLease>,
}

impl SharedDelta {
    pub(super) fn new(delta: DeltaSet) -> Arc<Self> {
        Self::held(delta, None)
    }

    pub(super) fn held(delta: DeltaSet, held: Option<MemoryLease>) -> Arc<Self> {
        let predicates = PredicateIndex::of(&delta);
        Arc::new(Self {
            delta,
            predicates,
            _held: held,
        })
    }
}

#[derive(Default)]
pub(super) struct Window {
    net: Option<Arc<SharedDelta>>,
    arrangements: crate::ops::ArrangementPool,
    replay: std::sync::Weak<Mutex<Replay>>,
}

pub(super) type Deltas = Mutex<FxHashMap<u64, Window>>;

fn shared_delta(store: &Store, from: u64, deltas: &Deltas, control: &Control) -> Arc<SharedDelta> {
    deltas
        .lock()
        .entry(from)
        .or_default()
        .net
        .get_or_insert_with(|| SharedDelta::new(DeltaSet::read(store, from, control)))
        .clone()
}

/// Readers advancing together share one intermediate transition. A
/// straggler reads its own remaining suffix. No round pins the entire
/// sequence of derived snapshots or waits for a busy cell to catch up.
struct Replay {
    steps: crate::circuit::Steps,
    at: u64,
    last: Option<Arc<SharedDelta>>,
    failed: bool,
}

impl Replay {
    fn open(
        store: &Store,
        from: u64,
        control: &Control,
        deltas: &Deltas,
    ) -> Option<Arc<Mutex<Self>>> {
        let mut cache = deltas.lock();
        let window = cache.entry(from).or_default();
        if let Some(shared) = window.replay.upgrade() {
            return Some(shared);
        }
        let shared = Self::read(store, from, control)?;
        window.replay = Arc::downgrade(&shared);
        Some(shared)
    }

    fn read(store: &Store, from: u64, control: &Control) -> Option<Arc<Mutex<Self>>> {
        let steps = DeltaSet::steps(store, from, control)?;
        Some(Arc::new(Mutex::new(Self {
            steps,
            at: from,
            last: None,
            failed: false,
        })))
    }

    /// The changes after commit `from`. A cancellation or a deadline of `control` fails
    /// only this reader's step, and another reader can go on.
    fn step(&mut self, from: u64, control: &Control) -> ReplayStep {
        if let Some(last) = &self.last
            && last.delta.after == from
        {
            return ReplayStep::Next(last.clone());
        }
        if self.at != from {
            return ReplayStep::Lagged;
        }
        if self.failed {
            return ReplayStep::Failed;
        }
        self.last = None;
        match self.steps.next_with(control) {
            None => ReplayStep::Done,
            Some(Err(Error::Cancelled | Error::Timeout)) => ReplayStep::Failed,
            Some(Err(_)) => {
                self.failed = true;
                ReplayStep::Failed
            }
            Some(Ok(step)) => {
                self.at = step.snapshot.commit;
                let shared = SharedDelta::new(step);
                self.last = Some(shared.clone());
                ReplayStep::Next(shared)
            }
        }
    }
}

enum ReplayStep {
    Next(Arc<SharedDelta>),
    Lagged,
    Failed,
    Done,
}

#[cfg(test)]
thread_local! {
    /// a cancellation flag that the passes of rounds on this thread obey, for tests of a
    /// pass that fails midway
    pub(crate) static PASS_CANCEL: std::cell::RefCell<Option<Arc<std::sync::atomic::AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}

/// The code of a view that cannot be evaluated.
pub(super) const VIEW_FAILED: &str = "view-failed";

/// The message of a view whose evaluation failed for a reason that only the log holds.
const VIEW_FAILED_MESSAGE: &str =
    "the view could not be evaluated; the server's log holds the details";

/// The code and the public message of `e`, which the caller logs.
pub(super) fn failure(e: &Error) -> (String, String) {
    let code = match e {
        Error::Timeout | Error::Cancelled => "pass-timeout",
        Error::BudgetExceeded(_) => "over-budget",
        e if e.code() == at_commit::UNSUPPORTED => at_commit::UNSUPPORTED,
        _ => VIEW_FAILED,
    };
    (code.to_string(), public_failure(e))
}

/// The text of `e` for the status of a view and its readers. An unexpected failure has a
/// fixed message, since its text can name files, and the caller of this function logs it.
pub(super) fn public_failure(e: &Error) -> String {
    if e.is_internal() {
        VIEW_FAILED_MESSAGE.into()
    } else {
        e.to_string()
    }
}

/// A pass that has run and that nobody has been told of.
pub(super) struct PassRan {
    outcome: crate::circuit::ChargedAdvance,
    /// the commit the pass started from
    from: u64,
    took: Duration,
    restricted: bool,
    /// the evidence configuration that a restricted circuit reads under changed
    ev_now_changed: bool,
}

#[derive(Clone, Copy)]
pub(super) enum PassKind {
    Build,
    Advance,
    Skip,
}

/// The commit that a pass runs inside. Its writer's cancellation and deadline end the
/// pass, and a failure is kept here instead of reported, since the commit may still be
/// refused.
pub(super) struct Inside {
    cancellation: sparkles_core::task::Cancellation,
    deadline: Option<Instant>,
    failed: std::cell::RefCell<Option<Error>>,
}

impl Inside {
    pub(super) fn new(o: &sparkles_core::guard::WriteOptions) -> Inside {
        let flag = sparkles_core::task::Cancellation::from_flags(o.cancel.clone());
        Inside {
            cancellation: match &o.cancellation {
                Some(c) => flag.combine(c),
                None => flag,
            },
            deadline: o.deadline,
            failed: Default::default(),
        }
    }

    pub(super) fn has_failed(&self) -> bool {
        self.failed.borrow().is_some()
    }

    /// The failure of the latest catch-up.
    pub(super) fn take_failure(&self) -> Option<Error> {
        self.failed.take()
    }
}

enum CellPass {
    Done,
    Busy,
    Rotated,
}

impl Runtime {
    /// Run one round: attach pending views, build what needs building and advance
    /// every circuit to the store's head. Returns whether anything was done.
    pub fn round(&self, store: &Store) -> bool {
        let _operation = Operation::enter();
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        self.reconcile_outputs(store);
        self.attach_pending(store);
        let (target, cells) = {
            let reg = self.reg.lock();
            (
                reg.target_mode(),
                reg.cells.values().cloned().collect::<Vec<_>>(),
            )
        };
        let deltas = Deltas::default();
        let mut worked = false;
        let mut mode_rotated = false;
        let mut over: Vec<(Arc<Cell>, u64)> = Vec::new();
        let mut busy: Vec<Arc<Cell>> = Vec::new();
        // Process idle cells first so a concurrent pass or live-query build on one
        // circuit cannot delay unrelated views from switching mode and rebuilding.
        let run = |cell: &Arc<Cell>| {
            if self.closed.load(Ordering::Acquire)
                || !self.mode_is_current(target.generation, target.host_seq)
            {
                return (CellPass::Rotated, false);
            }
            let mut worked = false;
            let outcome = self.try_round_cell(store, cell, &target, &deltas, &mut worked);
            (outcome, worked)
        };
        let pool = self.opts.read().pass_pool.clone();
        let parallel =
            cells.len() > 1 || (cells.len() == 1 && self.worker_round.load(Ordering::Acquire));
        let outcomes: Vec<_> = if parallel && let Some(workers) = pool.get() {
            pool.dispatch(workers, self, &cells, run)
        } else {
            cells.iter().map(run).collect()
        };
        for (cell, (outcome, changed)) in cells.iter().zip(outcomes) {
            worked |= changed;
            match outcome {
                CellPass::Done => {
                    let bytes = cell.info.lock().bytes;
                    over.push((cell.clone(), bytes));
                }
                CellPass::Busy => busy.push(cell.clone()),
                CellPass::Rotated => mode_rotated = true,
            }
        }
        if !mode_rotated {
            for cell in busy.drain(..) {
                let outcome = {
                    let Some(st) = self.wait_for_busy_cell(&cell, &target) else {
                        mode_rotated = true;
                        break;
                    };
                    self.round_cell_locked(store, &cell, st, &target, &deltas, &mut worked, true)
                };
                match outcome {
                    CellPass::Done => {
                        let bytes = cell.info.lock().bytes;
                        over.push((cell, bytes));
                    }
                    CellPass::Busy => {}
                    CellPass::Rotated => {
                        mode_rotated = true;
                        break;
                    }
                }
            }
        }
        drop(busy);
        if !mode_rotated {
            self.mark_mode_switched(target.generation);
            let internal: Vec<Arc<InternalCell>> =
                self.reg.lock().internal.values().cloned().collect();
            for cell in &internal {
                if cell.handles.load(Ordering::Acquire) > 0 && self.round_internal(store, cell) {
                    worked = true;
                }
            }
            drop(internal);
            self.collect_internal(store);
        }
        self.budgets(&over);
        drop(over);
        drop(cells);
        self.gc();
        if !mode_rotated && self.publish_outputs(store) {
            worked = true;
        }
        self.settle_builds(&self.reg.lock());
        if !mode_rotated && self.state_root().is_some() {
            let due = self.last_checkpoint.lock().elapsed()
                >= Duration::from_secs(self.opts.read().checkpoint_seconds);
            if due {
                self.checkpoint(store);
            }
        }
        if !self.worker_round.load(Ordering::Acquire) {
            drop(_operation);
            self.complete_round();
        }
        if mode_rotated && !self.closed.load(Ordering::Acquire) {
            self.kick();
        }
        worked
    }

    /// Attach the views maintained at commit and bring them to the head on this thread,
    /// so that a dataset that was just opened maintains and enforces them from its first
    /// write on. A view that fails is suspended as in any other round, and the first
    /// write evaluates one that did not settle within the pass timeout. The caller must
    /// not hold the store's writer.
    pub fn prepare_commit_views(&self, store: &Store) {
        let _operation = Operation::enter();
        if self.is_closed() || !self.has_host() || !self.has_commit_views() {
            return;
        }
        self.attach_where(store, |def| Schedule::of(def).at_commit());
        let cells: Vec<_> = self
            .at_commit
            .read()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        let deltas = Deltas::default();
        let mut over = Vec::new();
        for cell in cells {
            let until = Instant::now() + self.opts.read().pass_timeout;
            while !self.is_closed() {
                let target = self.reg.lock().target_mode();
                let done = self.wait_for_busy_cell(&cell, &target).is_some_and(|st| {
                    let pass = self
                        .round_cell_locked(store, &cell, st, &target, &deltas, &mut false, true);
                    matches!(pass, CellPass::Done)
                });
                if done {
                    break;
                }
                // The mode changed or a replaced state is still being released, so the
                // pass runs again. A view that does not settle is left to the worker, and
                // to a write that comes first.
                if Instant::now() >= until {
                    at_commit::owe_evaluation(&cell);
                    self.kick();
                    break;
                }
                self.refresh_mode();
                std::thread::sleep(Duration::from_millis(1));
            }
            let bytes = cell.info.lock().bytes;
            over.push((cell, bytes));
        }
        self.budgets(&over);
        self.wake_readers();
    }

    fn try_round_cell(
        &self,
        store: &Store,
        cell: &Arc<Cell>,
        target: &TargetMode,
        deltas: &Deltas,
        worked: &mut bool,
    ) -> CellPass {
        let Some(st) = cell.state.try_lock() else {
            return CellPass::Busy;
        };
        self.round_cell_locked(store, cell, st, target, deltas, worked, false)
    }

    fn wait_for_busy_cell<'a>(
        &self,
        cell: &'a Cell,
        target: &TargetMode,
    ) -> Option<parking_lot::MutexGuard<'a, Slot>> {
        loop {
            if self.closed.load(Ordering::Acquire) || self.mode_changed_since(target) {
                return None;
            }
            if let Some(st) = cell.state.try_lock_for(read::WAIT_STEP) {
                #[cfg(test)]
                if let Some(hook) = self.busy_locked_hook.lock().clone() {
                    hook();
                }
                // Hosts can consult the registry while a catalog attach holds it
                // and waits for this cell. Release state before probing the host.
                drop(st);
                if self.mode_changed_since(target) {
                    return None;
                }
                if let Some(st) = cell.state.try_lock() {
                    return (!self.closed.load(Ordering::Acquire)
                        && self.mode_is_current(target.generation, target.host_seq))
                    .then_some(st);
                }
            }
            #[cfg(test)]
            self.busy_waits.fetch_add(1, Ordering::Release);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn round_cell_locked<'a>(
        &self,
        store: &Store,
        cell: &'a Arc<Cell>,
        state: parking_lot::MutexGuard<'a, Slot>,
        target: &TargetMode,
        deltas: &Deltas,
        worked: &mut bool,
        blocking: bool,
    ) -> CellPass {
        // Declare deferred drops first so an unwind releases the state lock before
        // returning retired credit, which may synchronously wake a pool waiter.
        let mut deferred = DeferredDrops::default();
        let mut st = state;
        // Release replaced operators and detached budget leases outside `cell.state`
        // before starting the replacement build so tight shared pools can recycle the
        // freed credit instead of failing with `over-budget`.
        if st.pending_retirement().is_some() {
            return CellPass::Busy;
        }
        if st.mode_gen < target.generation {
            let switched = self.switch_cell(cell, &mut st, target, &mut deferred);
            drop(st);
            drop(std::mem::take(&mut deferred));
            if switched {
                *worked = true;
            }
            if self.closed.load(Ordering::Acquire)
                || !self.mode_is_current(target.generation, target.host_seq)
            {
                return CellPass::Rotated;
            }
            st = if blocking {
                let Some(st) = self.wait_for_busy_cell(cell, target) else {
                    return CellPass::Rotated;
                };
                st
            } else {
                let Some(st) = cell.state.try_lock() else {
                    return CellPass::Busy;
                };
                st
            };
        }

        // Revalidate that no newer mode generation was recorded before starting a build
        // or advance pass under `target`.
        if self.closed.load(Ordering::Acquire)
            || !self.mode_is_current(target.generation, target.host_seq)
            || st.mode_gen < target.generation
        {
            drop(st);
            return CellPass::Rotated;
        }

        if st.pending_retirement().is_some() {
            return CellPass::Busy;
        }
        // Prune departed or explicitly closed live subscribers before admitting
        // a build or advance pass so the first pass uses the exact active ceiling.
        st.prune_dead_subs();
        let status = cell.info.lock().status.clone();
        match status {
            Status::Building => {
                self.build(store, cell, &mut st, None, &mut deferred);
                let c = &mut st.circuit;
                if c.access.is_none()
                    && c.evidence_mask.is_none()
                    && c.evidence_key().is_none()
                    && c.inference.is_none()
                    && c.provenance().is_none()
                    && let Some(snap) = &c.snap
                {
                    deltas
                        .lock()
                        .entry(c.applied)
                        .or_default()
                        .arrangements
                        .share(snap.generation.uid, &mut c.root);
                }
                *worked = true;
            }
            Status::Ready => {
                if self.advance(store, cell, &mut st, deltas, None, &mut deferred) {
                    *worked = true;
                }
            }
            Status::Failed { .. } => {}
        }
        deferred.retired.extend(st.circuit.drain_retired());
        drop(st);
        drop(deferred);
        CellPass::Done
    }

    pub(super) fn control(&self) -> Control {
        let deadline = Some(Instant::now() + self.opts.read().pass_timeout);
        #[cfg(test)]
        if let Some(flag) = PASS_CANCEL.with(|c| c.borrow().clone()) {
            return Control {
                deadline,
                ..Control::with_cancel(flag)
            };
        }
        Control {
            deadline,
            ..Control::none()
        }
    }

    /// The control of one pass, inside a commit or not.
    pub(super) fn control_inside(&self, inside: Option<&Inside>) -> Control {
        let mut control = self.control();
        if let Some(inside) = inside {
            control.cancel = control.cancel.with_sources(inside.cancellation.clone());
            control.deadline = match (control.deadline, inside.deadline) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
        control
    }

    pub(super) fn note_pass(&self, cell: &Cell, st: &Slot, took: Duration, kind: PassKind) {
        self.seen.fetch_max(st.circuit.applied, Ordering::AcqRel);
        let rows = st.circuit.result.total().max(0) as u64;
        let bytes = st.circuit.bytes();
        let published_bytes = st.circuit.published_bytes();
        #[cfg(test)]
        {
            let hook = self.note_pass_hook.lock().clone();
            if let Some(hook) = hook {
                hook(cell);
            }
        }
        let mut info = cell.info.lock();
        info.applied = st.circuit.applied;
        info.publication = support::Publication::capture(&st.circuit);
        info.rows = rows;
        info.bytes = bytes;
        info.published_bytes = published_bytes;
        if matches!(kind, PassKind::Build) {
            if st.circuit.inferred_query.is_some() {
                // The execution plan can contain protected schema constants.
                // Publish only the original plan installed with the query.
                info.whole = if st.circuit.inferred_plan {
                    None
                } else {
                    st.whole_reason(st.circuit.inference.as_deref())
                };
            }
            info.status = Status::Ready;
        }
        if matches!(kind, PassKind::Skip) {
            info.skipped += 1;
            self.counters.skipped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        info.passes += 1;
        info.pass_time += took;
        info.recompute_time += st.circuit.last.recompute;
        self.counters.passes.fetch_add(1, Ordering::Relaxed);
        self.counters
            .pass_ns
            .fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
        self.counters.recompute_ns.fetch_add(
            st.circuit.last.recompute.as_nanos() as u64,
            Ordering::Relaxed,
        );
        let s = took.as_secs_f64();
        let b = PASS_BUCKETS
            .iter()
            .position(|&u| s <= u)
            .unwrap_or(PASS_BUCKETS.len());
        self.counters.pass_hist[b].fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn fail(&self, cell: &Cell, st: &mut Slot, e: &Error, deferred: &mut DeferredDrops) {
        self.fail_at_mode_gen(cell, st, e, None, deferred);
    }

    pub(super) fn fail_at_mode_gen(
        &self,
        cell: &Cell,
        st: &mut Slot,
        e: &Error,
        mode_gen: Option<u64>,
        deferred: &mut DeferredDrops,
    ) {
        self.fail_as(cell, st, e, failure(e), mode_gen, deferred);
    }

    /// Stop the circuit with the status `(code, message)` because of `e`.
    pub(super) fn fail_as(
        &self,
        cell: &Cell,
        st: &mut Slot,
        e: &Error,
        (code, message): (String, String),
        mode_gen: Option<u64>,
        deferred: &mut DeferredDrops,
    ) {
        tracing::warn!(
            target: "sparkles::incr::runtime",
            "a view circuit failed ({code}): {e}"
        );
        st.fail_live_subs(e, deferred);
        st.clear_history();
        st.circuit.clear_state();
        let mut info = cell.info.lock();
        if let Some(generation) = mode_gen {
            info.mode_gen = generation;
        }
        info.rows = 0;
        info.bytes = 0;
        info.status = Status::Failed { code, message };
        // a suspended view owes the commits nothing
        cell.discarded.store(false, Ordering::Release);
    }

    /// [`fail`](Self::fail), or drop the state and leave the failure with the commit that
    /// the pass runs inside.
    fn fail_inside(
        &self,
        cell: &Cell,
        st: &mut Slot,
        e: Error,
        inside: Option<&Inside>,
        deferred: &mut DeferredDrops,
    ) {
        match inside {
            None => self.fail(cell, st, &e, deferred),
            Some(inside) => {
                st.clear_history();
                st.circuit.clear_state();
                *inside.failed.borrow_mut() = Some(e);
            }
        }
    }

    pub(super) fn build(
        &self,
        store: &Store,
        cell: &Cell,
        st: &mut Slot,
        inside: Option<&Inside>,
        deferred: &mut DeferredDrops,
    ) {
        if let Err(e) = at_commit::check_mode(cell, st) {
            self.fail_inside(cell, st, e, inside, deferred);
            return;
        }
        let snap = store.snapshot();
        let before = st.circuit.applied;
        let had_snap = st.circuit.snap.is_some();
        let restricted = st
            .circuit
            .access
            .as_ref()
            .is_some_and(|a| !a.reads_everything());
        let prev_stamp = st.circuit.evidence_stamp();
        let ev_mismatch = had_snap && st.evidence_mismatch(&snap);
        let t0 = Instant::now();
        // a rebuild's change reaches live queries
        match st.evaluate(snap, &self.control_inside(inside)) {
            Ok(change) => {
                self.note_pass(cell, st, t0.elapsed(), PassKind::Build);
                let ev_boundary_crossed = restricted
                    && had_snap
                    && (ev_mismatch || st.circuit.evidence_stamp() != prev_stamp);
                if ev_boundary_crossed {
                    drop(change);
                    st.rebased = false;
                    self.live_budgets_inner(st, true, deferred);
                    self.publish_evidence_reset(st, deferred);
                } else {
                    self.live_budgets(st, deferred);
                    if let Some((c, c_lease)) = change {
                        self.publish(st, before, c, c_lease, true, deferred);
                    }
                    let ev_restricted = restricted && st.circuit.evidence_key().is_some();
                    if std::mem::take(&mut st.rebased) || ev_restricted {
                        st.clear_history();
                    }
                }
            }
            Err(e) => self.fail_inside(cell, st, e, inside, deferred),
        }
        // Only now, after the status, so that a commit during the evaluation waits for it
        // instead of taking it for the view's first.
        cell.discarded.store(false, Ordering::Release);
    }

    pub(super) fn advance(
        &self,
        store: &Store,
        cell: &Cell,
        st: &mut Slot,
        deltas: &Deltas,
        inside: Option<&Inside>,
        deferred: &mut DeferredDrops,
    ) -> bool {
        if !st.alive() {
            return false;
        }
        let from = st.circuit.applied;
        let head = store.snapshot();
        let ev_changed = st.evidence_mismatch(&head);
        if from >= head.commit && !ev_changed {
            return false;
        }
        if from >= head.commit && ev_changed {
            // Managed settings, protection nonces, or availability changed without an RDF
            // commit: rebuild at `head`, clear replay history, and replace subscriber queues
            // with a fresh reset so no superseded events or same-commit replay diffs remain.
            cell.info.lock().status = Status::Building;
            let t0 = Instant::now();
            match st
                .circuit
                .reset_charged(&DeltaSet::at(head), &self.control_inside(inside))
            {
                Ok((c, c_lease)) => {
                    drop(c);
                    drop(c_lease);
                    self.counters.resets.fetch_add(1, Ordering::Relaxed);
                    self.note_pass(cell, st, t0.elapsed(), PassKind::Build);
                    self.live_budgets_inner(st, true, deferred);
                    self.publish_evidence_reset(st, deferred);
                }
                Err(e) => {
                    st.clear_history();
                    self.fail_inside(cell, st, e, inside, deferred);
                    return true;
                }
            }
            return true;
        }
        // the worker's cells share what one of them reads, so no pass's limits end it
        let reading = match inside {
            Some(_) => self.control_inside(inside),
            None => Control::none(),
        };
        // A net diff loses intermediate commits, including an insert followed
        // by a delete. Derive each snapshot only for explicit retention.
        if st.view_limits.values().any(|&(_, keep)| keep > 0) {
            // Another commit can arrive after sampling head, even if it
            // originally appeared to be only one step away.
            #[cfg(test)]
            store.failpoint("view-retention-sampled");
            // Share the ordinary read and old snapshot only when the
            // actual result spans exactly one commit, even if head moved
            // after sampling. Longer runs must expose every transition.
            if !ev_changed && head.commit == from + 1 {
                let shared = shared_delta(store, from, deltas, &reading);
                if shared.delta.complete
                    && shared.delta.snapshot.commit == from + 1
                    && !st.evidence_mismatch(&shared.delta.snapshot)
                    && shared.delta.snapshot.generation.uid == head.generation.uid
                {
                    self.apply_delta(
                        store,
                        cell,
                        st,
                        &shared.delta,
                        shared.predicates.as_ref(),
                        inside,
                        deferred,
                    );
                    return true;
                }
            }
            let Some(mut replay) = (!ev_changed)
                .then(|| Replay::open(store, from, &self.control_inside(inside), deltas))
                .flatten()
            else {
                st.clear_history();
                self.build(store, cell, st, inside, deferred);
                return true;
            };
            loop {
                let at = st.circuit.applied;
                let next = replay.lock().step(at, &self.control_inside(inside));
                match next {
                    ReplayStep::Done => break,
                    ReplayStep::Lagged => {
                        let Some(new) = Replay::read(store, at, &self.control_inside(inside))
                        else {
                            st.clear_history();
                            self.build(store, cell, st, inside, deferred);
                            break;
                        };
                        replay = new;
                        continue;
                    }
                    ReplayStep::Failed => {
                        self.build(store, cell, st, inside, deferred);
                        break;
                    }
                    ReplayStep::Next(step) => self.apply_delta(
                        store,
                        cell,
                        st,
                        &step.delta,
                        step.predicates.as_ref(),
                        inside,
                        deferred,
                    ),
                }
                if !cell.info.lock().status_ready()
                    || self.closed.load(Ordering::Acquire)
                    || st.circuit.applied <= at
                {
                    break;
                }
            }
            return true;
        }
        let shared = shared_delta(store, from, deltas, &reading);
        let d = &shared.delta;
        if d.snapshot.commit <= from {
            return false;
        }
        self.apply_delta(
            store,
            cell,
            st,
            d,
            shared.predicates.as_ref(),
            inside,
            deferred,
        );
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_delta(
        &self,
        store: &Store,
        cell: &Cell,
        st: &mut Slot,
        d: &DeltaSet,
        index: Option<&PredicateIndex>,
        inside: Option<&Inside>,
        deferred: &mut DeferredDrops,
    ) {
        let from = st.circuit.applied;
        if !d.complete {
            // evaluated again: the view is `building` meanwhile (spec F13 §8.4)
            cell.info.lock().status = Status::Building;
        }
        match self.run_pass(st, d, index, inside) {
            Ok(ran) => self.finish_pass(cell, st, ran, deferred),
            Err(e) => {
                self.fail_inside(cell, st, e, inside, deferred);
                return;
            }
        }
        // the pass is applied in memory and not yet checkpointed (a test hook; it must
        // not call the runtime, whose locks the pass holds)
        store.failpoint("view-pass-applied");
        if d.complete && st.circuit.applied > from + 1 && from > 0 && st.views_count() > 0 {
            tracing::debug!(
                target: "sparkles::incr::runtime",
                "a view circuit applied commits {}..={}",
                from + 1,
                st.circuit.applied
            );
        }
        self.live_budgets(st, deferred);
    }

    /// Run one pass over `d` without publishing anything of it. The state is then at the
    /// commit `d` leads to, or has to be cleared after an error.
    pub(super) fn run_pass(
        &self,
        st: &mut Slot,
        d: &DeltaSet,
        index: Option<&PredicateIndex>,
        inside: Option<&Inside>,
    ) -> Result<PassRan> {
        let from = st.circuit.applied;
        let restricted = st
            .circuit
            .access
            .as_ref()
            .is_some_and(|a| !a.reads_everything());
        let prev_stamp = st.circuit.evidence_stamp();
        let ev_changed = st.evidence_mismatch(&d.snapshot);
        let t0 = Instant::now();
        let control = self.control_inside(inside);
        let outcome = st
            .circuit
            .advance_indexed(d, &control, index.map(|i| (i, &self.predicates)));
        let took = t0.elapsed();
        match outcome {
            Ok(outcome) => Ok(PassRan {
                outcome,
                from,
                took,
                restricted,
                ev_now_changed: restricted
                    && (ev_changed || st.circuit.evidence_stamp() != prev_stamp),
            }),
            Err(e) => {
                if restricted {
                    st.clear_history();
                }
                Err(e)
            }
        }
    }

    /// Report a pass that [`run_pass`](Self::run_pass) ran and publish its change.
    pub(super) fn finish_pass(
        &self,
        cell: &Cell,
        st: &mut Slot,
        ran: PassRan,
        deferred: &mut DeferredDrops,
    ) {
        let PassRan {
            outcome,
            from,
            took,
            restricted,
            ev_now_changed,
        } = ran;
        match outcome {
            crate::circuit::ChargedAdvance::Skipped => {
                self.note_pass(cell, st, took, PassKind::Skip);
                let to = st.circuit.applied;
                let max = self.opts.read().history_commits;
                st.remember(from, to, Arc::from(Vec::new()), max);
            }
            crate::circuit::ChargedAdvance::Changed(c, c_lease) => {
                self.note_pass(cell, st, took, PassKind::Advance);
                self.publish(st, from, c, c_lease, false, deferred);
            }
            crate::circuit::ChargedAdvance::Reset(c, c_lease) => {
                self.counters.resets.fetch_add(1, Ordering::Relaxed);
                if from > 0 {
                    tracing::info!(
                        target: "sparkles::incr::runtime",
                        "a view circuit was evaluated again at commit {}: the changes after commit {from} are not all known",
                        st.circuit.applied
                    );
                }
                self.note_pass(cell, st, took, PassKind::Build);
                if ev_now_changed {
                    drop(c);
                    drop(c_lease);
                    self.live_budgets_inner(st, true, deferred);
                    self.publish_evidence_reset(st, deferred);
                } else {
                    self.publish(st, from, c, c_lease, true, deferred);
                    if restricted && st.circuit.evidence_key().is_some() {
                        st.clear_history();
                    }
                }
            }
        }
    }

    /// End the live queries of the circuit whose budget its state passed.
    pub(super) fn live_budgets(&self, st: &mut Slot, deferred: &mut DeferredDrops) {
        self.live_budgets_inner(st, false, deferred);
    }

    pub(super) fn live_budgets_inner(
        &self,
        st: &mut Slot,
        replace: bool,
        deferred: &mut DeferredDrops,
    ) {
        let bytes = st.circuit.bytes();
        let before = st.subs.len();
        st.subs.retain(|s| {
            if bytes <= s.budget {
                return true;
            }
            if let Some(sh) = s.shared.upgrade() {
                let err = LiveEvent::Error {
                    code: "over-budget".into(),
                    message: format!(
                        "the live query's state of {bytes} bytes passed its budget of {} bytes",
                        s.budget
                    ),
                };
                let displaced = if replace {
                    sh.replace_leased(err, None, None)
                } else {
                    sh.push_leased(err, None, None)
                };
                deferred.queued.extend(displaced);
            }
            false
        });
        if st.subs.len() != before {
            st.recompute_local_limit();
        }
    }

    /// Keep the latest moves of an ordered result in the replay history, or forget the
    /// history when they are not known although the result `changed`.
    ///
    /// Moves within one commit are not kept. A read at that commit could start before or
    /// after them, and what the history holds of earlier commits leads to the rows before
    /// them.
    fn remember_moves(st: &mut Slot, from: u64, to: u64, changed: bool, max: usize) {
        if from == to {
            if st.circuit.moves_row_count() != Some(0) {
                st.clear_history();
            }
            return;
        }
        match st.circuit.moves_history_budgeted() {
            Ok(Some((rows, positions, mut lease))) => {
                let part = HistRows {
                    rows: rows.into(),
                    positions: Some(positions.into()),
                };
                st.remember_charged(from, to, part, max, &mut lease);
            }
            Ok(None) if !changed => st.remember(from, to, Arc::from(Vec::new()), max),
            _ => st.clear_history(),
        }
    }

    /// Decode `c` incrementally under a `ScratchLease` for replay history admission.
    /// Returns `Some((rows, lease))` when the decoded diff fits within the circuit's
    /// budget, or `None` after dropping partial rows and releasing scratch.
    #[allow(clippy::type_complexity)]
    fn decode_history_charged(
        st: &Slot,
        c: &Changes,
    ) -> Option<(HistRows, crate::budget::ScratchLease)> {
        let mut lease = st.circuit.scratch_lease();
        let mut decoded = Vec::new();
        if let Some(snap) = &st.circuit.snap {
            for (r, w) in c {
                crate::circuit::reserve_vec_slot(&decoded, &mut lease).ok()?;
                let row = st
                    .circuit
                    .decode_row_budgeted(snap, None, r, &mut lease)
                    .ok()?;
                decoded.push((row, *w));
            }
        }
        let rows = crate::circuit::into_arc_rows(decoded, &mut lease).ok()?;
        Some((HistRows::unordered(rows), lease))
    }

    /// Clone a live diff event's decoded rows into a replay-history entry under an
    /// independent `ScratchLease`, returning `None` when replay cannot coexist with the
    /// already-leased live event.
    #[allow(clippy::type_complexity)]
    fn history_from_diff_charged(
        st: &Slot,
        ev: &LiveEvent,
    ) -> Option<(HistRows, crate::budget::ScratchLease)> {
        let LiveEvent::Diff { removed, added, .. } = ev else {
            return None;
        };
        let mut lease = st.circuit.scratch_lease();
        let mut decoded = Vec::new();
        for (rows, sign) in [(removed.as_ref(), -1i64), (added.as_ref(), 1i64)] {
            for r in rows {
                crate::circuit::reserve_vec_slot(&decoded, &mut lease).ok()?;
                lease
                    .try_reserve(super::super::circuit::decoded_row_bytes(&r.terms))
                    .ok()?;
                let weight = if sign < 0 {
                    (r.count as i64).wrapping_neg()
                } else {
                    r.count as i64
                };
                decoded.push((r.terms.clone(), weight));
            }
        }
        let rows = crate::circuit::into_arc_rows(decoded, &mut lease).ok()?;
        Some((HistRows::unordered(rows), lease))
    }

    /// Clear commit-keyed replay history and replace every live subscriber's queued
    /// events with a fresh `reset` reflecting the circuit's current evidence view.
    fn publish_evidence_reset(&self, st: &mut Slot, deferred: &mut DeferredDrops) {
        st.prune_dead_subs();
        st.clear_history();
        if st.subs.is_empty() {
            return;
        }
        let to = st.circuit.applied;
        let event_rows = st
            .circuit
            .ordered_row_count()
            .unwrap_or_else(|| st.circuit.result.len());
        if event_rows > crate::live::QUEUE_ROWS {
            for s in &mut st.subs {
                if let Some(sh) = s.shared.upgrade() {
                    deferred.queued.extend(sh.mark_overflow());
                    s.last = to;
                    self.counters.live_events.fetch_add(1, Ordering::Relaxed);
                }
            }
            return;
        }
        let (event, mut event_lease) = match st.event_budgeted(true) {
            Ok(pair) => pair,
            Err(e) => {
                st.fail_live_subs(&e, deferred);
                return;
            }
        };
        let shared_lease = st.detach_event_lease(&mut event_lease);
        let stamp = Some(st.circuit.evidence_stamp());
        for s in &mut st.subs {
            if let Some(sh) = s.shared.upgrade() {
                s.last = to;
                deferred.queued.extend(sh.replace_leased(
                    event.clone(),
                    shared_lease.clone(),
                    stamp.clone(),
                ));
                self.counters.live_events.fetch_add(1, Ordering::Relaxed);
            }
        }
        deferred
            .queued
            .push(crate::live::QueuedEvent::new(event, shared_lease));
    }

    /// Send the change `c` from commit `from` to the circuit's commit to the
    /// subscribers, keeping `c` covered by `c_lease` until consumed and dropped.
    pub(super) fn publish(
        &self,
        st: &mut Slot,
        from: u64,
        c: Changes,
        c_lease: crate::budget::ScratchLease,
        reset: bool,
        deferred: &mut DeferredDrops,
    ) {
        st.prune_dead_subs();
        let to = st.circuit.applied;
        if st.subs.is_empty() {
            if st.views_count() == 0 || (reset && c.len() > self.opts.read().reset_rows) {
                drop(c);
                drop(c_lease);
                st.clear_history();
            } else if st.circuit.ordered() {
                let changed = !c.is_empty();
                drop(c);
                drop(c_lease);
                Self::remember_moves(st, from, to, changed || reset, VIEW_HISTORY_COMMITS);
            } else if let Some((rows, mut lease)) = Self::decode_history_charged(st, &c) {
                drop(c);
                drop(c_lease);
                st.remember_charged(from, to, rows, VIEW_HISTORY_COMMITS, &mut lease);
                drop(lease);
            } else {
                drop(c);
                drop(c_lease);
                st.clear_history();
            }
            return;
        }
        let max = self.opts.read().history_commits;
        let reset_rows = self.opts.read().reset_rows;
        let (event, mut event_lease) = if st.circuit.kind == Kind::Ask {
            let delta: i64 = c.iter().map(|x| x.1).sum();
            drop(c);
            drop(c_lease);
            let now = st.circuit.result.total();
            st.remember(from, to, Arc::from(vec![(Vec::new(), delta)]), max);
            if (now - delta > 0) == (now > 0) {
                return;
            }
            (
                LiveEvent::Value {
                    commit: to,
                    from,
                    value: now > 0,
                },
                st.circuit.scratch_lease(),
            )
        } else if reset
            && (c.len() > reset_rows
                || (st.circuit.ordered()
                    && st.circuit.moves_row_count().is_none_or(|n| n > reset_rows)))
        {
            // too large a change, or an order that was not compared with the one before:
            // the subscribers replace their copy
            drop(c);
            drop(c_lease);
            st.clear_history();
            let event_rows = st
                .circuit
                .ordered_row_count()
                .unwrap_or_else(|| st.circuit.result.len());
            if !st.subs.iter().any(|s| {
                s.shared
                    .upgrade()
                    .is_some_and(|sh| !sh.paged && sh.can_accept_rows(event_rows))
            }) {
                for s in &mut st.subs {
                    if let Some(sh) = s.shared.upgrade() {
                        deferred.queued.extend(sh.mark_overflow());
                        s.last = to;
                        self.counters.live_events.fetch_add(1, Ordering::Relaxed);
                    }
                }
                return;
            }
            match st.event_budgeted(true) {
                Ok(pair) => pair,
                Err(e) => {
                    st.fail_live_subs(&e, deferred);
                    return;
                }
            }
        } else if st.circuit.ordered() {
            // the positions come from the window: a row that moves nets out of `c`
            let changed = !c.is_empty();
            drop(c);
            drop(c_lease);
            Self::remember_moves(st, from, to, changed || reset, max);
            let Some(event_rows) = st.circuit.moves_row_count() else {
                return;
            };
            if event_rows == 0 {
                return;
            }
            if !st.subs.iter().any(|s| {
                s.shared
                    .upgrade()
                    .is_some_and(|sh| sh.can_accept_rows(event_rows))
            }) {
                for s in &mut st.subs {
                    if let Some(sh) = s.shared.upgrade() {
                        deferred.queued.extend(sh.mark_overflow());
                        s.last = to;
                        self.counters.live_events.fetch_add(1, Ordering::Relaxed);
                    }
                }
                return;
            }
            match st.moves_event_budgeted(from, to) {
                Ok(Some(pair)) => pair,
                Ok(None) => return,
                Err(e) => {
                    st.fail_live_subs(&e, deferred);
                    return;
                }
            }
        } else {
            if c.is_empty() {
                drop(c);
                drop(c_lease);
                st.remember(from, to, Arc::from(Vec::new()), max);
                return;
            }
            let event_rows = c.len();
            if !st.subs.iter().any(|s| {
                s.shared
                    .upgrade()
                    .is_some_and(|sh| sh.can_accept_rows(event_rows))
            }) {
                if let Some((rows, mut lease)) = Self::decode_history_charged(st, &c) {
                    drop(c);
                    drop(c_lease);
                    st.remember_charged(from, to, rows, max, &mut lease);
                    drop(lease);
                } else {
                    drop(c);
                    drop(c_lease);
                    st.clear_history();
                }
                for s in &mut st.subs {
                    if let Some(sh) = s.shared.upgrade() {
                        deferred.queued.extend(sh.mark_overflow());
                        s.last = to;
                        self.counters.live_events.fetch_add(1, Ordering::Relaxed);
                    }
                }
                return;
            }
            // Build and bound the live event independently of replay history so replay
            // refusal never triggers an unbounded decode, and replay cannot steal the
            // live event's lease.
            let built = st.diff_event_budgeted(from, to, &c);
            drop(c);
            drop(c_lease);
            match built {
                Ok(Some((ev, ev_lease))) => {
                    // Best-effort replay admission while `ev_lease` keeps `ev` covered.
                    if let Some((rows, mut hist_lease)) = Self::history_from_diff_charged(st, &ev) {
                        st.remember_charged(from, to, rows, max, &mut hist_lease);
                        drop(hist_lease);
                    } else {
                        st.clear_history();
                    }
                    (ev, ev_lease)
                }
                Ok(None) => {
                    st.remember(from, to, Arc::from(Vec::new()), max);
                    return;
                }
                Err(e) => {
                    st.clear_history();
                    st.fail_live_subs(&e, deferred);
                    return;
                }
            }
        };
        let shared_lease = st.detach_event_lease(&mut event_lease);
        let stamp = Some(st.circuit.evidence_stamp());
        for s in &mut st.subs {
            if let Some(sh) = s.shared.upgrade() {
                // a diff starts from the subscriber's latest event, which commits that
                // left the result alone may have left behind
                let mut e = event.clone();
                match &mut e {
                    LiveEvent::Diff { from, .. } | LiveEvent::Value { from, .. } => *from = s.last,
                    _ => {}
                }
                s.last = to;
                deferred
                    .queued
                    .extend(sh.push_leased(e, shared_lease.clone(), stamp.clone()));
                self.counters.live_events.fetch_add(1, Ordering::Relaxed);
            }
        }
        // Keep `event` and `shared_lease` alive until outside `cell.state.lock()` so a
        // lease with zero remaining subscribers never releases credit under the mutex.
        deferred
            .queued
            .push(crate::live::QueuedEvent::new(event, shared_lease));
    }

    /// Suspend the views whose circuit passed their budget or the pool's.
    pub(super) fn budgets(&self, cells: &[(Arc<Cell>, u64)]) {
        let mut detached = DeferredDrops::default();
        {
            let mut reg = self.reg.lock();
            // One walk of the catalog gives each cell's contribution and the smallest
            // budget among its views, so a cell whose state fits every view's budget
            // under a pool that is not exceeded costs one lookup, not a catalog scan.
            let mut contributions = FxHashMap::default();
            let mut min_budget: FxHashMap<u64, u64> = FxHashMap::default();
            #[cfg(test)]
            self.budget_scans.fetch_add(1, Ordering::Relaxed);
            for entry in reg.views.values() {
                let Some(cell) = entry.cell.as_ref() else {
                    continue;
                };
                contributions.entry(cell.key).or_insert_with(|| {
                    let info = cell.info.lock();
                    info.bytes.saturating_sub(info.published_bytes)
                });
                min_budget
                    .entry(cell.key)
                    .and_modify(|m| *m = (*m).min(entry.def.memory_bytes))
                    .or_insert(entry.def.memory_bytes);
            }
            let mut state: u64 = contributions.values().sum();
            let pool = self.opts.read().views_memory;
            // the names of each cell's views in catalog order, grouped by a second walk
            // only when some cell has a view to suspend
            let mut groups: Option<FxHashMap<u64, Vec<(String, u64)>>> = None;
            for (cell, bytes) in cells {
                let total = state.saturating_add(self.published_views.load(Ordering::Relaxed));
                let pooled_over = pool.is_some_and(|p| total > p);
                let Some(&smallest) = min_budget.get(&cell.key) else {
                    continue;
                };
                if !pooled_over && *bytes <= smallest {
                    continue;
                }
                let groups = groups.get_or_insert_with(|| {
                    #[cfg(test)]
                    self.budget_scans.fetch_add(1, Ordering::Relaxed);
                    let mut groups: FxHashMap<u64, Vec<(String, u64)>> = FxHashMap::default();
                    for (name, entry) in &reg.views {
                        if let Some(c) = entry.cell.as_ref() {
                            groups
                                .entry(c.key)
                                .or_default()
                                .push((name.clone(), entry.def.memory_bytes));
                        }
                    }
                    groups
                });
                let Some(group) = groups.get_mut(&cell.key) else {
                    continue;
                };
                // Decide every view of the cell before suspending any, in catalog order,
                // and keep the others for a later entry of the same cell.
                let (names, keep): (Vec<_>, Vec<_>) = std::mem::take(group)
                    .into_iter()
                    .partition(|(_, limit)| *bytes > *limit || pooled_over);
                *group = keep;
                for (n, _) in names {
                    let e = reg.views.get_mut(&n).expect("listed");
                    let why = if *bytes > e.def.memory_bytes {
                        format!(
                            "over-budget: its state of {bytes} bytes passed memoryBytes {}",
                            e.def.memory_bytes
                        )
                    } else {
                        format!(
                            "over-budget: the views' state passed --views-memory {}",
                            pool.unwrap_or(0)
                        )
                    };
                    tracing::warn!(target: "sparkles::incr::runtime", "view {n} suspended: {why}");
                    e.suspended = Some(why);
                    if let Some(c) = e.cell.take() {
                        if c.release_view(&n, &mut detached.retired) == 0 {
                            state = state.saturating_sub(contributions.remove(&c.key).unwrap_or(0));
                        }
                        detached.cells.push(c);
                    }
                }
            }
            if !detached.cells.is_empty() {
                self.list_commit_cells(&reg);
            }
        }
        drop(detached);
    }

    /// Drop the circuits nobody uses.
    pub(super) fn gc(&self) {
        let mut deferred = DeferredDrops::default();
        {
            let mut reg = self.reg.lock();
            let mode_gen = reg.mode_gen;
            reg.cells.retain(|_, c| {
                if c.pending.load(Ordering::Acquire) > 0 {
                    return true;
                }
                match c.state.try_lock() {
                    Some(mut st) => {
                        let keep = st.alive();
                        if !keep && st.mode_gen < mode_gen {
                            let boundary =
                                self.seen.load(Ordering::Acquire).max(st.circuit.applied);
                            self.switched.fetch_max(boundary, Ordering::AcqRel);
                        }
                        deferred.retired.extend(st.circuit.drain_retired());
                        if !keep {
                            deferred.cells.push(c.clone());
                        }
                        keep
                    }
                    None => true,
                }
            });
            if reg.cells.is_empty() && reg.internal.is_empty() {
                *self.subscription.lock() = None;
            }
        }
        drop(deferred);
    }

    /// Checkpoint every view whose state moved since its last checkpoint.
    pub fn checkpoint(&self, store: &Store) {
        let _operation = Operation::enter();
        let Some(root) = self.state_root() else {
            return;
        };
        *self.last_checkpoint.lock() = Instant::now();
        let internal: Vec<Arc<InternalCell>> = self.reg.lock().internal.values().cloned().collect();
        self.checkpoint_internal(store, &internal);
        let todo: Vec<(String, Arc<Cell>, u64, Option<String>)> = self
            .reg
            .lock()
            .views
            .iter()
            .filter_map(|(n, e)| {
                Some((
                    n.clone(),
                    e.cell.clone()?,
                    e.checkpointed,
                    e.checkpointed_ev_key.clone(),
                ))
            })
            .collect();
        let live_ev = store.snapshot().evidence_visibility_key();
        for (name, cell, done, done_ev) in todo {
            // under the state lock, which a switch of the inference takes to replace the
            // circuit
            let st = cell.state.lock();
            if cell.info.lock().status != Status::Ready {
                continue;
            }
            let applied = st.circuit.applied;
            let restricted = st
                .circuit
                .access
                .as_ref()
                .is_some_and(|a| !a.reads_everything());
            let circuit_ev = st.circuit.evidence_key().map(str::to_string);
            if restricted && (circuit_ev.as_deref() == Some("unavailable") || circuit_ev != live_ev)
            {
                continue;
            }
            if applied <= done && (!restricted || circuit_ev == done_ev) {
                continue;
            }
            let Some(snap) = st.circuit.snap.clone() else {
                continue;
            };
            let credit = CheckpointCredit(&st.circuit);
            let kind = persist::view_kind(st.circuit.has_fixpoint());
            let r = st.circuit.encode_charged(&snap).and_then(|(body, _lease)| {
                let write = || {
                    persist::write_as(
                        kind,
                        &views::dir(root, &name).join(BRANCH),
                        &persist::Header {
                            dataset: self.dataset,
                            commit: applied,
                            fingerprint: st.fingerprint(
                                cell.key,
                                snap.union_default_graph,
                                circuit_ev.as_deref(),
                            ),
                        },
                        &body,
                        || store.failpoint("view-checkpoint-written"),
                    )
                };
                if self.branch.get().is_some() {
                    store.with_sidecar_write_fence(|_| write())
                } else {
                    write().map(Some)
                }
            });
            drop(credit);
            drop(st);
            match r {
                Ok(None) => continue,
                Ok(Some(())) => {
                    self.counters.checkpoints.fetch_add(1, Ordering::Relaxed);
                    if let Some(e) = self.reg.lock().views.get_mut(&name) {
                        e.checkpointed = applied;
                        e.checkpointed_ev_key = circuit_ev;
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        target: "sparkles::incr::runtime",
                        "view {name}: checkpoint at commit {applied}: {e}")
                }
            }
        }
    }
}

#[cfg(test)]
mod budget_regressions {
    use super::*;

    #[test]
    fn suspension_subtracts_the_original_mutable_contribution() {
        let store = Store::in_memory(Default::default());
        let runtime = Runtime::open(None, store.dataset_id(), RuntimeOptions::default());
        runtime.set_host(Arc::new(OpenHost));
        let large = format!(
            r#"SELECT ?key WHERE {{ BIND(UCASE("{}") AS ?key) }}"#,
            "a".repeat(128 << 10)
        );
        for (name, query) in [
            ("first", large.as_str()),
            ("second", "SELECT ?x WHERE { BIND(1 AS ?x) }"),
        ] {
            runtime.put(&store, name, ViewDef::table(query)).unwrap();
        }
        assert!(runtime.round(&store));
        let cell = |name: &str| runtime.reg.lock().views[name].cell.clone().unwrap();
        let first = cell("first");
        let second = cell("second");
        let pinned = first.state.lock().circuit.version.clone().unwrap();
        let first_bytes = first.info.lock().bytes;
        let (second_bytes, second_published) = {
            let info = second.info.lock();
            (info.bytes, info.published_bytes)
        };
        let publications = runtime.published_views.load(Ordering::Relaxed);
        assert!(publications > 128 << 10);
        runtime.set_options(RuntimeOptions {
            views_memory: Some(second_bytes - second_published + publications - 1),
            ..runtime.options()
        });
        runtime.budgets(&[(first, first_bytes), (second, second_bytes)]);
        for name in ["first", "second"] {
            assert!(
                matches!(
                    runtime.get(&store, name).unwrap().state,
                    ViewState::Suspended { .. }
                ),
                "{name}"
            );
        }
        drop(pinned);
    }

    #[test]
    fn a_failed_definition_write_keeps_the_previous_limit_and_pending_pass() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::in_memory(Default::default());
        let runtime = Runtime::open(
            Some(root.path().to_path_buf()),
            store.dataset_id(),
            RuntimeOptions::default(),
        );
        runtime.set_host(Arc::new(OpenHost));
        let query = "SELECT ?s WHERE { ?s <urn:p> ?o }";
        let def = ViewDef::table(query);
        runtime.put(&store, "items", def.clone()).unwrap();
        runtime.round(&store);
        sparkles_core::sparql::update::update(
            &store,
            "INSERT DATA { <urn:new> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        let cell = runtime.reg.lock().views["items"].cell.clone().unwrap();
        let path = views::dir(root.path(), "items").join("view.json");
        let original = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        store.set_failpoint(
            "view-definition-writing",
            Some(Arc::new(move |_| {
                // A round that already copied this cell cannot observe a staged limit.
                assert!(cell.state.try_lock().is_none());
            })),
        );
        let mut replacement = def.clone();
        replacement.memory_bytes = 1;
        assert!(runtime.put(&store, "items", replacement).is_err());
        store.set_failpoint("view-definition-writing", None);
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(path, original).unwrap();
        assert!(runtime.round(&store));
        let after = runtime.get(&store, "items").unwrap();
        assert_eq!(after.definition.memory_bytes, def.memory_bytes);
        assert_eq!(after.rows, 1);
        assert!(matches!(after.state, ViewState::Current));
    }
}

#[test]
fn aligned_retainers_share_a_transition_and_lagged_readers_replay_their_suffix() {
    use sparkles_core::sparql::{QueryOptions, update::update};
    use sparkles_core::store::StoreOptions;
    let store = Store::in_memory(StoreOptions::default());
    let at = store.snapshot().commit;
    for verb in ["INSERT", "DELETE", "INSERT"] {
        update(
            &store,
            &format!("{verb} DATA {{ <urn:s> <urn:p> <urn:o> }}"),
            &QueryOptions::default(),
        )
        .unwrap();
    }
    let cache = Deltas::default();
    let a = Replay::open(&store, at, &Control::none(), &cache).unwrap();
    let b = Replay::open(&store, at, &Control::none(), &cache).unwrap();
    let ReplayStep::Next(one) = a.lock().step(at, &Control::none()) else {
        panic!()
    };
    let ReplayStep::Next(shared) = b.lock().step(at, &Control::none()) else {
        panic!()
    };
    assert!(Arc::ptr_eq(&one, &shared));
    assert_eq!(one.delta.added.len(), 1);
    let ReplayStep::Next(two) = a.lock().step(at + 1, &Control::none()) else {
        panic!()
    };
    assert_eq!(two.delta.removed.len(), 1);
    assert!(matches!(
        a.lock().step(at + 2, &Control::none()),
        ReplayStep::Next(_)
    ));
    assert!(matches!(
        b.lock().step(at + 1, &Control::none()),
        ReplayStep::Lagged
    ));
    let b = Replay::read(&store, at + 1, &Control::none()).unwrap();
    let ReplayStep::Next(again) = b.lock().step(at + 1, &Control::none()) else {
        panic!()
    };
    assert_eq!(two.delta.removed, again.delta.removed);
    assert!(matches!(
        b.lock().step(at + 2, &Control::none()),
        ReplayStep::Next(_)
    ));
    assert!(matches!(
        b.lock().step(at + 3, &Control::none()),
        ReplayStep::Done
    ));
}

/// The status of a view keeps the text of an error that a caller can act on. The text of
/// an unexpected failure can name files, so it is only in the log.
#[test]
fn unexpected_failures_have_a_fixed_message() {
    let marker = "/srv/marker-secret/gen-0001/pos.dat: Permission denied (os error 13)";
    for e in [
        Error::Io(std::io::Error::other(marker)),
        Error::Corrupt(marker.into()),
        crate::error("view-failed", marker),
    ] {
        let (code, message) = failure(&e);
        assert_eq!(code, "view-failed");
        assert_eq!(
            message,
            "the view could not be evaluated; the server's log holds the details"
        );
    }
    let (code, message) = failure(&Error::NotFound("no principal team".into()));
    assert_eq!(code, "view-failed");
    assert!(message.contains("no principal team"), "{message}");
}
