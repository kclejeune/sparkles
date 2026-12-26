//! Follower runtime: bootstrap, streaming catch-up, settings sync, lineage following,
//! online generation adoption, and reseed (spec F10 §2.4, §4.1–§4.4, §4.7, §13.3).

#[cfg(feature = "backup")]
use super::config::BootstrapSource;
use super::config::{
    BulkMode, ReplicaSpec, build_replication_url, read_token_file, validate_primary_url,
};
#[cfg(feature = "backup")]
use super::primary::resolve_canonical_hash;
use super::primary::{
    FOLLOWED_SETTINGS_FILES, FollowedSettingsPayload, compute_followed_settings_tag,
    is_allowed_followed_settings_path,
};
use super::{
    FollowerHandle, FollowerState, ReplicationFailure, SPARKLES_REPLICATION_NEXT,
    SPARKLES_REPLICATION_PREV_HASH, SPARKLES_SETTINGS_TAG,
};
use crate::http::SPARKLES_DATASET_ID;
use crate::state::{AppState, Dataset, DbType, Lookup};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
use sha2::{Digest, Sha256};
use sparkles::error::Error as CoreError;
use sparkles::fsutil::{sync_dir, write_atomic};
use sparkles::outbound::OutboundPolicy;
use sparkles::replication::{
    CaptureManifest, EnvelopeVariant, LineageCheck, LineageEntry, PrimaryRef, ReplicationEnvelope,
    ReplicationFile, Role, SEED_DIR_PREFIX, check_lineage, hex_decode_32, read_envelopes,
    validate_capture_id, validate_capture_rel_path, write_replication_file,
};
use sparkles::store::{Store, StoreOptions};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::Notify;

const MAX_MANIFEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_SETTINGS_BYTES: usize = 16 * 1024 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
pub const DEFAULT_MAX_STREAM_BODY_BYTES: usize = 64 * 1024 * 1024;

/// RAII guard removing a `.seed-*` staging directory on drop unless explicitly disarmed (P2-1, P2-6).
pub struct StagingGuard {
    path: PathBuf,
    armed: bool,
}

impl StagingGuard {
    pub fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn disarm(mut self) -> PathBuf {
        self.armed = false;
        self.path.clone()
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// Build a reqwest client configured for a follower's TLS, static mTLS, redirect, and
/// optional outbound SSRF policy rules (P1-6, P2-3).
pub fn build_client(
    spec: &ReplicaSpec,
    outbound: Option<&OutboundPolicy>,
) -> Result<reqwest::Client> {
    validate_primary_url(&spec.primary, spec.allow_http)?;
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(
            spec.wait_seconds.saturating_add(30).max(30),
        ));

    if spec.enforce_outbound {
        let policy = outbound
            .ok_or_else(|| anyhow!("outbound policy is required for admin-configured follower"))?;
        policy
            .check_url(&spec.primary)
            .map_err(|e| anyhow!("primary URL rejected by outbound policy: {e}"))?;
        // Disable environment proxy discovery so HTTP_PROXY / HTTPS_PROXY cannot bypass
        // destination DNS policy checks (matching `OutboundPolicy`'s own HTTP clients; P1-6).
        builder = builder.no_proxy().dns_resolver(policy.dns_resolver());
    }

    let (identity, identity_key) = match (&spec.client_cert_file, &spec.client_key_file) {
        (Some(cert), Some(key)) => (Some(cert.clone()), Some(key.clone())),
        _ => (None, None),
    };
    let tls = sparkles_tls::ClientOptions {
        profile: sparkles_tls::client::ambient_profile()?,
        ca: spec.ca_file.clone(),
        identity,
        identity_key,
        ..Default::default()
    };
    builder = builder.tls_backend_preconfigured(
        tls.load()
            .context("TLS of the replication client")?
            .config(),
    );

    builder.build().context("building replication HTTP client")
}

/// Error returned by [`read_bounded_bytes_typed`] distinguishing body-limit overflow
/// (used by P1-7 oversized-commit capture fallback) from transport/other errors.
enum ReadBoundedError {
    TooLarge(String),
    Other(anyhow::Error),
}

impl From<ReadBoundedError> for anyhow::Error {
    fn from(e: ReadBoundedError) -> Self {
        match e {
            ReadBoundedError::TooLarge(msg) => anyhow!("{msg}"),
            ReadBoundedError::Other(err) => err,
        }
    }
}

/// Read an HTTP response body with a strict upper bound so a hostile or buggy peer cannot
/// cause unbounded memory allocation (P1-7, P1-10).
async fn read_bounded_bytes_typed(
    mut resp: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> std::result::Result<Vec<u8>, ReadBoundedError> {
    if let Some(cl) = resp.content_length()
        && cl > max_bytes as u64
    {
        return Err(ReadBoundedError::TooLarge(format!(
            "{label} exceeds maximum size of {max_bytes} bytes (Content-Length {cl})"
        )));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .with_context(|| format!("reading {label}"))
        .map_err(ReadBoundedError::Other)?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ReadBoundedError::TooLarge(format!(
                "{label} exceeded maximum size of {max_bytes} bytes"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn read_bounded_bytes(
    resp: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>> {
    read_bounded_bytes_typed(resp, max_bytes, label)
        .await
        .map_err(Into::into)
}

async fn read_bounded_error(resp: reqwest::Response) -> String {
    match read_bounded_bytes(resp, MAX_ERROR_BODY_BYTES, "error response").await {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => String::new(),
    }
}

/// Read the follower's per-request bearer authorization header, if a token file is configured.
fn auth_headers(spec: &ReplicaSpec) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    if let Some(path) = &spec.token_file {
        let tok = read_token_file(path)?;
        let val = HeaderValue::from_str(&format!("Bearer {tok}"))
            .context("replication bearer token contains invalid HTTP header bytes")?;
        map.insert(AUTHORIZATION, val);
    }
    Ok(map)
}

/// Verify an RFC 9530 `Content-Digest: sha-256=:<base64>:` header against a computed SHA-256 digest.
fn verify_content_digest_sha256(headers: &HeaderMap, actual: &[u8; 32]) -> Result<()> {
    let Some(raw) = headers.get("content-digest").and_then(|v| v.to_str().ok()) else {
        bail!("capture piece response missing Content-Digest header");
    };
    let Some(b64) = raw
        .trim()
        .strip_prefix("sha-256=:")
        .and_then(|s| s.strip_suffix(':'))
    else {
        bail!("unsupported Content-Digest format '{raw}'");
    };
    let expected = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .context("invalid base64 in Content-Digest")?;
    if expected.as_slice() != actual.as_slice() {
        bail!("capture piece Content-Digest mismatch");
    }
    Ok(())
}

/// Directory under which `.seed-*` staging directories are created.
fn staging_parent(st: &AppState) -> PathBuf {
    st.data_dir.join("databases")
}

/// Create a fresh `.seed-<ds>-<uuid>` staging directory on the same filesystem as datasets.
fn make_staging_dir(st: &AppState, ds: &str) -> Result<PathBuf> {
    let parent = staging_parent(st);
    std::fs::create_dir_all(&parent)?;
    let dir = parent.join(format!("{SEED_DIR_PREFIX}{ds}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Download a verified consistent capture from the primary into a staging directory.
///
/// Validates the manifest and available disk space BEFORE creating any files on disk,
/// streams pieces directly to disk with bounded verification, and fsyncs all files and
/// directories before returning (spec F10 §7, §13.2; P1-5, P1-10).
pub async fn download_capture_to_dir(
    st: &AppState,
    client: &reqwest::Client,
    spec: &ReplicaSpec,
    local_ds: &str,
) -> Result<(StagingGuard, CaptureManifest)> {
    let pds = spec.primary_dataset(local_ds);
    let create_url =
        build_replication_url(&spec.primary, &["$", "replication", pds, "captures"], &[])?;

    let resp = client
        .post(create_url.clone())
        .headers(auth_headers(spec)?)
        .send()
        .await
        .with_context(|| format!("POST {create_url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = read_bounded_error(resp).await;
        bail!("primary capture creation failed ({status}): {body}");
    }
    let manifest_bytes = read_bounded_bytes(resp, MAX_MANIFEST_BYTES, "capture manifest").await?;
    let manifest: CaptureManifest =
        serde_json::from_slice(&manifest_bytes).context("decoding primary capture manifest")?;

    let can_delete_lease = validate_capture_id(&manifest.id).is_ok();

    let download_res: Result<StagingGuard> = async {
        // Validate manifest BEFORE touching disk (P1-10).
        manifest
            .validate()
            .map_err(|e| anyhow!("invalid capture manifest: {e}"))?;
        let total_bytes = manifest
            .total_bytes()
            .map_err(|e| anyhow!("invalid capture manifest total size: {e}"))?;

        let parent = staging_parent(st);
        std::fs::create_dir_all(&parent)?;
        if let Ok(free) = sparkles::disk::free_bytes(&parent) {
            let reserve = st.store_opts.min_free_disk_bytes.unwrap_or(0);
            let needed = total_bytes.saturating_add(reserve);
            if free < needed {
                bail!(
                    "insufficient free disk space for capture of {total_bytes} bytes ({free} free, need {needed})"
                );
            }
        }

        let staging = StagingGuard::new(make_staging_dir(st, local_ds)?);
        let piece_bytes = manifest.piece_bytes.max(1);
        let mut dirs_to_sync: BTreeSet<PathBuf> = BTreeSet::new();
        dirs_to_sync.insert(staging.path().to_path_buf());

        for entry in &manifest.files {
            validate_capture_rel_path(&entry.path)
                .map_err(|e| anyhow!("unsafe capture path '{}': {e}", entry.path))?;
            let out_path = staging.path().join(&entry.path);
            if let Some(p) = out_path.parent() {
                std::fs::create_dir_all(p)?;
                let mut cur = p;
                while cur.starts_with(staging.path()) {
                    dirs_to_sync.insert(cur.to_path_buf());
                    let Some(next) = cur.parent() else { break };
                    cur = next;
                }
            }
            let num_pieces = if entry.size == 0 {
                1
            } else {
                entry.size.div_ceil(piece_bytes)
            };
            let mut out_file = std::fs::File::create(&out_path)
                .with_context(|| format!("creating staged file {}", out_path.display()))?;
            let mut file_written: u64 = 0;

            for piece_idx in 0..num_pieces {
                let offset = piece_idx
                    .checked_mul(piece_bytes)
                    .ok_or_else(|| anyhow!("capture piece offset overflow for '{}'", entry.path))?;
                let expected_len = if entry.size == 0 {
                    0u64
                } else {
                    entry.size.saturating_sub(offset).min(piece_bytes)
                };

                let mut segs: Vec<&str> = vec![
                    "$",
                    "replication",
                    pds,
                    "captures",
                    &manifest.id,
                    "files",
                ];
                segs.extend(entry.path.split('/'));
                let piece_url = build_replication_url(
                    &spec.primary,
                    &segs,
                    &[("piece", piece_idx.to_string())],
                )?;

                let mut presp = client
                    .get(piece_url.clone())
                    .headers(auth_headers(spec)?)
                    .send()
                    .await
                    .with_context(|| format!("GET {piece_url}"))?;
                if !presp.status().is_success() {
                    let status = presp.status();
                    let body = read_bounded_error(presp).await;
                    bail!("capture piece download failed ({status}): {body}");
                }
                let pheaders = presp.headers().clone();
                if let Some(cl) = presp.content_length()
                    && cl != expected_len
                {
                    bail!(
                        "capture piece {} of '{}' Content-Length {} != expected {}",
                        piece_idx,
                        entry.path,
                        cl,
                        expected_len
                    );
                }

                let mut hasher = Sha256::new();
                let mut piece_written: u64 = 0;
                while let Some(chunk) = presp
                    .chunk()
                    .await
                    .with_context(|| format!("streaming piece {piece_idx} of '{}'", entry.path))?
                {
                    piece_written = piece_written
                        .checked_add(chunk.len() as u64)
                        .ok_or_else(|| anyhow!("piece size overflow"))?;
                    if piece_written > expected_len {
                        bail!(
                            "capture piece {} of '{}' exceeded expected size {}",
                            piece_idx,
                            entry.path,
                            expected_len
                        );
                    }
                    hasher.update(&chunk);
                    out_file.write_all(&chunk)?;
                }
                if piece_written != expected_len {
                    bail!(
                        "capture piece {} of '{}' size mismatch: expected {}, got {}",
                        piece_idx,
                        entry.path,
                        expected_len,
                        piece_written
                    );
                }
                let digest: [u8; 32] = hasher.finalize().into();
                verify_content_digest_sha256(&pheaders, &digest)?;
                st.replication.metrics.with_dataset(&st.metrics, local_ds, |m| {
                    m.bytes_received
                        .fetch_add(piece_written, Ordering::Relaxed);
                });
                file_written = file_written
                    .checked_add(piece_written)
                    .ok_or_else(|| anyhow!("file size overflow"))?;
            }
            if file_written != entry.size {
                bail!(
                    "capture file '{}' size mismatch: expected {}, got {}",
                    entry.path,
                    entry.size,
                    file_written
                );
            }
            out_file.sync_all()?;
        }

        // Bind the downloaded closure before writing replica state or letting
        // writable open perform recovery on the staged store.
        let verify_dir = staging.path().to_path_buf();
        let declaration = manifest.clone();
        blocking_work(move || -> Result<()> {
            declaration.validate_staged(&verify_dir)?;
            sparkles::guard::quality::remove_inherited(&verify_dir)?;
            Ok(())
        }).await.context("capture preflight task failed")??;

        // Write `replication.json` into the staged directory with Role::Replica and cut cursor.
        let role = Role::Replica {
            primary: PrimaryRef {
                url: spec.primary.clone(),
                dataset: pds.to_string(),
            },
        };
        let mut rep_file = ReplicationFile::for_role(&role);
        rep_file.applied_stream_pos = manifest.cut_stream_pos;
        if let Some(h) = &manifest.cut_record_hash
            && let Ok(bytes) = hex_decode_32(h)
        {
            rep_file.note_record_hash(manifest.cut_stream_pos, bytes);
        }
        write_replication_file(staging.path(), &rep_file)
            .map_err(|e| anyhow!("writing staged replication.json: {e}"))?;

        for dir in dirs_to_sync.iter().rev() {
            sync_dir(dir)?;
        }

        // Verify the staged store opens cleanly and matches manifest dataset id, head, quads.
        let verify_dir = staging.path().to_path_buf();
        let expected_id = manifest.dataset.id;
        let expected_seq = manifest.commit.seq;
        let expected_quads = manifest.commit.quads;
        blocking_work(move || -> Result<()> {
            let store = Store::open(&verify_dir, StoreOptions::default())
                .map_err(|e| anyhow!("staged capture failed store verification: {e}"))?;
            if store.dataset_id() != expected_id {
                bail!(
                    "staged capture datasetId {} does not match manifest {}",
                    store.dataset_id(),
                    expected_id
                );
            }
            let head = store.head_commit();
            if head.seq != expected_seq || head.quads != expected_quads {
                bail!(
                    "staged capture head (seq {}, quads {}) does not match manifest (seq {}, quads {})",
                    head.seq,
                    head.quads,
                    expected_seq,
                    expected_quads
                );
            }
            Ok(())
        })
        .await
        .context("capture verification task failed")??;

        // Keep `StagingGuard` ARMED across the best-effort lease DELETE await so task
        // cancellation during DELETE cleans up the completed staging directory (P2-1).
        Ok(staging)
    }
    .await;

    // Best-effort release of primary capture lease while `download_res` holds the armed guard.
    if can_delete_lease
        && let Ok(del_url) = build_replication_url(
            &spec.primary,
            &["$", "replication", pds, "captures", &manifest.id],
            &[],
        )
        && let Ok(hdrs) = auth_headers(spec)
    {
        let _ = client.delete(del_url).headers(hdrs).send().await;
    }

    let staging = download_res?;
    Ok((staging, manifest))
}

/// Publish a staged directory as a brand-new persistent dataset in `AppState`.
fn publish_staged_new(st: &Arc<AppState>, ds: &str, staged: &Path) -> Result<Arc<Dataset>> {
    let reservation = st
        .reserve(ds, "replication-bootstrap")
        .map_err(|e| anyhow!("cannot reserve dataset /{ds}: {e}"))?;
    let published = st
        .catalog
        .publish_restored(reservation, staged)
        .map_err(|e| anyhow!("publishing bootstrapped replica /{ds}: {e}"))?;
    Ok(st.cache_published(ds, DbType::Persistent, published))
}

/// Replace an existing dataset in place with a staged directory, keeping `.replaced-<ds>-<time>`.
pub fn replace_staged_in_place(
    st: &Arc<AppState>,
    ds: &str,
    staged: &Path,
    task: &str,
    keep: bool,
) -> Result<Arc<Dataset>> {
    #[cfg(feature = "backup")]
    {
        crate::backup::swap::replace_in_place(st, ds, staged, task, keep)
            .map_err(|e| anyhow!("replacing /{ds}: {e}"))
    }
    #[cfg(not(feature = "backup"))]
    {
        let r = st
            .reserve_restore(ds, task)
            .map_err(|e| anyhow!("reserving restore for /{ds}: {e}"))?;
        let mut swapping = st.begin_swap(ds);
        let res =
            st.catalog
                .replace_restored_reserved_observed(r, staged, task, keep, |id, store| {
                    swapping.observe_close(ds, id, store)
                });
        drop(swapping);
        let _ = res.map_err(|e| anyhow!("replacing /{ds}: {e}"))?;
        st.get(ds)
            .ok_or_else(|| anyhow!("dataset /{ds} missing after replace"))
    }
}

/// Bootstrap a new replica from an F05 backup repository (with `Identity::Keep`) if configured,
/// falling back to primary capture when `BootstrapSource::Primary` or backup validation fails.
async fn bootstrap_dataset(
    st: &Arc<AppState>,
    client: &reqwest::Client,
    spec: &ReplicaSpec,
    local_ds: &str,
    fh: &Arc<FollowerHandle>,
) -> Result<(Arc<Dataset>, u64)> {
    #[cfg(feature = "backup")]
    if let BootstrapSource::Backup { repository, backup } = &spec.bootstrap {
        match bootstrap_from_f05_backup(st, client, spec, local_ds, repository, backup, fh).await {
            Ok(res) => return Ok(res),
            Err(e) => {
                tracing::warn!(
                    target: "sparkles::replication",
                    dataset = %local_ds,
                    repository = %repository,
                    backup = %backup,
                    error = %e,
                    "F05 backup bootstrap failed; falling back to primary capture"
                );
            }
        }
    }

    let (staging, manifest) = download_capture_to_dir(st, client, spec, local_ds).await?;
    let work_permit = fh.work_lock.clone().lock_owned().await;
    let fh_b = Arc::clone(fh);
    let st_clone = Arc::clone(st);
    let ds_name = local_ds.to_string();
    let ds = blocking_work(move || -> Result<Arc<Dataset>> {
        let _permit = work_permit;
        if *fh_b.stopped.lock() {
            bail!("follower stopped before bootstrap publication");
        }
        #[cfg(any(test, feature = "failpoints"))]
        fh_b.run_blocking_hook("bootstrap-publish");
        let published = publish_staged_new(&st_clone, &ds_name, staging.path())?;
        let _ = staging.disarm();
        Ok(published)
    })
    .await
    .context("bootstrap publish task failed")??;
    Ok((ds, manifest.commit.seq))
}

#[cfg(feature = "backup")]
async fn bootstrap_from_f05_backup(
    st: &Arc<AppState>,
    client: &reqwest::Client,
    spec: &ReplicaSpec,
    local_ds: &str,
    repository: &str,
    backup_sel: &str,
    fh: &Arc<FollowerHandle>,
) -> Result<(Arc<Dataset>, u64)> {
    let pds = spec.primary_dataset(local_ds);
    let status_url = build_replication_url(&spec.primary, &["$", "replication", pds], &[])?;
    let resp = client
        .get(status_url.clone())
        .headers(auth_headers(spec)?)
        .send()
        .await
        .with_context(|| format!("GET {status_url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        bail!("primary status request failed ({status}) before F05 backup bootstrap");
    }
    let status_bytes = read_bounded_bytes(resp, MAX_MANIFEST_BYTES, "primary status").await?;
    let status_json: serde_json::Value =
        serde_json::from_slice(&status_bytes).context("decoding primary status JSON")?;

    let primary_id = status_json
        .get("datasetId")
        .and_then(|s| s.as_str())
        .ok_or_else(|| anyhow!("primary status missing datasetId"))
        .and_then(|s| uuid::Uuid::parse_str(s).context("invalid primary datasetId"))?;
    let primary_lineage: Vec<LineageEntry> = status_json
        .get("lineage")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .context("invalid primary lineage")?
        .unwrap_or_default();
    let primary_head = status_json
        .get("head")
        .and_then(|h| h.get("seq"))
        .and_then(|v| v.as_u64())
        .ok_or_else(|| anyhow!("primary status missing head.seq"))?;

    let b = st
        .backup
        .as_ref()
        .ok_or_else(|| anyhow!("backup subsystem not enabled"))?
        .clone();
    let repo = b
        .open_repo(repository)
        .await
        .map_err(|e| anyhow!("opening backup repository '{repository}': {e}"))?;

    repo.check_replica_bootstrap().await.with_context(|| {
        format!("checking conditional creates in backup repository '{repository}'")
    })?;

    // Verify backup identity, lineage, and head <= primary_head BEFORE downloading (P2-5).
    let (backup_name, expected_id, expected_seq, lineage_match) = if backup_sel == "latest" {
        let listed = repo
            .list(&sparkles_backup::ListFilter::default())
            .await
            .map_err(|e| anyhow!("listing backups in '{repository}': {e}"))?;
        listed
            .into_iter()
            .filter_map(|m| {
                if m.commit.seq > primary_head {
                    return None;
                }
                let check = check_lineage(primary_id, &primary_lineage, m.dataset.id, m.commit.seq);
                if matches!(check, LineageCheck::Current | LineageCheck::AncestorCovered(_)) {
                    Some((m, check))
                } else {
                    None
                }
            })
            .max_by_key(|(m, _)| (m.commit.seq, m.created.clone()))
            .map(|(m, check)| (m.name, m.dataset.id, m.commit.seq, check))
            .ok_or_else(|| {
                anyhow!(
                    "no backup in '{repository}' matches primary {primary_id} lineage at or before commit {primary_head}"
                )
            })?
    } else {
        let m = repo
            .manifest(backup_sel)
            .await
            .map_err(|e| anyhow!("reading backup manifest '{backup_sel}': {e}"))?;
        if m.commit.seq > primary_head {
            bail!(
                "backup '{backup_sel}' commit {} is ahead of primary head {primary_head}",
                m.commit.seq
            );
        }
        let check = check_lineage(primary_id, &primary_lineage, m.dataset.id, m.commit.seq);
        if !matches!(
            check,
            LineageCheck::Current | LineageCheck::AncestorCovered(_)
        ) {
            bail!(
                "backup '{backup_sel}' dataset {} at commit {} does not match primary {primary_id} lineage",
                m.dataset.id,
                m.commit.seq
            );
        }
        (backup_sel.to_string(), m.dataset.id, m.commit.seq, check)
    };

    let staging = StagingGuard::new(make_staging_dir(st, local_ds)?);
    let work_permit = fh.work_lock.clone().lock_owned().await;
    let fh_b = Arc::clone(fh);
    let st_clone = Arc::clone(st);
    let local_name = local_ds.to_string();
    let pds_owned = pds.to_string();
    let primary_url = spec.primary.clone();
    let lineage_clone = primary_lineage.clone();
    let needs_lineage_adopt = matches!(lineage_match, LineageCheck::AncestorCovered(_));

    let ds = blocking_work(move || -> Result<Arc<Dataset>> {
        let _permit = work_permit;
        if *fh_b.stopped.lock() {
            bail!("follower stopped before F05 backup bootstrap");
        }
        #[cfg(any(test, feature = "failpoints"))]
        fh_b.run_blocking_hook("backup-bootstrap-publish");
        let staging_path = staging.path().to_path_buf();
        let req = sparkles_backup::RestoreRequest {
            target: Some(local_name.clone()),
            identity: sparkles_backup::Identity::Keep,
            ..Default::default()
        };
        let ctl = sparkles::task::Control::default();
        st_clone
            .catalog
            .download_restore(
                &repo,
                &backup_name,
                &local_name,
                &req,
                &staging_path,
                st_clone.store_opts.clone(),
                &ctl,
            )
            .map_err(|e| anyhow!("restoring F05 backup '{backup_name}': {e}"))?;
        // the record of the node that made the backup
        sparkles::guard::quality::remove_inherited(&staging_path)?;

        let role = Role::Replica {
            primary: PrimaryRef {
                url: primary_url,
                dataset: pds_owned,
            },
        };
        // Open the staged store to verify restored identity/head, adopt promoted lineage
        // when the backup came from an ancestor, and anchor its canonical recordHash.
        let cut_hash = {
            let staged_store = Store::open(&staging_path, StoreOptions::default())
                .map_err(|e| anyhow!("opening restored F05 backup for verification: {e}"))?;
            if staged_store.dataset_id() != expected_id {
                bail!(
                    "restored backup datasetId {} does not match manifest {}",
                    staged_store.dataset_id(),
                    expected_id
                );
            }
            let head = staged_store.head_commit();
            if head.seq != expected_seq {
                bail!(
                    "restored backup head {} does not match manifest {}",
                    head.seq,
                    expected_seq
                );
            }
            staged_store
                .set_role(role.clone())
                .map_err(|e| anyhow!("setting replica role on restored backup: {e}"))?;
            if needs_lineage_adopt {
                staged_store
                    .adopt_lineage(primary_id, &lineage_clone)
                    .map_err(|e| anyhow!("adopting primary lineage on restored backup: {e}"))?;
            }
            if head.seq == 0 {
                None
            } else {
                let h = resolve_canonical_hash(&staged_store, head.seq).map_err(|e| {
                    anyhow!(
                        "restored backup lacks continuous history to anchor recordHash at commit {}: {e}",
                        head.seq
                    )
                })?;
                Some(h)
            }
        };

        let mut rep_file = ReplicationFile::for_role(&role);
        rep_file.applied_stream_pos = expected_seq;
        if let Some(h) = cut_hash {
            rep_file.note_record_hash(expected_seq, h);
        }
        write_replication_file(&staging_path, &rep_file)
            .map_err(|e| anyhow!("writing replication.json after backup restore: {e}"))?;
        sync_dir(&staging_path)?;

        let published = publish_staged_new(&st_clone, &local_name, &staging_path)?;
        let _ = staging.disarm();
        Ok(published)
    })
    .await
    .context("backup bootstrap task failed")??;

    Ok((ds, primary_head))
}

/// Apply followed settings received from `GET /$/replication/{ds}/settings` atomically,
/// validating the allowlist, SHA-256 tag, and typed settings files BEFORE touching live
/// prefixes or live files, clearing the persisted `settingsTag` before mutation so an
/// interrupted install is always self-healing, and recording `settingsTag` only after live
/// reload succeeds (spec F10 §2.9, §4.6, R14a; P1-5, P1-9).
pub fn apply_followed_settings(
    dataset: &Arc<Dataset>,
    payload: &FollowedSettingsPayload,
    expected_tag: Option<&str>,
) -> Result<()> {
    if !dataset.store.role().is_replica() {
        bail!(
            "refusing to apply followed settings: dataset role is '{}', expected 'replica'",
            dataset.store.role().as_str()
        );
    }
    if let Some(exp) = expected_tag
        && payload.tag != exp
    {
        bail!(
            "followed settings tag mismatch: stream advertised '{}', endpoint returned '{}'",
            exp,
            payload.tag
        );
    }

    // Validate all paths against the explicit allowlist and decode upfront before writing.
    let mut decoded_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (rel, b64) in &payload.files {
        validate_capture_rel_path(rel).map_err(|e| anyhow!("unsafe settings path '{rel}': {e}"))?;
        if !is_allowed_followed_settings_path(rel) {
            bail!("settings path '{rel}' is not in the followed-settings allowlist");
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .with_context(|| format!("decoding settings file '{rel}'"))?;
        decoded_files.insert(rel.clone(), bytes);
    }

    // Verify self-consistent SHA-256 tag over prefixes, removedPrefixes, and files.
    let computed_tag =
        compute_followed_settings_tag(&payload.prefixes, &payload.removed_prefixes, &decoded_files);
    if computed_tag != payload.tag {
        bail!(
            "followed settings integrity mismatch: computed tag '{computed_tag}', payload claimed '{}'",
            payload.tag
        );
    }

    // Stage and validate EVERY typed settings file in a temporary directory BEFORE touching
    // live prefixes or live files so malformed settings never leave partial state (P1-5).
    {
        let stage_dir = tempfile::tempdir().context("creating settings validation staging dir")?;
        for (rel, bytes) in &decoded_files {
            let target = stage_dir.path().join(rel);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&target, bytes)
                .with_context(|| format!("staging settings file '{rel}' for validation"))?;
        }
        dataset
            .dataset
            .validate_followed_settings_dir(stage_dir.path())
            .map_err(|e| anyhow!("validating followed settings bundle: {e}"))?;
    }

    // Clear persisted `settingsTag` BEFORE mutating live prefixes or files so any mid-install
    // error or crash never leaves a valid old tag masking partially replaced files (P1-5).
    dataset
        .store
        .set_replication_settings_tag(None)
        .map_err(|e| anyhow!("clearing settings tag before install: {e}"))?;

    dataset
        .store
        .apply_replicated_prefixes_with_removed(
            payload.prefixes.clone(),
            payload.removed_prefixes.clone(),
        )
        .map_err(|e| anyhow!("applying replicated prefixes: {e}"))?;

    if let Some(root) = dataset.store.root() {
        let mut dirs_to_sync: BTreeSet<PathBuf> = BTreeSet::new();
        dirs_to_sync.insert(root.to_path_buf());

        for (rel, bytes) in &decoded_files {
            let target = root.join(rel);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
                dirs_to_sync.insert(parent.to_path_buf());
            }
            write_atomic(&target, bytes)
                .with_context(|| format!("writing followed settings file '{rel}'"))?;
        }

        // Remove known followed settings files absent from the primary payload.
        for &known in FOLLOWED_SETTINGS_FILES {
            if !decoded_files.contains_key(known) {
                let p = root.join(known);
                match std::fs::remove_file(&p) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(anyhow!(
                            "removing stale followed settings file '{known}': {e}"
                        ));
                    }
                }
            }
        }

        // Remove stale files under `validation/` absent from the payload.
        let val_dir = root.join("validation");
        match std::fs::read_dir(&val_dir) {
            Ok(rd) => {
                dirs_to_sync.insert(val_dir.clone());
                for entry in rd {
                    let entry = entry?;
                    let ft = entry.file_type()?;
                    if !ft.is_file() {
                        continue;
                    }
                    let fname = entry.file_name().to_string_lossy().into_owned();
                    let rel = format!("validation/{fname}");
                    if !decoded_files.contains_key(&rel) {
                        match std::fs::remove_file(entry.path()) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                            Err(e) => {
                                return Err(anyhow!(
                                    "removing stale validation settings file '{rel}': {e}"
                                ));
                            }
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(anyhow!("reading validation settings dir: {e}")),
        }

        for dir in dirs_to_sync.iter().rev() {
            sync_dir(dir)?;
        }
    }

    // Reload live in-memory dataset settings (stored queries, RDFS, reasoning, validation);
    // any reload or validator install error aborts BEFORE recording `settingsTag` (P1-5).
    dataset
        .dataset
        .reload_followed_settings()
        .map_err(|e| anyhow!("reloading live followed settings: {e}"))?;

    // Persist `settingsTag` only after disk files and live state succeeded.
    dataset
        .store
        .set_replication_settings_tag(Some(payload.tag.clone()))
        .map_err(|e| anyhow!("recording settings tag: {e}"))?;
    Ok(())
}

/// Fetch and apply followed settings from the primary when the tag changed.
async fn sync_settings_if_changed(
    client: &reqwest::Client,
    spec: &ReplicaSpec,
    local_ds: &str,
    dataset: &Arc<Dataset>,
    remote_tag: &str,
    fh: &Arc<FollowerHandle>,
) -> Result<()> {
    if dataset.store.replication_file().settings_tag.as_deref() == Some(remote_tag) {
        return Ok(());
    }
    let pds = spec.primary_dataset(local_ds);
    let url = build_replication_url(&spec.primary, &["$", "replication", pds, "settings"], &[])?;
    let resp = client
        .get(url.clone())
        .headers(auth_headers(spec)?)
        .send()
        .await
        .with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        bail!("settings fetch failed ({status})");
    }
    let payload_bytes =
        read_bounded_bytes(resp, MAX_SETTINGS_BYTES, "followed settings payload").await?;
    let payload: FollowedSettingsPayload =
        serde_json::from_slice(&payload_bytes).context("decoding followed settings payload")?;
    let work_permit = fh.work_lock.clone().lock_owned().await;
    let fh_b = Arc::clone(fh);
    let ds_clone = Arc::clone(dataset);
    let expected = remote_tag.to_string();
    blocking_work(move || -> Result<()> {
        let _permit = work_permit;
        if *fh_b.stopped.lock() {
            bail!("follower stopped before applying followed settings");
        }
        if *fh_b.paused.lock() {
            return Ok(());
        }
        #[cfg(any(test, feature = "failpoints"))]
        fh_b.run_blocking_hook("apply-settings");
        apply_followed_settings(&ds_clone, &payload, Some(&expected))
    })
    .await
    .context("apply settings task failed")??;
    Ok(())
}

/// Fetch and apply the current followed settings unconditionally (used after reseed/bootstrap).
async fn fetch_and_apply_settings(
    client: &reqwest::Client,
    spec: &ReplicaSpec,
    local_ds: &str,
    dataset: &Arc<Dataset>,
    fh: Option<&Arc<FollowerHandle>>,
) -> Result<()> {
    let pds = spec.primary_dataset(local_ds);
    let url = build_replication_url(&spec.primary, &["$", "replication", pds, "settings"], &[])?;
    let resp = client
        .get(url.clone())
        .headers(auth_headers(spec)?)
        .send()
        .await
        .with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        bail!("settings fetch failed ({status})");
    }
    let payload_bytes =
        read_bounded_bytes(resp, MAX_SETTINGS_BYTES, "followed settings payload").await?;
    let payload: FollowedSettingsPayload =
        serde_json::from_slice(&payload_bytes).context("decoding followed settings payload")?;
    let work_permit = match fh {
        Some(h) => Some(h.work_lock.clone().lock_owned().await),
        None => None,
    };
    let fh_b = fh.cloned();
    let ds_clone = Arc::clone(dataset);
    blocking_work(move || -> Result<()> {
        let _permit = work_permit;
        if let Some(h) = &fh_b {
            if *h.stopped.lock() {
                bail!("follower stopped before applying followed settings");
            }
            if *h.paused.lock() {
                return Ok(());
            }
            #[cfg(any(test, feature = "failpoints"))]
            h.run_blocking_hook("apply-settings");
        }
        apply_followed_settings(&ds_clone, &payload, None)
    })
    .await
    .context("apply settings task failed")??;
    Ok(())
}

/// Copy the followed settings, when `tag` differs from the replica's or always without
/// one, and report the outcome in the follower's status. A failure stays there until a
/// later copy succeeds. Returns whether the copy succeeded.
async fn sync_settings(
    client: &reqwest::Client,
    spec: &ReplicaSpec,
    local_ds: &str,
    dataset: &Arc<Dataset>,
    tag: Option<&str>,
    fh: &Arc<FollowerHandle>,
) -> bool {
    let r = match tag {
        Some(tag) => sync_settings_if_changed(client, spec, local_ds, dataset, tag, fh).await,
        None => fetch_and_apply_settings(client, spec, local_ds, dataset, Some(fh)).await,
    };
    // a paused or stopped follower applies nothing, which is neither outcome
    let halted = *fh.stopped.lock() || *fh.paused.lock();
    match r {
        Ok(()) => {
            if !halted {
                fh.settings_synced();
            }
            true
        }
        Err(e) => {
            if !halted {
                fh.fail(
                    ReplicationFailure::SettingsSync,
                    format_args!("settings sync failed: {e:#}"),
                );
            }
            false
        }
    }
}

/// Online catch-up via a fresh primary capture and `Store::adopt_generation_with_cut`.
async fn catch_up_via_capture(
    st: &Arc<AppState>,
    client: &reqwest::Client,
    spec: &ReplicaSpec,
    local_ds: &str,
    dataset: &Arc<Dataset>,
    fh: &Arc<FollowerHandle>,
) -> Result<u64> {
    let (staging, manifest) = download_capture_to_dir(st, client, spec, local_ds).await?;
    let cut_hash = manifest
        .cut_record_hash
        .as_deref()
        .and_then(|h| hex_decode_32(h).ok());
    let cut_pos = Some(manifest.cut_stream_pos);
    let work_permit = fh.work_lock.clone().lock_owned().await;
    let fh_b = Arc::clone(fh);
    let ds_handle = Arc::clone(dataset);
    let head = blocking_work(move || -> Result<sparkles::commit::CommitInfo> {
        let _permit = work_permit;
        if *fh_b.stopped.lock() || *fh_b.paused.lock() {
            bail!("follower stopped or paused before generation adoption");
        }
        #[cfg(any(test, feature = "failpoints"))]
        fh_b.run_blocking_hook("adopt-generation");
        let adopted = ds_handle
            .store
            .adopt_generation_with_cut(staging.path(), cut_pos, cut_hash)
            .map_err(|e| anyhow!("adopt_generation failed: {e}"))?;
        drop(staging);
        Ok(adopted)
    })
    .await
    .context("adopt_generation task failed")??;
    Ok(head.seq)
}

/// Perform an operator-requested reseed: download and verify a fresh capture BEFORE stopping
/// the existing follower, swap the dataset in place with `keep = true` (leaving
/// `.replaced-<ds>-<time>`), clear `Diverged`, preserve any acknowledged pause across both
/// success and failure, and always keep a live follower registered even if the swap fails
/// (spec F10 §2.7; P1-1, P2-1, P2-6).
pub async fn reseed_dataset(
    st: &Arc<AppState>,
    local_ds: &str,
    fh: &Arc<FollowerHandle>,
) -> Result<u64> {
    let spec = fh.spec.read().clone();
    let client = build_client(&spec, Some(&st.outbound))?;

    // Download and verify the capture BEFORE stopping the active follower (P2-6).
    let (staging, manifest) = download_capture_to_dir(st, &client, &spec, local_ds).await?;

    // Stop and drain the active follower so it releases `Arc<Dataset>` before swapping.
    stop_follower_and_drain(st, local_ds).await;
    // Sample the drained handle's final pause/state/divergence under `stopped` so concurrent
    // `pause`/`resume` operations have a single linearized order with reseed cutover.
    let (was_paused, prev_state, prev_diverged) = {
        let mut stopped = fh.stopped.lock();
        *stopped = true;
        (
            *fh.paused.lock(),
            fh.state.read().clone(),
            fh.diverged_reason(),
        )
    };

    let st_clone = Arc::clone(st);
    let ds_name = local_ds.to_string();
    // Move `staging` INTO `spawn_blocking` so it lives for the entire swap duration (P1-1).
    let swap_res = blocking_work(move || {
        let res = if matches!(st_clone.lookup(&ds_name), Lookup::Missing) {
            publish_staged_new(&st_clone, &ds_name, staging.path())
        } else {
            replace_staged_in_place(
                &st_clone,
                &ds_name,
                staging.path(),
                "replication-reseed",
                true,
            )
        };
        drop(staging);
        res
    })
    .await
    .context("reseed replace task failed")
    .and_then(|r| r);

    let ds = match swap_res {
        Ok(ds) => ds,
        Err(e) => {
            // Restore follower so a failed reseed never leaves the replica permanently dead,
            // installing the intended state, sticky divergence, and pause flag before spawning
            // its worker. If `resume` cleared `paused` before drain while the worker left a
            // stale `Paused` status, normalize the restored state to `CatchingUp` so the resume
            // is preserved.
            let restored_state = if let Some(reason) = prev_diverged {
                FollowerState::Diverged(reason)
            } else if was_paused {
                FollowerState::Paused
            } else if matches!(prev_state, FollowerState::Paused) {
                FollowerState::CatchingUp
            } else {
                prev_state
            };
            spawn_or_replace_with_state(
                Arc::clone(st),
                local_ds.to_string(),
                spec,
                restored_state,
                was_paused,
                None,
            );
            return Err(e);
        }
    };

    // Sync followed settings immediately after reseed.
    if let Err(e) = fetch_and_apply_settings(&client, &spec, local_ds, &ds, None).await {
        tracing::warn!(
            target: "sparkles::replication",
            dataset = %local_ds,
            error = %e,
            "failed to sync followed settings immediately after reseed"
        );
    }

    st.replication
        .metrics
        .with_dataset_for_opening(st, local_ds, ds.open_id, |m| {
            m.reseeds.fetch_add(1, Ordering::Relaxed);
        });
    let head_seq = ds.store.head_commit().seq;
    // Respawn the follower cleanly against the newly swapped dataset with its intended
    // state, pause flag, and initial contact installed before the worker starts.
    let next_state = if was_paused {
        FollowerState::Paused
    } else {
        FollowerState::Following
    };
    spawn_or_replace_with_state(
        Arc::clone(st),
        local_ds.to_string(),
        spec,
        next_state,
        was_paused,
        Some((ds.store.dataset_id(), head_seq, manifest.commit.seq)),
    );
    Ok(head_seq)
}

tokio::task_local! {
    static FOLLOWER: Arc<crate::lifecycle::Permit>;
}

// Aborting an async task does not stop its spawn_blocking jobs. Share its
// lifecycle permit until the last store mutation has actually returned.
fn blocking_work<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    let permit = FOLLOWER.try_with(Arc::clone).ok();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f()
    })
}

// A synchronous embedded shutdown may run on the only executor thread.
// Give drain a way to drop a parked future without waiting for another poll.
// The task owns the slot. The handle only holds a weak reference to it.
pub(super) type RunSlot = parking_lot::Mutex<Option<Run>>;

pub(super) struct Run {
    future: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
    // Drop the future (and its stores) before retiring the worker.
    _permit: Arc<crate::lifecycle::Permit>,
}

fn cancel(handle: &FollowerHandle) {
    *handle.stopped.lock() = true;
    handle.wake.notify_one();
    if let Some(jh) = handle.task_handle.lock().take() {
        jh.abort();
    }
    if let Some(slot) = handle.running.lock().upgrade()
        && let Some(mut parked) = slot.try_lock()
    {
        parked.take();
    }
}

pub(crate) fn stop_all(st: &AppState) {
    let handles = std::mem::take(&mut *st.replication.followers.write());
    for handle in handles.into_values() {
        cancel(&handle);
    }
}

/// Spawn (or replace) the background follower task for dataset `ds`.
pub fn spawn_or_replace(st: Arc<AppState>, ds: String, spec: ReplicaSpec) -> Arc<FollowerHandle> {
    let initial_state = match st.lookup(&ds) {
        Lookup::Open(_) => FollowerState::CatchingUp,
        _ => FollowerState::Bootstrapping,
    };
    spawn_or_replace_with_state(st, ds, spec, initial_state, false, None)
}

pub(crate) fn spawn_or_replace_with_state(
    st: Arc<AppState>,
    ds: String,
    spec: ReplicaSpec,
    initial_state: FollowerState,
    paused: bool,
    initial_contact: Option<(uuid::Uuid, u64, u64)>,
) -> Arc<FollowerHandle> {
    let handle = FollowerHandle::new(ds.clone(), spec, initial_state);
    // Drain closes admission before taking this same map. A follower is
    // either fully registered for cancellation or never starts.
    let mut followers = st.replication.followers.write();
    let Some(permit) = st
        .workers
        .enter()
        .filter(|_| st.phase() != crate::obs::Phase::Draining)
    else {
        *handle.stopped.lock() = true;
        return handle;
    };
    if let Some(prev) = followers.remove(&ds) {
        cancel(&prev);
    }
    if crate::state::valid_name(&ds) {
        let _ = st.metrics.dataset_label(Some(&ds));
    }
    *handle.paused.lock() = paused;
    if let Some((dataset_id, applied, primary_head)) = initial_contact {
        handle.note_contact(dataset_id, applied, primary_head);
    }
    followers.insert(ds.clone(), handle.clone());
    let permit = Arc::new(permit);
    let run = Run {
        future: Box::pin(
            FOLLOWER.scope(permit.clone(), run_follower(st.clone(), ds, handle.clone())),
        ),
        _permit: permit,
    };
    let slot = Arc::new(parking_lot::Mutex::new(Some(run)));
    *handle.running.lock() = Arc::downgrade(&slot);
    let jh = tokio::spawn(std::future::poll_fn(move |cx| {
        let mut slot = slot.lock();
        let Some(run) = slot.as_mut() else {
            return std::task::Poll::Ready(());
        };
        let result = run.future.as_mut().poll(cx);
        if result.is_ready() {
            slot.take();
        }
        result
    }));
    *handle.task_handle.lock() = Some(jh);
    handle
}

/// Stop and remove a follower task cleanly without waiting (for synchronous callers).
pub fn stop_follower(st: &AppState, ds: &str) {
    let previous = st.replication.followers.write().remove(ds);
    if let Some(prev) = previous {
        cancel(&prev);
    }
}

/// Stop and remove a follower task AND wait for both its async task and any in-flight
/// blocking store mutation (`work_lock`) to drain before returning (P1-8).
pub async fn stop_follower_and_drain(st: &AppState, ds: &str) {
    let prev = st.replication.followers.write().remove(ds);
    if let Some(prev) = prev {
        *prev.stopped.lock() = true;
        prev.wake.notify_one();
        let jh = prev.task_handle.lock().take();
        if let Some(jh) = jh {
            jh.abort();
            let _ = jh.await;
        }
        let _drain = prev.work_lock.lock().await;
    }
}

async fn sleep_or_wake(wake: &Notify, dur: Duration) {
    tokio::select! {
        () = tokio::time::sleep(dur) => {}
        () = wake.notified() => {}
    }
}

/// Latch sticky divergence on `fh` immediately inside a `spawn_blocking` task before its
/// `work_lock` permit drops, so a concurrent `pause` or `reseed` drain cannot observe a
/// quiesced handle before divergence is recorded.
fn latch_if_diverged<T>(
    fh: &FollowerHandle,
    res: std::result::Result<T, CoreError>,
) -> std::result::Result<T, CoreError> {
    if let Err(CoreError::Diverged(ref msg)) = res {
        fh.fail(ReplicationFailure::Diverged, msg);
        fh.set_state(FollowerState::Diverged(msg.clone()));
    }
    res
}

/// Main follower loop for one dataset.
async fn run_follower(st: Arc<AppState>, ds: String, fh: Arc<FollowerHandle>) {
    let mut backoff = Duration::from_secs(1);

    loop {
        if *fh.stopped.lock() {
            return;
        }
        if let Some(reason) = fh.diverged_reason() {
            // Stay diverged until operator reseeds or stops the follower, even if paused.
            if !fh.state.read().is_diverged() {
                fh.set_state(FollowerState::Diverged(reason));
            }
            fh.wake.notified().await;
            continue;
        }
        let is_paused = {
            let paused = fh.paused.lock();
            if *paused {
                fh.set_state(FollowerState::Paused);
                true
            } else {
                false
            }
        };
        if is_paused {
            // Probe primary status while paused without applying commits so `primaryHead`,
            // `lagCommits`, `lagMs`, and Prometheus lag gauges stay accurate during a pause (R16).
            if let Lookup::Open(d) = st.lookup(&ds)
                && d.store.role().is_replica()
            {
                let spec = fh.spec.read().clone();
                if let Ok(client) = build_client(&spec, Some(&st.outbound)) {
                    let local_head = d.store.head_commit().seq;
                    let local_id = d.store.dataset_id();
                    let pds = spec.primary_dataset(&ds);
                    if let Ok(status_url) =
                        build_replication_url(&spec.primary, &["$", "replication", pds], &[])
                        && let Ok(hdrs) = auth_headers(&spec)
                    {
                        let mut wake_fut = std::pin::pin!(fh.wake.notified());
                        if wake_fut.as_mut().enable() {
                            wake_fut.set(fh.wake.notified());
                            wake_fut.as_mut().enable();
                        }
                        if *fh.stopped.lock() || !*fh.paused.lock() {
                            continue;
                        }
                        let probe_fut = async {
                            let resp = client.get(status_url).headers(hdrs).send().await.ok()?;
                            if !resp.status().is_success() {
                                return None;
                            }
                            let bytes =
                                read_bounded_bytes(resp, MAX_MANIFEST_BYTES, "primary status")
                                    .await
                                    .ok()?;
                            let body: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
                            let remote_id = body
                                .get("datasetId")
                                .and_then(|s| s.as_str())
                                .and_then(|s| uuid::Uuid::parse_str(s).ok())?;
                            let remote_lineage: Vec<LineageEntry> = body
                                .get("lineage")
                                .cloned()
                                .and_then(|v| serde_json::from_value(v).ok())
                                .unwrap_or_default();
                            if check_lineage(remote_id, &remote_lineage, local_id, local_head)
                                != LineageCheck::Current
                            {
                                return None;
                            }
                            let remote_head = body
                                .get("head")
                                .and_then(|h| h.get("seq"))
                                .and_then(|v| v.as_u64())?;
                            (remote_head >= local_head).then_some(remote_head)
                        };
                        let probed = tokio::select! {
                            biased;
                            () = &mut wake_fut => None,
                            res = probe_fut => res,
                        };
                        if let Some(remote_head) = probed
                            && *fh.paused.lock()
                            && !*fh.stopped.lock()
                        {
                            fh.note_paused_observation(local_id, local_head, remote_head);
                        }
                    }
                }
            }
            sleep_or_wake(&fh.wake, Duration::from_millis(250)).await;
            continue;
        }
        let spec = fh.spec.read().clone();
        let client = match build_client(&spec, Some(&st.outbound)) {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("{e:#}");
                fh.fail(ReplicationFailure::ReplicaConfiguration, &msg);
                fh.set_state(FollowerState::Disconnected);
                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                    m.errors_other.fetch_add(1, Ordering::Relaxed);
                });
                sleep_or_wake(&fh.wake, backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };

        // Ensure dataset exists locally; bootstrap if absent. Never overwrite Primary/Demoted
        // roles from inside the background follower loop (P1-8).
        let dataset = match st.lookup(&ds) {
            Lookup::Open(d) => match d.store.role() {
                Role::Replica { primary } => {
                    let desired = PrimaryRef {
                        url: spec.primary.clone(),
                        dataset: spec.primary_dataset(&ds).to_string(),
                    };
                    if primary != desired {
                        let work_permit = fh.work_lock.clone().lock_owned().await;
                        let fh_b = Arc::clone(&fh);
                        let d_c = Arc::clone(&d);
                        let res = blocking_work(move || {
                            let _permit = work_permit;
                            if *fh_b.stopped.lock() || !d_c.store.role().is_replica() {
                                return Ok(());
                            }
                            d_c.store.set_primary_ref(desired)
                        })
                        .await;
                        if let Ok(Err(e)) = res {
                            tracing::error!(
                                target: "sparkles::replication",
                                dataset = %ds,
                                error = %e,
                                "failed to persist updated primary ref"
                            );
                        }
                    }
                    d
                }
                Role::Primary | Role::Demoted => {
                    tracing::info!(
                        target: "sparkles::replication",
                        dataset = %ds,
                        role = %d.store.role().as_str(),
                        "dataset is no longer a replica; stopping follower loop"
                    );
                    return;
                }
            },
            Lookup::Missing => {
                fh.set_state(FollowerState::Bootstrapping);
                match bootstrap_dataset(&st, &client, &spec, &ds, &fh).await {
                    Ok((d, primary_head)) => {
                        backoff = Duration::from_secs(1);
                        fh.recovered();
                        let h = d.store.head_commit().seq;
                        if fh.record_contact_and_state(d.store.dataset_id(), h, primary_head.max(h))
                        {
                            // a failure is retried on the next poll
                            sync_settings(&client, &spec, &ds, &d, None, &fh).await;
                        }
                        // Re-enter the loop so pause/stop flags and any updated `fh.spec`
                        // are re-checked before issuing the first commits poll.
                        continue;
                    }
                    Err(e) => {
                        let msg = format!("bootstrap failed: {e:#}");
                        fh.fail(ReplicationFailure::Bootstrap, &msg);
                        st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                            m.errors_network.fetch_add(1, Ordering::Relaxed);
                        });
                        sleep_or_wake(&fh.wake, backoff).await;
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                        continue;
                    }
                }
            }
            Lookup::Unavailable(_) => {
                sleep_or_wake(&fh.wake, Duration::from_secs(1)).await;
                continue;
            }
        };

        let local_head = dataset.store.head_commit().seq;
        let local_id = dataset.store.dataset_id();
        let rep_file = dataset.store.replication_file();
        let pds = spec.primary_dataset(&ds);
        let bulk_changes = spec.bulk == BulkMode::Stream;
        let url = match build_replication_url(
            &spec.primary,
            &["$", "replication", pds, "commits"],
            &[
                ("after", local_head.to_string()),
                ("wait", spec.wait_seconds.to_string()),
                ("bulkChanges", bulk_changes.to_string()),
                ("follower", spec.name.clone()),
            ],
        ) {
            Ok(u) => u,
            Err(e) => {
                fh.fail(
                    ReplicationFailure::ReplicaConfiguration,
                    format_args!("invalid primary URL: {e:#}"),
                );
                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                    m.errors_other.fetch_add(1, Ordering::Relaxed);
                });
                sleep_or_wake(&fh.wake, backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };

        let mut hdrs = match auth_headers(&spec) {
            Ok(h) => h,
            Err(e) => {
                let msg = format!("{e:#}");
                fh.fail(ReplicationFailure::ReplicaConfiguration, &msg);
                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                    m.errors_auth.fetch_add(1, Ordering::Relaxed);
                });
                sleep_or_wake(&fh.wake, backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };
        hdrs.insert(
            ACCEPT,
            HeaderValue::from_static("application/rdf-patch+binary"),
        );
        if let Ok(v) = HeaderValue::from_str(&local_id.to_string()) {
            hdrs.insert(SPARKLES_DATASET_ID, v);
        }
        if let Some(h) = &rep_file.last_record_hash
            && let Ok(v) = HeaderValue::from_str(h)
        {
            hdrs.insert(SPARKLES_REPLICATION_PREV_HASH, v);
        }

        // Drain any stale wake permit and register a fresh waiter before checking
        // paused/stopped so `pause` / `stop` cancels an in-flight long-poll immediately.
        let mut wake_fut = std::pin::pin!(fh.wake.notified());
        if wake_fut.as_mut().enable() {
            wake_fut.set(fh.wake.notified());
            wake_fut.as_mut().enable();
        }
        if *fh.stopped.lock() || *fh.paused.lock() {
            continue;
        }
        let poll_fut = client.get(url).headers(hdrs).send();
        let resp = tokio::select! {
            biased;
            () = &mut wake_fut => {
                continue;
            }
            res = poll_fut => match res {
                Ok(r) => r,
                Err(e) => {
                    let msg = format!("primary poll failed: {e}");
                    fh.fail(ReplicationFailure::PrimaryUnreachable, &msg);
                    st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                        m.errors_network.fetch_add(1, Ordering::Relaxed);
                    });
                    // Do NOT call `note_contact` here so `lastContactAgeMs` advances
                    // monotonically toward `max_contact_age_ms` (R16).
                    sleep_or_wake(&fh.wake, backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                    continue;
                }
            }
        };
        if *fh.stopped.lock() || *fh.paused.lock() {
            continue;
        }

        let status = resp.status();
        let resp_headers = resp.headers().clone();

        // Auth failure (401/403).
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            let body = read_bounded_error(resp).await;
            fh.fail(
                ReplicationFailure::PrimaryAuth,
                format_args!("primary refused auth ({status}): {body}"),
            );
            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                m.errors_auth.fetch_add(1, Ordering::Relaxed);
            });
            sleep_or_wake(&fh.wake, backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }

        // 410 Gone (history-gone): catch up online via capture + adopt_generation.
        // Do NOT trust unverified `head` in the 410 body for lag, readiness, or contact,
        // and do NOT promote a non-ready state before capture succeeds (P2-1).
        if status == reqwest::StatusCode::GONE {
            let _ = read_bounded_bytes(resp, MAX_ERROR_BODY_BYTES, "gone response").await;
            if matches!(*fh.state.read(), FollowerState::Following) {
                fh.set_state(FollowerState::CatchingUp);
            }
            match catch_up_via_capture(&st, &client, &spec, &ds, &dataset, &fh).await {
                Ok(new_seq) => {
                    backoff = Duration::from_secs(1);
                    fh.recovered();
                    // Publish verified capture contact and state immediately under the
                    // pause-safe control lock before awaiting the best-effort settings GET
                    // so a stalled settings request cannot age out into `disconnected`.
                    if !fh.record_contact_and_state(dataset.store.dataset_id(), new_seq, new_seq) {
                        continue;
                    }
                    sync_settings(&client, &spec, &ds, &dataset, None, &fh).await;
                }
                Err(e) => {
                    if *fh.stopped.lock() || *fh.paused.lock() {
                        continue;
                    }
                    fh.fail(
                        ReplicationFailure::CatchUp,
                        format_args!("410 catch-up failed: {e:#}"),
                    );
                    sleep_or_wake(&fh.wake, backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                }
            }
            continue;
        }

        // 409 Conflict: check for `lineage-mismatch` (automatic lineage following vs Diverged).
        // Do NOT refresh `last_contact_boottime_ms` on unvalidated conflict responses (P2-2).
        if status == reqwest::StatusCode::CONFLICT {
            let body: serde_json::Value =
                read_bounded_bytes(resp, MAX_ERROR_BODY_BYTES, "conflict response")
                    .await
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or_default();
            let code = body.get("code").and_then(|c| c.as_str()).unwrap_or("");
            if code == "lineage-mismatch" {
                let new_id = body
                    .get("datasetId")
                    .and_then(|s| s.as_str())
                    .and_then(|s| uuid::Uuid::parse_str(s).ok());
                let lineage: Vec<LineageEntry> = body
                    .get("lineage")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                if let Some(nid) = new_id {
                    let work_permit = fh.work_lock.clone().lock_owned().await;
                    if *fh.stopped.lock() || *fh.paused.lock() {
                        drop(work_permit);
                        continue;
                    }
                    let fh_b = Arc::clone(&fh);
                    let ds_c = Arc::clone(&dataset);
                    let st_save = Arc::clone(&st);
                    let ds_name = ds.clone();
                    let adopt_res = blocking_work(move || {
                        let _permit = work_permit;
                        if *fh_b.stopped.lock() {
                            return Ok(false);
                        }
                        #[cfg(any(test, feature = "failpoints"))]
                        fh_b.run_blocking_hook("adopt-lineage");
                        let prev_id = ds_c.store.dataset_id();
                        latch_if_diverged(&fh_b, ds_c.store.adopt_lineage(nid, &lineage))?;
                        let changed = ds_c.store.dataset_id() != prev_id;
                        #[cfg(any(test, feature = "failpoints"))]
                        fh_b.run_blocking_hook("after-adopt-lineage");
                        if changed {
                            fh_b.reset_observations();
                            fh_b.set_state(FollowerState::CatchingUp);
                        }
                        if let Err(e) = st_save.catalog.save() {
                            tracing::warn!(
                                target: "sparkles::replication",
                                dataset = %ds_name,
                                error = %e,
                                "failed to persist updated catalog identity after adopt_lineage"
                            );
                        }
                        Ok(changed)
                    })
                    .await;
                    match adopt_res {
                        Ok(Ok(_changed)) => {
                            tracing::info!(
                                target: "sparkles::replication",
                                dataset = %ds,
                                new_dataset_id = %nid,
                                "replica adopted promoted primary lineage"
                            );
                            backoff = Duration::from_secs(1);
                            fh.recovered();
                            continue;
                        }
                        Ok(Err(CoreError::Diverged(msg))) => {
                            tracing::error!(
                                target: "sparkles::replication",
                                dataset = %ds,
                                error = %msg,
                                "replica diverged from primary lineage; reseed required"
                            );
                            *fh.last_error.lock() = Some(ReplicationFailure::Diverged);
                            fh.set_state(FollowerState::Diverged(msg));
                            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                m.errors_diverged.fetch_add(1, Ordering::Relaxed);
                            });
                            continue;
                        }
                        Ok(Err(e)) => {
                            fh.fail(
                                ReplicationFailure::Apply,
                                format_args!("adopt_lineage failed: {e}"),
                            );
                        }
                        Err(e) => {
                            fh.fail(
                                ReplicationFailure::Apply,
                                format_args!("adopt_lineage task failed: {e}"),
                            );
                        }
                    }
                }
            } else if code == "ahead-of-primary" {
                let msg = format!("replica commit {local_head} is ahead of primary head: {body}");
                fh.fail(ReplicationFailure::Diverged, &msg);
                fh.set_state(FollowerState::Diverged(msg));
                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                    m.errors_diverged.fetch_add(1, Ordering::Relaxed);
                });
                continue;
            } else {
                fh.fail(
                    ReplicationFailure::PrimaryRefused,
                    format_args!("unrecognized 409 conflict from primary: {body}"),
                );
                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                    m.errors_other.fetch_add(1, Ordering::Relaxed);
                });
            }
            sleep_or_wake(&fh.wake, backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }

        if !status.is_success() {
            let body = read_bounded_error(resp).await;
            fh.fail(
                ReplicationFailure::PrimaryRefused,
                format_args!("primary returned {status}: {body}"),
            );
            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                m.errors_network.fetch_add(1, Ordering::Relaxed);
            });
            sleep_or_wake(&fh.wake, backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }

        // Require coherent Sparkles-Dataset-Id, Sparkles-Head, and Sparkles-Replication-Next
        // headers on 200 OK before trusting any head or contact evidence (P1-7, P2-2).
        let Some(remote_ds_id) = resp_headers
            .get(SPARKLES_DATASET_ID)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| uuid::Uuid::parse_str(s.trim()).ok())
        else {
            fh.fail(
                ReplicationFailure::InvalidResponse,
                "primary 200 response missing valid Sparkles-Dataset-Id header",
            );
            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                m.errors_other.fetch_add(1, Ordering::Relaxed);
            });
            sleep_or_wake(&fh.wake, backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        };
        if remote_ds_id != local_id {
            fh.fail(
                ReplicationFailure::InvalidResponse,
                format_args!(
                    "primary 200 response dataset id {remote_ds_id} does not match local {local_id}"
                ),
            );
            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                m.errors_other.fetch_add(1, Ordering::Relaxed);
            });
            sleep_or_wake(&fh.wake, backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }
        let Some(remote_head) = resp_headers
            .get(crate::http::history::SPARKLES_HEAD)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
        else {
            fh.fail(
                ReplicationFailure::InvalidResponse,
                "primary 200 response missing valid Sparkles-Head header",
            );
            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                m.errors_other.fetch_add(1, Ordering::Relaxed);
            });
            sleep_or_wake(&fh.wake, backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        };
        let Some(remote_next) = resp_headers
            .get(SPARKLES_REPLICATION_NEXT)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
        else {
            fh.fail(
                ReplicationFailure::InvalidResponse,
                "primary 200 response missing valid Sparkles-Replication-Next header",
            );
            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                m.errors_other.fetch_add(1, Ordering::Relaxed);
            });
            sleep_or_wake(&fh.wake, backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        };
        if remote_head < local_head || remote_next < local_head || remote_next > remote_head {
            fh.fail(ReplicationFailure::InvalidResponse, format_args!(
                "incoherent primary 200 headers: local_head={local_head}, Sparkles-Replication-Next={remote_next}, Sparkles-Head={remote_head}"
            ));
            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                m.errors_other.fetch_add(1, Ordering::Relaxed);
            });
            sleep_or_wake(&fh.wake, backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }
        let remote_settings_tag = resp_headers
            .get(SPARKLES_SETTINGS_TAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let is_binary = resp_headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("application/rdf-patch+binary"));

        let stream_limit = fh.max_stream_body_bytes.load(Ordering::Relaxed).max(1) as usize;
        let body_bytes = match read_bounded_bytes_typed(
            resp,
            stream_limit,
            "replication commit stream",
        )
        .await
        {
            Ok(b) => b,
            Err(ReadBoundedError::TooLarge(msg)) if remote_next > local_head => {
                // Single commit patch exceeded the bounded in-memory stream ceiling: fall back
                // explicitly to verified piece-streamed capture adoption so progress never
                // stalls indefinitely (P1-7).
                tracing::info!(
                    target: "sparkles::replication",
                    dataset = %ds,
                    local_head,
                    remote_next,
                    remote_head,
                    reason = %msg,
                    "commit stream exceeded body ceiling; falling back to verified capture adoption"
                );
                fh.note_progress(local_id, local_head, Some(remote_head));
                fh.set_state(FollowerState::CatchingUp);
                match catch_up_via_capture(&st, &client, &spec, &ds, &dataset, &fh).await {
                    Ok(new_seq) => {
                        backoff = Duration::from_secs(1);
                        fh.recovered();
                        if !fh.record_contact_and_state(
                            dataset.store.dataset_id(),
                            new_seq,
                            remote_head.max(new_seq),
                        ) {
                            continue;
                        }
                        if let Some(tag) = &remote_settings_tag {
                            sync_settings(&client, &spec, &ds, &dataset, Some(tag.as_str()), &fh)
                                .await;
                        }
                    }
                    Err(e) => {
                        if *fh.stopped.lock() || *fh.paused.lock() {
                            continue;
                        }
                        fh.fail(
                            ReplicationFailure::CatchUp,
                            format_args!("oversized-commit capture fallback failed: {e:#}"),
                        );
                        sleep_or_wake(&fh.wake, backoff).await;
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                    }
                }
                continue;
            }
            Err(ReadBoundedError::TooLarge(msg)) => {
                fh.fail(ReplicationFailure::InvalidResponse, format_args!(
                    "oversized primary response with no forward progress (next={remote_next}, local={local_head}): {msg}"
                ));
                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                    m.errors_other.fetch_add(1, Ordering::Relaxed);
                });
                sleep_or_wake(&fh.wake, backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
            Err(ReadBoundedError::Other(e)) => {
                fh.fail(
                    ReplicationFailure::PrimaryUnreachable,
                    format_args!("reading primary stream body failed: {e:#}"),
                );
                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                    m.errors_network.fetch_add(1, Ordering::Relaxed);
                });
                sleep_or_wake(&fh.wake, backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };

        st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
            m.bytes_received
                .fetch_add(body_bytes.len() as u64, Ordering::Relaxed);
        });

        if body_bytes.is_empty() {
            if remote_next != local_head {
                fh.fail(ReplicationFailure::InvalidResponse, format_args!(
                    "empty primary stream response had Sparkles-Replication-Next={remote_next} != local head {local_head}"
                ));
                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                    m.errors_other.fetch_add(1, Ordering::Relaxed);
                });
                sleep_or_wake(&fh.wake, backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
            if *fh.stopped.lock() || *fh.paused.lock() {
                continue;
            }
            fh.recovered();
            if let Some(tag) = &remote_settings_tag {
                sync_settings(&client, &spec, &ds, &dataset, Some(tag.as_str()), &fh).await;
            }
            backoff = Duration::from_secs(1);
            let cur = dataset.store.head_commit().seq;
            fh.record_contact_and_state(local_id, cur, remote_head);
            continue;
        }

        if *fh.stopped.lock() || *fh.paused.lock() {
            continue;
        }

        let envelopes = match read_envelopes(&body_bytes[..], is_binary, local_id) {
            Ok(envs) => envs,
            Err(CoreError::Diverged(msg)) => {
                fh.fail(ReplicationFailure::Diverged, &msg);
                fh.set_state(FollowerState::Diverged(msg));
                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                    m.errors_diverged.fetch_add(1, Ordering::Relaxed);
                });
                continue;
            }
            Err(e) => {
                let msg = format!("decoding replication stream failed: {e}");
                fh.fail(ReplicationFailure::InvalidResponse, &msg);
                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                    m.errors_other.fetch_add(1, Ordering::Relaxed);
                });
                sleep_or_wake(&fh.wake, backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };

        // Verify the stream made forward progress and was not truncated relative to
        // Sparkles-Replication-Next (P1-7, P2-2).
        if remote_next <= local_head || envelopes.last().map(|e| e.stream_pos) != Some(remote_next)
        {
            fh.fail(ReplicationFailure::InvalidResponse, format_args!(
                "truncated replication stream: last envelope pos {:?} != Sparkles-Replication-Next {remote_next} (local head {local_head})",
                envelopes.last().map(|e| e.stream_pos)
            ));
            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                m.errors_other.fetch_add(1, Ordering::Relaxed);
            });
            sleep_or_wake(&fh.wake, backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }

        let mut need_bulk_copy = false;
        let mut data_batch: Vec<ReplicationEnvelope> = Vec::new();
        let mut diverged = false;
        let mut stalled = false;
        let mut apply_failed = false;
        let mut paused_or_stopped = false;

        let apply_batch_cap = spec.apply_batch.max(1);
        for env in envelopes {
            match &env.variant {
                EnvelopeVariant::DataCommit(_) => {
                    data_batch.push(env);
                    if data_batch.len() >= apply_batch_cap {
                        let chunk = std::mem::take(&mut data_batch);
                        let count = chunk.len() as u64;
                        let work_permit = fh.work_lock.clone().lock_owned().await;
                        if *fh.stopped.lock() || *fh.paused.lock() {
                            drop(work_permit);
                            paused_or_stopped = true;
                            break;
                        }
                        let fh_b = Arc::clone(&fh);
                        let ds_c = Arc::clone(&dataset);
                        let res = blocking_work(move || {
                            let _permit = work_permit;
                            if *fh_b.stopped.lock() {
                                return Ok(ds_c.store.head_commit().seq);
                            }
                            #[cfg(any(test, feature = "failpoints"))]
                            fh_b.run_blocking_hook("apply-batch");
                            latch_if_diverged(&fh_b, ds_c.store.apply_replicated_envelopes(&chunk))
                        })
                        .await;
                        match res {
                            Ok(Ok(_)) => {
                                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                    m.commits_applied.fetch_add(count, Ordering::Relaxed);
                                });
                            }
                            Ok(Err(CoreError::Diverged(msg))) => {
                                *fh.last_error.lock() = Some(ReplicationFailure::Diverged);
                                fh.set_state(FollowerState::Diverged(msg));
                                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                    m.errors_diverged.fetch_add(1, Ordering::Relaxed);
                                });
                                diverged = true;
                                break;
                            }
                            Ok(Err(CoreError::StorageFull(msg))) => {
                                fh.fail(ReplicationFailure::StorageFull, &msg);
                                fh.set_state(FollowerState::Stalled(msg));
                                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                    m.errors_storage.fetch_add(1, Ordering::Relaxed);
                                });
                                stalled = true;
                                break;
                            }
                            Ok(Err(e)) => {
                                fh.fail(
                                    ReplicationFailure::Apply,
                                    format_args!("apply failed: {e}"),
                                );
                                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                    m.errors_other.fetch_add(1, Ordering::Relaxed);
                                });
                                apply_failed = true;
                                break;
                            }
                            Err(e) => {
                                fh.fail(
                                    ReplicationFailure::Apply,
                                    format_args!("apply task failed: {e}"),
                                );
                                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                    m.errors_other.fetch_add(1, Ordering::Relaxed);
                                });
                                apply_failed = true;
                                break;
                            }
                        }
                    }
                }
                EnvelopeVariant::BulkCopy { .. } => {
                    // Flush any preceding data commits first so head reaches commit.seq - 1.
                    if !data_batch.is_empty() {
                        let chunk = std::mem::take(&mut data_batch);
                        let count = chunk.len() as u64;
                        let work_permit = fh.work_lock.clone().lock_owned().await;
                        if *fh.stopped.lock() || *fh.paused.lock() {
                            drop(work_permit);
                            paused_or_stopped = true;
                            break;
                        }
                        let fh_b = Arc::clone(&fh);
                        let ds_c = Arc::clone(&dataset);
                        let res = blocking_work(move || {
                            let _permit = work_permit;
                            if *fh_b.stopped.lock() {
                                return Ok(ds_c.store.head_commit().seq);
                            }
                            #[cfg(any(test, feature = "failpoints"))]
                            fh_b.run_blocking_hook("apply-batch");
                            latch_if_diverged(&fh_b, ds_c.store.apply_replicated_envelopes(&chunk))
                        })
                        .await;
                        match res {
                            Ok(Ok(_)) => {
                                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                    m.commits_applied.fetch_add(count, Ordering::Relaxed);
                                });
                            }
                            Ok(Err(CoreError::Diverged(msg))) => {
                                *fh.last_error.lock() = Some(ReplicationFailure::Diverged);
                                fh.set_state(FollowerState::Diverged(msg));
                                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                    m.errors_diverged.fetch_add(1, Ordering::Relaxed);
                                });
                                diverged = true;
                                break;
                            }
                            Ok(Err(CoreError::StorageFull(msg))) => {
                                fh.fail(ReplicationFailure::StorageFull, &msg);
                                fh.set_state(FollowerState::Stalled(msg));
                                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                    m.errors_storage.fetch_add(1, Ordering::Relaxed);
                                });
                                stalled = true;
                                break;
                            }
                            Ok(Err(e)) => {
                                fh.fail(
                                    ReplicationFailure::Apply,
                                    format_args!("apply failed: {e}"),
                                );
                                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                    m.errors_other.fetch_add(1, Ordering::Relaxed);
                                });
                                apply_failed = true;
                                break;
                            }
                            Err(e) => {
                                fh.fail(
                                    ReplicationFailure::Apply,
                                    format_args!("apply task failed: {e}"),
                                );
                                st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                    m.errors_other.fetch_add(1, Ordering::Relaxed);
                                });
                                apply_failed = true;
                                break;
                            }
                        }
                    }

                    // Validate BulkCopy envelope against live engine state BEFORE capture (P1-7).
                    let work_permit = fh.work_lock.clone().lock_owned().await;
                    if *fh.stopped.lock() || *fh.paused.lock() {
                        drop(work_permit);
                        paused_or_stopped = true;
                        break;
                    }
                    let fh_b = Arc::clone(&fh);
                    let ds_c = Arc::clone(&dataset);
                    let bulk_env = env;
                    let val_res = blocking_work(move || {
                        let _permit = work_permit;
                        if *fh_b.stopped.lock() {
                            return Ok(());
                        }
                        latch_if_diverged(&fh_b, ds_c.store.validate_bulk_copy_envelope(&bulk_env))
                    })
                    .await;
                    match val_res {
                        Ok(Ok(())) => {
                            need_bulk_copy = true;
                            break;
                        }
                        Ok(Err(CoreError::Diverged(msg))) => {
                            *fh.last_error.lock() = Some(ReplicationFailure::Diverged);
                            fh.set_state(FollowerState::Diverged(msg));
                            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                m.errors_diverged.fetch_add(1, Ordering::Relaxed);
                            });
                            diverged = true;
                            break;
                        }
                        Ok(Err(e)) => {
                            fh.fail(
                                ReplicationFailure::Apply,
                                format_args!("BulkCopy validation failed: {e}"),
                            );
                            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                m.errors_other.fetch_add(1, Ordering::Relaxed);
                            });
                            apply_failed = true;
                            break;
                        }
                        Err(e) => {
                            fh.fail(
                                ReplicationFailure::Apply,
                                format_args!("BulkCopy validation task failed: {e}"),
                            );
                            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                m.errors_other.fetch_add(1, Ordering::Relaxed);
                            });
                            apply_failed = true;
                            break;
                        }
                    }
                }
                EnvelopeVariant::SettingsUpdate { settings_tag, .. } => {
                    let tag = settings_tag.clone();
                    data_batch.push(env);
                    let chunk = std::mem::take(&mut data_batch);
                    let work_permit = fh.work_lock.clone().lock_owned().await;
                    if *fh.stopped.lock() || *fh.paused.lock() {
                        drop(work_permit);
                        paused_or_stopped = true;
                        break;
                    }
                    let fh_b = Arc::clone(&fh);
                    let ds_c = Arc::clone(&dataset);
                    let res = blocking_work(move || {
                        let _permit = work_permit;
                        if *fh_b.stopped.lock() {
                            return Ok(ds_c.store.head_commit().seq);
                        }
                        #[cfg(any(test, feature = "failpoints"))]
                        fh_b.run_blocking_hook("apply-batch");
                        latch_if_diverged(&fh_b, ds_c.store.apply_replicated_envelopes(&chunk))
                    })
                    .await;
                    match res {
                        Ok(Ok(_)) => {
                            if *fh.stopped.lock() || *fh.paused.lock() {
                                paused_or_stopped = true;
                                break;
                            }
                            if !sync_settings(
                                &client,
                                &spec,
                                &ds,
                                &dataset,
                                Some(tag.as_str()),
                                &fh,
                            )
                            .await
                            {
                                apply_failed = true;
                                break;
                            }
                        }
                        Ok(Err(CoreError::Diverged(msg))) => {
                            *fh.last_error.lock() = Some(ReplicationFailure::Diverged);
                            fh.set_state(FollowerState::Diverged(msg));
                            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                m.errors_diverged.fetch_add(1, Ordering::Relaxed);
                            });
                            diverged = true;
                            break;
                        }
                        Ok(Err(e)) => {
                            fh.fail(
                                ReplicationFailure::Apply,
                                format_args!("settings envelope apply failed: {e}"),
                            );
                            st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                                m.errors_other.fetch_add(1, Ordering::Relaxed);
                            });
                            apply_failed = true;
                            break;
                        }
                        Err(e) => {
                            fh.fail(
                                ReplicationFailure::Apply,
                                format_args!("settings envelope task failed: {e}"),
                            );
                            apply_failed = true;
                            break;
                        }
                    }
                }
            }
        }

        if !diverged && !stalled && !apply_failed && !paused_or_stopped && !data_batch.is_empty() {
            let count = data_batch.len() as u64;
            let work_permit = fh.work_lock.clone().lock_owned().await;
            if *fh.stopped.lock() || *fh.paused.lock() {
                drop(work_permit);
                paused_or_stopped = true;
            } else {
                let fh_b = Arc::clone(&fh);
                let ds_c = Arc::clone(&dataset);
                let res = blocking_work(move || {
                    let _permit = work_permit;
                    if *fh_b.stopped.lock() {
                        return Ok(ds_c.store.head_commit().seq);
                    }
                    #[cfg(any(test, feature = "failpoints"))]
                    fh_b.run_blocking_hook("apply-batch");
                    latch_if_diverged(&fh_b, ds_c.store.apply_replicated_envelopes(&data_batch))
                })
                .await;
                match res {
                    Ok(Ok(_)) => {
                        st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                            m.commits_applied.fetch_add(count, Ordering::Relaxed);
                        });
                    }
                    Ok(Err(CoreError::Diverged(msg))) => {
                        *fh.last_error.lock() = Some(ReplicationFailure::Diverged);
                        fh.set_state(FollowerState::Diverged(msg));
                        st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                            m.errors_diverged.fetch_add(1, Ordering::Relaxed);
                        });
                        diverged = true;
                    }
                    Ok(Err(CoreError::StorageFull(msg))) => {
                        fh.fail(ReplicationFailure::StorageFull, &msg);
                        fh.set_state(FollowerState::Stalled(msg));
                        st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                            m.errors_storage.fetch_add(1, Ordering::Relaxed);
                        });
                        stalled = true;
                    }
                    Ok(Err(e)) => {
                        fh.fail(ReplicationFailure::Apply, format_args!("apply failed: {e}"));
                        st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                            m.errors_other.fetch_add(1, Ordering::Relaxed);
                        });
                        apply_failed = true;
                    }
                    Err(e) => {
                        fh.fail(
                            ReplicationFailure::Apply,
                            format_args!("apply task failed: {e}"),
                        );
                        st.replication.metrics.with_dataset(&st.metrics, &ds, |m| {
                            m.errors_other.fetch_add(1, Ordering::Relaxed);
                        });
                        apply_failed = true;
                    }
                }
            }
        }

        if diverged || paused_or_stopped || *fh.stopped.lock() || *fh.paused.lock() {
            continue;
        }
        if stalled {
            fh.note_progress(local_id, dataset.store.head_commit().seq, Some(remote_head));
            sleep_or_wake(&fh.wake, Duration::from_secs(30)).await;
            continue;
        }
        if apply_failed {
            // Record the newly observed validated remote head so lag reflects pending
            // commits, while NOT refreshing `last_contact_boottime_ms` (P2-2).
            let cur_head = dataset.store.head_commit().seq;
            fh.note_progress(local_id, cur_head, Some(remote_head));
            if remote_head > cur_head {
                fh.set_state(FollowerState::CatchingUp);
            }
            sleep_or_wake(&fh.wake, backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }

        if need_bulk_copy {
            fh.note_progress(local_id, dataset.store.head_commit().seq, Some(remote_head));
            fh.set_state(FollowerState::CatchingUp);
            match catch_up_via_capture(&st, &client, &spec, &ds, &dataset, &fh).await {
                Ok(new_seq) => {
                    backoff = Duration::from_secs(1);
                    fh.recovered();
                    if !fh.record_contact_and_state(
                        dataset.store.dataset_id(),
                        new_seq,
                        remote_head.max(new_seq),
                    ) {
                        continue;
                    }
                    if let Some(tag) = &remote_settings_tag {
                        sync_settings(&client, &spec, &ds, &dataset, Some(tag.as_str()), &fh).await;
                    }
                }
                Err(e) => {
                    if *fh.stopped.lock() || *fh.paused.lock() {
                        continue;
                    }
                    fh.fail(
                        ReplicationFailure::CatchUp,
                        format_args!("bulk copy catch-up failed: {e:#}"),
                    );
                    sleep_or_wake(&fh.wake, backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                }
            }
            continue;
        }

        // Sync followed settings AFTER commit batch verification and application (P1-9).
        fh.recovered();
        if let Some(tag) = &remote_settings_tag {
            sync_settings(&client, &spec, &ds, &dataset, Some(tag.as_str()), &fh).await;
        }

        backoff = Duration::from_secs(1);
        let now_head = dataset.store.head_commit().seq;
        fh.record_contact_and_state(local_id, now_head, remote_head);
    }
}

#[cfg(all(test, feature = "backup"))]
#[tokio::test]
async fn bootstrap_probes_remote_lease_writes_and_leaves_readonly_stores_untouched() {
    use sparkles_backup::{OpenEnv, RepoConfig, Repository, object_store::memory::InMemory};
    let env = OpenEnv {
        store: Some(Arc::new(InMemory::new())),
        ..Default::default()
    };
    let mut cfg = RepoConfig::from_url("remote", "s3://replica-test/data").unwrap();
    let repo = Repository::open(&cfg, &env).await.unwrap();
    let before = repo.requests();
    repo.check_replica_bootstrap().await.unwrap();
    let after = repo.requests();
    assert_eq!(after.put.ok - before.put.ok, 2);
    assert_eq!(after.get.ok - before.get.ok, 1);
    assert_eq!(after.delete.ok - before.delete.ok, 1);
    assert_eq!(after.errors(), before.errors());

    cfg.readonly = true;
    let reader = Repository::open(&cfg, &env).await.unwrap();
    let before = reader.requests();
    reader.check_replica_bootstrap().await.unwrap();
    assert_eq!(reader.requests(), before);
}
