//! Incremental view maintenance: one core for materialized views and live queries
//! (spec F13).
//!
//! A query is compiled ([`compile`]) to a circuit of operators over Z-sets, multisets of
//! id rows with signed weights ([`zset`]). Each commit's net changes enter the circuit
//! as a Z-set of quads ([`circuit::DeltaSet`], read through
//! [`Store::commit_deltas`](sparkles_core::store::Store::commit_deltas)), and the circuit
//! produces the change of its result. The [`runtime`] runs the passes of a dataset's
//! circuits after every commit, shares one circuit between the views and live queries
//! that ask the same question with the same access, keeps the [`views`] defined in the
//! dataset, and checkpoints their state ([`persist`]).

#[cfg(test)]
pub(crate) mod test_alloc;

pub(crate) use sparkles_core::view_contract::budget;
pub use sparkles_core::view_contract::{graphs, persist, terms, views, zset};

pub mod circuit;
pub mod compile;
pub mod fixpoint;
pub mod footprint;
pub mod inference;
pub mod internal;
pub mod live;
pub mod ops;
pub mod pass;
pub mod prov;
pub(crate) mod published;
pub mod runtime;

#[cfg(test)]
mod budget_tests;
#[cfg(test)]
mod commit_view_tests;
#[cfg(test)]
mod definition_tests;
#[cfg(test)]
mod fixpoint_tests;
#[cfg(test)]
mod r#gen;
#[cfg(test)]
mod graph_view_tests;
#[cfg(test)]
mod internal_tests;
#[cfg(test)]
mod ordered_runtime_tests;
#[cfg(test)]
mod prov_tests;
#[cfg(test)]
mod runtime_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod view_auth_tests;
#[cfg(test)]
mod window_tests;

pub use circuit::{Circuit, DeltaSet};
pub use compile::{Compiled, Kind, compile};
pub use inference::Inference;
pub use internal::{AnnotatedRows, Counts, InternalAccess, InternalRows, InternalSpec, Sink};
pub use live::{LiveEvent, LiveOptions, LiveQuery, LiveRow};
pub use ops::{Mode, PlanNode};
pub use prov::{Absence, Annotation, Atom, FactKey, Provenance, Witness};
pub use runtime::{
    Host, InternalCircuit, OpenHost, Runtime, RuntimeOptions, RuntimeStats, ViewAccessEvent,
    ViewAllow, ViewAuthStats, ViewBuild, ViewDecision, ViewOp, ViewPool, WorkerPause,
};
pub use sparkles_core::view_contract::{VIEW_NS, VIEW_READ, error};
pub use views::{Maintenance, OnFailure, ViewDef, ViewInfo, ViewState};
