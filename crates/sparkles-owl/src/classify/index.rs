//! The indexed form of an EL ontology: interned class expressions, the rules that each
//! expression triggers when a context derives it, and the role table.
//!
//! Class expressions are interned once as [`Node`]s and named by an [`Ex`]. An
//! intersection is binary, nested in the order of its operands' ids, as in ELK
//! (Kazakov, Krötzsch and Simančík, JAR 2014, §4). The [`Index`] keeps, for each
//! expression, its told superexpressions, the negative intersections it is an operand of,
//! the negative existential restrictions it is the filler of and the disjointness axioms
//! it is a member of. The index is rebuilt from the ontology's axioms on each run, which is
//! linear in their number, while the interner keeps its ids across runs so that an
//! incremental run can keep the contexts it does not touch.

use super::data::{DataVal, Ranges};
use super::dtcheck::atoms::{DtKey, DtRun, DtTable};
use super::dtcheck::range::{Ranges as DtRanges, Rid};
use crate::model::*;
use crate::vocab;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) mod horn_base;
mod patch;
pub(super) use patch::{AdditiveDelta, Edit, Miss, Patched};
#[cfg(test)]
pub(super) use patch::{
    CHECK_CHANGED, COUNTS_BUILD_REFUSALS, PATCH_ADMITTED, PATCH_BUDGET_REFUSALS, PATCH_MISS,
    PATCH_POLLS, PATCH_REFUSE, PREFLIGHT_POLLS, REREAD_POLLS, REREAD_REFUSE,
};

/// An interned class expression.
pub type Ex = u32;

/// The bytes that [`Interner::core_bytes`] counts for each slot of the node table, with
/// its entry in the map.
pub const NODE_BYTES: usize = 40;

/// An interned role: an object property, a data property or a role the chain
/// normalization introduces.
pub type Role = u32;

pub const TOP: Ex = 0;
pub const BOTTOM: Ex = 1;
/// No expression, in the tables of expressions by class and by individual.
const NO_EX: Ex = Ex::MAX;

/// One interned class expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Node {
    Top,
    Bottom,
    /// a named class, by its index in [`Interner::classes`]
    Class(u32),
    /// `ObjectOneOf(a)`, by the individual's index
    Nominal(u32),
    Conj(Ex, Ex),
    Exist(Role, Ex),
    SelfLoop(Role),
    /// `DataSomeValuesFrom(d E)`, by the data role and the index of the data range in
    /// [`Interner::vals`]. A data value has no successors, so it needs no context: the
    /// index gives a positive restriction its consequences as told subsumers.
    DataSome(Role, u32),
    /// a data restriction over a property of a checker component, by its index in the
    /// atoms of [`Interner::dt`] (F24, "The datatype checker")
    DtAtom(u32),
    /// a told subsumer of the checker's body atoms, by its expression, which the index
    /// tells the subsumer so that a context re-evaluates the atoms' components when it
    /// gains the subsumer
    DtFire(Ex),
    /// Only in the interner of a chunk of a parallel normalization: an intersection, by
    /// its index in [`Interner::ands`]. Its binary form depends on the order of the
    /// operands' ids, so it waits for the ids of the merged interner.
    And(u32),
    /// `ObjectAllValuesFrom(r F)` in a positive position, which only the Horn rules
    /// (roadmap item 603) read
    Forall(Role, Ex),
    /// `ObjectMaxCardinality(1 r F)` in a positive position, with F's negative form
    AtMost1(Role, Ex),
    /// a class that the Horn normalization introduces, which no axiom names
    Fresh(u32),
}

/// Entities named by an IRI, which a [`Names`] table keys by the IRI.
pub trait Named: Clone + Eq {
    fn name(&self) -> &str;
}

impl Named for Class {
    fn name(&self) -> &str {
        self.as_str()
    }
}

impl Named for NamedIndividual {
    fn name(&self) -> &str {
        self.as_str()
    }
}

/// The hash of an IRI that [`Names`] keys by.
#[inline]
pub fn name_hash(s: &str) -> u64 {
    use std::hash::BuildHasher;
    rustc_hash::FxBuildHasher.hash_one(s)
}

/// Named entities numbered in the order they are added, each held once, with the hash
/// of each IRI kept beside it, so that a table grows without hashing an IRI again and a
/// merge can look up an IRI that a chunk hashed.
#[derive(Clone, Debug)]
pub struct Names<T> {
    /// Only normalized prefixes use shared storage. The referenced table
    /// is always a leaf. Ordinary interners own their vectors directly.
    base: Option<std::sync::Arc<Names<T>>>,
    items: Vec<T>,
    hashes: Vec<u64>,
    table: hashbrown::HashTable<u32>,
    /// the bytes of the IRIs, each counted with a pointer and a length
    name_bytes: usize,
}

impl<T> Default for Names<T> {
    fn default() -> Names<T> {
        Names {
            base: None,
            items: Vec::new(),
            hashes: Vec::new(),
            table: hashbrown::HashTable::new(),
            name_bytes: 0,
        }
    }
}

impl<T> Names<T> {
    fn storage(&self) -> &Self {
        self.base.as_deref().unwrap_or(self)
    }

    fn freeze(&mut self) {
        if self.base.is_none() && !self.items.is_empty() {
            let table = std::mem::take(self);
            self.base = Some(std::sync::Arc::new(table));
        }
    }

    const HEADER: usize = size_of::<Self>() + 2 * size_of::<usize>();
}

impl<T> std::ops::Deref for Names<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.storage().items
    }
}

impl<T: Named> Names<T> {
    /// The installation reserved a complete private copy. Keep the
    /// capacities used by the preflight for an insertion that detaches.
    fn detach(&mut self) {
        if let Some(base) = self.base.take() {
            debug_assert!(base.base.is_none());
            self.items = Vec::with_capacity(base.items.capacity());
            self.items.extend_from_slice(&base.items);
            self.hashes = Vec::with_capacity(base.hashes.capacity());
            self.hashes.extend_from_slice(&base.hashes);
            self.table = base.table.clone();
            self.name_bytes = base.name_bytes;
        }
    }

    pub fn get(&self, x: &T) -> Option<u32> {
        self.get_iri(x.name())
    }

    pub fn get_iri(&self, iri: &str) -> Option<u32> {
        let data = self.storage();
        let h = name_hash(iri);
        data.table
            .find(h, |&i| data.items[i as usize].name() == iri)
            .copied()
    }

    /// The id of an entity, which is added when it is new.
    pub fn id(&mut self, x: &T) -> u32 {
        let h = name_hash(x.name());
        match self.find(h, x) {
            Ok(id) => id,
            Err(()) => self.push(h, x.clone()),
        }
    }

    /// The id of an entity whose hash the caller has, which moves in when it is new.
    #[inline]
    fn id_hashed(&mut self, h: u64, x: T) -> u32 {
        match self.find(h, &x) {
            Ok(id) => id,
            Err(()) => self.push(h, x),
        }
    }

    #[inline]
    fn find(&self, h: u64, x: &T) -> Result<u32, ()> {
        let data = self.storage();
        data.table
            .find(h, |&i| data.items[i as usize].name() == x.name())
            .copied()
            .ok_or(())
    }

    #[inline]
    fn push(&mut self, h: u64, x: T) -> u32 {
        self.detach();
        let id = self.items.len() as u32;
        let hashes = &self.hashes;
        self.table.insert_unique(h, id, |&i| hashes[i as usize]);
        self.name_bytes += x.name().len() + 16;
        self.items.push(x);
        self.hashes.push(h);
        id
    }

    /// Peak additional storage for [`Names::id`] on an entity that the table does not
    /// hold: the new buffers of the two vectors and of the table when they are full,
    /// which live beside the old ones while their entries move, and the name.
    fn push_growth(&self, x: &T) -> Option<usize> {
        let data = self.storage();
        use super::dl_clause::{next_hash_table_bytes, vec_grow_bound};
        let table = if data.table.len() == data.table.capacity() {
            next_hash_table_bytes(data.table.capacity(), std::mem::size_of::<u32>())?
        } else {
            0
        };
        vec_grow_bound(&data.items)?
            .checked_add(vec_grow_bound(&data.hashes)?)?
            .checked_add(table)?
            .checked_add(x.name().len())?
            .checked_add(16)
    }

    /// The bytes of the IRIs, each counted with a pointer and a length.
    pub fn name_bytes(&self) -> usize {
        let data = self.storage();
        data.name_bytes
    }

    /// The bytes the table takes beyond the entities, roughly.
    pub fn bytes(&self) -> usize {
        let data = self.storage();
        data.items.capacity() * std::mem::size_of::<T>()
            + data.hashes.capacity() * 8
            + data.table.capacity() * 5
            + usize::from(self.base.is_some()) * Self::HEADER
    }

    /// Logical input-size measure of the table, independent of allocator capacities.
    pub fn logical_bytes(&self) -> usize {
        let data = self.storage();
        data.items.len() * (std::mem::size_of::<T>() + 8 + 5)
    }

    /// Exact retained heap bytes of this table, including the hashbrown bucket allocation.
    #[cfg(test)]
    pub fn exact_bytes(&self) -> usize {
        let data = self.storage();
        data.items
            .capacity()
            .saturating_mul(std::mem::size_of::<T>())
            .saturating_add(
                data.hashes
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u64>()),
            )
            .saturating_add(super::dl_clause::hash_table_bytes(
                data.table.capacity(),
                std::mem::size_of::<u32>(),
            ))
            .saturating_add(data.name_bytes)
            + usize::from(self.base.is_some()) * Self::HEADER
    }

    /// Takes the entities and their hashes out, leaving the table empty.
    pub fn take(&mut self) -> (Vec<T>, Vec<u64>) {
        self.detach();
        self.table.clear();
        self.name_bytes = 0;
        (
            std::mem::take(&mut self.items),
            std::mem::take(&mut self.hashes),
        )
    }

    /// Adds the names of chunks, each a list of distinct names with their hashes, in
    /// order, and answers each chunk's ids, which are those that adding the names one
    /// at a time would give. `poll` is called every [`POLL_MERGE`] names and stops the
    /// merge with its error.
    pub fn merge_chunks<E>(
        &mut self,
        chunks: Vec<(Vec<T>, Vec<u64>)>,
        poll: &mut dyn FnMut() -> Result<(), E>,
    ) -> Result<Vec<Vec<u32>>, E> {
        self.detach();
        let n: usize = chunks.iter().map(|(xs, _)| xs.len()).sum();
        let hashes = &self.hashes;
        self.table.reserve(n, |&i| hashes[i as usize]);
        self.items.reserve(n);
        self.hashes.reserve(n);
        let mut done = 0usize;
        let mut out = Vec::with_capacity(chunks.len());
        for (xs, hs) in chunks {
            let mut ids = Vec::with_capacity(xs.len());
            for (x, h) in xs.into_iter().zip(hs) {
                done += 1;
                if done.is_multiple_of(POLL_MERGE) {
                    poll()?;
                }
                ids.push(self.id_hashed(h, x));
            }
            out.push(ids);
        }
        Ok(out)
    }
}

/// A chunk's expressions and roles by their ids in the merged interner.
pub type Mapped = (Vec<Ex>, Vec<Role>);

/// The names and expressions a merge of chunks takes between two calls of its poll.
pub const POLL_MERGE: usize = if cfg!(test) { 64 } else { 65_536 };

/// The hash of a role's name that [`Interner`] keys by, which [`object_hash`] gives an
/// object property from its IRI alone.
fn role_hash(r: &RoleName) -> u64 {
    use std::hash::BuildHasher;
    let fx = rustc_hash::FxBuildHasher;
    match r {
        RoleName::Object(p) => object_hash(p.as_str()),
        RoleName::Data(p) => fx.hash_one((1u8, p.as_str())),
        RoleName::Fresh(n) => fx.hash_one((2u8, *n)),
        RoleName::Inverse(p) => inverse_hash(p.as_str()),
    }
}

#[inline]
fn inverse_hash(iri: &str) -> u64 {
    use std::hash::BuildHasher;
    rustc_hash::FxBuildHasher.hash_one((3u8, iri))
}

#[inline]
fn object_hash(iri: &str) -> u64 {
    use std::hash::BuildHasher;
    rustc_hash::FxBuildHasher.hash_one((0u8, iri))
}

/// The name of a role.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RoleName {
    Object(ObjectProperty),
    Data(DataProperty),
    /// a role the binarization of a property chain introduces
    Fresh(u32),
    /// the inverse of an object property, which only a run with the Horn rules has
    Inverse(ObjectProperty),
}

/// The interned expressions and the names they use. Ids are never reused, so an
/// incremental run can keep contexts by id.
#[derive(Default)]
pub struct Interner {
    /// Lists can survive an index patch or rebuild in retained contexts. Count
    /// each allocation once for as long as any index or context still reads it.
    shared_props: Option<Arc<AtomicUsize>>,
    pub nodes: Vec<Node>,
    /// The compound expressions and any nominals outside the dense prefix.
    map: FxHashMap<Node, Ex>,
    /// The expression of each class by id, [`NO_EX`] before it has one.
    class_nodes: Vec<Ex>,
    /// Consecutive individual ids with expressions, starting at zero. The first
    /// gap freezes this prefix so that filling the gap later cannot give a
    /// nominal already in `map` a second expression.
    individual_nodes: Vec<Ex>,
    has_mapped_nominals: bool,
    pub classes: Names<Class>,
    /// for each class, whether the run's normalization met it, which makes it a class of
    /// the signature
    pub met: Vec<bool>,
    pub individuals: Names<NamedIndividual>,
    /// for each individual, whether the run's normalization met it
    pub met_individuals: Vec<bool>,
    /// the data ranges, as lattice elements
    pub vals: Vec<DataVal>,
    val_ids: FxHashMap<DataVal, u32>,
    /// Actual opaque-array capacities owned by both vals and the map's keys.
    val_opaque_bytes: usize,
    /// the opaque data atoms and the datatype definitions of the run
    pub ranges: Ranges,
    /// the checker's data atoms, kept across runs like [`Interner::vals`]
    pub dt: DtTable,
    /// the run's checker components and definitions, while it normalizes, when one
    /// component is the checker's
    pub dt_run: Option<Box<DtRun>>,
    pub roles: Vec<RoleName>,
    /// the id of each name in [`Interner::roles`], by [`role_hash`], so that an object
    /// property is looked up without a copy of its IRI
    role_ids: hashbrown::HashTable<Role>,
    /// owned heap IRI bytes across `RoleName::Object`, `RoleName::Data`, and `RoleName::Inverse`
    role_name_bytes: usize,
    fresh: u32,
    /// the fresh classes of the Horn normalization
    fresh_classes: u32,
    /// the fresh classes each scope made, in the order it asked for them, with the run
    /// that last opened the scope, so that a later run over the same interner gives the
    /// scope the same classes (roadmap item 753)
    scopes: FxHashMap<Scope, (Vec<u32>, u32)>,
    /// the scope open now, with the number of fresh classes it has asked for
    scope: Option<(Scope, usize)>,
    /// the number of the run, which [`Interner::begin_run`] advances
    run: u32,
    /// the number of each axiom outside OWL 2 EL that a normalization opened a scope
    /// for, with the run that last did, an owned copy of those axioms
    scope_axioms: FxHashMap<AxiomKind, (u32, u32)>,
    next_scope_axiom: u32,
    /// the estimated bytes of [`Interner::scope_axioms`] and [`Interner::scopes`]
    scope_bytes: usize,
    /// the fresh role of each chain prefix, so that a later run over the same interner
    /// gives the prefix the same role
    prefix_roles: FxHashMap<(Role, Role), Role>,
    /// the universals that the unfolding of a universal by an automaton made
    /// ([`Interner::made_universal`]) and no normalization has named since, which a
    /// later run over the same interner does not unfold again
    made_universals: FxHashSet<Ex>,
    /// whether the last build of an index over this interner kept a directory of guarded
    /// rows ([`super::dl_absorb::GuardIx`]), which a run that then stops on memory reads to
    /// start again with the plain postings
    pub(super) guards_built: bool,
    /// whether this is the interner of a chunk of a parallel normalization, which keeps
    /// intersections whole as [`Node::And`]
    chunk: bool,
    /// a chunk's intersections: the operands, and whether it is the binary intersection
    /// of [`Interner::conj`] rather than that of a class expression
    pub ands: Vec<(Vec<Ex>, bool)>,
    and_ids: FxHashMap<(Vec<Ex>, bool), u32>,
    /// the operands of [`Interner::ands`], counted twice, once for the table's key
    and_ops: usize,
    /// Optional canonical individual map shared across the main interner and parallel
    /// chunk interners via `Arc` (item 1061 phase 2 constant merging).
    pub canon: Option<std::sync::Arc<CanonMap>>,
}

/// Exact heap allocation size of an `Arc<T>`'s `ArcInner<T>` control block and payload,
/// accounting for both atomic reference counts and target alignment.
pub fn arc_payload_bytes<T>() -> Option<usize> {
    let header = std::alloc::Layout::array::<std::sync::atomic::AtomicUsize>(2).ok()?;
    let (layout, _) = header.extend(std::alloc::Layout::new::<T>()).ok()?;
    Some(layout.pad_to_align().size())
}

/// Clones `n` into a fresh `NamedIndividual` whose backing `String` has exact capacity
/// equal to its byte length.
pub fn exact_individual(n: &NamedIndividual) -> NamedIndividual {
    NamedIndividual::new(n.as_str().to_owned())
}

/// Immutable canonical individual map shared across the main `Interner` and parallel
/// chunk interners via `Arc`, carrying exact retained and logical byte sizes for
/// Item 1291 memory accounting. Each representative string is stored once in `reps`.
pub struct CanonMap {
    reps: Vec<NamedIndividual>,
    map: FxHashMap<NamedIndividual, u32>,
    generated_hub: Option<NamedIndividual>,
    owned_bytes: usize,
    logical_bytes: usize,
}

impl CanonMap {
    #[cfg(test)]
    pub fn new_from_parts(
        reps: Vec<NamedIndividual>,
        map: FxHashMap<NamedIndividual, u32>,
        generated_hub: Option<NamedIndividual>,
        owned_bytes: usize,
        logical_bytes: usize,
    ) -> Self {
        Self {
            reps,
            map,
            generated_hub,
            owned_bytes,
            logical_bytes,
        }
    }

    #[inline]
    pub fn generated_hub(&self) -> Option<&NamedIndividual> {
        self.generated_hub.as_ref()
    }

    #[inline]
    pub fn get(&self, i: &NamedIndividual) -> Option<&NamedIndividual> {
        self.map.get(i).map(|&r| &self.reps[r as usize])
    }

    #[inline]
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&NamedIndividual, &NamedIndividual)> + '_ {
        self.map.iter().map(|(k, &r)| (k, &self.reps[r as usize]))
    }

    #[inline]
    pub fn owned_bytes(&self) -> usize {
        self.owned_bytes
    }

    #[inline]
    pub fn logical_bytes(&self) -> usize {
        self.logical_bytes
    }
}

/// What a run of fresh classes is made for, which names them across the runs over one
/// interner (roadmap item 753).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// the Horn normalization of an axiom outside OWL 2 EL, by [`Interner::scope_axiom`]
    Horn(u32),
    /// the automaton states that the Horn rules unfold a universal or a negative
    /// existential restriction into, by that expression
    Unfold(Ex),
    /// Tier D's normalization of an axiom outside OWL 2 EL, by
    /// [`Interner::scope_axiom`]
    Dl(u32),
    /// the automaton states that Tier D's normalization unfolds a universal or a
    /// negative existential restriction into, by that expression
    DlUnfold(Ex),
    /// the hypothetical successor of an existential restriction, by its expression
    Hyp(Ex),
    /// private atomic class marker `M` for a negative (body) existential `e = ∃r.F`
    /// (`∃r.F ⊑ M`), keyed by `e`
    BodyExist(Ex),
    /// the shared prefix states of a per-label uncovered range automaton for role `r`
    RangeAuto(Role),
}

/// The estimated bytes of a scope's entry, its classes aside.
const SCOPE_BYTES: usize = 48;

/// The expressions that [`Index::changed`] compares between two polls of its stop.
pub(super) const POLL_CHANGED: usize = 4096;

/// Whether two lists differ, compared [`POLL_CHANGED`] entries at a time with `poll`
/// asked between two parts, so that one long list does not stretch the time between
/// two asks of [`Index::changed_with_dt`] (roadmap item 954).
fn differ_polled<T: PartialEq, E>(
    x: &[T],
    y: &[T],
    poll: &impl Fn() -> Result<(), E>,
) -> Result<bool, E> {
    if x.len() != y.len() {
        return Ok(true);
    }
    for (i, (x, y)) in x
        .chunks(POLL_CHANGED)
        .zip(y.chunks(POLL_CHANGED))
        .enumerate()
    {
        if i > 0 {
            poll()?;
        }
        if x != y {
            return Ok(true);
        }
    }
    Ok(false)
}

#[inline]
pub(super) fn tick_changed(ticks: &mut usize, stop: &dyn Fn() -> bool) -> bool {
    *ticks += 1;
    if *ticks >= POLL_CHANGED {
        *ticks = 0;
        stop()
    } else {
        false
    }
}

pub(super) fn slice_eq_poll<T: PartialEq>(
    a: &[T],
    b: &[T],
    ticks: &mut usize,
    stop: &dyn Fn() -> bool,
) -> Option<bool> {
    slice_eq_with_poll(a, b, ticks, &|| if stop() { Err(()) } else { Ok(()) }).ok()
}

pub(super) fn slice_eq_with_poll<T: PartialEq, E>(
    a: &[T],
    b: &[T],
    ticks: &mut usize,
    poll: &impl Fn() -> Result<(), E>,
) -> Result<bool, E> {
    if a.len() != b.len() {
        return Ok(false);
    }
    let mut i = 0;
    while i < a.len() {
        let step = POLL_CHANGED.saturating_sub(*ticks).max(1);
        let end = (i + step).min(a.len());
        // Charge the chunk even if it differs near the end.
        let equal = a[i..end] == b[i..end];
        *ticks += end - i;
        i = end;
        if *ticks >= POLL_CHANGED {
            *ticks = 0;
            poll()?;
        }
        if !equal {
            return Ok(false);
        }
    }
    Ok(true)
}

struct ValueInsertionPlan {
    vector_capacity: usize,
    bytes: usize,
}

fn next_value_capacity(len: usize, capacity: usize) -> Option<usize> {
    if len < capacity {
        Some(capacity)
    } else {
        let needed = len.checked_add(1)?;
        Some(capacity.checked_mul(2)?.max(4).max(needed))
    }
}

impl Interner {
    /// Bytes allocated by [`Interner::ensure_top_bottom`] (`nodes` initial capacity 4 × 40).
    pub const EMPTY_INIT_BYTES: usize = 4 * 40;

    pub fn new() -> Interner {
        let mut i = Interner::default();
        i.ensure_top_bottom();
        i
    }

    /// Initialises `Node::Top` and `Node::Bottom` on a zero-allocation default interner.
    pub fn ensure_top_bottom(&mut self) {
        if self.nodes.is_empty() {
            self.node(Node::Top);
            self.node(Node::Bottom);
        }
    }

    /// The interner of a chunk of a parallel normalization, with the datatype
    /// definitions of the run.
    pub fn chunk(definitions: &FxHashMap<Datatype, DataRange>) -> Interner {
        let mut i = Interner::new();
        i.chunk = true;
        i.ranges.definitions = definitions.clone();
        i
    }

    /// Retained inline data containers and their independently owned opaque arrays.
    pub fn data_bytes(&self) -> usize {
        self.checked_data_bytes().unwrap_or(usize::MAX)
    }

    /// Logical data-value storage estimate, independent of allocator capacities.
    pub fn logical_data_bytes(&self) -> usize {
        let vector = self
            .vals
            .len()
            .saturating_mul(std::mem::size_of::<DataVal>());
        let table =
            super::saturate::table_bytes(self.val_ids.len(), std::mem::size_of::<(DataVal, u32)>());
        let opaque: usize = self
            .vals
            .iter()
            .map(DataVal::logical_owned_bytes)
            .sum::<usize>()
            .saturating_mul(2);
        vector.saturating_add(table).saturating_add(opaque)
    }

    fn checked_data_bytes(&self) -> Option<usize> {
        let vector = self
            .vals
            .capacity()
            .checked_mul(std::mem::size_of::<DataVal>())?;
        let table = self
            .val_ids
            .capacity()
            .checked_mul(std::mem::size_of::<(DataVal, u32)>().checked_add(1)?)?
            .checked_mul(8)?
            / 7;
        vector
            .checked_add(table)?
            .checked_add(self.val_opaque_bytes)?
            .checked_add(self.dt.bytes())
    }

    /// Exact retained bytes of the shared canonical individual map on the main interner
    /// (`0` on parallel chunk interners that share the same `Arc`).
    pub fn canon_bytes(&self) -> usize {
        if self.chunk {
            0
        } else {
            self.canon.as_ref().map_or(0, |c| c.owned_bytes())
        }
    }

    /// O(1) bytes of the interner excluding [`Interner::dt_run`].
    pub fn core_bytes(&self) -> usize {
        self.data_bytes()
            + self
                .shared_props
                .as_ref()
                .map_or(0, |bytes| bytes.load(Ordering::Relaxed))
            + self.nodes.capacity() * NODE_BYTES
            + self.classes.bytes()
            + self.classes.name_bytes()
            + self.met.capacity()
            + self.class_nodes.capacity() * 4
            + self.individuals.bytes()
            + self.individuals.name_bytes()
            + self.met_individuals.capacity()
            + self.individual_nodes.capacity() * 4
            + self.roles.capacity() * 48
            + self.role_name_bytes
            + self.ands.len() * 80
            + self.and_ops * 4
            + self.scope_bytes()
            + self.prefix_roles.capacity() * 16
    }

    /// Bytes of the immutable `dt_run` tables (`comps` and `defs.map`).
    pub fn dt_run_static_bytes(&self) -> usize {
        self.dt_run.as_ref().map_or(0, |r| r.static_bytes())
    }

    /// Like [`Interner::dt_run_static_bytes`], polling `tick` across component keys,
    /// datatype definitions and definition range nodes.
    pub fn dt_run_static_bytes_poll<E>(
        &self,
        tick: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<usize, E> {
        match &self.dt_run {
            Some(r) => r.static_bytes_poll(tick),
            None => Ok(0),
        }
    }

    /// O(1) bytes of the mutable `dt_run` conversion memo table.
    pub fn dt_run_memo_bytes(&self) -> usize {
        self.dt_run.as_ref().map_or(0, |r| r.memo_bytes())
    }

    /// The bytes the interner takes, roughly: each expression with its entry in the
    /// table, the names with their IRIs, and a chunk's intersections.
    pub fn bytes(&self) -> usize {
        self.bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }

    /// Like [`Interner::bytes`], polling `tick` across any retained `dt_run` component and
    /// definition tables.
    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        Ok(self.core_bytes()
            + self.dt_run.as_ref().map_or(Ok(0), |r| r.bytes_poll(tick))?
            + self.canon_bytes())
    }

    /// Whether a chunk met data ranges or literals, whose ids its merge does not map, so
    /// that the run normalizes on one thread instead.
    pub fn chunk_has_data(&self) -> bool {
        !self.vals.is_empty() || !self.ranges.opaque.is_empty() || !self.dt.is_empty()
    }

    /// An intersection kept whole in a chunk's interner.
    fn and(&mut self, ops: Vec<Ex>, binary: bool) -> Ex {
        let key = (ops, binary);
        let id = match self.and_ids.get(&key) {
            Some(&id) => id,
            None => {
                let id = self.ands.len() as u32;
                self.and_ops += 2 * key.0.len();
                self.ands.push(key.clone());
                self.and_ids.insert(key, id);
                id
            }
        };
        self.node(Node::And(id))
    }

    /// The binary form of the intersection of distinct expressions other than
    /// `owl:Thing` and `owl:Nothing`, nested in the order of their ids.
    fn fold_conj(&mut self, es: &mut [Ex]) -> Ex {
        es.sort_unstable();
        let mut acc = es[0];
        for &e in &es[1..] {
            acc = self.conj(acc, e);
        }
        acc
    }

    /// Takes in the interners of chunks, which normalized consecutive runs of axioms
    /// that follow those this interner has met, and answers the ids here of each
    /// chunk's expressions and roles. Each name and expression gets the id the chunk's
    /// first occurrence would have given it in a normalization on one thread: a chunk
    /// lists them in the order it met them, and those this interner has keep their ids.
    /// `poll` is told the bytes of this interner every [`POLL_MERGE`] names, roles,
    /// expressions and operands, counted over all the chunks, and stops the merge with
    /// its error.
    pub fn merge<E>(
        &mut self,
        mut chunks: Vec<Interner>,
        poll: &mut dyn FnMut(usize) -> Result<(), E>,
    ) -> Result<Vec<Mapped>, E> {
        debug_assert!(chunks.iter().all(|c| !c.chunk_has_data() && c.fresh == 0));
        let before = self.bytes();
        let classes = self.classes.merge_chunks(
            chunks.iter_mut().map(|c| c.classes.take()).collect(),
            &mut || poll(before),
        )?;
        for ids in &classes {
            for &id in ids {
                self.mark_met(id);
            }
        }
        let before = self.bytes();
        let individuals = self.individuals.merge_chunks(
            chunks.iter_mut().map(|c| c.individuals.take()).collect(),
            &mut || poll(before),
        )?;
        for ids in &individuals {
            for &id in ids {
                self.mark_met_individual(id);
            }
        }
        // the work since the last poll, over all the chunks
        let mut work = 0usize;
        let mut out = Vec::with_capacity(chunks.len());
        for ((chunk, classes), individuals) in chunks.into_iter().zip(classes).zip(individuals) {
            let mut roles: Vec<Role> = Vec::with_capacity(chunk.roles.len());
            for r in &chunk.roles {
                work += 1;
                if work >= POLL_MERGE {
                    work = 0;
                    poll(self.bytes())?;
                }
                roles.push(self.role(r.clone()));
            }
            self.map.reserve(chunk.map.len());
            let mut map: Vec<Ex> = Vec::with_capacity(chunk.nodes.len());
            let mut ops: Vec<Ex> = Vec::new();
            for n in &chunk.nodes {
                work += match *n {
                    Node::And(j) => 1 + chunk.ands[j as usize].0.len(),
                    _ => 1,
                };
                if work >= POLL_MERGE {
                    work = 0;
                    poll(self.bytes())?;
                }
                let e = match *n {
                    Node::Top => TOP,
                    Node::Bottom => BOTTOM,
                    Node::Class(k) => self.node(Node::Class(classes[k as usize])),
                    Node::Nominal(k) => self.node(Node::Nominal(individuals[k as usize])),
                    Node::Conj(a, b) => self.conj(map[a as usize], map[b as usize]),
                    Node::Exist(r, f) => self.node(Node::Exist(roles[r as usize], map[f as usize])),
                    Node::SelfLoop(r) => self.node(Node::SelfLoop(roles[r as usize])),
                    Node::DataSome(..) | Node::DtAtom(_) | Node::DtFire(_) => {
                        unreachable!("a chunk with data merges on one thread")
                    }
                    Node::Forall(..) | Node::AtMost1(..) | Node::Fresh(_) => {
                        unreachable!("the Horn normalization runs on the merged interner")
                    }
                    Node::And(j) => {
                        let (xs, binary) = &chunk.ands[j as usize];
                        ops.clear();
                        ops.extend(xs.iter().map(|&x| map[x as usize]));
                        // operands that the chunk kept apart can be one expression here,
                        // and the normalization on one thread takes each once
                        ops.sort_unstable();
                        ops.dedup();
                        match ops.len() {
                            1 => ops[0],
                            _ if *binary => self.conj(ops[0], ops[1]),
                            _ => self.fold_conj(&mut ops),
                        }
                    }
                };
                map.push(e);
            }
            out.push((map, roles));
        }
        poll(self.bytes())?;
        Ok(out)
    }

    /// The bytes that merging this chunk's interner can add to the merged one, roughly:
    /// its own and a binary intersection for each operand of its intersections, twice
    /// over, since the merged interner's lists and tables grow by doubling.
    pub fn merge_bytes(&self) -> usize {
        2 * self.bytes() + self.and_ops * 40
    }

    /// The id of a class, which the run's normalization meets.
    fn class_id(&mut self, c: &Class) -> u32 {
        let id = self.classes.id(c);
        self.mark_met(id);
        id
    }

    #[inline]
    pub(super) fn mark_met(&mut self, id: u32) {
        if self.met.len() <= id as usize {
            self.met.resize(id as usize + 1, false);
        }
        self.met[id as usize] = true;
    }

    #[inline]
    fn mark_met_individual(&mut self, id: u32) {
        if self.met_individuals.len() <= id as usize {
            self.met_individuals.resize(id as usize + 1, false);
        }
        self.met_individuals[id as usize] = true;
    }

    pub(super) fn individual_id(&mut self, i: &NamedIndividual) -> u32 {
        let i = self.canon.as_ref().and_then(|m| m.get(i)).unwrap_or(i);
        let id = self.individuals.id(i);
        self.mark_met_individual(id);
        id
    }

    /// The role of a name, if the interner has it.
    pub fn role_id(&self, name: &RoleName) -> Option<Role> {
        self.role_ids
            .find(role_hash(name), |&id| self.roles[id as usize] == *name)
            .copied()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Peak additional storage to intern a generic node that has no direct ID table.
    pub(super) fn generic_node_growth(&self, node: &Node) -> Option<usize> {
        use super::dl_clause::{next_hash_table_bytes, vec_grow_bound};
        if self.map.contains_key(node) {
            return Some(0);
        }
        let nodes = vec_grow_bound(&self.nodes)?;
        let map = if self.map.len() == self.map.capacity() {
            next_hash_table_bytes(self.map.capacity(), std::mem::size_of::<(Node, Ex)>())?
        } else {
            0
        };
        nodes.checked_add(map)
    }

    /// Peak additional storage (covering both physical reallocation overlap and the
    /// `NODE_BYTES` core-memory model) when inserting one new generic node.
    pub(super) fn new_node_growth(&self) -> Option<usize> {
        use super::dl_clause::{next_hash_table_bytes, next_vec_cap, vec_grow_bound};
        let nodes = if self.nodes.len() == self.nodes.capacity() {
            let phys = vec_grow_bound(&self.nodes)?;
            let next = next_vec_cap(self.nodes.capacity(), std::mem::size_of::<Node>())?;
            let model = next
                .saturating_sub(self.nodes.capacity())
                .checked_mul(NODE_BYTES)?;
            phys.max(model)
        } else {
            0
        };
        let map = if self.map.len() == self.map.capacity() {
            next_hash_table_bytes(self.map.capacity(), std::mem::size_of::<(Node, Ex)>())?
        } else {
            0
        };
        nodes.checked_add(map)
    }

    /// Peak additional storage to intern `node` (0 when already present in `self.map`).
    pub(super) fn node_growth_checked(&self, node: &Node) -> Option<usize> {
        if self.map.contains_key(node) {
            return Some(0);
        }
        self.new_node_growth()
    }

    /// A nominal has a direct slot or can append one without skipping ids.
    fn direct_nominal(&self, id: usize) -> bool {
        id < self.individual_nodes.len()
            || (!self.has_mapped_nominals && id == self.individual_nodes.len())
    }

    /// Peak additional storage for [`Interner::individual`] on `i`, 0 when the interner
    /// holds its nominal: the growth of the individuals' names, of the two tables by
    /// individual id and of the node table. An anonymous individual's name is made for
    /// the lookup and again for the insertion, so it is counted for both.
    pub(super) fn individual_growth(&self, i: &Individual) -> Option<usize> {
        /// The new buffer of a table by id that `resize` grows to hold `id`.
        fn by_id_growth<T>(v: &Vec<T>, id: usize) -> Option<usize> {
            let need = id.checked_add(1)?;
            if need <= v.capacity() {
                return Some(0);
            }
            let size = std::mem::size_of::<T>();
            let least = super::dl_clause::next_vec_cap(v.capacity(), size)?;
            need.max(least).checked_mul(size)
        }
        let (made, transient);
        let named = match i {
            Individual::Named(n) => {
                transient = 0;
                n
            }
            Individual::Anonymous(a) => {
                made = anon_individual(a);
                transient = made.as_str().len().checked_mul(2)?;
                &made
            }
        };
        let named = self
            .canon
            .as_ref()
            .and_then(|m| m.get(named))
            .unwrap_or(named);
        let (id, names) = match self.individuals.get(named) {
            Some(id) => {
                if self.get(&Node::Nominal(id)).is_some() {
                    return Some(transient);
                }
                (id as usize, 0)
            }
            None => (self.individuals.len(), self.individuals.push_growth(named)?),
        };
        // new_node_growth already covers an insertion in the node map.
        let direct = if self.direct_nominal(id) {
            by_id_growth(&self.individual_nodes, id)?
        } else {
            0
        };
        names
            .checked_add(by_id_growth(&self.met_individuals, id)?)?
            .checked_add(direct)?
            .checked_add(self.new_node_growth()?)?
            .checked_add(transient)
    }

    /// Peak additional storage for the next [`Interner::fresh_class`] call, including
    /// active-scope vector growth when the scope allocates a new slot.
    pub(super) fn fresh_class_growth(&self) -> Option<usize> {
        if let Some((scope, at)) = self.scope {
            if let Some(&n) = self.scopes.get(&scope).and_then(|(made, _)| made.get(at)) {
                return self.node_growth_checked(&Node::Fresh(n));
            }
            let made_grow = self
                .scopes
                .get(&scope)
                .map_or(Some(4 * std::mem::size_of::<u32>()), |(made, _)| {
                    super::dl_clause::vec_grow_bound(made)
                })?;
            let scope_grow = made_grow.checked_add(std::mem::size_of::<u32>())?;
            return scope_grow.checked_add(self.new_node_growth()?);
        }
        self.new_node_growth()
    }

    /// Peak additional storage for [`Interner::begin_scope`] on `scope`.
    pub(super) fn begin_scope_growth(&self, scope: Scope) -> Option<usize> {
        use super::dl_clause::next_hash_table_bytes;
        if self.scopes.contains_key(&scope) {
            return Some(0);
        }
        let sc_map = if self.scopes.len() == self.scopes.capacity() {
            next_hash_table_bytes(
                self.scopes.capacity(),
                std::mem::size_of::<(Scope, (Vec<u32>, u32))>(),
            )?
        } else {
            0
        };
        SCOPE_BYTES.checked_add(sc_map)
    }

    /// Peak additional storage for [`Interner::made_universal`] on `(r, x)`.
    pub(super) fn made_universal_growth(&self, r: Role, x: Ex) -> Option<usize> {
        use super::dl_clause::next_hash_table_bytes;
        let node = Node::Forall(r, x);
        if self.map.contains_key(&node) {
            return Some(0);
        }
        let univ_map = if self.made_universals.len() == self.made_universals.capacity() {
            next_hash_table_bytes(self.made_universals.capacity(), std::mem::size_of::<Ex>())?
        } else {
            0
        };
        self.new_node_growth()?.checked_add(univ_map)
    }

    /// Peak additional storage for [`Interner::conj`] on `(a, b)` when `!self.chunk`.
    pub(super) fn conj_growth(&self, a: Ex, b: Ex) -> Option<usize> {
        if a == b {
            return Some(0);
        }
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        self.node_growth_checked(&Node::Conj(lo, hi))
    }

    /// Peak additional storage for [`Interner::class`] on `c`.
    pub(super) fn class_growth(&self, c: &Class) -> Option<usize> {
        fn by_id_growth<T>(v: &Vec<T>, id: usize) -> Option<usize> {
            let need = id.checked_add(1)?;
            if need <= v.capacity() {
                return Some(0);
            }
            let size = std::mem::size_of::<T>();
            let least = super::dl_clause::next_vec_cap(v.capacity(), size)?;
            need.max(least).checked_mul(size)
        }
        match c.as_str() {
            vocab::OWL_THING | vocab::OWL_NOTHING => return Some(0),
            _ => {}
        }
        let (id, names) = match self.classes.get(c) {
            Some(id) => {
                let id = id as usize;
                if self.class_nodes.get(id).is_some_and(|&e| e != NO_EX) {
                    return Some(0);
                }
                (id, 0)
            }
            None => (self.classes.len(), self.classes.push_growth(c)?),
        };
        names
            .checked_add(by_id_growth(&self.met, id)?)?
            .checked_add(by_id_growth(&self.class_nodes, id)?)?
            .checked_add(self.new_node_growth()?)
    }

    /// Peak additional storage for [`Interner::scope_axiom`] and [`Interner::begin_scope`]
    /// on `k` (0 when `k` already owns a scope entry in this interner).
    pub(super) fn scope_axiom_growth(&self, k: &AxiomKind) -> Option<usize> {
        use super::dl_clause::next_hash_table_bytes;
        if self.scope_axioms.contains_key(k) {
            return Some(0);
        }
        let entry = super::held_bytes_of(k)
            .checked_add(16)?
            .checked_add(SCOPE_BYTES)?;
        let ax_map = if self.scope_axioms.len() == self.scope_axioms.capacity() {
            next_hash_table_bytes(
                self.scope_axioms.capacity(),
                std::mem::size_of::<(AxiomKind, (u32, u32))>(),
            )?
        } else {
            0
        };
        let sc_map = if self.scopes.len() == self.scopes.capacity() {
            next_hash_table_bytes(
                self.scopes.capacity(),
                std::mem::size_of::<(Scope, (Vec<u32>, u32))>(),
            )?
        } else {
            0
        };
        entry.checked_add(ax_map)?.checked_add(sc_map)
    }

    /// The bytes of the new buffers that [`Interner::reserve_nodes`] makes for `n` more
    /// nodes, the node table's and its map's, which live beside the old ones while their
    /// entries move, or `None` on overflow.
    pub fn nodes_growth_bytes(&self, n: usize) -> Option<usize> {
        let end = self.nodes.len().checked_add(n)?;
        let table = if end > self.nodes.capacity() {
            end.checked_mul(std::mem::size_of::<Node>())?
        } else {
            0
        };
        let map = super::dl_clause::hash_table_grow_bound(
            self.map.len(),
            self.map.capacity(),
            n,
            std::mem::size_of::<(Node, Ex)>(),
        )?;
        table.checked_add(map)
    }

    /// Makes room for `n` more nodes in the node table and its map, so that interning
    /// them moves neither.
    pub fn reserve_nodes(&mut self, n: usize) {
        self.nodes.reserve_exact(n);
        self.map.reserve(n);
    }

    /// Leaves the node table and its map without spare capacity, so that the next node
    /// grows both.
    #[cfg(test)]
    pub fn shrink_nodes(&mut self) {
        self.nodes.shrink_to_fit();
        self.map.shrink_to_fit();
    }

    // SAFETY: `.text.sparkles_idx` is a valid Linux ELF executable `.text.*` input section.
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_idx"))]
    pub fn node(&mut self, n: Node) -> Ex {
        let slot = match n {
            Node::Class(id) => Some((&mut self.class_nodes, id)),
            Node::Nominal(id) if self.direct_nominal(id as usize) => {
                Some((&mut self.individual_nodes, id))
            }
            Node::Nominal(_) => {
                self.has_mapped_nominals = true;
                None
            }
            _ => None,
        };
        if let Some((by_id, id)) = slot {
            let id = id as usize;
            if by_id.len() <= id {
                by_id.resize(id + 1, NO_EX);
            }
            if by_id[id] != NO_EX {
                return by_id[id];
            }
            let e = self.nodes.len() as Ex;
            by_id[id] = e;
            self.nodes.push(n);
            return e;
        }
        if let Some(&e) = self.map.get(&n) {
            // a normalization names a universal that an automaton made, so it is
            // unfolded from here on, as in a run that starts again
            if !self.made_universals.is_empty() && matches!(n, Node::Forall(..)) {
                self.made_universals.remove(&e);
            }
            return e;
        }
        let e = self.nodes.len() as Ex;
        self.nodes.push(n);
        self.map.insert(n, e);
        e
    }

    /// The universal `∀r.x` of a transition of an automaton that unfolds a universal.
    /// One that the interner did not hold is marked as made by an automaton, and a
    /// run does not unfold a marked universal ([`Interner::made_by_automaton`]). A
    /// run that starts again holds none of them when it chooses the universals to
    /// unfold, and a kept interner holds those of the runs before.
    pub fn made_universal(&mut self, r: Role, x: Ex) -> Ex {
        let n = Node::Forall(r, x);
        if let Some(&e) = self.map.get(&n) {
            return e;
        }
        let e = self.nodes.len() as Ex;
        self.nodes.push(n);
        self.map.insert(n, e);
        self.made_universals.insert(e);
        e
    }

    /// Whether an automaton made the universal and no normalization has named it.
    pub fn made_by_automaton(&self, e: Ex) -> bool {
        self.made_universals.contains(&e)
    }

    pub fn get(&self, n: &Node) -> Option<Ex> {
        let by_id = match *n {
            Node::Class(id) => Some((&self.class_nodes, id)),
            Node::Nominal(id)
                if !self.has_mapped_nominals || (id as usize) < self.individual_nodes.len() =>
            {
                Some((&self.individual_nodes, id))
            }
            _ => None,
        };
        match by_id {
            Some((v, id)) => v.get(id as usize).copied().filter(|&e| e != NO_EX),
            None => self.map.get(n).copied(),
        }
    }

    // SAFETY: `.text.sparkles_idx` is a valid Linux ELF executable `.text.*` input section.
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_idx"))]
    pub fn class(&mut self, c: &Class) -> Ex {
        match c.as_str() {
            vocab::OWL_THING => return TOP,
            vocab::OWL_NOTHING => return BOTTOM,
            _ => {}
        }
        let id = self.class_id(c);
        self.node(Node::Class(id))
    }

    /// The expression of a class, if the interner has it.
    pub fn class_ex(&self, c: &Class) -> Option<Ex> {
        match c.as_str() {
            vocab::OWL_THING => Some(TOP),
            vocab::OWL_NOTHING => Some(BOTTOM),
            _ => self
                .classes
                .get(c)
                .and_then(|id| self.get(&Node::Class(id))),
        }
    }

    /// Whether the run's normalization met the class `id`, which makes it a class of
    /// the signature.
    pub fn in_signature(&self, c: &Class) -> bool {
        self.classes.get(c).is_some_and(|id| self.met[id as usize])
    }

    /// Forgets which classes and individuals the normalization met, before a run
    /// normalizes the axioms.
    pub fn clear_met(&mut self) {
        self.met.iter_mut().for_each(|m| *m = false);
        self.met_individuals.iter_mut().for_each(|m| *m = false);
    }

    /// Takes the classes whose IRIs start with `prefix` out of the signature, which the
    /// run's reductions made up (item 805).
    pub fn hide_prefix(&mut self, prefix: &str) {
        for id in 0..self.met.len() {
            if self.met[id] && self.classes[id].as_str().starts_with(prefix) {
                self.met[id] = false;
            }
        }
    }

    /// The expressions of the classes the run's normalization met, by class id.
    pub fn met_classes(&self) -> impl Iterator<Item = Ex> + '_ {
        self.met
            .iter()
            .enumerate()
            .filter(|(_, m)| **m)
            .filter_map(|(id, _)| self.get(&Node::Class(id as u32)))
    }

    pub fn nominal(&mut self, i: &NamedIndividual) -> Ex {
        let id = self.individual_id(i);
        self.node(Node::Nominal(id))
    }

    /// The nominal of a named or an anonymous individual. An anonymous individual is a
    /// fresh individual of the run (roadmap item 1281): in OWL 2 an ontology holds when
    /// some element stands for each of its anonymous individuals, so the classifier names
    /// each one, and the entailments that do not name it are those of the ontology. Its
    /// label is the one of the read, which names one individual wherever it occurs among
    /// the run's axioms, as it makes equal axioms one. Its name in the interner is
    /// `_:label`, which no IRI starts with, since the scheme of an IRI starts with a
    /// letter ([`is_anonymous`]).
    pub fn individual(&mut self, i: &Individual) -> Ex {
        match i {
            Individual::Named(n) => self.nominal(n),
            Individual::Anonymous(a) => self.nominal(&anon_individual(a)),
        }
    }

    /// The id of a data range.
    pub fn val(&mut self, v: DataVal) -> u32 {
        // the admission of an XML literal's canonical form lasts until the value is
        // charged below, or found already kept
        let _pending = self.ranges.take_pending();
        match self.val_ids.get(&v) {
            Some(&id) => id,
            None => {
                let before = self.checked_data_bytes();
                let plan = self.value_insertion_plan(&v);
                let Ok(reservation) = self
                    .ranges
                    .reserve_storage(before.and_then(|_| plan.as_ref().map(|p| p.bytes)))
                else {
                    return 0;
                };
                // A successful reservation proves both checked computations succeeded.
                let (before, plan) = (before.unwrap(), plan.unwrap());
                if plan.vector_capacity > self.vals.capacity() {
                    self.vals
                        .reserve_exact(plan.vector_capacity - self.vals.len());
                }
                self.val_ids.reserve(1);
                let id = self.vals.len() as u32;
                let copy = v.clone();
                #[cfg(test)]
                a1_record_accounting_visit();
                let copied = copy.owned_bytes();
                #[cfg(test)]
                a1_record_accounting_visit();
                let moved = v.owned_bytes();
                // Both capacities were bounded in the plan before either allocation.
                // Retain a terminal overflow sentinel if an allocator breaks that bound.
                self.val_opaque_bytes = self
                    .val_opaque_bytes
                    .checked_add(copied)
                    .and_then(|n| n.checked_add(moved))
                    .unwrap_or(usize::MAX);
                self.vals.push(copy);
                self.val_ids.insert(v, id);
                let retained = self
                    .checked_data_bytes()
                    .and_then(|n| n.checked_sub(before));
                if !self
                    .ranges
                    .retain_storage(reservation, retained, plan.bytes)
                {
                    return 0;
                }
                id
            }
        }
    }

    fn value_insertion_plan(&self, v: &DataVal) -> Option<ValueInsertionPlan> {
        let vector_capacity = next_value_capacity(self.vals.len(), self.vals.capacity())?;
        // The entire replacement buffer overlaps the old buffer, already in base.
        let vector = if vector_capacity > self.vals.capacity() {
            std::alloc::Layout::array::<DataVal>(vector_capacity)
                .ok()?
                .size()
        } else {
            0
        };
        // Keep the conservative allowance for a geometric map rehash, including
        // the compiled tuple and control-byte sizes. No rehash needs new credit
        // after allocation; its actual retained capacity is transferred below.
        let map = if self.val_ids.len() == self.val_ids.capacity() {
            self.val_ids
                .capacity()
                .checked_add(4)?
                .checked_mul(4)?
                .checked_mul(std::mem::size_of::<(DataVal, u32)>().checked_add(1)?)?
        } else {
            0
        };
        // the value is kept twice, as the vector's copy and the map's key, so the opaque
        // atoms and an XML value's canonical form are charged at the capacity of the one
        // and the length of the other's clone
        let xml = v
            .known
            .xml()
            .map_or(Some(0), |s| s.capacity().checked_add(s.len()))?;
        let opaque = v
            .opaque
            .capacity()
            .checked_add(v.opaque.len())?
            .checked_mul(std::mem::size_of::<u32>())?
            .checked_add(xml)?;
        self.val_opaque_bytes.checked_add(opaque)?;
        Some(ValueInsertionPlan {
            vector_capacity,
            bytes: vector.checked_add(map)?.checked_add(opaque)?,
        })
    }

    fn copy_values(&mut self) -> Result<Vec<DataVal>, Halt> {
        self.ranges.check_halt()?;
        #[cfg(test)]
        if let Some(b) = &self.ranges.budget {
            b.at(super::numeric::Point::IndexCopy)
                .map_err(|e| match e {
                    super::Error::Memory { used, .. } => Halt::Memory(used),
                    _ => Halt::Stopped,
                })?;
        }
        if !self.ranges.admit_copies(&self.vals) {
            self.ranges.check_halt()?;
        }
        Ok(self.vals.clone())
    }

    #[cfg(test)]
    pub(super) fn direct_nominal_slots(&self) -> usize {
        self.individual_nodes.len()
    }

    /// A name retained solely for realization has no nominal expression.
    pub(super) fn has_nominals(&self) -> bool {
        self.has_mapped_nominals || !self.individual_nodes.is_empty()
    }

    /// The expressions of the individuals.
    pub fn nominals(&self) -> impl Iterator<Item = Ex> + '_ {
        (0..self.individuals.len() as u32).filter_map(|i| self.get(&Node::Nominal(i)))
    }

    /// The expressions of the individuals the run's normalization met, sorted.
    pub fn met_nominals(&self) -> Vec<Ex> {
        let mut v: Vec<Ex> = self
            .met_individuals
            .iter()
            .enumerate()
            .filter(|(_, m)| **m)
            .filter_map(|(i, _)| self.get(&Node::Nominal(i as u32)))
            .collect();
        v.sort_unstable();
        v
    }

    /// The expressions of the anonymous individuals the run's normalization met, sorted.
    pub fn met_anonymous_nominals(&self) -> Vec<Ex> {
        let mut v: Vec<Ex> = self
            .met_individuals
            .iter()
            .enumerate()
            .filter(|(i, m)| **m && is_anonymous(&self.individuals[*i]))
            .filter_map(|(i, _)| self.get(&Node::Nominal(i as u32)))
            .collect();
        v.sort_unstable();
        v
    }

    /// The expressions of the anonymous individuals ([`Interner::individual`]), sorted.
    pub fn anonymous_nominals(&self) -> Vec<Ex> {
        let mut v: Vec<Ex> = self
            .individuals
            .iter()
            .enumerate()
            .filter(|(_, n)| is_anonymous(n))
            .filter_map(|(i, _)| self.get(&Node::Nominal(i as u32)))
            .collect();
        v.sort_unstable();
        v
    }

    pub fn role(&mut self, r: RoleName) -> Role {
        if let Some(id) = self.role_id(&r) {
            return id;
        }
        let id = self.roles.len() as Role;
        let h = role_hash(&r);
        let name_len = match &r {
            RoleName::Object(p) | RoleName::Inverse(p) => p.as_str().len(),
            RoleName::Data(p) => p.as_str().len(),
            RoleName::Fresh(_) => 0,
        };
        self.role_name_bytes = self.role_name_bytes.saturating_add(name_len);
        self.roles.push(r);
        let roles = &self.roles;
        self.role_ids
            .insert_unique(h, id, |&i| role_hash(&roles[i as usize]));
        id
    }

    /// New buffers live beside the old ones while a missing role is interned.
    pub(super) fn missing_role_growth(&self, p: &ObjectProperty) -> Option<usize> {
        use super::dl_clause::{next_hash_table_bytes, vec_grow_bound};
        let table = if self.role_ids.len() == self.role_ids.capacity() {
            next_hash_table_bytes(self.role_ids.capacity(), size_of::<Role>())?
        } else {
            0
        };
        vec_grow_bound(&self.roles)?
            .checked_add(table)?
            .checked_add(p.as_str().len())
    }

    pub(super) fn inverse_role_id(&self, p: &ObjectProperty) -> Option<Role> {
        self.role_ids
            .find(
                inverse_hash(p.as_str()),
                |&id| matches!(&self.roles[id as usize], RoleName::Inverse(q) if q == p),
            )
            .copied()
    }

    pub(super) fn object_role_id(&self, p: &ObjectProperty) -> Option<Role> {
        self.role_ids
            .find(
                object_hash(p.as_str()),
                |&id| matches!(&self.roles[id as usize], RoleName::Object(q) if q == p),
            )
            .copied()
    }

    /// The role of an object property, which copies its IRI only when it is new.
    pub fn object_role(&mut self, p: &ObjectProperty) -> Role {
        self.object_role_id(p)
            .unwrap_or_else(|| self.role(RoleName::Object(p.clone())))
    }

    pub fn fresh_role(&mut self) -> Role {
        self.fresh += 1;
        self.role(RoleName::Fresh(self.fresh))
    }

    /// The fresh role of the chain prefix `left ∘ r`, the same in every run over this
    /// interner.
    pub fn prefix_role(&mut self, left: Role, r: Role) -> Role {
        if let Some(&u) = self.prefix_roles.get(&(left, r)) {
            return u;
        }
        let u = self.fresh_role();
        self.prefix_roles.insert((left, r), u);
        u
    }

    /// A class that no axiom names, for the Horn normalization. Inside a scope
    /// ([`Interner::begin_scope`]) the k-th call gives the class that the k-th call of
    /// the same scope gave in an earlier run over this interner, so that the contexts
    /// kept from that run name the same classes. Outside a scope, and in a scope's
    /// first run, each call makes a new class.
    pub fn fresh_class(&mut self) -> Ex {
        if let Some((scope, at)) = self.scope.as_mut() {
            let k = *at;
            *at += 1;
            let scope = *scope;
            if let Some(&n) = self.scopes.get(&scope).and_then(|(made, _)| made.get(k)) {
                return self.node(Node::Fresh(n));
            }
            self.fresh_classes += 1;
            let n = self.fresh_classes;
            let (made, _) = self.scopes.entry(scope).or_default();
            debug_assert_eq!(made.len(), k);
            made.push(n);
            self.scope_bytes += 4;
            return self.node(Node::Fresh(n));
        }
        self.fresh_classes += 1;
        self.node(Node::Fresh(self.fresh_classes))
    }

    /// The estimated bytes of the scopes of fresh classes and their axioms, and of the
    /// marks of the universals that automata made.
    pub fn scope_bytes(&self) -> usize {
        self.scope_bytes + self.made_universals.capacity() * 5
    }

    pub fn logical_scope_bytes(&self) -> usize {
        self.scope_bytes + self.made_universals.len() * 5
    }

    /// Starts a run's normalization: the scopes it opens are those the run keeps.
    pub fn begin_run(&mut self) {
        self.run += 1;
        self.scope = None;
    }

    /// Opens a scope of fresh classes. A run opens each scope once at most.
    pub fn begin_scope(&mut self, scope: Scope) {
        debug_assert!(self.scope.is_none(), "a scope inside a scope");
        let run = self.run;
        let new = !self.scopes.contains_key(&scope);
        let e = self.scopes.entry(scope).or_default();
        e.1 = run;
        if new {
            self.scope_bytes += SCOPE_BYTES;
        }
        self.scope = Some((scope, 0));
    }

    pub fn end_scope(&mut self) {
        self.scope = None;
    }

    /// The number of an axiom outside OWL 2 EL in the scopes of its fresh classes, the
    /// same in every run over this interner that normalizes the axiom.
    pub fn scope_axiom(&mut self, k: &AxiomKind) -> u32 {
        let run = self.run;
        if let Some((n, seen)) = self.scope_axioms.get_mut(k) {
            *seen = run;
            return *n;
        }
        let n = self.next_scope_axiom;
        self.next_scope_axiom += 1;
        self.scope_bytes += super::held_bytes_of(k) + 16;
        self.scope_axioms.insert(k.clone(), (n, run));
        n
    }

    /// Drops the scopes and the axioms that the run did not open, at the end of its
    /// normalization.
    pub fn end_run(&mut self) {
        let run = self.run;
        self.scope = None;
        let mut freed = 0usize;
        self.scope_axioms.retain(|k, (_, seen)| {
            let keep = *seen == run;
            if !keep {
                freed += super::held_bytes_of(k) + 16;
            }
            keep
        });
        self.scopes.retain(|_, (made, seen)| {
            let keep = *seen == run;
            if !keep {
                freed += SCOPE_BYTES + made.len() * 4;
            }
            keep
        });
        self.scope_bytes = self.scope_bytes.saturating_sub(freed);
    }

    /// Whether the run's checker takes the data property's component.
    pub fn dt_checker(&self, d: &DataProperty) -> bool {
        self.dt_run.as_ref().is_some_and(|r| r.comps.checker(d))
    }

    /// The checker's atom `≥ n d.R` or `≤ n d.R` over a property of a checker component,
    /// with the forms that always or never hold folded to `owl:Thing` and `owl:Nothing`.
    /// Only the interned empty range folds, since another empty form can have another id.
    pub fn dt_node(&mut self, d: &DataProperty, at_least: bool, n: u64, range: Rid) -> Ex {
        match (at_least, n, range) {
            (true, 0, _) => return TOP,
            (true, _, DtRanges::EMPTY) => return BOTTOM,
            (false, _, DtRanges::EMPTY) | (false, u64::MAX, _) => return TOP,
            _ => {}
        }
        let role = self.role(RoleName::Data(d.clone()));
        let key = DtKey {
            role,
            at_least,
            n,
            range,
        };
        let id = if let Some(run) = self.dt_run.as_deref_mut() {
            match run.atom_id(&mut self.dt, key) {
                Some(id) => id,
                None => return TOP,
            }
        } else {
            self.dt.id(key)
        };
        self.node(Node::DtAtom(id))
    }

    /// The checker's range of a data range, with the run's definitions.
    pub fn dt_range(&mut self, r: &DataRange) -> Result<Rid, &'static str> {
        let run = self
            .dt_run
            .as_deref_mut()
            .expect("a checker range in a run with checker components");
        run.range(&mut self.dt, r)
    }

    /// The checker's point range of a literal.
    pub fn dt_literal(&mut self, l: &Literal) -> Result<Rid, &'static str> {
        let run = self
            .dt_run
            .as_deref_mut()
            .expect("a checker literal in a run with checker components");
        run.literal(&mut self.dt, l)
    }

    /// `∀d.R`, which is `≤ 0 d.¬R`.
    pub fn dt_universal(&mut self, d: &DataProperty, r: &DataRange) -> Result<Ex, &'static str> {
        let x = self.dt_range(r)?;
        let run = self
            .dt_run
            .as_deref_mut()
            .expect("a checker universal in a run with checker components");
        let not = run.not(&mut self.dt, x)?;
        Ok(self.dt_node(d, false, 0, not))
    }

    /// Whether a checker range conversion has latched a stop or memory halt.
    pub fn dt_stopped(&self) -> bool {
        self.dt_run.as_ref().is_some_and(|r| r.stopped.is_some())
    }

    /// Returns the latched checker stop or memory halt, if any.
    pub fn check_dt_stop(&self, limits: &super::Limits) -> Result<(), super::Error> {
        match self.dt_run.as_ref().and_then(|r| r.stopped) {
            Some(super::dtcheck::atoms::Halted::Timeout) => Err(super::Error::Timeout),
            Some(super::dtcheck::atoms::Halted::Cancelled) => Err(super::Error::Cancelled),
            Some(super::dtcheck::atoms::Halted::Memory(used)) => Err(super::Error::Memory {
                limit: limits.max_memory.unwrap_or(usize::MAX),
                used,
            }),
            None => Ok(()),
        }
    }

    /// The binary intersection of two expressions, with its operands ordered.
    pub fn conj(&mut self, a: Ex, b: Ex) -> Ex {
        if a == b {
            return a;
        }
        let (a, b) = if a < b { (a, b) } else { (b, a) };
        if self.chunk {
            return self.and(vec![a, b], true);
        }
        self.node(Node::Conj(a, b))
    }
}

/// One declared ordered operand pair `(left, right)` with its sorted minimal targets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompRow {
    pub left: Role,
    pub right: Role,
    /// Sorted unique minimal targets under [`Roles::sup`], retaining the smallest ID among
    /// equivalent candidates.
    pub targets: Vec<Role>,
}

/// Reusable scratch buffers for resolving factored role compositions and forward messages.
#[derive(Clone, Debug, Default)]
pub struct CompScratch {
    pub targets: Vec<Role>,
    dropped: Vec<bool>,
    pub fwd: Vec<Role>,
}

impl CompScratch {
    #[inline]
    pub fn bytes(&self) -> usize {
        super::vec_bytes(&self.targets)
            .saturating_add(super::vec_bytes(&self.dropped))
            .saturating_add(super::vec_bytes(&self.fwd))
    }
}

#[inline]
fn checked_u32_len<E>(n: usize, overflow: &mut (impl FnMut() -> E + ?Sized)) -> Result<u32, E> {
    u32::try_from(n).map_err(|_| overflow())
}

#[inline]
fn checked_add_u32<E>(
    a: u32,
    b: u32,
    overflow: &mut (impl FnMut() -> E + ?Sized),
) -> Result<u32, E> {
    a.checked_add(b).ok_or_else(overflow)
}

#[inline]
fn checked_mul_usize<E>(
    a: usize,
    b: usize,
    overflow: &mut (impl FnMut() -> E + ?Sized),
) -> Result<usize, E> {
    a.checked_mul(b).ok_or_else(overflow)
}

#[inline]
fn checked_add_usize<E>(
    a: usize,
    b: usize,
    overflow: &mut (impl FnMut() -> E + ?Sized),
) -> Result<usize, E> {
    a.checked_add(b).ok_or_else(overflow)
}

/// Builds CSR prefix-sum offsets from `counts`, failing through `overflow` if any cumulative
/// offset overflows `u32`. Caller must have pre-admitted `(counts.len() + 1) * size_of::<u32>()`.
fn build_csr_offs<E>(
    counts: &[u32],
    overflow: &mut (impl FnMut() -> E + ?Sized),
) -> Result<Vec<u32>, E> {
    let mut offs = Vec::with_capacity(counts.len() + 1);
    let mut acc = 0u32;
    offs.push(0);
    for &c in counts {
        acc = checked_add_u32(acc, c, overflow)?;
        offs.push(acc);
    }
    Ok(offs)
}

/// Grows `v` to hold at least `add` more elements, pre-admitting peak reallocation overlap
/// through `admit(bytes, true)` before reserving and releasing freed old-buffer bytes through
/// `admit(bytes, false)` afterward.
fn reserve_vec_with<T, E>(
    v: &mut Vec<T>,
    add: usize,
    admit: &mut (impl FnMut(usize, bool) -> Result<(), E> + ?Sized),
) -> Result<(), E> {
    let elem = size_of::<T>();
    let Some(need) = v.len().checked_add(add) else {
        return admit(usize::MAX, true);
    };
    if need <= v.capacity() {
        return Ok(());
    }
    let old_bytes = v.capacity().saturating_mul(elem);
    let target = super::dl_clause::next_vec_cap(v.capacity(), elem)
        .map_or(usize::MAX, |next| next.max(need));
    let Some(new_bytes) = target.checked_mul(elem) else {
        return admit(usize::MAX, true);
    };
    admit(new_bytes, true)?;
    v.reserve_exact(target - v.len());
    let actual_bytes = v.capacity().saturating_mul(elem);
    let kept_delta = actual_bytes.saturating_sub(old_bytes);
    let release = new_bytes.saturating_sub(kept_delta);
    if release > 0 {
        let _ = admit(release, false);
    }
    Ok(())
}

/// Shrinks `v` to fit while pre-admitting the transient copy buffer when `capacity > len`
/// and releasing the freed excess capacity afterward.
fn shrink_vec_with<T, E>(
    v: &mut Vec<T>,
    admit: &mut impl FnMut(usize, bool) -> Result<(), E>,
) -> Result<(), E> {
    if v.capacity() <= v.len() {
        return Ok(());
    }
    let elem = size_of::<T>();
    let old_bytes = v.capacity().saturating_mul(elem);
    let transient = v.len().saturating_mul(elem);
    if transient > 0 {
        admit(transient, true)?;
    }
    v.shrink_to_fit();
    let new_bytes = v.capacity().saturating_mul(elem);
    let release = old_bytes
        .saturating_add(transient)
        .saturating_sub(new_bytes);
    if release > 0 {
        let _ = admit(release, false);
    }
    Ok(())
}

/// Inserts a cloned `Vec<u32>` key into an interning map after pre-admitting both peak
/// hash-table bucket reallocation and key storage, releasing any freed old-table overlap
/// afterward and adding the net retained bytes to `intern_bytes`.
fn insert_intern_vec<E>(
    map: &mut FxHashMap<Vec<u32>, u32>,
    key_slice: &[u32],
    id: u32,
    intern_bytes: &mut usize,
    admit: &mut impl FnMut(usize, bool) -> Result<(), E>,
    overflow: &mut impl FnMut() -> E,
) -> Result<(), E> {
    let entry_size = size_of::<(Vec<u32>, u32)>();
    let old_table = super::dl_clause::hash_table_bytes(map.capacity(), entry_size);
    let table_grow =
        super::dl_clause::hash_table_grow_bound(map.len(), map.capacity(), 1, entry_size)
            .ok_or_else(&mut *overflow)?;
    let key_bytes = checked_mul_usize(key_slice.len(), size_of::<u32>(), overflow)?;
    let add = checked_add_usize(table_grow, key_bytes, overflow)?;
    admit(add, true)?;
    let key = key_slice.to_vec();
    map.insert(key, id);
    let new_table = super::dl_clause::hash_table_bytes(map.capacity(), entry_size);
    let kept_table = new_table.saturating_sub(old_table);
    let release = table_grow.saturating_sub(kept_table);
    if release > 0 {
        let _ = admit(release, false);
    }
    *intern_bytes = intern_bytes
        .saturating_add(kept_table)
        .saturating_add(key_bytes);
    Ok(())
}

/// Resolution result for a role composition lookup.
pub enum CompSlice<'a> {
    Empty,
    Borrowed(&'a [Role]),
    Scratch,
}

/// Factored role-composition index: stores one row per declared ordered operand pair `(A, B)`
/// with sorted minimal targets, sparse postings by declared operand, and interned left/right
/// projections of concrete roles' superrole closures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompIndex {
    /// Declared ordered pairs `(left, right)` -> sorted minimal targets, sorted by `(left, right)`.
    rows: Vec<CompRow>,
    /// Sorted unique declared left operands appearing in `rows`.
    decl_left: Vec<Role>,
    /// Sorted unique declared right operands appearing in `rows`.
    decl_right: Vec<Role>,
    /// Contiguous row ranges in `rows` for each declared left operand `li`:
    /// `rows[left_offs[li]..left_offs[li + 1]]`, sorted by `right` / `row_right_idx`.
    left_offs: Vec<u32>,
    /// For each row `k`, the index of `rows[k].left` in `decl_left`.
    row_left_idx: Vec<u32>,
    /// For each row `k`, the index of `rows[k].right` in `decl_right`.
    row_right_idx: Vec<u32>,
    /// Sparse postings for each declared right operand `ri`:
    /// `right_rows[right_offs[ri]..right_offs[ri + 1]]` are row indices sorted ascending
    /// (and therefore strictly increasing in `row_left_idx`).
    right_offs: Vec<u32>,
    right_rows: Vec<u32>,
    /// For each concrete role `x`, its interned left projection signature ID (`0` = empty).
    /// Empty for chain-free indexes.
    left_sig: Vec<u32>,
    /// CSR of interned left signatures: signature `s` holds sorted declared left indices
    /// `left_sig_ops[left_sig_offs[s]..left_sig_offs[s + 1]]`. Signature `0` is empty.
    left_sig_offs: Vec<u32>,
    left_sig_ops: Vec<u32>,
    /// For each concrete role `y`, its interned right projection signature ID (`0` = empty).
    /// Empty for chain-free indexes.
    right_sig: Vec<u32>,
    /// CSR of interned right signatures: signature `s` holds sorted declared right indices
    /// `right_sig_ops[right_sig_offs[s]..right_sig_offs[s + 1]]`. Signature `0` is empty.
    right_sig_offs: Vec<u32>,
    right_sig_ops: Vec<u32>,
}

impl CompIndex {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    #[inline]
    pub fn rows(&self) -> &[CompRow] {
        &self.rows
    }

    /// Total number of stored target edges across all declared rows.
    pub fn edge_count(&self) -> usize {
        self.rows.iter().map(|r| r.targets.len()).sum()
    }

    /// Whether role projections were built for this index.
    #[inline]
    pub fn has_projections(&self) -> bool {
        !self.left_sig.is_empty()
    }

    #[inline]
    pub fn left_sig_of(&self, r: Role) -> u32 {
        self.left_sig.get(r as usize).copied().unwrap_or(0)
    }

    #[inline]
    pub fn right_sig_of(&self, r: Role) -> u32 {
        self.right_sig.get(r as usize).copied().unwrap_or(0)
    }

    #[inline]
    pub fn num_left_sigs(&self) -> usize {
        self.left_sig_offs.len().saturating_sub(1)
    }

    #[inline]
    pub(super) fn left_sig_ops(&self, sig: u32) -> &[u32] {
        let s = sig as usize;
        if s + 1 >= self.left_sig_offs.len() {
            return &[];
        }
        &self.left_sig_ops[self.left_sig_offs[s] as usize..self.left_sig_offs[s + 1] as usize]
    }

    #[inline]
    pub(super) fn right_sig_ops(&self, sig: u32) -> &[u32] {
        let s = sig as usize;
        if s + 1 >= self.right_sig_offs.len() {
            return &[];
        }
        &self.right_sig_ops[self.right_sig_offs[s] as usize..self.right_sig_offs[s + 1] as usize]
    }

    /// Resolves composition targets for signature pair `(ls, rs)` with fallible buffer
    /// admission (`reserve(bytes, grow)`) and cooperative work polling (`poll(units)`).
    /// Borrows the stored row slice directly whenever at most one row matches and writes
    /// into `targets`/`dropped` only on multi-row matches.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_sig_into_fallible<'a, E>(
        &'a self,
        ls: u32,
        rs: u32,
        sup: &[Vec<Role>],
        targets: &mut Vec<Role>,
        dropped: &mut Vec<bool>,
        mut reserve: impl FnMut(usize, bool) -> Result<(), E>,
        mut poll: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<CompSlice<'a>, E> {
        if ls == 0 || rs == 0 {
            return Ok(CompSlice::Empty);
        }
        let l_ops = self.left_sig_ops(ls);
        let r_ops = self.right_sig_ops(rs);
        if l_ops.is_empty() || r_ops.is_empty() {
            return Ok(CompSlice::Empty);
        }
        if l_ops.len() == 1 && r_ops.len() == 1 {
            poll(1)?;
            let li = l_ops[0] as usize;
            let ri = r_ops[0];
            let start = self.left_offs[li] as usize;
            let end = self.left_offs[li + 1] as usize;
            let row_rs = &self.row_right_idx[start..end];
            let found = if row_rs.len() <= 8 {
                row_rs.iter().position(|&x| x == ri)
            } else {
                row_rs.binary_search(&ri).ok()
            };
            return Ok(match found {
                Some(pos) => CompSlice::Borrowed(&self.rows[start + pos].targets),
                None => CompSlice::Empty,
            });
        }
        let mut first_row: Option<usize> = None;
        let mut multi = false;
        let mut visit = |k: usize,
                         reserve: &mut dyn FnMut(usize, bool) -> Result<(), E>,
                         poll: &mut dyn FnMut(usize) -> Result<(), E>|
         -> Result<(), E> {
            if !multi {
                match first_row {
                    None => first_row = Some(k),
                    Some(first) => {
                        multi = true;
                        targets.clear();
                        let t1 = &self.rows[first].targets;
                        let t2 = &self.rows[k].targets;
                        poll(1 + t1.len() + t2.len())?;
                        reserve_vec_with(targets, t1.len(), reserve)?;
                        targets.extend_from_slice(t1);
                        reserve_vec_with(targets, t2.len(), reserve)?;
                        targets.extend_from_slice(t2);
                    }
                }
            } else {
                let tk = &self.rows[k].targets;
                poll(1 + tk.len())?;
                reserve_vec_with(targets, tk.len(), reserve)?;
                targets.extend_from_slice(tk);
            }
            Ok(())
        };
        if l_ops.len() <= r_ops.len() {
            for &li in l_ops {
                poll(1)?;
                let start = self.left_offs[li as usize] as usize;
                let end = self.left_offs[li as usize + 1] as usize;
                let row_rs = &self.row_right_idx[start..end];
                if row_rs.is_empty() {
                    continue;
                }
                if r_ops.len() == 1 {
                    if let Ok(pos) = row_rs.binary_search(&r_ops[0]) {
                        visit(start + pos, &mut reserve, &mut poll)?;
                    }
                } else if row_rs.len().saturating_mul(4) < r_ops.len() {
                    for (pos, &ri) in row_rs.iter().enumerate() {
                        poll(1)?;
                        if r_ops.binary_search(&ri).is_ok() {
                            visit(start + pos, &mut reserve, &mut poll)?;
                        }
                    }
                } else if r_ops.len().saturating_mul(4) < row_rs.len() {
                    for &ri in r_ops {
                        poll(1)?;
                        if let Ok(pos) = row_rs.binary_search(&ri) {
                            visit(start + pos, &mut reserve, &mut poll)?;
                        }
                    }
                } else {
                    let (mut i, mut j) = (0usize, 0usize);
                    while i < row_rs.len() && j < r_ops.len() {
                        poll(1)?;
                        match row_rs[i].cmp(&r_ops[j]) {
                            std::cmp::Ordering::Less => i += 1,
                            std::cmp::Ordering::Greater => j += 1,
                            std::cmp::Ordering::Equal => {
                                visit(start + i, &mut reserve, &mut poll)?;
                                i += 1;
                                j += 1;
                            }
                        }
                    }
                }
            }
        } else {
            for &ri in r_ops {
                poll(1)?;
                let start = self.right_offs[ri as usize] as usize;
                let end = self.right_offs[ri as usize + 1] as usize;
                let r_rows = &self.right_rows[start..end];
                if r_rows.is_empty() {
                    continue;
                }
                if l_ops.len() == 1 {
                    if let Ok(pos) =
                        r_rows.binary_search_by_key(&l_ops[0], |&k| self.row_left_idx[k as usize])
                    {
                        visit(r_rows[pos] as usize, &mut reserve, &mut poll)?;
                    }
                } else if r_rows.len().saturating_mul(4) < l_ops.len() {
                    for &k in r_rows {
                        poll(1)?;
                        let li = self.row_left_idx[k as usize];
                        if l_ops.binary_search(&li).is_ok() {
                            visit(k as usize, &mut reserve, &mut poll)?;
                        }
                    }
                } else if l_ops.len().saturating_mul(4) < r_rows.len() {
                    for &li in l_ops {
                        poll(1)?;
                        if let Ok(pos) =
                            r_rows.binary_search_by_key(&li, |&k| self.row_left_idx[k as usize])
                        {
                            visit(r_rows[pos] as usize, &mut reserve, &mut poll)?;
                        }
                    }
                } else {
                    let (mut i, mut j) = (0usize, 0usize);
                    while i < r_rows.len() && j < l_ops.len() {
                        poll(1)?;
                        let li = self.row_left_idx[r_rows[i] as usize];
                        match li.cmp(&l_ops[j]) {
                            std::cmp::Ordering::Less => i += 1,
                            std::cmp::Ordering::Greater => j += 1,
                            std::cmp::Ordering::Equal => {
                                visit(r_rows[i] as usize, &mut reserve, &mut poll)?;
                                i += 1;
                                j += 1;
                            }
                        }
                    }
                }
            }
        }
        if !multi {
            return Ok(match first_row {
                Some(k) => CompSlice::Borrowed(&self.rows[k].targets),
                None => CompSlice::Empty,
            });
        }
        minimal_roles_scratch_fallible(
            targets,
            dropped,
            |r| sup[r as usize].as_slice(),
            &mut reserve,
            &mut poll,
        )?;
        Ok(CompSlice::Scratch)
    }

    #[inline]
    pub fn resolve_sig_fallible<'a, E>(
        &'a self,
        ls: u32,
        rs: u32,
        sup: &[Vec<Role>],
        scratch: &'a mut CompScratch,
        reserve: impl FnMut(usize, bool) -> Result<(), E>,
        poll: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<&'a [Role], E> {
        match self.resolve_sig_into_fallible(
            ls,
            rs,
            sup,
            &mut scratch.targets,
            &mut scratch.dropped,
            reserve,
            poll,
        )? {
            CompSlice::Empty => Ok(&[]),
            CompSlice::Borrowed(ts) => Ok(ts),
            CompSlice::Scratch => Ok(&scratch.targets),
        }
    }

    #[inline]
    pub fn resolve_pair_fallible<'a, E>(
        &'a self,
        r1: Role,
        r2: Role,
        sup: &[Vec<Role>],
        scratch: &'a mut CompScratch,
        reserve: impl FnMut(usize, bool) -> Result<(), E>,
        poll: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<&'a [Role], E> {
        self.resolve_sig_fallible(
            self.left_sig_of(r1),
            self.right_sig_of(r2),
            sup,
            scratch,
            reserve,
            poll,
        )
    }

    /// Walks every joint signature pair `(jl, jr)` where `joint_left[jl] = (old_ls, new_ls)`
    /// and `joint_right[jr] = (old_rs, new_rs)` can match at least one declared composition
    /// row in `old` or `new`. Each reachable pair is visited at most once.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn for_each_sparse_joint_pair<E>(
        old: &Self,
        new: &Self,
        joint_left: &[(u32, u32)],
        joint_right: &[(u32, u32)],
        admit: &mut impl FnMut(usize, bool) -> Result<(), E>,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
        overflow: &mut impl FnMut() -> E,
        mut cb: impl FnMut(usize, usize) -> Result<bool, E>,
    ) -> Result<bool, E> {
        if joint_left.is_empty() || joint_right.is_empty() {
            return Ok(true);
        }
        let build_right_map = |comp: &Self,
                               pick_old: bool,
                               admit: &mut dyn FnMut(usize, bool) -> Result<(), E>,
                               tick: &mut dyn FnMut(usize) -> Result<(), E>,
                               overflow: &mut dyn FnMut() -> E|
         -> Result<(Vec<u32>, Vec<u32>, usize), E> {
            let n_decl = comp.decl_right.len();
            if n_decl == 0 {
                return Ok((Vec::new(), Vec::new(), 0));
            }
            let counts_bytes = checked_mul_usize(n_decl, size_of::<u32>(), overflow)?;
            admit(counts_bytes, true)?;
            let mut counts = vec![0u32; n_decl];
            let mut total = 0usize;
            let count_res = (|| -> Result<(usize, usize), E> {
                for &(old_rs, new_rs) in joint_right {
                    tick(1)?;
                    let rs = if pick_old { old_rs } else { new_rs };
                    if rs == 0 {
                        continue;
                    }
                    for &ri in comp.right_sig_ops(rs) {
                        tick(1)?;
                        let c = &mut counts[ri as usize];
                        *c = checked_add_u32(*c, 1, overflow)?;
                        total = checked_add_usize(total, 1, overflow)?;
                    }
                }
                let offs_bytes = checked_mul_usize(n_decl + 1, size_of::<u32>(), overflow)?;
                let vals_bytes = checked_mul_usize(total, size_of::<u32>(), overflow)?;
                let cursor_bytes = counts_bytes;
                let csr_bytes = checked_add_usize(offs_bytes, vals_bytes, overflow)?;
                let peak_add = checked_add_usize(csr_bytes, cursor_bytes, overflow)?;
                Ok((csr_bytes, peak_add))
            })();
            let (csr_bytes, peak_add) = match count_res {
                Ok(v) => v,
                Err(e) => {
                    drop(counts);
                    let _ = admit(counts_bytes, false);
                    return Err(e);
                }
            };
            let cursor_bytes = counts_bytes;
            if let Err(e) = admit(peak_add, true) {
                drop(counts);
                let _ = admit(counts_bytes, false);
                return Err(e);
            }
            let fill_res = (|| -> Result<(Vec<u32>, Vec<u32>), E> {
                let offs = build_csr_offs(&counts, overflow)?;
                let mut vals = vec![0u32; total];
                let mut cursor = offs[..n_decl].to_vec();
                for (jr, &(old_rs, new_rs)) in joint_right.iter().enumerate() {
                    tick(1)?;
                    let rs = if pick_old { old_rs } else { new_rs };
                    if rs == 0 {
                        continue;
                    }
                    let jr_u32 = checked_u32_len(jr, overflow)?;
                    for &ri in comp.right_sig_ops(rs) {
                        tick(1)?;
                        let pos = &mut cursor[ri as usize];
                        vals[*pos as usize] = jr_u32;
                        *pos += 1;
                    }
                }
                Ok((offs, vals))
            })();
            match fill_res {
                Ok((offs, vals)) => {
                    drop(counts);
                    let _ = admit(counts_bytes.saturating_add(cursor_bytes), false);
                    Ok((offs, vals, csr_bytes))
                }
                Err(e) => {
                    drop(counts);
                    let _ = admit(counts_bytes.saturating_add(peak_add), false);
                    Err(e)
                }
            }
        };

        let (old_r_offs, old_r_jrs, old_bytes) = build_right_map(old, true, admit, tick, overflow)?;
        let (new_r_offs, new_r_jrs, new_bytes) =
            match build_right_map(new, false, admit, tick, overflow) {
                Ok(v) => v,
                Err(e) => {
                    drop((old_r_offs, old_r_jrs));
                    let _ = admit(old_bytes, false);
                    return Err(e);
                }
            };
        let seen_bytes = match checked_mul_usize(joint_right.len(), size_of::<u32>(), overflow) {
            Ok(b) => b,
            Err(e) => {
                drop((old_r_offs, old_r_jrs, new_r_offs, new_r_jrs));
                let _ = admit(old_bytes.saturating_add(new_bytes), false);
                return Err(e);
            }
        };
        if let Err(e) = admit(seen_bytes, true) {
            drop((old_r_offs, old_r_jrs, new_r_offs, new_r_jrs));
            let _ = admit(old_bytes.saturating_add(new_bytes), false);
            return Err(e);
        }
        let mut seen_jr = vec![0u32; joint_right.len()];
        let mut stamp = 0u32;
        let total_held = old_bytes
            .saturating_add(new_bytes)
            .saturating_add(seen_bytes);

        let res = (|| -> Result<bool, E> {
            for (jl, &(old_ls, new_ls)) in joint_left.iter().enumerate() {
                tick(1)?;
                if old_ls == 0 && new_ls == 0 {
                    continue;
                }
                stamp = stamp.wrapping_add(1);
                if stamp == 0 {
                    seen_jr.fill(0);
                    stamp = 1;
                }
                for (comp, ls, r_offs, r_jrs) in [
                    (old, old_ls, &old_r_offs, &old_r_jrs),
                    (new, new_ls, &new_r_offs, &new_r_jrs),
                ] {
                    if ls == 0 || r_offs.is_empty() {
                        continue;
                    }
                    for &li in comp.left_sig_ops(ls) {
                        tick(1)?;
                        let r_start = comp.left_offs[li as usize] as usize;
                        let r_end = comp.left_offs[li as usize + 1] as usize;
                        for &ri in &comp.row_right_idx[r_start..r_end] {
                            tick(1)?;
                            let j_start = r_offs[ri as usize] as usize;
                            let j_end = r_offs[ri as usize + 1] as usize;
                            for &jr in &r_jrs[j_start..j_end] {
                                tick(1)?;
                                let jr_idx = jr as usize;
                                if seen_jr[jr_idx] != stamp {
                                    seen_jr[jr_idx] = stamp;
                                    if !cb(jl, jr_idx)? {
                                        return Ok(false);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Ok(true)
        })();
        drop((old_r_offs, old_r_jrs, new_r_offs, new_r_jrs, seen_jr));
        let _ = admit(total_held, false);
        res
    }

    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = super::vec_bytes(&self.rows)
            + super::vec_bytes(&self.decl_left)
            + super::vec_bytes(&self.decl_right)
            + super::vec_bytes(&self.left_offs)
            + super::vec_bytes(&self.row_left_idx)
            + super::vec_bytes(&self.row_right_idx)
            + super::vec_bytes(&self.right_offs)
            + super::vec_bytes(&self.right_rows)
            + super::vec_bytes(&self.left_sig)
            + super::vec_bytes(&self.left_sig_offs)
            + super::vec_bytes(&self.left_sig_ops)
            + super::vec_bytes(&self.right_sig)
            + super::vec_bytes(&self.right_sig_offs)
            + super::vec_bytes(&self.right_sig_ops);
        for row in &self.rows {
            tick(1)?;
            total += super::vec_bytes(&row.targets);
        }
        Ok(total)
    }

    pub fn logical_bytes(&self) -> usize {
        self.rows
            .iter()
            .map(|r| size_of::<CompRow>() + r.targets.len() * size_of::<Role>())
            .sum::<usize>()
            + self.decl_left.len() * size_of::<Role>()
            + self.decl_right.len() * size_of::<Role>()
            + self.left_offs.len() * size_of::<u32>()
            + self.row_left_idx.len() * size_of::<u32>()
            + self.row_right_idx.len() * size_of::<u32>()
            + self.right_offs.len() * size_of::<u32>()
            + self.right_rows.len() * size_of::<u32>()
            + self.left_sig.len() * size_of::<u32>()
            + self.left_sig_offs.len() * size_of::<u32>()
            + self.left_sig_ops.len() * size_of::<u32>()
            + self.right_sig.len() * size_of::<u32>()
            + self.right_sig_offs.len() * size_of::<u32>()
            + self.right_sig_ops.len() * size_of::<u32>()
    }

    /// Builds a factored composition index from `binary` rules `(a, b, t)` and role superrole
    /// closure `sup`, returning `(comp_index, left_flags, right_flags)`.
    #[allow(clippy::too_many_arguments)]
    fn build<E>(
        sup: &[Vec<Role>],
        binary: &[(Role, Role, Role)],
        admit: &mut impl FnMut(usize, bool) -> Result<(), E>,
        grow: &mut impl FnMut(usize) -> Result<(), E>,
        overflow: &mut impl FnMut() -> E,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
        polled_sort: bool,
    ) -> Result<(Self, Vec<bool>, Vec<bool>), E> {
        // Errors can occur after any allocation, including during a sort
        // or a projection walk. Release exactly the balance still held after
        // the partial index and its scratch have gone out of scope.
        let failure = std::cell::RefCell::new(overflow);
        let fail = || (failure.borrow_mut())();
        let mut balance = 0usize;
        let result = Self::build_inner(
            sup,
            binary,
            &mut |bytes, acquire| {
                let next = if acquire {
                    balance.checked_add(bytes)
                } else {
                    balance.checked_sub(bytes)
                }
                .ok_or_else(fail)?;
                admit(bytes, acquire)?;
                balance = next;
                Ok(())
            },
            grow,
            &mut || fail(),
            tick,
            polled_sort,
        );
        if result.is_err() && balance > 0 {
            let _ = admit(balance, false);
        }
        result
    }

    fn build_inner<E>(
        sup: &[Vec<Role>],
        binary: &[(Role, Role, Role)],
        admit: &mut impl FnMut(usize, bool) -> Result<(), E>,
        grow: &mut impl FnMut(usize) -> Result<(), E>,
        overflow: &mut impl FnMut() -> E,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
        polled_sort: bool,
    ) -> Result<(Self, Vec<bool>, Vec<bool>), E> {
        let n = sup.len();
        let flag_bytes = checked_mul_usize(n, 2 * size_of::<bool>(), overflow)?;
        admit(flag_bytes, true)?;
        let mut left = vec![false; n];
        let mut right = vec![false; n];
        if binary.is_empty() {
            return Ok((Self::default(), left, right));
        }

        // 1. Sort binary rules by (a, b, t) and group into minimal declared rows.
        let sorted_bytes =
            checked_mul_usize(binary.len(), size_of::<(Role, Role, Role)>(), overflow)?;
        admit(sorted_bytes, true)?;
        let mut rules: Vec<(Role, Role, Role)> = binary.to_vec();
        if polled_sort {
            super::dl_rules::sort_polled(&mut rules, tick)?;
        } else {
            tick(rules.len())?;
            rules.sort_unstable();
        }
        rules.dedup();

        let mut rows: Vec<CompRow> = Vec::new();
        let mut dropped_buf: Vec<bool> = Vec::new();
        let mut i = 0usize;
        while i < rules.len() {
            let (a, b, _) = rules[i];
            let mut j = i + 1;
            while j < rules.len() && rules[j].0 == a && rules[j].1 == b {
                j += 1;
            }
            let cand_len = j - i;
            let cand_bytes = checked_mul_usize(cand_len, size_of::<Role>(), overflow)?;
            admit(cand_bytes, true)?;
            let mut targets: Vec<Role> = Vec::with_capacity(cand_len);
            for &(_, _, t) in &rules[i..j] {
                targets.push(t);
            }
            minimal_roles_scratch_fallible(
                &mut targets,
                &mut dropped_buf,
                |r| sup[r as usize].as_slice(),
                admit,
                tick,
            )?;
            if !targets.is_empty() {
                shrink_vec_with(&mut targets, admit)?;
                let target_bytes = checked_mul_usize(targets.len(), size_of::<Role>(), overflow)?;
                let row_bytes = checked_add_usize(size_of::<CompRow>(), target_bytes, overflow)?;
                grow(row_bytes)?;
                reserve_vec_with(&mut rows, 1, admit)?;
                rows.push(CompRow {
                    left: a,
                    right: b,
                    targets,
                });
            } else {
                drop(targets);
                let _ = admit(cand_bytes, false);
            }
            i = j;
        }
        let dropped_bytes = dropped_buf.capacity().saturating_mul(size_of::<bool>());
        drop((rules, dropped_buf));
        let _ = admit(sorted_bytes.saturating_add(dropped_bytes), false);
        if rows.is_empty() {
            return Ok((Self::default(), left, right));
        }
        shrink_vec_with(&mut rows, admit)?;

        // 2. Collect sorted unique declared left and right operands + sparse postings.
        let rows_u32 = checked_u32_len(rows.len(), overflow)?;
        let decl_right_tmp = checked_mul_usize(rows.len(), size_of::<Role>(), overflow)?;
        admit(decl_right_tmp, true)?;
        let mut decl_left: Vec<Role> = Vec::new();
        let mut decl_right: Vec<Role> = Vec::with_capacity(rows.len());
        for row in &rows {
            tick(1)?;
            if decl_left.last() != Some(&row.left) {
                reserve_vec_with(&mut decl_left, 1, admit)?;
                decl_left.push(row.left);
            }
            decl_right.push(row.right);
        }
        if polled_sort {
            super::dl_rules::sort_polled(&mut decl_right, tick)?;
        } else {
            tick(decl_right.len())?;
            decl_right.sort_unstable();
        }
        decl_right.dedup();
        shrink_vec_with(&mut decl_left, admit)?;
        shrink_vec_with(&mut decl_right, admit)?;
        let _ = checked_u32_len(decl_left.len(), overflow)?;
        let _ = checked_u32_len(decl_right.len(), overflow)?;

        let decl_bytes = checked_mul_usize(
            checked_add_usize(decl_left.len(), decl_right.len(), overflow)?,
            size_of::<Role>(),
            overflow,
        )?;
        let csr_u32_count = checked_add_usize(
            checked_add_usize(
                checked_add_usize(decl_left.len(), 1, overflow)?,
                checked_add_usize(decl_right.len(), 1, overflow)?,
                overflow,
            )?,
            checked_mul_usize(3, rows.len(), overflow)?,
            overflow,
        )?;
        let csr_bytes = checked_mul_usize(csr_u32_count, size_of::<u32>(), overflow)?;
        let postings_bytes = checked_add_usize(decl_bytes, csr_bytes, overflow)?;
        grow(postings_bytes)?;
        let right_tmp_bytes = checked_mul_usize(decl_right.len(), 2 * size_of::<u32>(), overflow)?;
        admit(
            checked_add_usize(csr_bytes, right_tmp_bytes, overflow)?,
            true,
        )?;

        let mut left_offs: Vec<u32> = Vec::with_capacity(decl_left.len() + 1);
        let mut row_left_idx: Vec<u32> = Vec::with_capacity(rows.len());
        let mut row_right_idx: Vec<u32> = Vec::with_capacity(rows.len());
        let mut right_counts: Vec<u32> = vec![0u32; decl_right.len()];

        let mut cur_li = 0usize;
        left_offs.push(0);
        for (k, row) in rows.iter().enumerate() {
            tick(1)?;
            let k_u32 = checked_u32_len(k, overflow)?;
            while decl_left[cur_li] != row.left {
                left_offs.push(k_u32);
                cur_li += 1;
            }
            let ri = decl_right
                .binary_search(&row.right)
                .expect("declared right operand present");
            row_left_idx.push(checked_u32_len(cur_li, overflow)?);
            row_right_idx.push(checked_u32_len(ri, overflow)?);
            right_counts[ri] = checked_add_u32(right_counts[ri], 1, overflow)?;
        }
        left_offs.push(rows_u32);
        debug_assert_eq!(left_offs.len(), decl_left.len() + 1);

        let right_offs = build_csr_offs(&right_counts, overflow)?;
        let mut right_rows: Vec<u32> = vec![0u32; rows.len()];
        let mut right_cursor = right_offs[..decl_right.len()].to_vec();
        for (k, &ri) in row_right_idx.iter().enumerate() {
            tick(1)?;
            let pos = &mut right_cursor[ri as usize];
            right_rows[*pos as usize] = checked_u32_len(k, overflow)?;
            *pos += 1;
        }
        drop((right_counts, right_cursor));
        let _ = admit(right_tmp_bytes, false);

        // 3. Project sup[x] onto declared left/right operands and intern identical signatures.
        let temp_map_bytes = checked_mul_usize(n, 2 * size_of::<u32>(), overflow)?;
        admit(temp_map_bytes, true)?;
        let mut left_id_of = vec![u32::MAX; n];
        for (li, &a) in decl_left.iter().enumerate() {
            if (a as usize) < n {
                left_id_of[a as usize] = checked_u32_len(li, overflow)?;
            }
        }
        let mut right_id_of = vec![u32::MAX; n];
        for (ri, &b) in decl_right.iter().enumerate() {
            if (b as usize) < n {
                right_id_of[b as usize] = checked_u32_len(ri, overflow)?;
            }
        }

        let sig_tables_bytes = checked_add_usize(
            checked_mul_usize(n, 2 * size_of::<u32>(), overflow)?,
            4 * size_of::<u32>(),
            overflow,
        )?;
        grow(sig_tables_bytes)?;
        admit(sig_tables_bytes, true)?;
        let mut left_sig = vec![0u32; n];
        let mut right_sig = vec![0u32; n];
        let mut left_sig_offs: Vec<u32> = vec![0, 0];
        let mut left_sig_ops: Vec<u32> = Vec::new();
        let mut right_sig_offs: Vec<u32> = vec![0, 0];
        let mut right_sig_ops: Vec<u32> = Vec::new();
        let mut left_intern: FxHashMap<Vec<u32>, u32> = FxHashMap::default();
        let mut right_intern: FxHashMap<Vec<u32>, u32> = FxHashMap::default();
        let mut intern_bytes = 0usize;
        let mut l_proj: Vec<u32> = Vec::new();
        let mut r_proj: Vec<u32> = Vec::new();

        for (x, sups) in sup.iter().enumerate() {
            tick(1 + sups.len())?;
            l_proj.clear();
            r_proj.clear();
            for &s in sups {
                if let Some(&li) = left_id_of.get(s as usize)
                    && li != u32::MAX
                {
                    reserve_vec_with(&mut l_proj, 1, admit)?;
                    l_proj.push(li);
                }
                if let Some(&ri) = right_id_of.get(s as usize)
                    && ri != u32::MAX
                {
                    reserve_vec_with(&mut r_proj, 1, admit)?;
                    r_proj.push(ri);
                }
            }
            if !l_proj.is_empty() {
                left[x] = true;
                let id = if let Some(&id) = left_intern.get(l_proj.as_slice()) {
                    id
                } else {
                    let id = checked_u32_len(left_sig_offs.len() - 1, overflow)?;
                    let next_len = checked_add_usize(left_sig_ops.len(), l_proj.len(), overflow)?;
                    let next_off = checked_u32_len(next_len, overflow)?;
                    let add_ops = checked_add_usize(
                        checked_mul_usize(l_proj.len(), size_of::<u32>(), overflow)?,
                        size_of::<u32>(),
                        overflow,
                    )?;
                    grow(add_ops)?;
                    reserve_vec_with(&mut left_sig_ops, l_proj.len(), admit)?;
                    reserve_vec_with(&mut left_sig_offs, 1, admit)?;
                    insert_intern_vec(
                        &mut left_intern,
                        &l_proj,
                        id,
                        &mut intern_bytes,
                        admit,
                        overflow,
                    )?;
                    left_sig_ops.extend_from_slice(&l_proj);
                    left_sig_offs.push(next_off);
                    id
                };
                left_sig[x] = id;
            }
            if !r_proj.is_empty() {
                right[x] = true;
                let id = if let Some(&id) = right_intern.get(r_proj.as_slice()) {
                    id
                } else {
                    let id = checked_u32_len(right_sig_offs.len() - 1, overflow)?;
                    let next_len = checked_add_usize(right_sig_ops.len(), r_proj.len(), overflow)?;
                    let next_off = checked_u32_len(next_len, overflow)?;
                    let add_ops = checked_add_usize(
                        checked_mul_usize(r_proj.len(), size_of::<u32>(), overflow)?,
                        size_of::<u32>(),
                        overflow,
                    )?;
                    grow(add_ops)?;
                    reserve_vec_with(&mut right_sig_ops, r_proj.len(), admit)?;
                    reserve_vec_with(&mut right_sig_offs, 1, admit)?;
                    insert_intern_vec(
                        &mut right_intern,
                        &r_proj,
                        id,
                        &mut intern_bytes,
                        admit,
                        overflow,
                    )?;
                    right_sig_ops.extend_from_slice(&r_proj);
                    right_sig_offs.push(next_off);
                    id
                };
                right_sig[x] = id;
            }
        }
        let proj_bytes = l_proj
            .capacity()
            .saturating_add(r_proj.capacity())
            .saturating_mul(size_of::<u32>());
        drop((
            left_id_of,
            right_id_of,
            left_intern,
            right_intern,
            l_proj,
            r_proj,
        ));
        let _ = admit(
            temp_map_bytes
                .saturating_add(intern_bytes)
                .saturating_add(proj_bytes),
            false,
        );

        shrink_vec_with(&mut left_sig_offs, admit)?;
        shrink_vec_with(&mut left_sig_ops, admit)?;
        shrink_vec_with(&mut right_sig_offs, admit)?;
        shrink_vec_with(&mut right_sig_ops, admit)?;

        Ok((
            Self {
                rows,
                decl_left,
                decl_right,
                left_offs,
                row_left_idx,
                row_right_idx,
                right_offs,
                right_rows,
                left_sig,
                left_sig_offs,
                left_sig_ops,
                right_sig,
                right_sig_offs,
                right_sig_ops,
            },
            left,
            right,
        ))
    }

    #[cfg(test)]
    pub fn insert(&mut self, pair: (Role, Role), targets: Vec<Role>) {
        match self.rows.binary_search_by_key(&pair, |r| (r.left, r.right)) {
            Ok(i) => self.rows[i].targets = targets,
            Err(i) => self.rows.insert(
                i,
                CompRow {
                    left: pair.0,
                    right: pair.1,
                    targets,
                },
            ),
        }
    }

    #[cfg(test)]
    pub fn remove(&mut self, pair: &(Role, Role)) {
        if let Ok(i) = self.rows.binary_search_by_key(pair, |r| (r.left, r.right)) {
            self.rows.remove(i);
        }
    }
}

/// One normalized declared object-role disjointness group: sorted unique `(role, repeated)`
/// entries, where `repeated == true` means the role appeared at least twice in the group
/// (multiplicity saturates at 2 after mapping to internal roles). Asymmetry of `p` is
/// represented as `[p, inv(p)]` (or `[(p, true)]` when `p == inv(p)`).
pub type RoleDisjointGroup = Vec<(Role, bool)>;

/// Builds a normalized two-position role disjointness group for `(a, b)`.
#[inline]
pub fn role_disjoint_pair(a: Role, b: Role) -> RoleDisjointGroup {
    if a == b {
        vec![(a, true)]
    } else if a < b {
        vec![(a, false), (b, false)]
    } else {
        vec![(b, false), (a, false)]
    }
}

/// Sorts and merges duplicate internal roles in `entries` (saturating multiplicity at 2),
/// returning `true` when at least two positions survive.
pub fn normalize_role_disjoint_group(entries: &mut RoleDisjointGroup) -> bool {
    normalize_role_disjoint_group_polled(
        entries,
        &mut |_| Ok::<(), std::convert::Infallible>(()),
        false,
    )
    .unwrap_or_else(|e| match e {})
}

/// Polled variant of [`normalize_role_disjoint_group`].
fn normalize_role_disjoint_group_polled<E>(
    entries: &mut RoleDisjointGroup,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
    polled_sort: bool,
) -> Result<bool, E> {
    if entries.is_empty() {
        return Ok(false);
    }
    if polled_sort {
        super::dl_rules::sort_polled(entries, tick)?;
    } else {
        tick(entries.len())?;
        entries.sort_unstable_by_key(|&(r, _)| r);
    }
    let mut write = 0usize;
    for read in 0..entries.len() {
        tick(1)?;
        let (r, rep) = entries[read];
        if write > 0 && entries[write - 1].0 == r {
            entries[write - 1].1 = true;
        } else {
            entries[write] = (r, rep);
            write += 1;
        }
    }
    entries.truncate(write);
    Ok(entries.len() >= 2 || (entries.len() == 1 && entries[0].1))
}

/// Packed inverted posting entry: `(group_id << 1) | u32::from(repeated)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct GroupHit(u32);

impl GroupHit {
    #[inline]
    fn new(group: u32, repeated: bool) -> Self {
        Self((group << 1) | u32::from(repeated))
    }

    #[inline]
    fn group(self) -> u32 {
        self.0 >> 1
    }

    #[inline]
    fn repeated(self) -> bool {
        (self.0 & 1) != 0
    }
}

/// Factored object-role disjointness index over declared groups of `(role, repeated)` entries,
/// inverted postings from declared roles to groups, and interned superrole projections.
///
/// Two concrete roles clash iff their superrole closures hit two distinct positions of one
/// group (either two different members of the group or one repeated member).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoleDisjointIndex {
    /// Sorted, deduplicated normalized declared groups (inverse-mirrored groups kept separate).
    groups: Vec<RoleDisjointGroup>,
    /// Sorted unique declared roles appearing in `groups`.
    decl_roles: Vec<Role>,
    /// CSR inverted postings for each declared role `di`:
    /// `post_hits[post_offs[di]..post_offs[di + 1]]`, sorted ascending by `group_id`.
    post_offs: Vec<u32>,
    post_hits: Vec<GroupHit>,
    /// For each concrete role `r`, its interned projection signature ID onto `decl_roles`
    /// (`0` = participates in no group). Empty when `groups.is_empty()`.
    role_sig: Vec<u32>,
    /// CSR of interned projection signatures (`0` = empty):
    /// `sig_members[sig_offs[s]..sig_offs[s + 1]]` are sorted indices into `decl_roles`.
    sig_offs: Vec<u32>,
    sig_members: Vec<u32>,
    /// For each signature `s`, whether any role with signature `s` clashes with itself.
    sig_self_clash: Vec<bool>,
}

impl RoleDisjointIndex {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    #[inline]
    pub fn groups(&self) -> &[RoleDisjointGroup] {
        &self.groups
    }

    #[inline]
    pub fn participates(&self, r: Role) -> bool {
        self.role_sig.get(r as usize).copied().unwrap_or(0) != 0
    }

    /// Whether concrete role `r` clashes with itself (shared across all roles with the same
    /// superrole projection).
    #[inline]
    pub fn self_clashes(&self, r: Role) -> bool {
        let sig = self.role_sig.get(r as usize).copied().unwrap_or(0) as usize;
        self.sig_self_clash.get(sig).copied().unwrap_or(false)
    }

    #[inline]
    fn sig_members(&self, sig: u32) -> &[u32] {
        let s = sig as usize;
        if s + 1 >= self.sig_offs.len() {
            return &[];
        }
        &self.sig_members[self.sig_offs[s] as usize..self.sig_offs[s + 1] as usize]
    }

    #[inline]
    fn postings(&self, di: u32) -> &[GroupHit] {
        let d = di as usize;
        if d + 1 >= self.post_offs.len() {
            return &[];
        }
        &self.post_hits[self.post_offs[d] as usize..self.post_offs[d + 1] as usize]
    }

    /// Symmetric clash test between concrete roles `r1` and `r2`, polling `poll(units)` over
    /// traversed postings. Returns `None` if `poll` requests a stop (never turning an
    /// interrupted lookup into `false`).
    pub fn clashes_polled(
        &self,
        r1: Role,
        r2: Role,
        mut poll: impl FnMut(usize) -> bool,
    ) -> Option<bool> {
        if !poll(1) {
            return None;
        }
        let s1 = self.role_sig.get(r1 as usize).copied().unwrap_or(0);
        if s1 == 0 {
            return Some(false);
        }
        let s2 = self.role_sig.get(r2 as usize).copied().unwrap_or(0);
        if s2 == 0 {
            return Some(false);
        }
        if s1 == s2 {
            return Some(
                self.sig_self_clash
                    .get(s1 as usize)
                    .copied()
                    .unwrap_or(false),
            );
        }
        let m1 = self.sig_members(s1);
        let m2 = self.sig_members(s2);
        for &di1 in m1 {
            let p1 = self.postings(di1);
            for &di2 in m2 {
                let p2 = self.postings(di2);
                if di1 == di2 {
                    for &h in p1 {
                        if !poll(1) {
                            return None;
                        }
                        if h.repeated() {
                            return Some(true);
                        }
                    }
                } else if p1.len().saturating_mul(4) < p2.len() {
                    for &h in p1 {
                        if !poll(1) {
                            return None;
                        }
                        if p2.binary_search_by_key(&h.group(), |x| x.group()).is_ok() {
                            return Some(true);
                        }
                    }
                } else if p2.len().saturating_mul(4) < p1.len() {
                    for &h in p2 {
                        if !poll(1) {
                            return None;
                        }
                        if p1.binary_search_by_key(&h.group(), |x| x.group()).is_ok() {
                            return Some(true);
                        }
                    }
                } else {
                    let (mut i, mut j) = (0usize, 0usize);
                    while i < p1.len() && j < p2.len() {
                        if !poll(1) {
                            return None;
                        }
                        match p1[i].group().cmp(&p2[j].group()) {
                            std::cmp::Ordering::Less => i += 1,
                            std::cmp::Ordering::Greater => j += 1,
                            std::cmp::Ordering::Equal => return Some(true),
                        }
                    }
                }
            }
        }
        Some(false)
    }

    /// Visits every declared partner role `b` that clashes with concrete role `s`, polling
    /// `poll(units)` over traversed postings and group entries. Returns `None` if `poll`
    /// stops, `Some(false)` if `cb` stops early, and `Some(true)` on normal completion.
    #[allow(dead_code)]
    pub fn for_each_partner_polled(
        &self,
        s: Role,
        mut poll: impl FnMut(usize) -> bool,
        mut cb: impl FnMut(Role) -> bool,
    ) -> Option<bool> {
        if !poll(1) {
            return None;
        }
        let sig = self.role_sig.get(s as usize).copied().unwrap_or(0);
        if sig == 0 {
            return Some(true);
        }
        for &di in self.sig_members(sig) {
            let a = self.decl_roles[di as usize];
            for &hit in self.postings(di) {
                if !poll(1) {
                    return None;
                }
                for &(b, _) in &self.groups[hit.group() as usize] {
                    if !poll(1) {
                        return None;
                    }
                    if (b != a || hit.repeated()) && !cb(b) {
                        return Some(false);
                    }
                }
            }
        }
        Some(true)
    }

    /// Compares declared groups against `other` with cooperative polling, independent of
    /// signature numbering.
    pub fn same_groups_with_stop(
        &self,
        other: &Self,
        ticks: &mut usize,
        stop: &dyn Fn() -> bool,
    ) -> Option<bool> {
        if self.groups.len() != other.groups.len() {
            return Some(false);
        }
        for (ga, gb) in self.groups.iter().zip(&other.groups) {
            if tick_changed(ticks, stop) {
                return None;
            }
            if !slice_eq_poll(ga, gb, ticks, stop)? {
                return Some(false);
            }
        }
        Some(true)
    }

    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = super::vec_bytes(&self.groups)
            + super::vec_bytes(&self.decl_roles)
            + super::vec_bytes(&self.post_offs)
            + super::vec_bytes(&self.post_hits)
            + super::vec_bytes(&self.role_sig)
            + super::vec_bytes(&self.sig_offs)
            + super::vec_bytes(&self.sig_members)
            + super::vec_bytes(&self.sig_self_clash);
        for g in &self.groups {
            tick(1)?;
            total = total.saturating_add(super::vec_bytes(g));
        }
        Ok(total)
    }

    pub fn logical_bytes(&self) -> usize {
        self.groups
            .iter()
            .map(|g| size_of::<RoleDisjointGroup>() + g.len() * size_of::<(Role, bool)>())
            .sum::<usize>()
            + self.decl_roles.len() * size_of::<Role>()
            + self.post_offs.len() * size_of::<u32>()
            + self.post_hits.len() * size_of::<GroupHit>()
            + self.role_sig.len() * size_of::<u32>()
            + self.sig_offs.len() * size_of::<u32>()
            + self.sig_members.len() * size_of::<u32>()
            + self.sig_self_clash.len() * size_of::<bool>()
    }

    /// Builds a factored [`RoleDisjointIndex`] from declared `raw_groups`, `sup`, and `inv`.
    /// Each inverse-mirrored group is kept separate from its original.
    #[allow(clippy::too_many_arguments)]
    pub fn build<E>(
        raw_groups: &[RoleDisjointGroup],
        sup: &[Vec<Role>],
        inv: &[Role],
        admit: &mut impl FnMut(usize, bool) -> Result<(), E>,
        grow: &mut impl FnMut(usize) -> Result<(), E>,
        overflow: &mut impl FnMut() -> E,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
        polled_sort: bool,
    ) -> Result<Self, E> {
        if raw_groups.is_empty() {
            return Ok(Self::default());
        }

        let mut groups: Vec<RoleDisjointGroup> = Vec::new();
        for raw in raw_groups {
            tick(1 + raw.len())?;
            let raw_bytes = checked_mul_usize(raw.len(), size_of::<(Role, bool)>(), overflow)?;
            admit(raw_bytes, true)?;
            let mut g = raw.clone();
            if normalize_role_disjoint_group_polled(&mut g, tick, polled_sort)? {
                shrink_vec_with(&mut g, admit)?;
                let b = checked_add_usize(
                    size_of::<RoleDisjointGroup>(),
                    checked_mul_usize(g.len(), size_of::<(Role, bool)>(), overflow)?,
                    overflow,
                )?;
                grow(b)?;
                reserve_vec_with(&mut groups, 1, admit)?;
                groups.push(g);
            } else {
                drop(g);
                let _ = admit(raw_bytes, false);
            }
            if !inv.is_empty() {
                let mut mir_len = 0usize;
                for &(r, _) in raw {
                    tick(1)?;
                    if let Some(&ir) = inv.get(r as usize)
                        && ir != NO_ROLE
                    {
                        mir_len += 1;
                    }
                }
                if mir_len > 0 {
                    let mir_bytes =
                        checked_mul_usize(mir_len, size_of::<(Role, bool)>(), overflow)?;
                    admit(mir_bytes, true)?;
                    let mut mirrored: RoleDisjointGroup = Vec::with_capacity(mir_len);
                    for &(r, rep) in raw {
                        if let Some(&ir) = inv.get(r as usize)
                            && ir != NO_ROLE
                        {
                            mirrored.push((ir, rep));
                        }
                    }
                    if normalize_role_disjoint_group_polled(&mut mirrored, tick, polled_sort)? {
                        shrink_vec_with(&mut mirrored, admit)?;
                        let b = checked_add_usize(
                            size_of::<RoleDisjointGroup>(),
                            checked_mul_usize(mirrored.len(), size_of::<(Role, bool)>(), overflow)?,
                            overflow,
                        )?;
                        grow(b)?;
                        reserve_vec_with(&mut groups, 1, admit)?;
                        groups.push(mirrored);
                    } else {
                        drop(mirrored);
                        let _ = admit(mir_bytes, false);
                    }
                }
            }
        }
        if groups.is_empty() {
            return Ok(Self::default());
        }
        if polled_sort {
            super::dl_rules::sort_polled(&mut groups, tick)?;
        } else {
            tick(groups.len())?;
            groups.sort_unstable();
        }
        let inner_before: usize = groups
            .iter()
            .map(|g| g.capacity().saturating_mul(size_of::<(Role, bool)>()))
            .sum();
        groups.dedup();
        let inner_after: usize = groups
            .iter()
            .map(|g| g.capacity().saturating_mul(size_of::<(Role, bool)>()))
            .sum();
        let dedup_freed = inner_before.saturating_sub(inner_after);
        if dedup_freed > 0 {
            let _ = admit(dedup_freed, false);
        }
        shrink_vec_with(&mut groups, admit)?;
        // `GroupHit` packs `(gid << 1) | rep`, requiring `groups.len() < (1 << 31)`.
        if groups.len() >= (1usize << 31) {
            return Err(overflow());
        }

        // Collect sorted unique declared roles and total postings count.
        let mut total_hits = 0usize;
        for g in &groups {
            total_hits = checked_add_usize(total_hits, g.len(), overflow)?;
        }
        let _ = checked_u32_len(total_hits, overflow)?;
        let temp_decl_bytes = checked_mul_usize(total_hits, size_of::<Role>(), overflow)?;
        admit(temp_decl_bytes, true)?;
        let mut decl_roles: Vec<Role> = Vec::with_capacity(total_hits);
        for g in &groups {
            tick(1 + g.len())?;
            for &(r, _) in g {
                decl_roles.push(r);
            }
        }
        if polled_sort {
            super::dl_rules::sort_polled(&mut decl_roles, tick)?;
        } else {
            tick(decl_roles.len())?;
            decl_roles.sort_unstable();
        }
        decl_roles.dedup();
        shrink_vec_with(&mut decl_roles, admit)?;
        let _ = checked_u32_len(decl_roles.len(), overflow)?;
        let decl_bytes = checked_mul_usize(decl_roles.len(), size_of::<Role>(), overflow)?;
        grow(decl_bytes)?;

        // Build CSR inverted postings from declared roles to groups.
        let n = sup.len();
        let temp_map_bytes = checked_mul_usize(n, size_of::<u32>(), overflow)?;
        admit(temp_map_bytes, true)?;
        let mut decl_id_of = vec![u32::MAX; n];
        for (di, &r) in decl_roles.iter().enumerate() {
            if (r as usize) < n {
                decl_id_of[r as usize] = checked_u32_len(di, overflow)?;
            }
        }
        let counts_bytes = checked_mul_usize(decl_roles.len(), size_of::<u32>(), overflow)?;
        admit(counts_bytes, true)?;
        let mut post_counts = vec![0u32; decl_roles.len()];
        for g in &groups {
            tick(1 + g.len())?;
            for &(r, _) in g {
                let di = decl_roles.binary_search(&r).expect("declared role present");
                post_counts[di] = checked_add_u32(post_counts[di], 1, overflow)?;
            }
        }
        let post_bytes = checked_add_usize(
            checked_mul_usize(
                checked_add_usize(decl_roles.len(), 1, overflow)?,
                size_of::<u32>(),
                overflow,
            )?,
            checked_mul_usize(total_hits, size_of::<GroupHit>(), overflow)?,
            overflow,
        )?;
        let cursor_bytes = counts_bytes;
        grow(post_bytes)?;
        admit(checked_add_usize(post_bytes, cursor_bytes, overflow)?, true)?;
        let post_offs = build_csr_offs(&post_counts, overflow)?;
        let mut post_hits = vec![GroupHit(0); total_hits];
        let mut cursor = post_offs[..decl_roles.len()].to_vec();
        for (gid, g) in groups.iter().enumerate() {
            tick(1 + g.len())?;
            let gid_u32 = checked_u32_len(gid, overflow)?;
            for &(r, rep) in g {
                let di = decl_roles.binary_search(&r).expect("declared role present");
                let pos = &mut cursor[di];
                post_hits[*pos as usize] = GroupHit::new(gid_u32, rep);
                *pos += 1;
            }
        }
        drop((post_counts, cursor));
        let _ = admit(counts_bytes.saturating_add(cursor_bytes), false);

        // Project each concrete role's sup[r] onto decl_roles and intern identical projections.
        let sig_base_bytes = checked_add_usize(
            checked_mul_usize(n, size_of::<u32>(), overflow)?,
            2 * size_of::<u32>(),
            overflow,
        )?;
        grow(sig_base_bytes)?;
        admit(sig_base_bytes, true)?;
        let mut role_sig = vec![0u32; n];
        let mut sig_offs: Vec<u32> = vec![0, 0];
        let mut sig_members: Vec<u32> = Vec::new();
        let mut intern: FxHashMap<Vec<u32>, u32> = FxHashMap::default();
        let mut intern_bytes = 0usize;
        let mut proj: Vec<u32> = Vec::new();
        for (r, sups) in sup.iter().enumerate() {
            tick(1 + sups.len())?;
            proj.clear();
            for &s in sups {
                if let Some(&di) = decl_id_of.get(s as usize)
                    && di != u32::MAX
                {
                    reserve_vec_with(&mut proj, 1, admit)?;
                    proj.push(di);
                }
            }
            if !proj.is_empty() {
                let id = if let Some(&id) = intern.get(proj.as_slice()) {
                    id
                } else {
                    let id = checked_u32_len(sig_offs.len() - 1, overflow)?;
                    let next_len = checked_add_usize(sig_members.len(), proj.len(), overflow)?;
                    let next_off = checked_u32_len(next_len, overflow)?;
                    let add_ops = checked_add_usize(
                        checked_mul_usize(proj.len(), size_of::<u32>(), overflow)?,
                        size_of::<u32>(),
                        overflow,
                    )?;
                    grow(add_ops)?;
                    reserve_vec_with(&mut sig_members, proj.len(), admit)?;
                    reserve_vec_with(&mut sig_offs, 1, admit)?;
                    insert_intern_vec(&mut intern, &proj, id, &mut intern_bytes, admit, overflow)?;
                    sig_members.extend_from_slice(&proj);
                    sig_offs.push(next_off);
                    id
                };
                role_sig[r] = id;
            }
        }
        let proj_bytes = proj.capacity().saturating_mul(size_of::<u32>());
        drop((decl_id_of, intern, proj));
        let _ = admit(
            temp_map_bytes
                .saturating_add(intern_bytes)
                .saturating_add(proj_bytes),
            false,
        );
        shrink_vec_with(&mut sig_offs, admit)?;
        shrink_vec_with(&mut sig_members, admit)?;

        // Compute self-clash once per unique interned signature (shared across concrete roles).
        let num_sigs = sig_offs.len().saturating_sub(1);
        let self_clash_bytes = checked_mul_usize(num_sigs, size_of::<bool>(), overflow)?;
        let seen_group_bytes = checked_mul_usize(groups.len(), size_of::<u32>(), overflow)?;
        grow(self_clash_bytes)?;
        admit(
            checked_add_usize(self_clash_bytes, seen_group_bytes, overflow)?,
            true,
        )?;
        let mut sig_self_clash = vec![false; num_sigs];
        let mut seen_group = vec![0u32; groups.len()];
        let mut stamp = 0u32;
        for s in 1..num_sigs {
            stamp = stamp.wrapping_add(1);
            if stamp == 0 {
                seen_group.fill(0);
                stamp = 1;
            }
            let members = &sig_members[sig_offs[s] as usize..sig_offs[s + 1] as usize];
            let mut clashes = false;
            'sig: for &di in members {
                let hits = &post_hits
                    [post_offs[di as usize] as usize..post_offs[di as usize + 1] as usize];
                tick(1 + hits.len())?;
                for &h in hits {
                    let g = h.group() as usize;
                    if h.repeated() || seen_group[g] == stamp {
                        clashes = true;
                        break 'sig;
                    }
                    seen_group[g] = stamp;
                }
            }
            sig_self_clash[s] = clashes;
        }
        drop(seen_group);
        let _ = admit(seen_group_bytes, false);

        Ok(Self {
            groups,
            decl_roles,
            post_offs,
            post_hits,
            role_sig,
            sig_offs,
            sig_members,
            sig_self_clash,
        })
    }
}

/// The rules of the role hierarchy, the chains and the ranges.
#[derive(Default, PartialEq)]
#[cfg_attr(test, derive(Clone))]
pub struct Roles {
    /// for each role, its superroles with itself, sorted
    pub sup: Vec<Vec<Role>>,
    /// factored role-composition index over declared ordered pairs
    pub comp: CompIndex,
    /// roles that are the second operand of a chain through a superrole, whose links a
    /// context keeps as forward links
    pub right: Vec<bool>,
    /// roles that are the first operand of a chain through a superrole
    pub left: Vec<bool>,
    /// the reflexive roles, with their superroles
    pub reflexive: Vec<Role>,
    /// for each role, the intersection of its ranges and those of its superroles
    pub range: Vec<Option<Ex>>,
    /// for each data role, the intersection of its data ranges and those of its
    /// superroles, by index in [`Interner::vals`]
    pub data_range: Vec<Option<u32>>,
    /// for each data role, its functional superroles, itself included
    pub functional: Vec<Vec<Role>>,
    /// whether any data role has a functional superrole
    pub any_functional: bool,
    /// roles under the bottom object or data property, which relate nothing
    pub empty: Vec<bool>,
    /// whether any role is empty
    pub any_empty: bool,
    /// for each role, its inverse, [`NO_ROLE`] when the run has none
    pub inv: Vec<Role>,
    /// factored object-role disjointness index over declared groups (and separate inverse
    /// mirrors), which disjoint and asymmetric roles give
    pub clash: RoleDisjointIndex,
    /// for each role, whether its chains compose left-linearly
    /// ([`Roles::finish_chains`], roadmap item 956)
    pub linear: Vec<bool>,
}

/// No role, in [`Roles::inv`].
pub const NO_ROLE: Role = Role::MAX;

impl Roles {
    /// The bytes the tables take, roughly, polling `tick` across each per-role table walk.
    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = super::vec_bytes(&self.inv)
            + self.clash.bytes_poll(tick)?
            + self.right.len()
            + self.left.len()
            + super::vec_bytes(&self.reflexive)
            + self.range.len() * 8
            + self.data_range.len() * 8
            + self.empty.len()
            + self.linear.len()
            + self.comp.bytes_poll(tick)?;
        for v in &self.sup {
            tick(1)?;
            total += 24 + v.capacity() * 4;
        }
        for v in &self.functional {
            tick(1)?;
            total += 24 + v.capacity() * 4;
        }
        Ok(total)
    }

    pub fn logical_bytes(&self) -> usize {
        self.sup.iter().map(|v| 24 + v.len() * 4).sum::<usize>()
            + self.comp.logical_bytes()
            + self.right.len()
            + self.left.len()
            + self.reflexive.len() * 4
            + self.range.len() * 8
            + self.data_range.len() * 8
            + self
                .functional
                .iter()
                .map(|v| 24 + v.len() * 4)
                .sum::<usize>()
            + self.empty.len()
            + self.linear.len()
            + self.clash.logical_bytes()
    }

    /// The functional superroles of a data role, itself included.
    #[inline]
    pub fn functional(&self, r: Role) -> &[Role] {
        self.functional
            .get(r as usize)
            .map_or(&[], |v| v.as_slice())
    }

    #[inline]
    pub fn is_empty_role(&self, r: Role) -> bool {
        self.any_empty && self.empty.get(r as usize).copied().unwrap_or(false)
    }

    /// Whether `r` is a subrole of `s`, itself included.
    #[inline]
    pub fn sub(&self, r: Role, s: Role) -> bool {
        r == s
            || self
                .sup
                .get(r as usize)
                .is_some_and(|v| v.binary_search(&s).is_ok())
    }

    /// Resolves the minimal targets that chains compose `(r1, r2)` into with fallible scratch
    /// admission and cooperative polling.
    #[inline]
    pub fn comp_with_fallible<'a, E>(
        &'a self,
        r1: Role,
        r2: Role,
        scratch: &'a mut CompScratch,
        reserve: impl FnMut(usize, bool) -> Result<(), E>,
        poll: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<&'a [Role], E> {
        if !self.left.get(r1 as usize).copied().unwrap_or(false) {
            return Ok(&[]);
        }
        self.comp
            .resolve_pair_fallible(r1, r2, &self.sup, scratch, reserve, poll)
    }

    /// Resolves the minimal targets that chains compose `(r1, r2)` into, borrowing a stored
    /// row slice on singleton matches and reusing `scratch` on multi-row matches.
    #[cfg(test)]
    #[inline]
    pub fn comp_with<'a>(&'a self, r1: Role, r2: Role, scratch: &'a mut CompScratch) -> &'a [Role] {
        self.comp_with_fallible(
            r1,
            r2,
            scratch,
            |_, _| Ok::<(), std::convert::Infallible>(()),
            |_| Ok::<(), std::convert::Infallible>(()),
        )
        .unwrap_or_else(|e| match e {})
    }

    /// Resolves the minimal targets for a signature pair `(ls, rs)` with fallible scratch
    /// admission and cooperative polling.
    #[inline]
    pub fn comp_by_sig_fallible<'a, E>(
        &'a self,
        ls: u32,
        rs: u32,
        scratch: &'a mut CompScratch,
        reserve: impl FnMut(usize, bool) -> Result<(), E>,
        poll: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<&'a [Role], E> {
        self.comp
            .resolve_sig_fallible(ls, rs, &self.sup, scratch, reserve, poll)
    }

    #[inline]
    pub fn keeps_forward(&self, r: Role) -> bool {
        self.right.get(r as usize).copied().unwrap_or(false)
    }

    /// Derives into `scratch.fwd` what the source of the links that `(r1, r2)` composes takes,
    /// one message each: a forward link by each target `t` that [`Roles::keeps_composed`]
    /// keeps, followed by [`NO_ROLE`] when `t` is an empty role, in the ascending order of
    /// composition targets. Pre-admits `scratch` buffer growth through `reserve` and polls
    /// `poll` across posting traversal, target reduction, and message emission.
    #[inline]
    pub fn comp_fwd_into_fallible<E>(
        &self,
        r1: Role,
        r2: Role,
        scratch: &mut CompScratch,
        mut reserve: impl FnMut(usize, bool) -> Result<(), E>,
        mut poll: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), E> {
        scratch.fwd.clear();
        if !self.left.get(r1 as usize).copied().unwrap_or(false) {
            return Ok(());
        }
        let ls = self.comp.left_sig_of(r1);
        let rs = self.comp.right_sig_of(r2);
        match self.comp.resolve_sig_into_fallible(
            ls,
            rs,
            &self.sup,
            &mut scratch.targets,
            &mut scratch.dropped,
            &mut reserve,
            &mut poll,
        )? {
            CompSlice::Empty => {}
            CompSlice::Borrowed(ts) => {
                for &t in ts {
                    poll(1)?;
                    let keep = self.keeps_composed(r1, r2, t);
                    let emp = self.is_empty_role(t);
                    let add = usize::from(keep) + usize::from(emp);
                    if add > 0 {
                        reserve_vec_with(&mut scratch.fwd, add, &mut reserve)?;
                        if keep {
                            scratch.fwd.push(t);
                        }
                        if emp {
                            scratch.fwd.push(NO_ROLE);
                        }
                    }
                }
            }
            CompSlice::Scratch => {
                for &t in &scratch.targets {
                    poll(1)?;
                    let keep = self.keeps_composed(r1, r2, t);
                    let emp = self.is_empty_role(t);
                    let add = usize::from(keep) + usize::from(emp);
                    if add > 0 {
                        reserve_vec_with(&mut scratch.fwd, add, &mut reserve)?;
                        if keep {
                            scratch.fwd.push(t);
                        }
                        if emp {
                            scratch.fwd.push(NO_ROLE);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[cfg(test)]
    #[inline]
    pub fn comp_fwd_into(&self, r1: Role, r2: Role, scratch: &mut CompScratch) {
        self.comp_fwd_into_fallible(
            r1,
            r2,
            scratch,
            |_, _| Ok::<(), std::convert::Infallible>(()),
            |_| Ok::<(), std::convert::Infallible>(()),
        )
        .unwrap_or_else(|e| match e {});
    }

    #[cfg(test)]
    pub fn comp_vec(&self, r1: Role, r2: Role) -> Vec<Role> {
        let mut scratch = CompScratch::default();
        self.comp_with(r1, r2, &mut scratch).to_vec()
    }

    #[cfg(test)]
    pub fn comp_fwd_vec(&self, r1: Role, r2: Role) -> Vec<Role> {
        let mut scratch = CompScratch::default();
        self.comp_fwd_into(r1, r2, &mut scratch);
        scratch.fwd
    }

    /// Composes every chain as before roadmap item 956, with every composed link kept as
    /// a forward link where its role keeps them, for tests that compare the two.
    #[cfg(test)]
    pub fn without_linear(&mut self) {
        self.linear.iter_mut().for_each(|l| *l = false);
    }

    /// Whether `r` and `s` are equivalent roles.
    fn equivalent(&self, r: Role, s: Role) -> bool {
        self.sub(r, s) && self.sub(s, r)
    }

    /// Decides which roles compose left-linearly once the composition index is final
    /// (roadmap item 956), iterating only over distinct realizable left signatures matching
    /// each candidate's right projection.
    ///
    /// A role `t` is linear when every pair of roles equivalent to `t` composes into the
    /// roles that `t` with itself does, and every role `s` that composes with a link by
    /// `t` on its right composes alike with the roles equivalent to `t`, into roles `V`
    /// each of which some role of `V` composed with `t` gives again.
    /// `admit` pre-admits and releases temporary and retained buffer bytes, `grow` charges
    /// logical retained bytes, and `tick` polls cancellation/work bounds across every scan.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_chains<E>(
        &mut self,
        admit: &mut impl FnMut(usize, bool) -> Result<(), E>,
        mut grow: impl FnMut(usize) -> Result<(), E>,
        overflow: &mut impl FnMut() -> E,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), E> {
        let n = self.sup.len();
        let linear_bytes = checked_mul_usize(n, size_of::<bool>(), overflow)?;
        grow(linear_bytes)?;
        admit(linear_bytes, true)?;
        let mut linear = vec![false; n];
        if !self.comp.is_empty() {
            let mut scratch = CompScratch::default();
            let mut candidates: Vec<Role> = Vec::new();
            for t in 0..n as Role {
                tick(1)?;
                if self.keeps_forward(t)
                    && self
                        .comp_with_fallible(t, t, &mut scratch, &mut *admit, &mut *tick)?
                        .contains(&t)
                {
                    reserve_vec_with(&mut candidates, 1, admit)?;
                    candidates.push(t);
                }
            }
            if !candidates.is_empty() {
                // Build a compact CSR inverting left_sig_ops: declared left operand -> realizable
                // left signature IDs, pre-admitting all buffers before allocation.
                let num_ls = self.comp.num_left_sigs();
                let num_ls_u32 = u32::try_from(num_ls).map_err(|_| overflow())?;
                let n_decl = self.comp.decl_left.len();
                let counts_bytes = checked_mul_usize(n_decl, size_of::<u32>(), overflow)?;
                admit(counts_bytes, true)?;
                let mut counts = vec![0u32; n_decl];
                let mut total_entries = 0usize;
                for ls in 1..num_ls_u32 {
                    tick(1)?;
                    for &li in self.comp.left_sig_ops(ls) {
                        tick(1)?;
                        let c = &mut counts[li as usize];
                        *c = checked_add_u32(*c, 1, overflow)?;
                        total_entries = checked_add_usize(total_entries, 1, overflow)?;
                    }
                }
                let offs_bytes = checked_mul_usize(
                    checked_add_usize(n_decl, 1, overflow)?,
                    size_of::<u32>(),
                    overflow,
                )?;
                let sigs_bytes = checked_mul_usize(total_entries, size_of::<u32>(), overflow)?;
                let cursor_bytes = counts_bytes;
                let seen_bytes = checked_mul_usize(num_ls, size_of::<u32>(), overflow)?;
                let csr_bytes = checked_add_usize(offs_bytes, sigs_bytes, overflow)?;
                let phase_add = checked_add_usize(
                    checked_add_usize(csr_bytes, cursor_bytes, overflow)?,
                    seen_bytes,
                    overflow,
                )?;
                admit(phase_add, true)?;
                let decl_left_offs = build_csr_offs(&counts, overflow)?;
                let mut decl_left_sigs = vec![0u32; total_entries];
                let mut cursor = decl_left_offs[..n_decl].to_vec();
                for ls in 1..num_ls_u32 {
                    tick(1)?;
                    for &li in self.comp.left_sig_ops(ls) {
                        tick(1)?;
                        let pos = &mut cursor[li as usize];
                        decl_left_sigs[*pos as usize] = ls;
                        *pos += 1;
                    }
                }
                drop((counts, cursor));
                let _ = admit(counts_bytes.saturating_add(cursor_bytes), false);

                let mut seen_ls = vec![0u32; num_ls];
                let mut stamp = 0u32;
                let mut matching_ls: Vec<u32> = Vec::new();
                let mut class: Vec<Role> = Vec::new();
                let mut tt: Vec<Role> = Vec::new();
                let mut st: Vec<Role> = Vec::new();
                let mut scratch_b = CompScratch::default();
                let mut scratch_u = CompScratch::default();

                for &t in &candidates {
                    tick(1 + self.sup[t as usize].len())?;
                    class.clear();
                    for &s in &self.sup[t as usize] {
                        tick(1)?;
                        if self.sub(s, t) {
                            reserve_vec_with(&mut class, 1, admit)?;
                            class.push(s);
                        }
                    }
                    tt.clear();
                    let tt_slice =
                        self.comp_with_fallible(t, t, &mut scratch, &mut *admit, &mut *tick)?;
                    reserve_vec_with(&mut tt, tt_slice.len(), admit)?;
                    tt.extend_from_slice(tt_slice);

                    let mut uniform = true;
                    'eq_pairs: for &a in &class {
                        for &b in &class {
                            tick(1)?;
                            let ab = self.comp_with_fallible(
                                a,
                                b,
                                &mut scratch_b,
                                &mut *admit,
                                &mut *tick,
                            )?;
                            if ab != tt.as_slice() {
                                uniform = false;
                                break 'eq_pairs;
                            }
                        }
                    }
                    if !uniform {
                        continue;
                    }
                    // Gather all distinct realizable left signatures matching t's right projection.
                    stamp = stamp.wrapping_add(1);
                    if stamp == 0 {
                        seen_ls.fill(0);
                        stamp = 1;
                    }
                    matching_ls.clear();
                    let rs_t = self.comp.right_sig_of(t);
                    for &ri in self.comp.right_sig_ops(rs_t) {
                        tick(1)?;
                        let start = self.comp.right_offs[ri as usize] as usize;
                        let end = self.comp.right_offs[ri as usize + 1] as usize;
                        for &row_k in &self.comp.right_rows[start..end] {
                            tick(1)?;
                            let li = self.comp.row_left_idx[row_k as usize] as usize;
                            let s_start = decl_left_offs[li] as usize;
                            let s_end = decl_left_offs[li + 1] as usize;
                            for &ls in &decl_left_sigs[s_start..s_end] {
                                tick(1)?;
                                if seen_ls[ls as usize] != stamp {
                                    seen_ls[ls as usize] = stamp;
                                    reserve_vec_with(&mut matching_ls, 1, admit)?;
                                    matching_ls.push(ls);
                                }
                            }
                        }
                    }
                    let mut covered = true;
                    'cover: for &ls in &matching_ls {
                        tick(1)?;
                        st.clear();
                        let st_slice = self.comp_by_sig_fallible(
                            ls,
                            rs_t,
                            &mut scratch,
                            &mut *admit,
                            &mut *tick,
                        )?;
                        if st_slice.is_empty() {
                            continue;
                        }
                        reserve_vec_with(&mut st, st_slice.len(), admit)?;
                        st.extend_from_slice(st_slice);
                        for &a in &class {
                            tick(1)?;
                            let rs_a = self.comp.right_sig_of(a);
                            let sa = self.comp_by_sig_fallible(
                                ls,
                                rs_a,
                                &mut scratch_b,
                                &mut *admit,
                                &mut *tick,
                            )?;
                            if sa != st.as_slice() {
                                covered = false;
                                break 'cover;
                            }
                        }
                        for &w in &st {
                            let mut has_u = false;
                            for &u in &st {
                                tick(1)?;
                                if self
                                    .comp_with_fallible(
                                        u,
                                        t,
                                        &mut scratch_u,
                                        &mut *admit,
                                        &mut *tick,
                                    )?
                                    .contains(&w)
                                {
                                    has_u = true;
                                    break;
                                }
                            }
                            if !has_u {
                                covered = false;
                                break 'cover;
                            }
                        }
                    }
                    linear[t as usize] = covered;
                }
                let temp_vecs_bytes = super::vec_bytes(&matching_ls)
                    .saturating_add(super::vec_bytes(&class))
                    .saturating_add(super::vec_bytes(&tt))
                    .saturating_add(super::vec_bytes(&st))
                    .saturating_add(scratch_b.bytes())
                    .saturating_add(scratch_u.bytes());
                drop((
                    decl_left_offs,
                    decl_left_sigs,
                    seen_ls,
                    matching_ls,
                    class,
                    tt,
                    st,
                    scratch_b,
                    scratch_u,
                ));
                let _ = admit(
                    csr_bytes
                        .saturating_add(seen_bytes)
                        .saturating_add(temp_vecs_bytes),
                    false,
                );
            }
            let base_temp = super::vec_bytes(&candidates).saturating_add(scratch.bytes());
            drop((candidates, scratch));
            if base_temp > 0 {
                let _ = admit(base_temp, false);
            }
        }
        self.linear = linear;
        Ok(())
    }

    /// Whether the source of a link by `t` that a chain composes from links by `r1` and
    /// `r2` keeps it as a forward link ([`Roles::comp_fwd_into`]).
    #[inline]
    pub fn keeps_composed(&self, r1: Role, r2: Role, t: Role) -> bool {
        self.keeps_forward(t)
            && !(self.linear.get(t as usize).copied().unwrap_or(false)
                && self.equivalent(r1, t)
                && self.equivalent(r2, t))
    }

    /// The inverse of a role, when the run has one.
    #[inline]
    pub fn inv(&self, r: Role) -> Option<Role> {
        self.inv.get(r as usize).copied().filter(|&i| i != NO_ROLE)
    }

    /// Polled role-disjointness clash test (symmetric), propagating cancellation as `None`.
    #[inline]
    pub fn clashes_polled(
        &self,
        r1: Role,
        r2: Role,
        poll: impl FnMut(usize) -> bool,
    ) -> Option<bool> {
        self.clash.clashes_polled(r1, r2, poll)
    }
}

/// Why an axiom takes part only in part, or not at all.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Gap {
    /// The axiom is outside OWL 2 EL and is left out.
    Outside { rule: String, message: String },
    /// The classifier reads the axiom but may miss some of its consequences.
    Partial(&'static str),
}

/// A key: the named instances of the class that share a named individual for every
/// object role and a data value for every data role are one individual (Structural
/// Specification §9.5, Direct Semantics Table 9).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub class: Ex,
    pub objects: Vec<Role>,
    pub data: Vec<Role>,
}

impl Key {
    pub fn bytes(&self) -> usize {
        std::mem::size_of::<Key>().saturating_add(
            self.objects
                .capacity()
                .saturating_add(self.data.capacity())
                .saturating_mul(std::mem::size_of::<Role>()),
        )
    }
}

/// The normalized logical content of the EL axioms.
#[derive(Default)]
pub struct Axioms {
    /// `sub ⊑ sup`
    pub subs: Vec<(Ex, Ex)>,
    /// disjoint sets of at least two expressions
    pub disjoint: Vec<Vec<Ex>>,
    /// `r ⊑ s`
    pub role_subs: Vec<(Role, Role)>,
    /// `r1 ∘ … ∘ rn ⊑ s`, n ≥ 2
    pub chains: Vec<(Vec<Role>, Role)>,
    pub reflexive: Vec<Role>,
    /// `range(r) = c`
    pub ranges: Vec<(Role, Ex)>,
    /// `range(d) = v`, for a data role and a data range
    pub data_ranges: Vec<(Role, u32)>,
    /// the functional data roles
    pub functional: Vec<Role>,
    /// `range(d) = R`, for a data role of a checker component and the checker's range
    pub dt_ranges: Vec<(Role, Rid)>,
    /// the pairs of disjoint data roles of checker components
    pub dt_disjoint: Vec<(Role, Role)>,
    /// `HasKey(c (p…) (d…))`
    pub keys: Vec<Key>,
    /// the individuals of assertions, which classification checks for consistency
    pub individuals: Vec<Ex>,
    /// the classes of the signature
    pub classes: Vec<Ex>,
    /// what the Horn normalization adds, when the run takes axioms outside OWL 2 EL
    pub horn: Option<Box<super::horn::HornAx>>,
    /// the clauses of Tier D, when the run takes disjunctive axioms
    pub dl: Option<Box<super::dl_norm::DlAx>>,
}

impl Axioms {
    /// Translate private chunks in place. No output buffer or hash table
    /// grows while the other workers still hold their local ID maps.
    pub fn remap<E>(
        &mut self,
        nodes: &[Ex],
        roles: &[Role],
        tick: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        let n = |e: &mut Ex| *e = nodes[*e as usize];
        let r = |x: &mut Role| *x = roles[*x as usize];
        debug_assert!(
            self.data_ranges.is_empty() && self.dt_ranges.is_empty() && self.dt_disjoint.is_empty()
        );
        for (a, b) in &mut self.subs {
            tick()?;
            n(a);
            n(b);
        }
        for d in &mut self.disjoint {
            tick()?;
            for x in &mut *d {
                tick()?;
                n(x);
            }
            super::dl_rules::sort_polled_keys(d, &mut |_| tick())?;
        }
        for (a, b) in &mut self.role_subs {
            tick()?;
            r(a);
            r(b);
        }
        for (rs, sup) in &mut self.chains {
            for role in rs {
                tick()?;
                r(role);
            }
            tick()?;
            r(sup);
        }
        for role in self.reflexive.iter_mut().chain(&mut self.functional) {
            tick()?;
            r(role);
        }
        for (x, c) in &mut self.ranges {
            tick()?;
            r(x);
            n(c);
        }
        for k in &mut self.keys {
            tick()?;
            n(&mut k.class);
            for role in k.objects.iter_mut().chain(&mut k.data) {
                tick()?;
                r(role);
            }
        }
        for x in self.individuals.iter_mut().chain(&mut self.classes) {
            tick()?;
            n(x);
        }
        Ok(())
    }

    pub fn append_mapped<E>(
        &mut self,
        chunk: Axioms,
        tick: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        self.subs.extend(chunk.subs);
        for mut d in chunk.disjoint {
            // Compact in the same polled pass that emits bottom for operands
            // that coalesced during the merge.
            let mut kept = 0;
            for i in 0..d.len() {
                tick()?;
                if kept != 0 && d[kept - 1] == d[i] {
                    self.subs.push((d[i], BOTTOM));
                } else {
                    d[kept] = d[i];
                    kept += 1;
                }
            }
            d.truncate(kept);
            if d.len() >= 2 {
                self.disjoint.push(d);
            }
        }
        self.role_subs.extend(chunk.role_subs);
        self.chains.extend(chunk.chains);
        self.reflexive.extend(chunk.reflexive);
        self.functional.extend(chunk.functional);
        self.ranges.extend(chunk.ranges);
        self.keys.extend(chunk.keys);
        self.individuals.extend(chunk.individuals);
        self.classes.extend(chunk.classes);
        Ok(())
    }

    /// The bytes the normalized axioms take, roughly, from the lengths of the lists
    /// alone, so that a normalization can ask often.
    pub fn rough_bytes(&self) -> usize {
        self.subs.capacity() * 8
            + self.disjoint.capacity() * 40
            + self.role_subs.capacity() * 8
            + self.chains.capacity() * 48
            + self.reflexive.capacity() * 4
            + self.ranges.capacity() * 8
            + self.data_ranges.capacity() * 8
            + self.dt_ranges.capacity() * 8
            + self.dt_disjoint.capacity() * 8
            + self.functional.capacity() * 4
            + self.keys.capacity() * 72
            + self.individuals.capacity() * 4
            + self.classes.capacity() * 4
    }

    /// The bytes the normalized axioms take.
    pub fn bytes(&self) -> usize {
        self.bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }

    /// Like [`Axioms::bytes`], polling `tick` across variable-length tables.
    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = self.subs.capacity() * 8
            + self.disjoint.capacity() * std::mem::size_of::<Vec<Ex>>()
            + self.role_subs.capacity() * 8
            + self.chains.capacity() * std::mem::size_of::<(Vec<Role>, Role)>()
            + self.reflexive.capacity() * 4
            + self.ranges.capacity() * 8
            + self.data_ranges.capacity() * 8
            + self.dt_ranges.capacity() * 8
            + self.dt_disjoint.capacity() * 8
            + self.functional.capacity() * 4
            + self.keys.capacity() * std::mem::size_of::<Key>()
            + self.individuals.capacity() * 4
            + self.classes.capacity() * 4;
        for d in &self.disjoint {
            #[cfg(test)]
            super::admission_test::hit(super::admission_test::Point::DisjointBytes);
            tick(1)?;
            total += d.capacity() * std::mem::size_of::<Ex>();
        }
        for (c, _) in &self.chains {
            tick(1)?;
            total += c.capacity() * std::mem::size_of::<Role>();
        }
        for k in &self.keys {
            tick(1)?;
            total += (k.objects.capacity() + k.data.capacity()) * std::mem::size_of::<Role>();
        }
        if let Some(h) = &self.horn {
            total += h.bytes_poll(tick)?;
        }
        if let Some(d) = &self.dl {
            total += d.bytes_poll(tick)?;
        }
        Ok(total)
    }

    /// Logical input-size measure of the normalized axioms, independent of vector
    /// capacities.
    pub fn logical_bytes(&self) -> usize {
        self.subs.len() * 8
            + self
                .disjoint
                .iter()
                .map(|d| 24 + d.len() * 4)
                .sum::<usize>()
            + self.disjoint.len() * 24
            + self.role_subs.len() * 8
            + self
                .chains
                .iter()
                .map(|(c, _)| 32 + c.len() * 4)
                .sum::<usize>()
            + self.reflexive.len() * 4
            + self.ranges.len() * 8
            + self.data_ranges.len() * 8
            + self.dt_ranges.len() * 8
            + self.dt_disjoint.len() * 8
            + self.functional.len() * 4
            + self
                .keys
                .iter()
                .map(|k| 56 + (k.objects.len() + k.data.len()) * 4)
                .sum::<usize>()
            + self.individuals.len() * 4
            + self.classes.len() * 4
            + self.horn.as_ref().map_or(0, |h| h.logical_bytes())
            + self.dl.as_ref().map_or(0, |d| d.logical_bytes())
    }
}

/// Maps one axiom's logical content into the interner. `out` collects what it means,
/// and the answer says what of it the classifier may not fully take into account. An
/// axiom with an expression the classifier cannot represent adds nothing to `out`.
///
/// Every class of the axiom's signature is interned, and so met for the run: those the
/// normalization does not reach are interned from the signature.
pub fn normalize(ax: &AxiomKind, it: &mut Interner, out: &mut Axioms) -> Option<&'static str> {
    let normalized = normalize_axiom(ax, it, out);
    // A guarded resource stop is propagated by the caller, never interned/reported
    // as an unsupported literal or a successful stand-in.
    if it.ranges.check().is_err() {
        return None;
    }
    let (partial, whole) = match normalized {
        Ok((partial, whole)) => (partial, whole),
        Err(why) => (Some(why), false),
    };
    if !whole {
        intern_signature(ax, it);
    }
    partial
}

/// Whether the axiom is an inclusion in the top object property or the top data
/// property, `r ⊑ U`, whatever its subproperty expression: it holds of every ontology,
/// and the role table puts every role below a top property that another axiom names
/// (roadmap item 1282). The classifier takes it as an axiom of OWL 2 EL that adds
/// nothing, and does not intern the top property for it, so that it keeps no run from
/// the tiers that the top property closes.
pub fn top_inclusion(ax: &AxiomKind) -> bool {
    match ax {
        AxiomKind::SubObjectPropertyOf(_, sup) => {
            sup.named().as_str() == vocab::OWL_TOP_OBJECT_PROPERTY
        }
        AxiomKind::SubDataPropertyOf(_, sup) => sup.as_str() == vocab::OWL_TOP_DATA_PROPERTY,
        _ => false,
    }
}

/// The start of the interner's name for an anonymous individual ([`Interner::individual`]).
pub const ANONYMOUS: &str = "_:";

/// The interner's canonical `NamedIndividual` spelling for an anonymous individual,
/// allocated with exact string capacity.
pub fn anon_individual(a: &AnonymousIndividual) -> NamedIndividual {
    let mut s = String::with_capacity(ANONYMOUS.len() + a.label().len());
    s.push_str(ANONYMOUS);
    s.push_str(a.label());
    NamedIndividual::new(s)
}

/// Whether the interner's individual stands for an anonymous individual, which no answer
/// names.
pub fn is_anonymous(i: &NamedIndividual) -> bool {
    i.as_str().starts_with(ANONYMOUS)
}

/// Whether the axiom holds an individual outside its annotations, named or anonymous
/// (roadmap item 1281).
#[cfg(test)]
pub fn holds_individual(ax: &AxiomKind) -> bool {
    crate::model::Signature::names_individual(ax)
        || crate::profiles::individuals(ax)
            .iter()
            .any(|i| matches!(i, Individual::Anonymous(_)))
}

/// Whether the axiom holds an individual outside its annotations, named or anonymous
/// (roadmap item 1281), calling `tick` on the axiom and on every class expression visited
/// without allocating a signature set or individual list.
pub fn holds_individual_poll<E>(
    ax: &AxiomKind,
    tick: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    fn ce<E>(c: &ClassExpression, tick: &mut impl FnMut() -> Result<(), E>) -> Result<bool, E> {
        tick()?;
        use ClassExpression as C;
        match c {
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                for c in cs {
                    if ce(c, tick)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            C::ObjectComplementOf(f)
            | C::ObjectSomeValuesFrom(_, f)
            | C::ObjectAllValuesFrom(_, f)
            | C::ObjectMinCardinality(_, _, Some(f))
            | C::ObjectMaxCardinality(_, _, Some(f))
            | C::ObjectExactCardinality(_, _, Some(f)) => ce(f, tick),
            C::ObjectOneOf(is) => Ok(!is.is_empty()),
            C::ObjectHasValue(..) => Ok(true),
            _ => Ok(false),
        }
    }
    tick()?;
    use AxiomKind as K;
    match ax {
        K::Declaration(Entity::NamedIndividual(_)) => Ok(true),
        K::SubClassOf(a, b) => Ok(ce(a, tick)? || ce(b, tick)?),
        K::EquivalentClasses(cs) => {
            for c in cs {
                if ce(c, tick)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => {
            for c in cs.as_slice() {
                if ce(c, tick)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        K::ObjectPropertyDomain(_, c)
        | K::ObjectPropertyRange(_, c)
        | K::DataPropertyDomain(_, c)
        | K::HasKey(c, _, _) => ce(c, tick),
        K::ClassAssertion(..)
        | K::ObjectPropertyAssertion(..)
        | K::NegativeObjectPropertyAssertion(..)
        | K::DataPropertyAssertion(..)
        | K::NegativeDataPropertyAssertion(..) => Ok(true),
        K::SameIndividual(is) => Ok(!is.is_empty()),
        K::DifferentIndividuals(is) => Ok(!is.is_empty()),
        _ => Ok(false),
    }
}

/// Interns the classes of an axiom's signature, in the order of the classes and once
/// each. The classes are collected as borrowed names, so a class the axiom repeats costs
/// no copy of its IRI. A full collection is sorted and deduplicated in place before the
/// vector grows, and it grows only while more than half of it holds distinct classes, so
/// the collection stays within four times the axiom's distinct classes, and never above
/// one entry for each time the axiom names a class (roadmap item 1254).
pub fn intern_signature(ax: &AxiomKind, it: &mut Interner) {
    let mut classes: Vec<&Class> = Vec::new();
    crate::model::Signature::visit_classes_and_individuals(
        ax,
        &mut |c| {
            let cap = classes.capacity();
            if classes.len() == cap && cap > 0 {
                classes.sort_unstable();
                classes.dedup();
                if classes.len() > cap / 2 {
                    // the doubling that a push into the full vector takes
                    classes.reserve(cap + 1 - classes.len());
                }
            }
            classes.push(c);
        },
        &mut |_| {},
    );
    classes.sort_unstable();
    classes.dedup();
    for c in classes {
        it.class(c);
    }
}

/// A binary `EquivalentClasses(C ObjectOneOf(a₁ … aₖ))` axiom split into its EL
/// member assertions `ClassAssertion(C, aᵢ)` and its residual disjunctive direction
/// `SubClassOf(C ObjectOneOf(a₁ … aₖ))`, retaining borrowed references into the original
/// source axiom without cloning.
pub(super) struct NamedOneOfSplit<'a> {
    pub class: &'a Class,
    pub class_ce: &'a ClassExpression,
    pub members: &'a std::collections::BTreeSet<Individual>,
    pub members_ce: &'a ClassExpression,
    pub source: &'a AxiomKind,
}

/// Polling interval while scanning or emitting members of a wide `ObjectOneOf` split.
const SPLIT_ONE_OF_POLL_STEP: usize = 64;

/// Matches a binary `EquivalentClasses(C ObjectOneOf(a₁ … aₖ))` (in either operand order)
/// where `C` is an ordinary named class (not `owl:Thing` or `owl:Nothing`) and the
/// enumeration holds at least two distinct named individuals, polling `poll` while
/// scanning `members`.
pub(super) fn split_named_one_of_polled<'a, E>(
    ax: &'a AxiomKind,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<Option<NamedOneOfSplit<'a>>, E> {
    let AxiomKind::EquivalentClasses(cs) = ax else {
        return Ok(None);
    };
    if cs.len() != 2 {
        return Ok(None);
    }
    let mut iter = cs.iter();
    let (Some(a), Some(b)) = (iter.next(), iter.next()) else {
        return Ok(None);
    };
    let (class, class_ce, members, members_ce) = match (a, b) {
        (ClassExpression::Class(c), ClassExpression::ObjectOneOf(inds)) => (c, a, inds, b),
        (ClassExpression::ObjectOneOf(inds), ClassExpression::Class(c)) => (c, b, inds, a),
        _ => return Ok(None),
    };
    if class.as_str() == vocab::OWL_THING
        || class.as_str() == vocab::OWL_NOTHING
        || members.len() < 2
    {
        return Ok(None);
    }
    for (i, ind) in members.iter().enumerate() {
        if i.is_multiple_of(SPLIT_ONE_OF_POLL_STEP) {
            poll()?;
        }
        if !matches!(ind, Individual::Named(_)) {
            return Ok(None);
        }
    }
    Ok(Some(NamedOneOfSplit {
        class,
        class_ce,
        members,
        members_ce,
        source: ax,
    }))
}

/// Unpolled form of [`split_named_one_of_polled`], for contexts without a cancellation hook.
pub(super) fn split_named_one_of(ax: &AxiomKind) -> Option<NamedOneOfSplit<'_>> {
    match split_named_one_of_polled(ax, &mut || Ok::<(), std::convert::Infallible>(())) {
        Ok(split) => split,
        Err(never) => match never {},
    }
}

/// Emits the EL member assertions `aᵢ ⊑ C` of a matched [`NamedOneOfSplit`] into `it`
/// and `out`, pre-admitting each interner and vector growth through `admit` and polling
/// `poll` along wide enumerations.
pub(super) fn normalize_named_one_of_split<E>(
    split: &NamedOneOfSplit<'_>,
    it: &mut Interner,
    out: &mut Axioms,
    admit: &mut impl FnMut(&Interner, &Axioms, usize) -> Result<(), E>,
    overflow: impl Fn() -> E,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    poll()?;
    let class_grow = it.class_growth(split.class).ok_or_else(&overflow)?;
    admit(it, out, class_grow)?;
    let class_ex = it.class(split.class);
    for (i, ind) in split.members.iter().enumerate() {
        if i.is_multiple_of(SPLIT_ONE_OF_POLL_STEP) {
            poll()?;
        }
        let ind_grow = it.individual_growth(ind).ok_or_else(&overflow)?;
        let vec_ind_grow =
            super::dl_clause::vec_grow_bound(&out.individuals).ok_or_else(&overflow)?;
        let vec_sub_grow = super::dl_clause::vec_grow_bound(&out.subs).ok_or_else(&overflow)?;
        let extra = ind_grow
            .checked_add(vec_ind_grow)
            .and_then(|n| n.checked_add(vec_sub_grow))
            .ok_or_else(&overflow)?;
        admit(it, out, extra)?;
        let n = it.individual(ind);
        out.individuals.push(n);
        out.subs.push((n, class_ex));
    }
    Ok(())
}

/// [`normalize`], with an error for an axiom left out. Every branch interns all its
/// expressions before it adds to `out`, so that an error leaves `out` as it was. The
/// answer says, besides, whether the normalization interned every class of the axiom.
fn normalize_axiom(
    ax: &AxiomKind,
    it: &mut Interner,
    out: &mut Axioms,
) -> Result<(Option<&'static str>, bool), &'static str> {
    use AxiomKind as K;
    if top_inclusion(ax) {
        return Ok((None, true));
    }
    let mut partial: Option<&'static str> = None;
    let mut whole = true;
    fn ce(
        c: &ClassExpression,
        it: &mut Interner,
        partial: &mut Option<&'static str>,
    ) -> Result<Ex, &'static str> {
        let (e, p) = class_expression(c, it, 0)?;
        if partial.is_none() {
            *partial = p;
        }
        Ok(e)
    }
    match ax {
        K::Declaration(Entity::Class(c)) => {
            let e = it.class(c);
            out.classes.push(e);
        }
        K::Declaration(Entity::NamedIndividual(n)) => {
            it.nominal(n);
        }
        K::Declaration(_) => {}
        K::SubClassOf(a, b) => {
            let a = ce(a, it, &mut partial)?;
            let b = ce(b, it, &mut partial)?;
            out.subs.push((a, b));
        }
        K::EquivalentClasses(cs) => {
            if let Some(split) = split_named_one_of(ax) {
                debug_assert!(std::ptr::eq(split.source, ax));
                let class_ex = it.class(split.class);
                for ind in split.members {
                    let n = it.individual(ind);
                    out.individuals.push(n);
                    out.subs.push((n, class_ex));
                }
                partial = Some(OUTSIDE_EL_EXPRESSION);
            } else {
                let es: Vec<Ex> = cs
                    .iter()
                    .map(|c| ce(c, it, &mut partial))
                    .collect::<Result<_, _>>()?;
                for w in 0..es.len() {
                    let next = es[(w + 1) % es.len()];
                    if es[w] != next {
                        out.subs.push((es[w], next));
                    }
                }
            }
        }
        K::DisjointClasses(cs) => {
            let mut es: Vec<Ex> = cs
                .iter()
                .map(|c| ce(c, it, &mut partial))
                .collect::<Result<_, _>>()?;
            es.sort_unstable();
            for w in es.windows(2) {
                if w[0] == w[1] {
                    out.subs.push((w[0], BOTTOM));
                }
            }
            es.dedup();
            if es.len() >= 2 {
                out.disjoint.push(es);
            }
        }
        K::SubObjectPropertyOf(sub, sup) => {
            let Some(s) = object_role(sup, it) else {
                return Err(INVERSE_PROPERTIES);
            };
            match sub {
                SubObjectPropertyExpression::Expression(p) => {
                    let Some(r) = object_role(p, it) else {
                        return Err(INVERSE_PROPERTIES);
                    };
                    out.role_subs.push((r, s));
                }
                SubObjectPropertyExpression::Chain(ps) => {
                    let mut rs = Vec::with_capacity(ps.len());
                    for p in ps {
                        let Some(r) = object_role(p, it) else {
                            return Err(INVERSE_PROPERTIES);
                        };
                        rs.push(r);
                    }
                    // every chain is a subproperty of the top property
                    let trivial = sup.named().as_str() == vocab::OWL_TOP_OBJECT_PROPERTY;
                    if !trivial
                        && ps
                            .iter()
                            .any(|p| p.named().as_str() == vocab::OWL_TOP_OBJECT_PROPERTY)
                    {
                        partial = Some(TOP_CHAIN);
                    }
                    match rs.len() {
                        0 => {}
                        1 => out.role_subs.push((rs[0], s)),
                        _ if trivial => {}
                        _ => out.chains.push((rs, s)),
                    }
                }
            }
        }
        K::EquivalentObjectProperties(ps) => {
            let rs: Vec<Role> = ps.iter().filter_map(|p| object_role(p, it)).collect();
            for w in 0..rs.len() {
                let next = rs[(w + 1) % rs.len()];
                if rs[w] != next {
                    out.role_subs.push((rs[w], next));
                }
            }
        }
        K::TransitiveObjectProperty(p) => {
            if let Some(r) = object_role(p, it)
                && p.named().as_str() != vocab::OWL_TOP_OBJECT_PROPERTY
            {
                out.chains.push((vec![r, r], r));
            }
        }
        K::ReflexiveObjectProperty(p) => {
            if let Some(r) = object_role(p, it) {
                out.reflexive.push(r);
            }
        }
        K::ObjectPropertyDomain(p, c) => {
            if let Some(r) = object_role(p, it) {
                let c = ce(c, it, &mut partial)?;
                let e = it.node(Node::Exist(r, TOP));
                out.subs.push((e, c));
            } else {
                whole = false;
            }
        }
        K::ObjectPropertyRange(p, c) => {
            if let Some(r) = object_role(p, it) {
                let c = ce(c, it, &mut partial)?;
                out.ranges.push((r, c));
            } else {
                whole = false;
            }
        }
        K::SubDataPropertyOf(a, b)
            if (b.as_str() == vocab::OWL_BOTTOM_DATA_PROPERTY && it.dt_checker(a))
                || (a.as_str() == vocab::OWL_TOP_DATA_PROPERTY && it.dt_checker(b)) =>
        {
            return Err(DT_TOP);
        }
        K::EquivalentDataProperties(ps)
            if it.dt_run.is_some()
                && ps.iter().any(|p| it.dt_checker(p))
                && ps.iter().any(|p| {
                    matches!(
                        p.as_str(),
                        vocab::OWL_TOP_DATA_PROPERTY | vocab::OWL_BOTTOM_DATA_PROPERTY
                    )
                }) =>
        {
            return Err(DT_TOP);
        }
        K::DataPropertyDomain(d, _)
        | K::DataPropertyRange(d, _)
        | K::FunctionalDataProperty(d)
        | K::DataPropertyAssertion(d, _, _)
        | K::NegativeDataPropertyAssertion(d, _, _)
            if it.dt_run.is_some() && d.as_str() == vocab::OWL_TOP_DATA_PROPERTY =>
        {
            return Err(DT_TOP);
        }
        K::DataPropertyDomain(d, c) if it.dt_checker(d) => {
            let c = ce(c, it, &mut partial)?;
            let e = it.dt_node(d, true, 1, DtRanges::FULL);
            out.subs.push((e, c));
        }
        K::DataPropertyRange(d, range) if it.dt_checker(d) => {
            let x = it.dt_range(range)?;
            let r = it.role(RoleName::Data(d.clone()));
            out.dt_ranges.push((r, x));
        }
        K::FunctionalDataProperty(d) if it.dt_checker(d) => {
            let r = it.role(RoleName::Data(d.clone()));
            out.functional.push(r);
        }
        K::DataPropertyAssertion(d, a, v) if it.dt_checker(d) => {
            let x = it.dt_literal(v)?;
            let e = it.dt_node(d, true, 1, x);
            let a = it.individual(a);
            out.individuals.push(a);
            out.subs.push((a, e));
        }
        // ¬d(a, v) is `{a} ⊑ ∀d.¬{v}`, which is `{a} ⊑ ≤ 0 d.{v}`
        K::NegativeDataPropertyAssertion(d, a, v) if it.dt_checker(d) => {
            let x = it.dt_literal(v)?;
            let e = it.dt_node(d, false, 0, x);
            let a = it.individual(a);
            out.individuals.push(a);
            out.subs.push((a, e));
        }
        K::SubDataPropertyOf(a, b) => {
            let a = it.role(RoleName::Data(a.clone()));
            let b = it.role(RoleName::Data(b.clone()));
            out.role_subs.push((a, b));
        }
        K::EquivalentDataProperties(ps) => {
            let rs: Vec<Role> = ps
                .iter()
                .map(|p| it.role(RoleName::Data(p.clone())))
                .collect();
            for w in 0..rs.len() {
                let next = rs[(w + 1) % rs.len()];
                if rs[w] != next {
                    out.role_subs.push((rs[w], next));
                }
            }
        }
        K::DataPropertyDomain(d, c) => {
            let c = ce(c, it, &mut partial)?;
            let r = it.role(RoleName::Data(d.clone()));
            let top = it.val(DataVal::TOP);
            it.ranges.check().map_err(|_| NUMERIC_HALTED)?;
            let e = it.node(Node::DataSome(r, top));
            out.subs.push((e, c));
        }
        K::DataPropertyRange(d, range) => {
            let r = it.role(RoleName::Data(d.clone()));
            let (v, opaque) = it.ranges.range(range);
            it.ranges.check().map_err(|_| NUMERIC_HALTED)?;
            if opaque {
                partial = Some(OPAQUE);
            }
            let v = it.val(v);
            it.ranges.check().map_err(|_| NUMERIC_HALTED)?;
            out.data_ranges.push((r, v));
        }
        K::FunctionalDataProperty(d) => {
            let r = it.role(RoleName::Data(d.clone()));
            out.functional.push(r);
        }
        // the definitions are read before the axioms, and the data ranges that name a
        // defined datatype stand for its definition
        K::DatatypeDefinition(d, range) => {
            if it
                .dt_run
                .as_ref()
                .is_some_and(|run| run.defs.map().get(d).map(std::sync::Arc::as_ref) != Some(range))
            {
                partial = Some(DT_SUPERSEDED);
            }
            if it.ranges.range(range).1 {
                partial = Some(OPAQUE);
            }
            it.ranges.check().map_err(|_| NUMERIC_HALTED)?;
        }
        K::HasKey(c, ops, dps) => {
            let class = ce(c, it, &mut partial)?;
            // the keys read the lattice's values, not the checker's atoms
            if dps.iter().any(|d| it.dt_checker(d)) {
                partial = Some(DT_KEY);
            }
            let mut objects = Vec::with_capacity(ops.len());
            for p in ops {
                let Some(r) = object_role(p, it) else {
                    return Err(INVERSE_PROPERTIES);
                };
                objects.push(r);
            }
            let data = dps
                .iter()
                .map(|d| it.role(RoleName::Data(d.clone())))
                .collect();
            out.keys.push(Key {
                class,
                objects,
                data,
            });
        }
        K::ClassAssertion(c, i) => {
            let c = ce(c, it, &mut partial)?;
            let n = it.individual(i);
            out.individuals.push(n);
            out.subs.push((n, c));
        }
        K::ObjectPropertyAssertion(p, a, b) => {
            if let Some(r) = object_role(p, it) {
                let a = it.individual(a);
                let b = it.individual(b);
                let e = it.node(Node::Exist(r, b));
                out.individuals.push(a);
                out.individuals.push(b);
                out.subs.push((a, e));
            }
        }
        // ¬p(a, b) is {a} ⊓ ∃p.{b} ⊑ ⊥
        K::NegativeObjectPropertyAssertion(p, a, b) => {
            let Some(r) = object_role(p, it) else {
                return Err(INVERSE_PROPERTIES);
            };
            let a = it.individual(a);
            let b = it.individual(b);
            let e = it.node(Node::Exist(r, b));
            let both = it.conj(a, e);
            out.individuals.push(a);
            out.individuals.push(b);
            out.subs.push((both, BOTTOM));
        }
        K::DataPropertyAssertion(d, a, v) => {
            let r = it.role(RoleName::Data(d.clone()));
            let a = it.individual(a);
            let (v, opaque) = it.ranges.literal(v);
            it.ranges.check().map_err(|_| NUMERIC_HALTED)?;
            if opaque {
                partial = Some(OPAQUE);
            }
            let v = it.val(v);
            it.ranges.check().map_err(|_| NUMERIC_HALTED)?;
            let e = it.node(Node::DataSome(r, v));
            out.individuals.push(a);
            out.subs.push((a, e));
        }
        K::NegativeDataPropertyAssertion(d, a, v) => {
            let r = it.role(RoleName::Data(d.clone()));
            let a = it.individual(a);
            let (v, opaque) = it.ranges.literal(v);
            it.ranges.check().map_err(|_| NUMERIC_HALTED)?;
            if opaque {
                partial = Some(OPAQUE);
            }
            let v = it.val(v);
            it.ranges.check().map_err(|_| NUMERIC_HALTED)?;
            let e = it.node(Node::DataSome(r, v));
            let both = it.conj(a, e);
            out.individuals.push(a);
            out.subs.push((both, BOTTOM));
        }
        K::SameIndividual(is) => {
            let es: Vec<Ex> = is.iter().map(|i| it.individual(i)).collect();
            out.individuals.extend(es.iter().copied());
            for w in 0..es.len() {
                let next = es[(w + 1) % es.len()];
                if es[w] != next {
                    out.subs.push((es[w], next));
                }
            }
        }
        K::DifferentIndividuals(is) => {
            let mut es: Vec<Ex> = is.iter().map(|i| it.individual(i)).collect();
            es.sort_unstable();
            let mut prev_dup: Option<Ex> = None;
            for w in es.windows(2) {
                if w[0] == w[1] && prev_dup != Some(w[0]) {
                    out.subs.push((w[0], BOTTOM));
                    prev_dup = Some(w[0]);
                }
            }
            es.dedup();
            out.individuals.extend(es.iter().copied());
            if es.len() >= 2 {
                out.disjoint.push(es);
            }
        }
        // annotations carry no logical content
        K::AnnotationAssertion(..)
        | K::SubAnnotationPropertyOf(..)
        | K::AnnotationPropertyDomain(..)
        | K::AnnotationPropertyRange(..) => {}
        // the profile check leaves the remaining types out of OWL 2 EL
        _ => whole = false,
    }
    Ok((partial, whole))
}

/// Why an axiom with a chain through the top object property is used in part: the
/// classifier composes links, and the top property links every pair.
pub(super) const TOP_CHAIN: &str = "property chains through the top object property";
/// Why an axiom with a literal or a datatype that the classifier cannot compare is used
/// in part: it is an atom that only equals itself.
pub const OPAQUE: &str = "literals and datatypes without values the classifier compares";

fn object_role(p: &ObjectPropertyExpression, it: &mut Interner) -> Option<Role> {
    match p {
        ObjectPropertyExpression::Property(p) => Some(it.object_role(p)),
        ObjectPropertyExpression::InverseOf(_) => None,
    }
}

/// The deepest nesting of class expressions that normalization follows, as the reverse
/// mapping bounds it.
pub(super) const MAX_DEPTH: usize = 256;
const NUMERIC_HALTED: &str = "numeric construction halted";
/// A restriction over the top data property, or an axiom that makes a checker property
/// universal or empty, in a run with checker components. The top data property
/// reaches each component, which the checker reads one at a time.
pub const DT_TOP: &str =
    "a data restriction or axiom over the top or bottom data property beside the datatype checker";
/// A key over a property of a checker component, whose values the worlds do not compare.
pub const DT_KEY: &str = "a key over a data property that the datatype checker takes";
/// A duplicate datatype definition superseded by another definition of the same datatype.
pub(super) const DT_SUPERSEDED: &str =
    "another definition of the same datatype supersedes this one";
/// A class expression exceeding [`MAX_DEPTH`].
pub(super) const NESTED_TOO_DEEPLY: &str = "class expressions nested too deeply";
/// An object property expression using an inverse property outside OWL 2 EL.
pub(super) const INVERSE_PROPERTIES: &str = "inverse properties";
/// An empty nominal enumeration.
pub(super) const EMPTY_ENUMERATION: &str = "an empty enumeration";
/// A class expression outside OWL 2 EL.
pub(super) const OUTSIDE_EL_EXPRESSION: &str = "a class expression outside OWL 2 EL";

/// The interned form of a class expression and, when the classifier may miss some of
/// its consequences, why. An expression the classifier cannot represent is an error
/// with the reason, and the axiom that holds it is left out: no stand-in for it is sound
/// on both sides of a subsumption.
// SAFETY: `.text.sparkles_idx` is a valid Linux ELF executable `.text.*` input section.
#[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_idx"))]
pub fn class_expression(
    c: &ClassExpression,
    it: &mut Interner,
    depth: usize,
) -> Result<(Ex, Option<&'static str>), &'static str> {
    use ClassExpression as C;
    if depth > MAX_DEPTH {
        return Err(NESTED_TOO_DEEPLY);
    }
    Ok(match c {
        C::Class(c) => (it.class(c), None),
        C::ObjectIntersectionOf(cs) => {
            let mut partial = None;
            let mut es: Vec<Ex> = cs
                .iter()
                .map(|c| {
                    let (e, p) = class_expression(c, it, depth + 1)?;
                    partial = partial.or(p);
                    Ok(e)
                })
                .collect::<Result<_, &'static str>>()?;
            es.sort_unstable();
            es.dedup();
            es.retain(|&e| e != TOP);
            if es.contains(&BOTTOM) {
                return Ok((BOTTOM, partial));
            }
            match es.len() {
                0 => (TOP, partial),
                1 => (es[0], partial),
                _ if it.chunk => (it.and(es, false), partial),
                _ => (it.fold_conj(&mut es), partial),
            }
        }
        C::ObjectSomeValuesFrom(p, f) => {
            let (f, partial) = class_expression(f, it, depth + 1)?;
            match p {
                ObjectPropertyExpression::Property(p)
                    if p.as_str() == vocab::OWL_BOTTOM_OBJECT_PROPERTY =>
                {
                    (BOTTOM, partial)
                }
                ObjectPropertyExpression::Property(p) => {
                    let r = it.object_role(p);
                    if f == BOTTOM {
                        return Ok((BOTTOM, partial));
                    }
                    (it.node(Node::Exist(r, f)), partial)
                }
                ObjectPropertyExpression::InverseOf(_) => return Err(INVERSE_PROPERTIES),
            }
        }
        C::ObjectHasValue(p, i) => {
            let f = it.individual(i);
            match p {
                ObjectPropertyExpression::Property(p) => {
                    let r = it.object_role(p);
                    (it.node(Node::Exist(r, f)), None)
                }
                ObjectPropertyExpression::InverseOf(_) => return Err(INVERSE_PROPERTIES),
            }
        }
        C::ObjectOneOf(is) if is.len() == 1 => match is.iter().next() {
            Some(i) => (it.individual(i), None),
            None => return Err(EMPTY_ENUMERATION),
        },
        C::ObjectHasSelf(ObjectPropertyExpression::Property(p)) => {
            let r = it.object_role(p);
            (it.node(Node::SelfLoop(r)), None)
        }
        C::DataSomeValuesFrom(ps, _) | C::DataAllValuesFrom(ps, _)
            if ps.len() == 1
                && it.dt_run.is_some()
                && ps[0].as_str() == vocab::OWL_TOP_DATA_PROPERTY =>
        {
            return Err(DT_TOP);
        }
        C::DataHasValue(d, _)
            if it.dt_run.is_some() && d.as_str() == vocab::OWL_TOP_DATA_PROPERTY =>
        {
            return Err(DT_TOP);
        }
        C::DataSomeValuesFrom(ps, r) if ps.len() == 1 && it.dt_checker(&ps[0]) => {
            let x = it.dt_range(r)?;
            (it.dt_node(&ps[0], true, 1, x), None)
        }
        C::DataHasValue(d, l) if it.dt_checker(d) => {
            let x = it.dt_literal(l)?;
            (it.dt_node(d, true, 1, x), None)
        }
        C::DataSomeValuesFrom(ps, r) if ps.len() == 1 => {
            let role = it.role(RoleName::Data(ps[0].clone()));
            let (v, opaque) = it.ranges.range(r);
            it.ranges.check().map_err(|_| NUMERIC_HALTED)?;
            let v = it.val(v);
            it.ranges.check().map_err(|_| NUMERIC_HALTED)?;
            (it.node(Node::DataSome(role, v)), opaque.then_some(OPAQUE))
        }
        C::DataHasValue(d, l) => {
            let role = it.role(RoleName::Data(d.clone()));
            let (v, opaque) = it.ranges.literal(l);
            it.ranges.check().map_err(|_| NUMERIC_HALTED)?;
            let v = it.val(v);
            it.ranges.check().map_err(|_| NUMERIC_HALTED)?;
            (it.node(Node::DataSome(role, v)), opaque.then_some(OPAQUE))
        }
        // outside OWL 2 EL: the profile check has already left the axiom out
        _ => return Err(OUTSIDE_EL_EXPRESSION),
    })
}

/// A slice of one of the index's flat arrays.
#[derive(Clone, Copy, Default, Debug)]
#[cfg_attr(test, derive(PartialEq, Eq))]
struct Span {
    start: u32,
    len: u32,
}

/// The fewest propagations of one filler that the index also keeps as a shared list. A
/// shorter list costs a context less to copy than the shared count costs four workers.
pub(super) const SHARED_EXIST: usize = 512;

/// The index and contexts share this allocation. Its last reader releases
/// the charge even when the index that created it has already gone away.
pub(super) struct SharedExist {
    pub(super) entries: Box<[(Role, Ex)]>,
    live: Arc<AtomicUsize>,
}

impl SharedExist {
    fn bytes(entries: &[(Role, Ex)]) -> usize {
        arc_payload_bytes::<Self>().unwrap() + size_of_val(entries)
    }
}

impl Drop for SharedExist {
    fn drop(&mut self) {
        self.live
            .fetch_sub(Self::bytes(&self.entries), Ordering::Relaxed);
    }
}

impl Span {
    #[inline]
    fn of<T>(self, v: &[T]) -> &[T] {
        &v[self.start as usize..(self.start + self.len) as usize]
    }
}

/// What a context needs when it derives an expression, in one record so that a new
/// subsumer costs one lookup: the expression, the context of its filler when it is an
/// existential restriction, and the spans of its rules in the flat arrays.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(test, derive(PartialEq, Eq))]
pub struct Head {
    pub node: Node,
    /// for an existential restriction, the context of its filler, which includes the
    /// role's range when the restriction occurs positively; for a data restriction, the
    /// index in [`Index::vals`] of its range met with the role's data range
    pub succ: Ex,
    told: Span,
    conj: Span,
    exist: Span,
    disj: Span,
    /// whether the expression occurs in a positive position of a normalized axiom, a
    /// disjunctive clause's head, a role's range or a conclusion of the algebraic
    /// cardinality rules
    pub pos: bool,
}

/// The rules each expression triggers.
#[derive(Default)]
pub struct Index {
    pub(super) top_chain: Option<super::top_chain::Rules>,
    /// Keeps the numeric accounting root alive without billing each alias.
    pub(super) numeric_ledger: Option<std::sync::Arc<super::numeric::NumericLedger>>,
    /// by expression
    heads: Vec<Head>,
    /// told superexpressions
    told: Vec<Ex>,
    /// for an operand, its partner and the negative intersection they form
    conj: Vec<(Ex, Ex)>,
    /// for a filler, the role and the negative existential restriction
    exist: Vec<(Role, Ex)>,
    /// the lists of `exist` of at least [`SHARED_EXIST`] entries, by filler, which the
    /// contexts that hold no other propagation read in place of a copy
    exist_shared: FxHashMap<Ex, Arc<SharedExist>>,
    /// for a member, the disjointness sets it is in
    disjoint: Vec<u32>,
    /// negative `ObjectHasSelf` restrictions: the role and the expression
    pub selfs: Vec<(Role, Ex)>,
    pub roles: Roles,
    /// the data ranges, by index
    pub vals: Vec<DataVal>,
    /// the negative data restrictions by role: the range and the expression
    pub neg_data: FxHashMap<Role, Vec<(u32, Ex)>>,
    /// the negative existential restrictions on a universal role, which hold everywhere
    /// once their filler has an instance: the filler and the expression
    pub universal: Vec<(Ex, Ex)>,
    pub keys: Vec<Key>,
    /// the expressions of the individuals
    pub nominals: Vec<Ex>,
    /// the expressions of the anonymous individuals among them, sorted, which a key does
    /// not bind (roadmap item 1281)
    pub anonymous: Vec<Ex>,
    /// whether a link to an individual can close a loop that a negative `ObjectHasSelf`
    /// reads
    pub nominal_selfs: bool,
    /// the top object and data roles, when the axioms use them
    pub tops: [Option<Role>; 2],
    /// what the Horn rules read, when the run takes axioms outside OWL 2 EL
    pub horn: Option<Box<super::horn::HornIx>>,
    /// what the rules of Tier D read, when the run takes disjunctive axioms
    pub dl: Option<Box<super::dl_rules::DlIx>>,
    /// what the checker's rule reads, when the run has checker components, whose atoms
    /// no other run's contexts read
    pub dt: Option<Box<super::dt_sat::DtIx>>,
    /// the occurrence counts that let a kept OWL 2 EL run patch the index in place
    /// (roadmap item 1365), kept only beside the run's normalized axioms
    pub(super) counts: Option<Box<patch::Counts>>,
}

impl Index {
    /// Whether `r` is above a top role, so that it relates every pair of elements.
    pub fn is_universal(&self, r: Role) -> bool {
        self.tops.iter().flatten().any(|&t| self.roles.sub(t, r))
    }

    /// Whether `e` is the expression of a named individual, which a key binds: a nominal
    /// that is not an anonymous individual's.
    pub fn named_nominal(&self, e: Ex) -> bool {
        matches!(self.head(e).node, Node::Nominal(_)) && self.anonymous.binary_search(&e).is_err()
    }

    /// Number of expression heads stored in this index.
    pub(super) fn head_len(&self) -> usize {
        self.heads.len()
    }

    /// Whether this index belongs to the pure EL+ fragment supported by differential
    /// additive saturation without clearing existing contexts.
    pub(super) fn additive_el_compatible(&self) -> bool {
        self.horn.is_none()
            && self.dl.is_none()
            && self.dt.is_none()
            && self.top_chain.is_none()
            && self.tops.iter().all(Option::is_none)
            && self.universal.is_empty()
            && self.neg_data.is_empty()
            && !self.roles.any_empty
            && !self.roles.any_functional
            && self.roles.data_range.iter().all(Option::is_none)
    }
}

#[cfg(test)]
impl Index {
    pub(super) fn head_count(&self) -> usize {
        self.heads.len()
    }

    /// The fixture may replace only key records after a production index build.
    pub(super) fn assert_key_fixture_equivalent(&self, expected: &Index) {
        let Index {
            numeric_ledger: a_ledger,
            heads: a_heads,
            told: a_told,
            conj: a_conj,
            exist: a_exist,
            exist_shared: _,
            disjoint: a_disjoint,
            selfs: a_selfs,
            roles: a_roles,
            vals: a_vals,
            neg_data: a_neg_data,
            universal: a_universal,
            keys: a_keys,
            nominals: a_nominals,
            anonymous: a_anonymous,
            nominal_selfs: a_nominal_selfs,
            tops: a_tops,
            horn: a_horn,
            dl: a_dl,
            dt: a_dt,
            top_chain: a_top_chain,
            counts: _,
        } = self;
        let Index {
            numeric_ledger: b_ledger,
            heads: b_heads,
            told: b_told,
            conj: b_conj,
            exist: b_exist,
            exist_shared: _,
            disjoint: b_disjoint,
            selfs: b_selfs,
            roles: b_roles,
            vals: b_vals,
            neg_data: b_neg_data,
            universal: b_universal,
            keys: b_keys,
            nominals: b_nominals,
            anonymous: b_anonymous,
            nominal_selfs: b_nominal_selfs,
            tops: b_tops,
            horn: b_horn,
            dl: b_dl,
            dt: b_dt,
            top_chain: b_top_chain,
            counts: _,
        } = expected;
        assert!(a_top_chain.is_none() && b_top_chain.is_none());
        assert_eq!(a_dt.is_some(), b_dt.is_some());
        match (a_ledger, b_ledger) {
            (None, None) => {}
            (Some(a), Some(b)) => {
                assert!(
                    std::sync::Arc::ptr_eq(a, b),
                    "fixture Index ledger roots differ"
                );
                assert!(
                    std::sync::Arc::downgrade(a).upgrade().is_some(),
                    "fixture Index ledger is not live"
                );
            }
            _ => panic!("fixture Index ledger presence differs from production reference"),
        }
        assert_eq!(a_heads.len(), b_heads.len(), "fixture heads");
        let span = |s: &Span| {
            let Span { start, len } = s;
            (*start, *len)
        };
        for (a, b) in a_heads.iter().zip(b_heads) {
            let Head {
                node: an,
                succ: asucc,
                told: at,
                conj: ac,
                exist: ae,
                disj: ad,
                pos: apos,
            } = a;
            let Head {
                node: bn,
                succ: bsucc,
                told: bt,
                conj: bc,
                exist: be,
                disj: bd,
                pos: bpos,
            } = b;
            assert_eq!(
                (an, asucc, span(at), span(ac), span(ae), span(ad), apos),
                (bn, bsucc, span(bt), span(bc), span(be), span(bd), bpos),
                "fixture head content"
            );
        }
        assert_eq!(a_told, b_told, "fixture told");
        assert_eq!(a_conj, b_conj, "fixture conjunctions");
        assert_eq!(a_exist, b_exist, "fixture existentials");
        assert_eq!(a_disjoint, b_disjoint, "fixture disjoint sets");
        assert_eq!(a_selfs, b_selfs, "fixture selfs");
        let Roles {
            sup: a_sup,
            comp: a_comp,
            right: a_right,
            left: a_left,
            reflexive: a_reflexive,
            range: a_range,
            data_range: a_data_range,
            functional: a_functional,
            any_functional: a_any_functional,
            empty: a_empty,
            any_empty: a_any_empty,
            inv: a_inv,
            clash: a_clash,
            linear: a_linear,
        } = a_roles;
        let Roles {
            sup: b_sup,
            comp: b_comp,
            right: b_right,
            left: b_left,
            reflexive: b_reflexive,
            range: b_range,
            data_range: b_data_range,
            functional: b_functional,
            any_functional: b_any_functional,
            empty: b_empty,
            any_empty: b_any_empty,
            inv: b_inv,
            clash: b_clash,
            linear: b_linear,
        } = b_roles;
        assert_eq!(a_any_functional, b_any_functional, "fixture any_functional");
        assert_eq!(
            (
                a_sup,
                a_comp,
                a_right,
                a_left,
                a_reflexive,
                a_range,
                a_data_range,
                a_functional,
                a_empty,
                a_any_empty,
                a_inv,
                a_clash
            ),
            (
                b_sup,
                b_comp,
                b_right,
                b_left,
                b_reflexive,
                b_range,
                b_data_range,
                b_functional,
                b_empty,
                b_any_empty,
                b_inv,
                b_clash
            ),
            "fixture role content"
        );
        assert_eq!(a_linear, b_linear, "fixture linear chains");
        assert_eq!(a_vals, b_vals, "fixture values");
        assert_eq!(a_neg_data, b_neg_data, "fixture negative data");
        assert_eq!(a_universal, b_universal, "fixture universal facts");
        assert_eq!(a_keys, b_keys, "fixture original keys including duplicates");
        assert_eq!(a_nominals, b_nominals, "fixture nominals");
        assert_eq!(a_anonymous, b_anonymous, "fixture anonymous individuals");
        assert_eq!(a_nominal_selfs, b_nominal_selfs, "fixture nominal selfs");
        assert_eq!(a_tops, b_tops, "fixture top roles");
        assert!(
            a_horn.is_none() && b_horn.is_none(),
            "fixture requires no Horn index"
        );
        assert!(
            a_dl.is_none() && b_dl.is_none(),
            "fixture requires no DL index"
        );
    }
}

const NO_HEAD: Head = Head {
    node: Node::Top,
    succ: TOP,
    told: Span { start: 0, len: 0 },
    conj: Span { start: 0, len: 0 },
    exist: Span { start: 0, len: 0 },
    disj: Span { start: 0, len: 0 },
    pos: false,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::classify) enum SpanGuard {
    DisjointSets,
    DisjointMembers,
    GroupTable,
}

#[cfg(test)]
thread_local! {
    /// Synthetic extra entries added to a selected full-build flat-array length guard so
    /// tests can exercise a specific `u32` overflow refusal through [`Index::build_counted`]
    /// and the patch-fallback path without allocating 4 GiB+ of pairs.
    pub(in crate::classify) static BUILD_SPAN_EXTRA: Cell<Option<(SpanGuard, usize)>> =
        const { Cell::new(None) };
    /// Records which span length guard last refused a layout during tests.
    pub(in crate::classify) static LAST_SPAN_REFUSAL: Cell<Option<SpanGuard>> =
        const { Cell::new(None) };
}

fn span_overflow(guard: SpanGuard) -> Halt {
    #[cfg(not(test))]
    let _ = guard;
    #[cfg(test)]
    LAST_SPAN_REFUSAL.with(|c| c.set(Some(guard)));
    Halt::Memory(usize::MAX)
}

/// Checks that `len` flat-array entries fit within 32-bit [`Span`] addressing
/// (`start + len <= u32::MAX`), returning a controlled size refusal otherwise.
fn checked_span_len(len: usize, guard: SpanGuard) -> Result<u32, Halt> {
    #[cfg(test)]
    let len = {
        let extra = BUILD_SPAN_EXTRA
            .with(Cell::get)
            .and_then(|(target, n)| (target == guard).then_some(n))
            .unwrap_or(0);
        let Some(v) = len.checked_add(extra) else {
            return Err(span_overflow(guard));
        };
        v
    };
    let Ok(len) = u32::try_from(len) else {
        return Err(span_overflow(guard));
    };
    Ok(len)
}

/// Sums entry counts and refuses totals that cannot be addressed by 32-bit [`Span`]
/// offsets (`> u32::MAX`) with `Halt::Memory(usize::MAX)`. Polls `stop` every
/// [`patch::POLL_STEP`] items and returns `Halt::Stopped` when cancelled.
fn checked_span_total(
    lengths: impl IntoIterator<Item = usize>,
    stop: &dyn Fn() -> bool,
) -> Result<usize, Halt> {
    let mut total = 0usize;
    for (i, len) in lengths.into_iter().enumerate() {
        if i.is_multiple_of(patch::POLL_STEP) && stop() {
            return Err(Halt::Stopped);
        }
        let Some(next) = total.checked_add(len) else {
            return Err(span_overflow(SpanGuard::DisjointMembers));
        };
        total = next;
    }
    checked_span_len(total, SpanGuard::DisjointMembers)?;
    Ok(total)
}

/// Converts per-head entry counts into checked 32-bit [`Span`] offsets and rewrites
/// `counts` in place to each head's write cursor. Returns `Err(Halt::Memory(usize::MAX))`
/// if any cumulative offset would exceed `u32::MAX`.
fn assign_group_spans(
    counts: &mut [u32],
    span: impl Fn(&mut Head) -> &mut Span,
    heads: &mut [Head],
) -> Result<u32, Halt> {
    let mut at = 0u32;
    for (k, c) in counts.iter_mut().enumerate() {
        let end = at.checked_add(*c).ok_or(Halt::Memory(usize::MAX))?;
        *span(&mut heads[k]) = Span {
            start: if *c == 0 { 0 } else { at },
            len: *c,
        };
        let start = at;
        at = end;
        *c = start;
    }
    Ok(at)
}

/// The most workers, and so tiles, of a frozen table build.
pub(super) const MAX_TILES: usize = 16;
const TILE_MIN: usize = if cfg!(test) { 128 } else { 16_384 };

fn table_workers(limits: Option<&super::Limits>, len: usize) -> usize {
    limits.map_or(1, |l| {
        super::threads_of(l)
            .min(MAX_TILES)
            .min(len / TILE_MIN)
            .max(1)
    })
}

#[cfg(test)]
thread_local! {
    static REFUSE_FROZEN_AFTER: Cell<Option<usize>> = const { Cell::new(None) };
}

fn spawn_frozen<'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    job: impl FnOnce() + Send + 'scope,
) -> std::io::Result<()> {
    #[cfg(test)]
    if let Some(left) = REFUSE_FROZEN_AFTER.get() {
        if left == 0 {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        REFUSE_FROZEN_AFTER.set(Some(left - 1));
    }
    std::thread::Builder::new()
        .spawn_scoped(scope, job)
        .map(|_| ())
}

/// A failed spawn consumes its closure. Keep the jobs in bounded stack
/// slots and send only a shared reference, so the caller can take the
/// same disjoint slices on refusal. The scope joins all accepted jobs.
/// No worker calls the interner, the assembly work counter or a caller hook.
/// Keep the polling path for deadlines and cancellable builds.
fn frozen_scope<F: FnOnce() + Send>(dispatch: impl FnOnce(&mut dyn FnMut(F))) {
    let mut slots = [const { parking_lot::Mutex::new(None) }; MAX_TILES];
    std::thread::scope(|scope| {
        let mut slots = slots.iter_mut();
        dispatch(&mut |job| {
            let slot = slots.next().expect("at most MAX_TILES frozen jobs");
            *slot.get_mut() = Some(job);
            let slot = &*slot;
            let run = move || {
                let job = slot.lock().take().expect("one runner per frozen job");
                job();
            };
            if spawn_frozen(scope, run).is_err() {
                run();
            }
        });
    });
}

pub(super) fn frozen_chunks<T: Send>(
    items: &mut [T],
    workers: usize,
    f: impl Fn(usize, &mut [T]) + Sync,
) {
    let size = items.len().div_ceil(workers);
    frozen_scope(|submit| {
        for (i, chunk) in items.chunks_mut(size).enumerate() {
            let f = &f;
            submit(move || f(i * size, chunk));
        }
    });
}

fn exact_vec<T>(n: usize) -> Result<Vec<T>, Halt> {
    let mut v = Vec::new();
    v.try_reserve_exact(n)
        .map_err(|_| Halt::Memory(usize::MAX))?;
    Ok(v)
}

/// Partition one source chunk in place. Only tables sorted within each head
/// may use this unstable permutation. Each worker keeps one small histogram.
type TileOffsets = [usize; MAX_TILES + 1];

fn partition_postings<T>(pairs: &mut [(Ex, T)], width: usize, offsets: &mut TileOffsets) {
    let tile = |k: Ex| k as usize / width;
    for &(k, _) in pairs.iter() {
        offsets[tile(k) + 1] += 1;
    }
    for i in 1..offsets.len() {
        offsets[i] += offsets[i - 1];
    }
    let mut next = *offsets;
    for i in 0..MAX_TILES {
        while next[i] < offsets[i + 1] {
            let j = tile(pairs[next[i]].0);
            if i != j {
                pairs.swap(next[i], next[j]);
            }
            next[j] += 1;
        }
    }
}

/// Told pairs already have canonical order. Other inputs are disposable
/// builder arrays. Route them by head range and use the destination spans
/// themselves as counts and cursors. The checked total bounds every local
/// count, prefix sum and cursor, including one head owning the entire table.
fn frozen_group<T: Copy + Ord + Send + Sync>(
    pairs: &mut [(Ex, T)],
    heads: &mut [Head],
    span: fn(&mut Head) -> &mut Span,
    ordered: bool,
    workers: usize,
    storage: &mut Option<super::numeric::ScratchGuard>,
    tick: &impl Fn(usize) -> Result<(), Halt>,
) -> Result<Vec<T>, Halt> {
    checked_span_len(pairs.len(), SpanGuard::GroupTable)?;
    tick(3 * pairs.len() + 2 * heads.len())?;
    debug_assert!((2..=MAX_TILES).contains(&workers));
    let width = heads.len().div_ceil(workers);
    let chunk = pairs.len().div_ceil(workers);
    let rows = if ordered {
        0
    } else {
        pairs.len().div_ceil(chunk)
    };
    let scratch = rows * size_of::<TileOffsets>();
    let bytes = pairs
        .len()
        .checked_mul(size_of::<T>())
        .ok_or(Halt::Memory(usize::MAX))?;
    if let Some(g) = storage {
        g.grow(bytes.checked_add(scratch).ok_or(Halt::Memory(usize::MAX))?)
            .map_err(dt_fires_halt)?;
    }
    let mut out = Vec::new();
    let mut offsets = Vec::new();
    if out.try_reserve_exact(pairs.len()).is_err() || offsets.try_reserve_exact(rows).is_err() {
        drop((out, offsets));
        if let Some(g) = storage {
            g.release(bytes + scratch);
        }
        return Err(Halt::Memory(usize::MAX));
    }
    out.resize(pairs.len(), pairs[0].1);
    offsets.resize(rows, [0; MAX_TILES + 1]);
    if !ordered {
        frozen_scope(|submit| {
            for (part, hist) in pairs.chunks_mut(chunk).zip(&mut offsets) {
                submit(move || partition_postings(part, width, hist));
            }
        });
    }
    let pairs = &*pairs;
    let histograms = &offsets;
    frozen_scope(|submit| {
        let mut tail = out.as_mut_slice();
        let mut base = 0;
        for (tile, hs) in heads.chunks_mut(width).enumerate() {
            let lhs = tile * width;
            let runs = move || {
                pairs
                    .chunks(chunk)
                    .zip(histograms)
                    .map(move |(p, o)| &p[o[tile]..o[tile + 1]])
            };
            let len = if ordered {
                pairs[base..].partition_point(|&(k, _)| (k as usize) < lhs + hs.len())
            } else {
                runs().map(<[_]>::len).sum()
            };
            if len == 0 {
                continue;
            }
            let (dst, rest) = tail.split_at_mut(len);
            tail = rest;
            submit(move || {
                if ordered {
                    for (i, &(k, value)) in pairs[base..base + len].iter().enumerate() {
                        let s = span(&mut hs[k as usize - lhs]);
                        if s.len == 0 {
                            s.start = (base + i) as u32;
                        }
                        s.len += 1;
                        dst[i] = value;
                    }
                    return;
                }
                for &(k, _) in runs().flatten() {
                    span(&mut hs[k as usize - lhs]).len += 1;
                }
                let mut at = 0;
                for h in hs.iter_mut() {
                    let s = span(h);
                    if s.len != 0 {
                        s.start = at;
                        at += s.len;
                    }
                }
                for &(k, value) in runs().flatten() {
                    let s = span(&mut hs[k as usize - lhs]);
                    dst[s.start as usize] = value;
                    s.start += 1;
                }
                for h in hs {
                    let s = span(h);
                    if s.len != 0 {
                        let start = s.start - s.len;
                        dst[start as usize..s.start as usize].sort_unstable();
                        s.start = base as u32 + start;
                    }
                }
            });
            base += len;
        }
        debug_assert!(tail.is_empty());
    });
    drop(offsets);
    if let Some(g) = storage {
        g.release(scratch);
    }
    Ok(out)
}

/// The raw rows are contiguous in holder order. Use the admitted all-pair
/// offsets for both forward outputs and the unused role offsets for inverse
/// lengths. Compact the three prefixes in order after the workers join.
fn finish_holder_rows(b: &mut super::horn::HolderBlocks, workers: usize) {
    fn unique(row: &mut [(Role, Ex)]) -> usize {
        row.sort_unstable();
        let mut n = 0;
        for i in 0..row.len() {
            if n == 0 || row[i] != row[n - 1] {
                row[n] = row[i];
                n += 1;
            }
        }
        n
    }
    let n = b.all_at.len() - 1;
    b.r3_len.resize(n, 0);
    b.r3_roles_len.resize(n, 0);
    b.r3_roles.resize(b.all.len(), 0);
    let size = n.div_ceil(workers);
    let (aa, ia) = (&b.all_at, &b.r4_at);
    frozen_scope(|submit| {
        let mut all = b.all.as_mut_slice();
        let mut inverse = b.r4.as_mut_slice();
        let mut roles = b.r3_roles.as_mut_slice();
        for (i, ((al, rl), il)) in b
            .r3_len
            .chunks_mut(size)
            .zip(b.r3_roles_len.chunks_mut(size))
            .zip(b.r3_roles_at[..n].chunks_mut(size))
            .enumerate()
        {
            let first = i * size;
            let end = first + al.len();
            let len = (aa[end] - aa[first]) as usize;
            let a = all.split_off_mut(..len).unwrap();
            let r = roles.split_off_mut(..len).unwrap();
            let inv = inverse
                .split_off_mut(..(ia[end] - ia[first]) as usize)
                .unwrap();
            submit(move || {
                for k in 0..al.len() {
                    let j = first + k;
                    let start = (aa[j] - aa[first]) as usize;
                    let row = &mut a[start..(aa[j + 1] - aa[first]) as usize];
                    let count = unique(row);
                    al[k] = count as u32;
                    let mut nr = 0;
                    for &(role, _) in &row[..count] {
                        if nr == 0 || r[start + nr - 1] != role {
                            r[start + nr] = role;
                            nr += 1;
                        }
                    }
                    rl[k] = nr as u32;
                    il[k] = unique(
                        &mut inv[(ia[j] - ia[first]) as usize..(ia[j + 1] - ia[first]) as usize],
                    ) as u32;
                }
            });
        }
    });
    let (mut all, mut roles, mut inverse) = (0, 0, 0);
    for i in 0..n {
        let a = b.all_at[i] as usize;
        let r = b.r4_at[i] as usize;
        let len = b.r3_len[i] as usize;
        let nr = b.r3_roles_len[i] as usize;
        let ni = b.r3_roles_at[i] as usize;
        if a != all {
            b.all.copy_within(a..a + len, all);
        }
        if a != roles {
            b.r3_roles.copy_within(a..a + nr, roles);
        }
        if r != inverse {
            b.r4.copy_within(r..r + ni, inverse);
        }
        b.all_at[i] = all as u32;
        b.r3_roles_at[i] = roles as u32;
        b.r4_at[i] = inverse as u32;
        all += len;
        roles += nr;
        inverse += ni;
    }
    b.all_at[n] = all as u32;
    b.r3_roles_at[n] = roles as u32;
    b.r4_at[n] = inverse as u32;
    b.all.truncate(all);
    b.r3_roles.truncate(roles);
    b.r4.truncate(inverse);
}

/// In-place sorting of frozen keys. The pivot at a split already separates
/// the two disjoint slices, including when equal keys straddle the split.
fn sort_frozen<T: Ord + Send>(items: &mut [T], workers: usize) {
    if workers <= 1 {
        items.sort_unstable();
        return;
    }
    if items.is_sorted() {
        return;
    }
    let left = workers / 2;
    let mid = items.len() / workers * left;
    items.select_nth_unstable(mid);
    let (a, b) = items.split_at_mut(mid);
    frozen_scope(|submit| {
        submit(move || sort_frozen(a, left));
        sort_frozen(b, workers - left);
    });
}

/// Groups `(key, value)` pairs by key into one flat array, in the order of the pairs
/// within a key, and sets each key's span. Refuses layouts whose flat array cannot be
/// addressed by 32-bit [`Span`] offsets.
fn group<T: Copy>(
    pairs: &[(Ex, T)],
    span: impl Fn(&mut Head) -> &mut Span,
    heads: &mut [Head],
    storage: &mut Option<super::numeric::ScratchGuard>,
    tick: &impl Fn(usize) -> Result<(), Halt>,
) -> Result<Vec<T>, Halt> {
    checked_span_len(pairs.len(), SpanGuard::GroupTable)?;
    let Some(&(_, fill)) = pairs.first() else {
        return Ok(Vec::new());
    };
    tick(3 * pairs.len() + 2 * heads.len())?;
    let cursors = heads.len() * size_of::<u32>();
    if let Some(g) = storage {
        g.grow(pairs.len() * size_of::<T>() + cursors)
            .map_err(dt_fires_halt)?;
    }
    let mut next = vec![0u32; heads.len()];
    for &(k, _) in pairs {
        next[k as usize] = next[k as usize]
            .checked_add(1)
            .ok_or(Halt::Memory(usize::MAX))?;
    }
    assign_group_spans(&mut next, span, heads)?;
    let mut out = vec![fill; pairs.len()];
    for &(k, v) in pairs {
        out[next[k as usize] as usize] = v;
        next[k as usize] += 1;
    }
    drop(next);
    if let Some(g) = storage {
        g.release(cursors);
    }
    Ok(out)
}

/// Like [`group`], sorting each key's slice in place so [`Index::changed`] can compare
/// per-head rule lists without allocating temporary copies.
fn group_sorted<T: Copy + Ord>(
    pairs: &[(Ex, T)],
    span: impl Fn(&mut Head) -> &mut Span,
    heads: &mut [Head],
    storage: &mut Option<super::numeric::ScratchGuard>,
    tick: &impl Fn(usize) -> Result<(), Halt>,
) -> Result<Vec<T>, Halt> {
    let mut out = group(pairs, &span, heads, storage, tick)?;
    tick(heads.len())?;
    for h in heads.iter_mut() {
        let s = *span(h);
        if s.len > 1 {
            let start = s.start as usize;
            let len = s.len as usize;
            tick(len.saturating_mul(super::horn::log_steps(len)))?;
            out[start..start + len].sort_unstable();
        }
    }
    Ok(out)
}

impl Index {
    #[inline]
    pub fn head(&self, e: Ex) -> &Head {
        self.heads.get(e as usize).unwrap_or(&NO_HEAD)
    }
    #[inline]
    pub fn told_of(&self, h: &Head) -> &[Ex] {
        h.told.of(&self.told)
    }
    #[inline]
    pub fn conj_of(&self, h: &Head) -> &[(Ex, Ex)] {
        h.conj.of(&self.conj)
    }
    #[inline]
    pub fn exist_of(&self, h: &Head) -> &[(Role, Ex)] {
        h.exist.of(&self.exist)
    }
    /// Move passive output rules to a suffix of their original allocation.
    /// The disposable index keeps the other rules in their original order.
    pub(super) fn detach_outputs(
        &mut self,
        f: Ex,
        passive: impl Fn(&Self, Role, Ex) -> bool,
    ) -> u32 {
        let span = self.head(f).exist;
        let end = span.start + span.len;
        let mut write = span.start;
        for read in span.start..end {
            let (r, e) = self.exist[read as usize];
            if !passive(self, r, e) {
                self.exist.swap(write as usize, read as usize);
                write += 1;
            }
        }
        self.heads[f as usize].exist.len = write - span.start;
        if write == end { 0 } else { end }
    }

    pub(super) fn outputs(&self, f: Ex, end: u32) -> &[(Role, Ex)] {
        let span = self.head(f).exist;
        &self.exist[(span.start + span.len) as usize..end as usize]
    }

    /// The list of [`Index::exist_of`] for the expression `e` as a shared allocation,
    /// when it is long enough for a context to read it in place of a copy.
    #[inline]
    pub fn shared_exist(&self, e: Ex) -> Option<&Arc<SharedExist>> {
        if self.exist_shared.is_empty() {
            return None;
        }
        self.exist_shared.get(&e)
    }
    #[inline]
    pub fn disjoint_of(&self, h: &Head) -> &[u32] {
        h.disj.of(&self.disjoint)
    }
    pub fn disjoint(&self, e: Ex) -> &[u32] {
        self.disjoint_of(self.head(e))
    }

    /// Whether the index has individuals or universal roles, which the run's later steps
    /// look at: the merges of contexts with individuals, the conditional worlds and the
    /// keys.
    pub fn has_individuals(&self) -> bool {
        !self.nominals.is_empty() || !self.universal.is_empty()
    }

    /// Whether the normalized index guarantees that no individual context can ever appear
    /// as a link successor, be merged with another context, or be derived by another
    /// context, polling `stop` every [`POLL_WORK`] units of inner-loop work (and returning
    /// `false` if stopped so callers conservatively skip absorption).
    ///
    /// Specifically, this holds when [`Index::has_individuals`] is false, or when all of
    /// the following hold on the normalized index:
    /// - there are no universal roles, `HasKey` rules, nominal self-loops, functional
    ///   object roles, top object/data properties, top-role chains, DL/SWRL rule tables
    ///   (`self.dl`), datatype-checker state (`self.dt`), or top-level `AtMost1`
    ///   restrictions;
    /// - no `Node::Nominal(_)` appears as the filler of any `Node::Exist` or `Node::Forall`
    ///   (ruling out `ObjectPropertyAssertion`, `ObjectHasValue`, and nominal fillers), as
    ///   an operand of any `Node::Conj` (ruling out `NegativeDataPropertyAssertion` and
    ///   nominal conjunctions), as a told subsumer of any distinct expression (ruling out
    ///   `SameIndividual` and `C ⊑ {a}`), or with non-empty `conj_of`, `exist_of`, or
    ///   `disjoint_of` (ruling out `DifferentIndividuals` and nominal premises);
    /// - no `Node::AtMost1(s, _)` can merge a nominal via a positive existential `∃r._`
    ///   with `inv(r) ⊑ s`.
    ///
    /// Under this invariant, individuals appear only as root contexts of unary told
    /// subsumers (such as `ClassAssertion` and datatype-checker-free
    /// `DataPropertyAssertion` normalized to `Nominal(a) ⊑ DataSome(d, v)`), so R3 never
    /// extends an individual context and [`super::horn::absorb`] stays sound even when
    /// [`Index::has_individuals`] is true.
    pub fn individuals_are_roots_only(&self, stop: &dyn Fn() -> bool) -> bool {
        if !self.has_individuals() {
            return true;
        }
        if !self.universal.is_empty()
            || !self.keys.is_empty()
            || self.nominal_selfs
            || self.roles.any_functional
            || self.tops.iter().any(Option::is_some)
            || self.dl.is_some()
            || self.dt.is_some()
            || self.top_chain.is_some()
            || self.horn.as_ref().is_some_and(|h| !h.top_atmost.is_empty())
        {
            return false;
        }
        if stop() {
            return false;
        }
        let mut work = 0usize;
        let mut tick = |w: usize| {
            let before = work;
            work = work.saturating_add(w);
            before / POLL_WORK != work / POLL_WORK && stop()
        };
        let mut has_atmost = false;
        for e in 0..self.heads.len() as Ex {
            let h = self.head(e);
            let told = self.told_of(h);
            if tick(1) {
                return false;
            }
            match h.node {
                Node::AtMost1(..) => has_atmost = true,
                Node::Exist(_, f) | Node::Forall(_, f)
                    if matches!(self.head(f).node, Node::Nominal(_)) =>
                {
                    return false;
                }
                Node::Conj(a, b)
                    if matches!(self.head(a).node, Node::Nominal(_))
                        || matches!(self.head(b).node, Node::Nominal(_)) =>
                {
                    return false;
                }
                Node::Nominal(_)
                    if !self.conj_of(h).is_empty()
                        || !self.exist_of(h).is_empty()
                        || !self.disjoint_of(h).is_empty() =>
                {
                    return false;
                }
                _ => {}
            }
            for &t in told {
                if tick(1) {
                    return false;
                }
                if t != e && matches!(self.head(t).node, Node::Nominal(_)) {
                    return false;
                }
            }
        }
        if has_atmost {
            // An `AtMost1(s, _)` can merge a nominal into another context only if some
            // positive existential `∃r._` can link a nominal to a predecessor along `r`
            // with `inv(r) ⊑ s` (since `Exist(_, Nominal)` was already ruled out above).
            let mut pos_exist_roles = vec![false; self.roles.sup.len()];
            for u in 0..self.heads.len() as Ex {
                let told = self.told_of(self.head(u));
                if tick(1) {
                    return false;
                }
                for &t in told {
                    if tick(1) {
                        return false;
                    }
                    if let Node::Exist(r, _) = self.head(t).node
                        && (r as usize) < pos_exist_roles.len()
                    {
                        pos_exist_roles[r as usize] = true;
                    }
                }
            }
            let mut pos_roles: Vec<Role> = Vec::new();
            for (r, &has) in pos_exist_roles.iter().enumerate() {
                if tick(1) {
                    return false;
                }
                if has {
                    pos_roles.push(r as Role);
                }
            }
            for e in 0..self.heads.len() as Ex {
                if tick(1) {
                    return false;
                }
                if let Node::AtMost1(s, _) = self.head(e).node {
                    for &r in &pos_roles {
                        if tick(1) {
                            return false;
                        }
                        if self.roles.inv(r).is_some_and(|i| self.roles.sub(i, s)) {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }

    /// The negative data restrictions that a data value in `v` by a role under `r` meets.
    pub fn data_matches(&self, r: Role, v: &DataVal, mut f: impl FnMut(Ex)) {
        for &g in self
            .roles
            .sup
            .get(r as usize)
            .map_or(&[][..], |v| v.as_slice())
        {
            if let Some(ns) = self.neg_data.get(&g) {
                for &(w, x) in ns {
                    if v.within(&self.vals[w as usize]) {
                        f(x);
                    }
                }
            }
        }
    }

    /// Whether a later run may compare this index with its own
    /// ([`Index::same_tables_with_budget`]): it has no individuals, universal roles, keys, or top
    /// data property, with which that comparison fails. Data restrictions (both the EL
    /// lattice, including functional data properties, and Item 972's datatype checker)
    /// are comparable across runs (roadmap item 753).
    pub fn comparable(&self) -> bool {
        self.universal.is_empty()
            && self.keys.is_empty()
            && self.nominals.is_empty()
            && !self.nominal_selfs
            && self.tops[1].is_none()
    }

    /// Whether a context that a run over `old` saturated reads the same tables here
    /// when it holds none of the expressions that [`Index::changed`] lists (roadmap
    /// item 753): the tables that no expression keys are equal on the roles of `old`,
    /// neither index has individuals, universal roles or keys, both agree on `plain` /
    /// `dominate` parity and datatype-checker mode assignment for every old data
    /// property, and both have the Horn rules or neither, and Tier D or neither, where
    /// Tier D's tables are those its expressions key
    /// ([`DlIx::keyed_by_expressions`](super::dl_rules::DlIx)).
    /// Roles that `old` lacks may be new here, since a kept context holds no link by
    /// them.
    #[cfg(test)]
    pub fn same_tables(&self, old: &Index) -> bool {
        self.same_tables_with_stop(old, &|| false).unwrap_or(false)
    }

    /// Cooperative polling variant of [`Index::same_tables`]; returns `None` when `stop`
    /// signals cancellation or deadline expiry.
    #[cfg(test)]
    pub fn same_tables_with_stop(&self, old: &Index, stop: &dyn Fn() -> bool) -> Option<bool> {
        self.same_tables_with_budget(old, false, &mut |_, _| Ok::<(), ()>(()), &mut || (), stop)
            .ok()
            .flatten()
    }

    /// Like [`Index::same_tables_with_stop`], for OWL 2 EL and Horn runs that track
    /// individuals, keys, merges, universal roles, and conditional worlds incrementally
    /// (roadmap items 664 and 753).
    #[cfg(test)]
    pub fn same_tables_el_with_stop(&self, old: &Index, stop: &dyn Fn() -> bool) -> Option<bool> {
        self.same_tables_with_budget(old, true, &mut |_, _| Ok::<(), ()>(()), &mut || (), stop)
            .ok()
            .flatten()
    }

    /// Cooperative polling and memory-admitted unkeyed-table comparison across two indexes.
    ///
    /// Returns `Ok(Some(true))` when all unkeyed tables match, `Ok(Some(false))` when they
    /// differ, `Ok(None)` when `stop` signals cancellation or deadline expiry, and `Err(e)`
    /// when `admit` refuses temporary buffer growth or `overflow` triggers. All temporary
    /// buffers admitted during the comparison are released through `admit(..., false)` before
    /// returning.
    pub fn same_tables_with_budget<E>(
        &self,
        old: &Index,
        el_individuals: bool,
        admit: &mut impl FnMut(usize, bool) -> Result<(), E>,
        overflow: &mut impl FnMut() -> E,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<bool>, E> {
        let (a, b) = (&old.roles, &self.roles);
        let n = a.sup.len();
        if b.sup.len() < n
            || b.right.len() < a.right.len()
            || b.left.len() < a.left.len()
            || a.reflexive.len() != b.reflexive.len()
            || b.range.len() < a.range.len()
            || b.data_range.len() < a.data_range.len()
            || b.functional.len() < a.functional.len()
            || b.empty.len() < a.empty.len()
            || b.linear.len() < a.linear.len()
            || b.inv.len() < a.inv.len()
            || a.clash.groups().len() != b.clash.groups().len()
            || old.selfs.len() != self.selfs.len()
            || old.horn.as_ref().map(|h| h.dominate) != self.horn.as_ref().map(|h| h.dominate)
            || old.dt.is_some() != self.dt.is_some()
        {
            return Ok(Some(false));
        }
        if el_individuals {
            if old.dl.is_some()
                || self.dl.is_some()
                || old.nominal_selfs != self.nominal_selfs
                || (old.tops[0].is_some() && old.tops[0] != self.tops[0])
                || (old.tops[1].is_some() && old.tops[1] != self.tops[1])
                || (self.dt.is_some() && self.tops[1].is_some())
            {
                return Ok(Some(false));
            }
        } else if super::saturate::plain(old) != super::saturate::plain(self)
            || !old.universal.is_empty()
            || !self.universal.is_empty()
            || !old.keys.is_empty()
            || !self.keys.is_empty()
            || !old.nominals.is_empty()
            || !self.nominals.is_empty()
            || old.nominal_selfs
            || self.nominal_selfs
            || old.tops != self.tops
            || self.tops[1].is_some()
        {
            return Ok(Some(false));
        }
        match (&old.dl, &self.dl) {
            (None, None) => {}
            (Some(da), Some(db)) => {
                let Some(same) = db.same_tables_with_stop(da, stop) else {
                    return Ok(None);
                };
                if !same {
                    return Ok(Some(false));
                }
            }
            _ => return Ok(Some(false)),
        }
        let mut ticks = 0usize;
        for (sa, sb) in a.sup.iter().zip(&b.sup[..n]) {
            if tick_changed(&mut ticks, stop) {
                return Ok(None);
            }
            let Some(eq) = slice_eq_poll(sa, sb, &mut ticks, stop) else {
                return Ok(None);
            };
            if !eq {
                return Ok(Some(false));
            }
        }
        // Fast path: identical normalized declarations and already-verified equal `sup[0..n]`
        // guarantee identical projections and composition results for all old role pairs.
        let mut same_decl = a.comp.rows.len() == b.comp.rows.len();
        if same_decl {
            for (ra, rb) in a.comp.rows.iter().zip(&b.comp.rows) {
                if tick_changed(&mut ticks, stop) {
                    return Ok(None);
                }
                let Some(targets_eq) = slice_eq_poll(&ra.targets, &rb.targets, &mut ticks, stop)
                else {
                    return Ok(None);
                };
                if ra.left != rb.left || ra.right != rb.right || !targets_eq {
                    same_decl = false;
                    break;
                }
            }
        }
        if !same_decl {
            enum SameErr<E> {
                Stopped,
                Budget(E),
            }
            // Group old role IDs by joint `(old_sig, new_sig)` and compare resolved slices only
            // for signature pairs reachable through sparse rows in either index, never relying on
            // signature numbering or cache state.
            let mut joint_left: Vec<(u32, u32)> = Vec::new();
            let mut joint_right: Vec<(u32, u32)> = Vec::new();
            let mut sa = CompScratch::default();
            let mut sb = CompScratch::default();
            let ticks_cell = Cell::new(ticks);
            let admit_cell = RefCell::new(&mut *admit);
            let overflow_cell = RefCell::new(&mut *overflow);
            let mut admit_cb = |bytes: usize, grow: bool| -> Result<(), SameErr<E>> {
                (admit_cell.borrow_mut())(bytes, grow).map_err(SameErr::Budget)
            };
            let mut tick_stop = |w: usize| -> Result<(), SameErr<E>> {
                let before = ticks_cell.get();
                let after = before.saturating_add(w);
                ticks_cell.set(after);
                if before / POLL_CHANGED != after / POLL_CHANGED && stop() {
                    return Err(SameErr::Stopped);
                }
                Ok(())
            };
            let mut overflow_cb = || SameErr::Budget((overflow_cell.borrow_mut())());
            let cmp_res = (|| -> Result<bool, SameErr<E>> {
                for r in 0..n as Role {
                    tick_stop(1)?;
                    let lp = (a.comp.left_sig_of(r), b.comp.left_sig_of(r));
                    if lp != (0, 0) {
                        reserve_vec_with(&mut joint_left, 1, &mut admit_cb)?;
                        joint_left.push(lp);
                    }
                    let rp = (a.comp.right_sig_of(r), b.comp.right_sig_of(r));
                    if rp != (0, 0) {
                        reserve_vec_with(&mut joint_right, 1, &mut admit_cb)?;
                        joint_right.push(rp);
                    }
                }
                super::dl_rules::sort_polled(&mut joint_left, &mut tick_stop)?;
                joint_left.dedup();
                super::dl_rules::sort_polled(&mut joint_right, &mut tick_stop)?;
                joint_right.dedup();
                CompIndex::for_each_sparse_joint_pair(
                    &a.comp,
                    &b.comp,
                    &joint_left,
                    &joint_right,
                    &mut |bytes, grow| {
                        (admit_cell.borrow_mut())(bytes, grow).map_err(SameErr::Budget)
                    },
                    &mut tick_stop,
                    &mut overflow_cb,
                    |jl, jr| {
                        let (als, bls) = joint_left[jl];
                        let (ars, brs) = joint_right[jr];
                        let va = a.comp_by_sig_fallible(
                            als,
                            ars,
                            &mut sa,
                            |bytes, grow| {
                                (admit_cell.borrow_mut())(bytes, grow).map_err(SameErr::Budget)
                            },
                            |w| {
                                let before = ticks_cell.get();
                                let after = before.saturating_add(w);
                                ticks_cell.set(after);
                                if before / POLL_CHANGED != after / POLL_CHANGED && stop() {
                                    return Err(SameErr::Stopped);
                                }
                                Ok(())
                            },
                        )?;
                        let vb = b.comp_by_sig_fallible(
                            bls,
                            brs,
                            &mut sb,
                            |bytes, grow| {
                                (admit_cell.borrow_mut())(bytes, grow).map_err(SameErr::Budget)
                            },
                            |w| {
                                let before = ticks_cell.get();
                                let after = before.saturating_add(w);
                                ticks_cell.set(after);
                                if before / POLL_CHANGED != after / POLL_CHANGED && stop() {
                                    return Err(SameErr::Stopped);
                                }
                                Ok(())
                            },
                        )?;
                        let mut t = ticks_cell.get() % POLL_CHANGED;
                        let eq = slice_eq_poll(va, vb, &mut t, stop).ok_or(SameErr::Stopped)?;
                        ticks_cell.set(t);
                        Ok(eq)
                    },
                )
            })();
            let temp_bytes = super::vec_bytes(&joint_left)
                .saturating_add(super::vec_bytes(&joint_right))
                .saturating_add(sa.bytes())
                .saturating_add(sb.bytes());
            drop((joint_left, joint_right, sa, sb));
            if temp_bytes > 0 {
                let _ = (admit_cell.borrow_mut())(temp_bytes, false);
            }
            ticks = ticks_cell.get() % POLL_CHANGED;
            let equal = match cmp_res {
                Ok(eq) => eq,
                Err(SameErr::Stopped) => return Ok(None),
                Err(SameErr::Budget(e)) => return Err(e),
            };
            if !equal {
                return Ok(Some(false));
            }
        }
        let Some(right_eq) = slice_eq_poll(&a.right, &b.right[..a.right.len()], &mut ticks, stop)
        else {
            return Ok(None);
        };
        let Some(left_eq) = slice_eq_poll(&a.left, &b.left[..a.left.len()], &mut ticks, stop)
        else {
            return Ok(None);
        };
        let Some(refl_eq) = slice_eq_poll(&a.reflexive, &b.reflexive, &mut ticks, stop) else {
            return Ok(None);
        };
        let Some(range_eq) = slice_eq_poll(&a.range, &b.range[..a.range.len()], &mut ticks, stop)
        else {
            return Ok(None);
        };
        if !right_eq || !left_eq || !refl_eq || !range_eq {
            return Ok(Some(false));
        }
        for (va, vb) in a.data_range.iter().zip(&b.data_range[..a.data_range.len()]) {
            if tick_changed(&mut ticks, stop) {
                return Ok(None);
            }
            let same = match (va, vb) {
                (None, None) => true,
                (Some(va), Some(vb)) => old.vals.get(*va as usize) == self.vals.get(*vb as usize),
                _ => false,
            };
            if !same {
                return Ok(Some(false));
            }
        }
        for (fa, fb) in a.functional.iter().zip(&b.functional[..a.functional.len()]) {
            if tick_changed(&mut ticks, stop) {
                return Ok(None);
            }
            let Some(eq) = slice_eq_poll(fa, fb, &mut ticks, stop) else {
                return Ok(None);
            };
            if !eq {
                return Ok(Some(false));
            }
        }
        let Some(empty_eq) = slice_eq_poll(&a.empty, &b.empty[..a.empty.len()], &mut ticks, stop)
        else {
            return Ok(None);
        };
        let Some(linear_eq) =
            slice_eq_poll(&a.linear, &b.linear[..a.linear.len()], &mut ticks, stop)
        else {
            return Ok(None);
        };
        let Some(inv_eq) = slice_eq_poll(&a.inv, &b.inv[..a.inv.len()], &mut ticks, stop) else {
            return Ok(None);
        };
        let Some(clash_eq) = a.clash.same_groups_with_stop(&b.clash, &mut ticks, stop) else {
            return Ok(None);
        };
        let Some(selfs_eq) = slice_eq_poll(&old.selfs, &self.selfs, &mut ticks, stop) else {
            return Ok(None);
        };
        if !empty_eq || !linear_eq || !inv_eq || !clash_eq || !selfs_eq {
            return Ok(Some(false));
        }
        if let (Some(ha), Some(hb)) = (&old.horn, &self.horn) {
            let Some(top_eq) = slice_eq_poll(&ha.top_atmost, &hb.top_atmost, &mut ticks, stop)
            else {
                return Ok(None);
            };
            if !top_eq {
                return Ok(Some(false));
            }
            for r in 0..n as Role {
                if tick_changed(&mut ticks, stop) {
                    return Ok(None);
                }
                if ha.counts_back(r) != hb.counts_back(r) {
                    return Ok(Some(false));
                }
            }
        }
        if let (Some(a_dt), Some(b_dt)) = (&old.dt, &self.dt) {
            let Some(compat) = b_dt.modes_compatible_with_stop(a_dt, n, stop) else {
                return Ok(None);
            };
            if !compat {
                return Ok(Some(false));
            }
        }
        Ok(Some(true))
    }

    fn disjoint_set_count<E>(&self, poll: &impl Fn() -> Result<(), E>) -> Result<usize, E> {
        let mut max_set = None;
        for memberships in self.disjoint.chunks(POLL_CHANGED) {
            poll()?;
            max_set = max_set.max(memberships.iter().copied().max());
        }
        Ok(max_set.map_or(0, |s| s as usize + 1))
    }

    /// For each expression of `old`, whether a context that holds it reads other rules
    /// here than a run over `old` gave it (roadmap item 753): another successor, told
    /// superexpressions, conjunctions, negative existential restrictions or
    /// disjointness sets, as sets, or other flags of the Horn rules, on the expression
    /// or, for a universal restriction, on its filler, changed EL data ranges or
    /// negative data restrictions, changed datatype-checker components or refire
    /// triggers, and in a run of Tier D other clauses with the expression in their body
    /// or another hypothetical successor. `poll` can stop disjointness numbering and
    /// the scan of the old expressions.
    #[allow(dead_code)]
    pub fn changed<E>(
        &self,
        old: &Index,
        poll: &impl Fn() -> Result<(), E>,
    ) -> Result<Vec<bool>, E> {
        self.changed_with_dt(old, None, poll)
    }

    /// [`Index::changed`], incorporating pre-aligned [`DtIx`](super::dt_sat::DtIx)
    /// component changes when datatype-checker components are active.
    pub fn changed_with_dt<E>(
        &self,
        old: &Index,
        dt_align: Option<&super::dt_sat::DtAlign>,
        poll: &impl Fn() -> Result<(), E>,
    ) -> Result<Vec<bool>, E> {
        let n = old.heads.len();
        debug_assert!(self.heads.len() >= n);
        poll()?;
        // Scope the disjointness numbering table so it drops before `changed` is allocated.
        let (old_sets, new_sets) = if old.disjoint.is_empty() && self.disjoint.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let old_n = old.disjoint_set_count(poll)?;
            let new_n = self.disjoint_set_count(poll)?;
            // The disjointness sets of each index by their members, pre-sized to avoid
            // amortized doubling during the comparison.
            let members = |ix: &Index, n_sets: usize| -> Result<Vec<Vec<Ex>>, E> {
                if n_sets == 0 {
                    return Ok(Vec::new());
                }
                let mut counts = vec![0u32; n_sets];
                for memberships in ix.disjoint.chunks(POLL_CHANGED) {
                    poll()?;
                    for &s in memberships {
                        counts[s as usize] += 1;
                    }
                }
                let mut sets: Vec<Vec<Ex>> = Vec::with_capacity(n_sets);
                for counts in counts.chunks(POLL_CHANGED) {
                    poll()?;
                    sets.extend(counts.iter().map(|&c| Vec::with_capacity(c as usize)));
                }
                drop(counts);
                let mut memberships = 0usize;
                for (e, h) in ix.heads.iter().enumerate() {
                    if e.is_multiple_of(POLL_CHANGED) {
                        poll()?;
                    }
                    for &s in ix.disjoint_of(h) {
                        sets[s as usize].push(e as Ex);
                        memberships += 1;
                        if memberships.is_multiple_of(POLL_CHANGED) {
                            poll()?;
                        }
                    }
                }
                Ok(sets)
            };
            // Each set has one number in both indexes, so that an expression's sets compare
            // without their members.
            let mut numbers: FxHashMap<Vec<Ex>, u32> = FxHashMap::with_capacity_and_hasher(
                old_n.saturating_add(new_n),
                Default::default(),
            );
            let mut numbered = |sets: Vec<Vec<Ex>>| -> Result<Vec<u32>, E> {
                let mut out = Vec::with_capacity(sets.len());
                for (i, members) in sets.into_iter().enumerate() {
                    if i.is_multiple_of(POLL_CHANGED) {
                        poll()?;
                    }
                    let next = numbers.len() as u32;
                    out.push(*numbers.entry(members).or_insert(next));
                }
                Ok(out)
            };
            let old_sets = numbered(members(old, old_n)?)?;
            let new_sets = numbered(members(self, new_n)?)?;
            (old_sets, new_sets)
        };
        let flag = |ix: &Index, e: usize| -> u8 {
            ix.horn
                .as_ref()
                .and_then(|h| h.flags.get(e).copied())
                .unwrap_or(0)
        };
        // Data roles of `old` whose negative data restrictions changed (as sets of
        // `(DataVal, Ex)` pairs). Any `DataSome(r, _)` with a superrole in this set
        // must be marked changed so functional data groups re-run `data_matches`.
        // Each `neg_data` list is canonicalized during `Index::build`, so comparison
        // is a zero-allocation linear scan with cooperative stop polling, and both
        // role sets are pre-sized to avoid transient rehash memory.
        let mut changed_neg_roles: FxHashSet<Role> = FxHashSet::default();
        if !old.neg_data.is_empty() || !self.neg_data.is_empty() {
            let old_roles = old.roles.sup.len();
            let max_roles = (old.neg_data.len() + self.neg_data.len()).min(old_roles);
            let mut seen_roles: FxHashSet<Role> =
                FxHashSet::with_capacity_and_hasher(max_roles, Default::default());
            changed_neg_roles = FxHashSet::with_capacity_and_hasher(max_roles, Default::default());
            #[cfg(test)]
            let (seen_init_cap, changed_init_cap) =
                (seen_roles.capacity(), changed_neg_roles.capacity());
            let mut ticks = 0usize;
            for &r in old.neg_data.keys().chain(self.neg_data.keys()) {
                ticks += 1;
                if ticks >= POLL_CHANGED {
                    ticks = 0;
                    poll()?;
                }
                if (r as usize) >= old_roles || !seen_roles.insert(r) {
                    continue;
                }
                let old_v = old.neg_data.get(&r).map_or(&[][..], Vec::as_slice);
                let new_v = self.neg_data.get(&r).map_or(&[][..], Vec::as_slice);
                let mut same_neg = old_v.len() == new_v.len();
                if same_neg {
                    for (&(wa, xa), &(wb, xb)) in old_v.iter().zip(new_v) {
                        ticks += 1;
                        if ticks >= POLL_CHANGED {
                            ticks = 0;
                            poll()?;
                        }
                        if xa != xb || old.vals[wa as usize] != self.vals[wb as usize] {
                            same_neg = false;
                            break;
                        }
                    }
                }
                if !same_neg {
                    changed_neg_roles.insert(r);
                }
            }
            #[cfg(test)]
            neg_role_set_record(
                seen_init_cap,
                seen_roles.capacity(),
                changed_init_cap,
                changed_neg_roles.capacity(),
            );
        }
        let mut changed = vec![false; n];
        // The comparison of an expression reads its lists in both indexes, so the run's
        // deadline and cancellation are asked after a share of that work rather than of
        // the expressions, which a few long lists would stretch, and a long list is
        // compared in parts with an ask between two parts (roadmap item 954).
        let mut work = 0usize;
        for (e, changed) in changed.iter_mut().enumerate() {
            if e == 0 || work >= POLL_CHANGED {
                poll()?;
                work = 0;
            }
            let (a, b) = (&old.heads[e], &self.heads[e]);
            work = work
                .saturating_add(1)
                .saturating_add(old.told_of(a).len().min(self.told_of(b).len()))
                .saturating_add(old.conj_of(a).len().min(self.conj_of(b).len()))
                .saturating_add(old.exist_of(a).len().min(self.exist_of(b).len()))
                .saturating_add(a.disj.len.min(b.disj.len) as usize);
            debug_assert_eq!(a.node, b.node);
            debug_assert!(old.told_of(a).is_sorted() && self.told_of(b).is_sorted());
            debug_assert!(old.conj_of(a).is_sorted() && self.conj_of(b).is_sorted());
            debug_assert!(old.exist_of(a).is_sorted() && self.exist_of(b).is_sorted());
            // The numbers of an expression's disjointness sets, sorted. The sort of one
            // list runs between two asks, as the sorts of the coverage's lists do.
            let sets = |ix: &Index, h: &Head, sets: &[u32]| -> Result<Vec<u32>, E> {
                let mut v: Vec<u32> = Vec::with_capacity(ix.disjoint_of(h).len());
                for chunk in ix.disjoint_of(h).chunks(POLL_CHANGED) {
                    v.extend(chunk.iter().map(|&s| sets[s as usize]));
                    if v.len() >= POLL_CHANGED {
                        poll()?;
                    }
                }
                v.sort_unstable();
                if v.len() >= POLL_CHANGED {
                    poll()?;
                }
                Ok(v)
            };
            let filler = match a.node {
                Node::Forall(_, f) => flag(old, f as usize) != flag(self, f as usize),
                _ => false,
            };
            let succ_changed = match a.node {
                Node::DataSome(..) => {
                    a.succ != b.succ
                        && old.vals.get(a.succ as usize) != self.vals.get(b.succ as usize)
                }
                _ => a.succ != b.succ,
            };
            let data_changed =
                match a.node {
                    Node::DataSome(r, _) => {
                        !changed_neg_roles.is_empty()
                            && old.roles.sup.get(r as usize).is_some_and(|sup| {
                                sup.iter().any(|g| changed_neg_roles.contains(g))
                            })
                    }
                    Node::DtAtom(id) => match (&old.dt, dt_align) {
                        (Some(old_dt), Some(align)) => old_dt
                            .keys
                            .get(id as usize)
                            .and_then(|k| old_dt.roles.get(&k.role))
                            .and_then(|ri| align.changed_comps.get(ri.comp as usize).copied())
                            .unwrap_or(true),
                        _ => false,
                    },
                    _ => false,
                };
            let pos_changed = (old.horn.is_some() || self.horn.is_some())
                && matches!(a.node, Node::Exist(..))
                && a.pos != b.pos;
            let marker_changed = matches!(a.node, Node::Fresh(_))
                && old.horn.as_ref().and_then(|h| h.body_exist(e as Ex))
                    != self.horn.as_ref().and_then(|h| h.body_exist(e as Ex));
            let old_block_all = old
                .horn
                .as_ref()
                .map_or(&[][..], |h| h.blocks.all_of(e as Ex));
            let new_block_all = self
                .horn
                .as_ref()
                .map_or(&[][..], |h| h.blocks.all_of(e as Ex));
            let old_block_r3 = old
                .horn
                .as_ref()
                .map_or(&[][..], |h| h.blocks.r3_of(e as Ex));
            let new_block_r3 = self
                .horn
                .as_ref()
                .map_or(&[][..], |h| h.blocks.r3_of(e as Ex));
            let old_block_r4 = old
                .horn
                .as_ref()
                .map_or(&[][..], |h| h.blocks.r4_of(e as Ex));
            let new_block_r4 = self
                .horn
                .as_ref()
                .map_or(&[][..], |h| h.blocks.r4_of(e as Ex));
            work = work
                .saturating_add(old_block_all.len().min(new_block_all.len()))
                .saturating_add(old_block_r4.len().min(new_block_r4.len()));
            *changed = a.node != b.node
                || succ_changed
                || data_changed
                || filler
                || pos_changed
                || marker_changed
                || flag(old, e) != flag(self, e)
                || old_block_r3.len() != new_block_r3.len()
                || differ_polled(old.told_of(a), self.told_of(b), poll)?
                || differ_polled(old_block_all, new_block_all, poll)?
                || differ_polled(old_block_r4, new_block_r4, poll)?
                || differ_polled(old.conj_of(a), self.conj_of(b), poll)?
                || differ_polled(old.exist_of(a), self.exist_of(b), poll)?
                || a.disj.len != b.disj.len
                || (a.disj.len != 0
                    && differ_polled(&sets(old, a, &old_sets)?, &sets(self, b, &new_sets)?, poll)?);
        }
        if let (Some(old_dt), Some(new_dt), Some(align)) = (&old.dt, &self.dt, dt_align) {
            let mut ticks = 0usize;
            for e in 0..n {
                ticks += 1;
                if ticks >= POLL_CHANGED {
                    ticks = 0;
                    poll()?;
                }
                if let Node::DtFire(t) = old.heads[e].node {
                    let refire_same = match (old_dt.refire_of(t), new_dt.refire_of(t)) {
                        (None, None) => true,
                        (Some(old_cs), Some(new_cs)) if old_cs.len() == new_cs.len() => {
                            let mut same = true;
                            for &oc in old_cs {
                                ticks += 1;
                                if ticks >= POLL_CHANGED {
                                    ticks = 0;
                                    poll()?;
                                }
                                let mapped = align.comp_map.get(oc as usize).copied().flatten();
                                if !mapped.is_some_and(|nc| new_cs.binary_search(&nc).is_ok()) {
                                    same = false;
                                    break;
                                }
                            }
                            same
                        }
                        _ => false,
                    };
                    if !refire_same {
                        changed[e] = true;
                        if (t as usize) < n {
                            changed[t as usize] = true;
                        }
                    }
                }
            }
        }
        drop(old_sets);
        drop(new_sets);
        poll()?;
        if let (Some(a), Some(b)) = (&old.dl, &self.dl) {
            b.changed_with_heads(a, Some(&old.heads), &mut changed, poll)?;
        }
        Ok(changed)
    }

    /// The bytes of the `Vec<bool>` returned by [`Index::changed`] for this `old` index.
    pub fn changed_bytes(&self) -> usize {
        self.heads.len()
    }

    /// Upper bound on peak scratch bytes that [`Index::changed_with_dt`] and
    /// [`DtIx::align`](super::dt_sat::DtIx::align) allocate for the comparison with
    /// `old`: disjointness set numbering (dropped before `changed`), the `changed` mark
    /// vector with per-head disjointness comparison and negative-data role tables
    /// (dropped before Tier D), datatype-checker alignment tables, and the `changed` mark
    /// vector with Tier D's clause-key sets. Per-head `told`, `conj` and `exist` slices
    /// are pre-sorted in [`Index::build`] and compared without allocation.
    pub fn changed_scratch<E>(
        &self,
        old: &Index,
        poll: &impl Fn() -> Result<(), E>,
    ) -> Result<usize, E> {
        let neg_roles = (old.neg_data.len() + self.neg_data.len()).min(old.roles.sup.len());
        let neg_tables = if neg_roles > 0 {
            super::dtcheck::range::map_buckets_for(neg_roles)
                .saturating_mul((std::mem::size_of::<Role>() + 1) * 2)
                .saturating_add(64)
        } else {
            0
        };
        let dt_scratch = match (&old.dt, &self.dt) {
            (Some(a), Some(b)) => b.align_scratch(a),
            _ => 0,
        };
        let old_sets = old.disjoint_set_count(poll)?;
        let new_sets = self.disjoint_set_count(poll)?;
        let sets = old_sets.saturating_add(new_sets);
        let memberships = old.disjoint.len().saturating_add(self.disjoint.len());
        let numbering_bytes = sets.saturating_mul(std::mem::size_of::<u32>());
        let disj_phase =
            super::dl_clause::hash_table_bytes(sets, std::mem::size_of::<(Vec<Ex>, u32)>())
                .saturating_add(memberships.saturating_mul(std::mem::size_of::<Ex>()))
                .saturating_add(numbering_bytes)
                .saturating_add(
                    old_sets
                        .max(new_sets)
                        .saturating_mul(std::mem::size_of::<Vec<Ex>>()),
                )
                .saturating_add(dt_scratch);
        // Only equal-length spans can allocate both comparison buffers.
        let mut max_span = 0;
        if old_sets != 0 && new_sets != 0 {
            let chunks = old
                .heads
                .chunks(POLL_CHANGED)
                .zip(self.heads.chunks(POLL_CHANGED));
            #[cfg(test)]
            let chunks = chunks
                .enumerate()
                .inspect(|&(i, _)| {
                    super::admission_test::hit(
                        super::admission_test::Point::CompareScratchHeadChunk(i),
                    );
                })
                .map(|(_, pair)| pair);
            for (old_heads, new_heads) in chunks {
                poll()?;
                for (a, b) in old_heads.iter().zip(new_heads) {
                    if a.disj.len == b.disj.len {
                        max_span = max_span.max(a.disj.len as usize);
                    }
                }
            }
        }
        let scan_phase = old
            .heads
            .len()
            .saturating_add(numbering_bytes)
            .saturating_add(max_span.saturating_mul(2 * std::mem::size_of::<u32>()))
            .saturating_add(neg_tables)
            .saturating_add(dt_scratch);
        let dl_phase =
            old.heads
                .len()
                .saturating_add(dt_scratch)
                .saturating_add(match (&old.dl, &self.dl) {
                    (Some(a), Some(b)) => b.changed_scratch(a, poll)?,
                    _ => 0,
                });
        poll()?;
        Ok(disj_phase.max(scan_phase).max(dl_phase))
    }

    pub(super) fn has_shared_exist(&self) -> bool {
        !self.exist_shared.is_empty()
    }

    /// The interner counts the lists themselves, including those of older indexes.
    fn exist_shared_bytes(&self) -> usize {
        super::dl_clause::hash_table_bytes(
            self.exist_shared.capacity(),
            size_of::<(Ex, Arc<SharedExist>)>(),
        )
    }

    fn share_exist(
        &mut self,
        it: &mut Interner,
        storage: &mut Option<super::numeric::ScratchGuard>,
        tick: &impl Fn(usize) -> Result<(), Halt>,
    ) -> Result<(), Halt> {
        if self.exist.len() < SHARED_EXIST {
            return Ok(());
        }
        for (e, h) in self.heads.iter().enumerate() {
            if (h.exist.len as usize) < SHARED_EXIST {
                continue;
            }
            let entries = h.exist.of(&self.exist);
            tick(entries.len())?;
            let bytes = SharedExist::bytes(entries);
            let counter = if it.shared_props.is_none() {
                arc_payload_bytes::<AtomicUsize>().unwrap()
            } else {
                0
            };
            let old = self.exist_shared.capacity();
            let grow = self.exist_shared.len() == old;
            let entry = size_of::<(Ex, Arc<SharedExist>)>();
            if let Some(g) = storage {
                let table = if grow {
                    super::dl_clause::next_hash_table_bytes(old, entry).unwrap_or(usize::MAX)
                } else {
                    0
                };
                // Sharing is optional. Include both tables during a rehash.
                match g.grow(table.saturating_add(counter + bytes)) {
                    Ok(()) => {}
                    Err(super::Error::Memory { .. }) => continue,
                    Err(_) => return Err(Halt::Stopped),
                }
            }
            let live = it
                .shared_props
                .get_or_insert_with(|| Arc::new(AtomicUsize::new(counter)));
            live.fetch_add(bytes, Ordering::Relaxed);
            self.exist_shared.insert(
                e as Ex,
                Arc::new(SharedExist {
                    entries: entries.into(),
                    live: Arc::clone(live),
                }),
            );
            if grow && let Some(g) = storage {
                g.release(super::dl_clause::hash_table_bytes(old, entry));
            }
        }
        Ok(())
    }

    /// The bytes the index takes, roughly, the role table included.
    pub fn bytes(&self) -> usize {
        self.bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }

    /// Like [`Index::bytes`], polling `tick` across variable-length tables and the Tier D index.
    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = self.top_chain.as_ref().map_or(0, |rules| rules.bytes())
            + self.counts.as_ref().map_or(0, |c| c.bytes())
            + self.heads.capacity() * std::mem::size_of::<Head>()
            + self.told.capacity() * 4
            + self.conj.capacity() * 8
            + self.exist.capacity() * 8
            + self.exist_shared_bytes()
            + self.disjoint.capacity() * 4
            + self.selfs.capacity() * 8
            + self.vals.capacity() * std::mem::size_of::<DataVal>()
            + self.universal.capacity() * 8
            + self.nominals.capacity() * 4
            + self.anonymous.capacity() * 4
            + self
                .keys
                .capacity()
                .saturating_mul(std::mem::size_of::<Key>())
            + self.horn.as_ref().map_or(0, |h| h.bytes())
            + self.dt.as_ref().map_or(Ok(0), |d| d.bytes_poll(tick))?;
        for k in &self.keys {
            tick(1)?;
            total = total.saturating_add(
                k.objects
                    .capacity()
                    .saturating_add(k.data.capacity())
                    .saturating_mul(std::mem::size_of::<Role>()),
            );
        }
        for v in &self.vals {
            tick(1)?;
            total += v.owned_bytes();
        }
        for v in self.neg_data.values() {
            tick(1)?;
            total += 48 + v.capacity() * 8;
        }
        total += self.roles.bytes_poll(tick)?;
        if let Some(d) = &self.dl {
            total += d.bytes_poll(tick)?;
        }
        Ok(total)
    }

    /// Logical input-size measure of the index, independent of allocator capacities.
    pub fn logical_bytes(&self) -> usize {
        self.heads.len() * std::mem::size_of::<Head>()
            + (self.told.len() - self.spilled()[0]) * 4
            + (self.conj.len() - self.spilled()[1]) * 8
            + (self.exist.len() - self.spilled()[2]) * 8
            + self.disjoint.len() * 4
            + self.selfs.len() * 8
            + self.vals.len() * std::mem::size_of::<DataVal>()
            + self
                .vals
                .iter()
                .map(DataVal::logical_owned_bytes)
                .sum::<usize>()
            + self
                .neg_data
                .values()
                .map(|v| 48 + v.len() * 8)
                .sum::<usize>()
            + self.universal.len() * 8
            + self.nominals.len() * 4
            + self.anonymous.len() * 4
            + self.keys.len().saturating_mul(std::mem::size_of::<Key>())
            + self
                .keys
                .iter()
                .map(|k| {
                    k.objects
                        .len()
                        .saturating_add(k.data.len())
                        .saturating_mul(std::mem::size_of::<Role>())
                })
                .sum::<usize>()
            + self.roles.logical_bytes()
            + self.horn.as_ref().map_or(0, |h| h.logical_bytes())
            + self.dl.as_ref().map_or(0, |d| d.logical_bytes())
            + self.dt.as_ref().map_or(0, |d| d.logical_bytes())
    }

    /// Builds the index of normalized axioms. It may intern new expressions: the
    /// intersections of fillers with ranges and the roles of chains.
    ///
    /// The property closure can grow with the square of the properties, so it stops with
    /// the bytes it reached when they pass `limit`, and when `stop` asks it to.
    #[cfg(test)]
    pub fn build(
        ax: &Axioms,
        it: &mut Interner,
        limit: Option<usize>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Index, Halt> {
        let mut ix = Self::build_tables(ax, it, limit, stop, false, None, None)?;
        if let (Some(d), Some(dx)) = (&ax.dl, &mut ix.dl) {
            dx.theory = d.theory.clone();
        }
        Ok(ix)
    }

    /// [`Index::build`], which with `counted` also keeps the occurrence counts that let
    /// a kept OWL 2 EL run patch the index (roadmap item 1365), when the index has no
    /// rules of the Horn tier, Tier D or the datatype checker and no universal role.
    #[cfg(test)]
    pub fn build_counted(
        ax: &mut Axioms,
        it: &mut Interner,
        limit: Option<usize>,
        stop: &dyn Fn() -> bool,
        counted: bool,
    ) -> Result<Index, Halt> {
        Self::build_for_run(ax, it, limit, stop, counted, None)
    }

    #[cfg(test)]
    pub fn build_for_run(
        ax: &mut Axioms,
        it: &mut Interner,
        limit: Option<usize>,
        stop: &dyn Fn() -> bool,
        counted: bool,
        assembly: Assembly<'_>,
    ) -> Result<Index, Halt> {
        Self::build_with_limits(ax, it, limit, stop, counted, assembly, None)
    }

    pub fn build_with_limits(
        ax: &mut Axioms,
        it: &mut Interner,
        limit: Option<usize>,
        stop: &dyn Fn() -> bool,
        counted: bool,
        assembly: Assembly<'_>,
        limits: Option<&super::Limits>,
    ) -> Result<Index, Halt> {
        // The normalized axioms pay for the theory during every build admission.
        // Transfer it only after success so the returned index owns its charge.
        let mut ix = Self::build_tables(ax, it, limit, stop, counted, assembly, limits)?;
        if let (Some(d), Some(dx)) = (&mut ax.dl, &mut ix.dl) {
            dx.theory = d.theory.take();
        }
        Ok(ix)
    }

    // SAFETY: `.text.sparkles_idx` is a valid Linux ELF executable `.text.*` input section.
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_idx"))]
    #[inline(never)]
    fn build_tables(
        ax: &Axioms,
        it: &mut Interner,
        limit: Option<usize>,
        stop: &dyn Fn() -> bool,
        counted: bool,
        assembly: Assembly<'_>,
        limits: Option<&super::Limits>,
    ) -> Result<Index, Halt> {
        super::saturate::pin_page_layout();
        it.guards_built = false;
        let counted = counted && ax.horn.is_none() && ax.dl.is_none() && it.dt_run.is_none();
        let interner_before = if counted { it.bytes() } else { 0 };
        let frozen = limits.filter(|l| {
            assembly.is_none()
                && ax.horn.is_some()
                && ax.dl.is_none()
                && l.charge.is_none()
                && l.cancelled.is_none()
                && l.deadline.is_none()
                && (limit.is_none() || (l.max_memory == limit && it.ranges.budget.is_some()))
                && super::threads_of(l) > 1
        });
        let (roles, mut storage) = roles(ax, it, limit, stop, assembly, frozen)?;
        let tick = index_tick(assembly, stop);
        tick(1)?;
        let mut ix = Index {
            roles,
            ..Index::default()
        };
        #[cfg(test)]
        if assembly.is_some() {
            super::admission_test::hit(super::admission_test::Point::HybridIndexRows);
        }
        let mut b = Builder::default();
        tick(ax.subs.len())?;
        let told_bytes = ax.subs.len() * size_of::<(Ex, Ex)>();
        if let Some(g) = &mut storage {
            g.grow(told_bytes).map_err(dt_fires_halt)?;
        }
        let mut told: Vec<(Ex, Ex)> = Vec::with_capacity(ax.subs.len());
        let reserve_told = |told: &mut Vec<(Ex, Ex)>,
                            additional: usize,
                            storage: &mut Option<super::numeric::ScratchGuard>|
         -> Result<(), Halt> {
            let needed = told
                .len()
                .checked_add(additional)
                .ok_or(Halt::Memory(usize::MAX))?;
            if needed <= told.capacity() {
                return Ok(());
            }
            let old_cap = told.capacity();
            let new_cap = needed.max(old_cap.saturating_mul(2)).max(4);
            let old_bytes = old_cap.saturating_mul(size_of::<(Ex, Ex)>());
            let new_bytes = new_cap
                .checked_mul(size_of::<(Ex, Ex)>())
                .ok_or(Halt::Memory(usize::MAX))?;
            if let Some(g) = storage {
                g.grow(new_bytes).map_err(dt_fires_halt)?;
            }
            told.reserve_exact(new_cap - told.len());
            if let Some(g) = storage {
                g.release(old_bytes);
            }
            Ok(())
        };
        // the negative occurrences first, so that the data restrictions that occur
        // positively find every negative one they meet. Under Horn rules, eligible body
        // occurrences of `∃r.F` (`F != ⊤`) receive a private atomic class marker `M`
        // (`∃r.F ⊑ M`), so inverse/direct body recognition concludes `M` without creating
        // spurious witnesses.
        let mut body_exist = if let Some(h) = &ax.horn {
            Some(BodyExistRewriter::new(ax, h, it, limit, &tick)?)
        } else {
            None
        };
        for &(a, _) in &ax.subs {
            let neg = match body_exist.as_mut() {
                Some(rw) => rw.rewrite(a, it, &mut b, &tick)?,
                None => a,
            };
            b.negative_as_admit(neg, it, true, body_exist.as_mut().map(|rw| &mut rw.scratch))?;
        }
        checked_span_len(ax.disjoint.len(), SpanGuard::DisjointSets)?;
        checked_span_total(ax.disjoint.iter().map(Vec::len), stop)?;
        let mut disj: Vec<(Ex, u32)> = Vec::new();
        for (s, set) in ax.disjoint.iter().enumerate() {
            for &e in set {
                let neg = match body_exist.as_mut() {
                    Some(rw) => rw.rewrite(e, it, &mut b, &tick)?,
                    None => e,
                };
                b.negative_as_admit(
                    neg,
                    it,
                    false,
                    body_exist.as_mut().map(|rw| &mut rw.scratch),
                )?;
                disj.push((neg, s as u32));
            }
        }
        for k in &ax.keys {
            b.negative_as_admit(
                k.class,
                it,
                false,
                body_exist.as_mut().map(|rw| &mut rw.scratch),
            )?;
        }
        if let Some(h) = &ax.horn {
            for &e in &h.premises {
                b.negative_as_admit(e, it, false, body_exist.as_mut().map(|rw| &mut rw.scratch))?;
            }
        }
        // the clauses of Tier D read their body atoms as the left sides of inclusions
        if let Some(d) = &ax.dl {
            if let Some(t) = &d.theory {
                for e in t.premises() {
                    b.negative_as_admit(
                        e,
                        it,
                        false,
                        body_exist.as_mut().map(|rw| &mut rw.scratch),
                    )?;
                }
            }
            for (body, _) in &d.clauses {
                for &e in body {
                    b.negative_as_admit(
                        e,
                        it,
                        false,
                        body_exist.as_mut().map(|rw| &mut rw.scratch),
                    )?;
                }
            }
            for (guard, _, _, _, _) in &d.lazy {
                if let Some(g) = *guard {
                    b.negative_as_admit(
                        g,
                        it,
                        false,
                        body_exist.as_mut().map(|rw| &mut rw.scratch),
                    )?;
                }
            }
        }
        for &(r, w, x) in &b.neg_data {
            ix.neg_data.entry(r).or_default().push((w, x));
        }
        ix.vals = it.copy_values()?;
        for ns in ix.neg_data.values_mut() {
            ns.sort_unstable_by(|&(w1, x1), &(w2, x2)| {
                ix.vals[w1 as usize]
                    .cmp(&ix.vals[w2 as usize])
                    .then_with(|| x1.cmp(&x2))
            });
            ns.dedup_by(|(w1, x1), (w2, x2)| {
                *x1 == *x2 && ix.vals[*w1 as usize] == ix.vals[*w2 as usize]
            });
        }
        ix.numeric_ledger = it.ranges.ledger.clone();
        // An individual has an instance in every model, so a told `{a} ⊑ ∃r.{b}`, which
        // a property assertion `r(a, b)` is, puts `b` in the range of `r`. The index
        // tells `b` the range and gives the restriction `b`'s own context as its
        // successor, where the context of `{b} ⊓ range` would derive `b` and repeat
        // everything `b` holds (roadmap item 1025). The same restriction under a class
        // gets that successor too, which holds the range by the told subsumption.
        tick(ax.subs.len())?;
        for &(a, c) in &ax.subs {
            if let Node::Nominal(_) = it.nodes[a as usize]
                && let Node::Exist(r, f) = it.nodes[c as usize]
                && let Node::Nominal(_) = it.nodes[f as usize]
                && ix.roles.range.get(r as usize).copied().flatten().is_some()
            {
                b.asserted.insert(c);
            }
        }
        tick(ax.subs.len())?;
        // Count recursive existentials during the existing normalization
        // walk, without another pass through all named subsumptions.
        let mut recursive = 0;
        for &(a, c) in &ax.subs {
            if ax.horn.is_some()
                && recursive < 32
                && matches!(it.nodes[c as usize],Node::Exist(_,f) if f==a)
                && matches!(it.nodes[a as usize], Node::Class(_))
            {
                recursive += 1;
            }
            b.positive(c, it, &mut ix);
            if a != c {
                let lhs = body_exist.as_ref().map_or(a, |rw| rw.get(a));
                reserve_told(&mut told, 1, &mut storage)?;
                told.push((lhs, c));
            }
        }
        let (body_exist_markers, mut body_exist_scratch, body_exist_markers_bytes) =
            if let Some(rw) = body_exist {
                let FinishedBodyExist {
                    imply,
                    markers,
                    mut scratch,
                    markers_bytes,
                } = rw.finish(it, &b);
                if !imply.is_empty() {
                    reserve_told(&mut told, imply.len(), &mut storage)?;
                    told.extend_from_slice(&imply);
                }
                let imply_bytes = imply.capacity().saturating_mul(size_of::<(Ex, Ex)>());
                drop(imply);
                scratch.release(imply_bytes);
                (markers, Some(scratch), markers_bytes)
            } else {
                (Vec::new(), None, 0)
            };
        if let Some(d) = &ax.dl {
            if let Some(t) = &d.theory {
                for j in t.jobs() {
                    for &e in &j.conclusions {
                        b.positive(e, it, &mut ix);
                    }
                }
            }
            for (_, head) in &d.clauses {
                for &e in head {
                    b.positive(e, it, &mut ix);
                }
            }
            for (_, _, _, _, head) in &d.lazy {
                for &e in head {
                    b.positive(e, it, &mut ix);
                }
            }
        }
        // A loop by a role is a link from a context to itself, so the context takes the
        // role's range (saturate.rs, `Concl::Loop`). Loops come from self restrictions,
        // from chains that compose loops, from individuals linked to themselves and from
        // the Horn rules, by roles that need not occur in any positive existential, so
        // every range occurs positively (roadmap item 1262). A range that no context
        // takes still costs its index entries, such as the intersections of the fillers
        // of its existentials with their roles' ranges, their heads and successor
        // entries and the told subsumers of its data restrictions, but no context is
        // saturated for it.
        tick(ix.roles.range.len())?;
        let ranges: Vec<Ex> = ix.roles.range.iter().flatten().copied().collect();
        for c in ranges {
            b.positive(c, it, &mut ix);
        }
        // a reflexive role links every individual to itself, and a universal role every
        // individual to every one, so their ranges hold everywhere
        let mut everywhere: Vec<Ex> = Vec::new();
        for (i, &r) in ix.roles.reflexive.iter().enumerate() {
            if i.is_multiple_of(patch::POLL_STEP) && stop() {
                return Err(Halt::Stopped);
            }
            if let Some(c) = ix.roles.range[r as usize] {
                everywhere.push(c);
            }
        }
        let reflexive_range_count = everywhere.len();
        let top = it.role_id(&RoleName::Object(ObjectProperty::top()));
        if let Some(t) = top
            && let Some(c) = ix.roles.range[t as usize]
        {
            everywhere.push(c);
        }
        for (i, c) in everywhere.into_iter().enumerate() {
            if i.is_multiple_of(patch::POLL_STEP) && stop() {
                return Err(Halt::Stopped);
            }
            b.positive(c, it, &mut ix);
            reserve_told(&mut told, 1, &mut storage)?;
            told.push((TOP, c));
        }
        // the domain is never empty, so a universal role under the bottom role relates
        // what it cannot
        let top_data = it.role_id(&RoleName::Data(DataProperty::top()));
        if top
            .iter()
            .chain(&top_data)
            .any(|&t| ix.roles.is_empty_role(t))
        {
            reserve_told(&mut told, 1, &mut storage)?;
            told.push((TOP, BOTTOM));
        }
        ix.tops = [top, top_data];
        // every element is its own successor by a universal role
        for &(r, x) in &b.selfs {
            if top.is_some_and(|t| ix.roles.sub(t, r)) {
                reserve_told(&mut told, 1, &mut storage)?;
                told.push((TOP, x));
            }
        }
        // the negative restrictions on a universal role
        tick(b.exist.len())?;
        for &(f, (r, x)) in &b.exist {
            if top.is_some_and(|t| ix.roles.sub(t, r)) {
                ix.universal.push((f, x));
            }
        }
        // a universal restriction on a universal role, which the Horn rules of roadmap
        // item 692 can hold: its filler holds everywhere once a real context holds it
        if top.is_some() && ax.horn.is_some() {
            for (e, n) in it.nodes.iter().enumerate() {
                if let Node::Forall(r, a) = *n
                    && top.is_some_and(|t| ix.roles.sub(t, r))
                {
                    ix.universal.push((e as Ex, a));
                }
            }
        }
        if assembly.is_some() {
            super::dl_rules::sort_polled(&mut ix.universal, &mut &tick)?;
            tick(ix.universal.len())?;
        } else {
            ix.universal.sort_unstable();
        }
        ix.universal.dedup();
        // the data value of a data restriction is in its range and the role's
        tick(it.nodes.len())?;
        let datas: Vec<(Ex, Role, u32)> = it
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(e, n)| match *n {
                Node::DataSome(r, w) => Some((e as Ex, r, w)),
                _ => None,
            })
            .collect();
        let mut data_succ = Vec::with_capacity(datas.len());
        for (e, r, w) in datas {
            let mut v = it.vals[w as usize].clone();
            if let Some(d) = ix.roles.data_range.get(r as usize).copied().flatten() {
                v = v.meet(&it.vals[d as usize]);
            }
            data_succ.push((e, it.val(v)));
            it.ranges.check_halt()?;
        }
        // every individual is linked to every literal by a universal data role
        if let Some(td) = top_data {
            for (&g, ns) in &ix.neg_data {
                if ix.roles.sub(td, g) {
                    for &(w, x) in ns {
                        if !ix.vals[w as usize].is_empty() {
                            reserve_told(&mut told, 1, &mut storage)?;
                            told.push((TOP, x));
                        }
                    }
                }
            }
            // every literal is in the data ranges of a universal data role, and none has
            // one value by it
            if let Some(w) = ix.roles.data_range[td as usize] {
                let v = &ix.vals[w as usize];
                if v.known != super::data::Known::Top {
                    reserve_told(&mut told, 1, &mut storage)?;
                    told.push((TOP, BOTTOM));
                }
            }
            if !ix.roles.functional(td).is_empty() {
                reserve_told(&mut told, 1, &mut storage)?;
                told.push((TOP, BOTTOM));
            }
        }
        // the told subsumers of the checker's body atoms re-evaluate the atoms'
        // components, whichever of a subsumer and an atom a context gains first. The
        // markers are interned before the Horn index, whose conjunctions' contexts take
        // the ids above every expression
        let run = it.dt_run.take();
        let (refire, refire_guard) = match run.as_deref() {
            Some(r) => match dt_fires(it, r, &b, &mut told) {
                Ok(out) => out,
                Err(e) => {
                    it.dt_run = run;
                    return Err(e);
                }
            },
            None => (RefireMap::default(), None),
        };
        it.dt_run = run;
        if let Some(h) = &ax.horn {
            // Certified rows have only named conclusions and tautological domains.
            // Horn construction scans the nodes, roles and negative domain entries.
            if assembly.is_some() {
                for automaton in h.autos.values() {
                    tick(1 + automaton.trans.len())?;
                }
                tick(6 * it.nodes.len() + 5 * it.roles.len() + 3 * b.exist.len())?;
            }
            let mut hi = horn_index(
                ax,
                h,
                it,
                &mut ix,
                &mut b,
                &mut told,
                &mut |t, n| reserve_told(t, n, &mut storage),
                body_exist_markers,
                body_exist_scratch
                    .as_mut()
                    .expect("body_exist_scratch is created whenever ax.horn is Some"),
                limit,
                stop,
                assembly,
                frozen,
            )?;
            // Without universals, at-most restrictions, loops or role clashes the EL rules derive all.
            let fires = !ix.roles.clash.is_empty()
                || !ix.roles.reflexive.is_empty()
                || it
                    .nodes
                    .iter()
                    .any(|n| matches!(n, Node::Forall(..) | Node::AtMost1(..) | Node::SelfLoop(_)));
            if fires {
                hi.recursive_existentials = recursive >= 32;
                ix.horn = Some(Box::new(hi));
            }
        }
        // Release any `markers` capacity freed when `horn_index` shrank or dropped
        // `body_exist`, while keeping retained `ix.horn.body_exist`, `b.exist`, and
        // interner growth charged across `ix.heads` and the rest of `Index::build`.
        let retained_body_exist_bytes = ix.horn.as_ref().map_or(0, |h| {
            h.body_exist
                .capacity()
                .saturating_mul(size_of::<(Ex, (Role, Ex, Ex))>())
        });
        if body_exist_markers_bytes > retained_body_exist_bytes
            && let Some(s) = body_exist_scratch.as_mut()
        {
            let freed = body_exist_markers_bytes - retained_body_exist_bytes;
            s.release(freed);
        }
        tick(it.nodes.len() + b.succ.len() + data_succ.len() + b.pos_seen.0.len())?;
        if let Some(g) = &mut storage {
            g.grow(it.nodes.len() * size_of::<Head>())
                .map_err(dt_fires_halt)?;
        }
        let head = |node| Head {
            node,
            succ: match node {
                Node::Exist(_, f) => f,
                _ => TOP,
            },
            ..NO_HEAD
        };
        if let Some(limits) = limits
            && assembly.is_none()
            && ax.horn.is_some()
            && it.nodes.len() >= super::PARALLEL_AXIOMS
            && super::threads_of(limits) > 1
        {
            // Storage was admitted above. Only the range-adjusted successors
            // depend on the ordered writes below.
            ix.heads = exact_vec(it.nodes.len())?;
            ix.heads.resize(it.nodes.len(), NO_HEAD);
            let nodes = &it.nodes;
            super::fill_rows(&mut ix.heads, limits, super::MIN_AXIOMS, |i, h| {
                *h = head(nodes[i]);
                h.pos = b.pos_seen.0.get(i).copied().unwrap_or(false);
                Ok(())
            })
            .map_err(|_| Halt::Stopped)?;
        } else {
            ix.heads = it.nodes.iter().copied().map(head).collect();
            for (h, &p) in ix.heads.iter_mut().zip(&b.pos_seen.0) {
                h.pos = p;
            }
        }
        for &(e, succ) in b.succ.iter().chain(&data_succ) {
            ix.heads[e as usize].succ = succ;
        }
        if let Some(d) = &ax.dl {
            mark_cardinality_heads(
                &mut ix.heads,
                &d.card,
                &mut IndexScratch::new(ax, it, limit),
                it,
                stop,
            )?;
        }
        reserve_told(&mut told, b.told.len(), &mut storage)?;
        told.extend(b.told.iter().copied());
        // told superexpressions, sorted and without duplicates
        if assembly.is_some() {
            super::dl_rules::sort_polled(&mut told, &mut &tick)?;
            tick(told.len())?;
        } else {
            let workers = table_workers(frozen, told.len());
            sort_frozen(&mut told, workers);
        }
        told.dedup();
        // Keep the live backing capacity of `hi.top_atmost` charged through the rest
        // of `Index::build` (including `copy_values` and `dt_index` admission) and
        // release it right before returning so callers do not double-count `ix.bytes()`.
        let mut top_atmost_guard: Option<super::numeric::ScratchGuard> = None;
        // Lift at-most restrictions told directly of `owl:Thing` (and appearing as no
        // premise in the index) into `HornIx::top_atmost`, so contexts read them from
        // the index instead of copying each restriction into every context's subsumers,
        // Horn state and pending merges (roadmap item 1620, level 5).
        if ax.dl.is_none()
            && let Some(hi) = ix.horn.as_mut()
        {
            let mut work = 0usize;
            let mut poll = || -> Result<(), Halt> {
                work += 1;
                if work.is_multiple_of(POLL_WORK) && stop() {
                    return Err(Halt::Stopped);
                }
                Ok(())
            };
            let mut scratch = IndexScratch::new(ax, it, limit);
            let mut cand: Vec<(Ex, Role, Ex)> = Vec::new();
            for &(a, c) in &told {
                poll()?;
                if a != TOP {
                    break;
                }
                if let Node::AtMost1(s, filler) = it.nodes[c as usize]
                    && !hi.is(c, super::horn::HornIx::FILLER)
                    && told.binary_search_by_key(&c, |&(lhs, _)| lhs).is_err()
                {
                    scratch.push_vec(&mut cand, (c, s, filler), it)?;
                }
            }
            if !cand.is_empty() {
                let used_bytes = cand.len();
                scratch.grow(used_bytes, it)?;
                let mut used = vec![false; cand.len()];
                for &(lhs, _) in &b.conj {
                    poll()?;
                    if let Ok(pos) = cand.binary_search_by_key(&lhs, |&(d, _, _)| d) {
                        used[pos] = true;
                    }
                }
                for &(lhs, _) in &b.exist {
                    poll()?;
                    if let Ok(pos) = cand.binary_search_by_key(&lhs, |&(d, _, _)| d) {
                        used[pos] = true;
                    }
                }
                for &(lhs, _) in &disj {
                    poll()?;
                    if let Ok(pos) = cand.binary_search_by_key(&lhs, |&(d, _, _)| d) {
                        used[pos] = true;
                    }
                }
                for &(lhs, _) in &ix.universal {
                    poll()?;
                    if let Ok(pos) = cand.binary_search_by_key(&lhs, |&(d, _, _)| d) {
                        used[pos] = true;
                    }
                }
                let mut lifted: Vec<Ex> = Vec::new();
                let mut top_atmost: Vec<(Role, Ex)> = Vec::new();
                for ((d, s, filler), is_used) in cand.iter().copied().zip(used.iter().copied()) {
                    poll()?;
                    if !is_used {
                        scratch.push_vec(&mut top_atmost, (s, filler), it)?;
                        scratch.push_vec(&mut lifted, d, it)?;
                    }
                }
                let cand_bytes = cand
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(Ex, Role, Ex)>());
                drop(cand);
                scratch.release(cand_bytes);
                drop(used);
                scratch.release(used_bytes);
                if !lifted.is_empty() {
                    top_atmost.sort_unstable();
                    top_atmost.dedup();
                    top_atmost.shrink_to_fit();
                    let top_atmost_bytes = top_atmost
                        .capacity()
                        .checked_mul(std::mem::size_of::<(Role, Ex)>())
                        .ok_or(Halt::Memory(usize::MAX))?;
                    hi.top_atmost = top_atmost;
                    let mut write = 0usize;
                    for read in 0..told.len() {
                        poll()?;
                        let pair = told[read];
                        if pair.0 == TOP && lifted.binary_search(&pair.1).is_ok() {
                            continue;
                        }
                        if write != read {
                            told[write] = pair;
                        }
                        write += 1;
                    }
                    told.truncate(write);
                    drop(lifted);
                    scratch.sync_to(top_atmost_bytes, it)?;
                    top_atmost_guard = scratch.into_guard();
                }
            }
        }
        // Keep `hi.blocks` charged through the rest of `Index::build`, mirroring
        // `top_atmost_guard` above.
        let mut blocks_guard: Option<super::numeric::ScratchGuard> = None;
        #[cfg(test)]
        let use_holder_blocks = super::horn::holder_blocks_enabled();
        #[cfg(not(test))]
        let use_holder_blocks = true;
        // Split pure universals out of `told` into compact per-holder blocks on non-Tier-D
        // Horn runs (Wave OBO-Horn-2A). Purity is computed strictly from post-build node
        // flags and table memberships, never from creation origin.
        if use_holder_blocks
            && ax.dl.is_none()
            && let Some(hi) = ix.horn.as_mut()
        {
            let top_role = ix.tops[0];
            let roles = &ix.roles;
            let is_univ = |s: Role| top_role.is_some_and(|t| roles.sub(t, s));
            let mut work = 0usize;
            let mut poll = || -> Result<(), Halt> {
                work += 1;
                if work.is_multiple_of(POLL_WORK) && stop() {
                    return Err(Halt::Stopped);
                }
                Ok(())
            };
            let n = it.nodes.len();
            let mut scratch = IndexScratch::new(ax, it, limit);
            scratch.grow(n, it)?;
            let mut pure = vec![false; n];
            let mut any_pure = false;
            for (u, node) in it.nodes.iter().enumerate() {
                poll()?;
                if let Node::Forall(s, _) = *node
                    && !is_univ(s)
                    && !hi.is(
                        u as Ex,
                        super::horn::HornIx::UNFOLDED
                            | super::horn::HornIx::GLOBAL
                            | super::horn::HornIx::FILLER,
                    )
                {
                    pure[u] = true;
                    any_pure = true;
                }
            }
            if any_pure {
                // Disqualify any universal with side obligations or non-told derivation paths.
                for &(lhs, _) in &told {
                    poll()?;
                    pure[lhs as usize] = false;
                }
                for &(lhs, (_, k)) in &b.conj {
                    poll()?;
                    pure[lhs as usize] = false;
                    pure[k as usize] = false;
                }
                for &(lhs, (_, x)) in &b.exist {
                    poll()?;
                    pure[lhs as usize] = false;
                    pure[x as usize] = false;
                }
                for &(lhs, _) in &disj {
                    poll()?;
                    pure[lhs as usize] = false;
                }
                for &(f, x) in &ix.universal {
                    poll()?;
                    pure[f as usize] = false;
                    pure[x as usize] = false;
                }
                for &(_, x) in &b.selfs {
                    poll()?;
                    pure[x as usize] = false;
                }
                for &(_, succ) in b.succ.iter().chain(&data_succ) {
                    poll()?;
                    pure[succ as usize] = false;
                }
                for &(m, (_, f, orig)) in &hi.body_exist {
                    poll()?;
                    pure[m as usize] = false;
                    pure[f as usize] = false;
                    pure[orig as usize] = false;
                }
                for k in &ax.keys {
                    poll()?;
                    pure[k.class as usize] = false;
                }
                for node in &it.nodes {
                    poll()?;
                    match *node {
                        Node::Exist(_, f) | Node::Forall(_, f) | Node::AtMost1(_, f) => {
                            pure[f as usize] = false;
                        }
                        Node::Conj(a, b_op) => {
                            pure[a as usize] = false;
                            pure[b_op as usize] = false;
                        }
                        _ => {}
                    }
                }
                // Count exact holder blocks and pair totals from `told` (sorted by `(holder, rhs)`).
                let mut num_blocks = 0usize;
                let mut total_all = 0usize;
                let mut total_r4 = 0usize;
                let mut last_holder: Option<Ex> = None;
                for &(holder, u) in &told {
                    poll()?;
                    if !pure[u as usize] {
                        continue;
                    }
                    if last_holder != Some(holder) {
                        num_blocks += 1;
                        last_holder = Some(holder);
                    }
                    total_all += 1;
                    if let Node::Forall(s, _) = it.nodes[u as usize]
                        && ix.roles.inv(s).is_some()
                    {
                        total_r4 += 1;
                    }
                }
                if num_blocks > 0 {
                    let block_id_bytes = n
                        .checked_mul(size_of::<u32>())
                        .ok_or(Halt::Memory(usize::MAX))?;
                    let offsets_bytes = num_blocks
                        .checked_add(1)
                        .and_then(|c| c.checked_mul(3 * size_of::<u32>()))
                        .ok_or(Halt::Memory(usize::MAX))?;
                    let lens_bytes = num_blocks
                        .checked_mul(2 * size_of::<u32>())
                        .ok_or(Halt::Memory(usize::MAX))?;
                    let all_bytes = total_all
                        .checked_mul(size_of::<(Role, Ex)>())
                        .ok_or(Halt::Memory(usize::MAX))?;
                    let r3_roles_bytes = total_all
                        .checked_mul(size_of::<Role>())
                        .ok_or(Halt::Memory(usize::MAX))?;
                    let r4_bytes = total_r4
                        .checked_mul(size_of::<(Role, Ex)>())
                        .ok_or(Halt::Memory(usize::MAX))?;
                    let total_alloc = block_id_bytes
                        .checked_add(offsets_bytes)
                        .and_then(|x| x.checked_add(lens_bytes))
                        .and_then(|x| x.checked_add(all_bytes))
                        .and_then(|x| x.checked_add(r3_roles_bytes))
                        .and_then(|x| x.checked_add(r4_bytes))
                        .ok_or(Halt::Memory(usize::MAX))?;
                    scratch.grow(total_alloc, it)?;

                    // Every raw offset and 1-based block id is bounded by total_all.
                    u32::try_from(total_all).map_err(|_| Halt::Memory(usize::MAX))?;
                    let workers = table_workers(frozen, total_all).min(num_blocks);
                    let mut block_id = exact_vec(n)?;
                    block_id.resize(n, 0u32);
                    let mut all_at = exact_vec(num_blocks + 1)?;
                    let mut all = exact_vec(total_all)?;
                    let mut r3_len = exact_vec(num_blocks)?;
                    let mut r3_roles_at = exact_vec(num_blocks + 1)?;
                    let mut r3_roles_len = exact_vec(num_blocks)?;
                    let mut r3_roles = exact_vec(total_all)?;
                    let mut r4_at = exact_vec(num_blocks + 1)?;
                    let mut r4 = exact_vec(total_r4)?;

                    let mut block_work = 0usize;
                    let mut poll_block = |steps: usize| -> Result<(), Halt> {
                        let next = block_work.wrapping_add(steps);
                        if next / 32 != block_work / 32 && stop() {
                            return Err(Halt::Stopped);
                        }
                        block_work = next;
                        Ok(())
                    };
                    let mut read = 0usize;
                    let mut write = 0usize;
                    let mut bid = 0u32;
                    while read < told.len() {
                        poll_block(1)?;
                        let holder = told[read].0;
                        let run_start = read;
                        let mut has_pure = false;
                        while read < told.len() && told[read].0 == holder {
                            poll_block(1)?;
                            if pure[told[read].1 as usize] {
                                has_pure = true;
                            }
                            read += 1;
                        }
                        if !has_pure {
                            if write != run_start {
                                told.copy_within(run_start..read, write);
                            }
                            write += read - run_start;
                            continue;
                        }
                        bid += 1;
                        block_id[holder as usize] = bid;
                        let a_start = all.len();
                        let r4_start = r4.len();
                        let rr_start = r3_roles.len();
                        all_at.push(a_start as u32);
                        r4_at.push(r4_start as u32);
                        r3_roles_at.push(rr_start as u32);
                        for k in run_start..read {
                            poll_block(1)?;
                            let pair = told[k];
                            if pure[pair.1 as usize] {
                                if let Node::Forall(s, a) = it.nodes[pair.1 as usize] {
                                    all.push((s, a));
                                    if let Some(inv_s) = ix.roles.inv(s) {
                                        r4.push((inv_s, a));
                                    }
                                }
                            } else {
                                if write != k {
                                    told[write] = pair;
                                }
                                write += 1;
                            }
                        }
                        if workers > 1 {
                            continue;
                        }
                        let a_slice = &mut all[a_start..];
                        if a_slice.len() > 32 {
                            super::dl_rules::sort_polled(a_slice, &mut poll_block)?;
                        } else if a_slice.len() > 1 {
                            poll_block(a_slice.len())?;
                            a_slice.sort_unstable();
                        }
                        // Deduplicate `(s, a)` in place within the block tail.
                        let mut a_write = a_start;
                        for k in a_start..all.len() {
                            poll_block(1)?;
                            if a_write == a_start || all[k] != all[a_write - 1] {
                                all[a_write] = all[k];
                                a_write += 1;
                            }
                        }
                        all.truncate(a_write);
                        r3_len.push((a_write - a_start) as u32);
                        let mut last_role: Option<Role> = None;
                        for &(s, _) in &all[a_start..a_write] {
                            poll_block(1)?;
                            if last_role != Some(s) {
                                r3_roles.push(s);
                                last_role = Some(s);
                            }
                        }
                        r3_roles_len.push((r3_roles.len() - rr_start) as u32);
                        let r4_slice = &mut r4[r4_start..];
                        if r4_slice.len() > 32 {
                            super::dl_rules::sort_polled(r4_slice, &mut poll_block)?;
                        } else if r4_slice.len() > 1 {
                            poll_block(r4_slice.len())?;
                            r4_slice.sort_unstable();
                        }
                        let mut r4_write = r4_start;
                        for k in r4_start..r4.len() {
                            poll_block(1)?;
                            if r4_write == r4_start || r4[k] != r4[r4_write - 1] {
                                r4[r4_write] = r4[k];
                                r4_write += 1;
                            }
                        }
                        r4.truncate(r4_write);
                    }
                    told.truncate(write);
                    all_at.push(all.len() as u32);
                    r3_roles_at.push(r3_roles.len() as u32);
                    r4_at.push(r4.len() as u32);

                    drop(pure);
                    scratch.release(n);
                    hi.blocks = super::horn::HolderBlocks {
                        block_id,
                        all_at,
                        all,
                        r3_len,
                        r3_roles_at,
                        r3_roles_len,
                        r3_roles,
                        r4_at,
                        r4,
                    };
                    if workers > 1 {
                        finish_holder_rows(&mut hi.blocks, workers);
                    }
                    hi.blocks.r3_roles.shrink_to_fit();
                    hi.blocks.all.shrink_to_fit();
                    hi.blocks.r4.shrink_to_fit();
                    let retained_bytes = hi.blocks.bytes();
                    scratch.sync_to(retained_bytes, it)?;
                    blocks_guard = scratch.into_guard();
                } else {
                    drop(pure);
                    scratch.release(n);
                }
            } else {
                drop(pure);
                scratch.release(n);
            }
        }
        let workers = table_workers(frozen, told.len());
        ix.told = if workers > 1 {
            frozen_group(
                &mut told,
                &mut ix.heads,
                |h| &mut h.told,
                true,
                workers,
                &mut storage,
                &tick,
            )?
        } else {
            group(&told, |h| &mut h.told, &mut ix.heads, &mut storage, &tick)?
        };
        let final_told_bytes = told.capacity().saturating_mul(size_of::<(Ex, Ex)>());
        drop(told);
        if let Some(g) = &mut storage {
            g.release(final_told_bytes);
        }
        let mut sorted = |pairs: &mut [(Ex, (Ex, Ex))], span: fn(&mut Head) -> &mut Span| {
            let workers = table_workers(frozen, pairs.len());
            if workers > 1
                && ix.heads.len() * size_of::<u32>() >= workers * size_of::<TileOffsets>()
            {
                frozen_group(
                    pairs,
                    &mut ix.heads,
                    span,
                    false,
                    workers,
                    &mut storage,
                    &tick,
                )
            } else {
                group_sorted(pairs, span, &mut ix.heads, &mut storage, &tick)
            }
        };
        ix.conj = sorted(&mut b.conj, |h| &mut h.conj)?;
        ix.exist = sorted(&mut b.exist, |h| &mut h.exist)?;
        ix.disjoint = group(&disj, |h| &mut h.disj, &mut ix.heads, &mut storage, &tick)?;
        ix.selfs = std::mem::take(&mut b.selfs);
        ix.selfs.sort_unstable();
        drop(disj);
        drop(data_succ);
        if assembly.is_some() {
            let n = it.individuals.len();
            tick(n.saturating_mul(2 * (1 + super::horn::log_steps(n))))?;
        }
        ix.keys = ax.keys.clone();
        if ax.horn.is_none() && ax.dl.is_none() {
            let nominals = it.met_nominals();
            let anonymous = it.met_anonymous_nominals();
            ix.nominal_selfs = !ix.selfs.is_empty() && !nominals.is_empty();
            ix.nominals = nominals;
            ix.anonymous = anonymous;
        } else {
            ix.nominal_selfs = !ix.selfs.is_empty() && it.has_nominals();
            ix.nominals = it.nominals().collect();
            // A Horn fallback can meet previously declared names in a different
            // order. Incremental invalidation searches by expression id, while
            // rooted Tier D searches its own list by individual id.
            if ax.horn.is_some() {
                ix.nominals.sort_unstable();
            }
            ix.anonymous = it.anonymous_nominals();
        }
        ix.vals = it.copy_values()?;
        ix.numeric_ledger = it.ranges.ledger.clone();
        // Later admissions include the whole index in their estimate. These
        // role tables, heads, grouped output buffers and retained `body_exist`
        // markers already have a grant.
        let assembled_bytes = storage.as_ref().map_or(0, |g| g.bytes()).saturating_add(
            if body_exist_scratch
                .as_ref()
                .is_some_and(|s| s.guard.is_some())
            {
                retained_body_exist_bytes
            } else {
                0
            },
        );
        if let Some(d) = &ax.dl {
            let mut dx = super::dl_rules::DlIx::new(d, &ax.disjoint, &ix, it.nodes.len());
            let mut reads = 0usize;
            let mut tick = |n: usize| {
                reads += n;
                if reads >= 128 {
                    reads = 0;
                    if stop() {
                        return Err(Halt::Stopped);
                    }
                }
                Ok(())
            };
            let halt = |e| match e {
                super::Error::Memory { used, .. } => Halt::Memory(used),
                _ => Halt::Stopped,
            };
            let mut dl_committed = assembled_bytes;
            let needs_top = dx.root.is_some();
            let needs_rdis = !d.rdis.is_empty();
            let needs_card = dx.counting && !d.card.is_empty();
            let needs_virt_univ_safe = dx.counting && dx.root.is_none() && !ix.roles.sup.is_empty();
            let needs_guards = dx.wants_guards(&mut tick)?;
            if needs_top || needs_rdis || needs_card || needs_virt_univ_safe || needs_guards {
                if stop() {
                    return Err(Halt::Stopped);
                }
                let mut charge = it.ranges.budget.as_ref().map(|b| b.scratch_guard());
                let mut pair_budget = super::horn::PairBudget::new(limit, ax);
                // The side tables and the directory of guarded rows are admitted on top
                // of the index built so far, which the caller admits only after the build.
                // The directory is optional. When it alone asks for this admission, a
                // refusal here is no refusal of the index: the caller's own admission
                // decides that, as it does for a run without a directory, and the run
                // keeps the plain postings.
                let directory_only =
                    !needs_top && !needs_rdis && !needs_card && !needs_virt_univ_safe;
                let mut directory_refused = false;
                #[cfg(test)]
                let mut index_charged = 0usize;
                if charge.is_some() || limit.is_some() {
                    let base_index = ix
                        .bytes_poll(&mut tick)?
                        .checked_add(dx.bytes_poll(&mut tick)?)
                        .ok_or(Halt::Memory(usize::MAX))?;
                    let admitted = if let Some(g) = &mut charge {
                        g.grow(base_index.saturating_sub(assembled_bytes))
                            .map_err(halt)
                    } else {
                        pair_budget.init_baseline_poll(it, &mut tick)?;
                        pair_budget.set_fixed(base_index);
                        pair_budget.check(it, 0)
                    };
                    match admitted {
                        Ok(()) => {}
                        Err(Halt::Memory(_)) if directory_only => directory_refused = true,
                        Err(e) => return Err(e),
                    }
                    #[cfg(test)]
                    {
                        index_charged = base_index;
                    }
                }
                let mut live_scratch = 0usize;
                let mut admit = |bytes: usize, grow: bool| -> Result<(), Halt> {
                    if bytes == 0 {
                        return Ok(());
                    }
                    if grow {
                        // a refused grant leaves the count of live scratch as it was
                        let grown = live_scratch
                            .checked_add(bytes)
                            .ok_or(Halt::Memory(usize::MAX))?;
                        if let Some(g) = &mut charge {
                            g.grow(bytes).map_err(halt)?;
                        } else if pair_budget.is_bounded() {
                            pair_budget.check(it, grown)?;
                        }
                        live_scratch = grown;
                    } else {
                        let drop_bytes = bytes.min(live_scratch);
                        live_scratch -= drop_bytes;
                        if let Some(g) = &mut charge {
                            g.release(drop_bytes);
                        }
                    }
                    Ok(())
                };
                let mut retained = 0usize;
                if needs_top {
                    retained =
                        dx.build_universal_rows(&ix, it.nodes.len(), &mut tick, &mut admit)?;
                    let top_bytes = dx.build_top_universals(&ix, &mut tick, &mut admit, &stop)?;
                    retained = retained
                        .checked_add(top_bytes)
                        .ok_or(Halt::Memory(usize::MAX))?;
                }
                if needs_rdis {
                    let rdis_bytes = dx.build_rdis(d, &ix, &mut tick, &mut admit, true)?;
                    retained = retained
                        .checked_add(rdis_bytes)
                        .ok_or(Halt::Memory(usize::MAX))?;
                }
                if needs_card {
                    let card_bytes =
                        dx.build_card(d, &ix, &ax.disjoint, it.nodes.len(), &mut tick, &mut admit)?;
                    retained = retained
                        .checked_add(card_bytes)
                        .ok_or(Halt::Memory(usize::MAX))?;
                }
                if needs_virt_univ_safe {
                    let safe_bytes = dx.build_virt_univ_safe(&ix, &mut tick, &mut admit)?;
                    retained = retained
                        .checked_add(safe_bytes)
                        .ok_or(Halt::Memory(usize::MAX))?;
                }
                if needs_guards && !directory_refused {
                    // A refused admission allocates nothing, and the run keeps the plain
                    // postings, which give the same answer. A stop still ends the build.
                    match dx.build_guards(&mut tick, &mut admit) {
                        Ok(guard_bytes) => {
                            #[cfg(test)]
                            super::admission_test::hit(
                                super::admission_test::Point::GuardDirectory {
                                    charged: if charge.is_some() || limit.is_some() {
                                        index_charged.saturating_add(retained)
                                    } else {
                                        0
                                    },
                                    directory: guard_bytes,
                                    index: ix.bytes().saturating_add(
                                        dx.bytes_poll(&mut |_| {
                                            Ok::<(), std::convert::Infallible>(())
                                        })
                                        .unwrap_or_else(|e| match e {}),
                                    ),
                                },
                            );
                            retained = retained
                                .checked_add(guard_bytes)
                                .ok_or(Halt::Memory(usize::MAX))?;
                        }
                        Err(Halt::Memory(_)) => directory_refused = true,
                        Err(e) => return Err(e),
                    }
                }
                #[cfg(test)]
                if directory_refused {
                    super::admission_test::hit(super::admission_test::Point::GuardRefused);
                }
                #[cfg(not(test))]
                let _ = directory_refused;
                it.guards_built = dx.has_guards();
                if let Some(g) = charge {
                    g.commit_retained(retained).map_err(halt)?;
                    dl_committed += retained;
                }
            }
            ix.dl = Some(Box::new(dx));
            if !d.irreflexive.is_empty() {
                let count = ix.roles.sup.len();
                if stop() {
                    return Err(Halt::Stopped);
                }
                let mut charge = it.ranges.budget.as_ref().map(|b| b.scratch_guard());
                if charge.is_some() || limit.is_some() {
                    let index_bytes = ix
                        .bytes_poll(&mut tick)?
                        .saturating_sub(dl_committed)
                        .saturating_add(count);
                    if let Some(g) = &mut charge {
                        g.grow(index_bytes).map_err(halt)?;
                    } else {
                        super::horn::PairBudget::new(limit, ax).check(it, index_bytes)?;
                    }
                }
                let mut irreflexive = vec![false; count];
                for &r in &d.irreflexive {
                    tick(1)?;
                    irreflexive[r as usize] = true;
                    if let Some(i) = ix.roles.inv(r) {
                        irreflexive[i as usize] = true;
                    }
                }
                // The hierarchy is transitively closed. Roles marked during this
                // pass are also irreflexive, so they can serve as superroles.
                for (r, sup) in ix.roles.sup.iter().enumerate() {
                    tick(1)?;
                    if irreflexive[r] {
                        continue;
                    }
                    for &s in sup {
                        tick(1)?;
                        if irreflexive[s as usize] {
                            irreflexive[r] = true;
                            break;
                        }
                    }
                }
                if let Some(g) = charge {
                    g.commit_retained(count).map_err(halt)?;
                    dl_committed = dl_committed.saturating_add(count);
                }
                ix.dl.as_mut().expect("Tier D index").irreflexive = irreflexive;
            }
            let need_nom = ix
                .dl
                .as_deref()
                .is_some_and(|dx| dx.root.is_some() && dx.counting && !dx.atmosts.is_empty());
            if need_nom {
                let reads = std::cell::Cell::new(0usize);
                let tick = |n: usize| {
                    let next = reads.get() + n;
                    if next >= 128 {
                        reads.set(0);
                        if stop() {
                            return Err(Halt::Stopped);
                        }
                    } else {
                        reads.set(next);
                    }
                    Ok(())
                };
                if stop() {
                    return Err(Halt::Stopped);
                }
                let mut consts = 0u32;
                for &(u, _) in &ix.dl.as_deref().expect("Tier D index").consts {
                    tick(1)?;
                    consts = consts.max(u.saturating_add(1));
                }
                let mut charge = it.ranges.budget.as_ref().map(|b| b.scratch_guard());
                let nom = {
                    let dx = ix.dl.as_deref().expect("Tier D index");
                    let mut admit = |peak_bytes: usize| -> Result<(), Halt> {
                        if charge.is_some() || limit.is_some() {
                            let mut tick_admit = |n: usize| tick(n);
                            let index_bytes = ix
                                .bytes_poll(&mut tick_admit)?
                                .checked_add(peak_bytes)
                                .ok_or(Halt::Memory(usize::MAX))?;
                            if let Some(g) = &mut charge {
                                g.grow(index_bytes.saturating_sub(dl_committed))
                                    .map_err(halt)?;
                            } else {
                                super::horn::PairBudget::new(limit, ax).check(it, index_bytes)?;
                            }
                        }
                        Ok(())
                    };
                    let mut tick_build = |n: usize| tick(n);
                    super::dl_rules::NomIx::build(
                        consts,
                        dx.atmosts.iter().map(|&(_, n, q)| (q, n)),
                        super::dl_rules::nom_depth(),
                        &mut admit,
                        &mut tick_build,
                        || Halt::Memory(usize::MAX),
                    )?
                };
                let retained = nom.bytes();
                if let Some(g) = charge {
                    g.commit_retained(retained).map_err(halt)?;
                }
                ix.dl.as_mut().expect("Tier D index").nom = Some(Box::new(nom));
            }
        }
        // the Horn rules pass over dominated successors when no context's conclusions
        // depend on its predecessors (item 710)
        let plain = super::saturate::plain(&ix);
        if let Some(h) = ix.horn.as_mut() {
            h.dominate = plain;
        }
        if ax.dl.is_none()
            && let Some(run) = it.dt_run.as_deref()
        {
            ix.dt = Some(Box::new(dt_index(
                ax,
                it,
                run,
                &ix,
                &b,
                refire,
                refire_guard,
            )?));
        }
        drop(body_exist_scratch);
        drop(top_atmost_guard);
        drop(blocks_guard);
        let extra_told = std::mem::take(&mut b.told);
        drop(b);
        let mut counts_guard = None;
        if counted && ix.tops.iter().all(Option::is_none) && ix.dt.is_none() {
            if stop() {
                return Err(Halt::Stopped);
            }
            // Optional occurrence counts are pre-admitted on the build budget while the
            // built index, any handed-back index in the budget floor, and `extra_told`
            // are live. A budget or pool refusal leaves the index usable without counts.
            let max_extra = reflexive_range_count.checked_add(extra_told.len());
            let counts_bytes =
                max_extra.and_then(|n| patch::Counts::build_bytes(it.nodes.len(), n));
            let extra_told_bytes = extra_told
                .capacity()
                .checked_mul(std::mem::size_of::<(Ex, Ex)>());
            let mut since_poll = 0usize;
            let ix_bytes = ix.bytes_poll(&mut |work| {
                since_poll = since_poll.saturating_add(work);
                if since_poll >= POLL_CHANGED {
                    since_poll = 0;
                    if stop() {
                        return Err(Halt::Stopped);
                    }
                }
                Ok(())
            })?;
            let interner_growth = it.bytes().saturating_sub(interner_before);
            let total_admit = counts_bytes
                .and_then(|c| extra_told_bytes.and_then(|e| c.checked_add(e)))
                .and_then(|n| n.checked_add(ix_bytes.saturating_sub(assembled_bytes)))
                .and_then(|n| n.checked_add(interner_growth));
            let mut guard = it.ranges.budget.as_ref().map(|b| b.scratch_guard());
            let admitted = match (guard.as_mut(), total_admit) {
                (Some(g), Some(bytes)) => match g.grow(bytes) {
                    Ok(()) => true,
                    Err(super::Error::Memory { .. }) => {
                        #[cfg(test)]
                        patch::COUNTS_BUILD_REFUSALS.with(|c| c.set(c.get() + 1));
                        false
                    }
                    Err(_) => return Err(Halt::Stopped),
                },
                (Some(_), None) => {
                    #[cfg(test)]
                    patch::COUNTS_BUILD_REFUSALS.with(|c| c.set(c.get() + 1));
                    false
                }
                (None, Some(bytes)) => !limit.is_some_and(|m| bytes > m),
                (None, None) => false,
            };
            if admitted {
                ix.counts = patch::Counts::of(ax, &ix, it, &extra_told, stop)?.map(Box::new);
                drop(extra_told);
                if let Some(g) = guard.as_mut() {
                    let actual_counts = ix.counts.as_ref().map_or(0, |c| c.bytes());
                    let released = extra_told_bytes
                        .unwrap_or(0)
                        .saturating_add(counts_bytes.unwrap_or(0).saturating_sub(actual_counts));
                    g.release(released);
                }
                counts_guard = guard;
            } else {
                drop(extra_told);
                drop(guard);
            }
        }
        // Add the optional copies after the assembly admissions. Both guards
        // hold their live bytes until the caller takes over the index and interner.
        ix.share_exist(it, &mut storage, &tick)?;
        drop(counts_guard);
        Ok(ix)
    }
}

/// What the checker's rule reads: the roles of the checker components with their
/// superroles, ranges and functionality, and the body atoms with their told subsumers,
/// from the atoms this run's axioms reach, never from the interner's whole table.
fn dt_index(
    ax: &Axioms,
    it: &Interner,
    run: &DtRun,
    ix: &Index,
    b: &Builder,
    refire: RefireMap,
    refire_guard: Option<super::numeric::ScratchGuard>,
) -> Result<super::dt_sat::DtIx, Halt> {
    use super::dt_sat::{Body, DtIx, RoleIx};
    use super::dtcheck::range::map_buckets_for;
    let checker_comp = |r: Role| -> Option<u32> {
        match it.roles.get(r as usize) {
            Some(RoleName::Data(d)) if run.comps.checker(d) => run.comps.component(d),
            _ => None,
        }
    };
    let mut n_checker_roles = 0usize;
    let mut exact_supers = 0usize;
    for r in 0..it.roles.len() {
        let role = r as Role;
        if let Some(comp) = checker_comp(role) {
            n_checker_roles += 1;
            if let Some(sup) = ix.roles.sup.get(r) {
                exact_supers = exact_supers.saturating_add(
                    sup.iter()
                        .filter(|&&s| s != role && checker_comp(s) == Some(comp))
                        .count(),
                );
            }
        }
    }
    let exact_ranges = ax
        .dt_ranges
        .iter()
        .filter(|&&(r, _)| checker_comp(r).is_some())
        .count();
    let exact_disjoint = ax
        .dt_disjoint
        .iter()
        .filter(|&&(a, b)| checker_comp(a).is_some() && checker_comp(b).is_some())
        .count();
    let roles_backing = if n_checker_roles == 0 {
        0
    } else {
        map_buckets_for(n_checker_roles)
            .saturating_mul(std::mem::size_of::<(Role, RoleIx)>() + 1)
            .saturating_add(16)
    };
    // Pushing `k` items into `Vec::new()` reaches capacity <= 4*k (including min-4 for k=1)
    // and peak growth <= 4*k for every k >= 0; `supers` is preallocated to exact length.
    let roles_est = roles_backing
        .saturating_add(n_checker_roles.saturating_mul(std::mem::size_of::<Role>()))
        .saturating_add(exact_supers.saturating_mul(std::mem::size_of::<Role>()))
        .saturating_add(
            exact_ranges
                .saturating_mul(4)
                .saturating_mul(std::mem::size_of::<super::dtcheck::range::Rid>()),
        );
    let told_bytes: usize = b
        .dt_body
        .iter()
        .map(|&e| ix.told_of(ix.head(e)).len().saturating_mul(4))
        .sum();
    let ncomps = run.comps.len();
    let body_est = ncomps
        .saturating_mul(std::mem::size_of::<Vec<Body>>() + 1)
        .saturating_add(
            b.dt_body
                .len()
                .saturating_mul(4)
                .saturating_mul(std::mem::size_of::<Body>()),
        )
        .saturating_add(told_bytes);
    let disjoint_est = exact_disjoint.saturating_mul(std::mem::size_of::<(Role, Role)>());
    let clone_est = std::mem::size_of::<DtIx>()
        .saturating_add(
            it.dt
                .atoms
                .len()
                .saturating_mul(std::mem::size_of::<DtKey>()),
        )
        .saturating_add(
            it.dt
                .ranges()
                .map_or_else(super::dtcheck::range::Ranges::default_bytes, |r| r.bytes()),
        )
        .saturating_add(run.comps.bytes());
    let total_est = roles_est
        .saturating_add(body_est)
        .saturating_add(disjoint_est)
        .saturating_add(clone_est)
        .saturating_add(refire.bytes())
        .saturating_add(256);
    let mut guard = refire_guard.or_else(|| it.ranges.budget.as_ref().map(|b| b.scratch_guard()));
    if let Some(g) = guard.as_mut() {
        let extra = total_est.saturating_sub(g.bytes());
        g.grow(extra).map_err(|e| match e {
            super::Error::Memory { used, .. } => Halt::Memory(used),
            _ => Halt::Stopped,
        })?;
    }
    let mut roles: FxHashMap<Role, RoleIx> =
        FxHashMap::with_capacity_and_hasher(n_checker_roles, Default::default());
    for (r, name) in it.roles.iter().enumerate() {
        if let RoleName::Data(d) = name
            && run.comps.checker(d)
            && let Some(comp) = run.comps.component(d)
        {
            roles.insert(
                r as Role,
                RoleIx {
                    comp,
                    supers: Vec::new(),
                    ranges: Vec::new(),
                    functional: false,
                },
            );
        }
    }
    let ids: Vec<Role> = roles.keys().copied().collect();
    for r in ids {
        let comp = roles[&r].comp;
        let sup_slice = ix
            .roles
            .sup
            .get(r as usize)
            .map_or(&[][..], |v| v.as_slice());
        let nsup = sup_slice
            .iter()
            .filter(|&&s| s != r && roles.get(&s).is_some_and(|x| x.comp == comp))
            .count();
        let mut supers = Vec::with_capacity(nsup);
        for &s in sup_slice {
            if s != r && roles.get(&s).is_some_and(|x| x.comp == comp) {
                supers.push(s);
            }
        }
        if let Some(x) = roles.get_mut(&r) {
            x.supers = supers;
        }
    }
    for &(r, x) in &ax.dt_ranges {
        if let Some(ri) = roles.get_mut(&r) {
            ri.ranges.push(x);
        }
    }
    for &r in &ax.functional {
        if let Some(ri) = roles.get_mut(&r) {
            ri.functional = true;
        }
    }
    let mut body: Vec<Vec<Body>> = (0..ncomps).map(|_| Vec::new()).collect();
    for &e in &b.dt_body {
        let Node::DtAtom(id) = it.nodes[e as usize] else {
            continue;
        };
        let key = it.dt.atoms[id as usize];
        let Some(comp) = roles.get(&key.role).map(|r| r.comp) else {
            continue;
        };
        // an atom the Horn rules also read as a filler, or that holds a block of pure
        // universals (which carry no refire marker), has more than its told uses
        let other = b.dt_other.contains(&e)
            || ix
                .horn
                .as_ref()
                .is_some_and(|h| h.is(e, super::horn::HornIx::FILLER) || h.blocks.has(e));
        // a told subsumer that has no marker for the atom's component, such as one the
        // Horn index tells after the markers are made, would make the rule's answer
        // depend on the order of the conclusions, so the atom has more than its told uses
        let told: Option<Box<[Ex]>> = (!other)
            .then(|| {
                let raw = ix.told_of(ix.head(e));
                let ntold = raw
                    .iter()
                    .filter(|&&t| !matches!(it.nodes[t as usize], Node::DtFire(_)))
                    .count();
                let mut v = Vec::with_capacity(ntold);
                for &t in raw {
                    if !matches!(it.nodes[t as usize], Node::DtFire(_)) {
                        v.push(t);
                    }
                }
                v.into_boxed_slice()
            })
            .filter(|ts| {
                ts.iter().all(|&t| {
                    t == TOP
                        || refire
                            .get(&t)
                            .is_some_and(|cs| cs.binary_search(&comp).is_ok())
                })
            });
        debug_assert!(
            key.at_least,
            "a body atom of the Horn tier is an at-least atom"
        );
        body[comp as usize].push(Body { e, told });
    }
    // Canonicalize body order by expression id so reordering unchanged axioms does not
    // alter `DtIx::align` or cache keys.
    for v in &mut body {
        v.sort_unstable_by_key(|b| b.e);
    }
    let mut disjoint: Vec<(Role, Role)> = Vec::with_capacity(exact_disjoint);
    for &(a, b) in &ax.dt_disjoint {
        if roles.contains_key(&a) && roles.contains_key(&b) {
            disjoint.push((a, b));
        }
    }
    disjoint.sort_unstable();
    disjoint.dedup();
    let dt_ix = DtIx::new(
        it.dt.atoms.clone(),
        roles,
        body,
        disjoint,
        it.dt.ranges().cloned().unwrap_or_default(),
        run.comps.clone(),
        refire,
    );
    let retained = dt_ix.bytes();
    debug_assert!(
        total_est >= retained,
        "dt_index upfront estimate {total_est} must cover retained DtIx::bytes() {retained}"
    );
    if let Some(g) = guard {
        g.commit_retained(retained).map_err(|e| match e {
            super::Error::Memory { used, .. } => Halt::Memory(used),
            _ => Halt::Stopped,
        })?;
    }
    Ok(dt_ix)
}

/// The component of a checker atom, by its role, when the run's axioms reach it.
fn dt_comp(it: &Interner, run: &DtRun, e: Ex) -> Option<u32> {
    let Node::DtAtom(id) = it.nodes[e as usize] else {
        return None;
    };
    let role = it.dt.atoms[id as usize].role;
    match &it.roles[role as usize] {
        RoleName::Data(d) if run.comps.checker(d) => run.comps.component(d),
        _ => None,
    }
}

/// The low bits record whether the vector is sorted and whether it has resumed after
/// a deferred growth. A target indexes `Interner::nodes`, whose entries are at least
/// two bytes and whose backing is bounded by `isize::MAX` bytes.
struct RefireEntry {
    target_and_flags: usize,
    components: Vec<u32>,
}

const _: () = assert!(std::mem::size_of::<RefireEntry>() == std::mem::size_of::<(Ex, Vec<u32>)>());
const _: () = assert!(std::mem::size_of::<Node>() >= 2);

impl RefireEntry {
    const SORTED: usize = 1;
    const RESUMED: usize = 2;

    fn target(&self) -> Ex {
        (self.target_and_flags >> 2) as Ex
    }

    fn sorted(&self) -> bool {
        self.target_and_flags & Self::SORTED != 0
    }

    fn resumed(&self) -> bool {
        self.target_and_flags & Self::RESUMED != 0
    }

    fn set_sorted(&mut self) {
        self.target_and_flags |= Self::SORTED;
    }

    fn resume(&mut self) {
        self.target_and_flags = (self.target_and_flags & !Self::SORTED) | Self::RESUMED;
    }
}

#[derive(Default)]
pub(super) struct RefireMap {
    table: hashbrown::HashTable<RefireEntry>,
}

const _: () =
    assert!(std::mem::size_of::<RefireMap>() == std::mem::size_of::<FxHashMap<Ex, Vec<u32>>>());

impl RefireMap {
    #[inline]
    fn hash(target: Ex) -> u64 {
        use std::hash::BuildHasher;
        rustc_hash::FxBuildHasher.hash_one(target)
    }

    pub(super) fn get(&self, target: &Ex) -> Option<&Vec<u32>> {
        self.table
            .find(Self::hash(*target), |entry| entry.target() == *target)
            .map(|entry| &entry.components)
    }

    /// Inserts an absent target that indexes the interner's node vector.
    pub(super) fn insert(&mut self, target: Ex, components: Vec<u32>) {
        debug_assert!(target as usize <= usize::MAX >> 2);
        self.table.insert_unique(
            Self::hash(target),
            RefireEntry {
                target_and_flags: (target as usize) << 2,
                components,
            },
            |entry| Self::hash(entry.target()),
        );
    }

    fn table_bytes(&self) -> usize {
        super::dtcheck::range::table_backing_bytes::<RefireEntry>(self.table.capacity())
    }

    pub(super) fn bytes(&self) -> usize {
        self.bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }

    pub(super) fn bytes_poll<E>(
        &self,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<usize, E> {
        let mut total = self.table_bytes();
        for entry in self.table.iter() {
            tick(1)?;
            total = total.saturating_add(
                entry
                    .components
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            );
        }
        Ok(total)
    }

    pub(super) fn logical_bytes(&self) -> usize {
        self.table
            .len()
            .saturating_mul(std::mem::size_of::<RefireEntry>())
            .saturating_add(
                self.table
                    .iter()
                    .map(|entry| {
                        entry
                            .components
                            .len()
                            .saturating_mul(std::mem::size_of::<u32>())
                    })
                    .sum::<usize>(),
            )
    }
}

/// Doubles a refire component vector's capacity through `refire_guard`, admitting the full
/// destination allocation while the old backing is still charged and releasing the old
/// backing charge immediately afterward.
fn dt_fires_grow_vec(
    cs: &mut Vec<u32>,
    refire_guard: &mut Option<super::numeric::ScratchGuard>,
    map_charged: usize,
    vec_charged: &mut usize,
) -> Result<(), Halt> {
    let old_bytes = cs.capacity().saturating_mul(std::mem::size_of::<u32>());
    let next_cap = cs.capacity().saturating_mul(2).max(4);
    let next_bytes = next_cap.saturating_mul(std::mem::size_of::<u32>());
    if let Some(g) = refire_guard.as_mut() {
        g.grow(next_bytes).map_err(dt_fires_halt)?;
    }
    cs.reserve_exact(next_cap - cs.len());
    let new_bytes = cs.capacity().saturating_mul(std::mem::size_of::<u32>());
    *vec_charged = vec_charged
        .saturating_sub(old_bytes)
        .saturating_add(new_bytes);
    if let Some(g) = refire_guard.as_mut() {
        let target = map_charged.saturating_add(*vec_charged);
        if g.bytes() > target {
            g.shrink(g.bytes() - target);
        } else if target > g.bytes() {
            g.grow(target - g.bytes()).map_err(dt_fires_halt)?;
        }
    }
    Ok(())
}

type RefireScratch = (RefireMap, Option<super::numeric::ScratchGuard>);

enum RefireGrowth {
    Deferred { skipped: bool },
    Eager,
}

/// Tells each told subsumer of a body atom whose occurrences are all told its
/// [`Node::DtFire`] marker, and gives for each subsumer the components it re-evaluates
/// alongside the live scratch reservation covering the returned `refire` map.
fn dt_fires(
    it: &mut Interner,
    run: &DtRun,
    b: &Builder,
    told: &mut Vec<(Ex, Ex)>,
) -> Result<RefireScratch, Halt> {
    let mut growth = RefireGrowth::Deferred { skipped: false };
    match dt_fires_attempt(it, run, b, told, &mut growth) {
        Ok(Some(result)) => return Ok(result),
        Ok(None) => {}
        // Deferral can reorder overlapping allocations across targets.
        Err(Halt::Memory(_)) if matches!(growth, RefireGrowth::Deferred { skipped: true }) => {}
        Err(error) => return Err(error),
    }
    // The first scan dropped its scratch before publishing markers. Replay in the
    // original growth order under the same budget and its already paid peak.
    if let Some(budget) = &it.ranges.budget {
        budget.poll().map_err(dt_fires_halt)?;
    }
    Ok(
        dt_fires_attempt(it, run, b, told, &mut RefireGrowth::Eager)?
            .expect("eager scan completes without replay"),
    )
}

fn dt_fires_halt(error: super::Error) -> Halt {
    match error {
        super::Error::Memory { used, .. } => Halt::Memory(used),
        _ => Halt::Stopped,
    }
}

fn dt_fires_attempt(
    it: &mut Interner,
    run: &DtRun,
    b: &Builder,
    told: &mut Vec<(Ex, Ex)>,
    growth: &mut RefireGrowth,
) -> Result<Option<RefireScratch>, Halt> {
    use super::dtcheck::range::table_growth;
    let n_eligible = b
        .dt_body
        .iter()
        .filter(|&&e| !b.dt_other.contains(&e) && dt_comp(it, run, e).is_some())
        .count();
    if n_eligible == 0 {
        return Ok(Some((RefireMap::default(), None)));
    }
    let mut eligible_guard = it.ranges.budget.as_ref().map(|b| b.scratch_guard());
    if let Some(g) = eligible_guard.as_mut() {
        g.grow(n_eligible.saturating_mul(std::mem::size_of::<(Ex, u32)>()))
            .map_err(dt_fires_halt)?;
    }
    let mut eligible: Vec<(Ex, u32)> = Vec::with_capacity(n_eligible);
    for &e in &b.dt_body {
        if b.dt_other.contains(&e) {
            continue;
        }
        if let Some(comp) = dt_comp(it, run, e) {
            eligible.push((e, comp));
        }
    }
    eligible.sort_unstable_by_key(|&(e, _)| e);
    eligible.dedup();
    let mut refire_guard = it.ranges.budget.as_ref().map(|b| b.scratch_guard());
    let mut map_charged = 0usize;
    let mut vec_charged = 0usize;
    let mut refire = RefireMap::default();
    for &(a, c) in told.iter().chain(&b.told) {
        if c == TOP || !matches!(it.nodes[a as usize], Node::DtAtom(_)) {
            continue;
        }
        let Ok(pos) = eligible.binary_search_by_key(&a, |&(e, _)| e) else {
            continue;
        };
        let comp = eligible[pos].1;
        let hash = RefireMap::hash(c);
        let matches_target = |entry: &RefireEntry| entry.target() == c;
        if refire.table.find(hash, matches_target).is_none() {
            let table_growth =
                table_growth::<RefireEntry>(refire.table.len(), refire.table.capacity());
            if let Some(g) = refire_guard.as_mut() {
                g.grow(table_growth).map_err(dt_fires_halt)?;
            }
            refire.insert(c, Vec::new());
            let new_map_bytes = refire.table_bytes();
            if let Some(g) = refire_guard.as_mut() {
                let target = vec_charged.saturating_add(new_map_bytes);
                if g.bytes() > target {
                    g.shrink(g.bytes() - target);
                } else if target > g.bytes() {
                    g.grow(target - g.bytes()).map_err(dt_fires_halt)?;
                }
            }
            map_charged = new_map_bytes;
        }
        let entry = refire
            .table
            .find_mut(hash, matches_target)
            .expect("inserted above");
        let sorted = entry.sorted();
        let resumed = entry.resumed();
        let cs = &mut entry.components;
        if cs.last() == Some(&comp) {
            continue;
        }
        if sorted {
            if cs.binary_search(&comp).is_ok() {
                continue;
            }
            // The first deferred growth is one the eager scan already took. After
            // resuming, grow only when the new distinct component cannot fit at all.
            if resumed && cs.len() < cs.capacity() {
                return Ok(None);
            }
            dt_fires_grow_vec(cs, &mut refire_guard, map_charged, &mut vec_charged)?;
            cs.push(comp);
            entry.resume();
            continue;
        }
        if cs.len() == cs.capacity() {
            if !cs.is_empty() {
                #[cfg(test)]
                dt_fires_record_compaction(cs.len());
                cs.sort_unstable();
                cs.dedup();
            }
            let dense = cs.len() == cs.capacity()
                || cs.len().saturating_mul(4) > cs.capacity().saturating_mul(3);
            let duplicate = cs.binary_search(&comp).is_ok();
            if dense
                && duplicate
                && let RefireGrowth::Deferred { skipped } = growth
            {
                entry.set_sorted();
                *skipped = true;
                continue;
            }
            if dense {
                // Suppressed duplicates changed the compaction points. A near-full
                // vector could grow here and reach dt_index larger than in eager order.
                if resumed && cs.len() < cs.capacity() {
                    return Ok(None);
                }
                dt_fires_grow_vec(cs, &mut refire_guard, map_charged, &mut vec_charged)?;
            }
            if duplicate {
                continue;
            }
        }
        cs.push(comp);
    }
    drop(eligible);
    drop(eligible_guard);
    for entry in &mut refire.table {
        if !entry.sorted() {
            entry.components.sort_unstable();
            entry.components.dedup();
        }
    }
    let mut ts_guard = it.ranges.budget.as_ref().map(|b| b.scratch_guard());
    if let Some(g) = ts_guard.as_mut() {
        g.grow(refire.table.len().saturating_mul(std::mem::size_of::<Ex>()))
            .map_err(dt_fires_halt)?;
    }
    let mut ts: Vec<Ex> = Vec::with_capacity(refire.table.len());
    ts.extend(refire.table.iter().map(RefireEntry::target));
    ts.sort_unstable();
    for t in ts {
        let f = it.node(Node::DtFire(t));
        told.push((t, f));
    }
    drop(ts_guard);
    #[cfg(debug_assertions)]
    if let Some(g) = refire_guard.as_ref() {
        debug_assert_eq!(
            g.bytes(),
            refire.bytes(),
            "refire_guard bytes must match live refire backing"
        );
    }
    Ok(Some((refire, refire_guard)))
}

#[cfg(test)]
thread_local! {
    static RANGE_LOOKUP_VISITS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
fn reset_range_lookup_visits() {
    RANGE_LOOKUP_VISITS.with(|c| c.set(0));
}

#[cfg(test)]
fn range_lookup_visits() -> usize {
    RANGE_LOOKUP_VISITS.with(Cell::get)
}

#[cfg(test)]
#[inline]
fn record_range_lookup_visit() {
    RANGE_LOOKUP_VISITS.with(|c| c.set(c.get() + 1));
}

/// Tracks temporary scratch allocations in [`Index::build`] through the active
/// [`super::numeric::Budget`] scratch guard (or [`super::horn::PairBudget`] when only a
/// raw byte `limit` was passed).
struct IndexScratch<'a> {
    guard: Option<super::numeric::ScratchGuard>,
    fallback: Option<super::horn::PairBudget<'a>>,
    live: usize,
}

impl<'a> IndexScratch<'a> {
    fn new(ax: &'a Axioms, it: &Interner, limit: Option<usize>) -> Self {
        let guard = it.ranges.budget.as_ref().map(|b| b.scratch_guard());
        let fallback =
            (guard.is_none() && limit.is_some()).then(|| super::horn::PairBudget::new(limit, ax));
        Self {
            guard,
            fallback,
            live: 0,
        }
    }

    fn grow(&mut self, more: usize, it: &Interner) -> Result<(), Halt> {
        if more == 0 {
            return Ok(());
        }
        let target = self
            .live
            .checked_add(more)
            .ok_or(Halt::Memory(usize::MAX))?;
        if let Some(g) = self.guard.as_mut() {
            g.grow(more).map_err(dt_fires_halt)?;
        } else if let Some(fb) = self.fallback.as_mut() {
            fb.check(it, target)?;
        }
        self.live = target;
        Ok(())
    }

    fn sync_to(&mut self, target: usize, it: &Interner) -> Result<(), Halt> {
        if target > self.live {
            self.grow(target - self.live, it)?;
        } else if self.live > target {
            let less = self.live - target;
            if let Some(g) = self.guard.as_mut() {
                g.shrink(less);
            }
            self.live = target;
        }
        Ok(())
    }

    fn release(&mut self, bytes: usize) {
        let drop_bytes = bytes.min(self.live);
        if drop_bytes != 0 {
            if let Some(g) = self.guard.as_mut() {
                g.shrink(drop_bytes);
            }
            self.live -= drop_bytes;
        }
    }

    fn into_guard(self) -> Option<super::numeric::ScratchGuard> {
        self.guard
    }

    fn push_vec<T>(&mut self, v: &mut Vec<T>, val: T, it: &Interner) -> Result<(), Halt> {
        if v.len() == v.capacity() {
            let elem = std::mem::size_of::<T>();
            let old_bytes = v
                .capacity()
                .checked_mul(elem)
                .ok_or(Halt::Memory(usize::MAX))?;
            let next_cap = v
                .capacity()
                .checked_mul(2)
                .ok_or(Halt::Memory(usize::MAX))?
                .max(4);
            let next_bytes = next_cap.checked_mul(elem).ok_or(Halt::Memory(usize::MAX))?;
            self.grow(next_bytes, it)?;
            if v.try_reserve_exact(next_cap - v.len()).is_err() {
                self.release(next_bytes);
                return Err(Halt::Memory(usize::MAX));
            }
            let new_bytes = v
                .capacity()
                .checked_mul(elem)
                .ok_or(Halt::Memory(usize::MAX))?;
            let target = self
                .live
                .saturating_sub(next_bytes)
                .saturating_sub(old_bytes)
                .checked_add(new_bytes)
                .ok_or(Halt::Memory(usize::MAX))?;
            self.sync_to(target, it)?;
        }
        v.push(val);
        Ok(())
    }

    fn insert_map<K: Eq + std::hash::Hash, V>(
        &mut self,
        m: &mut FxHashMap<K, V>,
        k: K,
        v: V,
        it: &Interner,
    ) -> Result<Option<V>, Halt> {
        use super::dtcheck::range::{map_backing_bytes, map_growth};
        if let Some(slot) = m.get_mut(&k) {
            return Ok(Some(std::mem::replace(slot, v)));
        }
        let old_bytes = map_backing_bytes(m);
        let growth = map_growth(m);
        if growth > 0 {
            self.grow(growth, it)?;
        }
        let prev = m.insert(k, v);
        let new_bytes = map_backing_bytes(m);
        let target = self
            .live
            .saturating_sub(growth)
            .saturating_sub(old_bytes)
            .checked_add(new_bytes)
            .ok_or(Halt::Memory(usize::MAX))?;
        self.sync_to(target, it)?;
        Ok(prev)
    }

    fn insert_set<T: Eq + std::hash::Hash>(
        &mut self,
        s: &mut FxHashSet<T>,
        val: T,
        it: &Interner,
    ) -> Result<bool, Halt> {
        use super::dtcheck::range::{table_backing_bytes, table_growth};
        if s.contains(&val) {
            return Ok(false);
        }
        let old_bytes = table_backing_bytes::<T>(s.capacity());
        let growth = table_growth::<T>(s.len(), s.capacity());
        if growth > 0 {
            self.grow(growth, it)?;
        }
        let inserted = s.insert(val);
        let new_bytes = table_backing_bytes::<T>(s.capacity());
        let target = self
            .live
            .saturating_sub(growth)
            .saturating_sub(old_bytes)
            .checked_add(new_bytes)
            .ok_or(Halt::Memory(usize::MAX))?;
        self.sync_to(target, it)?;
        Ok(inserted)
    }
}

/// Cardinality rules can conclude target heads and signed-cube existentials even when
/// no normalized axiom states them. Mark their nested expressions as positive too.
fn mark_cardinality_heads(
    heads: &mut [Head],
    card: &super::dl_card::CardAx,
    scratch: &mut IndexScratch<'_>,
    it: &Interner,
    stop: &dyn Fn() -> bool,
) -> Result<(), Halt> {
    let mut ticks = 0;
    let mut stack = Vec::new();
    let seeds = card.targets.iter().map(|t| t.head.as_slice()).chain(
        card.subset_exists
            .iter()
            .map(|s| std::slice::from_ref(&s.3)),
    );
    for group in seeds {
        if tick_changed(&mut ticks, stop) {
            return Err(Halt::Stopped);
        }
        for &seed in group {
            scratch.push_vec(&mut stack, seed, it)?;
            while let Some(e) = stack.pop() {
                if tick_changed(&mut ticks, stop) {
                    return Err(Halt::Stopped);
                }
                let Some(h) = heads.get_mut(e as usize) else {
                    continue;
                };
                if std::mem::replace(&mut h.pos, true) {
                    continue;
                }
                match h.node {
                    Node::Conj(a, b) => {
                        scratch.push_vec(&mut stack, a, it)?;
                        scratch.push_vec(&mut stack, b, it)?;
                    }
                    Node::Exist(_, f) => {
                        scratch.push_vec(&mut stack, f, it)?;
                        scratch.push_vec(&mut stack, h.succ, it)?;
                    }
                    Node::Forall(_, f) => scratch.push_vec(&mut stack, f, it)?,
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

/// Indexed scratch state for Level 6 range-inverse deduplication (roadmap item 1620).
/// Restricts cover checks to `min(|imply(c)|, |sup(i)|)` candidates, indexes equivalent
/// `Node::Exist(r, TOP)` nodes by canonical equivalence-class representative, polls inside
/// preparation and lookups, and admits simultaneous scratch capacity through [`IndexScratch`].
struct RangeDedup<'a> {
    top_by_role: FxHashMap<Role, Ex>,
    equiv_exist: FxHashMap<Role, (Role, Ex)>,
    top_told: FxHashSet<(Ex, Ex)>,
    top_imply: FxHashMap<Ex, Vec<Role>>,
    rep_cache: FxHashMap<Role, Role>,
    scratch: IndexScratch<'a>,
}

impl<'a> RangeDedup<'a> {
    fn new(
        ax: &'a Axioms,
        roles: &Roles,
        it: &Interner,
        b: &Builder,
        told: &[(Ex, Ex)],
        limit: Option<usize>,
        tick: &mut impl FnMut(usize) -> Result<(), Halt>,
    ) -> Result<Self, Halt> {
        let mut dedup = Self {
            top_by_role: FxHashMap::default(),
            equiv_exist: FxHashMap::default(),
            top_told: FxHashSet::default(),
            top_imply: FxHashMap::default(),
            rep_cache: FxHashMap::default(),
            scratch: IndexScratch::new(ax, it, limit),
        };
        let mut ex_to_role: FxHashMap<Ex, Role> = FxHashMap::default();
        for &(f, (r, e)) in &b.exist {
            tick(1)?;
            if f != TOP || dedup.top_by_role.contains_key(&r) {
                continue;
            }
            dedup.scratch.insert_map(&mut dedup.top_by_role, r, e, it)?;
            dedup.scratch.insert_map(&mut ex_to_role, e, r, it)?;
            if matches!(it.nodes[e as usize], Node::Exist(r2, TOP) if r2 == r) {
                let rep = dedup.equiv_rep(roles, r, it, tick)?;
                if !dedup.equiv_exist.contains_key(&rep) {
                    dedup
                        .scratch
                        .insert_map(&mut dedup.equiv_exist, rep, (r, e), it)?;
                }
            }
            dedup.add_imply(e, r, it)?;
        }
        if !ex_to_role.is_empty() {
            for &(a, c) in told.iter().chain(&b.told) {
                tick(1)?;
                if let Some(&r) = ex_to_role.get(&a)
                    && dedup.scratch.insert_set(&mut dedup.top_told, (a, c), it)?
                    && c != a
                {
                    dedup.add_imply(c, r, it)?;
                }
            }
        }
        let ex_bytes = super::dtcheck::range::map_backing_bytes(&ex_to_role);
        drop(ex_to_role);
        dedup.scratch.release(ex_bytes);
        #[cfg(debug_assertions)]
        debug_assert_eq!(dedup.scratch.live, dedup.live_bytes());
        Ok(dedup)
    }

    #[cfg(debug_assertions)]
    fn live_bytes(&self) -> usize {
        use super::dtcheck::range::{map_backing_bytes, table_backing_bytes};
        let imply_vecs: usize = self
            .top_imply
            .values()
            .map(|v| v.capacity().saturating_mul(std::mem::size_of::<Role>()))
            .sum();
        map_backing_bytes(&self.top_by_role)
            .saturating_add(map_backing_bytes(&self.equiv_exist))
            .saturating_add(table_backing_bytes::<(Ex, Ex)>(self.top_told.capacity()))
            .saturating_add(map_backing_bytes(&self.top_imply))
            .saturating_add(imply_vecs)
            .saturating_add(map_backing_bytes(&self.rep_cache))
    }

    fn add_imply(&mut self, target: Ex, role: Role, it: &Interner) -> Result<(), Halt> {
        if !self.top_imply.contains_key(&target) {
            self.scratch
                .insert_map(&mut self.top_imply, target, Vec::new(), it)?;
        }
        let rs = self.top_imply.get_mut(&target).expect("inserted above");
        self.scratch.push_vec(rs, role, it)
    }

    /// Smallest role in `r`'s equivalence class under `roles.sub`.
    fn equiv_rep(
        &mut self,
        roles: &Roles,
        r: Role,
        it: &Interner,
        tick: &mut impl FnMut(usize) -> Result<(), Halt>,
    ) -> Result<Role, Halt> {
        let sup = roles.sup.get(r as usize).map_or(&[][..], Vec::as_slice);
        if sup.is_empty() || (sup.len() == 1 && sup[0] == r) {
            return Ok(r);
        }
        if let Some(&rep) = self.rep_cache.get(&r) {
            return Ok(rep);
        }
        let mut rep = r;
        for &s in sup {
            if s >= r {
                break;
            }
            tick(1)?;
            #[cfg(test)]
            record_range_lookup_visit();
            if roles.sub(s, r) {
                rep = s;
                break;
            }
        }
        self.scratch.insert_map(&mut self.rep_cache, r, rep, it)?;
        Ok(rep)
    }

    fn is_covered(
        &self,
        roles: &Roles,
        i: Role,
        c: Ex,
        tick: &mut impl FnMut(usize) -> Result<(), Halt>,
    ) -> Result<bool, Halt> {
        let Some(imply_roles) = self.top_imply.get(&c) else {
            return Ok(false);
        };
        let sup = roles.sup.get(i as usize).map_or(&[][..], Vec::as_slice);
        let sup_count = sup.len().max(1);
        if imply_roles.len() <= sup_count {
            for &r in imply_roles {
                tick(1)?;
                #[cfg(test)]
                record_range_lookup_visit();
                if roles.sub(i, r) {
                    return Ok(true);
                }
            }
        } else {
            let mut check_role = |r: Role| -> Result<bool, Halt> {
                tick(1)?;
                #[cfg(test)]
                record_range_lookup_visit();
                Ok(self
                    .top_by_role
                    .get(&r)
                    .is_some_and(|&e_r| e_r == c || self.top_told.contains(&(e_r, c))))
            };
            if sup.is_empty() {
                if check_role(i)? {
                    return Ok(true);
                }
            } else {
                let mut saw_i = false;
                for &r in sup {
                    if r == i {
                        saw_i = true;
                    }
                    if check_role(r)? {
                        return Ok(true);
                    }
                }
                if !saw_i && check_role(i)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    #[allow(clippy::too_many_arguments)]
    fn add_range(
        &mut self,
        range: (Role, Ex),
        roles: &Roles,
        it: &mut Interner,
        b: &mut Builder,
        told: &mut Vec<(Ex, Ex)>,
        exist_scratch: &mut IndexScratch<'_>,
        tick: &mut impl FnMut(usize) -> Result<(), Halt>,
    ) -> Result<(), Halt> {
        let (i, c) = range;
        // If an existing negative `∃r.⊤` already covers `i` (`i ⊑ r`) and already implies
        // `c`, every link under `i` already derives `c` through it.
        if self.is_covered(roles, i, c, tick)? {
            return Ok(());
        }
        // If an existing negative `∃r.⊤` has an equivalent role (`i ≡ r`), reuse `e_r`
        // instead of creating a duplicate `Node::Exist(i, TOP)` and duplicate backward
        // links into `TOP` (roadmap item 1620, level 6).
        let rep = self.equiv_rep(roles, i, it, tick)?;
        if let Some(&(r_eq, e_r)) = self.equiv_exist.get(&rep) {
            told.push((e_r, c));
            if self.scratch.insert_set(&mut self.top_told, (e_r, c), it)? && c != e_r {
                self.add_imply(c, r_eq, it)?;
            }
            return Ok(());
        }
        let e = it.node(Node::Exist(i, TOP));
        b.negative_admit(e, it, exist_scratch)?;
        told.push((e, c));
        if !self.top_by_role.contains_key(&i) {
            self.scratch.insert_map(&mut self.top_by_role, i, e, it)?;
            self.add_imply(e, i, it)?;
        }
        if !self.equiv_exist.contains_key(&rep)
            && matches!(it.nodes[e as usize], Node::Exist(r2, TOP) if r2 == i)
        {
            self.scratch
                .insert_map(&mut self.equiv_exist, rep, (i, e), it)?;
        }
        if self.scratch.insert_set(&mut self.top_told, (e, c), it)? && c != e {
            self.add_imply(c, i, it)?;
        }
        Ok(())
    }
}

/// The index of the Horn rules, built after the occurrences of the normalized axioms:
/// the universals that the negative existential restrictions stand for where links run
/// against them, the negative existentials that the ranges stand for, the automata of the
/// universals on roles that chains reach, and the fillers of the at-most restrictions.
#[allow(clippy::too_many_arguments)]
fn horn_index(
    ax: &Axioms,
    h: &super::horn::HornAx,
    it: &mut Interner,
    ix: &mut Index,
    b: &mut Builder,
    told: &mut Vec<(Ex, Ex)>,
    reserve: &mut impl FnMut(&mut Vec<(Ex, Ex)>, usize) -> Result<(), Halt>,
    mut body_exist: Vec<(Ex, (Role, Ex, Ex))>,
    exist_scratch: &mut IndexScratch<'_>,
    limit: Option<usize>,
    stop: &dyn Fn() -> bool,
    assembly: Assembly<'_>,
    frozen: Option<&super::Limits>,
) -> Result<super::horn::HornIx, Halt> {
    let roles = &ix.roles;
    // the roles of the links the saturation creates: those of the positive existential
    // restrictions, and the inverses of those that an at-most restriction on an inverse
    // role can identify a predecessor through
    let initial_successors = b.succ.len();
    let mut links: Vec<Role> = b
        .succ
        .iter()
        .filter_map(|&(e, _)| match it.nodes[e as usize] {
            Node::Exist(r, _) => Some(r),
            _ => None,
        })
        .collect();
    links.sort_unstable();
    links.dedup();
    // Record counted roles directly. No list of repeated restrictions is needed.
    let mut counted: Vec<bool> = Vec::new();
    for &node in &it.nodes {
        if let Node::AtMost1(s, _) = node {
            if counted.len() <= s as usize {
                counted.resize(s as usize + 1, false);
            }
            counted[s as usize] = true;
        }
    }
    let counts = |s: Role| counted.get(s as usize).copied().unwrap_or(false);
    let back: Vec<Role> = links
        .iter()
        .filter(|&&l| {
            counts(l)
                || roles
                    .sup
                    .get(l as usize)
                    .is_some_and(|v| v.iter().any(|&s| counts(s)))
        })
        .filter_map(|&l| roles.inv(l))
        .collect();
    links.extend(back);
    links.sort_unstable();
    links.dedup();
    // tested for each transition of each automaton below, so by a table: a scan of the
    // links for each transition of a long chain's automaton is their product
    let over_links = roles_over(roles, &links);
    let linked = |s: Role| over_links.get(s as usize).copied().unwrap_or(false);
    // for each automaton, whether a link runs along one of its transitions, found once:
    // the negative existentials below ask it of the same automaton again and again
    let runs: FxHashMap<Role, bool> = h
        .autos
        .iter()
        .map(|(&r, a)| (r, a.trans.iter().any(|t| t.1.is_some_and(linked))))
        .collect();
    // a range of s holds of the predecessors of the links that run against s
    let mut range_work = 0usize;
    let mut range_tick = |w: usize| -> Result<(), Halt> {
        let before = range_work;
        range_work += w;
        if before / POLL_WORK != range_work / POLL_WORK && stop() {
            return Err(Halt::Stopped);
        }
        Ok(())
    };
    let mut range_dedup = if !ax.ranges.is_empty() {
        Some(RangeDedup::new(
            ax,
            roles,
            it,
            b,
            told,
            limit,
            &mut range_tick,
        )?)
    } else {
        None
    };
    for &(s, c) in &ax.ranges {
        range_tick(1)?;
        if let Some(i) = roles.inv(s)
            && linked(i)
        {
            if let Some(dedup) = range_dedup.as_mut() {
                dedup.add_range((i, c), roles, it, b, told, exist_scratch, &mut range_tick)?;
            } else {
                let e = it.node(Node::Exist(i, TOP));
                b.negative_admit(e, it, exist_scratch)?;
                told.push((e, c));
            }
        }
    }
    // ∃r.F ⊑ G is F ⊑ ∀r⁻.G, which the backward links propagate as for EL, and which the
    // successors of F's contexts by roles under r⁻ need too. A filler ⊤ is a domain, which
    // the role's inverse takes as a range.
    // a universal on a role with an automaton is unfolded on its holder: on F itself for
    // those of the negative existentials, and on the universal for the others
    // A run whose Horn rules fire and that has no empty role composes only the chains
    // that [`select_chains`] keeps (roadmap item 693): a negative existential whose
    // role's inverse automaton no link runs against stays on composed links when its
    // chains are left-linear, and every other one over a role that chains reach becomes
    // a universal on the inverse, unfolded by the automaton.
    let fires = !roles.clash.is_empty()
        || !roles.reflexive.is_empty()
        || it
            .nodes
            .iter()
            .any(|n| matches!(n, Node::Forall(..) | Node::AtMost1(..) | Node::SelfLoop(_)))
        || b.exist.iter().any(|&(f, (r, _))| {
            f != TOP
                && roles.inv(r).is_some_and(|i| match runs.get(&i) {
                    Some(&run) => run,
                    None => linked(i),
                })
        });
    let unlinked = |i: Role| runs.get(&i).is_some_and(|&run| !run);
    // a negative existential over a role that chains reach and whose inverse the run
    // does not have cannot be unfolded, and keeps every chain composed
    let results: Vec<Role> = ax.chains.iter().map(|(_, v)| *v).collect();
    let over_results = roles_over(roles, &results);
    let reached = |r: Role| over_results.get(r as usize).copied().unwrap_or(false);
    let invertible = b
        .exist
        .iter()
        .all(|&(_, (r, _))| roles.inv(r).is_some() || !reached(r));
    let selection = if fires && !roles.any_empty && invertible {
        let mut seeds: Vec<Role> = b
            .exist
            .iter()
            .filter(|&&(f, (r, _))| f != TOP && roles.inv(r).is_some_and(unlinked))
            .map(|&(_, (r, _))| r)
            .collect();
        seeds.sort_unstable();
        seeds.dedup();
        let mut sel_guard = it.ranges.budget.as_ref().map(|bg| bg.scratch_guard());
        let mut sel_live = 0usize;
        let mut sel_retained = 0usize;
        let mut sel_admit = |bytes: usize, grow: bool| -> Result<(), Halt> {
            if bytes == 0 {
                return Ok(());
            }
            if grow {
                let next = sel_live
                    .checked_add(bytes)
                    .ok_or(Halt::Memory(usize::MAX))?;
                if let Some(g) = sel_guard.as_mut() {
                    g.grow(bytes).map_err(dt_fires_halt)?;
                }
                if limit.is_some_and(|l| next > l) {
                    return Err(Halt::Memory(next));
                }
                sel_live = next;
            } else {
                let drop_bytes = bytes.min(sel_live);
                sel_live -= drop_bytes;
                if let Some(g) = sel_guard.as_mut() {
                    g.release(drop_bytes);
                }
            }
            Ok(())
        };
        let mut sel_grow = |bytes: usize| -> Result<(), Halt> {
            let next = sel_retained
                .checked_add(bytes)
                .ok_or(Halt::Memory(usize::MAX))?;
            if limit.is_some_and(|l| next > l) {
                return Err(Halt::Memory(next));
            }
            sel_retained = next;
            Ok(())
        };
        let tick = index_tick(assembly, stop);
        let mut sel_tick = |w: usize| tick(w);
        let mut sel_overflow = || Halt::Memory(usize::MAX);
        let sel = select_chains(
            roles,
            &ax.chains,
            &seeds,
            &mut sel_admit,
            &mut sel_grow,
            &mut sel_overflow,
            &mut sel_tick,
            assembly.is_some(),
        )?;
        Some((sel, sel_guard))
    } else {
        None
    };
    let mut unfold: Vec<(Ex, Role, Ex)> = Vec::new();
    let mut alls: Vec<(Ex, Ex)> = Vec::new();
    // These extra implications are optional. Discard the entire scratch
    // graph on a refusal, before publishing any edge into the index.
    let mut scratch = IndexScratch::new(ax, it, limit);
    let mut entries = Vec::new();
    let mut collect = !h.defer_requested && assembly.is_none() && ax.dl.is_none();
    let work = Cell::new(0usize);
    let poll_edges = || {
        work.set(work.get().wrapping_add(1));
        if work.get().is_multiple_of(32) && stop() {
            Err(Halt::Stopped)
        } else {
            Ok(())
        }
    };
    let mut direct_gone: Vec<Ex> = Vec::new();
    let drop_direct = ax.dl.is_none();
    for &(f, (r, e)) in &b.exist {
        if f == TOP {
            continue;
        }
        let Some(i) = roles.inv(r) else { continue };
        match runs.get(&i) {
            Some(&run)
                if run
                    || selection
                        .as_ref()
                        .is_some_and(|(s, _)| s.composed.binary_search(&r).is_err()) =>
            {
                unfold.push((f, i, e))
            }
            Some(_) => {}
            None if linked(i) => {
                let fa = it.node(Node::Forall(i, e));
                alls.push((f, fa));
                if collect && matches!(it.nodes[e as usize], Node::Fresh(_)) {
                    poll_edges()?;
                    match scratch.push_vec(&mut entries, (false, i, f, e as usize), it) {
                        Err(Halt::Memory(_)) => collect = false,
                        result => result?,
                    }
                }
                // `fa = ∀i.e` is neither unfolded nor global and `inv(i) == r`, so R4
                // on `fa` pushes the same `(r, e)` propagation that `b.exist` did
                // (roadmap item 1620, level 7).
                if drop_direct && !ix.is_universal(i) && roles.inv(i) == Some(r) {
                    direct_gone.push(e);
                }
            }
            None => {}
        }
    }
    // the negative existentials that the automata unfold, which leave the table of
    // existentials below when their automaton keeps the word of one letter
    let unfolded = unfold.len();
    for (f, fa) in alls {
        told.push((f, fa));
        b.positive(fa, it, ix);
    }
    for &(_, _, e) in &unfold {
        b.positive(e, it, ix);
    }
    // The negative existentials that the universals above give a context are positive now,
    // so their roles have links too, and a range of s holds of the sources of those that
    // run against s as of the others. The range universals that the Horn normalization
    // leaves out rely on it (roadmap item 693).
    let later: Vec<Role> = {
        let roles = &ix.roles;
        let mut v: Vec<Role> = b.succ[initial_successors..]
            .iter()
            .filter_map(|&(e, _)| match it.nodes[e as usize] {
                Node::Exist(r, _) => Some(r),
                _ => None,
            })
            .filter(|r| links.binary_search(r).is_err())
            .collect();
        v.sort_unstable();
        v.dedup();
        let back: Vec<Role> = v
            .iter()
            .filter(|&&l| {
                counts(l)
                    || roles
                        .sup
                        .get(l as usize)
                        .is_some_and(|s| s.iter().any(|&s| counts(s)))
            })
            .filter_map(|&l| roles.inv(l))
            .collect();
        v.extend(back);
        v.sort_unstable();
        v.dedup();
        v
    };
    if !later.is_empty() && !ax.ranges.is_empty() {
        let over_later = roles_over(&ix.roles, &later);
        for &(s, c) in &ax.ranges {
            range_tick(1)?;
            if let Some(i) = ix.roles.inv(s)
                && !linked(i)
                && over_later.get(i as usize).copied().unwrap_or(false)
            {
                if let Some(dedup) = range_dedup.as_mut() {
                    dedup.add_range(
                        (i, c),
                        &ix.roles,
                        it,
                        b,
                        told,
                        exist_scratch,
                        &mut range_tick,
                    )?;
                } else {
                    let e = it.node(Node::Exist(i, TOP));
                    b.negative_admit(e, it, exist_scratch)?;
                    told.push((e, c));
                }
            }
        }
    }
    #[cfg(debug_assertions)]
    if let Some(dedup) = range_dedup.as_ref() {
        debug_assert_eq!(dedup.scratch.live, dedup.live_bytes());
    }
    drop(range_dedup);
    // the universals on roles that chains reach, unfolded by the automata, each state a
    // fresh class; the universals the automata make are not unfolded again, in this
    // run or in a later one over the same interner
    let mut flags = vec![0u8; it.nodes.len()];
    for (e, n) in it.nodes.iter().enumerate() {
        // Unfolding below only appends fresh classes and universals.
        if let Node::AtMost1(_, f) = *n {
            flags[f as usize] |= super::horn::HornIx::FILLER;
        }
        if let Node::Forall(r, f) = *n {
            if ix.is_universal(r) {
                // a fact of a universal role, which `Index::build` lists
                flags[e] |= super::horn::HornIx::GLOBAL;
            } else if h.autos.contains_key(&r) && !it.made_by_automaton(e as Ex) {
                flags[e] |= super::horn::HornIx::UNFOLDED;
                unfold.push((e as Ex, r, f));
            }
        }
    }
    // each state of an automaton without ε-transitions is a class: the holder for the
    // start when no transition enters it, the filler for a final state that none leaves,
    // and a fresh class otherwise. Beside each reduced automaton, once a negative
    // existential over its role can leave the table below, whether it keeps a transition
    // from its start into a final state by a role above its own that is not universal.
    let mut autos: FxHashMap<Role, (super::horn::EpsFree, Option<bool>)> = FxHashMap::default();
    // the universals the transitions make, which the rules apply even when one is a
    // universal that is unfolded too
    let mut made: Vec<Ex> = Vec::new();
    // The roles that a link or a loop of the run can have, with their inverses. The links
    // are those of the existential restrictions with a successor, among them the negative
    // ones that became fillers of universals above, and the results of the chains the run
    // composes. A loop has a reflexive role, the role of a self-restriction, a link's role
    // when an at-most restriction identifies a predecessor with a successor, or a chain's
    // result. Without a selection the run composes every chain and prunes nothing.
    let mut live_scratch = IndexScratch::new(ax, it, limit);
    let over_live = if let Some((sel, _)) = selection.as_ref() {
        Some(live_roles_over(
            &ix.roles,
            it,
            links.into_iter().chain(later),
            &sel.comp,
            &mut live_scratch,
            &mut index_tick(assembly, stop),
        )?)
    } else {
        None
    };
    // the steps of one lookup in the role hierarchy, for the bound of a reduction
    let longest = ix.roles.sup.iter().map(Vec::len).max().unwrap_or(0);
    let sub_cost = super::horn::log_steps(longest);
    let mut dead: Vec<Role> = Vec::new();
    // The unfolded negative existentials `∃t.F ⊑ G` whose entry leaves the table of
    // existentials, by the existential node that is their conclusion (roadmap item 693).
    // The entry's EL rule gives a link's source the node when the link's role is under
    // `t` and its target holds F. The unfolding gives F the universal `∀l.q` of each
    // transition from the start, and the rule for a universal on an inverse gives the
    // source of every link under `l⁻` the state q. When the reduced automaton keeps a
    // transition from its start by a role `l` above `t⁻` into a final state, every link
    // that the entry reads is under `l⁻` and q's told subsumers give the node, so the
    // entry repeats what the universal sends, at the first holder and at each later link.
    let drop_exist = super::horn::unfolded_exist() == super::horn::UnfoldedExist::Dropped;
    let mut gone: Vec<Ex> = Vec::new();
    let pre_unfold_nodes = it.nodes.len();
    let mut unfold_states = Vec::new();
    for (k, (holder, r, f)) in unfold.into_iter().enumerate() {
        let a = autos.entry(r).or_insert_with(|| {
            // R3 reads a universal on `l` at the links under `l`, and R4 at the links
            // and loops under its inverse. A universal role relates every pair.
            let live = over_live.as_ref().map(|over| {
                let ix = &*ix;
                move |l: Role| {
                    let under = |s: Role| over.get(s as usize).copied().unwrap_or(false);
                    ix.is_universal(l) || under(l) || ix.roles.inv(l).is_some_and(under)
                }
            });
            let a = reduced(
                &h.autos[&r],
                &ix.roles,
                sub_cost,
                live.as_ref().map(|f| f as &dyn Fn(Role) -> bool),
                &mut dead,
            );
            (a, None)
        });
        // the role's first negative existential that can leave the table scans the
        // automaton, and the role's later ones read the result
        if drop_exist && k < unfolded {
            let (a, one_letter) = &mut *a;
            // a universal on a universal role is a fact that R4 passes over, which a
            // later build over the same interner marks on a universal that an automaton
            // made, so such a transition keeps the entry
            let one_letter = *one_letter.get_or_insert_with(|| {
                a.trans.iter().any(|&(p, l, q)| {
                    p == a.start
                        && a.finals[q as usize]
                        && ix.roles.sub(r, l)
                        && !ix.is_universal(l)
                })
            });
            if one_letter {
                gone.push(f);
            }
        }
        let a = &a.0;
        // a universal's holder is the universal, and a negative existential
        // restriction's is its filler, which restrictions over other roles share, so
        // the restriction names the scope
        let key = match it.nodes[holder as usize] {
            Node::Forall(t, c) if t == r && c == f => holder,
            _ => f,
        };
        // Small automata need no allocation unless the optional graph
        // keeps their states. Larger temporary rows die with this scope.
        let mut inline = [TOP; 16];
        let mut owned = Vec::new();
        let n = a.states as usize;
        let states = if n <= inline.len() && !(collect && k < unfolded) {
            &mut inline[..n]
        } else {
            owned = exact_vec(n)?;
            owned.resize(n, TOP);
            owned.as_mut_slice()
        };
        it.begin_scope(Scope::Unfold(key));
        for (s, state) in states.iter_mut().enumerate() {
            *state = if s == a.start as usize && !a.entered[s] {
                holder
            } else if a.finals[s] && !a.left[s] {
                f
            } else {
                it.fresh_class()
            };
        }
        it.end_scope();
        let start = states[a.start as usize];
        if start != holder {
            told.push((holder, start));
        }
        for (s, &x) in states.iter().enumerate() {
            if a.finals[s] && x != f {
                told.push((x, f));
            }
        }
        for &(p, l, q) in &a.trans {
            let x = it.made_universal(l, states[q as usize]);
            made.push(x);
            if states[p as usize] != x {
                told.push((states[p as usize], x));
            }
        }
        if collect && k < unfolded {
            poll_edges()?;
            let idx = unfold_states.len();
            // The state vector would normally die here. Hold its storage
            // against the same budget as the lookup tables until emission.
            let keep = scratch
                .grow(owned.capacity() * size_of::<Ex>(), it)
                .and_then(|()| scratch.push_vec(&mut unfold_states, owned, it))
                .and_then(|()| scratch.push_vec(&mut entries, (true, r, holder, idx), it));
            match keep {
                Err(Halt::Memory(_)) => collect = false,
                result => result?,
            }
        }
    }
    drop((over_live, live_scratch));
    let emitted_fresh_subs = if collect && !entries.is_empty() {
        match emit_automaton_subsumptions(
            it,
            &ix.roles,
            &autos,
            told,
            pre_unfold_nodes,
            &unfold_states,
            &mut entries,
            &mut scratch,
            reserve,
            &poll_edges,
            limit.map_or(4_000_000, |l| l / 16 / size_of::<(Ex, Ex)>()),
            frozen,
        ) {
            Err(Halt::Memory(_)) => false,
            result => result?,
        }
    } else {
        false
    };
    drop((entries, unfold_states, scratch));
    flags.resize(it.nodes.len(), 0);
    // The final consumer flags have not been installed yet. Borrow one bit
    // to filter every occurrence, including duplicate conclusions, in O(n).
    if !gone.is_empty() || !direct_gone.is_empty() {
        const REMOVE: u8 = 1 << 7;
        for &e in gone.iter().chain(&direct_gone) {
            flags[e as usize] |= REMOVE;
        }
        b.exist
            .retain(|&(_, (_, e))| flags[e as usize] & REMOVE == 0);
        for e in gone.into_iter().chain(direct_gone) {
            flags[e as usize] &= !REMOVE;
        }
    }
    if emitted_fresh_subs && !flags.is_empty() {
        flags[TOP as usize] |= super::horn::HornIx::FRESH_SUB;
    }
    let mut added_global_univ = false;
    for x in made {
        flags[x as usize] &= !super::horn::HornIx::UNFOLDED;
        if let Node::Forall(r, a) = it.nodes[x as usize]
            && ix.is_universal(r)
        {
            flags[x as usize] |= super::horn::HornIx::GLOBAL;
            ix.universal.push((x, a));
            added_global_univ = true;
        }
    }
    if added_global_univ {
        let tick = index_tick(assembly, stop);
        if assembly.is_some() {
            super::dl_rules::sort_polled(&mut ix.universal, &mut |w| tick(w))?;
            tick(ix.universal.len())?;
        } else {
            ix.universal.sort_unstable();
        }
        ix.universal.dedup();
    }
    if let Some((sel, sel_guard)) = selection {
        ix.roles.comp = sel.comp;
        ix.roles.left = sel.left;
        ix.roles.right = sel.right;
        drop(sel_guard);
        // The selection keeps a subset of the chains; admit any scratch and poll stop while
        // recomputing left-linear flags over the selected composition table.
        let mut fin_guard = it.ranges.budget.as_ref().map(|bg| bg.scratch_guard());
        let mut fin_live = 0usize;
        let mut fin_admit = |bytes: usize, grow: bool| -> Result<(), Halt> {
            if bytes == 0 {
                return Ok(());
            }
            if grow {
                let next = fin_live
                    .checked_add(bytes)
                    .ok_or(Halt::Memory(usize::MAX))?;
                if let Some(g) = fin_guard.as_mut() {
                    g.grow(bytes).map_err(dt_fires_halt)?;
                }
                if limit.is_some_and(|l| next > l) {
                    return Err(Halt::Memory(next));
                }
                fin_live = next;
            } else {
                let drop_bytes = bytes.min(fin_live);
                fin_live -= drop_bytes;
                if let Some(g) = fin_guard.as_mut() {
                    g.release(drop_bytes);
                }
            }
            Ok(())
        };
        let mut fin_grow = |bytes: usize| -> Result<(), Halt> {
            if limit.is_some_and(|l| bytes > l) {
                return Err(Halt::Memory(bytes));
            }
            Ok(())
        };
        let tick = index_tick(assembly, stop);
        let mut fin_tick = |w: usize| tick(w);
        let mut fin_overflow = || Halt::Memory(usize::MAX);
        ix.roles.finish_chains(
            &mut fin_admit,
            &mut fin_grow,
            &mut fin_overflow,
            &mut fin_tick,
        )?;
        drop(fin_guard);
    }
    dead.sort_unstable();
    dead.dedup();
    dead.shrink_to_fit();
    let uncounted = {
        let mut unc_guard = it.ranges.budget.as_ref().map(|bg| bg.scratch_guard());
        let mut unc_live = 0usize;
        let mut unc_admit = |bytes: usize, grow: bool| -> Result<(), Halt> {
            if bytes == 0 {
                return Ok(());
            }
            if grow {
                let next = unc_live
                    .checked_add(bytes)
                    .ok_or(Halt::Memory(usize::MAX))?;
                if limit.is_some_and(|l| next > l) {
                    return Err(Halt::Memory(next));
                }
                if let Some(g) = unc_guard.as_mut() {
                    g.grow(bytes).map_err(dt_fires_halt)?;
                }
                unc_live = next;
            } else {
                let drop_bytes = bytes.min(unc_live);
                unc_live -= drop_bytes;
                if let Some(g) = unc_guard.as_mut() {
                    g.release(drop_bytes);
                }
            }
            Ok(())
        };
        let tick = index_tick(assembly, stop);
        let mut unc_tick = |w: usize| tick(w);
        let res = uncounted_roles_with(
            &ix.roles,
            counts,
            !counted.is_empty(),
            &mut unc_admit,
            &mut unc_tick,
        );
        drop(unc_guard);
        res?
    };
    let marker_tick = index_tick(assembly, stop);
    let workers = table_workers(frozen, body_exist.len());
    if workers > 1 {
        sort_frozen(&mut body_exist, workers);
    } else {
        super::dl_rules::sort_polled(&mut body_exist, &mut |w| marker_tick(w))?;
    }
    marker_tick(body_exist.len())?;
    if body_exist.capacity() > body_exist.len() {
        let shrink_bytes = body_exist
            .len()
            .saturating_mul(size_of::<(Ex, (Role, Ex, Ex))>());
        let mut shrink_guard = it.ranges.budget.as_ref().map(|bg| bg.scratch_guard());
        let admitted = shrink_guard
            .as_mut()
            .is_none_or(|g| g.grow(shrink_bytes).is_ok());
        if admitted {
            body_exist.shrink_to_fit();
        }
        drop(shrink_guard);
    }
    Ok(super::horn::HornIx {
        flags,
        base: it.nodes.len() as Ex,
        dominate: false,
        recursive_existentials: false,
        share_successors: false,
        dead,
        uncounted,
        top_atmost: Vec::new(),
        body_exist,
        blocks: super::horn::HolderBlocks::default(),
        defer: None,
    })
}

/// A negative existential on r gives its filler the initial state of the
/// inverse automaton. A subclass therefore implies the corresponding states
/// along every nonempty path. The same argument applies after an existential
/// step whose destination simulates all transitions out of the start.
/// Stop at the first matching ancestor on each branch to keep the graph sparse.
#[allow(clippy::too_many_arguments)]
fn emit_automaton_subsumptions(
    it: &Interner,
    roles: &Roles,
    autos: &FxHashMap<Role, (super::horn::EpsFree, Option<bool>)>,
    told: &mut Vec<(Ex, Ex)>,
    base_n: usize,
    states: &[Vec<Ex>],
    entries: &mut [(bool, Role, Ex, usize)],
    scratch: &mut IndexScratch<'_>,
    reserve: &mut impl FnMut(&mut Vec<(Ex, Ex)>, usize) -> Result<(), Halt>,
    tick: &impl Fn() -> Result<(), Halt>,
    max_edges: usize,
    frozen: Option<&super::Limits>,
) -> Result<bool, Halt> {
    let workers = table_workers(frozen, entries.len());
    if workers > 1 {
        sort_frozen(entries, workers);
    } else {
        super::dl_rules::sort_polled_keys(entries, &mut |_| tick())?;
    }
    let named = |x: Ex| {
        (x as usize) < base_n && matches!(it.nodes[x as usize], Node::Class(_) | Node::Fresh(_))
    };
    // Keep the two kinds of edge together. A walk from a positive
    // existential's filler follows only ordinary subclass edges.
    let mut edges = Vec::new();
    for &(u, v) in told.iter() {
        tick()?;
        if u == v || !named(u) {
            continue;
        }
        if named(v) {
            scratch.push_vec(&mut edges, (u, None, v), it)?;
        } else if let Node::Exist(r, f) = it.nodes[v as usize]
            && named(f)
        {
            scratch.push_vec(&mut edges, (u, Some(r), f), it)?;
        }
    }
    if edges.is_empty() {
        return Ok(false);
    }
    let workers = table_workers(frozen, edges.len());
    if workers > 1 {
        sort_frozen(&mut edges, workers);
    } else {
        super::dl_rules::sort_polled_keys(&mut edges, &mut |_| tick())?;
    }
    // Each walk repeatedly visits the same ancestor rows. Keep their
    // offsets beside the visit stamps. The edge rows are fixed, while
    // the holder offsets refer to the current group only.
    struct Visit {
        generation: usize,
        edge: usize,
        holder: usize,
    }
    scratch.grow(base_n.saturating_mul(size_of::<Visit>()), it)?;
    let mut visits = exact_vec(base_n)?;
    for _ in 0..base_n {
        tick()?;
        visits.push(Visit {
            generation: 0,
            edge: edges.len(),
            holder: usize::MAX,
        });
    }
    for (at, &(u, _, _)) in edges.iter().enumerate().rev() {
        tick()?;
        visits[u as usize].edge = at;
    }
    let mut stack = Vec::new();
    let mut generation = 0usize;
    let mut added = Vec::new();
    let mut transitions = Vec::new();
    let mut first = 0;
    while first < entries.len() {
        tick()?;
        let (unfolded, role, _, _) = entries[first];
        let mut end = first + 1;
        while end < entries.len() && (entries[end].0, entries[end].1) == (unfolded, role) {
            tick()?;
            end += 1;
        }
        let group = &entries[first..end];
        first = end;
        // Reverse order leaves the first matching entry for duplicates.
        // An untouched offset from a previous group cannot match: every
        // holder present in this group gets a fresh offset.
        for (at, &(_, _, holder, _)) in group.iter().enumerate().rev() {
            tick()?;
            visits[holder as usize].holder = at;
        }
        transitions.clear();
        let start = if unfolded {
            let a = &autos[&role].0;
            let count = roles.inv.len().max(roles.sup.len());
            let workers = table_workers(frozen, count);
            let destination = |s: Role, tick: &dyn Fn() -> Result<(), Halt>| -> Result<_, Halt> {
                let mut dest = None;
                if let Some(inv) = roles.inv(s) {
                    for &(p, l, q) in &a.trans {
                        tick()?;
                        if p != a.start || !roles.sub(inv, l) {
                            continue;
                        }
                        let mut covers = true;
                        for &(x, via, y) in &a.trans {
                            tick()?;
                            if x != a.start {
                                continue;
                            }
                            let mut matched = false;
                            for &(u, r, v) in &a.trans {
                                tick()?;
                                if u == q && v == y && roles.sub(via, r) {
                                    matched = true;
                                    break;
                                }
                            }
                            if !matched {
                                covers = false;
                                break;
                            }
                        }
                        dest = Some((q as usize, covers));
                        if covers {
                            break;
                        }
                    }
                }
                Ok(dest)
            };
            // Preserve the same serial scratch growth and optional refusal
            // point. Each completed role row is independent of the others.
            for s in 0..count {
                tick()?;
                let value = if workers == 1 {
                    destination(s as Role, tick)?
                } else {
                    None
                };
                scratch.push_vec(&mut transitions, value, it)?;
            }
            if workers > 1 {
                frozen_chunks(&mut transitions, workers, |at, rows| {
                    for (i, row) in rows.iter_mut().enumerate() {
                        *row = destination((at + i) as Role, &|| Ok(()))
                            .expect("infallible worker poll");
                    }
                });
            }
            a.start as usize
        } else {
            usize::MAX
        };
        // For a source marker, link its corresponding states. For a
        // positive existential u ⊑ ∃s.F the inverse transition proves
        // u ⊑ Q(F,q) directly, also for told ancestors of F.
        let mut walk =
            |root: Ex, source: Option<usize>, direct: Option<(Ex, usize)>| -> Result<(), Halt> {
                generation += 1;
                visits[root as usize].generation = generation;
                stack.clear();
                scratch.push_vec(&mut stack, root, it)?;
                while let Some(u) = stack.pop() {
                    tick()?;
                    if u != root || direct.is_some() {
                        let at = visits[u as usize].holder;
                        if group.get(at).is_some_and(|e| e.2 == u) {
                            for &(_, _, z, j) in &group[at..] {
                                tick()?;
                                if z != u {
                                    break;
                                }
                                let mut emit = |x: Ex, y: Ex| -> Result<(), Halt> {
                                    if x != y && matches!(it.nodes[y as usize], Node::Fresh(_)) {
                                        if added.len() >= max_edges {
                                            return Err(Halt::Memory(usize::MAX));
                                        }
                                        scratch.push_vec(&mut added, (x, y), it)?;
                                    }
                                    Ok(())
                                };
                                if let Some((x, q)) = direct {
                                    emit(x, states[j][q])?;
                                } else if let Some(i) = source {
                                    if unfolded {
                                        for (k, (&x, &y)) in
                                            states[i].iter().zip(&states[j]).enumerate()
                                        {
                                            tick()?;
                                            if k != start
                                                && matches!(it.nodes[x as usize], Node::Fresh(_))
                                            {
                                                emit(x, y)?;
                                            }
                                        }
                                    } else {
                                        emit(i as Ex, j as Ex)?;
                                    }
                                }
                            }
                            continue;
                        }
                    }
                    let at = visits[u as usize].edge;
                    for &(x, r, v) in &edges[at..] {
                        tick()?;
                        if x != u {
                            break;
                        }
                        if let Some(r) = r
                            && (direct.is_some()
                                || !matches!(transitions.get(r as usize), Some(Some((_, true)))))
                        {
                            continue;
                        }
                        if visits[v as usize].generation != generation {
                            visits[v as usize].generation = generation;
                            scratch.push_vec(&mut stack, v, it)?;
                        }
                    }
                }
                Ok(())
            };
        if group.len() > 1 {
            for &(_, _, holder, i) in group {
                tick()?;
                walk(holder, Some(i), None)?;
            }
        }
        if unfolded {
            for &(u, r, f) in &edges {
                tick()?;
                if let Some(r) = r
                    && let Some(Some((q, _))) = transitions.get(r as usize)
                {
                    walk(f, None, Some((u, *q)))?;
                }
            }
        }
    }
    if added.is_empty() {
        return Ok(false);
    }
    reserve(told, added.len())?;
    for pair in added {
        tick()?;
        told.push(pair);
    }
    Ok(true)
}

/// For each role, whether no at-most restriction counts a predecessor linked by it
/// (roadmap item 1025), which [`super::horn::HornIx::uncounted`] keeps. A link by `r` is
/// counted when the inverse of `r`, or a role above it, is a role that `counts` answers
/// for, the role of an at-most restriction. R7 keeps the realness of a predecessor by the
/// predecessor alone, and a link that a chain composes carries none, so when the result
/// of a composition is a counted role the realness of its source may come only along an
/// uncounted link, and the table is empty, so that every role counts. Without at-most
/// restrictions, which `any` says, no role counts. The scan reads the superrole lists and
/// the composition table, which can grow with the square of the roles, and polls `stop`
/// every [`POLL_WORK`] steps.
fn uncounted_roles_with<E>(
    roles: &Roles,
    counts: impl Fn(Role) -> bool,
    any: bool,
    admit: &mut impl FnMut(usize, bool) -> Result<(), E>,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<Vec<bool>, E> {
    let n = roles.sup.len().max(roles.inv.len());
    if !any {
        return Ok(vec![true; n]);
    }
    let mut v = Vec::with_capacity(n);
    for r in 0..n as Role {
        let counted = match roles.inv(r) {
            Some(i) => {
                let sup = roles.sup.get(i as usize).map_or(&[][..], |l| l.as_slice());
                tick(1 + sup.len())?;
                counts(i) || sup.iter().any(|&s| counts(s))
            }
            None => {
                tick(1)?;
                false
            }
        };
        v.push(!counted);
    }
    // a role past the end of the table counts
    let counts_back = |t: Role| !v.get(t as usize).copied().unwrap_or(false);
    let mut scratch = CompScratch::default();
    let has_proj = roles.comp.has_projections();
    let mut empty = false;
    let mut err = None;
    for row in roles.comp.rows() {
        let results = if has_proj {
            match roles.comp_with_fallible(
                row.left,
                row.right,
                &mut scratch,
                &mut *admit,
                &mut *tick,
            ) {
                Ok(ts) => ts,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        } else {
            row.targets.as_slice()
        };
        if let Err(e) = tick(1 + results.len()) {
            err = Some(e);
            break;
        }
        if results.iter().any(|&t| counts_back(t)) {
            empty = true;
            break;
        }
    }
    let scratch_bytes = scratch.bytes();
    drop(scratch);
    if scratch_bytes > 0 {
        let _ = admit(scratch_bytes, false);
    }
    if let Some(e) = err {
        return Err(e);
    }
    Ok(if empty { Vec::new() } else { v })
}

#[cfg(test)]
fn uncounted_roles(
    roles: &Roles,
    counts: impl Fn(Role) -> bool,
    any: bool,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<bool>, Halt> {
    let mut work = 0usize;
    let mut tick = |w: usize| -> Result<(), Halt> {
        let before = work;
        work = work.saturating_add(w);
        if before / POLL_WORK != work / POLL_WORK && stop() {
            return Err(Halt::Stopped);
        }
        Ok(())
    };
    uncounted_roles_with(roles, counts, any, &mut |_, _| Ok(()), &mut tick)
}

/// Mark both orientations directly, including inverses already present in
/// the counted links. Superrole rows are transitively closed, so a marked
/// role never needs another scan. Its inverse still needs a separate check.
fn live_roles_over(
    roles: &Roles,
    it: &Interner,
    links: impl Iterator<Item = Role>,
    comp: &CompIndex,
    scratch: &mut IndexScratch<'_>,
    tick: &mut impl FnMut(usize) -> Result<(), Halt>,
) -> Result<Vec<bool>, Halt> {
    let n = roles.sup.len().max(roles.inv.len());
    scratch.grow(n * size_of::<bool>(), it)?;
    let mut over = exact_vec(n)?;
    over.resize(n, false);
    let table_bytes = scratch.live;
    let mut mark = |r: Role| {
        for s in std::iter::once(r).chain(roles.inv(r)) {
            if !over[s as usize] {
                over[s as usize] = true;
                if let Some(sup) = roles.sup.get(s as usize) {
                    for &t in sup {
                        over[t as usize] = true;
                    }
                }
            }
        }
    };
    for r in links.chain(roles.reflexive.iter().copied()) {
        mark(r);
    }
    for &node in &it.nodes {
        if let Node::SelfLoop(r) = node {
            mark(r);
        }
    }
    let mut pairs = CompScratch::default();
    for row in comp.rows() {
        tick(1)?;
        let ts = comp.resolve_pair_fallible(
            row.left,
            row.right,
            &roles.sup,
            &mut pairs,
            |bytes, grow| {
                if grow {
                    scratch.grow(bytes, it)
                } else {
                    scratch.release(bytes);
                    Ok(())
                }
            },
            &mut *tick,
        )?;
        for &t in ts {
            mark(t);
        }
    }
    drop(pairs);
    scratch.sync_to(table_bytes, it)?;
    Ok(over)
}

/// For each role, whether a role of `v` is under it, the roles of `v` included. The table
/// reads the superrole lists of the roles of `v`, which the role table's build walked
/// under its poll.
fn roles_over(roles: &Roles, v: &[Role]) -> Vec<bool> {
    let mut over = vec![false; roles.sup.len()];
    let mut mark = |s: Role| {
        if over.len() <= s as usize {
            over.resize(s as usize + 1, false);
        }
        over[s as usize] = true;
    };
    for &x in v {
        mark(x);
        for &s in roles.sup.get(x as usize).map_or(&[][..], |l| l.as_slice()) {
            mark(s);
        }
    }
    over
}

/// The automaton of a role without ε-transitions, reduced as
/// [`super::horn::reduction`] says.
fn reduced(
    a: &super::horn::Nfa,
    roles: &Roles,
    sub_cost: usize,
    live: Option<&dyn Fn(Role) -> bool>,
    dead: &mut Vec<Role>,
) -> super::horn::EpsFree {
    let mut a = a.eps_free();
    let level = super::horn::reduction();
    if level > 2
        && let Some(live) = live
    {
        a.prune(live, dead);
    }
    if level > 0 {
        a.reduce(level > 1, &|r, s| roles.sub(r, s), sub_cost);
    }
    a
}

/// The chains a run with the Horn rules composes, and the roles whose negative
/// existentials stay on composed links.
struct Selection {
    /// the seeds kept on composed links, sorted
    composed: Vec<Role>,
    comp: CompIndex,
    left: Vec<bool>,
    right: Vec<bool>,
}

/// Chooses the chains to compose for the negative existentials over `seeds`, the roles
/// whose inverse automaton no link runs against (roadmap item 693).
///
/// The chains are the told ones and their mirror images. The closure `N(t)` of a seed
/// starts with `t`, and each chain whose result is under a role of the closure adds its
/// left operand. It adds its right operand too unless the chain is left-linear,
/// `s1 ∘ s2 ⊑ v` with `v ⊑ s1`, and `s2` is letter-closed: every chain whose result is
/// under `s2` has all its operands under `s2`. Then each `s2`-path is a path of links by
/// roles under `s2`, and the links of `v` come from the complete links of `s1` and the
/// direct links under `s2`, one at a time, so that no chain into `s2` is composed. A seed
/// stays on composed links when every chain of its closure has two operands, and the
/// others are unfolded as every negative existential over a role that chains reach is.
/// The run composes the chains of the closures and no others.
#[allow(clippy::too_many_arguments)]
fn select_chains<E>(
    roles: &Roles,
    told: &[(Vec<Role>, Role)],
    seeds: &[Role],
    admit: &mut impl FnMut(usize, bool) -> Result<(), E>,
    grow: &mut impl FnMut(usize) -> Result<(), E>,
    overflow: &mut impl FnMut() -> E,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
    polled_sort: bool,
) -> Result<Selection, E> {
    // Without a seed no chain can be selected, including mirror images.
    let told = if seeds.is_empty() { &[][..] } else { told };
    let mirror = |ops: &[Role], t, tick: &mut dyn FnMut(usize) -> Result<(), E>| {
        let Some(inverse) = roles.inv(t) else {
            return Ok(None);
        };
        for &o in ops {
            tick(1)?;
            if roles.inv(o).is_none() {
                return Ok(None);
            }
        }
        Ok(Some(inverse))
    };
    // Admit the outer buffer and every chain copy before allocating either.
    let mut chain_count = 0usize;
    let mut chain_ops_bytes = 0usize;
    for (ops, t) in told {
        tick(1)?;
        chain_count = checked_add_usize(chain_count, 1, overflow)?;
        let op_bytes = checked_mul_usize(ops.len(), size_of::<Role>(), overflow)?;
        chain_ops_bytes = checked_add_usize(chain_ops_bytes, op_bytes, overflow)?;
        if mirror(ops, *t, tick)?.is_some() {
            chain_count = checked_add_usize(chain_count, 1, overflow)?;
            chain_ops_bytes = checked_add_usize(chain_ops_bytes, op_bytes, overflow)?;
        }
    }
    let chains_vec_bytes =
        checked_mul_usize(chain_count, size_of::<(Vec<Role>, Role)>(), overflow)?;
    let chains_bytes = checked_add_usize(chains_vec_bytes, chain_ops_bytes, overflow)?;
    if chains_bytes > 0 {
        admit(chains_bytes, true)?;
    }

    let mut chains: Vec<(Vec<Role>, Role)> = Vec::with_capacity(chain_count);
    let mut picked_mask: Vec<u64> = Vec::new();
    let mut seed_mask: Vec<u64> = Vec::new();
    let mut masks_bytes = 0usize;
    let mut index_bytes = 0usize;
    let mut need: Vec<Role> = Vec::new();
    let mut composed: Vec<Role> = Vec::new();
    let mut selected_binary: Vec<(Role, Role, Role)> = Vec::new();
    let mut sel_bin_bytes = 0usize;

    let phase_res = (|| -> Result<(), E> {
        if told.is_empty() {
            reserve_vec_with(&mut composed, seeds.len(), admit)?;
            for &seed in seeds {
                tick(1)?;
                composed.push(seed);
            }
            return Ok(());
        }
        for (ops, t) in told {
            tick(1)?;
            let mut copy = Vec::with_capacity(ops.len());
            for chunk in ops.chunks(256) {
                tick(chunk.len())?;
                copy.extend_from_slice(chunk);
            }
            chains.push((copy, *t));
            if let Some(i) = mirror(ops, *t, tick)? {
                let mut m = Vec::with_capacity(ops.len());
                for &o in ops.iter().rev() {
                    tick(1)?;
                    m.push(roles.inv(o).expect("checked invertible"));
                }
                chains.push((m, i));
            }
        }
        super::dl_rules::sort_polled_by(&mut chains, |a, b| (a.1, &a.0) < (b.1, &b.0), tick)?;
        let mut unique = 0;
        for read in 0..chains.len() {
            tick(1)?;
            if unique == 0 || chains[unique - 1] != chains[read] {
                chains.swap(unique, read);
                unique += 1;
            }
        }
        chains.truncate(unique);

        let mask_words = chains.len().div_ceil(64);
        let single_mask_bytes = checked_mul_usize(mask_words, size_of::<u64>(), overflow)?;
        let total_masks_bytes = checked_mul_usize(single_mask_bytes, 2, overflow)?;
        if total_masks_bytes > 0 {
            admit(total_masks_bytes, true)?;
            masks_bytes = total_masks_bytes;
        }
        picked_mask = vec![0u64; mask_words];
        seed_mask = vec![0u64; mask_words];

        // Index each distinct result once per superrole, even if a high
        // fanout result has many chains. All chains for a result are adjacent.
        // Keep the chain indices stable until the two masks have been read.
        let n = roles.sup.len();
        let mut count = 0;
        for (k, (_, v)) in chains.iter().enumerate() {
            tick(1)?;
            if k == 0 || chains[k - 1].1 != *v {
                let sup = &roles.sup[*v as usize];
                count = checked_add_usize(count, sup.len(), overflow)?;
                if sup.binary_search(v).is_err() {
                    count = checked_add_usize(count, 1, overflow)?;
                }
            }
        }
        let posting_bytes = checked_mul_usize(count, size_of::<(Role, usize)>(), overflow)?;
        let role_bytes =
            checked_mul_usize(n, size_of::<usize>() + size_of::<Option<bool>>(), overflow)?;
        let total = checked_add_usize(posting_bytes, role_bytes, overflow)?;
        if total > 0 {
            admit(total, true)?;
            index_bytes = total;
        }
        let mut by_role = Vec::with_capacity(count);
        for (k, (_, v)) in chains.iter().enumerate() {
            tick(1)?;
            if k == 0 || chains[k - 1].1 != *v {
                let sup = &roles.sup[*v as usize];
                for &r in sup {
                    tick(1)?;
                    by_role.push((r, k));
                }
                if sup.binary_search(v).is_err() {
                    by_role.push((*v, k));
                }
            }
        }
        super::dl_rules::sort_polled(&mut by_role, tick)?;
        let matching = |r: Role| {
            let start = by_role.partition_point(|&(v, _)| v < r);
            by_role[start..]
                .iter()
                .take_while(move |&&(v, _)| v == r)
                .flat_map(|&(_, k)| {
                    let result = chains[k].1;
                    chains[k..]
                        .iter()
                        .take_while(move |(_, v)| *v == result)
                        .enumerate()
                        .map(move |(offset, chain)| (k + offset, chain))
                })
        };
        let mut closed = vec![None; n];
        let mut queued_at = vec![usize::MAX; n];
        for (generation, &t) in seeds.iter().enumerate() {
            tick(1)?;
            need.clear();
            reserve_vec_with(&mut need, 1, admit)?;
            need.push(t);
            queued_at[t as usize] = generation;
            for word in &mut seed_mask {
                tick(1)?;
                *word = 0;
            }
            let mut all_binary = true;
            'closure: while let Some(role) = need.pop() {
                tick(1)?;
                for (k, (ops, v)) in matching(role) {
                    tick(1)?;
                    let bit = 1u64 << (k & 63);
                    if seed_mask[k >> 6] & bit != 0 {
                        continue;
                    }
                    let [s1, s2] = ops[..] else {
                        all_binary = false;
                        break 'closure;
                    };
                    seed_mask[k >> 6] |= bit;
                    let direct = if !roles.sub(*v, s1) {
                        false
                    } else if let Some(answer) = closed[s2 as usize] {
                        answer
                    } else {
                        let mut answer = true;
                        'check: for (_, (letters, _)) in matching(s2) {
                            tick(1)?;
                            for &letter in letters {
                                tick(1)?;
                                if !roles.sub(letter, s2) {
                                    answer = false;
                                    break 'check;
                                }
                            }
                        }
                        closed[s2 as usize] = Some(answer);
                        answer
                    };
                    for o in [Some(s1), (!direct).then_some(s2)].into_iter().flatten() {
                        if queued_at[o as usize] != generation {
                            reserve_vec_with(&mut need, 1, admit)?;
                            need.push(o);
                            queued_at[o as usize] = generation;
                        }
                    }
                }
            }
            if all_binary {
                reserve_vec_with(&mut composed, 1, admit)?;
                composed.push(t);
                for (dst, &src) in picked_mask.iter_mut().zip(&seed_mask) {
                    tick(1)?;
                    *dst |= src;
                }
            }
        }

        let mut picked_count = 0;
        for w in &picked_mask {
            tick(1)?;
            picked_count = checked_add_usize(picked_count, w.count_ones() as usize, overflow)?;
        }
        let bin_bytes = checked_mul_usize(picked_count, size_of::<(Role, Role, Role)>(), overflow)?;
        if bin_bytes > 0 {
            admit(bin_bytes, true)?;
            sel_bin_bytes = bin_bytes;
        }
        selected_binary = Vec::with_capacity(picked_count);
        for (wi, &word) in picked_mask.iter().enumerate() {
            let mut w = word;
            while w != 0 {
                let bit = w.trailing_zeros() as usize;
                w &= w - 1;
                let k = (wi << 6) + bit;
                tick(1)?;
                let (ops, v) = &chains[k];
                selected_binary.push((ops[0], ops[1], *v));
            }
        }
        Ok(())
    })();

    let temp_phase_bytes = chains_bytes
        .saturating_add(masks_bytes)
        .saturating_add(index_bytes)
        .saturating_add(super::vec_bytes(&need));
    drop((chains, picked_mask, seed_mask, need));
    if temp_phase_bytes > 0 {
        let _ = admit(temp_phase_bytes, false);
    }
    if let Err(e) = phase_res {
        let composed_bytes = super::vec_bytes(&composed);
        drop((selected_binary, composed));
        let err_release = sel_bin_bytes.saturating_add(composed_bytes);
        if err_release > 0 {
            let _ = admit(err_release, false);
        }
        return Err(e);
    }

    let build_res = CompIndex::build(
        &roles.sup,
        &selected_binary,
        admit,
        grow,
        overflow,
        tick,
        polled_sort,
    );
    drop(selected_binary);
    if sel_bin_bytes > 0 {
        let _ = admit(sel_bin_bytes, false);
    }
    let (comp, left, right) = match build_res {
        Ok(built) => built,
        Err(e) => {
            let composed_bytes = super::vec_bytes(&composed);
            drop(composed);
            if composed_bytes > 0 {
                let _ = admit(composed_bytes, false);
            }
            return Err(e);
        }
    };
    composed.sort_unstable();
    Ok(Selection {
        composed,
        comp,
        left,
        right,
    })
}

/// Keeps the least roles of `v`, the roles that a chain composes a pair of links into,
/// where `sup(r)` lists r's superroles with r itself, sorted. A role above another role of
/// `v` is dropped, and of equivalent roles the one with the smallest id stays. Every rule
/// reads a link's role through its superroles, and the composition table lists every pair
/// of roles under a chain's operands, so a link by the least role counts for the others.
/// Without the reduction a symmetric transitive role, which is its own inverse, composed
/// each link once by the role and once by its inverse, since the Horn rules add the mirror
/// image of its transitivity. `tick` takes the work of each role as the reduction goes,
/// the length of its superrole list, so that the caller polls its stop.
#[cfg(test)]
fn minimal_roles<'a, E>(
    v: &mut Vec<Role>,
    sup: impl Fn(Role) -> &'a [Role],
    mut tick: impl FnMut(usize) -> Result<(), E>,
) -> Result<(), E> {
    v.sort_unstable();
    v.dedup();
    if v.len() < 2 {
        return Ok(());
    }
    let mut dropped = vec![false; v.len()];
    for &u in v.iter() {
        let above = sup(u);
        tick(1 + above.len())?;
        for &s in above {
            let Ok(k) = v.binary_search(&s) else { continue };
            // u is under s: s goes, unless it is equivalent to u and comes first
            if s != u && !(s < u && sup(s).binary_search(&u).is_ok()) {
                dropped[k] = true;
            }
        }
    }
    let mut k = 0;
    v.retain(|_| {
        k += 1;
        !dropped[k - 1]
    });
    Ok(())
}

/// Scratch-reusing, fallible version of [`minimal_roles`] for composition build and runtime
/// multi-row composition resolution.
fn minimal_roles_scratch_fallible<'a, E>(
    v: &mut Vec<Role>,
    dropped: &mut Vec<bool>,
    sup: impl Fn(Role) -> &'a [Role],
    reserve: &mut impl FnMut(usize, bool) -> Result<(), E>,
    poll: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<(), E> {
    if v.len() > 32 {
        super::dl_rules::sort_polled(v, poll)?;
    } else {
        poll(v.len())?;
        v.sort_unstable();
    }
    v.dedup();
    if v.len() < 2 {
        return Ok(());
    }
    dropped.clear();
    reserve_vec_with(dropped, v.len(), reserve)?;
    dropped.resize(v.len(), false);
    for &u in v.iter() {
        let above = sup(u);
        poll(1 + above.len())?;
        for &s in above {
            let Ok(k) = v.binary_search(&s) else { continue };
            if s != u && !(s < u && sup(s).binary_search(&u).is_ok()) {
                dropped[k] = true;
            }
        }
    }
    let mut k = 0;
    v.retain(|_| {
        k += 1;
        !dropped[k - 1]
    });
    Ok(())
}

/// A set of expressions, as a flag for each.
#[derive(Default)]
struct Seen(Vec<bool>);

impl Seen {
    #[inline]
    fn contains(&self, e: Ex) -> bool {
        self.0.get(e as usize).copied().unwrap_or(false)
    }

    /// Adds an expression, and says whether it is new.
    #[inline]
    fn insert(&mut self, e: Ex) -> bool {
        let i = e as usize;
        if self.0.len() <= i {
            self.0.resize((i + 1).max(2 * self.0.len()), false);
        }
        !std::mem::replace(&mut self.0[i], true)
    }
}

/// Rewrites eligible negative (body) occurrences of `∃r.F` (`F != ⊤`) under Horn rules
/// to private atomic class markers `M` (`∃r.F ⊑ M`), so that inverse and direct body
/// recognition concludes `M` without triggering positive witness creation while keeping
/// any positive occurrence of `∃r.F` intact.
struct BodyExistRewriter<'a> {
    pinned: FxHashSet<Ex>,
    memo: FxHashMap<Ex, Ex>,
    markers: Vec<(Ex, (Role, Ex, Ex))>,
    imply: Vec<(Ex, Ex)>,
    stack: Vec<(Ex, bool)>,
    scratch: IndexScratch<'a>,
    initial_it_bytes: usize,
}

impl<'a> BodyExistRewriter<'a> {
    fn new(
        ax: &'a Axioms,
        h: &super::horn::HornAx,
        it: &Interner,
        limit: Option<usize>,
        tick: &impl Fn(usize) -> Result<(), Halt>,
    ) -> Result<Self, Halt> {
        let initial_it_bytes = it.bytes();
        let mut scratch = IndexScratch::new(ax, it, limit);
        let mut pinned: FxHashSet<Ex> = FxHashSet::default();
        let mut seed_stack: Vec<Ex> = Vec::new();
        let seed_live = |pinned: &FxHashSet<Ex>, stack: &Vec<Ex>| -> usize {
            super::dl_clause::hash_table_bytes(pinned.capacity(), size_of::<Ex>())
                .saturating_add(stack.capacity().saturating_mul(size_of::<Ex>()))
        };
        let push_seed = |stack: &mut Vec<Ex>,
                         pinned: &FxHashSet<Ex>,
                         scratch: &mut IndexScratch<'a>,
                         e: Ex|
         -> Result<(), Halt> {
            let grow = super::dl_clause::vec_grow_bound(stack).ok_or(Halt::Memory(usize::MAX))?;
            if grow > 0 {
                scratch.grow(grow, it)?;
            }
            stack.push(e);
            if grow > 0 {
                scratch.sync_to(seed_live(pinned, stack), it)?;
            }
            Ok(())
        };
        for k in &ax.keys {
            tick(1)?;
            push_seed(&mut seed_stack, &pinned, &mut scratch, k.class)?;
        }
        for &e in &h.premises {
            tick(1)?;
            push_seed(&mut seed_stack, &pinned, &mut scratch, e)?;
        }
        if let Some(d) = &ax.dl {
            if let Some(t) = &d.theory {
                for e in t.premises() {
                    tick(1)?;
                    push_seed(&mut seed_stack, &pinned, &mut scratch, e)?;
                }
            }
            for (body, _) in &d.clauses {
                tick(1)?;
                for &e in body {
                    tick(1)?;
                    push_seed(&mut seed_stack, &pinned, &mut scratch, e)?;
                }
            }
            for (guard, _, _, _, _) in &d.lazy {
                tick(1)?;
                if let Some(g) = *guard {
                    push_seed(&mut seed_stack, &pinned, &mut scratch, g)?;
                }
            }
        }
        while let Some(e) = seed_stack.pop() {
            tick(1)?;
            if pinned.contains(&e) {
                continue;
            }
            let set_grow = if pinned.len() >= pinned.capacity() {
                super::dl_clause::next_hash_table_bytes(pinned.capacity(), size_of::<Ex>())
                    .ok_or(Halt::Memory(usize::MAX))?
            } else {
                0
            };
            if set_grow > 0 {
                scratch.grow(set_grow, it)?;
            }
            pinned.insert(e);
            if set_grow > 0 {
                scratch.sync_to(seed_live(&pinned, &seed_stack), it)?;
            }
            match it.nodes[e as usize] {
                Node::Conj(a, b) => {
                    push_seed(&mut seed_stack, &pinned, &mut scratch, a)?;
                    push_seed(&mut seed_stack, &pinned, &mut scratch, b)?;
                }
                Node::Exist(_, f) => {
                    push_seed(&mut seed_stack, &pinned, &mut scratch, f)?;
                }
                _ => {}
            }
        }
        drop(seed_stack);
        let pinned_bytes = super::dl_clause::hash_table_bytes(pinned.capacity(), size_of::<Ex>());
        scratch.sync_to(pinned_bytes, it)?;
        Ok(Self {
            pinned,
            memo: FxHashMap::default(),
            markers: Vec::new(),
            imply: Vec::new(),
            stack: Vec::new(),
            scratch,
            initial_it_bytes,
        })
    }

    fn live_bytes(&self, it: &Interner, b: &Builder) -> usize {
        super::dl_clause::hash_table_bytes(self.pinned.capacity(), size_of::<Ex>())
            .saturating_add(super::dl_clause::hash_table_bytes(
                self.memo.capacity(),
                size_of::<(Ex, Ex)>(),
            ))
            .saturating_add(
                self.markers
                    .capacity()
                    .saturating_mul(size_of::<(Ex, (Role, Ex, Ex))>()),
            )
            .saturating_add(self.imply.capacity().saturating_mul(size_of::<(Ex, Ex)>()))
            .saturating_add(
                self.stack
                    .capacity()
                    .saturating_mul(size_of::<(Ex, bool)>()),
            )
            .saturating_add(
                b.exist
                    .capacity()
                    .saturating_mul(size_of::<(Ex, (Role, Ex))>()),
            )
            .saturating_add(it.bytes().saturating_sub(self.initial_it_bytes))
    }

    fn push_stack(&mut self, item: (Ex, bool), it: &Interner, b: &Builder) -> Result<(), Halt> {
        let grow = super::dl_clause::vec_grow_bound(&self.stack).ok_or(Halt::Memory(usize::MAX))?;
        if grow > 0 {
            self.scratch.grow(grow, it)?;
        }
        self.stack.push(item);
        if grow > 0 {
            let live = self.live_bytes(it, b);
            self.scratch.sync_to(live, it)?;
        }
        Ok(())
    }

    fn insert_memo(&mut self, k: Ex, v: Ex, it: &Interner, b: &Builder) -> Result<(), Halt> {
        let grow = if !self.memo.contains_key(&k) && self.memo.len() >= self.memo.capacity() {
            super::dl_clause::next_hash_table_bytes(self.memo.capacity(), size_of::<(Ex, Ex)>())
                .ok_or(Halt::Memory(usize::MAX))?
        } else {
            0
        };
        if grow > 0 {
            self.scratch.grow(grow, it)?;
        }
        self.memo.insert(k, v);
        if grow > 0 {
            let live = self.live_bytes(it, b);
            self.scratch.sync_to(live, it)?;
        }
        Ok(())
    }

    fn rewrite(
        &mut self,
        root: Ex,
        it: &mut Interner,
        b: &mut Builder,
        tick: &impl Fn(usize) -> Result<(), Halt>,
    ) -> Result<Ex, Halt> {
        if let Some(&mapped) = self.memo.get(&root) {
            return Ok(mapped);
        }
        self.stack.clear();
        self.push_stack((root, false), it, b)?;
        while let Some((e, expanded)) = self.stack.pop() {
            tick(1)?;
            if self.memo.contains_key(&e) {
                continue;
            }
            if self.pinned.contains(&e) {
                self.insert_memo(e, e, it, b)?;
                continue;
            }
            match it.nodes[e as usize] {
                Node::Conj(a, b_node) => {
                    if !expanded {
                        self.push_stack((e, true), it, b)?;
                        self.push_stack((b_node, false), it, b)?;
                        self.push_stack((a, false), it, b)?;
                    } else {
                        let a2 = self.memo[&a];
                        let b2 = self.memo[&b_node];
                        let out = if a2 == a && b2 == b_node {
                            e
                        } else {
                            let conj_grow =
                                it.conj_growth(a2, b2).ok_or(Halt::Memory(usize::MAX))?;
                            if conj_grow > 0 {
                                self.scratch.grow(conj_grow, it)?;
                            }
                            let c = it.conj(a2, b2);
                            if conj_grow > 0 {
                                let live = self.live_bytes(it, b);
                                self.scratch.sync_to(live, it)?;
                            }
                            c
                        };
                        self.insert_memo(e, out, it, b)?;
                    }
                }
                Node::Exist(r, f) if f != TOP => {
                    if !expanded {
                        self.push_stack((e, true), it, b)?;
                        self.push_stack((f, false), it, b)?;
                    } else {
                        let f2 = self.memo[&f];
                        let scope = Scope::BodyExist(e);
                        let scope_grow = it
                            .begin_scope_growth(scope)
                            .ok_or(Halt::Memory(usize::MAX))?;
                        let fresh_grow = it
                            .new_node_growth()
                            .and_then(|n| n.checked_add(5 * size_of::<u32>()))
                            .ok_or(Halt::Memory(usize::MAX))?;
                        let markers_grow = super::dl_clause::vec_grow_bound(&self.markers)
                            .ok_or(Halt::Memory(usize::MAX))?;
                        let imply_grow = super::dl_clause::vec_grow_bound(&self.imply)
                            .ok_or(Halt::Memory(usize::MAX))?;
                        let exist_grow = super::dl_clause::vec_grow_bound(&b.exist)
                            .ok_or(Halt::Memory(usize::MAX))?;
                        let total_grow = scope_grow
                            .checked_add(fresh_grow)
                            .and_then(|n| n.checked_add(markers_grow))
                            .and_then(|n| n.checked_add(imply_grow))
                            .and_then(|n| n.checked_add(exist_grow))
                            .ok_or(Halt::Memory(usize::MAX))?;
                        if total_grow > 0 {
                            self.scratch.grow(total_grow, it)?;
                        }
                        it.begin_scope(scope);
                        let m = it.fresh_class();
                        it.end_scope();
                        self.markers.push((m, (r, f2, e)));
                        self.imply.push((e, m));
                        b.exist.push((f2, (r, m)));
                        let live = self.live_bytes(it, b);
                        self.scratch.sync_to(live, it)?;
                        b.negative_admit(f2, it, &mut self.scratch)?;
                        self.insert_memo(e, m, it, b)?;
                    }
                }
                _ => {
                    self.insert_memo(e, e, it, b)?;
                }
            }
        }
        Ok(self.memo[&root])
    }

    #[inline]
    fn get(&self, e: Ex) -> Ex {
        self.memo.get(&e).copied().unwrap_or(e)
    }

    /// Releases all temporary rewriting scratch (`pinned`, `memo`, `stack`) while keeping
    /// the surviving `imply`, `markers`, `b.exist`, and interner growth charged on the
    /// returned scratch ledger.
    fn finish(mut self, it: &Interner, b: &Builder) -> FinishedBodyExist<'a> {
        let markers_bytes = self
            .markers
            .capacity()
            .saturating_mul(size_of::<(Ex, (Role, Ex, Ex))>());
        let imply_bytes = self.imply.capacity().saturating_mul(size_of::<(Ex, Ex)>());
        let b_exist_bytes = b
            .exist
            .capacity()
            .saturating_mul(size_of::<(Ex, (Role, Ex))>());
        let it_delta = it.bytes().saturating_sub(self.initial_it_bytes);
        let retained = markers_bytes
            .saturating_add(imply_bytes)
            .saturating_add(b_exist_bytes)
            .saturating_add(it_delta);
        drop(self.pinned);
        drop(self.memo);
        drop(self.stack);
        if self.scratch.live > retained {
            self.scratch.release(self.scratch.live - retained);
        }
        FinishedBodyExist {
            imply: self.imply,
            markers: self.markers,
            scratch: self.scratch,
            markers_bytes,
        }
    }
}

struct FinishedBodyExist<'a> {
    imply: Vec<(Ex, Ex)>,
    markers: Vec<(Ex, (Role, Ex, Ex))>,
    scratch: IndexScratch<'a>,
    markers_bytes: usize,
}

/// The occurrences an index build collects before it groups them by expression.
#[derive(Default)]
struct Builder {
    neg_seen: Seen,
    pos_seen: Seen,
    conj: Vec<(Ex, (Ex, Ex))>,
    exist: Vec<(Ex, (Role, Ex))>,
    selfs: Vec<(Role, Ex)>,
    /// negative data restrictions: the role, the range and the expression
    neg_data: Vec<(Role, u32, Ex)>,
    succ: Vec<(Ex, Ex)>,
    /// the told subsumers of positive data restrictions and empty roles, and the ranges
    /// of the individuals that an assertion gives a role's successor
    told: Vec<(Ex, Ex)>,
    /// the existential restrictions `∃r.{b}` that are told of an individual, over a
    /// role with a range
    asserted: FxHashSet<Ex>,
    /// the checker's atoms in negative positions, in the order first met
    dt_body: Vec<Ex>,
    /// those with an occurrence other than as the left side of a told subsumption
    dt_other: FxHashSet<Ex>,
}

impl Builder {
    /// Registers a negative occurrence: the rules that build the expression from its
    /// parts, pre-admitting any moving-reallocation peak (`old_cap + new_cap`) of
    /// `self.exist` through `exist_scratch` before pushing and keeping its new capacity
    /// charged.
    fn negative_admit(
        &mut self,
        e: Ex,
        it: &Interner,
        exist_scratch: &mut IndexScratch<'_>,
    ) -> Result<(), Halt> {
        self.negative_as_admit(e, it, false, Some(exist_scratch))
    }

    /// Registers a negative occurrence, where `told` says that `root` is the left side
    /// of a told subsumption (the one occurrence of a checker atom whose truth the rule
    /// can leave to the subsumer), optionally admitting `self.exist` growth through
    /// `exist_scratch`.
    fn negative_as_admit(
        &mut self,
        root: Ex,
        it: &Interner,
        told: bool,
        mut exist_scratch: Option<&mut IndexScratch<'_>>,
    ) -> Result<(), Halt> {
        let mut stack = vec![root];
        while let Some(e) = stack.pop() {
            // marked before the dedup, since every occurrence counts
            if let Node::DtAtom(_) = it.nodes[e as usize]
                && !(told && e == root)
            {
                self.dt_other.insert(e);
            }
            if self.neg_seen.contains(e) {
                continue;
            }
            match it.nodes[e as usize] {
                Node::Conj(a, b) => {
                    self.neg_seen.insert(e);
                    self.conj.push((a, (b, e)));
                    self.conj.push((b, (a, e)));
                    stack.push(b);
                    stack.push(a);
                }
                Node::Exist(r, f) => {
                    if let Some(scratch) = exist_scratch.as_deref_mut() {
                        scratch.push_vec(&mut self.exist, (f, (r, e)), it)?;
                    } else {
                        self.exist.push((f, (r, e)));
                    }
                    self.neg_seen.insert(e);
                    stack.push(f);
                }
                Node::SelfLoop(r) => {
                    self.neg_seen.insert(e);
                    self.selfs.push((r, e));
                }
                Node::DataSome(r, v) => {
                    self.neg_seen.insert(e);
                    self.neg_data.push((r, v, e));
                }
                Node::DtAtom(_) => {
                    self.neg_seen.insert(e);
                    self.dt_body.push(e);
                }
                _ => {
                    self.neg_seen.insert(e);
                }
            }
        }
        Ok(())
    }

    /// Registers a positive occurrence: the successor context of each existential
    /// restriction in it, and the consequences of each data restriction.
    fn positive(&mut self, e: Ex, it: &mut Interner, ix: &mut Index) {
        if !self.pos_seen.insert(e) {
            return;
        }
        match it.nodes[e as usize] {
            Node::Conj(a, b) => {
                self.positive(a, it, ix);
                self.positive(b, it, ix);
            }
            Node::Exist(r, f) => {
                self.positive(f, it, ix);
                if ix.roles.is_empty_role(r) {
                    self.told.push((e, BOTTOM));
                }
                let succ = match ix.roles.range.get(r as usize).copied().flatten() {
                    // an individual has the successor, which is the filler's individual
                    // and so in the range
                    Some(range) if self.asserted.contains(&e) => {
                        self.positive(range, it, ix);
                        if f != range {
                            self.told.push((f, range));
                        }
                        f
                    }
                    Some(range) => {
                        self.positive(range, it, ix);
                        it.conj(f, range)
                    }
                    None => f,
                };
                self.succ.push((e, succ));
            }
            Node::SelfLoop(r) => {
                if ix.roles.is_empty_role(r) {
                    self.told.push((e, BOTTOM));
                }
            }
            Node::Forall(_, f) => self.positive(f, it, ix),
            Node::DataSome(r, w) => {
                // the one data value of the restriction is in its range and the role's
                let mut v = it.vals[w as usize].clone();
                if let Some(d) = ix.roles.data_range.get(r as usize).copied().flatten() {
                    v = v.meet(&it.vals[d as usize]);
                }
                if v.is_empty() || ix.roles.is_empty_role(r) {
                    self.told.push((e, BOTTOM));
                } else {
                    let mut found = Vec::new();
                    ix.data_matches(r, &v, |x| found.push(x));
                    for x in found {
                        if x != e {
                            self.told.push((e, x));
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Why building the index stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Halt {
    /// the property closure passed the memory limit, with the bytes it reached
    Memory(usize),
    /// the run's deadline or cancellation came
    Stopped,
}

/// The steps of the property closure between two polls of the run's deadline and
/// cancellation, where a step visits one edge or one entry.
pub(super) const POLL_WORK: usize = 65_536;

type Assembly<'a> = Option<(&'a super::AtomicUsize, &'a Cell<bool>)>;

/// Debits a group of sixteen visits before its first read. Each construction
/// phase starts a fresh group so it cannot begin on a previous phase's credit.
fn index_tick<'a>(
    assembly: Assembly<'a>,
    stop: &'a dyn Fn() -> bool,
) -> impl Fn(usize) -> Result<(), Halt> + 'a {
    let work = Cell::new(0usize);
    move |w: usize| -> Result<(), Halt> {
        let before = work.get();
        let after = before.saturating_add(w);
        work.set(after);
        if let Some((left, exhausted)) = assembly {
            let units = after.div_ceil(16) - before.div_ceil(16);
            if units != 0 {
                if stop() {
                    return Err(Halt::Stopped);
                }
                let available = left.load(super::Ordering::Relaxed);
                // Index construction is serial and precedes saturation workers.
                left.store(available.saturating_sub(units), super::Ordering::Relaxed);
                if units > available {
                    exhausted.set(true);
                    return Err(Halt::Stopped);
                }
            }
            return Ok(());
        }
        if before / POLL_WORK != after / POLL_WORK && stop() {
            return Err(Halt::Stopped);
        }
        Ok(())
    }
}

/// Probe a sparse closure with bounded inline storage. A large frontier
/// switches the graph back to the single generation-stamped traversal.
fn short_closure(root: Role, direct: &[Vec<Role>], row: &mut [Role; 16]) -> Option<usize> {
    row[0] = root;
    let mut len = 1;
    let mut i = 0;
    while i < len {
        for &s in &direct[row[i] as usize] {
            if !row[..len].contains(&s) {
                *row.get_mut(len)? = s;
                len += 1;
            }
        }
        i += 1;
    }
    Some(len)
}

/// The role table: the reflexive and transitive closure of the role hierarchy, the
/// binarized chains with their compositions, the reflexive roles and the ranges.
fn roles(
    ax: &Axioms,
    it: &mut Interner,
    limit: Option<usize>,
    stop: &dyn Fn() -> bool,
    assembly: Assembly<'_>,
    frozen: Option<&super::Limits>,
) -> Result<(Roles, Option<super::numeric::ScratchGuard>), Halt> {
    let bytes = Cell::new(0usize);
    let grow = |b: usize| -> Result<(), Halt> {
        bytes.set(bytes.get() + b);
        if limit.is_some_and(|l| bytes.get() > l) {
            return Err(Halt::Memory(bytes.get()));
        }
        Ok(())
    };
    let tick = index_tick(assembly, stop);
    tick(1)?;
    // binarize chains: r1 ∘ r2 ∘ … ∘ rn ⊑ s becomes r1 ∘ r2 ⊑ u1, u1 ∘ r3 ⊑ u2, …
    let mut binary: Vec<(Role, Role, Role)> = Vec::new();
    let mut prefixes: FxHashMap<(Role, Role), Role> = FxHashMap::default();
    // with the Horn rules, a chain holds in its mirror image too, r1⁻ ∘ … ∘ rn⁻ ⊑ s⁻ for
    // r1 ∘ … ∘ rn ⊑ s reversed, which composes the links a told chain over inverses gives
    let mirrors: Vec<(Vec<Role>, Role)> = match &ax.horn {
        Some(_) if !ax.chains.is_empty() => {
            let told: FxHashSet<&(Vec<Role>, Role)> = ax.chains.iter().collect();
            let inv = super::horn::inverses(it);
            let inv = |r: Role| Some(inv[r as usize]).filter(|&i| i != NO_ROLE);
            let mut m: Vec<(Vec<Role>, Role)> = ax
                .chains
                .iter()
                .filter_map(|(rs, s)| {
                    let m: Option<Vec<Role>> = rs.iter().rev().map(|&r| inv(r)).collect();
                    Some((m?, inv(*s)?))
                })
                .filter(|c| !told.contains(c))
                .collect();
            m.sort();
            m.dedup();
            m
        }
        _ => Vec::new(),
    };
    for (rs, s) in ax.chains.iter().chain(&mirrors) {
        let mut left = rs[0];
        for (k, &r) in rs.iter().enumerate().skip(1) {
            if k + 1 == rs.len() {
                binary.push((left, r, *s));
            } else {
                left = match prefixes.get(&(left, r)) {
                    Some(&u) => u,
                    None => {
                        let u = it.prefix_role(left, r);
                        prefixes.insert((left, r), u);
                        binary.push((left, r, u));
                        u
                    }
                };
            }
        }
    }
    let n = it.roles.len();
    // Temporary closure rows and the reverse postings coexist with the interner
    // and normalized axioms. Use the build's aggregate grant and charge moving
    // vector growth at its old-plus-new peak.
    let reservation = it.ranges.budget.as_ref().map(|b| b.scratch_guard());
    let reservation = std::cell::RefCell::new(reservation);
    let refused = Cell::new(Halt::Memory(usize::MAX));
    let admit = |total: usize| {
        let mut guard = reservation.borrow_mut();
        if let Some(g) = guard.as_mut() {
            let more = total.saturating_sub(g.bytes());
            if let Err(e) = g.grow(more) {
                refused.set(match e {
                    super::Error::Memory { used, .. } => Halt::Memory(used),
                    _ => Halt::Stopped,
                });
                return false;
            }
        }
        true
    };
    let memory = crate::transform::Meter::new(Some(&admit));
    let check = |ok: bool| ok.then_some(()).ok_or_else(|| refused.get());
    // A generation stamp marks a role when it enters the frontier. A role
    // appears at most once per root even in cyclic or diamond hierarchies.
    tick(n.saturating_mul(2))?;
    check(memory.grow(n.saturating_mul(2 * size_of::<Vec<Role>>() + 2 * size_of::<Role>())))?;
    let mut direct: Vec<Vec<Role>> = vec![Vec::new(); n];
    for &(r, s) in &ax.role_subs {
        tick(1)?;
        check(memory.push(&mut direct[r as usize], s))?;
    }
    let object_top = it.role_id(&RoleName::Object(ObjectProperty::top()));
    let data_top = it.role_id(&RoleName::Data(DataProperty::top()));
    for (r, name) in it.roles.iter().enumerate() {
        tick(1)?;
        let top = match name {
            RoleName::Object(_) => object_top,
            RoleName::Data(_) => data_top,
            _ => None,
        };
        if let Some(top) = top
            && r as Role != top
        {
            check(memory.push(&mut direct[r], top))?;
        }
    }
    // A reflexive operand can be replaced by the identity. For example,
    // r ∘ s ⊑ t and Ref(s) imply r ⊑ t. Propagate reflexivity through
    // inclusions and through both operands of a chain, including prefixes
    // of longer chains. Each operand wakes its posting at most once.
    if !ax.reflexive.is_empty() && !binary.is_empty() {
        let before = memory.mark();
        check(
            memory.grow(n.saturating_mul(size_of::<Vec<(Role, Role)>>() + size_of::<Role>() + 1)),
        )?;
        let mut waiting = vec![Vec::new(); n];
        let mut marked = vec![false; n];
        let mut pending = Vec::with_capacity(n);
        for &(a, b, c) in &binary {
            tick(1)?;
            check(memory.push(&mut waiting[a as usize], (b, c)))?;
            check(memory.push(&mut waiting[b as usize], (a, c)))?;
        }
        let scratch = memory.mark() - before;
        for &r in &ax.reflexive {
            tick(1)?;
            if !std::mem::replace(&mut marked[r as usize], true) {
                pending.push(r);
            }
        }
        while let Some(r) = pending.pop() {
            tick(1)?;
            // Every reflexive relation contains the identity in both
            // orientations, including reflexivity derived during this pass.
            if ax.horn.is_some()
                && let Some(inv) = super::horn::inverse(it, &it.roles[r as usize])
                && !std::mem::replace(&mut marked[inv as usize], true)
            {
                pending.push(inv);
            }
            for &s in &direct[r as usize] {
                tick(1)?;
                if !std::mem::replace(&mut marked[s as usize], true) {
                    pending.push(s);
                }
            }
            for &(other, parent) in &waiting[r as usize] {
                tick(1)?;
                check(memory.push(&mut direct[other as usize], parent))?;
                if marked[other as usize] && !std::mem::replace(&mut marked[parent as usize], true)
                {
                    pending.push(parent);
                }
            }
        }
        drop((pending, marked, waiting));
        memory.free(scratch);
    }
    // The direct lists, stamps and frontier all drop after the closure. The
    // outer sup array is the part of the initial reservation that stays.
    let temporary = memory.mark() - n * size_of::<Vec<Role>>();
    let mut sup = exact_vec(n)?;
    let mut seen = exact_vec(n)?;
    seen.resize(n, NO_ROLE);
    let workers = table_workers(frozen, n);
    // Reuse the stamp allocation for exact row lengths. Admit the rows in
    // role order before workers write them. No per-worker role bitmap.
    if workers > 1 {
        frozen_chunks(&mut seen, workers, |at, chunk| {
            for (i, len) in chunk.iter_mut().enumerate() {
                *len = short_closure((at + i) as Role, &direct, &mut [0; 16]).unwrap_or(0) as Role;
            }
        });
    }
    if workers > 1 && !seen.contains(&0) {
        for &len in &seen {
            tick(1 + len as usize)?;
            let bytes = len as usize * size_of::<Role>();
            grow(size_of::<Vec<Role>>() + bytes)?;
            check(memory.grow(bytes))?;
            sup.push(exact_vec(len as usize)?);
        }
        frozen_chunks(&mut sup, workers, |at, chunk| {
            for (i, row) in chunk.iter_mut().enumerate() {
                let mut buf = [0; 16];
                let len =
                    short_closure((at + i) as Role, &direct, &mut buf).expect("same frozen graph");
                row.extend_from_slice(&buf[..len]);
                row.sort_unstable();
            }
        });
    } else {
        if workers > 1 {
            seen.fill(NO_ROLE);
        }
        let mut frontier = exact_vec(n)?;
        for r in 0..n as Role {
            frontier.clear();
            frontier.push(r);
            seen[r as usize] = r;
            let mut i = 0;
            while i < frontier.len() {
                tick(1)?;
                for &s in &direct[frontier[i] as usize] {
                    tick(1)?;
                    if seen[s as usize] != r {
                        seen[s as usize] = r;
                        frontier.push(s);
                    }
                }
                i += 1;
            }
            if assembly.is_some() {
                super::dl_rules::sort_polled(&mut frontier, &mut &tick)?;
            } else {
                frontier.sort_unstable();
            }
            grow(size_of::<Vec<Role>>() + frontier.len() * size_of::<Role>())?;
            check(memory.grow(frontier.len() * size_of::<Role>()))?;
            let mut row = exact_vec(frontier.len())?;
            for &s in &frontier {
                tick(1)?;
                row.push(s);
            }
            sup.push(row);
        }
    }
    drop((direct, seen));
    memory.free(temporary);
    let mut admit_mem = |b: usize, do_grow: bool| -> Result<(), Halt> {
        if b == 0 {
            return Ok(());
        }
        if do_grow {
            check(memory.grow(b))?;
        } else {
            memory.free(b);
        }
        Ok(())
    };
    let mut grow_mut = |b: usize| grow(b);
    let mut overflow_mut = || Halt::Memory(usize::MAX);
    let mut tick_mut = |w: usize| tick(w);
    let (comp, left, right) = CompIndex::build(
        &sup,
        &binary,
        &mut admit_mem,
        &mut grow_mut,
        &mut overflow_mut,
        &mut tick_mut,
        assembly.is_some(),
    )?;
    let mut reflexive = Vec::new();
    if !ax.reflexive.is_empty() {
        check(memory.grow(n * size_of::<bool>()))?;
        let mut marked = vec![false; n];
        for &r in &ax.reflexive {
            tick(1 + sup[r as usize].len())?;
            for &s in &sup[r as usize] {
                marked[s as usize] = true;
            }
        }
        tick(n)?;
        for (r, present) in marked.into_iter().enumerate() {
            if present {
                check(memory.push(&mut reflexive, r as Role))?;
            }
        }
        memory.free(n * size_of::<bool>());
    }
    let before_ranges = memory.mark();
    check(memory.grow(n * size_of::<Vec<Ex>>()))?;
    let mut direct_ranges: Vec<Vec<Ex>> = vec![Vec::new(); n];
    for &(r, c) in &ax.ranges {
        check(memory.push(&mut direct_ranges[r as usize], c))?;
    }
    let ranges_scratch = memory.mark() - before_ranges;
    check(memory.grow(n * size_of::<Option<Ex>>()))?;
    let mut range = vec![None; n];
    for r in 0..n {
        let mut cs = Vec::new();
        for &s in &sup[r] {
            tick(1)?;
            for &c in &direct_ranges[s as usize] {
                tick(1)?;
                check(memory.push(&mut cs, c))?;
            }
        }
        cs.sort_unstable();
        cs.dedup();
        cs.retain(|&c| c != TOP);
        if let Some(&first) = cs.first() {
            let mut acc = first;
            for &c in &cs[1..] {
                acc = it.conj(acc, c);
            }
            range[r] = Some(acc);
        }
        memory.free(cs.capacity() * size_of::<Ex>());
    }
    drop(direct_ranges);
    memory.free(ranges_scratch);
    let before_data = memory.mark();
    check(memory.grow(n * size_of::<Vec<u32>>()))?;
    let mut direct_data: Vec<Vec<u32>> = vec![Vec::new(); n];
    for &(r, v) in &ax.data_ranges {
        check(memory.push(&mut direct_data[r as usize], v))?;
    }
    let data_scratch = memory.mark() - before_data + n * size_of::<bool>();
    check(
        memory.grow(n * (size_of::<Option<u32>>() + size_of::<bool>() + size_of::<Vec<Role>>())),
    )?;
    let mut data_range = vec![None; n];
    let mut is_functional = vec![false; n];
    for &r in &ax.functional {
        is_functional[r as usize] = true;
    }
    let mut functional: Vec<Vec<Role>> = vec![Vec::new(); n];
    let mut any_functional = false;
    for r in 0..n {
        if !matches!(it.roles[r], RoleName::Data(_)) {
            continue;
        }
        tick(1 + sup[r].len())?;
        let mut acc: Option<DataVal> = None;
        for &s in &sup[r] {
            for &w in &direct_data[s as usize] {
                let v = &it.vals[w as usize];
                acc = Some(match acc {
                    None => v.clone(),
                    Some(a) => a.meet(v),
                });
            }
            if is_functional[s as usize] {
                check(memory.push(&mut functional[r], s))?;
                any_functional = true;
            }
        }
        if let Some(v) = acc {
            data_range[r] = Some(it.val(v));
            it.ranges.check_halt()?;
        }
    }
    drop((direct_data, is_functional));
    memory.free(data_scratch);
    // a role under the bottom property relates nothing
    check(memory.grow(n * size_of::<bool>()))?;
    let mut empty = vec![false; n];
    for bottom in [
        RoleName::Object(ObjectProperty::bottom()),
        RoleName::Data(DataProperty::bottom()),
    ] {
        if let Some(b) = it.role_id(&bottom) {
            for (r, ss) in sup.iter().enumerate() {
                if ss.binary_search(&b).is_ok() {
                    empty[r] = true;
                }
            }
        }
    }
    // with the Horn rules: the inverses, and the roles that clash with themselves, which
    // relate nothing
    let inv = if ax.horn.is_some() || ax.dl.is_some() {
        tick(n)?;
        check(memory.grow(n * size_of::<Role>()))?;
        super::horn::inverses(it)
    } else {
        Vec::new()
    };
    let clash = if let Some(h) = &ax.horn {
        let mut admit_mem = |b: usize, do_grow: bool| -> Result<(), Halt> {
            if b == 0 {
                return Ok(());
            }
            if do_grow {
                check(memory.grow(b))?;
            } else {
                memory.free(b);
            }
            Ok(())
        };
        let mut grow_mut = |b: usize| grow(b);
        let mut overflow_mut = || Halt::Memory(usize::MAX);
        let mut tick_mut = |w: usize| tick(w);
        RoleDisjointIndex::build(
            &h.clash,
            &sup,
            &inv,
            &mut admit_mem,
            &mut grow_mut,
            &mut overflow_mut,
            &mut tick_mut,
            assembly.is_some(),
        )?
    } else {
        RoleDisjointIndex::default()
    };
    let mut roles = Roles {
        sup,
        comp,
        right,
        left,
        reflexive,
        range,
        data_range,
        functional,
        any_functional,
        any_empty: false,
        empty,
        inv,
        clash,
        linear: Vec::new(),
    };
    if !roles.clash.is_empty() {
        for r in 0..n as Role {
            tick(1)?;
            if roles.clash.self_clashes(r) {
                roles.empty[r as usize] = true;
            }
        }
    }
    roles.any_empty = roles.empty.contains(&true);
    // the products of the chains read the empty roles
    tick(n)?;
    let mut admit_fin = |b: usize, do_grow: bool| -> Result<(), Halt> {
        if b == 0 {
            return Ok(());
        }
        if do_grow {
            check(memory.grow(b))?;
        } else {
            memory.free(b);
        }
        Ok(())
    };
    let mut overflow_fin = || Halt::Memory(usize::MAX);
    let mut tick_fin = |w: usize| tick(w);
    roles.finish_chains(&mut admit_fin, grow, &mut overflow_fin, &mut tick_fin)?;
    let mut guard = reservation.into_inner();
    if let Some(g) = &mut guard {
        let retained = roles.bytes_poll(&mut &tick)?;
        g.grow(retained.saturating_sub(g.bytes()))
            .map_err(dt_fires_halt)?;
        g.release(g.bytes().saturating_sub(retained));
    }
    Ok((roles, guard))
}

// Count real opaque ownership reads. K needs no such accounting and never calls record.
#[cfg(test)]
thread_local! {
    static A1_ACCOUNTING_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    // Last `(seen_init_cap, seen_final_cap, changed_init_cap, changed_final_cap)` observed
    // by `Index::changed_with_dt`'s negative-role comparison loop.
    static NEG_ROLE_SET_STATS: std::cell::Cell<Option<(usize, usize, usize, usize)>> =
        const { std::cell::Cell::new(None) };
    // `(compactions, entries_inspected)` recorded inside `dt_fires`'s compaction branch.
    static DT_FIRES_COMPACT_STATS: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((0, 0)) };
}
#[cfg(test)]
fn dt_fires_record_compaction(entries: usize) {
    DT_FIRES_COMPACT_STATS.with(|s| {
        let (count, inspected) = s.get();
        s.set((count + 1, inspected + entries));
    });
}
#[cfg(test)]
fn reset_dt_fires_compaction_stats() {
    DT_FIRES_COMPACT_STATS.with(|s| s.set((0, 0)));
}
#[cfg(test)]
fn dt_fires_compaction_stats() -> (usize, usize) {
    DT_FIRES_COMPACT_STATS.with(std::cell::Cell::get)
}
#[cfg(test)]
fn neg_role_set_record(
    seen_init: usize,
    seen_final: usize,
    changed_init: usize,
    changed_final: usize,
) {
    NEG_ROLE_SET_STATS.with(|s| s.set(Some((seen_init, seen_final, changed_init, changed_final))));
}
#[cfg(test)]
pub(super) fn reset_neg_role_set_stats() {
    NEG_ROLE_SET_STATS.with(|s| s.set(None));
}
#[cfg(test)]
pub(super) fn neg_role_set_stats() -> Option<(usize, usize, usize, usize)> {
    NEG_ROLE_SET_STATS.with(std::cell::Cell::get)
}
#[cfg(test)]
fn a1_record_accounting_visit() {
    A1_ACCOUNTING_VISITS.with(|n| n.set(n.get() + 1));
}
#[cfg(test)]
fn a1_reset_accounting_visits() {
    A1_ACCOUNTING_VISITS.with(|n| n.set(0));
}
#[cfg(test)]
fn a1_accounting_visits() -> usize {
    A1_ACCOUNTING_VISITS.with(std::cell::Cell::get)
}
#[cfg(test)]
#[path = "a1_regression_probes.rs"]
mod a1_regression_probes;
#[cfg(test)]
#[path = "a1_repair_accounting_tests.rs"]
mod a1_repair_accounting_tests;
#[cfg(test)]
mod minimal_roles_tests {
    use super::{Role, minimal_roles};

    /// `sup` from direct superroles, closed and sorted, each role with itself.
    fn closed(n: usize, direct: &[(Role, Role)]) -> Vec<Vec<Role>> {
        (0..n as Role)
            .map(|r| {
                let mut seen = vec![r];
                let mut i = 0;
                while i < seen.len() {
                    let x = seen[i];
                    for &(a, b) in direct {
                        if a == x && !seen.contains(&b) {
                            seen.push(b);
                        }
                    }
                    i += 1;
                }
                seen.sort_unstable();
                seen
            })
            .collect()
    }

    #[test]
    fn keeps_the_least_roles_and_the_first_of_equivalent_ones() {
        // 0 ⊑ 1, 2 ≡ 3 ≡ 5, 4 unrelated, 3 ⊑ 6
        let sup = closed(7, &[(0, 1), (2, 3), (3, 5), (5, 2), (3, 6)]);
        let none = |_| Ok::<(), ()>(());
        let mut v = vec![6, 5, 4, 3, 2, 1, 0, 3];
        minimal_roles(&mut v, |r| sup[r as usize].as_slice(), none).unwrap();
        assert_eq!(v, vec![0, 2, 4]);
        // the survivor of equivalent roles does not depend on the order given
        let mut v = vec![5, 3];
        minimal_roles(&mut v, |r| sup[r as usize].as_slice(), none).unwrap();
        assert_eq!(v, vec![3]);
    }

    #[test]
    fn many_unrelated_roles_take_linear_work() {
        let n = 200_000;
        let sup: Vec<Vec<Role>> = (0..n as Role).map(|r| vec![r]).collect();
        let mut v: Vec<Role> = (0..n as Role).rev().collect();
        let mut work = 0;
        minimal_roles(
            &mut v,
            |r| sup[r as usize].as_slice(),
            |w| {
                work += w;
                Ok::<(), ()>(())
            },
        )
        .unwrap();
        assert_eq!(v.len(), n);
        assert_eq!(work, 2 * n);
    }

    #[test]
    fn a_stop_ends_the_reduction_as_it_goes() {
        let n = 10_000;
        let sup: Vec<Vec<Role>> = (0..n as Role).map(|r| vec![r]).collect();
        let mut v: Vec<Role> = (0..n as Role).collect();
        let mut calls = 0;
        let r = minimal_roles(
            &mut v,
            |r| sup[r as usize].as_slice(),
            |_| {
                calls += 1;
                if calls == 3 { Err(()) } else { Ok(()) }
            },
        );
        assert_eq!(r, Err(()));
        assert_eq!(calls, 3);
    }

    #[test]
    fn dt_fires_reserves_sort_vector_through_build_budget() {
        use super::super::Limits;
        use super::super::dtcheck::{
            atoms::{DtKey, DtRun, Stop},
            comp::Comps,
            range::{Defs, Ranges as DtRanges},
        };
        use super::super::numeric::Budget;
        use super::{Builder, Ex, Halt, Interner, Node, RoleName, dt_fires};
        use crate::model::{AxiomKind, Class, ClassExpression, DataProperty, DataRange, Datatype};
        use crate::vocab;

        let n_atoms = 4000usize;
        let dp = DataProperty::new("urn:dt:p");
        let target_cls = Class::new("urn:dt:Target");
        let ax = AxiomKind::SubClassOf(
            ClassExpression::Class(target_cls.clone()),
            ClassExpression::DataAllValuesFrom(
                vec![dp.clone()],
                DataRange::Datatype(Datatype::new(vocab::XSD_INTEGER)),
            ),
        );
        let comps = Comps::of(&[&ax], &Defs::default(), &|| false).expect("checker comp");
        assert!(comps.checker(&dp));
        let mut it = Interner::new();
        let role = it.role(RoleName::Data(dp));
        let target = it.class(&target_cls);
        let mut b = Builder::default();
        let mut told_base: Vec<(Ex, Ex)> = Vec::with_capacity(n_atoms);
        for i in 0..n_atoms {
            let id = it.dt.id(DtKey {
                role,
                at_least: true,
                n: (i + 1) as u64,
                range: DtRanges::FULL,
            });
            let e = it.node(Node::DtAtom(id));
            b.dt_body.push(e);
            told_base.push((e, target));
        }
        let run = DtRun {
            comps,
            defs: Defs::default(),
            stop: Stop::default(),
            budget: None,
            stopped: None,
        };
        let expected_eligible_bytes = n_atoms * std::mem::size_of::<(Ex, u32)>();

        // 1. Uncapped run must charge `eligible` + live `refire` against `it.ranges.budget`,
        //    keep `refire` charged via its returned guard, and release scratch once dropped.
        let uncap = Budget::new(&Limits::default(), 0, None);
        it.ranges.begin(uncap.clone());
        let mut told = told_base.clone();
        let (refire, refire_guard) = dt_fires(&mut it, &run, &b, &mut told).expect("uncapped");
        assert_eq!(refire.table.len(), 1);
        assert_eq!(refire.get(&target).map(Vec::len), Some(1));
        assert!(
            uncap.peak() >= expected_eligible_bytes,
            "expected dt_fires peak {} >= eligible bytes {expected_eligible_bytes}",
            uncap.peak()
        );
        let refire1_bytes = refire.bytes();
        assert_eq!(
            refire_guard.as_ref().expect("live refire guard").bytes(),
            refire1_bytes,
            "carried refire guard must match exact final live backing"
        );
        assert_eq!(
            uncap.retained_storage().1,
            refire1_bytes,
            "live refire guard must keep exact refire bytes charged until consumed or dropped"
        );
        drop((refire, refire_guard));
        it.ranges.end();
        assert_eq!(uncap.retained_storage().1, 0, "scratch must be released");

        // Tight cap below `eligible` must refuse before allocating `eligible`.
        let tight = Budget::new(
            &Limits {
                max_memory: Some(expected_eligible_bytes - 1),
                ..Limits::default()
            },
            0,
            None,
        );
        it.ranges.begin(tight);
        let mut told = told_base;
        let err = dt_fires(&mut it, &run, &b, &mut told);
        it.ranges.end();
        assert!(
            matches!(err, Err(Halt::Memory(_))),
            "expected Halt::Memory under tight cap, got {:?}",
            err.err()
        );

        // 2. Overlapping `eligible` + multi-target `refire` growth must both be charged
        //    concurrently, and alternating duplicate components must stay bounded.
        let dp0 = DataProperty::new("urn:dt:p0");
        let dp1 = DataProperty::new("urn:dt:p1");
        let ax0 = AxiomKind::SubClassOf(
            ClassExpression::Class(Class::new("urn:dt:A0")),
            ClassExpression::DataAllValuesFrom(
                vec![dp0.clone()],
                DataRange::Datatype(Datatype::new(vocab::XSD_INTEGER)),
            ),
        );
        let ax1 = AxiomKind::SubClassOf(
            ClassExpression::Class(Class::new("urn:dt:A1")),
            ClassExpression::DataAllValuesFrom(
                vec![dp1.clone()],
                DataRange::Datatype(Datatype::new(vocab::XSD_INTEGER)),
            ),
        );
        let comps2 = Comps::of(&[&ax0, &ax1], &Defs::default(), &|| false).expect("2 comps");
        let c0 = comps2.component(&dp0).expect("comp 0");
        let c1 = comps2.component(&dp1).expect("comp 1");
        assert_ne!(c0, c1);
        let mut it2 = Interner::new();
        let r0 = it2.role(RoleName::Data(dp0));
        let r1 = it2.role(RoleName::Data(dp1));
        let alt = it2.class(&Class::new("urn:dt:Alt"));
        let m = 1000usize;
        let mut b2 = Builder::default();
        let mut told2_base: Vec<(Ex, Ex)> = Vec::with_capacity(m * 2);
        for i in 0..m {
            let role = if i % 2 == 0 { r0 } else { r1 };
            let id = it2.dt.id(DtKey {
                role,
                at_least: true,
                n: (i + 1) as u64,
                range: DtRanges::FULL,
            });
            let e = it2.node(Node::DtAtom(id));
            let t = it2.class(&Class::new(format!("urn:dt:T{i}")));
            b2.dt_body.push(e);
            told2_base.push((e, t));
            told2_base.push((e, alt));
        }
        let run2 = DtRun {
            comps: comps2,
            defs: Defs::default(),
            stop: Stop::default(),
            budget: None,
            stopped: None,
        };
        let eligible2_bytes = m * std::mem::size_of::<(Ex, u32)>();

        let uncap2 = Budget::new(&Limits::default(), 0, None);
        it2.ranges.begin(uncap2.clone());
        let mut told2 = told2_base.clone();
        let (refire2, guard2) = dt_fires(&mut it2, &run2, &b2, &mut told2).expect("uncapped 2");
        assert_eq!(refire2.table.len(), m + 1);
        let alt_comps = refire2.get(&alt).expect("alt refire");
        let mut expected_alt = vec![c0, c1];
        expected_alt.sort_unstable();
        assert_eq!(alt_comps.as_slice(), expected_alt.as_slice());
        assert!(
            alt_comps.capacity() <= 4,
            "alternating duplicates must not bloat component vec capacity, got {}",
            alt_comps.capacity()
        );
        let refire2_bytes = refire2.bytes();
        assert_eq!(
            guard2.as_ref().expect("live refire2 guard").bytes(),
            refire2_bytes,
            "carried refire2 guard must release superseded map rehashes and match final backing"
        );
        assert_eq!(uncap2.retained_storage().1, refire2_bytes);
        assert!(
            uncap2.peak() >= eligible2_bytes + refire2_bytes,
            "peak {} must cover overlapping eligible ({eligible2_bytes}) + refire ({refire2_bytes})",
            uncap2.peak()
        );
        drop((refire2, guard2));
        it2.ranges.end();
        assert_eq!(uncap2.retained_storage().1, 0);

        // A cap at the true live peak must succeed (cumulative historical rehash charges would
        // exceed it and spuriously fail).
        let exact2 = Budget::new(
            &Limits {
                max_memory: Some(uncap2.peak()),
                ..Limits::default()
            },
            0,
            None,
        );
        it2.ranges.begin(exact2);
        let mut told2 = told2_base.clone();
        let (refire2_exact, guard2_exact) =
            dt_fires(&mut it2, &run2, &b2, &mut told2).expect("live-peak cap must succeed");
        assert_eq!(guard2_exact.as_ref().expect("guard").bytes(), refire2_bytes);
        drop((refire2_exact, guard2_exact));
        it2.ranges.end();

        // Cap strictly above `eligible2_bytes` (which would pass an `items`-only guard) must
        // refuse while `refire` grows alongside live `eligible`.
        let tight2 = Budget::new(
            &Limits {
                max_memory: Some(eligible2_bytes + 1),
                ..Limits::default()
            },
            0,
            None,
        );
        it2.ranges.begin(tight2);
        let mut told2 = told2_base;
        let err2 = dt_fires(&mut it2, &run2, &b2, &mut told2);
        it2.ranges.end();
        assert!(
            matches!(err2, Err(Halt::Memory(_))),
            "expected Halt::Memory when refire overlaps live eligible, got {:?}",
            err2.err()
        );
    }

    #[test]
    fn dt_fires_near_full_compaction_avoids_quadratic_resorting() {
        use super::super::dtcheck::{
            atoms::{DtKey, DtRun, Stop},
            comp::Comps,
            range::{Defs, Ranges as DtRanges},
        };
        use super::{
            Builder, Ex, Interner, Node, RoleName, dt_fires, dt_fires_compaction_stats,
            reset_dt_fires_compaction_stats,
        };
        use crate::model::{AxiomKind, Class, ClassExpression, DataProperty, DataRange, Datatype};
        use crate::vocab;

        let k = 128usize;
        let tail = 1000usize;
        let props: Vec<DataProperty> = (0..k)
            .map(|i| DataProperty::new(format!("urn:dt:nf_p{i}")))
            .collect();
        let axioms: Vec<AxiomKind> = props
            .iter()
            .enumerate()
            .map(|(i, dp)| {
                AxiomKind::SubClassOf(
                    ClassExpression::Class(Class::new(format!("urn:dt:NF_A{i}"))),
                    ClassExpression::DataAllValuesFrom(
                        vec![dp.clone()],
                        DataRange::Datatype(Datatype::new(vocab::XSD_INTEGER)),
                    ),
                )
            })
            .collect();
        let refs: Vec<&AxiomKind> = axioms.iter().collect();
        let comps = Comps::of(&refs, &Defs::default(), &|| false).expect("k comps");

        // Cover both `K - 1` (near-full at capacity K) and `K` (full at capacity K) distinct
        // components followed by a long alternating duplicate tail over the first two components.
        for distinct in [k - 1, k] {
            let mut it = Interner::new();
            let mut role_comps: Vec<(Role, u32)> = props
                .iter()
                .map(|dp| {
                    let c = comps.component(dp).expect("checker comp");
                    (it.role(RoleName::Data(dp.clone())), c)
                })
                .collect();
            role_comps.sort_unstable_by_key(|&(_, c)| c);
            let target = it.class(&Class::new("urn:dt:NFTarget"));
            let mut b = Builder::default();
            let mut told: Vec<(Ex, Ex)> = Vec::with_capacity(distinct + tail);
            for (idx, &(role, _)) in role_comps.iter().take(distinct).enumerate() {
                let id = it.dt.id(DtKey {
                    role,
                    at_least: true,
                    n: (idx + 1) as u64,
                    range: DtRanges::FULL,
                });
                let e = it.node(Node::DtAtom(id));
                b.dt_body.push(e);
                told.push((e, target));
            }
            let r0 = role_comps[0].0;
            let r1 = role_comps[1].0;
            for j in 0..tail {
                let role = if j % 2 == 0 { r0 } else { r1 };
                let id = it.dt.id(DtKey {
                    role,
                    at_least: true,
                    n: (distinct + j + 1) as u64,
                    range: DtRanges::FULL,
                });
                let e = it.node(Node::DtAtom(id));
                b.dt_body.push(e);
                told.push((e, target));
            }
            let run = DtRun {
                comps: comps.clone(),
                defs: Defs::default(),
                stop: Stop::default(),
                budget: None,
                stopped: None,
            };
            reset_dt_fires_compaction_stats();
            let (refire, _guard) = dt_fires(&mut it, &run, &b, &mut told).expect("dt_fires");
            let (compactions, inspected) = dt_fires_compaction_stats();
            let cs = refire.get(&target).expect("target refire");
            let expected: Vec<u32> = role_comps.iter().take(distinct).map(|&(_, c)| c).collect();
            assert_eq!(cs.as_slice(), expected.as_slice());
            assert!(
                cs.capacity() <= 2 * k,
                "distinct={distinct}: capacity {} must stay bounded within 2*K ({})",
                cs.capacity(),
                2 * k
            );
            assert!(
                compactions <= 20,
                "distinct={distinct}: expected O(T/K) compactions (<= 20), got {compactions}"
            );
            assert!(
                inspected <= 4 * (distinct + tail),
                "distinct={distinct}: expected linear inspected entries (<= {}), got {inspected}",
                4 * (distinct + tail)
            );
        }
    }

    #[test]
    fn dt_fires_releases_superseded_vector_growth_charges() {
        use super::super::Limits;
        use super::super::dtcheck::{
            atoms::{DtKey, DtRun, Stop},
            comp::Comps,
            range::{Defs, Ranges as DtRanges},
        };
        use super::super::numeric::Budget;
        use super::{Builder, Ex, Halt, Interner, Node, RoleName, dt_fires};
        use crate::model::{AxiomKind, Class, ClassExpression, DataProperty, DataRange, Datatype};
        use crate::vocab;

        // 1,024 distinct components targeting one class grows the component vector from
        // 4 -> 8 -> ... -> 1,024. The live old+new overlap peak is 512 + 1,024 = 1,536 entries,
        // while cumulative historical growth would charge 2,044 entries.
        let k = 1024usize;
        let props: Vec<DataProperty> = (0..k)
            .map(|i| DataProperty::new(format!("urn:dt:vg_p{i}")))
            .collect();
        let axioms: Vec<AxiomKind> = props
            .iter()
            .enumerate()
            .map(|(i, dp)| {
                AxiomKind::SubClassOf(
                    ClassExpression::Class(Class::new(format!("urn:dt:VG_A{i}"))),
                    ClassExpression::DataAllValuesFrom(
                        vec![dp.clone()],
                        DataRange::Datatype(Datatype::new(vocab::XSD_INTEGER)),
                    ),
                )
            })
            .collect();
        let refs: Vec<&AxiomKind> = axioms.iter().collect();
        let comps = Comps::of(&refs, &Defs::default(), &|| false).expect("1024 comps");
        let mut it = Interner::new();
        let target = it.class(&Class::new("urn:dt:VGTarget"));
        let mut b = Builder::default();
        let mut told_base: Vec<(Ex, Ex)> = Vec::with_capacity(k);
        for (i, dp) in props.iter().enumerate() {
            let role = it.role(RoleName::Data(dp.clone()));
            let id = it.dt.id(DtKey {
                role,
                at_least: true,
                n: (i + 1) as u64,
                range: DtRanges::FULL,
            });
            let e = it.node(Node::DtAtom(id));
            b.dt_body.push(e);
            told_base.push((e, target));
        }
        let run = DtRun {
            comps,
            defs: Defs::default(),
            stop: Stop::default(),
            budget: None,
            stopped: None,
        };
        let eligible_bytes = k * std::mem::size_of::<(Ex, u32)>();

        let uncap = Budget::new(&Limits::default(), 0, None);
        it.ranges.begin(uncap.clone());
        let mut told = told_base.clone();
        let (refire, guard) = dt_fires(&mut it, &run, &b, &mut told).expect("uncapped");
        let cs = refire.get(&target).expect("target refire");
        assert_eq!(cs.len(), k);
        assert_eq!(cs.capacity(), k);
        let map_bytes = refire.table_bytes();
        let final_refire_bytes = map_bytes + k * std::mem::size_of::<u32>();
        assert_eq!(
            guard.as_ref().expect("guard").bytes(),
            final_refire_bytes,
            "carried refire guard must match live final backing"
        );
        assert_eq!(uncap.retained_storage().1, final_refire_bytes);
        let expected_live_peak =
            eligible_bytes + map_bytes + (k / 2 + k) * std::mem::size_of::<u32>();
        let cumulative_peak = eligible_bytes + map_bytes + (2 * k - 4) * std::mem::size_of::<u32>();
        assert!(expected_live_peak < cumulative_peak);
        assert_eq!(
            uncap.peak(),
            expected_live_peak,
            "peak must cover eligible + map + 512..1024 overlap without accumulating prior backings"
        );
        drop((refire, guard));
        it.ranges.end();
        assert_eq!(uncap.retained_storage().1, 0);

        // Cap at the true live peak succeeds (would fail under cumulative growth accounting).
        let live_cap = Budget::new(
            &Limits {
                max_memory: Some(expected_live_peak),
                ..Limits::default()
            },
            0,
            None,
        );
        it.ranges.begin(live_cap);
        let mut told = told_base.clone();
        let (refire_ok, guard_ok) =
            dt_fires(&mut it, &run, &b, &mut told).expect("live-peak cap must succeed");
        assert_eq!(
            guard_ok.as_ref().expect("guard").bytes(),
            final_refire_bytes
        );
        drop((refire_ok, guard_ok));
        it.ranges.end();

        // Cap one byte below the 512 + 1,024 overlap peak must still refuse.
        let under_cap = Budget::new(
            &Limits {
                max_memory: Some(expected_live_peak - 1),
                ..Limits::default()
            },
            0,
            None,
        );
        it.ranges.begin(under_cap);
        let mut told = told_base;
        let err = dt_fires(&mut it, &run, &b, &mut told);
        it.ranges.end();
        assert!(
            matches!(err, Err(Halt::Memory(_))),
            "expected Halt::Memory one byte below live overlap peak, got {:?}",
            err.err()
        );
    }

    #[test]
    fn dt_fires_single_target_fits_under_prior_peak() {
        dt_fires_at_prior_peak(&[1], &[], 4, 4);
    }

    #[test]
    fn dt_fires_reversed_growth_fits_under_prior_peak() {
        // A and B grew on their duplicate edges, in that order. Growing on the
        // fresh components instead would reverse the order and need 512 slots.
        // Replay uses the prior growth order, which peaks at 448.
        dt_fires_at_prior_peak(&[128, 64], &[(1, 64), (0, 128)], 448, 384);
    }

    #[test]
    fn dt_fires_retained_vectors_fit_under_prior_index_peak() {
        use super::super::Limits;
        use super::super::dtcheck::{
            atoms::{DtKey, DtRun, Stop},
            comp::Comps,
            range::{Defs, Ranges as DtRanges},
        };
        use super::super::numeric::Budget;
        use super::{Axioms, Halt, Index, Interner, Node, RoleName};
        use crate::model::{AxiomKind, Class, ClassExpression, DataProperty, DataRange, Datatype};
        use crate::vocab;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let class = Class::new("urn:dt:RefireIndexTarget");
        let mut props: Vec<_> = (0..8)
            .map(|i| DataProperty::new(format!("urn:dt:RefireIndexP{i}")))
            .collect();
        let axioms: Vec<_> = props
            .iter()
            .map(|dp| {
                AxiomKind::SubClassOf(
                    ClassExpression::Class(class.clone()),
                    ClassExpression::DataAllValuesFrom(
                        vec![dp.clone()],
                        DataRange::Datatype(Datatype::new(vocab::XSD_INTEGER)),
                    ),
                )
            })
            .collect();
        let comps = Comps::of(
            &axioms.iter().collect::<Vec<_>>(),
            &Defs::default(),
            &|| false,
        )
        .expect("checker components");
        props.sort_unstable_by_key(|dp| comps.component(dp).expect("component"));
        let sequence = [0, 1, 2, 3, 0, 1, 0, 1, 4, 0, 5, 6, 7];
        let build = |group_duplicates, limits: &Limits| {
            let mut it = Interner::new();
            let target = it.class(&class);
            let roles: Vec<_> = props
                .iter()
                .map(|dp| it.role(RoleName::Data(dp.clone())))
                .collect();
            let mut edges: Vec<_> = sequence
                .iter()
                .enumerate()
                .map(|(i, &comp)| {
                    let id = it.dt.id(DtKey {
                        role: roles[comp],
                        at_least: true,
                        n: (i + 1) as u64,
                        range: DtRanges::FULL,
                    });
                    (comp, (it.node(Node::DtAtom(id)), target))
                })
                .collect();
            if group_duplicates {
                // Adjacent duplicates are skipped in both growth orders. The eight
                // distinct components then finish at capacity eight in both scans.
                edges.sort_unstable_by_key(|&(comp, _)| comp);
            }
            let ax = Axioms {
                subs: edges.into_iter().map(|(_, edge)| edge).collect(),
                ..Axioms::default()
            };
            it.dt_run = Some(Box::new(DtRun {
                comps: comps.clone(),
                defs: Defs::default(),
                stop: Stop::default(),
                budget: None,
                stopped: None,
            }));
            let budget = Budget::new(limits, 0, None);
            it.ranges.begin(budget.clone());
            let result = Index::build(&ax, &mut it, None, &|| false);
            it.ranges.end();
            assert_eq!(budget.retained_storage().1, 0);
            result.map(|ix| {
                let told = ix.told_of(ix.head(target));
                assert_eq!(told.len(), 1);
                assert_eq!(it.nodes[told[0] as usize], Node::DtFire(target));
                let dt = ix.dt.expect("datatype index");
                assert_eq!(dt.refire_of(target), Some(&[0, 1, 2, 3, 4, 5, 6, 7][..]));
                (budget.peak(), dt.bytes())
            })
        };
        let (cap, retained) = build(true, &Limits::default()).expect("grouped control");
        let capped = |limit| Limits {
            max_memory: Some(limit),
            ..Limits::default()
        };
        assert!(matches!(
            build(false, &capped(cap - 1)),
            Err(Halt::Memory(_))
        ));
        assert_eq!(
            build(false, &capped(cap)).expect("prior index peak must fit"),
            (cap, retained)
        );
        let paid = Arc::new(AtomicUsize::new(0));
        let pool = paid.clone();
        let pooled = Limits {
            charge: Some(Arc::new(move |more| {
                pool.try_update(Ordering::Relaxed, Ordering::Relaxed, |paid| {
                    paid.checked_add(more).filter(|&total| total <= cap)
                })
                .is_ok()
            })),
            ..Limits::default()
        };
        assert_eq!(
            build(false, &pooled).expect("prior index pool peak must fit"),
            (cap, retained)
        );
        assert_eq!(paid.load(Ordering::Relaxed), cap);
    }

    fn dt_fires_at_prior_peak(
        distinct: &[usize],
        appends: &[(usize, usize)],
        peak_slots: usize,
        retained_slots: usize,
    ) {
        use super::super::Limits;
        use super::super::dtcheck::{
            atoms::{DtKey, DtRun, Stop},
            comp::Comps,
            range::{Defs, Ranges as DtRanges, map_buckets_for},
        };
        use super::super::numeric::Budget;
        use super::{Builder, Ex, Halt, Interner, Node, RoleName, dt_fires};
        use crate::model::{AxiomKind, Class, ClassExpression, DataProperty, DataRange, Datatype};
        use crate::vocab;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let n_props = distinct[0] + usize::from(!appends.is_empty());
        let props: Vec<_> = (0..n_props)
            .map(|i| DataProperty::new(format!("urn:dt:PriorCapP{i}")))
            .collect();
        let axioms: Vec<_> = props
            .iter()
            .map(|dp| {
                AxiomKind::SubClassOf(
                    ClassExpression::Class(Class::new("urn:dt:PriorCapBody")),
                    ClassExpression::DataAllValuesFrom(
                        vec![dp.clone()],
                        DataRange::Datatype(Datatype::new(vocab::XSD_INTEGER)),
                    ),
                )
            })
            .collect();
        let refs: Vec<_> = axioms.iter().collect();
        let run = DtRun {
            comps: Comps::of(&refs, &Defs::default(), &|| false).expect("checker components"),
            defs: Defs::default(),
            stop: Stop::default(),
            budget: None,
            stopped: None,
        };
        let mut it = Interner::new();
        let targets: Vec<_> = (0..distinct.len())
            .map(|i| it.class(&Class::new(format!("urn:dt:PriorCapT{i}"))))
            .collect();
        let mut b = Builder::default();
        let mut atoms: Vec<_> = props
            .iter()
            .map(|dp| {
                let role = it.role(RoleName::Data(dp.clone()));
                let id = it.dt.id(DtKey {
                    role,
                    at_least: true,
                    n: 1,
                    range: DtRanges::FULL,
                });
                (
                    run.comps.component(dp).expect("component"),
                    role,
                    it.node(Node::DtAtom(id)),
                )
            })
            .collect();
        atoms.sort_unstable();
        b.dt_body.extend(atoms.iter().map(|&(_, _, atom)| atom));
        let mut told = Vec::new();
        for (&target, &n) in targets.iter().zip(distinct) {
            told.extend(atoms[..n].iter().map(|&(_, _, atom)| (atom, target)));
        }
        if !appends.is_empty() {
            let duplicate = it.dt.id(DtKey {
                role: atoms[0].1,
                at_least: true,
                n: 2,
                range: DtRanges::FULL,
            });
            let duplicate = it.node(Node::DtAtom(duplicate));
            b.dt_body.push(duplicate);
            told.extend(targets.iter().map(|&target| (duplicate, target)));
            b.told
                .extend(appends.iter().map(|&(t, c)| (atoms[c].2, targets[t])));
        }
        let eligible_bytes = b.dt_body.len() * std::mem::size_of::<(Ex, u32)>();
        let map_bytes =
            map_buckets_for(targets.len()) * (std::mem::size_of::<(Ex, Vec<u32>)>() + 1) + 16;
        let cap = eligible_bytes + map_bytes + peak_slots * std::mem::size_of::<u32>();
        let retained = map_bytes + retained_slots * std::mem::size_of::<u32>();
        let n_told = told.len();
        let pooled_bytes = Arc::new(AtomicUsize::new(0));
        let pooled = pooled_bytes.clone();
        let pool_limit = Limits {
            charge: Some(Arc::new(move |more| {
                pooled
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |paid| {
                        paid.checked_add(more).filter(|&total| total <= cap)
                    })
                    .is_ok()
            })),
            ..Limits::default()
        };
        let capped = |limit| Limits {
            max_memory: Some(limit),
            ..Limits::default()
        };
        for limits in [capped(cap - 1), capped(cap), pool_limit] {
            let n_nodes = it.nodes.len();
            let budget = Budget::new(&limits, 0, None);
            it.ranges.begin(budget.clone());
            let result = dt_fires(&mut it, &run, &b, &mut told);
            if limits.max_memory == Some(cap - 1) {
                assert!(matches!(result, Err(Halt::Memory(_))));
                assert_eq!(it.nodes.len(), n_nodes);
                assert_eq!(told.len(), n_told);
            } else {
                let (refire, guard) = result.expect("prior peak must fit");
                assert_eq!(budget.peak(), cap);
                assert_eq!(budget.retained_storage().1, retained);
                assert_eq!(guard.as_ref().expect("refire guard").bytes(), retained);
                let markers = &told[n_told..];
                assert_eq!(markers.len(), targets.len());
                for ((&target, &n), &(from, to)) in targets.iter().zip(distinct).zip(markers) {
                    let cs = refire.get(&target).expect("target refire");
                    let len = n + usize::from(!appends.is_empty());
                    assert!(
                        cs.iter()
                            .copied()
                            .eq(atoms[..len].iter().map(|&(c, _, _)| c))
                    );
                    assert_eq!(cs.capacity(), (2 * n).max(4));
                    assert_eq!(
                        (from, it.nodes[to as usize]),
                        (target, Node::DtFire(target))
                    );
                }
            }
            it.ranges.end();
            assert_eq!(budget.retained_storage().1, 0);
            told.truncate(n_told);
        }
        assert_eq!(pooled_bytes.load(Ordering::Relaxed), cap);
    }

    #[test]
    fn dt_fires_two_full_targets_fit_under_prior_peak() {
        use super::super::Limits;
        use super::super::dtcheck::{
            atoms::{DtKey, DtRun, Stop},
            comp::Comps,
            range::{Defs, Ranges as DtRanges, map_buckets_for},
        };
        use super::super::numeric::Budget;
        use super::{Builder, Ex, Interner, Node, RoleName, dt_fires};
        use crate::model::{AxiomKind, Class, ClassExpression, DataProperty, DataRange, Datatype};
        use crate::vocab;

        let props: Vec<_> = (0..4)
            .map(|i| DataProperty::new(format!("urn:dt:cap_p{i}")))
            .collect();
        let axioms: Vec<_> = props
            .iter()
            .map(|dp| {
                AxiomKind::SubClassOf(
                    ClassExpression::Class(Class::new("urn:dt:CapBody")),
                    ClassExpression::DataAllValuesFrom(
                        vec![dp.clone()],
                        DataRange::Datatype(Datatype::new(vocab::XSD_INTEGER)),
                    ),
                )
            })
            .collect();
        let refs: Vec<_> = axioms.iter().collect();
        let run = DtRun {
            comps: Comps::of(&refs, &Defs::default(), &|| false).expect("checker components"),
            defs: Defs::default(),
            stop: Stop::default(),
            budget: None,
            stopped: None,
        };
        let mut it = Interner::new();
        let targets = [
            it.class(&Class::new("urn:dt:CapA")),
            it.class(&Class::new("urn:dt:CapB")),
        ];
        let mut b = Builder::default();
        let mut told = Vec::new();
        // The fifth atom repeats the first component with a distinct cardinality.
        for (i, dp) in props.iter().chain(&props[..1]).enumerate() {
            let role = it.role(RoleName::Data(dp.clone()));
            let id = it.dt.id(DtKey {
                role,
                at_least: true,
                n: (i + 1) as u64,
                range: DtRanges::FULL,
            });
            let e = it.node(Node::DtAtom(id));
            b.dt_body.push(e);
            told.extend(targets.map(|t| (e, t)));
        }
        let eligible_bytes = b.dt_body.len() * std::mem::size_of::<(Ex, u32)>();
        let map_bytes =
            map_buckets_for(targets.len()) * (std::mem::size_of::<(Ex, Vec<u32>)>() + 1) + 16;
        // The prior implementation grew both vectors. The second growth admitted a new
        // capacity-8 vector while the first capacity-8 and second capacity-4 were live.
        let cap = eligible_bytes + map_bytes + (8 + 4 + 8) * std::mem::size_of::<u32>();
        let budget = Budget::new(
            &Limits {
                max_memory: Some(cap),
                ..Limits::default()
            },
            0,
            None,
        );
        it.ranges.begin(budget.clone());
        let n_told = told.len();
        let (refire, guard) = dt_fires(&mut it, &run, &b, &mut told).expect("prior peak must fit");
        let mut expected: Vec<_> = props
            .iter()
            .map(|dp| run.comps.component(dp).expect("component"))
            .collect();
        expected.sort_unstable();
        for t in targets {
            assert_eq!(refire.get(&t).expect("target refire"), &expected);
        }
        let markers = &told[n_told..];
        assert_eq!(markers.len(), targets.len());
        for (&(from, to), target) in markers.iter().zip(targets) {
            assert_eq!(from, target);
            assert_eq!(it.nodes[to as usize], Node::DtFire(target));
        }
        let refire_bytes = refire.table_bytes() + 8 * std::mem::size_of::<u32>();
        assert_eq!(budget.peak(), eligible_bytes + refire_bytes);
        assert_eq!(budget.retained_storage().1, refire_bytes);
        drop((refire, guard));
        it.ranges.end();
        assert_eq!(budget.retained_storage().1, 0);
    }

    #[test]
    fn dt_fires_full_duplicate_tail_does_not_grow_or_exceed_cap() {
        use super::super::Limits;
        use super::super::dtcheck::{
            atoms::{DtKey, DtRun, Stop},
            comp::Comps,
            range::{Defs, Ranges as DtRanges, map_buckets_for},
        };
        use super::super::numeric::Budget;
        use super::{
            Builder, Ex, Halt, Interner, Node, RoleName, dt_fires, dt_fires_compaction_stats,
            reset_dt_fires_compaction_stats,
        };
        use crate::model::{AxiomKind, Class, ClassExpression, DataProperty, DataRange, Datatype};
        use crate::vocab;

        // 1. Feed one target 1,024 distinct components in order (filling capacity 1,024),
        //    followed by a 1,000-edge alternating duplicate tail starting with component 0.
        //    The duplicate tail must not double capacity to 2,048, must not raise the
        //    512 + 1,024 overlap peak, must fit under the live-overlap cap, and must avoid
        //    quadratic re-compaction.
        let k = 1024usize;
        let tail = 1000usize;
        let props: Vec<DataProperty> = (0..k)
            .map(|i| DataProperty::new(format!("urn:dt:dup_p{i}")))
            .collect();
        let axioms: Vec<AxiomKind> = props
            .iter()
            .enumerate()
            .map(|(i, dp)| {
                AxiomKind::SubClassOf(
                    ClassExpression::Class(Class::new(format!("urn:dt:DUP_A{i}"))),
                    ClassExpression::DataAllValuesFrom(
                        vec![dp.clone()],
                        DataRange::Datatype(Datatype::new(vocab::XSD_INTEGER)),
                    ),
                )
            })
            .collect();
        let refs: Vec<&AxiomKind> = axioms.iter().collect();
        let comps = Comps::of(&refs, &Defs::default(), &|| false).expect("1024 comps");
        let mut it = Interner::new();
        let mut role_comps: Vec<(Role, u32)> = props
            .iter()
            .map(|dp| {
                let c = comps.component(dp).expect("checker comp");
                (it.role(RoleName::Data(dp.clone())), c)
            })
            .collect();
        role_comps.sort_unstable_by_key(|&(_, c)| c);
        let target = it.class(&Class::new("urn:dt:DupTarget"));
        let mut b = Builder::default();
        let mut atoms = Vec::with_capacity(k);
        let mut told_base: Vec<(Ex, Ex)> = Vec::with_capacity(k + tail);
        for (idx, &(role, _)) in role_comps.iter().enumerate() {
            let id = it.dt.id(DtKey {
                role,
                at_least: true,
                n: (idx + 1) as u64,
                range: DtRanges::FULL,
            });
            let e = it.node(Node::DtAtom(id));
            b.dt_body.push(e);
            atoms.push(e);
            told_base.push((e, target));
        }
        for j in 0..tail {
            told_base.push((atoms[j % 2], target));
        }
        let run = DtRun {
            comps,
            defs: Defs::default(),
            stop: Stop::default(),
            budget: None,
            stopped: None,
        };
        let expected: Vec<u32> = role_comps.iter().map(|&(_, c)| c).collect();
        let eligible_bytes = k * std::mem::size_of::<(Ex, u32)>();

        let uncap = Budget::new(&Limits::default(), 0, None);
        it.ranges.begin(uncap.clone());
        let mut told = told_base.clone();
        reset_dt_fires_compaction_stats();
        let (refire, guard) = dt_fires(&mut it, &run, &b, &mut told).expect("uncapped");
        let (compactions, inspected) = dt_fires_compaction_stats();
        let cs = refire.get(&target).expect("target refire");
        assert_eq!(cs.as_slice(), expected.as_slice());
        assert_eq!(
            cs.capacity(),
            k,
            "duplicate-only tail on full vec must preserve capacity {k}, got {}",
            cs.capacity()
        );
        let map_bytes = refire.table_bytes();
        let final_refire_bytes = map_bytes + k * std::mem::size_of::<u32>();
        assert_eq!(
            guard.as_ref().expect("guard").bytes(),
            final_refire_bytes,
            "carried refire guard must match un-doubled live backing"
        );
        assert_eq!(uncap.retained_storage().1, final_refire_bytes);
        let expected_live_peak =
            eligible_bytes + map_bytes + (k / 2 + k) * std::mem::size_of::<u32>();
        assert_eq!(
            uncap.peak(),
            expected_live_peak,
            "duplicate tail must not trigger a 1024 + 2048 growth overlap peak"
        );
        assert!(
            compactions <= 20,
            "expected bounded compactions (<= 20), got {compactions}"
        );
        assert!(
            inspected <= 4 * (k + tail),
            "expected linear inspected entries (<= {}), got {inspected}",
            4 * (k + tail)
        );
        drop((refire, guard));
        it.ranges.end();
        assert_eq!(uncap.retained_storage().1, 0);

        // Must succeed at the exact 512 + 1,024 live-overlap cap (strictly below both
        // cumulative historical charges and a spurious 1,024 + 2,048 duplicate-triggered growth).
        let live_cap = Budget::new(
            &Limits {
                max_memory: Some(expected_live_peak),
                ..Limits::default()
            },
            0,
            None,
        );
        it.ranges.begin(live_cap);
        let mut told = told_base.clone();
        let (refire_ok, guard_ok) =
            dt_fires(&mut it, &run, &b, &mut told).expect("live-peak cap must succeed");
        let cs_ok = refire_ok.get(&target).expect("target refire");
        assert_eq!(cs_ok.capacity(), k);
        assert_eq!(
            guard_ok.as_ref().expect("guard").bytes(),
            final_refire_bytes
        );
        drop((refire_ok, guard_ok));
        it.ranges.end();

        // One byte below the true 512 + 1,024 overlap peak must still refuse.
        let under_cap = Budget::new(
            &Limits {
                max_memory: Some(expected_live_peak - 1),
                ..Limits::default()
            },
            0,
            None,
        );
        it.ranges.begin(under_cap);
        let mut told = told_base;
        let err = dt_fires(&mut it, &run, &b, &mut told);
        it.ranges.end();
        assert!(
            matches!(err, Err(Halt::Memory(_))),
            "expected Halt::Memory one byte below live overlap peak, got {:?}",
            err.err()
        );

        // 2. Exercise both full targets at the prior peak for real growth. A second new
        //    component on t0 also checks that its first append cleared sorted mode.
        let m = 128usize;
        let mut it2 = Interner::new();
        let t0 = it2.class(&Class::new("urn:dt:MultiDupT0"));
        let t1 = it2.class(&Class::new("urn:dt:MultiDupT1"));
        let mut b2 = Builder::default();
        let mut atoms2 = Vec::with_capacity(m + 2);
        for (idx, dp) in props.iter().take(m + 2).enumerate() {
            let role = it2.role(RoleName::Data(dp.clone()));
            let id = it2.dt.id(DtKey {
                role,
                at_least: true,
                n: (idx + 1) as u64,
                range: DtRanges::FULL,
            });
            let e = it2.node(Node::DtAtom(id));
            b2.dt_body.push(e);
            atoms2.push((e, run.comps.component(dp).expect("comp")));
        }
        atoms2.sort_unstable_by_key(|&(_, c)| c);
        let mut told2 = Vec::new();
        for &(e, _) in atoms2.iter().take(m) {
            told2.push((e, t0));
            told2.push((e, t1));
        }
        // Interleaved alternating duplicates across both full targets.
        for j in 0..500usize {
            let e = atoms2[j % 2].0;
            told2.push((e, t0));
            told2.push((e, t1));
        }
        // Append the two new components in descending order on t0.
        told2.push((atoms2[m + 1].0, t0));
        told2.push((atoms2[m].0, t0));
        told2.push((atoms2[m].0, t1));
        for j in 0..500usize {
            let e = atoms2[j % 2].0;
            told2.push((e, t0));
            told2.push((e, t1));
        }
        let eligible2_bytes = b2.dt_body.len() * std::mem::size_of::<(Ex, u32)>();
        let map2_bytes = map_buckets_for(2) * (std::mem::size_of::<(Ex, Vec<u32>)>() + 1) + 16;
        let peak2 = eligible2_bytes + map2_bytes + 5 * m * std::mem::size_of::<u32>();
        let cap2 = Budget::new(
            &Limits {
                max_memory: Some(peak2),
                ..Limits::default()
            },
            0,
            None,
        );
        it2.ranges.begin(cap2.clone());
        reset_dt_fires_compaction_stats();
        let total_edges = told2.len();
        let (refire2, guard2) = dt_fires(&mut it2, &run, &b2, &mut told2).expect("multi-target");
        let (compactions2, inspected2) = dt_fires_compaction_stats();
        let cs0 = refire2.get(&t0).expect("t0 refire");
        let cs1 = refire2.get(&t1).expect("t1 refire");
        let expected0: Vec<u32> = atoms2.iter().map(|&(_, c)| c).collect();
        let expected1: Vec<u32> = atoms2.iter().take(m + 1).map(|&(_, c)| c).collect();
        assert_eq!(cs0.as_slice(), expected0.as_slice());
        assert_eq!(cs1.as_slice(), expected1.as_slice());
        assert_eq!(cs0.capacity(), 2 * m);
        assert_eq!(cs1.capacity(), 2 * m);
        let expected_refire2_bytes = map2_bytes + 4 * m * std::mem::size_of::<u32>();
        assert_eq!(
            guard2.as_ref().expect("guard2").bytes(),
            expected_refire2_bytes,
            "refire guard must match live backing"
        );
        assert_eq!(cap2.retained_storage().1, expected_refire2_bytes);
        assert_eq!(cap2.peak(), peak2);
        assert!(
            compactions2 <= 30,
            "expected bounded multi-target compactions (<= 30), got {compactions2}"
        );
        assert!(
            inspected2 <= 4 * total_edges,
            "expected linear multi-target inspected entries (<= {}), got {inspected2}",
            4 * total_edges
        );
        drop((refire2, guard2));
        it2.ranges.end();
        assert_eq!(cap2.retained_storage().1, 0);
    }

    #[test]
    fn nom_ix_construction_admits_memory_and_polls_cancellation() {
        use super::super::Limits;
        use super::super::dl_norm::DlAx;
        use super::super::numeric::Budget;
        use super::{Axioms, Halt, Index, Interner, RoleName, TOP};
        use crate::model::{Class, NamedIndividual, ObjectProperty};
        use std::cell::Cell;

        let make = |counting: bool,
                    limits: &Limits,
                    stop: &dyn Fn() -> bool|
         -> Result<(usize, usize), Halt> {
            let mut it = Interner::new();
            let root = it.fresh_class();
            let _o = it.nominal(&NamedIndividual::new("urn:t:o"));
            let guard = it.class(&Class::new("urn:t:G"));
            let mut dl = DlAx {
                root: Some(root),
                counting,
                ..DlAx::default()
            };
            let roles: Vec<_> = (0..64)
                .map(|i| it.role(RoleName::Object(ObjectProperty::new(format!("urn:t:r{i}")))))
                .collect();
            for rep in 1..=8u32 {
                for &r in roles.iter().rev() {
                    dl.atmost.push((guard, rep, r, TOP));
                }
            }
            let ax = Axioms {
                dl: Some(Box::new(dl)),
                ..Axioms::default()
            };
            let budget = Budget::new(limits, 0, None);
            it.ranges.begin(budget.clone());
            let res = Index::build(&ax, &mut it, limits.max_memory, stop);
            it.ranges.end();
            res.map(|ix| {
                assert_eq!(
                    ix.dl.as_ref().and_then(|d| d.nom.as_ref()).is_some(),
                    counting
                );
                (budget.peak(), budget.retained_storage().0)
            })
        };

        let (peak, retained) = make(true, &Limits::default(), &|| false).expect("uncapped NomIx");
        assert!(peak > 0, "NomIx construction must charge peak memory");
        assert!(retained > 0, "NomIx construction must retain its bytes");
        assert!(
            peak > retained,
            "peak ({peak}) must exceed retained ({retained}) due to index + temporary buffer"
        );

        let tight = Limits {
            max_memory: Some(peak - 1),
            ..Limits::default()
        };
        assert!(
            matches!(make(true, &tight, &|| false), Err(Halt::Memory(_))),
            "NomIx construction must fail memory admission below peak"
        );
        let exact = Limits {
            max_memory: Some(peak),
            ..Limits::default()
        };
        assert!(
            make(true, &exact, &|| false).is_ok(),
            "NomIx construction must succeed at exact peak"
        );
        assert!(
            matches!(make(true, &Limits::default(), &|| true), Err(Halt::Stopped)),
            "NomIx construction must honor immediate cancellation"
        );

        // Measure stop polls before NomIx (counting = false) versus with NomIx (counting = true).
        let polls_before = Cell::new(0usize);
        make(false, &Limits::default(), &|| {
            polls_before.set(polls_before.get() + 1);
            false
        })
        .expect("counting=false build");
        let base_polls = polls_before.get();

        let polls_with = Cell::new(0usize);
        make(true, &Limits::default(), &|| {
            polls_with.set(polls_with.get() + 1);
            false
        })
        .expect("counting=true build");
        let nom_polls = polls_with.get() - base_polls;
        // Linear passes over 512 entries + 64 distinct roles take at most ~15 polls (at 128 ticks/poll);
        // polling the O(N log N) role sort pushes total NomIx polls well past 30.
        assert!(
            nom_polls > 30,
            "NomIx construction including role sorting must poll stop() repeatedly (nom_polls={nom_polls})"
        );

        // Trigger cancellation mid-way through NomIx construction (during the ordering step).
        let stop_on_poll = base_polls + 25;
        assert!(stop_on_poll < polls_with.get());
        let seen = Cell::new(0usize);
        let mid_stop = make(true, &Limits::default(), &|| {
            let next = seen.get() + 1;
            seen.set(next);
            next >= stop_on_poll
        });
        assert!(
            matches!(mid_stop, Err(Halt::Stopped)),
            "NomIx construction must stop when cancelled mid-build (during sorting)"
        );
        assert_eq!(
            seen.get(),
            stop_on_poll,
            "cancellation during NomIx build must stop on the triggering poll"
        );
    }
}

#[cfg(test)]
mod uncounted_roles_tests {
    use super::{Halt, POLL_WORK, Role, Roles, uncounted_roles};
    use std::cell::Cell;

    /// Roles 0 and 1 are each other's inverses, as are 2 and 3, and 1 is under 4, the
    /// role of the only at-most restriction.
    fn roles() -> Roles {
        Roles {
            sup: vec![vec![0], vec![1, 4], vec![2], vec![3], vec![4]],
            inv: vec![1, 0, 3, 2, super::NO_ROLE],
            ..Roles::default()
        }
    }

    #[test]
    fn a_link_counts_when_its_inverse_is_under_an_at_most_role() {
        let r = roles();
        let t = uncounted_roles(&r, |s| s == 4, true, &|| false).unwrap();
        assert_eq!(t, vec![false, true, true, true, true]);
        let none = uncounted_roles(&r, |s| s == 4, false, &|| false).unwrap();
        assert_eq!(
            none,
            vec![true; 5],
            "without at-most restrictions no link counts"
        );
    }

    #[test]
    fn a_chain_whose_result_counts_makes_every_role_count() {
        let mut r = roles();
        // a chain composes into 2, whose inverse 3 is under no at-most role
        r.comp.insert((2, 2), vec![2]);
        let t = uncounted_roles(&r, |s| s == 4, true, &|| false).unwrap();
        assert_eq!(
            t,
            vec![false, true, true, true, true],
            "an uncounted result keeps the table"
        );
        // and one composes into 0, whose inverse 1 is under 4
        r.comp.insert((2, 3), vec![0]);
        let t = uncounted_roles(&r, |s| s == 4, true, &|| false).unwrap();
        assert!(t.is_empty(), "a counted result empties the table");
        // a result past the end of the table counts
        r.comp.remove(&(2, 3));
        r.comp.insert((3, 3), vec![Role::MAX - 2]);
        assert!(
            uncounted_roles(&r, |s| s == 4, true, &|| false)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn the_scan_polls_the_stop_over_many_roles_and_chains() {
        let n = POLL_WORK as Role;
        let mut r = Roles {
            sup: (0..n).map(|i| vec![i]).collect(),
            inv: (0..n).map(|i| i ^ 1).collect(),
            ..Roles::default()
        };
        let polls = Cell::new(0usize);
        let stop = || {
            polls.set(polls.get() + 1);
            true
        };
        assert_eq!(
            uncounted_roles(&r, |s| s == 0, true, &stop),
            Err(Halt::Stopped)
        );
        assert_eq!(polls.get(), 1, "the role scan polled");
        // few roles and many chains: the composition table's scan polls too
        r.sup.truncate(2);
        r.inv.truncate(2);
        for i in 0..n {
            // results that no restriction counts, so that the scan reads every entry
            r.comp.insert((i, i), vec![0]);
        }
        polls.set(0);
        assert_eq!(
            uncounted_roles(&r, |s| s == 0, true, &stop),
            Err(Halt::Stopped)
        );
        assert_eq!(polls.get(), 1, "the composition scan polled");
        assert!(
            uncounted_roles(&r, |s| s == 0, true, &|| false)
                .unwrap()
                .len()
                == 2
        );
    }
}

#[cfg(test)]
mod full_build_guard_tests {
    use super::*;
    use std::cell::Cell;

    struct ResetSpanGuard {
        prev_extra: Option<(SpanGuard, usize)>,
        prev_refusal: Option<SpanGuard>,
    }

    impl ResetSpanGuard {
        fn set(guard: SpanGuard, extra: usize) -> Self {
            let prev_extra = BUILD_SPAN_EXTRA.with(|c| c.replace(Some((guard, extra))));
            let prev_refusal = LAST_SPAN_REFUSAL.with(|c| c.replace(None));
            Self {
                prev_extra,
                prev_refusal,
            }
        }
    }

    impl Drop for ResetSpanGuard {
        fn drop(&mut self) {
            BUILD_SPAN_EXTRA.with(|c| c.set(self.prev_extra));
            LAST_SPAN_REFUSAL.with(|c| c.set(self.prev_refusal));
        }
    }

    #[test]
    fn shared_list_admission_covers_the_table_and_the_last_reader() {
        let mut head = NO_HEAD;
        head.exist.len = SHARED_EXIST as u32;
        let mut ix = Index {
            heads: vec![head],
            exist: vec![(0, 0); SHARED_EXIST],
            ..Index::default()
        };
        let mut it = Interner::new();
        let before = it.bytes() + ix.bytes();
        let required = SharedExist::bytes(&ix.exist)
            + arc_payload_bytes::<AtomicUsize>().unwrap()
            + super::super::dl_clause::next_hash_table_bytes(
                0,
                size_of::<(Ex, Arc<SharedExist>)>(),
            )
            .unwrap();
        for limit in [required - 1, required] {
            let limits = super::super::Limits {
                max_memory: Some(limit),
                ..Default::default()
            };
            let budget = super::super::numeric::Budget::new(&limits, 0, None);
            let mut storage = Some(budget.scratch_guard());
            let (result, sample) = super::super::numeric::tests::measure(|| {
                ix.share_exist(&mut it, &mut storage, &|_| Ok(()))
            });
            result.unwrap();
            let admitted = if limit < required { 0 } else { required };
            assert_eq!(storage.as_ref().unwrap().bytes(), admitted);
            assert_eq!(sample.peak, admitted);
            assert_eq!(it.bytes() + ix.bytes(), before + admitted);
        }
        let reader = Arc::clone(ix.shared_exist(0).unwrap());
        ix.exist_shared = FxHashMap::default();
        let held = it.bytes();
        drop(reader);
        assert_eq!(held - it.bytes(), SharedExist::bytes(&ix.exist));
    }

    #[test]
    fn full_build_group_rejects_u32_span_overflow() {
        let max = u32::MAX as usize;
        // Exact total boundary fits; any sum above u32::MAX or usize::MAX is refused.
        assert_eq!(checked_span_total([max - 32, 32], &|| false), Ok(max));
        assert_eq!(
            checked_span_total([max - 15, 32], &|| false),
            Err(Halt::Memory(usize::MAX))
        );
        assert_eq!(
            checked_span_total([max, 1], &|| false),
            Err(Halt::Memory(usize::MAX))
        );
        assert_eq!(
            checked_span_total([usize::MAX - 4, 8], &|| false),
            Err(Halt::Memory(usize::MAX))
        );
        if let Some(above_max) = max.checked_add(1) {
            assert_eq!(
                checked_span_total([above_max], &|| false),
                Err(Halt::Memory(usize::MAX))
            );
        }

        let mut heads = [NO_HEAD; 3];
        // Exact boundary: cumulative total == u32::MAX fits and empty spans normalize start to 0.
        let mut counts = [u32::MAX - 32, 0, 32];
        assert_eq!(
            assign_group_spans(&mut counts, |h| &mut h.disj, &mut heads),
            Ok(u32::MAX)
        );
        assert_eq!((heads[0].disj.start, heads[0].disj.len), (0, u32::MAX - 32));
        assert_eq!((heads[1].disj.start, heads[1].disj.len), (0, 0));
        assert_eq!(
            (heads[2].disj.start, heads[2].disj.len),
            (u32::MAX - 32, 32)
        );
        assert_eq!(counts, [0, u32::MAX - 32, u32::MAX - 32]);

        // Crossing u32::MAX must return a controlled size refusal instead of panicking or wrapping.
        let mut heads = [NO_HEAD; 2];
        let mut overflow_counts = [u32::MAX - 15, 32];
        assert_eq!(
            assign_group_spans(&mut overflow_counts, |h| &mut h.disj, &mut heads),
            Err(Halt::Memory(usize::MAX))
        );

        let mut heads = [NO_HEAD; 2];
        let mut one_past = [u32::MAX, 1];
        assert_eq!(
            assign_group_spans(&mut one_past, |h| &mut h.disj, &mut heads),
            Err(Halt::Memory(usize::MAX))
        );

        // Synthetic length overflow through `Index::build_counted` distinguishes the
        // disjointness set-count guard, the early disjointness membership guard, and the
        // per-table grouping guard.
        let make_disj = || {
            let mut it = Interner::new();
            let a = it.class(&Class::new("urn:span:A"));
            let b = it.class(&Class::new("urn:span:B"));
            let mut ax = Axioms::default();
            ax.disjoint.push(vec![a, b]);
            (it, ax)
        };

        let (mut it_sets, mut ax_sets) = make_disj();
        {
            let _guard = ResetSpanGuard::set(SpanGuard::DisjointSets, max);
            let res_sets = Index::build_counted(&mut ax_sets, &mut it_sets, None, &|| false, true);
            assert_eq!(
                res_sets.err(),
                Some(Halt::Memory(usize::MAX)),
                "oversized disjointness set count must refuse in full build"
            );
            assert_eq!(
                LAST_SPAN_REFUSAL.with(Cell::get),
                Some(SpanGuard::DisjointSets),
                "disjointness set-count guard must report its own refusal"
            );
        }

        let (mut it_disj, mut ax_disj) = make_disj();
        {
            let _guard = ResetSpanGuard::set(SpanGuard::DisjointMembers, max);
            let res_disj = Index::build_counted(&mut ax_disj, &mut it_disj, None, &|| false, true);
            assert_eq!(
                res_disj.err(),
                Some(Halt::Memory(usize::MAX)),
                "oversized disjointness memberships must refuse in full build"
            );
            assert_eq!(
                LAST_SPAN_REFUSAL.with(Cell::get),
                Some(SpanGuard::DisjointMembers),
                "early disjointness membership guard must fire without being masked by set-count guard"
            );
        }

        let mut it_told = Interner::new();
        let c = it_told.class(&Class::new("urn:span:C"));
        let d = it_told.class(&Class::new("urn:span:D"));
        let mut ax_told = Axioms::default();
        ax_told.subs.push((c, d));
        {
            let _guard = ResetSpanGuard::set(SpanGuard::GroupTable, max);
            let res_told = Index::build_counted(&mut ax_told, &mut it_told, None, &|| false, true);
            assert_eq!(
                res_told.err(),
                Some(Halt::Memory(usize::MAX)),
                "oversized told table must refuse in full build"
            );
            assert_eq!(
                LAST_SPAN_REFUSAL.with(Cell::get),
                Some(SpanGuard::GroupTable),
                "grouping table guard must report its own refusal"
            );
        }
    }

    #[test]
    fn counted_build_reflexive_scan_polls_cancellation() {
        let make = || {
            let mut it = Interner::new();
            let mut ax = Axioms::default();
            let n_roles = 200usize;
            let n_ranged = 100usize;
            for i in 0..n_roles {
                let role = it.role(RoleName::Object(ObjectProperty::new(format!(
                    "urn:refl:r{i}"
                ))));
                ax.reflexive.push(role);
                if i < n_ranged {
                    let c = it.class(&Class::new(format!("urn:refl:C{i}")));
                    ax.ranges.push((role, c));
                }
            }
            (it, ax, n_ranged)
        };

        // First establish the uncancelled baseline to measure the roles-only size and
        // confirm the counted build records every reflexive-role range entry.
        let (mut it_ok, mut ax_ok, n_ranged) = make();
        let baseline = Index::build_counted(&mut ax_ok, &mut it_ok, None, &|| false, true)
            .expect("uncancelled counted build succeeds");
        let counts = baseline.counts.as_deref().expect("baseline keeps counts");
        assert_eq!(counts.extra.len(), n_ranged);

        // Choose a limit above `roles()` bytes but below `ix.bytes() + counts.bytes()` so
        // `Counts` admission will refuse and `Counts::of` will never run.
        let roles_bytes = baseline
            .roles
            .bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap();
        let tight_limit = roles_bytes + 1024;
        assert!(
            tight_limit < baseline.bytes(),
            "tight limit ({tight_limit}) must sit below full index bytes ({})",
            baseline.bytes()
        );

        // Uncancelled build under the tight limit succeeds without optional counts.
        let (mut it_refuse, mut ax_refuse, _) = make();
        let refused = Index::build_counted(
            &mut ax_refuse,
            &mut it_refuse,
            Some(tight_limit),
            &|| false,
            true,
        )
        .expect("tight limit refuses optional counts without failing build");
        assert!(refused.counts.is_none(), "optional counts must be refused");

        // Cancellation under the same tight limit must stop cooperatively during the
        // reflexive-role scan before finishing all roles or reaching count admission.
        let (mut it, mut ax, _) = make();
        let polls = Cell::new(0usize);
        let stop = || {
            let next = polls.get() + 1;
            polls.set(next);
            next >= 3
        };
        let res = Index::build_counted(&mut ax, &mut it, Some(tight_limit), &stop, true);
        assert!(
            matches!(res, Err(Halt::Stopped)),
            "expected Halt::Stopped during reflexive-role scan under tight cap, got {:?}",
            res.err()
        );
        assert_eq!(
            polls.get(),
            3,
            "must stop on the 3rd cooperative poll instead of completing the scan"
        );
    }

    #[test]
    fn full_build_disjoint_sizing_polls_cancellation() {
        let n_sets = 6 * patch::POLL_STEP;

        // Directly verify `checked_span_total` stops on the 3rd cooperative poll instead of
        // draining the rest of the set headers.
        let visited = Cell::new(0usize);
        let direct_polls = Cell::new(0usize);
        let direct_stop = || {
            let next = direct_polls.get() + 1;
            direct_polls.set(next);
            next >= 3
        };
        let direct = checked_span_total(
            (0..n_sets).map(|_| {
                visited.set(visited.get() + 1);
                2usize
            }),
            &direct_stop,
        );
        assert_eq!(direct, Err(Halt::Stopped));
        assert_eq!(direct_polls.get(), 3);
        assert_eq!(visited.get(), 2 * patch::POLL_STEP + 1);

        let make = || {
            let mut it = Interner::new();
            let a = it.class(&Class::new("urn:disj-poll:A"));
            let b = it.class(&Class::new("urn:disj-poll:B"));
            let mut ax = Axioms::default();
            for _ in 0..n_sets {
                ax.disjoint.push(vec![a, b]);
            }
            (it, ax)
        };

        let (mut it_ok, mut ax_ok) = make();
        let baseline = Index::build_counted(&mut ax_ok, &mut it_ok, None, &|| false, false)
            .expect("uncancelled build succeeds");
        assert_eq!(baseline.disjoint.len(), 2 * n_sets);

        // With `counted = false` and no roles, cancellation during the disjointness
        // membership sizing pass is the only place `stop` is polled.
        let (mut it, mut ax) = make();
        let polls = Cell::new(0usize);
        let stop = || {
            let next = polls.get() + 1;
            polls.set(next);
            next >= 3
        };
        let res = Index::build_counted(&mut ax, &mut it, None, &stop, false);
        assert!(
            matches!(res, Err(Halt::Stopped)),
            "expected Halt::Stopped during disjointness sizing pass, got {:?}",
            res.err()
        );
        assert_eq!(
            polls.get(),
            3,
            "must stop on the 3rd cooperative poll during disjointness sizing"
        );

        // With the membership overflow guard armed on a counted build, stopping mid-sizing
        // must return `Halt::Stopped` before the total check fires or memberships materialize.
        let (mut it_ovf, mut ax_ovf) = make();
        {
            let _guard = ResetSpanGuard::set(SpanGuard::DisjointMembers, u32::MAX as usize);
            let ovf_polls = Cell::new(0usize);
            let ovf_stop = || {
                let next = ovf_polls.get() + 1;
                ovf_polls.set(next);
                next >= 3
            };
            let res_ovf = Index::build_counted(&mut ax_ovf, &mut it_ovf, None, &ovf_stop, true);
            assert!(
                matches!(res_ovf, Err(Halt::Stopped)),
                "cancellation must preempt the end-of-sizing membership overflow check, got {:?}",
                res_ovf.err()
            );
            assert_eq!(ovf_polls.get(), 3);
            assert_eq!(
                LAST_SPAN_REFUSAL.with(Cell::get),
                None,
                "sizing loop must stop before reaching the final span total check"
            );
        }
    }
}

#[cfg(test)]
mod horn_subsumers_index_tests {
    use super::*;
    use crate::ofn_read;

    fn build_index(body: &str) -> Index {
        let doc = ofn_read::parse(&format!(
            "Prefix(:=<http://ex.org/>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{body}\n)"
        ))
        .unwrap();
        let ks: Vec<&AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();
        super::super::tests::horn_index_of_kinds(&ks).expect("a run with the Horn rules")
    }

    #[test]
    fn automaton_walk_preserves_duplicate_holders_and_ignores_stale_offsets() {
        let mut it = Interner::new();
        let [a, b, c, x, y, z, w] = std::array::from_fn(|_| it.fresh_class());
        let mut told = vec![(a, b), (b, c)];
        // The first group stops at both markers of b. In the second,
        // the walk must cross b to reach the marker of c.
        let mut entries = [
            (false, 1, a, x as usize),
            (false, 1, b, y as usize),
            (false, 1, b, z as usize),
            (false, 2, a, x as usize),
            (false, 2, c, w as usize),
        ];
        let ax = Axioms::default();
        let mut scratch = IndexScratch::new(&ax, &it, None);
        assert!(
            emit_automaton_subsumptions(
                &it,
                &Roles::default(),
                &FxHashMap::default(),
                &mut told,
                it.nodes.len(),
                &[],
                &mut entries,
                &mut scratch,
                &mut |_, _| Ok(()),
                &|| Ok(()),
                3,
                None,
            )
            .unwrap()
        );
        assert_eq!(told, [(a, b), (b, c), (x, y), (x, z), (x, w)]);
    }

    #[test]
    fn top_atmost_lifts_functional_property_and_same_tables_detects_change() {
        let ix1 = build_index(
            "FunctionalObjectProperty(:f)
             ObjectPropertyAssertion(:f :a :b)",
        );
        let h1 = ix1.horn.as_ref().expect("Horn index");
        assert_eq!(h1.top_atmost.len(), 1, "functional :f lifted to top_atmost");
        assert!(
            !ix1.told_of(ix1.head(TOP))
                .iter()
                .any(|&e| matches!(ix1.head(e).node, Node::AtMost1(..))),
            "lifted AtMost1 must leave told_of(TOP)"
        );

        let ix2 = build_index(
            "FunctionalObjectProperty(:f)
             FunctionalObjectProperty(:g)
             ObjectPropertyAssertion(:f :a :b)
             ObjectPropertyAssertion(:g :a :b)",
        );
        assert!(!ix2.same_tables(&ix1));
    }

    #[test]
    fn range_inverse_dedup_reuses_equivalent_domain_existential() {
        let ix = build_index(
            "InverseObjectProperties(:p :q)
             EquivalentObjectProperties(:q :q2)
             ObjectPropertyDomain(:q2 :D)
             ObjectPropertyRange(:p :D)
             ObjectPropertyRange(:p :E)
             ObjectPropertyAssertion(:p :a :b)
             ObjectPropertyAssertion(:q :b :a)
             SubClassOf(:Trigger ObjectAllValuesFrom(:other :C))",
        );
        let top_ex = ix.exist_of(ix.head(TOP));
        assert_eq!(
            top_ex.len(),
            1,
            "Range(:p, :D) and Range(:p, :E) reuse equivalent Domain(:q2, :D)'s single Exist(:q2, TOP), got {top_ex:?}"
        );
        let (_, e_q) = top_ex[0];
        assert!(
            ix.told_of(ix.head(e_q)).len() >= 2,
            "reused Exist(:q2, TOP) carries both :D and :E"
        );
    }

    #[test]
    fn direct_forall_drops_duplicate_exist_entry_when_unfolded_not_used() {
        let (ax, mut it) = normalize_horn(
            "InverseObjectProperties(:r :ri)
             SubClassOf(ObjectSomeValuesFrom(:r :F) :G)
             ObjectPropertyAssertion(:r :a :b)
             ObjectPropertyAssertion(:ri :b :a)
             ClassAssertion(:F :b)
             SubClassOf(:Trigger ObjectAllValuesFrom(:other :C))",
        );
        let f_ex = it.class(&Class::new("http://ex.org/F"));
        let ix = Index::build(&ax, &mut it, None, &|| false).expect("index builds");
        assert!(
            ix.told_of(ix.head(f_ex))
                .iter()
                .any(|&t| matches!(ix.head(t).node, Node::Forall(..)))
                || ix
                    .horn
                    .as_ref()
                    .is_some_and(|h| !h.blocks.all_of(f_ex).is_empty()),
            ":F must receive the direct Forall(r⁻, e) rule"
        );
        assert!(
            ix.exist_of(ix.head(f_ex)).is_empty(),
            "direct Forall(r⁻, e) drops the duplicate entry from exist_of(:F)"
        );
    }

    fn normalize_horn(body: &str) -> (Axioms, Interner) {
        let doc = ofn_read::parse(&format!(
            "Prefix(:=<http://ex.org/>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{body}\n)"
        ))
        .unwrap();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let mut out_el = Vec::new();
        for a in &doc.axioms {
            if super::super::el_break(&a.kind).is_some() {
                out_el.push(&a.kind);
            } else {
                normalize(&a.kind, &mut it, &mut ax);
            }
        }
        super::super::horn::normalize(&out_el, &mut it, &mut ax, None, &|| false).unwrap();
        ax.classes.extend(it.met_classes());
        (ax, it)
    }

    #[test]
    fn live_roles_admit_counted_inverses_once_and_release_the_table() {
        use crate::classify::{Limits, numeric::Budget};
        let roles = Roles {
            sup: vec![
                vec![0],
                vec![1, 6],
                vec![2],
                vec![3, 7],
                vec![4, 8],
                vec![5],
                vec![6],
                vec![7],
                vec![8],
                vec![9],
            ],
            inv: vec![1, 0, 3, 2, 5, 4, NO_ROLE, NO_ROLE, NO_ROLE, NO_ROLE],
            ..Default::default()
        };
        let ax = Axioms::default();
        let bytes = roles.sup.len() * size_of::<bool>();
        for cap in [bytes - 1, bytes] {
            let mut it = Interner::new();
            let limits = Limits {
                max_memory: Some(cap),
                ..Default::default()
            };
            let budget = Budget::new(&limits, 0, None);
            it.ranges.begin(budget.clone());
            let mut scratch = IndexScratch::new(&ax, &it, limits.max_memory);
            // Both successor sets already contain counted inverses. Role 4
            // is uncounted, so only the live table adds its inverse.
            let links = [0, 1].into_iter().chain([2, 3, 4]);
            let over = live_roles_over(&roles, &it, links, &roles.comp, &mut scratch, &mut |_| {
                Ok(())
            });
            if cap < bytes {
                assert_eq!(over, Err(Halt::Memory(bytes)));
                assert_eq!(budget.retained_storage(), (0, 0));
            } else {
                assert_eq!(over.unwrap(), roles_over(&roles, &[0, 1, 2, 3, 4, 5]));
                assert_eq!(budget.peak(), bytes);
                assert_eq!(budget.retained_storage(), (0, bytes));
            }
            drop(scratch);
            assert_eq!(budget.retained_storage(), (0, 0));
        }
    }

    #[test]
    fn frozen_chunks_run_refused_jobs_inline_after_a_launch() {
        let caller = std::thread::current().id();
        let mut items = vec![(0, None); 4 * TILE_MIN];
        REFUSE_FROZEN_AFTER.set(Some(1));
        frozen_chunks(&mut items, 4, |at, chunk| {
            for (i, (value, thread)) in chunk.iter_mut().enumerate() {
                assert!(thread.is_none());
                *value = at + i;
                *thread = Some(std::thread::current().id());
            }
        });
        REFUSE_FROZEN_AFTER.set(None);
        for (i, (value, thread)) in items.into_iter().enumerate() {
            assert_eq!(value, i);
            assert_eq!(thread.unwrap() == caller, i >= TILE_MIN);
        }
    }

    #[test]
    fn frozen_postings_preserve_multiplicity_and_rollback() {
        use crate::classify::{Limits, numeric::Budget};
        let input: Vec<_> = (0..4099u32)
            .map(|i| {
                let key = if i % 3 == 0 {
                    999
                } else {
                    i.wrapping_mul(137) % 500
                };
                (key, (i % 5, i % 7))
            })
            .collect();
        let mut reference = vec![NO_HEAD; 1000];
        let expected = group_sorted(&input, |h| &mut h.conj, &mut reference, &mut None, &|_| {
            Ok(())
        })
        .unwrap();
        for workers in [2, 3, 7, MAX_TILES] {
            let bytes = input.len() * size_of::<(Ex, Ex)>();
            let peak = bytes + workers * size_of::<TileOffsets>();
            for cap in [peak - 1, peak] {
                let budget = Budget::new(
                    &Limits {
                        max_memory: Some(cap),
                        ..Limits::default()
                    },
                    0,
                    None,
                );
                let mut storage = Some(budget.scratch_guard());
                let mut heads = vec![NO_HEAD; reference.len()];
                let mut pairs = input.clone();
                let actual = frozen_group(
                    &mut pairs,
                    &mut heads,
                    |h| &mut h.conj,
                    false,
                    workers,
                    &mut storage,
                    &|_| Ok(()),
                );
                if cap < peak {
                    assert_eq!(actual, Err(Halt::Memory(peak)));
                    assert_eq!(pairs, input);
                    assert_eq!(budget.retained_storage(), (0, 0));
                } else {
                    assert_eq!(actual.unwrap(), expected);
                    assert_eq!(heads, reference);
                    assert_eq!(budget.peak(), peak);
                    assert_eq!(budget.retained_storage(), (0, bytes));
                }
                drop(storage);
                assert_eq!(budget.retained_storage(), (0, 0));
            }
        }
        BUILD_SPAN_EXTRA.set(Some((SpanGuard::GroupTable, u32::MAX as usize)));
        let result = frozen_group(
            &mut input.clone(),
            &mut reference,
            |h| &mut h.conj,
            false,
            4,
            &mut None,
            &|_| Ok(()),
        );
        BUILD_SPAN_EXTRA.set(None);
        assert_eq!(result, Err(Halt::Memory(usize::MAX)));
    }

    #[test]
    fn frozen_holders_compact_duplicate_pairs_and_empty_inverse_rows() {
        let mut b = crate::classify::horn::HolderBlocks {
            all: vec![(2, 8), (1, 6), (2, 8), (2, 5), (3, 4), (4, 5), (4, 5)],
            all_at: vec![0, 4, 5, 7],
            r4: vec![(8, 8), (8, 5), (8, 8), (7, 5), (7, 5)],
            r4_at: vec![0, 3, 3, 5],
            r3_roles_at: vec![0; 4],
            ..Default::default()
        };
        finish_holder_rows(&mut b, 2);
        assert_eq!(b.all, [(1, 6), (2, 5), (2, 8), (3, 4), (4, 5)]);
        assert_eq!(b.all_at, [0, 3, 4, 5]);
        assert_eq!(b.r3_len, [3, 1, 1]);
        assert_eq!(b.r3_roles, [1, 2, 3, 4]);
        assert_eq!(b.r3_roles_at, [0, 2, 3, 4]);
        assert_eq!(b.r3_roles_len, [2, 1, 1]);
        assert_eq!(b.r4, [(8, 5), (8, 8), (7, 5)]);
        assert_eq!(b.r4_at, [0, 2, 2, 3]);
    }

    #[test]
    fn frozen_role_probe_falls_back_on_wide_cyclic_closures() {
        let build = |threads| {
            let mut it = Interner::new();
            let mut ax = Axioms {
                horn: Some(Box::default()),
                ..Axioms::default()
            };
            let roles: Vec<_> = (0..4 * TILE_MIN).map(|_| it.fresh_role()).collect();
            // First row stays short. The next 17 roots share a cycle, so
            // probing leaves both real lengths and overflow markers.
            for i in 1..=17 {
                ax.role_subs.push((roles[i], roles[1 + i % 17]));
            }
            let limits = crate::classify::Limits {
                threads,
                ..Default::default()
            };
            let (built, _) =
                super::roles(&ax, &mut it, None, &|| false, None, Some(&limits)).unwrap();
            assert_eq!(built.sup[roles[1] as usize], &roles[1..=17]);
            built.sup
        };
        assert_eq!(build(4), build(1));
    }

    #[test]
    fn frozen_horn_matches_cold_spans_flags_and_delta_rules() {
        use crate::classify::{
            Limits, diff_el::DiffBudget, diff_horn, numeric::Budget, saturate::Dynamic,
        };
        let mut body = String::from(
            "InverseObjectProperties(:p :pi)\n\
            TransitiveObjectProperty(:p)\n\
            ObjectPropertyRange(:r :Range)\n\
            SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n\
            SubClassOf(:B ObjectSomeValuesFrom(:p :A))\n\
            SubClassOf(:C ObjectMaxCardinality(1 :r :B))\n",
        );
        for i in 0..513 {
            body.push_str(&format!(
                "SubObjectPropertyOf(:s{i} :r)\n\
                SubClassOf(:X{i} ObjectAllValuesFrom(:pi :F{i}))\n\
                SubClassOf(:X{i} ObjectAllValuesFrom(:r :B))\n\
                SubClassOf(ObjectIntersectionOf(:X{i} :B) :C)\n\
                SubClassOf(ObjectSomeValuesFrom(:s{i} :F{i}) :A)\n\
                SubClassOf(ObjectSomeValuesFrom(:pi :X{i}) :F{i})\n"
            ));
        }
        let build = |threads| {
            let (mut ax, mut it) = normalize_horn(&body);
            let limits = Limits {
                threads,
                max_memory: Some(64 << 20),
                ..Limits::default()
            };
            let budget = Budget::new(&limits, 0, None);
            budget.baseline(it.bytes() + ax.bytes()).unwrap();
            it.ranges.begin(budget);
            Index::build_with_limits(
                &mut ax,
                &mut it,
                limits.max_memory,
                &|| false,
                false,
                None,
                Some(&limits),
            )
            .unwrap()
        };
        let cold = build(1);
        assert!(
            cold.heads
                .iter()
                .any(|h| matches!(h.node,Node::Exist(_, f) if h.pos && h.succ != f))
        );
        assert!(cold.exist.len() >= 2 * TILE_MIN && cold.conj.len() >= 2 * TILE_MIN);
        let a = cold.horn.as_ref().unwrap();
        assert!(a.blocks.all.len() >= 2 * TILE_MIN && !a.body_exist.is_empty());
        assert!(diff_horn::supported(&cold));
        for (threads, refuse_after) in [(2, None), (4, None), (4, Some(0))] {
            REFUSE_FROZEN_AFTER.set(refuse_after);
            let ix = build(threads);
            REFUSE_FROZEN_AFTER.set(None);
            assert_eq!(ix.heads, cold.heads);
            assert_eq!(ix.told, cold.told);
            assert_eq!(ix.conj, cold.conj);
            assert_eq!(ix.exist, cold.exist);
            assert_eq!(ix.roles.sup, cold.roles.sup);
            assert!(ix.same_tables(&cold) && cold.same_tables(&ix));
            let b = ix.horn.as_ref().unwrap();
            assert_eq!(a.flags, b.flags);
            assert_eq!(a.dead, b.dead);
            assert_eq!(a.uncounted, b.uncounted);
            assert_eq!(a.body_exist, b.body_exist);
            assert_eq!(a.blocks.block_id, b.blocks.block_id);
            assert_eq!(a.blocks.all_at, b.blocks.all_at);
            assert_eq!(a.blocks.all, b.blocks.all);
            assert_eq!(a.blocks.r3_len, b.blocks.r3_len);
            assert_eq!(a.blocks.r3_roles_at, b.blocks.r3_roles_at);
            assert_eq!(a.blocks.r3_roles_len, b.blocks.r3_roles_len);
            assert_eq!(a.blocks.r3_roles, b.blocks.r3_roles);
            assert_eq!(a.blocks.r4_at, b.blocks.r4_at);
            assert_eq!(a.blocks.r4, b.blocks.r4);
            let limits = Limits::default();
            for (old, new) in [(&ix, &cold), (&cold, &ix)] {
                let out = diff_horn::seed(
                    old,
                    new,
                    &Vec::new(),
                    &Dynamic::new(a.base),
                    false,
                    &limits,
                    &mut DiffBudget::new(&limits, 0, 0),
                )
                .unwrap()
                .unwrap();
                assert_eq!(out.seed_count, 0);
                assert!(out.seeds.is_empty());
            }
        }
    }

    #[test]
    fn level6_wide_sparse_roles_avoid_quadratic_scan_and_poll_inner_lookup() {
        // 1. N unrelated inverse-role pairs, each with its own domain, range and asserted link.
        let n = 256usize;
        let mut distinct = String::from("SubClassOf(:Trigger ObjectAllValuesFrom(:other :C))\n");
        let mut shared = String::from("SubClassOf(:Trigger ObjectAllValuesFrom(:other :C))\n");
        for k in 0..n {
            let pair = format!(
                "InverseObjectProperties(:p{k} :q{k})\n\
                 ObjectPropertyDomain(:q{k} :D{k})\n\
                 ObjectPropertyAssertion(:q{k} :a :b)\n"
            );
            distinct.push_str(&pair);
            distinct.push_str(&format!("ObjectPropertyRange(:p{k} :R{k})\n"));
            shared.push_str(&pair);
            shared.push_str(&format!("ObjectPropertyRange(:p{k} :SharedR)\n"));
        }

        let (ax_d, mut it_d) = normalize_horn(&distinct);
        reset_range_lookup_visits();
        let _ = Index::build(&ax_d, &mut it_d, None, &|| false).unwrap();
        let visits_d = range_lookup_visits();
        assert!(
            visits_d <= 2 * n,
            "wide sparse distinct ranges must stay linear, got {visits_d} visits for {n} roles"
        );

        let (ax_s, mut it_s) = normalize_horn(&shared);
        reset_range_lookup_visits();
        let _ = Index::build(&ax_s, &mut it_s, None, &|| false).unwrap();
        let visits_s = range_lookup_visits();
        assert!(
            visits_s <= 4 * n,
            "wide sparse shared-target ranges must stay linear (each inverse pair has 2 equivalent roles), got {visits_s} visits for {n} roles"
        );

        // 2. Stop injected strictly during the inner cover lookup (both |imply(Target)| and
        //    |sup(i_j)| are large, so the inner loop must poll and halt before finishing).
        let k_side = 300usize;
        let m_ranges = 250usize;
        let mut deep = String::from("SubClassOf(:Trigger ObjectAllValuesFrom(:other :C))\n");
        for k in 0..k_side {
            deep.push_str(&format!(
                "ObjectPropertyDomain(:u{k} :Target)\n\
                 SubObjectPropertyOf(:base :v{k})\n"
            ));
        }
        for j in 0..m_ranges {
            deep.push_str(&format!(
                "SubObjectPropertyOf(:i{j} :base)\n\
                 InverseObjectProperties(:s{j} :i{j})\n\
                 ObjectPropertyRange(:s{j} :Target)\n\
                 ObjectPropertyAssertion(:i{j} :a :b)\n"
            ));
        }
        let (ax_stop, mut it_stop) = normalize_horn(&deep);
        reset_range_lookup_visits();
        let res = Index::build(&ax_stop, &mut it_stop, None, &|| range_lookup_visits() > 0);
        assert_eq!(
            res.err(),
            Some(Halt::Stopped),
            "stop injected during inner range lookup must halt Index::build"
        );
        let stopped_visits = range_lookup_visits();
        assert!(
            stopped_visits > 0 && stopped_visits < k_side * m_ranges,
            "inner lookup must stop before visiting the full product ({}), got {stopped_visits}",
            k_side * m_ranges
        );
    }

    #[test]
    fn level6_range_dedup_admits_scratch_and_skips_when_ranges_empty() {
        use super::super::Limits;
        use super::super::numeric::Budget;

        let n = 128usize;
        let mut body = String::from("SubClassOf(:Trigger ObjectAllValuesFrom(:other :C))\n");
        for k in 0..n {
            body.push_str(&format!(
                "InverseObjectProperties(:p{k} :q{k})\n\
                 ObjectPropertyDomain(:q{k} :D{k})\n\
                 ObjectPropertyRange(:p{k} :R{k})\n\
                 ObjectPropertyAssertion(:q{k} :a :b)\n"
            ));
            // Make range-dedup scratch exceed role closure's independent peak
            // without adding any roles to the hierarchy.
            for j in 0..8 {
                body.push_str(&format!("ObjectPropertyDomain(:q{k} :D{k}_{j})\n"));
            }
        }

        let uncap = Budget::new(&Limits::default(), 0, None);
        let (ax, mut it_uncap) = normalize_horn(&body);
        it_uncap.ranges.begin(uncap.clone());
        let _ = Index::build(&ax, &mut it_uncap, None, &|| false).expect("uncapped build");
        it_uncap.ranges.end();
        let peak = uncap.peak();
        assert!(
            peak > 0,
            "level 6 range-dedup scratch must be charged to the index budget"
        );
        assert_eq!(
            uncap.retained_storage().1,
            0,
            "temporary level 6 scratch must be released after Index::build"
        );

        let exact = Budget::new(
            &Limits {
                max_memory: Some(peak),
                ..Limits::default()
            },
            0,
            None,
        );
        let (ax_exact, mut it_exact) = normalize_horn(&body);
        it_exact.ranges.begin(exact);
        assert!(
            Index::build(&ax_exact, &mut it_exact, None, &|| false).is_ok(),
            "cap at exact level 6 scratch peak ({peak}) must succeed"
        );
        it_exact.ranges.end();

        let under = Budget::new(
            &Limits {
                max_memory: Some(peak - 1),
                ..Limits::default()
            },
            0,
            None,
        );
        let (ax_under, mut it_under) = normalize_horn(&body);
        it_under.ranges.begin(under);
        let err = Index::build(&ax_under, &mut it_under, None, &|| false);
        it_under.ranges.end();
        assert!(
            matches!(err, Err(Halt::Memory(_))),
            "cap one byte below level 6 scratch peak ({}) must fail with Halt::Memory, got {:?}",
            peak - 1,
            err.err()
        );

        // With empty ranges, role closure still uses scratch. Level 6 must
        // make no lookups and the same tight cap must succeed.
        let uncap_empty = Budget::new(&Limits::default(), 0, None);
        let (mut ax_no_ranges, mut it_empty) = normalize_horn(&body);
        ax_no_ranges.ranges.clear();
        it_empty.ranges.begin(uncap_empty.clone());
        reset_range_lookup_visits();
        assert!(Index::build(&ax_no_ranges, &mut it_empty, None, &|| false).is_ok());
        it_empty.ranges.end();
        assert_eq!(range_lookup_visits(), 0);
        assert!(
            uncap_empty.peak() < peak,
            "range-dedup scratch must exceed the role closure peak on this fixture"
        );

        let under_empty = Budget::new(
            &Limits {
                max_memory: Some(peak - 1),
                ..Limits::default()
            },
            0,
            None,
        );
        let (mut ax_no_ranges2, mut it_empty_cap) = normalize_horn(&body);
        ax_no_ranges2.ranges.clear();
        it_empty_cap.ranges.begin(under_empty);
        assert!(
            Index::build(&ax_no_ranges2, &mut it_empty_cap, None, &|| false).is_ok(),
            "same cap must succeed without ranges, proving refusal came from level 6 scratch"
        );
        it_empty_cap.ranges.end();
    }

    #[test]
    fn cardinality_polarity_admits_scratch_and_polls_seeds_and_descendants() {
        use super::super::Limits;
        use super::super::dl_card::CardAx;
        use super::super::numeric::Budget;

        let ax = Axioms::default();
        let mut it = Interner::new();
        let mut card = CardAx::default();
        card.subset_exists
            .resize(POLL_CHANGED, (0, vec![], vec![], 0));
        let mut heads = vec![NO_HEAD; POLL_CHANGED];
        let budget = Budget::new(&Limits::default(), 0, None);
        it.ranges.begin(budget.clone());
        let mark = |heads: &mut [Head], card: &CardAx, stop: &dyn Fn() -> bool| {
            mark_cardinality_heads(
                heads,
                card,
                &mut IndexScratch::new(&ax, &it, None),
                &it,
                stop,
            )
        };
        assert_eq!(mark(&mut heads, &card, &|| true), Err(Halt::Stopped));
        mark(&mut heads, &card, &|| false).unwrap();
        // Repeated seeds share one worklist slot.
        assert_eq!(budget.peak(), 4 * size_of::<Ex>());
        assert_eq!(budget.retained_storage().1, 0);

        card.subset_exists.truncate(1);
        for (i, h) in heads.iter_mut().enumerate().skip(1) {
            h.node = Node::Forall(0, (i - 1) as Ex);
        }
        card.subset_exists[0].3 = (heads.len() - 1) as Ex;
        assert_eq!(mark(&mut heads, &card, &|| true), Err(Halt::Stopped));
        assert!(!heads[1].pos);
        assert_eq!(budget.retained_storage().1, 0);
        it.ranges.end();

        let tight = Budget::new(
            &Limits {
                max_memory: Some(1),
                ..Limits::default()
            },
            0,
            None,
        );
        it.ranges.begin(tight.clone());
        assert!(matches!(
            mark_cardinality_heads(
                &mut heads,
                &card,
                &mut IndexScratch::new(&ax, &it, None),
                &it,
                &|| false
            ),
            Err(Halt::Memory(_))
        ));
        assert_eq!(tight.retained_storage().1, 0);
    }

    #[test]
    fn level5_top_atmost_admits_scratch_and_polls_filtering() {
        use super::super::Limits;
        use super::super::numeric::Budget;

        let mut body = String::new();
        for k in 0..64usize {
            body.push_str(&format!(
                "FunctionalObjectProperty(:f{k})\n\
                 ObjectPropertyAssertion(:f{k} :a :b)\n"
            ));
        }
        let uncap = Budget::new(&Limits::default(), 0, None);
        let (ax, mut it_uncap) = normalize_horn(&body);
        it_uncap.ranges.begin(uncap.clone());
        let ix = Index::build(&ax, &mut it_uncap, None, &|| false).expect("uncapped level 5");
        it_uncap.ranges.end();
        assert_eq!(ix.horn.as_ref().expect("Horn index").top_atmost.len(), 64);
        let peak = uncap.peak();
        assert!(peak > 0, "level 5 scratch must be charged to the budget");
        assert_eq!(
            uncap.retained_storage().1,
            0,
            "temporary level 5 scratch must be released after Index::build"
        );

        let under = Budget::new(
            &Limits {
                max_memory: Some(peak - 1),
                ..Limits::default()
            },
            0,
            None,
        );
        let (ax_under, mut it_under) = normalize_horn(&body);
        it_under.ranges.begin(under);
        let err = Index::build(&ax_under, &mut it_under, None, &|| false);
        it_under.ranges.end();
        assert!(
            matches!(err, Err(Halt::Memory(_))),
            "cap below level 5 scratch peak must fail with Halt::Memory, got {:?}",
            err.err()
        );

        // Polling during level 5 candidate collection.
        let mut it = Interner::new();
        let mut ax_poll = Axioms {
            horn: Some(Box::default()),
            ..Axioms::default()
        };
        let r = it.object_role(&ObjectProperty::new("http://ex.org/f"));
        let atmost = it.node(Node::AtMost1(r, TOP));
        ax_poll.subs.push((TOP, atmost));
        for k in 0..POLL_WORK {
            let c = it.class(&Class::new(format!("http://ex.org/C{k}")));
            ax_poll.subs.push((TOP, c));
        }
        let polls = Cell::new(0usize);
        let err = Index::build(&ax_poll, &mut it, None, &|| {
            polls.set(polls.get() + 1);
            true
        });
        assert_eq!(
            err.err(),
            Some(Halt::Stopped),
            "level 5 candidate scan must poll stop"
        );
        assert!(polls.get() >= 1);

        // Polling during the final level 5 `told` filtering scan: keep the `TOP` prefix
        // shorter than `POLL_WORK` (just one lifted `AtMost1` entry) and follow it with
        // more than `POLL_WORK` class-to-class `told` entries so candidate collection,
        // premise scans and candidate selection finish well below `POLL_WORK` and the
        // first checkpoint falls inside the final filtering loop.
        let mut it_filter = Interner::new();
        let mut ax_filter = Axioms {
            horn: Some(Box::default()),
            ..Axioms::default()
        };
        let r_filter = it_filter.object_role(&ObjectProperty::new("http://ex.org/f"));
        let atmost_filter = it_filter.node(Node::AtMost1(r_filter, TOP));
        ax_filter.subs.push((TOP, atmost_filter));
        let classes: Vec<Ex> = (0..257usize)
            .map(|k| it_filter.class(&Class::new(format!("http://ex.org/F{k}"))))
            .collect();
        for &a in &classes {
            for &b in &classes {
                if a != b {
                    ax_filter.subs.push((a, b));
                }
            }
        }
        assert!(ax_filter.subs.len() > POLL_WORK);
        let filter_polls = Cell::new(0usize);
        let err = Index::build(&ax_filter, &mut it_filter, None, &|| {
            filter_polls.set(filter_polls.get() + 1);
            true
        });
        assert_eq!(
            err.err(),
            Some(Halt::Stopped),
            "level 5 final told filtering loop must poll stop"
        );
        assert_eq!(
            filter_polls.get(),
            1,
            "first stop poll must occur inside the final filtering loop"
        );
    }

    #[test]
    fn level5_top_atmost_keeps_charge_through_dt_index_admission() {
        use super::super::Limits;
        use super::super::dtcheck::{
            atoms::{DtKey, DtRun, Stop},
            comp::Comps,
            range::{Defs, Ranges as DtRanges},
        };
        use super::super::numeric::Budget;
        use crate::model::{AxiomKind, Class, ClassExpression, DataProperty, DataRange, Datatype};
        use crate::vocab;

        let trigger = Class::new("http://ex.org/Trigger");
        let dp = DataProperty::new("http://ex.org/dp");
        let dt_axiom = AxiomKind::SubClassOf(
            ClassExpression::Class(trigger.clone()),
            ClassExpression::DataAllValuesFrom(
                vec![dp.clone()],
                DataRange::Datatype(Datatype::new(vocab::XSD_INTEGER)),
            ),
        );
        let comps = Comps::of(&[&dt_axiom], &Defs::default(), &|| false).expect("checker comps");
        assert!(comps.checker(&dp), "fixture property must use checker");

        let mut atmost_body = String::new();
        for k in 0..64usize {
            atmost_body.push_str(&format!(
                "FunctionalObjectProperty(:f{k})\n\
                 ObjectPropertyAssertion(:f{k} :a :b)\n"
            ));
        }
        let horn_only_body = "SubClassOf(:Trigger ObjectAllValuesFrom(:other :C))\n";

        let run = |with_atmost: bool, with_dt: bool, limits: &Limits| {
            let (mut ax, mut it) = normalize_horn(if with_atmost {
                &atmost_body
            } else {
                horn_only_body
            });
            if with_dt {
                let target = it.class(&trigger);
                let role = it.role(RoleName::Data(dp.clone()));
                let atom = it.dt.id(DtKey {
                    role,
                    at_least: true,
                    n: 2,
                    range: DtRanges::FULL,
                });
                ax.subs.push((it.node(Node::DtAtom(atom)), target));
                it.dt_run = Some(Box::new(DtRun {
                    comps: comps.clone(),
                    defs: Defs::default(),
                    stop: Stop::default(),
                    budget: None,
                    stopped: None,
                }));
            }
            let budget = Budget::new(limits, 0, None);
            it.ranges.begin(budget.clone());
            let res = Index::build(&ax, &mut it, None, &|| false);
            it.ranges.end();
            assert_eq!(
                budget.retained_storage().1,
                0,
                "level 5 top_atmost scratch guard must drop when Index::build returns"
            );
            res.map(|ix| {
                let top_bytes = ix.horn.as_ref().map_or(0, |h| {
                    h.top_atmost.capacity() * std::mem::size_of::<(Role, Ex)>()
                });
                let dt_bytes = ix.dt.as_ref().map(|d| d.bytes());
                (budget.peak(), top_bytes, dt_bytes)
            })
        };

        let (l5_peak, top_bytes, l5_dt) =
            run(true, false, &Limits::default()).expect("uncapped level 5 alone");
        assert!(top_bytes > 0, "level 5 must lift non-empty top_atmost");
        assert!(l5_dt.is_none());

        let (dt_peak, dt_only_top, dt_bytes) =
            run(false, true, &Limits::default()).expect("uncapped dt_index alone");
        assert_eq!(dt_only_top, 0);
        assert!(dt_bytes.is_some_and(|b| b > 0));

        let (both_peak, both_top_bytes, both_dt_bytes) =
            run(true, true, &Limits::default()).expect("uncapped level 5 + dt_index");
        assert_eq!(both_top_bytes, top_bytes);
        assert!(both_dt_bytes.is_some());
        let single_phase_cap = l5_peak.max(dt_peak);
        assert!(
            both_peak >= dt_peak + top_bytes,
            "dt_index admission must overlap live top_atmost capacity ({top_bytes}): \
             dt_peak={dt_peak}, l5_peak={l5_peak}, both_peak={both_peak}"
        );
        assert!(
            both_peak > single_phase_cap,
            "combined peak ({both_peak}) must exceed each individual phase ({single_phase_cap})"
        );

        let capped = |max_memory| Limits {
            max_memory: Some(max_memory),
            ..Limits::default()
        };
        assert!(
            run(true, false, &capped(single_phase_cap)).is_ok(),
            "cap {single_phase_cap} must admit level 5 individually"
        );
        assert!(
            run(false, true, &capped(single_phase_cap)).is_ok(),
            "cap {single_phase_cap} must admit dt_index individually"
        );
        let overlap = run(true, true, &capped(single_phase_cap));
        assert!(
            matches!(overlap, Err(Halt::Memory(_))),
            "cap {single_phase_cap} must refuse simultaneous top_atmost + dt_index overlap, got {:?}",
            overlap.err()
        );
        let tight = run(true, true, &capped(both_peak - 1));
        assert!(
            matches!(tight, Err(Halt::Memory(_))),
            "cap one byte below combined peak ({}) must fail with Halt::Memory, got {:?}",
            both_peak - 1,
            tight.err()
        );
        assert!(
            run(true, true, &capped(both_peak)).is_ok(),
            "cap at exact combined peak ({both_peak}) must succeed"
        );
    }

    #[test]
    fn holder_blocks_build_and_sort_poll_cancellation_every_32_entries() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // One holder with 128 pure universals with inverses: large enough to trigger the
        // polled heapsort (> 32) on both `all` and `r4`, while far below `POLL_WORK` (65_536).
        let n = 128usize;
        let mut body = String::new();
        for k in 0..n {
            body.push_str(&format!(
                "InverseObjectProperties(:r{k} :ri{k})\n\
                 SubClassOf(:H ObjectAllValuesFrom(:r{k} :F{k}))\n"
            ));
        }
        let (ax, mut it_full) = normalize_horn(&body);

        // Baseline: count total `stop()` polls across a complete `Index::build`.
        let total_polls = AtomicUsize::new(0);
        let ix = Index::build(&ax, &mut it_full, None, &|| {
            total_polls.fetch_add(1, Ordering::Relaxed);
            false
        })
        .unwrap();
        let h_ex = it_full.class(&Class::new("http://ex.org/H"));
        let hi = ix.horn.as_ref().expect("horn index");
        assert_eq!(hi.blocks.r3_of(h_ex).len(), n);
        assert_eq!(hi.blocks.r4_of(h_ex).len(), n);
        let baseline_polls = total_polls.load(Ordering::Relaxed);
        // Building + polled sort of 128-entry `all` and `r4` + dedup + `r3_roles` executes
        // > 800 steps -> at least 24 polls at 32-entry cadence. A list that is already in
        // order sorts in one pass of a step for each entry.
        assert!(
            baseline_polls >= 24,
            "expected >= 24 cancellation polls while building/sorting 128-entry holder block, got {baseline_polls}"
        );

        // Verify cancelling mid-build/sort (e.g. halfway through baseline polls) halts cleanly.
        let cut = baseline_polls / 2;
        let seen = AtomicUsize::new(0);
        let (ax_stop, mut it_stop) = normalize_horn(&body);
        let res = Index::build(&ax_stop, &mut it_stop, None, &|| {
            seen.fetch_add(1, Ordering::Relaxed) + 1 >= cut
        });
        assert_eq!(
            res.err(),
            Some(Halt::Stopped),
            "cancellation at poll #{cut} must halt HolderBlocks build/sort"
        );
        assert_eq!(seen.load(Ordering::Relaxed), cut);

        // Also verify `apply_absorbed` in-place partitioning preserves sorted R3 prefix,
        // `r3_roles`, and full `all` membership across first and repeated calls.
        let mut blocks = hi.blocks.clone();
        let mut flags = vec![0u8; it_full.nodes.len()];
        let f_even: Vec<Ex> = (0..n)
            .filter(|k| k % 2 == 0)
            .map(|k| it_full.class(&Class::new(format!("http://ex.org/F{k}"))))
            .collect();
        for &f in &f_even {
            flags[f as usize] |= super::super::horn::HornIx::ABSORBED;
        }
        blocks.apply_absorbed(&flags);
        let r3_after = blocks.r3_of(h_ex);
        assert_eq!(r3_after.len(), n / 2);
        assert!(r3_after.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(blocks.r3_roles_by_id(blocks.id_of(h_ex)).len(), n / 2);
        assert_eq!(blocks.all_of(h_ex).len(), n);

        // Repeat call with different absorbed set (un-absorb evens, absorb multiples of 4)
        // must re-sort the prefix in place and recover all non-absorbed entries.
        flags.fill(0);
        for k in (0..n).step_by(4) {
            let f = it_full.class(&Class::new(format!("http://ex.org/F{k}")));
            flags[f as usize] |= super::super::horn::HornIx::ABSORBED;
        }
        blocks.apply_absorbed(&flags);
        let r3_second = blocks.r3_of(h_ex);
        assert_eq!(r3_second.len(), n - n / 4);
        assert!(r3_second.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(blocks.r3_roles_by_id(blocks.id_of(h_ex)).len(), n - n / 4);
        assert_eq!(blocks.all_of(h_ex).len(), n);
    }
}

#[cfg(test)]
mod comp_factoring_tests {
    use super::*;
    use crate::classify::{Classifier, Limits};
    use crate::ofn_read;

    /// Reference eager Cartesian composition builder mirroring the pre-factoring implementation.
    struct EagerCompOracle {
        sup: Vec<Vec<Role>>,
        comp: FxHashMap<(Role, Role), Vec<Role>>,
        left: Vec<bool>,
        right: Vec<bool>,
        empty: Vec<bool>,
        linear: Vec<bool>,
        comp_fwd: FxHashMap<(Role, Role), Vec<Role>>,
    }

    impl EagerCompOracle {
        fn build(sup: &[Vec<Role>], binary: &[(Role, Role, Role)], empty: &[bool]) -> Self {
            let n = sup.len();
            let mut sub: Vec<Vec<Role>> = vec![Vec::new(); n];
            for (r, ss) in sup.iter().enumerate() {
                for &s in ss {
                    sub[s as usize].push(r as Role);
                }
            }
            let mut comp: FxHashMap<(Role, Role), Vec<Role>> = FxHashMap::default();
            let mut left = vec![false; n];
            let mut right = vec![false; n];
            for &(s1, s2, t) in binary {
                for &r1 in &sub[s1 as usize] {
                    left[r1 as usize] = true;
                    for &r2 in &sub[s2 as usize] {
                        right[r2 as usize] = true;
                        comp.entry((r1, r2)).or_default().push(t);
                    }
                }
            }
            for v in comp.values_mut() {
                let _ = minimal_roles(v, |r| sup[r as usize].as_slice(), |_| Ok::<(), ()>(()));
            }
            let mut oracle = Self {
                sup: sup.to_vec(),
                comp,
                left,
                right,
                empty: empty.to_vec(),
                linear: vec![false; n],
                comp_fwd: FxHashMap::default(),
            };
            oracle.finish_chains();
            oracle
        }

        fn sub(&self, r: Role, s: Role) -> bool {
            r == s
                || self
                    .sup
                    .get(r as usize)
                    .is_some_and(|v| v.binary_search(&s).is_ok())
        }

        fn equiv(&self, r: Role, s: Role) -> bool {
            self.sub(r, s) && self.sub(s, r)
        }

        fn comp_slice(&self, r1: Role, r2: Role) -> &[Role] {
            if !self.left.get(r1 as usize).copied().unwrap_or(false) {
                return &[];
            }
            self.comp.get(&(r1, r2)).map_or(&[], Vec::as_slice)
        }

        fn keeps_composed(&self, r1: Role, r2: Role, t: Role) -> bool {
            self.right.get(t as usize).copied().unwrap_or(false)
                && !(self.linear.get(t as usize).copied().unwrap_or(false)
                    && self.equiv(r1, t)
                    && self.equiv(r2, t))
        }

        fn finish_chains(&mut self) {
            let n = self.sup.len();
            let mut linear = vec![false; n];
            let mut right_of: FxHashMap<Role, Vec<Role>> = FxHashMap::default();
            for t in 0..n as Role {
                if self.right[t as usize] && self.comp_slice(t, t).contains(&t) {
                    right_of.insert(t, Vec::new());
                }
            }
            if !right_of.is_empty() {
                for (&(s, b), v) in &self.comp {
                    if let Some(l) = right_of.get_mut(&b)
                        && !v.is_empty()
                        && self.left[s as usize]
                    {
                        l.push(s);
                    }
                }
            }
            for (&t, lefts) in &right_of {
                let class: Vec<Role> = self.sup[t as usize]
                    .iter()
                    .copied()
                    .filter(|&s| self.sub(s, t))
                    .collect();
                let tt = self.comp_slice(t, t).to_vec();
                let uniform = class.iter().all(|&a| {
                    class
                        .iter()
                        .all(|&b| self.comp_slice(a, b) == tt.as_slice())
                });
                let covered = lefts.iter().all(|&s| {
                    let st = self.comp_slice(s, t);
                    class.iter().all(|&a| self.comp_slice(s, a) == st)
                        && st
                            .iter()
                            .all(|w| st.iter().any(|&u| self.comp_slice(u, t).contains(w)))
                });
                linear[t as usize] = uniform && covered;
            }
            self.linear = linear;
            self.rebuild_comp_fwd();
        }

        fn rebuild_comp_fwd(&mut self) {
            let mut comp_fwd: FxHashMap<(Role, Role), Vec<Role>> = FxHashMap::default();
            for (&(r1, r2), v) in &self.comp {
                let kept: Vec<Role> = v
                    .iter()
                    .flat_map(|&t| {
                        let fwd = self.keeps_composed(r1, r2, t).then_some(t);
                        let bottom = self
                            .empty
                            .get(t as usize)
                            .copied()
                            .unwrap_or(false)
                            .then_some(NO_ROLE);
                        fwd.into_iter().chain(bottom)
                    })
                    .collect();
                if !kept.is_empty() {
                    comp_fwd.insert((r1, r2), kept);
                }
            }
            self.comp_fwd = comp_fwd;
        }

        fn comp_fwd_slice(&self, r1: Role, r2: Role) -> &[Role] {
            if !self.left.get(r1 as usize).copied().unwrap_or(false) {
                return &[];
            }
            self.comp_fwd.get(&(r1, r2)).map_or(&[], Vec::as_slice)
        }

        fn without_linear(&mut self) {
            self.linear.fill(false);
            self.rebuild_comp_fwd();
        }

        /// Deferred-watch backward reachability from role `s` over `sub_of` + concrete `comp`.
        fn defer_reached(&self, s: Role) -> Vec<Role> {
            let n = self.sup.len();
            let mut sub_of: Vec<Vec<Role>> = vec![Vec::new(); n];
            for (r, ss) in self.sup.iter().enumerate() {
                for &u in ss {
                    sub_of[u as usize].push(r as Role);
                }
            }
            let mut comp_into: Vec<Vec<Role>> = vec![Vec::new(); n];
            for (&(_, r2), ts) in &self.comp {
                for &t in ts {
                    comp_into[t as usize].push(r2);
                }
            }
            for v in &mut comp_into {
                v.sort_unstable();
                v.dedup();
            }
            reach_from(s, n, &sub_of, &comp_into)
        }
    }

    fn reach_from(s: Role, n: usize, sub_of: &[Vec<Role>], comp_into: &[Vec<Role>]) -> Vec<Role> {
        let mut seen = vec![false; n];
        let mut stack = vec![s];
        let mut out = Vec::new();
        seen[s as usize] = true;
        while let Some(x) = stack.pop() {
            out.push(x);
            for &r in &sub_of[x as usize] {
                if !seen[r as usize] {
                    seen[r as usize] = true;
                    stack.push(r);
                }
            }
            for &r in &comp_into[x as usize] {
                if !seen[r as usize] {
                    seen[r as usize] = true;
                    stack.push(r);
                }
            }
        }
        out.sort_unstable();
        out
    }

    fn factored_defer_reached(roles: &Roles, s: Role) -> Vec<Role> {
        let n = roles.sup.len();
        let mut sub_of: Vec<Vec<Role>> = vec![Vec::new(); n];
        for (r, ss) in roles.sup.iter().enumerate() {
            for &u in ss {
                sub_of[u as usize].push(r as Role);
            }
        }
        let mut comp_into: Vec<Vec<Role>> = vec![Vec::new(); n];
        for row in roles.comp.rows() {
            for &t in &row.targets {
                comp_into[t as usize].push(row.right);
            }
        }
        for v in &mut comp_into {
            v.sort_unstable();
            v.dedup();
        }
        reach_from(s, n, &sub_of, &comp_into)
    }

    fn sup_closure(n: usize, edges: &[(Role, Role)]) -> Vec<Vec<Role>> {
        let mut direct: Vec<Vec<Role>> = vec![Vec::new(); n];
        for &(a, b) in edges {
            direct[a as usize].push(b);
        }
        let mut sup = Vec::with_capacity(n);
        for r in 0..n as Role {
            let mut seen = vec![false; n];
            let mut q = vec![r];
            seen[r as usize] = true;
            let mut i = 0;
            while i < q.len() {
                for &s in &direct[q[i] as usize] {
                    if !seen[s as usize] {
                        seen[s as usize] = true;
                        q.push(s);
                    }
                }
                i += 1;
            }
            q.sort_unstable();
            sup.push(q);
        }
        sup
    }

    fn assert_oracle_parity(
        sup: &[Vec<Role>],
        binary: &[(Role, Role, Role)],
        empty: &[bool],
        inv: &[Role],
        label: &str,
    ) {
        let n = sup.len();
        let (comp, left, right) = CompIndex::build(
            sup,
            binary,
            &mut |_, _| Ok::<(), ()>(()),
            &mut |_| Ok::<(), ()>(()),
            &mut || (),
            &mut |_| Ok::<(), ()>(()),
            false,
        )
        .unwrap();
        let mut roles = Roles {
            sup: sup.to_vec(),
            comp,
            left,
            right,
            empty: empty.to_vec(),
            any_empty: empty.contains(&true),
            inv: inv.to_vec(),
            ..Roles::default()
        };
        roles
            .finish_chains(
                &mut |_, _| Ok::<(), ()>(()),
                |_| Ok::<(), ()>(()),
                &mut || (),
                &mut |_| Ok::<(), ()>(()),
            )
            .unwrap();
        let mut oracle = EagerCompOracle::build(sup, binary, empty);

        assert_eq!(roles.left, oracle.left, "{label}: left flags");
        assert_eq!(roles.right, oracle.right, "{label}: right flags");
        assert_eq!(roles.linear, oracle.linear, "{label}: linear flags");
        for x in 0..n as Role {
            for y in 0..n as Role {
                assert_eq!(
                    roles.comp_vec(x, y),
                    oracle.comp_slice(x, y),
                    "{label}: comp({x}, {y})"
                );
                assert_eq!(
                    roles.comp_fwd_vec(x, y),
                    oracle.comp_fwd_slice(x, y),
                    "{label}: comp_fwd({x}, {y})"
                );
                for t in 0..n as Role {
                    assert_eq!(
                        roles.keeps_composed(x, y, t),
                        oracle.keeps_composed(x, y, t),
                        "{label}: keeps_composed({x}, {y}, {t})"
                    );
                }
            }
        }
        // Deferred watch reachability parity for every watched role.
        for s in 0..n as Role {
            assert_eq!(
                factored_defer_reached(&roles, s),
                oracle.defer_reached(s),
                "{label}: defer_reached({s})"
            );
        }
        // Uncounted roles parity across every single-role at-most mask.
        for m in 0..n as Role {
            let got = uncounted_roles(&roles, |s| s == m, true, &|| false).unwrap();
            // Oracle uncounted_roles: same role pass + check all oracle.comp values.
            let mut exp: Vec<bool> = (0..n as Role)
                .map(|r| match roles.inv(r) {
                    Some(i) => !(i == m || sup[i as usize].contains(&m)),
                    None => true,
                })
                .collect();
            let counts_back = |t: Role| !exp.get(t as usize).copied().unwrap_or(false);
            if oracle
                .comp
                .values()
                .any(|v| v.iter().any(|&t| counts_back(t)))
            {
                exp.clear();
            }
            assert_eq!(got, exp, "{label}: uncounted_roles(atmost={m})");
        }
        // `without_linear` parity.
        roles.without_linear();
        oracle.without_linear();
        assert_eq!(roles.linear, oracle.linear, "{label}: without_linear flags");
        for x in 0..n as Role {
            for y in 0..n as Role {
                assert_eq!(
                    roles.comp_fwd_vec(x, y),
                    oracle.comp_fwd_slice(x, y),
                    "{label}: without_linear comp_fwd({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn factored_matches_eager_oracle_on_cyclic_diamond_and_equivalent_hierarchies() {
        // 1. Cyclic equivalence classes + diamond hierarchy + multi-row matches + empty target.
        // Roles: 0 ~ 1 (cycle), 2 ⊑ 0, 2 ⊑ 3 (diamond), 3 ⊑ 4, 5 ~ 6 (cycle), 7 ⊑ 5,
        //        8 ⊑ 9 (target dominance: 8 strictly under 9), 10 = empty target, 11 = unused.
        let sup = sup_closure(
            12,
            &[
                (0, 1),
                (1, 0),
                (2, 0),
                (2, 3),
                (3, 4),
                (5, 6),
                (6, 5),
                (7, 5),
                (8, 9),
            ],
        );
        let binary = vec![
            (0, 0, 0),  // transitive on cycle {0, 1}
            (1, 1, 1),  // equivalent target (should keep smaller ID 0)
            (0, 5, 9),  // weaker target 9
            (3, 6, 8),  // stronger target 8 on overlapping diamond (2, 7) -> min({8, 9}) = [8]
            (4, 5, 10), // empty target 10
            (4, 0, 4),  // left-linear into 4
            (5, 5, 5),  // transitive on cycle {5, 6}
        ];
        let mut empty = vec![false; 12];
        empty[10] = true;
        let inv = vec![1, 0, 3, 2, 4, 6, 5, 7, 9, 8, 10, NO_ROLE];
        assert_oracle_parity(&sup, &binary, &empty, &inv, "cyclic_diamond");

        // 2. Non-linear transitive role: s ∘ t ⊑ w where w ∘ t does NOT yield w.
        let sup2 = sup_closure(6, &[(0, 1), (2, 3)]);
        let binary2 = vec![
            (1, 1, 1), // transitive t = 1
            (3, 1, 4), // s=3 composed with t=1 yields 4, and (4, 1) has no rule -> 1 is NOT linear
            (2, 0, 5),
        ];
        let empty2 = vec![false; 6];
        let inv2 = vec![NO_ROLE; 6];
        assert_oracle_parity(&sup2, &binary2, &empty2, &inv2, "non_linear");

        // 3. Full vs. selected Horn chains (`select_chains`) parity against eager selection.
        let sup3 = sup_closure(
            8,
            &[
                (0, 2), // sub_reg ⊑ reg
                (1, 3), // sub_reg_i ⊑ reg_i
                (4, 6), // sub_part ⊑ part
                (5, 7), // sub_part_i ⊑ part_i
            ],
        );
        let inv3 = vec![1, 0, 3, 2, 5, 4, 7, 6];
        let told_chains = vec![
            (vec![2, 6], 2), // reg ∘ part ⊑ reg (left-linear, part letter-closed)
            (vec![6, 6], 6), // part transitive
        ];
        let mut full_binary = Vec::new();
        for (ops, t) in &told_chains {
            full_binary.push((ops[0], ops[1], *t));
            let m0 = inv3[ops[1] as usize];
            let m1 = inv3[ops[0] as usize];
            let mt = inv3[*t as usize];
            full_binary.push((m0, m1, mt));
        }
        assert_oracle_parity(&sup3, &full_binary, &[false; 8], &inv3, "horn_full");

        let (full_comp, full_left, full_right) = CompIndex::build(
            &sup3,
            &full_binary,
            &mut |_, _| Ok::<(), ()>(()),
            &mut |_| Ok::<(), ()>(()),
            &mut || (),
            &mut |_| Ok::<(), ()>(()),
            false,
        )
        .unwrap();
        let full_roles = Roles {
            sup: sup3.clone(),
            comp: full_comp,
            left: full_left,
            right: full_right,
            empty: vec![false; 8],
            inv: inv3.clone(),
            ..Roles::default()
        };
        let sel = select_chains(
            &full_roles,
            &told_chains,
            &[2],
            &mut |_, _| Ok::<(), ()>(()),
            &mut |_| Ok::<(), ()>(()),
            &mut || (),
            &mut |_| Ok::<(), ()>(()),
            false,
        )
        .unwrap();
        assert_eq!(sel.composed, vec![2]);
        // Only reg ∘ part ⊑ reg is selected (not part ∘ part ⊑ part).
        let sel_binary = vec![(2, 6, 2)];
        let mut sel_roles = Roles {
            sup: sup3.clone(),
            comp: sel.comp,
            left: sel.left,
            right: sel.right,
            empty: vec![false; 8],
            inv: inv3.clone(),
            ..Roles::default()
        };
        sel_roles
            .finish_chains(
                &mut |_, _| Ok::<(), ()>(()),
                |_| Ok::<(), ()>(()),
                &mut || (),
                &mut |_| Ok::<(), ()>(()),
            )
            .unwrap();
        let sel_oracle = EagerCompOracle::build(&sup3, &sel_binary, &[false; 8]);
        assert_eq!(sel_roles.left, sel_oracle.left);
        assert_eq!(sel_roles.right, sel_oracle.right);
        assert_eq!(sel_roles.linear, sel_oracle.linear);
        for x in 0..8 as Role {
            for y in 0..8 as Role {
                assert_eq!(sel_roles.comp_vec(x, y), sel_oracle.comp_slice(x, y));
                assert_eq!(
                    sel_roles.comp_fwd_vec(x, y),
                    sel_oracle.comp_fwd_slice(x, y)
                );
            }
        }
    }

    #[test]
    fn incremental_el_same_tables_and_diff_parity() {
        let parse = |body: &str| {
            ofn_read::parse(&format!("Prefix(:=<http://ex.org/>)\nOntology(\n{body}\n)"))
                .unwrap()
                .axioms
        };
        let limits = Limits::default();

        // Base: L1 ⊑ L, R1 ⊑ R, L ∘ R ⊑ T_old, A ⊑ ∃L1.∃R1.B, ∃T_old.B ⊑ C, ∃T_strong.B ⊑ D.
        let base_body = "
            SubObjectPropertyOf(:L1 :L)
            SubObjectPropertyOf(:R1 :R)
            SubObjectPropertyOf(:T_strong :T_old)
            TransitiveObjectProperty(:P)
            SubClassOf(:A ObjectSomeValuesFrom(:L1 ObjectSomeValuesFrom(:R1 :B)))
            SubClassOf(ObjectSomeValuesFrom(:T_old :B) :C)
            SubClassOf(ObjectSomeValuesFrom(:T_strong :B) :D)
            SubClassOf(:X ObjectSomeValuesFrom(:P ObjectSomeValuesFrom(:P :Y)))
            SubClassOf(ObjectSomeValuesFrom(:P :Y) :Z)
        ";
        let add_chain = parse("SubObjectPropertyOf(ObjectPropertyChain(:L :R) :T_old)");
        let add_stronger = parse("SubObjectPropertyOf(ObjectPropertyChain(:L :R) :T_strong)");
        let add_redundant = parse("SubObjectPropertyOf(ObjectPropertyChain(:L1 :R1) :T_old)");
        let break_linear = parse(
            "SubObjectPropertyOf(ObjectPropertyChain(:S :P) :W)
             SubClassOf(:U ObjectSomeValuesFrom(:S ObjectSomeValuesFrom(:P ObjectSomeValuesFrom(:P :Y))))
             SubClassOf(ObjectSomeValuesFrom(:W :Y) :V)",
        );

        let base = parse(base_body);
        let mut inc = Classifier::of(&base);
        let r0 = inc.classify(&limits).unwrap();
        assert_eq!(
            r0.taxonomy,
            Classifier::of(&base).classify(&limits).unwrap().taxonomy
        );

        // 1. Add chain L ∘ R ⊑ T_old (incremental diff adds composition).
        inc.add(&add_chain);
        let r1 = inc.classify(&limits).unwrap();
        let mut all = base.clone();
        all.extend(add_chain.iter().cloned());
        assert_eq!(
            r1.taxonomy,
            Classifier::of(&all).classify(&limits).unwrap().taxonomy
        );

        let build_ix = |axioms: &[Axiom], it: &mut Interner| -> Index {
            let mut ax = Axioms::default();
            for a in axioms {
                assert!(normalize(&a.kind, it, &mut ax).is_none());
            }
            Index::build(&ax, it, None, &|| false).unwrap()
        };

        // 2. Add redundant chain L1 ∘ R1 ⊑ T_old (same resolved slices -> same_tables true).
        {
            let mut all_red = all.clone();
            all_red.extend(add_redundant.iter().cloned());
            let mut it = Interner::new();
            let ix1 = build_ix(&all, &mut it);
            let ix2 = build_ix(&all_red, &mut it);
            assert!(
                ix2.same_tables(&ix1),
                "redundant chain yielding identical minimal slices must satisfy same_tables"
            );
        }

        // 3. Add stronger target L ∘ R ⊑ T_strong (drops T_old from minimal targets -> fallback).
        {
            let mut all_strong = all.clone();
            all_strong.extend(add_stronger.iter().cloned());
            let mut it = Interner::new();
            let ix1 = build_ix(&all, &mut it);
            let ix2 = build_ix(&all_strong, &mut it);
            assert!(
                !ix2.same_tables(&ix1),
                "stronger target changes composition table"
            );
        }
        inc.add(&add_stronger);
        all.extend(add_stronger.iter().cloned());
        let r2 = inc.classify(&limits).unwrap();
        assert_eq!(
            r2.taxonomy,
            Classifier::of(&all).classify(&limits).unwrap().taxonomy
        );

        // 4. Break linearity on :P (linear: true -> false) and verify exact keeps_composed seeding.
        inc.add(&break_linear);
        all.extend(break_linear.iter().cloned());
        let r3 = inc.classify(&limits).unwrap();
        assert_eq!(
            r3.taxonomy,
            Classifier::of(&all).classify(&limits).unwrap().taxonomy
        );

        // 5. Remove stronger target and chain, verifying clean rollback to base.
        inc.remove(&add_stronger);
        inc.remove(&add_chain);
        let removed_all: Vec<Axiom> = all
            .into_iter()
            .filter(|a| !add_stronger.contains(a) && !add_chain.contains(a))
            .collect();
        let r4 = inc.classify(&limits).unwrap();
        assert_eq!(
            r4.taxonomy,
            Classifier::of(&removed_all)
                .classify(&limits)
                .unwrap()
                .taxonomy
        );
    }

    #[test]
    fn wide_fan_sparse_abox_stays_linear() {
        let build_and_measure = |n: usize| -> (usize, usize, usize) {
            let mut body = String::from(
                "Prefix(:=<http://ex.org/>)\nOntology(\n\
                 SubObjectPropertyOf(ObjectPropertyChain(:L :R) :T)\n\
                 SubClassOf(:A ObjectSomeValuesFrom(:L0 ObjectSomeValuesFrom(:R0 :B)))\n\
                 SubClassOf(ObjectSomeValuesFrom(:T :B) :C)\n",
            );
            for i in 0..n {
                body.push_str(&format!("SubObjectPropertyOf(:L{i} :L)\n"));
                body.push_str(&format!("SubObjectPropertyOf(:R{i} :R)\n"));
            }
            body.push(')');
            let doc = ofn_read::parse(&body).unwrap();
            let mut it = Interner::new();
            let mut ax = Axioms::default();
            for a in &doc.axioms {
                assert!(normalize(&a.kind, &mut it, &mut ax).is_none());
            }
            let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
            assert_eq!(ix.roles.comp.rows().len(), 1);
            let res = Classifier::of(&doc.axioms)
                .classify(&Limits::default())
                .unwrap();
            let a = Class(crate::model::Iri::new("http://ex.org/A").unwrap());
            let c = Class(crate::model::Iri::new("http://ex.org/C").unwrap());
            assert!(
                res.taxonomy.is_subclass(&a, &c),
                "n={n}: A ⊑ C must be derived"
            );
            (
                ix.roles.comp.logical_bytes(),
                ix.roles.logical_bytes(),
                ix.roles.comp.rows().len(),
            )
        };

        let (comp_n, roles_n, rows_n) = build_and_measure(250);
        let (comp_2n, roles_2n, rows_2n) = build_and_measure(500);
        assert_eq!(rows_n, 1);
        assert_eq!(rows_2n, 1);
        // Linear growth: doubling n must grow by ~2x, never ~4x (O(n^2)).
        assert!(
            comp_2n * 10 <= comp_n * 25,
            "CompIndex logical bytes grew super-linearly: n=250 -> {comp_n} B, n=500 -> {comp_2n} B"
        );
        assert!(
            roles_2n * 10 <= roles_n * 25,
            "Roles logical bytes grew super-linearly: n=250 -> {roles_n} B, n=500 -> {roles_2n} B"
        );
        // An eager 500x500 table would exceed 10 MiB; factored stays under 32 KiB.
        assert!(
            comp_2n < 32 * 1024,
            "factored CompIndex at n=500 should be < 32 KiB, got {comp_2n} B"
        );
    }

    #[test]
    fn wide_fan_role_disjointness_stays_linear_and_detects_clashes() {
        let run_case = |n: usize| -> (usize, usize) {
            // Horn fixture: L_0..L_{n-1} ⊑ L, R_0..R_{n-1} ⊑ R, Disjoint(L, R),
            // M ⊑ L_0 and M ⊑ R_0 (self-disjoint -> empty role -> Bad ⊑ owl:Nothing),
            // plus functional superrole F ⊒ L, R forcing a clash on Good ⊑ ∃L_0.X ⊓ ∃R_0.X ⊓ ≤1 F.⊤.
            let mut body = String::from(
                "Prefix(:=<http://ex.org/>)\nOntology(\n\
                 DisjointObjectProperties(:L :R)\n\
                 SubObjectPropertyOf(:L :F)\n\
                 SubObjectPropertyOf(:R :F)\n\
                 SubObjectPropertyOf(:M :L0)\n\
                 SubObjectPropertyOf(:M :R0)\n\
                 SubClassOf(:Bad ObjectSomeValuesFrom(:M :X))\n\
                 SubClassOf(:Good ObjectIntersectionOf(\
                     ObjectSomeValuesFrom(:L0 :X) \
                     ObjectSomeValuesFrom(:R0 :X) \
                     ObjectMaxCardinality(1 :F owl:Thing)))\n",
            );
            for i in 0..n {
                body.push_str(&format!("SubObjectPropertyOf(:L{i} :L)\n"));
                body.push_str(&format!("SubObjectPropertyOf(:R{i} :R)\n"));
            }
            body.push(')');
            let doc = ofn_read::parse(&body).unwrap();
            let kinds: Vec<&AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();
            let mut it = Interner::new();
            let mut ax = Axioms::default();
            let mut rest = Vec::new();
            for k in &kinds {
                if normalize(k, &mut it, &mut ax).is_some() {
                    rest.push(*k);
                }
            }
            let _ =
                super::super::horn::normalize(&rest, &mut it, &mut ax, None, &|| false).unwrap();
            let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
            let res = Classifier::of(&doc.axioms)
                .classify(&Limits::default())
                .unwrap();
            let bad = Class(crate::model::Iri::new("http://ex.org/Bad").unwrap());
            let good = Class(crate::model::Iri::new("http://ex.org/Good").unwrap());
            let nothing = Class::nothing();
            assert!(
                res.taxonomy.is_subclass(&bad, &nothing),
                "n={n}: self-disjoint role M must make Bad unsatisfiable"
            );
            assert!(
                res.taxonomy.is_subclass(&good, &nothing),
                "n={n}: L0/R0 clash under <=1 F must make Good unsatisfiable"
            );
            (ix.roles.clash.logical_bytes(), ix.roles.logical_bytes())
        };

        let (clash_n, roles_n) = run_case(200);
        let (clash_2n, roles_2n) = run_case(400);
        assert!(
            clash_2n * 10 <= clash_n * 25,
            "RoleDisjointIndex logical bytes grew super-linearly: n=200 -> {clash_n} B, n=400 -> {clash_2n} B"
        );
        assert!(
            roles_2n * 10 <= roles_n * 25,
            "Roles logical bytes grew super-linearly: n=200 -> {roles_n} B, n=400 -> {roles_2n} B"
        );
        assert!(
            clash_2n < 32 * 1024,
            "factored RoleDisjointIndex at n=400 should be < 32 KiB, got {clash_2n} B"
        );
    }

    #[test]
    fn role_disjoint_diagonal_collapse_and_cancellation_propagation() {
        // 1. Diagonal collapse in Tier D:
        //    - AsymmetricObjectProperty(:asym) collapses :asym and inv(:asym) to SelfLoop(:asym) ⊑ ⊥.
        //    - DisjointObjectProperties(:rep :rep :other) collapses repeated :rep to SelfLoop(:rep) ⊑ ⊥.
        //    - Wide DisjointObjectProperties(:d0 .. :d99) projects to a single ax.disjoint group (linear).
        let mut body = String::from(
            "Prefix(:=<http://ex.org/>)\nOntology(\n\
             SubClassOf(:Trigger ObjectUnionOf(:U1 :U2))\n\
             AsymmetricObjectProperty(:asym)\n\
             SubClassOf(:HasAsym ObjectHasSelf(:asym))\n\
             DisjointObjectProperties(:rep :rep :other)\n\
             SubClassOf(:HasRep ObjectHasSelf(:rep))\n\
             DisjointObjectProperties(",
        );
        for i in 0..100 {
            body.push_str(&format!(":d{i} "));
        }
        body.push_str(
            ")\n\
             SubClassOf(:BothSelf ObjectIntersectionOf(ObjectHasSelf(:d0) ObjectHasSelf(:d99)))\n)",
        );
        let doc = ofn_read::parse(&body).unwrap();
        let res = Classifier::of(&doc.axioms)
            .classify(&Limits::default())
            .unwrap();
        let nothing = Class::nothing();
        for name in ["HasAsym", "HasRep", "BothSelf"] {
            let c = Class(crate::model::Iri::new(format!("http://ex.org/{name}")).unwrap());
            assert!(
                res.taxonomy.is_subclass(&c, &nothing),
                "{name} must be unsatisfiable via diagonal collapse"
            );
        }

        // 2. Cancellation during `clashes_polled` propagates `None` (never `Some(false)`).
        // Put the shared group `(98, 99)` AFTER 40 non-matching groups for both 98 and 99 so
        // the sorted posting scan traverses misses before reaching the match.
        let sup: Vec<Vec<Role>> = (0..100 as Role).map(|r| vec![r]).collect();
        let mut groups = Vec::new();
        for k in 0..40 as Role {
            groups.push(role_disjoint_pair(k, 98));
            groups.push(role_disjoint_pair(40 + k, 99));
        }
        groups.push(role_disjoint_pair(98, 99));
        let idx = RoleDisjointIndex::build(
            &groups,
            &sup,
            &[],
            &mut |_, _| Ok::<(), ()>(()),
            &mut |_| Ok::<(), ()>(()),
            &mut || (),
            &mut |_| Ok::<(), ()>(()),
            false,
        )
        .unwrap();
        assert_eq!(idx.clashes_polled(98, 99, |_| true), Some(true));
        let mut ticks = 0usize;
        assert_eq!(
            idx.clashes_polled(98, 99, |w| {
                ticks += w;
                ticks < 3
            }),
            None,
            "interrupted clash lookup must return None, never Some(false)"
        );
    }

    #[test]
    fn comp_lookup_refusal_and_cancellation_propagate() {
        // Roles 0..8 are declared left operands A_i, 8..16 are declared right operands B_i,
        // 16..24 are targets T_i, 24 is concrete left L ⊑ A_0..A_7, 25 is concrete right R ⊑ B_0..B_7.
        // Resolving (L, R) hits 8 rows -> allocates `targets`, `dropped`, and `fwd`.
        let mut sup: Vec<Vec<Role>> = (0..26 as Role).map(|r| vec![r]).collect();
        sup[24] = (0..8 as Role).chain(std::iter::once(24)).collect();
        sup[25] = (8..16 as Role).chain(std::iter::once(25)).collect();
        let mut binary = Vec::new();
        for i in 0..8 as Role {
            binary.push((i, 8 + i, 16 + i));
        }
        // Make T_0..T_7 forward-kept by making them right operands of a dummy chain.
        binary.push((0, 16, 16));
        let (comp, left, right) = CompIndex::build(
            &sup,
            &binary,
            &mut |_, _| Ok::<(), ()>(()),
            &mut |_| Ok::<(), ()>(()),
            &mut || (),
            &mut |_| Ok::<(), ()>(()),
            false,
        )
        .unwrap();
        let roles = Roles {
            sup,
            comp,
            left,
            right,
            empty: vec![false; 26],
            ..Roles::default()
        };

        // Sanity: unbounded resolution succeeds with all 8 targets.
        let mut ok_scratch = CompScratch::default();
        let got = roles
            .comp_with_fallible(
                24,
                25,
                &mut ok_scratch,
                |_, _| Ok::<(), &'static str>(()),
                |_| Ok::<(), &'static str>(()),
            )
            .unwrap();
        assert_eq!(got, &[16, 17, 18, 19, 20, 21, 22, 23]);

        // 1. Memory refusal on `targets` / `dropped` / `fwd` propagates Err("mem"), never Ok(&[]).
        for fail_at in 1..=3 {
            let mut scratch = CompScratch::default();
            let mut grants = 0usize;
            let res = roles.comp_fwd_into_fallible(
                24,
                25,
                &mut scratch,
                |bytes, grow| {
                    if grow && bytes > 0 {
                        grants += 1;
                        if grants >= fail_at {
                            return Err("mem");
                        }
                    }
                    Ok(())
                },
                |_| Ok(()),
            );
            assert_eq!(
                res,
                Err("mem"),
                "refusal on growth #{fail_at} must propagate Err(\"mem\")"
            );
        }

        // 2. Cancellation during posting traversal & target reduction propagates Err("cancel").
        let mut total_ticks = 0usize;
        let mut scratch = CompScratch::default();
        roles
            .comp_fwd_into_fallible(
                24,
                25,
                &mut scratch,
                |_, _| Ok::<(), &'static str>(()),
                |w| {
                    total_ticks += w;
                    Ok(())
                },
            )
            .unwrap();
        assert!(
            total_ticks >= 16,
            "multi-row lookup must bill traversal and reduction work (got {total_ticks})"
        );
        for stop_at in [1, total_ticks / 2, total_ticks] {
            let mut scratch = CompScratch::default();
            let mut seen = 0usize;
            let res = roles.comp_fwd_into_fallible(
                24,
                25,
                &mut scratch,
                |_, _| Ok(()),
                |w| {
                    seen += w;
                    if seen >= stop_at {
                        Err("cancel")
                    } else {
                        Ok(())
                    }
                },
            );
            assert_eq!(
                res,
                Err("cancel"),
                "cancellation at tick {stop_at}/{total_ticks} must propagate Err(\"cancel\")"
            );
        }
    }

    #[test]
    fn tier_d_rdis_build_refusal_and_pre_admission() {
        // 1. Direct `RoleDisjointIndex::build`: immediate refusal on first admission,
        //    and exact live-bytes match against `bytes_poll` on full build.
        let n = 64usize;
        let sup: Vec<Vec<Role>> = (0..n as Role).map(|r| vec![r]).collect();
        let inv: Vec<Role> = (0..n as Role).map(|r| (n as Role - 1) - r).collect();
        let group: RoleDisjointGroup = (0..32 as Role).map(|r| (r, false)).collect();
        let mut first_admit = false;
        let refused = RoleDisjointIndex::build(
            std::slice::from_ref(&group),
            &sup,
            &inv,
            &mut |bytes, grow| {
                if grow && bytes > 0 {
                    first_admit = true;
                    return Err("oom");
                }
                Ok(())
            },
            &mut |_| Ok(()),
            &mut || "overflow",
            &mut |_| Ok(()),
            true,
        );
        assert!(first_admit);
        assert_eq!(refused, Err("oom"));

        let mut live = 0usize;
        let built = RoleDisjointIndex::build(
            std::slice::from_ref(&group),
            &sup,
            &inv,
            &mut |bytes, grow| {
                if grow {
                    live = live.saturating_add(bytes);
                } else {
                    live = live.saturating_sub(bytes);
                }
                Ok::<(), &'static str>(())
            },
            &mut |_| Ok(()),
            &mut || "overflow",
            &mut |_| Ok(()),
            true,
        )
        .unwrap();
        let retained = built
            .bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap();
        assert_eq!(
            live, retained,
            "all temporary build buffers in RoleDisjointIndex::build must be released cleanly"
        );

        // 2. Full Tier D `Index::build` with wide `DisjointObjectProperties`:
        //    must refuse with `Halt::Memory` under a tight budget and `Halt::Stopped` on stop.
        let mut body = String::from(
            "Prefix(:=<http://ex.org/>)\nOntology(\n\
             SubClassOf(:A ObjectUnionOf(:B :C))\n\
             SubClassOf(:A ObjectMaxCardinality(1 :r0 owl:Thing))\n\
             DisjointObjectProperties(",
        );
        for i in 0..300 {
            body.push_str(&format!(":r{i} "));
        }
        body.push_str(")\n)");
        let doc = ofn_read::parse(&body).unwrap();
        let kinds: Vec<&AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let (_, dl_ax) = super::super::dl_norm::normalize(
            &kinds,
            &mut it,
            &mut ax,
            None,
            &|| false,
            super::super::dl_norm::Allowed {
                counting: true,
                ..super::super::dl_norm::Allowed::default()
            },
        )
        .unwrap()
        .unwrap();
        assert!(!dl_ax.rdis.is_empty());
        ax.dl = Some(Box::new(dl_ax));

        let ix_full = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let dx_full = ix_full.dl.as_deref().unwrap();
        let rdis_bytes = dx_full
            .rdis
            .bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap();
        assert!(rdis_bytes > 4096);

        // Tight budget that allows base roles/index but refuses Tier D `rdis` construction.
        let base_without_rdis = ix_full.bytes().saturating_sub(rdis_bytes);
        let tight = base_without_rdis.saturating_add(rdis_bytes / 4);
        let budget = super::super::numeric::Budget::new(
            &Limits {
                max_memory: Some(tight),
                ..Limits::default()
            },
            0,
            None,
        );
        it.ranges.budget = Some(budget);
        let mem_res = Index::build(&ax, &mut it, Some(tight), &|| false);
        it.ranges.budget = None;
        assert!(
            matches!(mem_res, Err(Halt::Memory(_))),
            "Tier D rdis build under tight memory limit must return Halt::Memory"
        );

        // Cooperative stop during Tier D `rdis` construction returns `Halt::Stopped`.
        let polls = std::sync::atomic::AtomicUsize::new(0);
        let stop_after = || polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 2;
        let stop_res = Index::build(&ax, &mut it, None, &stop_after);
        assert!(
            matches!(stop_res, Err(Halt::Stopped)),
            "Tier D rdis build must observe cooperative stop"
        );
    }

    #[test]
    fn clashes_polled_polls_non_participating_roles() {
        let sup: Vec<Vec<Role>> = (0..4 as Role).map(|r| vec![r]).collect();
        let idx = RoleDisjointIndex::build(
            &[role_disjoint_pair(0, 1)],
            &sup,
            &[],
            &mut |_, _| Ok::<(), ()>(()),
            &mut |_| Ok::<(), ()>(()),
            &mut || (),
            &mut |_| Ok::<(), ()>(()),
            false,
        )
        .unwrap();
        // Roles 2 and 3 have signature 0 (no disjointness projection) yet must still bill `poll(1)`.
        let mut units = 0usize;
        assert_eq!(
            idx.clashes_polled(2, 3, |w| {
                units += w;
                true
            }),
            Some(false)
        );
        assert!(units >= 1);
        assert_eq!(
            idx.clashes_polled(2, 3, |_| false),
            None,
            "stopped poll on unprojected roles must return None, never Some(false)"
        );
    }

    #[test]
    fn incremental_el_sparse_comp_diff_and_range_edit_stay_linear() {
        // 300 unrelated chains a_i ∘ b_i ⊑ c_i: Cartesian product of joint signatures is 90,000,
        // while sparse reachable pairs are only ~300.
        let n = 300usize;
        let mut base = String::from("Prefix(:=<http://ex.org/>)\nOntology(\n");
        for i in 0..n {
            base.push_str(&format!(
                "SubObjectPropertyOf(ObjectPropertyChain(:a{i} :b{i}) :c{i})\n"
            ));
        }
        base.push_str(
            "SubClassOf(:S ObjectSomeValuesFrom(:a0 :M))\n\
             SubClassOf(:M ObjectSomeValuesFrom(:b0 :E))\n\
             SubClassOf(ObjectSomeValuesFrom(:c0 :E) :Goal)\n",
        );
        let mut base_src = base.clone();
        base_src.push(')');
        let base_doc = ofn_read::parse(&base_src).unwrap();

        let mut range_edit_src = base.clone();
        range_edit_src.push_str("ObjectPropertyRange(:c0 :Rng)\n)");
        let range_doc = ofn_read::parse(&range_edit_src).unwrap();

        let mut chain_edit_src = base;
        chain_edit_src.push_str("SubObjectPropertyOf(ObjectPropertyChain(:a0 :b0) :extra)\n)");
        let chain_doc = ofn_read::parse(&chain_edit_src).unwrap();

        // 1. Incremental range-only edit agrees with fresh classification.
        let limits = Limits::default();
        let mut sat = super::super::Saturation::new();
        let base_refs: Vec<&AxiomKind> = base_doc.axioms.iter().map(|a| &a.kind).collect();
        sat.classify(&base_refs, None, &limits).unwrap();
        let range_refs: Vec<&AxiomKind> = range_doc.axioms.iter().map(|a| &a.kind).collect();
        let inc_range = sat.classify(&range_refs, None, &limits).unwrap();
        let mut fresh = super::super::Saturation::new();
        let fresh_range = fresh.classify(&range_refs, None, &limits).unwrap();
        assert_eq!(inc_range.taxonomy, fresh_range.taxonomy);

        // 2. Sparse joint-pair iteration on a 1-chain edit visits O(N) pairs, not O(N^2).
        let build_ix = |axioms: &[crate::model::Axiom]| {
            let mut it = Interner::new();
            let mut ax = Axioms::default();
            for a in axioms {
                assert!(normalize(&a.kind, &mut it, &mut ax).is_none());
            }
            Index::build(&ax, &mut it, None, &|| false).unwrap()
        };
        let old_ix = build_ix(&base_doc.axioms);
        let new_ix = build_ix(&chain_doc.axioms);
        let old_n = old_ix.roles.sup.len();
        let mut jl: Vec<(u32, u32)> = (0..old_n as Role)
            .map(|r| {
                (
                    old_ix.roles.comp.left_sig_of(r),
                    new_ix.roles.comp.left_sig_of(r),
                )
            })
            .filter(|&p| p != (0, 0))
            .collect();
        jl.sort_unstable();
        jl.dedup();
        let mut jr: Vec<(u32, u32)> = (0..old_n as Role)
            .map(|r| {
                (
                    old_ix.roles.comp.right_sig_of(r),
                    new_ix.roles.comp.right_sig_of(r),
                )
            })
            .filter(|&p| p != (0, 0))
            .collect();
        jr.sort_unstable();
        jr.dedup();
        assert!(jl.len() >= n && jr.len() >= n);
        let mut visited = 0usize;
        CompIndex::for_each_sparse_joint_pair(
            &old_ix.roles.comp,
            &new_ix.roles.comp,
            &jl,
            &jr,
            &mut |_, _| Ok::<(), ()>(()),
            &mut |_| Ok(()),
            &mut || (),
            |_, _| {
                visited += 1;
                Ok(true)
            },
        )
        .unwrap();
        assert!(
            visited <= n + 10,
            "sparse joint-pair iteration must stay O(N) (~{n}), visited {visited} vs Cartesian {}",
            jl.len() * jr.len()
        );
    }

    #[test]
    fn checked_csr_offset_and_u32_narrowing_overflow() {
        assert_eq!(
            build_csr_offs(&[u32::MAX, 1], &mut || "overflow"),
            Err("overflow")
        );
        assert_eq!(
            build_csr_offs(&[u32::MAX / 2 + 1, u32::MAX / 2 + 1], &mut || "overflow"),
            Err("overflow")
        );
        assert_eq!(
            build_csr_offs(&[3, 5, 2], &mut || "overflow"),
            Ok(vec![0, 3, 8, 10])
        );
        assert_eq!(
            checked_u32_len(u32::MAX as usize + 1, &mut || "overflow"),
            Err("overflow")
        );
        assert_eq!(
            checked_u32_len(u32::MAX as usize, &mut || "overflow"),
            Ok(u32::MAX)
        );
        assert_eq!(
            checked_add_u32(u32::MAX, 1, &mut || "overflow"),
            Err("overflow")
        );
        assert_eq!(
            checked_mul_usize(usize::MAX, 2, &mut || "overflow"),
            Err("overflow")
        );
        assert_eq!(
            checked_add_usize(usize::MAX, 1, &mut || "overflow"),
            Err("overflow")
        );
    }

    #[test]
    fn uncounted_roles_comp_refusal_and_cancellation() {
        // Roles 0..8 are declared left operands, 8..16 are declared right operands,
        // 16..24 are targets (none counted), 24 is under 0..8 and 25 is under 8..16,
        // and we declare row (24, 25) -> 16 plus (i, 8+i) -> 16+i so resolving row (24, 25)
        // in `uncounted_roles_with` hits multi-row overlap and grows `CompScratch`.
        let mut sup: Vec<Vec<Role>> = (0..26 as Role).map(|r| vec![r]).collect();
        sup[24] = (0..8 as Role).chain(std::iter::once(24)).collect();
        sup[25] = (8..16 as Role).chain(std::iter::once(25)).collect();
        let mut binary = Vec::new();
        for i in 0..8 as Role {
            binary.push((i, 8 + i, 16 + i));
        }
        binary.push((24, 25, 16));
        let (comp, left, right) = CompIndex::build(
            &sup,
            &binary,
            &mut |_, _| Ok::<(), ()>(()),
            &mut |_| Ok::<(), ()>(()),
            &mut || (),
            &mut |_| Ok::<(), ()>(()),
            false,
        )
        .unwrap();
        let mut inv = vec![NO_ROLE; 26];
        inv[0] = 1;
        inv[1] = 0;
        let roles = Roles {
            sup,
            inv,
            comp,
            left,
            right,
            empty: vec![false; 26],
            ..Roles::default()
        };

        // 1. Normal completion releases all CompScratch bytes (`live == 0`).
        let mut live = 0usize;
        let mut peak = 0usize;
        let mut total_ticks = 0usize;
        let table = uncounted_roles_with(
            &roles,
            |s| s == 1,
            true,
            &mut |bytes, grow| {
                if grow {
                    live = live.saturating_add(bytes);
                    peak = peak.max(live);
                } else {
                    live = live.saturating_sub(bytes);
                }
                Ok::<(), Halt>(())
            },
            &mut |w| {
                total_ticks += w;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(table.len(), 26);
        assert!(!table[0], "role 0 whose inverse 1 is counted must count");
        assert!(
            peak > 0,
            "multi-row resolution in uncounted_roles_with must admit CompScratch"
        );
        assert_eq!(live, 0, "uncounted_roles_with must release scratch on Ok");

        // 2. Memory refusal inside `comp_with_fallible` propagates Halt::Memory and releases scratch.
        for fail_at in 1..=2 {
            let mut live = 0usize;
            let mut grants = 0usize;
            let res = uncounted_roles_with(
                &roles,
                |s| s == 1,
                true,
                &mut |bytes, grow| {
                    if grow && bytes > 0 {
                        grants += 1;
                        if grants >= fail_at {
                            return Err(Halt::Memory(live.saturating_add(bytes)));
                        }
                        live = live.saturating_add(bytes);
                    } else if !grow {
                        live = live.saturating_sub(bytes);
                    }
                    Ok(())
                },
                &mut |_| Ok(()),
            );
            assert!(
                matches!(res, Err(Halt::Memory(_))),
                "refusal on growth #{fail_at} must propagate Halt::Memory"
            );
            assert_eq!(
                live, 0,
                "uncounted_roles_with must release prior scratch on Err(Memory)"
            );
        }

        // 3. Cancellation inside `comp_with_fallible` propagates Halt::Stopped and releases scratch.
        assert!(total_ticks > 32);
        for stop_at in [total_ticks / 2, total_ticks - 1] {
            let mut live = 0usize;
            let mut seen = 0usize;
            let res = uncounted_roles_with(
                &roles,
                |s| s == 1,
                true,
                &mut |bytes, grow| {
                    if grow {
                        live = live.saturating_add(bytes);
                    } else {
                        live = live.saturating_sub(bytes);
                    }
                    Ok(())
                },
                &mut |w| {
                    seen += w;
                    if seen >= stop_at {
                        Err(Halt::Stopped)
                    } else {
                        Ok(())
                    }
                },
            );
            assert_eq!(
                res,
                Err(Halt::Stopped),
                "cancellation at tick {stop_at}/{total_ticks} must propagate Halt::Stopped"
            );
            assert_eq!(
                live, 0,
                "uncounted_roles_with must release scratch on Err(Stopped)"
            );
        }

        // 4. End-to-end Horn ontology with AtMost1 + multi-row chains propagates Error::Cancelled
        //    on cooperative stop.
        let mut body = String::from(
            "Prefix(:=<http://ex.org/>)\nOntology(\n\
             SubClassOf(:A ObjectMaxCardinality(1 :counted owl:Thing))\n\
             InverseObjectProperties(:counted :counted_inv)\n",
        );
        for i in 0..12 {
            body.push_str(&format!(
                "SubObjectPropertyOf(:l_sub :l{i})\n\
                 SubObjectPropertyOf(:r_sub :r{i})\n\
                 SubObjectPropertyOf(ObjectPropertyChain(:l{i} :r{i}) :t{i})\n"
            ));
        }
        body.push_str("SubObjectPropertyOf(ObjectPropertyChain(:l_sub :r_sub) :t0)\n)");
        let doc = ofn_read::parse(&body).unwrap();
        let kinds: Vec<&AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut sat = super::super::Saturation::new();
        let res = sat.classify(
            &kinds,
            None,
            &Limits {
                cancelled: Some(std::sync::Arc::new(|| true)),
                ..Limits::default()
            },
        );
        assert!(matches!(res, Err(super::super::Error::Cancelled)));
    }

    #[test]
    fn select_chains_pre_admits_all_buffers_dedups_and_releases_under_tight_budget() {
        // Build a role hierarchy with 64 binary chains plus 32 seeds that all share the same
        // 64-chain closure. Bitmask deduplication keeps `picked` O(chains / 8) instead of
        // O(seeds * chains), pre-admits all temporary buffers, and releases them on exit.
        let n_chains = 64usize;
        let n_seeds = 32usize;
        // Roles:
        // 0..2*n_chains: pairs (2*i, 2*i+1) of mutually inverse chain roles, chained so
        //   r_{i+1} ∘ r_{i+1} ⊑ r_i (Wait: use distinct operands so closure walks all chains).
        // Let chain i be: r_{i+1} ∘ s_i ⊑ r_i for i in 0..n_chains.
        // Seeds are n_seeds subroles of r_0 (all pulling the entire 64-chain closure).
        let base_r = 0 as Role;
        let base_s = (n_chains + 1) as Role;
        let base_seed = base_s + n_chains as Role;
        let total_roles = base_seed as usize + n_seeds;
        // Make every role its own inverse (symmetric) so mirrors are also created & deduped.
        let inv: Vec<Role> = (0..total_roles as Role).collect();
        let mut edges = Vec::new();
        for sd in 0..n_seeds as Role {
            // Seed `base_seed + sd` is a superrole of `r_0` so `roles.sub(r_0, seed)` is true!
            edges.push((base_r, base_seed + sd));
        }
        let sup = sup_closure(total_roles, &edges);
        let mut told_chains = Vec::with_capacity(n_chains);
        for i in 0..n_chains as Role {
            told_chains.push((vec![base_r + i + 1, base_s + i], base_r + i));
        }
        let seeds: Vec<Role> = (0..n_seeds as Role).map(|sd| base_seed + sd).collect();
        let roles = Roles {
            sup,
            inv,
            empty: vec![false; total_roles],
            ..Roles::default()
        };

        // 1. Unbounded run: verify exact release of all temporary buffers and bounded peak.
        let mut live = 0usize;
        let mut peak = 0usize;
        let mut grants = 0usize;
        let mut total_ticks = 0usize;
        let sel = select_chains(
            &roles,
            &told_chains,
            &seeds,
            &mut |bytes, grow| {
                if grow && bytes > 0 {
                    grants += 1;
                    live = live.saturating_add(bytes);
                    peak = peak.max(live);
                } else if !grow {
                    live = live.saturating_sub(bytes);
                }
                Ok::<(), &'static str>(())
            },
            &mut |_| Ok(()),
            &mut || "overflow",
            &mut |w| {
                total_ticks += w;
                Ok(())
            },
            true,
        )
        .unwrap();
        eprintln!(
            "Horn chain selection: {total_ticks} charged steps, peak {peak} bytes, retained {live}"
        );
        assert_eq!(sel.composed.len(), n_seeds);
        assert_eq!(sel.comp.rows().len(), n_chains * 2);
        let retained = sel
            .comp
            .bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap()
            .saturating_add(sel.left.capacity())
            .saturating_add(sel.right.capacity())
            .saturating_add(super::super::vec_bytes(&sel.composed));
        assert_eq!(
            live, retained,
            "select_chains must release all temporary buffers (chains, masks, need, selected_binary)"
        );
        // Without deduplication, `picked` would have pushed 32 * 128 = 4096 usizes (~32 KiB)
        // on top of `chains`; with bitmask deduplication peak stays strictly bounded.
        assert!(
            grants >= 5,
            "expected multiple pre-admission grants, got {grants}"
        );

        // 2. Tight-budget refusal at every grant point returns Err("oom") and leaks 0 bytes.
        for fail_at in 1..=grants {
            let mut live = 0usize;
            let mut seen_grants = 0usize;
            let res = select_chains(
                &roles,
                &told_chains,
                &seeds,
                &mut |bytes, grow| {
                    if grow && bytes > 0 {
                        seen_grants += 1;
                        if seen_grants >= fail_at {
                            return Err("oom");
                        }
                        live = live.saturating_add(bytes);
                    } else if !grow {
                        live = live.saturating_sub(bytes);
                    }
                    Ok(())
                },
                &mut |_| Ok(()),
                &mut || "overflow",
                &mut |_| Ok(()),
                true,
            );
            assert!(
                matches!(res, Err("oom")),
                "refusal at grant #{fail_at} must propagate Err(\"oom\")"
            );
            assert_eq!(
                live, 0,
                "select_chains must release all temporary buffers on refusal at grant #{fail_at}"
            );
        }

        // 3. Cancellation mid-select_chains returns Err("cancel") and releases all buffers.
        for stop_at in [1, total_ticks / 4, total_ticks / 2, total_ticks - 1] {
            let mut live = 0usize;
            let mut ticks = 0usize;
            let res = select_chains(
                &roles,
                &told_chains,
                &seeds,
                &mut |bytes, grow| {
                    if grow {
                        live = live.saturating_add(bytes);
                    } else {
                        live = live.saturating_sub(bytes);
                    }
                    Ok(())
                },
                &mut |_| Ok(()),
                &mut || "overflow",
                &mut |w| {
                    ticks += w;
                    if ticks >= stop_at {
                        Err("cancel")
                    } else {
                        Ok(())
                    }
                },
                true,
            );
            assert!(
                matches!(res, Err("cancel")),
                "cancellation at tick {stop_at}/{total_ticks} must propagate Err(\"cancel\")"
            );
            assert_eq!(
                live, 0,
                "select_chains must release all buffers on cancellation at tick {stop_at}"
            );
        }
    }

    #[test]
    fn same_tables_with_budget_admits_csr_and_scratch_and_recovers_incrementally() {
        // Construct two Horn indexes whose `comp.rows` differ (`same_decl == false`) and whose
        // sparse comparison resolves multi-row superrole overlaps so both reverse CSR buffers
        // and `CompScratch` buffers must be admitted. Every `:t{i}` and `:t_new` sits under
        // `:t_top`, which seeds `select_chains` so all 64+1 chains stay in `roles.comp`.
        let mut base = String::from(
            "Prefix(:=<http://ex.org/>)\nOntology(\n\
             SubClassOf(:A ObjectAllValuesFrom(:guard :B))\n\
             SubClassOf(ObjectSomeValuesFrom(:t_top :X) :Y)\n\
             SubObjectPropertyOf(:t_new :t_top)\n",
        );
        for i in 0..64 {
            base.push_str(&format!(
                "SubObjectPropertyOf(:l_sub :l{i})\n\
                 SubObjectPropertyOf(:r_sub :r{i})\n\
                 SubObjectPropertyOf(ObjectPropertyChain(:l{i} :r{i}) :t{i})\n\
                 SubObjectPropertyOf(:t{i} :t_top)\n"
            ));
        }
        let mut old_src = base.clone();
        old_src.push(')');
        let mut same_src = base.clone();
        // Redundant chain `l_sub ∘ r_sub ⊑ t_top`: changes `comp.rows` (`same_decl == false`)
        // while keeping every minimal composition slice identical (`same_tables == Some(true)`).
        same_src.push_str("SubObjectPropertyOf(ObjectPropertyChain(:l_sub :r_sub) :t_top)\n)");
        let mut diff_src = base;
        diff_src.push_str("SubObjectPropertyOf(ObjectPropertyChain(:l_sub :r_sub) :t_new)\n)");

        let old_doc = ofn_read::parse(&old_src).unwrap();
        let same_doc = ofn_read::parse(&same_src).unwrap();
        let diff_doc = ofn_read::parse(&diff_src).unwrap();

        let build_on = |it: &mut Interner, axioms: &[crate::model::Axiom]| {
            let mut ax = Axioms::default();
            let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
            let mut outside: Vec<&AxiomKind> = Vec::new();
            for &k in &kinds {
                if normalize(k, it, &mut ax).is_some() {
                    outside.push(k);
                }
            }
            super::super::horn::normalize(&outside, it, &mut ax, None, &|| false).unwrap();
            Index::build(&ax, it, None, &|| false).unwrap()
        };

        let mut it = Interner::new();
        let old_ix = build_on(&mut it, &old_doc.axioms);
        let same_ix = build_on(&mut it, &same_doc.axioms);
        let diff_ix = build_on(&mut it, &diff_doc.axioms);

        // 1. Unbounded `same_tables_with_budget` succeeds, admits >0 bytes, and releases all to 0.
        let mut live = 0usize;
        let mut peak = 0usize;
        let mut grants = 0usize;
        let res = same_ix.same_tables_with_budget(
            &old_ix,
            false,
            &mut |bytes, grow| {
                if grow && bytes > 0 {
                    grants += 1;
                    live = live.saturating_add(bytes);
                    peak = peak.max(live);
                } else if !grow {
                    live = live.saturating_sub(bytes);
                }
                Ok::<(), &'static str>(())
            },
            &mut || "overflow",
            &|| false,
        );
        assert_eq!(res, Ok(Some(true)));
        assert!(
            peak > 0 && grants >= 4,
            "expected CSR + scratch admission grants"
        );
        assert_eq!(
            live, 0,
            "same_tables_with_budget must release all scratch on Ok(Some(true))"
        );

        let mut diff_live = 0usize;
        let diff_res = diff_ix.same_tables_with_budget(
            &old_ix,
            false,
            &mut |bytes, grow| {
                if grow {
                    diff_live = diff_live.saturating_add(bytes);
                } else {
                    diff_live = diff_live.saturating_sub(bytes);
                }
                Ok::<(), &'static str>(())
            },
            &mut || "overflow",
            &|| false,
        );
        assert_eq!(diff_res, Ok(Some(false)));
        assert_eq!(
            diff_live, 0,
            "same_tables_with_budget must release all scratch on Ok(Some(false))"
        );

        // 2. Tight-budget refusal at every grant point returns Err("oom") and leaks 0 bytes.
        for fail_at in 1..=grants {
            let mut live = 0usize;
            let mut seen = 0usize;
            let res = same_ix.same_tables_with_budget(
                &old_ix,
                false,
                &mut |bytes, grow| {
                    if grow && bytes > 0 {
                        seen += 1;
                        if seen >= fail_at {
                            return Err("oom");
                        }
                        live = live.saturating_add(bytes);
                    } else if !grow {
                        live = live.saturating_sub(bytes);
                    }
                    Ok(())
                },
                &mut || "overflow",
                &|| false,
            );
            assert_eq!(
                res,
                Err("oom"),
                "budget refusal at grant #{fail_at}/{grants} must return Err(\"oom\")"
            );
            assert_eq!(
                live, 0,
                "same_tables_with_budget must release all scratch on Err at grant #{fail_at}"
            );
        }

        // 3. Cooperative stop returns Ok(None) (distinct from Err) and leaks 0 bytes.
        let mut stop_live = 0usize;
        let stop_res = same_ix.same_tables_with_budget(
            &old_ix,
            false,
            &mut |bytes, grow| {
                if grow {
                    stop_live = stop_live.saturating_add(bytes);
                } else {
                    stop_live = stop_live.saturating_sub(bytes);
                }
                Ok::<(), &'static str>(())
            },
            &mut || "overflow",
            &|| true,
        );
        assert_eq!(stop_res, Ok(None));
        assert_eq!(
            stop_live, 0,
            "same_tables_with_budget must release scratch on Ok(None)"
        );

        // 4. End-to-end incremental Horn classification through `mod.rs:15679`:
        //    under a tight budget, `Saturation::classify` cleanly handles budget refusal
        //    during `same_tables_with_budget` by restarting fresh (or returning Error::Memory),
        //    and always agrees with a fresh classification when it succeeds.
        let old_refs: Vec<&AxiomKind> = old_doc.axioms.iter().map(|a| &a.kind).collect();
        let same_refs: Vec<&AxiomKind> = same_doc.axioms.iter().map(|a| &a.kind).collect();
        let mut fresh = super::super::Saturation::new();
        let fresh_out = fresh
            .classify(&same_refs, None, &Limits::default())
            .unwrap();
        let mut sat = super::super::Saturation::new();
        let base_out = sat.classify(&old_refs, None, &Limits::default()).unwrap();
        let tight_cap = base_out.stats.peak_memory.saturating_add(peak / 2);
        let inc_res = sat.classify(
            &same_refs,
            Some(super::super::Changes {
                added: &same_refs[old_refs.len()..],
                removed: &[],
            }),
            &Limits {
                max_memory: Some(tight_cap),
                ..Limits::default()
            },
        );
        match inc_res {
            Ok(out) => assert_eq!(out.taxonomy, fresh_out.taxonomy),
            Err(super::super::Error::Memory { .. }) => {}
            Err(other) => panic!("unexpected error under tight budget: {other:?}"),
        }
    }

    #[test]
    fn horn_body_exist_rewriter_keeps_b_exist_live_in_ledger() {
        use super::super::numeric::Budget;
        use std::mem::size_of;

        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let r = it.role(RoleName::Object(ObjectProperty::new("http://ex.org/be#r")));
        let mut roots = Vec::new();
        for i in 0..64usize {
            let f = it.class(&Class::new(format!("http://ex.org/be#F{i}")));
            let h = it.class(&Class::new(format!("http://ex.org/be#H{i}")));
            let ex_node = it.node(Node::Exist(r, f));
            ax.subs.push((ex_node, h));
            roots.push(ex_node);
        }
        let h_ax = super::super::horn::HornAx::default();
        let budget = Budget::new(&crate::classify::Limits::default(), 0, None);
        let base = it.bytes() + ax.bytes();
        let _ = budget.baseline(base);
        it.ranges.begin(budget.clone());

        let mut b = Builder::default();
        let tick = |_: usize| Ok::<(), Halt>(());
        let mut rw = BodyExistRewriter::new(&ax, &h_ax, &it, None, &tick).unwrap();
        let it_before = it.bytes();
        for &root in &roots {
            rw.rewrite(root, &mut it, &mut b, &tick).unwrap();
            let b_exist_bytes = b
                .exist
                .capacity()
                .saturating_mul(size_of::<(Ex, (Role, Ex))>());
            assert!(
                rw.scratch.live >= rw.live_bytes(&it, &b),
                "scratch.live ({}) must keep live b.exist ({b_exist_bytes}) charged",
                rw.scratch.live
            );
        }
        let b_exist_bytes = b
            .exist
            .capacity()
            .saturating_mul(size_of::<(Ex, (Role, Ex))>());
        let it_delta = it.bytes().saturating_sub(it_before);
        assert!(b_exist_bytes >= 64 * size_of::<(Ex, (Role, Ex))>());

        let finished = rw.finish(&it, &b);
        let markers_bytes = finished
            .markers
            .capacity()
            .saturating_mul(size_of::<(Ex, (Role, Ex, Ex))>());
        let imply_bytes = finished
            .imply
            .capacity()
            .saturating_mul(size_of::<(Ex, Ex)>());
        let guard_bytes = finished
            .scratch
            .guard
            .as_ref()
            .expect("active guard")
            .bytes();
        let expected_retained = markers_bytes + imply_bytes + b_exist_bytes + it_delta;
        assert!(
            guard_bytes >= expected_retained,
            "finished guard ({guard_bytes}) must retain markers ({markers_bytes}) + imply ({imply_bytes}) + b.exist ({b_exist_bytes}) + interner ({it_delta})"
        );
        drop(finished);
        it.ranges.end();
        assert_eq!(budget.retained_storage().1, 0);
    }

    #[test]
    fn horn_range_b_exist_growth_admits_overlap_and_retains_charge_through_heads() {
        use super::super::horn;
        use super::super::numeric::Budget;
        use std::mem::size_of;

        let n = 64usize;
        let mut ofn = String::from(
            "Prefix(:=<http://ex.org/range_grow#>)\n\
             Ontology(\n\
               InverseObjectProperties(:r :ri)\n\
               InverseObjectProperties(:s :si)\n\
               ObjectPropertyRange(:si :D)\n\
               SubClassOf(:A ObjectSomeValuesFrom(:s :B))\n\
               SubClassOf(:K0 ObjectAllValuesFrom(:ri :G0))\n",
        );
        for i in 0..n {
            ofn.push_str(&format!(
                "  SubClassOf(ObjectSomeValuesFrom(:r :F{i}) :H{i})\n"
            ));
        }
        ofn.push_str(")\n");
        let parsed = ofn_read::parse(&ofn).expect("valid OFN");
        let kinds: Vec<&AxiomKind> = parsed.axioms.iter().map(|a| &a.kind).collect();

        let prepare = |budget: Option<std::sync::Arc<Budget>>| -> (Interner, Axioms) {
            let mut it = Interner::new();
            let mut ax = Axioms::default();
            let mut outside = Vec::new();
            for &k in &kinds {
                if super::super::el_break(k).is_some() {
                    outside.push(k);
                    intern_signature(k, &mut it);
                } else {
                    let _ = normalize(k, &mut it, &mut ax);
                }
            }
            let taken = horn::normalize(&outside, &mut it, &mut ax, None, &|| false)
                .expect("horn normalize");
            assert!(taken.iter().all(|&t| t));
            assert_eq!(ax.ranges.len(), 1);
            if let Some(b) = budget {
                let base = it.bytes() + ax.bytes();
                let _ = b.baseline(base);
                it.ranges.begin(b);
            }
            (it, ax)
        };

        let exist_elem = size_of::<(Ex, (Role, Ex))>();
        let old_exist_bytes = 64 * exist_elem;
        let new_exist_bytes = 128 * exist_elem;

        // Part 1: Fill `b.exist` with 64 marker rows via `BodyExistRewriter`, finish it,
        // and force an inverse-linked range registration (`RangeDedup::add_range`) to grow
        // `b.exist` from 64 to 128. Verify:
        // (a) admitted growth records the moving-reallocation overlap peak (`old_cap + new_cap`)
        //     and raises the retained guard charge from 64 to 128 slots;
        // (b) pre-admission refusal 1 byte below the overlap peak leaves `b.exist` at
        //     capacity 64 and leaks zero scratch.
        let uncap_unit = Budget::new(&Limits::default(), 0, None);
        let (mut it_u, ax_u) = prepare(Some(uncap_unit.clone()));
        let base_u = it_u.bytes() + ax_u.bytes();
        let (roles_u, roles_guard_u) =
            roles(&ax_u, &mut it_u, None, &|| false, None, None).expect("roles table");
        let mut b_u = Builder::default();
        let mut told_u: Vec<(Ex, Ex)> = Vec::with_capacity(ax_u.subs.len());
        let tick_u = |_: usize| Ok::<(), Halt>(());
        let h_u = ax_u.horn.as_deref().expect("horn axioms");
        let mut rw_u = BodyExistRewriter::new(&ax_u, h_u, &it_u, None, &tick_u).expect("rewriter");
        for &(a, _) in &ax_u.subs {
            let neg = rw_u
                .rewrite(a, &mut it_u, &mut b_u, &tick_u)
                .expect("rewrite");
            b_u.negative_as_admit(neg, &it_u, true, Some(&mut rw_u.scratch))
                .expect("negative_as_admit");
        }
        for &(a, c) in &ax_u.subs {
            if a != c {
                told_u.push((rw_u.get(a), c));
            }
        }
        assert_eq!(b_u.exist.len(), 64);
        assert_eq!(b_u.exist.capacity(), 64);
        let FinishedBodyExist {
            imply: imply_u,
            markers: _,
            scratch: mut scratch_u,
            markers_bytes: _,
        } = rw_u.finish(&it_u, &b_u);
        told_u.extend_from_slice(&imply_u);
        let imply_u_bytes = imply_u.capacity().saturating_mul(size_of::<(Ex, Ex)>());
        drop(imply_u);
        scratch_u.release(imply_u_bytes);
        let mut range_tick_u = |_: usize| Ok::<(), Halt>(());
        let mut dedup_u = RangeDedup::new(
            &ax_u,
            &roles_u,
            &it_u,
            &b_u,
            &told_u,
            None,
            &mut range_tick_u,
        )
        .expect("range dedup");
        let (s_role_u, d_u) = ax_u.ranges[0];
        let si_u = roles_u.inv(s_role_u).expect("inverse of ranged role :s");
        let guard_before = scratch_u.guard.as_ref().expect("active guard").bytes();
        let roles_guard_u_bytes = roles_guard_u.as_ref().map_or(0, |g| g.bytes());
        let cur_before = base_u
            + roles_guard_u_bytes
            + guard_before
            + dedup_u.scratch.guard.as_ref().map_or(0, |g| g.bytes());
        dedup_u
            .add_range(
                (si_u, d_u),
                &roles_u,
                &mut it_u,
                &mut b_u,
                &mut told_u,
                &mut scratch_u,
                &mut range_tick_u,
            )
            .expect("uncapped range registration grows b.exist to 128");
        assert_eq!(b_u.exist.len(), 65);
        assert_eq!(b_u.exist.capacity(), 128);
        assert!(
            uncap_unit.peak() >= cur_before + new_exist_bytes,
            "overlap peak ({}) must cover pre-range live ({cur_before}) + new b.exist buffer ({new_exist_bytes})",
            uncap_unit.peak()
        );
        let rep_cache_bytes = super::super::dtcheck::range::map_backing_bytes(&dedup_u.rep_cache);
        drop(dedup_u);
        let guard_after = scratch_u.guard.as_ref().expect("active guard").bytes();
        assert_eq!(
            guard_after,
            guard_before + (new_exist_bytes - old_exist_bytes),
            "retained guard must grow by exact 64->128 b.exist delta"
        );
        drop(scratch_u);
        drop(roles_guard_u);
        it_u.ranges.end();
        assert_eq!(uncap_unit.retained_storage().1, 0);

        // Tight cap 1 byte below `cur_before + rep_cache_bytes + new_exist_bytes` (strictly
        // above net delta `cur_before + rep_cache_bytes + (new_exist_bytes - old_exist_bytes)`):
        // seed the post-finish retained ledger on `refuse_budget` so setup and `equiv_rep`
        // succeed and `b.negative_admit` itself refuses before reallocating `b.exist`,
        // keeping `b.exist.capacity() == 64`.
        let refuse_cap = cur_before + rep_cache_bytes + new_exist_bytes - 1;
        let refuse_limits = Limits {
            max_memory: Some(refuse_cap),
            ..Limits::default()
        };
        let refuse_budget = Budget::new(&refuse_limits, 0, None);
        let (mut it_r, ax_r) = prepare(None);
        let (roles_r, _) =
            roles(&ax_r, &mut it_r, None, &|| false, None, None).expect("roles table");
        let mut b_r = Builder::default();
        let mut told_r: Vec<(Ex, Ex)> = Vec::with_capacity(ax_r.subs.len());
        let tick_r = |_: usize| Ok::<(), Halt>(());
        let h_r = ax_r.horn.as_deref().expect("horn axioms");
        let mut rw_r = BodyExistRewriter::new(&ax_r, h_r, &it_r, None, &tick_r).expect("rewriter");
        for &(a, _) in &ax_r.subs {
            let neg = rw_r
                .rewrite(a, &mut it_r, &mut b_r, &tick_r)
                .expect("rewrite");
            b_r.negative_as_admit(neg, &it_r, true, Some(&mut rw_r.scratch))
                .expect("negative_as_admit");
        }
        for &(a, c) in &ax_r.subs {
            if a != c {
                told_r.push((rw_r.get(a), c));
            }
        }
        assert_eq!(b_r.exist.len(), 64);
        assert_eq!(b_r.exist.capacity(), 64);
        let FinishedBodyExist { imply: imply_r, .. } = rw_r.finish(&it_r, &b_r);
        told_r.extend_from_slice(&imply_r);
        drop(imply_r);
        let _ = refuse_budget.baseline(base_u);
        it_r.ranges.begin(refuse_budget.clone());
        let mut roles_guard_r = refuse_budget.scratch_guard();
        roles_guard_r
            .grow(roles_guard_u_bytes)
            .expect("roles charge fits");
        let mut scratch_r = IndexScratch::new(&ax_r, &it_r, Some(refuse_cap));
        scratch_r
            .grow(guard_before, &it_r)
            .expect("retained body_exist + 64-slot b.exist charge fits");
        let mut range_tick_r = |_: usize| Ok::<(), Halt>(());
        let mut dedup_r = RangeDedup::new(
            &ax_r,
            &roles_r,
            &it_r,
            &b_r,
            &told_r,
            Some(refuse_cap),
            &mut range_tick_r,
        )
        .expect("range dedup fits below b.exist reallocation peak");
        let (s_role_r, d_r) = ax_r.ranges[0];
        let si_r = roles_r.inv(s_role_r).expect("inverse of ranged role :s");
        let res = dedup_r.add_range(
            (si_r, d_r),
            &roles_r,
            &mut it_r,
            &mut b_r,
            &mut told_r,
            &mut scratch_r,
            &mut range_tick_r,
        );
        assert!(
            matches!(res, Err(Halt::Memory(_))),
            "expected Halt::Memory below 64->128 overlap peak ({refuse_cap}), got {res:?}"
        );
        assert_eq!(
            dedup_r.rep_cache.len(),
            1,
            "equiv_rep must succeed so refusal occurs at b.exist 64->128 pre-admission"
        );
        assert_eq!(b_r.exist.len(), 64);
        assert_eq!(
            b_r.exist.capacity(),
            64,
            "refused pre-admission must not reallocate b.exist"
        );
        assert_eq!(
            scratch_r.guard.as_ref().expect("active guard").bytes(),
            guard_before,
            "refused pre-admission must leave retained guard unchanged"
        );
        drop(dedup_r);
        drop(scratch_r);
        drop(roles_guard_r);
        it_r.ranges.end();
        assert_eq!(refuse_budget.retained_storage().1, 0);

        // Part 2: End-to-end `Index::build_for_run` verifies the updated 128-slot `b.exist`
        // capacity remains charged simultaneously with `ix.heads`.
        let probe_budget = Budget::new(&Limits::default(), 0, None);
        let (mut it_p, ax_p) = prepare(Some(probe_budget.clone()));
        let (_, probe_roles_guard) =
            roles(&ax_p, &mut it_p, None, &|| false, None, None).expect("probe roles");
        let roles_bytes = probe_roles_guard.as_ref().map_or(0, |g| g.bytes());
        drop(probe_roles_guard);
        it_p.ranges.end();

        let uncap_full = Budget::new(&Limits::default(), 0, None);
        let (mut it_f, mut ax_f) = prepare(Some(uncap_full.clone()));
        let it_bytes_before = it_f.bytes();
        let base_before = it_bytes_before + ax_f.bytes();
        let ix = Index::build_for_run(&mut ax_f, &mut it_f, None, &|| false, false, None)
            .expect("uncapped full build succeeds");
        it_f.ranges.end();
        assert_eq!(uncap_full.retained_storage().1, 0);
        assert_eq!(
            ix.horn.as_ref().expect("horn index").body_exist.len(),
            64,
            "64 marker rows"
        );
        assert_eq!(
            ix.exist.len(),
            65,
            "64 marker rows + 1 inverse-linked range exist entry"
        );
        assert_eq!(
            ix.exist_of(ix.head(TOP)).len(),
            1,
            "inverse-linked range must register Exist(inv(:si), TOP)"
        );

        let it_delta = it_f.bytes().saturating_sub(it_bytes_before);
        let retained_markers = ix
            .horn
            .as_ref()
            .expect("horn index")
            .body_exist
            .capacity()
            .saturating_mul(size_of::<(Ex, (Role, Ex, Ex))>());
        let heads_bytes = it_f.nodes.len().saturating_mul(size_of::<Head>());
        let told_min = (ax_f.subs.len() + n).saturating_mul(size_of::<(Ex, Ex)>());
        let simultaneous_floor = base_before
            + roles_bytes
            + told_min
            + heads_bytes
            + retained_markers
            + new_exist_bytes
            + it_delta;
        assert!(
            uncap_full.peak() >= simultaneous_floor,
            "peak {} must include grown 128-slot b.exist ({new_exist_bytes}) simultaneously with roles ({roles_bytes}), told ({told_min}), heads ({heads_bytes}), retained markers ({retained_markers}), and interner ({it_delta}) over base {base_before} (floor={simultaneous_floor})",
            uncap_full.peak()
        );

        let tight_cap = simultaneous_floor - 1;
        let tight_limits = Limits {
            max_memory: Some(tight_cap),
            ..Limits::default()
        };
        let tight_full = Budget::new(&tight_limits, 0, None);
        let (mut it_t, mut ax_t) = prepare(Some(tight_full.clone()));
        let err = Index::build_for_run(
            &mut ax_t,
            &mut it_t,
            Some(tight_cap),
            &|| false,
            false,
            None,
        );
        assert!(
            matches!(err, Err(Halt::Memory(_))),
            "expected Halt::Memory below simultaneous heads + 128-slot b.exist floor {tight_cap}, got {:?}",
            err.err()
        );
        it_t.ranges.end();
        assert_eq!(tight_full.retained_storage().1, 0);
    }
}
