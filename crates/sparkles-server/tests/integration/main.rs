//! Consolidated integration test harness.

#[path = "../support/cli_update.rs"]
mod cli_update_support;
#[path = "../common/mod.rs"]
mod common;

mod cli_algo_export;
mod cli_analysis;
#[cfg(feature = "auth")]
mod cli_auth;
#[cfg(feature = "backup")]
mod cli_backup;
#[cfg(feature = "bolt")]
mod cli_bolt;
mod cli_branch;
mod cli_branch_ops;
mod cli_branch_relink;
mod cli_catalog;
mod cli_clone_transfer;
mod cli_config;
#[cfg(feature = "cypher")]
mod cli_cypher;
mod cli_dataset;
#[cfg(feature = "reasoning")]
mod cli_derived_table_cache;
#[cfg(feature = "fmt")]
mod cli_fmt;
#[cfg(feature = "fmt")]
mod cli_fmt_jsonld;
#[cfg(feature = "fmt")]
mod cli_fmt_lines;
#[cfg(feature = "fmt")]
mod cli_fmt_shaclc;
#[cfg(feature = "fmt")]
mod cli_fmt_turtle;
#[cfg(feature = "fmt")]
mod cli_fmt_turtle_stream;
#[cfg(all(feature = "text", feature = "geo", feature = "backup"))]
mod cli_formats;
mod cli_gate;
mod cli_geo;
mod cli_git;
#[cfg(feature = "graphql")]
mod cli_graphql;
#[cfg(feature = "memory")]
mod cli_graphrag;
mod cli_hardening;
mod cli_index_paths;
#[cfg(feature = "reasoning")]
mod cli_infer;
mod cli_jena_load;
mod cli_license_exports;
#[cfg(feature = "fmt")]
mod cli_lint;
#[cfg(all(feature = "auth", target_os = "linux"))]
mod cli_local_owner;
#[cfg(feature = "fmt")]
mod cli_lsp;
mod cli_map;
#[cfg(feature = "memory")]
mod cli_memory;
mod cli_models;
#[cfg(feature = "ontology")]
mod cli_ontology;
#[cfg(feature = "ontology")]
mod cli_ontology_robot;
mod cli_outbound;
mod cli_patch;
#[cfg(unix)]
mod cli_prewarm;
mod cli_queries;
mod cli_query_defaults;
mod cli_query_execution;
mod cli_query_targets;
#[cfg(feature = "reasoning")]
mod cli_reason;
mod cli_reliable;
mod cli_reports;
#[cfg(feature = "auth")]
mod cli_running_tasks;
#[cfg(feature = "shacl")]
mod cli_schema;
mod cli_server_settings;
mod cli_settings;
mod cli_settings_validation;
#[cfg(feature = "shacl")]
mod cli_shaclc;
#[cfg(feature = "shex")]
mod cli_shex;
mod cli_spill_default;
#[cfg(unix)]
mod cli_startup;
mod cli_streaming_load;
mod cli_targets;
#[cfg(feature = "text-cjk-dict")]
mod cli_text_dict;
mod cli_tools;
mod cli_transport;
#[cfg(all(feature = "auth", unix))]
mod cli_ui;
mod cli_update_targets;
#[cfg(feature = "shex")]
mod cli_validation;
mod cli_vector;
#[cfg(unix)]
mod cli_watch_config;
mod cli_write_preview;
#[cfg(all(unix, feature = "mcp", feature = "office"))]
mod ingest_isolate;
#[cfg(all(feature = "mcp", feature = "auth"))]
mod mcp_bridge_pipes;
#[cfg(all(feature = "mcp", unix))]
mod mcp_scratch_expiry_serve;
#[cfg(feature = "mcp")]
mod mcp_stdio;
// the systems where rustix can name a pseudoterminal
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "illumos",
    target_vendor = "apple"
))]
mod pseudoterminal;
mod reviewed_requests;
mod rust_client;
