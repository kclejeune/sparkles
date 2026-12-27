//! Building blocks for language bindings that embed the engine: quad patterns read from
//! a given snapshot, scans that return ids rather than terms, and [`TxnWorker`], the
//! thread that owns a write transaction on behalf of a caller whose threads cannot hold
//! the writer lock.
//!
//! The JVM bindings (`crates/sparkles-ffi`, spec P04) use all of it.

use crate::Dataset;
use crate::commit::Receipt;
use crate::dataset::{GraphSel, QuadIter, ScanPlan, Transaction, plan_ids, scan_plan};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::index::{G, O, P, S};
use crate::store::Snapshot;
use oxrdf::{BlankNode, NamedNode, NamedNodeRef, NamedOrBlankNode, Term};
use std::sync::Arc;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::sync::mpsc::{Receiver, RecvError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

/// Which graphs a [`QuadPattern`] matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphMatch {
    /// every graph, the default graph included (Jena `Node.ANY`)
    Any,
    /// the default graph (the union of the named graphs when the snapshot's store has
    /// the union default graph setting)
    Default,
    /// the union of the named graphs, each triple once (Jena `Quad.unionGraph`)
    Union,
    /// one named graph
    Named(NamedOrBlankNode),
}

/// A quad pattern: `None` is a wildcard. A blank node is a stored one, named by the
/// label that reads hand out (`b<hex>`); any other label matches nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuadPattern {
    pub graph: GraphMatch,
    pub subject: Option<NamedOrBlankNode>,
    pub predicate: Option<NamedNode>,
    pub object: Option<Term>,
}

impl QuadPattern {
    /// The pattern that matches every quad.
    pub fn any() -> QuadPattern {
        QuadPattern {
            graph: GraphMatch::Any,
            subject: None,
            predicate: None,
            object: None,
        }
    }

    fn sel(&self) -> GraphSel {
        match &self.graph {
            GraphMatch::Any => GraphSel::Any,
            GraphMatch::Default => GraphSel::Default,
            GraphMatch::Union => GraphSel::Union,
            GraphMatch::Named(NamedOrBlankNode::NamedNode(n)) => GraphSel::Named(n.clone()),
            GraphMatch::Named(NamedOrBlankNode::BlankNode(b)) => GraphSel::Blank(b.clone()),
        }
    }

    /// The scan of this pattern on `snap`, or `None` when it cannot match.
    fn plan(&self, snap: &Snapshot) -> Option<ScanPlan> {
        scan_plan(
            snap,
            &self.sel(),
            self.subject.as_ref(),
            self.predicate.as_ref(),
            self.object.as_ref(),
            false,
        )
    }
}

impl Dataset {
    /// The quads of a pattern, read in batches from `snap` rather than from the current
    /// snapshot, as a read transaction of a binding needs. `snap` is usually one this
    /// dataset handed out, or a [`Transaction::snapshot`].
    pub fn quads_in(&self, snap: Arc<Snapshot>, pattern: &QuadPattern) -> QuadIter {
        quads_in(snap, pattern)
    }
}

/// [`Dataset::quads_in`] without the dataset.
pub fn quads_in(snap: Arc<Snapshot>, pattern: &QuadPattern) -> QuadIter {
    let plan = pattern.plan(&snap);
    QuadIter::new(snap, plan)
}

/// Which graphs an [`IdPattern`] matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdGraph {
    /// every graph, the default graph included
    Any,
    /// the default graph, or the union of the named graphs when the snapshot reads the
    /// default graph as that union
    Default,
    /// one named graph
    Named(Id),
}

/// A quad pattern whose terms are ids of one snapshot, from [`term_id_in`], where `None`
/// is a wildcard. A binding that borrows its caller's terms, or that keeps the ids of
/// terms it has seen, matches with it without owning a copy of any term.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdPattern {
    pub graph: IdGraph,
    pub subject: Option<Id>,
    pub predicate: Option<Id>,
    pub object: Option<Id>,
}

impl IdPattern {
    fn plan(&self, snap: &Snapshot) -> ScanPlan {
        let (graph, named_only) = match self.graph {
            IdGraph::Any => (None, false),
            IdGraph::Default if snap.union_default_graph => (None, true),
            IdGraph::Default => (Some(Id::DEFAULT_GRAPH.0), false),
            IdGraph::Named(id) => (Some(id.0), false),
        };
        let mut bound = [None; 4];
        bound[S] = self.subject.map(|id| id.0);
        bound[P] = self.predicate.map(|id| id.0);
        bound[O] = self.object.map(|id| id.0);
        bound[G] = graph;
        plan_ids(bound, named_only, false)
    }
}

/// [`quads_in`] for a pattern of ids. `None` stands for a pattern with a term that the
/// snapshot does not know, which matches nothing.
pub fn quads_by_ids(snap: Arc<Snapshot>, pattern: Option<&IdPattern>) -> QuadIter {
    let plan = pattern.map(|p| p.plan(&snap));
    QuadIter::new(snap, plan)
}

/// [`quads_by_ids`] for a caller that still has the terms of its pattern. `iris` holds the
/// IRIs among them in the order subject, predicate, object and graph, each the term from
/// which the pattern's id at that position was looked up. The quads get copies of them,
/// which takes less time than reading the same terms from the vocabulary for every quad.
pub fn quads_by_known_ids(
    snap: Arc<Snapshot>,
    pattern: Option<&IdPattern>,
    iris: [Option<NamedNodeRef<'_>>; 4],
) -> QuadIter {
    quads_by_ids(snap, pattern).with_known(iris)
}

/// [`contains_in`] for a pattern of ids.
pub fn contains_by_ids(snap: &Snapshot, pattern: &IdPattern) -> Result<bool> {
    let graph = match pattern.graph {
        IdGraph::Named(id) => Some(id),
        IdGraph::Default if !snap.union_default_graph => Some(Id::DEFAULT_GRAPH),
        _ => None,
    };
    // one quad needs no scan plan
    if let (Some(s), Some(p), Some(o), Some(g)) =
        (pattern.subject, pattern.predicate, pattern.object, graph)
    {
        return snap.contains(&[s, p, o, g]);
    }
    contains_plan(snap, pattern.plan(snap))
}

/// The number of quads that match a pattern on `snap`. A pattern whose bound terms form
/// a prefix of an index is counted from the index without reading its quads.
pub fn count_in(snap: &Arc<Snapshot>, pattern: &QuadPattern) -> Result<u64> {
    let Some(plan) = pattern.plan(snap) else {
        return Ok(0);
    };
    let bound = plan.bound.iter().filter(|b| b.is_some()).count();
    if !plan.named_only && plan.prefix.len() == bound {
        return snap.count(plan.perm, &plan.prefix);
    }
    // Counting has no observable order, so even a wildcard union can
    // group duplicate triples on a graph-last index.
    let mut plan = plan;
    if plan.named_only && plan.perm.order()[3] != G {
        debug_assert!(plan.prefix.is_empty());
        plan.perm = crate::index::Perm::Spo;
    }
    let mut it = QuadIter::new(snap.clone(), Some(plan));
    let mut n = 0;
    while let Some(q) = it.next_ids() {
        q?;
        n += 1;
    }
    Ok(n)
}

/// Whether `snap` has a quad. The default graph of the quad is the stored default graph,
/// also on a snapshot that reads the default graph as the union of the named graphs. A
/// probe for a term the snapshot does not know answers false without reading an index.
pub fn contains_quad_in(snap: &Snapshot, quad: oxrdf::QuadRef<'_>) -> Result<bool> {
    match crate::dataset::quad_ids(snap, quad) {
        Some(ids) => snap.contains(&ids),
        None => Ok(false),
    }
}

/// The id of a term on `snap`, or `None` when the snapshot does not know the term, as a
/// pattern read looks it up. A binding that probes many quads in one call looks each
/// distinct term up once and passes the ids to [`Snapshot::contains_all`].
pub fn term_id_in(snap: &Snapshot, term: oxrdf::TermRef<'_>) -> Option<Id> {
    crate::lookup::term_id(snap, term)
}

/// Whether a pattern matches any quad on `snap`. Stops at the first match without
/// decoding terms or counting the remaining matches, including in a union graph.
pub fn contains_in(snap: &Arc<Snapshot>, pattern: &QuadPattern) -> Result<bool> {
    match pattern.plan(snap) {
        Some(plan) => contains_plan(snap, plan),
        None => Ok(false),
    }
}

fn contains_plan(snap: &Snapshot, plan: ScanPlan) -> Result<bool> {
    if !plan.named_only && plan.bound.iter().all(Option::is_none) {
        return Ok(!snap.is_empty());
    }
    if plan.named_only && plan.bound.iter().all(Option::is_none) {
        // Named graph IDs sort after the default graph. Use the graph-first index
        // to skip its entire range, including when there are no named graphs.
        let mut found = false;
        snap.scan_between(
            crate::index::Perm::Gspo,
            [Id::DEFAULT_GRAPH.0 + 1, 0, 0, 0],
            [u64::MAX; 4],
            |chunk| {
                found = match chunk {
                    crate::store::Chunk::Block(_, start, end) => start < end,
                    crate::store::Chunk::Row(_) => true,
                };
                Ok(!found)
            },
        )?;
        return Ok(found);
    }
    if plan.bound.iter().all(Option::is_some) {
        return snap.contains(&plan.bound.map(|id| Id(id.unwrap())));
    }
    let mut found = false;
    snap.scan(plan.perm, &plan.prefix, |chunk| {
        found = match chunk {
            crate::store::Chunk::Block(block, start, end) => {
                (start..end).any(|i| plan.matches(&plan.perm.to_quad(&block.key(i))))
            }
            crate::store::Chunk::Row(key) => plan.matches(&plan.perm.to_quad(&key)),
        };
        Ok(!found)
    })?;
    Ok(found)
}

impl QuadIter {
    /// The next matching quad as ids (subject, predicate, object, graph), without
    /// decoding its terms. A binding that sends terms once per batch decodes each
    /// distinct id once with [`Snapshot::term`].
    pub fn next_ids(&mut self) -> Option<Result<[Id; 4]>> {
        self.next_ids_checked(|| Ok(()))
    }

    /// [`next_ids`](Self::next_ids), calling `check` before each batch of up to 4096
    /// keys that the scan reads, whether or not those keys match, and while the index
    /// read merges the snapshot's staged changes into a batch, including keys that a
    /// staged deletion removes. A scan that reads many keys between two matches, or
    /// passes over many deleted keys, can then be stopped, which a check between matches
    /// does not do. An error of `check` ends the scan and is returned.
    pub fn next_ids_checked(
        &mut self,
        check: impl FnMut() -> Result<()>,
    ) -> Option<Result<[Id; 4]>> {
        // the index read takes a shared check, which runs on this thread only
        let check = std::cell::RefCell::new(check);
        let check = || (check.borrow_mut())();
        loop {
            let Some(k) = self.batch.next() else {
                if self.plan.is_some()
                    && let Err(e) = check()
                {
                    self.plan = None;
                    return Some(Err(e));
                }
                match self.fill_checked(Some(&check)) {
                    Ok(true) => continue,
                    Ok(false) => return None,
                    Err(e) => {
                        self.plan = None;
                        return Some(Err(e));
                    }
                }
            };
            let plan = self.plan.as_ref()?;
            let q = plan.perm.to_quad(&k);
            if (self.exclude_default && q[G] == Id::DEFAULT_GRAPH) || !plan.matches(&q) {
                continue;
            }
            if plan.named_only && !self.seen.insert([q[S], q[P], q[O]]) {
                continue;
            }
            return Some(Ok(q));
        }
    }
}

impl Transaction<'_> {
    /// The state this transaction's reads see, with its own changes. It is a copy:
    /// later changes in the transaction do not reach it.
    pub fn snapshot(&self) -> Arc<Snapshot> {
        Arc::new(self.txn.view())
    }

    /// The commit this transaction started from.
    pub fn base_commit(&self) -> u64 {
        self.txn.base().commit
    }

    /// The id of a term, added to the vocabulary if the store does not have it, as
    /// [`insert`](Self::insert) would give it. Blank node labels are scoped by this
    /// transaction, as in `insert`. An id stays valid while the store keeps the same
    /// vocabulary generation ([`vocab_uid`](Self::vocab_uid)), unless a failed commit
    /// rolls back the terms this transaction added.
    pub fn intern_term(&mut self, t: &Term) -> Result<Id> {
        match t {
            Term::BlankNode(_) | Term::Triple(_) => self.txn.intern_scoped(t, &mut self.labels),
            Term::Literal(l) if crate::sparql::cdt::may_name_bnodes(l) => {
                self.txn.intern_scoped(t, &mut self.labels)
            }
            Term::NamedNode(n) => self.txn.intern_key(&crate::id::iri_key(n.as_str())),
            t => self.txn.intern(t),
        }
    }

    /// Insert the quad of ids (subject, predicate, object, graph) that
    /// [`intern_term`](Self::intern_term) gave, or [`Id::DEFAULT_GRAPH`]; true if it was
    /// not present.
    pub fn insert_ids(&mut self, q: [Id; 4]) -> Result<bool> {
        self.txn.insert(q)
    }

    /// The identity of the vocabulary generation that this transaction's ids belong to.
    /// It is unique within the process.
    pub fn vocab_uid(&self) -> u64 {
        self.txn.base().generation.uid
    }

    /// Remove every quad that matches a pattern, without returning them; the number
    /// removed. Blank node labels that this transaction's inserts used name the nodes
    /// they made, as in [`Transaction::remove`]. A pattern on the union graph removes the
    /// matching quads of every named graph.
    pub fn remove_matching(&mut self, pattern: &QuadPattern) -> Result<u64> {
        let pattern = self.resolve_labels(pattern);
        let view = self.txn.view();
        let Some(mut plan) = pattern.plan(&view) else {
            return Ok(0);
        };
        // every quad of every named graph, not each triple once
        let named_only = plan.named_only;
        plan.named_only = false;
        let mut it = QuadIter::new(Arc::new(view), Some(plan));
        let mut matched = Vec::new();
        while let Some(q) = it.next_ids() {
            let q = q?;
            if named_only && q[G] == Id::DEFAULT_GRAPH {
                continue;
            }
            matched.push(q);
        }
        let mut n = 0;
        for q in matched {
            n += self.txn.delete(q)? as u64;
        }
        Ok(n)
    }

    /// `pattern` with the blank node labels of this transaction's inserts replaced by
    /// the labels of the nodes they made.
    fn resolve_labels(&self, pattern: &QuadPattern) -> QuadPattern {
        if self.labels.is_empty() {
            return pattern.clone();
        }
        let node = |b: &BlankNode| -> BlankNode {
            match self.labels.get(b.as_str()) {
                Some(id) => crate::store::bnode_for(*id),
                None => b.clone(),
            }
        };
        let subject = |s: &NamedOrBlankNode| match s {
            NamedOrBlankNode::BlankNode(b) => NamedOrBlankNode::BlankNode(node(b)),
            n => n.clone(),
        };
        QuadPattern {
            graph: match &pattern.graph {
                GraphMatch::Named(g) => GraphMatch::Named(subject(g)),
                g => g.clone(),
            },
            subject: pattern.subject.as_ref().map(subject),
            predicate: pattern.predicate.clone(),
            object: pattern.object.as_ref().map(|o| match o {
                Term::BlankNode(b) => Term::BlankNode(node(b)),
                t => t.clone(),
            }),
        }
    }
}

// ------------------------------------------------------------------------ the worker ----

/// How long a transaction's worker waits for its next request by spinning before it
/// sleeps. A caller that makes one small write after another, such as single adds in a
/// loop, sends the next request well within this time, and the worker then takes it
/// without having to be woken. The cost is up to this much CPU time after each request.
pub const WORKER_SPIN: Duration = Duration::from_micros(50);

/// Receive from `rx`, spinning for up to `spin` before blocking. A hand-off between two
/// threads that are both awake takes well under a microsecond, while waking a sleeping
/// thread takes several microseconds, and far longer on a busy machine.
pub fn recv_spin<T>(rx: &Receiver<T>, spin: Duration) -> std::result::Result<T, RecvError> {
    let start = Instant::now();
    let mut round = 0u32;
    loop {
        match rx.try_recv() {
            Ok(v) => return Ok(v),
            Err(TryRecvError::Disconnected) => return Err(RecvError),
            Err(TryRecvError::Empty) => {}
        }
        round = round.wrapping_add(1);
        if round.is_multiple_of(64) && start.elapsed() >= spin {
            return rx.recv();
        }
        std::hint::spin_loop();
    }
}

type Job = Box<dyn for<'a, 'b> FnOnce(&'a mut Transaction<'b>) + Send>;

enum Msg {
    Job(Job),
    Commit(Sender<Result<Receipt>>),
}

/// What a transaction's worker and its callers share about the requests sent to it.
#[derive(Default)]
struct Requests {
    /// requests sent to the worker that have not ended, counted under the lock of
    /// `TxnWorker::jobs`, so that none is queued when a holder of the lock reads 0
    pending: std::sync::atomic::AtomicUsize,
    /// a request panicked, so the transaction must not commit
    broken: std::sync::atomic::AtomicBool,
    /// the worker's thread, set before the transaction's first request
    thread: std::sync::OnceLock<std::thread::ThreadId>,
    /// runs once in `try_here`, between finding the worker idle and queueing the request
    #[cfg(test)]
    before_enqueue: parking_lot::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Requests {
    /// Run a request on the worker, and count it as ended when `f` returns or unwinds.
    fn run<R>(&self, f: impl FnOnce() -> R) -> R {
        struct Ended<'a>(&'a Requests);
        impl Drop for Ended<'_> {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    self.0.broken.store(true, AtomicOrdering::SeqCst);
                }
                self.0.pending.fetch_sub(1, AtomicOrdering::SeqCst);
            }
        }
        let _ended = Ended(self);
        f()
    }

    /// Whether this is the worker's thread, which cannot wait for a request of its own.
    fn on_worker(&self) -> bool {
        self.thread.get() == Some(&std::thread::current().id())
    }
}

/// A write transaction that runs on a thread of its own.
///
/// The store's writer lock must be released by the thread that took it, and callers
/// such as the JVM run one transaction across several threads (a virtual thread moves
/// between carriers). The worker thread takes the lock, begins the transaction, and
/// runs the closures given to [`run`](Self::run) in order until [`commit`](Self::commit)
/// or [`abort`](Self::abort). Dropping the worker aborts the transaction.
pub struct TxnWorker {
    /// the dataset whose callbacks may not wait for this worker
    dataset: uuid::Uuid,
    /// The lock makes counting a request and queueing it one step. It is never held while
    /// a request runs or is waited for.
    jobs: parking_lot::Mutex<Option<Sender<Msg>>>,
    base: u64,
    finished: parking_lot::Mutex<Receiver<()>>,
    requests: Arc<Requests>,
}

fn ended() -> Error {
    Error::invalid("the write transaction has ended")
}

fn own_worker() -> Error {
    Error::invalid("a request of a write transaction cannot wait for its own transaction")
}

fn panicked() -> Error {
    Error::invalid("a request in the transaction panicked")
}

impl TxnWorker {
    /// Start a worker, wait until it holds the writer lock, and begin the transaction.
    ///
    /// With `expect_commit`, this is a promotion: the transaction begins only if the
    /// head is still that commit once the lock is held, and otherwise the lock is
    /// released and the result is `Ok(None)`. Since no commit can land while the lock is
    /// held, the check is final.
    pub fn begin(ds: &Dataset, expect_commit: Option<u64>) -> Result<Option<TxnWorker>> {
        Self::begin_with(ds, expect_commit, Default::default())
    }

    /// Start a transaction with controls for writer admission and commit. A cancelled
    /// or expired wait returns its engine error and never retains the writer lock.
    pub fn begin_with(
        ds: &Dataset,
        expect_commit: Option<u64>,
        opts: crate::guard::WriteOptions,
    ) -> Result<Option<TxnWorker>> {
        Self::begin_for_caller(ds, expect_commit, opts, std::thread::current().id())
    }

    /// Begin on behalf of the host thread that dispatched this blocking job.
    #[doc(hidden)]
    pub fn begin_for_caller(
        ds: &Dataset,
        expect_commit: Option<u64>,
        opts: crate::guard::WriteOptions,
        caller: std::thread::ThreadId,
    ) -> Result<Option<TxnWorker>> {
        // The worker's thread knows nothing of a query callback on this one, whose own
        // query may hold the lock that the worker would wait for.
        let dataset = ds.store().owner_dataset_id();
        sparkles_core::sparql::extensions::check_dispatch(dataset)?;
        if let Some(c) = expect_commit
            && ds.snapshot().commit != c
        {
            // a commit landed already: fail without waiting for the lock
            return Ok(None);
        }
        let (jobs_tx, jobs_rx) = channel::<Msg>();
        let (started_tx, started_rx) = channel::<Result<Option<u64>>>();
        let ds = ds.clone();
        let requests = Arc::new(Requests::default());
        let (done, finished) = channel();
        let idle = ds.inner.idle_writer.lock().take();
        let session = Session {
            ds,
            expect_commit,
            opts,
            jobs_rx,
            started_tx,
            requests: requests.clone(),
            caller,
            done,
        };
        let pending = match idle {
            Some(sender) => sender.send(session).err().map(|e| e.0),
            None => Some(session),
        };
        let spawned = pending
            .map(|session| {
                std::thread::Builder::new()
                    .name("sparkles-txn".into())
                    .spawn(move || serve(session))
            })
            .transpose()?;
        let admission = started_rx.recv();
        if !matches!(&admission, Ok(Ok(Some(_)))) {
            // A refused admission must retire its worker before acknowledging
            // cancellation. It never becomes the dataset's warm writer.
            let _ = finished.recv();
            if let Some(thread) = spawned {
                let _ = thread.join();
            }
        }
        match admission {
            Ok(Ok(Some(base))) => Ok(Some(TxnWorker {
                dataset,
                jobs: parking_lot::Mutex::new(Some(jobs_tx)),
                base,
                finished: parking_lot::Mutex::new(finished),
                requests,
            })),
            Ok(Ok(None)) => Ok(None),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(Error::invalid("the write transaction could not start")),
        }
    }

    /// The commit the transaction started from.
    pub fn base_commit(&self) -> u64 {
        self.base
    }

    /// Run `f` in the transaction, on the worker thread, and wait for its result. A
    /// panic in `f` ends the transaction without committing it. A call from a request of
    /// this transaction, or from the reply of one, is refused, since it would wait for
    /// itself.
    pub fn run<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Transaction<'_>) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        sparkles_core::sparql::extensions::check_dispatch(self.dataset)?;
        if self.requests.on_worker() {
            return Err(own_worker());
        }
        let (job, answer) = self.answering(f);
        self.send(self.jobs.lock(), job)?;
        answer.recv().map_err(|_| ended())?
    }

    /// A job that runs `f`, with the channel of its answer, which closes without one if
    /// `f` panics or the transaction ends first. The request has ended by the time the
    /// answer arrives, so the caller's next request finds the worker idle.
    fn answering<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Transaction<'_>) -> Result<R> + Send + 'static,
    ) -> (Job, Receiver<Result<R>>) {
        let (tx, rx) = channel();
        let requests = self.requests.clone();
        let job: Job = Box::new(move |t| {
            let _ = tx.send(requests.run(|| f(t)));
        });
        (job, rx)
    }

    /// Count a request and queue it under the lock of `jobs`, and release the lock.
    fn send(&self, jobs: parking_lot::MutexGuard<'_, Option<Sender<Msg>>>, job: Job) -> Result<()> {
        self.requests.pending.fetch_add(1, AtomicOrdering::SeqCst);
        let refused = match jobs.as_ref() {
            Some(sender) => sender.send(Msg::Job(job)).err().map(|e| e.0),
            None => Some(Msg::Job(job)),
        };
        if refused.is_some() {
            self.requests.pending.fetch_sub(1, AtomicOrdering::SeqCst);
        }
        // A refused closure drops without the lock, since its drop may run any code.
        drop(jobs);
        refused.map_or(Ok(()), |_| Err(ended()))
    }

    /// Run `f` in the transaction and wait here for its result, if no other request is
    /// pending, so that `f` starts at once. Gives `f` back otherwise, and the caller then
    /// uses [`run`](Self::run) or [`submit`](Self::submit). Both threads spin for up to
    /// [`WORKER_SPIN`] before they sleep, so this suits a caller that makes one small write
    /// after another and may hold up its thread until that write is done.
    ///
    /// `f` always runs on the worker, since the transaction holds a writer lock and a
    /// writer registration that belong to that thread. A panic in `f` ends the transaction
    /// without committing it, and a query callback of the dataset is refused, both as in
    /// `run`. A request of this transaction, or the reply of one, always gets `f` back.
    pub fn try_here<R, F>(&self, f: F) -> std::result::Result<Result<R>, F>
    where
        R: Send + 'static,
        F: for<'a, 'b> FnOnce(&'a mut Transaction<'b>) -> Result<R> + Send + 'static,
    {
        if let Err(error) = sparkles_core::sparql::extensions::check_dispatch(self.dataset) {
            return Ok(Err(error));
        }
        if self.requests.broken.load(AtomicOrdering::SeqCst) {
            return Ok(Err(panicked()));
        }
        if self.requests.on_worker() {
            return Err(f);
        }
        let jobs = self.jobs.lock();
        if self.requests.pending.load(AtomicOrdering::SeqCst) != 0 {
            return Err(f);
        }
        #[cfg(test)]
        {
            let hook = self.requests.before_enqueue.lock().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        let (job, answer) = self.answering(f);
        // This releases the lock, so other callers can queue requests during the wait.
        if let Err(error) = self.send(jobs, job) {
            return Ok(Err(error));
        }
        Ok(recv_spin(&answer, WORKER_SPIN).unwrap_or_else(|_| Err(panicked())))
    }

    /// Run `f` in the transaction without waiting: the worker thread calls `reply` with
    /// its result. A caller that waits asynchronously, such as a promise in Node.js,
    /// then needs no thread of its own to wait on. `reply` is dropped without being
    /// called if the transaction ends first or `f` panics. The worker is busy until
    /// `reply` returns, and `reply` may call `submit` but may not wait for the transaction.
    pub fn submit<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Transaction<'_>) -> Result<R> + Send + 'static,
        reply: impl FnOnce(Result<R>) + Send + 'static,
    ) -> Result<()> {
        sparkles_core::sparql::extensions::check_dispatch(self.dataset)?;
        let requests = self.requests.clone();
        let job: Job = Box::new(move |t| requests.run(|| reply(f(t))));
        self.send(self.jobs.lock(), job)
    }

    /// Whether the worker still runs a transaction.
    pub fn is_open(&self) -> bool {
        matches!(self.finished.lock().try_recv(), Err(TryRecvError::Empty))
    }

    /// Commit and wait for the receipt. The writer lock is released when this returns.
    ///
    /// A query callback of the dataset is refused, since the worker may be running its
    /// query. The transaction then rolls back once the worker is free.
    pub fn commit(mut self) -> Result<Receipt> {
        // A refusal drops `self`, which closes the channel without a commit request.
        sparkles_core::sparql::extensions::check_dispatch(self.dataset)?;
        if self.requests.on_worker() {
            return Err(own_worker());
        }
        let (tx, rx) = channel();
        let sent = self
            .jobs
            .get_mut()
            .take()
            .ok_or_else(ended)?
            .send(Msg::Commit(tx))
            .map_err(|_| ended());
        let r = sent.and_then(|()| rx.recv().map_err(|_| ended()));
        self.join();
        r?
    }

    /// Abort, and wait until the writer lock is released. In a query callback of the
    /// dataset, which the worker may be running, it does not wait, and the query fails.
    pub fn abort(mut self) {
        // Checked first on every thread, since the check also fails the enclosing query.
        let in_callback = sparkles_core::sparql::extensions::check_dispatch(self.dataset).is_err();
        let refused = in_callback || self.requests.on_worker();
        *self.jobs.get_mut() = None;
        if !refused {
            self.join();
        }
    }

    fn join(&mut self) {
        let _ = self.finished.get_mut().recv();
    }
}

impl Drop for TxnWorker {
    fn drop(&mut self) {
        // closing the channel makes the worker roll back; it is not waited for, so a
        // drop on a finalizer thread does not block on a running request
        *self.jobs.get_mut() = None;
    }
}

// The idle slot holds only a sender. Take it before sending a session so
// that no queued session can form a cycle through its dataset. Contending
// callers still perform admission independently, with their own deadlines.
pub(crate) struct Session {
    ds: Dataset,
    expect_commit: Option<u64>,
    opts: crate::guard::WriteOptions,
    jobs_rx: Receiver<Msg>,
    started_tx: Sender<Result<Option<u64>>>,
    requests: Arc<Requests>,
    caller: std::thread::ThreadId,
    done: Sender<()>,
}

fn serve(mut session: Session) {
    loop {
        let Session {
            ds,
            expect_commit,
            opts,
            jobs_rx,
            started_tx,
            requests,
            caller,
            done,
        } = session;
        let admitted = work(
            &ds,
            expect_commit,
            opts,
            jobs_rx,
            started_tx,
            requests.clone(),
            caller,
        );
        // Never reuse a thread after a panicking job. All writer guards,
        // registrations and queued jobs are gone before acknowledging exit.
        let broken = requests.broken.load(AtomicOrdering::SeqCst);
        let receive = if !admitted || broken {
            None
        } else {
            let mut idle = ds.inner.idle_writer.lock();
            if idle.is_some() {
                None
            } else {
                let (send, receive) = channel();
                *idle = Some(send);
                Some(receive)
            }
        };
        drop(ds);
        drop(requests);
        drop(done);
        let Some(next) = receive.and_then(|rx| rx.recv().ok()) else {
            return;
        };
        session = next;
    }
}

fn work(
    ds: &Dataset,
    expect: Option<u64>,
    opts: crate::guard::WriteOptions,
    jobs: Receiver<Msg>,
    started: Sender<Result<Option<u64>>>,
    requests: Arc<Requests>,
    caller: std::thread::ThreadId,
) -> bool {
    let mut reply: Option<Sender<Result<Receipt>>> = None;
    let mut moved = false;
    let mut began = false;
    let r = ds.transaction_receipt_with(opts, |tx| {
        let base = tx.base_commit();
        if expect.is_some_and(|c| c != base) {
            moved = true;
            return Err(Error::Cancelled);
        }
        began = true;
        let _registration = ds.store().register_transaction_caller(caller);
        let _ = requests.thread.set(std::thread::current().id());
        let _ = started.send(Ok(Some(base)));
        loop {
            // A caller that makes one small write after another finds this thread awake.
            match recv_spin(&jobs, WORKER_SPIN) {
                Ok(Msg::Job(f)) => {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(tx))).is_err() {
                        // set here as well, since the drop of a job's captures can panic
                        requests.broken.store(true, AtomicOrdering::SeqCst);
                        return Err(panicked());
                    }
                }
                Ok(Msg::Commit(r)) => {
                    reply = Some(r);
                    return Ok(());
                }
                // the caller is gone, or aborted
                Err(_) => return Err(Error::Cancelled),
            }
        }
    });
    if moved {
        let _ = started.send(Ok(None));
        return false;
    }
    if !began {
        let _ = started.send(r.map(|_| None));
        return false;
    }
    if let Some(reply) = reply {
        let _ = reply.send(r.map(|(_, receipt)| receipt));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::RdfFormat;
    use oxrdf::{GraphName, Literal, Quad, QuadRef};

    fn n(l: &str) -> NamedNode {
        NamedNode::new(format!("http://ex.org/{l}")).unwrap()
    }

    fn data() -> Dataset {
        let ds = Dataset::memory();
        ds.load_str(
            r#"<http://ex.org/a> <http://ex.org/p> "1" .
               <http://ex.org/a> <http://ex.org/q> "2" .
               <http://ex.org/b> <http://ex.org/p> "3" <http://ex.org/g1> .
               <http://ex.org/b> <http://ex.org/p> "3" <http://ex.org/g2> .
               <http://ex.org/c> <http://ex.org/p> "4" <http://ex.org/g2> ."#,
            RdfFormat::NQuads,
        )
        .unwrap();
        ds
    }

    fn pat(graph: GraphMatch, s: Option<&str>, p: Option<&str>) -> QuadPattern {
        QuadPattern {
            graph,
            subject: s.map(|s| n(s).into()),
            predicate: p.map(n),
            object: None,
        }
    }

    #[test]
    fn union_and_named_only_keep_distinct_semantics_across_refills() {
        let ds = Dataset::memory();
        ds.transaction(|tx| {
            for i in 0..4100 {
                let graph = n(&format!("graph{i}"));
                tx.insert(Quad::new(n("s"), n("p"), n("o"), graph).as_ref())?;
            }
            tx.insert(Quad::new(n("s"), n("p"), n("other"), n("extra")).as_ref())?;
            tx.insert(Quad::new(n("s"), n("p"), n("o"), GraphName::DefaultGraph).as_ref())?;
            Ok(())
        })
        .unwrap();
        let snap = ds.snapshot();
        let mut scan = quads_in(snap.clone(), &pat(GraphMatch::Union, Some("s"), None));
        assert!(scan.next_ids().unwrap().is_ok());
        assert!(scan.next().unwrap().is_ok());
        assert!(scan.next_ids().is_none());
        assert_eq!(
            count_in(&snap, &pat(GraphMatch::Union, None, None)).unwrap(),
            2
        );
        for s in [None, Some("s")] {
            let matches =
                quads_in(snap.clone(), &pat(GraphMatch::Any, s, None)).named_graphs_only();
            assert_eq!(
                matches
                    .map(|q| {
                        assert_ne!(q.unwrap().graph_name, GraphName::DefaultGraph);
                        1
                    })
                    .sum::<usize>(),
                4101
            );
        }
    }

    #[test]
    fn patterns_on_a_snapshot() {
        let ds = data();
        let snap = ds.snapshot();
        let g2 = GraphMatch::Named(n("g2").into());
        let cases = [
            (QuadPattern::any(), 5),
            (pat(GraphMatch::Default, None, None), 2),
            (pat(GraphMatch::Union, None, None), 2),
            (pat(g2.clone(), None, None), 2),
            (pat(GraphMatch::Any, Some("b"), None), 2),
            (pat(GraphMatch::Union, Some("b"), Some("p")), 1),
            (pat(g2, Some("c"), Some("p")), 1),
            (pat(GraphMatch::Any, Some("zzz"), None), 0),
            (pat(GraphMatch::Any, None, Some("p")), 4),
        ];
        // a later commit is not seen through the snapshot
        ds.insert(QuadRef::new(
            &n("d"),
            &n("p"),
            &n("o"),
            oxrdf::GraphNameRef::DefaultGraph,
        ))
        .unwrap();
        for (p, want) in cases {
            let quads: Vec<Quad> = ds
                .quads_in(snap.clone(), &p)
                .collect::<Result<_>>()
                .unwrap();
            assert_eq!(quads.len(), want, "{p:?}");
            assert_eq!(count_in(&snap, &p).unwrap(), want as u64, "{p:?}");
            assert_eq!(contains_in(&snap, &p).unwrap(), want > 0, "{p:?}");
            let mut it = quads_in(snap.clone(), &p);
            let mut ids = 0;
            while let Some(q) = it.next_ids() {
                let q = q.unwrap();
                assert!(snap.quad_to_terms(&q).is_some());
                ids += 1;
            }
            assert_eq!(ids, want);
        }
    }

    /// A pattern of ids reads what the same pattern of terms reads, for every choice of
    /// bound terms, on a plain dataset and on one whose default graph is the union.
    #[test]
    fn patterns_of_ids_answer_as_patterns_of_terms_do() {
        for ds in [data(), {
            let ds = union_default();
            for q in data().quads(None, None, None, None) {
                ds.insert(q.unwrap().as_ref()).unwrap();
            }
            ds
        }] {
            let snap = ds.snapshot();
            let id = |t: &Term| term_id_in(&snap, t.as_ref());
            let three: Term = Literal::new_simple_literal("3").into();
            for graph in [
                GraphMatch::Any,
                GraphMatch::Default,
                GraphMatch::Named(n("g2").into()),
            ] {
                for mask in 0..8 {
                    let terms = QuadPattern {
                        graph: graph.clone(),
                        subject: (mask & 1 != 0).then(|| n("b").into()),
                        predicate: (mask & 2 != 0).then(|| n("p")),
                        object: (mask & 4 != 0).then(|| three.clone()),
                    };
                    let ids = IdPattern {
                        graph: match &graph {
                            GraphMatch::Default => IdGraph::Default,
                            GraphMatch::Named(_) => IdGraph::Named(id(&n("g2").into()).unwrap()),
                            _ => IdGraph::Any,
                        },
                        subject: terms.subject.as_ref().and_then(|_| id(&n("b").into())),
                        predicate: terms.predicate.as_ref().and_then(|_| id(&n("p").into())),
                        object: terms.object.as_ref().and_then(id),
                    };
                    let want: Vec<Quad> = quads_in(snap.clone(), &terms)
                        .collect::<Result<_>>()
                        .unwrap();
                    let got: Vec<Quad> = quads_by_ids(snap.clone(), Some(&ids))
                        .collect::<Result<_>>()
                        .unwrap();
                    assert_eq!(got, want, "{terms:?}");
                    // the caller's own IRIs, also at the positions the pattern leaves open
                    let (s, p, g) = (n("b"), n("p"), n("g2"));
                    let iris = [Some(s.as_ref()), Some(p.as_ref()), None, Some(g.as_ref())];
                    let got: Vec<Quad> = quads_by_known_ids(snap.clone(), Some(&ids), iris)
                        .collect::<Result<_>>()
                        .unwrap();
                    assert_eq!(got, want, "{terms:?}, with the caller's IRIs");
                    assert_eq!(
                        contains_by_ids(&snap, &ids).unwrap(),
                        contains_in(&snap, &terms).unwrap(),
                        "{terms:?}"
                    );
                }
            }
            assert!(quads_by_ids(snap.clone(), None).next().is_none());
            let open = [None, None, None, None];
            assert!(
                quads_by_known_ids(snap.clone(), None, open)
                    .next()
                    .is_none()
            );
        }
    }

    #[test]
    fn existence_respects_union_graph_and_transaction_snapshots() {
        let ds = data();
        let before = ds.snapshot();
        let default_only = pat(GraphMatch::Any, Some("a"), Some("p"));
        let union_default_only = pat(GraphMatch::Union, Some("a"), Some("p"));
        assert!(contains_in(&before, &default_only).unwrap());
        assert!(!contains_in(&before, &union_default_only).unwrap());
        let full = QuadPattern {
            graph: GraphMatch::Named(n("g2").into()),
            subject: Some(n("b").into()),
            predicate: Some(n("p")),
            object: Some(Literal::new_simple_literal("3").into()),
        };
        assert!(contains_in(&before, &full).unwrap());
        ds.transaction(|tx| {
            tx.remove_matching(&pat(GraphMatch::Any, Some("b"), None))?;
            assert!(!contains_in(&tx.snapshot(), &full)?);
            assert!(!contains_in(
                &tx.snapshot(),
                &pat(GraphMatch::Union, Some("b"), None)
            )?);
            assert!(contains_in(&before, &full)?);
            Ok(())
        })
        .unwrap();
        assert!(!contains_in(&ds.snapshot(), &full).unwrap());
        assert!(contains_in(&before, &full).unwrap());
        ds.transaction(|tx| {
            tx.remove_matching(&pat(GraphMatch::Union, None, None))?;
            assert!(!contains_in(
                &tx.snapshot(),
                &pat(GraphMatch::Union, None, None)
            )?);
            assert!(contains_in(&tx.snapshot(), &QuadPattern::any())?);
            Ok(())
        })
        .unwrap();
        assert!(!contains_in(&ds.snapshot(), &pat(GraphMatch::Union, None, None)).unwrap());
        assert!(contains_in(&before, &pat(GraphMatch::Union, None, None)).unwrap());
    }

    #[test]
    fn remove_matching_in_a_transaction() {
        let ds = data();
        let removed = ds
            .transaction(|tx| {
                let b = BlankNode::new("x").unwrap();
                tx.insert(QuadRef::new(
                    &b,
                    &n("p"),
                    &n("o"),
                    GraphName::DefaultGraph.as_ref(),
                ))?;
                // a label the transaction used names the node it made
                let mut p = QuadPattern::any();
                p.subject = Some(b.into());
                assert_eq!(tx.remove_matching(&p)?, 1);
                // the union graph removes the quads of every named graph
                let n2 = tx.remove_matching(&pat(GraphMatch::Union, Some("b"), None))?;
                assert_eq!(count_in(&tx.snapshot(), &QuadPattern::any())?, 3);
                Ok(n2)
            })
            .unwrap();
        assert_eq!(removed, 2);
        assert_eq!(ds.len(), 3);
    }

    #[test]
    fn branch_admin_checks_the_worker_caller_before_mutating() {
        let ds = data();
        ds.create_branch("work", &Default::default()).unwrap();
        ds.create_branch("peer", &Default::default()).unwrap();
        ds.create_branch(
            "child",
            &crate::branch::BranchOptions {
                from: "work".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let work = ds.branch("work").unwrap();
        let worker = TxnWorker::begin(&work, None).unwrap().unwrap();
        assert!(matches!(ds.branches(), Err(Error::Conflict(_))));
        for name in ["work", "child"] {
            assert!(matches!(ds.branch_info(name), Err(Error::Conflict(_))));
            assert!(matches!(
                ds.set_branch_note(name, Some("bad".into())),
                Err(Error::Conflict(_))
            ));
        }
        assert!(matches!(
            ds.delete_branch_with("peer", &Default::default()),
            Err(Error::Conflict(_))
        ));
        ds.set_branch_note("peer", Some("ok".into())).unwrap();
        data().branches().unwrap();
        let other = ds.clone();
        let (send, recv) = std::sync::mpsc::channel();
        let join = std::thread::spawn(move || send.send(other.branch_info("work")).unwrap());
        assert!(matches!(
            recv.recv_timeout(Duration::from_millis(50)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        worker.abort();
        assert!(
            recv.recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap()
                .note
                .is_none()
        );
        join.join().unwrap();
        assert!(ds.branch_info("child").unwrap().note.is_none());
        assert_eq!(ds.branch_info("peer").unwrap().note.as_deref(), Some("ok"));
        ds.delete_branch_with("peer", &Default::default()).unwrap();
    }

    /// A callback that starts a write on its query's dataset, or uses the transaction that
    /// runs its query, would wait for a lock or a thread that its own query holds.
    #[test]
    fn a_query_callback_cannot_wait_for_a_worker_of_its_dataset() {
        use crate::sparql::QueryOptions;
        use crate::sparql::extensions::{ExtensionRegistry, ScalarContext, ScalarDescriptor};
        use oxrdf::Term;

        let ds = data();
        let shared: Arc<parking_lot::Mutex<Option<Arc<TxnWorker>>>> = Default::default();
        let refused = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut registry = ExtensionRegistry::builder();
        let (target, open, count) = (ds.clone(), shared.clone(), refused.clone());
        registry
            .register_scalar(
                ScalarDescriptor::new(
                    "urn:test:write",
                    1..=1,
                    move |_: &ScalarContext<'_>, args: &[Term]| {
                        // Hiding the refusal does not hide it from the query.
                        let begun = TxnWorker::begin(&target, None);
                        let ran = open.lock().as_ref().map(|w| w.run(|_| Ok(())));
                        if begun.is_err() && ran.is_none_or(|r| r.is_err()) {
                            count.fetch_add(1, AtomicOrdering::Relaxed);
                        }
                        Ok(args[0].clone())
                    },
                )
                .unwrap(),
            )
            .unwrap();
        let opts = QueryOptions {
            extensions: Some(registry.build()),
            ..ds.query_options()
        };
        let text = "SELECT (<urn:test:write>(1) AS ?y) {}";
        assert!(ds.query_with(text, &opts).is_err());
        assert_eq!(refused.load(AtomicOrdering::Relaxed), 1);
        let worker = Arc::new(TxnWorker::begin(&ds, None).unwrap().unwrap());
        *shared.lock() = Some(worker.clone());
        let failed = worker.run(move |tx| Ok(tx.query_with(text, &opts).is_err()));
        assert!(failed.unwrap());
        assert_eq!(refused.load(AtomicOrdering::Relaxed), 2);
        shared.lock().take();
        drop(worker);
        // The lock is free again for a caller that is not in a callback.
        TxnWorker::begin(&ds, None).unwrap().unwrap().abort();
    }

    /// A callback of a submitted job can own the worker that runs it. Ending the
    /// transaction there must neither wait for the job nor commit.
    #[test]
    fn a_query_callback_cannot_end_the_transaction_that_runs_it() {
        use crate::sparql::QueryOptions;
        use crate::sparql::extensions::{ExtensionRegistry, ScalarContext, ScalarDescriptor};
        use oxrdf::Term;

        for commit in [true, false] {
            let ds = data();
            let before = ds.snapshot().commit;
            let slot: Arc<parking_lot::Mutex<Option<TxnWorker>>> = Default::default();
            let committed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mut registry = ExtensionRegistry::builder();
            let (open, landed) = (slot.clone(), committed.clone());
            registry
                .register_scalar(
                    ScalarDescriptor::new(
                        "urn:test:end",
                        1..=1,
                        move |_: &ScalarContext<'_>, args: &[Term]| {
                            let worker = open.lock().take().expect("the worker of this job");
                            if commit {
                                landed.store(worker.commit().is_ok(), AtomicOrdering::Relaxed);
                            } else {
                                worker.abort();
                            }
                            Ok(args[0].clone())
                        },
                    )
                    .unwrap(),
                )
                .unwrap();
            let opts = QueryOptions {
                extensions: Some(registry.build()),
                ..ds.query_options()
            };
            let worker = TxnWorker::begin(&ds, None).unwrap().unwrap();
            let (go, ready) = channel::<()>();
            let (replied, reply) = channel();
            worker
                .submit(
                    move |tx| {
                        ready.recv().unwrap();
                        tx.update_with("INSERT DATA { <urn:a> <urn:b> 1 }", &Default::default())?;
                        Ok(tx
                            .query_with("SELECT (<urn:test:end>(1) AS ?y) {}", &opts)
                            .is_err())
                    },
                    move |failed| {
                        let _ = replied.send(failed);
                    },
                )
                .unwrap();
            *slot.lock() = Some(worker);
            go.send(()).unwrap();
            let failed = reply
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("the callback does not wait for its own job");
            assert!(failed.unwrap(), "commit: {commit}");
            assert!(!committed.load(AtomicOrdering::Relaxed));
            // The lock comes free once the job ends, and nothing was committed.
            TxnWorker::begin(&ds, None).unwrap().unwrap().abort();
            assert_eq!(ds.snapshot().commit, before, "commit: {commit}");
        }
    }

    #[test]
    fn worker_reuses_only_clean_sessions_and_releases_the_dataset() {
        let ds = data();
        let weak = ds.state_reference();
        let start = || TxnWorker::begin(&ds, None).unwrap().unwrap();
        let id = |w: &TxnWorker| w.run(|_| Ok(std::thread::current().id())).unwrap();
        let first = start();
        let thread = id(&first);
        first.commit().unwrap();
        let second = start();
        assert_eq!(thread, id(&second));
        second.abort();
        let broken = start();
        assert_eq!(thread, id(&broken));
        assert!(broken.run::<()>(|_| panic!("job")).is_err());
        broken.abort();
        let replacement = start();
        assert_ne!(thread, id(&replacement));
        replacement.abort();
        drop(ds);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn worker_commits_aborts_and_promotes() {
        let ds = data();
        let head = ds.snapshot().commit;
        let w = TxnWorker::begin(&ds, None).unwrap().unwrap();
        assert_eq!(w.base_commit(), head);
        let quad = Quad::new(n("w"), n("p"), Literal::from(1), GraphName::DefaultGraph);
        let q = quad.clone();
        assert!(w.run(move |tx| tx.insert(q.as_ref())).unwrap());
        // the change is not visible outside until the commit
        assert!(!ds.contains(quad.as_ref()).unwrap());
        let r = w.commit().unwrap();
        assert!(r.committed);
        assert!(ds.contains(quad.as_ref()).unwrap());

        // an aborted worker leaves nothing and releases the lock
        let w = TxnWorker::begin(&ds, None).unwrap().unwrap();
        w.run(|tx| tx.remove_matching(&QuadPattern::any())).unwrap();
        w.abort();
        assert_eq!(ds.len(), 6);
        // so does a dropped one
        let w = TxnWorker::begin(&ds, None).unwrap().unwrap();
        drop(w);
        let w = TxnWorker::begin(&ds, None).unwrap().unwrap();
        w.abort();

        // promotion from the head succeeds, from an older commit fails
        let now = ds.snapshot().commit;
        assert!(now > head);
        assert!(TxnWorker::begin(&ds, Some(head)).unwrap().is_none());
        let w = TxnWorker::begin(&ds, Some(now)).unwrap().unwrap();
        // a request that fails leaves the transaction open
        assert!(
            w.run(|tx| tx.update_with("NOT SPARQL", &Default::default()))
                .is_err()
        );
        assert!(w.is_open());
        w.commit().unwrap();

        // a promotion that waits for the lock sees the commit that held it
        let w = TxnWorker::begin(&ds, None).unwrap().unwrap();
        let base = ds.snapshot().commit;
        let ds2 = ds.clone();
        let waiter =
            std::thread::spawn(move || TxnWorker::begin(&ds2, Some(base)).map(|w| w.is_some()));
        std::thread::sleep(std::time::Duration::from_millis(50));
        let q = Quad::new(n("w2"), n("p"), Literal::from(2), GraphName::DefaultGraph);
        w.run(move |tx| tx.insert(q.as_ref())).unwrap();
        w.commit().unwrap();
        assert!(!waiter.join().unwrap().unwrap());
    }

    #[test]
    fn worker_takes_a_small_request_at_once_when_none_is_pending() {
        let ds = data();
        let w = TxnWorker::begin(&ds, None).unwrap().unwrap();
        let quad = |l: &str| Quad::new(n(l), n("p"), Literal::from(1), GraphName::DefaultGraph);
        // the request runs on the thread that holds the writer lock
        let q = quad("here");
        let here = w.try_here(move |tx| {
            assert_eq!(std::thread::current().name(), Some("sparkles-txn"));
            tx.insert(q.as_ref())
        });
        assert!(matches!(here, Ok(Ok(true))));
        // ids from `intern_term` name the same quad as `insert`
        let q = quad("here");
        let again = w.try_here(move |tx| {
            let ids = [
                tx.intern_term(&q.subject.clone().into())?,
                tx.intern_term(&q.predicate.clone().into())?,
                tx.intern_term(&q.object)?,
                Id::DEFAULT_GRAPH,
            ];
            tx.insert_ids(ids)
        });
        assert!(matches!(again, Ok(Ok(false))));
        // a request that the worker has not finished is not overtaken
        let (go, wait) = channel::<()>();
        let (done, finished) = channel::<()>();
        w.submit(
            move |_| {
                wait.recv().unwrap();
                Ok(())
            },
            move |_: Result<()>| done.send(()).unwrap(),
        )
        .unwrap();
        assert!(w.try_here(|_| Ok(())).is_err());
        go.send(()).unwrap();
        finished.recv().unwrap();
        // a submitted request ends only after its reply has returned
        let deadline = Instant::now() + Duration::from_secs(5);
        while w.try_here(|_| Ok(())).is_err() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        // a request that fails leaves the transaction open
        assert!(matches!(
            w.try_here(|_| Err::<(), _>(Error::Cancelled)),
            Ok(Err(Error::Cancelled))
        ));
        assert!(w.is_open());
        let r = w.commit().unwrap();
        assert_eq!(r.commit.inserted, 1);
        assert!(ds.contains(quad("here").as_ref()).unwrap());

        // a panic in a request ends the transaction without a commit
        let w = TxnWorker::begin(&ds, None).unwrap().unwrap();
        let q = quad("lost");
        assert!(matches!(
            w.try_here(move |tx| tx.insert(q.as_ref())),
            Ok(Ok(true))
        ));
        let panicked = w.try_here(|_| -> Result<()> { panic!("request") });
        assert!(matches!(panicked, Ok(Err(_))));
        assert!(matches!(w.try_here(|_| Ok(())), Ok(Err(_))));
        assert!(w.commit().is_err());
        assert!(!ds.contains(quad("lost").as_ref()).unwrap());

        // so does a panic in the reply of a submitted request
        let w = TxnWorker::begin(&ds, None).unwrap().unwrap();
        let q = quad("lost");
        w.submit(move |tx| tx.insert(q.as_ref()), |_| panic!("reply"))
            .unwrap();
        assert!(w.commit().is_err());
        assert!(!ds.contains(quad("lost").as_ref()).unwrap());

        // dropping the worker rolls back what `try_here` wrote
        let w = TxnWorker::begin(&ds, None).unwrap().unwrap();
        let q = quad("lost");
        assert!(matches!(
            w.try_here(move |tx| tx.insert(q.as_ref())),
            Ok(Ok(true))
        ));
        drop(w);
        TxnWorker::begin(&ds, None).unwrap().unwrap().abort();
        assert!(!ds.contains(quad("lost").as_ref()).unwrap());
    }

    #[test]
    fn requests_and_replies_cannot_wait_for_their_own_worker() {
        const PATIENCE: Duration = Duration::from_secs(10);
        let ds = data();
        let w = Arc::new(TxnWorker::begin(&ds, None).unwrap().unwrap());

        // from a reply
        let own = w.clone();
        let (send, recv) = channel();
        w.submit(
            |_| Ok(()),
            move |_: Result<()>| {
                let gave_back = own.try_here(|_| Ok(())).is_err();
                let refused = own.run(|_| Ok(())).is_err();
                // queueing another request without waiting is allowed
                let queued = own.submit(|_| Ok(()), |_| ()).is_ok();
                drop(own);
                let _ = send.send([gave_back, refused, queued]);
            },
        )
        .unwrap();
        assert_eq!(recv.recv_timeout(PATIENCE), Ok([true; 3]));

        // from a request
        let own = w.clone();
        let (send, recv) = channel();
        w.submit(
            move |_| {
                Ok([
                    own.try_here(|_| Ok(())).is_err(),
                    own.run(|_| Ok(())).is_err(),
                ])
            },
            move |r| {
                let _ = send.send(r.unwrap());
            },
        )
        .unwrap();
        assert_eq!(recv.recv_timeout(PATIENCE), Ok([true; 2]));

        // a reply that owns the worker cannot commit it, and the transaction rolls back
        let q = Quad::new(n("own"), n("p"), Literal::from(1), GraphName::DefaultGraph);
        let insert = q.clone();
        w.run(move |tx| tx.insert(insert.as_ref())).unwrap();
        let own = w.clone();
        let (go, wait) = channel::<()>();
        let (send, recv) = channel();
        w.submit(
            |_| Ok(()),
            move |_: Result<()>| {
                let _ = wait.recv();
                let refused = Arc::try_unwrap(own).ok().map(|w| w.commit().is_err());
                let _ = send.send(refused);
            },
        )
        .unwrap();
        drop(w);
        go.send(()).unwrap();
        assert_eq!(recv.recv_timeout(PATIENCE), Ok(Some(true)));
        TxnWorker::begin(&ds, None).unwrap().unwrap().abort();
        assert!(!ds.contains(q.as_ref()).unwrap());
    }

    #[test]
    fn a_request_that_finds_the_worker_idle_runs_before_later_ones() {
        for waits in [false, true] {
            let ds = data();
            let w = TxnWorker::begin(&ds, None).unwrap().unwrap();
            let order = Arc::new(parking_lot::Mutex::new(Vec::new()));
            let (claimed, is_claimed) = channel::<()>();
            let (overtook, has_overtaken) = channel::<()>();
            // Hold `try_here` after it found the worker idle, and give the other caller
            // time to queue its request first, which it must not be able to do.
            *w.requests.before_enqueue.lock() = Some(Box::new(move || {
                claimed.send(()).unwrap();
                let _ = has_overtaken.recv_timeout(Duration::from_millis(200));
            }));
            std::thread::scope(|s| {
                let (w, order) = (&w, &order);
                s.spawn(move || {
                    is_claimed.recv_timeout(Duration::from_secs(10)).unwrap();
                    let log = order.clone();
                    let later = move |_: &mut Transaction<'_>| {
                        log.lock().push("later");
                        Ok(())
                    };
                    if waits {
                        w.run(later).unwrap();
                    } else {
                        w.submit(later, |_| ()).unwrap();
                    }
                    let _ = overtook.send(());
                });
                let log = order.clone();
                let first = w.try_here(move |_| {
                    log.lock().push("first");
                    Ok(())
                });
                assert!(matches!(first, Ok(Ok(()))));
            });
            w.commit().unwrap();
            assert_eq!(*order.lock(), ["first", "later"], "waits: {waits}");
        }
    }

    #[test]
    fn controlled_worker_waits_return_the_original_error() {
        use crate::guard::WriteOptions;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        for case in 0..3 {
            let ds = data();
            let held = TxnWorker::begin(&ds, None).unwrap().unwrap();
            let cancel = Arc::new(AtomicBool::new(false));
            let opts = match case {
                0 => WriteOptions {
                    no_wait: true,
                    ..Default::default()
                },
                1 => WriteOptions {
                    deadline: Some(Instant::now() + Duration::from_millis(40)),
                    ..Default::default()
                },
                _ => WriteOptions {
                    cancel: Some(cancel.clone()),
                    ..Default::default()
                },
            };
            let other = ds.clone();
            let (send, recv) = channel();
            let waiter = std::thread::spawn(move || {
                let result = TxnWorker::begin_with(&other, None, opts).map(|w| {
                    if let Some(w) = w {
                        w.abort();
                    }
                });
                let _ = send.send(result);
            });
            if case == 2 {
                let end = Instant::now() + Duration::from_secs(1);
                while ds.store().writers_waiting() == 0 && Instant::now() < end {
                    std::thread::yield_now();
                }
                cancel.store(true, Ordering::Relaxed);
            }
            // Release the holder even if the regression returns no reply. The test
            // fails promptly instead of leaving a worker stuck behind its own fixture.
            let result = recv.recv_timeout(Duration::from_secs(1));
            held.abort();
            waiter.join().unwrap();
            let error = result.unwrap().unwrap_err();
            assert!(matches!(
                (case, error),
                (0, Error::WriterBusy) | (1, Error::Timeout) | (2, Error::Cancelled)
            ));
            TxnWorker::begin(&ds, None).unwrap().unwrap().abort();
            assert_eq!(ds.len(), 5);
        }
    }

    /// The options of a query whose DESCRIBE calls `callback`.
    fn described_by(
        callback: impl Fn(
            &crate::sparql::extensions::ScalarContext<'_>,
            &oxrdf::Term,
        )
            -> std::result::Result<String, crate::sparql::extensions::ScalarError>
        + Send
        + Sync
        + 'static,
    ) -> crate::sparql::QueryOptions {
        let handler =
            crate::sparql::describe::CallbackHandler::new("test", Vec::new(), callback).unwrap();
        let mut opts = crate::sparql::QueryOptions::default();
        opts.describe.mode = handler.mode();
        opts.describe_handler = Some(Arc::new(handler));
        opts
    }

    /// A callback of a transaction's query that waits for a writer on another thread
    /// gets an answer, whether the writer began to wait before the callback or in it.
    #[test]
    fn a_writer_does_not_wait_for_a_transaction_that_waits_for_a_callback() {
        use crate::sparql::extensions::ScalarContext;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let ds = data();
        let worker = TxnWorker::begin(&ds, None).unwrap().unwrap();
        let refusals = Arc::new(AtomicUsize::new(0));
        let writers: [fn(&Dataset) -> crate::Result<()>; 7] = [
            |ds| TxnWorker::begin(ds, None).map(|w| w.unwrap().abort()),
            |ds| {
                ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
                    .map(drop)
            },
            |ds| {
                ds.load_str("<urn:s> <urn:p> <urn:o> .", RdfFormat::NTriples)
                    .map(drop)
            },
            |ds| ds.compact(),
            |ds| {
                ds.store()
                    .write_admitted(crate::commit::CommitKind::Reason, Default::default())
                    .map(drop)
            },
            |ds| ds.store().set_role(Default::default()),
            |ds| ds.store().promote().map(drop),
        ];
        for write in writers {
            for before in [false, true] {
                let start = {
                    let ds = ds.clone();
                    move || {
                        let ds = ds.clone();
                        std::thread::spawn(move || write(&ds))
                    }
                };
                let waiting = parking_lot::Mutex::new(before.then(|| {
                    let writer = start();
                    std::thread::sleep(Duration::from_millis(100));
                    assert!(!writer.is_finished());
                    writer
                }));
                let refused = refusals.clone();
                let opts = described_by(move |_: &ScalarContext<'_>, _: &oxrdf::Term| {
                    let writer = waiting.lock().take().unwrap_or_else(&start);
                    let error = writer.join().unwrap().unwrap_err();
                    assert!(matches!(error, Error::WriterBusy), "{error}");
                    refused.fetch_add(1, Ordering::Relaxed);
                    Ok("CONSTRUCT WHERE { ?resource ?p ?o }".to_owned())
                });
                let described = worker
                    .run(move |tx| {
                        let r = tx.query_with("DESCRIBE <http://ex.org/a>", &opts)?;
                        Ok(r.triples().len())
                    })
                    .unwrap();
                assert_eq!(described, 2);
            }
        }
        assert_eq!(refusals.load(Ordering::Relaxed), 14);
        // a writer waits again for the transaction
        let next = {
            let ds = ds.clone();
            std::thread::spawn(move || writers[1](&ds))
        };
        std::thread::sleep(Duration::from_millis(100));
        assert!(!next.is_finished());
        worker.abort();
        next.join().unwrap().unwrap();
        assert_eq!(ds.len(), 6);
    }

    /// A read of the head or of an earlier commit on another thread goes on while the
    /// transaction waits for the callback that waits for the read.
    #[test]
    fn a_historical_read_does_not_wait_for_a_transaction_that_waits_for_a_callback() {
        use crate::history::{At, HistoryOptions};
        use crate::sparql::extensions::ScalarContext;

        let ds = data();
        let old = ds.head_commit().seq;
        ds.store()
            .create_snapshot("before", &At::Head, None)
            .unwrap();
        ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
            .unwrap();
        let worker = TxnWorker::begin(&ds, None).unwrap().unwrap();
        let head = worker.base_commit();
        let reader = ds.clone();
        let opts = described_by(move |_: &ScalarContext<'_>, _: &oxrdf::Term| {
            let ds = reader.clone();
            let read = std::thread::spawn(move || {
                assert_eq!(ds.head_commit().seq, head);
                for deadline in [None, Some(Instant::now() + Duration::from_secs(60))] {
                    let controls = HistoryOptions {
                        deadline,
                        ..Default::default()
                    };
                    for (at, commit) in [
                        (At::Head, head),
                        (At::Commit(head), head),
                        (At::Commit(old), old),
                        (At::Snapshot("before".into()), old),
                    ] {
                        let (snap, _) = ds.store().snapshot_at(&at, &controls).unwrap();
                        assert_eq!(snap.commit, commit);
                    }
                }
            });
            read.join().unwrap();
            Ok("CONSTRUCT WHERE { ?resource ?p ?o }".to_owned())
        });
        let described = worker
            .run(move |tx| {
                let r = tx.query_with("DESCRIBE <http://ex.org/a>", &opts)?;
                Ok(r.triples().len())
            })
            .unwrap();
        assert_eq!(described, 2);
        worker.abort();
    }

    /// A callback that changes the replication role of its own dataset is refused.
    #[test]
    fn a_callback_cannot_change_the_role_of_its_dataset() {
        use crate::sparql::extensions::ScalarContext;

        let ds = data();
        let worker = TxnWorker::begin(&ds, None).unwrap().unwrap();
        let own = ds.clone();
        let opts = described_by(move |_: &ScalarContext<'_>, _: &oxrdf::Term| {
            assert!(own.store().set_role(Default::default()).is_err());
            Ok("CONSTRUCT {} WHERE {}".to_owned())
        });
        assert!(
            worker
                .run(move |tx| {
                    tx.query_with("DESCRIBE <http://ex.org/a>", &opts)
                        .map(|r| r.triples().len())
                })
                .is_err()
        );
        worker.abort();
        assert_eq!(ds.len(), 5);
    }

    #[test]
    fn controlled_worker_cancellation_prevents_commit() {
        use crate::guard::WriteOptions;
        use std::sync::atomic::{AtomicBool, Ordering};

        let ds = data();
        let before = ds.snapshot().commit;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker = TxnWorker::begin_with(
            &ds,
            None,
            WriteOptions {
                cancel: Some(cancel.clone()),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        worker
            .run(|tx| {
                tx.update_with(
                    "INSERT DATA { <urn:pending> <urn:p> 1 }",
                    &Default::default(),
                )
            })
            .unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(worker.commit(), Err(Error::Cancelled)));
        assert_eq!(ds.snapshot().commit, before);
        assert_eq!(ds.len(), 5);
        TxnWorker::begin(&ds, None).unwrap().unwrap().abort();
    }

    #[test]
    fn controlled_transactions_preserve_preconditions_and_messages() {
        use crate::guard::{Precondition, WriteOptions};

        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        let opts = WriteOptions {
            precondition: Some(Precondition::new(|_| Err(Error::Cancelled))),
            ..Default::default()
        };
        assert!(matches!(
            TxnWorker::begin_with(&ds, None, opts),
            Err(Error::Cancelled)
        ));
        let (_, receipt) = ds
            .transaction_receipt_with(
                WriteOptions {
                    message: Some(Arc::from("controlled commit")),
                    ..Default::default()
                },
                |tx| tx.update_with("INSERT DATA { <urn:s> <urn:p> 1 }", &Default::default()),
            )
            .unwrap();
        assert_eq!(
            ds.history()
                .annotation(receipt.commit.seq)
                .unwrap()
                .message
                .as_deref(),
            Some("controlled commit")
        );
    }

    /// A dataset whose default graph reads as the union of the named graphs, with
    /// 10,000 quads in the stored default graph and none in a named graph. A scan of the
    /// default graph then reads every key and matches none of them.
    fn union_default() -> Dataset {
        let ds = Dataset::from_store(crate::store::Store::in_memory(crate::store::StoreOptions {
            union_default_graph: true,
            ..Default::default()
        }));
        let text: String = (0..10_000)
            .map(|i| format!("<http://ex.org/s{i}> <http://ex.org/p> <http://ex.org/o> .\n"))
            .collect();
        ds.load_str(&text, RdfFormat::NTriples).unwrap();
        ds
    }

    #[test]
    fn a_checked_scan_checks_before_each_batch_it_reads() {
        let ds = union_default();
        let default = pat(GraphMatch::Default, None, None);
        // a check that never stops runs before each of the three batches of keys, once
        // more where the scan ends and within the index reads, although no key matches
        let mut checks = 0;
        let mut scan = quads_in(ds.snapshot(), &default);
        assert!(
            scan.next_ids_checked(|| {
                checks += 1;
                Ok(())
            })
            .is_none()
        );
        assert!(checks >= 4, "{checks} checks");
        // a check that fails stops the scan at the next batch and ends it
        let mut checks = 0;
        let mut scan = quads_in(ds.snapshot(), &default);
        let stop = |checks: &mut u32| {
            *checks += 1;
            if *checks == 2 {
                Err(crate::Error::Cancelled)
            } else {
                Ok(())
            }
        };
        assert!(matches!(
            scan.next_ids_checked(|| stop(&mut checks)),
            Some(Err(crate::Error::Cancelled))
        ));
        assert_eq!(checks, 2);
        assert!(scan.next_ids_checked(|| stop(&mut checks)).is_none());
        // the unchecked scan of every graph gives every quad
        let mut scan = quads_in(ds.snapshot(), &QuadPattern::any());
        let mut n = 0;
        while let Some(q) = scan.next_ids() {
            q.unwrap();
            n += 1;
        }
        assert_eq!(n, 10_000);
    }

    /// A stream reader that gives one byte of a gzip header and then fails every read
    /// with `Cancelled`, as the Node.js upload reader does once its load is aborted.
    struct CancelledAfterFirst(bool);
    impl std::io::Read for CancelledAfterFirst {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if std::mem::replace(&mut self.0, true) {
                return Err(std::io::Error::other(crate::Error::Cancelled));
            }
            out[0] = 0x1f;
            Ok(1)
        }
    }

    #[test]
    fn a_stream_cancelled_within_its_compression_header_stops_the_parse() {
        // The read ahead for the compression header retries an interrupted read, so a
        // cancelled stream fails with `Cancelled` inside another kind of I/O error, which
        // the loader gives back as `Cancelled`.
        for compression in [crate::codec::Codec::Gzip, crate::codec::Codec::None] {
            let mut source = crate::io::Source::from_reader(
                CancelledAfterFirst(false),
                crate::io::RdfSyntax::Rdf(RdfFormat::NTriples),
                None,
            );
            source.compression = Some(compression);
            let (done, result) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = done.send(crate::io::parse_source_into(&source, |_| Ok(())).map(|_| ()));
            });
            let r = result.recv_timeout(std::time::Duration::from_secs(10));
            assert!(
                matches!(r, Ok(Err(crate::Error::Cancelled))),
                "{compression:?}: {r:?}"
            );
        }
        let e = std::io::Error::other(crate::Error::Cancelled);
        assert_ne!(e.kind(), std::io::ErrorKind::Interrupted);
        assert!(matches!(crate::codec::io_error(e), crate::Error::Cancelled));
    }

    #[test]
    fn a_checked_scan_checks_while_it_passes_over_staged_deletions() {
        // 10,000 quads in the base index, all removed by the transaction, so one batch of
        // the transaction's scan passes over every deleted base key and gives none
        let ds = union_default();
        ds.compact().unwrap();
        ds.transaction(|tx| {
            assert_eq!(tx.remove_matching(&QuadPattern::any())?, 10_000);
            let snap = tx.snapshot();
            let mut checks = 0u32;
            let mut scan = quads_in(snap.clone(), &QuadPattern::any());
            assert!(
                scan.next_ids_checked(|| {
                    checks += 1;
                    Ok(())
                })
                .is_none()
            );
            // the merge checks as it passes over the deleted keys, not only once per batch
            assert!(checks > 1_000, "{checks} checks");
            // a check that fails inside the merge stops the scan there and ends it
            let mut checks = 0u32;
            let mut scan = quads_in(snap, &QuadPattern::any());
            assert!(matches!(
                scan.next_ids_checked(|| {
                    checks += 1;
                    if checks == 100 {
                        Err(crate::Error::Cancelled)
                    } else {
                        Ok(())
                    }
                }),
                Some(Err(crate::Error::Cancelled))
            ));
            assert_eq!(checks, 100);
            assert!(scan.next_ids_checked(|| Ok(())).is_none());
            Ok(())
        })
        .unwrap();
        assert!(ds.snapshot().is_empty());
    }
}
