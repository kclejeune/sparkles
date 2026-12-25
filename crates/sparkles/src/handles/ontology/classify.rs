//! OWL 2 EL classification of an open ontology (spec F24): the inferred class hierarchy
//! and the unsatisfiable classes, computed by [`sparkles_owl::classify`] and, on request,
//! written to a named graph as axioms with PROV-O provenance on that graph's header.
//!
//! The dataset keeps its last classification of an ontology read by a caller who reads
//! every graph, with the classifier's saturated state. A classification of the same
//! ontology at the same commit answers from it, and one at a later commit gives the
//! classifier the axioms that changed, so that it saturates again only what they reach.
//! One classification of a dataset runs at a time on that path, and a second caller waits
//! for it under its own deadline and then reads its answer.
//!
//! ```
//! use sparkles::Dataset;
//! use sparkles::handles::ontology::{OntologyRequest, classify::ClassifyRequest};
//! use sparkles::owl::Class;
//!
//! let ds = Dataset::memory();
//! ds.update(
//!     "PREFIX owl: <http://www.w3.org/2002/07/owl#>
//!      PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
//!      PREFIX : <http://ex.org/>
//!      INSERT DATA {
//!        :partOf a owl:ObjectProperty .
//!        :Nucleus rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :partOf ;
//!                                   owl:someValuesFrom :Cell ] .
//!        :CellPart owl:equivalentClass [ a owl:Restriction ; owl:onProperty :partOf ;
//!                                        owl:someValuesFrom :Cell ] .
//!      }",
//! )?;
//! let c = ds.ontology().classify(
//!     &OntologyRequest::default(),
//!     &ClassifyRequest::default(),
//!     &Default::default(),
//! )?;
//! let t = &c.classification.taxonomy;
//! assert!(t.is_subclass(&Class::new("http://ex.org/Nucleus"), &Class::new("http://ex.org/CellPart")));
//! # Ok::<_, sparkles::Error>(())
//! ```

use super::kept::{
    InputKey, KeptClassification, KeptFlight, classification_retained_bytes, retention_cap,
};
use super::{
    EditOutcome, EditRequest, Extra, INFERRED_GRAPH, Ontologies, OntologyRequest, Opened, check,
};
use crate::error::{Error, Result};
use crate::sparql::QueryOptions;
use crate::store::Snapshot;
use crate::{Budget, BudgetKind};
use oxrdf::{Literal, NamedNode, Term, Triple};
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::algo::Control;
use sparkles_core::algo::pool::Par;
use sparkles_owl::classify::{
    Changes, Classification, Excluded, Expansion, Limits, Saturation, Unmapped, logical,
};
use sparkles_owl::read::Mode;
use sparkles_owl::transform::Dropped;
use sparkles_owl::{
    AnnotationProperty, AnnotationValue, Axiom, AxiomKind, ClassExpression, Entity, EntityKind,
    vocab,
};
use sparkles_reasoner::inputs::{GraphRef, ImportMode};
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// The most estimated bytes of a classifier the dataset keeps between classifications.
/// A larger one is dropped after its run, and the next run starts again.
pub const CACHE_MAX_BYTES: usize = 1 << 30;

const PROV: &str = "http://www.w3.org/ns/prov#";

/// What a classification covers and where it writes. The default classifies the whole
/// ontology, the terminology with the assertions the store holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassifyRequest {
    /// classify with the assertions the store holds, which the default does and which can
    /// make the ontology inconsistent. False classifies the terminology alone, and any
    /// assertion with logical content then counts as left out. The dataset keeps
    /// assertion-inclusive classifications separately from terminology-only runs.
    pub assertions: bool,
    /// the worker threads asked for (0: the most one call of the algorithm pool may
    /// take); the algorithm pool admits them
    pub threads: usize,
    /// a named graph to write the taxonomy to, which must not be one of the graphs read
    pub target: Option<GraphRef>,
    /// the message of the commit that writes the taxonomy
    pub message: Option<String>,
    /// a class the caller asks about: a taxonomy without it is not found, and then
    /// nothing is written
    pub about: Option<String>,
    /// classify by the OWL 2 EL rules alone, as ELK does, with every axiom outside
    /// OWL 2 EL left out; the default also takes the Horn axioms outside OWL 2 EL
    /// ([`sparkles_owl::classify::Limits::el_only`]). The dataset keeps EL-only
    /// classifications separately from default runs.
    pub el_only: bool,
    /// a classification run (EL, Horn, or disjunctive) that its deadline, cancellation or
    /// memory budget stops after saturation begins answers with what it proved, a
    /// [`Classification`] whose [`complete`](Classification::complete) is false, instead
    /// of failing ([`sparkles_owl::classify::Limits::partial`]). A classification that
    /// writes its taxonomy refuses it.
    pub partial: bool,
    /// the expansion strategy of the disjunctive rules, which gives the same answer
    /// either way ([`sparkles_owl::classify::Limits::expansion`])
    pub expansion: Expansion,
    /// refuse the classification when it leaves an axiom out or uses one only in part,
    /// or stopped part way, as a complete reasoner such as HermiT refuses what it does
    /// not support, with [`STRICT_CODE`] and the axioms in the message. The check reads
    /// the final answer, a kept one included, and comes before a taxonomy is written.
    /// It does not change what the dataset keeps.
    pub strict: bool,
    /// skip the bottom-locality modules that decide, when axioms are left out, which
    /// classes keep their complete answer, for a caller that reads only the taxonomy:
    /// every class is then incomplete and the consistency unknown when something is left
    /// out ([`sparkles_owl::classify::Limits::coverage`])
    pub skip_coverage: bool,
}

impl Default for ClassifyRequest {
    fn default() -> Self {
        Self {
            assertions: true,
            threads: 0,
            target: None,
            message: None,
            about: None,
            el_only: false,
            partial: false,
            expansion: Expansion::default(),
            strict: false,
            skip_coverage: false,
        }
    }
}

/// The code of a strict classification's refusal ([`ClassifyRequest::strict`]), whose
/// component is `classifier`.
pub const STRICT_CODE: &str = "classification-incomplete";

/// A strict request's answer to a run that is not complete for the whole ontology: the
/// caller's own deadline or cancellation when it stopped the modules' pass, which is no
/// refusal of the ontology, and otherwise [`strict_refusal`].
pub(super) fn refuse_strict(
    classification: &Classification,
    excluded: &[Excluded],
    opts: &QueryOptions,
) -> Error {
    if classification.stats.coverage_stopped
        && let Err(e) = check(opts)
    {
        return e;
    }
    strict_refusal(classification, excluded)
}

/// The refusal of a strict classification whose answer is not complete for the whole
/// ontology: the axioms left out, which the error's source holds as
/// [`sparkles_owl::classify::Error::Incomplete`], or the run that stopped.
pub fn strict_refusal(classification: &Classification, excluded: &[Excluded]) -> Error {
    let unmapped = classification.stats.unmapped;
    let mut message = if !excluded.is_empty() {
        sparkles_owl::classify::refusal(excluded)
    } else if unmapped > 0 {
        String::from("the classification would not be complete")
    } else {
        format!(
            "the classification would not be complete: the run stopped before it decided {} classes",
            classification.incomplete.len()
        )
    };
    if unmapped > 0 {
        message.push_str(&format!(
            "; {unmapped} triples of the input map to no axiom, such as the domain of a \
             property that is not declared, and may carry anything: declare the property \
             or remove the triples"
        ));
        let first: Vec<String> = classification
            .unmapped
            .triples
            .iter()
            .take(3)
            .map(|t| format!("{t} ."))
            .collect();
        if !first.is_empty() {
            message.push_str(&format!(", such as {}", first.join(" ")));
        }
    }
    incomplete(message, excluded)
}

fn incomplete(message: String, excluded: &[Excluded]) -> Error {
    Error::Component(Box::new(
        crate::error::ComponentError::new("classifier", STRICT_CODE, message)
            .with_source(sparkles_owl::classify::Error::Incomplete(excluded.to_vec())),
    ))
}

/// The opening of the comment the classifier writes on a taxonomy graph's header, by
/// which a later write knows the comment it replaces.
pub(crate) const COMMENT: &str =
    "The OWL 2 EL taxonomy that the Sparkles classifier computed from commit ";

/// A classification.
#[derive(Clone)]
pub struct Classified {
    pub opened: Opened,
    pub classification: Arc<Classification>,
    /// Immutable source, producer policy and content identity of this computation.
    pub(super) publication: Arc<KeptClassification>,
    pub(super) retained: bool,
    // Caller permissions and cancellation only. The snapshot has triple masks,
    // while graph restrictions still need their immutable access rules. Do not
    // hold a dataset owner or query memory-pool grant for projection reads.
    pub(super) read_options: QueryOptions,
    /// the axioms left out, as outside OWL 2 EL, or used only in part
    pub excluded: Arc<ClassifiedExclusions>,
    /// whether the dataset's kept classification of the same state answered
    pub reused: bool,
    /// the edit that wrote the taxonomy to the target graph
    pub written: Option<EditOutcome>,
}

/// A classification's exclusions, sharing the credit for their backing data.
#[derive(Debug)]
pub struct ClassifiedExclusions {
    values: Vec<Excluded>,
    pub(super) memory: Option<Arc<sparkles_budget::MemoryLease>>,
}

impl ClassifiedExclusions {
    pub(super) fn new(values: Vec<Excluded>) -> Self {
        Self {
            values,
            memory: None,
        }
    }
}

impl PartialEq for ClassifiedExclusions {
    fn eq(&self, other: &Self) -> bool {
        self.values == other.values
    }
}

impl Eq for ClassifiedExclusions {}

impl std::ops::Deref for ClassifiedExclusions {
    type Target = Vec<Excluded>;

    fn deref(&self) -> &Self::Target {
        &self.values
    }
}

impl AsRef<Vec<Excluded>> for ClassifiedExclusions {
    fn as_ref(&self) -> &Vec<Excluded> {
        &self.values
    }
}

impl Classified {
    /// Whether every subsumption between named classes that the ontology entails is in
    /// the taxonomy: true when no axiom is left out or used only in part and the run was
    /// not stopped part way ([`ClassifyRequest::partial`]).
    pub fn complete(&self) -> bool {
        self.excluded.is_empty() && self.classification.complete
    }

    /// Whether the dataset keeps this classification as its kept classification, so
    /// that later reads at the same commit answer from it.
    pub fn retained(&self) -> bool {
        self.retained
    }

    /// Caller-owned input and output still live while a worker projects the
    /// taxonomy. Cache-owned storage has its own admission.
    pub(crate) fn request_bytes(&self) -> u64 {
        let mut bytes = self.opened.request_bytes;
        if !self.retained {
            bytes = bytes
                .saturating_add(self.publication.auxiliary_bytes as u64)
                .saturating_add(self.classification.stats.taxonomy_memory as u64);
        }
        bytes
    }
}

/// A completed run still obeys the caller's stop controls during projection.
/// An actual partial result has already acknowledged the compute stop: finish
/// its immutable metadata/answer as the existing partial API requires. This
/// changes only result-local options, never the shared flags, workers or cache.
pub(super) fn result_options(opts: &QueryOptions, complete: bool) -> QueryOptions {
    result_controls(opts, complete)
}

/// Whether a run acknowledged a stop of its caller: a partial answer, or a modules' pass
/// that the deadline, a cancellation or, in a partial run, the memory budget stopped. Its
/// metadata and answer then finish without the stop controls ([`result_options`]).
pub(super) fn acknowledged_stop(c: &Classification) -> bool {
    !c.complete_for_taken || c.stats.coverage_stopped
}

fn result_controls(opts: &QueryOptions, complete: bool) -> QueryOptions {
    QueryOptions {
        graphs: opts.graphs.clone(),
        cancel: if complete { opts.cancel.clone() } else { None },
        cancellation: if complete {
            opts.cancellation.clone()
        } else {
            None
        },
        deadline: if complete { opts.deadline } else { None },
        ..Default::default()
    }
}

/// The streamed assertions of a kept `assertions: true` classification, held beside
/// [`CacheEntry::ontology`] so that a later commit can patch only the edited assertions
/// via `Store::changed_ids_metered` (or diff against a full scan when needed).
pub(super) struct KeptAssertions {
    /// the commit whose assertions are held
    commit: u64,
    /// the generation name of `commit`, so a same-generation log diff knows its ids match
    generation: String,
    /// the resolved graphs (`o.graphs`) read at `commit`
    graphs: Vec<GraphRef>,
    /// the open read's inner filtering tables at `commit` (shares its `MemoryLease` with
    /// `CacheEntry::ontology`)
    inner: Arc<super::Inner>,
    /// the store id of `rdf:type` at `commit`, if interned
    rdf_type: Option<crate::id::Id>,
    /// logical assertion `AxiomKind`s streamed from the store, counted by how many quads
    /// across `graphs` map to each `AxiomKind` (handling multi-graph duplicates and
    /// symmetric `owl:sameAs` / `owl:differentFrom` triples)
    axioms: FxHashMap<AxiomKind, u32>,
    /// allocated hashbrown backing capacity of `axioms` (preserved across deletions that
    /// leave tombstones and reduce `axioms.capacity()`, updated on reserve or shrink)
    table_capacity: usize,
    /// sum of `axiom_copy_bytes(k)` across every key currently in `axioms`
    key_bytes: usize,
    /// the unmapped assertion triples from the store at `commit`
    unmapped: Unmapped,
}

impl KeptAssertions {
    fn owned_bytes(&self) -> usize {
        let graphs_bytes = self
            .graphs
            .capacity()
            .saturating_mul(size_of::<GraphRef>())
            .saturating_add(
                self.graphs
                    .iter()
                    .map(|g| match g {
                        GraphRef::Default => 0,
                        GraphRef::Named(s) => s.capacity(),
                    })
                    .sum::<usize>(),
            );
        let table_bytes =
            sparkles_budget::sizes::table_bytes_for::<(AxiomKind, u32)>(self.table_capacity);
        size_of::<Self>()
            .saturating_add(self.generation.capacity())
            .saturating_add(graphs_bytes)
            .saturating_add(table_bytes)
            .saturating_add(self.key_bytes)
            .saturating_add(unmapped_bytes(&self.unmapped))
    }
}

/// Prepared assertion state for a kept `assertions: true` flight, constructed before
/// `CacheEntry` is mutated so that cancellation, deadline or memory refusal during
/// assertion reading or diffing preserves the previous proven kept entry.
pub(super) enum PreparedAssertions {
    /// Apply `net` quad-count deltas in place to the existing [`KeptAssertions`].
    /// Unmapped assertion triples are unchanged from `e.assertions_state`.
    Patch {
        net: FxHashMap<AxiomKind, i64>,
        new_keys: usize,
        same_terminology: bool,
    },
    /// Replace the existing [`KeptAssertions`] with a freshly scanned one.
    Replace(KeptAssertions),
}

impl PreparedAssertions {
    pub(super) fn unmapped<'a>(&'a self, prev: Option<&'a KeptAssertions>) -> &'a Unmapped {
        match self {
            PreparedAssertions::Patch { .. } => {
                &prev
                    .expect("Patch requires existing KeptAssertions")
                    .unmapped
            }
            PreparedAssertions::Replace(a) => &a.unmapped,
        }
    }

    /// Estimated assertion count after applying this update, for staging pointer vectors.
    fn next_len(&self, prev: Option<&KeptAssertions>) -> usize {
        match self {
            PreparedAssertions::Patch { net, .. } => {
                let base = prev.map_or(0, |a| a.axioms.len());
                let added = net.values().filter(|&&d| d > 0).count();
                base.saturating_add(added)
            }
            PreparedAssertions::Replace(a) => a.axioms.len(),
        }
    }
}

/// The classification the dataset keeps: the saturated contexts and the open ontology
/// they were saturated from, whose axioms the saturation reads in place rather than
/// copying them.
pub struct CacheEntry {
    pub(super) key: InputKey,
    pub(super) assertions: bool,
    pub(super) el_only: bool,
    pub(super) retained_bytes: usize,
    pub(super) mutated: bool,
    ontology: Option<Arc<super::SharedOntology>>,
    /// the streamed assertions of an `assertions: true` slot, kept beside `ontology`
    assertions_state: Option<KeptAssertions>,
    /// the axioms beyond the ontology's that the saturation last read, such as a DL
    /// query's defining axiom, which the next run removes unless it reads them again
    extra: Vec<AxiomKind>,
    pub(super) saturation: Saturation,
    /// the taxonomy of the ontology at `commit`, once a classification computed it,
    /// which a DL query's run over the saturation leaves as it is
    pub(super) result: Option<Arc<KeptClassification>>,
    memory: Option<crate::reasoning::memory::Memory>,
    /// Whether `memory` holds a finalized caller `PoolGrant::report_memory_parent` lease
    /// (which cannot grow after the caller grant drops and must be replaced with
    /// `cache_parent(pool)` on any later resize).
    grant_backed_memory: bool,
}

impl CacheEntry {
    pub(super) fn new(key: InputKey, assertions: bool, el_only: bool) -> Self {
        Self {
            key,
            assertions,
            el_only,
            retained_bytes: 0,
            mutated: false,
            ontology: None,
            assertions_state: None,
            extra: Vec::new(),
            saturation: Saturation::new(),
            result: None,
            memory: None,
            grant_backed_memory: false,
        }
    }
    /// The estimated bytes of the kept streamed assertions, 0 when none are kept.
    pub(super) fn assertions_bytes(&self) -> usize {
        self.assertions_state
            .as_ref()
            .map_or(0, KeptAssertions::owned_bytes)
    }
    /// The estimated bytes of kept extra axioms (such as DL query definitions).
    pub(super) fn extra_bytes(&self) -> usize {
        if self.extra.capacity() == 0 {
            return 0;
        }
        self.extra
            .capacity()
            .saturating_mul(size_of::<AxiomKind>())
            .saturating_add(
                self.extra
                    .iter()
                    .map(|k| {
                        sparkles_owl::classify::axiom_copy_bytes(k)
                            .saturating_sub(size_of::<AxiomKind>())
                    })
                    .sum::<usize>(),
            )
    }
    /// The estimated bytes of the kept taxonomy, 0 when none is kept.
    pub(super) fn taxonomy_memory(&self) -> usize {
        self.result
            .as_ref()
            .map_or(0, |p| p.classification.stats.taxonomy_memory)
    }
    /// Lets both flight finalization and the next classification know it has gone.
    pub(super) fn drop_taxonomy(&mut self) {
        self.result = None;
        self.saturation.drop_cached_taxonomy();
    }

    /// Keep immutable taxonomy credit with the publication and mutable saturation
    /// credit with this cache entry. A cache miss is safe if retention is refused.
    #[cfg(test)]
    fn admit_retention(
        &mut self,
        pool: Option<&Arc<sparkles_core::sparql::pool::QueryPool>>,
    ) -> bool {
        let bytes = self
            .retained_bytes
            .saturating_sub(self.taxonomy_memory())
            .saturating_sub(self.result.as_ref().map_or(0, |p| p.auxiliary_bytes))
            as u64;
        self.admit_retention_bytes(pool, bytes)
    }

    pub(super) fn admit_retention_bytes_result(
        &mut self,
        pool: Option<&Arc<sparkles_core::sparql::pool::QueryPool>>,
        bytes: u64,
    ) -> Result<()> {
        let Some(pool) = pool else { return Ok(()) };
        if self.grant_backed_memory {
            self.memory = None;
            self.grant_backed_memory = false;
        }
        let held = self.memory.get_or_insert_with(|| {
            crate::reasoning::memory::Memory::new(None, Some(super::kept::cache_parent(pool)))
        });
        held.cover(bytes)?;
        held.shrink_to(bytes);
        Ok(())
    }

    /// Charge `bytes` directly from a caller's work-only [`PoolGrant`] via its surviving
    /// report parent so a work-only pool does not double-reserve while the grant holds its
    /// granules.
    pub(super) fn admit_retention_bytes_from_grant(
        &mut self,
        grant: &Arc<sparkles_core::sparql::pool::PoolGrant>,
        bytes: u64,
    ) -> Result<()> {
        let mut held =
            crate::reasoning::memory::Memory::new(None, Some(grant.report_memory_parent()));
        held.grow(bytes)?;
        self.memory = Some(held);
        self.grant_backed_memory = true;
        Ok(())
    }

    fn admit_retention_bytes(
        &mut self,
        pool: Option<&Arc<sparkles_core::sparql::pool::QueryPool>>,
        bytes: u64,
    ) -> bool {
        self.admit_retention_bytes_result(pool, bytes).is_ok()
    }

    pub(super) fn credit(&self) -> u64 {
        self.memory.as_ref().map_or(0, |memory| memory.bytes())
    }

    pub(super) fn reused_credit(&self) -> u64 {
        self.credit()
            .saturating_sub(super::kept::entry_aux_bytes(self) as u64)
    }

    // A work-only cache can take over its own working credit without asking
    // the same pool to fund another copy. Caller grants must remain independent.
    fn shares_work(
        pool: Option<&Arc<sparkles_core::sparql::pool::QueryPool>>,
        opts: &QueryOptions,
    ) -> bool {
        opts.grant.is_none()
            && pool.is_some_and(|pool| {
                pool.domain_stats().retained_capacity == 0
                    && opts
                        .pool
                        .as_ref()
                        .is_some_and(|work| Arc::ptr_eq(work, pool))
            })
    }

    pub(super) fn bind_work(
        &self,
        pool: Option<&Arc<sparkles_core::sparql::pool::QueryPool>>,
        opts: &QueryOptions,
        work: &Working,
    ) {
        if !self.grant_backed_memory
            && Self::shares_work(pool, opts)
            && let Some(parent) = self.memory.as_ref().and_then(|memory| memory.parent())
        {
            let mut work = work.lock();
            if work.bytes() == 0 {
                *work = crate::reasoning::memory::Memory::new(work.limit(), Some(parent));
            }
        }
    }

    pub(super) fn reconcile(
        &mut self,
        pool: Option<&Arc<sparkles_core::sparql::pool::QueryPool>>,
        opts: &QueryOptions,
        work: &Working,
        bytes: u64,
    ) -> bool {
        if self.grant_backed_memory || !Self::shares_work(pool, opts) {
            return self.admit_retention_bytes(pool, bytes);
        }
        let old = self.credit();
        if old >= bytes {
            if let Some(held) = &mut self.memory {
                held.shrink_to(bytes);
            }
            return true;
        }
        let Ok(mut extra) = work.lock().split(bytes - old) else {
            return false;
        };
        if let Some(held) = &mut self.memory {
            held.absorb(&mut extra).is_ok()
        } else {
            self.memory = Some(extra);
            true
        }
    }

    pub(super) fn stage_input(&self, o: &Opened, extra: usize, work: &Working) -> Result<()> {
        stage_axioms(
            work,
            o.ontology.axioms.len()
                + self.ontology.as_ref().map_or(0, |old| old.axioms.len())
                + self.extra.len()
                + extra,
        )
    }

    /// Stage reference vectors and delta scratch for an `assertions: true` kept run.
    pub(super) fn stage_input_assertions(
        &self,
        o: &Opened,
        prepared: &PreparedAssertions,
        extra: usize,
        work: &Working,
    ) -> Result<()> {
        let same_tbox = matches!(
            prepared,
            PreparedAssertions::Patch {
                same_terminology: true,
                ..
            }
        ) && self.extra.is_empty()
            && extra == 0;
        let assertion_ptrs = prepared.next_len(self.assertions_state.as_ref());
        let ptr_bytes = o
            .ontology
            .axioms
            .len()
            .saturating_add(assertion_ptrs)
            .saturating_add(extra)
            .saturating_mul(16);
        let diff_count = if same_tbox {
            match prepared {
                PreparedAssertions::Patch { net, .. } => net.len(),
                PreparedAssertions::Replace(_) => 0,
            }
        } else {
            o.ontology
                .axioms
                .len()
                .saturating_add(self.ontology.as_ref().map_or(0, |old| old.axioms.len()))
                .saturating_add(self.extra.len())
                .saturating_add(extra)
        };
        let replace_assertion_diff = if matches!(prepared, PreparedAssertions::Replace(_)) {
            self.assertions_state
                .as_ref()
                .map_or(0, |a| a.axioms.len())
                .saturating_add(assertion_ptrs)
                .saturating_mul(24)
        } else {
            0
        };
        work.lock().grow(
            128usize
                .saturating_add(ptr_bytes)
                .saturating_add(diff_count.saturating_mul(96))
                .saturating_add(replace_assertion_diff) as u64,
        )
    }

    /// Runs `go` on the kept saturation over the logical axioms of `o` and `extra`, with
    /// the changes since the axioms it last read, so that it saturates again only what
    /// they reach. The saturation holds the new axioms afterwards whether the run ends
    /// or not.
    pub(super) fn run_over<R>(
        &mut self,
        o: &Opened,
        extra: Vec<AxiomKind>,
        go: impl FnOnce(&mut Saturation, &[&AxiomKind], Option<Changes<'_>>) -> Result<R>,
    ) -> Result<R> {
        self.mutated = true;
        let before = self.ontology.take();
        let before_extra = std::mem::take(&mut self.extra);
        let out = {
            let mut axioms = logical_axioms(&o.ontology);
            axioms.dedup();
            if !extra.is_empty() {
                let mut seen_extra: FxHashSet<&AxiomKind> = FxHashSet::default();
                for k in &extra {
                    if logical(k) && seen_extra.insert(k) && !term_contains_kind(&o.ontology, k) {
                        axioms.push(k);
                    }
                }
            }
            let (added, removed): (Vec<&AxiomKind>, Vec<&AxiomKind>) = match &before {
                Some(b) => {
                    let now: FxHashSet<&AxiomKind> = axioms.iter().copied().collect();
                    let mut then: FxHashSet<&AxiomKind> = logical_axioms(b).into_iter().collect();
                    then.extend(before_extra.iter().filter(|k| logical(k)));
                    (
                        now.iter().copied().filter(|k| !then.contains(k)).collect(),
                        then.iter().copied().filter(|k| !now.contains(k)).collect(),
                    )
                }
                None => (Vec::new(), Vec::new()),
            };
            let changes = before.as_ref().map(|_| Changes {
                added: &added,
                removed: &removed,
            });
            let sat = DistinctGuard::new(&mut self.saturation);
            go(sat.sat, &axioms, changes)
        };
        self.ontology = Some(o.ontology.clone());
        self.extra = extra;
        out
    }

    /// Runs `go` on the kept saturation over the distinct logical axioms of `o`, the
    /// prepared streamed assertions, and `extra`, computing exact `Changes` against the
    /// previous kept state without re-hashing unchanged assertions.
    pub(super) fn run_over_assertions<R>(
        &mut self,
        o: &Opened,
        prepared: PreparedAssertions,
        extra: Vec<AxiomKind>,
        opts: &QueryOptions,
        go: impl FnOnce(&mut Saturation, &[&AxiomKind], Option<Changes<'_>>) -> Result<R>,
    ) -> Result<R> {
        self.mutated = true;
        let before_ont = self.ontology.take();
        let before_extra = std::mem::take(&mut self.extra);
        let had_before = before_ont.is_some();

        // Update `self.assertions_state` and retain either the previous map (for Replace
        // diffing) or the exact assertion presence transitions (for Patch diffing).
        let (before_assertions, a_added_owned, a_removed_owned, same_terminology) = match prepared {
            PreparedAssertions::Patch {
                net,
                new_keys,
                same_terminology,
            } => {
                let state = self
                    .assertions_state
                    .as_mut()
                    .expect("Patch requires existing KeptAssertions");
                if new_keys > 0 {
                    // Reserve full target capacity up front so crossing multiple growth
                    // thresholds performs a single resize without intermediate tables.
                    state.axioms.reserve(new_keys);
                    state.table_capacity = state.table_capacity.max(state.axioms.capacity());
                }
                let mut a_added: Vec<AxiomKind> = Vec::new();
                let mut a_removed: Vec<AxiomKind> = Vec::new();
                for (i, (k, delta)) in net.into_iter().enumerate() {
                    if i.is_multiple_of(4096) {
                        check(opts)?;
                    }
                    if delta > 0 {
                        let add = delta as u32;
                        if let Some(c) = state.axioms.get_mut(&k) {
                            *c = c.saturating_add(add);
                        } else {
                            let kb = sparkles_owl::classify::axiom_copy_bytes(&k);
                            state.key_bytes = state.key_bytes.saturating_add(kb);
                            a_added.push(k.clone());
                            #[cfg(test)]
                            let cap_before = state.axioms.capacity();
                            state.axioms.insert(k, add);
                            #[cfg(test)]
                            if state.axioms.capacity() != cap_before {
                                RETAINED_PATCH_LOOP_RESIZES.with(|c| c.set(c.get() + 1));
                            }
                        }
                    } else if delta < 0 {
                        let sub = (-delta) as u32;
                        if let Some(c) = state.axioms.get_mut(&k) {
                            if *c <= sub {
                                let kb = sparkles_owl::classify::axiom_copy_bytes(&k);
                                state.key_bytes = state.key_bytes.saturating_sub(kb);
                                state.axioms.remove(&k);
                                a_removed.push(k);
                            } else {
                                *c -= sub;
                            }
                        }
                    }
                }
                if state.table_capacity > 64
                    && state.axioms.len().saturating_mul(4) < state.table_capacity
                {
                    state.axioms.shrink_to_fit();
                    state.table_capacity = state.axioms.capacity();
                }
                state.commit = o.snapshot.commit;
                state.generation.clear();
                state.generation.push_str(&o.snapshot.generation.name);
                state.graphs = o.graphs.clone();
                state.inner = o.inner.clone();
                state.rdf_type = o.snapshot.lookup_iri(vocab::RDF_TYPE);
                (None, a_added, a_removed, same_terminology)
            }
            PreparedAssertions::Replace(new_state) => {
                let prev = self.assertions_state.replace(new_state);
                (prev, Vec::new(), Vec::new(), false)
            }
        };

        let out = {
            let now_assertions = &self
                .assertions_state
                .as_ref()
                .expect("assertions state installed")
                .axioms;
            // Collect distinct logical terminology axioms (`o.ontology.axioms` is sorted
            // with `kind` first, so adjacent dedup is O(N) with zero hashing).
            let mut axioms = logical_axioms(&o.ontology);
            axioms.dedup();
            // Only terminology axioms whose variant can also come from `map_assertion`
            // (typically annotated assertions) can collide with `now_assertions`.
            let mut term_assertions: FxHashSet<&AxiomKind> = FxHashSet::default();
            for (i, &k) in axioms.iter().enumerate() {
                if i.is_multiple_of(4096) {
                    check(opts)?;
                }
                if is_streamable_assertion(k) {
                    term_assertions.insert(k);
                }
            }
            axioms.reserve(now_assertions.len().saturating_add(extra.len()));
            for (i, k) in now_assertions.keys().enumerate() {
                if i.is_multiple_of(4096) {
                    check(opts)?;
                }
                if term_assertions.is_empty() || !term_assertions.contains(k) {
                    axioms.push(k);
                }
            }
            if !extra.is_empty() {
                let mut seen_extra: FxHashSet<&AxiomKind> = FxHashSet::default();
                for (i, k) in extra.iter().enumerate() {
                    if i.is_multiple_of(4096) {
                        check(opts)?;
                    }
                    if logical(k)
                        && seen_extra.insert(k)
                        && !now_assertions.contains_key(k)
                        && !term_contains_kind(&o.ontology, k)
                    {
                        axioms.push(k);
                    }
                }
            }

            let (added, removed): (Vec<&AxiomKind>, Vec<&AxiomKind>) = if !had_before {
                (Vec::new(), Vec::new())
            } else if same_terminology && before_extra.is_empty() && extra.is_empty() {
                // Fast path: terminology and extra are identical; only `a_added_owned` and
                // `a_removed_owned` can change the logical axiom set.
                let added: Vec<&AxiomKind> = a_added_owned
                    .iter()
                    .filter(|k| term_assertions.is_empty() || !term_assertions.contains(*k))
                    .collect();
                let removed: Vec<&AxiomKind> = a_removed_owned
                    .iter()
                    .filter(|k| term_assertions.is_empty() || !term_assertions.contains(*k))
                    .collect();
                (added, removed)
            } else {
                // General path: diff terminology + extra, combine with assertion delta.
                let b = before_ont.as_ref().expect("had_before");
                let mut now_t: FxHashSet<&AxiomKind> =
                    logical_axioms(&o.ontology).into_iter().collect();
                now_t.extend(extra.iter().filter(|k| logical(k)));
                let mut then_t: FxHashSet<&AxiomKind> = logical_axioms(b).into_iter().collect();
                then_t.extend(before_extra.iter().filter(|k| logical(k)));

                let a_added_set: FxHashSet<&AxiomKind> = a_added_owned.iter().collect();
                let a_removed_set: FxHashSet<&AxiomKind> = a_removed_owned.iter().collect();
                let in_then_a = |k: &AxiomKind| -> bool {
                    match &before_assertions {
                        Some(prev) => prev.axioms.contains_key(k),
                        None => {
                            // Patch mode: `k` was in `prev_a` iff it is in `now_a` and not
                            // in `a_added`, OR it is in `a_removed`.
                            if a_removed_set.contains(k) {
                                true
                            } else if a_added_set.contains(k) {
                                false
                            } else {
                                now_assertions.contains_key(k)
                            }
                        }
                    }
                };

                let mut added_set: FxHashSet<&AxiomKind> = FxHashSet::default();
                let mut removed_set: FxHashSet<&AxiomKind> = FxHashSet::default();

                // Terminology + extra changes
                for (i, &k) in now_t.iter().enumerate() {
                    if i.is_multiple_of(4096) {
                        check(opts)?;
                    }
                    if !then_t.contains(k) && !in_then_a(k) {
                        added_set.insert(k);
                    }
                }
                for (i, &k) in then_t.iter().enumerate() {
                    if i.is_multiple_of(4096) {
                        check(opts)?;
                    }
                    if !now_t.contains(k) && !now_assertions.contains_key(k) {
                        removed_set.insert(k);
                    }
                }

                // Streamed assertion changes
                match &before_assertions {
                    Some(prev) => {
                        for (i, k) in now_assertions.keys().enumerate() {
                            if i.is_multiple_of(4096) {
                                check(opts)?;
                            }
                            if !prev.axioms.contains_key(k) && !then_t.contains(k) {
                                added_set.insert(k);
                            }
                        }
                        for (i, k) in prev.axioms.keys().enumerate() {
                            if i.is_multiple_of(4096) {
                                check(opts)?;
                            }
                            if !now_assertions.contains_key(k) && !now_t.contains(k) {
                                removed_set.insert(k);
                            }
                        }
                    }
                    None => {
                        for k in &a_added_owned {
                            if !then_t.contains(k) {
                                added_set.insert(k);
                            }
                        }
                        for k in &a_removed_owned {
                            if !now_t.contains(k) {
                                removed_set.insert(k);
                            }
                        }
                    }
                }

                (
                    added_set.into_iter().collect(),
                    removed_set.into_iter().collect(),
                )
            };

            let changes = had_before.then_some(Changes {
                added: &added,
                removed: &removed,
            });
            let sat = DistinctGuard::new(&mut self.saturation);
            go(sat.sat, &axioms, changes)
        };
        drop(before_assertions);
        self.ontology = Some(o.ontology.clone());
        self.extra = extra;
        out
    }
}

/// RAII guard marking a [`Saturation`] as receiving distinct logical axioms for one call.
struct DistinctGuard<'a> {
    sat: &'a mut Saturation,
}

impl<'a> DistinctGuard<'a> {
    fn new(sat: &'a mut Saturation) -> Self {
        sat.set_distinct_axioms(true);
        Self { sat }
    }
}

impl Drop for DistinctGuard<'_> {
    fn drop(&mut self) {
        self.sat.set_distinct_axioms(false);
    }
}

/// Whether `k` is a logical axiom kind that `Ontology::map_assertion` can produce.
fn is_streamable_assertion(k: &AxiomKind) -> bool {
    matches!(
        k,
        AxiomKind::ClassAssertion(..)
            | AxiomKind::ObjectPropertyAssertion(..)
            | AxiomKind::DataPropertyAssertion(..)
            | AxiomKind::SameIndividual(..)
            | AxiomKind::DifferentIndividuals(..)
    )
}

/// Whether `o` holds any axiom (annotated or plain) whose logical kind equals `k`.
fn term_contains_kind(o: &sparkles_owl::read::Ontology, k: &AxiomKind) -> bool {
    o.axioms
        .range(Axiom::new(k.clone())..)
        .next()
        .is_some_and(|(a, _)| a.kind == *k)
}

/// Whether two `FxHashSet`s hold the exact same elements, polling `opts` periodically.
fn same_set<T: Eq + std::hash::Hash>(
    a: &FxHashSet<T>,
    b: &FxHashSet<T>,
    opts: &QueryOptions,
) -> Result<bool> {
    if a.len() != b.len() {
        return Ok(false);
    }
    for (i, x) in a.iter().enumerate() {
        if i.is_multiple_of(4096) {
            check(opts)?;
        }
        if !b.contains(x) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The triple positions where a change to one IRI's typing can change what
/// [`map_assertion`](sparkles_owl::read::Ontology::map_assertion) makes of a stored
/// triple.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Retyped {
    /// `?s rdf:type iri`, which maps to a class assertion only while `iri` is a class
    /// (lenient mode maps it for every IRI outside the reserved vocabulary)
    class: bool,
    /// `?s iri ?o`, which maps by the property kinds of `iri`, and in lenient mode by
    /// whether `iri` has any kind at all
    predicate: bool,
    /// `iri ?p ?o`, which lenient mode reads as an annotation when `?p` is untyped and
    /// `iri` is a class, a datatype or a property
    subject: bool,
}

/// The IRIs a typing change retyped, with the positions where each can remap a triple.
type RetypedIris<'a> = Vec<(&'a str, Retyped)>;

/// The most IRIs a typing change may retype before the diff takes the full scan.
const RETYPED_MAX: usize = 1024;

/// The IRIs whose kinds differ between `prev` and `now`, with the positions where the
/// difference can change an assertion's mapping, or `None` when the typings differ in
/// mode or in more than [`RETYPED_MAX`] IRIs.
///
/// The positions follow [`map_assertion`](sparkles_owl::read::Ontology::map_assertion)
/// exactly: a class assertion reads the class's kinds, a property assertion reads the
/// predicate's kinds, and lenient mode's annotation reading reads the subject's kinds.
/// `owl:sameAs` and `owl:differentFrom` read no kinds. The ontology nodes and the
/// reification nodes that lenient mode also reads are compared by the caller.
///
/// The answer's vector and the set that removes repeated IRIs are charged on `work`
/// before they grow. The set is released before the answer, and the answer carries the
/// bytes still charged for the vector, which the caller releases after dropping it.
/// Nothing stays charged when the answer is `None` or an error.
fn typing_delta<'a>(
    prev: &'a sparkles_owl::read::Typing,
    now: &'a sparkles_owl::read::Typing,
    opts: &QueryOptions,
    work: &Working,
) -> Result<Option<(RetypedIris<'a>, usize)>> {
    if prev.mode != now.mode {
        return Ok(None);
    }
    let lenient = now.mode == Mode::Lenient;
    let entity_like = |k: sparkles_owl::read::Kinds| {
        [
            EntityKind::Class,
            EntityKind::Datatype,
            EntityKind::ObjectProperty,
            EntityKind::DataProperty,
            EntityKind::AnnotationProperty,
        ]
        .into_iter()
        .any(|kind| k.has(kind))
    };
    let mut out: RetypedIris<'a> = Vec::new();
    let mut out_charged = 0usize;
    let mut seen: FxHashSet<&'a str> = FxHashSet::default();
    let mut seen_charged = 0usize;
    let found = (|| -> Result<bool> {
        let keys = prev
            .declared
            .keys()
            .chain(now.declared.keys())
            .chain(prev.inferred.keys())
            .chain(now.inferred.keys());
        for (i, iri) in keys.enumerate() {
            if i.is_multiple_of(4096) {
                check(opts)?;
            }
            let (pk, nk) = (prev.kinds(iri), now.kinds(iri));
            if pk == nk || !insert_charged(&mut seen, &mut seen_charged, iri.as_str(), work)? {
                continue;
            }
            let class = pk.has(EntityKind::Class) != nk.has(EntityKind::Class)
                && !(lenient && !vocab::is_reserved(iri));
            let subject = lenient && entity_like(pk) != entity_like(nk);
            push_charged(
                &mut out,
                &mut out_charged,
                (
                    iri.as_str(),
                    Retyped {
                        class,
                        predicate: true,
                        subject,
                    },
                ),
                work,
            )?;
            if out.len() > RETYPED_MAX {
                return Ok(false);
            }
        }
        Ok(true)
    })();
    drop(seen);
    release_work(work, seen_charged as u64);
    if let Ok(true) = found {
        return Ok(Some((out, out_charged)));
    }
    drop(out);
    release_work(work, out_charged as u64);
    found.map(|_| None)
}

/// Whether `e` is a refusal of working memory, which an optional scratch answers by
/// falling back to a path that needs less.
fn memory_refused(e: &Error) -> bool {
    matches!(
        e,
        Error::BudgetExceeded(b) if matches!(b.kind, BudgetKind::Memory | BudgetKind::ServerMemory)
    )
}

/// Pushes `item` onto `v`, charging a new backing on `work` before it is allocated
/// while the old backing is still live, and releasing the old backing's charge once
/// it is freed. `charged` holds the bytes charged for `v`'s backing, which the caller
/// releases after it drops `v`, on success and on error alike.
fn push_charged<T>(v: &mut Vec<T>, charged: &mut usize, item: T, work: &Working) -> Result<()> {
    if v.len() == v.capacity() {
        let elem = size_of::<T>();
        let grow = v.capacity().max(64);
        let next = v.capacity().saturating_add(grow).saturating_mul(elem);
        let grow_res = work.lock().grow(next as u64);
        grow_res?;
        v.reserve_exact(grow);
        // the old backing is freed
        release_work(work, *charged as u64);
        *charged = next;
        let actual = v.capacity().saturating_mul(elem);
        if actual > next {
            let extra_res = work.lock().grow((actual - next) as u64);
            extra_res?;
            *charged = actual;
        }
    }
    v.push(item);
    Ok(())
}

/// Inserts `item` into `set` and answers whether it was new, charging a grown table on
/// `work` before it is allocated while the old table is still live. `charged` holds
/// the bytes charged for the table, which the caller releases after it drops `set`.
fn insert_charged<T: std::hash::Hash + Eq>(
    set: &mut FxHashSet<T>,
    charged: &mut usize,
    item: T,
    work: &Working,
) -> Result<bool> {
    if set.contains(&item) {
        return Ok(false);
    }
    if set.len() == set.capacity() {
        let next_cap = sparkles_budget::sizes::table_grown(set.capacity(), set.len(), 1);
        let next = sparkles_budget::sizes::table_bytes_for::<T>(next_cap);
        let grow_res = work.lock().grow(next as u64);
        grow_res?;
        set.reserve(1);
        // the old table is freed
        release_work(work, *charged as u64);
        *charged = next;
        let actual = sparkles_budget::sizes::table_bytes_for::<T>(set.capacity());
        if actual > next {
            let extra_res = work.lock().grow((actual - next) as u64);
            extra_res?;
            *charged = actual;
        }
    }
    set.insert(item);
    Ok(true)
}

/// Releases `bytes` of `work`'s charge.
fn release_work(work: &Working, bytes: u64) {
    let mut held = work.lock();
    let target = held.bytes().saturating_sub(bytes);
    held.shrink_to(target);
}

/// Adds `delta` to the count of `kind` in an assertion diff's `net`. `map_scratch` is
/// charged on `work` for the mapped axiom: the key's copy and any table growth stay
/// charged and the rest of the scratch is released. On an error the caller resets
/// `work` to the diff's base.
fn net_insert(
    net: &mut FxHashMap<AxiomKind, i64>,
    net_table_bytes: &mut usize,
    kind: AxiomKind,
    delta: i64,
    map_scratch: u64,
    work: &Working,
) -> Result<()> {
    if let Some(entry) = net.get_mut(&kind) {
        *entry = entry.saturating_add(delta);
        drop(kind);
        release_work(work, map_scratch);
        return Ok(());
    }
    let kb = sparkles_owl::classify::axiom_copy_bytes(&kind);
    let resizing = net.len() == net.capacity();
    let next_table = if resizing {
        let next_cap = sparkles_budget::sizes::table_grown(net.capacity(), net.len(), 1);
        sparkles_budget::sizes::table_bytes_for::<(AxiomKind, i64)>(next_cap)
    } else {
        0
    };
    // Keep `map_scratch` credited until `kind` is transferred into `net`, topping up
    // when `kb + next_table` exceeds `map_scratch` so key credit never drops during
    // transfer. Bind the result before matching so the mutex guard drops first.
    let need = (kb as u64).saturating_add(next_table as u64);
    if need > map_scratch {
        let grow_res = work.lock().grow(need - map_scratch);
        grow_res?;
    }
    net.insert(kind, delta);
    if map_scratch > need {
        release_work(work, map_scratch - need);
    }
    if resizing {
        let old_table = *net_table_bytes;
        let actual_table =
            sparkles_budget::sizes::table_bytes_for::<(AxiomKind, i64)>(net.capacity());
        *net_table_bytes = actual_table;
        if actual_table > next_table {
            let extra_res = work.lock().grow((actual_table - next_table) as u64);
            extra_res?;
            release_work(work, old_table as u64);
        } else {
            release_work(
                work,
                old_table.saturating_add(next_table - actual_table) as u64,
            );
        }
    }
    Ok(())
}

/// What [`remap_retyped`] reads.
struct RemapInput<'a> {
    /// the ontology the kept assertions were mapped against
    prev: &'a sparkles_owl::read::Ontology,
    o: &'a Opened,
    retyped: &'a [(&'a str, Retyped)],
    /// the log diff from the kept commit to `o`'s
    id_changes: &'a [crate::store::IdChange],
    /// the most quads the remap may read before it gives up
    max_quads: u64,
    opts: &'a QueryOptions,
    work: &'a Working,
}

/// Maps again, under the kept typing and under `o`'s, every assertion triple held at
/// both commits that a retyped IRI can map differently, and adds the difference to
/// `net`. The answer is `false` when the diff must take the full scan instead: more
/// rows to read than `max_quads`, counting the rows of graphs outside the request, a
/// buffer of quads that working memory refuses, a quad that does not decode, or a
/// triple whose mapping moves into or out of the unmapped triples, whose order a patch
/// cannot keep.
///
/// The triples the log added are skipped, since the diff mapped them against `o`
/// alone, and those it removed are no longer stored. Every IRI probe, quad, decoded
/// triple and mapping is charged on `work` before it is allocated, and the scratch is
/// released before the answer. Only the keys and table growth of `net` stay charged.
/// The scans poll `opts` before each index block, at each row of the delta merge,
/// including rows that deletions hide, and every 4096 rows read. The remap polls once
/// more after them, so a cancelled request never answers with a patch.
fn remap_retyped(
    input: RemapInput<'_>,
    net: &mut FxHashMap<AxiomKind, i64>,
    net_table_bytes: &mut usize,
) -> Result<bool> {
    let RemapInput {
        prev,
        o,
        retyped,
        id_changes,
        max_quads,
        opts,
        work,
    } = input;
    let quad_bytes = size_of::<[crate::id::Id; 4]>();
    let added_len = id_changes.iter().filter(|(_, added)| *added).count();
    let fixed = added_len.saturating_mul(quad_bytes);
    work.lock().grow(fixed as u64)?;
    // the bytes charged for the buffer of quads, which grows as the scans find them
    let mut quads_charged = 0usize;
    let out = (|| -> Result<bool> {
        let mut added: Vec<[crate::id::Id; 4]> = Vec::with_capacity(added_len);
        added.extend(id_changes.iter().filter(|(_, a)| *a).map(|(quad, _)| *quad));
        added.sort_unstable();
        let in_graphs = |g: crate::id::Id| o.inner.graph_ids.contains(&Some(g));
        let rdf_type = lookup_iri_admitted(&o.snapshot, vocab::RDF_TYPE, opts, work)?;
        let mut quads: Vec<[crate::id::Id; 4]> = Vec::new();
        let mut read = 0u64;
        for &(iri, r) in retyped {
            #[cfg(test)]
            if RETYPED_REMAP_CANCEL.with(|c| c.replace(false)) {
                return Err(Error::Cancelled);
            }
            check(opts)?;
            let Some(id) = lookup_iri_admitted(&o.snapshot, iri, opts, work)? else {
                continue;
            };
            let mut prefixes: [Option<(crate::index::Perm, [u64; 2], usize)>; 3] = [None; 3];
            if r.class
                && let Some(t) = rdf_type
            {
                prefixes[0] = Some((crate::index::Perm::Pos, [t.0, id.0], 2));
            }
            if r.predicate {
                prefixes[1] = Some((crate::index::Perm::Pso, [id.0, 0], 1));
            }
            if r.subject {
                prefixes[2] = Some((crate::index::Perm::Spo, [id.0, 0], 1));
            }
            for (perm, prefix, len) in prefixes.into_iter().flatten() {
                // why the scan stopped early, when it did
                let mut over = false;
                let mut refused = false;
                let mut each = |q: [crate::id::Id; 4]| -> Result<bool> {
                    // every row counts, those of other graphs too, so a retyped IRI
                    // used widely outside the request stops the remap as early
                    read += 1;
                    if read > max_quads {
                        over = true;
                        return Ok(false);
                    }
                    if read.is_multiple_of(4096) {
                        check(opts)?;
                    }
                    if !in_graphs(q[3]) {
                        return Ok(true);
                    }
                    match push_charged(&mut quads, &mut quads_charged, q, work) {
                        Ok(()) => Ok(true),
                        // the buffer is optional: the full scan streams instead
                        Err(e) if memory_refused(&e) => {
                            refused = true;
                            Ok(false)
                        }
                        Err(e) => Err(e),
                    }
                };
                o.snapshot.scan_checked(
                    perm,
                    &prefix[..len],
                    || check(opts),
                    |c| {
                        match c {
                            crate::store::Chunk::Block(b, s, e) => {
                                for i in s..e {
                                    if !each(perm.to_quad(&b.key(i)))? {
                                        return Ok(false);
                                    }
                                }
                            }
                            crate::store::Chunk::Row(k) => return each(perm.to_quad(&k)),
                        }
                        Ok(true)
                    },
                )?;
                if over || refused {
                    return Ok(false);
                }
            }
        }
        // a triple can sit at two positions, or name two retyped IRIs
        quads.sort_unstable();
        quads.dedup();
        for (i, quad) in quads.iter().enumerate() {
            if i.is_multiple_of(1024) {
                check(opts)?;
            }
            if added.binary_search(quad).is_ok()
                || o.inner.terminological.contains(&quad[1])
                || o.inner.mains.contains(quad)
            {
                continue;
            }
            let triple_before = work.lock().bytes();
            let triple = {
                let mut held = work.lock();
                super::triple_of_admitted(&o.snapshot, quad, opts, &mut held)?
            };
            let Some(t) = triple else {
                work.lock().shrink_to(triple_before);
                return Ok(false);
            };
            // the filter of the assertion stream, which reads these quads the same way
            // at both commits, since the caller found their filtering tables equal
            let skip_type = Some(quad[1]) == rdf_type
                && match &t.object {
                    Term::BlankNode(_) => o.inner.class_nodes.contains(&quad[2]),
                    _ => sparkles_owl::read::is_terminological(&t, &|_| false),
                };
            if skip_type {
                drop(t);
                work.lock().shrink_to(triple_before);
                continue;
            }
            let triple_charge = work.lock().bytes().saturating_sub(triple_before);
            let map_scratch = 512 + sparkles_owl::read::triple_payload(&t) as u64 * 2;
            let scratch_res = work.lock().grow(map_scratch.saturating_mul(2));
            scratch_res?;
            let before = classified(prev.map_assertion(&t), &t);
            let after = classified(o.ontology.map_assertion(&t), &t);
            drop(t);
            release_work(work, triple_charge);
            match (before, after) {
                (None, None) => release_work(work, map_scratch.saturating_mul(2)),
                (None, Some(_)) | (Some(_), None) => {
                    release_work(work, map_scratch.saturating_mul(2));
                    return Ok(false);
                }
                (Some(a), Some(b)) if a.kind == b.kind => {
                    release_work(work, map_scratch.saturating_mul(2));
                }
                (Some(a), Some(b)) => {
                    for (ax, delta) in [(a, -1i64), (b, 1i64)] {
                        if logical(&ax.kind) {
                            net_insert(net, net_table_bytes, ax.kind, delta, map_scratch, work)?;
                        } else {
                            release_work(work, map_scratch);
                        }
                    }
                }
            }
        }
        // a cancellation that arrived after the last row, or during scans that
        // found nothing, stops the patch before the caller applies it
        check(opts)?;
        Ok(true)
    })();
    release_work(work, fixed.saturating_add(quads_charged) as u64);
    out
}

/// The id of `iri` in `snap`, with the probe key charged on `work` while it is live
/// and `opts` polled through the lookup.
fn lookup_iri_admitted(
    snap: &Snapshot,
    iri: &str,
    opts: &QueryOptions,
    work: &Working,
) -> Result<Option<crate::id::Id>> {
    let mut probe = 0u64;
    let found = {
        let mut admit = |bytes: usize| -> Result<()> {
            let grow_res = work.lock().grow(bytes as u64);
            grow_res?;
            probe = probe.saturating_add(bytes as u64);
            Ok(())
        };
        let mut poll = || check(opts);
        snap.lookup_iri_controlled(iri, &mut admit, &mut poll)
    };
    release_work(work, probe);
    found
}

/// The memory account that the parts of one ontology operation share.
pub(super) type Working = Arc<parking_lot::Mutex<crate::reasoning::memory::Memory>>;

pub(super) fn working(opts: &QueryOptions, opened: &Opened) -> Working {
    Arc::new(parking_lot::Mutex::new(
        crate::reasoning::memory::Memory::query_after(opts, opened.request_bytes),
    ))
}

pub(super) fn stage_axioms(memory: &Working, count: usize) -> Result<()> {
    // Includes the reference vectors, the old and new sets and their delta lists.
    memory.lock().grow((128 + count.saturating_mul(96)) as u64)
}

pub(super) fn stage_assertion(memory: &Working, axiom: &Axiom) -> Result<()> {
    memory
        .lock()
        .grow((2 * sparkles_owl::classify::axiom_copy_bytes(&axiom.kind)) as u64)
}

/// The logical axioms of an ontology, in its order.
pub(crate) fn logical_axioms(o: &sparkles_owl::read::Ontology) -> Vec<&AxiomKind> {
    o.axioms
        .keys()
        .map(|a| &a.kind)
        .filter(|k| logical(k))
        .collect()
}

/// The logical content of an open ontology's terminology, without annotations.
fn kinds_of(o: &Opened) -> FxHashSet<&AxiomKind> {
    logical_axioms(&o.ontology).into_iter().collect()
}

/// Whether an axiom is one a taxonomy writes: a subsumption or an equivalence between
/// named classes, without annotations.
fn taxonomy_axiom(a: &Axiom) -> bool {
    a.annotations.is_empty()
        && match &a.kind {
            AxiomKind::SubClassOf(ClassExpression::Class(_), ClassExpression::Class(_)) => true,
            AxiomKind::EquivalentClasses(cs) => {
                cs.iter().all(|c| matches!(c, ClassExpression::Class(_)))
            }
            _ => false,
        }
}

impl Ontologies {
    /// Classify the ontology `req` names (spec F24): its inferred class hierarchy and
    /// unsatisfiable classes. `c.target` also writes the taxonomy to that graph in one
    /// commit, replacing the taxonomy it held. The run takes its threads from the
    /// algorithm pool, its memory budget from `opts.max_memory_bytes` and the memory
    /// pool's grant, and stops at the deadline or a cancellation.
    pub fn classify(
        &self,
        req: &OntologyRequest,
        c: &ClassifyRequest,
        opts: &QueryOptions,
    ) -> Result<Classified> {
        req.validate()?;
        if req.inferences {
            return Err(Error::invalid(
                "a classification reads the asserted axioms: leave out 'inferences'",
            ));
        }
        if c.target.is_some() && c.partial {
            return Err(Error::invalid(
                "a classification that writes its taxonomy needs a complete answer: leave out 'partial' or 'target'",
            ));
        }
        if c.target.is_some() && req.at.is_some() {
            return Err(Error::invalid(
                "a classification that writes reads the head: leave out 'at'",
            ));
        }
        if c.target.is_some() {
            self.check_unpinned("a classification that writes")?;
        }
        let (snap, opts) = self.state(req, opts)?;
        if !opts.no_cache && opts.graphs.is_none() && snap.cacheable && !c.skip_coverage {
            let expected = InputKey::of(self, req, &snap);
            self.ensure_kept_loaded(
                &snap,
                super::kept::SlotKey::new(c.assertions, c.el_only),
                &expected,
                &opts,
            )?;
        }
        let idle_kept_possible = !opts.no_cache
            && opts.graphs.is_none()
            && snap.cacheable
            && !c.skip_coverage
            && c.target.is_none()
            && (self.ds.pool().is_some() || (opts.pool.is_none() && opts.grant.is_none()))
            && self.idle_kept_publication_exists(req, &snap, c.assertions, c.el_only);
        let o = if idle_kept_possible {
            self.open_at_allow_warm_after_stop(&snap, req, &opts)?
        } else {
            self.open_at(&snap, req, &opts)?
        };
        // a run that skips the modules' pass answers differently, so it is not kept
        let shared =
            self.can_keep(&o, &opts) && opts.graphs.is_none() && snap.cacheable && !c.skip_coverage;
        // a pinned read of an older commit reuses that commit's kept result, and on a
        // miss classifies without replacing the head's
        let keep = shared && self.may_replace_kept(&snap);
        // a pinned run that the head passed while it waited for the flight takes the
        // older commit's path too
        let kept = if keep {
            self.classify_kept(&o, req, c, &opts)?
        } else {
            None
        };
        let held = if shared && kept.is_none() {
            self.kept_publication_at(req, &o, c.assertions, c.el_only)
        } else {
            None
        };
        let (publication, reused) = if let Some(k) = kept {
            k
        } else if let Some(p) = held {
            (p, true)
        } else {
            check(&opts)?;
            let work = working(&opts, &o);
            let mut assertions: Vec<Axiom> = Vec::new();
            // the assertion triples that map to no axiom
            let mut unread = Unmapped::default();
            if c.assertions {
                o.assertions_with_memory(&opts, Some(&work), |ax, t, _| {
                    match classified(ax, t) {
                        // only the logical axioms are classified, so an annotation is
                        // neither kept nor charged
                        Some(ax) if !logical(&ax.kind) => {}
                        Some(ax) => {
                            stage_assertion(&work, &ax)?;
                            assertions.push(ax);
                        }
                        None => {
                            if unread.triples.len() < sparkles_owl::classify::UNMAPPED_LISTED {
                                let subject = match &t.subject {
                                    oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
                                    oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
                                };
                                work.lock().grow(
                                    (256 + subject
                                        + t.predicate.as_str().len()
                                        + crate::explain::term_bytes(&t.object))
                                        as u64,
                                )?;
                            }
                            unread.push(t);
                        }
                    }
                    Ok(true)
                })?;
            }
            stage_axioms(&work, o.ontology.axioms.len() + assertions.len())?;
            let mut axioms = logical_axioms(&o.ontology);
            axioms.extend(assertions.iter().map(|a| &a.kind).filter(|k| logical(k)));
            let (out, excluded) = {
                let seen = RefCell::new(None);
                let refused = RefCell::new(None);
                let rules = o.ontology.rule_triples(&opts)?;
                stage_unmapped(&o, rules, &unread, &work)?;
                let mut dropped = dropped_assertions(&o, &opts, &seen, &work, &refused);
                let dropped = (!c.assertions).then_some(&mut dropped as &mut Dropped<'_>);
                let unmapped = || {
                    let listed = rules.sample.iter().map(|i| &o.ontology.triples[*i]);
                    classified_unmapped(&o.ontology, rules.count, listed, &unread, &seen)
                };
                let answer = classify_once_working(&axioms, c, &opts, dropped, &unmapped, &work);
                if let Some(error) = refused.borrow_mut().take() {
                    return Err(error);
                }
                answer?
            };
            drop(axioms);
            drop(assertions);
            drop(unread);
            work.lock().shrink_to(
                (out.stats.taxonomy_memory
                    + out.incomplete_bytes()
                    + sparkles_owl::classify::excluded_copy_bytes(&excluded)
                    + unmapped_bytes(&out.unmapped)) as u64,
            );
            (
                KeptClassification::capture(
                    self,
                    req,
                    c,
                    &o,
                    (out, excluded),
                    // a one-off run keeps no saturation to read the entailments from
                    super::kept::entailments::KeptEntailments::unavailable(c.assertions),
                    &opts,
                    &work,
                )?
                .seal(),
                false,
            )
        };
        if c.strict && !publication.classification.complete {
            return Err(refuse_strict(
                &publication.classification,
                &publication.excluded,
                &opts,
            ));
        }
        if let Some(about) = &c.about
            && publication
                .classification
                .taxonomy
                .node_of(&sparkles_owl::Class::new(about.as_str()))
                .is_none()
        {
            return Err(Error::NotFound(format!(
                "the taxonomy has no class <{about}>"
            )));
        }
        let retained = shared
            && self
                .ds
                .state()
                .classify_cache
                .lock()
                .slot(c.assertions, c.el_only)
                .publication
                .as_ref()
                .is_some_and(|p| p.id == publication.id);
        let classified_complete = !acknowledged_stop(&publication.classification);
        let mut classified = Classified {
            opened: o,
            classification: publication.classification.clone(),
            excluded: publication.excluded.clone(),
            publication,
            retained,
            read_options: result_options(&opts, classified_complete),
            reused,
            written: None,
        };
        if let Some(target) = &c.target {
            classified.written = Some(self.write_taxonomy(
                req,
                &classified.opened,
                classified.classification.taxonomy.axioms(),
                target,
                c,
                &opts,
            )?);
        }
        Ok(classified)
    }

    /// Whether a run at `snap` may replace the dataset's kept classification state. Any
    /// read of a commit or generation older than the live head (whether via a pinned
    /// handle, an explicit `At::Commit` selector, or a delayed request whose captured
    /// head was superseded before taking the flight) never replaces the head's kept slot.
    pub(super) fn may_replace_kept(&self, snap: &Snapshot) -> bool {
        let head = self.ds.store().snapshot();
        snap.commit == head.commit && snap.generation.name == head.generation.name
    }

    /// Whether an idle kept publication already matches `req`, `snap`, `assertions`, and
    /// `el_only` without waiting on an active flight. Used only to scope the legacy
    /// warm-cache reuse exception to the idle kept-classification path.
    fn idle_kept_publication_exists(
        &self,
        req: &OntologyRequest,
        snap: &Snapshot,
        assertions: bool,
        el_only: bool,
    ) -> bool {
        let key = InputKey::of(self, req, snap);
        let state = self.ds.state();
        let Some(_idle) = state.classify_flight.try_lock() else {
            return false;
        };
        state
            .classify_cache
            .lock()
            .slot(assertions, el_only)
            .publication
            .as_ref()
            .is_some_and(|p| {
                p.source.input == key
                    && p.source.commit == snap.commit
                    && p.source.assertions == assertions
                    && p.source.el_only == el_only
                    && p.matches_snapshot(snap)
            })
    }

    /// The kept publication of exactly the opened inputs and commit, if the slot holds
    /// one, read without taking the flight.
    pub(super) fn kept_publication_at(
        &self,
        req: &OntologyRequest,
        o: &Opened,
        assertions: bool,
        el_only: bool,
    ) -> Option<Arc<KeptClassification>> {
        let key = InputKey::of(self, req, &o.snapshot);
        let mut cache = self.ds.state().classify_cache.lock();
        let p = cache.slot(assertions, el_only).publication.clone()?;
        if p.source.input == key
            && p.source.commit == o.snapshot.commit
            && p.source.assertions == assertions
            && p.source.el_only == el_only
            && p.matches_snapshot(&o.snapshot)
        {
            cache.touch(assertions, el_only);
            Some(p)
        } else {
            None
        }
    }

    /// Prepare the streamed assertions for an `assertions: true` kept flight before
    /// `e` is mutated, trying an incremental commit-log diff first and falling back
    /// cleanly to a full assertion scan whenever the log or mapping context cannot be
    /// reused.
    pub(super) fn prepare_assertions(
        &self,
        e: &CacheEntry,
        o: &Opened,
        opts: &QueryOptions,
        work: &Working,
    ) -> Result<PreparedAssertions> {
        if let Some(patch) = self.try_diff_assertions(e, o, opts, work)? {
            #[cfg(test)]
            ASSERTION_DIFF_HITS.with(|c| c.set(c.get() + 1));
            return Ok(patch);
        }
        #[cfg(test)]
        ASSERTION_SCAN_HITS.with(|c| c.set(c.get() + 1));
        self.scan_assertions(o, opts, work)
            .map(PreparedAssertions::Replace)
    }

    /// Try to compute the exact assertion delta from `e`'s previous commit to `o`'s
    /// snapshot via `Store::changed_ids_metered`. Returns `Ok(None)` when a full scan
    /// is needed; propagates cancellation, deadline and memory-budget errors.
    fn try_diff_assertions(
        &self,
        e: &CacheEntry,
        o: &Opened,
        opts: &QueryOptions,
        work: &Working,
    ) -> Result<Option<PreparedAssertions>> {
        let (Some(prev_ont), Some(prev)) = (&e.ontology, &e.assertions_state) else {
            return Ok(None);
        };
        if prev_ont.mode != o.ontology.mode
            || prev.graphs != o.graphs
            || prev.inner.graph_ids != o.inner.graph_ids
            || prev.generation != o.snapshot.generation.name
            || prev.commit > o.snapshot.commit
        {
            return Ok(None);
        }
        let now_rdf_type = o.snapshot.lookup_iri(vocab::RDF_TYPE);
        if prev.rdf_type != now_rdf_type {
            return Ok(None);
        }
        let same_terminology = if Arc::ptr_eq(&prev.inner, &o.inner) {
            true
        } else {
            if !same_set(&prev.inner.terminological, &o.inner.terminological, opts)?
                || !same_set(&prev.inner.mains, &o.inner.mains, opts)?
                || !same_set(&prev.inner.class_nodes, &o.inner.class_nodes, opts)?
            {
                return Ok(None);
            }
            prev.inner.quads.len() == o.inner.quads.len() && {
                let mut eq = true;
                for (i, (a, b)) in prev.inner.quads.iter().zip(&o.inner.quads).enumerate() {
                    if i.is_multiple_of(4096) {
                        check(opts)?;
                    }
                    if a != b {
                        eq = false;
                        break;
                    }
                }
                eq
            }
        };
        if !same_terminology
            && (!same_set(&prev_ont.ontology_nodes, &o.ontology.ontology_nodes, opts)?
                || !same_set(
                    &prev_ont.reification_nodes,
                    &o.ontology.reification_nodes,
                    opts,
                )?)
        {
            return Ok(None);
        }
        // The IRIs whose typing a declaration edit changed, with the triple positions
        // where the change can alter what an unchanged assertion triple maps to. A
        // change that is too wide or crosses read modes takes the full scan.
        let diff_base = work.lock().bytes();
        let reset_work = || {
            work.lock().shrink_to(diff_base);
        };
        // The vector of retyped IRIs is optional scratch like the remap's own, so a
        // refusal to charge it takes the full scan.
        let (retyped, retyped_bytes) = if same_terminology {
            (Vec::new(), 0)
        } else {
            match typing_delta(&prev_ont.typing, &o.ontology.typing, opts, work) {
                Ok(Some(delta)) => delta,
                Ok(None) => return Ok(None),
                Err(e) if memory_refused(&e) => return Ok(None),
                Err(e) => return Err(e),
            }
        };
        #[cfg(test)]
        if !retyped.is_empty() && RETYPED_REMAP_OFF.with(|c| c.get()) {
            drop(retyped);
            reset_work();
            return Ok(None);
        }
        if prev.commit == o.snapshot.commit {
            // one commit holds one typing, so a typing change here is not an edit the
            // log can describe
            if !retyped.is_empty() {
                drop(retyped);
                reset_work();
                return Ok(None);
            }
            return Ok(Some(PreparedAssertions::Patch {
                net: FxHashMap::default(),
                new_keys: 0,
                same_terminology,
            }));
        }
        let graph_ids: Vec<crate::id::Id> = o.inner.graph_ids.iter().flatten().copied().collect();
        let max_quads = (prev.axioms.len().saturating_add(4096) as u64).min(super::DIFF_MAX_QUADS);
        let diff_opts = crate::store::DiffOptions {
            max_quads,
            cancel: opts.cancel.clone(),
            cancellation: opts.cancellation.clone(),
            deadline: opts.deadline,
            graphs: None,
            ..Default::default()
        };
        let admit_diff = |bytes: u64| -> Result<()> { work.lock().grow(bytes) };
        let release_diff = |bytes: u64| {
            let mut held = work.lock();
            let target = held.bytes().saturating_sub(bytes);
            held.shrink_to(target);
        };
        let id_changes = match self.ds.store().changed_ids_metered(
            prev.commit,
            &o.snapshot,
            &graph_ids,
            &diff_opts,
            Some(&admit_diff),
            &release_diff,
        ) {
            Ok(Some(changes)) => changes,
            Ok(None) => {
                reset_work();
                return Ok(None);
            }
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows => {
                reset_work();
                return Ok(None);
            }
            Err(e) => {
                reset_work();
                return Err(e);
            }
        };
        let vec_bytes = (id_changes
            .capacity()
            .saturating_mul(size_of::<crate::store::IdChange>())) as u64;
        let mut net: FxHashMap<AxiomKind, i64> = FxHashMap::default();
        let mut net_table_bytes = 0usize;
        let mut fallback = false;
        for (i, (quad, added)) in id_changes.iter().enumerate() {
            if i.is_multiple_of(1024)
                && let Err(e) = check(opts)
            {
                drop((net, id_changes));
                reset_work();
                return Err(e);
            }
            // Check whether `quad` is an assertion triple under the shared filtering tables.
            if o.inner.terminological.contains(&quad[1]) || o.inner.mains.contains(quad) {
                continue;
            }
            let triple_before = work.lock().bytes();
            let triple = {
                let mut held = work.lock();
                match super::triple_of_admitted(&o.snapshot, quad, opts, &mut held) {
                    Ok(t) => t,
                    Err(e) => {
                        drop(held);
                        drop((net, id_changes));
                        reset_work();
                        return Err(e);
                    }
                }
            };
            let Some(t) = triple else {
                work.lock().shrink_to(triple_before);
                fallback = true;
                break;
            };
            let skip_type = Some(quad[1]) == now_rdf_type
                && match &t.object {
                    Term::BlankNode(_) => o.inner.class_nodes.contains(&quad[2]),
                    _ => sparkles_owl::read::is_terminological(&t, &|_| false),
                };
            if skip_type {
                drop(t);
                work.lock().shrink_to(triple_before);
                continue;
            }
            let triple_charge = work.lock().bytes().saturating_sub(triple_before);
            // Admit mapping scratch alongside the still-live decoded triple before
            // `map_assertion` clones terms or literals into an owned axiom.
            let map_scratch = 512 + sparkles_owl::read::triple_payload(&t) as u64 * 2;
            let scratch_res = work.lock().grow(map_scratch);
            if let Err(e) = scratch_res {
                drop((t, net, id_changes));
                reset_work();
                return Err(e);
            }
            // Map added triples against `o.ontology` and removed triples against `prev_ont`,
            // keeping SWRL rule triples unmapped (item 1302).
            let mapped = classified(
                if *added {
                    o.ontology.map_assertion(&t)
                } else {
                    prev_ont.map_assertion(&t)
                },
                &t,
            );
            // Drop `t` and release only the decoder credit; `map_scratch` keeps the
            // mapped axiom charged through lookup and transfer into `net`.
            drop(t);
            release_diff(triple_charge);
            match mapped {
                Some(ax) if logical(&ax.kind) => {
                    let delta = if *added { 1i64 } else { -1i64 };
                    if let Err(e) = net_insert(
                        &mut net,
                        &mut net_table_bytes,
                        ax.kind,
                        delta,
                        map_scratch,
                        work,
                    ) {
                        drop((net, id_changes));
                        reset_work();
                        return Err(e);
                    }
                }
                Some(ax) => {
                    // Non-logical assertion (e.g. AnnotationAssertion): ignored by classifier.
                    drop(ax);
                    release_diff(map_scratch);
                }
                None => {
                    // Any edit touching an unmapped assertion triple falls back to a full scan
                    // so `Unmapped` (count, order and truncation) matches a fresh run verbatim.
                    release_diff(map_scratch);
                    fallback = true;
                    break;
                }
            }
        }
        // A declaration edit also changes what some unchanged triples map to. Map those
        // again under both typings and patch their difference into `net`.
        if !fallback && !retyped.is_empty() {
            let remapped = remap_retyped(
                RemapInput {
                    prev: prev_ont,
                    o,
                    retyped: &retyped,
                    id_changes: &id_changes,
                    max_quads,
                    opts,
                    work,
                },
                &mut net,
                &mut net_table_bytes,
            );
            match remapped {
                Ok(true) => {
                    #[cfg(test)]
                    RETYPED_REMAPS.with(|c| c.set(c.get() + 1));
                    #[cfg(test)]
                    if RETYPED_REMAP_CANCEL_AFTER.with(|c| c.replace(false))
                        && let Some(c) = &opts.cancel
                    {
                        c.store(true, Ordering::Relaxed);
                    }
                }
                Ok(false) => fallback = true,
                Err(e) => {
                    drop((net, id_changes, retyped));
                    reset_work();
                    return Err(e);
                }
            }
        }
        drop(retyped);
        drop(id_changes);
        release_diff(vec_bytes.saturating_add(retyped_bytes as u64));
        if fallback {
            drop(net);
            reset_work();
            return Ok(None);
        }
        net.retain(|_, d| *d != 0);
        // Validate every count transition and pre-admit worst-case growth (including full
        // overlapping table backings during resize or shrink_to_fit) of `prev.axioms`
        // before returning, so applying the patch in `run_over_assertions` cannot underflow,
        // overflow, or exceed the memory budget.
        let mut new_keys = 0usize;
        let mut removed_keys = 0usize;
        let mut new_key_bytes = 0usize;
        for (i, (k, &delta)) in net.iter().enumerate() {
            if i.is_multiple_of(4096)
                && let Err(e) = check(opts)
            {
                drop(net);
                reset_work();
                return Err(e);
            }
            if delta > 0 {
                let Ok(add) = u32::try_from(delta) else {
                    drop(net);
                    reset_work();
                    return Ok(None);
                };
                if let Some(&existing) = prev.axioms.get(k) {
                    if existing.checked_add(add).is_none() {
                        drop(net);
                        reset_work();
                        return Ok(None);
                    }
                } else {
                    new_keys = new_keys.saturating_add(1);
                    new_key_bytes =
                        new_key_bytes.saturating_add(sparkles_owl::classify::axiom_copy_bytes(k));
                }
            } else {
                let Ok(sub) = u32::try_from(-delta) else {
                    drop(net);
                    reset_work();
                    return Ok(None);
                };
                match prev.axioms.get(k) {
                    Some(&existing) if existing >= sub => {
                        if existing == sub {
                            removed_keys = removed_keys.saturating_add(1);
                        }
                    }
                    _ => {
                        drop(net);
                        reset_work();
                        return Ok(None);
                    }
                }
            }
        }
        let old_cap = prev.table_capacity;
        let old_bytes = sparkles_budget::sizes::table_bytes_for::<(AxiomKind, u32)>(old_cap);
        let mut transient_table = 0usize;
        let mut cap_after = old_cap;
        let mut cap_after_bytes = old_bytes;
        if new_keys > 0 {
            let target_len = prev.axioms.len().saturating_add(new_keys);
            // Hashbrown clears tombstones in place when `target_len <= old_cap / 2`.
            // Otherwise a reserve that exceeds reported `axioms.capacity()` allocates a
            // new table sized from the actual allocated `old_cap` (which may be larger
            // than reported `axioms.capacity()` after deletions left tombstones).
            if target_len > prev.axioms.capacity() && target_len > old_cap / 2 {
                let grown_cap = sparkles_budget::sizes::table_capacity(
                    target_len.max(old_cap.saturating_add(1)),
                );
                let grown_bytes =
                    sparkles_budget::sizes::table_bytes_for::<(AxiomKind, u32)>(grown_cap);
                // The cache lease covers `old_bytes`; admit `grown_bytes` on `work` while
                // both backings coexist during the upfront `reserve(new_keys)`.
                transient_table = grown_bytes;
                cap_after = grown_cap;
                cap_after_bytes = grown_bytes;
            }
        }
        let final_len = prev
            .axioms
            .len()
            .saturating_add(new_keys)
            .saturating_sub(removed_keys);
        if cap_after > 64 && final_len.saturating_mul(4) < cap_after {
            let shrunk_cap = sparkles_budget::sizes::table_capacity(final_len);
            let shrink_table =
                sparkles_budget::sizes::table_bytes_for::<(AxiomKind, u32)>(shrunk_cap);
            // During `shrink_to_fit`, `cap_after_bytes` and `shrink_table` coexist while
            // the cache lease only covers `old_bytes`.
            let shrink_above_old = cap_after_bytes
                .saturating_add(shrink_table)
                .saturating_sub(old_bytes);
            transient_table = transient_table.max(shrink_above_old);
        }
        let growth = new_key_bytes.saturating_add(transient_table);
        if growth > 0 {
            // Bind the result before matching so the mutex guard drops before `reset_work`.
            let grow_res = work.lock().grow(growth as u64);
            if let Err(e) = grow_res {
                drop(net);
                reset_work();
                return Err(e);
            }
        }
        Ok(Some(PreparedAssertions::Patch {
            net,
            new_keys,
            same_terminology,
        }))
    }

    /// Stream every assertion triple of `o` into a fresh [`KeptAssertions`], pre-admitting
    /// every key and hash-table growth on `work`.
    fn scan_assertions(
        &self,
        o: &Opened,
        opts: &QueryOptions,
        work: &Working,
    ) -> Result<KeptAssertions> {
        let mut axioms: FxHashMap<AxiomKind, u32> = FxHashMap::default();
        let mut key_bytes = 0usize;
        let mut table_bytes = 0usize;
        let mut unmapped = Unmapped::default();
        let base_overhead = size_of::<KeptAssertions>()
            .saturating_add(o.snapshot.generation.name.len())
            .saturating_add(
                o.graphs
                    .iter()
                    .map(|g| size_of::<GraphRef>() + g.as_str().len())
                    .sum::<usize>(),
            );
        work.lock().grow(base_overhead as u64)?;
        o.assertions_with_memory(opts, Some(work), |ax, t, _| {
            match classified(ax, t) {
                Some(ax) if logical(&ax.kind) => {
                    if let Some(count) = axioms.get_mut(&ax.kind) {
                        *count = count
                            .checked_add(1)
                            .ok_or_else(|| Error::invalid("too many duplicate assertion quads"))?;
                    } else {
                        let kb = sparkles_owl::classify::axiom_copy_bytes(&ax.kind);
                        let resizing = axioms.len() == axioms.capacity();
                        let next_table = if resizing {
                            let next_cap = sparkles_budget::sizes::table_grown(
                                axioms.capacity(),
                                axioms.len(),
                                1,
                            );
                            sparkles_budget::sizes::table_bytes_for::<(AxiomKind, u32)>(next_cap)
                        } else {
                            0
                        };
                        // Admit the full new table backing while the old backing is live.
                        let need = kb.saturating_add(next_table);
                        work.lock().grow(need as u64)?;
                        axioms.insert(ax.kind, 1);
                        key_bytes = key_bytes.saturating_add(kb);
                        if resizing {
                            let old_table = table_bytes;
                            let actual_table = sparkles_budget::sizes::table_bytes_for::<(
                                AxiomKind,
                                u32,
                            )>(axioms.capacity());
                            table_bytes = actual_table;
                            if actual_table > next_table {
                                work.lock().grow((actual_table - next_table) as u64)?;
                                let mut held = work.lock();
                                let target = held.bytes().saturating_sub(old_table as u64);
                                held.shrink_to(target);
                            } else {
                                let release =
                                    old_table.saturating_add(next_table - actual_table) as u64;
                                let mut held = work.lock();
                                let target = held.bytes().saturating_sub(release);
                                held.shrink_to(target);
                            }
                        }
                    }
                }
                Some(_) => {}
                None => {
                    if unmapped.triples.len() < sparkles_owl::classify::UNMAPPED_LISTED {
                        work.lock().grow(triple_copy_bytes(t))?;
                    }
                    unmapped.push(t);
                }
            }
            Ok(true)
        })?;
        let table_capacity = axioms.capacity();
        Ok(KeptAssertions {
            commit: o.snapshot.commit,
            generation: o.snapshot.generation.name.clone(),
            graphs: o.graphs.clone(),
            inner: o.inner.clone(),
            rdf_type: o.snapshot.lookup_iri(vocab::RDF_TYPE),
            axioms,
            table_capacity,
            key_bytes,
            unmapped,
        })
    }

    /// A classification through the dataset's kept classifier, or `None` when `snap` is
    /// no longer the head once the flight is held.
    fn classify_kept(
        &self,
        o: &Opened,
        req: &OntologyRequest,
        c: &ClassifyRequest,
        opts: &QueryOptions,
    ) -> Result<Option<(Arc<KeptClassification>, bool)>> {
        // Preserve the legacy no-work idle cache hit, including its past-compute-
        // deadline behavior. An active flight still waits under caller controls;
        // GET/frame name and page work has its own read checks.
        let key = InputKey::of(self, req, &o.snapshot);
        let state = self.ds.state();
        if let Some(_idle) = state.classify_flight.try_lock() {
            let mut cache = state.classify_cache.lock();
            let cached = cache.slot(c.assertions, c.el_only).publication.clone();
            if let Some(p) = cached.filter(|p| {
                p.source.input == key
                    && p.source.commit == o.snapshot.commit
                    && p.source.assertions == c.assertions
                    && p.source.el_only == c.el_only
                    && p.matches_snapshot(&o.snapshot)
            }) {
                cache.touch(c.assertions, c.el_only);
                return Ok(Some((p, true)));
            }
        }
        let work = working(opts, o);
        self.with_kept_flight(
            KeptFlightRequest {
                opened: o,
                req,
                assertions: c.assertions,
                el_only: c.el_only,
                opts,
                kind: "classify",
            },
            |flight| {
                let e = flight.entry();
                if let Some(p) = &e.result
                    && p.source.commit == o.snapshot.commit
                    && p.source.assertions == c.assertions
                    && p.source.el_only == c.el_only
                    && p.matches_snapshot(&o.snapshot)
                {
                    return Ok(((p.clone(), true), true));
                }
                // Admission precedes mutation, so a refused admission preserves a proven
                // old entry/publication. Later errors conservatively discard both.
                let pool = state.pool.as_ref();
                e.bind_work(pool, opts, &work);
                let reused_credit = e.reused_credit();
                let par = admit(c.threads, opts)?;
                let rules = o.ontology.rule_triples(opts)?;
                let (out, witness) = if c.assertions {
                    let prepared = self.prepare_assertions(e, o, opts, &work)?;
                    let unread = {
                        let unread_ref = prepared.unmapped(e.assertions_state.as_ref());
                        stage_unmapped(o, rules, unread_ref, &work)?;
                        work.lock().grow(unmapped_bytes(unread_ref) as u64)?;
                        unread_ref.clone()
                    };
                    e.stage_input_assertions(o, &prepared, 0, &work)?;
                    // a request cancelled while it prepared keeps the kept result
                    check(opts)?;
                    flight.begin_mutation();
                    let e = flight.entry();
                    let seen = RefCell::new(None);
                    let unmapped = || {
                        let listed = rules.sample.iter().map(|i| &o.ontology.triples[*i]);
                        classified_unmapped(&o.ontology, rules.count, listed, &unread, &seen)
                    };
                    e.run_over_assertions(o, prepared, Vec::new(), opts, |s, axioms, changes| {
                        run(
                            s,
                            ClassifyRun {
                                axioms,
                                changes,
                                par,
                                opts,
                                request: c,
                                dropped: None,
                                unmapped: &unmapped,
                                work: &work,
                                reused_credit,
                            },
                        )
                    })?
                } else {
                    let seen = RefCell::new(None);
                    let refused = RefCell::new(None);
                    let none = Unmapped::default();
                    stage_unmapped(o, rules, &none, &work)?;
                    let mut dropped = dropped_assertions(o, opts, &seen, &work, &refused);
                    let unmapped = || {
                        let listed = rules.sample.iter().map(|i| &o.ontology.triples[*i]);
                        classified_unmapped(&o.ontology, rules.count, listed, &none, &seen)
                    };
                    e.stage_input(o, 0, &work)?;
                    flight.begin_mutation();
                    let e = flight.entry();
                    let answer = e.run_over(o, Vec::new(), |s, axioms, changes| {
                        run(
                            s,
                            ClassifyRun {
                                axioms,
                                changes,
                                par,
                                opts,
                                request: c,
                                dropped: Some(&mut dropped),
                                unmapped: &unmapped,
                                work: &work,
                                reused_credit,
                            },
                        )
                    });
                    if let Some(error) = refused.borrow_mut().take() {
                        return Err(error);
                    }
                    answer?
                };
                let e = flight.entry();
                #[cfg(test)]
                let out = if FORCE_PARTIAL.with(|f| f.replace(false)) {
                    let mut partial = out;
                    partial.complete = false;
                    partial.complete_for_taken = false;
                    partial.consistency = sparkles_owl::classify::Consistency::Unknown;
                    partial.incomplete = partial.taxonomy.classes().cloned().collect();
                    partial
                } else {
                    out
                };
                #[cfg(test)]
                let out = if FORCE_COVERAGE_STOP.with(|f| f.replace(false)) {
                    // the caller's stop that the pass acknowledged
                    if let Some(c) = &opts.cancel {
                        c.store(true, Ordering::Relaxed);
                    }
                    let mut stopped = out;
                    stopped.complete = false;
                    stopped.stats.coverage_stopped = true;
                    stopped.consistency = sparkles_owl::classify::Consistency::Unknown;
                    stopped.incomplete = stopped.taxonomy.classes().cloned().collect();
                    stopped
                } else {
                    out
                };
                let saturation_bytes =
                    out.stats
                        .memory
                        .saturating_sub(out.stats.taxonomy_memory)
                        .saturating_sub(out.incomplete_bytes()) as u64;
                let witness_bytes = witness.as_ref().map_or(0, |w| {
                    sparkles_owl::classify::excluded_slice_copy_bytes(std::slice::from_ref(w))
                });
                let target_entry_bytes =
                    saturation_bytes.saturating_add(super::kept::entry_aux_bytes(e) as u64);
                let tax_work = if out.taxonomy.has_shared_memory() {
                    0
                } else {
                    out.stats.taxonomy_memory
                };
                let live_work = (tax_work
                    + out.incomplete_bytes()
                    + witness_bytes
                    + unmapped_bytes(&out.unmapped)) as u64
                    + target_entry_bytes.saturating_sub(e.credit());
                work.lock().shrink_to(live_work);
                let mut excluded = copy_excluded(&e.saturation, &work)?;
                excluded.extend(witness);
                let entailments =
                    kept_entailments(&e.saturation, &out, o, c.assertions, &work, opts);
                let mut p = KeptClassification::capture(
                    self,
                    req,
                    c,
                    o,
                    (out, excluded),
                    entailments,
                    opts,
                    &work,
                )?;
                let retained_bytes = classification_retained_bytes(e, &p);
                let keep = p.classification.complete_for_taken && retained_bytes <= retention_cap();
                // A modules' pass that the deadline, a cancellation or the memory budget
                // stopped answers by timing or by the request's budget, so the next request
                // takes the pass again over the kept saturation.
                let publish = keep && !p.classification.stats.coverage_stopped;
                // Mutable saturation and immutable taxonomy must both have cache credit.
                // A refusal leaves the answer under its request credit.
                let keep = if keep {
                    e.retained_bytes = if publish {
                        retained_bytes
                    } else {
                        retained_bytes - p.classification.stats.taxonomy_memory - p.auxiliary_bytes
                    };
                    let publication_bytes = if publish {
                        p.classification.stats.taxonomy_memory + p.auxiliary_bytes
                    } else {
                        0
                    };
                    e.reconcile(
                        pool,
                        opts,
                        &work,
                        (e.retained_bytes - publication_bytes) as u64,
                    ) && (!publish || p.admit_retention(opts, pool))
                } else {
                    false
                };
                let p = p.seal();
                let persisted = keep && publish;
                if !persisted {
                    e.saturation.drop_cached_taxonomy();
                }
                e.result = persisted.then(|| p.clone());
                if persisted && self.ds.store().root().is_some() {
                    let slot = super::kept::SlotKey::new(p.source.assertions, p.source.el_only);
                    let _reload = loop {
                        if let Some(g) = state.classify_reload[slot.index()]
                            .try_lock_for(Duration::from_millis(20))
                        {
                            break g;
                        }
                        check(opts)?;
                    };
                    match super::kept::persist::write_slot(self.ds.store(), slot, &p, opts) {
                        Ok(()) => {}
                        Err(err @ Error::Unsupported(_)) => return Err(err),
                        Err(err) => {
                            tracing::warn!(
                                slot = slot.file_name(),
                                error = %err,
                                "could not persist kept classification to disk"
                            );
                        }
                    }
                }
                Ok(((p, false), keep))
            },
        )
    }

    /// [`with_kept_flight`](Self::with_kept_flight) through a handle with no pin, whose
    /// flight always runs.
    #[cfg(test)]
    pub(super) fn with_kept<T>(
        &self,
        flight_req: KeptFlightRequest<'_>,
        f: impl FnOnce(&mut CacheEntry) -> Result<(T, bool)>,
    ) -> Result<T> {
        assert!(self.pinned.is_none());
        self.with_kept_flight(flight_req, |flight| f(flight.entry()))
            .map(|out| out.expect("an unpinned flight always runs"))
    }

    /// One owned computing flight. Readers never take this lock or construct an
    /// entry. Cancellation before mutation preserves the old state; mutating errors
    /// and unwinds discard it. Publication changes are finalized as one pair. A pinned
    /// handle checks once it holds the flight that its pin is still the head, since a
    /// newer commit can be classified while it waits, and answers `None` without
    /// touching the kept state when it is not.
    pub(super) fn with_kept_flight<T>(
        &self,
        flight_req: KeptFlightRequest<'_>,
        f: impl FnOnce(&mut KeptFlight<'_>) -> Result<(T, bool)>,
    ) -> Result<Option<T>> {
        let KeptFlightRequest {
            opened: o,
            req,
            assertions,
            el_only,
            opts,
            kind,
        } = flight_req;
        sparkles_core::sparql::pool::QueryPool::with_deferred_release_wakes(|| {
            check(opts)?;
            let key = InputKey::of(self, req, &o.snapshot);
            let state = self.ds.state();
            #[cfg(test)]
            if let Some(before) = BEFORE_FLIGHT.with(|h| h.borrow_mut().take()) {
                before();
            }
            let lock = loop {
                if let Some(g) = state
                    .classify_flight
                    .try_lock_for(Duration::from_millis(50))
                {
                    break g;
                }
                #[cfg(test)]
                FLIGHT_WAIT_NOTIFY.with(|n| {
                    if let Some(tx) = n.borrow_mut().take() {
                        let _ = tx.send(());
                    }
                });
                check(opts)?;
            };
            check(opts)?;
            if !self.may_replace_kept(&o.snapshot) {
                drop(lock);
                return Ok(None);
            }
            let mut flight = KeptFlight::begin(
                state,
                lock,
                key,
                assertions,
                el_only,
                o.snapshot.commit,
                kind,
            );
            match f(&mut flight) {
                Ok((out, keep)) => {
                    let store = self.ds.store();
                    let head = if keep {
                        store.try_pin_published_writer()
                    } else {
                        None
                    };
                    flight.finish(head.is_some() && self.may_replace_kept(&o.snapshot), head);
                    Ok(Some(out))
                }
                Err(err) => {
                    let preserve = !flight.entry().mutated;
                    flight.finish_err(preserve);
                    Err(err)
                }
            }
        })
    }

    /// Write the taxonomy to `target` in one commit: add its axioms, remove the taxonomy
    /// axioms the graph held that it no longer has, and replace the provenance on the
    /// graph's ontology header. The write refuses with a conflict when the terminology
    /// read changed between the classification and the writer lock.
    fn write_taxonomy(
        &self,
        req: &OntologyRequest,
        opened: &Opened,
        mut add: Vec<Axiom>,
        target: &GraphRef,
        c: &ClassifyRequest,
        opts: &QueryOptions,
    ) -> Result<EditOutcome> {
        let GraphRef::Named(g) = target else {
            return Err(Error::invalid(
                "a classification writes to a named graph, not the default graph",
            ));
        };
        let g_node =
            NamedNode::new(g.as_str()).map_err(|e| Error::invalid(format!("target <{g}>: {e}")))?;
        if g == INFERRED_GRAPH || opened.graphs.contains(target) {
            return Err(Error::invalid(format!(
                "the target <{g}> is a graph the classification reads; name another graph"
            )));
        }
        let treq = OntologyRequest {
            graphs: vec![target.clone()],
            imports: ImportMode::None,
            mode: Mode::Lenient,
            at: None,
            inferences: false,
            import_targets: Default::default(),
        };
        let props = ["wasGeneratedBy", "generatedAtTime", "wasDerivedFrom"]
            .map(|l| AnnotationProperty::new(format!("{PROV}{l}")));
        add.extend(
            props
                .iter()
                .map(|p| Axiom::declaration(Entity::AnnotationProperty(p.clone()))),
        );
        let edit = EditRequest {
            add,
            remove: Vec::new(),
            declare: Some(true),
            graph: Some(target.clone()),
            message: c.message.clone(),
        };
        #[cfg(test)]
        if let Some(before) = BEFORE_TAXONOMY_WRITE.with(|h| h.borrow_mut().take()) {
            before();
        }
        let read_commit = opened.snapshot.commit;
        let read_kinds = kinds_of(opened);
        let mut classified_req = req.clone();
        classified_req.at = None;
        let derived: Vec<String> = opened
            .graphs
            .iter()
            .filter_map(|g| match g {
                GraphRef::Named(n) => Some(n.clone()),
                GraphRef::Default => None,
            })
            .collect();
        let activity = format!("urn:uuid:{}", uuid::Uuid::new_v4());
        let mut hook = |txn: &mut crate::store::WriteTxn<'_>, head: &Arc<Snapshot>| -> Result<()> {
            if head.commit != read_commit && c.assertions {
                // `write_taxonomy` does not compare assertions in the write hook, so any commit refuses
                return Err(Error::Conflict(
                    "the dataset changed after the classification with its assertions: classify again".into(),
                ));
            }
            if head.commit != read_commit {
                let now = self.open_at_in_txn(head, &classified_req, opts)?;
                if kinds_of(&now) != read_kinds {
                    return Err(Error::Conflict(
                        "the ontology changed after it was classified: classify again".into(),
                    ));
                }
            }
            let t = self.open_at_in_txn(head, &treq, opts)?;
            for ax in t.ontology.axiom_set() {
                if let AxiomKind::Declaration(Entity::ObjectProperty(p)) = &ax.kind
                    && p.as_str().starts_with(PROV)
                {
                    return Err(Error::Conflict(format!(
                        "the target types the PROV-O property <{}> as an object property, so it cannot carry provenance as an annotation",
                        p.as_str()
                    )));
                }
                if let AxiomKind::Declaration(Entity::DataProperty(p)) = &ax.kind
                    && p.as_str().starts_with(PROV)
                {
                    return Err(Error::Conflict(format!(
                        "the target types the PROV-O property <{}> as a data property, so it cannot carry provenance as an annotation",
                        p.as_str()
                    )));
                }
            }
            let gid = txn.intern(&Term::NamedNode(g_node.clone()))?;
            // the provenance goes on the target's header, or on a new one named by the
            // graph when it has none
            let subject = match (&t.ontology.header.iri, t.ontology.header_graph) {
                (Some(iri), _) => Term::NamedNode(iri.clone()),
                (None, Some(_)) => {
                    return Err(Error::Conflict(format!(
                        "the ontology header of the target <{g}> has no IRI, so it cannot be named to carry the provenance"
                    )));
                }
                (None, None) => Term::NamedNode(g_node.clone()),
            };
            // the previous provenance of the header goes, and the comment the classifier
            // wrote, but not the other comments
            if t.ontology.header.iri.is_some() {
                for a in &t.ontology.header.annotations {
                    let ours = props.contains(&a.property)
                        || (a.property.as_str() == vocab::RDFS_COMMENT
                            && matches!(&a.value, AnnotationValue::Literal(l) if l.value().starts_with(COMMENT)));
                    if !ours {
                        continue;
                    }
                    let object = match &a.value {
                        AnnotationValue::Iri(i) => Term::NamedNode(i.clone()),
                        AnnotationValue::Literal(l) => Term::Literal(l.as_rdf().clone()),
                        AnnotationValue::Anonymous(_) => continue,
                    };
                    let q = [
                        txn.intern(&subject)?,
                        txn.intern(&Term::NamedNode(a.property.0.clone()))?,
                        txn.intern(&object)?,
                        gid,
                    ];
                    txn.delete(q)?;
                }
            }
            let now = sparkles_core::builder::now_rfc3339();
            let mut header: Vec<(String, Term)> = vec![
                (
                    vocab::RDF_TYPE.to_string(),
                    Term::NamedNode(NamedNode::new_unchecked(vocab::OWL_ONTOLOGY)),
                ),
                (
                    format!("{PROV}wasGeneratedBy"),
                    Term::NamedNode(NamedNode::new_unchecked(&activity)),
                ),
                (
                    format!("{PROV}generatedAtTime"),
                    Term::Literal(Literal::new_typed_literal(
                        now,
                        NamedNode::new_unchecked("http://www.w3.org/2001/XMLSchema#dateTime"),
                    )),
                ),
                (
                    vocab::RDFS_COMMENT.to_string(),
                    Term::Literal(Literal::new_simple_literal(format!(
                        "{COMMENT}{read_commit}"
                    ))),
                ),
            ];
            for d in &derived {
                header.push((
                    format!("{PROV}wasDerivedFrom"),
                    Term::NamedNode(NamedNode::new_unchecked(d)),
                ));
            }
            for (p, o) in header {
                let q = [
                    txn.intern(&subject)?,
                    txn.intern(&Term::NamedNode(NamedNode::new_unchecked(p)))?,
                    txn.intern(&o)?,
                    gid,
                ];
                txn.insert(q)?;
            }
            Ok(())
        };
        let replace = |a: &Axiom| taxonomy_axiom(a);
        self.edit_with(
            &treq,
            &edit,
            None,
            opts,
            Extra {
                replace: Some(&replace),
                before_commit: Some(&mut hook),
            },
        )
    }
}

#[cfg(test)]
thread_local! {
    /// Makes the next kept classification on this thread answer as a partial one.
    pub(super) static FORCE_PARTIAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static FLIGHT_WAIT_NOTIFY: std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>> = const { std::cell::RefCell::new(None) };
    /// Runs once on this thread just before the next kept flight takes its lock.
    #[allow(clippy::type_complexity)]
    pub(super) static BEFORE_FLIGHT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    #[allow(clippy::type_complexity)]
    pub(super) static BEFORE_ADMIT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    /// Makes the next admission on this thread time out, as a full pool would.
    pub(super) static REFUSE_ADMISSION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Makes the next kept classification on this thread answer as one whose modules'
    /// pass the deadline stopped.
    pub(super) static FORCE_COVERAGE_STOP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Narrows the bytes the next entailment capture on this thread may admit on its
    /// `work`, as a request memory that runs out during the capture would.
    pub(super) static ENTAILMENT_ROOM: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// The charge the last entailment capture on this thread left on its `work` above
    /// where it started, and the bytes it kept.
    pub(super) static ENTAILMENT_CHARGE: std::cell::Cell<Option<(u64, u64)>> = const { std::cell::Cell::new(None) };
    /// Runs once on this thread after the classification and before its taxonomy write
    /// takes the writer.
    #[allow(clippy::type_complexity)]
    pub(super) static BEFORE_TAXONOMY_WRITE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    /// Counts how many unmapped terminology triples [`is_rdfs_property`] inspected on
    /// this thread, so tests can assert that stopped classify requests visit zero
    /// unmapped triples before rejecting reuse.
    pub(super) static UNMAPPED_SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Counts how often `prepare_assertions` used the incremental commit-log diff path.
    pub(super) static ASSERTION_DIFF_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Counts how often `prepare_assertions` fell back to a full assertion scan.
    pub(super) static ASSERTION_SCAN_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The assertion diffs that patched a declaration edit's retyped triples in place.
    pub(super) static RETYPED_REMAPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Makes the next remap of retyped triples stop as a cancellation at its first poll.
    pub(super) static RETYPED_REMAP_CANCEL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Sets the request's cancel flag once a remap of retyped triples succeeds, after
    /// every poll of the remap itself.
    pub(super) static RETYPED_REMAP_CANCEL_AFTER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Makes a diff with retyped IRIs take the full scan, as it did before the remap, so
    /// that a test can compare the two on one binary.
    pub(super) static RETYPED_REMAP_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Counts capacity changes inside the retained-map patch insertion loop.
    pub(super) static RETAINED_PATCH_LOOP_RESIZES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The threads of a classification, from the algorithm pool. A caller takes them before
/// it changes any kept state, since the wait can end at the deadline or a cancellation.
pub(super) fn admit(threads: usize, opts: &QueryOptions) -> Result<Par> {
    #[cfg(test)]
    if let Some(hook) = BEFORE_ADMIT.with(|h| h.borrow_mut().take()) {
        hook();
    }
    #[cfg(test)]
    if REFUSE_ADMISSION.with(|r| r.replace(false)) {
        return Err(Error::Timeout);
    }
    let flag = opts.cancel.clone().unwrap_or_default();
    let ctl = Control::with_cancellation(flag, opts.cancellation.clone(), opts.deadline, u64::MAX);
    Par::acquire(threads, &ctl)
}

/// A classification of `axioms` by a saturation of its own, on the threads `c` asks the
/// algorithm pool for and under the deadline, cancellation and memory budget of `opts`,
/// with the axioms it left out or used in part.
///
/// `dropped` streams the axioms of the ontology that `axioms` leaves out, such as the
/// assertions of a classification of the terminology alone, which count as left out
/// when one has logical content ([`Classification::cover`]). `unmapped` answers, after
/// that read, how many triples of the input map to no axiom, which count as left out
/// too ([`Classification::leave_out_unmapped`]).
pub(crate) fn classify_once(
    axioms: &[&AxiomKind],
    c: &ClassifyRequest,
    opts: &QueryOptions,
    dropped: Option<&mut Dropped<'_>>,
    unmapped: &dyn Fn() -> Unmapped,
) -> Result<(Classification, Vec<Excluded>)> {
    let work = Arc::new(parking_lot::Mutex::new(
        crate::reasoning::memory::Memory::query(opts),
    ));
    classify_once_working(axioms, c, opts, dropped, unmapped, &work)
}

/// The gate checks the terminology alone. A successfully mapped assertion
/// contributes no premise or missing witness here. Keep walking past it to
/// detect unmapped assertions and SWRL triples anywhere in the stream.
pub(super) fn check_terminology(
    o: &Opened,
    opts: &QueryOptions,
    work: &Working,
) -> Result<Classification> {
    stage_axioms(work, o.ontology.axioms.len())?;
    let axioms = logical_axioms(&o.ontology);
    let rules = o.ontology.rule_triples(opts)?;
    let unread = Unmapped::default();
    stage_unmapped(o, rules, &unread, work)?;
    let seen = RefCell::new(None);
    let refused = RefCell::new(None);
    let mut dropped = |_: &mut dyn FnMut(&AxiomKind) -> bool| {
        visit_assertions(o, opts, &seen, work, &refused, |_| Ok(true))
    };
    let unmapped = || {
        let listed = rules.sample.iter().map(|i| &o.ontology.triples[*i]);
        classified_unmapped(&o.ontology, rules.count, listed, &unread, &seen)
    };
    let request = ClassifyRequest {
        assertions: false,
        ..Default::default()
    };
    let answer =
        classify_once_working(&axioms, &request, opts, Some(&mut dropped), &unmapped, work);
    if let Some(error) = refused.borrow_mut().take() {
        return Err(error);
    }
    check(opts)?;
    Ok(answer?.0)
}

pub(crate) fn classify_once_working(
    axioms: &[&AxiomKind],
    c: &ClassifyRequest,
    opts: &QueryOptions,
    dropped: Option<&mut Dropped<'_>>,
    unmapped: &dyn Fn() -> Unmapped,
    work: &Working,
) -> Result<(Classification, Vec<Excluded>)> {
    let mut s = Saturation::new();
    let par = admit(c.threads, opts)?;
    let staged = work.lock().bytes();
    let (out, witness) = run(
        &mut s,
        ClassifyRun {
            axioms,
            changes: None,
            par,
            opts,
            request: c,
            dropped,
            unmapped,
            work,
            reused_credit: 0,
        },
    )?;
    work.lock()
        .shrink_to(staged.saturating_add(out.stats.memory as u64));
    let mut excluded = copy_excluded(&s, work)?;
    excluded.extend(witness);
    Ok((out, excluded))
}

/// The property hierarchies and individual types of the saturated run that produced
/// `out` (roadmap item 1380). The saturation's rows are streamed, and the scratch of its
/// queries and every buffer of the capture are admitted on `work` before they are
/// allocated. What the capture keeps stays charged on `work` when it returns, so that
/// [`KeptClassification::capture`] moves the charge into the result's retention with no
/// moment uncharged. A refused admission, a bound or the request's controls leave the
/// part out with its status and keep the class taxonomy.
fn kept_entailments(
    saturation: &sparkles_owl::classify::Saturation,
    out: &sparkles_owl::classify::Classification,
    o: &Opened,
    assertions: bool,
    work: &Working,
    opts: &QueryOptions,
) -> super::kept::entailments::KeptEntailments {
    use super::kept::entailments::{KeptEntailments, Meter, Signature};
    use sparkles_owl::EntityKind;
    let before = work.lock().bytes();
    // the realization's query scratch: the named subsumers of one context and the
    // classes equivalent to owl:Thing, which a description of the saturation bounds
    let scratch = if assertions {
        saturation.description_memory() as u64
    } else {
        0
    };
    if work.lock().grow(scratch).is_err() {
        return KeptEntailments::unavailable(assertions);
    }
    let typing = &o.ontology.typing;
    let is_object = |p: &str| typing.is(p, EntityKind::ObjectProperty);
    let is_data = |p: &str| typing.is(p, EntityKind::DataProperty);
    // every property the ontology declares or types, so that one no axiom relates is a
    // root of its hierarchy
    let properties = |object: bool, visit: &mut dyn FnMut(&str) -> bool| {
        let kind = if object {
            EntityKind::ObjectProperty
        } else {
            EntityKind::DataProperty
        };
        let inferred = (typing.mode == sparkles_owl::Mode::Lenient).then_some(&typing.inferred);
        typing
            .declared
            .iter()
            .chain(inferred.into_iter().flatten())
            .filter(|(_, k)| k.has(kind))
            .all(|(p, _)| visit(p))
    };
    #[cfg(test)]
    let room = ENTAILMENT_ROOM
        .with(std::cell::Cell::take)
        .unwrap_or(u64::MAX);
    #[cfg(not(test))]
    let room = u64::MAX;
    let mut admitted = 0u64;
    let mut admit = |bytes: usize| {
        let ok =
            admitted.saturating_add(bytes as u64) <= room && work.lock().grow(bytes as u64).is_ok();
        if ok {
            admitted = admitted.saturating_add(bytes as u64);
        }
        ok
    };
    let poll = || check(opts).is_ok();
    let mut meter = Meter::new(&mut admit, &poll);
    let entailments = KeptEntailments::capture(
        saturation,
        &out.taxonomy,
        assertions,
        &Signature {
            is_object: &is_object,
            is_data: &is_data,
            properties: &properties,
        },
        &mut meter,
    );
    // the scratch is freed; what is kept was admitted with it and stays charged
    let kept = entailments.bytes() as u64;
    debug_assert!(kept <= admitted, "kept {kept} > admitted {admitted}");
    work.lock()
        .shrink_to(before.saturating_add(kept.min(admitted)));
    #[cfg(test)]
    ENTAILMENT_CHARGE.with(|c| c.set(Some((work.lock().bytes().saturating_sub(before), kept))));
    entailments
}

pub(super) fn copy_excluded(saturation: &Saturation, work: &Working) -> Result<Vec<Excluded>> {
    let excluded = saturation.excluded();
    work.lock()
        .grow(sparkles_owl::classify::excluded_slice_copy_bytes(excluded) as u64)?;
    Ok(excluded.to_vec())
}

/// The assertions of an open ontology, as the axioms a classification of its terminology
/// alone drops ([`classify_once`]). A triple that maps to no axiom stops the read and
/// sets `unmapped`.
pub(super) fn dropped_assertions<'o>(
    o: &'o Opened,
    opts: &'o QueryOptions,
    unmapped: &'o RefCell<Option<Triple>>,
    work: &'o Working,
    refused: &'o RefCell<Option<Error>>,
) -> impl FnMut(&mut dyn FnMut(&AxiomKind) -> bool) -> bool + 'o {
    move |f| {
        visit_assertions(o, opts, unmapped, work, refused, |ax| {
            if logical(&ax.kind) && !matches!(&ax.kind, AxiomKind::Declaration(_)) {
                // Coverage may keep one cloned logical axiom as its witness.
                stage_assertion(work, ax)?;
            }
            Ok(f(&ax.kind))
        })
    }
}

/// Both coverage and the gate need the first unmapped triple. Only coverage
/// keeps a witness for a successfully mapped assertion.
fn visit_assertions(
    o: &Opened,
    opts: &QueryOptions,
    unmapped: &RefCell<Option<Triple>>,
    work: &Working,
    refused: &RefCell<Option<Error>>,
    mut mapped: impl FnMut(&Axiom) -> Result<bool>,
) -> bool {
    let result = o.assertions_with_memory(opts, Some(work), |ax, t, _| {
        if let Some(ax) = classified(ax, t) {
            return mapped(&ax);
        }
        work.lock().grow(triple_copy_bytes(t) * 3)?;
        *unmapped.borrow_mut() = Some(t.clone());
        Ok(false)
    });
    match result {
        Ok(()) => true,
        Err(Error::Cancelled | Error::Timeout) => false,
        Err(error) => {
            *refused.borrow_mut() = Some(error);
            false
        }
    }
}

/// The SWRL namespace, whose rules the RDF reader does not read as rules.
const SWRL: &str = "http://www.w3.org/2003/11/swrl#";

/// Whether a triple belongs to a SWRL rule in RDF: its predicate is in the SWRL namespace,
/// or it types its subject with a SWRL class, such as `swrl:Imp`, `swrl:ClassAtom` or
/// `swrl:Variable`.
pub(crate) fn rule_triple(t: &Triple) -> bool {
    rule_triple_ref(t.predicate.as_str(), t.object.as_ref())
}

/// The axiom that a classification reads from an assertion triple, which is the axiom the
/// triple maps to, except that a triple of a SWRL rule maps to none. A lenient read maps a
/// rule and its atoms to assertions about anonymous individuals. The rule's atom lists
/// already map to no axiom, but SWRL triples without a list, such as a `swrl:Imp` or
/// `swrl:Variable` typing alone, would read as assertions in an answer that ignores the
/// rule. As triples that map to no axiom, a rule's triples leave the answer incomplete
/// whatever its lists hold, and a strict run refuses it.
pub(crate) fn classified<T>(ax: Option<T>, t: &Triple) -> Option<T> {
    if rule_triple(t) { None } else { ax }
}

fn triple_copy_bytes(triple: &Triple) -> u64 {
    256 + sparkles_owl::read::triple_payload(triple) as u64
}

pub(super) fn unmapped_bytes(unmapped: &Unmapped) -> usize {
    unmapped
        .triples
        .iter()
        .map(sparkles_owl::read::triple_payload)
        .fold(
            unmapped
                .triples
                .capacity()
                .saturating_mul(size_of::<Triple>()),
            usize::saturating_add,
        )
}

fn stage_unmapped(
    o: &Opened,
    rules: &RuleTriples,
    unread: &Unmapped,
    work: &Working,
) -> Result<()> {
    let bytes = o
        .ontology
        .unmapped
        .iter()
        .map(|i| &o.ontology.triples[*i])
        .filter(|t| !is_rdfs_property(t))
        .chain(rules.sample.iter().map(|i| &o.ontology.triples[*i]))
        .chain(&unread.triples)
        .take(sparkles_owl::classify::UNMAPPED_LISTED)
        .map(triple_copy_bytes)
        .fold(0u64, u64::saturating_add);
    work.lock().grow(bytes.saturating_mul(2))
}

fn is_rdfs_property(t: &Triple) -> bool {
    #[cfg(test)]
    UNMAPPED_SCANNED.with(|n| n.set(n.get() + 1));
    t.predicate.as_str() == vocab::RDF_TYPE
        && matches!(&t.object, Term::NamedNode(n) if n.as_str() == vocab::RDF_PROPERTY)
}

/// The triples that map to no axiom of a classification of `o`: the terminology's, then
/// the assertion triples a run read (`unread`), then the one at which a stream of the
/// assertions that the run did not read stopped (`seen`). A typing as `rdf:Property`
/// that the read left unmapped, which no OWL type accompanies, as RDFS vocabularies type
/// their properties, carries no logical content, so the classification does not count
/// it; the read still reports it, as the profile checks do.
pub(super) fn unmapped_of(
    o: &sparkles_owl::read::Ontology,
    unread: &Unmapped,
    seen: &RefCell<Option<Triple>>,
) -> Unmapped {
    Unmapped::default()
        .extend(
            o.unmapped
                .iter()
                .map(|i| &o.triples[*i])
                .filter(|t| !is_rdfs_property(t)),
        )
        .merge(unread)
        .extend(seen.borrow().as_ref())
}

/// The triples of SWRL rules ([`rule_triple`]) that the read of an ontology took with the
/// terminology and mapped to axioms. A predicate in the SWRL namespace that the ontology
/// declares an annotation property is read with the terminology, and its triples map to
/// annotation assertions, which a classification drops as having no logical content, so
/// the assertion stream never sees them. `count` is how many there are and `sample` holds
/// the indices of the first [`UNMAPPED_LISTED`] of them, as many as a report lists, so
/// what a search keeps does not grow with the ontology.
#[derive(Debug, Default)]
pub(crate) struct RuleTriples {
    pub(crate) count: usize,
    pub(crate) sample: Vec<usize>,
}

impl RuleTriples {
    /// The most that a [`RuleTriples`] holds, which the owner of the ontology charges
    /// before the search.
    pub(crate) const BYTES: u64 =
        (size_of::<RuleTriples>() + UNMAPPED_LISTED * size_of::<usize>()) as u64;
}

const UNMAPPED_LISTED: usize = sparkles_owl::classify::UNMAPPED_LISTED;

/// How many triples or axioms a search for the triples of SWRL rules passes between two
/// checks of the request's cancellation and deadline.
const RULE_POLL: usize = 1 << 14;

/// The [`RuleTriples`] of `o`, found in one pass over its triples that steps through the
/// read's unmapped triples, which the read lists in order, so as not to count one of
/// them again. The pass keeps nothing but the bounded sample and checks the request's
/// cancellation and deadline as it goes. An ontology read from axioms holds no triples,
/// and [`file_rule_triples_for_report`] searches its axioms instead.
pub(crate) fn rule_triples_of(
    o: &sparkles_owl::read::Ontology,
    opts: &QueryOptions,
) -> Result<RuleTriples> {
    debug_assert!(o.unmapped.is_sorted());
    let mut rules = RuleTriples::default();
    let mut unmapped = o.unmapped.iter().copied().peekable();
    for (i, t) in o.triples.iter().enumerate() {
        if i.is_multiple_of(RULE_POLL) {
            check(opts)?;
        }
        if !rule_triple(t) {
            continue;
        }
        while unmapped.next_if(|u| *u < i).is_some() {}
        if unmapped.next_if_eq(&i).is_some() {
            continue;
        }
        if rules.sample.len() < UNMAPPED_LISTED {
            if rules.sample.is_empty() {
                rules.sample.reserve_exact(UNMAPPED_LISTED);
            }
            rules.sample.push(i);
        }
        rules.count += 1;
    }
    Ok(rules)
}

/// The rule triples found for a file ([`file_rule_triples_for_report`]), together with
/// which entries in [`unmapped`](Self::unmapped) carry generated blank-node subjects so
/// that later report additions can avoid aliasing them.
pub(crate) struct FileRules {
    pub(crate) unmapped: Unmapped,
    fresh: [Option<u64>; UNMAPPED_LISTED],
}

impl FileRules {
    /// Re-assigns generated blank-node labels in `out` when `extra` (such as an unmapped
    /// assertion noticed after the rule scan) carries a blank node that could alias one
    /// already chosen for the leading rule triples.
    pub(crate) fn avoid_collision(&self, out: &mut Unmapped, extra: Option<&Triple>) {
        let Some(extra) = extra else {
            return;
        };
        let rules_len = self.unmapped.triples.len().min(out.triples.len());
        if rules_len == 0 || !self.fresh[..rules_len].iter().any(Option::is_some) {
            return;
        }
        let collides = |b: &oxrdf::BlankNode| {
            out.triples[..rules_len]
                .iter()
                .zip(&self.fresh[..rules_len])
                .any(|(t, fresh)| {
                    fresh.is_some()
                        && matches!(&t.subject, oxrdf::NamedOrBlankNode::BlankNode(s) if s == b)
                })
        };
        let extra_collides = matches!(&extra.subject, oxrdf::NamedOrBlankNode::BlankNode(b) if collides(b))
            || matches!(&extra.object, oxrdf::Term::BlankNode(b) if collides(b));
        if !extra_collides {
            return;
        }
        let (rule_part, rest) = out.triples_mut().split_at_mut(rules_len);
        assign_fresh_labels(
            rule_part,
            &self.fresh[..rules_len],
            &[rest, std::slice::from_ref(extra)],
        );
    }
}

/// Formats `"rule{k}"` into a fixed stack buffer without heap allocation.
fn format_rule_label(k: u64, buf: &mut [u8; 24]) -> &str {
    buf[..4].copy_from_slice(b"rule");
    let mut digits = [0u8; 20];
    let mut n = k;
    let mut start = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let len = digits.len() - start;
    buf[4..4 + len].copy_from_slice(&digits[start..]);
    std::str::from_utf8(&buf[..4 + len]).expect("ASCII rule label")
}

/// Whether `candidate` already appears as a source blank-node label in `triples`
/// (excluding subjects marked fresh) or in any slice of `extra_avoid`.
fn label_in_use(
    candidate: &str,
    triples: &[Triple],
    fresh_subjects: &[Option<u64>],
    extra_avoid: &[&[Triple]],
) -> bool {
    for (t, fresh) in triples.iter().zip(fresh_subjects.iter()) {
        if fresh.is_none()
            && matches!(&t.subject, oxrdf::NamedOrBlankNode::BlankNode(b) if b.as_str() == candidate)
        {
            return true;
        }
        if matches!(&t.object, oxrdf::Term::BlankNode(b) if b.as_str() == candidate) {
            return true;
        }
    }
    for extra in extra_avoid {
        for t in *extra {
            if matches!(&t.subject, oxrdf::NamedOrBlankNode::BlankNode(b) if b.as_str() == candidate)
                || matches!(&t.object, oxrdf::Term::BlankNode(b) if b.as_str() == candidate)
            {
                return true;
            }
        }
    }
    false
}

/// Assigns `rule{k}` blank-node labels to generated subjects in `triples`, preserving
/// grouping by fresh ID while avoiding every source blank-node label present in
/// `triples` (both subject and object positions) and in `extra_avoid`. Uses fixed
/// stack scratch bounded by [`UNMAPPED_LISTED`] so label assignment allocates no
/// unbudgeted scratch tables.
fn assign_fresh_labels(
    triples: &mut [Triple],
    fresh_subjects: &[Option<u64>],
    extra_avoid: &[&[Triple]],
) {
    assert_eq!(triples.len(), fresh_subjects.len());
    assert!(triples.len() <= UNMAPPED_LISTED);
    if !fresh_subjects.iter().any(Option::is_some) {
        return;
    }
    let mut assigned = [(0u64, 0u64); UNMAPPED_LISTED];
    let mut assigned_len = 0usize;
    let mut chosen = [None; UNMAPPED_LISTED];
    let mut next: u64 = 1;
    let mut buf = [0u8; 24];
    for (idx, fresh) in fresh_subjects.iter().enumerate() {
        let Some(id) = *fresh else {
            continue;
        };
        if let Some(&(_, k)) = assigned[..assigned_len]
            .iter()
            .find(|&&(seen, _)| seen == id)
        {
            chosen[idx] = Some(k);
            continue;
        }
        let k = loop {
            let candidate = next;
            next += 1;
            let label = format_rule_label(candidate, &mut buf);
            if !label_in_use(label, triples, fresh_subjects, extra_avoid) {
                break candidate;
            }
        };
        assigned[assigned_len] = (id, k);
        assigned_len += 1;
        chosen[idx] = Some(k);
    }
    for (t, k) in triples.iter_mut().zip(chosen) {
        if let Some(k) = k {
            let label = format_rule_label(k, &mut buf);
            if !matches!(&t.subject, oxrdf::NamedOrBlankNode::BlankNode(b) if b.as_str() == label) {
                t.subject = oxrdf::BlankNode::new_unchecked(label).into();
            }
        }
    }
}

/// Test shorthand for [`file_rule_triples_for_report`] with no external triples to
/// avoid, returning only the reported [`Unmapped`] summary.
#[cfg(test)]
pub(crate) fn file_rule_triples(
    o: &sparkles_owl::read::Ontology,
    opts: &QueryOptions,
    work: &Working,
) -> Result<Unmapped> {
    file_rule_triples_for_report(o, opts, work, &[]).map(|r| r.unmapped)
}

/// The triples of SWRL rules that the terminology of a file mapped to axioms, counted,
/// with copies of the first [`UNMAPPED_LISTED`] of them, as a classification of the file
/// reports them. An ontology read from triples gives them by [`rule_triples_of`]. An
/// ontology read from axioms, such as a functional-style document or the document of a
/// chained command, holds no triples, so [`AxiomRules`] counts the rule triples that the
/// header and the axioms of the terminology would write, as a read of the written triples
/// would, without writing them, choosing generated blank-node labels that avoid any
/// source blank-node labels in `avoid`. The search and the copies it keeps are charged
/// to `work` before they are made, and it checks the request's cancellation and deadline
/// as it goes.
pub(crate) fn file_rule_triples_for_report(
    o: &sparkles_owl::read::Ontology,
    opts: &QueryOptions,
    work: &Working,
    avoid: &[&[Triple]],
) -> Result<FileRules> {
    if !o.triples.is_empty() {
        let mut out = Unmapped::default();
        work.lock().grow(RuleTriples::BYTES)?;
        let rules = rule_triples_of(o, opts)?;
        for t in rules.sample.iter().map(|i| &o.triples[*i]) {
            work.lock().grow(triple_copy_bytes(t))?;
            out.push(t);
        }
        out.omit(rules.count.saturating_sub(out.triples.len()));
        // the sample of indices is dropped here, and the copies stay charged
        let mut work = work.lock();
        let kept = work.bytes().saturating_sub(RuleTriples::BYTES);
        work.shrink_to(kept);
        return Ok(FileRules {
            unmapped: out,
            fresh: [None; UNMAPPED_LISTED],
        });
    }
    let mut rules = AxiomRules {
        opts,
        work,
        steps: 0,
        seen: FxHashSet::default(),
        seen_bytes: 0,
        nodes: 0,
        fresh_subjects: [None; UNMAPPED_LISTED],
        out: Unmapped::default(),
    };
    let header = &o.header;
    match &header.iri {
        Some(iri) => {
            let node = oxrdf::NamedOrBlankNodeRef::from(iri.as_ref());
            rules.annotations(&header.annotations, Subject::Shared(node))?;
        }
        None => {
            if !header.annotations.is_empty() {
                let node = rules.node();
                rules.annotations(&header.annotations, node)?;
            }
        }
    }
    for ax in o.axioms.keys() {
        rules.axiom(ax)?;
    }
    #[cfg(test)]
    RULE_STEPS.with(|n| n.set(rules.steps));
    // the set of the triples seen is dropped here, and the copies stay charged
    let AxiomRules {
        seen,
        seen_bytes,
        fresh_subjects,
        mut out,
        ..
    } = rules;
    drop(seen);
    let mut work = work.lock();
    let kept = work.bytes().saturating_sub(seen_bytes);
    work.shrink_to(kept);
    drop(work);
    let len = out.triples.len();
    assign_fresh_labels(out.triples_mut(), &fresh_subjects[..len], avoid);
    Ok(FileRules {
        unmapped: out,
        fresh: fresh_subjects,
    })
}

/// The subject of the triples that a set of annotations writes: a node of the ontology,
/// which other axioms can write too, or the blank node numbered `n` that the writer makes
/// for one annotated axiom, annotation or anonymous ontology.
#[derive(Clone, Copy)]
enum Subject<'a> {
    Shared(oxrdf::NamedOrBlankNodeRef<'a>),
    Fresh(u64),
}

/// A count of the triples of SWRL rules ([`rule_triple`]) that the header and axioms of an
/// ontology read from axioms would write, as [`sparkles_owl::write`] writes them, made from
/// the borrowed terms of the axioms without writing them. A triple of an axiom or of the
/// header whose terms the ontology holds, such as an annotation assertion's, is counted
/// once, as a graph holds it once, however many annotated axioms write it. The table of
/// those seen is charged to `work` before it grows, with the old table still charged
/// while the new one is made. A triple of the blank node that the writer makes for an
/// annotated axiom or annotation is the writer's own, so each distinct property and value
/// on that node counts once, and the copies that a report keeps share a label for each
/// such node that avoids source blank-node labels in the report. A kept copy is charged
/// to `work` before it is made.
struct AxiomRules<'a, 'o> {
    opts: &'a QueryOptions,
    work: &'a Working,
    steps: usize,
    seen: FxHashSet<oxrdf::TripleRef<'o>>,
    /// what the table of `seen` holds, as charged, which the search releases when it
    /// drops the set
    seen_bytes: u64,
    /// the writer's blank nodes numbered so far
    nodes: u64,
    /// for each listed copy in `out.triples`, `Some(n)` when its subject is
    /// `Subject::Fresh(n)` and `None` for a source subject
    fresh_subjects: [Option<u64>; UNMAPPED_LISTED],
    out: Unmapped,
}

/// Whether the triple `_ p o` belongs to a SWRL rule in RDF ([`rule_triple`]).
fn rule_triple_ref(p: &str, o: oxrdf::TermRef<'_>) -> bool {
    p.starts_with(SWRL)
        || p == vocab::RDF_TYPE
            && matches!(o, oxrdf::TermRef::NamedNode(c) if c.as_str().starts_with(SWRL))
}

fn term_ref_bytes(t: oxrdf::TermRef<'_>) -> u64 {
    (match t {
        oxrdf::TermRef::NamedNode(n) => n.as_str().len(),
        oxrdf::TermRef::BlankNode(b) => b.as_str().len(),
        oxrdf::TermRef::Literal(l) => {
            l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
        }
        #[allow(unreachable_patterns)]
        _ => 0,
    }) as u64
}

impl<'a, 'o> AxiomRules<'a, 'o> {
    /// Counts a step of the search and checks the request every [`RULE_POLL`] steps.
    fn step(&mut self) -> Result<()> {
        self.steps += 1;
        if self.steps.is_multiple_of(RULE_POLL) {
            check(self.opts)?;
        }
        Ok(())
    }

    /// A blank node of the writer's own, numbered in turn.
    fn node(&mut self) -> Subject<'o> {
        self.nodes += 1;
        Subject::Fresh(self.nodes)
    }

    /// Room in the table of the triples seen for one more, charged before the table grows.
    /// The new table is charged while the old one is still held, and the old one's charge
    /// is released once the new one replaces it.
    fn reserve_seen(&mut self) -> Result<()> {
        use sparkles_budget::sizes::{table_bytes_for, table_grown};
        let cap = self.seen.capacity();
        let grown = table_grown(cap, self.seen.len(), 1);
        if grown == cap {
            return Ok(());
        }
        let bytes = table_bytes_for::<oxrdf::TripleRef<'o>>(grown) as u64;
        self.work.lock().grow(bytes)?;
        self.seen.reserve(1);
        debug_assert_eq!(self.seen.capacity(), grown);
        let mut work = self.work.lock();
        let kept = work.bytes().saturating_sub(self.seen_bytes);
        work.shrink_to(kept);
        self.seen_bytes = bytes;
        Ok(())
    }

    /// Counts `s p o` when it is a rule triple. A triple of a shared subject counts once.
    fn triple(&mut self, s: Subject<'o>, p: &'o str, o: oxrdf::TermRef<'o>) -> Result<()> {
        if !rule_triple_ref(p, o) {
            return Ok(());
        }
        let p = oxrdf::NamedNodeRef::new_unchecked(p);
        if let Subject::Shared(s) = s {
            let t = oxrdf::TripleRef::new(s, p, o);
            if self.seen.contains(&t) {
                return Ok(());
            }
            self.reserve_seen()?;
            self.seen.insert(t);
        }
        if self.out.triples.len() >= UNMAPPED_LISTED {
            self.out.omit(1);
            return Ok(());
        }
        let subject_bytes = match s {
            Subject::Shared(s) => term_ref_bytes(s.into()),
            Subject::Fresh(_) => 24,
        };
        let bytes = 256u64
            .saturating_add(subject_bytes)
            .saturating_add(p.as_str().len() as u64)
            .saturating_add(term_ref_bytes(o));
        self.work.lock().grow(bytes)?;
        let idx = self.out.triples.len();
        let (subject, fresh_id): (oxrdf::NamedOrBlankNode, Option<u64>) = match s {
            Subject::Shared(s) => (s.into_owned(), None),
            Subject::Fresh(n) => (oxrdf::BlankNode::new_unchecked("r").into(), Some(n)),
        };
        self.fresh_subjects[idx] = fresh_id;
        #[cfg(test)]
        RULE_COPIES.with(|n| n.set(n.get() + 1));
        self.out
            .push_owned(Triple::new(subject, p.into_owned(), o.into_owned()));
        Ok(())
    }

    /// The rule triples of `annotations` on `s`, and of the annotations of each, which
    /// the writer puts on a blank node of its own. The set orders siblings by property
    /// and value, so repeating the same property and value with distinct nested
    /// annotations writes that main triple once to the graph while each nested set keeps
    /// its own annotation node.
    fn annotations(
        &mut self,
        annotations: &'o std::collections::BTreeSet<sparkles_owl::Annotation>,
        s: Subject<'o>,
    ) -> Result<()> {
        let mut prev: Option<(&'o str, oxrdf::TermRef<'o>)> = None;
        for a in annotations {
            self.step()?;
            let prop = a.property.as_str();
            let val = annotation_value_ref(&a.value);
            if prev != Some((prop, val)) {
                prev = Some((prop, val));
                self.triple(s, prop, val)?;
            }
            if !a.annotations.is_empty() {
                let node = self.node();
                self.annotations(&a.annotations, node)?;
            }
        }
        Ok(())
    }

    /// The rule triples of the annotations of an axiom that the writer annotates `times`
    /// times, once for each of its main triples and each time on a node of its own. One
    /// walk counts those of one node. Later walks are made only while the report has
    /// room for their copies, and the rest count by multiplication, so a wide axiom
    /// whose annotations hold no rule triple is walked once.
    fn axiom_annotations(
        &mut self,
        annotations: &'o std::collections::BTreeSet<sparkles_owl::Annotation>,
        times: usize,
    ) -> Result<()> {
        if times == 0 || annotations.is_empty() {
            return Ok(());
        }
        let before = self.out.count;
        let node = self.node();
        self.annotations(annotations, node)?;
        let each = self.out.count - before;
        if each == 0 {
            return Ok(());
        }
        for walked in 1..times {
            if self.out.triples.len() >= UNMAPPED_LISTED {
                let rest = (times - walked).saturating_mul(each);
                self.out.omit(rest);
                break;
            }
            let node = self.node();
            self.annotations(annotations, node)?;
        }
        Ok(())
    }

    /// The rule triples of `ax`: its main triple when that is an assertion that writes
    /// one, and those of its annotations, which the writer puts on a blank node of its
    /// own. An equivalence or sameness of more than two writes a main triple for each pair
    /// of neighbours and annotates each of them, so its annotations count once for each.
    fn axiom(&mut self, ax: &'o Axiom) -> Result<()> {
        use sparkles_owl::{Individual, ObjectPropertyExpression};
        self.step()?;
        let individual = |i: &'o Individual| -> oxrdf::NamedOrBlankNodeRef<'o> {
            match i {
                Individual::Named(n) => n.0.as_ref().into(),
                Individual::Anonymous(a) => oxrdf::BlankNodeRef::new_unchecked(a.label()).into(),
            }
        };
        match &ax.kind {
            AxiomKind::AnnotationAssertion(p, s, v) => {
                let s = match s {
                    sparkles_owl::AnnotationSubject::Iri(i) => i.as_ref().into(),
                    sparkles_owl::AnnotationSubject::Anonymous(a) => {
                        oxrdf::BlankNodeRef::new_unchecked(a.label()).into()
                    }
                };
                self.triple(Subject::Shared(s), p.as_str(), annotation_value_ref(v))?;
            }
            AxiomKind::ClassAssertion(ClassExpression::Class(c), i) => {
                let s = Subject::Shared(individual(i));
                self.triple(s, vocab::RDF_TYPE, c.0.as_ref().into())?;
            }
            AxiomKind::ObjectPropertyAssertion(p, a, b) => {
                let (p, a, b) = match p {
                    ObjectPropertyExpression::Property(p) => (p, a, b),
                    ObjectPropertyExpression::InverseOf(p) => (p, b, a),
                };
                let s = Subject::Shared(individual(a));
                self.triple(s, p.as_str(), individual(b).into())?;
            }
            AxiomKind::DataPropertyAssertion(p, a, l) => {
                let s = Subject::Shared(individual(a));
                self.triple(s, p.as_str(), l.0.as_ref().into())?;
            }
            _ => {}
        }
        // the main triples of the writer's pairwise forms, each annotated
        let mains = match &ax.kind {
            AxiomKind::EquivalentClasses(m) => m.len(),
            AxiomKind::EquivalentObjectProperties(m) => m.len(),
            AxiomKind::EquivalentDataProperties(m) => m.len(),
            AxiomKind::SameIndividual(m) => m.len(),
            _ => 2,
        };
        let times = match mains {
            0 | 1 => mains,
            n => n - 1,
        };
        self.axiom_annotations(&ax.annotations, times)
    }
}

fn annotation_value_ref(v: &AnnotationValue) -> oxrdf::TermRef<'_> {
    match v {
        AnnotationValue::Iri(i) => i.as_ref().into(),
        AnnotationValue::Literal(l) => l.0.as_ref().into(),
        AnnotationValue::Anonymous(a) => oxrdf::BlankNodeRef::new_unchecked(a.label()).into(),
    }
}

#[cfg(test)]
thread_local! {
    /// The copies of rule triples that a search of an ontology read from axioms made,
    /// each after its charge.
    pub(super) static RULE_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The steps, axioms and annotations visited, of the last such search.
    pub(super) static RULE_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`unmapped_of`] for a classification, which also counts the triples of SWRL rules that
/// the terminology mapped to axioms, `rules` of them listed first by `listed`
/// ([`RuleTriples`], [`file_rule_triples_for_report`]), after the terminology's own unmapped
/// triples and in the order [`stage_unmapped`] charges them, as it counts the rules'
/// triples among the assertions ([`classified`]). The transformations of a chained
/// command count [`unmapped_of`] alone.
pub(super) fn classified_unmapped<'a>(
    o: &sparkles_owl::read::Ontology,
    rules: usize,
    listed: impl Iterator<Item = &'a Triple>,
    unread: &Unmapped,
    seen: &RefCell<Option<Triple>>,
) -> Unmapped {
    let mut out = Unmapped::default().extend(
        o.unmapped
            .iter()
            .map(|i| &o.triples[*i])
            .filter(|t| !is_rdfs_property(t)),
    );
    let mut shown = 0;
    for t in listed {
        out.push(t);
        shown += 1;
    }
    out.omit(rules.saturating_sub(shown));
    out.merge(unread).extend(seen.borrow().as_ref())
}

/// Charges the copies of the first [`UNMAPPED_LISTED`] triples that a classification of a
/// file reports as mapping to no axiom ([`classified_unmapped`]), with those of the input
/// that a chained command read before it (`carried`), as [`stage_unmapped`] charges a
/// store's.
pub(crate) fn stage_file_unmapped(
    o: &sparkles_owl::read::Ontology,
    rules: &Unmapped,
    unread: &Unmapped,
    carried: &Unmapped,
    work: &Working,
) -> Result<()> {
    let bytes = o
        .unmapped
        .iter()
        .map(|i| &o.triples[*i])
        .filter(|t| !is_rdfs_property(t))
        .chain(&rules.triples)
        .chain(&unread.triples)
        .chain(&carried.triples)
        .take(UNMAPPED_LISTED)
        .map(triple_copy_bytes)
        .fold(0u64, u64::saturating_add);
    work.lock().grow(bytes.saturating_mul(2))
}

/// A tracker of the memory a classification of a file charges, under the budget of
/// `opts`.
pub(crate) fn file_working(opts: &QueryOptions) -> Working {
    Arc::new(parking_lot::Mutex::new(
        crate::reasoning::memory::Memory::query(opts),
    ))
}

/// What one kept classification flight classifies, and under which options.
pub(super) struct KeptFlightRequest<'a> {
    pub(super) opened: &'a Opened,
    pub(super) req: &'a OntologyRequest,
    pub(super) assertions: bool,
    pub(super) el_only: bool,
    pub(super) opts: &'a QueryOptions,
    pub(super) kind: &'static str,
}

struct ClassifyRun<'a, 'd> {
    axioms: &'a [&'a AxiomKind],
    changes: Option<Changes<'a>>,
    par: Par,
    opts: &'a QueryOptions,
    request: &'a ClassifyRequest,
    dropped: Option<&'a mut Dropped<'d>>,
    unmapped: &'a dyn Fn() -> Unmapped,
    work: &'a Working,
    reused_credit: u64,
}

pub(super) struct SaturateRun<'a> {
    pub(super) axioms: &'a [&'a AxiomKind],
    pub(super) changes: Option<Changes<'a>>,
    pub(super) par: Par,
    pub(super) el_only: bool,
    pub(super) opts: &'a QueryOptions,
    pub(super) work: &'a Working,
    pub(super) reused_credit: u64,
}

/// Runs a classification on the threads of `par` under the options' deadline,
/// cancellation and memory budget, with the rules, the partial answer and the expansion
/// strategy that the request asks for.
///
/// The modules' pass ([`Classification::cover`]) runs after the saturation under the same
/// bounds, with the `dropped` axioms, and answers the one of them it reports as left out.
/// The triples that `unmapped` then counts are left out too.
fn run(
    k: &mut Saturation,
    input: ClassifyRun<'_, '_>,
) -> Result<(Classification, Option<Excluded>)> {
    let ClassifyRun {
        axioms,
        changes,
        par,
        opts,
        request: c,
        dropped,
        unmapped,
        work,
        reused_credit,
    } = input;
    bounded(par, opts, work, reused_credit, |limits| {
        let limits = Limits {
            el_only: c.el_only,
            partial: c.partial,
            expansion: c.expansion,
            coverage: !c.skip_coverage,
            cover_later: true,
            ..limits.clone()
        };
        let mut out = k.classify_with_credit(axioms, changes, &limits, reused_credit as usize)?;
        // Scanning unread assertions may discover the first unmapped triple.
        // Either that or a logical witness already opens every signature class.
        let witness = out.cover(axioms, &[], dropped)?;
        let missing = unmapped();
        if missing.count == 0 && witness.is_none() && !out.classification().stats.coverage_stopped {
            out.cover(axioms, k.excluded(), None)?;
        }
        out.leave_out_unmapped(missing)?;
        Ok((out.into_classification(), witness))
    })
}

/// Saturates without a taxonomy, under the bounds [`run`] sets.
pub(super) fn saturate(
    k: &mut Saturation,
    input: SaturateRun<'_>,
) -> Result<sparkles_owl::classify::Saturated> {
    let SaturateRun {
        axioms,
        changes,
        par,
        el_only,
        opts,
        work,
        reused_credit,
    } = input;
    bounded(par, opts, work, reused_credit, |limits| {
        let limits = Limits {
            el_only,
            ..limits.clone()
        };
        k.saturate_with_credit(axioms, changes, &limits, reused_credit as usize)
    })
}

/// Calls `f` on the threads of `par` with the limits of `opts`: its deadline,
/// cancellation and memory budget.
fn bounded<T>(
    par: Par,
    opts: &QueryOptions,
    memory: &Working,
    reused_credit: u64,
    f: impl FnOnce(&Limits) -> std::result::Result<T, sparkles_owl::classify::Error>,
) -> Result<T> {
    let cancel = opts.cancel.clone();
    let cancellation = opts.cancellation.clone();
    // The classifier reports growth of its admitted peak. Own that debit here so
    // success, refusal and unwind all restore the enclosing grant's live usage.
    let max_memory = {
        let memory = memory.lock();
        memory
            .remaining()
            .map(|remaining| remaining.saturating_add(reused_credit) as usize)
    };
    let memory = memory.clone();
    let pooled = opts.grant.is_some() || opts.pool.is_some();
    let limits = Limits {
        el_only: false,
        threads: par.threads(),
        deadline: opts.deadline,
        max_memory,
        cancelled: Some(Arc::new(move || {
            cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed))
                || cancellation.as_ref().is_some_and(|c| c.check().is_err())
        })),
        charge: (pooled || max_memory.is_some()).then(|| {
            Arc::new(move |bytes: usize| memory.lock().grow(bytes as u64).is_ok())
                as Arc<dyn Fn(usize) -> bool + Send + Sync>
        }),
        partial: false,
        expansion: Default::default(),
        ..Limits::default()
    };
    let out = f(&limits);
    drop(par);
    out.map_err(|e| match e {
        sparkles_owl::classify::Error::Cancelled => Error::Cancelled,
        sparkles_owl::classify::Error::Timeout => Error::Timeout,
        sparkles_owl::classify::Error::Incomplete(excluded) => {
            incomplete(sparkles_owl::classify::refusal(&excluded), &excluded)
        }
        sparkles_owl::classify::Error::Memory { limit, used } => {
            let over_budget = max_memory.is_some_and(|m| used > m);
            Error::BudgetExceeded(Budget {
                kind: if over_budget || !pooled {
                    BudgetKind::Memory
                } else {
                    BudgetKind::ServerMemory
                },
                limit: limit as u64,
                requested: used as u64,
            })
        }
    })
}

#[cfg(test)]
#[test]
fn retained_saturation_shrinks_to_its_current_size() {
    let dataset = crate::Dataset::memory();
    let ontology = dataset.ontology();
    let request = OntologyRequest::default();
    let snapshot = dataset.store().snapshot();
    let mut entry = CacheEntry::new(InputKey::of(&ontology, &request, &snapshot), false, false);
    let pool =
        sparkles_core::sparql::pool::QueryPool::with_retained_capacity(8 << 20, 4 << 20).unwrap();
    entry.retained_bytes = 1 << 20;
    assert!(entry.admit_retention(Some(&pool)));
    assert!(pool.domain_stats().retained_reserved >= 1 << 20);
    entry.retained_bytes = 0;
    assert!(entry.admit_retention(Some(&pool)));
    assert_eq!(pool.domain_stats().retained_reserved, 0);
}

pub mod conservativity;
mod external;
pub use external::{EXTERNAL_DL_ADDRESS_SPACE, EXTERNAL_DL_TMPFS};
mod justify;
