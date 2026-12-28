//! Primary-side replication HTTP handlers (spec F10 §2.3, §4.1, §4.4, §13.2).

use super::{
    ActiveCapture, CaptureCommitOutcome, SPARKLES_REPLICATION_NEXT, SPARKLES_REPLICATION_PREV_HASH,
    SPARKLES_SETTINGS_TAG, wait_for_commit,
};
use crate::http::{ApiError, SPARKLES_DATASET_ID};
use crate::state::{AppState, Lookup};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use sha2::{Digest, Sha256};
use sparkles::commit::rfc3339_ms;
use sparkles::error::Error;
use sparkles::history::At;
use sparkles::patch::PatchWriter;
use sparkles::replication::{
    CAPTURE_MANIFEST_FORMAT, CaptureCommitInfo, CaptureDatasetInfo, CaptureFileEntry,
    CaptureManifest, DEFAULT_PIECE_BYTES, LineageCheck, ReplicatedCommit, ReplicationEnvelope,
    Role, check_lineage, compute_cut_anchor_hash, hex_decode_32, hex_encode,
    validate_capture_rel_path, write_envelope,
};
use sparkles::store::DiffOptions;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path as StdPath;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const DEFAULT_MAX_BYTES: usize = 16 * 1024 * 1024;
const HARD_MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_COMMITS_PER_RESPONSE: usize = 10_000;
const MAX_WAIT_SECS: u64 = 60;

/// Followed settings file paths relative to a dataset root on `main` (spec F10 §4.6, R14a).
/// `prefixes.json` and `prefixes-removed.json` travel in the typed `prefixes` and
/// `removedPrefixes` fields of [`FollowedSettingsPayload`]. A test keeps this list equal to
/// the followed files of [`sparkles::replication::registry`].
pub const FOLLOWED_SETTINGS_FILES: &[&str] = &[
    "queries.json",
    "reasoning.json",
    "rdfs.json",
    "rdfs-schema.nt",
    "query-reasoning.json",
    "validation.json",
    "validation-shapes.ttl",
    "validation-schema.shex",
    "validation-schema.json",
    "text.json",
    "geo.json",
    "vector.json",
];

/// Return true if `rel` is explicitly permitted inside a followed-settings bundle (P1-9).
pub fn is_allowed_followed_settings_path(rel: &str) -> bool {
    if FOLLOWED_SETTINGS_FILES.contains(&rel) {
        return true;
    }
    if let Some(name) = rel.strip_prefix("validation/") {
        return !name.is_empty()
            && !name.contains('/')
            && !name.contains('\\')
            && !name.contains('\0')
            && name != "."
            && name != "..";
    }
    false
}

/// Payload returned by `GET /api/v1/datasets/{ds}/settings/replication`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowedSettingsPayload {
    pub tag: String,
    pub prefixes: BTreeMap<String, String>,
    #[serde(default)]
    pub removed_prefixes: BTreeSet<String>,
    /// Relative path -> base64-encoded file bytes (allowlisted paths only).
    pub files: BTreeMap<String, String>,
}

/// Compute the canonical SHA-256 settings tag over typed prefixes, removed prefixes, and
/// decoded allowlisted settings files. Used by both primary and follower to verify integrity.
pub fn compute_followed_settings_tag(
    prefixes: &BTreeMap<String, String>,
    removed_prefixes: &BTreeSet<String>,
    files: &BTreeMap<String, Vec<u8>>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"sparkles-followed-settings-v2\0");

    for (k, v) in prefixes {
        hasher.update(b"P\0");
        hasher.update((k.len() as u32).to_le_bytes());
        hasher.update(k.as_bytes());
        hasher.update((v.len() as u32).to_le_bytes());
        hasher.update(v.as_bytes());
    }
    for k in removed_prefixes {
        hasher.update(b"R\0");
        hasher.update((k.len() as u32).to_le_bytes());
        hasher.update(k.as_bytes());
    }
    for (rel, bytes) in files {
        hasher.update(b"F\0");
        hasher.update((rel.len() as u32).to_le_bytes());
        hasher.update(rel.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }

    let digest: [u8; 32] = hasher.finalize().into();
    format!("sha256:{}", hex_encode(&digest))
}

/// Collect the dataset's followed settings files and compute their canonical SHA-256 tag.
pub fn collect_followed_settings(
    store: &sparkles::store::Store,
    root: Option<&StdPath>,
) -> FollowedSettingsPayload {
    let prefixes = store.prefixes();
    let removed_prefixes = store.removed_prefixes();
    let mut raw_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    if let Some(dir) = root {
        let mut rel_paths: Vec<String> = FOLLOWED_SETTINGS_FILES
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        // Also include validation shapes/schemas stored directly under `validation/` if present.
        let val_dir = dir.join("validation");
        if let Ok(entries) = std::fs::read_dir(&val_dir) {
            let mut extra: Vec<String> = entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .filter_map(|e| e.file_name().to_str().map(|n| format!("validation/{n}")))
                .filter(|rel| is_allowed_followed_settings_path(rel))
                .collect();
            extra.sort();
            rel_paths.extend(extra);
        }

        for rel in rel_paths {
            let path = dir.join(&rel);
            if let Ok(bytes) = std::fs::read(&path) {
                raw_files.insert(rel, bytes);
            }
        }
    }

    let tag = compute_followed_settings_tag(&prefixes, &removed_prefixes, &raw_files);
    let files = raw_files
        .into_iter()
        .map(|(rel, bytes)| {
            (
                rel,
                base64::engine::general_purpose::STANDARD.encode(&bytes),
            )
        })
        .collect();
    FollowedSettingsPayload {
        tag,
        prefixes,
        removed_prefixes,
        files,
    }
}

/// Resolve the canonical `recordHash` for commit `target_seq` strictly from committed store
/// state and persisted anchors — never trusting caller-supplied hashes (P1-6).
///
/// Returns `Error::HistoryGone` if no persisted anchor covers the history prefix needed to
/// compute `target_seq`, or `Error::Conflict` if a same-head replacement superseded history
/// during resolution.
pub fn resolve_canonical_hash(
    store: &sparkles::store::Store,
    target_seq: u64,
) -> Result<[u8; 32], Error> {
    let epoch = store.history_epoch();
    resolve_canonical_hash_for_epoch(store, target_seq, epoch)
}

/// Epoch-fenced variant of [`resolve_canonical_hash`], ensuring that a same-head cutover
/// cannot allow a concurrent cascade worker to cache or return hashes from superseded history.
pub fn resolve_canonical_hash_for_epoch(
    store: &sparkles::store::Store,
    target_seq: u64,
    expected_epoch: sparkles::store::HistoryEpoch,
) -> Result<[u8; 32], Error> {
    resolve_canonical_hash_for_epoch_inner(
        store,
        target_seq,
        expected_epoch,
        #[cfg(any(test, feature = "failpoints"))]
        None,
    )
}

fn resolve_canonical_hash_for_epoch_inner(
    store: &sparkles::store::Store,
    target_seq: u64,
    expected_epoch: sparkles::store::HistoryEpoch,
    #[cfg(any(test, feature = "failpoints"))] hook: Option<(&super::ReplicationManager, &str)>,
) -> Result<[u8; 32], Error> {
    if !store.check_history_epoch(expected_epoch) {
        return Err(Error::Conflict(
            "replication history superseded during hash resolution".into(),
        ));
    }
    if target_seq == 0 {
        return Ok([0u8; 32]);
    }
    let cached = match store.canonical_record_hash(target_seq) {
        Ok(h) => h,
        Err(e) => {
            if !store.check_history_epoch(expected_epoch) {
                return Err(Error::Conflict(
                    "replication history superseded during hash lookup".into(),
                ));
            }
            return Err(e);
        }
    };
    if let Some(h) = cached {
        if !store.check_history_epoch(expected_epoch) {
            return Err(Error::Conflict(
                "replication history superseded during hash lookup".into(),
            ));
        }
        return Ok(h);
    }

    // Find the highest persisted/cached anchor strictly below `target_seq` (or genesis 0).
    let rep = store.replication_file();
    if !store.check_history_epoch(expected_epoch) {
        return Err(Error::Conflict(
            "replication history superseded before hash reconstruction".into(),
        ));
    }
    let (start_seq, mut parent_hash) = rep
        .record_hashes
        .range(..target_seq)
        .next_back()
        .map(|(&s, hex)| Ok::<_, Error>((s, hex_decode_32(hex)?)))
        .transpose()?
        .unwrap_or((0, [0u8; 32]));

    // One forward walk of each covering log serves every commit of the range.
    let mut next_bnodes = store.commit_next_bnodes();
    for seq in (start_seq + 1)..=target_seq {
        #[cfg(any(test, feature = "failpoints"))]
        if let Some((mgr, ds)) = hook {
            mgr.run_commits_before_hash_reconstruct_hook(ds, seq);
        }
        let Some(info) = store.commit(seq) else {
            if !store.check_history_epoch(expected_epoch) {
                return Err(Error::Conflict(
                    "replication history superseded during hash reconstruction".into(),
                ));
            }
            return Err(Error::HistoryGone(Box::new(
                sparkles::history::HistoryGone {
                    message: format!("commit {seq} is no longer reconstructable"),
                    seq: Some(seq),
                    at: None,
                    head: store.head_commit().seq,
                    snapshot: None,
                    reconstructable: Vec::new(),
                    metadata: None,
                },
            )));
        };
        let next_bnode = match next_bnodes.get(seq) {
            Ok(n) => n,
            Err(e) => {
                if !store.check_history_epoch(expected_epoch) {
                    return Err(Error::Conflict(
                        "replication history superseded during hash reconstruction".into(),
                    ));
                }
                return Err(e);
            }
        };
        let ann = store.annotation(seq);
        let origin_id = store.origin_dataset_id(seq);
        let env = if info.bulk {
            ReplicationEnvelope::bulk_copy(
                origin_id,
                seq,
                parent_hash,
                info,
                next_bnode,
                ann.as_ref().and_then(|a| a.message.clone()),
                ann.as_ref().and_then(|a| a.digest),
            )
        } else {
            let diff = match store.diff(
                &At::Commit(seq - 1),
                &At::Commit(seq),
                &DiffOptions::default(),
            ) {
                Ok(d) => d,
                Err(e) => {
                    if !store.check_history_epoch(expected_epoch) {
                        return Err(Error::Conflict(
                            "replication history superseded during hash reconstruction".into(),
                        ));
                    }
                    return Err(e);
                }
            };
            let rc = ReplicatedCommit {
                commit: info,
                next_bnode,
                message: ann.as_ref().and_then(|a| a.message.clone()),
                digest: ann.as_ref().and_then(|a| a.digest),
                changes: diff.iter().collect(),
            };
            ReplicationEnvelope::data_commit(origin_id, seq, parent_hash, rc)
        };
        parent_hash = env.record_hash;
        if !store.note_canonical_record_hash_for_epoch(
            seq,
            parent_hash,
            seq == target_seq,
            expected_epoch,
        )? {
            return Err(Error::Conflict(
                "replication history superseded during hash publication".into(),
            ));
        }
    }
    if !store.check_history_epoch(expected_epoch) {
        return Err(Error::Conflict(
            "replication history superseded after hash resolution".into(),
        ));
    }
    Ok(parent_hash)
}

fn history_superseded_error() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({
            "error": "replication history replaced; retry",
            "code": "history-superseded",
        }),
    )
}

fn open_dataset(st: &AppState, ds: &str) -> Result<Arc<crate::state::Dataset>, ApiError> {
    match st.lookup(ds) {
        Lookup::Open(d) => Ok(d),
        Lookup::Unavailable(u) => Err(ApiError::dataset_unavailable(ds, &u, false)),
        Lookup::Missing => Err(ApiError::not_found(&format!("no such dataset: /{ds}"))),
    }
}

/// `GET /api/v1/datasets/{ds}/replication` — primary or replica replication status (spec F10 §2.3.1, §2.4).
pub async fn status(
    State(st): State<Arc<AppState>>,
    Path(ds): Path<String>,
) -> Result<Response, ApiError> {
    let dataset = match st.lookup(&ds) {
        Lookup::Open(d) => d,
        Lookup::Missing => {
            // If this replica is still bootstrapping before being opened in AppState,
            // report its follower status rather than 404.
            if let Some(fh) = st.replication.follower(&ds) {
                let snap = fh.snapshot(None, 0, None);
                return Ok((
                    StatusCode::OK,
                    Json(json!({
                        "dataset": ds,
                        "role": "replica",
                        "state": snap.state,
                        "primary": {
                            "url": snap.primary_url,
                            "dataset": snap.primary_dataset,
                        },
                        "applied": snap.applied,
                        "primaryHead": snap.primary_head,
                        "lagCommits": snap.lag_commits,
                        "lagMs": snap.lag_ms,
                        "lastContactAgeMs": snap.last_contact_age_ms,
                        "maxLagCommits": snap.max_lag_commits,
                        "maxLagSeconds": snap.max_lag_seconds,
                        "maxContactAgeMs": snap.max_contact_age_ms,
                        "lastError": snap.last_error,
                        "lastErrorCode": snap.last_error_code,
                    })),
                )
                    .into_response());
            }
            return Err(ApiError::not_found(&format!("no such dataset: /{ds}")));
        }
        Lookup::Unavailable(u) => return Err(ApiError::dataset_unavailable(&ds, &u, false)),
    };

    let store = &dataset.store;
    let role = store.role();
    let head = store.head_commit();
    let rep_file = store.replication_file();
    let lineage = store.lineage();
    let captures = st.replication.list_captures(&ds);
    let settings = collect_followed_settings(store, store.root());
    let followers: Vec<J> = rep_file
        .followers
        .values()
        .map(|f| {
            json!({
                "name": f.name,
                "applied": f.applied,
                "appliedStreamPos": f.applied_stream_pos,
                "lastRecordHash": f.last_record_hash,
                "address": f.address,
                "lastSeen": rfc3339_ms(f.last_seen_ms),
                "lagCommits": head.seq.saturating_sub(f.applied),
            })
        })
        .collect();
    let holds: Vec<String> = store
        .history()
        .generations
        .iter()
        .flat_map(|g| g.held_by.iter().map(ToString::to_string))
        .filter(|h| h.starts_with("replica:") || h.starts_with("capture:"))
        .collect();

    let head_json = json!({
        "seq": head.seq,
        "timestamp": rfc3339_ms(head.timestamp_ms),
        "kind": head.kind.name(),
        "quads": head.quads,
    });

    let body = match role {
        Role::Primary => json!({
            "dataset": ds,
            "role": "primary",
            "datasetId": store.dataset_id().to_string(),
            "lineage": lineage,
            "head": head_json,
            "followers": followers,
            "captures": captures,
            "holds": holds,
            "settingsTag": settings.tag,
            "authPolicyDigest": st.replication.auth_policy_digest(),
        }),
        Role::Replica { primary } => {
            let dataset_id = store.dataset_id();
            let snap = st
                .replication
                .follower(&ds)
                .map(|fh| fh.snapshot(Some(dataset_id), head.seq, rep_file.settings_tag.clone()));
            json!({
                "dataset": ds,
                "role": "replica",
                "datasetId": dataset_id.to_string(),
                "lineage": lineage,
                "head": head_json,
                "primary": {
                    "url": primary.url,
                    "dataset": primary.dataset,
                },
                "state": snap.as_ref().map(|s| s.state.as_str()).unwrap_or("paused"),
                "applied": head.seq,
                "primaryHead": snap.as_ref().and_then(|s| s.primary_head),
                "lagCommits": snap.as_ref().and_then(|s| s.lag_commits),
                "lagMs": snap.as_ref().and_then(|s| s.lag_ms),
                "lastContactAgeMs": snap.as_ref().and_then(|s| s.last_contact_age_ms),
                "maxLagCommits": snap.as_ref().and_then(|s| s.max_lag_commits),
                "maxLagSeconds": snap.as_ref().and_then(|s| s.max_lag_seconds),
                "maxContactAgeMs": snap.as_ref().map(|s| s.max_contact_age_ms),
                "settingsTag": rep_file.settings_tag,
                "lastError": snap.as_ref().and_then(|s| s.last_error.clone()),
                "lastErrorCode": snap.as_ref().and_then(|s| s.last_error_code.clone()),
                "followers": followers,
                "captures": captures,
                "holds": holds,
            })
        }
        Role::Demoted => json!({
            "dataset": ds,
            "role": "demoted",
            "datasetId": store.dataset_id().to_string(),
            "lineage": lineage,
            "head": head_json,
            "followers": followers,
            "captures": captures,
        }),
    };

    Ok((StatusCode::OK, Json(body)).into_response())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitsQuery {
    #[serde(default)]
    pub after: u64,
    pub wait: Option<u64>,
    pub max_bytes: Option<usize>,
    #[serde(default)]
    pub bulk_changes: bool,
    pub follower: Option<String>,
}

fn history_gone_error(store: &sparkles::store::Store, head: u64, seq: u64) -> ApiError {
    let hist = store.history();
    let body = json!({
        "error": format!("commit {seq} history is no longer retained"),
        "code": "history-gone",
        "head": head,
        "oldestReconstructable": hist.oldest_reconstructable(),
    });
    ApiError::new(StatusCode::GONE, body)
}

/// Build `410 history-gone` only if the store's history epoch remains valid AFTER reading
/// retention metadata under the history lock; returns `Ok(err)` for a validated 410 payload
/// (which the async handler still fences right before publication) or `Err(503
/// history-superseded)` if a same-head cutover invalidated `start_epoch` (P2-1).
fn prepare_history_gone_for_epoch(
    store: &sparkles::store::Store,
    start_epoch: sparkles::store::HistoryEpoch,
    head: u64,
    seq: u64,
    #[cfg(any(test, feature = "failpoints"))] hook: Option<(&super::ReplicationManager, &str)>,
) -> Result<ApiError, ApiError> {
    if !store.check_history_epoch(start_epoch) {
        return Err(history_superseded_error());
    }
    #[cfg(any(test, feature = "failpoints"))]
    if let Some((mgr, ds)) = hook {
        mgr.run_commits_before_history_gone_hook(ds, seq);
    }
    let err = history_gone_error(store, head, seq);
    if !store.check_history_epoch(start_epoch) {
        return Err(history_superseded_error());
    }
    Ok(err)
}

/// Refuse to replicate a dataset with a graph that a view wrote without `declassify`. A
/// replica gets the triples and not the mark, so it would show them to readers that this
/// server refuses (spec F13 §6.1).
fn undeclassified(store: &sparkles::store::Store) -> Result<(), ApiError> {
    match store.undeclassified_view_graphs()?.first() {
        Some(graph) => Err(declassify_required(graph)),
        None => Ok(()),
    }
}

fn declassify_required(graph: &str) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        json!({
            "error": format!("the view graph <{graph}> is not declassified, and a replica would not restrict it"),
            "code": "declassify-required",
            "graph": graph,
        }),
    )
}

fn validate_follower_name(raw: Option<&str>) -> Result<Option<&str>, ApiError> {
    let Some(name) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if name.len() > 128 || name.chars().any(|c| c.is_control()) {
        return Err(ApiError::bad_request(
            "invalid follower query parameter (max 128 printable characters)",
        ));
    }
    Ok(Some(name))
}

/// `GET /api/v1/datasets/{ds}/replication/commits` — long-poll replication commit stream (spec F10 §2.3.1, §4.1).
pub async fn commits(
    State(st): State<Arc<AppState>>,
    Path(ds): Path<String>,
    Query(q): Query<CommitsQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let dataset = open_dataset(&st, &ds)?;
    let ds_id = dataset.store.dataset_id();
    let lineage = dataset.store.lineage();
    let follower_name = validate_follower_name(q.follower.as_deref())?;

    // 1. Validate caller's dataset identity / lineage header if supplied.
    if let Some(raw_id) = headers
        .get(SPARKLES_DATASET_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let client_id = uuid::Uuid::parse_str(raw_id)
            .map_err(|_| ApiError::bad_request("invalid Sparkles-Dataset-Id header"))?;
        if check_lineage(ds_id, &lineage, client_id, q.after) != LineageCheck::Current {
            let body = json!({
                "error": format!("dataset identity mismatch: primary is {ds_id}, follower sent {client_id}"),
                "code": "lineage-mismatch",
                "datasetId": ds_id.to_string(),
                "lineage": lineage,
            });
            return Ok((StatusCode::CONFLICT, Json(body)).into_response());
        }
    }

    undeclassified(&dataset.store)?;

    // 2. Reject ahead-of-primary cursors BEFORE recording any follower hold (P2-1).
    let head_now = dataset.store.head_commit().seq;
    if q.after > head_now {
        let body = json!({
            "error": format!("follower position {} is ahead of primary head {head_now}", q.after),
            "code": "ahead-of-primary",
            "head": head_now,
            "requested": q.after,
        });
        return Ok((StatusCode::CONFLICT, Json(body)).into_response());
    }

    // Optional previous recordHash header is recorded for observability only; the primary
    // never trusts caller-supplied hashes to chain envelopes (P1-6).
    let caller_prev_hash_hex = headers
        .get(SPARKLES_REPLICATION_PREV_HASH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| hex_decode_32(s.trim()).ok())
        .map(|h| hex_encode(&h));

    // Record follower heartbeat and update bounded `Hold::Replica`.
    let cfg = st.replication.config.load_full();
    let hold_ttl_ms = cfg.hold_ttl.as_millis().min(u64::MAX as u128) as u64;
    if let Some(fname) = follower_name {
        let _ = dataset.store.record_follower(
            fname,
            q.after,
            q.after,
            caller_prev_hash_hex.clone(),
            None,
            hold_ttl_ms,
        );
    }

    // Long-poll when caught up.
    let wait_secs = q.wait.unwrap_or(0).min(MAX_WAIT_SECS);
    let head = if q.after == head_now && wait_secs > 0 {
        let stream_metrics =
            st.replication
                .metrics
                .dataset_handle_for_opening(&st, &ds, dataset.open_id);
        stream_metrics
            .active_streams
            .fetch_add(1, Ordering::Relaxed);
        let h = wait_for_commit(&dataset.store, q.after + 1, Duration::from_secs(wait_secs)).await;
        stream_metrics
            .active_streams
            .fetch_sub(1, Ordering::Relaxed);
        // Refresh follower heartbeat at end of wait.
        if let Some(fname) = follower_name {
            let _ = dataset.store.record_follower(
                fname,
                q.after,
                q.after,
                caller_prev_hash_hex,
                None,
                hold_ttl_ms,
            );
        }
        h
    } else {
        head_now
    };

    // Re-check dataset id in case a promotion occurred while waiting.
    let ds_id_now = dataset.store.dataset_id();
    if ds_id_now != ds_id {
        let body = json!({
            "error": "dataset identity changed during wait",
            "code": "lineage-mismatch",
            "datasetId": ds_id_now.to_string(),
            "lineage": dataset.store.lineage(),
        });
        return Ok((StatusCode::CONFLICT, Json(body)).into_response());
    }

    // A view that marked its graph before this follower was recorded did not see it, and
    // one that marks later does.
    undeclassified(&dataset.store)?;

    let binary = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("application/rdf-patch+binary"));
    let max_bytes = q
        .max_bytes
        .unwrap_or(DEFAULT_MAX_BYTES)
        .clamp(1, HARD_MAX_BYTES);
    let bulk_changes = q.bulk_changes;
    let ds_handle = Arc::clone(&dataset);
    let st_metrics = Arc::clone(&st);
    let rep_mgr_metrics = Arc::clone(&st.replication);
    let ds_metrics_name = ds.clone();

    enum PreparedCommitsOutcome {
        Batch {
            body: Vec<u8>,
            current_head: u64,
            last_seq: u64,
            settings_tag: String,
            start_epoch: sparkles::store::HistoryEpoch,
            ds_metrics: Arc<super::DatasetMetrics>,
        },
        HistoryGone {
            err: ApiError,
            #[cfg(any(test, feature = "failpoints"))]
            seq: u64,
            start_epoch: sparkles::store::HistoryEpoch,
        },
    }

    let result =
        tokio::task::spawn_blocking(move || -> Result<PreparedCommitsOutcome, ApiError> {
            let store = &ds_handle.store;
            let start_epoch = store.history_epoch();
            if !start_epoch.is_stable() {
                return Err(history_superseded_error());
            }
            let mut body = Vec::new();
            let mut last_seq = q.after;
            let mut emitted_any = false;
            let mut parent_hash = if q.after == 0 || q.after >= head {
                [0u8; 32]
            } else {
                match resolve_canonical_hash_for_epoch_inner(
                    store,
                    q.after,
                    start_epoch,
                    #[cfg(any(test, feature = "failpoints"))]
                    Some((&rep_mgr_metrics, &ds_metrics_name)),
                ) {
                    Ok(h) => h,
                    Err(Error::Conflict(_)) => {
                        return Err(history_superseded_error());
                    }
                    Err(Error::HistoryGone(_)) => {
                        let err = prepare_history_gone_for_epoch(
                            store,
                            start_epoch,
                            head,
                            q.after,
                            #[cfg(any(test, feature = "failpoints"))]
                            Some((&rep_mgr_metrics, &ds_metrics_name)),
                        )?;
                        return Ok(PreparedCommitsOutcome::HistoryGone {
                            err,
                            #[cfg(any(test, feature = "failpoints"))]
                            seq: q.after,
                            start_epoch,
                        });
                    }
                    Err(e) => {
                        if !store.check_history_epoch(start_epoch) {
                            return Err(history_superseded_error());
                        }
                        return Err(e.into());
                    }
                }
            };

            // One forward walk of each covering log serves the batch's `next_bnode`
            // counters, instead of a whole-log read per commit.
            let mut next_bnodes = store.commit_next_bnodes();
            for (emitted, seq) in ((q.after + 1)..=head).enumerate() {
                if emitted >= MAX_COMMITS_PER_RESPONSE {
                    break;
                }
                let Some(info) = store.commit(seq) else {
                    if !store.check_history_epoch(start_epoch) {
                        return Err(history_superseded_error());
                    }
                    if emitted == 0 {
                        let err = prepare_history_gone_for_epoch(
                            store,
                            start_epoch,
                            head,
                            seq,
                            #[cfg(any(test, feature = "failpoints"))]
                            Some((&rep_mgr_metrics, &ds_metrics_name)),
                        )?;
                        return Ok(PreparedCommitsOutcome::HistoryGone {
                            err,
                            #[cfg(any(test, feature = "failpoints"))]
                            seq,
                            start_epoch,
                        });
                    }
                    break;
                };
                let next_bnode = match next_bnodes.get(seq) {
                    Ok(n) => n,
                    Err(Error::HistoryGone(_)) => {
                        if !store.check_history_epoch(start_epoch) {
                            return Err(history_superseded_error());
                        }
                        if emitted == 0 {
                            let err = prepare_history_gone_for_epoch(
                                store,
                                start_epoch,
                                head,
                                seq,
                                #[cfg(any(test, feature = "failpoints"))]
                                Some((&rep_mgr_metrics, &ds_metrics_name)),
                            )?;
                            return Ok(PreparedCommitsOutcome::HistoryGone {
                                err,
                                #[cfg(any(test, feature = "failpoints"))]
                                seq,
                                start_epoch,
                            });
                        }
                        break;
                    }
                    Err(e) => {
                        if !store.check_history_epoch(start_epoch) {
                            return Err(history_superseded_error());
                        }
                        return Err(e.into());
                    }
                };

                let ann = store.annotation(seq);
                let origin_id = store.origin_dataset_id(seq);
                if info.bulk && !bulk_changes {
                    let env = ReplicationEnvelope::bulk_copy(
                        origin_id,
                        seq,
                        parent_hash,
                        info,
                        next_bnode,
                        ann.as_ref().and_then(|a| a.message.clone()),
                        ann.as_ref().and_then(|a| a.digest),
                    );
                    let mut tmp = Vec::new();
                    {
                        let mut pw = PatchWriter::new(&mut tmp, binary);
                        write_envelope(&mut pw, &env).map_err(Error::Io)?;
                    }
                    if emitted > 0 && body.len() + tmp.len() > max_bytes {
                        break;
                    }
                    body.extend_from_slice(&tmp);
                    parent_hash = env.record_hash;
                    #[cfg(any(test, feature = "failpoints"))]
                    rep_mgr_metrics.run_commits_before_cache_hook(&ds_metrics_name, seq);
                    if !store.note_canonical_record_hash_for_epoch(
                        seq,
                        parent_hash,
                        false,
                        start_epoch,
                    )? {
                        return Err(history_superseded_error());
                    }
                    emitted_any = true;
                    last_seq = seq;
                    // BulkCopy stops the batch so follower can adopt the generation cleanly.
                    break;
                }

                let diff = match store.diff(
                    &At::Commit(seq - 1),
                    &At::Commit(seq),
                    &DiffOptions::default(),
                ) {
                    Ok(d) => d,
                    Err(Error::HistoryGone(_)) => {
                        if !store.check_history_epoch(start_epoch) {
                            return Err(history_superseded_error());
                        }
                        if emitted == 0 {
                            let err = prepare_history_gone_for_epoch(
                                store,
                                start_epoch,
                                head,
                                seq,
                                #[cfg(any(test, feature = "failpoints"))]
                                Some((&rep_mgr_metrics, &ds_metrics_name)),
                            )?;
                            return Ok(PreparedCommitsOutcome::HistoryGone {
                                err,
                                #[cfg(any(test, feature = "failpoints"))]
                                seq,
                                start_epoch,
                            });
                        }
                        break;
                    }
                    Err(e) => {
                        if !store.check_history_epoch(start_epoch) {
                            return Err(history_superseded_error());
                        }
                        return Err(e.into());
                    }
                };
                let changes = diff.iter().collect();
                let rc = ReplicatedCommit {
                    commit: info,
                    next_bnode,
                    message: ann.as_ref().and_then(|a| a.message.clone()),
                    digest: ann.as_ref().and_then(|a| a.digest),
                    changes,
                };
                let env = ReplicationEnvelope::data_commit(origin_id, seq, parent_hash, rc);

                let mut tmp = Vec::new();
                {
                    let mut pw = PatchWriter::new(&mut tmp, binary);
                    write_envelope(&mut pw, &env).map_err(Error::Io)?;
                }
                if emitted > 0 && body.len() + tmp.len() > max_bytes {
                    break;
                }
                body.extend_from_slice(&tmp);
                parent_hash = env.record_hash;
                #[cfg(any(test, feature = "failpoints"))]
                rep_mgr_metrics.run_commits_before_cache_hook(&ds_metrics_name, seq);
                if !store.note_canonical_record_hash_for_epoch(
                    seq,
                    parent_hash,
                    false,
                    start_epoch,
                )? {
                    return Err(history_superseded_error());
                }
                emitted_any = true;
                last_seq = seq;
            }

            if emitted_any {
                if !store.note_canonical_record_hash_for_epoch(
                    last_seq,
                    parent_hash,
                    true,
                    start_epoch,
                )? {
                    return Err(history_superseded_error());
                }
            } else if !store.check_history_epoch(start_epoch) {
                return Err(history_superseded_error());
            }

            let settings = collect_followed_settings(store, store.root());
            #[cfg(any(test, feature = "failpoints"))]
            rep_mgr_metrics.run_commits_before_metrics_hook(&ds_metrics_name, last_seq);
            // Resolve the metrics handle inside the blocking worker BEFORE the final epoch
            // fence so contention on `metrics.per_dataset` neither blocks an async worker nor
            // delays past the fence and lets a superseded HTTP 200 escape (P1-1). Bind it to
            // `ds_handle.open_id` so a concurrently deleted memory dataset falls back to `$other`
            // without resurrecting its named label.
            let ds_metrics = rep_mgr_metrics.metrics.dataset_handle_for_opening(
                &st_metrics,
                &ds_metrics_name,
                ds_handle.open_id,
            );
            if !store.check_history_epoch(start_epoch) {
                return Err(history_superseded_error());
            }
            Ok(PreparedCommitsOutcome::Batch {
                body,
                current_head: head,
                last_seq,
                settings_tag: settings.tag,
                start_epoch,
                ds_metrics,
            })
        })
        .await
        .map_err(|e| ApiError::internal(&format!("replication stream task failed: {e}")))??;

    match result {
        PreparedCommitsOutcome::HistoryGone {
            err,
            #[cfg(any(test, feature = "failpoints"))]
            seq,
            start_epoch,
        } => {
            // Assemble the complete HTTP 410 response BEFORE the final epoch fence so
            // neither the spawn_blocking join handoff nor response serialization can
            // publish a superseded 410 after a concurrent same-head cutover (P2-1).
            let resp = err.into_response();
            #[cfg(any(test, feature = "failpoints"))]
            {
                let mgr = Arc::clone(&st.replication);
                let ds_h = ds.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    mgr.run_commits_before_history_gone_publish_hook(&ds_h, seq);
                })
                .await;
            }
            if !dataset.store.check_history_epoch(start_epoch) {
                return Err(history_superseded_error());
            }
            Ok(resp)
        }
        PreparedCommitsOutcome::Batch {
            body,
            current_head,
            last_seq,
            settings_tag,
            start_epoch,
            ds_metrics,
        } => {
            let body_len = body.len() as u64;
            let ct = if binary {
                "application/rdf-patch+binary"
            } else {
                "application/rdf-patch"
            };
            let mut resp = (StatusCode::OK, body).into_response();
            let h = resp.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
            if let Ok(v) = HeaderValue::from_str(&ds_id_now.to_string()) {
                h.insert(SPARKLES_DATASET_ID, v);
            }
            if let Ok(v) = HeaderValue::from_str(&current_head.to_string()) {
                h.insert(crate::http::history::SPARKLES_HEAD, v);
            }
            if let Ok(v) = HeaderValue::from_str(&last_seq.to_string()) {
                h.insert(SPARKLES_REPLICATION_NEXT, v);
            }
            if let Ok(v) = HeaderValue::from_str(&settings_tag) {
                h.insert(SPARKLES_SETTINGS_TAG, v);
            }

            #[cfg(any(test, feature = "failpoints"))]
            {
                let mgr = Arc::clone(&st.replication);
                let ds_h = ds.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    mgr.run_commits_before_publish_hook(&ds_h, last_seq);
                })
                .await;
            }
            if !dataset.store.check_history_epoch(start_epoch) {
                return Err(history_superseded_error());
            }
            ds_metrics.bytes_sent.fetch_add(body_len, Ordering::Relaxed);
            Ok(resp)
        }
    }
}

/// `POST /api/v1/datasets/{ds}/replication/captures` — create a consistent snapshot capture for bootstrap
/// or catch-up (spec F10 §2.3.2).
pub async fn create_capture(
    State(st): State<Arc<AppState>>,
    Path(ds): Path<String>,
) -> Result<Response, ApiError> {
    let dataset = open_dataset(&st, &ds)?;
    undeclassified(&dataset.store)?;
    let cfg = st.replication.config.load_full();
    let id = uuid::Uuid::new_v4().to_string();
    let reservation = match st
        .replication
        .try_reserve_capture(&ds, &id, cfg.max_captures)
    {
        Ok(r) => r,
        Err(active) => {
            let mut resp = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": format!("dataset /{ds} already has {active} active replication captures (limit {})", cfg.max_captures),
                    "code": "too-many-captures",
                })),
            )
                .into_response();
            resp.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
            return Ok(resp);
        }
    };

    let ds_handle = Arc::clone(&dataset);
    let ds_name = ds.clone();
    let id_clone = id.clone();
    let ttl = cfg.capture_ttl;
    #[cfg(any(test, feature = "failpoints"))]
    let rep_mgr_hook = Arc::clone(&st.replication);

    // Move `reservation` INTO the blocking builder job so HTTP cancellation cannot drop the
    // slot while capture resources are still being built, and if cancelled the returned
    // `(ActiveCapture, CaptureReservation, HistoryEpoch)` drops both cleanly without
    // publishing `Ready` (P2-1, P1-1, P2-2).
    let (active_cap, reservation, start_epoch) = tokio::task::spawn_blocking(
        move || -> Result<
            (
                Arc<ActiveCapture>,
                super::CaptureReservation,
                sparkles::store::HistoryEpoch,
            ),
            ApiError,
        > {
            let start_epoch = ds_handle.store.history_epoch();
            if !start_epoch.is_stable() {
                return Err(history_superseded_error());
            }
            let cap = match ds_handle.store.streaming_replication_capture(&id_clone) {
                Ok(c) => c,
                Err(e) => {
                    if !ds_handle.store.check_history_epoch(start_epoch) {
                        return Err(history_superseded_error());
                    }
                    return Err(e.into());
                }
            };
            // A view can have marked and written its graph since the check above, so the
            // registry inside the capture decides.
            if let Some(graph) = cap.undeclassified_view_graphs()?.first() {
                return Err(declassify_required(graph));
            }
            #[cfg(any(test, feature = "failpoints"))]
            rep_mgr_hook.run_capture_build_hook(&id_clone);
            let now_ms = chrono::Utc::now().timestamp_millis();
            let expires_ms = now_ms.saturating_add(ttl.as_millis().min(i64::MAX as u128) as i64);
            let cut_hash = if cap.commit.seq == 0 {
                None
            } else {
                let h = match resolve_canonical_hash_for_epoch_inner(
                    &ds_handle.store,
                    cap.commit.seq,
                    start_epoch,
                    #[cfg(any(test, feature = "failpoints"))]
                    Some((&rep_mgr_hook, &ds_name)),
                ) {
                    Ok(h) => h,
                    Err(Error::Conflict(_)) => {
                        return Err(history_superseded_error());
                    }
                    Err(Error::HistoryGone(_)) => {
                        if !ds_handle.store.check_history_epoch(start_epoch) {
                            return Err(history_superseded_error());
                        }
                        let next_bnode = ds_handle
                            .store
                            .commit_next_bnode(cap.commit.seq)
                            .unwrap_or_else(|_| ds_handle.store.next_bnode_counter());
                        let ann = ds_handle.store.annotation(cap.commit.seq);
                        let origin_id = ds_handle.store.origin_dataset_id(cap.commit.seq);
                        let anchor = compute_cut_anchor_hash(
                            origin_id,
                            &cap.commit,
                            next_bnode,
                            ann.as_ref().and_then(|a| a.message.as_deref()),
                            ann.as_ref().and_then(|a| a.digest),
                        );
                        if !ds_handle.store.note_canonical_record_hash_for_epoch(
                            cap.commit.seq,
                            anchor,
                            true,
                            start_epoch,
                        )? {
                            return Err(history_superseded_error());
                        }
                        anchor
                    }
                    Err(e) => {
                        if !ds_handle.store.check_history_epoch(start_epoch) {
                            return Err(history_superseded_error());
                        }
                        return Err(e.into());
                    }
                };
                Some(hex_encode(&h))
            };
            if !ds_handle.store.check_history_epoch(start_epoch) {
                return Err(history_superseded_error());
            }

            let manifest = capture_manifest(&cap, id_clone.clone(), ds_name.clone(), expires_ms, cut_hash)?;

            Ok((
                Arc::new(ActiveCapture {
                    id: id_clone,
                    dataset: ds_name,
                    manifest,
                    capture: Arc::new(cap),
                    created_at: Instant::now(),
                    last_activity: parking_lot::Mutex::new(Instant::now()),
                    ttl,
                }),
                reservation,
                start_epoch,
            ))
        },
    )
    .await
    .map_err(|e| ApiError::internal(&format!("capture creation task failed: {e}")))??;

    let manifest = active_cap.manifest.clone();
    #[cfg(any(test, feature = "failpoints"))]
    {
        let mgr = Arc::clone(&st.replication);
        let id_h = active_cap.id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            mgr.run_capture_before_publish_hook(&id_h);
        })
        .await;
    }
    match reservation.commit_for_epoch(active_cap, &dataset.store, start_epoch) {
        CaptureCommitOutcome::Committed => {
            Ok((StatusCode::CREATED, Json(manifest)).into_response())
        }
        CaptureCommitOutcome::Superseded => Err(history_superseded_error()),
        CaptureCommitOutcome::ReservationMissing => Err(ApiError::internal(
            "capture reservation disappeared before publication",
        )),
    }
}

/// `GET /api/v1/datasets/{ds}/replication/captures/{id}` — inspect an open capture manifest.
pub async fn get_capture(
    State(st): State<Arc<AppState>>,
    Path((ds, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let _ = open_dataset(&st, &ds)?;
    let Some(cap) = st.replication.get_capture(&ds, &id) else {
        return Err(ApiError::not_found(&format!("no such capture: {id}")));
    };
    Ok((StatusCode::OK, Json(cap.manifest.clone())).into_response())
}

/// `DELETE /api/v1/datasets/{ds}/replication/captures/{id}` — release a capture lease early.
pub async fn delete_capture(
    State(st): State<Arc<AppState>>,
    Path((ds, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let _ = open_dataset(&st, &ds)?;
    if st.replication.remove_capture(&ds, &id) {
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        Err(ApiError::not_found(&format!("no such capture: {id}")))
    }
}

#[derive(Debug, Deserialize)]
pub struct PieceQuery {
    #[serde(default)]
    pub piece: u64,
}

/// `GET /api/v1/datasets/{ds}/replication/captures/{id}/files/{*path}?piece=K` — download one piece of a
/// captured file with RFC 9530 `Content-Digest: sha-256=:<base64>:` (spec F10 §2.3.2).
pub async fn download_piece(
    State(st): State<Arc<AppState>>,
    Path((ds, id, rel_path)): Path<(String, String, String)>,
    Query(q): Query<PieceQuery>,
) -> Result<Response, ApiError> {
    let dataset = open_dataset(&st, &ds)?;
    validate_capture_rel_path(&rel_path)
        .map_err(|e| ApiError::bad_request(&format!("invalid capture file path: {e}")))?;
    let Some(cap) = st.replication.get_capture(&ds, &id) else {
        return Err(ApiError::not_found(&format!("no such capture: {id}")));
    };
    let piece_bytes = cap.manifest.piece_bytes.max(1);
    let piece_idx = q.piece;
    let cap_clone = cap.clone();

    let (bytes, digest_hdr) =
        tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, String), ApiError> {
            let Some(file) = cap_clone.manifest.files.iter().find(|f| f.path == rel_path) else {
                return Err(ApiError::not_found(&format!(
                    "file '{rel_path}' not in capture"
                )));
            };
            let offset = piece_idx.checked_mul(piece_bytes).ok_or_else(|| {
                ApiError::bad_request(&format!(
                    "piece {piece_idx} offset overflow for '{rel_path}'"
                ))
            })?;
            if file.size == 0 && piece_idx == 0 {
                let d: [u8; 32] = Sha256::digest([]).into();
                let b64 = base64::engine::general_purpose::STANDARD.encode(d);
                return Ok((Vec::new(), format!("sha-256=:{b64}:")));
            }
            if offset >= file.size {
                return Err(ApiError::bad_request(&format!(
                    "piece {piece_idx} is out of range for '{rel_path}' (size {})",
                    file.size
                )));
            }
            let to_read = (file.size - offset).min(piece_bytes) as usize;
            let mut buf = vec![0u8; to_read];
            cap_clone
                .capture
                .read_replication_piece(&rel_path, offset, &mut buf)
                .map_err(Error::Io)?;
            let d: [u8; 32] = Sha256::digest(&buf).into();
            let b64 = base64::engine::general_purpose::STANDARD.encode(d);
            Ok((buf, format!("sha-256=:{b64}:")))
        })
        .await
        .map_err(|e| ApiError::internal(&format!("capture piece read failed: {e}")))??;

    st.replication
        .metrics
        .with_dataset_for_opening(&st, &ds, dataset.open_id, |m| {
            m.bytes_sent
                .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        });

    let mut resp = (StatusCode::OK, bytes).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(v) = HeaderValue::from_str(&digest_hdr) {
        h.insert("content-digest", v);
    }
    Ok(resp)
}

/// `GET /api/v1/datasets/{ds}/settings/replication` — return followed settings on `main` and their SHA-256 tag
/// (spec F10 §2.9, R14a).
pub async fn settings(
    State(st): State<Arc<AppState>>,
    Path(ds): Path<String>,
) -> Result<Response, ApiError> {
    let dataset = open_dataset(&st, &ds)?;
    let ds_handle = Arc::clone(&dataset);
    let payload = tokio::task::spawn_blocking(move || {
        collect_followed_settings(&ds_handle.store, ds_handle.store.root())
    })
    .await
    .map_err(|e| ApiError::internal(&format!("settings snapshot failed: {e}")))?;

    let mut resp = (StatusCode::OK, Json(payload.clone())).into_response();
    if let Ok(v) = HeaderValue::from_str(&payload.tag) {
        resp.headers_mut().insert(SPARKLES_SETTINGS_TAG, v);
    }
    Ok(resp)
}

fn capture_manifest(
    cap: &sparkles::store::BackupCapture,
    id_clone: String,
    ds_name: String,
    expires_ms: i64,
    cut_hash: Option<String>,
) -> sparkles::Result<CaptureManifest> {
    let files: Vec<CaptureFileEntry> = cap
        .replication_members()
        .map(|(path, kind, size)| CaptureFileEntry {
            path: path.to_owned(),
            kind: kind.as_str().to_owned(),
            size,
        })
        .collect();

    Ok(CaptureManifest {
        format: CAPTURE_MANIFEST_FORMAT,
        capture_kind: "single".into(),
        requires: Vec::new(),
        minimum_reader: cap.minimum_reader()?,
        id: id_clone,
        expires: rfc3339_ms(expires_ms),
        dataset: CaptureDatasetInfo {
            name: ds_name,
            id: cap.dataset_id,
            kind: if cap.in_memory {
                "memory".into()
            } else {
                "persistent".into()
            },
        },
        commit: CaptureCommitInfo {
            seq: cap.commit.seq,
            timestamp: rfc3339_ms(cap.commit.timestamp_ms),
            kind: cap.commit.kind.name().into(),
            inserted: cap.commit.inserted,
            deleted: cap.commit.deleted,
            quads: cap.commit.quads,
            bulk: cap.commit.bulk,
            exact: cap.commit.exact,
            unvalidated: cap.commit.unvalidated,
        },
        generation: cap.generation.clone(),
        index_format: cap.index_format,
        index_features: cap.index_features.clone(),
        piece_bytes: DEFAULT_PIECE_BYTES,
        cut_stream_pos: cap.commit.seq,
        cut_record_hash: cut_hash,
        files,
    })
}

#[test]
fn replication_manifest_tracks_packed_capture() {
    let Ok(profile) = std::env::var("SPARKLES_CAPTURE_TEST_PROFILE") else {
        let profiles = [
            "physical",
            "virtual",
            #[cfg(unix)]
            "runs",
        ];
        for profile in profiles {
            assert!(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .arg("replication_manifest_tracks_packed_capture")
                    .env("SPARKLES_CAPTURE_TEST_PROFILE", profile)
                    .env(
                        "SPARKLES_FORMAT7_LSM",
                        if profile == "runs" { "1" } else { "0" }
                    )
                    .env(
                        "SPARKLES_FORMAT6_DEFAULT_GSPO",
                        if profile == "virtual" { "1" } else { "0" }
                    )
                    .env("SPARKLES_FORMAT6_BP128", "1")
                    .status()
                    .unwrap()
                    .success()
            );
        }
        return;
    };
    let layered = profile == "runs";
    let virtual_gspo = profile == "virtual" || layered;
    let root = tempfile::tempdir().unwrap();
    let store =
        sparkles::store::Store::open(&root.path().join("primary"), Default::default()).unwrap();
    let flat = store.streaming_replication_capture("flat").unwrap();
    let mut legacy = capture_manifest(&flat, "flat".into(), "test".into(), 0, None).unwrap();
    let path = root.path().join("flat");
    flat.write_to(&path).unwrap();
    assert_eq!(legacy.index_format, 5);
    legacy.validate_staged(&path).unwrap();
    legacy.index_features.clear();
    legacy.minimum_reader = 5;
    legacy.validate_staged(&path).unwrap();
    drop(flat);
    sparkles::sparql::update::update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> 1 }",
        &Default::default(),
    )
    .unwrap();
    store
        .compact_with(&sparkles::store::CompactOptions {
            format6: true,
            ..Default::default()
        })
        .unwrap();
    if layered {
        sparkles::sparql::update::update(
            &store,
            "INSERT DATA { <urn:s> <urn:p> 2 }",
            &Default::default(),
        )
        .unwrap();
        store.compact_with(&Default::default()).unwrap();
    }
    let cap = store.streaming_replication_capture("packed").unwrap();
    assert_eq!(cap.index_format, if layered { 7 } else { 6 });
    assert!(cap.index_features.iter().any(|f| f == "bp128-columns"));
    let manifest = capture_manifest(&cap, "packed".into(), "test".into(), 0, None).unwrap();
    assert_eq!(
        (
            manifest.index_format,
            manifest.minimum_reader,
            &manifest.index_features
        ),
        (
            cap.index_format,
            if layered {
                20
            } else if virtual_gspo {
                19
            } else {
                18
            },
            &cap.index_features
        )
    );
    manifest.validate().unwrap();
    if layered {
        assert!(manifest.files.iter().any(|f| f.path.contains("/run-")));
        let mut old = manifest.clone();
        old.minimum_reader = 19;
        assert!(old.validate().is_err());
    }
    let stage = root.path().join("captured");
    cap.write_to(&stage).unwrap();
    manifest.validate_staged(&stage).unwrap();
    let mut legacy = manifest.clone();
    legacy.index_format = 5;
    legacy.minimum_reader = 5;
    legacy.index_features.clear();
    assert_eq!(legacy.validate_staged(&stage).is_ok(), !virtual_gspo);
    let mut missing = manifest.clone();
    missing.files.retain(|f| !f.path.ends_with("/stats.bin"));
    assert!(missing.validate_staged(&stage).is_err());
    let mut wrong = manifest.clone();
    wrong.minimum_reader = 17;
    assert!(wrong.validate_staged(&stage).is_err());
    wrong = manifest.clone();
    wrong.index_features.clear();
    assert!(wrong.validate_staged(&stage).is_err());
    let file = stage.join("dataset.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    v["minimumReader"] = (manifest.minimum_reader - 1).into();
    std::fs::write(&file, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    assert!(legacy.validate_staged(&stage).is_err());
    assert!(manifest.validate_staged(&stage).is_err());
}

#[test]
fn replication_preflight_managed_floor() {
    use sparkles::managed::{OwnerEntry, OwnerKind};
    let tmp = tempfile::tempdir().unwrap();
    let store = sparkles::store::Store::open(&tmp.path().join("db"), Default::default()).unwrap();
    let settings = br#"{"format":1,"profile":1}"#;
    store
        .enable_managed(
            OwnerKind::Evidence,
            OwnerEntry::for_settings(1, vec!["urn:managed".into()], settings),
            settings,
        )
        .unwrap();
    let cap = store.streaming_replication_capture("managed").unwrap();
    let mut m = capture_manifest(&cap, "managed".into(), "test".into(), 0, None).unwrap();
    let stage = tmp.path().join("stage");
    cap.write_to(&stage).unwrap();
    assert!(stage.join("managed.json").is_file());
    m.validate_staged(&stage).unwrap();
    let copy = tmp.path().join("replica");
    cap.write_to(&copy).unwrap();
    let replica = sparkles::store::Store::open(&copy, Default::default()).unwrap();
    replica
        .set_role(Role::Replica {
            primary: sparkles::replication::PrimaryRef {
                url: "http://127.0.0.1:3030".into(),
                dataset: "test".into(),
            },
        })
        .unwrap();
    let dataset = stage.join("dataset.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&dataset).unwrap()).unwrap();
    value["minimumReader"] = 5.into();
    let bytes = serde_json::to_vec_pretty(&value).unwrap();
    std::fs::write(&dataset, &bytes).unwrap();
    m.files
        .iter_mut()
        .find(|f| f.path == "dataset.json")
        .unwrap()
        .size = bytes.len() as u64;
    m.minimum_reader = 5;
    let modern = m.validate_staged(&stage).is_err();
    m.index_features.clear();
    let legacy = m.validate_staged(&stage).is_err();
    assert_eq!((modern, legacy), (true, true));
    assert!(
        matches!(replica.adopt_generation(&stage),Err(Error::Corrupt(msg)) if msg.contains("requires 6"))
    );
    assert_eq!(std::fs::read(dataset).unwrap(), bytes);
}

#[test]
fn replication_preflight_flat_inventory_and_head() {
    let tmp = tempfile::tempdir().unwrap();
    let store = sparkles::store::Store::open(&tmp.path().join("db"), Default::default()).unwrap();
    let cap = store.streaming_replication_capture("flat").unwrap();
    let m = capture_manifest(&cap, "flat".into(), "test".into(), 0, None).unwrap();
    let stage = tmp.path().join("stage");
    cap.write_to(&stage).unwrap();
    m.validate_staged(&stage).unwrap();
    let mut bad = m.clone();
    bad.commit.seq += 1;
    bad.cut_stream_pos = bad.commit.seq;
    let mut rejected = vec![bad.validate_staged(&stage).is_err()];
    bad = m.clone();
    bad.commit.quads += 1;
    rejected.push(bad.validate_staged(&stage).is_err());
    for path in [
        format!("{}/unexpected.dat", m.generation),
        "unexpected.json".to_string(),
    ] {
        let file = stage.join(&path);
        std::fs::write(&file, b"extra").unwrap();
        rejected.push(m.validate_staged(&stage).is_err());
        let mut declared = m.clone();
        declared.files.push(CaptureFileEntry {
            path,
            kind: "immutable".into(),
            size: 5,
        });
        rejected.push(declared.validate_staged(&stage).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"extra");
        std::fs::remove_file(file).unwrap();
    }
    assert_eq!(rejected, vec![true; 6]);
    assert!(!stage.join("replication.json").exists());
    for f in &cap.files {
        let mut bytes = vec![0; f.len as usize];
        let mut read = 0;
        while read < bytes.len() {
            let n = f.read_at(read as u64, &mut bytes[read..]).unwrap();
            assert_ne!(n, 0);
            read += n;
        }
        assert_eq!(std::fs::read(stage.join(&f.path)).unwrap(), bytes);
    }
}

#[test]
fn replication_preflight_base_quads_without_replay() {
    let tmp = tempfile::tempdir().unwrap();
    let store = sparkles::store::Store::open(&tmp.path().join("db"), Default::default()).unwrap();
    let cap = store.streaming_replication_capture("base").unwrap();
    let mut m = capture_manifest(&cap, "base".into(), "test".into(), 0, None).unwrap();
    let stage = tmp.path().join("stage");
    cap.write_to(&stage).unwrap();
    m.validate_staged(&stage).unwrap();
    let path = format!("{}/commit.json", m.generation);
    let mut json: J = serde_json::from_slice(&std::fs::read(stage.join(&path)).unwrap()).unwrap();
    assert_eq!(json["commit"]["seq"], m.commit.seq);
    json["commit"]["quads"] = (m.commit.quads + 1).into();
    let bytes = serde_json::to_vec_pretty(&json).unwrap();
    std::fs::write(stage.join(&path), &bytes).unwrap();
    m.files.iter_mut().find(|f| f.path == path).unwrap().size = bytes.len() as u64;
    let contents = || {
        m.files
            .iter()
            .map(|f| std::fs::read(stage.join(&f.path)).unwrap())
            .collect::<Vec<_>>()
    };
    let before = contents();
    assert!(m.validate_staged(&stage).is_err());
    assert!(!stage.join("replication.json").exists());
    assert_eq!(contents(), before);
}

#[test]
fn replication_preflight_configuration_history_surplus() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    drop(sparkles::store::Store::open(&root, Default::default()).unwrap());
    let prep =
        sparkles::access::Preparation::new(sparkles::task::Control::none(), 64 << 20).unwrap();
    sparkles::migrate::activate_configuration_history(&root, false, &prep).unwrap();
    let store = sparkles::store::Store::open(&root, Default::default()).unwrap();
    let cap = store.streaming_replication_capture("history").unwrap();
    let m = capture_manifest(&cap, "history".into(), "test".into(), 0, None).unwrap();
    let stage = tmp.path().join("stage");
    cap.write_to(&stage).unwrap();
    m.validate_staged(&stage).unwrap();
    let lineage = m
        .files
        .iter()
        .find_map(|f| f.path.strip_suffix("/coverage.json"))
        .unwrap();
    let mut rejected = Vec::new();
    for path in [
        "evidence-history/unexpected.json".to_owned(),
        format!("{lineage}/generations/{}.json", "a".repeat(64)),
    ] {
        let file = stage.join(&path);
        std::fs::write(&file, b"extra").unwrap();
        let mut declared = m.clone();
        declared.files.push(CaptureFileEntry {
            path,
            kind: "immutable".into(),
            size: 5,
        });
        rejected.push(declared.validate_staged(&stage).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"extra");
        std::fs::remove_file(file).unwrap();
    }

    // An imported source may carry prefixes only if its descriptor lists them.
    let clone = tmp.path().join("clone");
    store.clone_to(&clone, &Default::default()).unwrap();
    let imported = sparkles::store::Store::open(&clone, Default::default()).unwrap();
    let cap = imported.streaming_replication_capture("imported").unwrap();
    let mut m = capture_manifest(&cap, "imported".into(), "test".into(), 0, None).unwrap();
    let stage = tmp.path().join("imported");
    cap.write_to(&stage).unwrap();
    m.validate_staged(&stage).unwrap();
    let source = m
        .files
        .iter()
        .find_map(|f| f.path.strip_suffix("/source/dataset.json"))
        .unwrap();
    let path = format!("{source}/source/prefixes.json");
    assert!(!stage.join(&path).exists());
    std::fs::write(stage.join(&path), b"{}").unwrap();
    m.files.push(CaptureFileEntry {
        path,
        kind: "immutable".into(),
        size: 2,
    });
    rejected.push(m.validate_staged(&stage).is_err());
    assert_eq!(rejected, [true; 3]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::replication::registry::{Placement, REGISTRY, Subject};
    use std::collections::BTreeSet;

    #[test]
    fn followed_settings_match_the_registry() {
        let registered: BTreeSet<_> = REGISTRY
            .iter()
            .filter(|(_, placement)| *placement == Placement::Followed)
            .map(|(subject, _)| match subject {
                Subject::Dataset(name) => *name,
                Subject::DatasetDir(dir) => {
                    assert!(is_allowed_followed_settings_path(&format!(
                        "{dir}/shapes.ttl"
                    )));
                    *dir
                }
                other => panic!("{other:?} cannot be a followed setting"),
            })
            .collect();
        let served: BTreeSet<_> = FOLLOWED_SETTINGS_FILES
            .iter()
            .copied()
            // the validation directory, and the typed fields of the payload
            .chain(["validation", "prefixes.json", "prefixes-removed.json"])
            .collect();
        assert_eq!(registered, served);
    }

    /// A replica gets the settings for Cypher and the graphs reserved for views with its
    /// capture. A later change of them is no change of the followed settings.
    #[test]
    fn inherited_settings_travel_only_in_captures() {
        use sparkles::incr::graphs;
        for (subject, placement) in REGISTRY {
            if let (Subject::Dataset(name), Placement::Inherited) = (subject, placement) {
                assert!(!is_allowed_followed_settings_path(name), "{name}");
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("db");
        let store = sparkles::store::Store::open(&root, Default::default()).unwrap();
        let change = |step: u32| {
            let cypher = json!({ "maxPathLength": step });
            let bytes = sparkles::formats::settings_to_vec("cypher.json", &cypher).unwrap();
            std::fs::write(root.join("cypher.json"), bytes).unwrap();
            graphs::update(&store, |g| g.reserve("types", &format!("urn:types{step}"))).unwrap();
        };
        change(3);
        let cap = store.streaming_replication_capture("inherited").unwrap();
        let manifest = capture_manifest(&cap, "inherited".into(), "ds".into(), 0, None).unwrap();
        let stage = tmp.path().join("stage");
        cap.write_to(&stage).unwrap();
        manifest.validate_staged(&stage).unwrap();
        for name in ["cypher.json", graphs::FILE] {
            assert!(manifest.files.iter().any(|f| f.path == name), "{name}");
            assert_eq!(
                std::fs::read(stage.join(name)).unwrap(),
                std::fs::read(root.join(name)).unwrap(),
                "{name}"
            );
        }

        let before = collect_followed_settings(&store, Some(&root));
        assert!(before.files.is_empty(), "{:?}", before.files);
        change(4);
        for name in ["cypher.json", graphs::FILE] {
            assert_ne!(
                std::fs::read(stage.join(name)).unwrap(),
                std::fs::read(root.join(name)).unwrap(),
                "{name}"
            );
        }
        let after = collect_followed_settings(&store, Some(&root));
        assert_eq!(after.tag, before.tag);
    }
}
