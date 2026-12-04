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

fn inspect_sse(sse: &str, original: &str) -> QueryMetadata {
    let tokens = tokenize_sse(sse);
    let mut parameters = Vec::new();
    let mut seen_params = HashSet::new();
    for tok in &tokens {
        if let SseTok::Var(name) = tok
            && seen_params.insert(name.clone())
        {
            parameters.push(name.clone());
        }
    }

    let (kind, mut variables) = inspect_outer_form(&tokens);
    if kind == "select" && is_outer_select_star(original) && variables.len() > 1 {
        reorder_select_star(original, &mut variables);
    }

    QueryMetadata {
        kind,
        variables,
        parameters,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum SseTok {
    LParen,
    RParen,
    Var(String),
    Atom(String),
}

fn tokenize_sse(sse: &str) -> Vec<SseTok> {
    let mut out = Vec::new();
    let mut chars = sse.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch.is_whitespace() {
            continue;
        }
        match ch {
            '(' => out.push(SseTok::LParen),
            ')' => out.push(SseTok::RParen),
            '<' => {
                let rest = &sse[idx..];
                let op_len = if out.last() == Some(&SseTok::LParen) {
                    if rest.starts_with("<=")
                        && rest[2..]
                            .starts_with(|c: char| c.is_ascii_whitespace() || c == '(' || c == ')')
                    {
                        Some(2)
                    } else if rest[1..]
                        .starts_with(|c: char| c.is_ascii_whitespace() || c == '(' || c == ')')
                    {
                        Some(1)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(len) = op_len {
                    if len == 2 {
                        chars.next();
                    }
                    out.push(SseTok::Atom(sse[idx..idx + len].to_owned()));
                } else {
                    let mut end = idx + ch.len_utf8();
                    for (j, c) in chars.by_ref() {
                        end = j + c.len_utf8();
                        if c == '>' {
                            break;
                        }
                    }
                    out.push(SseTok::Atom(sse[idx..end].to_owned()));
                }
            }
            '"' => {
                let mut end = idx + ch.len_utf8();
                let mut escaped = false;
                for (j, c) in chars.by_ref() {
                    end = j + c.len_utf8();
                    if escaped {
                        escaped = false;
                        continue;
                    }
                    if c == '\\' {
                        escaped = true;
                        continue;
                    }
                    if c == '"' {
                        break;
                    }
                }
                while let Some(&(_, next)) = chars.peek() {
                    if next.is_whitespace() || next == '(' || next == ')' {
                        break;
                    }
                    if next == '<' {
                        for (j, c) in chars.by_ref() {
                            end = j + c.len_utf8();
                            if c == '>' {
                                break;
                            }
                        }
                    } else if let Some((j, c)) = chars.next() {
                        end = j + c.len_utf8();
                    }
                }
                out.push(SseTok::Atom(sse[idx..end].to_owned()));
            }
            '?' => {
                let start = idx + ch.len_utf8();
                let mut end = start;
                while let Some(&(j, next)) = chars.peek() {
                    if next.is_whitespace() || next == '(' || next == ')' {
                        break;
                    }
                    end = j + next.len_utf8();
                    chars.next();
                }
                if end > start {
                    out.push(SseTok::Var(sse[start..end].to_owned()));
                } else {
                    out.push(SseTok::Atom("?".to_owned()));
                }
            }
            _ => {
                let mut end = idx + ch.len_utf8();
                while let Some(&(j, next)) = chars.peek() {
                    if next.is_whitespace() || next == '(' || next == ')' {
                        break;
                    }
                    end = j + next.len_utf8();
                    chars.next();
                }
                out.push(SseTok::Atom(sse[idx..end].to_owned()));
            }
        }
    }
    out
}

fn skip_sexp(tokens: &[SseTok], pos: usize) -> usize {
    match tokens.get(pos) {
        None => pos,
        Some(SseTok::LParen) => {
            let mut depth = 1usize;
            let mut i = pos + 1;
            while i < tokens.len() && depth > 0 {
                match tokens[i] {
                    SseTok::LParen => depth += 1,
                    SseTok::RParen => depth -= 1,
                    _ => {}
                }
                i += 1;
            }
            i
        }
        Some(_) => pos + 1,
    }
}

fn inspect_outer_form(tokens: &[SseTok]) -> (&'static str, Vec<String>) {
    let mut pos = 0usize;
    loop {
        if tokens.get(pos) != Some(&SseTok::LParen) {
            break;
        }
        match tokens.get(pos + 1) {
            Some(SseTok::Atom(head)) if head == "base" => {
                pos = skip_sexp(tokens, pos + 2);
            }
            Some(SseTok::Atom(head)) if head == "dataset" => {
                pos = skip_sexp(tokens, pos + 2);
            }
            _ => break,
        }
    }

    if tokens.get(pos) != Some(&SseTok::LParen) {
        return ("select", Vec::new());
    }
    match tokens.get(pos + 1) {
        Some(SseTok::Atom(head)) if head == "construct" => return ("construct", Vec::new()),
        Some(SseTok::Atom(head)) if head == "describe" => return ("describe", Vec::new()),
        Some(SseTok::Atom(head)) if head == "ask" => return ("ask", Vec::new()),
        _ => {}
    }

    loop {
        if tokens.get(pos) != Some(&SseTok::LParen) {
            return ("select", Vec::new());
        }
        match tokens.get(pos + 1) {
            Some(SseTok::Atom(head)) if head == "project" => {
                let mut vars = Vec::new();
                if tokens.get(pos + 2) == Some(&SseTok::LParen) {
                    let mut i = pos + 3;
                    while i < tokens.len() && tokens[i] != SseTok::RParen {
                        if let SseTok::Var(name) = &tokens[i] {
                            vars.push(name.clone());
                        }
                        i += 1;
                    }
                }
                return ("select", vars);
            }
            Some(SseTok::Atom(head)) if head == "distinct" || head == "reduced" => {
                pos += 2;
            }
            Some(SseTok::Atom(head)) if head == "slice" => {
                let after_start = skip_sexp(tokens, pos + 2);
                pos = skip_sexp(tokens, after_start);
            }
            Some(SseTok::Atom(head)) if head == "order" => {
                pos = skip_sexp(tokens, pos + 2);
            }
            _ => return ("select", Vec::new()),
        }
    }
}

fn is_outer_select_star(original: &str) -> bool {
    let mut rest = skip_ws_and_comments(original);
    loop {
        if let Some(after) = strip_keyword(rest, "BASE") {
            let after = skip_ws_and_comments(after);
            rest = skip_ws_and_comments(skip_iri(after));
        } else if let Some(after) = strip_keyword(rest, "PREFIX") {
            let after = skip_ws_and_comments(after);
            let Some(colon) = after.find(':') else {
                return false;
            };
            let after_colon = skip_ws_and_comments(&after[colon + 1..]);
            rest = skip_ws_and_comments(skip_iri(after_colon));
        } else {
            break;
        }
    }
    let Some(after_select) = strip_keyword(rest, "SELECT") else {
        return false;
    };
    let mut after = skip_ws_and_comments(after_select);
    if let Some(a) = strip_keyword(after, "DISTINCT") {
        after = skip_ws_and_comments(a);
    } else if let Some(a) = strip_keyword(after, "REDUCED") {
        after = skip_ws_and_comments(a);
    }
    after.starts_with('*')
}

fn skip_ws_and_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if s.starts_with('#') {
            match s.find('\n') {
                Some(nl) => s = &s[nl + 1..],
                None => return "",
            }
        } else {
            return s;
        }
    }
}

fn skip_iri(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix('<')
        && let Some(end) = rest.find('>')
    {
        return &rest[end + 1..];
    }
    s
}

fn strip_keyword<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let head = s.get(..kw.len())?;
    if !head.eq_ignore_ascii_case(kw) {
        return None;
    }
    let rest = &s[kw.len()..];
    if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        return None;
    }
    Some(rest)
}

fn reorder_select_star(original: &str, vars: &mut [String]) {
    let pos = |v: &str| {
        [format!("?{v}"), format!("${v}")]
            .iter()
            .filter_map(|pat| {
                original
                    .match_indices(pat.as_str())
                    .find(|(i, _)| {
                        !original[i + pat.len()..]
                            .starts_with(|c: char| c.is_alphanumeric() || c == '_')
                    })
                    .map(|(i, _)| i)
            })
            .min()
            .unwrap_or(usize::MAX)
    };
    vars.sort_by_cached_key(|v| pos(v));
}

fn promote_graph_bindings(opts: &mut QueryOptions) {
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

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None))]
    #[allow(clippy::too_many_arguments)]
    fn query<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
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
            self.base_iri.clone(),
            self.fixed_prefixes(),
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

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None))]
    #[allow(clippy::too_many_arguments)]
    fn select<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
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
            self.base_iri.clone(),
            self.fixed_prefixes(),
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

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None))]
    #[allow(clippy::too_many_arguments)]
    fn ask<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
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
            self.base_iri.clone(),
            self.fixed_prefixes(),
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

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None))]
    #[allow(clippy::too_many_arguments)]
    fn construct<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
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
            self.base_iri.clone(),
            self.fixed_prefixes(),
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

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, batch_rows = 4096, batch_bytes = 1048576, allow_materialization = true))]
    #[allow(clippy::too_many_arguments)]
    fn select_cursor<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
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
            self.base_iri.clone(),
            self.fixed_prefixes(),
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
        let ds = self.owner.borrow(py).ds(py)?;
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

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, batch_rows = 4096, batch_bytes = 1048576, allow_materialization = true))]
    #[allow(clippy::too_many_arguments)]
    fn graph_cursor<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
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
            self.base_iri.clone(),
            self.fixed_prefixes(),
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
        let ds = self.owner.borrow(py).ds(py)?;
        let (mut opts, at) = query_options(&args)?;
        self.validate_bindings(py, &opts)?;
        apply_defaults(&mut opts, &ds.query_options(), &args)?;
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
                        deadline: opts.timeout.map(|t| Instant::now() + t),
                    };
                    ds.store().snapshot_at(&at, &history)?.0
                }
            };
            sparkles::sparql::graph_cursor(snapshot, &query, &opts, &cursor_opts)
        })?;
        crate::query_cursor::PyGraphCursor::new(cursor, cancel).py(py)
    }

    #[pyo3(signature = (bindings = None, *, default_graph = None, named_graphs = None, include_inferred = false, timeout = None, max_rows = None, max_memory_bytes = None, max_rows_produced = None, cancel = None, at = None, describe = None, aggregate_errors = None, batch_rows = 4096, batch_bytes = 1048576, allow_materialization = true))]
    #[allow(clippy::too_many_arguments)]
    fn cursor<'py>(
        &self,
        py: Python<'py>,
        bindings: Option<Bound<'py, PyAny>>,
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
