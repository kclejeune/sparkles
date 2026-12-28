//! The reasoning state of a dataset: the record of its last materialization
//! (`reasoning.json`) and RDFS on read ([`rdfs`]).
//!
//! The record says which profile and inputs produced the inferences, at which commit,
//! and how the run went. The server's freshness check and the incremental runs read it,
//! and its serde form is that of `reasoning.json`, which older versions also embedded in
//! the server's registry (`config.json`).

#[cfg(feature = "reasoning")]
pub mod analysis;
#[cfg(feature = "reasoning")]
pub mod auto;
#[cfg(feature = "reasoning")]
pub mod diff;
pub mod explain;
pub mod freshness;
#[cfg(feature = "reasoning")]
pub mod hypotheses;
pub(crate) mod imports;
#[cfg(feature = "reasoning")]
pub mod justify;
#[cfg(feature = "reasoning")]
pub(crate) mod memory;
pub mod mode;
pub mod policy;
pub mod rdfs;
#[cfg(feature = "reasoning")]
pub mod run;
pub mod setting;

pub use freshness::{Freshness, ReasoningStatus, freshness, watched_graphs};
pub use mode::{Demand, InferenceView, ReasoningMode};
#[cfg(feature = "reasoning")]
pub use run::{
    Diagnostics, ReasonOutcome, ReasonRequest, diagnose, diagnose_with, incremental_since,
    record_inputs, recorded, recorded_request, run_info, run_text,
};
pub use setting::QuerySetting;
/// The reasoner (feature `reasoning`): its profiles, extras, input graphs, reports and
/// diagnostics, which the requests and results of [`run`] use.
#[cfg(feature = "reasoning")]
pub use sparkles_reasoner as reasoner;

use crate::error::{Budget, BudgetKind, Error, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The thread pool that materializations evaluate rules on, when the process set one.
#[cfg(feature = "reasoning")]
enum Workers {
    Default,
    Global,
    Pool(std::sync::Arc<sparkles_reasoner::ReasoningPool>),
}

#[cfg(feature = "reasoning")]
static POOL: std::sync::RwLock<Workers> = std::sync::RwLock::new(Workers::Default);

/// Evaluate the rules of later materializations on a pool of `threads` threads (the
/// server's `--reason-threads`), or, with 0, on the global rayon pool.
#[cfg(feature = "reasoning")]
pub fn set_reason_threads(threads: usize) -> Result<()> {
    let pool = match threads {
        0 => Workers::Global,
        n => Workers::Pool(sparkles_reasoner::thread_pool(n).map_err(crate::handles::from_anyhow)?),
    };
    *POOL.write().unwrap_or_else(|e| e.into_inner()) = pool;
    Ok(())
}

/// Half the available cores, at least one: the server's default reasoning pool.
pub fn default_reason_threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).max(1))
}

#[cfg(feature = "reasoning")]
fn reason_workers(
    threads: Option<usize>,
) -> (
    Option<usize>,
    Option<std::sync::Arc<sparkles_reasoner::ReasoningPool>>,
) {
    match &*POOL.read().unwrap_or_else(|e| e.into_inner()) {
        Workers::Default => (threads, None),
        Workers::Global => (threads.or(Some(0)), None),
        Workers::Pool(pool) => (threads, Some(pool.clone())),
    }
}

/// The file of a persistent dataset that holds its [`ReasoningRecord`].
pub const RECORD_FILE: &str = "reasoning.json";

/// The named graph that holds the materialized inferences. While a dataset has a
/// [`ReasoningRecord`], its queries read this graph as part of the default graph (see
/// [`Dataset::query_options`](crate::Dataset::query_options)).
pub use sparkles_core::INFERRED_GRAPH;

/// The recorded reasoning status (`reasoning.json`, also embedded in the server's
/// registry). Fields after `at` are absent from files written by older versions.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningRecord {
    /// Graph records retain format 3. A layer is disposable on restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equality: Option<String>,
    #[serde(default)]
    pub reasoning_format: u32,
    /// Legacy profile name: always equal to the **resolved** executable profile.
    pub profile: String,
    /// Requested profile selector (`"auto"` or explicit profile); absent in legacy records,
    /// which are interpreted as explicit `profile`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_profile: Option<String>,
    /// Resolved executable profile name; matches `profile` in format 3+.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_profile: Option<String>,
    /// Router version used to select `resolved_profile` when `requested_profile` is `"auto"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router_version: Option<u32>,
    /// Canonical sorted route reasons produced by automatic profile resolution.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route_reasons: Vec<String>,
    /// Base snapshot commit (`seq`) that the router and rules read before committing output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_commit: Option<u64>,
    /// Hex digest of the effective resolved program, extras, and input policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_digest: Option<String>,
    /// Exact count of validated OWL axioms outside OWL 2 RL, when inspected and non-zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_rl_axioms: Option<usize>,
    /// Optional promotion ceiling persisted with the selector (`rdfs-simple`, `rdfs`, `owl-rl`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promotion_ceiling: Option<String>,
    pub inferred: u64,
    pub at: String,
    /// commit (`seq`) at which the inferences were materialized
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<u64>,
    /// what `commit` counts: `"commit"` (the commit sequence)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_source: Option<String>,
    /// the dataset `commit` belongs to
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset_id: Option<String>,
    /// rule text of profile `rules`, for re-runs
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<String>,
    /// built-in vocabularies added to the profile (`geosparql`)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vocabularies: Vec<String>,
    /// `geo:hasDefaultGeometry` materialized for features with one geometry
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub geo_default_geometry: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub millis: Option<u64>,
    /// copied from a clone source whose inferences were already stale
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inherited_stale: bool,
    /// this dataset's automatic re-runs; `None` follows the server's `--auto-reason`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<AutoSetting>,
    /// how the last run materialized
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunInfo>,
    /// the input graphs as the request configured them (`dataGraphs`, `ontologyGraphs`,
    /// `imports`, `locationMapping`); absent: the default graph and its imports
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<serde_json::Value>,
    /// the graphs the run read (`default` or IRIs); absent: the default graph alone
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_graphs: Option<Vec<String>>,
    /// the graphs whose changes make the inferences stale: those read, and those the
    /// imports that did not resolve name; absent: the default graph alone
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watched_graphs: Option<Vec<String>>,
    /// the imports the run found, resolved or not
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<serde_json::Value>,
    /// the imports that runs fetched into the dataset, by IRI
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fetched_imports: Vec<String>,
}

/// How a materialization ran: in full or incrementally, and what it changed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunInfo {
    /// `full` or `incremental`
    pub method: String,
    /// why a run that could have updated the previous materialization ran in full
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    /// triples added to and removed from the inferred graph
    pub inferred_added: u64,
    pub inferred_removed: u64,
    /// incremental runs: what changed since the previous run
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<RunChanges>,
    /// the largest estimated heap the run used at any time, in bytes
    #[serde(default, skip_serializing_if = "is_zero")]
    pub peak_bytes: u64,
    /// index scans of the input graphs the run issued
    #[serde(default, skip_serializing_if = "is_zero")]
    pub base_scans: u64,
    /// threads the rules were evaluated on
    #[serde(default, skip_serializing_if = "is_zero")]
    pub threads: u64,
    /// `shacl-af` runs: the most rounds a group of rules could take
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<u64>,
    /// `shacl-af` runs: the groups of rules in the order they ran, with their rounds
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_groups: Vec<RuleGroupInfo>,
    /// Requested profile selector (`"auto"` or explicit profile).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_profile: Option<String>,
    /// Resolved executable profile name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_profile: Option<String>,
    /// Router version used when `requested_profile` is `"auto"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router_version: Option<u32>,
    /// Canonical sorted route reasons produced by automatic profile resolution.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route_reasons: Vec<String>,
    /// Base snapshot commit (`seq`) read before committing output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_commit: Option<u64>,
    /// Hex digest of the effective resolved program, extras, and input policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_digest: Option<String>,
    /// Previous resolved profile when an incremental run fell back due to a profile change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_profile: Option<String>,
}

/// A group of SHACL rules of equal shape and rule `sh:order`, and the rounds it took.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleGroupInfo {
    pub shape_order: f64,
    pub order: f64,
    pub rules: u64,
    pub rounds: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// What an incremental run found changed and did.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunChanges {
    /// default graph triples added and removed since the previous run
    pub explicit_added: u64,
    pub explicit_removed: u64,
    /// derived triples whose other proofs were searched for
    pub checked: u64,
    /// derived triples that no longer follow, and new ones (generalized ones included)
    pub removed: u64,
    pub derived: u64,
    /// `memory` (the closure cache) or `store` (read from the dataset)
    pub source: String,
}

/// A dataset's own automatic re-run setting (`PUT /$/reason/{ds}/auto`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoSetting {
    pub enabled: bool,
    /// seconds without a commit before a run; the server's, else 5
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debounce_seconds: Option<f64>,
    /// seconds after which a run starts even while writes continue; 12 × the debounce
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_delay_seconds: Option<f64>,
    /// maximum profile automatic scheduled reruns may promote to (`rdfs-simple`, `rdfs`,
    /// `owl-rl`, or `unbounded`); absent defaults to the last resolved profile
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promotion_ceiling: Option<String>,
}

/// The largest closure a dataset keeps in memory for incremental reasoning, in derived
/// triples, by default (`serve --reason-cache-triples`).
pub const DEFAULT_CLOSURE_CACHE_TRIPLES: usize = 10_000_000;

/// Strict reader for `<root>/reasoning.json`: returns `Ok(None)` when absent and `Err` on
/// any malformed JSON, unsupported format, or invalid record structure.
pub(crate) fn try_read_record(root: &Path) -> Result<Option<ReasoningRecord>> {
    let bytes = match std::fs::read(root.join(RECORD_FILE)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let v: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| crate::Error::invalid(format!("{RECORD_FILE}: {e}")))?;
    crate::formats::check_settings(RECORD_FILE, &v)?;
    let rec: ReasoningRecord = serde_json::from_value(v)
        .map_err(|e| crate::Error::invalid(format!("{RECORD_FILE}: {e}")))?;
    Ok(Some(rec))
}

/// The record kept in a database directory, if it has one that reads. The record lives
/// in the directory, so it survives restarts however the database is opened.
pub fn read_record(root: &Path) -> Option<ReasoningRecord> {
    decode_record(root, &std::fs::read(root.join(RECORD_FILE)).ok()?)
}

/// Decode an already opened record with the same compatibility rules as
/// [`read_record`]. Offline backups must not reopen a checked path.
#[doc(hidden)]
pub fn decode_record(root: &Path, bytes: &[u8]) -> Option<ReasoningRecord> {
    let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    // The store refused a newer file at open, so this fallback covers a file that does
    // not parse. A record that a newer release wrote is still not used, since it may
    // mean more than this build reads.
    if let Err(e) = crate::formats::check_settings(RECORD_FILE, &v) {
        tracing::warn!(
            "{}: {e}; the dataset is treated as having no reasoning record",
            root.join(RECORD_FILE).display()
        );
        return None;
    }
    serde_json::from_value(v).ok()
}

/// Write (or with `None` remove) the record of a database directory durably: a
/// temporary file is synced and renamed over the old one, and the directory is synced,
/// so a crash leaves the old record or the new one, never a torn file.
pub fn write_record(root: &Path, record: Option<&ReasoningRecord>) -> Result<()> {
    let path = root.join(RECORD_FILE);
    match record {
        Some(r) => {
            let mut r = r.clone();
            r.reasoning_format = if r.storage.is_some() || r.equality.is_some() {
                4
            } else {
                3
            };
            let bytes = serde_json::to_vec_pretty(&r)
                .map_err(|e| crate::Error::invalid(format!("reasoning record: {e}")))?;
            crate::guard::config::write_atomic(&path, &bytes)
        }
        None => match std::fs::remove_file(&path) {
            Ok(()) => sync_dir(root),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        },
    }
}

#[cfg(test)]
thread_local! {
    /// The directories `sync_dir` was asked to flush on this thread.
    pub(crate) static SYNCED: std::cell::RefCell<Vec<std::path::PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Flush a directory's entries to stable storage (a no-op where directories cannot be
/// opened for syncing).
pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(test)]
    SYNCED.with_borrow_mut(|s| s.push(dir.to_path_buf()));
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

pub(crate) fn parent_error(error: sparkles_budget::ParentRefused) -> Error {
    match error {
        sparkles_budget::ParentRefused::Limit {
            limit,
            requested,
            scope,
        } => Error::BudgetExceeded(Budget {
            kind: if scope == sparkles_budget::Scope::Local {
                BudgetKind::Memory
            } else {
                BudgetKind::ServerMemory
            },
            limit,
            requested,
        }),
        error => Error::invalid(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_reasoning_record_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RECORD_FILE);
        let newer = crate::formats::settings_file(RECORD_FILE).unwrap().writes + 1;
        let body = |f: &str| format!(r#"{{{f} "profile": "rdfs", "inferred": 1, "at": "t"}}"#);
        std::fs::write(&path, body(&format!(r#""reasoningFormat": {newer},"#))).unwrap();
        assert!(read_record(dir.path()).is_none());
        assert!(try_read_record(dir.path()).is_err());
        std::fs::write(&path, body("")).unwrap();
        assert_eq!(read_record(dir.path()).unwrap().profile, "rdfs");
    }

    #[test]
    #[cfg(feature = "reasoning")]
    fn legacy_and_auto_records_reopen_and_rerun_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RECORD_FILE);

        // Legacy v2 record with only `profile` is interpreted as explicit.
        std::fs::write(
            &path,
            r#"{"reasoningFormat": 2, "profile": "owl-rl", "inferred": 5, "at": "2026-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        let legacy = try_read_record(dir.path()).unwrap().unwrap();
        assert_eq!(legacy.profile, "owl-rl");
        assert!(legacy.requested_profile.is_none());
        assert_eq!(
            legacy.profile_request().unwrap(),
            sparkles_reasoner::ProfileRequest::Explicit(sparkles_reasoner::Profile::OwlRl)
        );
        let legacy_rerun = legacy.rerun().unwrap();
        assert_eq!(
            legacy_rerun.effective_profile_request(),
            sparkles_reasoner::ProfileRequest::Explicit(sparkles_reasoner::Profile::OwlRl)
        );

        // New v3 `auto` record preserves resolved `profile` and restores `Auto` on rerun.
        let rec = ReasoningRecord {
            profile: "rdfs-simple".into(),
            requested_profile: Some("auto".into()),
            resolved_profile: Some("rdfs-simple".into()),
            router_version: Some(sparkles_reasoner::ROUTER_VERSION),
            route_reasons: vec!["rdfs-simple-schema".into()],
            source_commit: Some(3),
            program_digest: Some("0123456789abcdef".into()),
            inferred: 2,
            at: "2026-01-01T00:00:00Z".into(),
            ..Default::default()
        };
        write_record(dir.path(), Some(&rec)).unwrap();
        let reopened = try_read_record(dir.path()).unwrap().unwrap();
        assert_eq!(reopened.reasoning_format, 3);
        assert_eq!(reopened.profile, "rdfs-simple");
        assert_eq!(reopened.requested_profile.as_deref(), Some("auto"));
        assert_eq!(reopened.resolved_profile.as_deref(), Some("rdfs-simple"));
        assert_eq!(
            reopened.router_version,
            Some(sparkles_reasoner::ROUTER_VERSION)
        );
        assert_eq!(reopened.route_reasons, vec!["rdfs-simple-schema"]);
        assert_eq!(reopened.source_commit, Some(3));
        assert_eq!(reopened.program_digest.as_deref(), Some("0123456789abcdef"));
        assert_eq!(
            reopened.profile_request().unwrap(),
            sparkles_reasoner::ProfileRequest::Auto
        );
        let auto_rerun = reopened.rerun().unwrap();
        assert_eq!(
            auto_rerun.effective_profile_request(),
            sparkles_reasoner::ProfileRequest::Auto
        );
    }

    #[test]
    #[cfg(feature = "reasoning")]
    fn router_version_change_does_not_mark_materialization_stale() {
        let dir = tempfile::tempdir().unwrap();
        let ds = crate::Dataset::open(dir.path()).unwrap();
        ds.load_str(
            "<http://ex.org/Dog> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/Animal> .\n\
             <http://ex.org/fido> a <http://ex.org/Dog> .",
            crate::io::RdfFormat::Turtle,
        )
        .unwrap();
        let outcome = ds
            .reasoning()
            .run(&ReasonRequest {
                profile_request: Some(sparkles_reasoner::ProfileRequest::Auto),
                ..Default::default()
            })
            .unwrap();
        let mut old_router_rec = outcome.record.clone();
        old_router_rec.router_version = Some(0);
        let head = ds.store().head_commit().seq;
        let f = freshness(&old_router_rec, ds.store(), head);
        assert_eq!(f.stale, Some(false));
    }
}
