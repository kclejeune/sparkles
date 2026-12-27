//! `sparkles.Dataset`: a persistent or in-memory dataset. Every call that reads or
//! writes the store runs without the GIL.

use crate::errors::{EngineResult, invalid, new_err};
use crate::io::{
    codec_from_py, format_from_py, format_of_output, output_from_py, source_from_py, write_checked,
};
use crate::results::{
    PyPatchStats, PyQuadIterator, PyQuerySolutions, PyQueryTriples, PyUpdateStats,
};
use crate::terms::{
    PyBlankNode, PyDefaultGraph, PyLiteral, PyNamedNode, PyQuad, PyTriple, PyVariable,
    graph_from_py, graph_to_py, iri_from_py, named_node_from_py, opt, quad_from_py,
    subject_from_py, term_from_py,
};
use crate::txn::{PyTransaction, WriterSlot};
use crate::{admin, interrupt};
use oxrdf::{GraphName, NamedNodeRef, NamedOrBlankNode, Quad, Term, TermRef};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyString};
use sparkles::embed::{IdGraph, IdPattern, term_id_in};
use sparkles::history::{At, HistoryOptions};
use sparkles::sparql::describe::{DescribeMode, DescribeOptions};
use sparkles::sparql::{QueryKind, QueryOptions, QueryResult};
use sparkles::store::{Snapshot, Store, StoreOptions};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

/// The longest batch that `Dataset.contains_all` answers on a dataset in memory without
/// giving up the GIL. Its lookups take a few tens of microseconds in all.
const CONTAINS_ALL_INLINE: usize = 256;

pub use sparkles::reasoning::INFERRED_GRAPH;

/// An RDF dataset: the default graph and named graphs, in memory or in a database
/// directory.
#[pyclass(frozen, module = "sparkles", name = "Dataset", weakref)]
pub struct PyDataset {
    inner: RwLock<Option<sparkles::Dataset>>,
    path: Option<String>,
    writer: WriterSlot,
    pub(crate) group: Option<crate::catalog::DatasetGroup>,
}

/// A quad pattern of this module's own terms, which borrows them from their Python
/// objects. `None` is a wildcard, as in the arguments.
struct NativePattern<'a> {
    subject: Option<TermRef<'a>>,
    predicate: Option<TermRef<'a>>,
    object: Option<TermRef<'a>>,
    /// `Some(None)` is the default graph
    graph: Option<Option<TermRef<'a>>>,
}

impl<'a> NativePattern<'a> {
    /// `None` when an argument is not a native term that its position takes.
    fn new(
        subject: Option<&'a Bound<'_, PyAny>>,
        predicate: Option<&'a Bound<'_, PyAny>>,
        object: Option<&'a Bound<'_, PyAny>>,
        graph: Option<&'a Bound<'_, PyAny>>,
    ) -> Option<Self> {
        fn given<'a, 'py>(ob: Option<&'a Bound<'py, PyAny>>) -> Option<&'a Bound<'py, PyAny>> {
            ob.filter(|o| !o.is_none())
        }
        fn iri<'a>(ob: &'a Bound<'_, PyAny>) -> Option<TermRef<'a>> {
            let n = ob.cast::<PyNamedNode>().ok()?;
            Some(n.get().inner.as_ref().into())
        }
        fn node<'a>(ob: &'a Bound<'_, PyAny>) -> Option<TermRef<'a>> {
            iri(ob).or_else(|| {
                let b = ob.cast::<PyBlankNode>().ok()?;
                Some(b.get().inner.as_ref().into())
            })
        }
        fn term<'a>(ob: &'a Bound<'_, PyAny>) -> Option<TermRef<'a>> {
            node(ob).or_else(|| {
                let l = ob.cast::<PyLiteral>().ok()?;
                Some(l.get().inner.as_ref().into())
            })
        }
        Some(NativePattern {
            subject: match given(subject) {
                Some(ob) => Some(node(ob)?),
                None => None,
            },
            predicate: match given(predicate) {
                Some(ob) => Some(iri(ob)?),
                None => None,
            },
            object: match given(object) {
                Some(ob) => Some(term(ob)?),
                None => None,
            },
            graph: match given(graph) {
                Some(ob) if ob.cast::<PyDefaultGraph>().is_ok() => Some(None),
                Some(ob) => Some(Some(node(ob)?)),
                None => None,
            },
        })
    }

    /// The IRIs of the pattern, in the order subject, predicate, object and graph.
    fn iris(&self) -> [Option<NamedNodeRef<'a>>; 4] {
        [
            self.subject,
            self.predicate,
            self.object,
            self.graph.flatten(),
        ]
        .map(|t| match t {
            Some(TermRef::NamedNode(n)) => Some(n),
            _ => None,
        })
    }

    /// The pattern in the ids of `snap`, or `None` when `snap` does not know a term.
    fn ids(&self, snap: &Snapshot) -> Option<IdPattern> {
        let id = |term: Option<TermRef<'_>>| match term {
            Some(term) => term_id_in(snap, term).map(Some),
            None => Some(None),
        };
        Some(IdPattern {
            graph: match self.graph {
                None => IdGraph::Any,
                Some(None) => IdGraph::Default,
                Some(Some(name)) => IdGraph::Named(term_id_in(snap, name)?),
            },
            subject: id(self.subject)?,
            predicate: id(self.predicate)?,
            object: id(self.object)?,
        })
    }
}

/// Arguments shared by the query methods of datasets and transactions.
#[derive(Default)]
pub struct QueryArgs<'py> {
    pub base_iri: Option<String>,
    pub prefixes: Option<BTreeMap<String, String>>,
    pub bindings: Option<Bound<'py, PyAny>>,
    pub default_graph: Option<Bound<'py, PyAny>>,
    pub named_graphs: Option<Bound<'py, PyAny>>,
    pub include_inferred: Option<bool>,
    pub inference: Option<Bound<'py, PyAny>>,
    pub timeout: Option<f64>,
    pub max_rows: Option<usize>,
    pub max_memory_bytes: Option<u64>,
    pub max_rows_produced: Option<u64>,
    pub cancel: Option<Bound<'py, PyAny>>,
    pub at: Option<Bound<'py, PyAny>>,
    /// DESCRIBE options over the dataset's setting: a mode, or a dict of options.
    pub describe: Option<Bound<'py, PyAny>>,
    /// How the query's aggregates treat errors: `"jena"`, `"sparkles"` or `"spec"`
    /// (`None`: the dataset's setting).
    pub aggregate_errors: Option<String>,
    /// Bypass the query result cache when `True`.
    pub no_cache: bool,
}

/// The DESCRIBE options of a query: `base` (the dataset's setting) with the `describe`
/// argument over it, which is a mode (`"cbd"`, `"scbd"`, `"outgoing"` or `"query:NAME"`) or a dict of
/// `mode`, `labels`, `reifiers`, `max_triples` and `max_depth` (`None` or `0`: no limit).
pub fn describe_options(
    base: DescribeOptions,
    ob: Option<&Bound<'_, PyAny>>,
) -> PyResult<DescribeOptions> {
    let Some(ob) = ob.filter(|o| !o.is_none()) else {
        return Ok(base);
    };
    let py = ob.py();
    let mut o = base;
    if let Ok(s) = ob.cast::<PyString>() {
        o.mode = DescribeMode::parse(s.to_str()?).py(py)?;
        return Ok(o);
    }
    let Ok(d) = ob.cast::<PyDict>() else {
        return Err(PyTypeError::new_err(
            "describe must be a mode (str) or a dict of DESCRIBE options",
        ));
    };
    for (k, v) in d.iter() {
        let k: String = k
            .extract()
            .map_err(|_| PyTypeError::new_err("DESCRIBE option names are str"))?;
        let key = match k.as_str() {
            "max_triples" => "maxTriples",
            "max_depth" => "maxDepth",
            other => other,
        };
        let value = if v.is_none() {
            "none".to_string()
        } else if let Ok(b) = v.cast::<pyo3::types::PyBool>() {
            b.is_true().to_string()
        } else if let Ok(n) = v.extract::<u64>() {
            n.to_string()
        } else if let Ok(s) = v.cast::<PyString>() {
            s.to_str()?.to_string()
        } else {
            return Err(PyTypeError::new_err(format!(
                "DESCRIBE option {k}: expected a str, bool, int or None"
            )));
        };
        o.set(key, &value).py(py)?;
    }
    Ok(o)
}

/// The engine's options for a query's arguments, and the state it reads (`None`: the
/// last commit). The options always carry a cancellation flag.
pub fn query_options(args: &QueryArgs<'_>) -> PyResult<(QueryOptions, Option<At>)> {
    build_options(args, true)
}

pub(crate) fn build_options(
    args: &QueryArgs<'_>,
    require_flag: bool,
) -> PyResult<(QueryOptions, Option<At>)> {
    let deadline = interrupt::parse_deadline(args.timeout)?;
    if args.max_rows == Some(0)
        || args.max_rows_produced == Some(0)
        || args.max_memory_bytes == Some(0)
    {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "query resource limits must be positive",
        ));
    }
    let mut opts = QueryOptions {
        deadline,
        base_iri: args.base_iri.clone(),
        prefixes: args
            .prefixes
            .clone()
            .unwrap_or_default()
            .into_iter()
            .collect(),
        cancel: (require_flag || args.cancel.is_some())
            .then(|| interrupt::flag(args.cancel.as_ref()))
            .transpose()?,
        cancellation: interrupt::additional(args.cancel.as_ref())?,
        no_cache: args.no_cache,
        ..Default::default()
    };
    sparkles::Budgets {
        timeout: None,
        max_rows: args.max_rows,
        max_memory_bytes: args.max_memory_bytes,
        max_rows_produced: args.max_rows_produced,
        max_spill_bytes: None,
    }
    .apply(&mut opts);
    if let Some(b) = &args.bindings {
        let items = b.call_method0("items")?;
        for item in items.try_iter()? {
            let item = item?;
            let (k, v): (Bound<'_, PyAny>, Bound<'_, PyAny>) = item.extract()?;
            let name = if let Ok(var) = k.cast::<PyVariable>() {
                var.get().name.clone()
            } else if let Ok(s) = k.cast::<PyString>() {
                s.to_str()?.trim_start_matches(['?', '$']).to_string()
            } else {
                return Err(PyTypeError::new_err("binding names are str or Variable"));
            };
            // a list or tuple of terms binds the variable to each of them, as one
            // VALUES block joined at the top of the WHERE clause
            if v.is_instance_of::<pyo3::types::PyList>()
                || v.is_instance_of::<pyo3::types::PyTuple>()
            {
                let terms = v
                    .try_iter()?
                    .map(|t| term_from_py(&t?))
                    .collect::<PyResult<Vec<_>>>()?;
                opts.list_bindings.push((name, terms));
            } else {
                opts.initial_bindings.push((name, term_from_py(&v)?));
            }
        }
    }
    let iris = |ob: &Option<Bound<'_, PyAny>>| -> PyResult<Vec<String>> {
        match ob {
            None => Ok(Vec::new()),
            Some(ob) => ob
                .try_iter()?
                .map(|g| Ok(iri_from_py(&g?)?.into_string()))
                .collect(),
        }
    };
    opts.default_graph_uris = iris(&args.default_graph)?;
    opts.named_graph_uris = iris(&args.named_graphs)?;
    opts.aggregate_errors = match &args.aggregate_errors {
        Some(m) => Some(m.parse().map_err(|e: sparkles::Error| {
            pyo3::exceptions::PyValueError::new_err(e.to_string())
        })?),
        None => None,
    };
    let at = args.at.as_ref().map(at_from_py).transpose()?;
    Ok((opts, at))
}

impl QueryArgs<'_> {
    pub fn overrides(&self) -> PyResult<crate::inference::Overrides> {
        self.inference
            .as_ref()
            .map(|o| admin::from_py(o, "inference options"))
            .transpose()
            .map(Option::unwrap_or_default)
    }
}

pub fn apply_defaults(
    py: Python<'_>,
    ds: &sparkles::Dataset,
    opts: &mut QueryOptions,
    args: &QueryArgs<'_>,
) -> PyResult<crate::inference::Effective> {
    let defaults = ds.query_options();
    apply_base(opts, &defaults, args)?;
    ds.select_describe_handler(opts);
    opts.views = defaults.views;
    args.overrides()?
        .apply(ds, args.include_inferred, opts)
        .py(py)
}

/// The options of the `describe` argument of one query, and its callable when it has one:
/// a callable alone, or the `handler` of a dict of options. A handler takes the place of
/// a mode, so a dict may not name both.
fn describe_request<'py>(
    base: DescribeOptions,
    ob: Option<&Bound<'py, PyAny>>,
) -> PyResult<(DescribeOptions, Option<Bound<'py, PyAny>>)> {
    let Some(ob) = ob.filter(|o| !o.is_none()) else {
        return Ok((base, None));
    };
    if let Ok(d) = ob.cast::<PyDict>() {
        let Some(handler) = d.get_item("handler")? else {
            return Ok((describe_options(base, Some(ob))?, None));
        };
        if !handler.is_callable() {
            return Err(PyTypeError::new_err(
                "DESCRIBE option handler: expected a callable",
            ));
        }
        if d.contains("mode")? {
            return Err(invalid(
                ob.py(),
                "DESCRIBE options take a mode or a handler, not both",
            ));
        }
        let rest = d.copy()?;
        rest.del_item("handler")?;
        return Ok((describe_options(base, Some(rest.as_any()))?, Some(handler)));
    }
    if ob.is_callable() {
        return Ok((base, Some(ob.clone())));
    }
    Ok((describe_options(base, Some(ob))?, None))
}

/// A transaction inherits the sampled defaults but has no committed view source.
pub fn apply_base(
    opts: &mut QueryOptions,
    defaults: &QueryOptions,
    args: &QueryArgs<'_>,
) -> PyResult<()> {
    opts.default_graph_extra
        .clone_from(&defaults.default_graph_extra);
    opts.rdfs = defaults.rdfs.clone();
    if opts.pool.is_none() && opts.grant.is_none() {
        opts.pool = defaults.pool.clone();
    }
    opts.algo_projections = defaults.algo_projections.clone();
    let (describe, callable) = describe_request(defaults.describe.clone(), args.describe.as_ref())?;
    opts.describe = describe;
    opts.describe_handler = None;
    if let Some(callable) = callable {
        let handler =
            crate::describe::handler(&callable, opts.prefixes.clone()).py(callable.py())?;
        opts.describe.mode = handler.mode();
        opts.describe_handler = Some(Arc::new(handler));
    }
    if opts.aggregate_errors.is_none() {
        opts.aggregate_errors = defaults.aggregate_errors;
    }
    opts.defaults_applied = true;
    Ok(())
}

/// A point in a dataset's history: a commit number, or `head`, `commit:N`,
/// `time:<RFC 3339>` or `snapshot:<name>`.
pub fn at_from_py(ob: &Bound<'_, PyAny>) -> PyResult<At> {
    if let Ok(n) = ob.extract::<u64>() {
        return Ok(At::Commit(n));
    }
    let s: String = ob
        .extract()
        .map_err(|_| PyTypeError::new_err("at must be an int or a str"))?;
    s.parse::<At>().py(ob.py())
}

/// A query's result as Python objects, after checking its form against `want`.
pub fn result_to_py<'py>(
    py: Python<'py>,
    r: QueryResult,
    want: Option<&[QueryKind]>,
) -> PyResult<Bound<'py, PyAny>> {
    if let Some(want) = want
        && !want.contains(&r.kind)
    {
        let name = |k: &QueryKind| format!("{k:?}").to_uppercase();
        let names: Vec<String> = want.iter().map(name).collect();
        return Err(invalid(
            py,
            format!(
                "not a {} query (it is a {} query)",
                names.join(" or "),
                name(&r.kind)
            ),
        ));
    }
    Ok(match r.kind {
        QueryKind::Select => PyQuerySolutions::new(r).into_pyobject(py)?.into_any(),
        QueryKind::Ask => pyo3::types::PyBool::new(py, r.boolean)
            .to_owned()
            .into_any(),
        QueryKind::Construct | QueryKind::Describe => {
            PyQueryTriples::new(r).into_pyobject(py)?.into_any()
        }
    })
}

/// A quad that `Dataset.extend` writes: a `Quad` or `Triple` object read where it is, or
/// a quad converted from another object.
enum WriteItem {
    Quad(Py<PyQuad>),
    Triple(Py<PyTriple>),
    Owned(Quad),
}

impl WriteItem {
    fn from_py(ob: Bound<'_, PyAny>) -> PyResult<WriteItem> {
        if let Ok(q) = ob.cast::<PyQuad>() {
            return Ok(WriteItem::Quad(q.clone().unbind()));
        }
        if let Ok(t) = ob.cast::<PyTriple>() {
            return Ok(WriteItem::Triple(t.clone().unbind()));
        }
        quad_from_py(&ob).map(WriteItem::Owned)
    }

    fn quad(&self) -> oxrdf::QuadRef<'_> {
        match self {
            WriteItem::Quad(q) => q.get().inner.as_ref(),
            WriteItem::Triple(t) => t
                .get()
                .inner
                .as_ref()
                .in_graph(oxrdf::GraphNameRef::DefaultGraph),
            WriteItem::Owned(q) => q.as_ref(),
        }
    }
}

impl PyDataset {
    pub(crate) fn from_dataset(ds: sparkles::Dataset, path: Option<String>) -> PyDataset {
        let writer = writer_slot(&ds);
        PyDataset {
            inner: RwLock::new(Some(ds)),
            path,
            writer,
            group: None,
        }
    }

    fn open_at(
        py: Python<'_>,
        path: PathBuf,
        union_default_graph: bool,
        group_commit: bool,
    ) -> PyResult<PyDataset> {
        let opts = StoreOptions {
            union_default_graph,
            group_commit,
            ..Default::default()
        };
        let shown = path.display().to_string();
        let ds = py
            .detach(|| sparkles::Dataset::open_with(&path, opts))
            .py(py)?;
        // the library installs the write-time validation the database sets up; when it
        // cannot be loaded, writes stay refused
        if let Some(e) = ds.guard_error() {
            let msg = format!(
                "{shown}: write-time validation could not be loaded, so writes are refused: {e}"
            );
            PyErr::warn(
                py,
                &py.get_type::<pyo3::exceptions::PyRuntimeWarning>(),
                &std::ffi::CString::new(msg).unwrap_or_default(),
                1,
            )?;
        }
        Ok(PyDataset::from_dataset(ds, Some(shown)))
    }

    fn in_memory(union_default_graph: bool) -> PyDataset {
        let opts = StoreOptions {
            union_default_graph,
            ..Default::default()
        };
        PyDataset::from_dataset(sparkles::Dataset::from_store(Store::in_memory(opts)), None)
    }

    /// The engine's handle (a cheap clone), or an error once closed.
    pub(crate) fn ds(&self, py: Python<'_>) -> PyResult<sparkles::Dataset> {
        self.inner
            .read()
            .unwrap()
            .clone()
            .ok_or_else(|| invalid(py, "the dataset is closed"))
    }

    /// The engine's handle of an open dataset in memory.
    fn memory_ds(&self) -> Option<sparkles::Dataset> {
        self.inner
            .read()
            .unwrap()
            .as_ref()
            .filter(|ds| ds.store().root().is_none())
            .cloned()
    }

    /// The handle for an operation that takes the writer lock, including captures.
    pub(crate) fn ds_for_write(&self, py: Python<'_>) -> PyResult<sparkles::Dataset> {
        let ds = self.ds(py)?;
        check_transaction(py, &ds)?;
        Ok(ds)
    }

    fn run_query<'py>(
        &self,
        py: Python<'py>,
        query: &str,
        args: QueryArgs<'py>,
        want: Option<&[QueryKind]>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        let (mut opts, at) = build_options(&args, false)?;
        apply_defaults(py, &ds, &mut opts, &args)?;
        // a query may run again (interrupt::run_again), with the cancellation flag of
        // each attempt unless the caller passed a token
        let token = one_attempt(&args, &opts);
        let query = query.to_string();
        let r = interrupt::run_again(py, token, move |flag| {
            let mut opts = opts.clone();
            opts.cancel = Some(flag);
            query_at(&ds, &query, &opts, at.as_ref())
        })?;
        result_to_py(py, r, want)
    }
}

/// The cancellation flag of a query that may run only once: the caller's token, or a new
/// flag when the query calls back into the application, which would see a second attempt.
/// `None` lets [`interrupt::run_again`] repeat it.
pub(crate) fn one_attempt(args: &QueryArgs<'_>, opts: &QueryOptions) -> Option<Arc<AtomicBool>> {
    let token = args.cancel.as_ref().is_some_and(|t| !t.is_none());
    (token || opts.describe_handler.is_some()).then(|| opts.cancel.clone().unwrap_or_default())
}

/// Resolve the same selector with this attempt's cancellation and deadline
/// for both text and prepared reads.
pub(crate) fn query_snapshot(
    ds: &sparkles::Dataset,
    at: Option<&At>,
    opts: &QueryOptions,
) -> sparkles::Result<Arc<sparkles::store::Snapshot>> {
    let Some(at) = at else {
        return Ok(ds.snapshot());
    };
    let history = HistoryOptions {
        cancel: opts.cancel.clone(),
        deadline: opts.deadline,
    };
    Ok(ds.store().snapshot_at(at, &history)?.0)
}

/// Run a query on the last commit, or on the state `at` names.
fn query_at(
    ds: &sparkles::Dataset,
    query: &str,
    opts: &QueryOptions,
    at: Option<&At>,
) -> sparkles::Result<QueryResult> {
    match at {
        None => ds.query_with(query, opts),
        Some(_) => sparkles::sparql::query(query_snapshot(ds, at, opts)?, query, opts),
    }
}

/// The arguments of a query method.
#[allow(clippy::too_many_arguments)]
pub fn query_args<'py>(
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
    at: Option<Bound<'py, PyAny>>,
    describe: Option<Bound<'py, PyAny>>,
    aggregate_errors: Option<String>,
    no_cache: bool,
) -> QueryArgs<'py> {
    QueryArgs {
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
        at,
        describe,
        aggregate_errors,
        no_cache,
    }
}

#[pymethods]
impl PyDataset {
    /// `Dataset()` is in memory; `Dataset(path)` opens or creates a database directory.
    #[new]
    #[pyo3(signature = (path = None, *, union_default_graph = false, group_commit = true))]
    fn new(
        py: Python<'_>,
        path: Option<PathBuf>,
        union_default_graph: bool,
        group_commit: bool,
    ) -> PyResult<Self> {
        match path {
            Some(p) => PyDataset::open_at(py, p, union_default_graph, group_commit),
            None => Ok(PyDataset::in_memory(union_default_graph)),
        }
    }

    /// A new, empty in-memory dataset.
    #[staticmethod]
    #[pyo3(signature = (*, union_default_graph = false))]
    fn memory(union_default_graph: bool) -> Self {
        PyDataset::in_memory(union_default_graph)
    }

    /// Open (or create) a database directory; it stays locked while open.
    #[staticmethod]
    #[pyo3(signature = (path, *, union_default_graph = false, group_commit = true))]
    fn open(
        py: Python<'_>,
        path: PathBuf,
        union_default_graph: bool,
        group_commit: bool,
    ) -> PyResult<Self> {
        PyDataset::open_at(py, path, union_default_graph, group_commit)
    }

    /// The database directory, or `None` in memory.
    #[getter]
    fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// Release this handle. The directory lock goes once the iterators and transactions
    /// still using the dataset are gone.
    pub(crate) fn close(&self, py: Python<'_>) {
        let ds = self.inner.write().unwrap().take();
        py.detach(|| drop(ds));
    }

    #[getter]
    fn closed(&self) -> bool {
        self.inner.read().unwrap().is_none()
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&self, py: Python<'_>, _args: &Bound<'_, pyo3::types::PyTuple>) -> bool {
        self.close(py);
        false
    }

    fn __repr__(&self) -> String {
        match (&self.path, self.closed()) {
            (_, true) => "<Dataset (closed)>".into(),
            (Some(p), false) => format!("<Dataset path={p:?}>"),
            (None, false) => "<Dataset in memory>".into(),
        }
    }

    // ---------------------------------------------------------------- loading ----

    /// Load RDF from `input` (str, bytes or a binary file object) or the file at
    /// `path`; returns the number of new quads.
    #[pyo3(signature = (input = None, format = None, *, path = None, base_iri = None, to_graph = None, compression = None, lenient = false, mapping = None, template = None, key = None, lookup = false, parse_mode = "auto", auto_buffer_bytes = None, cancel = None, progress = None, timeout = None))]
    #[allow(clippy::too_many_arguments)]
    fn load(
        &self,
        py: Python<'_>,
        input: Option<&Bound<'_, PyAny>>,
        format: Option<&Bound<'_, PyAny>>,
        path: Option<PathBuf>,
        base_iri: Option<String>,
        to_graph: Option<&Bound<'_, PyAny>>,
        compression: Option<&str>,
        lenient: bool,
        mapping: Option<PathBuf>,
        template: Option<PathBuf>,
        key: Option<String>,
        lookup: bool,
        parse_mode: &str,
        auto_buffer_bytes: Option<usize>,
        cancel: Option<&Bound<'_, PyAny>>,
        progress: Option<&Bound<'_, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<u64> {
        let mode: sparkles::io::ParseMode = parse_mode
            .parse::<sparkles::io::ParseMode>()
            .map_err(sparkles::Error::from)
            .py(py)?;
        let graph = opt(to_graph, iri_from_py)?;
        let table = crate::io::table_kind(format, path.as_deref())?;
        if let Some(kind) = table {
            let ds = self.ds_for_write(py)?;
            let args = crate::io::TableArgs {
                kind,
                mapping,
                template,
                lookup: lookup.then(|| ds.clone()),
                key,
                base: base_iri,
                compression: codec_from_py(py, compression)?,
            };
            let is_stream = match input.filter(|i| !i.is_none()) {
                Some(i) if path.is_none() => crate::io::is_file_object(i)?,
                _ => false,
            };
            let _writing = is_stream.then(|| StreamWrite::begin(&ds));
            return crate::io::load_table(
                py,
                input,
                path.as_deref(),
                &args,
                graph,
                cancel,
                progress,
                timeout,
                move |mut src, ctl, write_extra, hook| {
                    src.parse_mode = mode;
                    src.auto_buffer_bytes = auto_buffer_bytes;
                    let o = sparkles::guard::WriteOptions {
                        cancel: Some(ctl.cancel.flag()),
                        cancellation: write_extra,
                        deadline: ctl.deadline,
                        before_publish: hook,
                        ..Default::default()
                    };
                    o.check()?;
                    let r = ds
                        .store()
                        .load_with(&[src], sparkles::commit::CommitKind::Load, &o)?;
                    Ok(if r.committed { r.commit.inserted } else { 0 })
                },
            );
        }
        if mapping.is_some() || template.is_some() || key.is_some() || lookup {
            return Err(pyo3::exceptions::PyValueError::new_err(
                "mapping, template, key and lookup apply to CSV and TSV input",
            ));
        }
        let file_object = match input.filter(|i| !i.is_none()) {
            Some(i) if path.is_none() && crate::io::is_file_object(i)? => Some(i.clone().unbind()),
            _ => None,
        };
        let mut src = source_from_py(
            py,
            input,
            format,
            path,
            base_iri,
            graph,
            compression,
            lenient,
        )?;
        src.parse_mode = mode;
        src.auto_buffer_bytes = auto_buffer_bytes;
        let ds = self.ds_for_write(py)?;
        let flag = interrupt::flag(cancel)?;
        let extra = interrupt::additional(cancel)?;
        let deadline = interrupt::parse_deadline(timeout)?;
        let signals = file_object.map(|obj| {
            let signals = interrupt::StreamSignals::new_with(flag.clone(), extra.clone(), deadline);
            src.data = sparkles::io::SourceData::reader(
                crate::io::PyFileReader::new(obj).with_signals(signals.clone()),
            );
            signals
        });
        let hook = signals.as_ref().map(interrupt::StreamSignals::publish_hook);
        let _writing = signals.as_ref().map(|_| StreamWrite::begin(&ds));
        let write_extra = extra.clone();
        interrupt::controlled_write_stream(
            py,
            flag,
            extra,
            signals,
            progress,
            deadline,
            move |ctl| {
                ctl.progress.report(0.0, "loading data");
                ctl.check()?;
                let o = sparkles::guard::WriteOptions {
                    cancel: Some(ctl.cancel.flag()),
                    cancellation: write_extra,
                    deadline: ctl.deadline,
                    before_publish: hook,
                    ..Default::default()
                };
                let r = ds
                    .store()
                    .load_with(&[src], sparkles::commit::CommitKind::Load, &o)?;
                ctl.progress.report(1.0, "loaded data");
                Ok(if r.committed { r.commit.inserted } else { 0 })
            },
        )
    }

    /// Load many files in one commit (the parallel bulk path); returns the new quads.
    #[pyo3(signature = (paths, *, to_graph = None, parse_mode = "auto", auto_buffer_bytes = None, cancel = None, progress = None, timeout = None))]
    #[allow(clippy::too_many_arguments)]
    fn load_files(
        &self,
        py: Python<'_>,
        paths: Vec<PathBuf>,
        to_graph: Option<&Bound<'_, PyAny>>,
        parse_mode: &str,
        auto_buffer_bytes: Option<usize>,
        cancel: Option<&Bound<'_, PyAny>>,
        progress: Option<&Bound<'_, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<u64> {
        let mode: sparkles::io::ParseMode = parse_mode
            .parse::<sparkles::io::ParseMode>()
            .map_err(sparkles::Error::from)
            .py(py)?;
        let graph = opt(to_graph, iri_from_py)?;
        let sources = paths
            .iter()
            .map(|p| {
                source_from_py(
                    py,
                    None,
                    None,
                    Some(p.clone()),
                    None,
                    graph.clone(),
                    None,
                    false,
                )
                .map(|mut source| {
                    source.parse_mode = mode;
                    source.auto_buffer_bytes = auto_buffer_bytes;
                    source
                })
            })
            .collect::<PyResult<Vec<_>>>()?;
        let ds = self.ds_for_write(py)?;
        let write_extra = interrupt::additional(cancel)?;
        interrupt::controlled_write(py, cancel, progress, timeout, move |ctl| {
            ctl.progress.report(0.0, "loading files");
            ctl.check()?;
            let o = sparkles::guard::WriteOptions {
                cancel: Some(ctl.cancel.flag()),
                cancellation: write_extra,
                deadline: ctl.deadline,
                ..Default::default()
            };
            let r = ds
                .store()
                .load_with(&sources, sparkles::commit::CommitKind::Load, &o)?;
            ctl.progress.report(1.0, "loaded files");
            Ok(if r.committed { r.commit.inserted } else { 0 })
        })
    }

    // ----------------------------------------------------------------- SPARQL ----

    /// Run a SPARQL query: `QuerySolutions` for SELECT, `bool` for ASK, `QueryTriples`
    /// for CONSTRUCT and DESCRIBE.
    #[pyo3(signature = (query, *, base_iri = None, prefixes = None, bindings = None, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, no_cache = false))]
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
        at: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
        no_cache: bool,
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
            at,
            describe,
            aggregate_errors,
            no_cache,
        );
        self.run_query(py, query, args, None)
    }

    /// Run a SELECT query.
    #[pyo3(signature = (query, *, base_iri = None, prefixes = None, bindings = None, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, no_cache = false))]
    #[allow(clippy::too_many_arguments)]
    fn select<'py>(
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
        at: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
        no_cache: bool,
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
            at,
            describe,
            aggregate_errors,
            no_cache,
        );
        self.run_query(py, query, args, Some(&[QueryKind::Select]))
    }

    /// Open a fallible SELECT iterator over bounded engine batches.
    #[pyo3(signature = (query, *, base_iri = None, prefixes = None, bindings = None, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, no_cache = false, batch_rows = 4096, batch_bytes = 1048576, allow_materialization = true))]
    #[allow(clippy::too_many_arguments)]
    fn select_cursor<'py>(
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
        at: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
        no_cache: bool,
        batch_rows: usize,
        batch_bytes: usize,
        allow_materialization: bool,
    ) -> PyResult<crate::query_cursor::PyQueryCursor> {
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
            at,
            describe,
            aggregate_errors,
            no_cache,
        );
        let ds = self.ds_for_write(py)?;
        let (mut opts, at) = query_options(&args)?;
        apply_defaults(py, &ds, &mut opts, &args)?;
        let cancel = opts.cancel.clone().unwrap_or_default();
        opts.cancel = Some(cancel.clone());
        let query = query.to_string();
        let cursor_opts = sparkles_binding_support::prepared::cursor_options(
            batch_rows,
            batch_bytes,
            allow_materialization,
        );
        let cursor = interrupt::run_read(py, &cancel, move || {
            let snapshot = query_snapshot(&ds, at.as_ref(), &opts)?;
            sparkles::sparql::select_cursor(snapshot, &query, &opts, &cursor_opts)
        })?;
        crate::query_cursor::PyQueryCursor::new(cursor, cancel, batch_bytes).py(py)
    }

    /// Open a fallible CONSTRUCT / DESCRIBE iterator over bounded engine batches.
    #[pyo3(signature = (query, *, base_iri = None, prefixes = None, bindings = None, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, no_cache = false, batch_rows = 4096, batch_bytes = 1048576, allow_materialization = true))]
    #[allow(clippy::too_many_arguments)]
    fn graph_cursor<'py>(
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
        at: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
        no_cache: bool,
        batch_rows: usize,
        batch_bytes: usize,
        allow_materialization: bool,
    ) -> PyResult<crate::query_cursor::PyGraphCursor> {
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
            at,
            describe,
            aggregate_errors,
            no_cache,
        );
        let ds = self.ds_for_write(py)?;
        let (mut opts, at) = query_options(&args)?;
        apply_defaults(py, &ds, &mut opts, &args)?;
        let cancel = opts.cancel.clone().unwrap_or_default();
        opts.cancel = Some(cancel.clone());
        let query = query.to_string();
        let cursor_opts = sparkles_binding_support::prepared::cursor_options(
            batch_rows,
            batch_bytes,
            allow_materialization,
        );
        let cursor = interrupt::run_read(py, &cancel, move || {
            let snapshot = query_snapshot(&ds, at.as_ref(), &opts)?;
            sparkles::sparql::graph_cursor(snapshot, &query, &opts, &cursor_opts)
        })?;
        crate::query_cursor::PyGraphCursor::new(cursor, cancel, batch_bytes).py(py)
    }

    /// Run an ASK query.
    #[pyo3(signature = (query, *, base_iri = None, prefixes = None, bindings = None, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, no_cache = false))]
    #[allow(clippy::too_many_arguments)]
    fn ask<'py>(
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
        at: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
        no_cache: bool,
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
            at,
            describe,
            aggregate_errors,
            no_cache,
        );
        self.run_query(py, query, args, Some(&[QueryKind::Ask]))
    }

    /// Run a CONSTRUCT or DESCRIBE query.
    #[pyo3(signature = (query, *, base_iri = None, prefixes = None, bindings = None, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, no_cache = false))]
    #[allow(clippy::too_many_arguments)]
    fn construct<'py>(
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
        at: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
        no_cache: bool,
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
            at,
            describe,
            aggregate_errors,
            no_cache,
        );
        self.run_query(
            py,
            query,
            args,
            Some(&[QueryKind::Construct, QueryKind::Describe]),
        )
    }

    /// Run a SPARQL Update request in one transaction.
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
        let ds = self.ds_for_write(py)?;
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
        let update = update.to_string();
        let s = interrupt::run(py, &flag, move || ds.update_with(&update, &opts))?;
        Ok(PyUpdateStats::from(s))
    }

    /// Apply an RDF Patch, in the text form or (`binary`) the RDF Thrift form, as one
    /// commit of kind `patch`. `data` is the patch as `str` or `bytes`. A `TA` row
    /// aborts the patch and nothing is applied.
    #[pyo3(signature = (data, binary = false, *, message = None, cancel = None, timeout = None))]
    fn apply_patch(
        &self,
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        binary: bool,
        message: Option<String>,
        cancel: Option<&Bound<'_, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<PyPatchStats> {
        let deadline = interrupt::parse_deadline(timeout)?;
        let cancellation = interrupt::additional(cancel)?;
        let flag = interrupt::flag(cancel)?;
        let bytes: Vec<u8> = if let Ok(s) = data.cast::<PyString>() {
            s.to_str()?.as_bytes().to_vec()
        } else if let Ok(b) = data.cast::<PyBytes>() {
            b.as_bytes().to_vec()
        } else {
            return Err(PyTypeError::new_err("data must be str or bytes"));
        };
        let message = match message {
            Some(m) => sparkles::annotations::validate_user_message(&m).py(py)?,
            None => None,
        };
        let ds = self.ds_for_write(py)?;
        let o = py
            .detach(move || {
                ds.store().apply_patch(
                    &bytes[..],
                    &sparkles::store::PatchOptions {
                        binary,
                        write: sparkles::guard::WriteOptions {
                            message,
                            deadline,
                            cancel: Some(flag),
                            cancellation,
                            ..Default::default()
                        },
                    },
                )
            })
            .py(py)?;
        Ok(PyPatchStats::from(o))
    }

    // ------------------------------------------------------------------ quads ----

    /// Add a quad (or a triple, to the default graph); true if it was new.
    fn add(&self, py: Python<'_>, quad: &Bound<'_, PyAny>) -> PyResult<bool> {
        let q = quad_from_py(quad)?;
        let ds = self.ds_for_write(py)?;
        py.detach(|| ds.transaction(|tx| tx.insert_linked(q.as_ref())))
            .py(py)
    }

    /// Apply inserts and removals in order in one commit. `ops` holds
    /// `(insert, quad)` pairs. Returns the number of quads inserted and removed, and the
    /// stored label of each blank node label that an insert gave a new node.
    /// `sparkles.rdflib` writes through this.
    fn _apply(
        &self,
        py: Python<'_>,
        ops: &Bound<'_, PyAny>,
    ) -> PyResult<(u64, u64, BTreeMap<String, String>)> {
        let ops = crate::txn::ops_from_py(ops)?;
        let ds = self.ds_for_write(py)?;
        py.detach(|| ds.transaction(|tx| crate::txn::apply_ops(tx, &ops)))
            .py(py)
    }

    /// The quads of a pattern over every graph, with the quads of one triple next to
    /// each other (for `sparkles.rdflib`).
    #[pyo3(signature = (subject = None, predicate = None, object = None))]
    fn _quads_by_triple(
        &self,
        py: Python<'_>,
        subject: Option<&Bound<'_, PyAny>>,
        predicate: Option<&Bound<'_, PyAny>>,
        object: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<PyQuadIterator> {
        let s: Option<NamedOrBlankNode> = opt(subject, subject_from_py)?;
        let p = opt(predicate, named_node_from_py)?;
        let o: Option<Term> = opt(object, term_from_py)?;
        let ds = self.ds(py)?;
        let it = py.detach(|| ds.quads_by_triple(s.as_ref(), p.as_ref(), o.as_ref()));
        Ok(PyQuadIterator::from_scan(it))
    }

    /// Remove a quad; true if it was present.
    fn remove(&self, py: Python<'_>, quad: &Bound<'_, PyAny>) -> PyResult<bool> {
        let q = quad_from_py(quad)?;
        let ds = self.ds_for_write(py)?;
        py.detach(|| ds.remove(q.as_ref())).py(py)
    }

    /// Add quads in one commit (triples go to the default graph); returns how many were
    /// new.
    #[pyo3(signature = (quads, *, cancel = None, timeout = None))]
    fn extend(
        &self,
        py: Python<'_>,
        quads: &Bound<'_, PyAny>,
        cancel: Option<&Bound<'_, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<u64> {
        let flag = interrupt::flag(cancel)?;
        let extra = interrupt::additional(cancel)?;
        let deadline = interrupt::parse_deadline(timeout)?;
        let check_controls = || -> PyResult<()> {
            if flag.load(std::sync::atomic::Ordering::Relaxed)
                || extra.as_ref().is_some_and(|e| e.check().is_err())
            {
                return Err(sparkles::Error::Cancelled).py(py);
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(sparkles::Error::Timeout).py(py);
            }
            Ok(())
        };
        // A `Quad` or `Triple` is read where it is, and anything else is converted
        // first. The references are released on this thread, with the GIL held.
        let mut items = Vec::new();
        for (idx, item) in quads.try_iter()?.enumerate() {
            if idx % 64 == 0 {
                check_controls()?;
            }
            items.push(WriteItem::from_py(item?)?);
        }
        check_controls()?;
        let ds = self.ds_for_write(py)?;
        if cancel.is_none() && timeout.is_none() {
            return py
                .detach(|| {
                    ds.transaction(|tx| {
                        items
                            .iter()
                            .try_fold(0, |n, q| Ok(n + tx.insert_linked(q.quad())? as u64))
                    })
                })
                .py(py);
        }
        // The request shares the items, and this thread keeps them until the request has
        // ended, however it ends: `controlled_write_with_deadline` returns only after the
        // request has run or been dropped, so this thread, holding the GIL, releases the
        // last reference even on an error, a timeout or a panic.
        let items = Arc::new(items);
        let shared = items.clone();
        let write_extra = extra.clone();
        let inserted = interrupt::controlled_write_with_deadline(
            py,
            flag,
            extra,
            None,
            deadline,
            move |ctl| {
                let opts = sparkles::guard::WriteOptions {
                    cancel: Some(ctl.cancel.flag()),
                    cancellation: write_extra.clone(),
                    deadline: ctl.deadline,
                    ..Default::default()
                };
                let (inserted, _) = ds.transaction_receipt_with(opts, |tx| {
                    let mut n = 0u64;
                    for (idx, q) in shared.iter().enumerate() {
                        if idx % 64 == 0 {
                            ctl.check()?;
                            if let Some(extra) = &write_extra {
                                extra.check()?;
                            }
                        }
                        n += tx.insert_linked(q.quad())? as u64;
                    }
                    ctl.check()?;
                    if let Some(extra) = &write_extra {
                        extra.check()?;
                    }
                    Ok(n)
                })?;
                Ok(inserted)
            },
        );
        drop(items);
        inserted
    }

    /// The quads matching a pattern; `None` matches anything, and `graph_name=None`
    /// matches every graph.
    #[pyo3(signature = (subject = None, predicate = None, object = None, graph_name = None))]
    fn quads_for_pattern(
        &self,
        py: Python<'_>,
        subject: Option<&Bound<'_, PyAny>>,
        predicate: Option<&Bound<'_, PyAny>>,
        object: Option<&Bound<'_, PyAny>>,
        graph_name: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<PyQuadIterator> {
        // Native terms are looked up where they lie, on a dataset in memory. Any other
        // argument, one of the wrong type included, goes through the conversions below.
        if let Some(ds) = self.memory_ds()
            && let Some(pattern) = NativePattern::new(subject, predicate, object, graph_name)
        {
            let snap = ds.store().snapshot();
            let ids = pattern.ids(&snap);
            return Ok(PyQuadIterator::from_memory_scan(
                sparkles::embed::quads_by_known_ids(snap, ids.as_ref(), pattern.iris()),
            ));
        }
        let s: Option<NamedOrBlankNode> = opt(subject, subject_from_py)?;
        let p = opt(predicate, named_node_from_py)?;
        let o: Option<Term> = opt(object, term_from_py)?;
        let g: Option<GraphName> = opt(graph_name, graph_from_py)?;
        let ds = self.ds(py)?;
        let scan = || {
            ds.quads(
                g.as_ref().map(GraphName::as_ref),
                s.as_ref(),
                p.as_ref(),
                o.as_ref(),
            )
        };
        // In memory, planning the scan and reading its first few quads take less time
        // than giving up the GIL and taking it back, so they run with the GIL held.
        if ds.store().root().is_none() {
            return Ok(PyQuadIterator::from_memory_scan(scan()));
        }
        Ok(PyQuadIterator::from_scan(py.detach(scan)))
    }

    #[pyo3(signature = (subject, predicate, object, graph_name))]
    fn _quad_batches(
        &self,
        py: Python<'_>,
        subject: Option<&Bound<'_, PyAny>>,
        predicate: Option<&Bound<'_, PyAny>>,
        object: Option<&Bound<'_, PyAny>>,
        graph_name: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<crate::batches::Batches> {
        let s = opt(subject, subject_from_py)?;
        let p = opt(predicate, named_node_from_py)?;
        let o = opt(object, term_from_py)?;
        let g = opt(graph_name, graph_from_py)?;
        let ds = self.ds(py)?;
        Ok(crate::batches::Batches::scan(py.detach(|| {
            ds.quads(
                g.as_ref().map(GraphName::as_ref),
                s.as_ref(),
                p.as_ref(),
                o.as_ref(),
            )
        })))
    }

    fn _probe_batches(
        &self,
        py: Python<'_>,
        items: &Bound<'_, PyAny>,
    ) -> PyResult<crate::batches::Batches> {
        let ds = self.ds(py)?;
        let snapshot = py.detach(|| ds.store().snapshot());
        Ok(crate::batches::Batches::probes(
            snapshot,
            items.try_iter()?.unbind(),
        ))
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<PyQuadIterator> {
        self.quads_for_pattern(py, None, None, None, None)
    }

    fn __contains__(&self, py: Python<'_>, quad: &Bound<'_, PyAny>) -> PyResult<bool> {
        // A `Quad` is read where it is. Anything else is converted first, which raises
        // for a wrong type before the dataset's state is looked at.
        let borrowed = quad.cast::<PyQuad>().ok();
        let owned = match borrowed {
            Some(_) => None,
            None => Some(quad_from_py(quad)?),
        };
        let ds = self.ds(py)?;
        // a lookup in memory takes less time than giving up the GIL and taking it back
        if ds.store().root().is_none() {
            return match (&borrowed, &owned) {
                (Some(q), _) => ds.contains(q.get().inner.as_ref()),
                (None, Some(q)) => ds.contains(q.as_ref()),
                (None, None) => unreachable!("a quad is borrowed or converted"),
            }
            .py(py);
        }
        let q = match owned {
            Some(q) => q,
            None => quad_from_py(quad)?,
        };
        py.detach(|| ds.contains(q.as_ref())).py(py)
    }

    /// Whether each quad is in the dataset, in the order given. Every answer is read
    /// from one snapshot, and the call enters the engine once for the whole batch.
    fn contains_all(&self, py: Python<'_>, quads: &Bound<'_, PyAny>) -> PyResult<Vec<bool>> {
        // A `Quad` is read where it is, and anything else is converted first.
        enum Probe {
            Borrowed(Py<PyQuad>),
            Owned(Quad),
        }
        impl Probe {
            fn quad(&self) -> oxrdf::QuadRef<'_> {
                match self {
                    Probe::Borrowed(q) => q.get().inner.as_ref(),
                    Probe::Owned(q) => q.as_ref(),
                }
            }
        }
        let probes = quads
            .try_iter()?
            .map(|q| {
                let q = q?;
                Ok(match q.cast::<PyQuad>() {
                    Ok(q) => Probe::Borrowed(q.clone().unbind()),
                    Err(_) => Probe::Owned(quad_from_py(&q)?),
                })
            })
            .collect::<PyResult<Vec<Probe>>>()?;
        let ds = self.ds(py)?;
        let answer = || ds.contains_all(probes.iter().map(Probe::quad));
        // A few lookups in memory take less time than giving up the GIL and taking it
        // back. A longer batch gives it up, so that other threads run meanwhile. The
        // probes are dropped after the answer, with the GIL held.
        if probes.len() <= CONTAINS_ALL_INLINE && ds.store().root().is_none() {
            return answer().py(py);
        }
        py.detach(answer).py(py)
    }

    /// The number of quads.
    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        let ds = self.ds(py)?;
        Ok(py.detach(|| ds.len()) as usize)
    }

    /// The names of the non-empty named graphs.
    fn named_graphs<'py>(&self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyAny>>> {
        let ds = self.ds(py)?;
        let names = py.detach(|| ds.graph_names()).py(py)?;
        names
            .into_iter()
            .map(|n| graph_to_py(py, &n.into()))
            .collect()
    }

    /// Remove every triple of a graph; returns how many were removed.
    fn clear_graph(&self, py: Python<'_>, graph_name: &Bound<'_, PyAny>) -> PyResult<u64> {
        let g = graph_from_py(graph_name)?;
        let ds = self.ds_for_write(py)?;
        py.detach(|| match &g {
            GraphName::DefaultGraph => ds.default_graph().clear(),
            GraphName::NamedNode(n) => ds.named_graph(n.as_str())?.clear(),
            GraphName::BlankNode(_) => {
                Err(sparkles::Error::unsupported("clearing a blank-node graph"))
            }
        })
        .py(py)
    }

    /// Remove every quad.
    fn clear(&self, py: Python<'_>) -> PyResult<()> {
        let ds = self.ds_for_write(py)?;
        py.detach(|| ds.update("CLEAR ALL")).py(py).map(|_| ())
    }

    /// Begin a write transaction (a context manager).
    fn transaction(&self, py: Python<'_>) -> PyResult<PyTransaction> {
        let ds = self.ds_for_write(py)?;
        PyTransaction::begin(py, ds, self.writer.clone())
    }

    /// Internal async admission path using existing controlled transaction semantics.
    #[pyo3(signature = (cancel, *, timeout = None))]
    fn _transaction(
        &self,
        py: Python<'_>,
        cancel: Bound<'_, PyAny>,
        timeout: Option<f64>,
    ) -> PyResult<PyTransaction> {
        let ds = self.ds_for_write(py)?;
        let deadline = timeout
            .map(|seconds| {
                let duration = std::time::Duration::try_from_secs_f64(seconds).map_err(|_| {
                    crate::errors::invalid(py, "timeout must be finite and nonnegative")
                })?;
                std::time::Instant::now()
                    .checked_add(duration)
                    .ok_or_else(|| crate::errors::invalid(py, "timeout is too large"))
            })
            .transpose()?;
        let options = sparkles::guard::WriteOptions {
            cancel: Some(interrupt::flag(Some(&cancel))?),
            cancellation: interrupt::additional(Some(&cancel))?,
            deadline,
            ..Default::default()
        };
        PyTransaction::begin_with(py, ds, self.writer.clone(), options)
    }

    // ----------------------------------------------------------- output, admin ----

    /// Serialize the dataset (a quad format: every graph; a triple format: the default
    /// graph or `from_graph`). Returns bytes when `output` is `None`.
    /// Paths are replaced only after close. A stream may contain partial output on
    /// failure. The encoded bytes returned in memory default to a 64 MiB limit.
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (output = None, format = None, *, from_graph = None, compression = None, cancel = None, timeout = None, max_bytes = None))]
    fn dump<'py>(
        &self,
        py: Python<'py>,
        output: Option<&Bound<'py, PyAny>>,
        format: Option<&Bound<'py, PyAny>>,
        from_graph: Option<&Bound<'py, PyAny>>,
        compression: Option<&str>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
        max_bytes: Option<usize>,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        let out = output_from_py(output)?;
        let format = match format_from_py(format)?.or_else(|| format_of_output(&out)) {
            Some(f) => f,
            None => {
                return Err(invalid(
                    py,
                    "give a format (or an output path with an RDF extension)",
                ));
            }
        };
        let codec = codec_from_py(py, compression)?;
        let graph = opt(from_graph, graph_from_py)?;
        let ds = self.ds(py)?;
        let extra = interrupt::additional(cancel)?;
        let buf = interrupt::controlled_write(py, cancel, None, timeout, move |ctl| {
            let check = || {
                ctl.check()?;
                if let Some(extra) = &extra {
                    extra.check()?;
                }
                Ok(())
            };
            let syntax = sparkles::RdfSyntax::from(format);
            write_checked(
                out,
                codec,
                max_bytes.unwrap_or(crate::export::DEFAULT_LIMIT),
                &check,
                |w| match (syntax, graph) {
                    (
                        sparkles::RdfSyntax::Jena(sparkles::jena_formats::JenaFormat::RdfJson),
                        graph,
                    ) => {
                        let snap = ds.snapshot();
                        let union = graph.is_some() && snap.union_default_graph;
                        crate::export::rdf_json(&snap, graph.as_ref(), union, w, &check)
                    }
                    (_, Some(g)) => ds.dump_graph(g.as_ref(), w, syntax),
                    (_, None) => ds.dump(w, syntax),
                },
            )
        })?;
        Ok(buf.map(|b| PyBytes::new(py, &b)))
    }

    /// Merge the pending changes into a new index generation.
    #[pyo3(signature=(*,cancel=None,progress=None,timeout=None))]
    fn compact<'py>(
        &self,
        py: Python<'py>,
        cancel: Option<&Bound<'py, PyAny>>,
        progress: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds_for_write(py)?;
        let r = interrupt::controlled(py, cancel, progress, timeout, move |ctl| {
            ds.compact_with(&Default::default(), &ctl)
        })?;
        admin::to_py(py, &r)
    }

    /// Write a compressed N-Quads backup into a directory; returns its path.
    fn backup(&self, py: Python<'_>, directory: PathBuf) -> PyResult<String> {
        let ds = self.ds(py)?;
        let p = py.detach(|| ds.backup(&directory)).py(py)?;
        Ok(p.display().to_string())
    }

    /// The dataset's prefixes, as `{prefix: namespace}`.
    #[getter]
    fn prefixes(&self, py: Python<'_>) -> PyResult<BTreeMap<String, String>> {
        Ok(self.ds(py)?.prefixes())
    }

    fn set_prefix(&self, py: Python<'_>, prefix: &str, iri: &str) -> PyResult<()> {
        let ds = self.ds(py)?;
        py.detach(|| ds.set_prefix(prefix, iri)).py(py)
    }

    // ------------------------------------------------------- history, snapshots ----

    /// The latest commit.
    #[getter]
    fn head_commit(&self, py: Python<'_>) -> PyResult<admin::PyCommit> {
        Ok(admin::head_commit(&self.ds(py)?))
    }

    /// Copy a consistent state to an unregistered persistent directory.
    #[pyo3(signature=(directory,*,at=None,graphs=None,inferences="copy",jobs="drop",cancel=None,progress=None,timeout=None))]
    #[allow(clippy::too_many_arguments)]
    fn clone_to<'py>(
        &self,
        py: Python<'py>,
        directory: PathBuf,
        at: Option<&Bound<'py, PyAny>>,
        graphs: Option<Vec<String>>,
        inferences: &str,
        jobs: &str,
        cancel: Option<&Bound<'py, PyAny>>,
        progress: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds_for_write(py)?;
        let spec = sparkles::cloning::Spec {
            at: at.map(at_from_py).transpose()?,
            graphs,
            inferences: sparkles::cloning::Inferences::parse(inferences)
                .ok_or_else(|| invalid(py, "inferences must be copy or drop"))?,
            jobs: sparkles::cloning::JobRecords::parse(jobs)
                .ok_or_else(|| invalid(py, "jobs must be copy or drop"))?,
            ..Default::default()
        };
        let r = interrupt::controlled(py, cancel, progress, timeout, move |ctl| {
            ds.clone_to_with(&directory, &spec, &ctl)
        })?;
        let mut report = serde_json::json!({"datasetId":r.dataset_id,"commit":r.forked_from.seq,"sourceQuads":r.source_quads,"quads":r.quads,"graphs":r.graphs,"millis":r.millis,"method":r.method.name()});
        if let Some(jobs) = r.jobs {
            report["jobs"] = serde_json::json!(jobs);
        }
        admin::to_py(py, &report)
    }
    #[pyo3(signature=(*,at=None,graphs=None,inferences="copy",jobs="drop",cancel=None,progress=None,timeout=None))]
    #[allow(clippy::too_many_arguments)]
    fn clone_to_memory(
        &self,
        py: Python<'_>,
        at: Option<&Bound<'_, PyAny>>,
        graphs: Option<Vec<String>>,
        inferences: &str,
        jobs: &str,
        cancel: Option<&Bound<'_, PyAny>>,
        progress: Option<&Bound<'_, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Py<Self>> {
        let ds = self.ds_for_write(py)?;
        let spec = sparkles::cloning::Spec {
            at: at.map(at_from_py).transpose()?,
            graphs,
            inferences: sparkles::cloning::Inferences::parse(inferences)
                .ok_or_else(|| invalid(py, "inferences must be copy or drop"))?,
            jobs: sparkles::cloning::JobRecords::parse(jobs)
                .ok_or_else(|| invalid(py, "jobs must be copy or drop"))?,
            ..Default::default()
        };
        let r = interrupt::controlled(py, cancel, progress, timeout, move |ctl| {
            ds.clone_to_memory_with("copy", &spec, &ctl)
        })?;
        let cloned = sparkles::Dataset::from_store(r.store);
        cloned.state().set_reasoning(r.reasoning).py(py)?;
        crate::catalog::owned(py, cloned, None, self.group.clone())
    }

    #[getter]
    fn snapshots(slf: Py<Self>) -> crate::handles::PySnapshots {
        crate::handles::PySnapshots { owner: slf }
    }
    #[getter]
    fn history(slf: Py<Self>) -> crate::handles::PyHistory {
        crate::handles::PyHistory { owner: slf }
    }
    #[getter]
    fn settings(slf: Py<Self>) -> crate::handles::PySettings {
        crate::handles::PySettings { owner: slf }
    }

    #[getter]
    fn validation(slf: Py<Self>) -> crate::validation::PyValidation {
        crate::validation::PyValidation { owner: slf }
    }

    #[getter]
    fn indexes(slf: Py<Self>) -> crate::indexes::PyIndexes {
        crate::indexes::PyIndexes { owner: slf }
    }

    #[getter]
    fn reasoning(slf: Py<Self>) -> crate::reasoning::PyReasoning {
        crate::reasoning::PyReasoning { owner: slf }
    }

    #[getter]
    fn dataset_id(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.ds(py)?.dataset_id().to_string())
    }
    fn remove_prefix(&self, py: Python<'_>, prefix: &str) -> PyResult<bool> {
        let ds = self.ds_for_write(py)?;
        py.detach(|| ds.remove_prefix(prefix)).py(py)
    }
    fn clear_cache(&self, py: Python<'_>) -> PyResult<()> {
        let ds = self.ds(py)?;
        py.detach(|| ds.clear_cache());
        Ok(())
    }
    #[pyo3(signature=(*,at=None,cancel=None,progress=None,timeout=None))]
    fn stats<'py>(
        &self,
        py: Python<'py>,
        at: Option<&Bound<'py, PyAny>>,
        cancel: Option<&Bound<'py, PyAny>>,
        progress: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        let at = at.map(at_from_py).transpose()?;
        let r = interrupt::controlled(py, cancel, progress, timeout, move |ctl| {
            let r = ds.stats(&sparkles::stats::StatsOptions {
                at,
                cancel: Some(ctl.cancel.flag()),
                deadline: ctl.deadline,
            })?;
            ctl.progress.report(1.0, "read statistics");
            Ok(r)
        })?;
        admin::to_py(py, &r)
    }
    #[pyo3(signature=(query,*,base_iri=None,prefixes=None,at=None,include_inferred=None,inference=None))]
    #[allow(clippy::too_many_arguments)]
    fn explain<'py>(
        &self,
        py: Python<'py>,
        query: &str,
        base_iri: Option<String>,
        prefixes: Option<BTreeMap<String, String>>,
        at: Option<Bound<'py, PyAny>>,
        include_inferred: Option<bool>,
        inference: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        let args = QueryArgs {
            base_iri,
            prefixes,
            at,
            include_inferred,
            inference,
            ..Default::default()
        };
        let (mut opts, at) = query_options(&args)?;
        let effective = apply_defaults(py, &ds, &mut opts, &args)?;
        let (plan, info) = py
            .detach(|| {
                let snap = match at {
                    None => ds.snapshot(),
                    Some(at) => ds.store().snapshot_at(&at, &HistoryOptions::default())?.0,
                };
                sparkles::sparql::explain(snap, query, &opts)
            })
            .py(py)?;
        let out = PyDict::new(py);
        out.set_item("plan", plan)?;
        out.set_item("summary", admin::to_py(py, &info)?)?;
        out.set_item("inference", admin::to_py(py, &effective)?)?;
        Ok(out.into_any())
    }
    #[pyo3(signature=(input=None,*,format=None,path=None,target=None,base_iri=None,compression=None,lenient=false,cancel=None,progress=None,timeout=None))]
    #[allow(clippy::too_many_arguments)]
    fn replace<'py>(
        &self,
        py: Python<'py>,
        input: Option<&Bound<'py, PyAny>>,
        format: Option<&Bound<'py, PyAny>>,
        path: Option<PathBuf>,
        target: Option<&Bound<'py, PyAny>>,
        base_iri: Option<String>,
        compression: Option<&str>,
        lenient: bool,
        cancel: Option<&Bound<'py, PyAny>>,
        progress: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds_for_write(py)?;
        let target = match target {
            None => sparkles::store::ReplaceTarget::All,
            Some(g) if g.is_none() => sparkles::store::ReplaceTarget::Default,
            Some(g) => match graph_from_py(g)? {
                GraphName::DefaultGraph => sparkles::store::ReplaceTarget::Default,
                GraphName::NamedNode(n) => sparkles::store::ReplaceTarget::Named(n),
                _ => return Err(invalid(py, "target cannot be a blank node")),
            },
        };
        let file_object = match input.filter(|i| !i.is_none()) {
            Some(i) if path.is_none() && crate::io::is_file_object(i)? => Some(i.clone().unbind()),
            _ => None,
        };
        let mut src = source_from_py(
            py,
            input,
            format,
            path,
            base_iri,
            None,
            compression,
            lenient,
        )?;
        let flag = interrupt::flag(cancel)?;
        let extra = interrupt::additional(cancel)?;
        let deadline = interrupt::parse_deadline(timeout)?;
        // a file object is read by the replacement, which its signals and the token stop
        let signals = file_object.map(|obj| {
            let signals = interrupt::StreamSignals::new_with(flag.clone(), extra.clone(), deadline);
            src.data = sparkles::io::SourceData::reader(
                crate::io::PyFileReader::new(obj).with_signals(signals.clone()),
            );
            signals
        });
        let hook = signals.as_ref().map(interrupt::StreamSignals::publish_hook);
        let _writing = signals.as_ref().map(|_| StreamWrite::begin(&ds));
        let write_extra = extra.clone();
        let r = interrupt::controlled_write_stream(
            py,
            flag,
            extra,
            signals,
            progress,
            deadline,
            move |ctl| {
                ctl.progress.report(0.0, "replacing data");
                ctl.check()?;
                let o = sparkles::guard::WriteOptions {
                    cancel: Some(ctl.cancel.flag()),
                    cancellation: write_extra,
                    deadline: ctl.deadline,
                    before_publish: hook,
                    ..Default::default()
                };
                let r = ds
                    .store()
                    .replace_with(
                        target,
                        &[src],
                        sparkles::commit::CommitKind::Transaction,
                        &o,
                    )?
                    .0;
                ctl.progress.report(1.0, "replaced data");
                Ok(r)
            },
        )?;
        admin::to_py(py, &r)
    }

    #[getter]
    fn algorithms(slf: Py<Self>) -> crate::algorithms::PyAlgorithms {
        crate::algorithms::PyAlgorithms { owner: slf }
    }

    #[getter]
    fn graph(slf: Py<Self>) -> crate::overview::PyGraphOverview {
        crate::overview::PyGraphOverview { owner: slf }
    }

    #[getter]
    fn forms(slf: Py<Self>) -> crate::forms::PyForms {
        crate::forms::PyForms { owner: slf }
    }

    #[getter]
    fn agent_memory(slf: Py<Self>) -> crate::memory::PyAgentMemory {
        crate::memory::PyAgentMemory { owner: slf }
    }

    #[getter]
    fn evidence(slf: Py<Self>) -> crate::evidence::PyEvidence {
        crate::evidence::PyEvidence { owner: slf }
    }

    #[getter]
    fn queries(slf: Py<Self>) -> crate::queries::PyStoredQueries {
        crate::queries::PyStoredQueries { owner: slf }
    }

    #[getter]
    fn mappings(slf: Py<Self>) -> crate::mappings::PyStoredMappings {
        crate::mappings::PyStoredMappings { owner: slf }
    }

    /// The OWL 2 ontology of the dataset's graphs (spec F21).
    #[cfg(feature = "ontology")]
    #[getter]
    fn ontology(slf: Py<Self>) -> crate::ontology::PyOntologies {
        crate::ontology::PyOntologies { owner: slf }
    }

    /// Run an R2RML, RML or YARRRML mapping and load its quads in one commit.
    #[pyo3(signature=(text,*,kind=None,sources=None,connections=None,directory=None,base=None,graph=None,cancel=None,timeout=None))]
    #[allow(clippy::too_many_arguments)]
    fn run_mapping<'py>(
        &self,
        py: Python<'py>,
        text: &str,
        kind: Option<&str>,
        sources: Option<std::collections::BTreeMap<String, std::path::PathBuf>>,
        connections: Option<std::collections::BTreeMap<String, String>>,
        directory: Option<std::path::PathBuf>,
        base: Option<String>,
        graph: Option<String>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds_for_write(py)?;
        crate::mappings::run_text(
            py,
            ds,
            text,
            kind,
            sources,
            connections,
            directory,
            base,
            graph,
            cancel,
            timeout,
        )
    }

    #[getter]
    fn jobs(slf: Py<Self>) -> crate::operations::PyJobs {
        crate::operations::PyJobs { owner: slf }
    }
    #[getter]
    fn gate(slf: Py<Self>) -> crate::operations::PyGate {
        crate::operations::PyGate { owner: slf }
    }

    #[getter]
    fn views(slf: Py<Self>) -> crate::views::PyViews {
        crate::views::PyViews { owner: slf }
    }

    /// Subscribe to a SELECT, ASK or CONSTRUCT query: iterate the result for the
    /// snapshot and then a diff after each commit that changes it.
    #[pyo3(signature=(query, *, after=None))]
    fn live(
        &self,
        py: Python<'_>,
        query: &str,
        after: Option<u64>,
    ) -> PyResult<crate::views::PyLiveQuery> {
        let ds = self.ds(py)?;
        let o = sparkles::incr::LiveOptions {
            after,
            ..Default::default()
        };
        let live = py.detach(|| ds.live(query, &o)).py(py)?;
        Ok(crate::views::PyLiveQuery {
            live: std::sync::Mutex::new(Some(std::sync::Arc::new(live))),
        })
    }

    #[getter]
    fn schema(slf: Py<Self>) -> crate::schema::PySchema {
        crate::schema::PySchema { owner: slf }
    }

    #[getter]
    fn graphql(slf: Py<Self>) -> crate::graphql::PyGraphQl {
        crate::graphql::PyGraphQl { owner: slf }
    }

    #[cfg(feature = "backup")]
    fn backups(
        slf: Py<Self>,
        repository: Py<crate::backups::PyBackupRepository>,
    ) -> crate::backups::PyBackups {
        crate::backups::PyBackups {
            owner: slf,
            repository,
        }
    }

    #[getter]
    fn branches(slf: Py<Self>) -> crate::branches::PyBranches {
        crate::branches::PyBranches { owner: slf }
    }
    #[pyo3(signature = (query, *, base_iri = None, prefixes = None))]
    fn prepare(
        slf: Py<Self>,
        py: Python<'_>,
        query: String,
        base_iri: Option<String>,
        prefixes: Option<BTreeMap<String, String>>,
    ) -> PyResult<crate::prepared::PyPreparedQuery> {
        crate::prepared::PyPreparedQuery::new(py, slf, query, base_iri, prefixes)
    }
    fn branch(&self, py: Python<'_>, name: &str) -> PyResult<Py<Self>> {
        let ds = self.ds(py)?;
        let ds = py.detach(|| ds.branch(name)).py(py)?;
        let path = ds.store().root().map(|p| p.display().to_string());
        crate::catalog::owned(py, ds, path, self.group.clone())
    }
}

/// Dataset aliases share the transaction owner slot while any alias or transaction
/// lives, so an alias cannot wait for a writer lock held by its own Python thread.
/// Keying by `(state_ptr, dataset_id, owner_dataset_id)` prevents an uncollected
/// closed handle at a reused heap address from shadowing a new dataset's family id,
/// and lets family-wide guards detect open transactions on any live or retained
/// deleted branch without taking store or branch-table locks.
type SlotKey = (usize, u128, u128);
type Slots =
    std::collections::HashMap<SlotKey, std::sync::Weak<Mutex<Option<std::thread::ThreadId>>>>;

fn slot_key(ds: &sparkles::Dataset) -> SlotKey {
    (
        ds.state() as *const _ as usize,
        ds.store().dataset_id().as_u128(),
        ds.store().owner_dataset_id().as_u128(),
    )
}

fn writer_slots() -> std::sync::MutexGuard<'static, Slots> {
    static SLOTS: std::sync::OnceLock<Mutex<Slots>> = std::sync::OnceLock::new();
    SLOTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn writer_slot(ds: &sparkles::Dataset) -> WriterSlot {
    let mut slots = writer_slots();
    slots.retain(|_, v| v.strong_count() > 0);
    let key = slot_key(ds);
    if let Some(slot) = slots.get(&key).and_then(std::sync::Weak::upgrade) {
        return slot;
    }
    let slot = Arc::new(Mutex::new(None));
    slots.insert(key, Arc::downgrade(&slot));
    slot
}

/// The threads with a load or replacement from a file object in flight on each dataset,
/// by `(slot_key, thread_id)`, with how many each has. Kept apart from the transaction
/// owner, which another thread can hold while a stream write waits for it.
type StreamCallers = std::collections::HashMap<(SlotKey, std::thread::ThreadId), usize>;

fn stream_callers() -> std::sync::MutexGuard<'static, StreamCallers> {
    static CALLERS: std::sync::OnceLock<Mutex<StreamCallers>> = std::sync::OnceLock::new();
    CALLERS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The calling thread registered as a stream caller of the dataset while a load or
/// replacement from a file object runs on its own thread. Its signal handlers run on this
/// thread while the write may hold the writer lock and wait for them, so a write that a
/// handler makes to the same dataset is refused by [`check_transaction`] instead of
/// waiting for that lock. The registration ends when this is dropped, on every path,
/// including an error or a panic.
struct StreamWrite {
    key: (SlotKey, std::thread::ThreadId),
}

impl StreamWrite {
    fn begin(ds: &sparkles::Dataset) -> StreamWrite {
        let key = (slot_key(ds), std::thread::current().id());
        *stream_callers().entry(key).or_insert(0) += 1;
        StreamWrite { key }
    }
}

impl Drop for StreamWrite {
    fn drop(&mut self) {
        let mut callers = stream_callers();
        if let Some(n) = callers.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                callers.remove(&self.key);
            }
        }
    }
}

/// Reject waiting for a store lock owned by this Python thread's transaction.
/// Checking the shared state also covers aliases obtained through a catalog.
pub(crate) fn check_transaction(py: Python<'_>, ds: &sparkles::Dataset) -> PyResult<()> {
    let me = std::thread::current().id();
    let streaming = stream_callers().contains_key(&(slot_key(ds), me));
    if streaming || *writer_slot(ds).lock().unwrap() == Some(me) {
        return Err(new_err(
            py,
            "ConflictError",
            "this thread has an open transaction on the dataset, or a load or replacement from a file object: finish it before this operation",
        ));
    }
    Ok(())
}

/// Reject waiting for any writer lock in `ds`'s dataset family owned by this Python
/// thread (including `main`, live branches, aliases, and retained deleted branches)
/// without acquiring any store or branch-table lock.
pub(crate) fn check_family_transactions(py: Python<'_>, ds: &sparkles::Dataset) -> PyResult<()> {
    let me = std::thread::current().id();
    let owner = ds.store().owner_dataset_id().as_u128();
    let streaming = stream_callers()
        .keys()
        .any(|((_, _, family), tid)| *family == owner && *tid == me);
    if streaming {
        return Err(new_err(
            py,
            "ConflictError",
            "this thread has an open transaction on the dataset family, or a load or replacement from a file object: finish it before this operation",
        ));
    }
    let family_slots: Vec<WriterSlot> = {
        let mut slots = writer_slots();
        slots.retain(|_, v| v.strong_count() > 0);
        slots
            .iter()
            .filter(|((_, _, family), _)| *family == owner)
            .filter_map(|(_, weak)| weak.upgrade())
            .collect()
    };
    for slot in family_slots {
        if *slot.lock().unwrap_or_else(|e| e.into_inner()) == Some(me) {
            return Err(new_err(
                py,
                "ConflictError",
                "this thread has an open transaction on the dataset family, or a load or replacement from a file object: finish it before this operation",
            ));
        }
    }
    Ok(())
}
