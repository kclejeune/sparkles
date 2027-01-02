//! What upstream serves now: conditional checks, files whose digest is not known yet and
//! pinned files that only fill the store (spec C30, phase 3B).
use super::transfer::{self, Stop};
use super::*;
use crate::http::ApiError;
use crate::server_memory::transfer::Charged;
use sparkles::outbound::Download;
use std::cell::Cell;

/// The longest validator that is kept.
const MAX_VALIDATOR: usize = 1 << 10;
/// The time one conditional request may take.
pub(super) const CHECK_TIME: Duration = Duration::from_secs(60);

/// What names a representation. These are hints: only a digest decides.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(in crate::resources) struct Validators {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_size: Option<u64>,
}

impl Validators {
    pub(super) fn of(
        etag: Option<&str>,
        last_modified: Option<&str>,
        byte_size: Option<u64>,
    ) -> Self {
        let kept = |v: Option<&str>| {
            v.filter(|v| {
                (1..=MAX_VALIDATOR).contains(&v.len()) && v.bytes().all(|b| (32..127).contains(&b))
            })
            .map(str::to_owned)
        };
        Self {
            etag: kept(etag),
            last_modified: kept(last_modified),
            byte_size,
        }
    }

    /// Whether both name one representation. Without an entity tag or a time nothing does.
    fn same(&self, other: &Self) -> bool {
        (self.etag.is_some() || self.last_modified.is_some()) && self == other
    }
}

/// A failed upstream request, with the pause that the origin asked for.
pub(in crate::resources) struct Failed {
    pub error: ApiError,
    pub retry_after: Option<Duration>,
}

impl<E: Into<ApiError>> From<E> for Failed {
    fn from(e: E) -> Self {
        Self {
            error: e.into(),
            retry_after: None,
        }
    }
}

pub(in crate::resources) enum Seen {
    Unchanged,
    Changed(Validators),
}

/// A file that was read without a known digest and is now in the store.
pub(in crate::resources) struct Found {
    pub sha256: String,
    pub byte_size: u64,
    /// The URL and the redirects that led to the file.
    pub hops: Vec<String>,
}

/// The place whose requests are kept apart: a host, a bucket or the local files.
pub(in crate::resources) fn host(url: &str) -> String {
    let parsed = url::Url::parse(url).ok();
    parsed.map_or_else(String::new, |u| {
        let kind = if u.scheme() == "s3" { "s3:" } else { "" };
        format!("{kind}{}", u.host_str().unwrap_or("file"))
    })
}

pub(super) fn data_dir(st: &AppState) -> ApiResult<&Path> {
    if st.data_dir.as_os_str().is_empty() {
        return Err(super::super::invalid("source checks need a data directory").into());
    }
    Ok(&st.data_dir)
}

pub(super) fn runtime() -> ApiResult<tokio::runtime::Handle> {
    tokio::runtime::Handle::try_current()
        .map_err(|_| unreadable("the source download runtime is unavailable"))
}

pub(super) fn until(opts: &WriteOptions, time: Duration) -> ApiResult<(Instant, WriteOptions)> {
    let deadline = Instant::now()
        .checked_add(time)
        .ok_or(sparkles::Error::Timeout)?;
    let deadline = opts.deadline.map_or(deadline, |d| d.min(deadline));
    let opts = WriteOptions {
        deadline: Some(deadline),
        ..opts.clone()
    };
    opts.check()?;
    Ok((deadline, opts))
}

/// The answer of a check, before its body is read.
fn answered(response: &Download, known: Option<&Validators>) -> Result<Seen, Failed> {
    if let Some(Stop::Retry(error, retry_after)) = transfer::transient(response) {
        return Err(Failed { error, retry_after });
    }
    match response.status() {
        StatusCode::NOT_MODIFIED if known.is_some() => Ok(Seen::Unchanged),
        StatusCode::OK => {
            transfer::check_encoding(response.encoded())?;
            let now = Validators::of(
                response.header("etag"),
                response.header("last-modified"),
                response
                    .header("content-length")
                    .and_then(|n| n.parse().ok()),
            );
            // an origin can ignore the condition
            Ok(if known.is_some_and(|k| k.same(&now)) {
                Seen::Unchanged
            } else {
                Seen::Changed(now)
            })
        }
        status => Err(transfer::status_error(status).into()),
    }
}

/// Ask whether `url` still serves what `known` names, without reading the file.
pub(in crate::resources) fn probe(
    st: &AppState,
    url: &str,
    limited: bool,
    known: Option<&Validators>,
    opts: &WriteOptions,
) -> Result<Seen, Failed> {
    let policy = transfer_policy(st);
    let (location, token, _) = opened(st, data_dir(st)?, &policy, url, limited)?;
    if matches!(location, Location::Http) {
        online(st)?;
    }
    let (deadline, opts) = until(opts, CHECK_TIME.min(st.outbound.timeout))?;
    let scoped = |e: Failed| Failed {
        error: scoped_failure(url, e.error),
        ..e
    };
    match location {
        Location::Http => {
            let client = policy
                .source_client(url, deadline, token.as_deref())
                .map_err(download_error)?;
            let (etag, modified) = known.map_or((None, None), |k| {
                (k.etag.as_deref(), k.last_modified.as_deref())
            });
            let response = runtime()?
                .block_on(until_cancelled(client.check(etag, modified), &opts))?
                .map_err(download_error)?;
            answered(&response, known)
        }
        #[cfg(unix)]
        Location::File(path) => {
            let read = || -> Result<Validators, Failed> {
                let meta = location::open_local(&path)?
                    .metadata()
                    .map_err(fetch_error)?;
                let changed = meta.modified().map_err(fetch_error)?;
                let changed = chrono::DateTime::<chrono::Utc>::from(changed).to_rfc3339();
                Ok(Validators::of(None, Some(&changed), Some(meta.len())))
            };
            let now = read().map_err(scoped)?;
            Ok(changed(known, now))
        }
        #[cfg(not(unix))]
        Location::File(_) => Err(forbidden("local sources require Unix").into()),
        remote => {
            let remote = transfer::Remote::new(remote, &policy, url, None, deadline)
                .map_err(|e| scoped(e.into()))?;
            let now = runtime()?
                .block_on(until_cancelled(remote.validators(), &opts))?
                .map_err(|e| scoped(e.into()))?;
            Ok(changed(known, now))
        }
    }
}

fn changed(known: Option<&Validators>, now: Validators) -> Seen {
    if known.is_some_and(|k| k.same(&now)) {
        Seen::Unchanged
    } else {
        Seen::Changed(now)
    }
}

/// Read a registry document of at most `limit` bytes as text, unless it is unchanged.
pub(in crate::resources) fn read_document(
    st: &AppState,
    url: &str,
    known: Option<&Validators>,
    limit: usize,
    opts: &WriteOptions,
) -> Result<Option<(Validators, Charged<String>)>, Failed> {
    let policy = transfer_policy(st);
    let (location, token, _) = opened(st, data_dir(st)?, &policy, url, false)?;
    if location.scoped() {
        return Err(forbidden("a registry document needs an HTTP or HTTPS URL").into());
    }
    online(st)?;
    let (deadline, opts) = until(opts, CHECK_TIME.min(st.outbound.timeout))?;
    let client = policy
        .source_client(url, deadline, token.as_deref())
        .map_err(download_error)?;
    let (etag, modified) = known.map_or((None, None), |k| {
        (k.etag.as_deref(), k.last_modified.as_deref())
    });
    let room = Room::new(st.admission.decoded_meter(), limit);
    let read = async {
        let mut response = client.check(etag, modified).await.map_err(download_error)?;
        let Seen::Changed(now) = answered(&response, known)? else {
            return Ok(None);
        };
        let text = body_text(&mut response, limit, &room).await??;
        Ok::<_, Failed>(Some((now, text)))
    };
    runtime()?.block_on(until_cancelled(read, &opts))?
}

/// The memory for the registry documents of one request, over all its reads. A document
/// that is dropped gives its credit back to the meter and does not make room for another.
pub(super) struct Room<'a> {
    meter: &'a Meter,
    left: Cell<usize>,
}

impl<'a> Room<'a> {
    /// Room for `bytes`, or for the whole of `meter` when that is less.
    pub(super) fn new(meter: &'a Meter, bytes: usize) -> Self {
        let most = usize::try_from(meter.limit()).unwrap_or(usize::MAX);
        Self {
            meter,
            left: Cell::new(bytes.min(most)),
        }
    }

    fn take(&self, credit: &mut Credit, bytes: usize) -> ApiResult<()> {
        let left = self.left.get().checked_sub(bytes).ok_or_else(|| {
            err_code(
                StatusCode::BAD_GATEWAY,
                "registry-answer-too-large",
                "the registry's answers take more memory together than one request may use; ask for fewer entries with a smaller limit",
            )
        })?;
        credit.grow(bytes).map_err(|_| staging_busy())?;
        self.left.set(left);
        Ok(())
    }
}

/// The body of a registry document as text, of at most `limit` bytes. The outer error is
/// that the server has no memory for it, and the inner one is a fault of this document.
pub(super) async fn body_text(
    response: &mut Download,
    limit: usize,
    room: &Room<'_>,
) -> ApiResult<ApiResult<Charged<String>>> {
    let mut credit = room.meter.reserve(0).map_err(|_| staging_busy())?;
    let mut bytes = Vec::new();
    loop {
        let frame = match response.chunk().await {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(e) => return Ok(Err(download_error(e))),
        };
        let frame = frame.as_ref();
        if frame.len() > limit - bytes.len() {
            return Ok(Err(fetch_error("the registry document is too large")));
        }
        room.take(&mut credit, frame.len())?;
        bytes.extend_from_slice(frame);
    }
    bytes.shrink_to_fit();
    Ok(String::from_utf8(bytes)
        .map(|text| Charged::new(text, credit))
        .map_err(|_| fetch_error("the registry document is not UTF-8")))
}

/// Read the file that `now` names into the store and learn its digest. At most `budget`
/// bytes are received.
///
/// A strong entity tag names the saved prefix, so an interrupted read continues only the
/// same representation. Without one every read starts at the first byte.
#[allow(clippy::too_many_arguments)]
pub(in crate::resources) fn fetch_new(
    st: &AppState,
    url: &str,
    limited: bool,
    now: &Validators,
    budget: u64,
    opts: &WriteOptions,
    progress: &Progress,
) -> Result<Found, Failed> {
    let data = data_dir(st)?;
    let policy = transfer_policy(st);
    let (location, token, grant) = opened(st, data, &policy, url, limited)?;
    let scoped = location.scoped();
    let (deadline, opts) = until(opts, DOWNLOAD_TIME)?;
    let staging = cache::private_dir(data, STAGING).map_err(sparkles::Error::from)?;
    let dir = tempfile::Builder::new()
        .prefix("check-")
        .tempdir_in(&staging)
        .map_err(sparkles::Error::from)?;
    let mut disk = BodyBudget::new(&st.limits);
    disk.disk(dir.path(), 0)?;
    let tag = now.etag.clone().filter(|t| t.starts_with('"') || scoped);
    let mut context = Context {
        opts: &opts,
        meter: st.admission.decoded_meter(),
        dir: dir.path(),
        disk,
        remaining: budget.min(DOWNLOAD_LIMIT),
        limits: &st.limits,
        pinned: None,
        expected: None,
        size: 0,
        digest: Sha256::new(),
        tag: tag.clone(),
        progress: progress.clone(),
    };
    context.check_size(now.byte_size.unwrap_or(0))?;
    let cache = cache::Cache::open(data, dir.path())?;
    let keep = || pins(st, &opts);
    let room = cache::Room {
        limit: st.source_store.source_store_bytes,
        pins: &keep,
    };
    let transfers = &st.resources.transfers;
    let install = |raw: &Path, context: &mut Context<'_>| -> ApiResult<String> {
        let digest = recipe::hex(&context.digest.clone().finalize());
        progress.phase(Phase::Installing);
        cache.install(transfers, &digest, raw, &grant, &room, context)?;
        Ok(digest)
    };
    let guard = |e: ApiError| {
        if scoped { scoped_failure(url, e) } else { e }
    };
    let (sha256, hops) = match location {
        #[cfg(unix)]
        Location::File(path) => {
            let raw = dir.path().join("source");
            location::open_local(&path)
                .and_then(|file| {
                    let mut dest = File::create_new(&raw).map_err(fetch_error)?;
                    context.copy(file, Some(&mut dest))
                })
                .map_err(guard)?;
            (install(&raw, &mut context)?, vec![url.to_owned()])
        }
        #[cfg(not(unix))]
        Location::File(_) => return Err(forbidden("local sources require Unix").into()),
        remote => {
            let name = tag.as_deref().unwrap_or_default();
            let key = recipe::hash(format!("unpinned\n{name}\n{url}").as_bytes());
            let mut partial = partial::Partial::open(
                transfers,
                data,
                &key,
                &grant,
                st.source_store.source_partial_bytes,
                &opts,
            )?;
            if tag.is_none() {
                partial.truncate(0)?;
            }
            let remote = transfer::Remote::new(remote, &policy, url, token.as_deref(), deadline)?;
            let result = runtime()?
                .block_on(until_cancelled(
                    progress.follow(remote.download(&mut partial, &mut context, &key)),
                    &opts,
                ))
                .map_err(Failed::from)
                .and_then(|r| r);
            if let Err(e) = result {
                if tag.is_none() {
                    partial.discard()?;
                }
                return Err(Failed {
                    error: guard(e.error),
                    ..e
                });
            }
            let digest = install(&partial.path, &mut context)?;
            partial.discard()?;
            (digest, remote.hops(url))
        }
    };
    Ok(Found {
        sha256,
        byte_size: context.size,
        hops,
    })
}

/// One file of a fetched version.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Filled {
    url: String,
    sha256: String,
    byte_size: u64,
}

/// Put every distribution of a pinned version into the store, verified and without a load.
pub(in crate::resources) fn fetch(
    st: &AppState,
    p: &Principal,
    pin: &Pin,
    opts: &WriteOptions,
    progress: &Progress,
) -> ApiResult<Vec<Filled>> {
    let view = st.resources.grants.view(p);
    let (plan, restricted) = fetchable(st, &view, pin, opts)?;
    let data = data_dir(st)?;
    let stop = sparkles::task::Cancellation::from_flags([st.resources.stop.clone()]);
    let opts = &WriteOptions {
        cancellation: Some(stop),
        ..opts.clone()
    };
    let staging = cache::private_dir(data, STAGING).map_err(sparkles::Error::from)?;
    let dir = tempfile::Builder::new()
        .prefix("fetch-")
        .tempdir_in(&staging)
        .map_err(sparkles::Error::from)?;
    // a version that does not fit is refused instead of evicting its own files
    let digests = plan.files.iter().map(|f| f.sha256.to_ascii_lowercase());
    let _needed = st.resources.transfers.need(digests.collect());
    let paths = spool(st, &plan, data, dir.path(), &restricted, opts, progress)?;
    plan.files
        .into_iter()
        .zip(paths)
        .map(|(f, path)| {
            Ok(Filled {
                url: f.url,
                sha256: f.sha256,
                byte_size: fs::metadata(path).map_err(sparkles::Error::from)?.len(),
            })
        })
        .collect()
}

/// The files of `pin` that the caller may fetch, once their terms are accepted.
pub(in crate::resources) fn fetchable(
    st: &AppState,
    view: &View,
    pin: &Pin,
    opts: &WriteOptions,
) -> ApiResult<(Plan, BTreeSet<Pin>)> {
    view.changes(&pin.resource)?;
    data_dir(st)?;
    let catalog = read_catalog(st, opts)?;
    let resource = super::super::find(&catalog, &pin.resource)
        .ok_or_else(|| super::super::no_such(&pin.resource))?;
    let version = resource
        .version(&pin.version)
        .ok_or_else(|| super::super::no_such_version(&pin.resource, &pin.version))?;
    let plan = recipe::fetch_plan(pin, &version.input.distributions)?;
    not_retired(&catalog, &plan)?;
    let restricted = check_terms(view, &catalog, &plan, opts)?;
    Ok((plan, restricted))
}
