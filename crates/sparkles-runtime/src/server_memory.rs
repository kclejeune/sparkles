//! Server-wide memory settings: the memory profiles, the shared cache sizes and the
//! query memory pool with its admission queue (spec X08 §2 to §4).

pub mod transfer;
use crate::ratelimit::Class;
use crate::state::AppState;
use axum::extract::{MatchedPath, Request, State};
use axum::middleware::Next;
use axum::response::IntoResponse;
use axum::response::Response;
use serde_json::{Value as J, json};
use sparkles::sparql::pool::{INITIAL_GRANT, PoolGrant};
use sparkles::store::caches::CacheSizes;
use std::fmt::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// A set of defaults for the memory flags. A flag given on the command line overrides
/// the profile, and the profile overrides the built-in default.
#[derive(clap::ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Profile {
    #[default]
    Default,
    Small,
}

impl Profile {
    pub fn name(self) -> &'static str {
        match self {
            Profile::Default => "default",
            Profile::Small => "small",
        }
    }

    /// The profile's cache sizes.
    pub fn caches(self) -> CacheSizes {
        match self {
            Profile::Default => CacheSizes::default(),
            Profile::Small => CacheSizes::small(),
        }
    }

    /// The profile's budget for one query, in MiB.
    pub fn query_memory_mb(self) -> u64 {
        match self {
            Profile::Default => 8192,
            Profile::Small => 1024,
        }
    }

    /// The profile's query memory pool in MiB, or `None` when the pool is sized from the
    /// memory of the host.
    pub fn total_query_memory_mb(self) -> Option<u64> {
        match self {
            Profile::Default => None,
            Profile::Small => Some(2048),
        }
    }
}

/// Memory-profile and cache-size flags passed from the CLI.
#[derive(Clone, Copy, Debug, Default)]
pub struct CacheFlags {
    pub memory_profile: Profile,
    pub cache_mb: Option<u64>,
    pub result_cache_mb: Option<u64>,
    pub service_cache_mb: Option<u64>,
    pub history_cache_mb: Option<u64>,
    #[cfg(feature = "reasoning")]
    pub derived_table_cache_mb: Option<u64>,
}

/// The derived reasoning table cache of the `default` profile, in bytes.
const DERIVED_TABLES_DEFAULT: u64 = 256 << 20;
/// The derived reasoning table cache of the `small` profile, in bytes.
const DERIVED_TABLES_SMALL: u64 = 64 << 20;

/// The share of the process's memory that the `default` profile's caches may take
/// together (one part in `CACHE_SHARE`). On a host or in a container with less memory
/// than `CACHE_SHARE` times their built-in total (about 8.3 GiB, or 7.3 GiB in a build
/// without the derived table cache of reasoning), the caches that no
/// flag sizes shrink in proportion, down to the `small` profile's sizes.
const CACHE_SHARE: u64 = 4;

/// The factor, as (numerator, denominator), that the `default` profile's caches are
/// scaled by for a process with `available` bytes of memory: 1 when they fit in
/// [`CACHE_SHARE`] of it, or when the memory is unknown.
fn scale(profile: Profile, available: Option<u64>) -> (u64, u64) {
    let Some(available) = available.filter(|_| profile == Profile::Default) else {
        return (1, 1);
    };
    let c = CacheSizes::default();
    // the derived table cache counts only where it is built
    let derived = if cfg!(feature = "reasoning") {
        DERIVED_TABLES_DEFAULT
    } else {
        0
    };
    let total = [c.blocks, c.results, c.service, c.history, derived]
        .into_iter()
        .fold(0u64, u64::saturating_add);
    let budget = available / CACHE_SHARE;
    if budget >= total {
        (1, 1)
    } else {
        (budget, total)
    }
}

/// `default` scaled by `factor`, rounded down to whole MiB, and no smaller than `floor`.
fn scaled(default: u64, floor: u64, (num, den): (u64, u64)) -> u64 {
    let v = (default as u128 * num as u128 / den.max(1) as u128) as u64;
    ((v >> 20) << 20).max(floor)
}

/// The cache sizes: each flag, else the profile's value. The `default` profile's
/// values shrink on a host with little memory (see [`CACHE_SHARE`]).
pub fn cache_sizes(cli: &CacheFlags) -> CacheSizes {
    cache_sizes_for(cli, available_memory())
}

/// [`cache_sizes`] for a process with `available` bytes of memory.
pub fn cache_sizes_for(cli: &CacheFlags, available: Option<u64>) -> CacheSizes {
    let p = cli.memory_profile.caches();
    let small = CacheSizes::small();
    let f = scale(cli.memory_profile, available);
    let mib = |flag: Option<u64>, profile: u64, floor: u64| {
        flag.map_or_else(|| scaled(profile, floor.min(profile), f), |m| m << 20)
    };
    CacheSizes {
        blocks: mib(cli.cache_mb, p.blocks, small.blocks),
        results: mib(cli.result_cache_mb, p.results, small.results),
        service: mib(cli.service_cache_mb, p.service, small.service),
        history: mib(cli.history_cache_mb, p.history, small.history),
    }
}

/// The separate process-wide table cache, when query-time reasoning is built: the flag,
/// else the profile's size (256 MiB, `small`: 64 MiB), which the `default` profile
/// shrinks on a host with little memory as it does the other caches.
pub fn derived_table_cache_bytes(cli: &CacheFlags) -> u64 {
    derived_table_cache_bytes_for(cli, available_memory())
}

/// [`derived_table_cache_bytes`] for a process with `available` bytes of memory.
pub fn derived_table_cache_bytes_for(cli: &CacheFlags, available: Option<u64>) -> u64 {
    #[cfg(feature = "reasoning")]
    {
        if let Some(mb) = cli.derived_table_cache_mb {
            return mb << 20;
        }
        match cli.memory_profile {
            Profile::Small => DERIVED_TABLES_SMALL,
            Profile::Default => scaled(
                DERIVED_TABLES_DEFAULT,
                DERIVED_TABLES_SMALL,
                scale(Profile::Default, available),
            ),
        }
    }
    #[cfg(not(feature = "reasoning"))]
    {
        let _ = (cli, available, DERIVED_TABLES_DEFAULT, DERIVED_TABLES_SMALL);
        0
    }
}

/// Process-wide retained table estimates, rather than per-dataset usage or RSS.
pub fn derived_table_cache_stats() -> Option<J> {
    #[cfg(feature = "reasoning")]
    {
        let s = sparkles_reasoner::tables::snapshot();
        Some(json!({
            "scope": "process",
            "enabled": s.capacity_bytes > 0,
            "capacityBytes": s.capacity_bytes,
            "estimatedBytes": s.estimated_bytes,
            "tables": s.tables,
            "hits": s.hits,
            "misses": s.misses,
        }))
    }
    #[cfg(not(feature = "reasoning"))]
    {
        None
    }
}

/// The smallest pool the host-derived default produces.
const MIN_POOL: u64 = 256 << 20;

/// The memory the process may use: the cgroup v2 limit of its cgroup when one is set,
/// otherwise the physical memory. `None` when neither is known (not Linux).
pub fn available_memory() -> Option<u64> {
    let read = |p: &std::path::Path| std::fs::read_to_string(p).ok();
    let limit = cgroup_memory_limit(
        &read("/proc/self/cgroup".as_ref()).unwrap_or_default(),
        read("/proc/self/mountinfo".as_ref()).as_deref(),
        read,
    );
    let physical = std::fs::read_to_string("/proc/meminfo").ok().and_then(|s| {
        s.lines()
            .find_map(|l| l.strip_prefix("MemTotal:"))
            .and_then(|r| r.split_whitespace().next()?.parse::<u64>().ok())
            .map(|kb| kb << 10)
    });
    match (limit, physical) {
        (Some(l), Some(p)) => Some(l.min(p)),
        (l, p) => l.or(p),
    }
}

/// The smallest `memory.max` of the cgroup v2 group that `proc_cgroup` (the text of
/// `/proc/self/cgroup`) names and of its ancestors that the process can see. The group's
/// directory is found through the cgroup2 mount of `mountinfo` (`/proc/self/mountinfo`)
/// whose root holds it, since a container can mount a subtree of the hierarchy, whose
/// root is then the mount's root and not the hierarchy's. Without a mountinfo the
/// hierarchy is taken to be mounted whole at `/sys/fs/cgroup`. `read` reads a file.
fn cgroup_memory_limit(
    proc_cgroup: &str,
    mountinfo: Option<&str>,
    read: impl Fn(&std::path::Path) -> Option<String>,
) -> Option<u64> {
    let cgroup = proc_cgroup.lines().find_map(|l| l.strip_prefix("0::"))?;
    let cgroup = cgroup.trim().trim_end_matches('/');
    // every matching mount's directory and the group's path below that mount's root
    let mounts: Vec<(String, String)> = match mountinfo {
        None => vec![("/sys/fs/cgroup".to_string(), cgroup.to_string())],
        Some(info) => info
            .lines()
            .filter_map(cgroup2_mount)
            .filter_map(|(root, mountpoint)| {
                let root = root.trim_end_matches('/');
                let below = cgroup.strip_prefix(root)?;
                (below.is_empty() || below.starts_with('/'))
                    .then(|| (mountpoint, below.to_string()))
            })
            .collect(),
    };
    let mut limit = None;
    // take the strictest limit across every matching mount and its ancestors up to the mount root
    for (mountpoint, mut path) in mounts {
        loop {
            let file = std::path::PathBuf::from(format!("{mountpoint}{path}/memory.max"));
            if let Some(v) = read(&file)
                && let Ok(n) = v.trim().parse::<u64>()
            {
                limit = Some(limit.map_or(n, |l: u64| l.min(n)));
            }
            match path.rfind('/') {
                Some(i) => path.truncate(i),
                None => break,
            }
        }
    }
    limit
}

/// The root and mount point of a cgroup2 line of `/proc/self/mountinfo`, unescaped.
fn cgroup2_mount(line: &str) -> Option<(String, String)> {
    let (head, tail) = line.split_once(" - ")?;
    if tail.split_whitespace().next()? != "cgroup2" {
        return None;
    }
    let mut fields = head.split_whitespace().skip(3);
    let root = unescape_mountinfo(fields.next()?);
    let mountpoint = unescape_mountinfo(fields.next()?);
    Some((root, mountpoint.trim_end_matches('/').to_string()))
}

/// A mountinfo field with its octal escapes (`\040` for a space) decoded.
fn unescape_mountinfo(field: &str) -> String {
    let b = field.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let octal = b
            .get(i + 1..i + 4)
            .filter(|d| d.iter().all(|c| (b'0'..=b'7').contains(c)) && d[0] <= b'3');
        if b[i] == b'\\'
            && let Some(d) = octal
        {
            out.push((d[0] - b'0') * 64 + (d[1] - b'0') * 8 + (d[2] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The pool's capacity in bytes, or `None` for no pool. `flag` is
/// `--total-query-memory-mb` (0 turns the pool off), `profile` the memory profile and
/// `caches` the configured caches, which the default leaves out.
pub fn pool_capacity(
    flag: Option<u64>,
    profile: Profile,
    caches: &CacheSizes,
    derived_tables: u64,
) -> Option<u64> {
    if let Some(mb) = flag.or(profile.total_query_memory_mb()) {
        return (mb > 0).then_some(mb << 20);
    }
    let Some(avail) = available_memory() else {
        tracing::warn!(
            target: "sparkles::server_memory",
            "the memory available to the process is unknown, so the query memory pool is off; set --total-query-memory-mb"
        );
        return None;
    };
    let capacity = pool_capacity_for_memory(avail, caches, derived_tables);
    let caches = configured_cache_bytes(caches, derived_tables);
    let half = avail.saturating_sub(caches) / 2;
    if half < MIN_POOL {
        tracing::warn!(
            target: "sparkles::server_memory",
            "the query memory pool defaults to {} MiB, because the host has {} MiB for the process and the caches take {} MiB",
            MIN_POOL >> 20,
            avail >> 20,
            caches >> 20
        );
    }
    Some(capacity)
}

fn configured_cache_bytes(caches: &CacheSizes, derived_tables: u64) -> u64 {
    [
        caches.blocks,
        caches.results,
        caches.service,
        caches.history,
        derived_tables,
    ]
    .into_iter()
    .fold(0u64, u64::saturating_add)
}

fn pool_capacity_for_memory(available: u64, caches: &CacheSizes, derived_tables: u64) -> u64 {
    (available.saturating_sub(configured_cache_bytes(caches, derived_tables)) / 2).max(MIN_POOL)
}

// ----------------------------------------------------------------- admission ------

/// Upper bounds in seconds of the admission wait histogram.
pub const WAIT_BOUNDS: [f64; 9] = [0.001, 0.005, 0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0];

/// The server's admission settings and counters.
pub struct Admission {
    transfers: transfer::Transfers,
    pub profile: Profile,
    /// how long a request waits for memory before `503`
    pub wait: Duration,
    buckets: [AtomicU64; WAIT_BOUNDS.len() + 1],
    sum_micros: AtomicU64,
}

impl Default for Admission {
    fn default() -> Self {
        Admission {
            transfers: Default::default(),
            profile: Profile::Default,
            wait: Duration::from_secs(2),
            buckets: Default::default(),
            sum_micros: AtomicU64::new(0),
        }
    }
}

impl Admission {
    fn observe(&self, waited: Duration) {
        let s = waited.as_secs_f64();
        let i = WAIT_BOUNDS
            .iter()
            .position(|b| s <= *b)
            .unwrap_or(WAIT_BOUNDS.len());
        self.buckets[i].fetch_add(1, Ordering::Relaxed);
        self.sum_micros
            .fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
    }

    /// Cumulative counts per bound and the sum in seconds.
    fn snapshot(&self) -> (Vec<u64>, f64) {
        let mut acc = 0;
        let counts = self
            .buckets
            .iter()
            .map(|b| {
                acc += b.load(Ordering::Relaxed);
                acc
            })
            .collect();
        (counts, self.sum_micros.load(Ordering::Relaxed) as f64 / 1e6)
    }
}

tokio::task_local! {
    /// The grant of the request whose handler runs in this task.
    static GRANT: Arc<PoolGrant>;
}

/// The grant the current request was admitted with, for the queries it runs.
pub fn current_grant() -> Option<Arc<PoolGrant>> {
    GRANT.try_with(Arc::clone).ok()
}

/// Admission to the query memory pool (inside the rate limiter, so the per-class
/// concurrency caps answer first). Query and update requests wait here, in arrival
/// order, for an initial grant. They answer `503` with `Retry-After` when the wait
/// passes `--query-admission-wait`. Other requests run without a grant.
///
/// A request with a body is admitted once its body is read, up to the body limit of its
/// class, so that a slow client holds no pool memory while it sends
/// (X08-P1-admit-after-body). Uploads and Graph Store writes stream bodies of any size
/// and start with an empty query grant. Bulk builds reserve their own working set.
pub async fn admit(State(st): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    transfer::run(st, req, next).await
}

async fn admit_inner(
    st: Arc<AppState>,
    req: Request,
    next: Next,
    queue: transfer::Meter,
) -> Response {
    let route = req.extensions().get::<MatchedPath>().map(|m| m.as_str());
    let class = crate::ratelimit::classify_request(route, &req);
    let limit = match class {
        Some(Class::Query) => st.limits.max_query_body_bytes,
        Some(Class::Update) => st.limits.max_update_body_bytes,
        _ => return next.run(req).await,
    };
    if data_write(route, req.method(), req.uri(), req.headers()) {
        return match st.catalog.pool() {
            Some(pool) => {
                GRANT
                    .scope(Arc::new(pool.empty_grant()), next.run(req))
                    .await
            }
            None => next.run(req).await,
        };
    }
    let req = if has_body(&req) && st.catalog.pool().is_some() {
        read_ahead(req, limit.unwrap_or(BODY_AHEAD).min(BODY_AHEAD), queue).await
    } else {
        req
    };
    granted(&st, req, next).await
}

/// The most of a request body read before admission. A larger body is admitted after
/// this much and streams the rest to its handler, which applies its own limit.
const BODY_AHEAD: u64 = 256 << 20;

/// Whether a request is an upload or a Graph Store write, whose body streams to the
/// store and may be of any size: `/{ds}/upload`, a patch, a write to `/{ds}/data` or a
/// graph, and a request to `/{ds}` that is not a SPARQL query, update or form.
fn data_write(
    route: Option<&str>,
    method: &axum::http::Method,
    uri: &axum::http::Uri,
    headers: &axum::http::HeaderMap,
) -> bool {
    use axum::http::{Method, header};
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return false;
    }
    match route {
        Some(
            "/{ds}/upload"
            | "/{ds}/patch"
            | "/{ds}/data"
            | "/{ds}/{*graph}"
            | "/$/sources/{ds}/load"
            | "/$/sources/{ds}/manifests/{commit}/reload"
            | "/$/resources/{id}/versions/{version}/bundle/{ds}",
        ) => true,
        Some("/{ds}") => {
            let has = |k: &str| {
                form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).any(|(a, _)| a == k)
            };
            let ct = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let form = *method == Method::POST && ct == "application/x-www-form-urlencoded";
            let query = has("query") || ct == "application/sparql-query";
            let update = has("update") || ct == "application/sparql-update";
            !(form || query || update)
        }
        _ => false,
    }
}

/// Whether a request may carry a body: it declares a length above zero or a chunked one.
fn has_body(req: &Request) -> bool {
    use http_body::Body as _;
    let hint = req.body().size_hint();
    hint.upper() != Some(0)
}

/// Read up to `limit` bytes of the request's body, and give it back with the bytes read
/// in front of the rest. A body that ends within `limit` is handed on whole. A read error
/// is handed on after the bytes before it, so the handler answers it as before.
async fn read_ahead(req: Request, limit: u64, queue: transfer::Meter) -> Request {
    use http_body::Body as _;
    use http_body_util::BodyExt;
    let (parts, mut body) = req.into_parts();
    // a declared length above the limit is refused by the handler without reading
    if body.size_hint().lower() > limit {
        return Request::from_parts(parts, body);
    }
    let mut credit = queue.reserve(0).expect("zero bytes");
    let mut buf: Vec<u8> = Vec::new();
    let mut error = None;
    let mut overflow = None;
    loop {
        match body.frame().await {
            None => {
                return Request::from_parts(
                    parts,
                    axum::body::Body::from(credit.attach(buf.into())),
                );
            }
            Some(Ok(frame)) => {
                // trailers carry nothing a handler reads
                if let Ok(data) = frame.into_data() {
                    // Read-ahead is optional. Hand the unconsumed frame
                    // straight back to the handler when the queue is full.
                    if data.len() as u64 > limit.saturating_sub(buf.len() as u64)
                        || credit.grow(data.len()).is_err()
                    {
                        overflow = Some(data);
                        break;
                    }
                    buf.extend_from_slice(&data);
                }
                if buf.len() as u64 >= limit {
                    break;
                }
            }
            Some(Err(e)) => {
                error = Some(e);
                break;
            }
        }
    }
    let body = AheadBody {
        overflow,
        ahead: Some(credit.attach(buf.into())).filter(|b| !b.is_empty()),
        rest: if error.is_some() { None } else { Some(body) },
        error,
    };
    Request::from_parts(parts, axum::body::Body::new(body))
}

/// A request body whose first bytes were read before admission: those bytes, then the
/// read error that stopped the read or the rest of the body.
struct AheadBody {
    overflow: Option<axum::body::Bytes>,
    ahead: Option<axum::body::Bytes>,
    error: Option<axum::Error>,
    rest: Option<axum::body::Body>,
}

impl http_body::Body for AheadBody {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        use std::task::Poll;
        if let Some(b) = self.ahead.take().or_else(|| self.overflow.take()) {
            return Poll::Ready(Some(Ok(http_body::Frame::data(b))));
        }
        if let Some(e) = self.error.take() {
            return Poll::Ready(Some(Err(e)));
        }
        match self.rest.as_mut() {
            Some(rest) => std::pin::Pin::new(rest).poll_frame(cx),
            None => Poll::Ready(None),
        }
    }

    fn is_end_stream(&self) -> bool {
        self.ahead.is_none()
            && self.overflow.is_none()
            && self.error.is_none()
            && self.rest.as_ref().is_none_or(|r| r.is_end_stream())
    }

    fn size_hint(&self) -> http_body::SizeHint {
        let ahead = self
            .ahead
            .as_ref()
            .map_or(0, |b| b.len() as u64)
            .saturating_add(self.overflow.as_ref().map_or(0, |b| b.len() as u64));
        let rest = self
            .rest
            .as_ref()
            .map_or_else(|| http_body::SizeHint::with_exact(0), |r| r.size_hint());
        let mut hint = http_body::SizeHint::new();
        hint.set_lower(rest.lower().saturating_add(ahead));
        if let Some(u) = rest.upper() {
            hint.set_upper(u.saturating_add(ahead));
        }
        hint
    }
}

/// The initial grant a request asks the pool for: a request whose own budget is below
/// the usual initial grant takes only that much.
pub fn initial_grant(st: &AppState, pool: &sparkles::sparql::pool::QueryPool) -> u64 {
    INITIAL_GRANT
        .min(st.limits.query_memory_bytes.unwrap_or(u64::MAX))
        .min(pool.capacity())
}

/// Run `next` with an initial grant of the query memory pool, waiting in arrival order
/// up to `--query-admission-wait`, as [`admit`] does for the requests it classifies.
/// The algorithm route selects its class from its body, so it calls this itself.
pub async fn granted(st: &AppState, req: Request, next: Next) -> Response {
    match acquire(st).await {
        Ok(Some(grant)) => GRANT.scope(Arc::new(grant), next.run(req)).await,
        Ok(None) => next.run(req).await,
        Err(rejected) => rejected.into_response(),
    }
}

/// An initial grant of the query memory pool, waiting in arrival order up to
/// `--query-admission-wait`. `None` without a pool, and the `503` error with
/// `Retry-After` when the wait passes. MCP calls, which name their class in their body,
/// take their grant here and hand it to their tool through the request.
pub async fn acquire(st: &AppState) -> Result<Option<PoolGrant>, crate::http::ApiError> {
    acquire_engine(st, None)
        .await
        .map_err(crate::http::ApiError::from)
}

/// Admission for a transport-neutral call. Preserve the original typed refusal
/// instead of serializing an HTTP error and reconstructing it later.
#[cfg(any(feature = "mcp", test))]
pub async fn acquire_for_call(
    st: &AppState,
    control: &sparkles::task::Control,
) -> sparkles::Result<Option<PoolGrant>> {
    acquire_engine(st, Some(control)).await
}

async fn acquire_engine(
    st: &AppState,
    control: Option<&sparkles::task::Control>,
) -> sparkles::Result<Option<PoolGrant>> {
    let check = || control.map_or(Ok(()), sparkles::task::Control::check);
    check()?;
    let Some(pool) = st.catalog.pool() else {
        return Ok(None);
    };
    let want = initial_grant(st, pool);
    let started = Instant::now();
    let grant = match pool.try_grant(want) {
        Some(g) => g,
        None => {
            let notify = Arc::new(tokio::sync::Notify::new());
            let n = notify.clone();
            let mut ticket = pool.enter(want, Some(Arc::new(move || n.notify_one())));
            let end = tokio::time::Instant::now() + st.admission.wait;
            loop {
                check()?;
                if let Some(g) = ticket.poll() {
                    break g;
                }
                tokio::select! {
                    _ = notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(10)), if control.is_some() => {
                        check()?;
                    }
                    _ = tokio::time::sleep_until(end) => {
                        check()?;
                        // one last look, since the wake-up may have raced the timer
                        if let Some(g) = ticket.poll() {
                            break g;
                        }
                        pool.note_rejected();
                        return Err(pool.exhausted(want));
                    }
                }
            }
        }
    };
    check()?;
    st.admission.observe(started.elapsed());
    Ok(Some(grant))
}

// ------------------------------------------------------------------- reports ------

/// `GET /$/server/memory`: the pool, the caches and their bytes per dataset.
pub fn report(st: &AppState) -> J {
    let pool = match st.catalog.pool() {
        Some(p) => {
            let s = p.stats();
            json!({
                "enabled": true,
                "capacityBytes": s.capacity,
                "grantedBytes": s.granted,
                "waiting": s.waiting,
                "admitted": s.admitted,
                "rejected": s.rejected,
                "admissionWaitSeconds": st.admission.wait.as_secs_f64(),
            })
        }
        None => json!({ "enabled": false }),
    };
    let mut caches = json!({});
    let mut datasets = Vec::new();
    if let Some(c) = st.catalog.caches() {
        let blocks = c.blocks().usage();
        let results = c.results().usage();
        let service = c.results().service().usage();
        caches = json!({
            "shared": true,
            "block": {
                "capacityBytes": c.blocks().capacity(),
                "bytes": c.blocks().bytes(),
                "entries": c.blocks().entries(),
            },
            "result": {
                "capacityBytes": c.results().capacity(),
                "bytes": c.results().bytes(),
                "entries": c.results().entries(),
            },
            "service": {
                "capacityBytes": c.results().service().capacity(),
                "bytes": c.results().service().bytes(),
                "entries": c.results().service().entries(),
            },
            "history": {
                "capacityBytes": c.history().capacity(),
                "bytes": c.history().used(),
            },
        });
        for (name, d) in st.datasets().iter() {
            let (b, r, s) = (
                blocks
                    .get(&d.store.cache().namespace())
                    .copied()
                    .unwrap_or_default(),
                results
                    .get(&d.store.result_cache().namespace())
                    .copied()
                    .unwrap_or_default(),
                service
                    .get(&d.store.result_cache().namespace())
                    .copied()
                    .unwrap_or_default(),
            );
            datasets.push(json!({
                "name": name,
                "blockBytes": b.bytes,
                "blockEntries": b.entries,
                "resultBytes": r.bytes,
                "resultEntries": r.entries,
                "serviceBytes": s.bytes,
                "serviceEntries": s.entries,
            }));
        }
    }
    if let Some(derived) = derived_table_cache_stats() {
        caches["derivedTable"] = derived;
    }
    let spill = match &st.spill {
        Some(s) => json!({
            "enabled": true,
            "capacityBytes": s.capacity(),
            "queryBytes": st.limits.query_spill_bytes,
            "reservedBytes": s.reserved_bytes(),
            "writtenBytes": s.written_bytes(),
            "spilledQueries": s.spilled_queries(),
        }),
        None => json!({ "enabled": false }),
    };
    json!({
        "http": st.admission.transfers.report(),
        "profile": st.admission.profile.name(),
        "queryMemoryBytes": st.limits.query_memory_bytes,
        "pool": pool,
        "spill": spill,
        "caches": caches,
        "datasets": datasets,
    })
}

/// The spill directory's series for `/$/metrics`.
fn render_spill(st: &AppState, o: &mut String) {
    let Some(s) = &st.spill else {
        return;
    };
    let mut family = |name: &str, kind: &str, help: &str, value: u64| {
        let _ = writeln!(o, "# HELP {name} {help}");
        let _ = writeln!(o, "# TYPE {name} {kind}");
        let _ = writeln!(o, "{name} {value}");
    };
    family(
        "sparkles_spill_capacity_bytes",
        "gauge",
        "Bytes of disk all queries' spill files may reserve together.",
        s.capacity(),
    );
    family(
        "sparkles_spill_reserved_bytes",
        "gauge",
        "Bytes of disk running queries have reserved for spill files.",
        s.reserved_bytes(),
    );
    family(
        "sparkles_spill_written_bytes_total",
        "counter",
        "Bytes written to spill files.",
        s.written_bytes(),
    );
    family(
        "sparkles_spill_queries_total",
        "counter",
        "Queries that wrote a spill file.",
        s.spilled_queries(),
    );
}

/// The pool's series for `/$/metrics`.
pub fn render_prometheus(st: &AppState, o: &mut String) {
    render_spill(st, o);
    let Some(p) = st.catalog.pool() else {
        return;
    };
    let s = p.stats();
    let mut family = |name: &str, kind: &str, help: &str, value: String| {
        let _ = writeln!(o, "# HELP {name} {help}");
        let _ = writeln!(o, "# TYPE {name} {kind}");
        let _ = writeln!(o, "{name} {value}");
    };
    family(
        "sparkles_query_pool_capacity_bytes",
        "gauge",
        "Bytes of estimated query memory the server may grant in total.",
        s.capacity.to_string(),
    );
    family(
        "sparkles_query_pool_granted_bytes",
        "gauge",
        "Bytes of the query memory pool granted to running queries.",
        s.granted.to_string(),
    );
    family(
        "sparkles_query_admission_waiting",
        "gauge",
        "Requests waiting for memory to run a query.",
        s.waiting.to_string(),
    );
    family(
        "sparkles_query_admission_rejected_total",
        "counter",
        "Requests refused with 503 because the query memory pool stayed full.",
        s.rejected.to_string(),
    );
    let (counts, sum) = st.admission.snapshot();
    let _ = writeln!(
        o,
        "# HELP sparkles_query_admission_wait_seconds Time requests waited for query memory before they ran."
    );
    let _ = writeln!(o, "# TYPE sparkles_query_admission_wait_seconds histogram");
    for (b, c) in WAIT_BOUNDS.iter().zip(&counts) {
        let _ = writeln!(
            o,
            "sparkles_query_admission_wait_seconds_bucket{{le=\"{b}\"}} {c}"
        );
    }
    let total = counts.last().copied().unwrap_or(0);
    let _ = writeln!(
        o,
        "sparkles_query_admission_wait_seconds_bucket{{le=\"+Inf\"}} {total}"
    );
    let _ = writeln!(o, "sparkles_query_admission_wait_seconds_sum {sum}");
    let _ = writeln!(o, "sparkles_query_admission_wait_seconds_count {total}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_caches_shrink_on_small_hosts_only() {
        let flags = CacheFlags::default();
        // plenty of memory, or none known: the built-in sizes
        assert_eq!(
            cache_sizes_for(&flags, Some(64 << 30)),
            CacheSizes::default()
        );
        assert_eq!(cache_sizes_for(&flags, None), CacheSizes::default());
        // a 4 GiB container: a quarter of it for the caches, in proportion
        let c = cache_sizes_for(&flags, Some(4 << 30));
        let total = c.blocks + c.results + c.service + c.history;
        assert!(total <= 1 << 30, "{c:?}");
        // 1,024 MiB of 2,112 MiB with the derived table cache, of 1,856 MiB without
        let blocks = if cfg!(feature = "reasoning") {
            496
        } else {
            564
        };
        assert_eq!(c.blocks, blocks << 20, "{c:?}");
        assert!(c.blocks < CacheSizes::default().blocks && c.blocks > CacheSizes::small().blocks);
        // a tiny one: never below the small profile
        assert_eq!(
            cache_sizes_for(&flags, Some(256 << 20)),
            CacheSizes::small()
        );
        // a flag wins over the scaling, and the small profile is fixed
        let flagged = CacheFlags {
            cache_mb: Some(2048),
            ..CacheFlags::default()
        };
        assert_eq!(cache_sizes_for(&flagged, Some(1 << 30)).blocks, 2048 << 20);
        let small = CacheFlags {
            memory_profile: Profile::Small,
            ..CacheFlags::default()
        };
        assert_eq!(cache_sizes_for(&small, Some(64 << 30)), CacheSizes::small());
    }

    /// An 8 GiB container fits the four store caches in its quarter. The derived table
    /// cache, which only a build with reasoning has, tips them over.
    #[test]
    fn the_derived_table_cache_counts_only_where_it_is_built() {
        let c = cache_sizes_for(&CacheFlags::default(), Some(8 << 30));
        if cfg!(feature = "reasoning") {
            assert!(c.blocks < CacheSizes::default().blocks, "{c:?}");
        } else {
            assert_eq!(c, CacheSizes::default());
        }
    }

    /// The cgroup's `memory.max` files are found below the cgroup2 mount whose root
    /// holds the group, for the whole hierarchy mounted and for a subtree of it.
    #[test]
    fn cgroup_limit_follows_the_mount_root() {
        let dir = tempfile::tempdir().unwrap();
        let at = |rel: &str, v: &str| {
            let d = dir.path().join(rel);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("memory.max"), v).unwrap();
        };
        let read = |p: &std::path::Path| std::fs::read_to_string(p).ok();
        let mnt = dir.path().to_str().unwrap();
        let line = |root: &str| {
            format!(
                "30 25 0:26 {root} {mnt} rw,nosuid,nodev,noexec,relatime shared:4 - cgroup2 cgroup2 rw\n\
                 31 25 0:27 / /proc rw - proc proc rw\n"
            )
        };
        // the whole hierarchy: the group's path below the mount, and its ancestors
        at("", "max");
        at("kubepods", "9000");
        at("kubepods/pod", "max");
        at("kubepods/pod/c", "7000");
        let cgroup = "0::/kubepods/pod/c\n";
        assert_eq!(
            cgroup_memory_limit(cgroup, Some(&line("/")), read),
            Some(7000)
        );
        let none = "0::/kubepods/pod\n";
        assert_eq!(
            cgroup_memory_limit(none, Some(&line("/")), read),
            Some(9000)
        );

        // a subtree: the mount's root is the pod's group, so the container's group is
        // the mount's `c`, and nothing above the pod is visible
        let sub = tempfile::tempdir().unwrap();
        let mnt = sub.path().to_str().unwrap();
        std::fs::write(sub.path().join("memory.max"), "max").unwrap();
        std::fs::create_dir(sub.path().join("c")).unwrap();
        std::fs::write(sub.path().join("c/memory.max"), "3000\n").unwrap();
        let info = format!("30 25 0:26 /kubepods/pod {mnt} rw - cgroup2 cgroup2 rw\n");
        assert_eq!(cgroup_memory_limit(cgroup, Some(&info), read), Some(3000));
        // the whole path appended to the mount point, as before, finds nothing there
        assert_eq!(read(&sub.path().join("kubepods/pod/c/memory.max")), None);
        // a group outside every cgroup2 mount has no visible limit
        assert_eq!(cgroup_memory_limit("0::/other\n", Some(&info), read), None);
        // escapes in mount points
        assert_eq!(unescape_mountinfo("/a\\040b"), "/a b");
    }

    #[cfg(feature = "reasoning")]
    #[test]
    fn derived_table_cache_follows_the_profile() {
        let flags = CacheFlags::default();
        assert_eq!(
            derived_table_cache_bytes_for(&flags, Some(64 << 30)),
            256 << 20
        );
        assert_eq!(
            derived_table_cache_bytes_for(&flags, Some(256 << 20)),
            64 << 20
        );
        let small = CacheFlags {
            memory_profile: Profile::Small,
            ..CacheFlags::default()
        };
        assert_eq!(
            derived_table_cache_bytes_for(&small, Some(64 << 30)),
            64 << 20
        );
        let flagged = CacheFlags {
            memory_profile: Profile::Small,
            derived_table_cache_mb: Some(0),
            ..CacheFlags::default()
        };
        assert_eq!(derived_table_cache_bytes_for(&flagged, None), 0);
    }

    fn pooled_call_fixture() -> AppState {
        let options = sparkles::store::StoreOptions::default();
        let mut state = AppState::standalone(options.clone(), Duration::from_secs(30));
        let mut catalog = sparkles::catalog::CatalogOptions::from(options);
        catalog.memory.pool_bytes = Some(2 << 20);
        state.catalog = sparkles::Catalog::memory(catalog);
        state.limits.query_memory_bytes = Some(2 << 20);
        state
    }

    #[tokio::test]
    async fn real_queued_call_cancellation_retires_its_ticket_without_an_admitted_grant() {
        use std::sync::atomic::AtomicBool;
        let state = pooled_call_fixture();
        let pool = state.catalog.pool().unwrap().clone();
        let held = pool.try_grant(2 << 20).unwrap();
        let flag = Arc::new(AtomicBool::new(false));
        let control = sparkles::task::Control::with_cancel(flag.clone());
        let mut waiting = Box::pin(acquire_for_call(&state, &control));
        assert!(futures_util::FutureExt::now_or_never(waiting.as_mut()).is_none());
        assert_eq!(pool.stats().waiting, 1);
        flag.store(true, Ordering::SeqCst);
        let result = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .unwrap();
        assert!(matches!(result, Err(sparkles::Error::Cancelled)));
        assert_eq!(pool.stats().waiting, 0);
        assert_eq!(pool.granted(), 2 << 20);
        drop(held);
        assert_eq!(pool.granted(), 0);
    }

    #[tokio::test]
    async fn real_queued_call_absolute_deadline_precedes_server_admission_timeout() {
        let mut state = pooled_call_fixture();
        state.admission.wait = Duration::from_secs(10);
        let pool = state.catalog.pool().unwrap().clone();
        let held = pool.try_grant(2 << 20).unwrap();
        let mut control = sparkles::task::Control::none();
        control.deadline = Some(Instant::now() + Duration::from_millis(500));
        let mut waiting = Box::pin(acquire_for_call(&state, &control));
        assert!(futures_util::FutureExt::now_or_never(waiting.as_mut()).is_none());
        assert_eq!(pool.stats().waiting, 1);
        let result = tokio::time::timeout(Duration::from_secs(3), waiting)
            .await
            .unwrap();
        assert!(matches!(result, Err(sparkles::Error::Timeout)));
        assert_eq!(pool.stats().waiting, 0);
        assert_eq!(pool.granted(), 2 << 20);
        drop(held);
        assert_eq!(pool.granted(), 0);
    }

    #[tokio::test]
    async fn call_admission_retains_the_original_typed_server_memory_refusal() {
        let mut state = pooled_call_fixture();
        state.admission.wait = Duration::ZERO;
        let pool = state.catalog.pool().unwrap().clone();
        let held = pool.try_grant(2 << 20).unwrap();
        let result = acquire_for_call(&state, &sparkles::task::Control::none()).await;
        assert!(
            matches!(result, Err(sparkles::Error::BudgetExceeded(ref budget))
            if budget.kind == sparkles::BudgetKind::ServerMemory && budget.limit == 2 << 20)
        );
        assert_eq!(pool.stats().waiting, 0);
        drop(held);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn the_pool_size_comes_from_the_flag_then_the_profile_then_the_host() {
        let c = CacheSizes::default();
        assert_eq!(
            pool_capacity(Some(64), Profile::Default, &c, 0),
            Some(64 << 20)
        );
        assert_eq!(pool_capacity(Some(0), Profile::Small, &c, u64::MAX), None);
        assert_eq!(
            pool_capacity(None, Profile::Small, &c, u64::MAX),
            Some(2048 << 20)
        );
        assert_eq!(
            pool_capacity(Some(64), Profile::Default, &c, u64::MAX),
            Some(64 << 20)
        );
        if let Some(avail) = available_memory() {
            let got = pool_capacity(None, Profile::Default, &c, 0).unwrap();
            assert!(got >= MIN_POOL && got <= avail.max(MIN_POOL), "{got}");
        }
    }

    #[test]
    fn host_pool_reserves_the_derived_cache_without_overflow_or_underflow() {
        let c = CacheSizes {
            blocks: 0,
            results: 0,
            service: 0,
            history: 0,
        };
        assert_eq!(pool_capacity_for_memory(2 << 30, &c, 512 << 20), 768 << 20);
        assert_eq!(pool_capacity_for_memory(2 << 30, &c, 0), 1 << 30);
        assert_eq!(pool_capacity_for_memory(64 << 20, &c, 128 << 20), MIN_POOL);
        assert_eq!(
            pool_capacity_for_memory(u64::MAX, &CacheSizes::default(), u64::MAX),
            MIN_POOL
        );
    }
}
