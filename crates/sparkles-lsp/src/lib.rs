//! Formatter CLI (`sparkles fmt`), linter CLI (`sparkles lint`), and language server
//! (`sparkles lsp`) for SPARQL, Turtle, TriG, N-Triples, N-Quads, JSON-LD, and SHACLC.

#![forbid(unsafe_code)]

pub mod fmt;
pub mod lsp;

/// Stack size for worker threads formatting deeply nested documents.
pub(crate) const THREAD_STACK: usize = 8 << 20;
