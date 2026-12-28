//! HTTP-router integration tests for `sparkles-runtime` subsystems that exercise the full
//! `sparkles_http::router` stack (moved from `sparkles-runtime` so `sparkles-runtime` remains
//! strictly acyclic below `sparkles-http`).

mod assist;
#[cfg(feature = "backup")]
mod backup;
#[cfg(all(
    feature = "backup-encryption",
    any(target_os = "linux", target_os = "android")
))]
mod backup_encryption;
#[cfg(feature = "backup")]
mod backup_policies;
mod compaction;
mod fuseki_assembler;
mod git_sync;
#[cfg(feature = "auth")]
mod governance;
mod governance_open;
mod jobs;
#[cfg(feature = "ontology")]
mod jobs_classify;
mod linked_data;
mod models;
pub(crate) mod notify;
#[cfg(feature = "otel")]
mod otel;
mod outbound;
mod projection;
mod ratelimit;
mod rdfs;
pub(crate) mod replication;
mod resources;
mod scheme;
mod settings;
mod settings_evidence;
mod settings_prefix;
mod settings_server;
mod shutdown;
mod tiering;
#[cfg(feature = "auth")]
mod watches;
