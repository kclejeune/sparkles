//! MCP server (`/mcp`, `sparkles mcp`), MCP REST/review routes, tool adapters and wire
//! schemas, and agent memory import CLI (`sparkles memory`).

// The proof that a request extension holding the server's state is `Send` descends through
// a store's snapshot into the text index, past the default limit of 128.
#![recursion_limit = "256"]

pub mod assist_hooks;
pub mod mcp;
#[cfg(feature = "memory")]
pub mod memory_cmd;

pub use assist_hooks::{
    AssistHooks, CommunityReportSummary, SeedCommunities, assist_hooks, install_assist_hooks,
};
#[cfg(feature = "fmt")]
pub use sparkles_lsp::fmt;
pub use sparkles_openapi as openapi;
#[cfg(feature = "auth")]
pub use sparkles_runtime::remote;
pub use sparkles_runtime::{
    THREAD_STACK, assist, assistant, audit, auth, evidence, graphrag, models, obs, outbound,
    parse_duration_ms, ratelimit, rdfs, reasoning, resources, server_memory, settings, state,
    validation_common,
};

/// Re-exports `sparkles_http` while overriding `router` so intra-crate tests and
/// `memory_cmd --loc` get the core server router with all MCP routes (and any injected
/// `sparkles-assist` extra routes) merged and hooks registered.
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
use sparkles_runtime::state::{AppState, McpHooks};
use std::sync::Arc;

/// All HTTP routes provided by `sparkles-mcp` (MCP REST/review/streamable-HTTP), together
/// with whether `/mcp` was mounted.
pub fn routes(state: &Arc<AppState>) -> sparkles_http::ExtraRoutes {
    install_hooks(state);
    let app = Router::new()
        .merge(mcp::rest::routes())
        .merge(mcp::review_http::routes());
    match mcp::http::route(state) {
        Some(r) => sparkles_http::ExtraRoutes {
            router: app.route("/mcp", r),
            mcp_mounted: true,
        },
        None => sparkles_http::ExtraRoutes::new(app),
    }
}

/// Prometheus metrics contributed by `sparkles-mcp` (scratch-branch expiry and memory
/// review inbox).
pub fn render_metrics(st: &AppState, out: &mut String) {
    mcp::branches::metrics(out);
    mcp::memory::pending::metrics(st, out);
}

/// Function-pointer hooks connecting `sparkles-runtime` observability, branch handlers,
/// and notifications to `sparkles-mcp`.
pub fn hooks() -> McpHooks {
    McpHooks {
        render_metrics: Some(render_metrics),
        memory_review_json: Some(mcp::memory::pending::series_json),
        on_branch_change: Some(mcp::memory::pending::touch),
        scratch_expiring: Some(mcp::branches::scratch_expiring_event),
        ..Default::default()
    }
}

/// Populate any unset `sparkles-mcp` hook slots on a specific [`AppState`] instance without
/// overwriting handlers already installed (such as combined `sparkles-assist` renderers).
/// Prefer injecting hooks at construction time via
/// [`sparkles_runtime::state::AppStateBuilder::with_mcp_hooks`].
pub fn install_hooks(state: &AppState) {
    state.install_mcp_hooks_if_missing(hooks());
}

/// Build the core runtime router with all `sparkles-mcp` routes (and any extra routes
/// supplied via [`AssistHooks::extra_routes`]) merged.
pub fn router(state: Arc<AppState>) -> Router {
    let mut extra = routes(&state);
    if let Some(assist_routes) = assist_hooks(&state).extra_routes {
        extra = extra.merge(assist_routes(&state));
    }
    sparkles_http::router_with_extra(state, extra)
}

#[cfg(test)]
mod integration_hook_tests {
    use crate::state::{AppState, AppStateBuilder, DbType};
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::StatusCode;
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Duration;
    use tower::ServiceExt;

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
        let mut st = AppStateBuilder::new(
            &dir.path().join("data"),
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        )
        .with_mcp_hooks(crate::hooks())
        .build()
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
            .uri("/api/v1/server/settings/notifications")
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
            .uri("/api/v1/datasets/org/settings/memory")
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
        // a listing that fails, as it does for a caller whose thread holds a branch
        // transaction, leaves the condition raised
        ds.dataset
            .branch("kept")
            .unwrap()
            .transaction(|_| {
                assert!(ds.store.branches().is_err());
                assert_eq!(events::scratch_expiring(&st, "org", t), None);
                Ok(())
            })
            .unwrap();
        assert_eq!(
            events::scratch_expiring(&st, "org", t + TimeDelta::minutes(20)),
            Some(Raised::Suppressed)
        );
        ds.dataset.delete_branch("busy", true).unwrap();
        assert_eq!(events::scratch_expiring(&st, "org", t), None);
    }

    #[tokio::test]
    async fn mcp_hooks_and_slots_are_instance_bound_typed_and_immutable_after_bind() {
        let core_only = Arc::new(AppState::standalone(
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        ));
        let mcp_state = Arc::new(
            AppStateBuilder::standalone(
                sparkles::store::StoreOptions::default(),
                Duration::from_secs(30),
            )
            .with_mcp_hooks(crate::state::McpHooks::default())
            .build_standalone(),
        );

        // Empty hook injection on mcp_state must not prevent full installation later,
        // and installing hooks on mcp_state must not bleed into core_only.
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
        // and `routes(&bound_state)` reports `mcp_mounted == true`.
        let bound_state = Arc::new(AppState::standalone(
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
        ));
        crate::mcp::http::set_conf(&bound_state, Some(dummy_conf.clone())).unwrap();
        assert!(crate::mcp::http::set_conf(&bound_state, Some(dummy_conf)).is_err());
        assert!(crate::routes(&bound_state).mcp_mounted);

        // An unrelated extension type stored on AppState cannot collide with pending::registry.
        core_only
            .set_extension_once(Arc::new(42u32))
            .expect("first u32 extension installs");
        let reg = crate::mcp::memory::pending::registry(&core_only);
        assert!(reg.all().is_empty());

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
