//! AI and assistant subsystems for Sparkles: document ingestion (`/$/ingest`,
//! `sparkles ingest`), natural-language Ask (`/api/v1/datasets/{ds}/ai/asks`, `sparkles ask`), query plan
//! explanations (`/api/v1/datasets/{ds}/ai/query-explanations`), and unified GraphRAG community summarization
//! (`/$/graphrag`, `sparkles graphrag`).

// The proof that a request extension holding the server's state is `Send` descends through
// a store's snapshot into its cached counts, past the default limit of 128.
#![recursion_limit = "256"]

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
    pub use sparkles_http::*;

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
pub fn routes(state: &Arc<AppState>) -> sparkles_http::ExtraRoutes {
    install_hooks(state);
    let app = Router::new()
        .merge(ask::http::routes())
        .merge(explain::http::routes())
        .merge(ingest::http::routes())
        .merge(ingest::maintain::routes())
        .merge(graphrag::http::routes());
    sparkles_http::ExtraRoutes::new(app)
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

fn on_drain(st: &AppState) {
    ingest::runtime(st).stop();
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
        on_drain: Some(on_drain),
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

/// Compose `sparkles-assist`'s [`McpHooks`] onto `existing`: fills every unset slot and
/// upgrades an MCP-only `render_metrics` handler to the combined MCP+GraphRAG renderer,
/// while preserving any custom non-default handlers already configured.
fn compose_mcp_hooks(existing: McpHooks) -> Option<McpHooks> {
    let defaults = mcp_hooks();
    let needs_metrics_upgrade = existing.render_metrics.is_some_and(|f| {
        std::ptr::fn_addr_eq(
            f,
            sparkles_mcp::render_metrics as fn(&AppState, &mut String),
        )
    });
    if !needs_metrics_upgrade && !existing.has_missing_from(&defaults) {
        return None;
    }
    let mut next = existing.fill_missing(defaults);
    if needs_metrics_upgrade {
        next.render_metrics = Some(render_metrics);
    }
    Some(next)
}

/// Configure an [`AppStateBuilder`] with all `sparkles-mcp` and `sparkles-assist` hooks
/// explicitly injected at construction time (A9), preserving any pre-set intentional
/// overrides already staged on `builder`.
pub fn configure_builder(builder: AppStateBuilder) -> AppStateBuilder {
    let builder = builder.map_mcp_hooks(|existing| compose_mcp_hooks(existing).unwrap_or(existing));
    sparkles_mcp::assist_hooks::with_assist_hooks_defaults(builder, assist_hooks())
}

/// Install both `sparkles-mcp` and `sparkles-assist` hooks on a specific [`AppState`]
/// instance without clobbering pre-set custom overrides (and upgrading MCP-only
/// `render_metrics` to the combined MCP+GraphRAG renderer). Prefer injecting hooks at
/// construction time via [`configure_builder`].
pub fn install_hooks(state: &AppState) {
    state.update_mcp_hooks(compose_mcp_hooks);
    sparkles_mcp::install_assist_hooks(state, assist_hooks());
}

/// Build the core runtime router with all `sparkles-mcp` and `sparkles-assist` routes
/// merged (and hooks installed on `state`).
pub fn router(state: Arc<AppState>) -> Router {
    install_hooks(&state);
    let extra = sparkles_mcp::routes(&state).merge(routes(&state));
    sparkles_http::router_with_extra(state, extra)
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
            "/api/v1/datasets/slurp/ai/ingestions/profiles/notes",
            Some(json!({"language": "en"})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (s, v) = send(
            "PATCH",
            "/api/v1/datasets/slurp/settings/ingest",
            Some(json!({"keepText": false})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(
            v["effective"],
            json!({"keepText": false, "confirmTokens": 1000})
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
        let (_, v) = send("GET", "/api/v1/datasets/slurp/settings/ingest", None).await;
        assert_eq!(v["runtime"], json!({"keepText": false}));
        assert_eq!(v["sources"]["confirmTokens"], "declared");
        let s = crate::mcp::memory::ingest::ingest_settings(&st, &ds);
        assert!(!s.keep_text);
        assert_eq!(s.confirm_tokens, Some(1000));
        assert!(s.profiles.contains_key("notes"));
        let (_, v) = send(
            "PATCH",
            "/api/v1/datasets/slurp/settings/ingest",
            Some(json!({"confirmTokens": 5, "keepText": null})),
        )
        .await;
        assert_eq!(
            v["effective"],
            json!({"keepText": true, "confirmTokens": 5})
        );
        let (s, _) = send("DELETE", "/api/v1/datasets/slurp/settings/ingest", None).await;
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
            .uri("/api/v1/datasets/org/settings/ingest")
            .header("content-type", "application/json")
            .body(Body::from(json!({"keepText": false}).to_string()))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["code"], "server-read-only", "{v}");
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

    /// Regression (P2 #3): an MCP-only instance and a fully configured Assist sibling in
    /// the same process keep independent tool advertisement (`tools/list`, dataset `ask`
    /// capability), and `explain_query` with `notes: true` refuses before query execution
    /// on the MCP-only instance while succeeding on the Assist sibling (and core
    /// `explain_query` without `notes` works on both).
    #[tokio::test(flavor = "multi_thread")]
    async fn mcp_only_and_assist_siblings_isolate_tools_capabilities_and_explain_notes() {
        use crate::auth::Principal;
        use crate::mcp::{Call, McpConfig, McpServer, Outcome};
        use crate::models::{Models, ModelsConfig};
        use std::time::Instant;

        let pair = json!({ "provider": "p", "model": "m" });
        let model_cfg = json!({
            "providers": {
                "p": {
                    "kind": "openai",
                    "endpoint": "http://127.0.0.1:9",
                    "allowedModels": ["m"]
                }
            },
            "roles": { "draft": [pair] }
        });
        let attach_dataset_with_ask = |st: &mut AppState| {
            st.models = arc_swap::ArcSwapOption::from_pointee(Models::new(
                ModelsConfig::parse(&model_cfg.to_string()).unwrap(),
                Default::default(),
                Default::default(),
            ));
            let st = Arc::new(std::mem::replace(
                st,
                AppState::standalone(Default::default(), Duration::from_secs(1)),
            ));
            let ds = st.attach("org", DbType::Mem, None).unwrap();
            ds.store
                .load(&[sparkles::io::Source::from_bytes(
                    b"<http://example.org/a> <http://example.org/p> \"1\" .\n".to_vec(),
                    sparkles::io::RdfFormat::NTriples,
                    None,
                )])
                .unwrap();
            st
        };

        let mut mcp_only_st =
            AppStateBuilder::standalone(Default::default(), Duration::from_secs(30))
                .with_mcp_hooks(sparkles_mcp::hooks())
                .build_standalone();
        let mcp_only_st = attach_dataset_with_ask(&mut mcp_only_st);

        let mut assist_st = crate::configure_builder(AppStateBuilder::standalone(
            Default::default(),
            Duration::from_secs(30),
        ))
        .build_standalone();
        let assist_st = attach_dataset_with_ask(&mut assist_st);

        // Enable assistant settings on both datasets so the only difference is AssistHooks.
        for st in [&mcp_only_st, &assist_st] {
            let app = if Arc::ptr_eq(st, &assist_st) {
                crate::router(st.clone())
            } else {
                sparkles_mcp::router(st.clone())
            };
            let req = Request::builder()
                .method("PATCH")
                .uri("/api/v1/datasets/org/settings/assistant")
                .header("content-type", "application/json")
                .body(Body::from(json!({"enabled": true}).to_string()))
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
        }

        let mcp_srv = McpServer::new(mcp_only_st.clone(), McpConfig::default());
        let assist_srv = McpServer::new(assist_st.clone(), McpConfig::default());
        let principal = Principal::local();

        // 1. `tools/list` (`tools_for`) agrees with installed AssistHooks on each sibling.
        let mcp_names: Vec<&str> = mcp_srv
            .tools_for(&principal)
            .iter()
            .map(|t| t.name)
            .collect();
        let assist_names: Vec<&str> = assist_srv
            .tools_for(&principal)
            .iter()
            .map(|t| t.name)
            .collect();
        assert!(!mcp_names.contains(&"ask"));
        assert!(!mcp_names.contains(&"community_reports"));
        assert!(assist_names.contains(&"ask"));
        assert!(assist_names.contains(&"community_reports"));

        let new_call = || Call {
            arrived: Instant::now(),
            cancel: Default::default(),
            request_id: "t".into(),
            principal: Principal::local(),
            headers: None,
            held: None,
            grant: None,
            preparation: None,
            stored_writes: None,
        };

        // 2. `list_datasets` `ask` capability flag agrees with installed AssistHooks.
        let mcp_ds = match mcp_srv
            .run_now("list_datasets", serde_json::Map::new(), &mut new_call())
            .unwrap()
        {
            Outcome::Structured(v) => v,
            _ => panic!("expected structured list_datasets"),
        };
        let assist_ds = match assist_srv
            .run_now("list_datasets", serde_json::Map::new(), &mut new_call())
            .unwrap()
        {
            Outcome::Structured(v) => v,
            _ => panic!("expected structured list_datasets"),
        };
        assert!(mcp_ds["datasets"][0].get("ask").is_none(), "{mcp_ds}");
        assert_eq!(assist_ds["datasets"][0]["ask"], json!(true), "{assist_ds}");

        // 3. Core `explain_query` without `notes` works on MCP-only.
        let core_args = json!({"dataset": "org", "query": "SELECT * WHERE { ?s ?p ?o }"})
            .as_object()
            .unwrap()
            .clone();
        let core_out = mcp_srv
            .run_now("explain_query", core_args, &mut new_call())
            .unwrap();
        assert!(matches!(core_out, Outcome::Structured(v) if v.get("plan").is_some()));

        // 4. `explain_query` with `notes: true` checks for the hook BEFORE executing/parsing
        //    the query (unparseable SPARQL still returns 404 `no-assistant`, not parse error).
        let bad_notes_args = json!({
            "dataset": "org",
            "query": "NOT VALID SPARQL",
            "notes": true
        })
        .as_object()
        .unwrap()
        .clone();
        let err = match mcp_srv.run_now("explain_query", bad_notes_args, &mut new_call()) {
            Err(e) => e,
            Ok(_) => panic!("expected no-assistant error on MCP-only instance"),
        };
        assert_eq!(&*err.code, "no-assistant");
        assert_eq!(err.status, 404);

        // 5. On the Assist sibling, `explain_query` with `notes: true` succeeds.
        let notes_args = json!({
            "dataset": "org",
            "query": "SELECT * WHERE { ?s ?p ?o }",
            "notes": true
        })
        .as_object()
        .unwrap()
        .clone();
        let assist_out = assist_srv
            .run_now("explain_query", notes_args, &mut new_call())
            .unwrap();
        assert!(matches!(assist_out, Outcome::Structured(v) if v.get("notes").is_some()));
    }
}
