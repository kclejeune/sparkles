//! Witnesses of the facts of a closure (spec F18 §7.1), kept with the provenance algebra
//! of F13 §5.1 ([`sparkles_incremental::prov`]).
//!
//! **What is kept.** For each fact of a closure, at most `max` supports, each a set of
//! input quads ([`FactKey`]s) from which the rules derive the fact, and a flag that says
//! whether supports may be missing. A support of a fact is the set of asserted leaves of
//! one well-founded derivation tree. The kept supports form an antichain, so no kept
//! support contains another, and they are the smallest ones a fact's evaluation saw.
//!
//! **Why sets and not counts.** F13's `why` semiring counts the derivations per support.
//! A fact in a recursive program can have infinitely many derivation trees, since a fact
//! of a cycle supports itself (F13 §4.3), so the reasoner counts each support once. In
//! that semiring addition and multiplication are those of F13, the union of supports and
//! the pairwise [`Witness::union`] of a product, and a sum also absorbs a support that
//! contains another one. The least fixed point of the rules over it is, for a positive
//! program, the set of minimal supports of each fact: the minimal sets of input quads
//! whose closure holds the fact. The reasoner reports a fact's witnesses as an
//! [`Ann::Why`] whose kept supports each count 1 and whose unknown count is 1 when the
//! fact is truncated, and [`Ann::report`] gives the minimal kept supports, smallest
//! first, as it does for a view.
//!
//! **The two rules of F13, for sets.** With the true count of a support being 1 when it
//! is a support of the fact and 0 otherwise, the rules of F13 §5.1 read as follows, and
//! every operation below keeps them.
//!
//! 1. A kept support is a support of the fact: the fact follows from its quads. It
//!    therefore never counts more than its true count.
//! 2. When a fact is not truncated (its unknown count is 0), its kept supports are
//!    exactly its minimal supports.
//!
//! **Truncation.** A fact is truncated locally when its own evaluation may have lost a
//! support. That happens when more minimal supports reach it than `max`, when a product
//! or a sum passes its working bound, when the fact has more rule instances than
//! [`MAX_INSTANCES`], when an instance holds through `noValue`, when the fact is a
//! GeoSPARQL default geometry, when the program derives facts that rule instances do not
//! show, and when a fact keeps changing in one pass. A fact is truncated when it is
//! truncated locally or a premise of one of its instances is truncated, the least such
//! assignment. Rule 2 then holds because a fact that is not truncated has a cone of
//! premises that is not truncated, whose supports satisfy the equations of the rules
//! exactly, and the least solution of those equations is the minimal supports.
//!
//! **Convergence.** A full build evaluates every fact until no value changes. An update
//! keeps the supports that avoid the removed quads, which for a positive program are
//! exactly the minimal supports that remain, and evaluates again the facts that lost a
//! kept support, the facts that joined the closure or the base tier, and every truncated
//! fact that a removed fact reaches through truncated facts or facts that lost a support.
//! Those are the facts whose dropped supports may have used a removed fact. Their
//! truncation is reset first and found again, so a fact whose minimal supports fit the
//! bound once the removed facts are gone is exact again after the update, as F13's rows
//! are once their unknown derivations are removed.
//!
//! **Closure operators.** The operators of [`crate::closure`] compute transitive and
//! equivalence relations without rule instances. Their rules stay in the program, so the
//! witnesses of the facts they derive come from the rules' instances, found as joins over
//! the closure the operators built, like any other fact's. The witnesses therefore do not
//! depend on how the closure was computed. A long chain of a transitive property gives a
//! fact one instance per intermediate node and many minimal supports, one per path, so
//! such facts are often truncated.

use crate::budget::{Budget, BudgetFailure, Held};
use crate::builtins::BuiltinKind;
use crate::engine::{self, CHead, CRule, Eval, Limits, Mode, Slot};
use crate::facts::Memo;
use crate::graph::Triple;
use crate::incremental::{
    BodyIndex, Bound, Closure, Plans, bind_head, insert_set_charged, push_charged,
};
use rayon::prelude::*;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use sparkles_budget::sizes::{
    table_bytes_for, table_capacity, table_control_group_width, vec_grown,
};

use sparkles_core::id::Id;
use sparkles_incremental::prov::{Ann, Annotation, Atom, FactKey, Why, Witness};
use std::collections::VecDeque;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub use sparkles_incremental::prov::{DEFAULT_MAX_WITNESSES, MAX_WITNESSES_LIMIT};

#[path = "witness_persist.rs"]
pub(crate) mod persist;

type Table<K, V> = hashbrown::HashMap<K, V, FxBuildHasher>;

/// Rule instances read per fact before the fact is truncated.
pub(crate) const MAX_INSTANCES: usize = 4096;
/// Evaluations that change one fact in one pass before the fact is frozen and truncated.
/// Without truncation the values only grow, so a fact changes at most once per support
/// that reaches it; the bound stops the rare pass whose truncated values keep moving.
const MAX_CHANGES: u32 = 256;
/// List cells read per list before an instance counts as unknown.
const MAX_LIST: usize = 1 << 16;

/// The most unions one premise of a rule instance adds to the product of the others.
const MAX_UNIONS: usize = 1 << 14;

/// The working bound of the products and sums of one fact's evaluation.
fn pool_cap(max: usize) -> usize {
    (max * 4).max(64)
}

/// What a run reports of its witnesses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WitnessReport {
    /// the bound of witnesses per fact
    pub max_witnesses: usize,
    /// derived facts of the closure
    pub facts: u64,
    /// derived facts whose witnesses may be incomplete
    pub truncated: u64,
    /// witnesses kept for the derived facts
    pub witnesses: u64,
    /// facts evaluated by the run
    pub evaluated: u64,
    /// whether the run built the witnesses from the closure rather than updating them
    pub built: bool,
    /// allocated bytes of the witnesses and their index
    pub bytes: u64,
    pub millis: u64,
}

/// How a fact of the closure is held.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// in the input graphs: its own quad is a support
    Base,
    /// derived
    Derived,
    /// in the derived tier and flagged explicit: a GeoSPARQL default geometry, whose
    /// supports are not known
    Flagged,
}

/// Whether a node of the closure has more than one `rdf:first` or more than one
/// `rdf:rest`, which makes a list through it ambiguous.
/// The set of list cells is charged to the run as it grows, and the scan stops when the
/// run is cancelled.
fn tangled_lists(c: &Closure, first: u64, rest: u64, limits: &Limits) -> anyhow::Result<bool> {
    let mut held = Held::new(&limits.budget);
    let mut seen: FxHashSet<(u64, u64)> = FxHashSet::default();
    let mut tangled = false;
    let mut stop: Option<anyhow::Error> = None;
    let cancel = limits.cancel.as_deref();
    let mut see = |t: Triple| {
        if seen.len().is_multiple_of(1 << 16) && cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            stop = Some(anyhow::anyhow!("reasoning cancelled"));
            return false;
        }
        match insert_set_charged(&mut seen, (t[0], t[1]), &mut held) {
            Ok(inserted) => tangled = !inserted,
            Err(e) => {
                stop = Some(e.into());
                return false;
            }
        }
        !tangled
    };
    if let Some(base) = c.graph.base() {
        for p in [first, rest] {
            base.for_each(None, Some(p), None, &mut see)?;
        }
    }
    for (t, _) in c.live() {
        if (t[1] == first || t[1] == rest) && !see(t) {
            break;
        }
    }
    if let Some(e) = stop {
        return Err(e);
    }
    Ok(tangled)
}

/// Whether the base fact `t` may have supports that no instance shows: under an opaque
/// program, or a GeoSPARQL default geometry, which the closure can also derive from the
/// feature's geometries.
fn hidden(c: &Closure, opaque: bool, t: &Triple) -> bool {
    opaque || c.defaults.as_ref().is_some_and(|d| t[1] == d.pred)
}

fn kind(c: &Closure, t: &Triple) -> Kind {
    match c.graph.position(t) {
        Some(r) if c.flagged(r) => Kind::Flagged,
        Some(_) => Kind::Derived,
        None => Kind::Base,
    }
}

#[derive(Clone, Debug)]
struct Node {
    t: Triple,
    /// the key of the fact's input quad, for a fact of the base tier
    key: Option<FactKey>,
    /// the kept supports: an antichain, in the order of [`Witness`]
    w: Vec<Witness>,
    /// Start, word count and support count in the immutable proof arena.
    /// An expanded node has no span, even during a representative change.
    span: [u32; 3],
    /// supports may be missing at this fact itself
    local: bool,
    /// supports may be missing: at this fact or at a premise
    trunc: bool,
    live: bool,
}

/// A retained antichain is an OR of grounded supports, each an AND of
/// interned input keys. Neither graph row numbers nor current representatives
/// identify the leaves. Old keys stay readable through deletion and rekeying.
/// A rollback copy shares this immutable allocation and charges it in full.
struct Proofs {
    keys: Vec<FactKey>,
    words: Vec<u32>,
    // Count spans with multiplicity for the repacking threshold.
    logical_words: usize,
}

impl Proofs {
    fn bytes(&self) -> usize {
        size_of::<Self>()
            + 2 * size_of::<usize>()
            + self.keys.capacity() * size_of::<FactKey>()
            + self.words.capacity() * 4
    }
}

impl Node {
    fn packed<'a>(&self, proofs: &'a Option<Arc<Proofs>>) -> impl Iterator<Item = &'a [u32]> {
        let [start, len, _] = self.span;
        let mut words = if len == 0 {
            &[][..]
        } else {
            &proofs.as_ref().unwrap().words[start as usize..][..len as usize]
        };
        std::iter::from_fn(move || {
            let (&len, rest) = words.split_first()?;
            let (body, tail) = rest.split_at(len as usize);
            words = tail;
            Some(body)
        })
    }

    fn names(&self, proofs: &Option<Arc<Proofs>>, k: FactKey) -> bool {
        self.w
            .iter()
            .any(|x| x.atoms().binary_search(&Atom::Fact(k)).is_ok())
            || self.packed(proofs).any(|ids| {
                ids.binary_search_by_key(&k, |&i| proofs.as_ref().unwrap().keys[i as usize])
                    .is_ok()
            })
    }

    fn decoded<'a>(
        &'a self,
        proofs: &'a Option<Arc<Proofs>>,
    ) -> impl Iterator<Item = Witness> + 'a {
        self.packed(proofs).map(move |ids| {
            Witness::new(
                ids.iter()
                    .map(|&i| Atom::Fact(proofs.as_ref().unwrap().keys[i as usize]))
                    .collect(),
            )
        })
    }

    fn bytes(&self) -> usize {
        size_of::<Node>() + witnesses_bytes(&self.w)
    }
}

/// Maintained alongside node payloads. A key marks an input fact,
/// which contributes to the reverse index but not the derived report.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct Totals {
    atoms: usize,
    facts: u64,
    truncated: u64,
    witnesses: u64,
}

impl Totals {
    fn of(n: &Node) -> Self {
        if !n.live {
            return Self::default();
        }
        let derived = n.key.is_none() && !crate::ir::lower::is_key(n.t[1]);
        Self {
            atoms: n.w.iter().map(Witness::len).sum::<usize>() + (n.span[1] - n.span[2]) as usize,
            facts: derived as u64,
            truncated: (derived && n.trunc) as u64,
            witnesses: if derived {
                n.w.len() as u64 + u64::from(n.span[2])
            } else {
                0
            },
        }
    }
    fn replace(&mut self, old: Self, n: &Node) {
        let new = Self::of(n);
        self.atoms = self.atoms - old.atoms + new.atoms;
        self.facts = self.facts - old.facts + new.facts;
        self.truncated = self.truncated - old.truncated + new.truncated;
        self.witnesses = self.witnesses - old.witnesses + new.witnesses;
    }
    fn change<T>(&mut self, n: &mut Node, f: impl FnOnce(&mut Node) -> T) -> T {
        let old = Self::of(n);
        let value = f(n);
        self.replace(old, n);
        value
    }
}

/// The witnesses of a closure's facts, with an index from input quads to the facts whose
/// kept witnesses name them.
pub struct Witnesses {
    max: usize,
    nodes: Vec<Node>,
    proofs: Option<Arc<Proofs>>,
    packed_words: usize,
    /// Origin of a restored arena, retained through updates and rollback
    /// copies. Only a fresh build grounds every support in the program.
    loaded_commit: Option<u64>,
    index: Table<Triple, u32>,
    free: Vec<u32>,
    /// per input quad: the nodes whose kept witnesses may contain it (a superset)
    rev: Table<FactKey, Vec<u32>>,
    rev_entries: usize,
    /// the capacity of the lists of `rev`
    rev_cap: usize,
    /// the heap of `nodes`, kept as they change
    node_bytes: usize,
    totals: Totals,
    /// the rules derive facts that their instances do not show, such as those of head
    /// actions: every fact, asserted ones included, may have supports that are not kept
    opaque: bool,
    /// the heap of the witnesses, charged to the run's budget
    held: Held,
    /// the last run's report
    pub(crate) report: WitnessReport,
}

/// What a pass reads.
struct Cx<'a> {
    c: &'a Closure,
    rules: &'a [CRule],
    plans: &'a Plans,
    bodies: Option<BodyIndex>,
    abort: &'a AtomicBool,
    cancel: Option<&'a AtomicBool>,
    budget: &'a Arc<Budget>,
    /// per rule: its instances hold through a negation
    negated: Vec<bool>,
    _flags: Held,
    /// the program derives facts whose instances a backward search cannot show: head
    /// actions, `makeTemp` and heads without a plan
    opaque: bool,
    /// the program reads RDF lists
    lists: bool,
    /// per rule: it reads lists in a program with a negation, which can derive a
    /// competing list cell from a subset of the facts and so break a list that a
    /// support reads
    unsure_lists: Vec<bool>,
    first: u64,
    rest: u64,
    nil: u64,
}

/// The rule instances of one fact.
#[derive(Default)]
struct Found {
    bodies: Vec<Box<[Triple]>>,
    /// an instance holds through a negation, or reads a list that is not plain
    unknown: bool,
    /// more than [`MAX_INSTANCES`] instances
    capped: bool,
}

/// The instances of one fact, as nodes.
#[derive(Default)]
struct Ins {
    // Length-prefixed slices, including zero-premise instances.
    bodies: Vec<u32>,
    unknown: bool,
    capped: bool,
}

/// The state of what changes in an update, found before its deletion (see
/// [`Witnesses::prepare`]).
#[derive(Default)]
pub(crate) struct Prepared {
    /// Both sides of a deletion use the same compiled rules. Keep the
    /// predicate dispatch only, never the plans' old row bounds or proofs.
    bodies: Option<BodyIndex>,
    /// the keys of the input quads that are no longer input quads
    dead: FxHashSet<FactKey>,
    /// the truncated facts and the facts with a dead key that a removed fact reaches
    region: Vec<u32>,
    /// base facts whose quad changed
    rekeyed: Vec<u32>,
    /// the charge of the retained state after the search workspace drops
    held: Option<Held>,
}

#[derive(Default)]
struct Worklist {
    queue: VecDeque<u32>,
    queued: Table<u32, ()>,
}

impl Worklist {
    fn enqueue(&mut self, i: u32, held: &mut Held) -> Result<(), BudgetFailure> {
        if self.queued.contains_key(&i) {
            return Ok(());
        }
        grow_map(&mut self.queued, held)?;
        let cap = self.queue.capacity();
        if self.queue.len() == cap {
            let next = vec_grown(cap, cap, 1, size_of::<u32>());
            held.try_grow(next * size_of::<u32>())?;
            self.queue.reserve_exact(next - cap);
            held.shrink(cap * size_of::<u32>());
        }
        self.queued.insert(i, ());
        self.queue.push_back(i);
        Ok(())
    }

    fn pop(&mut self) -> Option<u32> {
        let i = self.queue.pop_front()?;
        self.queued.remove(&i);
        Some(i)
    }
}

fn cancelled(cx: &Cx<'_>) -> bool {
    cx.abort.load(Ordering::Relaxed) || cx.cancel.is_some_and(|c| c.load(Ordering::Relaxed))
}

/// Charge the owned key before copying it. A compressed vocabulary can
/// also need a temporary reconstruction buffer while the copy is made.
fn witness_key(terms: &crate::terms::Terms, raw: u64, held: &mut Held) -> anyhow::Result<Vec<u8>> {
    use sparkles_core::id::{self, Tag};
    let id = Id(raw);
    let budget = held.budget().clone();
    let mut copy = |key: &[u8]| -> anyhow::Result<Vec<u8>> {
        held.try_grow(key.len())?;
        Ok(key.to_vec())
    };
    match id.tag() {
        Tag::Local => copy(terms.local_key(raw).unwrap_or_default()),
        Tag::Delta => terms
            .snap
            .generation
            .dvocab
            .with_unlocked_key(id.payload(), copy)
            .transpose()
            .map(Option::unwrap_or_default),
        Tag::Vocab => {
            let scratch = std::cell::RefCell::new(Held::new(&budget));
            let vocab = &terms.snap.generation.vocab;
            Ok(vocab
                .get_with_controlled_capacity(
                    vocab.rank_or_end(id),
                    |old, new| -> anyhow::Result<()> {
                        Ok(scratch.borrow_mut().try_set(old.saturating_add(new))?)
                    },
                    |capacity| Ok(scratch.borrow_mut().try_set(capacity)?),
                    copy,
                )?
                .unwrap_or_default())
        }
        _ => {
            let _decode = Held::try_new_exact(&budget, id::inline_decode_peak_bytes(id.tag()))?;
            let Some(term) = terms.snap.term(id) else {
                return Ok(Vec::new());
            };
            let len = id::term_key_len(term.as_ref()).unwrap_or(usize::MAX);
            held.try_grow(len)?;
            let mut key = Vec::with_capacity(len);
            id::write_term_key(&term, &mut key);
            debug_assert_eq!(key.len(), len);
            Ok(key)
        }
    }
}

/// The smallest input-quad key for this assertion (F13 §5.1). Stream
/// graph IDs and release each graph key before examining the next one.
fn fact_key(c: &Closure, t: &Triple, budget: &Arc<Budget>) -> anyhow::Result<FactKey> {
    let mut held = Held::new(budget);
    let mut key = |x| witness_key(&c.terms, x, &mut held);
    let (s, p, o) = (key(t[0])?, key(t[1])?, key(t[2])?);
    let of = |g: Id| -> anyhow::Result<FactKey> {
        let mut graph = Held::new(budget);
        let gk = (g != Id::DEFAULT_GRAPH)
            .then(|| witness_key(&c.terms, g.0, &mut graph))
            .transpose()?;
        Ok(FactKey::of_keys(&s, &p, &o, gk.as_deref()))
    };
    let Some(base) = c.graph.base() else {
        return of(Id::DEFAULT_GRAPH);
    };
    let first = base.iter_graph_ids().next().unwrap_or(Id::DEFAULT_GRAPH);
    if base.one_graph()
        || t.iter()
            .any(|&x| Id(x).tag() == sparkles_core::id::Tag::Local)
    {
        return of(first);
    }
    let mut smallest = None;
    for g in base.iter_graph_ids() {
        if base.snap.contains(&[Id(t[0]), Id(t[1]), Id(t[2]), g])? {
            let k = of(g)?;
            smallest = Some(smallest.map_or(k, |old: FactKey| old.min(k)));
        }
    }
    smallest.map_or_else(|| of(first), Ok)
}

/// The extra live bytes and the peak above the starting footprint when
/// several vectors each grow once, in order. Each new buffer overlaps its old one.
#[derive(Default)]
struct Pushes {
    retained: usize,
    peak: usize,
}

impl Pushes {
    fn push<T>(&mut self, v: &Vec<T>) {
        if v.len() == v.capacity() {
            let old = v.capacity() * size_of::<T>();
            let new =
                vec_grown(v.capacity(), v.len(), 1, size_of::<T>()).saturating_mul(size_of::<T>());
            self.peak = self.peak.max(self.retained.saturating_add(new));
            self.retained = self.retained.saturating_add(new - old);
        }
    }

    /// Admit the table and all subsequent pushes together, so a refusal
    /// cannot leave a partially populated reverse index or idle new buckets.
    /// Release the returned excess after the last push.
    fn reserve<K: Eq + std::hash::Hash, V>(
        self,
        map: &mut Table<K, V>,
        add: usize,
        held: &mut Held,
    ) -> Result<usize, BudgetFailure> {
        let old = map.allocation_size();
        let new = map_growth(map, add);
        let growth = new.saturating_sub(old);
        let peak = new.max(growth.saturating_add(self.peak));
        held.try_grow(peak)?;
        map.reserve(add);
        debug_assert_eq!(map.allocation_size(), new.max(old));
        Ok(peak - growth - self.retained)
    }
}

/// The index and reverse index retain buckets after removals. Hashbrown
/// reports fewer usable slots when there are tombstones, so only the
/// allocation size identifies the table that must stay charged during growth.
fn map_growth<K: Eq + std::hash::Hash, V>(map: &Table<K, V>, add: usize) -> usize {
    let want = map.len().saturating_add(add);
    if want <= map.capacity() {
        return 0;
    }
    let old = map.allocation_size();
    // All witness entries are at least four bytes and a multiple of four.
    // Even the smallest allocation needs no padding before its control bytes.
    let stride = size_of::<(K, V)>();
    debug_assert!(stride.is_multiple_of(4) && stride >= 4);
    let buckets = old.saturating_sub(table_control_group_width()) / (stride + 1);
    let full = if buckets < 8 {
        buckets.saturating_sub(1)
    } else {
        buckets / 8 * 7
    };
    debug_assert_eq!(old, table_bytes_for::<(K, V)>(full));
    // hashbrown 0.16 rehashes in place up to half of physical capacity.
    if want <= full / 2 {
        0
    } else {
        table_bytes_for::<(K, V)>(table_capacity(want.max(full + 1)))
    }
}

fn grow_map<K: Eq + std::hash::Hash, V>(
    map: &mut Table<K, V>,
    held: &mut Held,
) -> Result<(), BudgetFailure> {
    if map.len() == map.capacity() {
        let excess = Pushes::default().reserve(map, 1, held)?;
        held.shrink(excess);
    }
    Ok(())
}

fn atom_bytes(x: &Witness) -> usize {
    std::mem::size_of_val(x.atoms())
}

fn witnesses_bytes(a: &Vec<Witness>) -> usize {
    a.capacity() * size_of::<Witness>() + a.iter().map(atom_bytes).sum::<usize>()
}

/// The atoms of `x` already belong to `held`. Retiring supports frees only
/// their boxed atoms. Their vector slots remain allocated through truncation.
fn insert_min(a: &mut Vec<Witness>, x: Witness, held: &mut Held) -> Result<(), BudgetFailure> {
    if a.iter().any(|y| y.len() <= x.len() && y.is_subset(&x)) {
        let bytes = atom_bytes(&x);
        drop(x);
        held.shrink(bytes);
        return Ok(());
    }
    let mut freed = 0;
    a.retain(|y| {
        let keep = !(x.len() < y.len() && x.is_subset(y));
        if !keep {
            freed += atom_bytes(y);
        }
        keep
    });
    held.shrink(freed);
    let at = a.binary_search(&x).unwrap_or_else(|i| i);
    push_charged(a, x, held)?;
    a[at..].rotate_right(1);
    Ok(())
}

fn truncate(a: &mut Vec<Witness>, len: usize, held: &mut Held) {
    if a.len() > len {
        let freed = a[len..].iter().map(atom_bytes).sum();
        a.truncate(len);
        held.shrink(freed);
    }
}

/// Witness::union merges into a vector of the combined length. If atoms
/// overlap, conversion to a boxed slice can also allocate the shorter result.
fn union_charged(a: &Witness, b: &Witness, held: &mut Held) -> Result<Witness, BudgetFailure> {
    let bytes = atom_bytes(a) + atom_bytes(b);
    held.try_grow(bytes)?;
    let mut common = 0;
    let mut right = b.atoms().iter().peekable();
    for atom in a.atoms() {
        while right.next_if(|other| *other < atom).is_some() {}
        if right.next_if(|other| *other == atom).is_some() {
            common += 1;
        }
        if right.peek().is_none() {
            break;
        }
    }
    if common != 0 {
        held.try_grow(bytes - common * size_of::<Atom>())?;
    }
    let union = a.union(b);
    if common != 0 {
        held.shrink(bytes);
    }
    Ok(union)
}

/// The minimal supports of an instance whose premises have the supports `ws`, and
/// whether the working bound cut them. Only the result moves to the caller.
fn product(
    ws: &[&[Witness]],
    cap: usize,
    stop: &dyn Fn() -> bool,
    tmp: &mut Held,
) -> anyhow::Result<(Vec<Witness>, bool)> {
    let mut over = false;
    let mut work = Held::try_new(tmp.budget(), size_of::<Witness>())?;
    let mut r = vec![Witness::default()];
    for p in ws {
        if p.is_empty() {
            return Ok((Vec::new(), over));
        }
        let slots = (r.len() * p.len()).min(2 * cap + 1);
        work.try_grow(slots * size_of::<Witness>())?;
        let mut next = Vec::with_capacity(slots);
        let mut unions = 0usize;
        'step: for a in &r {
            for b in p.iter() {
                if unions == MAX_UNIONS {
                    over = true;
                    break 'step;
                }
                unions += 1;
                if unions.is_multiple_of(1024) && stop() {
                    anyhow::bail!("reasoning cancelled");
                }
                let union = union_charged(a, b, &mut work)?;
                insert_min(&mut next, union, &mut work)?;
                if next.len() > 2 * cap {
                    truncate(&mut next, cap, &mut work);
                    over = true;
                }
            }
        }
        if next.len() > cap {
            truncate(&mut next, cap, &mut work);
            over = true;
        }
        let freed = witnesses_bytes(&r);
        r = next;
        work.shrink(freed);
    }
    debug_assert_eq!(work.bytes(), witnesses_bytes(&r));
    tmp.absorb(work);
    Ok((r, over))
}

impl Found {
    fn bytes(&self) -> usize {
        self.bodies.capacity() * size_of::<Box<[Triple]>>()
            + self
                .bodies
                .iter()
                .map(|b| std::mem::size_of_val(&**b))
                .sum::<usize>()
    }

    /// The caller holds the scratch vector through conversion. If its
    /// capacity exceeds its length, boxing can allocate a second buffer.
    fn push(
        &mut self,
        body: Vec<Triple>,
        scratch: &mut Held,
        held: &mut Held,
    ) -> Result<(), BudgetFailure> {
        let bytes = body.len() * size_of::<Triple>();
        if body.capacity() == body.len() {
            held.absorb(scratch.split(bytes));
        } else {
            held.try_grow(bytes)?;
        }
        let body = body.into_boxed_slice();
        scratch.shrink(scratch.bytes());
        push_charged(&mut self.bodies, body, held)
    }

    fn into_nodes(
        self,
        held: &mut Held,
        mut node: impl FnMut(&Triple) -> anyhow::Result<u32>,
    ) -> anyhow::Result<Ins> {
        let words = self
            .bodies
            .iter()
            .try_fold(0usize, |n, body| n.checked_add(1)?.checked_add(body.len()))
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        held.try_grow(words.saturating_mul(size_of::<u32>()))?;
        let mut bodies = Vec::with_capacity(words);
        for body in self.bodies {
            bodies.push(u32::try_from(body.len())?);
            for t in &body {
                bodies.push(node(t)?);
            }
        }
        Ok(Ins {
            bodies,
            unknown: self.unknown,
            capped: self.capped,
        })
    }
}

impl Ins {
    fn instances(&self) -> impl Iterator<Item = &[u32]> {
        let mut rest = self.bodies.as_slice();
        std::iter::from_fn(move || {
            let (&len, ids) = rest.split_first()?;
            let (body, more) = ids.split_at(len as usize);
            rest = more;
            Some(body)
        })
    }
}

fn bind_atom(a: &engine::Atom, t: &Triple, b: &mut [u64]) -> bool {
    for (s, v) in [(a.s, t[0]), (a.p, t[1]), (a.o, t[2])] {
        match s {
            Slot::Const(c) if c != v => return false,
            Slot::Var(x) => {
                if b[x] == 0 {
                    b[x] = v;
                } else if b[x] != v {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

fn reads_list(k: BuiltinKind) -> bool {
    use BuiltinKind as B;
    matches!(
        k,
        B::ListMember
            | B::ListContains
            | B::ListNotContains
            | B::ListLength
            | B::ListEntry
            | B::ListForAll
    )
}

impl<'a> Cx<'a> {
    fn new(
        c: &'a Closure,
        rules: &'a [CRule],
        plans: &'a Plans,
        abort: &'a AtomicBool,
        limits: &'a Limits,
    ) -> anyhow::Result<Cx<'a>> {
        let flags = Held::try_new(&limits.budget, rules.len() * 2 * size_of::<bool>())?;
        let negated: Vec<bool> = rules
            .iter()
            .map(|r| {
                // a rule that tests for absent data, whose supports can be smaller than
                // the data it reads, a negated atom of item 839 among them
                r.builtins.iter().any(|b| {
                    matches!(
                        b.kind,
                        BuiltinKind::NoValue
                            | BuiltinKind::ListNotContains
                            | BuiltinKind::RelAbsent
                    )
                })
            })
            .collect();
        let any_negated = negated.iter().any(|&n| n);
        let t = &c.terms;
        // the program is not monotone when a smaller set of facts can derive facts the
        // closure lacks, also through intermediates it does not hold: under a negation,
        // under the default geometries, which a feature gains when it has fewer
        // geometries, and while a list of the closure is not plain, since a subset can
        // make it plain with other members. No support is then shown to be complete,
        // and the rules that read lists keep no witnesses, since a subset can also derive
        // a second cell of a list that is plain now and break what a support reads.
        let lists = rules.iter().any(engine::reads_lists);
        let nonmonotone = any_negated
            || c.defaults.is_some()
            || (lists && tangled_lists(c, t.rdf_first, t.rdf_rest, limits)?);
        let opaque = nonmonotone
            || rules.iter().enumerate().any(|(ri, r)| {
                r.builtins.iter().any(|b| b.kind == BuiltinKind::MakeTemp)
                    || r.head.iter().enumerate().any(|(hi, h)| match h {
                        CHead::Action(..) => true,
                        CHead::Triple(..) => plans.back[ri][hi].is_none(),
                    })
            });
        let unsure_lists = rules
            .iter()
            .map(|r| nonmonotone && engine::reads_lists(r))
            .collect();
        Ok(Cx {
            c,
            rules,
            plans,
            bodies: None,
            abort,
            cancel: limits.cancel.as_deref(),
            budget: &limits.budget,
            negated,
            _flags: flags,
            opaque,
            lists,
            unsure_lists,
            first: t.rdf_first,
            rest: t.rdf_rest,
            nil: t.rdf_nil,
        })
    }

    /// Whether `t` may be the head of a rule instance.
    fn head_candidate(&self, t: &Triple) -> bool {
        self.plans.heads(t[1]).next().is_some()
    }

    /// The list cells that the list builtins of an instance of `rule` with bindings
    /// `vals` read, added to `out`; false when a list is not plain (a cell with several
    /// values, whose reading depends on the order of derivation, or a cycle).
    fn list_cells(
        &self,
        rule: &CRule,
        vals: &[u64],
        out: &mut Vec<Triple>,
        memo: &mut Memo,
        scratch: &mut Held,
    ) -> anyhow::Result<bool> {
        let g = &self.c.graph;
        for bi in &rule.builtins {
            if !reads_list(bi.kind) {
                continue;
            }
            let l = match bi.args.first() {
                Some(Slot::Var(v)) => vals[*v],
                Some(Slot::Const(c)) => *c,
                _ => continue,
            };
            let mut cur = l;
            let mut seen = 0usize;
            while cur != self.nil {
                seen += 1;
                if seen > MAX_LIST {
                    return Ok(false);
                }
                let one = |memo: &mut Memo, p: u64| -> anyhow::Result<Option<u64>> {
                    let mut v = g.objects(memo, cur, p, g.len())?;
                    v.sort_unstable();
                    v.dedup();
                    Ok((v.len() == 1).then(|| v[0]))
                };
                let (Some(f), Some(r)) = (one(memo, self.first)?, one(memo, self.rest)?) else {
                    return Ok(false);
                };
                push_charged(out, [cur, self.first, f], scratch)?;
                push_charged(out, [cur, self.rest, r], scratch)?;
                if r == l {
                    return Ok(false);
                }
                cur = r;
            }
        }
        Ok(true)
    }

    /// The rule instances that derive `t`, with their premises: the facts their atoms
    /// match, the facts `listForAll` reads and the cells of the lists they read.
    /// Each instance's body is charged through `held` before it is kept, and the
    /// search stops at the first charge that does not fit.
    fn instances(&self, t: Triple, memo: &mut Memo, held: &mut Held) -> anyhow::Result<Found> {
        let g = &self.c.graph;
        let mut f = Found::default();
        // Start with the grounded merge instance, even if the enumeration
        // reaches its cap before it would encounter that instance.
        if let Some((schema, bindings)) = g.live_record(&t)? {
            // Deduplication can shrink a wide rule to one premise. Admit the
            // original vector until its conversion to the retained box finishes.
            let n = schema.atoms.len();
            let mut scratch = Held::try_new(held.budget(), n * size_of::<Triple>())?;
            let mut body = Vec::with_capacity(n);
            body.extend(crate::tier::records::premises(schema, bindings));
            body.sort_unstable();
            body.dedup();
            f.push(body, &mut scratch, held)?;
        }
        let recorded = !f.bodies.is_empty();
        let mut lmemo = Memo::default();
        let mut refused: Option<anyhow::Error> = None;
        for (ri, hi) in self.plans.heads(t[1]) {
            let Some((steps, pre)) = &self.plans.back[ri][hi] else {
                continue;
            };
            let rule = &self.rules[ri];
            let _bindings = (rule.nvars > crate::incremental::INLINE_HEAD_BINDINGS)
                .then(|| Held::try_new(self.budget, rule.nvars * size_of::<u64>()))
                .transpose()?;
            let Some(mut b) = bind_head(rule, hi, pre, t) else {
                continue;
            };
            // a rule with a negation may derive the fact from fewer facts than the closure
            // holds, also when its negation fails now: its supports are not shown
            if self.negated[ri] || self.unsure_lists[ri] {
                f.unknown = true;
                continue;
            }
            let m = std::mem::take(memo);
            let (failed, m) = {
                let mut sink = |body: &[Triple], implicit: &[Triple], vals: &[u64]| -> bool {
                    // an instance that uses its own head adds no support
                    if body.iter().chain(implicit).any(|u| *u == t) {
                        return true;
                    }
                    if f.bodies.len() >= MAX_INSTANCES {
                        f.capped = true;
                        return false;
                    }
                    let mut collect = || -> anyhow::Result<()> {
                        let count = body.len() + implicit.len();
                        let mut scratch =
                            Held::try_new(held.budget(), count * size_of::<Triple>())?;
                        let mut all = Vec::with_capacity(count);
                        all.extend_from_slice(body);
                        all.extend_from_slice(implicit);
                        if !self.list_cells(rule, vals, &mut all, &mut lmemo, &mut scratch)? {
                            f.unknown = true;
                            return Ok(());
                        }
                        all.sort_unstable();
                        all.dedup();
                        if recorded && f.bodies[0].as_ref() == all.as_slice() {
                            return Ok(());
                        }
                        Ok(f.push(all, &mut scratch, held)?)
                    };
                    if let Err(e) = collect() {
                        refused = Some(e);
                        return false;
                    }
                    true
                };
                let mut ev = Eval::new(
                    g,
                    &self.c.terms,
                    rule,
                    steps,
                    g.len(),
                    self.abort,
                    self.cancel,
                    usize::MAX,
                    Mode::Instances {
                        head: hi,
                        target: t,
                        sink: &mut sink,
                    },
                    self.budget,
                );
                ev.lend_memo(m);
                ev.run(0, &mut b, None);
                (ev.err.take(), ev.take_memo())
            };
            *memo = m;
            if let Some(e) = refused.take() {
                return Err(e);
            }
            if let Some(e) = failed {
                return Err(e);
            }
            if f.capped {
                break;
            }
        }
        // repeated instances (other bindings of the same body) add nothing, and their
        // charge is given back
        let all = f.bytes();
        f.bodies.sort_unstable();
        f.bodies.dedup();
        held.shrink(all - f.bytes());
        Ok(f)
    }

    /// The facts of the closure that are heads of rule instances with `t` matched by a
    /// body atom; `t` need not be in the closure.
    /// The list is charged to `held` before it grows, and stays charged there.
    fn users(
        &self,
        t: &Triple,
        memo: &mut Memo,
        held: &mut Held,
        bound: Option<&Bound>,
    ) -> anyhow::Result<Vec<Triple>> {
        let g = &self.c.graph;
        let mut out = Vec::new();
        let visit = |n| -> anyhow::Result<()> {
            if let Some(b) = bound {
                b.add(n)?;
            }
            Ok(())
        };
        let bodies = self
            .bodies
            .as_ref()
            .expect("user searches require forward dispatch");
        for (ri, d) in bodies.matching(t[1]) {
            let r = &self.rules[ri];
            let a = &r.atoms[d];
            let steps = self.plans.forward[ri][d]
                .as_ref()
                .expect("enabled forward plan");
            let _bindings = Held::try_new(self.budget, r.nvars * size_of::<u64>())?;
            let mut b = vec![0u64; r.nvars];
            if !bind_atom(a, t, &mut b) {
                continue;
            }
            let m = std::mem::take(memo);
            let mut ev = Eval::new(
                g,
                &self.c.terms,
                r,
                steps,
                g.len(),
                self.abort,
                self.cancel,
                usize::MAX,
                Mode::Existing {
                    visit: bound.map(|_| &visit as &engine::Visit),
                },
                self.budget,
            );
            ev.lend_memo(m);
            // the plan's first step is the atom that `t` matches
            ev.run(1, &mut b, None);
            *memo = ev.take_memo();
            if let Some(e) = ev.err.take() {
                return Err(e);
            }
            visit(ev.visits)?;
            let (heads, _held) = ev.take_out();
            if out.capacity() - out.len() < heads.len() {
                let cap = out.capacity();
                let next = vec_grown(cap, out.len(), heads.len(), size_of::<Triple>());
                held.try_grow(next * size_of::<Triple>())?;
                visit(0)?;
                out.reserve_exact(next - out.len());
                held.shrink(cap * size_of::<Triple>());
            }
            out.extend(heads);
        }
        out.sort_unstable();
        out.dedup();
        out.retain(|h| h != t);
        Ok(out)
    }
}

/// The instances and users a pass has read, by node.
#[derive(Default)]
struct Pass {
    ins: Table<u32, Ins>,
    users: Table<u32, Vec<u32>>,
    /// The incremental pass owns the charge for its tables.
    scratch: Option<Held>,
    /// the users of every node are known from `ins` (a full build)
    complete: bool,
    evaluated: u64,
    /// a list cell changed while the rules read lists: build again
    rebuild: bool,
}

impl Witnesses {
    fn empty(max: usize, budget: &Arc<Budget>) -> Witnesses {
        Witnesses {
            max,
            nodes: Vec::new(),
            proofs: None,
            packed_words: 0,
            loaded_commit: None,
            index: Table::default(),
            free: Vec::new(),
            rev: Table::default(),
            rev_entries: 0,
            rev_cap: 0,
            node_bytes: 0,
            totals: Totals::default(),
            opaque: false,
            held: Held::new(budget),
            report: WitnessReport::default(),
        }
    }

    /// Pack on publication and rebuild only once most of the old spans
    /// have been retired. Admission includes overlap with the old arena.
    /// On refusal the ordinary antichains remain usable without conversion.
    pub(crate) fn pack(&mut self) {
        if self.packed_words == 0
            && let Some(old) = self.proofs.take()
        {
            let bytes = old.bytes();
            drop(old);
            self.held.shrink(bytes);
            self.report.bytes = self.heap_bytes_now() as u64;
        }
        if self
            .proofs
            .as_ref()
            .is_some_and(|p| self.packed_words >= p.logical_words.div_ceil(2))
            || self.rev.len() > u32::MAX as usize
        {
            return;
        }
        // Intern equal grounded support lists using a fixed-size direct
        // mapped index. Collisions can only lose a sharing opportunity.
        // Replay the same probes while packing, before freeing any lists.
        let mut recent = [u32::MAX; 1024];
        let alias = |recent: &mut [u32; 1024], nodes: &[Node], i: usize| {
            use std::hash::BuildHasher;
            let n = &nodes[i];
            if n.w.is_empty() || n.span[1] != 0 {
                return None;
            }
            let slot = FxBuildHasher.hash_one(&n.w) as usize % recent.len();
            let prev = std::mem::replace(&mut recent[slot], i as u32);
            (prev != u32::MAX && nodes[prev as usize].w == n.w).then_some(prev as usize)
        };
        let mut words = self.packed_words;
        let mut logical_words = words;
        for (i, n) in self.nodes.iter().enumerate() {
            let shared = alias(&mut recent, &self.nodes, i).is_some();
            for w in &n.w {
                if w.atoms().iter().any(|a| !matches!(a, Atom::Fact(_))) {
                    return;
                }
                logical_words = logical_words.saturating_add(1 + w.len());
                if !shared {
                    words = words.saturating_add(1 + w.len());
                }
            }
        }
        if words == 0 || logical_words > u32::MAX as usize {
            return;
        }
        let bytes = size_of::<Proofs>()
            + 2 * size_of::<usize>()
            + self.rev.len() * size_of::<FactKey>()
            + words * 4;
        let retired = self.proofs.as_ref().map_or(0, |p| p.bytes()) + self.node_bytes
            - self.nodes.len() * size_of::<Node>();
        if bytes >= retired {
            return;
        }
        let Ok(charge) = Held::try_new_exact(self.held.budget(), bytes) else {
            return;
        };
        // A hash iterator collected into an empty Vec can allocate a
        // four-slot minimum. The charge above admits exactly the live keys.
        let mut keys = Vec::with_capacity(self.rev.len());
        keys.extend(self.rev.keys().copied());
        keys.sort_unstable();
        let mut data = Vec::with_capacity(words);
        recent.fill(u32::MAX);
        for i in 0..self.nodes.len() {
            if let Some(previous) = alias(&mut recent, &self.nodes, i) {
                self.nodes[i].span = self.nodes[previous].span;
                continue;
            }
            let n = &mut self.nodes[i];
            let start = data.len();
            let count = n.w.len() + n.span[2] as usize;
            for ids in n.packed(&self.proofs) {
                data.push(ids.len() as u32);
                for &id in ids {
                    let k = self.proofs.as_ref().unwrap().keys[id as usize];
                    data.push(keys.binary_search(&k).expect("indexed proof key") as u32);
                }
            }
            for w in &n.w {
                data.push(w.len() as u32);
                for atom in w.atoms() {
                    let Atom::Fact(k) = atom else { unreachable!() };
                    data.push(keys.binary_search(k).expect("indexed proof key") as u32);
                }
            }
            n.span = [start as u32, (data.len() - start) as u32, count as u32];
        }
        for n in &mut self.nodes {
            n.w = Vec::new();
        }
        debug_assert_eq!(data.len(), words);
        self.proofs = Some(Arc::new(Proofs {
            keys,
            words: data,
            logical_words,
        }));
        self.packed_words = logical_words;
        self.node_bytes = self.nodes.len() * size_of::<Node>();
        self.held.absorb(charge);
        self.held.shrink(retired);
        self.report.bytes = self.heap_bytes_now() as u64;
        debug_assert_eq!(self.held.bytes(), self.heap_bytes_now());
    }

    /// Expand only heads and premises that actually enter the worklist.
    fn expand(&mut self, i: u32) -> Result<(), BudgetFailure> {
        let n = &mut self.nodes[i as usize];
        let [_, len, count] = n.span;
        if len == 0 {
            return Ok(());
        }
        let bytes =
            count as usize * size_of::<Witness>() + (len - count) as usize * size_of::<Atom>();
        self.held.try_grow(bytes)?;
        let mut w = Vec::with_capacity(count as usize);
        w.extend(n.decoded(&self.proofs));
        debug_assert_eq!(witnesses_bytes(&w), bytes);
        n.w = w;
        n.span = [0; 3];
        self.packed_words -= len as usize;
        self.node_bytes += bytes;
        Ok(())
    }

    /// The bound of witnesses per fact.
    pub fn max(&self) -> usize {
        self.max
    }

    /// Check a bound asked for.
    pub fn check_max(max: usize) -> anyhow::Result<()> {
        if max == 0 || max > MAX_WITNESSES_LIMIT {
            anyhow::bail!("maxWitnesses must be between 1 and {MAX_WITNESSES_LIMIT}, not {max}");
        }
        Ok(())
    }

    /// Allocated bytes in the witness tables and their owned buffers.
    pub fn heap_bytes(&self) -> usize {
        debug_assert_eq!(
            self.node_bytes,
            self.nodes.iter().map(Node::bytes).sum::<usize>()
        );
        self.heap_bytes_now()
    }

    /// Charge the witnesses to `budget`, as the closure they belong to is.
    #[cfg(test)]
    pub(crate) fn set_budget(&mut self, budget: &Arc<Budget>) -> Result<(), BudgetFailure> {
        let Some(n) = self.plan_budget_transfer(budget)? else {
            return Ok(());
        };
        let mut prepared = Held::try_new_exact(budget, n)?;
        self.apply_budget_transfer(Some(n), &mut prepared);
        debug_assert_eq!(prepared.bytes(), 0);
        drop(prepared);
        Ok(())
    }

    /// Clone these witnesses while charging the copy's heap to `budget` before
    /// allocation, so an aborted maintenance pass can restore prior witnesses without
    /// losing them or bypassing memory limits.
    pub(crate) fn try_clone_with_budget(
        &self,
        budget: &Arc<Budget>,
    ) -> Result<Witnesses, BudgetFailure> {
        // Vec::clone allocates only the live elements. Hashbrown clones
        // the physical table, including any tombstones.
        let bytes = self.proofs.as_ref().map_or(0, |p| p.bytes())
            + self.nodes.len() * size_of::<Node>()
            + self
                .nodes
                .iter()
                .map(|n| {
                    n.w.len() * size_of::<Witness>() + n.w.iter().map(atom_bytes).sum::<usize>()
                })
                .sum::<usize>()
            + self.free.len() * size_of::<u32>()
            + self.index.allocation_size()
            + self.rev.allocation_size()
            + self.rev_entries * size_of::<u32>();
        let held = Held::try_new_exact(budget, bytes)?;
        let nodes = self.nodes.clone();
        let node_bytes = nodes.iter().map(Node::bytes).sum();
        let rev = self.rev.clone();
        let rev_cap = rev.values().map(Vec::capacity).sum();
        let copy = Witnesses {
            max: self.max,
            nodes,
            proofs: self.proofs.clone(),
            packed_words: self.packed_words,
            loaded_commit: self.loaded_commit,
            index: self.index.clone(),
            free: self.free.clone(),
            rev,
            rev_entries: self.rev_entries,
            rev_cap,
            node_bytes,
            totals: self.totals,
            opaque: self.opaque,
            held,
            report: self.report.clone(),
        };
        debug_assert_eq!(bytes, copy.heap_bytes_now());
        Ok(copy)
    }

    /// Validate domain rules and compute the exact witness bytes to move onto `budget`.
    pub(crate) fn plan_budget_transfer(
        &self,
        budget: &Arc<Budget>,
    ) -> Result<Option<usize>, BudgetFailure> {
        let source = self.held.budget();
        if Arc::ptr_eq(source, budget) {
            return Ok(None);
        }
        let n = self.held.bytes();
        if n != 0
            && source.parent().is_some()
            && budget.parent().is_some()
            && source.domain() != budget.domain()
        {
            return Err(BudgetFailure::parent(
                sparkles_budget::ParentRefused::ForeignDomain,
            ));
        }
        Ok(Some(n))
    }

    /// Commit a validated transfer plan using already-prepared credit on `budget`.
    pub(crate) fn apply_budget_transfer(&mut self, plan: Option<usize>, prepared: &mut Held) {
        if let Some(n) = plan {
            let mut h = prepared.split(n);
            std::mem::swap(&mut self.held, &mut h);
            drop(h);
        }
    }

    /// [`heap_bytes`](Self::heap_bytes) without the check, in constant time.
    fn heap_bytes_now(&self) -> usize {
        self.node_bytes
            + self.proofs.as_ref().map_or(0, |p| p.bytes())
            + (self.nodes.capacity() - self.nodes.len()) * size_of::<Node>()
            + self.free.capacity() * 4
            + self.index.allocation_size()
            + self.rev.allocation_size()
            + self.rev_cap * 4
    }

    fn node(&self, t: &Triple) -> Option<u32> {
        self.index.get(t).copied()
    }

    fn add_node(&mut self, t: Triple, key: Option<FactKey>) -> Result<u32, BudgetFailure> {
        if let Some(&i) = self.index.get(&t) {
            return Ok(i);
        }
        let mut pushes = Pushes::default();
        if self.free.is_empty() {
            pushes.push(&self.nodes);
        }
        let excess = pushes.reserve(&mut self.index, 1, &mut self.held)?;
        let n = Node {
            t,
            key,
            w: Vec::new(),
            span: [0; 3],
            local: false,
            trunc: false,
            live: true,
        };
        self.totals.replace(Totals::default(), &n);
        let i = match self.free.pop() {
            Some(i) => {
                self.nodes[i as usize] = n;
                i
            }
            None => {
                self.nodes.push(n);
                self.node_bytes += size_of::<Node>();
                (self.nodes.len() - 1) as u32
            }
        };
        self.index.insert(t, i);
        self.held.shrink(excess);
        debug_assert_eq!(self.held.bytes(), self.heap_bytes_now());
        Ok(i)
    }

    fn remove_node(&mut self, i: u32) -> Result<(), BudgetFailure> {
        if !self.nodes[i as usize].live {
            return Ok(());
        }
        push_charged(&mut self.free, i, &mut self.held)?;
        let n = &mut self.nodes[i as usize];
        self.totals.change(n, |n| n.live = false);
        let gone = n.bytes() - size_of::<Node>();
        n.w = Vec::new();
        self.packed_words -= n.span[1] as usize;
        n.span = [0; 3];
        self.node_bytes -= gone;
        let t = n.t;
        self.index.remove(&t);
        self.held.shrink(gone);
        debug_assert_eq!(self.held.bytes(), self.heap_bytes_now());
        Ok(())
    }

    /// Replace the kept supports of node `i`, indexing the quads they name.
    fn set_charged(
        &mut self,
        i: u32,
        w: Vec<Witness>,
        payload: Held,
        local: bool,
        trunc: bool,
    ) -> Result<(), BudgetFailure> {
        let atoms = w
            .iter()
            .try_fold(0usize, |n, x| n.checked_add(x.len()))
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        let scratch = atoms
            .checked_mul(size_of::<FactKey>())
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        let _scratch = Held::try_new_exact(self.held.budget(), scratch)?;
        let mut added = Vec::with_capacity(atoms);
        let node = &self.nodes[i as usize];
        for x in &w {
            if node.w.contains(x) {
                continue;
            }
            for atom in x.atoms() {
                if let Atom::Fact(key) = atom {
                    added.push(*key);
                }
            }
        }
        added.sort_unstable();
        added.dedup();
        debug_assert_eq!(payload.bytes(), witnesses_bytes(&w));
        let mut pushes = Pushes::default();
        let mut missing = 0;
        for key in &added {
            if let Some(users) = self.rev.get(key) {
                pushes.push(users);
            } else {
                missing += 1;
                pushes.push(&Vec::<u32>::new());
            }
        }
        let excess = pushes.reserve(&mut self.rev, missing, &mut self.held)?;
        for key in added {
            let users = self.rev.entry(key).or_default();
            let cap = users.capacity();
            users.push(i);
            self.rev_cap += users.capacity() - cap;
            self.rev_entries += 1;
        }
        let node = &mut self.nodes[i as usize];
        self.held.shrink(excess);
        let before = node.bytes();
        let old = Totals::of(node);
        let retired = std::mem::replace(&mut node.w, w);
        node.local = local;
        node.trunc = trunc;
        self.totals.replace(old, node);
        let after = node.bytes();
        self.node_bytes = self.node_bytes + after - before;
        self.held.absorb(payload);
        drop(retired);
        self.held.shrink(before - size_of::<Node>());
        debug_assert_eq!(self.held.bytes(), self.heap_bytes_now());
        Ok(())
    }

    fn set_base_support(
        &mut self,
        i: u32,
        key: FactKey,
        local: bool,
        trunc: bool,
    ) -> Result<(), BudgetFailure> {
        let held =
            Held::try_new_exact(self.held.budget(), size_of::<Witness>() + size_of::<Atom>())?;
        self.set_charged(
            i,
            vec![Witness::new(vec![Atom::Fact(key)])],
            held,
            local,
            trunc,
        )
    }

    pub(crate) fn asserted_key(&self, t: &Triple) -> Option<FactKey> {
        self.nodes[self.node(t)? as usize].key
    }

    /// Only a node reached through the reverse index can lose a support.
    /// Old reverse entries are harmless since the current supports decide.
    pub(crate) fn affected(&self, key: &FactKey) -> impl Iterator<Item = u32> + '_ {
        self.rev.get(key).into_iter().flatten().copied()
    }

    pub(crate) fn truncated(&self, t: &Triple) -> bool {
        self.node(t).is_some_and(|i| self.nodes[i as usize].trunc)
    }

    /// Checking the input keys cannot prove which head a support derives.
    /// Even a later update can reuse an untouched or partially restored proof.
    pub(crate) fn can_authorize_visibility(&self) -> bool {
        self.loaded_commit.is_none()
    }

    pub(crate) fn supported(
        &self,
        t: &Triple,
        denied: &FxHashSet<FactKey>,
        affected: &FxHashSet<u32>,
    ) -> bool {
        // A reader may have obtained the slot before a new installation.
        if !self.can_authorize_visibility() {
            return false;
        }
        let Some(i) = self.node(t) else { return false };
        let node = &self.nodes[i as usize];
        if !node.live || (node.w.is_empty() && node.span[2] == 0) {
            return false;
        }
        if !affected.contains(&i) {
            return true;
        }
        node.packed(&self.proofs).any(|ids| {
            ids.iter()
                .all(|&i| !denied.contains(&self.proofs.as_ref().unwrap().keys[i as usize]))
        }) || node.w.iter().any(|w| {
            w.atoms()
                .iter()
                .all(|atom| matches!(atom, Atom::Fact(k) if !denied.contains(k)))
        })
    }

    /// The witnesses of `t` as an annotation of the `why` semiring: each kept support
    /// counts once, and the unknown count is 1 when supports may be missing. `None` when
    /// `t` is not a fact the witnesses know.
    pub(crate) fn ann(&self, t: &Triple) -> Option<Ann> {
        let n = &self.nodes[self.node(t)? as usize];
        Some(Ann::Why(Box::new(Why {
            unknown: n.trunc as i64,
            supports: n
                .w
                .iter()
                .cloned()
                .chain(n.decoded(&self.proofs))
                .map(|x| (x, 1))
                .collect(),
        })))
    }

    /// The witnesses of `t` as a reader sees them ([`Ann::report`]); the count is the
    /// number of kept supports. A fact of the base tier that no rule derives has its own
    /// quad as its only witness. `None` means `t` is not a fact; a snapshot read that
    /// fails is an error.
    pub(crate) fn report_with_keys(
        &self,
        c: &Closure,
        t: &Triple,
        [s, p, o]: &[Vec<u8>; 3],
    ) -> anyhow::Result<Option<Annotation>> {
        if let Some(a) = self.ann(t) {
            // the count is that of the kept witnesses; the unknown support only marks
            // the annotation truncated
            let mut r = a.report(self.max);
            r.count = r.witnesses.len() as i64;
            return Ok(Some(r));
        }
        if kind(c, t) != Kind::Base {
            return Ok(None);
        }
        // Probe the immutable snapshot directly. The base's memoized
        // contains path can grow a retained lookup table under the slot lock.
        // As in fact_key, choose the smallest key across all input copies.
        let Some(base) = c.graph.base() else {
            return Ok(None);
        };
        let mut smallest = None;
        for g in base.iter_graph_ids() {
            if base.snap.contains(&[Id(t[0]), Id(t[1]), Id(t[2]), g])? {
                let graph = if g == Id::DEFAULT_GRAPH {
                    None
                } else {
                    let Some(key) = c.terms.key_of(g.0) else {
                        return Ok(None);
                    };
                    Some(key)
                };
                let key = FactKey::of_keys(s, p, o, graph.as_deref());
                smallest = Some(smallest.map_or(key, |old: FactKey| old.min(key)));
            }
        }
        let Some(smallest) = smallest else {
            return Ok(None);
        };
        Ok(Some(Annotation {
            count: 1,
            lineage: Vec::new(),
            witnesses: vec![Witness::new(vec![Atom::Fact(smallest)])],
            truncated: hidden(c, self.opaque, t),
        }))
    }

    #[cfg(test)]
    pub(crate) fn report_of(&self, c: &Closure, t: &Triple) -> Option<Annotation> {
        self.report_with_keys(c, t, &t.map(|id| c.terms.key_of(id).unwrap_or_default()))
            .unwrap()
    }

    /// The facts whose kept witnesses name the input quad `k`.
    pub(crate) fn dependents(&self, k: &FactKey) -> Vec<Triple> {
        let Some(v) = self.rev.get(k) else {
            return Vec::new();
        };
        let mut out: Vec<Triple> = v
            .iter()
            .map(|&i| &self.nodes[i as usize])
            .filter(|n| n.live && n.names(&self.proofs, *k))
            .map(|n| n.t)
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Replace ids that moved (local ids the store now has).
    pub(crate) fn remap(&mut self, moved: &FxHashMap<u64, u64>) {
        if moved.is_empty() {
            return;
        }
        let m = |x: u64| moved.get(&x).copied().unwrap_or(x);
        self.index.clear();
        for (i, n) in self.nodes.iter_mut().enumerate() {
            if !n.live {
                continue;
            }
            n.t = [m(n.t[0]), m(n.t[1]), m(n.t[2])];
            self.index.insert(n.t, i as u32);
        }
    }

    /// Build the witnesses of every fact of `c`.
    pub(crate) fn build(
        c: &mut Closure,
        rules: &[CRule],
        max: usize,
        limits: &Limits,
    ) -> anyhow::Result<Witnesses> {
        let t0 = Instant::now();
        Self::check_max(max)?;
        let (plans, _plans_held) = Plans::charged(&mut c.graph, rules, &limits.budget, |_| false)?;
        let c = &*c;
        let abort = AtomicBool::new(false);
        let cx = Cx::new(c, rules, &plans, &abort, limits)?;
        let mut w = Witnesses::empty(max, &limits.budget);
        w.opaque = cx.opaque;
        // the facts that may be heads: every derived fact, and the base facts whose
        // predicate a head can have
        // the list is charged before it grows, and the scan stops at a refusal or when the
        // run is cancelled
        let mut held = Held::new(&limits.budget);
        let mut heads: Vec<Triple> = Vec::new();
        let mut stop: Option<anyhow::Error> = None;
        let mut push = |t: Triple, stop: &mut Option<anyhow::Error>| -> bool {
            if heads.len().is_multiple_of(1 << 16) && cancelled(&cx) {
                *stop = Some(anyhow::anyhow!("reasoning cancelled"));
                return false;
            }
            if let Err(e) = push_charged(&mut heads, t, &mut held) {
                *stop = Some(e.into());
                return false;
            }
            true
        };
        for (t, _) in c.live() {
            if !push(t, &mut stop) {
                break;
            }
        }
        if stop.is_none()
            && let Some(base) = c.graph.base()
        {
            let mut scan = |p: Option<u64>| base.for_each(None, p, None, |t| push(t, &mut stop));
            if plans.any_pred.is_empty() {
                let _predicates = Held::try_new(cx.budget, plans.by_pred.len() * size_of::<u64>())?;
                let mut ps: Vec<u64> = plans.by_pred.keys().copied().collect();
                ps.sort_unstable();
                for p in ps {
                    scan(Some(p))?;
                }
            } else {
                scan(None)?;
            }
        }
        if let Some(e) = stop {
            return Err(e);
        }
        heads.sort_unstable();
        heads.dedup();
        let mut pass = Pass {
            complete: true,
            ..Pass::default()
        };
        let sh = Held::try_new(cx.budget, heads.len() * size_of::<u32>())?;
        let mut seeds = Vec::with_capacity(heads.len());
        for &t in &heads {
            let key = (kind(c, &t) == Kind::Base)
                .then(|| fact_key(c, &t, cx.budget))
                .transpose()?;
            seeds.push(w.add_node(t, key)?);
            // the nodes charge themselves as they are added
            cx.budget.check()?;
        }
        // Intern in sorted head order. Limit simultaneously staged full
        // triples to one bounded wave and release it before starting more
        // searches. The remaining build holds only flat node IDs.
        const CHUNK: usize = 32;
        let wave = rayon::current_num_threads().clamp(1, 16) * CHUNK;
        for batch in heads.chunks(wave) {
            // the instances are charged as each head's are found
            type Chunk = anyhow::Result<(Vec<Found>, Held)>;
            let chunks =
                Held::try_new(cx.budget, batch.len().div_ceil(CHUNK) * size_of::<Chunk>())?;
            let found: Vec<Chunk> = batch
                .par_chunks(CHUNK)
                .map(|ch| {
                    let mut memo = Memo::default();
                    let mut owned = Held::try_new(cx.budget, ch.len() * size_of::<Found>())?;
                    let mut out = Vec::with_capacity(ch.len());
                    for &t in ch {
                        if cancelled(&cx) {
                            anyhow::bail!("reasoning cancelled");
                        }
                        out.push(cx.instances(t, &mut memo, &mut owned)?);
                    }
                    Ok((out, owned))
                })
                .collect();
            for (ch, chunk) in batch.chunks(CHUNK).zip(found) {
                let (found, mut owned) = chunk?;
                for (t, f) in ch.iter().zip(found) {
                    let fb = f.bytes();
                    let i = w.index[t];
                    let ins = f.into_nodes(&mut held, |u| match w.node(u) {
                        Some(j) => Ok(j),
                        None => {
                            let key = (kind(c, u) == Kind::Base)
                                .then(|| fact_key(c, u, cx.budget))
                                .transpose()?;
                            Ok(w.add_node(*u, key)?)
                        }
                    })?;
                    owned.shrink(fb);
                    grow_map(&mut pass.ins, &mut held)?;
                    pass.ins.insert(i, ins);
                    cx.budget.check()?;
                }
                // The chunk's backing allocation survives until its iterator drops.
            }
            drop(chunks);
        }
        let head_bytes = heads.capacity() * size_of::<Triple>();
        drop(heads);
        held.shrink(head_bytes);
        // the base facts that are premises only have their own quad
        for i in 0..w.nodes.len() as u32 {
            if !pass.ins.contains_key(&i)
                && let Some(k) = w.nodes[i as usize].key
            {
                let h = hidden(c, cx.opaque, &w.nodes[i as usize].t);
                w.set_base_support(i, k, h, h)?;
                cx.budget.check()?;
            }
        }
        // users from the instances
        let mut users: Table<u32, Vec<u32>> = Table::default();
        for (&h, ins) in &pass.ins {
            for b in ins.instances() {
                for &p in b.iter() {
                    if !users.contains_key(&p) {
                        grow_map(&mut users, &mut held)?;
                    }
                    push_charged(users.entry(p).or_default(), h, &mut held)?;
                }
            }
        }
        for v in users.values_mut() {
            v.sort_unstable();
            v.dedup();
        }
        pass.users = users;
        w.settle(&cx, seeds, sh, &mut pass)?;
        let evaluated = pass.evaluated;
        drop(pass);
        drop(held);
        debug_assert_eq!(w.held.bytes(), w.heap_bytes());
        w.finish_report(c, true, evaluated, t0);
        Ok(w)
    }

    /// Find, before an update deletes facts from `c`, what the update changes: the keys
    /// of the input quads that go, and the truncated facts and facts with such a key that
    /// a removed fact reaches. Called when the closure still holds every fact of the
    /// previous closure (and the removed explicit facts as candidates).
    pub(crate) fn prepare(
        &mut self,
        c: &mut Closure,
        rules: &[CRule],
        limits: &Limits,
        removed: &[Triple],
        moved: &[Triple],
        bound: &Bound,
    ) -> anyhow::Result<Prepared> {
        let mut p = Prepared::default();
        let mut start: Vec<Triple> = Vec::new();
        let mut reached = Held::new(&limits.budget);
        let mut scratch = Held::new(&limits.budget);
        for t in removed {
            bound.add(0)?;
            if let Some(i) = self.node(t)
                && let Some(k) = self
                    .totals
                    .change(&mut self.nodes[i as usize], |n| n.key.take())
            {
                insert_set_charged(&mut p.dead, k, &mut reached)?;
            }
            push_charged(&mut start, *t, &mut scratch)?;
        }
        for t in moved {
            if let Some(i) = self.node(t)
                && let Some(k) = self.nodes[i as usize].key
            {
                let now = fact_key(c, t, &limits.budget)?;
                if now != k {
                    bound.add(0)?;
                    insert_set_charged(&mut p.dead, k, &mut reached)?;
                    self.nodes[i as usize].key = Some(now);
                    push_charged(&mut p.rekeyed, i, &mut reached)?;
                    push_charged(&mut start, *t, &mut scratch)?;
                }
            }
        }
        if p.dead.is_empty() && start.is_empty() {
            return Ok(p);
        }
        let lost = self.lost(&p.dead, &mut scratch, bound)?;
        let (plans, _plans_held) = Plans::charged(&mut c.graph, rules, &limits.budget, |_| false)?;
        bound.add(0)?;
        let abort = AtomicBool::new(false);
        let mut cx = Cx::new(c, rules, &plans, &abort, limits)?;
        cx.bodies = Some(BodyIndex::new(rules, &plans, limits)?);
        let mut seen: FxHashSet<u32> = FxHashSet::default();
        // the removed facts that stay derived are evaluated again, as are the facts that
        // lost a kept support
        for t in &start {
            if let Some(i) = self.node(t)
                && insert_set_charged(&mut seen, i, &mut scratch)?
            {
                push_charged(&mut p.region, i, &mut reached)?;
            }
        }
        let mut queue = start;
        for &i in &lost {
            if insert_set_charged(&mut seen, i, &mut scratch)? {
                push_charged(&mut p.region, i, &mut reached)?;
                push_charged(&mut queue, self.nodes[i as usize].t, &mut scratch)?;
            }
        }
        let mut memo = Memo::default();
        bound.add(0)?;
        let mut visited = FxHashSet::default();
        for &x in &queue {
            insert_set_charged(&mut visited, x, &mut scratch)?;
        }
        let mut cursor = 0;
        while let Some(&x) = queue.get(cursor) {
            cursor += 1;
            if cancelled(&cx) {
                anyhow::bail!("reasoning cancelled");
            }
            let mut held = Held::new(cx.budget);
            for h in cx.users(&x, &mut memo, &mut held, Some(bound))? {
                if !insert_set_charged(&mut visited, h, &mut scratch)? {
                    continue;
                }
                bound.add(0)?;
                let Some(j) = self.node(&h) else {
                    continue;
                };
                if (self.nodes[j as usize].trunc || lost.contains(&j))
                    && insert_set_charged(&mut seen, j, &mut scratch)?
                {
                    bound.add(0)?;
                    push_charged(&mut p.region, j, &mut reached)?;
                    push_charged(&mut queue, h, &mut scratch)?;
                }
            }
        }
        bound.add(0)?;
        p.bodies = cx.bodies.take();
        p.held = Some(reached);
        Ok(p)
    }

    /// The nodes whose kept witnesses name one of `dead`.
    fn lost(
        &self,
        dead: &FxHashSet<FactKey>,
        held: &mut Held,
        bound: &Bound,
    ) -> anyhow::Result<FxHashSet<u32>> {
        let mut out = FxHashSet::default();
        for k in dead {
            for &i in self.rev.get(k).into_iter().flatten() {
                let n = &self.nodes[i as usize];
                if n.live && n.names(&self.proofs, *k) && insert_set_charged(&mut out, i, held)? {
                    bound.add(0)?;
                }
            }
        }
        Ok(out)
    }

    /// Bring the witnesses to the closure `c` after an update: the explicit facts
    /// `inserted` were added and `removed` ones taken out, `deleted` facts left the
    /// derived tier and `added` joined it, and `touched` default geometries changed.
    /// `prep` is what [`prepare`](Self::prepare) found before the deletion.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update(
        &mut self,
        c: &mut Closure,
        rules: &[CRule],
        limits: &Limits,
        prep: Prepared,
        inserted: &[Triple],
        removed: &[Triple],
        deleted: &[Triple],
        added: &[Triple],
        touched: &[Triple],
    ) -> anyhow::Result<bool> {
        let t0 = Instant::now();
        // the supports that name a quad that is gone
        // the seeds are charged as they are collected, until the pass charges its queue
        let mut sh = Held::new(&limits.budget);
        let mut seeds: Vec<u32> = Vec::new();
        for k in &prep.dead {
            let Some(v) = self.rev.remove(k) else {
                continue;
            };
            self.rev_entries -= v.len();
            self.rev_cap -= v.capacity();
            let users = self.held.split(v.capacity() * size_of::<u32>());
            for i in v {
                self.expand(i)?;
                let n = &mut self.nodes[i as usize];
                if !n.live {
                    continue;
                }
                let (before, bytes) = (n.w.len(), n.bytes());
                self.totals.change(n, |n| {
                    n.w.retain(|x| x.atoms().binary_search(&Atom::Fact(*k)).is_err())
                });
                if n.w.len() != before {
                    let freed = bytes - n.bytes();
                    self.node_bytes -= freed;
                    self.held.shrink(freed);
                    push_charged(&mut seeds, i, &mut sh)?;
                }
            }
            drop(users);
        }
        // the facts that left the closure
        for t in deleted.iter().chain(removed).chain(touched) {
            if let Some(i) = self.node(t)
                && !c.graph.try_contains(t)?
            {
                self.remove_node(i)?;
            }
        }
        // truncation is found again in the region
        for &i in &prep.region {
            let n = &mut self.nodes[i as usize];
            if n.live {
                self.totals.change(n, |n| n.trunc = false);
                n.local = false;
                push_charged(&mut seeds, i, &mut sh)?;
            }
        }
        for &i in &prep.rekeyed {
            push_charged(&mut seeds, i, &mut sh)?;
        }
        for t in inserted {
            if !c.graph.try_contains(t)? {
                continue;
            }
            let i = self.add_node(*t, None)?;
            if kind(c, t) == Kind::Base {
                let key = fact_key(c, t, &limits.budget)?;
                self.totals
                    .change(&mut self.nodes[i as usize], |n| n.key = Some(key));
            }
            push_charged(&mut seeds, i, &mut sh)?;
            self.held.budget().check()?;
        }
        for t in added.iter().chain(touched) {
            if c.graph.try_contains(t)? {
                push_charged(&mut seeds, self.add_node(*t, None)?, &mut sh)?;
                self.held.budget().check()?;
            }
        }
        // a fact that moved to the base tier by other means keeps its key current
        for t in removed {
            if let Some(i) = self.node(t)
                && kind(c, t) == Kind::Base
                && self.nodes[i as usize].key.is_none()
            {
                let key = fact_key(c, t, &limits.budget)?;
                self.totals
                    .change(&mut self.nodes[i as usize], |n| n.key = Some(key));
                push_charged(&mut seeds, i, &mut sh)?;
            }
        }
        seeds.retain(|&i| self.nodes[i as usize].live);
        seeds.sort_unstable();
        seeds.dedup();
        let (plans, _plans_held) = Plans::charged(&mut c.graph, rules, &limits.budget, |_| false)?;
        let c = &*c;
        let abort = AtomicBool::new(false);
        let mut cx = Cx::new(c, rules, &plans, &abort, limits)?;
        cx.bodies = Some(match prep.bodies {
            Some(index) if index.covers(rules, &plans, limits)? => index,
            _ => BodyIndex::new(rules, &plans, limits)?,
        });
        self.opaque = cx.opaque;
        let mut pass = Pass::default();
        self.settle(&cx, seeds, sh, &mut pass)?;
        if pass.rebuild {
            return Ok(false);
        }
        let evaluated = pass.evaluated;
        drop(pass);
        self.compact_rev()?;
        debug_assert_eq!(self.held.bytes(), self.heap_bytes());
        self.finish_report(c, false, evaluated, t0);
        Ok(true)
    }

    /// Drop the stale entries of the reverse index once they are most of it.
    fn compact_rev(&mut self) -> Result<(), BudgetFailure> {
        let live = self.totals.atoms;
        if self.rev_entries <= 2 * live + 1024 {
            return Ok(());
        }
        // the new index is charged as it is built, beside the old one
        let mut tmp = Held::new(self.held.budget());
        let mut rev: Table<FactKey, Vec<u32>> = Table::default();
        let (mut n, mut cap) = (0, 0);
        for (i, node) in self.nodes.iter().enumerate() {
            if !node.live {
                continue;
            }
            let mut scratch = Held::new(self.held.budget());
            let mut ks = Vec::new();
            for &id in node.packed(&self.proofs).flatten() {
                push_charged(
                    &mut ks,
                    self.proofs.as_ref().unwrap().keys[id as usize],
                    &mut scratch,
                )?;
            }
            for atom in node.w.iter().flat_map(|x| x.atoms()) {
                if let Atom::Fact(k) = atom {
                    push_charged(&mut ks, *k, &mut scratch)?;
                }
            }
            ks.sort_unstable();
            ks.dedup();
            for k in ks {
                if !rev.contains_key(&k) {
                    grow_map(&mut rev, &mut tmp)?;
                }
                let e = rev.entry(k).or_default();
                let c0 = e.capacity();
                push_charged(e, i as u32, &mut tmp)?;
                cap += e.capacity() - c0;
                n += 1;
            }
        }
        let retired = self.rev.allocation_size() + self.rev_cap * size_of::<u32>();
        self.rev = rev;
        self.rev_entries = n;
        self.rev_cap = cap;
        self.held.shrink(retired);
        self.held.absorb(tmp);
        debug_assert_eq!(self.held.bytes(), self.heap_bytes_now());
        Ok(())
    }

    fn finish_report(&mut self, _c: &Closure, built: bool, evaluated: u64, t0: Instant) {
        #[cfg(debug_assertions)]
        {
            let mut check = Totals::default();
            for n in self.nodes.iter().filter(|n| n.live) {
                debug_assert_eq!(kind(_c, &n.t) == Kind::Base, n.key.is_some());
                check.replace(Totals::default(), n);
            }
            debug_assert_eq!(self.totals, check);
        }
        self.report = WitnessReport {
            max_witnesses: self.max,
            built,
            evaluated,
            bytes: self.heap_bytes() as u64,
            millis: t0.elapsed().as_millis() as u64,
            facts: self.totals.facts,
            truncated: self.totals.truncated,
            witnesses: self.totals.witnesses,
        };
    }

    /// The instances of node `i` as nodes, read once per pass. Premises without a node
    /// get one: a base fact, whose own quad is a support, evaluated when it may be a head.
    fn ins<'p>(
        &mut self,
        cx: &Cx<'_>,
        pass: &'p mut Pass,
        i: u32,
        queue: &mut Vec<u32>,
        queued: &mut Held,
        memo: &mut Memo,
    ) -> anyhow::Result<&'p Ins> {
        if !pass.ins.contains_key(&i) {
            let t = self.nodes[i as usize].t;
            let held = pass.scratch.get_or_insert_with(|| Held::new(cx.budget));
            // the bodies are charged as they are found, and their nodes before they are kept
            let mut found = Held::new(cx.budget);
            let f = cx.instances(t, memo, &mut found)?;
            let ins = f.into_nodes(held, |u| {
                if let Some(j) = self.node(u) {
                    return Ok(j);
                }
                let base = kind(cx.c, u) == Kind::Base;
                let key = base.then(|| fact_key(cx.c, u, cx.budget)).transpose()?;
                let j = self.add_node(*u, key)?;
                if let Some(k) = key {
                    let h = hidden(cx.c, cx.opaque, u);
                    self.set_base_support(j, k, h, h)?;
                }
                if !base || cx.head_candidate(u) {
                    push_charged(queue, j, queued)?;
                }
                Ok(j)
            })?;
            drop(found);
            grow_map(&mut pass.ins, held)?;
            pass.ins.insert(i, ins);
        }
        Ok(&pass.ins[&i])
    }

    /// The nodes that are heads of instances with node `i` among their premises.
    fn users_of<'p>(
        &mut self,
        cx: &Cx<'_>,
        pass: &'p mut Pass,
        i: u32,
        memo: &mut Memo,
    ) -> anyhow::Result<&'p [u32]> {
        if pass.complete || pass.users.contains_key(&i) {
            return Ok(pass.users.get(&i).map_or(&[][..], Vec::as_slice));
        }
        let t = self.nodes[i as usize].t;
        let mut found = Held::new(cx.budget);
        let heads = cx.users(&t, memo, &mut found, None)?;
        // the cached list is charged to the pass before it is built
        pass.scratch
            .get_or_insert_with(|| Held::new(cx.budget))
            .try_grow(heads.len() * size_of::<u32>())?;
        let mut out = Vec::with_capacity(heads.len());
        for h in heads {
            out.push(match self.node(&h) {
                Some(j) => j,
                None => {
                    let key = (kind(cx.c, &h) == Kind::Base)
                        .then(|| fact_key(cx.c, &h, cx.budget))
                        .transpose()?;
                    self.add_node(h, key)?
                }
            });
        }
        drop(found);
        let held = pass.scratch.get_or_insert_with(|| Held::new(cx.budget));
        grow_map(&mut pass.users, held)?;
        Ok(pass.users.entry(i).or_insert(out).as_slice())
    }

    /// Evaluate the facts of `seeds`, and the users of every fact whose value changes,
    /// until no value changes.
    fn settle(
        &mut self,
        cx: &Cx<'_>,
        seeds: Vec<u32>,
        seed_charge: Held,
        pass: &mut Pass,
    ) -> anyhow::Result<()> {
        let cap = pool_cap(self.max);
        let mut wl = Held::new(cx.budget);
        let mut queue = Worklist::default();
        for i in seeds {
            queue.enqueue(i, &mut wl)?;
        }
        drop(seed_charge);
        let mut changes = Table::<u32, u32>::default();
        let mut memo = Memo::default();
        let mut more: Vec<u32> = Vec::new();
        let mut gone: Vec<u32> = Vec::new();
        let mut frozen: FxHashSet<u32> = FxHashSet::default();
        let mut ticks = 0u32;
        while let Some(i) = queue.pop() {
            ticks = ticks.wrapping_add(1);
            if ticks.is_multiple_of(256) && cancelled(cx) {
                anyhow::bail!("reasoning cancelled");
            }
            // the witnesses charge their growth as it happens
            cx.budget.check()?;
            if !self.nodes[i as usize].live {
                continue;
            }
            let t = self.nodes[i as usize].t;
            if !cx.c.graph.try_contains(&t)? {
                // not a fact of the closure: the node goes after the pass, whose caches
                // name it
                push_charged(&mut gone, i, &mut wl)?;
                continue;
            }
            let k = kind(cx.c, &t);
            match (k, self.nodes[i as usize].key) {
                (Kind::Base, None) => {
                    let key = fact_key(cx.c, &t, cx.budget)?;
                    self.totals
                        .change(&mut self.nodes[i as usize], |n| n.key = Some(key));
                }
                (Kind::Derived | Kind::Flagged, Some(_)) => self
                    .totals
                    .change(&mut self.nodes[i as usize], |n| n.key = None),
                _ => {}
            }
            pass.evaluated += 1;
            more.clear();
            let ins = self.ins(cx, pass, i, &mut more, &mut wl, &mut memo)?;
            self.expand(i)?;
            if self.packed_words != 0 {
                for &premise in ins.instances().flatten() {
                    self.expand(premise)?;
                }
            }
            // evaluate
            let n = &self.nodes[i as usize];
            let mut local = ins.unknown || ins.capped;
            let mut tmp = Held::new(self.held.budget());
            let mut pool: Vec<Witness> = Vec::new();
            match k {
                Kind::Base => {
                    let k = n.key.expect("the key was set above");
                    tmp.try_grow(size_of::<Atom>())?;
                    push_charged(&mut pool, Witness::new(vec![Atom::Fact(k)]), &mut tmp)?;
                    local |= hidden(cx.c, cx.opaque, &t);
                }
                Kind::Flagged => local = true,
                Kind::Derived => local |= ins.bodies.is_empty() || cx.opaque,
            }
            let mut trunc = false;
            let mut workspace = Held::new(cx.budget);
            let mut ws: Vec<&[Witness]> = Vec::new();
            for body in ins.instances() {
                ws.clear();
                for &p in body.iter() {
                    let pn = &self.nodes[p as usize];
                    trunc |= pn.trunc;
                    push_charged(&mut ws, pn.w.as_slice(), &mut workspace)?;
                }
                let (prod, over) = product(&ws, cap, &|| cancelled(cx), &mut tmp)?;
                local |= over;
                let slots = prod.capacity() * size_of::<Witness>();
                for x in prod {
                    insert_min(&mut pool, x, &mut tmp)?;
                }
                tmp.shrink(slots);
                if pool.len() > cap {
                    truncate(&mut pool, cap, &mut tmp);
                    local = true;
                }
            }
            if pool.len() > self.max {
                truncate(&mut pool, self.max, &mut tmp);
                local = true;
            }
            // the empty support absorbs every other one: the fact follows from nothing,
            // and that is its only minimal support whatever its premises keep
            if pool.first().is_some_and(Witness::is_empty) {
                truncate(&mut pool, 1, &mut tmp);
                local = false;
                trunc = false;
            }
            let trunc = trunc || local;
            // Keep the pool charged until replacement or drop, including
            // any unused vector slots after absorption and truncation.
            debug_assert_eq!(tmp.bytes(), witnesses_bytes(&pool));
            let n = &self.nodes[i as usize];
            let same = n.w == pool && n.local == local && n.trunc == trunc;
            if cx.lists && !same && (t[1] == cx.first || t[1] == cx.rest) && !pass.complete {
                pass.rebuild = true;
                return Ok(());
            }
            for &j in &more {
                queue.enqueue(j, &mut wl)?;
            }
            if same {
                continue;
            }
            let was = n.trunc;
            if !changes.contains_key(&i) {
                grow_map(&mut changes, &mut wl)?;
            }
            let c = changes.entry(i).or_insert(0);
            *c += 1;
            if *c > MAX_CHANGES {
                // frozen: the value stays, known to be incomplete
                insert_set_charged(&mut frozen, i, &mut wl)?;
                if !n.trunc {
                    let node = &mut self.nodes[i as usize];
                    node.local = true;
                    self.totals.change(node, |n| n.trunc = true);
                } else {
                    continue;
                }
            } else {
                self.set_charged(i, pool, tmp, local, trunc)?;
            }
            if was && !trunc {
                // the truncation of the facts downstream may rest on this fact's, also
                // through a cycle of truncated facts: it is reset for all of them and
                // found again, so that it stays the least one
                let mut scratch = Held::new(cx.budget);
                let mut stack = Vec::new();
                push_charged(&mut stack, i, &mut scratch)?;
                while let Some(x) = stack.pop() {
                    for &u in self.users_of(cx, pass, x, &mut memo)? {
                        let un = &mut self.nodes[u as usize];
                        if un.live && un.trunc && !frozen.contains(&u) {
                            self.totals.change(un, |n| n.trunc = false);
                            push_charged(&mut stack, u, &mut scratch)?;
                            queue.enqueue(u, &mut wl)?;
                        }
                    }
                }
            }
            for &u in self.users_of(cx, pass, i, &mut memo)? {
                queue.enqueue(u, &mut wl)?;
            }
        }
        for i in gone {
            if !cx.c.graph.try_contains(&self.nodes[i as usize].t)? {
                self.remove_node(i)?;
            }
        }
        Ok(())
    }
}

#[test]
fn packed_proofs_preserve_order_and_isolate_rollback() {
    use sparkles_incremental::prov::Key128;
    let budget = Budget::unlimited();
    let mut w = Witnesses::empty(8, &budget);
    let keys = [31, 7, 17].map(|id| FactKey(Key128::from_u128(id)));
    let facts = keys.map(Atom::Fact);
    let supports = vec![
        Witness::new(vec![facts[2]]),
        Witness::new(facts[..2].to_vec()),
    ];
    for j in 0..64 {
        let i = w.add_node([j, 2, 3], None).unwrap();
        let ws = supports.clone();
        let held = Held::try_new_exact(&budget, witnesses_bytes(&ws)).unwrap();
        w.set_charged(i, ws, held, false, false).unwrap();
    }
    let old = w.heap_bytes();
    let totals = w.totals;
    w.pack();
    assert!(w.heap_bytes() < old);
    assert_eq!(w.proofs.as_ref().unwrap().words.len(), 5);
    assert_eq!(w.packed_words, 64 * 5);
    let t = [0, 2, 3];
    let expected = w.ann(&t).unwrap().report(8);
    assert_eq!(expected.witnesses, supports);
    let mut copy = w.try_clone_with_budget(&budget).unwrap();
    assert!(Arc::ptr_eq(
        w.proofs.as_ref().unwrap(),
        copy.proofs.as_ref().unwrap()
    ));
    copy.expand(0).unwrap();
    assert_eq!(copy.nodes[0].w, supports);
    copy.remove_node(0).unwrap();
    assert_eq!(copy.dependents(&keys[0]).len(), 63);
    assert_eq!(w.dependents(&keys[0]).len(), 64);
    assert_eq!(w.totals, totals);
    assert_eq!(w.held.bytes(), w.heap_bytes());
    assert_eq!(copy.held.bytes(), copy.heap_bytes());
    for i in 1..64 {
        copy.remove_node(i).unwrap();
    }
    copy.pack();
    assert!(copy.proofs.is_none());
    assert_eq!(copy.held.bytes(), copy.heap_bytes());
    assert_eq!(w.dependents(&keys[0]).len(), 64);
    drop((w, copy));
    assert_eq!(budget.used(), 0);
}

#[cfg(test)]
#[path = "witness_tests.rs"]
mod tests;
