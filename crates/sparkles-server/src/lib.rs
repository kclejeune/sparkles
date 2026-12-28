//! Combine the installed CLI with this build's identity and web UI.
#![recursion_limit = "256"]

mod ui;

pub use sparkles_runtime::replication;
use sparkles_runtime::state;

const APP: sparkles_cli::Application = sparkles_cli::Application {
    build: sparkles_http::BuildInfo {
        commit: env!("SPARKLES_BUILD_COMMIT"),
        target: env!("SPARKLES_TARGET"),
    },
    profile: env!("SPARKLES_PROFILE"),
    features: env!("SPARKLES_FEATURES"),
    ui_routes: || sparkles_http::ExtraRoutes::new(ui::routes()),
};

/// Run the `sparkles` CLI and server entrypoint.
///
/// It does not write the process environment. With the `embed-local` feature, a binary
/// calls `sparkles_embed::confine_candle_threads()` first, before it starts any thread, as
/// the `sparkles` binary does.
///
/// # Safety
///
/// For `serve`, `infer` and `reason run` this function sets an option of the allocator that
/// allocating threads read without synchronization. Call it only during single-threaded process startup, before
/// any other thread exists that could allocate.
pub unsafe fn main() -> anyhow::Result<std::process::ExitCode> {
    // SAFETY: the caller guarantees single-threaded startup.
    unsafe { sparkles_cli::main(APP) }
}

#[cfg(all(test, feature = "auth", feature = "mcp"))]
use sparkles_assist::{ask, graphrag};
#[cfg(all(test, feature = "auth", feature = "mcp"))]
use sparkles_mcp::mcp;
#[cfg(all(test, feature = "backup"))]
use sparkles_runtime::backup;
#[cfg(all(test, not(feature = "mcp"), feature = "auth"))]
use sparkles_runtime::graphrag;
#[cfg(all(test, feature = "reasoning", feature = "shacl"))]
use sparkles_runtime::reasoning;
#[cfg(all(test, feature = "auth"))]
use sparkles_runtime::{assistant, evidence, obs, settings};
#[cfg(test)]
use sparkles_runtime::{auth, exposure, models, notify};

#[cfg(test)]
mod openapi;
#[cfg(test)]
mod http {
    pub use sparkles_http::*;

    pub(crate) fn router(state: std::sync::Arc<crate::state::AppState>) -> axum::Router {
        crate::APP.router(state)
    }

    mod router_tests;
}
