//! A read-only openCypher 9 frontend over RDF (spec F01).
//!
//! A query is parsed (`parser`), its names are resolved to IRIs against the caller's
//! view ([`names`]), and it is compiled to the SPARQL algebra that the engine runs
//! (`compile`). The rows are then shaped into nodes, relationships, paths, lists and
//! maps ([`run`], [`output`]). Every read, including the statistics that names resolve
//! against, uses the caller's [`QueryOptions`](sparkles_core::sparql::QueryOptions), so
//! access control and budgets hold as for a SPARQL query.
#![forbid(unsafe_code)]

mod ast;
mod compile;
pub mod error;
mod lexer;
pub mod names;
pub mod output;
mod parser;
pub mod run;
pub mod settings;
mod value;

pub use ast::Mode;
pub use error::{Code, CypherError, Diagnostic, Notification, Result};
pub use names::FactsCache;
pub use output::{Document, Format};
pub use run::{Answer, Explained, Options, Prepared, prepare};
pub use settings::{Catalog, DEFAULT_MAX_PATH_LENGTH, MultiValued, Settings};
pub use sparesults::QueryResultsFormat;
