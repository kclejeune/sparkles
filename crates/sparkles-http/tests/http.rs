//! Exercise the public HTTP router and its runtime integrations in one binary.
#![recursion_limit = "256"]

use sparkles_http::{
    ApiResult, ExtraRoutes, SPARKLES_DATASET_ID, blocking, fuseki, history, jena_formats, router,
    router_with_extra,
};

// Standalone package tests do not enable the downstream test-support feature.
#[cfg(all(feature = "auth", not(feature = "test-support")))]
#[path = "../src/auth_test_support.rs"]
pub mod auth_test_support;
#[cfg(all(feature = "auth", feature = "test-support"))]
use sparkles_http::auth_test_support;

mod router_tests;
mod runtime_tests;
