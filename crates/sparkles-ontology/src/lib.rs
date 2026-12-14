//! The OWL 2 structural axiom model, vocabulary constants, structural validation,
//! functional-style syntax reader, and forward mapping to RDF triples.
//!
//! Extracted from `sparkles-owl` so `sparkles-core` can parse OWL 2 functional-style
//! syntax without depending on the OWL classifier.

mod iri_mode;
pub mod model;
pub mod ofn;
pub mod ofn_read;
pub mod validate;
pub mod vocab;
pub mod write;
pub mod write_common;
pub mod xml_literal;

pub use iri_mode::IriMode;
pub use model::*;
pub use write_common::{MAX_REPORTED_SKIPPED, SkippedAxiom, WriteError, WriteOptions, WriteReport};

/// Maximum structural nesting depth enforced by OWL 2 readers and writers.
pub const MAX_NESTING: usize = 128;

/// The prefixes every OWL rendering and functional-style reader knows.
pub const STANDARD_PREFIXES: [(&str, &str); 4] = [
    ("owl", vocab::OWL),
    ("rdf", vocab::RDF),
    ("rdfs", vocab::RDFS),
    ("xsd", vocab::XSD),
];
