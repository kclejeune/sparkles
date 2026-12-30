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
mod result_cursor;
#[cfg(test)]
mod tests;
mod txn;
pub use result_cursor::NativeResult;
pub(crate) use result_cursor::{Cursor, Rows, pull, resume_deadline};
pub use txn::NativeTransaction;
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

const MAX_LEGACY_WINDOWS_DIR_UTF16: usize = 248;

fn is_windows_drive_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.first().is_some_and(u8::is_ascii_alphabetic)
        && b.get(1) == Some(&b':')
        && matches!(b.get(2), Some(b'\\' | b'/'))
}

fn is_reserved_windows_device_name(component: &str) -> bool {
    let stem = component
        .split(['.', ':'])
        .next()
        .unwrap_or(component)
        .trim_end_matches(' ');
    if stem.eq_ignore_ascii_case("CON")
        || stem.eq_ignore_ascii_case("PRN")
        || stem.eq_ignore_ascii_case("AUX")
        || stem.eq_ignore_ascii_case("NUL")
    {
        return true;
    }
    let Some(prefix) = stem.get(..3) else {
        return false;
    };
    (prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
        && matches!(
            &stem[3..],
            "1" | "2"
                | "3"
                | "4"
                | "5"
                | "6"
                | "7"
                | "8"
                | "9"
                | "\u{00B9}"
                | "\u{00B2}"
                | "\u{00B3}"
        )
}

fn is_safe_windows_component(component: &str) -> bool {
    !component.is_empty()
        && component != "."
        && component != ".."
        && !component.ends_with(['.', ' '])
        && !component.contains('/')
        && !is_reserved_windows_device_name(component)
}

fn has_unc_server_and_share(rest: &str) -> bool {
    let mut parts = rest.split(['\\', '/']);
    parts.next().is_some_and(|server| !server.is_empty())
        && parts.next().is_some_and(|share| !share.is_empty())
}

/// Strip a Windows `\\?\` verbatim prefix from standard drive and UNC paths only
/// when the stripped path stays below the legacy directory length limit and every
/// component preserves its Win32 identity without verbatim parsing.
pub(crate) fn strip_verbatim_prefix_str(s: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        let mut parts = rest.split('\\');
        let has_server_and_share = parts.next().is_some_and(is_safe_windows_component)
            && parts.next().is_some_and(is_safe_windows_component);
        if has_server_and_share
            && 2 + rest.encode_utf16().count() < MAX_LEGACY_WINDOWS_DIR_UTF16
            && parts.all(is_safe_windows_component)
        {
            return std::borrow::Cow::Owned(format!(r"\\{rest}"));
        }
        return std::borrow::Cow::Borrowed(s);
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        let is_drive_backslash = b.first().is_some_and(u8::is_ascii_alphabetic)
            && b.get(1) == Some(&b':')
            && b.get(2) == Some(&b'\\');
        if is_drive_backslash && rest.encode_utf16().count() < MAX_LEGACY_WINDOWS_DIR_UTF16 {
            let tail = &rest[3..];
            if tail.is_empty() || tail.split('\\').all(is_safe_windows_component) {
                return std::borrow::Cow::Borrowed(rest);
            }
        }
    }
    std::borrow::Cow::Borrowed(s)
}

pub(crate) fn canonical_path(path: impl AsRef<Path>) -> std::io::Result<PathBuf> {
    let path = std::fs::canonicalize(path)?;
    #[cfg(windows)]
    if let Some(s) = path.to_str() {
        return Ok(PathBuf::from(strip_verbatim_prefix_str(s).into_owned()));
    }
    Ok(path)
}

/// Format an absolute filesystem path string as an RFC 8089 `file://` IRI without
/// raw Windows verbatim prefixes or unencoded backslashes. Returns `None` for
/// relative paths and unsupported device paths.
pub(crate) fn file_url_from_str(raw: &str) -> Option<String> {
    let stripped = strip_verbatim_prefix_str(raw);
    let s = stripped.as_ref();
    let (prefix, body, convert_backslash) = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        if !has_unc_server_and_share(rest) {
            return None;
        }
        ("file://", rest, true)
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        if !is_windows_drive_prefix(rest) {
            return None;
        }
        ("file:///", rest, true)
    } else if s.starts_with(r"\\.\") || s.starts_with(r"\\./") {
        return None;
    } else if let Some(rest) = s.strip_prefix(r"\\") {
        if !has_unc_server_and_share(rest) {
            return None;
        }
        ("file://", rest, true)
    } else if is_windows_drive_prefix(s) {
        ("file:///", s, true)
    } else if s.starts_with('/') {
        ("file://", s, false)
    } else {
        return None;
    };
    let mut out = String::with_capacity(prefix.len() + body.len());
    out.push_str(prefix);
    for &b in body.as_bytes() {
        let b = if convert_backslash && b == b'\\' {
            b'/'
        } else {
            b
        };
        if matches!(
            b,
            b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'-'
                | b'.'
                | b'_'
                | b'~'
                | b'!'
                | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
                | b'@'
                | b'/'
        ) {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    Some(out)
}

pub(crate) fn file_url_from_path(path: &Path) -> Option<String> {
    let abs = match canonical_path(path) {
        Ok(p) => p,
        Err(_) if path.is_absolute() => path.to_path_buf(),
        Err(_) => std::env::current_dir().ok()?.join(path),
    };
    abs.to_str().and_then(file_url_from_str)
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
            let key = canonical_path(path)?;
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

/// The longest batch of `contains_all_terms` that a dataset in memory answers on the
/// JavaScript thread. Its lookups take a few tens of microseconds in all, about what
/// the round trip through the pool takes.
const CONTAINS_ALL_INLINE: usize = 256;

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
