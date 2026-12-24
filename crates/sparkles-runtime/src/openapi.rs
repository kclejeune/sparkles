//! The OpenAPI 3.1 HTTP endpoint adapter (`/$/openapi.json`, `/$/openapi.yaml`),
//! delegating specification construction to [`sparkles_openapi`].

use crate::auth::{self, Need, ServerPerm};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::Value as J;
use sparkles_openapi::{DocumentInputs, NotifySpec, RouteNeed};
use std::sync::OnceLock;

pub use sparkles_openapi::{openapi_path, sorted, to_json, to_yaml};

/// The web UI's routes, which serve HTML and assets rather than the API.
pub const UI_ROUTES: &[&str] = &["/", "/ui", "/ui/", "/ui/{*path}"];

/// Map the server's authorization `Need` to `sparkles_openapi::RouteNeed` for a bare request.
fn need_of(route: &str, method: &Method) -> Option<RouteNeed> {
    let uri = "/x".parse().unwrap();
    auth::need(route, method, &uri, &HeaderMap::new()).map(|need| match need {
        Need::Public => RouteNeed::Public,
        Need::Caller => RouteNeed::Caller,
        Need::Authed => RouteNeed::Authed,
        Need::Interactive => RouteNeed::Interactive,
        Need::Dataset(l) => RouteNeed::Dataset(l.as_str()),
        Need::DatasetAndServer(l, p) => RouteNeed::DatasetAndServer(l.as_str(), p.as_str()),
        Need::Server(p) => RouteNeed::Server(p.as_str()),
    })
}

/// The whole document, with `version` as `info.version`.
pub fn build(version: &str) -> J {
    let setting_kinds: Vec<&'static str> = crate::settings::KINDS
        .iter()
        .chain(&crate::settings::SERVER_KINDS)
        .map(|kind| kind.name)
        .collect();
    sparkles_openapi::build(&DocumentInputs {
        version,
        setting_kinds: &setting_kinds,
        notify: NotifySpec {
            ntfy_sh: crate::notify::config::NTFY_SH,
            members: crate::notify::config::MEMBERS,
            watch_members: crate::notify::config::WATCH_MEMBERS,
            max_channels: crate::notify::config::MAX_CHANNELS,
            max_recipients: crate::notify::config::MAX_RECIPIENTS,
            max_tags: crate::notify::config::MAX_TAGS,
        },
        max_handoff_recipients: sparkles::branch::MAX_HANDOFF_RECIPIENTS,
        principal_id_pattern: sparkles::branch::PRINCIPAL_ID_PATTERN,
        default_server_admin: ServerPerm::ServerAdmin.as_str(),
        need_of,
    })
}

struct Served {
    json: String,
    yaml: String,
    json_etag: String,
    yaml_etag: String,
}

fn served() -> &'static Served {
    static S: OnceLock<Served> = OnceLock::new();
    S.get_or_init(|| {
        let doc = build(env!("CARGO_PKG_VERSION"));
        let json = to_json(&doc);
        let yaml = to_yaml(&doc);
        let tag = |s: &str| {
            use sha2::Digest;
            let h = sha2::Sha256::digest(s.as_bytes());
            let hex: String = h[..12].iter().map(|b| format!("{b:02x}")).collect();
            format!("\"{hex}\"")
        };
        Served {
            json_etag: tag(&json),
            yaml_etag: tag(&yaml),
            json,
            yaml,
        }
    })
}

fn respond(headers: &HeaderMap, body: &'static str, etag: &str, media: &'static str) -> Response {
    let matches = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .map(|t| t.trim().trim_start_matches("W/"))
                .any(|t| t == etag || t == "*")
        });
    let etag = HeaderValue::from_str(etag).expect("hex etag");
    let common = [
        (header::ETAG, etag),
        (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
    ];
    if matches {
        return (StatusCode::NOT_MODIFIED, common).into_response();
    }
    (
        common,
        [(header::CONTENT_TYPE, HeaderValue::from_static(media))],
        body,
    )
        .into_response()
}

/// `GET /$/openapi.json`
pub async fn serve_json(headers: HeaderMap) -> Response {
    let s = served();
    respond(&headers, &s.json, &s.json_etag, "application/json")
}

/// `GET /$/openapi.yaml`
pub async fn serve_yaml(headers: HeaderMap) -> Response {
    let s = served();
    respond(&headers, &s.yaml, &s.yaml_etag, "application/yaml")
}

/// The output of `sparkles openapi`.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum OutputFormat {
    Json,
    Yaml,
}
