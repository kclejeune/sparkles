//! A read-only openCypher 9 frontend over RDF (spec F01).
//!
//! A query is parsed (`parser`), its names are resolved to IRIs against the caller's
//! view ([`names`]), and it is compiled to the SPARQL algebra that the engine runs
//! (`compile`). [`Prepared::open`] opens it as a resumable [`Cursor`], which completes
//! the nodes, relationships, paths, lists and maps of each [`Batch`] of rows as typed
//! values ([`Value`]) before any serialization ([`output`]). Every read, including the
//! statistics that names resolve against, uses the caller's
//! [`QueryOptions`](sparkles_core::sparql::QueryOptions) and charges one account, so
//! access control and budgets hold as for a SPARQL query.
#![forbid(unsafe_code)]

mod ast;
mod compile;
pub mod error;
mod lexer;
mod meter;
pub mod names;
pub mod output;
mod parser;
mod read;
pub mod row;
pub mod run;
pub mod settings;
mod shape;
mod value;

pub use ast::Mode;
pub use error::{Code, CypherError, Diagnostic, Notification, Result};
pub use names::{FactsCache, Role};
pub use output::Format;
pub use row::{Batch, Node, Path, Relationship, Scalar, Value};
pub use run::{Answer, Cursor, Explained, Options, Prepared, prepare};
pub use settings::{Catalog, DEFAULT_MAX_PATH_LENGTH, MultiValued, Settings};
pub use sparesults::QueryResultsFormat;
pub use value::{Parameter, Parameters};
