//! Net differences between two readable commits ([`Store::diff`]).
//!
//! Every change a WAL records took effect: an insert is logged only for an absent quad
//! and a delete only for a present one. The net difference between two commits is then
//! the symmetric difference of the changes between them: each change toggles its quad in
//! a map of net changes, and a quad changed back cancels out. Memory is proportional to
//! the quads that changed, and nothing outside the log range is read.
//!
//! A range of commits is walked through the WALs of the retained generations. A
//! compaction does not change the data, so the walk continues in the next generation's
//! log from its base. A bulk commit has no WAL records, and history can have gaps where
//! a generation was collected: those stretches are compared state against state, by
//! translating the older state's quads into the newer generation's ids, sorting them, and
//! merging them with a sorted scan of the newer state. In-memory stores compare the
//! retained snapshots: two states of one generation differ only in their deltas.
//!
//! Generation ids are local to a generation, so the result holds every quad as the
//! vocabulary keys of its terms, which every generation shares.

use super::*;
use crate::history::{At, Resolved};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::hash_map::Entry;
use std::time::Instant;

/// A quad as the vocabulary keys of its graph, subject, predicate and object (the
/// default graph's key is empty). Ordered by graph, then subject, predicate, object.
pub(crate) type QuadKey = [Arc<[u8]>; 4];

/// How a quad changed between `from` and `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiffOp {
    /// in `to`, not in `from`
    Add,
    /// in `from`, not in `to`
    Remove,
}

impl DiffOp {
    /// `+` or `-`
    pub fn sign(self) -> char {
        match self {
            DiffOp::Add => '+',
            DiffOp::Remove => '-',
        }
    }
}

/// How a diff was computed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffMethod {
    /// the two commits are the same state
    Same,
    /// from the write-ahead logs alone
    Log,
    /// at least one stretch compared state against state (a bulk commit, a gap in the
    /// retained history, or an in-memory store)
    Compare,
}

impl DiffMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            DiffMethod::Same => "same",
            DiffMethod::Log => "log",
            DiffMethod::Compare => "compare",
        }
    }
}

/// Options of [`Store::diff`].
#[derive(Clone, Default)]
pub struct DiffOptions {
    /// only the changes in this graph
    pub graph: Option<GraphName>,
    /// The most quads the net change, and the sort buffer of a state comparison, may
    /// hold (0: no limit). Beyond it the diff fails with a `rows` budget error.
    pub max_quads: u64,
    pub cancel: Option<Arc<AtomicBool>>,
    pub deadline: Option<Instant>,
    /// The graphs the caller may read (`None`: every graph). Changes in other graphs are
    /// left out before they count against `max_quads`.
    pub graphs: Option<Arc<crate::access::GraphAccess>>,
    /// Only the changes whose subject or object is one of these terms (term keys, as
    /// [`crate::id::term_key`] writes them). `None` keeps every change.
    pub terms: Option<Arc<FxHashSet<Arc<[u8]>>>>,
}

impl DiffOptions {
    /// Keep only the changes whose subject or object is one of `terms`.
    pub fn only_terms<'a>(mut self, terms: impl IntoIterator<Item = &'a oxrdf::Term>) -> Self {
        let set: FxHashSet<Arc<[u8]>> = terms
            .into_iter()
            .map(|t| Arc::from(crate::id::term_key(t)))
            .collect();
        self.terms = Some(Arc::new(set));
        self
    }

    pub(super) fn check(&self) -> Result<()> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(Error::Cancelled);
        }
        if self.deadline.is_some_and(|t| Instant::now() > t) {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    fn over(&self, n: u64) -> Result<()> {
        if self.max_quads > 0 && n > self.max_quads {
            return Err(Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Rows,
                limit: self.max_quads,
                requested: n,
            }));
        }
        Ok(())
    }
}

/// A change of [`Store::changed_ids`]: a quad as ids, and whether it was added.
pub type IdChange = ([Id; 4], bool);

/// The net difference between two commits: what `to` has that `from` lacks (added) and
/// the reverse (removed). Changes are ordered removals first, then additions, each by
/// graph, subject, predicate and object.
pub struct Diff {
    pub from: Resolved,
    pub to: Resolved,
    pub added: u64,
    pub removed: u64,
    pub method: DiffMethod,
    /// WAL changes read
    pub log_changes: u64,
    /// quads read by state comparisons
    pub compared: u64,
    pub(super) changes: Vec<(QuadKey, DiffOp)>,
}

impl Diff {
    pub fn len(&self) -> usize {
        self.changes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// The changes as quads, in order.
    pub fn iter(&self) -> impl Iterator<Item = (DiffOp, Quad)> + '_ {
        self.changes
            .iter()
            .filter_map(|(k, op)| key_quad(k).map(|q| (*op, q)))
    }

    /// The changes as the vocabulary keys of their graph, subject, predicate and object
    /// (the default graph's key is empty), in order. Keys are the same in every
    /// generation; [`key_id`] finds a key's id in a snapshot.
    pub fn keys(&self) -> impl Iterator<Item = (DiffOp, &[Arc<[u8]>; 4])> + '_ {
        self.changes.iter().map(|(k, op)| (*op, k))
    }

    /// The changes from position `start`, at most `n` of them.
    pub fn slice(&self, start: usize, n: usize) -> impl Iterator<Item = (DiffOp, Quad)> + '_ {
        self.changes
            .iter()
            .skip(start)
            .take(n)
            .filter_map(|(k, op)| key_quad(k).map(|q| (*op, q)))
    }
}

/// The id of a term (or graph) key of a [`Diff`] in `snap`, if the snapshot has it. The
/// empty key is the default graph.
pub fn key_id(snap: &Snapshot, key: &[u8]) -> Option<Id> {
    match key.first() {
        None => Some(Id::DEFAULT_GRAPH),
        Some(b'_') => {
            let b: [u8; 8] = key.get(1..9)?.try_into().ok()?;
            Some(Id::new(Tag::BNode, u64::from_be_bytes(b)))
        }
        Some(b'"') => match crate::id::key_to_term(key) {
            t @ Term::Literal(_) => crate::id::inline_id(&t).or_else(|| snap.lookup_key(key)),
            _ => None,
        },
        Some(_) => snap.lookup_key(key),
    }
}

/// The quad of a key (`None` for keys that no quad can have).
pub(super) fn key_quad(k: &QuadKey) -> Option<Quad> {
    let s = match crate::id::key_to_term(&k[1]) {
        Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
        Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
        _ => return None,
    };
    let Term::NamedNode(p) = crate::id::key_to_term(&k[2]) else {
        return None;
    };
    let o = crate::id::key_to_term(&k[3]);
    let g = if k[0].is_empty() {
        GraphName::DefaultGraph
    } else {
        match crate::id::key_to_term(&k[0]) {
            Term::NamedNode(n) => GraphName::NamedNode(n),
            Term::BlankNode(b) => GraphName::BlankNode(b),
            _ => return None,
        }
    };
    Some(Quad::new(s, p, o, g))
}

/// The vocabulary key of a graph name (empty for the default graph).
fn graph_key(g: &GraphName) -> Vec<u8> {
    match g {
        GraphName::DefaultGraph => Vec::new(),
        GraphName::NamedNode(n) => crate::id::iri_key(n.as_str()),
        GraphName::BlankNode(b) => crate::id::term_key(&Term::BlankNode(b.clone())),
    }
}

/// The id of a graph name in a generation (its whole delta vocabulary included).
fn graph_id(g: &Generation, name: &GraphName) -> Option<Id> {
    match name {
        GraphName::DefaultGraph => Some(Id::DEFAULT_GRAPH),
        GraphName::BlankNode(b) => parse_bnode_label(b.as_str()),
        GraphName::NamedNode(_) => {
            let key = graph_key(name);
            g.vocab
                .find(&key)
                .ok()
                .map(Id::vocab)
                .or_else(|| g.dvocab.find(&key).map(Id::delta))
        }
    }
}

/// Turns one generation's ids into vocabulary keys, remembering the ones it has seen.
pub(super) struct Keys<'a> {
    generation: &'a Generation,
    seen: FxHashMap<Id, Arc<[u8]>>,
}

impl<'a> Keys<'a> {
    pub(super) fn new(generation: &'a Generation) -> Keys<'a> {
        Keys {
            generation,
            seen: FxHashMap::default(),
        }
    }

    fn key(&mut self, id: Id) -> Result<Arc<[u8]>> {
        if let Some(k) = self.seen.get(&id) {
            return Ok(k.clone());
        }
        let g = self.generation;
        let key: Vec<u8> = match id.tag() {
            Tag::Vocab => g.vocab.get(id.payload()).ok_or_else(|| dangling(id))?,
            Tag::Delta => g.dvocab.get(id.payload()).ok_or_else(|| dangling(id))?,
            Tag::BNode => {
                let mut k = vec![b'_'];
                k.extend_from_slice(&id.payload().to_be_bytes());
                k
            }
            Tag::Special if id == Id::DEFAULT_GRAPH => Vec::new(),
            _ => {
                let l = crate::id::inline_to_literal(id).ok_or_else(|| dangling(id))?;
                let mut k = Vec::new();
                crate::id::write_literal_key(&l, &mut k);
                k
            }
        };
        let key: Arc<[u8]> = key.into();
        // the terms of a large diff need not all stay cached
        if self.seen.len() >= 1 << 20 {
            self.seen.clear();
        }
        self.seen.insert(id, key.clone());
        Ok(key)
    }

    /// The key of a quad (`[s, p, o, g]` ids).
    pub(super) fn quad(&mut self, q: &[Id; 4]) -> Result<QuadKey> {
        Ok([
            self.key(q[3])?,
            self.key(q[0])?,
            self.key(q[1])?,
            self.key(q[2])?,
        ])
    }
}

fn dangling(id: Id) -> Error {
    Error::Corrupt(format!("dangling id {id:?} in a diff"))
}

/// The net changes found so far: each effective change toggles its quad.
struct Net<'o> {
    map: FxHashMap<QuadKey, bool>,
    opts: &'o DiffOptions,
    /// whether each graph (by key) is readable, under `opts.graphs`
    readable: FxHashMap<Arc<[u8]>, bool>,
}

/// Whether the graph of a quad key may be read under `access`, remembered per graph in
/// `memo`.
pub(crate) fn readable_key(
    access: &crate::access::GraphAccess,
    memo: &mut FxHashMap<Arc<[u8]>, bool>,
    k: &QuadKey,
) -> bool {
    if let Some(ok) = memo.get(&k[0]) {
        return *ok;
    }
    let ok = if k[0].is_empty() {
        access.read.default_graph()
    } else {
        access.readable(Some(&crate::id::key_to_term(&k[0])))
    };
    memo.insert(k[0].clone(), ok);
    ok
}

/// Whether a quad key is visible under `access`: its graph is read, and (for rules
/// that depend on the quad alone) no protection hides it.
pub(crate) fn visible_key(
    access: &crate::access::GraphAccess,
    memo: &mut FxHashMap<Arc<[u8]>, bool>,
    k: &QuadKey,
) -> bool {
    if !access.read.is_all() && !readable_key(access, memo, k) {
        return false;
    }
    // rules that depend on the data are applied to the states compared instead
    match access
        .triples
        .as_ref()
        .filter(|t| t.hides() && t.state_independent())
    {
        Some(t) => {
            let oxrdf::Term::NamedNode(p) = crate::id::key_to_term(&k[2]) else {
                return true;
            };
            let g = (!k[0].is_empty()).then(|| crate::id::key_to_term(&k[0]));
            !t.hides_quad(p.as_str(), g.as_ref())
        }
        None => true,
    }
}

impl Net<'_> {
    fn toggle(&mut self, k: QuadKey, added: bool) -> Result<()> {
        if let Some(a) = self.opts.graphs.as_ref().filter(|a| !a.reads_everything())
            && !visible_key(a, &mut self.readable, &k)
        {
            return Ok(());
        }
        if let Some(t) = &self.opts.terms
            && !t.contains(&*k[1])
            && !t.contains(&*k[3])
        {
            return Ok(());
        }
        match self.map.entry(k) {
            Entry::Occupied(e) => {
                // a change back: the quad is as it was at `from`
                debug_assert_ne!(*e.get(), added);
                e.remove();
            }
            Entry::Vacant(e) => {
                e.insert(added);
                if self.map.len() & 0xFFFF == 0 {
                    self.opts.over(self.map.len() as u64)?;
                    self.opts.check()?;
                }
            }
        }
        Ok(())
    }
}

/// One stretch of a range of commits.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// walk generation `generation`'s log from after commit `after` through `through`
    Log {
        generation: u32,
        after: u64,
        through: u64,
    },
    /// compare state `a` with state `b`
    Compare { a: u64, b: u64 },
}

/// An atomic, pre-opened step of a change-feed or replay plan whose generation handles
/// and WAL descriptors were acquired under the same `HistoryState` lock as the plan.
pub(super) enum OpenedStep {
    Log {
        generation_no: u32,
        generation: Arc<Generation>,
        cursor: super::wal::WalCursor,
        after: u64,
        through: u64,
    },
    /// Single bulk commit (`b == a + 1`): compare adjacent states `a` and `b`.
    Compare { a: u64, b: u64 },
}

/// The stretches that lead from commit `lo` to commit `hi` (`lo < hi`, both readable):
/// the logs of the retained generations where they cover the range, state comparisons
/// across bulk commits and gaps. `gens` holds `(number, base, end)` of every retained
/// generation.
fn plan(gens: &[(u32, u64, u64)], lo: u64, hi: u64) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut s = lo;
    while s < hi {
        // the log that reaches furthest from `s` (its base at or before `s`)
        let best = gens
            .iter()
            .filter(|&&(_, b, e)| b <= s && s < e)
            .max_by_key(|&&(no, _, e)| (e, no));
        match best {
            Some(&(no, _, e)) => {
                let through = e.min(hi);
                steps.push(Step::Log {
                    generation: no,
                    after: s,
                    through,
                });
                s = through;
            }
            None => {
                // compare up to the next generation's base (readable), or `hi`
                let next = gens
                    .iter()
                    .map(|&(_, b, _)| b)
                    .filter(|&b| b > s && b <= hi)
                    .min()
                    .unwrap_or(hi);
                steps.push(Step::Compare { a: s, b: next });
                s = next;
            }
        }
    }
    steps
}

/// `(number, base, end)` of every retained generation, as [`plan`] takes them. The log of
/// the current generation ends at the head.
fn retained_logs(
    h: &crate::history::HistoryState,
    current: u32,
    head: u64,
) -> Vec<(u32, u64, u64)> {
    h.gens
        .iter()
        .map(|(&no, g)| (no, g.base.seq, if no == current { head } else { g.end }))
        .collect()
}

/// A retained generation, its history entry and its open log.
type RetainedLog = (Arc<Generation>, crate::history::GenEntry, File);

/// Read the changes of the commits after `after` through `through` from a generation's
/// WAL, streaming from the cursor (at or before the end of `after`). The commits are
/// numbered as [`replay_wal`] numbers them. A checksum mismatch, or a log that ends
/// before `through`, is [`Error::Corrupt`].
fn walk_wal(
    c: &mut super::wal::WalCursor,
    after: u64,
    through: u64,
    o: &DiffOptions,
    f: &mut dyn FnMut(u8, [Id; 4]) -> Result<()>,
) -> Result<u64> {
    if after >= through {
        return Ok(0);
    }
    let mut changes = 0u64;
    loop {
        let Some((seq, txn)) = c.next()? else {
            return Err(Error::Corrupt(format!(
                "{}: the log ends before commit {through}",
                c.path().display()
            )));
        };
        if seq > after && seq <= through {
            for d in txn.as_chunks::<WAL_REC>().0 {
                if !wal_is_quad(d[0]) {
                    continue;
                }
                f(d[0], super::wal::record_quad(d))?;
                changes += 1;
                if changes & 0xFFFF == 0 {
                    o.check()?;
                }
            }
        }
        if seq >= through {
            return Ok(changes);
        }
    }
}

/// Add the difference between states `a` and `b` (as changes from `a` to `b`) to `net`.
/// Returns the quads read.
fn compare_states(a: &Snapshot, b: &Snapshot, net: &mut Net<'_>) -> Result<u64> {
    let opts = net.opts;
    if Arc::ptr_eq(&a.generation, &b.generation) {
        return compare_deltas(a, b, net);
    }
    let (ga, gb) = (&a.generation, &b.generation);
    let prefix_a: Vec<u64>;
    let prefix_b: Vec<u64>;
    match &opts.graph {
        Some(g) => {
            let (ia, ib) = (graph_id(ga, g), graph_id(gb, g));
            if ia.is_none() && ib.is_none() {
                return Ok(0);
            }
            // a graph one side does not know is empty there
            prefix_a = vec![ia.map_or(u64::MAX, |i| i.0)];
            prefix_b = vec![ib.map_or(u64::MAX, |i| i.0)];
        }
        None => {
            prefix_a = Vec::new();
            prefix_b = Vec::new();
        }
    }
    let mut keys_a = Keys::new(ga);
    let mut keys_b = Keys::new(gb);
    // a's quads in b's ids, as GSPO keys; quads with a term b does not know are removed
    let mut map: FxHashMap<Id, Option<Id>> = FxHashMap::default();
    let mut sorted: Vec<Key> = Vec::new();
    let mut read = 0u64;
    let mut gone: Vec<[Id; 4]> = Vec::new();
    let mut err: Option<Error> = None;
    a.scan(Perm::Gspo, &prefix_a, |c| {
        let mut visit = |k: &Key| -> Result<()> {
            read += 1;
            if read & 0xFFFF == 0 {
                opts.check()?;
            }
            let q = Perm::Gspo.to_quad(k);
            let mut t = [Id::UNDEF; 4];
            for i in 0..4 {
                let id = q[i];
                t[i] = if matches!(id.tag(), Tag::Vocab | Tag::Delta) {
                    let m = match map.get(&id) {
                        Some(m) => *m,
                        None => {
                            let key = a.key(id).ok_or_else(|| dangling(id))?;
                            let m = b.lookup_key(&key);
                            if map.len() >= 1 << 22 {
                                map.clear();
                            }
                            map.insert(id, m);
                            m
                        }
                    };
                    match m {
                        Some(m) => m,
                        None => {
                            gone.push(q);
                            return Ok(());
                        }
                    }
                } else {
                    id
                };
            }
            sorted.push(Perm::Gspo.to_key(&t));
            opts.over(sorted.len() as u64)?;
            Ok(())
        };
        let r = match c {
            Chunk::Block(blk, s, e) => (s..e).try_for_each(|i| visit(&blk.key(i))),
            Chunk::Row(k) => visit(&k),
        };
        match r {
            Ok(()) => Ok(true),
            Err(e) => {
                err = Some(e);
                Ok(false)
            }
        }
    })?;
    if let Some(e) = err {
        return Err(e);
    }
    for q in gone {
        let k = keys_a.quad(&q)?;
        net.toggle(k, false)?;
    }
    sorted.sort_unstable();
    // merge with b's sorted scan
    let mut i = 0usize;
    let mut err: Option<Error> = None;
    b.scan(Perm::Gspo, &prefix_b, |c| {
        let mut visit = |k: Key| -> Result<()> {
            read += 1;
            if read & 0xFFFF == 0 {
                opts.check()?;
            }
            while i < sorted.len() && sorted[i] < k {
                let q = keys_b.quad(&Perm::Gspo.to_quad(&sorted[i]))?;
                net.toggle(q, false)?;
                i += 1;
            }
            if i < sorted.len() && sorted[i] == k {
                i += 1;
            } else {
                let q = keys_b.quad(&Perm::Gspo.to_quad(&k))?;
                net.toggle(q, true)?;
            }
            Ok(())
        };
        let r = match c {
            Chunk::Block(blk, s, e) => (s..e).try_for_each(|j| visit(blk.key(j))),
            Chunk::Row(k) => visit(k),
        };
        match r {
            Ok(()) => Ok(true),
            Err(e) => {
                err = Some(e);
                Ok(false)
            }
        }
    })?;
    if let Some(e) = err {
        return Err(e);
    }
    for k in &sorted[i..] {
        let q = keys_b.quad(&Perm::Gspo.to_quad(k))?;
        net.toggle(q, false)?;
    }
    Ok(read)
}

/// The net changes from state `a` to state `b`, removals first, each by graph, subject,
/// predicate and object. A state comparison under `o`'s budget and deadline (a write
/// preview of a bulk write).
pub(super) fn compare_changes(
    a: &Snapshot,
    b: &Snapshot,
    o: &DiffOptions,
) -> Result<Vec<(DiffOp, Quad)>> {
    let mut net = Net {
        map: FxHashMap::default(),
        opts: o,
        readable: FxHashMap::default(),
    };
    compare_states(a, b, &mut net)?;
    o.over(net.map.len() as u64)?;
    let mut changes: Vec<(QuadKey, bool)> = net.map.into_iter().collect();
    changes.sort_unstable_by(|x, y| (x.1, &x.0).cmp(&(y.1, &y.0)));
    Ok(changes
        .into_iter()
        .filter_map(|(k, added)| {
            let op = if added { DiffOp::Add } else { DiffOp::Remove };
            key_quad(&k).map(|q| (op, q))
        })
        .collect())
}

/// Two states of one generation differ only where their deltas do.
fn compare_deltas(a: &Snapshot, b: &Snapshot, net: &mut Net<'_>) -> Result<u64> {
    let spo = Perm::Spo.index();
    let gid = match &net.opts.graph {
        Some(g) => match graph_id(&a.generation, g) {
            Some(i) => Some(i),
            None => return Ok(0),
        },
        None => None,
    };
    let mut keys = Keys::new(&a.generation);
    let mut seen: rustc_hash::FxHashSet<Key> = Default::default();
    let mut read = 0u64;
    let sets = [
        &a.delta.ins[spo],
        &a.delta.del[spo],
        &b.delta.ins[spo],
        &b.delta.del[spo],
    ];
    for set in sets {
        for k in set.iter() {
            read += 1;
            if !seen.insert(*k) {
                continue;
            }
            let q = Perm::Spo.to_quad(k);
            if gid.is_some_and(|g| q[3] != g) {
                continue;
            }
            let (pa, pb) = (a.contains(&q)?, b.contains(&q)?);
            if pa != pb {
                net.toggle(keys.quad(&q)?, pb)?;
            }
        }
    }
    Ok(read)
}

/// A light record of one state: its delta and commit, without holding its generation.
/// A later state of the same generation can be compared with it
/// ([`Store::diff_since`]), which an in-memory store, whose past states are not kept
/// without a retention window, cannot do by commit.
#[derive(Clone)]
pub struct StateMark {
    generation: std::sync::Weak<Generation>,
    delta: Delta,
    dvocab_len: u64,
    commit: u64,
}

impl StateMark {
    /// The commit of the marked state.
    pub fn commit(&self) -> u64 {
        self.commit
    }
}

impl Snapshot {
    /// Mark this state for [`Store::diff_since`].
    pub fn mark(&self) -> StateMark {
        StateMark {
            generation: Arc::downgrade(&self.generation),
            delta: self.delta.clone(),
            dvocab_len: self.dvocab_len,
            commit: self.commit,
        }
    }
}

impl Store {
    /// The net difference from a marked state to `to`, from their deltas, when both
    /// are states of one generation (`None` otherwise, or when either commit's metadata
    /// is gone). The cost is proportional to the two deltas.
    pub fn diff_since(
        &self,
        mark: &StateMark,
        to: &Snapshot,
        o: &DiffOptions,
    ) -> Result<Option<Diff>> {
        let Some(generation) = mark.generation.upgrade() else {
            return Ok(None);
        };
        if !Arc::ptr_eq(&generation, &to.generation) || mark.commit > to.commit {
            return Ok(None);
        }
        let head = self.head_commit();
        let (Ok(rf), Ok(rt)) = (
            self.resolve_with(&At::Commit(mark.commit), head),
            self.resolve_with(&At::Commit(to.commit), head),
        ) else {
            return Ok(None);
        };
        let from = Snapshot {
            delta: mark.delta.clone(),
            dvocab_len: mark.dvocab_len,
            commit: mark.commit,
            ..to.clone()
        };
        let mut net = Net {
            map: FxHashMap::default(),
            opts: o,
            readable: FxHashMap::default(),
        };
        let compared = compare_deltas(&from, to, &mut net)?;
        o.over(net.map.len() as u64)?;
        let mut changes: Vec<(QuadKey, DiffOp)> = net
            .map
            .into_iter()
            .map(|(k, added)| (k, if added { DiffOp::Add } else { DiffOp::Remove }))
            .collect();
        changes
            .sort_unstable_by(|x, y| (x.1 == DiffOp::Add, &x.0).cmp(&(y.1 == DiffOp::Add, &y.0)));
        let added = changes.iter().filter(|c| c.1 == DiffOp::Add).count() as u64;
        Ok(Some(Diff {
            removed: changes.len() as u64 - added,
            added,
            from: rf,
            to: rt,
            method: DiffMethod::Compare,
            log_changes: 0,
            compared,
            changes,
        }))
    }

    /// The net difference between the states at `from` and `to`, two readable commits
    /// in either order. Within the retained generations' logs it reads only the changes
    /// between the two commits; across a bulk commit, a gap in the retained history, or
    /// in an in-memory store it compares the two states.
    pub fn diff(&self, from: &At, to: &At, o: &DiffOptions) -> Result<Diff> {
        let head = self.head_commit();
        let rf = self.resolve_with(from, head)?;
        let rt = self.resolve_with(to, head)?;
        let (a, b) = (rf.commit.seq, rt.commit.seq);
        let (lo, hi) = (a.min(b), a.max(b));
        let mut net = Net {
            map: FxHashMap::default(),
            opts: o,
            readable: FxHashMap::default(),
        };
        let (mut log_changes, mut compared) = (0u64, 0u64);
        let mut method = DiffMethod::Same;
        // protections that depend on the data: the difference of the two states as the
        // view sees them, so that triples whose visibility changed count too
        let data_view = o.graphs.as_ref().filter(|a| {
            a.triples
                .as_ref()
                .is_some_and(|t| t.hides() && !t.state_independent())
        });
        if lo != hi
            && let Some(view) = data_view
        {
            for (r, at) in [(&rf, from), (&rt, to)] {
                self.check_readable(r, at)?;
            }
            method = DiffMethod::Compare;
            let (sa, _) = self.snapshot_at(&At::Commit(lo), &self.history_opts(o))?;
            let (sb, _) = self.snapshot_at(&At::Commit(hi), &self.history_opts(o))?;
            let (sa, sb) = (view.masked(&sa)?, view.masked(&sb)?);
            compared += compare_states(&sa, &sb, &mut net)?;
        } else if lo != hi
            && let Some(n) = self.diff_via_change_log(&rf, from, &rt, to, o, &mut net)?
        {
            // a state the generations no longer hold, or a bulk commit between them:
            // the change log has every commit's changes
            method = DiffMethod::Log;
            log_changes += n;
        } else if lo != hi {
            if self.root.is_some() {
                // both ends must be readable, whatever path leads between them
                for (r, at) in [(&rf, from), (&rt, to)] {
                    self.check_readable(r, at)?;
                }
                let steps = self.diff_plan(lo, hi)?;
                method = DiffMethod::Log;
                for step in steps {
                    match step {
                        Step::Log {
                            generation,
                            after,
                            through,
                        } => {
                            log_changes +=
                                self.diff_log(generation, after, through, o, &mut net)?;
                        }
                        Step::Compare { a, b } => {
                            method = DiffMethod::Compare;
                            compared += self.diff_compare(a, b, o, &mut net)?;
                        }
                    }
                }
            } else {
                method = DiffMethod::Compare;
                let (sa, _) = self.snapshot_at(&At::Commit(lo), &self.history_opts(o))?;
                let (sb, _) = self.snapshot_at(&At::Commit(hi), &self.history_opts(o))?;
                compared += compare_states(&sa, &sb, &mut net)?;
            }
        }
        o.over(net.map.len() as u64)?;
        // the changes were collected from the older commit to the newer one
        let flip = a > b;
        let mut changes: Vec<(QuadKey, DiffOp)> = net
            .map
            .into_iter()
            .map(|(k, added)| {
                let op = if added != flip {
                    DiffOp::Add
                } else {
                    DiffOp::Remove
                };
                (k, op)
            })
            .collect();
        changes
            .sort_unstable_by(|x, y| (x.1 == DiffOp::Add, &x.0).cmp(&(y.1 == DiffOp::Add, &y.0)));
        let added = changes.iter().filter(|c| c.1 == DiffOp::Add).count() as u64;
        Ok(Diff {
            removed: changes.len() as u64 - added,
            added,
            from: rf,
            to: rt,
            method,
            log_changes,
            compared,
            changes,
        })
    }

    /// The net changes of the graphs `graphs` in the commits after `after` through the
    /// commit of `to`, as quads of ids of `to`'s generation with whether each was added,
    /// read from that generation's log. `None` when that log does not hold every one of
    /// those commits: across a bulk commit or a compaction, after the generation was
    /// collected, and in a store without a log. [`diff`](Self::diff) then gives the
    /// changes as terms.
    ///
    /// A caller that works with the ids of `to`, such as a materialization kept for the
    /// state at `after`, needs no term of the changes: the log holds ids, and `diff`
    /// turns each into its term. The removed quads come first, each group in the order
    /// of its ids. Only the limits of `o` apply (`max_quads`, `cancel` and `deadline`).
    pub fn changed_ids(
        &self,
        after: u64,
        to: &Snapshot,
        graphs: &[Id],
        o: &DiffOptions,
    ) -> Result<Option<Vec<IdChange>>> {
        if self.history.is_none() || after > to.commit {
            return Ok(None);
        }
        if after == to.commit {
            return Ok(Some(Vec::new()));
        }
        o.check()?;
        let no = commit::generation_number(&to.generation.name);
        let whole = Step::Log {
            generation: no,
            after,
            through: to.commit,
        };
        // the plan and the open share one hold of the history lock, so a collection
        // cannot remove the generation between them
        let opened = {
            let hist = self.history.as_ref().expect("checked above");
            let live = self.snapshot();
            let current = commit::generation_number(&live.generation.name);
            let head = self.head_commit().seq;
            let mut h = hist.lock();
            if plan(&retained_logs(&h, current, head), after, to.commit) != [whole] {
                return Ok(None);
            }
            self.retained_log(&mut h, no, current, &live)?
        };
        let Some(opened) = opened else {
            return Ok(None);
        };
        let (generation, mut cursor) = self.log_cursor(opened, after)?;
        if !Arc::ptr_eq(&generation, &to.generation) {
            return Ok(None);
        }
        let mut net: FxHashMap<[Id; 4], bool> = FxHashMap::default();
        walk_wal(&mut cursor, after, to.commit, o, &mut |op, q| {
            if !graphs.contains(&q[3]) {
                return Ok(());
            }
            match net.entry(q) {
                Entry::Occupied(e) => {
                    e.remove();
                }
                Entry::Vacant(e) => {
                    e.insert(op == WAL_INSERT);
                    if net.len() & 0xFFFF == 0 {
                        o.over(net.len() as u64)?;
                    }
                }
            }
            Ok(())
        })?;
        o.over(net.len() as u64)?;
        let mut changes: Vec<IdChange> = net.into_iter().collect();
        changes.sort_unstable_by_key(|(q, added)| (*added, [q[3].0, q[0].0, q[1].0, q[2].0]));
        Ok(Some(changes))
    }

    /// The changes between two commits from the change log, when the write-ahead logs
    /// cannot give them all (an end is no longer readable, or a bulk commit lies between
    /// them) and the change log records every commit between them. `None` otherwise.
    fn diff_via_change_log(
        &self,
        rf: &Resolved,
        from: &At,
        rt: &Resolved,
        to: &At,
        o: &DiffOptions,
        net: &mut Net<'_>,
    ) -> Result<Option<u64>> {
        let Some(log) = self.changelog.as_ref().filter(|l| l.is_enabled()) else {
            return Ok(None);
        };
        let (lo, hi) = (
            rf.commit.seq.min(rt.commit.seq),
            rf.commit.seq.max(rt.commit.seq),
        );
        let readable = match &self.history {
            Some(_) => {
                self.check_readable(rf, from).is_ok()
                    && self.check_readable(rt, to).is_ok()
                    && self
                        .diff_plan(lo, hi)?
                        .iter()
                        .all(|s| matches!(s, Step::Log { .. }))
            }
            None => {
                let ho = self.history_opts(o);
                self.snapshot_at(&At::Commit(lo), &ho).is_ok()
                    && self.snapshot_at(&At::Commit(hi), &ho).is_ok()
            }
        };
        if readable {
            return Ok(None);
        }
        log.flush(false)?;
        let mut filter = super::changelog::LogFilter::default();
        if let Some(g) = &o.graph {
            filter.keys[0] = Some(vec![graph_key(g)]);
        }
        let mut found: Vec<(QuadKey, bool)> = Vec::new();
        let mut n = 0u64;
        let mut check = || {
            n += 1;
            if n & 0xFF == 0 { o.check() } else { Ok(()) }
        };
        let holes = log.scan(lo + 1, hi, &filter, false, &mut check, &mut |_, add, k| {
            found.push((k.clone(), add));
            if found.len() & 0xFFFF == 0 {
                o.over(found.len() as u64)?;
            }
            Ok(true)
        })?;
        if !holes.is_empty() {
            return Ok(None);
        }
        let changes = found.len() as u64;
        for (k, add) in found {
            net.toggle(k, add)?;
        }
        Ok(Some(changes))
    }

    fn history_opts(&self, o: &DiffOptions) -> crate::history::HistoryOptions {
        crate::history::HistoryOptions {
            cancel: o.cancel.clone(),
            deadline: o.deadline,
        }
    }

    /// `HistoryGone` unless some retained generation covers the resolved commit.
    fn check_readable(&self, r: &Resolved, at: &At) -> Result<()> {
        let Some(hist) = &self.history else {
            return Ok(());
        };
        let current = commit::generation_number(&self.snapshot().generation.name);
        let h = hist.lock();
        if h.owner(r.commit.seq, current, r.head).is_none() {
            let name = match at {
                At::Snapshot(n) => Some(n.clone()),
                _ => None,
            };
            return Err(self.history_gone(&h, r.commit.seq, r.head, name, Some(r.commit)));
        }
        Ok(())
    }

    pub(super) fn diff_plan(&self, lo: u64, hi: u64) -> Result<Vec<Step>> {
        let Some(hist) = &self.history else {
            return Ok(vec![Step::Compare { a: lo, b: hi }]);
        };
        let live = self.snapshot();
        let current = commit::generation_number(&live.generation.name);
        let head = self.head_commit().seq;
        let h = hist.lock();
        Ok(plan(&retained_logs(&h, current, head), lo, hi))
    }

    /// Atomically verify that `after` and at least `after + 1` lie inside one contiguous
    /// reconstructable generation range, plan the commits through `max_last` (clamped to
    /// that range and the sampled head), verify that no `Compare` step bridges multiple
    /// commits, and open every planned generation log under the same history lock.
    ///
    /// Returns `Ok(None)` with the first unreadable commit (`after` or `after + 1`) when
    /// retained generations do not cover `after + 1`.
    pub(super) fn plan_and_open_changes(
        &self,
        after: u64,
        max_last: u64,
    ) -> Result<std::result::Result<(u64, Vec<OpenedStep>), u64>> {
        let hist = self.history.as_ref().expect("a persistent store");
        enum PendingStep {
            Log {
                generation_no: u32,
                opened: RetainedLog,
                after: u64,
                through: u64,
            },
            Compare {
                a: u64,
                b: u64,
            },
        }
        let (last, pending) = {
            let live = self.snapshot();
            let current = commit::generation_number(&live.generation.name);
            let head = live.commit;
            let mut h = hist.lock();
            let ranges = h.reconstructable(current, head);
            let Some(range) = ranges.iter().find(|r| r.0 <= after && after <= r.1) else {
                return Ok(Err(after));
            };
            if range.1 <= after {
                return Ok(Err(after + 1));
            }
            let last = max_last.min(range.1).min(head);
            if last <= after {
                return Ok(Err(after + 1));
            }
            let steps = plan(&retained_logs(&h, current, head), after, last);
            let mut pending = Vec::with_capacity(steps.len());
            for step in steps {
                match step {
                    Step::Log {
                        generation,
                        after: a,
                        through,
                    } => {
                        let Some(opened) = self.retained_log(&mut h, generation, current, &live)?
                        else {
                            return Ok(Err(a + 1));
                        };
                        pending.push(PendingStep::Log {
                            generation_no: generation,
                            opened,
                            after: a,
                            through,
                        });
                    }
                    Step::Compare { a, b } => {
                        // Only a single bulk commit (b == a + 1) may be served by state
                        // comparison in a commit-by-commit change feed or replay page; a
                        // wider span means intermediate commits are missing.
                        if b != a + 1 {
                            return Ok(Err(a + 1));
                        }
                        pending.push(PendingStep::Compare { a, b });
                    }
                }
            }
            (last, pending)
        };
        let mut opened_steps = Vec::with_capacity(pending.len());
        for step in pending {
            match step {
                PendingStep::Log {
                    generation_no,
                    opened,
                    after: a,
                    through,
                } => {
                    let (generation, cursor) = self.log_cursor(opened, a)?;
                    opened_steps.push(OpenedStep::Log {
                        generation_no,
                        generation,
                        cursor,
                        after: a,
                        through,
                    });
                }
                PendingStep::Compare { a, b } => {
                    opened_steps.push(OpenedStep::Compare { a, b });
                }
            }
        }
        Ok(Ok((last, opened_steps)))
    }

    /// Stream retained WAL-embedded control frames (`WAL_CONTROL` records) whose sequence
    /// lies in `min_seq..=max_seq` across retained generations up to `head_commit`,
    /// polling `check` before each generation and on every WAL transaction and stopping
    /// as soon as `frame_seq > max_seq` or `visit` returns `Ok(false)`.
    ///
    /// When `need_payload` is `false`, inspects only the 33-byte frame header `(seq, follows)`
    /// without decoding or allocating frame operations.
    /// Stream control frames embedded in retained generation WALs whose `frame.seq` lies
    /// in `min_seq..=max_seq` in ascending sequence order.
    ///
    /// Caps eligible generations by `head_follows` (skipping newer business-only WALs with
    /// zero I/O), narrows the candidate list using trusted cached generation bounds, probes
    /// from the closer end (ascending for early pages, descending for late pages),
    /// authenticates sealed generations via a bounded WAL proof and serves sealed entries
    /// only up to the proven prefix `capped_end.min(proven_through)`, and appends newly
    /// scanned entries in place without cloning the cached `Vec<WalControlEntry>`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn visit_retained_wal_control_frames(
        &self,
        head_commit: u64,
        head_ctrl: u64,
        head_follows: u64,
        min_seq: u64,
        max_seq: u64,
        need_payload: bool,
        options: &super::changes::ChangesOptions,
        visit: &mut dyn FnMut(u64, u64, Option<crate::control::Frame>) -> Result<bool>,
    ) -> Result<()> {
        use super::replay_contract::{GenControlIndex, WalControlEntry};
        use std::collections::BTreeMap;

        options.check()?;
        if min_seq > max_seq || head_ctrl == 0 || head_follows == 0 {
            return Ok(());
        }
        let Some(hist) = &self.history else {
            return Ok(());
        };

        self.failpoint("replay-wal-control-before-sample");

        struct EligibleGen {
            no: u32,
            base_seq: u64,
            capped_end: u64,
            dir: std::path::PathBuf,
        }
        struct MatchedGen {
            no: u32,
            base_seq: u64,
            dir: std::path::PathBuf,
            entries: Vec<WalControlEntry>,
            predecoded: BTreeMap<u64, crate::control::Frame>,
        }

        // Every WAL-embedded control frame with `seq <= head_ctrl` rides on a commit
        // `c == frame.follows <= head_follows` (C26 §7.1), so commits above `head_follows`
        // (and any generations whose `base_seq >= head_follows`) cannot carry one.
        let effective_head = head_commit.min(head_follows);
        let live = self.snapshot();
        let current = commit::generation_number(&live.generation.name);
        let (mut gens, live_gen_nos): (Vec<EligibleGen>, Vec<u32>) = {
            let h = hist.lock();
            let all_nos: Vec<u32> = h.gens.keys().copied().collect();
            let eligible = h
                .gens
                .iter()
                .filter_map(|(&no, g)| {
                    let end = if no == current { head_commit } else { g.end };
                    let capped_end = end.min(effective_head);
                    (capped_end > g.base.seq).then(|| EligibleGen {
                        no,
                        base_seq: g.base.seq,
                        capped_end,
                        dir: g.dir.clone(),
                    })
                })
                .collect();
            (eligible, all_nos)
        };

        // Prune collected generations and narrow candidate generations using already-trusted
        // cached bounds (never trusting an unauthenticated sealed cache entry).
        {
            let mut cache = self.replay_fences.control_wal_index().lock();
            cache.retain(|no, _| live_gen_nos.binary_search(no).is_ok());

            let mut skip_before = 0usize;
            let mut keep_until = gens.len();
            let mut known_empty: Vec<bool> = vec![false; gens.len()];
            for (i, g) in gens.iter().enumerate() {
                let Some(c) = cache
                    .get(&g.no)
                    .filter(|c| c.base_seq == g.base_seq && c.dir == g.dir)
                else {
                    continue;
                };
                let trusted = g.no == current
                    || c.sealed_authenticated_through
                        .is_some_and(|t| t >= g.capped_end);
                if !trusted {
                    continue;
                }
                if c.entries
                    .first()
                    .is_some_and(|first| first.frame_seq > max_seq)
                {
                    keep_until = keep_until.min(i);
                    break;
                }
                if c.indexed_point.seq >= g.capped_end {
                    if c.entries.is_empty() {
                        known_empty[i] = true;
                    } else if c
                        .entries
                        .last()
                        .is_some_and(|last| last.frame_seq < min_seq)
                    {
                        skip_before = i + 1;
                    }
                }
            }
            if skip_before >= keep_until {
                return Ok(());
            }
            gens = gens
                .into_iter()
                .enumerate()
                .filter_map(|(i, g)| {
                    (i >= skip_before && i < keep_until && !known_empty[i]).then_some(g)
                })
                .collect();
        }

        if gens.is_empty() {
            return Ok(());
        }

        let history_options = crate::history::HistoryOptions {
            cancel: options.cancel.clone(),
            deadline: options.deadline,
        };
        let read_limit = crate::history::ReadLimit {
            options: &history_options,
            memory: None,
            held: 0,
        };

        // Probe from the closer end of the control sequence space so both cold early pages
        // and cold late pages stop as soon as the target range is bounded.
        let ascending = min_seq.saturating_sub(1) <= head_ctrl.saturating_sub(max_seq);
        if !ascending {
            gens.reverse();
        }

        // Phase 1: Probe candidate generations without cloning cached entry vectors.
        let mut matched_gens: Vec<MatchedGen> = Vec::new();

        for EligibleGen {
            no,
            base_seq,
            capped_end,
            dir,
        } in gens
        {
            options.check()?;

            // Read only scan cursor, bounds, sealed-proof watermark, and the matching slice
            // under a short cache lock (never cloning the full `Vec<WalControlEntry>`).
            let (
                sealed_authenticated_through,
                mut indexed_point,
                mut first_seq,
                mut last_seq,
                mut matched,
            ) = {
                let cache = self.replay_fences.control_wal_index().lock();
                if let Some(c) = cache
                    .get(&no)
                    .filter(|c| c.base_seq == base_seq && c.dir == dir)
                {
                    let start_i = c.entries.partition_point(|e| e.frame_seq < min_seq);
                    let end_i = c.entries.partition_point(|e| e.frame_seq <= max_seq);
                    let slice = c.entries[start_i..end_i].to_vec();
                    self.replay_fences
                        .record_control_index_entries_copied(slice.len() as u64);
                    (
                        c.sealed_authenticated_through,
                        c.indexed_point,
                        c.entries.first().map(|e| e.frame_seq),
                        c.entries.last().map(|e| e.frame_seq),
                        slice,
                    )
                } else {
                    (
                        None,
                        super::wal::WalPoint {
                            seq: base_seq,
                            offset: 0,
                        },
                        None,
                        None,
                        Vec::new(),
                    )
                }
            };

            let need_sealed_auth = no != current
                && sealed_authenticated_through.is_none_or(|through| through < capped_end);
            let mut effective_end = capped_end;
            let mut need_more_scan =
                indexed_point.seq < effective_end && last_seq.is_none_or(|last| last < max_seq);

            let mut predecoded: BTreeMap<u64, crate::control::Frame> = BTreeMap::new();
            if need_sealed_auth || need_more_scan {
                let mut sealed_proof_commit: Option<u64> = None;
                let mut observed_short_wal = false;
                let mut invalidated_stale_cache = false;
                let opened_file: Option<File> = {
                    let mut h = hist.lock();
                    let Some(entry) = h
                        .gens
                        .get(&no)
                        .filter(|e| e.base.seq == base_seq && e.dir == dir)
                        .cloned()
                    else {
                        continue;
                    };
                    if need_sealed_auth {
                        self.replay_fences.record_control_gen_prepared();
                        let (_, proven_through) = self.history_generation_limited_proven(
                            &mut h,
                            no,
                            current,
                            &live,
                            &read_limit,
                            capped_end,
                        )?;
                        // Record ONLY the commit actually proven by the bounded WAL proof.
                        // When `proven_through == capped_end`, the proof reached its cap and
                        // is a lower bound only; only `proven_through < capped_end` proves a
                        // short or missing WAL upper bound.
                        sealed_proof_commit = Some(proven_through);
                        observed_short_wal = proven_through < capped_end;
                        effective_end = capped_end.min(proven_through);
                        if indexed_point.seq > effective_end {
                            // Previously cached live entries outran the actual proven WAL
                            // prefix (e.g. a truncated sealed WAL); discard stale offsets
                            // and rescan only the proven prefix `base_seq..=effective_end`.
                            invalidated_stale_cache = true;
                            indexed_point = super::wal::WalPoint {
                                seq: base_seq,
                                offset: 0,
                            };
                            last_seq = None;
                            matched.clear();
                        }
                        need_more_scan = indexed_point.seq < effective_end
                            && last_seq.is_none_or(|last| last < max_seq);
                    }
                    if need_more_scan {
                        match File::open(entry.dir.join("wal.log")) {
                            Ok(f) => Some(f),
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                            Err(e) => return Err(e.into()),
                        }
                    } else {
                        None
                    }
                };

                let scan_start_seq = indexed_point.seq;
                let mut new_entries: Vec<WalControlEntry> = Vec::new();
                if need_more_scan {
                    if let Some(file) = opened_file {
                        let path = dir.join("wal.log");
                        let mut cursor = super::wal::WalCursor::new(file, &path, indexed_point)?;
                        cursor.capture_control(true);
                        while indexed_point.seq < effective_end {
                            let prev_point = cursor.position();
                            let Some((seq, _txn)) = cursor.next()? else {
                                break;
                            };
                            self.replay_fences.record_wal_control_txn();
                            self.failpoint("replay-wal-control-scan");
                            options.check()?;
                            if seq > effective_end {
                                break;
                            }
                            let payload = cursor.control_payload();
                            let mut stop_at_max = false;
                            if !payload.is_empty() {
                                if payload.len() < crate::control::FRAME_HEADER
                                    || payload[0] != crate::control::FRAME_VERSION
                                {
                                    let _ = crate::control::Frame::from_chunks(payload)?;
                                }
                                let frame_seq =
                                    u64::from_le_bytes(payload[5..13].try_into().unwrap());
                                let frame_follows =
                                    u64::from_le_bytes(payload[13..21].try_into().unwrap());
                                new_entries.push(WalControlEntry {
                                    frame_seq,
                                    follows: frame_follows,
                                    commit_seq: seq,
                                    prev_point,
                                });
                                if need_payload && frame_seq >= min_seq && frame_seq <= max_seq {
                                    let frame = crate::control::Frame::from_chunks(payload)?;
                                    self.replay_fences.record_control_frame_materialized();
                                    predecoded.insert(frame_seq, frame);
                                }
                                if frame_seq >= max_seq {
                                    stop_at_max = true;
                                }
                            }
                            indexed_point = cursor.position();
                            if stop_at_max || seq >= effective_end {
                                break;
                            }
                        }
                    } else {
                        indexed_point.seq = effective_end;
                    }
                }

                self.failpoint("replay-wal-control-before-publish");

                // Append newly scanned entries and update the sealed-proof watermark IN PLACE,
                // preserving a concurrently published longer proof/index whenever our bounded
                // proof reached its cap and never creating a gap before `scan_start_seq`.
                {
                    let mut cache = self.replay_fences.control_wal_index().lock();
                    let entry = cache
                        .entry(no)
                        .and_modify(|cur| {
                            if cur.base_seq != base_seq || cur.dir != dir {
                                *cur = GenControlIndex {
                                    base_seq,
                                    dir: dir.clone(),
                                    sealed_authenticated_through: None,
                                    indexed_point: super::wal::WalPoint {
                                        seq: base_seq,
                                        offset: 0,
                                    },
                                    entries: Vec::new(),
                                };
                            }
                        })
                        .or_insert_with(|| GenControlIndex {
                            base_seq,
                            dir: dir.clone(),
                            sealed_authenticated_through: None,
                            indexed_point: super::wal::WalPoint {
                                seq: base_seq,
                                offset: 0,
                            },
                            entries: Vec::new(),
                        });

                    if let Some(proven_through) = sealed_proof_commit {
                        if observed_short_wal {
                            entry.sealed_authenticated_through = Some(proven_through);
                            if entry.indexed_point.seq > proven_through || invalidated_stale_cache {
                                entry.entries.clear();
                                entry.indexed_point = super::wal::WalPoint {
                                    seq: base_seq,
                                    offset: 0,
                                };
                            }
                        } else {
                            entry.sealed_authenticated_through = Some(
                                entry
                                    .sealed_authenticated_through
                                    .map_or(proven_through, |cur| cur.max(proven_through)),
                            );
                        }
                    }
                    if need_more_scan {
                        // Only merge `new_entries` when `scan_start_seq <= entry.indexed_point.seq`
                        // so `entry.entries` always remains a contiguous prefix from `base_seq`.
                        if scan_start_seq <= entry.indexed_point.seq {
                            let skip = new_entries
                                .partition_point(|e| e.commit_seq <= entry.indexed_point.seq);
                            if skip < new_entries.len() {
                                let added = new_entries.len() - skip;
                                entry.entries.extend_from_slice(&new_entries[skip..]);
                                self.replay_fences
                                    .record_control_index_entries_copied(added as u64);
                            }
                            if indexed_point.seq > entry.indexed_point.seq {
                                entry.indexed_point = indexed_point;
                            }
                            let start_i = entry.entries.partition_point(|e| e.frame_seq < min_seq);
                            let end_i = entry.entries.partition_point(|e| e.frame_seq <= max_seq);
                            matched = entry.entries[start_i..end_i]
                                .iter()
                                .copied()
                                .filter(|e| e.commit_seq <= effective_end)
                                .collect();
                            self.replay_fences
                                .record_control_index_entries_copied(matched.len() as u64);
                        } else {
                            // A concurrent short-WAL reset moved `entry.indexed_point` below
                            // our `scan_start_seq`; keep `entry` contiguous and assemble this
                            // reader's proven matches locally without leaving a hole in `entry`.
                            matched.retain(|e| e.commit_seq <= effective_end);
                            for e in &new_entries {
                                if e.frame_seq >= min_seq
                                    && e.frame_seq <= max_seq
                                    && e.commit_seq <= effective_end
                                    && matched
                                        .last()
                                        .is_none_or(|last| last.frame_seq < e.frame_seq)
                                {
                                    matched.push(*e);
                                }
                            }
                        }
                    } else if let Some(proven_through) = sealed_proof_commit {
                        matched.retain(|e| e.commit_seq <= proven_through);
                    }
                    first_seq = entry.entries.first().map(|e| e.frame_seq);
                    last_seq = entry.entries.last().map(|e| e.frame_seq);
                }
            }

            if !matched.is_empty() {
                matched_gens.push(MatchedGen {
                    no,
                    base_seq,
                    dir,
                    entries: matched,
                    predecoded,
                });
            }

            // Monotonicity across generations:
            // - Ascending probe: once `last_seq >= max_seq`, every newer generation has
            //   strictly larger `frame_seq > max_seq`.
            // - Descending probe: once `first_seq <= min_seq`, every older generation has
            //   strictly smaller `frame_seq < min_seq`.
            if ascending {
                if last_seq.is_some_and(|last| last >= max_seq) {
                    break;
                }
            } else if first_seq.is_some_and(|first| first <= min_seq) {
                break;
            }
        }

        // Phase 2: Deliver matching entries in ascending sequence order.
        if !ascending {
            matched_gens.reverse();
        }
        for MatchedGen {
            no,
            base_seq,
            dir,
            entries,
            mut predecoded,
        } in matched_gens
        {
            options.check()?;
            if !need_payload {
                for e in entries {
                    options.check()?;
                    if !visit(e.frame_seq, e.follows, None)? {
                        return Ok(());
                    }
                }
                continue;
            }

            let need_seek = entries
                .iter()
                .any(|e| !predecoded.contains_key(&e.frame_seq));
            let mut file_opt = if need_seek {
                let h = hist.lock();
                let Some(entry) = h
                    .gens
                    .get(&no)
                    .filter(|e| e.base.seq == base_seq && e.dir == dir)
                    .cloned()
                else {
                    continue;
                };
                match File::open(entry.dir.join("wal.log")) {
                    Ok(f) => Some(f),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(e) => return Err(e.into()),
                }
            } else {
                None
            };

            let path = dir.join("wal.log");
            let mut cursor_opt: Option<super::wal::WalCursor> = None;
            for e in entries {
                options.check()?;
                if let Some(frame) = predecoded.remove(&e.frame_seq) {
                    if !visit(frame.seq, frame.follows, Some(frame))? {
                        return Ok(());
                    }
                    continue;
                }
                let need_reposition = cursor_opt
                    .as_ref()
                    .is_none_or(|c| c.position() != e.prev_point);
                if need_reposition {
                    let file = if let Some(f) = file_opt.take() {
                        f
                    } else {
                        let h = hist.lock();
                        let Some(entry) = h
                            .gens
                            .get(&no)
                            .filter(|en| en.base.seq == base_seq && en.dir == dir)
                            .cloned()
                        else {
                            break;
                        };
                        File::open(entry.dir.join("wal.log"))?
                    };
                    let mut c = super::wal::WalCursor::new(file, &path, e.prev_point)?;
                    c.capture_control(true);
                    cursor_opt = Some(c);
                }
                let cursor = cursor_opt.as_mut().expect("cursor initialized");
                let Some((seq, _txn)) = cursor.next()? else {
                    break;
                };
                self.replay_fences.record_wal_control_txn();
                self.failpoint("replay-wal-control-scan");
                options.check()?;
                if seq != e.commit_seq {
                    return Err(Error::Corrupt(format!(
                        "retained WAL control seek expected commit {} but read {seq}",
                        e.commit_seq
                    )));
                }
                let frame = crate::control::Frame::from_chunks(cursor.control_payload())?;
                self.replay_fences.record_control_frame_materialized();
                if !visit(frame.seq, frame.follows, Some(frame))? {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// Open generation `no`'s log to read the commits after `after`: the generation, and
    /// a cursor at the nearest indexed position at or before the end of `after`. The
    /// generation and its log are opened under the history lock: collection takes the
    /// same lock, and an open file outlives an unlink.
    pub(super) fn open_log(
        &self,
        no: u32,
        after: u64,
    ) -> Result<(Arc<Generation>, super::wal::WalCursor)> {
        let hist = self.history.as_ref().expect("a persistent store");
        let opened = {
            let live = self.snapshot();
            let current = commit::generation_number(&live.generation.name);
            let mut h = hist.lock();
            self.retained_log(&mut h, no, current, &live)?
        };
        let Some(opened) = opened else {
            return Err(Error::Corrupt(format!(
                "generation {no} was collected while it was read; retry"
            )));
        };
        self.log_cursor(opened, after)
    }

    /// Generation `no`, its history entry and its open log, or `None` when the generation
    /// was collected. The caller holds the history lock `h`, which collection takes too.
    fn retained_log(
        &self,
        h: &mut crate::history::HistoryState,
        no: u32,
        current: u32,
        live: &Snapshot,
    ) -> Result<Option<RetainedLog>> {
        let Some(entry) = h.gens.get(&no).cloned() else {
            return Ok(None);
        };
        let generation = self.history_generation(h, no, current, live, &entry, u64::MAX)?;
        let file = File::open(entry.dir.join("wal.log"))?;
        Ok(Some((generation, entry, file)))
    }

    /// A cursor over a log that [`retained_log`](Self::retained_log) opened, at the
    /// nearest indexed position at or before the end of `after`.
    fn log_cursor(
        &self,
        (generation, entry, file): RetainedLog,
        after: u64,
    ) -> Result<(Arc<Generation>, super::wal::WalCursor)> {
        let path = entry.dir.join("wal.log");
        let from = {
            let mut ix = generation.wal_index.lock();
            if ix.is_none() {
                match super::wal::WalIndex::scan(&path, entry.base.seq) {
                    Ok(scanned) => *ix = Some(scanned),
                    Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            ix.as_ref().map_or(
                super::wal::WalPoint {
                    seq: entry.base.seq,
                    offset: 0,
                },
                |ix| ix.floor(after),
            )
        };
        let cursor = super::wal::WalCursor::new(file, &path, from)?;
        Ok((generation, cursor))
    }

    /// Walk generation `no`'s log from after `after` through `through` into `net`.
    fn diff_log(
        &self,
        no: u32,
        after: u64,
        through: u64,
        o: &DiffOptions,
        net: &mut Net<'_>,
    ) -> Result<u64> {
        let (generation, mut cursor) = self.open_log(no, after)?;
        let gid = match &o.graph {
            Some(g) => match graph_id(&generation, g) {
                Some(i) => Some(i),
                // no change in this generation can touch a graph it never named
                None => return Ok(0),
            },
            None => None,
        };
        let mut local: FxHashMap<[Id; 4], bool> = FxHashMap::default();
        let changes = walk_wal(&mut cursor, after, through, o, &mut |op, q| {
            if gid.is_some_and(|g| q[3] != g) {
                return Ok(());
            }
            let added = op == WAL_INSERT;
            match local.entry(q) {
                Entry::Occupied(e) => {
                    e.remove();
                }
                Entry::Vacant(e) => {
                    e.insert(added);
                    if local.len() & 0xFFFF == 0 {
                        o.over(local.len() as u64)?;
                    }
                }
            }
            Ok(())
        })?;
        let mut keys = Keys::new(&generation);
        for (q, added) in local {
            net.toggle(keys.quad(&q)?, added)?;
        }
        Ok(changes)
    }

    fn diff_compare(&self, a: u64, b: u64, o: &DiffOptions, net: &mut Net<'_>) -> Result<u64> {
        let ho = self.history_opts(o);
        let (sa, _) = self.snapshot_at(&At::Commit(a), &ho)?;
        let (sb, _) = self.snapshot_at(&At::Commit(b), &ho)?;
        compare_states(&sa, &sb, net)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_follow_the_logs() {
        // gen 1: 0..=5, gen 2: compaction at 5, ..=9, gen 3: bulk commit 10, ..=12
        let gens = [(1, 0, 5), (2, 5, 9), (3, 10, 12)];
        let log = |generation, after, through| Step::Log {
            generation,
            after,
            through,
        };
        assert_eq!(plan(&gens, 1, 3), [log(1, 1, 3)]);
        assert_eq!(plan(&gens, 1, 7), [log(1, 1, 5), log(2, 5, 7)]);
        assert_eq!(
            plan(&gens, 2, 12),
            [
                log(1, 2, 5),
                log(2, 5, 9),
                Step::Compare { a: 9, b: 10 },
                log(3, 10, 12)
            ]
        );
        // a gap: gen 2 collected
        let gens = [(1, 0, 5), (3, 10, 12)];
        assert_eq!(
            plan(&gens, 3, 11),
            [log(1, 3, 5), Step::Compare { a: 5, b: 10 }, log(3, 10, 11)]
        );
        // an empty log at the end of a generation
        let gens = [(1, 0, 5), (2, 5, 5)];
        assert_eq!(plan(&gens, 4, 5), [log(1, 4, 5)]);
    }
}
