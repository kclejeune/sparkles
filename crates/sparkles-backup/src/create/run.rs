use super::*;
use crate::run;
use sparkles_core::task::counted_bytes;
use std::path::Path;
use uuid::Uuid;

impl Repository {
    /// Publish one server (when a data directory is supplied) or dataset run.
    /// The outer options supply the run name, note, cancellation and disk floor.
    /// Each member supplies its own dataset name and extra metadata.
    pub async fn create_run(
        &self,
        sources: Vec<(Source, CreateOptions)>,
        server: Option<&Path>,
        o: &CreateOptions,
    ) -> Result<BackupSummary> {
        self.create_run_with_config(sources, server, o, crate::RunConfig::default)
            .await
    }

    /// Snapshot the accepted generation around the two reads of runtime files.
    pub async fn create_run_with_config(
        &self,
        sources: Vec<(Source, CreateOptions)>,
        server: Option<&Path>,
        o: &CreateOptions,
        config: impl Fn() -> crate::RunConfig,
    ) -> Result<BackupSummary> {
        o.ctl.check()?;
        if self.config.readonly {
            return Err(read_only(&self.config.name));
        }
        if !layout::valid_backup_name(&o.name) || (sources.is_empty() && server.is_none()) {
            return Err(BackupError::new(
                Code::InvalidRequest,
                "invalid run name or empty dataset selection",
            ));
        }
        let guard = lock::acquire(self, LockKind::Shared, LockOperation::Create, &o.ctl).await?;
        let result = self.run_locked(sources, server, o, &guard, config).await;
        if let Err(e) = guard.release().await {
            tracing::warn!("releasing a run lock: {e}");
        }
        result
    }

    async fn run_locked(
        &self,
        sources: Vec<(Source, CreateOptions)>,
        server: Option<&Path>,
        o: &CreateOptions,
        guard: &lock::LockGuard,
        config: impl Fn() -> crate::RunConfig,
    ) -> Result<BackupSummary> {
        let started = Instant::now();
        let created = crate::now_rfc3339();
        let security = self.sealing_security().await?;
        let selection = sources
            .iter()
            .map(|(s, o)| (o.dataset_name.as_str(), s.dataset_id))
            .collect::<Vec<_>>();
        let input = Arc::new(run::capture(server, &selection, config)?);
        let mut members = Vec::new();
        let mut stats = ManifestStats::default();
        let datasets = o.ctl.part(0.0, 0.95);
        let total = sources.len();
        for (i, (source, member)) in sources.into_iter().enumerate() {
            o.ctl.check()?;
            guard.check_live().await?;
            let opts = CreateOptions {
                dataset_name: member.dataset_name,
                extra: member.extra,
                ctl: datasets.step(i, total),
                ..o.clone()
            };
            let (mut m, _lease) = self
                .prepare(
                    source,
                    &opts,
                    Instant::now(),
                    crate::now_rfc3339(),
                    guard,
                    &security,
                )
                .await?;
            m.run = Some(o.name.clone());
            stats.files += m.stats.files;
            stats.blobs += m.stats.blobs;
            stats.added_bytes += m.stats.added_bytes;
            stats.logical_bytes += m.stats.logical_bytes;
            stats.new_blobs += m.stats.new_blobs;
            stats.reused_blobs += m.stats.reused_blobs;
            members.push(m);
        }

        let until = self.retention_deadline(guard)?;
        let known = (
            Arc::new(HashSet::new()),
            Arc::new(Mutex::new(HashSet::new())),
        );
        let mut files = Vec::new();
        // the manifest is written at 0.97
        let own = o.ctl.part(0.95, 0.97);
        let (mut done, all) = (0, input.iter().map(|f| f.len).sum::<u64>());
        for (file, f) in input.iter().enumerate() {
            let mut blobs = Vec::new();
            let mut hash = Hasher::new();
            for (off, len) in blob::pieces(f.len, self.marker.piece_bytes) {
                let unit = Unit {
                    file,
                    off,
                    len,
                    feed: true,
                };
                let up = self
                    .upload_unit(
                        input.clone(),
                        unit,
                        known.clone(),
                        o,
                        until,
                        security.clone(),
                    )
                    .await?;
                hash.update(&up.plain.expect("requested file hash"));
                blobs.push(up.blob);
                done += len;
                own.report(
                    done as f32 / all.max(1) as f32,
                    &counted_bytes("uploading server files", done, all),
                );
                if let Some(n) = up.created {
                    stats.added_bytes += n;
                    stats.new_blobs += 1;
                } else {
                    stats.reused_blobs += 1;
                }
            }
            stats.files += 1;
            stats.blobs += blobs.len() as u64;
            stats.logical_bytes += f.len;
            files.push(FileEntry {
                path: f.path.clone(),
                kind: f.kind,
                size: f.len,
                sha256: hash.finish(),
                blobs,
                chunker: None,
                definition: None,
            });
        }
        let id = Uuid::new_v4();
        let kind = if server.is_some() { "server" } else { "multi" };
        // The envelope has no shared commit or index. Only its members do.
        let m = Manifest {
            kind: run::KIND.into(),
            format: run::FORMAT,
            name: o.name.clone(),
            id,
            repository_id: self.id(),
            dataset: ManifestDataset {
                name: kind.into(),
                kind: kind.into(),
                id,
                branch: None,
                next_ordinal: None,
            },
            commit: ManifestCommit {
                seq: 0,
                parent: None,
                reference: String::new(),
                timestamp: created.clone(),
                kind: kind.into(),
                inserted: 0,
                deleted: 0,
                quads: 0,
                generation: String::new(),
                bulk: false,
                exact: false,
                reconstructed: false,
            },
            generation: String::new(),
            index_format: 0,
            index_features: vec![],
            created,
            completed: crate::now_rfc3339(),
            millis: started.elapsed().as_millis() as u64,
            server: ServerInfo {
                version: env!("CARGO_PKG_VERSION").into(),
            },
            parent: None,
            policy: None,
            run: Some(o.name.clone()),
            note: o.note.clone(),
            requires: {
                let mut features = Vec::new();
                if crate::manifest::generated(&files) {
                    features.push(crate::manifest::GENERATION.into());
                }
                if server.is_some() {
                    features.push(crate::provenance::FEATURE.into());
                }
                features
            },
            files,
            stats,
            derived: Derived { text: None },
            encryption: security.manifest_encryption(),
            branches_omitted: 0,
            retained: vec![],
            members,
        };
        crate::manifest::validate_for_repo(
            &m,
            &self.marker,
            sparkles_core::formats::READABLE_INDEX_FORMATS,
            &o.ctl,
        )?;
        self.finish(m, o, guard, &security).await
    }
}
