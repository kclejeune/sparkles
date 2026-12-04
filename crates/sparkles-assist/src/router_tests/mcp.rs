//! Router test harness for `sparkles-assist` MCP + Ingest + Ask recall-claims tests.

use super::*;
use crate::auth::Peer;
use crate::mcp::http::{HttpConf, ServeArgs};
use axum::extract::ConnectInfo;
use axum::http::HeaderMap;
use clap::Parser;
use serde_json::json;

mod ingest;
#[cfg(feature = "auth")]
mod recall_claims;

#[derive(Parser)]
struct Flags {
    #[command(flatten)]
    mcp: ServeArgs,
}

fn conf(st: &AppState, flags: &[&str]) -> Arc<HttpConf> {
    let args = ["serve", "--mcp"].into_iter().chain(flags.iter().copied());
    Arc::new(Flags::parse_from(args).mcp.conf(st).unwrap().unwrap())
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Reply {
    /// The JSON-RPC message of a JSON body, or the last one of an SSE stream.
    fn rpc(&self) -> J {
        if self.content_type().starts_with("text/event-stream") {
            let last = self
                .body
                .lines()
                .filter_map(|l| l.strip_prefix("data: "))
                .rfind(|d| d.starts_with('{'))
                .unwrap_or_else(|| panic!("no message in {}", self.body));
            return serde_json::from_str(last).unwrap();
        }
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }
    fn content_type(&self) -> String {
        self.header("content-type")
    }
    fn header(&self, name: &str) -> String {
        self.headers
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default()
    }
}

async fn http(app: &Router, method: &str, headers: &[(&str, &str)], body: &str) -> Reply {
    let mut req = Request::builder()
        .method(method)
        .uri("/$/mcp")
        .extension(ConnectInfo(Peer::Tcp("127.0.0.2:1".parse().unwrap())));
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    Reply {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

const ACCEPT: (&str, &str) = ("accept", "application/json, text/event-stream");
const JSON_CT: (&str, &str) = ("content-type", "application/json");

/// `_meta` of a modern request.
fn m() -> J {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

/// A modern request with the headers the transport requires, plus `extra`.
async fn modern(app: &Router, method: &str, mut params: J, extra: &[(&str, &str)]) -> Reply {
    if params.get("_meta").is_none() {
        params["_meta"] = m();
    }
    let name = params
        .get("name")
        .or_else(|| params.get("uri"))
        .or_else(|| params.get("taskId"))
        .and_then(J::as_str)
        .map(str::to_string);
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let mut headers = vec![
        ACCEPT,
        JSON_CT,
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-method", method),
    ];
    if let Some(n) = &name {
        headers.push(("mcp-name", n.as_str()));
    }
    headers.extend_from_slice(extra);
    http(app, "POST", &headers, &body.to_string()).await
}

/// A modern `tools/call`; returns `result`.
async fn tool(app: &Router, name: &str, args: J, extra: &[(&str, &str)]) -> J {
    let r = modern(
        app,
        "tools/call",
        json!({"name": name, "arguments": args}),
        extra,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let rpc = r.rpc();
    assert!(rpc.get("error").is_none(), "{rpc}");
    rpc["result"].clone()
}

/// The error code of a failed tool call.
#[allow(dead_code)]
fn tool_error(result: &J) -> String {
    assert_eq!(result["isError"], true, "{result}");
    result["_meta"]["io.github.kclejeune.sparkles/error"]["code"]
        .as_str()
        .unwrap()
        .to_string()
}
