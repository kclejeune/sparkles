//! Consolidated process-wide counting-allocator integration test harness.
//!
//! Every test in this binary holds `caller_allocations::serial()` across its body so
//! process-wide allocation readings stay isolated under both `cargo-nextest` and
//! single-process `cargo test`.

#[path = "../support/caller_allocations.rs"]
mod caller_allocations;

mod block_reader_memory;
mod controlled_preparation_costs;
mod cursor_history_heap;
#[cfg(feature = "text")]
mod cursor_text_heap;
mod evidence_preparation_allocations;
#[cfg(feature = "geo")]
mod geo_prepared_heap;
mod history_cold_preparation;
mod history_preparation_allocations;
mod projection_memory;
