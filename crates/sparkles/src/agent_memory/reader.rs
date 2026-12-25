//! Transport-free snapshot/evidence [`Reader`] and argument-parsing helpers for
//! agent-memory operations.

use super::error::{ErrorContext, ToolError};
use crate::Dataset;
use crate::error::{Budget, BudgetKind, Error};
use crate::history::At;
use crate::sparql::pool::PoolGrant;
use crate::sparql::{self, QueryOptions};
use crate::store::Snapshot;
use crate::task::Cancellation;
use oxrdf::{BlankNode, NamedNode, Term};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
pub const RDF_REIFIES: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies";
pub const RDFS_SUBCLASS: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
pub const SKOS_ALT: &str = "http://www.w3.org/2004/02/skos/core#altLabel";
pub const SKOS_EXACT: &str = "http://www.w3.org/2004/02/skos/core#exactMatch";
pub const OWL_SAME_AS: &str = "http://www.w3.org/2002/07/owl#sameAs";
pub const PROV: &str = "http://www.w3.org/ns/prov#";
pub const SPK: &str = "urn:x-sparkles:";
/// The name grants and Jena give the default graph.
pub const DEFAULT_GRAPH: &str = "urn:x-arq:DefaultGraph";

/// The reciprocal rank fusion constant (Cormack et al.), as `spk:hybridSearch` uses.
pub const RRF_K: f64 = crate::rank::RRF_K;

/// Physical backing of a [`Reader`]: either an ordinary snapshot or a bound evidence view.
pub enum ReaderSource {
    Snapshot(Arc<Snapshot>),
    Evidence {
        view: crate::store::BoundEvidenceView,
        ds: Dataset,
    },
}

/// The rows of [`Reader::rows_capped`].
#[must_use = "a truncated read is not the whole answer"]
pub struct Capped {
    pub rows: Vec<Vec<Option<Term>>>,
    /// whether the query has more rows than the cap
    pub truncated: bool,
}

/// Rows [`Reader::each_row`] decodes at once.
const PAGE_ROWS: usize = 1024;

/// The admission and the stop conditions of what one operation keeps between its
/// queries. Each query answers for its own memory only while its result is alive, so an
/// operation that collects rows of many queries, or builds an update from them, accounts
/// for the collection here. The bytes count against the caller's memory limit and the
/// server's pool until this value drops.
pub struct Kept {
    grant: Option<Arc<PoolGrant>>,
    limit: Option<u64>,
    used: u64,
    deadline: Instant,
    cancel: Option<Arc<AtomicBool>>,
    cancellation: Option<Cancellation>,
}

impl Kept {
    /// The bytes a collection entry takes beside its text.
    pub const ENTRY: u64 = 128;

    /// Fails once the call is cancelled or its deadline has passed.
    pub fn check(&self) -> Result<(), Error> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(Error::Cancelled);
        }
        if let Some(c) = &self.cancellation {
            c.check()?;
        }
        remaining(self.deadline).map(|_| ())
    }

    /// Account for `bytes` more, before they are kept. A refusal accounts for nothing.
    pub fn keep(&mut self, bytes: u64) -> Result<(), Error> {
        self.check()?;
        let requested = self.used.saturating_add(bytes);
        if let Some(limit) = self.limit
            && requested > limit
        {
            return Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::Memory,
                limit,
                requested,
            }));
        }
        if let Some(grant) = &self.grant {
            grant.charge(bytes)?;
        }
        self.used = requested;
        Ok(())
    }

    /// [`keep`](Self::keep) one entry with `text` bytes of text.
    pub fn keep_text(&mut self, text: usize) -> Result<(), Error> {
        self.keep((text as u64).saturating_add(Self::ENTRY))
    }

    /// [`keep`](Self::keep) copies of `terms`.
    pub fn keep_terms(&mut self, terms: &[&Term]) -> Result<(), Error> {
        let bytes = terms.iter().fold(0u64, |sum, t| {
            sum.saturating_add(sparql::output::term_bytes(t).unwrap_or(u64::MAX))
        });
        self.keep(bytes.saturating_add(Self::ENTRY))
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        if let Some(grant) = &self.grant {
            grant.release(self.used);
        }
    }
}

/// One snapshot or bound evidence view read as the caller: the call's query options
/// (the caller's view, its budgets and deadline) and whether materialized inferences
/// take part.
pub struct Reader {
    source: ReaderSource,
    pub opts: QueryOptions,
    pub deadline: Instant,
    pub reasoning: bool,
}

impl Reader {
    /// Probe each graph once. With a query-time provider only the default
    /// overlay may expose materialization, and only when auto selects it.
    pub fn for_probes(
        snap: Arc<Snapshot>,
        mut opts: QueryOptions,
        deadline: Instant,
        reasoning: bool,
    ) -> Self {
        opts.union_default_graph = Some(false);
        if !opts
            .reasoning
            .as_ref()
            .is_some_and(|provider| provider.auto())
        {
            opts.default_graph_extra.clear();
        }
        let named_inferences = reasoning && opts.reasoning.is_none();
        Self::from_snapshot(snap, opts, deadline, named_inferences)
    }

    pub fn from_snapshot(
        snap: Arc<Snapshot>,
        opts: QueryOptions,
        deadline: Instant,
        reasoning: bool,
    ) -> Self {
        Self {
            source: ReaderSource::Snapshot(snap),
            opts,
            deadline,
            reasoning,
        }
    }

    pub fn from_evidence(
        view: crate::store::BoundEvidenceView,
        ds: Dataset,
        opts: QueryOptions,
        deadline: Instant,
        reasoning: bool,
    ) -> Self {
        Self {
            source: ReaderSource::Evidence { view, ds },
            opts,
            deadline,
            reasoning,
        }
    }

    /// The underlying snapshot for tools that opened an ordinary snapshot reader.
    pub fn snap(&self) -> &Arc<Snapshot> {
        match &self.source {
            ReaderSource::Snapshot(snap) => snap,
            ReaderSource::Evidence { .. } => {
                panic!("evidence-backed reader does not expose a raw Snapshot")
            }
        }
    }

    /// Commit sequence reflected by this reader.
    pub fn commit(&self) -> u64 {
        match &self.source {
            ReaderSource::Snapshot(snap) => snap.commit,
            ReaderSource::Evidence { view, .. } => view.commit().seq,
        }
    }

    /// The query options with the remaining time as their timeout.
    pub fn timed(&self) -> Result<QueryOptions, Error> {
        let mut opts = self.opts.clone();
        opts.timeout = Some(remaining(self.deadline)?);
        Ok(opts)
    }

    pub fn execute(&self, q: &str, mut opts: QueryOptions) -> Result<sparql::QueryResult, Error> {
        match &self.source {
            ReaderSource::Snapshot(snap) => sparql::query(snap.clone(), q, &opts),
            ReaderSource::Evidence { view, ds } => {
                if opts.graphs.is_none() {
                    opts.graphs = Some(Arc::new(crate::access::GraphAccess::all()));
                }
                sparql::query_source(view.read_source(), ds.store(), q, &opts)
            }
        }
    }

    /// Open a streaming SELECT cursor over this reader's snapshot or bound evidence view.
    pub fn select_cursor(
        &self,
        q: &str,
        cursor_opts: &sparql::CursorOptions,
    ) -> Result<sparql::QueryCursor, Error> {
        let mut opts = self.timed()?;
        opts.aggregate_errors = Some(crate::sparql::AggregateErrors::Sparkles);
        match &self.source {
            ReaderSource::Snapshot(snap) => {
                sparql::select_cursor(snap.clone(), q, &opts, cursor_opts)
            }
            ReaderSource::Evidence { view, ds } => {
                if opts.graphs.is_none() {
                    opts.graphs = Some(Arc::new(crate::access::GraphAccess::all()));
                }
                sparql::select_source_cursor(view.read_source(), ds.store(), q, &opts, cursor_opts)
            }
        }
    }

    /// The physical backing of this reader (snapshot or bound evidence view).
    pub fn source(&self) -> &ReaderSource {
        &self.source
    }

    /// Read the SHACL constraints layer at this reader's snapshot or evidence view
    /// without opening live `HEAD`.
    pub fn constraints(
        &self,
        ds: &Dataset,
        view: Option<&crate::access::GraphAccess>,
    ) -> Result<Option<crate::schema::ConstraintsLayer>, Error> {
        let shapes = crate::handles::ShapesRequest::default();
        match &self.source {
            ReaderSource::Snapshot(snap) => ds.schema().constraints_at(snap, &shapes, view),
            ReaderSource::Evidence { view: ev, .. } => {
                ds.schema().constraints_for_evidence(ev, &shapes, view)
            }
        }
    }

    /// An empty account for what the caller keeps of this reader's rows, under the
    /// limits of the reader's queries.
    pub fn kept(&self) -> Kept {
        Kept {
            grant: self.opts.grant.clone().or_else(|| {
                self.opts
                    .pool
                    .as_ref()
                    .map(|pool| Arc::new(pool.empty_grant()))
            }),
            limit: self.opts.max_memory_bytes,
            used: 0,
            deadline: self.deadline,
            cancel: self.opts.cancel.clone(),
            cancellation: self.opts.cancellation.clone(),
        }
    }

    /// Call `each` with every row of a SELECT query with `bindings` substituted. The rows
    /// are decoded a page at a time and not kept. `each` accounts in `kept` for what it
    /// keeps of them, and the read stops at its first error.
    pub fn each_row(
        &self,
        q: &str,
        bindings: Vec<(String, Term)>,
        kept: &mut Kept,
        mut each: impl FnMut(&mut Kept, &[Option<Term>]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        kept.check()?;
        let mut opts = self.timed()?;
        opts.initial_bindings = bindings;
        opts.aggregate_errors = Some(crate::sparql::AggregateErrors::Sparkles);
        let result = self.execute(q, opts)?;
        let total = result.len();
        let mut start = 0;
        while start < total {
            let end = total.min(start + PAGE_ROWS);
            let page = result.rows_range(start..end)?;
            for row in page.iter() {
                kept.check()?;
                each(kept, row.values())?;
            }
            start = end;
        }
        Ok(())
    }

    /// The rows of a SELECT query with `bindings` substituted, under the remaining time.
    pub fn rows(
        &self,
        q: &str,
        bindings: Vec<(String, Term)>,
    ) -> Result<Vec<Vec<Option<Term>>>, Error> {
        let mut opts = self.timed()?;
        opts.initial_bindings = bindings;
        self.rows_with(q, opts)
    }

    /// [`rows`](Self::rows) of `q`, which ends without a `LIMIT`, cut to `limit` rows. It
    /// reads one row more, so the caller learns whether the cap left rows out.
    pub fn rows_capped(
        &self,
        q: &str,
        bindings: Vec<(String, Term)>,
        limit: usize,
    ) -> Result<Capped, Error> {
        let mut rows = self.rows(&format!("{q} LIMIT {}", limit.saturating_add(1)), bindings)?;
        let truncated = rows.len() > limit;
        rows.truncate(limit);
        Ok(Capped { rows, truncated })
    }

    /// A FILTER or VALUES join outside a property function runs after its
    /// top-k. Narrow the input dataset before either ranking starts.
    pub fn search_rows(
        &self,
        q: &str,
        graphs: &[NamedNode],
    ) -> Result<Vec<Vec<Option<Term>>>, Error> {
        let mut opts = self.timed()?;
        opts.exclude_inferred_from_search = !self.reasoning;
        if !graphs.is_empty() {
            for graph in graphs {
                if graph.as_str() == DEFAULT_GRAPH {
                    opts.default_graph_uris.push(DEFAULT_GRAPH.to_owned());
                } else {
                    opts.named_graph_uris.push(graph.as_str().to_owned());
                }
            }
        }
        self.rows_with(q, opts)
    }

    fn rows_with(&self, q: &str, mut opts: QueryOptions) -> Result<Vec<Vec<Option<Term>>>, Error> {
        opts.aggregate_errors = Some(crate::sparql::AggregateErrors::Sparkles);
        Ok(self
            .execute(q, opts)?
            .rows()?
            .iter()
            .map(|row| row.values().to_vec())
            .collect())
    }

    /// An ASK query with `bindings` substituted.
    pub fn ask(&self, q: &str, bindings: Vec<(String, Term)>) -> Result<bool, Error> {
        let mut opts = self.opts.clone();
        opts.timeout = Some(remaining(self.deadline)?);
        opts.initial_bindings = bindings;
        Ok(self.execute(q, opts)?.boolean)
    }

    /// `pattern` in every graph of the view, with `?g` bound to the graph.
    pub fn quads(&self, pattern: &str, graphs: &[NamedNode]) -> String {
        self.quads_in(pattern, graphs, "g")
    }

    /// [`quads`](Self::quads) with the graph in `?<var>`.
    pub fn quads_in(&self, pattern: &str, graphs: &[NamedNode], var: &str) -> String {
        let mut out = String::new();
        if !graphs.is_empty() {
            out.push_str(&format!("VALUES ?{var} {{ "));
            for g in graphs {
                out.push_str(&g.to_string());
                out.push(' ');
            }
            out.push_str("} ");
        }
        out.push_str(&format!(
            "{{ {{ {pattern} }} BIND(<{DEFAULT_GRAPH}> AS ?{var}) }} UNION {{ GRAPH ?{var} {{ {pattern} }}"
        ));
        if !self.reasoning {
            out.push_str(&format!(
                " FILTER(?{var} != <{}>)",
                sparkles_core::INFERRED_GRAPH
            ));
        }
        out.push_str(" }");
        out
    }
}

/// `ASK` whether `?t` occurs in a triple of the reader's view, as subject, predicate or
/// object.
pub fn exists_term(r: &Reader) -> String {
    format!(
        "ASK {{ {{ {} }} UNION {{ {} }} UNION {{ {} }} }}",
        r.quads("?t ?p ?o", &[]),
        r.quads("?s ?p ?t", &[]),
        r.quads("?s ?t ?o", &[]),
    )
}

/// A term of a `VALUES` block, serialized by oxrdf (validated and escaped).
pub fn values_term(t: &Term) -> Option<String> {
    match t {
        Term::NamedNode(n) => Some(n.to_string()),
        Term::Literal(l) => Some(l.to_string()),
        _ => None,
    }
}

/// `text` as a literal part of a SPARQL `REGEX` pattern.
pub fn regex_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(
            c,
            '.' | '+' | '*' | '?' | '^' | '$' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `VALUES ?v { … }` of IRIs.
pub fn values_iris<'a>(var: &str, iris: impl IntoIterator<Item = &'a NamedNode>) -> String {
    let mut s = format!("VALUES ?{var} {{ ");
    for i in iris {
        s.push_str(&i.to_string());
        s.push(' ');
    }
    s.push('}');
    s
}

/// The named node of an IRI string (from the store or a validated argument).
pub fn iri(s: &str) -> NamedNode {
    NamedNode::new_unchecked(s)
}

/// Deserialize a JSON argument object.
pub fn parse<T: DeserializeOwned>(args: Map<String, Value>) -> Result<T, ToolError> {
    serde_json::from_value(Value::Object(args))
        .map_err(|e| ToolError::bad_argument(format!("invalid arguments: {e}")))
}

/// `name` within `min..=max` (default `default`).
pub fn bounded(
    name: &str,
    v: Option<u64>,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, ToolError> {
    let v = v.unwrap_or(default);
    if v < min {
        return Err(ToolError::bad_argument(format!("{name} must be ≥ {min}")));
    }
    if v > max {
        return Err(ToolError::bad_argument(format!("{name} must be ≤ {max}")));
    }
    Ok(v)
}

/// Parse `atCommit` / `at` revision selector.
pub fn selector(at_commit: Option<u64>, at: Option<&Value>) -> Result<Option<At>, ToolError> {
    const FORMS: &str =
        "at is a commit number, or a string: commit:N, time:<RFC 3339>, snapshot:<name> or head";
    match (at_commit, at) {
        (Some(_), Some(_)) => Err(ToolError::bad_argument("give at or atCommit, not both")),
        (Some(c), None) => Ok(Some(At::Commit(c))),
        (None, None) => Ok(None),
        (None, Some(Value::Number(n))) => n
            .as_u64()
            .map(|c| Some(At::Commit(c)))
            .ok_or_else(|| ToolError::bad_argument(FORMS)),
        (None, Some(Value::String(s))) => s
            .trim()
            .parse::<At>()
            .map(Some)
            .map_err(|e| ToolError::bad_argument(e.to_string())),
        (None, Some(_)) => Err(ToolError::bad_argument(FORMS)),
    }
}

/// The remaining time until `deadline` (`Error::Timeout` once it has passed).
pub fn remaining(deadline: Instant) -> Result<Duration, Error> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(Error::Timeout)
}

/// The prefixes of a dataset: the well-known ones and those set on the dataset.
pub fn dataset_prefixes(ds: &Dataset) -> BTreeMap<String, String> {
    let mut p = crate::io::standard_prefixes();
    p.extend(ds.store().prefixes());
    p
}

/// An IRI argument: `<iri>`, a full IRI, a prefixed name, or (when allowed) a blank node
/// label of this store (`_:b…`).
pub fn parse_iri(
    s: &str,
    prefixes: &BTreeMap<String, String>,
    allow_bnode: bool,
) -> Result<Term, ToolError> {
    let s = s.trim();
    let bad =
        |e: &dyn std::fmt::Display| ToolError::bad_argument(format!("invalid IRI '{s}': {e}"));
    if let Some(label) = s.strip_prefix("_:") {
        if !allow_bnode {
            return Err(bad(&"blank nodes are not allowed here"));
        }
        if crate::store::parse_bnode_label(label).is_none() {
            return Err(bad(
                &"not a blank node label of this dataset (use one from an earlier result)",
            ));
        }
        return BlankNode::new(label)
            .map(Term::BlankNode)
            .map_err(|e| bad(&e));
    }
    if let Some(inner) = s.strip_prefix('<').and_then(|i| i.strip_suffix('>')) {
        return NamedNode::new(inner)
            .map(Term::NamedNode)
            .map_err(|e| bad(&e));
    }
    if let Some((pfx, local)) = s.split_once(':')
        && !local.starts_with("//")
        && let Some(ns) = prefixes.get(pfx)
    {
        return NamedNode::new(format!("{ns}{local}"))
            .map(Term::NamedNode)
            .map_err(|e| bad(&e));
    }
    NamedNode::new(s).map(Term::NamedNode).map_err(|e| bad(&e))
}

/// An IRI argument that must be a named node.
pub fn iri_arg(
    s: &str,
    prefixes: &BTreeMap<String, String>,
    what: &str,
) -> Result<NamedNode, ToolError> {
    match parse_iri(s, prefixes, false)? {
        Term::NamedNode(n) => Ok(n),
        _ => Err(ToolError::bad_argument(format!("{what} must be IRIs"))),
    }
}

/// The local name of an IRI: what follows its last `#`, `/` or `:`.
pub fn local_name(iri: &str) -> &str {
    let i = iri.rfind(['#', '/', ':']).map_or(0, |i| i + 1);
    &iri[i..]
}

/// The graphs argument of `link_entities` and `recall`: at most 20 IRIs, or `default`.
pub fn graphs_arg(
    graphs: Option<&[String]>,
    prefixes: &BTreeMap<String, String>,
) -> Result<Vec<NamedNode>, ToolError> {
    let Some(graphs) = graphs else {
        return Ok(Vec::new());
    };
    if graphs.len() > 20 {
        return Err(ToolError::bad_argument("at most 20 graphs"));
    }
    if graphs.is_empty() {
        return Err(ToolError::bad_argument(
            "graphs must name at least one graph; leave it out to read every graph",
        ));
    }
    graphs
        .iter()
        .map(|g| match g.trim() {
            "default" => Ok(iri(DEFAULT_GRAPH)),
            g => iri_arg(g, prefixes, "graphs"),
        })
        .collect()
}

/// Parse a recency half-life such as `90d`, `12h`, `2w`, `1y` into days.
pub fn duration_days(s: &str) -> Option<f64> {
    let s = s.trim();
    let unit = s.chars().last()?;
    let n: f64 = s[..s.len() - unit.len_utf8()].trim().parse().ok()?;
    let per_day = match unit {
        's' => 86_400.0,
        'm' => 1_440.0,
        'h' => 24.0,
        'd' => 1.0,
        'w' => 1.0 / 7.0,
        'y' => 1.0 / 365.0,
        _ => return None,
    };
    let days = n / per_day;
    (days.is_finite() && days > 0.0).then_some(days)
}

/// Days since an `xsd:dateTime` lexical form, or `None` when it does not parse.
pub fn age_days(t: &str, now: chrono::DateTime<chrono::Utc>) -> Option<f64> {
    let at = chrono::DateTime::parse_from_rfc3339(t).ok()?;
    Some(((now - at.with_timezone(&chrono::Utc)).num_seconds().max(0) as f64) / 86400.0)
}

/// Whether a term is a vector literal, which no tool shows.
pub fn is_vector(t: &Term) -> bool {
    matches!(t, Term::Literal(l) if crate::vector::is_datatype(l.datatype().as_str()))
}

/// A JSON number rounded to 6 decimals (never NaN or infinite).
pub fn score_json(x: f64) -> serde_json::Value {
    if !x.is_finite() {
        return serde_json::Value::Null;
    }
    let r = (x * 1e6).round() / 1e6;
    serde_json::Number::from_f64(r).map_or(serde_json::Value::Null, serde_json::Value::Number)
}

/// Bound structured evidence without allocating a second serialized response.
pub fn evidence_bytes(value: &Value, limit: usize, ctx: &ErrorContext) -> Result<(), ToolError> {
    struct Limited {
        remaining: usize,
    }
    impl std::io::Write for Limited {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.remaining {
                return Err(std::io::Error::other("evidence result byte limit"));
            }
            self.remaining -= bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Limited { remaining: limit }, value).map_err(|_| {
        ctx.engine(Error::BudgetExceeded(crate::error::Budget {
            kind: crate::error::BudgetKind::ResultBytes,
            limit: limit as u64,
            requested: (limit as u64).saturating_add(1),
        }))
    })
}
