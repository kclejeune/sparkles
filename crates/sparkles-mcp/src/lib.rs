//! MCP server (`/$/mcp`, `sparkles mcp`), document ingestion (`/$/ingest`), GraphRAG
//! community summarization (`/$/graphrag`), natural-language Ask (`/{ds}/ask`),
//! query explanations (`/{ds}/sparql/explain`), and agent memory import (`sparkles memory`).

pub mod ask;
pub mod explain;
pub mod graphrag;
pub mod ingest;
pub mod mcp;
#[cfg(feature = "memory")]
pub mod memory_cmd;

#[cfg(feature = "fmt")]
pub use sparkles_lsp::fmt;
pub use sparkles_openapi as openapi;
#[cfg(feature = "auth")]
pub use sparkles_runtime::remote;
pub use sparkles_runtime::{
    THREAD_STACK, assist, assistant, audit, auth, evidence, models, obs, outbound,
    parse_duration_ms, ratelimit, rdfs, reasoning, resources, server_memory, settings, state,
    validation_common,
};

/// Re-exports `sparkles_runtime::http` while overriding `router` so intra-crate tests and
/// `memory_cmd --loc` get the core server router with all MCP/Ask/Explain/Ingest/GraphRAG
/// routes merged and hooks registered.
#[cfg(test)]
pub(crate) mod router_tests;

pub mod http {
    pub use sparkles_runtime::http::*;

    pub fn router(state: std::sync::Arc<crate::state::AppState>) -> axum::Router {
        crate::router(state)
    }

    #[cfg(all(test, feature = "auth"))]
    pub(crate) use crate::router_tests;
}

use axum::Router;
use sparkles_runtime::state::{AppState, McpHooks};
use std::sync::Arc;

/// All HTTP routes provided by `sparkles-mcp` (Ask, Explain, MCP REST/review/streamable-HTTP,
/// Ingest, Memory maintenance, and GraphRAG), together with whether `/$/mcp` was mounted.
pub fn routes(state: &Arc<AppState>) -> sparkles_runtime::http::ExtraRoutes {
    install_hooks(state);
    let app = Router::new()
        .merge(ask::http::routes())
        .merge(explain::http::routes())
        .merge(mcp::rest::routes())
        .merge(mcp::review_http::routes())
        .merge(ingest::http::routes())
        .merge(ingest::maintain::routes())
        .merge(graphrag::http::routes());
    match mcp::http::route(state) {
        Some(r) => sparkles_runtime::http::ExtraRoutes {
            router: app.route("/$/mcp", r),
            mcp_mounted: true,
        },
        None => sparkles_runtime::http::ExtraRoutes::new(app),
    }
}

/// Prometheus metrics contributed by `sparkles-mcp` (scratch-branch expiry, memory review
/// inbox, and GraphRAG).
fn render_metrics(st: &AppState, out: &mut String) {
    mcp::branches::metrics(out);
    mcp::memory::pending::metrics(st, out);
    graphrag::http::metrics(st, out);
}

/// Function-pointer hooks connecting `sparkles-runtime` observability, branch handlers,
/// and notifications to `sparkles-mcp`.
pub fn hooks() -> McpHooks {
    McpHooks {
        render_metrics: Some(render_metrics),
        memory_review_json: Some(mcp::memory::pending::series_json),
        on_branch_change: Some(mcp::memory::pending::touch),
        scratch_expiring: Some(mcp::branches::scratch_expiring_event),
    }
}

/// Install the `sparkles-mcp` hooks on a specific [`AppState`] instance.
pub fn install_hooks(state: &AppState) {
    state.install_mcp_hooks(hooks());
}

/// Build the core runtime router with all `sparkles-mcp` routes merged (and hooks installed
/// on `state`).
pub fn router(state: Arc<AppState>) -> Router {
    install_hooks(&state);
    let extra = routes(&state);
    sparkles_runtime::http::router_with_extra(state, extra)
}

#[cfg(test)]
mod integration_hook_tests {
    use crate::state::{AppState, DbType};
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::StatusCode;
    use serde_json::{Value, json};
    use std::sync::Arc;
    use std::time::Duration;
    use tower::ServiceExt;

    /// The `ingest` kind holds the settings members of `ingest.json`, and the profiles in
    /// the same file stay as they are.
    #[tokio::test(flavor = "multi_thread")]
    async fn ingest_settings_share_their_file_with_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("settings.json");
        std::fs::write(
            &f,
            json!({"defaults": {"ingest": {"confirmTokens": 1000}}}).to_string(),
        )
        .unwrap();
        let mut st = AppState::new(
            &dir.path().join("data"),
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        )
        .unwrap();
        crate::settings::server::start(&mut st, Some(&f), &Default::default()).unwrap();
        let st = Arc::new(st);
        st.create("slurp", DbType::Persistent).unwrap();
        let app = crate::router(st.clone());
        let send = |method: &str, uri: &str, body: Option<Value>| {
            let app = app.clone();
            let mut b = Request::builder().method(method).uri(uri);
            let req = match body {
                Some(v) => {
                    b = b.header("content-type", "application/json");
                    b.body(Body::from(v.to_string())).unwrap()
                }
                None => b.body(Body::empty()).unwrap(),
            };
            async move {
                let resp = app.oneshot(req).await.unwrap();
                let status = resp.status();
                let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
                    .await
                    .unwrap();
                let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                (status, v)
            }
        };
        let (s, _) = send(
            "PUT",
            "/$/ingest/slurp/profiles/notes",
            Some(json!({"language": "en"})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (s, v) = send(
            "PUT",
            "/$/ingest/slurp/settings",
            Some(json!({"keepText": false})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(
            v,
            json!({"dataset": "slurp", "keepText": false, "confirmTokens": 1000})
        );
        let ds = st.get("slurp").unwrap();
        let file: Value = serde_json::from_slice(
            &std::fs::read(ds.store.root().unwrap().join("ingest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            file,
            json!({"format": 1, "keepText": false, "profiles": {"notes": {"language": "en"}}})
        );
        let (_, v) = send("GET", "/$/settings/slurp/ingest", None).await;
        assert_eq!(v["runtime"], json!({"keepText": false}));
        assert_eq!(v["sources"]["confirmTokens"], "declared");
        let s = crate::mcp::memory::ingest::ingest_settings(&st, &ds);
        assert!(!s.keep_text);
        assert_eq!(s.confirm_tokens, Some(1000));
        assert!(s.profiles.contains_key("notes"));
        let (_, v) = send(
            "PUT",
            "/$/ingest/slurp/settings",
            Some(json!({"confirmTokens": 5, "keepText": null})),
        )
        .await;
        assert_eq!(
            v,
            json!({"dataset": "slurp", "keepText": true, "confirmTokens": 5})
        );
        let (s, _) = send("DELETE", "/$/settings/slurp/ingest", None).await;
        assert_eq!(s, StatusCode::OK);
        let file: Value = serde_json::from_slice(
            &std::fs::read(ds.store.root().unwrap().join("ingest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            file,
            json!({"format": 1, "profiles": {"notes": {"language": "en"}}})
        );
    }

    /// Item 435: `memory.review.pending` names the scratch branches that expire within the
    /// dataset's `notifyBefore` and hold commits of their own, as a condition apart from the
    /// review branches, on a server that expires scratch branches.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn expiring_scratch_branches_with_commits_notify() {
        use chrono::{TimeDelta, Utc};
        use clap::Parser;
        use sparkles_runtime::notify::{Raised, events};

        #[derive(Parser)]
        struct Flags {
            #[command(flatten)]
            mcp: crate::mcp::http::ServeArgs,
        }
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::new(
            &dir.path().join("data"),
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        )
        .unwrap();
        st.outbound.allow_private = true;
        crate::settings::server::start(&mut st, None, &Default::default()).unwrap();
        let args = ["serve", "--mcp", "--mcp-allow-update"];
        let conf = Arc::new(Flags::parse_from(args).mcp.conf(&st).unwrap().unwrap());
        crate::mcp::http::set_conf(&st, Some(conf)).unwrap();
        let st = Arc::new(st);
        st.set_phase(crate::obs::Phase::Ready);
        let app = crate::router(st.clone());
        let enable_req = Request::builder()
            .method("PATCH")
            .uri("/$/server/settings/notifications")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "enabled": true,
                    "channels": {"hook": {"type": "webhook", "url": "http://127.0.0.1:1/hook"}},
                    "routes": {"memory.review.pending": ["hook"]},
                })
                .to_string(),
            ))
            .unwrap();
        let enable_resp = app.clone().oneshot(enable_req).await.unwrap();
        assert_eq!(enable_resp.status(), StatusCode::OK);
        let ds = st.attach("org", DbType::Mem, None).unwrap();
        let mark = |name: &str, keep| {
            ds.dataset.create_branch(name, &Default::default()).unwrap();
            ds.store
                .set_branch_scratch(
                    name,
                    Some(sparkles::branch::Scratch {
                        creator: "user:agent-7".into(),
                        keep,
                        shared_with: Vec::new(),
                        review_queue: None,
                    }),
                )
                .unwrap();
        };
        mark("idle", false);
        mark("busy", false);
        mark("kept", true);
        for b in ["busy", "kept"] {
            ds.dataset
                .branch(b)
                .unwrap()
                .update("INSERT DATA { <urn:a> <urn:p> 1 }")
                .unwrap();
        }
        let now = Utc::now();
        assert_eq!(events::scratch_expiring(&st, "org", now), None);
        let req = Request::builder()
            .method("PATCH")
            .uri("/$/settings/org/memory")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"scratchBranches": {"ttl": "10h", "notifyBefore": "2h"}}).to_string(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(events::scratch_expiring(&st, "org", now), None);
        let t = now + TimeDelta::hours(9);
        assert_eq!(
            events::scratch_expiring(&st, "org", t),
            Some(Raised::Queued(vec!["hook".into()]))
        );
        assert_eq!(
            events::scratch_expiring(&st, "org", t + TimeDelta::minutes(10)),
            Some(Raised::Suppressed)
        );
        ds.dataset.delete_branch("busy", true).unwrap();
        assert_eq!(events::scratch_expiring(&st, "org", t), None);
    }

    #[tokio::test]
    async fn read_only_server_refuses_ingest_settings_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::new(
            &dir.path().join("data"),
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        )
        .unwrap();
        st.read_only = true;
        crate::settings::server::start(&mut st, None, &Default::default()).unwrap();
        let st = Arc::new(st);
        st.create("org", DbType::Persistent).unwrap();
        let app = crate::router(st);
        let req = Request::builder()
            .method("PUT")
            .uri("/$/ingest/org/settings")
            .header("content-type", "application/json")
            .body(Body::from(json!({"keepText": false}).to_string()))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["error"], "server is read-only", "{v}");
    }

    #[tokio::test]
    async fn mcp_hooks_and_slots_are_instance_bound_typed_and_immutable_after_bind() {
        let core_only = Arc::new(AppState::standalone(
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        ));
        let mcp_state = Arc::new(AppState::standalone(
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        ));

        // Partial/empty hook install on mcp_state must not prevent full installation later,
        // and installing hooks on mcp_state must not bleed into core_only.
        mcp_state.install_mcp_hooks(crate::state::McpHooks::default());
        assert!(mcp_state.mcp_hooks().render_metrics.is_none());
        let _app = crate::router(mcp_state.clone());
        assert!(mcp_state.mcp_hooks().render_metrics.is_some());
        assert!(mcp_state.mcp_hooks().on_branch_change.is_some());
        assert!(core_only.mcp_hooks().render_metrics.is_none());
        assert!(core_only.mcp_hooks().on_branch_change.is_none());

        // Building the router sealed mcp_state's MCP config slot against later set_conf.
        let dummy_conf = Arc::new(crate::mcp::http::HttpConf {
            cfg: crate::mcp::McpConfig::default(),
            max_sessions: 0,
            shutdown: tokio_util::sync::CancellationToken::new(),
            require_auth: false,
        });
        assert!(
            crate::mcp::http::set_conf(&mcp_state, Some(dummy_conf.clone())).is_err(),
            "set_conf must refuse replacement once a router has sealed the slot"
        );

        // Once set_conf binds a configuration on a fresh state, a second set_conf is refused,
        // and `routes(&bound_state)` reports `mcp_mounted == true` while `ExtraRoutes::default()`
        // keeps `mcp_mounted == false`.
        let bound_state = Arc::new(AppState::standalone(
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        ));
        crate::mcp::http::set_conf(&bound_state, Some(dummy_conf.clone())).unwrap();
        assert!(crate::mcp::http::set_conf(&bound_state, Some(dummy_conf)).is_err());
        assert!(crate::routes(&bound_state).mcp_mounted);
        assert!(!sparkles_runtime::http::ExtraRoutes::default().mcp_mounted);

        // An unrelated extension type stored on AppState cannot collide with or panic ingest::runtime.
        core_only
            .set_extension_once(Arc::new(42u32))
            .expect("first u32 extension installs");
        let rt = crate::ingest::runtime(&core_only);
        assert!(rt.list("ds").is_empty());

        // Binding an unrelated concrete type into mcp_slot is never treated as a mounted
        // HttpConf by mcp::http::conf or by crate::routes.
        let wrong_mcp = Arc::new(AppState::standalone(
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        ));
        wrong_mcp.bind_mcp_conf(Some(Arc::new(99u64))).unwrap();
        assert!(crate::mcp::http::conf(&wrong_mcp).is_none());
        assert!(!crate::routes(&wrong_mcp).mcp_mounted);
    }
}
