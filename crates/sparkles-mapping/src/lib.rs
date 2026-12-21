//! Tabular (CSV/TSV/CSVW/CONSTRUCT-template) and R2RML/RML/YARRRML mapping engine,
//! plus the per-dataset `mappings.json` catalog.

pub(crate) mod io;
pub mod mapping;
pub mod stored_mappings;
pub mod tabular;

pub use sparkles_core::{Budget, BudgetKind, Error, Result};
