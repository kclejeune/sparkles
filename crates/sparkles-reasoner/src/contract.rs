//! Unified maintained derivation contract for incremental reasoning, fixed-point
//! maintenance, SHACL-AF rules, demand tables, and pinned maintained analyses
//! (roadmap items 17, 456, 836, 837, 340, 18, 19, 416, 417, 958).
//!
//! This module defines one typed surface covering:
//! - **Derivation state and epoch identity** ([`DerivationEpoch`], [`ProgramIdentity`],
//!   [`DerivationStateId`], [`DerivationFreshness`]) backed by F13's shared
//!   [`Footprint`](sparkles_core::incr::footprint::Footprint).
//! - **Delta and edit input** ([`DeltaSource`], [`TermTripleDelta`], [`IdTripleDelta`],
//!   [`DeltaSummary`], and signed Z-set emission).
//! - **Incremental maintenance vs. bounded full-recomputation fallback**
//!   ([`MaintenanceMode`], [`FallbackReason`], [`FallbackRefused`]).
//! - **Memory and work budget controls and reporting** ([`DerivationLimits`],
//!   [`BudgetReport`]).
//! - **Exact parity-verification hook** ([`ParityMode`], [`ParityLimits`],
//!   [`ParityConfig`], [`ParityReport`], [`ParityMismatch`], [`ParityViolation`],
//!   [`verify_triple_set_parity`], [`verify_rdf_graph_parity`], [`verify_store_parity`]).
//!
//! The first vertical slice wires [`ReasonerMaintainer`] directly into the reasoner's
//! exact-mode `FixedPoint<TierProgram>` materialization path (with atomic pre-commit
//! parity verification and rollback-safe cache handling) and provides
//! [`RuleProgramMaintainer`] for staged, rollback-safe derivation-record maintenance over
//! `FixedPoint<RuleProgram>`.

use crate::budget::{Budget, Held};
use crate::fixpoint::{self, Record, RuleCx, RuleProgram, RuleRunGuard, StoreBudgetTracker};
use crate::inputs::{GraphRef, Inputs, Resolved};
use crate::parser::Rule;
use crate::{
    Cache, DEFAULT_MAX_INFERRED, Extras, INFERRED_GRAPH, InspectFn, Method, Profile, ProgressFn,
    ReasonOptions, ReasonReport, ReasoningPool, WitnessReport,
};
use oxrdf::{BlankNode, GraphName, NamedNode, NamedOrBlankNode, Quad, Term, Triple};
use sparkles_core::id::{Id, Tag};
use sparkles_core::incr::DeltaSet;
use sparkles_core::incr::fixpoint::FixedPoint;
use sparkles_core::incr::footprint::{Entry as FootprintEntry, FGraph, Footprint};
use sparkles_core::incr::prov::Provenance;
use sparkles_core::index::Perm;
use sparkles_core::store::{Snapshot, Store, StoreOptions};
use sparkles_core::task::Control;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

// ------------------------------------------------ epoch & state identity ----

/// Exact store epoch that a derivation read or produced.
///
/// Captures dataset family identity, branch identity, commit sequence, storage generation
/// identity, delta vocabulary size, and default-graph union mode so sibling branches,
/// generation switches, and dataset clones are never confused with same-branch
/// incremental steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DerivationEpoch {
    /// Dataset family identity (distinguishes clones and distinct datasets).
    pub dataset_id: uuid::Uuid,
    /// Branch identity within the dataset family (`Store::branch_id()`).
    pub branch_id: uuid::Uuid,
    /// Commit sequence number of the snapshot.
    pub commit: u64,
    /// Storage generation identity (`Snapshot::generation.uid`).
    pub generation_uid: u64,
    /// Delta-vocabulary length visible at this snapshot.
    pub dvocab_len: u64,
    /// Whether the default graph is the union of named graphs at this snapshot.
    pub union_default_graph: bool,
}

impl DerivationEpoch {
    /// Capture the epoch of `snap` belonging to `store`.
    pub fn from_store(store: &Store, snap: &Snapshot) -> DerivationEpoch {
        DerivationEpoch::from_snapshot(snap, store.branch_id())
    }

    /// Capture the epoch of `snap` with explicit `branch_id`.
    pub fn from_snapshot(snap: &Snapshot, branch_id: uuid::Uuid) -> DerivationEpoch {
        DerivationEpoch {
            dataset_id: snap.dataset_id,
            branch_id,
            commit: snap.commit,
            generation_uid: snap.generation.uid,
            dvocab_len: snap.dvocab_len,
            union_default_graph: snap.union_default_graph,
        }
    }

    /// Whether `self` and `other` belong to the same dataset, branch, and storage generation.
    pub fn same_generation(&self, other: &DerivationEpoch) -> bool {
        self.dataset_id == other.dataset_id
            && self.branch_id == other.branch_id
            && self.generation_uid == other.generation_uid
    }

    /// Whether `self` is at or after `prior` on the same dataset and branch.
    pub fn is_at_or_after(&self, prior: &DerivationEpoch) -> bool {
        self.dataset_id == prior.dataset_id
            && self.branch_id == prior.branch_id
            && self.commit >= prior.commit
    }
}

/// Which maintained derivation engine produced a state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DerivationKind {
    /// Forward-chaining rule materialization (`INFERRED_GRAPH`, items 456 / 837 / 836).
    RuleMaterialization,
    /// SHACL Advanced Features / SPIN rule materialization (items 838 / 958).
    ShaclAf,
    /// Query-time demand derivation tables (item 19).
    DemandTable,
    /// Incremental view or fixed-point circuit (items 17 / 417).
    ViewCircuit,
    /// Pinned maintained analysis run (item 340 / F22).
    PinnedAnalysis,
}

impl DerivationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DerivationKind::RuleMaterialization => "rule-materialization",
            DerivationKind::ShaclAf => "shacl-af",
            DerivationKind::DemandTable => "demand-table",
            DerivationKind::ViewCircuit => "view-circuit",
            DerivationKind::PinnedAnalysis => "pinned-analysis",
        }
    }
}

/// How derivation provenance is maintained alongside facts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ProvenanceMode {
    /// Exact mode without per-fact derivation records or witness sets (item 837).
    #[default]
    None,
    /// One well-founded derivation record per derived fact (items 417 / 836).
    DerivationRecord,
    /// Bounded antichain of minimal input-quad supports per derived fact (items 416 / 18).
    BoundedWitnesses { max_witnesses: usize },
}

impl ProvenanceMode {
    /// Convert to the `ReasonOptions::witnesses` bound when bounded witnesses are requested.
    pub fn max_witnesses(self) -> Option<usize> {
        match self {
            ProvenanceMode::BoundedWitnesses { max_witnesses } => Some(max_witnesses),
            ProvenanceMode::None | ProvenanceMode::DerivationRecord => None,
        }
    }
}

/// Identity of the rules, configuration, and input selection that define a derivation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramIdentity {
    pub kind: DerivationKind,
    /// Profile or executor identifier (for example `"rdfs"`, `"owl-rl"`, `"rules"`).
    pub profile: String,
    /// Content digest of rules, extras, and switches that determine output.
    pub program_digest: u64,
    /// Provenance maintenance mode.
    pub provenance: ProvenanceMode,
    /// Canonical sorted input graphs read by the derivation.
    pub inputs: Vec<GraphRef>,
    /// Additional watched graphs (such as SHACL shapes graphs or unresolved imports).
    pub also_read: Vec<GraphRef>,
}

/// Complete identity of a maintained derivation state at an exact epoch.
#[derive(Clone, Debug)]
pub struct DerivationStateId {
    pub epoch: DerivationEpoch,
    pub program: ProgramIdentity,
    /// Conservative read footprint over F13's shared [`Footprint`] type.
    pub read_footprint: Footprint,
}

impl DerivationStateId {
    /// Check whether a prior derivation state (`self`) is structurally eligible to be
    /// maintained incrementally into `target`.
    pub fn compatible_with(&self, target: &DerivationStateId) -> Result<(), FallbackReason> {
        if self.epoch.dataset_id != target.epoch.dataset_id
            || self.epoch.branch_id != target.epoch.branch_id
        {
            return Err(FallbackReason::DatasetMismatch);
        }
        if self.epoch.commit > target.epoch.commit {
            return Err(FallbackReason::EpochMovedBackwards {
                since: self.epoch.commit,
                head: target.epoch.commit,
            });
        }
        if self.program.kind != target.program.kind
            || self.program.profile != target.program.profile
            || self.program.program_digest != target.program.program_digest
            || self.program.provenance != target.program.provenance
        {
            return Err(FallbackReason::ProgramChanged);
        }
        if self.epoch.union_default_graph != target.epoch.union_default_graph
            || self.program.inputs != target.program.inputs
            || self.program.also_read != target.program.also_read
        {
            return Err(FallbackReason::InputsChanged);
        }
        Ok(())
    }
}

/// Freshness of a maintained derivation relative to a target snapshot (F22 §3 / C08).
///
/// Freshness is distinct from execution mode: a state remains `Current` across commits
/// whose changes are proved disjoint from its conservative read footprint, becomes
/// `Stale` when changes intersect its footprint or policy/program settings change, and
/// becomes `Unknown` whenever a history gap or unverified generation boundary prevents
/// verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DerivationFreshness {
    Current,
    Stale,
    Unknown,
}

impl DerivationFreshness {
    pub fn as_str(self) -> &'static str {
        match self {
            DerivationFreshness::Current => "current",
            DerivationFreshness::Stale => "stale",
            DerivationFreshness::Unknown => "unknown",
        }
    }
}

/// Build an F13 [`Footprint`] covering every watched graph of a resolved reasoner input
/// set (input graphs, `also_read` graphs such as SHACL shapes, and unresolved imports).
pub fn footprint_for_resolved(resolved: &Resolved) -> Footprint {
    let mut fp = Footprint::default();
    for g in resolved.watched() {
        let fg = match g {
            GraphRef::Default => FGraph::Default,
            GraphRef::Named(iri) => FGraph::Graph(Term::NamedNode(NamedNode::new_unchecked(iri))),
        };
        fp.add(FootprintEntry {
            g: fg,
            s: None,
            p: None,
            o: None,
        });
    }
    fp
}

/// Check whether the commits between `state.epoch` and `target` actually intersected
/// `state.read_footprint`.
///
/// Returns `None` whenever no same-branch, same-generation forward delta could be
/// checked (dataset or branch mismatch, backwards commit, union-policy change, generation
/// switch, or incomplete history delta), so callers never report a definite intersection
/// result without having checked a delta.
pub fn evaluate_footprint_intersection(
    store: &Store,
    state: &DerivationStateId,
    target: &Snapshot,
) -> Option<bool> {
    if target.dataset_id != state.epoch.dataset_id
        || store.branch_id() != state.epoch.branch_id
        || target.commit < state.epoch.commit
        || target.union_default_graph != state.epoch.union_default_graph
        || target.generation.uid != state.epoch.generation_uid
    {
        return None;
    }
    if target.commit == state.epoch.commit {
        return Some(false);
    }
    let delta = DeltaSet::read(store, state.epoch.commit, &Control::none());
    if !delta.complete
        || delta.snapshot.commit != target.commit
        || delta.snapshot.generation.uid != target.generation.uid
    {
        return None;
    }
    let resolved = state.read_footprint.resolve(&delta.snapshot);
    Some(resolved.touches(delta.added.iter().chain(&delta.removed)))
}

/// Evaluate freshness of `state` against `target` using `state.read_footprint` and
/// `DeltaSet::read`. Never advances freshness across an unexamined history gap or
/// storage generation switch.
pub fn evaluate_freshness(
    store: &Store,
    state: &DerivationStateId,
    target: &Snapshot,
) -> DerivationFreshness {
    if target.dataset_id != state.epoch.dataset_id
        || store.branch_id() != state.epoch.branch_id
        || target.commit < state.epoch.commit
        || target.union_default_graph != state.epoch.union_default_graph
    {
        return DerivationFreshness::Stale;
    }
    if target.generation.uid != state.epoch.generation_uid {
        return DerivationFreshness::Unknown;
    }
    match evaluate_footprint_intersection(store, state, target) {
        Some(true) => DerivationFreshness::Stale,
        Some(false) => DerivationFreshness::Current,
        None => DerivationFreshness::Unknown,
    }
}

// --------------------------------------------------- delta & edit input ----

/// How the input delta between a prior epoch and the target epoch was obtained.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DeltaSource {
    /// No prior commit was compared (initial or forced full recomputation).
    #[default]
    None,
    /// Read directly as snapshot IDs from the same-generation commit log (`Store::changed_ids`).
    CommitLogIds,
    /// Read as RDF quads via `Store::diff` and resolved into target snapshot IDs.
    CommitDiffQuads,
    /// Computed from in-memory kept snapshot deltas without taking the diff lock.
    SnapshotDeltas,
    /// Supplied directly by the caller or replay fixture.
    ExplicitEdits,
    /// Delta could not be computed (history gap, branch/dataset mismatch, generation jump,
    /// commit race, or unsupported diff).
    Unavailable { reason: String },
}

impl DeltaSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            DeltaSource::None => "none",
            DeltaSource::CommitLogIds => "commit-log-ids",
            DeltaSource::CommitDiffQuads => "commit-diff-quads",
            DeltaSource::SnapshotDeltas => "snapshot-deltas",
            DeltaSource::ExplicitEdits => "explicit-edits",
            DeltaSource::Unavailable { .. } => "unavailable",
        }
    }
}

/// Generation-independent RDF triple edit delta for explicit replay, manifests, and
/// differential tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TermTripleDelta {
    pub added: Vec<Triple>,
    pub removed: Vec<Triple>,
}

impl TermTripleDelta {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }

    /// Apply this edit delta to `graph` of `store` in one write transaction.
    ///
    /// Removal terms — including existing stored blank nodes decoded from `store` — are
    /// resolved against the locked pre-edit snapshot without minting fresh blank-node
    /// IDs, and any existing stored blank node referenced in `removed` or `added` keeps
    /// its stored blank-node identity so remove-and-replace edits stay coherent.
    pub fn apply_to_graph(
        &self,
        store: &Store,
        graph: &GraphRef,
    ) -> anyhow::Result<sparkles_core::commit::Receipt> {
        let graph_name = match graph {
            GraphRef::Default => GraphName::DefaultGraph,
            GraphRef::Named(iri) => GraphName::NamedNode(NamedNode::new_unchecked(iri.as_str())),
        };
        let mut txn = store.write();
        let snap = txn.base().clone();
        let mut labels: HashMap<String, Id> = HashMap::new();

        let graph_id = match graph {
            GraphRef::Default => Some(Id::DEFAULT_GRAPH),
            GraphRef::Named(iri) => snap.lookup_iri(iri.as_str()),
        };

        for t in &self.removed {
            let s_term: Term = t.subject.clone().into();
            let p_term: Term = t.predicate.clone().into();
            let s_id = snap.lookup_term(&s_term);
            let p_id = snap.lookup_term(&p_term);
            let o_id = snap.lookup_term(&t.object);
            if let Some(id) = s_id
                && let Term::BlankNode(b) = &s_term
                && txn.bnode_allocated(id)
            {
                labels.entry(b.as_str().to_string()).or_insert(id);
            }
            if let Some(id) = o_id
                && let Term::BlankNode(b) = &t.object
                && txn.bnode_allocated(id)
            {
                labels.entry(b.as_str().to_string()).or_insert(id);
            }
            if let (Some(s), Some(p), Some(o), Some(g)) = (s_id, p_id, o_id, graph_id) {
                txn.delete([s, p, o, g])?;
            }
        }

        for t in &self.added {
            // Preserve existing stored blank nodes if referenced directly in `added`.
            if let NamedOrBlankNode::BlankNode(b) = &t.subject
                && !labels.contains_key(b.as_str())
                && let Some(id) = snap.lookup_term(&Term::BlankNode(b.clone()))
                && txn.bnode_allocated(id)
            {
                labels.insert(b.as_str().to_string(), id);
            }
            if let Term::BlankNode(b) = &t.object
                && !labels.contains_key(b.as_str())
                && let Some(id) = snap.lookup_term(&Term::BlankNode(b.clone()))
                && txn.bnode_allocated(id)
            {
                labels.insert(b.as_str().to_string(), id);
            }
            let q = Quad::new(
                t.subject.clone(),
                t.predicate.clone(),
                t.object.clone(),
                graph_name.clone(),
            );
            let encoded = txn.encode_quad(&q, &mut labels)?;
            txn.insert(encoded)?;
        }
        Ok(txn.commit()?)
    }
}

/// Snapshot-ID-level triple delta for zero-copy maintenance steps within one generation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IdTripleDelta {
    pub base_added: Vec<[u64; 3]>,
    pub base_removed: Vec<[u64; 3]>,
    pub base_moved: Vec<[u64; 3]>,
    pub inferred_added: Vec<[u64; 3]>,
    pub inferred_removed: Vec<[u64; 3]>,
}

/// Summary of the input and derived changes processed by one maintenance step.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeltaSummary {
    pub from_commit: Option<u64>,
    pub to_commit: u64,
    pub source: DeltaSource,
    pub base_added: u64,
    pub base_removed: u64,
    pub base_moved: u64,
    pub derived_added: u64,
    pub derived_removed: u64,
    /// When a same-branch, same-generation delta was checked against the derivation's
    /// [`Footprint`], whether the input delta intersected the footprint. `None` when no
    /// delta intersection check was performed.
    pub touches_footprint: Option<bool>,
}

// ------------------------------- maintenance mode, fallback & budgets ----

/// Execution policy for a maintained derivation step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MaintenanceMode {
    /// Attempt incremental maintenance; drop scratch state and fall back to bounded full
    /// recomputation on any blocker, missing prior state, or work/memory bound overrun.
    #[default]
    IncrementalWithBoundedFallback,
    /// Skip incremental maintenance and execute bounded full recomputation against the
    /// pinned target epoch (F22 Phase 1 / item 340 initial execution model).
    PinnedFullRecompute,
    /// Require incremental execution and fail with [`FallbackRefused`] rather than
    /// falling back to full recomputation.
    IncrementalOnly,
}

impl MaintenanceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            MaintenanceMode::IncrementalWithBoundedFallback => "incremental-with-bounded-fallback",
            MaintenanceMode::PinnedFullRecompute => "pinned-full-recompute",
            MaintenanceMode::IncrementalOnly => "incremental-only",
        }
    }
}

/// Structured reason why a maintained derivation fell back to bounded full recomputation
/// (or refused to run incrementally under [`MaintenanceMode::IncrementalOnly`]).
///
/// [`Display`](fmt::Display) preserves the human-readable messages emitted in
/// [`ReasonReport::fallback`], while [`code`](Self::code) provides a stable
/// machine-readable identifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FallbackReason {
    /// No prior epoch was supplied for incremental maintenance.
    NoPriorEpoch,
    /// The target store commit moved backwards relative to the prior derivation epoch.
    EpochMovedBackwards { since: u64, head: u64 },
    /// The prior state belonged to a different dataset or sibling branch.
    DatasetMismatch,
    /// No prior closure state was kept in memory or saved on disk for the prior commit.
    NoPriorState { since: u64, detail: String },
    /// The change stream between the prior commit and the head could not be read.
    DeltaUnavailable { reason: String },
    /// The rules, vocabularies, provenance mode, or switches changed since the previous run.
    ProgramChanged,
    /// The resolved input graphs, watched graphs, or default-graph policy changed.
    InputsChanged,
    /// The selected profile does not yet support incremental maintenance.
    UnsupportedProfile { profile: String, detail: String },
    /// A rule construct blocks incremental maintenance (for example `noValue`, `makeTemp`,
    /// `makeSkolem`, blank-node head, or multi-stratum negation).
    RuleBlocker { detail: String },
    /// RDF list triples changed or were derived while the rules read lists.
    ListMutation { detail: String },
    /// Too large a fraction of explicit triples was deleted for incremental deletion to
    /// beat a full run.
    LargeDeletionRatio {
        removed: u64,
        explicit: u64,
        max_ratio_denom: u64,
    },
    /// Backward/forward deletion visited more rule instances than its work bound allows.
    VisitBoundExceeded { visited: u64, limit: u64 },
    /// Incremental maintenance held or needed more memory than its bound allows.
    MemoryBoundExceeded {
        held_bytes: usize,
        limit_bytes: usize,
    },
    /// Rebuilding omitted relation facts from a persisted closure is not possible.
    RelationRebuildBlocked { detail: String },
    /// A constant that was previously local entered the store vocabulary, invalidating
    /// local IDs in the kept fixed point.
    VocabularyRebased,
    /// The caller requested [`MaintenanceMode::PinnedFullRecompute`].
    ForcedFullRecompute,
    /// Another fallback reason.
    Other(String),
}

impl FallbackReason {
    /// Stable machine-readable fallback reason code.
    pub fn code(&self) -> &'static str {
        match self {
            FallbackReason::NoPriorEpoch => "no-prior-epoch",
            FallbackReason::EpochMovedBackwards { .. } => "epoch-moved-backwards",
            FallbackReason::DatasetMismatch => "dataset-mismatch",
            FallbackReason::NoPriorState { .. } => "no-prior-state",
            FallbackReason::DeltaUnavailable { .. } => "delta-unavailable",
            FallbackReason::ProgramChanged => "program-changed",
            FallbackReason::InputsChanged => "inputs-changed",
            FallbackReason::UnsupportedProfile { .. } => "unsupported-profile",
            FallbackReason::RuleBlocker { .. } => "rule-blocker",
            FallbackReason::ListMutation { .. } => "list-mutation",
            FallbackReason::LargeDeletionRatio { .. } => "large-deletion-ratio",
            FallbackReason::VisitBoundExceeded { .. } => "visit-bound-exceeded",
            FallbackReason::MemoryBoundExceeded { .. } => "memory-bound-exceeded",
            FallbackReason::RelationRebuildBlocked { .. } => "relation-rebuild-blocked",
            FallbackReason::VocabularyRebased => "vocabulary-rebased",
            FallbackReason::ForcedFullRecompute => "pinned-full-recompute",
            FallbackReason::Other(_) => "other",
        }
    }
}

impl fmt::Display for FallbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FallbackReason::NoPriorEpoch => {
                write!(f, "no prior derivation epoch is available")
            }
            FallbackReason::EpochMovedBackwards { .. } => {
                write!(f, "the store position moved backwards")
            }
            FallbackReason::DatasetMismatch => {
                write!(f, "the kept closure belongs to another dataset or branch")
            }
            FallbackReason::NoPriorState { detail, .. } => f.write_str(detail),
            FallbackReason::DeltaUnavailable { reason } => f.write_str(reason),
            FallbackReason::ProgramChanged => {
                write!(f, "the rules changed since the previous run")
            }
            FallbackReason::InputsChanged => {
                write!(f, "the input graphs changed since the previous run")
            }
            FallbackReason::UnsupportedProfile { detail, .. } => f.write_str(detail),
            FallbackReason::RuleBlocker { detail } => f.write_str(detail),
            FallbackReason::ListMutation { detail } => f.write_str(detail),
            FallbackReason::LargeDeletionRatio {
                removed, explicit, ..
            } => write!(
                f,
                "{removed} of {explicit} explicit triples were removed, more than a full run handles faster"
            ),
            FallbackReason::VisitBoundExceeded { limit, .. } => write!(
                f,
                "the deletion visited more than {limit} rule instances, {} for each fact of the closure, which costs more than a full run",
                crate::incremental::DEFAULT_VISITS_PER_FACT
            ),
            FallbackReason::MemoryBoundExceeded { limit_bytes, .. } => write!(
                f,
                "the deletion held more than {limit_bytes} bytes beside the closure, more than a full run holds"
            ),
            FallbackReason::RelationRebuildBlocked { detail } => f.write_str(detail),
            FallbackReason::VocabularyRebased => {
                write!(
                    f,
                    "a rule constant entered the store vocabulary since the previous run"
                )
            }
            FallbackReason::ForcedFullRecompute => {
                write!(f, "pinned full recomputation was requested")
            }
            FallbackReason::Other(s) => f.write_str(s),
        }
    }
}

/// Error returned under [`MaintenanceMode::IncrementalOnly`] when incremental maintenance
/// cannot proceed without falling back to full recomputation.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("incremental maintenance refused fallback ({code}): {reason}", code = .0.code(), reason = .0)]
pub struct FallbackRefused(pub FallbackReason);

/// Memory and work limits governing both incremental maintenance and bounded full
/// recomputation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DerivationLimits {
    /// Hard estimated heap memory limit in bytes (`None` sets no limit).
    pub max_memory_bytes: Option<usize>,
    /// Maximum number of derived facts allowed before failing.
    pub max_inferred: usize,
    /// Maximum number of semi-naive iterations allowed before failing.
    pub max_iterations: usize,
    /// Optional override of the deletion visit bound (default: `facts * 4` with a floor
    /// of `1 << 20`). Exceeding this bound triggers [`FallbackReason::VisitBoundExceeded`].
    pub max_deletion_visits: Option<u64>,
    /// Optional override of the deletion scratch memory bound beside the closure
    /// (default: `closure.heap_bytes().max(64 << 20)`). Exceeding this bound triggers
    /// [`FallbackReason::MemoryBoundExceeded`].
    pub max_deletion_held_bytes: Option<usize>,
    /// Denominator `D` for the pre-deletion ratio check (`removed * D > explicit` when
    /// `explicit >= large_deletion_min_explicit`). Defaults to `Some(20)` (5%). `None`
    /// disables the ratio pre-check.
    pub large_deletion_ratio_denom: Option<u64>,
    /// Minimum explicit triple count before the large-deletion ratio check applies.
    /// Defaults to `10_000`.
    pub large_deletion_min_explicit: u64,
}

impl Default for DerivationLimits {
    fn default() -> DerivationLimits {
        DerivationLimits {
            max_memory_bytes: None,
            max_inferred: DEFAULT_MAX_INFERRED,
            max_iterations: 10_000,
            max_deletion_visits: None,
            max_deletion_held_bytes: None,
            large_deletion_ratio_denom: Some(crate::LARGE_DELETION),
            large_deletion_min_explicit: 10_000,
        }
    }
}

/// Uniform memory and work budget report for a maintained derivation step.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BudgetReport {
    /// Peak estimated heap bytes held during the run (including attempted incremental work
    /// on fallback).
    pub peak_memory_bytes: u64,
    /// Configured hard memory limit in bytes, if any.
    pub memory_limit_bytes: Option<u64>,
    /// Rule instances visited by incremental deletion search and consequence steps.
    pub deletion_visits: u64,
    /// Effective deletion visit bound used, when incremental deletion ran.
    pub deletion_visit_limit: Option<u64>,
    /// Peak scratch memory held beside the closure during incremental deletion.
    pub deletion_peak_held_bytes: u64,
    /// Effective deletion scratch memory bound used, when incremental deletion ran.
    pub deletion_held_limit_bytes: Option<u64>,
    /// Derived facts whose alternative proofs were searched during incremental deletion.
    pub checked_facts: u64,
    /// Semi-naive iterations executed.
    pub iterations: usize,
    /// Base-tier index scans issued.
    pub base_scans: u64,
    /// Worker threads used during rule evaluation.
    pub threads: usize,
    /// Wall time spent in incremental deletion, in microseconds.
    pub delete_micros: u64,
    /// Wall time spent in incremental insertion, in microseconds.
    pub insert_micros: u64,
    /// Total wall time of the step, in milliseconds.
    pub total_millis: u64,
}

// ------------------------------------------ exact parity verification ----

/// Whether to verify a maintained step against an independent bounded full recomputation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ParityMode {
    /// Skip parity verification (default for production runs; zero overhead).
    #[default]
    Off,
    /// Run a bounded full recomputation over the exact locked input snapshot and compare
    /// the resulting derived RDF graph (up to fresh blank-node isomorphism, preserving
    /// input blank-node identities) and optional Z-set delta against the maintained output.
    CompareAgainstBoundedFull,
}

/// Resource and diagnostic bounds for the reference bounded full recomputation used by
/// parity verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParityLimits {
    pub max_memory_bytes: Option<usize>,
    pub max_inferred: usize,
    pub max_iterations: usize,
    /// Maximum number of differing triples captured per side in [`ParityMismatch`].
    pub max_diff_samples: usize,
}

impl Default for ParityLimits {
    fn default() -> ParityLimits {
        ParityLimits {
            max_memory_bytes: None,
            max_inferred: DEFAULT_MAX_INFERRED,
            max_iterations: 10_000,
            max_diff_samples: 16,
        }
    }
}

/// Bounded diagnostic describing a divergence between maintained output and bounded full
/// recomputation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParityMismatch {
    /// Sample of triples present in maintained output but absent from bounded full recomputation.
    pub extra_in_maintained: Vec<String>,
    /// Sample of triples present in bounded full recomputation but absent from maintained output.
    pub missing_from_maintained: Vec<String>,
    pub extra_count: usize,
    pub missing_count: usize,
    pub maintained_count: u64,
    pub reference_count: u64,
    pub reported_count: u64,
    /// True when the reported inferred count disagrees with the actual maintained triple set.
    pub count_mismatch: bool,
    /// Non-`None` when the emitted Z-set did not transition the pre-run inferred set into
    /// the post-run inferred set.
    pub zset_mismatch: Option<String>,
}

/// Outcome of an exact parity-verification check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParityReport {
    pub checked: bool,
    pub passed: bool,
    pub reference_epoch: DerivationEpoch,
    pub reference_budget: BudgetReport,
    pub mismatch: Option<ParityMismatch>,
    /// Non-`None` when blank-node graph isomorphism exceeded its search bound rather than
    /// proving equivalence or divergence.
    pub unsupported_reason: Option<String>,
}

/// Typed error returned when parity verification detects a divergence and
/// [`ParityConfig::fail_on_mismatch`] is enabled.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("maintained derivation parity check failed at commit {commit}: {summary}", commit = .report.reference_epoch.commit, summary = self.summary())]
pub struct ParityViolation {
    pub report: Box<ParityReport>,
}

impl ParityViolation {
    fn summary(&self) -> String {
        if let Some(u) = &self.report.unsupported_reason {
            return format!("unsupported parity comparison: {u}");
        }
        let Some(m) = &self.report.mismatch else {
            return "unspecified parity mismatch".into();
        };
        let mut parts = Vec::new();
        if m.extra_count > 0 || m.missing_count > 0 {
            parts.push(format!(
                "extra={} missing={} (maintained={} reference={})",
                m.extra_count, m.missing_count, m.maintained_count, m.reference_count
            ));
        }
        if m.count_mismatch {
            parts.push(format!(
                "reported count {} != maintained {}",
                m.reported_count, m.maintained_count
            ));
        }
        if let Some(z) = &m.zset_mismatch {
            parts.push(format!("zset: {z}"));
        }
        if parts.is_empty() {
            "mismatch".into()
        } else {
            parts.join("; ")
        }
    }
}

/// Observer callback invoked after each parity verification run (before committing on
/// [`ReasonerMaintainer`] and before publishing state on [`RuleProgramMaintainer`]).
pub type ParityHook = Arc<dyn Fn(&ParityReport) -> anyhow::Result<()> + Send + Sync>;

/// Configuration of the exact parity-verification hook.
#[derive(Clone)]
pub struct ParityConfig {
    pub mode: ParityMode,
    pub limits: ParityLimits,
    /// When `true` (default), a failed parity check returns [`ParityViolation`].
    pub fail_on_mismatch: bool,
    /// When `true` and an incremental run emits `inferred_zset`, verify that applying the
    /// Z-set to the pre-run derived set reproduces the post-run derived set exactly.
    pub verify_zset: bool,
    /// Optional observer callback invoked with every completed [`ParityReport`].
    pub hook: Option<ParityHook>,
}

impl Default for ParityConfig {
    fn default() -> ParityConfig {
        ParityConfig {
            mode: ParityMode::Off,
            limits: ParityLimits::default(),
            fail_on_mismatch: true,
            verify_zset: true,
            hook: None,
        }
    }
}

impl fmt::Debug for ParityConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParityConfig")
            .field("mode", &self.mode)
            .field("limits", &self.limits)
            .field("fail_on_mismatch", &self.fail_on_mismatch)
            .field("verify_zset", &self.verify_zset)
            .field("hook", &self.hook.as_ref().map(|_| "…"))
            .finish()
    }
}

impl ParityConfig {
    /// Enable exact parity verification against bounded full recomputation with default
    /// bounds and fail-fast mismatch reporting.
    pub fn compare_against_full() -> ParityConfig {
        ParityConfig {
            mode: ParityMode::CompareAgainstBoundedFull,
            ..ParityConfig::default()
        }
    }
}

/// Compare two canonical triple string sets and produce a bounded [`ParityReport`].
pub fn verify_triple_set_parity(
    maintained: &BTreeSet<String>,
    reference: &BTreeSet<String>,
    reported_count: u64,
    reference_epoch: DerivationEpoch,
    reference_budget: BudgetReport,
    max_diff_samples: usize,
    zset_mismatch: Option<String>,
) -> ParityReport {
    let mut extra_count = 0usize;
    let mut extra_in_maintained = Vec::new();
    for t in maintained.difference(reference) {
        extra_count += 1;
        if extra_in_maintained.len() < max_diff_samples {
            extra_in_maintained.push(t.clone());
        }
    }
    let mut missing_count = 0usize;
    let mut missing_from_maintained = Vec::new();
    for t in reference.difference(maintained) {
        missing_count += 1;
        if missing_from_maintained.len() < max_diff_samples {
            missing_from_maintained.push(t.clone());
        }
    }
    let maintained_count = maintained.len() as u64;
    let reference_count = reference.len() as u64;
    let count_mismatch = reported_count != maintained_count;
    let passed =
        extra_count == 0 && missing_count == 0 && !count_mismatch && zset_mismatch.is_none();
    let mismatch = (!passed).then_some(ParityMismatch {
        extra_in_maintained,
        missing_from_maintained,
        extra_count,
        missing_count,
        maintained_count,
        reference_count,
        reported_count,
        count_mismatch,
        zset_mismatch,
    });
    ParityReport {
        checked: true,
        passed,
        reference_epoch,
        reference_budget,
        mismatch,
        unsupported_reason: None,
    }
}

/// Outcome of comparing two blank-node-bearing RDF triple subgraphs for isomorphism.
enum BNodeIso {
    Isomorphic,
    NotIsomorphic,
    StepBoundExceeded,
}

const MAX_BNODE_ISO_STEPS: usize = 100_000;

fn triple_fresh_bnodes<'a>(
    t: &'a Triple,
    fixed_bnodes: &HashSet<BlankNode>,
) -> impl Iterator<Item = &'a BlankNode> {
    let s = match &t.subject {
        NamedOrBlankNode::BlankNode(b) if !fixed_bnodes.contains(b) => Some(b),
        _ => None,
    };
    let o = match &t.object {
        Term::BlankNode(b) if !fixed_bnodes.contains(b) => Some(b),
        _ => None,
    };
    s.into_iter().chain(o)
}

fn triple_has_fresh_bnode(t: &Triple, fixed_bnodes: &HashSet<BlankNode>) -> bool {
    triple_fresh_bnodes(t, fixed_bnodes).next().is_some()
}

/// Signature of a fresh blank node based only on ground (non-fresh) neighbours.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SigSlot {
    FreshSelf,
    FreshOther,
    Ground(String),
}

fn bnode_ground_signature(
    b: &BlankNode,
    triples: &[&Triple],
    fixed_bnodes: &HashSet<BlankNode>,
) -> Vec<(SigSlot, String, SigSlot)> {
    let mut sig = Vec::new();
    for t in triples {
        let s_slot = match &t.subject {
            NamedOrBlankNode::BlankNode(sb) if !fixed_bnodes.contains(sb) => {
                if sb == b {
                    SigSlot::FreshSelf
                } else {
                    SigSlot::FreshOther
                }
            }
            other => SigSlot::Ground(other.to_string()),
        };
        let o_slot = match &t.object {
            Term::BlankNode(ob) if !fixed_bnodes.contains(ob) => {
                if ob == b {
                    SigSlot::FreshSelf
                } else {
                    SigSlot::FreshOther
                }
            }
            other => SigSlot::Ground(other.to_string()),
        };
        if s_slot == SigSlot::FreshSelf || o_slot == SigSlot::FreshSelf {
            sig.push((s_slot, t.predicate.as_str().to_string(), o_slot));
        }
    }
    sig.sort();
    sig
}

fn map_triple(t: &Triple, mapping: &HashMap<&BlankNode, &BlankNode>) -> Option<Triple> {
    let s = match &t.subject {
        NamedOrBlankNode::BlankNode(b) => match mapping.get(b) {
            Some(mapped) => NamedOrBlankNode::BlankNode((*mapped).clone()),
            None => t.subject.clone(),
        },
        other => other.clone(),
    };
    let o = match &t.object {
        Term::BlankNode(b) => match mapping.get(b) {
            Some(mapped) => Term::BlankNode((*mapped).clone()),
            None => t.object.clone(),
        },
        other => other.clone(),
    };
    Some(Triple::new(s, t.predicate.clone(), o))
}

fn check_bnode_isomorphism(
    maintained: &[&Triple],
    reference: &[&Triple],
    fixed_bnodes: &HashSet<BlankNode>,
) -> BNodeIso {
    if maintained.is_empty() && reference.is_empty() {
        return BNodeIso::Isomorphic;
    }
    if maintained.len() != reference.len() {
        return BNodeIso::NotIsomorphic;
    }
    let m_nodes: Vec<&BlankNode> = {
        let mut s = HashSet::new();
        for t in maintained {
            for b in triple_fresh_bnodes(t, fixed_bnodes) {
                s.insert(b);
            }
        }
        let mut v: Vec<&BlankNode> = s.into_iter().collect();
        v.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        v
    };
    let r_nodes: Vec<&BlankNode> = {
        let mut s = HashSet::new();
        for t in reference {
            for b in triple_fresh_bnodes(t, fixed_bnodes) {
                s.insert(b);
            }
        }
        let mut v: Vec<&BlankNode> = s.into_iter().collect();
        v.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        v
    };
    if m_nodes.len() != r_nodes.len() {
        return BNodeIso::NotIsomorphic;
    }

    let mut r_by_sig: BTreeMap<Vec<(SigSlot, String, SigSlot)>, Vec<&BlankNode>> = BTreeMap::new();
    for &rb in &r_nodes {
        let sig = bnode_ground_signature(rb, reference, fixed_bnodes);
        r_by_sig.entry(sig).or_default().push(rb);
    }

    let mut m_order: Vec<(&BlankNode, Vec<&BlankNode>)> = Vec::with_capacity(m_nodes.len());
    for &mb in &m_nodes {
        let sig = bnode_ground_signature(mb, maintained, fixed_bnodes);
        let Some(cands) = r_by_sig.get(&sig) else {
            return BNodeIso::NotIsomorphic;
        };
        m_order.push((mb, cands.clone()));
    }
    // Assign most-constrained blank nodes first to minimize branching.
    m_order.sort_by_key(|(_, cands)| cands.len());

    // Precompute incident triples for each maintained fresh blank node.
    let mut incident: HashMap<&BlankNode, Vec<&Triple>> = HashMap::new();
    for &t in maintained {
        for b in triple_fresh_bnodes(t, fixed_bnodes) {
            incident.entry(b).or_default().push(t);
        }
    }
    let ref_set: HashSet<&Triple> = reference.iter().copied().collect();

    let mut mapping: HashMap<&BlankNode, &BlankNode> = HashMap::new();
    let mut used_ref: HashSet<&BlankNode> = HashSet::new();
    let mut steps = 0usize;

    #[allow(clippy::too_many_arguments)]
    fn dfs<'a>(
        idx: usize,
        m_order: &[(&'a BlankNode, Vec<&'a BlankNode>)],
        incident: &HashMap<&'a BlankNode, Vec<&'a Triple>>,
        ref_set: &HashSet<&'a Triple>,
        fixed_bnodes: &HashSet<BlankNode>,
        mapping: &mut HashMap<&'a BlankNode, &'a BlankNode>,
        used_ref: &mut HashSet<&'a BlankNode>,
        steps: &mut usize,
    ) -> BNodeIso {
        if idx == m_order.len() {
            return BNodeIso::Isomorphic;
        }
        let (mb, cands) = &m_order[idx];
        for &rb in cands {
            if used_ref.contains(rb) {
                continue;
            }
            *steps += 1;
            if *steps > MAX_BNODE_ISO_STEPS {
                return BNodeIso::StepBoundExceeded;
            }
            mapping.insert(mb, rb);
            used_ref.insert(rb);

            let mut consistent = true;
            if let Some(inc) = incident.get(mb) {
                for &t in inc {
                    let all_mapped =
                        triple_fresh_bnodes(t, fixed_bnodes).all(|b| mapping.contains_key(b));
                    if all_mapped
                        && let Some(mt) = map_triple(t, mapping)
                        && !ref_set.contains(&mt)
                    {
                        consistent = false;
                        break;
                    }
                }
            }
            if consistent {
                match dfs(
                    idx + 1,
                    m_order,
                    incident,
                    ref_set,
                    fixed_bnodes,
                    mapping,
                    used_ref,
                    steps,
                ) {
                    BNodeIso::Isomorphic => return BNodeIso::Isomorphic,
                    BNodeIso::StepBoundExceeded => return BNodeIso::StepBoundExceeded,
                    BNodeIso::NotIsomorphic => {}
                }
            }
            mapping.remove(mb);
            used_ref.remove(rb);
        }
        BNodeIso::NotIsomorphic
    }

    dfs(
        0,
        &m_order,
        &incident,
        &ref_set,
        fixed_bnodes,
        &mut mapping,
        &mut used_ref,
        &mut steps,
    )
}

/// Compare two decoded RDF graphs (`maintained` vs `reference`) for exact parity,
/// requiring identical matching on all ground triples and input blank nodes (`fixed_bnodes`)
/// and a consistent bijection on freshly generated blank nodes.
#[allow(clippy::too_many_arguments)]
pub fn verify_rdf_graph_parity(
    maintained: &HashSet<Triple>,
    reference: &HashSet<Triple>,
    fixed_bnodes: &HashSet<BlankNode>,
    reported_count: u64,
    reference_epoch: DerivationEpoch,
    reference_budget: BudgetReport,
    max_diff_samples: usize,
    zset_mismatch: Option<String>,
) -> ParityReport {
    let mut m_ground: HashSet<&Triple> = HashSet::new();
    let mut m_fresh: Vec<&Triple> = Vec::new();
    for t in maintained {
        if triple_has_fresh_bnode(t, fixed_bnodes) {
            m_fresh.push(t);
        } else {
            m_ground.insert(t);
        }
    }
    let mut r_ground: HashSet<&Triple> = HashSet::new();
    let mut r_fresh: Vec<&Triple> = Vec::new();
    for t in reference {
        if triple_has_fresh_bnode(t, fixed_bnodes) {
            r_fresh.push(t);
        } else {
            r_ground.insert(t);
        }
    }

    let mut extra_count = 0usize;
    let mut extra_in_maintained = Vec::new();
    for t in m_ground.difference(&r_ground) {
        extra_count += 1;
        if extra_in_maintained.len() < max_diff_samples {
            extra_in_maintained.push(t.to_string());
        }
    }
    let mut missing_count = 0usize;
    let mut missing_from_maintained = Vec::new();
    for t in r_ground.difference(&m_ground) {
        missing_count += 1;
        if missing_from_maintained.len() < max_diff_samples {
            missing_from_maintained.push(t.to_string());
        }
    }

    let mut unsupported_reason = None;
    match check_bnode_isomorphism(&m_fresh, &r_fresh, fixed_bnodes) {
        BNodeIso::Isomorphic => {}
        BNodeIso::NotIsomorphic => {
            for t in &m_fresh {
                extra_count += 1;
                if extra_in_maintained.len() < max_diff_samples {
                    extra_in_maintained.push(t.to_string());
                }
            }
            for t in &r_fresh {
                missing_count += 1;
                if missing_from_maintained.len() < max_diff_samples {
                    missing_from_maintained.push(t.to_string());
                }
            }
        }
        BNodeIso::StepBoundExceeded => {
            unsupported_reason = Some(format!(
                "blank-node graph isomorphism exceeded {MAX_BNODE_ISO_STEPS} search steps ({} maintained, {} reference fresh-bnode triples)",
                m_fresh.len(),
                r_fresh.len()
            ));
        }
    }

    let maintained_count = maintained.len() as u64;
    let reference_count = reference.len() as u64;
    let count_mismatch = reported_count != maintained_count;
    let passed = unsupported_reason.is_none()
        && extra_count == 0
        && missing_count == 0
        && !count_mismatch
        && zset_mismatch.is_none();
    let mismatch = (!passed && unsupported_reason.is_none()).then_some(ParityMismatch {
        extra_in_maintained,
        missing_from_maintained,
        extra_count,
        missing_count,
        maintained_count,
        reference_count,
        reported_count,
        count_mismatch,
        zset_mismatch,
    });
    ParityReport {
        checked: true,
        passed,
        reference_epoch,
        reference_budget,
        mismatch,
        unsupported_reason,
    }
}

fn triple_approx_bytes(t: &Triple) -> usize {
    let s = match &t.subject {
        NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
        NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
    };
    let p = t.predicate.as_str().len();
    let o = match &t.object {
        Term::NamedNode(n) => n.as_str().len(),
        Term::BlankNode(b) => b.as_str().len(),
        Term::Literal(l) => l.value().len() + 16,
        Term::Triple(_) => 64,
    };
    size_of::<Triple>() + s + p + o + 32
}

/// Read the triples currently materialized in [`INFERRED_GRAPH`] at `snap` as decoded
/// [`Triple`] values.
pub fn read_inferred_triples_typed(snap: &Snapshot) -> anyhow::Result<HashSet<Triple>> {
    read_inferred_triples_budgeted(snap, None)
}

pub(crate) fn read_inferred_triples_budgeted(
    snap: &Snapshot,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<HashSet<Triple>> {
    let Some(g) = snap.lookup_iri(INFERRED_GRAPH) else {
        return Ok(HashSet::new());
    };
    let mut held = budget.map(Held::new);
    let mut out = HashSet::new();
    for k in snap.scan_keys(Perm::Gspo, &[g.0])? {
        let q = snap
            .quad_to_terms(&Perm::Gspo.to_quad(&k))
            .ok_or_else(|| anyhow::anyhow!("inferred quad could not be decoded at snapshot"))?;
        let t = Triple::new(q.subject, q.predicate, q.object);
        if let Some(h) = held.as_mut() {
            h.try_grow(triple_approx_bytes(&t))?;
        }
        out.insert(t);
    }
    Ok(out)
}

/// Read the triples currently materialized in [`INFERRED_GRAPH`] at `snap` as canonical
/// triple strings.
pub fn read_inferred_triples(snap: &Snapshot) -> anyhow::Result<BTreeSet<String>> {
    Ok(read_inferred_triples_typed(snap)?
        .into_iter()
        .map(|t| t.to_string())
        .collect())
}

/// One signed Z-set entry over snapshot-ID triples (`+1` added, `-1` removed).
pub type TripleZSetEntry = ([Id; 3], i64);

/// Verify that applying decoded signed triple entries (`+1` or `-1`, at most one entry
/// per triple — no duplicate or cancelling transitions) to `pre` yields `post`.
pub fn verify_triple_zset_transition(
    pre: &HashSet<Triple>,
    post: &HashSet<Triple>,
    zset: &[(Triple, i64)],
) -> Option<String> {
    let mut expected = pre.clone();
    let mut seen: HashSet<Triple> = HashSet::new();
    for (t, weight) in zset {
        if !seen.insert(t.clone()) {
            return Some(format!("zset emitted duplicate transition for {t}"));
        }
        match *weight {
            1 => {
                if !expected.insert(t.clone()) {
                    return Some(format!(
                        "zset added triple already present before update: {t}"
                    ));
                }
            }
            -1 => {
                if !expected.remove(t) {
                    return Some(format!("zset removed triple absent before update: {t}"));
                }
            }
            w => {
                return Some(format!("zset emitted unexpected weight {w} for {t}"));
            }
        }
    }
    if expected != *post {
        let extra = expected.difference(post).count();
        let missing = post.difference(&expected).count();
        return Some(format!(
            "zset transition diverged from inferred graph (extra={extra}, missing={missing})"
        ));
    }
    None
}

/// Check that applying `zset` (weights `+1` and `-1` decoded at `snap`) to `pre` yields
/// `post` with no duplicate, cancelling, undecodable, or invalid transitions.
pub fn verify_zset_transition(
    snap: &Snapshot,
    pre: &BTreeSet<String>,
    post: &BTreeSet<String>,
    zset: &[TripleZSetEntry],
) -> anyhow::Result<Option<String>> {
    let mut expected = pre.clone();
    let mut seen: HashSet<Triple> = HashSet::new();
    for &(triple_ids, weight) in zset {
        let s = snap.term(triple_ids[0]).ok_or_else(|| {
            anyhow::anyhow!("zset subject id {:?} missing from snapshot", triple_ids[0])
        })?;
        let p = snap.term(triple_ids[1]).ok_or_else(|| {
            anyhow::anyhow!(
                "zset predicate id {:?} missing from snapshot",
                triple_ids[1]
            )
        })?;
        let o = snap.term(triple_ids[2]).ok_or_else(|| {
            anyhow::anyhow!("zset object id {:?} missing from snapshot", triple_ids[2])
        })?;
        let s = match s {
            Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
            Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
            other => {
                return Ok(Some(format!("zset triple has non-subject term {other}")));
            }
        };
        let Term::NamedNode(p) = p else {
            return Ok(Some(format!("zset triple has non-IRI predicate {p}")));
        };
        let triple = Triple::new(s, p, o);
        if !seen.insert(triple.clone()) {
            return Ok(Some(format!(
                "zset emitted duplicate transition for {triple}"
            )));
        }
        let text = triple.to_string();
        match weight {
            1 => {
                if !expected.insert(text.clone()) {
                    return Ok(Some(format!(
                        "zset added triple already present before update: {text}"
                    )));
                }
            }
            -1 => {
                if !expected.remove(&text) {
                    return Ok(Some(format!(
                        "zset removed triple absent before update: {text}"
                    )));
                }
            }
            w => {
                return Ok(Some(format!(
                    "zset emitted unexpected weight {w} for {text}"
                )));
            }
        }
    }
    if expected != *post {
        let extra = expected.difference(post).count();
        let missing = post.difference(&expected).count();
        return Ok(Some(format!(
            "zset transition diverged from inferred graph (extra={extra}, missing={missing})"
        )));
    }
    Ok(None)
}

fn collect_input_bnodes(
    snap: &Snapshot,
    inputs: &Inputs,
    profile: &Profile,
) -> anyhow::Result<HashSet<BlankNode>> {
    let resolved = crate::inputs::resolve(snap, inputs);
    let mut graphs = resolved.watched();
    if let Profile::ShaclAf(cfg) = profile {
        for s in &cfg.shapes {
            let g = if s == sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI {
                GraphRef::Default
            } else {
                GraphRef::Named(s.clone())
            };
            if !graphs.contains(&g) {
                graphs.push(g);
            }
        }
    }
    let mut out = HashSet::new();
    for g in &graphs {
        if let Some(gid) = g.id(snap) {
            for k in snap.scan_keys(Perm::Gspo, &[gid.0])? {
                let q = Perm::Gspo.to_quad(&k);
                for id in [q[0], q[2]] {
                    if id.tag() == Tag::BNode
                        && let Some(Term::BlankNode(b)) = snap.term(id)
                    {
                        out.insert(b);
                    }
                }
            }
        }
    }
    Ok(out)
}

fn remap_triple_bnodes(t: Triple, map: &HashMap<String, BlankNode>) -> Triple {
    let s = match t.subject {
        NamedOrBlankNode::BlankNode(b) => match map.get(b.as_str()) {
            Some(orig) => NamedOrBlankNode::BlankNode(orig.clone()),
            None => NamedOrBlankNode::BlankNode(b),
        },
        other => other,
    };
    let o = match t.object {
        Term::BlankNode(b) => match map.get(b.as_str()) {
            Some(orig) => Term::BlankNode(orig.clone()),
            None => Term::BlankNode(b),
        },
        other => other,
    };
    Triple::new(s, t.predicate, o)
}

/// Compute the independent bounded full-recomputation reference triple set and budget at
/// `snap`, charging copy and reference set allocations against `limits.max_memory_bytes`.
fn compute_reference_triples(
    exec: Option<&crate::pool::Exec>,
    snap: &Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    inputs: &Inputs,
    limits: &ParityLimits,
    ref_budget: &Arc<Budget>,
) -> anyhow::Result<(HashSet<Triple>, BudgetReport, HashSet<BlankNode>)> {
    let fixed_bnodes = collect_input_bnodes(snap, inputs, profile)?;
    let opts = ReasonOptions {
        inputs: inputs.clone(),
        max_memory: limits.max_memory_bytes,
        max_inferred: limits.max_inferred,
        max_iterations: limits.max_iterations,
        ..ReasonOptions::default()
    };
    let mut ref_held = Held::new(ref_budget);
    let (reference, ref_report) = match profile {
        Profile::ShaclAf(cfg) => {
            // SHACL-AF materializes inside a write transaction to intern computed terms;
            // isolate the reference recomputation in a private in-memory store copied
            // from the exact watched graphs of `snap`, charging copied quads to
            // `ref_budget` and preserving original input blank-node identities via the
            // reverse label map.
            let isolated = Store::in_memory(StoreOptions::default());
            let resolved = crate::inputs::resolve(snap, inputs);
            let mut graphs = resolved.watched();
            for s in &cfg.shapes {
                let g = if s == sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI {
                    GraphRef::Default
                } else {
                    GraphRef::Named(s.clone())
                };
                if !graphs.contains(&g) {
                    graphs.push(g);
                }
            }
            let mut txn = isolated.write();
            let mut labels: HashMap<String, Id> = HashMap::new();
            for g in &graphs {
                if let Some(gid) = g.id(snap) {
                    for k in snap.scan_keys(Perm::Gspo, &[gid.0])? {
                        let q = snap.quad_to_terms(&Perm::Gspo.to_quad(&k)).ok_or_else(|| {
                            anyhow::anyhow!("input quad could not be decoded at snapshot")
                        })?;
                        ref_held.try_grow(size_of::<Quad>() + 64)?;
                        let encoded = txn.encode_quad(&q, &mut labels)?;
                        txn.insert(encoded)?;
                    }
                }
            }
            txn.commit()?;
            let reverse_bnodes: HashMap<String, BlankNode> = labels
                .into_iter()
                .map(|(orig_label, iso_id)| {
                    (
                        sparkles_core::id::bnode_label(iso_id.payload()),
                        BlankNode::new_unchecked(orig_label),
                    )
                })
                .collect();
            let rep = match exec {
                Some(exec) => {
                    crate::materialize_with_exec(exec, &isolated, profile, extras, &opts)?
                }
                None => crate::materialize_with(&isolated, profile, extras, &opts)?,
            };
            let raw_triples =
                read_inferred_triples_budgeted(&isolated.snapshot(), Some(ref_budget))?;
            let mapped: HashSet<Triple> = raw_triples
                .into_iter()
                .map(|t| remap_triple_bnodes(t, &reverse_bnodes))
                .collect();
            (mapped, rep)
        }
        _ => {
            let (triples, rep) = match exec {
                Some(exec) => crate::infer_with_exec(exec, snap.clone(), profile, extras, &opts)?,
                None => crate::infer_with_extras(snap.clone(), profile, extras, &opts)?,
            };
            let mut set = HashSet::new();
            for t in triples {
                ref_held.try_grow(triple_approx_bytes(&t))?;
                set.insert(t);
            }
            (set, rep)
        }
    };
    ref_budget.check_peak()?;
    let ref_budget_report = BudgetReport {
        peak_memory_bytes: ref_report.peak_bytes.max(ref_budget.peak() as u64),
        memory_limit_bytes: limits.max_memory_bytes.map(|b| b as u64),
        iterations: ref_report.iterations,
        base_scans: ref_report.base_scans,
        threads: ref_report.threads,
        total_millis: ref_report.millis,
        ..BudgetReport::default()
    };
    Ok((reference, ref_budget_report, fixed_bnodes))
}

/// Pre-commit parity verification invoked from `finish()` while the writer lock is still
/// held, verifying the exact staged output and optional incremental Z-set against bounded
/// full recomputation on the exact locked `snap`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_precommit_parity(
    exec: &crate::pool::Exec,
    store: &Store,
    snap: &Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    inputs: &Inputs,
    reported_count: u64,
    method: Method,
    staged_triples: Option<&[Triple]>,
    change_triples: Option<&[(Triple, i64)]>,
    parity_cfg: &ParityConfig,
) -> anyhow::Result<ParityReport> {
    let ref_budget = Budget::new(parity_cfg.limits.max_memory_bytes);
    let mut held = Held::new(&ref_budget);
    let (maintained, zset_mismatch) = match method {
        Method::Full => {
            let staged = staged_triples
                .ok_or_else(|| anyhow::anyhow!("pre-commit parity missing staged full output"))?;
            let mut set = HashSet::new();
            for t in staged {
                held.try_grow(triple_approx_bytes(t))?;
                set.insert(t.clone());
            }
            (set, None)
        }
        Method::Incremental => {
            let pre = read_inferred_triples_budgeted(snap, Some(&ref_budget))?;
            let changes = change_triples
                .ok_or_else(|| anyhow::anyhow!("pre-commit parity missing staged delta output"))?;
            let mut post = pre.clone();
            let mut zset_err = None;
            let mut seen = HashSet::new();
            for (t, w) in changes {
                if !seen.insert(t.clone()) {
                    zset_err = Some(format!("zset emitted duplicate transition for {t}"));
                    break;
                }
                match *w {
                    1 => {
                        held.try_grow(triple_approx_bytes(t))?;
                        if !post.insert(t.clone()) {
                            zset_err = Some(format!(
                                "zset added triple already present before update: {t}"
                            ));
                            break;
                        }
                    }
                    -1 => {
                        if !post.remove(t) {
                            zset_err =
                                Some(format!("zset removed triple absent before update: {t}"));
                            break;
                        }
                    }
                    other => {
                        zset_err = Some(format!("zset emitted unexpected weight {other} for {t}"));
                        break;
                    }
                }
            }
            let reported_zset_err = if parity_cfg.verify_zset {
                zset_err
            } else {
                None
            };
            (post, reported_zset_err)
        }
    };
    ref_budget.check_peak()?;
    let (reference, ref_budget_report, fixed_bnodes) = compute_reference_triples(
        Some(exec),
        snap,
        profile,
        extras,
        inputs,
        &parity_cfg.limits,
        &ref_budget,
    )?;
    drop(held);
    Ok(verify_rdf_graph_parity(
        &maintained,
        &reference,
        &fixed_bnodes,
        reported_count,
        DerivationEpoch::from_store(store, snap),
        ref_budget_report,
        parity_cfg.limits.max_diff_samples,
        zset_mismatch,
    ))
}

/// Verify that [`INFERRED_GRAPH`] at `snap` matches an independent bounded full
/// recomputation of `(profile, extras, inputs)` at the exact same snapshot.
#[allow(clippy::too_many_arguments)]
pub fn verify_store_parity(
    snap: &Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    inputs: &Inputs,
    reported_count: u64,
    limits: &ParityLimits,
    zset_check: Option<(&BTreeSet<String>, &[TripleZSetEntry])>,
) -> anyhow::Result<ParityReport> {
    verify_store_parity_for_branch(
        snap,
        snap.dataset_id,
        profile,
        extras,
        inputs,
        reported_count,
        limits,
        zset_check,
    )
}

/// [`verify_store_parity`] with an explicit `branch_id` recorded in `reference_epoch`.
#[allow(clippy::too_many_arguments)]
pub fn verify_store_parity_for_branch(
    snap: &Arc<Snapshot>,
    branch_id: uuid::Uuid,
    profile: &Profile,
    extras: &Extras,
    inputs: &Inputs,
    reported_count: u64,
    limits: &ParityLimits,
    zset_check: Option<(&BTreeSet<String>, &[TripleZSetEntry])>,
) -> anyhow::Result<ParityReport> {
    let ref_budget = Budget::new(limits.max_memory_bytes);
    let maintained = read_inferred_triples_budgeted(snap, Some(&ref_budget))?;
    let zset_mismatch = match zset_check {
        Some((pre, zset)) => {
            let maintained_strings: BTreeSet<String> =
                maintained.iter().map(ToString::to_string).collect();
            verify_zset_transition(snap, pre, &maintained_strings, zset)?
        }
        None => None,
    };
    let (reference, ref_budget_report, fixed_bnodes) =
        compute_reference_triples(None, snap, profile, extras, inputs, limits, &ref_budget)?;
    Ok(verify_rdf_graph_parity(
        &maintained,
        &reference,
        &fixed_bnodes,
        reported_count,
        DerivationEpoch::from_snapshot(snap, branch_id),
        ref_budget_report,
        limits.max_diff_samples,
        zset_mismatch,
    ))
}

// -------------------------------------- request, report & shared trait ----

/// Request for one maintained derivation step.
#[derive(Clone, Default)]
pub struct MaintenanceRequest {
    pub mode: MaintenanceMode,
    pub limits: DerivationLimits,
    pub parity: ParityConfig,
    /// Emit the signed Z-set of changes committed to the derived output.
    pub emit_zset: bool,
    /// Optional cancellation flag.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Optional progress callback.
    pub progress: Option<ProgressFn>,
    /// Optional input-state inspection hook (runs under the writer lock before derivation).
    pub inspect: Option<InspectFn>,
}

impl fmt::Debug for MaintenanceRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MaintenanceRequest")
            .field("mode", &self.mode)
            .field("limits", &self.limits)
            .field("parity", &self.parity)
            .field("emit_zset", &self.emit_zset)
            .field("cancel", &self.cancel)
            .finish()
    }
}

/// Unified outcome of one maintained derivation step.
#[derive(Clone, Debug)]
pub struct MaintenanceReport {
    /// Derivation state prior to this step, if any.
    pub previous_state: Option<DerivationStateId>,
    /// Derivation state after this step.
    pub current_state: DerivationStateId,
    /// Freshness of the resulting state at `current_state.epoch`.
    pub freshness: DerivationFreshness,
    /// Requested execution mode.
    pub requested_mode: MaintenanceMode,
    /// Actual execution method (`Method::Incremental` or `Method::Full`).
    pub executed_method: Method,
    /// Typed fallback reason when full recomputation was used instead of incremental update.
    pub fallback_reason: Option<FallbackReason>,
    /// Input and derived delta summary for this step.
    pub delta: DeltaSummary,
    /// Memory and work budget report for this step.
    pub budget: BudgetReport,
    /// Total live derived (inferred, non-explicit) facts after the step.
    pub inferred_total: u64,
    /// Signed Z-set of derived triple changes (`+1` added, `-1` removed) in
    /// `current_state.epoch`'s snapshot ID space, when requested and representable.
    pub inferred_zset: Option<Vec<TripleZSetEntry>>,
    /// Explicit reason when `emit_zset` was requested on an incremental step but target-epoch
    /// IDs could not be emitted (for example after a generation-rebuilding bulk commit where
    /// removed terms disappeared, or when a derived fact names a rule-local constant absent
    /// from the snapshot vocabulary).
    pub zset_unavailable_reason: Option<String>,
    /// Witness summary when [`ProvenanceMode::BoundedWitnesses`] is active.
    pub witness_report: Option<WitnessReport>,
    /// Exact parity verification report when [`ParityMode::CompareAgainstBoundedFull`] ran.
    pub parity: Option<ParityReport>,
    /// Underlying [`ReasonReport`] for callers integrating with existing reasoner APIs.
    pub reason_report: Option<ReasonReport>,
}

/// Shared interface for maintained derivation engines (exact-mode rule materialization,
/// record-mode fixed-point programs, and future SHACL-AF, demand-table, view-circuit, and
/// pinned-analysis maintainers).
pub trait MaintainedDerivation {
    /// Current state identity, or `None` before the first derivation step.
    fn state(&self) -> Option<&DerivationStateId>;

    /// Evaluate freshness of the current derivation state against `target`.
    fn freshness(&self, store: &Store, target: &Snapshot) -> DerivationFreshness {
        match self.state() {
            Some(s) => evaluate_freshness(store, s, target),
            None => DerivationFreshness::Stale,
        }
    }

    /// Advance or recompute the maintained derivation to the current store head according
    /// to `request`.
    fn maintain(
        &mut self,
        store: &Store,
        request: &MaintenanceRequest,
    ) -> anyhow::Result<MaintenanceReport>;
}

// ------------------------- internal controls shared with lib.rs ----------

/// Internal plumbing passed from [`ReasonerMaintainer`] into `materialize_admitted`.
pub(crate) struct ContractControls {
    pub mode: MaintenanceMode,
    pub max_deletion_visits: Option<u64>,
    pub max_deletion_held_bytes: Option<usize>,
    pub large_deletion_ratio_denom: Option<u64>,
    pub large_deletion_min_explicit: u64,
    /// When true (used by [`ReasonerMaintainer`]), hard memory admission errors during
    /// incremental updates obey [`MaintenanceMode`] fallback/refusal policy.
    pub handle_memory_fallback: bool,
    /// Optional pre-commit parity verification executed under the writer lock.
    pub parity: Option<ParityConfig>,
    /// Prior state identity used to compute honest `touches_footprint` against the locked snapshot.
    pub prior_state: Option<DerivationStateId>,
}

impl Default for ContractControls {
    fn default() -> ContractControls {
        ContractControls {
            mode: MaintenanceMode::IncrementalWithBoundedFallback,
            max_deletion_visits: None,
            max_deletion_held_bytes: None,
            large_deletion_ratio_denom: Some(crate::LARGE_DELETION),
            large_deletion_min_explicit: 10_000,
            handle_memory_fallback: false,
            parity: None,
            prior_state: None,
        }
    }
}

/// Internal detailed execution telemetry returned by `materialize_contract`.
pub(crate) struct MaterializeOutcome {
    pub report: ReasonReport,
    pub committed_epoch: DerivationEpoch,
    pub fallback_reason: Option<FallbackReason>,
    pub delta_source: DeltaSource,
    pub touches_footprint: Option<bool>,
    pub base_added: u64,
    pub base_removed: u64,
    pub base_moved: u64,
    pub checked_facts: u64,
    pub deletion_visits: u64,
    pub deletion_visit_limit: Option<u64>,
    pub deletion_peak_held_bytes: u64,
    pub deletion_held_limit_bytes: Option<u64>,
    pub delete_micros: u64,
    pub insert_micros: u64,
    pub attempted_peak_bytes: u64,
    pub parity: Option<ParityReport>,
    pub zset_unavailable_reason: Option<String>,
}

// ----------------------- vertical slice 1: ReasonerMaintainer ------------

/// First vertical slice of the unified maintained derivation contract over the reasoner's
/// `FixedPoint<TierProgram>` + `TierStore` materialization engine.
///
/// Reuses the exact same `materialize_incremental` / `update_closure` / `Cache` code path
/// while exposing typed epoch + branch identity, F13 [`Footprint`]-backed freshness,
/// structured [`FallbackReason`], work/memory [`BudgetReport`], and atomic pre-commit
/// exact parity verification against bounded full recomputation.
pub struct ReasonerMaintainer {
    profile: Profile,
    extras: Extras,
    inputs: Inputs,
    provenance: ProvenanceMode,
    cache: Option<Cache>,
    state: Option<DerivationStateId>,
    pool: Option<Arc<ReasoningPool>>,
    threads: Option<usize>,
    kind: DerivationKind,
}

impl ReasonerMaintainer {
    /// Create a maintainer for `(profile, extras, inputs)` with an in-memory closure
    /// [`Cache`].
    pub fn new(profile: Profile, extras: Extras, inputs: Inputs) -> ReasonerMaintainer {
        let kind = match &profile {
            Profile::ShaclAf(_) => DerivationKind::ShaclAf,
            _ => DerivationKind::RuleMaterialization,
        };
        ReasonerMaintainer {
            profile,
            extras,
            inputs,
            provenance: ProvenanceMode::None,
            cache: Some(Cache::default()),
            state: None,
            pool: None,
            threads: None,
            kind,
        }
    }

    /// Create a maintainer configured for F22 / item 340 pinned analysis semantics (no
    /// in-memory closure cache required; pairs naturally with
    /// [`MaintenanceMode::PinnedFullRecompute`]).
    pub fn for_pinned_analysis(
        profile: Profile,
        extras: Extras,
        inputs: Inputs,
    ) -> ReasonerMaintainer {
        ReasonerMaintainer {
            kind: DerivationKind::PinnedAnalysis,
            cache: None,
            ..ReasonerMaintainer::new(profile, extras, inputs)
        }
    }

    /// Replace or disable the in-memory closure cache (`None` exercises disk-reconstructed
    /// or stateless maintenance).
    pub fn with_cache(mut self, cache: Option<Cache>) -> Self {
        self.cache = cache;
        self
    }

    /// Configure provenance maintenance (for example
    /// [`ProvenanceMode::BoundedWitnesses`] for item 416 / item 18).
    ///
    /// Unsupported combinations (such as [`ProvenanceMode::DerivationRecord`] on the
    /// exact-mode tier reasoner or [`ProvenanceMode::BoundedWitnesses`] on SHACL-AF) are
    /// rejected cleanly by [`maintain`](MaintainedDerivation::maintain).
    pub fn with_provenance(mut self, provenance: ProvenanceMode) -> Self {
        self.provenance = provenance;
        self
    }

    /// Configure the reasoning pool and optional thread cap.
    pub fn with_execution(
        mut self,
        pool: Option<Arc<ReasoningPool>>,
        threads: Option<usize>,
    ) -> Self {
        self.pool = pool;
        self.threads = threads;
        self
    }

    /// Switch the profile (the next maintenance step detects [`FallbackReason::ProgramChanged`]).
    pub fn set_profile(&mut self, profile: Profile) {
        self.kind = match &profile {
            Profile::ShaclAf(_) => DerivationKind::ShaclAf,
            _ if self.kind == DerivationKind::ShaclAf => DerivationKind::RuleMaterialization,
            _ => self.kind,
        };
        self.profile = profile;
    }

    /// Switch extras (the next maintenance step detects [`FallbackReason::ProgramChanged`]).
    pub fn set_extras(&mut self, extras: Extras) {
        self.extras = extras;
    }

    /// Switch input graph configuration (the next maintenance step detects
    /// [`FallbackReason::InputsChanged`]).
    pub fn set_inputs(&mut self, inputs: Inputs) {
        self.inputs = inputs;
    }

    /// Override the tracked prior state (useful for testing backwards commits, dataset or
    /// branch mismatches, or resuming from a persisted commit without an in-memory cache).
    pub fn set_prior_state(&mut self, state: Option<DerivationStateId>) {
        self.state = state;
    }

    /// Access the underlying closure [`Cache`], if configured.
    pub fn cache(&self) -> Option<&Cache> {
        self.cache.as_ref()
    }

    /// Current profile.
    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    fn validate_provenance(&self) -> anyhow::Result<()> {
        match (&self.profile, self.provenance) {
            (_, ProvenanceMode::DerivationRecord) => {
                anyhow::bail!(
                    "ProvenanceMode::DerivationRecord is not supported by ReasonerMaintainer \
                     (exact tier mode); use RuleProgramMaintainer or wait for item 836"
                );
            }
            (Profile::ShaclAf(_), ProvenanceMode::BoundedWitnesses { .. }) => {
                anyhow::bail!(
                    "ProvenanceMode::BoundedWitnesses is not supported by the shacl-af profile"
                );
            }
            _ => Ok(()),
        }
    }

    fn configured_program_at(&self, snap: &Snapshot) -> ProgramIdentity {
        let mut resolved = crate::inputs::resolve(snap, &self.inputs);
        if let Profile::ShaclAf(cfg) = &self.profile {
            for g in &cfg.shapes {
                let g = if g == sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI {
                    GraphRef::Default
                } else {
                    GraphRef::Named(g.clone())
                };
                if !resolved.graphs.contains(&g) && !resolved.also_read.contains(&g) {
                    resolved.also_read.push(g);
                }
            }
        }
        let mut also_read = resolved.also_read.clone();
        also_read.sort();
        also_read.dedup();
        ProgramIdentity {
            kind: self.kind,
            profile: self.profile.name().to_string(),
            program_digest: crate::rules_digest(&self.profile, &self.extras),
            provenance: self.provenance,
            inputs: resolved.graph_set(),
            also_read,
        }
    }
}

impl MaintainedDerivation for ReasonerMaintainer {
    fn state(&self) -> Option<&DerivationStateId> {
        self.state.as_ref()
    }

    fn freshness(&self, store: &Store, target: &Snapshot) -> DerivationFreshness {
        let Some(state) = self.state() else {
            return DerivationFreshness::Stale;
        };
        if self.configured_program_at(target) != state.program {
            return DerivationFreshness::Stale;
        }
        evaluate_freshness(store, state, target)
    }

    fn maintain(
        &mut self,
        store: &Store,
        request: &MaintenanceRequest,
    ) -> anyhow::Result<MaintenanceReport> {
        self.validate_provenance()?;

        let previous_state = self.state.clone();
        let pre_snap = store.snapshot();
        let dataset_or_branch_mismatch = previous_state.as_ref().is_some_and(|prev| {
            prev.epoch.dataset_id != pre_snap.dataset_id
                || prev.epoch.branch_id != store.branch_id()
        });
        if dataset_or_branch_mismatch && request.mode == MaintenanceMode::IncrementalOnly {
            return Err(FallbackRefused(FallbackReason::DatasetMismatch).into());
        }
        let since = if dataset_or_branch_mismatch {
            None
        } else {
            previous_state.as_ref().map(|s| s.epoch.commit)
        };

        let opts = ReasonOptions {
            max_iterations: request.limits.max_iterations,
            max_inferred: request.limits.max_inferred,
            cancel: request.cancel.clone(),
            progress: request.progress.clone(),
            inputs: self.inputs.clone(),
            max_memory: request.limits.max_memory_bytes,
            threads: self.threads,
            pool: self.pool.clone(),
            witnesses: self.provenance.max_witnesses(),
            inferred_change: request.emit_zset,
            inspect: request.inspect.clone(),
            ..ReasonOptions::default()
        };
        let controls = ContractControls {
            mode: request.mode,
            max_deletion_visits: request.limits.max_deletion_visits,
            max_deletion_held_bytes: request.limits.max_deletion_held_bytes,
            large_deletion_ratio_denom: request.limits.large_deletion_ratio_denom,
            large_deletion_min_explicit: request.limits.large_deletion_min_explicit,
            handle_memory_fallback: true,
            parity: Some(request.parity.clone()),
            prior_state: if dataset_or_branch_mismatch {
                None
            } else {
                previous_state.clone()
            },
        };
        let inc = crate::Incremental {
            since,
            cache: self.cache.as_ref(),
        };
        let mut outcome =
            crate::materialize_contract(store, &self.profile, &self.extras, inc, &opts, &controls)?;
        if dataset_or_branch_mismatch && outcome.fallback_reason.is_none() {
            outcome.fallback_reason = Some(FallbackReason::DatasetMismatch);
            outcome.report.fallback = Some(FallbackReason::DatasetMismatch.to_string());
        }

        let resolved = outcome.report.inputs.clone().unwrap_or_default();
        let footprint = footprint_for_resolved(&resolved);
        let committed_epoch = outcome.committed_epoch;

        let mut also_read = resolved.also_read.clone();
        also_read.sort();
        also_read.dedup();
        let current_state = DerivationStateId {
            epoch: committed_epoch,
            program: ProgramIdentity {
                kind: self.kind,
                profile: self.profile.name().to_string(),
                program_digest: crate::rules_digest(&self.profile, &self.extras),
                provenance: self.provenance,
                inputs: resolved.graph_set(),
                also_read,
            },
            read_footprint: footprint,
        };

        let delta = DeltaSummary {
            from_commit: since,
            to_commit: committed_epoch.commit,
            source: outcome.delta_source,
            base_added: outcome.base_added,
            base_removed: outcome.base_removed,
            base_moved: outcome.base_moved,
            derived_added: outcome.report.inferred_added,
            derived_removed: outcome.report.inferred_removed,
            touches_footprint: outcome.touches_footprint,
        };
        let budget = BudgetReport {
            peak_memory_bytes: outcome.report.peak_bytes.max(outcome.attempted_peak_bytes),
            memory_limit_bytes: request.limits.max_memory_bytes.map(|b| b as u64),
            deletion_visits: outcome.deletion_visits,
            deletion_visit_limit: outcome.deletion_visit_limit,
            deletion_peak_held_bytes: outcome.deletion_peak_held_bytes,
            deletion_held_limit_bytes: outcome.deletion_held_limit_bytes,
            checked_facts: outcome.checked_facts,
            iterations: outcome.report.iterations,
            base_scans: outcome.report.base_scans,
            threads: outcome.report.threads,
            delete_micros: outcome.delete_micros,
            insert_micros: outcome.insert_micros,
            total_millis: outcome.report.millis,
        };

        self.state = Some(current_state.clone());

        let inferred_zset = if request.emit_zset {
            outcome.report.inferred_change.clone()
        } else {
            None
        };
        let witness_report = outcome.report.witnesses.clone();
        let inferred_total = outcome.report.inferred;
        let executed_method = outcome.report.method;

        Ok(MaintenanceReport {
            previous_state,
            current_state,
            freshness: DerivationFreshness::Current,
            requested_mode: request.mode,
            executed_method,
            fallback_reason: outcome.fallback_reason,
            delta,
            budget,
            inferred_total,
            inferred_zset,
            zset_unavailable_reason: outcome.zset_unavailable_reason,
            witness_report,
            parity: outcome.parity,
            reason_report: Some(outcome.report),
        })
    }
}

// --------------------- vertical slice 2: RuleProgramMaintainer -----------

/// Record-based (`EXACT = false`) maintained derivation adapter over F13's
/// `FixedPoint<RuleProgram>` (items 417 / 836).
///
/// Keeps one well-founded derivation [`Record`] per fact in `IndexedStore`, stages all
/// updates atomically so strict refusals and verification failures leave prior state
/// completely untouched, reports only derived (non-explicit) facts as inferred output,
/// and enforces work/memory limits and exact parity verification against bounded full
/// rebuild.
pub struct RuleProgramMaintainer {
    rules: Vec<Rule>,
    program_digest: u64,
    fp: Option<FixedPoint<RuleProgram>>,
    state: Option<DerivationStateId>,
    provenance: ProvenanceMode,
}

impl RuleProgramMaintainer {
    /// Compile forward triple-pattern `rules` into a record-based [`FixedPoint`]
    /// maintainer.
    pub fn new(rules_text: &str) -> anyhow::Result<RuleProgramMaintainer> {
        let rules = crate::parse_rules(rules_text)?;
        // Validate eligibility immediately so callers fail fast on unsupported rules.
        let _ = RuleProgram::new(&rules)?;
        let digest =
            crate::rules_digest(&Profile::Rules(rules_text.to_string()), &Extras::default());
        Ok(RuleProgramMaintainer {
            rules,
            program_digest: digest,
            fp: None,
            state: None,
            provenance: ProvenanceMode::DerivationRecord,
        })
    }

    /// Decode and return the currently held derived (non-explicit) triples at `snap`.
    pub fn render_inferred_triples(&self, snap: &Snapshot) -> anyhow::Result<HashSet<Triple>> {
        let Some(fp) = &self.fp else {
            return Ok(HashSet::new());
        };
        collect_derived_triples(snap, fp, None)
    }

    /// Render the currently held derived (non-explicit) triples at `snap` as canonical
    /// triple strings.
    pub fn render_facts(&self, snap: &Snapshot) -> anyhow::Result<BTreeSet<String>> {
        Ok(self
            .render_inferred_triples(snap)?
            .into_iter()
            .map(|t| t.to_string())
            .collect())
    }

    /// Return the derivation record of `triple` in the current fixed point, if held.
    pub fn record_of(&self, triple: &fixpoint::Triple) -> Option<Record> {
        self.fp.as_ref()?.record(triple)
    }

    /// Return the underlying [`FixedPoint<RuleProgram>`] if built.
    pub fn fixed_point(&self) -> Option<&FixedPoint<RuleProgram>> {
        self.fp.as_ref()
    }
}

fn decode_program_triple(
    snap: &Snapshot,
    program: &RuleProgram,
    t: &fixpoint::Triple,
) -> anyhow::Result<Triple> {
    let s = program.term(snap, t[0]).ok_or_else(|| {
        anyhow::anyhow!("rule-program subject id {:?} could not be decoded", t[0])
    })?;
    let p = program.term(snap, t[1]).ok_or_else(|| {
        anyhow::anyhow!("rule-program predicate id {:?} could not be decoded", t[1])
    })?;
    let o = program
        .term(snap, t[2])
        .ok_or_else(|| anyhow::anyhow!("rule-program object id {:?} could not be decoded", t[2]))?;
    let s = match s {
        Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
        Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
        other => anyhow::bail!("rule-program derived triple has non-subject term {other}"),
    };
    let Term::NamedNode(p) = p else {
        anyhow::bail!("rule-program derived triple has non-IRI predicate {p}");
    };
    Ok(Triple::new(s, p, o))
}

fn is_derived_only(snap: &Snapshot, t: &fixpoint::Triple, rec: Record) -> anyhow::Result<bool> {
    if rec.is_explicit() {
        return Ok(false);
    }
    if t.iter().any(|id| id.tag() == Tag::Local) {
        return Ok(true);
    }
    Ok(!snap.contains(&[t[0], t[1], t[2], Id::DEFAULT_GRAPH])?)
}

/// Collect derived-only (non-explicit) triples from `fp`, failing closed on any
/// undecodable ID and optionally charging heap space to `budget`.
fn collect_derived_triples(
    snap: &Snapshot,
    fp: &FixedPoint<RuleProgram>,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<HashSet<Triple>> {
    let mut held = budget.map(Held::new);
    let mut out = HashSet::new();
    for (t, rec) in fp.facts() {
        if !is_derived_only(snap, &t, rec)? {
            continue;
        }
        let decoded = decode_program_triple(snap, &fp.program, &t)?;
        if let Some(h) = held.as_mut() {
            h.try_grow(triple_approx_bytes(&decoded))?;
        }
        out.insert(decoded);
    }
    Ok(out)
}

fn count_derived_facts(snap: &Snapshot, fp: &FixedPoint<RuleProgram>) -> anyhow::Result<usize> {
    let mut count = 0usize;
    for (t, rec) in fp.facts() {
        if is_derived_only(snap, &t, rec)? {
            count += 1;
        }
    }
    Ok(count)
}

fn default_graph_triples(quads: &[[Id; 4]]) -> Vec<fixpoint::Triple> {
    quads
        .iter()
        .filter(|q| q[3] == Id::DEFAULT_GRAPH)
        .map(|q| [q[0], q[1], q[2]])
        .collect()
}

fn default_graph_footprint() -> Footprint {
    let mut fp = Footprint::default();
    fp.add(FootprintEntry {
        g: FGraph::Default,
        s: None,
        p: None,
        o: None,
    });
    fp
}

fn is_memory_error(e: &sparkles_core::Error) -> bool {
    matches!(
        e,
        sparkles_core::Error::BudgetExceeded(sparkles_core::Budget {
            kind: sparkles_core::BudgetKind::Memory | sparkles_core::BudgetKind::ServerMemory,
            ..
        })
    )
}

impl MaintainedDerivation for RuleProgramMaintainer {
    fn state(&self) -> Option<&DerivationStateId> {
        self.state.as_ref()
    }

    fn maintain(
        &mut self,
        store: &Store,
        request: &MaintenanceRequest,
    ) -> anyhow::Result<MaintenanceReport> {
        let t0 = Instant::now();
        let previous_state = self.state.clone();
        let max_bytes = request.limits.max_memory_bytes.map(|b| b as u64);
        let control = match &request.cancel {
            Some(c) => Control::with_cancel(c.clone()),
            None => Control::none(),
        };
        let mut target_snap = store.snapshot();
        let mut target_epoch = DerivationEpoch::from_store(store, &target_snap);
        let mut target_state = DerivationStateId {
            epoch: target_epoch,
            program: ProgramIdentity {
                kind: DerivationKind::ViewCircuit,
                profile: "rule-program".into(),
                program_digest: self.program_digest,
                provenance: self.provenance,
                inputs: vec![GraphRef::Default],
                also_read: Vec::new(),
            },
            read_footprint: default_graph_footprint(),
        };

        let mut fallback_reason: Option<FallbackReason> = None;
        let mut delta_source = DeltaSource::None;
        let mut base_added = 0u64;
        let mut base_removed = 0u64;
        let mut derived_added = 0u64;
        let mut derived_removed = 0u64;
        let mut emitted_zset: Option<Vec<TripleZSetEntry>> = None;
        let mut zset_unavailable_reason: Option<String> = None;
        let mut decoded_zset: Option<Vec<(Triple, i64)>> = None;
        let mut pre_derived: Option<HashSet<Triple>> = None;
        let mut executed_method = Method::Full;
        let mut touches_footprint = None;

        let mut deletion_visits = 0u64;
        let mut deletion_visit_limit = None;
        let mut deletion_peak_held_bytes = 0u64;
        let mut deletion_held_limit_bytes = None;
        let mut checked_facts = 0u64;
        let mut iterations = 0usize;
        let mut peak_memory_bytes = 0u64;

        let try_incremental = match request.mode {
            MaintenanceMode::PinnedFullRecompute => {
                fallback_reason = Some(FallbackReason::ForcedFullRecompute);
                false
            }
            MaintenanceMode::IncrementalWithBoundedFallback | MaintenanceMode::IncrementalOnly => {
                match (&previous_state, &self.fp) {
                    (None, _) => {
                        fallback_reason = Some(FallbackReason::NoPriorEpoch);
                        false
                    }
                    (Some(prev), None) => {
                        fallback_reason = Some(FallbackReason::NoPriorState {
                            since: prev.epoch.commit,
                            detail: format!(
                                "no fixed-point state is held in memory for commit {}",
                                prev.epoch.commit
                            ),
                        });
                        false
                    }
                    (Some(prev), Some(_)) => match prev.compatible_with(&target_state) {
                        Ok(()) if !prev.epoch.same_generation(&target_epoch) => {
                            fallback_reason = Some(FallbackReason::NoPriorState {
                                since: prev.epoch.commit,
                                detail: format!(
                                    "storage generation changed since commit {}",
                                    prev.epoch.commit
                                ),
                            });
                            false
                        }
                        Ok(()) => true,
                        Err(reason) => {
                            fallback_reason = Some(reason);
                            false
                        }
                    },
                }
            }
        };

        let mut staged_fp: Option<FixedPoint<RuleProgram>> = None;

        if try_incremental {
            let prev = previous_state.as_ref().expect("checked");
            let since = prev.epoch.commit;
            let delta = DeltaSet::read(store, since, &control);
            if !delta.complete || delta.snapshot.generation.uid != prev.epoch.generation_uid {
                let reason = format!("commit delta from {since} is incomplete");
                delta_source = DeltaSource::Unavailable {
                    reason: reason.clone(),
                };
                fallback_reason = Some(FallbackReason::DeltaUnavailable { reason });
            } else if let Ok(old_snap) = delta.old() {
                target_snap = delta.snapshot.clone();
                target_epoch = DerivationEpoch::from_store(store, &target_snap);
                target_state.epoch = target_epoch;
                let resolved_fp = target_state.read_footprint.resolve(&target_snap);
                touches_footprint =
                    Some(resolved_fp.touches(delta.added.iter().chain(&delta.removed)));
                let added = default_graph_triples(&delta.added);
                let removed = default_graph_triples(&delta.removed);
                base_added = added.len() as u64;
                base_removed = removed.len() as u64;
                delta_source = DeltaSource::CommitLogIds;

                // Enforce large-deletion ratio pre-check before touching the staged clone.
                let mut ratio_blocked = false;
                if let Some(denom) = request.limits.large_deletion_ratio_denom {
                    let explicit = base_removed
                        .saturating_add(target_snap.count(Perm::Gspo, &[Id::DEFAULT_GRAPH.0])?);
                    if explicit >= request.limits.large_deletion_min_explicit
                        && base_removed.saturating_mul(denom) > explicit
                    {
                        fallback_reason = Some(FallbackReason::LargeDeletionRatio {
                            removed: base_removed,
                            explicit,
                            max_ratio_denom: denom,
                        });
                        ratio_blocked = true;
                    }
                }

                if !ratio_blocked {
                    // Stage a clean clone so any rebase refusal, limit error, or parity
                    // failure leaves `self.fp` and `self.state` completely untouched.
                    let prior_fp = self.fp.as_ref().expect("checked");
                    let prior_derived_set = collect_derived_triples(&old_snap, prior_fp, None)?;
                    let existing_derived = prior_derived_set.len();
                    let mut candidate = prior_fp.clone();

                    let mut cx = RuleCx {
                        new: target_snap.clone(),
                        old: old_snap.clone(),
                        added: &added,
                        removed: &removed,
                        control: &control,
                    };
                    if candidate.program.begin(&cx) {
                        fallback_reason = Some(FallbackReason::VocabularyRebased);
                    } else {
                        let visit_limit = request.limits.max_deletion_visits.unwrap_or_else(|| {
                            (candidate.len() as u64)
                                .saturating_mul(crate::incremental::DEFAULT_VISITS_PER_FACT)
                                .max(1 << 20)
                        });
                        let held_limit = request
                            .limits
                            .max_deletion_held_bytes
                            .unwrap_or_else(|| (candidate.bytes() as usize).max(64 << 20));
                        deletion_visit_limit = Some(visit_limit);
                        deletion_held_limit_bytes = Some(held_limit as u64);

                        let tracker = StoreBudgetTracker::new(
                            candidate.bytes(),
                            Some(held_limit as u64),
                            max_bytes,
                        );
                        let guard = RuleRunGuard::new(
                            request.limits.max_inferred,
                            request.limits.max_iterations,
                            Some(visit_limit),
                            existing_derived,
                        );
                        candidate.store_mut().set_tracker(Some(tracker.clone()));
                        candidate.program.set_run_guard(Some(guard.clone()));

                        let adv_res = candidate.advance(&mut cx, max_bytes);

                        candidate.store_mut().set_tracker(None);
                        candidate.program.set_run_guard(None);

                        let g = guard.lock();
                        deletion_visits = g.deletion_visits;
                        checked_facts = g.checked_facts;
                        iterations = g.iterations;
                        deletion_peak_held_bytes = tracker.peak_reserved();
                        peak_memory_bytes = tracker.peak_total().max(candidate.bytes());
                        let tripped_fallback = g.tripped_fallback.clone();
                        let tripped_limit = g.tripped_limit.clone();
                        drop(g);

                        match adv_res {
                            Ok(_raw_changes) => {
                                // Enforce lowered `max_inferred` even on no-op or deletion.
                                let post_derived_count =
                                    count_derived_facts(&target_snap, &candidate)?;
                                if post_derived_count > request.limits.max_inferred {
                                    anyhow::bail!(
                                        "inferred triple limit ({}) exceeded ({} inferred)",
                                        request.limits.max_inferred,
                                        post_derived_count
                                    );
                                }
                                // Compute exact derived-only membership delta.
                                let post_derived_set =
                                    collect_derived_triples(&target_snap, &candidate, None)?;
                                let mut term_delta: Vec<(Triple, i64)> = Vec::new();
                                for t in prior_derived_set.difference(&post_derived_set) {
                                    term_delta.push((t.clone(), -1));
                                    derived_removed += 1;
                                }
                                for t in post_derived_set.difference(&prior_derived_set) {
                                    term_delta.push((t.clone(), 1));
                                    derived_added += 1;
                                }
                                // Map derived-only delta into target_snap IDs (failing closed
                                // when any triple uses a rule-local constant absent from
                                // target_snap's vocabulary).
                                if request.emit_zset {
                                    let mut id_zset = Vec::with_capacity(term_delta.len());
                                    let mut all_stored = true;
                                    for (t, w) in &term_delta {
                                        let s_term: Term = t.subject.clone().into();
                                        let p_term: Term = t.predicate.clone().into();
                                        if let (Some(s), Some(p), Some(o)) = (
                                            target_snap.lookup_term(&s_term),
                                            target_snap.lookup_term(&p_term),
                                            target_snap.lookup_term(&t.object),
                                        ) {
                                            id_zset.push(([s, p, o], *w));
                                        } else {
                                            all_stored = false;
                                            break;
                                        }
                                    }
                                    if all_stored {
                                        emitted_zset = Some(id_zset);
                                    } else {
                                        zset_unavailable_reason = Some(
                                            "derived triple contains a rule-local constant absent from the target snapshot vocabulary".into(),
                                        );
                                    }
                                }
                                pre_derived = Some(prior_derived_set);
                                decoded_zset = Some(term_delta);
                                staged_fp = Some(candidate);
                                executed_method = Method::Incremental;
                            }
                            Err(e) => {
                                if let Some(reason) = tripped_fallback {
                                    fallback_reason = Some(reason);
                                } else if let Some((held_b, lim_b)) = tracker.tripped_held() {
                                    fallback_reason = Some(FallbackReason::MemoryBoundExceeded {
                                        held_bytes: held_b,
                                        limit_bytes: lim_b,
                                    });
                                } else if let Some(msg) = tripped_limit {
                                    anyhow::bail!("{msg}");
                                } else if is_memory_error(&e) {
                                    fallback_reason = Some(FallbackReason::MemoryBoundExceeded {
                                        held_bytes: peak_memory_bytes as usize,
                                        limit_bytes: request.limits.max_memory_bytes.unwrap_or(0),
                                    });
                                } else {
                                    return Err(e.into());
                                }
                            }
                        }
                    }
                }
            } else {
                let reason = format!("prior snapshot for commit {since} is unavailable");
                delta_source = DeltaSource::Unavailable {
                    reason: reason.clone(),
                };
                fallback_reason = Some(FallbackReason::DeltaUnavailable { reason });
            }
        }

        if executed_method == Method::Full {
            if request.mode == MaintenanceMode::IncrementalOnly {
                let reason = fallback_reason.unwrap_or(FallbackReason::NoPriorEpoch);
                return Err(FallbackRefused(reason).into());
            }
            let mut candidate = FixedPoint::new(RuleProgram::new(&self.rules)?);
            candidate.set_provenance(Provenance::None);
            let tracker = StoreBudgetTracker::new(0, None, max_bytes);
            let guard = RuleRunGuard::new(
                request.limits.max_inferred,
                request.limits.max_iterations,
                None,
                0,
            );
            candidate.store_mut().set_tracker(Some(tracker.clone()));
            candidate.program.set_run_guard(Some(guard.clone()));

            let mut cx = RuleCx {
                new: target_snap.clone(),
                old: target_snap.clone(),
                added: &[],
                removed: &[],
                control: &control,
            };
            candidate.program.begin(&cx);
            let build_res = candidate.build(&mut cx, max_bytes);

            candidate.store_mut().set_tracker(None);
            candidate.program.set_run_guard(None);

            let g = guard.lock();
            let tripped_limit = g.tripped_limit.clone();
            iterations = g.iterations;
            peak_memory_bytes = peak_memory_bytes
                .max(tracker.peak_total())
                .max(candidate.bytes());
            drop(g);

            if let Err(e) = build_res {
                if let Some(msg) = tripped_limit {
                    anyhow::bail!("{msg}");
                }
                return Err(e.into());
            }

            let derived_count = count_derived_facts(&target_snap, &candidate)?;
            if derived_count > request.limits.max_inferred {
                anyhow::bail!(
                    "inferred triple limit ({}) exceeded ({} inferred)",
                    request.limits.max_inferred,
                    derived_count
                );
            }
            derived_added = derived_count as u64;
            staged_fp = Some(candidate);
        }

        let candidate = staged_fp.expect("staged fixed point built");
        let maintained_set = collect_derived_triples(&target_snap, &candidate, None)?;
        let inferred_total = maintained_set.len() as u64;

        // Exact parity verification against a fresh bounded FixedPoint::build on `target_snap`
        // BEFORE publishing `self.fp` or `self.state`.
        let parity = match request.parity.mode {
            ParityMode::Off => None,
            ParityMode::CompareAgainstBoundedFull => {
                let ref_t0 = Instant::now();
                let ref_max_bytes = request.parity.limits.max_memory_bytes.map(|b| b as u64);
                let ref_budget = Budget::new(request.parity.limits.max_memory_bytes);
                let mut ref_fp = FixedPoint::new(RuleProgram::new(&self.rules)?);
                ref_fp.set_provenance(Provenance::None);
                let ref_tracker = StoreBudgetTracker::new(0, None, ref_max_bytes);
                let ref_guard = RuleRunGuard::new(
                    request.parity.limits.max_inferred,
                    request.parity.limits.max_iterations,
                    None,
                    0,
                );
                ref_fp.store_mut().set_tracker(Some(ref_tracker.clone()));
                ref_fp.program.set_run_guard(Some(ref_guard.clone()));
                let mut ref_cx = RuleCx {
                    new: target_snap.clone(),
                    old: target_snap.clone(),
                    added: &[],
                    removed: &[],
                    control: &control,
                };
                ref_fp.program.begin(&ref_cx);
                let ref_build = ref_fp.build(&mut ref_cx, ref_max_bytes);
                ref_fp.store_mut().set_tracker(None);
                ref_fp.program.set_run_guard(None);
                let ref_g = ref_guard.lock();
                let ref_tripped = ref_g.tripped_limit.clone();
                let ref_iters = ref_g.iterations;
                drop(ref_g);
                if let Err(e) = ref_build {
                    if let Some(msg) = ref_tripped {
                        anyhow::bail!("parity reference failed: {msg}");
                    }
                    return Err(e.into());
                }

                let reference_set =
                    collect_derived_triples(&target_snap, &ref_fp, Some(&ref_budget))?;
                if reference_set.len() > request.parity.limits.max_inferred {
                    anyhow::bail!(
                        "parity reference exceeded max_inferred ({} > {})",
                        reference_set.len(),
                        request.parity.limits.max_inferred
                    );
                }
                let mut maintained_held = Held::new(&ref_budget);
                for t in &maintained_set {
                    maintained_held.try_grow(triple_approx_bytes(t))?;
                }
                ref_budget.check_peak()?;

                let zset_mismatch = match (
                    pre_derived.as_ref(),
                    decoded_zset.as_deref(),
                    executed_method,
                ) {
                    (Some(pre), Some(zset), Method::Incremental) if request.parity.verify_zset => {
                        verify_triple_zset_transition(pre, &maintained_set, zset)
                    }
                    _ => None,
                };
                let fixed_bnodes = collect_input_bnodes(
                    &target_snap,
                    &Inputs::default(),
                    &Profile::Rules(String::new()),
                )?;
                let ref_budget_report = BudgetReport {
                    peak_memory_bytes: ref_tracker
                        .peak_total()
                        .max(ref_fp.bytes())
                        .max(ref_budget.peak() as u64),
                    memory_limit_bytes: ref_max_bytes,
                    iterations: ref_iters,
                    threads: 1,
                    total_millis: ref_t0.elapsed().as_millis() as u64,
                    ..BudgetReport::default()
                };
                let report = verify_rdf_graph_parity(
                    &maintained_set,
                    &reference_set,
                    &fixed_bnodes,
                    inferred_total,
                    target_epoch,
                    ref_budget_report,
                    request.parity.limits.max_diff_samples,
                    zset_mismatch,
                );
                if let Some(hook) = &request.parity.hook {
                    hook(&report)?;
                }
                if request.parity.fail_on_mismatch && !report.passed {
                    return Err(ParityViolation {
                        report: Box::new(report),
                    }
                    .into());
                }
                Some(report)
            }
        };

        // Publish staged fixed point and state atomically ONLY after all checks pass.
        self.fp = Some(candidate);
        self.state = Some(target_state.clone());

        Ok(MaintenanceReport {
            previous_state: previous_state.clone(),
            current_state: target_state,
            freshness: DerivationFreshness::Current,
            requested_mode: request.mode,
            executed_method,
            fallback_reason,
            delta: DeltaSummary {
                from_commit: previous_state.map(|s| s.epoch.commit),
                to_commit: target_epoch.commit,
                source: delta_source,
                base_added,
                base_removed,
                base_moved: 0,
                derived_added,
                derived_removed,
                touches_footprint,
            },
            budget: BudgetReport {
                peak_memory_bytes,
                memory_limit_bytes: max_bytes,
                deletion_visits,
                deletion_visit_limit,
                deletion_peak_held_bytes,
                deletion_held_limit_bytes,
                checked_facts,
                iterations,
                threads: 1,
                total_millis: t0.elapsed().as_millis() as u64,
                ..BudgetReport::default()
            },
            inferred_total,
            inferred_zset: if request.emit_zset {
                emitted_zset
            } else {
                None
            },
            zset_unavailable_reason,
            witness_report: None,
            parity,
            reason_report: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_epoch(
        dataset_id: uuid::Uuid,
        branch_id: uuid::Uuid,
        commit: u64,
        gen_uid: u64,
    ) -> DerivationEpoch {
        DerivationEpoch {
            dataset_id,
            branch_id,
            commit,
            generation_uid: gen_uid,
            dvocab_len: 0,
            union_default_graph: false,
        }
    }

    fn sample_state(
        dataset_id: uuid::Uuid,
        branch_id: uuid::Uuid,
        commit: u64,
        digest: u64,
        inputs: Vec<GraphRef>,
    ) -> DerivationStateId {
        DerivationStateId {
            epoch: sample_epoch(dataset_id, branch_id, commit, 1),
            program: ProgramIdentity {
                kind: DerivationKind::RuleMaterialization,
                profile: "rdfs".into(),
                program_digest: digest,
                provenance: ProvenanceMode::None,
                inputs,
                also_read: Vec::new(),
            },
            read_footprint: default_graph_footprint(),
        }
    }

    #[test]
    fn state_compatibility_checks_every_invariant() {
        let ds1 = uuid::Uuid::new_v4();
        let ds2 = uuid::Uuid::new_v4();
        let br1 = uuid::Uuid::new_v4();
        let br2 = uuid::Uuid::new_v4();
        let base = sample_state(ds1, br1, 5, 42, vec![GraphRef::Default]);

        // Forward commit on same dataset & branch with identical program & inputs is compatible.
        let ok = sample_state(ds1, br1, 8, 42, vec![GraphRef::Default]);
        assert!(base.compatible_with(&ok).is_ok());
        assert!(ok.epoch.is_at_or_after(&base.epoch));
        assert!(ok.epoch.same_generation(&base.epoch));

        // Different dataset fails with DatasetMismatch.
        let diff_ds = sample_state(ds2, br1, 8, 42, vec![GraphRef::Default]);
        assert_eq!(
            base.compatible_with(&diff_ds),
            Err(FallbackReason::DatasetMismatch)
        );

        // Sibling branch sharing dataset_id fails with DatasetMismatch and is not comparable.
        let sibling = sample_state(ds1, br2, 8, 42, vec![GraphRef::Default]);
        assert_eq!(
            base.compatible_with(&sibling),
            Err(FallbackReason::DatasetMismatch)
        );
        assert!(!sibling.epoch.is_at_or_after(&base.epoch));
        assert!(!sibling.epoch.same_generation(&base.epoch));

        // Backwards commit fails with EpochMovedBackwards.
        let back = sample_state(ds1, br1, 3, 42, vec![GraphRef::Default]);
        assert_eq!(
            base.compatible_with(&back),
            Err(FallbackReason::EpochMovedBackwards { since: 5, head: 3 })
        );

        // Digest, profile, or provenance change fails with ProgramChanged.
        let diff_prog = sample_state(ds1, br1, 8, 99, vec![GraphRef::Default]);
        assert_eq!(
            base.compatible_with(&diff_prog),
            Err(FallbackReason::ProgramChanged)
        );
        let mut diff_prov = sample_state(ds1, br1, 8, 42, vec![GraphRef::Default]);
        diff_prov.program.provenance = ProvenanceMode::BoundedWitnesses { max_witnesses: 4 };
        assert_eq!(
            base.compatible_with(&diff_prov),
            Err(FallbackReason::ProgramChanged)
        );

        // Input graph or union_default_graph change fails with InputsChanged.
        let diff_in = sample_state(
            ds1,
            br1,
            8,
            42,
            vec![GraphRef::Default, GraphRef::Named("http://ex.org/g".into())],
        );
        assert_eq!(
            base.compatible_with(&diff_in),
            Err(FallbackReason::InputsChanged)
        );
        let mut diff_union = sample_state(ds1, br1, 8, 42, vec![GraphRef::Default]);
        diff_union.epoch.union_default_graph = true;
        assert_eq!(
            base.compatible_with(&diff_union),
            Err(FallbackReason::InputsChanged)
        );
    }

    #[test]
    fn fallback_reason_codes_and_legacy_display_strings_match() {
        assert_eq!(
            FallbackReason::ProgramChanged.to_string(),
            "the rules changed since the previous run"
        );
        assert_eq!(FallbackReason::ProgramChanged.code(), "program-changed");
        assert_eq!(
            FallbackReason::InputsChanged.to_string(),
            "the input graphs changed since the previous run"
        );
        assert_eq!(
            FallbackReason::LargeDeletionRatio {
                removed: 700,
                explicit: 12000,
                max_ratio_denom: 20,
            }
            .to_string(),
            "700 of 12000 explicit triples were removed, more than a full run handles faster"
        );
        assert!(
            FallbackReason::VisitBoundExceeded {
                visited: 11,
                limit: 10
            }
            .to_string()
            .starts_with("the deletion visited more than 10 rule instances")
        );
        assert!(
            FallbackReason::MemoryBoundExceeded {
                held_bytes: 100,
                limit_bytes: 0
            }
            .to_string()
            .contains("held more than 0 bytes")
        );
    }

    #[test]
    fn triple_set_parity_bounds_samples_and_flags_mismatches() {
        let ds = uuid::Uuid::new_v4();
        let epoch = sample_epoch(ds, ds, 1, 1);
        let kept: BTreeSet<String> = ["a", "b", "extra1", "extra2", "extra3"]
            .into_iter()
            .map(String::from)
            .collect();
        let reference: BTreeSet<String> = ["a", "b", "missing1", "missing2"]
            .into_iter()
            .map(String::from)
            .collect();

        let rep = verify_triple_set_parity(
            &kept,
            &reference,
            kept.len() as u64,
            epoch,
            BudgetReport::default(),
            2,
            None,
        );
        assert!(rep.checked);
        assert!(!rep.passed);
        let m = rep.mismatch.as_ref().expect("mismatch");
        assert_eq!(m.extra_count, 3);
        assert_eq!(m.extra_in_maintained.len(), 2);
        assert_eq!(m.missing_count, 2);
        assert_eq!(m.missing_from_maintained.len(), 2);
        assert!(!m.count_mismatch);

        // Exact match with wrong reported count still fails parity.
        let count_bad = verify_triple_set_parity(
            &reference,
            &reference,
            999,
            epoch,
            BudgetReport::default(),
            4,
            None,
        );
        assert!(!count_bad.passed);
        assert!(
            count_bad
                .mismatch
                .as_ref()
                .expect("mismatch")
                .count_mismatch
        );

        // Exact match with accurate count passes cleanly.
        let good = verify_triple_set_parity(
            &reference,
            &reference,
            reference.len() as u64,
            epoch,
            BudgetReport::default(),
            4,
            None,
        );
        assert!(good.passed);
        assert!(good.mismatch.is_none());
    }

    #[test]
    fn zset_verifier_rejects_cancelling_duplicates_and_missing_deletions() {
        let t = Triple::new(
            NamedNode::new_unchecked("http://ex.org/s"),
            NamedNode::new_unchecked("http://ex.org/p"),
            NamedNode::new_unchecked("http://ex.org/o"),
        );
        let empty = HashSet::new();
        let with_t: HashSet<Triple> = [t.clone()].into_iter().collect();

        // Cancelling duplicate [(t, +1), (t, -1)] must be rejected.
        let dup = verify_triple_zset_transition(&empty, &empty, &[(t.clone(), 1), (t.clone(), -1)]);
        assert!(dup.as_deref().is_some_and(|s| s.contains("duplicate")));

        // Deleting an absent triple must be rejected.
        let miss = verify_triple_zset_transition(&empty, &empty, &[(t.clone(), -1)]);
        assert!(miss.as_deref().is_some_and(|s| s.contains("absent")));

        // Valid single +1 transition passes.
        assert!(verify_triple_zset_transition(&empty, &with_t, &[(t, 1)]).is_none());
    }

    #[test]
    fn rdf_graph_parity_handles_fresh_bnode_isomorphism_and_fixed_bnodes() {
        let ds = uuid::Uuid::new_v4();
        let epoch = sample_epoch(ds, ds, 1, 1);
        let p_gen = NamedNode::new_unchecked("http://ex.org/gen");
        let p_type = NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
        let s_a = NamedNode::new_unchecked("http://ex.org/a");
        let c_thing = NamedNode::new_unchecked("http://ex.org/Thing");
        let b_store = BlankNode::new_unchecked("b0");
        let b_local = BlankNode::new_unchecked("r0");

        let m_set: HashSet<Triple> = [
            Triple::new(s_a.clone(), p_gen.clone(), Term::BlankNode(b_store.clone())),
            Triple::new(b_store.clone(), p_type.clone(), c_thing.clone()),
        ]
        .into_iter()
        .collect();
        let r_set: HashSet<Triple> = [
            Triple::new(s_a.clone(), p_gen.clone(), Term::BlankNode(b_local.clone())),
            Triple::new(b_local.clone(), p_type.clone(), c_thing.clone()),
        ]
        .into_iter()
        .collect();

        // When neither b0 nor r0 is an input blank node, bijection b0 <-> r0 passes.
        let rep = verify_rdf_graph_parity(
            &m_set,
            &r_set,
            &HashSet::new(),
            2,
            epoch,
            BudgetReport::default(),
            8,
            None,
        );
        assert!(rep.passed, "{rep:?}");

        // When b0 IS a fixed input blank node, r0 cannot match b0 and parity fails.
        let fixed: HashSet<BlankNode> = [b_store].into_iter().collect();
        let bad = verify_rdf_graph_parity(
            &m_set,
            &r_set,
            &fixed,
            2,
            epoch,
            BudgetReport::default(),
            8,
            None,
        );
        assert!(!bad.passed);
    }
}
