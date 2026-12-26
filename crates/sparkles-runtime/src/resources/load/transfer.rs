//! Up to four requests in flight. Only a contiguous prefix reaches disk, so
//! cancelling the future never leaves holes or detached download workers.
use super::cache::Partial;
use super::*;
use futures_util::{StreamExt, stream};
#[cfg(feature = "backup")]
use sparkles_backup::object_store::{self, ObjectStoreExt};
use std::ops::Range;

const PART: u64 = 512 << 10;
const PARALLEL: usize = 4;

pub(super) enum Remote<'a> {
    Http {
        policy: &'a OutboundPolicy,
        url: &'a str,
        token: Option<&'a str>,
        deadline: Instant,
    },
    #[cfg(feature = "backup")]
    S3 {
        store: Arc<dyn object_store::ObjectStore>,
        key: object_store::path::Path,
    },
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

impl<'a> Remote<'a> {
    pub(super) fn new(
        location: Location,
        policy: &'a OutboundPolicy,
        url: &'a str,
        token: Option<&'a str>,
        deadline: Instant,
    ) -> ApiResult<Self> {
        match location {
            Location::Http => Ok(Self::Http {
                policy,
                url,
                token,
                deadline,
            }),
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

    /// None means that the backend requires an ordinary full GET.
    async fn range(
        &self,
        span: Range<u64>,
        total: u64,
        meter: &Meter,
        opts: &WriteOptions,
    ) -> ApiResult<Option<Chunk>> {
        opts.check()?;
        let limit = (span.end - span.start) as usize;
        let mut part = Chunk {
            _credit: meter.reserve(limit).map_err(|_| staging_busy())?,
            bytes: Vec::with_capacity(limit),
        };
        match self {
            Self::Http {
                policy,
                url,
                token,
                deadline,
            } => {
                let end = Some(span.end - 1);
                let mut response = policy
                    .open_source_range(url, *deadline, span.start, end, *token)
                    .await
                    .map_err(download_error)?;
                match response.status() {
                    StatusCode::OK
                    | StatusCode::RANGE_NOT_SATISFIABLE
                    | StatusCode::NOT_IMPLEMENTED => return Ok(None),
                    StatusCode::PARTIAL_CONTENT
                        if response.range_size(span.start, end) == Some(total) => {}
                    _ => return Err(fetch_error("invalid source range response")),
                }
                while let Some(frame) = response.chunk().await.map_err(download_error)? {
                    opts.check()?;
                    part.append(frame.as_ref(), limit, meter)?;
                }
            }
            #[cfg(feature = "backup")]
            Self::S3 { store, key } => {
                let options = object_store::GetOptions::new().with_range(Some(span.clone()));
                // Some S3-compatible stores return 200 to a ranged GET. The
                // object_store client reports that as a get_opts error.
                let Ok(response) = store.get_opts(key, options).await else {
                    return Ok(None);
                };
                if response.range != span || response.meta.size != total {
                    return Err(fetch_error("invalid S3 source range"));
                }
                let mut frames = response.into_stream();
                while let Some(frame) = frames.next().await {
                    opts.check()?;
                    part.append(
                        &frame.map_err(|_| fetch_error("S3 source read failed"))?,
                        limit,
                        meter,
                    )?;
                }
            }
        }
        if part.bytes.len() != limit {
            return Err(fetch_error("truncated source range"));
        }
        Ok(Some(part))
    }

    async fn ranges(
        &self,
        dest: &mut Partial,
        ctx: &mut Context<'_>,
        total: u64,
    ) -> ApiResult<bool> {
        ctx.expect(total)?;
        let meter = ctx.meter;
        let opts = ctx.opts;
        let spans = (ctx.size..total)
            .step_by(PART as usize)
            .map(|start| start..(start + PART).min(total));
        let mut chunks = stream::iter(spans)
            .map(|span| self.range(span, total, meter, opts))
            .buffered(PARALLEL);
        while let Some(result) = chunks.next().await {
            let Some(chunk) = result? else {
                return Ok(false);
            };
            dest.append(ctx, &chunk.bytes)?;
            dest.file.sync_data().map_err(fetch_error)?;
        }
        Ok(true)
    }

    pub(super) async fn download(
        &self,
        dest: &mut Partial,
        ctx: &mut Context<'_>,
        digest: &str,
    ) -> ApiResult<()> {
        let offset = dest.file.metadata().map_err(fetch_error)?.len();
        if offset > DOWNLOAD_LIMIT || ctx.expected.is_some_and(|n| offset > n) {
            dest.reset()?;
        } else if offset > 0 {
            ctx.copy(&mut dest.file, None)?;
            // A crash between verification and install needs no second GET.
            if ctx.verify(digest).is_ok() {
                return Ok(());
            }
            if ctx.expected == Some(offset) || offset == DOWNLOAD_LIMIT {
                ctx.restart(dest)?;
            }
        }
        match self {
            Self::Http {
                policy,
                url,
                token,
                deadline,
            } => {
                let get = |offset| policy.open_source_download(url, *deadline, offset, *token);
                let mut response = get(ctx.size).await.map_err(download_error)?;
                if ctx.size > 0 && response.status() == StatusCode::RANGE_NOT_SATISFIABLE {
                    response = get(0).await.map_err(download_error)?;
                }
                let split = match response.status() {
                    StatusCode::OK => {
                        ctx.restart(dest)?;
                        response
                            .range_length()
                            .or_else(|| ctx.expected.filter(|_| response.accepts_ranges()))
                    }
                    StatusCode::PARTIAL_CONTENT if ctx.size > 0 => {
                        let Some(total) = response.suffix_size(ctx.size) else {
                            dest.reset()?;
                            return Err(fetch_error("invalid source Content-Range"));
                        };
                        ctx.expect(total)?;
                        Some(total)
                    }
                    status => return Err(fetch_error(format!("source returned HTTP {status}"))),
                };
                if let Some(total) = split {
                    ctx.expect(total)?;
                    if total - ctx.size > PART {
                        // Keep the first block from the capability response.
                        let first_end = ctx.size + PART;
                        while ctx.size < first_end {
                            let Some(frame) = response.chunk().await.map_err(download_error)?
                            else {
                                return Err(fetch_error("truncated source response"));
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
                        dest.file.sync_data().map_err(fetch_error)?;
                        if self.ranges(dest, ctx, total).await? {
                            return Ok(());
                        }
                        response = get(0).await.map_err(download_error)?;
                        if response.status() != StatusCode::OK {
                            return Err(fetch_error("source refused full download"));
                        }
                        ctx.restart(dest)?;
                    }
                }
                while let Some(frame) = response.chunk().await.map_err(download_error)? {
                    dest.append(ctx, frame.as_ref())?;
                }
            }
            #[cfg(feature = "backup")]
            Self::S3 { store, key } => {
                let total = match ctx.expected {
                    Some(n) => Some(n),
                    None => store.head(key).await.ok().map(|meta| meta.size),
                };
                if let Some(n) = total
                    && ctx.size < n
                    && (ctx.size > 0 || n > PART)
                    && self.ranges(dest, ctx, n).await?
                {
                    return Ok(());
                }
                let response = store
                    .get(key)
                    .await
                    .map_err(|_| fetch_error("S3 source fetch failed"))?;
                ctx.restart(dest)?;
                ctx.expect(response.meta.size)?;
                let mut frames = response.into_stream();
                while let Some(frame) = frames.next().await {
                    dest.append(
                        ctx,
                        &frame.map_err(|_| fetch_error("S3 source read failed"))?,
                    )?;
                }
            }
        }
        dest.file.sync_data().map_err(fetch_error)?;
        Ok(())
    }
}

impl Partial {
    fn append(&mut self, ctx: &mut Context<'_>, bytes: &[u8]) -> ApiResult<()> {
        ctx.opts.check()?;
        self.reserve(bytes.len() as u64, ctx.opts)?;
        ctx.stage(bytes, &mut self.file)
    }
}

impl Context<'_> {
    fn expect(&mut self, n: u64) -> ApiResult<()> {
        if self.expected.is_some_and(|pinned| n != pinned) || n < self.size {
            return Err(fetch_error("source did not match its pinned size"));
        }
        self.check_size(n)?;
        self.expected = Some(n);
        Ok(())
    }

    fn restart(&mut self, dest: &mut Partial) -> ApiResult<()> {
        if self.size != 0 {
            dest.reset()?;
            self.digest = Sha256::new();
            self.size = 0;
            self.disk = BodyBudget::new(self.limits);
            let mut prior = DOWNLOAD_LIMIT - self.remaining;
            while prior > 0 {
                let n = prior.min(usize::MAX as u64);
                self.disk.read(n as usize)?;
                prior -= n;
            }
        }
        Ok(())
    }
}
