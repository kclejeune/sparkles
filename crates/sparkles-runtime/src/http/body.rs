//! Request body limits, bounded buffering, disk budgets, and spooling.

use super::*;
use crate::server_memory::transfer::{self, Credit};

/// Request bodies up to this size are kept in memory; larger ones go to a temp file.
pub const SPOOL_AFTER: usize = 16 << 20;

/// A request body: in memory, or spooled to a temporary file that lives as long as this.
pub enum Spooled {
    Memory(Vec<u8>, Option<Credit>),
    File(tempfile::NamedTempFile),
}

/// Keeps the backing file or the decoded memory reservation alive while
/// the blocking worker parses the source.
pub struct SourceGuard {
    _file: Option<tempfile::NamedTempFile>,
    _credit: Option<Credit>,
}

impl Spooled {
    /// The body as an RDF source, and the temporary file to keep until it is read.
    pub fn into_source(
        self,
        format: impl Into<sparkles::io::RdfSyntax>,
        graph: Option<oxrdf::NamedNode>,
        max_decompressed: Option<u64>,
    ) -> (Source, SourceGuard) {
        match self {
            Spooled::Memory(b, credit) => {
                let mut s = Source::from_bytes(b, format, graph);
                s.max_decompressed = max_decompressed;
                (
                    s,
                    SourceGuard {
                        _file: None,
                        _credit: credit,
                    },
                )
            }
            Spooled::File(f) => {
                let mut s = Source::from_bytes(Vec::new(), format, graph);
                s.data = sparkles::io::SourceData::File(f.path().to_path_buf());
                s.max_decompressed = max_decompressed;
                (
                    s,
                    SourceGuard {
                        _file: Some(f),
                        _credit: None,
                    },
                )
            }
        }
    }
}

/// A request body that could not be read: 413 past the decompressed-size cap, else 400.
fn body_error(e: axum::Error) -> ApiError {
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(&e);
    while let Some(error) = cause {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::OutOfMemory)
        {
            return err(StatusCode::SERVICE_UNAVAILABLE, error.to_string());
        }
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
        {
            return err(StatusCode::REQUEST_TIMEOUT, error.to_string());
        }
        cause = error.source();
    }
    if crate::compress::is_length_limit(&e) {
        err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "decompressed request body exceeds --max-decompressed-mb",
        )
    } else {
        err(StatusCode::BAD_REQUEST, e.to_string())
    }
}

/// Read a whole request body of at most `limit` bytes (`flag` names the setting): `413`
/// before more than that is held. This runs inside the decompression layer, so the
/// limit counts decompressed bytes.
pub async fn read_body(body: axum::body::Body, limit: Option<u64>, flag: &str) -> ApiResult<Bytes> {
    use futures_util::StreamExt;
    use http_body::Body as _;
    let max = limit.unwrap_or(u64::MAX);
    let too_large = || {
        let size = sparkles::error::human_bytes(max);
        err(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("request body exceeds {size} ({flag})"),
        )
    };
    // a declared length is refused before anything is read
    if body.size_hint().lower() > max {
        return Err(too_large());
    }
    let mut credit = transfer::body_credit();
    let mut stream = body.into_data_stream();
    // A body that arrives in one frame, such as one the admission layer read ahead, is
    // kept as it is rather than copied, so that it is not held twice.
    let mut first: Option<Bytes> = None;
    let mut buf = Vec::new();
    let mut len = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(body_error)?;
        len += chunk.len() as u64;
        if len > max {
            return Err(too_large());
        }
        transfer::retain_body(&mut credit, chunk.len())?;
        if buf.is_empty() && first.is_none() {
            first = Some(chunk);
            continue;
        }
        if let Some(f) = first.take() {
            buf.extend_from_slice(&f);
        }
        buf.extend_from_slice(&chunk);
    }
    let data = first.unwrap_or_else(|| buf.into());
    Ok(match credit {
        Some(held) => held.attach(data),
        None => data,
    })
}

/// Read an admin request body capped at the smaller of the route's own `cap` and the
/// server's `--max-admin-body-mb` limit, enforcing the ceiling on both declared lengths
/// and streamed chunks before buffering past it.
pub async fn read_admin_body_capped(
    body: axum::body::Body,
    limits: &crate::state::Limits,
    cap: u64,
    what: &str,
) -> ApiResult<Bytes> {
    match limits.max_admin_body_bytes {
        Some(admin) if admin <= cap => read_body(body, Some(admin), "--max-admin-body-mb").await,
        _ => read_body(body, Some(cap), what).await,
    }
}

/// Body extractors with the ceiling of their request class. Only the Graph Store and
/// upload endpoints stream bodies of any size.
macro_rules! limited_body {
    ($(#[$doc:meta])* $name:ident, $field:ident, $flag:literal) => {
        $(#[$doc])*
        pub struct $name(pub Bytes);

        impl axum::extract::FromRequest<Arc<AppState>> for $name {
            type Rejection = ApiError;

            async fn from_request(
                req: axum::extract::Request,
                st: &Arc<AppState>,
            ) -> Result<Self, ApiError> {
                read_body(req.into_body(), st.limits.$field, $flag)
                    .await
                    .map($name)
            }
        }
    };
}

limited_body!(
    /// A SPARQL query body (also `/{ds}/explain` and a `/{ds}/shacl` shapes graph).
    QueryBody,
    max_query_body_bytes,
    "--max-query-body-mb"
);
limited_body!(
    /// A SPARQL update body.
    UpdateBody,
    max_update_body_bytes,
    "--max-update-body-mb"
);
limited_body!(
    /// The body of an admin request (`/$/…`) or a prefix change.
    AdminBody,
    max_admin_body_bytes,
    "--max-admin-body-mb"
);

/// How often, in bytes written, a spooled body re-checks the free disk space.
pub const DISK_CHECK_EVERY: u64 = 64 << 20;

/// A streamed writer's outstanding promise on its current volume. Even a
/// writer with no free-space floor must honor other writers' promises.
#[derive(Default)]
pub struct DiskWindow {
    held: Option<(std::path::PathBuf, u64, sparkles::disk::Reservation)>,
    remaining: u64,
}

impl DiskWindow {
    /// Cover the next write before passing any bytes to a buffered writer.
    pub fn admit(
        &mut self,
        dir: &std::path::Path,
        floor: Option<u64>,
        bytes: usize,
    ) -> sparkles::Result<()> {
        let floor = floor.unwrap_or(0);
        let bytes = bytes as u64;
        if self.remaining < bytes
            || !self
                .held
                .as_ref()
                .is_some_and(|(path, reserve, _)| path == dir && *reserve == floor)
        {
            self.held = None;
            let window = DISK_CHECK_EVERY.max(bytes);
            let lease = sparkles::disk::Reservation::new(dir, floor, window)?;
            self.held = Some((dir.to_owned(), floor, lease));
            self.remaining = window;
        }
        self.remaining -= bytes;
        Ok(())
    }
}

/// The ceilings of a streamed request body (Graph Store writes, uploads): its size
/// after decoding (`--max-upload-mb`), and the free space its temporary files leave on
/// disk (`--min-free-disk-mb`).
pub struct BodyBudget {
    max: Option<u64>,
    pub reserve: Option<u64>,
    read: u64,
    window: DiskWindow,
}

impl BodyBudget {
    pub fn new(limits: &crate::state::Limits) -> BodyBudget {
        BodyBudget {
            max: limits.max_upload_bytes,
            reserve: limits.min_free_disk_bytes,
            read: 0,
            window: DiskWindow::default(),
        }
    }

    /// Count `n` more bytes of the body: `413` past `--max-upload-mb`.
    pub fn read(&mut self, n: usize) -> ApiResult<()> {
        self.read += n as u64;
        match self.max {
            Some(max) if self.read > max => Err(err(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "request body exceeds {} (--max-upload-mb)",
                    sparkles::error::human_bytes(max)
                ),
            )),
            _ => Ok(()),
        }
    }

    /// Reserve space for the next write or return 507 before spooling.
    pub fn disk(&mut self, dir: &std::path::Path, n: usize) -> ApiResult<()> {
        self.window.admit(dir, self.reserve, n).map_err(|e| err(
            StatusCode::INSUFFICIENT_STORAGE,
            format!("not enough free disk space to receive the request body (--min-free-disk-mb): {e}"),
        ))
    }
}

/// Free space for an unprivileged user on the file system of a directory.
pub use sparkles::disk::free_bytes as free_disk_bytes;

/// Read a request body, spooling it to a temporary file once it passes
/// [`SPOOL_AFTER`] bytes, so a large upload is never held in memory whole. Large
/// sources then take the bulk path, which parses them as a stream.
pub async fn spool(body: axum::body::Body, budget: &mut BodyBudget) -> ApiResult<Spooled> {
    spool_after(body, SPOOL_AFTER, budget).await
}

pub async fn spool_after(
    body: axum::body::Body,
    limit: usize,
    budget: &mut BodyBudget,
) -> ApiResult<Spooled> {
    use futures_util::StreamExt;
    use std::io::Write;
    let io = |e: std::io::Error| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    let tmp = std::env::temp_dir();
    let mut credit = transfer::body_credit();
    let mut stream = body.into_data_stream();
    let mut buf = Vec::new();
    let mut file: Option<tempfile::NamedTempFile> = None;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(body_error)?;
        budget.read(chunk.len())?;
        match &mut file {
            Some(f) => {
                budget.disk(&tmp, chunk.len())?;
                f.write_all(&chunk).map_err(io)?
            }
            None => {
                let next = buf.len().saturating_add(chunk.len());
                if next > limit || transfer::retain_body(&mut credit, chunk.len()).is_err() {
                    budget.disk(&tmp, next)?;
                    let mut f = tempfile::Builder::new()
                        .prefix("sparkles-body-")
                        .tempfile_in(&tmp)
                        .map_err(io)?;
                    f.write_all(&buf).map_err(io)?;
                    f.write_all(&chunk).map_err(io)?;
                    buf = Vec::new();
                    drop(credit.take());
                    file = Some(f);
                } else {
                    buf.extend_from_slice(&chunk);
                }
            }
        }
    }
    Ok(match file {
        Some(mut f) => {
            f.flush().map_err(io)?;
            Spooled::File(f)
        }
        None => Spooled::Memory(buf, credit),
    })
}

#[cfg(test)]
mod spool_tests {
    use super::*;

    /// A protobuf body with two copies of `literal`, which N-Quads escapes to twice its
    /// size when it is newlines.
    fn expanding_body(literal: &str) -> Vec<u8> {
        let mut writer =
            jena_formats::RdfWriter::new(jena_formats::JenaFormat::Protobuf, Vec::new());
        for subject in ["urn:s", "urn:t"] {
            writer
                .quad(&oxrdf::Quad::new(
                    oxrdf::NamedNode::new(subject).unwrap(),
                    oxrdf::NamedNode::new("urn:p").unwrap(),
                    oxrdf::Literal::new_simple_literal(literal),
                    oxrdf::GraphName::DefaultGraph,
                ))
                .unwrap();
        }
        writer.finish().unwrap()
    }

    #[test]
    fn wire_body_is_read_in_place_and_held_to_the_decompressed_cap() {
        let literal = "\n".repeat(5 << 20);
        let body = expanding_body(&literal);
        for spooled in [false, true] {
            let make = || {
                if spooled {
                    let mut f = tempfile::NamedTempFile::new().unwrap();
                    std::io::Write::write_all(&mut f, &body).unwrap();
                    Spooled::File(f)
                } else {
                    Spooled::Memory(body.clone(), None)
                }
            };
            // the body is read as it is, with no copy of its N-Quads rewritten
            let (src, guard) = make().into_source(jena_formats::JenaFormat::Protobuf, None, None);
            let (quads, _) = sparkles::io::parse_to_vec(&src).unwrap();
            assert_eq!(quads.len(), 2, "{spooled}");
            assert_eq!(
                quads[0].object,
                oxrdf::Literal::new_simple_literal(literal.clone()).into()
            );
            drop(guard);
            // the cap counts the body's bytes
            let (src, _guard) =
                make().into_source(jena_formats::JenaFormat::Protobuf, None, Some(1 << 20));
            assert!(
                matches!(
                    sparkles::io::parse_to_vec(&src),
                    Err(Error::BudgetExceeded(_))
                ),
                "{spooled}"
            );
        }
    }

    #[tokio::test]
    async fn large_bodies_are_spooled_to_a_file() {
        let data: Vec<u8> = (0..1000u32).flat_map(|i| i.to_le_bytes()).collect();
        let limits = crate::state::Limits::default();
        let mut budget = BodyBudget::new(&limits);
        let Ok(small) =
            spool_after(axum::body::Body::from(data.clone()), 1 << 20, &mut budget).await
        else {
            panic!("spooling failed")
        };
        assert!(matches!(&small, Spooled::Memory(b, _) if *b == data));
        let mut budget = BodyBudget::new(&limits);
        let Ok(Spooled::File(f)) =
            spool_after(axum::body::Body::from(data.clone()), 100, &mut budget).await
        else {
            panic!("expected a file")
        };
        assert_eq!(std::fs::read(f.path()).unwrap(), data);
        let path = f.path().to_path_buf();
        let (src, guard) = Spooled::File(f).into_source(RdfFormat::NTriples, None, None);
        assert!(matches!(src.data, sparkles::io::SourceData::File(ref p) if *p == path));
        drop(guard);
        assert!(!path.exists(), "the temporary file goes with its guard");
    }
}
