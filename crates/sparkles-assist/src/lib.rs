//! AI and assistant subsystems for Sparkles: document ingestion (`/$/ingest`,
//! `sparkles ingest`), natural-language Ask (`/{ds}/ask`, `sparkles ask`), query plan
//! explanations (`/{ds}/sparql/explain`), and unified GraphRAG community summarization
//! (`/$/graphrag`, `sparkles graphrag`).

pub mod ask;
pub mod explain;
pub mod graphrag;
pub mod ingest;

pub use sparkles_mcp::mcp;
#[cfg(feature = "memory")]
pub use sparkles_mcp::memory_cmd;
#[cfg(feature = "auth")]
pub use sparkles_runtime::remote;
pub use sparkles_runtime::{
    THREAD_STACK, assist, assistant, audit, auth, evidence, models, obs, outbound,
    parse_duration_ms, ratelimit, rdfs, reasoning, resources, server_memory, settings, state,
    validation_common,
};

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
use sparkles_mcp::AssistHooks;
use sparkles_runtime::state::{AppState, AppStateBuilder, McpHooks};
use std::sync::Arc;

/// All HTTP routes provided by `sparkles-assist` (Ask, Explain, Ingest, Memory
/// maintenance, and GraphRAG).
pub fn routes(state: &Arc<AppState>) -> sparkles_runtime::http::ExtraRoutes {
    install_hooks(state);
    let app = Router::new()
        .merge(ask::http::routes())
        .merge(explain::http::routes())
        .merge(ingest::http::routes())
        .merge(ingest::maintain::routes())
        .merge(graphrag::http::routes());
    sparkles_runtime::http::ExtraRoutes::new(app)
}

/// Combined Prometheus metrics contributed by `sparkles-mcp` and `sparkles-assist`
/// (scratch-branch expiry, memory review inbox, and GraphRAG).
pub fn render_metrics(st: &AppState, out: &mut String) {
    sparkles_mcp::render_metrics(st, out);
    graphrag::http::metrics(st, out);
}

fn on_dataset_delete(st: &AppState, name: &str, identity: Option<uuid::Uuid>) {
    graphrag::runtime(st).forget(name, identity);
}

fn on_dataset_rename(st: &AppState, from: &str, dataset_id: uuid::Uuid) {
    graphrag::runtime(st).rename(from, dataset_id);
}

fn on_reserve_restore(st: &AppState, name: &str) {
    graphrag::runtime(st).cancel_private_checks(name);
}

fn on_restore_cancel(st: &AppState, name: &str) {
    graphrag::runtime(st).cancel_auto_refresh(st, name);
}

fn on_restore_detach(st: &AppState, name: &str) {
    graphrag::runtime(st).detach_circuit(name);
}

/// Complete [`McpHooks`] table combining `sparkles-mcp` and `sparkles-assist` callbacks
/// (metrics, memory review inbox, branch notifications, GraphRAG inbox/lifecycle), ready
/// for explicit injection via [`AppStateBuilder::with_mcp_hooks`].
pub fn mcp_hooks() -> McpHooks {
    sparkles_mcp::hooks().merge(McpHooks {
        render_metrics: Some(render_metrics),
        graphrag_inbox_member: Some(graphrag::http::inbox_member),
        on_dataset_delete: Some(on_dataset_delete),
        on_dataset_rename: Some(on_dataset_rename),
        on_reserve_restore: Some(on_reserve_restore),
        on_restore_cancel: Some(on_restore_cancel),
        on_restore_detach: Some(on_restore_detach),
        ..Default::default()
    })
}

/// [`AssistHooks`] table wiring `sparkles-mcp` tool dispatch and local CLI routers to
/// `sparkles-assist` (`ask`, `explain_query` notes, `community_reports`, `memory_brief`,
/// `recall` communities, and assist HTTP routes).
pub fn assist_hooks() -> AssistHooks {
    AssistHooks {
        ask: Some(ask::mcp_tool::run_ask_tool),
        explain_notes: Some(explain::mcp_tool::explain_notes),
        community_reports: Some(graphrag::communities::run_community_reports),
        brief_reports: Some(graphrag::communities::brief_reports),
        seed_communities: Some(graphrag::communities::seed_communities),
        extra_routes: Some(routes),
    }
}

/// Configure an [`AppStateBuilder`] with all `sparkles-mcp` and `sparkles-assist` hooks
/// explicitly injected at construction time (A9).
pub fn configure_builder(builder: AppStateBuilder) -> AppStateBuilder {
    builder
        .with_mcp_hooks(mcp_hooks())
        .with_extension(Arc::new(assist_hooks()))
}

/// Install both `sparkles-mcp` and `sparkles-assist` hooks on a specific [`AppState`]
/// instance. Prefer injecting hooks at construction time via [`configure_builder`].
pub fn install_hooks(state: &AppState) {
    state.install_mcp_hooks(mcp_hooks());
    sparkles_mcp::install_assist_hooks(state, assist_hooks());
}

/// Build the core runtime router with all `sparkles-mcp` and `sparkles-assist` routes
/// merged (and hooks installed on `state`).
pub fn router(state: Arc<AppState>) -> Router {
    install_hooks(&state);
    let extra = sparkles_mcp::routes(&state).merge(routes(&state));
    sparkles_runtime::http::router_with_extra(state, extra)
}

#[cfg(test)]
mod integration_hook_tests {
    use crate::state::{AppState, AppStateBuilder, DbType};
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
        let mut st = crate::configure_builder(AppStateBuilder::new(
            &dir.path().join("data"),
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        ))
        .build()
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

    #[tokio::test]
    async fn read_only_server_refuses_ingest_settings_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = crate::configure_builder(AppStateBuilder::new(
            &dir.path().join("data"),
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        ))
        .build()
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
    async fn assist_extensions_are_typed_and_isolated_per_instance() {
        let core_only = Arc::new(AppState::standalone(
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        ));
        // An unrelated extension type stored on AppState cannot collide with or panic ingest::runtime.
        core_only
            .set_extension_once(Arc::new(42u32))
            .expect("first u32 extension installs");
        let rt = crate::ingest::runtime(&core_only);
        assert!(rt.list("ds").is_empty());
        // GraphRAG runtime extension also isolates cleanly from unrelated extensions.
        let gr = crate::graphrag::runtime(&core_only);
        assert!(gr.figures(&core_only).is_empty());
    }
}
