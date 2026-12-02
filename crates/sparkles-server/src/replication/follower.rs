//! Follower runtime: bootstrap, streaming catch-up, settings sync, lineage following,
//! online generation adoption, and reseed (spec F10 §2.4, §4.1–§4.4, §4.7, §13.3).

use super::config::{
    BootstrapSource, BulkMode, ReplicaSpec, read_token_file, validate_primary_url,
};
use super::primary::{FOLLOWED_SETTINGS_FILES, FollowedSettingsPayload};
use super::{
    FollowerHandle, FollowerState, SPARKLES_REPLICATION_NEXT, SPARKLES_REPLICATION_PREV_HASH,
    SPARKLES_SETTINGS_TAG,
};
use crate::http::SPARKLES_DATASET_ID;
use crate::state::{AppState, Dataset, DbType, Lookup};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
use sha2::{Digest, Sha256};
use sparkles::error::Error as CoreError;
use sparkles::replication::{
    CaptureManifest, EnvelopeVariant, LineageEntry, PrimaryRef, ReplicationEnvelope,
    ReplicationFile, Role, SEED_DIR_PREFIX, hex_decode_32, read_envelopes,
    validate_capture_rel_path, write_replication_file,
};
use sparkles::store::{Store, StoreOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::Notify;

/// Build a reqwest client configured for a follower's TLS, static mTLS, and redirect rules.
pub fn build_client(spec: &ReplicaSpec) -> Result<reqwest::Client> {
    validate_primary_url(&spec.primary, spec.allow_http)?;
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(
            spec.wait_seconds.saturating_add(30).max(30),
        ));

    if let Some(ca_path) = &spec.ca_file {
        let pem = std::fs::read(ca_path)
            .with_context(|| format!("reading replication CA {}", ca_path.display()))?;
        let cert = reqwest::Certificate::from_pem(&pem)
            .with_context(|| format!("parsing replication CA {}", ca_path.display()))?;
        builder = builder.add_root_certificate(cert);
    }

    if let (Some(cert_path), Some(key_path)) = (&spec.client_cert_file, &spec.client_key_file) {
        let mut combined = std::fs::read(cert_path)
            .with_context(|| format!("reading client cert {}", cert_path.display()))?;
        if !combined.ends_with(b"\n") {
            combined.push(b'\n');
        }
        let key_bytes = std::fs::read(key_path)
            .with_context(|| format!("reading client key {}", key_path.display()))?;
        combined.extend_from_slice(&key_bytes);
        let ident = reqwest::Identity::from_pem(&combined).with_context(|| {
            format!(
                "building mTLS client identity from {} and {}",
                cert_path.display(),
                key_path.display()
            )
        })?;
        builder = builder.identity(ident);
    }

    builder.build().context("building replication HTTP client")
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

/// Verify an RFC 9530 `Content-Digest: sha-256=:<base64>:` header against `bytes`.
fn verify_content_digest(headers: &HeaderMap, bytes: &[u8]) -> Result<()> {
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
    let actual: [u8; 32] = Sha256::digest(bytes).into();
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

/// Download a verified consistent capture from the primary into `staging_dir`.
///
/// Validates the manifest BEFORE creating any files on disk (spec F10 §7, §13.2).
pub async fn download_capture_to_dir(
    st: &AppState,
    client: &reqwest::Client,
    spec: &ReplicaSpec,
    local_ds: &str,
) -> Result<(PathBuf, CaptureManifest)> {
    let pds = spec.primary_dataset(local_ds);
    let base = spec.primary.trim_end_matches('/');
    let create_url = format!("{base}/$/replication/{pds}/captures");

    let resp = client
        .post(&create_url)
        .headers(auth_headers(spec)?)
        .send()
        .await
        .with_context(|| format!("POST {create_url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        bail!("primary capture creation failed ({status}): {body}");
    }
    let manifest_bytes = resp
        .bytes()
        .await
        .context("reading primary capture manifest")?;
    let manifest: CaptureManifest =
        serde_json::from_slice(&manifest_bytes).context("decoding primary capture manifest")?;

    // Validate BEFORE touching disk.
    manifest
        .validate()
        .map_err(|e| anyhow!("invalid capture manifest: {e}"))?;

    let staging = make_staging_dir(st, local_ds)?;
    let piece_bytes = manifest.piece_bytes.max(1);
    let download_res: Result<()> = async {
        for entry in &manifest.files {
            validate_capture_rel_path(&entry.path)
                .map_err(|e| anyhow!("unsafe capture path '{}': {e}", entry.path))?;
            let out_path = staging.join(&entry.path);
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let num_pieces = if entry.size == 0 {
                1
            } else {
                entry.size.div_ceil(piece_bytes)
            };
            let mut file_buf = Vec::with_capacity(entry.size as usize);
            for piece_idx in 0..num_pieces {
                let piece_url = format!(
                    "{base}/$/replication/{pds}/captures/{}/files/{}?piece={piece_idx}",
                    manifest.id, entry.path
                );
                let presp = client
                    .get(&piece_url)
                    .headers(auth_headers(spec)?)
                    .send()
                    .await
                    .with_context(|| format!("GET {piece_url}"))?;
                if !presp.status().is_success() {
                    let status = presp.status();
                    let body = presp.text().await.unwrap_or_default();
                    bail!("capture piece download failed ({status}): {body}");
                }
                let pheaders = presp.headers().clone();
                let bytes = presp.bytes().await?;
                verify_content_digest(&pheaders, &bytes)?;
                st.replication.metrics.with_dataset(local_ds, |m| {
                    m.bytes_received
                        .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                });
                file_buf.extend_from_slice(&bytes);
            }
            if file_buf.len() as u64 != entry.size {
                bail!(
                    "capture file '{}' size mismatch: expected {}, got {}",
                    entry.path,
                    entry.size,
                    file_buf.len()
                );
            }
            std::fs::write(&out_path, &file_buf)?;
        }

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
        write_replication_file(&staging, &rep_file)
            .map_err(|e| anyhow!("writing staged replication.json: {e}"))?;

        // Verify the staged store opens cleanly and matches manifest dataset id, head, quads.
        let verify_dir = staging.clone();
        let expected_id = manifest.dataset.id;
        let expected_seq = manifest.commit.seq;
        let expected_quads = manifest.commit.quads;
        tokio::task::spawn_blocking(move || -> Result<()> {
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
        Ok(())
    }
    .await;

    // Best-effort release of primary capture lease.
    let del_url = format!("{base}/$/replication/{pds}/captures/{}", manifest.id);
    if let Ok(hdrs) = auth_headers(spec) {
        let _ = client.delete(&del_url).headers(hdrs).send().await;
    }

    if let Err(e) = download_res {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }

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
/// falling back to primary capture when `BootstrapSource::Primary`.
async fn bootstrap_dataset(
    st: &Arc<AppState>,
    client: &reqwest::Client,
    spec: &ReplicaSpec,
    local_ds: &str,
) -> Result<Arc<Dataset>> {
    #[cfg(feature = "backup")]
    if let BootstrapSource::Backup { repository, backup } = &spec.bootstrap {
        if let Ok(ds) =
            bootstrap_from_f05_backup(st, client, spec, local_ds, repository, backup).await
        {
            return Ok(ds);
        }
        tracing::warn!(
            target: "sparkles::replication",
            dataset = %local_ds,
            repository = %repository,
            backup = %backup,
            "F05 backup bootstrap failed; falling back to primary capture"
        );
    }

    let (staging, _manifest) = download_capture_to_dir(st, client, spec, local_ds).await?;
    let st_clone = Arc::clone(st);
    let ds_name = local_ds.to_string();
    let staging_clone = staging.clone();
    let res = tokio::task::spawn_blocking(move || {
        publish_staged_new(&st_clone, &ds_name, &staging_clone)
    })
    .await
    .context("bootstrap publish task failed")?;
    if res.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    res
}

#[cfg(feature = "backup")]
async fn bootstrap_from_f05_backup(
    st: &Arc<AppState>,
    client: &reqwest::Client,
    spec: &ReplicaSpec,
    local_ds: &str,
    repository: &str,
    backup_sel: &str,
) -> Result<Arc<Dataset>> {
    let pds = spec.primary_dataset(local_ds);
    let base = spec.primary.trim_end_matches('/');
    // Query primary status to discover the primary's datasetId when backup == "latest".
    let status_url = format!("{base}/$/replication/{pds}");
    let primary_id: Option<uuid::Uuid> = match client
        .get(&status_url)
        .headers(auth_headers(spec)?)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r
            .bytes()
            .await
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| {
                v.get("datasetId")
                    .and_then(|s| s.as_str())
                    .map(str::to_string)
            })
            .and_then(|s| uuid::Uuid::parse_str(&s).ok()),
        _ => None,
    };

    let b = st
        .backup
        .as_ref()
        .ok_or_else(|| anyhow!("backup subsystem not enabled"))?
        .clone();
    let repo = b
        .open_repo(repository)
        .await
        .map_err(|e| anyhow!("opening backup repository '{repository}': {e}"))?;

    let backup_name = if backup_sel == "latest" {
        let listed = repo
            .list(&sparkles_backup::ListFilter::default())
            .await
            .map_err(|e| anyhow!("listing backups in '{repository}': {e}"))?;
        listed
            .into_iter()
            .filter(|m| primary_id.is_none_or(|pid| m.dataset.id == pid))
            .max_by_key(|m| (m.commit.seq, m.created.clone()))
            .map(|m| m.name)
            .ok_or_else(|| anyhow!("no matching backup found in '{repository}'"))?
    } else {
        backup_sel.to_string()
    };

    let staging = make_staging_dir(st, local_ds)?;
    let st_clone = Arc::clone(st);
    let local_name = local_ds.to_string();
    let pds_owned = pds.to_string();
    let primary_url = spec.primary.clone();
    let staging_clone = staging.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<Arc<Dataset>> {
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
                &staging_clone,
                st_clone.store_opts.clone(),
                &ctl,
            )
            .map_err(|e| anyhow!("restoring F05 backup '{backup_name}': {e}"))?;

        let role = Role::Replica {
            primary: PrimaryRef {
                url: primary_url,
                dataset: pds_owned,
            },
        };
        let rep_file = ReplicationFile::for_role(&role);
        write_replication_file(&staging_clone, &rep_file)
            .map_err(|e| anyhow!("writing replication.json after backup restore: {e}"))?;

        publish_staged_new(&st_clone, &local_name, &staging_clone)
    })
    .await
    .context("backup bootstrap task failed")?;

    if res.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    res
}

/// Apply followed settings received from `GET /$/replication/{ds}/settings` atomically.
fn apply_followed_settings(
    dataset: &Arc<Dataset>,
    payload: &FollowedSettingsPayload,
) -> Result<()> {
    dataset
        .store
        .apply_replicated_prefixes(payload.prefixes.clone())
        .map_err(|e| anyhow!("applying replicated prefixes: {e}"))?;

    if let Some(root) = dataset.store.root() {
        // Write every received file atomically (excluding prefixes.json which Store owns).
        for (rel, b64) in &payload.files {
            if rel == "prefixes.json" {
                continue;
            }
            validate_capture_rel_path(rel)
                .map_err(|e| anyhow!("unsafe settings path '{rel}': {e}"))?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .with_context(|| format!("decoding settings file '{rel}'"))?;
            let target = root.join(rel);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let tmp = target.with_extension("rep.tmp");
            std::fs::write(&tmp, &bytes)?;
            std::fs::rename(&tmp, &target)?;
        }

        // Remove known followed settings files that no longer exist on primary.
        for &known in FOLLOWED_SETTINGS_FILES {
            if known == "prefixes.json" {
                continue;
            }
            if !payload.files.contains_key(known) {
                let p = root.join(known);
                if p.exists() {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
    }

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
) -> Result<()> {
    if dataset.store.replication_file().settings_tag.as_deref() == Some(remote_tag) {
        return Ok(());
    }
    let pds = spec.primary_dataset(local_ds);
    let url = format!(
        "{}/$/replication/{pds}/settings",
        spec.primary.trim_end_matches('/')
    );
    let resp = client
        .get(&url)
        .headers(auth_headers(spec)?)
        .send()
        .await
        .with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        bail!("settings fetch failed ({status})");
    }
    let payload_bytes = resp
        .bytes()
        .await
        .context("reading followed settings payload")?;
    let payload: FollowedSettingsPayload =
        serde_json::from_slice(&payload_bytes).context("decoding followed settings payload")?;
    let ds_clone = Arc::clone(dataset);
    tokio::task::spawn_blocking(move || apply_followed_settings(&ds_clone, &payload))
        .await
        .context("apply settings task failed")??;
    Ok(())
}

/// Online catch-up via a fresh primary capture and `Store::adopt_generation_with_cut`.
async fn catch_up_via_capture(
    st: &Arc<AppState>,
    client: &reqwest::Client,
    spec: &ReplicaSpec,
    local_ds: &str,
    dataset: &Arc<Dataset>,
) -> Result<u64> {
    let (staging, manifest) = download_capture_to_dir(st, client, spec, local_ds).await?;
    let cut_hash = manifest
        .cut_record_hash
        .as_deref()
        .and_then(|h| hex_decode_32(h).ok());
    let cut_pos = Some(manifest.cut_stream_pos);
    let ds_handle = Arc::clone(dataset);
    let staging_clone = staging.clone();
    let res = tokio::task::spawn_blocking(move || {
        ds_handle
            .store
            .adopt_generation_with_cut(&staging_clone, cut_pos, cut_hash)
    })
    .await
    .context("adopt_generation task failed")?;
    let _ = std::fs::remove_dir_all(&staging);
    let head = res.map_err(|e| anyhow!("adopt_generation failed: {e}"))?;
    Ok(head.seq)
}

/// Perform an operator-requested reseed: download a fresh verified capture, swap the
/// dataset in place with `keep = true` (leaving `.replaced-<ds>-<time>`), clear
/// `Diverged`, and wake the follower.
pub async fn reseed_dataset(
    st: &Arc<AppState>,
    local_ds: &str,
    fh: &Arc<FollowerHandle>,
) -> Result<u64> {
    let spec = fh.spec.read().clone();
    let client = build_client(&spec)?;
    // Stop any running follower task so it releases any held `Arc<Dataset>` before swapping.
    *fh.paused.lock() = true;
    fh.set_state(FollowerState::Bootstrapping);
    let old_task = fh.task_handle.lock().take();
    if let Some(jh) = old_task {
        jh.abort();
        let _ = jh.await;
    }
    let (staging, manifest) = download_capture_to_dir(st, &client, &spec, local_ds).await?;

    let st_clone = Arc::clone(st);
    let ds_name = local_ds.to_string();
    let staging_clone = staging.clone();
    let res = tokio::task::spawn_blocking(move || {
        if matches!(st_clone.lookup(&ds_name), Lookup::Missing) {
            publish_staged_new(&st_clone, &ds_name, &staging_clone)
        } else {
            replace_staged_in_place(
                &st_clone,
                &ds_name,
                &staging_clone,
                "replication-reseed",
                true,
            )
        }
    })
    .await
    .context("reseed replace task failed")?;

    let _ = std::fs::remove_dir_all(&staging);
    let ds = res?;

    // Also sync followed settings immediately after reseed.
    let pds = spec.primary_dataset(local_ds);
    let settings_url = format!(
        "{}/$/replication/{pds}/settings",
        spec.primary.trim_end_matches('/')
    );
    if let Ok(hdrs) = auth_headers(&spec)
        && let Ok(r) = client.get(&settings_url).headers(hdrs).send().await
        && r.status().is_success()
        && let Ok(bytes) = r.bytes().await
        && let Ok(payload) = serde_json::from_slice::<FollowedSettingsPayload>(&bytes)
    {
        let ds_clone = Arc::clone(&ds);
        let _ =
            tokio::task::spawn_blocking(move || apply_followed_settings(&ds_clone, &payload)).await;
    }

    st.replication.metrics.with_dataset(local_ds, |m| {
        m.reseeds.fetch_add(1, Ordering::Relaxed);
    });
    let head_seq = ds.store.head_commit().seq;
    // Respawn the follower cleanly against the newly swapped dataset.
    let new_fh = spawn_or_replace(Arc::clone(st), local_ds.to_string(), spec);
    new_fh.note_contact(Some(manifest.commit.seq), None);
    new_fh.set_state(FollowerState::Following);
    Ok(head_seq)
}

/// Spawn (or replace) the background follower task for dataset `ds`.
pub fn spawn_or_replace(st: Arc<AppState>, ds: String, spec: ReplicaSpec) -> Arc<FollowerHandle> {
    // Stop any previous follower task for this dataset cleanly.
    if let Some(prev) = st.replication.followers.write().remove(&ds) {
        *prev.stopped.lock() = true;
        prev.wake.notify_one();
        if let Some(jh) = prev.task_handle.lock().take() {
            jh.abort();
        }
    }

    let initial_state = match st.lookup(&ds) {
        Lookup::Open(_) => FollowerState::CatchingUp,
        _ => FollowerState::Bootstrapping,
    };
    let handle = FollowerHandle::new(ds.clone(), spec, initial_state);
    st.replication
        .followers
        .write()
        .insert(ds.clone(), Arc::clone(&handle));

    let fh_task = Arc::clone(&handle);
    let jh = tokio::spawn(async move {
        run_follower(st, ds, fh_task).await;
    });
    *handle.task_handle.lock() = Some(jh);
    handle
}

/// Stop and remove a follower task cleanly (used by `promote` and `demote`).
pub fn stop_follower(st: &AppState, ds: &str) {
    if let Some(prev) = st.replication.followers.write().remove(ds) {
        *prev.stopped.lock() = true;
        prev.wake.notify_one();
        if let Some(jh) = prev.task_handle.lock().take() {
            jh.abort();
        }
    }
}

async fn sleep_or_wake(wake: &Notify, dur: Duration) {
    tokio::select! {
        () = tokio::time::sleep(dur) => {}
        () = wake.notified() => {}
    }
}

/// Main follower loop for one dataset.
async fn run_follower(st: Arc<AppState>, ds: String, fh: Arc<FollowerHandle>) {
    let mut backoff = Duration::from_secs(1);

    loop {
        if *fh.stopped.lock() {
            return;
        }
        if *fh.paused.lock() {
            fh.set_state(FollowerState::Paused);
            fh.wake.notified().await;
            continue;
        }
        if fh.state.read().is_diverged() {
            // Stay diverged until operator reseeds or stops the follower.
            fh.wake.notified().await;
            continue;
        }

        let spec = fh.spec.read().clone();
        let client = match build_client(&spec) {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("{e:#}");
                *fh.last_error.lock() = Some(msg);
                fh.set_state(FollowerState::Disconnected);
                st.replication.metrics.with_dataset(&ds, |m| {
                    m.errors_other.fetch_add(1, Ordering::Relaxed);
                });
                sleep_or_wake(&fh.wake, backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };

        // Ensure dataset exists locally; bootstrap if absent.
        let dataset = match st.lookup(&ds) {
            Lookup::Open(d) => {
                // Ensure durable role is Replica pointing at current spec.
                let desired = PrimaryRef {
                    url: spec.primary.clone(),
                    dataset: spec.primary_dataset(&ds).to_string(),
                };
                if d.store.role()
                    != (Role::Replica {
                        primary: desired.clone(),
                    })
                    && let Err(e) = d.store.set_primary_ref(desired)
                {
                    tracing::error!(
                        target: "sparkles::replication",
                        dataset = %ds,
                        error = %e,
                        "failed to persist replica role"
                    );
                }
                d
            }
            Lookup::Missing => {
                fh.set_state(FollowerState::Bootstrapping);
                match bootstrap_dataset(&st, &client, &spec, &ds).await {
                    Ok(d) => {
                        backoff = Duration::from_secs(1);
                        *fh.last_error.lock() = None;
                        fh.note_contact(Some(d.store.head_commit().seq), None);
                        fh.set_state(FollowerState::CatchingUp);
                        d
                    }
                    Err(e) => {
                        let msg = format!("bootstrap failed: {e:#}");
                        tracing::warn!(
                            target: "sparkles::replication",
                            dataset = %ds,
                            error = %msg,
                            "replica bootstrap attempt failed"
                        );
                        *fh.last_error.lock() = Some(msg);
                        st.replication.metrics.with_dataset(&ds, |m| {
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
        let follower_name = spec.name.clone();
        let url = format!(
            "{}/$/replication/{pds}/commits?after={local_head}&wait={}&bulkChanges={bulk_changes}&follower={follower_name}",
            spec.primary.trim_end_matches('/'),
            spec.wait_seconds,
        );

        let mut hdrs = match auth_headers(&spec) {
            Ok(h) => h,
            Err(e) => {
                let msg = format!("{e:#}");
                *fh.last_error.lock() = Some(msg);
                st.replication.metrics.with_dataset(&ds, |m| {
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

        let resp = match client.get(&url).headers(hdrs).send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("primary poll failed: {e}");
                *fh.last_error.lock() = Some(msg);
                st.replication.metrics.with_dataset(&ds, |m| {
                    m.errors_network.fetch_add(1, Ordering::Relaxed);
                });
                // Note: do NOT call `note_contact` here so `lastContactAgeMs` advances
                // monotonically toward `max_contact_age_ms` (R16).
                sleep_or_wake(&fh.wake, backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };

        let status = resp.status();
        let resp_headers = resp.headers().clone();

        // Auth failure (401/403).
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            let body = resp.text().await.unwrap_or_default();
            *fh.last_error.lock() = Some(format!("primary refused auth ({status}): {body}"));
            st.replication.metrics.with_dataset(&ds, |m| {
                m.errors_auth.fetch_add(1, Ordering::Relaxed);
            });
            sleep_or_wake(&fh.wake, backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }

        // 410 Gone (history-gone): catch up online via capture + adopt_generation.
        if status == reqwest::StatusCode::GONE {
            fh.note_contact(None, None);
            fh.set_state(FollowerState::CatchingUp);
            match catch_up_via_capture(&st, &client, &spec, &ds, &dataset).await {
                Ok(new_seq) => {
                    backoff = Duration::from_secs(1);
                    *fh.last_error.lock() = None;
                    fh.note_contact(Some(new_seq), None);
                    fh.set_state(FollowerState::Following);
                }
                Err(e) => {
                    *fh.last_error.lock() = Some(format!("410 catch-up failed: {e:#}"));
                    sleep_or_wake(&fh.wake, backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                }
            }
            continue;
        }

        // 409 Conflict: check for `lineage-mismatch` (automatic lineage following vs Diverged).
        if status == reqwest::StatusCode::CONFLICT {
            fh.note_contact(None, None);
            let body: serde_json::Value = resp
                .bytes()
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
                    let ds_c = Arc::clone(&dataset);
                    let adopt_res = tokio::task::spawn_blocking(move || {
                        ds_c.store.adopt_lineage(nid, &lineage)
                    })
                    .await;
                    match adopt_res {
                        Ok(Ok(())) => {
                            tracing::info!(
                                target: "sparkles::replication",
                                dataset = %ds,
                                new_dataset_id = %nid,
                                "replica adopted promoted primary lineage"
                            );
                            backoff = Duration::from_secs(1);
                            *fh.last_error.lock() = None;
                            continue;
                        }
                        Ok(Err(CoreError::Diverged(msg))) => {
                            tracing::error!(
                                target: "sparkles::replication",
                                dataset = %ds,
                                error = %msg,
                                "replica diverged from primary lineage; reseed required"
                            );
                            *fh.last_error.lock() = Some(msg.clone());
                            fh.set_state(FollowerState::Diverged(msg));
                            st.replication.metrics.with_dataset(&ds, |m| {
                                m.errors_diverged.fetch_add(1, Ordering::Relaxed);
                            });
                            continue;
                        }
                        Ok(Err(e)) => {
                            *fh.last_error.lock() = Some(format!("adopt_lineage failed: {e}"));
                        }
                        Err(e) => {
                            *fh.last_error.lock() = Some(format!("adopt_lineage task failed: {e}"));
                        }
                    }
                }
            } else if code == "ahead-of-primary" {
                let msg = format!("replica commit {local_head} is ahead of primary head: {body}");
                *fh.last_error.lock() = Some(msg.clone());
                fh.set_state(FollowerState::Diverged(msg));
                st.replication.metrics.with_dataset(&ds, |m| {
                    m.errors_diverged.fetch_add(1, Ordering::Relaxed);
                });
                continue;
            }
            sleep_or_wake(&fh.wake, backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }

        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            *fh.last_error.lock() = Some(format!("primary returned {status}: {body}"));
            st.replication.metrics.with_dataset(&ds, |m| {
                m.errors_network.fetch_add(1, Ordering::Relaxed);
            });
            sleep_or_wake(&fh.wake, backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }

        // Successful 200 OK from primary!
        backoff = Duration::from_secs(1);
        *fh.last_error.lock() = None;

        let remote_head = resp_headers
            .get(crate::http::history::SPARKLES_HEAD)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());
        let remote_next = resp_headers
            .get(SPARKLES_REPLICATION_NEXT)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());
        let remote_settings_tag = resp_headers
            .get(SPARKLES_SETTINGS_TAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let is_binary = resp_headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("application/rdf-patch+binary"));

        let body_bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => {
                *fh.last_error.lock() = Some(format!("reading primary stream body failed: {e}"));
                st.replication.metrics.with_dataset(&ds, |m| {
                    m.errors_network.fetch_add(1, Ordering::Relaxed);
                });
                sleep_or_wake(&fh.wake, backoff).await;
                continue;
            }
        };

        st.replication.metrics.with_dataset(&ds, |m| {
            m.bytes_received
                .fetch_add(body_bytes.len() as u64, Ordering::Relaxed);
        });

        // Sync followed settings whenever tag changed (R14a).
        if let Some(tag) = &remote_settings_tag
            && let Err(e) = sync_settings_if_changed(&client, &spec, &ds, &dataset, tag).await
        {
            tracing::warn!(
                target: "sparkles::replication",
                dataset = %ds,
                error = %e,
                "failed to sync followed settings from primary"
            );
        }

        if body_bytes.is_empty() {
            fh.note_contact(remote_head.or(remote_next), None);
            let cur = dataset.store.head_commit().seq;
            if remote_head.is_some_and(|h| h > cur) {
                fh.set_state(FollowerState::CatchingUp);
            } else {
                fh.set_state(FollowerState::Following);
            }
            continue;
        }

        let envelopes = match read_envelopes(&body_bytes[..], is_binary, local_id) {
            Ok(envs) => envs,
            Err(CoreError::Diverged(msg)) => {
                *fh.last_error.lock() = Some(msg.clone());
                fh.set_state(FollowerState::Diverged(msg));
                st.replication.metrics.with_dataset(&ds, |m| {
                    m.errors_diverged.fetch_add(1, Ordering::Relaxed);
                });
                continue;
            }
            Err(e) => {
                let msg = format!("decoding replication stream failed: {e}");
                *fh.last_error.lock() = Some(msg);
                st.replication.metrics.with_dataset(&ds, |m| {
                    m.errors_other.fetch_add(1, Ordering::Relaxed);
                });
                sleep_or_wake(&fh.wake, backoff).await;
                continue;
            }
        };

        let mut last_commit_ts: Option<i64> = None;
        let mut need_bulk_copy = false;
        let mut data_batch: Vec<ReplicationEnvelope> = Vec::new();
        let mut diverged = false;
        let mut stalled = false;

        let apply_batch_cap = spec.apply_batch.max(1);
        for env in envelopes {
            match &env.variant {
                EnvelopeVariant::DataCommit(rc) => {
                    last_commit_ts = Some(rc.commit.timestamp_ms);
                    data_batch.push(env);
                    if data_batch.len() >= apply_batch_cap {
                        let chunk = std::mem::take(&mut data_batch);
                        let count = chunk.len() as u64;
                        let ds_c = Arc::clone(&dataset);
                        match tokio::task::spawn_blocking(move || {
                            ds_c.store.apply_replicated_envelopes(&chunk)
                        })
                        .await
                        {
                            Ok(Ok(_)) => {
                                st.replication.metrics.with_dataset(&ds, |m| {
                                    m.commits_applied.fetch_add(count, Ordering::Relaxed);
                                });
                            }
                            Ok(Err(CoreError::Diverged(msg))) => {
                                *fh.last_error.lock() = Some(msg.clone());
                                fh.set_state(FollowerState::Diverged(msg));
                                st.replication.metrics.with_dataset(&ds, |m| {
                                    m.errors_diverged.fetch_add(1, Ordering::Relaxed);
                                });
                                diverged = true;
                                break;
                            }
                            Ok(Err(CoreError::StorageFull(msg))) => {
                                *fh.last_error.lock() = Some(msg.clone());
                                fh.set_state(FollowerState::Stalled(msg));
                                st.replication.metrics.with_dataset(&ds, |m| {
                                    m.errors_storage.fetch_add(1, Ordering::Relaxed);
                                });
                                stalled = true;
                                break;
                            }
                            Ok(Err(e)) => {
                                *fh.last_error.lock() = Some(format!("apply failed: {e}"));
                                st.replication.metrics.with_dataset(&ds, |m| {
                                    m.errors_other.fetch_add(1, Ordering::Relaxed);
                                });
                                break;
                            }
                            Err(e) => {
                                *fh.last_error.lock() = Some(format!("apply task failed: {e}"));
                                break;
                            }
                        }
                    }
                }
                EnvelopeVariant::BulkCopy { commit, .. } => {
                    last_commit_ts = Some(commit.timestamp_ms);
                    need_bulk_copy = true;
                    break;
                }
                EnvelopeVariant::SettingsUpdate { settings_tag, .. } => {
                    let _ =
                        sync_settings_if_changed(&client, &spec, &ds, &dataset, settings_tag).await;
                }
            }
        }

        if !diverged && !stalled && !data_batch.is_empty() {
            let count = data_batch.len() as u64;
            let ds_c = Arc::clone(&dataset);
            match tokio::task::spawn_blocking(move || {
                ds_c.store.apply_replicated_envelopes(&data_batch)
            })
            .await
            {
                Ok(Ok(_)) => {
                    st.replication.metrics.with_dataset(&ds, |m| {
                        m.commits_applied.fetch_add(count, Ordering::Relaxed);
                    });
                }
                Ok(Err(CoreError::Diverged(msg))) => {
                    *fh.last_error.lock() = Some(msg.clone());
                    fh.set_state(FollowerState::Diverged(msg));
                    st.replication.metrics.with_dataset(&ds, |m| {
                        m.errors_diverged.fetch_add(1, Ordering::Relaxed);
                    });
                    diverged = true;
                }
                Ok(Err(CoreError::StorageFull(msg))) => {
                    *fh.last_error.lock() = Some(msg.clone());
                    fh.set_state(FollowerState::Stalled(msg));
                    st.replication.metrics.with_dataset(&ds, |m| {
                        m.errors_storage.fetch_add(1, Ordering::Relaxed);
                    });
                    stalled = true;
                }
                Ok(Err(e)) => {
                    *fh.last_error.lock() = Some(format!("apply failed: {e}"));
                    st.replication.metrics.with_dataset(&ds, |m| {
                        m.errors_other.fetch_add(1, Ordering::Relaxed);
                    });
                }
                Err(e) => {
                    *fh.last_error.lock() = Some(format!("apply task failed: {e}"));
                }
            }
        }

        if diverged {
            continue;
        }
        if stalled {
            sleep_or_wake(&fh.wake, Duration::from_secs(30)).await;
            continue;
        }

        if need_bulk_copy {
            fh.set_state(FollowerState::CatchingUp);
            match catch_up_via_capture(&st, &client, &spec, &ds, &dataset).await {
                Ok(new_seq) => {
                    fh.note_contact(
                        Some(remote_head.unwrap_or(new_seq).max(new_seq)),
                        last_commit_ts,
                    );
                    fh.set_state(FollowerState::Following);
                }
                Err(e) => {
                    *fh.last_error.lock() = Some(format!("bulk copy catch-up failed: {e:#}"));
                    sleep_or_wake(&fh.wake, backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                }
            }
            continue;
        }

        fh.note_contact(remote_head.or(remote_next), last_commit_ts);
        let now_head = dataset.store.head_commit().seq;
        if remote_head.is_some_and(|h| h > now_head) {
            fh.set_state(FollowerState::CatchingUp);
        } else {
            fh.set_state(FollowerState::Following);
        }
    }
}
