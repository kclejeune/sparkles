//! Shared SPARQL query and DESCRIBE argument parsing for datasets and transactions.

use crate::errors::{EngineResult, invalid};
use crate::results::{PyQuerySolutions, PyQueryTriples};
use crate::terms::{PyVariable, iri_from_py, term_from_py};
use crate::{admin, interrupt};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};
use sparkles::history::At;
use sparkles::outbound::Allow;
use sparkles::sparql::describe::{DescribeMode, DescribeOptions};
use sparkles::sparql::{QueryKind, QueryOptions, QueryResult};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Per-handle settings for remote queries. Never apply these to UPDATE or LOAD.
#[derive(Clone, Default)]
pub(crate) struct ServiceOptions {
    enabled: bool,
    hosts: Option<Vec<Allow>>,
    private: bool,
}

impl ServiceOptions {
    pub(crate) fn with_overrides(
        &self,
        enabled: Option<bool>,
        hosts: Option<Vec<String>>,
        private: Option<bool>,
    ) -> PyResult<Self> {
        let hosts = match hosts {
            None => self.hosts.clone(),
            Some(entries) => {
                let mut hosts = Vec::with_capacity(entries.len());
                for entry in entries {
                    let host = match entry
                        .parse::<Allow>()
                        .map_err(pyo3::exceptions::PyValueError::new_err)?
                    {
                        // Network grants bypass address checks and admit DNS aliases.
                        Allow::Net(net) if !entry.contains('/') => {
                            Allow::Host(net.addr().to_string())
                        }
                        Allow::Net(_) => {
                            return Err(pyo3::exceptions::PyValueError::new_err(
                                "service_allowlist expects hosts, not CIDR networks",
                            ));
                        }
                        name => name,
                    };
                    if let Some(defaults) = &self.hosts
                        && !defaults.contains(&host)
                    {
                        return Err(pyo3::exceptions::PyValueError::new_err(
                            "service_allowlist must be a subset of the dataset's allowlist",
                        ));
                    }
                    hosts.push(host);
                }
                Some(hosts)
            }
        };
        Ok(Self {
            enabled: enabled.unwrap_or(self.enabled),
            hosts,
            private: private.unwrap_or(self.private),
        })
    }

    pub(crate) fn apply(&self, opts: &mut QueryOptions) {
        // Core treats a disabled endpoint as a suppressible failure under SILENT.
        // Use its mandatory permission check so even SILENT raises ServiceError.
        opts.allow_service = true;
        opts.forbid_service = !self.enabled || self.hosts.as_ref().is_some_and(Vec::is_empty);
        if !opts.forbid_service {
            opts.outbound.allow_private = self.private;
            opts.outbound.allow = self.hosts.clone().unwrap_or_default();
            // An explicit cache: SERVICE must not reuse a less restricted call.
            opts.service_scope = Some(format!("python:{}:{:?}", self.private, self.hosts).into());
        }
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
