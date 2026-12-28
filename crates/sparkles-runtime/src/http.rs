//! Shared HTTP request/response substrate used by `sparkles-runtime` domain routes and
//! re-exported by `sparkles-http`.
//!
//! To keep the workspace crate graph strictly acyclic (`sparkles-runtime` -> `sparkles-http`
//! -> `sparkles-mcp` / `sparkles-server`), the HTTP server router (`router`,
//! `router_with_extra`, `ExtraRoutes`), SPARQL/GSP/Fuseki protocol handlers, query runner
//! (`run_query`), and cache warming (`warm`) live in the downstream `sparkles_http` crate
//! rather than being re-exported here.

use crate::auth::{Level, Principal};
use crate::obs::{CancelOnDrop, Outcome, RequestReport};
use crate::state::{AppState, Dataset, DbType};
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, extract::State};
use oxrdfio::RdfFormat;
use serde_json::{Value as J, json};
use sparkles::BudgetKind;
use sparkles::Error;
use sparkles::index::Perm;
use sparkles::io::Source;
use sparkles::sparql::QueryOptions;
use sparkles::sparql::results::{self, SolutionsFormat};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

pub mod body;
pub mod branch_ctx;
pub mod caller;
pub mod catalog;
#[cfg(feature = "ontology")]
pub mod coedit;
pub mod conditional;
pub mod describe_ctx;
pub mod dry_run_ctx;
pub mod errors;
pub mod history_ctx;
pub mod params;
pub mod policy;
#[cfg(any(test, feature = "failpoints"))]
pub mod probe;
pub mod queries_ctx;
pub mod self_service;
pub mod stream_abort;
pub mod tasks_ctx;
pub mod validation_ctx;
pub mod views_ctx;
pub mod writers;

pub use body::{
    AdminBody, BodyBudget, DISK_CHECK_EVERY, QueryBody, SPOOL_AFTER, Spooled, UpdateBody,
    free_disk_bytes, read_admin_body_capped, read_body, spool, spool_after,
};
pub use branch_ctx as branches;
pub use branch_ctx::{SPARKLES_BRANCH, SPARKLES_BRANCH_ID, SPARKLES_DATASET_ID};
pub use caller::CallerContext;
pub use conditional::Target;
pub use describe_ctx as describe;
pub use dry_run_ctx as dry_run;
pub use errors::{
    ApiError, ApiResult, ErrorJson, add_request_id, blocking, dataset, err, err_body, err_code,
    error_request_id, finalize_error_response, internal_error, json_depth, kept_request,
    kept_route, main_dataset, selected_dataset, syntax_error_body, unavailable_error,
};
pub use history_ctx as history;
#[cfg(any(test, feature = "failpoints"))]
pub use params::query_options_for_test;
pub use params::{
    CancelBody, OutFormat, Params, SPARKLES_REASONING, WriteDeadline, aggregate_errors_param,
    author, body_write_options, cancel_on_drop, content_type, dataset_write_precondition,
    demand_view, format_param, negotiate, query_options, query_reasoning, rdf_format,
    reasoning_mode, results_thrift, solutions_format, timeout_param, truthy, update_timeout,
    with_reasoning, with_timeout,
};
pub use queries_ctx as queries;
pub use sparkles::jena_formats;
pub use sparkles::reasoning::INFERRED_GRAPH;
pub use stream_abort::Abort as StreamAbort;
pub use tasks_ctx::{redact_json_paths, redact_paths, task_start_check};
pub use validation_ctx as validation;
pub use views_ctx as views;
pub use views_ctx::{prepare as prepare_views, start as start_views};

pub type St = State<Arc<AppState>>;
