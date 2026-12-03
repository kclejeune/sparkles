//! HTTP layer: SPARQL 1.1 Protocol, Graph Store Protocol, Fuseki `/$/` admin API.

use crate::auth::{Level, Principal, ServerPerm};
use crate::obs::{CancelOnDrop, Op, Outcome, RequestReport};
use crate::state::{AppState, Dataset, DbType, now, uptime_secs};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Extension, Multipart, Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{any, get, post, put};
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
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

mod aggerrors;
mod algo;
pub(crate) mod branches;
mod budgets;
pub(crate) mod caller;
mod changes;
mod commit_graph;
mod conditional;
mod cursor;
pub(crate) mod describe;
mod diff;
mod dry_run;
pub(crate) use dry_run::preview_json;
mod entailments;
mod explain;
#[cfg(feature = "fmt")]
mod format;
#[cfg(feature = "shacl")]
mod forms;
#[cfg(feature = "shacl")]
use forms::{check as forms_check, model as forms_model, save as forms_save};
pub(crate) mod fuseki;
mod graph;
#[cfg(feature = "graphql")]
mod graphql;
mod hist;
pub(crate) mod history;
mod inline;
pub(crate) use sparkles::jena_formats;
mod gsp_csv;
#[cfg(feature = "fmt")]
pub(crate) mod lint;
mod live;
mod mappings;
#[cfg(feature = "ontology")]
pub(crate) mod ontology;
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
    pub(super) use self::summary as individuals;
    pub(super) use self::summary as kept_classification;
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

    pub(super) async fn axioms() -> ApiResult {
        not_built()
    }

    pub(super) async fn check() -> ApiResult {
        not_built()
    }

    pub(super) async fn edit() -> ApiResult {
        not_built()
    }

    pub(super) async fn diff() -> ApiResult {
        not_built()
    }
}
mod patch;
pub(crate) mod queries;
pub(crate) mod views;
pub(crate) use views::start as start_views;
pub(crate) mod schema;
pub(crate) use schema::constraints::ShapesRequest;
pub(crate) mod sd;
pub(crate) mod self_service;
mod shex;
mod sparql_diff;
mod stream;
pub(crate) use stream::Abort as StreamAbort;

fn stream_timeouts(st: &AppState) -> stream::Timeouts {
    stream::Timeouts {
        idle: st.stream_idle_timeout,
        transfer: st.stream_transfer_timeout,
    }
}
mod tabular;
mod timeline;
mod validation;

pub use sparkles::reasoning::INFERRED_GRAPH;

type St = State<Arc<AppState>>;

pub fn router(state: Arc<AppState>) -> Router {
    #[cfg_attr(not(feature = "fmt"), allow(unused_mut))]
    let mut exposed = vec![
        header::HeaderName::from_static(SPARKLES_COMMIT),
        header::HeaderName::from_static(SPARKLES_DATASET_ID),
        header::HeaderName::from_static(branches::SPARKLES_BRANCH),
        header::HeaderName::from_static(branches::SPARKLES_BRANCH_ID),
        crate::obs::X_REQUEST_ID.clone(),
        header::HeaderName::from_static(crate::reasoning::SPARKLES_INFERENCES),
        SPARKLES_REASONING,
        header::HeaderName::from_static(history::SPARKLES_AT),
        header::HeaderName::from_static(validation::SPARKLES_VALIDATION),
        header::HeaderName::from_static(dry_run::SPARKLES_DRY_RUN),
        header::HeaderName::from_static(dry_run::SPARKLES_DRY_RUN_OUTCOME),
        header::HeaderName::from_static(history::SPARKLES_HEAD),
        header::HeaderName::from_static("memento-datetime"),
        header::HeaderName::from_static("sparkles-diff-from"),
        header::HeaderName::from_static("sparkles-diff-to"),
        header::HeaderName::from_static("sparkles-diff-added"),
        header::HeaderName::from_static("sparkles-diff-removed"),
        header::HeaderName::from_static(changes::SPARKLES_CHANGES_NEXT),
        header::HeaderName::from_static(crate::replication::SPARKLES_REPLICATION),
        header::HeaderName::from_static(crate::replication::SPARKLES_REPLICATION_NEXT),
        header::HeaderName::from_static(crate::replication::SPARKLES_SETTINGS_TAG),
        header::HeaderName::from_static(queries::SPARKLES_QUERY_VERSION),
        header::HeaderName::from_static(describe::SPARKLES_DESCRIBE_TRUNCATED),
        header::HeaderName::from_static(crate::resources::export::WARNING_HEADER),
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
    let cors = crate::auth::cors_layer(&state, exposed);
    let app = Router::new()
        .route("/", get(|| async { Redirect::temporary("/ui/") }))
        .route("/ui", get(|| async { Redirect::temporary("/ui/") }))
        .route("/ui/", get(crate::ui::serve_index))
        .route("/ui/{*path}", get(crate::ui::serve))
        .route("/$/ping", get(ping).post(ping))
        .route("/$/openapi.json", get(crate::openapi::serve_json))
        .route("/$/openapi.yaml", get(crate::openapi::serve_yaml))
        .merge(crate::auth::routes())
        .route("/$/server", get(server_info).post(server_info))
        .route("/$/server/memory", get(server_memory))
        .route("/$/metrics", get(crate::obs::metrics_endpoint))
        .route("/$/ready", get(crate::obs::ready_endpoint))
        .route("/$/ready/{ds}", get(crate::obs::ready_dataset))
        .route("/$/datasets", get(list_datasets).post(create_dataset))
        .route(
            "/$/datasets/{ds}",
            get(get_dataset)
                .post(fuseki::set_state)
                .delete(delete_dataset),
        )
        .route("/$/datasets/{ds}/clone", post(clone_dataset))
        .route("/$/datasets/{ds}/rename", post(rename_dataset))
        .route("/$/stats/{ds}", get(stats).post(stats))
        .route("/$/schema/{ds}", get(schema::summary))
        .route("/$/schema/{ds}/classes", get(schema::classes))
        .route("/$/schema/{ds}/predicates", get(schema::predicates))
        .route("/$/schema/{ds}/shapes", get(schema::shapes))
        .route("/$/schema/{ds}/constraints", get(schema::constraints))
        .route("/$/schema/{ds}/profiles", get(schema::profiles))
        .route("/$/schema/{ds}/diff", get(schema::diff))
        .route("/$/ontology/{ds}", get(ontology::summary))
        .route(
            "/$/ontology/{ds}/axioms",
            get(ontology::axioms).post(ontology::edit),
        )
        .route("/$/ontology/{ds}/entities", get(ontology::entities))
        .route(
            "/$/ontology/{ds}/entity",
            get(ontology::entity).delete(ontology::remove_entity),
        )
        .route("/$/ontology/{ds}/check", post(ontology::check))
        .route("/$/ontology/{ds}/classify", post(ontology::classify))
        .route("/$/ontology/{ds}/parse", post(ontology::parse))
        .route("/$/ontology/{ds}/dl-query", post(ontology::dl_query))
        .route("/$/ontology/{ds}/diff", get(ontology::diff))
        .route("/$/ontology/{ds}/search", get(ontology::search))
        .route("/$/ontology/{ds}/hierarchy", get(ontology::hierarchy))
        .route("/$/ontology/{ds}/individuals", get(ontology::individuals))
        .route(
            "/$/ontology/{ds}/classification",
            get(ontology::kept_classification),
        )
        .route("/$/ontology/{ds}/term", get(ontology::term))
        .route(
            "/$/ontology/{ds}/imports",
            get(ontology::imports_get).patch(ontology::imports_patch),
        )
        .route(
            "/$/ontology/{ds}/imports/catalog",
            post(ontology::imports_catalog),
        )
        .route(
            "/$/ontology/{ds}/imports/fetch",
            post(ontology::imports_fetch),
        )
        .route(
            "/$/ontology/{ds}/patterns/preview",
            post(ontology::patterns_preview),
        )
        .route(
            "/$/ontology/{ds}/patterns/apply",
            post(ontology::patterns_apply),
        )
        .route(
            "/$/ontology/{ds}/coedit/presence",
            get(ontology::coedit_presence_get)
                .post(ontology::coedit_presence_post)
                .delete(ontology::coedit_presence_delete),
        )
        .route(
            "/$/ontology/{ds}/coedit/stream",
            get(ontology::coedit_stream),
        )
        .route("/$/graph/{ds}/groups", post(graph::groups))
        .route("/$/graph/{ds}/facets", post(graph::facets))
        .route("/$/skos/shapes", get(skos_shapes))
        .route("/$/forms/{ds}", get(forms_model))
        .route("/$/forms/{ds}/check", post(forms_check))
        .route("/$/forms/{ds}/save", post(forms_save))
        .route("/$/compact/{ds}", post(compact))
        .route("/$/backup/{ds}", post(backup))
        .route(
            "/$/reason/{ds}",
            get(reason_status).post(reason).delete(unreason),
        )
        .route(
            "/$/reason/{ds}/auto",
            axum::routing::put(reason_auto_set).delete(reason_auto_clear),
        )
        .route(
            "/$/reason/{ds}/query",
            get(reason_query_get)
                .put(reason_query_set)
                .delete(reason_query_clear),
        )
        .route("/$/reason/{ds}/diagnostics", get(reason_diagnostics))
        .route("/$/reason/{ds}/explain", post(explain::explain))
        .route("/$/reason/{ds}/diff", get(entailments::diff))
        .route("/$/reason/{ds}/justify", post(entailments::justify))
        .route("/$/tasks", get(list_tasks))
        .route("/$/tasks/{id}", get(get_task).delete(cancel_task))
        .route("/$/prefixes/{ds}", get(prefixes))
        .route("/$/cache/clear/{ds}", post(clear_cache))
        .route(
            "/$/text/{ds}",
            get(text_status).put(text_enable).delete(text_disable),
        )
        .route("/$/text/{ds}/rebuild", post(text_rebuild))
        .route(
            "/$/quota/{ds}",
            get(budgets::get_quota)
                .put(budgets::put_quota)
                .delete(budgets::delete_quota),
        )
        // Body-aware run admission wraps this route's restore guard, and only this
        // route pays for it (the global restore guard skips it, see `ALGO_RUN`).
        .route(
            "/$/algo/{ds}/run",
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
        .route("/$/algo/{ds}/projections", get(algo::list))
        .route(
            "/$/algo/{ds}/projections/{name}",
            get(algo::get_one)
                .put(algo::put_one)
                .delete(algo::delete_one),
        )
        .route("/$/queries/{ds}", get(queries::list))
        .route(
            "/$/queries/{ds}/{name}",
            get(queries::get_query)
                .put(queries::put_query)
                .delete(queries::delete_query),
        )
        .route("/$/queries/{ds}/{name}/versions", get(queries::versions))
        .route("/$/mappings/{ds}", get(mappings::list))
        .route(
            "/$/mappings/{ds}/{name}",
            get(mappings::get_mapping)
                .put(mappings::put_mapping)
                .delete(mappings::delete_mapping),
        )
        .route("/$/mappings/{ds}/{name}/versions", get(mappings::versions))
        .route(
            "/{ds}/mappings/{name}/run",
            post(mappings::run).layer(DefaultBodyLimit::max(
                state
                    .limits
                    .max_upload_bytes
                    .map_or(usize::MAX, |b| b as usize),
            )),
        )
        .route("/{ds}/queries/{name}", get(queries::run).post(queries::run))
        .route("/$/views/{ds}", get(views::list))
        .route(
            "/$/views/{ds}/{name}",
            get(views::get_view)
                .put(views::put_view)
                .delete(views::delete_view),
        )
        .route("/$/views/{ds}/{name}/rebuild", post(views::rebuild))
        .route("/{ds}/live", get(live::live))
        .route("/$/commits/{ds}", get(list_commits))
        .route("/$/commits/{ds}/timeline", get(timeline::timeline))
        .route("/$/commits/{ds}/{reference}", get(get_commit))
        .route(
            "/$/branches/{ds}",
            get(branches::list)
                .post(branches::create)
                .patch(branches::patch_settings),
        )
        .route(
            "/$/branches/{ds}/{name}",
            get(branches::get_branch)
                .patch(branches::patch_branch)
                .delete(branches::delete_branch),
        )
        .route("/$/branches/{ds}/{name}/relink", post(branches::relink))
        .route(
            "/$/gate/{ds}/{name}",
            get(branches::get_gate).put(branches::put_gate),
        )
        .route("/$/gate/{ds}/{name}/runs", get(branches::gate_runs))
        .route(
            "/$/merge/{ds}",
            get(branches::preview).post(branches::merge),
        )
        .route(
            "/$/revert/{ds}",
            get(branches::preview_revert).post(branches::revert),
        )
        .route(
            "/$/cherry-pick/{ds}",
            get(branches::preview_cherry_pick).post(branches::cherry_pick),
        )
        .route("/$/commit-graph/{ds}", get(commit_graph::get))
        .route("/{ds}", any(dataset_root))
        .route("/{ds}/sparql", any(query_endpoint))
        .route("/{ds}/query", any(query_endpoint))
        .route("/{ds}/sparql/diff", post(sparql_diff::sparql_diff))
        .route("/{ds}/update", post(update_endpoint))
        .route("/{ds}/data", any(gsp))
        .route("/{ds}/get", get(gsp).head(gsp))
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
            "/{ds}/patch",
            any(patch::patch).layer(DefaultBodyLimit::max(
                state
                    .limits
                    .max_upload_bytes
                    .map_or(usize::MAX, |b| b as usize),
            )),
        )
        .route("/{ds}/explain", get(explain).post(explain))
        .route("/{ds}/text", get(text_search).post(text_search))
        .route("/{ds}/diff", get(diff::diff))
        .route("/{ds}/changes", get(changes::changes))
        .route("/{ds}/history", get(hist::history))
        .route("/{ds}/shacl", post(shacl))
        .route("/{ds}/shex", post(shex::shex))
        .route("/{ds}/prefixes", any(dataset_prefixes))
        .route(
            "/$/snapshots/{ds}",
            get(history::list_snapshots).post(history::create_snapshot),
        )
        .route(
            "/$/snapshots/{ds}/{name}",
            get(history::get_snapshot).delete(history::delete_snapshot),
        )
        .route(
            "/$/snapshots/{ds}/{name}/text",
            put(history::rebuild_snapshot_text).delete(history::drop_snapshot_text),
        )
        .route(
            "/$/history/{ds}",
            get(history::get_history).put(history::put_history),
        )
        .route(
            "/$/validation/{ds}",
            get(validation::get_validation)
                .put(validation::put_validation)
                .delete(validation::delete_validation),
        );
    // the spatial index (`/$/geo`)
    let app = app.merge(crate::geo::routes());
    // evidence-profile settings (`/$/evidence`)
    let app = app.merge(crate::evidence::routes());
    // durable jobs (`/$/jobs`)
    let app = app.merge(crate::jobs::routes());
    // git ref sync and inbound webhooks (`/$/git-sync`, F25 Phase 3)
    let app = app.merge(crate::git_sync::routes());
    // the GraphQL endpoint (`/{ds}/graphql`, `/$/graphql`)
    #[cfg(feature = "graphql")]
    let app = app.merge(graphql::routes());
    // Fuseki's admin routes that Sparkles has no route of its own for
    let app = app.merge(fuseki::routes());
    // automatic compaction (`/$/compaction`)
    let app = app.merge(crate::compaction::routes());
    // F10 Phase 2a replication (`/$/replication/*`, `/$/health/*`)
    let app = app.merge(crate::replication::routes());
    // vector indexes (`/$/vector`)
    let app = app.merge(crate::vector::routes());
    // RDFS on read (`/$/rdfs`)
    let app = app.merge(crate::rdfs::routes());
    // DESCRIBE settings (`/$/describe`)
    let app = app.merge(describe::routes());
    let app = app.merge(aggerrors::routes());
    // model providers, memory settings and suggested examples (C18)
    let app = app.merge(crate::models::http::routes());
    let app = app.merge(crate::assist::routes());
    let app = app.merge(crate::settings::http::routes());
    let app = app.merge(crate::resources::http::routes());
    let app = app.merge(crate::linked_data::http::routes());
    // outbound notifications: status and test sends (C21)
    let app = app.merge(crate::notify::http::routes());
    let app = app.merge(crate::watches::http::routes());
    let app = app.merge(crate::governance::http::routes());
    // assistant settings, ask history and usage (C18 §3.5, §5.5, §6.4)
    let app = app.merge(crate::assistant::routes());
    // the asking pipeline (C18 §5)
    #[cfg(feature = "mcp")]
    let app = app.merge(crate::ask::http::routes());
    // the explanation of a query (C18 §6.6)
    #[cfg(feature = "mcp")]
    let app = app.merge(crate::explain::http::routes());
    // backup repositories, per-dataset backups and backup policies
    #[cfg(feature = "backup")]
    let app = app.merge(crate::backup::http::routes());
    // the formatter, with its own body limit
    #[cfg(feature = "fmt")]
    let app = app.merge(format::routes(&state));
    // the memory tools over HTTP: check, recall and the empty-result diagnosis
    #[cfg(feature = "mcp")]
    let app = app.merge(crate::mcp::rest::routes());
    // the review inbox, branch review and ingest profiles (C18 §7.10, §8.9)
    #[cfg(feature = "mcp")]
    let app = app.merge(crate::mcp::review_http::routes());
    // ingestion tasks (C18 §7, §10)
    #[cfg(feature = "mcp")]
    let app = app.merge(crate::ingest::http::routes());
    // consolidation and retention of agent memory (C18 §8.3, §8.4)
    #[cfg(feature = "mcp")]
    let app = app.merge(crate::ingest::maintain::routes());
    #[cfg(feature = "mcp")]
    let app = app.merge(crate::graphrag::http::routes());
    // the MCP endpoint (`serve --mcp`)
    #[cfg(feature = "mcp")]
    let app = match crate::mcp::http::route(&state) {
        Some(r) => app.route("/$/mcp", r),
        None => app,
    };
    let app = app
        // replication fencing, minCommit wait and Sparkles-Replication header (inside auth
        // so hidden datasets stay 404)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::replication::admin::replication_middleware,
        ))
        // a dataset being replaced in place answers 503 (inside the auth layer, so a
        // hidden dataset stays a 404)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            global_restoring_guard,
        ))
        .layer(axum::middleware::from_fn(error_request_id))
        // for extractors without a ceiling of their own (see `limited_body!`)
        .layer(DefaultBodyLimit::max(
            state
                .limits
                .max_admin_body_bytes
                .map_or(usize::MAX, |b| b as usize),
        ))
        .layer(state.http_compression.layer())
        // compressed request bodies: marked (outermost), decompressed, then capped
        .layer(axum::middleware::from_fn_with_state(
            state.limits.max_decompressed_bytes,
            crate::compress::limit_decompressed,
        ))
        .layer(tower_http::decompression::RequestDecompressionLayer::new())
        .layer(axum::middleware::from_fn(crate::compress::mark_encoded));
    // admission to the query memory pool, inside the rate limiter so that its
    // concurrency caps answer first
    let app = app.layer(axum::middleware::from_fn_with_state(
        state.clone(),
        crate::server_memory::admit,
    ));
    // inside `observe` (limited requests are logged and counted) and CORS (browsers
    // can read the 429); inside the auth layer, which puts the principal in the request
    let app = match &state.rate_limit {
        Some(rl) => app.layer(axum::middleware::from_fn_with_state(
            rl.clone(),
            crate::ratelimit::limit,
        )),
        None => app,
    };
    let app: Router = app
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::middleware,
        ))
        // outside the auth layer: names the client, and charges its failed credential checks
        // to it (an address that failed too often has its password checks refused)
        .layer(axum::middleware::from_fn_with_state(
            state.rate_limit.clone(),
            crate::ratelimit::admit,
        ))
        .layer(cors)
        .layer(axum::middleware::from_fn(security_headers))
        .layer(
            tower_http::trace::TraceLayer::new_for_http()
                .make_span_with(crate::obs::MakeSpan)
                .on_request(())
                // the access log is written by `obs::observe`
                .on_response(()),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::obs::observe,
        ))
        .layer(axum::middleware::map_request(authority_host))
        .with_state(state.clone());
    // the branch a request chooses, before the routes above see it: the path form
    // `/{ds}@{branch}/…` is routed as `/{ds}/…` (an outer router sends every request
    // through this layer to them)
    Router::new()
        .fallback_service(app)
        .layer(axum::middleware::from_fn_with_state(
            state,
            branches::select,
        ))
        // outermost, so that a request counts as active from its first byte to the end
        // of its response body (see `alloc`)
        .layer(axum::middleware::from_fn(
            crate::resources::manager::no_store,
        ))
        .layer(axum::middleware::from_fn(crate::alloc::track))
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

// ------------------------------------------------------------------ errors ------

pub struct ApiError(StatusCode, J);

/// How deeply a JSON value nests, counted without recursion.
pub(crate) fn json_depth(v: &J) -> usize {
    let mut deepest = 0;
    let mut todo = vec![(v, 1)];
    while let Some((v, d)) = todo.pop() {
        deepest = deepest.max(d);
        match v {
            J::Array(a) => todo.extend(a.iter().map(|c| (c, d + 1))),
            J::Object(o) => todo.extend(o.values().map(|c| (c, d + 1))),
            _ => {}
        }
    }
    deepest
}

/// The stack levels that writing and dropping the plan in an error body need, or `None`
/// for a body without a plan. A JSON value nests about twice as deep as the plan it
/// describes, and the stack allowance per level covers that.
fn plan_stack(body: &J) -> Option<usize> {
    body.get("plan").map(|_| json_depth(body))
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        // the body of a failed query holds its plan, which is written and dropped by
        // recursion
        match plan_stack(&self.1) {
            Some(depth) => sparkles::sparql::depth::with_stack(depth, || self.respond()),
            None => self.respond(),
        }
    }
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, body: J) -> Self {
        ApiError(status, body)
    }

    pub(crate) fn bad_request(msg: &str) -> Self {
        err(StatusCode::BAD_REQUEST, msg)
    }

    pub(crate) fn not_found(msg: &str) -> Self {
        err(StatusCode::NOT_FOUND, msg)
    }

    pub(crate) fn internal(msg: &str) -> Self {
        err(StatusCode::INTERNAL_SERVER_ERROR, msg)
    }

    pub(crate) fn dataset_unavailable(
        name: &str,
        u: &crate::state::Unavailable,
        _is_admin: bool,
    ) -> Self {
        unavailable_error(name, u)
    }

    pub(crate) fn into_parts(self) -> (StatusCode, J) {
        (self.0, self.1)
    }

    /// The response's status.
    pub(crate) fn status(&self) -> StatusCode {
        self.0
    }

    pub(crate) fn audit_code(&self) -> &str {
        self.1
            .get("code")
            .and_then(J::as_str)
            .unwrap_or(match self.0 {
                StatusCode::BAD_REQUEST => "bad-request",
                StatusCode::FORBIDDEN => "forbidden",
                StatusCode::NOT_FOUND => "not-found",
                StatusCode::CONFLICT => "conflict",
                StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported-media-type",
                StatusCode::REQUEST_TIMEOUT => "timeout",
                StatusCode::SERVICE_UNAVAILABLE => "unavailable",
                _ => "operation-failed",
            })
    }

    /// The error's message, for a task that reports it.
    pub(crate) fn message(&self) -> String {
        self.1
            .get("error")
            .and_then(J::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| self.1.to_string())
    }

    fn respond(self) -> Response {
        // engine errors with an outcome of their own have their own status codes (see
        // `From<Error>`): 408 timeout, 503 cancelled, 507 with a `budget` field
        let budget = self
            .1
            .get("budget")
            .and_then(J::as_str)
            .and_then(|b| BudgetKind::ALL.into_iter().find(|k| k.as_str() == b));
        let outcome = match self.0 {
            StatusCode::REQUEST_TIMEOUT => Some(Outcome::Timeout),
            StatusCode::SERVICE_UNAVAILABLE if budget == Some(BudgetKind::ServerMemory) => {
                Some(Outcome::Budget)
            }
            // a dataset that does not serve yet is an error of the server, not a
            // cancelled request
            StatusCode::SERVICE_UNAVAILABLE
                if matches!(
                    self.1.get("code").and_then(J::as_str),
                    Some("dataset-opening" | "dataset-failed")
                ) =>
            {
                None
            }
            StatusCode::SERVICE_UNAVAILABLE => Some(Outcome::Cancelled),
            StatusCode::INSUFFICIENT_STORAGE if budget.is_some() => Some(Outcome::Budget),
            _ => None,
        };
        let mut body = self.1;
        // a rejection's header and Turtle report travel beside the JSON body
        let (vheader, turtle) = match body.as_object_mut() {
            Some(o) => (o.remove("_validationHeader"), o.remove("_turtle")),
            None => (None, None),
        };
        let mut resp = RequestReport {
            outcome,
            budget,
            ..Default::default()
        }
        .attach((self.0, Json(body.clone())).into_response());
        if let Some(h) = vheader.as_ref().and_then(J::as_str)
            && let Ok(v) = header::HeaderValue::from_str(h)
        {
            resp.headers_mut()
                .insert(validation::SPARKLES_VALIDATION, v);
        }
        if let Some(t) = turtle.as_ref().and_then(J::as_str) {
            resp.extensions_mut()
                .insert(validation::RejectionTurtle(t.to_string()));
        }
        // only a refusal that a retry can pass says when to retry: a request larger than
        // the whole pool answers 507 without it
        let code = body.get("code").and_then(J::as_str);
        if (budget == Some(BudgetKind::ServerMemory) || code == Some("view-behind"))
            && self.0 == StatusCode::SERVICE_UNAVAILABLE
        {
            resp.headers_mut()
                .insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
        }
        if code == Some("dataset-opening") && self.0 == StatusCode::SERVICE_UNAVAILABLE {
            resp.headers_mut()
                .insert(header::RETRY_AFTER, header::HeaderValue::from_static("5"));
        }
        resp.extensions_mut().insert(ErrorJson(body));
        resp
    }
}

/// The JSON body of an [`ApiError`] response, for [`error_request_id`].
#[derive(Clone)]
pub(crate) struct ErrorJson(pub(crate) J);

/// Headers of every response: `nosniff`, and never in a frame. A response without a
/// policy of its own (all but the UI's pages, [`crate::ui::page_csp`]) also gets
/// `default-src 'none'`: API responses are data, never a page that runs anything.
async fn security_headers(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    use header::HeaderValue;
    // Outside authentication/admission too: an availability read can change at
    // the same data commit, including a previously denied or failed request. An axiom
    // or entity read that names `classification` reads the kept result too, and its
    // refusals by authentication, the rate limiter and the pool are not cached either,
    // while the asserted reads of those routes keep their own caching.
    let kept_read = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .is_some_and(|p| kept_route(p.as_str(), req.method(), req.uri()));
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    if kept_read {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.entry(header::X_FRAME_OPTIONS)
        .or_insert(HeaderValue::from_static("DENY"));
    h.entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(
            "default-src 'none'; frame-ancestors 'none'",
        ));
    resp
}

/// Whether a request to `route`, a route such as `/$/ontology/{ds}/axioms`, reads the
/// kept classification, whose answers and refusals are never cached.
fn kept_route(route: &str, method: &Method, uri: &Uri) -> bool {
    match route {
        "/$/ontology/{ds}/classification" => true,
        "/$/ontology/{ds}/axioms" | "/$/ontology/{ds}/entity" => {
            matches!(*method, Method::GET | Method::HEAD)
                && Params::from_query(uri).get("classification").is_some()
        }
        _ => false,
    }
}

/// [`kept_route`] for a request that has not been routed, from its path, for the
/// refusals of the branch selection that runs before routing.
pub(crate) fn kept_request(method: &Method, uri: &Uri) -> bool {
    let Some((ds, tail)) = uri
        .path()
        .strip_prefix("/$/ontology/")
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    let route = match tail {
        "classification" => "/$/ontology/{ds}/classification",
        "axioms" => "/$/ontology/{ds}/axioms",
        "entity" => "/$/ontology/{ds}/entity",
        _ => return false,
    };
    !ds.is_empty() && kept_route(route, method, uri)
}

/// Add the request's id to JSON error bodies (`requestId`), so an error shown by a
/// client can be found in the logs. Runs inside the layer that assigns the id.
async fn error_request_id(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let id = req
        .headers()
        .get(&crate::obs::X_REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    // `Accept: text/turtle` (named explicitly) turns a rejection into a Turtle report
    let turtle = req
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("text/turtle"));
    let mut resp = next.run(req).await;
    finalize_error_response(&mut resp, id, turtle);
    resp
}

/// Finalize error bodies before a body-owned admission permit is installed. Once
/// consumed, the markers make later outer formatting calls leave that body intact.
fn finalize_error_response(resp: &mut Response, id: Option<String>, turtle: bool) {
    if let Some(validation::RejectionTurtle(t)) = resp.extensions_mut().remove()
        && turtle
    {
        resp.extensions_mut().remove::<ErrorJson>();
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("text/turtle"),
        );
        resp.headers_mut()
            .insert(header::CONTENT_LENGTH, t.len().into());
        *resp.body_mut() = axum::body::Body::from(t);
        return;
    }
    add_request_id(resp, id);
}

/// The route of graph algorithm runs, which has its own admission and restore guard.
const ALGO_RUN: &str = "/$/algo/{ds}/run";

/// [`restoring_guard`] for every route but [`ALGO_RUN`], which has its own.
async fn global_restoring_guard(
    st: St,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .is_some_and(|m| m.as_str() == ALGO_RUN)
    {
        return next.run(req).await;
    }
    restoring_guard(st, req, next).await
}

/// Answer `503` with `Retry-After: 5` to any request whose `{ds}` is being replaced in
/// place (an in-place restore takes the dataset out of service for the swap), so
/// clients see the old state, the new one, or a retryable error, never a 404.
///
/// A request that passes holds the dataset until its handler answers: the swap waits
/// for such requests before it takes the dataset out of the map, so a handler never
/// looks up a dataset that went missing after this check.
async fn restoring_guard(
    State(st): St,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let route = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|m| m.as_str());
    let Some(ds) = crate::obs::ds_param(route, req.uri()) else {
        return next.run(req).await;
    };
    // A rename, delete or replication reseed must close/replace the dataset, so this
    // request cannot retain its handle. The catalog checks reservations and live handles
    // atomically.
    if route == Some("/$/datasets/{ds}/rename")
        || route == Some("/$/replication/{ds}/reseed")
        || (route == Some("/$/datasets/{ds}") && req.method() == axum::http::Method::DELETE)
    {
        // a dataset that is opening or failed to open cannot be renamed or deleted
        if let crate::state::Lookup::Unavailable(u) = st.lookup(&ds) {
            return unavailable_error(&ds, &u).into_response();
        }
        return next.run(req).await;
    }
    #[cfg(test)]
    algo::probe::event(req.extensions(), "restore");
    let checked = st
        .catalog
        .get_for_request(&ds)
        .map(|held| (st.get(&ds), held));
    match checked {
        // a dataset taken offline (Fuseki's `?state=offline`) refuses its services, not
        // the admin routes that name it
        Ok((Some(d), _))
            if d.offline.load(std::sync::atomic::Ordering::Relaxed)
                && route.is_some_and(|r| r.starts_with("/{ds}")) =>
        {
            fuseki::offline_response(&ds)
        }
        // a dataset that startup has not opened, or that failed to open, answers 503
        // (its readiness route reports the state itself)
        Ok((None, _))
            if route != Some("/$/ready/{ds}")
                && let crate::state::Lookup::Unavailable(u) = st.lookup(&ds) =>
        {
            unavailable_error(&ds, &u).into_response()
        }
        Ok(held) => {
            let resp = next.run(req).await;
            drop(held);
            resp
        }
        Err(task) => {
            let body = json!({
                "error": format!("dataset /{ds} is being restored (task {task})"),
                "code": "dataset-restoring",
            });
            let mut r = (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "5")],
                Json(body.clone()),
            )
                .into_response();
            r.extensions_mut().insert(ErrorJson(body));
            r
        }
    }
}

/// Put `requestId` into a response's [`ErrorJson`] body (also used by the auth layer,
/// which answers outside [`error_request_id`]).
pub(crate) fn add_request_id(resp: &mut Response, id: Option<String>) {
    let Some(ErrorJson(body)) = resp.extensions_mut().remove() else {
        return;
    };
    // the body of a failed query holds its plan, which is written and dropped by recursion
    let stack = plan_stack(&body);
    let write = move || {
        let mut body = body;
        let (Some(id), Some(obj)) = (id, body.as_object_mut()) else {
            return None;
        };
        obj.insert("requestId".into(), id.into());
        Some(serde_json::to_vec(&body).unwrap_or_default())
    };
    let bytes = match stack {
        Some(depth) => sparkles::sparql::depth::with_stack(depth, write),
        None => write(),
    };
    if let Some(bytes) = bytes {
        resp.headers_mut()
            .insert(header::CONTENT_LENGTH, bytes.len().into());
        *resp.body_mut() = axum::body::Body::from(bytes);
    }
}

pub(crate) fn err(status: StatusCode, msg: impl Into<String>) -> ApiError {
    ApiError(status, json!({ "error": msg.into() }))
}

/// An error with a machine-readable `code` next to its message.
pub(crate) fn err_code(status: StatusCode, code: &str, msg: impl Into<String>) -> ApiError {
    ApiError(status, json!({ "error": msg.into(), "code": code }))
}

/// An error with a JSON body of the caller's making (it must hold `error`).
pub(crate) fn err_body(status: StatusCode, body: J) -> ApiError {
    ApiError(status, body)
}

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        let msg = e.to_string();
        let status = match &e {
            Error::SparqlSyntax(_) | Error::Invalid(_) | Error::RdfParse(_) => {
                StatusCode::BAD_REQUEST
            }
            Error::Unsupported(_) => StatusCode::NOT_IMPLEMENTED,
            Error::Timeout => StatusCode::REQUEST_TIMEOUT,
            Error::Cancelled => StatusCode::SERVICE_UNAVAILABLE,
            Error::BudgetExceeded(b) if b.kind == BudgetKind::DecompressedBytes => {
                StatusCode::PAYLOAD_TOO_LARGE
            }
            // more memory than the whole pool: no retry can succeed
            Error::BudgetExceeded(b)
                if b.kind == BudgetKind::ServerMemory && b.requested > b.limit =>
            {
                StatusCode::INSUFFICIENT_STORAGE
            }
            // the server's query memory is in use: a retry can succeed
            Error::BudgetExceeded(b) if b.kind == BudgetKind::ServerMemory => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Error::BudgetExceeded(_) => StatusCode::INSUFFICIENT_STORAGE,
            Error::Poisoned | Error::WriterBusy | Error::TextUnavailable(_) => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Error::Service(_) => StatusCode::BAD_GATEWAY,
            Error::NotPermitted(_) | Error::ReadReplica { .. } | Error::Demoted => {
                StatusCode::FORBIDDEN
            }
            Error::StorageFull(_) => StatusCode::INSUFFICIENT_STORAGE,
            Error::NotFound(_) => StatusCode::NOT_FOUND,
            Error::HistoryGone(_) => StatusCode::GONE,
            Error::HistoryUnsupported(_) => StatusCode::NOT_IMPLEMENTED,
            Error::Conflict(_) | Error::Locked { .. } | Error::Diverged(_) => StatusCode::CONFLICT,
            Error::Rejected(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Error::GuardMissing(_) | Error::GateMissing(_) => StatusCode::NOT_IMPLEMENTED,
            Error::GateFailed(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Error::PreconditionFailed(_) => StatusCode::PRECONDITION_FAILED,
            Error::Patch(p) if p.kind == sparkles::patch::PatchErrorKind::PrevMismatch => {
                StatusCode::PRECONDITION_FAILED
            }
            Error::Patch(_) => StatusCode::BAD_REQUEST,
            Error::Branch(b) => {
                StatusCode::from_u16(b.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
            }
            Error::Managed(m) => {
                StatusCode::from_u16(m.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
            }
            Error::Component(c) if c.component == "views" => views::status(&c.code),
            // Manchester text that does not parse
            Error::Component(c) if c.component == "owl" => StatusCode::BAD_REQUEST,
            // query-time reasoning past a limit, or with rules it cannot evaluate
            Error::Component(c)
                if c.component == "reasoner"
                    && matches!(c.code.as_str(), "reasoning-budget" | "reasoning-rules") =>
            {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            // a strict classification whose answer would not be complete
            Error::Component(c) if c.component == "classifier" => StatusCode::UNPROCESSABLE_ENTITY,
            // a write handler answers a dry run with its preview before errors are mapped
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let body = match e {
            Error::SparqlSyntax(_) => syntax_error_body(&msg),
            Error::HistoryGone(g) => history::gone_body(&g),
            Error::Rejected(r) => return validation::rejection(&r),
            Error::HistoryUnsupported(_) => json!({ "error": msg, "code": "history-unsupported" }),
            Error::ReadReplica { .. } => json!({ "error": msg, "code": "read-replica" }),
            Error::Demoted => json!({ "error": msg, "code": "demoted" }),
            Error::Diverged(_) => json!({ "error": msg, "code": "diverged" }),
            Error::StorageFull(_) => json!({ "error": msg, "code": "storage-full" }),
            Error::PreconditionFailed(_) => json!({ "error": msg, "code": "precondition-failed" }),
            Error::Patch(p) => json!({ "error": msg, "code": p.kind.code() }),
            Error::Branch(b) => branches::error_body(&b),
            Error::GateFailed(v) => {
                json!({ "error": msg, "code": "gate-failed", "gate": v.to_json() })
            }
            Error::GateMissing(_) => json!({ "error": msg, "code": "gate-missing" }),
            Error::Managed(m) => json!({ "error": m.message, "code": m.code }),
            Error::Component(c) if c.component == "views" => {
                json!({ "error": c.message, "code": c.code })
            }
            Error::Conflict(_) if msg.starts_with("history-limit") => {
                json!({ "error": msg, "code": "history-limit" })
            }
            Error::BudgetExceeded(b) => json!({
                "error": msg,
                "budget": b.kind,
                "limit": b.limit,
                "requested": b.requested,
            }),
            Error::Component(c) if c.component == "reasoner" => {
                json!({ "error": msg, "code": c.code })
            }
            Error::Component(c) if c.component == "classifier" => {
                json!({ "error": msg, "code": c.code })
            }
            #[cfg(feature = "ontology")]
            Error::Component(c) if c.component == "owl" => c
                .source
                .as_ref()
                .and_then(|s| {
                    s.downcast_ref::<sparkles::handles::ontology::dl_query::ManchesterFailure>()
                })
                .map(|f| f.json())
                .unwrap_or_else(|| json!({ "error": msg, "code": c.code })),
            _ => json!({ "error": msg }),
        };
        ApiError(status, body)
    }
}

/// `{error, detail?, line?, column?}` for a SPARQL parse error. Parser messages look like
/// "SPARQL syntax error: error at 3:14: expected one of …" and the list of expected
/// tokens can run to several hundred characters, so `error` gets a short summary and
/// the full text goes to `detail`.
fn syntax_error_body(msg: &str) -> J {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?s)error at (\d+):(\d+):\s*(.*)").unwrap()
    });
    const MAX: usize = 160;
    let Some(c) = RE.captures(msg) else {
        return json!({ "error": msg });
    };
    let (line, column) = (
        c[1].parse::<u64>().unwrap_or(0),
        c[2].parse::<u64>().unwrap_or(0),
    );
    let rest = c[3].trim();
    let mut summary = format!("SPARQL syntax error at line {line}, column {column}: {rest}");
    let mut body = json!({ "line": line, "column": column });
    if summary.chars().count() > MAX {
        summary = summary
            .chars()
            .take(MAX)
            .collect::<String>()
            .trim_end()
            .to_string()
            + "…";
        body["detail"] = msg.into();
    }
    body["error"] = summary.into();
    body
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        match e.downcast::<Error>() {
            Ok(e) => e.into(),
            Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
        }
    }
}

pub(crate) type ApiResult<T = Response> = Result<T, ApiError>;

/// The dataset `name` itself, `main`, whatever branch the request chose.
pub(crate) fn main_dataset(st: &AppState, name: &str) -> ApiResult<Arc<Dataset>> {
    match st.lookup(name) {
        crate::state::Lookup::Open(ds) => Ok(ds),
        crate::state::Lookup::Unavailable(u) => Err(unavailable_error(name, &u)),
        crate::state::Lookup::Missing => Err(err(
            StatusCode::NOT_FOUND,
            format!("no such dataset: /{name}"),
        )),
    }
}

/// The dataset `name` on the branch the request chose, as [`dataset`] resolves it for
/// the handler, without recording it as the request's serving source. `None` when it
/// does not resolve, which the handler then reports. The auth layer resolves a stored
/// run's definition through it, so that admission reads the catalog the run reads.
pub(crate) fn selected_dataset(st: &AppState, name: &str) -> Option<Arc<Dataset>> {
    let crate::state::Lookup::Open(ds) = st.lookup(name) else {
        return None;
    };
    match branches::current() {
        Some(b) if b != sparkles::branch::MAIN => st.branch_dataset(&ds, &b).ok(),
        _ => Some(ds),
    }
}

pub(crate) fn dataset(st: &AppState, name: &str) -> ApiResult<Arc<Dataset>> {
    let ds = match st.lookup(name) {
        crate::state::Lookup::Open(ds) => ds,
        crate::state::Lookup::Unavailable(u) => return Err(unavailable_error(name, &u)),
        crate::state::Lookup::Missing => {
            return Err(err(
                StatusCode::NOT_FOUND,
                format!("no such dataset: /{name}"),
            ));
        }
    };
    // the branch the request chose (`?branch=`, `/{ds}@{branch}/…`)
    let ds = match branches::current() {
        Some(b) if b != sparkles::branch::MAIN => st.branch_dataset(&ds, &b)?,
        _ => ds,
    };
    branches::served(&ds);
    Ok(ds)
}

/// The `503` of a request to a dataset that is still opening (`dataset-opening`, with
/// `Retry-After`) or that failed to open (`dataset-failed`, with the failure's `kind`).
/// The reason itself names paths, so it is only in `GET /$/server` and `/$/ready` for
/// server administrators.
pub(crate) fn unavailable_error(name: &str, u: &crate::state::Unavailable) -> ApiError {
    match u {
        crate::state::Unavailable::Opening => err_code(
            StatusCode::SERVICE_UNAVAILABLE,
            "dataset-opening",
            format!("dataset /{name} is opening; retry later"),
        ),
        crate::state::Unavailable::Failed(r) => ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({
                "error": format!(
                    "dataset /{name} failed to open: {}",
                    crate::state::redacted_refusal(r.kind)
                ),
                "code": "dataset-failed",
                "kind": r.kind,
            }),
        ),
    }
}

/// Run `f` on a blocking thread, inside the request's span (so engine events carry the
/// request id and engine spans are its children). The thread holds the request's
/// concurrency permits until `f` returns, even when the client is gone, and runs on the
/// CPUs that request work goes to (see `cpus`).
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    let span = tracing::Span::current();
    let held = crate::ratelimit::hold();
    #[cfg(test)]
    let probe = algo::probe::current();
    tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        let _completion = probe.blocking.clone().map(algo::probe::Completion);
        let _held = held;
        #[cfg(test)]
        if let Some(gate) = probe.blocking {
            gate.wait();
        }
        crate::cpus::place_request();
        span.in_scope(f)
    })
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

// ------------------------------------------------------------------ params ------

#[derive(Clone, Default, Debug)]
pub(crate) struct Params(pub(crate) Vec<(String, String)>);

impl Params {
    /// No parameters, for a route whose options come from the server alone.
    pub(crate) fn empty() -> Params {
        Params(Vec::new())
    }

    pub(crate) fn from_query(uri: &Uri) -> Params {
        Params(
            uri.query()
                .map(|q| form_urlencoded::parse(q.as_bytes()).into_owned().collect())
                .unwrap_or_default(),
        )
    }
    fn extend_form(&mut self, body: &[u8]) {
        self.0.extend(form_urlencoded::parse(body).into_owned());
    }
    pub(crate) fn get(&self, k: &str) -> Option<&str> {
        self.0.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
    fn has(&self, k: &str) -> bool {
        self.0.iter().any(|(a, _)| a == k)
    }
    fn all(&self, k: &str) -> Vec<String> {
        self.0
            .iter()
            .filter(|(a, _)| a == k)
            .map(|(_, v)| v.clone())
            .collect()
    }
}

fn content_type(h: &HeaderMap) -> String {
    h.get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// Pick the best offer for an Accept header (q-values, wildcards).
pub(crate) fn negotiate(accept: &str, offers: &[&str]) -> Option<usize> {
    let mut best: Option<(f32, usize, usize)> = None; // (q, specificity, offer)
    for part in accept.split(',') {
        let mut it = part.split(';');
        let mt = it.next().unwrap_or("").trim().to_ascii_lowercase();
        let mut q = 1.0f32;
        for p in it {
            if let Some(v) = p.trim().strip_prefix("q=") {
                q = v.parse().unwrap_or(1.0);
            }
        }
        if q <= 0.0 {
            continue;
        }
        for (i, o) in offers.iter().enumerate() {
            let spec = if mt == *o {
                2
            } else if mt == "*/*" || (mt.ends_with("/*") && o.starts_with(&mt[..mt.len() - 1])) {
                0
            } else {
                continue;
            };
            let cand = (q, spec, i);
            if best.is_none_or(|b| {
                (cand.0, cand.1) > (b.0, b.1) || ((cand.0, cand.1) == (b.0, b.1) && cand.2 < b.2)
            }) {
                best = Some(cand);
            }
        }
    }
    best.map(|b| b.2)
}

/// The SELECT and ASK result formats offered, in order of preference. The last one,
/// Jena's SPARQL Results Thrift, is written for SELECT only ([`results_thrift`]).
const SOLUTION_OFFERS: [&str; 8] = [
    "application/sparql-results+json",
    "application/x-sparkles+json",
    "application/sparql-results+xml",
    "text/csv",
    "text/tab-separated-values",
    "application/json",
    "application/xml",
    jena_formats::RESULTS_THRIFT,
];

/// The response format parameter: `format`, or Fuseki's `output` or `results`.
fn format_param(params: &Params) -> Option<&str> {
    params
        .get("format")
        .or_else(|| params.get("output"))
        .or_else(|| params.get("results"))
}

fn solutions_format(params: &Params, headers: &HeaderMap) -> SolutionsFormat {
    // Fuseki's short name `sparql` is the XML format
    let named = format_param(params)
        .map(|f| {
            if f.eq_ignore_ascii_case("sparql") {
                "xml"
            } else {
                f
            }
        })
        .and_then(SolutionsFormat::from_name);
    if let Some(f) = named {
        return f;
    }
    match negotiate(accept_header(headers), &SOLUTION_OFFERS) {
        Some(1) => SolutionsFormat::Sparkles,
        Some(2) | Some(6) => SolutionsFormat::Xml,
        Some(3) => SolutionsFormat::Csv,
        Some(4) => SolutionsFormat::Tsv,
        _ => SolutionsFormat::Json,
    }
}

/// Whether SELECT results go out in SPARQL Results Thrift (`format=thrift`, or the
/// `Accept` header prefers it): what `RDFConnectionFuseki` asks for.
fn results_thrift(params: &Params, headers: &HeaderMap) -> bool {
    match format_param(params) {
        Some(f) => f == "thrift" || f == jena_formats::RESULTS_THRIFT,
        None => negotiate(accept_header(headers), &SOLUTION_OFFERS) == Some(7),
    }
}

fn accept_header(headers: &HeaderMap) -> &str {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("*/*")
}

/// The RDF syntax of a response: one oxrdfio writes, or one of Jena's
/// ([`jena_formats`]).
#[derive(Clone, Copy, Debug, PartialEq)]
enum OutFormat {
    Rdf(RdfFormat),
    Jena(jena_formats::JenaFormat),
}

impl OutFormat {
    fn format(self) -> results::Format {
        match self {
            OutFormat::Rdf(f) => results::Format::Rdf(f),
            OutFormat::Jena(j) => results::Format::Jena(j),
        }
    }

    fn file_extension(self) -> &'static str {
        match self {
            OutFormat::Rdf(f) => f.file_extension(),
            OutFormat::Jena(j) => j.file_extension(),
        }
    }

    fn media_type(self) -> &'static str {
        match self {
            OutFormat::Rdf(f) => results::rdf_media_type(f),
            OutFormat::Jena(j) => j.media_type(),
        }
    }
}

fn rdf_format(params: &Params, headers: &HeaderMap, quads: bool) -> OutFormat {
    use jena_formats::JenaFormat;
    if let Some(f) = format_param(params) {
        // Fuseki's short names for graphs, then Sparkles' and the media types
        let f = match f.to_ascii_lowercase().as_str() {
            "json" => "jsonld".to_string(),
            "text" => "turtle".to_string(),
            "n-quads" => "nquads".to_string(),
            other => other.to_string(),
        };
        if let Some(f) = results::rdf_format_from_name(&f) {
            return OutFormat::Rdf(f);
        }
        if let Some(j) = JenaFormat::from_media_type(&f) {
            return OutFormat::Jena(j);
        }
        match f.as_str() {
            "thrift" | "rdf-thrift" => return OutFormat::Jena(JenaFormat::Thrift),
            "protobuf" | "rdf-protobuf" => return OutFormat::Jena(JenaFormat::Protobuf),
            "json-rdf" | "rdfjson" | "rdf-json" if !quads => {
                return OutFormat::Jena(JenaFormat::RdfJson);
            }
            "trix" => return OutFormat::Jena(JenaFormat::TriX),
            _ => {}
        }
    }
    let offers: &[&str] = if quads {
        &[
            "application/trig",
            "application/n-quads",
            "application/ld+json",
            "text/plain",
            "application/rdf+thrift",
            "application/rdf+protobuf",
            "application/trix+xml",
            "application/trix",
        ]
    } else {
        &[
            "text/turtle",
            "application/n-triples",
            "application/ld+json",
            "application/rdf+xml",
            "application/trig",
            "application/n-quads",
            "text/plain",
            "application/rdf+thrift",
            "application/rdf+protobuf",
            "application/rdf+json",
            "application/trix+xml",
            "application/trix",
        ]
    };
    let picked = negotiate(accept_header(headers), offers).map(|i| offers[i]);
    if let Some(j) = picked.and_then(JenaFormat::from_media_type) {
        return OutFormat::Jena(j);
    }
    OutFormat::Rdf(
        picked
            .and_then(results::rdf_format_from_name)
            .unwrap_or(if quads {
                RdfFormat::TriG
            } else {
                RdfFormat::Turtle
            }),
    )
}

fn truthy(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "" | "true" | "1" | "yes" | "on"
    )
}

/// A positive `timeout` parameter in seconds (others are ignored).
fn timeout_secs(params: &Params) -> Option<Duration> {
    params
        .get("timeout")
        .and_then(|t| t.parse::<f64>().ok())
        .filter(|t| t.is_finite() && *t > 0.0)
        .and_then(|t| Duration::try_from_secs_f64(t).ok())
}

/// The `timeout` parameter of a query, capped at `--max-timeout`, else the server's
/// default.
pub(crate) fn timeout_param(st: &AppState, params: &Params) -> Duration {
    timeout_secs(params)
        .map(|t| st.limits.cap_timeout(t, Some(st.default_timeout)))
        .unwrap_or(st.default_timeout)
}

/// The `timeout` parameter of an update, capped at `--max-timeout`, else the server's
/// update timeout (none by default).
fn update_timeout(st: &AppState, params: &Params) -> Option<Duration> {
    timeout_secs(params)
        .map(|t| st.limits.cap_timeout(t, st.limits.update_timeout))
        .or(st.limits.update_timeout)
}

/// A cancellation flag and the guard that sets it when dropped: kept in a handler's
/// future, it stops the engine work of a request whose client disconnected.
/// A streamed response body that holds its request's cancel guard, so that the
/// producer keeps running while the body is read and stops once the body is dropped.
struct CancelBody {
    inner: axum::body::Body,
    _cancel: CancelOnDrop,
}

impl http_body::Body for CancelBody {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        std::pin::Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

pub(crate) fn cancel_on_drop() -> (Arc<AtomicBool>, CancelOnDrop) {
    let cancel = Arc::new(AtomicBool::new(false));
    (cancel.clone(), CancelOnDrop(cancel))
}

/// Options of a Graph Store write or an upload: write-time validation, the `timeout`
/// parameter (capped at `--max-timeout`, else `--update-timeout`), and cancellation
/// when the client disconnects (keep the returned guard in the handler's future). The
/// deadline starts with [`WriteDeadline::start`], once the body has been received.
pub(crate) fn body_write_options(
    st: &AppState,
    params: &Params,
    headers: &HeaderMap,
    p: Option<&Principal>,
) -> ApiResult<(WriteDeadline, CancelOnDrop)> {
    let timeout = update_timeout(st, params);
    let mut opts = validation::write_options(st, params, headers, None)?;
    opts.author = p.and_then(author);
    let (cancel, guard) = cancel_on_drop();
    opts.cancel = Some(cancel);
    Ok((WriteDeadline { opts, timeout }, guard))
}

pub(crate) fn dataset_write_precondition(
    headers: &HeaderMap,
    id: sparkles::commit::DatasetId,
) -> Option<sparkles::guard::Precondition> {
    conditional::write_precondition(headers, id, &Target::Dataset)
}

/// The author a write records in the change log: the authenticated caller (its
/// owner's identity for a minted token), none when authentication is off.
pub(crate) fn author(p: &Principal) -> Option<Arc<str>> {
    use crate::auth::Kind;
    if let Some(o) = &p.info.owner {
        return Some(o.log_name().into());
    }
    match p.kind {
        Kind::Local | Kind::Anonymous => None,
        k => Some(format!("{}:{}", k.as_str(), p.name).into()),
    }
}

/// Write options whose deadline is not set yet (see [`body_write_options`]).
pub(crate) struct WriteDeadline {
    opts: sparkles::guard::WriteOptions,
    timeout: Option<Duration>,
}

impl WriteDeadline {
    pub(crate) fn start(mut self) -> (sparkles::guard::WriteOptions, Option<Duration>) {
        self.opts.deadline = self.timeout.map(|t| std::time::Instant::now() + t);
        (self.opts, self.timeout)
    }
}

/// A `408` names the timeout that applied (`timeoutSeconds`).
pub(crate) fn with_timeout(mut e: ApiError, timeout: Option<Duration>) -> ApiError {
    if e.0 == StatusCode::REQUEST_TIMEOUT
        && let (Some(t), Some(o)) = (timeout, e.1.as_object_mut())
    {
        o.insert("timeoutSeconds".into(), t.as_secs_f64().into());
    }
    e
}

/// The options of a query request (see [`caller::request_options`]).
fn query_options(st: &AppState, ds: &Dataset, params: &Params) -> QueryOptions {
    caller::request_options(st, ds, params)
}

#[cfg(test)]
pub(super) fn query_options_for_test(st: &AppState, ds: &Dataset) -> (QueryOptions, CancelOnDrop) {
    let params = Params(Vec::new());
    let mut options = query_options(st, ds, &params);
    let (cancel, guard) = cancel_on_drop();
    options.cancel = Some(cancel);
    (options, guard)
}

/// The reasoning mode a request's `reasoning` parameter names. An unknown value reads
/// the dataset's materialized inferences, `false` reads the asserted data alone, and an
/// absent value is the dataset's query-time default (spec F17 §2.2), which is
/// materialized reasoning unless the dataset sets one.
pub(crate) fn reasoning_mode(ds: &Dataset, params: &Params) -> sparkles::reasoning::ReasoningMode {
    match params.get("reasoning") {
        Some(v) => sparkles::reasoning::ReasoningMode::from_param(Some(v)),
        None => ds.dataset.default_reasoning_mode(),
    }
}

/// The reading of errors in aggregates a request's `aggregate-errors` parameter names
/// (`jena`, `sparkles` or `spec`), `None` without one; any other value is refused.
pub(crate) fn aggregate_errors_param(
    params: &Params,
) -> ApiResult<Option<sparkles::sparql::AggregateErrors>> {
    params
        .get("aggregate-errors")
        .map(|v| {
            v.parse().map_err(|_| {
                err(
                    StatusCode::BAD_REQUEST,
                    "aggregate-errors must be jena, sparkles or spec",
                )
            })
        })
        .transpose()
}

/// Query-time reasoning a query asks for with `reasoning=demand` or `reasoning=auto`
/// (spec F17 §2.1): the reasoner of the dataset, with the profile `reasoningProfile`
/// names, else the dataset's query-time setting's or the last materialization's, and at
/// most `maxDerived` derived facts, else the setting's budget, never more than the
/// server's `--reason-max-derived`.
fn query_reasoning(
    st: &AppState,
    ds: &Dataset,
    params: &Params,
    opts: &mut QueryOptions,
) -> ApiResult<()> {
    let mode = reasoning_mode(ds, params);
    if mode.demand().is_none() {
        return Ok(());
    }
    let max = match params.get("maxDerived") {
        None => None,
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n > 0 => Some(n),
            _ => {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "maxDerived must be a positive integer",
                ));
            }
        },
    };
    let view = demand_view(st, ds, mode, params.get("reasoningProfile"), max)?;
    if let Some(view) = view {
        view.apply(opts);
    }
    Ok(())
}

/// The inferred data of a demand or auto `mode` (spec F17 §2.1), which the SPARQL
/// endpoints and the MCP query tools share: the reasoner of the dataset, with the
/// profile `profile` names, else the dataset's query-time setting's or the last
/// materialization's, and at most `max_derived` derived facts, else the setting's
/// budget, never more than the server's `--reason-max-derived`. `None` for the other
/// modes, which the caller's options already read.
pub(crate) fn demand_view(
    st: &AppState,
    ds: &Dataset,
    mode: sparkles::reasoning::ReasoningMode,
    profile: Option<&str>,
    max_derived: Option<usize>,
) -> ApiResult<Option<sparkles::reasoning::InferenceView>> {
    if mode.demand().is_none() {
        return Ok(None);
    }
    #[cfg(feature = "reasoning")]
    {
        use sparkles::reasoning::ReasoningMode;
        let profile = match profile {
            None => None,
            Some(p) => Some(p.parse::<sparkles_reasoner::Profile>().map_err(|e| {
                err_code(StatusCode::BAD_REQUEST, "reasoning-profile", e.to_string())
            })?),
        };
        let setting_max = ds
            .dataset
            .query_reasoning()
            .and_then(|s| s.budget.max_derived);
        let max = match max_derived {
            None => setting_max.map_or(st.reason_max_derived, |n| n.min(st.reason_max_derived)),
            Some(n) => n.min(st.reason_max_derived),
        };
        let demand = sparkles::reasoning::Demand {
            profile,
            max_derived: Some(max),
        };
        let mode = match mode {
            ReasoningMode::Auto(_) => ReasoningMode::Auto(demand),
            _ => ReasoningMode::Demand(demand),
        };
        Ok(Some(ds.dataset.inference_view(mode)?))
    }
    #[cfg(not(feature = "reasoning"))]
    {
        let _ = (st, ds, profile, max_derived);
        Err(err(
            StatusCode::NOT_IMPLEMENTED,
            "built without the `reasoning` feature",
        ))
    }
}

/// Add `Sparkles-Reasoning` to the response of a query that derived facts on demand.
pub(crate) fn with_reasoning(
    mut r: Response,
    applied: Option<&sparkles::sparql::reasoning::Applied>,
) -> Response {
    if let Some(a) = applied
        && let Some(h) = a.header()
        && let Ok(v) = header::HeaderValue::from_str(&h)
    {
        r.headers_mut().insert(SPARKLES_REASONING, v);
    }
    r
}

/// The response header that says what query-time reasoning derived (spec F17 §2.3).
pub(crate) const SPARKLES_REASONING: header::HeaderName =
    header::HeaderName::from_static("sparkles-reasoning");

// ------------------------------------------------------------------ SPARQL ------

async fn dataset_root(
    st: St,
    Path(name): Path<String>,
    p: Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Body,
) -> ApiResult {
    let mut params = Params::from_query(&uri);
    let ct = content_type(&headers);
    // the auth layer granted a form POST read access, since only its body tells a query
    // from an update: every other operation is re-checked here
    let form = method == Method::POST && ct == "application/x-www-form-urlencoded";
    let query = params.has("query") || ct == "application/sparql-query";
    let update = params.has("update") || ct == "application/sparql-update";
    // Fuseki dispatches a patch sent to the dataset by its content type
    if method == Method::POST && patch::is_patch_type(&ct) && !query && !update {
        return patch::apply(st, Path(name), p, uri, headers, body).await;
    }
    if !(form || query || update) {
        // a Graph Store request: its body streams
        return gsp(st, Path(name), p, method, uri, headers, body).await;
    }
    let l = &st.limits;
    let (limit, flag) = if query {
        (l.max_query_body_bytes, "--max-query-body-mb")
    } else if update {
        (l.max_update_body_bytes, "--max-update-body-mb")
    } else {
        // a query or an update, as the body will tell
        match (l.max_query_body_bytes, l.max_update_body_bytes) {
            (Some(q), Some(u)) if q > u => (Some(q), "--max-query-body-mb"),
            (Some(_), Some(u)) => (Some(u), "--max-update-body-mb"),
            _ => (None, ""),
        }
    };
    let body = read_body(body, limit, flag).await?;
    if form {
        params.extend_form(&body);
    }
    if params.has("query") || ct == "application/sparql-query" {
        if form && (body.len() as u64) > l.max_query_body_bytes.unwrap_or(u64::MAX) {
            return Err(err(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request body exceeds --max-query-body-mb",
            ));
        }
        // Form POSTs on `/{ds}` without URL `query=` defer `minCommit` / `at=commit:N`
        // waits until form decoding distinguishes queries from updates (P2-3).
        if form
            && !query
            && let Some(resp) =
                crate::replication::admin::enforce_min_commit_wait(&st, &name, &params, &headers)
                    .await
        {
            return Ok(resp);
        }
        return query_endpoint(st, Path(name), p, method, uri, headers, QueryBody(body)).await;
    }
    if params.has("update") || ct == "application/sparql-update" {
        // SPARQL 1.1 Protocol: updates only by POST
        if method != Method::POST {
            return Err(err(
                StatusCode::METHOD_NOT_ALLOWED,
                "use POST for SPARQL Update",
            ));
        }
        if let Some(denied) = crate::auth::dataset_denial(
            &st,
            &p,
            &headers,
            &name,
            Level::Write,
            crate::auth::Endpoint::Update,
        ) {
            return Ok(denied);
        }
        if let Some(fenced) = crate::replication::admin::check_write_fenced(&st, &name) {
            return Ok(fenced);
        }
        return update_endpoint(st, Path(name), p, uri, headers, UpdateBody(body)).await;
    }
    // a form with neither a query nor an update: refused as the write any other POST body
    // would be, and never taken for an RDF payload
    if let Some(denied) = crate::auth::dataset_denial(
        &st,
        &p,
        &headers,
        &name,
        Level::Write,
        crate::auth::Endpoint::Update,
    ) {
        return Ok(denied);
    }
    dataset(&st, &name)?;
    Err(err(
        StatusCode::BAD_REQUEST,
        "missing 'query' or 'update' parameter",
    ))
}

async fn query_endpoint(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    QueryBody(body): QueryBody,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    // a GET without a query that asks for RDF: the service description
    if let Some(format) = sd::requested(&method, &params, &headers) {
        return sd::describe(st, ds, p, headers, uri.path().to_string(), format).await;
    }
    let ct = content_type(&headers);
    let query = match (method.clone(), ct.as_str()) {
        (Method::POST, "application/sparql-query") => String::from_utf8_lossy(&body).into_owned(),
        (Method::POST, "application/x-www-form-urlencoded") => {
            params.extend_form(&body);
            params.get("query").unwrap_or_default().to_string()
        }
        (Method::GET | Method::HEAD | Method::POST, _) => {
            params.get("query").unwrap_or_default().to_string()
        }
        _ => return Err(err(StatusCode::METHOD_NOT_ALLOWED, "use GET or POST")),
    };
    if query.trim().is_empty() {
        if params.has("update") {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "SPARQL Update must be sent to the update endpoint",
            ));
        }
        return Err(err(StatusCode::BAD_REQUEST, "missing 'query' parameter"));
    }
    crate::obs::log_query_text(&query);
    run_query(st, ds, p, uri, headers, params, query, Default::default()).await
}

/// The query of the startup warm-up ([`crate::warm`]) on `ds`, run as `/{ds}/sparql`
/// runs a request from a local caller, without the layers in front of the handler.
pub(crate) async fn warm_up_query(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    uri: Uri,
    headers: HeaderMap,
    query: String,
) -> ApiResult {
    let params = Params::from_query(&uri);
    run_query(
        st,
        ds,
        Principal::local(),
        uri,
        headers,
        params,
        query,
        Default::default(),
    )
    .await
}

/// What the blocking part of a query gave: a materialized result, or a cursor that
/// automatic execution opened. The result stays unboxed: it is moved once, and every
/// eager query would pay for a box.
#[allow(clippy::large_enum_variant)]
enum Ran {
    Eager(sparkles::sparql::QueryResult),
    Cursor(Box<sparkles::sparql::QueryExecution>),
}

/// The eager trial of a text that [`inline::QuickQueries::claim_trial`] gave a request,
/// released when the last clone drops: the request's own once it has recorded the run, and
/// the blocking work's once that work has ended, even after its client left.
struct TrialClaim {
    key: u64,
    token: u64,
}

impl Drop for TrialClaim {
    fn drop(&mut self) {
        QUICK.end_trial(self.key, self.token);
    }
}

/// `opts` for runs that count as one request: a relative timeout becomes one deadline from
/// now, and the runs share one count of rows produced and one outbound budget. A timeout
/// too large for a deadline stays relative, so that the run refuses it as it would alone.
pub(crate) fn one_request(opts: &sparkles::sparql::QueryOptions) -> sparkles::sparql::QueryOptions {
    let mut shared = opts.clone();
    if let Some(timeout) = shared.timeout
        && let Some(deadline) = std::time::Instant::now().checked_add(timeout)
    {
        shared.timeout = None;
        shared.deadline = Some(shared.deadline.map_or(deadline, |d| d.min(deadline)));
    }
    shared.work.get_or_insert_with(Default::default);
    if shared.outbound_budget.is_none() {
        shared.outbound_budget = Some(sparkles::outbound::RequestBudget::new(&shared.outbound));
    }
    shared
}

/// Whether a run failed for want of query memory, the failure after which a cursor that
/// keeps to the budget may still answer.
fn outgrew_memory(e: &sparkles::Error) -> bool {
    matches!(e, sparkles::Error::BudgetExceeded(b)
        if matches!(b.kind, BudgetKind::Memory | BudgetKind::ServerMemory))
}

/// Run a query as `/{ds}/sparql` does: the request's budgets, graph view, result format
/// and history parameters, with `bindings` as initial bindings (stored queries).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_query(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    p: Principal,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    query: String,
    bindings: sparkles::stored::Bindings,
) -> ApiResult {
    let io = io_profile(&params, &p)?;
    let requested = match params.get("execution") {
        None => None,
        Some(name) => Some(sparkles::sparql::ExecutionMode::parse(name).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                "execution must be eager, streaming or auto",
            )
        })?),
    };
    let mut opts =
        CallerContext::for_caller(&st, &ds, &p).options(&params, crate::auth::Endpoint::Query);
    query_reasoning(&st, &ds, &params, &mut opts)?;
    opts.aggregate_errors = aggregate_errors_param(&params)?.or(opts.aggregate_errors);
    // budgets the request asked for, never above the server's
    let asked = budgets::Overrides::parse(&params)?;
    asked.apply(&mut opts);
    opts.describe = describe::request_options(&ds, &params)?;
    // a SERVICE call to this server runs in process, as this caller
    self_service::install(&st, &mut opts, &p);
    // a client that disconnects drops this future: the flag stops the query at its
    // next check
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    #[cfg(test)]
    {
        *algo::probe::current().cancel.lock() = Some(cancel.clone());
    }
    opts.cancel = Some(cancel);
    let limit = asked.result_limit(st.limits.max_result_bytes);
    let sfmt = solutions_format(&params, &headers);
    let thrift = results_thrift(&params, &headers);
    // Only the Sparkles formats carry the plan, in the answer or in the body of an error.
    // Any other answer leaves out the plan's patterns, which a plain query would
    // otherwise name for nobody (item 180).
    opts.no_plan_patterns = sfmt != SolutionsFormat::Sparkles && !params_wants_sparkles(&headers);
    // Automatic execution decides once the query is planned, and a plan it keeps eager
    // continues below exactly as an eager request does. The policy runs a request with
    // initial bindings eagerly without asking, since they rule out every automatic plan.
    let execution = sparkles::sparql::choose_execution(&sparkles::sparql::Consumer {
        requested,
        default: st.default_execution,
        initial_bindings: !bindings.initial.is_empty() || !bindings.lists.is_empty(),
        ..Default::default()
    })
    .map_err(|e| err(StatusCode::BAD_REQUEST, e.message()))?;
    let auto = execution == sparkles::sparql::ExecutionMode::Auto;
    if execution == sparkles::sparql::ExecutionMode::Streaming {
        let rdf_format = rdf_format(&params, &headers, false);
        let native_graph = params_wants_sparkles(&headers);
        opts.initial_bindings = bindings.initial;
        opts.list_bindings = bindings.lists;
        let prefixes = crate::settings::prefixes::bound(&st, &ds);
        return cursor::run(
            ds,
            cursor::Request {
                timeouts: stream_timeouts(&st),
                query,
                options: opts,
                params,
                uri,
                guard: _cancel_on_drop,
                limit,
                format: sfmt,
                thrift,
                rdf_format,
                native_graph,
                prefixes,
                io,
            },
        )
        .await;
    }
    let rfmt = rdf_format(&params, &headers, false);
    let send = params.get("send").and_then(|s| s.parse::<usize>().ok());
    let prefixes = crate::settings::prefixes::bound(&st, &ds);
    let with_extra = !opts.default_graph_extra.is_empty();
    let at = history::at_param(&params)?;
    let timeout = opts.timeout;
    // a query that was quick last time runs in place (see `inline`); past states are
    // resolved on the blocking pool, since opening one may read from disk
    let quick_key = if bindings.is_empty() {
        inline::QuickQueries::key(&ds.name, &query)
    } else {
        let mut parts: Vec<String> = bindings
            .initial
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        for (k, vs) in &bindings.lists {
            parts.push(format!(
                "{k}=[{}]",
                vs.iter()
                    .map(|v| v.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
        inline::QuickQueries::key(&ds.name, &format!("{query}\n{}", parts.join("\n")))
    };
    opts.initial_bindings = bindings.initial;
    opts.list_bindings = bindings.lists;
    // A graph-algorithm call can take milliseconds on a cached projection and much
    // longer after a commit, and work in place cannot stop when its client goes away.
    // The first run of a query decides from its parsed algebra whether it has a SERVICE
    // of the algorithm namespace, so a prefixed name counts like the full IRI, and a
    // query that does is never remembered as quick and so never runs in place.
    let history = if at.is_none() && inline::available() {
        QUICK.history(quick_key)
    } else {
        inline::History::Slow
    };
    let quick = match history {
        inline::History::Quick(execution) => Some(execution),
        inline::History::Unseen | inline::History::Slow | inline::History::TryEager => None,
    };
    // The first run of a text the server has not seen runs in place too when a timeout
    // bounds it, since the blocking pool costs a first request about 2 ms (see
    // `inline`). It cannot be cancelled when its client disconnects, only by its
    // timeout, and a slow run sends the text's later runs to the blocking pool.
    let first_run = history == inline::History::Unseen
        && timeout.is_some()
        && inline::first_run_in_place(&query)
        && inline::idle_for_first_run();
    let in_place = quick.is_some() || first_run;
    if first_run {
        // Until a run of the text ends quick and whole, it counts as slow, so a first run
        // that fails, stops early or fails to serialize sends the next runs to the pool,
        // and so does a concurrent request for the same text.
        QUICK.record(quick_key, f64::INFINITY);
    }
    // SELECT and graph queries retain their quick eager shortcut. ASK can be quick
    // because its native execution avoids eager candidate storage, so it must keep
    // automatic admission even when scheduled in place. A first run has no history, so
    // it keeps automatic execution as on the blocking pool.
    // A text whose automatic cursor answered whole but slowly runs eagerly once, on the
    // blocking pool, so that it settles in the faster mode (see `inline`). One request
    // claims the trial, and requests that overlap it keep automatic execution.
    // The claim ends when both this request and its blocking work are done, whether the
    // request answers, fails or its client leaves.
    let claim = if auto && history == inline::History::TryEager {
        QUICK.claim_trial(quick_key).map(|token| {
            Arc::new(TrialClaim {
                key: quick_key,
                token,
            })
        })
    } else {
        None
    };
    let trial = claim.is_some();
    let auto = auto
        && !trial
        && (first_run || !in_place || quick == Some(inline::QuickExecution::PreserveAuto));
    #[cfg(test)]
    let force_pool = {
        let probe = algo::probe::current();
        probe.completion.is_some() || probe.after_write.is_some()
    };
    #[cfg(not(test))]
    let force_pool = false;
    let (r, seq, resolved, t0, _began, cancel_guard, prefixes) = if auto || trial {
        let native_graph = params_wants_sparkles(&headers);
        let auto_req = cursor::AutoRequest {
            timeouts: stream_timeouts(&st),
            query,
            options: opts,
            at,
            params: &params,
            uri: &uri,
            guard: _cancel_on_drop,
            limit,
            format: sfmt,
            thrift,
            rdf_format: rfmt,
            native_graph,
            prefixes,
            io: io.clone(),
            quick_key,
            auto,
            trial,
            claim: claim.clone(),
        };
        let outcome = if in_place && !force_pool {
            inline::note_in_place(quick_key);
            cursor::run_in_place(ds.clone(), auto_req).await?
        } else {
            cursor::run_auto_pool(ds.clone(), auto_req).await?
        };
        match outcome {
            cursor::AutoOutcome::Responded(resp) => return Ok(resp),
            cursor::AutoOutcome::Eager {
                result,
                seq,
                resolved,
                t0,
                began,
                guard,
                prefixes,
            } => (result, seq, resolved, t0, began, guard, prefixes),
        }
    } else {
        // Eager execution (either explicit `execution=eager` or quick eager shortcut).
        let failed_plan = sfmt == SolutionsFormat::Sparkles;
        let run = {
            let ds = ds.clone();
            let claim = claim.clone();
            move || {
                let _claim = claim;
                let t = std::time::Instant::now();
                let t0 = crate::otel::start();
                let (snap, resolved) = history::snapshot_for(&ds, at.as_ref(), &opts)?;
                let seq = snap.commit;
                let ran = sparkles::sparql::query_with_plan(snap, &query, &opts);
                if let Err(f) = &ran
                    && outgrew_memory(&f.error)
                {
                    // a cursor that keeps to the budget stays the text's mode
                    QUICK.record_eager_failure(quick_key);
                }
                let r = match ran {
                    Ok(r) => r,
                    Err(f) => {
                        let mut e: ApiError = f.error.into();
                        if failed_plan
                            && let (Some(plan), Some(body)) = (f.plan, e.1.as_object_mut())
                        {
                            let value =
                                sparkles::sparql::depth::with_stack(plan.depth(), move || {
                                    serde_json::to_value(&plan).unwrap_or_default()
                                });
                            body.insert("plan".into(), value);
                            body.insert("commit".into(), seq.into());
                        }
                        return Err(e);
                    }
                };
                tracing::debug!(target: "sparkles::http", "query executed in {:?} ({} results)", t.elapsed(), r.len());
                Ok((r, seq, resolved, t0, t))
            }
        };
        let ran = if in_place {
            inline::note_in_place(quick_key);
            inline::run(run).and_then(|r| r)
        } else {
            blocking(run).await
        };
        if ran.is_err() {
            // a query that failed (a timeout, say) is not known to be quick any more
            QUICK.record(quick_key, f64::INFINITY);
        }
        let (r, seq, resolved, t0, began) = ran.map_err(|e| with_timeout(e, timeout))?;
        (r, seq, resolved, t0, began, _cancel_on_drop, prefixes)
    };
    let algorithmic = r.uses_algorithms();
    let metadata = r.clone();
    let derived = metadata.reasoning();
    let query_ms = r.timing.total_ms;
    let cells = r.len().saturating_mul(r.variables().len().max(3));
    let is_ask = r.kind == QueryKind::Ask;
    let is_graph = !matches!(r.kind, QueryKind::Select | QueryKind::Ask);
    let truncated = r.describe_truncated;
    let sparkles_doc =
        sfmt == SolutionsFormat::Sparkles && (!is_graph || params_wants_sparkles(&headers));
    if let Some(l) = limit
        && r.kind == QueryKind::Select
    {
        // refuse before serializing when even the smallest encoding is too large
        let rows = send.map_or(r.len(), |s| s.min(r.len()));
        let min = sfmt.min_bytes(rows, r.variables().len());
        if min > l {
            return Err(Error::BudgetExceeded(sparkles::Budget {
                kind: BudgetKind::ResultBytes,
                limit: l,
                requested: min,
            })
            .into());
        }
    }
    // SPARQL Results Thrift is written for SELECT; ASK falls back to the negotiated format
    let thrift = thrift && r.kind == QueryKind::Select && !sparkles_doc;
    let solutions_format = if thrift {
        results::Format::ResultsThrift
    } else {
        results::Format::Solutions(sfmt)
    };
    let ct: String = if sparkles_doc {
        SolutionsFormat::Sparkles.media_type().into()
    } else if is_graph {
        rfmt.media_type().into()
    } else if thrift {
        jena_formats::RESULTS_THRIFT.into()
    } else {
        sfmt.media_type().into()
    };
    // Fuseki's `force-accept`: the same body, labelled plain text (for browsers)
    let ct = if params.has("force-accept") {
        "text/plain; charset=utf-8".to_string()
    } else {
        ct
    };
    let report = RequestReport {
        operation: Some(Op::Query),
        rows: Some(r.len() as u64),
        mem_peak_bytes: Some(r.mem_peak_bytes),
        rows_produced: Some(r.rows_produced),
        timing: Some(r.timing.clone()),
        geo_work: crate::geo::plan_work(r.plan()),
        ..Default::default()
    };
    // The repeatable serializer owns and borrows the immutable result on each
    // attempt; a bounded trial can retry without cloning its tables.
    let dataset_id = ds.store.dataset_id().to_string();
    let attempted_ms = std::cell::Cell::new(0.0);
    // the rows the last attempt wrote whole, for the report of a body it stopped partway
    let sent_rows = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let rows_written = sent_rows.clone();
    // The retained answer decodes under the query's own cancel flag, so the request's
    // cancel guard must outlive the handler while a streamed body is written. The
    // response body holds it, so a client that leaves still cancels the writer.
    let write = move |w: &mut LimitedWriter<stream::SwitchWriter>| -> sparkles::Result<()> {
        let ts = std::time::Instant::now();
        let sent = results::RowCount::with_ledger(w.get_ref().ledger());
        let written = serialize_result(
            &r,
            w,
            sparkles_doc,
            is_graph,
            solutions_format,
            rfmt,
            send,
            &prefixes,
            seq,
            &dataset_id,
            io.as_deref(),
            &sent,
        );
        rows_written.store(sent.get(), std::sync::atomic::Ordering::Relaxed);
        // phase spans once serialization has ended (the request span is current here)
        attempted_ms.set(attempted_ms.get() + ts.elapsed().as_secs_f64() * 1000.0);
        if !w.get_ref().deferred() {
            crate::otel::query_done(t0, &r, attempted_ms.get());
        }
        written
    };
    // A streamed body is reported once it ends, as a cursor's is, so that a body that
    // the result-size budget or an error stopped partway is logged with its outcome and
    // the rows it holds instead of as a complete answer.
    let deferred = crate::obs::DeferredReport::default();
    let stream_report = deferred.clone();
    let streamed_base = report.clone();
    let on_stream_end = move |end: stream::StreamEnd| {
        stream_end_log("query", &end);
        let (outcome, budget) = end.outcome();
        // the same rule as the cursor route's, which a pre-commit failure never reaches
        // here today, since its error response is logged from its own report
        let rows = end.reported_rows(
            Some(sent_rows.load(std::sync::atomic::Ordering::Relaxed)),
            streamed_base.rows,
        );
        stream_report.producer_done(RequestReport {
            outcome,
            budget,
            rows,
            response_bytes: Some(end.bytes),
            serialize_ms: Some(end.serialize_ms),
            ..streamed_base
        });
    };
    // Try small answers in place; actual encoded bytes decide whether the answer
    // must switch to the blocking serializer, even with very few result cells.
    let body = if in_place && cells <= inline::QUICK_RESULT_CELLS {
        stream::serialize_quick_timed(limit, stream_timeouts(&st), write, on_stream_end).await
    } else {
        stream::serialize_timed(limit, stream_timeouts(&st), write, on_stream_end).await
    };
    // a run whose answer could not be written is not known to be quick any more
    let body = body.inspect_err(|_| QUICK.record(quick_key, f64::INFINITY))?;
    let abort = body.abort_handle();
    let (body, report, deferred) = match body {
        stream::Serialized::Whole { body, serialize_ms } => {
            let ms = if algorithmic {
                f64::INFINITY
            } else {
                query_ms + serialize_ms
            };
            if is_ask {
                QUICK.record_ask(quick_key, ms);
            } else {
                QUICK.record(quick_key, ms);
            }
            let report = RequestReport {
                response_bytes: Some(body.len() as u64),
                serialize_ms: Some(serialize_ms),
                ..report
            };
            (axum::body::Body::from(body), report, None)
        }
        stream::Serialized::Streamed(body) | stream::Serialized::Timed { body, .. } => {
            QUICK.record(quick_key, f64::INFINITY);
            let body = axum::body::Body::new(CancelBody {
                inner: body,
                _cancel: cancel_guard,
            });
            (body, report, Some(deferred))
        }
    };
    let mut resp = with_commit(
        ([(header::CONTENT_TYPE, ct)], body).into_response(),
        &ds,
        seq,
    );
    if truncated {
        resp.headers_mut().insert(
            describe::SPARKLES_DESCRIBE_TRUNCATED,
            header::HeaderValue::from_static("true"),
        );
    }
    let resp = history::history_headers(resp, resolved.as_ref(), &uri);
    let resp = with_reasoning(resp, derived);
    // freshness is reported for the live state only, and for a stale materialization
    // that `auto` read at a historical commit
    let mut resp = match &resolved {
        Some(r) if r.historical => with_historical_stale_read(resp, derived),
        _ => with_inferences(
            resp,
            &ds,
            with_extra && derived.as_ref().is_none_or(|a| a.reads_inferred()),
            seq,
        ),
    };
    if let Some(abort) = abort {
        resp.extensions_mut().insert(abort);
    }
    match deferred {
        Some(deferred) => {
            resp.extensions_mut().insert(deferred);
            Ok(resp)
        }
        None => Ok(report.attach(resp)),
    }
}

/// The I/O profile a request asked for with `profile=io`, started before the query is
/// parsed so that it covers the resolution of the query's constants. The profile counts the
/// reads of the whole process, so only a caller with the `metrics` permission may ask for it
/// (without authentication everyone has it), and any other value is refused. An eager
/// response drops the profile once its metadata is written, and a streaming one keeps it
/// until the body ends.
pub(crate) fn io_profile(
    params: &Params,
    p: &Principal,
) -> ApiResult<Option<Arc<sparkles::ioacct::Profile>>> {
    match params.get("profile") {
        None => Ok(None),
        Some("io") if p.has(crate::auth::ServerPerm::Metrics) => {
            Ok(Some(Arc::new(sparkles::ioacct::Profile::start())))
        }
        Some("io") => Err(err(
            StatusCode::FORBIDDEN,
            "profile=io requires the metrics permission",
        )),
        Some(_) => Err(err(StatusCode::BAD_REQUEST, "profile must be io")),
    }
}

/// Query texts whose last run was quick (see `inline`).
static QUICK: std::sync::LazyLock<inline::QuickQueries> =
    std::sync::LazyLock::new(Default::default);

/// Serialize a query result: the Sparkles JSON document, an RDF graph or solutions in
/// `solutions`, a SPARQL result format or SPARQL Results Thrift.
#[allow(clippy::too_many_arguments)]
fn serialize_result(
    r: &sparkles::sparql::QueryResult,
    w: &mut LimitedWriter<stream::SwitchWriter>,
    sparkles_doc: bool,
    is_graph: bool,
    solutions: results::Format,
    rfmt: OutFormat,
    send: Option<usize>,
    prefixes: &std::collections::BTreeMap<String, String>,
    seq: u64,
    dataset_id: &str,
    io: Option<&sparkles::ioacct::Profile>,
    sent: &results::RowCount,
) -> sparkles::Result<()> {
    let prefix_list: Vec<(String, String)>;
    let options = if sparkles_doc {
        results::WriteOptions {
            send,
            metadata: Some(results::NativeJsonMetadata {
                commit: seq,
                dataset_id,
                io,
            }),
            ..results::WriteOptions::new(
                results::Format::Solutions(SolutionsFormat::Sparkles),
                sent,
            )
        }
    } else if is_graph {
        prefix_list = prefixes
            .iter()
            .map(|(p, ns)| (p.clone(), ns.clone()))
            .collect();
        results::WriteOptions {
            prefixes: &prefix_list,
            ..results::WriteOptions::new(rfmt.format(), sent)
        }
    } else {
        results::WriteOptions {
            send,
            ..results::WriteOptions::new(solutions, sent)
        }
    };
    results::write(results::Source::Result(r), options, w).map(drop)
}

/// Log how a streamed response ended (its bytes are counted in the metrics).
fn stream_end_log(what: &str, end: &stream::StreamEnd) {
    let (bytes, ms) = (end.bytes, end.serialize_ms);
    match &end.error {
        None => {
            tracing::debug!(target: "sparkles::http", bytes, serialize_ms = ms, "{what} stream finished")
        }
        Some(_) if end.disconnected => {
            tracing::debug!(target: "sparkles::http", bytes, "{what} stream: client disconnected")
        }
        Some(e) => tracing::warn!(target: "sparkles::http", bytes, "{what} stream aborted: {e}"),
    }
}

fn params_wants_sparkles(h: &HeaderMap) -> bool {
    h.get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("application/x-sparkles+json"))
}

// ---------------------------------------------------------------- full-text ------

#[cfg(feature = "text")]
async fn text_status(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    Ok(Json(match ds.dataset.indexes().text().status() {
        Some(s) => serde_json::to_value(s).unwrap(),
        None => json!({ "enabled": false }),
    }))
}

/// `PUT /$/text/{ds}`: enable (or reconfigure) full-text search; the body is the
/// configuration (empty: defaults). The index is built in a background task.
#[cfg(feature = "text")]
async fn text_enable(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(body): AdminBody,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    let cfg: sparkles::text::TextConfig = if body.iter().all(u8::is_ascii_whitespace) {
        Default::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| {
            err(
                StatusCode::BAD_REQUEST,
                format!("invalid text configuration: {e}"),
            )
        })?
    };
    task_start_check(&st, Some("text-rebuild"), &name)?;
    let task = st.start_task("text-rebuild", &name, move |h| {
        h.progress(0.1, "building the full-text index");
        let s = ds.dataset.indexes().text().enable(cfg)?;
        Ok(format!("full-text index: {} documents", s.docs))
    });
    Ok((StatusCode::ACCEPTED, Json(task)).into_response())
}

#[cfg(feature = "text")]
async fn text_disable(State(st): St, Path(name): Path<String>) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    blocking(move || {
        ds.dataset.indexes().text().disable()?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

#[cfg(feature = "text")]
async fn text_rebuild(State(st): St, Path(name): Path<String>) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    if !ds.dataset.indexes().text().enabled() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "full-text search is not enabled",
        ));
    }
    task_start_check(&st, Some("text-rebuild"), &name)?;
    let task = st.start_task("text-rebuild", &name, move |h| {
        h.progress(0.1, "rebuilding the full-text index");
        let s = ds.dataset.indexes().text().rebuild()?;
        Ok(format!("full-text index: {} documents", s.docs))
    });
    Ok((StatusCode::ACCEPTED, Json(task)).into_response())
}

/// `GET` or `POST /{ds}/text?q=&predicate=&lang=&graph=&limit=&highlight=`: the best hits
/// of a `text:query`, each with its subject, score, literal, predicate and graph, and,
/// unless `highlight=false`, an HTML snippet of the literal with the matches in `<mark>`.
#[cfg(feature = "text")]
async fn text_search(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: Method,
    uri: Uri,
    QueryBody(body): QueryBody,
) -> ApiResult {
    use oxrdf::NamedNode;
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    if method == Method::POST {
        params.extend_form(&body);
    }
    let bad = |m: String| err(StatusCode::BAD_REQUEST, m);
    let q = params
        .get("q")
        .filter(|q| !q.trim().is_empty())
        .ok_or_else(|| bad("q: required".into()))?
        .to_string();
    let limit = match params.get("limit") {
        None => 20,
        Some(l) => match l.parse::<usize>() {
            Ok(n) if (1..=1000).contains(&n) => n,
            _ => return Err(bad("limit: between 1 and 1000".into())),
        },
    };
    let iri =
        |k: &str, v: &str| NamedNode::new(v).map_err(|_| bad(format!("{k}: {v:?} is not an IRI")));
    let predicates = params
        .all("predicate")
        .iter()
        .map(|v| iri("predicate", v))
        .collect::<ApiResult<Vec<NamedNode>>>()?;
    let lang = params.get("lang").map(str::to_string);
    if let Some(l) = &lang
        && (l.is_empty() || !l.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'))
    {
        return Err(bad(format!("lang: {l:?} is not a language tag")));
    }
    let graph = params.get("graph").map(|g| iri("graph", g)).transpose()?;
    let options =
        CallerContext::for_caller(&st, &ds, &p).options(&params, crate::auth::Endpoint::Query);
    let search = sparkles::handles::TextSearch {
        query: q,
        predicates,
        lang,
        graph,
        limit,
        highlight: params.get("highlight").is_none_or(truthy),
        options,
    };
    blocking(move || {
        let hits = ds.dataset.indexes().text().search(&search)?;
        let mut body = serde_json::to_value(&hits).unwrap_or_default();
        body["dataset"] = ds.name.clone().into();
        Ok(with_commit(Json(body).into_response(), &ds, hits.commit))
    })
    .await
}

/// The `text` option of `POST /$/datasets`: `true` (the defaults), a `TextConfig`, or
/// absent / `false` / `null` for none.
#[cfg(feature = "text")]
fn text_create_option(v: &J) -> ApiResult<Option<sparkles::text::TextConfig>> {
    match v {
        J::Null | J::Bool(false) => Ok(None),
        J::Bool(true) => Ok(Some(Default::default())),
        J::Object(_) => serde_json::from_value(v.clone()).map(Some).map_err(|e| {
            err(
                StatusCode::BAD_REQUEST,
                format!("invalid text configuration: {e}"),
            )
        }),
        _ => Err(err(
            StatusCode::BAD_REQUEST,
            "text must be true, false or a configuration object",
        )),
    }
}

/// Without the `text` feature, any request for full-text search is `501`.
#[cfg(not(feature = "text"))]
fn text_create_option(v: &J) -> ApiResult<Option<()>> {
    match v {
        J::Null | J::Bool(false) => Ok(None),
        J::Bool(true) | J::Object(_) => Err(sparkles::text::not_built().into()),
        _ => Err(err(
            StatusCode::BAD_REQUEST,
            "text must be true, false or a configuration object",
        )),
    }
}

#[cfg(not(feature = "text"))]
async fn text_search() -> ApiResult {
    Err(sparkles::text::not_built().into())
}

#[cfg(not(feature = "text"))]
async fn text_status() -> ApiResult<Json<J>> {
    Err(sparkles::text::not_built().into())
}
#[cfg(not(feature = "text"))]
async fn text_enable() -> ApiResult {
    Err(sparkles::text::not_built().into())
}
#[cfg(not(feature = "text"))]
async fn text_disable() -> ApiResult {
    Err(sparkles::text::not_built().into())
}
#[cfg(not(feature = "text"))]
async fn text_rebuild() -> ApiResult {
    Err(sparkles::text::not_built().into())
}

// ------------------------------------------------------------------ commits ------

/// Response header: the commit (`seq`) a response reflects.
const SPARKLES_COMMIT: &str = "sparkles-commit";
/// Response header: the dataset id that commit belongs to.
pub(crate) const SPARKLES_DATASET_ID: &str = "sparkles-dataset-id";

/// Add the commit headers to a response.
fn with_commit(mut r: Response, ds: &Dataset, seq: u64) -> Response {
    r.headers_mut().insert(SPARKLES_COMMIT, seq.into());
    branches::ServingSource::of(ds).attach(&mut r);
    r
}

/// The client asked for a commit receipt: `receipt=true`, or an `Accept` that names the
/// Sparkles media type (`*/*` does not count).
/// The `Sparkles-Commit-Message` of a request, or why it is invalid (MCP writes and
/// stored-query versions).
pub(crate) fn commit_message_header(h: &HeaderMap) -> Result<Option<Arc<str>>, String> {
    conditional::commit_message(h).map_err(|e| {
        e.1["error"]
            .as_str()
            .unwrap_or("invalid Sparkles-Commit-Message")
            .to_string()
    })
}

fn receipt_wanted(params: &Params, headers: &HeaderMap) -> bool {
    params.get("receipt").is_some_and(truthy) || params_wants_sparkles(headers)
}

/// A write response: `body` as JSON, plus the receipt members when asked for (as the
/// Sparkles media type), plus the commit headers.
/// The response to a write. `restricted`: the caller's grants cover only some graphs,
/// so the receipt leaves out the commit's quad counts and the guard's validation summary,
/// which cover every graph.
fn write_response(
    ds: &Dataset,
    status: StatusCode,
    body: Option<J>,
    receipt: &sparkles::commit::Receipt,
    wanted: bool,
    restricted: bool,
) -> Response {
    write_response_with_receipt_map(ds, status, body, receipt, None, wanted, restricted)
}

fn write_response_with_receipt_map(
    ds: &Dataset,
    status: StatusCode,
    body: Option<J>,
    receipt: &sparkles::commit::Receipt,
    receipt_override: Option<serde_json::Map<String, J>>,
    wanted: bool,
    restricted: bool,
) -> Response {
    crate::otel::commit(receipt);
    let validation = receipt.validation.clone().filter(|_| !restricted);
    let r = if wanted {
        let mut doc = body.unwrap_or_else(|| json!({}));
        if let Some(m) = doc.as_object_mut() {
            if let Some(rm) = receipt_override {
                m.extend(rm);
            } else if let Ok(J::Object(mut rm)) = serde_json::to_value(receipt) {
                if restricted {
                    rm.remove("validation");
                    if let Some(c) = rm.get_mut("commit") {
                        redact_commit_json(c);
                    }
                }
                m.insert("dataset".into(), ds.name.clone().into());
                m.extend(rm);
            }
        }
        let status = if status == StatusCode::NO_CONTENT {
            StatusCode::OK
        } else {
            status
        };
        (
            status,
            [(header::CONTENT_TYPE, SolutionsFormat::Sparkles.media_type())],
            doc.to_string(),
        )
            .into_response()
    } else {
        match body {
            Some(b) => (status, Json(b)).into_response(),
            None => status.into_response(),
        }
    };
    validation::with_validation(
        with_commit(r, ds, receipt.commit.seq),
        validation.as_deref(),
    )
}

/// Leave out of a commit's JSON what describes every graph of the dataset: its quad
/// counts, whether they are exact, whether it touched the default graph, and its change
/// digest (which could confirm a guess at a hidden change).
pub(crate) fn redact_commit_json(c: &mut J) {
    if let Some(m) = c.as_object_mut() {
        for k in [
            "inserted",
            "deleted",
            "quads",
            "exact",
            "digest",
            "defaultGraph",
        ] {
            m.remove(k);
        }
    }
}

/// An error of a write for a caller whose grants cover only some graphs: a refusal by
/// the write guard without its results, which can quote any graph.
pub(crate) fn write_error(e: Error, restricted: bool) -> ApiError {
    match e {
        Error::Rejected(r) if restricted => ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "error": "the write does not conform to the dataset's validation guard; nothing was committed",
                "head": r.head,
            }),
        ),
        Error::GuardMissing(_) if restricted => Error::GuardMissing(
            "the dataset requires a validation guard; contact a dataset administrator".into(),
        )
        .into(),
        e => e.into(),
    }
}

async fn list_commits(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult<Json<J>> {
    use sparkles::commit::CommitRange;
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let num = |k: &str| -> ApiResult<Option<u64>> {
        params
            .get(k)
            .map(|v| {
                v.parse::<u64>().map_err(|_| {
                    err(
                        StatusCode::BAD_REQUEST,
                        format!("invalid commit range: {k}={v}"),
                    )
                })
            })
            .transpose()
    };
    let limit = num("limit")?.unwrap_or(50);
    if limit == 0 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "invalid commit range: limit=0",
        ));
    }
    let limit = limit.min(1000) as usize;
    let range = match (num("before")?, num("after")?) {
        (Some(_), Some(_)) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "invalid commit range: use either before or after",
            ));
        }
        (Some(b), None) => CommitRange::Before(b),
        (None, Some(a)) => CommitRange::After(a),
        (None, None) => CommitRange::Latest,
    };
    let head = ds.store.head_commit();
    let page = ds.dataset.history().commits(range, limit);
    let next = match (range, page.commits.last()) {
        (CommitRange::After(_), Some(last)) if last.seq < head.seq => Some(format!(
            "/$/commits/{name}?after={}&limit={limit}",
            last.seq
        )),
        (CommitRange::Latest | CommitRange::Before(_), Some(last))
            if last.seq > page.first_retained =>
        {
            Some(format!(
                "/$/commits/{name}?before={}&limit={limit}",
                last.seq
            ))
        }
        _ => None,
    };
    let (oldest, reconstructable, mut commits) = history::commit_list_extras(&ds, &page.commits);
    // a persistent dataset's history follows its branch: the branch's own commits,
    // then those it shares with its upstream, each with the branch that made it
    let mut page = page;
    if ds.kind == DbType::Persistent {
        let main = ds.main().unwrap_or_else(|| ds.clone());
        let branch = ds.branch_name().to_string();
        let lineage = {
            let main = main.clone();
            blocking(move || Ok(main.store.branch_commits(&branch, range, limit)?)).await?
        };
        let mut by_owner: std::collections::HashMap<uuid::Uuid, (J, Vec<J>)> = Default::default();
        let mut list = Vec::with_capacity(lineage.len());
        for c in &lineage {
            let e = by_owner.entry(c.branch_id).or_insert_with(|| {
                let owner = match &c.branch {
                    Some(b) => st.branch_dataset(&main, b).ok(),
                    None => None,
                };
                match owner {
                    Some(o) => {
                        let (_, r, _) = history::commit_list_extras(&o, &[]);
                        (r, Vec::new())
                    }
                    None => (json!([]), Vec::new()),
                }
            });
            let inside = e.0.as_array().is_some_and(|rs| {
                rs.iter().any(|r| {
                    let a = r.get(0).and_then(J::as_u64).or_else(|| r["from"].as_u64());
                    let b = r.get(1).and_then(J::as_u64).or_else(|| r["to"].as_u64());
                    a.zip(b)
                        .is_some_and(|(a, b)| a <= c.commit.seq && c.commit.seq <= b)
                })
            });
            let mut j = json!(sparkles::commit::AnnotatedCommit {
                commit: &c.commit,
                annotation: c.annotation.as_ref(),
            });
            j["reconstructable"] = json!(inside);
            if c.branch_id == ds.store.branch_id()
                && let Some(own) = commits
                    .iter()
                    .find(|x| x["seq"].as_u64() == Some(c.commit.seq))
            {
                j["reconstructable"] = own["reconstructable"].clone();
                if let Some(s) = own.get("snapshots") {
                    j["snapshots"] = s.clone();
                }
            }
            j["branch"] = json!(c.branch);
            j["branchId"] = json!(c.branch_id);
            if let Some(m) = &c.merged_from {
                j["mergedFrom"] =
                    json!({ "branch": m.branch, "branchId": m.branch_id, "seq": m.seq });
            }
            if let Some(m) = &c.replayed_from {
                j["replayedFrom"] =
                    json!({ "branch": m.branch, "branchId": m.branch_id, "seq": m.seq });
            }
            list.push(j);
        }
        page.commits = lineage.iter().map(|c| c.commit).collect();
        commits = list;
    }
    let next = if ds.kind == DbType::Persistent {
        match (range, page.commits.last()) {
            (CommitRange::After(_), Some(last)) if last.seq < head.seq => Some(format!(
                "/$/commits/{name}?after={}&limit={limit}",
                last.seq
            )),
            (CommitRange::Latest | CommitRange::Before(_), Some(last))
                if last.seq > 0 && page.commits.len() >= limit =>
            {
                Some(format!(
                    "/$/commits/{name}?before={}&limit={limit}",
                    last.seq
                ))
            }
            _ => None,
        }
    } else {
        next
    };
    if p.restricted(&ds.name) {
        commits.iter_mut().for_each(redact_commit_json);
    }
    Ok(Json(json!({
        "dataset": name,
        "datasetId": ds.store.owner_dataset_id(),
        "head": head.seq,
        "firstRetained": page.first_retained,
        "complete": page.complete,
        "oldestReconstructable": oldest,
        "reconstructable": reconstructable,
        "commits": commits,
        "next": next,
    })))
}

async fn get_commit(
    State(st): St,
    Path((name, reference)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    use sparkles::handles::CommitRef;
    let ds = dataset(&st, &name)?;
    // `head`, `N` or `commit:N`: this route takes no commit IRIs
    let r = reference
        .parse::<CommitRef>()
        .ok()
        .filter(|r| !matches!(r, CommitRef::Iri(_)))
        .ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                format!("invalid commit reference '{reference}'"),
            )
        })?;
    let detail = match ds.dataset.history().commit(&r) {
        Ok(Some(d)) => d,
        Ok(None) => {
            // only a commit number after the head names no commit
            let seq = if let CommitRef::Seq(n) = r { n } else { 0 };
            let head = ds.store.head_commit().seq;
            return Err(err(
                StatusCode::NOT_FOUND,
                format!("no commit {seq} in dataset {name} (head is {head})"),
            ));
        }
        // the commit's metadata is no longer retained
        Err(Error::NotFound(m)) => return Err(err(StatusCode::GONE, m)),
        Err(e) => return Err(e.into()),
    };
    let mut commit = json!(detail);
    if p.restricted(&ds.name) {
        redact_commit_json(&mut commit);
    }
    Ok(Json(json!({
        "dataset": name,
        "datasetId": ds.store.owner_dataset_id(),
        "commit": commit,
    })))
}

async fn update_endpoint(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    UpdateBody(body): UpdateBody,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    let ct = content_type(&headers);
    let update = match ct.as_str() {
        "application/sparql-update" => String::from_utf8_lossy(&body).into_owned(),
        "application/x-www-form-urlencoded" => {
            params.extend_form(&body);
            params.get("update").unwrap_or_default().to_string()
        }
        _ => params.get("update").unwrap_or_default().to_string(),
    };
    history::reject_at(&params)?;
    if update.trim().is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "missing 'update' parameter"));
    }
    execute_update(st, ds, p, params, headers, update, |_| Ok(())).await
}

/// Run SPARQL Update `update` on `ds` for `p` as `/{ds}/update` does: the server's
/// outbound and file-load policy, the protocol's USING graphs, the update timeout and
/// budgets, the caller's graph view, in-process SERVICE, the write options of `params`
/// and `headers`, dry runs and the receipt. `adjust` changes the options last, as a stored
/// update binds its parameters.
pub(crate) async fn execute_update(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    p: Principal,
    params: Params,
    headers: HeaderMap,
    update: String,
    adjust: impl FnOnce(&mut QueryOptions) -> ApiResult<()>,
) -> ApiResult {
    crate::obs::log_query_text(&update);
    let mut opts = QueryOptions {
        allow_service: st.allow_service,
        outbound: st.outbound.clone(),
        file_loads: st.file_loads.clone(),
        // the protocol's USING and USING NAMED
        default_graph_uris: params.all("using-graph-uri"),
        named_graph_uris: params.all("using-named-graph-uri"),
        timeout: update_timeout(&st, &params),
        max_rows: Some(st.limits.max_rows),
        max_memory_bytes: st.limits.query_memory_bytes,
        max_rows_produced: st.limits.max_rows_produced,
        // the grant the request was admitted with. The dataset's pool serves a server
        // where admission did not run
        grant: crate::server_memory::current_grant(),
        pool: ds.dataset.query_options().pool,
        // the request's reading, else the dataset's
        aggregate_errors: aggregate_errors_param(&params)?,
        ..Default::default()
    };
    budgets::Overrides::parse(&params)?.apply(&mut opts);
    crate::auth::restrict(&mut opts, &p, &ds.name, crate::auth::Endpoint::Update);
    // a SERVICE call to this server in the update's WHERE runs in process, as this caller
    self_service::install(&st, &mut opts, &p);
    opts.write = validation::write_options(&st, &params, &headers, opts.timeout)?;
    opts.write.graphs = opts.graphs.clone();
    opts.write.author = author(&p);
    adjust(&mut opts)?;
    // a client that disconnects drops this future: the update stops at its next check
    // (or while it waits for the writer lock) and commits nothing
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    opts.cancel = Some(cancel.clone());
    opts.write.cancel = Some(cancel);
    let wanted = receipt_wanted(&params, &headers);
    let timeout = opts.timeout;
    let restricted = opts.graphs.is_some();
    let dry = opts
        .write
        .dry_run
        .as_ref()
        .map(|d| {
            dry_run::Request::for_write(
                &st,
                &headers,
                &params,
                d,
                restricted,
                Some(&p),
                &ds,
                &opts.write,
            )
        })
        .transpose()?;
    // the response to the update's result: a dry run's preview, its statistics, or the
    // write's error
    let finish =
        move |ds: &Dataset, r: Result<sparkles::sparql::update::UpdateStats, Error>| match (r, dry)
        {
            (Err(Error::DryRun(p)), Some(d)) => Ok(d.respond(ds, &p)),
            (r, _) => r
                .map_err(|e| write_error(e, restricted))
                .map(|stats| update_response(ds, stats, wanted, restricted)),
        };
    let run = |ds: &Dataset, update: &str, opts: &QueryOptions| {
        let t0 = crate::otel::start();
        let stats = sparkles::sparql::update::update_as(
            &ds.store,
            update,
            opts,
            sparkles::commit::CommitKind::Update,
        )?;
        crate::otel::update_done(t0, &stats);
        Ok(stats)
    };
    // a small update that only inserts or deletes data runs in place (see `inline`),
    // unless it would wait for another write or for write-time validation
    if update.len() <= inline::QUICK_UPDATE_BYTES
        && inline::available()
        && ds.store.guard().is_none()
        && sparkles::sparql::update::data_only(&update, &opts)
    {
        let mut now = opts.clone();
        now.write.no_wait = true;
        match inline::run(|| run(&ds, &update, &now)) {
            Ok(Err(Error::WriterBusy)) => {}
            Ok(r) => return finish(&ds, r).map_err(|e| with_timeout(e, timeout)),
            Err(e) => return Err(e),
        }
    }
    blocking(move || finish(&ds, run(&ds, &update, &opts)))
        .await
        .map_err(|e| with_timeout(e, timeout))
}

/// The response to a SPARQL Update: its statistics, and the receipt when `wanted`.
fn update_response(
    ds: &Dataset,
    stats: sparkles::sparql::update::UpdateStats,
    wanted: bool,
    restricted: bool,
) -> Response {
    let receipt = stats.commit.clone().expect("update receipts");
    let report = RequestReport {
        operation: Some(Op::Update),
        rows: Some(stats.inserted + stats.deleted),
        mem_peak_bytes: Some(stats.mem_peak_bytes),
        rows_produced: Some(stats.rows_produced),
        ..Default::default()
    };
    let body = serde_json::to_value(&stats).unwrap();
    report.attach(write_response(
        ds,
        StatusCode::OK,
        Some(body),
        &receipt,
        wanted,
        restricted,
    ))
}

async fn explain(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    QueryBody(body): QueryBody,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    let ct = content_type(&headers);
    let query = if method == Method::POST && ct == "application/sparql-query" {
        String::from_utf8_lossy(&body).into_owned()
    } else {
        if method == Method::POST {
            params.extend_form(&body);
        }
        params.get("query").unwrap_or_default().to_string()
    };
    let mut opts =
        CallerContext::for_caller(&st, &ds, &p).options(&params, crate::auth::Endpoint::Query);
    query_reasoning(&st, &ds, &params, &mut opts)?;
    opts.aggregate_errors = aggregate_errors_param(&params)?.or(opts.aggregate_errors);
    let at = history::at_param(&params)?;
    blocking(move || {
        let (snap, resolved) = history::snapshot_for(&ds, at.as_ref(), &opts)?;
        let seq = snap.commit;
        let (algebra, plan) = sparkles::sparql::explain(snap, &query, &opts)?;
        // the JSON value of a plan nests twice as deep as the plan, and writing and
        // dropping it recurse
        let body = sparkles::sparql::depth::with_stack(plan.depth(), move || {
            Json(json!({ "algebra": algebra, "plan": plan })).into_response()
        });
        let resp = with_commit(body, &ds, seq);
        Ok(history::history_headers(resp, resolved.as_ref(), &uri))
    })
    .await
}

// ------------------------------------------------------ Graph Store Protocol ------

/// Report of a write: its operation and the quads it changed.
fn write_report(op: Op, quads: u64) -> RequestReport {
    RequestReport {
        operation: Some(op),
        rows: Some(quads),
        ..Default::default()
    }
}

enum Target {
    Default,
    Named(String),
    /// Fuseki's `?graph=union`: the union of the named graphs, read-only
    Union,
    Dataset,
}

/// Whether the target is a guarded graph, which a view decides only against a snapshot.
fn target_is_guarded(t: &Target) -> bool {
    matches!(t, Target::Named(iri) if crate::graphrag::settings::is_guarded(iri))
}

fn gsp_target(params: &Params) -> Target {
    if params.has("default") {
        Target::Default
    } else if let Some(g) = params.get("graph") {
        if g == "default" || g == sparkles::sparql::ctx::DEFAULT_GRAPH_IRI {
            Target::Default
        } else if g == "union" || g == sparkles::sparql::ctx::UNION_GRAPH_IRI {
            Target::Union
        } else {
            Target::Named(g.to_string())
        }
    } else {
        Target::Dataset
    }
}

/// Request bodies up to this size are kept in memory; larger ones go to a temp file.
const SPOOL_AFTER: usize = 16 << 20;

/// A request body: in memory, or spooled to a temporary file that lives as long as this.
enum Spooled {
    Memory(Vec<u8>),
    File(tempfile::NamedTempFile),
}

impl Spooled {
    /// The body as an RDF source, and the temporary file to keep until it is read.
    fn into_source(
        self,
        format: impl Into<sparkles::io::RdfSyntax>,
        graph: Option<oxrdf::NamedNode>,
        max_decompressed: Option<u64>,
    ) -> (Source, Option<tempfile::NamedTempFile>) {
        match self {
            Spooled::Memory(b) => {
                let mut s = Source::from_bytes(b, format, graph);
                s.max_decompressed = max_decompressed;
                (s, None)
            }
            Spooled::File(f) => {
                let mut s = Source::from_bytes(Vec::new(), format, graph);
                s.data = sparkles::io::SourceData::File(f.path().to_path_buf());
                s.max_decompressed = max_decompressed;
                (s, Some(f))
            }
        }
    }
}

/// A request body that could not be read: 413 past the decompressed-size cap, else 400.
fn body_error(e: axum::Error) -> ApiError {
    if crate::compress::is_length_limit(&e) {
        err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "decompressed request body exceeds --max-decompressed-mb",
        )
    } else {
        err(StatusCode::BAD_REQUEST, e.to_string())
    }
}

/// Read a whole request body of at most `limit` bytes (`flag` names the setting): `413`
/// before more than that is held. This runs inside the decompression layer, so the
/// limit counts decompressed bytes.
async fn read_body(body: axum::body::Body, limit: Option<u64>, flag: &str) -> ApiResult<Bytes> {
    use futures_util::StreamExt;
    use http_body::Body as _;
    let max = limit.unwrap_or(u64::MAX);
    let too_large = || {
        let size = sparkles::error::human_bytes(max);
        err(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("request body exceeds {size} ({flag})"),
        )
    };
    // a declared length is refused before anything is read
    if body.size_hint().lower() > max {
        return Err(too_large());
    }
    let mut stream = body.into_data_stream();
    // A body that arrives in one frame, such as one the admission layer read ahead, is
    // kept as it is rather than copied, so that it is not held twice.
    let mut first: Option<Bytes> = None;
    let mut buf = Vec::new();
    let mut len = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(body_error)?;
        len += chunk.len() as u64;
        if len > max {
            return Err(too_large());
        }
        if buf.is_empty() && first.is_none() {
            first = Some(chunk);
            continue;
        }
        if let Some(f) = first.take() {
            buf.extend_from_slice(&f);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(first.unwrap_or_else(|| buf.into()))
}

/// Read an admin request body capped at the smaller of the route's own `cap` and the
/// server's `--max-admin-body-mb` limit, enforcing the ceiling on both declared lengths
/// and streamed chunks before buffering past it.
pub(crate) async fn read_admin_body_capped(
    body: axum::body::Body,
    limits: &crate::state::Limits,
    cap: u64,
    what: &str,
) -> ApiResult<Bytes> {
    match limits.max_admin_body_bytes {
        Some(admin) if admin <= cap => read_body(body, Some(admin), "--max-admin-body-mb").await,
        _ => read_body(body, Some(cap), what).await,
    }
}

/// Body extractors with the ceiling of their request class. Only the Graph Store and
/// upload endpoints stream bodies of any size.
macro_rules! limited_body {
    ($(#[$doc:meta])* $name:ident, $field:ident, $flag:literal) => {
        $(#[$doc])*
        pub(crate) struct $name(pub Bytes);

        impl axum::extract::FromRequest<Arc<AppState>> for $name {
            type Rejection = ApiError;

            async fn from_request(
                req: axum::extract::Request,
                st: &Arc<AppState>,
            ) -> Result<Self, ApiError> {
                read_body(req.into_body(), st.limits.$field, $flag)
                    .await
                    .map($name)
            }
        }
    };
}

limited_body!(
    /// A SPARQL query body (also `/{ds}/explain` and a `/{ds}/shacl` shapes graph).
    QueryBody,
    max_query_body_bytes,
    "--max-query-body-mb"
);
limited_body!(
    /// A SPARQL update body.
    UpdateBody,
    max_update_body_bytes,
    "--max-update-body-mb"
);
limited_body!(
    /// The body of an admin request (`/$/…`) or a prefix change.
    AdminBody,
    max_admin_body_bytes,
    "--max-admin-body-mb"
);

/// How often, in bytes written, a spooled body re-checks the free disk space.
const DISK_CHECK_EVERY: u64 = 64 << 20;

/// The ceilings of a streamed request body (Graph Store writes, uploads): its size
/// after decoding (`--max-upload-mb`), and the free space its temporary files leave on
/// disk (`--min-free-disk-mb`).
pub(crate) struct BodyBudget {
    max: Option<u64>,
    reserve: Option<u64>,
    read: u64,
    /// bytes written since the last free-space check (`None`: not checked yet)
    unchecked: Option<u64>,
}

impl BodyBudget {
    pub(crate) fn new(limits: &crate::state::Limits) -> BodyBudget {
        BodyBudget {
            max: limits.max_upload_bytes,
            reserve: limits.min_free_disk_bytes,
            read: 0,
            unchecked: None,
        }
    }

    /// Count `n` more bytes of the body: `413` past `--max-upload-mb`.
    pub(crate) fn read(&mut self, n: usize) -> ApiResult<()> {
        self.read += n as u64;
        match self.max {
            Some(max) if self.read > max => Err(err(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "request body exceeds {} (--max-upload-mb)",
                    sparkles::error::human_bytes(max)
                ),
            )),
            _ => Ok(()),
        }
    }

    /// Before writing `n` bytes to a file in `dir`: `507` when the free space there
    /// would come within [`DISK_CHECK_EVERY`] of the reserve. Checked on the first write
    /// and then every [`DISK_CHECK_EVERY`] bytes.
    pub(crate) fn disk(&mut self, dir: &std::path::Path, n: usize) -> ApiResult<()> {
        let Some(reserve) = self.reserve else {
            return Ok(());
        };
        let n = n as u64;
        if let Some(u) = self.unchecked
            && u + n < DISK_CHECK_EVERY
        {
            self.unchecked = Some(u + n);
            return Ok(());
        }
        let free = free_disk_bytes(dir)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if free < reserve.saturating_add(n).saturating_add(DISK_CHECK_EVERY) {
            let h = sparkles::error::human_bytes;
            return Err(err(
                StatusCode::INSUFFICIENT_STORAGE,
                format!(
                    "not enough free disk space to receive the request body ({} free, {} kept free by --min-free-disk-mb)",
                    h(free),
                    h(reserve)
                ),
            ));
        }
        self.unchecked = Some(n);
        Ok(())
    }
}

/// Free space for an unprivileged user on the file system of a directory.
use sparkles::disk::free_bytes as free_disk_bytes;

/// Read a request body, spooling it to a temporary file once it passes
/// [`SPOOL_AFTER`] bytes, so a large upload is never held in memory whole. Large
/// sources then take the bulk path, which parses them as a stream.
async fn spool(body: axum::body::Body, budget: &mut BodyBudget) -> ApiResult<Spooled> {
    spool_after(body, SPOOL_AFTER, budget).await
}

async fn spool_after(
    body: axum::body::Body,
    limit: usize,
    budget: &mut BodyBudget,
) -> ApiResult<Spooled> {
    use futures_util::StreamExt;
    use std::io::Write;
    let io = |e: std::io::Error| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    let tmp = std::env::temp_dir();
    let mut stream = body.into_data_stream();
    let mut buf = Vec::new();
    let mut file: Option<tempfile::NamedTempFile> = None;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(body_error)?;
        budget.read(chunk.len())?;
        match &mut file {
            Some(f) => {
                budget.disk(&tmp, chunk.len())?;
                f.write_all(&chunk).map_err(io)?
            }
            None => {
                buf.extend_from_slice(&chunk);
                if buf.len() > limit {
                    budget.disk(&tmp, buf.len())?;
                    let mut f = tempfile::Builder::new()
                        .prefix("sparkles-body-")
                        .tempfile_in(&tmp)
                        .map_err(io)?;
                    f.write_all(&buf).map_err(io)?;
                    buf = Vec::new();
                    file = Some(f);
                }
            }
        }
    }
    Ok(match file {
        Some(mut f) => {
            f.flush().map_err(io)?;
            Spooled::File(f)
        }
        None => Spooled::Memory(buf),
    })
}

/// A serializer of a Graph Store GET body: oxrdfio's, or one of Jena's syntaxes.
enum GraphOut<W: std::io::Write> {
    Rdf(Box<oxrdfio::WriterQuadSerializer<W>>),
    Jena(jena_formats::RdfWriter<W>),
    /// a writer that has finished
    Done,
}

impl<W: std::io::Write> GraphOut<W> {
    fn new(fmt: OutFormat, prefixes: std::collections::BTreeMap<String, String>, w: W) -> Self {
        match fmt {
            OutFormat::Rdf(f) => GraphOut::Rdf(Box::new(
                sparkles::io::with_prefixes(RdfSerializer::from_format(f), prefixes).for_writer(w),
            )),
            OutFormat::Jena(j) => GraphOut::Jena(jena_formats::RdfWriter::new(j, w)),
        }
    }

    fn triple(&mut self, t: oxrdf::Triple) -> sparkles::Result<()> {
        match self {
            GraphOut::Rdf(s) => s.serialize_triple(&t)?,
            GraphOut::Jena(s) => s.triple(&t)?,
            GraphOut::Done => {}
        }
        Ok(())
    }

    fn quad(&mut self, q: &oxrdf::Quad) -> sparkles::Result<()> {
        match self {
            GraphOut::Rdf(s) => s.serialize_quad(q)?,
            GraphOut::Jena(s) => s.quad(q)?,
            GraphOut::Done => {}
        }
        Ok(())
    }

    fn finish(&mut self) -> sparkles::Result<()> {
        match std::mem::replace(self, GraphOut::Done) {
            GraphOut::Rdf(s) => {
                s.finish()?;
            }
            GraphOut::Jena(s) => {
                s.finish()?;
            }
            GraphOut::Done => {}
        }
        Ok(())
    }
}

/// What a Graph Store GET exports.
#[derive(Clone, Copy)]
enum Export {
    /// one graph's triples
    Graph(Id),
    /// the triples of every named graph, each once (Fuseki's `?graph=union`)
    Union,
    /// every quad
    Dataset,
}

/// Graph Store GET body: the triples or quads `what` names, of one snapshot,
/// serialized while scanning (see [`stream`]) under the result-size budget. Returns the
/// body and, for a body returned whole, its bytes and quads.
async fn graph_body(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    snap: Arc<sparkles::store::Snapshot>,
    what: Export,
    fmt: OutFormat,
    view: Option<Arc<sparkles::access::GraphAccess>>,
) -> ApiResult<(axum::body::Body, Option<(u64, u64)>, Option<StreamAbort>)> {
    let quads = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counted = quads.clone();
    // an export reads every block once: keep the blocks queries use cached
    let snap = snap.without_cache_fill();
    let prefixes = crate::settings::prefixes::bound(&st, &ds);
    let write = move |w: &mut LimitedWriter<stream::SwitchWriter>| -> sparkles::Result<()> {
        let mut s = GraphOut::new(fmt, prefixes, w);
        let (perm, prefix) = match what {
            Export::Graph(g) => (Perm::Gspo, vec![g.0]),
            Export::Dataset => (Perm::Gspo, Vec::new()),
            // SPOG order: the copies of a triple in several graphs are adjacent
            Export::Union => (Perm::Spo, Vec::new()),
        };
        let mut n = 0u64;
        let mut last: Option<[u64; 3]> = None;
        // the whole dataset through a graph view: the quads of the graphs it reads
        let mut readable: std::collections::HashMap<u64, bool> = Default::default();
        let view = view.filter(|v| !v.reads_all());
        let mut write = |k: &[u64; 4]| -> sparkles::Result<()> {
            let quad = perm.to_quad(k);
            if let Some(v) = &view
                && !*readable
                    .entry(quad[3].0)
                    .or_insert_with(|| v.readable_id(&snap, quad[3]))
            {
                return Ok(());
            }
            if let Export::Union = what {
                let spo = [quad[0].0, quad[1].0, quad[2].0];
                if quad[3] == Id::DEFAULT_GRAPH || last == Some(spo) {
                    return Ok(());
                }
                last = Some(spo);
            }
            if let Some(q) = snap.quad_to_terms(&quad) {
                if let Export::Dataset = what {
                    s.quad(&q)?;
                } else {
                    s.triple(q.into())?;
                }
                n += 1;
            }
            Ok(())
        };
        // serialize while scanning: nothing but the current block is held
        snap.scan(perm, &prefix, |c| {
            match c {
                Chunk::Block(b, start, end) => {
                    for i in start..end {
                        write(&b.key(i))?;
                    }
                }
                Chunk::Row(k) => write(&k)?,
            }
            Ok(true)
        })?;
        counted.store(n, std::sync::atomic::Ordering::Relaxed);
        s.finish()?;
        Ok(())
    };
    let limit = st.limits.max_export_bytes;
    let timeouts = stream_timeouts(&st);
    let (name, st) = (ds.name.clone(), Arc::downgrade(&st));
    drop(ds);
    let body = stream::serialize_timed(limit, timeouts, write, move |end| {
        if let Some(st) = st.upgrade() {
            st.metrics
                .add_response_bytes(Some(&name), Op::Gsp, end.bytes);
        }
        stream_end_log("graph store", &end);
    })
    .await?;
    let abort = body.abort_handle();
    Ok(match body {
        stream::Serialized::Whole { body, .. } => {
            let whole = (
                body.len() as u64,
                quads.load(std::sync::atomic::Ordering::Relaxed),
            );
            (axum::body::Body::from(body), Some(whole), abort)
        }
        stream::Serialized::Streamed(body) | stream::Serialized::Timed { body, .. } => {
            (body, None, abort)
        }
    })
}

async fn gsp(
    st: St,
    name: Path<String>,
    p: Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Body,
) -> ApiResult {
    gsp_on(st, name, p, method, uri, headers, body, None).await
}

/// A Graph Store request on the graph `direct` names (direct naming), else on the
/// target its parameters name.
#[allow(clippy::too_many_arguments)]
async fn gsp_on(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Body,
    direct: Option<String>,
) -> ApiResult {
    // every write needs write access, whichever route (or fallthrough) led here
    if !matches!(method, Method::GET | Method::HEAD)
        && let Some(denied) = crate::auth::dataset_denial(
            &st,
            &p,
            &headers,
            &name,
            Level::Write,
            crate::auth::Endpoint::GspRw,
        )
    {
        return Ok(denied);
    }
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let target = match direct {
        Some(iri) => Target::Named(iri),
        None => gsp_target(&params),
    };
    if matches!(target, Target::Union) && !matches!(method, Method::GET | Method::HEAD) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "the union graph is read-only: name a graph, or the default graph",
        ));
    }
    let reads = matches!(method, Method::GET | Method::HEAD);
    let view = p.view(
        &name,
        if reads {
            crate::auth::Endpoint::GspR
        } else {
            crate::auth::Endpoint::GspRw
        },
    );
    let restricted = view.is_some();
    // a write to a graph outside the caller's write graphs is refused before the body is
    // read or the graph looked up
    if !reads && let Some(v) = &view {
        let ok = match &target {
            Target::Default => v.writable(None),
            Target::Named(iri) => v.writable_iri(iri),
            // replacing or clearing everything needs every graph; a POST of quads is
            // checked quad by quad
            Target::Dataset => method == Method::POST,
            Target::Union => false,
        };
        if !ok {
            let msg = match &target {
                Target::Default => format!("write access to the default graph of /{name} required"),
                Target::Named(iri) => format!("write access to graph <{iri}> of /{name} required"),
                Target::Dataset | Target::Union => {
                    format!("write access to every graph of /{name} required")
                }
            };
            return Ok(crate::auth::forbidden(&p, &msg));
        }
    }
    match method {
        Method::GET | Method::HEAD => {
            use crate::resources::export::{self, DatasetCut, Versions};
            let quads = matches!(target, Target::Dataset);
            let fmt = rdf_format(&params, &headers, quads);
            let head = method == Method::HEAD;
            // resolve the graph (or 404) before the response starts
            let at = history::at_param(&params)?;
            // without `at`, the resource is its own Memento TimeGate (RFC 7089)
            let datetime = match at {
                None => history::accept_datetime(&headers)?,
                Some(_) => None,
            };
            let opts = query_options(&st, &ds, &params);
            let hidden = |v: &Option<Arc<sparkles::access::GraphAccess>>, t: &Target| match (v, t) {
                (Some(v), Target::Default) => !v.read.default_graph(),
                (Some(v), Target::Named(iri)) => !v.read.allows_iri(iri),
                _ => false,
            };
            // a graph the caller cannot read answers like a missing one
            let missing = |t: &Target| match t {
                Target::Named(iri) => err(StatusCode::NOT_FOUND, format!("no such graph: <{iri}>")),
                _ => err(
                    StatusCode::NOT_FOUND,
                    format!(
                        "no such graph: <{}>",
                        sparkles::sparql::ctx::DEFAULT_GRAPH_IRI
                    ),
                ),
            };
            if hidden(&view, &target) && !target_is_guarded(&target) {
                return Err(missing(&target));
            }
            let policy = export::requested_policy(st.license_policy, &headers);
            let (cancel, _cancel_guard) = cancel_on_drop();
            let (snap, what, resolved, view, warning) = blocking({
                let st = st.clone();
                let ds = ds.clone();
                let read_view = view.clone();
                move || {
                    let at = match datetime {
                        Some(ms) => Some(history::negotiate_datetime(&ds, ms)?),
                        None => at,
                    };
                    let (snap, resolved) = history::snapshot_for(&ds, at.as_ref(), &opts)?;
                    // guarded graphs are decided against the snapshot read (C22 §6.3)
                    let read_view = read_view.map(|v| v.bound(&snap));
                    if hidden(&read_view, &target) {
                        return Err(missing(&target));
                    }
                    let view = read_view.clone();
                    // protections of triples: the graph as the caller sees it, and a
                    // graph whose every quad is hidden answers like a missing one
                    let snap = match &read_view {
                        Some(v) => v.masked(&snap)?,
                        None => snap,
                    };
                    let what = match &target {
                        Target::Default => Export::Graph(Id::DEFAULT_GRAPH),
                        Target::Named(iri) => Export::Graph(
                            snap.lookup_iri(iri)
                                .filter(|g| snap.count(Perm::Gspo, &[g.0]).unwrap_or(0) > 0)
                                .ok_or_else(|| {
                                    err(StatusCode::NOT_FOUND, format!("no such graph: <{iri}>"))
                                })?,
                        ),
                        Target::Union => Export::Union,
                        Target::Dataset => Export::Dataset,
                    };
                    let main = ds.main();
                    let cut = DatasetCut {
                        name: &ds.name,
                        main: &main.as_deref().unwrap_or(&ds).store,
                        selected: &ds.store,
                        commit: snap.commit,
                        versions: if resolved.as_ref().is_some_and(|r| r.historical) {
                            Versions::Historical
                        } else {
                            Versions::Current
                        },
                    };
                    let selected = match &what {
                        Export::Graph(target) => {
                            export::GraphSelection::Only(std::slice::from_ref(target))
                        }
                        Export::Union => export::GraphSelection::Named,
                        Export::Dataset => export::GraphSelection::All,
                    };
                    let target_graphs =
                        export::selection_graph_count(&snap, view.as_deref(), selected)?;
                    let control = export::CheckControl {
                        cancel: Some(&cancel),
                        deadline: opts
                            .deadline
                            .or_else(|| opts.timeout.map(|t| std::time::Instant::now() + t)),
                    };
                    let mut includes = export::snapshot_coverage(&snap, view.as_deref(), selected);
                    let catalog = export::read(&st.resources);
                    let blocked = cut.blocked_with(
                        &st.resources,
                        catalog.as_deref(),
                        &mut includes,
                        target_graphs,
                        control,
                    )?;
                    let warning = export::http(policy, blocked, "graph-store")?;
                    drop(includes);
                    Ok((snap, what, resolved, view, warning))
                }
            })
            .await?;
            let seq = snap.commit;
            let ct = [(header::CONTENT_TYPE, fmt.media_type())];
            let mut report = RequestReport {
                operation: Some(Op::Gsp),
                ..Default::default()
            };
            let id = ds.store.dataset_id();
            let tag = conditional::etag(id, seq, fmt.file_extension());
            let negotiated = format_param(&params).is_none();
            let resp = match conditional::check_read(&headers, id, seq, &tag)? {
                conditional::ReadOutcome::NotModified => conditional::not_modified(&tag),
                conditional::ReadOutcome::Send if head => ct.into_response(),
                conditional::ReadOutcome::Send => {
                    let (body, whole, abort) =
                        graph_body(st.clone(), ds.clone(), snap, what, fmt, view.clone()).await?;
                    if let Some((bytes, quads)) = whole {
                        report.response_bytes = Some(bytes);
                        report.rows = Some(quads);
                    }
                    let mut response = (ct, body).into_response();
                    if let Some(abort) = abort {
                        response.extensions_mut().insert(abort);
                    }
                    response
                }
            };
            let mut resp = with_commit(conditional::with_etag(resp, &tag, negotiated), &ds, seq);
            resp.headers_mut().append(
                header::VARY,
                header::HeaderValue::from_static(export::POLICY_HEADER),
            );
            let resp = match (&resolved, datetime) {
                (Some(r), Some(_)) => history::memento_headers(resp, r, &uri),
                (None, _) => {
                    let mut resp = resp;
                    resp.headers_mut().append(
                        header::VARY,
                        header::HeaderValue::from_static("accept-datetime"),
                    );
                    resp
                }
                (Some(_), None) => history::history_headers(resp, resolved.as_ref(), &uri),
            };
            Ok(report.attach(warning.response(resp)))
        }
        // a CSV or TSV table, mapped into the graph (F19 §2.3)
        Method::PUT | Method::POST | Method::DELETE
            if gsp_csv::is_table(&content_type(&headers)).is_some() =>
        {
            let kind = gsp_csv::is_table(&content_type(&headers)).expect("checked");
            gsp_csv::write(
                st.clone(),
                ds,
                &p,
                method,
                params,
                headers,
                body,
                target,
                view,
                kind,
            )
            .await
        }
        Method::PUT | Method::POST => {
            if st.read_only {
                return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
            }
            history::reject_at(&params)?;
            let ct = content_type(&headers);
            // Jena's RDF Thrift, RDF Protobuf, RDF/JSON and TriX are read from the body
            // as the W3C syntaxes are
            let format: sparkles::io::RdfSyntax =
                match jena_formats::JenaFormat::from_media_type(&ct) {
                    Some(j) => j.into(),
                    // an OWL 2 functional-style document is read as the triples its
                    // axioms map to
                    None if ct == sparkles::io::OFN_MEDIA_TYPE => {
                        sparkles::io::RdfSyntax::OwlFunctional
                    }
                    None => sparkles::io::format_for_media_type(
                        headers
                            .get(header::CONTENT_TYPE)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or(&ct),
                    )
                    .or_else(|| params.get("format").and_then(results::rdf_format_from_name))
                    .ok_or_else(|| {
                        err(
                            StatusCode::UNSUPPORTED_MEDIA_TYPE,
                            format!("unsupported content type '{ct}'"),
                        )
                    })?
                    .into(),
                };
            let replace = method == Method::PUT;
            let wanted = receipt_wanted(&params, &headers);
            let (mut wopts, _cancel_on_drop) =
                body_write_options(&st, &params, &headers, Some(&p))?;
            wopts.opts.precondition =
                conditional::write_precondition(&headers, ds.store.dataset_id(), &target);
            wopts.opts.graphs = view.clone();
            let dry = wopts
                .opts
                .dry_run
                .as_ref()
                .map(|d| {
                    dry_run::Request::for_write(
                        &st,
                        &headers,
                        &params,
                        d,
                        restricted,
                        Some(&p),
                        &ds,
                        &wopts.opts,
                    )
                })
                .transpose()?;
            let body = spool(body, &mut BodyBudget::new(&st.limits)).await?;
            let (wopts, timeout) = wopts.start();
            let dry = dry.map(|request| request.started(&wopts));
            blocking(move || {
                let graph = match &target {
                    Target::Named(iri) => Some(
                        oxrdf::NamedNode::new(iri.clone())
                            .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?,
                    ),
                    _ => None,
                };
                let (mut src, _spooled) =
                    body.into_source(format, graph.clone(), st.limits.max_decompressed_bytes);
                // a body for one graph, which Jena's syntaxes refuse to find graphs in
                src.triples_only = !matches!(target, Target::Dataset);
                use sparkles::commit::CommitKind;
                let (count, receipt) = if replace {
                    // parse first, then clear and insert atomically
                    let t = match graph {
                        Some(g) => ReplaceTarget::Named(g),
                        None if matches!(target, Target::Dataset) => ReplaceTarget::All,
                        None => ReplaceTarget::Default,
                    };
                    match (
                        ds.store.replace_with(t, &[src], CommitKind::GspPut, &wopts),
                        dry,
                    ) {
                        (Err(Error::DryRun(p)), Some(d)) => return Ok(d.respond(&ds, &p)),
                        (r, _) => r.map_err(|e| write_error(e, restricted))?,
                    }
                } else {
                    let r = match (ds.store.load_with(&[src], CommitKind::GspPost, &wopts), dry) {
                        (Err(Error::DryRun(p)), Some(d)) => return Ok(d.respond(&ds, &p)),
                        (r, _) => r.map_err(|e| write_error(e, restricted))?,
                    };
                    (if r.committed { r.commit.inserted } else { 0 }, r)
                };
                let status = if replace {
                    StatusCode::OK
                } else {
                    StatusCode::CREATED
                };
                let body = json!({ "count": count, "tripleCount": count, "quadCount": count });
                Ok(write_report(Op::Gsp, count).attach(write_response(
                    &ds,
                    status,
                    Some(body),
                    &receipt,
                    wanted,
                    restricted,
                )))
            })
            .await
            .map_err(|e| with_timeout(e, timeout))
        }
        Method::DELETE => {
            if st.read_only {
                return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
            }
            history::reject_at(&params)?;
            let wanted = receipt_wanted(&params, &headers);
            let (mut wopts, _cancel_on_drop) =
                body_write_options(&st, &params, &headers, Some(&p))?;
            wopts.opts.precondition =
                conditional::write_precondition(&headers, ds.store.dataset_id(), &target);
            wopts.opts.graphs = view.clone();
            let dry = wopts
                .opts
                .dry_run
                .as_ref()
                .map(|d| {
                    dry_run::Request::for_write(
                        &st,
                        &headers,
                        &params,
                        d,
                        restricted,
                        Some(&p),
                        &ds,
                        &wopts.opts,
                    )
                })
                .transpose()?;
            let (wopts, timeout) = wopts.start();
            let dry = dry.map(|request| request.started(&wopts));
            // the admitted grant, read on the request's task before the blocking thread
            let grant = crate::server_memory::current_grant();
            blocking(move || {
                let snap = ds.store.snapshot();
                let clear = match &target {
                    Target::Default => "CLEAR DEFAULT".to_string(),
                    Target::Named(iri) => {
                        let exists = snap
                            .lookup_iri(iri)
                            .is_some_and(|g| snap.count(Perm::Gspo, &[g.0]).unwrap_or(0) > 0);
                        if !exists {
                            return Err(err(
                                StatusCode::NOT_FOUND,
                                format!("no such graph: <{iri}>"),
                            ));
                        }
                        format!("CLEAR GRAPH <{iri}>")
                    }
                    Target::Dataset => "CLEAR ALL".to_string(),
                    Target::Union => unreachable!("refused above"),
                };
                let stats = match (
                    sparkles::sparql::update::update_as(
                        &ds.store,
                        &clear,
                        &QueryOptions {
                            timeout,
                            cancel: wopts.cancel.clone(),
                            graphs: wopts.graphs.clone(),
                            write: wopts,
                            grant,
                            ..Default::default()
                        },
                        sparkles::commit::CommitKind::GspDelete,
                    ),
                    dry,
                ) {
                    (Err(Error::DryRun(p)), Some(d)) => return Ok(d.respond(&ds, &p)),
                    (r, _) => r.map_err(|e| write_error(e, restricted))?,
                };
                let receipt = stats.commit.clone().expect("update receipts");
                Ok(write_report(Op::Gsp, stats.deleted).attach(write_response(
                    &ds,
                    StatusCode::NO_CONTENT,
                    None,
                    &receipt,
                    wanted,
                    restricted,
                )))
            })
            .await
            .map_err(|e| with_timeout(e, timeout))
        }
        _ => Err(err(StatusCode::METHOD_NOT_ALLOWED, "unsupported method")),
    }
}

async fn upload(
    State(st): St,
    Path(name): Path<String>,
    headers: HeaderMap,
    uri: Uri,
    request: axum::extract::Request,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    history::reject_at(&params)?;
    let wanted = receipt_wanted(&params, &headers);
    let (mut wopts, _cancel_on_drop) = body_write_options(
        &st,
        &params,
        &headers,
        request.extensions().get::<Principal>(),
    )?;
    // each quad must land in a graph the caller may write
    wopts.opts.graphs = request
        .extensions()
        .get::<Principal>()
        .and_then(|p| p.view(&name, crate::auth::Endpoint::Upload));
    let restricted = wopts.opts.graphs.is_some();
    // `If-Match` names the head the upload expects, as on a Graph Store write: a
    // template that read the dataset (`lookup=true`) then commits only on that state
    wopts.opts.precondition =
        conditional::write_precondition(&headers, ds.store.dataset_id(), &Target::Dataset);
    // a template's lookups read what the caller may read
    let lookup_grants = wopts.opts.graphs.clone();
    let dry = wopts
        .opts
        .dry_run
        .as_ref()
        .map(|d| {
            dry_run::Request::for_write(
                &st,
                &headers,
                &params,
                d,
                restricted,
                request.extensions().get::<Principal>(),
                &ds,
                &wopts.opts,
            )
        })
        .transpose()?;
    let ct = content_type(&headers);
    let tmp = tempfile::Builder::new()
        .prefix("sparkles-upload-")
        .tempdir()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    let mut plain_format = None;
    let mut graph: Option<String> = params.get("graph").map(str::to_string);
    let mut budget = BodyBudget::new(&st.limits);
    // a CSVW mapping or CONSTRUCT template for the upload's CSV and TSV files
    let mut mappings = tabular::Mappings::default();
    if ct == "multipart/form-data" {
        use axum::extract::FromRequest;
        // the route's body limit (`--max-upload-mb`) applies to the whole stream too
        let mp_err = |e: axum::extract::multipart::MultipartError| err(e.status(), e.body_text());
        let mut mp = Multipart::from_request(request, &())
            .await
            .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
        while let Some(mut field) = mp.next_field().await.map_err(mp_err)? {
            match field.name() {
                Some("graph") => {
                    let mut g = Vec::new();
                    while let Some(chunk) = field.chunk().await.map_err(mp_err)? {
                        budget.read(chunk.len())?;
                        g.extend_from_slice(&chunk);
                        if g.len() > 64 << 10 {
                            return Err(err(StatusCode::BAD_REQUEST, "graph field too long"));
                        }
                    }
                    let g = String::from_utf8(g)
                        .map_err(|_| err(StatusCode::BAD_REQUEST, "graph field is not UTF-8"))?;
                    if !g.trim().is_empty() {
                        graph = Some(g.trim().to_string());
                    }
                }
                Some("mapping") => {
                    mappings.mapping =
                        Some(tabular::read_part(&mut field, &mut budget, "mapping").await?);
                }
                Some("template") => {
                    mappings.template =
                        Some(tabular::read_part(&mut field, &mut budget, "template").await?);
                }
                _ => {
                    let fname = field.file_name().unwrap_or("upload.ttl").to_string();
                    let fname = std::path::Path::new(&fname)
                        .file_name()
                        .map(|f| f.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "upload.ttl".into());
                    // copied chunk by chunk: an upload is never held in memory whole
                    let path = tmp.path().join(format!("{}-{fname}", files.len()));
                    let io =
                        |e: std::io::Error| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
                    let mut out =
                        std::io::BufWriter::new(std::fs::File::create(&path).map_err(io)?);
                    while let Some(chunk) = field.chunk().await.map_err(mp_err)? {
                        budget.read(chunk.len())?;
                        budget.disk(tmp.path(), chunk.len())?;
                        std::io::Write::write_all(&mut out, &chunk).map_err(io)?;
                    }
                    std::io::Write::flush(&mut out).map_err(io)?;
                    files.push(path);
                }
            }
        }
    } else {
        // plain body: format from content type
        let jena = jena_formats::JenaFormat::from_media_type(&ct);
        let table = sparkles::tabular::tabular_media_type(&ct);
        let ofn = ct == sparkles::io::OFN_MEDIA_TYPE;
        let format = match (jena, table) {
            (Some(_), _) | (_, Some(_)) => None,
            _ if ofn => None,
            (None, None) => Some(
                sparkles::io::format_for_media_type(
                    headers
                        .get(header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or(&ct),
                )
                .ok_or_else(|| {
                    err(
                        StatusCode::UNSUPPORTED_MEDIA_TYPE,
                        format!("unsupported content type '{ct}'"),
                    )
                })?,
            ),
        };
        plain_format = format;
        let body = spool_after(request.into_body(), 0, &mut budget).await?;
        let ext = match (jena, format) {
            _ if table == Some(sparkles::tabular::TabularKind::Csv) => "csv",
            _ if table == Some(sparkles::tabular::TabularKind::Tsv) => "tsv",
            _ if ofn => "ofn",
            (Some(j), _) => j.file_extension(),
            (None, Some(RdfFormat::NTriples)) => "nt",
            (None, Some(RdfFormat::NQuads)) => "nq",
            (None, Some(RdfFormat::TriG)) => "trig",
            (None, Some(RdfFormat::RdfXml)) => "rdf",
            (None, Some(RdfFormat::JsonLd { .. })) => "jsonld",
            _ => "ttl",
        };
        let path = tmp.path().join(format!("body.{ext}"));
        let io = |e: std::io::Error| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        match body {
            Spooled::File(f) => {
                f.persist(&path).map_err(|e| io(e.error))?;
            }
            Spooled::Memory(b) => std::fs::write(&path, b).map_err(io)?,
        }
        files.push(path);
    }
    if files.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "no files in upload"));
    }
    mappings.resolve(&params, &ds)?;
    let lookup_view = lookup_param(&params)?.then_some(lookup_grants.clone());
    let (wopts, timeout) = wopts.start();
    let dry = dry.map(|request| request.started(&wopts));
    // the admitted grant, read on the request's task before the blocking thread
    let grant = crate::server_memory::current_grant();
    blocking(move || {
        let g = match graph {
            Some(g) => Some(
                oxrdf::NamedNode::new(g)
                    .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?,
            ),
            None => None,
        };
        // files in Jena's RDF Thrift, RDF Protobuf, RDF/JSON or TriX are read by their
        // extension, as the W3C syntaxes are
        // CSV and TSV files, and the files a mapping reads, are converted
        let lookup = match lookup_view {
            Some(view) => Some(tabular_lookup(&ds, view)?),
            None => None,
        };
        let cx = tabular::Ctx {
            st: &st,
            wopts: &wopts,
            grant: grant.as_ref(),
            lookup,
            only_graph: g.clone(),
            dir: tmp.path(),
        };
        let tables = tabular::convert(&mut files, &mappings, &params, &cx)?;
        let sources = files
            .iter()
            .map(|p| {
                Source::from_path(p, g.clone()).map(|mut s| {
                    if let Some(format) = plain_format {
                        s.format = format.into();
                    }
                    // an upload aimed at one graph is a graph, as a Graph Store write is
                    s.triples_only = g.is_some();
                    s.max_decompressed = st.limits.max_decompressed_bytes;
                    s
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let receipt = match (
            ds.store
                .load_with(&sources, sparkles::commit::CommitKind::Upload, &wopts),
            dry,
        ) {
            (Err(Error::DryRun(p)), Some(d)) => return Ok(d.respond(&ds, &p)),
            (r, _) => r.map_err(|e| write_error(e, restricted))?,
        };
        let count = if receipt.committed {
            receipt.commit.inserted
        } else {
            0
        };
        drop(tmp);
        let mut body = json!({ "count": count, "tripleCount": count, "quadCount": count });
        if !tables.is_empty() {
            body["tables"] = tables.into();
        }
        Ok(write_report(Op::Upload, count).attach(write_response(
            &ds,
            StatusCode::OK,
            Some(body),
            &receipt,
            wanted,
            restricted,
        )))
    })
    .await
    .map_err(|e| with_timeout(e, timeout))
}

/// `lookup=true`: a template reads the dataset (spec F19 §7.2).
pub(super) fn lookup_param(params: &Params) -> ApiResult<bool> {
    match params.get("lookup") {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(v) => Err(err(
            StatusCode::BAD_REQUEST,
            format!("lookup {v:?}: use true or false"),
        )),
    }
}

/// The snapshot a template's lookups read: the head when the conversion starts, under
/// the caller's view when its grants cover some graphs only.
pub(super) fn tabular_lookup(
    ds: &Dataset,
    view: Option<Arc<sparkles::access::GraphAccess>>,
) -> ApiResult<sparkles::tabular::template::Lookup> {
    let snap = ds.store.snapshot();
    let commit = snap.commit;
    let (snapshot, graphs) = match view {
        Some(v) => {
            let bound = v.bound(&snap);
            let masked = bound.masked(&snap)?;
            // the masked snapshot hides protected triples, and the grants keep the
            // template out of the graphs the caller may not read
            let graphs = (!bound.reads_all()).then_some(bound);
            (masked, graphs)
        }
        None => (snap, None),
    };
    Ok(sparkles::tabular::template::Lookup {
        snapshot,
        prefixes: ds.store.prefixes().into_iter().collect(),
        commit,
        graphs,
    })
}

// ------------------------------------------------------------------- admin ------

async fn ping() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/plain")], now())
}

/// `{state, docs}` of the dataset's full-text index, or null.
fn text_summary(ds: &Dataset) -> J {
    match ds.dataset.indexes().text().status() {
        Some(s) => json!({ "state": s.state, "docs": s.docs }),
        None => J::Null,
    }
}

fn dataset_info(st: &AppState, ds: &Dataset) -> J {
    let n = &ds.name;
    #[cfg_attr(not(any(feature = "shacl", feature = "shex")), allow(unused_mut))]
    let mut endpoints = json!({
        "query": format!("/{n}/sparql"),
        "update": format!("/{n}/update"),
        "gsp": format!("/{n}/data"),
        "upload": format!("/{n}/upload"),
    });
    #[cfg(feature = "shacl")]
    {
        endpoints["shacl"] = format!("/{n}/shacl").into();
    }
    #[cfg(feature = "shex")]
    {
        endpoints["shex"] = format!("/{n}/shex").into();
    }
    let head = ds.store.head_commit();
    let mut info = json!({
        "name": n,
        "type": ds.kind,
        "endpoints": endpoints,
        "quads": ds.store.snapshot().len(),
        "reasoning": crate::reasoning::info_json(ds),
        "id": ds.store.dataset_id(),
        "head": head.seq,
        "modified": head.timestamp(),
        "branches": ds.store.branch_count(),
        "text": text_summary(ds),
        "geo": crate::geo::summary(ds),
        "rdfs": crate::rdfs::info_json(ds),
        // attached by --loc or --mem: the operator removes it, not the API
        "declared": ds.ephemeral,
    });
    // a clone: where it was forked from
    if let Some(f) = ds.store.forked_from() {
        info["forkedFrom"] = json!(f);
    }
    if let Some(o) = ds.dataset.origin() {
        info["origin"] = o.clone();
    }
    // a restore: the backup it came from
    #[cfg(feature = "backup")]
    if let Some(r) = ds.store.root().and_then(crate::backup::restored_from) {
        info["restoredFrom"] = r;
    }
    // Fuseki's description of the dataset and its services
    if let Some(o) = info.as_object_mut() {
        o.extend(fuseki::describe(st, ds));
    }
    info
}

/// The `DatasetInfo` of every dataset the caller may read, with its `access` level
/// when auth is enabled.
fn visible_datasets(st: &AppState, p: &Principal) -> Vec<J> {
    let datasets: Vec<Arc<Dataset>> = st.datasets().values().cloned().collect();
    datasets
        .iter()
        // a dataset is listed when some branch of it is readable
        .filter(|d| {
            p.level_any_branch(&d.name)
                .is_some_and(|l| l >= Level::Read)
        })
        .map(|d| dataset_info_for(st, d, p))
        .collect()
}

fn dataset_info_for(st: &AppState, d: &Dataset, p: &Principal) -> J {
    let mut info = dataset_info(st, d);
    if let Some(a) = p.access(&d.name) {
        info["access"] = a.as_str().into();
    }
    if let Some(v) = p.view(&d.name, crate::auth::Endpoint::Info) {
        redact_dataset_info(&mut info);
        // the quads the caller can read, its guarded graphs decided at the snapshot
        let snap = d.store.snapshot();
        let v = v.bound(&snap);
        if let Ok(n) = v.masked(&snap).and_then(|snap| v.visible_quads(&snap)) {
            info["quads"] = n.into();
        }
    }
    info
}

/// Leave out of a `DatasetInfo` the figures that count every graph (quads, index
/// entries, inferences), for a caller whose grants cover only some graphs; `graphs:
/// "limited"` says so. The caller fills in the quads it can read.
pub(crate) fn redact_dataset_info(info: &mut J) {
    if let Some(m) = info.as_object_mut() {
        m.remove("quads");
        for k in ["text", "geo", "reasoning"] {
            if let Some(J::Object(o)) = m.get_mut(k) {
                o.retain(|k, _| {
                    matches!(
                        k.as_str(),
                        "state" | "profile" | "stale" | "at" | "commit" | "commitsSince"
                    )
                });
            }
        }
        m.insert("graphs".into(), "limited".into());
    }
}

/// `GET /$/server`; anonymous callers (with auth) do not get the version and limits.
async fn server_info(State(st): St, Extension(p): Extension<Principal>) -> Json<J> {
    let mut doc = json!({
        "startedAt": st.started_at,
        "uptimeSeconds": uptime_secs(&st),
        // Fuseki's names
        "startDateTime": st.started_at,
        "uptime": uptime_secs(&st),
        "readOnly": st.read_only,
        "datasets": visible_datasets(&st, &p),
        "auth": crate::auth::server_json(&st),
        // the UI's pages name its origins in their CSP anyway
        "mapStyleUrl": st.map_style_url,
        // typed operations a client discovers before using them (spec C25 §5): a
        // client of claims never falls back to an asserting endpoint without them
        "capabilities": {
            "claims": {
                "profiles": [1],
                "propose": "/{ds}/claims",
                "resolve": "/{ds}/claims/resolve",
                "review": "/{ds}/claims/review",
                "withdraw": "/{ds}/claims/withdraw",
                // identity proposals are reviewed through `review` under a matching
                // policy, and their resolution maps are read here
                "identities": "/{ds}/claims/identities",
                // the assessments that depend on changed evidence records
                "dependents": "/{ds}/claims/dependents",
            },
        },
    });
    if !p.is_anonymous() {
        doc["version"] = env!("CARGO_PKG_VERSION").into();
        doc["limits"] = st.limits.json(st.default_timeout);
        // the file versions this build writes and reads, so an operator can see which
        // databases it opens
        doc["formats"] = sparkles::formats::report();
        // A refused dataset is listed like a served one, to the callers that may read
        // it. The reason names paths, so only a server administrator gets it whole. A
        // server without auth answers as the local principal, which administers it.
        let admin = p.has(ServerPerm::ServerAdmin);
        let sees = |name: &str| admin || p.level_any_branch(name).is_some_and(|l| l >= Level::Read);
        let refused: Vec<J> = st
            .catalog
            .refusals()
            .into_iter()
            .filter(|(name, _)| sees(name))
            .map(|(name, r)| {
                let reason = if admin {
                    r.message
                } else {
                    crate::state::redacted_refusal(r.kind).to_string()
                };
                json!({ "name": name, "reason": reason, "kind": r.kind })
            })
            .collect();
        if !refused.is_empty() {
            doc["refusedDatasets"] = refused.into();
        }
        // the datasets that startup has not opened yet (spec C01 §4.1)
        let opening: Vec<J> = st
            .unavailable_datasets()
            .into_iter()
            .filter(|(name, _, u)| *u == crate::state::Unavailable::Opening && sees(name))
            .map(|(name, _, _)| name.into())
            .collect();
        if !opening.is_empty() {
            doc["openingDatasets"] = opening.into();
        }
    }
    Json(doc)
}

/// `GET /$/server/memory`: the query memory pool, the shared caches and their bytes per
/// dataset (permission `metrics`).
async fn server_memory(State(st): St) -> Json<J> {
    Json(crate::server_memory::report(&st))
}

async fn list_datasets(State(st): St, Extension(p): Extension<Principal>) -> Json<J> {
    Json(json!({ "datasets": visible_datasets(&st, &p) }))
}

async fn get_dataset(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    Ok(Json(dataset_info_for(&st, &ds, &p)))
}

async fn create_dataset(
    State(st): St,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult {
    let actor = crate::audit::Actor::request(&p);
    let mut attempted = None;
    let mut dispatched = false;
    let result = create_dataset_inner(
        st,
        uri,
        headers,
        body,
        &actor,
        &mut attempted,
        &mut dispatched,
    )
    .await;
    if !dispatched && let Err(error) = &result {
        actor.failed("dataset_created", attempted.as_deref(), error.audit_code());
    }
    result
}

async fn create_dataset_inner(
    st: Arc<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
    actor: &crate::audit::Actor,
    attempted: &mut Option<String>,
    dispatched: &mut bool,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let mut params = Params::from_query(&uri);
    let ct = content_type(&headers);
    // Fuseki: parameters first, then a service description (an assembler) in an RDF
    // syntax; Sparkles also takes JSON
    let assembler = match ct.as_str() {
        _ if params.has("dbName") => None,
        "" | "application/json" | "application/x-www-form-urlencoded" => None,
        "multipart/form-data" => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "Service configuration from a multipart upload not supported",
            ));
        }
        other => Some(sparkles::io::format_for_media_type(other).ok_or_else(|| {
            err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                format!("unsupported content type '{other}'"),
            )
        })?),
    };
    let (name, kind, geo, text) = if let Some(format) = assembler {
        let server = fuseki::assembler::Server {
            union_default_graph: st.store_opts.union_default_graph,
            gsp_direct_naming: &st.gsp_direct_naming,
        };
        let spec = fuseki::assembler::parse(&body, format, &server)
            .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
        let kind = match spec.kind {
            DbType::Mem => "mem",
            DbType::Persistent => "persistent",
        };
        (spec.name, kind.to_string(), None, None)
    } else if ct == "application/json" {
        let v: J = serde_json::from_slice(&body)
            .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
        (
            v["dbName"].as_str().unwrap_or_default().to_string(),
            v["dbType"].as_str().unwrap_or("persistent").to_string(),
            crate::geo::create_option(&v["geo"])?,
            text_create_option(&v["text"])?,
        )
    } else {
        params.extend_form(&body);
        // `geo` and `text` take true or false here; a configuration needs a JSON body
        let flag = |k: &str| match params.get(k) {
            None | Some("false") => Ok(J::Null),
            Some("true") => Ok(J::Bool(true)),
            Some(_) => Err(err(
                StatusCode::BAD_REQUEST,
                format!("{k} must be true or false (a configuration needs a JSON body)"),
            )),
        };
        let (geo, text) = (flag("geo")?, flag("text")?);
        (
            params.get("dbName").unwrap_or_default().to_string(),
            params.get("dbType").unwrap_or("persistent").to_string(),
            crate::geo::create_option(&geo)?,
            text_create_option(&text)?,
        )
    };
    let name = name.trim_start_matches('/').to_string();
    let kind = match kind.as_str() {
        "mem" => DbType::Mem,
        "persistent" | "tdb" | "tdb2" => DbType::Persistent,
        other => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("unknown dbType '{other}'"),
            ));
        }
    };
    if !crate::state::valid_name(&name) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "invalid dataset name '{name}': use letters, digits, '_', '-' or '.' (max 64 characters)"
            ),
        ));
    }
    *attempted = Some(name.clone());
    if st.get(&name).is_some() {
        return Err(err(
            StatusCode::CONFLICT,
            format!("dataset /{name} already exists"),
        ));
    }
    if let Some(t) = st.reserved_by(&name) {
        return Err(err(
            StatusCode::CONFLICT,
            format!("dataset /{name} is being created by task {t}"),
        ));
    }
    let st2 = st.clone();
    let actor = actor.clone();
    // The continuing worker owns its terminal record once dispatched.
    *dispatched = true;
    let ds = blocking(move || {
        let result = (|| -> ApiResult<Arc<Dataset>> {
            let ds = st2.create(&name, kind)?;
            // a new dataset with its spatial and full-text indexes, or none at all
            let enabled = (|| -> sparkles::Result<()> {
                if let Some(cfg) = geo {
                    ds.store.enable_geo(cfg)?;
                }
                #[cfg(feature = "text")]
                if let Some(cfg) = text {
                    ds.store.enable_text(cfg)?;
                }
                #[cfg(not(feature = "text"))]
                let _ = text;
                Ok(())
            })();
            if let Err(e) = enabled {
                drop(ds);
                st2.delete(&name)?;
                return Err(e.into());
            }
            Ok(ds)
        })();
        match &result {
            Ok(ds) => crate::audit::dataset(
                "dataset_created",
                Some(&ds.name),
                Some(ds.store.dataset_id()),
                &actor,
                crate::audit::Fields {
                    kind: Some(if kind == DbType::Mem {
                        "mem"
                    } else {
                        "persistent"
                    }),
                    declared: Some(ds.ephemeral),
                    ..Default::default()
                },
            ),
            Err(error) => actor.failed("dataset_created", Some(&name), error.audit_code()),
        }
        result
    })
    .await?;
    Ok((StatusCode::CREATED, Json(dataset_info(&st, &ds))).into_response())
}

/// `POST /$/datasets/{ds}/clone?name=NEW[&inferences=copy|drop]` (query, form or JSON
/// body): copy one snapshot of the dataset into a new persistent dataset, as a task.
async fn clone_dataset(
    State(st): St,
    Path(source): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult {
    let actor = crate::audit::Actor::request(&p);
    let result = clone_dataset_inner(st, source.clone(), p, uri, headers, body, &actor).await;
    if let Err(error) = &result {
        actor.failed("dataset_cloned", Some(&source), error.audit_code());
    }
    result
}

async fn clone_dataset_inner(
    st: Arc<AppState>,
    source: String,
    p: Principal,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
    actor: &crate::audit::Actor,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let src = dataset(&st, &source)?;
    let mut params = Params::from_query(&uri);
    let (name, inferences, kind, mode, graphs) =
        if content_type(&headers) == "application/json" && !body.is_empty() {
            let v: J = serde_json::from_slice(&body)
                .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
            if let Some(a) = v["at"].as_str() {
                params.0.push(("at".into(), a.to_string()));
            }
            let get = |k: &str| v[k].as_str().or_else(|| params.get(k)).map(str::to_string);
            let graphs = match &v["graphs"] {
                J::Null => params.all("graph"),
                J::Array(a) => a
                    .iter()
                    .map(|g| {
                        g.as_str().map(str::to_string).ok_or_else(|| {
                            err(
                                StatusCode::BAD_REQUEST,
                                "graphs must be an array of strings",
                            )
                        })
                    })
                    .collect::<ApiResult<Vec<_>>>()?,
                _ => {
                    return Err(err(
                        StatusCode::BAD_REQUEST,
                        "graphs must be an array of strings",
                    ));
                }
            };
            (
                get("name"),
                get("inferences"),
                get("type"),
                get("mode"),
                graphs,
            )
        } else {
            params.extend_form(&body);
            let get = |k: &str| params.get(k).map(str::to_string);
            (
                get("name"),
                get("inferences"),
                get("type"),
                get("mode"),
                params.all("graph"),
            )
        };
    // a past state: checked (and materialized) before the task starts
    let at = history::at_param(&params)?;
    if let Some(a) = at.clone() {
        let src = src.clone();
        blocking(move || Ok(src.store.snapshot_at(&a, &Default::default()).map(|_| ())?)).await?;
    }
    let name = name.unwrap_or_default().trim_start_matches('/').to_string();
    if !crate::state::valid_name(&name) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("invalid dataset name '{name}'"),
        ));
    }
    // a clone may only create a dataset its caller could then manage
    if p.level(&name) != Some(Level::Admin) {
        let msg = format!("no admin access to the target name /{name}");
        return Ok(crate::auth::forbidden(&p, &msg));
    }
    let in_memory = match kind.as_deref() {
        None | Some("persistent" | "tdb" | "tdb2") => false,
        Some("mem") => true,
        Some(k) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("type must be persistent or mem, not '{k}'"),
            ));
        }
    };
    let inferences = match inferences.as_deref() {
        None => crate::clone::Inferences::Copy,
        Some(i) => crate::clone::Inferences::parse(i).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                format!("inferences must be copy or drop, not '{i}'"),
            )
        })?,
    };
    let mode = match mode.as_deref() {
        None => sparkles::store::CloneMode::Auto,
        Some(m) => sparkles::store::CloneMode::parse(m).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                format!("mode must be auto, link or rebuild, not '{m}'"),
            )
        })?,
    };
    if let Some(g) = graphs.iter().find(|g| !crate::clone::valid_graph_name(g)) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("graph '{g}' is not default, an absolute IRI or an IRI pattern with *"),
        ));
    }
    let spec = crate::clone::Spec {
        inferences,
        graphs: (!graphs.is_empty()).then_some(graphs),
        mode,
        at,
    };
    task_start_check(&st, None, &source)?;
    let id = st.next_task_id();
    let reservation = st
        .reserve(&name, &id)
        .map_err(|m| err(StatusCode::CONFLICT, m))?;
    let st2 = st.clone();
    let target = name.clone();
    let mut audit = crate::audit::PendingClone::new(actor.clone(), name.clone());
    let task = st.start_task_opts(id, "clone", &source, Some(&name), true, move |h| {
        let ctl = h.control();
        let result = st2.catalog.clone_from_reserved(
            &src.dataset,
            reservation,
            &sparkles::catalog::CloneRequest {
                kind: Some(if in_memory {
                    DbType::Mem
                } else {
                    DbType::Persistent
                }),
                spec,
            },
            &ctl,
        );
        let (created, rep) = match result {
            Ok(created) => created,
            Err(error) => {
                audit.failed(error.code());
                return Err(error.into());
            }
        };
        audit.completed(created.dataset_id(), &src.name, &rep);
        drop(created);
        h.set_cancellable(false);
        h.set_detail(json!({
            "method": rep.method.name(),
            "rebuildReason": rep.rebuild_reason,
            "type": if in_memory { "mem" } else { "persistent" },
            "quads": rep.quads,
            "graphs": rep.graphs,
            "bytes": rep.bytes,
            "millis": rep.millis,
        }));
        Ok(format!(
            "cloned /{} at commit {} ({} quads) into /{target}",
            src.name, rep.forked_from.seq, rep.quads
        ))
    });
    let location = format!("/$/datasets/{name}");
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, location)],
        Json(task),
    )
        .into_response())
}

async fn rename_dataset(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(body): AdminBody,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let value: J =
        serde_json::from_slice(&body).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    let target = value["name"]
        .as_str()
        .filter(|n| sparkles::catalog::valid_name(n))
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "name must be a valid dataset name"))?
        .to_string();
    #[cfg(feature = "auth")]
    if let Some(auth) = &st.auth {
        // A grant or token scope that covers both names, such as `*`, keeps applying
        // after the rename. Only those that cover one name and not the other change
        // who may reach the dataset.
        let mut grants = auth.policy().dataset_grants_changing(&name, &target);
        for token in auth.tokens.list(|t| t.expires_at() > auth.now()) {
            for pattern in token.scope.datasets.keys() {
                if crate::auth::glob(pattern, &name) != crate::auth::glob(pattern, &target) {
                    grants.push(format!("token {}: dataset grant {pattern}", token.id));
                }
            }
        }
        grants.sort();
        grants.dedup();
        if !grants.is_empty() {
            return Err(err(
                StatusCode::CONFLICT,
                format!("rename is blocked by grants: {}", grants.join("; ")),
            ));
        }
    }
    let old = name.clone();
    let new = target.clone();
    blocking(move || {
        st.rename(&old, &new)?;
        Ok(())
    })
    .await?;
    Ok((
        [(header::LOCATION, format!("/$/datasets/{target}"))],
        Json(json!({"name": target, "renamedFrom": name})),
    )
        .into_response())
}

async fn delete_dataset(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult {
    let actor = crate::audit::Actor::request(&p);
    let mut dispatched = false;
    let result = delete_dataset_inner(st, &name, &actor, &mut dispatched).await;
    if !dispatched && let Err(error) = &result {
        actor.failed("dataset_deleted", Some(&name), error.audit_code());
    }
    result
}

async fn delete_dataset_inner(
    st: Arc<AppState>,
    name: &str,
    actor: &crate::audit::Actor,
    dispatched: &mut bool,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    // the operator declared it on the command line, and the next start would attach it
    // again (spec C19 §5.1)
    if st.get(name).is_some_and(|ds| ds.ephemeral) {
        return Err(err_code(
            StatusCode::CONFLICT,
            "declared-dataset",
            format!(
                "dataset /{name} is declared in the server's configuration (--loc or --mem); remove it there instead"
            ),
        ));
    }
    let st2 = st.clone();
    let n = name.to_string();
    let actor = actor.clone();
    *dispatched = true;
    blocking(move || {
        let result = (|| -> ApiResult {
            let (deleted, identity) = st2.delete_with_audit_identity(&n)?;
            if !deleted {
                return Err(err(StatusCode::NOT_FOUND, format!("no such dataset: /{n}")));
            }
            crate::audit::dataset(
                "dataset_deleted",
                Some(&n),
                identity,
                &actor,
                Default::default(),
            );
            Ok(StatusCode::OK.into_response())
        })();
        if let Err(error) = &result {
            actor.failed("dataset_deleted", Some(&n), error.audit_code());
        }
        result
    })
    .await
}

async fn stats(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let reasoning = crate::reasoning::status_json(&st, &ds);
    let derived_table_cache = if p.has(crate::auth::ServerPerm::Metrics) {
        crate::server_memory::derived_table_cache_stats()
    } else {
        None
    };
    // Fuseki's form: `{datasets: {"/ds": counters}}`
    let fuseki = json!({ format!("/{name}"): fuseki::fuseki_stats(&st, &ds) });
    let params = Params::from_query(&uri);
    let at = history::at_param(&params)?;
    let opts = query_options(&st, &ds, &params);
    blocking(move || {
        let (snap, resolved) = history::snapshot_for(&ds, at.as_ref(), &opts)?;
        let stats = ds.dataset.stats_of(&snap, resolved.as_ref())?;
        let mut body = serde_json::to_value(&stats).unwrap_or_default();
        // what the server adds: the name it serves the dataset under, its quota, the
        // reasoning, spatial index and compaction status, whether it groups commits, and
        // Fuseki's counters
        body["name"] = ds.name.clone().into();
        body["quota"] = (ds.kind == DbType::Persistent)
            .then(|| budgets::quota_json(&ds))
            .into();
        body["reasoning"] = reasoning;
        if let Some(cache) = derived_table_cache {
            body["derivedTableCache"] = cache;
        }
        body["datasets"] = fuseki;
        body["geo"] = crate::geo::status_json(&ds);
        body["compaction"] = crate::compaction::status_json(&st, &ds);
        body["groupCommit"] = ds.store.groups_commits().into();
        let resp = with_commit(Json(body).into_response(), &ds, snap.commit);
        Ok(history::history_headers(resp, resolved.as_ref(), &uri))
    })
    .await
}

/// `POST /$/cache/clear/{ds}` (extension): drop the dataset's cached query results and
/// its cached remote SERVICE results.
async fn clear_cache(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    let c = ds.store.result_cache();
    let (entries, bytes) = (c.entries(), c.bytes());
    let (s_entries, s_bytes) = (c.service.entries(), c.service.bytes());
    c.clear();
    c.service.clear().map_err(Error::from)?;
    Ok(Json(json!({
        "cleared": entries,
        "bytes": bytes,
        "serviceCleared": s_entries,
        "serviceBytes": s_bytes,
    })))
}

async fn prefixes(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    // the effective prefixes: well-known, declared and runtime (spec C20 §5)
    Ok(Json(
        json!({ "prefixes": crate::settings::prefixes::effective(&st, &ds) }),
    ))
}

/// `/{ds}/prefixes`, after Fuseki's prefixes service, on the runtime layer of the
/// prefixes (spec C20 §5). GET: `?prefix=` → its stored IRI, `?uri=` → the stored
/// prefixes bound to it, neither → all stored prefixes. POST / PUT with `prefix` and
/// `uri` (query, form or JSON body) sets one; DELETE `?prefix=` removes one, and a
/// prefix the settings file declares stays removed. A locked prefix is a `409`.
async fn dataset_prefixes(
    State(st): St,
    Path(name): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    match content_type(&headers).as_str() {
        "application/x-www-form-urlencoded" => params.extend_form(&body),
        "application/json" => {
            let j: J = serde_json::from_slice(&body)
                .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;
            for k in ["prefix", "uri"] {
                if let Some(v) = j.get(k).and_then(J::as_str) {
                    params.0.push((k.to_string(), v.to_string()));
                }
            }
        }
        _ => {}
    }
    let prefixes = ds.store.prefixes();
    let prefix = params.get("prefix").map(str::to_string);
    let iri = params.get("uri").map(str::to_string);
    if method != Method::GET && method != Method::HEAD && st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let missing = |what: &str| {
        err(
            StatusCode::BAD_REQUEST,
            format!("missing '{what}' parameter"),
        )
    };
    match method {
        Method::GET | Method::HEAD => Ok(match (prefix, iri) {
            (Some(p), _) => match prefixes.get(&p) {
                Some(u) => Json(json!({ "prefix": p, "uri": u })).into_response(),
                None => return Err(err(StatusCode::NOT_FOUND, format!("no prefix '{p}'"))),
            },
            (None, Some(u)) => {
                let bound: Vec<&String> = prefixes
                    .iter()
                    .filter(|(_, v)| **v == u)
                    .map(|(k, _)| k)
                    .collect();
                Json(json!({ "uri": u, "prefixes": bound })).into_response()
            }
            (None, None) => Json(json!({ "prefixes": prefixes })).into_response(),
        }),
        Method::POST | Method::PUT => {
            let p = prefix.ok_or_else(|| missing("prefix"))?;
            let u = iri.ok_or_else(|| missing("uri"))?;
            use crate::settings::prefixes::{FusekiWrite, fuseki_write};
            fuseki_write(
                st.clone(),
                ds.clone(),
                FusekiWrite::Set(p.clone(), u.clone()),
            )
            .await?;
            Ok(Json(json!({ "prefix": p, "uri": u })).into_response())
        }
        Method::DELETE => {
            let p = prefix.ok_or_else(|| missing("prefix"))?;
            use crate::settings::prefixes::{FusekiWrite, fuseki_write};
            if fuseki_write(st.clone(), ds.clone(), FusekiWrite::Remove(p.clone())).await? {
                Ok(StatusCode::NO_CONTENT.into_response())
            } else {
                Err(err(StatusCode::NOT_FOUND, format!("no prefix '{p}'")))
            }
        }
        _ => Err(err(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")),
    }
}

/// `POST /$/compact/{ds}[?deleteOld=true]`. Fuseki keeps the old storage unless
/// `deleteOld` is given. Sparkles always removes the old generation once neither a
/// reader nor retained history needs it, which is what `deleteOld=true` asks for, so
/// `deleteOld=false` is refused.
async fn compact(State(st): St, Path(name): Path<String>, uri: Uri) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    match Params::from_query(&uri).get("deleteOld") {
        None => {}
        Some(v) if v.is_empty() || v.eq_ignore_ascii_case("true") => {}
        Some(v) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "deleteOld={v} is not supported: compaction always removes the old \
                     generation once no reader or retained history needs it"
                ),
            ));
        }
    }
    task_start_check(&st, Some("compact"), &name)?;
    let task = crate::compaction::start_compaction(&st, ds, None);
    Ok((StatusCode::ACCEPTED, Json(task)).into_response())
}

/// Refuse to start a task: `503` when [`MAX_QUEUED_TASKS`](crate::state::MAX_QUEUED_TASKS)
/// tasks already wait for a slot, `409` when a task of `kind` is queued or running for
/// `dataset`.
pub(crate) fn task_start_check(st: &AppState, kind: Option<&str>, dataset: &str) -> ApiResult<()> {
    if let Some(kind) = kind
        && let Some(id) = st.active_task(kind, dataset)
    {
        return Err(err(
            StatusCode::CONFLICT,
            format!("a {kind} task of /{dataset} is already queued or running (task {id})"),
        ));
    }
    st.task_room()
        .map_err(|m| err(StatusCode::SERVICE_UNAVAILABLE, m))
}

/// The compression level a `/$/backup` may ask for: gzip 0-9, zstd 1-19 (the levels
/// above need far more memory per thread), brotli 0-11; LZ4 and uncompressed have none.
fn backup_level(codec: sparkles::codec::Codec, level: Option<&str>) -> ApiResult<Option<i32>> {
    use sparkles::codec::Codec;
    let Some(l) = level else {
        return Ok(None);
    };
    let range = match codec {
        Codec::Gzip | Codec::Xz => 0..=9,
        Codec::Bzip2 => 1..=9,
        Codec::Zstd => 1..=19,
        Codec::Brotli => 0..=11,
        Codec::Lz4 | Codec::None => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("compression {codec} takes no level"),
            ));
        }
    };
    match l.trim().parse::<i32>() {
        Ok(n) if range.contains(&n) => Ok(Some(n)),
        _ => Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "level must be an integer from {} to {} for {codec}",
                range.start(),
                range.end()
            ),
        )),
    }
}

/// A backup file being written: stops (an I/O error) once the file system would keep
/// less than `reserve` free (checked every [`DISK_CHECK_EVERY`] bytes) or the task is
/// cancelled.
struct GuardedFile<W> {
    inner: W,
    dir: std::path::PathBuf,
    reserve: Option<u64>,
    unchecked: u64,
    cancel: Arc<AtomicBool>,
}

impl<W: std::io::Write> std::io::Write for GuardedFile<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.unchecked += buf.len() as u64;
        if self.unchecked >= DISK_CHECK_EVERY {
            self.unchecked = 0;
            if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(std::io::Error::other("cancelled"));
            }
            if let Some(reserve) = self.reserve {
                let free = free_disk_bytes(&self.dir)?;
                if free < reserve.saturating_add(DISK_CHECK_EVERY) {
                    return Err(std::io::Error::other(format!(
                        "not enough free disk space ({} free, {} kept free by --min-free-disk-mb)",
                        sparkles::error::human_bytes(free),
                        sparkles::error::human_bytes(reserve)
                    )));
                }
            }
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// `POST /$/backup/{ds}[?compression=gzip|zstd|brotli|lz4|none&level=N]`: an N-Quads
/// backup in `backups/`, zstd by default (`compression=gzip` writes Fuseki's `.nq.gz`).
/// One per dataset at a time; `507` when the data directory's file system keeps less
/// than `--min-free-disk-mb` free, and the task fails once writing would go below it.
pub(crate) async fn backup(State(st): St, Path(name): Path<String>, uri: Uri) -> ApiResult {
    use crate::resources::export::{self, DatasetCut, Versions};
    use sparkles::codec::{Codec, Level};
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let codec = match params.get("compression") {
        Some(c) => Codec::parse(c)?,
        None => Codec::dump_default(),
    };
    let level = backup_level(codec, params.get("level"))?.map(Level);
    let at = history::at_param(&params)?;
    let (cancel, _cancel_guard) = cancel_on_drop();
    let (snap, historical, warning) = blocking({
        let st = st.clone();
        let ds = ds.clone();
        move || {
            let opts = query_options(&st, &ds, &params);
            let (snap, resolved) = history::snapshot_for(&ds, at.as_ref(), &opts)?;
            let main = ds.main();
            let cut = DatasetCut {
                name: &ds.name,
                main: &main.as_deref().unwrap_or(&ds).store,
                selected: &ds.store,
                commit: snap.commit,
                versions: if resolved.as_ref().is_some_and(|r| r.historical) {
                    Versions::Historical
                } else {
                    Versions::Current
                },
            };
            let control = export::CheckControl {
                cancel: Some(&cancel),
                deadline: opts
                    .deadline
                    .or_else(|| opts.timeout.map(|t| std::time::Instant::now() + t)),
            };
            let catalog = export::read(&st.resources);
            let blocked = cut.blocked_with(
                &st.resources,
                catalog.as_deref(),
                &mut export::snapshot_coverage(&snap, None, export::GraphSelection::All),
                None,
                control,
            )?;
            Ok((
                snap,
                at.is_some(),
                export::http(st.license_policy, blocked, "backup-nquads")?,
            ))
        }
    })
    .await?;
    task_start_check(&st, Some("backup"), &name)?;
    let dir = st.data_dir.join("backups");
    let reserve = st.limits.min_free_disk_bytes;
    if let Some(reserve) = reserve {
        let free = free_disk_bytes(&st.data_dir)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if free < reserve {
            return Err(err(
                StatusCode::INSUFFICIENT_STORAGE,
                format!(
                    "not enough free disk space for a backup ({} free, {} kept free by --min-free-disk-mb)",
                    sparkles::error::human_bytes(free),
                    sparkles::error::human_bytes(reserve)
                ),
            ));
        }
    }
    // a quarter of the cores (zstd only), at most 4: backups never take the machine
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get() / 4)
        .clamp(1, 4);
    let id = st.next_task_id();
    let task = st.start_task_opts(id, "backup", &name, None, true, move |h| {
        let ctl = h.control();
        ctl.progress.report(0.1, "writing N-Quads");
        let t = std::time::Instant::now();
        std::fs::create_dir_all(&dir)?;
        let ts = sparkles::builder::now_rfc3339().replace(':', "-");
        let at_part = if historical {
            format!("_commit-{}", snap.commit)
        } else {
            String::new()
        };
        let path = dir.join(format!("{}_{ts}{at_part}.nq{}", ds.name, codec.extension()));
        // written under a temporary name, so a failed backup leaves no partial file
        let tmp = tempfile::Builder::new()
            .prefix(".backup-")
            .tempfile_in(&dir)?;
        let out = GuardedFile {
            inner: std::io::BufWriter::new(tmp.as_file()),
            dir: dir.clone(),
            reserve,
            unchecked: DISK_CHECK_EVERY,
            cancel: ctl.cancel.flag(),
        };
        let written = (|| -> sparkles::Result<()> {
            let mut w = codec.writer(out, level, threads)?;
            sparkles::store::dump_snapshot(&snap.without_cache_fill(), &mut w)?;
            w.finish()?;
            Ok(())
        })();
        ctl.cancel.check()?;
        written?;
        tmp.as_file().sync_all()?;
        tmp.persist(&path)?;
        let size = std::fs::metadata(&path).map_or(0, |m| m.len());
        Ok(format!(
            "backup written to {} ({}, {codec}, {:.1} s)",
            path.display(),
            sparkles::error::human_bytes(size),
            t.elapsed().as_secs_f64()
        ))
    });
    Ok(warning.response((StatusCode::ACCEPTED, Json(task)).into_response()))
}

#[cfg(feature = "reasoning")]
async fn reason(
    State(st): St,
    Path(name): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    let query = Params::from_query(&uri);
    let bad = |m: String| err(StatusCode::BAD_REQUEST, m);
    // the input graphs the request names, if any
    let mut asked_inputs: Option<sparkles_reasoner::Inputs> = None;
    let mut refresh = query.get("refreshImports").is_some_and(truthy);
    let threads_of = |s: &str| {
        s.parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| bad("threads must be a positive number".into()))
    };
    let mut threads = query.get("threads").map(threads_of).transpose()?;
    // a request's limit of inferred triples, at most the server's
    let limit = st.reason_max_inferred;
    let max_inferred_of = |s: &str| {
        let n = s
            .parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| bad("maxInferred must be a positive number".into()))?;
        if n > limit {
            return Err(bad(format!(
                "maxInferred {n} is above the server's limit of {limit} inferred triples (serve --reason-max-inferred)"
            )));
        }
        Ok(n)
    };
    let mut max_inferred = query.get("maxInferred").map(max_inferred_of).transpose()?;
    let (profile_name, rules, rerun, vocabularies, geo_default_geometry, full) =
        if content_type(&headers) == "application/json" && !body.is_empty() {
            let v: J = serde_json::from_slice(&body)
                .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
            let mut i = serde_json::Map::new();
            for k in ["dataGraphs", "ontologyGraphs", "imports", "locationMapping"] {
                if !v[k].is_null() {
                    i.insert(k.into(), v[k].clone());
                }
            }
            if !i.is_empty() {
                asked_inputs = Some(
                    serde_json::from_value(J::Object(i))
                        .map_err(|e| bad(format!("input graphs: {e}")))?,
                );
            }
            refresh |= v["refreshImports"].as_bool().unwrap_or(false);
            match &v["threads"] {
                J::Null => {}
                J::Number(n) => threads = Some(threads_of(&n.to_string())?),
                _ => return Err(bad("threads must be a positive number".into())),
            }
            match &v["maxInferred"] {
                J::Null => {}
                J::Number(n) => max_inferred = Some(max_inferred_of(&n.to_string())?),
                _ => return Err(bad("maxInferred must be a positive number".into())),
            }
            let vocabularies = match &v["vocabularies"] {
                J::Null => Vec::new(),
                J::Array(a) => a
                    .iter()
                    .map(|x| x.as_str().map(str::to_string))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| {
                        err(
                            StatusCode::BAD_REQUEST,
                            "vocabularies must be an array of names",
                        )
                    })?,
                _ => {
                    return Err(err(
                        StatusCode::BAD_REQUEST,
                        "vocabularies must be an array of names",
                    ));
                }
            };
            (
                v["profile"].as_str().unwrap_or("rdfs").to_string(),
                v["rules"].as_str().map(str::to_string),
                v["rerun"].as_bool().unwrap_or(false),
                vocabularies,
                v["geoDefaultGeometry"].as_bool().unwrap_or(false),
                v["full"].as_bool().unwrap_or(false),
            )
        } else {
            let mut p = Params::default();
            p.extend_form(&body);
            let (data, onto) = (p.all("dataGraph"), p.all("ontologyGraph"));
            if !data.is_empty() || !onto.is_empty() || p.get("imports").is_some() {
                let graphs = |v: Vec<String>| {
                    v.iter()
                        .map(|g| sparkles_reasoner::GraphRef::parse(g))
                        .collect::<Result<Vec<_>, _>>()
                };
                let mut i = sparkles_reasoner::Inputs::default();
                if !data.is_empty() {
                    i.data_graphs = graphs(data).map_err(bad)?;
                }
                i.ontology_graphs = graphs(onto).map_err(bad)?;
                if let Some(m) = p.get("imports") {
                    i.imports = m.parse().map_err(bad)?;
                }
                asked_inputs = Some(i);
            }
            refresh |= p.get("refreshImports").is_some_and(truthy);
            if let Some(t) = p.get("threads") {
                threads = Some(threads_of(t)?);
            }
            if let Some(n) = p.get("maxInferred") {
                max_inferred = Some(max_inferred_of(n)?);
            }
            (
                p.get("profile").unwrap_or("rdfs").to_string(),
                p.get("rules").map(str::to_string),
                p.get("rerun").is_some_and(truthy),
                p.all("vocabulary"),
                p.get("geoDefaultGeometry").is_some_and(truthy),
                p.get("full").is_some_and(truthy),
            )
        };
    let rerun = rerun || query.get("rerun").is_some_and(truthy);
    let full = full || query.get("full").is_some_and(truthy);
    let recorded = if rerun {
        // the recorded profile, including its custom rules, extras and input graphs
        let record = ds.read_reasoning();
        let info = record
            .as_ref()
            .ok_or_else(|| err(StatusCode::CONFLICT, "no recorded reasoning to re-run"))?;
        let conflict = |e: sparkles::Error| err(StatusCode::CONFLICT, e.to_string());
        Some((
            info.profile().map_err(conflict)?,
            info.extras().map_err(conflict)?,
            info.run_inputs().map_err(conflict)?,
        ))
    } else {
        None
    };
    let inputs = match (&recorded, asked_inputs) {
        (Some((_, _, i)), None) => i.clone(),
        (_, Some(i)) => i,
        (None, None) => Default::default(),
    };
    inputs.validate().map_err(|e| bad(format!("{e:#}")))?;
    let extras = match &recorded {
        Some((_, e, _)) => e.clone(),
        None => sparkles_reasoner::Extras::parse(&vocabularies, geo_default_geometry)
            .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?,
    };
    extras
        .validate()
        .map_err(|e| err(StatusCode::NOT_IMPLEMENTED, format!("{e:#}")))?;
    let profile: sparkles_reasoner::Profile = if let Some((p, _, _)) = recorded {
        p
    } else if profile_name == "rules" {
        sparkles_reasoner::Profile::Rules(rules.unwrap_or_default())
    } else {
        profile_name.parse().map_err(|_| {
            err(
                StatusCode::BAD_REQUEST,
                format!("unknown profile '{profile_name}'"),
            )
        })?
    };
    sparkles_reasoner::refuse_query_only(&profile)
        .map_err(|e| err_code(StatusCode::BAD_REQUEST, "reasoning-profile", e.to_string()))?;
    task_start_check(&st, None, &name)?;
    let task = crate::reasoning::start_reason(
        &st,
        ds,
        profile,
        extras,
        inputs,
        crate::reasoning::Trigger::Request,
        !full,
        refresh,
        threads,
        max_inferred,
    );
    Ok((StatusCode::ACCEPTED, Json(task)).into_response())
}

#[cfg(feature = "reasoning")]
async fn unreason(State(st): St, Path(name): Path<String>) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    let st2 = st.clone();
    blocking(move || {
        let n = ds.dataset.reasoning().clear()?;
        st2.save_registry()?;
        Ok(Json(json!({ "removed": n })).into_response())
    })
    .await
}

#[cfg(not(feature = "reasoning"))]
async fn reason() -> ApiResult {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "built without the `reasoning` feature",
    ))
}

#[cfg(not(feature = "reasoning"))]
async fn unreason() -> ApiResult {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "built without the `reasoning` feature",
    ))
}

/// `PUT /$/reason/{ds}/auto`: the dataset's own automatic re-run setting,
/// `{"enabled": bool, "debounceSeconds"?: number, "maxDelaySeconds"?: number}`. Answers
/// with the reasoning status.
async fn reason_auto_set(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(body): AdminBody,
) -> ApiResult<Json<J>> {
    let bad = |m: &str| err(StatusCode::BAD_REQUEST, m.to_string());
    let v: J = serde_json::from_slice(&body).map_err(|e| bad(&e.to_string()))?;
    let enabled = v["enabled"]
        .as_bool()
        .ok_or_else(|| bad("enabled must be true or false"))?;
    let secs = |k: &str| match &v[k] {
        J::Null => Ok(None),
        x => x
            .as_f64()
            .filter(|s| s.is_finite() && (0.0..=86_400.0 * 365.0).contains(s))
            .map(Some)
            .ok_or_else(|| bad(&format!("{k} must be a number of seconds"))),
    };
    let setting = crate::state::AutoSetting {
        enabled,
        debounce_seconds: secs("debounceSeconds")?,
        max_delay_seconds: secs("maxDelaySeconds")?,
    };
    set_auto(&st, &name, Some(setting)).await
}

/// `DELETE /$/reason/{ds}/auto`: the dataset follows the server's `--auto-reason`
/// again.
async fn reason_auto_clear(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    set_auto(&st, &name, None).await
}

#[cfg(not(feature = "reasoning"))]
async fn set_auto(
    _: &Arc<AppState>,
    _: &str,
    _: Option<crate::state::AutoSetting>,
) -> ApiResult<Json<J>> {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "built without the `reasoning` feature",
    ))
}

#[cfg(feature = "reasoning")]
async fn set_auto(
    st: &Arc<AppState>,
    name: &str,
    auto: Option<crate::state::AutoSetting>,
) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(st, name)?;
    let Some(mut info) = ds.read_reasoning().clone() else {
        return Err(err(
            StatusCode::CONFLICT,
            "no recorded reasoning: materialize inferences first",
        ));
    };
    info.auto = auto;
    let st2 = st.clone();
    let ds2 = ds.clone();
    blocking(move || {
        ds2.set_reasoning(Some(info))?;
        st2.save_registry()?;
        Ok(())
    })
    .await?;
    Ok(Json(crate::reasoning::status_json(st, &ds)))
}

/// `PUT /$/reason/{ds}/query`: the dataset's query-time reasoning setting (spec F17
/// §2.2): the mode of a query that names none, the profile and rules that derive on
/// demand, the input graphs, the derivation budget and whether `auto` reads a stale
/// materialization. Answers with the setting as `GET` does.
async fn reason_query_set(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    AdminBody(body): AdminBody,
) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    let setting: sparkles::reasoning::QuerySetting = serde_json::from_slice(&body)
        .map_err(|e| err_code(StatusCode::BAD_REQUEST, "reasoning-setting", e.to_string()))?;
    setting
        .validate()
        .map_err(|e| err_code(StatusCode::BAD_REQUEST, "reasoning-setting", e.to_string()))?;
    let st2 = st.clone();
    blocking(move || {
        ds.dataset.set_query_reasoning(Some(setting))?;
        Ok(Json(query_setting_json(Some(&*st2), &ds, &p)))
    })
    .await
}

/// `GET /$/reason/{ds}/query`: the query-time reasoning setting, with the status of the
/// cache of derived tables for callers with the metrics permission, and under `owl-ql`
/// the profile check of the ontology the caller reads.
async fn reason_query_get(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    blocking(move || Ok(Json(query_setting_json(Some(&*st), &ds, &p)))).await
}

/// `DELETE /$/reason/{ds}/query`: queries read the materialized inferences again, and
/// derivation on demand needs a profile or a materialization.
async fn reason_query_clear(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    let ds2 = ds.clone();
    blocking(move || Ok(ds2.dataset.set_query_reasoning(None)?)).await?;
    Ok(Json(query_setting_json(None, &ds, &p)))
}

/// The query-time reasoning setting as `GET /$/reason/{ds}/query` answers it: the
/// setting's members, `tables`, the process-wide cache of derived tables, for a caller
/// with the metrics permission, and, with `st`, `owlQl`, the axioms the OWL 2 QL
/// rewriting reads and ignores in the graphs the caller reads.
fn query_setting_json(st: Option<&AppState>, ds: &Dataset, p: &Principal) -> J {
    let mut body = ds
        .dataset
        .query_reasoning()
        .and_then(|s| serde_json::to_value(&s).ok())
        .unwrap_or_else(|| json!({}));
    if p.has(ServerPerm::Metrics)
        && let Some(tables) = crate::server_memory::derived_table_cache_stats()
    {
        body["tables"] = tables;
    }
    // under owl-ql, the profile check of the ontology the caller can read (spec F17 §7)
    #[cfg(feature = "reasoning")]
    if let Some(st) = st {
        let opts = CallerContext::for_caller(st, ds, p).read_options();
        match ds.dataset.owl_ql_status(&opts) {
            Ok(Some(check)) => body["owlQl"] = check,
            Ok(None) => {}
            Err(e) => body["owlQl"] = json!({ "error": e.to_string() }),
        }
    }
    #[cfg(not(feature = "reasoning"))]
    let _ = st;
    body
}

/// `GET /$/reason/{ds}`: the reasoning status, with the freshness of the inferences.
async fn reason_status(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    Ok(Json(match crate::reasoning::status_json(&st, &ds) {
        J::Null => json!({ "reasoning": null, "head": ds.store.head_commit().seq }),
        s => s,
    }))
}

/// `GET /$/reason/{ds}/diagnostics`: inconsistency checks over data (and inferences).
#[cfg(feature = "reasoning")]
async fn reason_diagnostics(
    State(st): St,
    Path(name): Path<String>,
    Extension(principal): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    use sparkles_reasoner::diagnostics::{self, Closure, DiagnoseOptions, ReportContext};
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    // JSON unless `format=turtle` or an Accept header that prefers Turtle
    const OFFERS: [&str; 2] = ["application/json", "text/turtle"];
    let turtle = match params.get("format") {
        Some("json") => false,
        Some("turtle" | "ttl") => true,
        Some(f) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("unknown report format '{f}' (expected json or turtle)"),
            ));
        }
        None => {
            let accept = headers
                .get(header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("*/*");
            negotiate(accept, &OFFERS) == Some(1)
        }
    };
    let checks: Vec<String> = params
        .get("checks")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .collect();
    if let Err(bad) = diagnostics::select_checks(&checks) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("unknown diagnostics check '{bad}'"),
        ));
    }
    let limit = match params.get("limit") {
        None => 100,
        Some(l) => l
            .parse::<usize>()
            .ok()
            .filter(|l| (1..=diagnostics::MAX_LIMIT).contains(l))
            .ok_or_else(|| {
                err(
                    StatusCode::BAD_REQUEST,
                    format!("limit must be between 1 and {}", diagnostics::MAX_LIMIT),
                )
            })?,
    };
    let closure = match params.get("closure") {
        None => Closure::Subclass,
        Some(c) => Closure::parse(c).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                format!("unknown closure '{c}' (expected subclass or none)"),
            )
        })?,
    };
    let graphs = diagnostics::parse_graphs(&params.all("graph")).map_err(|bad| {
        err(
            StatusCode::BAD_REQUEST,
            format!("graph must be default or an absolute IRI, not '{bad}'"),
        )
    })?;
    let justify = match params.get("justify") {
        None | Some("false" | "0") => false,
        Some("true" | "1" | "") => true,
        _ => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "justify must be true or false",
            ));
        }
    };
    let max_checks = match params.get("maxChecks") {
        None => 500,
        Some(value) => value
            .parse::<usize>()
            .ok()
            .filter(|checks| (1..=100_000).contains(checks))
            .ok_or_else(|| {
                err(
                    StatusCode::BAD_REQUEST,
                    "maxChecks must be between 1 and 100000",
                )
            })?,
    };
    let max_result_bytes = st.limits.max_result_bytes;
    let mut analysis = sparkles::reasoning::analysis::AnalysisOptions::default();
    entailments::options(&st, &principal, &ds.name, &mut analysis);
    let (cancel, _guard) = cancel_on_drop();
    analysis.cancel = Some(cancel);
    let reasoning = ds.dataset.reasoning();
    // the inferences follow from the default graph: included by default when it is checked
    let inferences = reasoning.record().is_some()
        && match params.get("reasoning") {
            Some(v) => sparkles::reasoning::ReasoningMode::from_param(Some(v)).reads_inferences(),
            None => graphs.is_empty() || graphs.iter().any(|g| g == diagnostics::DEFAULT_GRAPH),
        };
    let mut prefixes: Vec<(String, String)> = ds.store.prefixes().into_iter().collect();
    prefixes.retain(|(_, ns)| !ns.is_empty());
    let opts = DiagnoseOptions {
        checks,
        limit,
        inferences,
        graphs,
        closure,
        timeout: Some(timeout_param(&st, &params)),
        prefixes,
        // the admitted grant, read on the request's task before the blocking thread
        grant: crate::server_memory::current_grant(),
    };
    blocking(move || {
        let supports = if justify {
            Some(reasoning.diagnostics_justified(&opts, &analysis, max_checks)?)
        } else {
            None
        };
        let diagnostics = match &supports {
            Some(supports) => supports.diagnostics.clone(),
            None => reasoning.diagnostics(&opts)?,
        };
        let (report, mut j) = crate::reasoning::diagnostics_render(&ds.name, diagnostics);
        if let Some(supports) = &supports {
            supports.attach(&mut j);
        }
        let seq = j["commit"].as_u64().unwrap_or(0);
        let r = if turtle {
            let inf = &j["scope"]["inferences"];
            let mut ttl = report.to_turtle(&ReportContext {
                dataset: Some(&ds.name),
                profile: inf["profile"].as_str(),
                stale: inf["stale"].as_bool(),
                commits_since: inf["commitsSince"].as_u64(),
                prefixes: &opts.prefixes,
            });
            if let Some(supports) = &supports {
                ttl.push_str(&supports.supports.to_turtle());
            }
            entailments::output(
                ttl.into_bytes(),
                "text/turtle; charset=utf-8",
                max_result_bytes,
            )?
        } else {
            entailments::output(
                serde_json::to_vec(&j).unwrap(),
                "application/json",
                max_result_bytes,
            )?
        };
        Ok(with_commit(r, &ds, seq))
    })
    .await
}

#[cfg(not(feature = "reasoning"))]
async fn reason_diagnostics() -> ApiResult {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "built without the `reasoning` feature",
    ))
}

/// Add `Sparkles-Inferences` to a read of commit `seq` that `included` the inferred
/// graph, when those inferences are not known to be fresh.
fn with_inferences(mut r: Response, ds: &Dataset, included: bool, seq: u64) -> Response {
    if included && let Some(v) = crate::reasoning::inferences_header(ds, seq) {
        r.headers_mut()
            .insert(crate::reasoning::SPARKLES_INFERENCES, v);
    }
    r
}

/// Add `Sparkles-Inferences: stale` to a historical read whose `auto` reasoning read a
/// stale materialization under the dataset's `"stale": "allow"` (spec F17 §4.2). The
/// freshness of other historical reads is not reported.
pub(crate) fn with_historical_stale_read(
    mut r: Response,
    applied: Option<&sparkles::sparql::reasoning::Applied>,
) -> Response {
    if applied.is_some_and(|a| {
        matches!(
            a.materialization,
            sparkles::sparql::reasoning::Materialization::StaleRead { .. }
        )
    }) {
        r.headers_mut().insert(
            crate::reasoning::SPARKLES_INFERENCES,
            header::HeaderValue::from_static("stale"),
        );
    }
    r
}

/// Whether `p` may see task `t`: read on its dataset or the dataset it creates;
/// `server-admin` for a server-scoped task (no dataset).
/// The figures of the cache of view-only algorithm runs, for `/metrics`.
pub(crate) fn algo_view_metrics(out: &mut String) {
    algo::view::metrics(out);
}

fn task_visible(st: &AppState, p: &Principal, t: &crate::state::Task) -> bool {
    // a background view-only run is followed by the callers that started or joined it,
    // whose view may be restricted
    if t.kind == algo::view::TASK && algo::view::follows(st, &t.id, &t.dataset, p) {
        return true;
    }
    if t.dataset.is_empty() {
        return p.has(crate::auth::ServerPerm::ServerAdmin);
    }
    // a task acts on a whole dataset: hidden from callers who see only some of its graphs
    let sees = |ds: &str| p.can(ds, Level::Read) && !p.restricted(ds);
    // A task whose detail shows branches, such as a merge's gate verdict and conflicts,
    // is visible only to callers who may read each of those branches whole. A grant on
    // a name follows the branch listed under it now, so once the dataset or a branch
    // was replaced or renamed, only server admins see the task.
    if !t.branches.is_empty() {
        let same = st.get(&t.dataset).is_some_and(|ds| {
            Some(ds.store.owner_dataset_id()) == t.dataset_id
                && t.branches
                    .iter()
                    .all(|(b, id)| ds.store.branch_id_of(b).is_ok_and(|now| now == *id))
        });
        if !same {
            return p.has(crate::auth::ServerPerm::ServerAdmin);
        }
        return t.branches.iter().all(|(b, _)| {
            let q = crate::auth::on_branch(&t.dataset, b);
            p.level(&q).is_some_and(|l| l >= Level::Read) && !p.restricted(&q)
        });
    }
    sees(&t.dataset) || t.target.as_deref().is_some_and(sees)
}

/// A task as `p` sees it: without `server-admin`, absolute paths in its message and in
/// the strings of its `detail` are cut to their last component (`backup written to
/// …/wiki_2026-01-01.nq.zst`).
fn task_for(p: &Principal, t: &crate::state::Task) -> crate::state::Task {
    let mut t = t.clone();
    if !p.has(crate::auth::ServerPerm::ServerAdmin) {
        if let Some(m) = &t.message {
            t.message = Some(redact_paths(m));
        }
        if let Some(d) = &mut t.detail {
            redact_json_paths(d);
        }
    }
    t
}

/// [`redact_paths`] on every string of a JSON value.
pub(crate) fn redact_json_paths(v: &mut J) {
    match v {
        J::String(s) => *s = redact_paths(s),
        J::Array(a) => a.iter_mut().for_each(redact_json_paths),
        J::Object(o) => o.values_mut().for_each(redact_json_paths),
        _ => {}
    }
}

/// `msg` with every absolute path (a word starting with `/` and holding another `/`)
/// cut to `…/` and its last component.
pub(crate) fn redact_paths(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg;
    while let Some(i) = rest.find('/') {
        let at_word = i == 0 || rest[..i].ends_with([' ', '\'', '"', '(', '[', '=', '`']);
        let end = rest[i..]
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | ')' | ']' | ',' | '`'))
            .map_or(rest.len(), |e| i + e);
        let word = &rest[i..end];
        // trailing punctuation of the sentence
        let core = word.trim_end_matches([':', ';', '.', ',']);
        // a path, not a dataset (`/ds`) or a URL (`http://…`)
        let path = at_word
            && core
                .trim_end_matches('/')
                .get(1..)
                .is_some_and(|w| w.contains('/'));
        out.push_str(&rest[..i]);
        if path {
            let last = core.trim_end_matches('/').rsplit('/').next().unwrap_or("");
            out.push_str("…/");
            out.push_str(last);
            out.push_str(&word[core.len()..]);
        } else {
            out.push_str(word);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

async fn list_tasks(State(st): St, Extension(p): Extension<Principal>) -> Json<J> {
    let tasks: Vec<_> = st
        .tasks
        .lock()
        .iter()
        .filter(|t| task_visible(&st, &p, t))
        .map(|t| task_for(&p, t))
        .collect();
    Json(serde_json::to_value(tasks).unwrap())
}

async fn get_task(
    State(st): St,
    Path(id): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    st.tasks
        .lock()
        .iter()
        .find(|t| t.id == id && task_visible(&st, &p, t))
        .map(|t| Json(serde_json::to_value(task_for(&p, t)).unwrap()))
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "no such task"))
}

/// `DELETE /$/tasks/{id}`: cancel a task. Needs `admin` on the task's dataset
/// (`server-admin` for a server-scoped task), or for a background view-only algorithm
/// run, to be the caller that started it. `202` with the task when it accepted,
/// `409 not-cancellable` when it does not accept cancellation or has finished.
async fn cancel_task(
    State(st): St,
    Path(id): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult {
    let Some(t) = st
        .tasks
        .lock()
        .iter()
        .find(|t| t.id == id && task_visible(&st, &p, t))
        .cloned()
    else {
        return Err(err(StatusCode::NOT_FOUND, "no such task"));
    };
    let allowed = if t.dataset.is_empty() {
        p.has(crate::auth::ServerPerm::ServerAdmin)
    } else {
        // a projection may be cancelled by anyone who could have started it: `read` on
        // the whole dataset
        p.can(&t.dataset, Level::Admin)
            // the caller that started a background view-only run may cancel it
            || (t.kind == algo::view::TASK && algo::view::started(&st, &t.id, &t.dataset, &p))
            || (t.kind == crate::projection::TASK
                && p.can(&t.dataset, Level::Read)
                && !p.restricted(&t.dataset))
    };
    if !allowed {
        let msg = if t.dataset.is_empty() {
            "server-admin permission required".to_string()
        } else {
            format!("admin access to /{} required", t.dataset)
        };
        return Ok(crate::auth::forbidden(&p, &msg));
    }
    match st.cancel_task(&id) {
        Some(Ok(t)) => Ok((StatusCode::ACCEPTED, Json(task_for(&p, &t))).into_response()),
        Some(Err(t)) => {
            let why = if t.active() {
                "does not accept cancellation"
            } else {
                "has finished"
            };
            Err(ApiError(
                StatusCode::CONFLICT,
                json!({ "error": format!("task {id} {why}"), "code": "not-cancellable" }),
            ))
        }
        None => Err(err(StatusCode::NOT_FOUND, "no such task")),
    }
}

// ------------------------------------------------------------------- SHACL ------

/// Fuseki's SHACL service: `POST /{ds}/shacl?graph=default|union|<iri>` with the
/// shapes graph as the body; answers with the validation report.
///
/// `target` may repeat, up to [`MAX_FOCUS_NODES`] times, to validate a set of nodes.
/// `shapes=guard` or `shapes=<graph IRI>` takes the shapes from the write-time guard or
/// from a graph of the dataset instead of the body, which must then be empty or a form
/// of further parameters (spec U07 §11.3).
#[cfg(feature = "shacl")]
async fn shacl(
    State(st): St,
    Path(name): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    QueryBody(body): QueryBody,
) -> ApiResult {
    use crate::shacl::ReportFormat;
    use crate::validation_common::GraphParam;
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    let ct = content_type(&headers);
    // a named source: the body holds no shapes, at most a form of parameters
    let source = params.get("shapes").map(str::to_string);
    let stored_blank_nodes = match params.get("storedBlankNodes") {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "storedBlankNodes must be true or false",
            ));
        }
    };
    if stored_blank_nodes && source.is_some() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "storedBlankNodes applies only to an inline RDF draft, not shapes=",
        ));
    }
    let mut body = body;
    if source.is_some() {
        if ct == "application/x-www-form-urlencoded" {
            params.extend_form(&body);
            body = Default::default();
        } else if !body.iter().all(u8::is_ascii_whitespace) {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "give the shapes in the body or name them with shapes=, not both",
            ));
        }
    }
    // Turtle unless the content type names another RDF syntax or SHACLC
    // (`text/shaclc`); curl's default `application/x-www-form-urlencoded` is Turtle, and
    // so is `text/plain`, as Turtle is a superset of N-Triples
    let format = match ct.as_str() {
        "text/plain" => sparkles_shacl::ShapesSyntax::default(),
        ct => sparkles_shacl::ShapesSyntax::from_media_type(ct).unwrap_or_default(),
    };
    if stored_blank_nodes && format == sparkles_shacl::ShapesSyntax::Compact {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "storedBlankNodes needs RDF with explicit blank labels, not SHACLC",
        ));
    }
    let guard_shapes =
        match source.as_deref() {
            None => None,
            Some("guard") => {
                if params.has("graph") {
                    return Err(err(
                        StatusCode::BAD_REQUEST,
                        "shapes=guard validates the guard's data graph: leave out graph",
                    ));
                }
                match ds.validation.read().as_ref() {
                Some(g) => Some(g.shacl().cloned().ok_or_else(|| {
                    err(StatusCode::BAD_REQUEST, format!(
                            "the write-time guard of /{} validates ShEx: use /{}/shex?schema=guard",
                            ds.name, ds.name
                        ))
                })?),
                None => {
                    return Err(err(
                        StatusCode::NOT_FOUND,
                        format!("/{} has no write-time validation", ds.name),
                    ));
                }
            }
            }
            Some(iri) => {
                oxrdf::NamedNode::new(iri).map_err(|e| {
                    err(
                        StatusCode::BAD_REQUEST,
                        format!("invalid shapes '{iri}' (guard or a graph IRI): {e}"),
                    )
                })?;
                None
            }
        };
    let shapes_graph = source.filter(|s| s != "guard");
    let graph = GraphParam::parse(params.get("graph").unwrap_or("default"))
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    // Fuseki's `?target=`: validate one node, an IRI or a prefixed name of the dataset's
    // prefixes; repeated, a set of nodes
    let given = params.all("target");
    if given.len() > MAX_FOCUS_NODES {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "too many targets: {} (at most {MAX_FOCUS_NODES})",
                given.len()
            ),
        ));
    }
    let bound = crate::settings::prefixes::bound(&st, &ds);
    let targets = given
        .iter()
        .map(|t| shacl_target(t, &bound))
        .collect::<ApiResult<Vec<_>>>()?;
    let rfmt = match params.get("format") {
        Some(f) => ReportFormat::from_name(f).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                format!("unknown report format '{f}'"),
            )
        })?,
        None => {
            let accept = headers
                .get(header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("*/*");
            negotiate(accept, &ReportFormat::OFFERS)
                .and_then(|i| ReportFormat::from_name(ReportFormat::OFFERS[i]))
                .unwrap_or(ReportFormat::Rdf(RdfFormat::Turtle))
        }
    };
    let use_inferred = reasoning_mode(&ds, &params).reads_inferences();
    let has_inferred = ds.read_reasoning().is_some();
    let timeout = timeout_param(&st, &params);
    let at = history::at_param(&params)?;
    // a client that disconnects stops the validation at its next check
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    let max_bytes = st.limits.max_result_bytes;
    let max_results = crate::validation_common::max_results(&st.limits);
    let too_large = move |requested: u64| -> ApiError {
        Error::BudgetExceeded(sparkles::Budget {
            kind: BudgetKind::ResultBytes,
            limit: max_bytes.unwrap_or(u64::MAX),
            requested,
        })
        .into()
    };
    blocking(move || {
        let past = QueryOptions {
            timeout: Some(timeout),
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let (snap, resolved) = history::snapshot_for(&ds, at.as_ref(), &past)?;
        let inferred = has_inferred.then_some(INFERRED_GRAPH);
        // the shapes, and the data graph they are validated on
        let (shapes, mut opts) = if let Some(g) = &guard_shapes {
            // the guard's shapes as they are now, on its data graph at the state read
            let Some(o) = g.data_graph_options(&snap) else {
                // none of the guard's data graphs exists: nothing to validate
                let empty = sparkles_shacl::ValidationReport {
                    conforms: true,
                    results: Vec::new(),
                };
                let buf = crate::shacl::write_report(&empty, rfmt)?;
                let resp = ([(header::CONTENT_TYPE, rfmt.media_type())], buf).into_response();
                let resp = with_commit(resp, &ds, snap.commit);
                return Ok(history::history_headers(resp, resolved.as_ref(), &uri));
            };
            (g.shapes(), o)
        } else {
            let shapes = match &shapes_graph {
                Some(iri) => {
                    if !crate::validation_common::graph_exists(&snap, iri) {
                        return Err(err(
                            StatusCode::NOT_FOUND,
                            format!("no such shapes graph: <{iri}>"),
                        ));
                    }
                    sparkles_shacl::Shapes::from_store_graphs_with(
                        &snap,
                        std::slice::from_ref(iri),
                        None,
                    )
                    .map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?
                }
                None => {
                    let text = std::str::from_utf8(&body)
                        .map_err(|_| err(StatusCode::BAD_REQUEST, "shapes graph is not UTF-8"))?;
                    let parsed = if stored_blank_nodes {
                        sparkles_shacl::syntax::read_document(text, format, None).and_then(|doc| {
                            sparkles_shacl::Shapes::from_graph_with_stored_blank_nodes(doc.graph)
                        })
                    } else {
                        sparkles_shacl::Shapes::parse(text, format, None)
                    };
                    parsed.map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?
                }
            };
            if let GraphParam::Named(iri) = &graph
                && !crate::validation_common::graph_exists(&snap, iri)
            {
                return Err(err(
                    StatusCode::NOT_FOUND,
                    format!("no such graph: <{iri}>"),
                ));
            }
            let mut opts = crate::shacl::validate_options(&snap, &graph, inferred, use_inferred)?;
            // a shapes graph of the dataset is not part of the data it validates
            if let Some(iri) = &shapes_graph {
                opts.exclude_graphs.push(iri.clone());
            }
            (std::sync::Arc::new(shapes), opts)
        };
        opts.timeout = Some(timeout);
        opts.cancel = Some(cancel);
        opts.max_results = max_results;
        opts.pool = crate::validation_common::validation_pool();
        let t = std::time::Instant::now();
        let _validate = tracing::info_span!(target: "sparkles::http", "shacl.validate").entered();
        let report = match targets.as_slice() {
            [] => sparkles_shacl::validate(&snap, &shapes, &opts),
            [node] => sparkles_shacl::validate_node(&snap, &shapes, node, &opts),
            nodes => sparkles_shacl::validate_nodes(&snap, &shapes, nodes, &opts),
        }
        .map_err(|e| {
            let msg = format!("{e:#}");
            if let Some(r) = e.downcast_ref::<sparkles_shacl::TooManyResults>() {
                // the report would be at least this large
                return too_large(
                    (r.limit as u64 + 1) * crate::validation_common::MIN_RESULT_BYTES,
                );
            }
            match e.downcast::<Error>() {
                Ok(e) => ApiError::from(e),
                Err(_) if msg.contains("timed out") => err(StatusCode::REQUEST_TIMEOUT, msg),
                Err(_) if msg.contains("cancelled") => ApiError::from(Error::Cancelled),
                Err(_) => err(StatusCode::BAD_REQUEST, msg),
            }
        })?;
        tracing::debug!(
            target: "sparkles::http",
            "SHACL validation of /{} in {:?}: {} results",
            ds.name,
            t.elapsed(),
            report.results.len()
        );
        let buf = crate::shacl::write_report(&report, rfmt)?;
        drop(report);
        if max_bytes.is_some_and(|m| buf.len() as u64 > m) {
            return Err(too_large(buf.len() as u64));
        }
        let resp = ([(header::CONTENT_TYPE, rfmt.media_type())], buf).into_response();
        let resp = with_commit(resp, &ds, snap.commit);
        let resp = history::history_headers(resp, resolved.as_ref(), &uri);
        let inferences = if guard_shapes.is_some() {
            opts.extra_graphs.iter().any(|g| g == INFERRED_GRAPH)
        } else {
            has_inferred && use_inferred
        };
        Ok(with_inferences(resp, &ds, inferences, snap.commit))
    })
    .await
}

/// The most focus nodes one validation request may name (`target` of `/{ds}/shacl`, the
/// associations of a `/{ds}/shex` shape map under `schema=guard`).
#[cfg_attr(not(any(feature = "shacl", feature = "shex")), allow(dead_code))]
pub(crate) const MAX_FOCUS_NODES: usize = 1000;

/// The node of a SHACL `?target=`: a prefixed name of `prefixes` expanded, an IRI in
/// angle brackets or bare, or a blank node label `_:b…` of a stored blank node.
#[cfg(feature = "shacl")]
fn shacl_target(
    t: &str,
    prefixes: &std::collections::BTreeMap<String, String>,
) -> ApiResult<oxrdf::Term> {
    if let Some(label) = t.strip_prefix("_:") {
        return oxrdf::BlankNode::new(label)
            .map(oxrdf::Term::BlankNode)
            .map_err(|e| {
                err(
                    StatusCode::BAD_REQUEST,
                    format!("invalid target '{t}': {e}"),
                )
            });
    }
    let iri = if let Some(inner) = t.strip_prefix('<').and_then(|r| r.strip_suffix('>')) {
        inner.to_string()
    } else {
        match t.split_once(':') {
            Some((p, local)) if !local.starts_with("//") => match prefixes.get(p) {
                Some(ns) => format!("{ns}{local}"),
                None => t.to_string(),
            },
            _ => t.to_string(),
        }
    };
    oxrdf::NamedNode::new(iri)
        .map(oxrdf::Term::NamedNode)
        .map_err(|e| {
            err(
                StatusCode::BAD_REQUEST,
                format!("invalid target '{t}': {e}"),
            )
        })
}

/// `GET /$/skos/shapes`: the built-in SKOS shapes as Turtle (`sparkles::skos`).
async fn skos_shapes() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/turtle; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        sparkles::skos::SHAPES,
    )
        .into_response()
}

#[cfg(not(feature = "shacl"))]
async fn forms_model() -> ApiResult {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "built without the `shacl` feature",
    ))
}

#[cfg(not(feature = "shacl"))]
async fn forms_check() -> ApiResult {
    forms_model().await
}

#[cfg(not(feature = "shacl"))]
async fn forms_save() -> ApiResult {
    forms_model().await
}

#[cfg(not(feature = "shacl"))]
async fn shacl() -> ApiResult {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "built without the `shacl` feature",
    ))
}

#[cfg(test)]
mod budgets_tests;
#[cfg(test)]
mod compress_tests;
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
mod nesting_tests;
#[cfg(test)]
mod obs_tests;
#[cfg(test)]
mod patch_tests;
#[cfg(test)]
mod pool_tests;
#[cfg(all(test, feature = "reasoning"))]
mod reason_limit_tests;
#[cfg(test)]
mod router_tests;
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

#[cfg(test)]
mod spool_tests {
    use super::*;

    /// A protobuf body with two copies of `literal`, which N-Quads escapes to twice its
    /// size when it is newlines.
    fn expanding_body(literal: &str) -> Vec<u8> {
        let mut writer =
            jena_formats::RdfWriter::new(jena_formats::JenaFormat::Protobuf, Vec::new());
        for subject in ["urn:s", "urn:t"] {
            writer
                .quad(&oxrdf::Quad::new(
                    oxrdf::NamedNode::new(subject).unwrap(),
                    oxrdf::NamedNode::new("urn:p").unwrap(),
                    oxrdf::Literal::new_simple_literal(literal),
                    oxrdf::GraphName::DefaultGraph,
                ))
                .unwrap();
        }
        writer.finish().unwrap()
    }

    #[test]
    fn wire_body_is_read_in_place_and_held_to_the_decompressed_cap() {
        let literal = "\n".repeat(5 << 20);
        let body = expanding_body(&literal);
        for spooled in [false, true] {
            let make = || {
                if spooled {
                    let mut f = tempfile::NamedTempFile::new().unwrap();
                    std::io::Write::write_all(&mut f, &body).unwrap();
                    Spooled::File(f)
                } else {
                    Spooled::Memory(body.clone())
                }
            };
            // the body is read as it is, with no copy of its N-Quads rewritten
            let (src, guard) = make().into_source(jena_formats::JenaFormat::Protobuf, None, None);
            let (quads, _) = sparkles::io::parse_to_vec(&src).unwrap();
            assert_eq!(quads.len(), 2, "{spooled}");
            assert_eq!(
                quads[0].object,
                oxrdf::Literal::new_simple_literal(literal.clone()).into()
            );
            drop(guard);
            // the cap counts the body's bytes
            let (src, _guard) =
                make().into_source(jena_formats::JenaFormat::Protobuf, None, Some(1 << 20));
            assert!(
                matches!(
                    sparkles::io::parse_to_vec(&src),
                    Err(Error::BudgetExceeded(_))
                ),
                "{spooled}"
            );
        }
    }

    #[tokio::test]
    async fn large_bodies_are_spooled_to_a_file() {
        let data: Vec<u8> = (0..1000u32).flat_map(|i| i.to_le_bytes()).collect();
        let limits = crate::state::Limits::default();
        let mut budget = BodyBudget::new(&limits);
        let Ok(small) =
            spool_after(axum::body::Body::from(data.clone()), 1 << 20, &mut budget).await
        else {
            panic!("spooling failed")
        };
        assert!(matches!(&small, Spooled::Memory(b) if *b == data));
        let mut budget = BodyBudget::new(&limits);
        let Ok(Spooled::File(f)) =
            spool_after(axum::body::Body::from(data.clone()), 100, &mut budget).await
        else {
            panic!("expected a file")
        };
        assert_eq!(std::fs::read(f.path()).unwrap(), data);
        let path = f.path().to_path_buf();
        let (src, guard) = Spooled::File(f).into_source(RdfFormat::NTriples, None, None);
        assert!(matches!(src.data, sparkles::io::SourceData::File(ref p) if *p == path));
        drop(guard);
        assert!(!path.exists(), "the temporary file goes with its guard");
    }
}

#[cfg(test)]
mod tests {
    use super::{negotiate, syntax_error_body};

    #[test]
    fn writer_busy_maps_to_service_unavailable() {
        use super::{ApiError, Error, StatusCode};

        let busy = ApiError::from(Error::WriterBusy);
        assert_eq!(busy.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            busy.1,
            serde_json::json!({"error": "another write is in progress"})
        );
        for (error, expected) in [
            (
                Error::PreconditionFailed("changed".into()),
                StatusCode::PRECONDITION_FAILED,
            ),
            (
                Error::NotPermitted("protected".into()),
                StatusCode::FORBIDDEN,
            ),
            (Error::Poisoned, StatusCode::SERVICE_UNAVAILABLE),
        ] {
            assert_eq!(ApiError::from(error).0, expected);
        }
    }

    #[test]
    fn syntax_errors() {
        let b = syntax_error_body("SPARQL syntax error: error at 3:2: expected OPTIONAL");
        assert_eq!(b["line"], 3);
        assert_eq!(b["column"], 2);
        assert_eq!(
            b["error"],
            "SPARQL syntax error at line 3, column 2: expected OPTIONAL"
        );
        assert!(b.get("detail").is_none());

        let long = format!(
            "SPARQL syntax error: error at 1:41: expected one of {}",
            "\"x\", ".repeat(100)
        );
        let b = syntax_error_body(&long);
        assert_eq!(b["line"], 1);
        assert!(b["error"].as_str().unwrap().ends_with('…'));
        assert!(b["error"].as_str().unwrap().chars().count() <= 161);
        assert_eq!(b["detail"], long.as_str());

        assert_eq!(
            syntax_error_body("something else")["error"],
            "something else"
        );
    }

    #[test]
    fn content_negotiation() {
        let offers = [
            "application/sparql-results+json",
            "text/csv",
            "application/sparql-results+xml",
        ];
        assert_eq!(negotiate("text/csv", &offers), Some(1));
        assert_eq!(negotiate("*/*", &offers), Some(0));
        assert_eq!(
            negotiate("text/csv;q=0.5, application/sparql-results+xml", &offers),
            Some(2)
        );
        assert_eq!(negotiate("text/*", &offers), Some(1));
        assert_eq!(negotiate("image/png", &offers), None);
    }
}
