//! Consolidated caller-thread allocation integration tests.

#[path = "../support/caller_allocations.rs"]
mod caller_allocations;

#[cfg(feature = "failpoints")]
mod cold_dictionary_allocations;
#[cfg(feature = "failpoints")]
mod cold_origin_metadata_allocations;
mod history_unopened_origins;
mod pattern_diagnostic_allocations;
