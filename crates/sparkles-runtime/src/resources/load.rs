//! A verified replacement and its commit-bound manifest.

use super::grants::View;
use super::recipe::{self, Document, DocumentKind, Format, Plan, Recipe};
use super::task::{Phase, Progress};
use super::{CatalogFile, Pin};
use crate::auth::{Endpoint, Level, Principal};
use crate::http::{ApiResult, BodyBudget, err_code};
use crate::server_memory::transfer::{Credit, Meter};
use crate::state::{AppState, Dataset};
use axum::http::StatusCode;
use oxrdf::NamedNode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sparkles::commit::{CommitKind, Receipt};
use sparkles::guard::{CommitIntent, WriteOptions};
use sparkles::io::{RdfSyntax, Source, SourceData};
use sparkles::outbound::OutboundPolicy;
use sparkles::store::{ReplaceTarget, Store};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File};
use std::future::Future;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

use sparkles::store::source_manifests::{ANNOTATION, DIRECTORY};

const STAGING: &str = ".source-load-staging";
const DOWNLOAD_LIMIT: u64 = 64 << 30;
const DOWNLOAD_TIME: Duration = Duration::from_secs(6 * 3600);
const MAX_MANIFEST_BYTES: usize = sparkles::store::source_manifests::MAX_BYTES;
const MAX_MEMORY_MANIFESTS: usize = 128;
const MAX_MEMORY_BYTES: usize = 16 << 20;
const MAX_EXPORT_CACHE_BYTES: usize = 8 << 20;

/// Compact per-graph pin summary decoded from a verified load manifest.
pub(super) struct ExportManifest {
    pub graphs: Vec<(String, Vec<Pin>)>,
}

struct CachedExportManifest {
    digest: String,
    bytes: usize,
    manifest: Arc<ExportManifest>,
}

#[derive(Default)]
pub(super) struct ExportManifestCache {
    entries: BTreeMap<(Uuid, u64), CachedExportManifest>,
    order: VecDeque<(Uuid, u64)>,
    total_bytes: usize,
}

impl ExportManifestCache {
    fn get(&self, key: &(Uuid, u64), digest: &str) -> Option<Arc<ExportManifest>> {
        self.entries
            .get(key)
            .filter(|entry| entry.digest == digest)
            .map(|entry| entry.manifest.clone())
    }

    fn insert(&mut self, key: (Uuid, u64), digest: String, manifest: Arc<ExportManifest>) {
        let bytes = Self::entry_bytes(&digest, &manifest);
        if bytes > MAX_EXPORT_CACHE_BYTES {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        while self
            .total_bytes
            .checked_add(bytes)
            .is_none_or(|total| total > MAX_EXPORT_CACHE_BYTES)
        {
            let Some(evict_key) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&evict_key) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes);
            }
        }
        if self
            .total_bytes
            .checked_add(bytes)
            .is_none_or(|total| total > MAX_EXPORT_CACHE_BYTES)
        {
            return;
        }
        self.total_bytes += bytes;
        self.order.push_back(key);
        self.entries.insert(
            key,
            CachedExportManifest {
                digest,
                bytes,
                manifest,
            },
        );
    }

    fn entry_bytes(digest: &str, manifest: &ExportManifest) -> usize {
        let mut total = std::mem::size_of::<CachedExportManifest>()
            + std::mem::size_of::<ExportManifest>()
            + digest.len();
        for (graph, pins) in &manifest.graphs {
            total = total
                .saturating_add(std::mem::size_of::<(String, Vec<Pin>)>())
                .saturating_add(graph.len());
            for pin in pins {
                total = total
                    .saturating_add(std::mem::size_of::<Pin>())
                    .saturating_add(pin.resource.len())
                    .saturating_add(pin.version.len());
            }
        }
        total
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Manifest {
    format: Format,
    kind: DocumentKind,
    /// Distinguishes two invocations of the same recipe on the same store.
    id: Uuid,
    pub dataset_id: Uuid,
    pub recipe: Recipe,
    pub plan: Plan,
    pub reloaded_from: Option<u64>,
    pub by: String,
}

impl Manifest {
    /// The provenance as the caller of `view` may read it. A reader of the whole dataset
    /// learns the id, version and digest of every source. The URL, size and file pattern
    /// of a source need a catalog grant, and who loaded it a grant for every source.
    pub fn shown(&self, view: &View) -> serde_json::Value {
        let mut out = serde_json::json!(self);
        if self
            .plan
            .files
            .iter()
            .any(|f| !view.sees(&f.source.resource))
            && let Some(out) = out.as_object_mut()
        {
            out.remove("by");
        }
        let hide = |list: &mut serde_json::Value, members: &[&str]| {
            for entry in list.as_array_mut().into_iter().flatten() {
                let hidden = entry["source"]["resource"]
                    .as_str()
                    .is_none_or(|id| !view.sees(id));
                if hidden && let Some(entry) = entry.as_object_mut() {
                    for member in members {
                        entry.remove(*member);
                    }
                }
            }
        };
        hide(&mut out["plan"]["files"], &["url", "byteSize"]);
        hide(&mut out["recipe"]["inputs"], &["files"]);
        out
    }
}

impl Document for Manifest {
    const KIND: DocumentKind = DocumentKind::LoadManifest;
}

type MemoryRecords = BTreeMap<(Uuid, u64), std::sync::Weak<[u8]>>;

#[derive(Default)]
pub struct MemoryManifests {
    records: parking_lot::Mutex<MemoryRecords>,
    admission: parking_lot::Mutex<()>,
}

struct Intent<'a> {
    store: &'a Store,
    memory: &'a MemoryManifests,
    bytes: Vec<u8>,
}

fn location(root: &Path, seq: u64) -> PathBuf {
    root.join(DIRECTORY).join(format!("{seq}.json"))
}

impl CommitIntent for Intent<'_> {
    fn persist(&self, seq: u64) -> sparkles::Result<()> {
        if let Some(root) = self.store.root() {
            let path = location(root, seq);
            sparkles::fsutil::write_atomic(&path, &self.bytes)?;
        } else {
            let bytes: Arc<[u8]> = self.bytes.as_slice().into();
            self.memory
                .records
                .lock()
                .insert((self.store.dataset_id(), seq), Arc::downgrade(&bytes));
            self.store.stage_memory_source(seq, Some(bytes));
        }
        Ok(())
    }

    fn retire(&self, seq: u64) -> sparkles::Result<()> {
        // Retirement runs only after a definite refusal before publication.
        if let Some(root) = self.store.root() {
            match fs::remove_file(location(root, seq)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            sparkles::fsutil::sync_dir(&root.join(DIRECTORY))?;
        } else {
            self.store.stage_memory_source(seq, None);
            self.memory
                .records
                .lock()
                .remove(&(self.store.dataset_id(), seq));
        }
        Ok(())
    }
}

fn missing(seq: u64) -> crate::http::ApiError {
    err_code(
        StatusCode::NOT_FOUND,
        "no-source-manifest",
        format!("commit {seq} has no source manifest"),
    )
}

pub(super) fn unreadable(detail: impl std::fmt::Display) -> crate::http::ApiError {
    err_code(
        StatusCode::SERVICE_UNAVAILABLE,
        "source-manifest-unreadable",
        format!("the source manifest cannot be read: {detail}"),
    )
}

pub fn read(_st: &AppState, ds: &Dataset, seq: u64) -> ApiResult<Manifest> {
    let store = &ds.store;
    if seq > store.head_commit().seq {
        return Err(missing(seq));
    }
    read_manifest(store, seq)
}

pub(super) fn read_manifest(store: &Store, seq: u64) -> ApiResult<Manifest> {
    let digest = store
        .source_manifest_digest(seq)
        .ok_or_else(|| missing(seq))?;
    let bytes = if let Some(root) = store.root() {
        let mut bytes = Vec::new();
        let file = File::open(location(root, seq)).map_err(unreadable)?;
        file.take(MAX_MANIFEST_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(unreadable)?;
        bytes
    } else {
        store
            .memory_source_manifest(seq)
            .ok_or_else(|| missing(seq))?
            .to_vec()
    };
    if bytes.len() > MAX_MANIFEST_BYTES || recipe::hash(&bytes) != digest {
        return Err(unreadable("the content does not match the commit digest"));
    }
    let manifest: Manifest = recipe::decode(&bytes).map_err(|e| unreadable(super::message(&e)))?;
    // datasetId identifies the author. A verified backup restored with
    // a fresh identity still has the same digest-bound source history.
    Ok(manifest)
}

pub(super) fn read_manifest_for_export(
    resources: &super::Resources,
    store: &Store,
    seq: u64,
) -> ApiResult<Arc<ExportManifest>> {
    let digest = store
        .source_manifest_digest(seq)
        .ok_or_else(|| missing(seq))?;
    let key = (store.dataset_id(), seq);
    if let Some(cached) = resources.manifest_cache.lock().get(&key, &digest) {
        return Ok(cached);
    }
    let mut manifest = read_manifest(store, seq)?;
    let files = &mut manifest.plan.files;
    if !files.is_sorted_by(|a, b| a.graph <= b.graph) {
        files.sort_unstable_by(|a, b| a.graph.cmp(&b.graph));
    }
    let mut graphs = Vec::new();
    for group in files.chunk_by(|a, b| a.graph == b.graph) {
        let mut pins: Vec<Pin> = group.iter().map(|f| f.source.clone()).collect();
        pins.sort();
        pins.dedup();
        graphs.push((group[0].graph.clone(), pins));
    }
    let summary = Arc::new(ExportManifest { graphs });
    resources
        .manifest_cache
        .lock()
        .insert(key, digest.to_owned(), summary.clone());
    Ok(summary)
}

pub(super) fn has_manifests(store: &Store) -> std::io::Result<bool> {
    if store.saw_source_manifest() {
        return Ok(true);
    }
    store
        .root()
        .map_or(Ok(false), |root| root.join(DIRECTORY).try_exists())
}

fn forbidden(message: &str) -> crate::http::ApiError {
    err_code(StatusCode::FORBIDDEN, "forbidden", message)
}

/// Sidecar provenance describes whole graphs. A partial triple view would see a
/// different load and must not learn the existence, source or size of hidden data.
pub fn allow_graphs(p: &Principal, ds: &Dataset, plan: &Plan, write: bool) -> ApiResult<()> {
    let need = if write { Level::Write } else { Level::Read };
    if !p.can_at(&ds.name, Endpoint::Query, Level::Read)
        || (write && !p.can_at(&ds.name, Endpoint::Upload, need))
    {
        return Err(forbidden(
            "source loads need Query access and replacements need Upload access",
        ));
    }
    let reads = p.view(&ds.name, Endpoint::Query);
    let writes = write.then(|| p.view(&ds.name, Endpoint::Upload)).flatten();
    for graph in plan.files.iter().map(|f| f.graph.as_str()) {
        if reads
            .as_ref()
            .is_some_and(|v| v.hides_triples() || !v.read.allows_named_iri(graph))
            || writes
                .as_ref()
                .is_some_and(|v| v.triples.is_some() || !v.writable_iri(graph))
        {
            return Err(forbidden(
                "source loads require full access to each target graph",
            ));
        }
    }
    Ok(())
}

/// Resolve a recipe among the resources that the caller sees, and require that the
/// caller may load each of them.
fn planned(
    view: &View,
    catalog: &CatalogFile,
    recipe: &Recipe,
    opts: &WriteOptions,
) -> ApiResult<Plan> {
    let check = || opts.check().map_err(crate::http::ApiError::from);
    if view.is_admin() {
        return recipe::plan_checked(catalog, recipe, check);
    }
    let plan = recipe::plan_checked(&view.catalog(catalog.clone()), recipe, check)?;
    for input in &recipe.inputs {
        view.changes(&input.source.resource)?;
    }
    Ok(plan)
}

/// Terms are checked over the whole catalog, so a restricted import blocks a load also
/// when it is hidden from the caller.
fn check_terms(
    view: &View,
    catalog: &CatalogFile,
    plan: &Plan,
    opts: &WriteOptions,
) -> ApiResult<BTreeSet<Pin>> {
    let mut restricted = BTreeSet::new();
    let pins: BTreeSet<&Pin> = plan.files.iter().map(|f| &f.source).collect();
    for pin in pins {
        opts.check()?;
        let report = super::report::license_report(
            catalog,
            &pin.resource,
            Some(&pin.version),
            super::license::Policy::Warn,
        )?;
        if report.unaccepted.iter().any(|id| !view.sees(id)) {
            return Err(err_code(
                StatusCode::FORBIDDEN,
                "license-unaccepted",
                "restricted terms need acceptance for a resource outside the caller's catalog grants",
            ));
        }
        if !report.unaccepted.is_empty() {
            return Err(err_code(
                StatusCode::FORBIDDEN,
                "license-unaccepted",
                format!(
                    "restricted terms need acceptance for {}",
                    report.unaccepted.join(", ")
                ),
            ));
        }
        if report
            .obligations
            .iter()
            .any(|o| o.resource == pin.resource && o.class == super::license::Class::Restricted)
        {
            restricted.insert(pin.clone());
        }
    }
    Ok(restricted)
}

fn fetch_error(detail: impl std::fmt::Display) -> crate::http::ApiError {
    err_code(
        StatusCode::BAD_GATEWAY,
        "source-fetch-failed",
        detail.to_string(),
    )
}

fn download_error(e: sparkles::Error) -> crate::http::ApiError {
    match e {
        sparkles::Error::Timeout => e.into(),
        other => fetch_error(other),
    }
}

pub fn clean_staging(data_dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(data_dir.join(STAGING)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn prepare_manifests(root: &Path) -> io::Result<()> {
    match fs::create_dir(root.join(DIRECTORY)) {
        Ok(()) => sparkles::fsutil::sync_dir(root),
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(root.join(DIRECTORY))?.is_dir() =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn poll_interval(opts: &WriteOptions) -> Duration {
    let poll = Duration::from_millis(20);
    opts.deadline.map_or(poll, |d| {
        poll.min(d.saturating_duration_since(Instant::now()))
    })
}

fn lock_checked<'a, T>(
    lock: &'a parking_lot::Mutex<T>,
    opts: &WriteOptions,
) -> sparkles::Result<parking_lot::MutexGuard<'a, T>> {
    loop {
        opts.check()?;
        if let Some(guard) = lock.try_lock_for(poll_interval(opts)) {
            opts.check()?;
            return Ok(guard);
        }
    }
}

fn read_catalog(st: &AppState, opts: &WriteOptions) -> ApiResult<CatalogFile> {
    let mem = lock_checked(&st.resources.mem, opts)?;
    let catalog = st.resources.load(&mem)?;
    opts.check()?;
    Ok(catalog)
}

async fn until_cancelled<T>(
    future: impl Future<Output = T>,
    opts: &WriteOptions,
) -> sparkles::Result<T> {
    tokio::pin!(future);
    loop {
        opts.check()?;
        tokio::select! {
            result = &mut future => {
                opts.check()?;
                return Ok(result);
            },
            () = tokio::time::sleep(poll_interval(opts)) => {},
        }
    }
}

fn staging_busy() -> crate::http::ApiError {
    err_code(
        StatusCode::SERVICE_UNAVAILABLE,
        "source-staging-busy",
        "source staging memory is busy",
    )
}

/// Charge the complete transport frame while processing it, but only promise
/// disk space for the next write. No frame is retained across a network wait.
fn stage_frame(
    chunk: &[u8],
    meter: &Meter,
    disk: &mut BodyBudget,
    dir: &Path,
    dest: &mut impl Write,
    digest: &mut Sha256,
    opts: &WriteOptions,
) -> ApiResult<()> {
    opts.check()?;
    let _credit = meter.reserve(chunk.len()).map_err(|_| staging_busy())?;
    disk.read(chunk.len())?;
    for block in chunk.chunks(64 << 10) {
        opts.check()?;
        disk.disk(dir, block.len())?;
        digest.update(block);
        dest.write_all(block).map_err(sparkles::Error::from)?;
    }
    opts.check()?;
    Ok(())
}

/// Limit the serialized manifest during encoding. Its credit stays with the
/// worker until publication or rollback, including waits for another writer.
struct ManifestBuffer {
    bytes: Vec<u8>,
    credit: Credit,
}

impl Write for ManifestBuffer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > MAX_MANIFEST_BYTES - self.bytes.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let end = self.bytes.len() + data.len();
        if end > self.credit.bytes() {
            let target = end.next_power_of_two().max(256);
            self.credit.grow(target - self.credit.bytes())?;
            self.bytes.reserve_exact(target - self.bytes.len());
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Archive credentials are scoped to the exact source dataset URL and the
/// operator's chosen name. No request string becomes a file path.
pub fn archive_credential(data: &Path, url: &str, name: &str) -> ApiResult<String> {
    let key = recipe::hash(format!("archive:{name}\n{url}").as_bytes());
    credential(data, &key, true)?.ok_or_else(|| {
        err_code(
            StatusCode::FORBIDDEN,
            "source-credential-required",
            "missing archive credential",
        )
    })
}

/// Whether the operator provisioned a credential for `url`.
pub(super) fn has_credential(data: &Path, url: &str) -> bool {
    let key = recipe::hash(url.as_bytes());
    // an unreadable directory counts as one that holds the credential
    data.join(".source-credentials")
        .join(format!("{key}.bearer"))
        .try_exists()
        .unwrap_or(true)
}

/// Operator-provisioned tokens are bound to the exact catalog URL. Never
/// deserialize a credential from a recipe, or copy one to a manifest or error.
fn credential(data: &Path, key: &str, required: bool) -> ApiResult<Option<String>> {
    let path = data
        .join(".source-credentials")
        .join(format!("{key}.bearer"));
    let unavailable = || {
        err_code(
            StatusCode::FORBIDDEN,
            "source-credential-required",
            "the source requires a valid operator bearer credential",
        )
    };
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound && !required => return Ok(None),
        Err(_) => return Err(unavailable()),
    };
    let mut token = String::new();
    file.take(8193)
        .read_to_string(&mut token)
        .map_err(|_| unavailable())?;
    if token.len() > 8192 {
        return Err(unavailable());
    }
    token.truncate(token.trim_end_matches(['\r', '\n']).len());
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(unavailable());
    }
    Ok(Some(token))
}

mod cache;
mod location;
mod partial;
mod probe;
#[cfg(test)]
mod store_tests;
mod transfer;
pub(super) use cache::{Stored, Totals};
pub(super) use location::Location;
pub use location::SourceConfig;
pub(super) use partial::{Held, Transfers};
pub(super) use probe::{
    Failed, Seen, Validators, fetch, fetch_new, fetchable, host, probe, read_document,
};

/// The digests that the store does not evict now: those of the operator, those that mirrors
/// and retired versions still need, and those of running promotions.
pub(super) fn pins(st: &AppState, opts: &WriteOptions) -> ApiResult<BTreeSet<String>> {
    // first, since a promotion that ends after this has published its manifest
    let mut pins = st.resources.transfers.needed();
    pins.extend(super::usage::retained(st, opts)?);
    pins.extend(
        st.source_store
            .source_pin
            .iter()
            .map(|d| d.to_ascii_lowercase()),
    );
    Ok(pins)
}

/// Run a change that can pin files, such as the retirement of a version, while nothing is
/// evicted. A store that cannot be opened evicts nothing.
pub(super) fn unevicted<T>(st: &AppState, f: impl FnOnce() -> T) -> ApiResult<T> {
    if st.data_dir.as_os_str().is_empty() {
        return Ok(f());
    }
    match cache::Cache::existing(&st.data_dir) {
        Ok(Some(cache)) => cache.unevicted(&WriteOptions::default(), f),
        _ => Ok(f()),
    }
}

/// The sizes of stored objects, each asked for by the SHA-256 digests of some URLs. An
/// object that none of the URLs may read is absent.
pub(super) fn measure(
    st: &AppState,
    wanted: &BTreeMap<String, BTreeSet<String>>,
    opts: &WriteOptions,
) -> ApiResult<BTreeMap<String, Stored>> {
    if wanted.is_empty() || st.data_dir.as_os_str().is_empty() {
        return Ok(BTreeMap::new());
    }
    cache::Cache::existing(&st.data_dir)?
        .map_or_else(|| Ok(BTreeMap::new()), |c| c.measure(wanted, opts))
}

/// The figures of the whole store and of the saved prefixes.
pub(super) fn totals(st: &AppState, opts: &WriteOptions) -> ApiResult<(Totals, Held)> {
    if st.data_dir.as_os_str().is_empty() {
        return Ok(Default::default());
    }
    let totals = match cache::Cache::existing(&st.data_dir)? {
        Some(c) => c.totals(&pins(st, opts)?, st.admission.decoded_meter(), opts)?,
        None => Totals::default(),
    };
    Ok((totals, st.resources.transfers.held(&st.data_dir, opts)?))
}

struct Context<'a> {
    opts: &'a WriteOptions,
    meter: &'a Meter,
    dir: &'a Path,
    limits: &'a crate::state::Limits,
    disk: BodyBudget,
    remaining: u64,
    /// The size in the catalog, which every length has to match.
    pinned: Option<u64>,
    /// The pinned size, or the one the origin reported.
    expected: Option<u64>,
    size: u64,
    digest: Sha256,
    /// The strong entity tag that every answer has to carry, for a file whose digest is
    /// not known yet.
    tag: Option<String>,
    progress: Progress,
}

impl Context<'_> {
    fn check_size(&self, size: u64) -> ApiResult<()> {
        if size > self.remaining {
            return Err(fetch_error("the source download byte limit was exceeded"));
        }
        if self.expected.is_some_and(|n| size > n) {
            return Err(fetch_error("source exceeded its pinned size"));
        }
        Ok(())
    }

    fn stage(&mut self, bytes: &[u8], dest: &mut File) -> ApiResult<()> {
        self.size = self.size.saturating_add(bytes.len() as u64);
        self.check_size(self.size)?;
        stage_frame(
            bytes,
            self.meter,
            &mut self.disk,
            self.dir,
            dest,
            &mut self.digest,
            self.opts,
        )?;
        self.progress.received(self.size, self.expected);
        Ok(())
    }

    /// Rehash saved prefixes without charging disk for a second copy.
    fn copy(&mut self, mut reader: impl Read, mut dest: Option<&mut File>) -> ApiResult<()> {
        let mut buf = [0; 64 << 10];
        let _credit = self.meter.reserve(buf.len()).map_err(|_| staging_busy())?;
        loop {
            self.opts.check()?;
            let n = reader.read(&mut buf).map_err(fetch_error)?;
            if n == 0 {
                return Ok(());
            }
            if let Some(ref mut file) = dest {
                self.stage(&buf[..n], file)?;
            } else {
                self.size += n as u64;
                self.check_size(self.size)?;
                self.disk.read(n)?;
                self.digest.update(&buf[..n]);
            }
        }
    }

    fn verify(&self, digest: &str) -> ApiResult<()> {
        if self.expected.is_some_and(|n| n != self.size)
            || !digest.eq_ignore_ascii_case(&recipe::hex(&self.digest.clone().finalize()))
        {
            return Err(fetch_error(
                "source did not match its pinned size or checksum",
            ));
        }
        Ok(())
    }
}

/// A source read with the server's own authority fails in one way, so that a catalog
/// writer cannot test which files or objects exist. The log keeps the reason.
fn scoped_failure(url: &str, e: crate::http::ApiError) -> crate::http::ApiError {
    if !matches!(
        e.status(),
        StatusCode::BAD_GATEWAY
            | StatusCode::FORBIDDEN
            | StatusCode::PAYLOAD_TOO_LARGE
            | StatusCode::INSUFFICIENT_STORAGE
    ) {
        return e;
    }
    tracing::warn!(target: "sparkles::resources", url, reason = %e.1, "a scoped source failed");
    fetch_error("the source could not be read or did not match its pinned size and checksum")
}

/// What one request's distributions share.
struct Spool<'a> {
    st: &'a AppState,
    data: &'a Path,
    dir: &'a Path,
    policy: &'a OutboundPolicy,
    deadline: Instant,
}

/// One distribution of the plan, after its location and credential checks.
struct Wanted<'a> {
    url: &'a str,
    digest: &'a str,
    token: Option<&'a str>,
    grant: &'a cache::Grant,
}

impl Spool<'_> {
    /// Put the verified raw bytes at `path`. Returns whether any URL may reuse them.
    ///
    /// The store is locked only to read a hit and to install. A transfer holds its own
    /// partial file, so a slow origin delays nothing but loads of the same distribution.
    fn stage(
        &self,
        location: Location,
        wanted: &Wanted<'_>,
        path: &Path,
        context: &mut Context<'_>,
    ) -> ApiResult<bool> {
        let scoped = location.scoped();
        let guard = |e| {
            if scoped {
                scoped_failure(wanted.url, e)
            } else {
                e
            }
        };
        let cache = cache::Cache::open(self.data, self.dir)?;
        if let Some(public) = self.hit(&cache, wanted, path, context).map_err(guard)? {
            return Ok(public);
        }
        let resources = &self.st.resources;
        let (st, opts) = (self.st, context.opts);
        let keep = || pins(st, opts);
        let room = cache::Room {
            limit: st.source_store.source_store_bytes,
            pins: &keep,
        };
        let install = |raw: &Path, context: &mut Context<'_>| {
            context.progress.phase(Phase::Installing);
            cache.install(
                &resources.transfers,
                wanted.digest,
                raw,
                wanted.grant,
                &room,
                context,
            )
        };
        match location {
            #[cfg(unix)]
            Location::File(local) => {
                location::open_local(&local)
                    .and_then(|file| {
                        let mut dest = File::create_new(path).map_err(fetch_error)?;
                        context.copy(file, Some(&mut dest))?;
                        context.verify(wanted.digest)
                    })
                    .map_err(guard)?;
                install(path, context)?;
            }
            #[cfg(not(unix))]
            Location::File(_) => return Err(forbidden("local sources require Unix")),
            remote => {
                let mut partial = partial::Partial::open(
                    &resources.transfers,
                    self.data,
                    wanted.digest,
                    wanted.grant,
                    st.source_store.source_partial_bytes,
                    context.opts,
                )?;
                // Another load can have finished this distribution during the wait.
                let empty = partial.file.metadata().is_ok_and(|m| m.len() == 0);
                if empty
                    && let Some(public) = self.hit(&cache, wanted, path, context).map_err(guard)?
                {
                    partial.discard()?;
                    return Ok(public);
                }
                let result = self
                    .download(remote, wanted, &mut partial, context)
                    .and_then(|()| {
                        context.progress.phase(Phase::Verifying);
                        context.verify(wanted.digest).map_err(|e| (e, true))
                    });
                if let Err((e, wrong)) = result {
                    if wrong || partial.file.metadata().is_ok_and(|m| m.len() == 0) {
                        partial.discard()?;
                    }
                    return Err(guard(e));
                }
                install(&partial.path, context)?;
                fs::rename(&partial.path, path).map_err(fetch_error)?;
            }
        }
        Ok(wanted.grant.public)
    }

    fn hit(
        &self,
        cache: &cache::Cache,
        wanted: &Wanted<'_>,
        path: &Path,
        context: &mut Context<'_>,
    ) -> ApiResult<Option<bool>> {
        let url = &wanted.grant.url;
        let Some(mut reader) = cache.reader(wanted.digest, url, context.meter, context.opts)?
        else {
            return Ok(None);
        };
        context.progress.reused();
        let mut dest = File::create_new(path).map_err(fetch_error)?;
        context.copy(&mut reader, Some(&mut dest))?;
        context.verify(wanted.digest)?;
        Ok(Some(reader.public))
    }

    /// An error says whether the saved prefix is known to be wrong.
    fn download(
        &self,
        location: Location,
        wanted: &Wanted<'_>,
        partial: &mut partial::Partial<'_>,
        context: &mut Context<'_>,
    ) -> Result<(), (crate::http::ApiError, bool)> {
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
            let e = unreadable("the source download runtime is unavailable");
            (e, false)
        })?;
        let opts = context.opts;
        let remote = transfer::Remote::new(
            location,
            self.policy,
            wanted.url,
            wanted.token,
            self.deadline,
        )
        .map_err(|e| (e, false))?;
        let progress = context.progress.clone();
        runtime
            .block_on(until_cancelled(
                progress.follow(remote.download(partial, context, wanted.digest)),
                opts,
            ))
            .map_err(|e| (crate::http::ApiError::from(e), false))?
            .map_err(|e| (e.error, false))
    }
}

/// The outbound policy with the limits of a source transfer.
fn transfer_policy(st: &AppState) -> OutboundPolicy {
    OutboundPolicy {
        timeout: DOWNLOAD_TIME,
        request_timeout: DOWNLOAD_TIME,
        max_response_bytes: DOWNLOAD_LIMIT,
        max_request_bytes: DOWNLOAD_LIMIT,
        ..st.outbound.clone()
    }
}

/// Decide how the server may read `url`: where it is, with which credential, and who may
/// reuse its bytes. A `limited` file comes under restricted terms.
fn opened(
    st: &AppState,
    data: &Path,
    policy: &OutboundPolicy,
    url: &str,
    limited: bool,
) -> ApiResult<(Location, Option<String>, cache::Grant)> {
    let location = Location::parse(url)?;
    location.authorize(&st.source_store)?;
    let datasets = st.open_datasets();
    location.outside(
        std::iter::once(data).chain(datasets.iter().filter_map(|(_, ds)| ds.store.root())),
    )?;
    let key = recipe::hash(url.as_bytes());
    let token = if location.scoped() {
        None
    } else {
        let token = credential(data, &key, limited)?;
        policy
            .check_source_url(url, token.is_some())
            .map_err(download_error)?;
        token
    };
    let grant = cache::Grant {
        public: !location.scoped() && !limited && token.is_none(),
        url: key,
    };
    Ok((location, token, grant))
}

/// Stage every file of the plan and return its path.
fn spool(
    st: &AppState,
    plan: &Plan,
    data: &Path,
    dir: &Path,
    restricted: &BTreeSet<Pin>,
    opts: &WriteOptions,
    progress: &Progress,
) -> ApiResult<Vec<PathBuf>> {
    let policy = transfer_policy(st);
    let deadline = Instant::now()
        .checked_add(policy.request_timeout)
        .ok_or(sparkles::Error::Timeout)?;
    let deadline = opts.deadline.map_or(deadline, |d| d.min(deadline));
    let opts = &WriteOptions {
        deadline: Some(deadline),
        ..opts.clone()
    };
    opts.check()?;
    let spool = Spool {
        st,
        data,
        dir,
        policy: &policy,
        deadline,
    };
    let mut disk = BodyBudget::new(&st.limits);
    disk.disk(dir, 0)?;
    let mut remaining = policy.max_request_bytes;
    let mut paths = Vec::with_capacity(plan.files.len());
    // Bytes staged under a digest serve another URL only on the terms of the store. An
    // empty URL stands for all of them.
    let mut staged: BTreeMap<(String, String), (u64, PathBuf)> = BTreeMap::new();
    for (i, file) in plan.files.iter().enumerate() {
        opts.check()?;
        progress.source(&file.source, i + 1, plan.files.len(), file.byte_size);
        let limited = restricted.contains(&file.source);
        let (location, token, grant) = opened(st, data, &policy, &file.url, limited)?;
        let digest = file.sha256.to_ascii_lowercase();
        let known = [grant.url.as_str(), ""]
            .into_iter()
            .find_map(|url| staged.get(&(digest.clone(), url.to_owned())))
            .cloned();
        let (size, path) = if let Some(known) = known {
            known
        } else {
            let path = dir.join(format!("source-{}", paths.len()));
            let mut context = Context {
                opts,
                meter: st.admission.decoded_meter(),
                dir,
                disk,
                remaining,
                limits: &st.limits,
                pinned: file.byte_size,
                expected: file.byte_size,
                size: 0,
                digest: Sha256::new(),
                tag: None,
                progress: progress.clone(),
            };
            context.check_size(file.byte_size.unwrap_or(0))?;
            let wanted = Wanted {
                url: &file.url,
                digest: &digest,
                token: token.as_deref(),
                grant: &grant,
            };
            let public = spool.stage(location, &wanted, &path, &mut context)?;
            disk = context.disk;
            remaining -= context.size;
            let key = if public { String::new() } else { grant.url };
            let entry = (context.size, path);
            staged.insert((digest, key), entry.clone());
            entry
        };
        if file.byte_size.is_some_and(|expected| size != expected) {
            return Err(fetch_error(format!(
                "source {} did not match its pinned size",
                file.url
            )));
        }
        paths.push(path);
    }
    Ok(paths)
}

/// What the parser reads of each staged file.
fn parsed(st: &AppState, plan: &Plan, paths: Vec<PathBuf>) -> ApiResult<Vec<Source>> {
    let mut sources = Vec::with_capacity(paths.len());
    for (file, path) in plan.files.iter().zip(paths) {
        let graph = NamedNode::new(&file.graph).map_err(|e| super::invalid(e.to_string()))?;
        let format = RdfSyntax::from_name(&file.rdf_format)
            .ok_or_else(|| super::invalid("unrecognized RDF format in source plan"))?;
        let mut source = Source::from_bytes(Vec::new(), format, Some(graph));
        source.data = SourceData::File(path);
        source.name.clone_from(&file.url);
        source.base = Some(file.url.clone());
        source.max_decompressed = st.limits.max_decompressed_bytes;
        source.triples_only = true;
        sources.push(source);
    }
    Ok(sources)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Loaded {
    pub receipt: Receipt,
    manifest: Manifest,
}

/// The plan that `p` may load into `ds` now, and its pins with restricted terms.
pub(super) fn admitted(
    st: &AppState,
    ds: &Dataset,
    p: &Principal,
    recipe: &Recipe,
    previous: Option<&Plan>,
    opts: &WriteOptions,
) -> ApiResult<(Plan, BTreeSet<Pin>)> {
    if ds.branch.is_some() {
        return Err(super::invalid("catalog loads use the main branch").into());
    }
    let view = st.resources.grants.view(p);
    let catalog = read_catalog(st, opts)?;
    let plan = planned(&view, &catalog, recipe, opts)?;
    opts.check()?;
    allow_graphs(p, ds, &plan, true)?;
    if previous.is_some_and(|old| old != &plan) {
        return Err(err_code(
            StatusCode::CONFLICT,
            "source-plan-changed",
            "the catalog no longer resolves to the same pinned files",
        ));
    }
    if previous.is_none() {
        not_retired(&catalog, &plan)?;
    }
    let restricted = check_terms(&view, &catalog, &plan, opts)?;
    Ok((plan, restricted))
}

/// A retired version serves the repetition of an earlier load and no new one.
pub(super) fn not_retired(catalog: &CatalogFile, plan: &Plan) -> ApiResult<()> {
    let pins: BTreeSet<&Pin> = plan.files.iter().map(|f| &f.source).collect();
    for pin in pins {
        if recipe::resolve(catalog, pin)?.1.retired.is_some() {
            return Err(err_code(
                StatusCode::CONFLICT,
                "version-retired",
                format!("{} {} is retired", pin.resource, pin.version),
            ));
        }
    }
    Ok(())
}

/// Refuse a load that `p` may not start, before a task is listed. Returns the resources
/// that the load reads.
pub(super) fn admit(
    st: &AppState,
    ds: &Dataset,
    p: &Principal,
    recipe: &Recipe,
    previous: Option<&Plan>,
) -> ApiResult<BTreeSet<String>> {
    let (plan, _) = admitted(st, ds, p, recipe, previous, &WriteOptions::default())?;
    Ok(plan.files.into_iter().map(|f| f.source.resource).collect())
}

/// Download and verify the plan, recheck catalog terms, and replace the graphs once.
pub fn execute(
    st: &Arc<AppState>,
    ds: &Dataset,
    p: &Principal,
    recipe: Recipe,
    previous: Option<(u64, Plan)>,
    opts: WriteOptions,
) -> ApiResult<Loaded> {
    let progress = Progress::default();
    execute_with(st, ds, p, recipe, previous, opts, &progress, None)
}

/// The digests that a load needs in the store until its commit: all of a promotion, and
/// otherwise those of retired versions, which the commit pins again.
fn needed(
    st: &AppState,
    plan: &Plan,
    promotes: bool,
    opts: &WriteOptions,
) -> ApiResult<BTreeSet<String>> {
    let catalog = read_catalog(st, opts)?;
    let kept = |pin: &Pin| {
        promotes || recipe::resolve(&catalog, pin).is_ok_and(|(_, v)| v.retired.is_some())
    };
    Ok(plan
        .files
        .iter()
        .filter(|f| kept(&f.source))
        .map(|f| f.sha256.to_ascii_lowercase())
        .collect())
}

/// Whether the durable run that a load belongs to may still publish. Returns its requester
/// with the roles of this moment, since a durable principal does not expire with a change of
/// the access policy.
pub(super) type Lease = Arc<dyn Fn() -> sparkles::Result<Principal> + Send + Sync>;

/// The durable run that a load belongs to.
pub(super) struct Promotion {
    /// The [identity](recipe::identity) of the files that were asked for.
    pub files: String,
    pub lease: Lease,
}

/// [`execute`] with its progress and cancellation in a task. A promotion loads a mirror,
/// whose graph only it may write.
#[allow(clippy::too_many_arguments)]
pub(super) fn execute_with(
    st: &Arc<AppState>,
    ds: &Dataset,
    p: &Principal,
    recipe: Recipe,
    previous: Option<(u64, Plan)>,
    mut opts: WriteOptions,
    progress: &Progress,
    promotion: Option<Promotion>,
) -> ApiResult<Loaded> {
    let stop = sparkles::task::Cancellation::from_flags([st.resources.stop.clone()]);
    opts.cancellation = Some(
        opts.cancellation
            .as_ref()
            .map_or_else(|| stop.clone(), |c| c.combine(&stop)),
    );
    opts.check()?;
    let old = previous.as_ref().map(|(_, plan)| plan);
    let (plan, restricted) = admitted(st, ds, p, &recipe, old, &opts)?;
    if promotion
        .as_ref()
        .is_some_and(|run| run.files != recipe::identity(&plan.files))
    {
        return Err(err_code(
            StatusCode::CONFLICT,
            "source-plan-changed",
            "the version no longer names the files that the promotion was asked for",
        ));
    }
    let lease = promotion.map(|run| run.lease);
    let needed = needed(st, &plan, lease.is_some(), &opts)?;
    let _needed = st.resources.transfers.need(needed);

    let data_dir = if st.data_dir.as_os_str().is_empty() {
        ds.store
            .root()
            .ok_or_else(|| super::invalid("catalog loads need a data directory"))?
    } else {
        st.data_dir.as_path()
    };
    let staging = cache::private_dir(data_dir, STAGING).map_err(sparkles::Error::from)?;
    let dir = tempfile::Builder::new()
        .prefix("load-")
        .tempdir_in(&staging)
        .map_err(sparkles::Error::from)?;
    if let Some(root) = ds.store.root() {
        prepare_manifests(root).map_err(sparkles::Error::from)?;
    }
    let paths = spool(
        st,
        &plan,
        data_dir,
        dir.path(),
        &restricted,
        &opts,
        progress,
    )?;
    let sources = parsed(st, &plan, paths)?;
    let graphs = sources
        .iter()
        .map(|s| s.graph.clone())
        .collect::<BTreeSet<_>>();
    let manifest = Manifest {
        format: Format,
        kind: DocumentKind::LoadManifest,
        id: Uuid::new_v4(),
        dataset_id: ds.store.dataset_id(),
        recipe,
        plan,
        reloaded_from: previous.map(|(seq, _)| seq),
        by: p.id(),
    };
    opts.check()?;
    let mut encoded = ManifestBuffer {
        bytes: Vec::new(),
        credit: st.admission.decoded_meter().reserve(0).expect("zero bytes"),
    };
    if let Err(e) = serde_json::to_writer(&mut encoded, &manifest) {
        return Err(match e.io_error_kind() {
            Some(io::ErrorKind::FileTooLarge) => {
                super::Error::Limit("the manifest exceeds 4 MiB".into()).into()
            }
            Some(io::ErrorKind::OutOfMemory) => staging_busy(),
            _ => super::Error::Io(e.to_string()).into(),
        });
    }
    let ManifestBuffer {
        bytes,
        credit: _manifest_credit,
    } = encoded;
    let _manifest_disk = ds
        .store
        .root()
        .map(|root| {
            sparkles::disk::Reservation::new(
                root,
                st.limits.min_free_disk_bytes.unwrap_or(0),
                bytes.len() as u64,
            )
        })
        .transpose()?;
    opts.message = Some(format!("{ANNOTATION}{}", recipe::hash(&bytes)).into());
    // Every fixed target was checked above. These sources accept only single-graph RDF,
    // so the WriteOptions graph mask is unnecessary and would force a transactional load.
    opts.graphs = None;
    let authority = st.clone();
    let principal = p.clone();
    let publication = progress.clone();
    let pins: BTreeSet<String> = manifest
        .plan
        .files
        .iter()
        .map(|f| f.source.resource.clone())
        .collect();
    let held = lease.clone();
    opts.before_publish = Some(sparkles::guard::PublishHook::new(move || {
        let now = held.as_ref().map(|held| held()).transpose()?;
        let principal = now.as_ref().unwrap_or(&principal);
        let view = authority.resources.grants.view(principal);
        if authority.access_current(principal) && pins.iter().all(|id| view.writes(id)) {
            publication.begin_publication()
        } else {
            Err(sparkles::Error::NotPermitted(
                "the caller's authorization changed during the load".into(),
            ))
        }
    }));
    let intent = Intent {
        store: &ds.store,
        memory: &st.resources.loads,
        bytes,
    };
    let now = lease.as_ref().map(|held| held()).transpose()?;
    let view = st.resources.grants.view(now.as_ref().unwrap_or(p));
    let current = read_catalog(st, &opts)?;
    if planned(&view, &current, &manifest.recipe, &opts)? != manifest.plan {
        return Err(err_code(
            StatusCode::CONFLICT,
            "source-plan-changed",
            "the catalog changed during the load",
        ));
    }
    if manifest.reloaded_from.is_none() {
        not_retired(&current, &manifest.plan)?;
    }
    if check_terms(&view, &current, &manifest.plan, &opts)? != restricted {
        return Err(err_code(
            StatusCode::CONFLICT,
            "source-plan-changed",
            "source credential requirements changed during the load",
        ));
    }
    drop(current);
    let _admission = if ds.store.root().is_none() {
        let admission = lock_checked(&st.resources.loads.admission, &opts)?;
        let mut manifests = lock_checked(&st.resources.loads.records, &opts)?;
        manifests.retain(|_, bytes| bytes.strong_count() > 0);
        if manifests.len() >= MAX_MEMORY_MANIFESTS
            || manifests
                .values()
                .try_fold(intent.bytes.len(), |n, m| {
                    n.checked_add(m.upgrade().map_or(0, |bytes| bytes.len()))
                })
                .is_none_or(|n| n > MAX_MEMORY_BYTES)
        {
            return Err(super::Error::Limit(
                "the in-memory source manifest limit is reached".into(),
            )
            .into());
        }
        Some(admission)
    } else {
        None
    };
    let prefixes = crate::settings::resolved(st, ds, &crate::settings::prefixes::PREFIXES);
    let mut install = BTreeMap::new();
    for (prefix, iri) in &manifest.plan.prefixes {
        opts.check()?;
        match prefixes
            .effective
            .get(prefix)
            .and_then(serde_json::Value::as_str)
        {
            Some(old) if old != iri => {
                return Err(err_code(
                    StatusCode::CONFLICT,
                    "prefix-conflict",
                    format!("prefix {prefix} is already bound to {old}"),
                ));
            }
            Some(_)
                if crate::settings::prefixes::keeps(&st.settings.declared(), &ds.name, prefix) => {}
            _ => {
                install.insert(prefix.clone(), iri.clone());
            }
        }
    }
    progress.phase(Phase::Publishing);
    let capability = match &lease {
        Some(held) => {
            held()?;
            let owner = sparkles::managed::OwnerKind::Mirror;
            Some(ds.store.managed_writer(owner, manifest.id)?)
        }
        None => None,
    };
    let receipt = ds
        .store
        .replace_managed(
            ReplaceTarget::Graphs(graphs.into_iter().collect()),
            &sources,
            CommitKind::Load,
            &opts,
            &intent,
            install,
            capability,
        )?
        .1;
    Ok(Loaded { receipt, manifest })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::store::StoreOptions;

    #[test]
    fn a_busy_catalog_lock_obeys_the_load_deadline() {
        let lock = parking_lot::Mutex::new(());
        let held = lock.lock();
        let opts = WriteOptions {
            deadline: Some(Instant::now() + Duration::from_millis(5)),
            ..Default::default()
        };
        assert!(matches!(
            lock_checked(&lock, &opts),
            Err(sparkles::Error::Timeout)
        ));
        drop(held);
        assert!(lock_checked(&lock, &WriteOptions::default()).is_ok());
    }

    #[test]
    fn catalog_staging_shares_memory_and_refuses_low_or_unknown_disk() {
        let dir = tempfile::tempdir().unwrap();
        let meter = Meter::new(128 << 10);
        let opts = WriteOptions::default();
        let limits = crate::state::Limits {
            max_upload_bytes: Some(128 << 10),
            min_free_disk_bytes: None,
            ..Default::default()
        };
        let frame = vec![7; 128 << 10];
        let mut out = Vec::new();
        let mut digest = Sha256::new();
        let mut disk = BodyBudget::new(&limits);
        let other = meter.reserve(1).unwrap();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                stage_frame(
                    &frame,
                    &meter,
                    &mut disk,
                    dir.path(),
                    &mut out,
                    &mut digest,
                    &opts,
                )
            });
            assert_eq!(
                worker.join().unwrap().unwrap_err().status(),
                StatusCode::SERVICE_UNAVAILABLE
            );
        });
        drop(other);
        let mut low = BodyBudget::new(&limits);
        low.reserve = Some(u64::MAX);
        assert_eq!(
            stage_frame(
                &frame,
                &meter,
                &mut low,
                dir.path(),
                &mut out,
                &mut digest,
                &opts
            )
            .unwrap_err()
            .status(),
            StatusCode::INSUFFICIENT_STORAGE
        );
        let mut unknown = BodyBudget::new(&limits);
        assert!(
            stage_frame(
                &frame,
                &meter,
                &mut unknown,
                &dir.path().join("missing"),
                &mut out,
                &mut digest,
                &opts
            )
            .is_err()
        );
        assert!(out.is_empty());
        assert!(
            stage_frame(
                &frame,
                &meter,
                &mut disk,
                dir.path(),
                &mut out,
                &mut digest,
                &opts
            )
            .is_ok()
        );
        assert_eq!(
            stage_frame(
                &[1],
                &meter,
                &mut disk,
                dir.path(),
                &mut out,
                &mut digest,
                &opts
            )
            .unwrap_err()
            .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(out, frame);
        assert_eq!(digest.finalize(), Sha256::digest(&frame));
        assert!(meter.reserve(frame.len()).is_ok());
    }

    #[test]
    fn cancellation_between_staging_writes_releases_the_whole_frame() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct CancelAfterWrite(Arc<AtomicBool>, usize);
        impl Write for CancelAfterWrite {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.1 += buf.len();
                self.0.store(true, Ordering::Relaxed);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let meter = Meter::new(256 << 10);
        let mut out = CancelAfterWrite(Arc::new(AtomicBool::new(false)), 0);
        let opts = WriteOptions {
            cancel: Some(out.0.clone()),
            ..Default::default()
        };
        let mut disk = BodyBudget::new(&crate::state::Limits::default());
        let error = stage_frame(
            &vec![1; 256 << 10],
            &meter,
            &mut disk,
            dir.path(),
            &mut out,
            &mut Sha256::new(),
            &opts,
        )
        .unwrap_err();
        assert_eq!(error.audit_code(), "cancelled");
        assert_eq!(out.1, 64 << 10);
        assert!(meter.reserve(256 << 10).is_ok());
    }

    #[tokio::test]
    async fn download_wait_rechecks_cancellation_on_completion_and_obeys_deadline() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let flag = Arc::new(AtomicBool::new(false));
        let opts = WriteOptions {
            cancel: Some(flag.clone()),
            ..Default::default()
        };
        let done = async { flag.store(true, Ordering::Relaxed) };
        assert!(matches!(
            until_cancelled(done, &opts).await,
            Err(sparkles::Error::Cancelled)
        ));
        let opts = WriteOptions {
            deadline: Some(Instant::now() + Duration::from_millis(5)),
            ..Default::default()
        };
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            until_cancelled(std::future::pending::<()>(), &opts),
        )
        .await
        .unwrap();
        assert!(matches!(result, Err(sparkles::Error::Timeout)));
    }

    #[test]
    fn manifest_growth_reserves_before_allocation_and_rolls_back_on_drop() {
        let meter = Meter::new(512);
        let mut buf = ManifestBuffer {
            bytes: Vec::new(),
            credit: meter.reserve(0).unwrap(),
        };
        buf.write_all(&[0; 300]).unwrap();
        assert!(meter.reserve(1).is_err());
        assert_eq!(
            buf.write_all(&[0; 213]).unwrap_err().kind(),
            io::ErrorKind::OutOfMemory
        );
        assert_eq!(
            buf.write_all(&vec![0; MAX_MANIFEST_BYTES])
                .unwrap_err()
                .kind(),
            io::ErrorKind::FileTooLarge
        );
        assert_eq!(buf.bytes.len(), 300);
        drop(buf);
        assert!(meter.reserve(512).is_ok());
    }

    #[test]
    fn a_failed_manifest_write_refuses_publication_until_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        prepare_manifests(dir.path()).unwrap();
        let head = store.head_commit().seq;
        let path = location(dir.path(), head + 1);
        let blocked = path.with_extension("tmp");
        fs::create_dir(&blocked).unwrap();
        let memory = MemoryManifests::default();
        let intent = Intent {
            store: &store,
            memory: &memory,
            bytes: b"manifest".to_vec(),
        };
        let input = Source::from_bytes(
            b"<urn:s> <urn:p> <urn:o> .".to_vec(),
            oxrdfio::RdfFormat::NTriples,
            None,
        );
        let failed = store.replace_with_intent(
            ReplaceTarget::Default,
            std::slice::from_ref(&input),
            CommitKind::Load,
            &WriteOptions::default(),
            &intent,
            BTreeMap::new(),
        );
        assert!(failed.is_err());
        assert!(!path.exists());
        assert_eq!(store.head_commit().seq, head);
        assert!(matches!(
            store.try_write_with(CommitKind::Transaction, WriteOptions::default()),
            Err(sparkles::Error::Poisoned)
        ));
        drop(store);
        fs::remove_dir(blocked).unwrap();

        let reopened = Store::open(dir.path(), StoreOptions::default()).unwrap();
        assert_eq!(reopened.head_commit().seq, head);
        reopened.load(&[input]).unwrap();
        assert_eq!(reopened.head_commit().seq, head + 1);
    }
}
