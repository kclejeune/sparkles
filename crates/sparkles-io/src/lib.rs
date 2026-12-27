//! Standalone RDF/SPARQL format parsing, serialization, compression codecs, nesting
//! depth guards, Jena binary/XML formats, the JSON-LD 1.1 algorithms, and streaming/parallel
//! RDF I/O.

pub mod codec;
pub mod fast_nt;
pub mod fast_ttl;
pub mod fast_validate;
pub mod io;
pub mod jena_formats;
pub mod jsonld;
#[doc(hidden)]
pub mod mapping;
pub mod nesting;
pub mod sparql_results;
pub mod syntaxes;
pub mod trix;

#[doc(hidden)]
pub use sparkles_ontology;

/// Errors produced by compression codecs, nesting guards, Jena formats, and RDF I/O.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("RDF parse error: {0}")]
    RdfParse(String),
    #[error("decompressed byte budget exceeded: requested {requested} bytes (limit {limit})")]
    DecompressedBytesExceeded { limit: u64, requested: u64 },
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    Invalid(String),
    #[error("query timed out")]
    Timeout,
    #[error("query cancelled")]
    Cancelled,
}

impl Error {
    #[cold]
    #[inline(never)]
    pub fn invalid(msg: impl Into<String>) -> Self {
        Error::Invalid(msg.into())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// The refusal of a writer whose format has no form for a value, inside the
/// [`std::io::Error`] it returns. The message names the format and the kind of value, so
/// a server can show it to the caller, who can ask for another format.
#[doc(hidden)]
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Unrepresentable(String);

impl Unrepresentable {
    #[cold]
    pub(crate) fn error(kind: std::io::ErrorKind, msg: impl Into<String>) -> std::io::Error {
        std::io::Error::new(kind, Self(msg.into()))
    }

    /// Whether `e` is such a refusal and not a failure to read or write.
    pub fn is(e: &std::io::Error) -> bool {
        e.get_ref().is_some_and(|inner| inner.is::<Self>())
    }
}

/// Conversion from an [`std::io::Error`] that may carry a typed engine or I/O error
/// inside [`std::io::Error::other`], preserving the original error across crate boundaries.
pub trait FromIoError: From<Error> + Send + 'static {
    fn from_io_error(e: std::io::Error) -> Self {
        Self::from(codec::io_error(e))
    }
}

impl FromIoError for Error {}
