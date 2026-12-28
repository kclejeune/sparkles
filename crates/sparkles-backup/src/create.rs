//! Creating a backup: plan the blobs, upload what the repository lacks, write the
//! manifest last.
//!
//! **Immutable and meta files** are cut into `pieceBytes` pieces. Each piece is read
//! from the captured handle and hashed; it is then reused without a request when the
//! parent manifest (the newest backup of the same dataset id) references its id,
//! checked with a `HEAD` when it is over 1 MiB (dedup across datasets and after an
//! interrupted run), and otherwise created with `PutMode::Create`, where "already
//! exists" is success.
//!
//! **Append-only files** (`wal.log`, `delta.vocab`, `commits.bin`) reuse the parent's
//! segments when the parent has the same dataset id and generation, the local file is
//! at least as long, and the local bytes hash to the parent's segment ids; the bytes
//! past the parent's end become new segments. Blobs are content-addressed, so matching
//! hashes are all reuse needs. A mismatch (a catalog restarted by repair, a hand-edited
//! file) or more than [`MAX_SEGMENTS`] segments stores the file from scratch.
//!
//! Pieces upload in order with `maxConcurrency` in flight (memory: that many pieces),
//! under the upload throttle. Cancellation is checked between requests and every
//! 8 MiB read. The manifest is created last, so a failed or cancelled backup leaves
//! only unreferenced blobs, which the next attempt reuses (or GC removes).

mod run;
use crate::blob::{self, Hasher};
use crate::error::{Code, Result};
use crate::layout::{self, MAX_SEGMENTS};
use crate::repo::{is_already_exists, is_not_found, read_only};
use crate::{
    BackupError, BackupSummary, BlobRef, CreateOptions, Ctl, Derived, FileEntry, LockKind,
    LockOperation, Manifest, ManifestCommit, ManifestDataset, ManifestStats, RepoType, Repository,
    ServerInfo, Source, TextDerived, lock,
};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use object_store::{ObjectStoreExt, PutMode, PutOptions, PutPayload};
use sparkles_core::store::{CapturedFile, FileKind, FileSource};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tracing::Instrument;

/// Pieces larger than this get a `HEAD` before they are sent.
const HEAD_ABOVE: u64 = 1 << 20;
/// Reads are split into chunks of this size, with a cancellation check between them.
const CHUNK: usize = 8 << 20;

/// How one file is stored.
struct FilePlan {
    chunker: Option<crate::chunking::Chunker>,
    /// the parent's segments this file starts with
    reused: Vec<BlobRef>,
    /// the whole-file hash when it was computed while checking the parent's segments
    /// (otherwise the uploaded pieces feed it)
    sha256: Option<String>,
    /// pieces to upload: (offset, length)
    pieces: Vec<(u64, u64)>,
}

/// One piece to upload.
#[derive(Clone, Copy)]
struct Unit {
    file: usize,
    off: u64,
    len: u64,
    /// feed the piece to the file's hasher
    feed: bool,
}

/// What happened to one piece.
struct Uploaded {
    unit: Unit,
    blob: BlobRef,
    /// stored bytes if this backup created the blob, `None` if it was there already
    created: Option<u64>,
    /// the plaintext, when the file hasher needs it
    plain: Option<Bytes>,
}

/// Counters of an upload (progress and the manifest's `stats`).
#[derive(Default)]
struct Tally {
    done_bytes: u64,
    new_blobs: u64,
    reused_blobs: u64,
    added_bytes: u64,
}

fn io_error(path: &str, e: std::io::Error) -> BackupError {
    if e.kind() == std::io::ErrorKind::UnexpectedEof {
        BackupError::internal(format!(
            "{path}: the file is shorter than captured (it changed during the backup)"
        ))
    } else {
        BackupError::internal(format!("reading {path}: {e}"))
    }
}

/// Read `[off, off + len)` of `f` in [`CHUNK`]s, checking `cancel` between them.
fn read_piece(f: &CapturedFile, off: u64, len: u64, cancel: &AtomicBool) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; len as usize];
    let mut pos = off;
    for chunk in buf.chunks_mut(CHUNK) {
        if cancel.load(Ordering::Relaxed) {
            return Err(BackupError::cancelled());
        }
        f.read_exact_at(pos, chunk)
            .map_err(|e| io_error(&f.path, e))?;
        pos += chunk.len() as u64;
    }
    Ok(buf)
}

/// Hash `f` over `[0, len)` in one pass: the ids of the segments ending at `ends`
/// (ascending, the last at most `len`), and the whole-file hash.
#[cfg(test)]
fn hash_segments(
    f: &CapturedFile,
    ends: &[u64],
    cancel: &AtomicBool,
) -> Result<(Vec<String>, String)> {
    hash_segments_secure(f, ends, cancel, &crate::security::Security::default())
}

fn hash_segments_secure(
    f: &CapturedFile,
    ends: &[u64],
    cancel: &AtomicBool,
    security: &crate::security::Security,
) -> Result<(Vec<String>, String)> {
    let mut whole = Hasher::new();
    let mut seg = security.id_hasher();
    let mut ids = Vec::with_capacity(ends.len());
    let mut next = ends.iter().copied().peekable();
    let mut buf = vec![0u8; CHUNK.min(f.len.max(1) as usize)];
    let mut pos = 0u64;
    while pos < f.len {
        if cancel.load(Ordering::Relaxed) {
            return Err(BackupError::cancelled());
        }
        let n = (buf.len() as u64).min(f.len - pos) as usize;
        f.read_exact_at(pos, &mut buf[..n])
            .map_err(|e| io_error(&f.path, e))?;
        whole.update(&buf[..n]);
        let mut at = 0usize;
        while at < n {
            let chunk_end = pos + n as u64;
            match next.peek() {
                Some(&end) if end <= chunk_end => {
                    let take = (end - (pos + at as u64)) as usize;
                    seg.update(&buf[at..at + take]);
                    ids.push(std::mem::replace(&mut seg, security.id_hasher()).finish());
                    at += take;
                    next.next();
                }
                _ => {
                    seg.update(&buf[at..n]);
                    at = n;
                }
            }
        }
        pos += n as u64;
    }
    // segments ending at the current position (empty ones)
    while next.next_if(|&e| e <= pos).is_some() {
        ids.push(std::mem::replace(&mut seg, security.id_hasher()).finish());
    }
    Ok((ids, whole.finish()))
}

/// The blob object of `plain` as a payload: an LZ4 frame if that saves at least 10 %,
/// else the plaintext itself behind the header (without copying it).
pub(crate) fn encode(plain: Bytes) -> PutPayload {
    use std::io::Write;
    let len = plain.len() as u64;
    if !plain.is_empty() {
        let mut enc = lz4_flex::frame::FrameEncoder::new(Vec::with_capacity(plain.len() / 2));
        // writing into a Vec cannot fail
        if enc.write_all(&plain).is_ok()
            && let Ok(frame) = enc.finish()
            && frame.len() * 10 <= plain.len() * 9
        {
            let header = Bytes::copy_from_slice(&blob::header(blob::Codec::Lz4, len));
            return PutPayload::from_iter([header, Bytes::from(frame)]);
        }
    }
    let header = Bytes::copy_from_slice(&blob::header(blob::Codec::Raw, len));
    PutPayload::from_iter([header, plain])
}

/// `uploading · 120 of 310 MB · 14 new blobs · 3 reused`
fn uploading(t: &Tally, total: u64) -> String {
    format!(
        "uploading · {} of {} MB · {} new {} · {} reused",
        mb(t.done_bytes),
        mb(total),
        t.new_blobs,
        if t.new_blobs == 1 { "blob" } else { "blobs" },
        t.reused_blobs
    )
}

/// The `MB` of progress messages.
fn mb(b: u64) -> String {
    let m = b as f64 / 1e6;
    if m < 10.0 {
        format!("{m:.1}")
    } else {
        format!("{m:.0}")
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| BackupError::internal(format!("a backup worker failed: {e}")))?
}

impl Repository {
    /// Back up `src` as `o.name`:
    /// 1. a shared lock; `409 backup-exists` if `backups/<name>.json` exists (an early
    ///    check; the final conditional create decides); `409 repository-read-only`;
    /// 2. plan: immutable files in `pieceBytes` pieces, reused when the parent manifest
    ///    (the newest backup of the same dataset id) has the id, else `HEAD` (pieces
    ///    over 1 MiB) and a `PutMode::Create` (`AlreadyExists` counts as success);
    ///    append-only files as the parent's segments plus new ones (from scratch when a
    ///    segment differs or there would be more than 64); meta files one blob each;
    ///    `o.extra` added as meta files;
    /// 3. upload with `maxConcurrency` requests in flight and the upload throttle,
    ///    checking `o.ctl` between requests and every 8 MiB; progress `0.05..0.95` by
    ///    bytes, message `uploading · 120 of 310 MB · 14 new blobs · 3 reused`;
    /// 4. `PUT backups/<name>.json` with `PutMode::Create` (`409 backup-exists` when a
    ///    concurrent writer took the name); progress `0.97`;
    /// 5. cache the manifest, release the lock, drop `src` (its lease).
    ///
    /// A failure or cancellation leaves no manifest, only unreferenced blobs.
    pub async fn create(&self, src: Source, o: &CreateOptions) -> Result<BackupSummary> {
        o.ctl.check()?;
        if self.config.readonly {
            return Err(read_only(&self.config.name));
        }
        if !layout::valid_backup_name(&o.name) {
            return Err(BackupError::new(
                Code::InvalidName,
                format!(
                    "invalid backup name {:?}: [A-Za-z0-9][A-Za-z0-9._-]{{0,63}}",
                    o.name
                ),
            ));
        }
        self.check_space(0, o.min_free_disk_bytes, false)?;
        let started = Instant::now();
        let created = crate::now_rfc3339();
        let guard = lock::acquire(self, LockKind::Shared, LockOperation::Create, &o.ctl).await?;
        let r = async {
            let security = self.sealing_security().await?;
            let (m, _lease) = self
                .prepare(src, o, started, created, &guard, &security)
                .await?;
            self.finish(m, o, &guard, &security).await
        }
        .await;
        if let Err(e) = guard.release().await {
            tracing::warn!(target: "sparkles::backup", "releasing a lock: {e}");
        }
        r
    }

    async fn prepare(
        &self,
        src: Source,
        o: &CreateOptions,
        started: Instant,
        created: String,
        guard: &lock::LockGuard,
        security: &crate::security::Security,
    ) -> Result<(Manifest, sparkles_core::store::LeaseGuard)> {
        let ctl = &o.ctl;
        let until = self.retention_deadline(guard)?;
        let key = layout::manifest_key(&o.name);
        match self.store.head(&key).await {
            Ok(_) => return Err(exists(&o.name)),
            Err(e) if is_not_found(&e) => {}
            Err(e) => return Err(e.into()),
        }
        ctl.report(0.05, "planning");
        // the lease is dropped once the manifest is written (or on failure)
        let Source {
            retained,
            dataset_id,
            commit,
            generation,
            index_format,
            index_features,
            files,
            lease,
            in_memory,
            branch,
            next_ordinal,
            branches_omitted,
            definitions,
            ..
        } = src;
        let mut files = files;
        // the managed definitions were captured with the data; each is one meta blob,
        // and its entry names its kind and file version
        sparkles_core::store::definitions::check_all(&definitions).map_err(|e| {
            BackupError::new(
                Code::InvalidRequest,
                format!("a view definition cannot be backed up: {e}"),
            )
        })?;
        let mut defined = std::collections::HashMap::new();
        for d in definitions {
            if files.iter().any(|f| f.path == d.path) {
                return Err(BackupError::internal(format!(
                    "duplicate captured definition {:?}",
                    d.path
                )));
            }
            defined.insert(
                d.path.clone(),
                crate::DefinitionRef {
                    kind: d.kind.to_string(),
                    format: d.format,
                    required: true,
                },
            );
            files.push(CapturedFile {
                path: d.path,
                kind: FileKind::Meta,
                len: d.bytes.len() as u64,
                src: FileSource::Bytes(d.bytes),
            });
        }
        for (path, content) in &o.extra {
            // the control checkpoint is rendered by the capture alone (spec C26 §7.3)
            if !(layout::ROOT_FILES.contains(&path.as_str())
                || crate::dataset_config::included(path))
                || path == sparkles_core::control::CHECKPOINT_FILE
                || path == sparkles_core::store::INDEX_SETTINGS_FILE
                || path == sparkles_core::jobs::FILE
            {
                return Err(BackupError::new(
                    Code::InvalidRequest,
                    format!("{path:?} cannot be added to a backup"),
                ));
            }
            files.retain(|f| &f.path != path);
            files.push(CapturedFile {
                path: path.clone(),
                kind: FileKind::Meta,
                len: content.len() as u64,
                src: FileSource::Bytes(Arc::from(content.as_slice())),
            });
        }
        crate::dataset_config::check_capture(&files)?;
        let mut paths = HashSet::new();
        for f in &files {
            let allowed = (!retained.is_empty()
                && (f.path == "history.json" || crate::history::text_settings(&f.path)))
                || layout::valid_backup_path(&f.path)
                || defined.contains_key(&f.path);
            if !allowed || !paths.insert(f.path.as_str()) {
                return Err(BackupError::internal(format!(
                    "captured file {:?} cannot be backed up",
                    f.path
                )));
            }
        }
        let files = Arc::new(files);
        let piece = self.marker.piece_bytes;
        let gear = self
            .marker
            .chunking
            .as_ref()
            .map(|_| crate::chunking::gear(self.id(), security).map(Arc::new))
            .transpose()?;

        // plan
        let span = tracing::info_span!("backup.plan", sparkles.repository = %self.config.name,
            sparkles.backup.name = %o.name, files = files.len(), reused = tracing::field::Empty);
        let (parent, plans) = async {
            let mut ms = self.manifests().await?;
            ms.retain(|m| {
                m.dataset.id == dataset_id
                    && m.encryption
                        .as_ref()
                        .and_then(|e| e.get("epoch"))
                        .and_then(|e| e.as_u64())
                        == security.epoch().map(u64::from)
            });
            crate::repo::sort_newest_first(&mut ms);
            let mut parent = None;
            for m in ms {
                ctl.check()?;
                match crate::manifest::validate_for_repo(
                    &m,
                    &self.marker,
                    std::slice::from_ref(&index_format),
                    ctl,
                ) {
                    Ok(()) => {
                        parent = Some(m);
                        break;
                    }
                    Err(e) if e.is_cancelled() => return Err(e),
                    Err(_) => continue,
                }
            }
            let mut append = std::collections::HashMap::new();
            if let Some(p) = parent.as_ref().filter(|p| p.generation == generation) {
                for entry in &p.files {
                    ctl.check()?;
                    if entry.kind == FileKind::Append {
                        append.insert(entry.path.as_str(), entry);
                    }
                }
            }
            let mut plans = Vec::with_capacity(files.len());
            for (i, f) in files.iter().enumerate() {
                ctl.check()?;
                let prior = append.get(f.path.as_str()).copied();
                let plan = match (f.kind, prior) {
                    (FileKind::Append, Some(prior)) if prior.size > 0 && prior.size <= f.len => {
                        self.plan_append(&files, i, prior, piece, ctl, security)
                            .await?
                    }
                    _ if gear.is_some() && crate::chunking::eligible(&f.path, f.kind) => {
                        let files = files.clone();
                        let gear = gear.as_ref().expect("chunking is configured").clone();
                        let cancel = ctl.cancel.clone();
                        FilePlan {
                            chunker: Some(crate::chunking::Chunker::FastCdc2016),
                            reused: Vec::new(),
                            sha256: None,
                            pieces: blocking(move || {
                                crate::chunking::pieces(&files[i], &gear, &cancel)
                            })
                            .await?,
                        }
                    }
                    _ => FilePlan {
                        chunker: None,
                        reused: Vec::new(),
                        sha256: None,
                        pieces: blob::pieces(f.len, piece).collect(),
                    },
                };
                plans.push(plan);
            }
            Ok::<_, BackupError>((parent, plans))
        }
        .instrument(span.clone())
        .await?;
        let reused_segments: usize = plans.iter().map(|p| p.reused.len()).sum();
        span.record("reused", reused_segments);

        // upload
        let parent_ids: Arc<HashSet<String>> = Arc::new(
            parent
                .iter()
                .flat_map(|p| {
                    p.files
                        .iter()
                        .flat_map(|f| f.blobs.iter().map(|b| b.id.clone()))
                })
                .collect(),
        );
        let units: Vec<Unit> = plans
            .iter()
            .enumerate()
            .flat_map(|(i, p)| {
                let feed = p.sha256.is_none();
                p.pieces.iter().map(move |&(off, len)| Unit {
                    file: i,
                    off,
                    len,
                    feed,
                })
            })
            .collect();
        let total: u64 = files.iter().map(|f| f.len).sum();
        let mut tally = Tally {
            reused_blobs: reused_segments as u64,
            done_bytes: plans
                .iter()
                .map(|p| p.reused.iter().map(|b| b.size).sum::<u64>())
                .sum(),
            ..Default::default()
        };
        let mut hashers: Vec<Option<Hasher>> = plans
            .iter()
            .map(|p| p.sha256.is_none().then(Hasher::new))
            .collect();
        let mut blobs: Vec<Vec<BlobRef>> = plans.iter().map(|p| p.reused.clone()).collect();
        let seen = Arc::new(Mutex::new(HashSet::new()));
        let span = tracing::info_span!("backup.upload", sparkles.repository = %self.config.name,
            sparkles.backup.name = %o.name, bytes = tracing::field::Empty,
            blobs = tracing::field::Empty);
        async {
            let mut results = futures::stream::iter(units)
                .map(|u| {
                    let known = (parent_ids.clone(), seen.clone());
                    self.upload_unit(files.clone(), u, known, o, until, security.clone())
                })
                .buffered(self.config.concurrency());
            while let Some(up) = results.try_next().await? {
                if let (Some(h), Some(p)) = (&mut hashers[up.unit.file], &up.plain) {
                    h.update(p);
                }
                blobs[up.unit.file].push(up.blob);
                tally.done_bytes += up.unit.len;
                match up.created {
                    Some(stored) => {
                        tally.new_blobs += 1;
                        tally.added_bytes += stored;
                    }
                    None => tally.reused_blobs += 1,
                }
                let frac = if total == 0 {
                    1.0
                } else {
                    tally.done_bytes as f64 / total as f64
                };
                ctl.report(0.05 + 0.9 * frac as f32, &uploading(&tally, total));
            }
            Ok::<_, BackupError>(())
        }
        .instrument(span.clone())
        .await?;
        span.record("bytes", tally.added_bytes);
        span.record("blobs", tally.new_blobs);

        // manifest
        let entries: Vec<FileEntry> = files
            .iter()
            .zip(plans)
            .zip(hashers)
            .zip(blobs)
            .map(|(((f, plan), hasher), blobs)| FileEntry {
                path: f.path.clone(),
                kind: f.kind,
                size: f.len,
                sha256: plan
                    .sha256
                    .or_else(|| hasher.map(Hasher::finish))
                    .unwrap_or_default(),
                blobs,
                chunker: plan.chunker,
                definition: defined.get(&f.path).cloned(),
            })
            .collect();
        let has_text = entries.iter().any(|e| e.path == "text.json");
        let mut requires = Vec::new();
        if files
            .iter()
            .any(|f| crate::dataset_config::included(&f.path))
        {
            requires.push(crate::dataset_config::FEATURE.into());
        }
        if crate::manifest::generated(&entries) {
            requires.push(crate::manifest::GENERATION.into());
        }
        if entries.iter().any(|entry| entry.chunker.is_some()) {
            requires.push(crate::chunking::FEATURE.to_string());
        }
        if !defined.is_empty() {
            requires.push("definitions".to_string());
        }
        if entries
            .iter()
            .any(|entry| layout::imported_configuration_history_path(&entry.path))
        {
            requires.push("evidence-configuration-history/2".to_string());
        } else if entries
            .iter()
            .any(|entry| layout::configuration_history_path(&entry.path))
        {
            requires.push("evidence-configuration-history/1".to_string());
        }
        // a backup that holds the control checkpoint or the jobs settings needs a reader
        // that restores the control keyspace (spec C26 §7.3)
        if entries.iter().any(|entry| {
            entry.path == sparkles_core::control::CHECKPOINT_FILE
                || entry.path == sparkles_core::jobs::FILE
        }) {
            requires.push("control/1".to_string());
        }
        if !retained.is_empty() {
            requires.push(crate::history::FEATURE.into());
            if entries
                .iter()
                .any(|entry| crate::history::text_settings(&entry.path))
            {
                requires.push(crate::history::TEXT_FEATURE.into());
            }
        }
        if index_format == 7
            || (!retained.is_empty()
                && files
                    .iter()
                    .filter(|f| f.path.ends_with("/meta.json"))
                    .map(|f| {
                        Source::read_file(f).and_then(|bytes| {
                            Ok(
                                sparkles_core::builder::index_meta_version(&bytes, "backup index")?
                                    == 7,
                            )
                        })
                    })
                    .collect::<Result<Vec<_>>>()?
                    .contains(&true))
        {
            requires.push("delta-runs/1".into());
        }
        let manifest = Manifest {
            members: Vec::new(),
            retained,
            format: crate::manifest::manifest_format(branch.as_ref().map(|b| b.name.as_str())),
            kind: layout::MANIFEST_KIND.to_string(),
            name: o.name.clone(),
            id: uuid::Uuid::new_v4(),
            repository_id: self.marker.id,
            dataset: ManifestDataset {
                next_ordinal: Some(next_ordinal),
                branch,
                name: o.dataset_name.clone(),
                id: dataset_id,
                kind: if in_memory { "mem" } else { "persistent" }.to_string(),
            },
            commit: ManifestCommit::from(&commit),
            generation,
            index_format,
            index_features,
            created,
            completed: crate::now_rfc3339(),
            millis: started.elapsed().as_millis() as u64,
            server: ServerInfo {
                version: env!("CARGO_PKG_VERSION").to_string(),
            },
            parent: parent.as_ref().map(|p| p.name.clone()),
            policy: o.policy.as_ref().map(|p| p.0.clone()),
            run: o.policy.as_ref().map(|p| p.1.clone()),
            note: o.note.clone(),
            stats: ManifestStats {
                logical_bytes: total,
                added_bytes: tally.added_bytes,
                files: entries.len() as u64,
                blobs: entries.iter().map(|e| e.blobs.len() as u64).sum(),
                new_blobs: tally.new_blobs,
                reused_blobs: tally.reused_blobs,
            },
            files: entries,
            derived: Derived {
                text: has_text.then_some(TextDerived {
                    rebuild_on_restore: true,
                }),
            },
            encryption: security.manifest_encryption(),
            branches_omitted,
            requires,
        };
        // A newly built manifest must satisfy the same closure checks as a
        // restore, even when no incremental parent was selected.
        crate::manifest::validate_for_repo(
            &manifest,
            &self.marker,
            sparkles_core::formats::READABLE_INDEX_FORMATS,
            ctl,
        )?;
        if matches!(manifest.index_format, 6 | 7) || !manifest.retained.is_empty() {
            let summaries = crate::history::captured_summaries(&files, || ctl.check())?;
            let mut inventory = crate::manifest::generation_files(&manifest, ctl)?;
            for generation in crate::manifest::index_generations(&manifest) {
                ctl.check()?;
                let entries = inventory.remove(generation).unwrap_or_default();
                let path = format!("{generation}/meta.json");
                let f = summaries
                    .get(path.as_str())
                    .filter(|f| f.len <= 64 << 20)
                    .ok_or_else(|| BackupError::invalid_backup("files", &path))?;
                if !manifest.retained.is_empty() {
                    crate::history::check_sets(&summaries, generation, Some(&entries), || {
                        ctl.check()
                    })?;
                }
                crate::manifest::check_generation(
                    &manifest,
                    generation,
                    &Source::read_file(f)?,
                    entries,
                    ctl,
                )?;
            }
        }
        // A retained descriptor can still read bytes changed in place after
        // capture. A content-addressed configuration generation whose uploaded
        // digest no longer matches its name would make restore refuse the backup.
        if let Some(entry) = manifest
            .files
            .iter()
            .find(|entry| !crate::manifest::generation_name_matches(&entry.path, &entry.sha256))
        {
            return Err(BackupError::internal(format!(
                "{} changed after its capture",
                entry.path
            )));
        }
        Ok((manifest, lease))
    }

    async fn finish(
        &self,
        manifest: Manifest,
        o: &CreateOptions,
        guard: &lock::LockGuard,
        security: &crate::security::Security,
    ) -> Result<BackupSummary> {
        let ctl = &o.ctl;
        ctl.check()?;
        ctl.report(0.97, "writing the manifest");
        let (body, cache) = crate::manifest::encode(&manifest, security, ctl)?;
        let size = body.content_length() as u64;
        let span = tracing::info_span!("backup.manifest", sparkles.repository = %self.config.name,
            sparkles.backup.name = %o.name);
        let e_tag = async {
            match self
                .publish_manifest(
                    &manifest,
                    body,
                    ctl,
                    guard,
                    o.min_free_disk_bytes.unwrap_or(0),
                )
                .await?
            {
                Some(put) => Ok(put.e_tag),
                None => {
                    // ours after a retried request, or a concurrent writer's
                    match self.manifest(&o.name).await {
                        Ok(m) if m.id == manifest.id => Ok(None),
                        _ => Err(exists(&o.name)),
                    }
                }
            }
        }
        .instrument(span)
        .await?;
        if let (Some(tag), Some(body)) = (&e_tag, cache) {
            if security.encrypted() {
                self.cache.put_sealed(&o.name, tag, size, &body);
            } else {
                self.cache.put(&o.name, tag, size, &manifest);
            }
        }

        tracing::info!(
            target: "sparkles::backup",
            repository = %self.config.name,
            backup = %o.name,
            dataset = %manifest.dataset.name,
            seq = manifest.commit.seq,
            logical_bytes = manifest.stats.logical_bytes,
            added_bytes = manifest.stats.added_bytes,
            new_blobs = manifest.stats.new_blobs,
            reused_blobs = manifest.stats.reused_blobs,
            millis = manifest.millis,
            "backup created"
        );
        Ok(manifest.summary(&self.config.name))
    }

    /// The plan of append-only file `i` whose parent entry is `prior` (with
    /// `0 < prior.size <= len`): the parent's segments plus new ones if every segment
    /// matches and there are at most [`MAX_SEGMENTS`] in all, else from scratch.
    async fn plan_append(
        &self,
        files: &Arc<Vec<CapturedFile>>,
        i: usize,
        prior: &FileEntry,
        piece: u64,
        ctl: &Ctl,
        security: &crate::security::Security,
    ) -> Result<FilePlan> {
        let f = &files[i];
        let scratch = || FilePlan {
            chunker: None,
            reused: Vec::new(),
            sha256: None,
            pieces: blob::pieces(f.len, piece).collect(),
        };
        let x = prior.size;
        let new: Vec<(u64, u64)> = if f.len > x {
            blob::pieces(f.len - x, piece)
                .map(|(off, len)| (x + off, len))
                .collect()
        } else {
            Vec::new()
        };
        if prior.blobs.len() + new.len() > MAX_SEGMENTS {
            return Ok(scratch());
        }
        let ends: Vec<u64> = prior
            .blobs
            .iter()
            .scan(0u64, |end, b| {
                *end += b.size;
                Some(*end)
            })
            .collect();
        if ends.last() != Some(&x) {
            // a parent entry whose blobs do not add up: do not trust it
            return Ok(scratch());
        }
        if self.has_object_lock() {
            for blob in &prior.blobs {
                ctl.check()?;
                match self.store.head(&layout::blob_key(&blob.id)).await {
                    Ok(_) => {}
                    Err(error) if is_not_found(&error) => return Ok(scratch()),
                    Err(error) => return Err(error.into()),
                }
            }
        }
        let (files2, cancel) = (files.clone(), ctl.cancel.clone());
        let security = security.clone();
        let (ids, whole) =
            blocking(move || hash_segments_secure(&files2[i], &ends, &cancel, &security)).await?;
        if ids
            .iter()
            .zip(&prior.blobs)
            .any(|(id, b)| id != layout::content_id(&b.id))
        {
            tracing::warn!(
                target: "sparkles::backup",
                repository = %self.config.name,
                file = %f.path,
                "the file differs from the parent backup's copy: stored from scratch"
            );
            return Ok(FilePlan {
                chunker: None,
                reused: Vec::new(),
                sha256: Some(whole),
                pieces: blob::pieces(f.len, piece).collect(),
            });
        }
        Ok(FilePlan {
            chunker: None,
            reused: prior.blobs.clone(),
            sha256: Some(whole),
            pieces: new,
        })
    }

    /// Hold local capacity across the object store's asynchronous write.
    pub(crate) fn reserve_object(
        &self,
        stored: u64,
        floor: u64,
    ) -> Result<Option<sparkles_core::disk::Reservation>> {
        Ok(match (self.config.kind, self.config.path.as_deref()) {
            (RepoType::Fs, Some(path)) => Some(
                sparkles_core::disk::Reservation::new(std::path::Path::new(path), floor, stored)
                    .map_err(|e| match e {
                        sparkles_core::Error::StorageFull(msg) => BackupError::new(
                            Code::InsufficientStorage,
                            format!("repository {}: {msg}", self.config.name),
                        ),
                        other => other.into(),
                    })?,
            ),
            _ => None,
        })
    }

    /// `fs` repositories: `507 insufficient-storage` unless writing `need` more bytes
    /// leaves `reserve` free on the repository's file system (`cached`: a measurement
    /// up to a second old will do).
    pub fn check_space(&self, need: u64, reserve: Option<u64>, cached: bool) -> Result<()> {
        let (RepoType::Fs, Some(path)) = (self.config.kind, self.config.path.as_deref()) else {
            return Ok(());
        };
        let reserve = reserve.unwrap_or(0);
        match sparkles_core::disk::check_reserve(std::path::Path::new(path), reserve, need, cached)
        {
            Ok(()) => Ok(()),
            Err(sparkles_core::Error::StorageFull(msg)) => Err(BackupError::new(
                Code::InsufficientStorage,
                format!(
                    "repository {}: {msg}{}",
                    self.config.name,
                    if reserve > 0 {
                        " (--min-free-disk-mb)"
                    } else {
                        ""
                    }
                ),
            )),
            Err(e) => Err(e.into()),
        }
    }

    /// Read, hash and (unless it is known to exist) upload one piece: `known` holds
    /// the parent's blob ids and those this backup handled already.
    async fn upload_unit(
        &self,
        files: Arc<Vec<CapturedFile>>,
        unit: Unit,
        known: (Arc<HashSet<String>>, Arc<Mutex<HashSet<String>>>),
        options: &CreateOptions,
        until: Option<chrono::DateTime<chrono::Utc>>,
        security: crate::security::Security,
    ) -> Result<Uploaded> {
        let (parent_ids, seen) = known;
        let ctl = &options.ctl;
        ctl.check()?;
        let cancel = ctl.cancel.clone();
        let hasher = security.clone();
        let (plain, id) = blocking(move || {
            let plain = read_piece(&files[unit.file], unit.off, unit.len, &cancel)?;
            let id = hasher.blob_id(&plain);
            Ok((Bytes::from(plain), id))
        })
        .await?;
        // A published parent pins its address throughout this shared lease.
        let id = if parent_ids.contains(&id) {
            id
        } else {
            self.writable_blob_id(id).await?
        };
        let blob = BlobRef {
            id: id.clone(),
            size: unit.len,
        };
        let done = |created: Option<u64>, plain: Bytes| Uploaded {
            unit,
            blob: blob.clone(),
            created,
            plain: unit.feed.then_some(plain),
        };
        // known: referenced by the parent, or already handled by this backup
        if (until.is_none() && parent_ids.contains(&id)) || !seen.lock().unwrap().insert(id.clone())
        {
            return Ok(done(None, plain));
        }
        let key = layout::blob_key(&id);
        let single = self.single_writer();
        if unit.len > HEAD_ABOVE || single || until.is_some() {
            ctl.check()?;
            match self.store.head(&key).await {
                Ok(_) => return Ok(done(None, plain)),
                Err(e) if is_not_found(&e) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let p2 = plain.clone();
        let payload = blocking(move || security.encode(p2)).await?;
        let stored = payload.content_length() as u64;
        self.upload.take(stored, ctl).await?;
        let _reservation = self.reserve_object(stored, options.min_free_disk_bytes.unwrap_or(0))?;
        ctl.check()?;
        if self.marker.s3_policy.is_some() {
            return Ok(done(
                self.create_object_until(&key, payload, until)
                    .await?
                    .map(|_| stored),
                plain,
            ));
        }
        if single {
            self.store.put(&key, payload).await?;
            return Ok(done(Some(stored), plain));
        }
        match self
            .store
            .put_opts(&key, payload.clone(), PutOptions::from(PutMode::Create))
            .await
        {
            Ok(_) => Ok(done(Some(stored), plain)),
            Err(e) if is_already_exists(&e) => Ok(done(None, plain)),
            Err(object_store::Error::NotImplemented { .. }) => {
                self.no_conditional_writes();
                self.store.put(&key, payload).await?;
                Ok(done(Some(stored), plain))
            }
            Err(e) => Err(e.into()),
        }
    }
}

fn exists(name: &str) -> BackupError {
    BackupError::new(Code::BackupExists, format!("backup {name} already exists"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(bytes: &[u8]) -> CapturedFile {
        CapturedFile {
            path: "gen-0001/wal.log".into(),
            kind: FileKind::Append,
            len: bytes.len() as u64,
            src: FileSource::Bytes(Arc::from(bytes)),
        }
    }

    #[test]
    fn segment_hashes_follow_the_boundaries() {
        let data: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        let f = file(&data);
        let no = AtomicBool::new(false);
        let (ids, whole) = hash_segments(&f, &[10, 300, 1000], &no).unwrap();
        assert_eq!(
            ids,
            [
                blob::blob_id(&data[..10]),
                blob::blob_id(&data[10..300]),
                blob::blob_id(&data[300..])
            ]
        );
        assert_eq!(whole, blob::blob_id(&data));
        // boundaries short of the end
        let (ids, _) = hash_segments(&f, &[500], &no).unwrap();
        assert_eq!(ids, [blob::blob_id(&data[..500])]);
        let (ids, whole) = hash_segments(&file(b""), &[0], &no).unwrap();
        assert_eq!(ids, [blob::blob_id(b"")]);
        assert_eq!(whole, blob::blob_id(b""));
        assert!(
            hash_segments(&f, &[10], &AtomicBool::new(true))
                .unwrap_err()
                .is_cancelled()
        );
    }

    #[test]
    fn payloads_are_blob_objects() {
        for plain in [
            Bytes::from("ex:p ex:o . ".repeat(1000)),
            Bytes::from(
                (0..4096u32)
                    .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
                    .collect::<Vec<_>>(),
            ),
            Bytes::new(),
        ] {
            let id = blob::blob_id(&plain);
            let stored: Vec<u8> = encode(plain.clone()).into_iter().flatten().collect();
            assert_eq!(
                blob::decode(&stored, &id, plain.len() as u64).unwrap(),
                plain
            );
            assert_eq!(stored, blob::encode_with_id(&plain, id, true).bytes);
        }
    }

    #[test]
    fn pieces_are_read_whole() {
        let data: Vec<u8> = (0..100u8).collect();
        let f = file(&data);
        let no = AtomicBool::new(false);
        assert_eq!(read_piece(&f, 10, 20, &no).unwrap(), &data[10..30]);
        assert!(read_piece(&f, 90, 20, &no).is_err());
        assert_eq!(mb(120_400_000), "120");
        assert_eq!(mb(1_234_567), "1.2");
        let t = |new_blobs| Tally {
            done_bytes: 1_234_567,
            new_blobs,
            reused_blobs: 3,
            added_bytes: 0,
        };
        assert_eq!(
            uploading(&t(1), 120_400_000),
            "uploading · 1.2 of 120 MB · 1 new blob · 3 reused"
        );
        assert_eq!(
            uploading(&t(14), 120_400_000),
            "uploading · 1.2 of 120 MB · 14 new blobs · 3 reused"
        );
    }
}
