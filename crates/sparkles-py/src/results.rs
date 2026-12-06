//! Iterators over quads and query results. Terms become Python objects one at a time;
//! the work that reads the store runs in batches without the GIL.

use crate::errors::{EngineResult, invalid};
use crate::io::{format_from_py, format_of_output, output_from_py, serialize_quads, write_output};
use crate::terms::{PyVariable, quad_to_py, term_to_py, triple_to_py};
use oxrdf::{Quad, Term, Triple};
use pyo3::exceptions::{PyIndexError, PyKeyError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyString, PyTuple};
use rustc_hash::FxHashMap;
use sparkles::QuadIter;
use sparkles::id::Id;
use sparkles::sparql::QueryResult;
use sparkles::sparql::output::{OutputReservation, OwnedRows, term_bytes};
use sparkles::sparql::results::SolutionsFormat;
use sparkles::store::Snapshot;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

/// Items decoded per batch without the GIL.
const BATCH: usize = 1024;
/// Quads of the first batch of a scan of a dataset in memory, which is read with the GIL
/// held: reading a few quads from memory takes less time than giving up the GIL and
/// taking it back.
const INLINE: usize = 16;

// ------------------------------------------------------------------------- quads ----

enum QuadSource {
    /// already in memory (transactions)
    List(std::vec::IntoIter<Quad>),
    /// read from the store in batches
    Scan(Box<QuadIter>),
    /// parsed as the input is read (parse)
    Stream(Box<dyn Iterator<Item = sparkles::Result<Quad>> + Send>),
}

struct QuadState {
    source: QuadSource,
    /// the first refill reads `INLINE` quads with the GIL held (a scan of memory)
    inline: bool,
    buf: VecDeque<Quad>,
    done: bool,
    /// the error that ended the source, raised after the quads read before it
    error: Option<sparkles::Error>,
}

/// An iterator of `Quad`.
#[pyclass(module = "sparkles", name = "QuadIterator")]
pub struct PyQuadIterator {
    state: Mutex<QuadState>,
}

impl PyQuadIterator {
    pub fn from_vec(quads: Vec<Quad>) -> PyQuadIterator {
        PyQuadIterator::new(QuadSource::List(quads.into_iter()))
    }

    pub fn from_scan(it: QuadIter) -> PyQuadIterator {
        PyQuadIterator::new(QuadSource::Scan(Box::new(it)))
    }

    /// A scan of a dataset in memory, whose first few quads are read with the GIL held.
    pub fn from_memory_scan(it: QuadIter) -> PyQuadIterator {
        let it = PyQuadIterator::new(QuadSource::Scan(Box::new(it)));
        it.state.lock().unwrap().inline = true;
        it
    }

    pub fn from_stream(
        it: Box<dyn Iterator<Item = sparkles::Result<Quad>> + Send>,
    ) -> PyQuadIterator {
        PyQuadIterator::new(QuadSource::Stream(it))
    }

    fn new(source: QuadSource) -> PyQuadIterator {
        PyQuadIterator {
            state: Mutex::new(QuadState {
                source,
                inline: false,
                buf: VecDeque::new(),
                done: false,
                error: None,
            }),
        }
    }
}

#[pymethods]
impl PyQuadIterator {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        // A decoded quad is handed out without giving up the GIL. Only a refill, which
        // reads the store, runs detached. Nothing holds the lock while it needs the GIL.
        let ready = {
            let mut st = self.state.lock().unwrap();
            if st.inline {
                st.inline = false;
                refill(&mut st, INLINE);
                if st.buf.is_empty() {
                    return st.error.take().map_or(Ok(None), |e| Err(e).py(py));
                }
            }
            st.buf.pop_front()
        };
        if let Some(q) = ready {
            return quad_to_py(py, q).map(Some);
        }
        let next = py
            .detach(|| {
                let mut st = self.state.lock().unwrap();
                refill(&mut st, BATCH);
                match st.buf.pop_front() {
                    Some(q) => Ok(Some(q)),
                    None => st.error.take().map_or(Ok(None), Err),
                }
            })
            .py(py)?;
        next.map(|q| quad_to_py(py, q)).transpose()
    }
}

impl PyQuadIterator {
    /// The next batch of quads, empty once the source is drained (`sparkles.rdflib`
    /// converts whole batches). An error is raised after the quads read before it.
    pub(crate) fn take_batch(&self, py: Python<'_>) -> PyResult<Vec<Quad>> {
        {
            let mut st = self.state.lock().unwrap();
            if !st.buf.is_empty() {
                return Ok(st.buf.drain(..).collect());
            }
        }
        py.detach(|| {
            let mut st = self.state.lock().unwrap();
            refill(&mut st, BATCH);
            let quads: Vec<Quad> = st.buf.drain(..).collect();
            match st.error.take() {
                Some(e) if quads.is_empty() => Err(e),
                Some(e) => {
                    st.error = Some(e);
                    Ok(quads)
                }
                None => Ok(quads),
            }
        })
        .py(py)
    }
}

impl PyQuadIterator {
    /// The next batch of a scan as engine ids, with the snapshot that decodes them, for
    /// `sparkles.rdflib`, which converts each distinct id of a batch once. `None` when the
    /// source is not a scan, when decoded quads are waiting, or once the scan is done, and
    /// then `take_batch` serves the call, including any error the scan ended with.
    pub(crate) fn take_ids(&self, py: Python<'_>) -> Option<(Arc<Snapshot>, Vec<[Id; 4]>)> {
        let mut st = self.state.lock().unwrap();
        if !matches!(st.source, QuadSource::Scan(_)) || !st.buf.is_empty() || st.done {
            return None;
        }
        if st.inline {
            // a scan of memory: its first few quads are read with the GIL held
            st.inline = false;
            return read_ids(&mut st, INLINE);
        }
        drop(st);
        py.detach(|| read_ids(&mut self.state.lock().unwrap(), BATCH))
    }
}

/// Read up to `limit` quads of a scan as ids. A short batch ends the scan, as in `refill`.
fn read_ids(st: &mut QuadState, limit: usize) -> Option<(Arc<Snapshot>, Vec<[Id; 4]>)> {
    let QuadSource::Scan(it) = &mut st.source else {
        return None;
    };
    let snap = it.snapshot().clone();
    let mut ids = Vec::with_capacity(limit);
    while ids.len() < limit {
        match it.next_ids() {
            Some(Ok(q)) => ids.push(q),
            Some(Err(e)) => {
                st.done = true;
                st.error = Some(e);
                break;
            }
            None => {
                st.done = true;
                break;
            }
        }
    }
    Some((snap, ids))
}

/// Read the next batch of up to `limit` quads from the source into an empty buffer. A
/// batch that comes out short ends the source, so that no later call has to ask it again.
fn refill(st: &mut QuadState, limit: usize) {
    if !st.buf.is_empty() || st.done {
        return;
    }
    let fallible: &mut dyn Iterator<Item = sparkles::Result<Quad>> = match &mut st.source {
        QuadSource::List(it) => {
            st.buf.extend(it.by_ref().take(limit));
            if st.buf.len() < limit {
                st.done = true;
            }
            return;
        }
        QuadSource::Scan(it) => it.as_mut(),
        QuadSource::Stream(it) => it.as_mut(),
    };
    let mut read = 0;
    for q in fallible.take(limit) {
        read += 1;
        match q {
            Ok(q) => st.buf.push_back(q),
            Err(e) => {
                // the quads before the error come first
                st.done = true;
                st.error = Some(e);
                break;
            }
        }
    }
    if read < limit {
        st.done = true;
    }
}

// --------------------------------------------------------------------- solutions ----

/// Variables at most this many are found by comparing names, which is faster than
/// hashing for so few.
const LINEAR_VARS: usize = 4;

/// The projected variables of a result, in column order, with each name's column.
pub(crate) struct Vars {
    names: Arc<[String]>,
    /// the column of each name, built only for more than [`LINEAR_VARS`] variables
    index: FxHashMap<String, usize>,
}

impl Vars {
    pub(crate) fn new(names: &[String]) -> Arc<Vars> {
        let index = if names.len() > LINEAR_VARS {
            let mut index = FxHashMap::with_capacity_and_hasher(names.len(), Default::default());
            for (i, name) in names.iter().enumerate() {
                // the first column of a repeated name wins, as in a scan
                index.entry(name.clone()).or_insert(i);
            }
            index
        } else {
            FxHashMap::default()
        };
        Arc::new(Vars {
            names: names.into(),
            index,
        })
    }

    pub(crate) fn names(&self) -> &[String] {
        &self.names
    }

    fn position(&self, name: &str) -> Option<usize> {
        if self.names.len() > LINEAR_VARS {
            self.index.get(name).copied()
        } else {
            self.names.iter().position(|v| v == name)
        }
    }
}

/// The Python terms of one result handed out so far, by id, so that a term repeated
/// across rows becomes one Python object. Only code holding the GIL uses it, and
/// nothing holds its lock while it runs Python code.
///
/// Only the iterator holds the cache. A solution holds its own objects and not the
/// cache, so the cache and the objects only it holds are freed with the iterator even
/// while solutions are kept. The cache holds at most [`TERM_CACHE_MAX`] terms and
/// [`TERM_CACHE_BYTES`] of estimated term payload, and is cleared when either would be
/// passed. A term larger than [`TERM_CACHE_TERM_MAX`] is never cached, so a large
/// literal repeated across rows becomes a new object in each row.
struct TermCache(Mutex<CachedTerms>);

#[derive(Default)]
struct CachedTerms {
    map: FxHashMap<Id, Py<PyAny>>,
    /// the estimated payload of the terms in `map`
    bytes: u64,
}

const TERM_CACHE_MAX: usize = 1 << 16;
const TERM_CACHE_BYTES: u64 = 8 << 20;
const TERM_CACHE_TERM_MAX: u64 = 64 << 10;

impl TermCache {
    fn get<'py>(&self, py: Python<'py>, id: Id, term: &Term) -> PyResult<Bound<'py, PyAny>> {
        if let Some(ob) = self.0.lock().unwrap().map.get(&id) {
            return Ok(ob.bind(py).clone());
        }
        let ob = term_to_py(py, term)?;
        let Some(bytes) = term_bytes(term).filter(|&b| b <= TERM_CACHE_TERM_MAX) else {
            return Ok(ob);
        };
        let (ob, evicted) = {
            let mut c = self.0.lock().unwrap();
            // another thread may have cached the term while this one converted it
            if let Some(cached) = c.map.get(&id) {
                (cached.bind(py).clone(), CachedTerms::default())
            } else {
                let evicted = if c.map.len() >= TERM_CACHE_MAX || c.bytes + bytes > TERM_CACHE_BYTES
                {
                    std::mem::take(&mut *c)
                } else {
                    CachedTerms::default()
                };
                c.map.insert(id, ob.clone().unbind());
                c.bytes += bytes;
                (ob, evicted)
            }
        };
        // the evicted objects are released with the lock free
        drop(evicted);
        Ok(ob)
    }
}

/// Bytes of an id.
const ID_BYTES: u64 = std::mem::size_of::<Id>() as u64;
/// Bytes charged per slot of a hash table keyed by id, with its control byte and slack.
const SLOT_BYTES: u64 = 24;

/// One batch of SELECT rows as engine ids, with each distinct bound id decoded once.
/// The batch belongs to the iterator. A solution handed out owns shared handles to its
/// own terms only, so keeping a solution keeps nothing else of its batch.
struct SolBatch {
    rows: usize,
    width: usize,
    /// `rows * width` ids, row by row
    ids: Vec<Id>,
    /// the row of `decoded` of each distinct bound id of `ids`; an id missing here is
    /// unbound
    index: FxHashMap<Id, usize>,
    /// the term of each distinct bound id, one per row, charged to the result's budget
    decoded: OwnedRows,
    /// the shared handles handed out so far, so a term repeated in the batch is copied
    /// once
    shared: FxHashMap<Id, Arc<Term>>,
    /// the admission of `ids`, `index` and `shared`, released after them
    _scratch: OutputReservation,
}

impl SolBatch {
    fn term(&self, row: usize, column: usize) -> Option<&Term> {
        let id = self.ids[row * self.width + column];
        decoded_term(&self.decoded, &self.index, id)
    }

    /// The cells of `row`, sharing each term with the other rows that bind it.
    fn cells(&mut self, row: usize) -> Box<[Cell]> {
        let SolBatch {
            width,
            ids,
            index,
            decoded,
            shared,
            ..
        } = self;
        ids[row * *width..(row + 1) * *width]
            .iter()
            .map(|&id| Cell {
                id,
                term: decoded_term(decoded, index, id).map(|t| {
                    shared
                        .entry(id)
                        .or_insert_with(|| Arc::new(t.clone()))
                        .clone()
                }),
            })
            .collect()
    }
}

fn decoded_term<'a>(
    decoded: &'a OwnedRows,
    index: &FxHashMap<Id, usize>,
    id: Id,
) -> Option<&'a Term> {
    let row = *index.get(&id)?;
    decoded.row(row).ok()?.values()[0].as_ref()
}

/// The rows of a batch not yet handed out, which `sparkles.rdflib` converts whole,
/// reading each term where it was decoded.
pub(crate) struct SolRows {
    batch: SolBatch,
    start: usize,
}

impl SolRows {
    pub(crate) fn len(&self) -> usize {
        self.batch.rows - self.start
    }

    pub(crate) fn width(&self) -> usize {
        self.batch.width
    }

    pub(crate) fn term(&self, row: usize, column: usize) -> Option<&Term> {
        self.batch.term(self.start + row, column)
    }
}

struct SolState {
    /// `None` once `serialize` has written the solutions
    result: Option<QueryResult>,
    /// the next row of the result to read into a batch
    row: usize,
    /// the batch being handed out, and its next row
    batch: Option<SolBatch>,
    next: usize,
    cache: Arc<TermCache>,
}

impl SolState {
    /// The cells of the next row of the current batch. The batch is freed with its last
    /// row.
    fn pop(&mut self) -> Option<Box<[Cell]>> {
        let batch = self.batch.as_mut()?;
        if self.next == batch.rows {
            self.batch = None;
            return None;
        }
        let cells = batch.cells(self.next);
        self.next += 1;
        if self.next == batch.rows {
            self.batch = None;
        }
        Some(cells)
    }

    /// The rows of the current batch not yet handed out.
    fn drain(&mut self) -> Option<SolRows> {
        let batch = self.batch.take()?;
        let start = std::mem::take(&mut self.next);
        (start < batch.rows).then_some(SolRows { batch, start })
    }
}

/// The solutions of a SELECT query: an iterator of `QuerySolution`.
#[pyclass(module = "sparkles", name = "QuerySolutions")]
pub struct PyQuerySolutions {
    vars: Arc<Vars>,
    state: Mutex<SolState>,
}

impl PyQuerySolutions {
    /// The next batch of rows, `None` once all have been handed out (`sparkles.rdflib`
    /// converts whole batches).
    pub(crate) fn take_batch(&self, py: Python<'_>) -> PyResult<Option<SolRows>> {
        {
            let mut st = self.state.lock().unwrap();
            if let Some(rows) = st.drain() {
                return Ok(Some(rows));
            }
        }
        py.detach(|| {
            let mut st = self.state.lock().unwrap();
            fill_solutions(&mut st)?;
            Ok(st.drain())
        })
        .py(py)
    }

    pub fn new(result: QueryResult) -> PyQuerySolutions {
        PyQuerySolutions {
            vars: Vars::new(result.variables()),
            state: Mutex::new(SolState {
                result: Some(result),
                row: 0,
                batch: None,
                next: 0,
                cache: Arc::new(TermCache(Mutex::new(CachedTerms::default()))),
            }),
        }
    }

    /// The solution of a row's cells. Each cell becomes a Python object through the
    /// result's cache, so a term repeated across rows is one object, and the solution
    /// owns its objects and nothing else of its batch or the cache. It runs with the
    /// iterator's lock free, since making an object can run Python code.
    fn solution(
        &self,
        py: Python<'_>,
        cells: &[Cell],
        cache: &TermCache,
    ) -> PyResult<PyQuerySolution> {
        let objects = cells
            .iter()
            .map(|Cell { id, term }| {
                term.as_ref()
                    .map(|t| cache.get(py, *id, t).map(Bound::unbind))
                    .transpose()
            })
            .collect::<PyResult<_>>()?;
        Ok(PyQuerySolution {
            vars: self.vars.clone(),
            values: Values::Objects(objects),
        })
    }
}

#[pymethods]
impl PyQuerySolutions {
    /// The projected variables, in column order.
    #[getter]
    fn variables(&self) -> Vec<PyVariable> {
        self.vars
            .names()
            .iter()
            .map(|v| PyVariable { name: v.clone() })
            .collect()
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Option<PyQuerySolution>> {
        // as for quads, only a refill gives up the GIL
        let pop = |st: &mut SolState| st.pop().map(|cells| (cells, st.cache.clone()));
        let ready = pop(&mut self.state.lock().unwrap());
        let next = match ready {
            Some(next) => Some(next),
            None => py
                .detach(|| {
                    let mut st = self.state.lock().unwrap();
                    fill_solutions(&mut st)?;
                    Ok(pop(&mut st))
                })
                .py(py)?,
        };
        next.map(|(cells, cache)| self.solution(py, &cells, &cache))
            .transpose()
    }

    /// Write the solutions as SPARQL results in `format` (`json`, `xml`, `csv` or `tsv`,
    /// or a media type). Returns bytes when `output` is `None`, writes a file for a path,
    /// and writes to a binary file object otherwise. It consumes the solutions, and it
    /// must come before any are iterated.
    #[pyo3(signature = (output = None, format = "json"))]
    fn serialize<'py>(
        &self,
        py: Python<'py>,
        output: Option<&Bound<'py, PyAny>>,
        format: &str,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        let Some(fmt) = SolutionsFormat::from_name(format) else {
            return Err(PyValueError::new_err(format!(
                "unknown SPARQL results format {format:?}: use json, xml, csv or tsv"
            )));
        };
        let out = output_from_py(output)?;
        let result = {
            let mut st = self.state.lock().unwrap();
            if st.row > 0 {
                return Err(invalid(py, "serialize the solutions before iterating them"));
            }
            st.result.take()
        };
        let Some(result) = result else {
            return Err(invalid(py, "the solutions have already been serialized"));
        };
        write_output(py, out, None, move |w| {
            sparkles::sparql::results::write_solutions(&result, fmt, w, None).map(|_| 0)
        })
    }

    fn __repr__(&self) -> String {
        format!("<QuerySolutions variables={:?}>", self.vars.names())
    }
}

/// Rows of a batch read between checks of the query's controls.
const POLL_ROWS: usize = 64;

/// Read the next batch of rows as ids once the current batch is handed out, and decode
/// each distinct bound id of it once. The query's controls are checked before anything
/// is allocated and while the ids are read, the scratch tables are admitted by the
/// result's memory budget before they grow, and the terms are decoded under that
/// budget, which can refuse.
fn fill_solutions(st: &mut SolState) -> sparkles::Result<()> {
    if st.batch.as_ref().is_some_and(|b| st.next < b.rows) {
        return Ok(());
    }
    st.batch = None;
    st.next = 0;
    let Some(r) = &st.result else {
        return Ok(());
    };
    let table = r.table();
    let end = (st.row + BATCH).min(table.len());
    // An exhausted iterator stays exhausted, even after cancellation.
    if st.row == end {
        return Ok(());
    }
    let budget = r.output_budget();
    let width = table.width();
    let rows = end - st.row;
    let cells = rows * width;
    // the ids, the distinct ids and their index, each at most one entry per cell, and
    // the index at up to twice its entries for the slack of its table
    let mut scratch = budget.reserve(cells as u64 * (2 * ID_BYTES + 2 * SLOT_BYTES))?;
    let columns: Vec<&[Id]> = table.columns().collect();
    let mut ids = Vec::with_capacity(cells);
    let mut distinct = Vec::new();
    let mut index = FxHashMap::default();
    for row in st.row..end {
        if (row - st.row) % POLL_ROWS == POLL_ROWS - 1 {
            budget.check()?;
        }
        for column in &columns {
            let id = column[row];
            ids.push(id);
            if !id.is_undef() {
                index.entry(id).or_insert_with(|| {
                    distinct.push(id);
                    distinct.len() - 1
                });
            }
        }
    }
    let decoded = r.decode_ids(&distinct)?;
    drop(distinct);
    // keep the ids and the index, and admit the shared handles before they are made
    let n = index.len() as u64;
    let keep = cells as u64 * ID_BYTES + (index.capacity() as u64 + 2 * n) * SLOT_BYTES;
    if keep <= scratch.bytes() {
        scratch.release_to(keep)?;
    } else {
        scratch.grow_to(keep)?;
    }
    let shared = FxHashMap::with_capacity_and_hasher(index.len(), Default::default());
    st.batch = Some(SolBatch {
        rows,
        width,
        ids,
        index,
        decoded,
        shared,
        _scratch: scratch,
    });
    st.row = end;
    Ok(())
}

/// The terms of one solution: decoded terms, converted on each read, or the Python
/// objects of a row of `QuerySolutions`, which may be shared with other rows.
enum Values {
    Terms(Vec<Option<Term>>),
    Objects(Box<[Option<Py<PyAny>>]>),
}

/// A cell of a row of a batch: its id, and its term when it is bound.
struct Cell {
    id: Id,
    term: Option<Arc<Term>>,
}

/// One solution: a tuple of terms (`None` for unbound variables) that also maps
/// variable names to terms.
#[pyclass(frozen, module = "sparkles", name = "QuerySolution")]
pub struct PyQuerySolution {
    vars: Arc<Vars>,
    values: Values,
}

impl PyQuerySolution {
    pub(crate) fn new(vars: Arc<Vars>, values: Vec<Option<Term>>) -> Self {
        Self {
            vars,
            values: Values::Terms(values),
        }
    }

    fn width(&self) -> usize {
        match &self.values {
            Values::Terms(v) => v.len(),
            Values::Objects(v) => v.len(),
        }
    }

    fn is_bound(&self, i: usize) -> bool {
        match &self.values {
            Values::Terms(v) => v[i].is_some(),
            Values::Objects(v) => v[i].is_some(),
        }
    }

    fn index(&self, key: &Bound<'_, PyAny>) -> PyResult<usize> {
        // A name is the common key. It is tried first, because a failed integer
        // conversion makes and discards a Python exception.
        let position = |name: &str| {
            self.vars
                .position(name)
                .ok_or_else(|| PyKeyError::new_err(name.to_string()))
        };
        if let Ok(s) = key.cast::<PyString>() {
            return position(s.to_str()?.trim_start_matches(['?', '$']));
        }
        if let Ok(v) = key.cast::<PyVariable>() {
            return position(&v.get().name);
        }
        if let Ok(i) = key.extract::<isize>() {
            let n = self.width() as isize;
            let j = if i < 0 { i + n } else { i };
            if !(0..n).contains(&j) {
                return Err(PyIndexError::new_err("solution index out of range"));
            }
            return Ok(j as usize);
        }
        Err(PyTypeError::new_err(
            "a solution is indexed by int, str or Variable",
        ))
    }

    fn value<'py>(&self, py: Python<'py>, i: usize) -> PyResult<Option<Bound<'py, PyAny>>> {
        match &self.values {
            Values::Terms(v) => v[i].as_ref().map(|t| term_to_py(py, t)).transpose(),
            Values::Objects(v) => Ok(v[i].as_ref().map(|ob| ob.bind(py).clone())),
        }
    }
}

#[pymethods]
impl PyQuerySolution {
    fn __getitem__<'py>(
        &self,
        py: Python<'py>,
        key: &Bound<'py, PyAny>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        let i = self.index(key)?;
        self.value(py, i)
    }

    /// The term of a variable, or `default` when it is unbound or not projected.
    #[pyo3(signature = (key, default = None))]
    fn get<'py>(
        &self,
        py: Python<'py>,
        key: &Bound<'py, PyAny>,
        default: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        match self.index(key) {
            Ok(i) => Ok(self.value(py, i)?.or(default)),
            Err(e) if e.is_instance_of::<PyKeyError>(py) => Ok(default),
            Err(e) => Err(e),
        }
    }

    fn __len__(&self) -> usize {
        self.width()
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(self.tuple(py)?.try_iter()?.into_any())
    }

    fn __contains__(&self, name: &Bound<'_, PyAny>) -> bool {
        self.index(name)
            .is_ok_and(|i| name.extract::<isize>().is_err() && self.is_bound(i))
    }

    /// The bound variables and their terms.
    fn as_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        for (i, v) in self.vars.names().iter().enumerate() {
            if let Some(t) = self.value(py, i)? {
                d.set_item(v, t)?;
            }
        }
        Ok(d)
    }

    /// The projected variable names.
    fn keys(&self) -> Vec<String> {
        self.vars.names().to_vec()
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let mut parts = Vec::new();
        for (i, v) in self.vars.names().iter().enumerate() {
            if let Some(t) = self.value(py, i)? {
                parts.push(format!("{v}={}", t.repr()?));
            }
        }
        Ok(format!("<QuerySolution {}>", parts.join(" ")))
    }
}

impl PyQuerySolution {
    fn tuple<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let items = (0..self.width())
            .map(|i| self.value(py, i))
            .collect::<PyResult<Vec<_>>>()?;
        PyTuple::new(py, items)
    }
}

// ----------------------------------------------------------------------- triples ----

/// The triples of a CONSTRUCT or DESCRIBE query: an iterator of `Triple`.
#[pyclass(module = "sparkles", name = "QueryTriples")]
pub struct PyQueryTriples {
    triples: Mutex<std::vec::IntoIter<Triple>>,
    /// the quads of a CONSTRUCT's `GRAPH` blocks (Jena ARQ)
    quads: Vec<Quad>,
}

impl PyQueryTriples {
    pub fn new(triples: Vec<Triple>, quads: Vec<Quad>) -> PyQueryTriples {
        PyQueryTriples {
            triples: Mutex::new(triples.into_iter()),
            quads,
        }
    }
}

#[pymethods]
impl PyQueryTriples {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        let next = self.triples.lock().unwrap().next();
        next.map(|t| triple_to_py(py, t)).transpose()
    }

    /// The quads in named graphs of a CONSTRUCT with Jena ARQ's `GRAPH` template blocks
    /// (the default graph's triples are the iteration).
    #[getter]
    fn quads<'py>(&self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyAny>>> {
        self.quads
            .iter()
            .map(|q| quad_to_py(py, q.clone()))
            .collect()
    }

    /// Write the triples not yet iterated in an RDF format (Turtle by default), and in a
    /// dataset format (TriG, N-Quads) the quads too. Returns bytes when `output` is
    /// `None`, writes a file for a path, and writes to a binary file object otherwise.
    /// It consumes the triples.
    #[pyo3(signature = (output = None, format = None, *, prefixes = None))]
    fn serialize<'py>(
        &self,
        py: Python<'py>,
        output: Option<&Bound<'py, PyAny>>,
        format: Option<&Bound<'py, PyAny>>,
        prefixes: Option<BTreeMap<String, String>>,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        let out = output_from_py(output)?;
        let format = format_from_py(format)?
            .or_else(|| format_of_output(&out))
            .unwrap_or(crate::io::Fmt::Rdf(oxrdfio::RdfFormat::Turtle));
        let triples: Vec<Triple> = self.triples.lock().unwrap().by_ref().collect();
        let named = if format.supports_datasets() {
            self.quads.clone()
        } else {
            Vec::new()
        };
        let prefixes = prefixes.unwrap_or_default();
        write_output(py, out, None, move |w| {
            let quads = triples
                .into_iter()
                .map(|t| Ok(t.in_graph(oxrdf::GraphName::DefaultGraph)))
                .chain(named.into_iter().map(Ok));
            serialize_quads(w, format, prefixes, quads, false)
        })
    }
}

// ------------------------------------------------------------------------ update ----

/// What a SPARQL Update request changed.
#[pyclass(frozen, module = "sparkles", name = "UpdateStats", skip_from_py_object)]
pub struct PyUpdateStats {
    /// quads inserted, summed over the operations
    #[pyo3(get)]
    pub inserted: u64,
    /// quads deleted, summed over the operations
    #[pyo3(get)]
    pub deleted: u64,
    #[pyo3(get)]
    pub operations: usize,
}

impl From<sparkles::sparql::update::UpdateStats> for PyUpdateStats {
    fn from(s: sparkles::sparql::update::UpdateStats) -> Self {
        PyUpdateStats {
            inserted: s.inserted,
            deleted: s.deleted,
            operations: s.operations,
        }
    }
}

/// What applying an RDF Patch did.
#[pyclass(frozen, module = "sparkles", name = "PatchStats", skip_from_py_object)]
pub struct PyPatchStats {
    /// whether the patch made a commit
    #[pyo3(get)]
    pub committed: bool,
    /// the commit, or the unchanged head
    #[pyo3(get)]
    pub commit: u64,
    /// `A` rows that added a quad
    #[pyo3(get)]
    pub inserted: u64,
    /// `D` rows that removed a quad
    #[pyo3(get)]
    pub deleted: u64,
    /// the rows read
    #[pyo3(get)]
    pub rows: u64,
    /// a `TA` row aborted the patch
    #[pyo3(get)]
    pub aborted: bool,
    /// the patch's `prev` named a commit of this dataset, which was the head
    #[pyo3(get)]
    pub prev_checked: bool,
    #[pyo3(get)]
    pub prefixes_set: u64,
    #[pyo3(get)]
    pub prefixes_removed: u64,
}

impl From<sparkles::store::PatchOutcome> for PyPatchStats {
    fn from(o: sparkles::store::PatchOutcome) -> Self {
        PyPatchStats {
            committed: o.receipt.committed,
            commit: o.receipt.commit.seq,
            inserted: o.inserted,
            deleted: o.deleted,
            rows: o.rows,
            aborted: o.aborted,
            prev_checked: o.prev_checked,
            prefixes_set: o.prefixes_set,
            prefixes_removed: o.prefixes_removed,
        }
    }
}

#[pymethods]
impl PyPatchStats {
    fn __repr__(&self) -> String {
        format!(
            "PatchStats(committed={}, commit={}, inserted={}, deleted={}, rows={}, aborted={})",
            if self.committed { "True" } else { "False" },
            self.commit,
            self.inserted,
            self.deleted,
            self.rows,
            if self.aborted { "True" } else { "False" },
        )
    }
}

#[pymethods]
impl PyUpdateStats {
    fn __repr__(&self) -> String {
        format!(
            "UpdateStats(inserted={}, deleted={}, operations={})",
            self.inserted, self.deleted, self.operations
        )
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyQuadIterator>()?;
    m.add_class::<PyQuerySolutions>()?;
    m.add_class::<PyQuerySolution>()?;
    m.add_class::<PyQueryTriples>()?;
    m.add_class::<PyUpdateStats>()?;
    m.add_class::<PyPatchStats>()?;
    Ok(())
}
