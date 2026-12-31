//! Consolidated integration test harness.

#[path = "../common/mod.rs"]
mod common;

#[path = "../support/reference/mod.rs"]
mod reference;

mod aggregate_errors;
mod annotations;
mod arq_aggregates;
mod arq_functions;
mod arq_library;
mod arq_syntax;
mod ask_candidate_budget;
mod bigint_decimal;
mod borrowed_vocab_serialization;
mod bound_read_source_adapter;
mod bound_service;
mod branch_compaction_proptest;
mod charged_parity;
mod charged_state;
mod check;
mod clone;
mod clone_configuration_history;
mod commits;
mod competitive_generality;
mod compound_path_bench;
mod compression;
mod configuration_versions;
mod cursor_history;
mod cursor_inventory;
mod cursor_optional_probe;
mod cursor_pathsearch;
mod cursor_propertyfn;
mod cursor_service;
#[cfg(feature = "geo")]
mod cursor_spatial;
#[cfg(feature = "text")]
mod cursor_text;
#[cfg(all(feature = "geo", feature = "text"))]
mod degraded_indexes;
mod describe;
mod diff;
mod diff_groups;
mod dry_run;
mod eager_memory_retry;
mod embeddings;
mod evidence_api;
mod evidence_delta_charge;
mod exists_auto;
mod exists_service;
mod extension_shortcuts;
mod file_load;
mod filtered_equality_product;
mod formats;
mod fsst_vocab;
#[cfg(feature = "geo")]
mod geo;
#[cfg(feature = "geo")]
mod geo_jena;
#[cfg(feature = "geo")]
mod geo_join;
#[cfg(feature = "geo")]
mod geo_rewrite;
mod graph_access;
mod graph_algorithm_fixes;
mod graph_algorithm_followups;
mod graph_algorithm_runs;
mod graph_algorithms;
mod graph_algorithms_scale;
mod group_runs;
mod history;
mod history_gap_window;
mod history_limited;
mod history_linked_preparation;
mod history_log;
#[cfg(feature = "text")]
mod hybrid;
mod inequality_join;
mod jena_load;
mod keyed_join;
mod keyed_optional;
mod lateral_batch;
mod load_progress;
mod log_targets;
mod memory_admission;
mod merge_pair_extensions;
mod model_check_branch_retirement;
mod model_check_replication;
mod outbound;
mod parser_dependency;
mod patch;
mod path_closure_budget;
mod path_search;
mod path_search_all_shortest;
mod path_search_filters;
mod permission_preparation;
mod point_patterns;
mod predicate_vectors_api;
mod query_aggregates;
mod query_cursor;
mod query_extension_batches;
mod query_extensions;
mod query_memory_domain;
mod query_output_ownership;
mod query_pool;
mod query_properties;
mod rdfs_extension_calls;
mod rdfs_jena;
mod reasoning_admission;
mod reifiers_and_in_hash;
mod replication;
mod replication_simulation;
mod retained_native_json;
mod retained_position_replay;
mod scan_block_budget;
mod service_enhancer;
mod shared_caches;
mod simulation;
mod snapshot_access_escapes;
mod sparql_diff_proptest;
mod sparql_memory_model_check;
mod spill_group;
mod spill_join;
mod spill_sort;
mod streaming_compaction;
mod streaming_load;
mod string_length_filters;
mod term_kinds;
#[cfg(feature = "text")]
mod text;
#[cfg(feature = "text-cjk-dict")]
mod text_dict;
#[cfg(feature = "text")]
mod text_lang;
mod tier_crash;
mod tiered_segments;
mod triple_access;
mod union_planning;
mod update_where_limit;
mod vector_index;
mod vectors;
mod vocab_neighbour_memory;
mod vocab_string_order;
mod write_delta_sequences;
mod write_lookup_sequences;
mod writer_goldens;
mod x07_warm_hints;

/// Options of a dataset whose first index build is `flat`, for tests that read or damage
/// its files or assert the streaming, staged and block-level partial builds.
fn flat_options() -> sparkles_core::store::StoreOptions {
    sparkles_core::store::StoreOptions {
        build: sparkles_core::builder::BuildOptions::default()
            .with_index_format(sparkles_core::builder::IndexFormat::Flat),
        ..Default::default()
    }
}

/// Options of a dataset whose first index build is `partitioned`.
fn partitioned_options() -> sparkles_core::store::StoreOptions {
    sparkles_core::store::StoreOptions {
        build: sparkles_core::builder::BuildOptions::default()
            .with_index_format(sparkles_core::builder::IndexFormat::Partitioned),
        ..Default::default()
    }
}
