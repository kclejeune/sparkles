//! The memory tools over plain HTTP (C18 §10): `POST /api/v1/datasets/{ds}/sparql/check` (`check_query`),
//! `POST /api/v1/datasets/{ds}/memory/recall` (`recall` in its JSON format) and `POST /api/v1/datasets/{ds}/sparql/diagnose`
//! (`why_empty`).
//!
//! Each route runs the MCP tool itself, as the request's principal and over the
//! principal's view, with the limits the MCP endpoint would apply, so HTTP and MCP keep
//! one code path. The JSON body is the tool's arguments without `dataset`, which the
//! path names. A tool error is answered with its HTTP status and `{error, code,
//! hint?}`. `recall` reads the branch the request chose, by `?branch=` or by the path
//! form, or the one its body names. The other routes refuse a request that chose a
//! branch other than `main`.
//!
//! Phase 3m-a adds `POST /api/v1/datasets/{ds}/memory/facts` (`assert_facts`, which may name a `branch` in its
//! body as the tool does) and `POST /api/v1/datasets/{ds}/memory/brief` (the brief of §8.10.9, a
//! `Tools` method that MCP does not offer as a tool). Phase 3m-b adds `POST /api/v1/datasets/{ds}/memory/sources`
//! (`register_source`) and `GET /api/v1/datasets/{ds}/memory/sources` (`list_sources`, with its arguments in
//! the query string).
//!
//! `POST /api/v1/datasets/{ds}/memory/timeline` (`entity_timeline`) and `POST /api/v1/datasets/{ds}/memory/episode`
//! (`ingest_episode`) take the tools' arguments, which may name a `branch` in the body.

use super::{Call, McpConfig, McpServer, Outcome};
use crate::auth::Principal;
use crate::http::{AdminBody, ApiResult, err_body, err_code};
use crate::state::AppState;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Router};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/datasets/{ds}/sparql/check", post(check))
        .route("/api/v1/datasets/{ds}/memory/recall", post(recall))
        .route("/api/v1/datasets/{ds}/memory/link", post(link))
        .route("/api/v1/datasets/{ds}/memory/template", post(template))
        .route("/api/v1/datasets/{ds}/memory/timeline", post(timeline))
        .route("/api/v1/datasets/{ds}/memory/episode", post(episode))
        .route("/api/v1/datasets/{ds}/sparql/diagnose", post(diagnose))
        .route("/api/v1/datasets/{ds}/memory/facts", post(facts))
        .route("/api/v1/datasets/{ds}/memory/brief", post(brief))
        .route(
            "/api/v1/datasets/{ds}/memory/sources",
            post(register).get(sources),
        )
}

/// How a route runs its tool.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// an offered read tool
    Read,
    /// `assert_facts`: the route's own grants decide, not `--mcp-allow-update`
    Write,
    /// a `Tools` method that MCP does not offer
    Internal,
}

/// The tools' limits over HTTP: those of `/mcp` when the server runs it, else the
/// server's own query limits.
pub fn config(st: &AppState, mode: Mode) -> McpConfig {
    let mut cfg = match crate::mcp::http::conf(st) {
        Some(conf) => conf.cfg.clone(),
        None => McpConfig {
            max_timeout: st.default_timeout,
            query_memory_bytes: st.limits.query_memory_bytes,
            ..McpConfig::default()
        },
    };
    // grants decide what a caller sees here; the MCP endpoint's own dataset and tool
    // switches do not apply to these routes
    cfg.datasets.clear();
    cfg.disabled.clear();
    cfg.profiles.clear();
    cfg.only = None;
    // `POST /api/v1/datasets/{ds}/memory/facts` needs `write` on the graphs it writes, which the tool checks,
    // and a read-only server writes nothing
    cfg.allow_update = mode == Mode::Write && !st.read_only;
    cfg.allow_service = false;
    cfg.stored_queries = false;
    cfg.http = true;
    cfg
}

struct RestToolSpec {
    tool: &'static str,
    fixed: Option<(&'static str, &'static str)>,
    mode: Mode,
}

struct RestRequest {
    state: Arc<AppState>,
    ds: String,
    principal: Principal,
    headers: HeaderMap,
    body: AdminBody,
}

async fn check(
    State(state): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: AdminBody,
) -> ApiResult<Response> {
    run(
        RestToolSpec {
            tool: "check_query",
            fixed: None,
            mode: Mode::Read,
        },
        RestRequest {
            state,
            ds,
            principal,
            headers,
            body,
        },
    )
    .await
}

async fn facts(
    State(state): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: AdminBody,
) -> ApiResult<Response> {
    run(
        RestToolSpec {
            tool: "assert_facts",
            fixed: None,
            mode: Mode::Write,
        },
        RestRequest {
            state,
            ds,
            principal,
            headers,
            body,
        },
    )
    .await
}

async fn register(
    State(state): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: AdminBody,
) -> ApiResult<Response> {
    run(
        RestToolSpec {
            tool: "register_source",
            fixed: None,
            mode: Mode::Write,
        },
        RestRequest {
            state,
            ds,
            principal,
            headers,
            body,
        },
    )
    .await
}

/// `GET /api/v1/datasets/{ds}/memory/sources?graph=…&graphPrefix=…&needsExtraction=true&limit=N`: the query
/// string as `list_sources`' arguments.
async fn sources(
    State(state): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> ApiResult<Response> {
    let mut args = Map::new();
    let mut graphs: Vec<Value> = Vec::new();
    for (k, v) in form_urlencoded::parse(q.unwrap_or_default().as_bytes()) {
        let bad = |what: &str| {
            err_code(
                StatusCode::BAD_REQUEST,
                "bad-argument",
                format!("{k}: {what}"),
            )
        };
        match k.as_ref() {
            "graph" => graphs.push(v.into_owned().into()),
            "graphPrefix" => {
                args.insert("graphPrefix".into(), v.into_owned().into());
            }
            "needsExtraction" => {
                let b = match v.as_ref() {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    _ => return Err(bad("true or false")),
                };
                args.insert("needsExtraction".into(), b.into());
            }
            "limit" | "atCommit" => {
                let n: u64 = v.parse().map_err(|_| bad("a whole number"))?;
                args.insert(k.clone().into_owned(), n.into());
            }
            _ => return Err(bad("unknown parameter")),
        }
    }
    if !graphs.is_empty() {
        args.insert("graphs".into(), graphs.into());
    }
    let body = serde_json::to_vec(&Value::Object(args)).unwrap_or_default();
    run(
        RestToolSpec {
            tool: "list_sources",
            fixed: None,
            mode: Mode::Read,
        },
        RestRequest {
            state,
            ds,
            principal,
            headers,
            body: AdminBody(body.into()),
        },
    )
    .await
}

async fn brief(
    State(state): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: AdminBody,
) -> ApiResult<Response> {
    run(
        RestToolSpec {
            tool: "memory_brief",
            fixed: None,
            mode: Mode::Internal,
        },
        RestRequest {
            state,
            ds,
            principal,
            headers,
            body,
        },
    )
    .await
}

async fn link(
    State(state): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: AdminBody,
) -> ApiResult<Response> {
    run(
        RestToolSpec {
            tool: "link_entities",
            fixed: None,
            mode: Mode::Read,
        },
        RestRequest {
            state,
            ds,
            principal,
            headers,
            body,
        },
    )
    .await
}

async fn timeline(
    State(state): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: AdminBody,
) -> ApiResult<Response> {
    run(
        RestToolSpec {
            tool: "entity_timeline",
            fixed: None,
            mode: Mode::Read,
        },
        RestRequest {
            state,
            ds,
            principal,
            headers,
            body,
        },
    )
    .await
}

async fn episode(
    State(state): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: AdminBody,
) -> ApiResult<Response> {
    run(
        RestToolSpec {
            tool: "ingest_episode",
            fixed: None,
            mode: Mode::Write,
        },
        RestRequest {
            state,
            ds,
            principal,
            headers,
            body,
        },
    )
    .await
}

async fn template(
    State(state): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: AdminBody,
) -> ApiResult<Response> {
    run(
        RestToolSpec {
            tool: "shape_template",
            fixed: None,
            mode: Mode::Read,
        },
        RestRequest {
            state,
            ds,
            principal,
            headers,
            body,
        },
    )
    .await
}

async fn recall(
    State(state): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: AdminBody,
) -> ApiResult<Response> {
    run(
        RestToolSpec {
            tool: "recall",
            fixed: Some(("format", "json")),
            mode: Mode::Read,
        },
        RestRequest {
            state,
            ds,
            principal,
            headers,
            body,
        },
    )
    .await
}

async fn diagnose(
    State(state): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: AdminBody,
) -> ApiResult<Response> {
    run(
        RestToolSpec {
            tool: "why_empty",
            fixed: None,
            mode: Mode::Read,
        },
        RestRequest {
            state,
            ds,
            principal,
            headers,
            body,
        },
    )
    .await
}

/// The JSON body of a tool error.
pub fn tool_error(e: &super::errors::ToolError) -> crate::http::ApiError {
    let mut b = json!({ "error": e.message, "code": e.code });
    // the details, such as the failed checks of `assert_facts` or the pattern and offset
    // of `secret-detected`, beside the message
    if let Some(Value::Object(d)) = &e.data {
        for (k, v) in d {
            if k != "error" && k != "code" {
                b[k] = v.clone();
            }
        }
    }
    if let Some(h) = &e.hint {
        b["hint"] = h.clone().into();
    }
    if let Some(x) = e.budget {
        b["budget"] = x.into();
    }
    err_body(
        StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        b,
    )
}

/// Run `tool` with the body's arguments and `{ds}`.
async fn run(spec: RestToolSpec, req: RestRequest) -> ApiResult<Response> {
    let RestToolSpec { tool, fixed, mode } = spec;
    let RestRequest {
        state: st,
        ds,
        principal: p,
        headers,
        body: AdminBody(body),
    } = req;
    // the branch the request names, which may be `main`
    let chosen = crate::http::branches::current();
    let other = chosen.as_deref().filter(|b| *b != sparkles::branch::MAIN);
    if other.is_some() && tool != "recall" {
        return Err(err_code(
            StatusCode::BAD_REQUEST,
            "invalid-branch",
            "this route reads the main branch only",
        ));
    }
    let mut args: Map<String, Value> = if body.iter().all(u8::is_ascii_whitespace) {
        Map::new()
    } else {
        match serde_json::from_slice(&body) {
            Ok(Value::Object(m)) => m,
            Ok(_) => {
                return Err(err_code(
                    StatusCode::BAD_REQUEST,
                    "bad-argument",
                    "the body must be a JSON object",
                ));
            }
            Err(e) => {
                return Err(err_code(
                    StatusCode::BAD_REQUEST,
                    "bad-argument",
                    format!("the body is not JSON: {e}"),
                ));
            }
        }
    };
    if args.contains_key("dataset") {
        return Err(err_code(
            StatusCode::BAD_REQUEST,
            "bad-argument",
            "the path names the dataset; leave dataset out of the body",
        ));
    }
    if let Some(b) = &chosen
        && args
            .get("branch")
            .is_some_and(|x| x.as_str().map(str::trim) != Some(b.as_str()))
    {
        return Err(err_code(
            StatusCode::BAD_REQUEST,
            "bad-argument",
            "the request and its body name different branches",
        ));
    }
    if let Some((k, v)) = fixed {
        if args.get(k).is_some_and(|x| x != v) {
            return Err(err_code(
                StatusCode::BAD_REQUEST,
                "bad-argument",
                format!("{k} is always {v} here"),
            ));
        }
        args.insert(k.into(), v.into());
    }
    args.insert("dataset".into(), ds.into());
    // The authorization layer puts the principal on the chosen branch, and an open server
    // has no such layer.
    let p = match other {
        Some(b) => p.on_branch(Some(b)),
        None => p,
    };
    let request_id = headers
        .get(&crate::obs::X_REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut call = Call {
        arrived: Instant::now(),
        cancel: Arc::new(AtomicBool::new(false)),
        request_id,
        principal: p,
        headers: Some(headers),
        held: None,
        grant: crate::server_memory::current_grant(),

        preparation: None,
        stored_writes: None,
    };
    let (server, serving) = McpServer::new(st.clone(), config(&st, mode)).recording_source();
    let out = if mode == Mode::Internal {
        let name = tool.to_string();
        let request_id = call.request_id.clone();
        tokio::task::spawn_blocking(move || server.run_now(&name, args, &mut call))
            .await
            .map_err(|e| {
                tracing::error!(target: "sparkles::mcp::rest", request_id, "{tool} panicked: {e}");
                err_code(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "internal error",
                )
            })
            .map(Ok)?
    } else {
        server.call(tool, args, call).await
    };
    let mut response = match out {
        Err(_) => {
            return Err(err_code(
                StatusCode::NOT_FOUND,
                "unknown-tool",
                format!("{tool} is not available"),
            ));
        }
        Ok(Err(e)) => return Err(tool_error(&e)),
        Ok(Ok(Outcome::Structured(v))) => axum::Json(v).into_response(),
        Ok(Ok(Outcome::Text(t))) => {
            ([(header::CONTENT_TYPE, "application/json")], t).into_response()
        }
        Ok(Ok(Outcome::Retained(p))) => (
            [(header::CONTENT_TYPE, "application/json")],
            p.as_str().to_string(),
        )
            .into_response(),
    };
    // Only a success names the store it read, so a refusal discloses no branch.
    if tool == "recall"
        && let Some(source) = serving.get()
    {
        source.attach(&mut response);
    }
    Ok(response)
}
