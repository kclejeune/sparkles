//! Core GraphRAG state, guard, settings, identity, budget, and ledger primitives hosted on
//! [`crate::state::AppState`]. The heavy build, refresh, read, store, HTTP, and CLI modules
//! live in `sparkles-mcp`.

pub mod budget;
pub mod guard;
pub mod identity;
pub mod ledger;
pub mod runtime;
pub mod settings;
pub mod state;
