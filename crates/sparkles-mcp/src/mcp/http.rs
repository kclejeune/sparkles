//! `/$/mcp`: the MCP tools over the Streamable HTTP transport (`sparkles serve --mcp`).
//!
//! rmcp's `StreamableHttpService` speaks the transport: one JSON-RPC message per POST,
//! answered with `application/json` (or an SSE stream when a legacy session needs one),
//! the `MCP-Protocol-Version`, `Mcp-Method` and `Mcp-Name` header checks, and for
//! clients of the `initialize` era, sessions named by `Mcp-Session-Id` (GET opens a
//! session's SSE stream and DELETE ends the session). Modern `2026-07-28` requests are
//! stateless.
//!
//! This layer sits between the router and rmcp, inside the server's own middleware, so
//! the request has already passed the Host and Origin checks, authentication and the
//! route's permission (any caller). It then:
//!
//! * answers `401` with the server's challenges to an anonymous caller that can read no
//!   dataset, or to every anonymous caller with `--mcp-require-auth`, so that clients
//!   know to sign in;
//! * answers `403` with an `insufficient_scope` challenge (RFC 6750 §3.1) to a message
//!   of an OIDC access token whose `sparkles:` scopes do not cover what the message
//!   needs while the principal's grants do, so that the client asks for that scope;
//! * binds each legacy session to the principal that opened it: another caller's
//!   requests with that session id get `404`, like an unknown session;
//! * bounds the number of legacy sessions;
//! * charges the rate limit of the message's class on its dataset, as the SPARQL
//!   endpoints do (a tool call is a `query`, `sparql_update` an `update`), and keeps
//!   the concurrency permits until the tool's work ends.
//!
//! Each tool call then runs as the request's principal (`adapter.rs`).

use super::adapter::{Adapter, Transport};
use super::admission::{RequestLimits, overloaded};
use super::retained::{Framing, ResponseSlot, SlotGuard};
use super::session::{CreditedSessionManager, CreditedSseBody, HTTP_SSE_SLOT};
use super::{DEFAULT_MAX_CONCURRENT, McpConfig, McpServer};
use crate::auth::Principal;
use crate::ratelimit::Class;
use crate::state::AppState;
use anyhow::{Result, bail};
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::MethodRouter;
use parking_lot::Mutex;
use rmcp::transport::streamable_http_server::session::local::SessionConfig;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// The largest JSON-RPC message (a `sparql_update` of 1 Mi characters, escaped).
pub(super) const MAX_BODY_BYTES: usize = 4 << 20;

const SESSION_HEADER: &str = "mcp-session-id";

/// `sparkles serve` flags of the MCP endpoint.
#[derive(clap::Args, Debug)]
pub struct ServeArgs {
    /// Serve the MCP tools over Streamable HTTP at /$/mcp. Each call runs as the
    /// request's caller and sees only the datasets it may read
    #[arg(long)]
    pub mcp: bool,
    /// Offer the write tools at /$/mcp (sparql_update, assert_facts and the branch tools
    /// that write) to callers that may write to a dataset (ignored, with a warning, on a
    /// --read-only server)
    #[arg(long)]
    pub mcp_allow_update: bool,
    /// Delete scratch branches that MCP's create_branch made once their last commit, or
    /// their creation when they have none, is older than this duration (`90m`, `12h`,
    /// `7d`; off by default)
    #[arg(long, value_name = "DURATION")]
    pub mcp_scratch_branch_ttl: Option<String>,
    /// Do not offer the datasets' stored queries as tools at /$/mcp
    #[arg(long)]
    pub mcp_no_stored_queries: bool,
    /// Allow federated SERVICE calls in MCP queries (--no-service still wins, and with
    /// auth the caller needs the `federate` permission)
    #[arg(long)]
    pub mcp_allow_service: bool,
    /// Datasets the MCP tools may see, by name or `*` pattern (repeatable; default all).
    /// Permissions still apply within them
    #[arg(long, value_name = "PATTERN")]
    pub mcp_dataset: Vec<String>,
    /// Largest `maxRows` an MCP sparql_query call may request
    #[arg(long, value_name = "N", default_value_t = 1000)]
    pub mcp_max_rows: usize,
    /// Largest `maxBytes` an MCP sparql_query call may request
    #[arg(long, value_name = "N", default_value_t = 1 << 20)]
    pub mcp_max_bytes: usize,
    /// Memory budget of an MCP call's queries, in MiB, capped by --query-memory-mb (0:
    /// that cap alone)
    #[arg(long, value_name = "N", default_value_t = 2048)]
    pub mcp_query_memory_mb: u64,
    /// MCP tool calls that run at once; further calls wait for a slot
    #[arg(long, value_name = "N", default_value_t = DEFAULT_MAX_CONCURRENT)]
    pub mcp_max_concurrent: usize,
    /// Do not offer this MCP tool (repeatable)
    #[arg(long, value_name = "NAME")]
    pub mcp_disable_tool: Vec<String>,
    /// Offer only the MCP tools of this profile: all (the default), explore, memory or
    /// admin (repeatable; with --mcp-tools, the tools of both)
    #[arg(long, value_name = "NAME")]
    pub mcp_profile: Vec<String>,
    /// Offer only these MCP tools, separated by commas (repeatable; with
    /// --mcp-profile, the tools of both)
    #[arg(long, value_name = "NAME,...", value_delimiter = ',')]
    pub mcp_tools: Vec<String>,
    /// MCP sessions of clients that use the `initialize` handshake, at once (0: no
    /// sessions; such clients are served without one)
    #[arg(long, value_name = "N", default_value_t = 256)]
    pub mcp_max_sessions: usize,
    /// How long an MCP tool call of a client that supports tasks runs before it becomes
    /// a task that the client polls, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = 2000)]
    pub mcp_task_after_ms: u64,
    /// With auth, answer every anonymous request to /$/mcp with 401, even when anonymous
    /// callers may read a dataset, so that MCP clients sign in (with an [oidc] provider,
    /// through OAuth discovery)
    #[arg(long)]
    pub mcp_require_auth: bool,
}

/// The endpoint's settings (`AppState::mcp_slot`).
pub struct HttpConf {
    pub cfg: McpConfig,
    /// legacy sessions at once (0: legacy clients are served statelessly)
    pub max_sessions: usize,
    /// ends the SSE streams and sessions when the server shuts down
    pub shutdown: CancellationToken,
    /// every anonymous request gets `401` (`--mcp-require-auth`)
    pub require_auth: bool,
}

/// Read the active MCP HTTP configuration bound on `st`.
pub fn conf(st: &AppState) -> Option<Arc<HttpConf>> {
    st.mcp_conf::<HttpConf>()
}

/// Bind the MCP HTTP configuration on `st` once before router assembly.
/// Returns an error if `st` already has an MCP configuration bound or sealed by a router.
pub fn set_conf(st: &AppState, conf: Option<Arc<HttpConf>>) -> Result<()> {
    crate::install_hooks(st);
    st.bind_mcp_conf(conf)
}

impl ServeArgs {
    /// The endpoint's settings, or `None` without `--mcp`. `st` holds the server's
    /// limits, read-only switch and SERVICE setting.
    pub fn conf(&self, st: &AppState) -> Result<Option<HttpConf>> {
        if !self.mcp {
            return Ok(None);
        }
        if self.mcp_max_rows == 0 {
            bail!("--mcp-max-rows must be at least 1");
        }
        if self.mcp_max_bytes < 1024 {
            bail!("--mcp-max-bytes must be at least 1024");
        }
        if self.mcp_max_concurrent == 0 {
            bail!("--mcp-max-concurrent must be at least 1");
        }
        for t in &self.mcp_disable_tool {
            if !super::schemas::all_tools().contains(&t.as_str()) {
                bail!(
                    "--mcp-disable-tool: unknown tool '{t}' (tools: {})",
                    super::schemas::all_tools().join(", ")
                );
            }
        }
        let only = super::profiles::select(
            &self.mcp_profile,
            &self.mcp_tools,
            ("--mcp-profile", "--mcp-tools"),
        )?;
        for d in &self.mcp_dataset {
            if d.is_empty()
                || !d
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-' | b'*'))
            {
                bail!("--mcp-dataset '{d}': expected a dataset name or a `*` pattern");
            }
        }
        if self.mcp_allow_update && st.read_only {
            tracing::warn!(target: "sparkles::mcp::http", "--mcp-allow-update has no effect on a --read-only server");
        }
        if self.mcp_allow_service && !st.allow_service {
            tracing::warn!(target: "sparkles::mcp::http", "--mcp-allow-service has no effect with --no-service");
        }
        let scratch_ttl = match &self.mcp_scratch_branch_ttl {
            None => None,
            Some(d) => {
                let ms = crate::parse_duration_ms(d)
                    .map_err(|e| anyhow::anyhow!("--mcp-scratch-branch-ttl: {e}"))?;
                if ms == 0 {
                    bail!("--mcp-scratch-branch-ttl must be longer than 0");
                }
                Some(std::time::Duration::from_millis(ms))
            }
        };
        let mcp_memory = (self.mcp_query_memory_mb > 0).then_some(self.mcp_query_memory_mb << 20);
        let query_memory_bytes = match (mcp_memory, st.limits.query_memory_bytes) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        Ok(Some(HttpConf {
            cfg: McpConfig {
                max_rows: self.mcp_max_rows,
                max_bytes: self.mcp_max_bytes,
                // calls may ask for up to the server's default query timeout
                max_timeout: st.default_timeout,
                query_memory_bytes,
                allow_service: self.mcp_allow_service && st.allow_service,
                allow_update: self.mcp_allow_update && !st.read_only,
                max_concurrent: self.mcp_max_concurrent,
                disabled: self
                    .mcp_disable_tool
                    .iter()
                    .cloned()
                    .collect::<BTreeSet<_>>(),
                profiles: self.mcp_profile.clone(),
                only,
                datasets: self.mcp_dataset.clone(),
                stored_queries: !self.mcp_no_stored_queries,
                task_after: std::time::Duration::from_millis(self.mcp_task_after_ms),
                scratch_ttl,
                http: true,
                ..McpConfig::default()
            },
            max_sessions: self.mcp_max_sessions,
            shutdown: CancellationToken::new(),
            require_auth: self.mcp_require_auth,
        }))
    }
}

/// A request's share of its rate-limit permits, carried to the tool's blocking work.
#[derive(Clone)]
pub struct HeldShare(#[allow(dead_code)] Arc<crate::ratelimit::Held>);

/// The query memory grant a tool call was admitted with, carried to the tool's queries
/// (X08-P1-grant-routing). The task-local grant of the HTTP routes does not reach the
/// task that rmcp runs a tool on, so it travels in the request instead.
#[derive(Clone)]
pub struct GrantShare(pub Arc<sparkles::sparql::pool::PoolGrant>);

struct Endpoint {
    limits: RequestLimits,
    state: Arc<AppState>,
    server: McpServer,
    service: StreamableHttpService<Adapter, CreditedSessionManager>,
    sessions: Arc<CreditedSessionManager>,
    sse_keep_alive: Option<Duration>,
    shutdown: CancellationToken,
    /// the principal (`Principal::id`) that opened each legacy session
    owners: Mutex<HashMap<String, String>>,
    max_sessions: usize,
    require_auth: bool,
}

/// Notifications and client replies can unblock work and need no request slot.
fn admit_request(
    limits: &RequestLimits,
    message: &Value,
    extensions: &mut axum::http::Extensions,
) -> Option<Response> {
    let method = message["method"].as_str()?;
    let id = message
        .get("id")
        .filter(|id| id.is_string() || id.is_i64())?;
    if let Some(slot) = limits.admit(method) {
        extensions.insert(slot);
        return None;
    }
    Some(overloaded_response(id))
}

fn overloaded_response(id: &Value) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        axum::Json(json!({"jsonrpc": "2.0", "id": id, "error": overloaded()})),
    )
        .into_response()
}

fn is_json_content_type(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
        })
}

/// The `/$/mcp` route, or `None` when the endpoint is off.
pub fn route(state: &Arc<AppState>) -> Option<MethodRouter<Arc<AppState>>> {
    route_inner(state, SessionConfig::default(), None)
}

#[cfg(test)]
pub fn route_with_session_config(
    state: &Arc<AppState>,
    session_config: SessionConfig,
    task_ttl: Option<Duration>,
) -> Option<MethodRouter<Arc<AppState>>> {
    route_inner(state, session_config, task_ttl)
}

fn route_inner(
    state: &Arc<AppState>,
    session_config: SessionConfig,
    task_ttl: Option<Duration>,
) -> Option<MethodRouter<Arc<AppState>>> {
    let conf = state.seal_mcp_conf::<HttpConf>()?;
    #[cfg(test)]
    let server = match task_ttl {
        Some(ttl) => McpServer::new_with_task_ttl(state.clone(), conf.cfg.clone(), ttl),
        None => McpServer::new(state.clone(), conf.cfg.clone()),
    };
    #[cfg(not(test))]
    let server = {
        let _ = task_ttl;
        McpServer::new(state.clone(), conf.cfg.clone())
    };
    let adapter = Adapter::with_transport(server.clone(), Transport::Http);
    let max_timeout_secs = conf.cfg.max_timeout.as_secs_f64();
    server.shared.tasks.attach_shutdown(conf.shutdown.clone());
    let sessions = Arc::new(CreditedSessionManager::new(
        session_config,
        max_timeout_secs,
        conf.shutdown.clone(),
    ));
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(conf.max_sessions > 0)
        .with_json_response(true)
        .with_cancellation_token(conf.shutdown.clone())
        .with_max_request_body_bytes(MAX_BODY_BYTES)
        // the server's own Host and Origin checks ran before this layer (`auth`), as for
        // every route; rmcp's would refuse every name but localhost
        .disable_allowed_hosts()
        .disable_allowed_origins();
    let sse_keep_alive = config.sse_keep_alive;
    let service = StreamableHttpService::new(
        move || {
            let mut connection = adapter.clone();
            connection.new_session();
            Ok(connection)
        },
        sessions.clone(),
        config,
    );
    let ep = Arc::new(Endpoint {
        limits: RequestLimits::new(conf.cfg.max_concurrent),
        state: state.clone(),
        server,
        service,
        sessions,
        sse_keep_alive,
        shutdown: conf.shutdown.clone(),
        owners: Mutex::new(HashMap::new()),
        max_sessions: conf.max_sessions,
        require_auth: conf.require_auth,
    });
    Some(axum::routing::any(move |req: Request| {
        let ep = ep.clone();
        async move { ep.handle(req).await }
    }))
}

/// A JSON error body, like the server's other errors.
fn error(status: StatusCode, msg: &str) -> Response {
    let body = json!({ "error": msg });
    let mut r = (status, axum::Json(body.clone())).into_response();
    r.extensions_mut().insert(crate::http::ErrorJson(body));
    r
}

/// What a message costs: its rate-limit class and dataset, and whether it opens a
/// session.
#[derive(Debug, Default, PartialEq)]
struct Charge {
    class: Option<Class>,
    dataset: Option<String>,
    initialize: bool,
}

fn charge_of(message: &Value) -> Charge {
    let Value::Object(m) = message else {
        return Charge::default();
    };
    let params = m.get("params");
    let str_at = |v: Option<&Value>, k: &str| {
        v.and_then(|v| v.get(k))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    match m.get("method").and_then(Value::as_str) {
        Some("tools/call") => {
            let name = str_at(params, "name");
            let class = if name.as_deref().is_some_and(|n| {
                super::branches::call_writes(n, params.and_then(|p| p.get("arguments")))
            }) {
                Class::Update
            } else {
                Class::Query
            };
            // a stored query's tool names its dataset (`<dataset>__<query>`); `handle`
            // replaces this with the stored tool's own dataset, since the name is
            // sanitized and a parameter may be named `dataset`
            let dataset =
                str_at(params.and_then(|p| p.get("arguments")), "dataset").or_else(|| {
                    name.as_deref()
                        .and_then(|n| n.split_once("__"))
                        .map(|(ds, _)| ds.to_string())
                });
            Charge {
                class: Some(class),
                dataset,
                initialize: false,
            }
        }
        Some("resources/read") => Charge {
            class: Some(Class::Query),
            dataset: str_at(params, "uri").and_then(|u| {
                u.strip_prefix("sparkles://")
                    .and_then(|r| r.split_once('/'))
                    .map(|(ds, _)| ds.to_string())
            }),
            initialize: false,
        },
        Some("initialize") => Charge {
            initialize: true,
            ..Charge::default()
        },
        _ => Charge::default(),
    }
}

impl Endpoint {
    async fn handle(&self, req: Request) -> Response {
        // the auth layer names every caller (the local principal without auth)
        let Some(p) = req.extensions().get::<Principal>().cloned() else {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "request without a caller",
            );
        };
        // an anonymous caller that can read nothing is asked to sign in, and with
        // `--mcp-require-auth` every anonymous caller
        if self.state.auth.is_some()
            && p.is_anonymous()
            && (self.require_auth || self.server.visible(&p).is_empty())
        {
            return crate::auth::mcp_authentication_required(&self.state, &p, req.headers());
        }
        let session = req
            .headers()
            .get(SESSION_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        // a session belongs to the caller that opened it
        if let Some(s) = &session
            && self
                .owners
                .lock()
                .get(s)
                .is_some_and(|owner| *owner != p.access_id())
        {
            return error(StatusCode::NOT_FOUND, "Not Found: Session not found");
        }
        if req.method() != Method::POST {
            return self.forward(req, &p).await;
        }
        let (mut parts, body) = req.into_parts();
        let Ok(bytes) = axum::body::to_bytes(body, MAX_BODY_BYTES).await else {
            return error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "an MCP message may be at most 4 MiB",
            );
        };
        let Ok(message) = serde_json::from_slice::<Value>(&bytes) else {
            // JSON-RPC's parse error, without an id
            let body = json!({"jsonrpc": "2.0", "id": null,
                "error": {"code": -32700, "message": "Parse error: the body is not JSON"}});
            return (StatusCode::BAD_REQUEST, axum::Json(body)).into_response();
        };
        let mut charge = charge_of(&message);
        if charge.initialize && session.is_none() && self.max_sessions > 0 {
            let open = self.sessions.sessions.read().await.len();
            if open >= self.max_sessions {
                let mut r = error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "too many MCP sessions; retry later",
                );
                r.headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
                return r;
            }
        }
        // a stored query's tool is charged to its own dataset, whatever its arguments
        // say (its name is sanitized, and a parameter may be named `dataset`)
        if let Some(name) = message.pointer("/params/name").and_then(Value::as_str)
            && charge.class.is_some()
            && message.get("method").and_then(Value::as_str) == Some("tools/call")
            && !self.server.offers(name)
            && name.contains("__")
        {
            let target = self.stored_target(&p, name);
            let writes = target.as_ref().is_some_and(|(_, writes)| *writes);
            // the call runs the kind it is charged as, or is refused
            parts
                .extensions
                .insert(crate::ratelimit::StoredRun { writes });
            if let Some((ds, _)) = target {
                charge.dataset = Some(ds);
            }
            // a stored update writes, as sparql_update does
            if writes {
                charge.class = Some(Class::Update);
            }
        }
        // a call without `dataset` reads the caller's only dataset
        if charge.class.is_some() && charge.dataset.is_none() {
            let visible = self.server.visible(&p);
            if let [only] = visible.as_slice() {
                charge.dataset = Some(only.name.clone());
            }
        }
        // a token's scopes are checked for each message, before it is charged
        #[cfg(feature = "auth")]
        if p.oauth_scoped()
            && let Some(r) = self.scope_challenge(&p, &message).await
        {
            return r;
        }
        // Admit before waiting for rate or query memory permits.
        if let Some(response) = admit_request(&self.limits, &message, &mut parts.extensions) {
            return response;
        }
        let req = Request::from_parts(parts, Body::from(bytes));
        // a tool call or resource read runs queries, so it waits for the memory pool as
        // a query or update request does, inside the rate limiter's caps
        let admit = charge.class.is_some();
        match (&self.state.rate_limit, charge.class) {
            (Some(rl), Some(class)) => {
                crate::ratelimit::limit_as(rl, class, charge.dataset, req, |req| {
                    self.admitted(req, &p, admit)
                })
                .await
            }
            _ => self.admitted(req, &p, admit).await,
        }
    }

    /// The `403` scope challenge for `message` of a principal limited by its OAuth
    /// scopes, or `None` when its scopes cover what the message needs or when a scope
    /// would not help because its grants do not allow it either (the tool then answers
    /// as for any caller). A write tool needs `sparkles:update` on its dataset, and every
    /// other message `sparkles:read` on its dataset, or on some dataset when it names
    /// none. The bound of a scope does not depend on the branch, so the levels compared
    /// are those of any branch.
    #[cfg(feature = "auth")]
    async fn scope_challenge(&self, p: &Principal, message: &Value) -> Option<Response> {
        use crate::auth::{Level, ServerPerm, oauth};
        let auth = self.state.auth.as_ref()?;
        let (public, _) = crate::auth::protected_resource(&auth.policy(), true)?;
        // a response or notification of the client asks for nothing
        let method = message.get("method").and_then(Value::as_str)?;
        message.get("id")?;
        let tool = (method == "tools/call")
            .then(|| message.pointer("/params/name").and_then(Value::as_str))
            .flatten();
        let args = message.pointer("/params/arguments");
        let full = p.without_oauth_scopes();
        if tool.is_some_and(|name| {
            (super::catalog::READ.contains(&name)
                || (super::catalog::WRITE.contains(&name) && name != "catalog_mint_iri"))
                && super::catalog::listed(&self.server, p, name)
        }) && full.has(ServerPerm::ServerAdmin)
            && !p.has(ServerPerm::ServerAdmin)
        {
            return Some(crate::auth::insufficient_scope(
                p,
                &public,
                oauth::ADMIN,
                "catalog access needs server admin",
            ));
        }
        if let (Some(name), Some(args)) = (tool, args)
            && let Some(check) =
                super::branches::admin_scope_check(&self.server, p, &full, name, args)
        {
            // Scope checks precede normal admission. Bound both queued and
            // running lookups, retaining the slot if the caller goes away.
            let Some(slot) = self.limits.admit("tools/call") else {
                return Some(overloaded_response(&message["id"]));
            };
            let deadline = std::time::Instant::now() + Duration::from_millis(250);
            let lookup = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                check(deadline)
            });
            match tokio::time::timeout_at(deadline.into(), lookup).await {
                Ok(Ok(Ok(Some(ds)))) => {
                    return Some(crate::auth::insufficient_scope(
                        p,
                        &public,
                        oauth::ADMIN,
                        &format!("{name} on {ds} needs the sparkles:admin scope"),
                    ));
                }
                Ok(Ok(Ok(None))) => {}
                // Let the tool handle unknown branches as usual.
                Ok(Ok(Err(e))) if e.code() == "no-such-branch" => {}
                _ => return Some(overloaded_response(&message["id"])),
            }
        }
        let need = if tool.is_some_and(|t| {
            super::branches::call_writes(t, args)
                || self.stored_target(p, t).is_some_and(|(_, writes)| writes)
        }) {
            Level::Write
        } else {
            Level::Read
        };
        let target = self.scope_target(p, method, tool, message);
        let reaches =
            |who: &Principal, ds: &str| who.level_any_branch(ds).is_some_and(|l| l >= need);
        let short = match &target {
            Some(ds) => {
                self.state.get(ds).is_some()
                    && self.server.exposed(ds)
                    && reaches(&full, ds)
                    && !reaches(p, ds)
            }
            None => {
                let some = |who: &Principal| {
                    self.state
                        .datasets()
                        .values()
                        .any(|ds| self.server.exposed(&ds.name) && reaches(who, &ds.name))
                };
                some(&full) && !some(p)
            }
        };
        if !short {
            return None;
        }
        let scope = oauth::scope_for(need);
        let what = tool.unwrap_or(method);
        let msg = match &target {
            Some(ds) => format!("{what} on {ds} needs the {scope} scope"),
            None => format!("{what} needs the {scope} scope"),
        };
        Some(crate::auth::insufficient_scope(p, &public, scope, &msg))
    }

    /// The dataset of the stored query whose tool is `name`, or `None` for an offered
    /// tool or a name no stored tool has. The tool that runs is the one `p` sees, so it
    /// is looked up for `p` first. Only when `p`'s scopes hide it is it looked up for `p`
    /// without its scope bound, which a scope check needs. Tool names are made unique
    /// within the stored tools one principal sees, so the two lookups can differ only
    /// in that case.
    #[cfg(feature = "auth")]
    fn stored_dataset(&self, p: &Principal, name: &str) -> Option<String> {
        self.stored_target(p, name).map(|(ds, _)| ds)
    }

    /// The dataset of the stored tool `name` and whether it is a stored update, which
    /// writes.
    fn stored_target(&self, p: &Principal, name: &str) -> Option<(String, bool)> {
        if self.server.offers(name) || !name.contains("__") {
            return None;
        }
        let t = match self.server.stored_tool(p, name) {
            Some(t) => t,
            None if p.oauth_scoped() => self.server.stored_tool(&p.without_oauth_scopes(), name)?,
            None => return None,
        };
        Some((
            t.dataset.name.clone(),
            t.kind == sparkles::stored::Kind::Update,
        ))
    }

    /// The dataset a message acts on, for its scope check. A stored query's tool is
    /// bound to its dataset whatever its arguments say (a parameter may be named
    /// `dataset`), so its dataset comes from [`Endpoint::stored_dataset`], and a name
    /// with `__` that no stored tool has names no dataset. Other tools and prompts name
    /// it in `dataset`, and a resource in its URI. `None` when the message names none.
    #[cfg(feature = "auth")]
    fn scope_target(
        &self,
        p: &Principal,
        method: &str,
        tool: Option<&str>,
        message: &Value,
    ) -> Option<String> {
        let params = message.get("params");
        let arg = |k: &str| {
            params
                .and_then(|p| p.get("arguments"))
                .and_then(|a| a.get(k))
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        match method {
            "tools/call" => {
                let name = tool?;
                if !self.server.offers(name) && name.contains("__") {
                    return self.stored_dataset(p, name);
                }
                arg("dataset")
            }
            "prompts/get" => arg("dataset"),
            "resources/read" => params
                .and_then(|p| p.get("uri"))
                .and_then(Value::as_str)
                .and_then(|u| u.strip_prefix("sparkles://"))
                .and_then(|r| r.split_once('/'))
                .map(|(ds, _)| ds.to_string()),
            _ => None,
        }
    }

    /// Take an initial grant of the query memory pool when `admit`, waiting in arrival
    /// order as the HTTP query routes do, and hand the request to the tool with it.
    async fn admitted(&self, mut req: Request, p: &Principal, admit: bool) -> Response {
        if admit {
            match crate::server_memory::acquire(&self.state).await {
                Ok(Some(grant)) => {
                    req.extensions_mut().insert(GrantShare(Arc::new(grant)));
                }
                Ok(None) => {}
                Err(rejected) => return rejected.into_response(),
            }
        }
        self.forward(req, p).await
    }

    /// Hand the request to rmcp, and record the owner of a session it opens.
    ///
    /// Attaches a [`ResponseSlot`] so `Adapter` parks retained payloads instead of
    /// copying them through `rmcp`, and scopes [`HTTP_SSE_SLOT`] so legacy session SSE
    /// responses stream credited frames directly through [`CreditedSseBody`].
    async fn forward(&self, mut req: Request, p: &Principal) -> Response {
        // inside the rate limiter's scope: the tool keeps the permits while it works
        req.extensions_mut()
            .insert(HeldShare(Arc::new(crate::ratelimit::hold())));
        let slot = req
            .extensions_mut()
            .get_or_insert_with(ResponseSlot::open)
            .clone();
        let mut slot_guard = SlotGuard::new(slot.clone());
        // rmcp reads the Host even with its own check off; the server's check ran
        // already, and a request may come without one (HTTP/1.0, some proxies)
        if !req.headers().contains_key(header::HOST) && req.uri().authority().is_none() {
            req.headers_mut()
                .insert(header::HOST, HeaderValue::from_static("localhost"));
        }
        let sse_slot = Arc::new(Mutex::new(None));
        let resp = HTTP_SSE_SLOT
            .scope(sse_slot.clone(), self.service.handle(req))
            .await;
        if let Some(id) = resp
            .headers()
            .get(SESSION_HEADER)
            .and_then(|v| v.to_str().ok())
        {
            let open = self.sessions.sessions.read().await;
            let mut owners = self.owners.lock();
            owners.retain(|s, _| open.keys().any(|k| k.as_ref() == s.as_str()));
            owners.insert(id.to_string(), p.access_id());
        }
        if let Some(sse_rx) = sse_slot.lock().take()
            && resp.status() == StatusCode::OK
        {
            // Legacy session worker now owns `slot`'s lifecycle (until response send,
            // cancellation, or session close).
            slot_guard.disarm();
            let (parts, _) = resp.into_parts();
            let body = CreditedSseBody::new(sse_rx, self.sse_keep_alive, self.shutdown.clone());
            return Response::from_parts(parts, Body::new(body));
        }
        if resp.status() == StatusCode::OK
            && is_json_content_type(resp.headers())
            && let Some(staged) = slot.take()
        {
            let bytes = staged
                .into_frame_or_error(Framing::Json, self.server.cfg().max_timeout.as_secs_f64());
            let (mut parts, _) = resp.into_parts();
            if let Ok(len) = HeaderValue::from_str(&bytes.len().to_string()) {
                parts.headers.insert(header::CONTENT_LENGTH, len);
            }
            return Response::from_parts(parts, Body::from(bytes));
        }
        if resp.status().is_success() {
            slot.disarm_cancel_hook();
        }
        resp.map(Body::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn full_http_window_refuses_by_id_but_allows_control_messages() {
        let limits = RequestLimits::new(1);
        let held: Vec<_> = (0..crate::mcp::admission::MIN_REQUEST_SLOTS)
            .map(|_| limits.admit("tools/call").unwrap())
            .collect();
        let mut extensions = axum::http::Extensions::new();
        let request = json!({"jsonrpc":"2.0","id":"busy","method":"tools/call"});
        let response = admit_request(&limits, &request, &mut extensions).unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let error: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(error["id"], "busy");
        assert_eq!(error["error"]["data"]["commitState"], "not_started");
        for message in [
            json!({"jsonrpc":"2.0","method":"notifications/cancelled"}),
            json!({"jsonrpc":"2.0","id":42,"result":{}}),
        ] {
            assert!(admit_request(&limits, &message, &mut extensions).is_none());
            assert!(extensions.is_empty());
        }
        let cancel = json!({"jsonrpc":"2.0","method":"tasks/cancel","id":43});
        assert!(admit_request(&limits, &cancel, &mut extensions).is_none());
        assert!(extensions.get::<ResponseSlot>().is_some());
        drop(held);
        assert!(admit_request(&limits, &request, &mut extensions).is_none());
    }

    #[test]
    fn charges() {
        let c = |s: &str| charge_of(&serde_json::from_str(s).unwrap());
        assert_eq!(
            c(
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"sparql_query","arguments":{"dataset":"wiki","query":"ASK{}"}}}"#
            ),
            Charge {
                class: Some(Class::Query),
                dataset: Some("wiki".into()),
                initialize: false
            }
        );
        assert_eq!(
            c(
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"sparql_update","arguments":{"update":"CLEAR ALL"}}}"#
            )
            .class,
            Some(Class::Update)
        );
        assert_eq!(
            c(
                r#"{"jsonrpc":"2.0","id":1,"method":"resources/read","params":{"uri":"sparkles://t/schema"}}"#
            )
            .dataset
            .as_deref(),
            Some("t")
        );
        assert!(c(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#).initialize);
        assert_eq!(
            c(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#),
            Charge::default()
        );
        assert_eq!(c("[1,2]"), Charge::default());
    }

    #[test]
    fn json_content_type_check_rejects_sse_and_accepts_json_with_charset() {
        let mut h = axum::http::HeaderMap::new();
        assert!(!is_json_content_type(&h));
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        assert!(!is_json_content_type(&h));
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        assert!(is_json_content_type(&h));
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("Application/JSON"),
        );
        assert!(is_json_content_type(&h));
    }
}
