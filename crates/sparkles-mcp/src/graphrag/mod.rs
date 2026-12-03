//! Community summaries for global questions (spec C22).
#![cfg_attr(not(test), allow(dead_code))]

pub use sparkles_runtime::graphrag::{budget, guard, identity, ledger, runtime, settings, state};

pub mod build;
#[cfg(feature = "memory")]
pub mod cli;
#[cfg(test)]
mod consumers_tests;
pub mod evidence;
pub mod hierarchy;
pub mod http;
pub mod projection;
pub mod read;
pub mod refresh;
pub mod report;
pub mod store;
