//! Compact union-find equivalence components for OWL 2 RL symmetric+transitive
//! object properties.
//!
//! In OWL 2 RL, a property `p` declared both `owl:SymmetricProperty` and
//! `owl:TransitiveProperty` (with IRI/blank-node endpoints only and no outgoing
//! subproperty/inverse/chain/key/cardinality/alias dependencies) partitions its active
//! resources into disjoint equivalence components. Explicitly materializing each
//! component `C` writes `|C|^2` triples into the derived tier and exhausts `u32` row
//! space and memory on large cliques.
//!
//! [`PredicateComponents`] keeps each admitted predicate `p` as a dense union-find
//! structure with `O(|V|)` memory, evaluates all `O(|C|)` component-level OWL 2 RL
//! rules (`rdf1`, `prp-dom`, `prp-rng`, `cls-svf1`, `cls-svf2`, `cls-avf`, `cls-hv2`)
//! directly over active components, continuously validates eligibility across initial
//! data, ordinary rule heads, closure steps, and `owl:sameAs` events, and restarts
//! cleanly with `p` disabled if any unsupported usage of `p` appears.

use crate::budget::{Budget, BudgetFailure, Held, table_bytes, table_capacity, table_grown};
use crate::builtins::same_value;
use crate::engine::{CHead, CRule, Slot};
use crate::facts::{Base, Memo};
use crate::graph::{Graph, Triple};
use crate::terms::{Kind, Terms};
use oxrdf::vocab::{rdf, rdfs, xsd};
use oxrdf::{Literal, NamedNode, Term};
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::id::{Id, Tag};
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const OWL_SYMMETRIC_PROPERTY: &str = "http://www.w3.org/2002/07/owl#SymmetricProperty";
const OWL_TRANSITIVE_PROPERTY: &str = "http://www.w3.org/2002/07/owl#TransitiveProperty";
const OWL_FUNCTIONAL_PROPERTY: &str = "http://www.w3.org/2002/07/owl#FunctionalProperty";
const OWL_INVERSE_FUNCTIONAL_PROPERTY: &str =
    "http://www.w3.org/2002/07/owl#InverseFunctionalProperty";
const OWL_INVERSE_OF: &str = "http://www.w3.org/2002/07/owl#inverseOf";
const OWL_EQUIVALENT_PROPERTY: &str = "http://www.w3.org/2002/07/owl#equivalentProperty";
const OWL_SAME_AS: &str = "http://www.w3.org/2002/07/owl#sameAs";
const OWL_THING: &str = "http://www.w3.org/2002/07/owl#Thing";
const OWL_ON_PROPERTY: &str = "http://www.w3.org/2002/07/owl#onProperty";
const OWL_SOME_VALUES_FROM: &str = "http://www.w3.org/2002/07/owl#someValuesFrom";
const OWL_ALL_VALUES_FROM: &str = "http://www.w3.org/2002/07/owl#allValuesFrom";
const OWL_HAS_VALUE: &str = "http://www.w3.org/2002/07/owl#hasValue";
const OWL_MAX_CARDINALITY: &str = "http://www.w3.org/2002/07/owl#maxCardinality";
const OWL_MAX_QUALIFIED_CARDINALITY: &str = "http://www.w3.org/2002/07/owl#maxQualifiedCardinality";
const OWL_PROPERTY_CHAIN_AXIOM: &str = "http://www.w3.org/2002/07/owl#propertyChainAxiom";
const OWL_HAS_KEY: &str = "http://www.w3.org/2002/07/owl#hasKey";
const OWL_DIFFERENT_FROM: &str = "http://www.w3.org/2002/07/owl#differentFrom";
const OWL_DISJOINT_WITH: &str = "http://www.w3.org/2002/07/owl#disjointWith";
const OWL_MEMBERS: &str = "http://www.w3.org/2002/07/owl#members";
const OWL_DISTINCT_MEMBERS: &str = "http://www.w3.org/2002/07/owl#distinctMembers";

/// Inner loop iterations between cancellation polls.
const POLL_MASK: usize = 0xFFF;

/// Returned when an admitted compact symmetric+transitive predicate encounters an
/// unsupported construct (literal endpoint, outgoing subproperty, inverse, chain/key
/// membership, functional/inverse-functional/max-one cardinality, or `owl:sameAs`
/// aliasing). The caller discards tentative state and restarts from the same snapshot
/// with [`predicate`](Self::predicate) disabled for the remainder of the run.
#[derive(Debug)]
pub(crate) struct RestartPredicateComponent {
    pub predicate: u64,
    pub reason: &'static str,
}

impl RestartPredicateComponent {
    pub(crate) fn new(predicate: u64, reason: &'static str) -> Self {
        Self { predicate, reason }
    }
}

impl std::fmt::Display for RestartPredicateComponent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "compact symmetric+transitive predicate {} fallback ({}): restarting with predicate disabled",
            self.predicate, self.reason
        )
    }
}

impl std::error::Error for RestartPredicateComponent {}

/// Exact raw and valid-RDF derived triple counts in checked `u128`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DerivedCounts {
    /// Total derived triples (including generalized triples before RDF validity filtering).
    pub raw: u128,
    /// Total valid RDF derived triples (matching N-Triples export and `infer`).
    pub valid_rdf: u128,
}

/// Precomputed vocabulary term IDs needed for OWL-RL eligibility and component rules.
#[derive(Clone, Copy, Debug)]
struct VocabIds {
    rdf_type: u64,
    rdf_property: u64,
    rdf_first: u64,
    rdf_rest: u64,
    rdf_nil: u64,
    rdfs_domain: u64,
    rdfs_range: u64,
    rdfs_sub_property_of: u64,
    owl_sym_prop: u64,
    owl_trans_prop: u64,
    owl_func_prop: u64,
    owl_inv_func_prop: u64,
    owl_inverse_of: u64,
    owl_equiv_prop: u64,
    owl_same_as: u64,
    owl_thing: u64,
    owl_on_property: u64,
    owl_some_values_from: u64,
    owl_all_values_from: u64,
    owl_has_value: u64,
    owl_max_card: u64,
    owl_max_qcard: u64,
    owl_prop_chain: u64,
    owl_has_key: u64,
    owl_different_from: u64,
    owl_disjoint_with: u64,
    owl_members: u64,
    owl_distinct_members: u64,
    lit_one_int: u64,
    chain_cell_rel: Option<u64>,
    key_cell_rel: Option<u64>,
}

impl VocabIds {
    fn new(terms: &Terms, rules: &[CRule]) -> Result<Self, BudgetFailure> {
        let iri = |s: &str| terms.id_for(&Term::NamedNode(NamedNode::new_unchecked(s)));
        let owl_prop_chain = iri(OWL_PROPERTY_CHAIN_AXIOM)?;
        let owl_has_key = iri(OWL_HAS_KEY)?;
        let mut chain_cell_rel = None;
        let mut key_cell_rel = None;
        for r in rules {
            if r.name == "prp-spo2-cell"
                && let [CHead::Triple(_, Slot::Const(rel), _)] = r.head.as_slice()
            {
                chain_cell_rel = Some(*rel);
            } else if r.name == "prp-key-cell"
                && let [CHead::Triple(_, Slot::Const(rel), _)] = r.head.as_slice()
            {
                key_cell_rel = Some(*rel);
            }
        }
        Ok(Self {
            rdf_type: terms.id_for(&Term::NamedNode(rdf::TYPE.into_owned()))?,
            rdf_property: terms.id_for(&Term::NamedNode(rdf::PROPERTY.into_owned()))?,
            rdf_first: terms.rdf_first,
            rdf_rest: terms.rdf_rest,
            rdf_nil: terms.rdf_nil,
            rdfs_domain: terms.id_for(&Term::NamedNode(rdfs::DOMAIN.into_owned()))?,
            rdfs_range: terms.id_for(&Term::NamedNode(rdfs::RANGE.into_owned()))?,
            rdfs_sub_property_of: terms
                .id_for(&Term::NamedNode(rdfs::SUB_PROPERTY_OF.into_owned()))?,
            owl_sym_prop: iri(OWL_SYMMETRIC_PROPERTY)?,
            owl_trans_prop: iri(OWL_TRANSITIVE_PROPERTY)?,
            owl_func_prop: iri(OWL_FUNCTIONAL_PROPERTY)?,
            owl_inv_func_prop: iri(OWL_INVERSE_FUNCTIONAL_PROPERTY)?,
            owl_inverse_of: iri(OWL_INVERSE_OF)?,
            owl_equiv_prop: iri(OWL_EQUIVALENT_PROPERTY)?,
            owl_same_as: iri(OWL_SAME_AS)?,
            owl_thing: iri(OWL_THING)?,
            owl_on_property: iri(OWL_ON_PROPERTY)?,
            owl_some_values_from: iri(OWL_SOME_VALUES_FROM)?,
            owl_all_values_from: iri(OWL_ALL_VALUES_FROM)?,
            owl_has_value: iri(OWL_HAS_VALUE)?,
            owl_max_card: iri(OWL_MAX_CARDINALITY)?,
            owl_max_qcard: iri(OWL_MAX_QUALIFIED_CARDINALITY)?,
            owl_prop_chain,
            owl_has_key,
            owl_different_from: iri(OWL_DIFFERENT_FROM)?,
            owl_disjoint_with: iri(OWL_DISJOINT_WITH)?,
            owl_members: iri(OWL_MEMBERS)?,
            owl_distinct_members: iri(OWL_DISTINCT_MEMBERS)?,
            lit_one_int: terms.id_for(&Term::Literal(Literal::new_typed_literal(
                "1",
                xsd::INTEGER,
            )))?,
            chain_cell_rel,
            key_cell_rel,
        })
    }

    #[inline]
    fn is_cardinality_one(&self, terms: &Terms, term_id: u64) -> bool {
        terms.kind(term_id) == Kind::Literal && same_value(terms, term_id, self.lit_one_int)
    }
}

/// Rule indices of the built-in OWL-RL program whose variable-predicate bindings for
/// admitted compact predicates are handled by [`PredicateComponents`] rather than
/// scanning `(?x ?p ?y)` triples.
#[derive(Debug)]
struct RuleIds {
    /// Rule indices where admitted compact predicates should be skipped when `?p` is bound.
    skip_rules: Vec<usize>,
    /// All constant predicates appearing in any rule atom plus reserved vocabulary.
    reserved_preds: FxHashSet<u64>,
}

impl RuleIds {
    fn new(rules: &[CRule], vocab: &VocabIds) -> Self {
        let mut skip_rules = Vec::new();
        let mut reserved_preds = FxHashSet::default();
        for &p in &[
            vocab.rdf_type,
            vocab.rdf_first,
            vocab.rdf_rest,
            vocab.owl_same_as,
            vocab.owl_different_from,
            vocab.owl_disjoint_with,
            vocab.owl_members,
            vocab.owl_distinct_members,
        ] {
            reserved_preds.insert(p);
        }
        for (i, r) in rules.iter().enumerate() {
            for a in &r.atoms {
                if let Slot::Const(p) = a.p {
                    reserved_preds.insert(p);
                }
            }
            // Only skip rules whose `(?x ?p ?y)` reading is completely replaced by
            // `PredicateComponents` (or provably vacuous for non-literal endpoints).
            // Never skip rules that produce `p` (`cls-hv1`, `prp-spo1`, `prp-spo2*`)
            // or rules whose firing triggers fallback (`prp-fp`, `prp-ifp`, `cls-max*`,
            // `prp-inv`, `prp-key*`, `eq-rep-*`).
            if matches!(
                r.name.as_str(),
                "prp-symp"
                    | "prp-trp"
                    | "prp-dom"
                    | "prp-rng"
                    | "cls-hv2"
                    | "cls-svf1"
                    | "cls-svf1-dt"
                    | "cls-svf2"
                    | "cls-avf"
                    | "dt-eq-hv2"
            ) {
                skip_rules.push(i);
            }
        }
        Self {
            skip_rules,
            reserved_preds,
        }
    }
}

/// Charge growth of `v` before reserving space for one more element.
#[inline]
pub(crate) fn push_charged<T>(v: &mut Vec<T>, x: T, held: &mut Held) -> Result<(), BudgetFailure> {
    if v.len() == v.capacity() {
        let before = v.capacity();
        let want = (before * 2).max(16);
        let elem = size_of::<T>();
        let new_bytes = want.checked_mul(elem).ok_or_else(|| {
            BudgetFailure::local(
                held.budget()
                    .used()
                    .saturating_add(held.budget().available()),
                " (compact predicate component buffer overflow)".into(),
            )
        })?;
        held.try_grow(new_bytes)?;
        v.reserve_exact(want - v.len());
        if v.capacity() > want {
            held.try_grow((v.capacity() - want) * elem)?;
        }
        held.shrink(before * elem);
    }
    v.push(x);
    Ok(())
}

/// Charge growth of `map` before inserting a new key `k`.
#[inline]
fn map_insert_charged<K: Eq + std::hash::Hash, V>(
    map: &mut FxHashMap<K, V>,
    k: K,
    v: V,
    held: &mut Held,
) -> Result<(), BudgetFailure> {
    if !map.contains_key(&k) {
        let cap = map.capacity();
        let next = table_grown(cap, map.len(), 1);
        if next != cap {
            let elem = size_of::<(K, V)>();
            let new_bytes = table_bytes(next, elem);
            let old_bytes = table_bytes(cap, elem);
            held.try_grow(new_bytes)?;
            map.reserve(1);
            let actual = table_bytes(map.capacity(), elem);
            if actual > new_bytes {
                held.try_grow(actual - new_bytes)?;
            }
            held.shrink(old_bytes);
        }
    }
    map.insert(k, v);
    Ok(())
}

/// Charge growth of `set` before inserting `x`. Returns `true` if newly inserted.
#[inline]
pub(crate) fn set_insert_charged<T: Eq + std::hash::Hash>(
    set: &mut FxHashSet<T>,
    x: T,
    held: &mut Held,
) -> Result<bool, BudgetFailure> {
    if set.contains(&x) {
        return Ok(false);
    }
    let cap = set.capacity();
    let next = table_grown(cap, set.len(), 1);
    if next != cap {
        let elem = size_of::<T>();
        let new_bytes = table_bytes(next, elem);
        let old_bytes = table_bytes(cap, elem);
        held.try_grow(new_bytes)?;
        set.reserve(1);
        let actual = table_bytes(set.capacity(), elem);
        if actual > new_bytes {
            held.try_grow(actual - new_bytes)?;
        }
        held.shrink(old_bytes);
    }
    Ok(set.insert(x))
}

#[inline]
fn is_resource_endpoint(terms: &Terms, id: u64) -> bool {
    matches!(terms.kind(id), Kind::Iri | Kind::BNode)
}

#[inline]
fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Relaxed))
}

/// Dense union-find equivalence component representation for a single admitted
/// symmetric+transitive predicate `p`.
pub(crate) struct PredicateComponent {
    predicate: u64,
    term_to_idx: FxHashMap<u64, u32>,
    nodes: Vec<u64>,
    parent: Vec<u32>,
    size: Vec<u32>,
    /// Circular linked list of dense node indices within each component (`O(1)` merge,
    /// `O(|C|)` zero-alloc member enumeration).
    next: Vec<u32>,
    /// Zero for inactive nodes, one for clean roots, two for roots already queued.
    active: Vec<u8>,
    /// Exact count of distinct asserted `(s, p, o)` triples in `base`.
    asserted_count: u64,
    /// Exact `Σ |C|^2` over all active components, maintained incrementally in checked `u128`.
    active_pair_sum: u128,
    /// Number of active components (roots with `active[r] != 0`).
    active_component_count: usize,
    /// Number of active nodes across all active components.
    active_member_count: usize,
    /// Whether `rdf1` (`(p, rdf:type, rdf:Property)`) has already been emitted.
    rdf1_emitted: bool,
    /// Dense indices of nodes that became active since the last component-rule pass.
    newly_active_nodes: Vec<u32>,
    /// Dense indices of component roots that merged or became active since the last pass.
    dirty_roots: Vec<u32>,
    /// Initial scan or new domain, range or onProperty rows for this predicate.
    schema_unscanned: bool,
    /// Domain and range classes already propagated to all previously-active members.
    known_dom_rng: FxHashSet<u64>,
    /// `someValuesFrom owl:Thing` restrictions already propagated to all previously-active members.
    known_svf2: FxHashSet<u64>,
    /// `(restriction, filler_class)` pairs for `cls-svf1` (`filler_class != owl:Thing`).
    known_svf1: FxHashSet<(u64, u64)>,
    /// Reverse index `filler_class -> [restriction, ...]` for `cls-svf1` `rdf:type` deltas.
    svf1_by_filler: FxHashMap<u64, Vec<u64>>,
    /// `(restriction, filler_class)` pairs for `cls-avf`.
    known_avf: FxHashSet<(u64, u64)>,
    /// Reverse index `restriction -> [filler_class, ...]` for `cls-avf` `rdf:type` deltas.
    avf_by_restr: FxHashMap<u64, Vec<u64>>,
    /// `(restriction, value)` pairs for `cls-hv2`.
    known_hv2: FxHashSet<(u64, u64)>,
    /// Whether any `(cell, rdf:first, p)` triple has been observed for this predicate.
    has_rdf_first: bool,
    /// Heap charge for every buffer and map owned by this component.
    held: Held,
}

impl std::fmt::Debug for PredicateComponent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PredicateComponent")
            .field("predicate", &self.predicate)
            .field("nodes", &self.nodes.len())
            .field("active_components", &self.active_component_count)
            .field("active_members", &self.active_member_count)
            .field("asserted_count", &self.asserted_count)
            .field("active_pair_sum", &self.active_pair_sum)
            .finish()
    }
}

impl PredicateComponent {
    pub(crate) fn new(predicate: u64, budget: &Arc<Budget>) -> Self {
        Self {
            predicate,
            term_to_idx: FxHashMap::default(),
            nodes: Vec::new(),
            parent: Vec::new(),
            size: Vec::new(),
            next: Vec::new(),
            active: Vec::new(),
            asserted_count: 0,
            active_pair_sum: 0,
            active_component_count: 0,
            active_member_count: 0,
            rdf1_emitted: false,
            newly_active_nodes: Vec::new(),
            dirty_roots: Vec::new(),
            schema_unscanned: true,
            known_dom_rng: FxHashSet::default(),
            known_svf2: FxHashSet::default(),
            known_svf1: FxHashSet::default(),
            svf1_by_filler: FxHashMap::default(),
            known_avf: FxHashSet::default(),
            avf_by_restr: FxHashMap::default(),
            known_hv2: FxHashSet::default(),
            has_rdf_first: false,
            held: Held::new(budget),
        }
    }

    #[inline]
    pub(crate) fn has_active(&self) -> bool {
        self.active_component_count > 0
    }

    #[inline]
    pub(crate) fn active_component_count(&self) -> usize {
        self.active_component_count
    }

    #[inline]
    pub(crate) fn active_member_count(&self) -> usize {
        self.active_member_count
    }

    #[inline]
    pub(crate) fn contains_term(&self, x: u64) -> bool {
        self.term_to_idx.contains_key(&x)
    }

    #[inline]
    fn find_const(&self, mut i: u32) -> u32 {
        while self.parent[i as usize] != i {
            i = self.parent[i as usize];
        }
        i
    }

    fn find_mut(&mut self, mut i: u32) -> u32 {
        let mut root = i;
        while self.parent[root as usize] != root {
            root = self.parent[root as usize];
        }
        while self.parent[i as usize] != root {
            let p = self.parent[i as usize];
            self.parent[i as usize] = root;
            i = p;
        }
        root
    }

    fn ensure_node(&mut self, term: u64) -> Result<u32, BudgetFailure> {
        if let Some(&idx) = self.term_to_idx.get(&term) {
            return Ok(idx);
        }
        let idx = u32::try_from(self.nodes.len()).map_err(|_| {
            BudgetFailure::local(
                self.held
                    .budget()
                    .used()
                    .saturating_add(self.held.budget().available()),
                " (compact predicate component node index overflow)".into(),
            )
        })?;
        // Pre-charge all growths before mutating any array so BudgetFailure leaves state consistent.
        push_charged(&mut self.nodes, term, &mut self.held)?;
        push_charged(&mut self.parent, idx, &mut self.held)?;
        push_charged(&mut self.size, 1, &mut self.held)?;
        push_charged(&mut self.next, idx, &mut self.held)?;
        push_charged(&mut self.active, 0, &mut self.held)?;
        map_insert_charged(&mut self.term_to_idx, term, idx, &mut self.held)?;
        Ok(idx)
    }

    /// Add edge `(u, v)` to this predicate's symmetric+transitive equivalence components.
    /// Returns `Ok(true)` if the logical closure changed (new singleton activation or merge
    /// of distinct components).
    pub(crate) fn add_edge(&mut self, u: u64, v: u64) -> anyhow::Result<bool> {
        if u == v {
            let iu = self.ensure_node(u)?;
            let r = self.find_mut(iu);
            if self.active[r as usize] != 0 {
                return Ok(false);
            }
            self.active_pair_sum = self
                .active_pair_sum
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("compact component cardinality overflow"))?;
            self.active[r as usize] = 2;
            self.active_component_count += 1;
            self.active_member_count += 1;
            push_charged(&mut self.newly_active_nodes, r, &mut self.held)?;
            push_charged(&mut self.dirty_roots, r, &mut self.held)?;
            return Ok(true);
        }
        let iu = self.ensure_node(u)?;
        let iv = self.ensure_node(v)?;
        let ru = self.find_mut(iu);
        let rv = self.find_mut(iv);
        if ru == rv {
            // Two distinct terms in the same component => size >= 2 => already active.
            debug_assert_ne!(self.active[ru as usize], 0);
            return Ok(false);
        }
        let (kept, merged) = if self.size[ru as usize] >= self.size[rv as usize] {
            (ru, rv)
        } else {
            (rv, ru)
        };
        let sk = self.size[kept as usize];
        let sm = self.size[merged as usize];
        let ak = self.active[kept as usize] != 0;
        let am = self.active[merged as usize] != 0;
        let new_size = sk
            .checked_add(sm)
            .ok_or_else(|| anyhow::anyhow!("compact component size overflow"))?;
        let old_k = if ak {
            (sk as u128).checked_mul(sk as u128)
        } else {
            Some(0)
        }
        .ok_or_else(|| anyhow::anyhow!("compact component cardinality overflow"))?;
        let old_m = if am {
            (sm as u128).checked_mul(sm as u128)
        } else {
            Some(0)
        }
        .ok_or_else(|| anyhow::anyhow!("compact component cardinality overflow"))?;
        let new_sq = (new_size as u128)
            .checked_mul(new_size as u128)
            .ok_or_else(|| anyhow::anyhow!("compact component cardinality overflow"))?;
        let updated_sum = self
            .active_pair_sum
            .checked_sub(old_k)
            .and_then(|s| s.checked_sub(old_m))
            .and_then(|s| s.checked_add(new_sq))
            .ok_or_else(|| anyhow::anyhow!("compact component cardinality overflow"))?;

        // Charge newly active nodes & dirty root before committing union.
        if !ak {
            push_charged(&mut self.newly_active_nodes, kept, &mut self.held)?;
        }
        if !am {
            push_charged(&mut self.newly_active_nodes, merged, &mut self.held)?;
        }
        // A root can absorb many endpoints before the next rule pass.
        // Keep one entry for the survivor. Entries for absorbed roots
        // are ignored when draining the queue.
        if self.active[kept as usize] != 2 {
            push_charged(&mut self.dirty_roots, kept, &mut self.held)?;
        }

        // Splice circular member lists in O(1).
        self.next.swap(kept as usize, merged as usize);
        self.parent[merged as usize] = kept;
        self.size[kept as usize] = new_size;
        self.active[kept as usize] = 2;
        self.active[merged as usize] = 0;
        self.active_pair_sum = updated_sum;
        match (ak, am) {
            (true, true) => {
                self.active_component_count -= 1;
            }
            (true, false) => {
                self.active_member_count += sm as usize;
            }
            (false, true) => {
                self.active_member_count += sk as usize;
            }
            (false, false) => {
                self.active_component_count += 1;
                self.active_member_count += (sk + sm) as usize;
            }
        }
        Ok(true)
    }

    /// Whether `(u, p, v)` is in the logical closure of `p` (asserted or derived).
    #[inline]
    pub(crate) fn contains(&self, u: u64, v: u64) -> bool {
        let (Some(&iu), Some(&iv)) = (self.term_to_idx.get(&u), self.term_to_idx.get(&v)) else {
            return false;
        };
        let ru = self.find_const(iu);
        let rv = self.find_const(iv);
        ru == rv && self.active[ru as usize] != 0
    }

    /// Active root index of `x`, or `None` if `x` is not in an active component.
    #[inline]
    pub(crate) fn root_of_active(&self, x: u64) -> Option<u32> {
        let &idx = self.term_to_idx.get(&x)?;
        let r = self.find_const(idx);
        (self.active[r as usize] != 0).then_some(r)
    }

    /// Visit every member term ID in the component rooted at `root` in `O(|C|)` with zero
    /// allocations. Callback returns `Ok(true)` to continue or `Ok(false)` to stop early.
    pub(crate) fn visit_component(
        &self,
        root: u32,
        mut f: impl FnMut(u64) -> anyhow::Result<bool>,
    ) -> anyhow::Result<bool> {
        let mut cur = root;
        loop {
            if !f(self.nodes[cur as usize])? {
                return Ok(false);
            }
            cur = self.next[cur as usize];
            if cur == root {
                return Ok(true);
            }
        }
    }

    /// Visit every active member term ID across all active components of `p`.
    pub(crate) fn visit_all_active(
        &self,
        mut f: impl FnMut(u64) -> anyhow::Result<bool>,
    ) -> anyhow::Result<bool> {
        for (i, &term) in self.nodes.iter().enumerate() {
            let r = self.find_const(i as u32);
            if self.active[r as usize] != 0 && !f(term)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Collect sorted members of the active component rooted at `root` into `out`,
    /// charging `held` before any growth and polling `cancel`.
    pub(crate) fn collect_sorted_component(
        &self,
        root: u32,
        out: &mut Vec<u64>,
        held: &mut Held,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<()> {
        if is_cancelled(cancel) {
            anyhow::bail!("reasoning cancelled");
        }
        out.clear();
        let need = self.size[root as usize] as usize;
        if need > out.capacity() {
            let old = out.capacity();
            let elem = size_of::<u64>();
            let new_bytes = need.checked_mul(elem).ok_or_else(|| {
                BudgetFailure::local(
                    held.budget()
                        .used()
                        .saturating_add(held.budget().available()),
                    " (compact component sorted member view overflow)".into(),
                )
            })?;
            held.try_grow(new_bytes)?;
            out.reserve_exact(need - out.len());
            if out.capacity() > need {
                held.try_grow((out.capacity() - need) * elem)?;
            }
            held.shrink(old * elem);
        }
        let mut cur = root;
        let mut ticks = 0usize;
        loop {
            ticks += 1;
            if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            out.push(self.nodes[cur as usize]);
            cur = self.next[cur as usize];
            if cur == root {
                break;
            }
        }
        if is_cancelled(cancel) {
            anyhow::bail!("reasoning cancelled");
        }
        out.sort_unstable();
        Ok(())
    }

    /// Collect sorted members of `x`'s active component into `out`, returning `true` if
    /// `x` belongs to an active component.
    pub(crate) fn members(
        &self,
        x: u64,
        out: &mut Vec<u64>,
        held: &mut Held,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<bool> {
        let Some(root) = self.root_of_active(x) else {
            out.clear();
            return Ok(false);
        };
        self.collect_sorted_component(root, out, held, cancel)?;
        Ok(true)
    }

    /// Collect all active component roots sorted by their minimum member term ID for
    /// deterministic streaming order, charging `held` before growth and polling `cancel`.
    pub(crate) fn collect_sorted_active_roots(
        &self,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<(Vec<u32>, Held)> {
        if is_cancelled(cancel) {
            anyhow::bail!("reasoning cancelled");
        }
        let n = self.active_component_count;
        let keyed_bytes = n
            .checked_mul(size_of::<(u64, u32)>())
            .ok_or_else(|| budget.overflow())?;
        let mut held = Held::try_new(budget, keyed_bytes)?;
        let mut keyed: Vec<(u64, u32)> = Vec::with_capacity(n);
        let mut ticks = 0usize;
        for i in 0..self.nodes.len() {
            ticks += 1;
            if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            if self.parent[i] == i as u32 && self.active[i] != 0 {
                let root = i as u32;
                let mut min_term = self.nodes[i];
                let mut cur = self.next[i];
                while cur != root {
                    ticks += 1;
                    if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                        anyhow::bail!("reasoning cancelled");
                    }
                    min_term = min_term.min(self.nodes[cur as usize]);
                    cur = self.next[cur as usize];
                }
                push_charged(&mut keyed, (min_term, root), &mut held)?;
            }
        }
        if is_cancelled(cancel) {
            anyhow::bail!("reasoning cancelled");
        }
        keyed.sort_unstable();
        let roots_bytes = keyed
            .len()
            .checked_mul(size_of::<u32>())
            .ok_or_else(|| budget.overflow())?;
        let mut roots_held = Held::try_new(budget, roots_bytes)?;
        let mut roots = Vec::with_capacity(keyed.len());
        for (_, r) in keyed {
            ticks += 1;
            if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            push_charged(&mut roots, r, &mut roots_held)?;
        }
        drop(held);
        Ok((roots, roots_held))
    }

    /// Exact logical closure cardinality `Σ |C|^2` over active components in checked `u128`.
    pub(crate) fn exact_logical_pairs(&self) -> anyhow::Result<u128> {
        #[cfg(any(debug_assertions, test))]
        {
            let mut recomputed = 0u128;
            for i in 0..self.nodes.len() {
                if self.parent[i] == i as u32 && self.active[i] != 0 {
                    let s = self.size[i] as u128;
                    let sq = s
                        .checked_mul(s)
                        .ok_or_else(|| anyhow::anyhow!("compact component cardinality overflow"))?;
                    recomputed = recomputed
                        .checked_add(sq)
                        .ok_or_else(|| anyhow::anyhow!("compact component cardinality overflow"))?;
                }
            }
            debug_assert_eq!(recomputed, self.active_pair_sum);
        }
        Ok(self.active_pair_sum)
    }

    /// Exact derived triple count `Σ |C|^2 - asserted_count` in checked `u128`.
    pub(crate) fn exact_derived_count(&self) -> anyhow::Result<u128> {
        let total = self.exact_logical_pairs()?;
        total
            .checked_sub(self.asserted_count as u128)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "compact predicate {} asserted count ({}) exceeds logical closure ({})",
                    self.predicate,
                    self.asserted_count,
                    total
                )
            })
    }

    /// Whether this predicate has pending rule work (newly active nodes, dirty component
    /// merges, unemitted `rdf1`, or unscanned schema).
    #[inline]
    pub(crate) fn has_pending_work(&self) -> bool {
        (!self.rdf1_emitted && self.has_active())
            || !self.newly_active_nodes.is_empty()
            || !self.dirty_roots.is_empty()
            || self.schema_unscanned
    }

    /// Stream every derived `(u, p, v)` triple for this predicate by sorted-member merge
    /// against asserted base objects per subject (zero per-pair hash lookups).
    ///
    /// Returns `(emitted_count, completed_without_early_stop)`.
    pub(crate) fn stream_derived_ids(
        &self,
        base: Option<&Base>,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
        sink: &mut impl FnMut(Triple) -> anyhow::Result<bool>,
    ) -> anyhow::Result<(u64, bool)> {
        if is_cancelled(cancel) {
            anyhow::bail!("reasoning cancelled");
        }
        if !self.has_active() {
            return Ok((0, true));
        }
        let (roots, _roots_held) = self.collect_sorted_active_roots(budget, cancel)?;
        let mut members: Vec<u64> = Vec::new();
        let mut members_held = Held::new(budget);
        let mut asserted: Vec<u64> = Vec::new();
        let mut asserted_held = Held::new(budget);
        let mut memo = Memo::default();
        let p = self.predicate;
        let mut emitted = 0u64;
        let mut ticks = 0usize;

        for root in roots {
            if is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            self.collect_sorted_component(root, &mut members, &mut members_held, cancel)?;
            for &u in &members {
                if is_cancelled(cancel) {
                    anyhow::bail!("reasoning cancelled");
                }
                asserted.clear();
                if let Some(b) = base
                    && Id(u).tag() != Tag::Local
                {
                    let mut prev = 0u64;
                    let mut sorted = true;
                    let mut err: Option<anyhow::Error> = None;
                    let mut meter = |_| -> anyhow::Result<()> {
                        if is_cancelled(cancel) {
                            anyhow::bail!("reasoning cancelled");
                        }
                        Ok(())
                    };
                    b.for_each_with_metered(&mut memo, Some(u), Some(p), None, &mut meter, |t| {
                        let o = t[2];
                        if !asserted.is_empty() && o <= prev {
                            sorted = false;
                        }
                        prev = o;
                        if let Err(e) = push_charged(&mut asserted, o, &mut asserted_held) {
                            err = Some(e.into());
                            return false;
                        }
                        true
                    })?;
                    if let Some(e) = err {
                        return Err(e);
                    }
                    if !sorted {
                        asserted.sort_unstable();
                        asserted.dedup();
                    }
                }
                if asserted.is_empty() {
                    for &v in &members {
                        ticks += 1;
                        if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                            anyhow::bail!("reasoning cancelled");
                        }
                        emitted += 1;
                        if !sink([u, p, v])? {
                            if let Some(b) = base {
                                b.add_scans(memo.scans);
                            }
                            return Ok((emitted, false));
                        }
                    }
                } else {
                    let mut ai = 0usize;
                    let alen = asserted.len();
                    for &v in &members {
                        ticks += 1;
                        if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                            anyhow::bail!("reasoning cancelled");
                        }
                        while ai < alen && asserted[ai] < v {
                            ai += 1;
                        }
                        if ai < alen && asserted[ai] == v {
                            ai += 1;
                            continue;
                        }
                        emitted += 1;
                        if !sink([u, p, v])? {
                            if let Some(b) = base {
                                b.add_scans(memo.scans);
                            }
                            return Ok((emitted, false));
                        }
                    }
                }
            }
        }
        if let Some(b) = base {
            b.add_scans(memo.scans);
        }
        if is_cancelled(cancel) {
            anyhow::bail!("reasoning cancelled");
        }
        Ok((emitted, true))
    }

    /// Stream derived N-Triples directly into `writer` by caching each component's
    /// escaped lexical encodings once under `budget` and writing pre-encoded byte slices
    /// through sorted-member deduplication.
    pub(crate) fn write_derived_ntriples<W: std::io::Write>(
        &self,
        base: Option<&Base>,
        terms: &Terms,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
        writer: &mut W,
    ) -> anyhow::Result<u64> {
        if is_cancelled(cancel) {
            anyhow::bail!("reasoning cancelled");
        }
        if !self.has_active() {
            return Ok(0);
        }
        let mut ser_buf: Vec<u8> = Vec::new();
        let mut ser_buf_held = Held::new(budget);
        let (p_mid, _p_mid_held) = {
            let (Some(Term::NamedNode(p_node)), _p_term_held) =
                terms.term_admitted(self.predicate, budget)?
            else {
                anyhow::bail!("compact predicate {} is not an IRI", self.predicate);
            };
            encode_ntriples_predicate_charged(&p_node, budget, &mut ser_buf, &mut ser_buf_held)?
        };
        let (roots, _roots_held) = self.collect_sorted_active_roots(budget, cancel)?;
        let mut members: Vec<u64> = Vec::new();
        let mut members_held = Held::new(budget);
        let mut asserted: Vec<u64> = Vec::new();
        let mut asserted_held = Held::new(budget);
        let mut enc_buf: Vec<u8> = Vec::new();
        let mut enc_buf_held = Held::new(budget);
        let mut enc_spans: Vec<(usize, usize)> = Vec::new();
        let mut enc_spans_held = Held::new(budget);
        let mut memo = Memo::default();
        let p = self.predicate;
        let mut emitted = 0u64;
        let mut ticks = 0usize;

        for root in roots {
            if is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            self.collect_sorted_component(root, &mut members, &mut members_held, cancel)?;
            // Encode every member of this component once under budget.
            enc_buf.clear();
            enc_spans.clear();
            for &m in &members {
                ticks += 1;
                if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                    anyhow::bail!("reasoning cancelled");
                }
                let (Some(term), _term_held) = terms.term_admitted(m, budget)? else {
                    anyhow::bail!("compact component member {m} could not be decoded");
                };
                let sp = encode_ntriples_resource_charged(&term, &mut ser_buf, &mut ser_buf_held)?;
                drop(term);
                drop(_term_held);
                let start = enc_buf.len();
                let need = start.checked_add(sp).ok_or_else(|| budget.overflow())?;
                if need > enc_buf.capacity() {
                    let old = enc_buf.capacity();
                    let next = old.saturating_mul(2).max(need).max(1024);
                    enc_buf_held.try_grow(next)?;
                    enc_buf.reserve_exact(next - enc_buf.len());
                    if enc_buf.capacity() > next {
                        enc_buf_held.try_grow(enc_buf.capacity() - next)?;
                    }
                    enc_buf_held.shrink(old);
                }
                enc_buf.extend_from_slice(&ser_buf[..sp]);
                push_charged(&mut enc_spans, (start, enc_buf.len()), &mut enc_spans_held)?;
            }

            for (ui, &u) in members.iter().enumerate() {
                if is_cancelled(cancel) {
                    anyhow::bail!("reasoning cancelled");
                }
                asserted.clear();
                if let Some(b) = base
                    && Id(u).tag() != Tag::Local
                {
                    let mut prev = 0u64;
                    let mut sorted = true;
                    let mut err: Option<anyhow::Error> = None;
                    let mut meter = |_| -> anyhow::Result<()> {
                        if is_cancelled(cancel) {
                            anyhow::bail!("reasoning cancelled");
                        }
                        Ok(())
                    };
                    b.for_each_with_metered(&mut memo, Some(u), Some(p), None, &mut meter, |t| {
                        let o = t[2];
                        if !asserted.is_empty() && o <= prev {
                            sorted = false;
                        }
                        prev = o;
                        if let Err(e) = push_charged(&mut asserted, o, &mut asserted_held) {
                            err = Some(e.into());
                            return false;
                        }
                        true
                    })?;
                    if let Some(e) = err {
                        return Err(e);
                    }
                    if !sorted {
                        asserted.sort_unstable();
                        asserted.dedup();
                    }
                }
                let (s_lo, s_hi) = enc_spans[ui];
                let s_bytes = &enc_buf[s_lo..s_hi];
                if asserted.is_empty() {
                    for &(o_lo, o_hi) in &enc_spans {
                        ticks += 1;
                        if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                            anyhow::bail!("reasoning cancelled");
                        }
                        writer.write_all(s_bytes)?;
                        writer.write_all(&p_mid)?;
                        writer.write_all(&enc_buf[o_lo..o_hi])?;
                        writer.write_all(b" .\n")?;
                        emitted += 1;
                    }
                } else {
                    let mut ai = 0usize;
                    let alen = asserted.len();
                    for (vi, &v) in members.iter().enumerate() {
                        ticks += 1;
                        if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                            anyhow::bail!("reasoning cancelled");
                        }
                        while ai < alen && asserted[ai] < v {
                            ai += 1;
                        }
                        if ai < alen && asserted[ai] == v {
                            ai += 1;
                            continue;
                        }
                        let (o_lo, o_hi) = enc_spans[vi];
                        writer.write_all(s_bytes)?;
                        writer.write_all(&p_mid)?;
                        writer.write_all(&enc_buf[o_lo..o_hi])?;
                        writer.write_all(b" .\n")?;
                        emitted += 1;
                    }
                }
            }
        }
        if let Some(b) = base {
            b.add_scans(memo.scans);
        }
        if is_cancelled(cancel) {
            anyhow::bail!("reasoning cancelled");
        }
        Ok(emitted)
    }
}

/// Pre-charge `buf` before writing up to `need` bytes into it.
fn reserve_bytes_charged(
    buf: &mut Vec<u8>,
    need: usize,
    held: &mut Held,
) -> Result<(), BudgetFailure> {
    if need > buf.capacity() {
        let old = buf.capacity();
        let next = old.saturating_mul(2).max(need).max(128);
        held.try_grow(next)?;
        buf.reserve_exact(next - buf.len());
        if buf.capacity() > next {
            held.try_grow(buf.capacity() - next)?;
        }
        held.shrink(old);
    }
    Ok(())
}

/// Encode an IRI predicate as `" <iri> "` under `budget` using `oxttl::NTriplesSerializer`
/// for exact W3C N-Triples escaping, keeping the resulting buffer charged in the returned
/// [`Held`].
fn encode_ntriples_predicate_charged(
    p: &NamedNode,
    budget: &Arc<Budget>,
    ser_buf: &mut Vec<u8>,
    ser_buf_held: &mut Held,
) -> anyhow::Result<(Vec<u8>, Held)> {
    let sp = encode_ntriples_subject_charged(
        oxrdf::NamedOrBlankNodeRef::NamedNode(p.as_ref()),
        p.as_str().len(),
        ser_buf,
        ser_buf_held,
    )?;
    let out_len = sp.checked_add(2).ok_or_else(|| budget.overflow())?;
    let mut out_held = Held::try_new(budget, out_len)?;
    let mut out = Vec::with_capacity(out_len);
    if out.capacity() > out_len {
        out_held.try_grow(out.capacity() - out_len)?;
    }
    out.push(b' ');
    out.extend_from_slice(&ser_buf[..sp]);
    out.push(b' ');
    Ok((out, out_held))
}

/// Encode an IRI or blank node resource into `ser_buf` under `ser_buf_held` using
/// `oxttl::NTriplesSerializer` for exact W3C N-Triples escaping, returning the encoded
/// prefix length in `ser_buf`.
fn encode_ntriples_resource_charged(
    term: &Term,
    ser_buf: &mut Vec<u8>,
    ser_buf_held: &mut Held,
) -> anyhow::Result<usize> {
    let (subj, raw_len) = match term {
        Term::NamedNode(n) => (
            oxrdf::NamedOrBlankNodeRef::NamedNode(n.as_ref()),
            n.as_str().len(),
        ),
        Term::BlankNode(b) => (
            oxrdf::NamedOrBlankNodeRef::BlankNode(b.as_ref()),
            b.as_str().len(),
        ),
        _ => anyhow::bail!("compact component member is not an IRI or blank node: {term}"),
    };
    encode_ntriples_subject_charged(subj, raw_len, ser_buf, ser_buf_held)
}

/// Encode an IRI or blank node reference into `ser_buf` under `ser_buf_held` using
/// `oxttl::NTriplesSerializer` for exact W3C N-Triples escaping, returning the encoded
/// prefix length in `ser_buf`.
fn encode_ntriples_subject_charged(
    subj: oxrdf::NamedOrBlankNodeRef<'_>,
    raw_len: usize,
    ser_buf: &mut Vec<u8>,
    ser_buf_held: &mut Held,
) -> anyhow::Result<usize> {
    // Worst-case W3C N-Triples escaping is `\uXXXX` (6 bytes per UTF-8 byte) plus brackets
    // and the dummy `" <http://a/> <http://a/> .\n"` suffix (~27 bytes).
    let worst = raw_len
        .checked_mul(6)
        .and_then(|n| n.checked_add(64))
        .ok_or_else(|| ser_buf_held.budget().overflow())?;
    ser_buf.clear();
    reserve_bytes_charged(ser_buf, worst, ser_buf_held)?;
    let dummy_p = oxrdf::NamedNodeRef::new_unchecked("http://a/");
    let dummy_o = oxrdf::TermRef::NamedNode(dummy_p);
    let mut ser = oxttl::NTriplesSerializer::new().for_writer(&mut *ser_buf);
    ser.serialize_triple(oxrdf::TripleRef::new(subj, dummy_p, dummy_o))?;
    drop(ser);
    if ser_buf.capacity() > ser_buf_held.bytes() {
        ser_buf_held.try_set(ser_buf.capacity())?;
    }
    let sp = ser_buf
        .iter()
        .position(|&b| b == b' ')
        .ok_or_else(|| anyhow::anyhow!("malformed N-Triples term encoding"))?;
    Ok(sp)
}

/// Pending edge batch intercepted from ordinary rule heads before `Graph::merge`.
#[derive(Default)]
pub(crate) struct ComponentBatch {
    pub edges: Vec<[u64; 3]>,
}

/// Collection of admitted compact symmetric+transitive predicates for one OWL-RL run.
pub(crate) struct PredicateComponents {
    vocab: VocabIds,
    rule_ids: RuleIds,
    by_pred: FxHashMap<u64, PredicateComponent>,
    disabled: FxHashSet<u64>,
    /// Predicates that were Sym+Trans candidates but rejected or restarted onto fallback.
    fallbacks: Vec<(u64, &'static str)>,
    /// Maintained only when `g.equiv().is_none()` and `by_pred` is non-empty: every term
    /// participating in a non-reflexive `(a, owl:sameAs, b)` triple.
    same_as_plural: Option<FxHashSet<u64>>,
    /// Whether any `owl:propertyChainAxiom` or `owl:hasKey` list is unresolved.
    has_unresolved_chain_or_key: bool,
    /// Predicates appearing as `rdf:first` of any cell reachable from a chain or key list.
    chain_key_members: FxHashSet<u64>,
    /// Derived-tier watermark already checked for disqualifiers/candidates.
    last_validated_row: u32,
    /// Derived-tier watermark already scanned for `rdf:type` deltas in component rules.
    last_rules_row: u32,
    /// Restrictions whose predicate is unknown require a global schema scan.
    schema_dirty: bool,
    /// Heap charge for maps/sets owned directly by `PredicateComponents`.
    held: Held,
}

impl std::fmt::Debug for PredicateComponents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PredicateComponents")
            .field("admitted", &self.by_pred.len())
            .field("disabled", &self.disabled.len())
            .field("fallbacks", &self.fallbacks.len())
            .finish()
    }
}

impl PredicateComponents {
    /// Initialize compact symmetric+transitive component tracking for a built-in OWL-RL
    /// run, discovering initial Sym+Trans candidates from `g` (base + preloaded derived
    /// rows) and admitting every eligible predicate not in `disabled`.
    pub(crate) fn setup(
        g: &mut Graph,
        rules: &[CRule],
        terms: &Terms,
        disabled: &FxHashSet<u64>,
        prior_fallbacks: &[(u64, &'static str)],
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<Self> {
        if is_cancelled(cancel) {
            anyhow::bail!("reasoning cancelled");
        }
        let vocab = VocabIds::new(terms, rules)?;
        let rule_ids = RuleIds::new(rules, &vocab);
        let mut comps = Self {
            vocab,
            rule_ids,
            by_pred: FxHashMap::default(),
            disabled: FxHashSet::default(),
            fallbacks: Vec::new(),
            same_as_plural: None,
            has_unresolved_chain_or_key: false,
            chain_key_members: FxHashSet::default(),
            last_validated_row: g.offset(),
            last_rules_row: g.offset(),
            schema_dirty: true,
            held: Held::new(budget),
        };
        for &p in disabled {
            set_insert_charged(&mut comps.disabled, p, &mut comps.held)?;
        }
        for &(p, reason) in prior_fallbacks {
            push_charged(&mut comps.fallbacks, (p, reason), &mut comps.held)?;
        }
        comps.refresh_chain_key_index(g, cancel)?;
        let now = g.len();
        let (candidates, _candidates_held) =
            comps.find_sym_trans_candidates(g, now, budget, cancel)?;
        if !candidates.is_empty() && g.equiv().is_none() {
            comps.init_same_as_plural(g, now, cancel)?;
        }
        for p in candidates {
            if is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            if comps.disabled.contains(&p) || comps.by_pred.contains_key(&p) {
                continue;
            }
            comps.try_admit(g, p, terms, budget, cancel)?;
        }
        drop(_candidates_held);
        comps.last_validated_row = g.len();
        comps.last_rules_row = g.offset();
        Ok(comps)
    }

    #[inline]
    pub(crate) fn owns_predicate(&self, p: u64) -> bool {
        self.by_pred.contains_key(&p)
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.by_pred.is_empty()
    }

    #[inline]
    pub(crate) fn has_active(&self) -> bool {
        self.by_pred.values().any(PredicateComponent::has_active)
    }

    pub(crate) fn active_component_count(&self) -> usize {
        self.by_pred
            .values()
            .map(PredicateComponent::active_component_count)
            .sum()
    }

    pub(crate) fn active_member_count(&self) -> usize {
        self.by_pred
            .values()
            .map(PredicateComponent::active_member_count)
            .sum()
    }

    /// Sorted list of admitted compact predicate IDs.
    pub(crate) fn admitted_predicates(&self) -> Vec<u64> {
        let mut ps: Vec<u64> = self.by_pred.keys().copied().collect();
        ps.sort_unstable();
        ps
    }

    /// Budget-charged sorted list of admitted compact predicate IDs.
    pub(crate) fn try_admitted_predicates(
        &self,
        budget: &Arc<Budget>,
    ) -> Result<(Vec<u64>, Held), BudgetFailure> {
        let n = self.by_pred.len();
        let bytes = n
            .checked_mul(size_of::<u64>())
            .ok_or_else(|| budget.overflow())?;
        let mut held = Held::try_new(budget, bytes)?;
        let mut ps: Vec<u64> = Vec::with_capacity(n);
        if ps.capacity() > n {
            held.try_grow((ps.capacity() - n) * size_of::<u64>())?;
        }
        ps.extend(self.by_pred.keys().copied());
        ps.sort_unstable();
        Ok((ps, held))
    }

    /// Recorded fallback predicates `(predicate_id, reason)`.
    pub(crate) fn fallback_predicates(&self) -> &[(u64, &'static str)] {
        &self.fallbacks
    }

    /// Rule indices that should skip admitted compact predicates when `?p` is bound.
    #[inline]
    pub(crate) fn skip_rules(&self) -> &[usize] {
        &self.rule_ids.skip_rules
    }

    #[inline]
    pub(crate) fn get(&self, p: u64) -> Option<&PredicateComponent> {
        self.by_pred.get(&p)
    }

    #[inline]
    pub(crate) fn contains(&self, p: u64, s: u64, o: u64) -> bool {
        self.by_pred.get(&p).is_some_and(|comp| comp.contains(s, o))
    }

    /// Exact sum of derived triples across all admitted compact predicates in checked `u128`.
    pub(crate) fn exact_derived_count(&self) -> anyhow::Result<u128> {
        let mut total = 0u128;
        for comp in self.by_pred.values() {
            let c = comp.exact_derived_count()?;
            total = total
                .checked_add(c)
                .ok_or_else(|| anyhow::anyhow!("total compact derived count overflow"))?;
        }
        Ok(total)
    }

    /// Whether any admitted predicate has pending component-rule work.
    pub(crate) fn has_pending_work(&self) -> bool {
        self.by_pred
            .values()
            .any(PredicateComponent::has_pending_work)
    }

    /// Record a rejected candidate without restarting (used when disqualified before admission).
    fn record_rejected(&mut self, p: u64, reason: &'static str) -> Result<(), BudgetFailure> {
        set_insert_charged(&mut self.disabled, p, &mut self.held)?;
        if !self.fallbacks.iter().any(|&(fp, _)| fp == p) {
            push_charged(&mut self.fallbacks, (p, reason), &mut self.held)?;
        }
        Ok(())
    }

    /// Scan all `owl:SymmetricProperty` and `owl:TransitiveProperty` declarations in `g`
    /// and return predicates holding both, keeping their [`Held`] alive with the buffer.
    fn find_sym_trans_candidates(
        &self,
        g: &Graph,
        now: u32,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<(Vec<u64>, Held)> {
        let mut sym = FxHashSet::default();
        let mut sym_held = Held::new(budget);
        self.for_each_po(
            g,
            self.vocab.rdf_type,
            self.vocab.owl_sym_prop,
            now,
            cancel,
            |s| {
                set_insert_charged(&mut sym, s, &mut sym_held)?;
                Ok(true)
            },
        )?;
        if sym.is_empty() {
            return Ok((Vec::new(), Held::new(budget)));
        }
        let mut both = Vec::new();
        let mut both_held = Held::new(budget);
        self.for_each_po(
            g,
            self.vocab.rdf_type,
            self.vocab.owl_trans_prop,
            now,
            cancel,
            |s| {
                if sym.contains(&s) {
                    push_charged(&mut both, s, &mut both_held)?;
                }
                Ok(true)
            },
        )?;
        both.sort_unstable();
        both.dedup();
        Ok((both, both_held))
    }

    /// Initialize `same_as_plural` when `g.equiv()` is not active.
    fn init_same_as_plural(
        &mut self,
        g: &Graph,
        now: u32,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<()> {
        if self.same_as_plural.is_some() {
            return Ok(());
        }
        let mut plural = FxHashSet::default();
        let same_as = self.vocab.owl_same_as;
        let mut ticks = 0usize;
        if let Some(base) = g.base() {
            let mut err: Option<anyhow::Error> = None;
            let mut meter = |_| -> anyhow::Result<()> {
                if is_cancelled(cancel) {
                    anyhow::bail!("reasoning cancelled");
                }
                Ok(())
            };
            base.for_each_metered(None, Some(same_as), None, &mut meter, |t| {
                if t[0] != t[2]
                    && let Err(e) = set_insert_charged(&mut plural, t[0], &mut self.held)
                        .and_then(|_| set_insert_charged(&mut plural, t[2], &mut self.held))
                {
                    err = Some(e.into());
                    return false;
                }
                true
            })?;
            if let Some(e) = err {
                return Err(e);
            }
        }
        for r in g.cands(None, Some(same_as), None, g.offset(), now).iter() {
            ticks += 1;
            if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            if !g.alive(r) {
                continue;
            }
            let t = g.triple(r);
            if t[1] == same_as && t[0] != t[2] {
                set_insert_charged(&mut plural, t[0], &mut self.held)?;
                set_insert_charged(&mut plural, t[2], &mut self.held)?;
            }
        }
        self.same_as_plural = Some(plural);
        Ok(())
    }

    #[inline]
    fn term_has_same_as_alias(&self, g: &Graph, x: u64) -> bool {
        if let Some(eq) = g.equiv() {
            eq.is_plural(x)
        } else {
            self.same_as_plural
                .as_ref()
                .is_some_and(|set| set.contains(&x))
        }
    }

    /// Walk all `owl:propertyChainAxiom` and `owl:hasKey` lists in `g` to populate
    /// `chain_key_members` and `has_unresolved_chain_or_key`.
    fn refresh_chain_key_index(
        &mut self,
        g: &Graph,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<()> {
        let now = g.len();
        let mut heads: Vec<u64> = Vec::new();
        let mut heads_held = Held::new(g.budget());
        for &pred in &[self.vocab.owl_prop_chain, self.vocab.owl_has_key] {
            self.for_each_p(g, pred, now, cancel, |t| {
                push_charged(&mut heads, t[2], &mut heads_held)?;
                Ok(true)
            })?;
        }
        for rel in [self.vocab.chain_cell_rel, self.vocab.key_cell_rel]
            .into_iter()
            .flatten()
        {
            self.for_each_p(g, rel, now, cancel, |t| {
                push_charged(&mut heads, t[0], &mut heads_held)?;
                Ok(true)
            })?;
        }
        self.has_unresolved_chain_or_key = false;
        if heads.is_empty() {
            return Ok(());
        }
        let mut visited: FxHashSet<u64> = FxHashSet::default();
        let mut visited_held = Held::new(g.budget());
        let mut queue: Vec<u64> = heads;
        let mut queue_held = heads_held;
        let mut ticks = 0usize;
        while let Some(cell) = queue.pop() {
            ticks += 1;
            if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            if !set_insert_charged(&mut visited, cell, &mut visited_held)? {
                continue;
            }
            let mut saw_first = false;
            for_each_sp(g, cell, self.vocab.rdf_first, now, cancel, |o| {
                saw_first = true;
                set_insert_charged(&mut self.chain_key_members, o, &mut self.held)?;
                Ok(true)
            })?;
            let mut saw_rest = false;
            for_each_sp(g, cell, self.vocab.rdf_rest, now, cancel, |o| {
                saw_rest = true;
                push_charged(&mut queue, o, &mut queue_held)?;
                Ok(true)
            })?;
            // `rdf:nil` normally terminates lists with neither `rdf:first` nor `rdf:rest`,
            // but `prp-spo2-2` and `prp-key-1` still match explicit `rdf:first`/`rdf:rest`
            // triples asserted on `rdf:nil`. Only mark `rdf:nil` unresolved if it carries
            // partial list structure (one of `first`/`rest` without the other).
            if cell == self.vocab.rdf_nil {
                if saw_first != saw_rest {
                    self.has_unresolved_chain_or_key = true;
                }
            } else if !saw_first || !saw_rest {
                self.has_unresolved_chain_or_key = true;
            }
        }
        Ok(())
    }

    /// Check all static + schema eligibility conditions for predicate `p` against `g`.
    /// Returns `Ok(None)` if eligible, or `Ok(Some(reason))` if disqualified.
    fn check_schema_disqualifier(
        &self,
        g: &Graph,
        p: u64,
        terms: &Terms,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<Option<&'static str>> {
        let now = g.len();
        if terms.kind(p) != Kind::Iri {
            return Ok(Some("non-IRI predicate"));
        }
        if self.rule_ids.reserved_preds.contains(&p)
            || crate::ir::lower::is_key(p)
            || g.is_hidden(p)
        {
            return Ok(Some("reserved or internal predicate"));
        }
        if self.term_has_same_as_alias(g, p) {
            return Ok(Some("predicate participates in owl:sameAs alias"));
        }
        let mut memo = Memo::default();
        // FunctionalProperty / InverseFunctionalProperty
        if g.try_holds_before(
            &mut memo,
            &g.equiv_canonical([p, self.vocab.rdf_type, self.vocab.owl_func_prop]),
            now,
        )? {
            return Ok(Some("predicate is owl:FunctionalProperty"));
        }
        if g.try_holds_before(
            &mut memo,
            &g.equiv_canonical([p, self.vocab.rdf_type, self.vocab.owl_inv_func_prop]),
            now,
        )? {
            return Ok(Some("predicate is owl:InverseFunctionalProperty"));
        }
        // Outgoing subPropertyOf (q != p)
        let mut bad: Option<&'static str> = None;
        self.for_each_sp(g, p, self.vocab.rdfs_sub_property_of, now, cancel, |q| {
            if q != p {
                bad = Some("outgoing rdfs:subPropertyOf to distinct target");
                return Ok(false);
            }
            Ok(true)
        })?;
        if bad.is_some() {
            return Ok(bad);
        }
        // equivalentProperty (either direction, q != p)
        self.for_each_sp(g, p, self.vocab.owl_equiv_prop, now, cancel, |q| {
            if q != p {
                bad = Some("owl:equivalentProperty with distinct target");
                return Ok(false);
            }
            Ok(true)
        })?;
        if bad.is_some() {
            return Ok(bad);
        }
        self.for_each_po(g, self.vocab.owl_equiv_prop, p, now, cancel, |q| {
            if q != p {
                bad = Some("owl:equivalentProperty with distinct target");
                return Ok(false);
            }
            Ok(true)
        })?;
        if bad.is_some() {
            return Ok(bad);
        }
        // inverseOf (either direction, q != p)
        self.for_each_sp(g, p, self.vocab.owl_inverse_of, now, cancel, |q| {
            if q != p {
                bad = Some("owl:inverseOf with distinct target");
                return Ok(false);
            }
            Ok(true)
        })?;
        if bad.is_some() {
            return Ok(bad);
        }
        self.for_each_po(g, self.vocab.owl_inverse_of, p, now, cancel, |q| {
            if q != p {
                bad = Some("owl:inverseOf with distinct target");
                return Ok(false);
            }
            Ok(true)
        })?;
        if bad.is_some() {
            return Ok(bad);
        }
        // Chain / HasKey membership or unresolved rdf:first p
        if self.chain_key_members.contains(&p) {
            return Ok(Some("predicate appears in property chain or hasKey list"));
        }
        let mut saw_rdf_first = false;
        self.for_each_po(g, self.vocab.rdf_first, p, now, cancel, |_| {
            saw_rdf_first = true;
            Ok(false)
        })?;
        if saw_rdf_first && self.has_unresolved_chain_or_key {
            return Ok(Some(
                "predicate in rdf:first with unresolved chain/key list",
            ));
        }
        // cls-maxc2 / cls-maxqc3 / cls-maxqc4: restriction on p with maxCardinality 1 or maxQualifiedCardinality 1
        self.for_each_po(g, self.vocab.owl_on_property, p, now, cancel, |r| {
            self.for_each_sp(g, r, self.vocab.owl_max_card, now, cancel, |n| {
                if self.vocab.is_cardinality_one(terms, n) {
                    bad = Some("predicate used in owl:maxCardinality 1 restriction");
                    return Ok(false);
                }
                Ok(true)
            })?;
            if bad.is_some() {
                return Ok(false);
            }
            self.for_each_sp(g, r, self.vocab.owl_max_qcard, now, cancel, |n| {
                if self.vocab.is_cardinality_one(terms, n) {
                    bad = Some("predicate used in owl:maxQualifiedCardinality 1 restriction");
                    return Ok(false);
                }
                Ok(true)
            })?;
            Ok(bad.is_none())
        })?;
        Ok(bad)
    }

    /// Try to admit predicate `p` into compact components. If any disqualifier is found
    /// BEFORE `p` is admitted or any derived rows are killed, `p` is cleanly recorded as
    /// rejected without requiring a restart.
    fn try_admit(
        &mut self,
        g: &mut Graph,
        p: u64,
        terms: &Terms,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<bool> {
        if let Some(reason) = self.check_schema_disqualifier(g, p, terms, cancel)? {
            self.record_rejected(p, reason)?;
            return Ok(false);
        }
        if g.equiv().is_none() && self.same_as_plural.is_none() {
            self.init_same_as_plural(g, g.len(), cancel)?;
            if self.term_has_same_as_alias(g, p) {
                self.record_rejected(p, "predicate participates in owl:sameAs alias")?;
                return Ok(false);
            }
        }
        let mut comp = PredicateComponent::new(p, budget);
        let now = g.len();
        let mut saw_rdf_first = false;
        self.for_each_po(g, self.vocab.rdf_first, p, now, cancel, |_| {
            saw_rdf_first = true;
            Ok(false)
        })?;
        comp.has_rdf_first = saw_rdf_first;

        // Ingest all asserted base triples for `p` (deduplicated across input graphs by `Base`).
        let mut reject_reason: Option<&'static str> = None;
        if let Some(base) = g.base() {
            let mut err: Option<anyhow::Error> = None;
            let mut meter = |_| -> anyhow::Result<()> {
                if is_cancelled(cancel) {
                    anyhow::bail!("reasoning cancelled");
                }
                Ok(())
            };
            base.for_each_metered(None, Some(p), None, &mut meter, |t| {
                if !is_resource_endpoint(terms, t[0]) || !is_resource_endpoint(terms, t[2]) {
                    reject_reason = Some("literal or non-resource endpoint in base");
                    return false;
                }
                if self.term_has_same_as_alias(g, t[0]) || self.term_has_same_as_alias(g, t[2]) {
                    reject_reason = Some("endpoint participates in owl:sameAs alias");
                    return false;
                }
                comp.asserted_count += 1;
                if let Err(e) = comp.add_edge(t[0], t[2]) {
                    err = Some(e);
                    return false;
                }
                true
            })?;
            if let Some(e) = err {
                return Err(e);
            }
        }
        if let Some(reason) = reject_reason {
            drop(comp);
            self.record_rejected(p, reason)?;
            return Ok(false);
        }

        // Collect and validate any pre-existing live derived rows for `p` in `g`.
        let mut derived_rows: Vec<Triple> = Vec::new();
        let mut derived_held = Held::new(budget);
        let mut ticks = 0usize;
        for r in g.cands(None, Some(p), None, g.offset(), now).iter() {
            ticks += 1;
            if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            if !g.alive(r) {
                continue;
            }
            let t = g.triple(r);
            if t[1] != p {
                continue;
            }
            if !is_resource_endpoint(terms, t[0]) || !is_resource_endpoint(terms, t[2]) {
                reject_reason = Some("literal or non-resource endpoint in derived tier");
                break;
            }
            if self.term_has_same_as_alias(g, t[0]) || self.term_has_same_as_alias(g, t[2]) {
                reject_reason = Some("endpoint participates in owl:sameAs alias");
                break;
            }
            comp.add_edge(t[0], t[2])?;
            push_charged(&mut derived_rows, t, &mut derived_held)?;
        }
        if let Some(reason) = reject_reason {
            drop(derived_rows);
            drop(derived_held);
            drop(comp);
            self.record_rejected(p, reason)?;
            return Ok(false);
        }

        // Kill pre-existing live derived rows of `p` so the component owns all derived pairs.
        for t in derived_rows {
            g.kill(&t)?;
        }
        drop(derived_held);

        map_insert_charged(&mut self.by_pred, p, comp, &mut self.held)?;
        tracing::debug!(
            predicate = p,
            "admitted compact symmetric+transitive predicate"
        );
        Ok(true)
    }

    /// Intercept all derived heads targeting an admitted compact predicate before
    /// `Graph::merge`, checking the strict resource ingress guard on BOTH endpoints.
    pub(crate) fn extract_head_events(
        &self,
        results: &mut [(usize, Vec<Triple>)],
        g: &Graph,
        terms: &Terms,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<(ComponentBatch, Held)> {
        let mut batch = ComponentBatch::default();
        let mut held = Held::new(budget);
        if self.by_pred.is_empty() {
            return Ok((batch, held));
        }
        let mut ticks = 0usize;
        for (_, out) in results.iter_mut() {
            let mut write = 0usize;
            for read in 0..out.len() {
                ticks += 1;
                if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                    anyhow::bail!("reasoning cancelled");
                }
                let t = out[read];
                if self.by_pred.contains_key(&t[1]) {
                    if !is_resource_endpoint(terms, t[0]) || !is_resource_endpoint(terms, t[2]) {
                        return Err(RestartPredicateComponent::new(
                            t[1],
                            "derived literal or non-resource endpoint",
                        )
                        .into());
                    }
                    if self.term_has_same_as_alias(g, t[0]) || self.term_has_same_as_alias(g, t[2])
                    {
                        return Err(RestartPredicateComponent::new(
                            t[1],
                            "derived edge endpoint participates in owl:sameAs alias",
                        )
                        .into());
                    }
                    push_charged(&mut batch.edges, t, &mut held)?;
                    continue;
                }
                out[write] = t;
                write += 1;
            }
            out.truncate(write);
        }
        Ok((batch, held))
    }

    /// Validate newly merged `owl:sameAs` edges (from `apply_same_as_edges`) against all
    /// admitted compact predicates and their endpoints.
    pub(crate) fn check_same_as_edges(&self, edges: &[[u64; 2]]) -> anyhow::Result<()> {
        if self.by_pred.is_empty() || edges.is_empty() {
            return Ok(());
        }
        for &[x, y] in edges {
            if x == y {
                continue;
            }
            for (&p, comp) in &self.by_pred {
                if p == x || p == y {
                    return Err(RestartPredicateComponent::new(
                        p,
                        "predicate acquired owl:sameAs alias",
                    )
                    .into());
                }
                if comp.contains_term(x) || comp.contains_term(y) {
                    return Err(RestartPredicateComponent::new(
                        p,
                        "endpoint acquired owl:sameAs alias",
                    )
                    .into());
                }
            }
        }
        Ok(())
    }

    /// Ingest intercepted component edges, validate newly added graph rows `[last_validated, now)`
    /// for disqualifiers, and promote any newly discovered Sym+Trans predicates BEFORE
    /// `Closures::step` runs. Returns `true` if any component changed.
    pub(crate) fn ingest_validate_and_discover(
        &mut self,
        g: &mut Graph,
        batch: &ComponentBatch,
        terms: &Terms,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<bool> {
        let mut changed = false;
        let mut ticks = 0usize;
        for &[s, p, o] in &batch.edges {
            ticks += 1;
            if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            if !is_resource_endpoint(terms, s) || !is_resource_endpoint(terms, o) {
                return Err(RestartPredicateComponent::new(
                    p,
                    "literal or non-resource endpoint on ingress",
                )
                .into());
            }
            if self.term_has_same_as_alias(g, s) || self.term_has_same_as_alias(g, o) {
                return Err(RestartPredicateComponent::new(
                    p,
                    "endpoint participates in owl:sameAs alias",
                )
                .into());
            }
            if let Some(comp) = self.by_pred.get_mut(&p)
                && comp.add_edge(s, o)?
            {
                changed = true;
            }
        }
        if self.validate_and_discover_rows(g, terms, budget, cancel)? {
            changed = true;
        }
        Ok(changed)
    }

    /// Validate all new derived rows in `g` from `self.last_validated_row..g.len()`,
    /// detecting any newly derived disqualifier for an admitted predicate and discovering
    /// any predicate that just became both `SymmetricProperty` and `TransitiveProperty`.
    pub(crate) fn validate_and_discover_rows(
        &mut self,
        g: &mut Graph,
        terms: &Terms,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<bool> {
        let lo = self.last_validated_row;
        let hi = g.len();
        if lo >= hi {
            return Ok(false);
        }
        let v = self.vocab;
        let mut new_sym_or_trans: Vec<u64> = Vec::new();
        let mut new_st_held = Held::new(budget);
        let mut need_chain_key_refresh = false;
        let mut new_max_card_restrs: Vec<u64> = Vec::new();
        let mut new_mc_held = Held::new(budget);
        let mut new_on_prop_pairs: Vec<(u64, u64)> = Vec::new();
        let mut new_op_held = Held::new(budget);
        let mut new_same_as_pairs: Vec<[u64; 2]> = Vec::new();
        let mut new_sa_held = Held::new(budget);
        let mut ticks = 0usize;

        for r in lo..hi {
            ticks += 1;
            if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            if !g.alive(r) {
                continue;
            }
            let t = g.triple(r);
            let [s, p, o] = t;

            // Stray derived triple on an admitted predicate (e.g. from closure or recanonicalization).
            if self.by_pred.contains_key(&p) {
                return Err(RestartPredicateComponent::new(
                    p,
                    "unexpected derived triple materialized in graph for compact predicate",
                )
                .into());
            }

            if p == v.rdf_type {
                if o == v.owl_sym_prop || o == v.owl_trans_prop {
                    if !self.by_pred.contains_key(&s) && !self.disabled.contains(&s) {
                        push_charged(&mut new_sym_or_trans, s, &mut new_st_held)?;
                    }
                } else if o == v.owl_func_prop && self.by_pred.contains_key(&s) {
                    return Err(RestartPredicateComponent::new(
                        s,
                        "predicate derived owl:FunctionalProperty",
                    )
                    .into());
                } else if o == v.owl_inv_func_prop && self.by_pred.contains_key(&s) {
                    return Err(RestartPredicateComponent::new(
                        s,
                        "predicate derived owl:InverseFunctionalProperty",
                    )
                    .into());
                }
            } else if p == v.rdfs_sub_property_of {
                if s != o && self.by_pred.contains_key(&s) {
                    return Err(RestartPredicateComponent::new(
                        s,
                        "derived outgoing rdfs:subPropertyOf to distinct target",
                    )
                    .into());
                }
            } else if p == v.owl_equiv_prop {
                if s != o {
                    if self.by_pred.contains_key(&s) {
                        return Err(RestartPredicateComponent::new(
                            s,
                            "derived owl:equivalentProperty with distinct target",
                        )
                        .into());
                    }
                    if self.by_pred.contains_key(&o) {
                        return Err(RestartPredicateComponent::new(
                            o,
                            "derived owl:equivalentProperty with distinct target",
                        )
                        .into());
                    }
                }
            } else if p == v.owl_inverse_of {
                if s != o {
                    if self.by_pred.contains_key(&s) {
                        return Err(RestartPredicateComponent::new(
                            s,
                            "derived owl:inverseOf with distinct target",
                        )
                        .into());
                    }
                    if self.by_pred.contains_key(&o) {
                        return Err(RestartPredicateComponent::new(
                            o,
                            "derived owl:inverseOf with distinct target",
                        )
                        .into());
                    }
                }
            } else if p == v.owl_same_as {
                if s != o {
                    push_charged(&mut new_same_as_pairs, [s, o], &mut new_sa_held)?;
                }
            } else if p == v.owl_prop_chain
                || p == v.owl_has_key
                || p == v.rdf_first
                || p == v.rdf_rest
                || Some(p) == v.chain_cell_rel
                || Some(p) == v.key_cell_rel
            {
                need_chain_key_refresh = true;
                if p == v.rdf_first
                    && let Some(comp) = self.by_pred.get_mut(&o)
                {
                    comp.has_rdf_first = true;
                }
            } else if p == v.owl_max_card || p == v.owl_max_qcard {
                if v.is_cardinality_one(terms, o) {
                    push_charged(&mut new_max_card_restrs, s, &mut new_mc_held)?;
                }
            } else if p == v.owl_on_property {
                if let Some(comp) = self.by_pred.get_mut(&o) {
                    comp.schema_unscanned = true;
                    push_charged(&mut new_on_prop_pairs, (s, o), &mut new_op_held)?;
                }
            } else if p == v.rdfs_domain || p == v.rdfs_range {
                if let Some(comp) = self.by_pred.get_mut(&s) {
                    comp.schema_unscanned = true;
                }
            } else if (p == v.owl_some_values_from
                || p == v.owl_all_values_from
                || p == v.owl_has_value)
                && !self.by_pred.is_empty()
            {
                self.schema_dirty = true;
            }
        }

        // Check uncompressed owl:sameAs triples (when `g.equiv().is_none()`).
        if !new_same_as_pairs.is_empty() {
            if let Some(plural) = self.same_as_plural.as_mut() {
                for &[x, y] in &new_same_as_pairs {
                    set_insert_charged(plural, x, &mut self.held)?;
                    set_insert_charged(plural, y, &mut self.held)?;
                }
            }
            self.check_same_as_edges(&new_same_as_pairs)?;
        }
        drop(new_same_as_pairs);
        drop(new_sa_held);

        // Check newly arrived maxCardinality 1 / onProperty combinations (both arrival orders).
        for r in new_max_card_restrs {
            let mut bad_p = None;
            self.for_each_sp(g, r, v.owl_on_property, hi, cancel, |prop| {
                if self.by_pred.contains_key(&prop) {
                    bad_p = Some(prop);
                    return Ok(false);
                }
                Ok(true)
            })?;
            if let Some(prop) = bad_p {
                return Err(RestartPredicateComponent::new(
                    prop,
                    "derived max-one cardinality restriction on compact predicate",
                )
                .into());
            }
        }
        drop(new_mc_held);

        for (r, prop) in new_on_prop_pairs {
            let mut has_max1 = false;
            self.for_each_sp(g, r, v.owl_max_card, hi, cancel, |n| {
                if v.is_cardinality_one(terms, n) {
                    has_max1 = true;
                    return Ok(false);
                }
                Ok(true)
            })?;
            if !has_max1 {
                self.for_each_sp(g, r, v.owl_max_qcard, hi, cancel, |n| {
                    if v.is_cardinality_one(terms, n) {
                        has_max1 = true;
                        return Ok(false);
                    }
                    Ok(true)
                })?;
            }
            if has_max1 {
                return Err(RestartPredicateComponent::new(
                    prop,
                    "derived owl:onProperty linking compact predicate to max-one restriction",
                )
                .into());
            }
        }
        drop(new_op_held);

        // Refresh chain / hasKey list membership if any chain/key/list triple arrived.
        if need_chain_key_refresh {
            self.refresh_chain_key_index(g, cancel)?;
            for (&p, comp) in &self.by_pred {
                if self.chain_key_members.contains(&p) {
                    return Err(RestartPredicateComponent::new(
                        p,
                        "compact predicate entered property chain or hasKey list",
                    )
                    .into());
                }
                if comp.has_rdf_first && self.has_unresolved_chain_or_key {
                    return Err(RestartPredicateComponent::new(
                        p,
                        "compact predicate in rdf:first with unresolved chain/key list",
                    )
                    .into());
                }
            }
        }

        // Advance watermark before promoting new predicates (promotion may kill old rows).
        self.last_validated_row = hi;

        // Promote any predicate that just acquired both SymmetricProperty and TransitiveProperty.
        let mut promoted = false;
        if !new_sym_or_trans.is_empty() {
            new_sym_or_trans.sort_unstable();
            new_sym_or_trans.dedup();
            let mut memo = Memo::default();
            for p in new_sym_or_trans {
                if self.by_pred.contains_key(&p) || self.disabled.contains(&p) {
                    continue;
                }
                let is_sym = g.try_holds_before(
                    &mut memo,
                    &g.equiv_canonical([p, v.rdf_type, v.owl_sym_prop]),
                    hi,
                )?;
                let is_trans = g.try_holds_before(
                    &mut memo,
                    &g.equiv_canonical([p, v.rdf_type, v.owl_trans_prop]),
                    hi,
                )?;
                if is_sym && is_trans && self.try_admit(g, p, terms, budget, cancel)? {
                    promoted = true;
                }
            }
        }
        drop(new_st_held);
        Ok(promoted)
    }

    /// Execute all `O(|C|)` component-level OWL-RL rules (`rdf1`, `prp-dom`, `prp-rng`,
    /// `cls-svf1`, `cls-svf2`, `cls-avf`, `cls-hv2`) across all admitted compact
    /// predicates, merging any newly derived triples into `g`.
    ///
    /// Returns the number of newly merged rows in `g`.
    pub(crate) fn step_rules(
        &mut self,
        g: &mut Graph,
        terms: &Terms,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<u32> {
        if self.by_pred.is_empty() {
            self.last_rules_row = g.len();
            self.schema_dirty = false;
            return Ok(0);
        }
        if is_cancelled(cancel) {
            anyhow::bail!("reasoning cancelled");
        }
        let now = g.len();
        let type_lo = self.last_rules_row;
        let scan_schema = self.schema_dirty;
        let v = self.vocab;

        // Collect newly derived `rdf:type` facts in `[type_lo, now)` once if any predicate
        // has `cls-svf1` or `cls-avf` restrictions (or if schema is about to discover some).
        let mut out: Vec<Triple> = Vec::new();
        let mut out_held = Held::new(budget);
        let mut memo = Memo::default();
        let mut emitted = 0usize;
        let mut emit = |t: Triple,
                        g: &Graph,
                        memo: &mut Memo,
                        out: &mut Vec<Triple>,
                        out_held: &mut Held|
         -> anyhow::Result<()> {
            emitted += 1;
            if emitted & POLL_MASK == 0 && is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            let ct = g.equiv_canonical(t);
            if !g.try_holds_before(memo, &ct, now)? {
                push_charged(out, ct, out_held)?;
            }
            Ok(())
        };

        // Process predicates in deterministic sorted order.
        let (preds, _preds_held) = self.try_admitted_predicates(budget)?;
        let mut any_svf1_or_avf = false;
        let mut new_svf1_all: Vec<(u64, u64, u64)> = Vec::new();
        let mut new_avf_all: Vec<(u64, u64, u64)> = Vec::new();
        let mut new_hv2_all: Vec<(u64, u64, u64)> = Vec::new();
        let mut new_restr_held = Held::new(budget);

        // Phase 1: Discover new schema axioms for each predicate and propagate `rdf1`,
        // `prp-dom`, `prp-rng`, `cls-svf2`.
        for &p in &preds {
            if is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            let need_schema = scan_schema || self.by_pred[&p].schema_unscanned;
            let mut new_dom_rng: Vec<u64> = Vec::new();
            let mut new_svf2: Vec<u64> = Vec::new();
            let mut scratch_held = Held::new(budget);

            if need_schema {
                // prp-dom / prp-rng classes for `p`
                for &schema_p in &[v.rdfs_domain, v.rdfs_range] {
                    self.for_each_sp(g, p, schema_p, now, cancel, |c| {
                        if !self.by_pred[&p].known_dom_rng.contains(&c) {
                            push_charged(&mut new_dom_rng, c, &mut scratch_held)?;
                        }
                        Ok(true)
                    })?;
                }
                // Restrictions `(r owl:onProperty p)`
                let mut restrs: Vec<u64> = Vec::new();
                self.for_each_po(g, v.owl_on_property, p, now, cancel, |r| {
                    push_charged(&mut restrs, r, &mut scratch_held)?;
                    Ok(true)
                })?;
                restrs.sort_unstable();
                restrs.dedup();
                for r in restrs {
                    // cls-svf1 / cls-svf2
                    self.for_each_sp(g, r, v.owl_some_values_from, now, cancel, |d| {
                        if d == v.owl_thing {
                            if !self.by_pred[&p].known_svf2.contains(&r) {
                                push_charged(&mut new_svf2, r, &mut scratch_held)?;
                            }
                        } else if !self.by_pred[&p].known_svf1.contains(&(r, d)) {
                            push_charged(&mut new_svf1_all, (p, r, d), &mut new_restr_held)?;
                        }
                        Ok(true)
                    })?;
                    // cls-avf
                    self.for_each_sp(g, r, v.owl_all_values_from, now, cancel, |d| {
                        if !self.by_pred[&p].known_avf.contains(&(r, d)) {
                            push_charged(&mut new_avf_all, (p, r, d), &mut new_restr_held)?;
                        }
                        Ok(true)
                    })?;
                    // cls-hv2
                    self.for_each_sp(g, r, v.owl_has_value, now, cancel, |y| {
                        if !self.by_pred[&p].known_hv2.contains(&(r, y)) {
                            push_charged(&mut new_hv2_all, (p, r, y), &mut new_restr_held)?;
                        }
                        Ok(true)
                    })?;
                }
            }

            let comp = self.by_pred.get_mut(&p).expect("admitted predicate");
            comp.schema_unscanned = false;

            // rdf1
            if !comp.rdf1_emitted && comp.has_active() {
                emit(
                    [p, v.rdf_type, v.rdf_property],
                    g,
                    &mut memo,
                    &mut out,
                    &mut out_held,
                )?;
                comp.rdf1_emitted = true;
            }

            // The schema scans exclude known classes. New rules see all
            // members, and only old rules need a separate activation pass.
            new_dom_rng.sort_unstable();
            new_dom_rng.dedup();
            new_svf2.sort_unstable();
            new_svf2.dedup();
            for &c in new_dom_rng.iter().chain(&new_svf2) {
                comp.visit_all_active(|m| {
                    emit([m, v.rdf_type, c], g, &mut memo, &mut out, &mut out_held)?;
                    Ok(true)
                })?;
            }
            if !comp.newly_active_nodes.is_empty() {
                let cap = comp.newly_active_nodes.capacity();
                let _newly_held = comp.held.split(cap * size_of::<u32>());
                let newly = std::mem::take(&mut comp.newly_active_nodes);
                if !comp.known_dom_rng.is_empty() || !comp.known_svf2.is_empty() {
                    for idx in newly {
                        let m = comp.nodes[idx as usize];
                        for &c in comp.known_dom_rng.iter().chain(&comp.known_svf2) {
                            emit([m, v.rdf_type, c], g, &mut memo, &mut out, &mut out_held)?;
                        }
                    }
                }
            }
            for c in new_dom_rng {
                set_insert_charged(&mut comp.known_dom_rng, c, &mut comp.held)?;
            }
            for r in new_svf2 {
                set_insert_charged(&mut comp.known_svf2, r, &mut comp.held)?;
            }
        }

        // Insert newly discovered svf1 / avf / hv2 restrictions into each component's state
        // and evaluate them across all existing active components (Trigger 1).
        new_svf1_all.sort_unstable();
        new_svf1_all.dedup();
        for &(p, r, d) in &new_svf1_all {
            let comp = self.by_pred.get_mut(&p).expect("admitted");
            if set_insert_charged(&mut comp.known_svf1, (r, d), &mut comp.held)? {
                if !comp.svf1_by_filler.contains_key(&d) {
                    map_insert_charged(&mut comp.svf1_by_filler, d, Vec::new(), &mut comp.held)?;
                }
                let list = comp.svf1_by_filler.get_mut(&d).expect("inserted");
                push_charged(list, r, &mut comp.held)?;
            }
        }
        new_avf_all.sort_unstable();
        new_avf_all.dedup();
        for &(p, r, d) in &new_avf_all {
            let comp = self.by_pred.get_mut(&p).expect("admitted");
            if set_insert_charged(&mut comp.known_avf, (r, d), &mut comp.held)? {
                if !comp.avf_by_restr.contains_key(&r) {
                    map_insert_charged(&mut comp.avf_by_restr, r, Vec::new(), &mut comp.held)?;
                }
                let list = comp.avf_by_restr.get_mut(&r).expect("inserted");
                push_charged(list, d, &mut comp.held)?;
            }
        }
        new_hv2_all.sort_unstable();
        new_hv2_all.dedup();
        for &(p, r, y) in &new_hv2_all {
            let comp = self.by_pred.get_mut(&p).expect("admitted");
            set_insert_charged(&mut comp.known_hv2, (r, y), &mut comp.held)?;
        }

        // Trigger 1 for new hv2 restrictions.
        for &(p, r, y) in &new_hv2_all {
            let comp = &self.by_pred[&p];
            if let Some(root) = comp.root_of_active(y) {
                comp.visit_component(root, |m| {
                    emit([m, v.rdf_type, r], g, &mut memo, &mut out, &mut out_held)?;
                    Ok(true)
                })?;
            }
        }
        // Trigger 1 for new svf1 restrictions: scan `(?, rdf:type, d)` and trigger active components.
        for &(p, r, d) in &new_svf1_all {
            let mut hit_roots: FxHashSet<u32> = FxHashSet::default();
            let mut hit_held = Held::new(budget);
            let cd = g.equiv_rep(d);
            self.for_each_po(g, v.rdf_type, cd, now, cancel, |node| {
                if let Some(root) = self.by_pred[&p].root_of_active(node) {
                    set_insert_charged(&mut hit_roots, root, &mut hit_held)?;
                }
                Ok(true)
            })?;
            let comp = &self.by_pred[&p];
            for root in hit_roots {
                comp.visit_component(root, |m| {
                    emit([m, v.rdf_type, r], g, &mut memo, &mut out, &mut out_held)?;
                    Ok(true)
                })?;
            }
        }
        // Trigger 1 for new avf restrictions: scan `(?, rdf:type, r)` and trigger active components.
        for &(p, r, d) in &new_avf_all {
            let mut hit_roots: FxHashSet<u32> = FxHashSet::default();
            let mut hit_held = Held::new(budget);
            let cr = g.equiv_rep(r);
            self.for_each_po(g, v.rdf_type, cr, now, cancel, |node| {
                if let Some(root) = self.by_pred[&p].root_of_active(node) {
                    set_insert_charged(&mut hit_roots, root, &mut hit_held)?;
                }
                Ok(true)
            })?;
            let comp = &self.by_pred[&p];
            for root in hit_roots {
                comp.visit_component(root, |m| {
                    emit([m, v.rdf_type, d], g, &mut memo, &mut out, &mut out_held)?;
                    Ok(true)
                })?;
            }
        }
        drop(new_svf1_all);
        drop(new_avf_all);
        drop(new_hv2_all);
        drop(new_restr_held);

        for comp in self.by_pred.values() {
            if !comp.known_svf1.is_empty() || !comp.known_avf.is_empty() {
                any_svf1_or_avf = true;
                break;
            }
        }

        // Phase 2 (Trigger 2): Scan newly derived `rdf:type` facts in `[type_lo, now)` for
        // `cls-svf1` and `cls-avf`.
        if any_svf1_or_avf && type_lo < now {
            let mut triggered: FxHashSet<(u64, u32, u64)> = FxHashSet::default();
            let mut trig_held = Held::new(budget);
            let mut ticks = 0usize;
            for r in g.cands(None, Some(v.rdf_type), None, type_lo, now).iter() {
                ticks += 1;
                if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
                    anyhow::bail!("reasoning cancelled");
                }
                if !g.alive(r) {
                    continue;
                }
                let t = g.triple(r);
                if t[1] != v.rdf_type {
                    continue;
                }
                let [node, _, cls] = t;
                for &p in &preds {
                    let comp = &self.by_pred[&p];
                    let restrictions = comp.svf1_by_filler.get(&cls);
                    let values = comp.avf_by_restr.get(&cls);
                    if restrictions.is_none() && values.is_none() {
                        continue;
                    }
                    let Some(root) = comp.root_of_active(node) else {
                        continue;
                    };
                    if let Some(restrs) = restrictions {
                        for &restr in restrs {
                            set_insert_charged(&mut triggered, (p, root, restr), &mut trig_held)?;
                        }
                    }
                    if let Some(fillers) = values {
                        for &filler in fillers {
                            set_insert_charged(&mut triggered, (p, root, filler), &mut trig_held)?;
                        }
                    }
                }
            }
            for (p, root, target_cls) in triggered {
                let comp = &self.by_pred[&p];
                comp.visit_component(root, |m| {
                    emit(
                        [m, v.rdf_type, target_cls],
                        g,
                        &mut memo,
                        &mut out,
                        &mut out_held,
                    )?;
                    Ok(true)
                })?;
            }
        }

        // Phase 3 (Trigger 3): Process dirty components (merges and new activations) for
        // `cls-hv2`, `cls-svf1`, and `cls-avf`.
        for &p in &preds {
            if is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            let comp = self.by_pred.get_mut(&p).expect("admitted");
            if comp.dirty_roots.is_empty() {
                continue;
            }
            let cap = comp.dirty_roots.capacity();
            let _dirty_held = comp.held.split(cap * size_of::<u32>());
            let mut dirty = std::mem::take(&mut comp.dirty_roots);
            dirty.retain(|&r| {
                let state = &mut comp.active[r as usize];
                if *state == 0 {
                    return false;
                }
                debug_assert_eq!(*state, 2);
                *state = 1;
                true
            });
            let comp = &self.by_pred[&p];
            let has_checks = !comp.known_hv2.is_empty()
                || !comp.known_svf1.is_empty()
                || !comp.known_avf.is_empty();
            if !has_checks {
                continue;
            }
            dirty.sort_unstable();
            for root in dirty {
                // cls-hv2
                for &(r, y) in &comp.known_hv2 {
                    if comp.root_of_active(y) == Some(root) {
                        comp.visit_component(root, |m| {
                            emit([m, v.rdf_type, r], g, &mut memo, &mut out, &mut out_held)?;
                            Ok(true)
                        })?;
                    }
                }
                // cls-svf1
                for &(r, d) in &comp.known_svf1 {
                    let mut hit = false;
                    comp.visit_component(root, |m| {
                        let probe = g.equiv_canonical([m, v.rdf_type, d]);
                        if g.try_holds_before(&mut memo, &probe, now)? {
                            hit = true;
                            return Ok(false);
                        }
                        Ok(true)
                    })?;
                    if hit {
                        comp.visit_component(root, |m| {
                            emit([m, v.rdf_type, r], g, &mut memo, &mut out, &mut out_held)?;
                            Ok(true)
                        })?;
                    }
                }
                // cls-avf
                for &(r, d) in &comp.known_avf {
                    let mut hit = false;
                    comp.visit_component(root, |m| {
                        let probe = g.equiv_canonical([m, v.rdf_type, r]);
                        if g.try_holds_before(&mut memo, &probe, now)? {
                            hit = true;
                            return Ok(false);
                        }
                        Ok(true)
                    })?;
                    if hit {
                        comp.visit_component(root, |m| {
                            emit([m, v.rdf_type, d], g, &mut memo, &mut out, &mut out_held)?;
                            Ok(true)
                        })?;
                    }
                }
            }
        }

        // Advance `last_rules_row` to `now` (BEFORE merging `out`), so any `rdf:type` facts
        // emitted by this pass are seen by Trigger 2 on the next iteration!
        self.last_rules_row = now;
        self.schema_dirty = false;

        if out.is_empty() {
            return Ok(0);
        }
        let before_merge = g.len();
        g.merge(vec![out], out_held)?;
        let added = g.len() - before_merge;
        if added > 0 {
            // Immediately validate any triples we just merged (e.g. if a domain/range rule
            // typed an admitted predicate as FunctionalProperty).
            self.validate_and_discover_rows(g, terms, budget, cancel)?;
        }
        Ok(added)
    }

    /// Debug/test verification hook confirming final eligibility of every admitted compact
    /// predicate against the saturated residual schema and graph.
    pub(crate) fn verify_final_eligibility(
        &self,
        g: &Graph,
        terms: &Terms,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<()> {
        let now = g.len();
        let mut memo = Memo::default();
        for (&p, comp) in &self.by_pred {
            if is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            if !g.try_holds_before(
                &mut memo,
                &g.equiv_canonical([p, self.vocab.rdf_type, self.vocab.owl_sym_prop]),
                now,
            )? || !g.try_holds_before(
                &mut memo,
                &g.equiv_canonical([p, self.vocab.rdf_type, self.vocab.owl_trans_prop]),
                now,
            )? {
                anyhow::bail!(
                    "compact predicate {p} missing SymmetricProperty or TransitiveProperty in saturated graph"
                );
            }
            if let Some(reason) = self.check_schema_disqualifier(g, p, terms, cancel)? {
                anyhow::bail!("compact predicate {p} failed final schema verification: {reason}");
            }
            for &node in &comp.nodes {
                if !is_resource_endpoint(terms, node) {
                    anyhow::bail!(
                        "compact predicate {p} holds non-resource member {node} in final state"
                    );
                }
                if self.term_has_same_as_alias(g, node) {
                    anyhow::bail!(
                        "compact predicate {p} holds member {node} with owl:sameAs alias in final state"
                    );
                }
            }
            // Confirm no live derived row for `p` leaked into `g`.
            for r in g.cands(None, Some(p), None, g.offset(), now).iter() {
                if g.alive(r) && g.triple(r)[1] == p {
                    anyhow::bail!("compact predicate {p} has live derived row {r} in graph");
                }
            }
            // Confirm exact cardinality is well-defined and >= asserted_count.
            let _ = comp.exact_derived_count()?;
        }
        Ok(())
    }

    // ---- Internal graph scan helpers (visible base + live derived up to `now`) ----

    fn for_each_p(
        &self,
        g: &Graph,
        p: u64,
        now: u32,
        cancel: Option<&AtomicBool>,
        f: impl FnMut(Triple) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        for_each_p(g, p, now, cancel, f)
    }

    fn for_each_sp(
        &self,
        g: &Graph,
        s: u64,
        p: u64,
        now: u32,
        cancel: Option<&AtomicBool>,
        f: impl FnMut(u64) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        for_each_sp(g, s, p, now, cancel, f)
    }

    fn for_each_po(
        &self,
        g: &Graph,
        p: u64,
        o: u64,
        now: u32,
        cancel: Option<&AtomicBool>,
        f: impl FnMut(u64) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        for_each_po(g, p, o, now, cancel, f)
    }
}

fn for_each_p(
    g: &Graph,
    p: u64,
    now: u32,
    cancel: Option<&AtomicBool>,
    mut f: impl FnMut(Triple) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    let mut ticks = 0usize;
    if let Some(base) = g.base()
        && g.reads_base(0, now)
    {
        let mut err: Option<anyhow::Error> = None;
        let mut stopped = false;
        let mut meter = |_| -> anyhow::Result<()> {
            if is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            Ok(())
        };
        base.for_each_metered(None, Some(p), None, &mut meter, |t| {
            if !g.base_triple_visible(&t) {
                return true;
            }
            match f(t) {
                Ok(true) => true,
                Ok(false) => {
                    stopped = true;
                    false
                }
                Err(e) => {
                    err = Some(e);
                    false
                }
            }
        })?;
        if let Some(e) = err {
            return Err(e);
        }
        if stopped {
            return Ok(());
        }
    }
    for r in g.cands(None, Some(p), None, g.offset(), now).iter() {
        ticks += 1;
        if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
            anyhow::bail!("reasoning cancelled");
        }
        if !g.alive(r) {
            continue;
        }
        let t = g.triple(r);
        if t[1] == p && !f(t)? {
            return Ok(());
        }
    }
    Ok(())
}

fn for_each_sp(
    g: &Graph,
    s: u64,
    p: u64,
    now: u32,
    cancel: Option<&AtomicBool>,
    mut f: impl FnMut(u64) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    let cs = g.equiv_rep(s);
    let cp = g.equiv_rep(p);
    let mut ticks = 0usize;
    if let Some(base) = g.base()
        && g.reads_base(0, now)
    {
        let mut err: Option<anyhow::Error> = None;
        let mut stopped = false;
        let mut meter = |_| -> anyhow::Result<()> {
            if is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            Ok(())
        };
        base.for_each_metered(Some(cs), Some(cp), None, &mut meter, |t| {
            if !g.base_triple_visible(&t) {
                return true;
            }
            match f(t[2]) {
                Ok(true) => true,
                Ok(false) => {
                    stopped = true;
                    false
                }
                Err(e) => {
                    err = Some(e);
                    false
                }
            }
        })?;
        if let Some(e) = err {
            return Err(e);
        }
        if stopped {
            return Ok(());
        }
    }
    for r in g.cands(Some(cs), Some(cp), None, g.offset(), now).iter() {
        ticks += 1;
        if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
            anyhow::bail!("reasoning cancelled");
        }
        if !g.alive(r) {
            continue;
        }
        let t = g.triple(r);
        if t[0] == cs && t[1] == cp && !f(t[2])? {
            return Ok(());
        }
    }
    Ok(())
}

fn for_each_po(
    g: &Graph,
    p: u64,
    o: u64,
    now: u32,
    cancel: Option<&AtomicBool>,
    mut f: impl FnMut(u64) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    let cp = g.equiv_rep(p);
    let co = g.equiv_rep(o);
    let mut ticks = 0usize;
    if let Some(base) = g.base()
        && g.reads_base(0, now)
    {
        let mut err: Option<anyhow::Error> = None;
        let mut stopped = false;
        let mut meter = |_| -> anyhow::Result<()> {
            if is_cancelled(cancel) {
                anyhow::bail!("reasoning cancelled");
            }
            Ok(())
        };
        base.for_each_metered(None, Some(cp), Some(co), &mut meter, |t| {
            if !g.base_triple_visible(&t) {
                return true;
            }
            match f(t[0]) {
                Ok(true) => true,
                Ok(false) => {
                    stopped = true;
                    false
                }
                Err(e) => {
                    err = Some(e);
                    false
                }
            }
        })?;
        if let Some(e) = err {
            return Err(e);
        }
        if stopped {
            return Ok(());
        }
    }
    for r in g.cands(None, Some(cp), Some(co), g.offset(), now).iter() {
        ticks += 1;
        if ticks & POLL_MASK == 0 && is_cancelled(cancel) {
            anyhow::bail!("reasoning cancelled");
        }
        if !g.alive(r) {
            continue;
        }
        let t = g.triple(r);
        if t[1] == cp && t[2] == co && !f(t[0])? {
            return Ok(());
        }
    }
    Ok(())
}

/// Checked minimum `Vec<T>` allocation bytes for `count` items of size `elem_bytes`,
/// returning `None` if `count * elem_bytes` overflows `usize` or Rust's `isize::MAX`
/// allocation limit (independent of any memory budget).
pub(crate) fn checked_vec_layout_bytes(count: u128, elem_bytes: usize) -> Option<usize> {
    let bytes_u128 = count.checked_mul(elem_bytes as u128)?;
    let bytes = usize::try_from(bytes_u128).ok()?;
    (bytes <= isize::MAX as usize).then_some(bytes)
}

/// Checked minimum hash-set table allocation bytes for `count` items of size `elem_bytes`,
/// returning `None` if table layout overflows `usize` or Rust's `isize::MAX` allocation
/// limit (independent of any memory budget).
pub(crate) fn checked_set_layout_bytes(count: u128, elem_bytes: usize) -> Option<usize> {
    let n = usize::try_from(count).ok()?;
    if n == 0 {
        return Some(0);
    }
    let cap = table_capacity(n);
    if cap == 0 {
        return None;
    }
    let bytes = table_bytes(cap, elem_bytes);
    if bytes == 0 || bytes > isize::MAX as usize {
        None
    } else {
        Some(bytes)
    }
}

#[cfg(test)]
#[test]
fn a_large_component_queues_each_surviving_root_once() {
    let budget = Budget::unlimited();
    let mut component = PredicateComponent::new(17, &budget);
    for i in 1..1024 {
        assert!(component.add_edge(0, i).unwrap());
        assert!(!component.add_edge(i, 0).unwrap());
    }
    assert_eq!(component.dirty_roots.len(), 1);
    assert!(component.add_edge(2000, 2000).unwrap());
    assert!(component.add_edge(2000, 1).unwrap());
    assert_eq!(component.dirty_roots.len(), 2);
    assert_eq!(component.exact_logical_pairs().unwrap(), 1025u128.pow(2));
    drop(component);
    assert_eq!(budget.used(), 0);
}
