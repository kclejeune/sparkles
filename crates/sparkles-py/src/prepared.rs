//! Reusable prepared SPARQL queries (spec X10 §7.2 / P01 item 32).
//!
//! `Dataset.prepare(query, *, base_iri=None, prefixes=None)` parses and validates the
//! query once, capturing the parsed AST so repeated executions skip SPARQL parsing while
//! validating every bound variable against the query's parameters.

use crate::dataset::{
    PyDataset, QueryArgs, apply_defaults, query_args, query_options, result_to_py,
};
use crate::errors::{EngineResult, invalid};
use crate::interrupt;
use crate::terms::PyVariable;
use pyo3::prelude::*;
use sparkles::history::HistoryOptions;
use sparkles::sparql::{QueryKind, QueryOptions, QueryResult};
use sparkles::store::Snapshot;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

type ParsedExecutor =
    Arc<dyn Fn(Arc<Snapshot>, &QueryOptions) -> sparkles::Result<QueryResult> + Send + Sync>;

struct QueryMetadata {
    kind: &'static str,
    variables: Vec<String>,
    parameters: Vec<String>,
}

fn inspect_canonical(canonical: &str, original: &str) -> QueryMetadata {
    let body = strip_leading_base(canonical);
    let kind = if starts_keyword(body, "SELECT") {
        "select"
    } else if starts_keyword(body, "ASK") {
        "ask"
    } else if starts_keyword(body, "CONSTRUCT") {
        "construct"
    } else if starts_keyword(body, "DESCRIBE") {
        "describe"
    } else {
        "select"
    };
    let parameters = extract_variables(canonical);
    let variables = if kind == "select" {
        extract_select_variables(body, original, &parameters)
    } else {
        Vec::new()
    };
    QueryMetadata {
        kind,
        variables,
        parameters,
    }
}

fn strip_leading_base(s: &str) -> &str {
    let mut rest = s.trim_start();
    while starts_keyword(rest, "BASE") || starts_keyword(rest, "PREFIX") {
        if let Some(pos) = rest.find('\n') {
            rest = rest[pos + 1..].trim_start();
        } else {
            break;
        }
    }
    rest
}

fn starts_keyword(s: &str, kw: &str) -> bool {
    s.len() >= kw.len()
        && s[..kw.len()].eq_ignore_ascii_case(kw)
        && s.as_bytes()
            .get(kw.len())
            .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_')
}

fn is_var_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

fn extract_variables(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'<' => {
                let mut j = i + 1;
                let mut closed = false;
                while j < bytes.len() {
                    let b = bytes[j];
                    if b == b'>' {
                        closed = true;
                        j += 1;
                        break;
                    }
                    if b.is_ascii_whitespace() || b == b'<' || b == b'"' {
                        break;
                    }
                    j += 1;
                }
                i = if closed { j } else { i + 1 };
            }
            b'"' | b'\'' => {
                let q = bytes[i];
                let triple = bytes.get(i..i + 3) == Some(&[q, q, q]);
                i += if triple { 3 } else { 1 };
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if triple {
                        if bytes.get(i..i + 3) == Some(&[q, q, q]) {
                            i += 3;
                            break;
                        }
                    } else if bytes[i] == q {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'?' | b'$' => {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && is_var_char(bytes[end]) {
                    end += 1;
                }
                if end > start {
                    let name = &text[start..end];
                    if seen.insert(name.to_owned()) {
                        out.push(name.to_owned());
                    }
                    i = end;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out
}

fn is_select_star(original: &str) -> bool {
    let body = strip_leading_base(original);
    if !starts_keyword(body, "SELECT") {
        return false;
    }
    let mut rest = body["SELECT".len()..].trim_start();
    if starts_keyword(rest, "DISTINCT") {
        rest = rest["DISTINCT".len()..].trim_start();
    } else if starts_keyword(rest, "REDUCED") {
        rest = rest["REDUCED".len()..].trim_start();
    }
    rest.starts_with('*')
}

fn extract_select_variables(body: &str, original: &str, all_vars: &[String]) -> Vec<String> {
    if is_select_star(original) {
        let orig = extract_variables(original);
        return if orig.is_empty() {
            all_vars.to_vec()
        } else {
            orig
        };
    }
    let mut rest = body["SELECT".len()..].trim_start();
    if starts_keyword(rest, "DISTINCT") {
        rest = rest["DISTINCT".len()..].trim_start();
    } else if starts_keyword(rest, "REDUCED") {
        rest = rest["REDUCED".len()..].trim_start();
    }
    let mut header_end = rest.len();
    let mut depth = 0usize;
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'{' if depth == 0 => {
                header_end = i;
                break;
            }
            _ if depth == 0 => {
                let tail = &rest[i..];
                if (i == 0 || !is_var_char(bytes[i - 1]))
                    && (starts_keyword(tail, "WHERE") || starts_keyword(tail, "FROM"))
                {
                    header_end = i;
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let header = rest[..header_end].trim();
    if header == "*" {
        let orig = extract_variables(original);
        return if orig.is_empty() {
            all_vars.to_vec()
        } else {
            orig
        };
    }
    let mut vars = Vec::new();
    let mut seen = HashSet::new();
    let mut pos = 0;
    let hbytes = header.as_bytes();
    while pos < hbytes.len() {
        if hbytes[pos] == b'(' {
            let start = pos;
            let mut d = 1usize;
            pos += 1;
            while pos < hbytes.len() && d > 0 {
                if hbytes[pos] == b'(' {
                    d += 1;
                } else if hbytes[pos] == b')' {
                    d -= 1;
                }
                pos += 1;
            }
            let expr = &header[start..pos];
            if let Some(last) = extract_variables(expr).into_iter().last()
                && seen.insert(last.clone())
            {
                vars.push(last);
            }
        } else if matches!(hbytes[pos], b'?' | b'$') {
            let start = pos + 1;
            let mut end = start;
            while end < hbytes.len() && is_var_char(hbytes[end]) {
                end += 1;
            }
            if end > start {
                let name = header[start..end].to_owned();
                if seen.insert(name.clone()) {
                    vars.push(name);
                }
            }
            pos = end;
        } else {
            pos += 1;
        }
    }
    vars
}

/// A SPARQL query parsed once and reusable across executions with different bindings.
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
        let (canonical, executor) = py
            .detach(move || {
                let parsed =
                    sparkles::sparql::parse_query(&text, base_clone.as_deref(), &prefix_vec)?;
                let canonical = parsed.to_string();
                let executor: ParsedExecutor = Arc::new(move |snap, opts| {
                    sparkles::sparql::execute_query(snap, &parsed, opts, 0.0)
                });
                sparkles::Result::Ok((canonical, executor))
            })
            .py(py)?;
        let meta = inspect_canonical(&canonical, &query);
        let parameter_set: HashSet<String> = meta.parameters.iter().cloned().collect();
        Ok(Self {
            owner,
            text: query,
            base_iri,
            prefixes: prefix_map,
            kind: meta.kind,
            variables: meta.variables,
            parameters: meta.parameters,
            parameter_set,
            executor,
        })
    }

    fn merge_prefixes(
        &self,
        extra: Option<BTreeMap<String, String>>,
    ) -> Option<BTreeMap<String, String>> {
        if self.prefixes.is_empty() {
            return extra;
        }
        let mut merged = self.prefixes.clone();
        if let Some(extra) = extra {
            merged.extend(extra);
        }
        Some(merged)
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
        let (mut opts, at) = query_options(&args)?;
        self.validate_bindings(py, &opts)?;
        apply_defaults(&mut opts, &ds.query_options(), &args)?;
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
                        deadline: opts.timeout.map(|t| Instant::now() + t),
                    };
                    ds.store().snapshot_at(at, &ho)?.0
                }
            };
            if matches!(kind, "construct" | "describe") && !opts.initial_bindings.is_empty() {
                let mut kept = Vec::new();
                for (name, term) in std::mem::take(&mut opts.initial_bindings) {
                    if matches!(term, oxrdf::Term::NamedNode(_) | oxrdf::Term::Literal(_)) {
                        opts.list_bindings.push((name, vec![term]));
                    } else {
                        kept.push((name, term));
                    }
                }
                opts.initial_bindings = kept;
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

    #[pyo3(signature = (bindings = None, *, base_iri = None, prefixes = None, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None))]
    #[allow(clippy::too_many_arguments)]
    fn query<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
        base_iri: Option<String>,
        prefixes: Option<BTreeMap<String, String>>,
        default_graph: Option<Bound<'py, PyAny>>,
        named_graphs: Option<Bound<'py, PyAny>>,
        include_inferred: bool,
        timeout: Option<f64>,
        max_rows: Option<usize>,
        max_memory_bytes: Option<u64>,
        max_rows_produced: Option<u64>,
        cancel: Option<Bound<'py, PyAny>>,
        at: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let args = query_args(
            base_iri.or_else(|| self.base_iri.clone()),
            self.merge_prefixes(prefixes),
            bindings,
            default_graph,
            named_graphs,
            include_inferred,
            timeout,
            max_rows,
            max_memory_bytes,
            max_rows_produced,
            cancel,
            at,
            describe,
            aggregate_errors,
        );
        self.run_prepared(py, args, None)
    }

    #[pyo3(signature = (bindings = None, *, base_iri = None, prefixes = None, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None))]
    #[allow(clippy::too_many_arguments)]
    fn select<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
        base_iri: Option<String>,
        prefixes: Option<BTreeMap<String, String>>,
        default_graph: Option<Bound<'py, PyAny>>,
        named_graphs: Option<Bound<'py, PyAny>>,
        include_inferred: bool,
        timeout: Option<f64>,
        max_rows: Option<usize>,
        max_memory_bytes: Option<u64>,
        max_rows_produced: Option<u64>,
        cancel: Option<Bound<'py, PyAny>>,
        at: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let args = query_args(
            base_iri.or_else(|| self.base_iri.clone()),
            self.merge_prefixes(prefixes),
            bindings,
            default_graph,
            named_graphs,
            include_inferred,
            timeout,
            max_rows,
            max_memory_bytes,
            max_rows_produced,
            cancel,
            at,
            describe,
            aggregate_errors,
        );
        self.run_prepared(py, args, Some(&[QueryKind::Select]))
    }

    #[pyo3(signature = (bindings = None, *, base_iri = None, prefixes = None, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None))]
    #[allow(clippy::too_many_arguments)]
    fn ask<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
        base_iri: Option<String>,
        prefixes: Option<BTreeMap<String, String>>,
        default_graph: Option<Bound<'py, PyAny>>,
        named_graphs: Option<Bound<'py, PyAny>>,
        include_inferred: bool,
        timeout: Option<f64>,
        max_rows: Option<usize>,
        max_memory_bytes: Option<u64>,
        max_rows_produced: Option<u64>,
        cancel: Option<Bound<'py, PyAny>>,
        at: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
    ) -> PyResult<bool> {
        let args = query_args(
            base_iri.or_else(|| self.base_iri.clone()),
            self.merge_prefixes(prefixes),
            bindings,
            default_graph,
            named_graphs,
            include_inferred,
            timeout,
            max_rows,
            max_memory_bytes,
            max_rows_produced,
            cancel,
            at,
            describe,
            aggregate_errors,
        );
        self.run_prepared(py, args, Some(&[QueryKind::Ask]))?
            .extract()
    }

    #[pyo3(signature = (bindings = None, *, base_iri = None, prefixes = None, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None))]
    #[allow(clippy::too_many_arguments)]
    fn construct<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
        base_iri: Option<String>,
        prefixes: Option<BTreeMap<String, String>>,
        default_graph: Option<Bound<'py, PyAny>>,
        named_graphs: Option<Bound<'py, PyAny>>,
        include_inferred: bool,
        timeout: Option<f64>,
        max_rows: Option<usize>,
        max_memory_bytes: Option<u64>,
        max_rows_produced: Option<u64>,
        cancel: Option<Bound<'py, PyAny>>,
        at: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let args = query_args(
            base_iri.or_else(|| self.base_iri.clone()),
            self.merge_prefixes(prefixes),
            bindings,
            default_graph,
            named_graphs,
            include_inferred,
            timeout,
            max_rows,
            max_memory_bytes,
            max_rows_produced,
            cancel,
            at,
            describe,
            aggregate_errors,
        );
        self.run_prepared(py, args, Some(&[QueryKind::Construct, QueryKind::Describe]))
    }

    #[pyo3(signature = (bindings = None, *, base_iri = None, prefixes = None, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, batch_rows = 4096, batch_bytes = 1048576, allow_materialization = true))]
    #[allow(clippy::too_many_arguments)]
    fn select_cursor<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
        base_iri: Option<String>,
        prefixes: Option<BTreeMap<String, String>>,
        default_graph: Option<Bound<'py, PyAny>>,
        named_graphs: Option<Bound<'py, PyAny>>,
        include_inferred: bool,
        timeout: Option<f64>,
        max_rows: Option<usize>,
        max_memory_bytes: Option<u64>,
        max_rows_produced: Option<u64>,
        cancel: Option<Bound<'py, PyAny>>,
        at: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
        batch_rows: usize,
        batch_bytes: usize,
        allow_materialization: bool,
    ) -> PyResult<crate::query_cursor::PyQueryCursor> {
        let args = query_args(
            base_iri.or_else(|| self.base_iri.clone()),
            self.merge_prefixes(prefixes),
            bindings,
            default_graph,
            named_graphs,
            include_inferred,
            timeout,
            max_rows,
            max_memory_bytes,
            max_rows_produced,
            cancel,
            at,
            describe,
            aggregate_errors,
        );
        let ds = self.owner.borrow(py).ds_for_write(py)?;
        let (mut opts, at) = query_options(&args)?;
        self.validate_bindings(py, &opts)?;
        apply_defaults(&mut opts, &ds.query_options(), &args)?;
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
                        deadline: opts.timeout.map(|t| Instant::now() + t),
                    };
                    ds.store().snapshot_at(&at, &history)?.0
                }
            };
            sparkles::sparql::select_cursor(snapshot, &query, &opts, &cursor_opts)
        })?;
        crate::query_cursor::PyQueryCursor::new(cursor, cancel).py(py)
    }

    #[pyo3(signature = (bindings = None, *, base_iri = None, prefixes = None, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, batch_rows = 4096, batch_bytes = 1048576, allow_materialization = true))]
    #[allow(clippy::too_many_arguments)]
    fn graph_cursor<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
        base_iri: Option<String>,
        prefixes: Option<BTreeMap<String, String>>,
        default_graph: Option<Bound<'py, PyAny>>,
        named_graphs: Option<Bound<'py, PyAny>>,
        include_inferred: bool,
        timeout: Option<f64>,
        max_rows: Option<usize>,
        max_memory_bytes: Option<u64>,
        max_rows_produced: Option<u64>,
        cancel: Option<Bound<'py, PyAny>>,
        at: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
        batch_rows: usize,
        batch_bytes: usize,
        allow_materialization: bool,
    ) -> PyResult<crate::query_cursor::PyGraphCursor> {
        let args = query_args(
            base_iri.or_else(|| self.base_iri.clone()),
            self.merge_prefixes(prefixes),
            bindings,
            default_graph,
            named_graphs,
            include_inferred,
            timeout,
            max_rows,
            max_memory_bytes,
            max_rows_produced,
            cancel,
            at,
            describe,
            aggregate_errors,
        );
        let ds = self.owner.borrow(py).ds_for_write(py)?;
        let (mut opts, at) = query_options(&args)?;
        self.validate_bindings(py, &opts)?;
        apply_defaults(&mut opts, &ds.query_options(), &args)?;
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
                        deadline: opts.timeout.map(|t| Instant::now() + t),
                    };
                    ds.store().snapshot_at(&at, &history)?.0
                }
            };
            sparkles::sparql::graph_cursor(snapshot, &query, &opts, &cursor_opts)
        })?;
        crate::query_cursor::PyGraphCursor::new(cursor, cancel).py(py)
    }

    #[pyo3(signature = (bindings = None, *, base_iri = None, prefixes = None, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, batch_rows = 4096, batch_bytes = 1048576, allow_materialization = true))]
    #[allow(clippy::too_many_arguments)]
    fn cursor<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
        base_iri: Option<String>,
        prefixes: Option<BTreeMap<String, String>>,
        default_graph: Option<Bound<'py, PyAny>>,
        named_graphs: Option<Bound<'py, PyAny>>,
        include_inferred: bool,
        timeout: Option<f64>,
        max_rows: Option<usize>,
        max_memory_bytes: Option<u64>,
        max_rows_produced: Option<u64>,
        cancel: Option<Bound<'py, PyAny>>,
        at: Option<Bound<'py, PyAny>>,
        describe: Option<Bound<'py, PyAny>>,
        aggregate_errors: Option<String>,
        batch_rows: usize,
        batch_bytes: usize,
        allow_materialization: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        match self.kind {
            "select" => Ok(self
                .select_cursor(
                    py,
                    bindings,
                    base_iri,
                    prefixes,
                    default_graph,
                    named_graphs,
                    include_inferred,
                    timeout,
                    max_rows,
                    max_memory_bytes,
                    max_rows_produced,
                    cancel,
                    at,
                    describe,
                    aggregate_errors,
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
                    base_iri,
                    prefixes,
                    default_graph,
                    named_graphs,
                    include_inferred,
                    timeout,
                    max_rows,
                    max_memory_bytes,
                    max_rows_produced,
                    cancel,
                    at,
                    describe,
                    aggregate_errors,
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
