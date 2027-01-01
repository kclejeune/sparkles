//! HTTP layer: SPARQL 1.1 Protocol, Graph Store Protocol, Fuseki `/$/` admin API.

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Extension, Multipart, Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use caller::CallerContext;
use oxrdfio::{RdfFormat, RdfSerializer};
use serde_json::{Value as J, json};
use sparkles::BudgetKind;
use sparkles::index::Perm;
use sparkles::io::Source;
use sparkles::sparql::results::{self, LimitedWriter, SolutionsFormat};
use sparkles::sparql::{QueryKind, QueryOptions};
use sparkles::store::{Chunk, ReplaceTarget};
use sparkles::{Error, id::Id};
use sparkles_runtime::auth::{Level, Principal, ServerPerm};
#[cfg(any(feature = "ontology", feature = "shacl"))]
use sparkles_runtime::obs::CancelOnDrop;
use sparkles_runtime::obs::{Op, RequestReport};
use sparkles_runtime::state::{AppState, Dataset, DbType, LoadTask, now, uptime_secs};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// Build identity supplied by the application mounting the server endpoint.
#[derive(Clone, Copy)]
pub struct BuildInfo {
    pub commit: &'static str,
    pub target: &'static str,
}

mod aggerrors;
pub mod algo;
pub mod branches;
mod budgets;
mod buffered;
pub use sparkles_runtime::http::caller;
mod changes;
mod commit_graph;
pub use sparkles_runtime::http::conditional;
#[cfg(feature = "bolt")]
pub mod bolt;
pub mod cursor;
#[cfg(feature = "cypher")]
mod cypher;
pub mod describe;
mod diff;
mod dry_run;
mod service_cache;
pub use dry_run::preview_json;
mod entailments;
mod explain;
#[cfg(feature = "fmt")]
mod format;
#[cfg(feature = "shacl")]
mod forms;
pub mod fuseki;
pub mod governance;
mod graph;
#[cfg(feature = "graphql")]
mod graphql;
mod hist;
pub mod history;
pub mod inline;
mod merge_requests;
pub use sparkles::jena_formats;
mod gsp_csv;
mod jsonld;
#[cfg(feature = "fmt")]
pub mod lint;
mod live;
mod mappings;
mod negotiation;
#[cfg(feature = "ontology")]
pub mod ontology;
#[cfg(not(feature = "ontology"))]
mod ontology {
    use super::*;

    fn not_built() -> ApiResult {
        Err(err(
            StatusCode::NOT_IMPLEMENTED,
            "built without the `ontology` feature",
        ))
    }

    pub(super) async fn summary() -> ApiResult {
        not_built()
    }

    pub(super) use self::summary as classify;
    pub(super) use self::summary as dl_query;
    pub(super) use self::summary as entities;
    pub(super) use self::summary as entity;
    pub(super) use self::summary as hierarchy;
    pub(super) use self::summary as guards;
    pub(super) use self::summary as individuals;
    pub(super) use self::summary as iri_policy;
    pub(super) use self::summary as kept_classification;
    pub(super) use self::summary as module;
    pub(super) use self::summary as parse;
    pub(super) use self::summary as remove_entity;
    pub(super) use self::summary as search;
    pub(super) use self::summary as term;
    pub(super) use self::summary as imports_catalog;
    pub(super) use self::summary as imports_fetch;
    pub(super) use self::summary as imports_get;
    pub(super) use self::summary as imports_patch;
    pub(super) use self::summary as patterns_apply;
    pub(super) use self::summary as patterns_preview;
    pub(super) use self::summary as coedit_presence_get;
    pub(super) use self::summary as coedit_presence_post;
    pub(super) use self::summary as coedit_presence_delete;
    pub(super) use self::summary as coedit_stream;
    pub(super) use self::summary as axioms;
    pub(super) use self::summary as check;
    pub(super) use self::summary as edit;
    pub(super) use self::summary as diff;
}
mod dashboards;
#[cfg(feature = "otlp")]
pub mod otel;
mod patch;
pub mod prefixes;
pub mod queries;
mod read_receipt;
mod temporal;
pub mod views;
pub use views::start as start_views;
pub mod schema;
pub use schema::constraints::ShapesRequest;
#[cfg(all(any(test, feature = "test-support"), feature = "auth"))]
#[doc(hidden)]
pub mod auth_test_support;
#[cfg(test)]
mod router_tests;
pub mod sd;
mod shared_service;
use shared_service::over;
pub use sparkles_runtime::http::self_service;
mod shex;
mod sparql_diff;
pub mod stream;
pub use stream::Abort as StreamAbort;

fn stream_timeouts(st: &AppState) -> stream::Timeouts {
    stream::Timeouts {
        idle: st.stream_idle_timeout,
        transfer: st.stream_transfer_timeout,
    }
}
#[cfg(any(feature = "shacl", feature = "shex"))]
mod quality;
#[cfg(feature = "cypher")]
mod query_body;
mod tabular;
mod timeline;
mod validation;
#[cfg(not(any(feature = "shacl", feature = "shex")))]
use self::validation as quality;
mod version;
pub mod warm;

pub use sparkles::reasoning::INFERRED_GRAPH;

type St = State<Arc<AppState>>;

use sparkles_runtime::http::body;
mod commits;
mod datasets;
mod errors;
mod gsp;
use sparkles_runtime::http::params;
mod reasoning;
mod running;
mod shacl;
mod sparql;
mod tasks;
mod text;

pub use body::{AdminBody, BodyBudget, QueryBody, UpdateBody, read_admin_body_capped};
#[cfg(test)]
use body::{SPOOL_AFTER, free_disk_bytes};
use body::{Spooled, read_body, spool, spool_after};

#[cfg(feature = "ontology")]
use commits::write_response_with_receipt_map;
use commits::{
    SPARKLES_COMMIT, conditional_write_response, get_commit, list_commits, receipt_wanted,
    with_commit, write_response,
};
pub use commits::{SPARKLES_DATASET_ID, commit_message_header, redact_commit_json, write_error};

pub use datasets::redact_dataset_info;
use datasets::{
    clear_cache, clone_dataset, compact, create_dataset, dataset_prefixes, delete_dataset,
    get_dataset, list_datasets, ping, rename_dataset, server_info, server_memory, stats,
};

pub use errors::{
    ApiError, ApiResult, ErrorJson, add_request_id, blocking, dataset, err, err_body, err_code,
    error_request_id, json_depth, kept_request, main_dataset, selected_dataset, unavailable_error,
};
use errors::{
    finalize_error_response, global_restoring_guard, restoring_guard, security_headers,
    syntax_error_body,
};

use gsp::{Target, gsp, gsp_on, upload, write_report};
pub(crate) use gsp::{lookup_param, tabular_lookup};

#[cfg(test)]
pub use params::query_options_for_test;
pub use params::{
    OutFormat, Params, SPARKLES_REASONING, WriteDeadline, aggregate_errors_param, author,
    body_write_options, cancel_on_drop, dataset_write_precondition, demand_view, negotiate,
    reasoning_mode, timeout_param, with_reasoning, with_timeout,
};
use params::{content_type, format_param, query_options, query_reasoning, truthy, update_timeout};

use reasoning::{
    reason, reason_auto_clear, reason_auto_set, reason_diagnostics, reason_query_clear,
    reason_query_get, reason_query_set, reason_status, unreason, with_inferences,
};

pub use shacl::MAX_FOCUS_NODES;
use shacl::{forms_check, forms_model, forms_save, shacl, skos_shapes};

pub use sparql::{QUICK, execute_update, io_profile, run_query, warm_up_query};
use sparql::{
    dataset_root, explain, params_wants_sparkles, query_endpoint, serialize_result, stream_end_log,
    update_endpoint,
};

pub use tasks::{algo_view_metrics, backup, redact_json_paths, redact_paths, task_start_check};
use tasks::{cancel_task, get_task, list_tasks};

use text::{text_create_option, text_disable, text_enable, text_rebuild, text_search, text_status};

/// Additional routes merged into the core runtime router during server assembly.
#[derive(Default)]
pub struct ExtraRoutes {
    pub router: Router<Arc<AppState>>,
    /// True only when this router composition mounts the `/mcp` endpoint.
    /// OAuth protected-resource discovery (`/.well-known/oauth-protected-resource*`)
    /// derives from this router-level flag rather than shared [`AppState`] so a
    /// core-only router sharing the same state never advertises an absent MCP route.
    pub mcp_mounted: bool,
}

impl ExtraRoutes {
    pub fn new(router: Router<Arc<AppState>>) -> Self {
        Self {
            router,
            mcp_mounted: false,
        }
    }

    pub fn merge(self, other: Self) -> Self {
        Self {
            router: self.router.merge(other.router),
            mcp_mounted: self.mcp_mounted || other.mcp_mounted,
        }
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    router_with_extra(state, ExtraRoutes::default())
}

pub fn router_with_extra(state: Arc<AppState>, extra: ExtraRoutes) -> Router {
    router_with_build(
        state,
        extra,
        BuildInfo {
            commit: "unknown",
            target: "unknown",
        },
    )
}

/// Mount the application build metadata only on the server information route.
pub fn router_with_build(state: Arc<AppState>, extra: ExtraRoutes, build: BuildInfo) -> Router {
    #[cfg(feature = "ontology")]
    ontology::warm_search(&state);
    // a router made again for the same state tells the same
    #[cfg(feature = "ontology")]
    let _ = state.watches.import_targets.set(ontology::import_targets);
    sparkles_runtime::obs::register_algo_view_metrics(algo_view_metrics);
    let mcp_mounted = extra.mcp_mounted;
    #[cfg_attr(not(feature = "fmt"), allow(unused_mut))]
    let mut exposed = vec![
        header::HeaderName::from_static(SPARKLES_COMMIT),
        header::HeaderName::from_static(SPARKLES_DATASET_ID),
        header::HeaderName::from_static(branches::SPARKLES_BRANCH),
        header::HeaderName::from_static(branches::SPARKLES_BRANCH_ID),
        sparkles_runtime::obs::X_REQUEST_ID.clone(),
        header::HeaderName::from_static(sparkles_runtime::reasoning::SPARKLES_INFERENCES),
        SPARKLES_REASONING,
        header::HeaderName::from_static(history::SPARKLES_AT),
        header::HeaderName::from_static(validation::SPARKLES_VALIDATION),
        header::HeaderName::from_static(dry_run::SPARKLES_DRY_RUN),
        header::HeaderName::from_static(dry_run::SPARKLES_DRY_RUN_OUTCOME),
        header::HeaderName::from_static("accept-post"),
        header::HeaderName::from_static(history::SPARKLES_HEAD),
        header::HeaderName::from_static("memento-datetime"),
        header::HeaderName::from_static("sparkles-diff-from"),
        header::HeaderName::from_static("sparkles-diff-to"),
        header::HeaderName::from_static("sparkles-diff-added"),
        header::HeaderName::from_static("sparkles-diff-removed"),
        header::HeaderName::from_static(changes::SPARKLES_CHANGES_NEXT),
        header::HeaderName::from_static(sparkles_runtime::replication::SPARKLES_REPLICATION),
        header::HeaderName::from_static(sparkles_runtime::replication::SPARKLES_REPLICATION_NEXT),
        header::HeaderName::from_static(sparkles_runtime::replication::SPARKLES_SETTINGS_TAG),
        header::HeaderName::from_static(queries::SPARKLES_QUERY_VERSION),
        header::HeaderName::from_static(queries::SPARKLES_QUERY_DIGEST),
        header::HeaderName::from_static(sparql::SPARKLES_GRAPH_SCOPE),
        header::HeaderName::from_static(describe::SPARKLES_DESCRIBE_TRUNCATED),
        header::HeaderName::from_static(read_receipt::SPARKLES_READ_RECEIPT),
        header::HeaderName::from_static(sparkles_runtime::resources::export::WARNING_HEADER),
        header::CONTENT_LOCATION,
        header::VARY,
        header::LINK,
        header::ETAG,
        header::RETRY_AFTER,
        header::HeaderName::from_static("ratelimit"),
        header::HeaderName::from_static("ratelimit-policy"),
        header::HeaderName::from_static("traceresponse"),
        header::HeaderName::from_static("mcp-session-id"),
    ];
    #[cfg(feature = "fmt")]
    exposed.push(header::HeaderName::from_static(
        format::SPARKLES_FORMAT_CHANGED,
    ));
    let cors = sparkles_runtime::auth::cors_layer(&state, exposed);
    let app = Router::new()
        .route("/$/ping", get(ping).post(ping))
        .route(
            "/api/v1/openapi.json",
            get(sparkles_runtime::openapi::serve_json),
        )
        .route(
            "/api/v1/openapi.yaml",
            get(sparkles_runtime::openapi::serve_yaml),
        )
        .merge(sparkles_runtime::auth::routes(mcp_mounted))
        .route(
            "/$/server",
            get(server_info).post(server_info).layer(Extension(build)),
        )
        .route("/$/status", get(server_info).layer(Extension(build)))
        .route("/api/v1/server/memory", get(server_memory))
        .route("/$/metrics", get(sparkles_runtime::obs::metrics_endpoint))
        .route(
            "/api/v1/server/ready",
            get(sparkles_runtime::obs::ready_endpoint),
        )
        .route(
            "/api/v1/datasets/{ds}/ready",
            get(sparkles_runtime::obs::ready_dataset),
        )
        .route("/$/datasets", get(list_datasets).post(create_dataset))
        .route(
            "/$/datasets/{ds}",
            get(get_dataset)
                .post(fuseki::set_state)
                .delete(delete_dataset),
        )
        .route("/api/v1/datasets/{ds}/clone", post(clone_dataset))
        .route("/api/v1/datasets/{ds}/archive", get(datasets::export))
        .route("/api/v1/datasets", get(list_datasets).post(create_dataset))
        .route(
            "/api/v1/datasets/{ds}",
            get(get_dataset)
                .patch(rename_dataset)
                .delete(delete_dataset),
        )
        .route("/api/v1/server/instances", get(datasets::server_instances))
        .route("/api/v1/server", get(server_info).layer(Extension(build)))
        .route("/api/v1/server/live", get(ping))
        .route(
            "/api/v1/server/metrics",
            get(sparkles_runtime::obs::metrics_endpoint),
        )
        .route("/api/v1/datasets/{ds}/stats", get(stats))
        .route("/api/v1/datasets/{ds}/compact", post(compact))
        .route("/api/v1/datasets/{ds}/dumps", post(backup))
        .route("/$/stats/{ds}", get(stats).post(stats))
        .route("/api/v1/datasets/{ds}/schema", get(schema::summary))
        .route("/api/v1/datasets/{ds}/schema/classes", get(schema::classes))
        .route(
            "/api/v1/datasets/{ds}/schema/predicates",
            get(schema::predicates),
        )
        .route("/api/v1/datasets/{ds}/schema/shapes", get(schema::shapes))
        .route(
            "/api/v1/datasets/{ds}/schema/constraints",
            get(schema::constraints),
        )
        .route(
            "/api/v1/datasets/{ds}/schema/profiles",
            get(schema::profiles),
        )
        .route("/api/v1/datasets/{ds}/schema/diff", get(schema::diff))
        .route("/api/v1/datasets/{ds}/ontology", get(ontology::summary))
        .route(
            "/api/v1/datasets/{ds}/ontology/axioms",
            get(ontology::axioms).post(ontology::edit),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/entities",
            get(ontology::entities),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/entity",
            get(ontology::entity).delete(ontology::remove_entity),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/check",
            post(ontology::check),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/classify",
            post(ontology::classify),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/guards",
            post(ontology::guards),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/module",
            post(ontology::module),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/parse",
            post(ontology::parse),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/dl-query",
            post(ontology::dl_query),
        )
        .route("/api/v1/datasets/{ds}/ontology/diff", get(ontology::diff))
        .route(
            "/api/v1/datasets/{ds}/ontology/iri-policy",
            get(ontology::iri_policy),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/search",
            get(ontology::search),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/hierarchy",
            get(ontology::hierarchy),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/individuals",
            get(ontology::individuals),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/classification",
            get(ontology::kept_classification),
        )
        .route("/api/v1/datasets/{ds}/ontology/term", get(ontology::term))
        .route(
            "/api/v1/datasets/{ds}/ontology/imports",
            get(ontology::imports_get).patch(ontology::imports_patch),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/imports/catalog",
            post(ontology::imports_catalog),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/imports/fetch",
            post(ontology::imports_fetch),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/patterns/preview",
            post(ontology::patterns_preview),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/patterns/apply",
            post(ontology::patterns_apply),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/coedit/presence",
            get(ontology::coedit_presence_get)
                .post(ontology::coedit_presence_post)
                .delete(ontology::coedit_presence_delete),
        )
        .route(
            "/api/v1/datasets/{ds}/ontology/coedit/stream",
            get(ontology::coedit_stream),
        )
        .route("/api/v1/datasets/{ds}/graph/groups", post(graph::groups))
        .route("/api/v1/datasets/{ds}/graph/facets", post(graph::facets))
        .route("/api/v1/tools/skos/shapes", get(skos_shapes))
        .route("/api/v1/datasets/{ds}/forms", get(forms_model))
        .route("/api/v1/datasets/{ds}/forms/check", post(forms_check))
        .route("/api/v1/datasets/{ds}/forms/save", post(forms_save))
        .route("/$/compact/{ds}", post(compact))
        .route("/$/backup/{ds}", post(backup))
        .route(
            "/api/v1/datasets/{ds}/reasoning",
            get(reason_status).post(reason).delete(unreason),
        )
        .route(
            "/api/v1/datasets/{ds}/settings/reason-auto",
            axum::routing::put(reason_auto_set).delete(reason_auto_clear),
        )
        .route(
            "/api/v1/datasets/{ds}/settings/reason-query",
            get(reason_query_get)
                .put(reason_query_set)
                .delete(reason_query_clear),
        )
        .route(
            "/api/v1/datasets/{ds}/reasoning/diagnostics",
            get(reason_diagnostics),
        )
        .route(
            "/api/v1/datasets/{ds}/reasoning/explain",
            post(explain::explain),
        )
        .route(
            "/api/v1/datasets/{ds}/reasoning/diff",
            get(entailments::diff),
        )
        .route(
            "/api/v1/datasets/{ds}/reasoning/justify",
            post(entailments::justify),
        )
        .route("/api/v1/server/queries", get(running::list))
        .route(
            "/api/v1/server/queries/{id}",
            get(running::one).delete(running::one),
        )
        .route("/$/tasks", get(list_tasks))
        .route("/$/tasks/{id}", get(get_task))
        .route("/api/v1/server/tasks", get(list_tasks))
        .route("/api/v1/server/tasks/{id}", get(get_task))
        .route("/api/v1/server/tasks/{id}/cancel", post(cancel_task))
        .route("/api/v1/datasets/{ds}/cache/evictions", post(clear_cache))
        .route(
            "/api/v1/datasets/{ds}/indexes/text",
            get(text_status).put(text_enable).delete(text_disable),
        )
        .route(
            "/api/v1/datasets/{ds}/indexes/text/rebuild",
            post(text_rebuild),
        )
        .route(
            "/api/v1/datasets/{ds}/settings/quota",
            get(budgets::get_quota)
                .put(budgets::put_quota)
                .delete(budgets::delete_quota),
        )
        // Body-aware run admission wraps this route's restore guard, and only this
        // route pays for it (the global restore guard skips it, see `ALGO_RUN`).
        .route(
            "/api/v1/datasets/{ds}/algorithms/runs",
            post(algo::run)
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    restoring_guard,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    algo::admit_run,
                )),
        )
        .route(
            "/api/v1/datasets/{ds}/algorithms/export",
            post(algo::export),
        )
        .route(
            "/api/v1/datasets/{ds}/algorithms/projections",
            get(algo::list),
        )
        .route(
            "/api/v1/datasets/{ds}/algorithms/projections/{name}",
            get(algo::get_one)
                .put(algo::put_one)
                .delete(algo::delete_one),
        )
        .route("/api/v1/datasets/{ds}/stored-queries", get(queries::list))
        .route(
            "/api/v1/datasets/{ds}/stored-queries/{name}",
            get(queries::get_query)
                .put(queries::put_query)
                .delete(queries::delete_query),
        )
        .route(
            "/api/v1/datasets/{ds}/stored-queries/{name}/versions",
            get(queries::versions),
        )
        .route("/api/v1/datasets/{ds}/mappings", get(mappings::list))
        .route(
            "/api/v1/datasets/{ds}/mappings/{name}",
            get(mappings::get_mapping)
                .put(mappings::put_mapping)
                .delete(mappings::delete_mapping),
        )
        .route(
            "/api/v1/datasets/{ds}/mappings/{name}/versions",
            get(mappings::versions),
        )
        .route(
            "/api/v1/datasets/{ds}/mappings/{name}/run",
            post(mappings::run).layer(DefaultBodyLimit::max(
                state
                    .limits
                    .max_upload_bytes
                    .map_or(usize::MAX, |b| b as usize),
            )),
        )
        .route(
            "/api/v1/datasets/{ds}/stored-queries/{name}/run",
            get(queries::run).post(queries::run),
        )
        .route(
            "/api/v1/datasets/{ds}/temporal/select",
            post(temporal::select),
        )
        .route("/api/v1/datasets/{ds}/views", get(views::list))
        .route(
            "/api/v1/datasets/{ds}/views/{name}",
            get(views::get_view)
                .put(views::put_view)
                .delete(views::delete_view),
        )
        .route(
            "/api/v1/datasets/{ds}/views/{name}/rebuild",
            post(views::rebuild),
        )
        .route("/api/v1/datasets/{ds}/view-graphs", get(views::list_graphs))
        .route(
            "/api/v1/datasets/{ds}/view-graphs/declassify",
            post(views::declassify),
        )
        .route("/api/v1/datasets/{ds}/live", get(live::live))
        .route("/api/v1/datasets/{ds}/live/ws", get(live::websocket))
        .route("/api/v1/datasets/{ds}/commits", get(list_commits))
        .route(
            "/api/v1/datasets/{ds}/commits/timeline",
            get(timeline::timeline),
        )
        .route("/api/v1/datasets/{ds}/commits/{reference}", get(get_commit))
        .route(
            "/api/v1/datasets/{ds}/branches",
            get(branches::list)
                .post(branches::create)
                .patch(branches::patch_settings),
        )
        .route(
            "/api/v1/datasets/{ds}/branches/{name}",
            get(branches::get_branch)
                .patch(branches::patch_branch)
                .delete(branches::delete_branch),
        )
        .route(
            "/api/v1/datasets/{ds}/branches/{name}/relink",
            post(branches::relink),
        )
        .route(
            "/api/v1/datasets/{ds}/branches/{name}/gate",
            get(branches::get_gate).put(branches::put_gate),
        )
        .route(
            "/api/v1/datasets/{ds}/branches/{name}/gate/runs",
            get(branches::gate_runs),
        )
        .route("/api/v1/datasets/{ds}/merge", post(branches::merge))
        .route("/api/v1/datasets/{ds}/revert", post(branches::revert))
        .route(
            "/api/v1/datasets/{ds}/cherry-pick",
            post(branches::cherry_pick),
        )
        .route("/api/v1/datasets/{ds}/commit-graph", get(commit_graph::get))
        .route(
            "/{ds}",
            get(dataset_root)
                .head(dataset_root)
                .post(dataset_root)
                .put(dataset_root)
                .delete(dataset_root),
        )
        .route(
            "/api/v1/datasets/{ds}/sparql",
            get(query_endpoint).post(query_endpoint),
        )
        .route("/{ds}/sparql", get(query_endpoint).post(query_endpoint))
        .route("/{ds}/query", get(query_endpoint).post(query_endpoint))
        .route(
            "/api/v1/datasets/{ds}/sparql/diff",
            post(sparql_diff::sparql_diff),
        )
        .route("/api/v1/datasets/{ds}/update", post(update_endpoint))
        .route("/{ds}/update", post(update_endpoint))
        .route(
            "/api/v1/datasets/{ds}/data",
            get(gsp).head(gsp).post(gsp).put(gsp).delete(gsp),
        )
        .route(
            "/{ds}/data",
            get(gsp).head(gsp).post(gsp).put(gsp).delete(gsp),
        )
        .route("/{ds}/get", get(gsp).head(gsp))
        .route(
            "/api/v1/datasets/{ds}/upload",
            post(upload).layer(DefaultBodyLimit::max(
                state
                    .limits
                    .max_upload_bytes
                    .map_or(usize::MAX, |b| b as usize),
            )),
        )
        .route(
            "/{ds}/upload",
            post(upload).layer(DefaultBodyLimit::max(
                state
                    .limits
                    .max_upload_bytes
                    .map_or(usize::MAX, |b| b as usize),
            )),
        )
        .route(
            "/api/v1/datasets/{ds}/patch",
            post(patch::patch)
                .patch(patch::patch)
                .options(patch::patch)
                .layer(DefaultBodyLimit::max(
                    state
                        .limits
                        .max_upload_bytes
                        .map_or(usize::MAX, |b| b as usize),
                )),
        )
        .route(
            "/{ds}/patch",
            post(patch::patch)
                .patch(patch::patch)
                .options(patch::patch)
                .layer(DefaultBodyLimit::max(
                    state
                        .limits
                        .max_upload_bytes
                        .map_or(usize::MAX, |b| b as usize),
                )),
        )
        .route(
            "/api/v1/datasets/{ds}/sparql/plan",
            get(explain).post(explain),
        )
        .route(
            "/api/v1/datasets/{ds}/search/text",
            get(text_search).post(text_search),
        )
        .route("/api/v1/datasets/{ds}/diff", get(diff::diff))
        .route("/api/v1/datasets/{ds}/change-feed", get(changes::changes))
        .route("/api/v1/datasets/{ds}/changes", get(hist::history))
        .route("/api/v1/datasets/{ds}/validation/shacl", post(shacl))
        .route("/{ds}/shacl", post(shacl))
        .route("/api/v1/datasets/{ds}/validation/shex", post(shex::shex))
        .route(
            "/api/v1/datasets/{ds}/prefixes",
            get(prefixes::handle)
                .post(prefixes::handle)
                .put(dataset_prefixes)
                .delete(dataset_prefixes),
        )
        .route(
            "/{ds}/prefixes",
            get(dataset_prefixes)
                .post(dataset_prefixes)
                .put(dataset_prefixes)
                .delete(dataset_prefixes),
        )
        .route(
            "/api/v1/datasets/{ds}/snapshots",
            get(history::list_snapshots).post(history::create_snapshot),
        )
        .route(
            "/api/v1/datasets/{ds}/snapshots/{name}",
            get(history::get_snapshot).delete(history::delete_snapshot),
        )
        .route(
            "/api/v1/datasets/{ds}/snapshots/{name}/rebase",
            post(history::rebase_snapshot),
        )
        .route(
            "/api/v1/datasets/{ds}/snapshots/{name}/text",
            put(history::rebuild_snapshot_text).delete(history::drop_snapshot_text),
        )
        .route(
            "/api/v1/datasets/{ds}/settings/retention",
            get(history::get_history).put(history::put_history),
        )
        .route(
            "/api/v1/datasets/{ds}/settings/validation",
            get(validation::get_validation)
                .put(validation::put_validation)
                .delete(validation::delete_validation),
        )
        .route(
            "/api/v1/datasets/{ds}/validation/timeline",
            get(quality::timeline),
        )
        .route(
            "/api/v1/datasets/{ds}/validation/results",
            get(quality::results).post(quality::results),
        )
        .route(
            "/api/v1/datasets/{ds}/validation/backfill",
            post(quality::backfill),
        )
        .route(
            "/api/v1/datasets/{ds}/validation/introduced",
            post(quality::introduced),
        );
    // the spatial index (`/$/geo`)
    let app = app.merge(sparkles_runtime::geo::routes());
    // evidence-profile settings (`/$/evidence`)
    let app = app.merge(sparkles_runtime::evidence::routes());
    // durable jobs (`/$/jobs`)
    let app = app.merge(sparkles_runtime::jobs::routes());
    // git ref sync and inbound webhooks (`/$/git-sync`, F25 Phase 3)
    let app = app.merge(sparkles_runtime::git_sync::routes());
    // the GraphQL endpoint (`/api/v1/datasets/{ds}/graphql`, `/$/graphql`)
    #[cfg(feature = "graphql")]
    let app = app.merge(graphql::routes());
    // read-only openCypher (`/api/v1/datasets/{ds}/cypher`, `/$/cypher`)
    #[cfg(feature = "cypher")]
    let app = app.merge(cypher::routes());
    // Fuseki's admin routes that Sparkles has no route of its own for
    let app = app.merge(fuseki::routes());
    // automatic compaction (`/$/compaction`)
    let app = app.merge(sparkles_runtime::compaction::routes());
    // transfers to the segment tier (`/$/tiering`)
    let app = app.merge(sparkles_runtime::tiering::routes());
    // Replication and role health checks.
    let app = app.merge(sparkles_runtime::replication::routes());
    // vector indexes (`/$/vector`)
    let app = app.merge(sparkles_runtime::vector::routes());
    // RDFS on read (`/$/rdfs`)
    let app = app.merge(sparkles_runtime::rdfs::routes());
    // DESCRIBE settings (`/$/describe`)
    let app = app.merge(describe::routes()).merge(service_cache::routes());
    let app = app.merge(aggerrors::routes());
    // model providers, memory settings and suggested examples (C18)
    let app = app.merge(sparkles_runtime::models::http::routes());
    let app = app.merge(sparkles_runtime::assist::routes());
    let app = app.merge(sparkles_runtime::settings::http::routes());
    let app = app.merge(sparkles_runtime::resources::http::routes());
    let app = app.merge(sparkles_runtime::linked_data::http::routes());
    // outbound notifications: status and test sends (C21)
    let app = app.merge(sparkles_runtime::notify::http::routes());
    let app = app.merge(sparkles_runtime::watches::http::routes());
    let app = app
        .merge(governance::routes())
        .merge(merge_requests::routes());
    // assistant settings, ask history and usage (C18 §3.5, §5.5, §6.4)
    let app = app.merge(sparkles_runtime::assistant::routes());
    // backup repositories, per-dataset backups and backup policies
    #[cfg(feature = "backup")]
    let app = app.merge(sparkles_runtime::backup::http::routes());
    // the formatter, with its own body limit
    #[cfg(feature = "fmt")]
    let app = app.merge(format::routes(&state));
    // extension routes supplied by the caller (web UI, MCP, Ask, Explain, Ingest, GraphRAG)
    let app = app
        .merge(dashboards::routes(state.dashboard_dirs.clone()))
        .merge(extra.router);
    server_layers(state, app, cors, mcp_mounted)
}

fn server_layers(
    state: Arc<AppState>,
    app: Router<Arc<AppState>>,
    cors: tower_http::cors::CorsLayer,
    mcp_mounted: bool,
) -> Router {
    let app = app
        // the JSON-LD form that a request selects, next to the handlers so that every
        // other layer sees the finished response
        .layer(over(axum::middleware::from_fn_with_state(
            state.clone(),
            jsonld::forms,
        )))
        // replication fencing, minCommit wait and Sparkles-Replication header (inside auth
        // so hidden datasets stay 404)
        .layer(over(axum::middleware::from_fn_with_state(
            state.clone(),
            sparkles_runtime::replication::admin::replication_middleware,
        )))
        // a dataset being replaced in place answers 503 (inside the auth layer, so a
        // hidden dataset stays a 404)
        .layer(over(axum::middleware::from_fn_with_state(
            state.clone(),
            global_restoring_guard,
        )))
        // Keep the normal request ID and error accounting around a handler panic.
        .layer(over(tower_http::catch_panic::CatchPanicLayer::custom(
            |_| ApiError::internal("HTTP handler panicked").into_response(),
        )))
        .layer(over(axum::middleware::from_fn(error_request_id)))
        // for extractors without a ceiling of their own (see `limited_body!`)
        .layer(over(DefaultBodyLimit::max(
            state
                .limits
                .max_admin_body_bytes
                .map_or(usize::MAX, |b| b as usize),
        )))
        .layer(over(state.http_compression.layer()))
        // compressed request bodies: marked (outermost), decompressed, then capped
        .layer(over(axum::middleware::from_fn_with_state(
            state.limits.max_decompressed_bytes,
            sparkles_runtime::compress::limit_decompressed,
        )))
        .layer(over(
            tower_http::decompression::RequestDecompressionLayer::new(),
        ))
        .layer(over(axum::middleware::from_fn(
            sparkles_runtime::compress::mark_encoded,
        )));
    // admission to the query memory pool, inside the rate limiter so that its
    // concurrency caps answer first
    let app = app.layer(over(axum::middleware::from_fn_with_state(
        state.clone(),
        sparkles_runtime::server_memory::admit,
    )));
    let app = app.layer(over(axum::middleware::from_fn_with_state(
        state.clone(),
        sparkles_runtime::http::policy::guard,
    )));
    // inside `observe` (limited requests are logged and counted) and CORS (browsers
    // can read the 429); inside the auth layer, which puts the principal in the request
    let app = match &state.rate_limit {
        Some(rl) => app.layer(over(axum::middleware::from_fn_with_state(
            rl.clone(),
            sparkles_runtime::ratelimit::limit,
        ))),
        None => app,
    };
    let app: Router = app
        .layer(over(axum::middleware::from_fn_with_state(
            state.clone(),
            sparkles_runtime::auth::middleware,
        )))
        .layer(over(axum::Extension(
            sparkles_runtime::auth::McpEndpointMounted(mcp_mounted),
        )))
        // outside the auth layer: names the client, and charges its failed credential checks
        // to it (an address that failed too often has its password checks refused)
        .layer(over(axum::middleware::from_fn_with_state(
            state.rate_limit.clone(),
            sparkles_runtime::ratelimit::admit,
        )))
        .layer(over(cors))
        .layer(over(axum::middleware::from_fn(security_headers)))
        .layer(over(
            tower_http::trace::TraceLayer::new_for_http()
                .make_span_with(sparkles_runtime::obs::MakeSpan)
                .on_request(())
                // the access log is written by `obs::observe`
                .on_response(()),
        ))
        .layer(over(axum::middleware::from_fn_with_state(
            state.clone(),
            sparkles_runtime::obs::observe,
        )))
        .layer(over(axum::middleware::map_request(authority_host)))
        .layer(over(axum::middleware::map_request_with_state(
            state.clone(),
            sparkles_runtime::scheme::settle,
        )))
        .with_state(state.clone());
    // the branch a request chooses, before the routes above see it: the path form
    // `/{ds}@{branch}/…` is routed as `/{ds}/…` (an outer router sends every request
    // through this layer to them)
    let generation_state = state.clone();
    Router::new()
        .fallback_service(app)
        .layer(over(axum::middleware::from_fn_with_state(
            state,
            branches::select,
        )))
        .layer(over(axum::middleware::from_fn_with_state(
            generation_state,
            sparkles_runtime::reload::generation,
        )))
        // outermost, so that a request counts as active from its first byte to the end
        // of its response body (see `alloc`)
        .layer(over(axum::middleware::from_fn(
            sparkles_runtime::resources::manager::no_store,
        )))
        .layer(over(axum::middleware::from_fn(
            sparkles_runtime::alloc::track,
        )))
}

/// HTTP/2 requests carry their host as the `:authority` pseudo-header, not `Host`: it is
/// copied into `Host` when that is absent, so that the checks that read `Host` (the
/// server's own origin, the names an open server answers) see it for both versions.
async fn authority_host(mut req: axum::extract::Request) -> axum::extract::Request {
    if !req.headers().contains_key(header::HOST)
        && let Some(v) = req
            .uri()
            .authority()
            .and_then(|a| header::HeaderValue::from_str(a.as_str()).ok())
    {
        req.headers_mut().insert(header::HOST, v);
    }
    req
}

#[cfg(test)]
mod budgets_tests;
#[cfg(test)]
mod compress_tests;
#[cfg(test)]
mod conditional_tests;
#[cfg(test)]
mod diff_tests;
#[cfg(test)]
mod dry_run_tests;
#[cfg(all(test, feature = "shacl"))]
mod forms_tests;
#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod limits_tests;
#[cfg(test)]
mod managed_tests;

#[cfg(test)]
mod obs_tests;
#[cfg(test)]
mod patch_tests;
#[cfg(test)]
mod pool_tests;
#[cfg(all(test, feature = "shacl"))]
mod quality_tests;
#[cfg(all(test, feature = "reasoning"))]
mod reason_limit_tests;
#[cfg(test)]
mod runtime_tests;

#[cfg(test)]
mod self_service_tests;
#[cfg(test)]
mod stream_idle_tests;
#[cfg(all(test, feature = "text"))]
mod text_tests;
#[cfg(all(test, feature = "shacl"))]
mod validation_tests;
#[cfg(test)]
mod writer_goldens_tests;
