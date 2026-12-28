//! Full-router contract tests and OpenAPI document checks.

mod contract_tests;
mod tests;

use sparkles_openapi::{DOCS, sref};
use sparkles_runtime::openapi::{UI_ROUTES, build, openapi_path, to_json, to_yaml};
