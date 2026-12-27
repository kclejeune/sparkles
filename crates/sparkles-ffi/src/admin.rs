//! Dataset administration on the facade. Kotlin handles retain and check their owner.
use crate::export;
use crate::{ErrorKind, FfiDataset, FfiError, FfiReadTxn, FfiResult};
use sparkles::history::{At, SnapshotOptions};
use sparkles::task::{Cancel, Control, Progress};
use sparkles::{RdfSyntax, codec::Codec};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, uniffi::Record)]
pub struct OperationProgress {
    pub fraction: f32,
    pub message: String,
}

/// What a clone took of its source's job records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ClonedJobs {
    pub runs: u64,
    pub paused: u64,
    pub deliveries: u64,
    pub schedules: u64,
    pub skipped: u64,
}

impl From<sparkles::store::ClonedJobs> for ClonedJobs {
    fn from(jobs: sparkles::store::ClonedJobs) -> Self {
        Self {
            runs: jobs.runs,
            paused: jobs.paused,
            deliveries: jobs.deliveries,
            schedules: jobs.schedules,
            skipped: jobs.skipped,
        }
    }
}

/// A clone of everything, with the job records when `jobs` is set.
pub(crate) fn clone_spec(jobs: bool) -> sparkles::cloning::Spec {
    use sparkles::cloning::JobRecords;
    sparkles::cloning::Spec {
        jobs: if jobs {
            JobRecords::Copy
        } else {
            JobRecords::Drop
        },
        ..Default::default()
    }
}

/// Callback invoked when a long-running operation reports progress.
#[uniffi::export(callback_interface)]
pub trait FfiProgressListener: Send + Sync {
    fn on_progress(&self, fraction: f32, message: String);
}

fn clamp_progress(fraction: f32, prev: f32) -> f32 {
    if !fraction.is_finite() {
        return prev;
    }
    fraction.clamp(0.0, 1.0).max(prev)
}

/// An independently cancellable operation; progress can be polled or observed via a listener.
#[derive(uniffi::Object)]
pub struct FfiOperation {
    pub(crate) control: Control,
    progress: Arc<Mutex<OperationProgress>>,
}

impl FfiOperation {
    pub(crate) fn report(&self, fraction: f32, message: &str) {
        self.control.progress.report(fraction, message);
    }
}

#[uniffi::export]
impl FfiOperation {
    #[uniffi::constructor]
    pub fn new(timeout_ms: Option<u64>) -> Arc<Self> {
        let progress = Arc::new(Mutex::new(OperationProgress {
            fraction: 0.0,
            message: String::new(),
        }));
        let p = progress.clone();
        Arc::new(Self {
            control: Control {
                cancel: Cancel::new(),
                deadline: timeout_ms
                    .and_then(|ms| Instant::now().checked_add(Duration::from_millis(ms))),
                progress: Progress::new(move |fraction, message| {
                    let mut guard = p.lock().unwrap_or_else(|e| e.into_inner());
                    let next = clamp_progress(fraction, guard.fraction);
                    *guard = OperationProgress {
                        fraction: next,
                        message: message.into(),
                    };
                }),
            },
            progress,
        })
    }

    #[uniffi::constructor]
    pub fn with_listener(
        timeout_ms: Option<u64>,
        listener: Box<dyn FfiProgressListener>,
    ) -> Arc<Self> {
        let progress = Arc::new(Mutex::new(OperationProgress {
            fraction: 0.0,
            message: String::new(),
        }));
        let p = progress.clone();
        let listener: Arc<dyn FfiProgressListener> = Arc::from(listener);
        Arc::new(Self {
            control: Control {
                cancel: Cancel::new(),
                deadline: timeout_ms
                    .and_then(|ms| Instant::now().checked_add(Duration::from_millis(ms))),
                progress: Progress::new(move |fraction, message| {
                    let next = {
                        let mut guard = p.lock().unwrap_or_else(|e| e.into_inner());
                        let clamped = clamp_progress(fraction, guard.fraction);
                        *guard = OperationProgress {
                            fraction: clamped,
                            message: message.into(),
                        };
                        clamped
                    };
                    listener.on_progress(next, message.into());
                }),
            },
            progress,
        })
    }
    pub fn cancel(&self) {
        self.control.cancel.cancel();
    }
    /// Fail immediately with `Cancelled` or `Timeout` when the operation has already been
    /// cancelled or its deadline has passed.
    pub fn check(&self) -> FfiResult<()> {
        Ok(self.control.check()?)
    }
    pub fn progress(&self) -> OperationProgress {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Lightweight point-in-time counters for store size and cache efficiency (P04 item 76).
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiDatasetMetrics {
    pub commit: u64,
    pub quads: u64,
    pub generation_quads: u64,
    pub delta_inserts: u64,
    pub delta_deletes: u64,
    pub disk_bytes: u64,
    pub wal_bytes: u64,
    pub block_cache_entries: u64,
    pub block_cache_bytes: u64,
    pub block_cache_hits: u64,
    pub block_cache_misses: u64,
    pub result_cache_enabled: bool,
    pub result_cache_entries: u64,
    pub result_cache_bytes: u64,
    pub result_cache_hits: u64,
    pub result_cache_misses: u64,
    pub service_cache_enabled: bool,
    pub service_cache_entries: u64,
    pub service_cache_bytes: u64,
    pub service_cache_hits: u64,
    pub service_cache_misses: u64,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct SnapshotInfo {
    pub name: String,
    pub seq: u64,
    pub created_ms: i64,
    pub note: Option<String>,
    pub expires_ms: Option<i64>,
    pub reconstructable: bool,
    pub warm: bool,
}
impl From<sparkles::history::NamedSnapshot> for SnapshotInfo {
    fn from(s: sparkles::history::NamedSnapshot) -> Self {
        Self {
            name: s.name,
            seq: s.seq,
            created_ms: s.created_ms,
            note: s.note,
            expires_ms: s.expires_ms,
            reconstructable: s.reconstructable,
            warm: s.warm,
        }
    }
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct DescribeSettings {
    pub mode: String,
    pub labels: bool,
    pub reifiers: bool,
    pub max_triples: Option<u64>,
    pub max_depth: Option<u32>,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct TextSettings {
    /// None indexes every predicate; an empty list indexes none.
    pub predicates: Option<Vec<String>>,
    pub max_text_bytes: u64,
    pub max_hits: u64,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct TextInfo {
    pub enabled: bool,
    pub state: String,
    pub docs: u64,
    pub seq: u64,
    pub store_seq: u64,
    pub disk_bytes: u64,
}
impl From<sparkles::text::TextStatus> for TextInfo {
    fn from(s: sparkles::text::TextStatus) -> Self {
        Self {
            enabled: s.enabled,
            state: s.state,
            docs: s.docs,
            seq: s.seq,
            store_seq: s.store_seq,
            disk_bytes: s.disk_bytes,
        }
    }
}

fn bad(s: impl ToString) -> FfiError {
    FfiError::new(ErrorKind::Invalid, s.to_string())
}
fn rdf_format(s: &str) -> FfiResult<oxrdfio::RdfFormat> {
    oxrdfio::RdfFormat::from_media_type(s)
        .or_else(|| oxrdfio::RdfFormat::from_extension(s))
        .ok_or_else(|| bad(format!("unknown RDF format {s}")))
}

#[uniffi::export]
impl FfiDataset {
    /// Lightweight store and cache counters read from atomics and the head snapshot.
    ///
    /// Pass `include_disk_bytes = false` on hot polling paths (such as JMX attribute reads)
    /// to skip the recursive directory walk that computes on-disk usage.
    pub fn metrics(&self, include_disk_bytes: bool) -> FfiDatasetMetrics {
        let store = self.inner.ds.store();
        let snap = self.inner.ds.snapshot();
        let block = store.cache();
        let result = store.result_cache();
        let service = &result.service;
        FfiDatasetMetrics {
            commit: snap.commit,
            quads: snap.len(),
            generation_quads: snap.generation.meta.quads,
            delta_inserts: snap.delta.inserts() as u64,
            delta_deletes: snap.delta.deletes() as u64,
            disk_bytes: if include_disk_bytes {
                store.disk_bytes()
            } else {
                0
            },
            wal_bytes: store.wal_bytes(),
            block_cache_entries: block.entries() as u64,
            block_cache_bytes: block.bytes(),
            block_cache_hits: block.hits(),
            block_cache_misses: block.misses(),
            result_cache_enabled: result.enabled(),
            result_cache_entries: result.entries() as u64,
            result_cache_bytes: result.bytes(),
            result_cache_hits: result.hits(),
            result_cache_misses: result.misses(),
            service_cache_enabled: service.enabled(),
            service_cache_entries: service.entries() as u64,
            service_cache_bytes: service.bytes(),
            service_cache_hits: service.hits(),
            service_cache_misses: service.misses(),
        }
    }

    /// Total bytes on disk for a persistent store, or `0` for an in-memory store.
    pub fn disk_bytes(&self) -> u64 {
        self.inner.ds.store().disk_bytes()
    }

    pub fn begin_read_at(&self, at: String) -> FfiResult<Arc<FfiReadTxn>> {
        let (snap, _) = self
            .inner
            .ds
            .store()
            .snapshot_at(&at.parse::<At>()?, &Default::default())?;
        Ok(FfiReadTxn::pin(self.inner.clone(), snap))
    }

    pub fn commits(
        &self,
        direction: String,
        cursor: Option<u64>,
        limit: u32,
    ) -> FfiResult<Vec<crate::CommitInfo>> {
        use sparkles::commit::CommitRange;
        let range = match (direction.as_str(), cursor) {
            ("latest", None) => CommitRange::Latest,
            ("before", Some(n)) => CommitRange::Before(n),
            ("after", Some(n)) => CommitRange::After(n),
            _ => return Err(bad("expected latest, before(cursor), or after(cursor)")),
        };
        Ok(self
            .inner
            .ds
            .history()
            .commits(range, limit as usize)
            .commits
            .iter()
            .map(Into::into)
            .collect())
    }

    pub fn snapshots_list(&self) -> Vec<SnapshotInfo> {
        self.inner
            .ds
            .snapshots()
            .list()
            .into_iter()
            .map(Into::into)
            .collect()
    }
    pub fn snapshots_get(&self, name: String) -> Option<SnapshotInfo> {
        self.inner.ds.snapshots().get(&name).map(Into::into)
    }
    pub fn snapshots_create(
        &self,
        name: String,
        at: String,
        note: Option<String>,
        expires_ms: Option<i64>,
        warm: bool,
    ) -> FfiResult<SnapshotInfo> {
        self.inner.check_writable()?;
        Ok(self
            .inner
            .ds
            .snapshots()
            .create(
                &name,
                &at.parse::<At>()?,
                &SnapshotOptions {
                    note,
                    expires_ms,
                    warm,
                },
            )?
            .0
            .into())
    }
    pub fn snapshots_delete(&self, name: String) -> FfiResult<bool> {
        self.inner.check_writable()?;
        Ok(self.inner.ds.snapshots().delete(&name)?)
    }

    pub fn describe_get(&self) -> DescribeSettings {
        let s = self.inner.ds.settings().describe().get();
        DescribeSettings {
            mode: s.mode.name().into(),
            labels: s.labels,
            reifiers: s.reifiers,
            max_triples: s.max_triples,
            max_depth: s.max_depth,
        }
    }
    pub fn describe_set(&self, s: DescribeSettings) -> FfiResult<()> {
        self.inner.check_writable()?;
        self.inner
            .ds
            .settings()
            .describe()
            .set(sparkles::sparql::describe::DescribeOptions {
                mode: sparkles::sparql::describe::DescribeMode::parse(&s.mode)?,
                labels: s.labels,
                reifiers: s.reifiers,
                max_triples: s.max_triples,
                max_depth: s.max_depth,
            })?;
        Ok(())
    }
    pub fn describe_reset(&self) -> FfiResult<()> {
        self.inner.check_writable()?;
        Ok(self.inner.ds.settings().describe().reset()?)
    }

    /// The dataset's reading of errors in aggregates: `jena`, `sparkles` or `spec`.
    pub fn aggregate_errors_get(&self) -> String {
        self.inner
            .ds
            .settings()
            .aggregate_errors()
            .get()
            .as_str()
            .into()
    }
    /// Whether the dataset has a reading of its own rather than the store's default.
    pub fn aggregate_errors_is_set(&self) -> bool {
        self.inner.ds.settings().aggregate_errors().status().source
            == sparkles::handles::SettingSource::Dataset
    }
    pub fn aggregate_errors_set(&self, mode: String) -> FfiResult<()> {
        self.inner.check_writable()?;
        let m: sparkles::sparql::AggregateErrors = mode.parse()?;
        Ok(self.inner.ds.settings().aggregate_errors().set(m)?)
    }
    pub fn aggregate_errors_reset(&self) -> FfiResult<()> {
        self.inner.check_writable()?;
        Ok(self.inner.ds.settings().aggregate_errors().reset()?)
    }

    pub fn text_status(&self) -> Option<TextInfo> {
        self.inner.ds.indexes().text().status().map(Into::into)
    }
    pub fn text_enable(&self, s: TextSettings) -> FfiResult<TextInfo> {
        self.inner.check_writable()?;
        let cfg = sparkles::text::TextConfig {
            predicates: s.predicates.map_or(
                sparkles::text::PredicateSet::All,
                sparkles::text::PredicateSet::Only,
            ),
            max_text_bytes: usize::try_from(s.max_text_bytes).map_err(bad)?,
            max_hits: usize::try_from(s.max_hits).map_err(bad)?,
            ..Default::default()
        };
        Ok(self.inner.ds.indexes().text().enable(cfg)?.into())
    }
    pub fn text_disable(&self) -> FfiResult<()> {
        self.inner.check_writable()?;
        Ok(self.inner.ds.indexes().text().disable()?)
    }
    pub fn text_rebuild(&self) -> FfiResult<TextInfo> {
        self.inner.check_writable()?;
        Ok(self.inner.ds.indexes().text().rebuild()?.into())
    }

    pub fn compact(&self, operation: Arc<FfiOperation>) -> FfiResult<()> {
        self.inner.check_writable()?;
        self.inner
            .ds
            .compact_with(&Default::default(), &operation.control)?;
        Ok(())
    }
    /// Clone into a new directory and return the counts of the job records copied with `jobs`.
    pub fn clone_to(
        &self,
        path: String,
        jobs: bool,
        operation: Arc<FfiOperation>,
    ) -> FfiResult<Option<ClonedJobs>> {
        operation.control.check()?;
        let report = self
            .inner
            .ds
            .clone_to_with(path, &clone_spec(jobs), &operation.control)?;
        Ok(report.jobs.map(Into::into))
    }
    /// The counts of the job records copied into this clone, for the handle its call returned.
    pub fn cloned_jobs(&self) -> Option<ClonedJobs> {
        self.cloned_jobs
    }
    pub fn backup(&self, path: String) -> FfiResult<String> {
        Ok(self.inner.ds.backup(path)?.display().to_string())
    }
    pub fn dump_to_path(&self, path: String, format: String, at: Option<String>) -> FfiResult<u64> {
        let read = match at {
            Some(at) => self.begin_read_at(at)?,
            None => self.begin_read(),
        };
        read.export_path(path, Some(format), None, None, FfiOperation::new(None))
    }
}

/// Serialize the selected snapshot, including a pinned historical read. A graph
/// selection produces triples even when the destination can hold quads.
fn dump_snapshot(
    snap: &sparkles::store::Snapshot,
    w: &mut dyn std::io::Write,
    syntax: RdfSyntax,
    graph: Option<&oxrdf::GraphName>,
    control: &Control,
) -> sparkles::Result<u64> {
    let mut count = 0;
    let mut visit =
        |datasets: bool, emit: &mut dyn FnMut(oxrdf::Quad, bool) -> std::io::Result<()>| {
            snap.for_each_quad(|ids| {
                control.check()?;
                if graph.is_none() && !datasets && ids[3] != sparkles::id::Id::DEFAULT_GRAPH {
                    return Ok(());
                }
                if let Some(q) = snap.quad_to_terms(ids)
                    && graph.is_none_or(|g| *g == q.graph_name)
                {
                    emit(q, graph.is_none() && datasets)?;
                    count += 1;
                }
                Ok(())
            })
        };
    match syntax {
        RdfSyntax::Rdf(format) => {
            let mut out = oxrdfio::RdfSerializer::from_format(format).for_writer(w);
            visit(format.supports_datasets(), &mut |q, dataset| {
                if dataset {
                    out.serialize_quad(&q)
                } else {
                    out.serialize_triple(oxrdf::TripleRef::new(&q.subject, &q.predicate, &q.object))
                }
            })?;
            out.finish()?;
        }
        RdfSyntax::Jena(sparkles::jena_formats::JenaFormat::RdfJson) => {
            return export::rdf_json(snap, graph, false, w, &|| control.check());
        }
        RdfSyntax::Jena(format) => {
            let mut out = sparkles::jena_formats::RdfWriter::new(format, w);
            visit(format.quads(), &mut |q, dataset| {
                if dataset {
                    out.quad(&q)
                } else {
                    out.triple(&oxrdf::Triple::new(q.subject, q.predicate, q.object))
                }
            })?;
            out.finish()?;
        }
        RdfSyntax::OwlFunctional => {
            return Err(sparkles::Error::unsupported(
                "OWL functional syntax is read-only",
            ));
        }
    }
    Ok(count)
}

#[uniffi::export]
impl FfiReadTxn {
    pub fn fork(&self) -> Arc<FfiReadTxn> {
        Self::pin(self.ds.clone(), self.snap.clone())
    }
    pub fn export_path(
        &self,
        path: String,
        format: Option<String>,
        graph: Option<String>,
        compression: Option<String>,
        operation: Arc<FfiOperation>,
    ) -> FfiResult<u64> {
        operation.control.check()?;
        let path = std::path::Path::new(&path);
        let syntax = match format {
            Some(f) => RdfSyntax::from_name(&f).or_else(|| RdfSyntax::from_extension(&f)),
            None => RdfSyntax::from_path(path),
        }
        .ok_or_else(|| bad("unknown RDF format"))?;
        let graph = graph
            .map(|name| {
                if name.is_empty() {
                    return Ok(oxrdf::GraphName::DefaultGraph);
                }
                oxrdf::NamedNode::new(name)
                    .map(Into::into)
                    .map_err(|e| bad(e.to_string()))
            })
            .transpose()?;
        let codec = match compression {
            Some(name) => Codec::parse(&name)?,
            None => Codec::from_extension(path).unwrap_or_default(),
        };
        Ok(export::publish(
            path,
            codec,
            &|| operation.control.check(),
            |w| dump_snapshot(&self.snap, w, syntax, graph.as_ref(), &operation.control),
        )?)
    }

    pub fn dump(&self, format: String) -> FfiResult<Vec<u8>> {
        let mut out = export::Collected::new(export::DEFAULT_LIMIT);
        dump_snapshot(
            &self.snap,
            &mut out,
            RdfSyntax::Rdf(rdf_format(&format)?),
            None,
            &Control::none(),
        )?;
        Ok(out.bytes)
    }
}

#[derive(Clone)]
struct ChunkWriter(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for ChunkWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
struct DumpState {
    quads: sparkles::QuadIter,
    serializer: Option<oxrdfio::WriterQuadSerializer<ChunkWriter>>,
    bytes: Arc<Mutex<Vec<u8>>>,
    datasets: bool,
}
/// Streaming serialization; byte chunks are copied once across the native boundary.
#[derive(uniffi::Object)]
pub struct FfiDump {
    state: Mutex<Option<DumpState>>,
}
impl FfiDump {
    fn new(snap: Arc<sparkles::store::Snapshot>, format: oxrdfio::RdfFormat) -> Arc<Self> {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let serializer =
            oxrdfio::RdfSerializer::from_format(format).for_writer(ChunkWriter(bytes.clone()));
        Arc::new(Self {
            state: Mutex::new(Some(DumpState {
                quads: sparkles::embed::quads_in(snap, &sparkles::embed::QuadPattern::any()),
                serializer: Some(serializer),
                bytes,
                datasets: format.supports_datasets(),
            })),
        })
    }
}
#[uniffi::export]
impl FfiDump {
    pub fn next_chunk(
        &self,
        max_bytes: u32,
        operation: Arc<FfiOperation>,
    ) -> FfiResult<crate::Batch> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(s) = state.as_mut() else {
            return Ok(crate::Batch {
                batch: Vec::new(),
                done: true,
            });
        };
        operation.control.check()?;
        let limit = max_bytes.clamp(1, 1 << 20) as usize;
        let mut done = false;
        while s.bytes.lock().unwrap_or_else(|e| e.into_inner()).len() < limit {
            operation.control.check()?;
            let Some(q) = s.quads.next() else {
                if let Some(serializer) = s.serializer.take() {
                    serializer.finish().map_err(sparkles::Error::from)?;
                }
                done = true;
                break;
            };
            let q = q?;
            if !s.datasets && q.graph_name != oxrdf::GraphName::DefaultGraph {
                continue;
            }
            let serializer = s.serializer.as_mut().unwrap();
            if s.datasets {
                serializer.serialize_quad(&q)
            } else {
                serializer.serialize_triple(oxrdf::TripleRef::new(
                    &q.subject,
                    &q.predicate,
                    &q.object,
                ))
            }
            .map_err(sparkles::Error::from)?;
        }
        let bytes = std::mem::take(&mut *s.bytes.lock().unwrap_or_else(|e| e.into_inner()));
        if done {
            *state = None;
        }
        Ok(crate::Batch { batch: bytes, done })
    }
    pub fn release(&self) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}
#[uniffi::export]
impl FfiReadTxn {
    pub fn dump_cursor(&self, format: String) -> FfiResult<Arc<FfiDump>> {
        Ok(FfiDump::new(self.snap.clone(), rdf_format(&format)?))
    }
}
