//! Iterators over quads and query results. The work that reads the store runs in
//! batches without the GIL. SELECT batches share small Python terms by id.

use crate::errors::{EngineResult, invalid};
use crate::io::{
    Fmt, Output, format_from_py, format_of_output, output_from_py, serialize_quads, write_query,
};
use crate::terms::{PyVariable, quad_to_py, term_to_py, triple_to_py};
use oxrdf::{Quad, Term};
use pyo3::exceptions::{PyIndexError, PyKeyError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyString, PyTuple};
use rustc_hash::FxHashMap;
use sparkles::QuadIter;
use sparkles::id::Id;
use sparkles::sparql::QueryResult;
use sparkles::sparql::output::{
    DetachedTerm, OutputReservation, OwnedBytes, OwnedRows, term_bytes,
};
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
/// passed. A term larger than [`TERM_CACHE_TERM_MAX`] is never cached. A row keeps such
/// a term as a shared native copy, charged to the result's memory account without
/// keeping the query's snapshot, and makes its Python object on the first read of the
/// cell, so an unread large cell costs no conversion.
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

/// Whether a term is too large for the cache, and becomes a Python object only when a
/// row's cell is read.
fn is_large(term: &Term) -> bool {
    term_bytes(term).is_none_or(|b| b > TERM_CACHE_TERM_MAX)
}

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
/// Bytes charged per bucket of a hash table keyed by id, with its control byte and slack.
const SLOT_BYTES: u64 = 24;
/// Bytes of an entry of [`SolBatch::large`].
const LARGE_BYTES: u64 = std::mem::size_of::<(usize, DetachedTerm)>() as u64;
/// The distinct ids a batch first makes room for.
const MIN_DISTINCT: usize = 16;

/// The buckets of a hash table that holds `capacity` entries, as `hashbrown` sizes it.
fn buckets(capacity: usize) -> u64 {
    match capacity {
        0 => 0,
        1..4 => 4,
        4..8 => 8,
        _ => (capacity.saturating_mul(8) / 7).next_power_of_two() as u64,
    }
}

/// The bytes of the distinct ids of a batch and of their index, at these capacities.
fn distinct_bytes(ids: usize, index: usize) -> u64 {
    ids as u64 * ID_BYTES + buckets(index) * SLOT_BYTES
}

/// One batch of SELECT rows as engine ids, with each distinct bound id decoded once.
/// The batch belongs to the iterator. A solution handed out owns its Python objects and
/// the native handles of its unread large terms, and keeps nothing else of its batch.
struct SolBatch {
    // Initialized outside the state lock while attached to Python. Large
    // cells stay detached until looked up, even on the row-wise path.
    objects: pyo3::sync::PyOnceLock<Vec<Option<Py<PyAny>>>>,
    precompute: bool,
    rows: usize,
    width: usize,
    /// `rows * width` ids, row by row
    ids: Vec<Id>,
    /// the row of `decoded` of each distinct bound id of `ids`; an id missing here is
    /// unbound
    index: FxHashMap<Id, usize>,
    /// the term of each distinct bound id, one per row, charged to the result's budget
    decoded: OwnedRows,
    /// the rows of `decoded` whose terms are too large for the cache, in order, each with
    /// a charged copy of its own that the rows binding it share, so that a solution
    /// keeping an unread large term keeps no other term of the batch and not the query's
    /// snapshot. Only a batch handed out row by row makes them, since `sparkles.rdflib`
    /// reads every term of its batches in `decoded`.
    large: Vec<(usize, DetachedTerm)>,
    /// whether the batch is handed out row by row and made `large`
    rowwise: bool,
    /// the admission of `ids`, `index` and `large`, released after them
    _scratch: OutputReservation,
}

struct RowCells {
    batch: Arc<SolBatch>,
    row: usize,
}

impl SolBatch {
    fn term(&self, row: usize, column: usize) -> Option<&Term> {
        let id = self.ids[row * self.width + column];
        decoded_term(&self.decoded, &self.index, id)
    }

    fn objects(&self, py: Python<'_>, cache: &TermCache) -> PyResult<&[Option<Py<PyAny>>]> {
        if let Some(objects) = self.objects.get(py) {
            return Ok(objects);
        }
        let mut objects: Vec<_> = (0..self.decoded.len()).map(|_| None).collect();
        for (&id, &at) in &self.index {
            if let Some(t) = self
                .decoded
                .row(at)
                .ok()
                .and_then(|r| r.values()[0].as_ref())
                && !is_large(t)
            {
                objects[at] = Some(cache.get(py, id, t)?.unbind());
            }
        }
        // Another consumer may have initialized the same batch during a
        // Python allocation. Never hold a lock over conversion or decref.
        let _ = self.objects.set(py, objects);
        Ok(self.objects.get(py).unwrap())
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
    batch: Arc<SolBatch>,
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
    batch: Option<Arc<SolBatch>>,
    next: usize,
    cache: Arc<TermCache>,
}

impl SolState {
    /// The cells of the next row of the current batch. The batch is freed with its last
    /// row, apart from the decoded terms that the row's cells still borrow.
    fn pop(&mut self) -> Option<RowCells> {
        let batch = self.batch.as_ref()?;
        debug_assert!(
            batch.rowwise,
            "a batch handed out whole has no large copies"
        );
        if self.next == batch.rows {
            self.batch = None;
            return None;
        }
        let cells = RowCells {
            batch: batch.clone(),
            row: self.next,
        };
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
            fill_solutions(&mut st, false)?;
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

    /// The solution of a row's cells. Each small cell becomes a Python object through
    /// the result's cache, reading its term where the batch decoded it, so a term
    /// repeated across rows is one object while it stays cached. A large cell keeps its
    /// own copy and becomes an object on its first read. The solution owns nothing else
    /// of its batch or the cache. It runs with the iterator's lock free, since making an
    /// object can run Python code.
    fn solution(
        &self,
        py: Python<'_>,
        row: RowCells,
        cache: &TermCache,
    ) -> PyResult<PyQuerySolution> {
        let RowCells { batch, row } = row;
        // A page larger than the term cache must observe eviction in row
        // order. Do not let the precomputed array keep evicted objects alive.
        let ready = if batch.precompute {
            batch.objects(py, cache)?
        } else {
            &[]
        };
        let mut objects = Vec::with_capacity(batch.width);
        let mut large = Vec::new();
        for (column, id) in batch.ids[row * batch.width..(row + 1) * batch.width]
            .iter()
            .enumerate()
        {
            let object = if let Some(&at) = batch.index.get(id) {
                if let Some(Some(object)) = ready.get(at) {
                    Some(object.clone_ref(py))
                } else if let Ok(i) = batch.large.binary_search_by_key(&at, |(row, _)| *row) {
                    large.push(LargeSlot {
                        column,
                        cell: Mutex::new(LargeCell::Term(batch.large[i].1.clone())),
                    });
                    None
                } else if let Some(term) = decoded_term(&batch.decoded, &batch.index, *id) {
                    Some(cache.get(py, *id, term)?.unbind())
                } else {
                    None
                }
            } else {
                None
            };
            objects.push(object);
        }
        Ok(PyQuerySolution {
            vars: self.vars.clone(),
            values: Values::Objects {
                cells: objects.into_boxed_slice(),
                large: (!large.is_empty()).then(|| large.into_boxed_slice()),
            },
        })
    }
}

/// Private owner passed to the optional PyArrow adapter. Each pull builds
/// Arrow validity bits, offsets and UTF-8 data without Python row or term objects.
#[pyclass]
struct ArrowSource {
    source: PyQuerySolutions,
    pending: Option<SolRows>,
}

type ArrowBuffers<'py> = (
    Bound<'py, PyBytes>,
    Bound<'py, PyBytes>,
    Bound<'py, PyBytes>,
);

#[pymethods]
impl ArrowSource {
    fn pull<'py>(&mut self, py: Python<'py>) -> PyResult<Option<(usize, Vec<ArrowBuffers<'py>>)>> {
        py.check_signals()?;
        let rows = match self.pending.take() {
            Some(rows) => rows,
            None => match self.source.take_batch(py)? {
                Some(rows) => rows,
                None => return Ok(None),
            },
        };
        let (len, columns) = py.detach(|| {
            use std::io::Write;
            let mut columns: Vec<_> = (0..rows.width())
                .map(|_| {
                    (
                        vec![0u8; rows.len().div_ceil(8)],
                        vec![0u8; 8],
                        Vec::<u8>::new(),
                    )
                })
                .collect();
            // Repeated large terms occupy one decoded slot but must be expanded
            // for Arrow. Stop at a row boundary, allowing one oversized row.
            let mut size = 0;
            let mut len = 0;
            for r in 0..rows.len() {
                for (c, (valid, offsets, data)) in columns.iter_mut().enumerate() {
                    if let Some(term) = rows.term(r, c) {
                        valid[r / 8] |= 1 << (r % 8);
                        let before = data.len();
                        write!(data, "{term}").expect("writing to a Vec");
                        size += data.len() - before;
                    }
                    offsets.extend_from_slice(&(data.len() as i64).to_ne_bytes());
                }
                len += 1;
                if size >= 4 << 20 {
                    break;
                }
            }
            (len, columns)
        });
        if len < rows.len() {
            self.pending = Some(SolRows {
                start: rows.start + len,
                batch: rows.batch,
            });
        }
        Ok(Some((
            len,
            columns
                .into_iter()
                .map(|(valid, offsets, data)| {
                    (
                        PyBytes::new(py, &valid),
                        PyBytes::new(py, &offsets),
                        PyBytes::new(py, &data),
                    )
                })
                .collect(),
        )))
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
                    fill_solutions(&mut st, true)?;
                    Ok(pop(&mut st))
                })
                .py(py)?,
        };
        next.map(|(row, cache)| self.solution(py, row, &cache))
            .transpose()
    }

    /// Consume the remaining solutions as Arrow large strings in RDF term syntax.
    #[pyo3(signature = (requested_schema=None))]
    fn __arrow_c_stream__<'py>(
        slf: Bound<'py, Self>,
        requested_schema: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        py.import("pyarrow")?; // Fail before transferring the source.
        let module = py.import("sparkles._arrow")?;
        let vars = slf.borrow().vars.names().to_vec();
        // Transfer the iterator once. Only the reader can advance the result.
        let source = {
            let this = slf.borrow();
            let mut st = this.state.lock().unwrap();
            if st.result.is_none() {
                return Err(invalid(py, "the solutions were already consumed"));
            }
            let state = SolState {
                result: st.result.take(),
                row: st.row,
                batch: st.batch.take(),
                next: st.next,
                cache: st.cache.clone(),
            };
            PyQuerySolutions {
                vars: this.vars.clone(),
                state: Mutex::new(state),
            }
        };
        module.getattr("stream")?.call1((
            ArrowSource {
                source,
                pending: None,
            },
            vars,
            requested_schema,
        ))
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
        let buf = py
            .detach(move || {
                let budget = result.output_budget();
                write_query(out, &budget, &|| budget.check(), |w| {
                    sparkles::sparql::results::write_solutions(&result, fmt, w, None).map(|_| 0)
                })
            })
            .py(py)?;
        Ok(buf.map(|b| PyBytes::new(py, b.as_ref())))
    }

    fn __repr__(&self) -> String {
        format!("<QuerySolutions variables={:?}>", self.vars.names())
    }
}

/// Rows of a batch read between checks of the query's controls.
const POLL_ROWS: usize = 64;

/// Read the next batch of rows as ids once the current batch is handed out, and decode
/// each distinct bound id of it once. The query's controls are checked before anything
/// is allocated and while the ids are read. The result's memory budget admits the ids
/// before they are read, and the distinct ids and their index before each time they
/// grow for a new id, with the old and new allocations of a growth both counted until
/// the old ones are freed. The terms are decoded under that budget, which can refuse.
/// For a batch handed out row by row (`rowwise`), each term too large for the cache is
/// copied once under it, so that the rows binding it share a copy of their own.
fn fill_solutions(st: &mut SolState, rowwise: bool) -> sparkles::Result<()> {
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
    let fixed = cells as u64 * ID_BYTES;
    let mut scratch = budget.reserve(fixed)?;
    let mut ids = Vec::with_capacity(cells);
    let mut distinct: Vec<Id> = Vec::new();
    let mut index: FxHashMap<Id, usize> = FxHashMap::default();
    // the distinct ids admitted so far, which both tables hold without growing
    let mut room = 0usize;
    for row in st.row..end {
        if (row - st.row) % POLL_ROWS == POLL_ROWS - 1 {
            budget.check()?;
        }
        // the table's columns are walked in place, with no list of them to admit
        for column in table.columns() {
            let id = column[row];
            ids.push(id);
            if id.is_undef() {
                continue;
            }
            if index.contains_key(&id) {
                continue;
            }
            if index.len() == room && room < cells {
                // Full and the id is new: admit twice the room before it is added. The
                // old tables stay allocated while each moves to its new one, and the
                // admission falls to the new tables as soon as both have moved.
                room = (room * 2).max(MIN_DISTINCT).min(cells);
                scratch.grow_to(
                    fixed
                        + distinct_bytes(distinct.capacity(), index.capacity())
                        + distinct_bytes(room, room),
                )?;
                distinct.reserve_exact(room - distinct.len());
                index.reserve(room - index.len());
                let live = fixed + distinct_bytes(distinct.capacity(), index.capacity());
                if live <= scratch.bytes() {
                    scratch.release_to(live)?;
                } else {
                    scratch.grow_to(live)?;
                }
            }
            let pos = distinct.len();
            distinct.push(id);
            index.insert(id, pos);
        }
    }
    let decoded = r.decode_ids(&distinct)?;
    drop(distinct);
    // keep the ids and the index, and admit the list of large terms before it is made
    let mut keep = fixed + buckets(index.capacity()) * SLOT_BYTES;
    let large_term = |at: usize| {
        decoded
            .row(at)
            .ok()
            .and_then(|r| r.values()[0].as_ref())
            .filter(|t| is_large(t))
    };
    let mut count = 0;
    let mut payload = 0u64;
    if rowwise {
        for at in 0..decoded.len() {
            if let Some(t) = decoded.row(at)?.values()[0].as_ref() {
                match term_bytes(t) {
                    Some(n) if n <= TERM_CACHE_TERM_MAX => payload = payload.saturating_add(n),
                    _ => count += 1,
                }
            }
        }
    }
    keep += count as u64 * LARGE_BYTES;
    let precompute = rowwise && decoded.len() <= TERM_CACHE_MAX && payload <= TERM_CACHE_BYTES;
    if precompute {
        keep += decoded.len() as u64 * std::mem::size_of::<Option<Py<PyAny>>>() as u64;
    }
    if keep <= scratch.bytes() {
        scratch.release_to(keep)?;
    } else {
        scratch.grow_to(keep)?;
    }
    let mut large = Vec::with_capacity(count);
    if count > 0 {
        for at in 0..decoded.len() {
            if let Some(t) = large_term(at) {
                large.push((at, budget.copy_detached(t)?));
            }
        }
    }
    st.batch = Some(Arc::new(SolBatch {
        objects: Default::default(),
        precompute,
        rows,
        width,
        ids,
        index,
        decoded,
        large,
        rowwise,
        _scratch: scratch,
    }));
    st.row = end;
    Ok(())
}

/// The terms of one solution: decoded terms, converted on each read, or the cells of a
/// row of `QuerySolutions`, whose Python objects may be shared with other rows.
enum Values {
    Terms(Vec<Option<Term>>),
    Objects {
        /// the object of each small cell, and `None` for an unbound or large one, at one
        /// pointer a cell
        cells: Box<[Option<Py<PyAny>>]>,
        /// the large cells, by column, made only for a row that has one
        large: Option<Box<[LargeSlot]>>,
    },
}

/// A cell of a row of `QuerySolutions` whose term is too large for the cache, converted
/// on its first read.
struct LargeSlot {
    column: usize,
    cell: Mutex<LargeCell>,
}

enum LargeCell {
    /// not read yet: a copy of the term that the rows of its batch share
    Term(DetachedTerm),
    /// read: its Python object, which replaced the copy
    Object(Py<PyAny>),
}

fn large_slot(large: &Option<Box<[LargeSlot]>>, column: usize) -> Option<&LargeSlot> {
    let large = large.as_deref()?;
    large
        .binary_search_by_key(&column, |slot| slot.column)
        .ok()
        .map(|i| &large[i])
}

impl LargeSlot {
    fn value<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        // the lock is not held while the object is made, which can run Python code
        let term = match &*self.cell.lock().unwrap() {
            LargeCell::Object(ob) => return Ok(ob.bind(py).clone()),
            LargeCell::Term(term) => term.clone(),
        };
        let ob = term_to_py(py, term.as_term())?;
        let replaced = {
            let mut c = self.cell.lock().unwrap();
            if let LargeCell::Object(first) = &*c {
                // another thread read the cell first: its object is the cell's
                return Ok(first.bind(py).clone());
            }
            std::mem::replace(&mut *c, LargeCell::Object(ob.clone().unbind()))
        };
        // the copy is released with the lock free
        drop(replaced);
        drop(term);
        Ok(ob)
    }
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

    pub(crate) fn cursor_terms(&self) -> sparkles::Result<&[Option<Term>]> {
        match &self.values {
            Values::Terms(values) => Ok(values),
            _ => Err(sparkles::Error::invalid("expected a cursor row")),
        }
    }

    fn width(&self) -> usize {
        match &self.values {
            Values::Terms(v) => v.len(),
            Values::Objects { cells, .. } => cells.len(),
        }
    }

    fn is_bound(&self, i: usize) -> bool {
        match &self.values {
            Values::Terms(v) => v[i].is_some(),
            Values::Objects { cells, large } => {
                cells[i].is_some() || large_slot(large, i).is_some()
            }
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
            Values::Objects { cells, large } => match &cells[i] {
                Some(ob) => Ok(Some(ob.bind(py).clone())),
                None => large_slot(large, i).map(|slot| slot.value(py)).transpose(),
            },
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
    // Keep both graph arrays on their original lease until the iterator drops.
    result: QueryResult,
    position: Mutex<usize>,
}

impl PyQueryTriples {
    pub fn new(result: QueryResult) -> PyQueryTriples {
        PyQueryTriples {
            result,
            position: Mutex::new(0),
        }
    }

    fn remaining_quads(
        &self,
        start: usize,
        format: Fmt,
    ) -> impl Iterator<Item = oxrdf::QuadRef<'_>> {
        let named = if format.supports_datasets() {
            self.result.quads()
        } else {
            &[]
        };
        self.result.triples()[start..]
            .iter()
            .map(|t| t.as_ref().in_graph(oxrdf::GraphNameRef::DefaultGraph))
            .chain(named.iter().map(Quad::as_ref))
    }

    fn write_remaining(
        &self,
        out: Output,
        format: Fmt,
        prefixes: BTreeMap<String, String>,
    ) -> sparkles::Result<Option<OwnedBytes>> {
        // A Python sink can call back into this iterator. Never block on a
        // concurrent operation or commit the position before a successful flush.
        let mut position = self
            .position
            .try_lock()
            .map_err(|_| sparkles::Error::invalid("triple iterator busy"))?;
        let budget = self.result.output_budget();
        let buf = write_query(out, &budget, &|| budget.check(), |w| {
            serialize_quads(w, format, prefixes, false, |emit| {
                self.remaining_quads(*position, format).try_for_each(emit)
            })
        })?;
        *position = self.result.triples().len();
        Ok(buf)
    }
}

#[pymethods]
impl PyQueryTriples {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        let next = {
            let mut position = self
                .position
                .try_lock()
                .map_err(|_| invalid(py, "triple iterator busy"))?;
            let next = self.result.triples().get(*position);
            *position += usize::from(next.is_some());
            next
        };
        next.map(|t| triple_to_py(py, t.clone())).transpose()
    }

    /// The quads in named graphs of a CONSTRUCT with Jena ARQ's `GRAPH` template blocks
    /// (the default graph's triples are the iteration).
    #[getter]
    fn quads<'py>(&self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyAny>>> {
        self.result
            .quads()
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
        let buf = py
            .detach(move || self.write_remaining(out, format, prefixes.unwrap_or_default()))
            .py(py)?;
        Ok(buf.map(|b| PyBytes::new(py, b.as_ref())))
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

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::io::Source;
    use sparkles::store::{Store, StoreOptions};

    fn store(turtle: String) -> Store {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                turtle.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        store
    }

    #[test]
    fn graph_rows_and_encoded_frames_release_their_query_credit_separately() {
        use sparkles::sparql::{QueryOptions, pool::QueryPool, query};
        for (template, named) in [("?s ?p ?o", false), ("GRAPH <urn:g> { ?s ?p ?o }", true)] {
            let pool = QueryPool::new(16 << 20);
            let store = store("<urn:s> <urn:p> 1 .".into());
            let result = query(
                store.snapshot(),
                &format!("CONSTRUCT {{ {template} }} WHERE {{ ?s ?p ?o }}"),
                &QueryOptions {
                    pool: Some(pool.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
            let graph = PyQueryTriples::new(result);
            assert_eq!(graph.result.triples().len(), usize::from(!named));
            assert_eq!(graph.result.quads().len(), usize::from(named));
            let before = graph.result.live_memory_bytes();
            let budget = graph.result.output_budget();
            let frame = graph
                .write_remaining(
                    Output::Bytes,
                    Fmt::Rdf(oxrdfio::RdfFormat::NQuads),
                    Default::default(),
                )
                .unwrap()
                .unwrap();
            assert!(graph.result.live_memory_bytes() >= before + frame.len() as u64);
            drop((budget, graph));
            assert!(pool.granted() > 0);
            let text = std::str::from_utf8(frame.as_ref()).unwrap();
            assert_eq!(text.contains("<urn:g>"), named);
            assert!(text.contains("<urn:s>"));
            drop(frame);
            assert_eq!(pool.granted(), 0);
        }
    }

    #[test]
    fn refused_native_frame_preserves_the_budget_error_and_rolls_back() {
        let store = Store::in_memory(StoreOptions::default());
        let result = sparkles::sparql::query(
            store.snapshot(),
            "SELECT * WHERE {}",
            &sparkles::sparql::QueryOptions {
                max_memory_bytes: Some(2 << 20),
                ..Default::default()
            },
        )
        .unwrap();
        let before = result.live_memory_bytes();
        let err = write_query(
            crate::io::Output::Bytes,
            &result.output_budget(),
            &|| Ok(()),
            |w| {
                for _ in 0..256 {
                    w.write_all(&[0; 8192])?;
                }
                Ok(0)
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, sparkles::Error::BudgetExceeded(b) if b.kind == sparkles::BudgetKind::Memory)
        );
        assert_eq!(result.live_memory_bytes(), before);
    }

    fn state(result: QueryResult) -> SolState {
        SolState {
            result: Some(result),
            row: 0,
            batch: None,
            next: 0,
            cache: Arc::new(TermCache(Mutex::new(CachedTerms::default()))),
        }
    }

    const LARGE: usize = 200_000;

    #[test]
    fn failed_graph_bytes_keep_the_suffix_for_a_tight_budget_file_retry() {
        const LIMIT: u64 = 8 << 20;
        let value = "x".repeat(LARGE);
        let store = store(format!(
            "<urn:a> <urn:p> \"{value}\" . <urn:b> <urn:p> \"{value}\" ."
        ));
        let result = sparkles::sparql::query(
            store.snapshot(),
            "CONSTRUCT { ?s ?p ?o . GRAPH <urn:g> { ?s ?p ?o } } WHERE { ?s ?p ?o }",
            &sparkles::sparql::QueryOptions {
                max_memory_bytes: Some(LIMIT),
                ..Default::default()
            },
        )
        .unwrap();
        let graph = PyQueryTriples::new(result);
        assert_eq!(graph.result.triples().len(), 2);
        assert_eq!(graph.result.quads().len(), 2);
        *graph.position.lock().unwrap() = 1;
        let budget = graph.result.output_budget();
        // Leave less room than a single object. A byte frame cannot fit,
        // but the same suffix can go directly to a file.
        let _held = budget
            .reserve(LIMIT - graph.result.live_memory_bytes() - (64 << 10))
            .unwrap();
        let before = graph.result.live_memory_bytes();
        let fmt = Fmt::Rdf(oxrdfio::RdfFormat::NQuads);
        let objects = std::iter::once(&graph.result.triples()[1].object)
            .chain(graph.result.quads().iter().map(|q| &q.object));
        for (q, source) in graph.remaining_quads(1, fmt).zip(objects) {
            let (oxrdf::TermRef::Literal(actual), Term::Literal(expected)) = (q.object, source)
            else {
                panic!("expected literal objects");
            };
            assert!(std::ptr::eq(actual.value(), expected.value()));
        }
        let error = graph
            .write_remaining(Output::Bytes, fmt, Default::default())
            .unwrap_err();
        assert!(
            matches!(error, sparkles::Error::BudgetExceeded(b) if b.kind == sparkles::BudgetKind::Memory)
        );
        assert_eq!(*graph.position.lock().unwrap(), 1);
        assert_eq!(graph.result.live_memory_bytes(), before);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("graph.nq");
        assert!(
            graph
                .write_remaining(Output::Path(path.clone()), fmt, Default::default())
                .unwrap()
                .is_none()
        );
        assert_eq!(*graph.position.lock().unwrap(), 2);
        let text = std::fs::read_to_string(path).unwrap();
        assert_eq!(text.lines().count(), 3);
        assert_eq!(text.matches("<urn:g>").count(), 2);
        assert_eq!(text.matches(&value).count(), 3);
        assert!(text.starts_with(&graph.result.triples()[1].subject.to_string()));
        assert_eq!(graph.result.live_memory_bytes(), before);
    }

    fn large_result() -> (std::sync::Weak<Snapshot>, QueryResult) {
        let store = store(format!(
            "<urn:a> <urn:p> \"{0}\" . <urn:b> <urn:p> \"{0}\" .",
            "x".repeat(LARGE)
        ));
        let snap = store.snapshot();
        let weak = Arc::downgrade(&snap);
        let result = sparkles::sparql::query(
            snap,
            "SELECT ?s ?o WHERE { ?s <urn:p> ?o } ORDER BY ?s",
            &Default::default(),
        )
        .unwrap();
        (weak, result)
    }

    /// A row kept with an unread large cell keeps its copy of the term and its charge,
    /// but not the query's context, so the snapshot and the store it read go once the
    /// result and the dataset do.
    #[test]
    fn an_unread_large_cell_keeps_no_snapshot() {
        let (snap, result) = large_result();
        let mut st = state(result);
        fill_solutions(&mut st, true).unwrap();
        let RowCells { batch, row } = st.pop().unwrap();
        let at = batch.index[&batch.ids[row * batch.width + 1]];
        let term = batch
            .large
            .iter()
            .find(|(i, _)| *i == at)
            .unwrap()
            .1
            .clone();
        assert_eq!(st.batch.as_ref().unwrap().large.len(), 1);
        // a solution drops the batch's decoded terms once its small cells are objects
        drop(batch);
        drop(st);
        assert!(
            snap.upgrade().is_none(),
            "the large cell keeps the snapshot"
        );
        assert!(matches!(term.as_term(), Term::Literal(l) if l.value().len() == LARGE));
    }

    /// A batch read whole for `sparkles.rdflib` reads its terms where they were decoded
    /// and copies none.
    #[test]
    fn a_batch_read_whole_copies_no_large_term() {
        let (_, result) = large_result();
        let mut st = state(result);
        fill_solutions(&mut st, false).unwrap();
        let rows = st.drain().unwrap();
        assert!(rows.batch.large.is_empty());
        assert_eq!(rows.len(), 2);
        assert!(matches!(rows.term(1, 1), Some(Term::Literal(l)) if l.value().len() == LARGE));
    }

    /// A page whose later rows repeat the ids of its first ones grows its distinct ids
    /// only for new ones.
    #[test]
    fn repeated_ids_do_not_grow_the_distinct_ids() {
        let turtle: String = (0..512)
            .map(|i| format!("<urn:s{i:03}> <urn:p> \"v{i}\" .\n"))
            .collect();
        let store = store(turtle);
        let result = sparkles::sparql::query(
            store.snapshot(),
            "SELECT ?o WHERE { VALUES ?k { 1 2 } ?s <urn:p> ?o } ORDER BY ?k ?s",
            &Default::default(),
        )
        .unwrap();
        let mut st = state(result);
        fill_solutions(&mut st, true).unwrap();
        let batch = st.batch.as_ref().unwrap();
        assert_eq!(batch.rows, 1024);
        assert_eq!(batch.index.len(), 512);
        // room for 512 ids, not the 1,024 a growth at the first repeat would admit
        assert!(batch.index.capacity() < 1024, "{}", batch.index.capacity());
    }
}
