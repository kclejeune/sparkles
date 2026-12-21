//! Shared I/O helpers for tabular and R2RML/RML mapping execution.

use crate::{Budget, BudgetKind, Error, Result};
use oxrdf::NamedNode;
use oxrdfio::RdfFormat;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

/// A timeout or cancellation check, called every 65,536 rows.
pub type Check = Arc<dyn Fn() -> Result<()> + Send + Sync>;

/// Sentinel message returned by [`Counting`] when the byte cap is exceeded.
const OUTPUT_LIMIT: &str = "sparkles: output limit";

/// A writer that fails past a byte limit.
pub(crate) struct Counting<W> {
    inner: W,
    n: u64,
    limit: Option<u64>,
}

impl<W> Counting<W> {
    pub(crate) fn new(inner: W, limit: Option<u64>) -> Self {
        Self { inner, n: 0, limit }
    }
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.n += buf.len() as u64;
        if let Some(l) = self.limit
            && self.n > l
        {
            return Err(std::io::Error::other(OUTPUT_LIMIT));
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Converts a [`Counting`] sentinel I/O error into [`Error::BudgetExceeded`].
pub(crate) fn map_output_io_error(limit: Option<u64>, e: std::io::Error) -> Error {
    if e.to_string() == OUTPUT_LIMIT {
        Error::BudgetExceeded(Budget {
            kind: BudgetKind::DecompressedBytes,
            limit: limit.unwrap_or(0),
            requested: limit.unwrap_or(0) + 1,
        })
    } else {
        Error::Io(e)
    }
}

/// Creates a buffered temporary RDF output file in `dir` (or the system temp dir).
pub(crate) fn create_temp_file(
    prefix: &str,
    suffix: &str,
    dir: Option<&Path>,
) -> Result<(std::io::BufWriter<std::fs::File>, tempfile::TempPath)> {
    let mut b = tempfile::Builder::new();
    b.prefix(prefix).suffix(suffix);
    let f = match dir {
        Some(d) => b.tempfile_in(d)?,
        None => b.tempfile()?,
    };
    let (file, path) = f.into_parts();
    Ok((std::io::BufWriter::with_capacity(1 << 20, file), path))
}

/// Builds a loader [`sparkles_core::io::Source`] referencing a serialized RDF temp file.
pub(crate) fn rdf_source(
    path: &Path,
    format: RdfFormat,
    graph: Option<NamedNode>,
    name: &str,
) -> sparkles_core::io::Source {
    let mut s = sparkles_core::io::Source::from_bytes(Vec::new(), format, graph);
    s.data = sparkles_core::io::SourceData::File(path.to_path_buf());
    s.name = name.to_string();
    s
}
