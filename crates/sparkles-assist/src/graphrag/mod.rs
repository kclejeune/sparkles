//! Unified GraphRAG community summaries for global questions (spec C22).
#![cfg_attr(not(test), allow(dead_code))]

pub use sparkles_runtime::graphrag::{guard, settings};

pub mod budget;
pub mod build;
#[cfg(feature = "memory")]
pub mod cli;
pub mod communities;
#[cfg(test)]
mod consumers_tests;
pub mod evidence;
pub mod hierarchy;
pub mod http;
pub mod identity;
pub mod ledger;
pub mod projection;
pub mod read;
pub mod refresh;
pub mod report;
pub mod runtime;
pub mod state;
pub mod store;

use std::sync::Arc;

/// Access the per-[`crate::state::AppState`] GraphRAG [`runtime::Runtime`] extension,
/// lazily initializing a default one and ensuring hooks are installed on `st`.
pub fn runtime(st: &crate::state::AppState) -> Arc<runtime::Runtime> {
    crate::install_hooks(st);
    st.get_or_init_extension(|| Arc::new(runtime::Runtime::default()))
}
