//! Runtime subsystems exercised through the HTTP router.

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
mod governance_open;
mod jobs;
#[cfg(feature = "ontology")]
mod jobs_classify;
mod models;
pub(crate) mod notify;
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
