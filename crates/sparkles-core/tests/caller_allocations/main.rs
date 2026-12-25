//! Consolidated caller-thread allocation integration test harness.
//!
//! Every test in this binary reads only per-thread caller counters and runs in parallel.

#[path = "../support/caller_allocations.rs"]
mod caller_allocations;

#[cfg(feature = "failpoints")]
mod cold_dictionary_allocations;
#[cfg(feature = "failpoints")]
mod cold_origin_metadata_allocations;
mod describe_callback_allocations;
mod history_unopened_origins;
mod pattern_diagnostic_allocations;
mod service_cache_alloc;
