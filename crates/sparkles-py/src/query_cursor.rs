//! Fallible SELECT iteration over bounded engine batches.
use crate::admin;
use crate::errors::{EngineResult, invalid};
use crate::interrupt;
use crate::io::{Output, output_from_py, write_query};
use crate::results::{PyQuerySolution, Vars};
use crate::terms::PyVariable;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyTuple};
use sparkles::sparql::output::{OutputBudget, OwnedBytes, OwnedRow};
use sparkles::sparql::results::{SolutionsFormat, write_cursor_solutions};
use sparkles::sparql::{
    CursorStats, CursorStatus, GraphBatch, GraphCursor, QueryBatch, QueryCursor,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError, atomic::AtomicBool};

/// Rows that one fetch or refill decodes: the row asked for and the ones after it in the
/// batch, so that iteration leaves the caller's thread once per so many rows.
const AHEAD_ROWS: usize = 256;
/// The bytes of term text at which a refill stops decoding ahead. The rows decoded ahead
/// retain their query credit until handoff. This also limits speculative decoding.
const AHEAD_BYTES: usize = 1 << 20;

/// The bytes a decoded term owns, for [`AHEAD_BYTES`]: its own storage and every text it
/// holds, with a triple term's parts counted in turn. A datatype is counted in full,
/// though the standard ones own no text, so the count is never too low.
fn term_bytes(term: &oxrdf::Term) -> usize {
    64 + match term {
        oxrdf::Term::NamedNode(n) => n.as_str().len(),
        oxrdf::Term::BlankNode(b) => b.as_str().len(),
        oxrdf::Term::Literal(l) => {
            l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
        }
        oxrdf::Term::Triple(t) => {
            128 + subject_bytes(&t.subject) + t.predicate.as_str().len() + term_bytes(&t.object)
        }
    }
}

fn row_bytes(row: &[Option<oxrdf::Term>]) -> usize {
    row.iter()
        .map(|cell| cell.as_ref().map_or(64, term_bytes))
        .sum()
}

/// The text of a subject.
fn subject_bytes(subject: &oxrdf::NamedOrBlankNode) -> usize {
    match subject {
        oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
        oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
    }
}

/// [`term_bytes`] for every field of a quad.
pub(crate) fn quad_bytes(quad: &oxrdf::Quad) -> usize {
    192 + subject_bytes(&quad.subject)
        + quad.predicate.as_str().len()
        + term_bytes(&quad.object)
        + match &quad.graph_name {
            oxrdf::GraphName::NamedNode(n) => n.as_str().len(),
            oxrdf::GraphName::BlankNode(b) => b.as_str().len(),
            oxrdf::GraphName::DefaultGraph => 0,
        }
}

struct State {
    cursor: Option<QueryCursor>,
    batch: Option<QueryBatch>,
    /// the next row of `batch` to decode
    row: usize,
    /// rows of `batch` before `row` that are decoded and not yet handed out
    ahead: VecDeque<OwnedRow>,
    emitted: u64,
    stats: CursorStats,
    plan: String,
    serializing: bool,
}

impl State {
    fn status(&self) -> CursorStatus {
        let status = self
            .cursor
            .as_ref()
            .map_or(self.stats.status, QueryCursor::status);
        if status == CursorStatus::Complete && self.pending() {
            CursorStatus::Open
        } else {
            status
        }
    }

    /// Whether rows that were fetched have not been handed out.
    fn pending(&self) -> bool {
        !self.ahead.is_empty() || self.batch.as_ref().is_some_and(|b| self.row < b.len())
    }

    /// Whether the next row to decode is in the batch already fetched, so that reading it
    /// runs no part of the query.
    fn buffered(&self) -> bool {
        !self.serializing
            && self.cursor.is_some()
            && self.batch.as_ref().is_some_and(|b| self.row < b.len())
    }

    /// The next row, with up to `rows - 1` of the rows after it in the batch decoded
    /// into `ahead`. Decoding ahead stops at [`AHEAD_BYTES`] of text and at a row that
    /// fails. That row is decoded again when it is asked for, so its error is raised and
    /// recorded for the row it belongs to, after the rows before it were handed out.
    fn refill(&mut self, rows: usize) -> sparkles::Result<Option<OwnedRow>> {
        let Some(first) = self.next_row()? else {
            return Ok(None);
        };
        let mut bytes = 0;
        while self.ahead.len() + 1 < rows && bytes < AHEAD_BYTES && self.buffered() {
            let Some(Ok(row)) = self.batch.as_ref().map(|batch| batch.row(self.row)) else {
                break;
            };
            // an unbound cell still takes its place in the row
            bytes += row_bytes(row.values());
            self.row += 1;
            self.ahead.push_back(row);
        }
        Ok(Some(first))
    }

    /// The next row, from the batch already fetched or from the cursor's next batch.
    fn next_row(&mut self) -> sparkles::Result<Option<OwnedRow>> {
        if self.serializing {
            return Err(sparkles::Error::invalid("the cursor is being serialized"));
        }
        let Some(mut cursor) = self.cursor.take() else {
            if self.stats.status == CursorStatus::Failed {
                return Err(failed(&self.stats));
            }
            return Ok(None);
        };
        let mut fetched = false;
        let result: sparkles::Result<Option<OwnedRow>> = (|| {
            if self
                .batch
                .as_ref()
                .is_none_or(|batch| self.row == batch.len())
            {
                self.batch = None;
                self.row = 0;
                fetched = true;
                self.batch = cursor.next_batch()?;
            }
            let Some(batch) = &self.batch else {
                return Ok(None);
            };
            let values = batch.row(self.row)?;
            self.row += 1;
            self.emitted += 1;
            Ok(Some(values))
        })();
        // Record the outcome before anything else can fail, and keep the
        // execution error as the one raised.
        if let Err(error) = &result {
            cursor.close();
            self.batch = None;
            self.stats = cursor.stats();
            self.stats.status = CursorStatus::Failed;
            self.stats.error = Some(error.to_string());
            if let Ok(plan) = cursor.plan_json() {
                self.plan = plan;
            }
        } else {
            // A row of the batch already fetched leaves the cursor as it was, so the
            // statistics recorded with that batch still hold.
            if fetched {
                let finished = cursor.status() != CursorStatus::Open
                    && self.stats.status == CursorStatus::Open;
                self.stats = cursor.stats();
                if finished && let Ok(plan) = cursor.plan_json() {
                    self.plan = plan;
                }
            }
            self.cursor = Some(cursor);
        }
        result
    }
}

/// The engine cursor operations that both Python wrappers share.
trait EngineCursor: Send + 'static {
    fn budget(&self) -> OutputBudget;
    fn stats(&self) -> CursorStats;
    fn plan_json(&self) -> sparkles::Result<String>;
    fn close(&mut self);
}

impl EngineCursor for QueryCursor {
    fn budget(&self) -> OutputBudget {
        self.output_budget()
    }
    fn stats(&self) -> CursorStats {
        QueryCursor::stats(self)
    }
    fn plan_json(&self) -> sparkles::Result<String> {
        QueryCursor::plan_json(self)
    }
    fn close(&mut self) {
        QueryCursor::close(self)
    }
}

impl EngineCursor for GraphCursor {
    fn budget(&self) -> OutputBudget {
        self.output_budget()
    }
    fn stats(&self) -> CursorStats {
        GraphCursor::stats(self)
    }
    fn plan_json(&self) -> sparkles::Result<String> {
        GraphCursor::plan_json(self)
    }
    fn close(&mut self) {
        GraphCursor::close(self)
    }
}

/// Wrapper state that records the outcome of a serialization.
trait Slot: Send + 'static {
    type Cursor: EngineCursor;
    fn finish_serialize(&mut self, stats: CursorStats, plan: Option<String>);
}

impl Slot for State {
    type Cursor = QueryCursor;
    fn finish_serialize(&mut self, stats: CursorStats, plan: Option<String>) {
        self.serializing = false;
        self.emitted = stats.emitted_rows;
        self.stats = stats;
        if let Some(plan) = plan {
            self.plan = plan;
        }
    }
}

impl Slot for GraphState {
    type Cursor = GraphCursor;
    fn finish_serialize(&mut self, stats: CursorStats, plan: Option<String>) {
        self.serializing = false;
        self.emitted = stats.emitted_rows;
        self.stats = stats;
        if let Some(plan) = plan {
            self.plan = plan;
        }
    }
}

/// Owns a cursor taken for serialization and settles the wrapper state when dropped,
/// on every path: success, an output or engine error, a panic, or a job that never
/// ran. A serialization that did not finish leaves the cursor Failed.
struct Serializing<S: Slot> {
    state: Arc<Mutex<S>>,
    cursor: Option<S::Cursor>,
    error: Option<String>,
}

impl<S: Slot> Serializing<S> {
    fn new(state: Arc<Mutex<S>>, cursor: S::Cursor) -> Self {
        Self {
            state,
            cursor: Some(cursor),
            error: Some("serialization stopped before it finished".into()),
        }
    }

    /// Write the cursor's output to `out`, recording whether it finished.
    fn run(
        mut self,
        out: Output,
        flag: Arc<AtomicBool>,
        write: impl FnOnce(&mut S::Cursor, &mut dyn std::io::Write) -> sparkles::Result<u64>,
    ) -> sparkles::Result<Option<OwnedBytes>> {
        let cursor = self
            .cursor
            .as_mut()
            .expect("cursor taken for serialization");
        let ctl = sparkles::task::Control::with_cancel(flag);
        let result = write_query(out, &cursor.budget(), &|| ctl.check(), |w| write(cursor, w));
        self.error = result.as_ref().err().map(ToString::to_string);
        result
    }
}

impl<S: Slot> Drop for Serializing<S> {
    fn drop(&mut self) {
        let Some(mut cursor) = self.cursor.take() else {
            return;
        };
        cursor.close();
        let mut stats = cursor.stats();
        if let Some(error) = self.error.take() {
            stats.status = CursorStatus::Failed;
            stats.error.get_or_insert(error);
        }
        let plan = cursor.plan_json().ok();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.finish_serialize(stats, plan);
    }
}

/// The error raised when iteration continues after a failure, so that a failed
/// cursor never looks like a complete one.
fn failed(stats: &CursorStats) -> sparkles::Error {
    sparkles::Error::invalid(format!(
        "the cursor failed: {}",
        stats.error.as_deref().unwrap_or("unknown error")
    ))
}

#[pyclass(module = "sparkles", name = "QueryCursor")]
pub struct PyQueryCursor {
    vars: Arc<Vars>,
    state: Arc<Mutex<State>>,
    cancel: Arc<AtomicBool>,
    batch_bytes: usize,
}

impl PyQueryCursor {
    pub(crate) fn new(
        cursor: QueryCursor,
        cancel: Arc<AtomicBool>,
        batch_bytes: usize,
    ) -> sparkles::Result<Self> {
        let vars = Vars::new(cursor.variables());
        let stats = cursor.stats();
        let plan = cursor.plan_json()?;
        Ok(Self {
            vars,
            state: Arc::new(Mutex::new(State {
                cursor: Some(cursor),
                batch: None,
                row: 0,
                ahead: VecDeque::new(),
                emitted: 0,
                stats,
                plan,
                serializing: false,
            })),
            batch_bytes,
            cancel,
        })
    }
}

#[pymethods]
impl PyQueryCursor {
    #[getter]
    fn variables(&self) -> Vec<PyVariable> {
        self.vars
            .names()
            .iter()
            .map(|name| PyVariable { name: name.clone() })
            .collect()
    }

    #[getter]
    fn status(&self, py: Python<'_>) -> PyResult<String> {
        py.detach(|| {
            let state = self
                .state
                .try_lock()
                .map_err(|_| sparkles::Error::invalid("a cursor operation is in progress"))?;
            if state.serializing {
                return Err(sparkles::Error::invalid("the cursor is being serialized"));
            }
            Ok(state.status().as_str().into())
        })
        .py(py)
    }

    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let stats = py
            .detach(|| {
                let state = self
                    .state
                    .try_lock()
                    .map_err(|_| sparkles::Error::invalid("a cursor operation is in progress"))?;
                let mut stats = state
                    .cursor
                    .as_ref()
                    .map_or_else(|| state.stats.clone(), QueryCursor::stats);
                if !state.serializing {
                    stats.status = state.status();
                    stats.emitted_rows = state.emitted;
                }
                Ok(stats)
            })
            .py(py)?;
        admin::to_py(py, &stats)
    }

    fn plan<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let plan = py
            .detach(|| {
                let state = self
                    .state
                    .try_lock()
                    .map_err(|_| sparkles::Error::invalid("a cursor operation is in progress"))?;
                state
                    .cursor
                    .as_ref()
                    .map_or_else(|| Ok(state.plan.clone()), QueryCursor::plan_json)
            })
            .py(py)?;
        py.import("json")?.call_method1("loads", (plan,))
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Option<PyQuerySolution>> {
        // A row that an earlier call decoded is handed out here, which takes no work. A
        // fetch or a refill runs detached, where Ctrl-C can cancel it, and decodes the
        // rows that follow in its batch, so iteration leaves this thread once per
        // `AHEAD_ROWS` rows and decodes nothing with the GIL held.
        let ready = self.state.try_lock().ok().and_then(|mut state| {
            let row = state.ahead.pop_front()?;
            state.emitted += 1;
            Some(row)
        });
        let values = match ready {
            Some(row) => Some(row),
            None => {
                let state = self.state.clone();
                interrupt::run(py, &self.cancel, move || {
                    state
                        .try_lock()
                        .map_err(|_| sparkles::Error::invalid("a cursor operation is in progress"))?
                        .refill(AHEAD_ROWS)
                })?
            }
        };
        Ok(values.map(|values| PyQuerySolution::new(self.vars.clone(), values.values().to_vec())))
    }

    /// Internal, for the tests of the read-ahead limit: the rows that are decoded and
    /// not yet handed out, or `None` while another operation holds the cursor.
    fn _rows_ahead(&self) -> Option<usize> {
        self.state.try_lock().ok().map(|state| state.ahead.len())
    }

    /// Bound decoded text as well as engine IDs. A single large item can
    /// exceed the target. Never fetch a second engine batch to fill this one.
    fn _next_batch(&self, py: Python<'_>) -> PyResult<Option<Vec<Py<PyQuerySolution>>>> {
        let limit = self.batch_bytes;
        let state = self.state.clone();
        let rows = interrupt::run(py, &self.cancel, move || {
            let mut state = state
                .try_lock()
                .map_err(|_| sparkles::Error::invalid("a cursor operation is in progress"))?;
            // rows that `__next__` decoded ahead come first
            let mut rows: Vec<_> = state.ahead.drain(..).collect();
            state.emitted += rows.len() as u64;
            if rows.is_empty() {
                let Some(first) = state.next_row()? else {
                    return Ok(None);
                };
                rows.push(first);
            }
            let mut bytes: usize = rows.iter().map(|item| row_bytes(item.values())).sum();
            while rows.len() < 1024 && bytes < limit && state.buffered() {
                // Defer a decoding failure to its own fetch, after the valid prefix.
                let Some(Ok(row)) = state.batch.as_ref().map(|b| b.row(state.row)) else {
                    break;
                };
                bytes = bytes.saturating_add(row_bytes(row.values()));
                if bytes > limit {
                    break;
                }
                rows.push(row);
                state.row += 1;
                state.emitted += 1;
            }
            // Handed-out Python objects own their terms, so a drained batch
            // need not pin the query's snapshot and local vocabulary.
            if !state.buffered() {
                state.batch = None;
            }
            Ok(Some(rows))
        })?;
        rows.map(|rows| {
            rows.into_iter()
                .map(|values| {
                    Py::new(
                        py,
                        PyQuerySolution::new(self.vars.clone(), values.values().to_vec()),
                    )
                })
                .collect()
        })
        .transpose()
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        let ok = py
            .detach(|| -> sparkles::Result<bool> {
                let Ok(mut state) = self.state.try_lock() else {
                    return Ok(false);
                };
                if state.serializing {
                    return Ok(false);
                }
                let pending = state.pending();
                state.ahead.clear();
                if let Some(mut cursor) = state.cursor.take() {
                    cursor.close();
                    state.stats = cursor.stats();
                    if let Ok(plan) = cursor.plan_json() {
                        state.plan = plan;
                    }
                    if pending && state.stats.status == CursorStatus::Complete {
                        state.stats.status = CursorStatus::Stopped;
                    }
                }
                state.batch = None;
                Ok(true)
            })
            .py(py)?;
        if ok {
            Ok(())
        } else {
            Err(invalid(
                py,
                "wait for serialization to finish before closing the cursor",
            ))
        }
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&self, py: Python<'_>, _args: &Bound<'_, PyTuple>) -> PyResult<bool> {
        self.close(py)?;
        Ok(false)
    }

    /// Async iteration has already fetched the first batch. Write its unconsumed
    /// rows first, then drain this same execution without rerunning the query.
    #[pyo3(signature = (pending, output, format))]
    fn _serialize_remaining<'py>(
        &self,
        py: Python<'py>,
        pending: Vec<Py<PyQuerySolution>>,
        output: Option<&Bound<'py, PyAny>>,
        format: &str,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        use sparesults::{QueryResultsFormat, QueryResultsSerializer};
        let fmt = match SolutionsFormat::from_name(format) {
            Some(SolutionsFormat::Json) => QueryResultsFormat::Json,
            Some(SolutionsFormat::Xml) => QueryResultsFormat::Xml,
            Some(SolutionsFormat::Csv) => QueryResultsFormat::Csv,
            Some(SolutionsFormat::Tsv) => QueryResultsFormat::Tsv,
            _ => return Err(invalid(py, "expected json, xml, csv or tsv")),
        };
        let out = output_from_py(output)?;
        let vars = self.vars.clone();
        let state = self.state.clone();
        let ctl = sparkles::task::Control::with_cancel(self.cancel.clone());
        let buf = py
            .detach(|| {
                let mut state = state
                    .try_lock()
                    .map_err(|_| sparkles::Error::invalid("cursor busy"))?;
                let budget = state
                    .cursor
                    .as_ref()
                    .ok_or_else(|| sparkles::Error::invalid("closed cursor"))?
                    .output_budget();
                let names: Vec<_> = vars
                    .names()
                    .iter()
                    .map(oxrdf::Variable::new_unchecked)
                    .collect();
                write_query(out, &budget, &|| ctl.check(), |w| {
                    let mut writer = QueryResultsSerializer::from_format(fmt)
                        .serialize_solutions_to_writer(w, names.clone())?;
                    let mut write = |row: &[Option<oxrdf::Term>]| -> sparkles::Result<()> {
                        ctl.check()?;
                        writer.serialize(
                            names
                                .iter()
                                .zip(row)
                                .filter_map(|(v, t)| t.as_ref().map(|t| (v, t))),
                        )?;
                        Ok(())
                    };
                    for row in &pending {
                        write(row.get().cursor_terms()?)?;
                    }
                    while let Some(row) = state.ahead.pop_front() {
                        write(row.values())?;
                        state.emitted += 1;
                    }
                    while let Some(row) = state.next_row()? {
                        write(row.values())?;
                    }
                    writer.finish()?;
                    Ok(0)
                })
            })
            .py(py)?;
        Ok(buf.map(|buf| PyBytes::new(py, buf.as_ref())))
    }

    #[pyo3(signature = (output = None, format = "json"))]
    fn serialize<'py>(
        &self,
        py: Python<'py>,
        output: Option<&Bound<'py, PyAny>>,
        format: &str,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        let fmt = SolutionsFormat::from_name(format)
            .ok_or_else(|| invalid(py, "unknown SPARQL results format"))?;
        let out = output_from_py(output)?;
        let cursor = py
            .detach(|| {
                let Ok(mut state) = self.state.try_lock() else {
                    return None;
                };
                if state.emitted != 0 || state.serializing {
                    return None;
                }
                let cursor = state.cursor.take()?;
                if cursor.status() != CursorStatus::Open {
                    state.cursor = Some(cursor);
                    return None;
                }
                state.serializing = true;
                Some(cursor)
            })
            .ok_or_else(|| invalid(py, "serialize a fresh open cursor before iterating it"))?;
        let job = Serializing::new(self.state.clone(), cursor);
        let flag = self.cancel.clone();
        let buf = interrupt::run(py, &self.cancel, move || {
            job.run(out, flag, |cursor, writer| {
                write_cursor_solutions(cursor, fmt, writer, None).map(|_| 0)
            })
        })?;
        Ok(buf.map(|buf| PyBytes::new(py, buf.as_ref())))
    }
}

struct GraphRow {
    batch: Arc<GraphBatch>,
    index: usize,
}

impl GraphRow {
    fn quad(&self) -> &oxrdf::Quad {
        &self.batch.quads()[self.index]
    }
}

struct GraphState {
    cursor: Option<GraphCursor>,
    batch: Option<Arc<GraphBatch>>,
    /// the next quad of `batch` to hand out or queue
    row: usize,
    /// references into the charged batch queued for later handoff
    ahead: VecDeque<GraphRow>,
    emitted: u64,
    stats: CursorStats,
    plan: String,
    serializing: bool,
}

impl GraphState {
    fn write_remaining<'a>(
        &mut self,
        out: Output,
        fmt: crate::io::Fmt,
        pending: impl Iterator<Item = &'a oxrdf::Quad>,
        ctl: &sparkles::task::Control,
    ) -> sparkles::Result<Option<OwnedBytes>> {
        let budget = self
            .cursor
            .as_ref()
            .ok_or_else(|| sparkles::Error::invalid("closed cursor"))?
            .output_budget();
        write_query(out, &budget, &|| ctl.check(), |w| {
            crate::io::serialize_quads(w, fmt, Default::default(), true, |emit| {
                self.visit_remaining(pending, ctl, emit)
            })
        })
    }

    fn visit_remaining<'a>(
        &mut self,
        pending: impl Iterator<Item = &'a oxrdf::Quad>,
        ctl: &sparkles::task::Control,
        emit: &mut dyn FnMut(oxrdf::QuadRef<'_>) -> sparkles::Result<()>,
    ) -> sparkles::Result<()> {
        for q in pending {
            ctl.check()?;
            emit(q.as_ref())?;
        }
        while let Some(row) = self.ahead.front() {
            ctl.check()?;
            emit(row.quad().as_ref())?;
            self.ahead.pop_front();
            self.emitted += 1;
        }
        while let Some(row) = self.next_quad()? {
            ctl.check()?;
            emit(row.quad().as_ref())?;
        }
        Ok(())
    }

    fn status(&self) -> CursorStatus {
        let status = self
            .cursor
            .as_ref()
            .map_or(self.stats.status, GraphCursor::status);
        if status == CursorStatus::Complete && self.pending() {
            CursorStatus::Open
        } else {
            status
        }
    }

    /// Whether quads that were fetched have not been handed out.
    fn pending(&self) -> bool {
        !self.ahead.is_empty() || self.batch.as_ref().is_some_and(|b| self.row < b.len())
    }

    /// Whether the next quad is in the batch already fetched, so that reading it runs no
    /// part of the query.
    fn buffered(&self) -> bool {
        !self.serializing
            && self.cursor.is_some()
            && self.batch.as_ref().is_some_and(|b| self.row < b.len())
    }

    /// The next quad, with up to `quads - 1` of the quads after it in the batch queued
    /// into `ahead`, up to [`AHEAD_BYTES`] of text.
    fn refill(&mut self, quads: usize) -> sparkles::Result<Option<GraphRow>> {
        let Some(first) = self.next_quad()? else {
            return Ok(None);
        };
        let mut bytes = 0;
        while self.ahead.len() + 1 < quads && bytes < AHEAD_BYTES && self.buffered() {
            let Some(quad) = self.batch.as_ref().map(|batch| GraphRow {
                batch: batch.clone(),
                index: self.row,
            }) else {
                break;
            };
            bytes += quad_bytes(quad.quad());
            self.row += 1;
            self.ahead.push_back(quad);
        }
        Ok(Some(first))
    }

    /// The next quad, from the batch already fetched or from the cursor's next batch.
    fn next_quad(&mut self) -> sparkles::Result<Option<GraphRow>> {
        if self.serializing {
            return Err(sparkles::Error::invalid("the cursor is being serialized"));
        }
        let Some(mut cursor) = self.cursor.take() else {
            if self.stats.status == CursorStatus::Failed {
                return Err(failed(&self.stats));
            }
            return Ok(None);
        };
        let mut fetched = false;
        let result: sparkles::Result<Option<GraphRow>> = (|| {
            if self
                .batch
                .as_ref()
                .is_none_or(|batch| self.row == batch.len())
            {
                self.batch = None;
                self.row = 0;
                fetched = true;
                self.batch = cursor.next_batch()?.map(Arc::new);
            }
            let Some(batch) = &self.batch else {
                return Ok(None);
            };
            let values = GraphRow {
                batch: batch.clone(),
                index: self.row,
            };
            self.row += 1;
            self.emitted += 1;
            Ok(Some(values))
        })();
        // Record the outcome before anything else can fail, and keep the
        // execution error as the one raised.
        if let Err(error) = &result {
            cursor.close();
            self.batch = None;
            self.stats = cursor.stats();
            self.stats.status = CursorStatus::Failed;
            self.stats.error = Some(error.to_string());
            if let Ok(plan) = cursor.plan_json() {
                self.plan = plan;
            }
        } else {
            // A quad of the batch already fetched leaves the cursor as it was, so the
            // statistics recorded with that batch still hold.
            if fetched {
                let finished = cursor.status() != CursorStatus::Open
                    && self.stats.status == CursorStatus::Open;
                self.stats = cursor.stats();
                if finished && let Ok(plan) = cursor.plan_json() {
                    self.plan = plan;
                }
            }
            self.cursor = Some(cursor);
        }
        result
    }
}

#[pyclass(module = "sparkles", name = "GraphCursor")]
pub struct PyGraphCursor {
    state: Arc<Mutex<GraphState>>,
    cancel: Arc<AtomicBool>,
    batch_bytes: usize,
}

impl PyGraphCursor {
    pub(crate) fn new(
        cursor: GraphCursor,
        cancel: Arc<AtomicBool>,
        batch_bytes: usize,
    ) -> sparkles::Result<Self> {
        let stats = cursor.stats();
        let plan = cursor.plan_json()?;
        Ok(Self {
            state: Arc::new(Mutex::new(GraphState {
                cursor: Some(cursor),
                batch: None,
                row: 0,
                ahead: VecDeque::new(),
                emitted: 0,
                stats,
                plan,
                serializing: false,
            })),
            batch_bytes,
            cancel,
        })
    }
}

#[pymethods]
impl PyGraphCursor {
    #[getter]
    fn status(&self, py: Python<'_>) -> PyResult<String> {
        py.detach(|| {
            let state = self
                .state
                .try_lock()
                .map_err(|_| sparkles::Error::invalid("a cursor operation is in progress"))?;
            if state.serializing {
                return Err(sparkles::Error::invalid("the cursor is being serialized"));
            }
            Ok(state.status().as_str().into())
        })
        .py(py)
    }

    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let stats = py
            .detach(|| {
                let state = self
                    .state
                    .try_lock()
                    .map_err(|_| sparkles::Error::invalid("a cursor operation is in progress"))?;
                let mut stats = state
                    .cursor
                    .as_ref()
                    .map_or_else(|| state.stats.clone(), GraphCursor::stats);
                if !state.serializing {
                    stats.status = state.status();
                    stats.emitted_rows = state.emitted;
                }
                Ok(stats)
            })
            .py(py)?;
        admin::to_py(py, &stats)
    }

    fn plan<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let plan = py
            .detach(|| {
                let state = self
                    .state
                    .try_lock()
                    .map_err(|_| sparkles::Error::invalid("a cursor operation is in progress"))?;
                state
                    .cursor
                    .as_ref()
                    .map_or_else(|| Ok(state.plan.clone()), GraphCursor::plan_json)
            })
            .py(py)?;
        py.import("json")?.call_method1("loads", (plan,))
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        // As for a SELECT cursor: a queued quad is handed out here, and a fetch or
        // a refill runs detached.
        let ready = self.state.try_lock().ok().and_then(|mut state| {
            let quad = state.ahead.pop_front()?;
            state.emitted += 1;
            Some(quad)
        });
        let values = match ready {
            Some(quad) => Some(quad),
            None => {
                let state = self.state.clone();
                interrupt::run(py, &self.cancel, move || {
                    state
                        .try_lock()
                        .map_err(|_| sparkles::Error::invalid("a cursor operation is in progress"))?
                        .refill(AHEAD_ROWS)
                })?
            }
        };
        values
            .map(|quad| crate::terms::quad_to_py(py, quad.quad().clone()))
            .transpose()
    }

    /// Internal, for the tests of the read-ahead limit: the quads that are queued
    /// and not yet handed out, or `None` while another operation holds the cursor.
    fn _rows_ahead(&self) -> Option<usize> {
        self.state.try_lock().ok().map(|state| state.ahead.len())
    }

    /// Bound decoded text as well as engine IDs. A single large item can
    /// exceed the target. Never fetch a second engine batch to fill this one.
    fn _next_batch(&self, py: Python<'_>) -> PyResult<Option<Vec<Py<PyAny>>>> {
        let limit = self.batch_bytes;
        let state = self.state.clone();
        let quads = interrupt::run(py, &self.cancel, move || {
            let mut state = state
                .try_lock()
                .map_err(|_| sparkles::Error::invalid("a cursor operation is in progress"))?;
            let mut quads: Vec<_> = state.ahead.drain(..).collect();
            state.emitted += quads.len() as u64;
            if quads.is_empty() {
                let Some(first) = state.next_quad()? else {
                    return Ok(None);
                };
                quads.push(first);
            }
            let mut bytes: usize = quads.iter().map(|row| quad_bytes(row.quad())).sum();
            while quads.len() < 1024 && bytes < limit && state.buffered() {
                let Some(batch) = state.batch.as_ref() else {
                    break;
                };
                bytes = bytes.saturating_add(quad_bytes(&batch.quads()[state.row]));
                if bytes > limit {
                    break;
                }
                quads.push(GraphRow {
                    batch: batch.clone(),
                    index: state.row,
                });
                state.row += 1;
                state.emitted += 1;
            }
            // Handed-out Python objects own their terms, so a drained batch
            // need not pin the query's snapshot and local vocabulary.
            if !state.buffered() {
                state.batch = None;
            }
            Ok(Some(quads))
        })?;
        quads
            .map(|quads| {
                quads
                    .into_iter()
                    .map(|quad| {
                        crate::terms::quad_to_py(py, quad.quad().clone()).map(Bound::unbind)
                    })
                    .collect()
            })
            .transpose()
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        let ok = py
            .detach(|| -> sparkles::Result<bool> {
                let Ok(mut state) = self.state.try_lock() else {
                    return Ok(false);
                };
                if state.serializing {
                    return Ok(false);
                }
                let pending = state.pending();
                state.ahead.clear();
                if let Some(mut cursor) = state.cursor.take() {
                    cursor.close();
                    state.stats = cursor.stats();
                    if let Ok(plan) = cursor.plan_json() {
                        state.plan = plan;
                    }
                    if pending && state.stats.status == CursorStatus::Complete {
                        state.stats.status = CursorStatus::Stopped;
                    }
                }
                state.batch = None;
                Ok(true)
            })
            .py(py)?;
        if ok {
            Ok(())
        } else {
            Err(invalid(
                py,
                "wait for serialization to finish before closing the cursor",
            ))
        }
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&self, py: Python<'_>, _args: &Bound<'_, PyTuple>) -> PyResult<bool> {
        self.close(py)?;
        Ok(false)
    }

    #[pyo3(signature = (pending, output, format))]
    fn _serialize_remaining<'py>(
        &self,
        py: Python<'py>,
        pending: Vec<Py<crate::terms::PyQuad>>,
        output: Option<&Bound<'py, PyAny>>,
        format: &Bound<'py, PyAny>,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        let fmt = crate::io::format_from_py(Some(format))?
            .ok_or_else(|| invalid(py, "expected an RDF format"))?;
        let out = output_from_py(output)?;
        let state = self.state.clone();
        let ctl = sparkles::task::Control::with_cancel(self.cancel.clone());
        let buf = py
            .detach(|| {
                let mut state = state
                    .try_lock()
                    .map_err(|_| sparkles::Error::invalid("cursor busy"))?;
                state.write_remaining(out, fmt, pending.iter().map(|q| &q.get().inner), &ctl)
            })
            .py(py)?;
        Ok(buf.map(|buf| PyBytes::new(py, buf.as_ref())))
    }

    #[pyo3(signature = (output = None, format = "turtle"))]
    fn serialize<'py>(
        &self,
        py: Python<'py>,
        output: Option<&Bound<'py, PyAny>>,
        format: &str,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        let fmt = sparkles::sparql::results::rdf_format_from_name(format);
        let jena = sparkles::jena_formats::JenaFormat::from_name(format);
        let native = SolutionsFormat::from_name(format) == Some(SolutionsFormat::Sparkles);
        if fmt.is_none() && jena.is_none() && !native {
            return Err(invalid(py, "unknown RDF result format"));
        }
        let out = output_from_py(output)?;
        let cursor = py
            .detach(|| {
                let Ok(mut state) = self.state.try_lock() else {
                    return None;
                };
                if state.emitted != 0 || state.serializing {
                    return None;
                }
                let cursor = state.cursor.take()?;
                if cursor.status() != CursorStatus::Open {
                    state.cursor = Some(cursor);
                    return None;
                }
                state.serializing = true;
                Some(cursor)
            })
            .ok_or_else(|| invalid(py, "serialize a fresh open cursor before iterating it"))?;
        let job = Serializing::new(self.state.clone(), cursor);
        let flag = self.cancel.clone();
        let buf = interrupt::run(py, &self.cancel, move || {
            job.run(out, flag, |cursor, writer| {
                if native {
                    sparkles::sparql::results::write_cursor_graph_native_json(
                        cursor, writer, None, None,
                    )
                } else if let Some(fmt) = fmt {
                    sparkles::sparql::cursor::graph::write_cursor_graph(
                        cursor,
                        fmt,
                        writer,
                        None,
                        &[],
                    )
                } else {
                    sparkles::sparql::results::write_cursor_jena_graph(
                        cursor,
                        jena.unwrap(),
                        writer,
                        None,
                    )
                }
                .map(|_| 0)
            })
        })?;
        Ok(buf.map(|buf| PyBytes::new(py, buf.as_ref())))
    }
}

pub(crate) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<PyQueryCursor>()?;
    module.add_class::<PyGraphCursor>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::io::Source;
    use sparkles::sparql::{QueryOptions, graph_cursor};
    use sparkles::store::Store;

    #[test]
    fn graph_suffix_borrows_pending_and_buffered_large_quads() {
        const LIMIT: u64 = 8 << 20;
        let value = "x".repeat(200_000);
        let store = Store::in_memory(Default::default());
        let turtle = format!(
            "<urn:a> <urn:p> \"{value}\" . <urn:b> <urn:p> \"{value}\" . \
             <urn:c> <urn:p> \"{value}\" ."
        );
        store
            .load(&[Source::from_bytes(
                turtle.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("suffix.nq");
        for file in [false, true] {
            let cursor = graph_cursor(
                store.snapshot(),
                "CONSTRUCT { GRAPH <urn:g> { ?s ?p ?o } } WHERE { ?s ?p ?o }",
                &QueryOptions {
                    max_memory_bytes: Some(LIMIT),
                    ..Default::default()
                },
                &Default::default(),
            )
            .unwrap();
            let budget = cursor.output_budget();
            let meter = cursor.memory_meter();
            let graph = PyGraphCursor::new(cursor, Arc::default(), AHEAD_BYTES).unwrap();
            let mut state = graph.state.lock().unwrap();
            let first = state.refill(2).unwrap().unwrap();
            assert_eq!(state.ahead.len(), 1);
            assert!(state.buffered());
            // A memory limit alone cannot detect an uncharged clone. Check the
            // literal backing at the writer boundary before retrying the suffix.
            let ctl = sparkles::task::Control::none();
            let mut sources = first.batch.quads().iter();
            let error = state.visit_remaining(std::iter::once(first.quad()), &ctl, &mut |q| {
                let source = &sources.next().unwrap().object;
                let (oxrdf::TermRef::Literal(actual), oxrdf::Term::Literal(expected)) =
                    (q.object, source)
                else {
                    panic!("expected literal objects");
                };
                assert!(std::ptr::eq(actual.value(), expected.value()));
                if q.subject == first.quad().subject.as_ref() {
                    Ok(())
                } else {
                    Err(sparkles::Error::Timeout)
                }
            });
            assert!(matches!(error, Err(sparkles::Error::Timeout)));
            assert_eq!(state.ahead.len(), 1);
            let room = if file { 64 << 10 } else { 2 << 20 };
            let _held = budget.reserve(LIMIT - meter.live_bytes() - room).unwrap();
            let out = if file {
                Output::Path(path.clone())
            } else {
                Output::Bytes
            };
            let frame = state
                .write_remaining(
                    out,
                    crate::io::Fmt::Rdf(oxrdfio::RdfFormat::NQuads),
                    std::iter::once(first.quad()),
                    &ctl,
                )
                .unwrap();
            assert_eq!(state.emitted, 3);
            let text = if file {
                assert!(frame.is_none());
                std::fs::read_to_string(&path).unwrap()
            } else {
                std::str::from_utf8(frame.unwrap().as_ref())
                    .unwrap()
                    .to_owned()
            };
            assert_eq!(text.lines().count(), 3);
            assert_eq!(text.matches(&value).count(), 3);
            for subject in ["<urn:a>", "<urn:b>", "<urn:c>"] {
                assert_eq!(text.matches(subject).count(), 1);
            }
        }
    }
}
