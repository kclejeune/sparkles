//! Automatic reasoning profile router (Phase 1): probes the snapshot's indexes over the
//! resolved input graphs and selects an executable [`Profile`] through a versioned,
//! ordered 5-row routing table.
//!
//! `ProfileRequest` keeps an unresolved `auto` selector separate from the resolved
//! executable [`Profile`], so unresolved `auto` can never reach [`Profile::text`].

use crate::budget::{Budget, Held};
use crate::inputs::{GraphRef, Inputs, Resolved};
use crate::qlrewrite::Tbox;
use crate::{Extras, INFERRED_GRAPH, Profile, UnknownProfile};
use oxrdf::{NamedNode, NamedOrBlankNode, Term, Triple};
use rustc_hash::FxHashSet;
use sparkles_core::id::{Id, PAYLOAD_MASK, Tag};
use sparkles_core::index::Perm;
use sparkles_core::store::{Chunk, Snapshot};
use sparkles_owl::model::AxiomKind;
use sparkles_owl::read::{Mode, ReadOptions};
use sparkles_owl::vocab as owl_vocab;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

/// Current version of the automatic profile router table.
pub const ROUTER_VERSION: u32 = 2;

/// Maximum number of diagnostic examples retained per category in [`RouteCoverage`].
const MAX_SAMPLES: usize = 20;

/// Estimated bytes held per collected structural triple while probing and parsing.
const STRUCTURAL_TRIPLE_BYTES: usize = 512;

/// Requested reasoning profile: either automatic selection for a snapshot or an explicit
/// executable [`Profile`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileRequest {
    Auto,
    Explicit(Profile),
}

impl ProfileRequest {
    pub fn name(&self) -> &str {
        match self {
            ProfileRequest::Auto => "auto",
            ProfileRequest::Explicit(p) => p.name(),
        }
    }

    /// The string form persisted in records and settings (`shacl-af` carries its options).
    pub fn persisted_name(&self) -> String {
        match self {
            ProfileRequest::Auto => "auto".to_string(),
            ProfileRequest::Explicit(Profile::ShaclAf(c)) => c.text(),
            ProfileRequest::Explicit(p) => p.name().to_string(),
        }
    }

    pub fn is_auto(&self) -> bool {
        matches!(self, ProfileRequest::Auto)
    }

    pub fn explicit(&self) -> Option<&Profile> {
        match self {
            ProfileRequest::Auto => None,
            ProfileRequest::Explicit(p) => Some(p),
        }
    }
}

impl Default for ProfileRequest {
    fn default() -> Self {
        ProfileRequest::Explicit(Profile::Rdfs)
    }
}

impl From<Profile> for ProfileRequest {
    fn from(profile: Profile) -> Self {
        ProfileRequest::Explicit(profile)
    }
}

impl fmt::Display for ProfileRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for ProfileRequest {
    type Err = UnknownProfile;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.trim().eq_ignore_ascii_case("auto") {
            return Ok(ProfileRequest::Auto);
        }
        s.parse::<Profile>().map(ProfileRequest::Explicit)
    }
}

/// Execution intent supplied to the router.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteIntent {
    /// Materializing inferences into [`INFERRED_GRAPH`].
    Materialize,
    /// Answering a query without materializing.
    QueryOnly {
        /// Whether `reasoning=auto` allows reading a fresh matching materialization.
        allow_materialized: bool,
        /// Resolved profile of an existing fresh matching materialization, when one exists
        /// and is readable by the caller.
        fresh_materialized_profile: Option<Profile>,
    },
}

/// Options controlling automatic profile resolution.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RouteOptions {
    /// Optional ceiling bounding upward profile promotion on materialization reruns
    /// (for example, keeping automatic scheduled reruns at or below the previous resolved
    /// profile). Demotion is never blocked.
    pub promotion_ceiling: Option<Profile>,
}

/// Which row of the ordered 5-row routing table matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteRow {
    /// Row 1: Query-only OWL 2 QL rewriting (or fresh matching materialization for `QL ∩ RL`).
    OwlQl,
    /// Row 2: Validated OWL axioms outside the RL envelope (Phase 1 resolves to `owl-rl`
    /// with explicit outside-RL coverage disclosure).
    OwlDlAsRl,
    /// Row 3: OWL 2 RL vocabulary, declarations, characteristics, equality/difference, or
    /// attempted OWL expressions.
    OwlRl,
    /// Row 4: Full RDFS vocabulary beyond the simple subset (excluding neutral annotations).
    Rdfs,
    /// Row 5: Empty input, ordinary ABox triples, `rdf:type`, neutral annotations/headers,
    /// or only simple RDFS schema over user vocabulary.
    RdfsSimple,
}

impl RouteRow {
    pub fn number(self) -> u8 {
        match self {
            RouteRow::OwlQl => 1,
            RouteRow::OwlDlAsRl => 2,
            RouteRow::OwlRl => 3,
            RouteRow::Rdfs => 4,
            RouteRow::RdfsSimple => 5,
        }
    }
}

/// Exact coverage counts and capped canonical diagnostic samples collected during routing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RouteCoverage {
    pub owl_axioms: usize,
    pub outside_rl_axioms: usize,
    pub outside_ql_axioms: usize,
    pub ql_unused_axioms: usize,
    pub unmapped_triples: usize,
    pub untyped_triples: usize,
    pub parse_errors: usize,
    pub has_same_as: bool,
    pub has_different_from: bool,
    pub has_anon_class_assertion: bool,
    pub has_unresolved_imports: bool,
    pub has_full_rdfs_trigger: bool,
    pub full_rdfs_shadowed: bool,
    pub outside_rl_samples: Vec<String>,
    pub malformed_samples: Vec<String>,
}

/// Outcome of routing a [`ProfileRequest`] against one snapshot and resolved input set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteDecision {
    pub requested_profile: String,
    pub resolved_profile: Profile,
    pub router_version: u32,
    pub matched_row: RouteRow,
    pub route_reasons: Vec<String>,
    pub source_commit: u64,
    pub coverage: RouteCoverage,
    pub warnings: Vec<String>,
}

/// The FNV hash of what is written to it.
struct FnvWriter(u64);

impl std::io::Write for FnvWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = crate::maintain::fnv(bytes, self.0);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Deterministic 64-bit hex digest of the effective resolved program, extras, and input policy.
pub fn effective_program_digest(profile: &Profile, extras: &Extras, inputs: &Inputs) -> String {
    use crate::maintain::{FNV_START, fnv};
    let mut h = fnv(b"sparkles-reasoner effective-program 1\0", FNV_START);
    let r = crate::rules_digest(profile, extras);
    h = fnv(&r.to_le_bytes(), h);
    h = fnv(b"\0data\0", h);
    let mut data: Vec<&str> = inputs.data_graphs.iter().map(GraphRef::as_str).collect();
    data.sort_unstable();
    data.dedup();
    for g in data {
        h = fnv(g.as_bytes(), h);
        h = fnv(b"\0", h);
    }
    h = fnv(b"onto\0", h);
    let mut onto: Vec<&str> = inputs
        .ontology_graphs
        .iter()
        .map(GraphRef::as_str)
        .collect();
    onto.sort_unstable();
    onto.dedup();
    for g in onto {
        h = fnv(g.as_bytes(), h);
        h = fnv(b"\0", h);
    }
    h = fnv(b"imports\0", h);
    let imports_str = match inputs.imports {
        crate::inputs::ImportMode::None => "none",
        crate::inputs::ImportMode::Dataset => "dataset",
        crate::inputs::ImportMode::Fetch => "fetch",
    };
    h = fnv(imports_str.as_bytes(), h);
    h = fnv(b"\0locmap\0", h);
    // hashed as it is written, since a mapping can be large
    let mut json = FnvWriter(h);
    if serde_json::to_writer(&mut json, &inputs.location_mapping).is_ok() {
        h = json.0;
    }
    format!("{h:016x}")
}

/// Rank of a built-in rule profile for materialization promotion ceilings.
fn materialization_rank(profile: &Profile) -> Option<u8> {
    match profile {
        Profile::RdfsSimple => Some(1),
        Profile::Rdfs => Some(2),
        Profile::OwlRl => Some(3),
        Profile::OwlRlReflexive | Profile::OwlQl | Profile::Rules(_) | Profile::ShaclAf(_) => None,
    }
}

/// Resolve a [`ProfileRequest`] against `snap` and `resolved` input graphs for `intent`.
///
/// For explicit requests, returns immediately without probing. For `Auto`, probes the
/// snapshot's `Perm::Pos` index over the resolved graphs (excluding [`INFERRED_GRAPH`]),
/// charging memory against `budget` and polling `stop` every 32 steps.
#[allow(clippy::too_many_arguments)]
pub(crate) fn route_request(
    snap: &Snapshot,
    resolved: &Resolved,
    graphs: &[Id],
    request: &ProfileRequest,
    intent: RouteIntent,
    opts: &RouteOptions,
    budget: &Arc<Budget>,
    stop: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<RouteDecision> {
    match request {
        ProfileRequest::Explicit(profile) => {
            let matched_row = match profile {
                Profile::OwlQl => RouteRow::OwlQl,
                Profile::OwlRl | Profile::OwlRlReflexive => RouteRow::OwlRl,
                Profile::Rdfs => RouteRow::Rdfs,
                Profile::RdfsSimple => RouteRow::RdfsSimple,
                Profile::Rules(_) | Profile::ShaclAf(_) => RouteRow::RdfsSimple,
            };
            Ok(RouteDecision {
                requested_profile: request.persisted_name(),
                resolved_profile: profile.clone(),
                router_version: ROUTER_VERSION,
                matched_row,
                route_reasons: vec!["explicit-profile".to_string()],
                source_commit: snap.commit,
                coverage: RouteCoverage::default(),
                warnings: Vec::new(),
            })
        }
        ProfileRequest::Auto => route_auto(
            snap,
            resolved.imports.iter().any(|imp| imp.graph.is_none()),
            graphs,
            intent,
            opts,
            budget,
            stop,
        ),
    }
}

/// Convenience wrapper for callers without a custom [`Budget`], creating a bounded budget
/// from `max_memory` and `memory_parent`.
#[allow(clippy::too_many_arguments)]
pub fn route_request_with_memory(
    snap: &Snapshot,
    resolved: &Resolved,
    graphs: &[Id],
    request: &ProfileRequest,
    intent: RouteIntent,
    opts: &RouteOptions,
    max_memory: Option<usize>,
    memory_parent: Option<crate::ParentHandle>,
    stop: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<RouteDecision> {
    let budget = Budget::with_parent(max_memory, memory_parent);
    route_request(snap, resolved, graphs, request, intent, opts, &budget, stop)
}

// ------------------------------------------------------------------ vocabulary tables --

const RDF_SUBJECT: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#subject";
const RDF_PREDICATE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#predicate";
const RDF_OBJECT: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#object";
const RDF_VALUE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#value";
const RDF_STATEMENT: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#Statement";
const RDF_SEQ: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#Seq";
const RDF_BAG: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#Bag";
const RDF_ALT: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#Alt";
const RDF_HTML: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#HTML";

const RDFS_RESOURCE: &str = "http://www.w3.org/2000/01/rdf-schema#Resource";
const RDFS_CONTAINER: &str = "http://www.w3.org/2000/01/rdf-schema#Container";
const RDFS_CONTAINER_MEMBERSHIP_PROPERTY: &str =
    "http://www.w3.org/2000/01/rdf-schema#ContainerMembershipProperty";
const RDFS_MEMBER: &str = "http://www.w3.org/2000/01/rdf-schema#member";

/// Full-RDFS predicates beyond the 4 simple predicates and neutral RDFS annotations
/// (`rdfs:label`, `rdfs:comment`, `rdfs:seeAlso`, `rdfs:isDefinedBy`).
/// Note: `rdf:first` and `rdf:rest` are collected with `STRUCTURAL_PREDICATES` and
/// handled separately so lists consumed by OWL axioms do not shadow full-RDFS.
/// Unbounded `rdf:_n` predicates are intentionally omitted (Fable steer #4).
const EXTRA_FULL_RDFS_PREDICATES: [&str; 5] = [
    RDF_SUBJECT,
    RDF_PREDICATE,
    RDF_OBJECT,
    RDF_VALUE,
    RDFS_MEMBER,
];

/// Full-RDFS `rdf:type` objects not already listed in [`owl_vocab::STRUCTURAL_TYPES`].
const EXTRA_FULL_RDFS_TYPES: [&str; 11] = [
    RDFS_RESOURCE,
    owl_vocab::RDFS_LITERAL,
    RDFS_CONTAINER,
    RDFS_CONTAINER_MEMBERSHIP_PROPERTY,
    RDF_SEQ,
    RDF_BAG,
    RDF_ALT,
    RDF_STATEMENT,
    owl_vocab::RDF_XML_LITERAL,
    owl_vocab::RDF_LANG_STRING,
    RDF_HTML,
];

/// All full-RDFS `rdf:type` objects (those in `STRUCTURAL_TYPES` plus `EXTRA_FULL_RDFS_TYPES`).
fn is_full_rdfs_type(iri: &str) -> bool {
    matches!(
        iri,
        owl_vocab::RDF_PROPERTY
            | owl_vocab::RDFS_CLASS
            | owl_vocab::RDFS_DATATYPE
            | owl_vocab::RDF_LIST
            | RDFS_RESOURCE
            | owl_vocab::RDFS_LITERAL
            | RDFS_CONTAINER
            | RDFS_CONTAINER_MEMBERSHIP_PROPERTY
            | RDF_SEQ
            | RDF_BAG
            | RDF_ALT
            | RDF_STATEMENT
            | owl_vocab::RDF_XML_LITERAL
            | owl_vocab::RDF_LANG_STRING
            | RDF_HTML
    )
}

/// Reserved RDF/RDFS vocabulary terms that, when used as schema operands of
/// `rdfs:subClassOf`, `rdfs:subPropertyOf`, `rdfs:domain`, or `rdfs:range`, trigger full RDFS.
fn is_full_rdfs_schema_operand(iri: &str) -> bool {
    is_full_rdfs_type(iri)
        || matches!(
            iri,
            RDFS_MEMBER
                | owl_vocab::RDF_TYPE
                | owl_vocab::RDFS_SUB_CLASS_OF
                | owl_vocab::RDFS_SUB_PROPERTY_OF
                | owl_vocab::RDFS_DOMAIN
                | owl_vocab::RDFS_RANGE
                | owl_vocab::RDF_FIRST
                | owl_vocab::RDF_REST
                | owl_vocab::RDF_NIL
                | RDF_SUBJECT
                | RDF_PREDICATE
                | RDF_OBJECT
                | RDF_VALUE
        )
}

/// OWL logical predicates (excludes neutral ontology header/import/annotation metadata).
fn is_owl_logical_predicate(iri: &str) -> bool {
    owl_vocab::FACETS.contains(&iri)
        || matches!(
            iri,
            owl_vocab::OWL_INTERSECTION_OF
                | owl_vocab::OWL_UNION_OF
                | owl_vocab::OWL_COMPLEMENT_OF
                | owl_vocab::OWL_DATATYPE_COMPLEMENT_OF
                | owl_vocab::OWL_ONE_OF
                | owl_vocab::OWL_ON_DATATYPE
                | owl_vocab::OWL_WITH_RESTRICTIONS
                | owl_vocab::OWL_INVERSE_OF
                | owl_vocab::OWL_ON_PROPERTY
                | owl_vocab::OWL_ON_PROPERTIES
                | owl_vocab::OWL_SOME_VALUES_FROM
                | owl_vocab::OWL_ALL_VALUES_FROM
                | owl_vocab::OWL_HAS_VALUE
                | owl_vocab::OWL_HAS_SELF
                | owl_vocab::OWL_MIN_CARDINALITY
                | owl_vocab::OWL_MAX_CARDINALITY
                | owl_vocab::OWL_CARDINALITY
                | owl_vocab::OWL_MIN_QUALIFIED_CARDINALITY
                | owl_vocab::OWL_MAX_QUALIFIED_CARDINALITY
                | owl_vocab::OWL_QUALIFIED_CARDINALITY
                | owl_vocab::OWL_ON_CLASS
                | owl_vocab::OWL_ON_DATA_RANGE
                | owl_vocab::OWL_EQUIVALENT_CLASS
                | owl_vocab::OWL_DISJOINT_WITH
                | owl_vocab::OWL_MEMBERS
                | owl_vocab::OWL_DISJOINT_UNION_OF
                | owl_vocab::OWL_PROPERTY_CHAIN_AXIOM
                | owl_vocab::OWL_EQUIVALENT_PROPERTY
                | owl_vocab::OWL_PROPERTY_DISJOINT_WITH
                | owl_vocab::OWL_HAS_KEY
                | owl_vocab::OWL_DISTINCT_MEMBERS
                | owl_vocab::OWL_SOURCE_INDIVIDUAL
                | owl_vocab::OWL_ASSERTION_PROPERTY
                | owl_vocab::OWL_TARGET_INDIVIDUAL
                | owl_vocab::OWL_TARGET_VALUE
                | owl_vocab::OWL_SAME_AS
                | owl_vocab::OWL_DIFFERENT_FROM
        )
}

/// OWL entity/characteristic declaration `rdf:type` objects.
fn is_owl_declaration_or_characteristic_type(iri: &str) -> bool {
    matches!(
        iri,
        owl_vocab::OWL_CLASS
            | owl_vocab::OWL_OBJECT_PROPERTY
            | owl_vocab::OWL_DATATYPE_PROPERTY
            | owl_vocab::OWL_NAMED_INDIVIDUAL
            | owl_vocab::OWL_DEPRECATED_CLASS
            | owl_vocab::OWL_DEPRECATED_PROPERTY
            | owl_vocab::OWL_FUNCTIONAL_PROPERTY
            | owl_vocab::OWL_INVERSE_FUNCTIONAL_PROPERTY
            | owl_vocab::OWL_REFLEXIVE_PROPERTY
            | owl_vocab::OWL_IRREFLEXIVE_PROPERTY
            | owl_vocab::OWL_SYMMETRIC_PROPERTY
            | owl_vocab::OWL_ASYMMETRIC_PROPERTY
            | owl_vocab::OWL_TRANSITIVE_PROPERTY
    )
}

/// OWL expression/structure `rdf:type` objects (excludes neutral `owl:Ontology`,
/// `owl:OntologyProperty`, `owl:AnnotationProperty`, `owl:Annotation`, `owl:Axiom`).
fn is_owl_structure_type(iri: &str) -> bool {
    matches!(
        iri,
        owl_vocab::OWL_RESTRICTION
            | owl_vocab::OWL_DATA_RANGE
            | owl_vocab::OWL_ALL_DISJOINT_CLASSES
            | owl_vocab::OWL_ALL_DISJOINT_PROPERTIES
            | owl_vocab::OWL_ALL_DIFFERENT
            | owl_vocab::OWL_NEGATIVE_PROPERTY_ASSERTION
    )
}

/// Built-in OWL logical classes and properties that trigger OWL when used in a logical position.
fn is_owl_builtin_logical_term(iri: &str) -> bool {
    matches!(
        iri,
        owl_vocab::OWL_THING
            | owl_vocab::OWL_NOTHING
            | owl_vocab::OWL_TOP_OBJECT_PROPERTY
            | owl_vocab::OWL_BOTTOM_OBJECT_PROPERTY
            | owl_vocab::OWL_TOP_DATA_PROPERTY
            | owl_vocab::OWL_BOTTOM_DATA_PROPERTY
    )
}

fn is_simple_rdfs_predicate(iri: &str) -> bool {
    matches!(
        iri,
        owl_vocab::RDFS_SUB_CLASS_OF
            | owl_vocab::RDFS_SUB_PROPERTY_OF
            | owl_vocab::RDFS_DOMAIN
            | owl_vocab::RDFS_RANGE
    )
}

// ------------------------------------------------------------------ probing & routing --

/// Check whether at least one quad matching `prefix` on `Perm::Pos` exists in `graphs`.
fn probe_exists(
    snap: &Snapshot,
    graphs: &FxHashSet<Id>,
    prefix: &[u64],
    steps: &mut usize,
    stop: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    let mut found = false;
    let mut stop_err: Option<anyhow::Error> = None;
    snap.scan(Perm::Pos, prefix, |chunk| {
        let mut visit = |k: [u64; 4]| -> bool {
            *steps += 1;
            if (*steps & 31) == 0
                && let Err(e) = stop()
            {
                stop_err = Some(e);
                return false;
            }
            let q = Perm::Pos.to_quad(&k);
            if graphs.contains(&q[3]) {
                found = true;
                return false;
            }
            true
        };
        Ok(match chunk {
            Chunk::Block(b, s, e) => (s..e).all(|i| visit(b.key(i))),
            Chunk::Row(k) => visit(k),
        })
    })?;
    if let Some(e) = stop_err {
        return Err(e);
    }
    Ok(found)
}

/// Existence probe over a closed key range `[lo, hi]` on `Perm::Pos`, polling `stop`
/// every 32 steps.
fn probe_exists_between(
    snap: &Snapshot,
    graphs: &FxHashSet<Id>,
    lo: [u64; 4],
    hi: [u64; 4],
    steps: &mut usize,
    stop: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    let mut found = false;
    let mut stop_err: Option<anyhow::Error> = None;
    snap.scan_between(Perm::Pos, lo, hi, |chunk| {
        let mut visit = |k: [u64; 4]| -> bool {
            *steps = steps.wrapping_add(1);
            if (*steps & 31) == 0
                && let Err(e) = stop()
            {
                stop_err = Some(e);
                return false;
            }
            let q = Perm::Pos.to_quad(&k);
            if graphs.contains(&q[3]) {
                found = true;
                return false;
            }
            true
        };
        Ok(match chunk {
            Chunk::Block(b, s, e) => (s..e).all(|i| visit(b.key(i))),
            Chunk::Row(k) => visit(k),
        })
    })?;
    if let Some(e) = stop_err {
        return Err(e);
    }
    Ok(found)
}

/// In-place heapsort polling `stop` every 32 comparisons.
pub(crate) fn polled_heapsort_by<T, E>(
    slice: &mut [T],
    steps: &mut usize,
    stop: &dyn Fn() -> Result<(), E>,
    mut cmp: impl FnMut(&T, &T) -> std::cmp::Ordering,
) -> Result<(), E> {
    let n = slice.len();
    if n <= 1 {
        return Ok(());
    }
    fn sift_down<T, E>(
        slice: &mut [T],
        mut root: usize,
        end: usize,
        steps: &mut usize,
        stop: &dyn Fn() -> Result<(), E>,
        cmp: &mut impl FnMut(&T, &T) -> std::cmp::Ordering,
    ) -> Result<(), E> {
        loop {
            let left = 2 * root + 1;
            if left >= end {
                break;
            }
            *steps = steps.wrapping_add(1);
            if (*steps & 31) == 0 {
                stop()?;
            }
            let mut largest = root;
            if cmp(&slice[left], &slice[largest]).is_gt() {
                largest = left;
            }
            let right = left + 1;
            if right < end {
                *steps = steps.wrapping_add(1);
                if (*steps & 31) == 0 {
                    stop()?;
                }
                if cmp(&slice[right], &slice[largest]).is_gt() {
                    largest = right;
                }
            }
            if largest == root {
                break;
            }
            slice.swap(root, largest);
            root = largest;
        }
        Ok(())
    }
    for start in (0..n / 2).rev() {
        sift_down(slice, start, n, steps, stop, &mut cmp)?;
    }
    for end in (1..n).rev() {
        slice.swap(0, end);
        sift_down(slice, 0, end, steps, stop, &mut cmp)?;
    }
    Ok(())
}

/// In-place dedup of a sorted `Vec<T>`, polling `stop` every 32 steps.
pub(crate) fn polled_dedup<T: PartialEq, E>(
    vec: &mut Vec<T>,
    steps: &mut usize,
    stop: &dyn Fn() -> Result<(), E>,
) -> Result<(), E> {
    if vec.len() <= 1 {
        return Ok(());
    }
    let mut write = 1usize;
    for read in 1..vec.len() {
        *steps = steps.wrapping_add(1);
        if (*steps & 31) == 0 {
            stop()?;
        }
        if vec[read] != vec[write - 1] {
            if write != read {
                vec.swap(write, read);
            }
            write += 1;
        }
    }
    vec.truncate(write);
    Ok(())
}

/// Insert `sample` into a lexicographically bounded set of at most `MAX_SAMPLES` unique
/// strings, charging memory admission on growth.
fn push_bounded_sample(
    set: &mut BTreeSet<String>,
    sample: String,
    held: &mut Held,
) -> anyhow::Result<()> {
    if set.contains(&sample) {
        return Ok(());
    }
    if set.len() < MAX_SAMPLES {
        held.try_grow(sample.len().saturating_add(48))?;
        set.insert(sample);
    } else if let Some(last) = set.last()
        && sample < *last
    {
        let extra = sample.len().saturating_sub(last.len());
        if extra > 0 {
            held.try_grow(extra)?;
        }
        set.pop_last();
        set.insert(sample);
    }
    Ok(())
}

/// Keep the reasoner's typed failure when a core decoder callback refuses.
pub(crate) fn decode_term_admitted(
    snap: &Snapshot,
    id: Id,
    copies: usize,
    held: &mut Held,
    stop: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<Option<Term>> {
    if id.is_inline() || id.tag() == Tag::BNode {
        stop()?;
        // Inline IDs have no vocabulary key to size their decoding.
        let peak = sparkles_core::id::inline_decode_peak_bytes(id.tag());
        let mut admission = Held::try_new_exact(held.budget(), peak)?;
        let term = snap.term(id);
        let retained = match &term {
            // The inline decoder tightens the lexical string before attaching the datatype.
            Some(Term::Literal(l)) => l.value().len() + l.datatype().as_str().len(),
            // Stored labels are inline in oxrdf. A named label can keep its formatting buffer.
            Some(Term::BlankNode(b)) if b.as_ref().unique_id().is_none() => peak,
            _ => 0,
        };
        admission.try_set(retained.saturating_mul(copies))?;
        held.try_merge(&mut admission)?;
        return Ok(term);
    }

    let scratch = std::cell::RefCell::new(Held::new(held.budget()));
    let failure = std::cell::RefCell::new(None);
    let refuse = |error: anyhow::Error| {
        *failure.borrow_mut() = Some(error);
        sparkles_core::Error::Cancelled
    };
    let term = snap.term_controlled_owned(
        id,
        &mut |old, new| {
            scratch
                .borrow_mut()
                .try_set(old.saturating_add(new))
                .map_err(|e| refuse(e.into()))
        },
        &mut |cap| {
            scratch
                .borrow_mut()
                .try_set(cap)
                .map_err(|e| refuse(e.into()))
        },
        &mut |_, len| {
            // Graph labels are moved once. Structural payloads also have a
            // deduplication copy. A nested triple needs a box and the decoder's
            // three temporary terms for each level (at least six encoded bytes).
            let mut bytes = len.saturating_mul(copies);
            if snap.term_kind(id) == sparkles_core::store::TermKind::Triple {
                let per_level = size_of::<Triple>() * copies + 3 * size_of::<Term>();
                bytes = bytes.saturating_add((len / 6).saturating_mul(per_level));
            }
            held.try_grow(bytes).map_err(|e| refuse(e.into()))
        },
        &mut || stop().map_err(refuse),
    );
    if let Some(error) = failure.into_inner() {
        return Err(error);
    }
    Ok(term?)
}

/// Read the OWL terminology while keeping the parser's allocation credit with the caller.
pub(crate) fn read_ontology_admitted(
    triples: Vec<Triple>,
    graph_of: Vec<u32>,
    primary: &[u32],
    opts: ReadOptions,
    held: &mut Held,
    stop: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<sparkles_owl::read::Ontology> {
    stop()?;
    let held = std::cell::RefCell::new(held);
    let failure = std::cell::RefCell::new(None);
    let steps = std::cell::Cell::new(0usize);
    let admit = |bytes| {
        if failure.borrow().is_some() {
            return false;
        }
        let n = steps.get().wrapping_add(1);
        steps.set(n);
        let result = if n.is_multiple_of(32) { stop() } else { Ok(()) };
        let result = result.and_then(|()| {
            if bytes > 0 {
                held.borrow_mut().try_grow(bytes)?;
            }
            Ok(())
        });
        if let Err(error) = result {
            failure.replace(Some(error));
            return false;
        }
        true
    };
    match sparkles_owl::read::read_admitted(triples, graph_of, primary, opts, &admit) {
        Some(ontology) => {
            stop()?;
            Ok(ontology)
        }
        None => Err(failure
            .into_inner()
            .unwrap_or_else(|| anyhow::anyhow!("OWL terminology parsing aborted by budget"))),
    }
}

/// Resolve and route a provider read in one budget.
#[doc(hidden)]
pub fn route_session(
    req: &sparkles_core::sparql::reasoning::SessionRead,
    inputs: &Inputs,
    intent: RouteIntent,
    parent: Option<crate::ParentHandle>,
    stop: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<RouteDecision> {
    let budget = Budget::with_parent(
        req.max_memory.map(|n| n.min(usize::MAX as u64) as usize),
        parent,
    );
    let mut check = stop;
    let graphs = crate::inputs::resolve_read_inputs(
        &req.snap,
        inputs,
        req.readable.as_ref(),
        None,
        &budget,
        &mut check,
    )?;
    route_auto(
        &req.snap,
        graphs.unresolved,
        &graphs.ids,
        intent,
        &RouteOptions::default(),
        &budget,
        stop,
    )
}

/// Probe the snapshot's indexes and run the 5-row routing table.
fn route_auto(
    snap: &Snapshot,
    has_unresolved_imports: bool,
    graphs: &[Id],
    intent: RouteIntent,
    opts: &RouteOptions,
    budget: &Arc<Budget>,
    stop: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<RouteDecision> {
    stop()?;
    let mut held = Held::new(budget);
    let mut steps: usize = 0;

    let inferred_id = snap.lookup_iri(INFERRED_GRAPH);
    // Admit the graph set, canonical labels vector and index map before allocation.
    held.try_grow(graphs.len().saturating_mul(192))?;
    let mut graph_set: FxHashSet<Id> = FxHashSet::default();
    let mut canonical_graphs = Vec::with_capacity(graphs.len());
    for &g in graphs {
        steps = steps.wrapping_add(1);
        if (steps & 31) == 0 {
            stop()?;
        }
        if Some(g) == inferred_id {
            continue;
        }
        if graph_set.insert(g) {
            let label = if g == Id::DEFAULT_GRAPH {
                "default".to_string()
            } else {
                match decode_term_admitted(snap, g, 1, &mut held, stop)? {
                    Some(Term::NamedNode(n)) => n.into_string(),
                    _ => format!("graph:{}", g.0),
                }
            };
            canonical_graphs.push((label, g));
        }
    }
    // Canonical graph numbering keeps origins invariant to quad insertion order.
    polled_heapsort_by(&mut canonical_graphs, &mut steps, stop, |a, b| a.cmp(b))?;
    let mut graph_idx_by_id: BTreeMap<Id, u32> = BTreeMap::new();
    for (idx, (_, id)) in canonical_graphs.iter().enumerate() {
        steps = steps.wrapping_add(1);
        if (steps & 31) == 0 {
            stop()?;
        }
        graph_idx_by_id.insert(*id, idx as u32);
    }

    // 1. Existence probes (1-match seeks) for equality/difference & extra full-RDFS terms.
    let has_same_as = match snap.lookup_iri(owl_vocab::OWL_SAME_AS) {
        Some(id) => probe_exists(snap, &graph_set, &[id.0], &mut steps, stop)?,
        None => false,
    };
    let has_different_from = match snap.lookup_iri(owl_vocab::OWL_DIFFERENT_FROM) {
        Some(id) => probe_exists(snap, &graph_set, &[id.0], &mut steps, stop)?,
        None => false,
    };

    let mut has_full_rdfs_predicate = false;
    for p in EXTRA_FULL_RDFS_PREDICATES {
        steps += 1;
        if (steps & 31) == 0 {
            stop()?;
        }
        if let Some(id) = snap.lookup_iri(p)
            && probe_exists(snap, &graph_set, &[id.0], &mut steps, stop)?
        {
            has_full_rdfs_predicate = true;
            break;
        }
    }

    let rdf_type_id = snap.lookup_iri(owl_vocab::RDF_TYPE);
    let has_swrl = match (rdf_type_id, snap.lookup_iri(owl_vocab::SWRL_IMP)) {
        (Some(ty), Some(imp)) => probe_exists(snap, &graph_set, &[ty.0, imp.0], &mut steps, stop)?,
        _ => false,
    };
    let mut has_full_rdfs_type = false;
    if let Some(ty) = rdf_type_id {
        for c in EXTRA_FULL_RDFS_TYPES {
            steps += 1;
            if (steps & 31) == 0 {
                stop()?;
            }
            if let Some(cid) = snap.lookup_iri(c)
                && probe_exists(snap, &graph_set, &[ty.0, cid.0], &mut steps, stop)?
            {
                has_full_rdfs_type = true;
                break;
            }
        }
    }

    // 2. Collect structural triples via Perm::Pos prefix seeks, charging memory and
    // polling cancellation every 32 steps.
    let mut quad_held = Held::new(budget);
    let mut raw_quads: Vec<[Id; 4]> = Vec::new();
    let mut seen_quads: FxHashSet<[Id; 4]> = FxHashSet::default();

    let collect_prefix = |prefix: &[u64],
                          raw_quads: &mut Vec<[Id; 4]>,
                          seen_quads: &mut FxHashSet<[Id; 4]>,
                          steps: &mut usize,
                          held: &mut Held|
     -> anyhow::Result<()> {
        let mut err: Option<anyhow::Error> = None;
        snap.scan(Perm::Pos, prefix, |chunk| {
            let mut visit = |k: [u64; 4]| -> bool {
                *steps = steps.wrapping_add(1);
                if (*steps & 31) == 0
                    && let Err(e) = stop()
                {
                    err = Some(e);
                    return false;
                }
                let q = Perm::Pos.to_quad(&k);
                if !graph_set.contains(&q[3]) {
                    return true;
                }
                if !seen_quads.contains(&q) {
                    if let Err(e) = held.try_grow(STRUCTURAL_TRIPLE_BYTES) {
                        err = Some(e.into());
                        return false;
                    }
                    seen_quads.insert(q);
                    raw_quads.push(q);
                }
                true
            };
            Ok(match chunk {
                Chunk::Block(b, s, e) => (s..e).all(|i| visit(b.key(i))),
                Chunk::Row(k) => visit(k),
            })
        })?;
        if let Some(e) = err {
            return Err(e);
        }
        Ok(())
    };

    for p in owl_vocab::STRUCTURAL_PREDICATES
        .iter()
        .chain(owl_vocab::FACETS.iter())
    {
        if let Some(id) = snap.lookup_iri(p) {
            collect_prefix(
                &[id.0],
                &mut raw_quads,
                &mut seen_quads,
                &mut steps,
                &mut quad_held,
            )?;
        }
    }
    let mut has_anon_class_assertion = false;
    if let Some(ty) = rdf_type_id {
        for c in owl_vocab::STRUCTURAL_TYPES {
            if let Some(cid) = snap.lookup_iri(c) {
                collect_prefix(
                    &[ty.0, cid.0],
                    &mut raw_quads,
                    &mut seen_quads,
                    &mut steps,
                    &mut quad_held,
                )?;
            }
        }
        for c in [owl_vocab::OWL_THING, owl_vocab::OWL_NOTHING] {
            if let Some(cid) = snap.lookup_iri(c) {
                collect_prefix(
                    &[ty.0, cid.0],
                    &mut raw_quads,
                    &mut seen_quads,
                    &mut steps,
                    &mut quad_held,
                )?;
            }
        }
        // Class assertions whose class is an anonymous class expression (`x rdf:type _:b`)
        // anchored by structural blank nodes collected above.
        let mut bnodes: BTreeSet<Id> = BTreeSet::new();
        for q in &raw_quads {
            steps = steps.wrapping_add(1);
            if (steps & 31) == 0 {
                stop()?;
            }
            if q[0].tag() == Tag::BNode && !bnodes.contains(&q[0]) {
                quad_held.try_grow(32)?;
                bnodes.insert(q[0]);
            }
        }
        for b in bnodes {
            collect_prefix(
                &[ty.0, b.0],
                &mut raw_quads,
                &mut seen_quads,
                &mut steps,
                &mut quad_held,
            )?;
        }
        // Also probe for any standalone anonymous class assertion (`x rdf:type _:c`)
        // whose blank node was not previously encountered as a structural subject.
        let bnode_lo = [ty.0, Id::new(Tag::BNode, 0).0, 0, 0];
        let bnode_hi = [
            ty.0,
            Id::new(Tag::BNode, PAYLOAD_MASK).0,
            u64::MAX,
            u64::MAX,
        ];
        if probe_exists_between(snap, &graph_set, bnode_lo, bnode_hi, &mut steps, stop)? {
            has_anon_class_assertion = true;
        }
    }
    stop()?;

    // 3. Decode collected structural triples and classify triggers.
    let mut has_owl_schema_predicate = false;
    let mut has_owl_decl_or_char = false;
    let mut has_owl_structure = false;
    let mut has_owl_builtin_logical = false;
    let mut has_full_rdfs_schema_operand = false;
    let mut has_rdf_list_triple = false;
    let mut has_simple_rdfs_schema = false;

    // Pre-admit decoded triple buffer before allocating.
    held.try_grow(
        raw_quads
            .len()
            .saturating_mul(std::mem::size_of::<(u32, Triple, String)>().saturating_add(128)),
    )?;
    let mut decoded: Vec<(u32, Triple, String)> = Vec::with_capacity(raw_quads.len());
    for (i, q) in raw_quads.iter().enumerate() {
        if (i & 31) == 31 {
            stop()?;
        }
        let Some(&gidx) = graph_idx_by_id.get(&q[3]) else {
            continue;
        };
        let (Some(s), Some(Term::NamedNode(p)), Some(o)) = (
            decode_term_admitted(snap, q[0], 2, &mut held, stop)?,
            decode_term_admitted(snap, q[1], 2, &mut held, stop)?,
            decode_term_admitted(snap, q[2], 2, &mut held, stop)?,
        ) else {
            continue;
        };
        let subj = match s {
            Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
            Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
            _ => continue,
        };
        let p_str = p.as_str();
        if is_owl_logical_predicate(p_str) {
            has_owl_schema_predicate = true;
        }
        if matches!(p_str, owl_vocab::RDF_FIRST | owl_vocab::RDF_REST) {
            has_rdf_list_triple = true;
        }
        if p_str == owl_vocab::RDF_TYPE {
            match &o {
                Term::NamedNode(c) => {
                    let c_str = c.as_str();
                    if is_owl_declaration_or_characteristic_type(c_str) {
                        has_owl_decl_or_char = true;
                    } else if is_owl_structure_type(c_str) {
                        has_owl_structure = true;
                    } else if is_owl_builtin_logical_term(c_str) {
                        has_owl_builtin_logical = true;
                    }
                    if is_full_rdfs_type(c_str) {
                        has_full_rdfs_type = true;
                    }
                }
                Term::BlankNode(_) => {
                    has_anon_class_assertion = true;
                    has_owl_structure = true;
                }
                _ => {}
            }
        } else if is_simple_rdfs_predicate(p_str) {
            has_simple_rdfs_schema = true;
            if let NamedOrBlankNode::NamedNode(sn) = &subj {
                if is_owl_builtin_logical_term(sn.as_str()) {
                    has_owl_builtin_logical = true;
                } else if is_full_rdfs_schema_operand(sn.as_str()) {
                    has_full_rdfs_schema_operand = true;
                }
            }
            if let Term::NamedNode(on) = &o {
                if is_owl_builtin_logical_term(on.as_str()) {
                    has_owl_builtin_logical = true;
                } else if is_full_rdfs_schema_operand(on.as_str()) {
                    has_full_rdfs_schema_operand = true;
                }
            }
        }
        // Keep the exact lexical order of the original display keys. Render
        // once after admission, so comparisons only borrow strings.
        let mut render = |args: fmt::Arguments<'_>| -> anyhow::Result<String> {
            let bytes = crate::budget::format_len(args)?;
            held.try_grow(bytes)?;
            let mut key = String::with_capacity(bytes);
            fmt::write(&mut key, args)?;
            Ok(key)
        };
        let rendered = match &o {
            Term::Literal(l) => render(format_args!("{l}"))?,
            Term::Triple(t) => render(format_args!("{t}"))?,
            _ => String::new(),
        };
        decoded.push((gidx, Triple::new(subj, p, o), rendered));
    }
    drop(raw_quads);
    drop(seen_quads);
    drop(quad_held);

    // Canonical sort for quad-order invariance (polled heapsort), then deduplicate
    // identical triples across graphs with pre-admitted scratch buffers and 32-step polling.
    polled_heapsort_by(
        &mut decoded,
        &mut steps,
        stop,
        |(ga, ta, ka), (gb, tb, kb)| {
            ga.cmp(gb)
                .then_with(|| ta.predicate.as_str().cmp(tb.predicate.as_str()))
                .then_with(|| {
                    canonical_subject_key(&ta.subject).cmp(&canonical_subject_key(&tb.subject))
                })
                .then_with(|| {
                    canonical_term_key(&ta.object, ka).cmp(&canonical_term_key(&tb.object, kb))
                })
        },
    )?;
    held.try_grow(
        decoded.len().saturating_mul(
            std::mem::size_of::<Triple>()
                .saturating_add(std::mem::size_of::<u32>())
                .saturating_add(64),
        ),
    )?;
    let mut dedup_triples: Vec<Triple> = Vec::with_capacity(decoded.len());
    let mut dedup_graphs: Vec<u32> = Vec::with_capacity(decoded.len());
    let dedup_space = Held::try_new(
        budget,
        sparkles_budget::sizes::table_bytes_for::<Triple>(sparkles_budget::sizes::table_capacity(
            decoded.len(),
        )),
    )?;
    let mut seen_triples = FxHashSet::with_capacity_and_hasher(decoded.len(), Default::default());
    for (gidx, triple, _) in decoded {
        steps = steps.wrapping_add(1);
        if (steps & 31) == 0 {
            stop()?;
        }
        // Header metadata (`owl:imports`, `owl:versionIRI`, `rdf:type owl:Ontology`) is
        // handled by `inputs::resolve` and is neutral for profile routing; omitting it
        // here avoids spurious multi-header or unmapped-import noise across multi-graph
        // inputs.
        let p_str = triple.predicate.as_str();
        if matches!(p_str, owl_vocab::OWL_IMPORTS | owl_vocab::OWL_VERSION_IRI)
            || (p_str == owl_vocab::RDF_TYPE
                && matches!(
                    &triple.object,
                    Term::NamedNode(c) if c.as_str() == owl_vocab::OWL_ONTOLOGY
                ))
        {
            continue;
        }
        if seen_triples.insert(triple.clone()) {
            dedup_triples.push(triple);
            dedup_graphs.push(gidx);
        }
    }
    drop(seen_triples);
    drop(dedup_space);

    let has_owl_logical_predicate = has_owl_schema_predicate || has_same_as || has_different_from;
    let has_owl_trigger = has_swrl
        || has_owl_logical_predicate
        || has_owl_decl_or_char
        || has_owl_structure
        || has_owl_builtin_logical;
    let has_non_list_full_rdfs =
        has_full_rdfs_predicate || has_full_rdfs_type || has_full_rdfs_schema_operand;

    let mut coverage = RouteCoverage {
        has_same_as,
        has_different_from,
        has_anon_class_assertion,
        has_unresolved_imports,
        has_full_rdfs_trigger: has_non_list_full_rdfs || (!has_owl_trigger && has_rdf_list_triple),
        ..Default::default()
    };
    let mut reasons: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    if has_unresolved_imports {
        reasons.push("unresolved-import".to_string());
    }

    // 4. Non-OWL datasets go straight to Row 4 (`rdfs`) or Row 5 (`rdfs-simple`) without
    // invoking the OWL parser.
    if !has_owl_trigger {
        let (matched_row, resolved_profile) = if coverage.has_full_rdfs_trigger {
            if has_full_rdfs_predicate {
                reasons.push("full-rdfs-predicate".to_string());
            }
            if has_full_rdfs_type {
                reasons.push("full-rdfs-type".to_string());
            }
            if has_full_rdfs_schema_operand {
                reasons.push("full-rdfs-schema-operand".to_string());
            }
            if has_rdf_list_triple {
                reasons.push("standalone-rdf-list".to_string());
            }
            (RouteRow::Rdfs, Profile::Rdfs)
        } else {
            if has_simple_rdfs_schema {
                reasons.push("rdfs-simple-schema".to_string());
            } else {
                reasons.push("empty-or-abox-only".to_string());
            }
            (RouteRow::RdfsSimple, Profile::RdfsSimple)
        };
        let resolved_profile =
            apply_promotion_ceiling(resolved_profile, &intent, opts, &mut reasons);
        finalize_reasons(&mut reasons);
        return Ok(RouteDecision {
            requested_profile: "auto".to_string(),
            resolved_profile,
            router_version: ROUTER_VERSION,
            matched_row,
            route_reasons: reasons,
            source_commit: snap.commit,
            coverage,
            warnings,
        });
    }

    // 5. OWL trigger present: parse once with memory admission, run RL & QL profile checks,
    // and compute factored QL TBox coverage.
    let primary: Vec<u32> = (0..canonical_graphs.len() as u32).collect();
    let mut parse_held = Held::new(budget);
    let ontology = read_ontology_admitted(
        dedup_triples,
        dedup_graphs,
        &primary,
        ReadOptions {
            mode: Mode::Lenient,
            terminology_only: true,
            max_diagnostics: 100,
        },
        &mut parse_held,
        stop,
    )?;

    // Check if any stand-alone rdf:first/rdf:rest triple was left unmapped (not consumed by OWL).
    let mut has_unmapped_list = false;
    for &ix in &ontology.unmapped {
        steps = steps.wrapping_add(1);
        if (steps & 31) == 0 {
            stop()?;
        }
        if ontology.triples.get(ix).is_some_and(|t| {
            matches!(
                t.predicate.as_str(),
                owl_vocab::RDF_FIRST | owl_vocab::RDF_REST
            )
        }) {
            has_unmapped_list = true;
            break;
        }
    }
    if has_non_list_full_rdfs || has_unmapped_list {
        coverage.has_full_rdfs_trigger = true;
    }

    coverage.owl_axioms = ontology.axioms.len();
    coverage.parse_errors = ontology.error_count;

    // Partition against OWL 2 RL inline with 32-step polling and bounded, admitted
    // diagnostic sample collection, while counting RL rule gaps on RL-inside axioms.
    let mut outside_rl_axioms = 0usize;
    let mut outside_rl_sample_set: BTreeSet<String> = BTreeSet::new();
    let mut rl_gap_specs = parse_rl_gap_specs();
    for ax in ontology.axioms.keys() {
        steps = steps.wrapping_add(1);
        if (steps & 31) == 0 {
            stop()?;
        }
        let mut outside = false;
        let report = !matches!(ax.kind, AxiomKind::DlSafeRule(_));
        sparkles_owl::profiles::visit_rl_axiom(ax, &mut |event| {
            steps = steps.wrapping_add(1);
            if steps.is_multiple_of(32) {
                stop()?;
            }
            if let Some((rule, message)) = event
                && report
            {
                use std::fmt::Write;
                outside = true;
                let bytes =
                    crate::budget::format_len(format_args!("{rule}: {message} in OWL 2 RL"))?;
                let _scratch = Held::try_new_exact(budget, bytes)?;
                let mut sample = String::with_capacity(bytes);
                write!(sample, "{rule}: {message} in OWL 2 RL")
                    .expect("writing to String cannot fail");
                push_bounded_sample(&mut outside_rl_sample_set, sample, &mut held)?;
            }
            Ok::<(), anyhow::Error>(())
        })?;
        if outside {
            outside_rl_axioms += 1;
        } else if report {
            for spec in &mut rl_gap_specs {
                if rl_gap_size(spec.rule, ax, &mut steps, stop)?.is_some_and(|n| n > spec.max) {
                    spec.over += 1;
                }
            }
        }
    }
    stop()?;
    coverage.outside_rl_axioms = outside_rl_axioms;
    coverage.outside_rl_samples = outside_rl_sample_set.into_iter().collect();

    // Factor QL coverage out of the already-parsed ontology with shared memory budget
    // and 32-step cancellation polling (including datatype closure).
    let tbox = Tbox::from_ontology_checked_with_budget(&ontology, budget, stop)?;
    stop()?;
    coverage.outside_ql_axioms = tbox.outside_count;
    coverage.ql_unused_axioms = tbox.unused_count;
    coverage.unmapped_triples = tbox.unmapped;
    coverage.untyped_triples = tbox.untyped;

    drop(tbox);

    if coverage.unmapped_triples > 0 {
        let mut malformed_set: BTreeSet<String> = BTreeSet::new();
        for &ix in &ontology.unmapped {
            steps = steps.wrapping_add(1);
            if (steps & 31) == 0 {
                stop()?;
            }
            let Some(t) = ontology.triples.get(ix) else {
                continue;
            };
            let g = ontology
                .graph_of
                .get(ix)
                .and_then(|&gidx| canonical_graphs.get(gidx as usize))
                .map(|(label, _)| label.as_str())
                .unwrap_or("default");
            push_bounded_sample(&mut malformed_set, format!("[{g}] {t}"), &mut held)?;
        }
        coverage.malformed_samples = malformed_set.into_iter().collect();
    }

    // QL grammar failures already block the QL row and give the same
    // reason. Only grammar-valid inputs need the remaining global checks.
    let has_ql_global_violation =
        coverage.outside_ql_axioms == 0 && matches!(intent, RouteIntent::QueryOnly { .. }) && {
            let mut global_held = Held::new(budget);
            sparkles_owl::profiles::ql_global_violation_with_scratch(
                &ontology,
                stop,
                |bytes| global_held.try_grow(bytes).map_err(anyhow::Error::from),
                |bytes| Held::try_new_exact(budget, bytes).map_err(anyhow::Error::from),
            )?
        };
    stop()?;

    // Format RL rule gap warnings collected during the RL partition pass.
    let rl_gap_warnings = format_rl_gap_warnings(&rl_gap_specs);

    // Emit specific OWL trigger reasons for transparency.
    if has_swrl {
        reasons.push("swrl-rules-present".to_string());
    }
    if has_owl_schema_predicate {
        reasons.push("owl-logical-predicate".to_string());
    }
    if has_same_as {
        reasons.push("owl-same-as-present".to_string());
    }
    if has_different_from {
        reasons.push("owl-different-from-present".to_string());
    }
    if has_owl_decl_or_char {
        reasons.push("owl-entity-or-characteristic-declaration".to_string());
    }
    if has_owl_structure {
        reasons.push("owl-expression-structure".to_string());
    }
    if has_owl_builtin_logical {
        reasons.push("owl-builtin-class-in-logical-position".to_string());
    }
    if coverage.unmapped_triples > 0 || coverage.parse_errors > 0 {
        reasons.push("malformed-owl-structure".to_string());
        warnings.push(format!(
            "{} structural OWL triple{} could not be mapped to a valid OWL axiom",
            coverage.unmapped_triples.max(coverage.parse_errors),
            if coverage.unmapped_triples.max(coverage.parse_errors) == 1 {
                ""
            } else {
                "s"
            }
        ));
    }

    // ------------------------------------------------------------------ Row 1 (owl-ql) --
    let ql_eligible = matches!(intent, RouteIntent::QueryOnly { .. })
        && !has_swrl
        && !has_unresolved_imports
        && !has_same_as
        && !has_anon_class_assertion
        && coverage.outside_ql_axioms == 0
        && coverage.ql_unused_axioms == 0
        && coverage.unmapped_triples == 0
        && coverage.parse_errors == 0
        && !has_ql_global_violation;

    if let RouteIntent::QueryOnly {
        allow_materialized,
        fresh_materialized_profile,
    } = &intent
    {
        if ql_eligible {
            // Fable steer #7: for schemas in `QL ∩ RL` when a fresh matching materialization
            // already exists and `reasoning=auto` allows materialized answers, prefer the
            // fresh matching materialization instead of rewriting under `owl-ql`.
            let in_ql_and_rl = coverage.outside_rl_axioms == 0 && rl_gap_warnings.is_empty();
            if *allow_materialized
                && in_ql_and_rl
                && matches!(fresh_materialized_profile, Some(Profile::OwlRl))
            {
                reasons.push("fresh-materialization-preferred-over-ql".to_string());
                if coverage.has_full_rdfs_trigger {
                    coverage.full_rdfs_shadowed = true;
                    reasons.push("full-rdfs-vocabulary-shadowed".to_string());
                }
                finalize_reasons(&mut reasons);
                return Ok(RouteDecision {
                    requested_profile: "auto".to_string(),
                    resolved_profile: Profile::OwlRl,
                    router_version: ROUTER_VERSION,
                    matched_row: RouteRow::OwlQl,
                    route_reasons: reasons,
                    source_commit: snap.commit,
                    coverage,
                    warnings,
                });
            }
            reasons.push("owl-ql-compatible".to_string());
            if coverage.outside_rl_axioms > 0 {
                reasons.push("ql-rewriting-covers-outside-rl".to_string());
            }
            if coverage.has_full_rdfs_trigger {
                coverage.full_rdfs_shadowed = true;
                reasons.push("full-rdfs-vocabulary-shadowed".to_string());
            }
            finalize_reasons(&mut reasons);
            return Ok(RouteDecision {
                requested_profile: "auto".to_string(),
                resolved_profile: Profile::OwlQl,
                router_version: ROUTER_VERSION,
                matched_row: RouteRow::OwlQl,
                route_reasons: reasons,
                source_commit: snap.commit,
                coverage,
                warnings,
            });
        } else {
            if has_same_as {
                reasons.push("ql-blocked-by-same-as".to_string());
            }
            if has_anon_class_assertion {
                reasons.push("ql-blocked-by-anonymous-class-assertion".to_string());
            }
            if coverage.outside_ql_axioms > 0 || has_ql_global_violation {
                reasons.push("ql-outside-profile".to_string());
            }
            if coverage.ql_unused_axioms > 0 {
                reasons.push("ql-rewriter-incomplete".to_string());
            }
        }
    }

    // --------------------------------------------------------- Row 2 (owl-dl -> owl-rl) --
    // Phase 1 resolves Row 2 to `owl-rl` with explicit outside-RL disclosure and never
    // returns `hybrid-query-unavailable` under `auto` (Fable steer #5).
    if coverage.has_full_rdfs_trigger {
        coverage.full_rdfs_shadowed = true;
        reasons.push("full-rdfs-vocabulary-shadowed".to_string());
    }
    warnings.extend(rl_gap_warnings);

    if coverage.outside_rl_axioms > 0 {
        reasons.push("owl-axioms-outside-rl".to_string());
        reasons.push("owl-dl-resolved-as-owl-rl".to_string());
        let first = coverage
            .outside_rl_samples
            .first()
            .map(|s| format!("; first: {s}"))
            .unwrap_or_default();
        warnings.push(format!(
            "{} axiom{} outside OWL 2 RL, for which owl-rl may not derive every entailment{first}",
            coverage.outside_rl_axioms,
            if coverage.outside_rl_axioms == 1 {
                " is"
            } else {
                "s are"
            },
        ));
        let resolved_profile = apply_promotion_ceiling(Profile::OwlRl, &intent, opts, &mut reasons);
        finalize_reasons(&mut reasons);
        return Ok(RouteDecision {
            requested_profile: "auto".to_string(),
            resolved_profile,
            router_version: ROUTER_VERSION,
            matched_row: RouteRow::OwlDlAsRl,
            route_reasons: reasons,
            source_commit: snap.commit,
            coverage,
            warnings,
        });
    }

    // ------------------------------------------------------------------ Row 3 (owl-rl) --
    let resolved_profile = apply_promotion_ceiling(Profile::OwlRl, &intent, opts, &mut reasons);
    finalize_reasons(&mut reasons);
    Ok(RouteDecision {
        requested_profile: "auto".to_string(),
        resolved_profile,
        router_version: ROUTER_VERSION,
        matched_row: RouteRow::OwlRl,
        route_reasons: reasons,
        source_commit: snap.commit,
        coverage,
        warnings,
    })
}

fn apply_promotion_ceiling(
    resolved: Profile,
    intent: &RouteIntent,
    opts: &RouteOptions,
    reasons: &mut Vec<String>,
) -> Profile {
    if !matches!(intent, RouteIntent::Materialize) {
        return resolved;
    }
    let Some(ceiling) = &opts.promotion_ceiling else {
        return resolved;
    };
    if let (Some(r), Some(c)) = (
        materialization_rank(&resolved),
        materialization_rank(ceiling),
    ) && r > c
    {
        reasons.push("promotion-capped-by-ceiling".to_string());
        return ceiling.clone();
    }
    resolved
}

fn finalize_reasons(reasons: &mut Vec<String>) {
    reasons.sort();
    reasons.dedup();
}

fn canonical_subject_key(s: &NamedOrBlankNode) -> (u8, &str) {
    match s {
        NamedOrBlankNode::NamedNode(n) => (0, n.as_str()),
        NamedOrBlankNode::BlankNode(b) => (1, b.as_str()),
    }
}

fn canonical_term_key<'a>(t: &'a Term, rendered: &'a str) -> (u8, &'a str) {
    match t {
        Term::NamedNode(n) => (0, n.as_str()),
        Term::BlankNode(b) => (1, b.as_str()),
        Term::Literal(_) => (2, rendered),
        Term::Triple(_) => (3, rendered),
    }
}

struct RlGapSpec<'a> {
    rule: &'a str,
    max: usize,
    what: &'a str,
    over: usize,
}

fn parse_rl_gap_specs() -> Vec<RlGapSpec<'static>> {
    let mut specs = Vec::new();
    for line in crate::OWL_RL_GAPS.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(3, char::is_whitespace);
        let (Some(rule), Some(max), Some(what)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let Ok(max) = max.trim().parse::<usize>() else {
            continue;
        };
        specs.push(RlGapSpec {
            rule,
            max,
            what: what.trim(),
            over: 0,
        });
    }
    specs
}

fn format_rl_gap_warnings(specs: &[RlGapSpec<'_>]) -> Vec<String> {
    let mut warnings = Vec::new();
    for spec in specs {
        if spec.over > 0 {
            warnings.push(format!(
                "{} axiom{} in OWL 2 RL need{} rule {} for more than {} {}, \
                 which the rule set does not have, so its entailments are not derived",
                spec.over,
                if spec.over == 1 { "" } else { "s" },
                if spec.over == 1 { "s" } else { "" },
                spec.rule,
                spec.max,
                spec.what,
            ));
        }
    }
    warnings
}

fn rl_gap_size(
    rule: &str,
    ax: &sparkles_owl::model::Axiom,
    steps: &mut usize,
    stop: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<Option<usize>> {
    use sparkles_owl::model::{AxiomKind as K, ClassExpression as Ce, SubObjectPropertyExpression};
    fn walk(
        c: &Ce,
        largest: &mut Option<usize>,
        steps: &mut usize,
        stop: &dyn Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        *steps = steps.wrapping_add(1);
        if steps.is_multiple_of(32) {
            stop()?;
        }
        match c {
            Ce::ObjectIntersectionOf(cs) | Ce::ObjectUnionOf(cs) => {
                if matches!(c, Ce::ObjectIntersectionOf(_)) {
                    *largest = (*largest).max(Some(cs.len()));
                }
                for inner in cs {
                    walk(inner, largest, steps, stop)?;
                }
            }
            Ce::ObjectComplementOf(c)
            | Ce::ObjectSomeValuesFrom(_, c)
            | Ce::ObjectAllValuesFrom(_, c)
            | Ce::ObjectMaxCardinality(_, _, Some(c)) => walk(c, largest, steps, stop)?,
            _ => {}
        }
        Ok(())
    }
    let mut largest = None;
    match (rule, &ax.kind) {
        ("prp-spo2", K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), _)) => {
            largest = Some(ps.len())
        }
        ("prp-key", K::HasKey(_, ops, dps)) => largest = Some(ops.len() + dps.len()),
        ("cls-int1" | "cls-int2", K::SubClassOf(a, b)) => {
            walk(a, &mut largest, steps, stop)?;
            walk(b, &mut largest, steps, stop)?;
        }
        ("cls-int1" | "cls-int2", K::EquivalentClasses(cs)) => {
            for c in cs {
                walk(c, &mut largest, steps, stop)?;
            }
        }
        _ => {}
    }
    Ok(largest)
}

/// Helper to parse an optional promotion ceiling string (`rdfs-simple`, `rdfs`, `owl-rl`,
/// or `unbounded`/`none`).
pub fn parse_promotion_ceiling(s: &str) -> Result<Option<Profile>, String> {
    let trimmed = s.trim();
    if trimmed.eq_ignore_ascii_case("unbounded") || trimmed.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let profile: Profile = trimmed.parse().map_err(|e: UnknownProfile| e.to_string())?;
    if materialization_rank(&profile).is_none() {
        return Err(format!(
            "promotion ceiling must be rdfs-simple, rdfs, owl-rl, or unbounded, not '{s}'"
        ));
    }
    Ok(Some(profile))
}

/// Format an optional [`NamedNode`] helper for tests.
#[allow(dead_code)]
fn _keep_named_node(_: NamedNode) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{
        FallbackReason, FallbackRefused, MaintainedDerivation, MaintenanceMode, MaintenanceRequest,
        ReasonerMaintainer,
    };
    use crate::inputs::ImportMode;
    use crate::{Extras, Method, ReasonOptions, materialize_with};
    use oxrdf::{GraphName, Literal, Quad};
    use sparkles_core::store::{Store, StoreOptions};
    use std::collections::BTreeSet;
    use std::sync::atomic::AtomicBool;

    fn mem_store() -> Store {
        Store::in_memory(StoreOptions::default())
    }

    fn intern_quad(
        txn: &mut sparkles_core::store::WriteTxn<'_>,
        bnodes: &mut std::collections::HashMap<String, Id>,
        q: &Quad,
    ) -> [Id; 4] {
        let intern_term = |txn: &mut sparkles_core::store::WriteTxn<'_>,
                           bnodes: &mut std::collections::HashMap<String, Id>,
                           t: &Term|
         -> Id {
            match t {
                Term::BlankNode(b) => *bnodes
                    .entry(b.as_str().to_string())
                    .or_insert_with(|| txn.new_bnode()),
                other => txn.intern(other).unwrap(),
            }
        };
        let s = intern_term(txn, bnodes, &Term::from(q.subject.clone()));
        let p = txn.intern(&Term::NamedNode(q.predicate.clone())).unwrap();
        let o = intern_term(txn, bnodes, &q.object);
        let g = match &q.graph_name {
            GraphName::DefaultGraph => Id::DEFAULT_GRAPH,
            GraphName::NamedNode(n) => txn.intern(&Term::NamedNode(n.clone())).unwrap(),
            GraphName::BlankNode(b) => *bnodes
                .entry(b.as_str().to_string())
                .or_insert_with(|| txn.new_bnode()),
        };
        [s, p, o, g]
    }

    const EX: &str = "http://example.org/";

    fn nn(local: &str) -> NamedNode {
        if local.starts_with("http://")
            || local.starts_with("https://")
            || local.starts_with("urn:")
        {
            NamedNode::new_unchecked(local)
        } else {
            NamedNode::new_unchecked(format!("{EX}{local}"))
        }
    }

    fn q_def(s: &str, p: &str, o: Term) -> Quad {
        Quad::new(nn(s), nn(p), o, GraphName::DefaultGraph)
    }

    fn q_iri(s: &str, p: &str, o: &str) -> Quad {
        q_def(s, p, Term::NamedNode(nn(o)))
    }

    fn q_named(g: &str, s: &str, p: &str, o: Term) -> Quad {
        Quad::new(nn(s), nn(p), o, GraphName::NamedNode(nn(g)))
    }

    fn load_quads(store: &Store, quads: &[Quad]) {
        let mut txn = store.write();
        let mut bnodes = std::collections::HashMap::new();
        for q in quads {
            let ids = intern_quad(&mut txn, &mut bnodes, q);
            txn.insert(ids).unwrap();
        }
        txn.commit().unwrap();
    }

    fn remove_quads(store: &Store, quads: &[Quad]) {
        let mut txn = store.write();
        let mut bnodes = std::collections::HashMap::new();
        for q in quads {
            let ids = intern_quad(&mut txn, &mut bnodes, q);
            txn.delete(ids).unwrap();
        }
        txn.commit().unwrap();
    }

    fn route_store(store: &Store, inputs: &Inputs, intent: RouteIntent) -> RouteDecision {
        route_store_opts(store, inputs, intent, &RouteOptions::default())
    }

    fn route_store_opts(
        store: &Store,
        inputs: &Inputs,
        intent: RouteIntent,
        opts: &RouteOptions,
    ) -> RouteDecision {
        let snap = store.snapshot();
        let resolved = crate::inputs::resolve(&snap, inputs);
        let ids = resolved.ids(&snap);
        let budget = Budget::for_run(None, None);
        route_request(
            &snap,
            &resolved,
            &ids,
            &ProfileRequest::Auto,
            intent,
            opts,
            &budget,
            &|| Ok(()),
        )
        .unwrap()
    }

    /// Deterministic permutation of a slice without external RNG dependencies.
    fn shuffled(quads: &[Quad], seed: u64) -> Vec<Quad> {
        let mut out = quads.to_vec();
        let mut state = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        for i in (1..out.len()).rev() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let j = (state as usize) % (i + 1);
            out.swap(i, j);
        }
        out
    }

    fn assert_shuffle_invariant(
        quads: &[Quad],
        inputs: &Inputs,
        intent: RouteIntent,
    ) -> RouteDecision {
        let store0 = mem_store();
        load_quads(&store0, quads);
        let base = route_store(&store0, inputs, intent.clone());
        for seed in [1u64, 7, 42, 999] {
            let store = mem_store();
            let perm = shuffled(quads, seed);
            load_quads(&store, &perm);
            let got = route_store(&store, inputs, intent.clone());
            assert_eq!(got.resolved_profile, base.resolved_profile, "seed={seed}");
            assert_eq!(got.matched_row, base.matched_row, "seed={seed}");
            assert_eq!(got.route_reasons, base.route_reasons, "seed={seed}");
            assert_eq!(
                got.coverage.outside_rl_axioms, base.coverage.outside_rl_axioms,
                "seed={seed}"
            );
            assert_eq!(
                got.coverage.outside_ql_axioms, base.coverage.outside_ql_axioms,
                "seed={seed}"
            );
            assert_eq!(
                got.coverage.unmapped_triples, base.coverage.unmapped_triples,
                "seed={seed}"
            );
        }
        base
    }

    fn inferred_triples(store: &Store) -> BTreeSet<(String, String, String)> {
        let snap = store.snapshot();
        let Some(gid) = snap.lookup_iri(INFERRED_GRAPH) else {
            return BTreeSet::new();
        };
        let mut out = BTreeSet::new();
        snap.scan(Perm::Gspo, &[gid.0], |chunk| {
            let mut visit = |k: [u64; 4]| {
                let q = Perm::Gspo.to_quad(&k);
                let (Some(s), Some(p), Some(o)) =
                    (snap.term(q[0]), snap.term(q[1]), snap.term(q[2]))
                else {
                    return;
                };
                out.insert((s.to_string(), p.to_string(), o.to_string()));
            };
            match chunk {
                Chunk::Block(b, s, e) => {
                    for i in s..e {
                        visit(b.key(i));
                    }
                }
                Chunk::Row(k) => visit(k),
            }
            Ok(true)
        })
        .unwrap();
        out
    }

    fn fresh_explicit_inferred(
        quads: &[Quad],
        profile: &Profile,
    ) -> BTreeSet<(String, String, String)> {
        let store = mem_store();
        load_quads(&store, quads);
        materialize_with(
            &store,
            profile,
            &Extras::default(),
            &ReasonOptions::default(),
        )
        .unwrap();
        inferred_triples(&store)
    }

    #[test]
    fn session_import_scans_are_controlled_before_routing_and_ql_lookup() {
        use crate::inputs::{IMPORT_ROWS, OWL_IMPORTS, UNCONTROLLED_IMPORT_SCANS};
        use sparkles_core::sparql::reasoning::SessionRequest;
        let store = mem_store();
        let mut quads = vec![q_iri("a", "p", "b")];
        for i in 0..20_000 {
            quads.push(q_named(
                "excluded",
                "s",
                OWL_IMPORTS,
                Term::NamedNode(nn(&format!("i{i}"))),
            ));
        }
        load_quads(&store, &quads);
        let pool = sparkles_core::sparql::pool::QueryPool::new(32 << 20);
        let mut request = SessionRequest {
            snap: store.snapshot(),
            readable: None,
            no_cache: true,
            max_memory: Some(4096),
            memory_parent: Some(pool.work_parent()),
            stop: Arc::new(|| Ok(())),
        };
        let route = |req: &SessionRequest| {
            let read = req.prepare_read_only()?;
            route_session(
                &read,
                &Inputs::default(),
                RouteIntent::QueryOnly {
                    allow_materialized: false,
                    fresh_materialized_profile: None,
                },
                req.memory_parent.clone(),
                &|| (req.stop)().map_err(anyhow::Error::new),
            )
        };
        let ql =
            crate::query::QueryReasoner::new(Profile::OwlQl, &Extras::default(), Inputs::default())
                .unwrap();
        UNCONTROLLED_IMPORT_SCANS.set(0);
        IMPORT_ROWS.set(0);
        assert_eq!(
            route(&request).unwrap().resolved_profile,
            Profile::RdfsSimple
        );
        assert_eq!(IMPORT_ROWS.get(), 20_000);
        drop(ql.owl_ql_tbox_guarded(&request).unwrap().unwrap());
        assert_eq!(IMPORT_ROWS.get(), 40_000);
        assert_eq!(UNCONTROLLED_IMPORT_SCANS.get(), 0);
        assert_eq!(pool.granted(), 0);

        request.stop = Arc::new(|| {
            if IMPORT_ROWS.get() >= 32 {
                Err(sparkles_core::Error::Cancelled)
            } else {
                Ok(())
            }
        });
        IMPORT_ROWS.set(0);
        let err = route(&request).unwrap_err();
        assert!(matches!(
            err.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::Cancelled)
        ));
        assert_eq!(IMPORT_ROWS.get(), 32);
        IMPORT_ROWS.set(0);
        assert!(matches!(
            ql.owl_ql_tbox_guarded(&request),
            Err(sparkles_core::Error::Cancelled)
        ));
        assert_eq!(IMPORT_ROWS.get(), 32);
        assert_eq!(pool.granted(), 0);

        request.stop = Arc::new(|| Ok(()));
        load_quads(&store, &[q_iri("s", OWL_IMPORTS, "missing")]);
        request.snap = store.snapshot();
        assert!(route(&request).unwrap().coverage.has_unresolved_imports);
        let long = format!("urn:{}", "x".repeat(65536));
        load_quads(&store, &[q_iri("s", OWL_IMPORTS, &long)]);
        request.snap = store.snapshot();
        request.max_memory = Some(4096);
        let (result, _, largest) = crate::alloc_probe::peak_and_largest_of(|| route(&request));
        assert!(result.unwrap_err().is::<crate::MemoryLimitExceeded>());
        assert!(largest < long.len(), "allocated {largest} before admission");
        let (result, _, largest) =
            crate::alloc_probe::peak_and_largest_of(|| ql.owl_ql_tbox_guarded(&request));
        assert!(
            matches!(result, Err(sparkles_core::Error::Component(e)) if e.code == crate::query::BUDGET_CODE)
        );
        assert!(largest < long.len());
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn inline_route_terms_admit_decode_peak_and_keep_owned_bytes() {
        use crate::budget::BudgetFailure;
        use sparkles_budget::{ParentRefused, Scope};
        use sparkles_core::sparql::pool::QueryPool;

        let snap = mem_store().snapshot();
        for id in [
            Id::from_bool(true),
            Id::from_i64(-12345).unwrap(),
            Id::from_f64(f64::from_bits(0x10)).unwrap(),
            Id::bnode(1),
            Id::bnode(Id::LOCAL_BNODE_BIT | 1),
        ] {
            let small_pool = QueryPool::new(1);
            for (limit, parent) in [(Some(1), None), (None, Some(small_pool.work_parent()))] {
                let budget = Budget::with_parent(limit, parent);
                let mut held = Held::new(&budget);
                let (result, peak) = crate::alloc_probe::peak_of(|| {
                    decode_term_admitted(&snap, id, 1, &mut held, &|| Ok(()))
                });
                let error = result.unwrap_err();
                let failure = BudgetFailure::from_anyhow(&error).unwrap();
                if limit.is_some() {
                    assert!(matches!(failure, BudgetFailure::Local(_)), "{id:?}");
                } else {
                    assert!(
                        matches!(
                            failure,
                            BudgetFailure::Parent {
                                refusal: ParentRefused::Limit {
                                    scope: Scope::Work,
                                    ..
                                },
                                ..
                            }
                        ),
                        "{id:?}"
                    );
                }
                assert_eq!(peak, 0, "{id:?}");
                assert_eq!(budget.used(), 0, "{id:?}");
            }
            assert_eq!(small_pool.granted(), 0);

            let pool = QueryPool::new(4096);
            let budget = Budget::with_parent(Some(4096), Some(pool.work_parent()));
            let mut held = Held::new(&budget);
            let cancelled = decode_term_admitted(&snap, id, 2, &mut held, &|| {
                Err(sparkles_core::Error::Cancelled.into())
            });
            assert!(matches!(
                cancelled
                    .unwrap_err()
                    .downcast_ref::<sparkles_core::Error>(),
                Some(sparkles_core::Error::Cancelled)
            ));
            assert_eq!(budget.peak(), 0, "{id:?}");

            let (term, heap_peak) = crate::alloc_probe::peak_of(|| {
                decode_term_admitted(&snap, id, 2, &mut held, &|| Ok(()))
                    .unwrap()
                    .unwrap()
            });
            assert_eq!(Some(&term), snap.term(id).as_ref());
            let decode_peak = sparkles_core::id::inline_decode_peak_bytes(id.tag());
            assert!(heap_peak > 0 && heap_peak <= decode_peak, "{id:?}");
            let retained = match &term {
                Term::Literal(l) => 2 * (l.value().len() + l.datatype().as_str().len()),
                Term::BlankNode(_) if id.payload() & Id::LOCAL_BNODE_BIT != 0 => 2 * decode_peak,
                Term::BlankNode(_) => 0,
                _ => unreachable!("inline decode returned a dictionary term"),
            };
            assert_eq!(held.bytes(), retained, "{id:?}");
            assert_eq!(budget.used(), retained, "{id:?}");
            assert!(pool.granted() >= retained as u64, "{id:?}");
            drop(term);
            drop(held);
            drop(budget);
            assert_eq!(pool.granted(), 0, "{id:?}");
        }
    }

    #[test]
    fn selected_duplicate_imports_fit_small_discovery_budget() {
        use crate::inputs::{IMPORT_ROWS, OWL_IMPORTS, resolve_read_inputs};
        let store = mem_store();
        let mut quads = vec![q_named("target", "a", "p", Term::NamedNode(nn("b")))];
        quads.extend((0..20_000).map(|i| q_iri(&format!("s{i}"), OWL_IMPORTS, "target")));
        load_quads(&store, &quads);
        let snap = store.snapshot();
        let target = snap.lookup_iri(nn("target").as_str()).unwrap();
        let budget = Budget::new(Some(4096));
        IMPORT_ROWS.set(0);
        let (resolved, _, largest) = crate::alloc_probe::peak_and_largest_of(|| {
            resolve_read_inputs(&snap, &Inputs::default(), None, None, &budget, &mut || {
                Ok(())
            })
        });
        let resolved = resolved.unwrap();
        let mut expected = [Id::DEFAULT_GRAPH, target];
        expected.sort_unstable();
        assert_eq!(resolved.ids, expected);
        assert!(!resolved.unresolved);
        assert_eq!(IMPORT_ROWS.get(), 40_000);
        assert!(largest < 4096, "discovery allocated {largest} bytes");
        assert!(budget.used() > 0);
        drop(resolved);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn ignored_inferred_imports_fit_small_warning_free_discovery_budget() {
        use crate::inputs::{OWL_IMPORTS, resolve_read_inputs};
        use sparkles_core::sparql::pool::QueryPool;

        let store = mem_store();
        let mut inputs = Inputs::default();
        let mut quads = Vec::new();
        for i in 0..2048 {
            let iri = format!("urn:a:ignored{i:04}");
            quads.push(q_iri("root", OWL_IMPORTS, &iri));
            inputs
                .location_mapping
                .names
                .insert(iri, INFERRED_GRAPH.into());
        }
        let target = "urn:z:target";
        quads.push(q_iri("root", OWL_IMPORTS, target));
        quads.push(q_named(target, "s", "p", Term::NamedNode(nn("o"))));
        load_quads(&store, &quads);

        let snap = store.snapshot();
        let target = snap.lookup_iri(target).unwrap();
        assert!(snap.lookup_iri("urn:a:ignored2047").unwrap() < target);
        let mut expected = [Id::DEFAULT_GRAPH, target];
        expected.sort_unstable();
        let pool = QueryPool::new(4096);
        for (limit, parent) in [(Some(4096), None), (None, Some(pool.work_parent()))] {
            let budget = Budget::with_parent(limit, parent);
            let resolved =
                resolve_read_inputs(&snap, &inputs, None, None, &budget, &mut || Ok(())).unwrap();
            assert_eq!(resolved.ids, expected);
            assert!(!resolved.unresolved);
            drop(resolved);
            assert_eq!(budget.used(), 0);
            drop(budget);
            assert_eq!(pool.granted(), 0);
        }
    }

    #[test]
    fn ignored_inferred_import_warns_once_across_selected_graphs() {
        use crate::budget::WorkingWarnings;
        use crate::inputs::{OWL_IMPORTS, resolve_read_inputs};

        let store = mem_store();
        let source = "urn:source";
        let ignored = "urn:ignored";
        load_quads(
            &store,
            &[
                q_iri("root", OWL_IMPORTS, ignored),
                q_named(source, "s", OWL_IMPORTS, Term::NamedNode(nn(ignored))),
            ],
        );
        let mut inputs = Inputs::default();
        inputs.ontology_graphs.push(GraphRef::Named(source.into()));
        inputs
            .location_mapping
            .names
            .insert(ignored.into(), INFERRED_GRAPH.into());
        let budget = Budget::new(Some(4096));
        let mut warnings = WorkingWarnings::new(&budget);
        let resolved = resolve_read_inputs(
            &store.snapshot(),
            &inputs,
            None,
            Some(&mut warnings),
            &budget,
            &mut || Ok(()),
        )
        .unwrap();
        assert_eq!(resolved.ids.len(), 2);
        assert!(!resolved.unresolved);
        assert_eq!(warnings.len(), 1);
        assert_eq!(
            warnings[0],
            "owl:imports <urn:ignored> targets the inferred graph and was ignored"
        );
        drop(resolved);
        drop(warnings);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn session_import_cap_preserves_pos_order_and_warnings() {
        use crate::budget::WorkingWarnings;
        use crate::inputs::{MAX_IMPORTS, OWL_IMPORTS, resolve_read_inputs};
        let store = mem_store();
        let ignored = "urn:a:skip";
        let mut quads = vec![q_iri("root", OWL_IMPORTS, ignored)];
        let targets: Vec<_> = (0..MAX_IMPORTS + 2)
            .rev()
            .map(|i| format!("urn:g{i:03}"))
            .collect();
        for graph in &targets {
            quads.push(q_iri("root", OWL_IMPORTS, graph));
            quads.push(q_iri("duplicate", OWL_IMPORTS, graph));
            quads.push(q_named(graph, "s", "p", Term::NamedNode(nn("o"))));
        }
        for s in ["one", "two"] {
            quads.push(q_def(
                s,
                OWL_IMPORTS,
                Term::Literal(Literal::new_simple_literal("bad")),
            ));
        }
        load_quads(&store, &quads);
        let snap = store.snapshot();
        let mut ordered: Vec<_> = targets
            .iter()
            .map(|g| (snap.lookup_iri(g).unwrap(), g))
            .collect();
        ordered.sort_unstable_by_key(|(id, _)| *id);
        assert!(snap.lookup_iri(ignored).unwrap() < ordered[0].0);
        let mut expected = vec![Id::DEFAULT_GRAPH];
        expected.extend(ordered.iter().take(MAX_IMPORTS).map(|(id, _)| *id));
        expected.sort_unstable();

        let mut inputs = Inputs::default();
        inputs
            .location_mapping
            .names
            .insert(ignored.into(), INFERRED_GRAPH.into());
        let budget = Budget::new(Some(32 << 10));
        let mut warnings = WorkingWarnings::new(&budget);
        let resolved = resolve_read_inputs(
            &snap,
            &inputs,
            None,
            Some(&mut warnings),
            &budget,
            &mut || Ok(()),
        )
        .unwrap();
        assert_eq!(resolved.ids, expected);
        assert!(!resolved.unresolved);
        let ignored_messages: Vec<_> = warnings
            .iter()
            .filter(|w| w.contains("inferred graph"))
            .collect();
        assert_eq!(ignored_messages.len(), 1);
        assert!(ignored_messages[0].contains(ignored));
        let capped_messages: Vec<_> = warnings
            .iter()
            .filter(|w| w.contains("later ones"))
            .collect();
        assert_eq!(capped_messages.len(), 1);
        assert!(capped_messages[0].contains(ordered[MAX_IMPORTS].1.as_str()));
        assert_eq!(
            warnings
                .iter()
                .filter(|w| w.contains("is not an IRI"))
                .count(),
            2
        );
        drop(resolved);
        drop(warnings);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn profile_request_parsing_separates_auto_from_executable_profile() {
        assert_eq!(
            "auto".parse::<ProfileRequest>().unwrap(),
            ProfileRequest::Auto
        );
        assert_eq!(
            " AUTO ".parse::<ProfileRequest>().unwrap(),
            ProfileRequest::Auto
        );
        assert!("auto".parse::<Profile>().is_err());
        assert_eq!(
            "rdfs".parse::<ProfileRequest>().unwrap(),
            ProfileRequest::Explicit(Profile::Rdfs)
        );
        assert_eq!(
            "simple".parse::<ProfileRequest>().unwrap(),
            ProfileRequest::Explicit(Profile::RdfsSimple)
        );
        assert_eq!(
            "owl".parse::<ProfileRequest>().unwrap(),
            ProfileRequest::Explicit(Profile::OwlRl)
        );
        assert_eq!(
            "ql".parse::<ProfileRequest>().unwrap(),
            ProfileRequest::Explicit(Profile::OwlQl)
        );
        assert_eq!(
            ProfileRequest::default(),
            ProfileRequest::Explicit(Profile::Rdfs)
        );
    }

    #[test]
    fn golden_route_table_under_shuffled_quad_order() {
        let inputs = Inputs::default();
        let mat = RouteIntent::Materialize;
        let query_only = RouteIntent::QueryOnly {
            allow_materialized: false,
            fresh_materialized_profile: None,
        };

        // 1. Row 5: empty input -> rdfs-simple.
        let d = assert_shuffle_invariant(&[], &inputs, mat.clone());
        assert_eq!(d.resolved_profile, Profile::RdfsSimple);
        assert_eq!(d.matched_row, RouteRow::RdfsSimple);

        // 2. Row 5: ordinary ABox + simple RDFS schema + neutral annotations (Fable steer #3)
        // + neutral OWL ontology header/annotations + misleading literals/IRIs -> rdfs-simple.
        let simple_and_neutral = vec![
            q_iri("Dog", owl_vocab::RDFS_SUB_CLASS_OF, "Animal"),
            q_iri("hasMom", owl_vocab::RDFS_SUB_PROPERTY_OF, "hasParent"),
            q_iri("hasParent", owl_vocab::RDFS_DOMAIN, "Animal"),
            q_iri("hasParent", owl_vocab::RDFS_RANGE, "Animal"),
            q_iri("fido", owl_vocab::RDF_TYPE, "Dog"),
            q_def(
                "fido",
                owl_vocab::RDFS_LABEL,
                Term::Literal(Literal::new_simple_literal("owl:sameAs chebi.owl")),
            ),
            q_def(
                "fido",
                owl_vocab::RDFS_COMMENT,
                Term::Literal(Literal::new_simple_literal("a good dog")),
            ),
            q_iri("fido", owl_vocab::RDFS_SEE_ALSO, "doc1"),
            q_iri("fido", owl_vocab::RDFS_IS_DEFINED_BY, "doc2"),
            q_iri("ont", owl_vocab::RDF_TYPE, owl_vocab::OWL_ONTOLOGY),
            q_def(
                "ont",
                owl_vocab::OWL_VERSION_INFO,
                Term::Literal(Literal::new_simple_literal("1.0")),
            ),
            q_iri(
                "myAnn",
                owl_vocab::RDF_TYPE,
                owl_vocab::OWL_ANNOTATION_PROPERTY,
            ),
            q_iri("chebi.owl", "knows", "rex"),
        ];
        let d = assert_shuffle_invariant(&simple_and_neutral, &inputs, mat.clone());
        assert_eq!(d.resolved_profile, Profile::RdfsSimple);
        assert_eq!(d.matched_row, RouteRow::RdfsSimple);

        // 3. Row 4: full-RDFS container / typing / stand-alone list -> rdfs.
        let full_rdfs = vec![
            q_iri("Dog", owl_vocab::RDFS_SUB_CLASS_OF, "Animal"),
            q_iri("bag1", owl_vocab::RDF_TYPE, RDF_SEQ),
            q_iri("Dog", owl_vocab::RDF_TYPE, owl_vocab::RDFS_CLASS),
        ];
        let d = assert_shuffle_invariant(&full_rdfs, &inputs, mat.clone());
        assert_eq!(d.resolved_profile, Profile::Rdfs);
        assert_eq!(d.matched_row, RouteRow::Rdfs);

        let standalone_list = vec![
            q_iri("list1", owl_vocab::RDF_FIRST, "item1"),
            q_iri("list1", owl_vocab::RDF_REST, owl_vocab::RDF_NIL),
        ];
        let d = assert_shuffle_invariant(&standalone_list, &inputs, mat.clone());
        assert_eq!(d.resolved_profile, Profile::Rdfs);
        assert!(d.route_reasons.contains(&"standalone-rdf-list".to_string()));

        // 4. Row 3 shadowing Row 4 (Fable steer #5): owl:Class + rdf:Seq -> owl-rl with reason.
        let shadowed = vec![
            q_iri("Dog", owl_vocab::RDF_TYPE, owl_vocab::OWL_CLASS),
            q_iri("bag1", owl_vocab::RDF_TYPE, RDF_SEQ),
        ];
        let d = assert_shuffle_invariant(&shadowed, &inputs, mat.clone());
        assert_eq!(d.resolved_profile, Profile::OwlRl);
        assert_eq!(d.matched_row, RouteRow::OwlRl);
        assert!(d.coverage.full_rdfs_shadowed);
        assert!(
            d.route_reasons
                .contains(&"full-rdfs-vocabulary-shadowed".to_string())
        );

        // 5. Row 1 vs Row 3 (`QL ∩ RL` overlap) & Fable steer #7:
        let ql_and_rl = vec![
            q_iri("Dog", owl_vocab::RDF_TYPE, owl_vocab::OWL_CLASS),
            q_iri("Animal", owl_vocab::RDF_TYPE, owl_vocab::OWL_CLASS),
            q_iri("Dog", owl_vocab::RDFS_SUB_CLASS_OF, "Animal"),
            q_iri("fido", owl_vocab::RDF_TYPE, "Dog"),
        ];
        let d_mat = assert_shuffle_invariant(&ql_and_rl, &inputs, mat.clone());
        assert_eq!(d_mat.resolved_profile, Profile::OwlRl);
        assert_eq!(d_mat.matched_row, RouteRow::OwlRl);

        let d_q_no_mat = assert_shuffle_invariant(&ql_and_rl, &inputs, query_only.clone());
        assert_eq!(d_q_no_mat.resolved_profile, Profile::OwlQl);
        assert_eq!(d_q_no_mat.matched_row, RouteRow::OwlQl);

        let d_q_fresh_mat = assert_shuffle_invariant(
            &ql_and_rl,
            &inputs,
            RouteIntent::QueryOnly {
                allow_materialized: true,
                fresh_materialized_profile: Some(Profile::OwlRl),
            },
        );
        assert_eq!(d_q_fresh_mat.resolved_profile, Profile::OwlRl);
        assert!(
            d_q_fresh_mat
                .route_reasons
                .contains(&"fresh-materialization-preferred-over-ql".to_string())
        );

        // 6. Anonymous restrictions in opposite positions:
        // 6a. `A ⊑ ∃p.B` (RHS existential: inside QL, outside RL!)
        let b_rhs = oxrdf::BlankNode::new_unchecked("rhs_ex");
        let rhs_existential = vec![
            q_iri("A", owl_vocab::RDF_TYPE, owl_vocab::OWL_CLASS),
            q_iri("B", owl_vocab::RDF_TYPE, owl_vocab::OWL_CLASS),
            q_iri("p", owl_vocab::RDF_TYPE, owl_vocab::OWL_OBJECT_PROPERTY),
            Quad::new(
                nn("A"),
                nn(owl_vocab::RDFS_SUB_CLASS_OF),
                Term::BlankNode(b_rhs.clone()),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                b_rhs.clone(),
                nn(owl_vocab::RDF_TYPE),
                Term::NamedNode(nn(owl_vocab::OWL_RESTRICTION)),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                b_rhs.clone(),
                nn(owl_vocab::OWL_ON_PROPERTY),
                Term::NamedNode(nn("p")),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                b_rhs,
                nn(owl_vocab::OWL_SOME_VALUES_FROM),
                Term::NamedNode(nn("B")),
                GraphName::DefaultGraph,
            ),
        ];
        // Materialize: Row 2 -> Phase 1 resolves to owl-rl with outside-RL disclosure.
        let d_rhs_mat = assert_shuffle_invariant(&rhs_existential, &inputs, mat.clone());
        assert_eq!(d_rhs_mat.resolved_profile, Profile::OwlRl);
        assert_eq!(d_rhs_mat.matched_row, RouteRow::OwlDlAsRl);
        assert_eq!(d_rhs_mat.coverage.outside_rl_axioms, 1);
        assert!(
            d_rhs_mat
                .route_reasons
                .contains(&"owl-axioms-outside-rl".to_string())
        );
        // QueryOnly: Row 1 -> owl-ql EVEN when a fresh owl-rl materialization exists!
        let d_rhs_q = assert_shuffle_invariant(
            &rhs_existential,
            &inputs,
            RouteIntent::QueryOnly {
                allow_materialized: true,
                fresh_materialized_profile: Some(Profile::OwlRl),
            },
        );
        assert_eq!(d_rhs_q.resolved_profile, Profile::OwlQl);
        assert_eq!(d_rhs_q.matched_row, RouteRow::OwlQl);

        // 6b. `∃p.B ⊑ A` (LHS existential with non-Thing filler: inside RL, outside QL!)
        let b_lhs = oxrdf::BlankNode::new_unchecked("lhs_ex");
        let lhs_existential = vec![
            q_iri("A", owl_vocab::RDF_TYPE, owl_vocab::OWL_CLASS),
            q_iri("B", owl_vocab::RDF_TYPE, owl_vocab::OWL_CLASS),
            q_iri("p", owl_vocab::RDF_TYPE, owl_vocab::OWL_OBJECT_PROPERTY),
            Quad::new(
                b_lhs.clone(),
                nn(owl_vocab::RDFS_SUB_CLASS_OF),
                Term::NamedNode(nn("A")),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                b_lhs.clone(),
                nn(owl_vocab::RDF_TYPE),
                Term::NamedNode(nn(owl_vocab::OWL_RESTRICTION)),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                b_lhs.clone(),
                nn(owl_vocab::OWL_ON_PROPERTY),
                Term::NamedNode(nn("p")),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                b_lhs,
                nn(owl_vocab::OWL_SOME_VALUES_FROM),
                Term::NamedNode(nn("B")),
                GraphName::DefaultGraph,
            ),
        ];
        let d_lhs_mat = assert_shuffle_invariant(&lhs_existential, &inputs, mat.clone());
        assert_eq!(d_lhs_mat.resolved_profile, Profile::OwlRl);
        assert_eq!(d_lhs_mat.matched_row, RouteRow::OwlRl);
        assert_eq!(d_lhs_mat.coverage.outside_rl_axioms, 0);
        let d_lhs_q = assert_shuffle_invariant(&lhs_existential, &inputs, query_only.clone());
        assert_eq!(d_lhs_q.resolved_profile, Profile::OwlRl);
        assert_eq!(d_lhs_q.matched_row, RouteRow::OwlRl);
        assert_eq!(d_lhs_q.coverage.outside_ql_axioms, 1);

        // 7. `owl:sameAs` QL probe (Fable steer #6): blocks Row 1 -> Row 3 (`owl-rl`).
        let mut with_same_as = ql_and_rl.clone();
        with_same_as.push(q_iri("fido", owl_vocab::OWL_SAME_AS, "fido2"));
        let d_same_as = assert_shuffle_invariant(&with_same_as, &inputs, query_only.clone());
        assert_eq!(d_same_as.resolved_profile, Profile::OwlRl);
        assert!(d_same_as.coverage.has_same_as);
        assert!(
            d_same_as
                .route_reasons
                .contains(&"ql-blocked-by-same-as".to_string())
        );

        // 8. Malformed QL restriction (missing owl:onProperty): blocks Row 1 & Row 2 -> Row 3.
        let b_bad = oxrdf::BlankNode::new_unchecked("bad_r");
        let malformed_ql = vec![
            q_iri("A", owl_vocab::RDF_TYPE, owl_vocab::OWL_CLASS),
            Quad::new(
                nn("A"),
                nn(owl_vocab::RDFS_SUB_CLASS_OF),
                Term::BlankNode(b_bad.clone()),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                b_bad.clone(),
                nn(owl_vocab::RDF_TYPE),
                Term::NamedNode(nn(owl_vocab::OWL_RESTRICTION)),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                b_bad,
                nn(owl_vocab::OWL_SOME_VALUES_FROM),
                Term::NamedNode(nn("B")),
                GraphName::DefaultGraph,
            ),
        ];
        let d_bad = assert_shuffle_invariant(&malformed_ql, &inputs, query_only);
        assert_eq!(d_bad.resolved_profile, Profile::OwlRl);
        assert_eq!(d_bad.matched_row, RouteRow::OwlRl);
        assert_eq!(d_bad.coverage.outside_rl_axioms, 0);
        assert!(d_bad.coverage.unmapped_triples > 0);
        assert!(
            d_bad
                .route_reasons
                .contains(&"malformed-owl-structure".to_string())
        );
    }

    #[test]
    fn graph_selection_import_cycles_missing_imports_and_inferred_exclusion() {
        let store = mem_store();
        let g_data = format!("{EX}data");
        let g_onto = format!("{EX}onto");
        let g_imp = format!("{EX}imp");
        let g_other = format!("{EX}other");

        // Load OWL into an unrelated graph `g_other` — must NOT affect `g_data`.
        load_quads(
            &store,
            &[
                q_named(
                    &g_other,
                    "Z",
                    owl_vocab::RDF_TYPE,
                    Term::NamedNode(nn(owl_vocab::OWL_CLASS)),
                ),
                q_named(
                    &g_data,
                    "fido",
                    owl_vocab::RDF_TYPE,
                    Term::NamedNode(nn("Dog")),
                ),
                // Import cycle: g_onto -> g_imp -> g_onto, plus import targeting INFERRED_GRAPH!
                q_named(
                    &g_onto,
                    "ont1",
                    owl_vocab::OWL_IMPORTS,
                    Term::NamedNode(nn(&g_imp)),
                ),
                q_named(
                    &g_onto,
                    "ont1",
                    owl_vocab::OWL_IMPORTS,
                    Term::NamedNode(nn(INFERRED_GRAPH)),
                ),
                q_named(
                    &g_onto,
                    "Dog",
                    owl_vocab::RDF_TYPE,
                    Term::NamedNode(nn(owl_vocab::OWL_CLASS)),
                ),
                q_named(
                    &g_onto,
                    "Dog",
                    owl_vocab::RDFS_SUB_CLASS_OF,
                    Term::NamedNode(nn("Animal")),
                ),
                // Also put an OWL axiom inside INFERRED_GRAPH to prove it is never read back.
                q_named(
                    INFERRED_GRAPH,
                    "Fake",
                    owl_vocab::OWL_SAME_AS,
                    Term::NamedNode(nn("Fake2")),
                ),
            ],
        );

        let inputs = Inputs {
            data_graphs: vec![GraphRef::Named(g_data.clone())],
            ontology_graphs: vec![GraphRef::Named(g_onto.clone())],
            imports: ImportMode::Dataset,
            ..Default::default()
        };

        // While g_imp is missing, unresolved import blocks Row 1 (owl-ql) -> falls to owl-rl.
        let q_intent = RouteIntent::QueryOnly {
            allow_materialized: false,
            fresh_materialized_profile: None,
        };
        let d1 = route_store(&store, &inputs, q_intent.clone());
        assert!(d1.coverage.has_unresolved_imports);
        assert!(!d1.coverage.has_same_as, "INFERRED_GRAPH must be excluded");
        assert_eq!(d1.resolved_profile, Profile::OwlRl);
        assert!(d1.route_reasons.contains(&"unresolved-import".to_string()));

        // Now load g_imp with a cycle back to g_onto and a valid QL class declaration.
        load_quads(
            &store,
            &[
                q_named(
                    &g_imp,
                    "ont2",
                    owl_vocab::OWL_IMPORTS,
                    Term::NamedNode(nn(&g_onto)),
                ),
                q_named(
                    &g_imp,
                    "Animal",
                    owl_vocab::RDF_TYPE,
                    Term::NamedNode(nn(owl_vocab::OWL_CLASS)),
                ),
            ],
        );
        let d2 = route_store(&store, &inputs, q_intent);
        assert!(!d2.coverage.has_unresolved_imports);
        assert!(
            !d2.coverage.has_same_as,
            "INFERRED_GRAPH must stay excluded"
        );
        assert_eq!(d2.resolved_profile, Profile::OwlQl);
    }

    #[test]
    fn promotion_ceiling_caps_upward_promotion_and_allows_demotion() {
        let store = mem_store();
        load_quads(
            &store,
            &[q_iri("Dog", owl_vocab::RDF_TYPE, owl_vocab::OWL_CLASS)],
        );
        let d = route_store_opts(
            &store,
            &Inputs::default(),
            RouteIntent::Materialize,
            &RouteOptions {
                promotion_ceiling: Some(Profile::Rdfs),
            },
        );
        assert_eq!(d.resolved_profile, Profile::Rdfs);
        assert!(
            d.route_reasons
                .contains(&"promotion-capped-by-ceiling".to_string())
        );

        // Demotion below ceiling is never blocked.
        let store2 = mem_store();
        load_quads(&store2, &[q_iri("fido", owl_vocab::RDF_TYPE, "Dog")]);
        let d2 = route_store_opts(
            &store2,
            &Inputs::default(),
            RouteIntent::Materialize,
            &RouteOptions {
                promotion_ceiling: Some(Profile::Rdfs),
            },
        );
        assert_eq!(d2.resolved_profile, Profile::RdfsSimple);
        assert!(
            !d2.route_reasons
                .contains(&"promotion-capped-by-ceiling".to_string())
        );
    }

    #[test]
    fn full_promotion_demotion_lifecycle_matches_fresh_explicit_runs() {
        let store = mem_store();
        let mut maintainer = ReasonerMaintainer::new_request(
            ProfileRequest::Auto,
            Extras::default(),
            Inputs::default(),
        );

        let base_quads = vec![
            q_iri("Dog", owl_vocab::RDFS_SUB_CLASS_OF, "Animal"),
            q_iri("fido", owl_vocab::RDF_TYPE, "Dog"),
            q_def(
                "fido",
                owl_vocab::RDFS_LABEL,
                Term::Literal(Literal::new_simple_literal("Fido")),
            ),
        ];
        let rdfs_trigger = vec![q_iri("Dog", owl_vocab::RDF_TYPE, owl_vocab::RDFS_CLASS)];
        let owl_triggers = vec![
            q_iri("Dog", owl_vocab::RDF_TYPE, owl_vocab::OWL_CLASS),
            q_iri(
                "anc",
                owl_vocab::RDF_TYPE,
                owl_vocab::OWL_TRANSITIVE_PROPERTY,
            ),
            q_iri("a", "anc", "b"),
            q_iri("b", "anc", "c"),
        ];

        // 1. Start in rdfs-simple.
        load_quads(&store, &base_quads);
        let r1 = maintainer
            .maintain(&store, &MaintenanceRequest::default())
            .unwrap();
        assert_eq!(r1.current_state.program.profile, "rdfs-simple");
        assert_eq!(
            inferred_triples(&store),
            fresh_explicit_inferred(&base_quads, &Profile::RdfsSimple)
        );

        // 2. Promote rdfs-simple -> rdfs.
        load_quads(&store, &rdfs_trigger);
        // IncrementalOnly must refuse with ProgramChanged.
        let strict_err = maintainer
            .maintain(
                &store,
                &MaintenanceRequest {
                    mode: MaintenanceMode::IncrementalOnly,
                    ..Default::default()
                },
            )
            .unwrap_err();
        let refused = strict_err
            .downcast_ref::<FallbackRefused>()
            .expect("expected FallbackRefused");
        assert_eq!(refused.0, FallbackReason::ProgramChanged);

        let r2 = maintainer
            .maintain(&store, &MaintenanceRequest::default())
            .unwrap();
        assert_eq!(r2.current_state.program.profile, "rdfs");
        assert_eq!(r2.executed_method, Method::Full);
        assert_eq!(r2.fallback_reason, Some(FallbackReason::ProgramChanged));
        let mut expected_quads = base_quads.clone();
        expected_quads.extend(rdfs_trigger.clone());
        assert_eq!(
            inferred_triples(&store),
            fresh_explicit_inferred(&expected_quads, &Profile::Rdfs)
        );

        // 3. Promote rdfs -> owl-rl (must drop RDFS-only axiomatic triples!).
        load_quads(&store, &owl_triggers);
        let r3 = maintainer
            .maintain(&store, &MaintenanceRequest::default())
            .unwrap();
        assert_eq!(r3.current_state.program.profile, "owl-rl");
        assert_eq!(r3.executed_method, Method::Full);
        assert_eq!(r3.fallback_reason, Some(FallbackReason::ProgramChanged));
        expected_quads.extend(owl_triggers.clone());
        assert_eq!(
            inferred_triples(&store),
            fresh_explicit_inferred(&expected_quads, &Profile::OwlRl)
        );

        // 4. Demote owl-rl -> rdfs (must drop OWL-RL inferences and restore RDFS axiomatic triples).
        remove_quads(&store, &owl_triggers);
        let r4 = maintainer
            .maintain(&store, &MaintenanceRequest::default())
            .unwrap();
        assert_eq!(r4.current_state.program.profile, "rdfs");
        assert_eq!(r4.executed_method, Method::Full);
        assert_eq!(r4.fallback_reason, Some(FallbackReason::ProgramChanged));
        let mut rdfs_quads = base_quads.clone();
        rdfs_quads.extend(rdfs_trigger.clone());
        assert_eq!(
            inferred_triples(&store),
            fresh_explicit_inferred(&rdfs_quads, &Profile::Rdfs)
        );

        // 5. Demote rdfs -> rdfs-simple (must drop ALL RDFS axiomatic triples!).
        remove_quads(&store, &rdfs_trigger);
        let r5 = maintainer
            .maintain(&store, &MaintenanceRequest::default())
            .unwrap();
        assert_eq!(r5.current_state.program.profile, "rdfs-simple");
        assert_eq!(r5.executed_method, Method::Full);
        assert_eq!(r5.fallback_reason, Some(FallbackReason::ProgramChanged));
        assert_eq!(
            inferred_triples(&store),
            fresh_explicit_inferred(&base_quads, &Profile::RdfsSimple)
        );

        // 6. Edit that preserves resolved profile (`rdfs-simple`) runs INCREMENTALLY!
        let extra = vec![q_iri("rex", owl_vocab::RDF_TYPE, "Dog")];
        load_quads(&store, &extra);
        let r6 = maintainer
            .maintain(&store, &MaintenanceRequest::default())
            .unwrap();
        assert_eq!(r6.current_state.program.profile, "rdfs-simple");
        assert_eq!(r6.executed_method, Method::Incremental);
        let mut final_quads = base_quads;
        final_quads.extend(extra);
        assert_eq!(
            inferred_triples(&store),
            fresh_explicit_inferred(&final_quads, &Profile::RdfsSimple)
        );
    }

    #[test]
    fn writer_lock_resolver_hook_and_cancellation() {
        let store = mem_store();
        load_quads(&store, &[q_iri("fido", owl_vocab::RDF_TYPE, "Dog")]);
        let called = Arc::new(AtomicBool::new(false));
        let called2 = called.clone();
        let report = crate::materialize_request_incremental(
            &store,
            &ProfileRequest::Auto,
            &Extras::default(),
            crate::Incremental::default(),
            &ReasonOptions {
                resolve_profile: Some(Arc::new(move |snap, _resolved| {
                    called2.store(true, std::sync::atomic::Ordering::Relaxed);
                    Ok(RouteDecision {
                        requested_profile: "auto".into(),
                        resolved_profile: Profile::RdfsSimple,
                        router_version: ROUTER_VERSION,
                        matched_row: RouteRow::RdfsSimple,
                        route_reasons: vec!["custom-hook".into()],
                        source_commit: snap.commit,
                        coverage: RouteCoverage::default(),
                        warnings: Vec::new(),
                    })
                })),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(called.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(report.profile, "rdfs-simple");
        assert_eq!(report.requested_profile.as_deref(), Some("auto"));
        assert_eq!(report.resolved_profile.as_deref(), Some("rdfs-simple"));
        assert_eq!(report.router_version, Some(ROUTER_VERSION));
        assert_eq!(report.route_reasons, vec!["custom-hook".to_string()]);
        assert!(report.source_commit.is_some());
        assert!(report.program_digest.is_some());

        // Cancelled flag stops routing cleanly before materialization.
        let cancel = Arc::new(AtomicBool::new(true));
        let err = crate::materialize_request_incremental(
            &store,
            &ProfileRequest::Auto,
            &Extras::default(),
            crate::Incremental::default(),
            &ReasonOptions {
                cancel: Some(cancel),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"), "{err}");
    }

    #[test]
    fn standalone_anonymous_class_assertion_blocks_ql() {
        let store = mem_store();
        let anon = oxrdf::BlankNode::new_unchecked("standalone_class");
        load_quads(
            &store,
            &[
                q_iri("Dog", owl_vocab::RDF_TYPE, owl_vocab::OWL_CLASS),
                q_iri("Animal", owl_vocab::RDF_TYPE, owl_vocab::OWL_CLASS),
                q_iri("Dog", owl_vocab::RDFS_SUB_CLASS_OF, "Animal"),
                // Standalone `:x rdf:type _:c` where `_:c` is never a structural subject.
                q_def("fido", owl_vocab::RDF_TYPE, Term::BlankNode(anon)),
            ],
        );
        let snap = store.snapshot();
        let inputs = Inputs::default();
        let resolved = crate::inputs::resolve(&snap, &inputs);
        let ids = resolved.ids(&snap);
        let decision = route_request_with_memory(
            &snap,
            &resolved,
            &ids,
            &ProfileRequest::Auto,
            RouteIntent::QueryOnly {
                allow_materialized: false,
                fresh_materialized_profile: None,
            },
            &RouteOptions::default(),
            None,
            None,
            &|| Ok(()),
        )
        .unwrap();
        assert!(decision.coverage.has_anon_class_assertion);
        assert_eq!(decision.resolved_profile, Profile::OwlRl);
        assert!(
            decision
                .route_reasons
                .iter()
                .any(|r| r == "ql-blocked-by-anonymous-class-assertion"),
            "expected ql-blocked-by-anonymous-class-assertion, got {:?}",
            decision.route_reasons
        );
    }

    #[test]
    fn ql_global_violation_past_64_benign_violations_still_blocks_ql() {
        let store = mem_store();
        let mut quads = Vec::new();
        // 70 undeclared-class subClassOf axioms generate >64 benign `§5.8.1` axiom
        // violations that the router ignores for lenient recovery.
        for i in 0..70 {
            quads.push(q_iri(
                &format!("Sub{i}"),
                owl_vocab::RDFS_SUB_CLASS_OF,
                &format!("Sup{i}"),
            ));
        }
        // Plus one real OWL 2 DL/QL global violation (conflicting property declarations,
        // emitted in `dl.finish()` AFTER all axiom violations).
        quads.push(q_iri(
            "conflictProp",
            owl_vocab::RDF_TYPE,
            owl_vocab::OWL_OBJECT_PROPERTY,
        ));
        quads.push(q_iri(
            "conflictProp",
            owl_vocab::RDF_TYPE,
            owl_vocab::OWL_DATATYPE_PROPERTY,
        ));
        load_quads(&store, &quads);

        let snap = store.snapshot();
        let inputs = Inputs::default();
        let resolved = crate::inputs::resolve(&snap, &inputs);
        let ids = resolved.ids(&snap);
        let decision = route_request_with_memory(
            &snap,
            &resolved,
            &ids,
            &ProfileRequest::Auto,
            RouteIntent::QueryOnly {
                allow_materialized: false,
                fresh_materialized_profile: None,
            },
            &RouteOptions::default(),
            None,
            None,
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(
            decision.resolved_profile,
            Profile::OwlRl,
            "real global violation past 64 benign violations must block owl-ql"
        );
        assert!(
            decision
                .route_reasons
                .iter()
                .any(|r| r == "ql-outside-profile"),
            "expected ql-outside-profile, got {:?}",
            decision.route_reasons
        );
    }

    #[test]
    fn routing_admits_payloads_and_live_graph_and_quad_buffers_together() {
        fn run(quad: Quad, budget: &Arc<Budget>) -> anyhow::Result<RouteDecision> {
            let store = mem_store();
            let mut inputs = Inputs::default();
            if let GraphName::NamedNode(g) = &quad.graph_name {
                inputs.data_graphs = vec![GraphRef::Named(g.as_str().to_owned())];
            }
            load_quads(&store, &[quad]);
            let snap = store.snapshot();
            let resolved = crate::inputs::resolve(&snap, &inputs);
            route_request(
                &snap,
                &resolved,
                &resolved.ids(&snap),
                &ProfileRequest::Auto,
                RouteIntent::QueryOnly {
                    allow_materialized: false,
                    fresh_materialized_profile: None,
                },
                &RouteOptions::default(),
                budget,
                &|| Ok(()),
            )
        }
        let sub = owl_vocab::RDFS_SUB_CLASS_OF;
        let small = Budget::new(Some(4096));
        assert_eq!(
            run(q_iri("A", sub, "B"), &small).unwrap().resolved_profile,
            Profile::RdfsSimple
        );
        let err = run(q_iri(&"a".repeat(64 << 10), sub, "B"), &small).unwrap_err();
        assert!(err.is::<crate::MemoryLimitExceeded>(), "{err:#}");

        // The graph alone fits. One structural quad alone fits. Their
        // reservations overlap before any structural terms are decoded.
        let graph = format!("urn:{}", "g".repeat(1800));
        let limit = Some(2450);
        let labels = Budget::new(limit);
        run(q_named(&graph, "A", "p", nn("B").into()), &labels).unwrap();
        run(q_iri("A", sub, "B"), &Budget::new(limit)).unwrap();
        let both = Budget::new(limit);
        let err = run(q_named(&graph, "A", sub, nn("B").into()), &both).unwrap_err();
        assert!(err.is::<crate::MemoryLimitExceeded>(), "{err:#}");
        assert_eq!(
            both.peak(),
            labels.peak(),
            "refuse before retaining the first quad"
        );
        assert_eq!(both.used(), 0);
    }

    #[test]
    fn router_and_ql_datatype_closure_enforce_tight_budget_and_32_step_cancellation() {
        let store = mem_store();
        let mut quads = Vec::new();
        let xsd_types = [
            "http://www.w3.org/2001/XMLSchema#decimal",
            "http://www.w3.org/2001/XMLSchema#integer",
            "http://www.w3.org/2001/XMLSchema#long",
            "http://www.w3.org/2001/XMLSchema#int",
            "http://www.w3.org/2001/XMLSchema#short",
            "http://www.w3.org/2001/XMLSchema#byte",
            "http://www.w3.org/2001/XMLSchema#nonNegativeInteger",
            "http://www.w3.org/2001/XMLSchema#positiveInteger",
            "http://www.w3.org/2001/XMLSchema#unsignedLong",
            "http://www.w3.org/2001/XMLSchema#unsignedInt",
            "http://www.w3.org/2001/XMLSchema#unsignedShort",
            "http://www.w3.org/2001/XMLSchema#unsignedByte",
        ];
        for i in 0..80 {
            quads.push(q_iri(
                &format!("C{i}"),
                owl_vocab::RDF_TYPE,
                owl_vocab::OWL_CLASS,
            ));
            quads.push(q_iri(
                &format!("C{i}"),
                owl_vocab::RDFS_SUB_CLASS_OF,
                &format!("D{i}"),
            ));
            quads.push(q_iri(
                &format!("D{i}"),
                owl_vocab::RDF_TYPE,
                owl_vocab::OWL_CLASS,
            ));
        }
        // Add data properties with narrower/broader datatype existentials to exercise
        // `Tbox::close_datatypes_polled`.
        for (pi, dt_narrow) in xsd_types.iter().enumerate() {
            let prop = format!("dp{pi}");
            quads.push(q_iri(
                &prop,
                owl_vocab::RDF_TYPE,
                owl_vocab::OWL_DATATYPE_PROPERTY,
            ));
            quads.push(q_iri(&prop, owl_vocab::RDFS_RANGE, dt_narrow));
            let b_left = oxrdf::BlankNode::new_unchecked(format!("r_left_{pi}"));
            quads.push(Quad::new(
                b_left.clone(),
                nn(owl_vocab::RDF_TYPE),
                Term::NamedNode(nn(owl_vocab::OWL_RESTRICTION)),
                GraphName::DefaultGraph,
            ));
            quads.push(Quad::new(
                b_left.clone(),
                nn(owl_vocab::OWL_ON_PROPERTY),
                Term::NamedNode(nn(&prop)),
                GraphName::DefaultGraph,
            ));
            quads.push(Quad::new(
                b_left.clone(),
                nn(owl_vocab::OWL_SOME_VALUES_FROM),
                Term::NamedNode(nn(xsd_types[0])),
                GraphName::DefaultGraph,
            ));
            quads.push(Quad::new(
                b_left,
                nn(owl_vocab::RDFS_SUB_CLASS_OF),
                Term::NamedNode(nn("C0")),
                GraphName::DefaultGraph,
            ));
            let b_right = oxrdf::BlankNode::new_unchecked(format!("r_right_{pi}"));
            quads.push(Quad::new(
                b_right.clone(),
                nn(owl_vocab::RDF_TYPE),
                Term::NamedNode(nn(owl_vocab::OWL_RESTRICTION)),
                GraphName::DefaultGraph,
            ));
            quads.push(Quad::new(
                b_right.clone(),
                nn(owl_vocab::OWL_ON_PROPERTY),
                Term::NamedNode(nn(&prop)),
                GraphName::DefaultGraph,
            ));
            quads.push(Quad::new(
                b_right.clone(),
                nn(owl_vocab::OWL_SOME_VALUES_FROM),
                Term::NamedNode(nn(dt_narrow)),
                GraphName::DefaultGraph,
            ));
            quads.push(q_def(
                "C0",
                owl_vocab::RDFS_SUB_CLASS_OF,
                Term::BlankNode(b_right),
            ));
        }
        load_quads(&store, &quads);

        let snap = store.snapshot();
        let inputs = Inputs::default();
        let resolved = crate::inputs::resolve(&snap, &inputs);
        let ids = resolved.ids(&snap);

        // 1. Tight memory budget fails cleanly with MemoryLimitExceeded during routing.
        let oom_err = route_request_with_memory(
            &snap,
            &resolved,
            &ids,
            &ProfileRequest::Auto,
            RouteIntent::QueryOnly {
                allow_materialized: false,
                fresh_materialized_profile: None,
            },
            &RouteOptions::default(),
            Some(512),
            None,
            &|| Ok(()),
        )
        .unwrap_err();
        assert!(
            oom_err
                .downcast_ref::<crate::MemoryLimitExceeded>()
                .is_some(),
            "expected MemoryLimitExceeded, got: {oom_err:#}"
        );

        // 2. Mid-flight cancellation triggers via 32-step polling.
        let polls = std::sync::atomic::AtomicUsize::new(0);
        let cancel_err = route_request_with_memory(
            &snap,
            &resolved,
            &ids,
            &ProfileRequest::Auto,
            RouteIntent::QueryOnly {
                allow_materialized: false,
                fresh_materialized_profile: None,
            },
            &RouteOptions::default(),
            None,
            None,
            &|| {
                if polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 4 {
                    anyhow::bail!("cancelled mid-route");
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert!(
            cancel_err.to_string().contains("cancelled mid-route"),
            "expected mid-route cancellation, got: {cancel_err:#}"
        );

        // 3. Direct Tbox::from_ontology_checked_with_budget test for QL datatype closure:
        //    build an ontology with many DataSomeValuesFrom pairs so close_datatypes_polled's
        //    nested loop crosses multiple 32-step boundaries and charges memory admission.
        let mut triples = Vec::new();
        for i in 0..40 {
            let prop = NamedNode::new_unchecked(format!("{EX}p{i}"));
            let cls = NamedNode::new_unchecked(format!("{EX}K{i}"));
            triples.push(Triple::new(
                prop.clone(),
                NamedNode::new_unchecked(owl_vocab::RDF_TYPE),
                NamedNode::new_unchecked(owl_vocab::OWL_DATATYPE_PROPERTY),
            ));
            triples.push(Triple::new(
                cls.clone(),
                NamedNode::new_unchecked(owl_vocab::RDF_TYPE),
                NamedNode::new_unchecked(owl_vocab::OWL_CLASS),
            ));
            let narrow_dt = NamedNode::new_unchecked(xsd_types[i % xsd_types.len()]);
            let broad_dt = NamedNode::new_unchecked(xsd_types[0]);
            let br_r = oxrdf::BlankNode::new_unchecked(format!("tr_{i}"));
            triples.push(Triple::new(
                br_r.clone(),
                NamedNode::new_unchecked(owl_vocab::RDF_TYPE),
                NamedNode::new_unchecked(owl_vocab::OWL_RESTRICTION),
            ));
            triples.push(Triple::new(
                br_r.clone(),
                NamedNode::new_unchecked(owl_vocab::OWL_ON_PROPERTY),
                prop.clone(),
            ));
            triples.push(Triple::new(
                br_r.clone(),
                NamedNode::new_unchecked(owl_vocab::OWL_SOME_VALUES_FROM),
                narrow_dt,
            ));
            triples.push(Triple::new(
                cls.clone(),
                NamedNode::new_unchecked(owl_vocab::RDFS_SUB_CLASS_OF),
                br_r,
            ));
            let br_l = oxrdf::BlankNode::new_unchecked(format!("tl_{i}"));
            triples.push(Triple::new(
                br_l.clone(),
                NamedNode::new_unchecked(owl_vocab::RDF_TYPE),
                NamedNode::new_unchecked(owl_vocab::OWL_RESTRICTION),
            ));
            triples.push(Triple::new(
                br_l.clone(),
                NamedNode::new_unchecked(owl_vocab::OWL_ON_PROPERTY),
                prop,
            ));
            triples.push(Triple::new(
                br_l.clone(),
                NamedNode::new_unchecked(owl_vocab::OWL_SOME_VALUES_FROM),
                broad_dt,
            ));
            triples.push(Triple::new(
                br_l,
                NamedNode::new_unchecked(owl_vocab::RDFS_SUB_CLASS_OF),
                cls,
            ));
        }
        let ontology = sparkles_owl::read::read_graph(
            triples,
            ReadOptions {
                mode: Mode::Lenient,
                terminology_only: true,
                max_diagnostics: 100,
            },
        );
        // Tight budget rejects TBox + datatype closure.
        let tight = Budget::new(Some(256));
        let tbox_oom =
            Tbox::from_ontology_checked_with_budget(&ontology, &tight, &|| Ok(())).unwrap_err();
        assert!(
            tbox_oom
                .downcast_ref::<crate::MemoryLimitExceeded>()
                .is_some(),
            "expected MemoryLimitExceeded in Tbox::from_ontology_checked_with_budget, got: {tbox_oom:#}"
        );
        // End-to-end polling. The direct closure test isolates its nested walk.
        let unlimited = Budget::new(None);
        let total_polls = std::sync::atomic::AtomicUsize::new(0);
        Tbox::from_ontology_checked_with_budget(&ontology, &unlimited, &|| {
            total_polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        })
        .unwrap();
        let n_polls = total_polls.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            n_polls >= 10,
            "expected frequent 32-step polling across TBox and datatype closure, got only {n_polls} polls"
        );
        let cancel_at = n_polls / 2;
        let seen = std::sync::atomic::AtomicUsize::new(0);
        let tbox_cancel = Tbox::from_ontology_checked_with_budget(&ontology, &unlimited, &|| {
            if seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= cancel_at {
                anyhow::bail!("cancelled in ql build");
            }
            Ok(())
        })
        .unwrap_err();
        assert!(
            tbox_cancel.to_string().contains("cancelled in ql build"),
            "{tbox_cancel:#}"
        );
    }
}
