//! Node-API bridge. Shared globals contain Rust-only values, never JavaScript handles.
/// The library's own allocations go to mimalloc when the feature is on. The host runtime keeps
/// its own heap, so this changes only the native side's allocations.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: sparkles_alloc::Mimalloc = sparkles_alloc::Mimalloc;

mod admin;
#[cfg(feature = "backup")]
mod backups;
mod catalog;
mod credit;
mod describe;
mod environment;
mod input;
mod prepared;
mod progress;
mod rdf;
mod streams;
mod terms;
mod utilities;
mod wire;
pub use utilities::{build_info, utility};

use credit::Budget;
use napi::bindgen_prelude::*;
use napi_derive::napi;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sparkles::embed::{GraphMatch, QuadPattern, TxnWorker};
use sparkles::guard::WriteOptions;
use sparkles::reasoning::policy as inference;
use sparkles::sparql::{QueryKind, QueryOptions, QueryResult};
use sparkles::{Dataset, Error as EngineError};
use sparkles_binding_support::{live_wire, services};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use wire::{RowAbove, TermTable, WireBatch};

fn err(e: EngineError) -> napi::Error {
    use sparkles::{ErrorCategory as C, ErrorExt};
    let kind = match &e {
        EngineError::Component(c) if c.component == "memory" => {
            sparkles::agent_memory::error_class(c)
        }
        _ => match e.category() {
            C::SparqlSyntax => "SparqlSyntaxError",
            C::RdfSyntax => "RdfSyntaxError",
            C::Invalid => "InvalidInputError",
            C::Unsupported | C::HistoryUnsupported => "UnsupportedError",
            C::Timeout => "QueryTimeoutError",
            C::Cancelled => "CancelledError",
            C::WriterBusy => "BusyError",
            C::Conflict | C::PreconditionFailed => "ConflictError",
            C::NotFound | C::HistoryGone => "NotFoundError",
            C::NotPermitted => "PermissionDeniedError",
            C::BudgetExceeded => "BudgetExceededError",
            C::Locked => "DatasetLockedError",
            C::WriteRejected | C::GuardMissing => "WriteRejectedError",
            C::Service => "ServiceError",
            // `js/common` does not define `BackupError` yet; keep `StorageError` with `details.code`.
            C::Io | C::Corrupt | C::Poisoned | C::StorageFull | C::Backup | C::Internal => {
                "StorageError"
            }
            _ => "StorageError",
        },
    };
    let retryable = e.is_retryable();
    let mut details = match &e {
        EngineError::Rejected(r) => json!({ "validation": r.summary, "head": r.head.to_string() }),
        EngineError::BudgetExceeded(b) => json!({
            "budget": b.kind.as_str(),
            "retryable": retryable,
            "limit": b.limit.to_string(),
            "requested": b.requested.to_string(),
        }),
        EngineError::Locked { path, pid } => json!({ "path": path, "pid": pid }),
        // Manchester text that does not read: its reason, its span in UTF-16 code units
        // and the candidates of an ambiguous name, as HTTP answers them
        #[cfg(feature = "ontology")]
        EngineError::Component(c) if c.code == "invalid-manchester" => c
            .source
            .as_ref()
            .and_then(|s| {
                s.downcast_ref::<sparkles::handles::ontology::dl_query::ManchesterFailure>()
            })
            .map(|f| f.json())
            .unwrap_or_else(|| json!({})),
        EngineError::Component(c) if c.component == "classifier" => json!({ "code": c.code }),
        EngineError::Branch(b) => json!({ "code": b.code }),
        EngineError::HistoryGone(_) => json!({ "code": e.code() }),
        EngineError::Managed(m) => json!({ "code": m.code }),
        EngineError::Io(io) => json!({
            "errno": io.raw_os_error(),
            "code": if io.kind() == std::io::ErrorKind::NotFound {"ENOENT"} else {"EIO"},
        }),
        _ => json!({}),
    };
    if let Some(fields) = details.as_object_mut() {
        fields.entry("code").or_insert_with(|| json!(e.code()));
        fields
            .entry("retryable")
            .or_insert_with(|| json!(retryable));
    }
    coded(kind, &e.to_string(), details)
}
/// A JavaScript error of `kind`, which `nativeError` turns into its class.
fn coded(kind: &str, message: &str, details: Value) -> napi::Error {
    napi::Error::new(
        Status::GenericFailure,
        json!({ "kind": kind, "message": message, "details": details }).to_string(),
    )
}
fn invalid(m: impl Into<String>) -> napi::Error {
    err(EngineError::invalid(m))
}
/// A failure inside the addon, such as a panic in a native task, rather than in the input.
fn internal(m: impl std::fmt::Display) -> napi::Error {
    coded("InternalError", &m.to_string(), json!({}))
}
fn parse(s: &str) -> napi::Result<Value> {
    serde_json::from_str(s).map_err(|e| invalid(e.to_string()))
}
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> sparkles::Result<T> + Send + 'static,
) -> napi::Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| internal(format!("a native task failed: {e}")))?
        .map_err(err)
}
// Facade backup methods intentionally reject calls entered in a Tokio runtime.
// A dedicated Rust thread keeps those blocking bridges outside the addon runtime.
#[cfg(feature = "backup")]
async fn off_runtime<T: Send + 'static>(
    f: impl FnOnce() -> sparkles::Result<T> + Send + 'static,
) -> napi::Result<T> {
    let (send, recv) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("sparkles-node-backup".into())
        .spawn(move || {
            let _ = send.send(f());
        })
        .map_err(|e| err(e.into()))?;
    recv.await
        .map_err(|_| internal("the backup worker ended without a result"))?
        .map_err(err)
}
fn lossless(mut v: Value) -> Value {
    match &mut v {
        Value::Number(n) => {
            if let Some(n) = n.as_u64() {
                return Value::String(n.to_string());
            }
        }
        Value::Array(a) => {
            for item in a {
                *item = lossless(item.take());
            }
        }
        Value::Object(o) => {
            for item in o.values_mut() {
                *item = lossless(item.take());
            }
        }
        _ => {}
    }
    v
}
fn receipt(r: &sparkles::commit::Receipt) -> Value {
    lossless(serde_json::to_value(r).expect("receipt serializes"))
}

#[napi]
pub struct Cancellation {
    flag: Arc<AtomicBool>,
    resources: Arc<environment::Resources>,
    /// The DESCRIBE callback of the token's query.
    describe: Mutex<Option<Arc<describe::Bridge>>>,
}
#[napi]
impl Cancellation {
    #[napi(constructor)]
    pub fn new(env: napi::Env) -> napi::Result<Self> {
        let flag = Arc::new(AtomicBool::new(false));
        let resources = environment::resources(env)?;
        resources.flag(&flag);
        Ok(Self {
            flag,
            resources,
            describe: Default::default(),
        })
    }
    #[napi]
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }
}

fn checked_unit(v: &Value, key: &str, max: u64) -> sparkles::Result<Option<u64>> {
    v.get(key)
        .map(|value| {
            value
                .as_u64()
                .filter(|n| (1..=max).contains(n))
                .ok_or_else(|| {
                    EngineError::invalid(format!("{key} must be a positive integer up to {max}"))
                })
        })
        .transpose()
}

fn operation_deadline(v: &Value) -> sparkles::Result<Option<Instant>> {
    if v["timeout"].as_u64() == Some(0) {
        return Err(EngineError::Timeout);
    }
    checked_unit(v, "timeout", i32::MAX as u64)?
        .map(|ms| {
            Instant::now()
                .checked_add(Duration::from_millis(ms))
                .ok_or_else(|| EngineError::invalid("timeout is too large"))
        })
        .transpose()
}

fn write_options(v: &Value, flag: Arc<AtomicBool>) -> sparkles::Result<WriteOptions> {
    write_options_until(v, flag, operation_deadline(v)?)
}

fn write_options_until(
    v: &Value,
    flag: Arc<AtomicBool>,
    deadline: Option<Instant>,
) -> sparkles::Result<WriteOptions> {
    let mut o = WriteOptions {
        deadline,
        cancel: Some(flag),
        no_wait: v["noWait"].as_bool().unwrap_or(false),
        message: v["message"].as_str().map(Arc::from),
        ..Default::default()
    };
    if v["dryRun"] == true || v["dryRun"].is_object() {
        o.dry_run = Some(sparkles::preview::DryRun {
            changes: v["dryRun"]["changes"].as_u64().unwrap_or(0).min(10000) as usize,
            max_changes: v["dryRun"]["maxChanges"].as_u64().unwrap_or(10000),
            ..Default::default()
        });
    }
    if let Some(head) = v["ifHead"].as_str() {
        let head: u64 = head
            .parse()
            .map_err(|_| EngineError::invalid("invalid ifHead"))?;
        o.precondition = Some(sparkles::guard::Precondition::new(move |s| {
            if s.commit == head {
                Ok(())
            } else {
                Err(EngineError::PreconditionFailed(
                    "the dataset head changed".into(),
                ))
            }
        }));
    }
    Ok(o)
}
fn query_options(
    v: &Value,
    flag: Arc<AtomicBool>,
    deadline: Option<Instant>,
) -> sparkles::Result<QueryOptions> {
    if deadline.is_some_and(|d| d <= Instant::now()) {
        return Err(EngineError::Timeout);
    }
    let mut o = QueryOptions {
        deadline,
        cancel: Some(flag.clone()),
        write: write_options_until(v, flag, deadline)?,
        union_default_graph: v["unionDefaultGraph"].as_bool(),
        no_cache: v["noCache"].as_bool().unwrap_or(false),
        base_iri: v["baseIri"].as_str().map(str::to_string),
        ..Default::default()
    };
    const MAX_SAFE: u64 = (1 << 53) - 1;
    sparkles::Budgets {
        timeout: None,
        max_rows: checked_unit(v, "maxRows", MAX_SAFE.min(usize::MAX as u64))?.map(|n| n as usize),
        max_memory_bytes: checked_unit(v, "maxMemoryBytes", MAX_SAFE)?,
        max_rows_produced: checked_unit(v, "maxRowsProduced", MAX_SAFE)?,
        max_spill_bytes: None,
    }
    .apply(&mut o);
    if let Some(m) = v["aggregateErrors"].as_str() {
        o.aggregate_errors = Some(m.parse()?);
    } else if !v["aggregateErrors"].is_null() {
        return Err(EngineError::invalid("aggregateErrors must be a string"));
    }
    if let Some(p) = v["prefixes"].as_object() {
        for (k, val) in p {
            o.prefixes.push((
                k.clone(),
                val.as_str()
                    .ok_or_else(|| EngineError::invalid("prefix must be a string"))?
                    .into(),
            ));
        }
    }
    if let Some(b) = v["bindings"].as_object() {
        for (k, val) in b {
            o.initial_bindings.push((k.clone(), terms::term(val)?));
        }
    }
    for (key, target) in [
        ("defaultGraph", &mut o.default_graph_uris),
        ("namedGraphs", &mut o.named_graph_uris),
    ] {
        if let Some(values) = v[key].as_array() {
            for value in values {
                target.push(
                    value
                        .as_str()
                        .ok_or_else(|| EngineError::invalid("graph must be a string"))?
                        .into(),
                );
            }
        }
    }
    Ok(o)
}

/// Apply the view after resolving defaults, so an explicit false cannot be
/// undone when a dataset or transaction fills in missing query options.
fn read_options(
    ds: &Dataset,
    v: &Value,
    flag: Arc<AtomicBool>,
    write_view: bool,
    deadline: Option<Instant>,
) -> sparkles::Result<QueryOptions> {
    resolved_read_options(ds, v, flag, write_view, deadline).map(|(opts, _)| opts)
}

fn resolved_read_options(
    ds: &Dataset,
    v: &Value,
    flag: Arc<AtomicBool>,
    write_view: bool,
    deadline: Option<Instant>,
) -> sparkles::Result<(QueryOptions, Option<inference::Effective>)> {
    let mut opts = query_options(v, flag, deadline)?;
    let include = v
        .get("includeInferred")
        .filter(|value| !value.is_null())
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| EngineError::invalid("includeInferred must be boolean"))
        })
        .transpose()?;
    let mut policy: inference::Overrides = match v.get("inference") {
        Some(value) => {
            // A nonfinite JavaScript number arrives as JSON null. It must
            // never become an omitted override during Option deserialization.
            for key in ["maxDerived", "max_derived"] {
                checked_unit(value, key, (1 << 53) - 1)?;
            }
            serde_json::from_value(value.clone())
                .map_err(|e| EngineError::invalid(format!("invalid inference options: {e}")))?
        }
        None => Default::default(),
    };
    policy.inherit_materialized = true;
    let effective = if write_view {
        if !v["at"].is_null() {
            return Err(EngineError::invalid(
                "a transaction cannot read a historical snapshot",
            ));
        }
        policy.apply_write(ds, include, &mut opts)?;
        None
    } else {
        Some(policy.apply(ds, include, &mut opts)?)
    };
    // Inference resolution sampled the dataset defaults. Overlay only the fields
    // supplied by this read, even when an explicit value equals a built-in default.
    if let Some(value) = v.get("describe") {
        use sparkles::sparql::describe::{DescribeMode, DescribeOptions};
        let mut callback = None;
        if let Some(mode) = value.as_str() {
            opts.describe.mode = DescribeMode::parse(mode)?;
        } else {
            let mut value = value.clone();
            callback = value
                .as_object_mut()
                .and_then(|options| options.remove("callback"))
                .and_then(|id| id.as_u64());
            let request: DescribeOptions = serde_json::from_value(value.clone())
                .map_err(|e| EngineError::invalid(e.to_string()))?;
            if value.get("mode").is_some() {
                opts.describe.mode = request.mode;
            }
            if value.get("labels").is_some() {
                opts.describe.labels = request.labels;
            }
            if value.get("reifiers").is_some() {
                opts.describe.reifiers = request.reifiers;
            }
            opts.describe = opts
                .describe
                .lowered(request.max_triples, request.max_depth);
        }
        ds.select_describe_handler(&mut opts);
        if let Some(id) = callback {
            describe::attach(&mut opts, id)?;
        }
    }
    Ok((opts, effective))
}

fn query_snapshot(
    ds: &Dataset,
    v: &Value,
    opts: &mut QueryOptions,
) -> sparkles::Result<Arc<sparkles::store::Snapshot>> {
    let Some(at) = v["at"].as_str() else {
        return Ok(ds.snapshot());
    };
    let at = at.parse()?;
    let prep = sparkles::access::Preparation::for_request(opts)?;
    let snapshot = ds.store().snapshot_at_controlled(&at, &prep)?;
    // The snapshot retains its replay reservation for the life of the query.
    opts.max_memory_bytes = opts
        .max_memory_bytes
        .map(|cap| cap.saturating_sub(prep.used()));
    Ok(snapshot)
}

fn eager_query(
    ds: &Dataset,
    text: &str,
    v: &Value,
    flag: Arc<AtomicBool>,
    deadline: Option<Instant>,
) -> sparkles::Result<QueryResult> {
    let mut opts = read_options(ds, v, flag, false, deadline)?;
    sparkles::sparql::query(query_snapshot(ds, v, &mut opts)?, text, &opts)
}
/// How a query with options `v` runs, by the one execution policy. The default is
/// automatic execution, and a write transaction (`in_transaction`) has no cursors.
fn execution(v: &Value, in_transaction: bool) -> napi::Result<sparkles::sparql::ExecutionMode> {
    use sparkles::sparql::{Consumer, ExecutionMode, PolicyError};
    let requested = match v["execution"].as_str() {
        None => None,
        Some(name) => match ExecutionMode::parse(name) {
            Some(mode) => Some(mode),
            // a transaction refuses every mode but eager with its own message
            None if in_transaction => {
                return Err(invalid(PolicyError::CursorInTransaction.message()));
            }
            None => return Err(invalid("execution must be eager, streaming or auto")),
        },
    };
    sparkles::sparql::choose_execution(&Consumer {
        in_transaction,
        ..Consumer::requesting(requested)
    })
    .map_err(|e| invalid(e.message()))
}
type OpenCursor = sparkles::sparql::QueryExecution;

/// Open a query that the policy runs as a cursor or automatically (`mode`).
fn open_query_cursor(
    deadline: Option<Instant>,
    ds: &Dataset,
    text: &str,
    v: &Value,
    flag: Arc<AtomicBool>,
    mode: sparkles::sparql::ExecutionMode,
) -> sparkles::Result<OpenCursor> {
    let opts = read_options(ds, v, flag, false, deadline)?;
    open_cursor_with(ds, text, v, opts, mode)
}

fn open_cursor_with(
    ds: &Dataset,
    text: &str,
    v: &Value,
    mut opts: QueryOptions,
    mode: sparkles::sparql::ExecutionMode,
) -> sparkles::Result<OpenCursor> {
    let cursor_opts = cursor_options(v)?;
    sparkles::sparql::query_execution(
        query_snapshot(ds, v, &mut opts)?,
        text,
        &opts,
        &cursor_opts,
        mode,
    )
}

fn cursor_options(v: &Value) -> sparkles::Result<sparkles::sparql::CursorOptions> {
    Ok(sparkles_binding_support::prepared::cursor_options(
        v["batchSize"]
            .as_u64()
            .unwrap_or(4096)
            .try_into()
            .map_err(|_| EngineError::invalid("batchSize is too large"))?,
        v["batchBytes"]
            .as_u64()
            .unwrap_or(1 << 20)
            .try_into()
            .map_err(|_| EngineError::invalid("batchBytes is too large"))?,
        v["allowMaterialization"].as_bool() != Some(false),
    ))
}

fn normalize_store_options(mut v: Value) -> Value {
    let defaults = sparkles::store::StoreOptions::default();
    if v["unionDefaultGraph"].is_null() {
        v["unionDefaultGraph"] = json!(defaults.union_default_graph)
    }
    if v["cacheBytes"].is_null() {
        v["cacheBytes"] = json!(defaults.cache_bytes)
    }
    if v["groupCommit"].is_null() {
        v["groupCommit"] = json!(defaults.group_commit)
    }
    v
}
struct Shared {
    ds: Dataset,
    writers: Arc<Semaphore>,
    options: Value,
}
static STORES: LazyLock<Mutex<HashMap<PathBuf, Weak<Shared>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// The permits of running queries, one per query executing on a blocking thread. The
/// default is the number of cores, and `setMaxConcurrentQueries` changes it. A streaming
/// cursor takes a permit only while it opens and while it computes a batch, so an idle
/// cursor never blocks other queries.
static READERS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(default_query_limit())));
/// The query limit, and the permits a lowered limit still has to take back from running
/// queries. Changes to both and the release of a permit happen under this lock.
static READER_LIMIT: LazyLock<Mutex<ReaderLimit>> = LazyLock::new(|| {
    Mutex::new(ReaderLimit {
        limit: default_query_limit(),
        debt: 0,
    })
});
fn default_query_limit() -> usize {
    std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(4)
}
struct ReaderLimit {
    limit: usize,
    debt: usize,
}
/// A query permit. While a lowered limit is owed permits, dropping one forgets it
/// instead of giving it back.
pub(crate) struct ReaderPermit(Option<OwnedSemaphorePermit>);
impl Drop for ReaderPermit {
    fn drop(&mut self) {
        let mut l = READER_LIMIT.lock();
        if let Some(p) = self.0.take() {
            if l.debt > 0 {
                l.debt -= 1;
                p.forget();
            } else {
                // Give the permit back before unlocking, so a concurrent lowering
                // either sees it free or counts it as owed.
                drop(p);
            }
        }
    }
}
pub(crate) fn try_reader() -> Option<ReaderPermit> {
    READERS
        .clone()
        .try_acquire_owned()
        .ok()
        .map(|p| ReaderPermit(Some(p)))
}
/// Set the number of queries that may run at once. Lowering the limit takes back free
/// permits at once and the rest as running queries finish, so no query starts until
/// fewer than the new limit run.
#[napi]
pub fn set_max_concurrent_queries(limit: u32) -> napi::Result<()> {
    if limit == 0 || limit as usize > Semaphore::MAX_PERMITS {
        return Err(invalid("maxConcurrentQueries must be a positive integer"));
    }
    let limit = limit as usize;
    let mut l = READER_LIMIT.lock();
    if limit > l.limit {
        let raise = limit - l.limit;
        let paid = raise.min(l.debt);
        l.debt -= paid;
        READERS.add_permits(raise - paid);
    } else {
        let lower = l.limit - limit;
        l.debt += lower - READERS.forget_permits(lower);
    }
    l.limit = limit;
    Ok(())
}
async fn query_permit(
    v: &Value,
    flag: &AtomicBool,
    deadline: Option<Instant>,
) -> napi::Result<ReaderPermit> {
    let p = permit_until(READERS.clone(), v, flag, deadline, || false).await?;
    Ok(ReaderPermit(Some(p)))
}
/// The permit of a write to `shared`, which a transaction keeps until it ends. While a
/// query of that transaction waits for a DESCRIBE callback, a write that waits for the
/// permit is refused, also when it was queued before the callback started. The callback may
/// be waiting for the write, and the store sees only the writes that have the permit.
async fn writer_permit(
    shared: &Shared,
    v: &Value,
    flag: &AtomicBool,
    deadline: Option<Instant>,
) -> napi::Result<OwnedSemaphorePermit> {
    let refused = || shared.ds.store().writer_waits_for_callback();
    permit_until(shared.writers.clone(), v, flag, deadline, refused).await
}

/// Wait for a permit of `s` until the wait is cancelled, reaches its deadline or is
/// `refused`.
async fn permit_until(
    s: Arc<Semaphore>,
    v: &Value,
    flag: &AtomicBool,
    deadline: Option<Instant>,
    refused: impl Fn() -> bool,
) -> napi::Result<OwnedSemaphorePermit> {
    let acquire = s.clone().acquire_owned();
    tokio::pin!(acquire);
    loop {
        if flag.load(Ordering::Relaxed) {
            return Err(err(EngineError::Cancelled));
        }
        if deadline.is_some_and(|d| d <= Instant::now()) {
            return Err(err(EngineError::Timeout));
        }
        if v["noWait"].as_bool() == Some(true) {
            return s
                .try_acquire_owned()
                .map_err(|_| err(EngineError::WriterBusy));
        }
        let poll = Duration::from_millis(10);
        let wait = deadline.map_or(poll, |d| {
            poll.min(d.saturating_duration_since(Instant::now()))
        });
        if wait.is_zero() {
            return Err(err(EngineError::Timeout));
        }
        if let Ok(p) = tokio::time::timeout(wait, &mut acquire).await {
            if deadline.is_some_and(|d| d <= Instant::now()) {
                return Err(err(EngineError::Timeout));
            }
            return p.map_err(|e| invalid(e.to_string()));
        }
        if refused() {
            return Err(err(EngineError::WriterBusy));
        }
    }
}
#[napi]
pub struct NativeDataset {
    shared: Mutex<Option<Arc<Shared>>>,
    read_only: bool,
    /// the terms that this handle's JavaScript side refers to by number (`input.rs`)
    handles: Arc<input::Handles>,
    /// what a clone that asked for the job records took of them
    cloned_jobs: Option<sparkles::store::ClonedJobs>,
}
impl NativeDataset {
    fn get(&self, write: bool) -> napi::Result<Arc<Shared>> {
        if write && self.read_only {
            return Err(err(EngineError::NotPermitted(
                "dataset is read-only".into(),
            )));
        }
        self.shared
            .lock()
            .clone()
            .ok_or_else(|| invalid("dataset is closed"))
    }
}
#[napi]
impl NativeDataset {
    #[napi(factory)]
    pub fn memory(options: String) -> napi::Result<Self> {
        let v = parse(&options)?;
        let opts = sparkles::store::StoreOptions {
            union_default_graph: v["unionDefaultGraph"].as_bool().unwrap_or(false),
            ..Default::default()
        };
        let ds = Dataset::from_store(sparkles::store::Store::in_memory(opts));
        Ok(Self {
            read_only: v["readOnly"].as_bool().unwrap_or(false),
            handles: Default::default(),
            cloned_jobs: None,
            shared: Mutex::new(Some(Arc::new(Shared {
                ds,
                writers: Arc::new(Semaphore::new(1)),
                options: v,
            }))),
        })
    }
    #[napi(factory)]
    pub async fn open(path: String, options: String) -> napi::Result<Self> {
        let v = normalize_store_options(parse(&options)?);
        let read_only = v["readOnly"].as_bool().unwrap_or(false);
        let shared = blocking(move || {
            let path = Path::new(&path);
            std::fs::create_dir_all(path)?;
            let key = std::fs::canonicalize(path)?;
            // Opening is single-flight. This Rust-only lock never invokes JavaScript.
            let mut stores = STORES.lock();
            stores.retain(|_, value| value.strong_count() > 0);
            if let Some(shared) = stores.get(&key).and_then(Weak::upgrade) {
                if shared.options["unionDefaultGraph"] != v["unionDefaultGraph"]
                    || shared.options["cacheBytes"] != v["cacheBytes"]
                    || shared.options["groupCommit"] != v["groupCommit"]
                {
                    return Err(EngineError::invalid(
                        "dataset open options differ from the existing handle",
                    ));
                }
                return Ok(shared);
            }
            if let Some(shared) = catalog::shared_for_path(&key, &v)? {
                stores.insert(key, Arc::downgrade(&shared));
                return Ok(shared);
            }
            let defaults = sparkles::store::StoreOptions::default();
            let o = sparkles::store::StoreOptions {
                union_default_graph: v["unionDefaultGraph"].as_bool().unwrap_or(false),
                cache_bytes: v["cacheBytes"].as_u64().unwrap_or(defaults.cache_bytes),
                group_commit: v["groupCommit"].as_bool().unwrap_or(defaults.group_commit),
                ..defaults
            };
            let shared = Arc::new(Shared {
                ds: Dataset::open_with(&key, o)?,
                writers: Arc::new(Semaphore::new(1)),
                options: v,
            });
            stores.insert(key, Arc::downgrade(&shared));
            Ok(shared)
        })
        .await?;
        Ok(Self {
            shared: Mutex::new(Some(shared)),
            read_only,
            handles: Default::default(),
            cloned_jobs: None,
        })
    }
    /// The counts of the job records copied into this clone as JSON, or null.
    #[napi]
    pub fn cloned_jobs(&self) -> napi::Result<Option<String>> {
        self.cloned_jobs
            .map(|jobs| serde_json::to_string(&jobs).map_err(|e| invalid(e.to_string())))
            .transpose()
    }
    #[napi]
    pub fn identity(&self) -> napi::Result<String> {
        Ok(self.get(false)?.ds.dataset_id().to_string())
    }
    #[napi]
    pub async fn close(&self) -> napi::Result<()> {
        let shared = self.shared.lock().take();
        blocking(move || {
            drop(shared);
            Ok(())
        })
        .await
    }
    #[napi]
    pub async fn query(
        &self,
        text: String,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<NativeResult> {
        let shared = self.get(false)?;
        let v = parse(&options)?;
        let flag = cancel.flag.clone();
        let deadline = operation_deadline(&v).map_err(err)?;
        let mode = execution(&v, false)?;
        match mode {
            sparkles::sparql::ExecutionMode::Eager => {}
            sparkles::sparql::ExecutionMode::Auto => {
                // Auto SELECT computes its first wire frame under the opening permit.
                let permit = query_permit(&v, &flag, deadline).await?;
                let first = first_batch_option(&v);
                let cancellation = flag.clone();
                let result = blocking(move || {
                    match open_query_cursor(deadline, &shared.ds, &text, &v, flag, mode)? {
                        sparkles::sparql::QueryExecution::Eager(result) => {
                            NativeResult::query(result.into_result()).with_first(first)
                        }
                        cursor => {
                            let result = NativeResult::streaming(cursor, cancellation)?;
                            if let Some(Cursor {
                                rows: Rows::Streaming(state),
                                ..
                            }) = result.cursor.lock().as_mut()
                            {
                                state.continued = v["continueTerms"].as_bool() == Some(true);
                            }
                            // Opening already owns a permit. Preserve the point at
                            // which iteration failures surface to the JS caller.
                            if let Some((rows, bytes)) = first
                                && result.is_select()
                            {
                                match pull(
                                    &result.cursor,
                                    &result.statistics,
                                    &result.cancel,
                                    &result.close_requested,
                                    rows,
                                    bytes,
                                ) {
                                    Ok(Some(batch)) => *result.first.lock() = Some(batch),
                                    Ok(None) => {
                                        *result.first.lock() =
                                            Some(TermTable::new(Budget::Scan)?.finish(
                                                vec![],
                                                0,
                                                0,
                                                true,
                                            )?)
                                    }
                                    Err(e) => *result.first_error.lock() = Some(e),
                                }
                            }
                            Ok(result)
                        }
                    }
                })
                .await?;
                drop(permit);
                return Ok(result);
            }
            sparkles::sparql::ExecutionMode::Streaming => {
                let permit = query_permit(&v, &flag, deadline).await?;
                let cancellation = flag.clone();
                let cursor = blocking(move || {
                    open_query_cursor(deadline, &shared.ds, &text, &v, flag, mode)
                })
                .await?;
                drop(permit);
                return NativeResult::streaming(cursor, cancellation).map_err(err);
            }
        }
        let _permit = query_permit(&v, &flag, deadline).await?;
        let first = first_batch_option(&v);
        let result = blocking(move || {
            eager_query(&shared.ds, &text, &v, flag, deadline)
                .and_then(|result| NativeResult::query(result).with_first(first))
        })
        .await?;
        Ok(result)
    }
    #[napi]
    pub fn begin<'env>(
        &self,
        env: &'env napi::Env,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<PromiseRaw<'env, NativeTransaction>> {
        let shared = self.get(true)?;
        let v = parse(&options)?;
        let flag = cancel.flag.clone();
        let resources = cancel.resources.clone();
        let handles = self.handles.clone();
        let memory = shared.ds.store().root().is_none();
        let dataset = Arc::downgrade(&shared);
        let write = write_options(&v, flag.clone()).map_err(err)?;
        let caller = std::thread::current().id();
        env.spawn_future(async move {
            let permit = writer_permit(&shared, &v, &flag, write.deadline).await?;
            let worker =
                blocking(move || TxnWorker::begin_for_caller(&shared.ds, None, write, caller))
                    .await?
                    .ok_or_else(|| invalid("transaction precondition failed"))?;
            let inner = Arc::new(Mutex::new(Some(worker)));
            let weak = Arc::downgrade(&inner);
            let cleanup_marker = Arc::new(());
            resources.cleanup(&cleanup_marker, move || {
                if let Some(inner) = weak.upgrade() {
                    if let Some(mut guard) = inner.try_lock() {
                        guard.take();
                    } else {
                        let _ = std::thread::Builder::new()
                            .name("sparkles-node-cleanup".into())
                            .spawn(move || {
                                inner.lock().take();
                            });
                    }
                }
            });
            Ok(NativeTransaction {
                dataset,
                inner,
                permit: Arc::new(Mutex::new(Some(permit))),
                poisoned: Arc::new(AtomicBool::new(false)),
                _cleanup_marker: cleanup_marker,
                handles,
                memory,
                committed: Default::default(),
            })
        })
    }
    #[napi]
    pub async fn update(
        &self,
        text: String,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<String> {
        let shared = self.get(true)?;
        let v = parse(&options)?;
        let flag = cancel.flag.clone();
        let deadline = operation_deadline(&v).map_err(err)?;
        let _permit = writer_permit(&shared, &v, &flag, deadline).await?;
        blocking(move || {
            let opts = query_options(&v, flag, deadline)?;
            let result = shared.ds.update_with(&text, &opts);
            if opts.write.dry_run.is_some() {
                let p = sparkles::preview::catch(result)?;
                let inserted = p.commit.as_ref().map_or(0, |c| c.inserted);
                let deleted = p.commit.as_ref().map_or(0, |c| c.deleted);
                let head = serde_json::to_value(p.head)
                    .map_err(|e| EngineError::invalid(e.to_string()))?;
                let commit = p
                    .commit
                    .as_ref()
                    .map(|c| lossless(serde_json::to_value(c).expect("commit serializes")));
                let changes: Vec<Value> = p
                    .changes
                    .iter()
                    .map(|(op, q)| {
                        json!({
                            "op": if *op == sparkles::store::DiffOp::Add {"add"} else {"remove"},
                            "quad": terms::encode_quad(q),
                        })
                    })
                    .collect();
                return Ok(json!({
                    "inserted": inserted.to_string(),
                    "deleted": deleted.to_string(),
                    "preview": {
                        "datasetId": p.dataset_id,
                        "head": lossless(head),
                        "commit": commit,
                        "outcome": p.outcome().name(),
                        "validation": p.validation.as_deref(),
                        "changes": changes,
                    },
                })
                .to_string());
            }
            let r = result?;
            Ok(json!({
                "inserted": r.inserted.to_string(),
                "deleted": r.deleted.to_string(),
                "receipt": r.commit.as_ref().map(receipt),
            })
            .to_string())
        })
        .await
    }
    #[napi]
    pub fn path(&self) -> napi::Result<Option<String>> {
        Ok(self
            .get(false)?
            .ds
            .store()
            .root()
            .map(|p| p.to_string_lossy().into_owned()))
    }
    #[napi]
    pub async fn count(&self) -> napi::Result<String> {
        let shared = self.get(false)?;
        blocking(move || Ok(shared.ds.len().to_string())).await
    }
    #[napi]
    pub fn wait_commit<'env>(
        &self,
        env: &'env napi::Env,
        after: String,
        cancel: &Cancellation,
    ) -> napi::Result<PromiseRaw<'env, String>> {
        let shared = self.get(false)?;
        let flag = cancel.flag.clone();
        let after: u64 = after
            .parse()
            .map_err(|_| invalid("invalid commit cursor"))?;
        env.spawn_future(async move {
            let mut rx = shared.ds.store().subscribe_commits();
            loop {
                if flag.load(Ordering::Relaxed) {
                    return Err(err(EngineError::Cancelled));
                }
                let head = *rx.borrow_and_update();
                if head > after {
                    return Ok(head.to_string());
                }
                if let Ok(result) =
                    tokio::time::timeout(Duration::from_millis(10), rx.changed()).await
                {
                    result.map_err(|_| invalid("dataset notifications ended"))?;
                }
            }
        })
    }
    #[napi]
    pub async fn count_pattern(&self, pattern: String) -> napi::Result<String> {
        let shared = self.get(false)?;
        let pattern = parse(&pattern)?;
        blocking(move || {
            Ok(
                sparkles::embed::count_in(&shared.ds.snapshot(), &quad_pattern(&pattern)?)?
                    .to_string(),
            )
        })
        .await
    }
    /// `matched` on the calling thread, for a dataset in memory: the scan reads memory
    /// only, and the first batch is kept to a few rows, so the call takes microseconds,
    /// less than a round trip through the pool. The pattern comes in the binary form of
    /// `input.rs`. A scan that the first batch drains returns that batch alone, without a
    /// result object to make and collect. Returns `null` for a dataset on disk, whose
    /// reads can wait for the device; JavaScript then calls `matched`.
    #[napi(ts_return_type = "NativeBatch | NativeResult | null")]
    pub fn matched_terms(
        &self,
        text: String,
        data: Uint32ArraySlice<'_>,
        first_rows: u32,
        first_bytes: u32,
    ) -> napi::Result<Option<Either<WireBatch, NativeResult>>> {
        let shared = self.get(false)?;
        if shared.ds.store().root().is_some() {
            return Ok(None);
        }
        let request = input::read(&self.handles, &text, &data).map_err(err)?;
        let snap = shared.ds.snapshot();
        let ids = request
            .id_pattern(0, &snap, self.handles.epoch())
            .map_err(err)?;
        let scan = match ids {
            input::Ids::Pattern(ids) => sparkles::embed::quads_by_ids(snap, Some(&ids)),
            input::Ids::Absent => sparkles::embed::quads_by_ids(snap, None),
            input::Ids::Unknown => {
                sparkles::embed::quads_in(snap, &request.pattern(0).map_err(err)?)
            }
        };
        let result = NativeResult::scan(scan)
            .with_first(first_batch(Some(first_rows), Some(first_bytes)))
            .map_err(err)?;
        if result.cursor.lock().is_none()
            && let Some(batch) = result.first.lock().take()
        {
            return Ok(Some(Either::A(batch)));
        }
        Ok(Some(Either::B(result)))
    }
    /// Whether a quad is in the dataset, on the calling thread, for a dataset in memory,
    /// where the lookup takes microseconds. The quad comes in the binary form of
    /// `input.rs`, whose terms JavaScript may send as numbers it gave them before.
    /// Returns `null` for a dataset on disk, whose reads can wait for the device;
    /// JavaScript then matches through the pool.
    #[napi]
    pub fn contains_terms(
        &self,
        text: String,
        data: Uint32ArraySlice<'_>,
    ) -> napi::Result<Option<bool>> {
        let shared = self.get(false)?;
        if shared.ds.store().root().is_some() {
            return Ok(None);
        }
        let request = input::read(&self.handles, &text, &data).map_err(err)?;
        self.contains_terms_request(shared, request)
    }
    #[napi]
    #[allow(clippy::too_many_arguments)]
    pub fn contains_handles(&self, s: u32, p: u32, o: u32, g: u32) -> napi::Result<Option<bool>> {
        let shared = self.get(false)?;
        if shared.ds.store().root().is_some() {
            return Ok(None);
        }
        let request = input::quad_handles(&self.handles, [s, p, o, g]).map_err(err)?;
        self.contains_terms_request(shared, request)
    }
    /// Pin the snapshot before JavaScript begins pulling the input iterator.
    #[napi]
    pub fn probes(&self) -> napi::Result<NativeProbes> {
        let shared = self.get(false)?;
        Ok(NativeProbes {
            snapshot: Some(shared.ds.snapshot()),
            handles: Default::default(),
            memory: shared.ds.store().root().is_none(),
        })
    }
    /// The names of the non-empty named graphs, one string each: `I` and an IRI, or `B`
    /// and the label of a blank node. The tag, and not the name, gives the kind, since a
    /// lenient load can store a named graph whose name is no IRI, such as `_:x` or a
    /// relative reference. Each name is a string of its own, so the list has no limit
    /// beyond its length.
    #[napi]
    pub async fn graph_names(&self) -> napi::Result<Vec<String>> {
        let shared = self.get(false)?;
        blocking(move || {
            Ok(shared
                .ds
                .graph_names()?
                .into_iter()
                .map(|name| match name {
                    oxrdf::NamedOrBlankNode::NamedNode(n) => format!("I{}", n.as_str()),
                    oxrdf::NamedOrBlankNode::BlankNode(b) => format!("B{}", b.as_str()),
                })
                .collect())
        })
        .await
    }
    /// `matched` for a pattern in the binary form of `input.rs`, which is read before the
    /// call returns; the scan runs on the pool.
    #[napi(ts_return_type = "Promise<NativeResult>")]
    pub fn matched_request<'env>(
        &self,
        env: &'env napi::Env,
        text: String,
        data: Uint32ArraySlice<'_>,
        first_rows: u32,
        first_bytes: u32,
    ) -> napi::Result<PromiseRaw<'env, NativeResult>> {
        let shared = self.get(false)?;
        let request = input::read(&self.handles, &text, &data).map_err(err)?;
        let pattern = request.pattern(0).map_err(err)?;
        let first = first_batch(Some(first_rows), Some(first_bytes));
        env.spawn_future(async move {
            blocking(move || {
                NativeResult::scan(sparkles::embed::quads_in(shared.ds.snapshot(), &pattern))
                    .with_first(first)
            })
            .await
        })
    }
    /// Insert (or remove) the one quad of a request in the binary form of `input.rs`, in
    /// a transaction of its own that commits at once; whether the quad changed. The
    /// request is read before the call returns. The transaction runs on the pool, after
    /// the dataset's writer permit is free, with no transaction thread of its own.
    #[napi(ts_return_type = "Promise<boolean>")]
    pub fn write_one<'env>(
        &self,
        env: &'env napi::Env,
        insert: bool,
        text: String,
        data: Uint32ArraySlice<'_>,
        cancel: &Cancellation,
    ) -> napi::Result<PromiseRaw<'env, bool>> {
        let shared = self.get(true)?;
        let request = input::read(&self.handles, &text, &data).map_err(err)?;
        self.write_one_request(env, insert, request, cancel, shared)
    }
    #[napi(ts_return_type = "Promise<boolean>")]
    #[allow(clippy::too_many_arguments)]
    pub fn write_one_handles<'env>(
        &self,
        env: &'env napi::Env,
        insert: bool,
        s: u32,
        p: u32,
        o: u32,
        g: u32,
        cancel: &Cancellation,
    ) -> napi::Result<PromiseRaw<'env, bool>> {
        let shared = self.get(true)?;
        let request = input::quad_handles(&self.handles, [s, p, o, g]).map_err(err)?;
        self.write_one_request(env, insert, request, cancel, shared)
    }
    #[napi]
    pub async fn matched(
        &self,
        pattern: String,
        first_rows: Option<u32>,
        first_bytes: Option<u32>,
    ) -> napi::Result<NativeResult> {
        let shared = self.get(false)?;
        let pattern = parse(&pattern)?;
        let first = first_batch(first_rows, first_bytes);
        blocking(move || {
            NativeResult::scan(sparkles::embed::quads_in(
                shared.ds.snapshot(),
                &quad_pattern(&pattern)?,
            ))
            .with_first(first)
        })
        .await
    }
}

/// A probe stream owns its handle namespace. Concurrent writes and resets of
/// the dataset cache cannot replace an id in an older snapshot.
#[napi]
pub struct NativeProbes {
    snapshot: Option<Arc<sparkles::store::Snapshot>>,
    handles: input::Handles,
    memory: bool,
}

#[napi]
impl NativeProbes {
    #[napi]
    pub fn close(&mut self) {
        self.snapshot = None;
        self.handles = Default::default();
    }

    /// Read the reusable input buffer synchronously. Only owned terms, cells
    /// and the pinned snapshot cross the worker boundary.
    #[napi(ts_return_type = "Uint32Array | Promise<Uint32Array>")]
    pub fn contains_all_terms<'env>(
        &self,
        env: &'env napi::Env,
        text: String,
        data: Uint32ArraySlice<'_>,
    ) -> napi::Result<Either<wire::Words, PromiseRaw<'env, wire::Words>>> {
        let snap = self
            .snapshot
            .clone()
            .ok_or_else(|| invalid("probe closed"))?;
        let request = input::read(&self.handles, &text, &data).map_err(err)?;
        if request.rows <= CONTAINS_ALL_INLINE && self.memory {
            return request
                .contains_all(&snap, 0)
                .map(|bits| Either::A(bits.into()))
                .map_err(err);
        }
        env.spawn_future(async move {
            blocking(move || request.contains_all(&snap, 0))
                .await
                .map(wire::Words::from)
        })
        .map(Either::B)
    }
}

/// The size of a first batch that JavaScript asks to receive with the result.
fn first_batch(rows: Option<u32>, bytes: Option<u32>) -> Option<(u32, u32)> {
    Some((rows?, bytes?))
}
/// `firstBatch: [rows, bytes]` in a query's options.
fn first_batch_option(v: &Value) -> Option<(u32, u32)> {
    let f = v["firstBatch"].as_array()?;
    first_batch(
        f.first()?.as_u64()?.try_into().ok(),
        f.get(1)?.as_u64()?.try_into().ok(),
    )
}
fn quad_pattern(v: &Value) -> sparkles::Result<QuadPattern> {
    let node = |v: &Value| {
        if v.is_null() {
            Ok(None)
        } else {
            terms::node(v).map(Some)
        }
    };
    let graph = if v[3].is_null() {
        GraphMatch::Any
    } else if v[3]["termType"] == "DefaultGraph" {
        GraphMatch::Default
    } else {
        GraphMatch::Named(terms::node(&v[3])?)
    };
    let predicate = if v[1].is_null() {
        None
    } else {
        match terms::term(&v[1])? {
            oxrdf::Term::NamedNode(n) => Some(n),
            _ => return Err(EngineError::invalid("predicate must be an IRI")),
        }
    };
    Ok(QuadPattern {
        graph,
        subject: node(&v[0])?,
        predicate,
        object: if v[2].is_null() {
            None
        } else {
            Some(terms::term(&v[2])?)
        },
    })
}

/// Remove the quads that `tx.match` gives for `pattern`; the number removed. The pattern
/// is read against a copy of the transaction's state, as `tx.match` reads it, so a blank
/// node names the node of that state and not a label of this transaction's inserts.
/// Where the default graph reads as the union of the named graphs, a match of it gives
/// each triple once, in the first graph that has it, and those are the quads removed.
/// The quads are removed as the scan of the copy gives them, which later removals do not
/// change, so no list of them is kept. `check` runs before the copy is taken and before
/// each batch of keys the scan reads, matching or not, so a scan that passes over many
/// quads it does not remove stops as soon as a removal that finds many does.
fn remove_matching(
    tx: &mut sparkles::Transaction<'_>,
    pattern: &QuadPattern,
    mut check: impl FnMut() -> sparkles::Result<()>,
) -> sparkles::Result<u64> {
    check()?;
    let mut scan = sparkles::embed::quads_in(tx.snapshot(), pattern);
    let mut n = 0;
    while let Some(q) = scan.next_ids_checked(&mut check) {
        n += u64::from(tx.remove_ids(q?)?);
    }
    Ok(n)
}

/// The check of a cancellation flag, as `remove_matching` takes it.
fn cancelled(flag: &AtomicBool) -> impl FnMut() -> sparkles::Result<()> + '_ {
    move || {
        if flag.load(Ordering::Relaxed) {
            Err(EngineError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// How many rows of an eager SELECT a pull encodes between checks of the query's
/// controls.
const EAGER_CHECK: usize = 64;

/// The number of rows a materialized result can send.
fn query_result_len(r: &QueryResult) -> usize {
    if r.kind == QueryKind::Select {
        r.table().len()
    } else {
        r.triples().len() + r.quads().len()
    }
}
/// Borrow the engine's credited graph output until its wire copy is admitted.
fn graph_row(r: &QueryResult, pos: usize) -> Option<oxrdf::QuadRef<'_>> {
    let triples = r.triples();
    if pos < triples.len() {
        Some(
            triples[pos]
                .as_ref()
                .in_graph(oxrdf::GraphNameRef::DefaultGraph),
        )
    } else {
        r.quads().get(pos - triples.len()).map(oxrdf::Quad::as_ref)
    }
}

// Keep an immutable snapshot of a small plan. Its counters change on every
// pull. Deep plans still use the engine's depth-protected serializer, and
// no lazy value retains a cursor, query grant, snapshot or prepared owner.
type SavedJson = Box<dyn Fn() -> String + Send + Sync>;

fn save_plan(
    plan: &sparkles::sparql::CursorPlan,
    serialize: impl FnOnce() -> sparkles::Result<String>,
) -> sparkles::Result<SavedJson> {
    fn small(p: &sparkles::sparql::CursorPlan, left: &mut usize) -> bool {
        if *left == 0
            || !p.operator.children.is_empty()
            || p.operator.prepared_diagnostics.is_some()
        {
            return false;
        }
        *left -= 1;
        p.children.iter().all(|child| small(child, left))
    }
    if small(plan, &mut 16) {
        let owned = plan.clone();
        Ok(Box::new(move || {
            serde_json::to_string(&owned).expect("serializable plan")
        }))
    } else {
        let json = serialize()?;
        Ok(Box::new(move || json.clone()))
    }
}

fn cursor_stats_json(stats: &sparkles::sparql::CursorStats, plan: &str, sent: usize) -> String {
    format!(
        "{{\"stats\":{},\"plan\":{plan},\"sentRows\":{sent}}}",
        serde_json::to_string(stats).unwrap(),
    )
}

/// A wire failure can follow a successful final engine batch. Record the
/// binding's failure even if the engine already considers the cursor complete.
fn close_cursor_for_wire_error(
    lock: &mut Option<Cursor>,
    statistics: &Mutex<Option<SavedJson>>,
    error: &EngineError,
) {
    let Some(mut cursor) = lock.take() else {
        return;
    };
    let (mut stats, plan) = match &mut cursor.rows {
        Rows::Streaming(state) => {
            state.cursor.close();
            (state.cursor.stats(), state.cursor.plan_json())
        }
        Rows::Graph(state) => {
            state.cursor.close();
            (state.cursor.stats(), state.cursor.plan_json())
        }
        _ => return,
    };
    stats.status = sparkles::sparql::CursorStatus::Failed;
    stats.error = Some(error.to_string());
    let json = cursor_stats_json(&stats, plan.as_deref().unwrap_or("null"), cursor.pos);
    *statistics.lock() = Some(Box::new(move || json.clone()));
}

/// One batch of a result in the binary form of `wire`, or `None` once it is drained.
/// The batch holds each distinct term once, and each row is a list of indexes into those
/// terms (0 for unbound). A quad is a row of four cells, subject, predicate, object and
/// graph, so a term that many quads share is sent and decoded once per batch.
/// A batch that drains a materialized result or a scan says it is done, and the rows
/// are freed in the same call, so that JavaScript neither asks for another batch nor has
/// anything to close.
fn pull(
    cursor: &Mutex<Option<Cursor>>,
    statistics: &Mutex<Option<SavedJson>>,
    cancel: &Option<Arc<AtomicBool>>,
    close_requested: &AtomicBool,
    max_rows: u32,
    max_bytes: u32,
) -> sparkles::Result<Option<WireBatch>> {
    let mut lock = cursor.lock();
    let result = encode_batch(
        &mut lock,
        statistics,
        cancel,
        close_requested,
        max_rows,
        max_bytes,
    );
    // A refused batch can have advanced the engine cursor. Never resume it
    // past rows the caller did not receive. Explicit close finalizes cancellation.
    if let Err(error) = &result
        && !matches!(error, EngineError::Cancelled)
    {
        close_cursor_for_wire_error(&mut lock, statistics, error);
    }
    result
}

fn encode_batch(
    lock: &mut Option<Cursor>,
    statistics: &Mutex<Option<SavedJson>>,
    cancel: &Option<Arc<AtomicBool>>,
    close_requested: &AtomicBool,
    max_rows: u32,
    max_bytes: u32,
) -> sparkles::Result<Option<WireBatch>> {
    let Some(c) = lock.as_mut() else {
        return Ok(None);
    };
    let max_rows = max_rows.clamp(1, 65536) as usize;
    let previous = match &mut c.rows {
        Rows::Streaming(state) => state.dictionary.take(),
        _ => None,
    };
    let mut table = match previous {
        Some(table) => table,
        None => TermTable::new(c.rows.budget())?,
    };
    let mut cells: Vec<u32> = Vec::new();
    let mut rows = 0usize;
    let mut width = 0usize;
    let mut drained = false;
    let max_bytes = max_bytes.clamp(1, 16 << 20) as usize;
    let mut mark = table.mark();
    let mut scanned = None;
    let mut above = RowAbove::default();
    loop {
        // A row is indivisible. Allow one oversized row for progress, otherwise
        // retry the last row against a fresh dictionary on the next pull.
        let bytes = table.bytes(cells.len());
        if rows > 1 && bytes > max_bytes {
            table.trim_last(mark);
            cells.truncate(cells.len() - width);
            rows -= 1;
            match &mut c.rows {
                Rows::Scan(_, pending) => *pending = scanned,
                Rows::Streaming(state) => state.row -= 1,
                Rows::Graph(state) => state.row -= 1,
                _ => {} // eager reads use c.pos + rows
            }
            break;
        }
        if rows == max_rows || (rows != 0 && bytes >= max_bytes) {
            break;
        }
        mark = table.mark();
        if cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err(EngineError::Cancelled);
        }
        if let Rows::Scan(scan, pending) = &mut c.rows {
            // a scan's quads are decoded id by id, each distinct id once per batch
            scanned = pending
                .take()
                .map(Ok)
                .or_else(|| scan.next_ids())
                .transpose()?;
            let Some(q) = scanned else {
                drained = true;
                break;
            };
            if let Some(ids) = table.quad_ids(scan.snapshot(), q)? {
                cells.extend_from_slice(&ids);
                width = 4;
                rows += 1;
            }
            continue;
        }
        if let Rows::Streaming(state) = &mut c.rows {
            if state
                .batch
                .as_ref()
                .is_none_or(|batch| state.row == batch.len())
            {
                state.batch = None;
                state.row = 0;
                state.batch = cursor_batch(
                    state.cursor.next_batch(),
                    &mut state.closed_by_cancel,
                    close_requested,
                    cancel,
                )?;
                table.next_query_batch();
                above.clear();
            }
            let Some(batch) = &state.batch else {
                drained = true;
                break;
            };
            // Keep the source owner through encoding. The wire dictionary
            // reserves its own storage before copying any bytes.
            width = batch.width();
            table.reserve_row(&mut cells, width)?;
            for (column, last) in table.above(&mut above, width)?.iter_mut().enumerate() {
                cells.push(match batch.key(state.row, column)? {
                    Some(key) => table.repeated(last, key, || batch.term(state.row, column))?,
                    None => 0,
                });
            }
            state.row += 1;
            rows += 1;
            continue;
        }
        // An eager SELECT result is a table of ids: each distinct id of a wire batch is
        // decoded once, under the result's memory budget, and every other cell of it is
        // the entry the table already has.
        let eager_select = match &c.rows {
            Rows::Query(r) if r.kind == QueryKind::Select => Some(&**r),
            Rows::Collected(r) if r.result().kind == QueryKind::Select => Some(r.result()),
            _ => None,
        };
        if let Some(r) = eager_select {
            let view = r.table();
            let pos = c.pos + rows;
            if pos >= view.len() {
                drained = true;
                break;
            }
            // The query's controls, such as its deadline, are checked when the pull
            // starts and every few rows after, as reading each row checked them, since a
            // row whose cells are unbound or already sent decodes nothing.
            if rows.is_multiple_of(EAGER_CHECK) {
                r.output_budget().check()?;
            }
            width = view.width();
            table.reserve_row(&mut cells, width)?;
            for (column, last) in table.above(&mut above, width)?.iter_mut().enumerate() {
                let id = view.get(pos, column)?;
                cells.push(if id.is_undef() {
                    0
                } else {
                    table.repeated(last, id.0, || r.term(id))?
                });
            }
            rows += 1;
            continue;
        }
        let row = match &mut c.rows {
            Rows::Streaming(_) => unreachable!("streamed rows are read above"),
            Rows::Graph(state) => {
                if state.batch.as_ref().is_none_or(|b| state.row == b.len()) {
                    state.batch = None;
                    state.row = 0;
                    state.batch = cursor_batch(
                        state.cursor.next_batch(),
                        &mut state.closed_by_cancel,
                        close_requested,
                        cancel,
                    )?;
                }
                state.batch.as_ref().map(|batch| {
                    let row = batch.quads()[state.row].as_ref();
                    state.row += 1;
                    row
                })
            }
            Rows::Ask(result) => {
                debug_assert_eq!(result.result().kind, QueryKind::Ask);
                None
            }
            Rows::Scan(..) => unreachable!("scans are read above"),
            Rows::Query(r) => graph_row(r, c.pos + rows),
            Rows::Collected(r) => graph_row(r.result(), c.pos + rows),
        };
        let Some(row) = row else {
            drained = true;
            break;
        };
        width = 4;
        table.reserve_row(&mut cells, width)?;
        let graph = match row.graph_name {
            oxrdf::GraphNameRef::DefaultGraph => None,
            oxrdf::GraphNameRef::NamedNode(n) => Some(n.into()),
            oxrdf::GraphNameRef::BlankNode(n) => Some(n.into()),
        };
        for cell in [
            Some(row.subject.into()),
            Some(row.predicate.into()),
            Some(row.object),
            graph,
        ] {
            cells.push(table.cell(cell)?);
        }
        rows += 1;
    }
    if rows == 0 {
        match &c.rows {
            Rows::Streaming(state) => *statistics.lock() = Some(state.save_stats(c.pos, false)?),
            Rows::Graph(state) => *statistics.lock() = Some(state.save_stats(c.pos, false)?),
            _ => {}
        }
        lock.take();
        return Ok(None);
    }
    // Commit `c.pos` only once the batch is complete and ready to publish, so a cancelled
    // or failed in-flight pull never overcounts `sentRows`.
    // Materialized results and scans know they are drained once a row is missing. A
    // materialized result also knows it when the last row has been sent.
    if !drained {
        drained = match &c.rows {
            Rows::Query(r) => c.pos + rows >= query_result_len(r),
            Rows::Collected(r) => c.pos + rows >= query_result_len(r.result()),
            _ => false,
        };
    }
    let retain = match &mut c.rows {
        Rows::Streaming(state) if state.continued && !drained => Some(&mut state.dictionary),
        _ => None,
    };
    // its memory goes back to the budget before the published words ask for theirs
    drop(above);
    let batch = table.publish(cells, rows, width, drained, retain)?;
    if drained {
        match &c.rows {
            Rows::Streaming(state) => {
                *statistics.lock() = Some(state.save_stats(c.pos + rows, false)?)
            }
            Rows::Graph(state) => *statistics.lock() = Some(state.save_stats(c.pos + rows, false)?),
            _ => {}
        }
        lock.take();
    } else {
        c.pos += rows;
        // stamped once the batch is built, which is the query's own time
        c.returned = Some(Instant::now());
    }
    Ok(Some(batch))
}

// Only a typed cancellation observed during an explicit close is a clean stop. A
// failure already recorded by an earlier pull must remain a failure after close.
fn cursor_batch<T>(
    result: sparkles::Result<T>,
    closed_by_cancel: &mut bool,
    close_requested: &AtomicBool,
    cancel: &Option<Arc<AtomicBool>>,
) -> sparkles::Result<T> {
    if matches!(&result, Err(EngineError::Cancelled))
        // Acquire the close request published before close sets the shared token.
        && cancel.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire))
        && close_requested.load(Ordering::Acquire)
    {
        *closed_by_cancel = true;
    }
    result
}

struct SelectCursor {
    continued: bool,
    dictionary: Option<TermTable>,
    cursor: sparkles::sparql::QueryCursor,
    batch: Option<sparkles::sparql::QueryBatch>,
    row: usize,
    closed_by_cancel: bool,
}
impl SelectCursor {
    fn save_stats(&self, sent: usize, closing: bool) -> sparkles::Result<SavedJson> {
        let mut stats = self.cursor.stats();
        if self.closed_by_cancel && stats.status == sparkles::sparql::CursorStatus::Failed {
            stats.status = sparkles::sparql::CursorStatus::Stopped;
            stats.error = None;
        }
        if (self.batch.as_ref().is_some_and(|b| self.row < b.len())
            || (sent as u64) < stats.emitted_rows)
            && stats.status == sparkles::sparql::CursorStatus::Complete
        {
            stats.status = if closing {
                sparkles::sparql::CursorStatus::Stopped
            } else {
                sparkles::sparql::CursorStatus::Open
            };
        }
        let plan = save_plan(self.cursor.plan(), || self.cursor.plan_json())?;
        Ok(Box::new(move || cursor_stats_json(&stats, &plan(), sent)))
    }
}
struct GraphStream {
    cursor: sparkles::sparql::GraphCursor,
    batch: Option<sparkles::sparql::GraphBatch>,
    row: usize,
    closed_by_cancel: bool,
}
impl GraphStream {
    fn save_stats(&self, sent: usize, closing: bool) -> sparkles::Result<SavedJson> {
        let mut stats = self.cursor.stats();
        if self.closed_by_cancel && stats.status == sparkles::sparql::CursorStatus::Failed {
            stats.status = sparkles::sparql::CursorStatus::Stopped;
            stats.error = None;
        }
        if (self.batch.as_ref().is_some_and(|b| self.row < b.len())
            || (sent as u64) < stats.emitted_rows)
            && stats.status == sparkles::sparql::CursorStatus::Complete
        {
            stats.status = if closing {
                sparkles::sparql::CursorStatus::Stopped
            } else {
                sparkles::sparql::CursorStatus::Open
            };
        }
        let plan = save_plan(self.cursor.plan(), || self.cursor.plan_json())?;
        Ok(Box::new(move || cursor_stats_json(&stats, &plan(), sent)))
    }
}
enum Rows {
    Streaming(Box<SelectCursor>),
    Graph(Box<GraphStream>),
    Ask(Box<sparkles::sparql::AskResult>),
    Query(Box<QueryResult>),
    Collected(Box<sparkles::sparql::MaterializedResult>),
    Scan(Box<sparkles::QuadIter>, Option<[sparkles::id::Id; 4]>),
}
impl Rows {
    fn budget(&self) -> Budget {
        match self {
            Self::Streaming(state) => Budget::Query(state.cursor.output_budget()),
            Self::Graph(state) => Budget::Query(state.cursor.output_budget()),
            Self::Query(result) => Budget::Query(result.output_budget()),
            Self::Collected(result) | Self::Ask(result) => {
                Budget::Query(result.result().output_budget())
            }
            Self::Scan(..) => Budget::Scan,
        }
    }
}
struct Cursor {
    rows: Rows,
    pos: usize,
    /// when the last batch was handed to JavaScript, until the next pull
    returned: Option<Instant>,
}
/// Only the consumer's time is paused. Admission and worker scheduling count
/// against the same deadline as execution, including on the first pull.
fn resume_deadline(
    deadline: Option<Instant>,
    pause: &std::sync::atomic::AtomicU64,
    returned: Option<Instant>,
) -> Option<Instant> {
    if let Some(returned) = returned {
        let ns = returned.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        let _ = pause.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            Some(n.saturating_add(ns))
        });
    }
    deadline.map(|d| {
        d.checked_add(Duration::from_nanos(pause.load(Ordering::Relaxed)))
            .unwrap_or(d)
    })
}

impl Cursor {
    fn resume(&mut self) -> Option<Instant> {
        let (deadline, pause) = match &self.rows {
            Rows::Streaming(state) => (state.cursor.deadline(), state.cursor.deadline_pause()),
            Rows::Graph(state) => (state.cursor.deadline(), state.cursor.deadline_pause()),
            _ => return None,
        };
        resume_deadline(deadline, &pause, self.returned.take())
    }
}

/// A query result that JavaScript pulls in batches. A streaming cursor keeps its snapshot
/// until it is drained, closed or collected, but it holds a reader permit only while a
/// batch is being computed.
#[napi]
pub struct NativeResult {
    cursor: Arc<Mutex<Option<Cursor>>>,
    metadata: String,
    plan: Option<SavedJson>,
    statistics: Arc<Mutex<Option<SavedJson>>>,
    cancel: Option<Arc<AtomicBool>>,
    close_requested: Arc<AtomicBool>,
    /// the first batch, computed in the call that made the result (see `with_first`)
    first: Mutex<Option<WireBatch>>,
    first_error: Mutex<Option<EngineError>>,
}
impl NativeResult {
    fn is_select(&self) -> bool {
        self.cursor
            .lock()
            .as_ref()
            .is_some_and(|c| matches!(c.rows, Rows::Streaming(_)))
    }
    fn query(result: QueryResult) -> Self {
        let kind = match result.kind {
            QueryKind::Select => "bindings",
            QueryKind::Ask => "boolean",
            _ => "quads",
        };
        let metadata = json!({
            "type": kind,
            "variables": result.variables(),
            "size": result.len(),
            "value": result.boolean,
            "timing": result.timing,
            "plan": result.plan(),
            "memoryPeakBytes": result.mem_peak_bytes.to_string(),
            "rowsProduced": result.rows_produced.to_string(),
        })
        .to_string();
        Self {
            cursor: Arc::new(Mutex::new(Some(Cursor {
                rows: Rows::Query(Box::new(result)),
                pos: 0,
                returned: None,
            }))),
            metadata,
            plan: None,
            statistics: Default::default(),
            cancel: None,
            close_requested: Default::default(),
            first: Mutex::new(None),
            first_error: Default::default(),
        }
    }
    fn streaming(execution: OpenCursor, cancel: Arc<AtomicBool>) -> sparkles::Result<Self> {
        use sparkles::sparql::QueryExecution;
        let (kind, variables, value) = match &execution {
            QueryExecution::Eager(r) => {
                let r = r.result();
                (
                    if r.kind == QueryKind::Select {
                        "bindings"
                    } else if r.kind == QueryKind::Ask {
                        "boolean"
                    } else {
                        "quads"
                    },
                    r.variables().to_vec(),
                    (r.kind == QueryKind::Ask).then_some(r.boolean),
                )
            }
            QueryExecution::Select(c) => ("bindings", c.variables().to_vec(), None),
            QueryExecution::Graph(_) => ("quads", Vec::new(), None),
            QueryExecution::Ask(r) => ("boolean", Vec::new(), Some(r.value())),
        };
        let chosen = if matches!(execution, QueryExecution::Eager(_)) {
            "eager"
        } else {
            "streaming"
        };
        let size = match &execution {
            QueryExecution::Eager(r) => format!(",\"size\":{}", r.result().len()),
            _ => String::new(),
        };
        let plan: SavedJson = match &execution {
            QueryExecution::Select(c) => save_plan(c.plan(), || c.plan_json())?,
            QueryExecution::Graph(c) => save_plan(c.plan(), || c.plan_json())?,
            _ => {
                let json = execution.plan_json()?;
                Box::new(move || json.clone())
            }
        };
        let metadata = format!(
            r#"{{"type":{kind:?},"variables":{},"value":{},"execution":{chosen:?}{size},"timing":{}}}"#,
            serde_json::to_string(&variables).unwrap(),
            serde_json::to_string(&value).unwrap(),
            serde_json::to_string(&execution.stats().timing).unwrap()
        );
        let rows = match execution {
            QueryExecution::Eager(r) => Rows::Collected(r),
            QueryExecution::Select(cursor) => Rows::Streaming(Box::new(SelectCursor {
                continued: false,
                dictionary: None,
                cursor: *cursor,
                batch: None,
                row: 0,
                closed_by_cancel: false,
            })),
            QueryExecution::Graph(cursor) => Rows::Graph(Box::new(GraphStream {
                cursor: *cursor,
                batch: None,
                row: 0,
                closed_by_cancel: false,
            })),
            QueryExecution::Ask(result) => Rows::Ask(result),
        };
        Ok(Self {
            cursor: Arc::new(Mutex::new(Some(Cursor {
                rows,
                pos: 0,
                // the time until the first pull is the caller's too
                returned: Some(Instant::now()),
            }))),
            metadata,
            plan: Some(plan),
            statistics: Default::default(),
            cancel: Some(cancel),
            close_requested: Default::default(),
            first: Mutex::new(None),
            first_error: Default::default(),
        })
    }
    /// Compute the first batch now, in the native task that made the result, so that
    /// JavaScript gets it without another round trip through the thread pool. Only
    /// materialized results and scans take it: a streaming cursor computes each batch
    /// under a reader permit.
    fn with_first(self, first: Option<(u32, u32)>) -> sparkles::Result<Self> {
        if let Some((rows, bytes)) = first {
            // A drained result still sends an empty batch that says so, so that
            // JavaScript does not ask the pool for a batch that cannot come.
            let budget = self
                .cursor
                .lock()
                .as_ref()
                .map(|c| c.rows.budget())
                .unwrap_or(Budget::Scan);
            let batch = pull(
                &self.cursor,
                &self.statistics,
                &self.cancel,
                &self.close_requested,
                rows,
                bytes,
            )?;
            *self.first.lock() = Some(match batch {
                Some(batch) => batch,
                None => TermTable::new(budget)?.finish(Vec::new(), 0, 0, true)?,
            });
        }
        Ok(self)
    }
    fn scan(scan: sparkles::QuadIter) -> Self {
        Self {
            cursor: Arc::new(Mutex::new(Some(Cursor {
                rows: Rows::Scan(Box::new(scan), None),
                pos: 0,
                returned: None,
            }))),
            metadata: r#"{"type":"quads"}"#.into(),
            plan: None,
            statistics: Default::default(),
            cancel: None,
            close_requested: Default::default(),
            first: Mutex::new(None),
            first_error: Default::default(),
        }
    }
}
impl Drop for NativeResult {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}
#[napi]
impl NativeResult {
    #[napi]
    pub fn info(&self) -> String {
        match &self.plan {
            Some(plan) => format!(
                r#"{},"plan":{}}}"#,
                self.metadata.strip_suffix('}').unwrap(),
                plan()
            ),
            None => self.metadata.clone(),
        }
    }
    #[napi]
    pub fn summary(&self) -> String {
        self.metadata.clone()
    }
    #[napi]
    pub fn plan(&self) -> Option<String> {
        self.plan.as_ref().map(|plan| plan())
    }
    #[napi]
    pub async fn close(&self) -> napi::Result<()> {
        self.first.lock().take();
        self.close_requested.store(true, Ordering::Release);
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Release);
        }
        let cursor = self.cursor.clone();
        let statistics = self.statistics.clone();
        blocking(move || {
            if let Some(mut cursor) = cursor.lock().take() {
                match &mut cursor.rows {
                    Rows::Streaming(state) => {
                        state.cursor.close();
                        *statistics.lock() = Some(state.save_stats(cursor.pos, true)?);
                    }
                    Rows::Graph(state) => {
                        state.cursor.close();
                        *statistics.lock() = Some(state.save_stats(cursor.pos, true)?);
                    }
                    _ => {}
                }
            }
            Ok(())
        })
        .await
    }
    #[napi]
    pub async fn stats(&self) -> napi::Result<String> {
        let cursor = self.cursor.clone();
        let statistics = self.statistics.clone();
        let metadata = self.info();
        blocking(move || {
            if let Some(cursor) = cursor.lock().as_ref() {
                match &cursor.rows {
                    Rows::Streaming(state) => return Ok(state.save_stats(cursor.pos, false)?()),
                    Rows::Graph(state) => return Ok(state.save_stats(cursor.pos, false)?()),
                    _ => {}
                }
            }
            Ok(statistics.lock().as_ref().map_or(metadata, |save| save()))
        })
        .await
    }
    /// The first batch, when the call that made this result computed it. It is handed
    /// out once.
    #[napi]
    pub fn take_first(&self) -> Option<WireBatch> {
        self.first.lock().take()
    }
    #[napi]
    pub async fn next_batch(
        &self,
        max_rows: u32,
        max_bytes: u32,
    ) -> napi::Result<Option<WireBatch>> {
        if let Some(e) = self.first_error.lock().take() {
            return Err(err(e));
        }
        let cursor = self.cursor.clone();
        let statistics = self.statistics.clone();
        let cancel = self.cancel.clone();
        let close_requested = self.close_requested.clone();
        // A streaming cursor computes its batch under a reader permit, which it gives back
        // when the batch is done. Waiting for the permit stops when the cursor is closed.
        let _permit = match &cancel {
            Some(flag) => {
                let available = cursor
                    .try_lock()
                    .map(|mut c| c.as_mut().and_then(Cursor::resume));
                let deadline = match available {
                    Some(deadline) => deadline,
                    None => {
                        let cursor = cursor.clone();
                        blocking(move || Ok(cursor.lock().as_mut().and_then(Cursor::resume)))
                            .await?
                    }
                };
                Some(query_permit(&Value::Null, flag, deadline).await?)
            }
            None => None,
        };
        blocking(move || {
            pull(
                &cursor,
                &statistics,
                &cancel,
                &close_requested,
                max_rows,
                max_bytes,
            )
        })
        .await
    }
}

/// How long `write` waits on the JavaScript thread for the answer of the transaction's
/// thread before it returns a promise instead. P05 §1 allows a few microseconds there.
const INLINE_WAIT: Duration = Duration::from_micros(10);
/// The longest batch of `contains_all_terms` that a dataset in memory answers on the
/// JavaScript thread. Its lookups take a few tens of microseconds in all, about what
/// the round trip through the pool takes.
const CONTAINS_ALL_INLINE: usize = 256;

/// The answer of a write that the transaction's thread sends back: not there yet, there,
/// or owed to a promise because the caller stopped waiting for it.
enum Handoff<R> {
    Waiting,
    Ready(sparkles::Result<R>),
    Promised(tokio::sync::oneshot::Sender<sparkles::Result<R>>),
}

impl<R> Handoff<R> {
    fn take_ready(&mut self) -> Option<sparkles::Result<R>> {
        match std::mem::replace(self, Handoff::Waiting) {
            Handoff::Ready(r) => Some(r),
            other => {
                *self = other;
                None
            }
        }
    }
}

/// Sends the answer of a write to its `Handoff`. One dropped without an answer, because
/// the transaction ended or the write panicked, answers that the transaction ended.
struct Reply<R>(Option<Arc<Mutex<Handoff<R>>>>);

impl<R> Reply<R> {
    fn send(mut self, r: sparkles::Result<R>) {
        if let Some(handoff) = self.0.take() {
            deliver(&handoff, r);
        }
    }
}

impl<R> Drop for Reply<R> {
    fn drop(&mut self) {
        if let Some(handoff) = self.0.take() {
            deliver(&handoff, Err(EngineError::invalid("transaction ended")));
        }
    }
}

fn deliver<R>(handoff: &Mutex<Handoff<R>>, r: sparkles::Result<R>) {
    let mut state = handoff.lock();
    match std::mem::replace(&mut *state, Handoff::Waiting) {
        Handoff::Promised(send) => {
            let _ = send.send(r);
        }
        _ => *state = Handoff::Ready(r),
    }
}

#[napi]
pub struct NativeTransaction {
    dataset: Weak<Shared>,
    inner: Arc<Mutex<Option<TxnWorker>>>,
    permit: Arc<Mutex<Option<OwnedSemaphorePermit>>>,
    poisoned: Arc<AtomicBool>,
    _cleanup_marker: Arc<()>,
    /// the dataset's term handles, which requests refer to
    handles: Arc<input::Handles>,
    /// the dataset is in memory, so a write never waits for a device
    memory: bool,
    /// the transaction committed, so the ids its terms got stay valid
    committed: Arc<AtomicBool>,
}

impl Drop for NativeTransaction {
    fn drop(&mut self) {
        if !self.committed.load(Ordering::Relaxed) {
            self.handles.invalidate();
        }
    }
}

#[napi]
impl NativeTransaction {
    /// Use the same worker and write-view inference policy as transaction queries.
    #[napi]
    pub async fn algorithm_stats(
        &self,
        request: String,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<String> {
        let worker = self.inner.clone();
        let v = parse(&options)?;
        let deadline = operation_deadline(&v).map_err(err)?;
        let dataset = self
            .dataset
            .upgrade()
            .ok_or_else(|| invalid("the dataset is closed"))?;
        let flag = cancel.flag.clone();
        blocking(move || {
            let worker = worker.lock();
            worker
                .as_ref()
                .ok_or_else(|| EngineError::invalid("transaction ended"))?
                .run(move |tx| {
                    let opts = read_options(&dataset.ds, &v, flag, true, deadline)?;
                    let req = sparkles::sparql::algorun::AlgoRequest::from_json(
                        serde_json::from_str(&request)
                            .map_err(|e| EngineError::invalid(e.to_string()))?,
                    )?;
                    let text = dataset
                        .ds
                        .algorithms()
                        .stats_of(tx.snapshot(), &req, &opts)?;
                    Ok(text.as_str().to_owned())
                })
        })
        .await
    }

    /// Insert (or remove) the quads of a request in the binary form of `input.rs`, and
    /// answer the number that changed.
    ///
    /// The write runs on the transaction's thread. On a dataset in memory, when no other
    /// request is pending there, this thread waits until the write is done, so nothing is
    /// pending when the call returns, as P05 §5.4 asks. That wait has no bound: it spins
    /// for up to `WORKER_SPIN` and then sleeps, and its usual length is not measured yet.
    /// Otherwise it waits up to `INLINE_WAIT` before it returns a promise.
    #[napi(ts_return_type = "number | Promise<number>")]
    pub fn write<'env>(
        &self,
        env: &'env napi::Env,
        insert: bool,
        text: String,
        data: Uint32ArraySlice<'_>,
    ) -> napi::Result<Either<u32, PromiseRaw<'env, u32>>> {
        if self.poisoned.load(Ordering::Relaxed) {
            return Err(invalid("transaction was aborted by an earlier failure"));
        }
        let request = input::read(&self.handles, &text, &data).map_err(err)?;
        self.write_request(env, insert, request)
    }
    #[napi(ts_return_type = "number | Promise<number>")]
    #[allow(clippy::too_many_arguments)]
    pub fn write_handles<'env>(
        &self,
        env: &'env napi::Env,
        insert: bool,
        s: u32,
        p: u32,
        o: u32,
        g: u32,
    ) -> napi::Result<Either<u32, PromiseRaw<'env, u32>>> {
        if self.poisoned.load(Ordering::Relaxed) {
            return Err(invalid("transaction was aborted by an earlier failure"));
        }
        let request = input::quad_handles(&self.handles, [s, p, o, g]).map_err(err)?;
        self.write_request(env, insert, request)
    }
    #[napi]
    pub async fn query(
        &self,
        text: String,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<NativeResult> {
        let worker = self.inner.clone();
        let v = parse(&options)?;
        let deadline = operation_deadline(&v).map_err(err)?;
        execution(&v, true)?;
        let dataset = self
            .dataset
            .upgrade()
            .ok_or_else(|| invalid("the dataset is closed"))?;
        let flag = cancel.flag.clone();
        let first = first_batch_option(&v);
        blocking(move || {
            let worker = worker.lock();
            worker
                .as_ref()
                .ok_or_else(|| EngineError::invalid("transaction ended"))?
                .run(move |tx| {
                    tx.query_with(&text, &read_options(&dataset.ds, &v, flag, true, deadline)?)
                })
                .and_then(|result| NativeResult::query(result).with_first(first))
        })
        .await
    }
    #[napi]
    pub async fn update(
        &self,
        text: String,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<String> {
        if self.poisoned.load(Ordering::Relaxed) {
            return Err(invalid("transaction was aborted by an earlier failure"));
        }
        let worker = self.inner.clone();
        let v = parse(&options)?;
        let flag = cancel.flag.clone();
        let deadline = operation_deadline(&v).map_err(err)?;
        let result = blocking(move || {
            let worker = worker.lock();
            worker
                .as_ref()
                .ok_or_else(|| EngineError::invalid("transaction ended"))?
                .run(move |tx| {
                    let r = tx.update_with(&text, &query_options(&v, flag, deadline)?)?;
                    Ok(json!({
                        "inserted": r.inserted.to_string(),
                        "deleted": r.deleted.to_string(),
                    })
                    .to_string())
                })
        })
        .await;
        if result
            .as_ref()
            .is_err_and(|e| !e.reason.contains("SparqlSyntaxError"))
        {
            self.poisoned.store(true, Ordering::Relaxed)
        }
        result
    }
    #[napi]
    pub async fn matched(
        &self,
        pattern: String,
        first_rows: Option<u32>,
        first_bytes: Option<u32>,
    ) -> napi::Result<NativeResult> {
        let worker = self.inner.clone();
        let v = parse(&pattern)?;
        let first = first_batch(first_rows, first_bytes);
        blocking(move || {
            let worker = worker.lock();
            worker
                .as_ref()
                .ok_or_else(|| EngineError::invalid("transaction ended"))?
                .run(move |tx| {
                    NativeResult::scan(sparkles::embed::quads_in(tx.snapshot(), &quad_pattern(&v)?))
                        .with_first(first)
                })
        })
        .await
    }
    /// `matched` for a pattern in the binary form of `input.rs`, which is read before the
    /// call returns.
    #[napi(ts_return_type = "Promise<NativeResult>")]
    pub fn matched_request<'env>(
        &self,
        env: &'env napi::Env,
        text: String,
        data: Uint32ArraySlice<'_>,
        first_rows: u32,
        first_bytes: u32,
    ) -> napi::Result<PromiseRaw<'env, NativeResult>> {
        let request = input::read(&self.handles, &text, &data).map_err(err)?;
        let pattern = request.pattern(0).map_err(err)?;
        let first = first_batch(Some(first_rows), Some(first_bytes));
        let worker = self.inner.clone();
        env.spawn_future(async move {
            blocking(move || {
                let worker = worker.lock();
                worker
                    .as_ref()
                    .ok_or_else(|| EngineError::invalid("transaction ended"))?
                    .run(move |tx| {
                        NativeResult::scan(sparkles::embed::quads_in(tx.snapshot(), &pattern))
                            .with_first(first)
                    })
            })
            .await
        })
    }
    /// Remove every quad that `matched` gives for a pattern in the binary form of
    /// `input.rs`, in one request; the number removed, as decimal text. The request is
    /// read before the call returns. Cancelling stops the removal within one batch of the
    /// scan's keys, whether or not those keys match. A failure, a cancellation included, aborts the transaction, as a failed
    /// write does.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn remove_matching<'env>(
        &self,
        env: &'env napi::Env,
        text: String,
        data: Uint32ArraySlice<'_>,
        cancel: &Cancellation,
    ) -> napi::Result<PromiseRaw<'env, String>> {
        if self.poisoned.load(Ordering::Relaxed) {
            return Err(invalid("transaction was aborted by an earlier failure"));
        }
        let request = input::read(&self.handles, &text, &data).map_err(err)?;
        let pattern = request.pattern(0).map_err(err)?;
        let worker = self.inner.clone();
        let poisoned = self.poisoned.clone();
        let flag = cancel.flag.clone();
        env.spawn_future(async move {
            let r = blocking(move || {
                let worker = worker.lock();
                worker
                    .as_ref()
                    .ok_or_else(|| EngineError::invalid("transaction ended"))?
                    .run(move |tx| {
                        remove_matching(tx, &pattern, cancelled(&flag)).map(|n| n.to_string())
                    })
            })
            .await;
            if r.is_err() {
                poisoned.store(true, Ordering::Relaxed);
            }
            r
        })
    }
    #[napi]
    pub fn end<'env>(
        &self,
        env: &'env napi::Env,
        commit: bool,
    ) -> napi::Result<PromiseRaw<'env, String>> {
        let permit = self.permit.clone();
        let worker = self.inner.clone();
        let poisoned = self.poisoned.load(Ordering::Relaxed);
        let handles = self.handles.clone();
        let committed = self.committed.clone();
        env.spawn_future(async move {
            let r = blocking(move || {
                let worker = worker
                    .lock()
                    .take()
                    .ok_or_else(|| EngineError::invalid("transaction ended"))?;
                if commit && !poisoned {
                    let r = worker.commit();
                    // a failed commit takes back the terms it added, and their kept ids
                    if r.is_ok() {
                        committed.store(true, Ordering::Relaxed);
                    } else {
                        handles.invalidate();
                    }
                    r.map(|r| receipt(&r).to_string())
                } else {
                    worker.abort();
                    if commit {
                        Err(EngineError::invalid(
                            "transaction was aborted by an earlier failure",
                        ))
                    } else {
                        Ok("null".into())
                    }
                }
            })
            .await;
            permit.lock().take();
            r
        })
    }
}

impl NativeDataset {
    fn contains_terms_request(
        &self,
        shared: Arc<Shared>,
        request: input::Request,
    ) -> napi::Result<Option<bool>> {
        let snap = shared.ds.snapshot();
        match request
            .contains(0, &snap, self.handles.epoch())
            .map_err(err)?
        {
            Some(found) => Ok(Some(found)),
            None => sparkles::embed::contains_in(&snap, &request.pattern(0).map_err(err)?)
                .map(Some)
                .map_err(err),
        }
    }
}

impl NativeDataset {
    fn write_one_request<'env>(
        &self,
        env: &'env napi::Env,
        insert: bool,
        request: input::Request,
        cancel: &Cancellation,
        shared: Arc<Shared>,
    ) -> napi::Result<PromiseRaw<'env, bool>> {
        if request.rows != 1 {
            return Err(invalid("expected one quad"));
        }
        let handles = self.handles.clone();
        let flag = cancel.flag.clone();
        env.spawn_future(async move {
            let _permit = writer_permit(&shared, &Value::Null, &flag, None).await?;
            blocking(move || {
                let epoch = handles.epoch();
                let r = write_options(&Value::Null, flag).and_then(|opts| {
                    shared.ds.transaction_receipt_with(opts, |tx| {
                        if insert {
                            request.insert(tx, epoch)
                        } else {
                            request.remove(tx, epoch)
                        }
                    })
                });
                match r {
                    Ok((n, _)) => Ok(n > 0),
                    Err(e) => {
                        // the ids of terms the transaction added are gone with it
                        handles.invalidate();
                        Err(e)
                    }
                }
            })
            .await
        })
    }
}

impl NativeTransaction {
    fn write_request<'env>(
        &self,
        env: &'env napi::Env,
        insert: bool,
        request: input::Request,
    ) -> napi::Result<Either<u32, PromiseRaw<'env, u32>>> {
        let epoch = self.handles.epoch();
        let op = move |tx: &mut sparkles::Transaction<'_>| {
            if insert {
                request.insert(tx, epoch)
            } else {
                request.remove(tx, epoch)
            }
        };
        let poisoned = self.poisoned.clone();
        let settle = move |r: sparkles::Result<u32>| {
            if r.is_err() {
                poisoned.store(true, Ordering::Relaxed)
            }
            r.map_err(err)
        };
        let worker = self.inner.clone();
        let Some(guard) = worker.try_lock() else {
            // another call holds the worker, so wait for it on the pool
            return env
                .spawn_future(async move {
                    let r = tokio::task::spawn_blocking(move || {
                        worker
                            .lock()
                            .as_ref()
                            .ok_or_else(|| EngineError::invalid("transaction ended"))?
                            .run(op)
                    })
                    .await
                    .unwrap_or_else(|e| Err(EngineError::invalid(e.to_string())));
                    settle(r)
                })
                .map(Either::B);
        };
        let Some(w) = guard.as_ref() else {
            return settle(Err(EngineError::invalid("transaction ended"))).map(Either::A);
        };
        let op = if self.memory {
            match w.try_here(op) {
                Ok(r) => return settle(r).map(Either::A),
                Err(op) => op,
            }
        } else {
            op
        };
        // The request goes straight to the transaction's thread. A small write answers
        // within microseconds, so this thread waits for it for a few microseconds and
        // returns the answer itself, which wakes no other thread. A later answer comes
        // through a promise.
        let handoff = Arc::new(Mutex::new(Handoff::Waiting));
        let reply = Reply(Some(handoff.clone()));
        let submitted = w.submit(op, move |r| reply.send(r));
        drop(guard);
        if let Err(e) = submitted {
            return settle(Err(e)).map(Either::A);
        }
        let start = Instant::now();
        let mut round = 0u32;
        loop {
            if let Some(r) = handoff.lock().take_ready() {
                return settle(r).map(Either::A);
            }
            round = round.wrapping_add(1);
            if round.is_multiple_of(64) && start.elapsed() >= INLINE_WAIT {
                break;
            }
            std::hint::spin_loop();
        }
        let (send, answer) = tokio::sync::oneshot::channel();
        {
            let mut state = handoff.lock();
            if let Some(r) = state.take_ready() {
                return settle(r).map(Either::A);
            }
            *state = Handoff::Promised(send);
        }
        env.spawn_future(async move {
            settle(
                answer
                    .await
                    .unwrap_or_else(|_| Err(EngineError::invalid("transaction ended"))),
            )
        })
        .map(Either::B)
    }
}

#[cfg(test)]
mod history_error_tests {
    use super::*;

    #[test]
    fn busy_timeout_and_cancellation_are_distinct() {
        for (cause, class, retryable) in [
            (EngineError::WriterBusy, "BusyError", true),
            (EngineError::Timeout, "QueryTimeoutError", false),
            (EngineError::Cancelled, "CancelledError", false),
        ] {
            let code = cause.code().to_owned();
            let wire: Value = serde_json::from_str(&err(cause).reason).unwrap();
            assert_eq!(wire["kind"], class);
            assert_eq!(wire["details"]["code"], code);
            assert_eq!(wire["details"]["retryable"], retryable);
        }
    }

    #[test]
    fn gone_history_keeps_node_classification_with_known_or_unresolved_sequence() {
        for seq in [Some(12), None] {
            let error = EngineError::HistoryGone(Box::new(sparkles::history::HistoryGone {
                message: "retained state is gone".into(),
                seq,
                at: seq.is_none().then_some(sparkles::history::At::Time(1_000)),
                head: 57,
                snapshot: None,
                reconstructable: vec![(40, 57)],
                metadata: None,
            }));
            let error = err(error);
            let wire: Value = serde_json::from_str(&error.reason).unwrap();
            assert_eq!(wire["kind"], "NotFoundError");
            assert_eq!(wire["message"], "retained state is gone");
        }
    }

    #[test]
    fn closing_streaming_select_during_term_decode_preserves_final_statistics() {
        let ds = Dataset::memory();
        ds.load_str(
            concat!(
                "<http://e/s> <http://e/p> <http://e/o1> .\n",
                "<http://e/s> <http://e/p> <http://e/o2> .\n",
                "<http://e/s> <http://e/p> <http://e/o3> .\n",
            ),
            sparkles::io::RdfFormat::NTriples,
        )
        .unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let exec = open_query_cursor(
            None,
            &ds,
            "SELECT ?o WHERE { <http://e/s> <http://e/p> ?o }",
            &json!({}),
            cancel.clone(),
            sparkles::sparql::ExecutionMode::Streaming,
        )
        .unwrap();
        let sparkles::sparql::QueryExecution::Select(mut select_cursor) = exec else {
            panic!("expected streaming SELECT cursor");
        };
        // Preload the batch so `pull` enters term decoding without calling `next_batch`.
        let preloaded = select_cursor.next_batch().unwrap().expect("expected batch");
        assert_eq!(preloaded.len(), 3);
        let cursor = Arc::new(Mutex::new(Some(Cursor {
            rows: Rows::Streaming(Box::new(SelectCursor {
                continued: false,
                dictionary: None,
                cursor: *select_cursor,
                batch: Some(preloaded),
                row: 0,
                closed_by_cancel: false,
            })),
            pos: 0,
            returned: None,
        })));
        let statistics: Arc<Mutex<Option<SavedJson>>> = Default::default();
        let close_requested = AtomicBool::new(false);

        // First pull publishes 1 row cleanly (`c.pos == 1`).
        let first = pull(&cursor, &statistics, &None, &close_requested, 1, 65536).unwrap();
        assert!(first.is_some());
        assert_eq!(cursor.lock().as_ref().unwrap().pos, 1);

        // The second pull now checks cancellation when it reserves the wire
        // header, even before it attempts to decode the next term.
        close_requested.store(true, Ordering::Release);
        cancel.store(true, Ordering::Release);

        let res = pull(&cursor, &statistics, &None, &close_requested, 2, 65536);
        assert!(matches!(res, Err(EngineError::Cancelled)));
        assert!(
            cursor.lock().is_some(),
            "decode cancellation must leave cursor intact for close() finalization"
        );
        assert_eq!(
            cursor.lock().as_ref().unwrap().pos,
            1,
            "failed pull must not advance published row count"
        );

        // Also test mid-batch cancellation after 1 row has already been encoded in the
        // failing pull: start at `pos = 4` with a 2-row batch where row 0 has `?b = None`
        // (unbound, skipping `batch.term()`) and row 1 has `?b = <http://e/opt>` (calling
        // `batch.term()` and observing `cancel3`).
        let ds3 = Dataset::memory();
        ds3.load_str(
            "<http://e/s1> <http://e/a> <http://e/v1> .\n<http://e/s2> <http://e/a> <http://e/v2> .\n<http://e/s2> <http://e/b> <http://e/opt> .\n",
            sparkles::io::RdfFormat::NTriples,
        )
        .unwrap();
        let cancel3 = Arc::new(AtomicBool::new(false));
        // Use separate cancellation flags for the preloaded source batch
        // and the receiving cursor. The wire header and unbound row must
        // still be admitted so that cancellation occurs inside batch.term().
        let stream = |flag| {
            let exec = open_query_cursor(
                None,
                &ds3,
                "SELECT ?b WHERE { ?s <http://e/a> ?v OPTIONAL { ?s <http://e/b> ?b } } ORDER BY ?v",
                &json!({}),
                flag,
                sparkles::sparql::ExecutionMode::Streaming,
            )
            .unwrap();
            let sparkles::sparql::QueryExecution::Select(cursor) = exec else {
                panic!("expected streaming SELECT cursor");
            };
            cursor
        };
        let mut source = stream(cancel3.clone());
        let select_cursor3 = stream(Arc::new(AtomicBool::new(false)));
        let preloaded3 = source.next_batch().unwrap().expect("expected 2-row batch");
        assert_eq!(preloaded3.len(), 2);
        // Row 0 has `?b = None` (unbound, skips `batch.term()`), row 1 has `?b = <http://e/opt>`
        // (calls `batch.term()` and observes `cancel3`).
        let cursor3 = Arc::new(Mutex::new(Some(Cursor {
            rows: Rows::Streaming(Box::new(SelectCursor {
                continued: false,
                dictionary: None,
                cursor: *select_cursor3,
                batch: Some(preloaded3),
                row: 0,
                closed_by_cancel: false,
            })),
            pos: 4,
            returned: None,
        })));
        cancel3.store(true, Ordering::Release);
        let res3 = pull(&cursor3, &statistics, &None, &close_requested, 2, 65536);
        assert!(matches!(res3, Err(EngineError::Cancelled)));
        let mut taken3 = cursor3.lock().take().expect("cursor still present");
        let Rows::Streaming(state3) = &mut taken3.rows else {
            unreachable!();
        };
        assert_eq!(
            state3.row, 1,
            "row 0 was encoded into the discarded in-flight batch before row 1 cancelled"
        );
        state3.cursor.close();
        let final_json3 = state3.save_stats(taken3.pos, true).unwrap()();
        let parsed3: Value = serde_json::from_str(&final_json3).unwrap();
        assert_eq!(parsed3["stats"]["status"], "stopped");
        assert_eq!(
            parsed3["sentRows"], 4,
            "discarded row from cancelled in-flight batch must not be counted in sentRows"
        );

        // Finalize the first cursor too and verify its exact sentRows (1) and status.
        let mut taken = cursor.lock().take().expect("cursor still present");
        let Rows::Streaming(state) = &mut taken.rows else {
            unreachable!();
        };
        state.cursor.close();
        let final_json = state.save_stats(taken.pos, true).unwrap()();
        let parsed: Value = serde_json::from_str(&final_json).unwrap();
        assert_eq!(parsed["stats"]["status"], "stopped");
        assert_eq!(parsed["sentRows"], 1);
    }

    #[test]
    fn wire_error_on_streaming_select_records_final_statistics_and_closes_cursor() {
        let ds = Dataset::memory();
        ds.load_str(
            "<http://e/s> <http://e/p> <http://e/o1> .\n<http://e/s> <http://e/p> <http://e/o2> .\n",
            sparkles::io::RdfFormat::NTriples,
        )
        .unwrap();
        let exec = open_query_cursor(
            None,
            &ds,
            "SELECT ?o WHERE { <http://e/s> <http://e/p> ?o }",
            &json!({}),
            Arc::new(AtomicBool::new(false)),
            sparkles::sparql::ExecutionMode::Streaming,
        )
        .unwrap();
        let sparkles::sparql::QueryExecution::Select(mut select_cursor) = exec else {
            panic!("expected streaming SELECT cursor");
        };
        // Pull the final batch so the core cursor reaches `Complete` while rows remain
        // buffered in `SelectCursor::batch` (where `closing = false` would report `open`).
        let buffered = select_cursor.next_batch().unwrap().expect("expected batch");
        assert_eq!(buffered.len(), 2);
        assert_eq!(
            select_cursor.stats().status,
            sparkles::sparql::CursorStatus::Complete
        );
        let mut lock = Some(Cursor {
            rows: Rows::Streaming(Box::new(SelectCursor {
                continued: false,
                dictionary: None,
                cursor: *select_cursor,
                batch: Some(buffered),
                row: 0,
                closed_by_cancel: false,
            })),
            pos: 2,
            returned: None,
        });
        let statistics: Mutex<Option<SavedJson>> = Default::default();
        let error = EngineError::invalid("wire batch text exceeds u32 UTF-16 offset limit");
        close_cursor_for_wire_error(&mut lock, &statistics, &error);
        assert!(lock.is_none());
        let saved = statistics
            .lock()
            .as_ref()
            .expect("final statistics must be recorded on wire error")();
        let parsed: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(parsed["stats"]["status"], "failed");
        assert_eq!(parsed["stats"]["error"], error.to_string());
        assert_eq!(parsed["sentRows"], 2);
    }
}

#[cfg(all(test, feature = "reasoning"))]
mod inference_tests {
    use super::*;

    #[test]
    fn sparse_query_and_explain_options_use_the_current_setting() {
        let ds = Dataset::memory();
        ds.set_query_reasoning(Some(
            inference::setting(json!({
                "default":"demand", "profile":"rdfs", "budget":{"maxDerived":17,"maxUnion":42}
            }))
            .unwrap(),
        ))
        .unwrap();
        let resolve = |v: Value| resolved_read_options(&ds, &v, Arc::default(), false, None);
        let (opts, effective) =
            resolve(json!({"at":"commit:0","inference":{"profile":"owl-ql"}})).unwrap();
        let effective = json!(effective);
        assert!(opts.reasoning.is_some());
        assert_eq!(effective["mode"], "demand");
        assert_eq!(effective["profile"], "owl-ql");
        assert_eq!(effective["maxDerived"], 17);
        assert_eq!(effective["maxUnion"], 42);
        let (off, _) = resolve(json!({"inference":{"mode":"off"}})).unwrap();
        assert!(
            off.reasoning.is_none() && off.rdfs.is_none() && off.default_graph_extra.is_empty()
        );
        for v in [
            json!({"inference":{"mode":"classify"}}),
            json!({"inference":{"maxDerived":0}}),
            // JSON.stringify turns both NaN and infinity into null.
            json!({"inference":{"maxDerived":null}}),
            json!({"inference":{"maxDerived":1.25}}),
            json!({"inference":{"maxDerived":1u64 << 53}}),
            json!({"inference":{"max_derived":null}}),
            json!({"inference":{"mode":"off","profile":"owl-ql"}}),
            json!({"includeInferred":false,"inference":{"mode":"auto"}}),
        ] {
            assert!(resolve(v).is_err());
        }
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;

    #[tokio::test]
    async fn queued_and_expired_requests_cannot_take_permits() {
        let s = Arc::new(Semaphore::new(0));
        let flag = AtomicBool::new(false);
        let v = json!({"timeout": 5});
        let deadline = operation_deadline(&v).unwrap();
        let failure = permit_until(s.clone(), &v, &flag, deadline, || false)
            .await
            .unwrap_err();
        assert!(failure.reason.contains("QueryTimeoutError"));
        s.add_permits(1);
        assert!(
            permit_until(s.clone(), &v, &flag, deadline, || false)
                .await
                .is_err()
        );
        assert_eq!(s.available_permits(), 1);
        assert!(matches!(
            query_options(&v, Arc::default(), deadline),
            Err(EngineError::Timeout)
        ));
    }

    #[test]
    fn resuming_a_cursor_pauses_only_the_consumers_time() {
        use std::sync::atomic::AtomicU64;
        let pause = AtomicU64::new(0);
        let now = Instant::now();
        let expired = now - Duration::from_secs(5);
        let resumed =
            resume_deadline(Some(expired), &pause, Some(now - Duration::from_secs(2))).unwrap();
        assert!(resumed >= expired + Duration::from_secs(2));
        assert!(resumed < Instant::now());
        assert_eq!(resume_deadline(Some(expired), &pause, None), Some(resumed));
    }

    #[test]
    fn query_limits_are_checked_before_conversion() {
        for n in [
            json!(0),
            json!(-1),
            json!(0.25),
            json!(null),
            json!(1_u64 << 53),
        ] {
            assert!(query_options(&json!({"maxRows": n}), Arc::default(), None).is_err());
            assert!(operation_deadline(&json!({"timeout": n})).is_err());
        }
        let v = json!({"timeout": 1000, "maxMemoryBytes": 1024});
        let deadline = operation_deadline(&v).unwrap();
        let opts = query_options(&v, Arc::default(), deadline).unwrap();
        assert_eq!(opts.deadline, deadline);
        assert_eq!(opts.write.deadline, deadline);
        assert_eq!(opts.timeout, None);
        assert_eq!(opts.max_rows, None);
        assert_eq!(opts.max_memory_bytes, Some(1024));
    }

    #[test]
    fn canonical_error_categories_fix_node_fallthroughs() {
        let kind_of = |e: EngineError| -> String {
            let v: Value = serde_json::from_str(err(e).reason.as_str()).unwrap();
            v["kind"].as_str().unwrap().to_string()
        };
        assert_eq!(
            kind_of(EngineError::HistoryUnsupported("no history".into())),
            "UnsupportedError"
        );
        assert_eq!(
            kind_of(EngineError::TextUnavailable("stale".into())),
            "UnsupportedError"
        );
        let make_patch = |kind| {
            EngineError::Patch(Box::new(sparkles::patch::PatchError {
                kind,
                message: "bad".into(),
                row: None,
                line: Some(1),
                column: None,
                offset: None,
                mismatch: None,
            }))
        };
        assert_eq!(
            kind_of(make_patch(sparkles::patch::PatchErrorKind::Syntax)),
            "RdfSyntaxError"
        );
        assert_eq!(
            kind_of(make_patch(sparkles::patch::PatchErrorKind::Term)),
            "InvalidInputError"
        );
        assert_eq!(
            kind_of(make_patch(sparkles::patch::PatchErrorKind::PrevMismatch)),
            "ConflictError"
        );
        assert_eq!(kind_of(EngineError::WriterBusy), "BusyError");
    }
}
