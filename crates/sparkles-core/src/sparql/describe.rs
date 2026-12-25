//! DESCRIBE: the description of each resource a query names or binds.
//!
//! The description is read from the query's dataset, as Jena's default handler
//! (`DescribeBNodeClosure`) reads it: from the default graph, and from each named graph
//! of the dataset on its own. Blank nodes are followed inside the graph they were found
//! in, so a closure never crosses from one named graph into another. The triples of all
//! the graphs are merged into one result graph.
//!
//! [`DescribeMode`] picks what a description holds:
//! * `cbd`, the default, is the concise bounded description of the W3C member submission
//!   (<https://www.w3.org/submissions/CBD/>): the resource's triples, the triples of the
//!   blank nodes they lead to, recursively, and the description of every reifier of an
//!   included triple. On data without reifiers it equals Jena's answer.
//! * `scbd` is the submission's symmetric description: the CBD, plus the triples whose
//!   object is the resource, followed backwards through blank-node subjects.
//! * `outgoing` is the resource's own triples and nothing else.
//!
//! Reifiers are RDF 1.2's (`?r rdf:reifies <<( s p o )>>`) and RDF 1.1's reification
//! (`?r rdf:subject s ; rdf:predicate p ; rdf:object o`). Options add the labels of the
//! IRIs the description links to, and bound its depth and its size.

use super::ctx::{Charge, Ctx, OutputCredit, OwnedCharge, PlanWarning, RetainedCharge, TermKind};
use super::extensions::{
    CallbackGuard, MAX_BATCH_BYTES, ScalarContext, ScalarError, WaitingWriters,
};
use super::plan::GraphFilter;
use super::table::Table;
use crate::error::{BudgetKind, Error, Result};
use crate::id::{Id, Tag};
use crate::index::Perm;
use crate::store::Chunk;
use crate::stored::{Catalog, ParamType};
use oxrdf::{Term, Triple};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
const SKOS_PREF_LABEL: &str = "http://www.w3.org/2004/02/skos/core#prefLabel";
/// The graph of materialized inferences, which reaches a description through the
/// default graph when reasoning is on, and is never read as a named graph.
const INFERRED_GRAPH: &str = crate::access::triples::INFERRED_GRAPH;

/// What a description of a resource holds (see the module documentation).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum DescribeMode {
    /// the concise bounded description
    #[default]
    Cbd,
    /// the symmetric concise bounded description
    Scbd,
    /// the resource's own triples
    Outgoing,
    /// A registered handler, including the query: prefix.
    Query(String),
}

impl TryFrom<String> for DescribeMode {
    type Error = Error;
    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl From<DescribeMode> for String {
    fn from(mode: DescribeMode) -> String {
        mode.name().to_owned()
    }
}

/// Supplies a CONSTRUCT for a resource. Sparkles evaluates the graph pattern
/// itself, with the outer request's snapshot, graph access and budgets.
///
/// A handler is application code, and the engine calls it as it calls a registered
/// function. Its call may not open an operation on the dataset the query reads, a panic
/// or an error fails the query, and the query's cancellation, deadline and budgets are
/// checked around each call. [`CallbackHandler`] makes a handler of a closure.
pub trait DescribeHandler: Send + Sync + std::fmt::Debug {
    fn construct(&self, mode: &str, resource: &Term) -> Result<Arc<spargebra::Query>>;

    /// [`construct`](Self::construct) with the query it runs for. A handler that works for
    /// long calls [`ScalarContext::check`], and one that allocates holds a
    /// [`ScalarContext::charge`]. A failure of either is final, whatever the handler
    /// returns afterwards.
    fn construct_in(
        &self,
        _context: &ScalarContext<'_>,
        mode: &str,
        resource: &Term,
    ) -> Result<Arc<spargebra::Query>> {
        self.construct(mode, resource)
    }
}

/// A handler that returns one checked query for every resource.
#[derive(Debug)]
pub struct StoredHandler {
    mode: String,
    query: Arc<spargebra::Query>,
}

impl StoredHandler {
    pub fn new(mode: String, query: spargebra::Query) -> Result<Self> {
        validate_handler(&query)?;
        Ok(Self {
            mode,
            query: Arc::new(query),
        })
    }
}

impl DescribeHandler for StoredHandler {
    fn construct(&self, mode: &str, _: &Term) -> Result<Arc<spargebra::Query>> {
        if self.mode != mode {
            return Err(Error::invalid("unregistered DESCRIBE mode"));
        }
        Ok(self.query.clone())
    }
}

/// The stored query that a dataset keeps for a `query:NAME` mode, looked up in the catalog
/// when a DESCRIBE first describes a resource. It holds data alone and runs no code of the
/// application, so the engine reads it outside the callback boundary. A handler that an
/// application supplies always takes its place.
#[doc(hidden)]
#[derive(Clone)]
pub struct StoredDescribe {
    mode: String,
    catalog: Arc<Catalog>,
    resolved: Arc<std::sync::OnceLock<StoredHandler>>,
}

impl std::fmt::Debug for StoredDescribe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredDescribe")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl StoredDescribe {
    /// The query of `catalog` that `mode` names with its `query:` prefix.
    pub fn new(mode: String, catalog: Arc<Catalog>) -> Self {
        Self {
            mode,
            catalog,
            resolved: Default::default(),
        }
    }

    /// The checked query, or why the catalog has none that can describe a resource.
    pub fn resolve(&self) -> Result<&StoredHandler> {
        if let Some(handler) = self.resolved.get() {
            return Ok(handler);
        }
        let name = self
            .mode
            .strip_prefix("query:")
            .ok_or_else(|| Error::invalid("invalid handler name"))?;
        let def = self
            .catalog
            .get(name, None)
            .map(|stored| stored.definition)
            .filter(|def| def.visibility.is_dataset())
            .ok_or_else(|| Error::invalid("DESCRIBE requires a dataset-visible stored query"))?;
        if def.parameters.len() != 1
            || !def
                .parameters
                .get("resource")
                .is_some_and(|p| matches!(p.kind, ParamType::Term | ParamType::Iri))
        {
            return Err(Error::invalid(
                "the handler must declare one resource parameter",
            ));
        }
        // The catalog keeps only queries that declare the prefixes they use.
        let query = super::parse_query(&def.query, None, &[])?;
        let handler = StoredHandler::new(self.mode.clone(), query)?;
        Ok(self.resolved.get_or_init(|| handler))
    }
}

type Callback =
    dyn Fn(&ScalarContext<'_>, &Term) -> std::result::Result<String, ScalarError> + Send + Sync;

/// A [`DescribeHandler`] that asks a closure for the text of each resource's CONSTRUCT.
/// The query names the resource `?resource`, which the engine binds.
pub struct CallbackHandler {
    mode: String,
    prefixes: Vec<(String, String)>,
    callback: Box<Callback>,
}

impl std::fmt::Debug for CallbackHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallbackHandler")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl CallbackHandler {
    /// The handler of the mode `query:NAME`, whose queries may use `prefixes`.
    pub fn new(
        name: &str,
        prefixes: Vec<(String, String)>,
        callback: impl Fn(&ScalarContext<'_>, &Term) -> std::result::Result<String, ScalarError>
        + Send
        + Sync
        + 'static,
    ) -> Result<Self> {
        let mode = DescribeMode::parse(&format!("query:{name}"))?;
        Ok(Self {
            mode: mode.name().to_owned(),
            prefixes,
            callback: Box::new(callback),
        })
    }

    /// The mode that selects this handler.
    pub fn mode(&self) -> DescribeMode {
        DescribeMode::Query(self.mode.clone())
    }
}

impl DescribeHandler for CallbackHandler {
    fn construct(&self, _: &str, _: &Term) -> Result<Arc<spargebra::Query>> {
        Err(Error::invalid("a DESCRIBE callback runs inside a query"))
    }

    fn construct_in(
        &self,
        context: &ScalarContext<'_>,
        mode: &str,
        resource: &Term,
    ) -> Result<Arc<spargebra::Query>> {
        if self.mode != mode {
            return Err(Error::invalid("unregistered DESCRIBE mode"));
        }
        let text = (self.callback)(context, resource).map_err(|e| match e {
            ScalarError::Expression => {
                Error::invalid("the DESCRIBE callback returned an expression error")
            }
            e => e.engine(),
        })?;
        if text.len() as u64 > MAX_BATCH_BYTES {
            return Err(Error::invalid(format!(
                "the DESCRIBE callback returned a query longer than {MAX_BATCH_BYTES} bytes"
            )));
        }
        // The text and the levels that a scan of it keeps.
        let _text = context
            .charge((text.capacity() as u64).saturating_add(spargebra::nesting::SCAN_BYTES as u64))
            .map_err(|e| e.engine())?;
        let Ok(scan) = spargebra::nesting::scan(&text) else {
            // The parser refuses the text before it builds anything.
            return super::parse_query(&text, None, &[]).map(Arc::new);
        };
        // What the parser may allocate. The caller charges the algebra it keeps.
        let bound = ParseBound::of(&text, scan, &self.prefixes);
        let _parsing = context.charge(bound.bytes).map_err(|e| e.engine())?;
        super::depth::with_parser_stack(&text, || {
            super::parse_query_with_max_resolved_iri_bytes(
                &text,
                None,
                &self.prefixes,
                bound.iri_bytes.min(MAX_BATCH_BYTES as usize),
            )
        })
        .map(Arc::new)
    }
}

/// Upper estimates of what parsing a text allocates.
struct ParseBound {
    /// the algebra, with the copies the parser makes of its terms
    bytes: u64,
    /// the IRIs that the parser resolves, which it is held to, without the prefixes
    /// that it is given
    iri_bytes: usize,
}

impl ParseBound {
    fn of(text: &str, scan: spargebra::nesting::Scan, prefixes: &[(String, String)]) -> Self {
        /// The nodes a token adds: a list item adds two triples, and the names the
        /// parser supplies, such as `rdf:first`, are short.
        const TOKEN: usize = std::mem::size_of::<spargebra::term::TriplePattern>()
            + std::mem::size_of::<spargebra::algebra::GraphPattern>();
        let bytes = text.as_bytes();
        // Tokens that touch are told apart by punctuation or by a number's end.
        let (mut tokens, mut run, mut longest) = (0usize, 0usize, 0usize);
        let mut previous = b' ';
        for &b in bytes {
            if b.is_ascii_whitespace() {
                run = 0;
            } else {
                run += 1;
                longest = longest.max(run);
                tokens += usize::from(
                    b.is_ascii_punctuation()
                        || previous.is_ascii_whitespace()
                        || previous.is_ascii_punctuation()
                        || (previous.is_ascii_digit() && !b.is_ascii_digit()),
                );
            }
            previous = b;
        }
        // A string can hold whitespace. Every string lies between the first and the last
        // quote, wherever a comment holds others.
        let quote = |b: &u8| matches!(b, b'"' | b'\'');
        if let (Some(first), Some(last)) =
            (bytes.iter().position(quote), bytes.iter().rposition(quote))
        {
            longest = longest.max(last - first + 1);
        }
        let word = |word: &[u8]| {
            bytes
                .windows(word.len())
                .filter(|w| w.eq_ignore_ascii_case(word))
                .count()
        };
        // An IRI is a local name after a namespace, which can itself be relative to the
        // base. Each BASE can extend the one before it.
        let resolved = if word(b"base") > 0 {
            text.len().saturating_add(longest.saturating_mul(2))
        } else {
            longest.saturating_mul(3)
        };
        let namespace = prefixes.iter().map(|(_, iri)| iri.len()).max().unwrap_or(0);
        let term = resolved.saturating_add(namespace);
        // A predicate or an object repeats the terms before it, so a token gives up to
        // three. The scan counts the further tokens of a path or a triple term that is
        // repeated whole. CONSTRUCT WHERE copies its pattern, and each level of nested
        // sub-selects its variables.
        let selects = word(b"select");
        let levels = match selects {
            0 => 0,
            n => n.min(scan.nesting.depth),
        };
        let copies = levels.saturating_add(1).saturating_mul(2);
        // The parser takes a copy of every prefix, whether the text uses it or not, into
        // a map that doubles as it grows, with the smaller map live beside it.
        const ENTRY: usize = 4 * (std::mem::size_of::<(String, String)>() + 1) + 32;
        let given = prefixes.iter().fold(0usize, |n, (name, iri)| {
            n.saturating_add(name.len())
                .saturating_add(iri.len())
                .saturating_add(ENTRY)
        });
        Self {
            bytes: tokens
                .saturating_mul(3)
                .saturating_add(scan.repeated)
                .saturating_mul(term.saturating_add(TOKEN))
                .saturating_mul(copies)
                .saturating_add(given) as u64,
            iri_bytes: tokens.saturating_mul(term),
        }
    }
}

/// The term of `resource` for an application's handler, charged to `input` and within the
/// byte ceiling of a callback's input.
fn handler_input(ctx: &Ctx, resource: Id, input: &Charge<'_>) -> Result<Option<Term>> {
    let Some(term) = ctx.term_checked_into(resource, input)? else {
        return Ok(None);
    };
    let bytes = super::extensions::term_bytes(&term).map_err(|e| e.engine())?;
    if bytes > MAX_BATCH_BYTES {
        return Err(Error::invalid(
            "the DESCRIBE callback's input exceeds the batch byte ceiling",
        ));
    }
    Ok(Some(term))
}

/// Ask an application's `handler` for the CONSTRUCT of `resource`, inside the callback
/// boundary: a nested operation on the query's dataset, a panic and an error all fail the
/// query, and so does a refusal that the handler caught and did not report.
fn call_handler(
    ctx: &Ctx,
    handler: &dyn DescribeHandler,
    mode: &str,
    resource: &Term,
) -> Result<Arc<spargebra::Query>> {
    ctx.check()?;
    let result = {
        // The handler may wait for a thread that asks for the writer lock of the
        // transaction around this query.
        let _waiting = WaitingWriters::enter(ctx);
        let _owner = CallbackGuard::enter(ctx)?;
        let context = ScalarContext { ctx };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handler.construct_in(&context, mode, resource)
        }))
        .unwrap_or_else(|payload| {
            // The payload's destructor is application code too, and may panic again.
            std::mem::forget(payload);
            Err(Error::invalid("the DESCRIBE callback panicked"))
        })
    };
    // Cancellation and the deadline win over what the callback made of them.
    let failed = ctx.check().err().or_else(|| {
        let failure = ctx.extension_failure.as_ref()?.lock().clone();
        failure.map(|failure| failure.engine())
    });
    match failed {
        Some(failure) => {
            if let Ok(query) = result {
                discard(query);
            }
            Err(failure)
        }
        None => result,
    }
}

/// Drop a query that a handler returned. It may nest deeper than a recursive drop can go
/// on the caller's stack.
fn discard(query: Arc<spargebra::Query>) {
    if let Some(query) = Arc::into_inner(query) {
        super::depth::discard_query(query);
    }
}

/// The last query a handler returned, checked and charged. A handler that returns one
/// shared query for every resource pays for this once.
struct Prepared<'a> {
    /// It is present until the drop, which takes it.
    query: Option<Arc<spargebra::Query>>,
    depth: usize,
    /// The bytes of the algebra, which bound those of the variable names in it.
    bytes: u64,
    charge: Charge<'a>,
}

impl<'a> Prepared<'a> {
    fn new(ctx: &'a Ctx, query: Arc<spargebra::Query>) -> Result<Self> {
        let depth = match validate_in(ctx, &query) {
            Ok(depth) => depth,
            Err(e) => {
                discard(query);
                return Err(e);
            }
        };
        // A refusal below drops this, which frees the query without recursion.
        let mut prepared = Self {
            query: Some(query),
            depth,
            bytes: 0,
            charge: ctx.charge(0)?,
        };
        let mut layout = super::checked_layout::Layout::unchecked(false);
        layout.slots::<spargebra::Query>(1)?;
        if let spargebra::Query::Construct {
            template, pattern, ..
        } = prepared.query().as_ref()
        {
            super::depth::with_stack(depth, || {
                layout.triples(template)?;
                layout.syntax(super::walk::Algebra::Pattern(pattern))
            })?;
        }
        prepared.bytes = layout.bytes();
        prepared.charge.resize(prepared.bytes)?;
        Ok(prepared)
    }

    fn query(&self) -> &Arc<spargebra::Query> {
        self.query.as_ref().expect("the query lives until the drop")
    }
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        if let Some(query) = self.query.take() {
            discard(query);
        }
    }
}

/// [`validate_handler`] for a query that runs in `ctx`. The query's context is configured
/// for the extensions of its own pattern before a handler is asked, so a handler's query
/// may not call one.
fn validate_in(ctx: &Ctx, query: &spargebra::Query) -> Result<usize> {
    let depth = validate_handler(query)?;
    if let spargebra::Query::Construct { pattern, .. } = query
        && let Some(registry) = &ctx.extensions
        && !registry.is_empty()
        && super::depth::with_stack(depth, || registry.references(pattern))
    {
        return Err(Error::invalid(
            "a DESCRIBE handler's query cannot call a registered extension",
        ));
    }
    Ok(depth)
}

/// Refuse a query no handler may return; else the depth of its plan, for
/// [`with_stack`](super::depth::with_stack).
fn validate_handler(query: &spargebra::Query) -> Result<usize> {
    let depth = super::depth::check_query(query)?;
    if let spargebra::Query::Construct {
        graph_templates,
        pattern,
        dataset: None,
        ..
    } = query
        && graph_templates.is_empty()
        && super::depth::with_stack(depth, || super::exists::pure_pattern(pattern))
    {
        return Ok(depth);
    }
    Err(Error::invalid(
        "a DESCRIBE handler requires a local, deterministic CONSTRUCT without FROM",
    ))
}

impl DescribeMode {
    pub const ALL: [DescribeMode; 3] = [
        DescribeMode::Cbd,
        DescribeMode::Scbd,
        DescribeMode::Outgoing,
    ];

    pub fn name(&self) -> &str {
        match self {
            DescribeMode::Cbd => "cbd",
            DescribeMode::Scbd => "scbd",
            DescribeMode::Outgoing => "outgoing",
            DescribeMode::Query(mode) => mode,
        }
    }

    /// A mode by its name, in any case.
    pub fn parse(s: &str) -> Result<DescribeMode> {
        if s.strip_prefix("query:")
            .is_some_and(crate::stored::valid_name)
        {
            return Ok(Self::Query(s.to_owned()));
        }
        Self::ALL
            .into_iter()
            .find(|m| m.name().eq_ignore_ascii_case(s.trim()))
            .ok_or_else(|| {
                Error::invalid(format!(
                    "unknown DESCRIBE mode {s:?}: expected cbd, scbd or outgoing"
                ))
            })
    }
}

/// How DESCRIBE describes a resource: a dataset's setting, or a request's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct DescribeOptions {
    pub mode: DescribeMode,
    /// Add the `rdfs:label` and `skos:prefLabel` triples of the IRIs in the description.
    pub labels: bool,
    /// Include the descriptions of the reifiers of included triples (`cbd` and `scbd`).
    pub reifiers: bool,
    /// The most triples one DESCRIBE returns (`None`: no limit). A description that
    /// reaches it stops there and warns `describe-truncated`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_triples: Option<u64>,
    /// The most levels a description follows (`None`: no limit). The resource's own
    /// triples are level 1, and each blank node or reifier followed adds a level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u32>,
}

impl Default for DescribeOptions {
    fn default() -> Self {
        DescribeOptions {
            mode: DescribeMode::Cbd,
            labels: false,
            reifiers: true,
            max_triples: None,
            max_depth: None,
        }
    }
}

/// The names [`DescribeOptions::set`] takes.
pub const DESCRIBE_KEYS: [&str; 5] = ["mode", "labels", "reifiers", "maxTriples", "maxDepth"];

impl DescribeOptions {
    /// Whether these are the built-in defaults.
    pub fn is_default(&self) -> bool {
        *self == DescribeOptions::default()
    }

    /// Set one option by its JSON name (see [`DESCRIBE_KEYS`]). A limit of `0` or `none`
    /// removes the limit.
    pub fn set(&mut self, key: &str, value: &str) -> Result<()> {
        let v = value.trim();
        let flag = || match v.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(true),
            "false" | "0" | "no" | "off" => Ok(false),
            _ => Err(Error::invalid(format!(
                "{key}: expected true or false, not {v:?}"
            ))),
        };
        let limit = || -> Result<Option<u64>> {
            if v.eq_ignore_ascii_case("none") {
                return Ok(None);
            }
            let n: u64 = v.parse().map_err(|_| {
                Error::invalid(format!("{key}: expected a whole number, not {v:?}"))
            })?;
            Ok((n > 0).then_some(n))
        };
        match key {
            "mode" => self.mode = DescribeMode::parse(v)?,
            "labels" => self.labels = flag()?,
            "reifiers" => self.reifiers = flag()?,
            "maxTriples" | "max-triples" => self.max_triples = limit()?,
            "maxDepth" | "max-depth" => {
                self.max_depth = match limit()? {
                    Some(n) => Some(
                        u32::try_from(n)
                            .map_err(|_| Error::invalid(format!("{key}: at most {}", u32::MAX)))?,
                    ),
                    None => None,
                }
            }
            _ => {
                return Err(Error::invalid(format!(
                    "unknown DESCRIBE option {key:?}: expected one of {}",
                    DESCRIBE_KEYS.join(", ")
                )));
            }
        }
        Ok(())
    }

    /// Options from a JSON object with the names of [`DESCRIBE_KEYS`]. Missing names keep
    /// their defaults, and a limit of `0` or `null` is no limit.
    pub fn from_json(v: &serde_json::Value) -> Result<DescribeOptions> {
        let Some(obj) = v.as_object() else {
            return Err(Error::invalid("DESCRIBE options must be a JSON object"));
        };
        let mut o = DescribeOptions::default();
        for (k, val) in obj {
            if k == "format" {
                continue;
            }
            let s = match val {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Bool(b) => b.to_string(),
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::Null if k.starts_with("max") => "0".into(),
                _ => {
                    return Err(Error::invalid(format!(
                        "DESCRIBE option {k}: unexpected value {val}"
                    )));
                }
            };
            o.set(k, &s)?;
        }
        Ok(o)
    }

    /// These options with a request's limits, which may only lower them.
    pub fn lowered(mut self, max_triples: Option<u64>, max_depth: Option<u32>) -> Self {
        fn low<T: Ord + Copy>(a: Option<T>, b: Option<T>) -> Option<T> {
            match (a, b) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
        }
        self.max_triples = low(self.max_triples, max_triples);
        self.max_depth = low(self.max_depth, max_depth);
        self
    }
}

/// Traversal estimates borrow an eager context, while cursor state keeps its existing
/// weak owner. Both paths check the same lexical and container estimates.
struct DescriptionCharge<'a> {
    inner: DescriptionChargeKind<'a>,
    bytes: u64,
}

enum DescriptionChargeKind<'a> {
    Eager(Charge<'a>),
    Cursor(RetainedCharge),
}

impl<'a> DescriptionCharge<'a> {
    fn new(ctx: &'a Ctx, bytes: u64) -> Result<Self> {
        let inner = match ctx.retained_charge(bytes)? {
            Some(charge) => DescriptionChargeKind::Cursor(charge),
            None => DescriptionChargeKind::Eager(ctx.charge(bytes)?),
        };
        Ok(Self { inner, bytes })
    }

    fn resize(&mut self, bytes: u64) -> Result<()> {
        debug_assert!(bytes >= self.bytes, "DESCRIBE estimates only grow");
        match &mut self.inner {
            DescriptionChargeKind::Eager(charge) => charge.add(bytes - self.bytes)?,
            DescriptionChargeKind::Cursor(charge) => charge.resize(bytes)?,
        }
        self.bytes = bytes;
        Ok(())
    }

    fn shrink(&mut self, bytes: u64) {
        debug_assert!(bytes <= self.bytes, "DESCRIBE shrink must not grow");
        match &mut self.inner {
            DescriptionChargeKind::Eager(charge) => {
                let _ = charge.resize(bytes);
            }
            DescriptionChargeKind::Cursor(charge) => {
                let _ = charge.resize(bytes);
            }
        }
        self.bytes = bytes;
    }
}

/// The triples of a DESCRIBE, and whether [`DescribeOptions::max_triples`] cut them short.
pub(super) struct Described<'a> {
    triples: Vec<Triple>,
    pub truncated: bool,
    _charge: Option<DescriptionCharge<'a>>,
}

impl Described<'_> {
    /// Reconcile only downward while the physical graph still has its original
    /// admission. No allocation or reserve is permitted at this boundary.
    pub(super) fn into_output(mut self, ctx: &Arc<Ctx>) -> Result<(Vec<Triple>, OutputCredit)> {
        ctx.check()?;
        let charge = self._charge.as_mut().expect("live description credit");
        let same = match &charge.inner {
            DescriptionChargeKind::Eager(held) => held.belongs_to(ctx),
            DescriptionChargeKind::Cursor(held) => {
                held.owner().is_some_and(|owner| Arc::ptr_eq(&owner, ctx))
            }
        };
        if !same {
            return Err(Error::invalid(
                "description belongs to another query account",
            ));
        }
        let mut bytes = (self.triples.capacity() as u64)
            .checked_mul(std::mem::size_of::<Triple>() as u64)
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        for triple in &self.triples {
            ctx.check()?;
            let payload = described_triple_bytes(ctx, triple)?;
            bytes = bytes
                .checked_add(payload)
                .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        }
        if bytes > charge.bytes {
            return Err(Error::invalid("description exceeds its original admission"));
        }
        match &mut charge.inner {
            DescriptionChargeKind::Eager(held) => held.resize(bytes)?,
            DescriptionChargeKind::Cursor(held) => held.resize(bytes)?,
        }
        charge.bytes = bytes;
        ctx.check()?;
        let charge = self._charge.take().expect("validated description credit");
        let credit = match charge.inner {
            DescriptionChargeKind::Eager(held) => held.into_output(ctx),
            DescriptionChargeKind::Cursor(held) => held.into_output(ctx),
        };
        Ok((std::mem::take(&mut self.triples), credit))
    }
}
impl Drop for Described<'_> {
    fn drop(&mut self) {
        let depth = self
            .triples
            .iter()
            .map(|t| super::output::term_depth(&t.object))
            .max()
            .unwrap_or(0);
        super::depth::with_stack(depth, || self.triples.clear());
    }
}

/// A graph a description reads: the query's default graph, or one named graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Source {
    Default,
    Named(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Dir {
    /// triples whose subject is the node
    Out,
    /// triples whose object is the node
    In,
}

/// A node to describe: in `src` (`None` for a resource of the query, which is described
/// in every graph), whose triples are at `level`.
struct Item {
    node: Id,
    src: Option<Source>,
    dir: Dir,
    level: u32,
}

struct Describer<'a> {
    ctx: &'a Ctx,
    opts: &'a DescribeOptions,
    /// the default graph's filter; `None` when the default graph is empty
    default: Option<GraphFilter>,
    /// the named graphs' filter; `None` when the dataset has none
    named: Option<GraphFilter>,
    inferred: Option<u64>,
    reifies: Option<Id>,
    /// RDF 1.1 reification: `rdf:subject`, `rdf:predicate`, `rdf:object`
    statement: Option<[Id; 3]>,
    out: Vec<Triple>,
    seen: FxHashSet<(Id, Id, Id)>,
    /// the lowest level each node was described at, per graph and direction
    visited: FxHashMap<(Id, Option<Source>, Dir), u32>,
    /// the reifiers of a triple, with their graphs
    reifiers: FxHashMap<(Id, Id, Id), Vec<(Id, u64)>>,
    /// IRIs of the description, for their labels
    linked: FxHashSet<(Id, Source)>,
    queue: Vec<Item>,
    truncated: bool,
    charge: DescriptionCharge<'a>,
    bytes: u64,
    /// the triples earlier batches of a streamed DESCRIBE returned
    emitted: u64,
    /// The bytes of `bytes` that the queue holds, which a streamed DESCRIBE releases once
    /// it hands its batch on, keeping only the traversal state.
    transient: u64,
    /// Dedicated credit for `out` during streamed `describe_batch`, transferred intact to
    /// the graph cursor without any zero-credit release gap.
    out_charge: Option<OwnedCharge>,
    out_bytes: u64,
    /// Optional per-subject RDF 1.1 statement index scoped to the active `Dir::Out`
    /// expansion; evicted immediately if a mandatory traversal charge needs its memory.
    hoisted_rdf11: Option<SubjectReifiers<'a>>,
    /// Whether `hoisted_rdf11` was evicted under memory pressure for the current subject.
    hoist_evicted: bool,
}

/// Where a description reads: the graphs of the dataset and the reification
/// predicates the store uses.
#[derive(Clone)]
struct Setup {
    default: Option<GraphFilter>,
    named: Option<GraphFilter>,
    inferred: Option<u64>,
    reifies: Option<Id>,
    statement: Option<[Id; 3]>,
}

/// (incoming, predicate) for every kind of scan the selected traversal uses.
pub(super) fn scans(opts: &DescribeOptions) -> Vec<(bool, Option<&'static str>)> {
    let mut scans = vec![(false, None)];
    if opts.mode == DescribeMode::Scbd {
        scans.push((true, None));
    }
    if opts.reifiers && opts.mode != DescribeMode::Outgoing {
        scans.extend([
            (
                true,
                Some("http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies"),
            ),
            (
                true,
                Some("http://www.w3.org/1999/02/22-rdf-syntax-ns#subject"),
            ),
            (
                false,
                Some("http://www.w3.org/1999/02/22-rdf-syntax-ns#predicate"),
            ),
            (
                false,
                Some("http://www.w3.org/1999/02/22-rdf-syntax-ns#object"),
            ),
        ]);
    }
    if opts.labels {
        scans.extend([(false, Some(RDFS_LABEL)), (false, Some(SKOS_PREF_LABEL))]);
    }
    scans
}

fn setup(ctx: &Ctx, opts: &DescribeOptions, explicit: bool) -> Result<Setup> {
    let ds = &ctx.dataset;
    let set_of = |set: &[Id]| {
        let mut v: Vec<u64> = set.iter().map(|g| g.0).collect();
        v.sort_unstable();
        v.dedup();
        GraphFilter::Set(v)
    };
    let default = if explicit {
        match &ds.default {
            Some(set) if set.is_empty() => None,
            Some(set) => Some(set_of(set)),
            None if ds.union_default => Some(GraphFilter::Named),
            None => Some(GraphFilter::Default),
        }
    } else if ctx.graphs.as_ref().is_none_or(|a| a.read.default_graph()) {
        Some(GraphFilter::Default)
    } else {
        None
    };
    let named = match &ds.named {
        None => Some(GraphFilter::Named),
        Some(set) if set.is_empty() => None,
        Some(set) => Some(set_of(set)),
    };
    let snap = &ctx.snap;
    let iri = |s: &str| ctx.lookup_existing_iri_checked(s, true, true, ctx.description.is_some());
    let used = |p: Option<Id>| -> Result<Option<Id>> {
        let Some(p) = p else { return Ok(None) };
        if ctx.description.is_some() {
            return Ok(Some(p));
        }
        let mut any = false;
        snap.scan(Perm::Pso, &[p.0], |_| {
            any = true;
            Ok(false)
        })?;
        Ok(any.then_some(p))
    };
    let follow = opts.reifiers && opts.mode != DescribeMode::Outgoing;
    let (reifies, statement) = if follow {
        let reifies = used(iri(&format!("{RDF}reifies"))?)?;
        let statement = match (
            used(iri(&format!("{RDF}subject"))?)?,
            iri(&format!("{RDF}predicate"))?,
            iri(&format!("{RDF}object"))?,
        ) {
            (Some(s), Some(p), Some(o)) => Some([s, p, o]),
            _ => None,
        };
        (reifies, statement)
    } else {
        (None, None)
    };
    Ok(Setup {
        default,
        named,
        inferred: iri(INFERRED_GRAPH)?.map(|g| g.0),
        reifies,
        statement,
    })
}

/// The IRIs and blank nodes of the solutions `t`, row by row and by column within a row,
/// that `seen` does not hold yet, which it then holds. The order does not depend on how
/// the solutions are cut into batches, so a description that a limit ends early holds
/// the same resources whether it is streamed or not.
fn resources(ctx: &Ctx, t: &Table, seen: &mut FxHashSet<Id>) -> Vec<Id> {
    let mut resources: Vec<Id> = Vec::new();
    for row in 0..t.len() {
        for col in &t.cols {
            let id = col[row];
            if !id.is_undef()
                // A class supplied only by the schema can still have incoming
                // instances in a symmetric description.
                && (ctx.description.is_some() || ctx.rdfs.is_some() || id.tag() != Tag::Local)
                && matches!(ctx.kind(id), TermKind::Iri | TermKind::BNode)
                && seen.insert(id)
            {
                resources.push(id);
            }
        }
    }
    resources
}

/// Conservative retained byte envelope for one described triple's owned terms,
/// shared between [`Describer::emit`] and [`Described::into_output`].
fn described_triple_bytes(ctx: &Ctx, triple: &Triple) -> Result<u64> {
    let subject = match &triple.subject {
        oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
        oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
    };
    super::output::term_bytes(&triple.object)
        .and_then(|n| n.checked_add(subject as u64))
        .and_then(|n| n.checked_add(triple.predicate.as_str().len() as u64))
        .and_then(|n| n.checked_add(256))
        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))
}

impl Describer<'_> {
    fn run_handler_or_builtin(
        &mut self,
        ctx: &Arc<Ctx>,
        resources: Vec<Id>,
        last: bool,
    ) -> Result<()> {
        let DescribeMode::Query(mode) = &self.opts.mode else {
            return self.describe_all(resources, last);
        };
        let application = ctx.describe_handler.as_deref();
        // A result that the engine refuses, or a query that fails while it runs, is a failure
        // of the callback, which an enclosing write transaction may not outlive, even when its
        // caller drops the error.
        let latch = |e: &Error| {
            if application.is_some() {
                ctx.fail_extension(ScalarError::from_engine(e));
            }
        };
        let variable = ctx.var("resource");
        let mut prepared: Option<Prepared<'_>> = None;
        for resource in resources {
            let credit = ctx.charge(0)?;
            let term = if application.is_some() {
                handler_input(ctx, resource, &credit).inspect_err(latch)?
            } else {
                ctx.term_checked_into(resource, &credit)?
            };
            let Some(term) = term else {
                continue;
            };
            let query = match (application, &ctx.stored_describe) {
                (Some(handler), _) => call_handler(ctx, handler, mode, &term).inspect_err(latch)?,
                (None, Some(stored)) => stored.resolve()?.construct(mode, &term)?,
                (None, None) => return Err(Error::invalid("unavailable DESCRIBE handler")),
            };
            if prepared
                .as_ref()
                .is_none_or(|p| !Arc::ptr_eq(p.query(), &query))
            {
                // Release the previous query's charge before admitting the next.
                drop(prepared);
                prepared = Some(Prepared::new(ctx, query).inspect_err(latch)?);
            }
            let Some(q) = &prepared else { continue };
            let spargebra::Query::Construct {
                template, pattern, ..
            } = q.query().as_ref()
            else {
                unreachable!()
            };
            // The handler's query can nest deeper than the DESCRIBE that asked for it.
            let run = || -> Result<()> {
                let mut planner = super::plan::Planner::new(ctx);
                planner.subst.insert(variable, resource);
                let node = planner.plan(pattern, &super::plan::ActiveGraph::Default, Vec::new())?;
                let (mut input, _) = super::cursor::collect_plan(ctx, &node)?;
                // An expression reports a refused allocation as an unbound value.
                ctx.check()?;
                let t = &mut input.table;
                let _bound = ctx.charge((t.len() as u64).saturating_mul(8).saturating_add(128))?;
                if let Some(i) = t.col_of(variable) {
                    t.cols[i].fill(resource);
                } else {
                    t.vars.push(variable);
                    t.cols.push(vec![resource; t.len()]);
                }
                let (triples, _, _credit) = super::construct(ctx, t, template, &[])?;
                for triple in triples {
                    ctx.check()?;
                    let s = ctx.try_intern_term(&triple.subject.into())?;
                    let p = ctx.try_intern_term(&triple.predicate.into())?;
                    let o = ctx.try_intern_term(&triple.object)?;
                    self.emit(s, p, o, Source::Default)?;
                    if self.truncated {
                        break;
                    }
                }
                Ok(())
            };
            // The names of the query's variables stay in the context when the query is gone.
            let first = ctx.nvars();
            let names = ctx.charge(q.bytes).inspect_err(latch)?;
            super::depth::with_stack(q.depth, || ctx.with_group_plans(run)).inspect_err(latch)?;
            ctx.retain_var_names(first, names).inspect_err(latch)?;
            if self.truncated {
                break;
            }
        }
        Ok(())
    }

    /// Describe `resources` in turn, and add the labels when `last` says no resources
    /// follow.
    fn describe_all(&mut self, resources: Vec<Id>, last: bool) -> Result<()> {
        for r in resources {
            if self.truncated {
                break;
            }
            self.push(r, None, Dir::Out, 1)?;
            if self.opts.mode == DescribeMode::Scbd {
                self.push(r, None, Dir::In, 1)?;
            }
            self.run()?;
        }
        if last && self.opts.labels && !self.truncated {
            self.labels()?;
        }
        Ok(())
    }

    fn warn_truncated(&self) {
        self.ctx.warn(PlanWarning {
            code: "describe-truncated",
            message: format!(
                "the DESCRIBE result stopped at its limit of {} triples",
                self.opts.max_triples.unwrap_or_default()
            ),
        });
    }
}

/// What a streamed DESCRIBE keeps from one batch of solutions to the next: the
/// resources it described, the triples it returned, the nodes it visited, the reifiers
/// it found and the IRIs whose labels it adds at the end. They grow with the
/// description, as the eager traversal's state does, under one retained charge.
#[derive(Default)]
pub(super) struct Streamed {
    setup: Option<Setup>,
    described: FxHashSet<Id>,
    seen: FxHashSet<(Id, Id, Id)>,
    visited: FxHashMap<(Id, Option<Source>, Dir), u32>,
    reifiers: FxHashMap<(Id, Id, Id), Vec<(Id, u64)>>,
    linked: FxHashSet<(Id, Source)>,
    truncated: bool,
    emitted: u64,
    charge: Option<RetainedCharge>,
    bytes: u64,
}

impl Streamed {
    pub(super) fn truncated(&self) -> bool {
        self.truncated
    }
}

/// One batch of triples from a streamed DESCRIBE together with the live credit covering
/// them. `triples` is declared before `charge` so triples always drop before their credit.
pub(super) struct DescribedBatch {
    pub(super) triples: Vec<Triple>,
    pub(super) charge: OwnedCharge,
}

/// The triples that describe the resources of the solutions `t` that no earlier batch
/// named, after those that earlier batches returned. `last` says that no batch follows,
/// so the labels of the linked IRIs come last. Only a cursor streams a DESCRIBE, and the
/// state it keeps holds a retained charge.
pub(super) fn describe_batch(
    ctx: &Arc<Ctx>,
    t: &Table,
    opts: &DescribeOptions,
    explicit: bool,
    state: &mut Streamed,
    last: bool,
) -> Result<DescribedBatch> {
    if state.truncated {
        return Ok(DescribedBatch {
            triples: Vec::new(),
            charge: OwnedCharge::new(ctx, 0)?,
        });
    }
    let setup = match &state.setup {
        Some(setup) => setup.clone(),
        None => {
            let setup = setup(ctx, opts, explicit)?;
            state.setup = Some(setup.clone());
            setup
        }
    };
    let before = state.described.len();
    let resources = resources(ctx, t, &mut state.described);
    let charge = match state.charge.take() {
        Some(charge) => charge,
        None => {
            state.bytes = 4096;
            ctx.retained_charge(state.bytes)?
                .ok_or_else(|| Error::invalid("a streamed DESCRIBE runs in a cursor"))?
        }
    };
    let out_charge = OwnedCharge::new(ctx, 0)?;
    let mut d = Describer {
        ctx,
        opts,
        default: setup.default,
        named: setup.named,
        inferred: setup.inferred,
        reifies: setup.reifies,
        statement: setup.statement,
        out: Vec::new(),
        seen: std::mem::take(&mut state.seen),
        visited: std::mem::take(&mut state.visited),
        reifiers: std::mem::take(&mut state.reifiers),
        linked: std::mem::take(&mut state.linked),
        queue: Vec::new(),
        truncated: false,
        charge: DescriptionCharge {
            inner: DescriptionChargeKind::Cursor(charge),
            bytes: state.bytes,
        },
        bytes: state.bytes,
        emitted: state.emitted,
        transient: 0,
        out_charge: Some(out_charge),
        out_bytes: 0,
        hoisted_rdf11: None,
        hoist_evicted: false,
    };
    // the resources this batch added, in the set of described resources
    let added = (state.described.len() - before) as u64 * 48;
    let result = d
        .reserve(added)
        .and_then(|()| d.run_handler_or_builtin(ctx, resources, last));
    if d.truncated {
        d.warn_truncated();
    }
    state.seen = std::mem::take(&mut d.seen);
    state.visited = std::mem::take(&mut d.visited);
    state.reifiers = std::mem::take(&mut d.reifiers);
    state.linked = std::mem::take(&mut d.linked);
    state.truncated = d.truncated;
    state.emitted = d.emitted.saturating_add(d.out.len() as u64);
    // The queue and any optional hoist index may still contain work on truncation or
    // refusal. Free their allocations before returning credit.
    d.hoisted_rdf11 = None;
    drop(std::mem::take(&mut d.queue));
    state.bytes = d.bytes.saturating_sub(d.transient).max(4096);
    let DescriptionCharge { inner, .. } = d.charge;
    if let DescriptionChargeKind::Cursor(mut charge) = inner {
        let _ = charge.resize(state.bytes);
        state.charge = Some(charge);
    }
    if let Err(err) = result {
        // Drop partial triples before their `out_charge`.
        drop(d.out);
        drop(d.out_charge);
        return Err(err);
    }
    if (last || d.truncated)
        && let Some(session) = &ctx.description
    {
        session.finish(ctx);
    }
    Ok(DescribedBatch {
        triples: d.out,
        charge: d.out_charge.expect("streamed DESCRIBE batch charge"),
    })
}

/// Describe the IRIs and blank nodes of the solutions `t`. `explicit` says whether the
/// query or the protocol gave a dataset (or the inference overlay changed the default
/// graph). Without one, the default graph is the store's default graph, as in Jena,
/// even when the store's queries see the union of its named graphs.
pub(super) fn describe<'a>(
    ctx: &'a Arc<Ctx>,
    t: &Table,
    opts: &'a DescribeOptions,
    explicit: bool,
) -> Result<Described<'a>> {
    let _resource_charge =
        DescriptionCharge::new(ctx, t.mem_bytes().saturating_mul(8).saturating_add(4096))?;
    let resources = resources(ctx, t, &mut FxHashSet::default());
    let setup = setup(ctx, opts, explicit)?;
    let mut d = Describer {
        ctx,
        opts,
        default: setup.default,
        named: setup.named,
        inferred: setup.inferred,
        reifies: setup.reifies,
        statement: setup.statement,
        out: Vec::new(),
        seen: FxHashSet::default(),
        visited: FxHashMap::default(),
        reifiers: FxHashMap::default(),
        linked: FxHashSet::default(),
        queue: Vec::new(),
        truncated: false,
        charge: DescriptionCharge::new(ctx, 4096)?,
        bytes: 4096,
        emitted: 0,
        transient: 0,
        out_charge: None,
        out_bytes: 0,
        hoisted_rdf11: None,
        hoist_evicted: false,
    };
    d.run_handler_or_builtin(ctx, resources, true)?;
    if let Some(session) = &ctx.description {
        session.finish(ctx);
    }
    if d.truncated {
        d.warn_truncated();
    }
    Ok(Described {
        triples: d.out,
        truncated: d.truncated,
        _charge: Some(d.charge),
    })
}

struct Quads<'a> {
    values: Vec<[Id; 4]>,
    _charge: DescriptionCharge<'a>,
}
impl std::ops::Deref for Quads<'_> {
    type Target = [[Id; 4]];
    fn deref(&self) -> &Self::Target {
        &self.values
    }
}
struct QuadIter<'a> {
    values: std::vec::IntoIter<[Id; 4]>,
    _charge: DescriptionCharge<'a>,
}
impl Iterator for QuadIter<'_> {
    type Item = [Id; 4];
    fn next(&mut self) -> Option<Self::Item> {
        self.values.next()
    }
}
impl<'a> IntoIterator for Quads<'a> {
    type Item = [Id; 4];
    type IntoIter = QuadIter<'a>;
    fn into_iter(self) -> Self::IntoIter {
        QuadIter {
            values: self.values.into_iter(),
            _charge: self._charge,
        }
    }
}

/// Temporary per-subject index of RDF 1.1 reification statements
/// (`?r rdf:subject s ; rdf:predicate ?p ; rdf:object ?o`) scoped to one `Dir::Out`
/// expansion of `s`. Retains every valid `(p, o)` pairing within the same graph for
/// multi-valued statements and releases its query-memory credit progressively and on drop.
struct SubjectReifiers<'a> {
    by_po: FxHashMap<(Id, Id), Vec<(Id, u64)>>,
    charge: DescriptionCharge<'a>,
}

impl SubjectReifiers<'_> {
    /// Remove the candidate `(r, g)` list for `(p, o)` while keeping its credit held on
    /// `self.charge` until the caller transfers or drops the vector and calls
    /// [`Self::release_after_consume`].
    fn take_raw(&mut self, p: Id, o: Id) -> (Vec<(Id, u64)>, u64) {
        let Some(matches) = self.by_po.remove(&(p, o)) else {
            return (Vec::new(), 0);
        };
        let release_bytes = (matches.len() as u64).saturating_mul(32);
        (matches, release_bytes)
    }

    /// Release hoist credit after a previously removed candidate list has been moved into
    /// `found` (covered by `Describer::charge`) or dropped. When the last pair is consumed,
    /// the backing hash table is freed and charged at 0 bytes while the empty index stays
    /// active so remaining triples skip exact scans.
    fn release_after_consume(&mut self, release_bytes: u64) {
        if self.by_po.is_empty() {
            self.by_po = FxHashMap::default();
            self.charge.shrink(0);
        } else {
            let next = self.charge.bytes.saturating_sub(release_bytes).max(256);
            self.charge.shrink(next);
        }
    }
}

#[cfg(test)]
thread_local! {
    static HOIST_PAIR_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static HOIST_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static HOIST_EVICTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static DISABLE_HOIST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl<'a> Describer<'a> {
    fn evict_hoisted_rdf11(&mut self) {
        if self.hoisted_rdf11.take().is_some() {
            self.hoist_evicted = true;
            #[cfg(test)]
            HOIST_EVICTIONS.with(|c| c.set(c.get() + 1));
        }
    }

    /// Execute a mandatory memory-charging operation; if it hits a query/server memory
    /// refusal while the optional RDF 1.1 hoist index is retained, drop the hoist index
    /// to return its credit and retry once.
    fn with_hoist_eviction<T>(&mut self, mut f: impl FnMut(&mut Self) -> Result<T>) -> Result<T> {
        if self.hoisted_rdf11.is_none() {
            return f(self);
        }
        let (res, refused) = self.ctx.optional_eval(|| f(self));
        match res {
            Ok(v) if !refused => Ok(v),
            Ok(_) => {
                self.evict_hoisted_rdf11();
                f(self)
            }
            Err(ref err) if super::ctx::is_memory_refusal(err) => {
                self.evict_hoisted_rdf11();
                f(self)
            }
            Err(err) => Err(err),
        }
    }

    fn reserve(&mut self, bytes: u64) -> Result<()> {
        let next = self.bytes.saturating_add(bytes);
        self.with_hoist_eviction(|d| {
            d.charge.resize(next)?;
            d.bytes = next;
            Ok(())
        })
    }

    /// Decode `(s, p, o)` under a live `Charge<'a>` that stays attached to the returned
    /// `Option<Triple>` until the caller transfers admission to output credit or drops the
    /// decoded triple. Returns `(decode_charge, triple)` so `triple` always drops before its
    /// credit on error or unwind.
    fn decode_triple_evicting(
        &mut self,
        s: Id,
        p: Id,
        o: Id,
    ) -> Result<(Charge<'a>, Option<Triple>)> {
        self.with_hoist_eviction(|d| {
            let decode = d.ctx.charge(0)?;
            let triple = d.decode_triple_checked(s, p, o, &decode)?;
            Ok((decode, triple))
        })
    }

    fn quads_evicting(&mut self, perm: Perm, prefix: &[u64]) -> Result<Quads<'a>> {
        self.with_hoist_eviction(|d| d.quads(perm, prefix))
    }

    fn push(&mut self, node: Id, src: Option<Source>, dir: Dir, level: u32) -> Result<()> {
        if self.opts.max_depth.is_some_and(|m| level > m) {
            return Ok(());
        }
        if self.queue.len() == self.queue.capacity() {
            let bytes = (self.queue.capacity().max(4) as u64).saturating_mul(128);
            self.reserve(bytes)?;
            self.transient = self.transient.saturating_add(bytes);
        }
        self.queue.push(Item {
            node,
            src,
            dir,
            level,
        });
        Ok(())
    }

    /// The graphs `g` is part of: the default graph, a named graph, or both.
    fn sources(&self, g: u64) -> impl Iterator<Item = Source> {
        let d = self
            .default
            .as_ref()
            .is_some_and(|f| f.accepts(g))
            .then_some(Source::Default);
        let n = (g != Id::DEFAULT_GRAPH.0
            && Some(g) != self.inferred
            && self.named.as_ref().is_some_and(|f| f.accepts(g)))
        .then_some(Source::Named(g));
        d.into_iter().chain(n)
    }

    fn accepts(&self, src: Source, g: u64) -> bool {
        self.sources(g).any(|s| s == src)
    }

    /// The quads whose permuted key starts with `prefix`, as `[s, p, o, g]`. The `rows`
    /// budget, the deadline and cancellation stop a scan of a hub's many quads.
    fn quads(&self, perm: Perm, prefix: &[u64]) -> Result<Quads<'a>> {
        let mut keys = Vec::new();
        let mut charge = DescriptionCharge::new(self.ctx, 1024)?;
        let derived;
        let snapshot = if let Some(session) = &self.ctx.description {
            derived = session.scan(self.ctx, perm, prefix)?;
            &derived
        } else {
            &self.ctx.snap
        };
        snapshot.scan(perm, prefix, |c| {
            let added = match &c {
                Chunk::Block(_, s, e) => e - s,
                Chunk::Row(_) => 1,
            };
            charge.resize(
                (keys.len().saturating_add(added) as u64)
                    .saturating_mul(128)
                    .saturating_add(1024),
            )?;
            match c {
                Chunk::Block(b, s, e) => keys.extend((s..e).map(|i| b.key(i))),
                Chunk::Row(k) => keys.push(k),
            }
            self.ctx.check()?;
            self.ctx.check_rows(keys.len())?;
            Ok(true)
        })?;
        Ok(Quads {
            values: keys.iter().map(|k| perm.to_quad(k)).collect(),
            _charge: charge,
        })
    }

    /// Expand only stored premises, keeping the graph on each consequence.
    /// Blank-node traversal and reification then use the ordinary source checks.
    fn expand_rdfs(
        &self,
        it: &Item,
        schema: &super::rdfs::RdfsSchema,
        quads: &mut Quads<'a>,
    ) -> Result<()> {
        let visible = |g: Id| match it.src {
            Some(src) => self.accepts(src, g.0),
            None => self.sources(g.0).next().is_some(),
        };
        let append = |quads: &mut Quads<'a>, q| -> Result<()> {
            let size = quads.values.len().saturating_add(1);
            self.ctx.check_rows(size)?;
            quads
                ._charge
                .resize((size as u64).saturating_mul(128).saturating_add(1024))?;
            quads.values.push(q);
            Ok(())
        };
        let stored = quads.len();
        for i in 0..stored {
            let [s, p, o, g] = quads[i];
            if !visible(g) {
                continue;
            }
            match it.dir {
                Dir::Out => schema
                    .describe_edge(self.ctx, p, o, false, |p, o| append(quads, [s, p, o, g]))?,
                Dir::In => {
                    schema.describe_predicates(self.ctx, p, |p| append(quads, [s, p, o, g]))?
                }
            }
        }
        match it.dir {
            Dir::Out => schema.describe_ranges(self.ctx, |p| {
                for [_, _, _, g] in self.quads(Perm::Pos, &[p.0, it.node.0])? {
                    if visible(g) {
                        schema.describe_edge(self.ctx, p, it.node, true, |p, o| {
                            append(quads, [it.node, p, o, g])
                        })?;
                    }
                }
                Ok(())
            })?,
            Dir::In => schema.describe_instances(self.ctx, it.node, |p, obj, range| {
                let prefix = [p.0, obj.map_or(0, |id| id.0)];
                let ty = self
                    .ctx
                    .intern_iri_checked(oxrdf::vocab::rdf::TYPE.as_str())?;
                for [s, _, o, g] in
                    self.quads(Perm::Pos, &prefix[..if obj.is_some() { 2 } else { 1 }])?
                {
                    let subject = if range { o } else { s };
                    if visible(g)
                        && matches!(self.ctx.kind(subject), TermKind::Iri | TermKind::BNode)
                    {
                        append(quads, [subject, ty, it.node, g])?;
                        schema.describe_predicates(self.ctx, ty, |sup| {
                            append(quads, [subject, sup, it.node, g])
                        })?;
                    }
                }
                Ok(())
            })?,
        }
        Ok(())
    }

    fn run(&mut self) -> Result<()> {
        while let Some(it) = self.queue.pop() {
            if self.truncated {
                self.queue.clear();
                break;
            }
            self.ctx.check()?;
            self.ctx
                .check_rows((self.emitted as usize).saturating_add(self.out.len()))?;
            let key = (it.node, it.src, it.dir);
            if self.visited.get(&key).is_some_and(|&l| l <= it.level) {
                continue;
            }
            if !self.visited.contains_key(&key) {
                self.reserve(256)?;
            }
            self.visited.insert(key, it.level);
            let perm = match it.dir {
                Dir::Out => Perm::Spo,
                Dir::In => Perm::Osp,
            };
            let mut quads = self.quads(perm, &[it.node.0])?;
            if let Some(schema) = self.ctx.rdfs.as_deref() {
                self.expand_rdfs(&it, schema, &mut quads)?;
            }
            self.hoisted_rdf11 = None;
            self.hoist_evicted = false;
            let mut hoist_rdf11 = it.dir == Dir::Out
                && self.statement.is_some()
                && self.has_multiple_uncached_triples(&quads, it.src)?;
            #[cfg(test)]
            if DISABLE_HOIST.with(std::cell::Cell::get) {
                hoist_rdf11 = false;
            }
            for &[s, p, o, g] in quads.iter() {
                let srcs: Vec<Source> = match it.src {
                    Some(src) => self.accepts(src, g.0).then_some(src).into_iter().collect(),
                    None => self.sources(g.0).collect(),
                };
                for src in srcs {
                    self.emit(s, p, o, src)?;
                    if self.truncated {
                        self.hoisted_rdf11 = None;
                        return Ok(());
                    }
                    let next = it.level + 1;
                    match it.dir {
                        Dir::Out if self.opts.mode != DescribeMode::Outgoing => {
                            if o.tag() == Tag::BNode {
                                self.push(o, Some(src), Dir::Out, next)?;
                            }
                        }
                        Dir::In if s.tag() == Tag::BNode && s != it.node => {
                            self.push(s, Some(src), Dir::In, next)?;
                        }
                        _ => {}
                    }
                    if self.reifies.is_some() || self.statement.is_some() {
                        if hoist_rdf11
                            && !self.hoist_evicted
                            && self.hoisted_rdf11.is_none()
                            && !self.reifiers.contains_key(&(s, p, o))
                            && !self.at_triple_limit()
                        {
                            let (hoist_res, mem_refused) = self
                                .ctx
                                .optional_eval(|| self.index_subject_statements(s, &quads));
                            match hoist_res {
                                Ok(idx) if !mem_refused => {
                                    self.hoisted_rdf11 = Some(idx);
                                    #[cfg(test)]
                                    HOIST_BUILDS.with(|c| c.set(c.get() + 1));
                                }
                                Ok(_) => {
                                    hoist_rdf11 = false;
                                }
                                Err(Error::BudgetExceeded(b))
                                    if matches!(
                                        b.kind,
                                        BudgetKind::Rows
                                            | BudgetKind::Memory
                                            | BudgetKind::ServerMemory
                                    ) =>
                                {
                                    // Optional hoisting exceeded row or memory budget;
                                    // fall back cleanly to exact per-pair probes.
                                    hoist_rdf11 = false;
                                }
                                Err(err) => {
                                    self.hoisted_rdf11 = None;
                                    return Err(err);
                                }
                            }
                        }
                        for r in self.reifiers_of(s, p, o, src)? {
                            self.push(r, Some(src), Dir::Out, next)?;
                            if self.opts.mode == DescribeMode::Scbd {
                                self.push(r, Some(src), Dir::In, next)?;
                            }
                        }
                    }
                }
            }
            self.hoisted_rdf11 = None;
        }
        Ok(())
    }

    fn decode_triple_checked(
        &self,
        s: Id,
        p: Id,
        o: Id,
        credit: &crate::sparql::ctx::Charge<'_>,
    ) -> Result<Option<Triple>> {
        let Some(s) = self.ctx.term_checked_into(s, credit)? else {
            return Ok(None);
        };
        let s = match s {
            Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
            Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
            _ => return Ok(None),
        };
        let Some(Term::NamedNode(p)) = self.ctx.term_checked_into(p, credit)? else {
            return Ok(None);
        };
        let Some(o) = self.ctx.term_checked_into(o, credit)? else {
            return Ok(None);
        };
        Ok(Some(Triple::new(s, p, o)))
    }

    /// Add a triple to the result, unless it is there already.
    fn emit(&mut self, s: Id, p: Id, o: Id, src: Source) -> Result<()> {
        if self.opts.labels {
            for x in [s, o] {
                if self.ctx.kind(x) == TermKind::Iri {
                    if !self.linked.contains(&(x, src)) {
                        self.reserve(128)?;
                    }
                    self.linked.insert((x, src));
                }
            }
        }
        if self.seen.contains(&(s, p, o)) {
            return Ok(());
        }
        self.reserve(128)?;
        self.seen.insert((s, p, o));
        if self
            .opts
            .max_triples
            .is_some_and(|m| self.emitted.saturating_add(self.out.len() as u64) >= m)
        {
            self.truncated = true;
            return Ok(());
        }
        let (decode, triple) = self.decode_triple_evicting(s, p, o)?;
        if let Some(triple) = triple {
            let payload = described_triple_bytes(self.ctx, &triple)?;
            // Admit both the triple's owned payload and the Vec<Triple> growth slot
            // envelope so `Described::into_output` never exceeds its original admission.
            let slot_envelope = (std::mem::size_of::<Triple>() as u64).saturating_mul(2);
            let bytes = payload.saturating_add(slot_envelope);
            if self.out_charge.is_some() {
                let next = self.out_bytes.saturating_add(bytes);
                self.with_hoist_eviction(|d| {
                    d.out_charge.as_mut().unwrap().resize(next)?;
                    d.out_bytes = next;
                    Ok(())
                })?;
            } else {
                self.reserve(bytes)?;
                self.transient = self.transient.saturating_add(bytes);
            }
            self.out.push(triple);
        }
        drop(decode);
        Ok(())
    }

    fn has_multiple_uncached_triples(
        &self,
        quads: &[[Id; 4]],
        item_src: Option<Source>,
    ) -> Result<bool> {
        let mut first_po: Option<(Id, Id)> = None;
        for (idx, &[s, p, o, g]) in quads.iter().enumerate() {
            if idx.is_multiple_of(4096) {
                self.ctx.check()?;
            }
            let visible = match item_src {
                Some(src) => self.accepts(src, g.0),
                None => self.sources(g.0).next().is_some(),
            };
            if !visible || self.reifiers.contains_key(&(s, p, o)) {
                continue;
            }
            match first_po {
                None => first_po = Some((p, o)),
                Some(prev) if prev != (p, o) => return Ok(true),
                _ => {}
            }
        }
        Ok(false)
    }

    fn at_triple_limit(&self) -> bool {
        self.opts
            .max_triples
            .is_some_and(|m| self.emitted.saturating_add(self.out.len() as u64) >= m)
    }

    /// Index RDF 1.1 candidate statements whose `rdf:subject` is `s` once for a
    /// high-degree subject's `Dir::Out` expansion. `quads` is sorted in `SPO` order
    /// (`[s, p, o, g]`). Every graph visible to any source of this query is indexed so
    /// cached entries remain complete across sources, and caller visibility
    /// (`self.accepts(src, g)`) is verified after lookup.
    fn index_subject_statements(&self, s: Id, quads: &[[Id; 4]]) -> Result<SubjectReifiers<'a>> {
        let mut map_bytes = 256u64;
        let mut map_charge = DescriptionCharge::new(self.ctx, map_bytes)?;
        let mut by_po: FxHashMap<(Id, Id), Vec<(Id, u64)>> = FxHashMap::default();
        let Some([rs, rp, ro]) = self.statement else {
            map_charge.shrink(0);
            return Ok(SubjectReifiers {
                by_po,
                charge: map_charge,
            });
        };
        let stmt_quads = self.quads(Perm::Pos, &[rs.0, s.0])?;
        if stmt_quads.is_empty() {
            map_charge.shrink(0);
            return Ok(SubjectReifiers {
                by_po,
                charge: map_charge,
            });
        }
        let mut idx = 0usize;
        let mut steps = 0usize;
        while idx < stmt_quads.len() {
            self.ctx.check()?;
            let r = stmt_quads[idx][0];
            // `Perm::Pos` returns rows in `(r, g)` order, so all graphs for `r` are contiguous.
            let mut r_bytes = 256u64;
            let mut r_charge = DescriptionCharge::new(self.ctx, r_bytes)?;
            let mut graphs: Vec<u64> = Vec::new();
            while idx < stmt_quads.len() && stmt_quads[idx][0] == r {
                steps = steps.wrapping_add(1);
                if steps.is_multiple_of(4096) {
                    self.ctx.check()?;
                }
                let g = stmt_quads[idx][3].0;
                idx += 1;
                if self.sources(g).next().is_some() {
                    r_bytes = r_bytes.saturating_add(16);
                    r_charge.resize(r_bytes)?;
                    graphs.push(g);
                }
            }
            if graphs.is_empty() {
                continue;
            }
            let pred_quads = self.quads(Perm::Spo, &[r.0, rp.0])?;
            r_bytes = r_bytes.saturating_add((graphs.len() as u64).saturating_mul(64));
            r_charge.resize(r_bytes)?;
            let mut preds_by_g: Vec<Vec<Id>> = vec![Vec::new(); graphs.len()];
            let mut any_pred = false;
            for &[_, _, p, g] in pred_quads.iter() {
                steps = steps.wrapping_add(1);
                if steps.is_multiple_of(4096) {
                    self.ctx.check()?;
                }
                if let Ok(gi) = graphs.binary_search(&g.0)
                    && quads.binary_search_by_key(&p.0, |q| q[1].0).is_ok()
                {
                    r_bytes = r_bytes.saturating_add(16);
                    r_charge.resize(r_bytes)?;
                    preds_by_g[gi].push(p);
                    any_pred = true;
                }
            }
            drop(pred_quads);
            if !any_pred {
                continue;
            }
            let obj_quads = self.quads(Perm::Spo, &[r.0, ro.0])?;
            r_bytes = r_bytes.saturating_add((graphs.len() as u64).saturating_mul(64));
            r_charge.resize(r_bytes)?;
            let mut objs_by_g: Vec<Vec<Id>> = vec![Vec::new(); graphs.len()];
            for &[_, _, o, g] in obj_quads.iter() {
                steps = steps.wrapping_add(1);
                if steps.is_multiple_of(4096) {
                    self.ctx.check()?;
                }
                if let Ok(gi) = graphs.binary_search(&g.0)
                    && !preds_by_g[gi].is_empty()
                {
                    r_bytes = r_bytes.saturating_add(16);
                    r_charge.resize(r_bytes)?;
                    objs_by_g[gi].push(o);
                }
            }
            drop(obj_quads);
            for (gi, &g) in graphs.iter().enumerate() {
                steps = steps.wrapping_add(1);
                if steps.is_multiple_of(4096) {
                    self.ctx.check()?;
                }
                let preds = &preds_by_g[gi];
                let objs = &objs_by_g[gi];
                if preds.is_empty() || objs.is_empty() {
                    continue;
                }
                let cartesian = preds.len().saturating_mul(objs.len());
                if cartesian <= quads.len() {
                    for &o in objs {
                        for &p in preds {
                            steps = steps.wrapping_add(1);
                            if steps.is_multiple_of(4096) {
                                self.ctx.check()?;
                            }
                            #[cfg(test)]
                            HOIST_PAIR_CHECKS.with(|c| c.set(c.get() + 1));
                            if quads
                                .binary_search_by_key(&(p.0, o.0), |q| (q[1].0, q[2].0))
                                .is_ok()
                            {
                                let add = if by_po.contains_key(&(p, o)) { 32 } else { 256 };
                                map_bytes = map_bytes.saturating_add(add);
                                map_charge.resize(map_bytes)?;
                                by_po.entry((p, o)).or_default().push((r, g));
                            }
                        }
                    }
                } else {
                    // Sparse multi-valued reifier: iterate `s`'s outgoing `(p, o)` pairs
                    // once instead of the `preds x objs` Cartesian product. Both `preds`
                    // and `objs` are strictly sorted from `Perm::Spo`.
                    let mut last_po: Option<(Id, Id)> = None;
                    let mut last_p: Option<(Id, bool)> = None;
                    for &[_, p, o, _] in quads {
                        steps = steps.wrapping_add(1);
                        if steps.is_multiple_of(4096) {
                            self.ctx.check()?;
                        }
                        if last_po == Some((p, o)) {
                            continue;
                        }
                        last_po = Some((p, o));
                        #[cfg(test)]
                        HOIST_PAIR_CHECKS.with(|c| c.set(c.get() + 1));
                        let p_match = match last_p {
                            Some((prev_p, matched)) if prev_p == p => matched,
                            _ => {
                                let matched = preds.binary_search_by_key(&p.0, |x| x.0).is_ok();
                                last_p = Some((p, matched));
                                matched
                            }
                        };
                        if p_match && objs.binary_search_by_key(&o.0, |x| x.0).is_ok() {
                            let add = if by_po.contains_key(&(p, o)) { 32 } else { 256 };
                            map_bytes = map_bytes.saturating_add(add);
                            map_charge.resize(map_bytes)?;
                            by_po.entry((p, o)).or_default().push((r, g));
                        }
                    }
                }
            }
        }
        if by_po.is_empty() {
            map_charge.shrink(0);
        }
        Ok(SubjectReifiers {
            by_po,
            charge: map_charge,
        })
    }

    /// The reifiers of the triple `s p o` in `src`: RDF 1.2's `?r rdf:reifies <<( s p o )>>`
    /// and RDF 1.1's `?r rdf:subject s ; rdf:predicate p ; rdf:object o`.
    fn reifiers_of(&mut self, s: Id, p: Id, o: Id, src: Source) -> Result<Vec<Id>> {
        if !self.reifiers.contains_key(&(s, p, o)) {
            let mut found: Vec<(Id, u64)> = Vec::new();
            if let Some(reifies) = self.reifies {
                let tt_id = {
                    let (decode, triple) = self.decode_triple_evicting(s, p, o)?;
                    let tt_id = if let Some(triple) = triple {
                        let tt = Term::Triple(Box::new(triple));
                        self.ctx.snap.lookup_term(&tt)
                    } else {
                        None
                    };
                    drop(decode);
                    tt_id
                };
                if let Some(tt) = tt_id {
                    for [r, _, _, g] in self.quads_evicting(Perm::Pos, &[reifies.0, tt.0])? {
                        self.reserve(128)?;
                        found.push((r, g.0));
                    }
                }
            }
            if let Some([rs, rp, ro]) = self.statement {
                let mut use_exact_probe = self.hoisted_rdf11.is_none();
                if !use_exact_probe {
                    let match_len = self
                        .hoisted_rdf11
                        .as_ref()
                        .and_then(|idx| idx.by_po.get(&(p, o)))
                        .map_or(0, Vec::len);
                    if match_len > 0 {
                        let needed = (match_len as u64).saturating_mul(128);
                        let next = self.bytes.saturating_add(needed);
                        // Admit `found` before detaching `matches` from the charged hoist
                        // index. If the mandatory charge cannot fit while the hoist index
                        // is live, evict the hoist index (releasing its allocation and
                        // credit) and fall back cleanly to exact per-pair probes without
                        // double-reserving.
                        let (res, refused) = self.ctx.optional_eval(|| self.charge.resize(next));
                        match res {
                            Ok(()) if !refused => {
                                self.bytes = next;
                                let subj_idx = self.hoisted_rdf11.as_mut().unwrap();
                                let (matches, release_bytes) = subj_idx.take_raw(p, o);
                                if found.is_empty() {
                                    found = matches;
                                } else {
                                    found.extend(matches);
                                }
                                subj_idx.release_after_consume(release_bytes);
                            }
                            Ok(()) => {
                                self.evict_hoisted_rdf11();
                                use_exact_probe = true;
                            }
                            Err(ref err) if super::ctx::is_memory_refusal(err) => {
                                self.evict_hoisted_rdf11();
                                use_exact_probe = true;
                            }
                            Err(err) => return Err(err),
                        }
                    }
                }
                if use_exact_probe {
                    for [r, _, _, g] in self.quads(Perm::Pos, &[rs.0, s.0])? {
                        let has = |pred: Id, obj: Id| -> Result<bool> {
                            Ok(self
                                .quads(Perm::Spo, &[r.0, pred.0, obj.0])?
                                .iter()
                                .any(|q| q[3] == g))
                        };
                        if has(rp, p)? && has(ro, o)? {
                            self.reserve(128)?;
                            found.push((r, g.0));
                        }
                    }
                }
            }
            self.reserve(256)?;
            self.reifiers.insert((s, p, o), found);
        }
        self.reserve(self.reifiers[&(s, p, o)].len() as u64 * 32 + 256)?;
        Ok(self.reifiers[&(s, p, o)]
            .iter()
            .filter(|(_, g)| self.accepts(src, *g))
            .map(|(r, _)| *r)
            .collect())
    }

    /// The labels of the IRIs of the description, from the graphs they were found in.
    fn labels(&mut self) -> Result<()> {
        let mut preds = Vec::new();
        for p in [RDFS_LABEL, SKOS_PREF_LABEL] {
            if let Some(id) = self.ctx.lookup_existing_iri_checked(
                p,
                true,
                true,
                self.ctx.description.is_some(),
            )? {
                preds.push(id);
            }
        }
        let _linked_charge = DescriptionCharge::new(self.ctx, self.linked.len() as u64 * 64 + 256)?;
        let mut linked: Vec<(Id, Source)> = self.linked.iter().copied().collect();
        linked.sort_unstable_by_key(|(x, s)| {
            (
                x.0,
                match s {
                    Source::Default => 0,
                    Source::Named(g) => g.saturating_add(1),
                },
            )
        });
        for (x, src) in linked {
            self.ctx.check()?;
            for &lp in &preds {
                for [s, p, o, g] in self.quads(Perm::Spo, &[x.0, lp.0])? {
                    if self.accepts(src, g.0) {
                        self.emit(s, p, o, src)?;
                        if self.truncated {
                            return Ok(());
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod retained_output_tests {
    use super::*;
    use crate::sparql::{QueryOptions, query};
    use crate::store::{Store, StoreOptions};

    fn context() -> Arc<Ctx> {
        let store = Store::in_memory(StoreOptions::default());
        query(store.snapshot(), "ASK {}", &QueryOptions::default())
            .unwrap()
            .test_context()
            .clone()
    }
    fn graph(ctx: &Ctx) -> Described<'_> {
        let charge = DescriptionCharge::new(ctx, 128 << 10).unwrap();
        let triple = Triple::new(
            oxrdf::NamedNode::new_unchecked("urn:s"),
            oxrdf::NamedNode::new_unchecked("urn:p"),
            oxrdf::Literal::new_simple_literal("x".repeat(64 << 10)),
        );
        Described {
            triples: vec![triple],
            truncated: false,
            _charge: Some(charge),
        }
    }
    #[test]
    fn original_credit_transfers_without_returning_the_payload_admission() {
        let ctx = context();
        let baseline = ctx.live_bytes();
        let described = graph(&ctx);
        assert_eq!(ctx.live_bytes(), baseline + (128 << 10));
        let (triples, credit) = described.into_output(&ctx).unwrap();
        assert_eq!(triples.len(), 1);
        assert!(ctx.live_bytes() >= baseline + (64 << 10));
        assert!(ctx.live_bytes() < baseline + (128 << 10));
        drop(triples);
        assert!(ctx.live_bytes() >= baseline + (64 << 10));
        drop(credit);
        assert_eq!(ctx.live_bytes(), baseline);
    }
    #[test]
    fn foreign_context_refuses_and_returns_only_the_original_owner_credit() {
        let ctx = context();
        let foreign = context();
        let baseline = ctx.live_bytes();
        let other = foreign.live_bytes();
        assert!(matches!(
            graph(&ctx).into_output(&foreign),
            Err(Error::Invalid(_))
        ));
        assert_eq!(ctx.live_bytes(), baseline);
        assert_eq!(foreign.live_bytes(), other);
    }
}

#[cfg(test)]
mod reification_hoisting_tests {
    use super::*;
    use crate::access::{GraphAccess, GraphRule, Graphs};
    use crate::io::Source as LoadSource;
    use crate::sparql::{CursorOptions, QueryExecution, QueryOptions, query, query_cursor};
    use crate::store::{Store, StoreOptions};
    use oxrdfio::RdfFormat;
    use std::collections::BTreeSet;

    const EX: &str = "http://example.org/";

    #[test]
    fn stored_handler_shares_access_and_limit_across_resources() {
        let store = load_trig(
            "GRAPH <urn:open> { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 } GRAPH <urn:secret> { <urn:a> <urn:p> 42 }",
        );
        let q = "DESCRIBE <urn:a> <urn:b>";
        let visible = Graphs::Only(GraphRule::new(["urn:open"], &[]));
        let handler = super::StoredHandler::new(
            "query:test".into(),
            crate::sparql::parse_query(
                "CONSTRUCT { ?resource <urn:copy> ?o } WHERE { GRAPH ?g { ?resource <urn:p> ?o } }",
                None,
                &[],
            )
            .unwrap(),
        )
        .unwrap();
        let mut opts = QueryOptions {
            no_cache: true,
            describe_handler: Some(Arc::new(handler)),
            graphs: Some(Arc::new(GraphAccess {
                read: visible.clone(),
                write: visible,
                triples: None,
                views: Default::default(),
            })),
            ..Default::default()
        };
        opts.describe.mode = super::DescribeMode::parse("query:test").unwrap();
        let eager = eager_describe(&store, q, &opts);
        assert_eq!(eager.len(), 2, "{eager:?}");
        assert!(
            eager
                .iter()
                .all(|s| s.contains("urn:copy") && !s.contains("42"))
        );
        assert_eq!(eager, streamed_describe(&store, q, &opts));
        opts.describe.max_triples = Some(1);
        assert_eq!(eager_describe(&store, q, &opts).len(), 1);
        assert_eq!(streamed_describe(&store, q, &opts).len(), 1);
    }

    fn load_trig(trig: &str) -> Store {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[LoadSource::from_bytes(
                trig.as_bytes().to_vec(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();
        store
    }

    fn eager_describe(store: &Store, q: &str, opts: &QueryOptions) -> BTreeSet<String> {
        let res = query(store.snapshot(), q, opts).unwrap();
        res.triples().iter().map(ToString::to_string).collect()
    }

    fn streamed_describe(store: &Store, q: &str, opts: &QueryOptions) -> BTreeSet<String> {
        let copts = CursorOptions {
            batch_rows: 1,
            ..Default::default()
        };
        let QueryExecution::Graph(mut cur) =
            query_cursor(store.snapshot(), q, opts, &copts).unwrap()
        else {
            panic!("expected Graph cursor");
        };
        let mut out = BTreeSet::new();
        while let Some(batch) = cur.next_batch().unwrap() {
            for quad in batch.quads() {
                out.insert(
                    Triple::new(
                        quad.subject.clone(),
                        quad.predicate.clone(),
                        quad.object.clone(),
                    )
                    .to_string(),
                );
            }
        }
        out
    }

    /// Directly compares `reifiers_of` with hoisted `SubjectReifiers` against the unhoisted
    /// per-triple lookup across every outgoing triple of `subject_iri` and every visible source.
    fn assert_hoisted_matches_direct_oracle(
        store: &Store,
        subject_iri: &str,
        opts: &QueryOptions,
        explicit: bool,
    ) {
        let snap = store.snapshot();
        let mut ctx = Ctx::new(snap.clone());
        ctx.graphs = opts.graphs.clone();
        if !opts.default_graph_uris.is_empty() {
            ctx.dataset.default = Some(
                opts.default_graph_uris
                    .iter()
                    .filter_map(|u| snap.lookup_iri(u))
                    .collect(),
            );
        }
        if !opts.named_graph_uris.is_empty() {
            ctx.dataset.named = Some(
                opts.named_graph_uris
                    .iter()
                    .filter_map(|u| snap.lookup_iri(u))
                    .collect(),
            );
        }
        if let Some(access) = &opts.graphs {
            crate::sparql::restrict_ctx(&mut ctx, Some(access)).unwrap();
        }
        let setup = setup(&ctx, &opts.describe, explicit).unwrap();
        let make_describer = || Describer {
            ctx: &ctx,
            opts: &opts.describe,
            default: setup.default.clone(),
            named: setup.named.clone(),
            inferred: setup.inferred,
            reifies: setup.reifies,
            statement: setup.statement,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&ctx, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        let s_id = snap.lookup_iri(subject_iri).expect("subject present");
        let mut d_hoisted = make_describer();
        let mut d_direct = make_describer();
        let quads = d_hoisted.quads(Perm::Spo, &[s_id.0]).unwrap();
        d_hoisted.hoisted_rdf11 = Some(d_hoisted.index_subject_statements(s_id, &quads).unwrap());
        for &[s, p, o, g] in quads.iter() {
            let srcs: Vec<Source> = d_hoisted.sources(g.0).collect();
            for src in srcs {
                let got = d_hoisted.reifiers_of(s, p, o, src).unwrap();
                let want = d_direct.reifiers_of(s, p, o, src).unwrap();
                assert_eq!(
                    got, want,
                    "hoisted reifiers mismatch for ({s:?}, {p:?}, {o:?}) in {src:?}"
                );
            }
        }
    }

    #[test]
    fn multi_valued_rdf11_statements_and_graph_isolation() {
        let trig = format!(
            "@prefix ex: <{EX}> .
             @prefix rdf: <{RDF}> .
             ex:hub ex:p1 ex:o1, ex:o2, ex:o3 ;
                    ex:p2 ex:o1, ex:o2 .
             # Multi-valued statement covering all 4 pairings of (p1, p2) x (o1, o2).
             ex:mv rdf:subject ex:hub ;
                   rdf:predicate ex:p1, ex:p2 ;
                   rdf:object ex:o1, ex:o2 ;
                   ex:note \"mv-default\" .
             # Partial multi-valued statement: only (p1, o3) exists on ex:hub.
             ex:partial rdf:subject ex:hub ;
                        rdf:predicate ex:p1, ex:p_missing ;
                        rdf:object ex:o3, ex:o_missing ;
                        ex:note \"partial-default\" .
             # Statement with matching subject and predicate but no matching object.
             ex:nomatch rdf:subject ex:hub ;
                        rdf:predicate ex:p1 ;
                        rdf:object ex:o_missing ;
                        ex:note \"should-not-appear\" .
             GRAPH ex:g1 {{
                 ex:hub ex:p1 ex:o1, ex:o2 .
                 ex:sameId rdf:subject ex:hub ;
                           rdf:predicate ex:p1 ;
                           rdf:object ex:o1 ;
                           ex:note \"same-in-g1\" .
                 ex:split rdf:subject ex:hub ;
                          rdf:object ex:o1 ;
                          ex:note \"split-g1\" .
             }}
             GRAPH ex:g2 {{
                 ex:hub ex:p2 ex:o2 ;
                        ex:p1 ex:o2 .
                 ex:sameId rdf:subject ex:hub ;
                           rdf:predicate ex:p2 ;
                           rdf:object ex:o2 ;
                           ex:note \"same-in-g2\" .
                 ex:split rdf:predicate ex:p1 ;
                          ex:note \"split-g2\" .
             }}"
        );
        let store = load_trig(&trig);
        let q = format!("PREFIX ex: <{EX}> DESCRIBE ex:hub");
        let opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };

        assert_hoisted_matches_direct_oracle(&store, &format!("{EX}hub"), &opts, false);
        let eager = eager_describe(&store, &q, &opts);
        let streamed = streamed_describe(&store, &q, &opts);
        assert_eq!(eager, streamed);

        // Both multi-valued statements appear; non-matching and split-graph statements do not.
        assert!(eager.iter().any(|t| t.contains("mv-default")));
        assert!(eager.iter().any(|t| t.contains("partial-default")));
        assert!(!eager.iter().any(|t| t.contains("should-not-appear")));
        assert!(!eager.iter().any(|t| t.contains("split-g1")));
        assert!(!eager.iter().any(|t| t.contains("split-g2")));

        // Per-graph isolation for ex:sameId: FROM g1 gets only g1's annotation, FROM g2 gets only g2's.
        let opts_g1 = QueryOptions {
            no_cache: true,
            default_graph_uris: vec![format!("{EX}g1")],
            ..Default::default()
        };
        assert_hoisted_matches_direct_oracle(&store, &format!("{EX}hub"), &opts_g1, true);
        let g1_eager = eager_describe(&store, &q, &opts_g1);
        let g1_streamed = streamed_describe(&store, &q, &opts_g1);
        assert_eq!(g1_eager, g1_streamed);
        assert!(g1_eager.iter().any(|t| t.contains("same-in-g1")));
        assert!(!g1_eager.iter().any(|t| t.contains("same-in-g2")));

        // Even in g1+g2 union default, ex:sameId must NOT cross-pair (p1 from g1, o2 from g2)
        // when querying a graph containing only (hub, p1, o2).
        let trig_cross = format!(
            "@prefix ex: <{EX}> .
             @prefix rdf: <{RDF}> .
             GRAPH ex:g1 {{
                 ex:hub ex:p1 ex:o2 ; ex:p9 ex:o9 .
                 ex:sameId rdf:subject ex:hub ; rdf:predicate ex:p1 ; rdf:object ex:o1 ;
                           ex:note \"cross-must-not-match\" .
             }}
             GRAPH ex:g2 {{
                 ex:sameId rdf:subject ex:hub ; rdf:predicate ex:p2 ; rdf:object ex:o2 ;
                           ex:note \"cross-must-not-match\" .
             }}"
        );
        let store_cross = load_trig(&trig_cross);
        let opts_union = QueryOptions {
            no_cache: true,
            default_graph_uris: vec![format!("{EX}g1"), format!("{EX}g2")],
            ..Default::default()
        };
        assert_hoisted_matches_direct_oracle(&store_cross, &format!("{EX}hub"), &opts_union, true);
        let cross = eager_describe(&store_cross, &q, &opts_union);
        assert!(!cross.iter().any(|t| t.contains("cross-must-not-match")));
    }

    #[test]
    fn high_degree_subject_mixed_rdf11_and_rdf12_parity() {
        let mut trig = format!("@prefix ex: <{EX}> .\n@prefix rdf: <{RDF}> .\n");
        for i in 0..100 {
            trig.push_str(&format!("ex:hub ex:p{i} ex:o{i} .\n"));
            if i % 10 == 0 {
                trig.push_str(&format!(
                    "ex:st11_{i} a rdf:Statement ; rdf:subject ex:hub ; rdf:predicate ex:p{i} ; rdf:object ex:o{i} ; ex:tag \"v11-{i}\" .\n"
                ));
            }
            if i % 7 == 0 {
                trig.push_str(&format!(
                    "ex:st12_{i} rdf:reifies <<( ex:hub ex:p{i} ex:o{i} )>> ; ex:tag \"v12-{i}\" .\n"
                ));
            }
        }
        // Multi-valued RDF 1.1 statement spanning several triples on the high-degree hub.
        trig.push_str(
            "ex:mvHub rdf:subject ex:hub ; rdf:predicate ex:p3, ex:p4 ; rdf:object ex:o3, ex:o4 ; ex:tag \"mv-hub\" .\n",
        );
        // Nested RDF 1.2 reifier of a reifier's triple.
        trig.push_str(
            "ex:st12_nested rdf:reifies <<( ex:st12_0 ex:tag \"v12-0\" )>> ; ex:nested \"yes\" .\n",
        );
        // High-degree subject with zero rdf:subject statements (empty fast exit).
        for i in 0..80 {
            trig.push_str(&format!("ex:hubEmpty ex:p{i} ex:e{i} .\n"));
        }
        let store = load_trig(&trig);

        let modes = [
            DescribeOptions::default(),
            DescribeOptions {
                mode: DescribeMode::Scbd,
                ..Default::default()
            },
            DescribeOptions {
                mode: DescribeMode::Outgoing,
                ..Default::default()
            },
            DescribeOptions {
                reifiers: false,
                ..Default::default()
            },
            DescribeOptions {
                max_triples: Some(25),
                ..Default::default()
            },
            DescribeOptions {
                max_depth: Some(2),
                ..Default::default()
            },
        ];

        for desc_opts in &modes {
            let opts = QueryOptions {
                no_cache: true,
                describe: desc_opts.clone(),
                ..Default::default()
            };
            assert_hoisted_matches_direct_oracle(&store, &format!("{EX}hub"), &opts, false);
            assert_hoisted_matches_direct_oracle(&store, &format!("{EX}hubEmpty"), &opts, false);

            for subj in ["ex:hub", "ex:hubEmpty"] {
                let q = format!("PREFIX ex: <{EX}> DESCRIBE {subj}");
                let eager = eager_describe(&store, &q, &opts);
                let streamed = streamed_describe(&store, &q, &opts);
                assert_eq!(
                    eager, streamed,
                    "eager vs streamed mismatch for {subj} {desc_opts:?}"
                );
            }
        }

        // Verify both RDF 1.1 and RDF 1.2 (including nested and dual-reified triple 0) are present.
        let cbd_opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };
        let cbd = eager_describe(
            &store,
            &format!("PREFIX ex: <{EX}> DESCRIBE ex:hub"),
            &cbd_opts,
        );
        assert!(cbd.iter().any(|t| t.contains("v11-0")));
        assert!(cbd.iter().any(|t| t.contains("v12-0")));
        assert!(cbd.iter().any(|t| t.contains("v11-70")));
        assert!(cbd.iter().any(|t| t.contains("v12-70")));
        assert!(cbd.iter().any(|t| t.contains("mv-hub")));
        assert!(cbd.iter().any(|t| t.contains("yes")));
    }

    #[test]
    fn visibility_masks_and_dataset_scoping_do_not_leak_hidden_reifiers() {
        let trig = format!(
            "@prefix ex: <{EX}> .
             @prefix rdf: <{RDF}> .
             ex:hub ex:p1 ex:o1 ; ex:p2 ex:o2 .
             ex:stDef rdf:subject ex:hub ; rdf:predicate ex:p1 ; rdf:object ex:o1 ; ex:note \"def-reif\" .
             GRAPH ex:g1 {{
                 ex:hub ex:p1 ex:o1 ; ex:p2 ex:o2 .
                 ex:stG1 rdf:subject ex:hub ; rdf:predicate ex:p1 ; rdf:object ex:o1 ; ex:note \"g1-reif\" .
             }}
             GRAPH ex:g2 {{
                 ex:stG2 rdf:subject ex:hub ; rdf:predicate ex:p2 ; rdf:object ex:o2 ; ex:note \"g2-reif\" .
             }}
             GRAPH ex:secret {{
                 ex:stSecret rdf:subject ex:hub ; rdf:predicate ex:p1, ex:p2 ; rdf:object ex:o1, ex:o2 ; ex:note \"secret-reif\" .
                 ex:stSecret12 rdf:reifies <<( ex:hub ex:p1 ex:o1 )>> ; ex:note \"secret-12\" .
             }}"
        );
        let store = load_trig(&trig);
        let q = format!("PREFIX ex: <{EX}> DESCRIBE ex:hub");

        // 1. GraphAccess ACL hiding ex:secret and ex:g2: only default and ex:g1 are visible.
        let visible_graphs = Graphs::Only(GraphRule::new(["default", &format!("{EX}g1")], &[]));
        let acl_opts = QueryOptions {
            no_cache: true,
            graphs: Some(Arc::new(GraphAccess {
                read: visible_graphs.clone(),
                write: visible_graphs,
                triples: None,
                views: Default::default(),
            })),
            ..Default::default()
        };
        assert_hoisted_matches_direct_oracle(&store, &format!("{EX}hub"), &acl_opts, false);
        let acl_eager = eager_describe(&store, &q, &acl_opts);
        let acl_streamed = streamed_describe(&store, &q, &acl_opts);
        assert_eq!(acl_eager, acl_streamed);
        assert!(acl_eager.iter().any(|t| t.contains("def-reif")));
        assert!(acl_eager.iter().any(|t| t.contains("g1-reif")));
        assert!(!acl_eager.iter().any(|t| t.contains("g2-reif")));
        assert!(!acl_eager.iter().any(|t| t.contains("secret-reif")));
        assert!(!acl_eager.iter().any(|t| t.contains("secret-12")));

        // 2. Union default graph FROM <ex:g1> FROM <ex:g2>: triple in g1 + RDF 1.1 reifier in g2
        // share Source::Default, while ex:secret stays hidden.
        let union_opts = QueryOptions {
            no_cache: true,
            default_graph_uris: vec![format!("{EX}g1"), format!("{EX}g2")],
            ..Default::default()
        };
        assert_hoisted_matches_direct_oracle(&store, &format!("{EX}hub"), &union_opts, true);
        let union_eager = eager_describe(&store, &q, &union_opts);
        let union_streamed = streamed_describe(&store, &q, &union_opts);
        assert_eq!(union_eager, union_streamed);
        assert!(union_eager.iter().any(|t| t.contains("g1-reif")));
        assert!(union_eager.iter().any(|t| t.contains("g2-reif")));
        assert!(!union_eager.iter().any(|t| t.contains("def-reif")));
        assert!(!union_eager.iter().any(|t| t.contains("secret-reif")));

        // 3. FROM NAMED <ex:g1> only: neither default, g2, nor secret leaks.
        let named_opts = QueryOptions {
            no_cache: true,
            named_graph_uris: vec![format!("{EX}g1")],
            ..Default::default()
        };
        assert_hoisted_matches_direct_oracle(&store, &format!("{EX}hub"), &named_opts, true);
        let named_eager = eager_describe(&store, &q, &named_opts);
        let named_streamed = streamed_describe(&store, &q, &named_opts);
        assert_eq!(named_eager, named_streamed);
        assert!(named_eager.iter().any(|t| t.contains("g1-reif")));
        assert!(!named_eager.iter().any(|t| t.contains("def-reif")));
        assert!(!named_eager.iter().any(|t| t.contains("g2-reif")));
        assert!(!named_eager.iter().any(|t| t.contains("secret-reif")));
    }

    #[test]
    fn temporary_candidate_statement_map_charges_query_memory() {
        let mut trig = format!("@prefix ex: <{EX}> .\n@prefix rdf: <{RDF}> .\n");
        for i in 0..64 {
            trig.push_str(&format!("ex:hub ex:p{i} ex:o{i} .\n"));
            trig.push_str(&format!(
                "ex:st{i} rdf:subject ex:hub ; rdf:predicate ex:p{i} ; rdf:object ex:o{i} .\n"
            ));
        }
        let store = load_trig(&trig);
        let snap = store.snapshot();
        let s_id = snap.lookup_iri(&format!("{EX}hub")).unwrap();
        let desc_opts = DescribeOptions::default();

        // 1. Live bytes rise while SubjectReifiers is held and return to baseline on drop.
        let ctx = Ctx::new(snap.clone());
        let st = setup(&ctx, &desc_opts, false).unwrap();
        let d = Describer {
            ctx: &ctx,
            opts: &desc_opts,
            default: st.default.clone(),
            named: st.named.clone(),
            inferred: st.inferred,
            reifies: st.reifies,
            statement: st.statement,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&ctx, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        let quads = d.quads(Perm::Spo, &[s_id.0]).unwrap();
        let baseline = ctx.live_bytes();
        let indexed = d.index_subject_statements(s_id, &quads).unwrap();
        assert_eq!(indexed.by_po.len(), 64);
        assert!(
            ctx.live_bytes() > baseline + 8 * 1024,
            "temporary candidate map must charge query memory (baseline={baseline}, live={})",
            ctx.live_bytes()
        );
        drop(indexed);
        assert_eq!(ctx.live_bytes(), baseline);

        // 2. Tight memory cap refuses oversized temporary candidate map cleanly.
        let mut tight = Ctx::new(snap.clone());
        let st2 = setup(&tight, &desc_opts, false).unwrap();
        let d_probe = Describer {
            ctx: &tight,
            opts: &desc_opts,
            default: st2.default.clone(),
            named: st2.named.clone(),
            inferred: st2.inferred,
            reifies: st2.reifies,
            statement: st2.statement,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&tight, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        let quads2 = d_probe.quads(Perm::Spo, &[s_id.0]).unwrap();
        let quads_vec: Vec<[Id; 4]> = quads2.to_vec();
        drop(quads2);
        drop(d_probe);
        tight.mem_limit = tight.live_bytes() + 12 * 1024;
        let d_tight = Describer {
            ctx: &tight,
            opts: &desc_opts,
            default: st2.default,
            named: st2.named,
            inferred: st2.inferred,
            reifies: st2.reifies,
            statement: st2.statement,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&tight, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        assert!(matches!(
            d_tight.index_subject_statements(s_id, &quads_vec),
            Err(Error::BudgetExceeded { .. })
        ));
    }

    #[test]
    fn hoisting_falls_back_to_exact_probes_on_row_and_memory_budget() {
        // Fixture from review: ex:s has 2 outgoing triples (o1, o2), while ex:r has
        // rdf:subject ex:s, rdf:predicate ex:p, and 9 rdf:object values. Under
        // max_rows = Some(8) and max_depth = Some(1), the broad rdf:object scan in
        // hoisting exceeds max_rows, so DESCRIBE must fall back cleanly to exact
        // per-pair probes and succeed on both triples.
        let mut trig = format!(
            "@prefix ex: <{EX}> .\n@prefix rdf: <{RDF}> .\n\
             ex:s ex:p ex:o1, ex:o2 .\n\
             ex:r rdf:subject ex:s ; rdf:predicate ex:p ; rdf:object ex:o1"
        );
        for i in 1..=8 {
            trig.push_str(&format!(", ex:other{i}"));
        }
        trig.push_str(" .\n");
        let store = load_trig(&trig);
        let q = format!("PREFIX ex: <{EX}> DESCRIBE ex:s");

        let baseline_opts = QueryOptions {
            no_cache: true,
            describe: DescribeOptions {
                max_depth: Some(1),
                ..Default::default()
            },
            ..Default::default()
        };
        let want = eager_describe(&store, &q, &baseline_opts);
        assert_eq!(want.len(), 2);

        let row_capped_opts = QueryOptions {
            max_rows: Some(8),
            ..baseline_opts.clone()
        };
        let got_eager = eager_describe(&store, &q, &row_capped_opts);
        let got_streamed = streamed_describe(&store, &q, &row_capped_opts);
        assert_eq!(got_eager, want);
        assert_eq!(got_streamed, want);

        // Memory-budget fallback: a broad rdf:object scan with 200 values exceeds a tight
        // memory budget that exact per-pair probes satisfy.
        let mut mem_trig = format!(
            "@prefix ex: <{EX}> .\n@prefix rdf: <{RDF}> .\n\
             ex:s ex:p ex:o1, ex:o2 .\n\
             ex:r rdf:subject ex:s ; rdf:predicate ex:p ; rdf:object ex:o1"
        );
        for i in 0..200 {
            mem_trig.push_str(&format!(", ex:filler{i}"));
        }
        mem_trig.push_str(" .\n");
        let mem_store = load_trig(&mem_trig);
        let snap = mem_store.snapshot();
        let s_id = snap.lookup_iri(&format!("{EX}s")).unwrap();

        // Measure the exact memory needed by hoisting vs exact probes.
        let desc_opts = DescribeOptions {
            max_depth: Some(1),
            ..Default::default()
        };
        let mut tight_ctx = Ctx::new(snap.clone());
        // 200 obj_quads * 128 bytes = 25.6 KiB > 20 KiB, whereas exact probes need ~12 KiB.
        tight_ctx.mem_limit = 20 * 1024;
        let setup_val = setup(&tight_ctx, &desc_opts, false).unwrap();
        let mut d = Describer {
            ctx: &tight_ctx,
            opts: &desc_opts,
            default: setup_val.default,
            named: setup_val.named,
            inferred: setup_val.inferred,
            reifies: setup_val.reifies,
            statement: setup_val.statement,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&tight_ctx, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        d.describe_all(vec![s_id], true).unwrap();
        assert_eq!(
            d.out.len(),
            2,
            "both triples of ex:s must succeed via fallback"
        );
        assert!(
            !tight_ctx.has_memory_failure(),
            "optional hoisting memory refusal must not latch ctx memory failure"
        );
    }

    #[test]
    fn retained_hoist_index_evicts_before_crowding_out_exact_probe_peak() {
        // Fixture from review: 1 subject with 256 outgoing triples + 1 reifier matching
        // all 256 objects, `max_depth = Some(1)`. Set the memory cap to the exact-probe
        // peak and verify hoisting succeeds AND the entire description completes cleanly.
        const N: usize = 256;
        let mut trig = format!("@prefix ex: <{EX}> .\n@prefix rdf: <{RDF}> .\n");
        for i in 0..N {
            trig.push_str(&format!("ex:s ex:p ex:o{i} .\n"));
        }
        trig.push_str("ex:r rdf:subject ex:s ; rdf:predicate ex:p");
        for i in 0..N {
            trig.push_str(&format!(" ; rdf:object ex:o{i}"));
        }
        trig.push_str(" .\n");
        let store = load_trig(&trig);
        let snap = store.snapshot();
        let s_id = snap.lookup_iri(&format!("{EX}s")).unwrap();
        let desc_opts = DescribeOptions {
            max_depth: Some(1),
            ..Default::default()
        };

        // 1. Measure the exact-probe peak and baseline triples with hoisting disabled.
        let exact_ctx = Ctx::new(snap.clone());
        let exact_st = setup(&exact_ctx, &desc_opts, false).unwrap();
        let mut exact_d = Describer {
            ctx: &exact_ctx,
            opts: &desc_opts,
            default: exact_st.default,
            named: exact_st.named,
            inferred: exact_st.inferred,
            reifies: exact_st.reifies,
            statement: exact_st.statement,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&exact_ctx, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        DISABLE_HOIST.with(|f| f.set(true));
        exact_d.describe_all(vec![s_id], true).unwrap();
        DISABLE_HOIST.with(|f| f.set(false));
        let exact_peak = exact_ctx.mem_peak();
        let want: BTreeSet<String> = exact_d.out.iter().map(ToString::to_string).collect();
        assert_eq!(want.len(), N);

        // 2. Cap memory at the exact-probe peak with hoisting enabled: hoisting must
        //    succeed initially, evict cleanly if needed before crowding out later
        //    mandatory traversal charges, and emit all 256 triples cleanly.
        let mut capped_ctx = Ctx::new(snap.clone());
        capped_ctx.mem_limit = exact_peak;
        let capped_st = setup(&capped_ctx, &desc_opts, false).unwrap();
        let mut capped_d = Describer {
            ctx: &capped_ctx,
            opts: &desc_opts,
            default: capped_st.default,
            named: capped_st.named,
            inferred: capped_st.inferred,
            reifies: capped_st.reifies,
            statement: capped_st.statement,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&capped_ctx, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        HOIST_BUILDS.with(|c| c.set(0));
        capped_d.describe_all(vec![s_id], true).unwrap();
        assert!(
            HOIST_BUILDS.with(std::cell::Cell::get) >= 1,
            "hoisting must succeed under exact-probe peak cap ({exact_peak} bytes)"
        );
        assert!(
            !capped_ctx.has_memory_failure(),
            "evicting optional hoist index must not latch ctx memory failure"
        );
        let got: BTreeSet<String> = capped_d.out.iter().map(ToString::to_string).collect();
        assert_eq!(got, want);

        // 3. End-to-end eager `query` and streamed `query_cursor` capped at exact-probe peak.
        let q = format!("PREFIX ex: <{EX}> DESCRIBE ex:s");
        let base_opts = QueryOptions {
            no_cache: true,
            describe: desc_opts.clone(),
            ..Default::default()
        };
        DISABLE_HOIST.with(|f| f.set(true));
        let exact_query_res = query(snap.clone(), &q, &base_opts).unwrap();
        DISABLE_HOIST.with(|f| f.set(false));
        let exact_query_peak = exact_query_res.mem_peak_bytes;

        let capped_query_opts = QueryOptions {
            max_memory_bytes: Some(exact_query_peak),
            ..base_opts.clone()
        };
        HOIST_BUILDS.with(|c| c.set(0));
        let eager_got = eager_describe(&store, &q, &capped_query_opts);
        assert!(
            HOIST_BUILDS.with(std::cell::Cell::get) >= 1,
            "end-to-end eager DESCRIBE must build hoist index under exact-probe query peak"
        );
        assert_eq!(eager_got, want);

        // Streamed cursor capped at its own exact-probe peak.
        let copts = CursorOptions {
            batch_rows: 1,
            ..Default::default()
        };
        DISABLE_HOIST.with(|f| f.set(true));
        let QueryExecution::Graph(mut exact_cur) =
            query_cursor(snap, &q, &base_opts, &copts).unwrap()
        else {
            panic!("expected Graph cursor");
        };
        while exact_cur.next_batch().unwrap().is_some() {}
        DISABLE_HOIST.with(|f| f.set(false));
        let exact_streamed_peak = exact_cur.stats().mem_peak_bytes;

        let capped_streamed_opts = QueryOptions {
            max_memory_bytes: Some(exact_streamed_peak.saturating_add(64)),
            ..base_opts
        };
        HOIST_BUILDS.with(|c| c.set(0));
        let streamed_got = streamed_describe(&store, &q, &capped_streamed_opts);
        assert!(
            HOIST_BUILDS.with(std::cell::Cell::get) >= 1,
            "end-to-end streamed DESCRIBE must build hoist index under exact-probe cursor peak"
        );
        assert_eq!(streamed_got, want);
    }

    #[test]
    fn sparse_multi_valued_reifier_uses_linear_pair_checks() {
        // Subject with D = 200 distinct (p_i, o_i) pairs and one sparse multi-valued
        // reifier carrying all 200 predicates and all 200 objects (Cartesian product
        // = 40,000, outgoing pairs = 200).
        const D: usize = 200;
        let mut trig = format!("@prefix ex: <{EX}> .\n@prefix rdf: <{RDF}> .\n");
        for i in 0..D {
            trig.push_str(&format!("ex:sparse ex:p{i} ex:o{i} .\n"));
        }
        trig.push_str("ex:rSparse rdf:subject ex:sparse ; ex:tag \"sparse-mv\"");
        for i in 0..D {
            trig.push_str(&format!(" ; rdf:predicate ex:p{i} ; rdf:object ex:o{i}"));
        }
        trig.push_str(" .\n");

        let store = load_trig(&trig);
        let snap = store.snapshot();
        let s_id = snap.lookup_iri(&format!("{EX}sparse")).unwrap();
        let desc_opts = DescribeOptions::default();
        let ctx = Ctx::new(snap);
        let st = setup(&ctx, &desc_opts, false).unwrap();
        let d = Describer {
            ctx: &ctx,
            opts: &desc_opts,
            default: st.default,
            named: st.named,
            inferred: st.inferred,
            reifies: st.reifies,
            statement: st.statement,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&ctx, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        let quads = d.quads(Perm::Spo, &[s_id.0]).unwrap();
        assert_eq!(quads.len(), D);
        HOIST_PAIR_CHECKS.with(|c| c.set(0));
        let indexed = d.index_subject_statements(s_id, &quads).unwrap();
        let checks = HOIST_PAIR_CHECKS.with(|c| c.get());
        assert_eq!(indexed.by_po.len(), D);
        assert_eq!(
            checks,
            D,
            "sparse multi-valued reifier must inspect outgoing pairs linearly ({D}), not Cartesian ({})",
            D * D
        );

        let opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };
        assert_hoisted_matches_direct_oracle(&store, &format!("{EX}sparse"), &opts, false);
        let q = format!("PREFIX ex: <{EX}> DESCRIBE ex:sparse");
        let eager = eager_describe(&store, &q, &opts);
        let streamed = streamed_describe(&store, &q, &opts);
        assert_eq!(eager, streamed);
        assert!(eager.iter().any(|t| t.contains("sparse-mv")));
    }

    #[test]
    fn describe_hoisting_eligibility_and_graph_grouping_poll_cancellation() {
        use std::sync::atomic::Ordering;

        // 1. `has_multiple_uncached_triples` polls periodically and cancels immediately.
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let desc_opts = DescribeOptions::default();
        let d = Describer {
            ctx: &ctx,
            opts: &desc_opts,
            default: Some(GraphFilter::Default),
            named: None,
            inferred: None,
            reifies: None,
            statement: None,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&ctx, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        // 10,000 quads in an invisible named graph force the eligibility scan through all items.
        let invisible_quads: Vec<[Id; 4]> = (0..10_000u64)
            .map(|i| [Id(1), Id(10 + i), Id(100_000 + i), Id(999)])
            .collect();
        let c0 = super::super::ctx::CHECKS.with(std::cell::Cell::get);
        assert!(
            !d.has_multiple_uncached_triples(&invisible_quads, None)
                .unwrap()
        );
        let polls = super::super::ctx::CHECKS.with(std::cell::Cell::get) - c0;
        assert!(
            polls >= 3,
            "eligibility pass over 10,000 quads must poll >= 3 times, got {polls}"
        );
        ctx.cancel.store(true, Ordering::Relaxed);
        let c1 = super::super::ctx::CHECKS.with(std::cell::Cell::get);
        assert!(matches!(
            d.has_multiple_uncached_triples(&invisible_quads, None),
            Err(Error::Cancelled)
        ));
        assert_eq!(
            super::super::ctx::CHECKS.with(std::cell::Cell::get) - c1,
            1,
            "cancelled eligibility pass must abort on its first poll"
        );

        // 2. Same-reifier graph grouping loop AND empty-bucket per-graph join loop in
        //    `index_subject_statements`: subtract the exact `quads(...)` scan polls so a
        //    missing inner poll in EITHER loop strictly fails this test.
        const N_GRAPHS: usize = 9_000;
        let mut trig = format!(
            "@prefix ex: <{EX}> .\n@prefix rdf: <{RDF}> .\n\
             ex:s ex:p1 ex:o1 ; ex:p2 ex:o2 .\n"
        );
        for g in 0..N_GRAPHS {
            trig.push_str(&format!("GRAPH ex:g{g} {{ ex:r rdf:subject ex:s . }}\n"));
        }
        // Only g0 has an `rdf:predicate` matching `ex:s`, and `ex:r` has 0 `rdf:object`
        // triples, so the per-graph join pass visits all 9,000 empty buckets.
        trig.push_str("GRAPH ex:g0 { ex:r rdf:predicate ex:p1 . }\n");
        trig.push_str("ex:dummy rdf:object ex:o1 .\n");
        let gstore = load_trig(&trig);
        let gsnap = gstore.snapshot();
        let s_id = gsnap.lookup_iri(&format!("{EX}s")).unwrap();
        let r_id = gsnap.lookup_iri(&format!("{EX}r")).unwrap();
        let gctx = Ctx::new(gsnap);
        let gst = setup(&gctx, &desc_opts, false).unwrap();
        let [rs, rp, ro] = gst.statement.unwrap();

        // 2a. Invisible graphs: isolates the same-reifier grouping inner loop (skips pred/obj/join).
        let gd_invisible = Describer {
            ctx: &gctx,
            opts: &desc_opts,
            default: Some(GraphFilter::Default),
            named: None,
            inferred: gst.inferred,
            reifies: gst.reifies,
            statement: gst.statement,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&gctx, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        let quads = gd_invisible.quads(Perm::Spo, &[s_id.0]).unwrap();
        let s0 = super::super::ctx::CHECKS.with(std::cell::Cell::get);
        let _ = gd_invisible.quads(Perm::Pos, &[rs.0, s_id.0]).unwrap();
        let pos_scan_polls = super::super::ctx::CHECKS.with(std::cell::Cell::get) - s0;

        let t0 = super::super::ctx::CHECKS.with(std::cell::Cell::get);
        let _ = gd_invisible.index_subject_statements(s_id, &quads).unwrap();
        let invisible_total = super::super::ctx::CHECKS.with(std::cell::Cell::get) - t0;
        let invisible_inner = invisible_total.saturating_sub(pos_scan_polls);
        // 1 outer `while` poll + at least 2 inner polls over 9,000 grouped graphs.
        assert!(
            invisible_inner >= 3,
            "same-reifier graph grouping loop must poll internally (total={invisible_total}, scan={pos_scan_polls}, inner={invisible_inner})"
        );

        // 2b. Visible graphs with 1 predicate in g0 and 0 objects: exercises BOTH the
        //     grouping inner loop AND the empty-bucket per-graph join loop (9,000 iterations).
        let gd_visible = Describer {
            ctx: &gctx,
            opts: &desc_opts,
            default: Some(GraphFilter::Default),
            named: Some(GraphFilter::Named),
            inferred: gst.inferred,
            reifies: gst.reifies,
            statement: gst.statement,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&gctx, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        let s1 = super::super::ctx::CHECKS.with(std::cell::Cell::get);
        let _ = gd_visible.quads(Perm::Pos, &[rs.0, s_id.0]).unwrap();
        let _ = gd_visible.quads(Perm::Spo, &[r_id.0, rp.0]).unwrap();
        let _ = gd_visible.quads(Perm::Spo, &[r_id.0, ro.0]).unwrap();
        let all_scan_polls = super::super::ctx::CHECKS.with(std::cell::Cell::get) - s1;

        let t1 = super::super::ctx::CHECKS.with(std::cell::Cell::get);
        let _ = gd_visible.index_subject_statements(s_id, &quads).unwrap();
        let visible_total = super::super::ctx::CHECKS.with(std::cell::Cell::get) - t1;
        let visible_inner = visible_total.saturating_sub(all_scan_polls);
        // Grouping (9,000 steps) + empty-bucket per-graph join (9,000 steps) = >= 4 inner polls
        // plus 1 outer `while` poll = >= 5 polls above the raw `quads(...)` scans.
        assert!(
            visible_inner >= invisible_inner + 2 && visible_inner >= 5,
            "per-graph join loop must poll before empty-bucket continue (visible_inner={visible_inner}, invisible_inner={invisible_inner}, scan={all_scan_polls})"
        );

        gctx.cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            gd_visible.index_subject_statements(s_id, &quads),
            Err(Error::Cancelled)
        ));
    }

    #[test]
    fn live_credit_covers_decode_and_detached_reifiers_under_pressure() {
        // 1. `decode_triple_evicting` returns a live `Charge<'_>` covering the decoded
        //    triple until dropped, preventing any uncharged window during emit or RDF 1.2 lookup.
        let big = "a".repeat(32 * 1024);
        let trig_decode = format!(
            "@prefix ex: <{EX}> .\n@prefix rdf: <{RDF}> .\n\
             ex:s ex:big \"{big}\" ; ex:small \"ok\" .\n\
             ex:r rdf:subject ex:s ; rdf:predicate ex:small ; rdf:object \"ok\" .\n"
        );
        let store_decode = load_trig(&trig_decode);
        let snap_decode = store_decode.snapshot();
        let s_id = snap_decode.lookup_iri(&format!("{EX}s")).unwrap();
        let p_big = snap_decode.lookup_iri(&format!("{EX}big")).unwrap();
        let desc_opts = DescribeOptions::default();
        let ctx_decode = Ctx::new(snap_decode);
        let st_decode = setup(&ctx_decode, &desc_opts, false).unwrap();
        let mut d_decode = Describer {
            ctx: &ctx_decode,
            opts: &desc_opts,
            default: st_decode.default,
            named: st_decode.named,
            inferred: st_decode.inferred,
            reifies: st_decode.reifies,
            statement: st_decode.statement,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&ctx_decode, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        let quads_decode = d_decode.quads(Perm::Spo, &[s_id.0]).unwrap();
        let o_big = quads_decode
            .iter()
            .find(|q| q[1] == p_big)
            .expect("big literal quad")[2];
        let baseline = ctx_decode.live_bytes();
        let (decode_guard, triple) = d_decode.decode_triple_evicting(s_id, p_big, o_big).unwrap();
        assert!(triple.is_some());
        assert!(
            ctx_decode.live_bytes() >= baseline + 32 * 1024,
            "decoded triple must remain charged while guard is held (baseline={baseline}, live={})",
            ctx_decode.live_bytes()
        );
        drop(triple);
        drop(decode_guard);
        assert_eq!(ctx_decode.live_bytes(), baseline);

        // 2. Detached reifier candidate vectors keep hoist credit until consumed/released,
        //    and if `found`'s mandatory charge cannot fit while the hoist index is live,
        //    `reifiers_of` evicts the hoist index and falls back cleanly to exact probes.
        const N_REIF: usize = 64;
        let mut trig_reif = format!(
            "@prefix ex: <{EX}> .\n@prefix rdf: <{RDF}> .\n\
             ex:s ex:p ex:o1, ex:o2 .\n"
        );
        for i in 0..N_REIF {
            trig_reif.push_str(&format!(
                "ex:r1_{i} rdf:subject ex:s ; rdf:predicate ex:p ; rdf:object ex:o1 .\n\
                 ex:r2_{i} rdf:subject ex:s ; rdf:predicate ex:p ; rdf:object ex:o2 .\n"
            ));
        }
        let store_reif = load_trig(&trig_reif);
        let snap_reif = store_reif.snapshot();
        let s_reif = snap_reif.lookup_iri(&format!("{EX}s")).unwrap();
        let p_reif = snap_reif.lookup_iri(&format!("{EX}p")).unwrap();
        let o1_reif = snap_reif.lookup_iri(&format!("{EX}o1")).unwrap();
        let o2_reif = snap_reif.lookup_iri(&format!("{EX}o2")).unwrap();

        // 2a. `take_raw` preserves hoist credit while `matches` is live; `release_after_consume` releases it.
        let ctx_raw = Ctx::new(snap_reif.clone());
        let st_raw = setup(&ctx_raw, &desc_opts, false).unwrap();
        let d_raw = Describer {
            ctx: &ctx_raw,
            opts: &desc_opts,
            default: st_raw.default,
            named: st_raw.named,
            inferred: st_raw.inferred,
            reifies: st_raw.reifies,
            statement: st_raw.statement,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&ctx_raw, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        let quads_raw = d_raw.quads(Perm::Spo, &[s_reif.0]).unwrap();
        let mut idx_raw = d_raw.index_subject_statements(s_reif, &quads_raw).unwrap();
        let before_take = ctx_raw.live_bytes();
        let (detached, rel) = idx_raw.take_raw(p_reif, o1_reif);
        assert_eq!(detached.len(), N_REIF);
        assert_eq!(
            ctx_raw.live_bytes(),
            before_take,
            "hoist credit must remain live while detached candidate vec is still alive"
        );
        drop(detached);
        idx_raw.release_after_consume(rel);
        assert!(
            ctx_raw.live_bytes() < before_take,
            "credit must shrink after detached candidate vec is consumed/dropped"
        );
        let (detached2, rel2) = idx_raw.take_raw(p_reif, o2_reif);
        assert_eq!(detached2.len(), N_REIF);
        drop(detached2);
        idx_raw.release_after_consume(rel2);
        assert_eq!(idx_raw.charge.bytes, 0);

        // 2b. When `found`'s mandatory charge (128 B) cannot fit alongside the live hoist
        //     index, `reifiers_of` evicts the hoist index and falls back cleanly to exact
        //     probes without latching `has_memory_failure()`.
        let mut trig_evict = format!(
            "@prefix ex: <{EX}> .\n@prefix rdf: <{RDF}> .\n\
             ex:s ex:p ex:o0"
        );
        for i in 1..256 {
            trig_evict.push_str(&format!(", ex:o{i}"));
        }
        trig_evict.push_str(" .\nex:r rdf:subject ex:s ; rdf:predicate ex:p");
        for i in 0..256 {
            trig_evict.push_str(&format!(" ; rdf:object ex:o{i}"));
        }
        trig_evict.push_str(" .\n");
        let store_evict = load_trig(&trig_evict);
        let snap_evict = store_evict.snapshot();
        let s_ev = snap_evict.lookup_iri(&format!("{EX}s")).unwrap();
        let p_ev = snap_evict.lookup_iri(&format!("{EX}p")).unwrap();
        let o0_ev = snap_evict.lookup_iri(&format!("{EX}o0")).unwrap();
        let mut ctx_ev = Ctx::new(snap_evict);
        ctx_ev.mem_limit = 256 * 1024;
        let st_ev = setup(&ctx_ev, &desc_opts, false).unwrap();
        let mut d_ev = Describer {
            ctx: &ctx_ev,
            opts: &desc_opts,
            default: st_ev.default,
            named: st_ev.named,
            inferred: st_ev.inferred,
            reifies: st_ev.reifies,
            statement: st_ev.statement,
            out: Vec::new(),
            seen: FxHashSet::default(),
            visited: FxHashMap::default(),
            reifiers: FxHashMap::default(),
            linked: FxHashSet::default(),
            queue: Vec::new(),
            truncated: false,
            charge: DescriptionCharge::new(&ctx_ev, 4096).unwrap(),
            bytes: 4096,
            emitted: 0,
            transient: 0,
            out_charge: None,
            out_bytes: 0,
            hoisted_rdf11: None,
            hoist_evicted: false,
        };
        let quads_ev = d_ev.quads(Perm::Spo, &[s_ev.0]).unwrap();
        let hoist_ev = d_ev.index_subject_statements(s_ev, &quads_ev).unwrap();
        drop(quads_ev);
        assert!(hoist_ev.charge.bytes >= 32 * 1024);
        d_ev.hoisted_rdf11 = Some(hoist_ev);
        // Hold pressure so only 64 B of headroom remains (< 128 B needed for `found`),
        // forcing eviction in `reifiers_of`'s RDF 1.1 branch and clean exact-probe fallback.
        let headroom = ctx_ev.mem_limit.saturating_sub(ctx_ev.live_bytes());
        let _pressure = ctx_ev.charge(headroom.saturating_sub(64)).unwrap();
        HOIST_EVICTIONS.with(|c| c.set(0));
        let reifs = d_ev
            .reifiers_of(s_ev, p_ev, o0_ev, Source::Default)
            .unwrap();
        assert_eq!(reifs.len(), 1);
        assert!(d_ev.hoisted_rdf11.is_none());
        assert!(d_ev.hoist_evicted);
        assert_eq!(HOIST_EVICTIONS.with(std::cell::Cell::get), 1);
        assert!(!ctx_ev.has_memory_failure());
    }
}

#[cfg(test)]
#[path = "describe_callback_tests.rs"]
mod callback_tests;
