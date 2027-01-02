//! Up to four requests in flight. Only a contiguous prefix reaches disk, so
//! cancelling the future never leaves holes or detached download workers.
use super::partial::{PART, Partial};
use super::*;
use futures_util::{StreamExt, stream};
use sparkles::outbound::{Download, SourceClient, SourceTarget};
#[cfg(feature = "backup")]
use sparkles_backup::object_store::{self, ObjectStoreExt};
use std::ops::Range;

const PARALLEL: usize = 4;
const ATTEMPTS: u32 = 3;
const BACKOFF: Duration = Duration::from_millis(250);
/// A server that asks for a longer pause ends the load, which keeps the prefix.
const MAX_WAIT: Duration = Duration::from_secs(60);

pub(super) enum Remote {
    Http(Box<SourceClient>),
    #[cfg(feature = "backup")]
    S3 {
        store: Arc<dyn object_store::ObjectStore>,
        key: object_store::path::Path,
    },
}

/// The representation that the ranges of one attempt belong to.
enum Target {
    Http(SourceTarget),
    #[cfg(feature = "backup")]
    S3(Option<String>),
}

/// Why an attempt ended before the last byte.
pub(super) enum Stop {
    /// The origin serves the file but not its ranges.
    Unsupported,
    /// The origin now serves other bytes, so the prefix is worthless.
    Changed,
    /// The URL behind a redirect stopped answering, and the prefix is still good.
    Expired,
    /// A transient failure, with the pause that the origin asked for.
    Retry(crate::http::ApiError, Option<Duration>),
    Failed(crate::http::ApiError),
}

impl From<crate::http::ApiError> for Stop {
    fn from(e: crate::http::ApiError) -> Self {
        Self::Failed(e)
    }
}

impl From<sparkles::Error> for Stop {
    fn from(e: sparkles::Error) -> Self {
        Self::Failed(e.into())
    }
}

struct Chunk {
    bytes: Vec<u8>,
    _credit: Credit,
}

impl Chunk {
    fn append(&mut self, block: &[u8], limit: usize, meter: &Meter) -> ApiResult<()> {
        if block.len() > limit - self.bytes.len() {
            return Err(fetch_error("oversized source range"));
        }
        let _credit = meter.reserve(block.len()).map_err(|_| staging_busy())?;
        self.bytes.extend_from_slice(block);
        Ok(())
    }
}

/// A connection that broke can work again. A deadline cannot.
fn broken(e: sparkles::Error) -> Stop {
    match e {
        sparkles::Error::Timeout => Stop::Failed(e.into()),
        other => Stop::Retry(fetch_error(other), None),
    }
}

/// `429` and the transient `5xx` statuses, with the origin's `Retry-After`.
pub(super) fn transient(response: &Download) -> Option<Stop> {
    let status = response.status();
    matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504).then(|| {
        let after = response.header("retry-after").and_then(|value| {
            value.parse().map(Duration::from_secs).ok().or_else(|| {
                let at = httpdate::parse_http_date(value).ok()?;
                Some(
                    at.duration_since(std::time::SystemTime::now())
                        .unwrap_or_default(),
                )
            })
        });
        Stop::Retry(status_error(status), after)
    })
}

pub(super) fn status_error(status: StatusCode) -> crate::http::ApiError {
    fetch_error(format!("source returned HTTP {status}"))
}

pub(super) fn check_encoding(encoded: bool) -> ApiResult<()> {
    if encoded {
        return Err(fetch_error(
            "the source sent a Content-Encoding, which its pinned digest does not cover",
        ));
    }
    Ok(())
}

/// Whether an S3 object declares a content coding other than the identity.
#[cfg(feature = "backup")]
fn s3_encoded(response: &object_store::GetResult) -> bool {
    response
        .attributes
        .get(&object_store::Attribute::ContentEncoding)
        .is_some_and(|v| !v.trim().eq_ignore_ascii_case("identity"))
}

/// Pause before attempt `attempt + 1`, or give the failure back with the pause that the
/// origin asked for. The caller's
/// cancellation and deadline end the pause early.
async fn back_off(
    attempt: u32,
    error: crate::http::ApiError,
    after: Option<Duration>,
) -> Result<(), Stop> {
    let delay = after.unwrap_or(BACKOFF * 4u32.pow(attempt - 1));
    if attempt >= ATTEMPTS || delay > MAX_WAIT {
        return Err(Stop::Retry(error, after));
    }
    tokio::time::sleep(delay).await;
    Ok(())
}

#[cfg(feature = "backup")]
fn s3_stop(e: object_store::Error) -> Stop {
    use object_store::Error;
    let failed = || fetch_error("S3 source read failed");
    match e {
        Error::NotSupported { .. } | Error::NotImplemented { .. } => Stop::Unsupported,
        Error::Precondition { .. } => Stop::Changed,
        // Some S3-compatible stores answer a ranged GET with 200. The client reports
        // that only as this text of a generic error.
        Error::Generic { ref source, .. } if source.to_string().contains("non-partial") => {
            Stop::Unsupported
        }
        Error::Generic { .. } => Stop::Retry(failed(), None),
        _ => Stop::Failed(failed()),
    }
}

impl Remote {
    pub(super) fn new(
        location: Location,
        policy: &OutboundPolicy,
        url: &str,
        token: Option<&str>,
        deadline: Instant,
    ) -> ApiResult<Self> {
        // an object store with an address as its endpoint resolves no name to check
        if policy.switches.offline() {
            return Err(offline());
        }
        match location {
            Location::Http => Ok(Self::Http(Box::new(
                policy
                    .source_client(url, deadline, token)
                    .map_err(download_error)?,
            ))),
            #[cfg(feature = "backup")]
            Location::S3 { bucket, key } => {
                let cfg =
                    sparkles_backup::RepoConfig::from_url("catalog", &format!("s3://{bucket}"))
                        .map_err(|_| fetch_error("invalid source bucket"))?;
                let store = sparkles_backup::repo::build_store_with(&cfg, Some(policy))
                    .map_err(|_| fetch_error("cannot initialize S3 source"))?;
                let key = object_store::path::Path::parse(key)
                    .map_err(|_| fetch_error("invalid object key"))?;
                Ok(Self::S3 { store, key })
            }
            _ => Err(forbidden("unsupported source transport")),
        }
    }

    /// The redirects that the last answer went through, from the catalog URL on.
    pub(super) fn hops(&self, url: &str) -> Vec<String> {
        match self {
            Self::Http(client) => client.hops(),
            #[cfg(feature = "backup")]
            Self::S3 { .. } => vec![url.to_owned()],
        }
    }

    /// The metadata of an S3 object. HTTP answers a conditional request instead.
    pub(super) async fn validators(&self) -> ApiResult<super::Validators> {
        match self {
            Self::Http(_) => Err(forbidden("unsupported source transport")),
            #[cfg(feature = "backup")]
            Self::S3 { store, key } => {
                let meta = store
                    .head(key)
                    .await
                    .map_err(|_| fetch_error("S3 source read failed"))?;
                let time = meta.last_modified.to_rfc3339();
                Ok(super::Validators::of(
                    meta.e_tag.as_deref(),
                    Some(&time),
                    Some(meta.size),
                ))
            }
        }
    }

    /// Read one block, retrying transient failures while its neighbours proceed.
    async fn range(
        &self,
        target: &Target,
        span: Range<u64>,
        total: u64,
        meter: &Meter,
        opts: &WriteOptions,
    ) -> Result<Chunk, Stop> {
        let limit = (span.end - span.start) as usize;
        let mut part = Chunk {
            _credit: meter.reserve(limit).map_err(|_| staging_busy())?,
            bytes: Vec::with_capacity(limit),
        };
        let mut attempt = 0;
        loop {
            opts.check()?;
            part.bytes.clear();
            attempt += 1;
            match self
                .read_range(target, &span, total, &mut part, meter, opts)
                .await
            {
                Ok(()) => return Ok(part),
                Err(Stop::Retry(error, after)) => back_off(attempt, error, after).await?,
                Err(stop) => return Err(stop),
            }
        }
    }

    async fn read_range(
        &self,
        target: &Target,
        span: &Range<u64>,
        total: u64,
        part: &mut Chunk,
        meter: &Meter,
        opts: &WriteOptions,
    ) -> Result<(), Stop> {
        let limit = (span.end - span.start) as usize;
        match (self, target) {
            (Self::Http(client), Target::Http(target)) => {
                let last = span.end - 1;
                let mut response = client
                    .range(target, span.start, last)
                    .await
                    .map_err(broken)?;
                if !response.answered_by(target) {
                    return Err(Stop::Expired);
                }
                if let Some(stop) = transient(&response) {
                    return Err(stop);
                }
                match response.status() {
                    StatusCode::PARTIAL_CONTENT => {
                        let Some(size) = response.range_size(span.start, Some(last)) else {
                            return Err(fetch_error("invalid source range response").into());
                        };
                        if size != total || response.differs(target) {
                            return Err(Stop::Changed);
                        }
                    }
                    StatusCode::OK if response.differs(target) => return Err(Stop::Changed),
                    StatusCode::PRECONDITION_FAILED => return Err(Stop::Changed),
                    StatusCode::OK
                    | StatusCode::RANGE_NOT_SATISFIABLE
                    | StatusCode::NOT_IMPLEMENTED => return Err(Stop::Unsupported),
                    StatusCode::UNAUTHORIZED
                    | StatusCode::FORBIDDEN
                    | StatusCode::NOT_FOUND
                    | StatusCode::GONE
                        if client.redirected(target) =>
                    {
                        return Err(Stop::Expired);
                    }
                    status => return Err(status_error(status).into()),
                }
                check_encoding(response.encoded())?;
                while let Some(frame) = response.chunk().await.map_err(broken)? {
                    opts.check()?;
                    part.append(frame.as_ref(), limit, meter)?;
                }
            }
            #[cfg(feature = "backup")]
            (Self::S3 { store, key }, Target::S3(etag)) => {
                let mut options = object_store::GetOptions::new().with_range(Some(span.clone()));
                options.if_match.clone_from(etag);
                let response = store.get_opts(key, options).await.map_err(s3_stop)?;
                if response.meta.size != total {
                    return Err(Stop::Changed);
                }
                if response.range != *span {
                    return Err(fetch_error("invalid S3 source range").into());
                }
                check_encoding(s3_encoded(&response))?;
                let mut frames = response.into_stream();
                while let Some(frame) = frames.next().await {
                    opts.check()?;
                    part.append(&frame.map_err(s3_stop)?, limit, meter)?;
                }
            }
            #[cfg(feature = "backup")]
            _ => unreachable!("a transfer keeps its transport"),
        }
        if part.bytes.len() != limit {
            return Err(Stop::Retry(fetch_error("truncated source range"), None));
        }
        Ok(())
    }

    async fn ranges(
        &self,
        target: &Target,
        dest: &mut Partial<'_>,
        ctx: &mut Context<'_>,
        total: u64,
    ) -> Result<(), Stop> {
        let meter = ctx.meter;
        let opts = ctx.opts;
        let spans = (ctx.size..total)
            .step_by(PART as usize)
            .map(|start| start..(start + PART).min(total));
        let mut chunks = stream::iter(spans)
            .map(|span| self.range(target, span, total, meter, opts))
            .buffered(PARALLEL);
        while let Some(chunk) = chunks.next().await {
            dest.append(ctx, &chunk?.bytes)?;
        }
        Ok(())
    }

    /// Extend the saved prefix to the whole file. An origin that changes, a redirect
    /// target that expires and an origin without ranges each get one more attempt.
    pub(super) async fn download(
        &self,
        dest: &mut Partial<'_>,
        ctx: &mut Context<'_>,
        digest: &str,
    ) -> Result<(), Failed> {
        let whole = ctx.resume(dest, digest)?;
        ctx.progress.resumed(ctx.size);
        if whole {
            return Ok(());
        }
        let mut seen = None;
        let (mut parallel, mut changed, mut expired) = (true, false, false);
        loop {
            match self.attempt(dest, ctx, parallel, &mut seen).await {
                Ok(()) => {
                    dest.file.sync_data().map_err(fetch_error)?;
                    return Ok(());
                }
                Err(Stop::Unsupported) if parallel => parallel = false,
                Err(Stop::Changed) if !changed => changed = true,
                Err(Stop::Expired) if !expired => {
                    expired = true;
                    continue;
                }
                Err(Stop::Failed(e)) => return Err(e.into()),
                Err(Stop::Retry(error, retry_after)) => return Err(Failed { error, retry_after }),
                Err(Stop::Changed) => {
                    ctx.restart(dest)?;
                    return Err(fetch_error("the source kept changing during the transfer").into());
                }
                Err(Stop::Unsupported | Stop::Expired) => {
                    return Err(fetch_error("the source stopped answering the transfer").into());
                }
            }
            seen = None;
            ctx.restart(dest)?;
        }
    }

    async fn attempt(
        &self,
        dest: &mut Partial<'_>,
        ctx: &mut Context<'_>,
        parallel: bool,
        seen: &mut Option<SourceTarget>,
    ) -> Result<(), Stop> {
        match self {
            Self::Http(client) => {
                let mut tries = 0;
                let mut response = loop {
                    tries += 1;
                    let response = client.get(ctx.size).await.map_err(download_error)?;
                    match transient(&response) {
                        Some(Stop::Retry(e, after)) => back_off(tries, e, after).await?,
                        _ => break response,
                    }
                };
                if ctx.size > 0
                    && (response.status() == StatusCode::RANGE_NOT_SATISFIABLE
                        || seen.as_ref().is_some_and(|t| response.differs(t)))
                {
                    return Err(Stop::Changed);
                }
                if matches!(
                    response.status(),
                    StatusCode::OK | StatusCode::PARTIAL_CONTENT
                ) {
                    ctx.represents(dest, response.header("etag"))?;
                }
                let split = match response.status() {
                    StatusCode::OK => {
                        check_encoding(response.encoded())?;
                        ctx.restart(dest)?;
                        response
                            .range_length()
                            .or_else(|| ctx.expected.filter(|_| response.accepts_ranges()))
                    }
                    StatusCode::PARTIAL_CONTENT if ctx.size > 0 => {
                        check_encoding(response.encoded())?;
                        let Some(total) = response.suffix_size(ctx.size) else {
                            ctx.restart(dest)?;
                            return Err(fetch_error("invalid source Content-Range").into());
                        };
                        Some(total)
                    }
                    status => return Err(status_error(status).into()),
                };
                let target = response.target();
                *seen = Some(target.clone());
                if let Some(total) = split {
                    ctx.expect(total)?;
                    if parallel && total - ctx.size > PART {
                        // Keep the first block from the capability response.
                        let first_end = ctx.size + PART;
                        while ctx.size < first_end {
                            let Some(frame) = response.chunk().await.map_err(download_error)?
                            else {
                                return Err(fetch_error("truncated source response").into());
                            };
                            let bytes = frame.as_ref();
                            let take = bytes.len().min((first_end - ctx.size) as usize);
                            let _extra = ctx
                                .meter
                                .reserve(bytes.len() - take)
                                .map_err(|_| staging_busy())?;
                            dest.append(ctx, &bytes[..take])?;
                        }
                        drop(response);
                        return self.ranges(&Target::Http(target), dest, ctx, total).await;
                    }
                }
                while let Some(frame) = response.chunk().await.map_err(download_error)? {
                    dest.append(ctx, frame.as_ref())?;
                }
            }
            #[cfg(feature = "backup")]
            Self::S3 { store, key } => {
                let meta = store.head(key).await.map_err(s3_stop)?;
                if ctx.size > meta.size {
                    return Err(Stop::Changed);
                }
                ctx.represents(dest, meta.e_tag.as_deref())?;
                ctx.expect(meta.size)?;
                if parallel && (ctx.size > 0 || meta.size > PART) {
                    let target = Target::S3(meta.e_tag);
                    return self.ranges(&target, dest, ctx, meta.size).await;
                }
                ctx.restart(dest)?;
                ctx.expect(meta.size)?;
                let mut options = object_store::GetOptions::new();
                options.if_match = meta.e_tag;
                let response = store.get_opts(key, options).await.map_err(s3_stop)?;
                check_encoding(s3_encoded(&response))?;
                let mut frames = response.into_stream();
                while let Some(frame) = frames.next().await {
                    dest.append(ctx, &frame.map_err(s3_stop)?)?;
                }
            }
        }
        Ok(())
    }
}
