//! The output of `graph` views (spec F13 §2.3): reserving a view's named graph,
//! writing the circuit's changes into it after each round, and declassification.
//!
//! A round first advances the circuits, which read the store as any query does. It then
//! writes what changed of every graph view in one `view` commit, so a reader sees the
//! outputs of one round together. The writes are made with the capability of the views
//! owner of the managed-graph registry, and every other write of a reserved graph is
//! refused with `view-graph`.
//!
//! A view's principal never reads the view's own output, so its commit does not make it
//! run again. What the graph holds is known by the table of the circuit that was last
//! written. After a restart, a rebuild or a gap in the circuit's history the whole
//! result is compared with the graph.
//!
//! Locks are taken in the order `publish`, `reg`, `Cell::state`, and the store's writer
//! is never awaited while `reg` or `Cell::state` is held.
//!
//! What runs under `publish` can return memory to the pool of the queries, as a commit
//! does that maintains views, and the pool then calls a waiter back on the same thread.
//! The callback may change a view and wait for `publish`, so every holder of the lock
//! defers the callbacks until it has released it.

use super::*;
use rustc_hash::FxHashSet;
use sparkles_core::commit::CommitKind;
use sparkles_core::guard::WriteOptions;
use sparkles_core::id::Id;
use sparkles_core::index::Perm;
use sparkles_core::managed::OwnerKind;
use sparkles_core::sparql::viewsvc::ViewTable;
use sparkles_core::store::{Chunk, Snapshot, WriteTxn};
use sparkles_core::view_contract::graphs::{self, ViewGraphs};

/// How often a round compares a result again when a compaction renumbered the terms, or
/// another owner changed the managed-graph registry, before its commit.
const ATTEMPTS: usize = 4;
/// How many commits of a view's output in a row may run out of time before the view is
/// suspended. Waiting for another writer does not count.
const TIMEOUTS: u32 = 3;
/// Rows between two checks of a comparison's deadline.
const CHECK_ROWS: usize = 1024;

/// The code of a view that waits for `declassify`.
pub(super) const DECLASSIFY: &str = "declassify-required";

/// What a view last wrote to its graph.
#[derive(Default)]
pub(super) struct Output {
    held: Option<Held>,
    /// the `view` commit that last changed the graph
    pub(super) commit: Option<u64>,
    /// a write is in progress or failed, so the graph may hold something else than
    /// `held` says and the next round compares the whole result
    unsure: bool,
    /// counts the calls of [`forget`](Self::forget), so that a write in progress during
    /// one does not record what it wrote
    epoch: u64,
    /// the commits in a row that ran out of time
    timeouts: u32,
}

#[derive(Clone)]
struct Held {
    cell: Weak<Cell>,
    table: Weak<ViewTable>,
    at: u64,
}

impl Output {
    /// The circuit commit whose rows the graph holds.
    pub(super) fn at(&self) -> Option<u64> {
        self.held.as_ref().map(|h| h.at)
    }

    /// Compare the whole result with the graph on the next round.
    pub(super) fn forget(&mut self) {
        self.held = None;
        self.unsure = true;
        self.epoch += 1;
        self.timeouts = 0;
    }
}

/// The access that view `name` reads with: its principal's, without the graph it writes.
pub(super) fn view_access(
    host: &dyn Host,
    name: &str,
    def: &ViewDef,
) -> Result<Option<Arc<GraphAccess>>> {
    let access = host.access(def.principal.as_deref())?;
    let Some(graph) = def.output_graph(name) else {
        return Ok(access);
    };
    let mut own = access.map_or_else(GraphAccess::all, |a| (*a).clone());
    own.read = own.read.without_pattern(&graph);
    Ok(Some(Arc::new(own)))
}

/// Compile `q` for the table view or live query, or for the graph view named `graph`.
pub(super) fn compile_for(
    q: &Query,
    graph: Option<&str>,
    whole: Option<&str>,
) -> Result<crate::Compiled> {
    match graph {
        Some(name) => crate::compile::compile_graph(q, name, whole),
        None => compile(q, whole),
    }
}

/// Whether a template mints a node per solution, whose identity in a graph view only the
/// maintained circuit gives.
pub(super) fn mints(q: &Query) -> bool {
    use spargebra::term::TermPattern;
    matches!(q, Query::Construct { template, .. } if template.iter().any(|t| {
        matches!(t.subject, TermPattern::BlankNode(_)) || matches!(t.object, TermPattern::BlankNode(_))
    }))
}

/// The refusal of an undeclassified graph view on a dataset that restricts reads.
pub(super) fn declassify_error() -> Error {
    crate::error(
        DECLASSIFY,
        "the policy restricts reads, so a graph view needs declassify true",
    )
}

/// [`declassify_error`] as the reason of a suspension.
pub(super) fn declassify_reason() -> String {
    output_reason(&declassify_error())
}

/// The changes of one view's graph, computed without the store's writer.
enum Change {
    /// the net rows since the commit that the graph holds
    Rows(Vec<(Vec<Option<Term>>, i64)>),
    /// the difference between the whole result and the graph at `snap`
    Compared {
        version: Arc<ViewVersion>,
        snap: Arc<Snapshot>,
        /// the positions of the rows to insert, in order (`None`: every row)
        adds: Option<Vec<u32>>,
        removes: Vec<[Id; 4]>,
    },
}

impl Change {
    fn is_empty(&self) -> bool {
        match self {
            Change::Rows(rows) => rows.is_empty(),
            Change::Compared {
                version,
                adds,
                removes,
                ..
            } => {
                removes.is_empty()
                    && adds
                        .as_ref()
                        .map_or_else(|| version.table.is_empty(), Vec::is_empty)
            }
        }
    }

    fn inserts(&self) -> bool {
        match self {
            Change::Rows(rows) => rows.iter().any(|(_, w)| *w > 0),
            Change::Compared { version, adds, .. } => adds
                .as_ref()
                .map_or_else(|| !version.table.is_empty(), |a| !a.is_empty()),
        }
    }
}

/// A graph view whose circuit is ready, with what the round writes for it.
struct Pending {
    name: String,
    revision: Arc<()>,
    /// the evaluation whose result this is
    build: ViewBuild,
    graph: String,
    declassified: bool,
    cell: Arc<Cell>,
    epoch: u64,
    table: Weak<ViewTable>,
    at: u64,
    change: Option<Change>,
    changed: bool,
    /// covers `change` until it is written
    _lease: crate::budget::ScratchLease,
}

impl Runtime {
    /// Whether view `name` can have a reserved graph: it is defined as a graph view, or
    /// its definition cannot be read.
    pub(super) fn is_graph_view(&self, name: &str) -> bool {
        self.reg
            .lock()
            .views
            .get(name)
            .is_some_and(|e| e.def.is_graph() || e.failed.is_some())
    }

    /// Reserve the output graph of `def` for view `name`, which keeps the graph it had
    /// until [`Self::keep_output`]. Returns the view graphs as they were, for
    /// [`Self::restore_output`]. The caller holds `publish`.
    pub(super) fn reserve_output(
        &self,
        store: &Store,
        name: &str,
        def: &ViewDef,
        graph: &str,
    ) -> Result<ViewGraphs> {
        let refuse = |why: String| Err(crate::error("view-graph", why));
        store.check_writable_role()?;
        graphs::repair(store)?;
        if let Some(owner) = store
            .managed_snapshot()?
            .and_then(|s| s.graphs.owner_of(graph))
            && owner != OwnerKind::Views
        {
            return refuse(format!("graph <{graph}> belongs to the {owner} profile"));
        }
        let mark = !def.declassifies() && def.branches.iter().any(|b| b != BRANCH);
        if !def.declassifies() {
            self.unreplicated(store)?;
        }
        let (before, _) = graphs::read(store)?;
        // A reservation that a crash left behind does not show that the view wrote the
        // graph. The one of a definition that cannot be read is all that is known of it.
        let wrote = self.reg.lock().views.get(name).is_some_and(|e| {
            e.failed.is_some() || e.def.output_graph(name).as_deref() == Some(graph)
        });
        let fresh = before.view_of(graph) != Some(name) || !wrote;
        graphs::update(store, |g| g.reserve(name, graph))?;
        if fresh {
            // No other writer reaches the graph any more. One that holds data already is
            // not taken over, since the view would delete what it does not produce.
            let taken = Self::holds_data(store, graph);
            if !matches!(taken, Ok(false)) {
                self.restore_output(store, name, graph, &before);
                taken?;
                return refuse(format!(
                    "graph <{graph}> already holds data; clear it, or name another graph"
                ));
            }
        }
        // a branch cannot change the dataset's record of marks, so main marks the graph
        // before the first branch writes it
        if mark {
            let marked = graphs::update(store, |g| {
                g.mark(graph);
                Ok(())
            });
            if let Err(e) = marked {
                self.restore_output(store, name, graph, &before);
                return Err(e);
            }
        }
        Ok(before)
    }

    /// Record `graph` again as `before` did, after a definition of view `name` that did
    /// not take effect and so wrote nothing. The caller has held `publish` since.
    pub(super) fn restore_output(
        &self,
        store: &Store,
        name: &str,
        graph: &str,
        before: &ViewGraphs,
    ) {
        self.record_output(store, name, |g| g.restore(graph, before));
    }

    /// Release the graphs of view `name` other than `graph`, which its installed
    /// definition writes. The caller holds `publish`.
    pub(super) fn keep_output(&self, store: &Store, name: &str, graph: Option<&str>) {
        self.record_output(store, name, |g| g.keep(name, graph));
    }

    /// Change the record of view graphs to follow the installed definitions. The next
    /// round reconciles them when it cannot be changed now.
    fn record_output(&self, store: &Store, name: &str, change: impl Fn(&mut ViewGraphs)) {
        let r = graphs::update(store, |g| {
            change(g);
            Ok(())
        });
        if let Err(e) = r {
            self.reconciled.store(false, Ordering::Release);
            tracing::warn!(
                target: "sparkles::incr::runtime",
                "view {name}: its former output graph is not released yet: {e}"
            );
            self.kick();
        }
    }

    /// Whether `graph` holds a triple on main or on a listed branch.
    fn holds_data(store: &Store, graph: &str) -> Result<bool> {
        let holds = |s: &Store| -> Result<bool> {
            let snap = s.snapshot();
            match snap.lookup_iri(graph) {
                Some(g) => Ok(snap.count(Perm::Gspo, &[g.0])? > 0),
                None => Ok(false),
            }
        };
        if holds(store)? {
            return Ok(true);
        }
        for id in store.listed_branch_ids() {
            let branch = store.upstream_store(id)?;
            if holds(&branch)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Refuse undeclassified output while replicas follow the dataset. A replica gets the
    /// output graph's commits and not the dataset's record of marks.
    fn unreplicated(&self, store: &Store) -> Result<()> {
        if store.replication_file().followers.is_empty() {
            return Ok(());
        }
        Err(crate::error(
            DECLASSIFY,
            "replicas follow the dataset and would not restrict the view's graph; define the view with declassify true",
        ))
    }

    /// Release the graphs that no definition writes, after repairing a change that a crash
    /// interrupted. A graph stays reserved while its view's definition cannot be read.
    /// Runs on main before the first round, and again after a change that failed.
    pub(super) fn reconcile_outputs(&self, store: &Store) {
        if self.reconciled.load(Ordering::Acquire)
            || store.is_branch()
            || store.check_writable_role().is_err()
        {
            return;
        }
        QueryPool::with_deferred_release_wakes(|| self.reconcile_serialized(store));
    }

    fn reconcile_serialized(&self, store: &Store) {
        let _operation = Operation::enter();
        let _serial = self.publish.lock();
        // the graph each view writes, `None` when its definition is not known
        let known: FxHashMap<String, Option<Option<String>>> = {
            let reg = self.reg.lock();
            // the names of definitions that cannot be read are unknown
            if reg.writable().is_err() {
                return;
            }
            reg.views
                .iter()
                .map(|(name, e)| {
                    let output = e.failed.is_none().then(|| e.def.output_graph(name));
                    (name.clone(), output)
                })
                .collect()
        };
        let done = graphs::update(store, |g| {
            g.release_where(|view, graph| match known.get(view) {
                None => true,
                Some(None) => false,
                Some(Some(output)) => output.as_deref() != Some(graph),
            });
            Ok(())
        });
        match done {
            Ok(_) => self.reconciled.store(true, Ordering::Release),
            Err(e) => tracing::warn!(
                target: "sparkles::incr::runtime",
                "the record of view graphs could not be brought up to date: {e}"
            ),
        }
    }

    /// Suspend view `name` with `reason` while it is the installation `revision`.
    fn suspend_output(&self, name: &str, revision: &Arc<()>, reason: String) {
        let mut deferred = DeferredDrops::default();
        {
            let mut reg = self.reg.lock();
            let Some(e) = reg
                .views
                .get_mut(name)
                .filter(|e| Arc::ptr_eq(&e.revision, revision))
            else {
                return;
            };
            tracing::warn!(target: "sparkles::incr::runtime", "view {name} suspended: {reason}");
            e.suspend(name, reason, &mut deferred);
        }
        Operation::after(move || drop(deferred));
    }

    /// Suspend every graph view without `declassify`, on main and on the open branches,
    /// whether or not it has written its graph. The host calls it before a policy that
    /// restricts reads takes effect. A view that attaches or writes later asks the host
    /// itself. Returns the names of the views it suspended.
    pub fn suspend_undeclassified(&self) -> Vec<String> {
        let _operation = Operation::enter();
        let mut deferred = DeferredDrops::default();
        let mut names = Vec::new();
        {
            let mut reg = self.reg.lock();
            for (name, e) in reg.views.iter_mut() {
                if e.def.is_graph() && !e.def.declassifies() && e.suspended.is_none() {
                    e.suspend(name, declassify_reason(), &mut deferred);
                    names.push(name.clone());
                }
            }
        }
        Operation::after(move || drop(deferred));
        let followers: Vec<_> = self
            .followers
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        for f in followers {
            names.extend(f.suspend_undeclassified());
        }
        names.sort();
        names.dedup();
        names
    }

    /// Stop the first evaluation of view `name`, or its rebuild: a view that is still
    /// building is suspended as `cancelled` until it is rebuilt. With `build`, only while
    /// that evaluation goes on, and not a later one of the view. Returns whether it was
    /// suspended, after which no round writes its graph. A round that is already
    /// committing the graph finishes first.
    pub fn cancel_build(&self, name: &str, build: Option<&ViewBuild>) -> Result<bool> {
        let _operation = Operation::enter();
        let mut deferred = DeferredDrops::default();
        let cancelled = loop {
            let mut reg = self.reg.lock();
            let (info, asked) = {
                let e = reg.view(name)?;
                // a build that ended goes on no more, also while the view is evaluated
                // again under another mode
                let asked = e.build.ended().is_none() && build.is_none_or(|b| b.is(&e.build));
                (self.info(name, e, 0, &reg), asked)
            };
            let building = info.state == ViewState::Building && asked;
            if building && info.output_graph.is_some() && self.committing.load(Ordering::Acquire) {
                drop(reg);
                drop(self.publish.lock());
                continue;
            }
            if building {
                let e = reg.views.get_mut(name).expect("found above");
                e.suspend(
                    name,
                    "cancelled: its evaluation was cancelled".into(),
                    &mut deferred,
                );
            }
            break building;
        };
        Operation::after(move || drop(deferred));
        if cancelled {
            self.gc();
            self.kick();
        }
        Ok(cancelled)
    }

    /// Write what the round changed of every graph view, in one commit. Returns whether
    /// it committed.
    pub(super) fn publish_outputs(&self, store: &Store) -> bool {
        let any = self
            .reg
            .lock()
            .views
            .values()
            .any(|e| e.def.is_graph() && e.cell.is_some());
        if !any || store.check_writable_role().is_err() {
            return false;
        }
        QueryPool::with_deferred_release_wakes(|| self.publish_serialized(store))
    }

    /// [`publish_outputs`](Self::publish_outputs) under `publish`.
    fn publish_serialized(&self, store: &Store) -> bool {
        let _operation = Operation::enter();
        let _serial = self.publish.lock();
        for _ in 0..ATTEMPTS {
            if self.is_closed() {
                return false;
            }
            let mut pending = self.pending_outputs(store);
            pending.retain(|p| match self.admit_output(store, p) {
                Ok(()) => true,
                Err(e) => {
                    self.suspend_output(&p.name, &p.revision, output_reason(&e));
                    false
                }
            });
            if pending.is_empty() {
                return false;
            }
            match self.commit_outputs(store, &mut pending) {
                Ok(Written::Done(seq, committing)) => {
                    if seq.is_some() {
                        store.failpoint("view-graph-committed");
                    }
                    self.record_outputs(pending, seq, committing.is_some());
                    // a cancellation that waited now finds the views built
                    drop(committing);
                    return seq.is_some();
                }
                Ok(Written::Again) => {}
                // another write held the store: the next round compares again
                Ok(Written::Busy) => break,
                Err((view, e @ (Error::Timeout | Error::Cancelled))) => {
                    self.note_timeout(&pending, view.as_deref(), &e);
                    break;
                }
                Err((view, e)) => {
                    let why = output_reason(&e);
                    for p in pending
                        .iter()
                        .filter(|p| view.as_ref().is_none_or(|v| *v == p.name))
                    {
                        self.suspend_output(&p.name, &p.revision, why.clone());
                    }
                    if view.is_none() {
                        return false;
                    }
                }
            }
        }
        self.kick();
        false
    }

    /// Count a commit that ran out of time against the view `view`, or against every view
    /// it would have written, and suspend those that did so [`TIMEOUTS`] times in a row.
    fn note_timeout(&self, pending: &[Pending], view: Option<&str>, e: &Error) {
        let mut over = Vec::new();
        {
            let mut reg = self.reg.lock();
            for p in pending
                .iter()
                .filter(|p| p.change.is_some() && view.is_none_or(|v| v == p.name))
            {
                if let Some(e) = reg
                    .views
                    .get_mut(&p.name)
                    .filter(|e| Arc::ptr_eq(&e.revision, &p.revision))
                    .filter(|e| e.output.epoch == p.epoch)
                {
                    e.output.timeouts += 1;
                    if e.output.timeouts >= TIMEOUTS {
                        over.push(p);
                    }
                }
            }
        }
        for p in over {
            self.suspend_output(&p.name, &p.revision, output_reason(e));
        }
    }

    /// Whether every view that `pending` changes is still installed and running as it was
    /// when its change was computed.
    fn still_pending(reg: &Registry, pending: &[Pending]) -> bool {
        pending.iter().filter(|p| p.change.is_some()).all(|p| {
            reg.views.get(&p.name).is_some_and(|e| {
                Arc::ptr_eq(&e.revision, &p.revision)
                    && e.suspended.is_none()
                    && e.output.epoch == p.epoch
            })
        })
    }

    /// Decide to commit `pending`, unless a view was cancelled, suspended or replaced
    /// meanwhile. Until the returned guard is dropped a cancellation waits for the round,
    /// so the guard is held until the views show the commit.
    fn begin_commit(&self, pending: &[Pending]) -> Option<Committing<'_>> {
        let reg = self.reg.lock();
        if !Self::still_pending(&reg, pending) {
            return None;
        }
        self.committing.store(true, Ordering::Release);
        Some(Committing(&self.committing))
    }

    /// The graph views whose circuits are ready, each with the changes of its graph.
    fn pending_outputs(&self, store: &Store) -> Vec<Pending> {
        struct Candidate {
            name: String,
            revision: Arc<()>,
            build: ViewBuild,
            graph: String,
            declassified: bool,
            cell: Arc<Cell>,
            held: Option<Held>,
            epoch: u64,
            unsure: bool,
        }
        let candidates: Vec<Candidate> = {
            let mut reg = self.reg.lock();
            reg.views
                .iter_mut()
                .filter_map(|(name, e)| {
                    if e.suspended.is_some() || e.error.is_some() {
                        return None;
                    }
                    let graph = e.def.output_graph(name)?;
                    let cell = e.cell.clone()?;
                    let unsure = std::mem::replace(&mut e.output.unsure, true);
                    let held = e
                        .output
                        .held
                        .clone()
                        .filter(|_| !unsure)
                        .filter(|h| std::ptr::eq(h.cell.as_ptr(), Arc::as_ptr(&cell)));
                    Some(Candidate {
                        name: name.clone(),
                        revision: e.revision.clone(),
                        build: e.build.clone(),
                        graph,
                        declassified: e.def.declassifies(),
                        cell,
                        held,
                        epoch: e.output.epoch,
                        unsure,
                    })
                })
                .collect()
        };
        let mut out = Vec::with_capacity(candidates.len());
        for c in candidates {
            let read = {
                let st = c.cell.state.lock();
                let ready = c.cell.info.lock().status_ready();
                let version = st
                    .circuit
                    .version
                    .clone()
                    .filter(|v| ready && v.commit == st.circuit.applied);
                version.map(|version| {
                    let same = c.held.as_ref().is_some_and(|h| {
                        std::ptr::eq(h.table.as_ptr(), Arc::as_ptr(&version.table))
                    });
                    let rows = match &c.held {
                        Some(h) if !same => st.history_since_budgeted(h.at),
                        _ => None,
                    };
                    (version, same, rows, st.circuit.scratch_lease())
                })
            };
            let Some((version, same, rows, mut lease)) = read else {
                // no attempt was made, so the graph still holds what it did
                let mut reg = self.reg.lock();
                if let Some(e) = reg
                    .views
                    .get_mut(&c.name)
                    .filter(|e| Arc::ptr_eq(&e.revision, &c.revision))
                    .filter(|e| e.output.epoch == c.epoch)
                {
                    e.output.unsure = c.unsure;
                }
                continue;
            };
            let (change, lease) = if same {
                (Ok(None), lease)
            } else if let Some((rows, held)) = rows {
                (Ok(Some(Change::Rows(rows))), held)
            } else {
                let compared = compare(
                    version.clone(),
                    &c.graph,
                    store.snapshot(),
                    &self.control(),
                    &mut lease,
                );
                (compared.map(Some), lease)
            };
            match change {
                Ok(change) => out.push(Pending {
                    name: c.name,
                    revision: c.revision,
                    build: c.build,
                    graph: c.graph,
                    declassified: c.declassified,
                    cell: c.cell,
                    epoch: c.epoch,
                    table: Arc::downgrade(&version.table),
                    at: version.commit,
                    change: change.filter(|c| !c.is_empty()),
                    changed: false,
                    _lease: lease,
                }),
                Err(e) => self.suspend_output(&c.name, &c.revision, output_reason(&e)),
            }
        }
        out
    }

    /// Check that view `p` may write its graph, and mark the graph before the first
    /// undeclassified triple enters it.
    fn admit_output(&self, store: &Store, p: &Pending) -> Result<()> {
        if p.change.is_none() {
            return Ok(());
        }
        let restricted = || {
            if self.host_or_open().restricts_reads() {
                return Err(declassify_error());
            }
            Ok(())
        };
        if !store.is_branch() {
            let reserved = graphs::read(store)?.0;
            if reserved.view_of(&p.graph) != Some(p.name.as_str()) {
                // the definition came without the record, as from an older copy
                let def = self.reg.lock().view(&p.name)?.def.clone();
                self.reserve_output(store, &p.name, &def, &p.graph)?;
            }
        }
        if p.declassified {
            return Ok(());
        }
        restricted()?;
        if !p.change.as_ref().is_some_and(Change::inserts) {
            return Ok(());
        }
        let marked = |s: &Store| -> Result<bool> {
            Ok(s.undeclassified_view_graphs()?
                .iter()
                .any(|g| **g == *p.graph))
        };
        if !marked(store)? {
            if store.is_branch() {
                return Err(crate::error(
                    DECLASSIFY,
                    "the dataset does not restrict the view's graph; define the view again",
                ));
            }
            graphs::update(store, |g| {
                g.mark(&p.graph);
                Ok(())
            })?;
        }
        // A policy or a replica that arrived before the mark is seen here, and one that
        // arrives later sees the mark.
        self.unreplicated(store)?;
        restricted()
    }

    /// Apply every pending change in one transaction. An error names the view it is
    /// about, or none when it is about the commit.
    fn commit_outputs<'a>(
        &'a self,
        store: &Store,
        pending: &mut [Pending],
    ) -> std::result::Result<Written<'a>, (Option<String>, Error)> {
        if pending.iter().all(|p| p.change.is_none()) {
            return Ok(Written::Done(None, None));
        }
        let whole = |e| (None, e);
        let options = WriteOptions {
            message: Some(message(pending).into()),
            author: Some(graphs::PRINCIPAL.into()),
            deadline: self.control().deadline,
            ..WriteOptions::default()
        };
        let registry = store.managed_generation();
        let capability = store
            .managed_writer(OwnerKind::Views, uuid::Uuid::new_v4())
            .map_err(whole)?;
        let patience = self.opts.read().pass_timeout / 2;
        let asked = Instant::now();
        let mut txn = match store.try_write_with(CommitKind::View, options) {
            Ok(txn) => txn,
            Err(Error::Timeout | Error::WriterBusy | Error::Cancelled) => {
                return Ok(Written::Busy);
            }
            Err(e) => return Err(whole(e)),
        };
        // the time that is left would be too short through no fault of the views
        if asked.elapsed() > patience {
            return Ok(Written::Busy);
        }
        txn.set_managed(capability).map_err(whole)?;
        store.failpoint("view-graph-writing");
        if !Self::still_pending(&self.reg.lock(), pending) {
            return Ok(Written::Again);
        }
        let uid = txn.base().generation.uid;
        let renumbered = pending.iter().any(|p| {
            matches!(&p.change, Some(Change::Compared { snap, .. }) if snap.generation.uid != uid)
        });
        if renumbered {
            return Ok(Written::Again);
        }
        for p in pending.iter_mut() {
            let Some(change) = &p.change else { continue };
            p.changed = apply(&mut txn, &p.graph, change).map_err(|e| (Some(p.name.clone()), e))?;
        }
        if !txn.is_dirty() {
            txn.discard_terms().map_err(whole)?;
            return Ok(Written::Done(None, None));
        }
        store.failpoint("view-graph-applied");
        let Some(committing) = self.begin_commit(pending) else {
            txn.discard_terms().map_err(whole)?;
            return Ok(Written::Again);
        };
        match txn.commit() {
            Ok(r) => Ok(Written::Done(
                r.committed.then_some(r.commit.seq),
                Some(committing),
            )),
            Err(_) if store.managed_generation() != registry => Ok(Written::Again),
            Err(e) => Err(whole(e)),
        }
    }

    /// Remember what each graph holds now, and that the evaluations that wrote them have
    /// ended. With `committed`, cancellations and rebuilds have waited since before the
    /// commit, so a changed graph is its build's result whatever happened to the view.
    fn record_outputs(&self, pending: Vec<Pending>, seq: Option<u64>, committed: bool) {
        let mut reg = self.reg.lock();
        for p in &pending {
            if committed && p.change.is_some() {
                self.end_written(&reg, p, seq);
            }
            let Some(e) = reg
                .views
                .get_mut(&p.name)
                .filter(|e| Arc::ptr_eq(&e.revision, &p.revision))
            else {
                continue;
            };
            // a rebuild that resumed the view meanwhile asks for a whole comparison
            if e.output.epoch != p.epoch
                || !e.cell.as_ref().is_some_and(|c| Arc::ptr_eq(c, &p.cell))
            {
                continue;
            }
            e.output.unsure = false;
            e.output.timeouts = 0;
            e.output.held = Some(Held {
                cell: Arc::downgrade(&p.cell),
                table: p.table.clone(),
                at: p.at,
            });
            if p.changed && seq.is_some() {
                e.output.commit = seq;
            }
            self.end_written(&reg, p, seq);
        }
        drop(reg);
        // the leases return their credit after the registry is unlocked
        drop(pending);
    }

    /// Record that the build of `p` ended with its graph written, unless it ended before.
    /// The mode of the view can have changed since, which starts no other build.
    fn end_written(&self, reg: &Registry, p: &Pending, seq: Option<u64>) {
        if p.build.ended().is_some() {
            return;
        }
        let Some(e) = reg.views.get(&p.name) else {
            return;
        };
        let mut info = self.info(&p.name, e, 0, reg);
        info.state = ViewState::Current;
        info.commit = Some(p.at);
        if p.changed && seq.is_some() {
            info.output_commit = seq;
        }
        p.build.end(info);
    }

    /// Remove view `name` and its state, and with `drop_graph` the triples of its output
    /// graph on every branch the view wrote. The graph then belongs to no view. A mark on
    /// it stays, since its history still holds what the view wrote.
    pub fn remove(
        &self,
        store: &Store,
        name: &str,
        drop_graph: bool,
        authorize: impl Fn(&ViewDef) -> Result<()>,
    ) -> Result<()> {
        self.main_only()?;
        QueryPool::with_deferred_release_wakes(|| {
            self.remove_serialized(store, name, drop_graph, authorize)
        })
    }

    /// [`remove`](Self::remove), which takes `publish` for a graph view.
    fn remove_serialized(
        &self,
        store: &Store,
        name: &str,
        drop_graph: bool,
        authorize: impl Fn(&ViewDef) -> Result<()>,
    ) -> Result<()> {
        let _operation = Operation::enter();
        loop {
            let table = {
                let reg = self.reg.lock();
                let e = reg.view(name)?;
                authorize(&e.def)?;
                !e.def.is_graph() && e.failed.is_none()
            };
            if table && !drop_graph {
                match self.delete_installed(name, None, &authorize) {
                    // it became a graph view meanwhile
                    Err(_) if self.is_graph_view(name) => continue,
                    r => return r.map(drop),
                }
            }
            store.check_writable_role()?;
            // Definitions of graph views change only under `publish`, so the graph read
            // here is the one that the removed definition writes.
            let _serial = self.publish.lock();
            let (graph, revision) = {
                let reg = self.reg.lock();
                let e = reg.view(name)?;
                authorize(&e.def)?;
                (e.def.output_graph(name), e.revision.clone())
            };
            if drop_graph {
                let Some(graph) = &graph else {
                    return Err(crate::error(
                        "invalid-view",
                        format!("the view {name:?} writes no graph to drop"),
                    ));
                };
                if graphs::read(store)?.0.view_of(graph) != Some(name) {
                    return Err(crate::error(
                        "view-graph",
                        format!(
                            "graph <{graph}> is not reserved for the view {name:?}, which has not written it; delete the view without its graph"
                        ),
                    ));
                }
            }
            if !self.delete_installed(name, Some(&revision), &authorize)? {
                continue;
            }
            self.settle_followers();
            let dropped = match &graph {
                Some(g) if drop_graph => self.clear_output(store, name, g),
                _ => Ok(()),
            };
            self.keep_output(store, name, None);
            return dropped;
        }
    }

    /// Wait for the commits that branches are making of outputs, so that each later one
    /// starts from the definitions propagated before the call.
    pub(super) fn settle_followers(&self) {
        let followers: Vec<_> = self
            .followers
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        for f in followers {
            drop(f.publish.lock());
        }
    }

    /// Delete the triples of `graph` on main and on every listed branch.
    fn clear_output(&self, store: &Store, name: &str, graph: &str) -> Result<()> {
        let clear = |s: &Store| -> Result<()> {
            let snap = s.snapshot();
            let Some(g) = snap.lookup_iri(graph) else {
                return Ok(());
            };
            if snap.count(Perm::Gspo, &[g.0])? == 0 {
                return Ok(());
            }
            let capability = s.managed_writer(OwnerKind::Views, uuid::Uuid::new_v4())?;
            let mut txn = s.try_write_with(
                CommitKind::View,
                WriteOptions {
                    message: Some(format!("drop the graph of view {name}").into()),
                    author: Some(graphs::PRINCIPAL.into()),
                    ..WriteOptions::default()
                },
            )?;
            txn.set_managed(capability)?;
            let base = txn.base().clone();
            // a compaction since the snapshot may have renumbered the graph
            let Some(g) = base.lookup_iri(graph) else {
                return Ok(());
            };
            scan_graph(&base, g, &mut |quad| txn.delete(quad).map(drop))?;
            txn.commit().map(drop)
        };
        clear(store)?;
        for id in store.listed_branch_ids() {
            let branch = store.upstream_store(id)?;
            clear(&branch)?;
        }
        Ok(())
    }

    /// Release `graph` to whoever the policy lets read it, and return whether it was
    /// marked. The graph of a view without `declassify` is refused, since the view would
    /// mark it again. The caller has checked that an administrator asks, and records it.
    pub fn declassify_graph(&self, store: &Store, graph: &str) -> Result<bool> {
        self.main_only()?;
        QueryPool::with_deferred_release_wakes(|| self.declassify_serialized(store, graph))
    }

    fn declassify_serialized(&self, store: &Store, graph: &str) -> Result<bool> {
        let _operation = Operation::enter();
        store.check_writable_role()?;
        let _serial = self.publish.lock();
        let writer = {
            let reg = self.reg.lock();
            reg.writable()?;
            reg.views
                .iter()
                .find(|(n, e)| {
                    !e.def.declassifies() && e.def.output_graph(n).as_deref() == Some(graph)
                })
                .map(|(n, _)| n.clone())
        };
        if let Some(view) = writer {
            return Err(crate::error(
                "view-graph",
                format!(
                    "the view {view:?} writes graph <{graph}> without declassify; delete the view or define it again first"
                ),
            ));
        }
        let mut had = false;
        graphs::update(store, |g| {
            had = g.declassify(graph);
            Ok(())
        })?;
        if had {
            // the views of principals that could not read the graph resolve again
            self.resolve_again();
            let followers: Vec<_> = self
                .followers
                .lock()
                .iter()
                .filter_map(Weak::upgrade)
                .collect();
            for f in followers {
                f.resolve_again();
            }
        }
        Ok(had)
    }

    fn resolve_again(&self) {
        self.host_epoch.store(u64::MAX, Ordering::Release);
        self.kick();
    }
}

/// How an attempt to write the outputs ended.
enum Written<'a> {
    /// the graphs hold the results, through this commit when something changed, and
    /// cancellations wait until the guard is dropped
    Done(Option<u64>, Option<Committing<'a>>),
    /// the store or the views changed under the comparison
    Again,
    /// another writer held the store for too long
    Busy,
}

/// Marks a round as committing its outputs until it is dropped.
struct Committing<'a>(&'a AtomicBool);

impl Drop for Committing<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Why a view whose output could not be written is suspended, as `{code}: {message}`.
fn output_reason(e: &Error) -> String {
    match e {
        Error::Timeout | Error::Cancelled | Error::BudgetExceeded(_) => {
            let (code, message) = super::round::failure(e);
            format!("{code}: {message}")
        }
        Error::Component(c) => format!("{}: {}", c.code, e.public_message()),
        // the task of the view shows the reason, which must not name files
        e => format!("commit-refused: {}", e.public_message()),
    }
}

/// The message of the round's commit: the commit it reflects and the views it wrote.
fn message(pending: &[Pending]) -> String {
    const NAMED: usize = 8;
    let changed: Vec<&Pending> = pending.iter().filter(|p| p.change.is_some()).collect();
    let source = changed.iter().map(|p| p.at).max().unwrap_or(0);
    let more = format!("{} more", changed.len().saturating_sub(NAMED));
    let mut names: Vec<&str> = changed
        .iter()
        .take(NAMED)
        .map(|p| p.name.as_str())
        .collect();
    if changed.len() > NAMED {
        names.push(&more);
    }
    format!("views at commit {source}: {}", names.join(", "))
}

/// Visit the quads of graph `g`.
fn scan_graph(snap: &Snapshot, g: Id, visit: &mut dyn FnMut([Id; 4]) -> Result<()>) -> Result<()> {
    // the index orders a quad as graph, subject, predicate, object
    let mut row = |k: [u64; 4]| visit([Id(k[1]), Id(k[2]), Id(k[3]), Id(k[0])]);
    snap.scan(Perm::Gspo, &[g.0], |chunk| {
        match chunk {
            Chunk::Block(b, start, end) => {
                for i in start..end {
                    row(b.key(i))?;
                }
            }
            Chunk::Row(k) => row(k)?,
        }
        Ok(true)
    })
}

/// Find the difference between a view's whole result and its graph at `snap`. The sets
/// it builds are charged to the view's budget through `lease`.
fn compare(
    version: Arc<ViewVersion>,
    graph: &str,
    snap: Arc<Snapshot>,
    control: &Control,
    lease: &mut crate::budget::ScratchLease,
) -> Result<Change> {
    let stored = match snap.lookup_iri(graph) {
        Some(g) if snap.count(Perm::Gspo, &[g.0])? > 0 => Some(g),
        _ => None,
    };
    let Some(g) = stored else {
        return Ok(Change::Compared {
            version,
            snap,
            adds: None,
            removes: Vec::new(),
        });
    };
    let rows = version.table.len();
    if u32::try_from(rows).is_err() {
        return Err(Error::invalid("a graph view keeps at most 2^32 triples"));
    }
    // the set grows by doubling, so allow for both tables of its last growth
    let slot = std::mem::size_of::<[Id; 3]>() + 1;
    lease.try_reserve(
        (rows as u64).saturating_mul((slot * 4 + std::mem::size_of::<u32>() * 2) as u64),
    )?;
    let mut wanted: FxHashSet<[Id; 3]> = FxHashSet::default();
    let mut adds = Vec::new();
    for (i, (row, _)) in version.table.iter().enumerate() {
        if i.is_multiple_of(CHECK_ROWS) {
            control.check()?;
        }
        let mut ids = [Id::UNDEF; 3];
        let known = row.len() == 3
            && row.iter().zip(&mut ids).all(|(&id, slot)| {
                version
                    .terms
                    .term(&version.snap, id)
                    .and_then(|t| snap.lookup_term(&t))
                    .is_some_and(|id| {
                        *slot = id;
                        true
                    })
            });
        if known {
            wanted.insert(ids);
        }
        if !known || !snap.contains(&[ids[0], ids[1], ids[2], g])? {
            adds.push(i as u32);
        }
    }
    let mut removes = Vec::new();
    let mut seen = 0usize;
    scan_graph(&snap, g, &mut |quad| {
        seen += 1;
        if seen.is_multiple_of(CHECK_ROWS) {
            control.check()?;
        }
        if !wanted.contains(&[quad[0], quad[1], quad[2]]) {
            if removes.len() == removes.capacity() {
                let grown = (removes.capacity() * 2).max(64);
                lease.try_reserve((grown * std::mem::size_of::<[Id; 4]>()) as u64)?;
                removes.reserve_exact(grown - removes.len());
            }
            removes.push(quad);
        }
        Ok(())
    })?;
    Ok(Change::Compared {
        version,
        snap,
        adds: Some(adds),
        removes,
    })
}

/// Apply `change` to `graph` in `txn`, and return whether it changed a quad.
fn apply(txn: &mut WriteTxn<'_>, graph: &str, change: &Change) -> Result<bool> {
    let base = txn.base().clone();
    let g = txn.intern(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(graph)))?;
    let mut changed = false;
    let triple = |row: &[Option<Term>]| -> Result<[Term; 3]> {
        match row {
            [Some(s), Some(p), Some(o)] => Ok([s.clone(), p.clone(), o.clone()]),
            _ => Err(Error::invalid("a graph view gave an incomplete triple")),
        }
    };
    let insert = |txn: &mut WriteTxn<'_>, terms: [Term; 3]| -> Result<bool> {
        let [s, p, o] = terms;
        let quad = [txn.intern(&s)?, txn.intern(&p)?, txn.intern(&o)?, g];
        txn.insert(quad)
    };
    match change {
        Change::Rows(rows) => {
            for (row, w) in rows {
                let terms = triple(row)?;
                if *w > 0 {
                    changed |= insert(txn, terms)?;
                    continue;
                }
                let mut quad = [g; 4];
                let stored = terms.iter().zip(&mut quad).all(|(t, slot)| {
                    base.lookup_term(t).is_some_and(|id| {
                        *slot = id;
                        true
                    })
                });
                if stored {
                    changed |= txn.delete(quad)?;
                }
            }
        }
        Change::Compared {
            version,
            adds,
            removes,
            ..
        } => {
            for quad in removes {
                changed |= txn.delete(*quad)?;
            }
            let mut wanted = adds.as_ref().map(|a| a.iter().copied().peekable());
            for (i, (row, _)) in version.table.iter().enumerate() {
                if let Some(wanted) = &mut wanted {
                    match wanted.peek() {
                        None => break,
                        Some(&next) if next as usize != i => continue,
                        Some(_) => {
                            wanted.next();
                        }
                    }
                }
                let terms: Vec<Option<Term>> = row
                    .iter()
                    .map(|&id| version.terms.term(&version.snap, id))
                    .collect();
                changed |= insert(txn, triple(&terms)?)?;
            }
        }
    }
    Ok(changed)
}
