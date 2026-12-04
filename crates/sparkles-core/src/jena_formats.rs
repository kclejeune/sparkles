//! RDF syntaxes Jena speaks that the Rust RDF crates do not: RDF Thrift, RDF Protobuf,
//! RDF/JSON and TriX. Backed by [`sparkles_io::jena_formats`].

pub use sparkles_io::jena_formats::{
    DecodeError, JenaFormat, RESULTS_THRIFT, RdfWriter, ThriftResults, nquads_len, read, transcode,
    transcode_with_base,
};

use oxrdf::Quad;
use std::io::Read;

/// [`read`] for the loaders. The sink's own errors and the reader's I/O errors (a byte
/// budget, a codec failure) come back as they were, and a malformed body is a parse
/// error that names `name` and the syntax.
pub fn read_into(
    fmt: JenaFormat,
    input: impl Read,
    base: Option<&str>,
    name: &str,
    sink: impl FnMut(Quad) -> crate::Result<()>,
) -> crate::Result<()> {
    sparkles_io::jena_formats::read_into_with(fmt, input, base, name, sink)
}

/// The running size of the quads of one body as N-Quads, held to a limit.
pub struct Expansion(sparkles_io::jena_formats::Expansion);

impl Expansion {
    pub fn new(limit: Option<u64>) -> Expansion {
        Expansion(sparkles_io::jena_formats::Expansion::new(limit))
    }

    /// Whether anything is measured, which the callers use to skip the sizes.
    pub fn is_limited(&self) -> bool {
        self.0.is_limited()
    }

    /// Add a quad of `bytes` bytes, failing once the total passes the limit.
    pub fn add(&mut self, bytes: u64) -> crate::Result<()> {
        Ok(self.0.add(bytes)?)
    }
}
