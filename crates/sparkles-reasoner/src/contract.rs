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
//!   [`verify_triple_set_parity`], [`verify_store_parity`]).
//!
//! The first vertical slice wires [`ReasonerMaintainer`] directly into the reasoner's
//! exact-mode `FixedPoint<TierProgram>` materialization path and provides
//! [`RuleProgramMaintainer`] for one-step derivation-record maintenance over
//! `FixedPoint<RuleProgram>`.

use crate::fixpoint::{self, Record, RuleCx, RuleProgram};
use crate::inputs::{GraphRef, Inputs, Resolved};
use crate::parser::Rule;
use crate::{
    Cache, DEFAULT_MAX_INFERRED, Extras, INFERRED_GRAPH, InspectFn, Method, Profile, ProgressFn,
    ReasonOptions, ReasonReport, ReasoningPool, WitnessReport,
};
use oxrdf::{GraphName, NamedNode, Quad, Term, Triple};
use sparkles_core::id::Id;
use sparkles_core::incr::DeltaSet;
use sparkles_core::incr::fixpoint::FixedPoint;
use sparkles_core::incr::footprint::{Entry as FootprintEntry, FGraph, Footprint};
use sparkles_core::incr::prov::Provenance;
use sparkles_core::index::Perm;
use sparkles_core::store::{Snapshot, Store, StoreOptions};
use sparkles_core::task::Control;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

// ------------------------------------------------ epoch & state identity ----

/// Exact store epoch that a derivation read or produced.
///
/// Captures dataset identity, commit sequence, storage generation identity, delta
/// vocabulary size, and default-graph union mode so generation switches and clones are
/// never confused with same-generation incremental steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DerivationEpoch {
    /// Dataset family identity (distinguishes clones and distinct datasets).
    pub dataset_id: uuid::Uuid,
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
    /// Capture the epoch of `snap`.
    pub fn from_snapshot(snap: &Snapshot) -> DerivationEpoch {
        DerivationEpoch {
            dataset_id: snap.dataset_id,
            commit: snap.commit,
            generation_uid: snap.generation.uid,
            dvocab_len: snap.dvocab_len,
            union_default_graph: snap.union_default_graph,
        }
    }

    /// Whether `self` and `other` belong to the same dataset and storage generation.
    pub fn same_generation(&self, other: &DerivationEpoch) -> bool {
        self.dataset_id == other.dataset_id && self.generation_uid == other.generation_uid
    }

    /// Whether `self` is at or after `prior` on the same dataset.
    pub fn is_at_or_after(&self, prior: &DerivationEpoch) -> bool {
        self.dataset_id == prior.dataset_id && self.commit >= prior.commit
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
        if self.epoch.dataset_id != target.epoch.dataset_id {
            return Err(FallbackReason::DatasetMismatch);
        }
        if self.epoch.commit > target.epoch.commit {
            return Err(FallbackReason::EpochMovedBackwards {
                since: self.epoch.commit,
                head: target.epoch.commit,
            });
        }
        if self.program.kind != target.program.kind
            || self.program.program_digest != target.program.program_digest
        {
            return Err(FallbackReason::ProgramChanged);
        }
        if self.program.inputs != target.program.inputs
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
/// becomes `Unknown` whenever a history gap prevents verification.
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

/// Evaluate freshness of `state` against `target` using `state.read_footprint` and
/// `DeltaSet::read`. Never advances freshness across an unexamined history gap.
pub fn evaluate_freshness(
    store: &Store,
    state: &DerivationStateId,
    target: &Snapshot,
) -> DerivationFreshness {
    if target.dataset_id != state.epoch.dataset_id
        || target.commit < state.epoch.commit
        || target.union_default_graph != state.epoch.union_default_graph
    {
        return DerivationFreshness::Stale;
    }
    if target.generation.uid != state.epoch.generation_uid {
        return DerivationFreshness::Unknown;
    }
    if target.commit == state.epoch.commit {
        return DerivationFreshness::Current;
    }
    let delta = DeltaSet::read(store, state.epoch.commit, &Control::none());
    if !delta.complete
        || delta.snapshot.commit != target.commit
        || delta.snapshot.generation.uid != target.generation.uid
    {
        return DerivationFreshness::Unknown;
    }
    let resolved = state.read_footprint.resolve(&delta.snapshot);
    if resolved.touches(delta.added.iter().chain(&delta.removed)) {
        DerivationFreshness::Stale
    } else {
        DerivationFreshness::Current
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
    /// Delta could not be computed (history gap, commit race, or unsupported diff).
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
        let mut labels = Default::default();
        for t in &self.removed {
            let q = Quad::new(
                t.subject.clone(),
                t.predicate.clone(),
                t.object.clone(),
                graph_name.clone(),
            );
            let encoded = txn.encode_quad(&q, &mut labels)?;
            txn.delete(encoded)?;
        }
        for t in &self.added {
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
    /// When checked against the derivation's [`Footprint`], whether the input delta
    /// intersected the footprint.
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
    /// The prior state belonged to a different dataset.
    DatasetMismatch,
    /// No prior closure state was kept in memory or saved on disk for the prior commit.
    NoPriorState { since: u64, detail: String },
    /// The change stream between the prior commit and the head could not be read.
    DeltaUnavailable { reason: String },
    /// The rules, vocabularies, or switches changed since the previous run.
    ProgramChanged,
    /// The resolved input or watched graphs changed since the previous run.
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
    /// Backward/forward deletion held more scratch memory beside the closure than its
    /// memory bound allows.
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
                write!(f, "the kept closure belongs to another dataset")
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
    /// Peak estimated heap bytes held during the run.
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
    /// Run a bounded full recomputation over the exact committed target snapshot and
    /// compare the resulting derived set (and optional Z-set delta) against the
    /// maintained output.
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

/// Observer callback invoked after each parity verification run.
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

/// Compare two canonical triple sets and produce a bounded [`ParityReport`].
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
    }
}

/// Read the triples currently materialized in [`INFERRED_GRAPH`] at `snap` as canonical
/// triple strings.
pub fn read_inferred_triples(snap: &Snapshot) -> anyhow::Result<BTreeSet<String>> {
    let Some(g) = snap.lookup_iri(INFERRED_GRAPH) else {
        return Ok(BTreeSet::new());
    };
    let mut out = BTreeSet::new();
    for k in snap.scan_keys(Perm::Gspo, &[g.0])? {
        let q = snap
            .quad_to_terms(&Perm::Gspo.to_quad(&k))
            .ok_or_else(|| anyhow::anyhow!("inferred quad could not be decoded at snapshot"))?;
        out.insert(Triple::new(q.subject, q.predicate, q.object).to_string());
    }
    Ok(out)
}

/// One signed Z-set entry over snapshot-ID triples (`+1` added, `-1` removed).
pub type TripleZSetEntry = ([Id; 3], i64);

/// Check that applying `zset` (weights `+1` and `-1` decoded at `snap`) to `pre` yields
/// `post` with no duplicate or invalid transitions.
pub fn verify_zset_transition(
    snap: &Snapshot,
    pre: &BTreeSet<String>,
    post: &BTreeSet<String>,
    zset: &[TripleZSetEntry],
) -> anyhow::Result<Option<String>> {
    let mut expected = pre.clone();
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
            Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
            Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
            other => {
                return Ok(Some(format!("zset triple has non-subject term {other}")));
            }
        };
        let Term::NamedNode(p) = p else {
            return Ok(Some(format!("zset triple has non-IRI predicate {p}")));
        };
        let text = Triple::new(s, p, o).to_string();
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
    let maintained = read_inferred_triples(snap)?;
    let zset_mismatch = match zset_check {
        Some((pre, zset)) => verify_zset_transition(snap, pre, &maintained, zset)?,
        None => None,
    };
    let opts = ReasonOptions {
        inputs: inputs.clone(),
        max_memory: limits.max_memory_bytes,
        max_inferred: limits.max_inferred,
        max_iterations: limits.max_iterations,
        ..ReasonOptions::default()
    };
    let (reference, ref_report) = match profile {
        Profile::ShaclAf(cfg) => {
            // SHACL-AF materializes inside a write transaction to intern computed terms;
            // isolate the reference recomputation in a private in-memory store copied
            // from the exact watched graphs of `snap`.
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
            let mut labels = Default::default();
            for g in &graphs {
                if let Some(gid) = g.id(snap) {
                    for k in snap.scan_keys(Perm::Gspo, &[gid.0])? {
                        let q = snap.quad_to_terms(&Perm::Gspo.to_quad(&k)).ok_or_else(|| {
                            anyhow::anyhow!("input quad could not be decoded at snapshot")
                        })?;
                        let encoded = txn.encode_quad(&q, &mut labels)?;
                        txn.insert(encoded)?;
                    }
                }
            }
            txn.commit()?;
            let rep = crate::materialize_with(&isolated, profile, extras, &opts)?;
            let triples = read_inferred_triples(&isolated.snapshot())?;
            (triples, rep)
        }
        _ => {
            let (triples, rep) = crate::infer_with_extras(snap.clone(), profile, extras, &opts)?;
            let set: BTreeSet<String> = triples.into_iter().map(|t| t.to_string()).collect();
            (set, rep)
        }
    };
    let ref_budget = BudgetReport {
        peak_memory_bytes: ref_report.peak_bytes,
        memory_limit_bytes: limits.max_memory_bytes.map(|b| b as u64),
        iterations: ref_report.iterations,
        base_scans: ref_report.base_scans,
        threads: ref_report.threads,
        total_millis: ref_report.millis,
        ..BudgetReport::default()
    };
    Ok(verify_triple_set_parity(
        &maintained,
        &reference,
        reported_count,
        DerivationEpoch::from_snapshot(snap),
        ref_budget,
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
    /// Total live derived facts after the step.
    pub inferred_total: u64,
    /// Signed Z-set of derived triple changes (`+1` added, `-1` removed), when requested
    /// and available from an incremental pass.
    pub inferred_zset: Option<Vec<([Id; 3], i64)>>,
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
}

impl Default for ContractControls {
    fn default() -> ContractControls {
        ContractControls {
            mode: MaintenanceMode::IncrementalWithBoundedFallback,
            max_deletion_visits: None,
            max_deletion_held_bytes: None,
            large_deletion_ratio_denom: Some(crate::LARGE_DELETION),
            large_deletion_min_explicit: 10_000,
        }
    }
}

/// Internal detailed execution telemetry returned by `materialize_contract`.
pub(crate) struct MaterializeOutcome {
    pub report: ReasonReport,
    pub target_epoch: DerivationEpoch,
    pub fallback_reason: Option<FallbackReason>,
    pub delta_source: DeltaSource,
    pub base_moved: u64,
    pub deletion_visits: u64,
    pub deletion_visit_limit: Option<u64>,
    pub deletion_peak_held_bytes: u64,
    pub deletion_held_limit_bytes: Option<u64>,
    pub delete_micros: u64,
    pub insert_micros: u64,
}

// ----------------------- vertical slice 1: ReasonerMaintainer ------------

/// First vertical slice of the unified maintained derivation contract over the reasoner's
/// `FixedPoint<TierProgram>` + `TierStore` materialization engine.
///
/// Reuses the exact same `materialize_incremental` / `update_closure` / `Cache` code path
/// while exposing typed epoch identity, F13 [`Footprint`]-backed freshness, structured
/// [`FallbackReason`], work/memory [`BudgetReport`], and exact parity verification against
/// bounded full recomputation.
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

    /// Override the tracked prior state (useful for testing backwards commits, dataset
    /// mismatches, or resuming from a persisted commit without an in-memory cache).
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
}

impl MaintainedDerivation for ReasonerMaintainer {
    fn state(&self) -> Option<&DerivationStateId> {
        self.state.as_ref()
    }

    fn maintain(
        &mut self,
        store: &Store,
        request: &MaintenanceRequest,
    ) -> anyhow::Result<MaintenanceReport> {
        let previous_state = self.state.clone();
        let pre_snap = store.snapshot();
        let dataset_mismatch = previous_state
            .as_ref()
            .is_some_and(|prev| prev.epoch.dataset_id != pre_snap.dataset_id);
        if dataset_mismatch && request.mode == MaintenanceMode::IncrementalOnly {
            return Err(FallbackRefused(FallbackReason::DatasetMismatch).into());
        }
        let since = if dataset_mismatch {
            None
        } else {
            previous_state.as_ref().map(|s| s.epoch.commit)
        };
        let touches_footprint = previous_state.as_ref().and_then(|prev| {
            match evaluate_freshness(store, prev, &pre_snap) {
                DerivationFreshness::Stale => Some(true),
                DerivationFreshness::Current => Some(false),
                DerivationFreshness::Unknown => None,
            }
        });

        let want_zset = request.emit_zset
            || (request.parity.mode == ParityMode::CompareAgainstBoundedFull
                && request.parity.verify_zset);
        let pre_inferred = if request.parity.mode == ParityMode::CompareAgainstBoundedFull
            && request.parity.verify_zset
        {
            Some(read_inferred_triples(&pre_snap)?)
        } else {
            None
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
            inferred_change: want_zset,
            inspect: request.inspect.clone(),
            ..ReasonOptions::default()
        };
        let controls = ContractControls {
            mode: request.mode,
            max_deletion_visits: request.limits.max_deletion_visits,
            max_deletion_held_bytes: request.limits.max_deletion_held_bytes,
            large_deletion_ratio_denom: request.limits.large_deletion_ratio_denom,
            large_deletion_min_explicit: request.limits.large_deletion_min_explicit,
        };
        let inc = crate::Incremental {
            since,
            cache: self.cache.as_ref(),
        };
        let mut outcome =
            crate::materialize_contract(store, &self.profile, &self.extras, inc, &opts, &controls)?;
        if dataset_mismatch && outcome.fallback_reason.is_none() {
            outcome.fallback_reason = Some(FallbackReason::DatasetMismatch);
            outcome.report.fallback = Some(FallbackReason::DatasetMismatch.to_string());
        }

        let post_snap = store.snapshot();
        let resolved = outcome.report.inputs.clone().unwrap_or_default();
        let footprint = footprint_for_resolved(&resolved);
        let committed_epoch = if outcome
            .report
            .receipt
            .as_ref()
            .is_some_and(|r| r.committed && post_snap.commit == r.commit.seq)
        {
            DerivationEpoch::from_snapshot(&post_snap)
        } else {
            outcome.target_epoch
        };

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

        let parity = match request.parity.mode {
            ParityMode::Off => None,
            ParityMode::CompareAgainstBoundedFull => {
                let zset_check = match (
                    pre_inferred.as_ref(),
                    outcome.report.inferred_change.as_deref(),
                ) {
                    (Some(pre), Some(zset)) if outcome.report.method == Method::Incremental => {
                        Some((pre, zset))
                    }
                    _ => None,
                };
                let parity_report = verify_store_parity(
                    &post_snap,
                    &self.profile,
                    &self.extras,
                    &self.inputs,
                    outcome.report.inferred,
                    &request.parity.limits,
                    zset_check,
                )?;
                if let Some(hook) = &request.parity.hook {
                    hook(&parity_report)?;
                }
                if request.parity.fail_on_mismatch && !parity_report.passed {
                    return Err(ParityViolation {
                        report: Box::new(parity_report),
                    }
                    .into());
                }
                Some(parity_report)
            }
        };

        let changes_ref = outcome.report.changes.as_ref();
        let delta = DeltaSummary {
            from_commit: since,
            to_commit: committed_epoch.commit,
            source: outcome.delta_source,
            base_added: changes_ref.map_or(0, |c| c.base_added),
            base_removed: changes_ref.map_or(0, |c| c.base_removed),
            base_moved: outcome.base_moved,
            derived_added: outcome.report.inferred_added,
            derived_removed: outcome.report.inferred_removed,
            touches_footprint,
        };
        let budget = BudgetReport {
            peak_memory_bytes: outcome.report.peak_bytes,
            memory_limit_bytes: request.limits.max_memory_bytes.map(|b| b as u64),
            deletion_visits: outcome.deletion_visits,
            deletion_visit_limit: outcome.deletion_visit_limit,
            deletion_peak_held_bytes: outcome.deletion_peak_held_bytes,
            deletion_held_limit_bytes: outcome.deletion_held_limit_bytes,
            checked_facts: changes_ref.map_or(0, |c| c.checked),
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
            witness_report,
            parity,
            reason_report: Some(outcome.report),
        })
    }
}

// --------------------- vertical slice 2: RuleProgramMaintainer -----------

/// Record-based (`EXACT = false`) maintained derivation adapter over F13's
/// `FixedPoint<RuleProgram>` (items 417 / 836).
///
/// Keeps one well-founded derivation [`Record`] per fact in `IndexedStore` and exposes
/// the exact same [`MaintainedDerivation`] contract, typed fallback reasons, budget
/// accounting, and parity verification against bounded full rebuild.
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

    /// Render the currently held facts (explicit and derived) at `snap` as canonical
    /// triple strings.
    pub fn render_facts(&self, snap: &Snapshot) -> BTreeSet<String> {
        let Some(fp) = &self.fp else {
            return BTreeSet::new();
        };
        render_rule_program_facts(snap, &fp.program, fp.facts())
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

fn render_rule_program_facts(
    snap: &Snapshot,
    program: &RuleProgram,
    facts: Vec<(fixpoint::Triple, Record)>,
) -> BTreeSet<String> {
    facts
        .into_iter()
        .map(|(t, _)| {
            t.iter()
                .map(|&i| {
                    program
                        .term(snap, i)
                        .map_or_else(String::new, |tm| tm.to_string())
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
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
        let mut target_epoch = DerivationEpoch::from_snapshot(&target_snap);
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

        let mut pre_rendered: Option<BTreeSet<String>> = None;

        let mut fallback_reason: Option<FallbackReason> = None;
        let mut delta_source = DeltaSource::None;
        let mut base_added = 0u64;
        let mut base_removed = 0u64;
        let mut derived_added = 0u64;
        let mut derived_removed = 0u64;
        let mut emitted_zset: Option<Vec<([Id; 3], i64)>> = None;
        let mut executed_method = Method::Full;
        let mut touches_footprint = None;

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

        if try_incremental {
            let prev = previous_state.as_ref().expect("checked");
            let since = prev.epoch.commit;
            let delta = DeltaSet::read(store, since, &control);
            if !delta.complete || delta.snapshot.generation.uid != prev.epoch.generation_uid {
                delta_source = DeltaSource::Unavailable {
                    reason: format!("commit delta from {since} is incomplete"),
                };
                fallback_reason = Some(FallbackReason::DeltaUnavailable {
                    reason: format!("commit delta from {since} is incomplete"),
                });
            } else if let Ok(old_snap) = delta.old() {
                target_snap = delta.snapshot.clone();
                target_epoch = DerivationEpoch::from_snapshot(&target_snap);
                target_state.epoch = target_epoch;
                let resolved_fp = target_state.read_footprint.resolve(&target_snap);
                touches_footprint =
                    Some(resolved_fp.touches(delta.added.iter().chain(&delta.removed)));
                let added = default_graph_triples(&delta.added);
                let removed = default_graph_triples(&delta.removed);
                base_added = added.len() as u64;
                base_removed = removed.len() as u64;
                delta_source = DeltaSource::CommitLogIds;
                if request.parity.mode == ParityMode::CompareAgainstBoundedFull
                    && request.parity.verify_zset
                {
                    pre_rendered = Some(self.render_facts(&old_snap));
                }
                let mut cx = RuleCx {
                    new: target_snap.clone(),
                    old: old_snap,
                    added: &added,
                    removed: &removed,
                    control: &control,
                };
                let fp = self.fp.as_mut().expect("checked");
                if fp.program.begin(&cx) {
                    fallback_reason = Some(FallbackReason::VocabularyRebased);
                } else {
                    let raw_changes = fp.advance(&mut cx, max_bytes)?;
                    let consolidated = sparkles_core::incr::fixpoint::consolidate(&raw_changes);
                    for &(_, w) in &consolidated {
                        if w > 0 {
                            derived_added += w as u64;
                        } else if w < 0 {
                            derived_removed += (-w) as u64;
                        }
                    }
                    emitted_zset = Some(consolidated);
                    executed_method = Method::Incremental;
                }
            } else {
                delta_source = DeltaSource::Unavailable {
                    reason: format!("prior snapshot for commit {since} is unavailable"),
                };
                fallback_reason = Some(FallbackReason::DeltaUnavailable {
                    reason: format!("prior snapshot for commit {since} is unavailable"),
                });
            }
        }

        if executed_method == Method::Full {
            if request.mode == MaintenanceMode::IncrementalOnly {
                let reason = fallback_reason.unwrap_or(FallbackReason::NoPriorEpoch);
                return Err(FallbackRefused(reason).into());
            }
            let mut fp = FixedPoint::new(RuleProgram::new(&self.rules)?);
            fp.set_provenance(Provenance::None);
            let mut cx = RuleCx {
                new: target_snap.clone(),
                old: target_snap.clone(),
                added: &[],
                removed: &[],
                control: &control,
            };
            fp.program.begin(&cx);
            fp.build(&mut cx, max_bytes)?;
            derived_added = fp.len() as u64;
            self.fp = Some(fp);
        }

        let fp = self.fp.as_ref().expect("built");
        let inferred_total = fp.len() as u64;
        let peak_bytes = fp.bytes();

        // Exact parity verification against a fresh bounded FixedPoint::build on `target_snap`.
        let parity = match request.parity.mode {
            ParityMode::Off => None,
            ParityMode::CompareAgainstBoundedFull => {
                let ref_t0 = Instant::now();
                let mut ref_fp = FixedPoint::new(RuleProgram::new(&self.rules)?);
                ref_fp.set_provenance(Provenance::None);
                let mut ref_cx = RuleCx {
                    new: target_snap.clone(),
                    old: target_snap.clone(),
                    added: &[],
                    removed: &[],
                    control: &control,
                };
                ref_fp.program.begin(&ref_cx);
                ref_fp.build(
                    &mut ref_cx,
                    request.parity.limits.max_memory_bytes.map(|b| b as u64),
                )?;
                let maintained_set =
                    render_rule_program_facts(&target_snap, &fp.program, fp.facts());
                let reference_set =
                    render_rule_program_facts(&target_snap, &ref_fp.program, ref_fp.facts());
                let zset_mismatch = match (
                    pre_rendered.as_ref(),
                    emitted_zset.as_deref(),
                    executed_method,
                ) {
                    (Some(pre), Some(zset), Method::Incremental) => {
                        let mut expected = pre.clone();
                        let mut err = None;
                        let mut deltas: BTreeMap<String, i64> = BTreeMap::new();
                        for &(t, w) in zset {
                            let s = t
                                .iter()
                                .map(|&i| {
                                    fp.program
                                        .term(&target_snap, i)
                                        .map_or_else(String::new, |tm| tm.to_string())
                                })
                                .collect::<Vec<_>>()
                                .join(" ");
                            *deltas.entry(s).or_insert(0) += w;
                        }
                        for (s, w) in deltas {
                            match w {
                                0 => {}
                                1 => {
                                    if !expected.insert(s.clone()) {
                                        err = Some(format!("zset re-added existing fact: {s}"));
                                        break;
                                    }
                                }
                                -1 => {
                                    if !expected.remove(&s) {
                                        err = Some(format!("zset removed absent fact: {s}"));
                                        break;
                                    }
                                }
                                other => {
                                    err = Some(format!("unexpected net weight {other} for {s}"));
                                    break;
                                }
                            }
                        }
                        if err.is_none() && expected != maintained_set {
                            err = Some(format!(
                                "zset transition diverged (extra={}, missing={})",
                                expected.difference(&maintained_set).count(),
                                maintained_set.difference(&expected).count()
                            ));
                        }
                        err
                    }
                    _ => None,
                };
                let ref_budget = BudgetReport {
                    peak_memory_bytes: ref_fp.bytes(),
                    memory_limit_bytes: request.parity.limits.max_memory_bytes.map(|b| b as u64),
                    threads: 1,
                    total_millis: ref_t0.elapsed().as_millis() as u64,
                    ..BudgetReport::default()
                };
                let report = verify_triple_set_parity(
                    &maintained_set,
                    &reference_set,
                    inferred_total,
                    target_epoch,
                    ref_budget,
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
                peak_memory_bytes: peak_bytes,
                memory_limit_bytes: max_bytes,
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
            witness_report: None,
            parity,
            reason_report: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_epoch(dataset_id: uuid::Uuid, commit: u64, gen_uid: u64) -> DerivationEpoch {
        DerivationEpoch {
            dataset_id,
            commit,
            generation_uid: gen_uid,
            dvocab_len: 0,
            union_default_graph: false,
        }
    }

    fn sample_state(
        dataset_id: uuid::Uuid,
        commit: u64,
        digest: u64,
        inputs: Vec<GraphRef>,
    ) -> DerivationStateId {
        DerivationStateId {
            epoch: sample_epoch(dataset_id, commit, 1),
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
        let base = sample_state(ds1, 5, 42, vec![GraphRef::Default]);

        // Forward commit with identical program & inputs is compatible.
        let ok = sample_state(ds1, 8, 42, vec![GraphRef::Default]);
        assert!(base.compatible_with(&ok).is_ok());

        // Different dataset fails with DatasetMismatch.
        let diff_ds = sample_state(ds2, 8, 42, vec![GraphRef::Default]);
        assert_eq!(
            base.compatible_with(&diff_ds),
            Err(FallbackReason::DatasetMismatch)
        );

        // Backwards commit fails with EpochMovedBackwards.
        let back = sample_state(ds1, 3, 42, vec![GraphRef::Default]);
        assert_eq!(
            base.compatible_with(&back),
            Err(FallbackReason::EpochMovedBackwards { since: 5, head: 3 })
        );

        // Digest change fails with ProgramChanged.
        let diff_prog = sample_state(ds1, 8, 99, vec![GraphRef::Default]);
        assert_eq!(
            base.compatible_with(&diff_prog),
            Err(FallbackReason::ProgramChanged)
        );

        // Input graph change fails with InputsChanged.
        let diff_in = sample_state(
            ds1,
            8,
            42,
            vec![GraphRef::Default, GraphRef::Named("http://ex.org/g".into())],
        );
        assert_eq!(
            base.compatible_with(&diff_in),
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
        let epoch = sample_epoch(uuid::Uuid::new_v4(), 1, 1);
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
}
