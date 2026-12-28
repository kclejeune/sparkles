//! Model Context Protocol server: tools that let LLM agents discover datasets, learn
//! their schema and query them with bounded, compact results. `sparkles mcp` serves it
//! over stdio, and `sparkles serve --mcp` over Streamable HTTP at `/mcp`.
//!
//! The tool logic here is transport-neutral ([`McpServer::call`]); `adapter.rs` and
//! `http.rs` are the only files that know the MCP SDK. Every call runs as a
//! [`Principal`] and sees only the datasets it may read. Every call runs under the
//! engine's budgets (timeout, memory, intermediate rows), reads exactly one snapshot,
//! and names the commit it read so later calls can pin it with `atCommit`. SERVICE is
//! off unless allowed, and the default tool set cannot write.

pub mod adapter;
mod admission;
mod algo;
pub mod ask;
pub mod branches;
#[cfg(feature = "auth")]
mod bridge;
mod catalog;
mod complete;
mod composite;
mod context;
mod draft;
mod elicit;
pub mod errors;
mod evidence;
pub mod explain;
#[cfg(feature = "fmt")]
mod format;
#[cfg(feature = "graphql")]
mod graphql;
mod input;
#[cfg(feature = "fmt")]
mod lint;
mod live;
mod services;
#[cfg(feature = "shacl")]
mod template;
#[cfg(feature = "graphql")]
use graphql::graphql_on;

/// Without GraphQL no dataset has a GraphQL API.
#[cfg(not(feature = "graphql"))]
fn graphql_on(_: &Principal, _: &Dataset) -> bool {
    false
}
mod history;
pub mod http;
#[cfg(feature = "reasoning")]
mod infer;
pub mod memory;
pub mod metric;
pub mod notify;
#[cfg(feature = "ontology")]
mod ontology;
mod paths;
pub mod pins;
pub mod profile;
pub mod profiles;
pub mod relevance;
pub mod render;
pub mod rest;
mod retained;
pub mod review_http;
mod schema_history;
mod schemas;
mod search;
mod semantic;
mod session;
mod share;
pub mod stored;
mod tasks;
pub mod tools;
pub use tools::RECALL_PREFLIGHT;
mod update;
#[cfg(any(feature = "shacl", feature = "shex"))]
mod validate;

#[cfg(test)]
mod credit_tests;
#[cfg(test)]
mod expiry_tests;
#[cfg(test)]
mod schemas_tests;
#[cfg(test)]
mod tests;

use crate::auth::{Level, Principal};
use crate::http::branches::ServingSource;
use crate::state::{AppState, Dataset, DbType};
use anyhow::{Context, Result, bail};
use errors::ToolError;
use serde_json::{Map, Value};
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

const DEFAULT_MAX_CONCURRENT: usize = 4;
const STDIO_EOF_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// `sparkles mcp` arguments.
#[derive(clap::Args, Debug)]
pub struct McpArgs {
    /// Database directory to serve, as [NAME=]PATH (repeatable; the name defaults to the
    /// directory's name). A database held by `sparkles serve` is refused: use that
    /// server instead.
    #[arg(long, value_name = "[NAME=]PATH", conflicts_with = "data")]
    #[cfg_attr(feature = "auth", arg(required_unless_present_any = ["data", "url"]))]
    #[cfg_attr(not(feature = "auth"), arg(required_unless_present = "data"))]
    pub loc: Vec<String>,
    /// RDF files loaded into one in-memory dataset
    #[arg(long, value_name = "FILE", num_args = 1..)]
    pub data: Vec<PathBuf>,
    /// Bridge stdio to the MCP endpoint (/mcp) of a running `sparkles serve --mcp` at
    /// this URL instead of opening databases. The server's tools, limits and permissions
    /// apply, and the bridge signs in with --token, SPARKLES_TOKEN or the saved
    /// `sparkles auth login` of that server
    #[cfg(feature = "auth")]
    #[arg(long, value_name = "URL", conflicts_with_all = ["loc", "data"])]
    pub url: Option<String>,
    // The public dispatcher binds --server --dataset to this exact target.
    #[cfg(feature = "auth")]
    #[arg(long, requires = "url", hide = true)]
    pub bridge_dataset: Option<String>,
    /// The API token the bridge sends (instead of SPARKLES_TOKEN or the saved login)
    #[cfg(feature = "auth")]
    #[arg(long, value_name = "TOKEN", requires = "url")]
    pub token: Option<String>,
    /// Allow --url over plain http to a host other than localhost (the token travels in
    /// clear text)
    #[cfg(feature = "auth")]
    #[arg(long, requires = "url")]
    pub insecure_http: bool,
    /// Name of the in-memory dataset of --data
    #[arg(long, default_value = "data")]
    pub name: String,
    /// Index the --data dataset for full-text search (`search_text`). Databases given
    /// with --loc keep the index they have (`sparkles text-index`).
    #[cfg(feature = "text")]
    #[arg(long, conflicts_with = "loc")]
    pub text: bool,
    /// Allow federated SERVICE calls in queries (off: a prompt-injected model could send
    /// data anywhere)
    #[arg(long)]
    pub allow_service: bool,
    /// Offer the sparql_update tool, which writes to the datasets (without it the process
    /// never writes)
    #[arg(long)]
    pub allow_update: bool,
    #[command(flatten)]
    pub outbound: crate::outbound::OutboundArgs,
    #[command(flatten)]
    pub models: crate::models::ModelArgs,
    /// Largest query timeout a call may request, in seconds (calls default to 30)
    #[arg(long, value_name = "SECS", default_value_t = 60.0)]
    pub timeout: f64,
    /// Budget for the estimated memory of a call's intermediate results, in MiB (0:
    /// unlimited; default: a quarter of available memory, up to 2048)
    #[arg(long, value_name = "N")]
    pub query_memory_mb: Option<u64>,
    /// Maximum number of rows of any intermediate result
    #[arg(long, value_name = "N", default_value_t = 200_000_000)]
    pub max_rows: usize,
    /// Budget for the rows all the operators of a call's query produce together (0:
    /// unlimited)
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub max_rows_produced: u64,
    /// Largest `maxRows` a sparql_query call may request
    #[arg(long, value_name = "N", default_value_t = 1000)]
    pub result_max_rows: usize,
    /// Largest `maxBytes` a sparql_query call may request
    #[arg(long, value_name = "N", default_value_t = 1 << 20)]
    pub max_bytes: usize,
    /// Tool calls that run at once; further calls wait for a slot
    #[arg(long, value_name = "N", default_value_t = DEFAULT_MAX_CONCURRENT)]
    pub max_concurrent: usize,
    /// Datasets the MCP tools may see, by name or `*` pattern (repeatable; default all)
    #[arg(long, value_name = "PATTERN")]
    #[cfg_attr(feature = "auth", arg(conflicts_with = "url"))]
    pub dataset: Vec<String>,
    /// Delete scratch branches that MCP's create_branch made once their last commit, or
    /// their creation when they have none, is older than this duration (`90m`, `12h`,
    /// `7d`; off by default)
    #[arg(long, value_name = "DURATION")]
    pub scratch_branch_ttl: Option<String>,
    /// Do not offer this tool (repeatable)
    #[arg(long, value_name = "NAME")]
    pub disable_tool: Vec<String>,
    /// Offer only the tools of this profile: all (the default), explore, memory or
    /// admin (repeatable; with --tools, the tools of both)
    #[arg(long, value_name = "NAME")]
    #[cfg_attr(feature = "auth", arg(conflicts_with = "url"))]
    pub profile: Vec<String>,
    /// Offer only these tools, separated by commas (repeatable; with --profile, the
    /// tools of both)
    #[arg(long, value_name = "NAME,...", value_delimiter = ',')]
    #[cfg_attr(feature = "auth", arg(conflicts_with = "url"))]
    pub tools: Vec<String>,
    /// Do not offer the datasets' stored queries as tools
    #[arg(long)]
    pub no_stored_queries: bool,
    /// Largest number of classes, and of predicates, a schema report may have
    #[arg(long, value_name = "N", default_value_t = sparkles::schema::DEFAULT_MAX_ENTRIES)]
    pub schema_max_entries: usize,
    /// Above this many quads, the schema reports of the tools count classes and
    /// predicates from the index statistics instead of scanning the indexes, and measure
    /// a predicate's objects when a tool needs them; `off` always scans
    #[arg(long, value_name = "QUADS", default_value_t = crate::state::StatisticsAbove::default())]
    pub schema_statistics_above: crate::state::StatisticsAbove,
    /// How long a tool call of a client that supports tasks runs before it becomes a
    /// task that the client polls, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = 2000)]
    pub task_after_ms: u64,
    /// The base URL of a Sparkles server whose UI the share_query tool links to, such
    /// as https://sparql.example.org (without it the tool is not offered)
    #[arg(long, value_name = "URL")]
    pub ui_url: Option<String>,
    /// Do not delete idle scratch branches in this session. With --allow-update the
    /// session otherwise deletes the scratch branches that a dataset's
    /// `memory.scratchBranches.ttl` setting calls idle, when it opens and every ten
    /// minutes
    #[arg(long)]
    pub no_scratch_expiry: bool,
}

/// Limits and switches of the MCP tools.
#[derive(Clone, Debug)]
pub struct McpConfig {
    /// largest `maxRows` of sparql_query
    pub max_rows: usize,
    /// largest `maxBytes` of sparql_query
    pub max_bytes: usize,
    /// largest `timeoutSeconds`
    pub max_timeout: Duration,
    /// the timeout of calls that set none, and of estimated plans, at most `max_timeout`
    pub default_timeout: Duration,
    /// memory budget of every call's queries (`None`: unlimited)
    pub query_memory_bytes: Option<u64>,
    pub allow_service: bool,
    /// offer sparql_update (never on a read-only server)
    pub allow_update: bool,
    pub max_concurrent: usize,
    /// tools removed with `--disable-tool`
    pub disabled: BTreeSet<String>,
    /// the profiles of `--profile`, as given, which the initialize result reports
    pub profiles: Vec<String>,
    /// the only tools offered (`--profile` and `--tools`); `None`: every tool
    pub only: Option<BTreeSet<String>>,
    /// the dataset names (`*` patterns) the tools may see; empty: all
    pub datasets: Vec<String>,
    /// offer the stored queries of the datasets as tools (C16)
    pub stored_queries: bool,
    /// how often a subscription looks for changed tool and resource lists and resources
    pub watch_interval: Duration,
    /// how long a tool call of a client that supports tasks may run before it becomes a
    /// task that the client polls
    pub task_after: Duration,
    /// delete scratch branches idle for longer than this, in datasets whose
    /// `memory.scratchBranches.ttl` setting says nothing (`None`: never)
    pub scratch_ttl: Option<Duration>,
    /// the base URL of the UI that `share_query` links to (`sparkles mcp --ui-url`)
    pub ui_url: Option<String>,
    /// tools served over HTTP, where `share_query` links to the request's own host
    pub http: bool,
}

impl Default for McpConfig {
    fn default() -> McpConfig {
        McpConfig {
            max_rows: 1000,
            max_bytes: 1 << 20,
            max_timeout: Duration::from_secs(60),
            default_timeout: Duration::from_secs(30),
            query_memory_bytes: Some(2 << 30),
            allow_service: false,
            allow_update: false,
            max_concurrent: DEFAULT_MAX_CONCURRENT,
            disabled: BTreeSet::new(),
            profiles: Vec::new(),
            only: None,
            datasets: Vec::new(),
            stored_queries: true,
            watch_interval: Duration::from_secs(2),
            task_after: Duration::from_secs(2),
            scratch_ttl: None,
            ui_url: None,
            http: false,
        }
    }
}

/// A JSON number without a trailing `.0` for whole values.
pub fn number(x: f64) -> Value {
    if x.fract() == 0.0 && (0.0..9e15).contains(&x) {
        Value::from(x as u64)
    } else {
        Value::from(x)
    }
}

impl McpConfig {
    pub fn max_timeout_secs(&self) -> Value {
        number(self.max_timeout.as_secs_f64())
    }

    /// The timeout of calls that do not set one: `default_timeout`, 30 s unless a test
    /// sets it, or the maximum if lower.
    pub fn default_timeout(&self) -> Duration {
        self.max_timeout.min(self.default_timeout)
    }

    pub fn default_timeout_secs(&self) -> Value {
        number(self.default_timeout().as_secs_f64())
    }
}

/// State shared by every connection (and, later, every transport).
pub struct Shared {
    pub cfg: McpConfig,
    pub pins: Arc<pins::Pins>,
    /// one permit per concurrent tool call
    pub slots: Arc<Semaphore>,
    tools: Vec<schemas::ToolDef>,
    /// tool calls that became tasks (the tasks extension), with their callers
    pub tasks: tasks::Tasks,
    /// one permit per open `subscriptions/listen` stream or legacy session watcher
    pub subscriptions: Arc<Semaphore>,
    /// optional absolute deadline cap inherited by derived child tool calls (never widened)
    deadline: Option<Instant>,
}

/// The transport-neutral MCP server.
#[derive(Clone)]
pub struct McpServer {
    live: live::Watches,
    // Only the request-local server clone carries a pending transport delivery.
    delivery: Option<Arc<live::Delivery>>,
    pub state: Arc<AppState>,
    pub shared: Arc<Shared>,
    // One in-flight Ask owns this snapshot independently of LRU pin eviction.
    ask_read: Option<Arc<AskRead>>,
    // Only a request-local server records the store its call resolved.
    serving: Option<Arc<OnceLock<ServingSource>>>,
}

struct AskRead {
    dataset: Arc<crate::state::Dataset>,
    read: pins::ReadPin,
    mixed: AtomicBool,
}

/// A successful tool result.
pub enum Outcome {
    /// `structuredContent`, also sent as one text block of compact JSON
    Structured(Value),
    /// one text block and no `structuredContent`
    Text(String),
    /// a compact query page retained under its query's `NativeBudget` / `QueryPool` credit
    Retained(render::CompactPage),
}

impl Outcome {
    /// Convert a tool outcome into an application JSON value for internal callers
    /// (`ask`, `ingest`, `memory/brief`, tests).
    pub fn into_json_value(self) -> Value {
        match self {
            Outcome::Structured(v) => v,
            Outcome::Text(t) => serde_json::from_str(&t).unwrap_or(Value::String(t)),
            Outcome::Retained(p) => serde_json::from_str(p.as_str())
                .unwrap_or_else(|_| Value::String(p.as_str().into())),
        }
    }
}

/// The call named a tool this server does not offer (a protocol error).
#[derive(Debug)]
pub struct UnknownTool(pub String);

/// What a tool call knows about itself.
pub struct Call {
    /// when the call arrived: queued calls count against their own timeout
    pub arrived: Instant,
    /// set when the client cancels the call
    pub cancel: Arc<AtomicBool>,
    /// the JSON-RPC request id, for logs and internal errors
    pub request_id: String,
    /// who calls: the HTTP request's principal, or the local principal on stdio
    pub principal: Principal,
    /// the HTTP request's headers (`Sparkles-Commit-Message`); `None` on stdio
    pub headers: Option<axum::http::HeaderMap>,
    /// the HTTP request's share of its rate-limit permits, held (never read) until the
    /// work ends
    #[allow(dead_code)]
    pub held: Option<http::HeldShare>,
    /// the query memory grant the HTTP request was admitted with, which the call's
    /// queries charge; `None` on stdio and without a pool, where a query takes its own
    /// grant from its dataset's pool
    pub grant: Option<Arc<sparkles::sparql::pool::PoolGrant>>,
    /// Initialized once at the real server entry, before derived tool work.
    /// Continuations clone this same owner rather than making another allowance.
    pub preparation: Option<sparkles::access::Preparation>,
    /// whether the HTTP request was admitted as a stored update (`Some(true)`) or a
    /// stored query (`Some(false)`) of the stored tool it calls, which the tool checks
    /// against the definition it runs; `None` on stdio and for other tools
    pub stored_writes: Option<bool>,
}

impl McpServer {
    fn call_control(&self, call: &Call) -> sparkles::Result<sparkles::task::Control> {
        let mut control = sparkles::task::Control::with_cancel(call.cancel.clone());
        let mut deadline = call
            .arrived
            .checked_add(self.cfg().max_timeout)
            .ok_or_else(|| sparkles::Error::invalid("MCP call deadline overflow"))?;
        if let Some(cap) = self.shared.deadline {
            deadline = deadline.min(cap);
        }
        control.deadline = Some(deadline);
        control.check()?;
        Ok(control)
    }

    fn call_error(&self, call: &Call, error: sparkles::Error) -> ToolError {
        self.call_error_with_id(&call.request_id, error)
    }

    pub fn call_error_with_id(&self, request_id: &str, error: sparkles::Error) -> ToolError {
        errors::ErrorContext {
            timeout_secs: self.cfg().max_timeout.as_secs_f64(),
            max_timeout_secs: self.cfg().max_timeout.as_secs_f64(),
            prefix_names: &[],
            request_id,
        }
        .engine(error)
    }

    /// Exclusive initialization cannot race or run pool callbacks under a
    /// receiver-initialization lock. Existing transport input is not retroactively
    /// claimed as paid by constructing this request's root.
    pub fn prepare_call(&self, call: &mut Call) -> Result<(), ToolError> {
        if let Some(preparation) = &call.preparation {
            self.call_control(call)
                .map_err(|error| self.call_error(call, error))?;
            return preparation
                .check()
                .map_err(|error| self.call_error(call, error));
        }
        let control = self
            .call_control(call)
            .map_err(|error| self.call_error(call, error))?;
        let options = sparkles::sparql::QueryOptions {
            max_memory_bytes: self.cfg().query_memory_bytes,
            pool: self.state.catalog.pool().cloned(),
            grant: call.grant.clone(),
            cancel: Some(call.cancel.clone()),
            deadline: control.deadline,
            ..Default::default()
        };
        let preparation = sparkles::access::Preparation::for_request(&options)
            .map_err(|error| self.call_error(call, error))?;
        call.preparation = Some(preparation);
        Ok(())
    }

    pub async fn admit_call(&self, call: &mut Call) -> Result<(), ToolError> {
        if call.preparation.is_some() {
            return self.prepare_call(call);
        }
        if call.grant.is_none() {
            let control = self
                .call_control(call)
                .map_err(|error| self.call_error(call, error))?;
            let grant = crate::server_memory::acquire_for_call(&self.state, &control)
                .await
                .map_err(|error| self.call_error(call, error))?;
            call.grant = grant.map(Arc::new);
        }
        self.prepare_call(call)
    }

    pub fn new(state: Arc<AppState>, cfg: McpConfig) -> McpServer {
        Self::new_with_parts(
            state,
            cfg,
            Arc::new(pins::Pins::default()),
            tasks::Tasks::default(),
            None,
        )
    }

    #[cfg(test)]
    pub fn new_with_task_ttl(
        state: Arc<AppState>,
        cfg: McpConfig,
        task_ttl: Duration,
    ) -> McpServer {
        Self::new_with_parts(
            state,
            cfg,
            Arc::new(pins::Pins::default()),
            tasks::Tasks::with_ttl(task_ttl),
            None,
        )
    }

    #[cfg(test)]
    pub fn new_with_task_ttl_and_clock(
        state: Arc<AppState>,
        cfg: McpConfig,
        task_ttl: Duration,
        clock: tasks::ManualClock,
    ) -> McpServer {
        Self::new_with_parts(
            state,
            cfg,
            Arc::new(pins::Pins::default()),
            tasks::Tasks::with_ttl_and_clock(task_ttl, clock),
            None,
        )
    }

    fn new_with_parts(
        state: Arc<AppState>,
        cfg: McpConfig,
        pins: Arc<pins::Pins>,
        tasks: tasks::Tasks,
        deadline: Option<Instant>,
    ) -> McpServer {
        crate::install_hooks(&state);
        let read_only = state.read_only;
        let tools = schemas::tools(&cfg)
            .into_iter()
            .filter(|t| !cfg.disabled.contains(t.name))
            .filter(|t| match t.name {
                "impact_analysis" => {
                    !cfg.disabled.contains("graph_algorithm")
                        && !cfg.disabled.contains("find_paths")
                }
                "recommend" => {
                    !cfg.disabled.contains("similar_entities")
                        && !cfg.disabled.contains("find_paths")
                }
                "explain_path" => !cfg.disabled.contains("find_paths"),
                _ => true,
            })
            // a profile or a tool list narrows the set
            .filter(|t| cfg.only.as_ref().is_none_or(|only| only.contains(t.name)))
            // a read-only server never offers the write tools
            .filter(|t| !(read_only && branches::WRITE_TOOLS.contains(&t.name)))
            // links need the address of the UI
            .filter(|t| t.name != "share_query" || cfg.http || cfg.ui_url.is_some())
            .collect();
        McpServer {
            live: Default::default(),
            delivery: None,
            state,
            ask_read: None,
            serving: None,
            shared: Arc::new(Shared {
                slots: Arc::new(Semaphore::new(cfg.max_concurrent.max(1))),
                pins,
                tools,
                tasks,
                subscriptions: Arc::new(Semaphore::new(notify::MAX_SUBSCRIPTIONS)),
                cfg,
                deadline,
            }),
        }
    }

    /// Build a derived MCP server with `cfg` that shares this server's snapshot pin table
    /// and preserves any existing absolute deadline cap.
    pub fn with_config_shared_pins(&self, cfg: McpConfig) -> McpServer {
        Self::new_with_parts(
            self.state.clone(),
            cfg,
            self.shared.pins.clone(),
            tasks::Tasks::default(),
            self.shared.deadline,
        )
    }

    /// Build a derived MCP server whose calls cannot run past `deadline`, sharing this
    /// server's snapshot pin table. An existing deadline is only tightened, never widened.
    pub fn with_deadline(&self, deadline: Instant) -> McpServer {
        let deadline = match self.shared.deadline {
            Some(prev) => prev.min(deadline),
            None => deadline,
        };
        let mut child = Self::new_with_parts(
            self.state.clone(),
            self.cfg().clone(),
            self.shared.pins.clone(),
            tasks::Tasks::default(),
            Some(deadline),
        );
        child.ask_read = self.ask_read.clone();
        child
    }

    /// This server with a cell that receives the source of the first dataset a call
    /// resolves. The source is taken from the store object that the call then reads, so
    /// a later rename or replacement of the branch does not change it.
    pub(super) fn recording_source(mut self) -> (Self, Arc<OnceLock<ServingSource>>) {
        let cell = Arc::new(OnceLock::new());
        self.serving = Some(cell.clone());
        (self, cell)
    }

    /// Resolve a stored Ask once, retaining the selector's configuration even for
    /// tools without an `at` argument. Only a request-local clone gets the pin.
    pub fn pin_ask(
        &self,
        principal: &Principal,
        dataset: &str,
        at: Option<&Value>,
        options: &sparkles::history::HistoryOptions,
        ctx: &errors::ErrorContext<'_>,
    ) -> Result<Self, errors::ToolError> {
        let ds = self.dataset_on_branch(principal, Some(dataset))?;
        let selector = tools::selector(None, at)?;
        let mut read = self
            .shared
            .pins
            .resolve_read(&ds, selector.as_ref(), options, &|e| ctx.engine(e))?;
        read.snap = read.snap.pin_live_evidence();
        let mut child = self.clone();
        child.ask_read = Some(Arc::new(AskRead {
            dataset: ds,
            read,
            mixed: AtomicBool::new(false),
        }));
        Ok(child)
    }

    pub fn ask_head_unchanged(&self) -> bool {
        self.ask_read.as_ref().is_some_and(|pin| {
            let now = pin.dataset.store.snapshot();
            now.commit == pin.read.snap.commit
                && now.evidence_visibility_stamp() == pin.read.snap.evidence_visibility_stamp()
        })
    }

    pub fn ask_snapshot(&self) -> Option<&Arc<sparkles::store::Snapshot>> {
        self.ask_read.as_ref().map(|pin| &pin.read.snap)
    }

    /// C22 reselects reports after drafting, so a deleted report must disappear
    /// even if the earlier availability probe found it. Record any divergence
    /// before the report reader consumes that live snapshot.
    pub fn ask_report_snapshot(
        &self,
        ds: &Arc<crate::state::Dataset>,
    ) -> Option<Arc<sparkles::store::Snapshot>> {
        let pin = self.ask_read.as_ref()?;
        let now = ds.store.snapshot().pin_live_evidence();
        if !Arc::ptr_eq(ds, &pin.dataset)
            || now.commit != pin.read.snap.commit
            || now.evidence_visibility_stamp() != pin.read.snap.evidence_visibility_stamp()
        {
            pin.mixed.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Some(now)
    }

    /// Only a single proven state can supply the stored access record.
    pub fn ask_disclosure_snapshot(&self) -> Option<&Arc<sparkles::store::Snapshot>> {
        self.ask_read
            .as_ref()
            .filter(|pin| !pin.mixed.load(std::sync::atomic::Ordering::Relaxed))
            .map(|pin| &pin.read.snap)
    }

    /// The absolute deadline cap imposed on calls through this server, if any.
    pub fn deadline(&self) -> Option<Instant> {
        self.shared.deadline
    }

    pub fn cfg(&self) -> &McpConfig {
        &self.shared.cfg
    }

    /// The configured candidate tools, in `tools/list` order (adapter schema cache reads
    /// this so handlers installed later on the same [`AppState`] are served without
    /// rebuilding the server or adapter).
    pub fn tools(&self) -> &[schemas::ToolDef] {
        &self.shared.tools
    }

    fn assist_handler_present(&self, name: &str) -> bool {
        match name {
            "ask" => crate::assist_hooks(&self.state).ask.is_some(),
            "community_reports" => crate::assist_hooks(&self.state).community_reports.is_some(),
            _ => true,
        }
    }

    pub fn offers(&self, name: &str) -> bool {
        self.shared.tools.iter().any(|t| t.name == name) && self.assist_handler_present(name)
    }

    /// Whether `p` may call `sparql_update`: the server offers it and `p` may write to a
    /// dataset it can see. Tool listings leave the tool out otherwise.
    pub fn may_update(&self, p: &Principal) -> bool {
        self.offers("sparql_update")
            && self
                .visible(p)
                .iter()
                .any(|ds| p.can(&ds.name, Level::Write))
    }

    /// Whether `p` may write to some branch of a dataset it can see, which the other
    /// write tools (`assert_facts` and the branch tools) need to be listed.
    pub fn may_write_somewhere(&self, p: &Principal) -> bool {
        self.state.datasets().values().any(|ds| {
            self.exposed(&ds.name)
                && p.level_any_branch(&ds.name)
                    .is_some_and(|l| l >= Level::Write)
        })
    }

    /// Whether `p` may call the offered tool `name`: the write tool needs a dataset
    /// `p` may write to, and `graphql_query` one with a GraphQL schema that `p` may
    /// query. Tool listings leave out the others. The write tools are listed by the
    /// grants of an OIDC access token's principal, not by the token's scopes, so that a
    /// client limited to `sparkles:read` learns of them and gets the scope challenge of
    /// `http.rs` when it calls one (the call itself is checked against the scopes).
    pub fn allows(&self, p: &Principal, name: &str) -> bool {
        match name {
            n if catalog::READ.contains(&n) || catalog::WRITE.contains(&n) => {
                catalog::listed(self, p, n)
            }
            "sparql_update" => self.may_update(&p.without_oauth_scopes()),
            n if branches::WRITE_TOOLS.contains(&n) => {
                self.offers(n) && self.may_write_somewhere(&p.without_oauth_scopes())
            }
            #[cfg(feature = "graphql")]
            "graphql_query" => self.graphql_available(p),
            "ask" => self.ask_available(p),
            "community_reports" => crate::assist_hooks(&self.state).community_reports.is_some(),
            _ => true,
        }
    }

    /// The offered tools `p` may call, in `tools/list` order.
    pub fn tools_for(&self, p: &Principal) -> Vec<&schemas::ToolDef> {
        self.shared
            .tools
            .iter()
            .filter(|t| self.allows(p, t.name))
            .collect()
    }

    /// Whether MCP may show the dataset `name` at all (`serve --mcp-dataset`).
    pub fn exposed(&self, name: &str) -> bool {
        let patterns = &self.shared.cfg.datasets;
        patterns.is_empty() || patterns.iter().any(|p| crate::auth::glob(p, name))
    }

    /// Report the limits used for this caller by both discovery and list_datasets.
    pub(super) fn caller_limits(&self, p: &Principal) -> Value {
        let cfg = self.cfg();
        let limits = &self.state.limits;
        serde_json::json!({
            "defaultMaxRows": 100.min(cfg.max_rows),
            "maxRows": cfg.max_rows,
            "defaultMaxBytes": 65536.min(cfg.max_bytes),
            "maxBytes": cfg.max_bytes,
            "defaultTimeoutSeconds": cfg.default_timeout_secs(),
            "maxTimeoutSeconds": cfg.max_timeout_secs(),
            "service": cfg.allow_service && p.has(crate::auth::ServerPerm::Federate),
            "updates": self.may_update(p),
            "compute": {
                "queryMemoryBytes": cfg.query_memory_bytes,
                "maxIntermediateRows": limits.max_rows,
                "maxRowsProduced": limits.max_rows_produced,
            },
            "session": {
                "maxConcurrent": cfg.max_concurrent,
                "maxHttpSessions": http::conf(&self.state).map(|c| c.max_sessions),
                "maxPins": pins::TOTAL,
                "maxCursorsPerPin": pins::CURSORS_PER_PIN,
                "maxPinsPerDataset": pins::PER_DATASET,
                "pinIdleSeconds": pins::IDLE.as_secs(),
            }
        })
    }

    fn tool_datasets(&self) -> std::collections::BTreeMap<String, Arc<Dataset>> {
        self.state.datasets()
    }

    /// The datasets `p` may read through MCP, in name order.
    pub fn visible(&self, p: &Principal) -> Vec<Arc<Dataset>> {
        self.tool_datasets()
            .values()
            .filter(|ds| self.exposed(&ds.name) && p.can(&ds.name, Level::Read))
            .cloned()
            .collect()
    }

    /// Run one tool call: wait for a slot, then run the tool on a blocking thread.
    pub async fn call(
        &self,
        name: &str,
        args: Map<String, Value>,
        call: Call,
    ) -> Result<Result<Outcome, ToolError>, UnknownTool> {
        if !self.known(&call.principal, name) {
            return Err(UnknownTool(name.to_string()));
        }
        Ok(self.run(name, args, call).await)
    }

    /// Run the tool `name` on this thread as `call.principal`, with no slot. The asking
    /// pipeline (`crate::ask`) calls its tools this way from its own blocking thread.
    pub fn run_now(
        &self,
        name: &str,
        args: Map<String, Value>,
        call: &mut Call,
    ) -> Result<Outcome, ToolError> {
        self.prepare_call(call)?;
        tools::run(self, name, args, call).map_err(|e| errors::public(e, &call.request_id))
    }

    /// Whether `p` may call the tool `name`: an offered tool (the write tool checks for
    /// itself which datasets `p` may write to) or one of its stored queries.
    pub fn known(&self, p: &Principal, name: &str) -> bool {
        (self.offers(name) && (branches::WRITE_TOOLS.contains(&name) || self.allows(p, name)))
            || self.stored_tool(p, name).is_some()
    }

    /// [`McpServer::call`] for a tool whether or not it is offered (resources are read
    /// through the tools).
    async fn run(
        &self,
        name: &str,
        args: Map<String, Value>,
        mut call: Call,
    ) -> Result<Outcome, ToolError> {
        self.admit_call(&mut call).await?;
        let Ok(permit) = self.shared.slots.clone().acquire_owned().await else {
            return Err(ToolError::internal(&call.request_id));
        };
        let server = self.clone();
        let name = name.to_string();
        let request_id = call.request_id.clone();
        // These lifecycle operations emit after their actual mutation. Carry the
        // original tracing context into their blocking worker as well as Call.
        let audit = matches!(
            name.as_str(),
            "create_branch" | "delete_branch" | "handoff_branch"
        )
        .then(|| crate::audit::Actor::tool(&call.principal, &call.request_id));
        let joined = tokio::task::spawn_blocking(move || {
            // the slot, and the request's rate-limit permits in `call.held`, are held
            // until the work itself ends, even if the caller is gone
            let _permit = permit;
            let out = match audit {
                Some(actor) => actor.in_scope(|| tools::run(&server, &name, args, &call)),
                None => tools::run(&server, &name, args, &call),
            };
            out.map_err(|e| errors::public(e, &call.request_id))
        })
        .await;
        joined.unwrap_or_else(|e| {
            tracing::error!(target: "sparkles::mcp", request_id, "MCP tool call panicked: {e}");
            Err(ToolError::internal(&request_id))
        })
    }

    /// The dataset a call of `p` names; it may be omitted when `p` sees exactly one. A
    /// dataset `p` may not read is reported like one that does not exist.
    pub fn dataset(&self, p: &Principal, name: Option<&str>) -> Result<Arc<Dataset>, ToolError> {
        let datasets = self.visible(p);
        let available = || {
            let names: Vec<&str> = datasets.iter().map(|d| d.name.as_str()).collect();
            format!("available datasets: {}", names.join(", "))
        };
        match name {
            None if datasets.len() == 1 => Ok(datasets[0].clone()),
            None => Err(ToolError::new(
                "unknown-dataset",
                404,
                if datasets.is_empty() {
                    "this server has no datasets".to_string()
                } else {
                    "dataset is required: this server has several datasets".to_string()
                },
            )
            .hint(available())),
            Some(n) => {
                if n.is_empty()
                    || !n
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
                {
                    return Err(ToolError::bad_argument(format!(
                        "invalid dataset name '{n}': use a name from list_datasets"
                    )));
                }
                datasets
                    .iter()
                    .find(|d| d.name == n)
                    .cloned()
                    .ok_or_else(|| {
                        ToolError::new("unknown-dataset", 404, format!("no dataset '{n}'"))
                            .hint(available())
                    })
            }
        }
    }
}

/// `sparkles mcp`: serve the datasets over stdio until stdin closes.
pub fn run(args: McpArgs, store_opts: StoreOptions) -> Result<()> {
    run_with_hooks(
        args,
        store_opts,
        crate::hooks(),
        crate::AssistHooks::default(),
    )
}

/// Default MCP per-call query memory budget in MiB, scaled from host headroom up to 2048 MiB.
pub(crate) fn default_query_memory_mb() -> u64 {
    sparkles_runtime::server_memory::default_vector_memory_mb().min(2048)
}

/// Shared limit and selection validation for both `sparkles mcp` (`McpArgs`) and
/// `sparkles serve --mcp` (`ServeArgs`).
pub(crate) struct LimitFlags<'a> {
    pub max_rows: (&'a str, usize),
    pub max_bytes: (&'a str, usize),
    pub max_concurrent: (&'a str, usize),
    pub disable_tool: (&'a str, &'a [String]),
    pub profile: (&'a str, &'a [String]),
    pub tools: (&'a str, &'a [String]),
    pub dataset: (&'a str, &'a [String]),
    pub scratch_ttl: (&'a str, Option<&'a str>),
}

pub(crate) fn validate_common(
    f: LimitFlags<'_>,
) -> Result<(Option<BTreeSet<String>>, Option<Duration>)> {
    if f.max_rows.1 == 0 {
        bail!("{} must be at least 1", f.max_rows.0);
    }
    if f.max_bytes.1 < 1024 {
        bail!("{} must be at least 1024", f.max_bytes.0);
    }
    if f.max_concurrent.1 == 0 {
        bail!("{} must be at least 1", f.max_concurrent.0);
    }
    for t in f.disable_tool.1 {
        if !schemas::all_tools().contains(&t.as_str()) {
            bail!(
                "{}: unknown tool '{t}' (tools: {})",
                f.disable_tool.0,
                schemas::all_tools().join(", ")
            );
        }
    }
    let only = profiles::select(f.profile.1, f.tools.1, (f.profile.0, f.tools.0))?;
    for d in f.dataset.1 {
        if d.is_empty()
            || !d
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-' | b'*'))
        {
            bail!(
                "{} '{d}': expected a dataset name or a `*` pattern",
                f.dataset.0
            );
        }
    }
    let scratch_ttl = match f.scratch_ttl.1 {
        None => None,
        Some(d) => {
            let ms = crate::parse_duration_ms(d)
                .map_err(|e| anyhow::anyhow!("{}: {e}", f.scratch_ttl.0))?;
            if ms == 0 {
                bail!("{} must be longer than 0", f.scratch_ttl.0);
            }
            Some(Duration::from_millis(ms))
        }
    };
    Ok((only, scratch_ttl))
}

/// `sparkles mcp` with explicitly injected runtime [`crate::state::McpHooks`] and
/// [`crate::AssistHooks`] (used by `sparkles-server` so stdio MCP serves Ask, Explain,
/// and GraphRAG tools with the same hooks as HTTP).
pub fn run_with_hooks(
    args: McpArgs,
    store_opts: StoreOptions,
    mcp_hooks: crate::state::McpHooks,
    assist_hooks: crate::AssistHooks,
) -> Result<()> {
    #[cfg(feature = "auth")]
    if let Some(url) = &args.url {
        if !args.dataset.is_empty() {
            bail!(
                "--dataset applies only with local databases (--loc or --data); a bridged server controls dataset access"
            );
        }
        if args.models.model_config.is_some() || !args.models.model_secret.is_empty() {
            bail!(
                "--model-config and --model-secret apply only with local databases (--loc); a bridged server uses its own model configuration"
            );
        }
        if let Some(name) = &args.bridge_dataset
            && !sparkles::catalog::valid_name(name)
        {
            bail!("invalid --dataset name");
        }
        return bridge::run(
            url,
            args.token.clone(),
            args.insecure_http,
            args.bridge_dataset,
        );
    }
    if !(args.timeout.is_finite() && args.timeout > 0.0) {
        bail!("--timeout expects a positive number of seconds");
    }
    let (only, scratch_ttl) = validate_common(LimitFlags {
        max_rows: ("--result-max-rows", args.result_max_rows),
        max_bytes: ("--max-bytes", args.max_bytes),
        max_concurrent: ("--max-concurrent", args.max_concurrent),
        disable_tool: ("--disable-tool", &args.disable_tool),
        profile: ("--profile", &args.profile),
        tools: ("--tools", &args.tools),
        dataset: ("--dataset", &args.dataset),
        scratch_ttl: ("--scratch-branch-ttl", args.scratch_branch_ttl.as_deref()),
    })?;
    let timeout = Duration::from_secs_f64(args.timeout);
    let mut st = crate::state::AppStateBuilder::standalone(store_opts, timeout)
        .with_mcp_hooks(mcp_hooks)
        .with_extension(Arc::new(assist_hooks))
        .build_standalone();
    // without --allow-update the process never writes: no write tool is offered
    st.read_only = !args.allow_update;
    st.allow_service = args.allow_service;
    st.outbound = args.outbound.policy()?;
    if let Some(models) = args.models.load(args.outbound.local_policy()?)? {
        st.models.store(Some(models));
    }
    st.schema_max_entries = args.schema_max_entries;
    st.schema_statistics_above = args.schema_statistics_above.0;
    let query_memory_mb = args.query_memory_mb.unwrap_or_else(default_query_memory_mb);
    let memory = (query_memory_mb > 0).then_some(query_memory_mb << 20);
    st.limits = crate::state::Limits {
        query_memory_bytes: memory,
        max_result_bytes: None,
        max_rows: args.max_rows,
        max_rows_produced: (args.max_rows_produced > 0).then_some(args.max_rows_produced),
        update_timeout: None,
        ..Default::default()
    };
    let st = Arc::new(st);
    if args.data.is_empty() {
        for l in &args.loc {
            let (name, path) = match l.split_once('=') {
                Some((n, p)) => (n.to_string(), PathBuf::from(p)),
                None => {
                    let p = PathBuf::from(l);
                    let name = std::path::absolute(&p)
                        .ok()
                        .and_then(|a| a.file_name().map(|f| f.to_string_lossy().into_owned()))
                        .with_context(|| {
                            format!("--loc {l}: cannot derive a dataset name; use NAME=PATH")
                        })?;
                    (name, p)
                }
            };
            if !path.join("CURRENT").is_file() {
                bail!("--loc {l}: {} is not a database directory", path.display());
            }
            st.attach_existing(&name, &path)?;
        }
    } else {
        let ds = st.attach(&args.name, DbType::Mem, None)?;
        let sources = args
            .data
            .iter()
            .map(|f| Source::from_path(f, None))
            .collect::<Result<Vec<_>, _>>()?;
        ds.store.load(&sources)?;
        #[cfg(feature = "text")]
        if args.text {
            ds.store
                .enable_text(sparkles::text::TextConfig::default())?;
        }
    }
    let cfg = McpConfig {
        max_rows: args.result_max_rows,
        max_bytes: args.max_bytes,
        max_timeout: timeout,
        query_memory_bytes: memory,
        allow_service: args.allow_service,
        allow_update: args.allow_update,
        max_concurrent: args.max_concurrent,
        disabled: args.disable_tool.into_iter().collect(),
        profiles: args.profile,
        only,
        datasets: args.dataset,
        stored_queries: !args.no_stored_queries,
        task_after: Duration::from_millis(args.task_after_ms),
        scratch_ttl,
        ui_url: match args.ui_url {
            Some(u) if !(u.starts_with("http://") || u.starts_with("https://")) => {
                bail!("--ui-url {u}: expected an http or https URL")
            }
            u => u,
        },
        ..McpConfig::default()
    };
    let expire = args.allow_update && !args.no_scratch_expiry;
    let server = McpServer::new(st.clone(), cfg);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(crate::THREAD_STACK)
        .enable_all()
        .build()?;
    if expire {
        // an idle scratch branch goes before the first call, then every ten minutes
        branches::expire_for_stdio(
            &st,
            rt.handle(),
            branches::STDIO_EVERY,
            Arc::new(branches::now_ms),
            scratch_ttl,
            None,
        );
    }
    let res = rt.block_on(adapter::serve_stdio(server));
    rt.shutdown_timeout(Duration::from_millis(200));
    res
}

#[cfg(all(test, feature = "auth"))]
mod bridge_arg_tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Harness {
        #[command(flatten)]
        args: McpArgs,
    }

    #[test]
    fn bridge_mode_rejects_dataset_flag_at_parse_and_runtime() {
        let parsed =
            Harness::try_parse_from(["mcp", "--url", "http://127.0.0.1:3030", "--dataset", "ds"]);
        assert!(
            parsed.is_err(),
            "expected clap to reject --url with --dataset"
        );

        let mut args = Harness::parse_from(["mcp", "--url", "http://127.0.0.1:3030"]).args;
        args.dataset.push("ds".into());
        let err = run_with_hooks(
            args,
            StoreOptions::default(),
            crate::state::McpHooks::default(),
            crate::AssistHooks::default(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("--dataset"),
            "unexpected error: {err:#}"
        );
    }
}
