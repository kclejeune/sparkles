//! Consolidated integration test harness.

#[path = "../common/mod.rs"]
mod common;

#[path = "../../examples/shared_entity_replay/mod.rs"]
mod replay;

mod auth_commit_contract;
mod auto_compaction;
#[cfg(feature = "reasoning")]
mod auto_reasoning;
mod blank_nodes;
mod bounded_reads;
mod branch_cache;
mod catalog;
#[cfg(feature = "backup")]
mod catalog_backup;
mod catalog_pool;
mod compat_api;
mod dataset;
mod dataset_handles;
#[cfg(all(feature = "shacl", feature = "shex"))]
mod editable_validation;
#[cfg(feature = "reasoning")]
mod entailment_diff;
mod evidence_binding;
mod evidence_claims;
mod evidence_dependents;
mod evidence_identity;
mod evidence_profile;
mod evidence_propose;
mod evidence_reauth;
mod evidence_resolve;
mod evidence_review;
mod evidence_settings;
mod evidence_visibility;
mod format_coverage;
#[cfg(feature = "shacl")]
mod forms;
#[cfg(feature = "shacl")]
mod forms_nested;
#[cfg(feature = "shacl")]
mod forms_nested_edit;
#[cfg(feature = "shacl")]
mod forms_paths;
#[cfg(feature = "shacl")]
mod forms_skos;
mod git_sync;
#[cfg(all(feature = "shacl", feature = "shex"))]
mod guard_parity;
mod handles;
mod hierarchical_budget_views;
mod history_limited;
mod index_settings;
mod jobs_control;
#[cfg(feature = "backup")]
mod jobs_restore;
#[cfg(feature = "reasoning")]
mod justifications;
#[cfg(feature = "reasoning")]
mod layered_plans;
mod managed_sources_baseline;
mod mapping_native_control;
mod mapping_stored_control;
#[cfg(all(feature = "shacl", feature = "shex"))]
mod memory_branches;
#[cfg(all(feature = "shacl", feature = "shex"))]
mod memory_clone_settings;
#[cfg(feature = "ontology")]
mod ontology_file;
#[cfg(feature = "ontology")]
mod ontology_inferred_browse;
mod overview_deadline;
mod overview_reports;
mod parity;
mod prepared_reads;
mod progress;
mod query_defaults;
mod querybuilder;
mod search_controls;
mod shared_entity_profile;
mod shared_entity_replay;
#[cfg(feature = "shacl")]
mod skos_shapes;
mod snapshot_reports;
#[cfg(feature = "ontology")]
mod terminology_oracle;
mod valid_time;
#[cfg(feature = "backup")]
mod view_backup;
mod views_aggregate_errors;
mod views_inference;
