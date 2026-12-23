//! Prepared SPARQL queries with parsed-AST reuse and parameter validation.
//!
//! `Dataset.prepare` parses and validates the query once, derives its query form,
//! outer projection variables, and parameter variables from the parsed algebra (SSE),
//! and retains the parsed AST so eager executions skip SPARQL parsing while planning
//! per execution against the target snapshot. `base_iri` and `prefixes` are fixed at
//! preparation time so eager and cursor modes evaluate the same resolved IRIs.

use crate::dataset::{
    PyDataset, QueryArgs, apply_defaults, query_args, query_options, result_to_py,
};
use crate::errors::{EngineResult, invalid};
use crate::interrupt;
use crate::terms::PyVariable;
use pyo3::prelude::*;
use sparkles::history::HistoryOptions;
use sparkles::prepared::{inspect_sse, promote_graph_bindings};
use sparkles::sparql::{QueryKind, QueryOptions, QueryResult};
use sparkles::store::Snapshot;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

type ParsedExecutor =
    Arc<dyn Fn(Arc<Snapshot>, &QueryOptions) -> sparkles::Result<QueryResult> + Send + Sync>;

/// A SPARQL query parsed and validated once for repeated parameterized execution.
///
/// Eager `SELECT`, `ASK`, and unbound `CONSTRUCT`/`DESCRIBE` executions without list
/// bindings reuse the retained parsed AST (skipping re-parsing while planning per
/// execution against the target snapshot). List bindings, scalar-bound `CONSTRUCT`/
/// `DESCRIBE` queries, and streaming cursors re-parse from the prepared text with the
/// fixed `base_iri` and `prefixes`.
#[pyclass(frozen, module = "sparkles", name = "PreparedQuery")]
pub struct PyPreparedQuery {
    owner: Py<PyDataset>,
    text: String,
    base_iri: Option<String>,
    prefixes: BTreeMap<String, String>,
    kind: &'static str,
    variables: Vec<String>,
    parameters: Vec<String>,
    parameter_set: HashSet<String>,
    executor: ParsedExecutor,
}

impl PyPreparedQuery {
    pub(crate) fn new(
        py: Python<'_>,
        owner: Py<PyDataset>,
        query: String,
        base_iri: Option<String>,
        prefixes: Option<BTreeMap<String, String>>,
    ) -> PyResult<Self> {
        let _ = owner.borrow(py).ds(py)?;
        let prefix_map = prefixes.unwrap_or_default();
        let prefix_vec: Vec<(String, String)> = prefix_map
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let text = query.clone();
        let base_clone = base_iri.clone();
        let (sse, executor) = py
            .detach(move || {
                let parsed =
                    sparkles::sparql::parse_query(&text, base_clone.as_deref(), &prefix_vec)?;
                let sse = parsed.to_sse();
                let executor: ParsedExecutor = Arc::new(move |snap, opts| {
                    sparkles::sparql::execute_query(snap, &parsed, opts, 0.0)
                });
                sparkles::Result::Ok((sse, executor))
            })
            .py(py)?;
        let meta = inspect_sse(&sse, &query);
        let kind = meta.kind_name();
        let parameter_set: HashSet<String> = meta.parameters.iter().cloned().collect();
        Ok(Self {
            owner,
            text: query,
            base_iri,
            prefixes: prefix_map,
            kind,
            variables: meta.variables,
            parameters: meta.parameters,
            parameter_set,
            executor,
        })
    }

    fn fixed_prefixes(&self) -> Option<BTreeMap<String, String>> {
        (!self.prefixes.is_empty()).then(|| self.prefixes.clone())
    }

    fn validate_bindings(&self, py: Python<'_>, opts: &QueryOptions) -> PyResult<()> {
        for (name, _) in &opts.initial_bindings {
            if !self.parameter_set.contains(name) {
                return Err(invalid(
                    py,
                    format!("binding variable '?{name}' is not mentioned in the prepared query"),
                ));
            }
        }
        for (name, _) in &opts.list_bindings {
            if !self.parameter_set.contains(name) {
                return Err(invalid(
                    py,
                    format!("binding variable '?{name}' is not mentioned in the prepared query"),
                ));
            }
        }
        Ok(())
    }

    fn run_prepared<'py>(
        &self,
        py: Python<'py>,
        args: QueryArgs<'py>,
        want: Option<&[QueryKind]>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.owner.borrow(py).ds(py)?;
        let (mut opts, at) = crate::dataset::build_options(&args, false)?;
        self.validate_bindings(py, &opts)?;
        apply_defaults(py, &ds, &mut opts, &args)?;
        let token = args
            .cancel
            .as_ref()
            .is_some_and(|t| !t.is_none())
            .then(|| opts.cancel.clone().unwrap_or_default());
        let text = self.text.clone();
        let kind = self.kind;
        let executor = self.executor.clone();
        let r = interrupt::run_again(py, token, move |flag| {
            let mut opts = opts.clone();
            opts.cancel = Some(flag);
            let snap = match at.as_ref() {
                None => ds.snapshot(),
                Some(at) => {
                    let ho = HistoryOptions {
                        cancel: opts.cancel.clone(),
                        deadline: opts.deadline,
                    };
                    ds.store().snapshot_at(at, &ho)?.0
                }
            };
            if matches!(kind, "construct" | "describe") && !opts.initial_bindings.is_empty() {
                promote_graph_bindings(&mut opts);
            }
            if opts.list_bindings.is_empty() {
                let mut res = executor(snap, &opts)?;
                if res.kind == QueryKind::Select {
                    sparkles::sparql::select_star_order(&text, &mut res)?;
                }
                Ok(res)
            } else {
                sparkles::sparql::query(snap, &text, &opts)
            }
        })?;
        result_to_py(py, r, want)
    }
}

#[pymethods]
impl PyPreparedQuery {
    #[getter]
    fn kind(&self) -> &'static str {
        self.kind
    }

    #[getter]
    fn text(&self) -> &str {
        &self.text
    }

    #[getter]
    fn variables(&self) -> Vec<PyVariable> {
        self.variables
            .iter()
            .map(|name| PyVariable { name: name.clone() })
            .collect()
    }

    #[getter]
    fn parameters(&self) -> Vec<PyVariable> {
        self.parameters
            .iter()
            .map(|name| PyVariable { name: name.clone() })
            .collect()
    }

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, no_cache = false))]
    #[allow(clippy::too_many_arguments)]
    fn query<'py>(
        &self,
        py: Python<'py>,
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
            self.base_iri.clone(),
            self.fixed_prefixes(),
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
        self.run_prepared(py, args, None)
    }

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, no_cache = false))]
    #[allow(clippy::too_many_arguments)]
    fn select<'py>(
        &self,
        py: Python<'py>,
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
            self.base_iri.clone(),
            self.fixed_prefixes(),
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
        self.run_prepared(py, args, Some(&[QueryKind::Select]))
    }

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, no_cache = false))]
    #[allow(clippy::too_many_arguments)]
    fn ask<'py>(
        &self,
        py: Python<'py>,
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
    ) -> PyResult<bool> {
        let args = query_args(
            self.base_iri.clone(),
            self.fixed_prefixes(),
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
        self.run_prepared(py, args, Some(&[QueryKind::Ask]))?
            .extract()
    }

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, no_cache = false))]
    #[allow(clippy::too_many_arguments)]
    fn construct<'py>(
        &self,
        py: Python<'py>,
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
            self.base_iri.clone(),
            self.fixed_prefixes(),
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
        self.run_prepared(py, args, Some(&[QueryKind::Construct, QueryKind::Describe]))
    }

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, no_cache = false, batch_rows = 4096, batch_bytes = 1048576, allow_materialization = true))]
    #[allow(clippy::too_many_arguments)]
    fn select_cursor<'py>(
        &self,
        py: Python<'py>,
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
            self.base_iri.clone(),
            self.fixed_prefixes(),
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
        let ds = self.owner.borrow(py).ds(py)?;
        let (mut opts, at) = query_options(&args)?;
        self.validate_bindings(py, &opts)?;
        apply_defaults(py, &ds, &mut opts, &args)?;
        let cancel = opts.cancel.clone().unwrap_or_default();
        opts.cancel = Some(cancel.clone());
        let query = self.text.clone();
        let cursor_opts = sparkles::sparql::CursorOptions {
            batch_rows,
            batch_bytes,
            fallback: if allow_materialization {
                sparkles::sparql::FallbackPolicy::AllowMaterialization
            } else {
                sparkles::sparql::FallbackPolicy::RejectMaterialization
            },
        };
        let cursor = interrupt::run(py, &cancel, move || {
            let snapshot = match at {
                None => ds.snapshot(),
                Some(at) => {
                    let history = HistoryOptions {
                        cancel: opts.cancel.clone(),
                        deadline: opts.deadline,
                    };
                    ds.store().snapshot_at(&at, &history)?.0
                }
            };
            sparkles::sparql::select_cursor(snapshot, &query, &opts, &cursor_opts)
        })?;
        crate::query_cursor::PyQueryCursor::new(cursor, cancel, batch_bytes).py(py)
    }

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, no_cache = false, batch_rows = 4096, batch_bytes = 1048576, allow_materialization = true))]
    #[allow(clippy::too_many_arguments)]
    fn graph_cursor<'py>(
        &self,
        py: Python<'py>,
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
            self.base_iri.clone(),
            self.fixed_prefixes(),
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
        let ds = self.owner.borrow(py).ds(py)?;
        let (mut opts, at) = query_options(&args)?;
        self.validate_bindings(py, &opts)?;
        apply_defaults(py, &ds, &mut opts, &args)?;
        if !opts.initial_bindings.is_empty() {
            promote_graph_bindings(&mut opts);
        }
        let cancel = opts.cancel.clone().unwrap_or_default();
        opts.cancel = Some(cancel.clone());
        let query = self.text.clone();
        let cursor_opts = sparkles::sparql::CursorOptions {
            batch_rows,
            batch_bytes,
            fallback: if allow_materialization {
                sparkles::sparql::FallbackPolicy::AllowMaterialization
            } else {
                sparkles::sparql::FallbackPolicy::RejectMaterialization
            },
        };
        let cursor = interrupt::run(py, &cancel, move || {
            let snapshot = match at {
                None => ds.snapshot(),
                Some(at) => {
                    let history = HistoryOptions {
                        cancel: opts.cancel.clone(),
                        deadline: opts.deadline,
                    };
                    ds.store().snapshot_at(&at, &history)?.0
                }
            };
            sparkles::sparql::graph_cursor(snapshot, &query, &opts, &cursor_opts)
        })?;
        crate::query_cursor::PyGraphCursor::new(cursor, cancel, batch_bytes).py(py)
    }

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = None, inference = None, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, no_cache = false, batch_rows = 4096, batch_bytes = 1048576, allow_materialization = true))]
    #[allow(clippy::too_many_arguments)]
    fn cursor<'py>(
        &self,
        py: Python<'py>,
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
    ) -> PyResult<Bound<'py, PyAny>> {
        match self.kind {
            "select" => Ok(self
                .select_cursor(
                    py,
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
                    batch_rows,
                    batch_bytes,
                    allow_materialization,
                )?
                .into_pyobject(py)?
                .into_any()),
            "construct" | "describe" => Ok(self
                .graph_cursor(
                    py,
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
                    batch_rows,
                    batch_bytes,
                    allow_materialization,
                )?
                .into_pyobject(py)?
                .into_any()),
            _ => Err(invalid(py, "ASK queries cannot be opened as a cursor")),
        }
    }

    fn __repr__(&self) -> String {
        format!("<PreparedQuery kind={:?}>", self.kind)
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyPreparedQuery>()?;
    Ok(())
}
