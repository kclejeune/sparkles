//! Router tests that need private HTTP state or test hooks.

use super::router;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::Value as J;
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use sparkles_runtime::state::{AppState, DbType};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

mod fixtures;
use fixtures::*;
use helpers::*;

mod algo;
#[cfg(feature = "auth")]
mod auth;
mod branch_ops;
mod branches;
mod clone_transfer;
mod handoff;
mod helpers;
mod inline;
mod jsonld;
mod loads;
mod mappings;
mod read_receipt;
#[cfg(feature = "reasoning")]
pub(super) mod reasoning;
mod tasks;
mod views;
