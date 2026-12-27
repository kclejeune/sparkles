//! Write transactions backed by [`sparkles::embed::TxnWorker`]. The store's writer lock
//! must stay on the thread that took it, so the shared worker thread owns the transaction
//! while Python callers dispatch operations and wait without the GIL.

use crate::dataset::{QueryArgs, query_args, query_options, result_to_py};
use crate::errors::{EngineResult, new_err};
use crate::interrupt;
use crate::query_options::ServiceOptions;
use crate::results::PyUpdateStats;
use crate::terms::{
    graph_from_py, named_node_from_py, opt, quad_from_py, subject_from_py, term_from_py,
};
use oxrdf::{GraphName, NamedOrBlankNode, Quad, Term};
use pyo3::prelude::*;
use pyo3::types::{PyList, PyTuple};
use sparkles::embed::TxnWorker;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

/// The thread of the open transaction of a dataset, if any: a write on the dataset from
/// that thread would wait for its own lock.
pub type WriterSlot = Arc<Mutex<Option<ThreadId>>>;

/// The worker and owning dataset handle: open, lent to a request in progress, or gone.
enum Slot {
    Open(TxnWorker, sparkles::Dataset),
    Busy,
    Ended,
}

fn ended() -> sparkles::Error {
    sparkles::Error::invalid("the transaction has ended")
}

/// A write transaction: `with dataset.transaction() as tx:` commits at the end of the
/// block, or rolls back if it raises.
#[pyclass(frozen, module = "sparkles", name = "Transaction")]
pub struct PyTransaction {
    slot: Mutex<Slot>,
    /// Set by a failure that may have left part of its changes behind.
    aborted: Arc<Mutex<Option<String>>>,
    writer: WriterSlot,
    /// the thread that began it
    owner: ThreadId,
    /// the dataset's query defaults when the transaction began
    defaults: sparkles::sparql::QueryOptions,
    service: ServiceOptions,
}

/// Refuse a transaction inside a callback of a query. The callback's own transaction
/// waits for the callback, so a request on it would never be answered. The refusal also
/// fails the callback's query, so a callback cannot catch it and go on.
fn refuse_in_callback(py: Python<'_>) -> PyResult<()> {
    if crate::describe::in_callback() {
        crate::describe::refuse_transaction();
        return Err(crate::errors::invalid(py, crate::describe::TRANSACTION));
    }
    Ok(())
}

impl PyTransaction {
    /// Begin a transaction on `ds`: waits for the writer lock without the GIL.
    pub(crate) fn begin_with(
        py: Python<'_>,
        ds: sparkles::Dataset,
        writer: WriterSlot,
        options: sparkles::guard::WriteOptions,
        service: ServiceOptions,
    ) -> PyResult<Self> {
        refuse_in_callback(py)?;
        let defaults = ds.query_options();
        let owner = std::thread::current().id();
        let worker = py
            .detach(|| TxnWorker::begin_for_caller(&ds, None, options, owner))
            .py(py)?
            .ok_or_else(|| new_err(py, "SparklesError", "the transaction did not start"))?;
        *writer.lock().unwrap() = Some(owner);
        Ok(PyTransaction {
            slot: Mutex::new(Slot::Open(worker, ds)),
            aborted: Arc::new(Mutex::new(None)),
            writer,
            owner,
            defaults,
            service,
        })
    }

    /// Take the worker for one request, waiting without the GIL while another thread
    /// uses it.
    fn take(&self, py: Python<'_>) -> PyResult<(TxnWorker, sparkles::Dataset)> {
        refuse_in_callback(py)?;
        // the usual case: the worker is free, so there is nothing to wait for
        {
            let mut slot = self.slot.lock().unwrap();
            if matches!(*slot, Slot::Open(..))
                && let Slot::Open(w, ds) = std::mem::replace(&mut *slot, Slot::Busy)
            {
                return Ok((w, ds));
            }
        }
        py.detach(|| {
            loop {
                let mut slot = self.slot.lock().unwrap();
                match std::mem::replace(&mut *slot, Slot::Busy) {
                    Slot::Open(w, ds) => return Ok((w, ds)),
                    Slot::Busy => {}
                    Slot::Ended => {
                        *slot = Slot::Ended;
                        return Err(ended());
                    }
                }
                drop(slot);
                std::thread::sleep(Duration::from_millis(1));
            }
        })
        .py(py)
    }

    fn put_back(&self, worker: TxnWorker, ds: sparkles::Dataset) {
        *self.slot.lock().unwrap() = Slot::Open(worker, ds);
    }

    fn check_aborted(&self, py: Python<'_>) -> PyResult<()> {
        if let Some(why) = self.aborted.lock().unwrap().clone() {
            return Err(sparkles::Error::invalid(format!(
                "the transaction was aborted by an earlier failure: roll it back ({why})"
            )))
            .py(py);
        }
        Ok(())
    }

    /// Run a short transaction operation without signal polling, using `try_here` when
    /// the worker is idle, which spins for the answer before it sleeps.
    fn run_op<R, F>(&self, py: Python<'_>, f: F) -> PyResult<R>
    where
        R: Send + 'static,
        F: FnOnce(&mut sparkles::Transaction<'_>) -> sparkles::Result<R> + Send + 'static,
    {
        let (worker, ds) = self.take(py)?;
        if let Err(err) = self.check_aborted(py) {
            self.put_back(worker, ds);
            return Err(err);
        }
        let result = py.detach(|| match worker.try_here(f) {
            Ok(r) => r,
            Err(f) => worker.run(f),
        });
        if worker.is_open() {
            self.put_back(worker, ds);
        } else {
            *self.slot.lock().unwrap() = Slot::Ended;
            self.release();
            py.detach(move || drop((worker, ds)));
        }
        result.py(py)
    }

    /// Submit a cancellable operation to the worker and wait without the GIL while
    /// running Python's signal handlers.
    fn call_interruptible<R, F>(&self, py: Python<'_>, flag: &AtomicBool, make: F) -> PyResult<R>
    where
        R: Send + 'static,
        F: FnOnce(
            sparkles::Dataset,
        )
            -> Box<dyn FnOnce(&mut sparkles::Transaction<'_>) -> sparkles::Result<R> + Send>,
    {
        let (worker, ds) = self.take(py)?;
        if let Err(err) = self.check_aborted(py) {
            self.put_back(worker, ds);
            return Err(err);
        }
        let f = make(ds.clone());
        let (tx, rx) = channel();
        if let Err(e) = worker.submit(
            move |t| f(t),
            move |r| {
                let _ = tx.send(r);
            },
        ) {
            *self.slot.lock().unwrap() = Slot::Ended;
            self.release();
            py.detach(move || drop((worker, ds)));
            return Err(e).py(py);
        }
        let (_rx, answer) = interrupt::wait(py, flag, rx);
        match answer {
            Ok(Some(r)) => {
                if worker.is_open() {
                    self.put_back(worker, ds);
                } else {
                    *self.slot.lock().unwrap() = Slot::Ended;
                    self.release();
                    py.detach(move || drop((worker, ds)));
                }
                r.py(py)
            }
            Ok(None) => {
                *self.slot.lock().unwrap() = Slot::Ended;
                self.release();
                py.detach(move || drop((worker, ds)));
                Err(ended()).py(py)
            }
            Err(e) => {
                if worker.is_open() {
                    self.put_back(worker, ds);
                } else {
                    *self.slot.lock().unwrap() = Slot::Ended;
                    self.release();
                    py.detach(move || drop((worker, ds)));
                }
                Err(e)
            }
        }
    }

    /// End the transaction with commit or rollback, joining the worker and releasing
    /// the dataset handle without the GIL.
    fn end(&self, py: Python<'_>, commit: bool) -> PyResult<()> {
        // A refused request leaves the transaction open and registered.
        let (worker, ds) = self.take(py)?;
        *self.slot.lock().unwrap() = Slot::Ended;
        self.release();
        if commit {
            if let Some(why) = self.aborted.lock().unwrap().clone() {
                py.detach(move || {
                    worker.abort();
                    drop(ds);
                });
                return Err(sparkles::Error::invalid(format!(
                    "the transaction was aborted by an earlier failure and has been rolled back: {why}"
                )))
                .py(py);
            }
            py.detach(move || {
                let r = worker.commit().map(|_| ());
                drop(ds);
                r
            })
            .py(py)
        } else {
            py.detach(move || {
                worker.abort();
                drop(ds);
            });
            Ok(())
        }
    }

    fn release(&self) {
        let mut w = self.writer.lock().unwrap();
        if *w == Some(self.owner) {
            *w = None;
        }
    }

    fn is_open(&self) -> bool {
        matches!(*self.slot.lock().unwrap(), Slot::Open(..) | Slot::Busy)
    }

    fn run_query<'py>(
        &self,
        py: Python<'py>,
        query: &str,
        args: QueryArgs<'py>,
        service: &ServiceOptions,
        want: Option<&[sparkles::sparql::QueryKind]>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let (mut opts, at) = query_options(&args)?;
        crate::dataset::apply_base(&mut opts, &self.defaults, &args)?;
        service.apply(&mut opts);
        if at.is_some() {
            return Err(crate::errors::invalid(
                py,
                "a query in a transaction reads the transaction's state: `at` is for queries on the dataset",
            ));
        }
        let flag = opts.cancel.clone().unwrap_or_default();
        let include = args.include_inferred;
        let inference = args.overrides()?;
        let q = query.to_string();
        let result = self.call_interruptible(py, &flag, move |ds| {
            Box::new(move |tx| {
                inference.apply_write(&ds, include, &mut opts)?;
                ds.select_describe_handler(&mut opts);
                tx.query_with(&q, &opts)
            })
        });
        let result = interrupt::settle_read(py, result)?;
        result_to_py(py, result, want)
    }
}

impl Drop for PyTransaction {
    fn drop(&mut self) {
        // Synchronously roll back, join the worker, and release the dataset handle so
        // an immediate persistent-directory reopen after implicit drop cannot race.
        let slot = self.slot.get_mut().unwrap_or_else(|e| e.into_inner());
        match std::mem::replace(slot, Slot::Ended) {
            Slot::Open(worker, ds) => {
                worker.abort();
                self.release();
                drop(ds);
            }
            Slot::Busy => {
                self.release();
            }
            Slot::Ended => {}
        }
    }
}

#[pymethods]
impl PyTransaction {
    /// Add a quad (or a triple, to the default graph); true if it was new.
    fn add(&self, py: Python<'_>, quad: &Bound<'_, PyAny>) -> PyResult<bool> {
        let q = quad_from_py(quad)?;
        self.run_op(py, move |tx| tx.insert_linked(q.as_ref()))
    }

    /// Remove a quad; true if it was present.
    fn remove(&self, py: Python<'_>, quad: &Bound<'_, PyAny>) -> PyResult<bool> {
        let q = quad_from_py(quad)?;
        self.run_op(py, move |tx| tx.remove(q.as_ref()))
    }

    /// Add quads (triples go to the default graph); returns how many were new.
    fn extend(&self, py: Python<'_>, quads: &Bound<'_, PyAny>) -> PyResult<u64> {
        let quads = quads
            .try_iter()?
            .map(|q| quad_from_py(&q?))
            .collect::<PyResult<Vec<_>>>()?;
        self.run_op(py, move |tx| {
            quads
                .iter()
                .try_fold(0u64, |n, q| Ok(n + tx.insert_linked(q.as_ref())? as u64))
        })
    }

    /// `Dataset._apply` in this transaction. A failure leaves the transaction to be
    /// rolled back.
    fn _apply(
        &self,
        py: Python<'_>,
        ops: &Bound<'_, PyAny>,
    ) -> PyResult<(u64, u64, BTreeMap<String, String>)> {
        let ops = ops_from_py(ops)?;
        let aborted = self.aborted.clone();
        self.run_op(py, move |tx| {
            let r = apply_ops(tx, &ops);
            if let Err(e) = &r {
                *aborted.lock().unwrap() = Some(e.to_string());
            }
            r
        })
    }

    /// The quads matching a pattern, with this transaction's changes.
    #[pyo3(signature = (subject = None, predicate = None, object = None, graph_name = None))]
    fn quads_for_pattern<'py>(
        &self,
        py: Python<'py>,
        subject: Option<&Bound<'py, PyAny>>,
        predicate: Option<&Bound<'py, PyAny>>,
        object: Option<&Bound<'py, PyAny>>,
        graph_name: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyList>> {
        let g = opt(graph_name, graph_from_py)?;
        let s = opt(subject, subject_from_py)?;
        let p = opt(predicate, named_node_from_py)?;
        let o = opt(object, term_from_py)?;
        let quads = self.run_op(py, move |tx| {
            tx.find(
                g.as_ref().map(GraphName::as_ref),
                s.as_ref(),
                p.as_ref(),
                o.as_ref(),
            )
        })?;
        let items = quads
            .into_iter()
            .map(|q| crate::terms::quad_to_py(py, q))
            .collect::<PyResult<Vec<_>>>()?;
        PyList::new(py, items)
    }

    /// `quads_for_pattern` as a `QuadIterator` (for `sparkles.rdflib`).
    #[pyo3(signature = (subject = None, predicate = None, object = None, graph_name = None))]
    fn _quads_iter(
        &self,
        py: Python<'_>,
        subject: Option<&Bound<'_, PyAny>>,
        predicate: Option<&Bound<'_, PyAny>>,
        object: Option<&Bound<'_, PyAny>>,
        graph_name: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<crate::results::PyQuadIterator> {
        let g = opt(graph_name, graph_from_py)?;
        let s = opt(subject, subject_from_py)?;
        let p = opt(predicate, named_node_from_py)?;
        let o = opt(object, term_from_py)?;
        let quads = self.run_op(py, move |tx| {
            tx.find(
                g.as_ref().map(GraphName::as_ref),
                s.as_ref(),
                p.as_ref(),
                o.as_ref(),
            )
        })?;
        Ok(crate::results::PyQuadIterator::from_vec(quads))
    }

    fn __contains__(&self, py: Python<'_>, quad: &Bound<'_, PyAny>) -> PyResult<bool> {
        let q = quad_from_py(quad)?;
        self.run_op(py, move |tx| {
            use sparkles::embed::{GraphMatch, QuadPattern, contains_in};
            let graph = match q.graph_name {
                oxrdf::GraphName::DefaultGraph => GraphMatch::Default,
                oxrdf::GraphName::NamedNode(n) => GraphMatch::Named(n.into()),
                oxrdf::GraphName::BlankNode(b) => GraphMatch::Named(b.into()),
            };
            contains_in(
                &tx.snapshot(),
                &QuadPattern {
                    graph,
                    subject: Some(q.subject),
                    predicate: Some(q.predicate),
                    object: Some(q.object),
                },
            )
        })
    }

    /// Run an algorithm on the transaction's private snapshot.
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature=(request,*,include_inferred=None,inference=None,timeout=None,max_memory_bytes=None,cancel=None))]
    fn algorithm_stats<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'py, PyAny>,
        include_inferred: Option<bool>,
        inference: Option<Bound<'py, PyAny>>,
        timeout: Option<f64>,
        max_memory_bytes: Option<u64>,
        cancel: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let args = crate::dataset::QueryArgs {
            include_inferred,
            inference,
            timeout,
            max_memory_bytes,
            cancel,
            ..Default::default()
        };
        let req = crate::algorithms::parse_request(request)?;
        let (mut opts, _) = query_options(&args)?;
        crate::dataset::apply_base(&mut opts, &self.defaults, &args)?;
        let flag = opts.cancel.clone().unwrap_or_default();
        let inference = args.overrides()?;
        let text = self.call_interruptible(py, &flag, move |ds| {
            Box::new(move |tx| {
                inference.apply_write(&ds, include_inferred, &mut opts)?;
                ds.algorithms().stats_of(tx.snapshot(), &req, &opts)
            })
        })?;
        crate::algorithms::stats_to_py(py, text)
    }

    /// Run a SPARQL query that sees this transaction's changes: `QuerySolutions` for
    /// SELECT, `bool` for ASK, `QueryTriples` for CONSTRUCT and DESCRIBE.
    #[pyo3(signature = (query, *, base_iri = None, prefixes = None, bindings = None, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, describe = None, aggregate_errors = None, no_cache = false, allow_service = None, service_allowlist = None, allow_private_service = None))]
    #[allow(clippy::too_many_arguments)]
    fn query<'py>(
        &self,
        py: Python<'py>,
        query: &str,
        base_iri: Option<String>,
        prefixes: Option<BTreeMap<String, String>>,
        bindings: Option<Bound<'py, PyAny>>,
        default_graph: Option<Bound<'py, PyAny>>,
        named_graphs: Option<Bound<'py, PyAny>>,
        include_inferred: Option<bool>,
        inference: Option<Bound<'py, PyAny>>,
        timeout: Option<f64>,
        max_rows: Option<usize>,
        max_memory_bytes: Option<u64>,
        max_rows_produced: Option<u64>,
        cancel: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
        no_cache: bool,
        allow_service: Option<bool>,
        service_allowlist: Option<Vec<String>>,
        allow_private_service: Option<bool>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let args = query_args(
            base_iri,
            prefixes,
            bindings,
            default_graph,
            named_graphs,
            include_inferred,
            inference,
            timeout,
            max_rows,
            max_memory_bytes,
            max_rows_produced,
            cancel,
            None,
            describe,
            aggregate_errors,
            no_cache,
        );
        let service =
            self.service
                .with_overrides(allow_service, service_allowlist, allow_private_service)?;
        self.run_query(py, query, args, &service, None)
    }

    /// Run a SPARQL Update request in this transaction. Its changes commit or roll back
    /// with the transaction. An update that fails after it began to change data leaves
    /// the transaction to be rolled back.
    #[pyo3(signature = (update, *, base_iri = None, prefixes = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, aggregate_errors = None))]
    #[allow(clippy::too_many_arguments)]
    fn update(
        &self,
        py: Python<'_>,
        update: &str,
        base_iri: Option<String>,
        prefixes: Option<BTreeMap<String, String>>,
        timeout: Option<f64>,
        max_rows: Option<usize>,
        max_memory_bytes: Option<u64>,
        max_rows_produced: Option<u64>,
        cancel: Option<Bound<'_, PyAny>>,
        aggregate_errors: Option<String>,
    ) -> PyResult<PyUpdateStats> {
        let args = QueryArgs {
            base_iri,
            prefixes,
            timeout,
            max_rows,
            max_memory_bytes,
            max_rows_produced,
            cancel,
            aggregate_errors,
            ..Default::default()
        };
        let (opts, _) = query_options(&args)?;
        let flag = opts.cancel.clone().unwrap_or_default();
        let u = update.to_string();
        let aborted = self.aborted.clone();
        let stats = self.call_interruptible(py, &flag, move |_ds| {
            Box::new(move |tx| {
                let r = tx.update_with(&u, &opts);
                // a syntax error changes nothing; any other failure may have stopped
                // between operations
                if let Err(e) = &r
                    && !matches!(e, sparkles::Error::SparqlSyntax(_))
                {
                    *aborted.lock().unwrap() = Some(e.to_string());
                }
                r
            })
        })?;
        Ok(PyUpdateStats::from(stats))
    }

    fn commit(&self, py: Python<'_>) -> PyResult<()> {
        self.end(py, true)
    }

    fn rollback(&self, py: Python<'_>) -> PyResult<()> {
        self.end(py, false)
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (exc_type = None, _exc_value = None, _traceback = None))]
    fn __exit__(
        &self,
        py: Python<'_>,
        exc_type: Option<&Bound<'_, PyAny>>,
        _exc_value: Option<&Bound<'_, PyAny>>,
        _traceback: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<bool> {
        if self.is_open() {
            if exc_type.is_some_and(|t| !t.is_none()) {
                self.rollback(py)?;
            } else {
                self.commit(py)?;
            }
        }
        Ok(false)
    }
}

/// `(insert, quad)` pairs from Python.
pub fn ops_from_py(ops: &Bound<'_, PyAny>) -> PyResult<Vec<(bool, Quad)>> {
    ops.try_iter()?
        .map(|op| {
            let op = op?;
            let op = op.cast::<PyTuple>()?;
            Ok((
                op.get_item(0)?.is_truthy()?,
                quad_from_py(&op.get_item(1)?)?,
            ))
        })
        .collect()
}

/// Apply `(insert, quad)` operations in order. Returns the quads inserted and removed,
/// and the stored label of each blank node label that an insert gave a new node.
pub fn apply_ops(
    tx: &mut sparkles::Transaction<'_>,
    ops: &[(bool, Quad)],
) -> sparkles::Result<(u64, u64, BTreeMap<String, String>)> {
    let (mut ins, mut del) = (0, 0);
    let mut labels = BTreeMap::new();
    for (insert, q) in ops {
        if *insert {
            ins += tx.insert_linked(q.as_ref())? as u64;
            for_each_label(q, &mut |l| {
                if let Some(b) = tx.blank_node(l)
                    && b.as_str() != l
                {
                    labels.insert(l.to_string(), b.into_string());
                }
            });
        } else {
            del += tx.remove(q.as_ref())? as u64;
        }
    }
    Ok((ins, del, labels))
}

/// Call `f` with each blank node label of a quad, inside triple terms too.
fn for_each_label(q: &Quad, f: &mut impl FnMut(&str)) {
    fn term(t: &Term, f: &mut impl FnMut(&str)) {
        match t {
            Term::BlankNode(b) => f(b.as_str()),
            Term::Triple(tr) => {
                if let NamedOrBlankNode::BlankNode(b) = &tr.subject {
                    f(b.as_str());
                }
                term(&tr.object, f);
            }
            _ => {}
        }
    }
    if let NamedOrBlankNode::BlankNode(b) = &q.subject {
        f(b.as_str());
    }
    term(&q.object, f);
    if let GraphName::BlankNode(b) = &q.graph_name {
        f(b.as_str());
    }
}
