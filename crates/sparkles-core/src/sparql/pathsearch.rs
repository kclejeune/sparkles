//! Path search: paths as solutions (spec F07).
//!
//! ```sparql
//! PREFIX path: <urn:x-sparkles:path#>
//! SERVICE path:search {
//!   [] path:source ?a ; path:target ?b ; path:predicate foaf:knows ;
//!      path:algorithm path:allShortest ; path:maxLength 6 ;
//!      path:pathIndex ?path ; path:edgeIndex ?i ;
//!      path:edgeSubject ?s ; path:edgePredicate ?p ; path:edgeObject ?o .
//! }
//! ```
//!
//! The call is planned as a `PathSearch` leaf. When its source or target is a variable
//! the leaf reads the rest of its join group (child 0) and extends each of its rows with
//! the paths of that row's (source, target) pair. Paths are simple: no node repeats,
//! except that the last node may be the first (a cycle). Edges are read from the
//! permutations directly: `PSO`/`POS` per predicate, or `SPO`/`OSP` for every predicate.
//! A predicate can have a direction of its own, as in `path:predicate (ex:p
//! path:backward)`. Edges can instead come from a nested pattern in the block, whose
//! solutions bind `path:start` and `path:end` (the leaf's last child).
//! `path:excludePredicate` drops the triples of some predicates from the edges of every
//! predicate as they are read, and `path:maxDegree` keeps a search from expanding a node
//! with more edges in the call's direction than the limit, unless it is the search's root,
//! so no path passes through such a hub (spec U09 Phase 1, F07 §4.9). The degree comes
//! from the index's counts of the node's ranges when every quad of the store is in the
//! active graph, and otherwise from reading the node's edges up to one past the limit.
//!
//! The searches: bidirectional breadth-first search for one unweighted pair, one
//! breadth-first search per source (or per target) for several or unbound ends,
//! Dijkstra's algorithm with weights (from both ends for one pair and for Yen's spurs,
//! and Pareto-pruned over `(node, length)` pairs when `path:maxLength` is set), and a
//! depth-first enumeration pruned by the distance to the targets for all paths.

mod backend;
mod bfs;
mod bounded;
mod charged;
mod context;
mod dijkstra;
mod engine;
mod jobs;
mod plan;
mod reader;
mod reverse;
mod types;

use super::plan::{GraphFilter, PathEnd};
use super::table::VarId;
use crate::error::Error;
use spargebra::term::NamedNodePattern;

pub(crate) use charged::ChargedPatternEdges;
pub use engine::run;
pub(super) use plan::{attach, list_items, path_search_leaf, split_block};
pub(crate) use reader::Reader;

use charged::{
    ByteCharge, ChargedBoundedTree, ChargedTree, HbMap, HbSet, NoopCharge, TreePathIter,
    hb_growth_for_one, insert_hb_map, insert_hb_set, map_bytes, pareto_insert_charged,
    push_hb_map_vec, push_heap, push_vec, retain_hb_map_checked, scan_lane_charged,
    scan_lane_eager, set_bytes, sort_checked_by_key, sort_dedup_u64_checked, vec_bytes,
    without_loops_charged,
};
use context::{BidiWeightedOutcome, SearchContext};
use jobs::{
    ActiveJob, AllPathsJob, BidiUnweightedJob, BidiWeightedAllJob, BoundedShortestJob,
    TreeStreamJob, YenJob,
};
use reverse::{ReverseAlternatives, ReverseAncestry, ReverseHopTree};
use types::{
    Bans, BoundedHeap, BoundedTreeOutcome, Budget, Cost, Count, DegreeCount, Edge, Found, Lane,
    Neighbours, Parent, PatternEdges, PrefixCost, Side, SpurPath, Step, bounded_weights_too_wide,
    degree_count, join_halves, opt_cost_add, opt_cost_min, pareto_best_within, pareto_locate,
    reconstruct_bounded, reconstruct_bounded_pair, reconstruct_bounded_raw, without_loops,
};

#[cfg(test)]
use super::ctx::Ctx;
#[cfg(test)]
use super::table::Table;
#[cfg(test)]
use crate::error::Result;
#[cfg(test)]
use crate::id::Id;
#[cfg(test)]
use crate::index::{Perm, pad};
#[cfg(test)]
use crate::store::Chunk;
#[cfg(test)]
use context::lookup_weight_charged;
#[cfg(test)]
use engine::Engine;
#[cfg(test)]
use jobs::ban_yen_prefix_edges;
#[cfg(test)]
use oxrdf::Term;
#[cfg(test)]
use reader::{copy_slice_checked, fill_undef_checked, push_row_checked};
#[cfg(test)]
use rustc_hash::FxHashMap;
#[cfg(test)]
use std::cell::Cell;
#[cfg(test)]
use types::{Prune, Tree, pareto_insert};

/// The namespace of the parameters (`PREFIX path: <urn:x-sparkles:path#>`).
pub const NS: &str = "urn:x-sparkles:path#";
/// The SERVICE IRI of a path search.
pub const SEARCH: &str = "urn:x-sparkles:path#search";
const RDF_REIFIES: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies";
/// The nodes one search may visit without `path:maxVisited`.
pub const DEFAULT_MAX_VISITED: u64 = 10_000_000;
/// The id that stands for the source as the last node of a cycle (or for the target as
/// the first node of one, in a backward search). No stored id is all ones.
const VIRT: u64 = u64::MAX;
/// A frontier at least `rows / SWEEP_RATIO` long is expanded by one pass over the
/// predicate's rows instead of one seek per node (as in the transitive path operator).
const SWEEP_RATIO: u64 = 512;
/// Estimated bytes per visited node (map entry and parent) and per cached neighbour.
const NODE_BYTES: u64 = 48;
const STEP_BYTES: u64 = 24;
/// Estimated bytes per entry of the settling-order map `path:allShortest` builds, a
/// `u64` key and a `u32` rank padded to 16 bytes, with the table's control byte and
/// room to grow.
const RANK_BYTES: u64 = 32;
/// The ratio of the largest to the smallest positive weight up to which the search for
/// every cheapest path from both ends adds costs exactly.
const WIDE_WEIGHTS: f64 = (1u64 << 28) as f64;
/// Estimated bytes per node whose degree `path:maxDegree` checked (a map entry).
const HUB_BYTES: u64 = 16;

/// Whether a SERVICE name is the path search.
pub fn is_search(name: &NamedNodePattern) -> bool {
    matches!(name, NamedNodePattern::NamedNode(n) if n.as_str() == SEARCH)
}

/// Only a path traversal's own visit cap is recoverable by a composing caller.
pub fn is_visit_limit(error: &Error) -> bool {
    matches!(error, Error::Component(c) if c.component == "path:search" && c.code == "visit-limit")
}

fn visit_limit(max: u64, typed: bool) -> Error {
    let message = format!(
        "a search visited more than {max} nodes; raise path:maxVisited, lower path:maxLength or add predicates"
    );
    if typed {
        Error::Component(Box::new(crate::error::ComponentError::new(
            "path:search",
            "visit-limit",
            message,
        )))
    } else {
        bad(message)
    }
}

fn bad(m: impl std::fmt::Display) -> Error {
    Error::invalid(format!("path:search: {m}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    Shortest,
    AllShortest,
    KShortest,
    All,
}

impl Algorithm {
    fn name(self) -> &'static str {
        match self {
            Algorithm::Shortest => "shortest",
            Algorithm::AllShortest => "allShortest",
            Algorithm::KShortest => "kShortest",
            Algorithm::All => "all",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Backward,
    Both,
}

/// A planned path search.
#[derive(Clone, Debug)]
pub struct PathSearchSpec {
    pub algorithm: Algorithm,
    pub source: PathEnd,
    pub target: PathEnd,
    /// predicate ids; `None` means every predicate (an empty list: no edges)
    pub predicates: Option<Vec<u64>>,
    /// the direction of each predicate of `predicates` (in the same order)
    pub directions: Vec<Direction>,
    /// the direction of every predicate, and of the edges of a nested pattern
    pub direction: Direction,
    /// predicate ids whose triples are not edges (`path:excludePredicate`), sorted; only
    /// with every predicate
    pub exclude: Vec<u64>,
    /// a node whose degree in the call's direction is above this is not expanded, unless
    /// it is the root of a search (`path:maxDegree`)
    pub max_degree: Option<u64>,
    /// edges from a nested pattern (the leaf's last child): the variables of an edge's
    /// start and end
    pub edge_pattern: Option<(VarId, VarId)>,
    pub min_len: u32,
    pub max_len: Option<u32>,
    /// paths per pair in `kShortest`
    pub k: usize,
    /// paths of the whole call
    pub limit: Option<usize>,
    pub max_visited: u64,
    /// the weight property: `Some(None)` when the store does not have it
    pub weight: Option<Option<u64>>,
    pub default_weight: f64,
    /// `rdf:reifies`, if the store has it
    pub reifies: Option<u64>,
    pub path_index: Option<VarId>,
    pub edge_index: Option<VarId>,
    pub edge_s: Option<VarId>,
    pub edge_p: Option<VarId>,
    pub edge_o: Option<VarId>,
    /// the edge as a triple term `<<( s p o )>>`
    pub edge: Option<VarId>,
    pub length: Option<VarId>,
    pub cost: Option<VarId>,
    pub graph: GraphFilter,
}

impl PathSearchSpec {
    /// Whether the search reads the rest of its group: a variable source or target.
    pub fn needs_input(&self) -> bool {
        matches!(self.source, PathEnd::Var(_)) || matches!(self.target, PathEnd::Var(_))
    }

    /// One row per edge (an edge variable is asked for), else one row per path.
    fn per_edge(&self) -> bool {
        self.edge_index.is_some()
            || self.edge_s.is_some()
            || self.edge_p.is_some()
            || self.edge_o.is_some()
            || self.edge.is_some()
    }

    fn weighted(&self) -> bool {
        self.weight.is_some()
    }

    fn fixed_weight(&self) -> Option<f64> {
        match (self.weight, self.reifies) {
            (None, _) => Some(1.0),
            (Some(Some(_)), Some(_)) => None,
            _ => Some(self.default_weight),
        }
    }

    fn track_reverse_wide(&self, forward: bool, max_len: u32) -> bool {
        // Equal weights have a ratio of one. Leave headroom for the overflow check
        // when a fixed weight is large enough to approach the limit of Cost.
        !forward
            && max_len > 1
            && self
                .fixed_weight()
                .is_none_or(|w| w > (f64::MAX / 2.0) / f64::from(max_len))
    }
}

/// Whether a path search runs as a resumable cursor reader (items 829, 1122 and 1123):
/// every path search without `path:limit` streams its matching paths under the memory
/// budget, with optional group input and optional nested edge patterns admitted up front.
pub(crate) fn stream_eligible(spec: &PathSearchSpec) -> bool {
    spec.limit.is_none()
}

#[doc(hidden)]
#[cfg(any(test, feature = "failpoints"))]
pub mod test_hooks {
    #[cfg(test)]
    use std::cell::Cell;
    use std::cell::RefCell;

    thread_local! {
        static ON_TRAVERSAL_POLL: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
        #[cfg(test)]
        static ON_PRUNE_POLL: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
        #[cfg(test)]
        pub(super) static REVERSE_WALK_ENQUEUES: Cell<usize> = const { Cell::new(0) };
        #[cfg(test)]
        pub(super) static REVERSE_ANCESTRY_BUILDS: Cell<usize> = const { Cell::new(0) };
        #[cfg(test)]
        pub(super) static REVERSE_BOUND_SLOTS: Cell<usize> = const { Cell::new(0) };
        #[cfg(test)]
        pub(super) static REVERSE_SUFFIX_STEPS: Cell<usize> = const { Cell::new(0) };
    }

    /// Restores the thread-local traversal poll hook when dropped.
    pub struct TraversalPollGuard;

    impl Drop for TraversalPollGuard {
        fn drop(&mut self) {
            ON_TRAVERSAL_POLL.with(|slot| {
                *slot.borrow_mut() = None;
            });
        }
    }

    /// Register a callback invoked right before `ctx.check()` at traversal checkpoints.
    #[must_use]
    pub fn on_traversal_poll(f: impl FnMut() + 'static) -> TraversalPollGuard {
        ON_TRAVERSAL_POLL.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(f));
        });
        TraversalPollGuard
    }

    pub(super) fn fire_traversal_poll() {
        ON_TRAVERSAL_POLL.with(|slot| {
            if let Some(f) = slot.borrow_mut().as_mut() {
                f();
            }
        });
    }

    #[cfg(test)]
    pub(super) struct PrunePollGuard;

    #[cfg(test)]
    impl Drop for PrunePollGuard {
        fn drop(&mut self) {
            ON_PRUNE_POLL.with(|slot| {
                *slot.borrow_mut() = None;
            });
        }
    }

    #[cfg(test)]
    #[must_use]
    pub(super) fn on_prune_poll(f: impl FnMut() + 'static) -> PrunePollGuard {
        ON_PRUNE_POLL.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(f));
        });
        PrunePollGuard
    }

    #[cfg(test)]
    pub(super) fn fire_prune_poll() {
        ON_PRUNE_POLL.with(|slot| {
            if let Some(f) = slot.borrow_mut().as_mut() {
                f();
            }
        });
    }
}

#[cfg(test)]
#[path = "pathsearch_tests.rs"]
mod tree_tests;
