//! Restoring a backup into a directory, and the offline directory swap.
//!
//! A manifest and its blobs come from storage someone else may control. Before anything
//! is written the manifest is validated (`manifest::validate`); paths are joined only
//! after that, and every file is created with `create_new` inside the fresh restore
//! directory. Each blob is checked (header, length, SHA-256) before its bytes are
//! written, and each file's own SHA-256 after. The directory is published by the
//! caller with a rename, so a failed restore never leaves a partial database behind.

use crate::blob::Hasher;
use crate::error::Result;
use crate::layout::blob_key;
use crate::lock::{self, LockGuard};
use crate::manifest;
use crate::{
    BackupError, BackupVerify, Code, Ctl, Identity, LockKind, LockOperation, Manifest, Repository,
    RestoreOptions, RestoreRecord, RestoreReport, RestoreRepository, RestoreSource, VerifyOptions,
    VerifyStatus,
};
use futures::{StreamExt, TryStreamExt};
use object_store::{GetOptions, ObjectStore};
use serde_json::Value as J;
use sparkles_core::check::{CheckOptions, CheckReport, Status};
use sparkles_core::commit::ForkedFrom;
use sparkles_core::store::{ProcessLock, Store};
use sparkles_core::task::counted_bytes;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use uuid::Uuid;

/// A blob whose download does not verify is fetched again this many times.
const BLOB_RETRIES: usize = 2;
/// Cancellation is checked at least this often while a blob streams in.
const CANCEL_EVERY: usize = 8 << 20;

/// Why a restore failed, in the detail that verification at the `restore` level
/// reports (a missing or corrupt blob, a failed check) or as a plain error.
#[derive(Debug)]
pub(crate) enum Failure {
    /// a blob the manifest names does not exist
    Missing {
        id: String,
        path: String,
    },
    /// a blob does not decode to its length and id, also after the retries
    Corrupt {
        id: String,
        path: String,
    },
    /// the integrity check of the restored directory found errors
    Check {
        report: J,
    },
    Other(BackupError),
}

impl From<BackupError> for Failure {
    fn from(e: BackupError) -> Failure {
        Failure::Other(e)
    }
}

impl From<Failure> for BackupError {
    fn from(f: Failure) -> BackupError {
        match f {
            Failure::Missing { id, path } => {
                BackupError::internal(format!("missing blob {id} ({path})"))
                    .with("blob", id)
                    .with("path", path)
            }
            Failure::Corrupt { id, path } => {
                BackupError::internal(format!("checksum mismatch in blob {id} ({path})"))
                    .with("blob", id)
                    .with("path", path)
            }
            Failure::Check { report } => {
                BackupError::internal("the restored database fails its integrity check")
                    .with("check", report)
            }
            Failure::Other(e) => e,
        }
    }
}

impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Failure {
        Failure::Other(e.into())
    }
}

impl From<sparkles_core::Error> for Failure {
    fn from(e: sparkles_core::Error) -> Failure {
        Failure::Other(e.into())
    }
}

/// The message of a restored database whose retained history does not open.
pub(crate) const DOES_NOT_OPEN: &str =
    "the restored database does not open with its recorded history; use another backup";

/// Replace the staging directory `dir` with `.` in a check report, which a task's detail
/// shows. Only the paths and the diagnostic text change. `dir` is the absolute path the
/// check ran on, since a relative one such as `ok` also matches ordinary words.
fn hide_dir(report: &mut CheckReport, dir: &Path) {
    report.root = PathBuf::from(".");
    let dir = dir.display().to_string();
    let hide = |s: &mut String| *s = s.replace(&dir, ".");
    for c in &mut report.checks {
        hide(&mut c.summary);
        for i in &mut c.issues {
            hide(&mut i.message);
            if let Some(file) = &mut i.file {
                hide(file);
            }
        }
    }
}

/// Run blocking file work on Tokio's blocking pool.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> std::result::Result<T, Failure> + Send + 'static,
) -> std::result::Result<T, Failure> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| BackupError::internal(format!("restore worker: {e}")))?
}

enum Selection<'a> {
    Current(&'a str),
    #[cfg(feature = "s3")]
    Protected(&'a crate::ProtectedVersions),
}

#[derive(Default)]
struct Reader<'a> {
    security: crate::security::Security,
    versions: Option<&'a std::collections::BTreeMap<String, String>>,
}

/// The destination must be a plain directory or an absent child. Check
/// existing components before creating missing parents or opening a store.
pub fn check_directory(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(BackupError::new(
                    Code::InvalidRequest,
                    "backup and restore directories must not contain symbolic links. Use a real child directory under the volume mount",
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

impl Repository {
    /// Recover a dataset or run into a fresh staging directory using only
    /// the protected S3 versions in a trusted inventory. No current object
    /// is replaced. Publication follows the same rules as [Self::restore].
    #[cfg(feature = "s3")]
    pub async fn restore_protected(
        &self,
        versions: &crate::ProtectedVersions,
        tmp: &Path,
        o: &RestoreOptions,
    ) -> Result<RestoreReport> {
        Ok(self
            .restore_as(Selection::Protected(versions), tmp, o, None)
            .await?)
    }

    /// Restore backup `name` into `tmp`, which must not exist (the caller picks a
    /// sibling of the final location and publishes it by rename):
    /// 1. a shared lock (none for read-only repositories); `manifest::validate`;
    ///    `422 incompatible-format` unless `formats::READABLE_INDEX_FORMATS` holds `indexFormat`;
    ///    `507 insufficient-storage` unless the free space of `tmp`'s filesystem is at
    ///    least 1.1 × the logical size;
    /// 2. download every file (parallel, download throttle), verifying each blob's
    ///    length and SHA-256 before writing it (a mismatch is fetched again up to 2
    ///    times, then fails with `checksum mismatch in blob <id> (<path>)`), then each
    ///    file's own `sha256`; files are created with `create_new` inside `tmp` only;
    ///    definition files (`views/NAME/view.json`) are staged in directories created
    ///    there, must parse with the file version their entry names, and get a
    ///    `paused.json` with the reason `restored` (definitions of an unknown kind that
    ///    are not required are skipped);
    /// 3. the identity rule (`o.identity`, `o.id_in_use`, `o.in_place_head`;
    ///    `409 duplicate-dataset-id`), with `sparkles_core::commit::reidentify` for `new`;
    /// 4. fsync every file and directory; write `restore.json` ([`crate::RestoreRecord`]);
    /// 5. `sparkles_core::check` (quick or full per `o.check`; `Warning` is success);
    /// 6. open the store with `o.store_opts`: its head must be `commit.seq` and its
    ///    quad count `commit.quads` (`500 restore-mismatch`); close it.
    ///
    /// The identity rule: `auto` keeps the id unless `o.id_in_use` says a dataset has
    /// it (for an in-place restore, the replaced dataset counts), and then mints a new
    /// one. `keep` is refused (`409 duplicate-dataset-id`) when the id is in use, or, in
    /// place (`o.in_place_head` set), when the replaced dataset's head is ahead of the
    /// backup's commit; in place, a server passes `in_place_head` only for a replaced
    /// dataset with the backup's id or after checking no other dataset has it.
    ///
    /// Any failure (or cancellation, checked between requests) removes `tmp`.
    pub async fn restore(
        &self,
        name: &str,
        tmp: &Path,
        o: &RestoreOptions,
    ) -> Result<RestoreReport> {
        Ok(self
            .restore_as(Selection::Current(name), tmp, o, Some(false))
            .await?)
    }

    /// Restore a complete run into an absent or empty catalog directory.
    /// Nothing is published until all member checks and the catalog check pass.
    pub async fn restore_run(
        &self,
        name: &str,
        target: &Path,
        o: &RestoreOptions,
    ) -> Result<crate::BackupSummary> {
        Ok(self.restore_run_report(name, target, o).await?.backup)
    }

    /// Publish a whole run and return its restore checklist.
    pub async fn restore_run_report(
        &self,
        name: &str,
        target: &Path,
        o: &RestoreOptions,
    ) -> Result<RestoreReport> {
        let target = std::path::absolute(target)?;
        check_directory(&target)?;
        let parent = target
            .parent()
            .ok_or_else(|| BackupError::new(Code::InvalidRequest, "invalid data directory"))?;
        match std::fs::symlink_metadata(&target) {
            Ok(m) if m.is_dir() && std::fs::read_dir(&target)?.next().is_none() => {}
            Ok(_) => {
                return Err(BackupError::new(
                    Code::DatasetExists,
                    "restore requires an absent or empty data directory",
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir_all(parent)?,
            Err(e) => return Err(e.into()),
        }
        let stage = parent.join(format!(".restore-{}", Uuid::new_v4()));
        let report = self
            .restore_as(Selection::Current(name), &stage, o, Some(true))
            .await?;
        if let Err(e) = o
            .ctl
            .check()
            .and_then(|()| publish_child(&stage, &target, parent))
        {
            remove_dir(&stage);
            return Err(e);
        }
        Ok(report)
    }

    /// [`restore`](Self::restore), with the failure kept apart for verification and
    /// the lock taken for `op`.
    async fn restore_as(
        &self,
        selection: Selection<'_>,
        tmp: &Path,
        o: &RestoreOptions,
        run: Option<bool>,
    ) -> std::result::Result<RestoreReport, Failure> {
        let t0 = Instant::now();
        o.ctl.check()?;
        check_directory(tmp)?;
        // created first, so that everything written afterwards is inside it; an
        // existing directory is refused and left alone
        let op = if run.is_some() || !matches!(selection, Selection::Current(_)) {
            LockOperation::Restore
        } else {
            LockOperation::Verify
        };
        let builder = &mut std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(tmp).map_err(|e| {
            let msg = if e.kind() == std::io::ErrorKind::AlreadyExists {
                "the restore directory already exists"
            } else {
                "the restore directory cannot be created"
            };
            let cause = format!("{}: {e}", tmp.display());
            BackupError::caused(Code::InvalidRequest, msg, cause)
        })?;
        let r = match lock::acquire(self, LockKind::Shared, op, &o.ctl).await {
            Ok(lock) => {
                let r = self.restore_locked(selection, tmp, o, t0, &lock, run).await;
                let _ = lock.release().await;
                r
            }
            Err(e) => Err(e.into()),
        };
        if r.is_err() {
            let dir = tmp.to_path_buf();
            let _ = tokio::task::spawn_blocking(move || remove_dir(&dir)).await;
        }
        r
    }

    async fn restore_locked(
        &self,
        selection: Selection<'_>,
        tmp: &Path,
        o: &RestoreOptions,
        t0: Instant,
        lock: &LockGuard,
        run: Option<bool>,
    ) -> std::result::Result<RestoreReport, Failure> {
        let security = self.security().await?;
        security.check_read()?;
        let (m, versions) = match selection {
            Selection::Current(name) => (
                manifest::fetch_with_security(self, name, None, &security)
                    .await?
                    .0,
                None,
            ),
            #[cfg(feature = "s3")]
            Selection::Protected(pins) => {
                (pins.read(self, &security, &o.ctl).await?, Some(&pins.blobs))
            }
        };
        let reader = Reader { security, versions };
        manifest::validate_for_repo(
            &m,
            &self.marker,
            sparkles_core::formats::READABLE_INDEX_FORMATS,
            &o.ctl,
        )?;
        if run.is_some_and(|expected| expected != m.is_run()) {
            return Err(BackupError::new(
                Code::InvalidRequest,
                "use restore-server for a run and restore for a single dataset",
            )
            .into());
        }
        if !m.is_run() {
            return self.restore_dataset(m, tmp, o, &reader, lock, None).await;
        }
        if m.repository_id != self.id() || o.identity == Identity::New || o.in_place_head.is_some()
        {
            return Err(BackupError::invalid_backup(
                "run",
                "a run requires its original repository and dataset identities",
            )
            .into());
        }
        let space = reserve_restore_space(
            tmp,
            manifest::logical_size(&m),
            o.store_opts.min_free_disk_bytes.unwrap_or(0),
            "restoring server files",
        )?;
        let mut m = m;
        let members = std::mem::take(&mut m.members);
        // The server's own files are small beside its datasets.
        let own = o.ctl.part(0.0, 0.05);
        self.download(&m, tmp, &own, &reader, lock, space).await?;
        m.members = members;
        let (mut quarantined, provenance) = crate::run::check_download(tmp, &m)?;
        sync_tree(tmp)?;
        let paused = tmp.join("restore-paused");
        let databases = tmp.join("databases");
        std::fs::create_dir(&databases)?;
        let datasets = o.ctl.part(0.05, 1.0);
        let mut checks = serde_json::Map::new();
        let members = std::mem::take(&mut m.members);
        let total = members.len();
        for (i, ds) in members.into_iter().enumerate() {
            o.ctl.check()?;
            let path = databases.join(&ds.dataset.name);
            std::fs::create_dir(&path)?;
            let member_options = RestoreOptions {
                identity: Identity::Keep,
                ctl: datasets.step(i, total),
                ..o.clone()
            };
            let report = self
                .restore_dataset(ds, &path, &member_options, &reader, lock, Some(&paused))
                .await?;
            let name = &report.backup.dataset.name;
            quarantined.extend(
                report
                    .quarantined
                    .iter()
                    .map(|p| format!("databases/{name}/{p}")),
            );
            if paused
                .join("databases")
                .join(name)
                .join("vector.json")
                .try_exists()?
            {
                quarantined.push(format!("restore-paused/databases/{name}/vector.json"));
            }
            checks.insert(report.backup.dataset.name, report.check.unwrap_or_default());
        }
        if paused.try_exists()? {
            sync_tree(&paused)?;
        }
        sync_dir(&databases)?;
        sync_dir(tmp)?;
        lock.check_live().await?;
        o.ctl.report(1.0, "restored");
        Ok(RestoreReport {
            backup: m.summary(&self.config.name),
            quarantined,
            provenance,
            dataset_id: m.id,
            identity: "kept",
            forked_from: None,
            check: Some(J::Object(checks)),
            millis: t0.elapsed().as_millis() as u64,
        })
    }

    async fn restore_dataset(
        &self,
        mut m: Manifest,
        tmp: &Path,
        o: &RestoreOptions,
        reader: &Reader<'_>,
        lock: &LockGuard,
        paused: Option<&Path>,
    ) -> std::result::Result<RestoreReport, Failure> {
        let t0 = Instant::now();
        let name = &m.name;
        // definitions of an unknown kind that are not required are left out
        m.files = manifest::restored_files(&m);
        let keep = identity_rule(&m, o)?;
        let space = reserve_restore_space(
            tmp,
            manifest::logical_size(&m),
            o.store_opts.min_free_disk_bytes.unwrap_or(0),
            &format!("restoring {name}"),
        )?;
        o.ctl.report(0.02, "downloading");
        self.download(&m, tmp, &o.ctl, reader, lock, space).await?;
        // Check the original barrier before changing identity, including when
        // the caller skips the optional post-restore integrity check.
        let recorded = sparkles_core::commit::read_dataset_versions(tmp)?
            .ok_or_else(|| BackupError::invalid_backup("dataset.json", "missing reader barrier"))?
            .minimum_reader;
        let mut inventory = manifest::generation_files(&m, &o.ctl)?;
        for generation in manifest::index_generations(&m) {
            o.ctl.check()?;
            let path = tmp.join(generation).join("meta.json");
            if std::fs::metadata(&path)?.len() > 64 << 20 {
                return Err(BackupError::invalid_backup("files", "oversized meta.json").into());
            }
            let required = manifest::check_generation(
                &m,
                generation,
                &std::fs::read(path)?,
                inventory.remove(generation).unwrap_or_default(),
                &o.ctl,
            )?;
            manifest::check_reader(generation, recorded, required)?;
        }
        drop(inventory);
        o.ctl.check()?;

        let originals = match paused {
            Some(root) => root.join("databases").join(&m.dataset.name),
            None => tmp.join("restore-paused"),
        };
        let embeddings = crate::run::pause_embeddings(tmp, &originals)?;
        let source = ForkedFrom {
            id: m.dataset.id,
            seq: m.commit.seq,
        };
        let (dataset_id, forked_from) = if keep {
            (m.dataset.id, None)
        } else {
            (Uuid::new_v4(), Some(source))
        };
        let next_ordinal = m
            .dataset
            .next_ordinal
            .into_iter()
            .chain(m.dataset.branch.as_ref().map(|b| b.next_ordinal))
            .max()
            .filter(|n| *n > 1);
        let mut quarantined: Vec<_> = m
            .files
            .iter()
            .filter_map(|f| crate::dataset_config::paused(&f.path))
            .collect();
        if embeddings && paused.is_none() {
            quarantined.push("restore-paused/vector.json".into());
        }
        let record = RestoreRecord {
            quarantined: quarantined.clone(),
            restore_format: 1,
            repository: RestoreRepository {
                name: self.config.name.clone(),
                id: self.id(),
            },
            backup: m.name.clone(),
            source: RestoreSource {
                dataset_id: m.dataset.id,
                seq: m.commit.seq,
                name: m.dataset.name.clone(),
            },
            identity: if keep { "kept" } else { "new" }.to_string(),
            time: crate::now_rfc3339(),
        };
        {
            let dir = tmp.to_path_buf();
            let control = o.ctl.control();
            let configuration_v2 = m
                .requires
                .iter()
                .any(|feature| feature == "evidence-configuration-history/2");
            let configuration_required = configuration_v2
                || m.requires
                    .iter()
                    .any(|feature| feature == "evidence-configuration-history/1");
            let control_required = m.requires.iter().any(|feature| feature == "control/1");
            let (source, captured) = (m.dataset.id, m.commit.seq);
            let text_count = m
                .files
                .iter()
                .filter(|f| crate::history::text_settings(&f.path))
                .count();
            let opts = o.store_opts.clone();
            let cancel = o.ctl.cancel.clone();
            blocking(move || {
                if configuration_v2 {
                    sparkles_core::check::imported_configuration_history(&dir, &control)?;
                } else {
                    sparkles_core::check::configuration_history(
                        &dir,
                        configuration_required,
                        &control,
                    )?;
                }
                sparkles_core::control::check_restored(&dir, control_required, source, captured)?;
                // Reidentification drops derived references. Capture their names
                // first, and rebuild under the final identity before publication.
                let pins = if text_count == 0 {
                    Default::default()
                } else {
                    Store::backup_text_pins(&dir, source)?
                };
                if pins.len() != text_count {
                    return Err(BackupError::new(
                        Code::RestoreMismatch,
                        "snapshot text inventory mismatch",
                    )
                    .into());
                }
                if let Some(from) = forked_from {
                    if configuration_required {
                        sparkles_core::commit::reidentify_configuration_history(
                            &dir, dataset_id, from, &control,
                        )?;
                        sparkles_core::check::imported_configuration_history(&dir, &control)?;
                    } else {
                        sparkles_core::commit::reidentify(&dir, dataset_id, from)?;
                    }
                }
                if let Some(next) = next_ordinal {
                    sparkles_core::commit::reserve_branch_ordinals(&dir, dataset_id, next as u64)?;
                }
                if !pins.is_empty() {
                    let store = Store::open_for_restore_verification(&dir, opts, dataset_id)?;
                    let controls = sparkles_core::history::HistoryOptions {
                        cancel: Some(cancel),
                        deadline: None,
                    };
                    for (name, id) in pins {
                        let path = dir.join(format!("text-pin-{id}.json"));
                        let settings = std::fs::read(&path)?;
                        store.rebuild_snapshot_text_with(&name, &controls, Some(&settings))?;
                        std::fs::remove_file(path)?;
                    }
                }
                let mut f = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(dir.join("restore.json"))?;
                f.write_all(&serde_json::to_vec_pretty(&record).expect("serializes"))?;
                sync_tree(&dir)?;
                Ok(())
            })
            .await?;
        }
        o.ctl.check()?;

        let check = match o.check {
            crate::CheckLevel::None => None,
            level => {
                o.ctl.report(0.9, "checking");
                let dir = std::path::absolute(tmp)?;
                let quick = level == crate::CheckLevel::Quick;
                let report = blocking(move || {
                    let mut report = sparkles_core::check::check(&dir, &CheckOptions { quick })?;
                    hide_dir(&mut report, &dir);
                    Ok(report)
                })
                .await?;
                let json = serde_json::to_value(&report).expect("a check report serializes");
                if report.status == Status::Error {
                    return Err(Failure::Check { report: json });
                }
                Some(json)
            }
        };
        o.ctl.check()?;

        o.ctl.report(0.95, "opening");
        let (dir, opts) = (tmp.to_path_buf(), o.store_opts.clone());
        let retained = m.retained.clone();
        let (head, quads, id) = blocking(move || {
            let s = if retained.is_empty() {
                Store::open(&dir, opts)?
            } else {
                Store::open_for_restore_verification(&dir, opts, dataset_id)
                    .map_err(|e| BackupError::caused(Code::RestoreMismatch, DOES_NOT_OPEN, e))?
            };
            crate::history::check_restored(&s, &retained)?;
            let r = (s.head_commit().seq, s.snapshot().len(), s.dataset_id());
            drop(s);
            Ok(r)
        })
        .await?;
        if head != m.commit.seq || quads != m.commit.quads || id != dataset_id {
            return Err(BackupError::new(
                Code::RestoreMismatch,
                format!(
                    "the restored database has head {head}, {quads} quads and dataset id {id}; \
                     the backup has commit {}, {} quads and dataset id {dataset_id}",
                    m.commit.seq, m.commit.quads
                ),
            )
            .into());
        }
        lock.check_live().await?;
        o.ctl.report(1.0, "restored");
        Ok(RestoreReport {
            backup: m.summary(&self.config.name),
            quarantined,
            provenance: None,
            dataset_id,
            identity: if keep { "kept" } else { "new" },
            forked_from,
            check,
            millis: t0.elapsed().as_millis() as u64,
        })
    }

    /// Download every file of `m` into `dir` (which exists and is empty) and check the
    /// contents a manifest can only promise: each file's SHA-256, `CURRENT` naming the
    /// generation, and the generation's `commit.json` naming the dataset and a base
    /// commit no later than the backup's.
    async fn download(
        &self,
        m: &Manifest,
        dir: &Path,
        ctl: &Ctl,
        reader: &Reader<'_>,
        lock: &LockGuard,
        space: sparkles_core::disk::Reservation,
    ) -> std::result::Result<(), Failure> {
        // In-flight blocking writes may outlive a cancelled download.
        let space = Arc::new(std::sync::Mutex::new(space));
        // Every path was validated against its closed root, generation, history
        // or definition grammar before this unpublished directory is populated.
        let files: Arc<Vec<(PathBuf, File)>> = {
            let (dir, m) = (dir.to_path_buf(), m.clone());
            Arc::new(
                blocking(move || {
                    let mut out = Vec::with_capacity(m.files.len());
                    for f in &m.files {
                        // Never create an active path for a quarantined setting.
                        let paused = crate::dataset_config::paused(&f.path);
                        let path = paused.as_deref().unwrap_or(&f.path);
                        let p = if path.contains('/') {
                            // Nested directories, created here and never through a link.
                            sparkles_core::store::definitions::stage_file(&dir, path)
                                .map_err(|e| BackupError::invalid_backup("files", e))?
                        } else {
                            dir.join(&f.path)
                        };
                        let file = OpenOptions::new().write(true).create_new(true).open(&p)?;
                        out.push((p, file));
                    }
                    Ok(out)
                })
                .await?,
            )
        };
        let total = manifest::logical_size(m).max(1);
        let done = Arc::new(AtomicU64::new(0));
        let mut jobs = Vec::new();
        for (i, f) in m.files.iter().enumerate() {
            let mut off = 0;
            for b in &f.blobs {
                jobs.push((i, b.id.clone(), b.size, off, f.path.clone()));
                off += b.size;
            }
        }
        let concurrency = self.config.concurrency();
        let downloaded = lock
            .read_batches(jobs, concurrency, ctl)
            .err_into::<Failure>()
            .map_ok(|(i, id, size, off, path)| {
                let (files, done, space) = (files.clone(), done.clone(), space.clone());
                async move {
                    let version = reader
                        .versions
                        .map(|pins| {
                            pins.get(&id).ok_or_else(|| {
                                BackupError::invalid_backup("versions", "missing blob version")
                            })
                        })
                        .transpose()?;
                    let plain = self
                        .fetch_blob_version(&id, size, &path, ctl, &reader.security, version)
                        .await?;
                    if !plain.is_empty() {
                        blocking(move || {
                            write_at(&files[i].1, &plain, off)?;
                            space.lock().unwrap().written(plain.len() as u64);
                            Ok(())
                        })
                        .await?;
                    }
                    let d = done.fetch_add(size, Ordering::Relaxed) + size;
                    ctl.report(
                        0.02 + 0.85 * d as f32 / total as f32,
                        &counted_bytes("downloading", d, total),
                    );
                    Ok::<(), Failure>(())
                }
            })
            .try_buffer_unordered(concurrency)
            .try_collect::<()>()
            .await;
        ctl.check()?;
        lock.check_live().await?;
        downloaded?;

        let (m, dir) = (m.clone(), dir.to_path_buf());
        blocking(move || {
            let mut buf = vec![0u8; 1 << 20];
            for (i, (f, (p, file))) in m.files.iter().zip(files.iter()).enumerate() {
                file.sync_all()?;
                let mut h = Hasher::new();
                let mut r = File::open(p)?;
                loop {
                    let n = r.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    h.update(&buf[..n]);
                }
                if h.finish() != f.sha256 {
                    return Err(BackupError::invalid_backup(
                        &format!("files[{i}].sha256"),
                        format!("{} does not hash to its recorded SHA-256", f.path),
                    )
                    .into());
                }
            }
            if m.is_run() {
                return Ok(());
            }
            crate::dataset_config::check_download(&dir, &m.files)?;
            let policy = sparkles_core::store::INDEX_SETTINGS_FILE;
            if m.files.iter().any(|f| f.path == policy) {
                sparkles_core::formats::settings_from_slice::<sparkles_core::store::IndexSettings>(
                    policy,
                    &std::fs::read(dir.join(policy))?,
                )
                .map_err(|e| match e {
                    sparkles_core::Error::Unsupported(reason) => {
                        BackupError::new(Code::IncompatibleFormat, reason)
                    }
                    e => BackupError::invalid_backup(policy, e),
                })?;
            }
            sparkles_core::guard::quality::check_files(&dir).map_err(|e| match e {
                sparkles_core::Error::Unsupported(reason) => {
                    BackupError::new(Code::IncompatibleFormat, reason)
                }
                e => BackupError::invalid_backup("files", e),
            })?;
            // each definition is one this build reads, of the version its entry names,
            // and comes back paused until its principal and inputs are checked
            for (i, f) in m.files.iter().enumerate() {
                let Some(d) = &f.definition else { continue };
                let bytes = std::fs::read(dir.join(&f.path))?;
                if d.kind == sparkles_core::store::definitions::FAILED_VIEW {
                    sparkles_core::store::definitions::pause_failed_view(&dir, &f.path, &bytes)?;
                    continue;
                }
                let kind = sparkles_core::formats::definition_kind(&d.kind)
                    .expect("restored_files keeps known kinds");
                let found = sparkles_core::store::definitions::check(kind, &f.path, &bytes)
                    .map_err(|e| match e {
                        sparkles_core::Error::Unsupported(msg) => {
                            BackupError::new(Code::IncompatibleFormat, msg)
                        }
                        e => BackupError::invalid_backup(&format!("files[{i}]"), e),
                    })?;
                if found != d.format {
                    return Err(BackupError::invalid_backup(
                        &format!("files[{i}].definition.format"),
                        format!("{} has format {found}, not {}", f.path, d.format),
                    )
                    .into());
                }
                sparkles_core::store::definitions::pause(&dir, &f.path, "restored")?;
            }
            let current = std::fs::read(dir.join("CURRENT"))?;
            if String::from_utf8_lossy(&current).trim() != m.generation {
                return Err(BackupError::invalid_backup(
                    "CURRENT",
                    format!("does not name the generation {}", m.generation),
                )
                .into());
            }
            let cj = format!("{}/commit.json", m.generation);
            if let Ok(b) = std::fs::read(dir.join(&cj)) {
                let v: J =
                    serde_json::from_slice(&b).map_err(|e| BackupError::invalid_backup(&cj, e))?;
                let id = v["datasetId"]
                    .as_str()
                    .and_then(|s| Uuid::parse_str(s).ok());
                if id != Some(m.dataset.id) {
                    return Err(BackupError::invalid_backup(
                        &cj,
                        format!("does not belong to dataset {}", m.dataset.id),
                    )
                    .into());
                }
                if v["baseSeq"].as_u64().is_none_or(|s| s > m.commit.seq) {
                    return Err(BackupError::invalid_backup(
                        &cj,
                        format!(
                            "its base commit is missing or after commit {}",
                            m.commit.seq
                        ),
                    )
                    .into());
                }
            }
            Ok(())
        })
        .await
    }

    /// Download blob `id` of `size` plaintext bytes (of the file `path`) and check it,
    /// fetching it again up to [`BLOB_RETRIES`] times when it does not verify.
    pub(crate) async fn fetch_blob(
        &self,
        id: &str,
        size: u64,
        path: &str,
        ctl: &Ctl,
        security: &crate::security::Security,
    ) -> std::result::Result<Vec<u8>, Failure> {
        self.fetch_blob_version(id, size, path, ctl, security, None)
            .await
    }

    async fn fetch_blob_version(
        &self,
        id: &str,
        size: u64,
        path: &str,
        ctl: &Ctl,
        security: &crate::security::Security,
        version: Option<&String>,
    ) -> std::result::Result<Vec<u8>, Failure> {
        // the largest stored form of `size` bytes this build writes (an LZ4 frame is
        // kept only when smaller than the plaintext); anything bigger is not read
        let cap = security.blob_limit(size)?;
        let mut attempt = 0;
        loop {
            ctl.check()?;
            self.download.take(size, ctl).await?;
            let options = match version {
                #[cfg(feature = "s3")]
                Some(v) => {
                    let mut opts = crate::storage::RetentionHead::options();
                    opts.head = false;
                    opts.version = Some(v.clone());
                    opts
                }
                _ => GetOptions::default(),
            };
            let got = match self.store.get_opts(&blob_key(id), options).await {
                Ok(g) => g,
                Err(object_store::Error::NotFound { .. }) => {
                    return Err(Failure::Missing {
                        id: id.to_string(),
                        path: path.to_string(),
                    });
                }
                Err(e) => return Err(BackupError::from(e).into()),
            };
            #[cfg(feature = "s3")]
            if version.is_some() {
                self.protected_version(&got, version)?;
            }
            let result = if got.meta.size > cap {
                Err(BackupError::internal(format!(
                    "stored size {} is too large",
                    got.meta.size
                )))
            } else {
                let mut stream = got.into_stream();
                let mut buf = Vec::with_capacity(size.min(cap) as usize);
                let mut since = 0;
                let mut too_big = false;
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(BackupError::from)?;
                    if (buf.len() as u64).saturating_add(chunk.len() as u64) > cap {
                        too_big = true;
                        break;
                    }
                    buf.extend_from_slice(&chunk);
                    since += chunk.len();
                    if since >= CANCEL_EVERY {
                        since = 0;
                        ctl.check()?;
                    }
                }
                if too_big {
                    Err(BackupError::internal("stored size is too large"))
                } else {
                    security.decode(&buf, id, size)
                }
            };
            match result {
                Ok(plain) => return Ok(plain),
                Err(error) if error.code().leaves_blob_unjudged() => {
                    return Err(error.with("blob", id).with("path", path).into());
                }
                Err(why) if attempt < BLOB_RETRIES => {
                    attempt += 1;
                    tracing::warn!(
                        target: "sparkles::backup",
                        blob = id,
                        path,
                        attempt,
                        "blob did not verify ({why}); fetching it again"
                    );
                }
                Err(_) => {
                    return Err(Failure::Corrupt {
                        id: id.to_string(),
                        path: path.to_string(),
                    });
                }
            }
        }
    }

    /// Verify backup `name` at the `restore` level: a full restore into a fresh
    /// `verify-<uuid>` directory under `o.tmp_dir` (default: the system temp
    /// directory), `check` in full mode, head and quad count compared, then the
    /// directory is removed. Takes a shared lock for `verify`.
    ///
    /// A missing blob, a corrupt blob (after the retries) and a failed check or
    /// comparison are reported in the result (`status: error`; the first bad blob in
    /// `missing` or `corrupt`, the check report or the error body in `check`), not as an
    /// `Err`. A repository that cannot be read, a lock that cannot be taken, a missing
    /// backup (`404 no-such-backup`) and cancellation are errors. Stops at the first bad
    /// blob, so `verify` runs its `data` pass first and restores only a clean backup.
    pub async fn verify_restore(&self, name: &str, o: &VerifyOptions) -> Result<BackupVerify> {
        let root = o.tmp_dir.clone().unwrap_or_else(std::env::temp_dir);
        std::fs::create_dir_all(&root)?;
        let tmp = root.join(format!("verify-{}", Uuid::new_v4()));
        let ro = RestoreOptions {
            // A standalone branch must fork even in a disposable verification
            // directory. Main keeps its identity because no ID is in use here.
            identity: Identity::Auto,
            check: crate::CheckLevel::Full,
            id_in_use: Arc::new(|_| false),
            in_place_head: None,
            store_opts: o.store_opts.clone(),
            ctl: o.ctl.clone(),
        };
        let r = self
            .restore_as(Selection::Current(name), &tmp, &ro, None)
            .await;
        if r.is_ok() {
            let dir = tmp.clone();
            let _ = tokio::task::spawn_blocking(move || remove_dir(&dir)).await;
        }
        let mut v = BackupVerify {
            name: name.to_string(),
            status: VerifyStatus::Error,
            missing: Vec::new(),
            corrupt: Vec::new(),
            check: None,
        };
        match r {
            Ok(rep) => {
                v.status = VerifyStatus::Ok;
                v.check = rep.check;
            }
            Err(Failure::Missing { id, .. }) => v.missing.push(id),
            Err(Failure::Corrupt { id, .. }) => v.corrupt.push(id),
            Err(Failure::Check { report }) => v.check = Some(report),
            Err(Failure::Other(e))
                if matches!(
                    e.code(),
                    Code::InvalidBackup | Code::IncompatibleFormat | Code::RestoreMismatch
                ) =>
            {
                v.check = Some(e.public().body());
            }
            Err(Failure::Other(e)) => return Err(e),
        }
        Ok(v)
    }
}

/// Apply the identity rule: whether the restored directory keeps the backup's
/// dataset id (see [`Repository::restore`]).
fn identity_rule(m: &Manifest, o: &RestoreOptions) -> Result<bool> {
    let (id, seq) = (m.dataset.id, m.commit.seq);
    Ok(match o.identity {
        Identity::New => false,
        Identity::Auto => m.dataset.branch.is_none() && !(o.id_in_use)(id),
        Identity::Keep => {
            if m.dataset.branch.is_some() {
                return Err(BackupError::new(
                    Code::DuplicateDatasetId,
                    "a branch backup must be restored with a new dataset identity",
                ));
            }
            match o.in_place_head {
                Some(head) if head > seq => {
                    return Err(BackupError::new(
                        Code::DuplicateDatasetId,
                        format!(
                            "the dataset's head {head} is ahead of the backup's commit {seq}: \
                             keeping dataset id {id} would issue commits {} to {head} again",
                            seq + 1
                        ),
                    ));
                }
                Some(_) => {}
                None if (o.id_in_use)(id) => {
                    return Err(BackupError::new(
                        Code::DuplicateDatasetId,
                        format!("a dataset with id {id} exists; restore with a new identity"),
                    ));
                }
                None => {}
            }
            true
        }
    })
}

/// Remove a restore directory (a failed or verification restore), quietly.
fn remove_dir(dir: &Path) {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(
            target: "sparkles::backup",
            dir = %dir.display(),
            "could not remove a restore directory: {e}"
        ),
    }
}

/// `fsync` every file and directory under `dir`, and `dir` itself.
fn sync_tree(dir: &Path) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let t = e.file_type()?;
        if t.is_dir() {
            sync_tree(&e.path())?;
        } else if t.is_file() {
            sync_file(&e.path())?;
        }
    }
    sync_dir(dir)
}

/// Flush a file that other handles wrote. Windows flushes only through a writable handle.
fn sync_file(path: &Path) -> std::io::Result<()> {
    OpenOptions::new()
        .read(true)
        .write(cfg!(windows))
        .open(path)?
        .sync_all()
}

// A failed rename leaves the stage for the caller to remove. Once renamed
// the complete child remains visible even if the durability barrier fails.
fn publish_child(stage: &Path, target: &Path, parent: &Path) -> Result<()> {
    #[cfg(test)]
    tests::publication_step("rename")?;
    std::fs::rename(stage, target)?;
    #[cfg(test)]
    tests::publication_step("sync")?;
    sync_dir(parent)?;
    Ok(())
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Write all of `buf` at `off` (positioned; concurrent writers to one file are fine).
fn write_at(f: &File, buf: &[u8], off: u64) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::write_all_at(f, buf, off)
    }
    #[cfg(windows)]
    {
        let (mut buf, mut off) = (buf, off);
        while !buf.is_empty() {
            let n = std::os::windows::fs::FileExt::seek_write(f, buf, off)?;
            buf = &buf[n..];
            off += n as u64;
        }
        Ok(())
    }
}

/// `507 insufficient-storage` unless the file system of `dir` has room for a restore
/// of `logical` bytes: 1.1 × `logical`, plus `reserve` (the disk reserve the server or
/// the restored store keeps, `--min-free-disk-mb`) left free afterwards. `what` starts
/// the message ("restoring nightly-2026…").
pub fn check_free_space(dir: &Path, logical: u64, reserve: u64, what: &str) -> Result<()> {
    reserve_restore_space(dir, logical, reserve, what).map(drop)
}

fn reserve_restore_space(
    dir: &Path,
    logical: u64,
    reserve: u64,
    what: &str,
) -> Result<sparkles_core::disk::Reservation> {
    let need = logical.saturating_add(logical / 10);
    sparkles_core::disk::Reservation::new(dir, reserve, need).map_err(|e| match e {
        sparkles_core::Error::StorageFull(msg) => BackupError::caused(
            Code::InsufficientStorage,
            format!(
                "{what} needs {} of free disk space: {msg} (--min-free-disk-mb)",
                sparkles_core::error::human_bytes(need)
            ),
            dir.display(),
        ),
        other => other.into(),
    })
}

/// Replace the database directory `target` with the restored directory `restored` (a
/// sibling): hold `target`'s `sparkles.lock` (the "in use by another process" error if
/// someone holds it), rename `target` → `<target>.replaced-<pid>`, rename `restored` →
/// `target`, fsync the parent, then remove the replaced directory unless
/// `keep_replaced`. If the second rename fails, the first is undone. For the offline
/// `backup restore --to DIR --replace` (the server does its own swap).
///
/// A `target` that does not exist is simply `restored` renamed. The "in use" error is
/// `409 dataset-busy`; a leftover `<target>.replaced-<pid>` is refused
/// (`409 dataset-exists`). A pending migration refuses the swap, including when
/// its target is missing between the migration's two renames. After the pending check,
/// the locked file must still be the current target's lock; a stale handle also refuses
/// publication with `dataset-busy` and leaves both directories untouched.
///
/// Windows refuses to rename a directory that holds an open file, including the lock file,
/// so there the lock is released just before the first rename. That refusal then protects
/// `target`: a process that opened the database meanwhile holds its lock file open, the
/// rename fails with `dataset-busy`, and both directories stay as they were. A migration
/// also releases the database's lock before it renames, so the swap holds the migration
/// lock, `.migrate.lock-<name>` next to `target`, from before the first pending check until
/// it returns. That file stays in place, as it does after a migration.
pub fn swap_dir(target: &Path, restored: &Path, keep_replaced: bool) -> Result<()> {
    swap_dir_with(target, restored, keep_replaced, cfg!(windows))
}

fn swap_dir_with(
    target: &Path,
    restored: &Path,
    keep_replaced: bool,
    release_before_rename: bool,
) -> Result<()> {
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    check_directory(target)?;
    check_directory(restored)?;
    if !restored.is_dir() {
        return Err(BackupError::new(
            Code::InvalidRequest,
            format!("{} is not a directory", restored.display()),
        ));
    }
    let _migration = release_before_rename
        .then(|| sparkles_core::migrate::exclude(target))
        .transpose()?;
    check_not_migrating(target)?;
    if !target.exists() {
        return publish_child(restored, target, &parent);
    }
    let lock = lock_database(target)?;
    check_not_migrating(target)?;
    // Check pending state before identity, so a descriptor opened before migration
    // cannot authorize replacing the published copy after the work directory is gone.
    sparkles_core::store::verify_database_lock(target, &lock)?;
    let file_name = target
        .file_name()
        .ok_or_else(|| {
            BackupError::new(
                Code::InvalidRequest,
                format!("{} has no directory name", target.display()),
            )
        })?
        .to_string_lossy()
        .into_owned();
    let replaced = parent.join(format!("{file_name}.replaced-{}", std::process::id()));
    if replaced.exists() {
        return Err(BackupError::new(
            Code::DatasetExists,
            format!("{} exists; remove it first", replaced.display()),
        ));
    }
    let lock = (!release_before_rename).then_some(lock);
    #[cfg(test)]
    tests::before_first_rename();
    std::fs::rename(target, &replaced).map_err(|e| {
        if release_before_rename && e.kind() == std::io::ErrorKind::PermissionDenied {
            BackupError::new(
                Code::DatasetBusy,
                format!(
                    "database {} cannot be moved aside; another process may be using it: {e}",
                    target.display()
                ),
            )
        } else {
            e.into()
        }
    })?;
    if let Err(e) = rename_second(restored, target) {
        // put the original back; a lock still held moved with it
        if let Err(back) = std::fs::rename(&replaced, target) {
            return Err(BackupError::internal(format!(
                "replacing {} failed ({e}), and so did moving the original back from {} ({back})",
                target.display(),
                replaced.display()
            )));
        }
        let _ = sync_dir(&parent);
        return Err(BackupError::internal(format!(
            "replacing {} failed: {e}",
            target.display()
        )));
    }
    sync_dir(&parent)?;
    drop(lock);
    if !keep_replaced && let Err(e) = std::fs::remove_dir_all(&replaced) {
        tracing::warn!(
            target: "sparkles::backup",
            dir = %replaced.display(),
            "could not remove the replaced database: {e}"
        );
    }
    Ok(())
}

/// A restore must not fill the missing root of an interrupted migration or replace
/// the database while a migration copy is pending.
fn check_not_migrating(target: &Path) -> Result<()> {
    if let Some(work) = sparkles_core::migrate::pending(target)? {
        return Err(BackupError::caused(
            Code::DatasetBusy,
            "an interrupted `sparkles migrate` of this database is pending; run `sparkles migrate` on it again (without --check) before restoring over it",
            format_args!("{} left {}", target.display(), work.display()),
        ));
    }
    Ok(())
}

/// The second rename of [`swap_dir`] (a failpoint in tests).
fn rename_second(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if tests::FAIL_SECOND_RENAME.with(|f| f.get()) {
        return Err(std::io::Error::other("failpoint: second rename"));
    }
    std::fs::rename(from, to)
}

/// Take the process lock of the database directory `root` (`sparkles.lock`, as
/// `Store::open` does), or fail with the "in use by another process" error. The guard
/// unlocks the file when the process that took it drops it, as the store's lock does,
/// so a child forked before exec cannot keep the database locked after the swap.
fn lock_database(root: &Path) -> Result<ProcessLock> {
    let path = root.join("sparkles.lock");
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)?;
    #[cfg(test)]
    tests::after_lock_open();
    match f.try_lock() {
        // unlocked explicitly when dropped, so a child forked meanwhile cannot keep it
        Ok(()) => Ok(ProcessLock::from_locked_file(f)),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(ProcessLock::contention_error(root, f).into())
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests;
