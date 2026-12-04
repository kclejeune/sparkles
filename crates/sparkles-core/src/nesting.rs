//! How deeply an RDF document or a SPARQL results document nests, checked as it streams
//! in, before a parser sees it. Backed by [`sparkles_io::nesting`].

pub use sparkles_io::nesting::{MAX_ELEMENTS, MAX_JSON_LD, MAX_TRIPLE_TERMS, Scanner, Syntax};

use oxrdfio::RdfFormat;

/// A reader that scans what it reads, and fails once the document nests deeper than
/// `max` (with the error `error` makes of the message, inside an [`std::io::Error`] that
/// [`crate::codec::io_error`] unwraps).
pub type Guarded<R> = sparkles_io::nesting::Guarded<R, crate::Error>;

/// Refuse to store a triple term nested deeper than [`MAX_TRIPLE_TERMS`].
pub fn check_triple_term(t: &oxrdf::Term) -> crate::Result<()> {
    Ok(sparkles_io::nesting::check_triple_term(t)?)
}

/// Refuse an RDF document in memory that nests too deeply (see [`Syntax::of`]); `name`
/// names it in the error.
pub fn check(format: RdfFormat, bytes: &[u8], name: &str) -> crate::Result<()> {
    Ok(sparkles_io::nesting::check(format, bytes, name)?)
}
