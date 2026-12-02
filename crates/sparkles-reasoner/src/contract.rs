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

use crate::budget::{Budget, BudgetFailure, Held, table_bytes, table_capacity, table_grown};
use crate::fixpoint::{
    self, Record, RuleCx, RuleProgram, RuleRunGuard, StoreBudgetTracker, TrippedRuleLimit,
};
use crate::inputs::{GraphRef, Inputs, Resolved};
use crate::parser::Rule;
use crate::{
    Cache, DEFAULT_MAX_INFERRED, Extras, INFERRED_GRAPH, InferredLimitExceeded, InspectFn, Method,
    Profile, ProgressFn, ReasonOptions, ReasonReport, ReasoningPool, WitnessReport,
};
use oxrdf::{BlankNode, GraphName, NamedNode, NamedOrBlankNode, Quad, Term, Triple};
use sparkles_core::id::{Id, Tag};
use sparkles_core::incr::DeltaSet;
use sparkles_core::incr::fixpoint::{FactStore, FixedPoint};
use sparkles_core::incr::footprint::{Entry as FootprintEntry, FGraph, Footprint};
use sparkles_core::incr::prov::Provenance;
use sparkles_core::index::Perm;
use sparkles_core::store::{Chunk, Snapshot, Store, StoreOptions, TermKind, WriteTxn};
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

/// Recursively seed `labels` with any existing allocated stored blank nodes appearing
/// inside `term` (including nested RDF 1.2 triple terms) so `WriteTxn::encode_quad`
/// preserves their identities across remove-and-replace edits.
fn seed_existing_bnodes(
    term: &Term,
    snap: &Snapshot,
    txn: &WriteTxn<'_>,
    labels: &mut HashMap<String, Id>,
) {
    match term {
        Term::BlankNode(b) => {
            if !labels.contains_key(b.as_str())
                && let Some(id) = snap.lookup_term(term)
                && txn.bnode_allocated(id)
            {
                labels.insert(b.as_str().to_string(), id);
            }
        }
        Term::Triple(inner) => {
            let s_term: Term = inner.subject.clone().into();
            seed_existing_bnodes(&s_term, snap, txn, labels);
            seed_existing_bnodes(&inner.object, snap, txn, labels);
        }
        _ => {}
    }
}

impl TermTripleDelta {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }

    /// Apply this edit delta to `graph` of `store` in one write transaction.
    ///
    /// Removal terms — including existing stored blank nodes decoded from `store`, whether
    /// top-level or nested inside RDF 1.2 triple terms — are resolved against the locked
    /// pre-edit snapshot without minting fresh blank-node IDs, and any existing stored
    /// blank node referenced in `removed` or `added` keeps its stored blank-node identity
    /// so remove-and-replace edits stay coherent.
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
            seed_existing_bnodes(&s_term, &snap, &txn, &mut labels);
            seed_existing_bnodes(&t.object, &snap, &txn, &mut labels);
            let s_id = snap.lookup_term(&s_term);
            let p_id = snap.lookup_term(&p_term);
            let o_id = snap.lookup_term(&t.object);
            if let (Some(s), Some(p), Some(o), Some(g)) = (s_id, p_id, o_id, graph_id) {
                txn.delete([s, p, o, g])?;
            }
        }

        for t in &self.added {
            // Preserve existing stored blank nodes (top-level or nested inside triple
            // terms) when referenced in `added`.
            let s_term: Term = t.subject.clone().into();
            seed_existing_bnodes(&s_term, &snap, &txn, &mut labels);
            seed_existing_bnodes(&t.object, &snap, &txn, &mut labels);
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
    /// Backward/forward deletion visited or was estimated to visit more rule instances than
    /// its work bound allows.
    VisitBoundExceeded {
        visited: u64,
        limit: u64,
        estimated: bool,
    },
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
            FallbackReason::VisitBoundExceeded {
                visited,
                limit,
                estimated,
            } => {
                if *estimated {
                    write!(
                        f,
                        "the deletion is estimated to visit {visited} rule instances, past the \
                         bound of {limit} for the closure, which costs more than a full run"
                    )
                } else {
                    write!(
                        f,
                        "the deletion visited more than {limit} rule instances, {} for each fact of the closure, which costs more than a full run",
                        crate::incremental::DEFAULT_VISITS_PER_FACT
                    )
                }
            }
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
    DepthBoundExceeded,
}

const MAX_BNODE_ISO_STEPS: usize = 100_000;
const MAX_BNODE_ISO_DEPTH: usize = 256;

fn collect_term_fresh_bnodes<'a>(
    term: &'a Term,
    fixed_bnodes: &HashSet<BlankNode>,
    out: &mut Vec<&'a BlankNode>,
) {
    match term {
        Term::BlankNode(b) if !fixed_bnodes.contains(b) => out.push(b),
        Term::Triple(inner) => {
            if let NamedOrBlankNode::BlankNode(b) = &inner.subject
                && !fixed_bnodes.contains(b)
            {
                out.push(b);
            }
            collect_term_fresh_bnodes(&inner.object, fixed_bnodes, out);
        }
        _ => {}
    }
}

fn triple_fresh_bnodes<'a>(t: &'a Triple, fixed_bnodes: &HashSet<BlankNode>) -> Vec<&'a BlankNode> {
    let mut out = Vec::new();
    if let NamedOrBlankNode::BlankNode(b) = &t.subject
        && !fixed_bnodes.contains(b)
    {
        out.push(b);
    }
    collect_term_fresh_bnodes(&t.object, fixed_bnodes, &mut out);
    out
}

fn term_has_fresh_bnode(term: &Term, fixed_bnodes: &HashSet<BlankNode>) -> bool {
    let mut stack = vec![term];
    while let Some(cur) = stack.pop() {
        match cur {
            Term::BlankNode(b) if !fixed_bnodes.contains(b) => return true,
            Term::Triple(inner) => {
                if let NamedOrBlankNode::BlankNode(b) = &inner.subject
                    && !fixed_bnodes.contains(b)
                {
                    return true;
                }
                stack.push(&inner.object);
            }
            _ => {}
        }
    }
    false
}

fn triple_has_fresh_bnode(t: &Triple, fixed_bnodes: &HashSet<BlankNode>) -> bool {
    if let NamedOrBlankNode::BlankNode(b) = &t.subject
        && !fixed_bnodes.contains(b)
    {
        return true;
    }
    term_has_fresh_bnode(&t.object, fixed_bnodes)
}

fn term_contains_fresh_target(
    term: &Term,
    target: &BlankNode,
    fixed_bnodes: &HashSet<BlankNode>,
) -> bool {
    let mut stack = vec![term];
    while let Some(cur) = stack.pop() {
        match cur {
            Term::BlankNode(b) if b == target && !fixed_bnodes.contains(b) => return true,
            Term::Triple(inner) => {
                if let NamedOrBlankNode::BlankNode(b) = &inner.subject
                    && b == target
                    && !fixed_bnodes.contains(b)
                {
                    return true;
                }
                stack.push(&inner.object);
            }
            _ => {}
        }
    }
    false
}

fn triple_contains_fresh_target(
    t: &Triple,
    target: &BlankNode,
    fixed_bnodes: &HashSet<BlankNode>,
) -> bool {
    if let NamedOrBlankNode::BlankNode(b) = &t.subject
        && b == target
        && !fixed_bnodes.contains(b)
    {
        return true;
    }
    term_contains_fresh_target(&t.object, target, fixed_bnodes)
}

fn subject_display_bytes(s: &NamedOrBlankNode) -> usize {
    match s {
        NamedOrBlankNode::NamedNode(n) => n.as_str().len().saturating_add(2),
        NamedOrBlankNode::BlankNode(b) => b.as_str().len().saturating_add(2),
    }
}

fn term_display_bytes(term: &Term) -> usize {
    let mut total = 0usize;
    let mut stack = vec![term];
    while let Some(cur) = stack.pop() {
        match cur {
            Term::NamedNode(n) => {
                total = total.saturating_add(n.as_str().len().saturating_add(2));
            }
            Term::BlankNode(b) => {
                total = total.saturating_add(b.as_str().len().saturating_add(2));
            }
            Term::Literal(l) => {
                let extra = l.language().map_or_else(
                    || l.datatype().as_str().len().saturating_add(4),
                    |lang| lang.len().saturating_add(1),
                );
                total =
                    total.saturating_add(l.value().len().saturating_add(extra).saturating_add(4));
            }
            Term::Triple(inner) => {
                total = total
                    .saturating_add(subject_display_bytes(&inner.subject))
                    .saturating_add(inner.predicate.as_str().len())
                    .saturating_add(12);
                stack.push(&inner.object);
            }
        }
    }
    total
}

/// Signature of a fresh blank node based only on ground (non-fresh) neighbours.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SigSlot {
    FreshSelf,
    FreshOther,
    Ground(String),
}

fn term_sig_slot_bytes(term: &Term, fixed_bnodes: &HashSet<BlankNode>) -> usize {
    match term {
        Term::BlankNode(tb) if !fixed_bnodes.contains(tb) => 0,
        Term::Triple(_) if term_has_fresh_bnode(term, fixed_bnodes) => 0,
        other => term_display_bytes(other),
    }
}

fn term_sig_slot(term: &Term, b: &BlankNode, fixed_bnodes: &HashSet<BlankNode>) -> SigSlot {
    match term {
        Term::BlankNode(tb) if !fixed_bnodes.contains(tb) => {
            if tb == b {
                SigSlot::FreshSelf
            } else {
                SigSlot::FreshOther
            }
        }
        Term::Triple(_) => {
            if !term_has_fresh_bnode(term, fixed_bnodes) {
                SigSlot::Ground(term.to_string())
            } else if term_contains_fresh_target(term, b, fixed_bnodes) {
                SigSlot::FreshSelf
            } else {
                SigSlot::FreshOther
            }
        }
        other => SigSlot::Ground(other.to_string()),
    }
}

type BNodeSig = Vec<(SigSlot, String, SigSlot)>;

fn bnode_ground_signature_budgeted(
    b: &BlankNode,
    triples: &[&Triple],
    fixed_bnodes: &HashSet<BlankNode>,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<(BNodeSig, Option<Held>)> {
    let mut sig_held = budget.map(Held::new);
    let mut sig: BNodeSig = Vec::new();
    for &t in triples {
        if !triple_contains_fresh_target(t, b, fixed_bnodes) {
            continue;
        }
        let s_bytes = match &t.subject {
            NamedOrBlankNode::BlankNode(sb) if !fixed_bnodes.contains(sb) => 0,
            other => subject_display_bytes(other),
        };
        let p_bytes = t.predicate.as_str().len();
        let o_bytes = term_sig_slot_bytes(&t.object, fixed_bnodes);
        room_for_vec_opt(&mut sig_held, &mut sig)?;
        charge_opt(
            &mut sig_held,
            s_bytes.saturating_add(p_bytes).saturating_add(o_bytes),
        )?;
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
        let o_slot = term_sig_slot(&t.object, b, fixed_bnodes);
        sig.push((s_slot, t.predicate.as_str().to_string(), o_slot));
    }
    sig.sort_unstable();
    Ok((sig, sig_held))
}

fn map_term(term: &Term, mapping: &HashMap<&BlankNode, &BlankNode>) -> Term {
    match term {
        Term::BlankNode(b) => match mapping.get(b) {
            Some(mapped) => Term::BlankNode((*mapped).clone()),
            None => term.clone(),
        },
        Term::Triple(inner) => {
            let s = match &inner.subject {
                NamedOrBlankNode::BlankNode(b) => match mapping.get(b) {
                    Some(mapped) => NamedOrBlankNode::BlankNode((*mapped).clone()),
                    None => inner.subject.clone(),
                },
                other => other.clone(),
            };
            let o = map_term(&inner.object, mapping);
            Term::Triple(Box::new(Triple::new(s, inner.predicate.clone(), o)))
        }
        other => other.clone(),
    }
}

fn map_triple(t: &Triple, mapping: &HashMap<&BlankNode, &BlankNode>) -> Option<Triple> {
    let s = match &t.subject {
        NamedOrBlankNode::BlankNode(b) => match mapping.get(b) {
            Some(mapped) => NamedOrBlankNode::BlankNode((*mapped).clone()),
            None => t.subject.clone(),
        },
        other => other.clone(),
    };
    let o = map_term(&t.object, mapping);
    Some(Triple::new(s, t.predicate.clone(), o))
}

fn charge_opt(held: &mut Option<Held>, bytes: usize) -> anyhow::Result<()> {
    if let Some(h) = held.as_mut() {
        h.try_grow(bytes)?;
    }
    Ok(())
}

fn room_for_key_opt(
    held: &mut Option<Held>,
    cap: usize,
    len: usize,
    elem: usize,
) -> anyhow::Result<()> {
    let Some(h) = held.as_mut() else {
        return Ok(());
    };
    let to = table_grown(cap, len, 1);
    if to != cap {
        h.try_grow(table_bytes(to, elem))?;
        h.shrink(table_bytes(cap, elem));
    }
    Ok(())
}

fn room_for_vec_opt<T>(held: &mut Option<Held>, vec: &mut Vec<T>) -> anyhow::Result<()> {
    let Some(h) = held.as_mut() else {
        return Ok(());
    };
    if vec.len() == vec.capacity() {
        let elem = size_of::<T>();
        let old = vec.capacity();
        let new = old.saturating_mul(2).max(4);
        let new_bytes = new
            .checked_mul(elem)
            .ok_or_else(|| anyhow::anyhow!("vector allocation size overflow"))?;
        h.try_grow(new_bytes)?;
        vec.reserve_exact(new - vec.len());
        h.shrink(old.saturating_mul(elem));
    }
    Ok(())
}

fn check_bnode_isomorphism_budgeted(
    maintained: &[&Triple],
    reference: &[&Triple],
    fixed_bnodes: &HashSet<BlankNode>,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<BNodeIso> {
    if maintained.is_empty() && reference.is_empty() {
        return Ok(BNodeIso::Isomorphic);
    }
    if maintained.len() != reference.len() {
        return Ok(BNodeIso::NotIsomorphic);
    }
    let mut iso_held = budget.map(Held::new);

    let m_nodes: Vec<&BlankNode> = {
        let mut s_held = budget.map(Held::new);
        let mut s: HashSet<&BlankNode> = HashSet::new();
        for t in maintained {
            for b in triple_fresh_bnodes(t, fixed_bnodes) {
                if !s.contains(b) {
                    room_for_key_opt(&mut s_held, s.capacity(), s.len(), size_of::<&BlankNode>())?;
                    s.insert(b);
                }
            }
        }
        let vec_bytes = s
            .len()
            .checked_mul(size_of::<&BlankNode>())
            .ok_or_else(|| anyhow::anyhow!("blank-node vector allocation overflow"))?;
        charge_opt(&mut iso_held, vec_bytes)?;
        let mut v: Vec<&BlankNode> = Vec::with_capacity(s.len());
        v.extend(s);
        drop(s_held);
        v.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        v
    };
    let r_nodes: Vec<&BlankNode> = {
        let mut s_held = budget.map(Held::new);
        let mut s: HashSet<&BlankNode> = HashSet::new();
        for t in reference {
            for b in triple_fresh_bnodes(t, fixed_bnodes) {
                if !s.contains(b) {
                    room_for_key_opt(&mut s_held, s.capacity(), s.len(), size_of::<&BlankNode>())?;
                    s.insert(b);
                }
            }
        }
        let vec_bytes = s
            .len()
            .checked_mul(size_of::<&BlankNode>())
            .ok_or_else(|| anyhow::anyhow!("blank-node vector allocation overflow"))?;
        charge_opt(&mut iso_held, vec_bytes)?;
        let mut v: Vec<&BlankNode> = Vec::with_capacity(s.len());
        v.extend(s);
        drop(s_held);
        v.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        v
    };
    if m_nodes.len() != r_nodes.len() {
        return Ok(BNodeIso::NotIsomorphic);
    }
    if m_nodes.len() > MAX_BNODE_ISO_DEPTH {
        return Ok(BNodeIso::DepthBoundExceeded);
    }

    // Group reference blank nodes by ground signature into an indexed table so each
    // maintained node references its candidate group by index (O(N) space, never cloning
    // shared candidate lists per maintained node). Every signature is admitted under
    // `budget` before allocating its strings.
    let mut sig_to_group: BTreeMap<BNodeSig, usize> = BTreeMap::new();
    let mut sig_helds: Vec<Option<Held>> = Vec::new();
    let mut r_groups: Vec<Vec<&BlankNode>> = Vec::new();
    for &rb in &r_nodes {
        let (sig, sig_held) = bnode_ground_signature_budgeted(rb, reference, fixed_bnodes, budget)?;
        if let Some(&gid) = sig_to_group.get(&sig) {
            drop(sig);
            drop(sig_held);
            room_for_vec_opt(&mut iso_held, &mut r_groups[gid])?;
            r_groups[gid].push(rb);
        } else {
            room_for_vec_opt(&mut iso_held, &mut r_groups)?;
            charge_opt(
                &mut iso_held,
                size_of::<BNodeSig>() + size_of::<usize>() + 32 + size_of::<&BlankNode>(),
            )?;
            let gid = r_groups.len();
            sig_to_group.insert(sig, gid);
            sig_helds.push(sig_held);
            r_groups.push(vec![rb]);
        }
    }

    let order_bytes = m_nodes
        .len()
        .checked_mul(size_of::<(&BlankNode, usize)>())
        .ok_or_else(|| anyhow::anyhow!("blank-node order allocation overflow"))?;
    charge_opt(&mut iso_held, order_bytes)?;
    let mut m_order: Vec<(&BlankNode, usize)> = Vec::with_capacity(m_nodes.len());
    for &mb in &m_nodes {
        let (sig, sig_held) =
            bnode_ground_signature_budgeted(mb, maintained, fixed_bnodes, budget)?;
        let Some(&gid) = sig_to_group.get(&sig) else {
            drop(sig);
            drop(sig_held);
            return Ok(BNodeIso::NotIsomorphic);
        };
        drop(sig);
        drop(sig_held);
        m_order.push((mb, gid));
    }
    drop(sig_to_group);
    drop(sig_helds);
    // Assign most-constrained blank nodes first to minimize branching.
    m_order.sort_unstable_by_key(|(_, gid)| r_groups[*gid].len());

    // Precompute incident triples for each maintained fresh blank node, charging table
    // and vector growth before allocation.
    let mut incident: HashMap<&BlankNode, Vec<&Triple>> = HashMap::new();
    for &t in maintained {
        for b in triple_fresh_bnodes(t, fixed_bnodes) {
            if !incident.contains_key(b) {
                room_for_key_opt(
                    &mut iso_held,
                    incident.capacity(),
                    incident.len(),
                    size_of::<(&BlankNode, Vec<&Triple>)>(),
                )?;
                incident.insert(b, Vec::new());
            }
            let list = incident.get_mut(b).expect("inserted");
            room_for_vec_opt(&mut iso_held, list)?;
            list.push(t);
        }
    }
    let lookup_bytes = table_bytes(table_capacity(reference.len()), size_of::<&Triple>())
        .checked_add(table_bytes(
            table_capacity(m_order.len()),
            size_of::<(&BlankNode, &BlankNode)>(),
        ))
        .and_then(|b| {
            b.checked_add(table_bytes(
                table_capacity(m_order.len()),
                size_of::<&BlankNode>(),
            ))
        })
        .ok_or_else(|| anyhow::anyhow!("isomorphism lookup allocation overflow"))?;
    charge_opt(&mut iso_held, lookup_bytes)?;
    let ref_set: HashSet<&Triple> = reference.iter().copied().collect();

    let mut mapping: HashMap<&BlankNode, &BlankNode> = HashMap::with_capacity(m_order.len());
    let mut used_ref: HashSet<&BlankNode> = HashSet::with_capacity(m_order.len());
    let mut steps = 0usize;

    #[allow(clippy::too_many_arguments)]
    fn dfs<'a>(
        idx: usize,
        m_order: &[(&'a BlankNode, usize)],
        r_groups: &[Vec<&'a BlankNode>],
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
        if idx >= MAX_BNODE_ISO_DEPTH {
            return BNodeIso::DepthBoundExceeded;
        }
        let (mb, gid) = m_order[idx];
        for &rb in &r_groups[gid] {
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
                    let all_mapped = triple_fresh_bnodes(t, fixed_bnodes)
                        .iter()
                        .all(|b| mapping.contains_key(b));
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
                    r_groups,
                    incident,
                    ref_set,
                    fixed_bnodes,
                    mapping,
                    used_ref,
                    steps,
                ) {
                    BNodeIso::Isomorphic => return BNodeIso::Isomorphic,
                    BNodeIso::StepBoundExceeded => return BNodeIso::StepBoundExceeded,
                    BNodeIso::DepthBoundExceeded => return BNodeIso::DepthBoundExceeded,
                    BNodeIso::NotIsomorphic => {}
                }
            }
            mapping.remove(mb);
            used_ref.remove(rb);
        }
        BNodeIso::NotIsomorphic
    }

    let result = dfs(
        0,
        &m_order,
        &r_groups,
        &incident,
        &ref_set,
        fixed_bnodes,
        &mut mapping,
        &mut used_ref,
        &mut steps,
    );
    drop(iso_held);
    Ok(result)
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
    verify_rdf_graph_parity_budgeted(
        maintained,
        reference,
        fixed_bnodes,
        reported_count,
        reference_epoch,
        reference_budget,
        max_diff_samples,
        zset_mismatch,
        None,
    )
    .expect("unbudgeted parity comparison cannot fail memory admission")
}

#[allow(clippy::too_many_arguments)]
fn verify_rdf_graph_parity_budgeted(
    maintained: &HashSet<Triple>,
    reference: &HashSet<Triple>,
    fixed_bnodes: &HashSet<BlankNode>,
    reported_count: u64,
    reference_epoch: DerivationEpoch,
    reference_budget: BudgetReport,
    max_diff_samples: usize,
    zset_mismatch: Option<String>,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<ParityReport> {
    let mut scratch_held = budget.map(Held::new);
    let mut m_ground: HashSet<&Triple> = HashSet::new();
    let mut m_fresh: Vec<&Triple> = Vec::new();
    for t in maintained {
        if triple_has_fresh_bnode(t, fixed_bnodes) {
            room_for_vec_opt(&mut scratch_held, &mut m_fresh)?;
            m_fresh.push(t);
        } else {
            if !m_ground.contains(t) {
                room_for_key_opt(
                    &mut scratch_held,
                    m_ground.capacity(),
                    m_ground.len(),
                    size_of::<&Triple>(),
                )?;
            }
            m_ground.insert(t);
        }
    }
    let mut r_ground: HashSet<&Triple> = HashSet::new();
    let mut r_fresh: Vec<&Triple> = Vec::new();
    for t in reference {
        if triple_has_fresh_bnode(t, fixed_bnodes) {
            room_for_vec_opt(&mut scratch_held, &mut r_fresh)?;
            r_fresh.push(t);
        } else {
            if !r_ground.contains(t) {
                room_for_key_opt(
                    &mut scratch_held,
                    r_ground.capacity(),
                    r_ground.len(),
                    size_of::<&Triple>(),
                )?;
            }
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
    match check_bnode_isomorphism_budgeted(&m_fresh, &r_fresh, fixed_bnodes, budget)? {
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
        BNodeIso::DepthBoundExceeded => {
            unsupported_reason = Some(format!(
                "blank-node graph isomorphism exceeded {MAX_BNODE_ISO_DEPTH} recursion depth ({} maintained, {} reference fresh-bnode triples)",
                m_fresh.len(),
                r_fresh.len()
            ));
        }
    }
    drop(scratch_held);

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
    Ok(ParityReport {
        checked: true,
        passed,
        reference_epoch,
        reference_budget,
        mismatch,
        unsupported_reason,
    })
}

/// Approximate heap bytes owned by an RDF [`Term`], iteratively descending into nested
/// RDF 1.2 triple terms without allocating, including literal datatype/language storage.
pub(crate) fn term_approx_bytes(mut cur: &Term) -> usize {
    let mut total = 0usize;
    loop {
        match cur {
            Term::NamedNode(n) => {
                return total.saturating_add(n.as_str().len());
            }
            Term::BlankNode(b) => {
                return total.saturating_add(b.as_str().len());
            }
            Term::Literal(l) => {
                return total
                    .saturating_add(l.value().len())
                    .saturating_add(l.language().map_or(0, str::len))
                    .saturating_add(l.datatype().as_str().len())
                    .saturating_add(16);
            }
            Term::Triple(inner) => {
                let s = match &inner.subject {
                    NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
                    NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
                };
                total = total
                    .saturating_add(size_of::<Triple>())
                    .saturating_add(s)
                    .saturating_add(inner.predicate.as_str().len())
                    .saturating_add(32);
                cur = &inner.object;
            }
        }
    }
}

pub(crate) fn triple_approx_bytes(t: &Triple) -> usize {
    let s = match &t.subject {
        NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
        NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
    };
    let p = t.predicate.as_str().len();
    let o = term_approx_bytes(&t.object);
    size_of::<Triple>()
        .saturating_add(s)
        .saturating_add(p)
        .saturating_add(o)
        .saturating_add(32)
}

fn quad_approx_bytes(q: &Quad) -> usize {
    let s = match &q.subject {
        NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
        NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
    };
    let p = q.predicate.as_str().len();
    let o = term_approx_bytes(&q.object);
    let g = match &q.graph_name {
        GraphName::NamedNode(n) => n.as_str().len(),
        GraphName::BlankNode(b) => b.as_str().len(),
        GraphName::DefaultGraph => 0,
    };
    size_of::<Quad>()
        .saturating_add(s)
        .saturating_add(p)
        .saturating_add(o)
        .saturating_add(g)
        .saturating_add(32)
}

/// Stream GSPO keys for `graph_id` from `snap` without allocating an upfront `Vec<Key>`,
/// stopping immediately if `visit` returns `Err`.
fn stream_graph_keys(
    snap: &Snapshot,
    graph_id: Id,
    mut visit: impl FnMut([u64; 4]) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut err: Option<anyhow::Error> = None;
    snap.scan(Perm::Gspo, &[graph_id.0], |c| {
        if err.is_some() {
            return Ok(false);
        }
        match c {
            Chunk::Block(b, s, e) => {
                for i in s..e {
                    if let Err(e) = visit(b.key(i)) {
                        err = Some(e);
                        return Ok(false);
                    }
                }
            }
            Chunk::Row(k) => {
                if let Err(e) = visit(k) {
                    err = Some(e);
                    return Ok(false);
                }
            }
        }
        Ok(true)
    })?;
    if let Some(e) = err {
        return Err(e);
    }
    Ok(())
}

fn reconcile_held_opt(held: &mut Option<Held>, target_bytes: usize) -> anyhow::Result<()> {
    if let Some(h) = held.as_mut() {
        if target_bytes > h.bytes() {
            h.try_grow(target_bytes - h.bytes())?;
        } else if target_bytes < h.bytes() {
            h.shrink(h.bytes() - target_bytes);
        }
    }
    Ok(())
}

fn merge_held_opt(dest: &mut Option<Held>, src: Option<Held>) -> anyhow::Result<()> {
    if let (Some(dst), Some(mut src)) = (dest.as_mut(), src) {
        dst.try_merge(&mut src)?;
    }
    Ok(())
}

/// Decode one term from `snap` after admitting base-vocabulary reconstruction scratch and
/// the decoded term's peak heap bytes against `budget` (when present).
pub(crate) fn decode_snapshot_term_admitted(
    snap: &Snapshot,
    id: Id,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<(Option<Term>, Option<Held>)> {
    let Some(budget) = budget else {
        return Ok((snap.term(id), None));
    };
    let slot = size_of::<Term>();
    let mut retained = Held::new(budget);
    let mut decode = |key: &[u8]| -> anyhow::Result<Term> {
        let bytes =
            usize::try_from(sparkles_core::id::key_decode_bytes(key)?).unwrap_or(usize::MAX);
        retained.try_grow(bytes.saturating_add(slot))?;
        Ok(sparkles_core::id::key_to_term(key))
    };
    let term = match id.tag() {
        Tag::Vocab => {
            let scratch = std::cell::RefCell::new(Held::new(budget));
            snap.generation.vocab.get_with_controlled_capacity(
                id.payload(),
                |old, new| -> anyhow::Result<()> {
                    Ok(scratch.borrow_mut().try_set(old.saturating_add(new))?)
                },
                |capacity| Ok(scratch.borrow_mut().try_set(capacity)?),
                decode,
            )?
        }
        Tag::Delta => snap
            .generation
            .dvocab
            .with(|vocab| vocab.get(id.payload()).map(&mut decode).transpose())?,
        Tag::Undef | Tag::Special | Tag::Local => None,
        _ => {
            retained.try_grow(sparkles_core::id::inline_decode_peak_bytes(id.tag()))?;
            snap.term(id)
        }
    };
    let mut retained_opt = Some(retained);
    let live = term.as_ref().map_or(0, term_approx_bytes);
    reconcile_held_opt(&mut retained_opt, live)?;
    Ok((term, retained_opt))
}

/// Decode a triple of snapshot IDs after admitting scratch and owned output under `budget`.
fn decode_snapshot_triple_admitted(
    snap: &Snapshot,
    ids: [Id; 3],
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<Option<(Triple, Option<Held>)>> {
    let (Some(s_term), mut held) = decode_snapshot_term_admitted(snap, ids[0], budget)? else {
        return Ok(None);
    };
    let s = match s_term {
        Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
        Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
        _ => return Ok(None),
    };
    let (Some(p_term), p_held) = decode_snapshot_term_admitted(snap, ids[1], budget)? else {
        return Ok(None);
    };
    let Term::NamedNode(p) = p_term else {
        return Ok(None);
    };
    merge_held_opt(&mut held, p_held)?;
    let (Some(o_term), o_held) = decode_snapshot_term_admitted(snap, ids[2], budget)? else {
        return Ok(None);
    };
    merge_held_opt(&mut held, o_held)?;
    let triple = Triple::new(s, p, o_term);
    reconcile_held_opt(&mut held, triple_approx_bytes(&triple))?;
    Ok(Some((triple, held)))
}

/// Decode a quad of snapshot IDs after admitting scratch and owned output under `budget`.
fn decode_snapshot_quad_admitted(
    snap: &Snapshot,
    q: &[Id; 4],
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<Option<(Quad, Option<Held>)>> {
    let Some((triple, mut held)) =
        decode_snapshot_triple_admitted(snap, [q[0], q[1], q[2]], budget)?
    else {
        return Ok(None);
    };
    let g = if q[3] == Id::DEFAULT_GRAPH {
        GraphName::DefaultGraph
    } else {
        let (Some(g_term), g_held) = decode_snapshot_term_admitted(snap, q[3], budget)? else {
            return Ok(None);
        };
        merge_held_opt(&mut held, g_held)?;
        match g_term {
            Term::NamedNode(n) => GraphName::NamedNode(n),
            Term::BlankNode(b) => GraphName::BlankNode(b),
            _ => return Ok(None),
        }
    };
    let quad = Quad::new(triple.subject, triple.predicate, triple.object, g);
    reconcile_held_opt(&mut held, quad_approx_bytes(&quad))?;
    Ok(Some((quad, held)))
}

/// Read the triples currently materialized in [`INFERRED_GRAPH`] at `snap` as decoded
/// [`Triple`] values.
pub fn read_inferred_triples_typed(snap: &Snapshot) -> anyhow::Result<HashSet<Triple>> {
    Ok(read_inferred_triples_budgeted(snap, None)?.0)
}

pub(crate) fn read_inferred_triples_budgeted(
    snap: &Snapshot,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<(HashSet<Triple>, Option<Held>)> {
    let mut held = budget.map(Held::new);
    let Some(g) = snap.lookup_iri(INFERRED_GRAPH) else {
        return Ok((HashSet::new(), held));
    };
    let mut out = HashSet::new();
    stream_graph_keys(snap, g, |k| {
        let q = Perm::Gspo.to_quad(&k);
        let (t, t_held) = decode_snapshot_triple_admitted(snap, [q[0], q[1], q[2]], budget)?
            .ok_or_else(|| anyhow::anyhow!("inferred quad could not be decoded at snapshot"))?;
        if !out.contains(&t) {
            room_for_key_opt(&mut held, out.capacity(), out.len(), size_of::<Triple>())?;
            merge_held_opt(&mut held, t_held)?;
            out.insert(t);
        }
        Ok(())
    })?;
    Ok((out, held))
}

/// Independently read the staged [`INFERRED_GRAPH`] triples directly from `txn`,
/// combining `txn.view()` (base + transactional delta) with any buffered bulk inserts in
/// `txn.staged_bulk_quads()`, and returning the [`Held`] guard so the set stays charged
/// for its full lifetime.
pub(crate) fn read_staged_inferred_triples_budgeted(
    txn: &WriteTxn<'_>,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<(HashSet<Triple>, Option<Held>)> {
    let view = txn.view();
    let mut held = budget.map(Held::new);
    let Some(g) = view.lookup_iri(INFERRED_GRAPH) else {
        return Ok((HashSet::new(), held));
    };
    let mut out = HashSet::new();
    stream_graph_keys(&view, g, |k| {
        let q = Perm::Gspo.to_quad(&k);
        let (t, t_held) = decode_snapshot_triple_admitted(&view, [q[0], q[1], q[2]], budget)?
            .ok_or_else(|| anyhow::anyhow!("staged inferred quad could not be decoded"))?;
        if !out.contains(&t) {
            room_for_key_opt(&mut held, out.capacity(), out.len(), size_of::<Triple>())?;
            merge_held_opt(&mut held, t_held)?;
            out.insert(t);
        }
        Ok(())
    })?;
    for q_ids in txn.staged_bulk_quads() {
        if q_ids[3] != g {
            continue;
        }
        let (t, t_held) =
            decode_snapshot_triple_admitted(&view, [q_ids[0], q_ids[1], q_ids[2]], budget)?
                .ok_or_else(|| anyhow::anyhow!("staged bulk inferred quad could not be decoded"))?;
        if !out.contains(&t) {
            room_for_key_opt(&mut held, out.capacity(), out.len(), size_of::<Triple>())?;
            merge_held_opt(&mut held, t_held)?;
            out.insert(t);
        }
    }
    Ok((out, held))
}

/// Validate that every emitted snapshot-ID Z-set entry decodes cleanly in `snap`, matches
/// `expected` one-to-one with no duplicates, and agrees with `INFERRED_GRAPH` membership
/// in `snap` plus any buffered `bulk_quads` (`+1` present, `-1` absent), admitting maps
/// and decoded terms under `budget` before allocation.
pub(crate) fn validate_emitted_zset_in_txn(
    snap: &Snapshot,
    bulk_quads: &[[Id; 4]],
    zset: &[TripleZSetEntry],
    expected: &[(Triple, i64)],
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<Option<String>> {
    if zset.len() != expected.len() {
        return Ok(Some(format!(
            "emitted zset length {} does not match verified transition length {}",
            zset.len(),
            expected.len()
        )));
    }
    let mut scratch = budget.map(Held::new);
    charge_opt(
        &mut scratch,
        table_bytes(
            table_capacity(expected.len()),
            size_of::<(&Triple, (i64, bool))>(),
        ),
    )?;
    let mut expected_map: HashMap<&Triple, (i64, bool)> = HashMap::with_capacity(expected.len());
    for (t, w) in expected {
        expected_map.insert(t, (*w, false));
    }
    let inferred_g = snap.lookup_iri(INFERRED_GRAPH);
    let mut bulk_inferred: HashSet<[Id; 4]> = HashSet::new();
    if let Some(g) = inferred_g {
        for &q in bulk_quads {
            if q[3] == g && !bulk_inferred.contains(&q) {
                room_for_key_opt(
                    &mut scratch,
                    bulk_inferred.capacity(),
                    bulk_inferred.len(),
                    size_of::<[Id; 4]>(),
                )?;
                bulk_inferred.insert(q);
            }
        }
    }
    for &(ids, weight) in zset {
        let (Some(s_term), _s_held) = decode_snapshot_term_admitted(snap, ids[0], budget)? else {
            return Ok(Some(format!(
                "emitted zset subject id {:?} missing from published generation",
                ids[0]
            )));
        };
        let (Some(p_term), _p_held) = decode_snapshot_term_admitted(snap, ids[1], budget)? else {
            return Ok(Some(format!(
                "emitted zset predicate id {:?} missing from published generation",
                ids[1]
            )));
        };
        let (Some(o_term), _o_held) = decode_snapshot_term_admitted(snap, ids[2], budget)? else {
            return Ok(Some(format!(
                "emitted zset object id {:?} missing from published generation",
                ids[2]
            )));
        };
        let s = match s_term {
            Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
            Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
            other => {
                return Ok(Some(format!(
                    "emitted zset triple has non-subject term {other}"
                )));
            }
        };
        let Term::NamedNode(p) = p_term else {
            return Ok(Some(format!(
                "emitted zset triple has non-IRI predicate {p_term}"
            )));
        };
        let triple = Triple::new(s, p, o_term);
        match expected_map.get_mut(&triple) {
            Some((_, true)) => {
                return Ok(Some(format!(
                    "emitted zset contained duplicate triple {triple} in published generation"
                )));
            }
            Some((ew, seen)) if *ew == weight => {
                *seen = true;
            }
            Some((ew, _)) => {
                let ew = *ew;
                return Ok(Some(format!(
                    "emitted zset weight {weight} for {triple} did not match verified weight {ew}"
                )));
            }
            None => {
                return Ok(Some(format!(
                    "emitted zset triple {triple} (weight {weight}) was not in verified transition"
                )));
            }
        }
        let present = match inferred_g {
            Some(g) => {
                let q = [ids[0], ids[1], ids[2], g];
                bulk_inferred.contains(&q) || snap.contains(&q)?
            }
            None => false,
        };
        if weight == 1 && !present {
            return Ok(Some(format!(
                "emitted zset +1 triple {triple} is absent from published INFERRED_GRAPH"
            )));
        }
        if weight == -1 && present {
            return Ok(Some(format!(
                "emitted zset -1 triple {triple} is still present in published INFERRED_GRAPH"
            )));
        }
    }
    Ok(None)
}

/// Validate that every emitted snapshot-ID Z-set entry decodes cleanly in `snap`, matches
/// `expected` one-to-one with no duplicates, and agrees with `INFERRED_GRAPH` membership
/// in `snap` (`+1` present, `-1` absent).
pub(crate) fn validate_emitted_zset_in_snapshot_budgeted(
    snap: &Snapshot,
    zset: &[TripleZSetEntry],
    expected: &[(Triple, i64)],
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<Option<String>> {
    validate_emitted_zset_in_txn(snap, &[], zset, expected, budget)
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
    verify_triple_zset_transition_budgeted(pre, post, zset, None)
        .expect("unbudgeted zset transition check cannot fail memory admission")
}

fn verify_triple_zset_transition_budgeted(
    pre: &HashSet<Triple>,
    post: &HashSet<Triple>,
    zset: &[(Triple, i64)],
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<Option<String>> {
    let mut scratch = budget.map(Held::new);
    let mut expected: HashSet<Triple> = HashSet::new();
    for t in pre {
        room_for_key_opt(
            &mut scratch,
            expected.capacity(),
            expected.len(),
            size_of::<Triple>(),
        )?;
        charge_opt(&mut scratch, triple_approx_bytes(t))?;
        expected.insert(t.clone());
    }
    let mut seen: HashSet<&Triple> = HashSet::new();
    for (t, weight) in zset {
        if !seen.contains(t) {
            room_for_key_opt(
                &mut scratch,
                seen.capacity(),
                seen.len(),
                size_of::<&Triple>(),
            )?;
            seen.insert(t);
        } else {
            return Ok(Some(format!("zset emitted duplicate transition for {t}")));
        }
        match *weight {
            1 => {
                if expected.contains(t) {
                    return Ok(Some(format!(
                        "zset added triple already present before update: {t}"
                    )));
                }
                room_for_key_opt(
                    &mut scratch,
                    expected.capacity(),
                    expected.len(),
                    size_of::<Triple>(),
                )?;
                charge_opt(&mut scratch, triple_approx_bytes(t))?;
                expected.insert(t.clone());
            }
            -1 => {
                if !expected.remove(t) {
                    return Ok(Some(format!(
                        "zset removed triple absent before update: {t}"
                    )));
                }
            }
            w => {
                return Ok(Some(format!("zset emitted unexpected weight {w} for {t}")));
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

fn insert_bnode_admitted(
    bnode: BlankNode,
    out: &mut HashSet<BlankNode>,
    held: &mut Option<Held>,
) -> anyhow::Result<()> {
    if !out.contains(&bnode) {
        room_for_key_opt(held, out.capacity(), out.len(), size_of::<BlankNode>())?;
        charge_opt(held, bnode.as_str().len().saturating_add(16))?;
        out.insert(bnode);
    }
    Ok(())
}

/// Inspect a borrowed encoded vocabulary key for blank nodes without decoding ground
/// literals or IRIs. Triple-term framing is walked iteratively with bounds and depth
/// checks; only `b'_'` blank-node leaves construct and admit a `BlankNode`.
fn collect_key_bnodes(
    key: &[u8],
    out: &mut HashSet<BlankNode>,
    held: &mut Option<Held>,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<()> {
    let mut stack: smallvec::SmallVec<[(&[u8], usize); 16]> = smallvec::smallvec![(key, 0)];
    while let Some((part, depth)) = stack.pop() {
        match part.first() {
            Some(b'_') if part.len() == 9 => {
                let scratch = budget.map(|b| Held::try_new(b, 32)).transpose()?;
                let raw = u64::from_be_bytes(part[1..9].try_into().expect("8 bytes"));
                let label = sparkles_core::id::bnode_label(raw & sparkles_core::id::PAYLOAD_MASK);
                insert_bnode_admitted(BlankNode::new_unchecked(label), out, held)?;
                drop(scratch);
            }
            Some(b'(') if depth < sparkles_core::nesting::MAX_TRIPLE_TERMS => {
                let mut pos = 1usize;
                let mut comps: [&[u8]; 3] = [&[]; 3];
                let mut ok = true;
                for slot in &mut comps {
                    let mut len = 0u64;
                    let mut shift = 0u32;
                    let mut done = false;
                    while let Some(&next) = part.get(pos) {
                        pos += 1;
                        if shift == 63 && next > 1 {
                            ok = false;
                            break;
                        }
                        let Some(shifted) = u64::from(next & 127).checked_shl(shift) else {
                            ok = false;
                            break;
                        };
                        len |= shifted;
                        if next & 128 == 0 {
                            done = true;
                            break;
                        }
                        shift += 7;
                        if shift >= 64 {
                            ok = false;
                            break;
                        }
                    }
                    if !done || !ok {
                        ok = false;
                        break;
                    }
                    let Ok(len) = usize::try_from(len) else {
                        ok = false;
                        break;
                    };
                    let Some(end) = pos.checked_add(len) else {
                        ok = false;
                        break;
                    };
                    let Some(slice) = part.get(pos..end) else {
                        ok = false;
                        break;
                    };
                    *slot = slice;
                    pos = end;
                }
                if ok && pos == part.len() {
                    // Only subjects and objects can carry blank nodes or nested triples.
                    if matches!(comps[2].first(), Some(b'_' | b'(')) {
                        stack.push((comps[2], depth + 1));
                    }
                    if matches!(comps[0].first(), Some(b'_' | b'(')) {
                        stack.push((comps[0], depth + 1));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn collect_encoded_id_bnodes(
    snap: &Snapshot,
    id: Id,
    out: &mut HashSet<BlankNode>,
    held: &mut Option<Held>,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<()> {
    match id.tag() {
        Tag::Vocab => {
            let scratch = budget.map(|b| std::cell::RefCell::new(Held::new(b)));
            snap.generation.vocab.get_with_controlled_capacity(
                id.payload(),
                |old, new| -> anyhow::Result<()> {
                    if let Some(s) = &scratch {
                        s.borrow_mut().try_set(old.saturating_add(new))?;
                    }
                    Ok(())
                },
                |capacity| -> anyhow::Result<()> {
                    if let Some(s) = &scratch {
                        s.borrow_mut().try_set(capacity)?;
                    }
                    Ok(())
                },
                |key| collect_key_bnodes(key, out, held, budget),
            )?;
        }
        Tag::Delta => {
            if let Some(res) = snap.generation.dvocab.with(|v| {
                v.get(id.payload())
                    .map(|key| collect_key_bnodes(key, out, held, budget))
            }) {
                res?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn collect_input_bnodes_budgeted(
    snap: &Snapshot,
    inputs: &Inputs,
    profile: &Profile,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<(HashSet<BlankNode>, Option<Held>)> {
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
    let mut held = budget.map(Held::new);
    let mut out = HashSet::new();
    for g in &graphs {
        if let Some(gid) = g.id(snap) {
            stream_graph_keys(snap, gid, |k| {
                let q = Perm::Gspo.to_quad(&k);
                for id in [q[0], q[2]] {
                    match snap.term_kind(id) {
                        TermKind::BNode if id.tag() == Tag::BNode => {
                            let scratch = budget.map(|b| Held::try_new(b, 32)).transpose()?;
                            let bnode = sparkles_core::store::bnode_for(id);
                            insert_bnode_admitted(bnode, &mut out, &mut held)?;
                            drop(scratch);
                        }
                        TermKind::BNode | TermKind::Triple => {
                            collect_encoded_id_bnodes(snap, id, &mut out, &mut held, budget)?;
                        }
                        TermKind::Iri | TermKind::Literal | TermKind::Other => {}
                    }
                }
                Ok(())
            })?;
        }
    }
    Ok((out, held))
}

fn remap_term_bnodes(term: Term, map: &HashMap<String, BlankNode>, fresh_prefix: &str) -> Term {
    match term {
        Term::BlankNode(b) => match map.get(b.as_str()) {
            Some(orig) => Term::BlankNode(orig.clone()),
            None => Term::BlankNode(BlankNode::new_unchecked(format!(
                "{fresh_prefix}{}",
                b.as_str()
            ))),
        },
        Term::Triple(inner) => {
            let inner = *inner;
            let s = match inner.subject {
                NamedOrBlankNode::BlankNode(b) => match map.get(b.as_str()) {
                    Some(orig) => NamedOrBlankNode::BlankNode(orig.clone()),
                    None => NamedOrBlankNode::BlankNode(BlankNode::new_unchecked(format!(
                        "{fresh_prefix}{}",
                        b.as_str()
                    ))),
                },
                other => other,
            };
            let o = remap_term_bnodes(inner.object, map, fresh_prefix);
            Term::Triple(Box::new(Triple::new(s, inner.predicate, o)))
        }
        other => other,
    }
}

fn remap_triple_bnodes(t: Triple, map: &HashMap<String, BlankNode>, fresh_prefix: &str) -> Triple {
    let s = match t.subject {
        NamedOrBlankNode::BlankNode(b) => match map.get(b.as_str()) {
            Some(orig) => NamedOrBlankNode::BlankNode(orig.clone()),
            None => NamedOrBlankNode::BlankNode(BlankNode::new_unchecked(format!(
                "{fresh_prefix}{}",
                b.as_str()
            ))),
        },
        other => other,
    };
    let o = remap_term_bnodes(t.object, map, fresh_prefix);
    Triple::new(s, t.predicate, o)
}

/// Compute the independent bounded full-recomputation reference triple set and budget at
/// `snap`, charging input blank nodes, SHACL-AF isolated copies, reference derivation
/// (against remaining `ref_budget` headroom), and the returned triple set so every live
/// owner stays charged for its full lifetime.
#[allow(clippy::type_complexity)]
fn compute_reference_triples(
    exec: Option<&crate::pool::Exec>,
    snap: &Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    inputs: &Inputs,
    limits: &ParityLimits,
    ref_budget: &Arc<Budget>,
) -> anyhow::Result<(
    HashSet<Triple>,
    Held,
    BudgetReport,
    HashSet<BlankNode>,
    Option<Held>,
)> {
    let (fixed_bnodes, fixed_held) =
        collect_input_bnodes_budgeted(snap, inputs, profile, Some(ref_budget))?;
    let (reference, ref_held, ref_report) = match profile {
        Profile::ShaclAf(cfg) => {
            // SHACL-AF materializes inside a write transaction to intern computed terms;
            // isolate the reference recomputation in a private in-memory store copied
            // from the exact watched graphs of `snap`, charging copied quads to
            // `ref_budget` while the isolated store is live, preserving input blank-node
            // identities via the reverse label map, and placing freshly generated
            // reference blank nodes into a namespace guaranteed disjoint from preserved
            // input labels.
            let iso_held = Held::new(ref_budget);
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
            let mut iso_held_opt = Some(iso_held);
            for g in &graphs {
                if let Some(gid) = g.id(snap) {
                    stream_graph_keys(snap, gid, |k| {
                        let (q, q_held) = decode_snapshot_quad_admitted(
                            snap,
                            &Perm::Gspo.to_quad(&k),
                            Some(ref_budget),
                        )?
                        .ok_or_else(|| {
                            anyhow::anyhow!("input quad could not be decoded at snapshot")
                        })?;
                        merge_held_opt(&mut iso_held_opt, q_held)?;
                        let before_labels = labels.len();
                        let encoded = txn.encode_quad(&q, &mut labels)?;
                        if labels.len() > before_labels {
                            charge_opt(
                                &mut iso_held_opt,
                                (labels.len() - before_labels)
                                    .saturating_mul(size_of::<(String, Id)>() + 32),
                            )?;
                        }
                        txn.insert(encoded)?;
                        Ok(())
                    })?;
                }
            }
            txn.commit()?;
            let mut rev_held = Some(Held::new(ref_budget));
            charge_opt(
                &mut rev_held,
                table_bytes(
                    table_capacity(labels.len()),
                    size_of::<(String, BlankNode)>(),
                ),
            )?;
            let mut reverse_bnodes: HashMap<String, BlankNode> =
                HashMap::with_capacity(labels.len());
            for (orig_label, iso_id) in labels {
                let iso_label = sparkles_core::id::bnode_label(iso_id.payload());
                charge_opt(
                    &mut rev_held,
                    iso_label
                        .len()
                        .saturating_add(orig_label.len())
                        .saturating_add(16),
                )?;
                reverse_bnodes.insert(iso_label, BlankNode::new_unchecked(orig_label));
            }
            // Share the single `ref_budget` ceiling by passing only remaining headroom
            // into the reference derivation pass.
            let remaining_mem = limits.max_memory_bytes.map(|_| ref_budget.available());
            let opts = ReasonOptions {
                inputs: inputs.clone(),
                max_memory: remaining_mem,
                max_inferred: limits.max_inferred,
                max_iterations: limits.max_iterations,
                ..ReasonOptions::default()
            };
            let rep = match exec {
                Some(exec) => {
                    crate::materialize_with_exec(exec, &isolated, profile, extras, &opts)?
                }
                None => crate::materialize_with(&isolated, profile, extras, &opts)?,
            };
            let (raw_triples, raw_held) =
                read_inferred_triples_budgeted(&isolated.snapshot(), Some(ref_budget))?;
            drop(isolated);
            drop(iso_held_opt);
            let mut fresh_prefix = String::from("__sparkles_ref_fresh_");
            while fixed_bnodes
                .iter()
                .any(|b| b.as_str().starts_with(&fresh_prefix))
            {
                fresh_prefix.push('_');
            }
            let mut mapped_held_opt = Some(Held::new(ref_budget));
            let mut mapped = HashSet::new();
            for t in raw_triples {
                let remapped = remap_triple_bnodes(t, &reverse_bnodes, &fresh_prefix);
                if !mapped.contains(&remapped) {
                    room_for_key_opt(
                        &mut mapped_held_opt,
                        mapped.capacity(),
                        mapped.len(),
                        size_of::<Triple>(),
                    )?;
                    charge_opt(&mut mapped_held_opt, triple_approx_bytes(&remapped))?;
                    mapped.insert(remapped);
                }
            }
            drop(raw_held);
            drop(reverse_bnodes);
            drop(rev_held);
            (mapped, mapped_held_opt.expect("ref budget held"), rep)
        }
        _ => {
            let opts = ReasonOptions {
                inputs: inputs.clone(),
                max_memory: limits.max_memory_bytes,
                max_inferred: limits.max_inferred,
                max_iterations: limits.max_iterations,
                ..ReasonOptions::default()
            };
            match exec {
                Some(exec) => crate::infer_set_with_exec(
                    exec,
                    snap.clone(),
                    profile,
                    extras,
                    &opts,
                    ref_budget,
                )?,
                None => {
                    crate::infer_set_with_extras(snap.clone(), profile, extras, &opts, ref_budget)?
                }
            }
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
    Ok((
        reference,
        ref_held,
        ref_budget_report,
        fixed_bnodes,
        fixed_held,
    ))
}

/// Pre-commit parity verification invoked from `finish()` while the writer lock is still
/// held. Reads the staged [`INFERRED_GRAPH`] independently from `txn` (including buffered
/// bulk inserts), verifies the signed incremental Z-set against that independent staged
/// graph, and compares it against bounded full recomputation on the exact locked `snap`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_precommit_parity(
    exec: &crate::pool::Exec,
    store: &Store,
    txn: &WriteTxn<'_>,
    snap: &Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    inputs: &Inputs,
    reported_count: u64,
    method: Method,
    change_triples: Option<&[(Triple, i64)]>,
    orig_id_change: Option<&[TripleZSetEntry]>,
    parity_cfg: &ParityConfig,
) -> anyhow::Result<ParityReport> {
    verify_staged_txn_parity_inner(
        Some(exec),
        store,
        txn,
        snap,
        profile,
        extras,
        inputs,
        reported_count,
        method,
        change_triples,
        orig_id_change,
        parity_cfg,
    )
}

/// Verify a staged [`WriteTxn`] before commit against an independent bounded full
/// recomputation at `txn.base()`, reading the staged [`INFERRED_GRAPH`] directly from
/// `txn` (`view()` plus buffered bulk quads) and validating any supplied incremental Z-set
/// transition against that independent staged graph.
#[allow(clippy::too_many_arguments)]
pub fn verify_staged_txn_parity(
    store: &Store,
    txn: &WriteTxn<'_>,
    profile: &Profile,
    extras: &Extras,
    inputs: &Inputs,
    reported_count: u64,
    method: Method,
    change_triples: Option<&[(Triple, i64)]>,
    parity_cfg: &ParityConfig,
) -> anyhow::Result<ParityReport> {
    let snap = txn.base().clone();
    verify_staged_txn_parity_inner(
        None,
        store,
        txn,
        &snap,
        profile,
        extras,
        inputs,
        reported_count,
        method,
        change_triples,
        None,
        parity_cfg,
    )
}

#[allow(clippy::too_many_arguments)]
fn verify_staged_txn_parity_inner(
    exec: Option<&crate::pool::Exec>,
    store: &Store,
    txn: &WriteTxn<'_>,
    snap: &Arc<Snapshot>,
    profile: &Profile,
    extras: &Extras,
    inputs: &Inputs,
    reported_count: u64,
    method: Method,
    change_triples: Option<&[(Triple, i64)]>,
    orig_id_change: Option<&[TripleZSetEntry]>,
    parity_cfg: &ParityConfig,
) -> anyhow::Result<ParityReport> {
    let ref_budget = Budget::new(parity_cfg.limits.max_memory_bytes);
    // Read the staged INFERRED_GRAPH independently from `txn` (base + delta + bulk),
    // keeping `_maintained_held` alive for the entire parity comparison.
    let (maintained, _maintained_held) =
        read_staged_inferred_triples_budgeted(txn, Some(&ref_budget))?;
    let zset_mismatch = if method == Method::Incremental && parity_cfg.verify_zset {
        let changes = change_triples
            .ok_or_else(|| anyhow::anyhow!("pre-commit parity missing staged delta output"))?;
        let (pre, pre_held) = read_inferred_triples_budgeted(snap, Some(&ref_budget))?;
        let mut zset_err =
            verify_triple_zset_transition_budgeted(&pre, &maintained, changes, Some(&ref_budget))?;
        // Validate original emitted IDs against `txn.view()` + buffered bulk quads before
        // commit so undecodable or mismatched IDs abort atomically on both delta and bulk
        // commits.
        if zset_err.is_none()
            && let Some(orig) = orig_id_change
        {
            let view = txn.view();
            zset_err = validate_emitted_zset_in_txn(
                &view,
                txn.staged_bulk_quads(),
                orig,
                changes,
                Some(&ref_budget),
            )?;
        }
        drop(pre);
        drop(pre_held);
        zset_err
    } else {
        None
    };
    ref_budget.check_peak()?;
    let (reference, _ref_held, ref_budget_report, fixed_bnodes, _fixed_held) =
        compute_reference_triples(
            exec,
            snap,
            profile,
            extras,
            inputs,
            &parity_cfg.limits,
            &ref_budget,
        )?;
    verify_rdf_graph_parity_budgeted(
        &maintained,
        &reference,
        &fixed_bnodes,
        reported_count,
        DerivationEpoch::from_store(store, snap),
        ref_budget_report,
        parity_cfg.limits.max_diff_samples,
        zset_mismatch,
        Some(&ref_budget),
    )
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
    let (maintained, _maintained_held) = read_inferred_triples_budgeted(snap, Some(&ref_budget))?;
    let zset_mismatch = match zset_check {
        Some((pre, zset)) => {
            let mut str_held = Held::new(&ref_budget);
            let mut maintained_strings = BTreeSet::new();
            for t in &maintained {
                str_held.try_grow(triple_approx_bytes(t))?;
                maintained_strings.insert(t.to_string());
            }
            let res = verify_zset_transition(snap, pre, &maintained_strings, zset)?;
            drop(maintained_strings);
            drop(str_held);
            res
        }
        None => None,
    };
    let (reference, _ref_held, ref_budget_report, fixed_bnodes, _fixed_held) =
        compute_reference_triples(None, snap, profile, extras, inputs, limits, &ref_budget)?;
    verify_rdf_graph_parity_budgeted(
        &maintained,
        &reference,
        &fixed_bnodes,
        reported_count,
        DerivationEpoch::from_snapshot(snap, branch_id),
        ref_budget_report,
        limits.max_diff_samples,
        zset_mismatch,
        Some(&ref_budget),
    )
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
            large_deletion_ratio_denom: None,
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
    prior_snap: Option<Arc<Snapshot>>,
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
            prior_snap: None,
            state: None,
            provenance: ProvenanceMode::DerivationRecord,
        })
    }

    /// Decode and return the currently held derived (non-explicit) triples at `snap`.
    pub fn render_inferred_triples(&self, snap: &Snapshot) -> anyhow::Result<HashSet<Triple>> {
        let Some(fp) = &self.fp else {
            return Ok(HashSet::new());
        };
        Ok(collect_derived_triples_held(snap, fp, None)?.0)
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

fn decode_program_term_admitted(
    snap: &Snapshot,
    program: &RuleProgram,
    id: Id,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<(Option<Term>, Option<Held>)> {
    if id.tag() == Tag::Local {
        let Some(key) = program.local_key_bytes(id.payload() as usize) else {
            return Ok((None, None));
        };
        let Some(budget) = budget else {
            return Ok((Some(sparkles_core::id::key_to_term(key)), None));
        };
        let bytes =
            usize::try_from(sparkles_core::id::key_decode_bytes(key)?).unwrap_or(usize::MAX);
        let mut retained = Some(Held::try_new(
            budget,
            bytes.saturating_add(size_of::<Term>()),
        )?);
        let term = sparkles_core::id::key_to_term(key);
        reconcile_held_opt(&mut retained, term_approx_bytes(&term))?;
        return Ok((Some(term), retained));
    }
    decode_snapshot_term_admitted(snap, id, budget)
}

fn decode_program_triple_admitted(
    snap: &Snapshot,
    program: &RuleProgram,
    t: &fixpoint::Triple,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<(Triple, Option<Held>)> {
    let (s_opt, mut held) = decode_program_term_admitted(snap, program, t[0], budget)?;
    let s = s_opt.ok_or_else(|| {
        anyhow::anyhow!("rule-program subject id {:?} could not be decoded", t[0])
    })?;
    let (p_opt, p_held) = decode_program_term_admitted(snap, program, t[1], budget)?;
    let p = p_opt.ok_or_else(|| {
        anyhow::anyhow!("rule-program predicate id {:?} could not be decoded", t[1])
    })?;
    merge_held_opt(&mut held, p_held)?;
    let (o_opt, o_held) = decode_program_term_admitted(snap, program, t[2], budget)?;
    let o = o_opt
        .ok_or_else(|| anyhow::anyhow!("rule-program object id {:?} could not be decoded", t[2]))?;
    merge_held_opt(&mut held, o_held)?;
    let s = match s {
        Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
        Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
        other => anyhow::bail!("rule-program derived triple has non-subject term {other}"),
    };
    let Term::NamedNode(p) = p else {
        anyhow::bail!("rule-program derived triple has non-IRI predicate {p}");
    };
    let triple = Triple::new(s, p, o);
    reconcile_held_opt(&mut held, triple_approx_bytes(&triple))?;
    Ok((triple, held))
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

/// Stream derived-only (non-explicit) triples directly from `fp.store()` without
/// allocating an intermediate `FixedPoint::facts()` vector, failing closed on any
/// undecodable ID and returning the [`Held`] guard so the set stays charged in `budget`
/// for its full lifetime.
fn collect_derived_triples_held(
    snap: &Snapshot,
    fp: &FixedPoint<RuleProgram>,
    budget: Option<&Arc<Budget>>,
) -> anyhow::Result<(HashSet<Triple>, Option<Held>)> {
    let mut held = budget.map(Held::new);
    let mut out = HashSet::new();
    let mut err: Option<anyhow::Error> = None;
    fp.store().for_each(&mut |t, rec| {
        if err.is_some() {
            return;
        }
        match is_derived_only(snap, t, *rec) {
            Ok(false) => return,
            Ok(true) => {}
            Err(e) => {
                err = Some(e);
                return;
            }
        }
        let (decoded, t_held) = match decode_program_triple_admitted(snap, &fp.program, t, budget) {
            Ok(d) => d,
            Err(e) => {
                err = Some(e);
                return;
            }
        };
        if !out.contains(&decoded) {
            if let Err(e) =
                room_for_key_opt(&mut held, out.capacity(), out.len(), size_of::<Triple>())
                    .and_then(|()| merge_held_opt(&mut held, t_held))
            {
                err = Some(e);
                return;
            }
            out.insert(decoded);
        }
    });
    if let Some(e) = err {
        return Err(e);
    }
    Ok((out, held))
}

fn count_derived_facts(snap: &Snapshot, fp: &FixedPoint<RuleProgram>) -> anyhow::Result<usize> {
    let mut count = 0usize;
    let mut err: Option<anyhow::Error> = None;
    fp.store().for_each(&mut |t, rec| {
        if err.is_some() {
            return;
        }
        match is_derived_only(snap, t, *rec) {
            Ok(true) => count += 1,
            Ok(false) => {}
            Err(e) => err = Some(e),
        }
    });
    if let Some(e) = err {
        return Err(e);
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

fn memory_refusal_limit(e: &anyhow::Error, configured_limit: Option<usize>) -> Option<usize> {
    if let Some(BudgetFailure::Local(me)) = BudgetFailure::from_anyhow(e) {
        return Some(me.limit);
    }
    if let Some(core) = e.downcast_ref::<sparkles_core::Error>()
        && is_memory_error(core)
    {
        return Some(configured_limit.unwrap_or(0));
    }
    None
}

fn admit_triple_set(set: &HashSet<Triple>, budget: &Arc<Budget>) -> anyhow::Result<Held> {
    let mut held = Held::try_new(
        budget,
        table_bytes(table_capacity(set.len()), size_of::<Triple>()),
    )?;
    for t in set {
        held.try_grow(triple_approx_bytes(t))?;
    }
    Ok(held)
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

        let pass_budget = Budget::new(request.limits.max_memory_bytes);
        let mut staged_fp: Option<FixedPoint<RuleProgram>> = None;
        let mut staged_fp_held: Option<Held> = None;
        let mut staged_program_held: Option<Held> = None;
        let mut maintained_set_opt: Option<HashSet<Triple>> = None;
        let mut maintained_held_opt: Option<Held> = None;
        let mut pre_derived_held: Option<Held> = None;
        let mut decoded_zset_held: Option<Held> = None;
        let mut emitted_zset_held: Option<Held> = None;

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
                    // Stage a clean clone under `pass_budget` — admitting BOTH the fact
                    // store AND the deep-cloned `RuleProgram` (rules, resolved patterns,
                    // constant terms, local term table) before cloning — so any rebase
                    // refusal, admission failure, limit error, or parity failure leaves
                    // `self.fp` and `self.state` completely untouched.
                    let prior_fp = self.fp.as_ref().expect("checked");
                    let prior_res =
                        collect_derived_triples_held(&old_snap, prior_fp, Some(&pass_budget));
                    let clone_res = prior_res.and_then(|(prior_set, prior_held)| {
                        let store_bytes = usize::try_from(prior_fp.bytes())
                            .map_err(|_| anyhow::anyhow!("fixed-point store size overflow"))?;
                        let program_bytes = prior_fp.program.heap_bytes();
                        let _ = store_bytes
                            .checked_add(program_bytes)
                            .ok_or_else(|| anyhow::anyhow!("fixed-point clone size overflow"))?;
                        let clone_store_held = Held::try_new(&pass_budget, store_bytes)?;
                        let clone_program_held = Held::try_new(&pass_budget, program_bytes)?;
                        Ok((prior_set, prior_held, clone_store_held, clone_program_held))
                    });
                    match clone_res {
                        Err(e)
                            if memory_refusal_limit(&e, request.limits.max_memory_bytes)
                                .is_some() =>
                        {
                            let limit = memory_refusal_limit(&e, request.limits.max_memory_bytes)
                                .expect("checked");
                            peak_memory_bytes = peak_memory_bytes.max(pass_budget.peak() as u64);
                            fallback_reason = Some(FallbackReason::MemoryBoundExceeded {
                                held_bytes: (pass_budget.peak()).max(limit.saturating_add(1)),
                                limit_bytes: limit,
                            });
                        }
                        Err(e) => return Err(e),
                        Ok((
                            prior_derived_set,
                            prior_held,
                            clone_store_held,
                            mut clone_program_held,
                        )) => {
                            let mut candidate = prior_fp.clone();

                            let mut cx = RuleCx {
                                new: target_snap.clone(),
                                old: old_snap.clone(),
                                added: &added,
                                removed: &removed,
                                control: &control,
                            };
                            match candidate
                                .program
                                .begin_budgeted(&cx, &mut clone_program_held)
                            {
                                Ok(true) => {
                                    drop(clone_store_held);
                                    drop(clone_program_held);
                                    drop(candidate);
                                    pre_derived = Some(prior_derived_set);
                                    pre_derived_held = prior_held;
                                    fallback_reason = Some(FallbackReason::VocabularyRebased);
                                }
                                Err(e) => {
                                    drop(clone_store_held);
                                    drop(clone_program_held);
                                    drop(candidate);
                                    pre_derived = Some(prior_derived_set);
                                    pre_derived_held = prior_held;
                                    if let Some(limit) =
                                        memory_refusal_limit(&e, request.limits.max_memory_bytes)
                                    {
                                        peak_memory_bytes =
                                            peak_memory_bytes.max(pass_budget.peak() as u64);
                                        fallback_reason =
                                            Some(FallbackReason::MemoryBoundExceeded {
                                                held_bytes: (pass_budget.peak())
                                                    .max(limit.saturating_add(1)),
                                                limit_bytes: limit,
                                            });
                                    } else {
                                        return Err(e);
                                    }
                                }
                                Ok(false) => {
                                    let visit_limit =
                                        request.limits.max_deletion_visits.unwrap_or_else(|| {
                                            (candidate.len() as u64)
                                                .saturating_mul(
                                                    crate::incremental::DEFAULT_VISITS_PER_FACT,
                                                )
                                                .max(1 << 20)
                                        });
                                    let held_limit =
                                        request.limits.max_deletion_held_bytes.unwrap_or_else(
                                            || (candidate.bytes() as usize).max(64 << 20),
                                        );
                                    deletion_visit_limit = Some(visit_limit);
                                    deletion_held_limit_bytes = Some(held_limit as u64);

                                    let tracker = StoreBudgetTracker::new(
                                        pass_budget.clone(),
                                        clone_store_held,
                                        Some(held_limit as u64),
                                        !removed.is_empty(),
                                    );
                                    let guard = RuleRunGuard::new(
                                        &pass_budget,
                                        Some(tracker.clone()),
                                        request.limits.max_inferred,
                                        request.limits.max_iterations,
                                        Some(visit_limit),
                                    );
                                    candidate.store_mut().set_tracker(Some(tracker.clone()));
                                    candidate.program.set_run_guard(Some(guard.clone()));

                                    let adv_cap = request.limits.max_memory_bytes.map(|_| {
                                        (pass_budget.available() as u64)
                                            .saturating_add(candidate.bytes())
                                    });
                                    let adv_res = candidate.advance(&mut cx, adv_cap);

                                    candidate.store_mut().set_tracker(None);
                                    candidate.program.set_run_guard(None);
                                    let surviving_held = tracker.take_store_held();

                                    let g = guard.lock();
                                    deletion_visits = g.deletion_visits;
                                    checked_facts = g.checked_facts;
                                    iterations = g.iterations;
                                    deletion_peak_held_bytes = tracker.peak_deletion_reserved();
                                    peak_memory_bytes = peak_memory_bytes
                                        .max(tracker.peak_total())
                                        .max(pass_budget.peak() as u64);
                                    let tripped_fallback = g.tripped_fallback.clone();
                                    let tripped_limit = g.tripped_limit.clone();
                                    drop(g);

                                    match adv_res {
                                        Ok(_raw_changes) => {
                                            // Materialize post-advance output, decoded delta,
                                            // and emitted Z-set under the same incremental
                                            // memory-refusal classifier as `advance` so a
                                            // post-advance memory ceiling hit obeys bounded
                                            // fallback / strict refusal while preserving
                                            // attempted telemetry.
                                            #[allow(clippy::type_complexity)]
                                        let post_res: anyhow::Result<(
                                            HashSet<Triple>,
                                            Option<Held>,
                                            Vec<(Triple, i64)>,
                                            Held,
                                            Option<Vec<TripleZSetEntry>>,
                                            Option<Held>,
                                            Option<String>,
                                            u64,
                                            u64,
                                        )> = (|| {
                                            // Enforce lowered `max_inferred` even on no-op or deletion.
                                            let post_derived_count =
                                                count_derived_facts(&target_snap, &candidate)?;
                                            if post_derived_count > request.limits.max_inferred {
                                                return Err(InferredLimitExceeded {
                                                    limit: request.limits.max_inferred,
                                                    context: format!(
                                                        " ({post_derived_count} inferred in record fixed point)"
                                                    ),
                                                }
                                                .into());
                                            }
                                            let (post_derived_set, post_held) =
                                                collect_derived_triples_held(
                                                    &target_snap,
                                                    &candidate,
                                                    Some(&pass_budget),
                                                )?;
                                            let mut term_delta: Vec<(Triple, i64)> = Vec::new();
                                            let mut td_held = Some(Held::new(&pass_budget));
                                            let mut add_cnt = 0u64;
                                            let mut rem_cnt = 0u64;
                                            for t in prior_derived_set.difference(&post_derived_set)
                                            {
                                                room_for_vec_opt(&mut td_held, &mut term_delta)?;
                                                charge_opt(
                                                    &mut td_held,
                                                    triple_approx_bytes(t).saturating_add(8),
                                                )?;
                                                term_delta.push((t.clone(), -1));
                                                rem_cnt += 1;
                                            }
                                            for t in post_derived_set.difference(&prior_derived_set)
                                            {
                                                room_for_vec_opt(&mut td_held, &mut term_delta)?;
                                                charge_opt(
                                                    &mut td_held,
                                                    triple_approx_bytes(t).saturating_add(8),
                                                )?;
                                                term_delta.push((t.clone(), 1));
                                                add_cnt += 1;
                                            }
                                            let mut ez = None;
                                            let mut ez_held_out = None;
                                            let mut zset_unavail = None;
                                            if request.emit_zset {
                                                let zset_bytes = term_delta
                                                    .len()
                                                    .checked_mul(size_of::<TripleZSetEntry>())
                                                    .ok_or_else(|| {
                                                        anyhow::anyhow!("emitted zset size overflow")
                                                    })?;
                                                let mut ez_held =
                                                    Held::try_new(&pass_budget, zset_bytes)?;
                                                let mut id_zset =
                                                    Vec::with_capacity(term_delta.len());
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
                                                    ez = Some(id_zset);
                                                    ez_held_out = Some(ez_held);
                                                } else {
                                                    ez_held.shrink(ez_held.bytes());
                                                    zset_unavail = Some(
                                                        "derived triple contains a rule-local constant absent from the target snapshot vocabulary".into(),
                                                    );
                                                }
                                            }
                                            pass_budget.check_peak()?;
                                            Ok((
                                                post_derived_set,
                                                post_held,
                                                term_delta,
                                                td_held.expect("pass budget held"),
                                                ez,
                                                ez_held_out,
                                                zset_unavail,
                                                add_cnt,
                                                rem_cnt,
                                            ))
                                        })();
                                            peak_memory_bytes =
                                                peak_memory_bytes.max(pass_budget.peak() as u64);
                                            match post_res {
                                                Ok((
                                                    post_set,
                                                    post_held,
                                                    term_delta,
                                                    td_held,
                                                    ez,
                                                    ez_held,
                                                    zset_unavail,
                                                    add_cnt,
                                                    rem_cnt,
                                                )) => {
                                                    derived_added = add_cnt;
                                                    derived_removed = rem_cnt;
                                                    emitted_zset = ez;
                                                    emitted_zset_held = ez_held;
                                                    zset_unavailable_reason = zset_unavail;
                                                    pre_derived = Some(prior_derived_set);
                                                    pre_derived_held = prior_held;
                                                    decoded_zset = Some(term_delta);
                                                    decoded_zset_held = Some(td_held);
                                                    maintained_set_opt = Some(post_set);
                                                    maintained_held_opt = post_held;
                                                    staged_fp = Some(candidate);
                                                    staged_fp_held = surviving_held;
                                                    staged_program_held = Some(clone_program_held);
                                                    executed_method = Method::Incremental;
                                                }
                                                Err(e) => {
                                                    drop(surviving_held);
                                                    drop(clone_program_held);
                                                    drop(candidate);
                                                    pre_derived = Some(prior_derived_set);
                                                    pre_derived_held = prior_held;
                                                    if let Some(limit) = memory_refusal_limit(
                                                        &e,
                                                        request.limits.max_memory_bytes,
                                                    ) {
                                                        fallback_reason = Some(
                                                            FallbackReason::MemoryBoundExceeded {
                                                                held_bytes: (peak_memory_bytes
                                                                    as usize)
                                                                    .max(limit.saturating_add(1)),
                                                                limit_bytes: limit,
                                                            },
                                                        );
                                                    } else {
                                                        return Err(e);
                                                    }
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            drop(surviving_held);
                                            drop(clone_program_held);
                                            drop(candidate);
                                            pre_derived = Some(prior_derived_set);
                                            pre_derived_held = prior_held;
                                            if let Some(reason) = tripped_fallback {
                                                fallback_reason = Some(reason);
                                            } else if let Some((held_b, lim_b)) =
                                                tracker.tripped_held()
                                            {
                                                fallback_reason =
                                                    Some(FallbackReason::MemoryBoundExceeded {
                                                        held_bytes: held_b,
                                                        limit_bytes: lim_b,
                                                    });
                                            } else if let Some(limit) = tripped_limit {
                                                match limit {
                                                    TrippedRuleLimit::Inferred(ie) => {
                                                        return Err(ie.into());
                                                    }
                                                    TrippedRuleLimit::Iterations { limit } => {
                                                        anyhow::bail!(
                                                            "iteration limit ({limit}) exceeded during rule evaluation"
                                                        );
                                                    }
                                                }
                                            } else if is_memory_error(&e) {
                                                let lim =
                                                    request.limits.max_memory_bytes.unwrap_or(0);
                                                fallback_reason =
                                                    Some(FallbackReason::MemoryBoundExceeded {
                                                        held_bytes: (peak_memory_bytes as usize)
                                                            .max(lim.saturating_add(1)),
                                                        limit_bytes: lim,
                                                    });
                                            } else {
                                                return Err(e.into());
                                            }
                                        }
                                    }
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
            // Start the bounded full recomputation with a clean budget while preserving
            // peak memory and attempted telemetry from any aborted incremental pass.
            drop(pre_derived_held.take());
            let full_budget = Budget::new(request.limits.max_memory_bytes);

            // Collect or re-admit prior derived output when a prior state exists on the
            // same dataset and branch so full rebuilds report exact net (added, removed)
            // counts and never silently fabricate zero removals on admission failure.
            let has_prior_same_branch = self.fp.is_some()
                && previous_state.as_ref().is_some_and(|prev| {
                    prev.epoch.dataset_id == target_epoch.dataset_id
                        && prev.epoch.branch_id == target_epoch.branch_id
                });
            if has_prior_same_branch {
                if let Some(prior_set) = pre_derived.as_ref() {
                    pre_derived_held = Some(admit_triple_set(prior_set, &full_budget)?);
                } else if let (Some(prior_fp), Some(prior_snap)) = (&self.fp, &self.prior_snap) {
                    let (prior_set, prior_held) =
                        collect_derived_triples_held(prior_snap, prior_fp, Some(&full_budget))?;
                    pre_derived = Some(prior_set);
                    pre_derived_held = prior_held;
                }
            }

            let (program, mut full_program_held) =
                RuleProgram::new_budgeted(&self.rules, &full_budget)?;
            let mut candidate = FixedPoint::new(program);
            candidate.set_provenance(Provenance::None);
            let tracker =
                StoreBudgetTracker::new(full_budget.clone(), Held::new(&full_budget), None, false);
            let guard = RuleRunGuard::new(
                &full_budget,
                Some(tracker.clone()),
                request.limits.max_inferred,
                request.limits.max_iterations,
                None,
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
            candidate
                .program
                .begin_budgeted(&cx, &mut full_program_held)?;
            let build_cap = request
                .limits
                .max_memory_bytes
                .map(|_| full_budget.available() as u64);
            let build_res = candidate.build(&mut cx, build_cap);

            candidate.store_mut().set_tracker(None);
            candidate.program.set_run_guard(None);
            let surviving_held = tracker.take_store_held();

            let g = guard.lock();
            let tripped_limit = g.tripped_limit.clone();
            iterations = g.iterations;
            peak_memory_bytes = peak_memory_bytes
                .max(tracker.peak_total())
                .max(full_budget.peak() as u64);
            drop(g);

            if let Err(e) = build_res {
                if let Some(limit) = tripped_limit {
                    match limit {
                        TrippedRuleLimit::Inferred(ie) => return Err(ie.into()),
                        TrippedRuleLimit::Iterations { limit } => {
                            anyhow::bail!(
                                "iteration limit ({limit}) exceeded during rule evaluation"
                            );
                        }
                    }
                }
                return Err(e.into());
            }

            let derived_count = count_derived_facts(&target_snap, &candidate)?;
            if derived_count > request.limits.max_inferred {
                return Err(InferredLimitExceeded {
                    limit: request.limits.max_inferred,
                    context: format!(" ({derived_count} inferred in record fixed point)"),
                }
                .into());
            }
            let (full_maintained_set, full_maintained_held) =
                collect_derived_triples_held(&target_snap, &candidate, Some(&full_budget))?;
            peak_memory_bytes = peak_memory_bytes.max(full_budget.peak() as u64);
            full_budget.check_peak()?;
            maintained_set_opt = Some(full_maintained_set);
            maintained_held_opt = full_maintained_held;
            staged_fp = Some(candidate);
            staged_fp_held = surviving_held;
            staged_program_held = Some(full_program_held);
        }

        let candidate = staged_fp.expect("staged fixed point built");
        let maintained_set = maintained_set_opt.expect("maintained set collected");
        let _maintained_held = maintained_held_opt;
        let inferred_total = maintained_set.len() as u64;

        // Compute exact net derived delta for full rebuilds against prior derived output.
        if executed_method == Method::Full {
            if let Some(prior) = pre_derived.as_ref() {
                derived_removed = prior.difference(&maintained_set).count() as u64;
                derived_added = maintained_set.difference(prior).count() as u64;
            } else {
                derived_added = inferred_total;
                derived_removed = 0;
            }
        }

        // Exact parity verification against a fresh bounded FixedPoint::build on `target_snap`
        // BEFORE publishing `self.fp`, `self.prior_snap`, or `self.state`. All live sets,
        // reference store state, compiled program, and isomorphism scratch share one `ref_budget`.
        let parity = match request.parity.mode {
            ParityMode::Off => None,
            ParityMode::CompareAgainstBoundedFull => {
                let ref_t0 = Instant::now();
                let ref_max_bytes = request.parity.limits.max_memory_bytes.map(|b| b as u64);
                let ref_budget = Budget::new(request.parity.limits.max_memory_bytes);
                let maintained_ref_held = admit_triple_set(&maintained_set, &ref_budget)?;
                let (ref_program, mut ref_program_held) =
                    RuleProgram::new_budgeted(&self.rules, &ref_budget)?;
                let mut ref_fp = FixedPoint::new(ref_program);
                ref_fp.set_provenance(Provenance::None);
                let ref_tracker = StoreBudgetTracker::new(
                    ref_budget.clone(),
                    Held::new(&ref_budget),
                    None,
                    false,
                );
                let ref_guard = RuleRunGuard::new(
                    &ref_budget,
                    Some(ref_tracker.clone()),
                    request.parity.limits.max_inferred,
                    request.parity.limits.max_iterations,
                    None,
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
                ref_fp
                    .program
                    .begin_budgeted(&ref_cx, &mut ref_program_held)?;
                let ref_remaining = request
                    .parity
                    .limits
                    .max_memory_bytes
                    .map(|_| ref_budget.available() as u64);
                let ref_build = ref_fp.build(&mut ref_cx, ref_remaining);
                ref_fp.store_mut().set_tracker(None);
                ref_fp.program.set_run_guard(None);
                let ref_store_held = ref_tracker.take_store_held();
                let ref_g = ref_guard.lock();
                let ref_tripped = ref_g.tripped_limit.clone();
                let ref_iters = ref_g.iterations;
                drop(ref_g);
                if let Err(e) = ref_build {
                    if let Some(limit) = ref_tripped {
                        match limit {
                            TrippedRuleLimit::Inferred(ie) => return Err(ie.into()),
                            TrippedRuleLimit::Iterations { limit } => {
                                anyhow::bail!(
                                    "parity reference exceeded iteration limit ({limit})"
                                );
                            }
                        }
                    }
                    return Err(e.into());
                }

                let (reference_set, _ref_set_held) =
                    collect_derived_triples_held(&target_snap, &ref_fp, Some(&ref_budget))?;
                drop(ref_fp);
                drop(ref_store_held);
                drop(ref_program_held);
                if reference_set.len() > request.parity.limits.max_inferred {
                    return Err(InferredLimitExceeded {
                        limit: request.parity.limits.max_inferred,
                        context: format!(
                            " (parity reference derived {} triples)",
                            reference_set.len()
                        ),
                    }
                    .into());
                }
                ref_budget.check_peak()?;

                let zset_mismatch = match (
                    pre_derived.as_ref(),
                    decoded_zset.as_deref(),
                    executed_method,
                ) {
                    (Some(pre), Some(zset), Method::Incremental) if request.parity.verify_zset => {
                        verify_triple_zset_transition_budgeted(
                            pre,
                            &maintained_set,
                            zset,
                            Some(&ref_budget),
                        )?
                    }
                    _ => None,
                };
                let (fixed_bnodes, _fixed_held) = collect_input_bnodes_budgeted(
                    &target_snap,
                    &Inputs::default(),
                    &Profile::Rules(String::new()),
                    Some(&ref_budget),
                )?;
                let mut report = verify_rdf_graph_parity_budgeted(
                    &maintained_set,
                    &reference_set,
                    &fixed_bnodes,
                    inferred_total,
                    target_epoch,
                    BudgetReport {
                        peak_memory_bytes: ref_tracker.peak_total().max(ref_budget.peak() as u64),
                        memory_limit_bytes: ref_max_bytes,
                        iterations: ref_iters,
                        threads: 1,
                        total_millis: ref_t0.elapsed().as_millis() as u64,
                        ..BudgetReport::default()
                    },
                    request.parity.limits.max_diff_samples,
                    zset_mismatch,
                    Some(&ref_budget),
                )?;
                report.reference_budget.peak_memory_bytes = report
                    .reference_budget
                    .peak_memory_bytes
                    .max(ref_budget.peak() as u64);
                drop(maintained_ref_held);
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

        drop(pre_derived_held);
        drop(decoded_zset_held);
        drop(emitted_zset_held);
        drop(staged_fp_held);
        drop(staged_program_held);

        // Publish staged fixed point, snapshot, and state atomically ONLY after all checks pass.
        self.fp = Some(candidate);
        self.prior_snap = Some(target_snap);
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
                limit: 10,
                estimated: false,
            }
            .to_string()
            .starts_with("the deletion visited more than 10 rule instances")
        );
        assert!(
            FallbackReason::VisitBoundExceeded {
                visited: 11,
                limit: 10,
                estimated: true,
            }
            .to_string()
            .starts_with("the deletion is estimated to visit 11 rule instances")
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

    #[test]
    fn r4_p1_input_bnode_scan_skips_oversized_ground_and_nested_literals() {
        let store = Store::in_memory(StoreOptions::default());
        let big_payload = "Z".repeat(256 << 10);
        let bnode_id;
        {
            let mut txn = store.write();
            let mut labels = HashMap::new();
            let s = NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("http://ex.org/s"));
            let p_big = NamedNode::new_unchecked("http://ex.org/big");
            let p_wrap = NamedNode::new_unchecked("http://ex.org/wrap");
            // 1. Unrelated ground literal (256 KiB).
            let q_big = Quad::new(
                s.clone(),
                p_big,
                Term::Literal(oxrdf::Literal::new_simple_literal(big_payload.clone())),
                GraphName::DefaultGraph,
            );
            let enc_big = txn.encode_quad(&q_big, &mut labels).unwrap();
            txn.insert(enc_big).unwrap();
            // 2. RDF 1.2 triple term combining a blank node subject with a 256 KiB literal object.
            let bn = BlankNode::new_unchecked("inner_bn");
            let inner = Triple::new(
                NamedOrBlankNode::BlankNode(bn),
                NamedNode::new_unchecked("http://ex.org/inner_p"),
                Term::Literal(oxrdf::Literal::new_simple_literal(big_payload)),
            );
            let q_wrap = Quad::new(
                s,
                p_wrap,
                Term::Triple(Box::new(inner)),
                GraphName::DefaultGraph,
            );
            let enc_wrap = txn.encode_quad(&q_wrap, &mut labels).unwrap();
            txn.insert(enc_wrap).unwrap();
            bnode_id = labels["inner_bn"];
            txn.commit().unwrap();
        }
        let snap = store.snapshot();
        let tight = Budget::new(Some(32 << 10));
        let (res, peak, largest) = crate::alloc_probe::peak_and_largest_of(|| {
            collect_input_bnodes_budgeted(
                &snap,
                &Inputs::default(),
                &Profile::RdfsSimple,
                Some(&tight),
            )
        });
        let (bnodes, _held) = res.expect("input bnode scan must succeed without decoding literals");
        let expected_bnode = sparkles_core::store::bnode_for(bnode_id);
        assert!(
            bnodes.contains(&expected_bnode),
            "expected nested blank node {expected_bnode} in {bnodes:?}"
        );
        assert!(
            largest < 64 << 10 && peak < 64 << 10,
            "input bnode scan must never allocate the 256 KiB ground/nested literals (peak={peak}, largest={largest})"
        );
    }

    #[test]
    fn r4_p1_pre_admission_refuses_before_decoding_oversized_terms() {
        let store = Store::in_memory(StoreOptions::default());
        let big_payload = "L".repeat(256 << 10);
        let inferred_g = GraphName::NamedNode(NamedNode::new_unchecked(INFERRED_GRAPH));
        let s_node = NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("http://ex.org/s"));
        let p_in = NamedNode::new_unchecked("http://ex.org/p");
        let p_out = NamedNode::new_unchecked("http://ex.org/q");
        let big_lit = Term::Literal(oxrdf::Literal::new_simple_literal(big_payload));
        let inferred_ids: [Id; 3];
        {
            let mut txn = store.write();
            let mut labels = HashMap::new();
            let q_base = Quad::new(
                s_node.clone(),
                p_in.clone(),
                big_lit.clone(),
                GraphName::DefaultGraph,
            );
            let enc_base = txn.encode_quad(&q_base, &mut labels).unwrap();
            txn.insert(enc_base).unwrap();
            let q_inf = Quad::new(
                s_node.clone(),
                p_out.clone(),
                big_lit.clone(),
                inferred_g.clone(),
            );
            let enc_inf = txn.encode_quad(&q_inf, &mut labels).unwrap();
            inferred_ids = [enc_inf[0], enc_inf[1], enc_inf[2]];
            txn.insert(enc_inf).unwrap();
            txn.commit().unwrap();
        }
        let snap = store.snapshot();
        let rules_text = "@prefix ex: <http://ex.org/> . [r: (?x ex:p ?y) -> (?x ex:q ?y)]";
        let rules_profile = Profile::Rules(rules_text.to_string());

        // 1. Prior inferred-graph read (`read_inferred_triples_budgeted`).
        let b1 = Budget::new(Some(32 << 10));
        let (r1, _p1, l1) = crate::alloc_probe::peak_and_largest_of(|| {
            read_inferred_triples_budgeted(&snap, Some(&b1))
        });
        assert!(
            r1.unwrap_err()
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some()
        );
        assert!(
            l1 < 128 << 10,
            "read_inferred_triples_budgeted allocated oversized literal before admission (largest={l1})"
        );

        // 2. Staged inferred-graph read (`read_staged_inferred_triples_budgeted`), delta + bulk.
        {
            let mut txn = store.write();
            let g_id = txn.view().lookup_iri(INFERRED_GRAPH).unwrap();
            txn.insert_bulk(vec![[
                inferred_ids[0],
                inferred_ids[1],
                inferred_ids[2],
                g_id,
            ]])
            .unwrap();
            let b2 = Budget::new(Some(32 << 10));
            let (r2, _p2, l2) = crate::alloc_probe::peak_and_largest_of(|| {
                read_staged_inferred_triples_budgeted(&txn, Some(&b2))
            });
            assert!(
                r2.unwrap_err()
                    .downcast_ref::<crate::budget::MemoryExceeded>()
                    .is_some()
            );
            assert!(
                l2 < 128 << 10,
                "read_staged_inferred_triples_budgeted allocated oversized literal before admission (largest={l2})"
            );
        }

        // 3. Emitted Z-set ID validation (`validate_emitted_zset_in_txn`).
        let expected_triple = Triple::new(s_node, p_out, big_lit);
        let zset = vec![(inferred_ids, 1i64)];
        let expected = vec![(expected_triple, 1i64)];
        let b3 = Budget::new(Some(32 << 10));
        let (r3, _p3, l3) = crate::alloc_probe::peak_and_largest_of(|| {
            validate_emitted_zset_in_txn(&snap, &[], &zset, &expected, Some(&b3))
        });
        assert!(
            r3.unwrap_err()
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some()
        );
        assert!(
            l3 < 128 << 10,
            "validate_emitted_zset_in_txn allocated oversized literal before admission (largest={l3})"
        );

        // 4. Ordinary reference output (`infer_set_with_extras`).
        let b4 = Budget::new(Some(128 << 10));
        let opts4 = ReasonOptions {
            max_memory: Some(128 << 10),
            ..ReasonOptions::default()
        };
        let (r4, _p4, l4) = crate::alloc_probe::peak_and_largest_of(|| {
            crate::infer_set_with_extras(
                snap.clone(),
                &rules_profile,
                &Extras::default(),
                &opts4,
                &b4,
            )
        });
        assert!(
            r4.unwrap_err()
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some()
        );
        assert!(
            l4 < 192 << 10,
            "infer_set_with_extras allocated oversized literal before admission (largest={l4})"
        );

        // 5. Record output (`collect_derived_triples_held`).
        let mut rp = RuleProgramMaintainer::new(rules_text).unwrap();
        rp.maintain(&store, &MaintenanceRequest::default()).unwrap();
        let fp = rp.fixed_point().unwrap();
        let b5 = Budget::new(Some(32 << 10));
        let (r5, _p5, l5) = crate::alloc_probe::peak_and_largest_of(|| {
            collect_derived_triples_held(&snap, fp, Some(&b5))
        });
        assert!(
            r5.unwrap_err()
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some()
        );
        assert!(
            l5 < 128 << 10,
            "collect_derived_triples_held allocated oversized literal before admission (largest={l5})"
        );

        // 6. `prepare_changes` sizing pass (`Terms::term_decode_bytes_admitted` + `ct_held`).
        let terms = crate::terms::Terms::new(snap.clone());
        let b6 = Budget::new(Some(32 << 10));
        let (r6, _p6, l6) = crate::alloc_probe::peak_and_largest_of(|| {
            let (bytes, _scratch) = terms
                .term_decode_bytes_admitted(inferred_ids[2].0, &b6)?
                .expect("stored literal");
            let mut ct_held = Held::new(&b6);
            ct_held.try_grow(bytes)?;
            Ok::<_, anyhow::Error>(bytes)
        });
        assert!(
            r6.unwrap_err()
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some()
        );
        assert!(
            l6 < 128 << 10,
            "prepare_changes sizing allocated oversized literal before admission (largest={l6})"
        );
    }

    #[test]
    fn r4_p1_record_program_resolution_admits_buffers_and_local_vocab_before_allocating() {
        let store = Store::in_memory(StoreOptions::default());
        let snap = store.snapshot();
        let control = Control::none();
        let cx = RuleCx {
            new: snap.clone(),
            old: snap.clone(),
            added: &[],
            removed: &[],
            control: &control,
        };

        // 1. Coexisting resolved-pattern table and constant-ID vector during re-resolution:
        //    800 rules make the resolved + consts vectors > 100 KiB.
        let mut many_rules_text = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..800 {
            many_rules_text.push_str(&format!("[r{i}: (?x ex:p{i} ?y) -> (?x ex:q{i} ?y)]\n"));
        }
        let many_rules = crate::parse_rules(&many_rules_text).unwrap();
        let (mut prog, mut full_held) =
            RuleProgram::new_budgeted(&many_rules, &Budget::unlimited()).unwrap();
        prog.begin_budgeted(&cx, &mut full_held).unwrap();
        let settled = prog.heap_bytes();
        // Give room for the already-held program plus only 1 KiB — far below the coexisting
        // new resolved-pattern table and constant-ID vector.
        let tight_re = Budget::new(Some(settled + 1024));
        let mut re_held = Held::try_new(&tight_re, settled).unwrap();
        let (res_re, peak_re, largest_re) =
            crate::alloc_probe::peak_and_largest_of(|| prog.begin_budgeted(&cx, &mut re_held));
        assert!(
            res_re
                .unwrap_err()
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some()
        );
        assert!(
            largest_re < 32 << 10 && peak_re < 32 << 10,
            "re-resolution must refuse before allocating coexisting resolved/consts buffers (peak={peak_re}, largest={largest_re})"
        );

        // 2. Local-vocabulary growth for an unstored 256 KiB rule constant:
        let big_const = "K".repeat(256 << 10);
        let const_rule_text = format!(
            "@prefix ex: <http://ex.org/> . [r: (?x ex:p ?y) -> (?x ex:q \"{big_const}\")]"
        );
        let const_rules = crate::parse_rules(&const_rule_text).unwrap();
        let compile_bytes = RuleProgram::compile_bytes(&const_rules).unwrap();
        // Allow compilation + small resolution table, but NOT the 256 KiB local key buffer.
        let tight_local = Budget::new(Some(compile_bytes + (16 << 10)));
        let (mut local_prog, mut local_held) =
            RuleProgram::new_budgeted(&const_rules, &tight_local).unwrap();
        let (res_local, _peak_local, largest_local) =
            crate::alloc_probe::peak_and_largest_of(|| {
                local_prog.begin_budgeted(&cx, &mut local_held)
            });
        assert!(
            res_local
                .unwrap_err()
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some()
        );
        assert!(
            largest_local < 128 << 10,
            "local-vocabulary growth must refuse before allocating the 256 KiB encoded key (largest={largest_local})"
        );
    }

    #[test]
    fn r5_p1_emitted_change_delta_decode_stays_within_single_payload_and_admits_vocab_scratch() {
        let store = Store::in_memory(StoreOptions::default());
        let big_payload = "D".repeat(1 << 20);
        let s_node = NamedNode::new_unchecked("http://ex.org/s");
        let p_in = NamedNode::new_unchecked("http://ex.org/p");
        let p_out = NamedNode::new_unchecked("http://ex.org/q");
        let big_lit = Term::Literal(oxrdf::Literal::new_simple_literal(big_payload));

        // Seed the 1 MiB literal into the delta vocabulary (`Tag::Delta`) and `ex:q` as well.
        {
            let mut txn = store.write();
            let mut labels = std::collections::HashMap::new();
            let q1 = Quad::new(
                s_node.clone(),
                p_in.clone(),
                big_lit.clone(),
                GraphName::DefaultGraph,
            );
            let q2 = Quad::new(
                s_node.clone(),
                p_out.clone(),
                Term::NamedNode(NamedNode::new_unchecked("http://ex.org/seed")),
                GraphName::DefaultGraph,
            );
            let enc1 = txn.encode_quad(&q1, &mut labels).unwrap();
            let enc2 = txn.encode_quad(&q2, &mut labels).unwrap();
            txn.insert(enc1).unwrap();
            txn.insert(enc2).unwrap();
            txn.commit().unwrap();
        }

        let snap = store.snapshot();
        let s_id = snap.lookup_iri(s_node.as_str()).unwrap();
        let q_id = snap.lookup_iri(p_out.as_str()).unwrap();
        let lit_id = snap
            .lookup_key(&sparkles_core::id::term_key(&big_lit))
            .unwrap();
        assert_eq!(lit_id.tag(), Tag::Delta);

        // Part A: Real `prepare_changes` + `apply_changes` emission path for a 1 MiB
        // delta-vocabulary literal under a 1.5 MiB cap (admits one payload, excludes two).
        let derived = [s_id.0, q_id.0, lit_id.0];
        let mut g = crate::graph::Graph::default();
        g.try_add_batch(vec![derived]).unwrap();
        let closure =
            crate::incremental::Closure::new(g, crate::terms::Terms::new(snap.clone())).unwrap();
        let exec = crate::pool::Exec::admit(Some(1), None, None).unwrap();

        let cap = 1536 << 10; // 1.5 MiB: admits one 1 MiB payload, excludes two (2 MiB).
        let budget = Budget::new(Some(cap));
        let mut txn = store.write();
        let (res, peak, largest) =
            crate::alloc_probe::peak_and_largest_of(|| -> anyhow::Result<_> {
                let prepared = crate::prepare_changes(
                    &exec,
                    &txn,
                    &snap,
                    &closure,
                    std::iter::once(&derived),
                    &budget,
                    usize::MAX,
                    true,
                    true,
                )?;
                crate::apply_changes(&mut txn, &snap, &closure, prepared)
            });
        let written =
            res.expect("borrowed delta decode must fit one 1 MiB payload under 1.5 MiB cap");
        assert!(
            budget.peak() <= cap,
            "budget peak ({}) exceeded 1.5 MiB cap ({cap})",
            budget.peak()
        );
        assert!(
            peak < cap && largest < cap,
            "real prepare_changes + apply_changes allocated >= 1.5 MiB (peak={peak}, largest={largest}); delta decode must not copy key into a second 1 MiB Vec"
        );
        let (decoded, _held) = written
            .change_triples
            .expect("captured decoded change triples");
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].1, 1);
        assert_eq!(decoded[0].0.object, big_lit);
        drop(txn);

        // Part B: Base-vocabulary (`Tag::Vocab`) overlapping decode scratch is admitted in
        // `prepare_changes` while all output credit is live and BEFORE writer mutation.
        let vocab_store = Store::in_memory(StoreOptions::default());
        let v_lit = Term::Literal(oxrdf::Literal::new_simple_literal("V".repeat(256 << 10)));
        {
            let mut txn = vocab_store.write();
            let mut labels = std::collections::HashMap::new();
            let q1 = Quad::new(
                s_node.clone(),
                p_in.clone(),
                v_lit.clone(),
                GraphName::DefaultGraph,
            );
            let q2 = Quad::new(
                s_node.clone(),
                p_out.clone(),
                Term::NamedNode(NamedNode::new_unchecked("http://ex.org/seed")),
                GraphName::DefaultGraph,
            );
            let enc1 = txn.encode_quad(&q1, &mut labels).unwrap();
            let enc2 = txn.encode_quad(&q2, &mut labels).unwrap();
            txn.insert(enc1).unwrap();
            txn.insert(enc2).unwrap();
            txn.commit().unwrap();
        }
        vocab_store.compact().unwrap();
        let vsnap = vocab_store.snapshot();
        let vs_id = vsnap.lookup_iri(s_node.as_str()).unwrap();
        let vq_id = vsnap.lookup_iri(p_out.as_str()).unwrap();
        let vlit_id = vsnap
            .lookup_key(&sparkles_core::id::term_key(&v_lit))
            .unwrap();
        assert_eq!(vlit_id.tag(), Tag::Vocab);

        let vderived = [vs_id.0, vq_id.0, vlit_id.0];
        let mut vg = crate::graph::Graph::default();
        vg.try_add_batch(vec![vderived]).unwrap();
        let vclosure =
            crate::incremental::Closure::new(vg, crate::terms::Terms::new(vsnap.clone())).unwrap();
        // 384 KiB admits either the 256 KiB vocab scratch OR the 256 KiB output credit alone,
        // but excludes both overlapping (~512 KiB).
        let overlap_cap = Budget::new(Some(384 << 10));
        let vtxn = vocab_store.write();
        let err = crate::prepare_changes(
            &exec,
            &vtxn,
            &vsnap,
            &vclosure,
            std::iter::once(&vderived),
            &overlap_cap,
            usize::MAX,
            true,
            true,
        )
        .err()
        .expect("overlapping base-vocab scratch + output credit must refuse in prepare_changes");
        assert!(
            err.downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some(),
            "expected MemoryExceeded, got: {err:#}"
        );
        assert!(
            !vtxn.is_dirty(),
            "prepare_changes refusal must leave writer transaction completely clean"
        );
    }

    #[test]
    fn r5_p1_subnormal_inline_double_decode_and_reference_output_respect_tight_cap() {
        let store = Store::in_memory(StoreOptions::default());
        let subnormal = oxsdatatypes::Double::from(f64::from_bits(0x10));
        let lit =
            oxrdf::Literal::new_typed_literal(subnormal.to_string(), oxrdf::vocab::xsd::DOUBLE);
        assert!(
            lit.value().len() >= 320,
            "expected 325-byte subnormal decimal spelling, got {}",
            lit.value().len()
        );
        let term = Term::Literal(lit.clone());
        let id = sparkles_core::id::inline_id(&term).expect("f64::from_bits(0x10) must inline");
        assert_eq!(id.tag(), Tag::Double);

        let s_node = NamedNode::new_unchecked("http://ex.org/s");
        let p_in = NamedNode::new_unchecked("http://ex.org/p");
        let p_out = NamedNode::new_unchecked("http://ex.org/q");
        {
            let mut txn = store.write();
            let mut labels = std::collections::HashMap::new();
            let q = Quad::new(
                s_node.clone(),
                p_in.clone(),
                term.clone(),
                GraphName::DefaultGraph,
            );
            let enc = txn.encode_quad(&q, &mut labels).unwrap();
            assert_eq!(enc[2], id);
            txn.insert(enc).unwrap();
            txn.commit().unwrap();
        }
        let snap = store.snapshot();

        // 1. Snapshot decoder under a tight 512-byte cap refuses BEFORE allocating the
        //    528-byte formatting buffer, and succeeds under the proven 1024-byte peak bound.
        //    Under `RUST_BACKTRACE=1`, constructing `anyhow::Error::new(MemoryExceeded)` captures
        //    a backtrace (~896 B) after the budget has already refused; measure that error
        //    construction baseline so the allocation assertion stays strict in both modes.
        let (_, bt_peak, bt_largest) = crate::alloc_probe::peak_and_largest_of(|| {
            anyhow::Error::new(crate::budget::MemoryExceeded {
                limit: 512,
                context: String::new(),
            })
        });
        let tight = Budget::new(Some(512));
        let (r_snap_tight, p_snap_tight, l_snap_tight) =
            crate::alloc_probe::peak_and_largest_of(|| {
                decode_snapshot_term_admitted(&snap, id, Some(&tight))
            });
        assert!(
            r_snap_tight
                .unwrap_err()
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some()
        );
        assert!(
            p_snap_tight < bt_peak.saturating_add(256) && l_snap_tight <= bt_largest.max(255),
            "snapshot decoder must refuse subnormal double before 528-byte formatting allocation (peak={p_snap_tight}, largest={l_snap_tight}, bt_peak={bt_peak}, bt_largest={bt_largest})"
        );

        let bound = Budget::new(Some(sparkles_core::id::INLINE_DOUBLE_DECODE_PEAK_BYTES));
        let (decoded_snap, held_snap) =
            decode_snapshot_term_admitted(&snap, id, Some(&bound)).unwrap();
        assert_eq!(decoded_snap, Some(term.clone()));
        drop(held_snap);

        // 2. `Terms::term_admitted` and `term_decode_bytes_admitted` refuse under 512 bytes
        //    and succeed under 1024 bytes without tripping `debug_assert!(live <= retained)`.
        let terms = crate::terms::Terms::new(snap.clone());
        let (r_term_tight, p_term_tight, l_term_tight) =
            crate::alloc_probe::peak_and_largest_of(|| terms.term_admitted(id.0, &tight));
        assert!(
            r_term_tight
                .unwrap_err()
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some()
        );
        assert!(
            p_term_tight < 256 && l_term_tight < 256,
            "Terms::term_admitted must refuse subnormal double before 528-byte formatting allocation (peak={p_term_tight}, largest={l_term_tight})"
        );

        let (decoded_term, _held_term) = terms.term_admitted(id.0, &bound).unwrap();
        assert_eq!(decoded_term, Some(term.clone()));
        let (sized_bytes, scratch_bytes) = terms
            .term_decode_bytes_admitted(id.0, &bound)
            .unwrap()
            .expect("inline double size");
        assert!(sized_bytes >= sparkles_core::id::INLINE_DOUBLE_DECODE_PEAK_BYTES);
        assert_eq!(scratch_bytes, 0);

        // 3. Ordinary reference output (`infer_with_exec` and `infer_set_with_exec`) renders
        //    the subnormal inline double without hitting the debug assertion, and refuses
        //    cleanly under a cap strictly below its measured peak.
        let profile = Profile::Rules(
            "@prefix ex: <http://ex.org/> . [r: (?x ex:p ?y) -> (?x ex:q ?y)]".to_string(),
        );
        let expected_triple = Triple::new(s_node, p_out, term);

        let probe_opts = ReasonOptions {
            max_memory: Some(256 << 10),
            ..ReasonOptions::default()
        };
        let (out_vec, rep_vec) =
            crate::infer_with_extras(snap.clone(), &profile, &Extras::default(), &probe_opts)
                .unwrap();
        assert_eq!(out_vec, vec![expected_triple.clone()]);

        let tight_vec_opts = ReasonOptions {
            max_memory: Some((rep_vec.peak_bytes as usize).saturating_sub(256)),
            ..ReasonOptions::default()
        };
        let err_vec =
            crate::infer_with_extras(snap.clone(), &profile, &Extras::default(), &tight_vec_opts)
                .unwrap_err();
        assert!(
            err_vec
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some(),
            "infer_with_exec under tight cap must return MemoryExceeded, got: {err_vec:#}"
        );

        let set_budget = Budget::new(Some(256 << 10));
        let (out_set, _set_held, rep_set) = crate::infer_set_with_extras(
            snap.clone(),
            &profile,
            &Extras::default(),
            &probe_opts,
            &set_budget,
        )
        .unwrap();
        assert!(out_set.contains(&expected_triple));
        assert_eq!(out_set.len(), 1);

        let tight_set_cap = (rep_set.peak_bytes as usize).saturating_sub(256);
        let tight_set_budget = Budget::new(Some(tight_set_cap));
        let tight_set_opts = ReasonOptions {
            max_memory: Some(tight_set_cap),
            ..ReasonOptions::default()
        };
        let err_set = crate::infer_set_with_extras(
            snap,
            &profile,
            &Extras::default(),
            &tight_set_opts,
            &tight_set_budget,
        )
        .unwrap_err();
        assert!(
            err_set
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some(),
            "infer_set_with_exec under tight cap must return MemoryExceeded, got: {err_set:#}"
        );
    }

    #[test]
    fn r5_p1_record_program_settled_vocab_capacity_follow_on_and_alloc_free_compile_bytes() {
        let store = Store::in_memory(StoreOptions::default());
        let snap = store.snapshot();
        let control = Control::none();
        let cx = RuleCx {
            new: snap.clone(),
            old: snap.clone(),
            added: &[],
            removed: &[],
            control: &control,
        };

        // 1. `term_approx_bytes` (even on nested RDF 1.2 triple terms) and
        //    `RuleProgram::compile_bytes` are strictly allocation-free.
        let inner = Triple::new(
            NamedNode::new_unchecked("http://ex.org/a"),
            NamedNode::new_unchecked("http://ex.org/b"),
            Term::Literal(oxrdf::Literal::new_simple_literal("nested")),
        );
        let nested_term = Term::Triple(Box::new(Triple::new(
            NamedNode::new_unchecked("http://ex.org/outer"),
            NamedNode::new_unchecked("http://ex.org/rel"),
            Term::Triple(Box::new(inner)),
        )));
        let (approx_sz, approx_peak, approx_largest) =
            crate::alloc_probe::peak_and_largest_of(|| term_approx_bytes(&nested_term));
        assert!(approx_sz > 0);
        assert_eq!(
            (approx_peak, approx_largest),
            (0, 0),
            "term_approx_bytes must not allocate"
        );

        // 230 distinct unstored constants cross 225 keys (keys cap=256, map cap=448).
        let mut many_const_rules = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..230usize {
            many_const_rules.push_str(&format!("[r{i}: (?x ex:p ?y) -> (?x ex:k{i} ?y)]\n"));
        }
        let parsed = crate::parse_rules(&many_const_rules).unwrap();
        let (compile_res, compile_peak, compile_largest) =
            crate::alloc_probe::peak_and_largest_of(|| RuleProgram::compile_bytes(&parsed));
        let compile_bytes = compile_res.unwrap();
        assert!(compile_bytes > 0);
        assert_eq!(
            (compile_peak, compile_largest),
            (0, 0),
            "RuleProgram::compile_bytes must be strictly allocation-free"
        );

        // 2. Physical-capacity regression just after local table growth (225+ distinct keys)
        //    and a follow-on admission while the grown table remains live.
        let unlimited = Budget::unlimited();
        let (mut prog, mut held) = RuleProgram::new_budgeted(&parsed, &unlimited).unwrap();
        prog.begin_budgeted(&cx, &mut held).unwrap();
        assert!(prog.terms_key_count() >= 225);
        assert_eq!(held.bytes(), prog.heap_bytes());
        assert!(
            prog.terms_table_bytes() >= 14_864,
            "settled local table credit ({}) must cover >= 14,864 physical bytes at 225+ keys",
            prog.terms_table_bytes()
        );

        let settled = prog.heap_bytes();
        // While the grown table remains live, a budget of `settled + 512` admits the settled
        // program (including its full grown Vec + HashMap capacities) and must refuse a
        // follow-on 1024-byte admission.
        let follow_budget = Budget::new(Some(settled + 512));
        let _live_prog = Held::try_new(&follow_budget, settled).unwrap();
        assert!(
            Held::try_new(&follow_budget, 1024).is_err(),
            "follow-on admission must not fit into undercharged headroom while grown table is live"
        );

        // 3. Canonical-literal formatting scratch admission BEFORE `id::inline_id` during
        //    `RuleProgram::begin_budgeted` for the subnormal `f64::from_bits(0x10)` double.
        let dbl_store = Store::in_memory(StoreOptions::default());
        {
            let mut txn = dbl_store.write();
            let mut labels = std::collections::HashMap::new();
            for p in ["http://ex.org/p", "http://ex.org/q"] {
                let q = Quad::new(
                    NamedNode::new_unchecked("http://ex.org/seed"),
                    NamedNode::new_unchecked(p),
                    Term::NamedNode(NamedNode::new_unchecked("http://ex.org/v")),
                    GraphName::DefaultGraph,
                );
                let enc = txn.encode_quad(&q, &mut labels).unwrap();
                txn.insert(enc).unwrap();
            }
            txn.commit().unwrap();
        }
        let dsnap = dbl_store.snapshot();
        let dcx = RuleCx {
            new: dsnap.clone(),
            old: dsnap.clone(),
            added: &[],
            removed: &[],
            control: &control,
        };
        let subnormal = oxsdatatypes::Double::from(f64::from_bits(0x10));
        let dbl_rule_text = format!(
            "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
             [r: (?x ex:p ?y) -> (?x ex:q \"{}\"^^xsd:double)]",
            subnormal
        );
        let dbl_rules = crate::parse_rules(&dbl_rule_text).unwrap();
        let (mut probe_prog, _probe_held) =
            RuleProgram::new_budgeted(&dbl_rules, &Budget::unlimited()).unwrap();
        let before_resolve = probe_prog.heap_bytes();
        // Use a small finite cap (16 KiB -> 1-byte `Budget` step) so `probe_b.peak()` measures
        // exact byte-level resolution peak without the 16 KiB `MAX_STEP` slack of unlimited budgets.
        let probe_b = Budget::new(Some(16 << 10));
        let mut probe_h = Held::try_new(&probe_b, before_resolve).unwrap();
        probe_prog.begin_budgeted(&dcx, &mut probe_h).unwrap();
        let resolve_peak = probe_b.peak();

        // Build a fresh program with cap `resolve_peak - 512`: leaves room for resolution
        // buffers + stored IRI lookups, but strictly less than the 1024-byte inline-double
        // formatting scratch.
        let (mut dbl_prog, _dbl_held) =
            RuleProgram::new_budgeted(&dbl_rules, &Budget::unlimited()).unwrap();
        let (_, bt_peak, bt_largest) = crate::alloc_probe::peak_and_largest_of(|| {
            anyhow::Error::new(crate::budget::MemoryExceeded {
                limit: 512,
                context: String::new(),
            })
        });
        let tight_dbl = Budget::new(Some(resolve_peak.saturating_sub(512)));
        let mut tight_dbl_held = Held::try_new(&tight_dbl, dbl_prog.heap_bytes()).unwrap();
        let (res_dbl, peak_dbl, largest_dbl) = crate::alloc_probe::peak_and_largest_of(|| {
            dbl_prog.begin_budgeted(&dcx, &mut tight_dbl_held)
        });
        assert!(
            res_dbl
                .unwrap_err()
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some()
        );
        assert!(
            peak_dbl < bt_peak.saturating_add(512) && largest_dbl <= bt_largest.max(511),
            "inline double constant must refuse before allocating the 528-byte formatting buffer (peak={peak_dbl}, largest={largest_dbl}, bt_peak={bt_peak}, bt_largest={bt_largest})"
        );
        // With the full `resolve_peak` budget, resolution succeeds cleanly.
        let exact_dbl = Budget::new(Some(resolve_peak));
        let mut exact_dbl_held = Held::try_new(&exact_dbl, dbl_prog.heap_bytes()).unwrap();
        dbl_prog
            .begin_budgeted(&dcx, &mut exact_dbl_held)
            .expect("inline double resolution fits at exact measured peak");
    }

    #[test]
    fn r6_p1_inline_double_shrunk_capacity_and_multi_triple_reference_output() {
        let _ = rayon::current_num_threads();
        let store = Store::in_memory(StoreOptions::default());
        let pos_subnormal = oxsdatatypes::Double::from(f64::from_bits(0x10));
        let neg_subnormal = oxsdatatypes::Double::from(-f64::from_bits(0x10));
        let pos_term = Term::Literal(oxrdf::Literal::new_typed_literal(
            pos_subnormal.to_string(),
            oxrdf::vocab::xsd::DOUBLE,
        ));
        let neg_term = Term::Literal(oxrdf::Literal::new_typed_literal(
            neg_subnormal.to_string(),
            oxrdf::vocab::xsd::DOUBLE,
        ));
        let pos_id =
            sparkles_core::id::inline_id(&pos_term).expect("f64::from_bits(0x10) must inline");
        let neg_id =
            sparkles_core::id::inline_id(&neg_term).expect("-f64::from_bits(0x10) must inline");
        assert_eq!(pos_id.tag(), Tag::Double);
        assert_eq!(neg_id.tag(), Tag::Double);

        let p_in = NamedNode::new_unchecked("http://ex.org/p");
        let subjects_per_sign = 64usize;
        {
            let mut txn = store.write();
            let mut labels = std::collections::HashMap::new();
            for i in 0..subjects_per_sign {
                for (prefix, term, expected_id) in
                    [("pos", &pos_term, pos_id), ("neg", &neg_term, neg_id)]
                {
                    let q = Quad::new(
                        NamedNode::new_unchecked(format!("http://ex.org/{prefix}_{i}")),
                        p_in.clone(),
                        term.clone(),
                        GraphName::DefaultGraph,
                    );
                    let enc = txn.encode_quad(&q, &mut labels).unwrap();
                    assert_eq!(enc[2], expected_id);
                    txn.insert(enc).unwrap();
                }
            }
            txn.commit().unwrap();
        }
        let snap = store.snapshot();
        let terms = crate::terms::Terms::new(snap.clone());

        // 1. Live-term + guard physical allocator probe for both positive and negative
        //    subnormal inline doubles across both `decode_snapshot_term_admitted` and
        //    `Terms::term_admitted`.
        let bound = Budget::new(Some(sparkles_core::id::INLINE_DOUBLE_DECODE_PEAK_BYTES));
        for (label, id, expected) in [
            ("positive subnormal", pos_id, &pos_term),
            ("negative subnormal", neg_id, &neg_term),
        ] {
            let before_snap = crate::alloc_probe::live_bytes();
            let ((decoded_snap, held_snap), peak_snap, _) =
                crate::alloc_probe::peak_and_largest_of(|| {
                    decode_snapshot_term_admitted(&snap, id, Some(&bound)).unwrap()
                });
            let live_snap = (crate::alloc_probe::live_bytes() - before_snap).max(0) as usize;
            let charged_snap = held_snap.as_ref().unwrap().bytes();
            assert_eq!(decoded_snap.as_ref(), Some(expected));
            assert!(
                peak_snap <= sparkles_core::id::INLINE_DOUBLE_DECODE_PEAK_BYTES,
                "{label} snapshot decode peak ({peak_snap}) exceeded 1024 B bound"
            );
            assert!(
                live_snap <= charged_snap,
                "{label} snapshot decode retained {live_snap} live heap bytes while guard only holds {charged_snap} bytes"
            );
            drop((decoded_snap, held_snap));

            let before_term = crate::alloc_probe::live_bytes();
            let ((decoded_term, held_term), peak_term, _) =
                crate::alloc_probe::peak_and_largest_of(|| {
                    terms.term_admitted(id.0, &bound).unwrap()
                });
            let live_term = (crate::alloc_probe::live_bytes() - before_term).max(0) as usize;
            let charged_term = held_term.bytes();
            assert_eq!(decoded_term.as_ref(), Some(expected));
            assert!(
                peak_term <= sparkles_core::id::INLINE_DOUBLE_DECODE_PEAK_BYTES,
                "{label} reasoner decode peak ({peak_term}) exceeded 1024 B bound"
            );
            assert!(
                live_term <= charged_term,
                "{label} reasoner decode retained {live_term} live heap bytes while guard only holds {charged_term} bytes"
            );
            drop((decoded_term, held_term));
        }

        // 2. Multi-triple reference output (`(?s ex:p ?o) -> (?s ex:q ?o)` over 128 distinct
        //    subjects with subnormal double objects) under a tight finite cap that would
        //    expose cumulative 203 B/triple undercharging (~26 KiB across 128 triples).
        let expected_triples = subjects_per_sign * 2;
        let profile = Profile::Rules(
            "@prefix ex: <http://ex.org/> . [r: (?s ex:p ?o) -> (?s ex:q ?o)]".to_string(),
        );
        let probe_opts = ReasonOptions {
            max_memory: Some(2 << 20),
            ..ReasonOptions::default()
        };

        // Calibrate `infer_set_with_extras` peak, then run under that exact tight cap and
        // probe live physical bytes while BOTH `out_set` and `set_held` remain live.
        let cal_budget = Budget::new(Some(2 << 20));
        let (cal_set, cal_held, cal_rep) = crate::infer_set_with_extras(
            snap.clone(),
            &profile,
            &Extras::default(),
            &probe_opts,
            &cal_budget,
        )
        .unwrap();
        assert_eq!(cal_set.len(), expected_triples);
        let tight_set_cap = cal_rep.peak_bytes as usize;
        drop((cal_set, cal_held, cal_rep));

        let tight_set_budget = Budget::new(Some(tight_set_cap));
        let tight_set_opts = ReasonOptions {
            max_memory: Some(tight_set_cap),
            ..ReasonOptions::default()
        };
        let before_set = crate::alloc_probe::live_bytes();
        let (out_set, set_held, rep_set) = crate::infer_set_with_extras(
            snap.clone(),
            &profile,
            &Extras::default(),
            &tight_set_opts,
            &tight_set_budget,
        )
        .unwrap();
        assert_eq!(out_set.len(), expected_triples);
        drop(rep_set);
        let live_set = (crate::alloc_probe::live_bytes() - before_set).max(0) as usize;
        assert!(
            live_set <= set_held.bytes(),
            "multi-triple reference set retained {live_set} physical bytes vs {} settled guard bytes",
            set_held.bytes()
        );
        let remaining_set = tight_set_budget.available();
        let follow_set = Held::try_new_exact(&tight_set_budget, remaining_set).unwrap();
        assert!(
            live_set + follow_set.bytes() <= tight_set_cap,
            "physical live set ({live_set}) + follow-on admission ({}) must not exceed cap ({tight_set_cap})",
            follow_set.bytes()
        );
        drop((follow_set, out_set, set_held));

        // Verify `infer_with_extras` vector output stays physically within its tight cap
        // and refuses cleanly just below its exact peak.
        let (_, cal_vec_rep) =
            crate::infer_with_extras(snap.clone(), &profile, &Extras::default(), &probe_opts)
                .unwrap();
        let cal_vec_cap = cal_vec_rep.peak_bytes as usize;
        let tight_vec_ok_opts = ReasonOptions {
            max_memory: Some(cal_vec_cap),
            ..ReasonOptions::default()
        };
        let before_vec = crate::alloc_probe::live_bytes();
        let (out_vec, rep_vec) = crate::infer_with_extras(
            snap.clone(),
            &profile,
            &Extras::default(),
            &tight_vec_ok_opts,
        )
        .unwrap();
        assert_eq!(out_vec.len(), expected_triples);
        let vec_peak = rep_vec.peak_bytes as usize;
        drop(rep_vec);
        let live_vec = (crate::alloc_probe::live_bytes() - before_vec).max(0) as usize;
        assert!(
            live_vec <= vec_peak,
            "multi-triple reference vector retained {live_vec} physical bytes above reported peak {vec_peak}"
        );
        drop(out_vec);

        let tight_vec_opts = ReasonOptions {
            max_memory: Some(vec_peak.saturating_sub(256)),
            ..ReasonOptions::default()
        };
        let err_vec = crate::infer_with_extras(snap, &profile, &Extras::default(), &tight_vec_opts)
            .unwrap_err();
        assert!(
            err_vec
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some(),
            "multi-triple infer_with_extras under tight cap must return MemoryExceeded, got: {err_vec:#}"
        );
    }

    #[test]
    fn r6_p1_cloned_one_key_rule_program_and_live_guard_follow_on() {
        let control = Control::none();

        // 1. Cloned 1-key `RuleProgram`: resolve at `snap1` (where `ex:p` is stored and only
        //    `ex:c0` is local -> 1 local key), clone (`keys.capacity() == 1`), then resolve at
        //    empty `snap2` where `ex:p` becomes the 2nd local key (`Vec` grows 1 -> 4).
        let store1 = Store::in_memory(StoreOptions::default());
        {
            let mut txn = store1.write();
            let mut labels = std::collections::HashMap::new();
            let q = Quad::new(
                NamedNode::new_unchecked("http://ex.org/seed"),
                NamedNode::new_unchecked("http://ex.org/p"),
                Term::NamedNode(NamedNode::new_unchecked("http://ex.org/v")),
                GraphName::DefaultGraph,
            );
            let enc = txn.encode_quad(&q, &mut labels).unwrap();
            txn.insert(enc).unwrap();
            txn.commit().unwrap();
        }
        let snap1 = store1.snapshot();
        let cx1 = RuleCx {
            new: snap1.clone(),
            old: snap1.clone(),
            added: &[],
            removed: &[],
            control: &control,
        };
        let one_key_rules =
            crate::parse_rules("@prefix ex: <http://ex.org/> . [r: (?x ex:p ?y) -> (?x ex:c0 ?y)]")
                .unwrap();
        let (mut base_prog, mut base_held) =
            RuleProgram::new_budgeted(&one_key_rules, &Budget::unlimited()).unwrap();
        base_prog.begin_budgeted(&cx1, &mut base_held).unwrap();
        assert_eq!(base_prog.terms_key_count(), 1);

        let store2 = Store::in_memory(StoreOptions::default());
        let snap2 = store2.snapshot();
        let cx2 = RuleCx {
            new: snap2.clone(),
            old: snap2.clone(),
            added: &[],
            removed: &[],
            control: &control,
        };

        // Calibrate exact peak on a 16 KiB budget (1-byte `Budget` step).
        let mut probe_cloned = base_prog.clone();
        let probe_b = Budget::new(Some(16 << 10));
        let mut probe_h = Held::try_new(&probe_b, probe_cloned.heap_bytes()).unwrap();
        probe_cloned.begin_budgeted(&cx2, &mut probe_h).unwrap();
        assert_eq!(probe_cloned.terms_key_count(), 2);
        let exact_peak = probe_b.peak();

        // A cap of `exact_peak - 8` covers 1 -> 2 (+16 B) plus 8 B, but NOT 1 -> 4 (+32 B),
        // so `begin_budgeted` must refuse cleanly BEFORE mutating `cloned.terms`.
        let mut cloned = base_prog.clone();
        let tight_b = Budget::new(Some(exact_peak.saturating_sub(8)));
        let mut tight_h = Held::try_new(&tight_b, cloned.heap_bytes()).unwrap();
        let res = cloned.begin_budgeted(&cx2, &mut tight_h);
        assert!(
            res.unwrap_err()
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some(),
            "cloned 1-key RuleProgram must refuse when budget covers 1 -> 2 but not 1 -> 4"
        );
        assert_eq!(
            cloned.terms_key_count(),
            1,
            "cloned 1-key RuleProgram must not mutate local vocabulary on refusal"
        );

        let exact_b = Budget::new(Some(exact_peak));
        let mut exact_h = Held::try_new(&exact_b, cloned.heap_bytes()).unwrap();
        cloned
            .begin_budgeted(&cx2, &mut exact_h)
            .expect("cloned 1-key RuleProgram succeeds when full 1 -> 4 peak is available");
        assert_eq!(cloned.terms_key_count(), 2);
        assert_eq!(exact_h.bytes(), cloned.heap_bytes());

        // 2. Follow-on allocation against the ORIGINAL live 230-key `RuleProgram` guard on
        //    the same finite budget.
        let mut many_const_rules = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..230usize {
            many_const_rules.push_str(&format!("[r{i}: (?x ex:p ?y) -> (?x ex:k{i} ?y)]\n"));
        }
        let parsed = crate::parse_rules(&many_const_rules).unwrap();

        let cal_b = Budget::new(Some(512 << 10));
        let (mut cal_prog, mut cal_held) = RuleProgram::new_budgeted(&parsed, &cal_b).unwrap();
        cal_prog.begin_budgeted(&cx2, &mut cal_held).unwrap();
        let cap = cal_b.peak();
        drop((cal_prog, cal_held));

        let live_budget = Budget::new(Some(cap));
        let before_prog = crate::alloc_probe::live_bytes();
        let (mut prog, mut held) = RuleProgram::new_budgeted(&parsed, &live_budget).unwrap();
        prog.begin_budgeted(&cx2, &mut held).unwrap();
        let physical_prog = (crate::alloc_probe::live_bytes() - before_prog).max(0) as usize;

        assert!(prog.terms_key_count() >= 225);
        assert!(prog.terms_table_bytes() >= 14_864);
        assert_eq!(held.bytes(), prog.heap_bytes());
        assert!(
            physical_prog <= held.bytes(),
            "live 230-key RuleProgram physical heap ({physical_prog}) must not exceed its live guard ({})",
            held.bytes()
        );

        let avail = live_budget.available();
        assert!(
            Held::try_new(&live_budget, avail + 64).is_err(),
            "follow-on allocation past remaining headroom on the original live RuleProgram budget must fail"
        );
        let follow = Held::try_new_exact(&live_budget, avail).unwrap();
        assert!(
            physical_prog + follow.bytes() <= cap,
            "physical RuleProgram heap ({physical_prog}) + follow-on admission ({}) must fit within cap ({cap})",
            follow.bytes()
        );
        drop((follow, prog, held));
        assert_eq!(live_budget.used(), 0);
    }
}
