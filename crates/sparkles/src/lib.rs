//! The Sparkles library. The engine lives in `sparkles-core`, and this crate re-exports
//! its modules under their own names, so `sparkles::store::Store` and
//! `sparkles::sparql::QueryOptions` are the engine's types. The embedded [`Dataset`] API
//! and the [`querybuilder`] are defined here.

pub use sparkles_core::{
    access, algo, annotations, branch, builder, check, codec, commit, disk, duration, error,
    explain, formats, fsutil, geo, guard, history, holds, id, index, io, ioacct, jena_formats,
    managed, migrate, nesting, outbound, patch, patterns, preview, rank, replication, sparql,
    spill, store, stored, syntaxes, task, text, threads, trix, validation, vector, vocab, xsd,
};
pub use sparkles_incremental as incr;
pub use sparkles_mapping::{mapping, stored_mappings, tabular};
pub use sparkles_schema as schema;

#[cfg(feature = "backup")]
pub mod backup;
mod branches;
pub mod catalog;
pub mod cloning;
pub mod cursor;
pub mod dataset;
pub mod embed;
pub mod evidence;
#[cfg(feature = "fmt")]
pub mod fmt;
pub mod forms;
pub mod gate;
pub mod git;
pub mod handles;
pub mod jobs;
mod lookup;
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
pub mod syntax;
pub mod terms;
pub mod valid_time;
pub mod write_guard;

/// The OWL 2 axiom model, mappings and profile checks (spec F21), which
/// [`Dataset::ontology`] reads datasets with.
#[cfg(feature = "ontology")]
pub use sparkles_owl as owl;

pub use catalog::{Catalog, CatalogOptions};
pub use cursor::{BoundedCursor, CursorLimits, CursorStep, Detached, DetachedRow};
pub use dataset::{
    ConstructedDataset, ConstructedGraph, ConstructedQuadIter, Dataset, DatasetOptions, GraphView,
    QuadIter, Solution, Solutions, SolutionsIter, Transaction,
};
#[cfg(feature = "backup")]
pub use handles::Backups;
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
