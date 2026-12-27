//! The Sparkles library. The engine lives in `sparkles-core`, and this crate re-exports
//! its modules under their own names, so `sparkles::store::Store` and
//! `sparkles::sparql::QueryOptions` are the engine's types. The embedded [`Dataset`] API
//! and the [`querybuilder`] are defined here.

pub use sparkles_core::{
    access, algo, annotations, branch, commit, error, explain, geo, guard, history, holds, jsonld,
    managed, mirror, outbound, patch, patterns, preview, rank, read_receipt, replication, sparql,
    store, stored, syntaxes, task, text, trix, validation, vector, vocab, xsd,
};
#[doc(hidden)]
pub use sparkles_core::{
    builder, check, chunking, codec, disk, dump, duration, formats, fsutil, id, index, io, ioacct,
    jena_formats, migrate, nesting, spill, threads,
};
pub use sparkles_incremental as incr;
pub use sparkles_mapping::{mapping, stored_mappings, tabular};
pub use sparkles_schema as schema;

pub mod agent_memory;
#[cfg(feature = "backup")]
pub mod backup;
mod branches;
pub mod catalog;
pub mod cloning;
pub mod cursor;
mod damaged_tests;
pub mod dataset;
pub mod embed;
pub mod error_class;
pub mod evidence;
#[cfg(feature = "fmt")]
pub mod fmt;
pub mod forms;
pub mod gate;
pub mod git;
pub mod handles;
pub mod jobs;
mod lookup;
pub mod metric;
pub mod overview;
pub mod prepared;
pub mod progress;
pub mod querybuilder;
mod read;
pub mod reasoning;
pub mod reports;
pub mod request;
pub mod search;
pub mod shared_entity;
pub mod skos;
pub mod stats;
pub mod stored_update;
pub mod syntax;
pub mod terms;
pub mod valid_time;
pub mod write_guard;

/// The OWL 2 axiom model, mappings and profile checks (spec F21), which
/// [`Dataset::ontology`] reads datasets with.
#[cfg(feature = "ontology")]
pub use sparkles_owl as owl;

pub use agent_memory::AgentMemory;
pub use catalog::{Catalog, CatalogOptions};
pub use cursor::{BoundedCursor, CursorLimits, CursorStep, Detached, DetachedRow};
pub use dataset::{
    ConstructedDataset, ConstructedGraph, ConstructedQuadIter, Dataset, DatasetOptions, GraphView,
    QuadIter, Solution, Solutions, SolutionsIter, Transaction,
};
pub use error_class::{ErrorCategory, ErrorExt};
#[cfg(feature = "backup")]
pub use handles::Backups;
#[cfg(feature = "cypher")]
pub use handles::Cypher;
#[cfg(feature = "graphql")]
pub use handles::GraphQl;
#[cfg(feature = "ontology")]
pub use handles::ontology::{OntologyRequest, Summary as OntologySummary};
pub use handles::{TextHit, TextHits, TextSearch};
pub use oxrdf;
pub use prepared::QueryMetadata;
pub use progress::{
    CompactProgress, CompactionObserver, CompactionWork, IndexWork, Observation, WaitState,
};
pub use read::{PreparedQuery, ReadSnapshot};
#[cfg(feature = "reasoning")]
pub use reasoning::{ReasonOutcome, ReasonRequest};
#[cfg(feature = "ontology")]
pub use reports::OntologyReport;
pub use reports::{FacetsReport, GraphReport, PlanReport};
pub use request::{Budgets, QueryRequest};
pub use search::{HybridSearch, SearchHit, SearchHits, VectorQuery, VectorSearch};
pub use sparkles_core::{Budget, BudgetKind, Error, Result};
pub use sparql::{
    CursorOptions, ExecutionMode, FallbackPolicy, QueryExecution, QueryKind, QueryResult,
};
pub use syntax::RdfSyntax;
