//! Prepared SPARQL queries with parsed-AST reuse and parameter validation.
//!
//! `Dataset.prepare` parses and validates the query once, derives its query form,
//! outer projection variables, and parameter variables from the parsed algebra (SSE),
//! and retains the parsed AST so eager executions skip SPARQL parsing while planning
//! per execution against the target snapshot. `base_iri` and `prefixes` are fixed at
//! preparation time so eager and cursor modes evaluate the same resolved IRIs.

use crate::dataset::{
    PyDataset, QueryArgs, apply_defaults, one_attempt, query_args, query_options, query_snapshot,
    result_to_py,
};
use crate::errors::{EngineResult, invalid};
use crate::interrupt;
use crate::terms::PyVariable;
use pyo3::prelude::*;
use sparkles::PreparedQuery;
use sparkles::sparql::{QueryKind, QueryOptions};
use sparkles_binding_support::prepared;
use std::collections::BTreeMap;

/// A SPARQL query parsed and validated once for repeated parameterized execution.
///
/// Eager and streaming executions reuse the same algebra. Only bindings
/// that insert VALUES require a fresh parse with the original base and prefixes.
#[pyclass(frozen, module = "sparkles", name = "PreparedQuery")]
pub struct PyPreparedQuery {
    owner: Py<PyDataset>,
    query: PreparedQuery,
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
        let prefixes: Vec<_> = prefixes.unwrap_or_default().into_iter().collect();
        let query = py
            .detach(move || PreparedQuery::parse(&query, base_iri.as_deref(), &prefixes))
            .py(py)?;
        Ok(Self { owner, query })
    }

    fn validate_bindings(&self, py: Python<'_>, opts: &QueryOptions) -> PyResult<()> {
        for name in opts
            .initial_bindings
            .iter()
            .map(|(k, _)| k)
            .chain(opts.list_bindings.iter().map(|(k, _)| k))
        {
            prepared::validate_parameter(&self.query, name)
                .map_err(|message| invalid(py, message))?;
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
        self.owner.borrow(py).service.apply(&mut opts);
        let token = one_attempt(&args, &opts);
        let query = self.query.clone();
        let r = interrupt::run_again(py, token, move |flag| {
            let mut opts = opts.clone();
            opts.cancel = Some(flag);
            let snap = query_snapshot(&ds, at.as_ref(), &opts)?;
            prepared::eager(&query, snap, &opts)
        })?;
        result_to_py(py, r, want)
    }
}

#[pymethods]
impl PyPreparedQuery {
    #[getter]
    fn kind(&self) -> &'static str {
        self.query.metadata().kind_name()
    }

    #[getter]
    fn text(&self) -> &str {
        self.query.text()
    }

    #[getter]
    fn variables(&self) -> Vec<PyVariable> {
        self.query
            .metadata()
            .variables
            .iter()
            .map(|name| PyVariable { name: name.clone() })
            .collect()
    }

    #[getter]
    fn parameters(&self) -> Vec<PyVariable> {
        self.query
            .metadata()
            .parameters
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
            None,
            None,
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
            None,
            None,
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
            None,
            None,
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
            None,
            None,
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
            None,
            None,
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
        self.owner.borrow(py).service.apply(&mut opts);
        let cancel = opts.cancel.clone().unwrap_or_default();
        opts.cancel = Some(cancel.clone());
        let query = self.query.clone();
        let cursor_opts = prepared::cursor_options(batch_rows, batch_bytes, allow_materialization);
        let cursor = interrupt::run_read(py, &cancel, move || {
            let snapshot = query_snapshot(&ds, at.as_ref(), &opts)?;
            prepared::select_cursor(&query, snapshot, &opts, &cursor_opts)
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
            None,
            None,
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
        self.owner.borrow(py).service.apply(&mut opts);
        let cancel = opts.cancel.clone().unwrap_or_default();
        opts.cancel = Some(cancel.clone());
        let query = self.query.clone();
        let cursor_opts = prepared::cursor_options(batch_rows, batch_bytes, allow_materialization);
        let cursor = interrupt::run_read(py, &cancel, move || {
            let snapshot = query_snapshot(&ds, at.as_ref(), &opts)?;
            prepared::graph_cursor(&query, snapshot, &opts, &cursor_opts)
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
        match self.query.metadata().kind_name() {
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
        format!(
            "<PreparedQuery kind={:?}>",
            self.query.metadata().kind_name()
        )
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyPreparedQuery>()?;
    Ok(())
}
