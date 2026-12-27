//! A tableau for the module of the classes that the bounds leave open.
//!
//! The run of Tier D on a module derives every consequence of every class at once, and
//! on a module with universal restrictions over inverse properties beside disjunctions
//! it passes its bound on conclusions. This module decides the same rows one
//! satisfiability test at a time, with a tableau for SROIQ(D) following Horrocks,
//! Sattler and Tobies ("Practical reasoning for very expressive description logics",
//! Logic Journal of the IGPL 8(3), 2000), Horrocks, Kutz and Sattler ("The Even More
//! Irresistible SROIQ", KR 2006) and Motik, Shearer and Horrocks ("Hypertableau
//! reasoning for description logics", JAIR 36, 2009): expansion rules for conjunctions,
//! disjunctions, universal restrictions over transitive properties and ε-eliminated
//! automata for regular property chains, at-least and at-most restrictions with the
//! choose rule, nominals (`ObjectOneOf` and `ObjectHasValue`), ABox assertions
//! (`ClassAssertion`, `ObjectPropertyAssertion`, `NegativeObjectPropertyAssertion`,
//! `DataPropertyAssertion`, `NegativeDataPropertyAssertion`, `SameIndividual` and
//! `DifferentIndividuals`), nominal identification (`o`-rule) and nominal-preserving
//! merges with the NN-rule, reflexive, irreflexive, asymmetric and disjoint simple
//! properties, `ObjectHasSelf` loop tracking and merging, local datatype satisfiability
//! checks through `dtcheck`, pairwise anywhere blocking, trail-based undo and
//! dependency-directed backtracking. It also uses the lazy unfolding and absorption of
//! Horrocks ("Implementation and optimisation techniques", chapter 9 of the Description
//! Logic Handbook, 2003).
//!
//! *The fragment.* The module may hold class axioms, object property axioms
//! (hierarchy, inverses, symmetry, transitivity, regular property chains, reflexivity,
//! irreflexivity, asymmetry, disjointness, functionality, domains and ranges), data
//! property axioms (hierarchy, ranges, disjointness, functionality and domains),
//! datatype definitions, and ABox assertions over named and anonymous individuals. Class
//! expressions are built from named classes with intersections, unions, complements,
//! nominals (`ObjectOneOf`, `ObjectHasValue` over named individuals), existential,
//! universal, number, self (`ObjectHasSelf`) and data restrictions. Non-simple
//! properties (transitive, chain super-properties, or above one) in number restrictions,
//! self restrictions, or irreflexive, asymmetric, disjoint or functional axioms,
//! non-regular chains, `HasKey`, top or bottom properties outside trivial declarations
//! and `SubObjectPropertyOf(_, owl:topObjectProperty)`, and any other construct make
//! [`Kb::read`] decline, and the caller keeps what it had.
//!
//! *The axioms.* Every inclusion `C ⊑ D` is read as the disjunction `¬C ⊔ D` in negation
//! normal form. A disjunction with a negated class `¬A` among its disjuncts is unfolded
//! from `A`: an element with `A` takes the rest of the disjunction. A disjunction with a
//! negated nominal `¬{a}` is absorbed directly onto individual `a`. One whose only
//! negative part is `∀R.¬X` with such a class or nominal in `X` is first moved to the
//! successor, as `X ⊑ ∀R⁻.rest`, and one that says an element has no `R`-successor is
//! applied to every element with one. Any other disjunction is applied to every element.
//! Each reading is equivalent to the inclusion, so an interpretation that makes a named
//! class true exactly where its name is in a label satisfies the axioms.
//!
//! *A test.* A completion graph holds nominal root nodes for ABox individuals, non-tree
//! edges among nominal and blockable nodes, and trees of blockable nodes, each with a
//! label of concepts and edges labelled with properties closed under the hierarchy. The
//! rules run to a graph that is complete and free of clashes, which shows the query
//! satisfiable with every named class outside each node's label false at that element, or
//! to a clash under every choice, which shows it unsatisfiable. Each concept carries the
//! choices it depends on, and a clash returns to the latest choice among its
//! dependencies. A rule that makes a blockable node runs only when no other rule applies
//! and only at a node that no earlier unblocked pair blocks (pairwise anywhere blocking;
//! nominal nodes are never blocked).
//!
//! *The rows.* For a class `C` of the open classes the first test is `C` alone (or
//! directly `C ⊓ ¬D` when the upper bounds leave a single candidate `D`). Its model
//! leaves as candidates the classes in the root's label that the lower bound does not
//! already prove (intersected with the upper bounds' candidates when present), and each
//! candidate `D` is settled by the test of `C ⊓ ¬D`, whose model removes every candidate
//! outside its root's label and harvests refutations across all live nodes. When the
//! Horn bounds leave consistency or individual types unsettled on a small ontology,
//! [`settle_full`] checks consistency and settles both class rows and named individual
//! types directly. The inclusions and class assertions proved are returned as axioms,
//! which the answer's run reads beside the lower bound.
//!
//! Every test charges its nodes, labels, trails and saved states to the caller's meter
//! before it allocates them, counts its steps against one bound for the whole call, and
//! polls the deadline and cancellation.
use super::super::dl_card::{
    self, AnchorChoice, ColumnAssumption, CountBudget, CountInterface, CountObserver, CountProblem,
    CountRoleClause, CountRow, CountSolveStatus, CountTold, RegionEnumStatus, RegionKey,
    SolveHooks, WordSet,
};
use super::super::dtcheck::range::{Defs, Fail, Ranges, Rid};
use super::super::dtcheck::solve::{
    Answer as DataAnswer, Atom as DataAtom, Bounds as DataBounds, Problem as DataProblem,
    Prop as DataProp, check_component as check_data_part, components,
};
use super::*;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// The most steps of the tests of one call.
pub(super) const WORK: usize = 1 << 26;
/// The most nodes of one completion tree.
const NODES: usize = 1 << 16;
const _: () = assert!(NODES <= u16::MAX as usize + 1);

/// The node limit leaves room for the field tag in the old eight-byte slot.
enum Edit {
    Snapshot,
    Label { clear_bit: bool },
    Up,
    Link,
    SelfRole,
    Child,
    Distinct,
    Disjoint,
    Guard,
    SomeGuard,
}

struct NodeUndo {
    node: u16,
    edit: Edit,
    value: u32,
}
const _: () = assert!(size_of::<NodeUndo>() == 8);
/// The most members of a property disjointness that is read as its pairs.
const PAIRS: usize = 64;
/// Class disjointness above this width uses linear-space disjoint groups instead of pairs.
const PAIRWISE_DISJOINT: usize = 16;
/// The most disjunctions that one axiom is read as.
const READINGS: usize = 64;
/// The largest number of an at-least restriction.
pub(super) const LEAST: u32 = 32;
/// Maximum nominal nesting level created by the NN-rule.
const MAX_NN_LEVEL: u32 = 32;
/// The most states of the role-chain automata of one module.
const MAX_NFA_STATES: usize = 32_768;
/// The most cached datatype-satisfiability checks of one module.
const MAX_DATA_CACHE: usize = 1 << 14;
/// The bytes that a test reserves at a time.
const CHUNK: usize = 1 << 16;

const TOP: u32 = 0;
const BOT: u32 = 1;
/// Sentinel in `Kb::neg` for internal guard/NFA concepts that have no complement entry.
const NO_NEG: u32 = u32::MAX - 1;

/// A concept in negation normal form. The operands are concepts by their numbers.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Con {
    Top,
    Bot,
    Atom(u32),
    Not(u32),
    /// `{o_i}`: singleton nominal for individual `i`
    Nom(u32),
    /// `¬{o_i}`
    NotNom(u32),
    And(Box<[u32]>),
    Or(Box<[u32]>),
    /// `∀R.C`
    All(u32, u32),
    /// `∀(NFA state q).C`, internal positive-only concept for regular property chains
    AllNfa(u32, u32),
    /// `¬Atom(a) ⊔ C`, internal positive-only Horn guard (fires `C` deterministically when `Atom(a)` holds)
    IfAtom(u32, u32),
    /// `∀R.¬Atom(b) ⊔ C` for simple `R`, internal positive-only Horn guard (fires `C` when an `R`-neighbour has `Atom(b)`)
    IfSome(u32, u32, u32),
    /// `≥n R.C`, with `∃R.C` for one
    Least(u64, u32, u32),
    /// `≤n R.C` for one or more
    Most(u64, u32, u32),
    /// `∃R.Self`
    SelfRole(u32),
    /// `¬∃R.Self`
    NotSelfRole(u32),
    /// A data restriction, index into [`Kb::data_atoms`]
    Data(u32),
}

/// What ends a test before its verdict.
#[derive(Debug)]
enum Stop {
    /// a clash under the choices of a dependency set
    Clash(u32),
    /// past a bound of the call
    Over,
    Fail(Error),
}

impl From<ScanStop> for Stop {
    fn from(e: ScanStop) -> Self {
        match e {
            ScanStop::Over => Stop::Over,
            ScanStop::Caller(e) => Stop::Fail(e),
        }
    }
}

impl From<Error> for Stop {
    fn from(e: Error) -> Self {
        Stop::Fail(e)
    }
}

/// Bytes reserved from the caller's meter in chunks and given back together.
struct Reserve {
    used: usize,
    reserved: usize,
}

impl Reserve {
    fn need(&mut self, bytes: usize, s: &Scratch<'_>) -> Result<(), Error> {
        let used = self.used.saturating_add(bytes);
        if used > self.reserved {
            let more = (used - self.reserved).max(CHUNK);
            s.grow(more)?;
            self.reserved += more;
        }
        self.used = used;
        Ok(())
    }

    fn reserve_one<T>(&mut self, v: &mut Vec<T>, s: &Scratch<'_>) -> Result<(), Error> {
        if v.len() == v.capacity() {
            let old = v.capacity();
            let new = old.saturating_mul(2).max(4);
            self.need(new.saturating_mul(size_of::<T>()), s)?;
            v.reserve_exact(new - old);
            self.release(old * size_of::<T>(), s);
        }
        Ok(())
    }

    fn reserve_map_one<K: Eq + std::hash::Hash, V>(
        &mut self,
        map: &mut HashMap<K, V>,
        s: &Scratch<'_>,
    ) -> Result<(), Error> {
        if map.len() == map.capacity() {
            let entry = size_of::<(K, V)>();
            let cap = map.capacity();
            let old = crate::classify::hash_table_size(cap, entry);
            let new = crate::classify::next_hash_table_bytes(cap, entry).unwrap_or(usize::MAX);
            // Admit the new hash table while the old table is still live during rehash.
            self.need(new, s)?;
            map.reserve(1);
            let actual = crate::classify::hash_table_size(map.capacity(), entry);
            self.release(old, s);
            if actual < new {
                self.release(new - actual, s);
            } else if actual > new {
                self.need(actual - new, s)?;
            }
        }
        Ok(())
    }

    fn push<T>(&mut self, v: &mut Vec<T>, entry: T, s: &Scratch<'_>) -> Result<(), Error> {
        self.reserve_one(v, s)?;
        v.push(entry);
        Ok(())
    }

    fn release(&mut self, bytes: usize, s: &Scratch<'_>) {
        self.used = self.used.saturating_sub(bytes);
        let keep = self.used.saturating_add(CHUNK);
        if self.reserved > keep {
            s.meter.free(self.reserved - keep);
            self.reserved = keep;
        }
    }

    #[cfg(test)]
    fn free(&mut self, s: &Scratch<'_>) {
        s.meter.free(self.reserved);
        self.reserved = 0;
        self.used = 0;
    }
}

/// The blocking conditions of a search. Each one also accepts what the ones before it do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Blocking {
    /// equal labels of the nodes, their parents and the edges between them
    Pairwise,
    /// equal labels of the nodes, where nothing looks back to the parent
    Core,
    /// a label within the blocker's label, where the added concepts need nothing more
    Subset,
}

impl Blocking {
    /// The condition to fall back to when a completion under this one is not valid.
    fn narrower(self) -> Option<Self> {
        match self {
            Blocking::Subset => Some(Blocking::Core),
            Blocking::Core => Some(Blocking::Pairwise),
            Blocking::Pairwise => None,
        }
    }
}

/// The settings that only tests change. A build without tests has these fixed answers.
#[cfg(not(test))]
impl Kb {
    #[inline(always)]
    fn blocking(&self) -> Blocking {
        Blocking::Subset
    }
    #[inline(always)]
    fn merges_pseudo_models(&self) -> bool {
        true
    }
    #[inline(always)]
    fn harvests_models(&self) -> bool {
        true
    }
    #[inline(always)]
    fn reuses_abox(&self) -> bool {
        true
    }
    #[inline(always)]
    fn chronological(&self) -> bool {
        false
    }
}

/// Counts one use of a shortcut in a test build.
macro_rules! tally {
    ($kb:expr, $field:ident) => {
        #[cfg(test)]
        $kb.controls.tally.$field.add(1);
    };
}

/// Execution policy for counted-proxy symbolic cardinality mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CountedMode {
    /// Automatically enable symbolic counted mode per counted-eligible role component that
    /// carries a cardinality bound exceeding `LEAST` (`Min > LEAST` or `Max/Exact >= LEAST`).
    Auto,
    /// Force the legacy explicit `<= 32` tableau path.
    #[cfg(test)]
    ExplicitOnly,
    /// Force symbolic counted mode whenever at least one component is admitted.
    #[cfg(test)]
    CountedOnly,
}

/// Forward existential observer lowered from `Domain(r, D)` or `∃r.F ⊑ D` before absorption.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SourceObserver {
    /// Forward role ID (even).
    role: u32,
    /// Trigger target concept: `TOP`, `Con::Atom(_)`, or `Con::Nom(_)`.
    target: u32,
    /// Effect concept asserted on the source node when triggered.
    effect: u32,
}

/// Connected component of forward object properties.
#[derive(Clone, Debug)]
struct RoleComponent {
    /// Sorted unique forward role IDs (even) in this component.
    roles: Box<[u32]>,
}

/// Told subsumption and disjointness facts collected from source axioms before absorption.
#[derive(Clone, Debug, Default)]
struct ToldInfo {
    /// Raw told subclass edges `(sub_atom, sup_atom)` before transitive closure.
    raw_edges: Vec<(u32, u32)>,
    /// Raw told pairwise disjoint pairs `(a, b)`.
    raw_pair_disj: Vec<(u32, u32)>,
    /// Transitive closure of told superclasses per atom `0..total_atoms` (sorted, includes self).
    supers: Vec<Box<[u32]>>,
    /// Symmetric pairwise disjoint atoms per atom `0..total_atoms` (sorted).
    pair_disjoint: Vec<Box<[u32]>>,
    /// Atoms proved unsatisfiable from told axioms alone.
    unsat: Vec<bool>,
}

/// Pre-absorption profile for symbolic counted-proxy mode.
#[derive(Clone, Debug, Default)]
struct CountedProfile {
    /// Whether at least one role component is admitted to counted-proxy mode under the
    /// module-level soundness invariants.
    admitted: bool,
    /// Whether symbolic counted-proxy mode is active for at least one role component in this `Kb`.
    active: bool,
    /// Whether every forward object property component in the module is counted in this `Kb`.
    /// When `false` and `active` is `true`, non-counted roles use the standard tableau path.
    all_counted: bool,
    /// Per forward object property (`r / 2`) counted-mode activation (`true` only when `active`
    /// is `true` and the property's connected component is counted under the selected mode).
    counted_role: Vec<bool>,
    /// Connected components of forward object properties.
    role_components: Vec<RoleComponent>,
    /// Map from forward property index `r / 2` to component index in `role_components`.
    role_comp_of: Vec<u32>,
    /// Global source observers lowered from `Domain(r, D)` and `∃r.Atom/Nom ⊑ D`.
    observers: Vec<SourceObserver>,
    /// Observer indices into `observers` indexed by forward property `r / 2`.
    observers_by_role: Vec<Box<[u32]>>,
    /// Told class hierarchy and disjointness profile.
    told_types: ToldInfo,
    /// Whether the module mentions any individuals or nominals (`ObjectOneOf`/`ObjectHasValue`).
    has_nominals: bool,
    /// Whether every TBox nominal in the module is an `ObjectHasValue(p, _)` on a pure-forward
    /// eligible role component (no `ObjectOneOf`, no `ObjectHasValue` on any non-eligible
    /// component, and no unknown roles). When true, anonymous subtrees can never create
    /// backward-observable edges into nominals, so both mixed counted-proxy unraveling and
    /// core single blocking remain sound in the presence of nominals.
    safe_forward_nominals: bool,
}

impl CountedProfile {
    /// Whether role ID `r` is a forward role belonging to an active counted-eligible component.
    #[inline]
    fn is_counted_role(&self, r: u32) -> bool {
        self.active
            && r.is_multiple_of(2)
            && self
                .counted_role
                .get((r / 2) as usize)
                .copied()
                .unwrap_or(false)
    }

    /// Whether any role in this `Kb` uses the standard explicit tableau rules.
    #[inline]
    fn has_non_counted_roles(&self) -> bool {
        !self.active || !self.all_counted
    }

    /// Whether role ID `r` is a forward role belonging to component `comp`.
    #[inline]
    fn role_in_comp(&self, r: u32, comp: u32) -> bool {
        r.is_multiple_of(2) && self.role_comp_of.get((r / 2) as usize).copied() == Some(comp)
    }

    /// Local index of forward role `r` inside component `comp`, if it belongs to `comp`.
    #[inline]
    fn local_role_index(&self, r: u32, comp: u32) -> Option<usize> {
        if !self.role_in_comp(r, comp) {
            return None;
        }
        self.role_components[comp as usize]
            .roles
            .binary_search(&r)
            .ok()
    }
}

/// Validated regular property-chain hierarchy ready for on-demand ε-NFA construction.
struct PreparedChains {
    ranks: usize,
    rank_of: Vec<usize>,
    reg_chains: Vec<(usize, u8, Vec<u32>, u32)>,
    order: Vec<usize>,
    tmp_bytes: usize,
}

/// The immutable tables of one exact module and counted mode.
struct KbCore {
    /// real named classes (indices `0..atoms.len()`)
    atoms: Vec<Class>,
    atom_of: HashMap<Class, u32>,
    occurrences: Vec<u32>,
    /// Probed before freezing the concept pool, under this exact module.
    shared_neg: Option<Box<(u32, Option<PseudoSummary>)>>,
    /// total atoms including auxiliary atoms for large complex `DisjointClasses`
    total_atoms: u32,
    /// disjoint-class group IDs per atom (sorted)
    atom_disj_groups: Vec<Vec<u32>>,
    next_disj_group: u32,
    /// whether each atom's unfold axioms contain a generating (`Least`) concept
    atom_generates: Vec<bool>,
    /// all ABox / nominal individuals (named and anonymous)
    individuals: Vec<Individual>,
    ind_of: HashMap<Individual, u32>,
    /// named individuals paired with their `ind_id`
    named_inds: Vec<(NamedIndividual, u32)>,
    /// initial concepts asserted on each individual (including absorbed `¬{i} ⊔ rest`)
    ind_assertions: Vec<Vec<u32>>,
    /// `ObjectPropertyAssertion(r, a, b)` as `(a, b, r)`
    obj_assertions: Vec<(u32, u32, u32)>,
    /// `SameIndividual` pairs `(a, b)`
    same_ind: Vec<(u32, u32)>,
    /// `DifferentIndividuals` group IDs per individual (sorted)
    ind_diff_groups: Vec<Vec<u32>>,
    next_diff_group: u32,
    properties: HashMap<ObjectProperty, u32>,
    /// the properties above each property, itself among them, sorted
    sup: Vec<Box<[u32]>>,
    transitive: Vec<bool>,
    /// whether each property is non-simple (transitive, chain superrole, or has one below)
    non_simple: Vec<bool>,
    /// whether each property holds a property chain at or below it
    has_chain: Vec<bool>,
    /// whether each property is reflexive (closed under `sup` and `inv`)
    reflexive: Vec<bool>,
    /// whether each property is asymmetric (symmetric in `inv`)
    asymmetric: Vec<bool>,
    /// whether each property is functional (simple roles only)
    functional: Vec<bool>,
    /// properties disjoint from each property
    disjoint_roles: Vec<Box<[u32]>>,
    /// the transitive properties below each property
    trans_sub: Vec<Box<[u32]>>,
    /// start state in the chain NFA for each role, or `u32::MAX` when `!has_chain[r]`
    nfa_start: Vec<u32>,
    /// whether each NFA state is accepting
    nfa_accept: Vec<bool>,
    /// outgoing `(role, next_state)` transitions of each NFA state
    nfa_trans: Vec<Box<[(u32, u32)]>>,
    /// the concepts of every successor over a property
    range: Vec<Vec<u32>>,
    /// cached auxiliary atoms for absorbed `∃r.B` (`B ⊑ ∀r⁻.aux`)
    exist_aux: HashMap<(u32, u32), u32>,
    /// cached auxiliary atoms for absorbed conjunctions `A_1 ⊓ … ⊓ A_k ⊑ aux`
    conj_aux: HashMap<Box<[u32]>, u32>,
    /// the concepts of every element of a named class
    unfold: Vec<Vec<u32>>,
    /// the concepts of every element
    global: Vec<u32>,
    /// data properties and their hierarchy, ranges, domains, disjointness and functionality
    data_properties: HashMap<DataProperty, usize>,
    data_props: Vec<DataProp>,
    data_sup: Vec<Box<[usize]>>,
    data_domains: Vec<Vec<u32>>,
    data_disjoint: Vec<(usize, usize)>,
    data_functional: Vec<bool>,
    /// component of each property under superproperty and disjointness links
    data_part: Vec<usize>,
    data_local: Vec<usize>,
    data_defs: Defs,
    /// Symbolic counted-proxy profile built before absorption.
    counted: CountedProfile,
    /// Whether any TBox/RBox concept expression in the module mentions a nominal
    /// (`ObjectOneOf` or `ObjectHasValue`). When false and consistency is known,
    /// class satisfiability / subsumption tests can skip ABox initialization by
    /// the disjoint-union model property of SRIQ(D).
    has_nominals: bool,
}

struct Kb {
    core: Arc<KbCore>,
    cons: Concepts,
    /// the negation of each concept, or `u32::MAX` before it is asked for
    neg: Vec<u32>,
    /// the qualifiers of the at-most restrictions and their negations
    quals: Vec<bool>,
    /// set when an axiom directly states a contradiction (e.g. `DifferentIndividuals(a, a)`)
    inconsistent: bool,
    /// Component-local property constraints and functional upper bounds.
    data_problems: Vec<DataProblem>,
    /// interned datatype ranges and datatype definitions
    ranges: Ranges,
    data_atoms: Vec<DataAtom>,
    data_atom_of: HashMap<(u8, usize, u64, Rid), u32>,
    data_cache: HashMap<Box<[u32]>, bool>,
    /// Cached deterministic pre-completion of the ABox (`dep = 0`), shared COW via `Rc<Node>`.
    base_abox: BaseAboxState,
    /// Cached complete clash-free model of the ABox (`dep = 0`), used as a one-sided SAT
    /// witness seed for class tests on nominal KBs.
    complete_abox: CompleteAboxState,
    mem: Reserve,
    #[cfg(test)]
    controls: controls::Controls,
    /// whether the axioms alone, before any search, state a contradiction
    #[cfg(test)]
    read_inconsistent: bool,
}

/// The concept dictionary is frozen immediately before dispatch. Search
/// still interns lazy negations and NFA states in a worker-local suffix.
#[derive(Default)]
struct Pool {
    cons: Vec<Con>,
    index: HashMap<Con, u32>,
}

#[derive(Default)]
struct Concepts {
    base: Option<Arc<Pool>>,
    local: Pool,
}

impl Concepts {
    #[cfg(test)]
    fn iter(&self) -> impl Iterator<Item = &Con> {
        self.base
            .iter()
            .flat_map(|pool| pool.cons.iter())
            .chain(&self.local.cons)
    }
    fn lookup(&self, c: &Con) -> Option<&u32> {
        self.base
            .as_ref()
            .and_then(|pool| pool.index.get(c))
            .or_else(|| self.local.index.get(c))
    }

    fn len(&self) -> usize {
        self.base.as_ref().map_or(0, |b| b.cons.len()) + self.local.cons.len()
    }
}

impl std::ops::Index<usize> for Concepts {
    type Output = Con;
    #[inline]
    fn index(&self, i: usize) -> &Con {
        if let Some(base) = &self.base {
            if i < base.cons.len() {
                return &base.cons[i];
            }
            return &self.local.cons[i - base.cons.len()];
        }
        &self.local.cons[i]
    }
}

impl std::ops::Deref for Kb {
    type Target = KbCore;
    fn deref(&self) -> &KbCore {
        &self.core
    }
}

impl std::ops::DerefMut for Kb {
    fn deref_mut(&mut self) -> &mut KbCore {
        Arc::get_mut(&mut self.core).expect("only the compiler writes shared tables")
    }
}

/// Only immutable references cross the thread boundary. In particular
/// no search node, trail or reference-counted ABox enters a worker.
struct WorkerSeed<'a> {
    snapshot: Option<AboxSnapshot<'a>>,
    core: &'a Arc<KbCore>,
    cons: &'a Arc<Pool>,
    neg: &'a [u32],
    quals: &'a [bool],
    inconsistent: bool,
    ranges: &'a Ranges,
    data_problems: &'a Vec<DataProblem>,
    data_atoms: &'a Vec<DataAtom>,
    data_atom_of: &'a HashMap<(u8, usize, u64, Rid), u32>,
    bytes: usize,
    #[cfg(test)]
    controls: &'a controls::Controls,
    #[cfg(test)]
    read_inconsistent: bool,
}

impl Kb {
    // Release the reservation only after the local search state and
    // our references to the compiled tables have been destroyed.
    fn free(self, s: &Scratch<'_>) {
        let reserved = self.mem.reserved;
        drop(self);
        s.meter.free(reserved);
    }

    fn workers(&mut self, s: &Scratch<'_>) -> Result<WorkerSeed<'_>, Error> {
        if self.cons.base.is_none() {
            self.mem
                .need(size_of::<Pool>() + 2 * size_of::<usize>(), s)?;
            self.cons.base = Some(Arc::new(std::mem::take(&mut self.cons.local)));
        }
        // The parent does no search between parallel dispatches.
        debug_assert!(self.cons.local.cons.is_empty());
        let mut bytes = self
            .ranges
            .bytes()
            .saturating_add(vec_bytes(&self.neg))
            .saturating_add(vec_bytes(&self.quals))
            .saturating_add(vec_bytes(&self.data_problems))
            .saturating_add(vec_bytes(&self.data_atoms))
            .saturating_add(crate::classify::hash_table_size(
                self.data_atom_of.capacity(),
                size_of::<((u8, usize, u64, Rid), u32)>(),
            ));
        for (i, p) in self.data_problems.iter().enumerate() {
            if i.is_multiple_of(32) {
                poll(s.limits)?;
            }
            bytes = bytes
                .saturating_add(vec_bytes(&p.atoms))
                .saturating_add(vec_bytes(&p.disjoint))
                .saturating_add(vec_bytes(&p.props));
            for prop in &p.props {
                bytes = bytes
                    .saturating_add(vec_bytes(&prop.ranges))
                    .saturating_add(vec_bytes(&prop.supers));
            }
        }
        let snapshot = match &self.complete_abox {
            CompleteAboxState::Ready(model) if !self.counted.active => {
                AboxSnapshot::capture(model, &mut self.mem, s)?
            }
            _ => None,
        };
        bytes = bytes.saturating_add(snapshot.as_ref().map_or(0, |view| view.bytes));
        Ok(WorkerSeed {
            snapshot,
            core: &self.core,
            cons: self.cons.base.as_ref().unwrap(),
            neg: &self.neg,
            quals: &self.quals,
            inconsistent: self.inconsistent,
            ranges: &self.ranges,
            data_problems: &self.data_problems,
            data_atoms: &self.data_atoms,
            data_atom_of: &self.data_atom_of,
            bytes,
            #[cfg(test)]
            controls: &self.controls,
            #[cfg(test)]
            read_inconsistent: self.read_inconsistent,
        })
    }
}

impl WorkerSeed<'_> {
    fn worker(&self, s: &Scratch<'_>) -> Result<Kb, Error> {
        s.grow(self.bytes)?;
        let complete_abox = match &self.snapshot {
            Some(snapshot) => match snapshot.restore(s) {
                Ok(state) => state,
                Err(e) => {
                    s.meter.free(self.bytes);
                    return Err(e);
                }
            },
            None => CompleteAboxState::Unbuilt,
        };
        Ok(Kb {
            core: Arc::clone(self.core),
            cons: Concepts {
                base: Some(Arc::clone(self.cons)),
                local: Pool::default(),
            },
            neg: self.neg.to_vec(),
            quals: self.quals.to_vec(),
            inconsistent: self.inconsistent,
            ranges: self.ranges.clone(),
            data_atoms: self.data_atoms.clone(),
            data_atom_of: self.data_atom_of.clone(),
            data_problems: self.data_problems.clone(),
            data_cache: HashMap::new(),
            base_abox: BaseAboxState::Unbuilt,
            complete_abox,
            mem: Reserve {
                used: self.bytes,
                reserved: self.bytes,
            },
            #[cfg(test)]
            controls: self.controls.clone(),
            #[cfg(test)]
            read_inconsistent: self.read_inconsistent,
        })
    }
}

/// A borrowed view of a completed ABox. Only slices and scalar IDs
/// cross the worker boundary. Nodes, mutation trails and live-byte
/// counters remain local to their search. Counted proxy plans have
/// further ownership and dependency state and stay on the original path.
struct NodeView<'a> {
    parent: u32,
    up: &'a [(u32, u32)],
    links: &'a [(u32, u32, u32)],
    self_roles: &'a [(u32, u32)],
    label: &'a [(u32, u32)],
    children: &'a [u32],
    distinct: &'a [(u32, u32)],
    disj_hit: &'a [(u32, u32, u32)],
    noms: &'a [(u32, u32)],
    guards: &'a [(u32, u32, u32)],
    some_guards: &'a [(u32, u32, u32, u32)],
    merged_into: u32,
    nom_level: u32,
    is_nominal: bool,
    pruned: bool,
    sig: u64,
    /// A clear bit rules out a concept. A hit still needs its exact label entry.
    label_bits: u64,
    atoms_sig: u64,
    links_sig: u64,
    bytes: usize,
}

struct AboxSnapshot<'a> {
    deterministic: bool,
    checked: &'a [BlockState],
    bytes: usize,
    nodes: Vec<NodeView<'a>>,
    nom_node: &'a [u32],
    test_root: u32,
    agenda: &'a [(u32, u32)],
    o_queue: &'a [(u32, u32)],
    data_dirty: &'a [u32],
    dirty_det: &'a [u32],
    ors: &'a [(u32, u32)],
    dirty: &'a [u32],
    leasts: &'a [(u32, u32)],
    leasts_head: usize,
    count: &'a CountRuntime,
    early_leasts: &'a [usize],
    early_leasts_head: usize,
}

impl<'a> AboxSnapshot<'a> {
    fn capture(
        model: &'a CompleteAbox,
        mem: &mut Reserve,
        s: &Scratch<'_>,
    ) -> Result<Option<Self>, Error> {
        let st = &model.st;
        if !st.count.dirty_trail.is_empty() {
            return Ok(None);
        }
        mem.need(st.nodes.len().saturating_mul(size_of::<NodeView<'_>>()), s)?;
        let mut nodes = Vec::with_capacity(st.nodes.len());
        for (i, n) in st.nodes.iter().enumerate() {
            if i.is_multiple_of(32) {
                poll(s.limits)?;
            }
            if n.proxy.is_some()
                || !n.count_plans.is_empty()
                || !n.count_assumptions.is_empty()
                || !n.forbidden_anchor_edges.is_empty()
            {
                return Ok(None);
            }
            nodes.push(NodeView {
                parent: n.parent,
                up: &n.up,
                links: &n.links,
                self_roles: &n.self_roles,
                label: &n.label,
                children: &n.children,
                distinct: &n.distinct,
                disj_hit: &n.disj_hit,
                noms: &n.noms,
                guards: &n.guards,
                some_guards: &n.some_guards,
                merged_into: n.merged_into,
                nom_level: n.nom_level,
                is_nominal: n.is_nominal,
                pruned: n.pruned,
                sig: n.sig,
                label_bits: n.label_bits,
                atoms_sig: n.atoms_sig,
                links_sig: n.links_sig,
                bytes: n.bytes,
            });
        }
        Ok(Some(Self {
            deterministic: model.deterministic,
            checked: &model.checked,
            bytes: snapshot_bytes::<CompleteAbox>(st, &model._live)
                .saturating_add(vec_bytes(&model.checked)),
            nodes,
            nom_node: &st.nom_node,
            test_root: st.test_root,
            agenda: &st.agenda,
            o_queue: &st.o_queue,
            data_dirty: &st.data_dirty,
            dirty_det: &st.dirty_det,
            ors: &st.ors,
            dirty: &st.dirty,
            leasts: &st.leasts,
            leasts_head: st.leasts_head,
            count: &st.count,
            early_leasts: &st.early_leasts,
            early_leasts_head: st.early_leasts_head,
        }))
    }

    fn restore(&self, s: &Scratch<'_>) -> Result<CompleteAboxState, Error> {
        let live = Rc::new(Cell::new(0usize));
        let mut nodes = Vec::with_capacity(self.nodes.len());
        for (i, n) in self.nodes.iter().enumerate() {
            if i.is_multiple_of(32) {
                poll(s.limits)?;
            }
            live.set(live.get().saturating_add(n.bytes));
            nodes.push(Rc::new(Node {
                proxy: None,
                live: Rc::clone(&live),
                count_plans: Vec::new(),
                count_assumptions: Vec::new(),
                forbidden_anchor_edges: Vec::new(),
                parent: n.parent,
                up: n.up.to_vec(),
                links: n.links.to_vec(),
                self_roles: n.self_roles.to_vec(),
                label: n.label.to_vec(),
                children: n.children.to_vec(),
                distinct: n.distinct.to_vec(),
                disj_hit: n.disj_hit.to_vec(),
                noms: n.noms.to_vec(),
                guards: n.guards.to_vec(),
                some_guards: n.some_guards.to_vec(),
                merged_into: n.merged_into,
                nom_level: n.nom_level,
                is_nominal: n.is_nominal,
                pruned: n.pruned,
                sig: n.sig,
                label_bits: n.label_bits,
                atoms_sig: n.atoms_sig,
                links_sig: n.links_sig,
                bytes: n.bytes,
            }));
        }
        Ok(CompleteAboxState::Ready(Box::new(CompleteAbox {
            deterministic: self.deterministic,
            checked: self.checked.to_vec(),
            _live: live,
            st: State {
                nodes,
                nom_node: self.nom_node.to_vec(),
                test_root: self.test_root,
                agenda: self.agenda.to_vec(),
                o_queue: self.o_queue.to_vec(),
                data_dirty: self.data_dirty.to_vec(),
                dirty_det: self.dirty_det.to_vec(),
                ors: self.ors.to_vec(),
                dirty: self.dirty.to_vec(),
                leasts: self.leasts.to_vec(),
                leasts_head: self.leasts_head,
                count: self.count.clone(),
                early_leasts: self.early_leasts.to_vec(),
                early_leasts_head: self.early_leasts_head,
            },
        })))
    }
}

struct BaseAbox {
    st: State,
    /// Shared live-byte cell referenced by `Rc<Node>` inside `st.nodes`.
    _live: Rc<Cell<usize>>,
}

enum BaseAboxState {
    Unbuilt,
    Ready(Box<BaseAbox>),
    Unavailable,
}

struct CompleteAbox {
    st: State,
    /// True when the ABox completed with zero nondeterministic branches and no learned
    /// anchor cuts, making UNSAT results from this state exact too.
    deterministic: bool,
    /// The blocks under which the graph was checked as a model. Empty where a later check
    /// takes nothing over from it.
    checked: Vec<BlockState>,
    /// Shared live-byte cell referenced by `Rc<Node>` inside `st.nodes`.
    _live: Rc<Cell<usize>>,
}

enum CompleteAboxState {
    Unbuilt,
    Ready(Box<CompleteAbox>),
    Unavailable,
}

fn data_atom_key(a: DataAtom) -> (u8, usize, u64, Rid) {
    match a {
        DataAtom::AtLeast(d, n, r) => (0, d, n, r),
        DataAtom::AtMost(d, n, r) => (1, d, n, r),
    }
}

fn data_atom_prop(a: DataAtom) -> usize {
    match a {
        DataAtom::AtLeast(d, ..) | DataAtom::AtMost(d, ..) => d,
    }
}

fn data_atom_with_prop(a: DataAtom, d: usize) -> DataAtom {
    match a {
        DataAtom::AtLeast(_, n, r) => DataAtom::AtLeast(d, n, r),
        DataAtom::AtMost(_, n, r) => DataAtom::AtMost(d, n, r),
    }
}

fn inv(r: u32) -> u32 {
    r ^ 1
}

impl Kb {
    fn intern(&mut self, c: Con, s: &Scratch<'_>) -> Result<u32, Error> {
        if let Some(&at) = self.cons.lookup(&c) {
            return Ok(at);
        }
        let parts = match &c {
            Con::And(cs) | Con::Or(cs) => cs.len() * size_of::<u32>(),
            _ => 0,
        };
        // Reserve all backing storage before mutating any dictionary table so
        // a memory refusal leaves `cons`, `neg`, and `quals` aligned and
        // meters worker-local pool and hash-table growth before allocation.
        self.mem.reserve_one(&mut self.cons.local.cons, s)?;
        self.mem.reserve_map_one(&mut self.cons.local.index, s)?;
        self.mem.reserve_one(&mut self.neg, s)?;
        self.mem.reserve_one(&mut self.quals, s)?;
        if parts > 0 {
            self.mem.need(2 * parts, s)?;
        }
        let at = self.cons.len() as u32;
        self.cons.local.cons.push(c.clone());
        self.cons.local.index.insert(c, at);
        self.neg.push(u32::MAX);
        self.quals.push(false);
        Ok(at)
    }

    fn and(&mut self, cs: Vec<u32>, s: &Scratch<'_>) -> Result<u32, Error> {
        let mut flat = Vec::with_capacity(cs.len());
        for c in cs {
            match &self.cons[c as usize] {
                Con::Top => {}
                Con::Bot => return Ok(BOT),
                Con::And(inner) => flat.extend_from_slice(inner),
                _ => flat.push(c),
            }
        }
        flat.sort_unstable();
        flat.dedup();
        match flat.len() {
            0 => Ok(TOP),
            1 => Ok(flat[0]),
            _ => self.intern(Con::And(flat.into()), s),
        }
    }

    fn or(&mut self, cs: Vec<u32>, s: &Scratch<'_>) -> Result<u32, Error> {
        let mut flat = Vec::with_capacity(cs.len());
        for c in cs {
            match &self.cons[c as usize] {
                Con::Bot => {}
                Con::Top => return Ok(TOP),
                Con::Or(inner) => flat.extend_from_slice(inner),
                _ => flat.push(c),
            }
        }
        flat.sort_unstable();
        flat.dedup();
        match flat.len() {
            0 => Ok(BOT),
            1 => Ok(flat[0]),
            _ => self.intern(Con::Or(flat.into()), s),
        }
    }

    fn all(&mut self, r: u32, c: u32, s: &Scratch<'_>) -> Result<u32, Error> {
        if c == TOP {
            return Ok(TOP);
        }
        self.intern(Con::All(r, c), s)
    }

    fn all_nfa(&mut self, q: u32, c: u32, s: &Scratch<'_>) -> Result<u32, Error> {
        if c == TOP {
            return Ok(TOP);
        }
        self.intern(Con::AllNfa(q, c), s)
    }

    fn if_atom(&mut self, a: u32, c: u32, s: &Scratch<'_>) -> Result<u32, Error> {
        if c == TOP {
            return Ok(TOP);
        }
        if c == BOT {
            return self.intern(Con::Not(a), s);
        }
        self.intern(Con::IfAtom(a, c), s)
    }

    fn if_some(&mut self, r: u32, b: u32, c: u32, s: &Scratch<'_>) -> Result<u32, Error> {
        if c == TOP {
            return Ok(TOP);
        }
        if c == BOT {
            let not_b = self.not(b, s)?;
            return self.all(r, not_b, s);
        }
        self.intern(Con::IfSome(r, b, c), s)
    }

    fn data_con(&mut self, atom: DataAtom, s: &Scratch<'_>) -> Result<u32, Error> {
        match atom {
            DataAtom::AtLeast(_, 0, _) => return Ok(TOP),
            DataAtom::AtLeast(_, _, r) if r == Ranges::EMPTY => return Ok(BOT),
            DataAtom::AtMost(_, _, r) if r == Ranges::EMPTY => return Ok(TOP),
            _ => {}
        }
        let key = data_atom_key(atom);
        let id = if let Some(&id) = self.data_atom_of.get(&key) {
            id
        } else {
            self.mem.need(
                2 * size_of::<DataAtom>() + 2 * size_of::<((u8, usize, u64, Rid), u32)>(),
                s,
            )?;
            let id = self.data_atoms.len() as u32;
            self.data_atoms.push(atom);
            self.data_atom_of.insert(key, id);
            id
        };
        self.intern(Con::Data(id), s)
    }

    fn data_range(&mut self, r: &DataRange, s: &Scratch<'_>) -> Result<Option<Rid>, Error> {
        let added = Cell::new(0usize);
        let stop = || poll(s.limits).is_err();
        let admit = |bytes: usize| {
            if s.meter.grow(bytes) {
                added.set(added.get().saturating_add(bytes));
                true
            } else {
                false
            }
        };
        let res = self.ranges.of_defined_bounded(
            r,
            &mut Arc::get_mut(&mut self.core).unwrap().data_defs,
            &stop,
            &admit,
        );
        self.mem.reserved = self.mem.reserved.saturating_add(added.get());
        self.mem.used = self.mem.used.saturating_add(added.get());
        match res {
            Ok(rid) => Ok(Some(rid)),
            Err(Fail::Unsupported(_)) => Ok(None),
            Err(Fail::Memory) => {
                super::admit(false, s.limits)?;
                Ok(None)
            }
            Err(Fail::Stopped) => {
                poll(s.limits)?;
                Ok(None)
            }
        }
    }

    fn data_literal(&mut self, lit: &Literal, s: &Scratch<'_>) -> Result<Option<Rid>, Error> {
        let added = Cell::new(0usize);
        let admit = |bytes: usize| {
            if s.meter.grow(bytes) {
                added.set(added.get().saturating_add(bytes));
                true
            } else {
                false
            }
        };
        let res = self.ranges.literal_bounded(lit, &admit);
        self.mem.reserved = self.mem.reserved.saturating_add(added.get());
        self.mem.used = self.mem.used.saturating_add(added.get());
        match res {
            Ok(rid) => Ok(Some(rid)),
            Err(Fail::Unsupported(_)) => Ok(None),
            Err(Fail::Memory) => {
                super::admit(false, s.limits)?;
                Ok(None)
            }
            Err(Fail::Stopped) => {
                poll(s.limits)?;
                Ok(None)
            }
        }
    }

    fn data_not(&mut self, rid: Rid, s: &Scratch<'_>) -> Result<Option<Rid>, Error> {
        let added = Cell::new(0usize);
        let admit = |bytes: usize| {
            if s.meter.grow(bytes) {
                added.set(added.get().saturating_add(bytes));
                true
            } else {
                false
            }
        };
        let res = self.ranges.not_bounded(rid, &admit);
        self.mem.reserved = self.mem.reserved.saturating_add(added.get());
        self.mem.used = self.mem.used.saturating_add(added.get());
        match res {
            Ok(rid) => Ok(Some(rid)),
            Err(Fail::Unsupported(_)) => Ok(None),
            Err(Fail::Memory) => {
                super::admit(false, s.limits)?;
                Ok(None)
            }
            Err(Fail::Stopped) => {
                poll(s.limits)?;
                Ok(None)
            }
        }
    }

    fn least(&mut self, n: u64, r: u32, c: u32, s: &Scratch<'_>) -> Result<u32, Error> {
        if n == 0 {
            return Ok(TOP);
        }
        if c == BOT {
            return Ok(BOT);
        }
        self.intern(Con::Least(n, r, c), s)
    }

    fn most(&mut self, n: u64, r: u32, c: u32, s: &Scratch<'_>) -> Result<u32, Error> {
        if c == BOT {
            return Ok(TOP);
        }
        if n == 0 {
            let not = self.not(c, s)?;
            return self.all(r, not, s);
        }
        let at = self.intern(Con::Most(n, r, c), s)?;
        let not = self.not(c, s)?;
        self.quals[c as usize] = true;
        self.quals[not as usize] = true;
        Ok(at)
    }

    /// The part of the conjunction `c` at `at`, and nothing for another concept.
    fn conjunct(&self, c: u32, at: usize) -> Option<u32> {
        match &self.cons[c as usize] {
            Con::And(cs) => cs.get(at).copied(),
            _ => None,
        }
    }

    /// The negation of a concept in negation normal form, or `None` when the concept
    /// is or contains an internal guard or NFA state that stays outside complement checks.
    fn try_not(&mut self, c: u32, s: &Scratch<'_>) -> Result<Option<u32>, Error> {
        let known = self.neg[c as usize];
        if known == NO_NEG {
            return Ok(None);
        }
        if known != u32::MAX {
            return Ok(Some(known));
        }
        let not = match self.cons[c as usize].clone() {
            Con::Top => BOT,
            Con::Bot => TOP,
            Con::Atom(a) => self.intern(Con::Not(a), s)?,
            Con::Not(a) => self.intern(Con::Atom(a), s)?,
            Con::Nom(i) => self.intern(Con::NotNom(i), s)?,
            Con::NotNom(i) => self.intern(Con::Nom(i), s)?,
            Con::And(cs) => {
                let mut parts = Vec::with_capacity(cs.len());
                for &d in cs.iter() {
                    let Some(nd) = self.try_not(d, s)? else {
                        self.neg[c as usize] = NO_NEG;
                        return Ok(None);
                    };
                    parts.push(nd);
                }
                self.or(parts, s)?
            }
            Con::Or(cs) => {
                let mut parts = Vec::with_capacity(cs.len());
                for &d in cs.iter() {
                    let Some(nd) = self.try_not(d, s)? else {
                        self.neg[c as usize] = NO_NEG;
                        return Ok(None);
                    };
                    parts.push(nd);
                }
                self.and(parts, s)?
            }
            Con::All(r, d) => {
                let Some(not) = self.try_not(d, s)? else {
                    self.neg[c as usize] = NO_NEG;
                    return Ok(None);
                };
                self.least(1, r, not, s)?
            }
            Con::AllNfa(..) | Con::IfAtom(..) | Con::IfSome(..) => {
                self.neg[c as usize] = NO_NEG;
                return Ok(None);
            }
            Con::Least(1, r, d) => {
                let Some(not) = self.try_not(d, s)? else {
                    self.neg[c as usize] = NO_NEG;
                    return Ok(None);
                };
                self.all(r, not, s)?
            }
            Con::Least(n, r, d) => {
                if self.try_not(d, s)?.is_none() {
                    self.neg[c as usize] = NO_NEG;
                    return Ok(None);
                }
                self.most(n - 1, r, d, s)?
            }
            Con::Most(n, r, d) => {
                if self.try_not(d, s)?.is_none() {
                    self.neg[c as usize] = NO_NEG;
                    return Ok(None);
                }
                let Some(next) = n.checked_add(1) else {
                    self.neg[c as usize] = NO_NEG;
                    return Ok(None);
                };
                self.least(next, r, d, s)?
            }
            Con::SelfRole(r) => self.intern(Con::NotSelfRole(r), s)?,
            Con::NotSelfRole(r) => self.intern(Con::SelfRole(r), s)?,
            Con::Data(a) => {
                let atom = self.data_atoms[a as usize];
                match atom.negate() {
                    Some(neg) => self.data_con(neg, s)?,
                    None => BOT,
                }
            }
        };
        self.neg[c as usize] = not;
        if self.neg[not as usize] == u32::MAX {
            self.neg[not as usize] = c;
        }
        Ok(Some(not))
    }

    /// The negation of a non-guard concept in negation normal form.
    fn not(&mut self, c: u32, s: &Scratch<'_>) -> Result<u32, Error> {
        Ok(self
            .try_not(c, s)?
            .expect("not() called on internal guard or NFA concept"))
    }

    fn role(&self, p: &ObjectPropertyExpression) -> Option<u32> {
        let at = *self.properties.get(p.named())?;
        Some(match p {
            ObjectPropertyExpression::Property(_) => 2 * at,
            ObjectPropertyExpression::InverseOf(_) => 2 * at + 1,
        })
    }

    /// Whether a role is simple: no transitive property or property chain is at or below it.
    fn simple(&self, r: u32) -> bool {
        !self.non_simple[r as usize]
    }

    /// The concept of a class expression, or `None` for one outside the fragment and
    /// past the bound on nodes.
    fn concept(&mut self, e: &C, left: &mut usize, s: &Scratch<'_>) -> Result<Option<u32>, Error> {
        let Some(rest) = left.checked_sub(1) else {
            return Ok(None);
        };
        *left = rest;
        let filler = |kb: &mut Self, f: &Option<Box<C>>, left: &mut usize| match f {
            Some(f) => kb.concept(f, left, s),
            None => Ok(Some(TOP)),
        };
        Ok(Some(match e {
            C::Class(k) if k.as_str() == crate::vocab::OWL_THING => TOP,
            C::Class(k) if k.as_str() == crate::vocab::OWL_NOTHING => BOT,
            C::Class(k) => {
                let Some(&a) = self.atom_of.get(k) else {
                    return Ok(None);
                };
                self.intern(Con::Atom(a), s)?
            }
            C::ObjectIntersectionOf(cs) => {
                let mut parts = Vec::with_capacity(cs.len());
                for c in cs {
                    let Some(c) = self.concept(c, left, s)? else {
                        return Ok(None);
                    };
                    parts.push(c);
                }
                self.and(parts, s)?
            }
            C::ObjectUnionOf(cs) => {
                let mut parts = Vec::with_capacity(cs.len());
                for c in cs {
                    let Some(c) = self.concept(c, left, s)? else {
                        return Ok(None);
                    };
                    parts.push(c);
                }
                self.or(parts, s)?
            }
            C::ObjectComplementOf(c) => {
                let Some(c) = self.concept(c, left, s)? else {
                    return Ok(None);
                };
                self.not(c, s)?
            }
            C::ObjectOneOf(ns) => {
                self.has_nominals = true;
                let mut parts = Vec::with_capacity(ns.len());
                for ind in ns {
                    if matches!(ind, Individual::Anonymous(_)) {
                        return Ok(None);
                    }
                    let Some(&i) = self.ind_of.get(ind) else {
                        return Ok(None);
                    };
                    parts.push(self.intern(Con::Nom(i), s)?);
                }
                self.or(parts, s)?
            }
            C::ObjectHasValue(p, ind) => {
                self.has_nominals = true;
                if matches!(ind, Individual::Anonymous(_)) {
                    return Ok(None);
                }
                let (Some(r), Some(&i)) = (self.role(p), self.ind_of.get(ind)) else {
                    return Ok(None);
                };
                let nom = self.intern(Con::Nom(i), s)?;
                self.least(1, r, nom, s)?
            }
            C::ObjectSomeValuesFrom(p, f) => {
                let (Some(r), Some(f)) = (self.role(p), self.concept(f, left, s)?) else {
                    return Ok(None);
                };
                self.least(1, r, f, s)?
            }
            C::ObjectAllValuesFrom(p, f) => {
                let (Some(r), Some(f)) = (self.role(p), self.concept(f, left, s)?) else {
                    return Ok(None);
                };
                self.all(r, f, s)?
            }
            C::ObjectMinCardinality(n, p, f) => {
                let (Some(r), Some(f)) = (self.role(p), filler(self, f, left)?) else {
                    return Ok(None);
                };
                if (!self.counted.is_counted_role(r) && *n > LEAST) || (*n >= 2 && !self.simple(r))
                {
                    return Ok(None);
                }
                self.least(u64::from(*n), r, f, s)?
            }
            C::ObjectMaxCardinality(n, p, f) => {
                let (Some(r), Some(f)) = (self.role(p), filler(self, f, left)?) else {
                    return Ok(None);
                };
                if (!self.counted.is_counted_role(r) && *n >= LEAST) || (*n >= 1 && !self.simple(r))
                {
                    return Ok(None);
                }
                self.most(u64::from(*n), r, f, s)?
            }
            C::ObjectExactCardinality(n, p, f) => {
                let (Some(r), Some(f)) = (self.role(p), filler(self, f, left)?) else {
                    return Ok(None);
                };
                if (!self.counted.is_counted_role(r) && *n >= LEAST) || (*n >= 1 && !self.simple(r))
                {
                    return Ok(None);
                }
                let least = self.least(u64::from(*n), r, f, s)?;
                let most = self.most(u64::from(*n), r, f, s)?;
                self.and(vec![least, most], s)?
            }
            C::ObjectHasSelf(p) => {
                let Some(r) = self.role(p) else {
                    return Ok(None);
                };
                if !self.simple(r) {
                    return Ok(None);
                }
                self.intern(Con::SelfRole(r), s)?
            }
            C::DataSomeValuesFrom(ps, r) => {
                if ps.len() != 1 {
                    return Ok(None);
                }
                let Some(&d) = self.data_properties.get(&ps[0]) else {
                    return Ok(None);
                };
                let Some(rid) = self.data_range(r, s)? else {
                    return Ok(None);
                };
                self.data_con(DataAtom::AtLeast(d, 1, rid), s)?
            }
            C::DataAllValuesFrom(ps, r) => {
                if ps.len() != 1 {
                    return Ok(None);
                }
                let Some(&d) = self.data_properties.get(&ps[0]) else {
                    return Ok(None);
                };
                let Some(rid) = self.data_range(r, s)? else {
                    return Ok(None);
                };
                let Some(not_rid) = self.data_not(rid, s)? else {
                    return Ok(None);
                };
                self.data_con(DataAtom::AtMost(d, 0, not_rid), s)?
            }
            C::DataHasValue(p, lit) => {
                let Some(&d) = self.data_properties.get(p) else {
                    return Ok(None);
                };
                let Some(rid) = self.data_literal(lit, s)? else {
                    return Ok(None);
                };
                self.data_con(DataAtom::AtLeast(d, 1, rid), s)?
            }
            C::DataMinCardinality(n, p, r) => {
                let Some(&d) = self.data_properties.get(p) else {
                    return Ok(None);
                };
                let rid = match r {
                    Some(r) => match self.data_range(r, s)? {
                        Some(rid) => rid,
                        None => return Ok(None),
                    },
                    None => Ranges::FULL,
                };
                self.data_con(DataAtom::AtLeast(d, *n as u64, rid), s)?
            }
            C::DataMaxCardinality(n, p, r) => {
                let Some(&d) = self.data_properties.get(p) else {
                    return Ok(None);
                };
                let rid = match r {
                    Some(r) => match self.data_range(r, s)? {
                        Some(rid) => rid,
                        None => return Ok(None),
                    },
                    None => Ranges::FULL,
                };
                self.data_con(DataAtom::AtMost(d, *n as u64, rid), s)?
            }
            C::DataExactCardinality(n, p, r) => {
                let Some(&d) = self.data_properties.get(p) else {
                    return Ok(None);
                };
                let rid = match r {
                    Some(r) => match self.data_range(r, s)? {
                        Some(rid) => rid,
                        None => return Ok(None),
                    },
                    None => Ranges::FULL,
                };
                let least = self.data_con(DataAtom::AtLeast(d, *n as u64, rid), s)?;
                let most = self.data_con(DataAtom::AtMost(d, *n as u64, rid), s)?;
                self.and(vec![least, most], s)?
            }
        }))
    }

    /// Reads the disjunction of `parts`, which holds at every element, in the cheapest
    /// way that is equivalent to it. `budget` bounds the disjunctions of one axiom.
    fn clause(
        &mut self,
        parts: Vec<u32>,
        budget: &mut usize,
        s: &Scratch<'_>,
    ) -> Result<Option<()>, Error> {
        let Some(rest) = budget.checked_sub(1) else {
            return Ok(None);
        };
        *budget = rest;
        let whole = self.or(parts, s)?;
        let parts: Vec<u32> = match &self.cons[whole as usize] {
            Con::Top => return Ok(Some(())),
            Con::Or(cs) => cs.to_vec(),
            _ => vec![whole],
        };
        // a negated nominal `¬{i} ⊔ rest` holds at every element iff `rest` holds at `i`
        if let Some(at) = parts
            .iter()
            .position(|&c| matches!(self.cons[c as usize], Con::NotNom(_)))
        {
            let Con::NotNom(i) = self.cons[parts[at] as usize] else {
                return Ok(None);
            };
            let mut others = parts;
            others.remove(at);
            let rest = self.fold_guards(others, s)?;
            self.mem.need(3 * size_of::<u32>(), s)?;
            self.ind_assertions[i as usize].push(rest);
            return Ok(Some(()));
        }
        let has_not_atom = parts
            .iter()
            .any(|&c| matches!(self.cons[c as usize], Con::Not(_)));
        // `∀R.(X ⊓ Y) ⊔ rest` distributes over the conjunction when a conjunct unfolds
        // so `A ⊓ ∃R.(B ⊔ D) ⊑ C` absorbs cleanly into deterministic guards without branching.
        if let Some(at) = parts.iter().position(|&c| match self.cons[c as usize] {
            Con::All(_, f) if !has_not_atom || parts.len() >= 3 => match &self.cons[f as usize] {
                Con::And(cs) => {
                    cs.len() <= 16
                        && *budget > cs.len().saturating_mul(3).saturating_add(4)
                        && cs.iter().any(|&d| d == BOT || self.unfolds(d))
                }
                _ => false,
            },
            _ => false,
        }) {
            let Con::All(r, f) = self.cons[parts[at] as usize] else {
                return Ok(None);
            };
            let Con::And(conjuncts) = self.cons[f as usize].clone() else {
                return Ok(None);
            };
            let mut others = parts;
            others.remove(at);
            for &d in conjuncts.iter() {
                let all_d = self.all(r, d, s)?;
                let mut with = others.clone();
                with.push(all_d);
                if self.clause(with, budget, s)?.is_none() {
                    return Ok(None);
                }
            }
            return Ok(Some(()));
        }
        // Split small unfolding conjunctions before `Not(a)` absorption so
        // `A ⊓ (∃R.B ⊔ ∃S.D) ⊑ C` produces deterministic guards rather than branching `Or`s.
        if has_not_atom
            && let Some(at) = parts.iter().position(|&c| match &self.cons[c as usize] {
                Con::And(cs) => {
                    cs.len() <= 8
                        && *budget > cs.len().saturating_mul(3).saturating_add(4)
                        && cs.iter().all(|&d| self.unfolds(d))
                }
                _ => false,
            })
        {
            let Con::And(conjuncts) = self.cons[parts[at] as usize].clone() else {
                return Ok(None);
            };
            let mut others = parts;
            others.remove(at);
            for &c in conjuncts.iter() {
                let mut with = others.clone();
                with.push(c);
                if self.clause(with, budget, s)?.is_none() {
                    return Ok(None);
                }
            }
            return Ok(Some(()));
        }
        // a negated class unfolds the rest from the class; additional negated classes and
        // simple-role `∀R.¬B` disjuncts fold into deterministic `IfAtom` / `IfSome` guards
        // instead of branching `Or`s.
        // Prefer a rare trigger. The remaining literals still go through
        // the same guard compiler, including all role and counted checks.
        if let Some((_, at)) = parts
            .iter()
            .enumerate()
            .filter_map(|(at, &c)| {
                let Con::Not(a) = self.cons[c as usize] else {
                    return None;
                };
                Some((self.occurrences.get(a as usize).copied().unwrap_or(0), at))
            })
            .min()
        {
            let Con::Not(a) = self.cons[parts[at] as usize] else {
                return Ok(None);
            };
            let mut others = parts;
            others.remove(at);
            let rest = self.fold_guards(others, s)?;
            self.mem.need(3 * size_of::<u32>(), s)?;
            self.unfold[a as usize].push(rest);
            return Ok(Some(()));
        }
        // a conjunction among the disjuncts gives a disjunction for each conjunct
        if let Some(at) = parts
            .iter()
            .position(|&c| matches!(self.cons[c as usize], Con::And(_)))
        {
            let Con::And(conjuncts) = self.cons[parts[at] as usize].clone() else {
                return Ok(None);
            };
            // only where a conjunct lets the disjunction unfold from a class or nominal
            let helps = conjuncts.iter().any(|&c| self.unfolds(c));
            if helps {
                let mut others = parts.clone();
                others.remove(at);
                for &c in conjuncts.iter() {
                    let mut with = others.clone();
                    with.push(c);
                    if self.clause(with, budget, s)?.is_none() {
                        return Ok(None);
                    }
                }
                return Ok(Some(()));
            }
        }
        // `∀R.¬X ⊔ rest` is `X ⊑ ∀R⁻.rest` when no negated class is present, and
        // `∀R.⊥ ⊔ rest` gives `rest` to every element with a successor over `R`.
        // In counted-proxy mode, lower `∃R.⊤ ⊑ rest` and `∃R.Atom/Nom ⊑ rest` into
        // forward `SourceObserver`s instead of generating inverse universals, and retain
        // complex fillers as `∀R.¬F ⊔ rest`.
        if let Some(at) = parts.iter().position(|&c| match self.cons[c as usize] {
            Con::All(_, f) => f == BOT || self.unfolds(f),
            _ => false,
        }) {
            let Con::All(r, f) = self.cons[parts[at] as usize] else {
                return Ok(None);
            };
            let mut others = parts;
            others.remove(at);
            if self.counted.is_counted_role(r) {
                if f == BOT {
                    let rest = self.or(others, s)?;
                    self.mem
                        .need(2 * size_of::<SourceObserver>() + 3 * size_of::<u32>(), s)?;
                    self.counted.observers.push(SourceObserver {
                        role: r,
                        target: TOP,
                        effect: rest,
                    });
                    self.range[inv(r) as usize].push(rest);
                    return Ok(Some(()));
                }
                match self.cons[f as usize] {
                    Con::Not(b) => {
                        let target = self.intern(Con::Atom(b), s)?;
                        let rest = self.fold_guards(others, s)?;
                        self.mem.need(2 * size_of::<SourceObserver>(), s)?;
                        self.counted.observers.push(SourceObserver {
                            role: r,
                            target,
                            effect: rest,
                        });
                        return Ok(Some(()));
                    }
                    Con::NotNom(i) => {
                        let target = self.intern(Con::Nom(i), s)?;
                        let rest = self.fold_guards(others, s)?;
                        self.mem.need(2 * size_of::<SourceObserver>(), s)?;
                        self.counted.observers.push(SourceObserver {
                            role: r,
                            target,
                            effect: rest,
                        });
                        return Ok(Some(()));
                    }
                    _ => {
                        // Complex filler `F`: preserve as forward disjunction `∀R.¬F ⊔ rest`.
                        self.mem.need(3 * size_of::<u32>(), s)?;
                        self.global.push(whole);
                        return Ok(Some(()));
                    }
                }
            }
            if f == BOT {
                let rest = self.or(others, s)?;
                if self.reflexive[r as usize] {
                    return self.clause(vec![rest], budget, s);
                }
                if self.has_chain[r as usize] {
                    let back = self.all(inv(r), rest, s)?;
                    self.mem.need(3 * size_of::<u32>(), s)?;
                    self.global.push(back);
                    return Ok(Some(()));
                }
                self.mem.need(3 * size_of::<u32>(), s)?;
                self.range[inv(r) as usize].push(rest);
                return Ok(Some(()));
            }
            let rest = self.fold_guards(others, s)?;
            let back = self.all(inv(r), rest, s)?;
            return self.clause(vec![f, back], budget, s);
        }
        self.mem.need(3 * size_of::<u32>(), s)?;
        self.global.push(whole);
        Ok(Some(()))
    }

    /// Encodes `¬c ⊑ aux` deterministically via cached auxiliary atoms (`B ⊑ ∀r⁻.aux` for
    /// `∃r.B`, and `A_1 ⊓ … ⊓ A_k ⊑ aux` for conjunctions) so non-simple or nested negative
    /// existential disjuncts `∀r.f ⊔ rest` fold into `IfAtom(aux, rest)` without branching.
    fn absorb_neg_exist(
        &mut self,
        c: u32,
        depth: usize,
        s: &Scratch<'_>,
    ) -> Result<Option<u32>, Error> {
        const MAX_ABSORB_AUX: usize = 65_536;
        match self.cons[c as usize].clone() {
            Con::Not(a) => Ok(Some(a)),
            Con::All(r, f) if depth > 0 => {
                if self.exist_aux.len() + self.conj_aux.len() >= MAX_ABSORB_AUX {
                    return Ok(None);
                }
                let Some(b) = self.absorb_neg_exist(f, depth - 1, s)? else {
                    return Ok(None);
                };
                if let Some(&aux) = self.exist_aux.get(&(r, b)) {
                    return Ok(Some(aux));
                }
                let aux = self.fresh_aux_atom(s)?;
                self.mem.need(3 * size_of::<u32>() + 32, s)?;
                self.exist_aux.insert((r, b), aux);
                let aux_con = self.intern(Con::Atom(aux), s)?;
                let back = self.all(inv(r), aux_con, s)?;
                self.unfold[b as usize].push(back);
                Ok(Some(aux))
            }
            Con::Or(ds) if depth > 0 && (2..=8).contains(&ds.len()) => {
                if self.exist_aux.len() + self.conj_aux.len() >= MAX_ABSORB_AUX {
                    return Ok(None);
                }
                let mut atoms = Vec::with_capacity(ds.len());
                for &d in ds.iter() {
                    let Some(a) = self.absorb_neg_exist(d, depth - 1, s)? else {
                        return Ok(None);
                    };
                    atoms.push(a);
                }
                atoms.sort_unstable();
                atoms.dedup();
                if atoms.len() == 1 {
                    return Ok(Some(atoms[0]));
                }
                let key: Box<[u32]> = atoms.into_boxed_slice();
                if let Some(&aux) = self.conj_aux.get(&key) {
                    return Ok(Some(aux));
                }
                let aux = self.fresh_aux_atom(s)?;
                self.mem.need(key.len() * size_of::<u32>() + 48, s)?;
                let mut cur = self.intern(Con::Atom(aux), s)?;
                let trig = *key.last().unwrap();
                for &a in key[..key.len() - 1].iter().rev() {
                    cur = self.if_atom(a, cur, s)?;
                }
                self.unfold[trig as usize].push(cur);
                self.conj_aux.insert(key, aux);
                Ok(Some(aux))
            }
            _ => Ok(None),
        }
    }

    /// Folds `Con::Not(a)` and negative existential `Con::All(r, f)` disjuncts in `parts`
    /// into nested deterministic `IfAtom` / `IfSome` guards (leaving a single disjunct as
    /// itself so `¬A` and `∀R.¬B` retain eager refutation).
    fn fold_guards(&mut self, parts: Vec<u32>, s: &Scratch<'_>) -> Result<u32, Error> {
        if parts.len() <= 1 {
            return self.or(parts, s);
        }
        let mut negs = Vec::new();
        let mut somes = Vec::new();
        let mut rest = Vec::new();
        for c in parts {
            match self.cons[c as usize] {
                Con::Not(a) => negs.push(a),
                Con::All(r, f) if self.simple(r) => match self.cons[f as usize] {
                    Con::Not(b) => {
                        let target = self.intern(Con::Atom(b), s)?;
                        somes.push((r, target));
                    }
                    Con::NotNom(i) => {
                        let target = self.intern(Con::Nom(i), s)?;
                        somes.push((r, target));
                    }
                    Con::Bot => {
                        somes.push((r, TOP));
                    }
                    _ => {
                        if let Some(a) = self.absorb_neg_exist(c, 4, s)? {
                            negs.push(a);
                        } else {
                            rest.push(c);
                        }
                    }
                },
                Con::All(..) => {
                    if let Some(a) = self.absorb_neg_exist(c, 4, s)? {
                        negs.push(a);
                    } else {
                        rest.push(c);
                    }
                }
                _ => rest.push(c),
            }
        }
        let mut cur = self.or(rest, s)?;
        for (r, target) in somes.into_iter().rev() {
            cur = self.if_some(r, target, cur, s)?;
        }
        for a in negs.into_iter().rev() {
            cur = self.if_atom(a, cur, s)?;
        }
        Ok(cur)
    }

    /// Whether a disjunction with `c` among its disjuncts unfolds from a named class or
    /// nominal (recursively through universal restrictions and disjunctions, up to depth 8).
    fn unfolds(&self, c: u32) -> bool {
        self.unfolds_depth(c, 8)
    }

    fn unfolds_depth(&self, c: u32, depth: usize) -> bool {
        if depth == 0 {
            return false;
        }
        match &self.cons[c as usize] {
            Con::Not(_) | Con::NotNom(_) => true,
            Con::All(_, f) => *f == BOT || self.unfolds_depth(*f, depth - 1),
            Con::Or(cs) => cs.iter().any(|&d| self.unfolds_depth(d, depth - 1)),
            _ => false,
        }
    }

    fn register_ind(&mut self, ind: &Individual, s: &Scratch<'_>) -> Result<u32, Error> {
        if let Some(&id) = self.ind_of.get(ind) {
            return Ok(id);
        }
        self.mem.need(
            4 * size_of::<Individual>() + 8 * size_of::<Vec<u32>>() + 64,
            s,
        )?;
        let id = self.individuals.len() as u32;
        self.individuals.push(ind.clone());
        self.ind_of.insert(ind.clone(), id);
        if let Individual::Named(n) = ind {
            self.named_inds.push((n.clone(), id));
        }
        Ok(id)
    }

    fn fresh_aux_atom(&mut self, s: &Scratch<'_>) -> Result<u32, Error> {
        self.mem.need(4 * size_of::<Vec<u32>>() + 16, s)?;
        let id = self.total_atoms;
        self.total_atoms += 1;
        self.unfold.push(Vec::new());
        self.atom_disj_groups.push(Vec::new());
        Ok(id)
    }

    fn is_generating(&self, c: u32) -> bool {
        match &self.cons[c as usize] {
            Con::Least(..) => true,
            Con::And(cs) => cs
                .iter()
                .any(|&d| matches!(self.cons[d as usize], Con::Least(..))),
            _ => false,
        }
    }

    fn compute_generates(&mut self, s: &Scratch<'_>) -> Result<(), Error> {
        let n = self.total_atoms as usize;
        self.mem.need(n, s)?;
        self.atom_generates = vec![false; n];
        for a in 0..self.unfold.len() {
            self.atom_generates[a] = self.unfold[a].iter().any(|&u| self.is_generating(u));
        }
        Ok(())
    }

    /// Heuristic cost of choosing disjunct `c` first: prefer non-generating constraints
    /// (`Not`, `Most`, `All`, non-generating `Atom`, `Nom`) before `Least` / generating atoms.
    fn disjunct_cost(&self, c: u32) -> u8 {
        match &self.cons[c as usize] {
            Con::Bot
            | Con::Top
            | Con::Not(_)
            | Con::NotNom(_)
            | Con::NotSelfRole(_)
            | Con::Most(..)
            | Con::All(..)
            | Con::AllNfa(..)
            | Con::IfAtom(..)
            | Con::IfSome(..) => 0,
            Con::Data(a) => match self.data_atoms[*a as usize] {
                DataAtom::AtMost(..) => 0,
                DataAtom::AtLeast(..) => 3,
            },
            Con::Atom(a) => {
                if self
                    .atom_generates
                    .get(*a as usize)
                    .copied()
                    .unwrap_or(false)
                {
                    5
                } else {
                    1
                }
            }
            Con::Nom(_) => 2,
            Con::SelfRole(_) | Con::Or(_) => 3,
            Con::And(cs) => cs
                .iter()
                .map(|&d| match &self.cons[d as usize] {
                    Con::Least(1, ..) => 6,
                    Con::Least(..) => 7,
                    Con::Atom(a)
                        if self
                            .atom_generates
                            .get(*a as usize)
                            .copied()
                            .unwrap_or(false) =>
                    {
                        5
                    }
                    _ => 3,
                })
                .max()
                .unwrap_or(3),
            Con::Least(1, ..) => 6,
            Con::Least(..) => 7,
        }
    }

    fn include(&mut self, l: &C, r: &C, s: &Scratch<'_>) -> Result<Option<()>, Error> {
        let mut left = EXPR_NODES;
        let (Some(l), Some(r)) = (
            self.concept(l, &mut left, s)?,
            self.concept(r, &mut left, s)?,
        ) else {
            return Ok(None);
        };
        if !s.spend(1 + EXPR_NODES - left)? {
            return Ok(None);
        }
        let not = self.not(l, s)?;
        let mut budget = READINGS;
        self.clause(vec![not, r], &mut budget, s)
    }

    /// After domain absorption has its closure, move the property constraints
    /// into local numbering once. No label has to scan unrelated properties.
    fn index_data_components(&mut self, s: &Scratch<'_>) -> Result<(), ScanStop> {
        let n = self.data_props.len();
        self.mem.need(
            n.saturating_mul(2 * size_of::<usize>() + size_of::<DataProblem>()),
            s,
        )?;
        let core = Arc::get_mut(&mut self.core).unwrap();
        core.data_part = components(&core.data_props, &core.data_disjoint, || s.scan_step())?;
        core.data_local = Vec::with_capacity(n);
        self.data_problems = Vec::with_capacity(n);
        for _ in 0..n {
            s.scan_step()?;
            self.data_problems.push(DataProblem::default());
        }
        for (d, prop) in std::mem::take(&mut core.data_props).into_iter().enumerate() {
            s.scan_step()?;
            let problem = &mut self.data_problems[core.data_part[d]];
            let local = problem.props.len();
            core.data_local.push(local);
            self.mem.push(&mut problem.props, prop, s)?;
            if core.data_functional[d] {
                self.mem.push(
                    &mut problem.atoms,
                    DataAtom::AtMost(local, 1, Ranges::FULL),
                    s,
                )?;
            }
        }
        for problem in &mut self.data_problems {
            s.scan_step()?;
            for prop in &mut problem.props {
                s.scan_step()?;
                for d in &mut prop.supers {
                    s.scan_step()?;
                    *d = core.data_local[*d];
                }
            }
        }
        for (a, b) in std::mem::take(&mut core.data_disjoint) {
            s.scan_step()?;
            let problem = &mut self.data_problems[core.data_part[a]];
            self.mem.push(
                &mut problem.disjoint,
                (core.data_local[a], core.data_local[b]),
                s,
            )?;
        }
        Ok(())
    }

    /// Reads a module, or `None` when an axiom is outside the fragment and past the
    /// call's bounds.
    fn read(module: &[&K], s: &Scratch<'_>) -> Result<Option<Self>, Error> {
        Self::read_with_mode(module, CountedMode::Auto, s)
    }

    /// Reads a module under an explicit counted-proxy mode policy.
    fn read_with_mode(
        module: &[&K],
        mode: CountedMode,
        s: &Scratch<'_>,
    ) -> Result<Option<Self>, Error> {
        let mut mem = Reserve {
            used: 0,
            reserved: 0,
        };
        mem.need(
            size_of::<KbCore>()
                + 2 * size_of::<usize>()
                + Ranges::default_bytes()
                + 16 * size_of::<Con>(),
            s,
        )?;
        let mut kb = Kb {
            core: Arc::new(KbCore {
                atoms: Vec::new(),
                atom_of: HashMap::new(),
                occurrences: Vec::new(),
                shared_neg: None,
                total_atoms: 0,
                atom_disj_groups: Vec::new(),
                next_disj_group: 0,
                atom_generates: Vec::new(),
                individuals: Vec::new(),
                ind_of: HashMap::new(),
                named_inds: Vec::new(),
                ind_assertions: Vec::new(),
                obj_assertions: Vec::new(),
                same_ind: Vec::new(),
                ind_diff_groups: Vec::new(),
                next_diff_group: 0,
                properties: HashMap::new(),
                sup: Vec::new(),
                transitive: Vec::new(),
                non_simple: Vec::new(),
                has_chain: Vec::new(),
                reflexive: Vec::new(),
                asymmetric: Vec::new(),
                functional: Vec::new(),
                disjoint_roles: Vec::new(),
                trans_sub: Vec::new(),
                nfa_start: Vec::new(),
                nfa_accept: Vec::new(),
                nfa_trans: Vec::new(),
                range: Vec::new(),
                exist_aux: HashMap::new(),
                conj_aux: HashMap::new(),
                unfold: Vec::new(),
                global: Vec::new(),
                data_properties: HashMap::new(),
                data_props: Vec::new(),
                data_sup: Vec::new(),
                data_domains: Vec::new(),
                data_disjoint: Vec::new(),
                data_functional: Vec::new(),
                data_part: Vec::new(),
                data_local: Vec::new(),
                data_defs: Defs::new(FxHashMap::default()),
                counted: CountedProfile::default(),
                has_nominals: false,
            }),
            cons: Concepts {
                base: None,
                local: Pool {
                    cons: vec![Con::Top, Con::Bot],
                    index: HashMap::new(),
                },
            },
            neg: vec![BOT, TOP],
            quals: vec![false, false],
            inconsistent: false,
            data_problems: Vec::new(),
            ranges: Ranges::new(),
            data_atoms: Vec::new(),
            data_atom_of: HashMap::new(),
            data_cache: HashMap::new(),
            base_abox: BaseAboxState::Unbuilt,
            complete_abox: CompleteAboxState::Unbuilt,
            mem,
            #[cfg(test)]
            controls: controls::Controls::default(),
            #[cfg(test)]
            read_inconsistent: false,
        };
        kb.cons.local.index.insert(Con::Top, TOP);
        kb.cons.local.index.insert(Con::Bot, BOT);
        let read = kb.fill(module, mode, s);
        match read {
            Ok(Some(())) => {
                #[cfg(test)]
                {
                    kb.read_inconsistent = kb.inconsistent;
                }
                Ok(Some(kb))
            }
            Ok(None) => {
                kb.free(s);
                Ok(None)
            }
            Err(e) => {
                kb.free(s);
                Err(e)
            }
        }
    }

    fn fill(
        &mut self,
        module: &[&K],
        mode: CountedMode,
        s: &Scratch<'_>,
    ) -> Result<Option<()>, Error> {
        // the names and datatype definitions
        let mut supported = true;
        let mut visited = 0usize;
        let mut def_map: FxHashMap<Datatype, Arc<DataRange>> = FxHashMap::default();
        let is_top_sub = |ax: &K| {
            matches!(
                ax,
                K::SubObjectPropertyOf(_, sup)
                    if sup.named().as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY
            ) || matches!(
                ax,
                K::Declaration(Entity::ObjectProperty(p))
                    if p.as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY
            )
        };
        for &ax in module {
            if !s.spend(1)? {
                return Ok(None);
            }
            if is_top_sub(ax) {
                continue;
            }
            if let K::DatatypeDefinition(dt, range) = ax {
                self.mem
                    .need(size_of::<Datatype>() + size_of::<Arc<DataRange>>() + 64, s)?;
                def_map.insert(dt.clone(), Arc::new(range.clone()));
            }
            visit_axiom_entities(ax, &mut |e| {
                if visited.is_multiple_of(32) {
                    poll(s.limits)?;
                }
                visited += 1;
                match e {
                    EntityRef::Class(c) => {
                        if !matches!(
                            c.as_str(),
                            crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
                        ) {
                            if let Some(&id) = self.atom_of.get(c) {
                                let count = &mut self.occurrences[id as usize];
                                *count = count.saturating_add(1);
                                return Ok(());
                            }
                            self.mem.need(4 * size_of::<u32>(), s)?;
                            self.occurrences.push(1);
                            self.mem
                                .need(4 * (size_of::<Class>() + size_of::<Vec<u32>>() + 16), s)?;
                            let id = self.atoms.len() as u32;
                            self.atom_of.insert(c.clone(), id);
                            self.atoms.push(c.clone());
                        }
                    }
                    EntityRef::ObjectProperty(p) => {
                        if matches!(
                            p.as_str(),
                            crate::vocab::OWL_TOP_OBJECT_PROPERTY
                                | crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY
                        ) {
                            supported = false;
                        } else if !self.properties.contains_key(p) {
                            self.mem.need(
                                4 * size_of::<ObjectProperty>() + 16 * size_of::<Vec<u32>>(),
                                s,
                            )?;
                            let at = self.properties.len() as u32;
                            self.properties.insert(p.clone(), at);
                        }
                    }
                    EntityRef::DataProperty(p) => {
                        if matches!(
                            p.as_str(),
                            crate::vocab::OWL_TOP_DATA_PROPERTY
                                | crate::vocab::OWL_BOTTOM_DATA_PROPERTY
                        ) {
                            supported = false;
                        } else if !self.data_properties.contains_key(p) {
                            self.mem.need(
                                4 * size_of::<DataProperty>() + 8 * size_of::<DataProp>(),
                                s,
                            )?;
                            let at = self.data_properties.len();
                            self.data_properties.insert(p.clone(), at);
                        }
                    }
                    EntityRef::NamedIndividual(n) => {
                        let ind = Individual::Named(n.clone());
                        self.register_ind(&ind, s)?;
                    }
                    EntityRef::AnonymousIndividual => {}
                    _ => {}
                }
                Ok::<(), Error>(())
            })?;
            if !supported {
                return Ok(None);
            }
            // Register any anonymous individuals appearing directly in ABox assertions
            match ax {
                K::ClassAssertion(_, i)
                | K::DataPropertyAssertion(_, i, _)
                | K::NegativeDataPropertyAssertion(_, i, _) => {
                    if matches!(i, Individual::Anonymous(_)) {
                        self.register_ind(i, s)?;
                    }
                }
                K::ObjectPropertyAssertion(_, a, b)
                | K::NegativeObjectPropertyAssertion(_, a, b) => {
                    if matches!(a, Individual::Anonymous(_)) {
                        self.register_ind(a, s)?;
                    }
                    if matches!(b, Individual::Anonymous(_)) {
                        self.register_ind(b, s)?;
                    }
                }
                K::SameIndividual(is) => {
                    for i in is.iter() {
                        if matches!(i, Individual::Anonymous(_)) {
                            self.register_ind(i, s)?;
                        }
                    }
                }
                K::DifferentIndividuals(is) => {
                    for i in is.iter() {
                        if matches!(i, Individual::Anonymous(_)) {
                            self.register_ind(i, s)?;
                        }
                    }
                }
                _ => {}
            }
        }
        self.data_defs = Defs::new(def_map);
        let roles = 2 * self.properties.len();
        if roles >= u32::MAX as usize / 2 {
            return Ok(None);
        }
        let dprops = self.data_properties.len();
        self.total_atoms = self.atoms.len() as u32;
        self.unfold = vec![Vec::new(); self.atoms.len()];
        self.atom_disj_groups = vec![Vec::new(); self.atoms.len()];
        self.ind_assertions = vec![Vec::new(); self.individuals.len()];
        self.ind_diff_groups = vec![Vec::new(); self.individuals.len()];
        self.range = vec![Vec::new(); roles];
        self.transitive = vec![false; roles];
        self.reflexive = vec![false; roles];
        self.asymmetric = vec![false; roles];
        self.functional = vec![false; roles];
        self.data_props = vec![DataProp::default(); dprops];
        self.data_domains = vec![Vec::new(); dprops];
        self.data_functional = vec![false; dprops];
        // the hierarchy of the properties, as the edges from each to the ones above it
        let mut above: Vec<Vec<u32>> = vec![Vec::new(); roles];
        let mut edges = 0usize;
        let mut functional: Vec<u32> = Vec::new();
        let mut irreflexive: Vec<u32> = Vec::new();
        let mut asymmetric_in: Vec<u32> = Vec::new();
        let mut disjoint_pairs: Vec<(u32, u32)> = Vec::new();
        let mut chains: Vec<(Vec<u32>, u32)> = Vec::new();
        for &ax in module {
            if !s.spend(1)? {
                return Ok(None);
            }
            if is_top_sub(ax) {
                continue;
            }
            let mut edge = |kb: &mut Self,
                            sub: &ObjectPropertyExpression,
                            sup: &ObjectPropertyExpression|
             -> Result<Option<()>, Error> {
                let (Some(a), Some(b)) = (kb.role(sub), kb.role(sup)) else {
                    return Ok(None);
                };
                kb.mem.need(6 * size_of::<u32>(), s)?;
                above[a as usize].push(b);
                above[inv(a) as usize].push(inv(b));
                edges += 2;
                Ok(Some(()))
            };
            let taken = match ax {
                K::Declaration(_)
                | K::DatatypeDefinition(..)
                | K::SubClassOf(..)
                | K::EquivalentClasses(_)
                | K::DisjointClasses(_)
                | K::DisjointUnion(..)
                | K::ObjectPropertyDomain(..)
                | K::ObjectPropertyRange(..)
                | K::DataPropertyDomain(..)
                | K::ClassAssertion(..)
                | K::ObjectPropertyAssertion(..)
                | K::NegativeObjectPropertyAssertion(..)
                | K::DataPropertyAssertion(..)
                | K::NegativeDataPropertyAssertion(..)
                | K::SameIndividual(_)
                | K::DifferentIndividuals(_) => Some(()),
                K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(sub), sup) => {
                    edge(self, sub, sup)?
                }
                K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(chain), sup) => {
                    if chain.is_empty() {
                        None
                    } else if chain.len() == 1 {
                        edge(self, &chain[0], sup)?
                    } else {
                        let Some(r) = self.role(sup) else {
                            return Ok(None);
                        };
                        let mut seq = Vec::with_capacity(chain.len());
                        for p in chain {
                            let Some(w) = self.role(p) else {
                                return Ok(None);
                            };
                            seq.push(w);
                        }
                        let rev: Vec<u32> = seq.iter().rev().map(|&w| inv(w)).collect();
                        self.mem.need(4 * seq.len() * size_of::<u32>(), s)?;
                        chains.push((seq, r));
                        chains.push((rev, inv(r)));
                        Some(())
                    }
                }
                K::EquivalentObjectProperties(ps) => {
                    let mut taken = Some(());
                    let mut prev = ps.iter().next_back();
                    for p in ps {
                        if let Some(prev) = prev
                            && edge(self, prev, p)?.is_none()
                        {
                            taken = None;
                        }
                        prev = Some(p);
                    }
                    taken
                }
                K::InverseObjectProperties(p, q) => {
                    let q = q.inverse();
                    match edge(self, p, &q)? {
                        Some(()) => edge(self, &q, p)?,
                        None => None,
                    }
                }
                K::SymmetricObjectProperty(p) => edge(self, p, &p.inverse())?,
                K::TransitiveObjectProperty(p) => match self.role(p) {
                    Some(r) => {
                        self.transitive[r as usize] = true;
                        self.transitive[inv(r) as usize] = true;
                        Some(())
                    }
                    None => None,
                },
                K::ReflexiveObjectProperty(p) => match self.role(p) {
                    Some(r) => {
                        self.reflexive[r as usize] = true;
                        self.reflexive[inv(r) as usize] = true;
                        Some(())
                    }
                    None => None,
                },
                K::IrreflexiveObjectProperty(p) => match self.role(p) {
                    Some(r) => {
                        irreflexive.push(r);
                        Some(())
                    }
                    None => None,
                },
                K::AsymmetricObjectProperty(p) => match self.role(p) {
                    Some(r) => {
                        asymmetric_in.push(r);
                        Some(())
                    }
                    None => None,
                },
                K::DisjointObjectProperties(ps) => {
                    if ps.len() > PAIRS {
                        None
                    } else {
                        let mut rs = Vec::with_capacity(ps.len());
                        for p in ps.iter() {
                            let Some(r) = self.role(p) else {
                                return Ok(None);
                            };
                            rs.push(r);
                        }
                        for (i, &a) in rs.iter().enumerate() {
                            for &b in &rs[i + 1..] {
                                self.mem.need(4 * size_of::<u32>(), s)?;
                                disjoint_pairs.push((a, b));
                            }
                        }
                        Some(())
                    }
                }
                K::FunctionalObjectProperty(p) => match self.role(p) {
                    Some(r) => {
                        functional.push(r);
                        Some(())
                    }
                    None => None,
                },
                K::InverseFunctionalObjectProperty(p) => match self.role(p) {
                    Some(r) => {
                        functional.push(inv(r));
                        Some(())
                    }
                    None => None,
                },
                K::SubDataPropertyOf(sub, sup) => {
                    match (self.data_properties.get(sub), self.data_properties.get(sup)) {
                        (Some(&a), Some(&b)) => {
                            self.mem.need(2 * size_of::<usize>(), s)?;
                            self.data_props[a].supers.push(b);
                            Some(())
                        }
                        _ => None,
                    }
                }
                K::EquivalentDataProperties(ps) => {
                    let mut ids = Vec::with_capacity(ps.len());
                    for p in ps {
                        let Some(&id) = self.data_properties.get(p) else {
                            return Ok(None);
                        };
                        ids.push(id);
                    }
                    if ids.len() >= 2 {
                        let mut prev = *ids.last().unwrap();
                        for id in ids {
                            self.mem.need(2 * size_of::<usize>(), s)?;
                            self.data_props[prev].supers.push(id);
                            prev = id;
                        }
                    }
                    Some(())
                }
                K::DisjointDataProperties(ps) => {
                    if ps.len() > PAIRS {
                        None
                    } else {
                        let mut ids = Vec::with_capacity(ps.len());
                        for p in ps.iter() {
                            let Some(&id) = self.data_properties.get(p) else {
                                return Ok(None);
                            };
                            ids.push(id);
                        }
                        for (i, &a) in ids.iter().enumerate() {
                            for &b in &ids[i + 1..] {
                                self.mem.need(2 * size_of::<(usize, usize)>(), s)?;
                                self.data_disjoint.push((a, b));
                            }
                        }
                        Some(())
                    }
                }
                K::FunctionalDataProperty(p) => match self.data_properties.get(p) {
                    Some(&d) => {
                        self.data_functional[d] = true;
                        Some(())
                    }
                    None => None,
                },
                K::DataPropertyRange(p, r) => match self.data_properties.get(p).copied() {
                    Some(d) => match self.data_range(r, s)? {
                        Some(rid) => {
                            self.mem.need(2 * size_of::<Rid>(), s)?;
                            self.data_props[d].ranges.push(rid);
                            Some(())
                        }
                        None => None,
                    },
                    None => None,
                },
                _ => None,
            };
            if taken.is_none() {
                return Ok(None);
            }
        }
        if dprops > 0 {
            for prop in &mut self.data_props {
                prop.supers.sort_unstable();
                prop.supers.dedup();
                prop.ranges.sort_unstable();
                prop.ranges.dedup();
            }
            // reflexive-transitive super-property closure for DataPropertyDomain absorption
            let mut dseen = vec![usize::MAX; dprops];
            let mut dstack: Vec<usize> = Vec::new();
            self.mem.need(
                dprops * (size_of::<usize>() + 2 * size_of::<Box<[usize]>>()),
                s,
            )?;
            for d in 0..dprops {
                let mut found = vec![d];
                dseen[d] = d;
                dstack.push(d);
                while let Some(u) = dstack.pop() {
                    if !s.spend(1 + self.data_props[u].supers.len())? {
                        return Ok(None);
                    }
                    for &v in &self.data_props[u].supers {
                        if dseen[v] != d {
                            dseen[v] = d;
                            found.push(v);
                            dstack.push(v);
                        }
                    }
                }
                found.sort_unstable();
                self.mem.need(2 * found.len() * size_of::<usize>(), s)?;
                self.data_sup.push(found.into());
            }
            if ScanStop::finish(self.index_data_components(s))?.is_none() {
                return Ok(None);
            }
        }
        // the properties above each property
        if !s.spend(roles.saturating_add(edges))? {
            return Ok(None);
        }
        let mut seen = vec![u32::MAX; roles];
        let mut stack: Vec<u32> = Vec::new();
        self.mem
            .need(roles * (size_of::<u32>() + 2 * size_of::<Box<[u32]>>()), s)?;
        for r in 0..roles as u32 {
            let mut found = vec![r];
            seen[r as usize] = r;
            stack.push(r);
            while let Some(x) = stack.pop() {
                if !s.spend(1 + above[x as usize].len())? {
                    return Ok(None);
                }
                for &y in &above[x as usize] {
                    if seen[y as usize] != r {
                        seen[y as usize] = r;
                        found.push(y);
                        stack.push(y);
                    }
                }
            }
            found.sort_unstable();
            self.mem.need(2 * found.len() * size_of::<u32>(), s)?;
            self.sup.push(found.into());
        }
        // close reflexivity upward along the property hierarchy
        let base_refl = self.reflexive.clone();
        for (r, &is_refl) in base_refl.iter().enumerate() {
            if !is_refl {
                continue;
            }
            let core = Arc::get_mut(&mut self.core).unwrap();
            for &up in core.sup[r].iter() {
                core.reflexive[up as usize] = true;
                core.reflexive[inv(up) as usize] = true;
            }
        }
        // Validate property chain regularity and mark `has_chain`/`transitive` before
        // reading class axioms; defer NFA construction until after class axioms are read
        // so NFAs are built only for chained roles that actually appear in `Con::All`.
        self.has_chain = vec![false; roles];
        self.nfa_start = vec![u32::MAX; roles];
        let mut prepared_chains = None;
        if !chains.is_empty() {
            let Some(prep) = self.prepare_chains(&chains, s)? else {
                return Ok(None);
            };
            prepared_chains = Some(prep);
        }
        // non-simple roles: transitive or RHS of a chain, closed upward
        self.non_simple = vec![false; roles];
        for r in 0..roles {
            if self.transitive[r] || self.has_chain[r] {
                let core = Arc::get_mut(&mut self.core).unwrap();
                for &up in core.sup[r].iter() {
                    core.non_simple[up as usize] = true;
                }
            }
        }
        let mut below: Vec<Vec<u32>> = vec![Vec::new(); roles];
        for r in 0..roles as u32 {
            if !self.transitive[r as usize] {
                continue;
            }
            for &up in self.core.sup[r as usize].iter() {
                self.mem.need(3 * size_of::<u32>(), s)?;
                below[up as usize].push(r);
            }
        }
        self.trans_sub = below.into_iter().map(Vec::into_boxed_slice).collect();
        for r in functional {
            if !self.simple(r) {
                return Ok(None);
            }
            self.functional[r as usize] = true;
        }
        for r in irreflexive {
            if !self.simple(r) {
                return Ok(None);
            }
            let not_self = self.intern(Con::NotSelfRole(r), s)?;
            self.mem.need(3 * size_of::<u32>(), s)?;
            self.global.push(not_self);
        }
        for r in asymmetric_in {
            if !self.simple(r) {
                return Ok(None);
            }
            self.asymmetric[r as usize] = true;
            self.asymmetric[inv(r) as usize] = true;
            let not_self = self.intern(Con::NotSelfRole(r), s)?;
            self.mem.need(3 * size_of::<u32>(), s)?;
            self.global.push(not_self);
        }
        let mut disj_roles: Vec<Vec<u32>> = vec![Vec::new(); roles];
        for (a, b) in disjoint_pairs {
            if !self.simple(a) || !self.simple(b) {
                return Ok(None);
            }
            if self.reflexive[a as usize] && self.reflexive[b as usize] {
                // Every element has both self-loops, including elements for which
                // neither loop is stored as an explicit edge.
                self.mem.need(3 * size_of::<u32>(), s)?;
                self.global.push(BOT);
            } else if a == b {
                // a property disjoint with itself is empty
                let empty = self.all(a, BOT, s)?;
                let not_self = self.intern(Con::NotSelfRole(a), s)?;
                self.mem.need(6 * size_of::<u32>(), s)?;
                self.global.push(empty);
                self.global.push(not_self);
            } else {
                disj_roles[a as usize].push(b);
                disj_roles[b as usize].push(a);
                disj_roles[inv(a) as usize].push(inv(b));
                disj_roles[inv(b) as usize].push(inv(a));
            }
        }
        for list in &mut disj_roles {
            list.sort_unstable();
            list.dedup();
            self.mem.need(2 * list.len() * size_of::<u32>(), s)?;
        }
        self.disjoint_roles = disj_roles.into_iter().map(Vec::into_boxed_slice).collect();
        // Build pre-absorption counted-proxy profile (admission, role components, told facts).
        if self.build_counted_profile(module, mode, s)?.is_none() {
            return Ok(None);
        }
        // the class axioms
        for &ax in module {
            if !s.spend(1)? {
                return Ok(None);
            }
            let taken = match ax {
                K::SubClassOf(l, r) => self.include(l, r, s)?,
                K::EquivalentClasses(cs) => {
                    let mut taken = Some(());
                    let mut prev = cs.iter().next_back();
                    for c in cs {
                        if let Some(prev) = prev
                            && self.include(prev, c, s)?.is_none()
                        {
                            taken = None;
                            break;
                        }
                        prev = Some(c);
                    }
                    taken
                }
                K::DisjointClasses(cs) => self.disjoint(cs.as_slice(), s)?,
                K::DisjointUnion(a, cs) => {
                    let a = C::Class(a.clone());
                    let union = C::ObjectUnionOf(cs.iter().cloned().collect());
                    let mut taken = self.include(&a, &union, s)?;
                    if taken.is_some() {
                        taken = self.include(&union, &a, s)?;
                    }
                    if taken.is_some() {
                        taken = self.disjoint(cs.as_slice(), s)?;
                    }
                    taken
                }
                K::ObjectPropertyDomain(p, c) => {
                    if let Some(r) = self.role(p)
                        && self.counted.is_counted_role(r)
                    {
                        let mut left = EXPR_NODES;
                        let Some(con) = self.concept(c, &mut left, s)? else {
                            return Ok(None);
                        };
                        if !s.spend(1 + EXPR_NODES - left)? {
                            return Ok(None);
                        }
                        self.mem
                            .need(2 * size_of::<SourceObserver>() + 3 * size_of::<u32>(), s)?;
                        self.counted.observers.push(SourceObserver {
                            role: r,
                            target: TOP,
                            effect: con,
                        });
                        self.range[inv(r) as usize].push(con);
                        Some(())
                    } else {
                        self.include(&C::ObjectSomeValuesFrom(p.clone(), Box::new(thing())), c, s)?
                    }
                }
                K::ObjectPropertyRange(p, c) => {
                    if let Some(r) = self.role(p)
                        && self.counted.is_counted_role(r)
                    {
                        let mut left = EXPR_NODES;
                        let Some(con) = self.concept(c, &mut left, s)? else {
                            return Ok(None);
                        };
                        if !s.spend(1 + EXPR_NODES - left)? {
                            return Ok(None);
                        }
                        self.mem.need(3 * size_of::<u32>(), s)?;
                        self.range[r as usize].push(con);
                        Some(())
                    } else {
                        self.include(
                            &C::ObjectSomeValuesFrom(p.inverse(), Box::new(thing())),
                            c,
                            s,
                        )?
                    }
                }
                K::DataPropertyDomain(p, c) => {
                    let Some(&d) = self.data_properties.get(p) else {
                        return Ok(None);
                    };
                    let mut left = EXPR_NODES;
                    let Some(c) = self.concept(c, &mut left, s)? else {
                        return Ok(None);
                    };
                    if !s.spend(1 + EXPR_NODES - left)? {
                        return Ok(None);
                    }
                    self.mem.need(3 * size_of::<u32>(), s)?;
                    self.data_domains[d].push(c);
                    Some(())
                }
                K::ClassAssertion(c, i) => {
                    let Some(&ind) = self.ind_of.get(i) else {
                        return Ok(None);
                    };
                    let mut left = EXPR_NODES;
                    let Some(con) = self.concept(c, &mut left, s)? else {
                        return Ok(None);
                    };
                    if !s.spend(1 + EXPR_NODES - left)? {
                        return Ok(None);
                    }
                    self.mem.need(3 * size_of::<u32>(), s)?;
                    self.ind_assertions[ind as usize].push(con);
                    Some(())
                }
                K::ObjectPropertyAssertion(p, a, b) => {
                    let (Some(r), Some(&ia), Some(&ib)) =
                        (self.role(p), self.ind_of.get(a), self.ind_of.get(b))
                    else {
                        return Ok(None);
                    };
                    self.mem.need(2 * size_of::<(u32, u32, u32)>(), s)?;
                    self.obj_assertions.push((ia, ib, r));
                    Some(())
                }
                K::NegativeObjectPropertyAssertion(p, a, b) => {
                    let (Some(r), Some(&ia), Some(&ib)) =
                        (self.role(p), self.ind_of.get(a), self.ind_of.get(b))
                    else {
                        return Ok(None);
                    };
                    let not_b = self.intern(Con::NotNom(ib), s)?;
                    let all = self.all(r, not_b, s)?;
                    self.mem.need(3 * size_of::<u32>(), s)?;
                    self.ind_assertions[ia as usize].push(all);
                    Some(())
                }
                K::DataPropertyAssertion(p, a, lit) => {
                    let (Some(&d), Some(&ia)) = (self.data_properties.get(p), self.ind_of.get(a))
                    else {
                        return Ok(None);
                    };
                    let Some(rid) = self.data_literal(lit, s)? else {
                        return Ok(None);
                    };
                    let con = self.data_con(DataAtom::AtLeast(d, 1, rid), s)?;
                    self.mem.need(3 * size_of::<u32>(), s)?;
                    self.ind_assertions[ia as usize].push(con);
                    Some(())
                }
                K::NegativeDataPropertyAssertion(p, a, lit) => {
                    let (Some(&d), Some(&ia)) = (self.data_properties.get(p), self.ind_of.get(a))
                    else {
                        return Ok(None);
                    };
                    let Some(rid) = self.data_literal(lit, s)? else {
                        return Ok(None);
                    };
                    let con = self.data_con(DataAtom::AtMost(d, 0, rid), s)?;
                    self.mem.need(3 * size_of::<u32>(), s)?;
                    self.ind_assertions[ia as usize].push(con);
                    Some(())
                }
                K::SameIndividual(is) => {
                    let mut ids = Vec::with_capacity(is.len());
                    for i in is.iter() {
                        let Some(&id) = self.ind_of.get(i) else {
                            return Ok(None);
                        };
                        ids.push(id);
                    }
                    if let Some(&first) = ids.first() {
                        for &other in &ids[1..] {
                            if other != first {
                                self.mem.need(2 * size_of::<(u32, u32)>(), s)?;
                                self.same_ind.push((first, other));
                            }
                        }
                    }
                    Some(())
                }
                K::DifferentIndividuals(is) => {
                    let mut ids = Vec::with_capacity(is.len());
                    for i in is.iter() {
                        let Some(&id) = self.ind_of.get(i) else {
                            return Ok(None);
                        };
                        ids.push(id);
                    }
                    ids.sort_unstable();
                    if ids.windows(2).any(|w| w[0] == w[1]) {
                        self.inconsistent = true;
                    } else if ids.len() >= 2 {
                        let gid = self.next_diff_group;
                        self.next_diff_group += 1;
                        self.mem.need(3 * ids.len() * size_of::<u32>(), s)?;
                        for &id in &ids {
                            self.ind_diff_groups[id as usize].push(gid);
                        }
                    }
                    Some(())
                }
                _ => Some(()),
            };
            if taken.is_none() {
                return Ok(None);
            }
        }
        if let Some(prep) = prepared_chains {
            let mut wanted = vec![false; roles];
            let mut most_queue: Vec<u32> = Vec::new();
            for con in &self.cons.local.cons {
                match con {
                    Con::All(r, _) if self.has_chain[*r as usize] => {
                        wanted[*r as usize] = true;
                    }
                    Con::Most(_, _, f) => most_queue.push(*f),
                    _ => {}
                }
            }
            // The choose rule for `Con::Most(_, _, f)` may lazily negate `f`, turning an
            // existential `Con::Least(_, r, _)` inside `f` into `Con::All(r, _)`.
            if !most_queue.is_empty() {
                let mut seen_con = vec![false; self.cons.len()];
                while let Some(c) = most_queue.pop() {
                    let cu = c as usize;
                    if cu >= seen_con.len() || seen_con[cu] {
                        continue;
                    }
                    seen_con[cu] = true;
                    match &self.cons[cu] {
                        Con::All(r, f) | Con::Least(_, r, f) => {
                            if self.has_chain[*r as usize] {
                                wanted[*r as usize] = true;
                            }
                            most_queue.push(*f);
                        }
                        Con::Most(_, _, f) => most_queue.push(*f),
                        Con::And(cs) | Con::Or(cs) => most_queue.extend(cs.iter().copied()),
                        Con::IfAtom(_, f) | Con::IfSome(_, _, f) => most_queue.push(*f),
                        _ => {}
                    }
                }
            }
            if self.finish_nfas(prep, &wanted, s)?.is_none() {
                return Ok(None);
            }
        }
        for gs in &mut self.atom_disj_groups {
            gs.sort_unstable();
            gs.dedup();
        }
        for gs in &mut self.ind_diff_groups {
            gs.sort_unstable();
            gs.dedup();
        }
        self.compute_generates(s)?;
        if self.counted.active && self.finalize_counted_profile(s)?.is_none() {
            return Ok(None);
        }
        Ok(Some(()))
    }

    /// Inspects source axioms and the role hierarchy before class-axiom absorption to partition
    /// object properties into connected components, decide per-component counted-proxy admission,
    /// and collect told facts.
    fn build_counted_profile(
        &mut self,
        module: &[&K],
        mode: CountedMode,
        s: &Scratch<'_>,
    ) -> Result<Option<()>, Error> {
        let nprops = self.properties.len();
        let temp_bytes = nprops.saturating_mul(
            2 * size_of::<usize>() + size_of::<u8>() + 6 * size_of::<bool>() + size_of::<u32>(),
        );
        self.mem.need(temp_bytes, s)?;

        let polls = Cell::new(0usize);
        let step_poll = || -> Result<bool, Error> {
            let next = polls.get() + 1;
            polls.set(next);
            if next.is_multiple_of(32) {
                s.spend_with_poll_interval(32, 32)
            } else {
                Ok(true)
            }
        };

        let mut uf_parent: Vec<usize> = Vec::with_capacity(nprops);
        for p in 0..nprops {
            if !step_poll()? {
                return Ok(None);
            }
            uf_parent.push(p);
        }
        let mut uf_rank: Vec<u8> = vec![0; nprops];
        let mut role_ineligible: Vec<bool> = vec![false; nprops];
        let mut role_has_large_card: Vec<bool> = vec![false; nprops];
        let mut role_has_value: Vec<bool> = vec![false; nprops];

        fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
            let mut root = x;
            while parent[root] != root {
                root = parent[root];
            }
            while parent[x] != root {
                let next = parent[x];
                parent[x] = root;
                x = next;
            }
            root
        }
        fn uf_union(parent: &mut [usize], rank: &mut [u8], a: usize, b: usize) {
            let ra = uf_find(parent, a);
            let rb = uf_find(parent, b);
            if ra == rb {
                return;
            }
            if rank[ra] < rank[rb] {
                parent[ra] = rb;
            } else if rank[ra] > rank[rb] {
                parent[rb] = ra;
            } else {
                parent[rb] = ra;
                rank[ra] = rank[ra].saturating_add(1);
            }
        }

        // Partition roles connected by hierarchy (`sup`, which already includes
        // `SubObjectPropertyOf`, `EquivalentObjectProperties`, `InverseObjectProperties`,
        // `SymmetricObjectProperty`) and `disjoint_roles`, and mark transitive, chained,
        // reflexive, or inverse-linked roles ineligible.
        for (p, ineligible) in role_ineligible.iter_mut().enumerate() {
            if !step_poll()? {
                return Ok(None);
            }
            let fwd = 2 * p;
            let inv_r = fwd + 1;
            if self.transitive[fwd]
                || self.transitive[inv_r]
                || self.has_chain[fwd]
                || self.has_chain[inv_r]
                || self.reflexive[fwd]
                || self.reflexive[inv_r]
            {
                *ineligible = true;
            }
            for &u in self.core.sup[fwd].iter() {
                if !step_poll()? {
                    return Ok(None);
                }
                if !u.is_multiple_of(2) {
                    *ineligible = true;
                }
                uf_union(&mut uf_parent, &mut uf_rank, p, (u / 2) as usize);
            }
            for &u in self.core.sup[inv_r].iter() {
                if !step_poll()? {
                    return Ok(None);
                }
                uf_union(&mut uf_parent, &mut uf_rank, p, (u / 2) as usize);
            }
            for &d in self.disjoint_roles[fwd].iter() {
                if !step_poll()? {
                    return Ok(None);
                }
                if !d.is_multiple_of(2) {
                    *ineligible = true;
                }
                uf_union(&mut uf_parent, &mut uf_rank, p, (d / 2) as usize);
            }
            for &d in self.disjoint_roles[inv_r].iter() {
                if !step_poll()? {
                    return Ok(None);
                }
                uf_union(&mut uf_parent, &mut uf_rank, p, (d / 2) as usize);
            }
        }

        let mut has_nominals = !self.individuals.is_empty();
        let mut has_object_oneof = false;
        let mut module_unknown_role = false;

        let is_top_sub = |ax: &K| {
            matches!(
                ax,
                K::SubObjectPropertyOf(_, sup)
                    if sup.named().as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY
            ) || matches!(
                ax,
                K::Declaration(Entity::ObjectProperty(p))
                    if p.as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY
            )
        };

        let prop_of = |p: &ObjectPropertyExpression| -> Option<usize> {
            self.properties
                .get(p.named())
                .copied()
                .map(|id| id as usize)
        };
        let mark_ineligible = |p: &ObjectPropertyExpression,
                               role_ineligible: &mut [bool],
                               module_unknown_role: &mut bool| {
            if let Some(pid) = prop_of(p) {
                role_ineligible[pid] = true;
            } else {
                *module_unknown_role = true;
            }
        };

        let scan_expr = |root: &C,
                         role_ineligible: &mut [bool],
                         role_has_large_card: &mut [bool],
                         role_has_value: &mut [bool],
                         has_nominals: &mut bool,
                         has_object_oneof: &mut bool,
                         module_unknown_role: &mut bool|
         -> Result<Option<()>, Error> {
            let mut stack: Vec<&C> = vec![root];
            let mut left = EXPR_NODES;
            while let Some(e) = stack.pop() {
                let Some(rest) = left.checked_sub(1) else {
                    return Ok(None);
                };
                left = rest;
                if !step_poll()? {
                    return Ok(None);
                }
                match e {
                    C::Class(_)
                    | C::DataSomeValuesFrom(..)
                    | C::DataAllValuesFrom(..)
                    | C::DataHasValue(..)
                    | C::DataMinCardinality(..)
                    | C::DataMaxCardinality(..)
                    | C::DataExactCardinality(..) => {}
                    C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                        for c in cs {
                            if !step_poll()? {
                                return Ok(None);
                            }
                            stack.push(c);
                        }
                    }
                    C::ObjectComplementOf(c) => stack.push(c),
                    C::ObjectOneOf(_) => {
                        *has_nominals = true;
                        *has_object_oneof = true;
                    }
                    C::ObjectHasValue(p, _) => {
                        *has_nominals = true;
                        if let Some(pid) = prop_of(p) {
                            role_has_value[pid] = true;
                        } else {
                            *module_unknown_role = true;
                        }
                        if matches!(p, ObjectPropertyExpression::InverseOf(_)) {
                            mark_ineligible(p, role_ineligible, module_unknown_role);
                        }
                    }
                    C::ObjectSomeValuesFrom(p, f) | C::ObjectAllValuesFrom(p, f) => {
                        if matches!(p, ObjectPropertyExpression::InverseOf(_)) {
                            mark_ineligible(p, role_ineligible, module_unknown_role);
                        }
                        stack.push(f);
                    }
                    C::ObjectMinCardinality(n, p, f) => {
                        if matches!(p, ObjectPropertyExpression::InverseOf(_)) {
                            mark_ineligible(p, role_ineligible, module_unknown_role);
                        } else if *n > LEAST {
                            if let Some(pid) = prop_of(p) {
                                role_has_large_card[pid] = true;
                            } else {
                                *module_unknown_role = true;
                            }
                        }
                        if let Some(f) = f {
                            stack.push(f);
                        }
                    }
                    C::ObjectMaxCardinality(n, p, f) | C::ObjectExactCardinality(n, p, f) => {
                        if matches!(p, ObjectPropertyExpression::InverseOf(_)) {
                            mark_ineligible(p, role_ineligible, module_unknown_role);
                        } else if *n >= LEAST {
                            if let Some(pid) = prop_of(p) {
                                role_has_large_card[pid] = true;
                            } else {
                                *module_unknown_role = true;
                            }
                        }
                        if let Some(f) = f {
                            stack.push(f);
                        }
                    }
                    C::ObjectHasSelf(p) => {
                        mark_ineligible(p, role_ineligible, module_unknown_role);
                    }
                }
            }
            Ok(Some(()))
        };

        for &ax in module {
            if !step_poll()? {
                return Ok(None);
            }
            if is_top_sub(ax) {
                continue;
            }
            match ax {
                K::InverseObjectProperties(a, b) => {
                    mark_ineligible(a, &mut role_ineligible, &mut module_unknown_role);
                    mark_ineligible(b, &mut role_ineligible, &mut module_unknown_role);
                    if let (Some(pa), Some(pb)) = (prop_of(a), prop_of(b)) {
                        uf_union(&mut uf_parent, &mut uf_rank, pa, pb);
                    }
                }
                K::SymmetricObjectProperty(p)
                | K::InverseFunctionalObjectProperty(p)
                | K::TransitiveObjectProperty(p)
                | K::ReflexiveObjectProperty(p) => {
                    mark_ineligible(p, &mut role_ineligible, &mut module_unknown_role);
                }
                K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ch), sup) => {
                    let sup_pid = prop_of(sup);
                    let mut has_inv = matches!(sup, ObjectPropertyExpression::InverseOf(_));
                    for w in ch.iter() {
                        if !step_poll()? {
                            return Ok(None);
                        }
                        if matches!(w, ObjectPropertyExpression::InverseOf(_)) {
                            has_inv = true;
                        }
                        if let (Some(sp), Some(wp)) = (sup_pid, prop_of(w)) {
                            uf_union(&mut uf_parent, &mut uf_rank, sp, wp);
                        }
                    }
                    if ch.len() >= 2 || has_inv {
                        mark_ineligible(sup, &mut role_ineligible, &mut module_unknown_role);
                        for w in ch.iter() {
                            if !step_poll()? {
                                return Ok(None);
                            }
                            mark_ineligible(w, &mut role_ineligible, &mut module_unknown_role);
                        }
                    }
                }
                K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(sub), sup) => {
                    if let (Some(pa), Some(pb)) = (prop_of(sub), prop_of(sup)) {
                        uf_union(&mut uf_parent, &mut uf_rank, pa, pb);
                    }
                    if matches!(sub, ObjectPropertyExpression::InverseOf(_))
                        || matches!(sup, ObjectPropertyExpression::InverseOf(_))
                    {
                        mark_ineligible(sub, &mut role_ineligible, &mut module_unknown_role);
                        mark_ineligible(sup, &mut role_ineligible, &mut module_unknown_role);
                    }
                }
                K::EquivalentObjectProperties(ps) => {
                    let mut first_pid: Option<usize> = None;
                    let mut has_inv = false;
                    for p in ps.iter() {
                        if !step_poll()? {
                            return Ok(None);
                        }
                        if matches!(p, ObjectPropertyExpression::InverseOf(_)) {
                            has_inv = true;
                        }
                        if let Some(pid) = prop_of(p) {
                            if let Some(fp) = first_pid {
                                uf_union(&mut uf_parent, &mut uf_rank, fp, pid);
                            } else {
                                first_pid = Some(pid);
                            }
                        }
                    }
                    if has_inv {
                        for p in ps.iter() {
                            if !step_poll()? {
                                return Ok(None);
                            }
                            mark_ineligible(p, &mut role_ineligible, &mut module_unknown_role);
                        }
                    }
                }
                K::DisjointObjectProperties(ps) => {
                    let mut first_pid: Option<usize> = None;
                    let mut has_inv = false;
                    for p in ps.iter() {
                        if !step_poll()? {
                            return Ok(None);
                        }
                        if matches!(p, ObjectPropertyExpression::InverseOf(_)) {
                            has_inv = true;
                        }
                        if let Some(pid) = prop_of(p) {
                            if let Some(fp) = first_pid {
                                uf_union(&mut uf_parent, &mut uf_rank, fp, pid);
                            } else {
                                first_pid = Some(pid);
                            }
                        }
                    }
                    if has_inv {
                        for p in ps.iter() {
                            if !step_poll()? {
                                return Ok(None);
                            }
                            mark_ineligible(p, &mut role_ineligible, &mut module_unknown_role);
                        }
                    }
                }
                K::FunctionalObjectProperty(p)
                | K::IrreflexiveObjectProperty(p)
                | K::AsymmetricObjectProperty(p) => {
                    if matches!(p, ObjectPropertyExpression::InverseOf(_)) {
                        mark_ineligible(p, &mut role_ineligible, &mut module_unknown_role);
                    }
                }
                K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
                    if matches!(p, ObjectPropertyExpression::InverseOf(_)) {
                        mark_ineligible(p, &mut role_ineligible, &mut module_unknown_role);
                    }
                    if scan_expr(
                        c,
                        &mut role_ineligible,
                        &mut role_has_large_card,
                        &mut role_has_value,
                        &mut has_nominals,
                        &mut has_object_oneof,
                        &mut module_unknown_role,
                    )?
                    .is_none()
                    {
                        return Ok(None);
                    }
                }
                K::ObjectPropertyAssertion(p, ..) | K::NegativeObjectPropertyAssertion(p, ..) => {
                    has_nominals = true;
                    if matches!(p, ObjectPropertyExpression::InverseOf(_)) {
                        mark_ineligible(p, &mut role_ineligible, &mut module_unknown_role);
                    }
                }
                K::SubClassOf(l, r) => {
                    if scan_expr(
                        l,
                        &mut role_ineligible,
                        &mut role_has_large_card,
                        &mut role_has_value,
                        &mut has_nominals,
                        &mut has_object_oneof,
                        &mut module_unknown_role,
                    )?
                    .is_none()
                        || scan_expr(
                            r,
                            &mut role_ineligible,
                            &mut role_has_large_card,
                            &mut role_has_value,
                            &mut has_nominals,
                            &mut has_object_oneof,
                            &mut module_unknown_role,
                        )?
                        .is_none()
                    {
                        return Ok(None);
                    }
                }
                K::EquivalentClasses(cs) => {
                    for c in cs {
                        if scan_expr(
                            c,
                            &mut role_ineligible,
                            &mut role_has_large_card,
                            &mut role_has_value,
                            &mut has_nominals,
                            &mut has_object_oneof,
                            &mut module_unknown_role,
                        )?
                        .is_none()
                        {
                            return Ok(None);
                        }
                    }
                }
                K::DisjointClasses(cs) => {
                    for c in cs.as_slice() {
                        if scan_expr(
                            c,
                            &mut role_ineligible,
                            &mut role_has_large_card,
                            &mut role_has_value,
                            &mut has_nominals,
                            &mut has_object_oneof,
                            &mut module_unknown_role,
                        )?
                        .is_none()
                        {
                            return Ok(None);
                        }
                    }
                }
                K::DisjointUnion(_, cs) => {
                    for c in cs {
                        if scan_expr(
                            c,
                            &mut role_ineligible,
                            &mut role_has_large_card,
                            &mut role_has_value,
                            &mut has_nominals,
                            &mut has_object_oneof,
                            &mut module_unknown_role,
                        )?
                        .is_none()
                        {
                            return Ok(None);
                        }
                    }
                }
                K::DataPropertyDomain(_, c) => {
                    if scan_expr(
                        c,
                        &mut role_ineligible,
                        &mut role_has_large_card,
                        &mut role_has_value,
                        &mut has_nominals,
                        &mut has_object_oneof,
                        &mut module_unknown_role,
                    )?
                    .is_none()
                    {
                        return Ok(None);
                    }
                }
                K::ClassAssertion(c, _) => {
                    has_nominals = true;
                    if scan_expr(
                        c,
                        &mut role_ineligible,
                        &mut role_has_large_card,
                        &mut role_has_value,
                        &mut has_nominals,
                        &mut has_object_oneof,
                        &mut module_unknown_role,
                    )?
                    .is_none()
                    {
                        return Ok(None);
                    }
                }
                K::SameIndividual(_) | K::DifferentIndividuals(_) => {
                    has_nominals = true;
                }
                _ => {}
            }
        }

        // Assign deterministic component IDs and compute per-component counted eligibility.
        let mut root_to_comp: Vec<u32> = vec![u32::MAX; nprops];
        let mut comp_sizes: Vec<usize> = Vec::with_capacity(nprops);
        let mut comp_eligible: Vec<bool> = Vec::with_capacity(nprops);
        let mut comp_has_large_card: Vec<bool> = Vec::with_capacity(nprops);
        let mut comp_has_value: Vec<bool> = Vec::with_capacity(nprops);
        for (p, &ineligible) in role_ineligible.iter().enumerate() {
            if !step_poll()? {
                return Ok(None);
            }
            let root = uf_find(&mut uf_parent, p);
            let cid = if root_to_comp[root] == u32::MAX {
                let id = comp_sizes.len() as u32;
                root_to_comp[root] = id;
                comp_sizes.push(0);
                comp_eligible.push(true);
                comp_has_large_card.push(false);
                comp_has_value.push(false);
                id
            } else {
                root_to_comp[root]
            };
            comp_sizes[cid as usize] += 1;
            if ineligible {
                comp_eligible[cid as usize] = false;
            }
            if role_has_large_card[p] {
                comp_has_large_card[cid as usize] = true;
            }
            if role_has_value[p] {
                comp_has_value[cid as usize] = true;
            }
        }

        let mut all_eligible = !module_unknown_role;
        let mut any_eligible = false;
        let mut has_eligible_large_card = false;
        let mut all_counted_if_auto = !module_unknown_role;
        let mut has_unsafe_mixed_tbox_nominal = has_object_oneof;
        for cid in 0..comp_eligible.len() {
            if !step_poll()? {
                return Ok(None);
            }
            if comp_eligible[cid] {
                if !module_unknown_role {
                    any_eligible = true;
                    if comp_has_large_card[cid] {
                        has_eligible_large_card = true;
                    } else {
                        all_counted_if_auto = false;
                    }
                }
            } else {
                all_eligible = false;
                all_counted_if_auto = false;
                if comp_has_value[cid] {
                    has_unsafe_mixed_tbox_nominal = true;
                }
            }
        }

        // Pure forward-only modules admit nominals via anchor slots. Mixed modules (which also
        // contain transitive/inverse/chained/reflexive/symmetric/IFP/Self components) reject
        // `ObjectOneOf` and `ObjectHasValue` on any non-eligible component so `m >= 2` counted
        // proxy copies can never share a nominal target under backward-inspecting (inverse/IFP/
        // symmetric) or non-counted role axioms, while admitting `ObjectHasValue` on disjoint
        // pure-forward eligible components (whose incoming edges cannot affect the nominal).
        let admitted = if all_eligible {
            true
        } else if has_unsafe_mixed_tbox_nominal {
            false
        } else {
            any_eligible
        };

        let active = match mode {
            CountedMode::Auto => admitted && has_eligible_large_card,
            #[cfg(test)]
            CountedMode::ExplicitOnly => false,
            #[cfg(test)]
            CountedMode::CountedOnly => admitted,
        };
        let all_counted = match mode {
            CountedMode::Auto => active && all_counted_if_auto,
            #[cfg(test)]
            CountedMode::ExplicitOnly => false,
            #[cfg(test)]
            CountedMode::CountedOnly => active && all_eligible,
        };
        self.counted.admitted = admitted;
        self.counted.active = active;
        self.counted.all_counted = all_counted;
        self.counted.has_nominals = has_nominals;
        self.counted.safe_forward_nominals = !module_unknown_role && !has_unsafe_mixed_tbox_nominal;

        if !active {
            drop((
                uf_parent,
                uf_rank,
                role_ineligible,
                role_has_large_card,
                role_has_value,
                root_to_comp,
                comp_sizes,
                comp_eligible,
                comp_has_large_card,
                comp_has_value,
            ));
            self.mem.release(temp_bytes, s);
            return Ok(Some(()));
        }

        // Pre-admit retained component tables and per-role eligibility flags before allocating.
        let ncomps = comp_sizes.len();
        let retained_bytes = nprops
            .saturating_mul(2 * size_of::<u32>() + size_of::<bool>())
            .saturating_add(
                ncomps.saturating_mul(size_of::<RoleComponent>() + size_of::<Vec<u32>>()),
            );
        self.mem.need(retained_bytes, s)?;

        let mut comp_of: Vec<u32> = vec![0; nprops];
        let mut counted_role: Vec<bool> = vec![false; nprops];
        let mut member_vecs: Vec<Vec<u32>> = Vec::with_capacity(ncomps);
        for &sz in &comp_sizes {
            if !step_poll()? {
                return Ok(None);
            }
            member_vecs.push(Vec::with_capacity(sz));
        }
        for p in 0..nprops {
            if !step_poll()? {
                return Ok(None);
            }
            let cid = root_to_comp[uf_find(&mut uf_parent, p)];
            let c_idx = cid as usize;
            comp_of[p] = cid;
            counted_role[p] = match mode {
                CountedMode::Auto => comp_eligible[c_idx] && comp_has_large_card[c_idx],
                #[cfg(test)]
                CountedMode::ExplicitOnly => false,
                #[cfg(test)]
                CountedMode::CountedOnly => comp_eligible[c_idx],
            };
            member_vecs[c_idx].push((2 * p) as u32);
        }
        let mut comps: Vec<RoleComponent> = Vec::with_capacity(ncomps);
        for members in member_vecs {
            if !step_poll()? {
                return Ok(None);
            }
            comps.push(RoleComponent {
                roles: members.into_boxed_slice(),
            });
        }
        self.counted.role_components = comps;
        self.counted.role_comp_of = comp_of;
        self.counted.counted_role = counted_role;

        drop((
            uf_parent,
            uf_rank,
            role_ineligible,
            role_has_large_card,
            role_has_value,
            root_to_comp,
            comp_sizes,
            comp_eligible,
            comp_has_large_card,
            comp_has_value,
        ));
        self.mem.release(temp_bytes, s);

        // Collect source-level told subclass and pairwise disjoint facts before absorption.
        let record_sub = |kb: &mut Self, lhs: &C, rhs: &C| -> Result<Option<()>, Error> {
            match lhs {
                C::Class(k) => {
                    if let Some(&a) = kb.atom_of.get(k) {
                        let mut rstack: Vec<&C> = vec![rhs];
                        while let Some(re) = rstack.pop() {
                            if !step_poll()? {
                                return Ok(None);
                            }
                            match re {
                                C::Class(rk) if rk.as_str() == crate::vocab::OWL_NOTHING => {
                                    kb.mem.need(2 * size_of::<(u32, u32)>(), s)?;
                                    kb.counted.told_types.raw_pair_disj.push((a, a));
                                }
                                C::Class(rk) => {
                                    if let Some(&b) = kb.atom_of.get(rk)
                                        && b != a
                                    {
                                        kb.mem.need(2 * size_of::<(u32, u32)>(), s)?;
                                        kb.counted.told_types.raw_edges.push((a, b));
                                    }
                                }
                                C::ObjectIntersectionOf(cs) => {
                                    for c in cs {
                                        if !step_poll()? {
                                            return Ok(None);
                                        }
                                        rstack.push(c);
                                    }
                                }
                                C::ObjectComplementOf(inner) => {
                                    if let C::Class(rk) = inner.as_ref()
                                        && let Some(&b) = kb.atom_of.get(rk)
                                    {
                                        kb.mem.need(2 * size_of::<(u32, u32)>(), s)?;
                                        kb.counted.told_types.raw_pair_disj.push((a, b));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                C::ObjectIntersectionOf(cs)
                    if matches!(rhs, C::Class(rk) if rk.as_str() == crate::vocab::OWL_NOTHING)
                        && cs.len() == 2 =>
                {
                    let mut it = cs.iter();
                    if let (Some(C::Class(k0)), Some(C::Class(k1))) = (it.next(), it.next())
                        && let (Some(&a), Some(&b)) = (kb.atom_of.get(k0), kb.atom_of.get(k1))
                    {
                        kb.mem.need(2 * size_of::<(u32, u32)>(), s)?;
                        kb.counted.told_types.raw_pair_disj.push((a, b));
                    }
                }
                _ => {}
            }
            Ok(Some(()))
        };

        for &ax in module {
            if !step_poll()? {
                return Ok(None);
            }
            match ax {
                K::SubClassOf(l, r) => {
                    if record_sub(self, l, r)?.is_none() {
                        return Ok(None);
                    }
                }
                K::EquivalentClasses(cs) => {
                    if cs.len() >= 2 {
                        let mut prev = cs.iter().next_back();
                        for c in cs {
                            if !step_poll()? {
                                return Ok(None);
                            }
                            if let Some(prev) = prev
                                && (record_sub(self, prev, c)?.is_none()
                                    || record_sub(self, c, prev)?.is_none())
                            {
                                return Ok(None);
                            }
                            prev = Some(c);
                        }
                    }
                }
                K::DisjointClasses(cs) => {
                    let slice = cs.as_slice();
                    if slice.len() <= PAIRWISE_DISJOINT {
                        for (i, a) in slice.iter().enumerate() {
                            if !step_poll()? {
                                return Ok(None);
                            }
                            if let C::Class(ka) = a
                                && let Some(&ia) = self.atom_of.get(ka)
                            {
                                for b in &slice[i + 1..] {
                                    if !step_poll()? {
                                        return Ok(None);
                                    }
                                    if let C::Class(kb_c) = b
                                        && let Some(&ib) = self.atom_of.get(kb_c)
                                    {
                                        self.mem.need(2 * size_of::<(u32, u32)>(), s)?;
                                        self.counted.told_types.raw_pair_disj.push((ia, ib));
                                    }
                                }
                            }
                        }
                    }
                }
                K::DisjointUnion(a, cs) => {
                    let slice = cs.as_slice();
                    if let Some(&ia) = self.atom_of.get(a) {
                        for c in slice {
                            if !step_poll()? {
                                return Ok(None);
                            }
                            if let C::Class(kc) = c
                                && let Some(&ic) = self.atom_of.get(kc)
                                && ic != ia
                            {
                                self.mem.need(2 * size_of::<(u32, u32)>(), s)?;
                                self.counted.told_types.raw_edges.push((ic, ia));
                            }
                        }
                    }
                    if slice.len() <= PAIRWISE_DISJOINT {
                        for (i, c1) in slice.iter().enumerate() {
                            if !step_poll()? {
                                return Ok(None);
                            }
                            if let C::Class(k1) = c1
                                && let Some(&i1) = self.atom_of.get(k1)
                            {
                                for c2 in &slice[i + 1..] {
                                    if !step_poll()? {
                                        return Ok(None);
                                    }
                                    if let C::Class(k2) = c2
                                        && let Some(&i2) = self.atom_of.get(k2)
                                    {
                                        self.mem.need(2 * size_of::<(u32, u32)>(), s)?;
                                        self.counted.told_types.raw_pair_disj.push((i1, i2));
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(Some(()))
    }

    /// Finalizes `observers_by_role` and computes transitive told superclasses, pairwise
    /// disjointness, and told-unsatisfiable atoms after class-axiom compilation.
    fn finalize_counted_profile(&mut self, s: &Scratch<'_>) -> Result<Option<()>, Error> {
        let nprops = self.properties.len();
        self.mem.need(
            nprops.saturating_mul(size_of::<Vec<u32>>() + size_of::<Box<[u32]>>()),
            s,
        )?;
        let mut by_role: Vec<Vec<u32>> = vec![Vec::new(); nprops];
        for (idx, obs) in self.core.counted.observers.iter().enumerate() {
            if obs.role.is_multiple_of(2) {
                let p = (obs.role / 2) as usize;
                if p < nprops {
                    self.mem.need(2 * size_of::<u32>(), s)?;
                    by_role[p].push(idx as u32);
                }
            }
        }
        self.counted.observers_by_role = by_role.into_iter().map(Vec::into_boxed_slice).collect();

        let natoms = self.total_atoms as usize;
        self.mem.need(
            natoms.saturating_mul(
                2 * size_of::<Vec<u32>>() + 2 * size_of::<Box<[u32]>>() + size_of::<bool>(),
            ),
            s,
        )?;
        let mut direct_sup: Vec<Vec<u32>> = vec![Vec::new(); natoms];
        let mut pair_disj: Vec<Vec<u32>> = vec![Vec::new(); natoms];
        let mut unsat: Vec<bool> = vec![false; natoms];

        for &(a, b) in &self.counted.told_types.raw_edges {
            if (a as usize) < natoms && (b as usize) < natoms && a != b {
                direct_sup[a as usize].push(b);
            }
        }
        for &(a, b) in &self.counted.told_types.raw_pair_disj {
            if (a as usize) < natoms && (b as usize) < natoms {
                if a == b {
                    unsat[a as usize] = true;
                } else {
                    pair_disj[a as usize].push(b);
                    pair_disj[b as usize].push(a);
                }
            }
        }
        // Also harvest simple told facts from `unfold` (e.g. pairwise `DisjointClasses`
        // compiled via `include` into `unfold[a].push(Not(b))`).
        for (a, list) in self.unfold.iter().enumerate() {
            if !s.spend(1 + list.len())? {
                return Ok(None);
            }
            for &u in list {
                let mut stack = vec![u];
                while let Some(c) = stack.pop() {
                    match &self.cons[c as usize] {
                        Con::Bot => unsat[a] = true,
                        Con::Atom(b) if (*b as usize) < natoms && *b as usize != a => {
                            direct_sup[a].push(*b);
                        }
                        Con::Not(b) if (*b as usize) < natoms => {
                            if *b as usize == a {
                                unsat[a] = true;
                            } else {
                                pair_disj[a].push(*b);
                                pair_disj[*b as usize].push(a as u32);
                            }
                        }
                        Con::And(cs) => {
                            for &d in cs.iter() {
                                stack.push(d);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        for list in &mut direct_sup {
            list.sort_unstable();
            list.dedup();
        }
        for list in &mut pair_disj {
            list.sort_unstable();
            list.dedup();
            self.mem.need(2 * list.len() * size_of::<u32>(), s)?;
        }

        // Compute transitive closure of `direct_sup` for every atom.
        let mut supers: Vec<Box<[u32]>> = Vec::with_capacity(natoms);
        let mut seen = vec![u32::MAX; natoms];
        let mut stack: Vec<u32> = Vec::new();
        for a in 0..natoms as u32 {
            let mut found = vec![a];
            seen[a as usize] = a;
            stack.push(a);
            while let Some(x) = stack.pop() {
                if !s.spend(1 + direct_sup[x as usize].len())? {
                    return Ok(None);
                }
                for &y in &direct_sup[x as usize] {
                    if seen[y as usize] != a {
                        seen[y as usize] = a;
                        found.push(y);
                        stack.push(y);
                    }
                }
            }
            found.sort_unstable();
            self.mem.need(2 * found.len() * size_of::<u32>(), s)?;
            supers.push(found.into_boxed_slice());
        }

        // Propagate told-unsatisfiability through superclasses, pairwise disjointness, and
        // n-ary `atom_disj_groups`.
        for a in 0..natoms {
            if !s.spend(1 + supers[a].len())? {
                return Ok(None);
            }
            if unsat[a] {
                continue;
            }
            let sup_a = &supers[a];
            if sup_a.iter().any(|&u| unsat[u as usize]) {
                unsat[a] = true;
                continue;
            }
            'pair_check: for &u in sup_a.iter() {
                let dj = &pair_disj[u as usize];
                if !dj.is_empty() && shares_sorted(sup_a, dj) {
                    unsat[a] = true;
                    break 'pair_check;
                }
            }
            if !unsat[a] {
                // Check if two distinct superclasses of `a` share a wide disjoint group.
                let mut hit_groups: Vec<(u32, u32)> = Vec::new();
                for &u in sup_a.iter() {
                    for &g in &self.atom_disj_groups[u as usize] {
                        hit_groups.push((g, u));
                    }
                }
                if hit_groups.len() >= 2 {
                    hit_groups.sort_unstable();
                    if hit_groups
                        .windows(2)
                        .any(|w| w[0].0 == w[1].0 && w[0].1 != w[1].1)
                    {
                        unsat[a] = true;
                    }
                }
            }
        }

        self.counted.told_types.raw_edges.clear();
        self.counted.told_types.raw_edges.shrink_to_fit();
        self.counted.told_types.raw_pair_disj.clear();
        self.counted.told_types.raw_pair_disj.shrink_to_fit();
        self.counted.told_types.supers = supers;
        self.counted.told_types.pair_disjoint =
            pair_disj.into_iter().map(Vec::into_boxed_slice).collect();
        self.counted.told_types.unsat = unsat;
        Ok(Some(()))
    }

    /// Checks OWL 2 DL regularity of `chains`, marks `self.transitive` and
    /// `self.has_chain`, and returns the topological chain plan for [`Self::finish_nfas`].
    fn prepare_chains(
        &mut self,
        chains: &[(Vec<u32>, u32)],
        s: &Scratch<'_>,
    ) -> Result<Option<PreparedChains>, Error> {
        let roles = self.sup.len();
        let props = roles / 2;
        let dir_equiv = |sup: &[Box<[u32]>], a: u32, b: u32| -> bool {
            sup[a as usize].binary_search(&b).is_ok() && sup[b as usize].binary_search(&a).is_ok()
        };
        // Property-name equivalence classes (r and inv(r) share one rank).
        // Edge p -> q iff some orientation of p is below some orientation of q.
        let Some(p_reach_bytes) = props.checked_mul(props) else {
            return Ok(None);
        };
        self.mem.need(p_reach_bytes, s)?;
        let mut p_reach: Vec<bool> = vec![false; p_reach_bytes];
        for r in 0..roles {
            if !s.spend(1 + self.sup[r].len())? {
                return Ok(None);
            }
            let p = r / 2;
            for &u in self.core.sup[r].iter() {
                p_reach[p * props + u as usize / 2] = true;
            }
        }
        // Group property names into SCCs under p_reach
        let rank_of_bytes = props.saturating_mul(size_of::<usize>());
        self.mem.need(rank_of_bytes, s)?;
        let mut rank_of = vec![usize::MAX; props];
        let mut ranks = 0usize;
        for p in 0..props {
            if !s.spend(1)? {
                return Ok(None);
            }
            if rank_of[p] != usize::MAX {
                continue;
            }
            if !s.spend(props - p)? {
                return Ok(None);
            }
            for q in p..props {
                if p_reach[p * props + q] && p_reach[q * props + p] {
                    rank_of[q] = ranks;
                }
            }
            ranks += 1;
        }
        drop(p_reach);
        self.mem.release(p_reach_bytes, s);

        // Directed edges of the strict partial order `≺` on ranks
        let mut prec_bytes = ranks.saturating_mul(size_of::<Vec<usize>>());
        self.mem.need(prec_bytes, s)?;
        let mut prec: Vec<Vec<usize>> = vec![Vec::new(); ranks];
        for r in 0..roles {
            if !s.spend(1 + self.sup[r].len())? {
                return Ok(None);
            }
            let a = rank_of[r / 2];
            for &u in self.core.sup[r].iter() {
                let b = rank_of[u as usize / 2];
                if a != b {
                    let add = 2 * size_of::<usize>();
                    self.mem.need(add, s)?;
                    prec_bytes = prec_bytes.saturating_add(add);
                    prec[a].push(b);
                }
            }
        }
        // Validate every chain against the 4 regular forms
        let mut reg_chains_bytes = 0usize;
        let mut reg_chains: Vec<(usize, u8, Vec<u32>, u32)> = Vec::new();
        for (w, r) in chains {
            if !s.spend(1 + w.len())? {
                return Ok(None);
            }
            let r = *r;
            let rr = rank_of[r as usize / 2];
            if w.len() == 2 && dir_equiv(&self.sup, w[0], r) && dir_equiv(&self.sup, w[1], r) {
                self.transitive[r as usize] = true;
                self.transitive[inv(r) as usize] = true;
                continue;
            }
            let (kind, sub_slice): (u8, &[u32]) = if dir_equiv(&self.sup, w[0], r)
                && w[1..].iter().all(|&x| rank_of[x as usize / 2] != rr)
            {
                (1, &w[1..])
            } else if dir_equiv(&self.sup, *w.last().unwrap(), r)
                && w[..w.len() - 1]
                    .iter()
                    .all(|&x| rank_of[x as usize / 2] != rr)
            {
                (2, &w[..w.len() - 1])
            } else if w.iter().all(|&x| rank_of[x as usize / 2] != rr) {
                (0, w.as_slice())
            } else {
                return Ok(None);
            };
            let prec_add = sub_slice.len().saturating_mul(2 * size_of::<usize>());
            let chain_add = size_of::<(usize, u8, Vec<u32>, u32)>()
                .saturating_add(sub_slice.len().saturating_mul(size_of::<u32>()));
            self.mem.need(prec_add.saturating_add(chain_add), s)?;
            prec_bytes = prec_bytes.saturating_add(prec_add);
            reg_chains_bytes = reg_chains_bytes.saturating_add(chain_add);
            for &x in sub_slice {
                prec[rank_of[x as usize / 2]].push(rr);
            }
            reg_chains.push((rr, kind, sub_slice.to_vec(), r));
        }
        // Topological sort of ranks (Kahn's algorithm)
        let topo_tmp_bytes = 2 * ranks.saturating_mul(size_of::<usize>());
        let order_bytes = ranks.saturating_mul(size_of::<usize>());
        self.mem
            .need(topo_tmp_bytes.saturating_add(order_bytes), s)?;
        let mut indeg = vec![0usize; ranks];
        for list in &mut prec {
            if !s.spend(1 + list.len())? {
                return Ok(None);
            }
            list.sort_unstable();
            list.dedup();
            for &b in list.iter() {
                indeg[b] += 1;
            }
        }
        let mut order: Vec<usize> = Vec::with_capacity(ranks);
        let mut q: Vec<usize> = (0..ranks).filter(|&i| indeg[i] == 0).collect();
        while let Some(u) = q.pop() {
            if !s.spend(1 + prec[u].len())? {
                return Ok(None);
            }
            order.push(u);
            for &v in &prec[u] {
                indeg[v] -= 1;
                if indeg[v] == 0 {
                    q.push(v);
                }
            }
        }
        drop((prec, indeg, q));
        self.mem
            .release(prec_bytes.saturating_add(topo_tmp_bytes), s);
        if order.len() != ranks {
            return Ok(None);
        }
        // Mark `has_chain[r]` for any role that has a non-trivial chain at or below it
        for &(_, _, _, r) in &reg_chains {
            if !s.spend(1 + self.sup[r as usize].len())? {
                return Ok(None);
            }
            let core = Arc::get_mut(&mut self.core).unwrap();
            for &u in core.sup[r as usize].iter() {
                core.has_chain[u as usize] = true;
            }
        }
        Ok(Some(PreparedChains {
            ranks,
            rank_of,
            reg_chains,
            order,
            tmp_bytes: rank_of_bytes
                .saturating_add(reg_chains_bytes)
                .saturating_add(order_bytes),
        }))
    }

    /// Builds ε-free NFAs only for the chained roles marked in `wanted` (and their
    /// non-simple chain dependencies). Returns `Ok(None)` when the automata exceed
    /// [`MAX_NFA_STATES`] or the work budget.
    fn finish_nfas(
        &mut self,
        prep: PreparedChains,
        wanted: &[bool],
        s: &Scratch<'_>,
    ) -> Result<Option<()>, Error> {
        let PreparedChains {
            ranks,
            rank_of,
            reg_chains,
            order,
            tmp_bytes: prep_bytes,
        } = prep;
        if !wanted.iter().any(|&w| w) {
            self.mem.release(prep_bytes, s);
            return Ok(Some(()));
        }
        let roles = self.sup.len();
        let dir_equiv = |sup: &[Box<[u32]>], a: u32, b: u32| -> bool {
            sup[a as usize].binary_search(&b).is_ok() && sup[b as usize].binary_search(&a).is_ok()
        };
        // Mark non-simple roles (transitive or chained, closed upward) so that a chain
        // component with a transitive or chained sub-property also builds a sub-automaton.
        let needed_bytes = 2 * roles;
        let group_bytes = ranks
            .saturating_mul(2 * size_of::<Vec<u32>>())
            .saturating_add(roles.saturating_mul(size_of::<u32>()))
            .saturating_add(reg_chains.len().saturating_mul(size_of::<usize>()));
        self.mem.need(needed_bytes.saturating_add(group_bytes), s)?;
        let mut non_simple = vec![false; roles];
        for r in 0..roles {
            if !s.spend(1)? {
                return Ok(None);
            }
            if self.transitive[r] || self.has_chain[r] {
                if !s.spend(self.sup[r].len())? {
                    return Ok(None);
                }
                for &up in self.core.sup[r].iter() {
                    non_simple[up as usize] = true;
                }
            }
        }
        let mut roles_in_rank: Vec<Vec<u32>> = vec![Vec::new(); ranks];
        for r in 0..roles as u32 {
            roles_in_rank[rank_of[r as usize / 2]].push(r);
        }
        let mut chains_in_rank: Vec<Vec<usize>> = vec![Vec::new(); ranks];
        for (idx, &(rr, ..)) in reg_chains.iter().enumerate() {
            chains_in_rank[rr].push(idx);
        }
        // Collect roles that need an ε-NFA (only `wanted` chained roles + non-simple deps),
        // propagating to a fixed point across chains, subroles, and equivalences.
        let mut needed = wanted.to_vec();
        let mut sub_edges = 0usize;
        for (r, &is_ns) in non_simple.iter().enumerate() {
            if !s.spend(1)? {
                return Ok(None);
            }
            if is_ns {
                sub_edges = sub_edges.saturating_add(self.sup[r].len());
            }
        }
        let bfs_bytes = roles
            .saturating_mul(
                size_of::<Vec<u32>>()
                    + size_of::<Vec<usize>>()
                    + size_of::<u32>()
                    + 2 * size_of::<usize>(),
            )
            .saturating_add(sub_edges.saturating_mul(size_of::<u32>()))
            .saturating_add(reg_chains.len().saturating_mul(size_of::<usize>()));
        self.mem.need(bfs_bytes, s)?;
        let mut sub_deg = vec![0usize; roles];
        for (sub, &is_ns) in non_simple.iter().enumerate() {
            if is_ns {
                if !s.spend(1 + self.sup[sub].len())? {
                    return Ok(None);
                }
                for &u in self.core.sup[sub].iter() {
                    sub_deg[u as usize] += 1;
                }
            }
        }
        if !s.spend(1 + reg_chains.len())? {
            return Ok(None);
        }
        let mut chain_deg = vec![0usize; roles];
        for &(_, _, _, r) in &reg_chains {
            chain_deg[r as usize] += 1;
        }
        let mut sub_of: Vec<Vec<u32>> = sub_deg.into_iter().map(Vec::with_capacity).collect();
        for (sub, &is_ns) in non_simple.iter().enumerate() {
            if is_ns {
                if !s.spend(1 + self.sup[sub].len())? {
                    return Ok(None);
                }
                for &u in self.core.sup[sub].iter() {
                    sub_of[u as usize].push(sub as u32);
                }
            }
        }
        if !s.spend(1 + reg_chains.len())? {
            return Ok(None);
        }
        let mut chains_by_rhs: Vec<Vec<usize>> =
            chain_deg.into_iter().map(Vec::with_capacity).collect();
        for (idx, &(_, _, _, r)) in reg_chains.iter().enumerate() {
            chains_by_rhs[r as usize].push(idx);
        }
        let mut worklist: Vec<u32> = Vec::with_capacity(roles);
        for (r, &is_needed) in needed.iter().enumerate() {
            if is_needed {
                worklist.push(r as u32);
            }
        }
        while let Some(u) = worklist.pop() {
            let uu = u as usize;
            if !s.spend(1 + sub_of[uu].len() + chains_by_rhs[uu].len())? {
                return Ok(None);
            }
            for &sub in &sub_of[uu] {
                if non_simple[sub as usize] && !needed[sub as usize] {
                    needed[sub as usize] = true;
                    worklist.push(sub);
                }
            }
            for &ci in &chains_by_rhs[uu] {
                let (_, _, sub, _) = &reg_chains[ci];
                if !s.spend(sub.len())? {
                    return Ok(None);
                }
                for &w in sub {
                    if non_simple[w as usize] && !needed[w as usize] {
                        needed[w as usize] = true;
                        worklist.push(w);
                    }
                }
            }
        }
        drop((sub_of, chains_by_rhs, worklist));
        self.mem.release(bfs_bytes, s);
        // Build ε-NFAs in topological order of ranks
        let sub_auto_bytes = roles.saturating_mul(size_of::<Option<(usize, usize)>>());
        self.mem.need(sub_auto_bytes, s)?;
        let mut build_tmp_bytes = prep_bytes
            .saturating_add(needed_bytes)
            .saturating_add(group_bytes)
            .saturating_add(sub_auto_bytes);
        let mut eps: Vec<Vec<usize>> = Vec::new();
        let mut trans: Vec<Vec<(u32, usize)>> = Vec::new();
        let mut sub_auto: Vec<Option<(usize, usize)>> = vec![None; roles];
        let new_state = |eps: &mut Vec<Vec<usize>>,
                         trans: &mut Vec<Vec<(u32, usize)>>,
                         mem: &mut Reserve,
                         tmp: &mut usize,
                         s: &Scratch<'_>|
         -> Result<Option<usize>, Error> {
            if eps.len() >= MAX_NFA_STATES {
                return Ok(None);
            }
            let add = 2 * (size_of::<Vec<usize>>() + size_of::<Vec<(u32, usize)>>());
            mem.need(add, s)?;
            *tmp = tmp.saturating_add(add);
            let id = eps.len();
            eps.push(Vec::new());
            trans.push(Vec::new());
            Ok(Some(id))
        };
        let copy_sub = |eps: &mut Vec<Vec<usize>>,
                        trans: &mut Vec<Vec<(u32, usize)>>,
                        lo: usize,
                        hi: usize,
                        from: usize,
                        to: usize,
                        mem: &mut Reserve,
                        tmp: &mut usize,
                        s: &Scratch<'_>|
         -> Result<Option<()>, Error> {
            let count = hi - lo;
            if eps.len() + count > MAX_NFA_STATES {
                return Ok(None);
            }
            let mut edges_e = 2usize;
            let mut edges_t = 0usize;
            for st in lo..hi {
                edges_e = edges_e.saturating_add(eps[st].len());
                edges_t = edges_t.saturating_add(trans[st].len());
            }
            if !s.spend(count.saturating_add(edges_e).saturating_add(edges_t))? {
                return Ok(None);
            }
            let add = count
                .saturating_mul(2 * (size_of::<Vec<usize>>() + size_of::<Vec<(u32, usize)>>()))
                .saturating_add(edges_e.saturating_mul(2 * size_of::<usize>()))
                .saturating_add(edges_t.saturating_mul(2 * size_of::<(u32, usize)>()));
            mem.need(add, s)?;
            *tmp = tmp.saturating_add(add);
            let base = eps.len();
            for st in lo..hi {
                let e: Vec<usize> = eps[st].iter().map(|&t| base + (t - lo)).collect();
                let t: Vec<(u32, usize)> = trans[st]
                    .iter()
                    .map(|&(r, dst)| (r, base + (dst - lo)))
                    .collect();
                eps.push(e);
                trans.push(t);
            }
            eps[from].push(base);
            eps[base + 1].push(to);
            Ok(Some(()))
        };
        // Group roles of each rank into directed SCCs
        let mut dir_sccs: Vec<Vec<u32>> = Vec::new();
        for &rank in &order {
            let in_rank = &roles_in_rank[rank];
            if !s.spend(1 + in_rank.len())? {
                return Ok(None);
            }
            let mut used = vec![false; in_rank.len()];
            for i in 0..in_rank.len() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if used[i] {
                    continue;
                }
                if !s.spend(in_rank.len() - i)? {
                    return Ok(None);
                }
                let mut d = Vec::new();
                for j in i..in_rank.len() {
                    if !used[j] && dir_equiv(&self.sup, in_rank[i], in_rank[j]) {
                        used[j] = true;
                        d.push(in_rank[j]);
                    }
                }
                if !d.iter().any(|&r| needed[r as usize]) {
                    continue;
                }
                let Some(s_d) =
                    new_state(&mut eps, &mut trans, &mut self.mem, &mut build_tmp_bytes, s)?
                else {
                    return Ok(None);
                };
                let Some(f_d) =
                    new_state(&mut eps, &mut trans, &mut self.mem, &mut build_tmp_bytes, s)?
                else {
                    return Ok(None);
                };
                let add = d
                    .len()
                    .saturating_mul(2 * size_of::<(u32, usize)>())
                    .saturating_add(2 * size_of::<usize>());
                self.mem.need(add, s)?;
                build_tmp_bytes = build_tmp_bytes.saturating_add(add);
                for &r in &d {
                    trans[s_d].push((r, f_d));
                }
                if d.iter().any(|&r| self.transitive[r as usize]) {
                    eps[f_d].push(s_d);
                }
                // Embed sub-automata of strict subroles (already built in earlier ranks)
                let rep = d[0];
                for sub in 0..roles as u32 {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if !d.contains(&sub)
                        && self.sup[sub as usize].binary_search(&rep).is_ok()
                        && let Some((lo, hi)) = sub_auto[sub as usize]
                        && copy_sub(
                            &mut eps,
                            &mut trans,
                            lo,
                            hi,
                            s_d,
                            f_d,
                            &mut self.mem,
                            &mut build_tmp_bytes,
                            s,
                        )?
                        .is_none()
                    {
                        return Ok(None);
                    }
                }
                // Embed chains whose RHS is in `d`
                for &ci in &chains_in_rank[rank] {
                    let &(_, kind, ref seq, r) = &reg_chains[ci];
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if !d.contains(&r) {
                        continue;
                    }
                    let (start, end) = match kind {
                        1 => (f_d, f_d),
                        2 => (s_d, s_d),
                        _ => (s_d, f_d),
                    };
                    let mut cur = start;
                    for (idx, &w) in seq.iter().enumerate() {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        let next = if idx + 1 == seq.len() {
                            end
                        } else {
                            let Some(st) = new_state(
                                &mut eps,
                                &mut trans,
                                &mut self.mem,
                                &mut build_tmp_bytes,
                                s,
                            )?
                            else {
                                return Ok(None);
                            };
                            st
                        };
                        if let Some((lo, hi)) = sub_auto[w as usize] {
                            if copy_sub(
                                &mut eps,
                                &mut trans,
                                lo,
                                hi,
                                cur,
                                next,
                                &mut self.mem,
                                &mut build_tmp_bytes,
                                s,
                            )?
                            .is_none()
                            {
                                return Ok(None);
                            }
                        } else {
                            let edge_add = 2 * size_of::<(u32, usize)>();
                            self.mem.need(edge_add, s)?;
                            build_tmp_bytes = build_tmp_bytes.saturating_add(edge_add);
                            trans[cur].push((w, next));
                        }
                        cur = next;
                    }
                }
                let hi = eps.len();
                for &r in &d {
                    sub_auto[r as usize] = Some((s_d, hi));
                }
                if d.iter().any(|&r| wanted[r as usize]) {
                    let d_add = size_of::<Vec<u32>>().saturating_add(d.len() * size_of::<u32>());
                    self.mem.need(d_add, s)?;
                    build_tmp_bytes = build_tmp_bytes.saturating_add(d_add);
                    dir_sccs.push(d);
                }
            }
        }
        // ε-elimination for every directed SCC with `has_chain`
        for d in dir_sccs {
            let Some((lo, hi)) = sub_auto[d[0] as usize] else {
                continue;
            };
            let accept_state = lo + 1;
            let local_n = hi - lo;
            // ε-closure of each state in `lo..hi`
            let mut elim_bytes =
                local_n.saturating_mul(size_of::<Vec<usize>>() + 1 + size_of::<usize>());
            self.mem.need(elim_bytes, s)?;
            let mut closures: Vec<Vec<usize>> = vec![Vec::new(); local_n];
            for i in 0..local_n {
                if !s.spend(1)? {
                    return Ok(None);
                }
                let mut vis = vec![false; local_n];
                let mut st = vec![lo + i];
                vis[i] = true;
                let mut cl = Vec::new();
                while let Some(u) = st.pop() {
                    if !s.spend(1 + eps[u].len())? {
                        return Ok(None);
                    }
                    if cl.len() == cl.capacity() {
                        let grow = cl.capacity().max(4).saturating_mul(size_of::<usize>());
                        self.mem.need(grow, s)?;
                        elim_bytes = elim_bytes.saturating_add(grow);
                    }
                    cl.push(u);
                    for &v in &eps[u] {
                        if (lo..hi).contains(&v) && !vis[v - lo] {
                            vis[v - lo] = true;
                            st.push(v);
                        }
                    }
                }
                cl.sort_unstable();
                closures[i] = cl;
            }
            // BFS reachable states from `lo` (deduping identical ε-closures)
            let mut id_of: HashMap<Vec<usize>, u32> = HashMap::new();
            let mut work: Vec<(Vec<usize>, u32)> = Vec::new();
            let start_id = self.nfa_accept.len() as u32;
            if start_id as usize >= MAX_NFA_STATES {
                return Ok(None);
            }
            let start_entry = 2 * (size_of::<Vec<usize>>() + size_of::<u32>())
                + size_of::<(Vec<usize>, u32)>()
                + 2 * closures[0].len().saturating_mul(size_of::<usize>());
            self.mem.need(start_entry, s)?;
            elim_bytes = elim_bytes.saturating_add(start_entry);
            let start_cl = closures[0].clone();
            self.mem
                .need(size_of::<bool>() + 2 * size_of::<Box<[(u32, u32)]>>(), s)?;
            self.nfa_accept
                .push(start_cl.binary_search(&accept_state).is_ok());
            self.nfa_trans.push(Box::default());
            id_of.insert(start_cl.clone(), start_id);
            work.push((start_cl, start_id));
            let mut head = 0usize;
            while head < work.len() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                let cl = std::mem::take(&mut work[head].0);
                let cur_id = work[head].1;
                head += 1;
                let mut out: Vec<(u32, u32)> = Vec::new();
                let mut out_tmp = 0usize;
                for &u in &cl {
                    if !s.spend(1 + trans[u].len())? {
                        return Ok(None);
                    }
                    for &(role, dst) in &trans[u] {
                        if !(lo..hi).contains(&dst) {
                            continue;
                        }
                        let dst_cl = &closures[dst - lo];
                        let dst_id = if let Some(&id) = id_of.get(dst_cl) {
                            id
                        } else {
                            let id = self.nfa_accept.len() as u32;
                            if id as usize >= MAX_NFA_STATES {
                                return Ok(None);
                            }
                            let entry_bytes = 2 * (size_of::<Vec<usize>>() + size_of::<u32>())
                                + size_of::<(Vec<usize>, u32)>()
                                + 2 * dst_cl.len().saturating_mul(size_of::<usize>());
                            self.mem.need(entry_bytes, s)?;
                            elim_bytes = elim_bytes.saturating_add(entry_bytes);
                            self.mem
                                .need(size_of::<bool>() + 2 * size_of::<Box<[(u32, u32)]>>(), s)?;
                            self.nfa_accept
                                .push(dst_cl.binary_search(&accept_state).is_ok());
                            self.nfa_trans.push(Box::default());
                            id_of.insert(dst_cl.clone(), id);
                            work.push((dst_cl.clone(), id));
                            id
                        };
                        if out.len() == out.capacity() {
                            let grow = out
                                .capacity()
                                .max(4)
                                .saturating_mul(size_of::<(u32, u32)>());
                            self.mem.need(grow, s)?;
                            out_tmp = out_tmp.saturating_add(grow);
                        }
                        out.push((role, dst_id));
                    }
                }
                out.sort_unstable();
                out.dedup();
                self.mem.need(2 * out.len() * size_of::<(u32, u32)>(), s)?;
                self.nfa_trans[cur_id as usize] = out.into();
                self.mem.release(out_tmp, s);
            }
            drop((closures, id_of, work));
            self.mem.release(elim_bytes, s);
            for r in d {
                self.nfa_start[r as usize] = start_id;
            }
        }
        drop((
            eps,
            trans,
            sub_auto,
            roles_in_rank,
            chains_in_rank,
            rank_of,
            reg_chains,
            order,
            non_simple,
            needed,
        ));
        self.mem.release(build_tmp_bytes, s);
        Ok(Some(()))
    }

    fn disjoint(&mut self, cs: &[C], s: &Scratch<'_>) -> Result<Option<()>, Error> {
        if cs.len() <= PAIRWISE_DISJOINT {
            for (i, a) in cs.iter().enumerate() {
                for b in &cs[i + 1..] {
                    let both =
                        C::ObjectIntersectionOf([a.clone(), b.clone()].into_iter().collect());
                    // one expression twice is disjoint with itself, so it is empty
                    let both = if a == b { a.clone() } else { both };
                    if self.include(&both, &nothing(), s)?.is_none() {
                        return Ok(None);
                    }
                }
            }
            return Ok(Some(()));
        }
        // Linear-space disjoint group for wide `DisjointClasses` axioms
        let mut top_count = 0usize;
        let mut group_atoms: Vec<u32> = Vec::with_capacity(cs.len());
        for c in cs {
            let mut left = EXPR_NODES;
            let Some(con) = self.concept(c, &mut left, s)? else {
                return Ok(None);
            };
            if !s.spend(1 + EXPR_NODES - left)? {
                return Ok(None);
            }
            match self.cons[con as usize] {
                Con::Bot => {}
                Con::Top => top_count += 1,
                Con::Atom(a) => group_atoms.push(a),
                _ => {
                    let aux = self.fresh_aux_atom(s)?;
                    let aux_con = self.intern(Con::Atom(aux), s)?;
                    let not = self.not(con, s)?;
                    let mut budget = READINGS;
                    if self.clause(vec![not, aux_con], &mut budget, s)?.is_none() {
                        return Ok(None);
                    }
                    group_atoms.push(aux);
                }
            }
        }
        if top_count >= 2 {
            self.mem.need(3 * size_of::<u32>(), s)?;
            self.global.push(BOT);
            return Ok(Some(()));
        }
        if top_count == 1 {
            for a in group_atoms {
                self.mem.need(3 * size_of::<u32>(), s)?;
                self.unfold[a as usize].push(BOT);
            }
            return Ok(Some(()));
        }
        group_atoms.sort_unstable();
        for w in group_atoms.windows(2) {
            if w[0] == w[1] {
                self.mem.need(3 * size_of::<u32>(), s)?;
                self.unfold[w[0] as usize].push(BOT);
            }
        }
        group_atoms.dedup();
        if group_atoms.len() >= 2 {
            let gid = self.next_disj_group;
            self.next_disj_group += 1;
            self.mem.need(3 * group_atoms.len() * size_of::<u32>(), s)?;
            for a in group_atoms {
                self.atom_disj_groups[a as usize].push(gid);
            }
        }
        Ok(Some(()))
    }
}

/// What a test holds, reserved from the caller's meter before it grows.
/// Automatically releases its reservation when dropped so early error returns never leak.
struct Ledger<'m> {
    meter: &'m Meter<'m>,
    /// the bytes of the nodes that are alive, which each node adds and takes away
    nodes: Rc<Cell<usize>>,
    /// the bytes of the queues, the saved states, the choices and the dependency sets
    other: usize,
    reserved: usize,
    /// the bytes that [`Leased`] buffers were charged for, summed over their growth
    #[cfg(test)]
    leased: Cell<usize>,
}

impl<'m> Ledger<'m> {
    fn new(meter: &'m Meter<'m>) -> Self {
        Ledger {
            meter,
            nodes: Rc::new(Cell::new(0)),
            other: 0,
            reserved: 0,
            #[cfg(test)]
            leased: Cell::new(0),
        }
    }

    /// Makes room for `bytes` more.
    fn room(&mut self, bytes: usize, s: &Scratch<'_>) -> Result<(), Error> {
        let need = self
            .nodes
            .get()
            .saturating_add(self.other)
            .saturating_add(bytes);
        if need > self.reserved {
            let more = (need - self.reserved).max(CHUNK).max(self.reserved / 4);
            s.grow(more)?;
            self.reserved += more;
        }
        Ok(())
    }

    /// Reserves `bytes` that [`Ledger::give`] gives back.
    fn take(&mut self, bytes: usize, s: &Scratch<'_>) -> Result<(), Error> {
        self.room(bytes, s)?;
        self.other += bytes;
        Ok(())
    }

    fn give(&mut self, bytes: usize) {
        self.other = self.other.saturating_sub(bytes);
    }

    /// Reserves `bytes` and adds them to the RAII-tracked live counter (`nodes`).
    fn track_live(&mut self, bytes: usize, s: &Scratch<'_>) -> Result<Rc<Cell<usize>>, Error> {
        self.room(bytes, s)?;
        self.nodes.set(self.nodes.get().saturating_add(bytes));
        Ok(Rc::clone(&self.nodes))
    }

    /// Moves `transferred` already-admitted `other` bytes into the RAII-tracked live counter
    /// (`nodes`) and reserves any additional `total_bytes.saturating_sub(transferred)` bytes,
    /// keeping live credit continuous without double-charging.
    fn transfer_to_live(
        &mut self,
        total_bytes: usize,
        transferred: usize,
        s: &Scratch<'_>,
    ) -> Result<Rc<Cell<usize>>, Error> {
        let extra = total_bytes.saturating_sub(transferred);
        self.room(extra, s)?;
        self.other = self.other.saturating_sub(transferred);
        self.nodes.set(self.nodes.get().saturating_add(total_bytes));
        Ok(Rc::clone(&self.nodes))
    }
}

/// A temporary buffer. Its capacity stays a live debit on the search's ledger until the
/// buffer drops, and a full buffer that moves is debited for both allocations.
struct Leased<T> {
    vec: Vec<T>,
    bytes: usize,
    live: Rc<Cell<usize>>,
}

impl<T> Leased<T> {
    fn new(mem: &Ledger<'_>) -> Self {
        Leased {
            vec: Vec::new(),
            bytes: 0,
            live: Rc::clone(&mem.nodes),
        }
    }

    fn reserve(&mut self, more: usize, mem: &mut Ledger<'_>, s: &Scratch<'_>) -> Result<(), Error> {
        let need = self.vec.len().saturating_add(more);
        if need <= self.vec.capacity() {
            return Ok(());
        }
        let bytes = need.saturating_mul(size_of::<T>());
        mem.room(bytes, s)?;
        self.live.set(self.live.get() + bytes);
        self.vec.reserve_exact(need - self.vec.len());
        self.live.set(self.live.get() - self.bytes);
        self.bytes = bytes;
        #[cfg(test)]
        mem.leased.set(mem.leased.get() + bytes);
        Ok(())
    }

    fn push(&mut self, x: T, mem: &mut Ledger<'_>, s: &Scratch<'_>) -> Result<(), Error> {
        if self.vec.len() == self.vec.capacity() {
            self.reserve(self.vec.capacity().max(4), mem, s)?;
        }
        self.vec.push(x);
        Ok(())
    }

    /// A copy of `xs`, whose buffer is admitted first.
    fn of(xs: &[T], mem: &mut Ledger<'_>, s: &Scratch<'_>) -> Result<Self, Error>
    where
        T: Copy,
    {
        let mut out = Self::new(mem);
        out.reserve(xs.len(), mem, s)?;
        out.vec.extend_from_slice(xs);
        Ok(out)
    }

    /// The buffer with its debit, which passes to the caller through [`Ledger::give`].
    fn into_parts(mut self, mem: &mut Ledger<'_>) -> (Vec<T>, usize) {
        let bytes = std::mem::take(&mut self.bytes);
        self.live.set(self.live.get() - bytes);
        mem.other += bytes;
        (std::mem::take(&mut self.vec), bytes)
    }
}

impl<T> std::ops::Deref for Leased<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.vec
    }
}

impl<T> Drop for Leased<T> {
    fn drop(&mut self) {
        // The buffer goes first, so its bytes are never free while it lives.
        self.vec = Vec::new();
        self.live.set(self.live.get().saturating_sub(self.bytes));
    }
}

impl Drop for Ledger<'_> {
    fn drop(&mut self) {
        if self.reserved > 0 {
            self.meter.free(self.reserved);
            self.reserved = 0;
        }
    }
}

/// The dependency sets of one test: each a sorted list of the choices it depends on.
struct Deps {
    sets: Vec<Box<[u32]>>,
    index: HashMap<Box<[u32]>, u32>,
    unions: HashMap<(u32, u32), u32>,
}

impl Deps {
    fn new() -> Self {
        let mut index = HashMap::new();
        index.insert(Box::default(), 0);
        Deps {
            sets: vec![Box::default()],
            index,
            unions: HashMap::new(),
        }
    }

    fn intern(&mut self, set: &[u32], mem: &mut Ledger<'_>, s: &Scratch<'_>) -> Result<u32, Error> {
        if let Some(&at) = self.index.get(set) {
            return Ok(at);
        }
        mem.take(
            2 * set.len() * size_of::<u32>() + size_of::<[usize; 8]>(),
            s,
        )?;
        let at = self.sets.len() as u32;
        let set: Box<[u32]> = set.into();
        self.sets.push(set.clone());
        self.index.insert(set, at);
        Ok(at)
    }

    fn union(
        &mut self,
        a: u32,
        b: u32,
        mem: &mut Ledger<'_>,
        s: &Scratch<'_>,
    ) -> Result<u32, Error> {
        if a == b || b == 0 {
            return Ok(a);
        }
        if a == 0 {
            return Ok(b);
        }
        let key = (a.min(b), a.max(b));
        if let Some(&at) = self.unions.get(&key) {
            return Ok(at);
        }
        let (x, y) = (&self.sets[a as usize], &self.sets[b as usize]);
        let mut out = Leased::new(mem);
        out.reserve(x.len() + y.len(), mem, s)?;
        let (mut i, mut j) = (0, 0);
        while i < x.len() || j < y.len() {
            let next = match (x.get(i), y.get(j)) {
                (Some(&p), Some(&q)) if p == q => {
                    i += 1;
                    j += 1;
                    p
                }
                (Some(&p), Some(&q)) if p < q => {
                    i += 1;
                    p
                }
                (Some(_), Some(&q)) => {
                    j += 1;
                    q
                }
                (Some(&p), None) => {
                    i += 1;
                    p
                }
                (None, Some(&q)) => {
                    j += 1;
                    q
                }
                (None, None) => break,
            };
            out.vec.push(next);
        }
        let at = self.intern(&out, mem, s)?;
        mem.take(6 * size_of::<u32>(), s)?;
        self.unions.insert(key, at);
        Ok(at)
    }

    fn with(
        &mut self,
        a: u32,
        level: u32,
        mem: &mut Ledger<'_>,
        s: &Scratch<'_>,
    ) -> Result<u32, Error> {
        let one = self.intern(&[level], mem, s)?;
        self.union(a, one, mem, s)
    }

    fn without(
        &mut self,
        a: u32,
        level: u32,
        mem: &mut Ledger<'_>,
        s: &Scratch<'_>,
    ) -> Result<u32, Error> {
        let from = &self.sets[a as usize];
        let mut set = Leased::new(mem);
        set.reserve(from.len(), mem, s)?;
        set.vec.extend(from.iter().copied().filter(|&l| l != level));
        self.intern(&set, mem, s)
    }

    fn latest(&self, a: u32) -> Option<u32> {
        self.sets[a as usize].last().copied()
    }
}

fn shares_sorted_polled(a: &[u32], b: &[u32], s: &Scratch<'_>) -> Result<bool, ScanStop> {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        s.scan_step()?;
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Equal => return Ok(true),
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    Ok(false)
}

/// Whether two lists are as long and `same` holds for each pair of their entries.
fn agree<T>(
    a: &[T],
    b: &[T],
    same: impl Fn(&T, &T) -> bool,
    s: &Scratch<'_>,
) -> Result<bool, ScanStop> {
    if a.len() != b.len() {
        return Ok(false);
    }
    for (p, q) in a.iter().zip(b) {
        s.scan_step()?;
        if !same(p, q) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn shares_sorted(a: &[u32], b: &[u32]) -> bool {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Equal => return true,
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    false
}

fn mix_pair(a: u32, b: u32) -> u64 {
    mix(a).wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ mix(b)
}

/// Canonical semantic region key (independent of local `CountInterface` indices and multiplicity).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct SemanticRegionKey {
    /// Sorted upward-closed forward KB role IDs.
    roles: Box<[u32]>,
    /// Sorted canonical KB concept IDs decided positively.
    pos: Box<[u32]>,
    /// Sorted canonical KB concept IDs decided negatively.
    neg: Box<[u32]>,
}

impl SemanticRegionKey {
    fn from_region(interface: &CountInterface, rk: &RegionKey) -> Self {
        let mut roles: Vec<u32> = rk.roles.iter_ones().map(|i| interface.roles[i]).collect();
        roles.sort_unstable();
        let mut pos: Vec<u32> = rk
            .positive
            .iter_ones()
            .map(|i| interface.preds[i])
            .collect();
        pos.sort_unstable();
        let mut neg: Vec<u32> = rk
            .negative
            .iter_ones()
            .map(|i| interface.preds[i])
            .collect();
        neg.sort_unstable();
        Self {
            roles: roles.into_boxed_slice(),
            pos: pos.into_boxed_slice(),
            neg: neg.into_boxed_slice(),
        }
    }

    fn heap_bytes(&self) -> usize {
        self.roles
            .len()
            .saturating_add(self.pos.len())
            .saturating_add(self.neg.len())
            .saturating_mul(size_of::<u32>())
    }
}

/// Incoming counted-proxy edge metadata attached to an anonymous proxy child node.
#[derive(Clone, Debug)]
struct ProxyEdge {
    /// Source (parent) node ID owning this proxy child.
    owner: u32,
    /// Connected role component ID in `Kb::counted.role_components`.
    comp: u32,
    /// Semantic region signature of this proxy column.
    region: SemanticRegionKey,
    /// Symbolic multiplicity `x_sigma >= 1` (never allocated or multiplied down subtrees).
    multiplicity: u128,
    /// Dependency set justifying this proxy child's existence.
    existence_dep: u32,
}

/// Resolved named anchor slot on a source node for a counted role component.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AnchorSlot {
    /// Representative node ID (`rep(nom_node[..])`) of this distinct anchor.
    rep: u32,
    /// Sorted forward KB role IDs required by existing links on `(source -> rep)`.
    required_roles: Box<[u32]>,
    /// Sorted upward-closed forward KB role IDs chosen on `(source -> rep)`.
    chosen_roles: Box<[u32]>,
    /// Sorted `(canonical_concept_id, positive)` interface valuation on `rep`.
    interface_type: Box<[(u32, bool)]>,
    /// Dependency set justifying this anchor slot.
    dep: u32,
}

impl AnchorSlot {
    fn heap_bytes(&self) -> usize {
        self.required_roles
            .len()
            .saturating_add(self.chosen_roles.len())
            .saturating_mul(size_of::<u32>())
            .saturating_add(
                self.interface_type
                    .len()
                    .saturating_mul(size_of::<(u32, bool)>()),
            )
    }
}

/// Shared counted-proxy solver payload (`CountInterface`, enumerated columns, and ILP solution)
/// whose `Ledger` byte charge stays live from solver handoff until the final `Rc` drops.
#[derive(Debug)]
struct SharedCountPlanData {
    interface: CountInterface,
    columns: Box<[RegionKey]>,
    counts: Box<[u128]>,
    bytes: usize,
    live: Rc<Cell<usize>>,
}

impl Drop for SharedCountPlanData {
    fn drop(&mut self) {
        self.live.set(self.live.get().saturating_sub(self.bytes));
    }
}

/// Shared support-cut semantic keys owned by [`Alt::CountSupportCut`] alternatives, tracking
/// their `Ledger` byte charge until the final `Rc` drops.
#[derive(Debug)]
struct TrackedSupportKeys {
    keys: Box<[SemanticRegionKey]>,
    bytes: usize,
    live: Rc<Cell<usize>>,
}

impl Drop for TrackedSupportKeys {
    fn drop(&mut self) {
        self.live.set(self.live.get().saturating_sub(self.bytes));
    }
}

/// Active counted-proxy plan installed on a source node for one connected role component.
#[derive(Debug)]
struct CountPlanState {
    comp: u32,
    shared: Rc<SharedCountPlanData>,
    /// Active support: `(column_idx, proxy_child_node_id)` for each column with `counts[col] >= 1`.
    children: Vec<(usize, u32)>,
    anchor_slots: Vec<AnchorSlot>,
    enum_complete: bool,
    interface_sig: u64,
    bytes: usize,
    live: Rc<Cell<usize>>,
}

impl Drop for CountPlanState {
    fn drop(&mut self) {
        self.live.set(self.live.get().saturating_sub(self.bytes));
    }
}

/// Payload carried by [`Alt::InstallCountPlan`].
#[derive(Debug)]
struct PendingCountPlan {
    shared: Rc<SharedCountPlanData>,
    anchor_slots: Vec<AnchorSlot>,
    enum_complete: bool,
    interface_sig: u64,
    bytes: usize,
    live: Rc<Cell<usize>>,
}

impl Drop for PendingCountPlan {
    fn drop(&mut self) {
        self.live.set(self.live.get().saturating_sub(self.bytes));
    }
}

/// Blocking status of a completion-graph node, recording the actual blocker ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockState {
    Unblocked,
    Direct(u32),
    Indirect(u32),
}

/// Runtime state for counted-proxy solving, stored inside [`State`] so existing `Search`
/// constructors inherit `Default`.
#[derive(Clone, Default)]
struct CountRuntime {
    /// Pending `(source_node, comp_id)` pairs needing counted-proxy resolution.
    dirty: Vec<(u32, u32)>,
    /// Undo trail for `dirty`.
    dirty_trail: Vec<VecUndo<(u32, u32)>>,
    /// Whether any live obligation was discharged by blocking in this run.
    used_blocking: bool,
    /// Monotonic counter incremented on any mutation of a nominal node.
    nom_mutations: u64,
    /// Node where the most recent clash originated (for sound single-column cut learning).
    last_clash_node: Option<u32>,
    /// Prioritized nominal hints `(source, comp, ind_id)` when a proxy derived `Nom(ind_id)`.
    nom_hints: Vec<(u32, u32, u32)>,
    /// Region-enumeration and ILP budgets for counted-proxy solving.
    budget: CountBudget,
}

/// Bridges `dl_card` region enumeration and ILP solving into the tableau's `Ledger`,
/// shared `work` counter, and `Scratch::limits`.
struct CountSolveHooks<'m, 's, 'a, 'w> {
    mem: &'m mut Ledger<'a>,
    s: &'s Scratch<'a>,
    work: &'w mut usize,
    held: usize,
    err: Option<Error>,
    work_exhausted: bool,
}

impl<'m, 's, 'a, 'w> CountSolveHooks<'m, 's, 'a, 'w> {
    fn new(mem: &'m mut Ledger<'a>, s: &'s Scratch<'a>, work: &'w mut usize) -> Self {
        Self {
            mem,
            s,
            work,
            held: 0,
            err: None,
            work_exhausted: false,
        }
    }

    /// Transfers `bytes` of still-held credit from the solver tracker to the caller's
    /// `Ledger` ownership without releasing it.
    fn transfer_retained(&mut self, bytes: usize) -> usize {
        let taken = bytes.min(self.held);
        self.held -= taken;
        taken
    }
}

impl SolveHooks for CountSolveHooks<'_, '_, '_, '_> {
    fn grow(&mut self, bytes: usize) -> bool {
        if self.err.is_some() || self.work_exhausted {
            return false;
        }
        match self.mem.take(bytes, self.s) {
            Ok(()) => {
                self.held = self.held.saturating_add(bytes);
                true
            }
            Err(e) => {
                self.err = Some(e);
                false
            }
        }
    }

    fn release(&mut self, bytes: usize) {
        let d = bytes.min(self.held);
        if d > 0 {
            self.held -= d;
            self.mem.give(d);
        }
    }

    fn poll_work(&mut self, units: usize) -> bool {
        if self.err.is_some() || self.work_exhausted {
            return true;
        }
        let u = units.max(1);
        if *self.work < u {
            *self.work = 0;
            self.work_exhausted = true;
            return true;
        }
        *self.work -= u;
        if let Err(e) = poll(self.s.limits) {
            self.err = Some(e);
            return true;
        }
        false
    }
}

impl Drop for CountSolveHooks<'_, '_, '_, '_> {
    fn drop(&mut self) {
        if self.held > 0 {
            let d = self.held;
            self.held = 0;
            self.mem.give(d);
        }
    }
}

/// A node of a completion graph. Trail entries share unmodified nodes with the current
/// state via `Rc`, and a node is copied on first mutation within each decision epoch.
struct Node {
    /// the parent for blockable tree nodes, or `u32::MAX` at the root / nominal nodes
    parent: u32,
    /// the properties of the edge from the parent with their dependencies, sorted
    up: Vec<(u32, u32)>,
    /// non-tree edges `(target, role, dep)` (to/from nominal nodes), sorted by `(target, role)`
    links: Vec<(u32, u32, u32)>,
    /// explicit self-loop properties on this node (beyond `kb.reflexive`), sorted
    self_roles: Vec<(u32, u32)>,
    /// the concepts with their dependencies, sorted
    label: Vec<(u32, u32)>,
    /// blockable tree children
    children: Vec<u32>,
    /// the nodes that this node differs from
    distinct: Vec<(u32, u32)>,
    /// disjoint-class groups hit on this node: `(group_id, atom_id, dep)`, sorted by `group_id`
    disj_hit: Vec<(u32, u32, u32)>,
    /// nominal IDs present in this node's label: `(ind_id, dep)`, sorted by `ind_id`
    noms: Vec<(u32, u32)>,
    /// active `IfAtom(atom_a, rest)` guards on this node: `(atom_a, rest, dep)`, sorted
    guards: Vec<(u32, u32, u32)>,
    /// active `IfSome(role, atom_b, rest)` guards on this node: `(role, atom_b, rest, dep)`, sorted
    some_guards: Vec<(u32, u32, u32, u32)>,
    /// incoming counted-proxy edge metadata when this node is an anonymous proxy child
    proxy: Option<ProxyEdge>,
    /// active counted-proxy plans owned by this source node, one per role component
    count_plans: Vec<Rc<CountPlanState>>,
    /// active counted column assumptions `(comp, interface_sig, region, assumption, dep)`
    count_assumptions: Vec<(u32, u64, SemanticRegionKey, ColumnAssumption, u32)>,
    /// forbidden candidate anchor edges `(comp, anchor_rep, role)` on this branch
    forbidden_anchor_edges: Vec<(u32, u32, u32)>,
    /// if merged into another node, the survivor node ID; otherwise `u32::MAX`
    merged_into: u32,
    /// nominal nesting level (0 for ABox individuals, >0 for NN-rule nominals)
    nom_level: u32,
    /// whether this node is a nominal node (never blocked)
    is_nominal: bool,
    /// whether a merge removed the node
    pruned: bool,
    /// the sum of the hashes of the label's concepts
    sig: u64,
    /// A clear bit rules out a concept. A hit still needs its exact label entry.
    label_bits: u64,
    /// the sum of the hashes of `Con::Atom(_)` concepts in `label` (for subset blocking)
    atoms_sig: u64,
    /// the sum of the hashes of `links` `(target, role)` pairs
    links_sig: u64,
    /// what the node holds, as the bytes reserved for it
    bytes: usize,
    /// the bytes of the nodes that are alive
    live: Rc<Cell<usize>>,
}

impl Clone for Node {
    fn clone(&self) -> Self {
        self.live.set(self.live.get() + self.bytes);
        Node {
            parent: self.parent,
            up: self.up.clone(),
            links: self.links.clone(),
            self_roles: self.self_roles.clone(),
            label: self.label.clone(),
            children: self.children.clone(),
            distinct: self.distinct.clone(),
            disj_hit: self.disj_hit.clone(),
            noms: self.noms.clone(),
            guards: self.guards.clone(),
            some_guards: self.some_guards.clone(),
            proxy: self.proxy.clone(),
            count_plans: self.count_plans.clone(),
            count_assumptions: self.count_assumptions.clone(),
            forbidden_anchor_edges: self.forbidden_anchor_edges.clone(),
            merged_into: self.merged_into,
            nom_level: self.nom_level,
            is_nominal: self.is_nominal,
            pruned: self.pruned,
            sig: self.sig,
            label_bits: self.label_bits,
            atoms_sig: self.atoms_sig,
            links_sig: self.links_sig,
            bytes: self.bytes,
            live: self.live.clone(),
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.live.set(self.live.get().saturating_sub(self.bytes));
    }
}

fn mix(c: u32) -> u64 {
    let x = (c as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^ (x >> 29)
}

#[derive(Clone, Copy)]
enum VecUndo<T> {
    Push,
    Pop(T),
    Set(usize, T),
}

#[derive(Default)]
struct State {
    nodes: Vec<Rc<Node>>,
    /// initial nominal node ID for each individual `0..kb.individuals.len()`
    nom_node: Vec<u32>,
    /// the test root node ID, or `u32::MAX` when none was created
    test_root: u32,
    /// the concepts whose rule has not run (empty at every choice point)
    agenda: Vec<(u32, u32)>,
    /// pending nominal identifications `(node, ind_id)` (empty at every choice point)
    o_queue: Vec<(u32, u32)>,
    /// the nodes whose data restrictions are checked again (empty at every choice point)
    data_dirty: Vec<u32>,
    /// nodes queued for deterministic at-most merges before branching (empty at choice points)
    dirty_det: Vec<u32>,
    /// the disjunctions that no disjunct was chosen for
    ors: Vec<(u32, u32)>,
    /// the nodes whose at-most restrictions are read again
    dirty: Vec<u32>,
    /// the at-least restrictions that may lack a successor (FIFO with tombstones)
    leasts: Vec<(u32, u32)>,
    /// first non-tombstone index in `leasts`
    leasts_head: usize,
    /// runtime state for counted-proxy mode
    count: CountRuntime,
    /// indices into `leasts` eligible for early pre-`Or` firing (root / depth-1 `Least(1, r, q)`)
    early_leasts: Vec<usize>,
    /// first live index in `early_leasts`
    early_leasts_head: usize,
}

/// Candidate returned by [`Search::nn_applicable`]: `(blockable_pred, edge_dep, existing_nominal_clique)`.
type NnCandidate = (u32, u32, Leased<(u32, u32)>);

#[derive(Clone)]
enum Alt {
    /// a concept for a node
    Add(u32, u32),
    /// merge victim into survivor
    Merge(u32, u32),
    /// NN-rule on nominal `x`: assert `≤m r.q` and create fresh nominals up to `m`
    NnRule(u32, u32, u32, u32),
    /// mark two anchors distinct
    Distinct(u32, u32, u32),
    /// add a candidate forward anchor edge `(source -> anchor, role)` in `comp`
    AddAnchorEdge(u32, u32, u32, u32),
    /// forbid adding `(source -> anchor, role)` in `comp` on this branch
    ForbidAnchorEdge(u32, u32, u32, u32),
    /// install a counted-proxy support plan on `(source, comp)`
    InstallCountPlan {
        source: u32,
        comp: u32,
        plan: Rc<PendingCountPlan>,
    },
    /// cut a counted support prefix `(P_1 ∧ ... ∧ P_{j-1} ∧ ¬P_j)` on `(source, comp)`
    CountSupportCut {
        source: u32,
        comp: u32,
        interface_sig: u64,
        keys: Rc<TrackedSupportKeys>,
        cut_idx: usize,
    },
}

struct Choice {
    epoch: u32,
    saved_nodes_len: usize,
    saved_leasts_head: usize,
    saved_early_leasts_len: usize,
    saved_early_leasts_head: usize,
    saved_node_trail: usize,
    saved_or_trail: usize,
    saved_dirty_trail: usize,
    saved_least_trail: usize,
    saved_count_dirty_trail: usize,
    saved_used_blocking: bool,
    /// Metadata for sound single-column local-clash learning on counted support choices.
    count_support_meta: Option<(u32, u32, u64, u64, u64)>,
    alts: Vec<Alt>,
    next: usize,
    /// the dependencies of the choice itself
    base: u32,
    /// the dependencies of the clashes of the alternatives tried
    failed: u32,
    /// the bytes reserved for the choice
    bytes: usize,
}

/// The bytes reserved for one entry of a sorted list or a queue, whose buffer has up
/// to twice its length and moves when it grows.
const ENTRY: usize = 3 * size_of::<(u32, u32, u32)>();

/// A blocking index retains both its table and the vectors of earlier nodes.
/// Removing suffixes can leave tombstones, so use the physical table size
/// when admitting a rehash. A full reset drops the table and its charge.
struct Blockers<'a, K> {
    buckets: PhysHashMap<K, Vec<u32>>,
    held: Held<'a>,
}

impl<'a, K: Copy + Eq + Hash> Blockers<'a, K> {
    fn new(meter: &'a Meter<'a>) -> Self {
        Self {
            buckets: PhysHashMap::default(),
            held: Held::new(meter),
        }
    }

    fn get(&self, key: &K) -> Option<&[u32]> {
        self.buckets.get(key).map(Vec::as_slice)
    }

    fn push(&mut self, key: K, x: u32, s: &Scratch<'_>) -> Result<(), Stop> {
        if !self.buckets.contains_key(&key) {
            let before = self.buckets.table_bytes();
            let peak = self.buckets.grow_bound(1).ok_or(Stop::Over)?;
            s.grow(peak)?;
            self.buckets.insert(key, Vec::new());
            let added = self.buckets.table_bytes() - before;
            self.held.bytes += added;
            s.meter.free(peak - added);
        }
        let bucket = self.buckets.get_mut(&key).expect("inserted blocker bucket");
        self.held.push_vec(bucket, x, s)?;
        Ok(())
    }

    fn pop(&mut self, key: K, x: u32) {
        // Insertions are in node order and rollback is in reverse order.
        let bucket = self.buckets.get_mut(&key).expect("indexed blocker");
        let removed = bucket.pop();
        debug_assert_eq!(removed, Some(x));
        if bucket.is_empty() {
            let bytes = vec_bytes(bucket);
            self.buckets.remove(&key);
            self.held.bytes -= bytes;
            self.held.meter.free(bytes);
        }
    }
}

struct Search<'k, 's, 'a> {
    kb: &'k mut Kb,
    s: &'s Scratch<'a>,
    st: State,
    deps: Deps,
    stack: Vec<Choice>,
    /// monotonic epoch ID for copy-on-write node trail
    next_epoch: u32,
    cur_epoch: u32,
    /// per-node last saved epoch (parallel to `st.nodes`)
    node_stamp: Vec<u32>,
    /// Each edit records an insertion position or the stamp of a saved node.
    node_trail: Vec<NodeUndo>,
    snapshots: Vec<Rc<Node>>,
    or_trail: Vec<VecUndo<(u32, u32)>>,
    dirty_trail: Vec<VecUndo<u32>>,
    least_trail: Vec<VecUndo<(u32, u32)>>,
    mem: Ledger<'a>,
    work: &'k mut usize,
    blocked_cache: Vec<bool>,
    blocked_keys: Vec<Option<(u64, u64)>>,
    blocked_atom_keys: Vec<Option<u64>>,
    blocked_seen: Blockers<'a, (u64, u64)>,
    blocked_by_atoms: Blockers<'a, u64>,
    blocked_valid_len: usize,
    blocked_dirty_from: usize,
    leasts_scan: usize,
    first_blocked_least: usize,
    /// Largest node skipped by the FIFO scan because it was blocked.
    /// A later dirty suffix cannot change any of those decisions.
    last_blocked_node: u32,
    /// The blocking condition. It only narrows, also across an undo.
    blocking: Blocking,
    /// The nodes and the blocks of a graph that was checked as a model, which this search
    /// started from.
    checked: (&'k [Rc<Node>], &'k [BlockState]),
    /// The blocks under which the check accepted the final graph.
    accepted: Option<HeldVec<'a, BlockState>>,
}

impl<'k, 's, 'a> Search<'k, 's, 'a> {
    fn new(kb: &'k mut Kb, s: &'s Scratch<'a>, work: &'k mut usize) -> Self {
        Search {
            blocking: kb.blocking(),
            checked: (&[], &[]),
            accepted: None,
            kb,
            s,
            st: State {
                test_root: u32::MAX,
                ..State::default()
            },
            deps: Deps::new(),
            stack: Vec::new(),
            next_epoch: 0,
            cur_epoch: 0,
            node_stamp: Vec::new(),
            node_trail: Vec::new(),
            snapshots: Vec::new(),
            or_trail: Vec::new(),
            dirty_trail: Vec::new(),
            least_trail: Vec::new(),
            mem: Ledger::new(s.meter),
            work,
            blocked_cache: Vec::new(),
            blocked_keys: Vec::new(),
            blocked_atom_keys: Vec::new(),
            blocked_seen: Blockers::new(s.meter),
            blocked_by_atoms: Blockers::new(s.meter),
            blocked_valid_len: 0,
            blocked_dirty_from: usize::MAX,
            leasts_scan: 0,
            first_blocked_least: usize::MAX,
            last_blocked_node: 0,
        }
    }
}

impl<'m> Search<'_, '_, 'm> {
    fn tick(&mut self) -> Result<(), Stop> {
        if *self.work == 0 {
            return Err(Stop::Over);
        }
        *self.work -= 1;
        if (*self.work).is_multiple_of(RANGE_POLL_STEP) {
            poll(self.s.limits)?;
        }
        Ok(())
    }

    /// Counts one entry of a scan. Every 32 entries take a step and ask the caller, which
    /// [`Search::tick`] alone does only once in many steps.
    fn scan_tick(&mut self, seen: &mut usize) -> Result<(), Stop> {
        *seen += 1;
        if seen.is_multiple_of(32) {
            self.tick()?;
            poll(self.s.limits)?;
        }
        Ok(())
    }

    /// Makes room for one more entry of a buffer of the state with `len` of `capacity`
    /// entries of `size` bytes. A full buffer doubles, and the old one is held while it
    /// moves. The value is the capacity to grow to.
    fn queue(&mut self, len: usize, capacity: usize, size: usize) -> Result<usize, Stop> {
        if len < capacity {
            return Ok(capacity);
        }
        let grown = (2 * capacity).max(4);
        self.mem.room(grown * size, self.s)?;
        self.mem.other += (grown - capacity) * size;
        Ok(grown)
    }

    fn push_agenda(&mut self, x: u32, c: u32) -> Result<(), Stop> {
        let (len, capacity) = (self.st.agenda.len(), self.st.agenda.capacity());
        let grown = self.queue(len, capacity, size_of::<(u32, u32)>())?;
        self.st.agenda.reserve_exact(grown - len);
        self.st.agenda.push((x, c));
        Ok(())
    }

    fn push_o(&mut self, x: u32, i: u32) -> Result<(), Stop> {
        let (len, capacity) = (self.st.o_queue.len(), self.st.o_queue.capacity());
        let grown = self.queue(len, capacity, size_of::<(u32, u32)>())?;
        self.st.o_queue.reserve_exact(grown - len);
        self.st.o_queue.push((x, i));
        Ok(())
    }

    fn push_or_undo(&mut self, u: VecUndo<(u32, u32)>) -> Result<(), Stop> {
        if self.cur_epoch == 0 {
            return Ok(());
        }
        let (len, capacity) = (self.or_trail.len(), self.or_trail.capacity());
        let grown = self.queue(len, capacity, size_of::<VecUndo<(u32, u32)>>())?;
        self.or_trail.reserve_exact(grown - len);
        self.or_trail.push(u);
        Ok(())
    }

    fn push_or(&mut self, x: u32, c: u32) -> Result<(), Stop> {
        let (len, capacity) = (self.st.ors.len(), self.st.ors.capacity());
        let grown = self.queue(len, capacity, size_of::<(u32, u32)>())?;
        self.st.ors.reserve_exact(grown - len);
        self.st.ors.push((x, c));
        self.push_or_undo(VecUndo::Push)
    }

    fn set_or(&mut self, i: usize, item: (u32, u32)) -> Result<(), Stop> {
        let old = self.st.ors[i];
        self.st.ors[i] = item;
        self.push_or_undo(VecUndo::Set(i, old))
    }

    fn pop_or(&mut self) -> Result<Option<(u32, u32)>, Stop> {
        let Some(item) = self.st.ors.pop() else {
            return Ok(None);
        };
        self.push_or_undo(VecUndo::Pop(item))?;
        Ok(Some(item))
    }

    /// Fast O(|ds|) count of unrefuted disjuncts for `Con::Or(ds)` on `x`.
    /// Returns `None` for a satisfied disjunction or a pruned node. Only
    /// `expand` enqueues disjunctions, after checking their label entry.
    /// Labels grow until undo, which restores the queue and nodes together.
    fn peek_or_open_count(&self, x: u32, c: u32) -> Result<Option<usize>, Stop> {
        self.s.scan_step()?;
        let node = &self.st.nodes[x as usize];
        if node.pruned {
            return Ok(None);
        }
        debug_assert!(self.dep_of(x, c).is_some());
        let Con::Or(ref ds) = self.kb.cons[c as usize] else {
            return Ok(None);
        };
        let mut open = 0usize;
        for &d in ds.iter() {
            self.s.scan_step()?;
            if self.has(x, d) {
                return Ok(None);
            }
            let neg = self.kb.neg[d as usize];
            if neg != u32::MAX && neg != NO_NEG && self.has(x, neg) {
                continue;
            }
            let mut refuted = false;
            match self.kb.cons[d as usize] {
                Con::Atom(a) => {
                    for &g in &self.kb.atom_disj_groups[a as usize] {
                        self.s.scan_step()?;
                        if let Ok(pos) = node.disj_hit.binary_search_by_key(&g, |e| e.0)
                            && node.disj_hit[pos].1 != a
                        {
                            refuted = true;
                            break;
                        }
                    }
                }
                Con::Nom(i) if !self.kb.ind_diff_groups[i as usize].is_empty() => {
                    for &(j, _) in &node.noms {
                        self.s.scan_step()?;
                        if j != i
                            && shares_sorted_polled(
                                &self.kb.ind_diff_groups[i as usize],
                                &self.kb.ind_diff_groups[j as usize],
                                self.s,
                            )?
                        {
                            refuted = true;
                            break;
                        }
                    }
                }
                _ => {}
            }
            if !refuted {
                open += 1;
            }
        }
        Ok(Some(open))
    }

    /// Unit-propagation + MRV + non-nominal-first selection over the top window of `st.ors`.
    /// Preserves exact `or_trail` undo semantics via `set_or` + `pop_or`.
    fn pop_best_or(&mut self) -> Result<Option<(u32, u32)>, Stop> {
        let len = self.st.ors.len();
        if len <= 1 {
            return self.pop_or();
        }
        const WINDOW: usize = 32;
        let start = len.saturating_sub(WINDOW);
        let mut best_idx = len - 1;
        let mut best_key = (3u8, true, usize::MAX);
        for i in (start..len).rev() {
            let (x, c) = self.st.ors[i];
            let key = match self.peek_or_open_count(x, c)? {
                None => (0u8, false, 0usize),
                Some(open) => {
                    let is_nom = self.st.nodes[x as usize].is_nominal;
                    let tier = if open <= 1 { 1u8 } else { 2u8 };
                    (tier, is_nom, open)
                }
            };
            if key < best_key {
                best_key = key;
                best_idx = i;
                if key.0 == 0 || (key.0 == 1 && key.2 == 0) {
                    break;
                }
            }
        }
        if best_idx != len - 1 {
            let picked = self.st.ors[best_idx];
            let last = self.st.ors[len - 1];
            self.set_or(best_idx, last)?;
            self.set_or(len - 1, picked)?;
        }
        self.pop_or()
    }

    fn push_least_undo(&mut self, u: VecUndo<(u32, u32)>) -> Result<(), Stop> {
        if self.cur_epoch == 0 {
            return Ok(());
        }
        let (len, capacity) = (self.least_trail.len(), self.least_trail.capacity());
        let grown = self.queue(len, capacity, size_of::<VecUndo<(u32, u32)>>())?;
        self.least_trail.reserve_exact(grown - len);
        self.least_trail.push(u);
        Ok(())
    }

    fn push_least(&mut self, x: u32, c: u32) -> Result<(), Stop> {
        let (len, capacity) = (self.st.leasts.len(), self.st.leasts.capacity());
        let grown = self.queue(len, capacity, size_of::<(u32, u32)>())?;
        self.st.leasts.reserve_exact(grown - len);
        let idx = self.st.leasts.len();
        self.st.leasts.push((x, c));
        let p = self.st.nodes[x as usize].parent;
        if let Con::Least(1, _, q) = self.kb.cons[c as usize]
            && (p == u32::MAX || (q == TOP && self.st.nodes[p as usize].parent == u32::MAX))
        {
            let (elen, ecap) = (self.st.early_leasts.len(), self.st.early_leasts.capacity());
            let egrown = self.queue(elen, ecap, size_of::<usize>())?;
            self.st.early_leasts.reserve_exact(egrown - elen);
            self.st.early_leasts.push(idx);
        }
        self.push_least_undo(VecUndo::Push)
    }

    fn tombstone_least(&mut self, idx: usize) -> Result<(), Stop> {
        let old = std::mem::replace(&mut self.st.leasts[idx], (u32::MAX, u32::MAX));
        self.push_least_undo(VecUndo::Set(idx, old))?;
        while self.st.leasts_head < self.st.leasts.len()
            && self.st.leasts[self.st.leasts_head].0 == u32::MAX
        {
            self.st.leasts_head += 1;
        }
        Ok(())
    }

    fn push_dirty_undo(&mut self, u: VecUndo<u32>) -> Result<(), Stop> {
        if self.cur_epoch == 0 {
            return Ok(());
        }
        let (len, capacity) = (self.dirty_trail.len(), self.dirty_trail.capacity());
        let grown = self.queue(len, capacity, size_of::<VecUndo<u32>>())?;
        self.dirty_trail.reserve_exact(grown - len);
        self.dirty_trail.push(u);
        Ok(())
    }

    fn push_dirty(&mut self, x: u32) -> Result<(), Stop> {
        let (len, capacity) = (self.st.dirty.len(), self.st.dirty.capacity());
        let grown = self.queue(len, capacity, size_of::<u32>())?;
        self.st.dirty.reserve_exact(grown - len);
        self.st.dirty.push(x);
        let (dlen, dcap) = (self.st.dirty_det.len(), self.st.dirty_det.capacity());
        let dgrown = self.queue(dlen, dcap, size_of::<u32>())?;
        self.st.dirty_det.reserve_exact(dgrown - dlen);
        self.st.dirty_det.push(x);
        self.push_dirty_undo(VecUndo::Push)
    }

    fn pop_dirty(&mut self) -> Result<Option<u32>, Stop> {
        let Some(item) = self.st.dirty.pop() else {
            return Ok(None);
        };
        self.push_dirty_undo(VecUndo::Pop(item))?;
        Ok(Some(item))
    }

    fn push_data_dirty(&mut self, x: u32) -> Result<(), Stop> {
        let (len, capacity) = (self.st.data_dirty.len(), self.st.data_dirty.capacity());
        let grown = self.queue(len, capacity, size_of::<u32>())?;
        self.st.data_dirty.reserve_exact(grown - len);
        self.st.data_dirty.push(x);
        Ok(())
    }

    fn push_count_dirty_undo(&mut self, u: VecUndo<(u32, u32)>) -> Result<(), Stop> {
        if self.cur_epoch == 0 {
            return Ok(());
        }
        let (len, capacity) = (
            self.st.count.dirty_trail.len(),
            self.st.count.dirty_trail.capacity(),
        );
        let grown = self.queue(len, capacity, size_of::<VecUndo<(u32, u32)>>())?;
        self.st.count.dirty_trail.reserve_exact(grown - len);
        self.st.count.dirty_trail.push(u);
        Ok(())
    }

    fn push_count_dirty(&mut self, x: u32, comp: u32) -> Result<(), Stop> {
        if self.st.count.dirty.contains(&(x, comp)) {
            return Ok(());
        }
        let (len, capacity) = (self.st.count.dirty.len(), self.st.count.dirty.capacity());
        let grown = self.queue(len, capacity, size_of::<(u32, u32)>())?;
        self.st.count.dirty.reserve_exact(grown - len);
        self.st.count.dirty.push((x, comp));
        self.push_count_dirty_undo(VecUndo::Push)
    }

    fn live_choice_dep(&mut self) -> Result<u32, Stop> {
        if self.stack.is_empty() {
            return Ok(0);
        }
        let mut levels = Leased::new(&self.mem);
        levels.reserve(self.stack.len(), &mut self.mem, self.s)?;
        levels.vec.extend(1..=self.stack.len() as u32);
        Ok(self.deps.intern(&levels, &mut self.mem, self.s)?)
    }

    fn proxy_chain_dep(&mut self, mut x: u32, mut dep: u32) -> Result<u32, Stop> {
        let mut hops = 0usize;
        while x != u32::MAX && hops < NODES {
            hops += 1;
            if let Some(pe) = &self.st.nodes[x as usize].proxy {
                let ex = pe.existence_dep;
                dep = self.union(dep, ex)?;
            }
            x = self.st.nodes[x as usize].parent;
        }
        Ok(dep)
    }

    fn clash_on(&mut self, x: u32, dep: u32) -> Result<(), Stop> {
        self.st.count.last_clash_node = Some(x);
        let dep = if self.kb.counted.active {
            self.proxy_chain_dep(x, dep)?
        } else {
            dep
        };
        Err(Stop::Clash(dep))
    }

    /// Follows `merged_into` links to the current representative of `x`.
    fn rep(&self, mut x: u32) -> u32 {
        loop {
            let next = self.st.nodes[x as usize].merged_into;
            if next == u32::MAX {
                return x;
            }
            x = next;
        }
    }

    fn reserve_undo(&mut self) -> Result<(), Stop> {
        let (len, capacity) = (self.node_trail.len(), self.node_trail.capacity());
        let grown = self.queue(len, capacity, size_of::<NodeUndo>())?;
        self.node_trail.reserve_exact(grown - len);
        Ok(())
    }

    /// Inserting into spare capacity on a private node cannot modify
    /// another reader or strand a larger allocation after rollback.
    /// Leave the stamp alone. A later structural mutation still needs a
    /// full snapshot, which is undone before this insertion in reverse order.
    fn insertion(&mut self, x: u32, at: usize, edit: Edit) -> Result<&mut Node, Stop> {
        let i = x as usize;
        let n = &self.st.nodes[i];
        if self.cur_epoch == 0
            || self.node_stamp[i] == self.cur_epoch
            || n.is_nominal
            || self.kb.counted.active
            || Rc::strong_count(n) != 1
            || at > u32::MAX as usize
        {
            return self.change(x, ENTRY);
        }
        let full = match edit {
            Edit::Snapshot => unreachable!(),
            Edit::Label { .. } => n.label.len() == n.label.capacity(),
            Edit::Up => n.up.len() == n.up.capacity(),
            Edit::Link => n.links.len() == n.links.capacity(),
            Edit::SelfRole => n.self_roles.len() == n.self_roles.capacity(),
            Edit::Child => n.children.len() == n.children.capacity(),
            Edit::Distinct => n.distinct.len() == n.distinct.capacity(),
            Edit::Disjoint => n.disj_hit.len() == n.disj_hit.capacity(),
            Edit::Guard => n.guards.len() == n.guards.capacity(),
            Edit::SomeGuard => n.some_guards.len() == n.some_guards.capacity(),
        };
        if full {
            return self.change(x, ENTRY);
        }
        self.reserve_undo()?;
        self.mem.room(ENTRY, self.s)?;
        self.node_trail.push(NodeUndo {
            node: x as u16,
            edit,
            value: at as u32,
        });
        let node = Rc::get_mut(&mut self.st.nodes[i]).expect("private node");
        node.bytes += ENTRY;
        node.live.set(node.live.get() + ENTRY);
        Ok(node)
    }

    /// The node to change, with `more` bytes reserved for it. On the first mutation in
    /// the current decision epoch, saves a shared `Rc` onto the undo trail before
    /// copy-on-write cloning.
    fn change(&mut self, x: u32, more: usize) -> Result<&mut Node, Stop> {
        if self.cur_epoch != 0 && self.node_stamp[x as usize] != self.cur_epoch {
            self.reserve_undo()?;
            let (len, capacity) = (self.snapshots.len(), self.snapshots.capacity());
            let grown = self.queue(len, capacity, size_of::<Rc<Node>>())?;
            self.snapshots.reserve_exact(grown - len);
            let old_stamp = self.node_stamp[x as usize];
            self.snapshots.push(Rc::clone(&self.st.nodes[x as usize]));
            self.node_trail.push(NodeUndo {
                node: x as u16,
                edit: Edit::Snapshot,
                value: old_stamp,
            });
            self.node_stamp[x as usize] = self.cur_epoch;
        }
        let node = &self.st.nodes[x as usize];
        if node.is_nominal {
            self.st.count.nom_mutations = self.st.count.nom_mutations.wrapping_add(1);
        }
        let shared = Rc::strong_count(node) > 1;
        let copy = if shared { node.bytes } else { 0 };
        self.mem.room(copy + more, self.s)?;
        let node = if shared && !Rc::ptr_eq(&self.st.nodes[x as usize].live, &self.mem.nodes) {
            let mut cloned = (*self.st.nodes[x as usize]).clone();
            cloned
                .live
                .set(cloned.live.get().saturating_sub(cloned.bytes));
            cloned.live = Rc::clone(&self.mem.nodes);
            cloned.live.set(cloned.live.get() + cloned.bytes);
            self.st.nodes[x as usize] = Rc::new(cloned);
            Rc::get_mut(&mut self.st.nodes[x as usize]).expect("fresh Rc")
        } else {
            Rc::make_mut(&mut self.st.nodes[x as usize])
        };
        node.bytes += more;
        node.live.set(node.live.get() + more);
        Ok(node)
    }

    fn union(&mut self, a: u32, b: u32) -> Result<u32, Stop> {
        Ok(self.deps.union(a, b, &mut self.mem, self.s)?)
    }

    fn dep_of(&self, x: u32, c: u32) -> Option<u32> {
        let node = &self.st.nodes[x as usize];
        if node.label_bits & (1 << (c % 64)) == 0 {
            return None;
        }
        node.label
            .binary_search_by_key(&c, |e| e.0)
            .ok()
            .map(|at| node.label[at].1)
    }

    fn has(&self, x: u32, c: u32) -> bool {
        c == TOP || self.dep_of(x, c).is_some()
    }

    fn edge_dep(&self, y: u32, r: u32) -> Option<u32> {
        let up = &self.st.nodes[y as usize].up;
        up.binary_search_by_key(&r, |e| e.0).ok().map(|at| up[at].1)
    }

    fn link_dep(&self, x: u32, y: u32, r: u32) -> Option<u32> {
        let links = &self.st.nodes[x as usize].links;
        links
            .binary_search_by_key(&(y, r), |e| (e.0, e.1))
            .ok()
            .map(|at| links[at].2)
    }

    /// Mirrors add_edge for a counted edge to a nominal, including a proxy's
    /// back-edge stored in the opposite direction on its incoming tree edge.
    fn anchor_dep(&self, source: u32, anchor: u32, role: u32) -> Option<u32> {
        if source == anchor {
            self.self_dep(source, role)
        } else if self.nominal_parent(source) == Some(anchor) {
            self.edge_dep(source, inv(role))
        } else {
            self.link_dep(source, anchor, role)
        }
    }

    fn nominal_parent(&self, source: u32) -> Option<u32> {
        let parent = self.st.nodes[source as usize].parent;
        if parent == u32::MAX {
            return None;
        }
        let rep = self.rep(parent);
        let node = &self.st.nodes[rep as usize];
        (node.is_nominal && !node.pruned).then_some(rep)
    }

    fn self_dep(&self, x: u32, r: u32) -> Option<u32> {
        if self.kb.reflexive[r as usize] {
            return Some(0);
        }
        let sr = &self.st.nodes[x as usize].self_roles;
        sr.binary_search_by_key(&r, |e| e.0).ok().map(|at| sr[at].1)
    }

    /// The neighbours of `x` over `r` with the dependencies of their edges.
    fn neighbours(&mut self, x: u32, r: u32) -> Result<Leased<(u32, u32)>, Stop> {
        let mut out = Leased::new(&self.mem);
        if let Some(d) = self.self_dep(x, r) {
            out.push((x, d), &mut self.mem, self.s)?;
        }
        let parent = self.st.nodes[x as usize].parent;
        if parent != u32::MAX
            && let Some(d) = self.edge_dep(x, inv(r))
        {
            out.push((parent, d), &mut self.mem, self.s)?;
        }
        let node = &self.st.nodes[x as usize];
        for part in node.children.chunks(32) {
            self.s.scan_steps(part.len())?;
            for &y in part {
                if let Some(d) = self.edge_dep(y, r) {
                    out.push((y, d), &mut self.mem, self.s)?;
                }
            }
        }
        for part in node.links.chunks(32) {
            self.s.scan_steps(part.len())?;
            for &(y, r2, d) in part {
                if r2 == r && !self.st.nodes[y as usize].pruned {
                    out.push((y, d), &mut self.mem, self.s)?;
                }
            }
        }
        Ok(out)
    }

    /// The dependencies of what makes `a` and `b` distinct: an inequality between them, or
    /// two of their individuals that an axiom makes different.
    fn difference(&self, a: u32, b: u32) -> Result<Option<(u32, u32)>, ScanStop> {
        let (na, nb) = (&self.st.nodes[a as usize], &self.st.nodes[b as usize]);
        for &(other, d) in &na.distinct {
            self.s.scan_step()?;
            if other == b {
                return Ok(Some((d, 0)));
            }
        }
        if nb.noms.is_empty() {
            return Ok(None);
        }
        for &(ia, da) in &na.noms {
            self.s.scan_step()?;
            let ga = &self.kb.ind_diff_groups[ia as usize];
            if ga.is_empty() {
                continue;
            }
            for &(ib, db) in &nb.noms {
                self.s.scan_step()?;
                if ia != ib
                    && shares_sorted_polled(ga, &self.kb.ind_diff_groups[ib as usize], self.s)?
                {
                    return Ok(Some((da, db)));
                }
            }
        }
        Ok(None)
    }

    fn differ_fast(&self, a: u32, b: u32) -> Result<bool, ScanStop> {
        Ok(self.difference(a, b)?.is_some())
    }

    fn differ(&mut self, a: u32, b: u32) -> Result<Option<u32>, Stop> {
        let Some((da, db)) = self.difference(a, b)? else {
            return Ok(None);
        };
        Ok(Some(self.union(da, db)?))
    }

    fn add(&mut self, x: u32, c: u32, dep: u32) -> Result<(), Stop> {
        if c == TOP {
            return Ok(());
        }
        if c == BOT {
            return self.clash_on(x, dep);
        }
        self.tick()?;
        let at = match self.st.nodes[x as usize]
            .label
            .binary_search_by_key(&c, |e| e.0)
        {
            Ok(_) => return Ok(()),
            Err(at) => at,
        };
        if let Some(not) = self.kb.try_not(c, self.s)?
            && let Some(other) = self.dep_of(x, not)
        {
            let d = self.union(dep, other)?;
            return self.clash_on(x, d);
        }
        match self.kb.cons[c as usize] {
            Con::NotSelfRole(r) => {
                if let Some(other) = self.self_dep(x, r) {
                    let d = self.union(dep, other)?;
                    return self.clash_on(x, d);
                }
            }
            Con::Atom(a) => {
                let gcount = self.kb.atom_disj_groups[a as usize].len();
                for gi in 0..gcount {
                    self.s.scan_step()?;
                    let g = self.kb.atom_disj_groups[a as usize][gi];
                    if let Ok(pos) = self.st.nodes[x as usize]
                        .disj_hit
                        .binary_search_by_key(&g, |e| e.0)
                    {
                        let (_, other_atom, other_dep) = self.st.nodes[x as usize].disj_hit[pos];
                        if other_atom != a {
                            let d = self.union(dep, other_dep)?;
                            return self.clash_on(x, d);
                        }
                    }
                }
            }
            Con::Nom(i) => {
                // Fresh anonymous proxy columns are strictly distinct from every anchor:
                // deriving a positive nominal closes that anonymous column and hints `i`.
                if let Some(pe) = &self.st.nodes[x as usize].proxy {
                    let (owner, comp, ex_dep) = (pe.owner, pe.comp, pe.existence_dep);
                    let hint = (owner, comp, i);
                    if self.st.count.nom_hints.len() < 64
                        && !self.st.count.nom_hints.contains(&hint)
                    {
                        self.st.count.nom_hints.push(hint);
                    }
                    let d = self.union(dep, ex_dep)?;
                    return self.clash_on(x, d);
                }
                if !self.kb.ind_diff_groups[i as usize].is_empty() {
                    let nlen = self.st.nodes[x as usize].noms.len();
                    for ni in 0..nlen {
                        self.s.scan_step()?;
                        let (j, dj) = self.st.nodes[x as usize].noms[ni];
                        if j != i
                            && shares_sorted_polled(
                                &self.kb.ind_diff_groups[i as usize],
                                &self.kb.ind_diff_groups[j as usize],
                                self.s,
                            )?
                        {
                            let d = self.union(dep, dj)?;
                            return self.clash_on(x, d);
                        }
                    }
                }
            }
            _ => {}
        }
        // Use the atom id (not the possibly different interned concept id)
        // so model harvest can recognize a label it has already indexed.
        let real_atom = match self.kb.cons[c as usize] {
            Con::Atom(a) if (a as usize) < self.kb.atoms.len() => Some(a),
            _ => None,
        };
        let clear_bit = self.st.nodes[x as usize].label_bits & (1 << (c % 64)) == 0;
        let node = self.insertion(x, at, Edit::Label { clear_bit })?;
        node.label.insert(at, (c, dep));
        node.label_bits |= 1 << (c % 64);
        node.sig = node.sig.wrapping_add(mix(c));
        if let Some(a) = real_atom {
            node.atoms_sig = node.atoms_sig.wrapping_add(mix(a));
        }
        self.invalidate_blocking(x);
        match self.kb.cons[c as usize] {
            Con::Atom(a) => {
                let gcount = self.kb.atom_disj_groups[a as usize].len();
                for gi in 0..gcount {
                    self.s.scan_step()?;
                    let g = self.kb.atom_disj_groups[a as usize][gi];
                    if let Err(pos) = self.st.nodes[x as usize]
                        .disj_hit
                        .binary_search_by_key(&g, |e| e.0)
                    {
                        self.insertion(x, pos, Edit::Disjoint)?
                            .disj_hit
                            .insert(pos, (g, a, dep));
                    }
                }
            }
            Con::Nom(i) => {
                if let Err(pos) = self.st.nodes[x as usize]
                    .noms
                    .binary_search_by_key(&i, |e| e.0)
                {
                    self.change(x, ENTRY)?.noms.insert(pos, (i, dep));
                }
                let target = self.rep(self.st.nom_node[i as usize]);
                if target != x {
                    self.push_o(x, i)?;
                }
            }
            _ => {}
        }
        self.push_agenda(x, c)?;
        if self.kb.quals[c as usize] {
            if self.kb.counted.active {
                // Notify any source linked to nominal `x` over a forward counted role.
                if self.st.nodes[x as usize].is_nominal {
                    let n_lk = self.st.nodes[x as usize].links.len();
                    for at in 0..n_lk {
                        let (u, r_inv, _) = self.st.nodes[x as usize].links[at];
                        let r = inv(r_inv);
                        if self.kb.counted.is_counted_role(r) && !self.st.nodes[u as usize].pruned {
                            let comp = self.kb.counted.role_comp_of[(r / 2) as usize];
                            self.push_count_dirty(u, comp)?;
                        }
                    }
                    let n_sr = self.st.nodes[x as usize].self_roles.len();
                    for at in 0..n_sr {
                        let r = self.st.nodes[x as usize].self_roles[at].0;
                        if self.kb.counted.is_counted_role(r) {
                            let comp = self.kb.counted.role_comp_of[(r / 2) as usize];
                            self.push_count_dirty(x, comp)?;
                        }
                    }
                }
            }
            if self.kb.counted.has_non_counted_roles() {
                self.push_dirty(x)?;
                let parent = self.st.nodes[x as usize].parent;
                if parent != u32::MAX {
                    self.push_dirty(parent)?;
                }
                for at in 0..self.st.nodes[x as usize].children.len() {
                    let child = self.st.nodes[x as usize].children[at];
                    self.push_dirty(child)?;
                }
                let mut prev_u = u32::MAX;
                for at in 0..self.st.nodes[x as usize].links.len() {
                    let u = self.st.nodes[x as usize].links[at].0;
                    if u != prev_u {
                        prev_u = u;
                        if !self.st.nodes[u as usize].pruned {
                            self.push_dirty(u)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Adds a self-loop over `r` (and its superroles and inverses) on node `x`.
    fn add_self(&mut self, x: u32, r: u32, dep: u32) -> Result<(), Stop> {
        let mut new = Leased::new(&self.mem);
        for base in [r, inv(r)] {
            for at in 0..self.kb.sup[base as usize].len() {
                let t = self.kb.sup[base as usize][at];
                if self.kb.reflexive[t as usize] {
                    continue;
                }
                if let Err(pos) = self.st.nodes[x as usize]
                    .self_roles
                    .binary_search_by_key(&t, |e| e.0)
                {
                    self.insertion(x, pos, Edit::SelfRole)?
                        .self_roles
                        .insert(pos, (t, dep));
                    new.push(t, &mut self.mem, self.s)?;
                }
            }
        }
        if new.is_empty() {
            return Ok(());
        }
        self.invalidate_blocking(x);
        self.tick()?;
        // Check clashes against `¬∃t.Self` and disjoint object properties on `x`
        for &t in new.iter() {
            let not_self = self.kb.intern(Con::NotSelfRole(t), self.s)?;
            if let Some(other) = self.dep_of(x, not_self) {
                let d = self.union(dep, other)?;
                return self.clash_on(x, d);
            }
            for at in 0..self.kb.disjoint_roles[t as usize].len() {
                let u = self.kb.disjoint_roles[t as usize][at];
                if let Some(other) = self.self_dep(x, u) {
                    let d = self.union(dep, other)?;
                    return self.clash_on(x, d);
                }
            }
            for at in 0..self.kb.range[t as usize].len() {
                let c = self.kb.range[t as usize][at];
                self.add(x, c, dep)?;
            }
            for at in 0..self.kb.range[inv(t) as usize].len() {
                let c = self.kb.range[inv(t) as usize][at];
                self.add(x, c, dep)?;
            }
            if self.kb.functional[t as usize] {
                let most = self.kb.most(1, t, TOP, self.s)?;
                self.add(x, most, 0)?;
            }
        }
        let label = Leased::of(&self.st.nodes[x as usize].label, &mut self.mem, self.s)?;
        for &(c, d) in label.iter() {
            self.s.scan_step()?;
            match self.kb.cons[c as usize] {
                Con::All(r2, f) if self.kb.nfa_start[r2 as usize] == u32::MAX => {
                    if new.contains(&r2) {
                        let d = self.union(d, dep)?;
                        self.add(x, f, d)?;
                    }
                    for at in 0..self.kb.trans_sub[r2 as usize].len() {
                        let t = self.kb.trans_sub[r2 as usize][at];
                        if new.contains(&t) {
                            let next = self.kb.all(t, f, self.s)?;
                            let d = self.union(d, dep)?;
                            self.add(x, next, d)?;
                        }
                    }
                }
                Con::AllNfa(q, f) => {
                    let count = self.kb.nfa_trans[q as usize].len();
                    for at in 0..count {
                        let (s, q2) = self.kb.nfa_trans[q as usize][at];
                        if new.contains(&s) {
                            let next = self.kb.all_nfa(q2, f, self.s)?;
                            let d = self.union(d, dep)?;
                            self.add(x, next, d)?;
                        }
                    }
                }
                _ => {}
            }
        }
        let mut non_counted = false;
        for &t in new.iter() {
            self.fire_some_guards_for_edge(x, x, t, dep)?;
            if self.kb.counted.is_counted_role(t) {
                self.fire_global_observers_for_edge(x, x, t, dep)?;
                let comp = self.kb.counted.role_comp_of[(t / 2) as usize];
                self.push_count_dirty(x, comp)?;
            } else {
                non_counted = true;
            }
        }
        if non_counted {
            self.push_dirty(x)?;
        }
        Ok(())
    }

    /// Checks whether the data restrictions in `x`'s label can hold together.
    fn check_data(&mut self, x: u32) -> Result<(), Stop> {
        let mut scratch = Held::new(self.s.meter);
        let mut atoms = Vec::new();
        let mut has_at_least = false;
        for &(c, d) in &self.st.nodes[x as usize].label {
            self.s.scan_step()?;
            if let Con::Data(a) = self.kb.cons[c as usize] {
                has_at_least |= matches!(self.kb.data_atoms[a as usize], DataAtom::AtLeast(..));
                scratch.push_vec(&mut atoms, (a, d), self.s)?;
            }
        }
        if !has_at_least {
            return Ok(());
        }
        self.tick()?;
        let part = |a: u32| self.kb.data_part[data_atom_prop(self.kb.data_atoms[a as usize])];
        dl_rules::sort_polled_by(
            &mut atoms,
            |&(a, _), &(b, _)| (part(a), a) < (part(b), b),
            &mut |_| self.s.scan_step(),
        )?;
        let mut rest = atoms.as_slice();
        while let Some(&(first, _)) = rest.first() {
            let k = self.kb.data_part[data_atom_prop(self.kb.data_atoms[first as usize])];
            let mut n = 0;
            let mut required = false;
            for &(a, _) in rest {
                self.s.scan_step()?;
                let atom = self.kb.data_atoms[a as usize];
                if self.kb.data_part[data_atom_prop(atom)] != k {
                    break;
                }
                required |= matches!(atom, DataAtom::AtLeast(..));
                n += 1;
            }
            let (group, tail) = rest.split_at(n);
            rest = tail;
            if required {
                self.check_data_component(x, k, group)?;
            }
        }
        Ok(())
    }

    fn check_data_component(&mut self, x: u32, k: usize, atoms: &[(u32, u32)]) -> Result<(), Stop> {
        self.tick()?;
        let mut scratch = Held::new(self.s.meter);
        let mut key = Vec::new();
        scratch.reserve_vec(&mut key, atoms.len(), self.s)?;
        for &(a, _) in atoms {
            self.s.scan_step()?;
            if key.last() != Some(&a) {
                key.push(a);
            }
        }
        if let Some(&sat) = self.kb.data_cache.get(key.as_slice()) {
            return self.data_result(x, atoms, sat);
        }
        let prob = &mut self.kb.data_problems[k];
        let mut local = Vec::new();
        scratch.reserve_vec(
            &mut local,
            prob.atoms.len().saturating_add(key.len()),
            self.s,
        )?;
        for &atom in &prob.atoms {
            self.s.scan_step()?;
            local.push(atom);
        }
        for &a in &key {
            self.s.scan_step()?;
            let atom = self.kb.data_atoms[a as usize];
            local.push(data_atom_with_prop(
                atom,
                self.kb.core.data_local[data_atom_prop(atom)],
            ));
        }
        let ranges_added = Cell::new(0usize);
        let temp_held = Cell::new(0usize);
        let stop = || poll(self.s.limits).is_err();
        let admit_ranges = |bytes: usize| {
            if self.s.meter.grow(bytes) {
                ranges_added.set(ranges_added.get().saturating_add(bytes));
                true
            } else {
                false
            }
        };
        let mem_cb = |delta: isize| {
            if delta >= 0 {
                let b = delta as usize;
                if self.s.meter.grow(b) {
                    temp_held.set(temp_held.get().saturating_add(b));
                    true
                } else {
                    false
                }
            } else {
                let b = delta.unsigned_abs();
                let give = b.min(temp_held.get());
                self.s.meter.free(give);
                temp_held.set(temp_held.get() - give);
                true
            }
        };
        // No fallible preparation remains. Restore the functional atoms even
        // when the solver declines or the caller cancels the test.
        std::mem::swap(&mut prob.atoms, &mut local);
        let ans = check_data_part(
            &mut self.kb.ranges,
            prob,
            &DataBounds::default(),
            &stop,
            &admit_ranges,
            &mem_cb,
        );
        std::mem::swap(&mut prob.atoms, &mut local);
        self.s.meter.free(temp_held.get());
        self.kb.mem.reserved = self.kb.mem.reserved.saturating_add(ranges_added.get());
        self.kb.mem.used = self.kb.mem.used.saturating_add(ranges_added.get());
        poll(self.s.limits)?;
        let sat = match ans {
            DataAnswer::Sat => true,
            DataAnswer::Unsat => false,
            DataAnswer::Unknown(_) => return Err(Stop::Over),
        };
        if self.kb.data_cache.len() < MAX_DATA_CACHE {
            let bytes = key.len() * size_of::<u32>() + size_of::<[usize; 8]>();
            self.kb.mem.need(bytes, self.s)?;
            self.kb.data_cache.insert(key.into_boxed_slice(), sat);
        }
        self.data_result(x, atoms, sat)
    }

    fn data_result(&mut self, x: u32, atoms: &[(u32, u32)], sat: bool) -> Result<(), Stop> {
        if !sat {
            let mut dep = 0;
            for &(_, d) in atoms {
                self.s.scan_step()?;
                dep = self.union(dep, d)?;
            }
            return self.clash_on(x, dep);
        }
        Ok(())
    }

    /// Runs the rule of a concept that is not a choice and makes no node.
    fn expand(&mut self, x: u32, c: u32) -> Result<(), Stop> {
        let Some(dep) = self.dep_of(x, c) else {
            return Ok(());
        };
        let mut at = 0;
        while let Some(d) = self.kb.conjunct(c, at) {
            self.add(x, d, dep)?;
            at += 1;
        }
        match self.kb.cons[c as usize] {
            Con::Atom(a) => {
                for at in 0..self.kb.unfold[a as usize].len() {
                    let u = self.kb.unfold[a as usize][at];
                    self.add(x, u, dep)?;
                }
                let start = self.st.nodes[x as usize]
                    .guards
                    .partition_point(|e| e.0 < a);
                let end = self.st.nodes[x as usize]
                    .guards
                    .partition_point(|e| e.0 <= a);
                if start < end {
                    let fired = Leased::of(
                        &self.st.nodes[x as usize].guards[start..end],
                        &mut self.mem,
                        self.s,
                    )?;
                    for &(_, rest, dg) in fired.iter() {
                        let d = self.union(dep, dg)?;
                        self.add(x, rest, d)?;
                    }
                }
                self.fire_some_guards_for_target(x, c, dep)?;
                if self.kb.counted.active {
                    self.fire_global_observers_for_target(x, c, dep)?;
                }
            }
            Con::Nom(_) => {
                self.fire_some_guards_for_target(x, c, dep)?;
                if self.kb.counted.active {
                    self.fire_global_observers_for_target(x, c, dep)?;
                }
            }
            Con::IfAtom(a, rest) => {
                let atom_c = self.kb.intern(Con::Atom(a), self.s)?;
                if let Some(da) = self.dep_of(x, atom_c) {
                    let d = self.union(dep, da)?;
                    self.add(x, rest, d)?;
                } else if let Err(pos) = self.st.nodes[x as usize]
                    .guards
                    .binary_search_by_key(&(a, rest), |e| (e.0, e.1))
                {
                    self.insertion(x, pos, Edit::Guard)?
                        .guards
                        .insert(pos, (a, rest, dep));
                }
            }
            Con::IfSome(r, target, rest) => {
                let ns = self.neighbours(x, r)?;
                for &(y, e) in ns.iter() {
                    let db = if target == TOP {
                        Some(0)
                    } else {
                        self.dep_of(y, target)
                    };
                    if let Some(db) = db {
                        let d = self.union(dep, e)?;
                        let d = self.union(d, db)?;
                        self.add(x, rest, d)?;
                        return Ok(());
                    }
                }
                if let Err(pos) = self.st.nodes[x as usize]
                    .some_guards
                    .binary_search_by_key(&(r, target, rest), |e| (e.0, e.1, e.2))
                {
                    self.insertion(x, pos, Edit::SomeGuard)?
                        .some_guards
                        .insert(pos, (r, target, rest, dep));
                }
                if self.kb.counted.is_counted_role(r) {
                    let comp = self.kb.counted.role_comp_of[(r / 2) as usize];
                    if self.st.nodes[x as usize]
                        .count_plans
                        .iter()
                        .any(|p| p.comp == comp)
                    {
                        self.push_count_dirty(x, comp)?;
                    }
                }
            }
            Con::And(_) => {}
            Con::Or(_) => {
                self.push_or(x, c)?;
            }
            Con::All(r, f) => {
                let start = self.kb.nfa_start[r as usize];
                if start != u32::MAX {
                    let next = self.kb.all_nfa(start, f, self.s)?;
                    self.add(x, next, dep)?;
                } else {
                    let ns = self.neighbours(x, r)?;
                    for &(y, e) in ns.iter() {
                        let d = self.union(dep, e)?;
                        self.add(y, f, d)?;
                    }
                    drop(ns);
                    let count = self.kb.trans_sub[r as usize].len();
                    if count > 0 {
                        let node = &self.st.nodes[x as usize];
                        let has_edges = node.parent != u32::MAX
                            || !node.children.is_empty()
                            || !node.links.is_empty()
                            || !node.self_roles.is_empty();
                        for at in 0..count {
                            let t = self.kb.trans_sub[r as usize][at];
                            if !has_edges && !self.kb.reflexive[t as usize] {
                                continue;
                            }
                            let ns = self.neighbours(x, t)?;
                            if ns.is_empty() {
                                continue;
                            }
                            let next = self.kb.all(t, f, self.s)?;
                            for &(y, e) in ns.iter() {
                                let d = self.union(dep, e)?;
                                self.add(y, next, d)?;
                            }
                        }
                    }
                    if self.kb.counted.is_counted_role(r) {
                        let comp = self.kb.counted.role_comp_of[(r / 2) as usize];
                        if self.st.nodes[x as usize]
                            .count_plans
                            .iter()
                            .any(|p| p.comp == comp)
                        {
                            self.push_count_dirty(x, comp)?;
                        }
                    }
                }
            }
            Con::AllNfa(q, f) => {
                if self.kb.nfa_accept[q as usize] {
                    self.add(x, f, dep)?;
                }
                let count = self.kb.nfa_trans[q as usize].len();
                if count > 0 {
                    let node = &self.st.nodes[x as usize];
                    let has_edges = node.parent != u32::MAX
                        || !node.children.is_empty()
                        || !node.links.is_empty()
                        || !node.self_roles.is_empty();
                    for at in 0..count {
                        let (s, q2) = self.kb.nfa_trans[q as usize][at];
                        if !has_edges && !self.kb.reflexive[s as usize] {
                            continue;
                        }
                        let ns = self.neighbours(x, s)?;
                        if ns.is_empty() {
                            continue;
                        }
                        let next = self.kb.all_nfa(q2, f, self.s)?;
                        for &(y, e) in ns.iter() {
                            let d = self.union(dep, e)?;
                            self.add(y, next, d)?;
                        }
                    }
                }
            }
            Con::SelfRole(r) => {
                self.add_self(x, r, dep)?;
            }
            Con::Data(a) => {
                if let DataAtom::AtLeast(d, n, _) = self.kb.data_atoms[a as usize]
                    && n >= 1
                {
                    for at in 0..self.kb.data_sup[d].len() {
                        let sup_d = self.kb.data_sup[d][at];
                        for di in 0..self.kb.data_domains[sup_d].len() {
                            let dom = self.kb.data_domains[sup_d][di];
                            self.add(x, dom, dep)?;
                        }
                    }
                }
                self.push_data_dirty(x)?;
            }
            Con::Least(1, r, q) if matches!(self.kb.cons[q as usize], Con::Nom(_)) => {
                if let Con::Nom(i) = self.kb.cons[q as usize] {
                    let z = self.rep(self.st.nom_node[i as usize]);
                    let dz = self.dep_of(z, q).unwrap_or(0);
                    let d = self.union(dep, dz)?;
                    self.add_edge(x, z, r, d)?;
                    if self.kb.counted.is_counted_role(r) {
                        let comp = self.kb.counted.role_comp_of[(r / 2) as usize];
                        self.push_count_dirty(x, comp)?;
                    }
                }
            }
            Con::Least(_, r, _) => {
                if self.kb.counted.is_counted_role(r) {
                    let comp = self.kb.counted.role_comp_of[(r / 2) as usize];
                    self.push_count_dirty(x, comp)?;
                } else {
                    self.push_least(x, c)?;
                }
            }
            Con::Most(_, r, _) => {
                if self.kb.counted.is_counted_role(r) {
                    let comp = self.kb.counted.role_comp_of[(r / 2) as usize];
                    self.push_count_dirty(x, comp)?;
                } else {
                    self.push_dirty(x)?;
                }
            }
            Con::Top | Con::Bot | Con::Not(_) | Con::NotNom(_) | Con::NotSelfRole(_) => {}
        }
        Ok(())
    }

    /// Fires any `IfSome(r, target, rest)` on `from` whose `target` (`Atom`, `Nom`, or `TOP`)
    /// holds on `to`.
    fn fire_some_guards_for_edge(
        &mut self,
        from: u32,
        to: u32,
        r: u32,
        edge_dep: u32,
    ) -> Result<(), Stop> {
        let sg = &self.st.nodes[from as usize].some_guards;
        if sg.is_empty() {
            return Ok(());
        }
        let start = sg.partition_point(|e| e.0 < r);
        let end = sg.partition_point(|e| e.0 <= r);
        if start == end {
            return Ok(());
        }
        // add queues expansion, so this guard range stays stable during dispatch.
        for at in start..end {
            self.s.scan_step()?;
            let (_, target, rest, dg) = self.st.nodes[from as usize].some_guards[at];
            let db = if target == TOP {
                Some(0)
            } else {
                self.dep_of(to, target)
            };
            if let Some(db) = db {
                let d = self.union(dg, edge_dep)?;
                let d = self.union(d, db)?;
                self.add(from, rest, d)?;
            }
        }
        Ok(())
    }

    /// Fires any `IfSome(r, target_con, rest)` on neighbours of `y` (and `y` itself) when `y`
    /// gains `target_con` (`Atom(_)` or `Nom(_)`).
    fn fire_some_guards_for_target(
        &mut self,
        y: u32,
        target_con: u32,
        dt: u32,
    ) -> Result<(), Stop> {
        let fire_on = |search: &mut Self, target: u32, r: u32, edge_dep: u32| -> Result<(), Stop> {
            let sg = &search.st.nodes[target as usize].some_guards;
            if sg.is_empty() {
                return Ok(());
            }
            let start = sg.partition_point(|e| (e.0, e.1) < (r, target_con));
            let end = sg.partition_point(|e| (e.0, e.1) <= (r, target_con));
            if start == end {
                return Ok(());
            }
            // add queues expansion. It cannot insert guards or change edges here.
            for at in start..end {
                search.s.scan_step()?;
                let (_, _, rest, dg) = search.st.nodes[target as usize].some_guards[at];
                let d = search.union(dg, edge_dep)?;
                let d = search.union(d, dt)?;
                search.add(target, rest, d)?;
            }
            Ok(())
        };
        // Self-loops (explicit or reflexive)
        if !self.st.nodes[y as usize].some_guards.is_empty() {
            for at in 0..self.st.nodes[y as usize].some_guards.len() {
                self.s.scan_step()?;
                let (r, target, rest, dg) = self.st.nodes[y as usize].some_guards[at];
                if target != target_con {
                    continue;
                }
                if let Some(es) = self.self_dep(y, r) {
                    let d = self.union(dg, es)?;
                    let d = self.union(d, dt)?;
                    self.add(y, rest, d)?;
                }
            }
        }
        // Parent: edge `(parent -> y, r)` is in `y.up`
        let parent = self.st.nodes[y as usize].parent;
        if parent != u32::MAX && !self.st.nodes[parent as usize].some_guards.is_empty() {
            for at in 0..self.st.nodes[y as usize].up.len() {
                self.s.scan_step()?;
                let (r, e) = self.st.nodes[y as usize].up[at];
                fire_on(self, parent, r, e)?;
            }
        }
        // Children: edge `(y -> ch, r)` is in `ch.up`, so `ch` has `inv(r)`-neighbour `y`
        for at in 0..self.st.nodes[y as usize].children.len() {
            self.s.scan_step()?;
            let ch = self.st.nodes[y as usize].children[at];
            if !self.st.nodes[ch as usize].some_guards.is_empty() {
                for at in 0..self.st.nodes[ch as usize].up.len() {
                    self.s.scan_step()?;
                    let (r, e) = self.st.nodes[ch as usize].up[at];
                    fire_on(self, ch, inv(r), e)?;
                }
            }
        }
        // Graph links: `(u, r, e)` in `y.links` means `(y -> u, r)`, so `u` has `inv(r)`-neighbour `y`
        if !self.st.nodes[y as usize].links.is_empty() {
            for at in 0..self.st.nodes[y as usize].links.len() {
                self.s.scan_step()?;
                let (u, r, e) = self.st.nodes[y as usize].links[at];
                if !self.st.nodes[u as usize].pruned
                    && !self.st.nodes[u as usize].some_guards.is_empty()
                {
                    fire_on(self, u, inv(r), e)?;
                }
            }
        }
        Ok(())
    }

    fn propagate_edge_universals(
        &mut self,
        from: u32,
        to: u32,
        new: &[u32],
        flip: bool,
        dep: u32,
    ) -> Result<(), Stop> {
        let over = |t: u32| if flip { inv(t) } else { t };
        let mut mask = 0u64;
        for &t in new {
            self.s.scan_step()?;
            mask |= 1 << (t % 64);
            self.fire_some_guards_for_edge(from, to, over(t), dep)?;
        }
        // Include every new superrole. Check hits exactly in the edge direction.
        let scratch = self.s;
        let added = |r| -> Result<bool, ScanStop> {
            let t = over(r);
            if mask & (1 << (t % 64)) == 0 {
                return Ok(false);
            }
            scratch.scan_any(new, |&role| Ok(role == t))
        };
        // Self-edges use add_self. Only the target label changes in this loop.
        debug_assert_ne!(from, to);
        for at in 0..self.st.nodes[from as usize].label.len() {
            self.s.scan_step()?;
            let (c, d) = self.st.nodes[from as usize].label[at];
            match self.kb.cons[c as usize] {
                Con::All(r2, f) if self.kb.nfa_start[r2 as usize] == u32::MAX => {
                    if added(r2)? {
                        let d = self.union(d, dep)?;
                        self.add(to, f, d)?;
                    }
                    for at in 0..self.kb.trans_sub[r2 as usize].len() {
                        self.s.scan_step()?;
                        let t = self.kb.trans_sub[r2 as usize][at];
                        if added(t)? {
                            let next = self.kb.all(t, f, self.s)?;
                            let d = self.union(d, dep)?;
                            self.add(to, next, d)?;
                        }
                    }
                }
                Con::AllNfa(q, f) => {
                    let count = self.kb.nfa_trans[q as usize].len();
                    for at in 0..count {
                        self.s.scan_step()?;
                        let (s, q2) = self.kb.nfa_trans[q as usize][at];
                        if added(s)? {
                            let next = self.kb.all_nfa(q2, f, self.s)?;
                            let d = self.union(d, dep)?;
                            self.add(to, next, d)?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Adds `r` and the properties above it to the tree edge from the parent of `y`.
    fn link(&mut self, y: u32, r: u32, dep: u32) -> Result<(), Stop> {
        let parent = self.st.nodes[y as usize].parent;
        let mut new = Leased::new(&self.mem);
        for at in 0..self.kb.sup[r as usize].len() {
            let t = self.kb.sup[r as usize][at];
            if let Err(pos) = self.st.nodes[y as usize]
                .up
                .binary_search_by_key(&t, |e| e.0)
            {
                self.insertion(y, pos, Edit::Up)?.up.insert(pos, (t, dep));
                new.push(t, &mut self.mem, self.s)?;
            }
        }
        if new.is_empty() {
            return Ok(());
        }
        self.invalidate_blocking(y);
        self.tick()?;
        for &t in new.iter() {
            if self.kb.asymmetric[t as usize]
                && let Some(other) = self.edge_dep(y, inv(t))
            {
                let d = self.union(dep, other)?;
                return self.clash_on(y, d);
            }
            for at in 0..self.kb.disjoint_roles[t as usize].len() {
                let u = self.kb.disjoint_roles[t as usize][at];
                if let Some(other) = self.edge_dep(y, u) {
                    let d = self.union(dep, other)?;
                    return self.clash_on(y, d);
                }
            }
            for at in 0..self.kb.range[t as usize].len() {
                let c = self.kb.range[t as usize][at];
                self.add(y, c, dep)?;
            }
            for at in 0..self.kb.range[inv(t) as usize].len() {
                let c = self.kb.range[inv(t) as usize][at];
                self.add(parent, c, dep)?;
            }
            if self.kb.functional[t as usize] {
                let most = self.kb.most(1, t, TOP, self.s)?;
                self.add(parent, most, 0)?;
            }
            if self.kb.functional[inv(t) as usize] {
                let most = self.kb.most(1, inv(t), TOP, self.s)?;
                self.add(y, most, 0)?;
            }
        }
        self.propagate_edge_universals(parent, y, &new, false, dep)?;
        self.propagate_edge_universals(y, parent, &new, true, dep)?;
        if let Some(anchor) = self.nominal_parent(y) {
            for &t in new.iter() {
                self.s.scan_step()?;
                let r = inv(t);
                if self.kb.counted.is_counted_role(r) {
                    self.fire_global_observers_for_edge(y, anchor, r, dep)?;
                    self.push_count_dirty(y, self.kb.counted.role_comp_of[(r / 2) as usize])?;
                }
            }
        }
        if self.kb.counted.has_non_counted_roles() {
            self.push_dirty(parent)?;
            self.push_dirty(y)?;
        }
        Ok(())
    }

    /// Adds a non-tree graph edge `(x -> y, r)` (and its superroles) to `x.links` and `y.links`.
    fn link_graph(&mut self, x: u32, y: u32, r: u32, dep: u32) -> Result<(), Stop> {
        let mut new = Leased::new(&self.mem);
        for at in 0..self.kb.sup[r as usize].len() {
            let t = self.kb.sup[r as usize][at];
            if let Err(pos) = self.st.nodes[x as usize]
                .links
                .binary_search_by_key(&(y, t), |e| (e.0, e.1))
            {
                let nx = self.insertion(x, pos, Edit::Link)?;
                nx.links.insert(pos, (y, t, dep));
                nx.links_sig = nx.links_sig.wrapping_add(mix_pair(y, t));
                if let Err(pos2) = self.st.nodes[y as usize]
                    .links
                    .binary_search_by_key(&(x, inv(t)), |e| (e.0, e.1))
                {
                    let ny = self.insertion(y, pos2, Edit::Link)?;
                    ny.links.insert(pos2, (x, inv(t), dep));
                    ny.links_sig = ny.links_sig.wrapping_add(mix_pair(x, inv(t)));
                }
                new.push(t, &mut self.mem, self.s)?;
            }
        }
        if new.is_empty() {
            return Ok(());
        }
        self.invalidate_blocking(x);
        self.invalidate_blocking(y);
        self.tick()?;
        for &t in new.iter() {
            if self.kb.asymmetric[t as usize]
                && let Some(other) = self.link_dep(x, y, inv(t))
            {
                let d = self.union(dep, other)?;
                return self.clash_on(x, d);
            }
            for at in 0..self.kb.disjoint_roles[t as usize].len() {
                let u = self.kb.disjoint_roles[t as usize][at];
                if let Some(other) = self.link_dep(x, y, u) {
                    let d = self.union(dep, other)?;
                    return self.clash_on(x, d);
                }
            }
            for at in 0..self.kb.range[t as usize].len() {
                let c = self.kb.range[t as usize][at];
                self.add(y, c, dep)?;
            }
            for at in 0..self.kb.range[inv(t) as usize].len() {
                let c = self.kb.range[inv(t) as usize][at];
                self.add(x, c, dep)?;
            }
            if self.kb.functional[t as usize] {
                let most = self.kb.most(1, t, TOP, self.s)?;
                self.add(x, most, 0)?;
            }
            if self.kb.functional[inv(t) as usize] {
                let most = self.kb.most(1, inv(t), TOP, self.s)?;
                self.add(y, most, 0)?;
            }
        }
        self.propagate_edge_universals(x, y, &new, false, dep)?;
        self.propagate_edge_universals(y, x, &new, true, dep)?;
        let mut non_counted = false;
        for &t in new.iter() {
            if self.kb.counted.is_counted_role(t) {
                self.fire_global_observers_for_edge(x, y, t, dep)?;
                let comp = self.kb.counted.role_comp_of[(t / 2) as usize];
                self.push_count_dirty(x, comp)?;
            } else {
                non_counted = true;
            }
        }
        if non_counted {
            self.push_dirty(x)?;
            self.push_dirty(y)?;
        }
        Ok(())
    }

    /// Unified edge insertion routing self-loops, tree edges, and non-tree nominal edges.
    fn add_edge(&mut self, x: u32, y: u32, r: u32, dep: u32) -> Result<(), Stop> {
        if x == y {
            self.add_self(x, r, dep)
        } else if self.st.nodes[y as usize].parent == x {
            self.link(y, r, dep)
        } else if self.st.nodes[x as usize].parent == y {
            self.link(x, inv(r), dep)
        } else {
            self.link_graph(x, y, r, dep)
        }
    }

    fn remove_link_entry(&mut self, node_id: u32, target: u32, role: u32) -> Result<(), Stop> {
        if let Ok(pos) = self.st.nodes[node_id as usize]
            .links
            .binary_search_by_key(&(target, role), |e| (e.0, e.1))
        {
            let n = self.change(node_id, 0)?;
            n.links.remove(pos);
            n.links_sig = n.links_sig.wrapping_sub(mix_pair(target, role));
            self.invalidate_blocking(node_id);
        }
        Ok(())
    }

    fn alloc_node(&mut self, parent: u32, is_nominal: bool, nom_level: u32) -> Result<u32, Stop> {
        if self.st.nodes.len() >= NODES {
            tally!(self.kb, full_graphs);
            return Err(Stop::Over);
        }
        self.tick()?;
        let bytes = 2 * size_of::<Node>();
        self.mem.room(bytes, self.s)?;
        let (len, capacity) = (self.st.nodes.len(), self.st.nodes.capacity());
        let grown = self.queue(len, capacity, size_of::<Rc<Node>>())?;
        self.st.nodes.reserve_exact(grown - len);
        let (slen, scap) = (self.node_stamp.len(), self.node_stamp.capacity());
        let sgrown = self.queue(slen, scap, size_of::<u32>())?;
        self.node_stamp.reserve_exact(sgrown - slen);
        let y = self.st.nodes.len() as u32;
        let live = self.mem.track_live(bytes, self.s)?;
        self.st.nodes.push(Rc::new(Node {
            parent,
            up: Vec::new(),
            links: Vec::new(),
            self_roles: Vec::new(),
            label: Vec::new(),
            children: Vec::new(),
            distinct: Vec::new(),
            disj_hit: Vec::new(),
            noms: Vec::new(),
            guards: Vec::new(),
            some_guards: Vec::new(),
            proxy: None,
            count_plans: Vec::new(),
            count_assumptions: Vec::new(),
            forbidden_anchor_edges: Vec::new(),
            merged_into: u32::MAX,
            nom_level,
            is_nominal,
            pruned: false,
            sig: 0,
            label_bits: 0,
            atoms_sig: 0,
            links_sig: 0,
            bytes,
            live,
        }));
        self.node_stamp.push(self.cur_epoch);
        if parent != u32::MAX {
            self.insertion(
                parent,
                self.st.nodes[parent as usize].children.len(),
                Edit::Child,
            )?
            .children
            .push(y);
        }
        Ok(y)
    }

    fn apply_global_with_dep(&mut self, y: u32, dep: u32) -> Result<(), Stop> {
        for at in 0..self.kb.global.len() {
            let g = self.kb.global[at];
            let r = self.rep(y);
            if self.st.nodes[r as usize].pruned {
                break;
            }
            self.add(r, g, dep)?;
        }
        Ok(())
    }

    fn apply_global(&mut self, y: u32) -> Result<(), Stop> {
        self.apply_global_with_dep(y, 0)
    }

    fn make_node(&mut self, parent: u32, is_nominal: bool, nom_level: u32) -> Result<u32, Stop> {
        let y = self.alloc_node(parent, is_nominal, nom_level)?;
        self.apply_global(y)?;
        Ok(y)
    }

    fn node(&mut self, parent: u32) -> Result<u32, Stop> {
        self.make_node(parent, false, 0)
    }

    fn nom_node(&mut self, nom_level: u32) -> Result<u32, Stop> {
        self.make_node(u32::MAX, true, nom_level)
    }

    fn set_distinct(&mut self, a: u32, b: u32, dep: u32) -> Result<(), Stop> {
        if a == b {
            return self.clash_on(a, dep);
        }
        if self
            .s
            .scan_any(&self.st.nodes[a as usize].distinct, |e| Ok(e.0 == b))?
        {
            return Ok(());
        }
        self.insertion(a, self.st.nodes[a as usize].distinct.len(), Edit::Distinct)?
            .distinct
            .push((b, dep));
        self.insertion(b, self.st.nodes[b as usize].distinct.len(), Edit::Distinct)?
            .distinct
            .push((a, dep));
        Ok(())
    }

    fn requeue_node_leasts(&mut self, u: u32) -> Result<(), Stop> {
        if self.st.nodes[u as usize].pruned {
            return Ok(());
        }
        // Queueing leaves the label alone, so it can be read in place.
        for at in 0..self.st.nodes[u as usize].label.len() {
            self.s.scan_step()?;
            let c = self.st.nodes[u as usize].label[at].0;
            if let Con::Least(_, r, _) = self.kb.cons[c as usize]
                && !self.kb.counted.is_counted_role(r)
            {
                self.push_least(u, c)?;
            }
        }
        Ok(())
    }

    /// Merges two nodes in the nominal- and ancestor-preserving direction.
    fn merge(&mut self, raw_y: u32, raw_z: u32, dep: u32) -> Result<(), Stop> {
        self.tick()?;
        let y = self.rep(raw_y);
        let z = self.rep(raw_z);
        if y == z {
            return Ok(());
        }
        if let Some(d) = self.differ(y, z)? {
            let mut d = self.union(dep, d)?;
            if self.kb.counted.active {
                d = self.proxy_chain_dep(y, d)?;
            }
            return self.clash_on(z, d);
        }
        // Choose canonical (victim, survivor): nominals absorb blockables; lower
        // (nom_level, id) nominals absorb higher ones; tree parents absorb children.
        let (y, z) = {
            let ny = &self.st.nodes[y as usize];
            let nz = &self.st.nodes[z as usize];
            if ny.is_nominal && !nz.is_nominal {
                (z, y)
            } else if !ny.is_nominal && nz.is_nominal {
                (y, z)
            } else if ny.is_nominal && nz.is_nominal {
                if (ny.nom_level, y) < (nz.nom_level, z) {
                    (z, y)
                } else {
                    (y, z)
                }
            } else if nz.parent == y {
                (z, y)
            } else {
                (y, z)
            }
        };
        let y_parent = self.st.nodes[y as usize].parent;
        {
            let y_was_nom = self.st.nodes[y as usize].is_nominal;
            let ny = self.change(y, 0)?;
            ny.pruned = true;
            ny.merged_into = z;
            self.invalidate_blocking(y);
            if y_was_nom && self.kb.counted.active {
                self.blocked_dirty_from = 0;
                self.revisit_blocked_leasts();
            }
        }
        // A pruned node does not change again, so what it holds is read through this
        // reference and no part of it is copied. The reference ends with the merge, before
        // an undo could ask for the node on its own.
        let victim = Rc::clone(&self.st.nodes[y as usize]);
        let mut requeue = Leased::new(&self.mem);
        if y_parent != u32::MAX && !self.st.nodes[y_parent as usize].pruned {
            self.s
                .scan_any(&self.st.nodes[y_parent as usize].children, |_| Ok(false))?;
            self.change(y_parent, 0)?.children.retain(|&c| c != y);
            requeue.push(y_parent, &mut self.mem, self.s)?;
        }
        for &(u, r, _) in &victim.links {
            self.s.scan_step()?;
            if !self.st.nodes[u as usize].pruned {
                self.remove_link_entry(u, y, inv(r))?;
                requeue.push(u, &mut self.mem, self.s)?;
            }
        }
        // Prune all blockable descendants of `y` and clean their incident `links`
        let had_children = !victim.children.is_empty();
        let mut stack = Leased::new(&self.mem);
        for &c in &victim.children {
            self.s.scan_step()?;
            stack.push(c, &mut self.mem, self.s)?;
        }
        while let Some(w) = stack.vec.pop() {
            self.tick()?;
            if self.st.nodes[w as usize].pruned {
                continue;
            }
            self.change(w, 0)?.pruned = true;
            self.invalidate_blocking(w);
            let dead = Rc::clone(&self.st.nodes[w as usize]);
            for &(u, r, _) in &dead.links {
                self.s.scan_step()?;
                if !self.st.nodes[u as usize].pruned {
                    self.remove_link_entry(u, w, inv(r))?;
                    requeue.push(u, &mut self.mem, self.s)?;
                }
            }
            for &c in &dead.children {
                self.s.scan_step()?;
                stack.push(c, &mut self.mem, self.s)?;
            }
        }
        drop(stack);
        #[cfg(test)]
        self.kb.controls.visit(controls::Site::Merge);
        for &(u, d) in &victim.distinct {
            self.s.scan_step()?;
            let u = self.rep(u);
            let d = self.union(d, dep)?;
            if u == z {
                let d = if self.kb.counted.active {
                    self.proxy_chain_dep(y, d)?
                } else {
                    d
                };
                return self.clash_on(z, d);
            }
            if !self.st.nodes[u as usize].pruned {
                self.set_distinct(u, z, d)?;
            }
        }
        for &(c, d) in &victim.label {
            let d = self.union(d, dep)?;
            self.add(z, c, d)?;
        }
        for &(r, d) in &victim.self_roles {
            let d = self.union(d, dep)?;
            self.add_self(z, r, d)?;
        }
        if y_parent != u32::MAX && !self.st.nodes[y_parent as usize].pruned {
            let p = self.rep(y_parent);
            if !self.st.nodes[p as usize].pruned {
                for &(r, d) in &victim.up {
                    let d = self.union(d, dep)?;
                    self.add_edge(p, z, r, d)?;
                }
                self.push_dirty(p)?;
            }
        }
        for &(u, r, d) in &victim.links {
            self.s.scan_step()?;
            let u = self.rep(u);
            if !self.st.nodes[u as usize].pruned {
                let d = self.union(d, dep)?;
                self.add_edge(z, u, r, d)?;
            }
        }
        drop(victim);
        if had_children {
            requeue.push(z, &mut self.mem, self.s)?;
        }
        dl_rules::sort_polled(&mut requeue.vec, &mut |_| self.s.scan_step())?;
        let mut previous = None;
        for &u in requeue.iter() {
            if previous.replace(u) == Some(u) {
                continue;
            }
            let u = self.rep(u);
            if self.kb.counted.active {
                self.requeue_node_counted(u)?;
            }
            if self.kb.counted.has_non_counted_roles() {
                self.requeue_node_leasts(u)?;
                if !self.st.nodes[u as usize].pruned {
                    self.push_dirty(u)?;
                }
            }
        }
        if self.kb.counted.active {
            self.requeue_node_counted(z)?;
        }
        if self.kb.counted.has_non_counted_roles() {
            self.push_dirty(z)?;
        }
        Ok(())
    }

    fn requeue_node_counted(&mut self, u: u32) -> Result<(), Stop> {
        if self.st.nodes[u as usize].pruned {
            return Ok(());
        }
        let mut comps = Leased::new(&self.mem);
        let node = &self.st.nodes[u as usize];
        for &(c, _) in &node.label {
            self.s.scan_step()?;
            match self.kb.cons[c as usize] {
                Con::Least(_, r, _) | Con::Most(_, r, _) if self.kb.counted.is_counted_role(r) => {
                    let comp = self.kb.counted.role_comp_of[(r / 2) as usize];
                    comps.push(comp, &mut self.mem, self.s)?;
                }
                _ => {}
            }
        }
        for p in &node.count_plans {
            comps.push(p.comp, &mut self.mem, self.s)?;
        }
        for &(_, r, _) in &node.links {
            self.s.scan_step()?;
            if self.kb.counted.is_counted_role(r) {
                let comp = self.kb.counted.role_comp_of[(r / 2) as usize];
                comps.push(comp, &mut self.mem, self.s)?;
            }
        }
        dl_rules::sort_polled(&mut comps.vec, &mut |_| self.s.scan_step())?;
        let mut previous = None;
        for &comp in comps.iter() {
            if previous.replace(comp) != Some(comp) {
                self.push_count_dirty(u, comp)?;
            }
        }
        Ok(())
    }

    /// Collects a greedy maximal clique of pairwise-distinct nominal `r`-neighbours of `x`
    /// that satisfy `q`.
    fn nominal_clique(&mut self, x: u32, r: u32, q: u32) -> Result<Leased<(u32, u32)>, Stop> {
        let mut clique = Leased::new(&self.mem);
        let ns = self.neighbours(x, r)?;
        for &(y, e) in ns.iter() {
            if !self.st.nodes[y as usize].is_nominal {
                continue;
            }
            if q != TOP && !self.has(y, q) {
                continue;
            }
            #[cfg(test)]
            self.kb.controls.visit(controls::Site::NominalClique);
            if !self
                .s
                .scan_any(clique.iter(), |&(a, _)| Ok(!self.differ_fast(a, y)?))?
            {
                clique.push((y, e), &mut self.mem, self.s)?;
            }
        }
        Ok(clique)
    }

    fn apply_nn(&mut self, x: u32, r: u32, q: u32, m: u32, dep: u32) -> Result<(), Stop> {
        let x = self.rep(x);
        if self.st.nodes[x as usize].pruned {
            return Ok(());
        }
        let existing = self.nominal_clique(x, r, q)?;
        let need = (m as usize).saturating_sub(existing.len());
        let next_level = self.st.nodes[x as usize].nom_level + 1;
        let mut fresh = Leased::new(&self.mem);
        fresh.reserve(need, &mut self.mem, self.s)?;
        for _ in 0..need {
            let v = self.nom_node(next_level)?;
            self.add_edge(x, v, r, dep)?;
            self.add(v, q, dep)?;
            fresh.push(v, &mut self.mem, self.s)?;
            #[cfg(test)]
            self.kb.controls.visit(controls::Site::NewNominals);
        }
        for &v in fresh.iter() {
            for &(a, _) in existing.iter() {
                self.set_distinct(v, a, dep)?;
            }
        }
        for (i, &a) in fresh.iter().enumerate() {
            for &b in &fresh[i + 1..] {
                self.set_distinct(a, b, dep)?;
            }
        }
        let most_c = self.kb.most(u64::from(m), r, q, self.s)?;
        self.add(x, most_c, dep)?;
        self.push_dirty(x)?;
        Ok(())
    }

    fn apply(&mut self, alt: Alt, dep: u32) -> Result<(), Stop> {
        match alt {
            Alt::Add(x, c) => self.add(x, c, dep),
            Alt::Merge(y, z) => self.merge(y, z, dep),
            Alt::NnRule(x, r, q, m) => self.apply_nn(x, r, q, m, dep),
            Alt::Distinct(a, b, comp) => {
                let a = self.rep(a);
                let b = self.rep(b);
                self.set_distinct(a, b, dep)?;
                if self.kb.counted.active {
                    self.requeue_node_counted(a)?;
                    self.requeue_node_counted(b)?;
                    let _ = comp;
                }
                Ok(())
            }
            Alt::AddAnchorEdge(src, anchor, r, comp) => {
                let src = self.rep(src);
                let anchor = self.rep(anchor);
                if self.st.nodes[src as usize].pruned || self.st.nodes[anchor as usize].pruned {
                    return Ok(());
                }
                self.add_edge(src, anchor, r, dep)?;
                self.push_count_dirty(src, comp)?;
                Ok(())
            }
            Alt::ForbidAnchorEdge(src, anchor, r, comp) => {
                let src = self.rep(src);
                let anchor = self.rep(anchor);
                if self.st.nodes[src as usize].pruned {
                    return Ok(());
                }
                let entry = (comp, anchor, r);
                if !self.st.nodes[src as usize]
                    .forbidden_anchor_edges
                    .contains(&entry)
                {
                    self.change(src, ENTRY)?.forbidden_anchor_edges.push(entry);
                }
                self.push_count_dirty(src, comp)?;
                Ok(())
            }
            Alt::InstallCountPlan { source, comp, plan } => {
                let src = self.rep(source);
                if self.st.nodes[src as usize].pruned {
                    return Ok(());
                }
                let mut clone_bytes = plan
                    .anchor_slots
                    .len()
                    .saturating_mul(size_of::<AnchorSlot>());
                for (si, slot) in plan.anchor_slots.iter().enumerate() {
                    if si > 0 && si.is_multiple_of(32) {
                        self.poll_counted_step()?;
                    }
                    clone_bytes = clone_bytes.saturating_add(slot.heap_bytes());
                }
                self.mem.take(clone_bytes, self.s)?;
                let mut slots = Vec::with_capacity(plan.anchor_slots.len());
                for (si, slot) in plan.anchor_slots.iter().enumerate() {
                    if si > 0
                        && si.is_multiple_of(32)
                        && let Err(stop) = self.poll_counted_step()
                    {
                        drop(slots);
                        self.mem.give(clone_bytes);
                        return Err(stop);
                    }
                    slots.push(slot.clone());
                }
                self.install_count_plan(
                    src,
                    comp,
                    &plan.shared,
                    slots,
                    clone_bytes,
                    plan.enum_complete,
                    plan.interface_sig,
                    dep,
                    true,
                )
            }
            Alt::CountSupportCut {
                source,
                comp,
                interface_sig,
                keys,
                cut_idx,
            } => {
                let source = self.rep(source);
                if self.st.nodes[source as usize].pruned {
                    return Ok(());
                }
                for pos_key in &keys.keys[..cut_idx] {
                    self.record_count_assumption(
                        source,
                        comp,
                        interface_sig,
                        pos_key.clone(),
                        ColumnAssumption::Positive,
                        dep,
                    )?;
                }
                self.record_count_assumption(
                    source,
                    comp,
                    interface_sig,
                    keys.keys[cut_idx].clone(),
                    ColumnAssumption::Zero,
                    dep,
                )?;
                self.push_count_dirty(source, comp)?;
                Ok(())
            }
        }
    }

    fn alt_heap_bytes(alt: &Alt) -> usize {
        match alt {
            Alt::Add(..)
            | Alt::Merge(..)
            | Alt::NnRule(..)
            | Alt::Distinct(..)
            | Alt::AddAnchorEdge(..)
            | Alt::ForbidAnchorEdge(..)
            // `PendingCountPlan`, `SharedCountPlanData`, and `TrackedSupportKeys` hold live
            // RAII charges on `Ledger::nodes` through installation, undo, and final drop.
            | Alt::InstallCountPlan { .. }
            | Alt::CountSupportCut { .. } => 0,
        }
    }

    /// Takes the first of two alternatives and keeps the other for a clash that depends on it.
    fn choose(&mut self, two: [Alt; 2], base: u32) -> Result<(), Stop> {
        let mut alts = Leased::new(&self.mem);
        alts.reserve(two.len(), &mut self.mem, self.s)?;
        alts.vec.extend(two);
        self.choose_leased(alts, base)
    }

    /// [`Search::choose`] on alternatives whose buffer is debited already.
    fn choose_leased(&mut self, alts: Leased<Alt>, base: u32) -> Result<(), Stop> {
        let (alts, bytes) = alts.into_parts(&mut self.mem);
        self.choose_inner(alts, base, None, bytes)
    }

    /// Takes the first of `alts`, whose buffer the caller has debited with `pre_admitted`
    /// bytes. The debit passes to the choice, which adds its own size to it.
    fn choose_inner(
        &mut self,
        alts: Vec<Alt>,
        base: u32,
        count_support_meta: Option<(u32, u32, u64, u64, u64)>,
        pre_admitted: usize,
    ) -> Result<(), Stop> {
        if let Err(e) = self.tick() {
            if pre_admitted > 0 {
                self.mem.give(pre_admitted);
            }
            return Err(e);
        }
        let Some(first) = alts.first().cloned() else {
            if pre_admitted > 0 {
                self.mem.give(pre_admitted);
            }
            return Err(Stop::Clash(base));
        };
        if alts.len() == 1 {
            drop(alts);
            if pre_admitted > 0 {
                self.mem.give(pre_admitted);
            }
            return self.apply(first, base);
        }
        let extra: usize = alts.iter().map(Self::alt_heap_bytes).sum();
        let total_bytes = alts
            .capacity()
            .saturating_mul(size_of::<Alt>())
            .max(pre_admitted)
            .saturating_add(2 * size_of::<Choice>())
            .saturating_add(extra);
        let need_more = total_bytes.saturating_sub(pre_admitted);
        if need_more > 0
            && let Err(e) = self.mem.take(need_more, self.s)
        {
            if pre_admitted > 0 {
                self.mem.give(pre_admitted);
            }
            return Err(Stop::Fail(e));
        }
        let bytes = pre_admitted.saturating_add(need_more);
        self.next_epoch = self.next_epoch.wrapping_add(1);
        if self.next_epoch == 0 {
            self.mem.give(bytes);
            return Err(Stop::Over);
        }
        let epoch = self.next_epoch;
        self.cur_epoch = epoch;
        self.stack.push(Choice {
            epoch,
            saved_nodes_len: self.st.nodes.len(),
            saved_leasts_head: self.st.leasts_head,
            saved_early_leasts_len: self.st.early_leasts.len(),
            saved_early_leasts_head: self.st.early_leasts_head,
            saved_node_trail: self.node_trail.len(),
            saved_or_trail: self.or_trail.len(),
            saved_dirty_trail: self.dirty_trail.len(),
            saved_least_trail: self.least_trail.len(),
            saved_count_dirty_trail: self.st.count.dirty_trail.len(),
            saved_used_blocking: self.st.count.used_blocking,
            count_support_meta,
            alts,
            next: 1,
            base,
            failed: 0,
            bytes,
        });
        let level = self.stack.len() as u32;
        let dep = self.deps.with(base, level, &mut self.mem, self.s)?;
        self.apply(first, dep)
    }

    fn reset_blockers(&mut self) {
        self.blocked_seen = Blockers::new(self.s.meter);
        self.blocked_by_atoms = Blockers::new(self.s.meter);
        self.blocked_valid_len = 0;
    }

    fn undo_to(&mut self, choice: &Choice) {
        self.reset_blockers();
        self.blocked_dirty_from = 0;
        self.leasts_scan = 0;
        self.first_blocked_least = usize::MAX;
        self.last_blocked_node = 0;
        self.st.agenda.clear();
        self.st.o_queue.clear();
        self.st.data_dirty.clear();
        self.st.dirty_det.clear();
        while self.node_trail.len() > choice.saved_node_trail {
            let NodeUndo { node, edit, value } = self.node_trail.pop().unwrap();
            let x = node as usize;
            if matches!(edit, Edit::Snapshot) {
                self.st.nodes[x] = self.snapshots.pop().unwrap();
                self.node_stamp[x] = value;
                continue;
            }
            let node = Rc::get_mut(&mut self.st.nodes[x]).expect("private node restored");
            let at = value as usize;
            match edit {
                Edit::Snapshot => unreachable!(),
                Edit::Label { clear_bit } => {
                    let (c, _) = node.label.remove(at);
                    node.sig = node.sig.wrapping_sub(mix(c));
                    if clear_bit {
                        node.label_bits &= !(1 << (c % 64));
                    }
                    if let Con::Atom(a) = self.kb.cons[c as usize]
                        && (a as usize) < self.kb.atoms.len()
                    {
                        node.atoms_sig = node.atoms_sig.wrapping_sub(mix(a));
                    }
                }
                Edit::Link => {
                    let (y, r, _) = node.links.remove(at);
                    node.links_sig = node.links_sig.wrapping_sub(mix_pair(y, r));
                }
                Edit::Up => {
                    node.up.remove(at);
                }
                Edit::SelfRole => {
                    node.self_roles.remove(at);
                }
                Edit::Child => {
                    node.children.remove(at);
                }
                Edit::Distinct => {
                    node.distinct.remove(at);
                }
                Edit::Disjoint => {
                    node.disj_hit.remove(at);
                }
                Edit::Guard => {
                    node.guards.remove(at);
                }
                Edit::SomeGuard => {
                    node.some_guards.remove(at);
                }
            }
            node.bytes -= ENTRY;
            node.live.set(node.live.get() - ENTRY);
        }
        self.st.nodes.truncate(choice.saved_nodes_len);
        self.node_stamp.truncate(choice.saved_nodes_len);
        while self.or_trail.len() > choice.saved_or_trail {
            match self.or_trail.pop().unwrap() {
                VecUndo::Push => {
                    self.st.ors.pop();
                }
                VecUndo::Pop(item) => self.st.ors.push(item),
                VecUndo::Set(i, item) => self.st.ors[i] = item,
            }
        }
        while self.dirty_trail.len() > choice.saved_dirty_trail {
            match self.dirty_trail.pop().unwrap() {
                VecUndo::Push => {
                    self.st.dirty.pop();
                }
                VecUndo::Pop(item) => self.st.dirty.push(item),
                VecUndo::Set(i, item) => self.st.dirty[i] = item,
            }
        }
        while self.least_trail.len() > choice.saved_least_trail {
            match self.least_trail.pop().unwrap() {
                VecUndo::Push => {
                    self.st.leasts.pop();
                }
                VecUndo::Pop(item) => self.st.leasts.push(item),
                VecUndo::Set(i, item) => self.st.leasts[i] = item,
            }
        }
        while self.st.count.dirty_trail.len() > choice.saved_count_dirty_trail {
            match self.st.count.dirty_trail.pop().unwrap() {
                VecUndo::Push => {
                    self.st.count.dirty.pop();
                }
                VecUndo::Pop(item) => self.st.count.dirty.push(item),
                VecUndo::Set(i, item) => self.st.count.dirty[i] = item,
            }
        }
        self.st.leasts_head = choice.saved_leasts_head;
        self.st.count.used_blocking = choice.saved_used_blocking;
        self.leasts_scan = self.st.leasts_head;
        self.first_blocked_least = usize::MAX;
        self.last_blocked_node = 0;
        self.st.early_leasts.truncate(choice.saved_early_leasts_len);
        self.st.early_leasts_head = choice.saved_early_leasts_head;
    }

    /// Returns to the latest choice that a clash depends on and takes its next
    /// alternative. `false` when the clash depends on no choice.
    fn retreat(&mut self, mut clash: u32) -> Result<bool, Stop> {
        loop {
            self.tick()?;
            #[cfg(test)]
            if self.kb.controls.fault == controls::Fault::DropLatestDependency
                && let Some(level) = self.deps.latest(clash)
            {
                clash = self.deps.without(clash, level, &mut self.mem, self.s)?;
            }
            let chronological = self.kb.chronological();
            let latest = if chronological {
                // The newest live choice, whatever the clash says it depends on.
                (!self.stack.is_empty()).then_some(self.stack.len() as u32)
            } else {
                self.deps.latest(clash)
            };
            #[cfg(test)]
            if latest.map_or(0, |level| level as usize) < self.stack.len() {
                tally!(self.kb, backjumps);
            }
            let Some(level) = latest else {
                self.st.count.last_clash_node = None;
                return Ok(false);
            };
            let clash_node = self.st.count.last_clash_node.take();
            while self.stack.len() > level as usize {
                if let Some(dropped) = self.stack.pop() {
                    self.mem.give(dropped.bytes);
                }
            }
            let rest = self.deps.without(clash, level, &mut self.mem, self.s)?;
            // Sound single-column local-clash learning: when Branch 0 (`InstallCountPlan`)
            // fails strictly inside one proxy child's subtree while neither `source` nor any
            // nominal node was modified since Branch 0 began, that column is locally
            // unsatisfiable under this interface & choice epoch independently of all siblings.
            let learned_cut: Option<(u32, u32, u64, SemanticRegionKey)> = if let Some(choice) =
                self.stack.last()
                && !chronological
                && choice.next == 1
                && let Some((src, comp, iface_sig, saved_sig, saved_nom_mut)) =
                    choice.count_support_meta
                && self.st.count.nom_mutations == saved_nom_mut
                && (src as usize) < self.st.nodes.len()
                && self.st.nodes[src as usize].sig == saved_sig
                && let Some(mut cur) = clash_node
            {
                let mut found = None;
                let mut hops = 0usize;
                while cur != u32::MAX && (cur as usize) < self.st.nodes.len() && hops < NODES {
                    hops += 1;
                    let p = self.st.nodes[cur as usize].parent;
                    if p == src {
                        if let Some(pe) = &self.st.nodes[cur as usize].proxy
                            && pe.owner == src
                            && pe.comp == comp
                        {
                            found = Some((src, comp, iface_sig, pe.region.clone()));
                        }
                        break;
                    }
                    cur = p;
                }
                found
            } else {
                None
            };

            let learned_cut_alt = if let Some((src, comp, iface_sig, zero)) = learned_cut {
                let cut_bytes = size_of::<TrackedSupportKeys>()
                    .saturating_add(2 * size_of::<usize>())
                    .saturating_add(size_of::<SemanticRegionKey>())
                    .saturating_add(zero.heap_bytes());
                let live = self.mem.track_live(cut_bytes, self.s)?;
                let keys = Rc::new(TrackedSupportKeys {
                    keys: vec![zero].into_boxed_slice(),
                    bytes: cut_bytes,
                    live,
                });
                Some(Alt::CountSupportCut {
                    source: src,
                    comp,
                    interface_sig: iface_sig,
                    keys,
                    cut_idx: 0,
                })
            } else {
                None
            };

            let Some(choice) = self.stack.last_mut() else {
                return Ok(false);
            };
            if let Some(cut_alt) = learned_cut_alt {
                choice.alts.truncate(1);
                choice.alts.push(cut_alt);
                tally!(self.kb, learned_cuts);
            }
            let failed = self
                .deps
                .union(choice.failed, rest, &mut self.mem, self.s)?;
            choice.failed = failed;
            let alt = choice.alts[choice.next].clone();
            choice.next += 1;
            let base = choice.base;
            let last = choice.next == choice.alts.len();
            let dep = if last {
                let Some(choice) = self.stack.pop() else {
                    return Ok(false);
                };
                self.undo_to(&choice);
                self.mem.give(choice.bytes);
                self.cur_epoch = self.stack.last().map_or(0, |c| c.epoch);
                if self.cur_epoch == 0 {
                    self.node_trail.clear();
                    self.snapshots.clear();
                    self.or_trail.clear();
                    self.dirty_trail.clear();
                    self.least_trail.clear();
                    self.st.count.dirty_trail.clear();
                }
                self.union(base, failed)?
            } else {
                let snap = Choice {
                    epoch: choice.epoch,
                    saved_nodes_len: choice.saved_nodes_len,
                    saved_leasts_head: choice.saved_leasts_head,
                    saved_early_leasts_len: choice.saved_early_leasts_len,
                    saved_early_leasts_head: choice.saved_early_leasts_head,
                    saved_node_trail: choice.saved_node_trail,
                    saved_or_trail: choice.saved_or_trail,
                    saved_dirty_trail: choice.saved_dirty_trail,
                    saved_least_trail: choice.saved_least_trail,
                    saved_count_dirty_trail: choice.saved_count_dirty_trail,
                    saved_used_blocking: choice.saved_used_blocking,
                    count_support_meta: None,
                    alts: Vec::new(),
                    next: 0,
                    base: 0,
                    failed: 0,
                    bytes: 0,
                };
                self.undo_to(&snap);
                self.cur_epoch = snap.epoch;
                self.deps.with(base, level, &mut self.mem, self.s)?
            };
            match self.apply(alt, dep) {
                Ok(()) => return Ok(true),
                Err(Stop::Clash(next)) => clash = next,
                Err(e) => return Err(e),
            }
        }
    }

    fn merge_alt(&self, x: u32, parent: u32, a: u32, b: u32) -> Alt {
        let na = &self.st.nodes[a as usize];
        let nb = &self.st.nodes[b as usize];
        if na.is_nominal && !nb.is_nominal {
            Alt::Merge(b, a)
        } else if !na.is_nominal && nb.is_nominal {
            Alt::Merge(a, b)
        } else if na.is_nominal && nb.is_nominal {
            if (na.nom_level, a) < (nb.nom_level, b) {
                Alt::Merge(b, a)
            } else {
                Alt::Merge(a, b)
            }
        } else if a == x && b == parent || b == x && a == parent {
            Alt::Merge(x, parent)
        } else if a == x {
            Alt::Merge(b, x)
        } else if b == x {
            Alt::Merge(a, x)
        } else if a == parent {
            Alt::Merge(b, a)
        } else if b == parent {
            Alt::Merge(a, b)
        } else {
            Alt::Merge(a.max(b), a.min(b))
        }
    }

    /// Collects a deterministic subset of `n + 1` qualifying `r`-neighbours of `x` (those
    /// holding `q`) without scanning or allocating beyond `n + 1`. By pigeonhole, every
    /// satisfying interpretation must identify at least one pair inside any `n + 1` subset.
    fn collect_most_witnesses(
        &mut self,
        x: u32,
        r: u32,
        q: u32,
        n: u64,
        d0: u32,
    ) -> Result<Option<(Leased<u32>, u32)>, Stop> {
        let target = usize::try_from(n).unwrap_or(usize::MAX).saturating_add(1);
        let mut counted = Leased::new(&self.mem);
        let mut base = d0;
        let mut seen = 0usize;
        let push_cand = |search: &mut Self,
                         y: u32,
                         e: u32,
                         counted: &mut Leased<u32>,
                         base: &mut u32|
         -> Result<bool, Stop> {
            let d = if q == TOP {
                Some(0)
            } else {
                search.dep_of(y, q)
            };
            if let Some(d) = d {
                if counted.len() == counted.vec.capacity() {
                    let next = counted.len().max(4).saturating_mul(2).min(target);
                    counted.reserve(next - counted.len(), &mut search.mem, search.s)?;
                }
                counted.push(y, &mut search.mem, search.s)?;
                *base = search.union(*base, e)?;
                *base = search.union(*base, d)?;
                if counted.len() == target {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        if let Some(e) = self.self_dep(x, r)
            && push_cand(self, x, e, &mut counted, &mut base)?
        {
            return Ok(Some((counted, base)));
        }
        let parent = self.st.nodes[x as usize].parent;
        if parent != u32::MAX
            && let Some(e) = self.edge_dep(x, inv(r))
            && push_cand(self, parent, e, &mut counted, &mut base)?
        {
            return Ok(Some((counted, base)));
        }
        let n_ch = self.st.nodes[x as usize].children.len();
        for idx in 0..n_ch {
            self.scan_tick(&mut seen)?;
            let y = self.st.nodes[x as usize].children[idx];
            if let Some(e) = self.edge_dep(y, r)
                && push_cand(self, y, e, &mut counted, &mut base)?
            {
                return Ok(Some((counted, base)));
            }
        }
        let n_lk = self.st.nodes[x as usize].links.len();
        for idx in 0..n_lk {
            self.scan_tick(&mut seen)?;
            let (y, r2, e) = self.st.nodes[x as usize].links[idx];
            if r2 == r
                && !self.st.nodes[y as usize].pruned
                && push_cand(self, y, e, &mut counted, &mut base)?
            {
                return Ok(Some((counted, base)));
            }
        }
        Ok(None)
    }

    /// Finds the first `r`-neighbour of `x` that has neither `q` nor `not` (nor a disjoint
    /// class/individual excluding `q`) in its label, returning `None` when `x` has at most
    /// `n` `r`-neighbours compatible with `q` (so `≤n r.q` cannot be violated).
    fn find_choose_neighbour(
        &mut self,
        x: u32,
        r: u32,
        q: u32,
        not: u32,
        n: u64,
    ) -> Result<Option<(u32, u32)>, Stop> {
        let mut seen = 0usize;
        let mut possible = 0usize;
        let mut first_open: Option<(u32, u32)> = None;
        let need = usize::try_from(n).unwrap_or(usize::MAX).saturating_add(1);
        let mut consider = |search: &Self, y: u32, e: u32| -> Result<bool, ScanStop> {
            if search.has_or_disjoint(y, not)? {
                return Ok(false);
            }
            possible += 1;
            if first_open.is_none() && !search.has(y, q) {
                first_open = Some((y, e));
            }
            Ok(possible >= need && first_open.is_some())
        };
        if let Some(e) = self.self_dep(x, r)
            && consider(self, x, e)?
        {
            return Ok(first_open);
        }
        let parent = self.st.nodes[x as usize].parent;
        if parent != u32::MAX
            && let Some(e) = self.edge_dep(x, inv(r))
            && consider(self, parent, e)?
        {
            return Ok(first_open);
        }
        let n_ch = self.st.nodes[x as usize].children.len();
        for idx in 0..n_ch {
            self.scan_tick(&mut seen)?;
            let y = self.st.nodes[x as usize].children[idx];
            if let Some(e) = self.edge_dep(y, r)
                && consider(self, y, e)?
            {
                return Ok(first_open);
            }
        }
        // The model has a copy of a tree node for each path to it, so the number of nodes
        // does not bound the neighbours of a nominal, and the `NN`-rule waits for the class
        // in a label. A name that is in no label is false, and any other class is chosen.
        let copies = self.st.nodes[x as usize].is_nominal
            && !matches!(self.kb.cons[q as usize], Con::Atom(_) | Con::Nom(_));
        #[cfg(test)]
        let copies = copies && self.kb.controls.fault != controls::Fault::LeaveUndecided;
        let n_lk = self.st.nodes[x as usize].links.len();
        for idx in 0..n_lk {
            self.scan_tick(&mut seen)?;
            let (y, r2, e) = self.st.nodes[x as usize].links[idx];
            if r2 != r || self.st.nodes[y as usize].pruned {
                continue;
            }
            if consider(self, y, e)? {
                return Ok(first_open);
            }
            if copies
                && !self.st.nodes[y as usize].is_nominal
                && !self.has(y, q)
                && !self.has_or_disjoint(y, not)?
                && !self.is_blocked(y)?
            {
                return Ok(Some((y, e)));
            }
        }
        Ok(None)
    }

    /// Checks if the HKS `NN`-rule applies to nominal `x` for `Con::Most(n, r, q)`,
    /// returning the first unblocked blockable `r`-predecessor `(y, edge_dep)` and the
    /// current maximal nominal clique when applicable.
    fn nn_applicable(
        &mut self,
        x: u32,
        n: u64,
        r: u32,
        q: u32,
    ) -> Result<Option<NnCandidate>, Stop> {
        if !self.st.nodes[x as usize].is_nominal {
            return Ok(None);
        }
        // Skip if a tighter `Most(m, r, q)` (`m < n`) already exists on `x`
        let has_tighter = self
            .s
            .scan_any(&self.st.nodes[x as usize].label, |&(c2, _)| {
                Ok(matches!(
                    self.kb.cons[c2 as usize],
                    Con::Most(m, r2, q2) if r2 == r && q2 == q && m < n
                ))
            })?;
        if has_tighter {
            return Ok(None);
        }
        let n_lk = self.st.nodes[x as usize].links.len();
        let mut blockable_pred = None;
        let mut seen = 0usize;
        for idx in 0..n_lk {
            self.scan_tick(&mut seen)?;
            let (y, r2, ey) = self.st.nodes[x as usize].links[idx];
            if r2 == r
                && !self.st.nodes[y as usize].pruned
                && !self.st.nodes[y as usize].is_nominal
                && self.has(y, q)
            {
                if self.is_blocked(y)? {
                    continue;
                }
                blockable_pred = Some((y, ey));
                break;
            }
        }
        let Some((y, ey)) = blockable_pred else {
            return Ok(None);
        };
        let existing = self.nominal_clique(x, r, q)?;
        if (existing.len() as u64) < n {
            Ok(Some((y, ey, existing)))
        } else {
            Ok(None)
        }
    }

    /// Runs deterministic at-most merges (`alts.len() <= 1`, e.g. functional properties)
    /// on `x` without branching. Returns `true` if a merge ran.
    fn most_det(&mut self, x: u32) -> Result<bool, Stop> {
        let is_nom = self.st.nodes[x as usize].is_nominal;
        // Nothing here changes the label before a rule runs and the scan returns.
        for at in 0..self.st.nodes[x as usize].label.len() {
            self.s.scan_step()?;
            let (c, d0) = self.st.nodes[x as usize].label[at];
            let Con::Most(n, r, q) = self.kb.cons[c as usize] else {
                continue;
            };
            if self.kb.counted.is_counted_role(r) {
                continue;
            }
            self.tick()?;
            // Per HKS 2006, prioritize the `NN`-rule over `≤`-merging at the same nominal.
            if is_nom && self.nn_applicable(x, n, r, q)?.is_some() {
                continue;
            }
            let Some((counted, mut base)) = self.collect_most_witnesses(x, r, q, n, d0)? else {
                continue;
            };
            let parent = self.st.nodes[x as usize].parent;
            let mut only: Option<Alt> = None;
            let mut more = false;
            let mut pairs = 0usize;
            for (i, &a) in counted.iter().enumerate() {
                for &b in &counted[i + 1..] {
                    self.scan_tick(&mut pairs)?;
                    #[cfg(test)]
                    self.kb.controls.visit(controls::Site::Pairs);
                    if let Some(d) = self.differ(a, b)? {
                        base = self.union(base, d)?;
                        continue;
                    }
                    if only.is_some() {
                        more = true;
                        break;
                    }
                    only = Some(self.merge_alt(x, parent, a, b));
                }
                if more {
                    break;
                }
            }
            if !more {
                match only {
                    None => return self.clash_on(x, base).map(|()| false),
                    Some(alt) => {
                        self.push_dirty(x)?;
                        self.apply(alt, base)?;
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    /// Applies the `choose`-rule and (on nominal nodes) the HKS `NN`-rule for `x`.
    /// Returns `true` when a rule fired.
    fn most_choose_or_nn(&mut self, x: u32) -> Result<bool, Stop> {
        let is_nom = self.st.nodes[x as usize].is_nominal;
        // Nothing here changes the label before a rule runs and the scan returns.
        for at in 0..self.st.nodes[x as usize].label.len() {
            self.s.scan_step()?;
            let (c, d0) = self.st.nodes[x as usize].label[at];
            let Con::Most(n, r, q) = self.kb.cons[c as usize] else {
                continue;
            };
            if self.kb.counted.is_counted_role(r) {
                continue;
            }
            self.tick()?;
            if q != TOP {
                let not = self.kb.not(q, self.s)?;
                if let Some((y, e)) = self.find_choose_neighbour(x, r, q, not, n)? {
                    let base = self.union(d0, e)?;
                    let base = if self.kb.counted.active {
                        self.proxy_chain_dep(x, base)?
                    } else {
                        base
                    };
                    self.push_dirty(x)?;
                    self.choose([Alt::Add(y, not), Alt::Add(y, q)], base)?;
                    return Ok(true);
                }
            }
            if is_nom && let Some((y, ey, existing)) = self.nn_applicable(x, n, r, q)? {
                if self.st.nodes[x as usize].nom_level >= MAX_NN_LEVEL {
                    tally!(self.kb, deepest_nominals);
                    return Err(Stop::Over);
                }
                let mut base = self.union(d0, ey)?;
                if q != TOP
                    && let Some(dy) = self.dep_of(y, q)
                {
                    base = self.union(base, dy)?;
                }
                for &(a, ea) in existing.iter() {
                    base = self.union(base, ea)?;
                    if q != TOP
                        && let Some(da) = self.dep_of(a, q)
                    {
                        base = self.union(base, da)?;
                    }
                }
                for (i, &(a, _)) in existing.iter().enumerate() {
                    for &(b, _) in &existing[i + 1..] {
                        if let Some(dd) = self.differ(a, b)? {
                            base = self.union(base, dd)?;
                        }
                    }
                }
                let lo = existing.len().max(1) as u32;
                let hi = n.min(u64::from(u32::MAX)) as u32;
                drop(existing);
                let mut alts = Leased::new(&self.mem);
                alts.reserve((hi - lo) as usize + 1, &mut self.mem, self.s)?;
                for m in lo..=hi {
                    self.s.scan_step()?;
                    alts.push(Alt::NnRule(x, r, q, m), &mut self.mem, self.s)?;
                }
                let base = if self.kb.counted.active {
                    self.proxy_chain_dep(x, base)?
                } else {
                    base
                };
                self.push_dirty(x)?;
                self.choose_leased(alts, base)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Runs the standard `≤`-merge rule on a bounded `n + 1` witness subset for `x`.
    fn most_merge(&mut self, x: u32) -> Result<bool, Stop> {
        for at in 0..self.st.nodes[x as usize].label.len() {
            self.s.scan_step()?;
            let (c, d0) = self.st.nodes[x as usize].label[at];
            let Con::Most(n, r, q) = self.kb.cons[c as usize] else {
                continue;
            };
            if self.kb.counted.is_counted_role(r) {
                continue;
            }
            self.tick()?;
            let Some((counted, mut base)) = self.collect_most_witnesses(x, r, q, n, d0)? else {
                continue;
            };
            let parent = self.st.nodes[x as usize].parent;
            let mut alts = Leased::new(&self.mem);
            let mut pairs = 0usize;
            for (i, &a) in counted.iter().enumerate() {
                for &b in &counted[i + 1..] {
                    self.scan_tick(&mut pairs)?;
                    #[cfg(test)]
                    self.kb.controls.visit(controls::Site::Pairs);
                    if let Some(d) = self.differ(a, b)? {
                        base = self.union(base, d)?;
                        continue;
                    }
                    let alt = self.merge_alt(x, parent, a, b);
                    alts.push(alt, &mut self.mem, self.s)?;
                }
            }
            drop(counted);
            let base = if self.kb.counted.active {
                self.proxy_chain_dep(x, base)?
            } else {
                base
            };
            if alts.is_empty() {
                return self.clash_on(x, base).map(|()| false);
            }
            self.push_dirty(x)?;
            self.choose_leased(alts, base)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Whether `y` holds `q` directly, or holds an atom/nominal that is provably disjoint
    /// from `b`/`i` when `q` is `Not(b)` / `NotNom(i)`.
    fn has_or_disjoint(&self, y: u32, q: u32) -> Result<bool, ScanStop> {
        if self.has(y, q) {
            return Ok(true);
        }
        let node = &self.st.nodes[y as usize];
        match self.kb.cons[q as usize] {
            Con::Not(b) => {
                for &g in &self.kb.atom_disj_groups[b as usize] {
                    self.s.scan_step()?;
                    if let Ok(pos) = node.disj_hit.binary_search_by_key(&g, |e| e.0)
                        && node.disj_hit[pos].1 != b
                    {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Con::NotNom(i) if !self.kb.ind_diff_groups[i as usize].is_empty() => {
                for &(j, _) in &node.noms {
                    self.s.scan_step()?;
                    if j != i
                        && shares_sorted_polled(
                            &self.kb.ind_diff_groups[i as usize],
                            &self.kb.ind_diff_groups[j as usize],
                            self.s,
                        )?
                    {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    fn has_distinct_clique(&mut self, with: &[u32], n: usize) -> Result<bool, Stop> {
        if n == 1 {
            return Ok(!with.is_empty());
        }
        if with.len() < n {
            return Ok(false);
        }
        fn pick(
            search: &mut Search<'_, '_, '_>,
            with: &[u32],
            taken: &mut Vec<u32>,
            n: usize,
        ) -> Result<bool, Stop> {
            search.tick()?;
            #[cfg(test)]
            search.kb.controls.visit(controls::Site::Clique);
            if taken.len() == n {
                return Ok(true);
            }
            if taken.len() + with.len() < n {
                return Ok(false);
            }
            for (i, &y) in with.iter().enumerate() {
                // A rejected candidate makes no call that would count it.
                if i % 32 == 31 {
                    search.tick()?;
                    poll(search.s.limits)?;
                }
                if !search
                    .s
                    .scan_any(taken.iter(), |&t| Ok(!search.differ_fast(t, y)?))?
                {
                    taken.push(y);
                    if pick(search, &with[i + 1..], taken, n)? {
                        return Ok(true);
                    }
                    taken.pop();
                }
            }
            Ok(false)
        }
        let mut taken = Leased::new(&self.mem);
        taken.reserve(n, &mut self.mem, self.s)?;
        pick(self, with, &mut taken.vec, n)
    }

    /// Checks whether `x` has `n` pairwise-distinct safe `r`-neighbours holding `q`.
    /// Returns `(satisfied, permanently_safe)`: for a nominal node `x`, a neighbour `y`
    /// is safe iff `!blocked[y]` (HKS 2006) and permanently safe iff `y` can never be
    /// blocked (`y == x`, nominal, or direct child of `x`). Only permanently-safe
    /// satisfaction may retire (tombstone) a nominal's `Least` entry.
    fn satisfied_status(
        &mut self,
        x: u32,
        n: u64,
        r: u32,
        q: u32,
        check_blocked: bool,
    ) -> Result<(bool, bool), Stop> {
        let Ok(n_usize) = usize::try_from(n) else {
            return Ok((false, false));
        };
        let is_nom = self.st.nodes[x as usize].is_nominal;
        if !is_nom {
            let ns = self.neighbours(x, r)?;
            let mut with = Leased::new(&self.mem);
            for &(y, _) in ns.iter() {
                self.s.scan_step()?;
                if self.has_or_disjoint(y, q)? {
                    with.push(y, &mut self.mem, self.s)?;
                }
            }
            drop(ns);
            let ok = self.has_distinct_clique(&with, n_usize)?;
            return Ok((ok, ok));
        }
        let mut perm = Leased::new(&self.mem);
        let mut safe = Leased::new(&self.mem);
        let ns = self.neighbours(x, r)?;
        for &(y, _) in ns.iter() {
            self.s.scan_step()?;
            if !self.has_or_disjoint(y, q)? {
                continue;
            }
            let ny = &self.st.nodes[y as usize];
            let is_perm = y == x || ny.is_nominal || ny.parent == x;
            if is_perm {
                perm.push(y, &mut self.mem, self.s)?;
                safe.push(y, &mut self.mem, self.s)?;
            } else if !check_blocked || !self.is_blocked(y)? {
                safe.push(y, &mut self.mem, self.s)?;
            }
        }
        if self.has_distinct_clique(&perm, n_usize)? {
            return Ok((true, true));
        }
        if safe.len() > perm.len() && self.has_distinct_clique(&safe, n_usize)? {
            return Ok((true, false));
        }
        Ok((false, false))
    }

    /// Whether `x` has the successors that an at-least restriction asks for (heuristic).
    fn satisfied(&mut self, x: u32, n: u64, r: u32, q: u32) -> Result<bool, Stop> {
        Ok(self.satisfied_status(x, n, r, q, false)?.0)
    }

    /// Whether two nodes have the same concepts, self-loops and links.
    fn same(&self, a: u32, b: u32) -> Result<bool, ScanStop> {
        if a == b {
            return Ok(true);
        }
        let (x, y) = (&self.st.nodes[a as usize], &self.st.nodes[b as usize]);
        Ok(x.sig == y.sig
            && x.links_sig == y.links_sig
            && x.label.len() == y.label.len()
            && x.self_roles.len() == y.self_roles.len()
            && x.links.len() == y.links.len()
            && agree(&x.label, &y.label, |p, q| p.0 == q.0, self.s)?
            && agree(&x.self_roles, &y.self_roles, |p, q| p.0 == q.0, self.s)?
            && self.same_links(x, y)?)
    }

    fn same_links(&self, x: &Node, y: &Node) -> Result<bool, ScanStop> {
        agree(&x.links, &y.links, |p, q| p.0 == q.0 && p.1 == q.1, self.s)
    }

    /// Whether two nodes have identical semantic counted-proxy obligations (omitting
    /// incoming multiplicity, owner ID, and dependency sets).
    fn same_proxy_region(&self, a: u32, b: u32) -> Result<bool, ScanStop> {
        match (
            &self.st.nodes[a as usize].proxy,
            &self.st.nodes[b as usize].proxy,
        ) {
            (None, None) => Ok(true),
            (Some(pa), Some(pb)) => {
                let (a, b) = (&pa.region, &pb.region);
                Ok(pa.comp == pb.comp
                    && agree(&a.roles, &b.roles, u32::eq, self.s)?
                    && agree(&a.pos, &b.pos, u32::eq, self.s)?
                    && agree(&a.neg, &b.neg, u32::eq, self.s)?)
            }
            _ => Ok(false),
        }
    }

    /// The plan of node `x` for component `comp`.
    fn plan_of(&self, x: u32, comp: u32) -> Result<Option<&CountPlanState>, ScanStop> {
        for plan in &self.st.nodes[x as usize].count_plans {
            self.s.scan_step()?;
            if plan.comp == comp {
                return Ok(Some(plan));
            }
        }
        Ok(None)
    }

    /// Whether two parent nodes have identical resolved anchor interfaces for component `comp`.
    fn same_parent_anchors(&self, pa: u32, pb: u32, comp: u32) -> Result<bool, ScanStop> {
        match (self.plan_of(pa, comp)?, self.plan_of(pb, comp)?) {
            (None, None) => Ok(true),
            (Some(a), Some(b)) => {
                if a.anchor_slots.len() != b.anchor_slots.len() {
                    return Ok(false);
                }
                for (sa, sb) in a.anchor_slots.iter().zip(&b.anchor_slots) {
                    self.s.scan_step()?;
                    if sa.rep != sb.rep
                        || !agree(&sa.chosen_roles, &sb.chosen_roles, u32::eq, self.s)?
                        || !agree(
                            &sa.interface_type,
                            &sb.interface_type,
                            <(u32, bool)>::eq,
                            self.s,
                        )?
                    {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    // Only necessary conditions belong in this key. Incoming multiplicity
    // and owner IDs can differ between valid blockers. Collisions are always
    // checked against the complete region and resolved anchors below.
    fn blocking_key(&self, node: &Node) -> Result<(u64, u64), Stop> {
        let mut sig = node.sig;
        if self.kb.counted.active
            && let Some(edge) = &node.proxy
        {
            use std::hash::Hasher;
            let mut hash = rustc_hash::FxHasher::default();
            hash.write_u32(edge.comp);
            for ids in [&edge.region.roles, &edge.region.pos, &edge.region.neg] {
                hash.write_usize(ids.len());
                for chunk in ids.chunks(32) {
                    poll(self.s.limits)?;
                    for &id in chunk {
                        hash.write_u32(id);
                    }
                }
            }
            sig ^= hash.finish();
        }
        Ok((sig, node.links_sig))
    }

    /// The same exact blocker must be chosen for a lazy prefix and a full map.
    /// A single signature can have many incompatible parent interfaces.
    fn exact_blocker(&self, earlier: &[u32], x: u32) -> Result<Option<u32>, ScanStop> {
        for &t in earlier {
            self.s.scan_step()?;
            if self.can_block(t, x)? && (!self.kb.counted.active || self.same_proxy(t, x)?) {
                return Ok(Some(t));
            }
        }
        Ok(None)
    }

    /// Whether two nodes have the same counted obligations and parents with the same anchors.
    fn same_proxy(&self, t: u32, x: u32) -> Result<bool, ScanStop> {
        if !self.same_proxy_region(x, t)? {
            return Ok(false);
        }
        let node = &self.st.nodes[x as usize];
        let other = &self.st.nodes[t as usize];
        match &node.proxy {
            None => Ok(true),
            Some(edge) => self.same_parent_anchors(node.parent, other.parent, edge.comp),
        }
    }

    /// Computes pairwise anywhere blocking with actual blocker IDs.
    ///
    /// In counted-proxy mode, blocking also matches semantic region/interface obligations
    /// and resolved parent anchor interfaces while omitting incoming multiplicity and
    /// allocation IDs.
    fn blocking_map(&mut self) -> Result<HeldVec<'m, BlockState>, Stop> {
        let n = self.st.nodes.len();
        let use_subset = self.blocking >= Blocking::Subset
            && (self.st.nom_node.is_empty() || self.kb.counted.safe_forward_nominals);
        self.s
            .grow(n.checked_mul(size_of::<BlockState>()).ok_or(Stop::Over)?)?;
        let mut blocked = HeldVec::new(self.s.meter, vec![BlockState::Unblocked; n]);
        let mut seen = Blockers::new(self.s.meter);
        let mut by_atoms = Blockers::new(self.s.meter);
        for x in 0..n as u32 {
            if x % 32 == 0 {
                self.tick()?;
            }
            if (x + 1).is_multiple_of(32) {
                poll(self.s.limits)?;
            }
            let (is_skip, parent, akey, is_proxy, x_len) = {
                let node = &self.st.nodes[x as usize];
                (
                    node.pruned || node.is_nominal || node.parent == u32::MAX,
                    node.parent,
                    node.atoms_sig,
                    node.proxy.is_some(),
                    node.label.len(),
                )
            };
            if is_skip {
                continue;
            }
            match blocked[parent as usize] {
                BlockState::Direct(b) | BlockState::Indirect(b) => {
                    blocked.vec[x as usize] = BlockState::Indirect(b);
                    continue;
                }
                BlockState::Unblocked => {}
            }
            if self.st.nodes[parent as usize].is_nominal {
                continue;
            }
            let key = self.blocking_key(&self.st.nodes[x as usize])?;
            let mut blocker = self.exact_blocker(seen.get(&key).unwrap_or_default(), x)?;
            if blocker.is_none() && use_subset && !is_proxy {
                let mut cands = [0u32; 8];
                let mut n_cands = 0usize;
                if let Some(earlier) = by_atoms.get(&akey) {
                    for &t in earlier.iter().rev().take(4) {
                        let tn = &self.st.nodes[t as usize];
                        if tn.proxy.is_none() && tn.label.len() >= x_len {
                            cands[n_cands] = t;
                            n_cands += 1;
                        }
                    }
                    let head_lim = earlier.len().saturating_sub(4).min(4);
                    for &t in earlier.iter().take(head_lim) {
                        let tn = &self.st.nodes[t as usize];
                        if tn.proxy.is_none() && tn.label.len() >= x_len {
                            cands[n_cands] = t;
                            n_cands += 1;
                        }
                    }
                }
                for &t in &cands[..n_cands] {
                    self.tick()?;
                    if self.can_subset_block(t, x)? {
                        blocker = Some(t);
                        break;
                    }
                }
            }
            if let Some(t) = blocker {
                blocked.vec[x as usize] = BlockState::Direct(t);
            } else {
                seen.push(key, x, self.s)?;
                if use_subset && !is_proxy {
                    by_atoms.push(akey, x, self.s)?;
                }
            }
        }
        Ok(blocked)
    }

    fn revisit_blocked_leasts(&mut self) {
        self.leasts_scan = self.leasts_scan.min(self.first_blocked_least);
        self.first_blocked_least = usize::MAX;
        self.last_blocked_node = 0;
    }

    fn invalidate_blocking(&mut self, x: u32) {
        let xu = x as usize;
        if xu < self.blocked_valid_len && !self.st.nodes[xu].is_nominal {
            self.blocked_dirty_from = self.blocked_dirty_from.min(xu);
            if x <= self.last_blocked_node {
                self.revisit_blocked_leasts();
            }
        }
    }

    #[cfg(test)]
    fn blocked_flags(&mut self) -> Result<Vec<bool>, Stop> {
        self.ensure_blocking()?;
        Ok(self.blocked_cache.clone())
    }

    /// Checks whether earlier unblocked node `t` soundly blocks `x` (`t < x`), using
    /// pairwise anywhere blocking or exact core single blocking (Horrocks–Sattler / HermiT):
    /// once `same(x, t)` holds (`L(x) == L(t)`, identical `links` and `self_roles`), `t`
    /// blocks `x` if either pairwise blocking holds (`up(x) == up(t)` and `same(p, pt)`), or:
    /// 1. every `Con::Least(n, s, q)` on `t` whose role looks back to `pt` either does not
    ///    use `pt` (`!has_or_disjoint(pt, q)`) or (`n == 1`) is equally witnessed by `p` over
    ///    `inv(up(x))`, and
    /// 2. `x` has no `Con::Most(_, s, _)` looking back to `p` along `inv(up(x))`.
    fn can_block(&self, t: u32, x: u32) -> Result<bool, ScanStop> {
        if !self.same(x, t)? {
            return Ok(false);
        }
        let node = &self.st.nodes[x as usize];
        let other = &self.st.nodes[t as usize];
        let parent = node.parent;
        let other_parent = other.parent;
        if agree(&other.up, &node.up, |p, q| p.0 == q.0, self.s)?
            && self.same(parent, other_parent)?
        {
            return Ok(true);
        }
        if self.blocking < Blocking::Core {
            return Ok(false);
        }
        if !self.st.nom_node.is_empty() && !self.kb.counted.safe_forward_nominals {
            return Ok(false);
        }
        // Core single blocking (nominal-free): verify neither inverse `Most` on `x` nor
        // parent-witnessed `Least` on `t` requires the parent to match.
        for &(c, _) in &node.label {
            self.s.scan_step()?;
            match self.kb.cons[c as usize] {
                Con::Most(_, s, _) => {
                    if self.edge_dep(x, inv(s)).is_some() {
                        return Ok(false);
                    }
                }
                Con::Least(n, s, q)
                    if self.edge_dep(t, inv(s)).is_some()
                        && self.has_or_disjoint(other_parent, q)?
                        && (n != 1
                            || self.edge_dep(x, inv(s)).is_none()
                            || !self.has_or_disjoint(parent, q)?) =>
                {
                    return Ok(false);
                }
                _ => {}
            }
        }
        Ok(true)
    }

    /// Checks whether earlier unblocked node `t` soundly subset-blocks `x` (`t < x`) on a
    /// nominal-free graph: `L(x) ⊆ L(t)` with identical `self_roles`, no inverse `Most` or
    /// unmatched parent-witnessed `Least` on `t`, no unpropagated inverse `All`/`AllNfa`/
    /// `IfSome` in `L(t) \ L(x)` looking back into `p = parent(x)`, and no `Most`/`IfSome`
    /// on `p` newly triggered by `L(t) \ L(x)`.
    fn can_subset_block(&mut self, t: u32, x: u32) -> Result<bool, Stop> {
        if !self.st.nom_node.is_empty() && !self.kb.counted.safe_forward_nominals {
            return Ok(false);
        }
        let (xl_len, tl_len, parent, other_parent) = {
            let node = &self.st.nodes[x as usize];
            let other = &self.st.nodes[t as usize];
            let same_links = if self.st.nom_node.is_empty() {
                node.links.is_empty() && other.links.is_empty()
            } else {
                self.same_links(node, other)?
            };
            if node.label.len() > other.label.len()
                || node.self_roles.len() != other.self_roles.len()
                || !same_links
                || !agree(
                    &node.self_roles,
                    &other.self_roles,
                    |p, q| p.0 == q.0,
                    self.s,
                )?
            {
                return Ok(false);
            }
            (
                node.label.len(),
                other.label.len(),
                node.parent,
                other.parent,
            )
        };
        #[cfg(test)]
        if self.kb.controls.fault == controls::Fault::AnySubsetBlocks {
            let label = &self.st.nodes[x as usize].label;
            return Ok(label.iter().all(|&(c, _)| self.has(t, c)));
        }
        // Two-pointer scan verifying `L(x) ⊆ L(t)` and checking all concepts of `L(t)`.
        let mut xi = 0usize;
        let mut ti = 0usize;
        let mut inner_steps = 0usize;
        while ti < tl_len {
            if ti.is_multiple_of(32) {
                self.tick()?;
                poll(self.s.limits)?;
            }
            let tc = self.st.nodes[t as usize].label[ti].0;
            let in_x = if xi < xl_len {
                match self.st.nodes[x as usize].label[xi].0.cmp(&tc) {
                    std::cmp::Ordering::Less => return Ok(false),
                    std::cmp::Ordering::Equal => {
                        xi += 1;
                        true
                    }
                    std::cmp::Ordering::Greater => false,
                }
            } else {
                false
            };
            match self.kb.cons[tc as usize] {
                Con::Most(_, s, _) => {
                    if self.edge_dep(x, inv(s)).is_some() {
                        return Ok(false);
                    }
                }
                Con::Least(n, s, q)
                    if self.edge_dep(t, inv(s)).is_some()
                        && self.has_or_disjoint(other_parent, q)?
                        && (n != 1
                            || self.edge_dep(x, inv(s)).is_none()
                            || !self.has_or_disjoint(parent, q)?) =>
                {
                    return Ok(false);
                }
                Con::All(s, f) if !in_x => {
                    let start = self.kb.nfa_start[s as usize];
                    if start != u32::MAX {
                        if !self
                            .kb
                            .cons
                            .lookup(&Con::AllNfa(start, f))
                            .is_some_and(|&cid| self.has(t, cid))
                        {
                            return Ok(false);
                        }
                    } else {
                        if self.edge_dep(x, inv(s)).is_some() && !self.has(parent, f) {
                            return Ok(false);
                        }
                        let n_sub = self.kb.trans_sub[s as usize].len();
                        for sub_i in 0..n_sub {
                            inner_steps = inner_steps.saturating_add(1);
                            if inner_steps.is_multiple_of(32) {
                                self.tick()?;
                                poll(self.s.limits)?;
                            }
                            let r_sub = self.kb.trans_sub[s as usize][sub_i];
                            if self.edge_dep(x, inv(r_sub)).is_some()
                                && !self
                                    .kb
                                    .cons
                                    .lookup(&Con::All(r_sub, f))
                                    .is_some_and(|&cid| self.has(parent, cid))
                            {
                                return Ok(false);
                            }
                        }
                    }
                }
                Con::AllNfa(q, f) if !in_x => {
                    let n_trans = self.kb.nfa_trans[q as usize].len();
                    for tr_i in 0..n_trans {
                        inner_steps = inner_steps.saturating_add(1);
                        if inner_steps.is_multiple_of(32) {
                            self.tick()?;
                            poll(self.s.limits)?;
                        }
                        let (s, q2) = self.kb.nfa_trans[q as usize][tr_i];
                        if self.edge_dep(x, inv(s)).is_some()
                            && !self
                                .kb
                                .cons
                                .lookup(&Con::AllNfa(q2, f))
                                .is_some_and(|&cid| self.has(parent, cid))
                        {
                            return Ok(false);
                        }
                    }
                }
                Con::IfSome(s, target, rest)
                    if !in_x
                        && self.edge_dep(x, inv(s)).is_some()
                        && !self.has(t, rest)
                        && (target == TOP || self.has(parent, target)) =>
                {
                    return Ok(false);
                }
                _ => {}
            }
            ti += 1;
        }
        if xi < xl_len {
            return Ok(false);
        }
        if tl_len > xl_len {
            let p_label_len = self.st.nodes[parent as usize].label.len();
            for idx in 0..p_label_len {
                if idx.is_multiple_of(32) {
                    self.tick()?;
                    poll(self.s.limits)?;
                }
                let pc = self.st.nodes[parent as usize].label[idx].0;
                if let Con::Most(_, r, q) = self.kb.cons[pc as usize]
                    && q != TOP
                    && self.edge_dep(x, r).is_some()
                    && self.has_or_disjoint(t, q)?
                    && !self.has_or_disjoint(x, q)?
                {
                    return Ok(false);
                }
            }
            let p_guards_len = self.st.nodes[parent as usize].some_guards.len();
            for idx in 0..p_guards_len {
                if idx.is_multiple_of(32) {
                    self.tick()?;
                    poll(self.s.limits)?;
                }
                let (r, target, rest, _) = self.st.nodes[parent as usize].some_guards[idx];
                if self.edge_dep(x, r).is_some()
                    && !self.has(parent, rest)
                    && (target == TOP || self.has(t, target))
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// A witness can only be blocked by an earlier node. When the FIFO queue
    /// expands a shallow node, leave later witnesses out of both indexes until
    /// a rule asks about one of them. Propagation towards the root can otherwise
    /// rebuild the same unexamined suffix after every expansion.
    fn is_blocked(&mut self, x: u32) -> Result<bool, Stop> {
        self.ensure_blocking_prefix(x as usize + 1)?;
        Ok(self.blocked_cache[x as usize])
    }

    fn ensure_blocking(&mut self) -> Result<(), Stop> {
        self.ensure_blocking_prefix(self.st.nodes.len())
    }

    /// Parents and potential blockers precede the node they affect. A valid
    /// prefix therefore agrees with a full scan. Reading before a dirty suffix
    /// must preserve its invalidation for subsequent reads and model harvest.
    fn ensure_blocking_prefix(&mut self, n: usize) -> Result<(), Stop> {
        debug_assert!(n <= self.st.nodes.len());
        if self.blocked_valid_len >= n && self.blocked_dirty_from >= n {
            return Ok(());
        }
        let start = self.st.nom_node.len().min(n);
        if n > self.blocked_cache.capacity() {
            let grown = (2 * self.blocked_cache.capacity()).max(n).max(4);
            let add = grown.saturating_sub(self.blocked_cache.capacity());
            let per = 1 + size_of::<Option<(u64, u64)>>() + size_of::<Option<u64>>();
            self.mem.room(grown * per, self.s)?;
            self.mem.other += add * per;
            self.blocked_cache
                .reserve_exact(grown - self.blocked_cache.len());
            self.blocked_keys
                .reserve_exact(grown - self.blocked_keys.len());
            self.blocked_atom_keys
                .reserve_exact(grown - self.blocked_atom_keys.len());
        }
        let dirty = self.blocked_dirty_from.min(self.blocked_valid_len).min(n);
        self.blocked_dirty_from = usize::MAX;
        let from = if dirty <= start {
            self.reset_blockers();
            self.blocked_cache.clear();
            self.blocked_cache.resize(n, false);
            self.blocked_keys.clear();
            self.blocked_keys.resize(n, None);
            self.blocked_atom_keys.clear();
            self.blocked_atom_keys.resize(n, None);
            start
        } else {
            // Roll back only the suffix `dirty..blocked_valid_len` from blocking indexes.
            for i in (dirty..self.blocked_valid_len).rev() {
                if i.is_multiple_of(32) {
                    poll(self.s.limits)?;
                }
                if let Some(key) = self.blocked_keys[i].take() {
                    self.blocked_seen.pop(key, i as u32);
                }
                if let Some(key) = self.blocked_atom_keys[i].take() {
                    self.blocked_by_atoms.pop(key, i as u32);
                }
                self.blocked_cache[i] = false;
            }
            self.blocked_cache.resize(n, false);
            self.blocked_keys.resize(n, None);
            self.blocked_atom_keys.resize(n, None);
            dirty
        };
        if from >= n {
            self.blocked_valid_len = n;
            return Ok(());
        }
        let use_subset = self.blocking >= Blocking::Subset
            && (self.st.nom_node.is_empty() || self.kb.counted.safe_forward_nominals);
        for x in from as u32..n as u32 {
            if (x - from as u32).is_multiple_of(32) {
                self.tick()?;
                poll(self.s.limits)?;
            }
            let node = &self.st.nodes[x as usize];
            if node.pruned || node.is_nominal || node.parent == u32::MAX {
                continue;
            }
            let parent = node.parent;
            if self.blocked_cache[parent as usize] {
                self.blocked_cache[x as usize] = true;
                continue;
            }
            let pnode = &self.st.nodes[parent as usize];
            if pnode.is_nominal {
                continue;
            }
            let is_proxy = self.kb.counted.active && node.proxy.is_some();
            let key = self.blocking_key(node)?;
            let mut found = self
                .exact_blocker(self.blocked_seen.get(&key).unwrap_or_default(), x)?
                .is_some();
            let akey = node.atoms_sig;
            if !found && use_subset && !is_proxy {
                let mut cands = [0u32; 8];
                let mut n_cands = 0usize;
                let x_len = node.label.len();
                if let Some(earlier) = self.blocked_by_atoms.get(&akey) {
                    for &t in earlier.iter().rev().take(4) {
                        let tn = &self.st.nodes[t as usize];
                        if (!self.kb.counted.active || tn.proxy.is_none())
                            && tn.label.len() >= x_len
                        {
                            cands[n_cands] = t;
                            n_cands += 1;
                        }
                    }
                    let head_lim = earlier.len().saturating_sub(4).min(4);
                    for &t in earlier.iter().take(head_lim) {
                        let tn = &self.st.nodes[t as usize];
                        if (!self.kb.counted.active || tn.proxy.is_none())
                            && tn.label.len() >= x_len
                        {
                            cands[n_cands] = t;
                            n_cands += 1;
                        }
                    }
                }
                for &t in &cands[..n_cands] {
                    self.tick()?;
                    if self.can_subset_block(t, x)? {
                        found = true;
                        break;
                    }
                }
            }
            if found {
                self.blocked_cache[x as usize] = true;
            } else {
                self.blocked_seen.push(key, x, self.s)?;
                self.blocked_keys[x as usize] = Some(key);
                if use_subset && !is_proxy {
                    self.blocked_by_atoms.push(akey, x, self.s)?;
                    self.blocked_atom_keys[x as usize] = Some(akey);
                }
            }
        }
        self.blocked_valid_len = n;
        Ok(())
    }

    // =========================================================================
    // Counted-Proxy-Node ILP Tableau Methods
    // =========================================================================

    fn fire_global_observers_for_edge(
        &mut self,
        from: u32,
        to: u32,
        r: u32,
        edge_dep: u32,
    ) -> Result<(), Stop> {
        if !self.kb.counted.is_counted_role(r) {
            return Ok(());
        }
        let p = (r / 2) as usize;
        let count = self.kb.counted.observers_by_role[p].len();
        for at in 0..count {
            // A miss never calls add, even for a role with thousands of observers.
            self.s.scan_step()?;
            let obs_idx = self.kb.counted.observers_by_role[p][at] as usize;
            let obs = self.kb.counted.observers[obs_idx];
            let db = if obs.target == TOP {
                Some(0)
            } else {
                self.dep_of(to, obs.target)
            };
            if let Some(db) = db {
                let d = self.union(edge_dep, db)?;
                let from_rep = self.rep(from);
                if !self.st.nodes[from_rep as usize].pruned {
                    self.add(from_rep, obs.effect, d)?;
                }
            }
        }
        Ok(())
    }

    fn fire_global_observers_for_target(
        &mut self,
        y: u32,
        target_con: u32,
        dt: u32,
    ) -> Result<(), Stop> {
        if self.kb.counted.observers.is_empty() {
            return Ok(());
        }
        let fire_on = |search: &mut Self, from: u32, r: u32, edge_dep: u32| -> Result<(), Stop> {
            if !search.kb.counted.is_counted_role(r) {
                return Ok(());
            }
            let p = (r / 2) as usize;
            let count = search.kb.counted.observers_by_role[p].len();
            for at in 0..count {
                search.s.scan_step()?;
                let obs_idx = search.kb.counted.observers_by_role[p][at] as usize;
                let obs = search.kb.counted.observers[obs_idx];
                if obs.target == target_con {
                    let d = search.union(edge_dep, dt)?;
                    let from_rep = search.rep(from);
                    if !search.st.nodes[from_rep as usize].pruned {
                        search.add(from_rep, obs.effect, d)?;
                    }
                }
            }
            Ok(())
        };
        // Self-loops
        if !self.st.nodes[y as usize].self_roles.is_empty() {
            let srs = Leased::of(&self.st.nodes[y as usize].self_roles, &mut self.mem, self.s)?;
            for &(r, e) in srs.iter() {
                fire_on(self, y, r, e)?;
            }
        }
        // Parent edge `(parent -> y, r)`
        let parent = self.st.nodes[y as usize].parent;
        if parent != u32::MAX && !self.st.nodes[parent as usize].pruned {
            let ex_dep = self.st.nodes[y as usize]
                .proxy
                .as_ref()
                .map_or(0, |pe| pe.existence_dep);
            let up = Leased::of(&self.st.nodes[y as usize].up, &mut self.mem, self.s)?;
            for &(r, e) in up.iter() {
                let ed = self.union(e, ex_dep)?;
                fire_on(self, parent, r, ed)?;
            }
        }
        // Incoming graph links `(u -> y, r)` stored on `y` as `(u, inv(r), e)`
        if !self.st.nodes[y as usize].links.is_empty() {
            let links = Leased::of(&self.st.nodes[y as usize].links, &mut self.mem, self.s)?;
            for &(u, r_inv, e) in links.iter() {
                if !self.st.nodes[u as usize].pruned {
                    let r = inv(r_inv);
                    if r.is_multiple_of(2) {
                        fire_on(self, u, r, e)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Fires global `SourceObserver`s and local `some_guards` on `source` for every occupied
    /// proxy child and resolved anchor in `comp`. Returns `true` if any concept was newly added.
    fn fire_count_observers(&mut self, source: u32, comp: u32) -> Result<bool, Stop> {
        let source = self.rep(source);
        if self.st.nodes[source as usize].pruned {
            return Ok(false);
        }
        let before_sig = self.st.nodes[source as usize].sig;
        let Some(plan) = self.st.nodes[source as usize]
            .count_plans
            .iter()
            .find(|p| p.comp == comp)
            .cloned()
        else {
            return Ok(false);
        };
        // Proxy children
        for &(_, child) in &plan.children {
            self.s.scan_step()?;
            if self.st.nodes[child as usize].pruned {
                continue;
            }
            let node = Rc::clone(&self.st.nodes[child as usize]);
            let Some(pe) = &node.proxy else {
                continue;
            };
            for &r in pe.region.roles.iter() {
                self.s.scan_step()?;
                self.fire_global_observers_for_edge(source, child, r, pe.existence_dep)?;
                self.fire_some_guards_for_edge(source, child, r, pe.existence_dep)?;
            }
        }
        // Anchors
        for slot in &plan.anchor_slots {
            self.s.scan_step()?;
            let a = self.rep(slot.rep);
            if self.st.nodes[a as usize].pruned {
                continue;
            }
            for &r in slot.chosen_roles.iter() {
                self.s.scan_step()?;
                let edge_dep = self.anchor_dep(source, a, r).unwrap_or(slot.dep);
                let d = self.union(edge_dep, slot.dep)?;
                self.fire_global_observers_for_edge(source, a, r, d)?;
                self.fire_some_guards_for_edge(source, a, r, d)?;
            }
        }
        let source_now = self.rep(source);
        Ok(self.st.nodes[source_now as usize].sig != before_sig)
    }

    fn record_count_assumption(
        &mut self,
        source: u32,
        comp: u32,
        interface_sig: u64,
        region: SemanticRegionKey,
        kind: ColumnAssumption,
        dep: u32,
    ) -> Result<(), Stop> {
        let already = self.st.nodes[source as usize]
            .count_assumptions
            .iter()
            .find(|e| e.0 == comp && e.1 == interface_sig && e.2 == region);
        if let Some(existing) = already {
            if existing.3 != kind {
                let d = self.union(dep, existing.4)?;
                return self.clash_on(source, d);
            }
            return Ok(());
        }
        let add_bytes = size_of::<(u32, u64, SemanticRegionKey, ColumnAssumption, u32)>()
            .saturating_add(region.heap_bytes())
            .saturating_mul(2);
        self.change(source, add_bytes)?.count_assumptions.push((
            comp,
            interface_sig,
            region,
            kind,
            dep,
        ));
        Ok(())
    }

    /// Prunes the proxy children (and their blockable subtrees) of an existing stale
    /// `CountPlanState` for `(source, comp)` and removes that plan from `source`.
    fn prune_count_plan(&mut self, source: u32, comp: u32) -> Result<(), Stop> {
        let Some(pos) = self.st.nodes[source as usize]
            .count_plans
            .iter()
            .position(|p| p.comp == comp)
        else {
            return Ok(());
        };
        let old_plan = self.change(source, 0)?.count_plans.remove(pos);
        let mut stack = Leased::new(&self.mem);
        stack.reserve(old_plan.children.len(), &mut self.mem, self.s)?;
        for &(_, ch) in &old_plan.children {
            self.change(source, 0)?.children.retain(|&c| c != ch);
            stack.push(ch, &mut self.mem, self.s)?;
        }
        while let Some(w) = stack.vec.pop() {
            self.tick()?;
            if self.st.nodes[w as usize].pruned {
                continue;
            }
            let links = Leased::of(&self.st.nodes[w as usize].links, &mut self.mem, self.s)?;
            for at in 0..self.st.nodes[w as usize].children.len() {
                let child = self.st.nodes[w as usize].children[at];
                stack.push(child, &mut self.mem, self.s)?;
            }
            self.change(w, 0)?.pruned = true;
            self.invalidate_blocking(w);
            for &(u, r, _) in links.iter() {
                if !self.st.nodes[u as usize].pruned {
                    self.remove_link_entry(u, w, inv(r))?;
                }
            }
        }
        Ok(())
    }

    /// Canonicalizes a non-TOP/non-BOT semantic concept `c` to `(canon_concept, positive)` so
    /// complementary concepts share a single predicate bit in `CountInterface::preds`.
    fn canonical_pred(&mut self, c: u32) -> Result<Option<(u32, bool)>, Stop> {
        if c == TOP || c == BOT {
            return Ok(None);
        }
        match self.kb.cons[c as usize] {
            Con::AllNfa(..) | Con::IfAtom(..) | Con::IfSome(..) => return Ok(None),
            Con::Atom(_) | Con::Nom(_) => return Ok(Some((c, true))),
            Con::Not(a) => {
                let pos = self.kb.intern(Con::Atom(a), self.s)?;
                return Ok(Some((pos, false)));
            }
            Con::NotNom(i) => {
                let pos = self.kb.intern(Con::Nom(i), self.s)?;
                return Ok(Some((pos, false)));
            }
            _ => {}
        }
        let Some(nc) = self.kb.try_not(c, self.s)? else {
            return Ok(None);
        };
        if nc < c {
            Ok(Some((nc, false)))
        } else {
            Ok(Some((c, true)))
        }
    }

    fn is_pure_nominal_concept(&self, c: u32) -> Result<bool, Stop> {
        Ok(match &self.kb.cons[c as usize] {
            Con::Nom(_) => true,
            Con::Or(ds) => {
                !ds.is_empty()
                    && !self.s.scan_any(ds, |&d| {
                        Ok(!matches!(self.kb.cons[d as usize], Con::Nom(_)))
                    })?
            }
            _ => false,
        })
    }

    /// Cooperative work + cancellation poll for counted-proxy inner loops.
    fn poll_counted_step(&mut self) -> Result<(), Stop> {
        if *self.work == 0 {
            return Err(Stop::Over);
        }
        *self.work -= 1;
        poll(self.s.limits)?;
        Ok(())
    }

    /// Pre-admits vector growth against `mem` before pushing `val`, covering both old and new
    /// buffers across reallocation and tracking the exact net delta in `held`.
    fn admit_vec_push_ledger<T>(
        v: &mut Vec<T>,
        val: T,
        mem: &mut Ledger<'_>,
        s: &Scratch<'_>,
        held: &mut usize,
    ) -> Result<(), Stop> {
        if v.len() == v.capacity() {
            let old_cap = v.capacity();
            let new_cap = old_cap.saturating_mul(2).max(4);
            let new_bytes = new_cap.checked_mul(size_of::<T>()).ok_or(Stop::Over)?;
            let old_bytes = old_cap.saturating_mul(size_of::<T>());
            mem.take(new_bytes, s)?;
            v.reserve_exact(new_cap - v.len());
            v.push(val);
            mem.give(old_bytes);
            *held = held.saturating_add(new_bytes).saturating_sub(old_bytes);
            return Ok(());
        }
        v.push(val);
        Ok(())
    }

    /// Builds [`CountTold`] projected onto `preds`, enforcing the configured predicate width
    /// limit before projection, representing both wide n-ary and pairwise disjointness via
    /// compact disjoint groups (avoiding `O(n²)` pair materialization), polling work/cancellation
    /// in bounded inner batches, and pre-admitting every buffer against [`Ledger`].
    /// Returns `(told, retained_bytes)` with `retained_bytes` still held on `self.mem`.
    fn build_count_told(&mut self, preds: &[u32]) -> Result<(CountTold, usize), Stop> {
        let mut held = 0usize;
        match self.build_count_told_inner(preds, &mut held) {
            Ok((told, retained)) => {
                let excess = held.saturating_sub(retained);
                if excess > 0 {
                    self.mem.give(excess);
                }
                Ok((told, retained))
            }
            Err(e) => {
                if held > 0 {
                    self.mem.give(held);
                }
                Err(e)
            }
        }
    }

    fn build_count_told_inner(
        &mut self,
        preds: &[u32],
        held: &mut usize,
    ) -> Result<(CountTold, usize), Stop> {
        let npreds = preds.len();
        if npreds > self.st.count.budget.ilp.max_atoms {
            return Err(Stop::Over);
        }
        self.poll_counted_step()?;

        // Pre-admit base `CountTold` outer vectors before allocating.
        let base_told_bytes = npreds.saturating_mul(
            3 * size_of::<Vec<usize>>() + size_of::<Vec<(usize, u32)>>() + size_of::<bool>(),
        );
        self.mem.take(base_told_bytes, self.s)?;
        *held = held.saturating_add(base_told_bytes);
        let mut retained = base_told_bytes;

        let mut told = CountTold {
            implies: vec![Vec::new(); npreds],
            implied_by: vec![Vec::new(); npreds],
            disjoint: vec![Vec::new(); npreds],
            pred_disj_groups: vec![Vec::new(); npreds],
            disj_group_members: Vec::new(),
            unsat: vec![false; npreds],
            clauses: Vec::new(),
        };

        // Pre-admit temporary predicate/atom lookup maps before allocating.
        let maps_bytes = npreds
            .max(4)
            .saturating_mul(4)
            .saturating_mul(size_of::<u32>() + size_of::<usize>());
        self.mem.take(maps_bytes, self.s)?;
        *held = held.saturating_add(maps_bytes);
        let mut pred_of: HashMap<u32, usize> = HashMap::with_capacity(npreds);
        let mut atom_to_pred: HashMap<u32, usize> = HashMap::with_capacity(npreds);
        for (i, &c) in preds.iter().enumerate() {
            if i > 0 && i.is_multiple_of(32) {
                self.poll_counted_step()?;
            }
            pred_of.insert(c, i);
            if let Con::Atom(a) = self.kb.cons[c as usize] {
                atom_to_pred.insert(a, i);
            }
        }

        let mut super_hits: Vec<(u32, usize)> = Vec::new();
        let mut steps = 0usize;
        for (i, &ci) in preds.iter().enumerate() {
            steps += 1;
            if steps.is_multiple_of(32) {
                self.poll_counted_step()?;
            }
            enum ToldConKind {
                Atom(u32),
                And(usize),
                Or(usize),
                Other,
            }
            let kind = match &self.kb.cons[ci as usize] {
                Con::Atom(a) => ToldConKind::Atom(*a),
                Con::And(cs) => ToldConKind::And(cs.len()),
                Con::Or(ds) => ToldConKind::Or(ds.len()),
                _ => ToldConKind::Other,
            };
            match kind {
                ToldConKind::Atom(a) => {
                    let au = a as usize;
                    if au < self.kb.counted.told_types.unsat.len()
                        && self.kb.counted.told_types.unsat[au]
                    {
                        told.unsat[i] = true;
                    }
                    if au < self.kb.counted.told_types.supers.len() {
                        let sup_len = self.kb.counted.told_types.supers[au].len();
                        for si in 0..sup_len {
                            steps += 1;
                            if steps.is_multiple_of(32) {
                                self.poll_counted_step()?;
                            }
                            let u = self.kb.counted.told_types.supers[au][si];
                            Self::admit_vec_push_ledger(
                                &mut super_hits,
                                (u, i),
                                &mut self.mem,
                                self.s,
                                held,
                            )?;
                        }
                    }
                }
                ToldConKind::And(n_ops) => {
                    let map_bytes = n_ops
                        .saturating_add(1)
                        .saturating_mul(size_of::<(usize, bool)>());
                    self.mem.take(map_bytes, self.s)?;
                    *held = held.saturating_add(map_bytes);
                    let mut all_mapped = Vec::with_capacity(n_ops + 1);
                    let mut complete = true;
                    for di in 0..n_ops {
                        steps += 1;
                        if steps.is_multiple_of(32) {
                            self.poll_counted_step()?;
                        }
                        let Con::And(cs) = &self.kb.cons[ci as usize] else {
                            unreachable!("interned concept at ci is immutable Con::And");
                        };
                        let d = cs[di];
                        if let Some((canon, pos)) = self.canonical_pred(d)?
                            && let Some(&j) = pred_of.get(&canon)
                        {
                            // +i => (j, pos)  i.e.  (-i ∨ (j, pos))
                            let cl_bytes = 2 * size_of::<(usize, bool)>();
                            self.mem.take(cl_bytes, self.s)?;
                            *held = held.saturating_add(cl_bytes);
                            let before = *held;
                            Self::admit_vec_push_ledger(
                                &mut told.clauses,
                                vec![(i, false), (j, pos)],
                                &mut self.mem,
                                self.s,
                                held,
                            )?;
                            retained = retained
                                .saturating_add(cl_bytes)
                                .saturating_add(*held)
                                .saturating_sub(before);
                            all_mapped.push((j, !pos));
                        } else {
                            complete = false;
                        }
                    }
                    if complete && !all_mapped.is_empty() {
                        // (∧ (j, pos)) => +i  i.e.  (∨ (j, !pos)) ∨ +i
                        all_mapped.push((i, true));
                        let before = *held;
                        Self::admit_vec_push_ledger(
                            &mut told.clauses,
                            all_mapped,
                            &mut self.mem,
                            self.s,
                            held,
                        )?;
                        retained = retained
                            .saturating_add(map_bytes)
                            .saturating_add(*held)
                            .saturating_sub(before);
                    } else {
                        drop(all_mapped);
                        self.mem.give(map_bytes);
                        *held = held.saturating_sub(map_bytes);
                    }
                }
                ToldConKind::Or(n_ops) => {
                    let map_bytes = n_ops
                        .saturating_add(1)
                        .saturating_mul(size_of::<(usize, bool)>());
                    self.mem.take(map_bytes, self.s)?;
                    *held = held.saturating_add(map_bytes);
                    let mut all_mapped = Vec::with_capacity(n_ops + 1);
                    let mut complete = true;
                    for di in 0..n_ops {
                        steps += 1;
                        if steps.is_multiple_of(32) {
                            self.poll_counted_step()?;
                        }
                        let Con::Or(ds) = &self.kb.cons[ci as usize] else {
                            unreachable!("interned concept at ci is immutable Con::Or");
                        };
                        let d = ds[di];
                        if let Some((canon, pos)) = self.canonical_pred(d)?
                            && let Some(&j) = pred_of.get(&canon)
                        {
                            // (j, pos) => +i  i.e.  ((j, !pos) ∨ +i)
                            let cl_bytes = 2 * size_of::<(usize, bool)>();
                            self.mem.take(cl_bytes, self.s)?;
                            *held = held.saturating_add(cl_bytes);
                            let before = *held;
                            Self::admit_vec_push_ledger(
                                &mut told.clauses,
                                vec![(j, !pos), (i, true)],
                                &mut self.mem,
                                self.s,
                                held,
                            )?;
                            retained = retained
                                .saturating_add(cl_bytes)
                                .saturating_add(*held)
                                .saturating_sub(before);
                            all_mapped.push((j, pos));
                        } else {
                            complete = false;
                        }
                    }
                    if complete && !all_mapped.is_empty() {
                        // +i => (∨ (j, pos))  i.e.  (-i ∨ ∨ (j, pos))
                        all_mapped.push((i, false));
                        let before = *held;
                        Self::admit_vec_push_ledger(
                            &mut told.clauses,
                            all_mapped,
                            &mut self.mem,
                            self.s,
                            held,
                        )?;
                        retained = retained
                            .saturating_add(map_bytes)
                            .saturating_add(*held)
                            .saturating_sub(before);
                    } else {
                        drop(all_mapped);
                        self.mem.give(map_bytes);
                        *held = held.saturating_sub(map_bytes);
                    }
                }
                ToldConKind::Other => {}
            }
        }

        super_hits.sort_unstable();
        super_hits.dedup();
        self.poll_counted_step()?;

        // Index contiguous `(super_atom, start, end)` slices in `super_hits`.
        let mut unique_supers: Vec<(u32, usize, usize)> = Vec::new();
        {
            let mut idx = 0usize;
            while idx < super_hits.len() {
                steps += 1;
                if steps.is_multiple_of(32) {
                    self.poll_counted_step()?;
                }
                let u = super_hits[idx].0;
                let start = idx;
                while idx < super_hits.len() && super_hits[idx].0 == u {
                    steps += 1;
                    if steps.is_multiple_of(32) {
                        self.poll_counted_step()?;
                    }
                    idx += 1;
                }
                Self::admit_vec_push_ledger(
                    &mut unique_supers,
                    (u, start, idx),
                    &mut self.mem,
                    self.s,
                    held,
                )?;
            }
        }

        // Collect subsumptions, wide n-ary disjoint group hits, and compact pairwise disjoint groups.
        let mut wide_group_hits: Vec<(u32, usize)> = Vec::new();
        for ui in 0..unique_supers.len() {
            steps += 1;
            if steps.is_multiple_of(32) {
                self.poll_counted_step()?;
            }
            let (u, start, end) = unique_supers[ui];

            // 1. Told subsumptions: every pred `i` with superclass `u` implies `j = pred(u)`.
            if let Some(&j) = atom_to_pred.get(&u) {
                for &(_, i) in &super_hits[start..end] {
                    steps += 1;
                    if steps.is_multiple_of(32) {
                        self.poll_counted_step()?;
                    }
                    if i != j {
                        let before = *held;
                        Self::admit_vec_push_ledger(
                            &mut told.implies[i],
                            j,
                            &mut self.mem,
                            self.s,
                            held,
                        )?;
                        Self::admit_vec_push_ledger(
                            &mut told.implied_by[j],
                            i,
                            &mut self.mem,
                            self.s,
                            held,
                        )?;
                        retained = retained.saturating_add(*held).saturating_sub(before);
                    }
                }
            }

            // 2. Wide n-ary disjoint groups touched by superclass `u`.
            let g_len = self.kb.atom_disj_groups.get(u as usize).map_or(0, Vec::len);
            for gi in 0..g_len {
                steps += 1;
                if steps.is_multiple_of(32) {
                    self.poll_counted_step()?;
                }
                let g = self.kb.atom_disj_groups[u as usize][gi];
                Self::admit_vec_push_ledger(
                    &mut wide_group_hits,
                    (g, ui),
                    &mut self.mem,
                    self.s,
                    held,
                )?;
            }

            // 3. Pairwise disjointness `(u, v)` represented as a compact 2-side disjoint group
            // (`O(|under(u)| + |under(v)|)` instead of `O(|under(u)| * |under(v)|)` pairs).
            let dj_len = self
                .kb
                .counted
                .told_types
                .pair_disjoint
                .get(u as usize)
                .map_or(0, |s| s.len());
            for vi in 0..dj_len {
                steps += 1;
                if steps.is_multiple_of(32) {
                    self.poll_counted_step()?;
                }
                let v = self.kb.counted.told_types.pair_disjoint[u as usize][vi];
                if u >= v {
                    continue;
                }
                let Ok(v_ui) = unique_supers.binary_search_by_key(&v, |e| e.0) else {
                    continue;
                };
                let (_, v_start, v_end) = unique_supers[v_ui];
                let lg = told.disj_group_members.len();
                let total_members = (end - start).saturating_add(v_end - v_start);
                let mem_bytes = total_members.saturating_mul(size_of::<(usize, u32)>());
                self.mem.take(mem_bytes, self.s)?;
                *held = held.saturating_add(mem_bytes);
                let mut members = Vec::with_capacity(total_members);
                let before_group = *held;
                for &(_, i) in &super_hits[start..end] {
                    steps += 1;
                    if steps.is_multiple_of(32) {
                        self.poll_counted_step()?;
                    }
                    members.push((i, u));
                    Self::admit_vec_push_ledger(
                        &mut told.pred_disj_groups[i],
                        (lg, u),
                        &mut self.mem,
                        self.s,
                        held,
                    )?;
                }
                for &(_, j) in &super_hits[v_start..v_end] {
                    steps += 1;
                    if steps.is_multiple_of(32) {
                        self.poll_counted_step()?;
                    }
                    members.push((j, v));
                    Self::admit_vec_push_ledger(
                        &mut told.pred_disj_groups[j],
                        (lg, v),
                        &mut self.mem,
                        self.s,
                        held,
                    )?;
                }
                Self::admit_vec_push_ledger(
                    &mut told.disj_group_members,
                    members,
                    &mut self.mem,
                    self.s,
                    held,
                )?;
                retained = retained
                    .saturating_add(mem_bytes)
                    .saturating_add(*held)
                    .saturating_sub(before_group);
            }
        }

        // Emit active wide n-ary disjoint groups (only those touched by >= 2 distinct superclasses).
        wide_group_hits.sort_unstable();
        wide_group_hits.dedup();
        {
            let mut idx = 0usize;
            while idx < wide_group_hits.len() {
                steps += 1;
                if steps.is_multiple_of(32) {
                    self.poll_counted_step()?;
                }
                let g = wide_group_hits[idx].0;
                let g_start = idx;
                while idx < wide_group_hits.len() && wide_group_hits[idx].0 == g {
                    steps += 1;
                    if steps.is_multiple_of(32) {
                        self.poll_counted_step()?;
                    }
                    idx += 1;
                }
                if idx - g_start < 2 {
                    continue;
                }
                let lg = told.disj_group_members.len();
                let mut total_members = 0usize;
                for &(_, ui) in &wide_group_hits[g_start..idx] {
                    steps += 1;
                    if steps.is_multiple_of(32) {
                        self.poll_counted_step()?;
                    }
                    let (_, s, e) = unique_supers[ui];
                    total_members = total_members.saturating_add(e - s);
                }
                let mem_bytes = total_members.saturating_mul(size_of::<(usize, u32)>());
                self.mem.take(mem_bytes, self.s)?;
                *held = held.saturating_add(mem_bytes);
                let mut members = Vec::with_capacity(total_members);
                let before_group = *held;
                for &(_, ui) in &wide_group_hits[g_start..idx] {
                    let (u, s, e) = unique_supers[ui];
                    for &(_, i) in &super_hits[s..e] {
                        steps += 1;
                        if steps.is_multiple_of(32) {
                            self.poll_counted_step()?;
                        }
                        members.push((i, u));
                        Self::admit_vec_push_ledger(
                            &mut told.pred_disj_groups[i],
                            (lg, u),
                            &mut self.mem,
                            self.s,
                            held,
                        )?;
                    }
                }
                Self::admit_vec_push_ledger(
                    &mut told.disj_group_members,
                    members,
                    &mut self.mem,
                    self.s,
                    held,
                )?;
                retained = retained
                    .saturating_add(mem_bytes)
                    .saturating_add(*held)
                    .saturating_sub(before_group);
            }
        }

        for list in &mut told.implies {
            steps += 1;
            if steps.is_multiple_of(32) {
                self.poll_counted_step()?;
            }
            list.sort_unstable();
            list.dedup();
        }
        for list in &mut told.implied_by {
            steps += 1;
            if steps.is_multiple_of(32) {
                self.poll_counted_step()?;
            }
            list.sort_unstable();
            list.dedup();
        }

        Ok((told, retained))
    }

    /// Checks whether adding `(source -> anchor, r)` is locally compatible with disjoint roles,
    /// asymmetry, and irreflexivity (`NotSelfRole`).
    fn can_add_anchor_edge(&mut self, source: u32, anchor: u32, r: u32) -> Result<bool, Stop> {
        let sups = self.kb.sup[r as usize].clone();
        for &t in sups.iter() {
            if source == anchor {
                let not_self = self.kb.intern(Con::NotSelfRole(t), self.s)?;
                if self.has(source, not_self) {
                    return Ok(false);
                }
                for &u in self.kb.disjoint_roles[t as usize].iter() {
                    if self.self_dep(source, u).is_some() || sups.binary_search(&u).is_ok() {
                        return Ok(false);
                    }
                }
            } else {
                if self.kb.asymmetric[t as usize]
                    && self.anchor_dep(source, anchor, inv(t)).is_some()
                {
                    return Ok(false);
                }
                for &u in self.kb.disjoint_roles[t as usize].iter() {
                    if self.anchor_dep(source, anchor, u).is_some()
                        || sups.binary_search(&u).is_ok()
                    {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    /// Installs the full upward-closed forward role mask `roles` on proxy child `y` (`parent -> y`),
    /// propagating ranges and parent universals with `dep`.
    fn link_proxy(&mut self, y: u32, roles: &[u32], dep: u32) -> Result<(), Stop> {
        let parent = self.st.nodes[y as usize].parent;
        let up_bytes = roles.len().saturating_mul(ENTRY);
        {
            let ny = self.change(y, up_bytes)?;
            for &t in roles {
                ny.up.push((t, dep));
            }
            ny.up.sort_unstable_by_key(|e| e.0);
        }
        self.invalidate_blocking(y);
        self.tick()?;
        for &t in roles {
            for at in 0..self.kb.range[t as usize].len() {
                let c = self.kb.range[t as usize][at];
                self.add(y, c, dep)?;
            }
            for at in 0..self.kb.range[inv(t) as usize].len() {
                let c = self.kb.range[inv(t) as usize][at];
                self.add(parent, c, dep)?;
            }
        }
        self.propagate_edge_universals(parent, y, roles, false, dep)?;
        Ok(())
    }

    /// Installs a witnessed counted plan on `(source, comp)`, allocating exactly ONE
    /// blockable proxy child per occupied anonymous column (`counts[col] >= 1`) and firing
    /// source observers. Keeps live `Ledger` reservations attached to both the shared solver
    /// payload (`shared`) and the installed `CountPlanState` until final drop.
    #[allow(clippy::too_many_arguments)]
    fn install_count_plan(
        &mut self,
        source: u32,
        comp: u32,
        shared: &Rc<SharedCountPlanData>,
        anchor_slots: Vec<AnchorSlot>,
        anchor_slots_credit: usize,
        enum_complete: bool,
        interface_sig: u64,
        dep: u32,
        record_assumptions: bool,
    ) -> Result<(), Stop> {
        let mut held = anchor_slots_credit;
        let res = self.install_count_plan_inner(
            source,
            comp,
            shared,
            anchor_slots,
            enum_complete,
            interface_sig,
            dep,
            record_assumptions,
            &mut held,
        );
        if held > 0 {
            self.mem.give(held);
        }
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn install_count_plan_inner(
        &mut self,
        source: u32,
        comp: u32,
        shared: &Rc<SharedCountPlanData>,
        anchor_slots: Vec<AnchorSlot>,
        enum_complete: bool,
        interface_sig: u64,
        dep: u32,
        record_assumptions: bool,
        held: &mut usize,
    ) -> Result<(), Stop> {
        let source = self.rep(source);
        if self.st.nodes[source as usize].pruned {
            return Ok(());
        }
        self.prune_count_plan(source, comp)?;

        // Pre-admit `CountPlanState.children` capacity before allocating/pushing proxy children.
        let mut occupied = 0usize;
        for &mult in &shared.counts {
            self.s.scan_step()?;
            occupied += usize::from(mult > 0);
        }
        let children_bytes = occupied.saturating_mul(size_of::<(usize, u32)>());
        self.mem.take(children_bytes, self.s)?;
        *held = held.saturating_add(children_bytes);
        let mut children: Vec<(usize, u32)> = Vec::with_capacity(occupied);
        for (ci, &mult) in shared.counts.iter().enumerate() {
            self.s.scan_step()?;
            if mult == 0 {
                continue;
            }
            // Materializing the three sorted slices may briefly hold both a
            // growing vector and its replacement. Each nonempty vector starts
            // at four entries and at most doubles on growth.
            let mut key_mem = Held::new(self.s.meter);
            let width =
                shared.interface.roles.len().max(4) + 2 * shared.interface.preds.len().max(4);
            key_mem.grow(3 * width * size_of::<u32>(), self.s)?;
            let sem_key = SemanticRegionKey::from_region(&shared.interface, &shared.columns[ci]);
            if record_assumptions {
                self.record_count_assumption(
                    source,
                    comp,
                    interface_sig,
                    sem_key.clone(),
                    ColumnAssumption::Positive,
                    dep,
                )?;
            }
            let y = self.alloc_node(source, false, 0)?;
            let pe_bytes = size_of::<ProxyEdge>().saturating_add(sem_key.heap_bytes());
            let child = self.change(y, pe_bytes)?;
            child.proxy = Some(ProxyEdge {
                owner: source,
                comp,
                region: sem_key.clone(),
                multiplicity: mult,
                existence_dep: dep,
            });
            // Install globals with `dep` (never `0`!) so an optional proxy never backjumps
            // past its own creation choice.
            self.apply_global_with_dep(y, dep)?;
            // Install full closed role mask, ranges, and parent universals.
            self.link_proxy(y, &sem_key.roles, dep)?;
            // Install exact signed region predicates onto `y`.
            for &c in sem_key.pos.iter() {
                self.s.scan_step()?;
                self.add(y, c, dep)?;
            }
            for &c in sem_key.neg.iter() {
                self.s.scan_step()?;
                let nc = self.kb.not(c, self.s)?;
                self.add(y, nc, dep)?;
            }
            children.push((ci, y));
        }

        let mut slot_bytes = vec_bytes(&anchor_slots);
        for slot in &anchor_slots {
            self.s.scan_step()?;
            slot_bytes = slot_bytes.saturating_add(slot.heap_bytes());
        }
        let state_bytes = size_of::<CountPlanState>()
            .saturating_add(2 * size_of::<usize>())
            .saturating_add(
                children
                    .capacity()
                    .saturating_mul(size_of::<(usize, u32)>()),
            )
            .saturating_add(slot_bytes);
        let transferred = *held;
        let live = self
            .mem
            .transfer_to_live(state_bytes, transferred, self.s)?;
        *held = 0;
        let state = Rc::new(CountPlanState {
            comp,
            shared: Rc::clone(shared),
            children,
            anchor_slots,
            enum_complete,
            interface_sig,
            bytes: state_bytes,
            live,
        });
        self.change(source, ENTRY)?.count_plans.push(state);
        self.fire_count_observers(source, comp)?;
        Ok(())
    }

    /// Collects current live distinct required anchors `(rep, closed_roles, edge_dep)` on
    /// `source` for forward roles in component `comp`.
    fn collect_required_anchors(
        &mut self,
        source: u32,
        comp: u32,
        held: &mut Held<'_>,
    ) -> Result<Vec<(u32, Vec<u32>, u32)>, Stop> {
        let mut scratch = Held::new(self.s.meter);
        let mut edges = Vec::new();
        let mut collect = |rep, r, dep| -> Result<(), Stop> {
            self.s.scan_step()?;
            if self.kb.counted.role_in_comp(r, comp) {
                scratch.push_vec(&mut edges, (rep, r, dep), self.s)?;
            }
            Ok(())
        };
        let node = &self.st.nodes[source as usize];
        for &(r, dep) in &node.self_roles {
            collect(source, r, dep)?;
        }
        if let Some(parent) = self.nominal_parent(source) {
            for &(r, dep) in &node.up {
                collect(parent, inv(r), dep)?;
            }
        }
        for &(raw, r, dep) in &node.links {
            let rep = self.rep(raw);
            if !self.st.nodes[rep as usize].pruned {
                collect(rep, r, dep)?;
            } else {
                self.s.scan_step()?;
            }
        }

        dl_rules::sort_polled(&mut edges, &mut |_| self.s.scan_step())?;
        let mut out: Vec<(u32, Vec<u32>, u32)> = Vec::new();
        for (rep, r, dep) in edges {
            self.s.scan_step()?;
            if out.last().is_none_or(|entry| entry.0 != rep) {
                held.push_vec(&mut out, (rep, Vec::new(), 0), self.s)?;
            }
            let (_, roles, edge_dep) = out.last_mut().unwrap();
            if roles.last() != Some(&r) {
                held.push_vec(roles, r, self.s)?;
            }
            *edge_dep = self.union(*edge_dep, dep)?;
        }
        Ok(out)
    }

    /// Checks whether an existing installed `CountPlanState` for `(source, comp)` still
    /// satisfies every active cardinality row, universal, anchor interface, and column cut.
    fn plan_still_valid(&mut self, source: u32, comp: u32) -> Result<bool, Stop> {
        let Some(plan) = self.st.nodes[source as usize]
            .count_plans
            .iter()
            .find(|p| p.comp == comp)
            .cloned()
        else {
            return Ok(false);
        };

        // Check proxy children are live, have matching multiplicity, and are not invalidated.
        if !plan.enum_complete {
            return Ok(false);
        }
        for &(ci, child) in &plan.children {
            self.s.scan_step()?;
            if (child as usize) >= self.st.nodes.len()
                || self.st.nodes[child as usize].pruned
                || self.st.nodes[child as usize].parent != source
                || plan.shared.counts[ci] == 0
                || self.st.nodes[child as usize]
                    .proxy
                    .as_ref()
                    .is_none_or(|pe| pe.multiplicity != plan.shared.counts[ci])
            {
                return Ok(false);
            }
            if self.st.nodes[source as usize].count_assumptions.is_empty() {
                continue;
            }
            let sem =
                SemanticRegionKey::from_region(&plan.shared.interface, &plan.shared.columns[ci]);
            if self.st.nodes[source as usize]
                .count_assumptions
                .iter()
                .any(|e| {
                    e.0 == comp
                        && e.1 == plan.interface_sig
                        && e.2 == sem
                        && e.3 == ColumnAssumption::Zero
                })
            {
                return Ok(false);
            }
        }

        // Check required anchors match `plan.anchor_slots` with distinct live reps & valid types.
        let mut anchor_mem = Held::new(self.s.meter);
        let req_anchors = self.collect_required_anchors(source, comp, &mut anchor_mem)?;
        if req_anchors.len() != plan.anchor_slots.len() {
            return Ok(false);
        }
        for ((rep, req_roles, _), slot) in req_anchors.iter().zip(&plan.anchor_slots) {
            self.s.scan_step()?;
            if *rep != slot.rep
                || self.rep(slot.rep) != slot.rep
                || self.st.nodes[slot.rep as usize].pruned
                || req_roles.as_slice() != slot.chosen_roles.as_ref()
            {
                return Ok(false);
            }
            for &(c, pos) in slot.interface_type.iter() {
                self.s.scan_step()?;
                let want = if pos { c } else { self.kb.not(c, self.s)? };
                if !self.has_or_disjoint(slot.rep, want)? {
                    return Ok(false);
                }
            }
        }

        // Check all active `Least`, `Most`, and `All` constraints on `source` in `comp`.
        let node = Rc::clone(&self.st.nodes[source as usize]);
        for &(c, _) in &node.label {
            self.s.scan_step()?;
            match self.kb.cons[c as usize] {
                Con::Least(1, r, q) if matches!(self.kb.cons[q as usize], Con::Nom(_)) => {
                    if self.kb.counted.role_in_comp(r, comp)
                        && let Con::Nom(i) = self.kb.cons[q as usize]
                    {
                        let z = self.rep(self.st.nom_node[i as usize]);
                        let has_edge = self.anchor_dep(source, z, r).is_some();
                        if !has_edge {
                            return Ok(false);
                        }
                    }
                }
                Con::Least(n, r, q) if self.kb.counted.role_in_comp(r, comp) => {
                    let mut total = 0u128;
                    for &(ci, child) in &plan.children {
                        self.s.scan_step()?;
                        if self.edge_dep(child, r).is_none() {
                            continue;
                        }
                        if q == TOP || self.has_or_disjoint(child, q)? {
                            total = total.saturating_add(plan.shared.counts[ci]);
                        }
                    }
                    for slot in &plan.anchor_slots {
                        self.s.scan_step()?;
                        if slot.chosen_roles.binary_search(&r).is_err() {
                            continue;
                        }
                        if q == TOP || self.has_or_disjoint(slot.rep, q)? {
                            total = total.saturating_add(1);
                        }
                    }
                    if total < u128::from(n) {
                        return Ok(false);
                    }
                }
                Con::Most(n, r, q) if self.kb.counted.role_in_comp(r, comp) => {
                    let nq = if q == TOP {
                        None
                    } else {
                        Some(self.kb.not(q, self.s)?)
                    };
                    let mut total = 0u128;
                    for &(ci, child) in &plan.children {
                        self.s.scan_step()?;
                        if self.edge_dep(child, r).is_none() {
                            continue;
                        }
                        if q == TOP || self.has_or_disjoint(child, q)? {
                            total = total.saturating_add(plan.shared.counts[ci]);
                        } else if let Some(not_q) = nq
                            && !self.has_or_disjoint(child, not_q)?
                        {
                            return Ok(false);
                        }
                    }
                    for slot in &plan.anchor_slots {
                        self.s.scan_step()?;
                        if slot.chosen_roles.binary_search(&r).is_err() {
                            continue;
                        }
                        if q == TOP || self.has_or_disjoint(slot.rep, q)? {
                            total = total.saturating_add(1);
                        } else if let Some(not_q) = nq
                            && !self.has_or_disjoint(slot.rep, not_q)?
                        {
                            return Ok(false);
                        }
                    }
                    if total > u128::from(n) {
                        return Ok(false);
                    }
                }
                Con::All(r, f) if self.kb.counted.role_in_comp(r, comp) => {
                    for &(_, child) in &plan.children {
                        self.s.scan_step()?;
                        if self.edge_dep(child, r).is_some() && !self.has(child, f) {
                            return Ok(false);
                        }
                    }
                    for slot in &plan.anchor_slots {
                        self.s.scan_step()?;
                        if slot.chosen_roles.binary_search(&r).is_ok() && !self.has(slot.rep, f) {
                            return Ok(false);
                        }
                    }
                }
                _ => {}
            }
        }
        for &r in self.kb.counted.role_components[comp as usize].roles.iter() {
            if self.kb.functional[r as usize] {
                let mut total = 0u128;
                for &(ci, child) in &plan.children {
                    self.s.scan_step()?;
                    if self.edge_dep(child, r).is_some() {
                        total = total.saturating_add(plan.shared.counts[ci]);
                    }
                }
                for slot in &plan.anchor_slots {
                    self.s.scan_step()?;
                    if slot.chosen_roles.binary_search(&r).is_ok() {
                        total = total.saturating_add(1);
                    }
                }
                if total > 1 {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Deterministic fast path for `(source, comp)` when there are NO upper-bound (`Most` or
    /// functional) constraints on `comp` and no `ObjectOneOf` / nominal fillers: each `Least`
    /// row is witnessed directly by an independent proxy child of multiplicity `n - anchors`
    /// without `2^k` region enumeration, ILP solving, or `CountSupportCut` branching.
    /// Returns `Ok(Some(changed))` when handled, or `Ok(None)` to fall back to the full ILP path.
    fn try_solve_counted_unconstrained(
        &mut self,
        source: u32,
        comp: u32,
        label: &[(u32, u32)],
        req_anchors: &[(u32, Vec<u32>, u32)],
    ) -> Result<Option<bool>, Stop> {
        let mut held = 0;
        let result = self.solve_unconstrained_inner(source, comp, label, req_anchors, &mut held);
        self.mem.give(held);
        result
    }

    fn solve_unconstrained_inner(
        &mut self,
        source: u32,
        comp: u32,
        label: &[(u32, u32)],
        req_anchors: &[(u32, Vec<u32>, u32)],
        temp_credit: &mut usize,
    ) -> Result<Option<bool>, Stop> {
        let budget = self.st.count.budget;
        let s = self.s;
        let step = |work: &mut usize| -> Result<(), Stop> {
            s.scan_step()?;
            if s.work.get().is_multiple_of(32) {
                *work = work.checked_sub(1).ok_or(Stop::Over)?;
            }
            Ok(())
        };
        let mut scratch = Held::new(s.meter);
        let nroles = self.kb.counted.role_components[comp as usize].roles.len();
        if nroles > budget.ilp.max_roles {
            return Err(Stop::Over);
        }
        let mut base_dep = 0u32;
        for &(_, _, ed) in req_anchors {
            step(self.work)?;
            base_dep = self.union(base_dep, ed)?;
        }

        let mut preds: Vec<u32> = Vec::new();
        let mut pred_idx = FxHashMap::default();
        let mut least_map: FxHashMap<(usize, u32), u128> = FxHashMap::default();
        for &(c, d) in label {
            step(self.work)?;
            match self.kb.cons[c as usize] {
                Con::Least(1, _, q) if matches!(self.kb.cons[q as usize], Con::Nom(_)) => {}
                Con::Least(n, r, q) if n > 0 => {
                    if let Some(lr) = self.kb.counted.local_role_index(r, comp) {
                        base_dep = self.union(base_dep, d)?;
                        if q == BOT {
                            let live = self.live_choice_dep()?;
                            let live_dep = self.union(base_dep, live)?;
                            self.clash_on(source, live_dep)?;
                            unreachable!()
                        }
                        if self.is_pure_nominal_concept(q)? {
                            return Ok(None);
                        }
                        if q != TOP && self.canonical_pred(q)?.is_none() {
                            return Ok(None);
                        }
                        let entry = scratch.map_entry(&mut least_map, (lr, q), s)?;
                        *entry = (*entry).max(u128::from(n));
                    }
                }
                Con::All(r, _) if self.kb.counted.role_in_comp(r, comp) => {
                    base_dep = self.union(base_dep, d)?;
                }
                _ => {}
            }
        }

        if least_map.len() < 2 {
            return Ok(None);
        }

        // Build local role closure & disjointness tables.
        let role_bytes = nroles.saturating_mul(2 * size_of::<Vec<usize>>() + size_of::<u32>());
        self.mem.take(role_bytes, s)?;
        *temp_credit += role_bytes;
        let mut role_sup: Vec<Vec<usize>> = vec![Vec::new(); nroles];
        let mut role_disjoint: Vec<Vec<usize>> = vec![Vec::new(); nroles];
        for i in 0..nroles {
            step(self.work)?;
            let comp_roles: &[u32] = &self.kb.counted.role_components[comp as usize].roles;
            let r = comp_roles[i];
            for &u in self.kb.sup[r as usize].iter() {
                step(self.work)?;
                if let Ok(j) = comp_roles.binary_search(&u) {
                    Self::admit_vec_push_ledger(
                        &mut role_sup[i],
                        j,
                        &mut self.mem,
                        s,
                        temp_credit,
                    )?;
                }
            }
            for &d in self.kb.disjoint_roles[r as usize].iter() {
                step(self.work)?;
                if let Ok(j) = comp_roles.binary_search(&d) {
                    Self::admit_vec_push_ledger(
                        &mut role_disjoint[i],
                        j,
                        &mut self.mem,
                        s,
                        temp_credit,
                    )?;
                }
            }
        }

        // Collect ONLY contradicted observers (whose effect is already contradicted on `source`).
        // Non-contradicted observers fire dynamically via `fire_count_observers` / target hooks.
        scratch.grow(
            nroles.saturating_mul(size_of::<bool>() + size_of::<Vec<(usize, bool)>>()),
            s,
        )?;
        let mut forbidden_role: Vec<bool> = vec![false; nroles];
        let mut forced_lits_by_role: Vec<Vec<(usize, bool)>> = vec![Vec::new(); nroles];
        let mut index_mem = Held::new(s.meter);
        let mut add_fast_pred = |search: &mut Self,
                                 c: u32,
                                 preds: &mut Vec<u32>,
                                 pred_idx: &mut FxHashMap<u32, usize>|
         -> Result<Option<(usize, bool)>, Stop> {
            let Some((canon, pos)) = search.canonical_pred(c)? else {
                return Ok(None);
            };
            let idx = if let Some(&i) = pred_idx.get(&canon) {
                i
            } else {
                let i = preds.len();
                if i >= budget.ilp.max_atoms {
                    return Err(Stop::Over);
                }
                Self::admit_vec_push_ledger(preds, canon, &mut search.mem, s, temp_credit)?;
                *index_mem.map_entry(pred_idx, canon, s)? = i;
                i
            };
            Ok(Some((idx, pos)))
        };

        for gi in 0..self.st.nodes[source as usize].some_guards.len() {
            let (r, target, rest, dg) = self.st.nodes[source as usize].some_guards[gi];
            step(self.work)?;
            if let Some(lr) = self.kb.counted.local_role_index(r, comp)
                && !self.has(source, rest)
            {
                let eff_contradicted = rest == BOT
                    || self
                        .kb
                        .try_not(rest, self.s)?
                        .is_some_and(|nr| self.has(source, nr));
                if eff_contradicted {
                    base_dep = self.union(base_dep, dg)?;
                    if let Some(nr) = self.kb.try_not(rest, self.s)?
                        && let Some(dn) = self.dep_of(source, nr)
                    {
                        base_dep = self.union(base_dep, dn)?;
                    }
                    if target == TOP {
                        forbidden_role[lr] = true;
                    } else if let Some((pi, pos)) =
                        add_fast_pred(self, target, &mut preds, &mut pred_idx)?
                    {
                        scratch.push_vec(&mut forced_lits_by_role[lr], (pi, !pos), s)?;
                    }
                } else if matches!(self.kb.cons[rest as usize], Con::Or(_)) {
                    // Disjunctive observer effects (e.g. `∃r.G ⊑ C1 ⊔ C2` under `¬C1 ∧ ¬C2`)
                    // stay on the full ILP path so observer targets are eagerly split.
                    return Ok(None);
                }
            }
        }
        for lr in 0..nroles {
            step(self.work)?;
            let r = self.kb.counted.role_components[comp as usize].roles[lr];
            let p_idx = (r / 2) as usize;
            let ocount = self.kb.counted.observers_by_role[p_idx].len();
            for at in 0..ocount {
                step(self.work)?;
                let obs_idx = self.kb.counted.observers_by_role[p_idx][at] as usize;
                let obs = self.kb.counted.observers[obs_idx];
                if self.has(source, obs.effect) {
                    continue;
                }
                let eff_contradicted = obs.effect == BOT
                    || self
                        .kb
                        .try_not(obs.effect, self.s)?
                        .is_some_and(|ne| self.has(source, ne));
                if eff_contradicted {
                    if let Some(ne) = self.kb.try_not(obs.effect, self.s)?
                        && let Some(de) = self.dep_of(source, ne)
                    {
                        base_dep = self.union(base_dep, de)?;
                    }
                    if obs.target == TOP {
                        forbidden_role[lr] = true;
                    } else if let Some((pi, pos)) =
                        add_fast_pred(self, obs.target, &mut preds, &mut pred_idx)?
                    {
                        scratch.push_vec(&mut forced_lits_by_role[lr], (pi, !pos), s)?;
                    }
                } else if matches!(self.kb.cons[obs.effect as usize], Con::Or(_)) {
                    return Ok(None);
                }
            }
        }

        // Register filler predicates and sort rows deterministically.
        type FastLeastEntry = (usize, u32, Option<(usize, bool)>, u128);
        let mut least_entries: Vec<FastLeastEntry> = Vec::new();
        scratch.reserve_vec(&mut least_entries, least_map.len(), s)?;
        let mut least_keys = Vec::new();
        scratch.reserve_vec(&mut least_keys, least_map.len(), s)?;
        for &key in least_map.keys() {
            step(self.work)?;
            least_keys.push(key);
        }
        dl_rules::sort_polled(&mut least_keys, &mut |_| step(self.work))?;
        for (lr, q) in least_keys {
            step(self.work)?;
            let min_n = least_map[&(lr, q)];
            let filler = if q == TOP {
                None
            } else {
                add_fast_pred(self, q, &mut preds, &mut pred_idx)?
            };
            least_entries.push((lr, q, filler, min_n));
        }

        let live = self.live_choice_dep()?;
        let live_dep = self.union(base_dep, live)?;

        // Build one independent proxy column per unsatisfied `Least` row.
        // Each row contributes at most one column. Allow for the temporary hash key,
        // both boxed-slice conversions and all three bitsets on every anchor and column.
        let bits = WordSet::word_count(nroles)
            .saturating_add(2 * WordSet::word_count(preds.len()))
            .saturating_mul(size_of::<u64>());
        let nrows = least_entries.len();
        let column_bytes = size_of::<RegionKey>() + size_of::<u128>();
        let payload_bound = size_of::<SharedCountPlanData>()
            .saturating_add(2 * size_of::<usize>())
            .saturating_add(nrows.saturating_mul(size_of::<CountRow>() + column_bytes + bits))
            .saturating_add(
                req_anchors
                    .len()
                    .saturating_mul(size_of::<AnchorChoice>() + bits),
            );
        self.mem.take(payload_bound, s)?;
        *temp_credit += payload_bound;
        scratch.grow(nrows.saturating_mul(column_bytes + bits), s)?;
        let mut columns_vec: Vec<RegionKey> = Vec::with_capacity(nrows);
        let mut counts_vec: Vec<u128> = Vec::with_capacity(nrows);
        let mut col_map: FxHashMap<RegionKey, usize> = FxHashMap::default();
        let mut rows: Vec<CountRow> = Vec::with_capacity(least_entries.len());
        for (lr, q, filler, min_n) in least_entries {
            step(self.work)?;
            rows.push(CountRow {
                role: lr,
                filler,
                min: min_n,
                max: None,
            });
            let r = self.kb.counted.role_components[comp as usize].roles[lr];
            let mut anchor_sat = 0u128;
            for (rep, req_roles, _) in req_anchors {
                step(self.work)?;
                if req_roles.binary_search(&r).is_ok()
                    && (q == TOP || self.has_or_disjoint(*rep, q)?)
                {
                    anchor_sat = anchor_sat.saturating_add(1);
                }
            }
            let need = min_n.saturating_sub(anchor_sat);
            if need == 0 {
                continue;
            }
            // Check role-disjointness and forbidden-role clashes within `role_sup[lr]`.
            let sup = &role_sup[lr];
            for (si, &a) in sup.iter().enumerate() {
                step(self.work)?;
                if forbidden_role[a] {
                    self.clash_on(source, live_dep)?;
                    unreachable!()
                }
                for &b in &sup[si + 1..] {
                    step(self.work)?;
                    if role_disjoint[a].contains(&b) {
                        self.clash_on(source, live_dep)?;
                        unreachable!()
                    }
                }
            }
            let mut rbits = WordSet::new(nroles);
            let mut pos_bits = WordSet::new(preds.len());
            let mut neg_bits = WordSet::new(preds.len());
            for &t in sup {
                step(self.work)?;
                rbits.set(t);
            }
            if let Some((pi, pos)) = filler {
                if pos {
                    pos_bits.set(pi);
                } else {
                    neg_bits.set(pi);
                }
            }
            for &t in sup {
                step(self.work)?;
                for &(opi, opos) in &forced_lits_by_role[t] {
                    step(self.work)?;
                    if opos {
                        if neg_bits.get(opi) {
                            self.clash_on(source, live_dep)?;
                            unreachable!()
                        }
                        pos_bits.set(opi);
                    } else {
                        if pos_bits.get(opi) {
                            self.clash_on(source, live_dep)?;
                            unreachable!()
                        }
                        neg_bits.set(opi);
                    }
                }
            }
            let rk = RegionKey {
                roles: rbits,
                positive: pos_bits,
                negative: neg_bits,
            };
            if let Some(&ci) = col_map.get(&rk) {
                counts_vec[ci] = counts_vec[ci].max(need);
            } else {
                let ci = columns_vec.len();
                if ci >= budget.max_regions.min(budget.ilp.max_regions) {
                    return Err(Stop::Over);
                }
                *scratch.map_entry(&mut col_map, rk.clone(), s)? = ci;
                columns_vec.push(rk);
                counts_vec.push(need);
            }
        }
        drop(col_map);

        // Pre-admit `anchor_slots` (empty `interface_type` since no `Most` needs anchor splitting).
        let mut anchor_slots_credit = req_anchors.len().saturating_mul(size_of::<AnchorSlot>());
        for (_, req_roles, _) in req_anchors {
            step(self.work)?;
            anchor_slots_credit = anchor_slots_credit.saturating_add(
                req_roles
                    .len()
                    .saturating_mul(2)
                    .saturating_mul(size_of::<u32>()),
            );
        }
        self.mem.take(anchor_slots_credit, self.s)?;
        *temp_credit = temp_credit.saturating_add(anchor_slots_credit);

        let mut anchor_choices: Vec<AnchorChoice> = Vec::with_capacity(req_anchors.len());
        let mut anchor_slots: Vec<AnchorSlot> = Vec::with_capacity(req_anchors.len());
        for (rep, req_roles, edge_dep) in req_anchors {
            step(self.work)?;
            let mut rbits = WordSet::new(nroles);
            for &r in req_roles {
                step(self.work)?;
                if let Some(lr) = self.kb.counted.local_role_index(r, comp) {
                    rbits.set(lr);
                }
            }
            anchor_choices.push(AnchorChoice {
                rep: *rep,
                roles: rbits,
                positive: WordSet::new(preds.len()),
                negative: WordSet::new(preds.len()),
            });
            anchor_slots.push(AnchorSlot {
                rep: *rep,
                required_roles: req_roles.clone().into_boxed_slice(),
                chosen_roles: req_roles.clone().into_boxed_slice(),
                interface_type: Box::new([]),
                dep: *edge_dep,
            });
        }

        let mut interface_sig = mix(comp)
            .wrapping_mul(31)
            .wrapping_add(0x9e37_79b9_7f4a_7c15);
        for &p in &preds {
            step(self.work)?;
            interface_sig = interface_sig.wrapping_mul(31).wrapping_add(mix(p));
        }

        let interface = CountInterface {
            roles: self.kb.counted.role_components[comp as usize]
                .roles
                .to_vec(),
            role_sup,
            role_disjoint,
            preds,
            rows,
            observers: Vec::new(),
            role_clauses: Vec::new(),
            forced_false_anon: Vec::new(),
            forced_true_anon: Vec::new(),
            anchors: anchor_choices,
        };
        // Every ledger allocation except the slots now belongs to the shared
        // payload. Boxing sheds the unused column capacity. The scratch guard
        // covers the old buffers until both conversions have finished.
        let unused = (nrows - columns_vec.len()) * (column_bytes + bits);
        let payload_bytes = *temp_credit - anchor_slots_credit - unused;
        let columns = columns_vec.into_boxed_slice();
        let counts = counts_vec.into_boxed_slice();
        let live_counter = self.mem.transfer_to_live(payload_bytes, payload_bytes, s)?;
        *temp_credit -= payload_bytes;
        let shared = Rc::new(SharedCountPlanData {
            interface,
            columns,
            counts,
            bytes: payload_bytes,
            live: live_counter,
        });

        *temp_credit = temp_credit.saturating_sub(anchor_slots_credit);
        self.install_count_plan(
            source,
            comp,
            &shared,
            anchor_slots,
            anchor_slots_credit,
            true,
            interface_sig,
            live_dep,
            false,
        )?;
        Ok(Some(true))
    }

    /// Resolves the counted-proxy cardinality constraints of `(source, comp)`.
    /// Returns `Ok(true)` if the state changed (branched, installed, or fired an observer).
    fn solve_counted(&mut self, source: u32, comp: u32) -> Result<bool, Stop> {
        let mut temp_credit = 0usize;
        let res = self.solve_counted_inner(source, comp, &mut temp_credit);
        if temp_credit > 0 {
            self.mem.give(temp_credit);
        }
        res
    }

    fn solve_counted_inner(
        &mut self,
        source: u32,
        comp: u32,
        temp_credit: &mut usize,
    ) -> Result<bool, Stop> {
        let source = self.rep(source);
        if self.st.nodes[source as usize].pruned {
            return Ok(false);
        }
        self.tick()?;
        let nroles = self.kb.counted.role_components[comp as usize].roles.len();
        if nroles == 0 {
            return Ok(false);
        }

        let mut anchor_mem = Held::new(self.s.meter);
        let req_anchors = self.collect_required_anchors(source, comp, &mut anchor_mem)?;
        let mut label = Vec::new();
        anchor_mem.reserve_vec(
            &mut label,
            self.st.nodes[source as usize].label.len(),
            self.s,
        )?;
        for &entry in &self.st.nodes[source as usize].label {
            self.s.scan_step()?;
            label.push(entry);
        }
        let comp_has_functional = self.kb.counted.role_components[comp as usize]
            .roles
            .iter()
            .any(|&r| self.kb.functional[r as usize]);
        let mut has_least = false;
        let mut has_most = comp_has_functional;
        for &(c, _) in &label {
            self.s.scan_step()?;
            match self.kb.cons[c as usize] {
                Con::Least(1, _, q) if matches!(self.kb.cons[q as usize], Con::Nom(_)) => {}
                Con::Least(_, r, _) if self.kb.counted.role_in_comp(r, comp) => has_least = true,
                Con::Most(_, r, _) if self.kb.counted.role_in_comp(r, comp) => has_most = true,
                _ => {}
            }
        }

        if !has_least && !has_most {
            if self.st.nodes[source as usize]
                .count_plans
                .iter()
                .any(|p| p.comp == comp)
            {
                self.prune_count_plan(source, comp)?;
            }
            // Still ensure global/guarded observers fire on any existing ABox/hasValue links.
            let before_sig = self.st.nodes[source as usize].sig;
            for (rep, roles, edge_dep) in &req_anchors {
                for &r in roles {
                    self.s.scan_step()?;
                    self.fire_global_observers_for_edge(source, *rep, r, *edge_dep)?;
                    self.fire_some_guards_for_edge(source, *rep, r, *edge_dep)?;
                }
            }
            return Ok(self.st.nodes[self.rep(source) as usize].sig != before_sig);
        }

        if !has_least && req_anchors.is_empty() {
            if self.st.nodes[source as usize]
                .count_plans
                .iter()
                .any(|p| p.comp == comp)
            {
                self.prune_count_plan(source, comp)?;
            }
            return Ok(false);
        }

        // Fast path: existing installed plan still satisfies every constraint on `source`.
        if self.plan_still_valid(source, comp)? {
            return self.fire_count_observers(source, comp);
        }

        // Re-planning: prune stale proxy children first so anchors & labels are clean.
        self.prune_count_plan(source, comp)?;

        let budget = self.st.count.budget;
        if nroles > budget.ilp.max_roles {
            return Err(Stop::Over);
        }

        // Deterministic unconstrained fast path: when `(source, comp)` has no `Most` or
        // functional upper bounds and no `ObjectOneOf`, create one independent proxy per
        // unsatisfied `Least` row without `2^k` region enumeration or ILP branching.
        if has_least
            && !has_most
            && !comp_has_functional
            && self.kb.counted.safe_forward_nominals
            && let Some(changed) =
                self.try_solve_counted_unconstrained(source, comp, &label, &req_anchors)?
        {
            return Ok(changed);
        }

        let max_atoms = budget.ilp.max_atoms;

        // Build `CountInterface` for `(source, comp)`.
        let mut preds: Vec<u32> = Vec::new();
        let mut pred_idx: HashMap<u32, usize> = HashMap::new();
        let add_pred = |search: &mut Self,
                        c: u32,
                        preds: &mut Vec<u32>,
                        pred_idx: &mut HashMap<u32, usize>|
         -> Result<Option<(usize, bool)>, Stop> {
            let Some((canon, pos)) = search.canonical_pred(c)? else {
                return Ok(None);
            };
            let idx = if let Some(&i) = pred_idx.get(&canon) {
                i
            } else {
                if preds.len() >= max_atoms {
                    return Err(Stop::Over);
                }
                let i = preds.len();
                preds.push(canon);
                pred_idx.insert(canon, i);
                i
            };
            Ok(Some((idx, pos)))
        };

        let mut base_dep = 0u32;
        for &(_, _, ed) in &req_anchors {
            base_dep = self.union(base_dep, ed)?;
        }

        // Collect rows keyed by `(local_role, Option<(local_pred, pos)>)`.
        // Every counted arithmetic clash (including same-row `min > max`) routes through
        // `enumerate_regions_collected` (`Complete`) + `solve_count_plan` (`ProvedInfeasible`).
        type CountRowKey = (usize, Option<(usize, bool)>);
        type CountRowAcc = (u128, Option<u128>);
        let mut row_map: HashMap<CountRowKey, CountRowAcc> = HashMap::new();
        for &(c, d) in &label {
            match self.kb.cons[c as usize] {
                Con::Least(1, _, q) if matches!(self.kb.cons[q as usize], Con::Nom(_)) => {}
                Con::Least(n, r, q) => {
                    if let Some(lr) = self.kb.counted.local_role_index(r, comp) {
                        base_dep = self.union(base_dep, d)?;
                        let filler = add_pred(self, q, &mut preds, &mut pred_idx)?;
                        let entry = row_map.entry((lr, filler)).or_insert((0, None));
                        entry.0 = entry.0.max(u128::from(n));
                    }
                }
                Con::Most(n, r, q) => {
                    if let Some(lr) = self.kb.counted.local_role_index(r, comp) {
                        base_dep = self.union(base_dep, d)?;
                        let filler = add_pred(self, q, &mut preds, &mut pred_idx)?;
                        let entry = row_map.entry((lr, filler)).or_insert((0, None));
                        let ub = u128::from(n);
                        entry.1 = Some(entry.1.map_or(ub, |cur| cur.min(ub)));
                    }
                }
                _ => {}
            }
        }
        if comp_has_functional {
            for lr in 0..nroles {
                let r = self.kb.counted.role_components[comp as usize].roles[lr];
                if self.kb.functional[r as usize] {
                    let entry = row_map.entry((lr, None)).or_insert((0, None));
                    entry.1 = Some(entry.1.map_or(1, |cur| cur.min(1)));
                }
            }
        }
        let mut rows: Vec<CountRow> = Vec::with_capacity(row_map.len());
        let mut row_keys: Vec<(usize, Option<(usize, bool)>)> = row_map.keys().copied().collect();
        row_keys.sort_unstable();
        for key in row_keys {
            let (min, max) = row_map[&key];
            rows.push(CountRow {
                role: key.0,
                filler: key.1,
                min,
                max,
            });
        }

        // Collect universal and range role clauses for `comp_roles`.
        let mut role_clauses: Vec<CountRoleClause> = Vec::new();
        let ingest_universal = |search: &mut Self,
                                lr: usize,
                                f: u32,
                                preds: &mut Vec<u32>,
                                pred_idx: &mut HashMap<u32, usize>,
                                role_clauses: &mut Vec<CountRoleClause>|
         -> Result<(), Stop> {
            let mut stack = vec![f];
            while let Some(cur) = stack.pop() {
                match search.kb.cons[cur as usize].clone() {
                    Con::Top => {}
                    Con::Bot => {
                        role_clauses.push(CountRoleClause {
                            role: lr,
                            literals: Vec::new(),
                        });
                    }
                    Con::And(cs) => {
                        for &sub in cs.iter() {
                            stack.push(sub);
                        }
                    }
                    Con::Atom(_) | Con::Not(_) | Con::Nom(_) | Con::NotNom(_) => {
                        if let Some(lit) = add_pred(search, cur, preds, pred_idx)? {
                            role_clauses.push(CountRoleClause {
                                role: lr,
                                literals: vec![lit],
                            });
                        }
                    }
                    Con::Or(ds) if ds.len() <= 8 => {
                        let all_simple = ds.iter().all(|&d| {
                            matches!(
                                search.kb.cons[d as usize],
                                Con::Atom(_) | Con::Not(_) | Con::Nom(_) | Con::NotNom(_)
                            )
                        });
                        if all_simple {
                            // Only register fresh predicates for universal disjunctions when
                            // either one disjunct is already tracked or total preds stay modest.
                            let touches_tracked = ds.iter().any(|&d| {
                                search
                                    .canonical_pred(d)
                                    .ok()
                                    .flatten()
                                    .is_some_and(|(canon, _)| pred_idx.contains_key(&canon))
                            });
                            if touches_tracked || preds.len() + ds.len() <= 24 {
                                let mut lits = Vec::with_capacity(ds.len());
                                for &d in ds.iter() {
                                    if let Some(lit) = add_pred(search, d, preds, pred_idx)? {
                                        lits.push(lit);
                                    }
                                }
                                if !lits.is_empty() {
                                    role_clauses.push(CountRoleClause {
                                        role: lr,
                                        literals: lits,
                                    });
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(())
        };

        for lr in 0..nroles {
            let r = self.kb.counted.role_components[comp as usize].roles[lr];
            let r_ranges = self.kb.range[r as usize].clone();
            for f in r_ranges {
                ingest_universal(self, lr, f, &mut preds, &mut pred_idx, &mut role_clauses)?;
            }
        }
        for &(c, d) in &label {
            if let Con::All(r, f) = self.kb.cons[c as usize]
                && let Some(lr) = self.kb.counted.local_role_index(r, comp)
            {
                base_dep = self.union(base_dep, d)?;
                ingest_universal(self, lr, f, &mut preds, &mut pred_idx, &mut role_clauses)?;
            }
        }

        // Collect active observers (both global `SourceObserver`s and `source.some_guards`).
        // Every active observer target predicate is registered; exceeding `max_atoms` returns
        // explicit `Stop::Over` (unknown) rather than silently skipping an observer.
        let mut observers: Vec<CountObserver> = Vec::new();
        let some_guards = self.st.nodes[source as usize].some_guards.clone();
        for (r, target, rest, dg) in some_guards {
            if let Some(lr) = self.kb.counted.local_role_index(r, comp)
                && !self.has(source, rest)
            {
                let eff_contradicted = rest == BOT
                    || self
                        .kb
                        .try_not(rest, self.s)?
                        .is_some_and(|nr| self.has(source, nr));
                if eff_contradicted {
                    base_dep = self.union(base_dep, dg)?;
                    if target == TOP {
                        role_clauses.push(CountRoleClause {
                            role: lr,
                            literals: Vec::new(),
                        });
                    } else if let Some((p, pos)) =
                        add_pred(self, target, &mut preds, &mut pred_idx)?
                    {
                        role_clauses.push(CountRoleClause {
                            role: lr,
                            literals: vec![(p, !pos)],
                        });
                    }
                } else {
                    let filler = if target == TOP {
                        None
                    } else {
                        add_pred(self, target, &mut preds, &mut pred_idx)?
                    };
                    observers.push(CountObserver {
                        role: lr,
                        target: filler,
                        effect: rest,
                    });
                }
            }
        }
        for lr in 0..nroles {
            let r = self.kb.counted.role_components[comp as usize].roles[lr];
            let p_idx = (r / 2) as usize;
            let ocount = self.kb.counted.observers_by_role[p_idx].len();
            for at in 0..ocount {
                if at > 0 && at.is_multiple_of(32) {
                    self.poll_counted_step()?;
                }
                let obs_idx = self.kb.counted.observers_by_role[p_idx][at] as usize;
                let obs = self.kb.counted.observers[obs_idx];
                if self.has(source, obs.effect) {
                    continue;
                }
                let eff_contradicted = obs.effect == BOT
                    || self
                        .kb
                        .try_not(obs.effect, self.s)?
                        .is_some_and(|ne| self.has(source, ne));
                if eff_contradicted {
                    if let Some(ne) = self.kb.try_not(obs.effect, self.s)?
                        && let Some(de) = self.dep_of(source, ne)
                    {
                        base_dep = self.union(base_dep, de)?;
                    }
                    if obs.target == TOP {
                        role_clauses.push(CountRoleClause {
                            role: lr,
                            literals: Vec::new(),
                        });
                    } else if let Some((p, pos)) =
                        add_pred(self, obs.target, &mut preds, &mut pred_idx)?
                    {
                        role_clauses.push(CountRoleClause {
                            role: lr,
                            literals: vec![(p, !pos)],
                        });
                    }
                } else if obs.target == TOP {
                    observers.push(CountObserver {
                        role: lr,
                        target: None,
                        effect: obs.effect,
                    });
                } else if let Some((pi, pos)) =
                    add_pred(self, obs.target, &mut preds, &mut pred_idx)?
                {
                    observers.push(CountObserver {
                        role: lr,
                        target: Some((pi, pos)),
                        effect: obs.effect,
                    });
                }
            }
        }

        // Compute `forced_false_anon` (pure nominals and told-unsat atoms).
        let mut forced_false_anon: Vec<usize> = Vec::new();
        let mut has_nom_pred = false;
        for (i, &c) in preds.iter().enumerate() {
            if self.is_pure_nominal_concept(c)? {
                forced_false_anon.push(i);
                has_nom_pred = true;
            }
        }

        // Resolve all interface predicates lazily on every required anchor `a ∈ req_anchors`.
        // Pre-admit `anchor_slots` (outer buffer + boxed slices) BEFORE allocating so both
        // direct installation and branched `PendingCountPlan` paths stay continuously budgeted.
        let mut anchor_slots_credit = req_anchors.len().saturating_mul(size_of::<AnchorSlot>());
        let pred_slot_bytes = preds.len().saturating_mul(size_of::<(u32, bool)>());
        for (ai, (_, req_roles, _)) in req_anchors.iter().enumerate() {
            if ai > 0 && ai.is_multiple_of(32) {
                self.poll_counted_step()?;
            }
            anchor_slots_credit = anchor_slots_credit.saturating_add(
                req_roles
                    .len()
                    .saturating_mul(2)
                    .saturating_mul(size_of::<u32>())
                    .saturating_add(pred_slot_bytes),
            );
        }
        self.mem.take(anchor_slots_credit, self.s)?;
        *temp_credit = temp_credit.saturating_add(anchor_slots_credit);

        let mut anchor_choices: Vec<AnchorChoice> = Vec::with_capacity(req_anchors.len());
        let mut anchor_slots: Vec<AnchorSlot> = Vec::with_capacity(req_anchors.len());
        for (ai, (rep, req_roles, edge_dep)) in req_anchors.iter().enumerate() {
            if ai > 0 && ai.is_multiple_of(32) {
                self.poll_counted_step()?;
            }
            let mut rbits = WordSet::new(nroles);
            for &r in req_roles {
                if let Some(lr) = self.kb.counted.local_role_index(r, comp) {
                    rbits.set(lr);
                }
            }
            let mut pos_bits = WordSet::new(preds.len());
            let mut neg_bits = WordSet::new(preds.len());
            let mut iface_type: Vec<(u32, bool)> = Vec::with_capacity(preds.len());
            let mut slot_dep = *edge_dep;
            for (pi, &c) in preds.iter().enumerate() {
                let nc = self.kb.not(c, self.s)?;
                if self.has_or_disjoint(*rep, c)? {
                    pos_bits.set(pi);
                    iface_type.push((c, true));
                    if let Some(dc) = self.dep_of(*rep, c) {
                        slot_dep = self.union(slot_dep, dc)?;
                    }
                } else if self.has_or_disjoint(*rep, nc)? {
                    neg_bits.set(pi);
                    iface_type.push((c, false));
                    if let Some(dn) = self.dep_of(*rep, nc) {
                        slot_dep = self.union(slot_dep, dn)?;
                    }
                } else {
                    // Lazily branch `¬c` vs `c` on anchor `rep`, then re-enter `solve_counted`.
                    self.push_count_dirty(source, comp)?;
                    let live = self.live_choice_dep()?;
                    let bdep = self.union(base_dep, live)?;
                    self.choose([Alt::Add(*rep, nc), Alt::Add(*rep, c)], bdep)?;
                    return Ok(true);
                }
            }
            base_dep = self.union(base_dep, slot_dep)?;
            anchor_choices.push(AnchorChoice {
                rep: *rep,
                roles: rbits,
                positive: pos_bits,
                negative: neg_bits,
            });
            anchor_slots.push(AnchorSlot {
                rep: *rep,
                required_roles: req_roles.clone().into_boxed_slice(),
                chosen_roles: req_roles.clone().into_boxed_slice(),
                interface_type: iface_type.into_boxed_slice(),
                dep: slot_dep,
            });
        }

        // Build local role closure & disjointness tables.
        let mut role_sup: Vec<Vec<usize>> = vec![Vec::new(); nroles];
        let mut role_disjoint: Vec<Vec<usize>> = vec![Vec::new(); nroles];
        let mut interface_sig = mix(comp);
        {
            let comp_roles: &[u32] = &self.kb.counted.role_components[comp as usize].roles;
            for (i, &r) in comp_roles.iter().enumerate() {
                for &u in self.kb.sup[r as usize].iter() {
                    if let Ok(j) = comp_roles.binary_search(&u) {
                        role_sup[i].push(j);
                    }
                }
                for &d in self.kb.disjoint_roles[r as usize].iter() {
                    if let Ok(j) = comp_roles.binary_search(&d) {
                        role_disjoint[i].push(j);
                    }
                }
            }

            // Compute deterministic signature of this `CountInterface` for assumption scoping.
            for &r in comp_roles {
                interface_sig = interface_sig.wrapping_mul(31).wrapping_add(mix(r));
            }
        }
        for &p in &preds {
            interface_sig = interface_sig.wrapping_mul(31).wrapping_add(mix(p));
        }
        for rc in &role_clauses {
            interface_sig = interface_sig
                .wrapping_mul(31)
                .wrapping_add(mix(rc.role as u32));
            for &(lp, pos) in &rc.literals {
                interface_sig = interface_sig.wrapping_mul(31).wrapping_add(mix((lp as u32)
                    .wrapping_mul(2)
                    .wrapping_add(u32::from(pos))));
            }
        }

        let (told, told_credit) = self.build_count_told(&preds)?;
        *temp_credit = temp_credit.saturating_add(told_credit);
        let interface = CountInterface {
            roles: self.kb.counted.role_components[comp as usize]
                .roles
                .to_vec(),
            role_sup,
            role_disjoint,
            preds,
            rows,
            observers,
            role_clauses,
            forced_false_anon,
            forced_true_anon: Vec::new(),
            anchors: anchor_choices,
        };
        let iface_credit = interface.heap_bytes();
        self.mem.take(iface_credit, self.s)?;
        *temp_credit = temp_credit.saturating_add(iface_credit);

        // Enumerate disjointness-pruned regions with full Ledger/work/cancel hooks.
        let (enum_status, columns_vec, cols_credit, hook_err, hook_over) = {
            let mut hooks = CountSolveHooks::new(&mut self.mem, self.s, self.work);
            let (st, cols, ret) =
                dl_card::enumerate_regions_collected(&interface, &told, budget, &mut hooks);
            let credit = hooks.transfer_retained(ret);
            (st, cols, credit, hooks.err.take(), hooks.work_exhausted)
        };
        *temp_credit = temp_credit.saturating_add(cols_credit);
        // `told` is no longer needed once region enumeration completes.
        drop(told);
        self.mem.give(told_credit);
        *temp_credit = temp_credit.saturating_sub(told_credit);

        if let Some(e) = hook_err {
            return Err(Stop::Fail(e));
        }
        if hook_over {
            return Err(Stop::Over);
        }
        match enum_status {
            RegionEnumStatus::Complete => {}
            RegionEnumStatus::Budget | RegionEnumStatus::Stopped => {
                return Err(Stop::Over);
            }
        }

        // Map active column assumptions for `(comp, interface_sig)` onto column indices.
        let mut assumptions: Vec<(usize, ColumnAssumption)> = Vec::new();
        let mut has_zero_cut = false;
        let per_sem_key_bytes = size_of::<SemanticRegionKey>().saturating_add(
            interface
                .roles
                .len()
                .saturating_add(interface.preds.len())
                .saturating_mul(size_of::<u32>()),
        );
        let sem_vec_credit = columns_vec.len().saturating_mul(per_sem_key_bytes);
        let sem_map_credit = columns_vec
            .len()
            .saturating_mul(per_sem_key_bytes.saturating_add(2 * size_of::<usize>()));
        self.mem
            .take(sem_vec_credit.saturating_add(sem_map_credit), self.s)?;
        *temp_credit = temp_credit.saturating_add(sem_vec_credit.saturating_add(sem_map_credit));

        let mut sem_keys: Vec<SemanticRegionKey> = Vec::with_capacity(columns_vec.len());
        let mut col_by_sem: HashMap<SemanticRegionKey, usize> =
            HashMap::with_capacity(columns_vec.len());
        for (ci, rk) in columns_vec.iter().enumerate() {
            if ci > 0 && ci.is_multiple_of(32) {
                self.poll_counted_step()?;
            }
            let sk = SemanticRegionKey::from_region(&interface, rk);
            col_by_sem.insert(sk.clone(), ci);
            sem_keys.push(sk);
        }
        let node_assumptions = self.st.nodes[source as usize].count_assumptions.clone();
        for (c2, sig2, sk, kind, adep) in &node_assumptions {
            if *c2 == comp && *sig2 == interface_sig {
                if *kind == ColumnAssumption::Zero {
                    has_zero_cut = true;
                }
                base_dep = self.union(base_dep, *adep)?;
                if let Some(&ci) = col_by_sem.get(sk) {
                    assumptions.push((ci, *kind));
                }
            }
        }
        drop(col_by_sem);
        self.mem.give(sem_map_credit);
        *temp_credit = temp_credit.saturating_sub(sem_map_credit);

        // Pre-admit cloned `CountProblem` buffers and retained `CountPlan::counts` BEFORE
        // calling `solve_count_plan` because `solve_ilp_with_hooks` releases its tracker on drop.
        let problem_clone_credit = interface
            .rows
            .len()
            .saturating_mul(size_of::<CountRow>())
            .saturating_add(
                interface
                    .anchors
                    .len()
                    .saturating_mul(size_of::<AnchorChoice>()),
            )
            .saturating_add(interface.anchors.iter().map(AnchorChoice::heap_bytes).sum());
        let counts_credit = columns_vec.len().saturating_mul(size_of::<u128>());
        self.mem
            .take(problem_clone_credit.saturating_add(counts_credit), self.s)?;
        *temp_credit =
            temp_credit.saturating_add(problem_clone_credit.saturating_add(counts_credit));

        let problem = CountProblem {
            columns: columns_vec,
            rows: interface.rows.clone(),
            anchor_choices: interface.anchors.clone(),
        };
        let (solve_status, ilp_err, ilp_over) = {
            let mut hooks = CountSolveHooks::new(&mut self.mem, self.s, self.work);
            let st = dl_card::solve_count_plan(&problem, &assumptions, budget.ilp, &mut hooks);
            (st, hooks.err.take(), hooks.work_exhausted)
        };
        let CountProblem {
            columns: solved_columns,
            rows: problem_rows,
            anchor_choices: problem_anchors,
        } = problem;
        drop((problem_rows, problem_anchors));
        self.mem.give(problem_clone_credit);
        *temp_credit = temp_credit.saturating_sub(problem_clone_credit);

        if let Some(e) = ilp_err {
            return Err(Stop::Fail(e));
        }
        if ilp_over {
            return Err(Stop::Over);
        }

        match solve_status {
            CountSolveStatus::Budget | CountSolveStatus::Stopped => Err(Stop::Over),
            CountSolveStatus::ProvedInfeasible => {
                drop((solved_columns, sem_keys, interface, anchor_slots));
                self.mem.give(anchor_slots_credit);
                *temp_credit = temp_credit.saturating_sub(anchor_slots_credit);
                let live = self.live_choice_dep()?;
                let live_dep = self.union(base_dep, live)?;

                // 1. Try merging two non-distinct required anchors (no UNA!).
                for i in 0..req_anchors.len() {
                    let a = req_anchors[i].0;
                    for &(b, _, _) in &req_anchors[i + 1..] {
                        if a != b && self.differ(a, b)?.is_none() {
                            self.push_count_dirty(source, comp)?;
                            self.choose([Alt::Merge(b, a), Alt::Distinct(a, b, comp)], live_dep)?;
                            return Ok(true);
                        }
                    }
                }

                // 2. Try adding a compatible extra role in `comp` onto an existing required anchor.
                for (rep, req_roles, _) in &req_anchors {
                    for lr in 0..nroles {
                        let r = self.kb.counted.role_components[comp as usize].roles[lr];
                        if req_roles.binary_search(&r).is_ok() {
                            continue;
                        }
                        if self.st.nodes[source as usize]
                            .forbidden_anchor_edges
                            .contains(&(comp, *rep, r))
                        {
                            continue;
                        }
                        if self.can_add_anchor_edge(source, *rep, r)? {
                            self.push_count_dirty(source, comp)?;
                            self.choose(
                                [
                                    Alt::AddAnchorEdge(source, *rep, r, comp),
                                    Alt::ForbidAnchorEdge(source, *rep, r, comp),
                                ],
                                live_dep,
                            )?;
                            return Ok(true);
                        }
                    }
                }

                // 3. When nominals can witness a cut anonymous column or nominal filler,
                // lazily link an existing named individual as a candidate anchor.
                if self.kb.counted.has_nominals && (has_zero_cut || has_nom_pred) {
                    let mut cand_reps: Vec<u32> = Vec::new();
                    for &(h_src, h_comp, h_ind) in &self.st.count.nom_hints {
                        if h_src == source && h_comp == comp {
                            let r = self.rep(self.st.nom_node[h_ind as usize]);
                            if !self.st.nodes[r as usize].pruned && !cand_reps.contains(&r) {
                                cand_reps.push(r);
                            }
                        }
                    }
                    for &raw_nom in &self.st.nom_node {
                        let r = self.rep(raw_nom);
                        if !self.st.nodes[r as usize].pruned && !cand_reps.contains(&r) {
                            cand_reps.push(r);
                        }
                    }
                    for cand_rep in cand_reps {
                        for lr in 0..nroles {
                            let r = self.kb.counted.role_components[comp as usize].roles[lr];
                            let already = self.anchor_dep(source, cand_rep, r).is_some();
                            if already {
                                continue;
                            }
                            if self.st.nodes[source as usize]
                                .forbidden_anchor_edges
                                .contains(&(comp, cand_rep, r))
                            {
                                continue;
                            }
                            if self.can_add_anchor_edge(source, cand_rep, r)? {
                                self.push_count_dirty(source, comp)?;
                                self.choose(
                                    [
                                        Alt::AddAnchorEdge(source, cand_rep, r, comp),
                                        Alt::ForbidAnchorEdge(source, cand_rep, r, comp),
                                    ],
                                    live_dep,
                                )?;
                                return Ok(true);
                            }
                        }
                    }
                }

                // Exhausted all valid regions and anchor options: sound arithmetic Clash!
                self.clash_on(source, live_dep)?;
                unreachable!()
            }
            CountSolveStatus::Witness(plan) => {
                // Hand off `interface`, `solved_columns`, and `plan.counts` into RAII-tracked
                // `Rc<SharedCountPlanData>` BEFORE releasing `counts_credit`/`cols_credit`/
                // `iface_credit`, so peak conversion and retained `Rc` storage are never unbooked.
                let cols_slice_bytes = solved_columns
                    .len()
                    .saturating_mul(size_of::<RegionKey>())
                    .saturating_add(solved_columns.iter().map(RegionKey::heap_bytes).sum());
                let counts_slice_bytes = plan.counts.len().saturating_mul(size_of::<u128>());
                let payload_bytes = size_of::<SharedCountPlanData>()
                    .saturating_add(2 * size_of::<usize>())
                    .saturating_add(iface_credit)
                    .saturating_add(cols_slice_bytes)
                    .saturating_add(counts_slice_bytes);
                let live_counter = self.mem.track_live(payload_bytes, self.s)?;
                let shared = Rc::new(SharedCountPlanData {
                    interface,
                    columns: solved_columns.into_boxed_slice(),
                    counts: plan.counts.into_boxed_slice(),
                    bytes: payload_bytes,
                    live: live_counter,
                });
                // Old `Vec` buffers are now owned inside `SharedCountPlanData`; release temp credits.
                let handoff = counts_credit
                    .saturating_add(cols_credit)
                    .saturating_add(iface_credit);
                self.mem.give(handoff);
                *temp_credit = temp_credit.saturating_sub(handoff);

                let mut undecided: Vec<usize> = Vec::new();
                for (ci, &mult) in shared.counts.iter().enumerate() {
                    if mult > 0
                        && !assumptions
                            .iter()
                            .any(|&(ai, k)| ai == ci && k == ColumnAssumption::Positive)
                    {
                        undecided.push(ci);
                    }
                }
                let live = self.live_choice_dep()?;
                let live_dep = self.union(base_dep, live)?;
                if undecided.is_empty() {
                    drop(sem_keys);
                    self.mem.give(sem_vec_credit);
                    *temp_credit = temp_credit.saturating_sub(sem_vec_credit);
                    // Move `anchor_slots` and transfer its pre-admitted credit directly into
                    // `install_count_plan` so no duplicate copy is allocated while live.
                    *temp_credit = temp_credit.saturating_sub(anchor_slots_credit);
                    self.install_count_plan(
                        source,
                        comp,
                        &shared,
                        anchor_slots,
                        anchor_slots_credit,
                        true,
                        interface_sig,
                        live_dep,
                        true,
                    )?;
                    return Ok(true);
                }

                // Pre-admit shared `TrackedSupportKeys`, `PendingCountPlan`, and `alts` BEFORE
                // allocating them so no support alternative is constructed unbooked.
                let support_keys_bytes = size_of::<TrackedSupportKeys>()
                    .saturating_add(2 * size_of::<usize>())
                    .saturating_add(
                        undecided
                            .len()
                            .saturating_mul(size_of::<SemanticRegionKey>()),
                    )
                    .saturating_add(
                        undecided
                            .iter()
                            .map(|&ci| sem_keys[ci].heap_bytes())
                            .sum::<usize>(),
                    );
                let keys_live = self.mem.track_live(support_keys_bytes, self.s)?;
                let support_keys = Rc::new(TrackedSupportKeys {
                    keys: undecided
                        .iter()
                        .map(|&ci| sem_keys[ci].clone())
                        .collect::<Vec<_>>()
                        .into_boxed_slice(),
                    bytes: support_keys_bytes,
                    live: keys_live,
                });
                drop(sem_keys);
                self.mem.give(sem_vec_credit);
                *temp_credit = temp_credit.saturating_sub(sem_vec_credit);

                let pending_bytes = size_of::<PendingCountPlan>()
                    .saturating_add(2 * size_of::<usize>())
                    .saturating_add(
                        anchor_slots
                            .capacity()
                            .saturating_mul(size_of::<AnchorSlot>()),
                    )
                    .saturating_add(anchor_slots.iter().map(AnchorSlot::heap_bytes).sum());
                let pending_live =
                    self.mem
                        .transfer_to_live(pending_bytes, anchor_slots_credit, self.s)?;
                *temp_credit = temp_credit.saturating_sub(anchor_slots_credit);
                let pending = Rc::new(PendingCountPlan {
                    shared,
                    anchor_slots,
                    enum_complete: true,
                    interface_sig,
                    bytes: pending_bytes,
                    live: pending_live,
                });

                let alts_vec_bytes = undecided
                    .len()
                    .saturating_add(1)
                    .saturating_mul(size_of::<Alt>());
                self.mem.take(alts_vec_bytes, self.s)?;
                *temp_credit = temp_credit.saturating_add(alts_vec_bytes);

                // Build mutually exclusive & exhaustive Boolean support split:
                //   Branch 0: install preferred support S
                //   Branch j (1..=k): P_0 ∧ ... ∧ P_{j-2} ∧ ¬P_{j-1}
                let mut alts: Vec<Alt> = Vec::with_capacity(undecided.len() + 1);
                alts.push(Alt::InstallCountPlan {
                    source,
                    comp,
                    plan: pending,
                });
                for cut_idx in 0..undecided.len() {
                    alts.push(Alt::CountSupportCut {
                        source,
                        comp,
                        interface_sig,
                        keys: Rc::clone(&support_keys),
                        cut_idx,
                    });
                }
                let meta = (
                    source,
                    comp,
                    interface_sig,
                    self.st.nodes[source as usize].sig,
                    self.st.count.nom_mutations,
                );
                // Transfer `alts_vec_bytes` ownership directly into `choose_inner`.
                *temp_credit = temp_credit.saturating_sub(alts_vec_bytes);
                self.choose_inner(alts, live_dep, Some(meta), alts_vec_bytes)?;
                Ok(true)
            }
        }
    }

    /// Verifies at quiescence that every unblocked live node's counted plans, rows, occupied
    /// proxy regions, anchor reps and observers are valid.
    /// Returns `Ok(true)` when they are, or `Ok(false)` if work was re-queued/fired.
    #[cfg(test)]
    fn verify_count_plan(&mut self) -> Result<bool, Stop> {
        Ok(self.verified_count_map()?.is_some())
    }

    /// Verifies the counted plans and returns the blocking map that they were read under.
    /// `None` when a rule fired or a plan was queued again.
    fn verified_count_map(&mut self) -> Result<Option<HeldVec<'m, BlockState>>, Stop> {
        let block_map = self.blocking_map()?;
        let n = self.st.nodes.len();
        let mut requeued = false;
        let mut fired = false;

        for x in 0..n as u32 {
            if x % 32 == 0 {
                self.tick()?;
            }
            if self.st.nodes[x as usize].pruned || self.st.nodes[x as usize].merged_into != u32::MAX
            {
                continue;
            }
            let node = &self.st.nodes[x as usize];
            if let BlockState::Direct(t) = block_map[x as usize] {
                debug_assert!(
                    !self.st.nodes[t as usize].pruned
                        && matches!(block_map[t as usize], BlockState::Unblocked)
                );
            }
            if !matches!(block_map[x as usize], BlockState::Unblocked) {
                // Skip model harvesting if blocking discharged a cardinality constraint.
                if self.s.scan_any(&node.label, |&(c, _)| {
                    Ok(matches!(
                        self.kb.cons[c as usize],
                        Con::Least(..) | Con::Most(..)
                    ))
                })? {
                    self.st.count.used_blocking = true;
                }
                continue;
            }

            // Keep component capacity charged through the last anchor scan, even
            // when many roles on one nominal back-edge share a component.
            let mut component_mem = Held::new(self.s.meter);
            let mut comps = Vec::new();
            for plan in &node.count_plans {
                self.s.scan_step()?;
                component_mem.push_vec(&mut comps, plan.comp, self.s)?;
            }
            let mut add_role = |r| -> Result<(), Error> {
                if self.kb.counted.is_counted_role(r) {
                    let comp = self.kb.counted.role_comp_of[(r / 2) as usize];
                    component_mem.push_vec(&mut comps, comp, self.s)?;
                }
                Ok(())
            };
            for &(c, _) in &node.label {
                self.s.scan_step()?;
                if let Con::Least(_, r, _) | Con::Most(_, r, _) = self.kb.cons[c as usize] {
                    add_role(r)?;
                }
            }
            for &(_, r, _) in &node.links {
                self.s.scan_step()?;
                add_role(r)?;
            }
            if self.nominal_parent(x).is_some() {
                for &(incoming, _) in &node.up {
                    self.s.scan_step()?;
                    add_role(inv(incoming))?;
                }
            }
            for &(r, _) in &node.self_roles {
                self.s.scan_step()?;
                add_role(r)?;
            }
            dl_rules::sort_polled(&mut comps, &mut |_| self.s.scan_step())?;

            let mut previous = None;
            for comp in comps {
                self.s.scan_step()?;
                if previous == Some(comp) {
                    continue;
                }
                previous = Some(comp);
                let mut has_least = false;
                let mut has_most = false;
                // Adding a missing edge can change x. Keep this component's label
                // stable through change's metered copy-on-write, then read it afresh.
                let snapshot = Rc::clone(&self.st.nodes[x as usize]);
                for &(c, _) in &snapshot.label {
                    self.s.scan_step()?;
                    match self.kb.cons[c as usize] {
                        Con::Least(1, r, q) if matches!(self.kb.cons[q as usize], Con::Nom(_)) => {
                            if self.kb.counted.role_in_comp(r, comp)
                                && let Con::Nom(i) = self.kb.cons[q as usize]
                            {
                                let z = self.rep(self.st.nom_node[i as usize]);
                                let has_edge = self.anchor_dep(x, z, r).is_some();
                                if !has_edge {
                                    let d = self.dep_of(x, c).unwrap_or(0);
                                    self.add_edge(x, z, r, d)?;
                                    fired = true;
                                }
                            }
                        }
                        Con::Least(_, r, _) if self.kb.counted.role_in_comp(r, comp) => {
                            has_least = true;
                        }
                        Con::Most(_, r, _) if self.kb.counted.role_in_comp(r, comp) => {
                            has_most = true;
                        }
                        _ => {}
                    }
                }
                drop(snapshot);
                let mut anchor_mem = Held::new(self.s.meter);
                let req_anchors = self.collect_required_anchors(x, comp, &mut anchor_mem)?;
                if has_least || (has_most && !req_anchors.is_empty()) {
                    if !self.plan_still_valid(x, comp)? {
                        self.push_count_dirty(x, comp)?;
                        requeued = true;
                    } else if self.fire_count_observers(x, comp)? {
                        fired = true;
                    }
                } else {
                    let before_sig = self.st.nodes[x as usize].sig;
                    for (rep, roles, ed) in &req_anchors {
                        for &r in roles {
                            self.s.scan_step()?;
                            self.fire_global_observers_for_edge(x, *rep, r, *ed)?;
                            self.fire_some_guards_for_edge(x, *rep, r, *ed)?;
                        }
                    }
                    if self.st.nodes[self.rep(x) as usize].sig != before_sig {
                        fired = true;
                    }
                }
            }
        }
        Ok((!requeued && !fired).then_some(block_map))
    }

    fn take_count_dirty(&mut self, idx: usize) -> Result<(u32, u32), Stop> {
        let last_idx = self.st.count.dirty.len() - 1;
        let item = self.st.count.dirty[idx];
        if idx != last_idx {
            let last = self.st.count.dirty[last_idx];
            self.st.count.dirty[idx] = last;
            self.push_count_dirty_undo(VecUndo::Set(idx, item))?;
            self.st.count.dirty.pop();
            self.push_count_dirty_undo(VecUndo::Pop(last))?;
        } else {
            self.st.count.dirty.pop();
            self.push_count_dirty_undo(VecUndo::Pop(item))?;
        }
        Ok(item)
    }

    /// Runs one rule. `true` when no rule applies, so the completion graph is complete.
    fn step(&mut self) -> Result<bool, Stop> {
        while let Some((x, c)) = self.st.agenda.pop() {
            if !self.st.nodes[x as usize].pruned {
                self.expand(x, c)?;
            }
        }
        while let Some((x, i)) = self.st.o_queue.pop() {
            let x = self.rep(x);
            let z = self.rep(self.st.nom_node[i as usize]);
            if x != z && !self.st.nodes[x as usize].pruned && !self.st.nodes[z as usize].pruned {
                let nom_c = self.kb.intern(Con::Nom(i), self.s)?;
                let d1 = self.dep_of(x, nom_c).unwrap_or(0);
                let d2 = self.dep_of(z, nom_c).unwrap_or(0);
                let dep = self.union(d1, d2)?;
                self.merge(x, z, dep)?;
                return Ok(false);
            }
        }
        while let Some(x) = self.st.data_dirty.pop() {
            if !self.st.nodes[x as usize].pruned {
                self.check_data(x)?;
            }
        }
        // Run deterministic at-most merges (e.g. functional properties) before branching on `Or`s
        if self.kb.counted.has_non_counted_roles() {
            while let Some(x) = self.st.dirty_det.pop() {
                if !self.st.nodes[x as usize].pruned && self.most_det(x)? {
                    return Ok(false);
                }
            }
            // Fire unconditional (`dep == 0`) root/nominal `∃r.q` restrictions before branching
            // on `Or`s so universal restrictions on those edges can immediately satisfy or refute
            // existential disjuncts (e.g. `Wine` / `MealCourse` in Wine/Food).
            if !self.st.ors.is_empty() && self.st.early_leasts_head < self.st.early_leasts.len() {
                let mut ei = self.st.early_leasts_head;
                let mut can_adv = true;
                while ei < self.st.early_leasts.len() {
                    let i = self.st.early_leasts[ei];
                    let (x, c) = self.st.leasts[i];
                    if x == u32::MAX {
                        ei += 1;
                        if can_adv {
                            self.st.early_leasts_head = ei;
                        }
                        continue;
                    }
                    if self.st.nodes[x as usize].pruned {
                        self.tombstone_least(i)?;
                        ei += 1;
                        if can_adv {
                            self.st.early_leasts_head = ei;
                        }
                        continue;
                    }
                    let p = self.st.nodes[x as usize].parent;
                    if let Con::Least(1, r, q) = self.kb.cons[c as usize]
                        && (p == u32::MAX
                            || (q == TOP && self.st.nodes[p as usize].parent == u32::MAX))
                        && self.dep_of(x, c) == Some(0)
                    {
                        self.tick()?;
                        let (sat, perm) = self.satisfied_status(x, 1, r, q, true)?;
                        if sat {
                            if perm {
                                self.tombstone_least(i)?;
                                ei += 1;
                                if can_adv {
                                    self.st.early_leasts_head = ei;
                                }
                            } else {
                                can_adv = false;
                                ei += 1;
                            }
                            continue;
                        }
                        self.tombstone_least(i)?;
                        if can_adv {
                            self.st.early_leasts_head = ei + 1;
                        }
                        let dep = if self.kb.counted.active {
                            self.proxy_chain_dep(x, 0)?
                        } else {
                            0
                        };
                        let y = self.alloc_node(x, false, 0)?;
                        self.apply_global_with_dep(y, dep)?;
                        self.add(y, q, dep)?;
                        self.link(y, r, dep)?;
                        return Ok(false);
                    }
                    // `dep != 0` won't become `0` later; skip forward cleanly.
                    ei += 1;
                    if can_adv {
                        self.st.early_leasts_head = ei;
                    }
                }
            }
        }
        while let Some((x, c)) = self.pop_best_or()? {
            if self.st.nodes[x as usize].pruned {
                continue;
            }
            let Some(mut dep) = self.dep_of(x, c) else {
                continue;
            };
            let Con::Or(ds) = &self.kb.cons[c as usize] else {
                continue;
            };
            if self.s.scan_any(ds.iter(), |&d| Ok(self.has(x, d)))? {
                continue;
            }
            let ds = Leased::of(ds, &mut self.mem, self.s)?;
            // Refute disjuncts contradicted by negation, disjoint groups, or DifferentIndividuals
            let mut open = Leased::new(&self.mem);
            for &d in ds.iter() {
                self.s.scan_step()?;
                if let Some(not) = self.kb.try_not(d, self.s)?
                    && let Some(e) = self.dep_of(x, not)
                {
                    dep = self.union(dep, e)?;
                    continue;
                }
                let mut refuted = false;
                match self.kb.cons[d as usize] {
                    Con::Atom(a) => {
                        let gcount = self.kb.atom_disj_groups[a as usize].len();
                        for gi in 0..gcount {
                            self.s.scan_step()?;
                            let g = self.kb.atom_disj_groups[a as usize][gi];
                            if let Ok(pos) = self.st.nodes[x as usize]
                                .disj_hit
                                .binary_search_by_key(&g, |e| e.0)
                            {
                                let (_, other_atom, other_dep) =
                                    self.st.nodes[x as usize].disj_hit[pos];
                                if other_atom != a {
                                    dep = self.union(dep, other_dep)?;
                                    refuted = true;
                                    break;
                                }
                            }
                        }
                    }
                    Con::Nom(i) if !self.kb.ind_diff_groups[i as usize].is_empty() => {
                        let nlen = self.st.nodes[x as usize].noms.len();
                        for ni in 0..nlen {
                            self.s.scan_step()?;
                            let (j, dj) = self.st.nodes[x as usize].noms[ni];
                            if j != i
                                && shares_sorted_polled(
                                    &self.kb.ind_diff_groups[i as usize],
                                    &self.kb.ind_diff_groups[j as usize],
                                    self.s,
                                )?
                            {
                                dep = self.union(dep, dj)?;
                                refuted = true;
                                break;
                            }
                        }
                    }
                    _ => {}
                }
                if !refuted {
                    let cost = if let Con::Least(1, r, q) = self.kb.cons[d as usize]
                        && self.satisfied(x, 1, r, q)?
                    {
                        0
                    } else {
                        self.kb.disjunct_cost(d)
                    };
                    open.push((cost, d), &mut self.mem, self.s)?;
                }
            }
            drop(ds);
            dl_rules::sort_polled(&mut open.vec, &mut |_| self.s.scan_step())?;
            let mut alts = Leased::new(&self.mem);
            alts.reserve(open.len(), &mut self.mem, self.s)?;
            for &(_, d) in open.iter() {
                alts.push(Alt::Add(x, d), &mut self.mem, self.s)?;
            }
            drop(open);
            let dep = if self.kb.counted.active {
                self.proxy_chain_dep(x, dep)?
            } else {
                dep
            };
            self.choose_leased(alts, dep)?;
            return Ok(false);
        }
        if self.kb.counted.has_non_counted_roles() && !self.st.dirty.is_empty() {
            let dirty_len = self.st.dirty.len();
            let mut cands = Leased::new(&self.mem);
            cands.reserve(dirty_len, &mut self.mem, self.s)?;
            // Per HKS 2006: apply choose / NN before `≤`-merging, prioritizing nominal
            // nodes with lower nominal levels first.
            for &x in &self.st.dirty {
                self.s.scan_step()?;
                let n = &self.st.nodes[x as usize];
                if !n.pruned {
                    cands.vec.push((!n.is_nominal, n.nom_level, x));
                }
            }
            dl_rules::sort_polled_keys(&mut cands.vec, &mut |_| self.s.scan_step())?;
            cands.vec.dedup();
            // On non-nominal nodes, merge already-confirmed `n + 1` witnesses before
            // running `choose` so redundant neighbours collapse before branching.
            for &(_, _, x) in cands.iter() {
                if !self.st.nodes[x as usize].pruned
                    && !self.st.nodes[x as usize].is_nominal
                    && self.most_merge(x)?
                {
                    return Ok(false);
                }
            }
            for &(_, _, x) in cands.iter() {
                if !self.st.nodes[x as usize].pruned && self.most_choose_or_nn(x)? {
                    return Ok(false);
                }
            }
            drop(cands);
            while let Some(x) = self.pop_dirty()? {
                if !self.st.nodes[x as usize].pruned && self.most_merge(x)? {
                    return Ok(false);
                }
            }
        }
        if self.kb.counted.active && !self.st.count.dirty.is_empty() {
            // Shallowest-first / nominal-first counted-proxy solving, skipping blocked nodes.
            loop {
                let mut best_idx: Option<usize> = None;
                let mut best_key: (bool, u32, u32) = (true, u32::MAX, u32::MAX);
                let mut i = 0usize;
                while i < self.st.count.dirty.len() {
                    let (raw_x, comp) = self.st.count.dirty[i];
                    let x = self.rep(raw_x);
                    if self.st.nodes[x as usize].pruned {
                        self.take_count_dirty(i)?;
                        continue;
                    }
                    let is_nom = self.st.nodes[x as usize].is_nominal;
                    let can_be_blocked = !is_nom && self.st.nodes[x as usize].parent != u32::MAX;
                    if can_be_blocked && self.is_blocked(x)? {
                        self.st.count.used_blocking = true;
                        i += 1;
                        continue;
                    }
                    let key = (!is_nom, x, comp);
                    if key < best_key {
                        best_key = key;
                        best_idx = Some(i);
                    }
                    i += 1;
                }
                let Some(idx) = best_idx else {
                    break;
                };
                let (raw_x, comp) = self.take_count_dirty(idx)?;
                if self.solve_counted(raw_x, comp)? {
                    return Ok(false);
                }
            }
        }
        if self.kb.counted.has_non_counted_roles() {
            // FIFO shallowest-first `≥`-rule for non-counted roles: finds shallow contradictions
            // in O(depth) before expanding deep irrelevant branches, resuming from `leasts_scan`
            // while blocking grows monotonically and checking blocking before `satisfied_status`.
            let mut i = self.leasts_scan.max(self.st.leasts_head);
            let mut can_advance = true;
            while i < self.st.leasts.len() {
                let (x, c) = self.st.leasts[i];
                if x == u32::MAX {
                    if can_advance {
                        self.leasts_scan = i + 1;
                    }
                    i += 1;
                    continue;
                }
                let Con::Least(n, r, q) = self.kb.cons[c as usize] else {
                    self.tombstone_least(i)?;
                    if can_advance {
                        self.leasts_scan = i + 1;
                    }
                    i += 1;
                    continue;
                };
                self.tick()?;
                if self.st.nodes[x as usize].pruned {
                    self.tombstone_least(i)?;
                    if can_advance {
                        self.leasts_scan = i + 1;
                    }
                    i += 1;
                    continue;
                }
                let is_nom = self.st.nodes[x as usize].is_nominal;
                let can_be_blocked = !is_nom && self.st.nodes[x as usize].parent != u32::MAX;
                if can_be_blocked && self.is_blocked(x)? {
                    if self.kb.counted.active {
                        self.st.count.used_blocking = true;
                    }
                    self.first_blocked_least = self.first_blocked_least.min(i);
                    self.last_blocked_node = self.last_blocked_node.max(x);
                    if can_advance {
                        self.leasts_scan = i + 1;
                    }
                    i += 1;
                    continue;
                }
                let (sat, perm) = self.satisfied_status(x, n, r, q, true)?;
                if sat {
                    if perm {
                        self.tombstone_least(i)?;
                        if can_advance {
                            self.leasts_scan = i + 1;
                        }
                    } else {
                        can_advance = false;
                    }
                    i += 1;
                    continue;
                }
                self.tombstone_least(i)?;
                if can_advance {
                    self.leasts_scan = i + 1;
                }
                let Some(dep) = self.dep_of(x, c) else {
                    i += 1;
                    continue;
                };
                let dep = if self.kb.counted.active {
                    self.proxy_chain_dep(x, dep)?
                } else {
                    dep
                };
                let mut made = Leased::new(&self.mem);
                made.reserve(n as usize, &mut self.mem, self.s)?;
                for _ in 0..n {
                    let y = self.alloc_node(x, false, 0)?;
                    self.apply_global_with_dep(y, dep)?;
                    self.add(y, q, dep)?;
                    self.link(y, r, dep)?;
                    made.push(y, &mut self.mem, self.s)?;
                }
                for (a_idx, &a) in made.iter().enumerate() {
                    for &b in &made[a_idx + 1..] {
                        self.set_distinct(a, b, dep)?;
                    }
                }
                return Ok(false);
            }
            // Recheck nominal `choose`/`NN` obligations after blocking settles in case a
            // previously blocked blockable predecessor became unblocked.
            if !self.st.nom_node.is_empty() {
                let mut nom_cands = Leased::new(&self.mem);
                for (idx, node) in self.st.nodes.iter().enumerate() {
                    self.s.scan_step()?;
                    if !node.pruned && node.is_nominal && !node.links.is_empty() {
                        let key = (node.nom_level, idx as u32);
                        nom_cands.push(key, &mut self.mem, self.s)?;
                    }
                }
                dl_rules::sort_polled_keys(&mut nom_cands.vec, &mut |_| self.s.scan_step())?;
                for &(_, x) in nom_cands.iter() {
                    if self.most_choose_or_nn(x)? {
                        return Ok(false);
                    }
                }
            }
        }
        let map = if self.kb.counted.active {
            let Some(map) = self.verified_count_map()? else {
                return Ok(false);
            };
            map
        } else {
            self.blocking_map()?
        };
        if !self.accept_completion(&map)? {
            return Ok(false);
        }
        self.accepted = Some(map);
        Ok(true)
    }

    /// Whether the query holds in some model of `kb`. `None` past a bound of the call.
    /// On `Some(true)` the state holds a complete clash-free completion graph.
    #[cfg(test)]
    fn run(
        &mut self,
        root: &[u32],
        with_root: bool,
        ind_assert: Option<(u32, u32)>,
    ) -> Result<Option<bool>, Error> {
        self.run_with(root, with_root, ind_assert, false, false)
    }

    fn run_with(
        &mut self,
        root: &[u32],
        with_root: bool,
        ind_assert: Option<(u32, u32)>,
        skip_abox: bool,
        from_base: bool,
    ) -> Result<Option<bool>, Error> {
        let mut pending = self
            .start_with(root, with_root, ind_assert, skip_abox, from_base)
            .err();
        loop {
            let stop = match pending.take() {
                Some(stop) => stop,
                None => match self.step() {
                    Ok(true) => return Ok(Some(true)),
                    Ok(false) => continue,
                    Err(stop) => stop,
                },
            };
            match stop {
                Stop::Clash(dep) => match self.retreat(dep) {
                    Ok(true) => {}
                    Ok(false) => return Ok(Some(false)),
                    Err(stop) => pending = Some(stop),
                },
                Stop::Over => return Ok(None),
                Stop::Fail(e) => return Err(e),
            }
        }
    }

    fn init_from_state(&mut self, src: &State) -> Result<(), Stop> {
        let bytes =
            state_vec_bytes(src).saturating_add(src.nodes.len().saturating_mul(size_of::<u32>()));
        self.mem.take(bytes, self.s)?;
        fn copy<T: Clone>(src: &[T], s: &Scratch<'_>) -> Result<Vec<T>, Stop> {
            let mut dst = Vec::with_capacity(src.len());
            for value in src {
                s.scan_step()?;
                dst.push(value.clone());
            }
            Ok(dst)
        }
        self.st.nodes = copy(&src.nodes, self.s)?;
        self.st.nom_node = copy(&src.nom_node, self.s)?;
        self.st.test_root = u32::MAX;
        self.st.ors = copy(&src.ors, self.s)?;
        self.st.dirty = copy(&src.dirty, self.s)?;
        self.st.leasts = copy(&src.leasts, self.s)?;
        self.st.leasts_head = src.leasts_head;
        self.st.early_leasts = copy(&src.early_leasts, self.s)?;
        self.st.early_leasts_head = src.early_leasts_head;
        self.st.count = CountRuntime {
            dirty: copy(&src.count.dirty, self.s)?,
            nom_hints: copy(&src.count.nom_hints, self.s)?,
            dirty_trail: Vec::new(),
            ..src.count
        };
        self.node_stamp = vec![0; self.st.nodes.len()];
        Ok(())
    }

    fn start_abox_only(&mut self) -> Result<(), Stop> {
        if self.kb.inconsistent {
            return Err(Stop::Clash(0));
        }
        let n_inds = self.kb.individuals.len();
        if n_inds == 0 {
            return Ok(());
        }
        let (len, cap) = (self.st.nom_node.len(), self.st.nom_node.capacity());
        if n_inds > cap {
            let grown = n_inds.max(4);
            self.mem.room(
                grown.checked_mul(size_of::<u32>()).ok_or(Stop::Over)?,
                self.s,
            )?;
            self.mem.other += (grown - cap) * size_of::<u32>();
            self.st.nom_node.reserve_exact(grown - len);
        }
        // Allocate and index all initial nominal roots before adding labels so
        // global axioms naming any individual always find `st.nom_node[i]`.
        for _ in 0..n_inds {
            self.s.scan_step()?;
            let x = self.alloc_node(u32::MAX, true, 0)?;
            self.st.nom_node.push(x);
        }
        for i in 0..n_inds as u32 {
            self.s.scan_step()?;
            let x = self.rep(self.st.nom_node[i as usize]);
            let nom_c = self.kb.intern(Con::Nom(i), self.s)?;
            self.add(x, nom_c, 0)?;
        }
        for i in 0..n_inds {
            self.s.scan_step()?;
            let x = self.st.nom_node[i];
            self.apply_global(x)?;
        }
        for i in 0..n_inds {
            self.s.scan_step()?;
            for at in 0..self.kb.ind_assertions[i].len() {
                self.s.scan_step()?;
                let c = self.kb.ind_assertions[i][at];
                let x = self.rep(self.st.nom_node[i]);
                self.add(x, c, 0)?;
            }
        }
        for at in 0..self.kb.obj_assertions.len() {
            self.s.scan_step()?;
            let (a, b, r) = self.kb.obj_assertions[at];
            let xa = self.rep(self.st.nom_node[a as usize]);
            let xb = self.rep(self.st.nom_node[b as usize]);
            self.add_edge(xa, xb, r, 0)?;
        }
        for at in 0..self.kb.same_ind.len() {
            self.s.scan_step()?;
            let (a, b) = self.kb.same_ind[at];
            let xa = self.rep(self.st.nom_node[a as usize]);
            let xb = self.rep(self.st.nom_node[b as usize]);
            if xa != xb {
                self.merge(xb, xa, 0)?;
            }
        }
        Ok(())
    }

    fn drain_deterministic(&mut self) -> Result<(), Stop> {
        loop {
            let mut progressed = false;
            while let Some((x, c)) = self.st.agenda.pop() {
                self.s.scan_step()?;
                if !self.st.nodes[x as usize].pruned {
                    self.expand(x, c)?;
                    progressed = true;
                }
            }
            while let Some((x, i)) = self.st.o_queue.pop() {
                self.s.scan_step()?;
                let x = self.rep(x);
                let z = self.rep(self.st.nom_node[i as usize]);
                if x != z && !self.st.nodes[x as usize].pruned && !self.st.nodes[z as usize].pruned
                {
                    let nom_c = self.kb.intern(Con::Nom(i), self.s)?;
                    let d1 = self.dep_of(x, nom_c).unwrap_or(0);
                    let d2 = self.dep_of(z, nom_c).unwrap_or(0);
                    let dep = self.union(d1, d2)?;
                    self.merge(x, z, dep)?;
                    progressed = true;
                }
            }
            while let Some(x) = self.st.data_dirty.pop() {
                self.s.scan_step()?;
                if !self.st.nodes[x as usize].pruned {
                    self.check_data(x)?;
                    progressed = true;
                }
            }
            if self.kb.counted.has_non_counted_roles() {
                while let Some(x) = self.st.dirty_det.pop() {
                    self.s.scan_step()?;
                    if !self.st.nodes[x as usize].pruned && self.most_det(x)? {
                        progressed = true;
                    }
                }
            }
            if !progressed {
                return Ok(());
            }
        }
    }

    #[cfg(test)]
    fn start(
        &mut self,
        root: &[u32],
        with_root: bool,
        ind_assert: Option<(u32, u32)>,
    ) -> Result<(), Stop> {
        self.start_with(root, with_root, ind_assert, false, false)
    }

    /// Deterministic pre-completion of the ABox at `dep = 0`: drains deterministic rules,
    /// fires unconditional (`dep == 0`) root/nominal `early_leasts`, and unit-propagates
    /// any 0-open (clash) or 1-open disjunctions without ever branching (`next_epoch == 0`).
    fn drain_base_abox_det(&mut self) -> Result<(), Stop> {
        self.drain_deterministic()?;
        loop {
            let mut progressed = false;
            if self.kb.counted.has_non_counted_roles()
                && self.st.early_leasts_head < self.st.early_leasts.len()
            {
                let mut ei = self.st.early_leasts_head;
                let mut can_adv = true;
                while ei < self.st.early_leasts.len() {
                    self.s.scan_step()?;
                    let i = self.st.early_leasts[ei];
                    let (x, c) = self.st.leasts[i];
                    if x == u32::MAX {
                        ei += 1;
                        if can_adv {
                            self.st.early_leasts_head = ei;
                        }
                        continue;
                    }
                    if self.st.nodes[x as usize].pruned {
                        self.tombstone_least(i)?;
                        ei += 1;
                        if can_adv {
                            self.st.early_leasts_head = ei;
                        }
                        continue;
                    }
                    let p = self.st.nodes[x as usize].parent;
                    if let Con::Least(1, r, q) = self.kb.cons[c as usize]
                        && (p == u32::MAX
                            || (q == TOP && self.st.nodes[p as usize].parent == u32::MAX))
                        && self.dep_of(x, c) == Some(0)
                    {
                        self.tick()?;
                        let (sat, perm) = self.satisfied_status(x, 1, r, q, true)?;
                        if sat {
                            if perm {
                                self.tombstone_least(i)?;
                                ei += 1;
                                if can_adv {
                                    self.st.early_leasts_head = ei;
                                }
                            } else {
                                can_adv = false;
                                ei += 1;
                            }
                            continue;
                        }
                        self.tombstone_least(i)?;
                        if can_adv {
                            self.st.early_leasts_head = ei + 1;
                        }
                        let dep = if self.kb.counted.active {
                            self.proxy_chain_dep(x, 0)?
                        } else {
                            0
                        };
                        let y = self.alloc_node(x, false, 0)?;
                        self.apply_global_with_dep(y, dep)?;
                        self.add(y, q, dep)?;
                        self.link(y, r, dep)?;
                        self.drain_deterministic()?;
                        progressed = true;
                        break;
                    }
                    ei += 1;
                    if can_adv {
                        self.st.early_leasts_head = ei;
                    }
                }
            }
            if progressed {
                continue;
            }
            // Scan `st.ors` for any satisfied/dead entry or 0/1-open unit clause at `dep = 0`.
            let mut i = self.st.ors.len();
            while i > 0 {
                self.s.scan_step()?;
                i -= 1;
                self.tick()?;
                let (x, c) = self.st.ors[i];
                if self.st.nodes[x as usize].pruned || self.dep_of(x, c).is_none() {
                    self.st.ors.swap_remove(i);
                    continue;
                }
                let Con::Or(ds) = &self.kb.cons[c as usize] else {
                    self.st.ors.swap_remove(i);
                    continue;
                };
                if self.s.scan_any(ds.iter(), |&d| Ok(self.has(x, d)))? {
                    self.st.ors.swap_remove(i);
                    continue;
                }
                let ds = Leased::of(ds, &mut self.mem, self.s)?;
                let mut only: Option<u32> = None;
                let mut count = 0usize;
                for &d in ds.iter() {
                    self.s.scan_step()?;
                    if let Some(not) = self.kb.try_not(d, self.s)?
                        && self.has(x, not)
                    {
                        continue;
                    }
                    let mut refuted = false;
                    match self.kb.cons[d as usize] {
                        Con::Atom(a) => {
                            for gi in 0..self.kb.atom_disj_groups[a as usize].len() {
                                self.s.scan_step()?;
                                let g = self.kb.atom_disj_groups[a as usize][gi];
                                if let Ok(pos) = self.st.nodes[x as usize]
                                    .disj_hit
                                    .binary_search_by_key(&g, |e| e.0)
                                    && self.st.nodes[x as usize].disj_hit[pos].1 != a
                                {
                                    refuted = true;
                                    break;
                                }
                            }
                        }
                        Con::Nom(ni_id) if !self.kb.ind_diff_groups[ni_id as usize].is_empty() => {
                            for ni in 0..self.st.nodes[x as usize].noms.len() {
                                self.s.scan_step()?;
                                let (j, _) = self.st.nodes[x as usize].noms[ni];
                                if j != ni_id
                                    && shares_sorted_polled(
                                        &self.kb.ind_diff_groups[ni_id as usize],
                                        &self.kb.ind_diff_groups[j as usize],
                                        self.s,
                                    )?
                                {
                                    refuted = true;
                                    break;
                                }
                            }
                        }
                        _ => {}
                    }
                    if !refuted {
                        only = Some(d);
                        count += 1;
                        if count >= 2 {
                            break;
                        }
                    }
                }
                if count == 0 {
                    return Err(Stop::Clash(0));
                }
                if count == 1 {
                    self.st.ors.swap_remove(i);
                    let d = only.unwrap();
                    let xr = self.rep(x);
                    self.add(xr, d, 0)?;
                    self.drain_deterministic()?;
                    progressed = true;
                    break;
                }
            }
            if !progressed {
                break;
            }
        }
        Ok(())
    }

    fn start_with(
        &mut self,
        root: &[u32],
        with_root: bool,
        ind_assert: Option<(u32, u32)>,
        skip_abox: bool,
        from_base: bool,
    ) -> Result<(), Stop> {
        if self.kb.inconsistent {
            return Err(Stop::Clash(0));
        }
        let n_inds = if skip_abox {
            0
        } else {
            self.kb.individuals.len()
        };
        if n_inds > 0 {
            if !from_base {
                self.start_abox_only()?;
            }
            if let Some((ind, con)) = ind_assert {
                let x = self.rep(self.st.nom_node[ind as usize]);
                self.add(x, con, 0)?;
            }
        }
        if with_root || n_inds == 0 {
            let x = self.node(u32::MAX)?;
            self.st.test_root = x;
            for &c in root {
                let x = self.rep(x);
                self.add(x, c, 0)?;
            }
        } else {
            self.st.test_root = u32::MAX;
        }
        Ok(())
    }

    /// Extracts a sound pseudo-model summary for root node `root` of a complete,
    /// clash-free, nominal-free, non-counted tree completion graph.
    fn extract_pseudo_model(&self, root: u32) -> Result<Option<PseudoModel<'m>>, ScanStop> {
        let r = self.rep(root);
        let rnode = &self.st.nodes[r as usize];
        if rnode.pruned || !rnode.links.is_empty() || rnode.is_nominal {
            return Ok(None);
        }
        let mut held = Held::new(self.s.meter);
        let mut atoms: Vec<u32> = Vec::new();
        let mut nots: Vec<u32> = Vec::new();
        let mut if_cons: Vec<(u32, u32)> = Vec::new();
        let mut all_cons: Vec<(u32, u32)> = Vec::new();
        let mut some_guard_keys: Vec<(u32, u32, u32)> = Vec::new();
        let mut most_cons: Vec<(u32, u32)> = Vec::new();
        let mut out_roles: Vec<u32> = Vec::new();
        let mut self_roles: Vec<u32> = Vec::new();
        let mut not_self_roles: Vec<u32> = Vec::new();
        let mut has_data = false;
        let mut child_sensitive = false;

        for &(c, _) in &rnode.label {
            self.s.scan_step()?;
            match self.kb.cons[c as usize] {
                Con::Atom(a) => held.push_vec(&mut atoms, a, self.s)?,
                Con::Not(a) => held.push_vec(&mut nots, a, self.s)?,
                Con::Nom(_) | Con::NotNom(_) => return Ok(None),
                Con::All(role, _) => held.push_vec(&mut all_cons, (role, c), self.s)?,
                Con::AllNfa(q, _) => {
                    for &(role, _) in self.kb.nfa_trans[q as usize].iter() {
                        self.s.scan_step()?;
                        held.push_vec(&mut all_cons, (role, c), self.s)?;
                    }
                }
                Con::IfAtom(a, rest) => held.push_vec(&mut if_cons, (a, rest), self.s)?,
                Con::IfSome(role, atom_b, rest) => {
                    held.push_vec(&mut some_guard_keys, (role, atom_b, rest), self.s)?
                }
                Con::Most(_, role, _) => held.push_vec(&mut most_cons, (role, c), self.s)?,
                Con::SelfRole(role) => {
                    held.push_vec(&mut self_roles, role, self.s)?;
                    held.push_vec(&mut out_roles, role, self.s)?;
                }
                Con::NotSelfRole(role) => held.push_vec(&mut not_self_roles, role, self.s)?,
                Con::Data(_) => has_data = true,
                Con::Top | Con::Bot | Con::And(_) | Con::Or(_) | Con::Least(..) => {}
            }
        }
        for &(role, _) in &rnode.self_roles {
            self.s.scan_step()?;
            held.push_vec(&mut self_roles, role, self.s)?;
            held.push_vec(&mut out_roles, role, self.s)?;
        }
        for (role, &is_refl) in self.kb.reflexive.iter().enumerate() {
            self.s.scan_step()?;
            if is_refl {
                held.push_vec(&mut self_roles, role as u32, self.s)?;
                held.push_vec(&mut out_roles, role as u32, self.s)?;
            }
        }
        for &(a, rest, _) in &rnode.guards {
            self.s.scan_step()?;
            held.push_vec(&mut if_cons, (a, rest), self.s)?;
        }
        for &(role, atom_b, rest, _) in &rnode.some_guards {
            self.s.scan_step()?;
            held.push_vec(&mut some_guard_keys, (role, atom_b, rest), self.s)?;
        }
        for &child_raw in &rnode.children {
            self.s.scan_step()?;
            let child = self.rep(child_raw);
            let cnode = &self.st.nodes[child as usize];
            if cnode.pruned {
                continue;
            }
            for &(up_r, _) in &cnode.up {
                self.s.scan_step()?;
                held.push_vec(&mut out_roles, up_r, self.s)?;
            }
            if !child_sensitive {
                if !cnode.some_guards.is_empty() {
                    for &(sr, _, _, _) in &cnode.some_guards {
                        self.s.scan_step()?;
                        let inv_sr = inv(sr);
                        if cnode.up.binary_search_by_key(&inv_sr, |e| e.0).is_ok() {
                            child_sensitive = true;
                            break;
                        }
                    }
                }
                if !child_sensitive {
                    for &(cc, _) in &cnode.label {
                        self.s.scan_step()?;
                        if let Con::Most(_, mr, _) = self.kb.cons[cc as usize] {
                            let inv_mr = inv(mr);
                            if cnode.up.binary_search_by_key(&inv_mr, |e| e.0).is_ok() {
                                child_sensitive = true;
                                break;
                            }
                        }
                    }
                }
            }
        }
        let mut disj_hit = Vec::new();
        held.reserve_vec(&mut disj_hit, rnode.disj_hit.len(), self.s)?;
        for &(g, a, _) in &rnode.disj_hit {
            self.s.scan_step()?;
            disj_hit.push((g, a));
        }

        fn sort_unique<T: Copy + Ord>(v: &mut Vec<T>, s: &Scratch<'_>) -> Result<(), ScanStop> {
            dl_rules::sort_polled(v, &mut |_| s.scan_step())?;
            let mut previous = None;
            retain_scanned(v, 0, |&x| Ok(previous.replace(x) != Some(x)), s)
        }
        for v in [
            &mut atoms,
            &mut nots,
            &mut out_roles,
            &mut self_roles,
            &mut not_self_roles,
        ] {
            sort_unique(v, self.s)?;
        }
        for v in [&mut if_cons, &mut all_cons, &mut most_cons] {
            sort_unique(v, self.s)?;
        }
        sort_unique(&mut some_guard_keys, self.s)?;

        Ok(Some(PseudoModel {
            summary: PseudoSummary {
                atoms,
                nots,
                disj_hit,
                if_cons,
                all_cons,
                some_guard_keys,
                most_cons,
                out_roles,
                self_roles,
                not_self_roles,
                has_data,
                child_sensitive,
            },
            _held: held,
        }))
    }

    /// Collects real named class IDs in the label of `rep(node_id)`.
    fn node_atoms(&self, node_id: u32, out: &mut Vec<u32>) -> Result<(), ScanStop> {
        out.clear();
        let rep = self.rep(node_id);
        let real = self.kb.atoms.len() as u32;
        for &(c, _) in &self.st.nodes[rep as usize].label {
            self.s.scan_step()?;
            if let Con::Atom(a) = self.kb.cons[c as usize]
                && a < real
            {
                out.push(a);
            }
        }
        dl_rules::sort_polled(out, &mut |_| self.s.scan_step())
    }
}

fn state_vec_bytes(st: &State) -> usize {
    vec_bytes(&st.nodes)
        .saturating_add(vec_bytes(&st.nom_node))
        .saturating_add(vec_bytes(&st.agenda))
        .saturating_add(vec_bytes(&st.o_queue))
        .saturating_add(vec_bytes(&st.data_dirty))
        .saturating_add(vec_bytes(&st.dirty_det))
        .saturating_add(vec_bytes(&st.ors))
        .saturating_add(vec_bytes(&st.dirty))
        .saturating_add(vec_bytes(&st.leasts))
        .saturating_add(vec_bytes(&st.early_leasts))
        .saturating_add(vec_bytes(&st.count.dirty))
        .saturating_add(vec_bytes(&st.count.nom_hints))
}

fn snapshot_bytes<T>(st: &State, live: &Cell<usize>) -> usize {
    // The boxed snapshot and its Rc allocation (two counts and the live counter).
    live.get()
        .saturating_add(state_vec_bytes(st))
        .saturating_add(size_of::<T>() + 3 * size_of::<usize>())
}

fn clear_state_deps(st: &mut State, s: &Scratch<'_>) -> Result<bool, ScanStop> {
    for node_rc in &mut st.nodes {
        s.scan_step()?;
        let Some(node) = Rc::get_mut(node_rc) else {
            return Ok(false);
        };
        for e in &mut node.up {
            s.scan_step()?;
            e.1 = 0;
        }
        for e in &mut node.links {
            s.scan_step()?;
            e.2 = 0;
        }
        for e in &mut node.self_roles {
            s.scan_step()?;
            e.1 = 0;
        }
        for e in &mut node.label {
            s.scan_step()?;
            e.1 = 0;
        }
        for e in &mut node.distinct {
            s.scan_step()?;
            e.1 = 0;
        }
        for e in &mut node.disj_hit {
            s.scan_step()?;
            e.2 = 0;
        }
        for e in &mut node.noms {
            s.scan_step()?;
            e.1 = 0;
        }
        for e in &mut node.guards {
            s.scan_step()?;
            e.2 = 0;
        }
        for e in &mut node.some_guards {
            s.scan_step()?;
            e.3 = 0;
        }
        for e in &mut node.count_assumptions {
            s.scan_step()?;
            e.4 = 0;
        }
        if let Some(proxy) = &mut node.proxy {
            proxy.existence_dep = 0;
        }
        for plan_rc in &mut node.count_plans {
            s.scan_step()?;
            let Some(plan) = Rc::get_mut(plan_rc) else {
                return Ok(false);
            };
            for slot in &mut plan.anchor_slots {
                s.scan_step()?;
                slot.dep = 0;
            }
        }
    }
    st.count.last_clash_node = None;
    Ok(true)
}

impl Kb {
    /// Builds a complete, clash-free ABox completion graph once per `Kb` when individuals are
    /// present, zeroing all dependencies so class tests can try a COW fast-witness search
    /// without re-solving ABox disjunctions and existentials on every query.
    fn ensure_complete_abox(&mut self, work: &mut usize, s: &Scratch<'_>) -> Result<(), Error> {
        if self.individuals.is_empty()
            || self.inconsistent
            || !self.reuses_abox()
            || !matches!(self.complete_abox, CompleteAboxState::Unbuilt)
        {
            return Ok(());
        }
        const COMPLETE_WORK: usize = 1 << 22;
        let mut local_work = (*work).min(COMPLETE_WORK);
        let before_work = local_work;
        let mut search = Search::new(self, s, &mut local_work);
        let verdict = search.run_with(&[], false, None, false, false);
        let outcome = match verdict {
            Ok(Some(true)) => {
                // Snapshot searches start with no choices to undo.
                search.st.count.dirty_trail = Vec::new();
                let st = std::mem::take(&mut search.st);
                let live = Rc::clone(&search.mem.nodes);
                let branched = search.next_epoch > 0;
                // A plan of counted children reads more than the neighbours of its node.
                let counted = search.kb.counted.active;
                let checked = search.accepted.take().filter(|_| !counted);
                Ok(Some((st, live, branched, checked)))
            }
            Ok(Some(false)) => Ok(None),
            Ok(None) | Err(Error::Memory { .. }) => Err(None),
            Err(e) => Err(Some(e)),
        };
        drop(search);
        *work = (*work).saturating_sub(before_work - local_work);
        match outcome {
            Ok(Some((mut st, live, branched, checked))) => {
                let forbidden = s.scan_any(&st.nodes, |n| Ok(!n.forbidden_anchor_edges.is_empty()));
                let Some(has_forbidden) = ScanStop::finish(forbidden)? else {
                    self.complete_abox = CompleteAboxState::Unavailable;
                    return Ok(());
                };
                if ScanStop::finish(clear_state_deps(&mut st, s))? != Some(true) {
                    drop(st);
                    self.complete_abox = CompleteAboxState::Unavailable;
                    return Ok(());
                }
                let blocks = checked.as_ref().map_or(0, |map| map.len());
                let bytes = snapshot_bytes::<CompleteAbox>(&st, &live)
                    .saturating_add(blocks.saturating_mul(size_of::<BlockState>()));
                match self.mem.need(bytes, s) {
                    Ok(()) => {
                        self.complete_abox = CompleteAboxState::Ready(Box::new(CompleteAbox {
                            st,
                            deterministic: !branched && !has_forbidden,
                            checked: checked.map_or_else(Vec::new, |map| map.to_vec()),
                            _live: live,
                        }));
                    }
                    Err(Error::Memory { .. }) => {
                        drop(st);
                        self.complete_abox = CompleteAboxState::Unavailable;
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(None) => {
                self.inconsistent = true;
                self.complete_abox = CompleteAboxState::Unavailable;
                #[cfg(test)]
                controls::audit_refutation(self, &[], false, None, false, s)?;
            }
            Err(None) => {
                self.complete_abox = CompleteAboxState::Unavailable;
            }
            Err(Some(e)) => return Err(e),
        }
        Ok(())
    }

    /// Builds the deterministic ABox pre-completion snapshot once per `Kb` when individuals
    /// are present. If deterministic closure clashes at `dep = 0`, marks `kb.inconsistent`.
    fn ensure_base_abox(&mut self, work: &mut usize, s: &Scratch<'_>) -> Result<(), Error> {
        if self.individuals.is_empty()
            || self.inconsistent
            || !self.reuses_abox()
            || !matches!(self.base_abox, BaseAboxState::Unbuilt)
        {
            return Ok(());
        }
        const BASE_WORK: usize = 1 << 22;
        let mut local_work = (*work).min(BASE_WORK);
        let before_work = local_work;
        let mut search = Search::new(self, s, &mut local_work);
        let built = search
            .start_abox_only()
            .and_then(|()| search.drain_base_abox_det());
        let outcome = match built {
            Ok(()) => {
                // Snapshot searches start with no choices to undo.
                search.st.count.dirty_trail = Vec::new();
                let st = std::mem::take(&mut search.st);
                let live = Rc::clone(&search.mem.nodes);
                Ok(Some((st, live)))
            }
            Err(Stop::Clash(_)) => Ok(None),
            Err(Stop::Over) | Err(Stop::Fail(Error::Memory { .. })) => Err(None),
            Err(Stop::Fail(e)) => Err(Some(e)),
        };
        drop(search);
        *work = (*work).saturating_sub(before_work - local_work);
        match outcome {
            Ok(Some((st, live))) => {
                let bytes = snapshot_bytes::<BaseAbox>(&st, &live);
                match self.mem.need(bytes, s) {
                    Ok(()) => {
                        self.base_abox =
                            BaseAboxState::Ready(Box::new(BaseAbox { st, _live: live }));
                    }
                    Err(Error::Memory { .. }) => {
                        drop(st);
                        self.base_abox = BaseAboxState::Unavailable;
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(None) => {
                self.inconsistent = true;
                self.base_abox = BaseAboxState::Unavailable;
                #[cfg(test)]
                controls::audit_refutation(self, &[], false, None, false, s)?;
            }
            Err(None) => {
                self.base_abox = BaseAboxState::Unavailable;
            }
            Err(Some(e)) => return Err(e),
        }
        Ok(())
    }
}

/// Compact root pseudo-model summary for sound O(label) non-subsumption merging
/// (Horrocks & Patel-Schneider 1999) on nominal-free, non-counted tree models.
struct PseudoModel<'m> {
    summary: PseudoSummary,
    _held: Held<'m>,
}

impl std::ops::Deref for PseudoModel<'_> {
    type Target = PseudoSummary;
    fn deref(&self) -> &PseudoSummary {
        &self.summary
    }
}

struct PseudoSummary {
    atoms: Vec<u32>,
    nots: Vec<u32>,
    disj_hit: Vec<(u32, u32)>,
    if_cons: Vec<(u32, u32)>,
    all_cons: Vec<(u32, u32)>,
    some_guard_keys: Vec<(u32, u32, u32)>,
    most_cons: Vec<(u32, u32)>,
    out_roles: Vec<u32>,
    self_roles: Vec<u32>,
    not_self_roles: Vec<u32>,
    has_data: bool,
    child_sensitive: bool,
}

fn disj_groups_compatible(
    a: &[(u32, u32)],
    b: &[(u32, u32)],
    s: &Scratch<'_>,
) -> Result<bool, ScanStop> {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        s.scan_step()?;
        match a[i].0.cmp(&b[j].0) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                if a[i].1 != b[j].1 {
                    return Ok(false);
                }
                i += 1;
                j += 1;
            }
        }
    }
    Ok(true)
}

fn pseudo_mergeable(
    a: &PseudoSummary,
    b: &PseudoSummary,
    kb: &Kb,
    s: &Scratch<'_>,
) -> Result<bool, ScanStop> {
    tally!(kb, merges_tried);
    let merged = summaries_merge(a, b, kb, s)?;
    #[cfg(test)]
    if merged {
        tally!(kb, merges_made);
    }
    Ok(merged)
}

fn summaries_merge(
    a: &PseudoSummary,
    b: &PseudoSummary,
    kb: &Kb,
    s: &Scratch<'_>,
) -> Result<bool, ScanStop> {
    if a.child_sensitive
        || b.child_sensitive
        || (a.has_data && b.has_data)
        || !disj_groups_compatible(&a.disj_hit, &b.disj_hit, s)?
    {
        return Ok(false);
    }
    // Check each root's constraints against the other root's labels and roles.
    for (left, right) in [(a, b), (b, a)] {
        if shares_sorted_polled(&left.atoms, &right.nots, s)?
            || shares_sorted_polled(&left.self_roles, &right.not_self_roles, s)?
        {
            return Ok(false);
        }
        for &(atom, rest) in &right.if_cons {
            s.scan_step()?;
            if left.atoms.binary_search(&atom).is_ok()
                && left.if_cons.binary_search(&(atom, rest)).is_err()
            {
                return Ok(false);
            }
        }
        for &(role, con) in &right.all_cons {
            s.scan_step()?;
            if left.out_roles.binary_search(&role).is_ok()
                && left.all_cons.binary_search(&(role, con)).is_err()
            {
                return Ok(false);
            }
        }
        for &key in &right.some_guard_keys {
            s.scan_step()?;
            if left.out_roles.binary_search(&key.0).is_ok()
                && left.some_guard_keys.binary_search(&key).is_err()
            {
                return Ok(false);
            }
        }
        for &(role, con) in &right.most_cons {
            s.scan_step()?;
            if left.out_roles.binary_search(&role).is_ok()
                && (left.most_cons.binary_search(&(role, con)).is_err()
                    || right.out_roles.binary_search(&role).is_ok())
            {
                return Ok(false);
            }
        }
    }
    for &role in &a.self_roles {
        s.scan_step()?;
        if shares_sorted_polled(&kb.disjoint_roles[role as usize], &b.self_roles, s)? {
            return Ok(false);
        }
    }
    Ok(true)
}

const MAX_PSEUDO_MODELS: usize = 4096;

struct PseudoCache<'m> {
    pos: FxHashMap<u32, PseudoModel<'m>>,
    /// `Some(pm)` when `¬D` is satisfiable with pseudo-model `pm`; `None` when `¬D` is UNSAT (`⊤ ⊑ D`).
    neg: FxHashMap<u32, Option<PseudoModel<'m>>>,
    tables: Held<'m>,
    #[cfg(test)]
    tally: Arc<controls::Tally>,
}

impl<'m> PseudoCache<'m> {
    /// Empty tables for the tests of `kb`.
    #[cfg_attr(not(test), allow(unused_variables, unused_mut))]
    fn for_kb(kb: &Kb, meter: &'m Meter<'m>) -> Self {
        let mut cache = Self::new(meter);
        #[cfg(test)]
        {
            cache.tally = Arc::clone(&kb.controls.tally);
        }
        cache
    }

    fn new(meter: &'m Meter<'m>) -> Self {
        Self {
            pos: FxHashMap::default(),
            neg: FxHashMap::default(),
            tables: Held::new(meter),
            #[cfg(test)]
            tally: Arc::default(),
        }
    }

    fn insert_pos(&mut self, a: u32, pm: PseudoModel<'m>, s: &Scratch<'_>) -> Result<(), Error> {
        if self.pos.len() >= MAX_PSEUDO_MODELS || self.pos.contains_key(&a) {
            return Ok(());
        }
        #[cfg(test)]
        self.tally.positive_models.add(1);
        let before = self.tables.meter.mark();
        s.hash_map_insert(&mut self.pos, a, pm)?;
        self.tables.bytes += self.tables.meter.mark() - before;
        Ok(())
    }

    fn insert_neg(
        &mut self,
        d: u32,
        sat: bool,
        pm: Option<PseudoModel<'m>>,
        s: &Scratch<'_>,
    ) -> Result<(), Error> {
        // A model without an extractable summary gives no reusable decision.
        // Only a proved contradiction can populate the UNSAT entry.
        if sat && pm.is_none() {
            return Ok(());
        }
        let pm = if sat { pm } else { None };
        if self.neg.len() >= MAX_PSEUDO_MODELS || self.neg.contains_key(&d) {
            return Ok(());
        }
        #[cfg(test)]
        if sat {
            self.tally.negative_models.add(1);
        } else {
            self.tally.universal_classes.add(1);
        }
        *self.tables.map_entry(&mut self.neg, d, s)? = pm;
        Ok(())
    }
}

/// The most labels that a [`ModelCache`] keeps.
const MAX_HARVESTED: usize = 4096;

/// Cache of live-node atom labels harvested from complete clash-free models,
/// indexed by atom so refutation checks only scan models containing the subject atom.
struct ModelCache {
    labels: Vec<Box<[u32]>>,
    by_atom: Vec<Vec<u32>>,
    seen: FxHashSet<u64>,
    bytes: usize,
    #[cfg(test)]
    tally: Arc<controls::Tally>,
}

impl ModelCache {
    #[cfg(test)]
    fn new() -> Self {
        ModelCache {
            labels: Vec::new(),
            by_atom: Vec::new(),
            seen: FxHashSet::default(),
            bytes: 0,
            tally: Arc::default(),
        }
    }

    /// A cache for the classes of `kb`.
    fn for_kb(kb: &Kb, s: &Scratch<'_>) -> Result<Self, Error> {
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut cache = Self::with_atoms(kb.atoms.len(), s)?;
        #[cfg(test)]
        {
            cache.tally = Arc::clone(&kb.controls.tally);
        }
        Ok(cache)
    }

    fn with_atoms(n_atoms: usize, s: &Scratch<'_>) -> Result<Self, Error> {
        let base = n_atoms.saturating_mul(size_of::<Vec<u32>>());
        s.grow(base)?;
        Ok(ModelCache {
            labels: Vec::new(),
            by_atom: vec![Vec::new(); n_atoms],
            seen: FxHashSet::default(),
            bytes: base,
            #[cfg(test)]
            tally: Arc::default(),
        })
    }

    /// Top occurs in every model. A named subject only has evidence in
    /// models containing its atom. Keep the distinction even for an empty
    /// posting, which gives no evidence of satisfiability.
    fn evidence(&self, subject: Option<u32>) -> impl Iterator<Item = &[u32]> {
        let ids = subject.map(|a| &self.by_atom[a as usize]);
        let count = ids.map_or(self.labels.len(), Vec::len);
        (0..count).map(move |i| self.labels[ids.map_or(i, |v| v[i] as usize)].as_ref())
    }

    /// A model can refute a candidate but never prove an inclusion.
    /// An absent upper row needs a first witness to seed its candidates.
    fn reduce(
        &self,
        subject: Option<u32>,
        open: &mut Vec<u32>,
        seeded: bool,
        mut seed: impl FnMut(&[u32], &mut Vec<u32>) -> Result<bool, Error>,
        s: &Scratch<'_>,
    ) -> Result<Option<bool>, Error> {
        let mut seen = false;
        for label in self.evidence(subject) {
            if !s.spend_with_poll_interval(1, 32)? {
                return Ok(None);
            }
            if !seeded && !seen {
                if !seed(label, open)? {
                    return Ok(None);
                }
            } else if !filter_candidates(open, 0, |d| label.binary_search(&d).is_ok(), s)? {
                return Ok(None);
            }
            seen = true;
            if open.is_empty() {
                break;
            }
        }
        #[cfg(test)]
        self.tally.harvest_hits.add(usize::from(seen));
        Ok(Some(seen))
    }

    fn take_labels(&mut self) -> Vec<Box<[u32]>> {
        let labels = std::mem::take(&mut self.labels);
        self.bytes -= vec_bytes(&labels)
            + labels
                .iter()
                .map(|l| size_of_val(l.as_ref()))
                .sum::<usize>();
        labels
    }

    fn insert_label(
        &mut self,
        h: u64,
        label: impl AsRef<[u32]> + Into<Box<[u32]>>,
        source: Option<&mut Held<'_>>,
        s: &Scratch<'_>,
    ) -> Result<(), Error> {
        let before = s.meter.mark();
        let result = (|| {
            if !s.hash_set_insert(&mut self.seen, h)? {
                return Ok(());
            }
            s.reserve(&mut self.labels, 1)?;
            let bytes = size_of_val(label.as_ref());
            if let Some(outputs) = source {
                outputs.transfer(bytes, &mut self.bytes);
            } else {
                s.grow(bytes)?;
            }
            let idx = self.labels.len() as u32;
            for (i, &a) in label.as_ref().iter().enumerate() {
                if i.is_multiple_of(32) {
                    poll(s.limits)?;
                }
                if let Some(slot) = self.by_atom.get_mut(a as usize) {
                    s.push(slot, idx)?;
                }
            }
            self.labels.push(label.into());
            #[cfg(test)]
            self.tally.harvested.add(1);
            Ok(())
        })();
        self.bytes += s.meter.mark() - before;
        result
    }

    fn label_hash(label: &[u32], s: &Scratch<'_>) -> Result<u64, Error> {
        poll(s.limits)?;
        let mut h = 0u64;
        for (i, &a) in label.iter().enumerate() {
            if i.is_multiple_of(32) {
                poll(s.limits)?;
            }
            h = h.wrapping_add(mix(a));
        }
        Ok(h)
    }

    fn seed_from(&mut self, seed_labels: &[Box<[u32]>], s: &Scratch<'_>) -> Result<(), Error> {
        for label in seed_labels {
            if self.labels.len() >= MAX_HARVESTED {
                break;
            }
            self.insert_label(Self::label_hash(label, s)?, label.as_ref(), None, s)?;
        }
        Ok(())
    }

    fn harvest(
        &mut self,
        search: &Search<'_, '_, '_>,
        blocked: &[bool],
        s: &Scratch<'_>,
    ) -> Result<(), ScanStop> {
        if search.st.count.used_blocking {
            return Ok(());
        }
        let real = search.kb.atoms.len() as u32;
        let mut buf: Vec<u32> = Vec::new();
        let mut scratch = Held::new(s.meter);
        for (idx, node) in search.st.nodes.iter().enumerate() {
            if self.labels.len() >= MAX_HARVESTED {
                break;
            }
            s.scan_step()?;
            if node.pruned || node.merged_into != u32::MAX || blocked[idx] {
                continue;
            }
            // A collision only forgoes an optional countermodel, exactly
            // as in insert_label. Never infer a label from its signature.
            let h = node.atoms_sig;
            if self.seen.contains(&h) {
                continue;
            }
            buf.clear();
            for &(c, _) in &node.label {
                s.scan_step()?;
                if let Con::Atom(a) = search.kb.cons[c as usize]
                    && a < real
                {
                    scratch.push_vec(&mut buf, a, s)?;
                }
            }
            if buf.is_empty() {
                continue;
            }
            dl_rules::sort_polled(&mut buf, &mut |_| s.scan_step())?;
            self.insert_label(h, buf.as_slice(), None, s)?;
        }
        Ok(())
    }

    fn free(&mut self, meter: &Meter<'_>) {
        self.labels.clear();
        self.by_atom.clear();
        self.seen.clear();
        meter.free(self.bytes);
        self.bytes = 0;
    }
}

/// Runs one tableau test. On `Some(true)`, `atoms` takes the real named classes of the
/// queried element (`rep(test_root)` when `ind_assert` is `None`, or `rep(nom_node[ind])`
/// when `ind_assert` is `Some((ind, _))`), and `harvest` optionally records live node
/// labels (and per-individual labels for `settle_full`).
#[allow(clippy::too_many_arguments)]
fn run_test(
    kb: &mut Kb,
    root: &[u32],
    with_root: bool,
    ind_assert: Option<(u32, u32)>,
    atoms: &mut Vec<u32>,
    harvest: Option<&mut ModelCache>,
    ind_models: Option<&mut [Vec<u32>]>,
    work: &mut usize,
    tests: &mut usize,
    s: &Scratch<'_>,
) -> Result<Option<bool>, Error> {
    run_test_ex(
        kb, root, with_root, ind_assert, false, atoms, harvest, ind_models, None, work, tests, s,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_test_ex<'m>(
    kb: &mut Kb,
    root: &[u32],
    with_root: bool,
    ind_assert: Option<(u32, u32)>,
    skip_abox: bool,
    atoms: &mut Vec<u32>,
    harvest: Option<&mut ModelCache>,
    ind_models: Option<&mut [Vec<u32>]>,
    pseudo_out: Option<&mut Option<PseudoModel<'m>>>,
    work: &mut usize,
    tests: &mut usize,
    s: &Scratch<'m>,
) -> Result<Option<bool>, Error> {
    let share = kb.harvests_models();
    let verdict = run_test_once(
        kb,
        root,
        with_root,
        ind_assert,
        skip_abox,
        atoms,
        harvest.filter(|_| share),
        ind_models.filter(|_| share),
        pseudo_out,
        work,
        tests,
        s,
    )?;
    #[cfg(test)]
    if verdict == Some(false) {
        controls::audit_refutation(kb, root, with_root, ind_assert, skip_abox, s)?;
    }
    Ok(verdict)
}

#[allow(clippy::too_many_arguments)]
fn run_test_once<'m>(
    kb: &mut Kb,
    root: &[u32],
    with_root: bool,
    ind_assert: Option<(u32, u32)>,
    skip_abox: bool,
    atoms: &mut Vec<u32>,
    mut harvest: Option<&mut ModelCache>,
    mut ind_models: Option<&mut [Vec<u32>]>,
    pseudo_out: Option<&mut Option<PseudoModel<'m>>>,
    work: &mut usize,
    tests: &mut usize,
    s: &Scratch<'m>,
) -> Result<Option<bool>, Error> {
    *tests += 1;
    let use_abox = !skip_abox && !kb.individuals.is_empty();
    const PER_TEST_WORK: usize = 1 << 23;
    // One-sided fast-witness path for class tests on nominal KBs: seed from a complete
    // clash-free ABox model (`dep = 0`) so SAT queries only expand the test root instead of
    // re-solving ABox disjunctions and existentials on every test. Any clash against a
    // nondeterministic ABox choice falls through cleanly to the exact `base_abox` search.
    if use_abox && with_root && ind_assert.is_none() {
        kb.ensure_complete_abox(work, s)?;
        if kb.inconsistent {
            atoms.clear();
            return Ok(Some(false));
        }
        if matches!(kb.complete_abox, CompleteAboxState::Ready(_)) {
            let ca = match std::mem::replace(&mut kb.complete_abox, CompleteAboxState::Unbuilt) {
                CompleteAboxState::Ready(c) => c,
                _ => unreachable!(),
            };
            let det = ca.deterministic;
            let witness_cap = if det {
                (*work).min(PER_TEST_WORK)
            } else {
                (*work).min(1 << 20)
            };
            let mut local_work = witness_cap;
            let before_work = local_work;
            let mut search = Search::new(kb, s, &mut local_work);
            if !ca.checked.is_empty() {
                search.checked = (&ca.st.nodes, &ca.checked);
            }
            let verdict = match search.init_from_state(&ca.st) {
                Ok(()) => search.run_with(root, true, None, false, true),
                Err(Stop::Over) => Ok(None),
                Err(Stop::Clash(_)) => Ok(Some(false)),
                Err(Stop::Fail(e)) => Err(e),
            };
            let mut resolved: Option<Result<Option<bool>, Error>> = None;
            match verdict {
                Ok(Some(true)) => {
                    atoms.clear();
                    let mut capture = || -> Result<(), ScanStop> {
                        if search.st.test_root != u32::MAX {
                            search.node_atoms(search.st.test_root, atoms)?;
                        }
                        if !search.st.count.used_blocking {
                            if let Some(cache) = harvest.as_deref_mut() {
                                match search.ensure_blocking() {
                                    Ok(()) => cache.harvest(&search, &search.blocked_cache, s)?,
                                    Err(Stop::Fail(e)) => return Err(e.into()),
                                    Err(Stop::Over | Stop::Clash(_)) => {}
                                }
                            }
                            if let Some(ind_open) = ind_models.as_deref_mut() {
                                let mut buf = Vec::new();
                                let mut scratch = Held::new(s.meter);
                                scratch.reserve_vec(&mut buf, search.kb.atoms.len(), s)?;
                                for (i, open) in ind_open.iter_mut().enumerate() {
                                    s.scan_step()?;
                                    if open.is_empty() {
                                        continue;
                                    }
                                    let x = search.st.nom_node[i];
                                    search.node_atoms(x, &mut buf)?;
                                    if !filter_candidates(
                                        open,
                                        0,
                                        |d| buf.binary_search(&d).is_ok(),
                                        s,
                                    )? {
                                        return Err(ScanStop::Over);
                                    }
                                }
                            }
                        }
                        Ok(())
                    };
                    let captured = ScanStop::finish(capture());
                    resolved = Some(match captured {
                        Ok(Some(())) => Ok(Some(true)),
                        Ok(None) => Ok(None),
                        Err(e) => Err(e),
                    });
                }
                Ok(Some(false)) if det => {
                    atoms.clear();
                    resolved = Some(Ok(Some(false)));
                }
                Err(e) => {
                    resolved = Some(Err(e));
                }
                Ok(Some(false)) | Ok(None) => {}
            }
            drop(search);
            kb.complete_abox = CompleteAboxState::Ready(ca);
            *work = (*work).saturating_sub(before_work - local_work);
            if let Some(res) = resolved {
                return res;
            }
        }
    }
    if use_abox {
        kb.ensure_base_abox(work, s)?;
        if kb.inconsistent {
            atoms.clear();
            return Ok(Some(false));
        }
    }
    let mut local_work = (*work).min(PER_TEST_WORK);
    let before_work = local_work;
    let base_taken = if use_abox && matches!(kb.base_abox, BaseAboxState::Ready(_)) {
        match std::mem::replace(&mut kb.base_abox, BaseAboxState::Unbuilt) {
            BaseAboxState::Ready(b) => Some(b),
            other => {
                kb.base_abox = other;
                None
            }
        }
    } else {
        None
    };
    let mut search = Search::new(kb, s, &mut local_work);
    let verdict = if let Some(ref base) = base_taken {
        match search.init_from_state(&base.st) {
            Ok(()) => search.run_with(root, with_root, ind_assert, skip_abox, true),
            Err(Stop::Over) => Ok(None),
            Err(Stop::Clash(_)) => Ok(Some(false)),
            Err(Stop::Fail(e)) => Err(e),
        }
    } else {
        search.run_with(root, with_root, ind_assert, skip_abox, false)
    };
    atoms.clear();
    let capture = || -> Result<(), ScanStop> {
        if !matches!(verdict, Ok(Some(true))) {
            return Ok(());
        }
        if let Some((ind, _)) = ind_assert {
            let x = search.st.nom_node[ind as usize];
            search.node_atoms(x, atoms)?;
        } else if search.st.test_root != u32::MAX {
            search.node_atoms(search.st.test_root, atoms)?;
        }
        if let Some(slot) = pseudo_out
            && !search.kb.has_nominals
            && !search.kb.counted.active
            && !search.st.count.used_blocking
            && (skip_abox || search.kb.individuals.is_empty())
            && search.st.test_root != u32::MAX
        {
            *slot = search.extract_pseudo_model(search.st.test_root)?;
        }
        if !search.st.count.used_blocking {
            if let Some(cache) = harvest {
                match search.ensure_blocking() {
                    Ok(()) => cache.harvest(&search, &search.blocked_cache, s)?,
                    Err(Stop::Fail(e)) => return Err(e.into()),
                    Err(Stop::Over | Stop::Clash(_)) => {}
                }
            }
            if let Some(ind_open) = ind_models {
                let mut buf = Vec::new();
                let mut scratch = Held::new(s.meter);
                scratch.reserve_vec(&mut buf, search.kb.atoms.len(), s)?;
                for (i, open) in ind_open.iter_mut().enumerate() {
                    s.scan_step()?;
                    if open.is_empty() {
                        continue;
                    }
                    let x = search.st.nom_node[i];
                    search.node_atoms(x, &mut buf)?;
                    if !filter_candidates(open, 0, |d| buf.binary_search(&d).is_ok(), s)? {
                        return Err(ScanStop::Over);
                    }
                }
            }
        }
        Ok(())
    };
    let captured = ScanStop::finish(capture());
    drop(search);
    if let Some(base) = base_taken {
        kb.base_abox = BaseAboxState::Ready(base);
    }
    *work = (*work).saturating_sub(before_work - local_work);
    if captured?.is_none() {
        return Ok(None);
    }
    verdict
}

/// One test of the concepts `root`. On a model, `atoms` takes the named classes of the
/// root's label. `None` past a bound of the call.
#[cfg(test)]
fn test(
    kb: &mut Kb,
    root: &[u32],
    atoms: &mut Vec<u32>,
    work: &mut usize,
    tests: &mut usize,
    s: &Scratch<'_>,
) -> Result<Option<bool>, Error> {
    run_test(kb, root, true, None, atoms, None, None, work, tests, s)
}

/// The inclusions between named classes that the module entails of each class of
/// `seed`, and of `owl:Thing` with `top`, beyond the rows of the lower bound, as axioms
/// with the number of tests made. When `candidates` is supplied (the folded upper-bound
/// extras indexed by lower-bound node), each satisfiable open class tests only those
/// candidate superclasses. `None` when the module is outside the fragment or has no
/// model, and past the call's bounds.
#[cfg(test)]
pub(super) fn settle(
    module: &[&K],
    seed: &[&Class],
    top: bool,
    low: &Taxonomy,
    rows: &Closure,
    candidates: Option<&[Option<Vec<u32>>]>,
    s: &Scratch<'_>,
) -> Result<Option<(Vec<K>, usize)>, Error> {
    settle_par(
        module,
        seed,
        top,
        low,
        rows,
        candidates,
        &mut { WORK },
        None,
        s,
    )
}

fn order_seeds<'a>(
    seed: &[&'a Class],
    low: &Taxonomy,
    rows: &Closure,
    held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<Vec<&'a Class>, Error> {
    let mut ordered = Vec::new();
    held.reserve_vec(&mut ordered, seed.len(), s)?;
    let mut scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    for &c in seed {
        scan.step()?;
        ordered.push(c);
    }
    let rank = |c: &Class| low.node_of(c).map_or(usize::MAX, |n| rows.above[n].len());
    dl_rules::sort_polled_by(&mut ordered, |a, b| rank(a) < rank(b), &mut |_| scan.step())?;
    Ok(ordered)
}

/// Probe at most one negative shared by many prospective tests. Sample
/// bounded candidate rows and require exact membership in at least half
/// of the sample. There is no cross-module or worker-local ID reuse.
fn prepare_shared_negative(
    kb: &mut Kb,
    seed: &[&Class],
    low: &Taxonomy,
    candidates: &[Option<Vec<u32>>],
    work: &mut usize,
    tests: &mut usize,
    s: &Scratch<'_>,
) -> Result<(), Error> {
    if kb.has_nominals
        || kb.counted.active
        || !kb.merges_pseudo_models()
        || s.limits.dl_work.is_some()
        || seed.len() < 32
        || *work < (1 << 20)
    {
        return Ok(());
    }
    let mut sample = [&[][..]; 32];
    for (slot, c) in sample.iter_mut().zip(seed) {
        poll(s.limits)?;
        if let Some(Some(row)) = low.node_of(c).and_then(|n| candidates.get(n)) {
            *slot = row;
        }
    }
    let mut best = None;
    for &row in &sample {
        poll(s.limits)?;
        for &n in row.iter().take(4) {
            let hits = sample
                .iter()
                .filter(|r| r.binary_search(&n).is_ok())
                .count();
            if hits >= 16
                && best.is_none_or(|(count, _)| hits > count)
                && let Some(c) = low.node(n as usize).classes.first()
                && let Some(&d) = kb.atom_of.get(c)
            {
                best = Some((hits, d));
            }
        }
    }
    let Some((_, d)) = best else { return Ok(()) };
    let mut held = Held::new(s.meter);
    let mut atoms = Vec::new();
    held.reserve_vec(&mut atoms, kb.atoms.len(), s)?;
    let not_d = kb.intern(Con::Not(d), s)?;
    let mut model = None;
    // Debit actual work, but never grant speculative search more than
    // a small share of what remains. A stop proves nothing.
    let mut allowance = *work / 64;
    let initial = allowance;
    let result = run_test_ex(
        kb,
        &[not_d],
        true,
        None,
        true,
        &mut atoms,
        None,
        None,
        Some(&mut model),
        &mut allowance,
        tests,
        s,
    );
    *work -= initial - allowance;
    let Some(sat) = result? else { return Ok(()) };
    if sat && model.as_ref().is_none_or(|pm| pm.child_sensitive) {
        return Ok(());
    }
    kb.mem.need(size_of::<(u32, Option<PseudoSummary>)>(), s)?;
    let summary = if sat {
        let PseudoModel { summary, mut _held } = model.unwrap();
        let bytes = _held.bytes;
        _held.transfer(bytes, &mut kb.mem.reserved);
        kb.mem.used += bytes;
        Some(summary)
    } else {
        None
    };
    kb.shared_neg = Some(Box::new((d, summary)));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn settle_par(
    module: &[&K],
    seed: &[&Class],
    top: bool,
    low: &Taxonomy,
    rows: &Closure,
    candidates: Option<&[Option<Vec<u32>>]>,
    work: &mut usize,
    par: Option<&ParallelAdmit<'_>>,
    s: &Scratch<'_>,
) -> Result<Option<(Vec<K>, usize)>, Error> {
    let mark = s.meter.mark();
    let Some(kb) = Kb::read(module, s)? else {
        debug_assert_eq!(s.meter.mark(), mark);
        return Ok(None);
    };
    settle_kb(kb, mark, seed, top, low, rows, candidates, work, par, s)
}

/// [`settle_par`] on a module that was read after the meter stood at `mark`.
#[allow(clippy::too_many_arguments)]
fn settle_kb(
    mut kb: Kb,
    mark: usize,
    seed: &[&Class],
    top: bool,
    low: &Taxonomy,
    rows: &Closure,
    candidates: Option<&[Option<Vec<u32>>]>,
    work: &mut usize,
    par: Option<&ParallelAdmit<'_>>,
    s: &Scratch<'_>,
) -> Result<Option<(Vec<K>, usize)>, Error> {
    if let Some(pool) = par
        && pool.threads > 1
        && seed.len() >= 16
    {
        // Settle (if needed) ABox consistency once before fanning out.
        let kb_charge;
        let mut probe_kb = kb;
        let mut init_tests = 0usize;
        let mut seed_labels: Vec<Box<[u32]>> = Vec::new();
        if !probe_kb.has_nominals && !probe_kb.individuals.is_empty() && candidates.is_none() {
            let mut atoms = Vec::new();
            let sat = run_test(
                &mut probe_kb,
                &[],
                false,
                None,
                &mut atoms,
                None,
                None,
                work,
                &mut init_tests,
                s,
            );
            let ok = match sat {
                Ok(Some(true)) => true,
                Ok(Some(false)) | Ok(None) => false,
                Err(e) => {
                    probe_kb.free(s);
                    return Err(e);
                }
            };
            if !ok {
                probe_kb.free(s);
                debug_assert_eq!(s.meter.mark(), mark);
                return Ok(None);
            }
        }
        if probe_kb.has_nominals && !probe_kb.counted.active && s.limits.dl_work.is_none() {
            if let Err(e) = probe_kb.ensure_complete_abox(work, s) {
                probe_kb.free(s);
                return Err(e);
            }
            if probe_kb.inconsistent {
                probe_kb.free(s);
                return Ok(None);
            }
        }
        if let Some(candidates) = candidates
            && let Err(e) = prepare_shared_negative(
                &mut probe_kb,
                seed,
                low,
                candidates,
                work,
                &mut init_tests,
                s,
            )
        {
            probe_kb.free(s);
            return Err(e);
        }
        let workers = match probe_kb.workers(s) {
            Ok(seed) => seed,
            Err(e) => {
                probe_kb.free(s);
                return Err(e);
            }
        };
        kb_charge = Held::from_bytes(s.meter, s.meter.mark() - mark);
        let mut held = Held::new(s.meter);
        // Sort seed classes top-down (ancestors before descendants) across up to 3 waves
        // so later waves inherit all proved subsumptions, unsatisfiable ancestors, and
        // harvested countermodels without repeating descendant tableau tests.
        let ordered_seed = order_seeds(seed, low, rows, &mut held, s)?;
        let mut waves: Vec<&[&Class]> = Vec::new();
        held.reserve_vec(&mut waves, 3, s)?;
        if ordered_seed.len() >= 128 {
            let s1 = (ordered_seed.len() / 8).max(16);
            let s2 = (s1 + ordered_seed.len() / 4).min(ordered_seed.len());
            waves.push(&ordered_seed[..s1]);
            if s2 > s1 {
                waves.push(&ordered_seed[s1..s2]);
            }
            if s2 < ordered_seed.len() {
                waves.push(&ordered_seed[s2..]);
            }
        } else if ordered_seed.len() >= 64 {
            let s1 = (ordered_seed.len() / 4).max(16);
            waves.push(&ordered_seed[..s1]);
            waves.push(&ordered_seed[s1..]);
        } else {
            waves.push(&ordered_seed[..]);
        }
        let mut out = OwnedAxioms {
            meter: s.meter,
            axioms: Vec::new(),
            heap: 0,
        };
        let mut total_tests = init_tests;
        let mut wave_unsat: FxHashSet<u32> = FxHashSet::default();
        let mut wave_sub: FxHashSet<(u32, u32)> = FxHashSet::default();
        let mut seen_label_hashes: FxHashSet<u64> = FxHashSet::default();
        const MAX_WAVE_LABELS: usize = 2048;
        for (wi, wave_seed) in waves.iter().enumerate() {
            let is_last = wi + 1 == waves.len();
            let harvest = !is_last && seed_labels.len() < MAX_WAVE_LABELS;
            let n = pool.threads.min((wave_seed.len() / 4).max(1));
            let next_item = AtomicUsize::new(0);
            let (results, mut outputs) = pool.dispatch(n, work, s, |_, ws, budget| {
                let mut kb = workers.worker(ws)?;
                let result = rows_of_shard(
                    &mut kb,
                    wave_seed,
                    wi == 0 && top,
                    Some(&next_item),
                    low,
                    rows,
                    candidates,
                    &seed_labels,
                    harvest,
                    &wave_unsat,
                    &wave_sub,
                    budget,
                    false,
                    ws,
                );
                kb.free(ws);
                result
            })?;
            for result in results {
                let Some((w_items, w_tests, w_labels)) = result? else {
                    return Ok(None);
                };
                total_tests += w_tests;
                for (i, ax) in w_items.into_iter().enumerate() {
                    if i.is_multiple_of(32) {
                        poll(s.limits)?;
                    }
                    if !is_last
                        && let K::SubClassOf(C::Class(sub), sup) = &ax
                        && let Some(sn) = low.node_of(sub)
                    {
                        let sn = sn as u32;
                        match sup {
                            C::Class(dc) if dc.as_str() == crate::vocab::OWL_NOTHING => {
                                held.insert_set(&mut wave_unsat, sn, s)?;
                            }
                            C::Class(dc) => {
                                if let Some(dn) = low.node_of(dc) {
                                    held.insert_set(&mut wave_sub, (sn, dn as u32), s)?;
                                }
                            }
                            _ => {}
                        }
                    }
                    out.push_worker(ax, &mut outputs, s)?;
                }
                if harvest {
                    for (i, lbl) in w_labels.into_iter().enumerate() {
                        if i.is_multiple_of(32) {
                            poll(s.limits)?;
                        }
                        if seed_labels.len() >= MAX_WAVE_LABELS {
                            break;
                        }
                        if held.insert_set(
                            &mut seen_label_hashes,
                            ModelCache::label_hash(&lbl, s)?,
                            s,
                        )? {
                            outputs.transfer(size_of_val(lbl.as_ref()), &mut held.bytes);
                            held.push_vec(&mut seed_labels, lbl, s)?;
                        }
                    }
                }
            }
        }
        drop((
            ordered_seed,
            seed_labels,
            wave_unsat,
            wave_sub,
            seen_label_hashes,
            held,
        ));
        // The snapshot owns a vector of views charged to the parent.
        drop(workers);
        drop(probe_kb);
        drop(kb_charge);
        let vec = out.into_vec();
        debug_assert_eq!(
            s.meter.mark(),
            mark.saturating_add(vec_bytes(&vec))
                .saturating_add(heap(&vec))
        );
        return Ok(Some((vec, total_tests)));
    }
    let mut held = Held::new(s.meter);
    let ordered_seed = match order_seeds(seed, low, rows, &mut held, s) {
        Ok(v) => v,
        Err(e) => {
            kb.free(s);
            return Err(e);
        }
    };
    let empty_unsat = FxHashSet::default();
    let empty_sub = FxHashSet::default();
    let found = rows_of_shard(
        &mut kb,
        &ordered_seed,
        top,
        None,
        low,
        rows,
        candidates,
        &[],
        false,
        &empty_unsat,
        &empty_sub,
        work,
        true,
        s,
    );
    drop((ordered_seed, held));
    kb.free(s);
    match &found {
        Ok(Some((out, _, _))) => {
            debug_assert_eq!(
                s.meter.mark(),
                mark.saturating_add(vec_bytes(out))
                    .saturating_add(heap(out))
            );
        }
        Ok(None) | Err(_) => {
            debug_assert_eq!(s.meter.mark(), mark);
        }
    }
    found.map(|opt| opt.map(|(v, t, _)| (v, t)))
}

/// Verdict of [`settle_full`] on a full logical ontology.
pub(super) enum FullAnswer {
    Inconsistent(usize),
    Consistent(Vec<K>, usize),
}

/// Decides consistency, all open class subsumptions, and all open named-individual types
/// of a full logical ontology directly via the SROIQ(D) tableau.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn settle_full(
    ontology: &[&K],
    low: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    low_types: &[u64],
    cap_extras: Option<&[Option<Vec<u32>>]>,
    cap_extra_types: Option<&[u64]>,
    s: &Scratch<'_>,
) -> Result<Option<FullAnswer>, Error> {
    settle_full_bounded(
        ontology,
        low,
        rows,
        individuals,
        low_types,
        cap_extras,
        cap_extra_types,
        WORK,
        s,
    )
}

/// Like [`settle_full`], but caps tableau work at `work_cap` and optionally shards Step 3
/// class checks across `par` worker threads.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn settle_full_bounded(
    ontology: &[&K],
    low: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    low_types: &[u64],
    cap_extras: Option<&[Option<Vec<u32>>]>,
    cap_extra_types: Option<&[u64]>,
    work_cap: usize,
    s: &Scratch<'_>,
) -> Result<Option<FullAnswer>, Error> {
    settle_full_par(
        ontology,
        low,
        rows,
        individuals,
        low_types,
        cap_extras,
        cap_extra_types,
        &mut { work_cap },
        None,
        s,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn settle_full_par(
    ontology: &[&K],
    low: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    low_types: &[u64],
    cap_extras: Option<&[Option<Vec<u32>>]>,
    cap_extra_types: Option<&[u64]>,
    work: &mut usize,
    par: Option<&ParallelAdmit<'_>>,
    s: &Scratch<'_>,
) -> Result<Option<FullAnswer>, Error> {
    let mark = s.meter.mark();
    let Some(mut kb) = Kb::read(ontology, s)? else {
        debug_assert_eq!(s.meter.mark(), mark);
        return Ok(None);
    };
    let found = full_of(
        &mut kb,
        ontology,
        low,
        rows,
        individuals,
        low_types,
        cap_extras,
        cap_extra_types,
        work,
        par,
        s,
    );
    kb.free(s);
    match &found {
        Ok(Some(FullAnswer::Consistent(out, _))) => {
            debug_assert_eq!(
                s.meter.mark(),
                mark.saturating_add(vec_bytes(out))
                    .saturating_add(heap(out))
            );
        }
        Ok(Some(FullAnswer::Inconsistent(_))) | Ok(None) | Err(_) => {
            debug_assert_eq!(s.meter.mark(), mark);
        }
    }
    found
}

struct MeterFree<'a> {
    meter: &'a Meter<'a>,
    bytes: usize,
}
impl Drop for MeterFree<'_> {
    fn drop(&mut self) {
        self.meter.free(self.bytes);
    }
}

struct CacheGuard<'a> {
    meter: &'a Meter<'a>,
    cache: ModelCache,
}
impl Drop for CacheGuard<'_> {
    fn drop(&mut self) {
        self.cache.free(self.meter);
    }
}

struct OwnedAxioms<'a> {
    meter: &'a Meter<'a>,
    axioms: Vec<K>,
    heap: usize,
}
impl OwnedAxioms<'_> {
    fn push(&mut self, k: K, s: &Scratch<'_>) -> Result<(), Error> {
        let h = dl_reduce::axiom_retained_heap_bytes(&k);
        s.grow(h)?;
        self.heap = self.heap.saturating_add(h);
        s.push(&mut self.axioms, k)
    }

    fn push_worker(&mut self, k: K, outputs: &mut Held<'_>, s: &Scratch<'_>) -> Result<(), Error> {
        let h = dl_reduce::axiom_retained_heap_bytes(&k);
        s.push(&mut self.axioms, k)?;
        outputs.transfer(h, &mut self.heap);
        Ok(())
    }

    fn into_vec(mut self) -> Vec<K> {
        self.heap = 0;
        std::mem::take(&mut self.axioms)
    }
}
impl Drop for OwnedAxioms<'_> {
    fn drop(&mut self) {
        self.meter
            .free(self.heap.saturating_add(vec_bytes(&self.axioms)));
    }
}

// Stable, interruptible intersection of the unprocessed suffix with a model.
// Keep the prefix in place so consuming one candidate never shifts a whole row.
fn filter_candidates(
    open: &mut Vec<u32>,
    start: usize,
    mut keep: impl FnMut(u32) -> bool,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    Ok(ScanStop::finish(retain_scanned(open, start, |&d| Ok(keep(d)), s))?.is_some())
}

// Stop immediately on refusal, even for a wide row. Callers discard a
// partially compacted vector if the scan does not finish.
fn retain_scanned<T: Copy>(
    entries: &mut Vec<T>,
    start: usize,
    mut keep: impl FnMut(&T) -> Result<bool, ScanStop>,
    s: &Scratch<'_>,
) -> Result<(), ScanStop> {
    let mut write = start;
    for read in start..entries.len() {
        s.scan_step()?;
        if keep(&entries[read])? {
            entries[write] = entries[read];
            write += 1;
        }
    }
    entries.truncate(write);
    Ok(())
}

type ShardWaveResult = Result<Option<(Vec<K>, usize, Vec<Box<[u32]>>)>, Error>;

#[cfg(test)]
fn rows_of(
    kb: &mut Kb,
    seed: &[&Class],
    top: bool,
    low: &Taxonomy,
    rows: &Closure,
    candidates: Option<&[Option<Vec<u32>>]>,
    s: &Scratch<'_>,
) -> Result<Option<(Vec<K>, usize)>, Error> {
    let empty_unsat = FxHashSet::default();
    let empty_sub = FxHashSet::default();
    rows_of_shard(
        kb,
        seed,
        top,
        None,
        low,
        rows,
        candidates,
        &[],
        false,
        &empty_unsat,
        &empty_sub,
        &mut { WORK },
        true,
        s,
    )
    .map(|opt| opt.map(|(v, t, _)| (v, t)))
}

#[allow(clippy::too_many_arguments)]
fn rows_of_shard(
    kb: &mut Kb,
    seed: &[&Class],
    top: bool,
    next_item: Option<&std::sync::atomic::AtomicUsize>,
    low: &Taxonomy,
    rows: &Closure,
    candidates: Option<&[Option<Vec<u32>>]>,
    seed_labels: &[Box<[u32]>],
    harvest: bool,
    prior_unsat: &FxHashSet<u32>,
    prior_sub: &FxHashSet<(u32, u32)>,
    work: &mut usize,
    check_abox_consistency: bool,
    s: &Scratch<'_>,
) -> ShardWaveResult {
    poll(s.limits)?;
    let mut out = OwnedAxioms {
        meter: s.meter,
        axioms: Vec::new(),
        heap: 0,
    };
    let mut tests = 0usize;
    let node_bytes = kb.atoms.len().saturating_mul(size_of::<u32>());
    s.grow(node_bytes)?;
    let _node_guard = MeterFree {
        meter: s.meter,
        bytes: node_bytes,
    };
    let mut node_of: Vec<u32> = Vec::with_capacity(kb.atoms.len());
    for class in &kb.atoms {
        if !s.spend_with_poll_interval(1, 32)? {
            return Ok(None);
        }
        node_of.push(low.node_of(class).map_or(u32::MAX, |n| n as u32));
    }
    let mut cache_guard = CacheGuard {
        meter: s.meter,
        cache: ModelCache::for_kb(kb, s)?,
    };
    if !seed_labels.is_empty() {
        cache_guard.cache.seed_from(seed_labels, s)?;
    }
    let mut pseudo = PseudoCache::for_kb(kb, s.meter);
    let mut held = Held::new(s.meter);
    let mut atoms: Vec<u32> = Vec::new();
    held.reserve_vec(&mut atoms, kb.atoms.len(), s)?;
    let mut open: Vec<u32> = Vec::new();
    held.reserve_vec(&mut open, kb.atoms.len(), s)?;
    let mut proved: Vec<u32> = Vec::new();
    held.reserve_vec(&mut proved, kb.atoms.len(), s)?;
    if check_abox_consistency
        && !kb.has_nominals
        && !kb.individuals.is_empty()
        && candidates.is_none()
    {
        let Some(sat) = run_test(
            kb,
            &[],
            false,
            None,
            &mut atoms,
            Some(&mut cache_guard.cache),
            None,
            work,
            &mut tests,
            s,
        )?
        else {
            return Ok(None);
        };
        if !sat {
            return Ok(None);
        }
    }
    let skip_abox = !kb.has_nominals;
    let use_pseudo = !kb.has_nominals && !kb.counted.active && kb.merges_pseudo_models();
    let mut local_unsat: FxHashSet<u32> = FxHashSet::default();
    let mut local_sub: FxHashSet<(u32, u32)> = FxHashSet::default();
    let total_items = usize::from(top) + seed.len();
    let mut serial_idx = 0usize;
    loop {
        let seq_idx = match next_item {
            Some(counter) => counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            None => {
                let i = serial_idx;
                serial_idx += 1;
                i
            }
        };
        if seq_idx >= total_items {
            break;
        }
        let subject = if top && seq_idx == 0 {
            None
        } else {
            Some(seed[seq_idx - usize::from(top)])
        };
        if !s.spend_with_poll_interval(1, 32)? {
            return Ok(None);
        }
        let (me, mine, below) = match subject {
            None => (None, rows.top, thing()),
            Some(class) => {
                let Some(&a) = kb.atom_of.get(class) else {
                    continue;
                };
                let mine = node_of[a as usize];
                if mine == u32::MAX || mine == rows.bottom {
                    continue;
                }
                (Some(a), mine, C::Class(class.clone()))
            }
        };
        // If an ancestor of `mine` was already proved unsatisfiable in an earlier wave or
        // earlier in this shard, `mine ⊑ ⊥` is already entailed — emit directly without testing.
        if me.is_some() && (!prior_unsat.is_empty() || !local_unsat.is_empty()) {
            let Some(inherited) = ScanStop::finish(s.scan_any(
                std::iter::once(&mine).chain(rows.above[mine as usize].iter()),
                |x| Ok(prior_unsat.contains(x) || local_unsat.contains(x)),
            ))?
            else {
                return Ok(None);
            };
            if inherited {
                out.push(K::SubClassOf(below, nothing()), s)?;
                continue;
            }
        }
        let inherited_sup = |dn: u32, local_sub: &FxHashSet<(u32, u32)>| {
            if dn == u32::MAX || (prior_sub.is_empty() && local_sub.is_empty()) {
                return Ok(Some(false));
            }
            ScanStop::finish(s.scan_any(
                std::iter::once(&mine).chain(rows.above[mine as usize].iter()),
                |&anc| Ok(prior_sub.contains(&(anc, dn)) || local_sub.contains(&(anc, dn))),
            ))
        };
        let known = |d: u32| {
            let n = node_of[d as usize];
            n != u32::MAX && rows.has(mine, n)
        };
        let extra_slice: Option<&[u32]> = candidates
            .and_then(|c| c.get(mine as usize))
            .and_then(|o| o.as_deref());
        let mut root = [0u32; 2];
        let base_len = usize::from(me.is_some());
        if let Some(a) = me {
            root[0] = kb.intern(Con::Atom(a), s)?;
        }
        open.clear();
        if let Some(extras) = extra_slice {
            // An upper bound left this class satisfiable, and every possible superclass
            // outside `low_rows` lies in `extras`. Emit any subsumption already inherited
            // from an ancestor before running plain satisfiability tests.
            // A sparse upper row names lower taxonomy nodes. Visit every
            // equivalent class in each, intersecting with this module's atom
            // dictionary. Reuse the empty proof buffer and restore atom order
            // before emitting inherited proofs or testing the remainder.
            proved.clear();
            let sparse = extras.len() <= node_of.len() / 8;
            if sparse {
                for (i, &dn) in extras.iter().enumerate() {
                    if !s.spend_with_poll_interval(1, 32)? {
                        return Ok(None);
                    }
                    if i > 0 && extras[i - 1] == dn {
                        continue;
                    }
                    let Some(node) = low.nodes().get(dn as usize) else {
                        continue;
                    };
                    if rows.has(mine, dn) {
                        continue;
                    }
                    for class in &node.classes {
                        if !s.spend_with_poll_interval(1, 32)? {
                            return Ok(None);
                        }
                        if let Some(&d) = kb.atom_of.get(class)
                            && node_of[d as usize] == dn
                        {
                            held.push_vec(&mut proved, d, s)?;
                        }
                    }
                }
                let mut scan = TerminologyScan {
                    limits: s.limits,
                    steps: 0,
                };
                dl_rules::sort_polled_by(&mut proved, |a, b| a < b, &mut |_| scan.step())?;
            }
            let dense_end = if sparse { 0 } else { node_of.len() as u32 };
            for d in proved.iter().copied().chain(0..dense_end) {
                if !s.spend_with_poll_interval(1, 32)? {
                    return Ok(None);
                }
                let dn = node_of[d as usize];
                if Some(d) != me
                    && dn != u32::MAX
                    && (sparse || (!known(d) && extras.binary_search(&dn).is_ok()))
                {
                    let Some(inherited) = inherited_sup(dn, &local_sub)? else {
                        return Ok(None);
                    };
                    if inherited {
                        held.insert_set(&mut local_sub, (mine, dn), s)?;
                        out.push(
                            K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                            s,
                        )?;
                    } else {
                        held.push_vec(&mut open, d, s)?;
                    }
                }
            }
            // Refute against already-harvested models (indexed by atom when `me` is named).
            if cache_guard
                .cache
                .reduce(me, &mut open, true, |_, _| unreachable!(), s)?
                .is_none()
            {
                return Ok(None);
            }
            if open.is_empty() {
                continue;
            }
            // When 2+ candidates remain, one plain model of `C` often refutes most of them
            // and seeds `PseudoCache` for O(label) pseudo-model merging.
            if open.len() >= 2 {
                let mut pm_slot = None;
                let Some(sat) = run_test_ex(
                    kb,
                    &root[..base_len],
                    true,
                    None,
                    skip_abox,
                    &mut atoms,
                    Some(&mut cache_guard.cache),
                    None,
                    (use_pseudo && me.is_some()).then_some(&mut pm_slot),
                    work,
                    &mut tests,
                    s,
                )?
                else {
                    return Ok(None);
                };
                if !sat {
                    if me.is_none() {
                        return Ok(None);
                    }
                    held.insert_set(&mut local_unsat, mine, s)?;
                    out.push(K::SubClassOf(below.clone(), nothing()), s)?;
                    continue;
                }
                if let (Some(a), Some(pm)) = (me, pm_slot) {
                    pseudo.insert_pos(a, pm, s)?;
                }
                if !filter_candidates(&mut open, 0, |d| atoms.binary_search(&d).is_ok(), s)? {
                    return Ok(None);
                }
            }
        } else {
            let mut seed_from = |source: &[u32], open: &mut Vec<u32>| -> Result<bool, Error> {
                for &d in source {
                    if !s.spend_with_poll_interval(1, 32)? {
                        return Ok(false);
                    }
                    if Some(d) != me && !known(d) {
                        held.push_vec(open, d, s)?;
                    }
                }
                Ok(true)
            };

            let Some(seen_sat) =
                cache_guard
                    .cache
                    .reduce(me, &mut open, false, &mut seed_from, s)?
            else {
                return Ok(None);
            };
            if !seen_sat {
                let mut pm_slot = None;
                let Some(sat) = run_test_ex(
                    kb,
                    &root[..base_len],
                    true,
                    None,
                    skip_abox,
                    &mut atoms,
                    Some(&mut cache_guard.cache),
                    None,
                    (use_pseudo && me.is_some()).then_some(&mut pm_slot),
                    work,
                    &mut tests,
                    s,
                )?
                else {
                    return Ok(None);
                };
                if !sat {
                    if me.is_none() {
                        return Ok(None);
                    }
                    held.insert_set(&mut local_unsat, mine, s)?;
                    out.push(K::SubClassOf(below.clone(), nothing()), s)?;
                    continue;
                }
                if let (Some(a), Some(pm)) = (me, pm_slot) {
                    pseudo.insert_pos(a, pm, s)?;
                }
                if !seed_from(&atoms, &mut open)? {
                    return Ok(None);
                }
            }
        }
        // A strict descendant has more ancestors than its parent.
        // Use only the certified lower taxonomy for this ordering and
        // for pruning. An upper-only edge would not justify a refutation.
        if open.len() > 1 {
            let key = |d: &u32| {
                (
                    rows.above
                        .get(node_of[*d as usize] as usize)
                        .map_or(usize::MAX, <[u32]>::len),
                    *d,
                )
            };
            let mut scan = TerminologyScan {
                limits: s.limits,
                steps: 0,
            };
            dl_rules::sort_polled_by(&mut open, |a, b| key(a) < key(b), &mut |_| scan.step())?;
        }
        proved.clear();
        let mut next = 0;
        'candidate: while let Some(&d) = open.get(next) {
            if !s.spend_with_poll_interval(1, 32)? {
                return Ok(None);
            }
            next += 1;
            for &p in &proved {
                if !s.spend_with_poll_interval(1, 32)? {
                    return Ok(None);
                }
                let (n, m) = (node_of[p as usize], node_of[d as usize]);
                if n != u32::MAX && m != u32::MAX && n != rows.bottom && rows.has(n, m) {
                    continue 'candidate;
                }
            }
            let dn = node_of[d as usize];
            let Some(inherited) = inherited_sup(dn, &local_sub)? else {
                return Ok(None);
            };
            if inherited {
                out.push(
                    K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                    s,
                )?;
                held.push_vec(&mut proved, d, s)?;
                continue 'candidate;
            }
            let not_d = kb.intern(Con::Not(d), s)?;
            if use_pseudo
                && let Some(a) = me
                && let Some(pm_pos) = pseudo.pos.get(&a)
                && !pm_pos.child_sensitive
            {
                if kb.shared_neg.as_deref().is_none_or(|(key, _)| *key != d)
                    && !pseudo.neg.contains_key(&d)
                {
                    let mut neg_pm = None;
                    let Some(neg_sat) = run_test_ex(
                        kb,
                        &[not_d],
                        true,
                        None,
                        true,
                        &mut atoms,
                        Some(&mut cache_guard.cache),
                        None,
                        Some(&mut neg_pm),
                        work,
                        &mut tests,
                        s,
                    )?
                    else {
                        return Ok(None);
                    };
                    pseudo.insert_neg(d, neg_sat, neg_pm, s)?;
                    if !neg_sat {
                        out.push(
                            K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                            s,
                        )?;
                        held.push_vec(&mut proved, d, s)?;
                        continue 'candidate;
                    }
                }
                let negative = kb
                    .shared_neg
                    .as_deref()
                    .filter(|(key, _)| *key == d)
                    .map(|(_, entry)| entry.as_ref())
                    .or_else(|| pseudo.neg.get(&d).map(|entry| entry.as_deref()));
                match negative {
                    Some(None) => {
                        out.push(
                            K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                            s,
                        )?;
                        held.push_vec(&mut proved, d, s)?;
                        continue 'candidate;
                    }
                    Some(Some(pm_neg)) => {
                        let Some(mergeable) =
                            ScanStop::finish(pseudo_mergeable(&pseudo.pos[&a], pm_neg, kb, s))?
                        else {
                            return Ok(None);
                        };
                        if mergeable {
                            // One model of A and not D also refutes A <= E
                            // for each E <= D. Unknown nodes stay open.
                            if dn != u32::MAX
                                && !low.node(dn as usize).children.is_empty()
                                && !filter_candidates(
                                    &mut open,
                                    next,
                                    |c| {
                                        let cn = node_of[c as usize];
                                        cn == u32::MAX || !rows.has(cn, dn)
                                    },
                                    s,
                                )?
                            {
                                return Ok(None);
                            }
                            continue 'candidate;
                        }
                    }
                    None => {}
                }
            }
            root[base_len] = not_d;
            let Some(sat) = run_test_ex(
                kb,
                &root[..=base_len],
                true,
                None,
                skip_abox,
                &mut atoms,
                Some(&mut cache_guard.cache),
                None,
                None,
                work,
                &mut tests,
                s,
            )?
            else {
                return Ok(None);
            };
            if sat {
                if !filter_candidates(
                    &mut open,
                    next,
                    |c| {
                        let cn = node_of[c as usize];
                        c != d
                            && atoms.binary_search(&c).is_ok()
                            && (dn == u32::MAX || cn == u32::MAX || !rows.has(cn, dn))
                    },
                    s,
                )? {
                    return Ok(None);
                }
            } else {
                if dn != u32::MAX {
                    held.insert_set(&mut local_sub, (mine, dn), s)?;
                }
                out.push(
                    K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                    s,
                )?;
                held.push_vec(&mut proved, d, s)?;
            }
        }
    }
    let harvested = if harvest {
        cache_guard.cache.take_labels()
    } else {
        Vec::new()
    };
    Ok(Some((out.into_vec(), tests, harvested)))
}

fn follows_from_proved(
    proved: &[u32],
    d: u32,
    node_of: &[u32],
    rows: &Closure,
    s: &Scratch<'_>,
) -> Result<Option<bool>, Error> {
    #[cfg(test)]
    if proved.len() >= 40 {
        tests::SCAN_PHASE.set(Some(("implication", s.work.get())));
    }
    let result = ScanStop::finish(s.scan_any(proved, |&p| {
        let (n, m) = (node_of[p as usize], node_of[d as usize]);
        Ok(n != u32::MAX && m != u32::MAX && n != rows.bottom && rows.has(n, m))
    }))?;
    #[cfg(test)]
    if result.is_some() {
        tests::SCAN_PHASE.set(None);
    }
    Ok(result)
}

fn clone_candidates<'m>(
    rows: &[Vec<u32>],
    s: &Scratch<'m>,
) -> Result<(Vec<Vec<u32>>, Held<'m>), Error> {
    let mut held = Held::new(s.meter);
    let mut copy = Vec::new();
    held.reserve_vec(&mut copy, rows.len(), s)?;
    for (i, row) in rows.iter().enumerate() {
        if i.is_multiple_of(32) {
            poll(s.limits)?;
        }
        let mut v = Vec::new();
        held.reserve_vec(&mut v, row.len(), s)?;
        for chunk in row.chunks(32) {
            poll(s.limits)?;
            v.extend_from_slice(chunk);
        }
        copy.push(v);
    }
    Ok((copy, held))
}

/// A model of a specific class can also witness its ancestors. In a
/// small nominal problem start with the roots that have most ancestors.
/// Parallel workers must consume the same permutation, including ties.
fn order_full_roots(
    ids: &mut [u32],
    node_of: &[u32],
    rows: &Closure,
    limits: &Limits,
) -> Result<(), Error> {
    let mut scan = TerminologyScan { limits, steps: 0 };
    for (i, id) in ids.iter_mut().enumerate() {
        scan.step()?;
        *id = i as u32;
    }
    let key = |i: &u32| {
        let depth = rows
            .above
            .get(node_of[*i as usize] as usize)
            .map_or(0, |v| v.len());
        (std::cmp::Reverse(depth), *i)
    };
    dl_rules::sort_polled_by(ids, |a, b| key(a) < key(b), &mut |_| scan.step())
}

#[allow(clippy::too_many_arguments)]
fn full_of(
    kb: &mut Kb,
    _ontology: &[&K],
    low: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    low_types: &[u64],
    cap_extras: Option<&[Option<Vec<u32>>]>,
    cap_extra_types: Option<&[u64]>,
    work: &mut usize,
    par: Option<&ParallelAdmit<'_>>,
    s: &Scratch<'_>,
) -> Result<Option<FullAnswer>, Error> {
    let mut out = OwnedAxioms {
        meter: s.meter,
        axioms: Vec::new(),
        heap: 0,
    };
    let mut tests = 0usize;
    let node_bytes = kb.atoms.len().saturating_mul(size_of::<u32>());
    s.grow(node_bytes)?;
    let _node_guard = MeterFree {
        meter: s.meter,
        bytes: node_bytes,
    };
    let mut node_of: Vec<u32> = Vec::with_capacity(kb.atoms.len());
    for class in &kb.atoms {
        if !s.spend_with_poll_interval(1, 32)? {
            return Ok(None);
        }
        node_of.push(low.node_of(class).map_or(u32::MAX, |n| n as u32));
    }
    let mut cache_guard = CacheGuard {
        meter: s.meter,
        cache: ModelCache::for_kb(kb, s)?,
    };
    let mut pseudo = PseudoCache::for_kb(kb, s.meter);
    // Step 1: consistency check + initial model harvesting (for both classes and individuals)
    let mut buffers = Held::new(s.meter);
    let mut atoms: Vec<u32> = Vec::new();
    buffers.reserve_vec(&mut atoms, kb.atoms.len(), s)?;
    let ind_open_bytes = kb.individuals.len().saturating_mul(size_of::<Vec<u32>>());
    s.grow(ind_open_bytes)?;
    let mut ind_open_guard = MeterFree {
        meter: s.meter,
        bytes: ind_open_bytes,
    };
    let mut ind_open: Vec<Vec<u32>> = vec![Vec::new(); kb.individuals.len()];
    // Seed `ind_open` with every real atom before the initial consistency model filters them
    let mut named_map: Vec<(usize, u32)> = Vec::new();
    let mut named_map_guard = MeterFree {
        meter: s.meter,
        bytes: 0,
    };
    for (name, ind_id) in &kb.named_inds {
        if !s.spend(1)? {
            return Ok(None);
        }
        if let Ok(low_idx) = individuals.binary_search_by(|n| n.as_str().cmp(name.as_str())) {
            let before_nm = vec_bytes(&named_map);
            s.push(&mut named_map, (low_idx, *ind_id))?;
            named_map_guard.bytes = named_map_guard
                .bytes
                .saturating_add(vec_bytes(&named_map).saturating_sub(before_nm));
            let low_i = low_idx as u64;
            let from = low_types.partition_point(|&p| p >> 32 < low_i);
            let to = low_types.partition_point(|&p| p >> 32 <= low_i);
            let known_slice = &low_types[from..to];
            let extra_slice = cap_extra_types.map(|et| {
                let ef = et.partition_point(|&p| p >> 32 < low_i);
                let eto = et.partition_point(|&p| p >> 32 <= low_i);
                &et[ef..eto]
            });
            let list = &mut ind_open[*ind_id as usize];
            for (a, &n) in node_of.iter().enumerate() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if n == u32::MAX || n == rows.top || n == rows.bottom {
                    continue;
                }
                let pair = (low_i << 32) | n as u64;
                if known_slice.binary_search(&pair).is_ok() {
                    continue;
                }
                if let Some(es) = extra_slice
                    && es.binary_search(&pair).is_err()
                {
                    continue;
                }
                let before_list = vec_bytes(list);
                s.push(list, a as u32)?;
                ind_open_guard.bytes = ind_open_guard
                    .bytes
                    .saturating_add(vec_bytes(list).saturating_sub(before_list));
            }
        }
    }
    let Some(sat) = run_test(
        kb,
        &[],
        true,
        None,
        &mut atoms,
        Some(&mut cache_guard.cache),
        Some(&mut ind_open),
        work,
        &mut tests,
        s,
    )?
    else {
        return Ok(None);
    };
    if !sat {
        return Ok(Some(FullAnswer::Inconsistent(tests)));
    }
    // Step 2: settle named individual types. When multiple threads are available and enough
    // open `(ind, d)` pairs remain after the Step 1 model harvest, fan out Step 2 across
    // worker threads; otherwise run sequentially with live cross-individual model filtering.
    let open_ind_pairs: usize = named_map
        .iter()
        .map(|&(_, ind_id)| ind_open[ind_id as usize].len())
        .sum();
    if let Some(pool) = par
        && pool.threads > 1
        && named_map.len() >= 16
        && open_ind_pairs >= 16
    {
        let n_threads = pool.threads.min(named_map.len() / 4).max(2);
        let ind_open_ref: &[Vec<u32>] = &ind_open;
        let named_map_ref: &[(usize, u32)] = &named_map;
        let node_of_ref: &[u32] = &node_of;
        let workers = kb.workers(s)?;
        let next_ind = std::sync::atomic::AtomicUsize::new(0);
        let (step2_res, mut outputs) = pool.dispatch(n_threads, work, s, |_, ws, w_work| {
            let mut wkb = workers.worker(ws)?;
            let mut w_out = OwnedAxioms {
                meter: ws.meter,
                axioms: Vec::new(),
                heap: 0,
            };
            let mut w_tests = 0usize;
            let mut w_atoms: Vec<u32> = Vec::new();
            let mut w_cg = CacheGuard {
                meter: ws.meter,
                cache: ModelCache::for_kb(&wkb, ws)?,
            };
            let (mut w_ind_open, mut held) = clone_candidates(ind_open_ref, ws)?;
            held.reserve_vec(&mut w_atoms, wkb.atoms.len(), ws)?;
            let mut w_proved: Vec<u32> = Vec::new();
            loop {
                if !ws.spend_with_poll_interval(1, 32)? {
                    return Ok(None);
                }
                let seq = next_ind.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if seq >= named_map_ref.len() {
                    break;
                }
                let (low_idx, ind_id) = named_map_ref[seq];
                w_proved.clear();
                let ind = Individual::Named(individuals[low_idx].clone());
                while let Some(&d) = w_ind_open[ind_id as usize].first() {
                    if !ws.spend_with_poll_interval(1, 32)? {
                        return Ok(None);
                    }
                    let Some(follows) = follows_from_proved(&w_proved, d, node_of_ref, rows, ws)?
                    else {
                        return Ok(None);
                    };
                    if follows {
                        w_ind_open[ind_id as usize].remove(0);
                        continue;
                    }
                    let not_d = wkb.intern(Con::Not(d), ws)?;
                    let Some(sat) = run_test(
                        &mut wkb,
                        &[],
                        false,
                        Some((ind_id, not_d)),
                        &mut w_atoms,
                        Some(&mut w_cg.cache),
                        Some(&mut w_ind_open),
                        w_work,
                        &mut w_tests,
                        ws,
                    )?
                    else {
                        drop(w_cg);
                        wkb.free(ws);
                        return Ok(None);
                    };
                    if sat {
                        if !filter_candidates(&mut w_ind_open[ind_id as usize], 0, |c| c != d, ws)?
                        {
                            return Ok(None);
                        }
                    } else {
                        w_out.push(
                            K::ClassAssertion(C::Class(wkb.atoms[d as usize].clone()), ind.clone()),
                            ws,
                        )?;
                        held.push_vec(&mut w_proved, d, ws)?;
                        w_ind_open[ind_id as usize].remove(0);
                    }
                }
            }
            let labels = w_cg.cache.take_labels();
            drop(w_cg);
            wkb.free(ws);
            Ok(Some((w_out.into_vec(), labels, w_tests)))
        })?;
        for res in step2_res {
            let Some((items, labels, t)) = res? else {
                return Ok(None);
            };
            tests += t;
            for ax in items {
                if !s.spend_with_poll_interval(1, 32)? {
                    return Ok(None);
                }
                out.push_worker(ax, &mut outputs, s)?;
            }
            for label in labels {
                if cache_guard.cache.labels.len() >= MAX_HARVESTED {
                    break;
                }
                let hash = ModelCache::label_hash(&label, s)?;
                cache_guard
                    .cache
                    .insert_label(hash, label, Some(&mut outputs), s)?;
            }
        }
    } else {
        let mut proved: Vec<u32> = Vec::new();
        buffers.reserve_vec(&mut proved, kb.atoms.len(), s)?;
        for (low_idx, ind_id) in named_map {
            proved.clear();
            let ind = Individual::Named(individuals[low_idx].clone());
            while let Some(&d) = ind_open[ind_id as usize].first() {
                let Some(follows) = follows_from_proved(&proved, d, &node_of, rows, s)? else {
                    return Ok(None);
                };
                if follows {
                    ind_open[ind_id as usize].remove(0);
                    continue;
                }
                let not_d = kb.intern(Con::Not(d), s)?;
                let Some(sat) = run_test(
                    kb,
                    &[],
                    false,
                    Some((ind_id, not_d)),
                    &mut atoms,
                    Some(&mut cache_guard.cache),
                    Some(&mut ind_open),
                    work,
                    &mut tests,
                    s,
                )?
                else {
                    return Ok(None);
                };
                if sat {
                    if !filter_candidates(&mut ind_open[ind_id as usize], 0, |c| c != d, s)? {
                        return Ok(None);
                    }
                } else {
                    out.push(
                        K::ClassAssertion(C::Class(kb.atoms[d as usize].clone()), ind.clone()),
                        s,
                    )?;
                    proved.push(d);
                    ind_open[ind_id as usize].remove(0);
                }
            }
        }
    }
    drop(ind_open);
    drop(ind_open_guard);
    // Step 3: settle `owl:Thing` and all classes in `kb.atoms` (filtering by `cap_extras` when known).
    // When multiple threads are available and enough classes exist, fan out Step 3 across worker
    // threads pre-warmed with the Step 1+2 harvested models.
    let total_real = kb.atoms.len();
    let mut ids = [0u32; 256];
    let order = if kb.has_nominals
        && (32..=ids.len()).contains(&total_real)
        && s.limits.charge.is_none()
        && s.limits.dl_work.is_none()
        && s.limits.dl_attempt_work.is_none()
        && s.limits.deadline.is_none()
        && s.limits.cancelled.is_none()
    {
        order_full_roots(&mut ids[..total_real], &node_of, rows, s.limits)?;
        &ids[..total_real]
    } else {
        &[][..]
    };
    if let Some(pool) = par
        && pool.threads > 1
        && total_real >= 32
    {
        let n_threads = pool.threads.min(total_real / 8).max(2);
        let seed_labels: &[Box<[u32]>] = &cache_guard.cache.labels;
        if kb.cons.base.is_none()
            && kb.has_nominals
            && !kb.counted.active
            && s.limits.dl_work.is_none()
        {
            kb.ensure_complete_abox(work, s)?;
            if kb.inconsistent {
                return Ok(None);
            }
        }
        let workers = kb.workers(s)?;
        let next_cls = std::sync::atomic::AtomicUsize::new(0);
        let (results, mut outputs) = pool.dispatch(n_threads, work, s, |_, ws, budget| {
            let mut wkb = workers.worker(ws)?;
            let result = full_of_classes(
                &mut wkb,
                low,
                rows,
                cap_extras,
                seed_labels,
                order,
                &next_cls,
                budget,
                ws,
            );
            wkb.free(ws);
            result
        })?;
        for res in results {
            match res? {
                Some(FullAnswer::Inconsistent(t)) => {
                    return Ok(Some(FullAnswer::Inconsistent(tests + t)));
                }
                Some(FullAnswer::Consistent(items, t)) => {
                    tests += t;
                    for ax in items {
                        if !s.spend_with_poll_interval(1, 32)? {
                            return Ok(None);
                        }
                        out.push_worker(ax, &mut outputs, s)?;
                    }
                }
                None => return Ok(None),
            }
        }
        return Ok(Some(FullAnswer::Consistent(out.into_vec(), tests)));
    }
    let skip_abox = !kb.has_nominals;
    let use_pseudo = !kb.has_nominals && !kb.counted.active && kb.merges_pseudo_models();
    let mut proved: Vec<u32> = Vec::new();
    buffers.reserve_vec(&mut proved, kb.atoms.len(), s)?;
    let mut open: Vec<u32> = Vec::new();
    buffers.reserve_vec(&mut open, kb.atoms.len(), s)?;
    for idx in 0..=total_real {
        if !s.spend_with_poll_interval(1, 32)? {
            return Ok(None);
        }
        let (me, mine, below) = if idx == 0 {
            (None, rows.top, thing())
        } else {
            let a = order.get(idx - 1).copied().unwrap_or((idx - 1) as u32);
            let mine = node_of[a as usize];
            if mine == u32::MAX || mine == rows.bottom {
                continue;
            }
            // If upper bounds already closed this class completely, skip it
            if let Some(extras) = cap_extras
                && let Some(Some(v)) = extras.get(mine as usize)
                && v.is_empty()
            {
                continue;
            }
            (Some(a), mine, C::Class(kb.atoms[a as usize].clone()))
        };
        let known = |d: u32| {
            let n = node_of[d as usize];
            n != u32::MAX && rows.has(mine, n)
        };
        let extra_slice: Option<&[u32]> = cap_extras
            .and_then(|c| c.get(mine as usize))
            .and_then(|o| o.as_deref());
        let mut root = [0u32; 2];
        let base_len = usize::from(me.is_some());
        if let Some(a) = me {
            root[0] = kb.intern(Con::Atom(a), s)?;
        }
        open.clear();
        if let Some(extras) = extra_slice {
            for (d, &dn) in node_of.iter().enumerate() {
                if !s.spend_with_poll_interval(1, 32)? {
                    return Ok(None);
                }
                let d = d as u32;
                if Some(d) != me && dn != u32::MAX && !known(d) && extras.binary_search(&dn).is_ok()
                {
                    open.push(d);
                }
            }
            #[cfg(test)]
            tests::SCAN_PHASE.set(Some(("cache extras", s.work.get())));
            if cache_guard
                .cache
                .reduce(me, &mut open, true, |_, _| unreachable!(), s)?
                .is_none()
            {
                return Ok(None);
            }
            #[cfg(test)]
            tests::SCAN_PHASE.set(None);
            if open.is_empty() {
                continue;
            }
            if open.len() >= 2 {
                let mut pm_slot = None;
                let Some(sat) = run_test_ex(
                    kb,
                    &root[..base_len],
                    true,
                    None,
                    skip_abox,
                    &mut atoms,
                    Some(&mut cache_guard.cache),
                    None,
                    (use_pseudo && me.is_some()).then_some(&mut pm_slot),
                    work,
                    &mut tests,
                    s,
                )?
                else {
                    return Ok(None);
                };
                if !sat {
                    if me.is_none() {
                        return Ok(Some(FullAnswer::Inconsistent(tests)));
                    }
                    out.push(K::SubClassOf(below.clone(), nothing()), s)?;
                    continue;
                }
                if let (Some(a), Some(pm)) = (me, pm_slot) {
                    pseudo.insert_pos(a, pm, s)?;
                }
                if !filter_candidates(&mut open, 0, |d| atoms.binary_search(&d).is_ok(), s)? {
                    return Ok(None);
                }
            }
        } else {
            #[cfg(test)]
            tests::SCAN_PHASE.set(Some(("cache seed", s.work.get())));
            let Some(seen_sat) = cache_guard.cache.reduce(
                me,
                &mut open,
                false,
                |label, open| {
                    for &d in label {
                        if !s.spend_with_poll_interval(1, 32)? {
                            return Ok(false);
                        }
                        if Some(d) != me && !known(d) {
                            open.push(d);
                        }
                    }
                    Ok(true)
                },
                s,
            )?
            else {
                return Ok(None);
            };
            #[cfg(test)]
            tests::SCAN_PHASE.set(None);
            if !seen_sat {
                let mut pm_slot = None;
                let Some(sat) = run_test_ex(
                    kb,
                    &root[..base_len],
                    true,
                    None,
                    skip_abox,
                    &mut atoms,
                    Some(&mut cache_guard.cache),
                    None,
                    (use_pseudo && me.is_some()).then_some(&mut pm_slot),
                    work,
                    &mut tests,
                    s,
                )?
                else {
                    return Ok(None);
                };
                if !sat {
                    if me.is_none() {
                        return Ok(Some(FullAnswer::Inconsistent(tests)));
                    }
                    out.push(K::SubClassOf(below.clone(), nothing()), s)?;
                    continue;
                }
                if let (Some(a), Some(pm)) = (me, pm_slot) {
                    pseudo.insert_pos(a, pm, s)?;
                }
                for &d in &atoms {
                    if !s.spend_with_poll_interval(1, 32)? {
                        return Ok(None);
                    }
                    if Some(d) != me && !known(d) {
                        open.push(d);
                    }
                }
            }
        }
        proved.clear();
        let mut cursor = 0;
        'cand_full: while let Some(&d) = open.get(cursor) {
            cursor += 1;
            if !s.spend_with_poll_interval(1, 32)? {
                return Ok(None);
            }
            let Some(follows) = follows_from_proved(&proved, d, &node_of, rows, s)? else {
                return Ok(None);
            };
            if follows {
                continue;
            }
            let not_d = kb.intern(Con::Not(d), s)?;
            if use_pseudo
                && let Some(a) = me
                && let Some(pm_pos) = pseudo.pos.get(&a)
                && !pm_pos.child_sensitive
            {
                if !pseudo.neg.contains_key(&d) {
                    let mut neg_pm = None;
                    let Some(neg_sat) = run_test_ex(
                        kb,
                        &[not_d],
                        true,
                        None,
                        true,
                        &mut atoms,
                        Some(&mut cache_guard.cache),
                        None,
                        Some(&mut neg_pm),
                        work,
                        &mut tests,
                        s,
                    )?
                    else {
                        return Ok(None);
                    };
                    pseudo.insert_neg(d, neg_sat, neg_pm, s)?;
                    if !neg_sat {
                        out.push(
                            K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                            s,
                        )?;
                        proved.push(d);
                        continue 'cand_full;
                    }
                }
                match pseudo.neg.get(&d) {
                    Some(None) => {
                        out.push(
                            K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                            s,
                        )?;
                        proved.push(d);
                        continue 'cand_full;
                    }
                    Some(Some(pm_neg)) => {
                        let Some(mergeable) =
                            ScanStop::finish(pseudo_mergeable(&pseudo.pos[&a], pm_neg, kb, s))?
                        else {
                            return Ok(None);
                        };
                        if mergeable {
                            continue 'cand_full;
                        }
                    }
                    None => {}
                }
            }
            root[base_len] = not_d;
            let Some(sat) = run_test_ex(
                kb,
                &root[..=base_len],
                true,
                None,
                skip_abox,
                &mut atoms,
                Some(&mut cache_guard.cache),
                None,
                None,
                work,
                &mut tests,
                s,
            )?
            else {
                return Ok(None);
            };
            if sat {
                if !filter_candidates(
                    &mut open,
                    cursor,
                    |c| c != d && atoms.binary_search(&c).is_ok(),
                    s,
                )? {
                    return Ok(None);
                }
            } else {
                out.push(
                    K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                    s,
                )?;
                proved.push(d);
            }
        }
    }
    Ok(Some(FullAnswer::Consistent(out.into_vec(), tests)))
}

#[allow(clippy::too_many_arguments)]
fn full_of_classes(
    kb: &mut Kb,
    low: &Taxonomy,
    rows: &Closure,
    cap_extras: Option<&[Option<Vec<u32>>]>,
    seed_labels: &[Box<[u32]>],
    order: &[u32],
    next_cls: &std::sync::atomic::AtomicUsize,
    work: &mut usize,
    s: &Scratch<'_>,
) -> Result<Option<FullAnswer>, Error> {
    let mut out = OwnedAxioms {
        meter: s.meter,
        axioms: Vec::new(),
        heap: 0,
    };
    let mut tests = 0usize;
    let node_bytes = kb.atoms.len().saturating_mul(size_of::<u32>());
    s.grow(node_bytes)?;
    let _node_guard = MeterFree {
        meter: s.meter,
        bytes: node_bytes,
    };
    let mut node_of: Vec<u32> = Vec::with_capacity(kb.atoms.len());
    for class in &kb.atoms {
        if !s.spend_with_poll_interval(1, 32)? {
            return Ok(None);
        }
        node_of.push(low.node_of(class).map_or(u32::MAX, |n| n as u32));
    }
    let mut cache_guard = CacheGuard {
        meter: s.meter,
        cache: ModelCache::for_kb(kb, s)?,
    };
    if !seed_labels.is_empty() {
        cache_guard.cache.seed_from(seed_labels, s)?;
    }
    let mut pseudo = PseudoCache::for_kb(kb, s.meter);
    let mut buffers = Held::new(s.meter);
    let mut atoms: Vec<u32> = Vec::new();
    buffers.reserve_vec(&mut atoms, kb.atoms.len(), s)?;
    let mut proved: Vec<u32> = Vec::new();
    buffers.reserve_vec(&mut proved, kb.atoms.len(), s)?;
    let mut open: Vec<u32> = Vec::new();
    buffers.reserve_vec(&mut open, kb.atoms.len(), s)?;
    let skip_abox = !kb.has_nominals;
    let use_pseudo = !kb.has_nominals && !kb.counted.active && kb.merges_pseudo_models();
    let total_real = kb.atoms.len();
    loop {
        let idx = next_cls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if idx > total_real {
            break;
        }
        if !s.spend_with_poll_interval(1, 32)? {
            return Ok(None);
        }
        let (me, mine, below) = if idx == 0 {
            (None, rows.top, thing())
        } else {
            let a = order.get(idx - 1).copied().unwrap_or((idx - 1) as u32);
            let mine = node_of[a as usize];
            if mine == u32::MAX || mine == rows.bottom {
                continue;
            }
            if let Some(extras) = cap_extras
                && let Some(Some(v)) = extras.get(mine as usize)
                && v.is_empty()
            {
                continue;
            }
            (Some(a), mine, C::Class(kb.atoms[a as usize].clone()))
        };
        let known = |d: u32| {
            let n = node_of[d as usize];
            n != u32::MAX && rows.has(mine, n)
        };
        let extra_slice: Option<&[u32]> = cap_extras
            .and_then(|c| c.get(mine as usize))
            .and_then(|o| o.as_deref());
        let mut root = [0u32; 2];
        let base_len = usize::from(me.is_some());
        if let Some(a) = me {
            root[0] = kb.intern(Con::Atom(a), s)?;
        }
        open.clear();
        if let Some(extras) = extra_slice {
            for (d, &dn) in node_of.iter().enumerate() {
                if !s.spend_with_poll_interval(1, 32)? {
                    return Ok(None);
                }
                let d = d as u32;
                if Some(d) != me && dn != u32::MAX && !known(d) && extras.binary_search(&dn).is_ok()
                {
                    open.push(d);
                }
            }
            if cache_guard
                .cache
                .reduce(me, &mut open, true, |_, _| unreachable!(), s)?
                .is_none()
            {
                return Ok(None);
            }
            if open.is_empty() {
                continue;
            }
            if open.len() >= 2 {
                let mut pm_slot = None;
                let Some(sat) = run_test_ex(
                    kb,
                    &root[..base_len],
                    true,
                    None,
                    skip_abox,
                    &mut atoms,
                    Some(&mut cache_guard.cache),
                    None,
                    (use_pseudo && me.is_some()).then_some(&mut pm_slot),
                    work,
                    &mut tests,
                    s,
                )?
                else {
                    return Ok(None);
                };
                if !sat {
                    if me.is_none() {
                        return Ok(Some(FullAnswer::Inconsistent(tests)));
                    }
                    out.push(K::SubClassOf(below.clone(), nothing()), s)?;
                    continue;
                }
                if let (Some(a), Some(pm)) = (me, pm_slot) {
                    pseudo.insert_pos(a, pm, s)?;
                }
                if !filter_candidates(&mut open, 0, |d| atoms.binary_search(&d).is_ok(), s)? {
                    return Ok(None);
                }
            }
        } else {
            let Some(seen_sat) = cache_guard.cache.reduce(
                me,
                &mut open,
                false,
                |label, open| {
                    for &d in label {
                        if !s.spend_with_poll_interval(1, 32)? {
                            return Ok(false);
                        }
                        if Some(d) != me && !known(d) {
                            open.push(d);
                        }
                    }
                    Ok(true)
                },
                s,
            )?
            else {
                return Ok(None);
            };
            if !seen_sat {
                let mut pm_slot = None;
                let Some(sat) = run_test_ex(
                    kb,
                    &root[..base_len],
                    true,
                    None,
                    skip_abox,
                    &mut atoms,
                    Some(&mut cache_guard.cache),
                    None,
                    (use_pseudo && me.is_some()).then_some(&mut pm_slot),
                    work,
                    &mut tests,
                    s,
                )?
                else {
                    return Ok(None);
                };
                if !sat {
                    if me.is_none() {
                        return Ok(Some(FullAnswer::Inconsistent(tests)));
                    }
                    out.push(K::SubClassOf(below.clone(), nothing()), s)?;
                    continue;
                }
                if let (Some(a), Some(pm)) = (me, pm_slot) {
                    pseudo.insert_pos(a, pm, s)?;
                }
                for &d in &atoms {
                    if !s.spend_with_poll_interval(1, 32)? {
                        return Ok(None);
                    }
                    if Some(d) != me && !known(d) {
                        open.push(d);
                    }
                }
            }
        }
        proved.clear();
        let mut cursor = 0;
        'cand_full: while let Some(&d) = open.get(cursor) {
            if !s.spend_with_poll_interval(1, 32)? {
                return Ok(None);
            }
            cursor += 1;
            let Some(follows) = follows_from_proved(&proved, d, &node_of, rows, s)? else {
                return Ok(None);
            };
            if follows {
                continue;
            }
            let not_d = kb.intern(Con::Not(d), s)?;
            if use_pseudo
                && let Some(a) = me
                && let Some(pm_pos) = pseudo.pos.get(&a)
                && !pm_pos.child_sensitive
            {
                if !pseudo.neg.contains_key(&d) {
                    let mut neg_pm = None;
                    let Some(neg_sat) = run_test_ex(
                        kb,
                        &[not_d],
                        true,
                        None,
                        true,
                        &mut atoms,
                        Some(&mut cache_guard.cache),
                        None,
                        Some(&mut neg_pm),
                        work,
                        &mut tests,
                        s,
                    )?
                    else {
                        return Ok(None);
                    };
                    pseudo.insert_neg(d, neg_sat, neg_pm, s)?;
                    if !neg_sat {
                        out.push(
                            K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                            s,
                        )?;
                        proved.push(d);
                        continue 'cand_full;
                    }
                }
                match pseudo.neg.get(&d) {
                    Some(None) => {
                        out.push(
                            K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                            s,
                        )?;
                        proved.push(d);
                        continue 'cand_full;
                    }
                    Some(Some(pm_neg)) => {
                        let Some(mergeable) =
                            ScanStop::finish(pseudo_mergeable(&pseudo.pos[&a], pm_neg, kb, s))?
                        else {
                            return Ok(None);
                        };
                        if mergeable {
                            continue 'cand_full;
                        }
                    }
                    None => {}
                }
            }
            root[base_len] = not_d;
            let Some(sat) = run_test_ex(
                kb,
                &root[..=base_len],
                true,
                None,
                skip_abox,
                &mut atoms,
                Some(&mut cache_guard.cache),
                None,
                None,
                work,
                &mut tests,
                s,
            )?
            else {
                return Ok(None);
            };
            if sat {
                if !filter_candidates(
                    &mut open,
                    cursor,
                    |c| c != d && atoms.binary_search(&c).is_ok(),
                    s,
                )? {
                    return Ok(None);
                }
            } else {
                out.push(
                    K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                    s,
                )?;
                proved.push(d);
            }
        }
    }
    Ok(Some(FullAnswer::Consistent(out.into_vec(), tests)))
}

/// Default total tableau work budget shared across a batched module-settlement call.
pub(super) const BATCH_WORK: usize = 1 << 29;

/// Obligations to settle against one signature-preserving module `module`.
/// Every subject/target pair in `top_candidates`, `class_pairs`, and `ind_pairs` MUST be
/// preserved by `module`'s signature.
pub(super) struct BatchQueries<'a> {
    pub(super) top_candidates: &'a [u32],
    pub(super) class_pairs: &'a [(u32, Vec<u32>)],
    pub(super) unsat_nodes: &'a [u32],
    pub(super) ind_pairs: &'a [(usize, Vec<u32>)],
    pub(super) is_bottom_module: bool,
}

/// Outcome of [`settle_batch`].
pub(super) struct BatchResult<'m> {
    // Only axiom heaps move to the accumulated proof. The four decision vectors
    // release their backing storage together on every exit from the consumer.
    decisions: Held<'m>,
    /// Soundly entailed `SubClassOf` and `ClassAssertion` axioms proved by this batch.
    pub(super) proved: MeteredAxioms<'m>,
    /// `unsat_nodes` proved satisfiable in a star module (require bottom-module backup).
    pub(super) sat_unsat_open: Vec<u32>,
    /// Lower-bound nodes newly proved `⊑ owl:Nothing` in this batch.
    pub(super) proved_unsat: Vec<u32>,
    /// `unsat_nodes` completely settled in this batch (proved unsat, proved sat in a star
    /// module, or full row settled in a bottom module) when `complete == false`.
    pub(super) settled_unsat: Vec<u32>,
    /// Class subsumption pairs `(x, d)` soundly decided (either proved or refuted) in this
    /// batch when `complete == false` (partial settlement after a per-test cap).
    pub(super) settled_class_pairs: Vec<(u32, u32)>,
    /// Whether every query in `queries` was settled by this batch.
    pub(super) complete: bool,
    /// Number of tableau satisfiability tests run.
    pub(super) tests: usize,
}

impl BatchResult<'_> {
    /// Transfer the proof and decision buffers to the wave's output reservation.
    pub(super) fn take_proof(&mut self) -> Vec<K> {
        self.decisions.bytes = 0;
        self.proved.heap = 0;
        std::mem::take(&mut self.proved.axioms)
    }
}

type PrunedModule<'a> = (Vec<&'a K>, Vec<K>, usize);

/// Soundly prunes axioms from `module` that are inert for `queries` via pure-polarity and
/// unique-definition elimination (preserving equisatisfiability and model extensibility on
/// every pinned class and every individual).
///
/// Only invoked when `!queries.is_bottom_module` (where every class checked negatively by
/// `batch_of` or `ModelCache` is explicitly listed in `queries`).
fn prune_pure_polarity<'a>(
    module: &[&'a K],
    queries: &BatchQueries<'_>,
    low: &Taxonomy,
    s: &Scratch<'_>,
) -> Result<Option<PrunedModule<'a>>, ScanStop> {
    fn is_builtin(iri: &str) -> bool {
        matches!(iri, crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING)
    }

    fn walk_expr<'b>(
        e: &'b C,
        pos: bool,
        both: bool,
        left: &mut usize,
        pos_c: &mut FxHashMap<&'b str, usize>,
        neg_c: &mut FxHashMap<&'b str, usize>,
        s: &Scratch<'_>,
    ) -> Result<bool, ScanStop> {
        s.scan_step()?;
        let Some(next) = left.checked_sub(1) else {
            return Ok(false);
        };
        *left = next;
        match e {
            C::Class(k) => {
                let iri = k.as_str();
                if !is_builtin(iri) {
                    if both || pos {
                        *s.hash_map_entry(pos_c, iri)? += 1;
                    }
                    if both || !pos {
                        *s.hash_map_entry(neg_c, iri)? += 1;
                    }
                }
                Ok(true)
            }
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                for c in cs {
                    if !walk_expr(c, pos, both, left, pos_c, neg_c, s)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            C::ObjectComplementOf(c) => walk_expr(c, !pos, both, left, pos_c, neg_c, s),
            C::ObjectSomeValuesFrom(_, f) | C::ObjectAllValuesFrom(_, f) => {
                walk_expr(f, pos, both, left, pos_c, neg_c, s)
            }
            C::ObjectMinCardinality(_, _, Some(f)) => {
                walk_expr(f, pos, both, left, pos_c, neg_c, s)
            }
            C::ObjectMaxCardinality(_, _, Some(f)) => {
                walk_expr(f, !pos, both, left, pos_c, neg_c, s)
            }
            C::ObjectExactCardinality(_, _, Some(f)) => {
                walk_expr(f, true, true, left, pos_c, neg_c, s)
            }
            _ => Ok(true),
        }
    }

    fn mentions_class(e: &C, target: &str, left: &mut usize) -> Option<bool> {
        let next = left.checked_sub(1)?;
        *left = next;
        match e {
            C::Class(k) => Some(k.as_str() == target),
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                for c in cs {
                    if mentions_class(c, target, left)? {
                        return Some(true);
                    }
                }
                Some(false)
            }
            C::ObjectComplementOf(c)
            | C::ObjectSomeValuesFrom(_, c)
            | C::ObjectAllValuesFrom(_, c) => mentions_class(c, target, left),
            C::ObjectMinCardinality(_, _, Some(c))
            | C::ObjectMaxCardinality(_, _, Some(c))
            | C::ObjectExactCardinality(_, _, Some(c)) => mentions_class(c, target, left),
            _ => Some(false),
        }
    }

    fn lhs_empty(
        l: &C,
        pos_c: &FxHashMap<&str, usize>,
        pinned: &FxHashSet<&str>,
        left: &mut usize,
        s: &Scratch<'_>,
    ) -> Result<bool, ScanStop> {
        s.scan_step()?;
        let Some(next) = left.checked_sub(1) else {
            return Ok(false);
        };
        *left = next;
        Ok(match l {
            C::Class(k) => {
                let iri = k.as_str();
                !is_builtin(iri)
                    && !pinned.contains(iri)
                    && pos_c.get(iri).copied().unwrap_or(0) == 0
            }
            C::ObjectIntersectionOf(cs) => {
                s.scan_any(cs, |c| lhs_empty(c, pos_c, pinned, left, s))?
            }
            C::ObjectSomeValuesFrom(_, f) => lhs_empty(f, pos_c, pinned, left, s)?,
            C::ObjectMinCardinality(n, _, Some(f)) if *n >= 1 => {
                lhs_empty(f, pos_c, pinned, left, s)?
            }
            _ => false,
        })
    }

    #[derive(Clone, Copy)]
    enum Item<'a> {
        Orig(&'a K),
        /// Non-cyclic binary `EquivalentClasses(Class(a), e)`.
        Def(&'a Class, &'a C, &'a K),
        /// One direction `l ⊑ r` split out of an `EquivalentClasses`.
        Sub(&'a C, &'a C),
    }

    let prune_mark = s.meter.mark();
    let res = (|| -> Result<Option<PrunedModule<'a>>, ScanStop> {
        let mut pinned: FxHashSet<&str> = FxHashSet::default();
        let mut pin_node = |n: u32| -> Result<(), ScanStop> {
            s.scan_step()?;
            if let Some(node) = low.nodes().get(n as usize) {
                for c in &node.classes {
                    s.scan_step()?;
                    s.hash_set_insert(&mut pinned, c.as_str())?;
                }
            }
            Ok(())
        };
        for &x in queries.unsat_nodes {
            pin_node(x)?;
        }
        for &d in queries.top_candidates {
            pin_node(d)?;
        }
        #[cfg(test)]
        tests::SCAN_PHASE.set(Some(("pin pairs", s.work.get())));
        for (x, ds) in queries.class_pairs {
            pin_node(*x)?;
            for &d in ds {
                pin_node(d)?;
            }
        }
        #[cfg(test)]
        tests::SCAN_PHASE.set(None);
        for (_, ds) in queries.ind_pairs {
            s.scan_step()?;
            for &d in ds {
                pin_node(d)?;
            }
        }

        let mut active: Vec<Item<'a>> = Vec::new();
        s.reserve(&mut active, module.len())?;
        let mut decls: Vec<&'a K> = Vec::new();
        for (idx, &ax) in module.iter().enumerate() {
            if idx.is_multiple_of(32) {
                poll(s.limits)?;
            }
            match ax {
                K::Declaration(_) => s.push(&mut decls, ax)?,
                K::EquivalentClasses(cs) if cs.len() == 2 => {
                    let mut it = cs.iter();
                    let a = it.next().unwrap();
                    let b = it.next().unwrap();
                    let def = match (a, b) {
                        (C::Class(k), e) if !is_builtin(k.as_str()) => {
                            let mut left = EXPR_NODES;
                            match mentions_class(e, k.as_str(), &mut left) {
                                Some(false) => Some((k, e)),
                                _ => None,
                            }
                        }
                        (e, C::Class(k)) if !is_builtin(k.as_str()) => {
                            let mut left = EXPR_NODES;
                            match mentions_class(e, k.as_str(), &mut left) {
                                Some(false) => Some((k, e)),
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    if let Some((k, e)) = def {
                        active.push(Item::Def(k, e, ax));
                    } else {
                        active.push(Item::Orig(ax));
                    }
                }
                _ => active.push(Item::Orig(ax)),
            }
        }

        let count_all = |items: &[Item<'a>],
                         pos_c: &mut FxHashMap<&'a str, usize>,
                         neg_c: &mut FxHashMap<&'a str, usize>|
         -> Result<bool, ScanStop> {
            pos_c.clear();
            neg_c.clear();
            for item in items {
                s.scan_step()?;
                let mut left = EXPR_NODES;
                let ok = match item {
                    Item::Def(k, e, _) => {
                        let iri = k.as_str();
                        *s.hash_map_entry(pos_c, iri)? += 1;
                        *s.hash_map_entry(neg_c, iri)? += 1;
                        walk_expr(e, true, true, &mut left, pos_c, neg_c, s)?
                    }
                    Item::Sub(l, r) => {
                        walk_expr(l, false, false, &mut left, pos_c, neg_c, s)?
                            && walk_expr(r, true, false, &mut left, pos_c, neg_c, s)?
                    }
                    Item::Orig(ax) => match ax {
                        K::SubClassOf(l, r) => {
                            walk_expr(l, false, false, &mut left, pos_c, neg_c, s)?
                                && walk_expr(r, true, false, &mut left, pos_c, neg_c, s)?
                        }
                        K::EquivalentClasses(cs) => {
                            let mut all = true;
                            for c in cs {
                                if !walk_expr(c, true, true, &mut left, pos_c, neg_c, s)? {
                                    all = false;
                                    break;
                                }
                            }
                            all
                        }
                        K::DisjointClasses(cs) => {
                            let mut all = true;
                            for c in cs {
                                if !walk_expr(c, false, false, &mut left, pos_c, neg_c, s)? {
                                    all = false;
                                    break;
                                }
                            }
                            all
                        }
                        K::DisjointUnion(a, cs) => {
                            let iri = a.as_str();
                            if !is_builtin(iri) {
                                *s.hash_map_entry(pos_c, iri)? += 1;
                                *s.hash_map_entry(neg_c, iri)? += 1;
                            }
                            let mut all = true;
                            for c in cs {
                                if !walk_expr(c, true, true, &mut left, pos_c, neg_c, s)? {
                                    all = false;
                                    break;
                                }
                            }
                            all
                        }
                        K::ObjectPropertyDomain(_, c)
                        | K::ObjectPropertyRange(_, c)
                        | K::DataPropertyDomain(_, c)
                        | K::ClassAssertion(c, _) => {
                            walk_expr(c, true, false, &mut left, pos_c, neg_c, s)?
                        }
                        K::HasKey(c, ..) => walk_expr(c, true, true, &mut left, pos_c, neg_c, s)?,
                        _ => true,
                    },
                };
                if !ok {
                    return Ok(false);
                }
            }
            Ok(true)
        };

        // Pass 0 (exact model-preserving redundancy elimination):
        // If `A ≡ E` (`Item::Def(A, E)`) is in `active`, then `A ⊑ C` is logically entailed
        // for every top-level conjunct `C` of `E`, and for every named class `D` reachable
        // from a named conjunct of `E` via non-removed `Def` conjuncts and non-`Def` named
        // `SubClassOf` edges. Removing such redundant `SubClassOf(A, ...)` axioms preserves
        // the exact model set and unlocks polarity elimination of unused definitions.
        fn collect_conjuncts<'b>(
            e: &'b C,
            out: &mut Vec<&'b C>,
            left: &mut usize,
            s: &Scratch<'_>,
        ) -> Result<(), Error> {
            let Some(next) = left.checked_sub(1) else {
                return Ok(());
            };
            *left = next;
            match e {
                C::ObjectIntersectionOf(cs) => {
                    for c in cs {
                        collect_conjuncts(c, out, left, s)?;
                    }
                }
                other => s.push(out, other)?,
            }
            Ok(())
        }
        let mut any_changed = false;
        let pass0_mark = s.meter.mark();
        let pass0_res = (|| -> Result<bool, Error> {
            let mut changed = false;
            let mut def_conjuncts: FxHashMap<&'a str, Vec<&'a C>> = FxHashMap::default();
            for (idx, item) in active.iter().enumerate() {
                if idx.is_multiple_of(32) {
                    poll(s.limits)?;
                }
                if let Item::Def(k, e, _) = item {
                    let mut left = EXPR_NODES;
                    let entry = s.hash_map_entry(&mut def_conjuncts, k.as_str())?;
                    collect_conjuncts(e, entry, &mut left, s)?;
                }
            }
            if !def_conjuncts.is_empty() {
                let before = active.len();
                active.retain(|item| {
                    if let Item::Orig(K::SubClassOf(C::Class(a), rhs)) = item
                        && let Some(conjs) = def_conjuncts.get(a.as_str())
                        && conjs.contains(&rhs)
                    {
                        return false;
                    }
                    true
                });
                if active.len() < before {
                    changed = true;
                }
                // Build non-removable named-class entailment edges:
                //   - `X -> B` for every `Item::Def(X, E)` and named conjunct `B` of `E`
                //   - `X -> Y` for every `SubClassOf(X, Y)` whose subject `X` has no `Def`
                let mut safe_sup: FxHashMap<&'a str, Vec<&'a str>> = FxHashMap::default();
                for (idx, (&a, conjs)) in def_conjuncts.iter().enumerate() {
                    if idx.is_multiple_of(32) {
                        poll(s.limits)?;
                    }
                    let dst = s.hash_map_entry(&mut safe_sup, a)?;
                    for &c in conjs {
                        if let C::Class(b) = c
                            && !is_builtin(b.as_str())
                        {
                            s.push(dst, b.as_str())?;
                        }
                    }
                }
                let mut candidate_defs: FxHashSet<&'a str> = FxHashSet::default();
                for (idx, item) in active.iter().enumerate() {
                    if idx.is_multiple_of(32) {
                        poll(s.limits)?;
                    }
                    if let Item::Orig(K::SubClassOf(C::Class(x), C::Class(y))) = item
                        && !is_builtin(x.as_str())
                        && !is_builtin(y.as_str())
                    {
                        if def_conjuncts.contains_key(x.as_str()) {
                            s.hash_set_insert(&mut candidate_defs, x.as_str())?;
                        } else {
                            let dst = s.hash_map_entry(&mut safe_sup, x.as_str())?;
                            s.push(dst, y.as_str())?;
                        }
                    }
                }
                if !candidate_defs.is_empty() {
                    let mut reach_of: FxHashMap<&'a str, FxHashSet<&'a str>> = FxHashMap::default();
                    let mut stack: Vec<&'a str> = Vec::new();
                    let mut dfs_steps = 0usize;
                    for (idx, &a) in candidate_defs.iter().enumerate() {
                        if idx.is_multiple_of(32) {
                            poll(s.limits)?;
                        }
                        let mut seen: FxHashSet<&'a str> = FxHashSet::default();
                        stack.clear();
                        if let Some(conjs) = def_conjuncts.get(a) {
                            for &c in conjs {
                                if let C::Class(b) = c
                                    && !is_builtin(b.as_str())
                                    && s.hash_set_insert(&mut seen, b.as_str())?
                                {
                                    s.push(&mut stack, b.as_str())?;
                                }
                            }
                        }
                        while let Some(u) = stack.pop() {
                            if dfs_steps.is_multiple_of(32) {
                                poll(s.limits)?;
                            }
                            dfs_steps = dfs_steps.saturating_add(1);
                            if let Some(nexts) = safe_sup.get(u) {
                                for &v in nexts {
                                    if s.hash_set_insert(&mut seen, v)? {
                                        s.push(&mut stack, v)?;
                                    }
                                }
                            }
                        }
                        s.hash_map_insert(&mut reach_of, a, seen)?;
                    }
                    let before = active.len();
                    active.retain(|item| {
                        if let Item::Orig(K::SubClassOf(C::Class(a), C::Class(d))) = item
                            && let Some(reach) = reach_of.get(a.as_str())
                            && reach.contains(d.as_str())
                        {
                            return false;
                        }
                        true
                    });
                    if active.len() < before {
                        changed = true;
                    }
                }
            }
            Ok(changed)
        })();
        s.meter.settle(pass0_mark, 0, 0);
        if pass0_res? {
            any_changed = true;
        }

        let mut pos_c: FxHashMap<&'a str, usize> = FxHashMap::default();
        let mut neg_c: FxHashMap<&'a str, usize> = FxHashMap::default();
        for _round in 0..128 {
            let mut round_changed = false;
            if !count_all(&active, &mut pos_c, &mut neg_c)? {
                return Ok(None);
            }
            let before = active.len();
            #[cfg(test)]
            tests::SCAN_PHASE.set(Some(("heads", s.work.get())));
            retain_scanned(
                &mut active,
                0,
                |item| {
                    let head = match item {
                        Item::Sub(_, C::Class(a)) => Some(a.as_str()),
                        Item::Orig(
                            K::SubClassOf(_, C::Class(a))
                            | K::ObjectPropertyDomain(_, C::Class(a))
                            | K::ObjectPropertyRange(_, C::Class(a))
                            | K::DataPropertyDomain(_, C::Class(a))
                            | K::ClassAssertion(C::Class(a), _),
                        ) => Some(a.as_str()),
                        _ => None,
                    };
                    if let Some(a) = head
                        && !is_builtin(a)
                        && !pinned.contains(a)
                        && neg_c.get(a).copied().unwrap_or(0) == 0
                    {
                        return Ok(false);
                    }
                    Ok(true)
                },
                s,
            )?;
            #[cfg(test)]
            tests::SCAN_PHASE.set(None);
            if active.len() < before {
                round_changed = true;
            }

            if !count_all(&active, &mut pos_c, &mut neg_c)? {
                return Ok(None);
            }
            let before = active.len();
            #[cfg(test)]
            tests::SCAN_PHASE.set(Some(("bodies", s.work.get())));
            retain_scanned(
                &mut active,
                0,
                |item| {
                    let mut left = EXPR_NODES;
                    Ok(match item {
                        Item::Sub(l, _) => !lhs_empty(l, &pos_c, &pinned, &mut left, s)?,
                        Item::Orig(K::SubClassOf(l, _)) => {
                            !lhs_empty(l, &pos_c, &pinned, &mut left, s)?
                        }
                        Item::Orig(K::DisjointClasses(cs)) if cs.len() == 2 => {
                            !s.scan_any(cs, |c| lhs_empty(c, &pos_c, &pinned, &mut left, s))?
                        }
                        _ => true,
                    })
                },
                s,
            )?;
            #[cfg(test)]
            tests::SCAN_PHASE.set(None);
            if active.len() < before {
                round_changed = true;
            }

            if !count_all(&active, &mut pos_c, &mut neg_c)? {
                return Ok(None);
            }
            let mut next_active: Vec<Item<'a>> = Vec::new();
            s.reserve(&mut next_active, active.len())?;
            let old_active_bytes = vec_bytes(&active);
            for item in active {
                s.scan_step()?;
                match item {
                    Item::Def(k, e, orig) => {
                        let iri = k.as_str();
                        if !pinned.contains(iri) {
                            let pc = pos_c.get(iri).copied().unwrap_or(0);
                            let nc = neg_c.get(iri).copied().unwrap_or(0);
                            if pc == 1 && nc == 1 {
                                round_changed = true;
                                continue;
                            }
                            if nc == 1 {
                                let K::EquivalentClasses(cs) = orig else {
                                    next_active.push(Item::Def(k, e, orig));
                                    continue;
                                };
                                let mut it = cs.iter();
                                let c0 = it.next().unwrap();
                                let c1 = it.next().unwrap();
                                let (lhs, rhs) = if matches!(c0, C::Class(c) if c == k) {
                                    (c0, c1)
                                } else {
                                    (c1, c0)
                                };
                                next_active.push(Item::Sub(lhs, rhs));
                                round_changed = true;
                                continue;
                            }
                            if pc == 1 {
                                let K::EquivalentClasses(cs) = orig else {
                                    next_active.push(Item::Def(k, e, orig));
                                    continue;
                                };
                                let mut it = cs.iter();
                                let c0 = it.next().unwrap();
                                let c1 = it.next().unwrap();
                                let (lhs, rhs) = if matches!(c0, C::Class(c) if c == k) {
                                    (c1, c0)
                                } else {
                                    (c0, c1)
                                };
                                next_active.push(Item::Sub(lhs, rhs));
                                round_changed = true;
                                continue;
                            }
                        }
                        next_active.push(Item::Def(k, e, orig));
                    }
                    other => next_active.push(other),
                }
            }
            active = next_active;
            s.meter.free(old_active_bytes);
            if round_changed {
                any_changed = true;
            } else {
                break;
            }
        }

        if !any_changed {
            return Ok(None);
        }
        if !count_all(&active, &mut pos_c, &mut neg_c)? {
            return Ok(None);
        }
        let mut kept_refs: Vec<&'a K> = Vec::new();
        s.reserve(&mut kept_refs, active.len() + decls.len())?;
        let mut owned_subs: Vec<K> = Vec::new();
        let mut owned_heap = 0usize;
        let mut clone_steps = 0usize;
        for (idx, item) in active.into_iter().enumerate() {
            if idx.is_multiple_of(32) {
                poll(s.limits)?;
            }
            match item {
                Item::Orig(ax) | Item::Def(_, _, ax) => kept_refs.push(ax),
                Item::Sub(l, r) => {
                    let mut tick = |n: usize| -> Result<(), Error> {
                        let prev = clone_steps;
                        clone_steps = clone_steps.saturating_add(n);
                        if prev / 32 != clone_steps / 32 {
                            poll(s.limits)?;
                        }
                        Ok(())
                    };
                    let b = dl_reduce::ce_retained_bytes_poll(l, &mut tick)?
                        .saturating_add(dl_reduce::ce_retained_bytes_poll(r, &mut tick)?);
                    s.grow(b)?;
                    s.reserve(&mut owned_subs, 1)?;
                    owned_heap = owned_heap.saturating_add(b);
                    owned_subs.push(K::SubClassOf(l.clone(), r.clone()));
                }
            }
        }
        for (idx, ax) in decls.into_iter().enumerate() {
            if idx.is_multiple_of(32) {
                poll(s.limits)?;
            }
            let keep_decl = match ax {
                K::Declaration(Entity::Class(c)) => {
                    let iri = c.as_str();
                    pinned.contains(iri) || pos_c.contains_key(iri) || neg_c.contains_key(iri)
                }
                _ => true,
            };
            if keep_decl {
                kept_refs.push(ax);
            }
        }
        let kept_bytes = vec_bytes(&kept_refs)
            .saturating_add(vec_bytes(&owned_subs))
            .saturating_add(owned_heap);
        Ok(Some((kept_refs, owned_subs, kept_bytes)))
    })();
    let kept = match &res {
        Ok(Some((_, _, b))) => *b,
        _ => 0,
    };
    s.meter.settle(prune_mark, 0, kept);
    res
}

/// Settles a batch of signature-preserving class-subsumption, unsatisfiability, and
/// named-individual-type queries against a single module using one shared work budget
/// and caller meter. Returns `Ok(None)` if the module is outside the SROIQ(D) fragment,
/// is inconsistent, or exceeds the work budget.
#[allow(clippy::too_many_arguments)]
pub(super) fn settle_batch<'m>(
    module: &[&K],
    queries: &BatchQueries<'_>,
    low: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    work: &mut usize,
    s: &Scratch<'m>,
) -> Result<Option<BatchResult<'m>>, Error> {
    BatchAttempts::new(module, s).settle(queries, low, rows, individuals, work, false)
}

/// One star module and its optional core retry. Only small modules bypass
/// query-dependent polarity pruning. A declined search on those modules may
/// keep the normalized KB and its assertion snapshots. Each attempt starts
/// with fresh local decisions, model labels and search trails.
pub(super) struct BatchAttempts<'a, 'm> {
    module: &'a [&'a K],
    s: &'a Scratch<'m>,
    kb: Option<Kb>,
    held: Held<'m>,
}

impl<'a, 'm> BatchAttempts<'a, 'm> {
    pub(super) fn new(module: &'a [&'a K], s: &'a Scratch<'m>) -> Self {
        Self {
            module,
            s,
            kb: None,
            held: Held::new(s.meter),
        }
    }

    pub(super) fn settle(
        &mut self,
        queries: &BatchQueries<'_>,
        low: &Taxonomy,
        rows: &Closure,
        individuals: &[&NamedIndividual],
        work: &mut usize,
        retry: bool,
    ) -> Result<Option<BatchResult<'m>>, Error> {
        let module = self.module;
        let s = self.s;
        let mark = s.meter.mark();
        let previous = std::mem::take(&mut self.held.bytes);
        let found = (|| {
            let pruned = if !queries.is_bottom_module && module.len() >= 64 {
                prune_pure_polarity(module, queries, low, s)?
            } else {
                None
            };
            let reusable = pruned.is_none() && module.len() < 64;
            let kb_opt = if let Some(kb) = self.kb.take() {
                debug_assert!(reusable);
                Some(kb)
            } else if let Some((refs, subs, pbytes)) = pruned {
                let mut combined: Vec<&K> = Vec::new();
                let r = match s.reserve(&mut combined, refs.len().saturating_add(subs.len())) {
                    Ok(()) => {
                        combined.extend(refs.iter().copied().chain(subs.iter()));
                        #[cfg(test)]
                        tests::BATCH_STAGE.set("reader");
                        Kb::read(&combined, s)
                    }
                    Err(e) => Err(e),
                };
                let combined_bytes = vec_bytes(&combined);
                drop(combined);
                drop(refs);
                drop(subs);
                s.meter.free(pbytes.saturating_add(combined_bytes));
                r?
            } else {
                Kb::read(module, s)?
            };
            let Some(mut kb) = kb_opt else {
                debug_assert_eq!(s.meter.mark(), mark);
                return Ok(None);
            };
            if kb.inconsistent {
                kb.free(s);
                debug_assert_eq!(s.meter.mark(), mark);
                return Ok(None);
            }
            let found = batch_of(&mut kb, queries, low, rows, individuals, work, s);
            if retry && reusable && matches!(found, Ok(None)) && !kb.inconsistent {
                self.held.bytes = kb.mem.reserved;
                self.kb = Some(kb);
            } else {
                kb.free(s);
            }
            found
        })();
        let found = ScanStop::finish(found).map(Option::flatten);
        let kept = match &found {
            Ok(Some(res)) => vec_bytes(&res.proved.axioms)
                .saturating_add(res.proved.heap)
                .saturating_add(res.decisions.bytes),
            Ok(None) | Err(_) => 0,
        };
        s.meter
            .settle(mark, previous, kept.saturating_add(self.held.bytes));
        found
    }
}

#[allow(clippy::too_many_arguments)]
fn batch_of<'m>(
    kb: &mut Kb,
    queries: &BatchQueries<'_>,
    low: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    work: &mut usize,
    s: &Scratch<'m>,
) -> Result<Option<BatchResult<'m>>, ScanStop> {
    let mut out = MeteredAxioms::new(s.meter);
    let mut decisions = Held::new(s.meter);
    let mut sat_unsat_open: Vec<u32> = Vec::new();
    let mut proved_unsat: Vec<u32> = Vec::new();
    let mut settled_unsat: Vec<u32> = Vec::new();
    let mut settled_class_pairs: Vec<(u32, u32)> = Vec::new();
    let allow_partial = !queries.is_bottom_module
        && queries.unsat_nodes.is_empty()
        && queries.ind_pairs.is_empty()
        && queries.top_candidates.is_empty();
    let allow_partial_unsat = queries.class_pairs.is_empty()
        && queries.ind_pairs.is_empty()
        && queries.top_candidates.is_empty();
    let mut complete = true;
    let mut tests = 0usize;

    let node_bytes = kb.atoms.len().saturating_mul(size_of::<u32>());
    s.grow(node_bytes)?;
    let _node_guard = MeterFree {
        meter: s.meter,
        bytes: node_bytes,
    };
    let mut node_of: Vec<u32> = Vec::with_capacity(kb.atoms.len());
    for class in &kb.atoms {
        s.scan_step()?;
        node_of.push(low.node_of(class).map_or(u32::MAX, |n| n as u32));
    }

    let mut cache_guard = CacheGuard {
        meter: s.meter,
        cache: ModelCache::for_kb(kb, s)?,
    };
    let mut pseudo = PseudoCache::for_kb(kb, s.meter);
    let skip_abox = !kb.has_nominals;
    let use_pseudo = !kb.has_nominals && !kb.counted.active && kb.merges_pseudo_models();
    let mut atoms: Vec<u32> = Vec::new();
    let mut open: Vec<u32> = Vec::new();
    let mut proved: Vec<u32> = Vec::new();
    let mut buffers = Held::new(s.meter);
    buffers.reserve_vec(&mut atoms, kb.atoms.len(), s)?;
    let mut top_cache: FxHashMap<u32, bool> = FxHashMap::default();

    let mut entails_top = |kb: &mut Kb,
                           d: u32,
                           cache: &mut ModelCache,
                           atoms: &mut Vec<u32>,
                           work: &mut usize,
                           tests: &mut usize|
     -> Result<Option<bool>, ScanStop> {
        if let Some(&ans) = top_cache.get(&d) {
            return Ok(Some(ans));
        }
        // Any harvested model containing a node without `d` immediately refutes `⊤ ⊑ d`.
        if s.scan_any(&cache.labels, |label| Ok(label.binary_search(&d).is_err()))? {
            s.hash_map_insert(&mut top_cache, d, false)?;
            return Ok(Some(false));
        }
        let not_d = kb.intern(Con::Not(d), s)?;
        let Some(sat) = run_test_ex(
            kb,
            &[not_d],
            true,
            None,
            skip_abox,
            atoms,
            Some(cache),
            None,
            None,
            work,
            tests,
            s,
        )?
        else {
            return Ok(None);
        };
        let ans = !sat;
        s.hash_map_insert(&mut top_cache, d, ans)?;
        Ok(Some(ans))
    };

    // Phase 1: `unsat_nodes` (ordered top-down by caller so ancestors precede descendants).
    // Inside a multi-class batch with partial settlement enabled, bound each individual
    // tableau check so one expensive class in a wide batch module cannot drain the entire
    // batch budget and starve the remaining easy classes; any capped class falls back to
    // its own tighter module with the full singleton budget.
    const MULTI_UNSAT_TEST_WORK: usize = 2_000_000;
    let per_test_limit = if allow_partial_unsat && queries.unsat_nodes.len() > 1 {
        Some(MULTI_UNSAT_TEST_WORK)
    } else {
        None
    };
    for &x in queries.unsat_nodes {
        poll(s.limits)?;
        if *work == 0 {
            complete = false;
            if !allow_partial_unsat {
                return Ok(None);
            }
            break;
        }
        if s.scan_any(&proved_unsat, |&u| Ok(rows.has(x, u)))? {
            if allow_partial_unsat {
                decisions.push_vec(&mut settled_unsat, x, s)?;
            }
            continue;
        }
        let Some(class) = low.node(x as usize).classes.first() else {
            if allow_partial_unsat {
                decisions.push_vec(&mut settled_unsat, x, s)?;
            }
            continue;
        };
        let Some(&a) = kb.atom_of.get(class) else {
            if !queries.is_bottom_module {
                decisions.push_vec(&mut sat_unsat_open, x, s)?;
                if allow_partial_unsat {
                    decisions.push_vec(&mut settled_unsat, x, s)?;
                }
            } else {
                // `class` does not appear in its own bottom module: only `⊤ ⊑ D` could apply.
                if cache_guard.cache.labels.is_empty() {
                    let Some(sat) = run_test(
                        kb,
                        &[],
                        true,
                        None,
                        &mut atoms,
                        Some(&mut cache_guard.cache),
                        None,
                        work,
                        &mut tests,
                        s,
                    )?
                    else {
                        complete = false;
                        if !allow_partial_unsat {
                            return Ok(None);
                        }
                        if *work == 0 {
                            break;
                        }
                        continue;
                    };
                    if !sat {
                        return Ok(None);
                    }
                }
                let mut node_done = true;
                if let Some(first_label) = cache_guard.cache.labels.first() {
                    open.clear();
                    for &d in first_label.iter() {
                        s.scan_step()?;
                        let dn = node_of[d as usize];
                        if dn != u32::MAX && !rows.has(x, dn) {
                            s.push(&mut open, d)?;
                        }
                    }
                    for label in &cache_guard.cache.labels[1..] {
                        s.scan_step()?;
                        if !filter_candidates(&mut open, 0, |d| label.binary_search(&d).is_ok(), s)?
                        {
                            return Ok(None);
                        }
                    }
                    for &d in &open {
                        s.scan_step()?;
                        let cap = per_test_limit.map_or(*work, |l| (*work).min(l));
                        let mut sub_work = cap;
                        let ans = entails_top(
                            kb,
                            d,
                            &mut cache_guard.cache,
                            &mut atoms,
                            &mut sub_work,
                            &mut tests,
                        );
                        *work = work.saturating_sub(cap - sub_work);
                        let ans = ans?;
                        let Some(holds) = ans else {
                            complete = false;
                            node_done = false;
                            if !allow_partial_unsat {
                                return Ok(None);
                            }
                            break;
                        };
                        if holds {
                            out.push(
                                K::SubClassOf(
                                    C::Class(class.clone()),
                                    C::Class(kb.atoms[d as usize].clone()),
                                ),
                                s,
                            )?;
                        }
                    }
                }
                if node_done && allow_partial_unsat {
                    decisions.push_vec(&mut settled_unsat, x, s)?;
                }
                if !node_done && *work == 0 {
                    break;
                }
            }
            continue;
        };
        let mut seen_sat = false;
        open.clear();
        for &li in &cache_guard.cache.by_atom[a as usize] {
            s.scan_step()?;
            let label = &cache_guard.cache.labels[li as usize];
            if !seen_sat {
                seen_sat = true;
                if queries.is_bottom_module {
                    for &d in label.iter() {
                        s.scan_step()?;
                        let dn = node_of[d as usize];
                        if d != a && (dn == u32::MAX || !rows.has(x, dn)) {
                            s.push(&mut open, d)?;
                        }
                    }
                } else {
                    break;
                }
            } else if queries.is_bottom_module
                && !filter_candidates(&mut open, 0, |d| label.binary_search(&d).is_ok(), s)?
            {
                return Ok(None);
            }
        }
        let atom_a = kb.intern(Con::Atom(a), s)?;
        if !seen_sat {
            let cap = per_test_limit.map_or(*work, |l| (*work).min(l));
            let mut sub_work = cap;
            let mut pm_slot = None;
            let ans = run_test_ex(
                kb,
                &[atom_a],
                true,
                None,
                skip_abox,
                &mut atoms,
                Some(&mut cache_guard.cache),
                None,
                (use_pseudo && queries.is_bottom_module).then_some(&mut pm_slot),
                &mut sub_work,
                &mut tests,
                s,
            );
            *work = work.saturating_sub(cap - sub_work);
            let ans = ans?;
            let Some(sat) = ans else {
                complete = false;
                if !allow_partial_unsat {
                    return Ok(None);
                }
                if *work == 0 {
                    break;
                }
                continue;
            };
            if !sat {
                out.push(K::SubClassOf(C::Class(class.clone()), nothing()), s)?;
                decisions.push_vec(&mut proved_unsat, x, s)?;
                if allow_partial_unsat {
                    decisions.push_vec(&mut settled_unsat, x, s)?;
                }
                continue;
            }
            if let Some(pm) = pm_slot {
                pseudo.insert_pos(a, pm, s)?;
            }
            if queries.is_bottom_module {
                for &d in atoms.iter() {
                    s.scan_step()?;
                    let dn = node_of[d as usize];
                    if d != a && (dn == u32::MAX || !rows.has(x, dn)) {
                        s.push(&mut open, d)?;
                    }
                }
            }
        }
        if !queries.is_bottom_module {
            decisions.push_vec(&mut sat_unsat_open, x, s)?;
            if allow_partial_unsat {
                decisions.push_vec(&mut settled_unsat, x, s)?;
            }
            continue;
        }
        // Bottom module: settle the full row of this satisfiable class.
        proved.clear();
        let below = C::Class(class.clone());
        let mut root = [atom_a, 0u32];
        let mut node_done = true;
        let mut cursor = 0;
        while let Some(&d) = open.get(cursor) {
            cursor += 1;
            s.scan_step()?;
            let dn = node_of[d as usize];
            if dn == u32::MAX || rows.has(x, dn) {
                continue;
            }
            let follows = s.scan_any(&proved, |&p| {
                let pn = node_of[p as usize];
                Ok(pn != u32::MAX && pn != rows.bottom && rows.has(pn, dn))
            })?;
            if follows {
                continue;
            }
            let not_d = kb.intern(Con::Not(d), s)?;
            if use_pseudo
                && let Some(pm_pos) = pseudo.pos.get(&a)
                && !pm_pos.child_sensitive
            {
                if !pseudo.neg.contains_key(&d) {
                    let cap = per_test_limit.map_or(*work, |l| (*work).min(l));
                    let mut sub_work = cap;
                    let mut neg_pm = None;
                    let ans = run_test_ex(
                        kb,
                        &[not_d],
                        true,
                        None,
                        true,
                        &mut atoms,
                        Some(&mut cache_guard.cache),
                        None,
                        Some(&mut neg_pm),
                        &mut sub_work,
                        &mut tests,
                        s,
                    );
                    *work = work.saturating_sub(cap - sub_work);
                    let ans = ans?;
                    if let Some(neg_sat) = ans {
                        pseudo.insert_neg(d, neg_sat, neg_pm, s)?;
                    }
                }
                match pseudo.neg.get(&d) {
                    Some(None) => {
                        out.push(
                            K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                            s,
                        )?;
                        s.push(&mut proved, d)?;
                        continue;
                    }
                    Some(Some(pm_neg)) if pseudo_mergeable(&pseudo.pos[&a], pm_neg, kb, s)? => {
                        continue;
                    }
                    _ => {}
                }
            }
            root[1] = not_d;
            let cap = per_test_limit.map_or(*work, |l| (*work).min(l));
            let mut sub_work = cap;
            let ans = run_test_ex(
                kb,
                &root,
                true,
                None,
                skip_abox,
                &mut atoms,
                Some(&mut cache_guard.cache),
                None,
                None,
                &mut sub_work,
                &mut tests,
                s,
            );
            *work = work.saturating_sub(cap - sub_work);
            let ans = ans?;
            let Some(sat) = ans else {
                complete = false;
                node_done = false;
                if !allow_partial_unsat {
                    return Ok(None);
                }
                break;
            };
            if sat {
                if !filter_candidates(&mut open, cursor, |c| atoms.binary_search(&c).is_ok(), s)? {
                    return Ok(None);
                }
            } else {
                out.push(
                    K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                    s,
                )?;
                s.push(&mut proved, d)?;
            }
        }
        if node_done && allow_partial_unsat {
            decisions.push_vec(&mut settled_unsat, x, s)?;
        }
        if !node_done && *work == 0 {
            break;
        }
    }

    // Phase 2: named-individual type obligations.
    if !queries.ind_pairs.is_empty() {
        let mut ind_scratch = Held::new(s.meter);
        let mut ind_open: Vec<Vec<u32>> = Vec::new();
        ind_scratch.reserve_vec(&mut ind_open, kb.individuals.len(), s)?;
        for _ in 0..kb.individuals.len() {
            s.scan_step()?;
            ind_open.push(Vec::new());
        }
        let mut active_inds: Vec<(usize, u32)> = Vec::new();
        let mut total_ind_cands = 0usize;
        for (ind_idx, cand_nodes) in queries.ind_pairs {
            poll(s.limits)?;
            let ind = Individual::Named(individuals[*ind_idx].clone());
            if let Some(&ind_id) = kb.ind_of.get(&ind) {
                let list = &mut ind_open[ind_id as usize];
                let before = list.len();
                for &dn in cand_nodes {
                    s.scan_step()?;
                    let Some(d_cls) = low.node(dn as usize).classes.first() else {
                        continue;
                    };
                    if let Some(&d_atom) = kb.atom_of.get(d_cls) {
                        ind_scratch.push_vec(list, d_atom, s)?;
                    }
                }
                settlement::sort_unique(list, s)?;
                if list.len() > before {
                    total_ind_cands += list.len() - before;
                    if before == 0 {
                        ind_scratch.push_vec(&mut active_inds, (*ind_idx, ind_id), s)?;
                    }
                }
            } else {
                // Individual is absent from `M` (unconstrained in consistent `M`):
                // `M ⊨ D(a)` iff `M ⊨ ⊤ ⊑ D`.
                for &dn in cand_nodes {
                    s.scan_step()?;
                    let Some(d_cls) = low.node(dn as usize).classes.first() else {
                        continue;
                    };
                    if let Some(&d_atom) = kb.atom_of.get(d_cls) {
                        let Some(holds) = entails_top(
                            kb,
                            d_atom,
                            &mut cache_guard.cache,
                            &mut atoms,
                            work,
                            &mut tests,
                        )?
                        else {
                            return Ok(None);
                        };
                        if holds {
                            out.push(K::ClassAssertion(C::Class(d_cls.clone()), ind.clone()), s)?;
                        }
                    }
                }
            }
        }
        // One initial model of `kb` refutes most false individual-type candidates at once.
        if total_ind_cands >= 2 {
            let Some(sat) = run_test(
                kb,
                &[],
                true,
                None,
                &mut atoms,
                Some(&mut cache_guard.cache),
                Some(&mut ind_open),
                work,
                &mut tests,
                s,
            )?
            else {
                return Ok(None);
            };
            if !sat {
                return Ok(None);
            }
        }
        for (ind_idx, ind_id) in active_inds {
            proved.clear();
            let ind = Individual::Named(individuals[ind_idx].clone());
            while let Some(&d) = ind_open[ind_id as usize].first() {
                s.scan_step()?;
                let dn = node_of[d as usize];
                let follows = s.scan_any(&proved, |&p| {
                    let pn = node_of[p as usize];
                    Ok(pn != u32::MAX && dn != u32::MAX && pn != rows.bottom && rows.has(pn, dn))
                })?;
                if follows {
                    ind_open[ind_id as usize].remove(0);
                    continue;
                }
                let not_d = kb.intern(Con::Not(d), s)?;
                let Some(sat) = run_test(
                    kb,
                    &[],
                    false,
                    Some((ind_id, not_d)),
                    &mut atoms,
                    Some(&mut cache_guard.cache),
                    Some(&mut ind_open),
                    work,
                    &mut tests,
                    s,
                )?
                else {
                    return Ok(None);
                };
                if sat {
                    if !filter_candidates(&mut ind_open[ind_id as usize], 0, |c| c != d, s)? {
                        return Ok(None);
                    }
                } else {
                    out.push(
                        K::ClassAssertion(C::Class(kb.atoms[d as usize].clone()), ind.clone()),
                        s,
                    )?;
                    s.push(&mut proved, d)?;
                    ind_open[ind_id as usize].remove(0);
                }
            }
        }
    }

    // Phase 3: `owl:Thing` and open satisfiable class subsumption obligations.
    if cache_guard.cache.labels.is_empty()
        && !kb.individuals.is_empty()
        && !skip_abox
        && queries.class_pairs.len() >= 4
    {
        let Some(sat) = run_test(
            kb,
            &[],
            true,
            None,
            &mut atoms,
            Some(&mut cache_guard.cache),
            None,
            work,
            &mut tests,
            s,
        )?
        else {
            return Ok(None);
        };
        if !sat {
            return Ok(None);
        }
    }
    let top_iter = (!queries.top_candidates.is_empty())
        .then_some((None, queries.top_candidates))
        .into_iter();
    let class_iter = queries
        .class_pairs
        .iter()
        .map(|(x, cands)| (Some(*x), cands.as_slice()));
    for (subj_opt, cands) in top_iter.chain(class_iter) {
        #[cfg(test)]
        tests::BATCH_STAGE.set("class pair");
        poll(s.limits)?;
        if *work == 0 {
            complete = false;
            if !allow_partial {
                return Ok(None);
            }
            break;
        }
        if let Some(x) = subj_opt
            && s.scan_any(&proved_unsat, |&u| Ok(rows.has(x, u)))?
        {
            if allow_partial {
                for &dn in cands {
                    s.scan_step()?;
                    decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
                }
            }
            continue;
        }
        let (me, mine, below) = match subj_opt {
            None => (None, rows.top, thing()),
            Some(x) => {
                let Some(c_cls) = low.node(x as usize).classes.first() else {
                    continue;
                };
                let Some(&a) = kb.atom_of.get(c_cls) else {
                    // Subject `C` is absent from `M`: `M ⊨ C ⊑ D` iff `M ⊨ ⊤ ⊑ D`.
                    for &dn in cands {
                        s.scan_step()?;
                        let Some(d_cls) = low.node(dn as usize).classes.first() else {
                            continue;
                        };
                        if let Some(&d_atom) = kb.atom_of.get(d_cls) {
                            let Some(holds) = entails_top(
                                kb,
                                d_atom,
                                &mut cache_guard.cache,
                                &mut atoms,
                                work,
                                &mut tests,
                            )?
                            else {
                                complete = false;
                                if !allow_partial {
                                    return Ok(None);
                                }
                                if *work == 0 {
                                    break;
                                }
                                continue;
                            };
                            if holds {
                                out.push(
                                    K::SubClassOf(C::Class(c_cls.clone()), C::Class(d_cls.clone())),
                                    s,
                                )?;
                            }
                        }
                        if allow_partial {
                            decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
                        }
                    }
                    continue;
                };
                (Some(a), x, C::Class(c_cls.clone()))
            }
        };
        let mut root = [0u32; 2];
        let base_len = usize::from(me.is_some());
        if let Some(a) = me {
            root[0] = kb.intern(Con::Atom(a), s)?;
        }
        open.clear();
        let mut missing_target_dns: Vec<u32> = Vec::new();
        let mut missing = Held::new(s.meter);
        for &dn in cands {
            s.scan_step()?;
            if rows.has(mine, dn) {
                if allow_partial && let Some(x) = subj_opt {
                    decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
                }
                continue;
            }
            let Some(d_cls) = low.node(dn as usize).classes.first() else {
                continue;
            };
            match kb.atom_of.get(d_cls) {
                Some(&d_atom) if Some(d_atom) != me => s.push(&mut open, d_atom)?,
                Some(_) => {
                    if allow_partial && let Some(x) = subj_opt {
                        decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
                    }
                }
                None => missing.push_vec(&mut missing_target_dns, dn, s)?,
            }
        }
        let has_missing_target = !missing_target_dns.is_empty();
        settlement::sort_unique(&mut open, s)?;
        let mut seen_subj_sat = false;
        for label in cache_guard.cache.evidence(me) {
            s.scan_step()?;
            seen_subj_sat = true;
            // Record exactly the candidates removed by this model in the
            // same pass. A refutation settles the pair without emitting an axiom.
            if ScanStop::finish(retain_scanned(
                &mut open,
                0,
                |&d| {
                    if label.binary_search(&d).is_ok() {
                        return Ok(true);
                    }
                    if allow_partial && let Some(x) = subj_opt {
                        let dn = node_of[d as usize];
                        if dn != u32::MAX {
                            decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
                        }
                    }
                    Ok(false)
                },
                s,
            ))?
            .is_none()
            {
                return Ok(None);
            }
            if open.is_empty() {
                break;
            }
        }
        if seen_subj_sat
            && allow_partial
            && let Some(x) = subj_opt
        {
            for &dn in &missing_target_dns {
                s.scan_step()?;
                decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
            }
        }
        // If any candidate target is absent from `M` (and subject is a named class not yet
        // witnessed satisfiable), `C ⊑ D` holds iff `C ⊑ ⊥`; test `C` once to settle all
        // missing targets simultaneously.
        if (has_missing_target && me.is_some() && !seen_subj_sat) || open.len() >= 2 {
            let mut pm_slot = None;
            let pre = run_test_ex(
                kb,
                &root[..base_len],
                true,
                None,
                skip_abox,
                &mut atoms,
                Some(&mut cache_guard.cache),
                None,
                (use_pseudo && me.is_some()).then_some(&mut pm_slot),
                work,
                &mut tests,
                s,
            )?;
            match pre {
                Some(false) => {
                    if let Some(x) = subj_opt {
                        out.push(K::SubClassOf(below.clone(), nothing()), s)?;
                        decisions.push_vec(&mut proved_unsat, x, s)?;
                        if allow_partial {
                            for &dn in cands {
                                s.scan_step()?;
                                decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
                            }
                        }
                        continue;
                    }
                    return Ok(None);
                }
                Some(true) => {
                    if let (Some(a), Some(pm)) = (me, pm_slot) {
                        pseudo.insert_pos(a, pm, s)?;
                    }
                    if allow_partial && let Some(x) = subj_opt {
                        if !seen_subj_sat {
                            for &dn in &missing_target_dns {
                                s.scan_step()?;
                                decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
                            }
                        }
                        for &d in &open {
                            s.scan_step()?;
                            if atoms.binary_search(&d).is_err() {
                                let dn = node_of[d as usize];
                                if dn != u32::MAX {
                                    decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
                                }
                            }
                        }
                    }
                    if !filter_candidates(&mut open, 0, |d| atoms.binary_search(&d).is_ok(), s)? {
                        return Ok(None);
                    }
                }
                None => {
                    if !allow_partial {
                        return Ok(None);
                    }
                    if has_missing_target && !seen_subj_sat {
                        complete = false;
                    }
                    if *work == 0 {
                        complete = false;
                        break;
                    }
                    // Fall through to test individual `C ⊓ ¬D` obligations directly so
                    // entailed pairs that clash quickly are still settled even when `C`
                    // alone hits the per-test model cap.
                }
            }
        }
        proved.clear();
        let mut cursor = 0;
        while let Some(&d) = open.get(cursor) {
            cursor += 1;
            s.scan_step()?;
            if *work == 0 {
                complete = false;
                if !allow_partial {
                    return Ok(None);
                }
                break;
            }
            let dn = node_of[d as usize];
            let follows = s.scan_any(&proved, |&p| {
                let pn = node_of[p as usize];
                Ok(pn != u32::MAX && dn != u32::MAX && pn != rows.bottom && rows.has(pn, dn))
            })?;
            if follows {
                if allow_partial
                    && let Some(x) = subj_opt
                    && dn != u32::MAX
                {
                    decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
                }
                continue;
            }
            let not_d = kb.intern(Con::Not(d), s)?;
            if use_pseudo
                && let Some(a) = me
                && let Some(pm_pos) = pseudo.pos.get(&a)
                && !pm_pos.child_sensitive
            {
                if !pseudo.neg.contains_key(&d) {
                    let mut neg_pm = None;
                    if let Some(neg_sat) = run_test_ex(
                        kb,
                        &[not_d],
                        true,
                        None,
                        true,
                        &mut atoms,
                        Some(&mut cache_guard.cache),
                        None,
                        Some(&mut neg_pm),
                        work,
                        &mut tests,
                        s,
                    )? {
                        pseudo.insert_neg(d, neg_sat, neg_pm, s)?;
                    }
                }
                match pseudo.neg.get(&d) {
                    Some(None) => {
                        out.push(
                            K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                            s,
                        )?;
                        s.push(&mut proved, d)?;
                        if allow_partial
                            && let Some(x) = subj_opt
                            && dn != u32::MAX
                        {
                            decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
                        }
                        continue;
                    }
                    Some(Some(pm_neg)) if pseudo_mergeable(&pseudo.pos[&a], pm_neg, kb, s)? => {
                        if allow_partial
                            && let Some(x) = subj_opt
                            && dn != u32::MAX
                        {
                            decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            root[base_len] = not_d;
            let Some(sat) = run_test_ex(
                kb,
                &root[..=base_len],
                true,
                None,
                skip_abox,
                &mut atoms,
                Some(&mut cache_guard.cache),
                None,
                None,
                work,
                &mut tests,
                s,
            )?
            else {
                complete = false;
                if !allow_partial {
                    return Ok(None);
                }
                if *work == 0 {
                    break;
                }
                continue;
            };
            if sat {
                if allow_partial && let Some(x) = subj_opt {
                    if dn != u32::MAX {
                        decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
                    }
                    for &c in &open[cursor..] {
                        s.scan_step()?;
                        if atoms.binary_search(&c).is_err() {
                            let cn = node_of[c as usize];
                            if cn != u32::MAX {
                                decisions.push_vec(&mut settled_class_pairs, (x, cn), s)?;
                            }
                        }
                    }
                }
                if !filter_candidates(&mut open, cursor, |c| atoms.binary_search(&c).is_ok(), s)? {
                    return Ok(None);
                }
            } else {
                out.push(
                    K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                    s,
                )?;
                s.push(&mut proved, d)?;
                if allow_partial
                    && let Some(x) = subj_opt
                    && dn != u32::MAX
                {
                    decisions.push_vec(&mut settled_class_pairs, (x, dn), s)?;
                }
            }
        }
    }
    if !complete
        && settled_unsat.is_empty()
        && settled_class_pairs.is_empty()
        && out.axioms.is_empty()
        && proved_unsat.is_empty()
    {
        return Ok(None);
    }
    Ok(Some(BatchResult {
        decisions,
        proved: out,
        sat_unsat_open,
        proved_unsat,
        settled_unsat,
        settled_class_pairs,
        complete,
        tests,
    }))
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn settle_with_mode(
    module: &[&K],
    seed: &[&Class],
    top: bool,
    low: &Taxonomy,
    rows: &Closure,
    candidates: Option<&[Option<Vec<u32>>]>,
    mode: CountedMode,
    s: &Scratch<'_>,
) -> Result<Option<(Vec<K>, usize)>, Error> {
    let mark = s.meter.mark();
    let Some(mut kb) = Kb::read_with_mode(module, mode, s)? else {
        debug_assert_eq!(s.meter.mark(), mark);
        return Ok(None);
    };
    let found = rows_of(&mut kb, seed, top, low, rows, candidates, s);
    kb.free(s);
    match &found {
        Ok(Some((out, _))) => {
            debug_assert_eq!(
                s.meter.mark(),
                mark.saturating_add(vec_bytes(out))
                    .saturating_add(heap(out))
            );
        }
        Ok(None) | Err(_) => {
            debug_assert_eq!(s.meter.mark(), mark);
        }
    }
    found
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn settle_full_with_mode(
    ontology: &[&K],
    low: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    low_types: &[u64],
    cap_extras: Option<&[Option<Vec<u32>>]>,
    cap_extra_types: Option<&[u64]>,
    mode: CountedMode,
    s: &Scratch<'_>,
) -> Result<Option<FullAnswer>, Error> {
    let mark = s.meter.mark();
    let Some(mut kb) = Kb::read_with_mode(ontology, mode, s)? else {
        debug_assert_eq!(s.meter.mark(), mark);
        return Ok(None);
    };
    let found = full_of(
        &mut kb,
        ontology,
        low,
        rows,
        individuals,
        low_types,
        cap_extras,
        cap_extra_types,
        &mut { WORK },
        None,
        s,
    );
    kb.free(s);
    match &found {
        Ok(Some(FullAnswer::Consistent(out, _))) => {
            debug_assert_eq!(
                s.meter.mark(),
                mark.saturating_add(vec_bytes(out))
                    .saturating_add(heap(out))
            );
        }
        Ok(Some(FullAnswer::Inconsistent(_))) | Ok(None) | Err(_) => {
            debug_assert_eq!(s.meter.mark(), mark);
        }
    }
    found
}

#[cfg(test)]
pub(super) mod controls;
#[cfg(test)]
mod counted_tests;
#[cfg(test)]
mod tests;
mod validation;
#[cfg(test)]
mod verification_tests;
