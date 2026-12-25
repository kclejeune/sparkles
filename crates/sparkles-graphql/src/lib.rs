//! A GraphQL adapter for Sparkles datasets (spec C03).
//!
//! An administrator installs a mapping schema: GraphQL SDL whose types and fields name
//! RDF classes and predicates with `@rdf` directives ([`mapping`]). The server derives
//! the API schema clients see ([`api`]), with filters, orders, connections and
//! `node(id:)`. A request is parsed and validated with `apollo-compiler`, split into
//! fetch groups ([`plan`]), each one SPARQL query built as algebra ([`algebra`]), run on
//! one snapshot with the caller's query options, and assembled into the response
//! ([`exec`]). The number of queries depends on the document only, never on the number
//! of nodes in the answer.
//!
//! A schema whose configuration enables mutations also has `createT`, `updateT` and
//! `deleteT` for each object type. A request's mutations run in one write transaction
//! ([`mutate()`]).

#![forbid(unsafe_code)]

pub mod algebra;
pub mod api;
pub mod config;
pub mod cursor;
pub mod draft;
pub mod error;
pub mod exec;
pub mod mapping;
pub mod mutate;
pub mod names;
pub mod plan;
pub mod scalars;
pub mod stored;

use apollo_compiler::collections::HashMap as AHashMap;
use apollo_compiler::executable::{Operation, OperationType};
use apollo_compiler::response::JsonMap;
use apollo_compiler::schema::Implementers;
use apollo_compiler::validation::Valid;
use apollo_compiler::{ExecutableDocument, Name, Schema, ast};
pub use config::{
    Catalog, Change, Config, Limits as SchemaLimits, Mutations, Stored, Version, WriteGraph,
};
pub use error::{Code, GqlError, Outcome};
pub use mutate::mutate;
use serde_json::{Map, Value as J, json};
use sha2::{Digest, Sha256};
use sparkles_core::guard::config::DataGraphSel;
use sparkles_core::history::At;
use sparkles_core::sparql::QueryOptions;
use sparkles_core::store::Snapshot;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Largest document, in bytes (§7.1).
pub const MAX_DOCUMENT_BYTES: usize = 64 << 10;

/// Parsed and validated documents kept per schema.
const DOC_CACHE: usize = 256;

/// An installed configuration, compiled: the mapping, the API schema and a cache of
/// validated documents. Built once per version and shared by requests.
pub struct Compiled {
    pub config: Config,
    pub version: u64,
    pub mapping: mapping::Mapping,
    pub api: Valid<Schema>,
    /// the API schema as SDL (`GET /{ds}/graphql/schema`)
    pub api_sdl: String,
    implementers: AHashMap<Name, Implementers>,
    docs: quick_cache::sync::Cache<String, Arc<Valid<ExecutableDocument>>>,
}

/// Why a configuration was refused.
#[derive(Debug)]
pub enum PutError {
    Engine(sparkles_core::Error),
    Sdl(Vec<mapping::SdlError>),
}

impl PutError {
    pub fn message(&self) -> String {
        match self {
            PutError::Engine(e) => e.to_string(),
            PutError::Sdl(errs) => errs
                .iter()
                .map(|e| e.to_string())
                .collect::<Vec<_>>()
                .join("; "),
        }
    }
}

impl std::fmt::Display for PutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for PutError {}

impl Compiled {
    /// Compile a configuration. Returns the warnings of §3.3 as well.
    pub fn new(
        config: Config,
        version: u64,
        backing: mapping::Backing,
    ) -> Result<(Compiled, Vec<String>), PutError> {
        let (m, _) = mapping::parse(&config.sdl, backing).map_err(PutError::Sdl)?;
        let text = api::sdl(&m, config.mutations.is_some());
        let api = Schema::parse_and_validate(&text, "api.graphql").map_err(|e| {
            PutError::Sdl(
                e.errors
                    .iter()
                    .map(|d| mapping::SdlError {
                        message: format!("the derived API schema is invalid: {}", d.error),
                        line: None,
                    })
                    .collect(),
            )
        })?;
        let warnings = m.warnings.clone();
        Ok((
            Compiled {
                api_sdl: api.to_string(),
                implementers: api.implementers_map(),
                api,
                mapping: m,
                config,
                version,
                docs: quick_cache::sync::Cache::new(DOC_CACHE),
            },
            warnings,
        ))
    }

    /// Compile with a query-backed capability check. A refusal is preserved as an
    /// engine error and no provisional mapping or warning result can escape.
    pub fn new_checked(
        config: Config,
        version: u64,
        backing: &dyn Fn(&str, &str, bool) -> sparkles_core::Result<bool>,
    ) -> Result<(Compiled, Vec<String>), PutError> {
        let first = std::cell::RefCell::new(None);
        let callback = |class: &str, path: &str, inverse: bool| {
            if first.borrow().is_some() {
                return false;
            }
            match backing(class, path, inverse) {
                Ok(answer) => answer,
                Err(error) => {
                    *first.borrow_mut() = Some(error);
                    false
                }
            }
        };
        let result = Self::new(config, version, &callback);
        match first.into_inner() {
            Some(error) => Err(PutError::Engine(error)),
            None => result,
        }
    }

    /// Plan a document without running it: the groups' paths and kinds (tests, tools).
    pub fn parse_document(
        &self,
        query: &str,
        operation_name: Option<&str>,
        get: bool,
    ) -> Result<Arc<Valid<ExecutableDocument>>, GqlError> {
        if query.len() > MAX_DOCUMENT_BYTES {
            return Err(GqlError::new(
                Code::ParseFailed,
                format!("the document is larger than {MAX_DOCUMENT_BYTES} bytes"),
            ));
        }
        let mut h = Sha256::new();
        h.update(query.as_bytes());
        h.update([0]);
        h.update(operation_name.unwrap_or("").as_bytes());
        let k: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let ast = ast::Document::parse(query, "query.graphql").map_err(|e| {
            let mut errs = e.errors.iter();
            let first = errs.next();
            let mut g = GqlError::new(
                Code::ParseFailed,
                first
                    .as_ref()
                    .map_or("the document does not parse".into(), |d| {
                        d.error.to_string()
                    }),
            );
            if let Some(r) = first.as_ref().and_then(|d| d.line_column_range()) {
                g.locations.push((r.start.line, r.start.column));
            }
            g
        })?;
        if get {
            let ops: Vec<&ast::OperationDefinition> = ast
                .definitions
                .iter()
                .filter_map(|d| match d {
                    ast::Definition::OperationDefinition(o) => Some(o.as_ref()),
                    _ => None,
                })
                .collect();
            let selected = match operation_name {
                Some(n) => ops.iter().find(|o| o.name.as_ref().is_some_and(|x| x == n)),
                None if ops.len() == 1 => ops.first(),
                None => None,
            };
            if selected.is_some_and(|o| o.operation_type != OperationType::Query) {
                return Err(GqlError::new(
                    Code::MethodNotAllowed,
                    "GET runs queries only; send mutations with POST",
                ));
            }
        }
        if let Some(d) = self.docs.get(&k) {
            return Ok(d);
        }
        let doc = ast.to_executable_validate(&self.api).map_err(|e| {
            let errs: Vec<GqlError> = e
                .errors
                .iter()
                .map(|d| {
                    let mut g = GqlError::new(Code::ValidationFailed, d.error.to_string());
                    if let Some(r) = d.line_column_range() {
                        g.locations.push((r.start.line, r.start.column));
                    }
                    g
                })
                .collect();
            Multi(errs).into_one()
        })?;
        let doc = Arc::new(doc);
        self.docs.insert(k, doc.clone());
        Ok(doc)
    }

    /// Whether a request runs a mutation. A request that does not parse or validate runs
    /// none. Without mutations in the schema, the document is not looked at.
    pub fn is_mutation(&self, req: &Request) -> bool {
        self.config.mutations.is_some()
            && req.query.contains("mutation")
            && self
                .parse_document(&req.query, req.operation_name.as_deref(), false)
                .is_ok_and(|doc| operation(&doc, req).is_ok_and(Operation::is_mutation))
    }

    /// The query options of the adapter's data graph (§3.1), from the caller's options.
    pub fn data_options(&self, base: &QueryOptions) -> QueryOptions {
        let mut o = base.clone();
        let inferred = sparkles_core::guard::config::INFERRED_GRAPH.to_string();
        let reasoning = self
            .config
            .reasoning
            .unwrap_or(!base.default_graph_extra.is_empty());
        o.named_graph_uris.clear();
        match &self.config.data_graph {
            DataGraphSel::Named(n) if n == "union" => {
                o.default_graph_uris =
                    vec![sparkles_core::sparql::ctx::UNION_GRAPH_IRI.to_string()];
                o.default_graph_extra.clear();
            }
            DataGraphSel::Named(_) => {
                o.default_graph_uris.clear();
                o.default_graph_extra = if reasoning {
                    vec![inferred]
                } else {
                    Vec::new()
                };
            }
            DataGraphSel::Graphs(gs) => {
                o.default_graph_uris = gs.clone();
                if reasoning {
                    o.default_graph_uris.push(inferred);
                }
                o.default_graph_extra.clear();
            }
        }
        o
    }
}

/// Several errors that fail a request together (validation).
struct Multi(Vec<GqlError>);

impl Multi {
    fn into_one(self) -> GqlError {
        let mut it = self.0.into_iter();
        let mut first = it
            .next()
            .unwrap_or_else(|| GqlError::new(Code::ValidationFailed, "invalid document"));
        let rest: Vec<J> = it.map(|e| e.to_json()).collect();
        if !rest.is_empty() {
            first.extensions.insert("more".into(), J::Array(rest));
        }
        first
    }
}

/// A GraphQL request.
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub query: String,
    pub operation_name: Option<String>,
    pub variables: Map<String, J>,
}

/// How a request runs.
#[derive(Clone)]
pub struct Options {
    /// the caller's query options: graph view, budgets, timeout, cancel flag, the
    /// endpoint's inferred graph
    pub query: QueryOptions,
    /// the server's ceilings
    pub limits: plan::Limits,
    /// the caller may administer the dataset (introspection when it is off, and any
    /// document when the schema sets `persistedOnly`)
    pub admin: bool,
    /// the document is a dataset-visible stored query, which `persistedOnly` admits
    pub stored: bool,
    pub explain: bool,
    /// sent with `GET` (mutations answer 405)
    pub get: bool,
    /// the `at` parameter
    pub at: Option<At>,
    /// `--max-result-mb`, or the request's lower value
    pub max_result_bytes: Option<u64>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            query: QueryOptions::default(),
            limits: plan::Limits::default(),
            admin: true,
            stored: false,
            explain: false,
            get: false,
            at: None,
            max_result_bytes: None,
        }
    }
}

/// A response, with what the server reports about it.
#[derive(Clone, Debug)]
pub struct Response {
    pub body: J,
    pub outcome: Outcome,
    /// the commit the request read
    pub commit: Option<u64>,
    /// engine executions
    pub groups: usize,
    /// SHA-256 of the document
    pub doc_hash: String,
    pub operation_name: Option<String>,
    /// what a mutation committed
    pub receipt: Option<sparkles_core::commit::Receipt>,
}

impl Response {
    fn new(req: &Request) -> Response {
        Response {
            body: J::Null,
            outcome: Outcome::Executed,
            commit: None,
            groups: 0,
            doc_hash: Sha256::digest(req.query.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
            operation_name: req.operation_name.clone(),
            receipt: None,
        }
    }
}

impl Response {
    /// The response of a request that fails before it runs.
    pub fn refused(e: &GqlError) -> Response {
        Response {
            body: json!({ "errors": [e.to_json()] }),
            outcome: Outcome::of(e.code),
            commit: None,
            groups: 0,
            doc_hash: String::new(),
            operation_name: None,
            receipt: None,
        }
    }
}

/// The snapshot of an `at` selector (`None`: the head).
pub type Resolve<'a> = &'a dyn Fn(Option<&At>) -> sparkles_core::Result<Arc<Snapshot>>;

/// Refuse a document that `persistedOnly` keeps this caller from sending.
fn admit_document(c: &Compiled, opts: &Options) -> Result<(), GqlError> {
    if c.config.persisted_only && !opts.admin && !opts.stored {
        return Err(GqlError::new(
            Code::PersistedQueryRequired,
            "this dataset runs stored GraphQL queries only; name one with extensions.sparkles.storedQuery",
        ));
    }
    Ok(())
}

/// Run a request against the snapshots `resolve` gives (§6.1): the head, the request's
/// `at`, or the commit its cursors name.
pub fn execute(c: &Compiled, req: &Request, opts: &Options, resolve: Resolve) -> Response {
    let mut resp = Response::new(req);
    match run(c, req, opts, resolve, &mut resp) {
        Ok(()) => {}
        Err(e) => {
            resp.outcome = Outcome::of(e.code);
            let mut body = json!({ "errors": [e.to_json()] });
            if let Some(commit) = resp.commit {
                body["extensions"] = json!({ "sparkles": { "commit": commit } });
            }
            resp.body = body;
        }
    }
    resp
}

/// Run a request against one snapshot (library use): cursors must name its commit.
pub fn execute_on(
    c: &Compiled,
    snapshot: Arc<Snapshot>,
    req: &Request,
    opts: &Options,
) -> Response {
    let resolve = move |_: Option<&At>| Ok(snapshot.clone());
    execute(c, req, opts, &resolve)
}

fn cursor_error(e: sparkles_core::Error, commit: u64) -> GqlError {
    match e {
        sparkles_core::Error::HistoryGone(g) => GqlError::new(
            Code::CursorExpired,
            format!("the cursor's commit {commit} is no longer readable"),
        )
        .with("commit", commit)
        .with(
            "oldestReadableCommit",
            g.reconstructable.first().map(|r| r.0),
        ),
        sparkles_core::Error::HistoryUnsupported(m) | sparkles_core::Error::NotFound(m) => {
            GqlError::new(
                Code::CursorExpired,
                format!("the cursor's commit {commit} cannot be read: {m}"),
            )
            .with("commit", commit)
        }
        e => GqlError::from_engine(e),
    }
}

/// The operation a request names.
fn operation<'d>(
    doc: &'d Valid<ExecutableDocument>,
    req: &Request,
) -> Result<&'d Operation, GqlError> {
    doc.operations
        .get(req.operation_name.as_deref())
        .map(|op| op.as_ref())
        .map_err(|e| GqlError::new(Code::ValidationFailed, e.message().to_string()))
}

/// The coerced variables of an operation the caller may run.
fn variables(
    c: &Compiled,
    doc: &Valid<ExecutableDocument>,
    op: &Operation,
    req: &Request,
    opts: &Options,
) -> Result<Valid<JsonMap>, GqlError> {
    if !c.config.introspection && !opts.admin {
        for f in op.root_fields(doc) {
            if matches!(f.name.as_str(), "__schema" | "__type") {
                return Err(GqlError::new(
                    Code::ValidationFailed,
                    "introspection is disabled for this schema",
                )
                .at(plan::location(f, doc)));
            }
        }
    }
    let raw: JsonMap = serde_json::from_value(J::Object(req.variables.clone()))
        .map_err(|e| GqlError::new(Code::BadUserInput, format!("variables: {e}")))?;
    let vars = apollo_compiler::request::coerce_variable_values(&c.api, op, &raw)
        .map_err(|e| GqlError::new(Code::BadUserInput, e.message().to_string()))?;
    apollo_compiler::introspection::check_max_depth(doc, op)
        .map_err(|e| GqlError::new(Code::TooComplex, e.message().to_string()))?;
    Ok(vars)
}

fn run(
    c: &Compiled,
    req: &Request,
    opts: &Options,
    resolve: Resolve,
    resp: &mut Response,
) -> Result<(), GqlError> {
    let started = Instant::now();
    admit_document(c, opts)?;
    let doc = c.parse_document(&req.query, req.operation_name.as_deref(), opts.get)?;
    let op = operation(&doc, req)?;
    if op.is_mutation() {
        return Err(GqlError::new(
            Code::ValidationFailed,
            "only queries run here; send mutations to a server's /{ds}/graphql with POST",
        ));
    }
    let vars = variables(c, &doc, op, req, opts)?;
    let limits = opts.limits.with(&c.config.limits);
    let parsed = started.elapsed();
    let plan = plan::Planner::new(c, &doc, &vars, limits).plan(op)?;
    let times = Times {
        parsed,
        planned: started.elapsed(),
        deadline: opts.query.timeout.map(|t| started + t),
        work: Default::default(),
    };
    // the snapshot: the cursors' commit, which `at` must agree with, or `at`, or the head
    let snap = match plan.commit {
        Some(commit) => match &opts.at {
            Some(at) => {
                let s = resolve(Some(at)).map_err(GqlError::from_engine)?;
                if s.commit != commit {
                    return Err(GqlError::new(
                        Code::CursorInvalid,
                        format!(
                            "the cursors name commit {commit}, and at names commit {}",
                            s.commit
                        ),
                    ));
                }
                s
            }
            None => {
                let head = resolve(None).map_err(GqlError::from_engine)?;
                if head.commit == commit {
                    head
                } else {
                    resolve(Some(&At::Commit(commit))).map_err(|e| cursor_error(e, commit))?
                }
            }
        },
        None => resolve(opts.at.as_ref()).map_err(GqlError::from_engine)?,
    };
    resp.commit = Some(snap.commit);
    answer(c, &doc, op, &vars, &plan, snap, opts, times, &J::Null, resp)
}

/// How long a request's parsing took, and that with its planning, and the budgets that
/// all of its reads share.
struct Times {
    parsed: Duration,
    planned: Duration,
    deadline: Option<Instant>,
    /// the rows produced so far
    work: Arc<std::sync::atomic::AtomicU64>,
}

/// Run a plan's groups on a snapshot and assemble the response, with the members of
/// `extra` in `extensions.sparkles`.
#[allow(clippy::too_many_arguments)]
fn answer(
    c: &Compiled,
    doc: &Valid<ExecutableDocument>,
    op: &Operation,
    vars: &Valid<JsonMap>,
    plan: &plan::Plan,
    snap: Arc<Snapshot>,
    opts: &Options,
    times: Times,
    extra: &J,
    resp: &mut Response,
) -> Result<(), GqlError> {
    let reading = Instant::now();
    let max_nodes = opts.limits.with(&c.config.limits).max_nodes;
    let mut qopts = c.data_options(&opts.query);
    // one row count for every group of the request
    qopts.work = Some(times.work.clone());
    let data = exec::run_groups(c, plan, snap.clone(), &qopts, times.deadline, opts.explain)?;
    let ran = reading.elapsed();
    resp.groups = data.iter().filter(|d| !d.skipped).count();
    let (out, errors, _nodes) =
        exec::assemble(c, plan, &data, doc, op, vars, max_nodes, snap.commit)?;
    let mut body = Map::new();
    if !errors.is_empty() {
        body.insert(
            "errors".into(),
            errors.iter().map(GqlError::to_json).collect(),
        );
    }
    body.insert("data".into(), out.unwrap_or(J::Null));
    let mut ext = json!({ "commit": snap.commit });
    if let (Some(ext), Some(extra)) = (ext.as_object_mut(), extra.as_object()) {
        ext.extend(extra.clone());
    }
    if opts.explain {
        ext["plan"] = exec::explain(plan, &data);
        ext["groups"] = resp.groups.into();
        let ms = |d: Duration| (d.as_secs_f64() * 1e6).round() / 1000.0;
        ext["timing"] = json!({
            "parseMs": ms(times.parsed),
            "planMs": ms(times.planned.saturating_sub(times.parsed)),
            "groupsMs": ms(ran),
            "assembleMs": ms(reading.elapsed().saturating_sub(ran)),
        });
    }
    body.insert("extensions".into(), json!({ "sparkles": ext }));
    let body = J::Object(body);
    if let Some(limit) = opts.max_result_bytes {
        // Library callers keep the JSON tree. Count without allocating a wire copy.
        struct Size(u64);
        impl std::io::Write for Size {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0 = self.0.saturating_add(bytes.len() as u64);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut size = Size(0);
        serde_json::to_writer(&mut size, &body).expect("JSON value");
        let n = size.0;
        if n > limit {
            return Err(GqlError::new(
                Code::BudgetExceeded,
                format!("the response is {n} bytes, more than the limit of {limit}"),
            )
            .with("budget", "result-bytes")
            .with("limit", limit)
            .with("requested", n));
        }
    }
    resp.body = body;
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod checked_backing_tests {
    use super::*;
    use std::cell::Cell;

    fn config() -> Config {
        Config::new(
            "extend schema @rdf(vocab: \"urn:test:\")\ntype T { name: String! age: Int! }\n",
        )
    }
    #[test]
    fn first_backing_refusal_is_typed_and_no_configuration_is_published() {
        let catalog = Catalog::open(None).unwrap();
        let calls = Cell::new(0usize);
        let error = catalog.put_checked(config(), Change::default(), &|_, _, _| {
            calls.set(calls.get() + 1);
            Err(sparkles_core::Error::BudgetExceeded(
                sparkles_core::Budget {
                    kind: sparkles_core::BudgetKind::Memory,
                    limit: 8192,
                    requested: 16384,
                },
            ))
        });
        assert!(
            matches!(error,Err(PutError::Engine(sparkles_core::Error::BudgetExceeded(b))) if b.kind==sparkles_core::BudgetKind::Memory && b.limit==8192 && b.requested==16384)
        );
        assert_eq!(calls.get(), 1);
        assert!(catalog.get(None).is_none());
        assert!(catalog.versions().is_empty());
        assert!(catalog.compiled().unwrap().is_none());
    }
    #[test]
    fn legitimate_false_remains_a_warning_and_success_can_publish() {
        let catalog = Catalog::open(None).unwrap();
        let (saved, warnings) = catalog
            .put_checked(config(), Change::default(), &|_, _, _| Ok(false))
            .unwrap();
        assert!(saved.changed);
        assert_eq!(catalog.versions().len(), 1);
        assert!(!warnings.is_empty());
        let before = catalog.get(None).unwrap().version.digest;
        let refused = catalog.put_checked(config(), Change::default(), &|_, _, _| {
            Err(sparkles_core::Error::Cancelled)
        });
        assert!(matches!(
            refused,
            Err(PutError::Engine(sparkles_core::Error::Cancelled))
        ));
        assert_eq!(catalog.get(None).unwrap().version.digest, before);
        assert_eq!(catalog.versions().len(), 1);
    }
}
