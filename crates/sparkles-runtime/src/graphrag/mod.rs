//! Core GraphRAG disclosure guard and settings primitives hosted on
//! [`crate::state::AppState`]. The unified GraphRAG engine (build, refresh, read, store,
//! state, budget, ledger, identity, runtime, HTTP, and CLI) lives in `sparkles-assist`.

pub mod configurations;
pub mod guard;
pub mod settings;
