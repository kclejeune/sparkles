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
    /// Additional cancellation sources, intersected with `cancel` at work checks.
    pub cancellation: Option<crate::task::Cancellation>,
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
        if let Some(c) = &self.cancellation {
            c.check()?;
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
    /// Compare two already authorized snapshot views, including views of different
    /// branches. The caller supplies masked snapshots and the distinct graph
    /// names authorized in both views. Each graph bounds its scan before any
    /// translation cache, sort buffer or changed row is admitted.
    pub fn between_views(
        from: (&Snapshot, Resolved),
        to: (&Snapshot, Resolved),
        graphs: impl IntoIterator<Item = GraphName>,
        opts: &DiffOptions,
        admit: &dyn Fn(u64) -> Result<()>,
    ) -> Result<Self> {
        let mut map = FxHashMap::default();
        let mut compared = 0u64;
        for graph in graphs {
            opts.check()?;
            let selected = DiffOptions {
                graph: Some(graph),
                ..opts.clone()
            };
            let mut net = Net {
                admission: Some(admit),
                map,
                opts: &selected,
                readable: FxHashMap::default(),
                tally: None,
            };
            compared = compared.saturating_add(compare_states(from.0, to.0, &mut net)?);
            map = net.map;
            opts.over(map.len() as u64)?;
        }
        admit(map.len().saturating_mul(size_of::<(QuadKey, DiffOp)>()) as u64)?;
        let mut changes: Vec<_> = map
            .into_iter()
            .map(|(k, added)| (k, if added { DiffOp::Add } else { DiffOp::Remove }))
            .collect();
        changes
            .sort_unstable_by(|x, y| (x.1 == DiffOp::Add, &x.0).cmp(&(y.1 == DiffOp::Add, &y.0)));
        let added = changes.iter().filter(|c| c.1 == DiffOp::Add).count() as u64;
        Ok(Self {
            from: from.1,
            to: to.1,
            added,
            removed: changes.len() as u64 - added,
            method: DiffMethod::Compare,
            log_changes: 0,
            compared,
            changes,
        })
    }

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
pub(super) fn graph_key(g: &GraphName) -> Vec<u8> {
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
                .find_id(&key)
                .or_else(|| g.dvocab.find(&key).map(Id::delta))
        }
    }
}

/// Turns one generation's ids into vocabulary keys, remembering the ones it has seen.
pub(super) struct Keys<'a> {
    generation: &'a Generation,
    admission: Option<DiffAdmission<'a>>,
    opts: Option<&'a DiffOptions>,
    seen: FxHashMap<Id, Arc<[u8]>>,
    // One reconstruction buffer per generation. A growth may briefly hold
    // both allocations, so admit the largest such overlap only once.
    scratch: Vec<u8>,
    scratch_peak: usize,
}

impl<'a> Keys<'a> {
    pub(super) fn new(generation: &'a Generation) -> Keys<'a> {
        Self::with_admission(generation, None)
    }

    pub(super) fn with_admission(
        generation: &'a Generation,
        admission: Option<DiffAdmission<'a>>,
    ) -> Self {
        Self {
            generation,
            admission,
            opts: None,
            seen: FxHashMap::default(),
            scratch: Vec::new(),
            scratch_peak: 0,
        }
    }

    fn with_controls(
        generation: &'a Generation,
        admission: Option<DiffAdmission<'a>>,
        opts: &'a DiffOptions,
    ) -> Self {
        Self {
            generation,
            admission,
            opts: Some(opts),
            seen: FxHashMap::default(),
            scratch: Vec::new(),
            scratch_peak: 0,
        }
    }

    fn key(&mut self, id: Id) -> Result<Arc<[u8]>> {
        if let Some(k) = self.seen.get(&id) {
            return Ok(k.clone());
        }
        let g = self.generation;
        if let Some(admit) = self.admission {
            admit(160)?;
        }
        let key: Vec<u8> = match (id.tag(), self.admission, self.opts) {
            (Tag::Vocab, Some(admit), _) => {
                let mut old = self.scratch.capacity();
                g.vocab
                    .get_with_checked_in(
                        g.vocab.rank_or_end(id).0,
                        &mut self.scratch,
                        |new| {
                            let peak = old.checked_add(new).ok_or_else(memory_overflow)?;
                            if peak > self.scratch_peak {
                                admit((peak - self.scratch_peak) as u64)?;
                                self.scratch_peak = peak;
                            }
                            old = new;
                            Ok::<_, Error>(())
                        },
                        |key| {
                            admit(key.len() as u64 * 2)?;
                            Ok::<_, Error>(key.to_vec())
                        },
                    )?
                    .ok_or_else(|| dangling(id))??
            }
            (Tag::Delta, Some(admit), Some(opts)) => {
                let control = DiffCursorControl::new(opts, None, &|_| {});
                g.dvocab.with_control(&control, 0, |v| {
                    let key = v.get(id.payload()).ok_or_else(|| dangling(id))?;
                    admit(key.len() as u64 * 2)?;
                    Ok(key.to_vec())
                })?
            }
            (Tag::Delta, Some(admit), None) => g.dvocab.with(|v| {
                let key = v.get(id.payload()).ok_or_else(|| dangling(id))?;
                admit(key.len() as u64 * 2)?;
                Ok::<_, Error>(key.to_vec())
            })?,
            (Tag::Vocab, None, _) => g
                .vocab
                .get(g.vocab.rank_or_end(id))
                .ok_or_else(|| dangling(id))?,
            (Tag::Delta, None, Some(opts)) => {
                let control = DiffCursorControl::new(opts, None, &|_| {});
                g.dvocab.with_control(&control, 0, |v| {
                    v.get(id.payload())
                        .map(<[u8]>::to_vec)
                        .ok_or_else(|| dangling(id))
                })?
            }
            (Tag::Delta, None, None) => g.dvocab.get(id.payload()).ok_or_else(|| dangling(id))?,
            (Tag::BNode, _, _) => {
                let mut k = vec![b'_'];
                k.extend_from_slice(&id.payload().to_be_bytes());
                k
            }
            (Tag::Special, _, _) if id == Id::DEFAULT_GRAPH => Vec::new(),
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

/// Reserves that many more bytes for a diff, or refuses them.
type DiffAdmission<'a> = &'a dyn Fn(u64) -> Result<()>;

/// The net changes found so far: each effective change toggles its quad.
struct Net<'o> {
    admission: Option<DiffAdmission<'o>>,
    map: FxHashMap<QuadKey, bool>,
    opts: &'o DiffOptions,
    /// whether each graph (by key) is readable, under `opts.graphs`
    readable: FxHashMap<Arc<[u8]>, bool>,
    /// counts the changes of one state comparison
    tally: Option<Tally>,
}

/// The exact number of changes between two states, kept beside the changes themselves
/// while there are at most `keep` of them. A comparison finds each change once, so a
/// change past that is counted and dropped.
struct Tally {
    added: u64,
    removed: u64,
    /// 0: no limit
    keep: u64,
}

/// What changed in one commit, as counted by [`Store::count_commit_changes`].
pub(super) struct Counted {
    pub(super) added: u64,
    pub(super) removed: u64,
    /// `None` when there are more than the caller lists
    pub(super) changes: Option<FxHashMap<QuadKey, bool>>,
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

/// Provisional change-log toggles. The admission callback reserves a peak
/// and cannot refund. Reuse both vacant slots and released key payload credit.
#[derive(Default)]
struct LogStaging {
    keys: FxHashMap<QuadKey, bool>,
    peak_slots: usize,
    live_bytes: usize,
    peak_bytes: usize,
}

impl LogStaging {
    fn toggle(&mut self, k: &QuadKey, added: bool, net: &Net<'_>) -> Result<()> {
        let bytes = k.iter().map(|part| part.len()).sum::<usize>();
        if self.keys.remove(k).is_some() {
            self.live_bytes -= bytes;
            return Ok(());
        }
        let slots = self.keys.len() + 1;
        let live = self.live_bytes + bytes;
        net.grow(
            256 * slots.saturating_sub(self.peak_slots) + live.saturating_sub(self.peak_bytes),
        )?;
        self.peak_slots = self.peak_slots.max(slots);
        self.peak_bytes = self.peak_bytes.max(live);
        self.live_bytes = live;
        self.keys.insert(k.clone(), added);
        if slots & 0xFFFF == 0 {
            net.opts.over(slots as u64)?;
        }
        Ok(())
    }
}

impl Net<'_> {
    fn grow(&self, bytes: usize) -> Result<()> {
        self.grow_u64(bytes as u64)
    }

    fn grow_u64(&self, bytes: u64) -> Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        self.admission.map_or(Ok(()), |admit| admit(bytes))
    }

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
        if let Some(t) = &mut self.tally {
            if added {
                t.added += 1;
            } else {
                t.removed += 1;
            }
            let total = t.added + t.removed;
            if total & 0xFFF == 0 {
                self.opts.check()?;
            }
            if t.keep > 0 && total > t.keep {
                self.map = FxHashMap::default();
                return Ok(());
            }
        }
        if self.admission.is_some() && !self.map.contains_key(&k) {
            self.grow(256 + k.iter().map(|key| key.len()).sum::<usize>())?;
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
    walk_wal_with(c, after, through, o, &crate::budgeted::Unlimited, f)
}

fn walk_wal_with<C: crate::budgeted::Control>(
    c: &mut super::wal::WalCursor,
    after: u64,
    through: u64,
    o: &DiffOptions,
    limit: &C,
    f: &mut dyn FnMut(u8, [Id; 4]) -> Result<()>,
) -> Result<u64> {
    if after >= through {
        o.check()?;
        return Ok(0);
    }
    let mut changes = 0u64;
    let mut txns = 0u64;
    loop {
        if C::ACCOUNTS || txns & 0x3FF == 0 {
            o.check()?;
        }
        txns += 1;
        let Some((seq, txn, _)) = c.next_with(limit, 0)? else {
            return Err(Error::Corrupt(format!(
                "{}: the log ends before commit {through}",
                c.path().display()
            )));
        };
        if seq > after && seq <= through {
            for (i, d) in txn.as_chunks::<WAL_REC>().0.iter().enumerate() {
                if C::ACCOUNTS && i & 0xFFF == 0 {
                    o.check()?;
                }
                if !wal_is_quad(d[0]) {
                    continue;
                }
                f(d[0], super::wal::record_quad(d))?;
                changes += 1;
                if changes & 0xFFF == 0 {
                    o.check()?;
                }
            }
        }
        if seq >= through {
            o.check()?;
            return Ok(changes);
        }
    }
}

/// Accounting control for [`Store::changed_ids_metered`]: enforces cancellation,
/// deadline, bounded lock waits, and delta-based admission/release of WAL cursor
/// buffers (I/O buffer and old/new transaction backings during growth).
struct DiffCursorControl<'a> {
    opts: &'a DiffOptions,
    admission: Option<DiffAdmission<'a>>,
    release: &'a dyn Fn(u64),
    charged: std::cell::Cell<u64>,
    temp_charged: std::cell::Cell<u64>,
    external_token: std::cell::Cell<Option<crate::access::preparation::ExternalBudgetToken>>,
}

impl<'a> DiffCursorControl<'a> {
    fn new(
        opts: &'a DiffOptions,
        admission: Option<DiffAdmission<'a>>,
        release: &'a dyn Fn(u64),
    ) -> Self {
        Self {
            opts,
            admission,
            release,
            charged: std::cell::Cell::new(0),
            temp_charged: std::cell::Cell::new(0),
            external_token: std::cell::Cell::new(None),
        }
    }

    fn release_all(&self) {
        let held = self
            .charged
            .replace(0)
            .saturating_add(self.temp_charged.replace(0));
        if held > 0 && self.admission.is_some() {
            (self.release)(held);
        }
    }

    fn with_external_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        if self.admission.is_none() {
            return f();
        }
        crate::access::preparation::with_external_budget(self, |token| {
            struct ClearToken<'a, 'b>(
                &'b DiffCursorControl<'a>,
                Option<crate::access::preparation::ExternalBudgetToken>,
            );
            impl Drop for ClearToken<'_, '_> {
                fn drop(&mut self) {
                    self.0.external_token.set(self.1);
                }
            }
            let prev = self.external_token.replace(Some(token));
            let _clear = ClearToken(self, prev);
            f()
        })
    }

    fn choose_io_capacity(&self) -> Result<usize> {
        self.opts.check()?;
        let Some(admit) = self.admission else {
            let cap = 64usize << 10;
            self.charged.set(cap as u64);
            return Ok(cap);
        };
        const INITIAL: u64 = 4 << 10;
        match admit(INITIAL) {
            Ok(()) => {
                self.charged.set(INITIAL);
                Ok(INITIAL as usize)
            }
            Err(Error::BudgetExceeded(b))
                if matches!(
                    b.kind,
                    crate::BudgetKind::Memory | crate::BudgetKind::ServerMemory
                ) =>
            {
                let used = b.requested.saturating_sub(INITIAL);
                let remaining = b.limit.saturating_sub(used);
                let scaled = remaining.saturating_div(8).min(INITIAL).max(WAL_REC as u64);
                if scaled < INITIAL && scaled > WAL_REC as u64 {
                    match admit(scaled) {
                        Ok(()) => {
                            self.charged.set(scaled);
                            return Ok(scaled as usize);
                        }
                        Err(Error::BudgetExceeded(b2))
                            if matches!(
                                b2.kind,
                                crate::BudgetKind::Memory | crate::BudgetKind::ServerMemory
                            ) => {}
                        Err(e) => return Err(e),
                    }
                }
                admit(WAL_REC as u64)?;
                self.charged.set(WAL_REC as u64);
                Ok(WAL_REC)
            }
            Err(e) => Err(e),
        }
    }
}

impl Drop for DiffCursorControl<'_> {
    fn drop(&mut self) {
        self.release_all();
    }
}

impl crate::budgeted::Control for DiffCursorControl<'_> {
    const CHECKS: bool = true;
    const ACCOUNTS: bool = true;

    #[inline]
    fn check(&self, bytes: u64) -> Result<()> {
        self.opts.check()?;
        let cur = self.charged.get();
        if bytes > cur {
            if let Some(admit) = self.admission {
                admit(bytes - cur)?;
            }
            self.charged.set(bytes);
        } else if bytes < cur {
            if self.admission.is_some() {
                (self.release)(cur - bytes);
            }
            self.charged.set(bytes);
        }
        Ok(())
    }

    #[inline]
    fn remaining(&self) -> u64 {
        u64::MAX
    }

    #[inline]
    fn lock<'m, T>(
        &self,
        mutex: &'m parking_lot::Mutex<T>,
    ) -> Result<parking_lot::MutexGuard<'m, T>> {
        loop {
            self.opts.check()?;
            if let Some(guard) = mutex.try_lock_for(std::time::Duration::from_millis(10)) {
                self.opts.check()?;
                return Ok(guard);
            }
        }
    }

    #[inline]
    fn read_lock<'m, T>(
        &self,
        lock: &'m parking_lot::RwLock<T>,
    ) -> Result<parking_lot::RwLockReadGuard<'m, T>> {
        loop {
            self.opts.check()?;
            if let Some(guard) = lock.try_read_for(std::time::Duration::from_millis(10)) {
                self.opts.check()?;
                return Ok(guard);
            }
        }
    }

    #[inline]
    fn read_limit(&self) -> crate::history::ReadLimit<'_> {
        crate::history::ReadLimit {
            options: self,
            memory: None,
            held: self.charged.get(),
        }
    }
}

impl crate::access::preparation::ExternalBudget for DiffCursorControl<'_> {
    fn admit_external(&self, bytes: u64) -> Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        if let Some(admit) = self.admission {
            let next = self.temp_charged.get().checked_add(bytes).ok_or_else(|| {
                Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: u64::MAX,
                    requested: u64::MAX,
                })
            })?;
            admit(bytes)?;
            self.temp_charged.set(next);
        }
        Ok(())
    }

    fn release_external(&self, bytes: u64) {
        if bytes == 0 || self.admission.is_none() {
            return;
        }
        let cur = self.temp_charged.get();
        debug_assert!(bytes <= cur);
        let released = bytes.min(cur);
        if released > 0 {
            self.temp_charged.set(cur - released);
            (self.release)(released);
        }
    }
}

impl crate::history::ReadControl for DiffCursorControl<'_> {
    fn check_read(&self) -> Result<()> {
        self.opts.check()
    }

    fn admit_read_bytes(&self, bytes: u64) -> Result<()> {
        let cur = self.charged.get();
        if bytes > cur {
            if let Some(admit) = self.admission {
                admit(bytes - cur)?;
            }
            self.charged.set(bytes);
        }
        Ok(())
    }

    fn sync_read_bytes(&self, bytes: u64) {
        let cur = self.charged.get();
        if bytes < cur {
            if self.admission.is_some() {
                (self.release)(cur - bytes);
            }
            self.charged.set(bytes);
        }
    }

    fn adopt_temporary_bytes(&self, new_total: u64, bytes: u64) -> Result<()> {
        if self.admission.is_none() {
            return Ok(());
        }
        let cur_temp = self.temp_charged.get();
        debug_assert!(bytes <= cur_temp);
        let moved = bytes.min(cur_temp);
        let cur_charged = self.charged.get();
        let combined = cur_charged.saturating_add(moved);
        if new_total > combined {
            if let Some(admit) = self.admission {
                admit(new_total - combined)?;
            }
            self.temp_charged.set(cur_temp - moved);
            self.charged.set(new_total);
        } else {
            self.temp_charged.set(cur_temp - moved);
            if new_total < combined {
                (self.release)(combined - new_total);
            }
            self.charged.set(new_total);
        }
        Ok(())
    }

    fn temporary(&self, memory_bytes: u64) -> Result<crate::access::Preparation> {
        self.opts.check()?;
        let control = crate::task::Control {
            cancel: self
                .opts
                .cancel
                .clone()
                .map(crate::task::Cancel::from_flag)
                .unwrap_or_default(),
            deadline: self.opts.deadline,
            ..Default::default()
        };
        let prep = if let Some(token) = self.external_token.get() {
            crate::access::Preparation::new_with_external(control, memory_bytes, token)?
        } else {
            crate::access::Preparation::new(control, memory_bytes)?
        };
        if let Some(cancellation) = &self.opts.cancellation {
            prep.with_query_controls(
                self.opts.cancel.clone(),
                Some(cancellation.clone()),
                self.opts.deadline,
            )
        } else {
            Ok(prep)
        }
    }
}

/// Minimum source quads before cross-generation `compare_states` switches from
/// on-demand cached lookups + full sort to streaming dictionary-merged GSPO diff.
const STREAMING_DIFF_MIN_ROWS: u64 = 4_096;

/// Maximum exceptional (non-monotonic) source rows staged for sorting before falling
/// back to O(1)-staging controlled membership probes.
const EXCEPTIONAL_STAGE_CAP: usize = 4_096;

#[inline]
fn has_delta_slot(k: &Key) -> bool {
    Id(k[0]).tag() == Tag::Delta
        || Id(k[1]).tag() == Tag::Delta
        || Id(k[2]).tag() == Tag::Delta
        || Id(k[3]).tag() == Tag::Delta
}

fn memory_overflow() -> Error {
    Error::BudgetExceeded(crate::Budget {
        kind: crate::BudgetKind::Memory,
        limit: u64::MAX,
        requested: u64::MAX,
    })
}

#[inline]
fn is_memory_budget_err(err: &Error) -> bool {
    matches!(
        err,
        Error::BudgetExceeded(b)
            if matches!(
                b.kind,
                crate::BudgetKind::Memory | crate::BudgetKind::ServerMemory
            )
    )
}

/// Admit capacity growth from `old_cap` to `doubled`, falling back under a tight memory
/// budget to either the reported remaining ceiling in one jump or bounded halving steps
/// down to `min_chunk` so reallocations never degrade into 1-element quadratic copying.
fn admit_count_growth<T>(
    old_cap: usize,
    needed: usize,
    doubled: usize,
    min_chunk: usize,
    allow_exact_tail: bool,
    net: &Net<'_>,
) -> Result<usize> {
    let elem = size_of::<T>() as u64;
    let try_admit = |target: usize| -> Result<()> {
        let delta = (target.saturating_sub(old_cap) as u64)
            .checked_mul(elem)
            .ok_or_else(memory_overflow)?;
        net.grow_u64(delta)
    };
    match try_admit(doubled) {
        Ok(()) => Ok(doubled),
        Err(Error::BudgetExceeded(ref b))
            if matches!(
                b.kind,
                crate::BudgetKind::Memory | crate::BudgetKind::ServerMemory
            ) && doubled > needed =>
        {
            // When the refusal reports remaining budget, jump directly to that tight
            // ceiling in one allocation instead of stepping incrementally.
            let attempted_delta = (doubled.saturating_sub(old_cap) as u64).saturating_mul(elem);
            if b.limit > 0 && b.requested >= attempted_delta {
                let used_before = b.requested - attempted_delta;
                let remaining_bytes = b.limit.saturating_sub(used_before);
                let max_add = usize::try_from(remaining_bytes / elem).unwrap_or(usize::MAX);
                let hinted = old_cap.saturating_add(max_add).min(doubled);
                if hinted >= needed && hinted < doubled {
                    match try_admit(hinted) {
                        Ok(()) => return Ok(hinted),
                        Err(ref e2) if is_memory_budget_err(e2) => {}
                        Err(e2) => return Err(e2),
                    }
                }
            }
            // Bounded halving fallback down to `min_chunk` for opaque budgets.
            let mut step = doubled.saturating_sub(old_cap) / 2;
            let mut last_err: Option<Error> = None;
            while step >= min_chunk {
                let candidate = old_cap.saturating_add(step).max(needed);
                if candidate < doubled {
                    match try_admit(candidate) {
                        Ok(()) => return Ok(candidate),
                        Err(e2) if is_memory_budget_err(&e2) => last_err = Some(e2),
                        Err(e2) => return Err(e2),
                    }
                }
                step /= 2;
            }
            let chunk_target = old_cap.saturating_add(min_chunk).max(needed);
            if chunk_target < doubled {
                match try_admit(chunk_target) {
                    Ok(()) => return Ok(chunk_target),
                    Err(e2) if is_memory_budget_err(&e2) => last_err = Some(e2),
                    Err(e2) => return Err(e2),
                }
            }
            if allow_exact_tail && needed < chunk_target {
                try_admit(needed)?;
                return Ok(needed);
            }
            Err(last_err.unwrap_or(Error::BudgetExceeded(*b)))
        }
        Err(e) => Err(e),
    }
}

fn admit_buf_growth(
    buf: &mut Vec<u8>,
    admitted_cap: &mut usize,
    needed: usize,
    net: &Net<'_>,
) -> Result<()> {
    if needed <= *admitted_cap {
        return Ok(());
    }
    let old_cap = *admitted_cap;
    let doubled = needed.max(old_cap.saturating_mul(2)).max(1024);
    let target = admit_count_growth::<u8>(old_cap, needed, doubled, 256, true, net)?;
    if target > buf.capacity() {
        buf.reserve_exact(target - buf.len());
    }
    *admitted_cap = target;
    Ok(())
}

fn push_admitted_key(
    vec: &mut Vec<Key>,
    admitted_cap: &mut usize,
    key: Key,
    max_cap: usize,
    net: &Net<'_>,
) -> Result<()> {
    let needed = vec.len().checked_add(1).ok_or_else(memory_overflow)?;
    if needed > *admitted_cap {
        let old_cap = *admitted_cap;
        let cap_ceiling = max_cap.max(needed);
        let doubled = needed
            .max(old_cap.saturating_mul(2))
            .max(64)
            .min(cap_ceiling);
        let min_chunk = 64usize.min(cap_ceiling.saturating_sub(old_cap).max(1));
        let target = admit_count_growth::<Key>(old_cap, needed, doubled, min_chunk, false, net)?;
        if target > vec.capacity() {
            vec.reserve_exact(target - vec.len());
        }
        *admitted_cap = target;
    }
    vec.push(key);
    Ok(())
}

/// One-time exact single-key stage admission used when chunk growth fails under a tight
/// opaque memory cap (e.g. 1 `Key` credit left, smaller than a cold SPO `Preparation`).
/// Callers guard this with a per-buffer once flag so repeated 1-row growth never returns.
fn try_push_one_exact_key(
    vec: &mut Vec<Key>,
    admitted_cap: &mut usize,
    key: Key,
    net: &Net<'_>,
) -> Result<bool> {
    let needed = vec.len().checked_add(1).ok_or_else(memory_overflow)?;
    debug_assert_eq!(needed, *admitted_cap + 1);
    match net.grow_u64(size_of::<Key>() as u64) {
        Ok(()) => {
            if needed > vec.capacity() {
                vec.reserve_exact(1);
            }
            *admitted_cap = needed;
            vec.push(key);
            Ok(true)
        }
        Err(ref e) if is_memory_budget_err(e) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Copy key `id` from `dvocab` into `buf` under interruptible lock acquisition, admitting
/// any buffer growth before allocation and without holding the delta-vocabulary lock
/// across admission.
fn copy_dvocab_key(
    dvocab: &crate::vocab::DeltaVocab,
    id: u64,
    buf: &mut Vec<u8>,
    admitted_cap: &mut usize,
    net: &Net<'_>,
) -> Result<bool> {
    enum Step {
        Done,
        Missing,
        Need(usize),
    }
    buf.clear();
    let control = DiffCursorControl::new(net.opts, None, &|_| {});
    let step = dvocab.with_control(&control, 0, |dv| {
        Ok(match dv.get(id) {
            None => Step::Missing,
            Some(k) if k.len() <= *admitted_cap && k.len() <= buf.capacity() => {
                buf.extend_from_slice(k);
                Step::Done
            }
            Some(k) => Step::Need(k.len()),
        })
    })?;
    match step {
        Step::Missing => Ok(false),
        Step::Done => Ok(true),
        Step::Need(len) => {
            admit_buf_growth(buf, admitted_cap, len, net)?;
            dvocab.with_control(&control, 0, |dv| {
                if let Some(k) = dv.get(id) {
                    buf.extend_from_slice(k);
                    Ok(true)
                } else {
                    Ok(false)
                }
            })
        }
    }
}

/// Bounded translation cache backed by `hashbrown::HashMap` that pre-admits exact
/// bucket-table peak bytes via [`sparkles_budget::sizes`] before every growth and tracks
/// retained capacity across `clear()` so post-clear reuse charges zero duplicate bytes.
struct MeteredIdMap<K> {
    map: hashbrown::HashMap<K, Id, rustc_hash::FxBuildHasher>,
    max_entries: usize,
    table_capacity: usize,
    live_bytes: u64,
    admitted_peak: u64,
}

impl<K: Eq + std::hash::Hash> MeteredIdMap<K> {
    fn new(max_entries: usize) -> Self {
        Self {
            map: hashbrown::HashMap::default(),
            max_entries: max_entries.max(1),
            table_capacity: 0,
            live_bytes: 0,
            admitted_peak: 0,
        }
    }

    #[inline]
    fn get(&self, key: &K) -> Option<Id> {
        self.map.get(key).copied()
    }

    fn insert(&mut self, key: K, val: Id, net: &Net<'_>) -> Result<()> {
        if self.map.contains_key(&key) {
            self.map.insert(key, val);
            return Ok(());
        }
        if self.map.len() >= self.max_entries {
            self.map.clear();
        }
        if self.map.len() == self.map.capacity() {
            use sparkles_budget::sizes::{table_bytes_for, table_grown};
            let wanted = self.map.len().checked_add(1).ok_or_else(memory_overflow)?;
            if wanted <= self.table_capacity / 2 {
                // Hashbrown reuses the retained backing without growing.
                self.map.reserve(1);
            } else {
                let capacity = table_grown(self.table_capacity, self.table_capacity, 1);
                let needed = table_bytes_for::<(K, Id)>(capacity) as u64;
                // Old backing (`live_bytes`) and new backing (`needed`) coexist during rehash.
                let peak_during = self
                    .live_bytes
                    .checked_add(needed)
                    .ok_or_else(memory_overflow)?;
                if peak_during > self.admitted_peak {
                    net.grow_u64(peak_during - self.admitted_peak)?;
                    self.admitted_peak = peak_during;
                }
                self.map.reserve(1);
                debug_assert_eq!(self.map.capacity(), capacity);
                self.table_capacity = capacity;
                self.live_bytes = needed;
            }
        }
        self.map.insert(key, val);
        Ok(())
    }
}

/// Sort `keys` in place while polling `opts.check()` periodically so large exceptional
/// sorts honor cancellation and deadlines promptly without extra heap allocation.
fn sort_keys_checked(keys: &mut [Key], opts: &DiffOptions) -> Result<()> {
    sort_keys_checked_with(keys, || opts.check())
}

pub(super) fn sort_keys_checked_with(
    keys: &mut [Key],
    check: impl FnMut() -> Result<()>,
) -> Result<()> {
    sort_checked_with(keys, check)
}

/// Sort in place, calling `check` periodically.
pub(super) fn sort_checked_with<T: Ord>(
    keys: &mut [T],
    mut check: impl FnMut() -> Result<()>,
) -> Result<()> {
    check()?;
    let n = keys.len();
    if n <= 512 {
        keys.sort_unstable();
        check()?;
        return Ok(());
    }
    let mut ops = 0u64;
    let mut sift_down = |arr: &mut [T], mut root: usize, end: usize, ops: &mut u64| -> Result<()> {
        loop {
            let mut child = root * 2 + 1;
            if child >= end {
                return Ok(());
            }
            if child + 1 < end && arr[child] < arr[child + 1] {
                child += 1;
            }
            if arr[root] >= arr[child] {
                return Ok(());
            }
            arr.swap(root, child);
            root = child;
            *ops += 1;
            if *ops & 0xFF == 0 {
                check()?;
            }
        }
    };
    for start in (0..n / 2).rev() {
        sift_down(keys, start, n, &mut ops)?;
    }
    for end in (1..n).rev() {
        keys.swap(0, end);
        sift_down(keys, 0, end, &mut ops)?;
    }
    check()?;
    Ok(())
}

/// On-demand reverse translator (`b` ID space -> `a` ID space) used only when dense
/// exceptional rows spill into O(1)-staging membership-probe mode.
struct ReverseTranslator<'a> {
    a: &'a Snapshot,
    b: &'a Snapshot,
    opts: &'a DiffOptions,
    cache: MeteredIdMap<Id>,
    key_buf: Vec<u8>,
    admitted_key_buf: usize,
}

impl<'a> ReverseTranslator<'a> {
    fn with_buf(
        a: &'a Snapshot,
        b: &'a Snapshot,
        opts: &'a DiffOptions,
        mut key_buf: Vec<u8>,
        admitted_key_buf: usize,
    ) -> Self {
        key_buf.clear();
        Self {
            a,
            b,
            opts,
            cache: MeteredIdMap::new(1 << 20),
            key_buf,
            admitted_key_buf,
        }
    }

    fn translate_id(&mut self, id: Id, net: &Net<'_>) -> Result<Id> {
        if !matches!(id.tag(), Tag::Vocab | Tag::Delta) {
            return Ok(id);
        }
        if let Some(mapped) = self.cache.get(&id) {
            return Ok(mapped);
        }
        match id.tag() {
            Tag::Vocab => {
                let mut admitted = self.admitted_key_buf;
                let opts = self.opts;
                let found: Result<Option<()>> = self.b.generation.vocab.get_with_checked_in(
                    self.b.generation.vocab.rank_or_end(id).0,
                    &mut self.key_buf,
                    |need| {
                        opts.check()?;
                        if need > admitted {
                            let target = admit_count_growth::<u8>(
                                admitted,
                                need,
                                need.max(admitted.saturating_mul(2)).max(1024),
                                256,
                                true,
                                net,
                            )?;
                            admitted = target;
                        }
                        Ok(())
                    },
                    |_| (),
                );
                self.admitted_key_buf = admitted;
                if found?.is_none() {
                    return Err(dangling(id));
                }
            }
            Tag::Delta => {
                if id.payload() >= self.b.dvocab_len
                    || !copy_dvocab_key(
                        &self.b.generation.dvocab,
                        id.payload(),
                        &mut self.key_buf,
                        &mut self.admitted_key_buf,
                        net,
                    )?
                {
                    return Err(dangling(id));
                }
            }
            _ => unreachable!(),
        }
        let mapped = self
            .a
            .lookup_key_controlled(
                &self.key_buf,
                |_, _| Ok(()),
                |_| Ok(()),
                || self.opts.check(),
            )?
            .unwrap_or(Id::UNDEF);
        match self.cache.insert(id, mapped, net) {
            Ok(()) => {}
            Err(ref e) if is_memory_budget_err(e) => {}
            Err(e) => return Err(e),
        }
        Ok(mapped)
    }

    fn translate_key(&mut self, k_b: &Key, net: &Net<'_>) -> Result<Option<Key>> {
        let mut k_a = [0u64; 4];
        for c in 0..4 {
            let mapped = self.translate_id(Id(k_b[c]), net)?;
            if mapped.is_undef() {
                return Ok(None);
            }
            k_a[c] = mapped.0;
        }
        Ok(Some(k_a))
    }
}

/// Compact bitset of target `Tag::Delta` payloads reachable by translating source terms.
/// Allocates lazily on the first target delta hit so base-to-base diffs pay zero bytes.
struct DeltaBitset {
    words: Vec<u64>,
    any: bool,
}

impl DeltaBitset {
    fn new() -> Self {
        Self {
            words: Vec::new(),
            any: false,
        }
    }

    fn set(&mut self, payload: u64, dvocab_len: u64, net: &Net<'_>) -> Result<()> {
        if self.words.is_empty() {
            let n_words =
                usize::try_from(dvocab_len.div_ceil(64)).map_err(|_| memory_overflow())?;
            let bytes = (n_words as u64)
                .checked_mul(size_of::<u64>() as u64)
                .ok_or_else(memory_overflow)?;
            net.grow_u64(bytes)?;
            self.words = vec![0u64; n_words];
        }
        let w = (payload >> 6) as usize;
        if let Some(word) = self.words.get_mut(w) {
            *word |= 1u64 << (payload & 63);
            self.any = true;
        }
        Ok(())
    }

    #[inline]
    fn contains(&self, payload: u64) -> bool {
        self.any
            && self
                .words
                .get((payload >> 6) as usize)
                .is_some_and(|w| (w >> (payload & 63)) & 1 != 0)
    }

    /// Whether every `Tag::Delta` slot in `k` is reachable from the source snapshot.
    #[inline]
    fn all_delta_slots_reachable(&self, k: &Key) -> bool {
        if !self.any {
            return false;
        }
        for &raw in k {
            let id = Id(raw);
            if id.tag() == Tag::Delta && !self.contains(id.payload()) {
                return false;
            }
        }
        true
    }
}

/// Pull-based streaming reader over a sorted base [`crate::vocab::Vocab`], decoding one
/// small batch of front-coded blocks per refill with admitted reusable buffers.
struct VocabChunkCursor<'a> {
    vocab: &'a crate::vocab::Vocab,
    next_rank: u64,
    len: u64,
    chunk_size: usize,
    ranks: Vec<u64>,
    buf: Vec<u8>,
    admitted_buf_cap: usize,
    offsets: Vec<usize>,
    base_rank: u64,
    pos: usize,
    admitted_decode_scratch: usize,
}

impl<'a> VocabChunkCursor<'a> {
    fn new(vocab: &'a crate::vocab::Vocab, net: &Net<'_>) -> Result<Self> {
        let len = vocab.len();
        let chunk_size = if net.admission.is_some() {
            crate::vocab::FC_BLOCK
        } else {
            crate::vocab::FC_BLOCK * 16
        };
        let chunk = usize::try_from(len).map_or(chunk_size, |n| n.min(chunk_size));
        let fixed_bytes = ((chunk as u64)
            .checked_mul(size_of::<u64>() as u64)
            .ok_or_else(memory_overflow)?)
        .checked_add(
            ((chunk + 1) as u64)
                .checked_mul(size_of::<usize>() as u64)
                .ok_or_else(memory_overflow)?,
        )
        .ok_or_else(memory_overflow)?;
        if chunk > 0 {
            net.grow_u64(fixed_bytes)?;
        }
        Ok(Self {
            vocab,
            next_rank: 0,
            len,
            chunk_size: chunk.max(1),
            ranks: Vec::with_capacity(chunk),
            buf: Vec::new(),
            admitted_buf_cap: 0,
            offsets: Vec::with_capacity(chunk + 1),
            base_rank: 0,
            pos: 0,
            admitted_decode_scratch: 0,
        })
    }

    #[inline]
    fn chunk_len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    fn ensure_loaded(&mut self, opts: &DiffOptions, net: &Net<'_>) -> Result<bool> {
        if self.pos < self.chunk_len() {
            return Ok(true);
        }
        opts.check()?;
        if self.next_rank >= self.len {
            return Ok(false);
        }
        let count = ((self.len - self.next_rank) as usize).min(self.chunk_size);
        self.base_rank = self.next_rank;
        self.ranks.clear();
        self.ranks
            .extend(self.base_rank..self.base_rank + count as u64);
        self.buf.clear();
        self.offsets.clear();
        self.offsets.push(0);

        let mut admitted_scratch = self.admitted_decode_scratch;
        let mut admitted_buf = self.admitted_buf_cap;
        let buf = &mut self.buf;
        let offsets = &mut self.offsets;

        let res = self.vocab.get_sorted_owned_with_ahead(
            &self.ranks,
            |scratch_cap| {
                opts.check()?;
                if scratch_cap > admitted_scratch {
                    net.grow(scratch_cap - admitted_scratch)?;
                    admitted_scratch = scratch_cap;
                }
                Ok(())
            },
            |_id, key| {
                opts.check()?;
                let needed = buf
                    .len()
                    .checked_add(key.len())
                    .ok_or_else(memory_overflow)?;
                admit_buf_growth(buf, &mut admitted_buf, needed, net)?;
                buf.extend_from_slice(key);
                offsets.push(buf.len());
                Ok(())
            },
            true,
        );
        self.admitted_decode_scratch = admitted_scratch;
        self.admitted_buf_cap = admitted_buf;
        res?;

        self.next_rank += count as u64;
        self.pos = 0;
        Ok(self.chunk_len() > 0)
    }

    #[inline]
    fn current(&self) -> (crate::vocab::VocabRank, &[u8]) {
        let start = self.offsets[self.pos];
        let end = self.offsets[self.pos + 1];
        (
            crate::vocab::VocabRank(self.base_rank + self.pos as u64),
            &self.buf[start..end],
        )
    }

    #[inline]
    fn advance(&mut self) {
        self.pos += 1;
    }
}

/// Cross-generation translation table for source base-vocabulary IDs into target IDs.
struct BaseVocabMap {
    /// Indexed by source vocabulary rank; `Id::UNDEF` means absent in target.
    /// Empty when `a_vocab_len == 0` or when target has neither base nor visible delta vocab.
    base_a_to_b: Vec<Id>,
    source: crate::vocab::VocabIds,
    b_delta_reachable: DeltaBitset,
}

impl BaseVocabMap {
    #[inline]
    fn lookup(&self, id: Id) -> Result<Id> {
        let idx = self.source.rank(id).ok_or_else(|| dangling(id))?.0;
        if self.base_a_to_b.is_empty() {
            return Ok(Id::UNDEF);
        }
        Ok(self.base_a_to_b[idx as usize])
    }
}

/// Build the source base-vocabulary translation table by a linear two-pointer merge of
/// the sorted base vocabularies, plus resolution of source base keys that exist only in
/// the target's visible delta vocabulary.
fn build_base_vocab_map(a: &Snapshot, b: &Snapshot, net: &Net<'_>) -> Result<BaseVocabMap> {
    let opts = net.opts;
    opts.check()?;
    let va = &a.generation.vocab;
    let vb = &b.generation.vocab;
    let na = va.len();
    let nb = vb.len();
    let mut b_delta_reachable = DeltaBitset::new();

    if na == 0 || (nb == 0 && b.dvocab_len == 0) {
        return Ok(BaseVocabMap {
            base_a_to_b: Vec::new(),
            source: va.ids(),
            b_delta_reachable,
        });
    }

    let na_usize = usize::try_from(na).map_err(|_| memory_overflow())?;
    let map_bytes = na
        .checked_mul(size_of::<Id>() as u64)
        .ok_or_else(memory_overflow)?;
    net.grow_u64(map_bytes)?;
    let mut base_a_to_b = vec![Id::UNDEF; na_usize];

    // When target has a relatively small visible delta vocabulary, avoid probing it for
    // every unmatched base key during the merge and instead probe `va` once per target
    // delta entry after the linear base-to-base merge.
    let small_target_dvocab = b.dvocab_len > 0 && b.dvocab_len.saturating_mul(16) < na;
    let check_dvb_inline = b.dvocab_len > 0 && !small_target_dvocab;

    if nb > 0 || check_dvb_inline {
        let mut ca = VocabChunkCursor::new(va, net)?;
        let mut cb = VocabChunkCursor::new(vb, net)?;
        let mut merged_steps = 0u64;
        while ca.ensure_loaded(opts, net)? {
            let (id_a, key_a) = ca.current();
            if cb.ensure_loaded(opts, net)? {
                let (id_b, key_b) = cb.current();
                match key_a.cmp(key_b) {
                    std::cmp::Ordering::Equal => {
                        base_a_to_b[id_a.0 as usize] = vb.id_for_rank(id_b);
                        ca.advance();
                        cb.advance();
                    }
                    std::cmp::Ordering::Less => {
                        if check_dvb_inline
                            && let Some(d) =
                                b.generation
                                    .dvocab
                                    .find_prepared(key_a, b.dvocab_len, || opts.check())?
                        {
                            base_a_to_b[id_a.0 as usize] = Id::delta(d);
                            b_delta_reachable.set(d, b.dvocab_len, net)?;
                        }
                        ca.advance();
                    }
                    std::cmp::Ordering::Greater => {
                        cb.advance();
                    }
                }
            } else if check_dvb_inline {
                if let Some(d) = b
                    .generation
                    .dvocab
                    .find_prepared(key_a, b.dvocab_len, || opts.check())?
                {
                    base_a_to_b[id_a.0 as usize] = Id::delta(d);
                    b_delta_reachable.set(d, b.dvocab_len, net)?;
                }
                ca.advance();
            } else {
                break;
            }
            merged_steps += 1;
            if merged_steps & 0xFFFF == 0 {
                opts.check()?;
            }
        }
    }

    if small_target_dvocab {
        let mut key_buf = Vec::new();
        let mut admitted_key_buf = 0usize;
        for d in 0..b.dvocab_len {
            if d & 0xFF == 0 {
                opts.check()?;
            }
            if !copy_dvocab_key(
                &b.generation.dvocab,
                d,
                &mut key_buf,
                &mut admitted_key_buf,
                net,
            )? {
                continue;
            }
            if let Ok(a_id) = va.find_exact_controlled(&key_buf, |_| opts.check())? {
                let slot = &mut base_a_to_b[a_id as usize];
                // Base vocabulary always takes precedence over delta vocabulary.
                if slot.is_undef() {
                    *slot = Id::delta(d);
                    b_delta_reachable.set(d, b.dvocab_len, net)?;
                }
            }
        }
    }

    Ok(BaseVocabMap {
        base_a_to_b,
        source: va.ids(),
        b_delta_reachable,
    })
}

/// Pull-based streaming GSPO scan over one [`Snapshot`], merging its base permutation
/// blocks with `delta.ins` and `delta.del` in the snapshot's own ID space.
struct GspoCursor<'a> {
    snap: &'a Snapshot,
    base: &'a PermIndex,
    lo: Key,
    hi: Key,
    block_idx: usize,
    block_end: usize,
    cur_block: Option<Block>,
    row: usize,
    row_end: usize,
    block_has_ins: bool,
    block_has_del: bool,
    ins: std::iter::Peekable<crate::store::keyset::Values<'a>>,
    del: std::iter::Peekable<crate::store::keyset::Values<'a>>,
    ahead: crate::index::ReadAhead,
    opts: &'a DiffOptions,
    skipped_dels: u64,
}

impl<'a> GspoCursor<'a> {
    fn new(snap: &'a Snapshot, prefix: &[u64], opts: &'a DiffOptions) -> Self {
        let lo = crate::index::pad(prefix, 0);
        let hi = crate::index::pad(prefix, u64::MAX);
        let pi = Perm::Gspo.index();
        let base = snap.perm(Perm::Gspo);
        let (block_idx, block_end) = if base.rows > 0 {
            base.key_block_range(&lo, &hi)
        } else {
            (0, 0)
        };
        Self {
            snap,
            base,
            lo,
            hi,
            block_idx,
            block_end,
            cur_block: None,
            row: 0,
            row_end: 0,
            block_has_ins: false,
            block_has_del: false,
            ins: snap.delta.ins[pi].values(lo, hi).peekable(),
            del: snap.delta.del[pi].values(lo, hi).peekable(),
            ahead: crate::index::ReadAhead::default(),
            opts,
            skipped_dels: 0,
        }
    }

    fn load_next_block(&mut self) -> Result<()> {
        self.cur_block = None;
        self.row = 0;
        self.row_end = 0;
        self.block_has_ins = false;
        self.block_has_del = false;
        while self.block_idx < self.block_end {
            self.opts.check()?;
            let b = self.block_idx;
            self.block_idx += 1;
            let fallback_hint =
                self.ahead
                    .before(self.base, &self.snap.cache, b, self.block_end, &|_| {
                        crate::index::ALL_COLS
                    });
            let blk = self.snap.cache.get_cols_hinted(
                self.base,
                b,
                crate::index::ALL_COLS,
                fallback_hint,
            )?;
            let m = &self.base.blocks[b];
            let whole = m.first >= self.lo && m.last <= self.hi;
            let (s, e) = if whole {
                (0, blk.len())
            } else {
                blk.key_range(&self.lo, &self.hi)
            };
            if s < e {
                let last = blk.key(e - 1);
                self.block_has_ins = self.ins.peek().is_some_and(|k| *k <= last);
                self.block_has_del = self.del.peek().is_some_and(|k| *k <= last);
                self.cur_block = Some(blk);
                self.row = s;
                self.row_end = e;
                return Ok(());
            }
        }
        Ok(())
    }

    /// Yield the next live GSPO key and whether it came from `delta.ins`.
    #[inline]
    fn next_row(&mut self) -> Result<Option<(Key, bool)>> {
        // Fast path for clean blocks with no overlapping delta inserts or deletions.
        if !self.block_has_ins && !self.block_has_del && self.row < self.row_end {
            let k = self.cur_block.as_ref().expect("block loaded").key(self.row);
            self.row += 1;
            return Ok(Some((k, false)));
        }
        self.next_row_slow()
    }

    fn next_row_slow(&mut self) -> Result<Option<(Key, bool)>> {
        loop {
            if self.row >= self.row_end {
                self.load_next_block()?;
                if !self.block_has_ins && !self.block_has_del && self.row < self.row_end {
                    let k = self.cur_block.as_ref().expect("block loaded").key(self.row);
                    self.row += 1;
                    return Ok(Some((k, false)));
                }
            }
            let base_key = if self.row < self.row_end {
                Some(self.cur_block.as_ref().expect("block loaded").key(self.row))
            } else {
                None
            };
            let ins_key = self.ins.peek().copied();
            match (base_key, ins_key) {
                (None, None) => return Ok(None),
                (None, Some(ik)) => {
                    self.ins.next();
                    return Ok(Some((ik, true)));
                }
                (Some(bk), Some(ik)) if ik < bk => {
                    self.ins.next();
                    return Ok(Some((ik, true)));
                }
                (Some(bk), _) => {
                    while self.del.peek().is_some_and(|dk| *dk < bk) {
                        self.del.next();
                    }
                    if self.del.peek().is_some_and(|dk| *dk == bk) {
                        self.del.next();
                        self.row += 1;
                        self.skipped_dels += 1;
                        if self.skipped_dels & 0xFFF == 0 {
                            self.opts.check()?;
                        }
                        continue;
                    }
                    self.row += 1;
                    return Ok(Some((bk, false)));
                }
            }
        }
    }
}

/// Decide whether a cross-generation state comparison should use the streaming
/// dictionary-merged GSPO merge instead of the selective on-demand lookup + sort path.
fn should_use_streaming_diff(
    a: &Snapshot,
    b: &Snapshot,
    prefix_a: &[u64],
    prefix_b: &[u64],
    graph_missing_side: bool,
) -> Result<bool> {
    if graph_missing_side {
        return Ok(false);
    }
    let (rows_a, rows_b) = if prefix_a.is_empty() {
        (a.len(), b.len())
    } else {
        (
            a.count(Perm::Gspo, prefix_a)?,
            b.count(Perm::Gspo, prefix_b)?,
        )
    };
    if rows_a < STREAMING_DIFF_MIN_ROWS || rows_b == 0 {
        return Ok(false);
    }
    let vocab_total = a
        .generation
        .vocab
        .len()
        .saturating_add(b.generation.vocab.len());
    // Whole-store diffs tolerate wider vocabulary skew (e.g. a large bulk load into `b`)
    // while still avoiding a full vocab merge on a heavily tombstoned snapshot; selective
    // graph probes switch to streaming only when the graph covers a substantial share of
    // the vocabulary.
    let factor: u64 = if prefix_a.is_empty() { 32 } else { 16 };
    Ok(rows_a.saturating_mul(factor) >= vocab_total)
}

/// Add the difference between states `a` and `b` (as changes from `a` to `b`) to `net`.
/// Returns the quads read.
fn compare_states(a: &Snapshot, b: &Snapshot, net: &mut Net<'_>) -> Result<u64> {
    let (a, b) = (&*a.asserted_view(), &*b.asserted_view());
    let opts = net.opts;
    if Arc::ptr_eq(&a.generation, &b.generation) {
        return compare_deltas(a, b, net);
    }
    let (ga, gb) = (&a.generation, &b.generation);
    let (prefix_a, prefix_b, graph_missing_side) = match &opts.graph {
        Some(g) => {
            let (ia, ib) = (graph_id(ga, g), graph_id(gb, g));
            if ia.is_none() && ib.is_none() {
                return Ok(0);
            }
            // a graph one side does not know is empty there
            (
                vec![ia.map_or(u64::MAX, |i| i.0)],
                vec![ib.map_or(u64::MAX, |i| i.0)],
                ia.is_none() || ib.is_none(),
            )
        }
        None => (Vec::new(), Vec::new(), false),
    };
    if should_use_streaming_diff(a, b, &prefix_a, &prefix_b, graph_missing_side)? {
        compare_states_streaming(a, b, &prefix_a, &prefix_b, net)
    } else {
        compare_states_selective(a, b, &prefix_a, &prefix_b, net)
    }
}

/// Selective cross-generation state comparison: translates scanned source quads with a
/// bounded on-demand lookup cache, sorts surviving keys, and merges with target's scan.
fn compare_states_selective(
    a: &Snapshot,
    b: &Snapshot,
    prefix_a: &[u64],
    prefix_b: &[u64],
    net: &mut Net<'_>,
) -> Result<u64> {
    let opts = net.opts;
    let (ga, gb) = (&a.generation, &b.generation);
    let mut keys_a = Keys::with_admission(ga, net.admission);
    let mut keys_b = Keys::with_admission(gb, net.admission);
    // a's quads in b's ids, as GSPO keys; quads with a term b does not know are removed
    let mut map: FxHashMap<Id, Option<Id>> = FxHashMap::default();
    let mut sorted: Vec<Key> = Vec::new();
    let mut read = 0u64;
    let mut gone: Vec<[Id; 4]> = Vec::new();
    let mut err: Option<Error> = None;
    a.scan(Perm::Gspo, prefix_a, |c| {
        let mut visit = |k: &Key| -> Result<()> {
            net.grow(256)?;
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
                            let m = if net.admission.is_some() {
                                b.lookup_key(&keys_a.key(id)?)
                            } else {
                                let key = a.key(id).ok_or_else(|| dangling(id))?;
                                b.lookup_key(&key)
                            };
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
    b.scan(Perm::Gspo, prefix_b, |c| {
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

/// Streaming dictionary-merged cross-generation state comparison.
///
/// Builds the base-vocabulary translation table via a linear two-pointer merge of the
/// sorted base vocabularies, then partitions translated keys into two disjoint universes
/// in target ID space:
///
/// 1. **No target `Tag::Delta` slots**: regular source rows (no source `Tag::Delta`, no
///    target `Tag::Delta`) preserve strict GSPO order under base-to-base translation and
///    stream-merge directly against target's non-delta GSPO scan alongside pre-sorted
///    delta-to-base rows from `a.delta.ins` (spilling to controlled membership probes if
///    source delta-to-base rows exceed [`EXCEPTIONAL_STAGE_CAP`]).
/// 2. **At least one target `Tag::Delta` slot**: base-to-delta and delta-to-delta rows
///    break monotonicity (their tag changes to `Tag::Delta`, which sorts after `Tag::Vocab`
///    and in insertion order). Source exceptional rows are bounded by
///    [`EXCEPTIONAL_STAGE_CAP`] (spilling to controlled membership probes when dense) and
///    target reachable delta rows are streamed directly from `b.delta.ins` in GSPO order
///    without staging a separate target buffer.
///
/// Unmappable source rows are emitted directly as removals in `a`'s original ID space,
/// and snapshot deletions (`delta.del`) are resolved by each side's `GspoCursor` in its
/// own original ID space.
fn compare_states_streaming(
    a: &Snapshot,
    b: &Snapshot,
    prefix_a: &[u64],
    prefix_b: &[u64],
    net: &mut Net<'_>,
) -> Result<u64> {
    let opts = net.opts;
    opts.check()?;
    let (ga, gb) = (&a.generation, &b.generation);

    // Cap exceptional staging at `min(opts.max_quads, EXCEPTIONAL_STAGE_CAP)` when
    // `max_quads > 0` so matching or filtered exceptional rows switch to controlled
    // probes before crossing the documented sort-buffer row cap.
    let stage_cap = if opts.max_quads > 0 {
        usize::try_from(opts.max_quads)
            .map_or(EXCEPTIONAL_STAGE_CAP, |m| m.min(EXCEPTIONAL_STAGE_CAP))
    } else {
        EXCEPTIONAL_STAGE_CAP
    };

    // Peak-tracked external admission adapter for controlled point lookups in probe mode:
    // admits `Preparation` context + per-probe SPO decode workspace BEFORE decoding cold
    // columns, releases temporary decode workspace after each probe so repeated probes
    // reuse peak credit, and reuses credit freed when dropped staging buffers spill.
    let net_admission = net.admission;
    let probe_live = std::cell::Cell::new(0u64);
    let probe_peak = std::cell::Cell::new(0u64);
    let probe_admit = |bytes: u64| -> Result<()> {
        let next = probe_live
            .get()
            .checked_add(bytes)
            .ok_or_else(memory_overflow)?;
        if next > probe_peak.get() {
            if let Some(admit) = net_admission {
                admit(next - probe_peak.get())?;
            }
            probe_peak.set(next);
        }
        probe_live.set(next);
        Ok(())
    };
    let probe_release = |bytes: u64| {
        probe_live.set(probe_live.get().saturating_sub(bytes));
    };
    let credit_freed_probe = |freed: u64| {
        if freed > 0 {
            probe_peak.set(probe_peak.get().saturating_add(freed));
        }
    };
    let probe_control = DiffCursorControl::new(
        opts,
        net_admission.map(|_| &probe_admit as DiffAdmission<'_>),
        &probe_release,
    );

    probe_control.with_external_scope(|| {
        let mut probe_prep: Option<crate::access::Preparation> = None;
        let mut probe_contains = |snap: &Snapshot, quad: &[Id; 4]| -> Result<bool> {
            opts.check()?;
            let k = Perm::Spo.to_key(quad);
            let pi = Perm::Spo.index();
            if snap.delta.ins[pi].contains(&k) {
                return Ok(true);
            }
            if snap.delta.del[pi].contains(&k) {
                return Ok(false);
            }
            if snap.perm(Perm::Spo).rows == 0 {
                return Ok(false);
            }
            let prep = match probe_prep.as_ref() {
                Some(p) => p,
                None => {
                    let p = crate::history::ReadControl::temporary(&probe_control, u64::MAX)?;
                    probe_prep.insert(p)
                }
            };
            snap.contains_prepared(quad, prep)
        };

        let mut base_map = build_base_vocab_map(a, b, net)?;
        let mut keys_a = Keys::with_controls(ga, net.admission, opts);
        let mut keys_b = Keys::with_controls(gb, net.admission, opts);

        // Lazy metered cache for source `Tag::Delta` IDs (populated only for live delta-tagged rows).
        let mut delta_a_to_b: MeteredIdMap<u64> = MeteredIdMap::new(1 << 22);
        let mut delta_key_buf = Vec::new();
        let mut admitted_delta_key_buf = 0usize;

        let mut translate_delta_a = |id: Id, net: &Net<'_>| -> Result<Id> {
            let payload = id.payload();
            if let Some(mapped) = delta_a_to_b.get(&payload) {
                return Ok(mapped);
            }
            if payload >= a.dvocab_len
                || !copy_dvocab_key(
                    &ga.dvocab,
                    payload,
                    &mut delta_key_buf,
                    &mut admitted_delta_key_buf,
                    net,
                )?
            {
                return Err(dangling(id));
            }
            let mapped = b
                .lookup_key_controlled(&delta_key_buf, |_, _| Ok(()), |_| Ok(()), || opts.check())?
                .unwrap_or(Id::UNDEF);
            match delta_a_to_b.insert(payload, mapped, net) {
                Ok(()) => {}
                Err(ref e) if is_memory_budget_err(e) => {}
                Err(e) => return Err(e),
            }
            Ok(mapped)
        };

        let gspo = Perm::Gspo.index();
        let has_a_dels = !a.delta.del[gspo].is_empty();
        let has_b_dels = !b.delta.del[gspo].is_empty();
        let b_delta_contains = |k_b: &Key| -> bool {
            b.delta.ins[gspo].contains(k_b) && !(has_b_dels && b.delta.del[gspo].contains(k_b))
        };

        // Bounded staging for exceptional source rows; dense sets or tight memory caps
        // spill to controlled membership probes (after at most one exact 1-key tail attempt
        // per buffer so tiny opaque caps still fit without restoring repeated 1-row growth).
        let mut a_delta_to_b_base: Vec<Key> = Vec::new();
        let mut a_delta_to_b_base_cap = 0usize;
        let mut u1_exact_tail_used = false;
        let mut u1_delta_probe_mode = false;
        let mut a_to_b_delta: Vec<Key> = Vec::new();
        let mut a_to_b_delta_cap = 0usize;
        let mut u2_exact_tail_used = false;
        let mut u2_stage_has_base = false;
        let mut u2_delta_probe_mode = false;
        let mut u2_base_probe_mode = false;
        let mut read = 0u64;

        let stage_or_probe_u2 = |k_b: Key,
                                 other_staged_len: usize,
                                 from_physical_base: bool,
                                 allow_exact_tail: bool,
                                 a_to_b_delta: &mut Vec<Key>,
                                 a_to_b_delta_cap: &mut usize,
                                 u2_exact_tail_used: &mut bool,
                                 u2_stage_has_base: &mut bool,
                                 u2_delta_probe_mode: &mut bool,
                                 u2_base_probe_mode: &mut bool,
                                 keys_b: &mut Keys<'_>,
                                 net: &mut Net<'_>|
         -> Result<()> {
            let already_probing = if from_physical_base {
                *u2_base_probe_mode
            } else {
                *u2_delta_probe_mode || *u2_base_probe_mode
            };
            if !already_probing {
                let stage_limit = stage_cap.saturating_sub(other_staged_len);
                let mut spill = if a_to_b_delta.len() >= stage_limit {
                    true
                } else {
                    match push_admitted_key(a_to_b_delta, a_to_b_delta_cap, k_b, stage_limit, net) {
                        Ok(()) => {
                            if from_physical_base {
                                *u2_stage_has_base = true;
                            }
                            false
                        }
                        Err(ref e) if is_memory_budget_err(e) => {
                            // Try the one-time 1-key exact tail BEFORE considering overlay
                            // eviction so an affordable 32-byte tail (e.g. 64 overlay rows +
                            // 1 physical row sharing a >32-byte target delta key with 32 bytes
                            // remaining) keeps all rows staged without triggering reverse
                            // translation. Prepass delta-to-delta rows (`allow_exact_tail ==
                            // false`) skip this and probe overlays directly.
                            if allow_exact_tail && !*u2_exact_tail_used {
                                *u2_exact_tail_used = true;
                                if try_push_one_exact_key(a_to_b_delta, a_to_b_delta_cap, k_b, net)?
                                {
                                    if from_physical_base {
                                        *u2_stage_has_base = true;
                                    }
                                    false
                                } else {
                                    true
                                }
                            } else {
                                true
                            }
                        }
                        Err(e) => return Err(e),
                    }
                };
                // If staging still spilled and the current stage holds ONLY overlay rows while
                // a physical-base row arrived, evict those overlay rows into overlay-only probe
                // mode and reuse the already-admitted stage capacity for the physical-base row.
                if spill
                    && from_physical_base
                    && !*u2_stage_has_base
                    && !a_to_b_delta.is_empty()
                    && stage_limit >= 1
                {
                    *u2_delta_probe_mode = true;
                    opts.check()?;
                    for (idx, staged) in a_to_b_delta.drain(..).enumerate() {
                        if idx & 0xFF == 0 {
                            opts.check()?;
                        }
                        if !b_delta_contains(&staged) {
                            let q = Perm::Gspo.to_quad(&staged);
                            net.toggle(keys_b.quad(&q)?, false)?;
                        }
                    }
                    debug_assert!(*a_to_b_delta_cap >= 1);
                    a_to_b_delta.push(k_b);
                    *u2_stage_has_base = true;
                    spill = false;
                }
                if spill {
                    // Scope overlay-only spills to `u2_delta_probe_mode` so later
                    // base-reachable target additions never trigger an unnecessary physical
                    // source SPO `Preparation` unless a physical-base row actually spilled
                    // (`u2_base_probe_mode`).
                    if from_physical_base || *u2_stage_has_base {
                        *u2_base_probe_mode = true;
                    } else {
                        *u2_delta_probe_mode = true;
                    }
                    *u2_stage_has_base = false;
                    opts.check()?;
                    for (idx, staged) in a_to_b_delta.drain(..).enumerate() {
                        if idx & 0xFF == 0 {
                            opts.check()?;
                        }
                        if !b_delta_contains(&staged) {
                            let q = Perm::Gspo.to_quad(&staged);
                            net.toggle(keys_b.quad(&q)?, false)?;
                        }
                    }
                    let freed = (*a_to_b_delta_cap as u64).saturating_mul(size_of::<Key>() as u64);
                    *a_to_b_delta = Vec::new();
                    *a_to_b_delta_cap = 0;
                    credit_freed_probe(freed);
                    opts.check()?;
                    if !b_delta_contains(&k_b) {
                        let q = Perm::Gspo.to_quad(&k_b);
                        net.toggle(keys_b.quad(&q)?, false)?;
                    }
                }
            } else {
                opts.check()?;
                if !b_delta_contains(&k_b) {
                    let q = Perm::Gspo.to_quad(&k_b);
                    net.toggle(keys_b.quad(&q)?, false)?;
                }
            }
            Ok(())
        };

        // Prepass over `a.delta.ins` for rows with a source `Tag::Delta` slot.
        let mut prepass_scanned = 0u64;
        for k_a in Delta::range(&a.delta.ins[gspo], prefix_a) {
            prepass_scanned += 1;
            if prepass_scanned & 0xFFF == 0 {
                opts.check()?;
            }
            if !has_delta_slot(k_a) {
                continue;
            }
            if has_a_dels && a.delta.del[gspo].contains(k_a) {
                continue;
            }
            read += 1;
            let mut k_b = [0u64; 4];
            let mut unmappable = false;
            let mut target_has_delta = false;
            for c in 0..4 {
                let id = Id(k_a[c]);
                let mapped = match id.tag() {
                    Tag::Vocab => base_map.lookup(id)?,
                    Tag::Delta => translate_delta_a(id, net)?,
                    _ => id,
                };
                if mapped.is_undef() {
                    unmappable = true;
                    break;
                }
                if mapped.tag() == Tag::Delta {
                    target_has_delta = true;
                }
                k_b[c] = mapped.0;
            }
            if unmappable {
                let q = Perm::Gspo.to_quad(k_a);
                net.toggle(keys_a.quad(&q)?, false)?;
            } else if target_has_delta {
                for &raw in &k_b {
                    let id = Id(raw);
                    if id.tag() == Tag::Delta {
                        base_map
                            .b_delta_reachable
                            .set(id.payload(), b.dvocab_len, net)?;
                    }
                }
                stage_or_probe_u2(
                    k_b,
                    a_delta_to_b_base.len(),
                    false,
                    false,
                    &mut a_to_b_delta,
                    &mut a_to_b_delta_cap,
                    &mut u2_exact_tail_used,
                    &mut u2_stage_has_base,
                    &mut u2_delta_probe_mode,
                    &mut u2_base_probe_mode,
                    &mut keys_b,
                    net,
                )?;
            } else if !u1_delta_probe_mode {
                let stage_limit = stage_cap.saturating_sub(a_to_b_delta.len());
                let spill = if a_delta_to_b_base.len() >= stage_limit {
                    true
                } else {
                    match push_admitted_key(
                        &mut a_delta_to_b_base,
                        &mut a_delta_to_b_base_cap,
                        k_b,
                        stage_limit,
                        net,
                    ) {
                        Ok(()) => false,
                        Err(ref e) if is_memory_budget_err(e) => {
                            if !u1_exact_tail_used {
                                u1_exact_tail_used = true;
                                !try_push_one_exact_key(
                                    &mut a_delta_to_b_base,
                                    &mut a_delta_to_b_base_cap,
                                    k_b,
                                    net,
                                )?
                            } else {
                                true
                            }
                        }
                        Err(e) => return Err(e),
                    }
                };
                if spill {
                    u1_delta_probe_mode = true;
                    opts.check()?;
                    // Pass 1 (zero SPO cost): strip in-memory `b.delta.ins` matches from
                    // the stage first so overlay matches immediately free stage capacity
                    // before any physical-base SPO `Preparation` is requested.
                    let spo_idx = Perm::Spo.index();
                    let mut write_idx = 0usize;
                    for read_idx in 0..a_delta_to_b_base.len() {
                        if read_idx & 0xFF == 0 {
                            opts.check()?;
                        }
                        let staged = a_delta_to_b_base[read_idx];
                        let q = Perm::Gspo.to_quad(&staged);
                        if b.delta.ins[spo_idx].contains(&Perm::Spo.to_key(&q)) {
                            continue;
                        }
                        a_delta_to_b_base[write_idx] = staged;
                        write_idx += 1;
                    }
                    a_delta_to_b_base.truncate(write_idx);

                    // Pass 2: drain remaining staged rows from the back into a bounded stack
                    // buffer, shrinking and crediting freed bytes before probing. If a cold
                    // physical-base probe still hits `BudgetExceeded(Memory)` while staged
                    // keys remain, drop the entire stage to release 100% of its credit and
                    // finish those remaining prefix rows directly from `a.delta.ins`.
                    const STACK_DRAIN: usize = 65;
                    let mut stack_buf = [[0u64; 4]; STACK_DRAIN];
                    let mut first_chunk = true;
                    let mut drained = 0usize;
                    let mut replay_remaining = 0usize;
                    while !a_delta_to_b_base.is_empty() {
                        let take = a_delta_to_b_base.len().min(STACK_DRAIN);
                        let start = a_delta_to_b_base.len() - take;
                        stack_buf[..take].copy_from_slice(&a_delta_to_b_base[start..]);
                        a_delta_to_b_base.truncate(start);
                        if a_delta_to_b_base.is_empty() {
                            let freed = (a_delta_to_b_base_cap as u64)
                                .saturating_mul(size_of::<Key>() as u64);
                            a_delta_to_b_base = Vec::new();
                            a_delta_to_b_base_cap = 0;
                            credit_freed_probe(freed);
                        } else if first_chunk
                            || a_delta_to_b_base.len() <= a_delta_to_b_base_cap / 2
                        {
                            a_delta_to_b_base.shrink_to_fit();
                            let new_cap = a_delta_to_b_base.capacity().min(a_delta_to_b_base_cap);
                            let freed = ((a_delta_to_b_base_cap - new_cap) as u64)
                                .saturating_mul(size_of::<Key>() as u64);
                            a_delta_to_b_base_cap = new_cap;
                            credit_freed_probe(freed);
                        }
                        first_chunk = false;
                        for (ci, staged) in stack_buf[..take].iter().enumerate() {
                            if drained & 0xFF == 0 {
                                opts.check()?;
                            }
                            drained += 1;
                            let q = Perm::Gspo.to_quad(staged);
                            match probe_contains(b, &q) {
                                Ok(present) => {
                                    if !present {
                                        net.toggle(keys_b.quad(&q)?, false)?;
                                    }
                                }
                                Err(ref e)
                                    if is_memory_budget_err(e) && !a_delta_to_b_base.is_empty() =>
                                {
                                    // Free 100% of remaining stage credit, retry this chunk
                                    // from `ci..take`, then replay the exact `replay_remaining`
                                    // prefix rows from `a.delta.ins` without duplicating work.
                                    replay_remaining = a_delta_to_b_base.len();
                                    let freed = (a_delta_to_b_base_cap as u64)
                                        .saturating_mul(size_of::<Key>() as u64);
                                    a_delta_to_b_base = Vec::new();
                                    a_delta_to_b_base_cap = 0;
                                    credit_freed_probe(freed);
                                    for retry_staged in &stack_buf[ci..take] {
                                        if drained & 0xFF == 0 {
                                            opts.check()?;
                                        }
                                        drained += 1;
                                        let rq = Perm::Gspo.to_quad(retry_staged);
                                        if !probe_contains(b, &rq)? {
                                            net.toggle(keys_b.quad(&rq)?, false)?;
                                        }
                                    }
                                    break;
                                }
                                Err(e) => return Err(e),
                            }
                        }
                    }
                    if a_delta_to_b_base_cap > 0 {
                        let freed =
                            (a_delta_to_b_base_cap as u64).saturating_mul(size_of::<Key>() as u64);
                        a_delta_to_b_base = Vec::new();
                        a_delta_to_b_base_cap = 0;
                        credit_freed_probe(freed);
                    }
                    if replay_remaining > 0 {
                        let mut replayed = 0usize;
                        let mut replay_scanned = 0u64;
                        for prev_ka in Delta::range(&a.delta.ins[gspo], prefix_a) {
                            if prev_ka >= k_a || replayed >= replay_remaining {
                                break;
                            }
                            replay_scanned += 1;
                            if replay_scanned & 0xFFF == 0 {
                                opts.check()?;
                            }
                            if !has_delta_slot(prev_ka) {
                                continue;
                            }
                            if has_a_dels && a.delta.del[gspo].contains(prev_ka) {
                                continue;
                            }
                            let mut prev_kb = [0u64; 4];
                            let mut prev_unmappable = false;
                            let mut prev_target_delta = false;
                            for c in 0..4 {
                                let id = Id(prev_ka[c]);
                                let mapped = match id.tag() {
                                    Tag::Vocab => base_map.lookup(id)?,
                                    Tag::Delta => translate_delta_a(id, net)?,
                                    _ => id,
                                };
                                if mapped.is_undef() {
                                    prev_unmappable = true;
                                    break;
                                }
                                if mapped.tag() == Tag::Delta {
                                    prev_target_delta = true;
                                }
                                prev_kb[c] = mapped.0;
                            }
                            if prev_unmappable || prev_target_delta {
                                continue;
                            }
                            let pq = Perm::Gspo.to_quad(&prev_kb);
                            if b.delta.ins[spo_idx].contains(&Perm::Spo.to_key(&pq)) {
                                continue;
                            }
                            replayed += 1;
                            if !probe_contains(b, &pq)? {
                                net.toggle(keys_b.quad(&pq)?, false)?;
                            }
                        }
                    }
                    opts.check()?;
                    let q = Perm::Gspo.to_quad(&k_b);
                    if !probe_contains(b, &q)? {
                        net.toggle(keys_b.quad(&q)?, false)?;
                    }
                }
            } else {
                let q = Perm::Gspo.to_quad(&k_b);
                if !probe_contains(b, &q)? {
                    net.toggle(keys_b.quad(&q)?, false)?;
                }
            }
        }

        if !u1_delta_probe_mode && !a_delta_to_b_base.is_empty() {
            sort_keys_checked(&mut a_delta_to_b_base, opts)?;
        }

        // Source `Tag::Delta` translation finishes with the prepass; drop its cache and
        // reuse its already-admitted key buffer in `ReverseTranslator` so probe mode
        // needs no duplicate scratch buffer allocation.
        drop(translate_delta_a);
        drop(delta_a_to_b);
        let mut reverse =
            ReverseTranslator::with_buf(a, b, opts, delta_key_buf, admitted_delta_key_buf);
        let mut read_b = 0u64;
        let u1_staged_len = a_delta_to_b_base.len();

        {
            let mut a_cursor = GspoCursor::new(a, prefix_a, opts);
            let mut b_cursor = GspoCursor::new(b, prefix_b, opts);
            let mut prev_regular_a: Option<Key> = None;
            let mut scanned_a = 0u64;

            // Pull the next monotonic regular translated key from `a` (no source or target
            // `Tag::Delta` slots), emitting unmappable removals directly in `a`'s ID space
            // and diverting base-to-delta rows to bounded staging / Universe 2 probes.
            let mut next_regular_a =
                |net: &mut Net<'_>, keys_b: &mut Keys<'_>| -> Result<Option<Key>> {
                    while let Some((k_a, from_ins)) = a_cursor.next_row()? {
                        scanned_a += 1;
                        if scanned_a & 0xFFF == 0 {
                            opts.check()?;
                        }
                        if from_ins && has_delta_slot(&k_a) {
                            continue;
                        }
                        debug_assert!(
                            !has_delta_slot(&k_a),
                            "base index row unexpectedly contains a Tag::Delta id"
                        );
                        read += 1;
                        let mut k_b = [0u64; 4];
                        let mut unmappable = false;
                        let mut target_has_delta = false;
                        for c in 0..4 {
                            let id = Id(k_a[c]);
                            let mapped = match id.tag() {
                                Tag::Vocab => base_map.lookup(id)?,
                                Tag::Delta => {
                                    unreachable!("source Tag::Delta rows are handled in prepass")
                                }
                                _ => id,
                            };
                            if mapped.is_undef() {
                                unmappable = true;
                                break;
                            }
                            if mapped.tag() == Tag::Delta {
                                target_has_delta = true;
                            }
                            k_b[c] = mapped.0;
                        }
                        if unmappable {
                            let q = Perm::Gspo.to_quad(&k_a);
                            net.toggle(keys_a.quad(&q)?, false)?;
                            continue;
                        }
                        if target_has_delta {
                            // Base-to-delta (or base-ID overlay-to-delta when `from_ins`):
                            // target tag is `Tag::Delta`, breaking monotonicity.
                            stage_or_probe_u2(
                                k_b,
                                u1_staged_len,
                                !from_ins,
                                true,
                                &mut a_to_b_delta,
                                &mut a_to_b_delta_cap,
                                &mut u2_exact_tail_used,
                                &mut u2_stage_has_base,
                                &mut u2_delta_probe_mode,
                                &mut u2_base_probe_mode,
                                keys_b,
                                net,
                            )?;
                            continue;
                        }
                        debug_assert!(
                            prev_regular_a.is_none_or(|p| p < k_b),
                            "regular translated GSPO keys must be strictly ascending"
                        );
                        prev_regular_a = Some(k_b);
                        return Ok(Some(k_b));
                    }
                    Ok(None)
                };

            // Pull the next Universe 1 key from `b` (no `Tag::Delta` slots). Unreachable
            // target delta rows are emitted directly as additions; reachable target delta
            // rows are skipped here and streamed directly from `b.delta.ins` in Universe 2.
            let mut next_u1_b = |net: &mut Net<'_>, keys_b: &mut Keys<'_>| -> Result<Option<Key>> {
                while let Some((k_b, from_ins)) = b_cursor.next_row()? {
                    read_b += 1;
                    if read_b & 0xFFF == 0 {
                        opts.check()?;
                    }
                    if from_ins && has_delta_slot(&k_b) {
                        if !base_map.b_delta_reachable.all_delta_slots_reachable(&k_b) {
                            let q = Perm::Gspo.to_quad(&k_b);
                            net.toggle(keys_b.quad(&q)?, true)?;
                        }
                        continue;
                    }
                    debug_assert!(
                        !has_delta_slot(&k_b),
                        "target base index row unexpectedly contains a Tag::Delta id"
                    );
                    return Ok(Some(k_b));
                }
                Ok(None)
            };

            // Universe 1 streaming merge: merge `(regular_a ∪ a_delta_to_b_base)` vs `u1_b`.
            let mut cur_reg_a = next_regular_a(net, &mut keys_b)?;
            let mut ea_idx = 0usize;
            let mut next_u1_a = |net: &mut Net<'_>, keys_b: &mut Keys<'_>| -> Result<Option<Key>> {
                match (cur_reg_a, a_delta_to_b_base.get(ea_idx).copied()) {
                    (None, None) => Ok(None),
                    (Some(ra), None) => {
                        cur_reg_a = next_regular_a(net, keys_b)?;
                        Ok(Some(ra))
                    }
                    (None, Some(ea)) => {
                        ea_idx += 1;
                        Ok(Some(ea))
                    }
                    (Some(ra), Some(ea)) => {
                        debug_assert_ne!(
                            ra, ea,
                            "regular and source-delta Universe 1 rows must be disjoint"
                        );
                        if ra < ea {
                            cur_reg_a = next_regular_a(net, keys_b)?;
                            Ok(Some(ra))
                        } else {
                            ea_idx += 1;
                            Ok(Some(ea))
                        }
                    }
                }
            };

            let emit_u1_b_only = |kb: Key,
                                  keys_b: &mut Keys<'_>,
                                  reverse: &mut ReverseTranslator<'_>,
                                  net: &mut Net<'_>|
             -> Result<()> {
                if u1_delta_probe_mode {
                    opts.check()?;
                    if let Some(ka) = reverse.translate_key(&kb, net)?
                        && has_delta_slot(&ka)
                        && a.delta.ins[gspo].contains(&ka)
                        && !(has_a_dels && a.delta.del[gspo].contains(&ka))
                    {
                        return Ok(());
                    }
                }
                let q = Perm::Gspo.to_quad(&kb);
                net.toggle(keys_b.quad(&q)?, true)
            };

            let mut cur_a = next_u1_a(net, &mut keys_b)?;
            let mut cur_b = next_u1_b(net, &mut keys_b)?;
            let mut steps = 0u64;
            while let (Some(ka), Some(kb)) = (cur_a, cur_b) {
                steps += 1;
                if steps & 0xFFFF == 0 {
                    opts.check()?;
                }
                match ka.cmp(&kb) {
                    std::cmp::Ordering::Equal => {
                        cur_a = next_u1_a(net, &mut keys_b)?;
                        cur_b = next_u1_b(net, &mut keys_b)?;
                    }
                    std::cmp::Ordering::Less => {
                        let q = Perm::Gspo.to_quad(&ka);
                        net.toggle(keys_b.quad(&q)?, false)?;
                        cur_a = next_u1_a(net, &mut keys_b)?;
                    }
                    std::cmp::Ordering::Greater => {
                        emit_u1_b_only(kb, &mut keys_b, &mut reverse, net)?;
                        cur_b = next_u1_b(net, &mut keys_b)?;
                    }
                }
            }
            while let Some(ka) = cur_a {
                steps += 1;
                if steps & 0xFFFF == 0 {
                    opts.check()?;
                }
                let q = Perm::Gspo.to_quad(&ka);
                net.toggle(keys_b.quad(&q)?, false)?;
                cur_a = next_u1_a(net, &mut keys_b)?;
            }
            while let Some(kb) = cur_b {
                steps += 1;
                if steps & 0xFFFF == 0 {
                    opts.check()?;
                }
                emit_u1_b_only(kb, &mut keys_b, &mut reverse, net)?;
                cur_b = next_u1_b(net, &mut keys_b)?;
            }
        }
        read += read_b;

        // Drop large source translation structures before Universe 2 while retaining only
        // the compact `b_delta_reachable` bitset.
        let b_delta_reachable = base_map.b_delta_reachable;
        drop(base_map.base_a_to_b);
        drop(a_delta_to_b_base);
        credit_freed_probe((a_delta_to_b_base_cap as u64).saturating_mul(size_of::<Key>() as u64));
        drop(keys_a);

        // Universe 2: stream reachable target delta rows directly from `b.delta.ins` (already
        // in GSPO order) without staging `b_delta_rows`.
        if b_delta_reachable.any || !a_to_b_delta.is_empty() {
            let mut b_u2_iter = Delta::range(&b.delta.ins[gspo], prefix_b);
            let mut u2_b_scanned = 0u64;
            let mut next_u2_b = || -> Result<Option<Key>> {
                for k_b in &mut b_u2_iter {
                    u2_b_scanned += 1;
                    if u2_b_scanned & 0xFFF == 0 {
                        opts.check()?;
                    }
                    if !has_delta_slot(k_b) {
                        continue;
                    }
                    if has_b_dels && b.delta.del[gspo].contains(k_b) {
                        continue;
                    }
                    if !b_delta_reachable.all_delta_slots_reachable(k_b) {
                        continue;
                    }
                    return Ok(Some(*k_b));
                }
                Ok(None)
            };

            if u2_base_probe_mode {
                // Source Universe 2 removals were already probed against `b.delta.ins`;
                // stream reachable target delta rows and probe `a` under live controls
                // (checking `a.delta.ins` directly for source `Tag::Delta` rows).
                while let Some(kb) = next_u2_b()? {
                    opts.check()?;
                    let present_in_a = match reverse.translate_key(&kb, net)? {
                        Some(ka) if has_delta_slot(&ka) => {
                            a.delta.ins[gspo].contains(&ka)
                                && !(has_a_dels && a.delta.del[gspo].contains(&ka))
                        }
                        Some(ka) => probe_contains(a, &Perm::Gspo.to_quad(&ka))?,
                        None => false,
                    };
                    if !present_in_a {
                        let q = Perm::Gspo.to_quad(&kb);
                        net.toggle(keys_b.quad(&q)?, true)?;
                    }
                }
            } else {
                // All live physical-base-to-delta rows are in `a_to_b_delta`. If
                // `u2_delta_probe_mode` spilled overlay rows (`a.delta.ins`, whether
                // delta-ID or post-compaction base-ID), check `a.delta.ins` directly
                // without ever opening a physical SPO `Preparation`.
                let emit_u2_b_only = |kb: Key,
                                      keys_b: &mut Keys<'_>,
                                      reverse: &mut ReverseTranslator<'_>,
                                      net: &mut Net<'_>|
                 -> Result<()> {
                    if u2_delta_probe_mode {
                        opts.check()?;
                        if let Some(ka) = reverse.translate_key(&kb, net)?
                            && a.delta.ins[gspo].contains(&ka)
                            && !(has_a_dels && a.delta.del[gspo].contains(&ka))
                        {
                            return Ok(());
                        }
                    }
                    let q = Perm::Gspo.to_quad(&kb);
                    net.toggle(keys_b.quad(&q)?, true)
                };
                sort_keys_checked(&mut a_to_b_delta, opts)?;
                let mut ia = 0usize;
                let mut cur_b = next_u2_b()?;
                let mut steps = 0u64;
                while ia < a_to_b_delta.len()
                    && let Some(kb) = cur_b
                {
                    steps += 1;
                    if steps & 0xFFFF == 0 {
                        opts.check()?;
                    }
                    match a_to_b_delta[ia].cmp(&kb) {
                        std::cmp::Ordering::Equal => {
                            ia += 1;
                            cur_b = next_u2_b()?;
                        }
                        std::cmp::Ordering::Less => {
                            let q = Perm::Gspo.to_quad(&a_to_b_delta[ia]);
                            net.toggle(keys_b.quad(&q)?, false)?;
                            ia += 1;
                        }
                        std::cmp::Ordering::Greater => {
                            emit_u2_b_only(kb, &mut keys_b, &mut reverse, net)?;
                            cur_b = next_u2_b()?;
                        }
                    }
                }
                for k in &a_to_b_delta[ia..] {
                    steps += 1;
                    if steps & 0xFFFF == 0 {
                        opts.check()?;
                    }
                    let q = Perm::Gspo.to_quad(k);
                    net.toggle(keys_b.quad(&q)?, false)?;
                }
                while let Some(kb) = cur_b {
                    steps += 1;
                    if steps & 0xFFFF == 0 {
                        opts.check()?;
                    }
                    emit_u2_b_only(kb, &mut keys_b, &mut reverse, net)?;
                    cur_b = next_u2_b()?;
                }
            }
        }

        opts.check()?;
        Ok(read)
    })
}

/// Keep the vocabulary keys for history so a comparison never has to
/// materialize a second copy of each term as RDF and then encode it again.
pub(super) fn compare_change_keys(
    a: &Snapshot,
    b: &Snapshot,
    o: &DiffOptions,
    admission: Option<DiffAdmission<'_>>,
) -> Result<Vec<(QuadKey, bool)>> {
    let mut net = Net {
        admission,
        map: FxHashMap::default(),
        opts: o,
        readable: FxHashMap::default(),
        tally: None,
    };
    compare_states(a, b, &mut net)?;
    o.over(net.map.len() as u64)?;
    // Reserve the output while the map is still live. The history writer
    // can also reorder it into a second vector when encoding a record.
    net.grow(
        net.map
            .len()
            .saturating_mul(2 * size_of::<(QuadKey, bool)>()),
    )?;
    Ok(net.map.into_iter().collect())
}

/// The net changes from state `a` to state `b`, removals first, each by graph, subject,
/// predicate and object. A state comparison under `o`'s budget and deadline (a write
/// preview of a bulk write).
pub(super) fn compare_changes(
    a: &Snapshot,
    b: &Snapshot,
    o: &DiffOptions,
) -> Result<Vec<(DiffOp, Quad)>> {
    let mut changes = compare_change_keys(a, b, o, None)?;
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
    let mut keys = Keys::with_admission(&a.generation, net.admission);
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
            if read & 0xFFFF == 0 {
                net.opts.check()?;
            }
            let q = Perm::Spo.to_quad(k);
            if gid.is_some_and(|g| q[3] != g) || seen.contains(k) {
                continue;
            }
            net.grow(128)?;
            seen.insert(*k);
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
        if o.graphs.as_ref().is_some_and(|a| !a.reads_everything())
            && self.has_potential_evidence_visibility()
        {
            return Ok(None);
        }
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
            history_charge: None,
            ..to.clone()
        };
        let mut net = Net {
            admission: None,
            map: FxHashMap::default(),
            opts: o,
            readable: FxHashMap::default(),
            tally: None,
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
        self.diff_inner(from, to, o, None, None)
    }

    /// Like [`diff`](Self::diff), binding evidence-visibility and state-dependent triple
    /// masks through the caller's controlled [`Preparation`](crate::access::Preparation).
    pub fn diff_controlled(
        &self,
        from: &At,
        to: &At,
        o: &DiffOptions,
        preparation: &crate::access::Preparation,
    ) -> Result<Diff> {
        self.diff_inner(from, to, o, None, Some(preparation))
    }

    /// Run a diff with a caller that admits the staging it keeps alive.
    pub fn diff_with_admission(
        &self,
        from: &At,
        to: &At,
        o: &DiffOptions,
        admission: Option<DiffAdmission<'_>>,
    ) -> Result<Diff> {
        self.diff_inner(from, to, o, admission, None)
    }

    fn diff_inner(
        &self,
        from: &At,
        to: &At,
        o: &DiffOptions,
        admission: Option<DiffAdmission<'_>>,
        preparation: Option<&crate::access::Preparation>,
    ) -> Result<Diff> {
        let wo = crate::guard::WriteOptions {
            cancel: o.cancel.clone(),
            cancellation: o.cancellation.clone(),
            deadline: o.deadline,
            ..Default::default()
        };
        let head = self.head_commit_until(&wo)?;
        self.failpoint("diff-after-head");
        let rf = self.resolve_in(from, head, &wo)?;
        let rt = self.resolve_in(to, head, &wo)?;
        let (a, b) = (rf.commit.seq, rt.commit.seq);
        let (lo, hi) = (a.min(b), a.max(b));
        let mut net = Net {
            admission,
            map: FxHashMap::default(),
            opts: o,
            readable: FxHashMap::default(),
            tally: None,
        };
        let (mut log_changes, mut compared) = (0u64, 0u64);
        let mut method = DiffMethod::Same;
        // protections that depend on the data (classes, patterns, or support-aware
        // projection visibility): the difference of the two states as the view sees
        // them, so that triples whose visibility changed count too
        let evidence_vis = self.has_potential_evidence_visibility();
        let data_view = o.graphs.as_ref().filter(|a| {
            a.triples
                .as_ref()
                .is_some_and(|t| t.hides() && !t.state_independent())
                || (evidence_vis && !a.reads_everything())
        });
        if let Some(view) = data_view
            && (lo != hi || evidence_vis)
        {
            let fallback_prep = if preparation.is_none()
                && (o.cancel.is_some() || o.cancellation.is_some() || o.deadline.is_some())
            {
                Some(crate::access::Preparation::for_query_controls(
                    &crate::sparql::QueryOptions::default(),
                    o.deadline,
                    o.cancel.clone(),
                    o.cancellation.clone(),
                )?)
            } else {
                None
            };
            let active_prep = preparation.or(fallback_prep.as_ref());
            let mask_pair =
                |sa: &Arc<Snapshot>, sb: &Arc<Snapshot>, net: &mut Net<'_>| -> Result<u64> {
                    if let Some(prep) = active_prep {
                        let pa = view.masked_controlled_read_only(sa, prep)?;
                        let pb = view.masked_controlled_read_only(sb, prep)?;
                        compare_states(pa.query_input().0, pb.query_input().0, net)
                    } else {
                        let (ma, mb) = (view.bound(sa).masked(sa)?, view.bound(sb).masked(sb)?);
                        compare_states(&ma, &mb, net)
                    }
                };
            let (at_lo, seq_lo, at_hi, seq_hi) = if a <= b {
                (from, rf.commit.seq, to, rt.commit.seq)
            } else {
                (to, rt.commit.seq, from, rf.commit.seq)
            };
            if lo == hi {
                let (sa, _) = self.diff_snapshot_at(at_lo, seq_lo, o, active_prep)?;
                let (sb, _) = self.diff_snapshot_at(at_hi, seq_hi, o, active_prep)?;
                let ka = sa.evidence_visibility_key();
                let kb = sb.evidence_visibility_key();
                if ka != kb || ka.as_deref() == Some("unavailable") {
                    for (r, at) in [(&rf, from), (&rt, to)] {
                        self.check_readable_until(r, at, &wo)?;
                    }
                    method = DiffMethod::Compare;
                    compared += mask_pair(&sa, &sb, &mut net)?;
                }
            } else {
                for (r, at) in [(&rf, from), (&rt, to)] {
                    self.check_readable_until(r, at, &wo)?;
                }
                method = DiffMethod::Compare;
                let (sa, _) = self.diff_snapshot_at(at_lo, seq_lo, o, active_prep)?;
                let (sb, _) = self.diff_snapshot_at(at_hi, seq_hi, o, active_prep)?;
                compared += mask_pair(&sa, &sb, &mut net)?;
            }
        } else if lo != hi
            && let Some(n) = self.diff_via_change_log(
                &rf,
                from,
                &rt,
                to,
                head.seq,
                o,
                &wo,
                preparation,
                &mut net,
            )?
        {
            // a state the generations no longer hold, or a bulk commit between them:
            // the change log has every commit's changes
            method = DiffMethod::Log;
            log_changes += n;
        } else if lo != hi {
            if self.root.is_some() {
                // both ends must be readable, whatever path leads between them
                for (r, at) in [(&rf, from), (&rt, to)] {
                    self.check_readable_until(r, at, &wo)?;
                }
                let steps = self.diff_plan_until(lo, hi, head.seq, &wo)?;
                method = DiffMethod::Log;
                for step in steps {
                    match step {
                        Step::Log {
                            generation,
                            after,
                            through,
                        } => {
                            log_changes +=
                                self.diff_log(generation, after, through, o, &wo, &mut net)?;
                        }
                        Step::Compare { a, b } => {
                            method = DiffMethod::Compare;
                            compared += self.diff_compare(a, b, o, preparation, &mut net)?;
                        }
                    }
                }
            } else {
                method = DiffMethod::Compare;
                let (sa, _) = self.diff_snapshot_at(&At::Commit(lo), lo, o, preparation)?;
                let (sb, _) = self.diff_snapshot_at(&At::Commit(hi), hi, o, preparation)?;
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
        self.changed_ids_with_admission(after, to, graphs, o, None)
    }

    /// Read changed IDs while the caller admits the high-water mark of live staging.
    pub fn changed_ids_with_admission(
        &self,
        after: u64,
        to: &Snapshot,
        graphs: &[Id],
        o: &DiffOptions,
        admission: Option<DiffAdmission<'_>>,
    ) -> Result<Option<Vec<IdChange>>> {
        let Some(admit) = admission else {
            return self.changed_ids_metered(after, to, graphs, o, None, &|_| {});
        };
        let live = std::cell::Cell::new(0u64);
        let peak = std::cell::Cell::new(0u64);
        let admit_peak = |bytes: u64| -> Result<()> {
            let next = live.get().checked_add(bytes).ok_or_else(|| {
                Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: u64::MAX,
                    requested: u64::MAX,
                })
            })?;
            let high = peak.get();
            if next > high {
                admit(next - high)?;
                peak.set(next);
            }
            live.set(next);
            Ok(())
        };
        let release_live = |bytes: u64| {
            live.set(live.get().saturating_sub(bytes));
        };
        self.changed_ids_metered(after, to, graphs, o, Some(&admit_peak), &release_live)
    }

    /// Read changed IDs with admission for simultaneous allocations and return
    /// temporary table credit as each backing is freed. The caller owns the
    /// remaining vector credit and releases it on error or after consuming the result.
    #[doc(hidden)]
    pub fn changed_ids_metered(
        &self,
        after: u64,
        to: &Snapshot,
        graphs: &[Id],
        o: &DiffOptions,
        admission: Option<DiffAdmission<'_>>,
        release: &dyn Fn(u64),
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
        let control = DiffCursorControl::new(o, admission, release);
        // The plan and the open share one hold of the history lock, so a collection
        // cannot remove the generation between them. Read `live.commit` directly from
        // the lock-free published snapshot so immutable snapshot readers never block
        // or deadlock on the writer mutex.
        let (generation, entry, file) = {
            let hist = self.history.as_ref().expect("checked above");
            let live = self.snapshot();
            let current = commit::generation_number(&live.generation.name);
            let head = live.commit;
            let mut h = crate::budgeted::Control::lock(&control, hist)?;
            if plan(&retained_logs(&h, current, head), after, to.commit) != [whole] {
                return Ok(None);
            }
            let Some(entry) = h.gens.get(&no).cloned() else {
                return Ok(None);
            };
            let generation = if no == current {
                if !Arc::ptr_eq(&live.generation, &to.generation) {
                    return Ok(None);
                }
                live.generation.clone()
            } else {
                // Only an already-open retained generation can match `to.generation` by
                // pointer; return `None` before authenticating or opening from disk when
                // the range cannot be reused.
                let Some(pos) = h
                    .open
                    .iter()
                    .position(|(n, g)| *n == no && Arc::ptr_eq(g, &to.generation))
                else {
                    return Ok(None);
                };
                control.with_external_scope(|| {
                    branching::readonly::authenticate_retained_generation(
                        self,
                        &entry,
                        &crate::budgeted::Control::read_limit(&control),
                        to.commit,
                    )
                })?;
                // Authentication buffers have dropped; return any remaining auth credit.
                control.release_all();
                let e = h.open.remove(pos);
                let g = e.1.clone();
                h.open.insert(0, e);
                crate::budgeted::Control::check(&control, 0)?;
                g
            };
            let file = File::open(entry.dir.join("wal.log"))?;
            (generation, entry, file)
        };
        let path = entry.dir.join("wal.log");
        // Look up the starting WAL position under the caller's controls; never trigger
        // an unlimited `WalIndex::scan` on a missing index.
        let from = {
            let ix = crate::budgeted::Control::lock(&control, &generation.wal_index)?;
            ix.as_ref()
                .map(|ix| ix.floor(after))
                .unwrap_or(super::wal::WalPoint {
                    seq: entry.base.seq,
                    offset: 0,
                })
        };
        let io_cap = control.choose_io_capacity()?;
        let mut cursor = super::wal::WalCursor::from_file_with_capacity(file, &path, from, io_cap)?;
        debug_assert_eq!(cursor.buffer_bytes(), control.charged.get());

        struct TableCreditGuard<'a> {
            release: &'a dyn Fn(u64),
            bytes: u64,
        }
        impl Drop for TableCreditGuard<'_> {
            fn drop(&mut self) {
                if self.bytes > 0 {
                    (self.release)(self.bytes);
                }
            }
        }
        let mut table_credit = TableCreditGuard { release, bytes: 0 };
        let mut net: hashbrown::HashMap<[Id; 4], bool, rustc_hash::FxBuildHasher> =
            hashbrown::HashMap::default();
        let mut table_capacity = 0;
        walk_wal_with(&mut cursor, after, to.commit, o, &control, &mut |op, q| {
            if !graphs.contains(&q[3]) || net.remove(&q).is_some() {
                return Ok(());
            }
            if let Some(admit) = admission
                && net.len() == net.capacity()
            {
                use sparkles_budget::sizes::{table_bytes_for, table_grown};
                // Hashbrown reports live entries plus remaining insertion growth.
                // Keep the full backing capacity separately because deletes can
                // leave tombstones and reduce the reported capacity.
                let wanted = net.len() + 1;
                // Hashbrown clears tombstones in place when the live entries plus
                // this insert fit in half the allocated table.
                if wanted <= table_capacity / 2 {
                    net.reserve(1);
                } else {
                    let capacity = table_grown(table_capacity, table_capacity, 1);
                    let needed = table_bytes_for::<IdChange>(capacity) as u64;
                    admit(needed)?;
                    net.reserve(1);
                    debug_assert_eq!(net.capacity(), capacity);
                    let old_bytes = std::mem::replace(&mut table_credit.bytes, needed);
                    if old_bytes > 0 {
                        release(old_bytes);
                    }
                    table_capacity = capacity;
                }
            }
            net.insert(q, op == WAL_INSERT);
            if net.len() & 0xFFFF == 0 {
                o.over(net.len() as u64)?;
            }
            Ok(())
        })?;
        drop(cursor);
        control.release_all();
        o.check()?;
        o.over(net.len() as u64)?;
        let vec_bytes = (net.len() as u64).saturating_mul(size_of::<IdChange>() as u64);
        if let Some(admit) = admission {
            admit(vec_bytes)?;
        }
        let mut vec_credit = TableCreditGuard {
            release,
            bytes: if admission.is_some() { vec_bytes } else { 0 },
        };
        let mut changes = Vec::with_capacity(net.len());
        changes.extend(net);
        drop(table_credit);
        o.check()?;
        changes.sort_unstable_by_key(|(q, added)| (*added, [q[3].0, q[0].0, q[1].0, q[2].0]));
        o.check()?;
        vec_credit.bytes = 0;
        Ok(Some(changes))
    }

    /// The changes between two commits from the change log, when the write-ahead logs
    /// cannot give them all (an end is no longer readable, or a bulk commit lies between
    /// them) and the change log records every commit between them. `None` otherwise.
    #[allow(clippy::too_many_arguments)]
    fn diff_via_change_log(
        &self,
        rf: &Resolved,
        from: &At,
        rt: &Resolved,
        to: &At,
        head_seq: u64,
        o: &DiffOptions,
        wo: &crate::guard::WriteOptions,
        preparation: Option<&crate::access::Preparation>,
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
                let end_readable = |r: &Resolved, at: &At| -> Result<bool> {
                    match self.check_readable_until(r, at, wo) {
                        Ok(()) => Ok(true),
                        Err(e @ (Error::Cancelled | Error::Timeout)) => Err(e),
                        Err(_) => Ok(false),
                    }
                };
                end_readable(rf, from)?
                    && end_readable(rt, to)?
                    && self
                        .diff_plan_until(lo, hi, head_seq, wo)?
                        .iter()
                        .all(|s| matches!(s, Step::Log { .. }))
            }
            None => {
                let end_readable = |seq: u64| -> Result<bool> {
                    match self.diff_snapshot_at(&At::Commit(seq), seq, o, preparation) {
                        Ok(_) => Ok(true),
                        Err(e @ (Error::Cancelled | Error::Timeout)) => Err(e),
                        Err(_) => Ok(false),
                    }
                };
                end_readable(lo)? && end_readable(hi)?
            }
        };
        if readable {
            return Ok(None);
        }
        log.flush_until(false, wo)?;
        let mut filter = super::changelog::LogFilter::default();
        if let Some(g) = &o.graph {
            filter.keys[0] = Some(vec![graph_key(g)]);
        }
        // A complete interval alternates adds and removes for each stored key.
        // Fold while scanning, but keep the result private until we know there
        // are no gaps. A partial interval need not alternate and must leave
        // the fallback comparison's Net untouched.
        let mut found = LogStaging::default();
        let mut changes = 0u64;
        let mut n = 0u64;
        let mut check = || {
            n += 1;
            if n & 0xFF == 0 { o.check() } else { Ok(()) }
        };
        let holes = log.scan_with_control(
            lo + 1,
            hi,
            &filter,
            false,
            true,
            false,
            Some(wo),
            None,
            &mut check,
            None,
            &mut |_, add, k| {
                changes += 1;
                found.toggle(k, add, net)?;
                Ok(true)
            },
        )?;
        if !holes.is_empty() {
            return Ok(None);
        }
        for (k, add) in found.keys {
            net.toggle(k, add)?;
        }
        Ok(Some(changes))
    }

    fn diff_snapshot_at(
        &self,
        orig_at: &At,
        seq: u64,
        o: &DiffOptions,
        preparation: Option<&crate::access::Preparation>,
    ) -> Result<(Arc<Snapshot>, Resolved)> {
        o.check()?;
        let fallback = DiffCursorControl::new(o, None, &|_| {});
        let control: &dyn crate::history::ReadControl = match preparation {
            Some(prep) => prep,
            None => &fallback,
        };
        let (snap, resolved, _) =
            self.snapshot_at_inner_mode(&At::Commit(seq), control, None, true)?;
        let snap = snap.asserted();
        let needs_pin =
            (!matches!(orig_at, At::Head) || snap.historical) && self.configuration_activated();
        let snap = if needs_pin {
            let pin_at = if matches!(orig_at, At::Head) {
                At::Commit(resolved.commit.seq)
            } else {
                orig_at.clone()
            };
            let prep = control.temporary(crate::evidence::resolve::MEMORY_BYTES)?;
            let (pinned, _held) =
                self.pin_historical_evidence(self, &pin_at, resolved.commit.seq, snap, &prep)?;
            pinned
        } else {
            snap
        };
        Ok((snap, resolved))
    }

    /// `HistoryGone` unless some retained generation covers the resolved commit, waiting
    /// for the history lock under `o`.
    fn check_readable_until(
        &self,
        r: &Resolved,
        at: &At,
        o: &crate::guard::WriteOptions,
    ) -> Result<()> {
        o.check()?;
        let Some(hist) = &self.history else {
            return Ok(());
        };
        let current = commit::generation_number(&self.snapshot().generation.name);
        let h = crate::budgeted::Control::lock(o, hist)?;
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
        let head = self.head_commit().seq;
        self.diff_plan_until(lo, hi, head, &crate::guard::WriteOptions::default())
    }

    pub(super) fn diff_plan_until(
        &self,
        lo: u64,
        hi: u64,
        head_seq: u64,
        o: &crate::guard::WriteOptions,
    ) -> Result<Vec<Step>> {
        o.check()?;
        let Some(hist) = &self.history else {
            return Ok(vec![Step::Compare { a: lo, b: hi }]);
        };
        let live = self.snapshot();
        let current = commit::generation_number(&live.generation.name);
        let cut = head_seq.max(live.commit);
        let h = crate::budgeted::Control::lock(o, hist)?;
        Ok(plan(&retained_logs(&h, current, cut), lo, hi))
    }

    /// Atomically verify that `after` and at least `after + 1` lie inside one contiguous
    /// reconstructable generation range, plan the commits through `max_last` (clamped to
    /// that range and the sampled head), verify that no `Compare` step bridges multiple
    /// commits, and open every planned generation log under the same history lock.
    ///
    /// Returns `Ok(Err(seq))` with the first unreadable commit (`after` or `after + 1`) when
    /// retained generations do not cover `after + 1`.
    pub(super) fn plan_and_open_changes_until(
        &self,
        after: u64,
        max_last: u64,
        o: &crate::guard::WriteOptions,
    ) -> Result<std::result::Result<(u64, Vec<OpenedStep>), u64>> {
        o.check()?;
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
            let mut h = crate::budgeted::Control::lock(o, hist)?;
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
                o.check()?;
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
            o.check()?;
            match step {
                PendingStep::Log {
                    generation_no,
                    opened,
                    after: a,
                    through,
                } => {
                    let (generation, cursor) = self.log_cursor_until(opened, a, o)?;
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
    /// lies in `min_seq..=max_seq` across retained generations up to `head_commit`
    /// in ascending sequence order, polling `check` before each generation and on every WAL transaction and stopping
    /// as soon as `frame_seq > max_seq` or `visit` returns `Ok(false)`.
    ///
    /// When `need_payload` is `false`, inspects only the 33-byte frame header `(seq, follows)`
    /// without decoding or allocating frame operations.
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
                        let (_, proven_through) = self.history_generation_with_proven(
                            &mut h,
                            no,
                            current,
                            &live,
                            &entry,
                            capped_end,
                            &read_limit,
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
        self.open_log_until(no, after, &crate::guard::WriteOptions::default())
    }

    fn open_log_until(
        &self,
        no: u32,
        after: u64,
        o: &crate::guard::WriteOptions,
    ) -> Result<(Arc<Generation>, super::wal::WalCursor)> {
        o.check()?;
        let hist = self.history.as_ref().expect("a persistent store");
        let opened = {
            let live = self.snapshot();
            let current = commit::generation_number(&live.generation.name);
            let mut h = crate::budgeted::Control::lock(o, hist)?;
            self.retained_log(&mut h, no, current, &live)?
        };
        let Some(opened) = opened else {
            return Err(Error::Corrupt(format!(
                "generation {no} was collected while it was read; retry"
            )));
        };
        self.log_cursor_until(opened, after, o)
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
    fn log_cursor_until(
        &self,
        (generation, entry, file): RetainedLog,
        after: u64,
        o: &crate::guard::WriteOptions,
    ) -> Result<(Arc<Generation>, super::wal::WalCursor)> {
        o.check()?;
        let path = entry.dir.join("wal.log");
        let from = {
            let mut ix = crate::budgeted::Control::lock(o, &generation.wal_index)?;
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
        wo: &crate::guard::WriteOptions,
        net: &mut Net<'_>,
    ) -> Result<u64> {
        let (generation, mut cursor) = self.open_log_until(no, after, wo)?;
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
            if net.admission.is_some() && !local.contains_key(&q) {
                net.grow(160)?;
            }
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
        let mut keys = Keys::with_admission(&generation, net.admission);
        for (q, added) in local {
            net.toggle(keys.quad(&q)?, added)?;
        }
        Ok(changes)
    }

    /// The changes of commit `seq` under `o`, found by comparing its state with the one
    /// before it. The counts are exact however many there are, and the changes are kept
    /// while there are at most `keep` (0: no limit). `o` has no limit of its own.
    pub(super) fn count_commit_changes(
        &self,
        seq: u64,
        keep: u64,
        o: &DiffOptions,
    ) -> Result<Counted> {
        debug_assert_eq!(o.max_quads, 0);
        let mut net = Net {
            admission: None,
            map: FxHashMap::default(),
            opts: o,
            readable: FxHashMap::default(),
            tally: Some(Tally {
                added: 0,
                removed: 0,
                keep,
            }),
        };
        self.diff_compare(seq - 1, seq, o, None, &mut net)?;
        o.check()?;
        let Net { map, tally, .. } = net;
        let Tally { added, removed, .. } = tally.expect("set above");
        Ok(Counted {
            added,
            removed,
            changes: (keep == 0 || added + removed <= keep).then_some(map),
        })
    }

    fn diff_compare(
        &self,
        a: u64,
        b: u64,
        o: &DiffOptions,
        preparation: Option<&crate::access::Preparation>,
        net: &mut Net<'_>,
    ) -> Result<u64> {
        let (sa, _) = self.diff_snapshot_at(&At::Commit(a), a, o, preparation)?;
        let (sb, _) = self.diff_snapshot_at(&At::Commit(b), b, o, preparation)?;
        compare_states(&sa, &sb, net)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_log_keys_reuse_admission_across_churn() {
        let charged = std::cell::Cell::new(0);
        let admit = |bytes| {
            charged.set(charged.get() + bytes);
            Ok(())
        };
        let net = Net {
            admission: Some(&admit),
            map: Default::default(),
            opts: &DiffOptions::default(),
            readable: Default::default(),
            tally: None,
        };
        let mut staging = LogStaging::default();
        for i in 1..=100u8 {
            let key: QuadKey = std::array::from_fn(|_| Arc::from([i]));
            staging.toggle(&key, true, &net).unwrap();
            staging.toggle(&key, false, &net).unwrap();
        }
        assert!(staging.keys.is_empty());
        assert_eq!(charged.get(), 256 + 4);
    }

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

    #[test]
    fn changed_ids_metered_cancels_mid_wal_crc_and_before_after_without_index() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            &dir.path().join("db"),
            StoreOptions {
                bulk_threshold: 100_000,
                ..Default::default()
            },
        )
        .unwrap();
        let mut body = String::from("INSERT DATA { ");
        for i in 0..4_500 {
            body.push_str(&format!("<urn:s{i}> <urn:p> <urn:o{i}> . "));
        }
        body.push('}');
        crate::sparql::update::update(&store, &body, &Default::default()).unwrap();
        let after = store.snapshot().commit;
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:after> <urn:p> <urn:o> }",
            &Default::default(),
        )
        .unwrap();
        let head = store.snapshot();
        // Force the missing-index path so commit 1 (before `after`) is read while seeking.
        *head.generation.wal_index.lock() = None;

        let flag = Arc::new(AtomicBool::new(false));
        let chunks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let diff_opts = DiffOptions {
            cancellation: Some(crate::task::Cancellation::from_flags([flag.clone()])),
            ..Default::default()
        };
        let observer = {
            let flag = flag.clone();
            let chunks = chunks.clone();
            Arc::new(move |seq: u64, _processed: usize, _total: usize| {
                if seq == after {
                    chunks.fetch_add(1, Ordering::Relaxed);
                    flag.store(true, Ordering::Relaxed);
                }
            })
        };
        let res = commit::with_wal_crc_observer(observer, || {
            store.changed_ids_metered(
                after,
                &head,
                &[Id::DEFAULT_GRAPH],
                &diff_opts,
                None,
                &|_| {},
            )
        });
        assert!(
            matches!(res, Err(Error::Cancelled)),
            "expected mid-CRC cancellation before `after`, got {res:?}"
        );
        assert_eq!(
            chunks.load(Ordering::Relaxed),
            1,
            "CRC verification must stop after the first 64 KiB chunk once cancelled"
        );
    }

    #[test]
    fn changed_ids_metered_honors_cancellation_waiting_for_wal_index_lock() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap());
        let before = store.snapshot().commit;
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:s> <urn:p> <urn:o> }",
            &Default::default(),
        )
        .unwrap();
        let head = store.snapshot();

        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let generation = head.generation.clone();
        let holder = std::thread::spawn(move || {
            let _guard = generation.wal_index.lock();
            let _ = locked_tx.send(());
            let _ = release_rx.recv_timeout(std::time::Duration::from_secs(10));
        });
        locked_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();

        let (res_tx, res_rx) = std::sync::mpsc::channel();
        let store_c = Arc::clone(&store);
        let head_c = head.clone();
        std::thread::spawn(move || {
            let opts = DiffOptions {
                deadline: Some(Instant::now() + std::time::Duration::from_millis(50)),
                ..Default::default()
            };
            let res = store_c.changed_ids_metered(
                before,
                &head_c,
                &[Id::DEFAULT_GRAPH],
                &opts,
                None,
                &|_| {},
            );
            let _ = res_tx.send(res);
        });
        let got = res_rx.recv_timeout(std::time::Duration::from_secs(2));
        let _ = release_tx.send(());
        holder.join().unwrap();
        let res = got.expect("changed_ids_metered must not hang on held wal_index mutex");
        assert!(
            matches!(res, Err(Error::Timeout)),
            "expected Timeout while waiting for wal_index, got {res:?}"
        );
    }

    #[test]
    fn changed_ids_metered_honors_cancel_and_admission_in_retained_auth() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            &dir.path().join("db"),
            StoreOptions {
                bulk_threshold: 100_000,
                ..Default::default()
            },
        )
        .unwrap();
        store
            .set_retention(crate::history::Retention {
                keep_commits: Some(100),
                keep_age_ms: None,
                max_bytes: None,
            })
            .unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:a> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        let after = store.snapshot().commit;
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:b> <urn:p> 2 }",
            &Default::default(),
        )
        .unwrap();
        let pre_compact_snap = store.snapshot();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:c> <urn:p> 3 }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:d> <urn:p> 4 }",
            &Default::default(),
        )
        .unwrap();
        // Materialize commit 2 (strictly before gen 2's base at commit 3) so the
        // retained non-current generation sits in `h.open`.
        let (retained_snap, _) = store
            .snapshot_at(&At::Commit(pre_compact_snap.commit), &Default::default())
            .unwrap();
        assert_ne!(
            commit::generation_number(&retained_snap.generation.name),
            commit::generation_number(&store.snapshot().generation.name),
            "retained_snap must belong to a retained non-current generation"
        );
        let gen_no = commit::generation_number(&retained_snap.generation.name);
        let gen_dir = store
            .history
            .as_ref()
            .unwrap()
            .lock()
            .gens
            .get(&gen_no)
            .unwrap()
            .dir
            .clone();

        // 1. Healthy retained snapshot succeeds and returns exact live credit.
        let live = std::cell::Cell::new(0u64);
        let admit = |bytes: u64| {
            live.set(live.get().saturating_add(bytes));
            Ok(())
        };
        let release = |bytes: u64| live.set(live.get().saturating_sub(bytes));
        let ok_changes = store
            .changed_ids_metered(
                after,
                &retained_snap,
                &[Id::DEFAULT_GRAPH],
                &DiffOptions::default(),
                Some(&admit),
                &release,
            )
            .unwrap()
            .expect("retained open generation should serve changed_ids_metered");
        assert_eq!(ok_changes.len(), 1);
        assert_eq!(
            live.get(),
            (ok_changes.capacity() * size_of::<IdChange>()) as u64
        );

        // Tamper commit.json so any uncontrolled entry into authenticate_retained_generation
        // fails with Error::Corrupt instead of honoring memory/cancellation controls.
        let commit_path = gen_dir.join("commit.json");
        let saved_commit = std::fs::read(&commit_path).unwrap();
        std::fs::write(&commit_path, b"{corrupt").unwrap();

        // 2. Tight memory admission must reject inside retained auth before reading commit.json.
        let tight_live = std::cell::Cell::new(0u64);
        let tight_limit = 512u64;
        let tight_admit = |bytes: u64| {
            let next = tight_live.get().saturating_add(bytes);
            if next > tight_limit {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: tight_limit,
                    requested: next,
                }));
            }
            tight_live.set(next);
            Ok(())
        };
        let tight_release = |bytes: u64| tight_live.set(tight_live.get().saturating_sub(bytes));
        let budget_err = store
            .changed_ids_metered(
                after,
                &retained_snap,
                &[Id::DEFAULT_GRAPH],
                &DiffOptions::default(),
                Some(&tight_admit),
                &tight_release,
            )
            .expect_err("tight memory cap must reject inside retained generation auth");
        assert!(
            matches!(budget_err, Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Memory),
            "expected Memory BudgetExceeded in retained auth, got {budget_err:?}"
        );
        assert_eq!(tight_live.get(), 0);

        // 3. Cancellation triggered during retained auth's first admission must stop before commit.json.
        let flag = Arc::new(AtomicBool::new(false));
        let cancel_live = std::cell::Cell::new(0u64);
        let cancel_admit = |bytes: u64| {
            cancel_live.set(cancel_live.get().saturating_add(bytes));
            flag.store(true, Ordering::Relaxed);
            Ok(())
        };
        let cancel_release = |bytes: u64| cancel_live.set(cancel_live.get().saturating_sub(bytes));
        let cancel_opts = DiffOptions {
            cancellation: Some(crate::task::Cancellation::from_flags([flag.clone()])),
            ..Default::default()
        };
        let cancel_err = store
            .changed_ids_metered(
                after,
                &retained_snap,
                &[Id::DEFAULT_GRAPH],
                &cancel_opts,
                Some(&cancel_admit),
                &cancel_release,
            )
            .expect_err("cancellation inside retained auth must fail with Cancelled");
        assert!(
            matches!(cancel_err, Error::Cancelled),
            "expected Cancelled inside retained auth, got {cancel_err:?}"
        );
        assert_eq!(cancel_live.get(), 0);

        // 4. A pre-compaction snapshot whose Arc is not in `h.open` returns Ok(None) without
        //    entering retained authentication.
        let pre_res = store
            .changed_ids_metered(
                after,
                &pre_compact_snap,
                &[Id::DEFAULT_GRAPH],
                &DiffOptions::default(),
                Some(&tight_admit),
                &tight_release,
            )
            .expect("unreusable pre-compaction snapshot must return Ok(None), not authenticate");
        assert!(pre_res.is_none());
        assert_eq!(tight_live.get(), 0);

        std::fs::write(&commit_path, saved_commit).unwrap();
    }

    #[test]
    fn changed_ids_metered_cancels_after_crc_of_final_short_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            &dir.path().join("db"),
            StoreOptions {
                bulk_threshold: 100_000,
                ..Default::default()
            },
        )
        .unwrap();
        let before = store.snapshot().commit;
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:s1> <urn:p> 1 . <urn:s2> <urn:p> 2 }",
            &Default::default(),
        )
        .unwrap();
        let head = store.snapshot();

        let flag = Arc::new(AtomicBool::new(false));
        let live = std::cell::Cell::new(0u64);
        let saw_crc = Arc::new(AtomicBool::new(false));
        let observer = {
            let saw_crc = saw_crc.clone();
            Arc::new(move |_seq: u64, processed: usize, total: usize| {
                if processed == total {
                    saw_crc.store(true, Ordering::Relaxed);
                }
            })
        };
        let admit = |bytes: u64| {
            live.set(live.get().saturating_add(bytes));
            // Trigger cancellation only after the final transaction's CRC has completed
            // (when `net` admits its first hash table backing for the 2 remaining quads).
            if saw_crc.load(Ordering::Relaxed) {
                flag.store(true, Ordering::Relaxed);
            }
            Ok(())
        };
        let release = |bytes: u64| live.set(live.get().saturating_sub(bytes));
        let opts = DiffOptions {
            cancellation: Some(crate::task::Cancellation::from_flags([flag.clone()])),
            ..Default::default()
        };
        let res = commit::with_wal_crc_observer(observer, || {
            store.changed_ids_metered(
                before,
                &head,
                &[Id::DEFAULT_GRAPH],
                &opts,
                Some(&admit),
                &release,
            )
        });
        assert!(
            matches!(res, Err(Error::Cancelled)),
            "expected Cancelled after final short transaction CRC, got {res:?}"
        );
        assert_eq!(live.get(), 0);
    }

    #[test]
    fn changed_ids_metered_releases_temporary_credit_between_retained_config_checks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let opts = StoreOptions {
            bulk_threshold: 100_000,
            ..Default::default()
        };
        drop(Store::open(&root, opts.clone()).unwrap());
        let prep = crate::access::Preparation::new(crate::task::Control::none(), 64 << 20).unwrap();
        crate::migrate::activate_configuration_history(&root, false, &prep).unwrap();

        let store = Store::open(&root, opts).unwrap();
        store
            .set_retention(crate::history::Retention {
                keep_commits: Some(100),
                keep_age_ms: None,
                max_bytes: None,
            })
            .unwrap();
        let publish = |label: &str| {
            let settings = crate::evidence::Settings {
                enabled: true,
                source_records: vec![format!("urn:cfg:src:{label}")],
                proposals: vec![format!("urn:cfg:prop:{label}")],
                ..Default::default()
            };
            let canonical = settings.canonical(&crate::task::Control::none()).unwrap();
            store
                .enable_managed(
                    crate::managed::OwnerKind::Evidence,
                    crate::managed::OwnerEntry::for_settings(
                        1,
                        settings.managed_graphs(),
                        canonical.bytes(),
                    ),
                    canonical.bytes(),
                )
                .unwrap();
        };

        publish("v1");
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:a> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        let after = store.snapshot().commit;

        publish("v2");
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:b> <urn:p> 2 }",
            &Default::default(),
        )
        .unwrap();
        let target_commit = store.snapshot().commit;

        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:c> <urn:p> 3 }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:d> <urn:p> 4 }",
            &Default::default(),
        )
        .unwrap();

        let (retained_snap, _) = store
            .snapshot_at(&At::Commit(target_commit), &Default::default())
            .unwrap();
        assert_ne!(
            commit::generation_number(&retained_snap.generation.name),
            commit::generation_number(&store.snapshot().generation.name),
            "retained_snap must belong to a retained non-current generation"
        );

        // A 1 MiB cap fits proof buffers plus one publication check at a time;
        // successive cache misses must not accumulate dropped temporary credit.
        let cap = 1u64 << 20;
        let live = std::cell::Cell::new(0u64);
        let peak = std::cell::Cell::new(0u64);
        let admit = |bytes: u64| {
            let next = live.get().saturating_add(bytes);
            if next > cap {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: cap,
                    requested: next,
                }));
            }
            live.set(next);
            peak.set(peak.get().max(next));
            Ok(())
        };
        let release = |bytes: u64| live.set(live.get().saturating_sub(bytes));
        let changes = store
            .changed_ids_metered(
                after,
                &retained_snap,
                &[Id::DEFAULT_GRAPH],
                &DiffOptions::default(),
                Some(&admit),
                &release,
            )
            .expect("1 MiB cap should fit successive retained configuration checks")
            .expect("retained open generation should serve changed_ids_metered");
        assert_eq!(changes.len(), 1);
        assert_eq!(
            live.get(),
            (changes.capacity() * size_of::<IdChange>()) as u64
        );
        assert!(
            peak.get() < cap,
            "expected live peak below 1 MiB, got {}",
            peak.get()
        );

        // A cap strictly below the single-check live peak must still refuse cleanly.
        let tight_cap = peak.get().saturating_sub(1);
        let tight_live = std::cell::Cell::new(0u64);
        let tight_admit = |bytes: u64| {
            let next = tight_live.get().saturating_add(bytes);
            if next > tight_cap {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: tight_cap,
                    requested: next,
                }));
            }
            tight_live.set(next);
            Ok(())
        };
        let tight_release = |bytes: u64| tight_live.set(tight_live.get().saturating_sub(bytes));
        let err = store
            .changed_ids_metered(
                after,
                &retained_snap,
                &[Id::DEFAULT_GRAPH],
                &DiffOptions::default(),
                Some(&tight_admit),
                &tight_release,
            )
            .expect_err("cap below single-check live peak must refuse");
        assert!(
            matches!(err, Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Memory),
            "expected Memory BudgetExceeded under tight cap, got {err:?}"
        );
        assert_eq!(tight_live.get(), 0);
    }

    #[test]
    fn changed_ids_metered_allows_retained_config_publication_over_one_mib() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let opts = StoreOptions {
            bulk_threshold: 100_000,
            ..Default::default()
        };
        drop(Store::open(&root, opts.clone()).unwrap());
        let prep = crate::access::Preparation::new(crate::task::Control::none(), 64 << 20).unwrap();
        crate::migrate::activate_configuration_history(&root, false, &prep).unwrap();

        let store = Store::open(&root, opts).unwrap();
        store
            .set_retention(crate::history::Retention {
                keep_commits: Some(100),
                keep_age_ms: None,
                max_bytes: None,
            })
            .unwrap();

        // Build a valid canonical configuration document larger than 32 KiB so
        // managed_history::decode reserves 32 * len + 4 KiB > 1 MiB.
        let settings = crate::evidence::Settings {
            enabled: true,
            source_records: (0..900)
                .map(|k| format!("urn:sparkles:test:large-publication:source:{k:05}"))
                .collect(),
            proposals: vec!["urn:sparkles:test:large-publication:prop:0".into()],
            ..Default::default()
        };
        let canonical = settings.canonical(&crate::task::Control::none()).unwrap();
        assert!(
            canonical.bytes().len() > 32 * 1024,
            "expected canonical settings > 32 KiB, got {}",
            canonical.bytes().len()
        );
        store
            .enable_managed(
                crate::managed::OwnerKind::Evidence,
                crate::managed::OwnerEntry::for_settings(
                    1,
                    settings.managed_graphs(),
                    canonical.bytes(),
                ),
                canonical.bytes(),
            )
            .unwrap();

        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:a> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        let after = store.snapshot().commit;
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:b> <urn:p> 2 }",
            &Default::default(),
        )
        .unwrap();
        let target_commit = store.snapshot().commit;
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:c> <urn:p> 3 }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:d> <urn:p> 4 }",
            &Default::default(),
        )
        .unwrap();

        let (retained_snap, _) = store
            .snapshot_at(&At::Commit(target_commit), &Default::default())
            .unwrap();
        assert_ne!(
            commit::generation_number(&retained_snap.generation.name),
            commit::generation_number(&store.snapshot().generation.name),
            "retained_snap must belong to a retained non-current generation"
        );

        // Caller can admit 8 MiB: the >1 MiB publication decode must succeed
        // instead of hitting an artificial 1 MiB per-check cap.
        let cap = 8u64 << 20;
        let live = std::cell::Cell::new(0u64);
        let peak = std::cell::Cell::new(0u64);
        let admit = |bytes: u64| {
            let next = live.get().saturating_add(bytes);
            if next > cap {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: cap,
                    requested: next,
                }));
            }
            live.set(next);
            peak.set(peak.get().max(next));
            Ok(())
        };
        let release = |bytes: u64| live.set(live.get().saturating_sub(bytes));
        let changes = store
            .changed_ids_metered(
                after,
                &retained_snap,
                &[Id::DEFAULT_GRAPH],
                &DiffOptions::default(),
                Some(&admit),
                &release,
            )
            .expect("8 MiB caller budget must admit >1 MiB publication decode")
            .expect("retained open generation should serve changed_ids_metered");
        assert_eq!(changes.len(), 1);
        assert!(
            peak.get() > (1u64 << 20),
            "expected publication decode peak > 1 MiB, got {}",
            peak.get()
        );
        assert_eq!(
            live.get(),
            (changes.capacity() * size_of::<IdChange>()) as u64
        );

        // A 1 MiB cap genuinely cannot fit this publication and must fail cleanly.
        let small_cap = 1u64 << 20;
        let small_live = std::cell::Cell::new(0u64);
        let small_admit = |bytes: u64| {
            let next = small_live.get().saturating_add(bytes);
            if next > small_cap {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: small_cap,
                    requested: next,
                }));
            }
            small_live.set(next);
            Ok(())
        };
        let small_release = |bytes: u64| small_live.set(small_live.get().saturating_sub(bytes));
        let err = store
            .changed_ids_metered(
                after,
                &retained_snap,
                &[Id::DEFAULT_GRAPH],
                &DiffOptions::default(),
                Some(&small_admit),
                &small_release,
            )
            .expect_err("1 MiB cap must refuse >1 MiB publication decode");
        assert!(
            matches!(err, Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Memory),
            "expected Memory BudgetExceeded under 1 MiB cap, got {err:?}"
        );
        assert_eq!(small_live.get(), 0);
    }

    #[test]
    fn changed_ids_metered_transfers_imported_closure_without_double_charging() {
        let dir = tempfile::tempdir().unwrap();
        let src_root = dir.path().join("src");
        let opts = StoreOptions {
            bulk_threshold: 100_000,
            ..Default::default()
        };
        drop(Store::open(&src_root, opts.clone()).unwrap());
        let prep = crate::access::Preparation::new(crate::task::Control::none(), 64 << 20).unwrap();
        crate::migrate::activate_configuration_history(&src_root, false, &prep).unwrap();

        let src = Store::open(&src_root, opts.clone()).unwrap();
        for i in 0..3 {
            let settings = crate::evidence::Settings {
                enabled: true,
                source_records: vec![format!("urn:imp:src:{i}")],
                proposals: vec![format!("urn:imp:prop:{i}")],
                ..Default::default()
            };
            let canonical = settings.canonical(&crate::task::Control::none()).unwrap();
            src.enable_managed(
                crate::managed::OwnerKind::Evidence,
                crate::managed::OwnerEntry::for_settings(
                    1,
                    settings.managed_graphs(),
                    canonical.bytes(),
                ),
                canonical.bytes(),
            )
            .unwrap();
            crate::sparql::update::update(
                &src,
                &format!("INSERT DATA {{ <urn:imp:{i}> <urn:p> {i} }}"),
                &Default::default(),
            )
            .unwrap();
        }
        let imported_seq = src.head_commit().seq;
        let src_id = src.dataset_id();
        let cap = src.backup_capture("b-diff-import").unwrap();
        drop(src);

        let dst_root = dir.path().join("dst");
        cap.write_to(&dst_root).unwrap();
        crate::store::configuration_history::reidentify_activated_dir(
            &dst_root,
            uuid::Uuid::new_v4(),
            commit::ForkedFrom {
                id: src_id,
                seq: imported_seq,
            },
            &crate::task::Control::none(),
        )
        .unwrap();

        let dst = Store::open(&dst_root, opts).unwrap();
        dst.set_retention(crate::history::Retention {
            keep_commits: Some(100),
            keep_age_ms: None,
            max_bytes: None,
        })
        .unwrap();
        crate::sparql::update::update(
            &dst,
            "INSERT DATA { <urn:dst:1> <urn:p> 10 }",
            &Default::default(),
        )
        .unwrap();
        let target_commit = dst.snapshot().commit;
        crate::sparql::update::update(
            &dst,
            "INSERT DATA { <urn:dst:2> <urn:p> 11 }",
            &Default::default(),
        )
        .unwrap();
        dst.compact().unwrap();
        crate::sparql::update::update(
            &dst,
            "INSERT DATA { <urn:dst:3> <urn:p> 12 }",
            &Default::default(),
        )
        .unwrap();

        let (retained_snap, _) = dst
            .snapshot_at(&At::Commit(target_commit), &Default::default())
            .unwrap();
        assert_ne!(
            commit::generation_number(&retained_snap.generation.name),
            commit::generation_number(&dst.snapshot().generation.name),
            "retained_snap must belong to a retained imported generation"
        );

        // A 1 MiB cap fits closure + proof + one imported publication check at a time.
        let limit = 1u64 << 20;
        let live = std::cell::Cell::new(0u64);
        let peak = std::cell::Cell::new(0u64);
        let admit = |bytes: u64| {
            let next = live.get().saturating_add(bytes);
            if next > limit {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit,
                    requested: next,
                }));
            }
            live.set(next);
            peak.set(peak.get().max(next));
            Ok(())
        };
        let release = |bytes: u64| live.set(live.get().saturating_sub(bytes));
        let changes = dst
            .changed_ids_metered(
                imported_seq - 1,
                &retained_snap,
                &[Id::DEFAULT_GRAPH],
                &DiffOptions::default(),
                Some(&admit),
                &release,
            )
            .expect("1 MiB cap should fit imported retained generation auth with closure transfer")
            .expect("retained open imported generation should serve changed_ids_metered");
        assert_eq!(changes.len(), 2);
        assert_eq!(
            live.get(),
            (changes.capacity() * size_of::<IdChange>()) as u64
        );
        assert!(
            peak.get() < limit,
            "expected imported auth live peak below 1 MiB, got {}",
            peak.get()
        );

        // Tighter cap strictly below peak refuses cleanly and returns all credit.
        let tight_limit = peak.get().saturating_sub(1);
        let tight_live = std::cell::Cell::new(0u64);
        let tight_admit = |bytes: u64| {
            let next = tight_live.get().saturating_add(bytes);
            if next > tight_limit {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: tight_limit,
                    requested: next,
                }));
            }
            tight_live.set(next);
            Ok(())
        };
        let tight_release = |bytes: u64| tight_live.set(tight_live.get().saturating_sub(bytes));
        let err = dst
            .changed_ids_metered(
                imported_seq - 1,
                &retained_snap,
                &[Id::DEFAULT_GRAPH],
                &DiffOptions::default(),
                Some(&tight_admit),
                &tight_release,
            )
            .expect_err("cap below imported retained auth peak must refuse");
        assert!(
            matches!(err, Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Memory),
            "expected Memory BudgetExceeded on tight imported cap, got {err:?}"
        );
        assert_eq!(tight_live.get(), 0);
    }

    #[test]
    fn changed_ids_metered_keeps_imported_creation_commit_charged_during_digest() {
        let dir = tempfile::tempdir().unwrap();
        let origin_root = dir.path().join("origin");
        let opts = StoreOptions {
            bulk_threshold: 100_000,
            ..Default::default()
        };
        drop(Store::open(&origin_root, opts.clone()).unwrap());
        let prep = crate::access::Preparation::new(crate::task::Control::none(), 64 << 20).unwrap();
        crate::migrate::activate_configuration_history(&origin_root, false, &prep).unwrap();

        let origin = Store::open(&origin_root, opts.clone()).unwrap();
        let settings = crate::evidence::Settings {
            enabled: true,
            source_records: vec!["urn:origin:src:0".to_owned()],
            proposals: vec!["urn:origin:prop:0".to_owned()],
            ..Default::default()
        };
        let canonical = settings.canonical(&crate::task::Control::none()).unwrap();
        origin
            .enable_managed(
                crate::managed::OwnerKind::Evidence,
                crate::managed::OwnerEntry::for_settings(
                    1,
                    settings.managed_graphs(),
                    canonical.bytes(),
                ),
                canonical.bytes(),
            )
            .unwrap();
        crate::sparql::update::update(
            &origin,
            "INSERT DATA { <urn:origin:1> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();

        // Clone origin so the intermediate source has a format-2 destination origin
        // with a creation_commit pin on its gen-0001 creation root.
        let clone_root = dir.path().join("clone");
        origin.clone_to(&clone_root, &Default::default()).unwrap();
        drop(origin);

        let clone = Store::open(&clone_root, opts.clone()).unwrap();
        crate::sparql::update::update(
            &clone,
            "INSERT DATA { <urn:clone:1> <urn:p> 2 }",
            &Default::default(),
        )
        .unwrap();
        crate::sparql::update::update(
            &clone,
            "INSERT DATA { <urn:clone:2> <urn:p> 3 }",
            &Default::default(),
        )
        .unwrap();
        let clone_seq = clone.head_commit().seq;
        let clone_id = clone.dataset_id();
        let cap = clone.backup_capture("b-diff-clone-origin").unwrap();
        drop(clone);

        let dst_root = dir.path().join("dst");
        cap.write_to(&dst_root).unwrap();
        crate::store::configuration_history::reidentify_activated_dir(
            &dst_root,
            uuid::Uuid::new_v4(),
            commit::ForkedFrom {
                id: clone_id,
                seq: clone_seq,
            },
            &crate::task::Control::none(),
        )
        .unwrap();

        let dst = Store::open(&dst_root, opts).unwrap();
        dst.set_retention(crate::history::Retention {
            keep_commits: Some(100),
            keep_age_ms: None,
            max_bytes: None,
        })
        .unwrap();
        crate::sparql::update::update(
            &dst,
            "INSERT DATA { <urn:dst:1> <urn:p> 10 }",
            &Default::default(),
        )
        .unwrap();
        let target_commit = dst.snapshot().commit;
        crate::sparql::update::update(
            &dst,
            "INSERT DATA { <urn:dst:2> <urn:p> 11 }",
            &Default::default(),
        )
        .unwrap();
        dst.compact().unwrap();
        crate::sparql::update::update(
            &dst,
            "INSERT DATA { <urn:dst:3> <urn:p> 12 }",
            &Default::default(),
        )
        .unwrap();

        let (retained_snap, _) = dst
            .snapshot_at(&At::Commit(target_commit), &Default::default())
            .unwrap();
        assert_ne!(
            commit::generation_number(&retained_snap.generation.name),
            commit::generation_number(&dst.snapshot().generation.name),
            "retained_snap must belong to a retained imported generation"
        );

        let live = std::cell::Cell::new(0u64);
        // (is_admit, bytes, live_before, live_after)
        let events = std::cell::RefCell::new(Vec::<(bool, u64, u64, u64)>::new());
        let admit = |bytes: u64| {
            let before = live.get();
            let after = before.saturating_add(bytes);
            live.set(after);
            events.borrow_mut().push((true, bytes, before, after));
            Ok(())
        };
        let release = |bytes: u64| {
            let before = live.get();
            let after = before.saturating_sub(bytes);
            live.set(after);
            events.borrow_mut().push((false, bytes, before, after));
        };
        let changes = dst
            .changed_ids_metered(
                clone_seq - 1,
                &retained_snap,
                &[Id::DEFAULT_GRAPH],
                &DiffOptions::default(),
                Some(&admit),
                &release,
            )
            .expect("retained imported generation with format-2 clone source must authenticate")
            .expect("retained open imported generation should serve changed_ids_metered");
        assert_eq!(changes.len(), 2);
        assert_eq!(
            live.get(),
            (changes.capacity() * size_of::<IdChange>()) as u64
        );

        let trace = events.borrow();
        let digest_idx = trace
            .iter()
            .position(|&(is_admit, bytes, _, _)| is_admit && bytes == (16 << 10))
            .expect("format-2 clone source must reach creation_origin 16 KiB digest admission");
        let parse_idx = trace[..digest_idx]
            .iter()
            .rposition(|&(is_admit, _, _, _)| is_admit)
            .expect("commit decode must admit parse scratch before creation_origin digest");
        assert!(
            trace[parse_idx].1 > (16 << 10),
            "expected commit decode parse scratch > 16 KiB, got {}",
            trace[parse_idx].1
        );

        let live_before_parse = trace[parse_idx].2;
        let live_before_digest = trace[digest_idx].2;
        let min_commit_charge = size_of::<commit::RetainedGenerationCommit>() as u64;
        let retained_during_digest = live_before_digest.saturating_sub(live_before_parse);
        assert!(
            retained_during_digest >= min_commit_charge,
            "decoded creation commit must stay charged during creation_origin digest admission \
             (live_before_parse={live_before_parse}, live_before_digest={live_before_digest}, \
             min_commit_charge={min_commit_charge})"
        );

        // Digest temporary buffer drops first, then the decoded commit's credit is released.
        assert_eq!(
            trace.get(digest_idx + 1).map(|&(a, b, _, _)| (a, b)),
            Some((false, 16 << 10)),
            "expected 16 KiB digest temporary release immediately after digest admission"
        );
        assert_eq!(
            trace
                .get(digest_idx + 2)
                .map(|&(a, b, _, after)| (a, b, after)),
            Some((false, retained_during_digest, live_before_parse)),
            "expected decoded creation commit credit release only after creation_origin returns"
        );

        // A shared-budget caller with only live_before_parse + 16 KiB available at digest
        // admission must see BudgetExceeded rather than reusing the live commit's credit.
        let digest_admit_ordinal = trace[..=digest_idx].iter().filter(|e| e.0).count();
        let tight_limit = live_before_parse.saturating_add(16 << 10);
        let tight_live = std::cell::Cell::new(0u64);
        let tight_admits = std::cell::Cell::new(0usize);
        let tight_admit = |bytes: u64| {
            let ordinal = tight_admits.get() + 1;
            tight_admits.set(ordinal);
            let next = tight_live.get().saturating_add(bytes);
            if ordinal == digest_admit_ordinal {
                assert_eq!(bytes, 16 << 10);
                if next > tight_limit {
                    return Err(Error::BudgetExceeded(crate::Budget {
                        kind: crate::BudgetKind::Memory,
                        limit: tight_limit,
                        requested: next,
                    }));
                }
            }
            tight_live.set(next);
            Ok(())
        };
        let tight_release = |bytes: u64| tight_live.set(tight_live.get().saturating_sub(bytes));
        let err = dst
            .changed_ids_metered(
                clone_seq - 1,
                &retained_snap,
                &[Id::DEFAULT_GRAPH],
                &DiffOptions::default(),
                Some(&tight_admit),
                &tight_release,
            )
            .expect_err(
                "shared budget excluding live creation commit must refuse digest admission",
            );
        assert!(
            matches!(err, Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Memory),
            "expected Memory BudgetExceeded when digest admission exceeds shared budget, got {err:?}"
        );
        assert_eq!(tight_live.get(), 0);
    }

    fn compare_pair_prefixes(
        a: &Snapshot,
        b: &Snapshot,
        opts: &DiffOptions,
    ) -> Option<(Vec<u64>, Vec<u64>)> {
        match &opts.graph {
            Some(g) => {
                let (ia, ib) = (graph_id(&a.generation, g), graph_id(&b.generation, g));
                if ia.is_none() && ib.is_none() {
                    return None;
                }
                Some((
                    vec![ia.map_or(u64::MAX, |i| i.0)],
                    vec![ib.map_or(u64::MAX, |i| i.0)],
                ))
            }
            None => Some((Vec::new(), Vec::new())),
        }
    }

    fn run_diff_fn(
        a: &Snapshot,
        b: &Snapshot,
        opts: &DiffOptions,
        streaming: bool,
    ) -> Result<(u64, Vec<(QuadKey, bool)>)> {
        let Some((prefix_a, prefix_b)) = compare_pair_prefixes(a, b, opts) else {
            return Ok((0, Vec::new()));
        };
        let mut net = Net {
            admission: None,
            map: FxHashMap::default(),
            opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        let read = if streaming {
            compare_states_streaming(a, b, &prefix_a, &prefix_b, &mut net)?
        } else {
            compare_states_selective(a, b, &prefix_a, &prefix_b, &mut net)?
        };
        opts.over(net.map.len() as u64)?;
        let mut changes: Vec<(QuadKey, bool)> = net.map.into_iter().collect();
        changes.sort_unstable_by(|x, y| (x.1, &x.0).cmp(&(y.1, &y.0)));
        Ok((read, changes))
    }

    fn assert_streaming_matches_selective(
        a: &Snapshot,
        b: &Snapshot,
        opts: &DiffOptions,
        label: &str,
    ) -> Vec<(QuadKey, bool)> {
        let (read_sel, changes_sel) = run_diff_fn(a, b, opts, false)
            .unwrap_or_else(|e| panic!("{label}: selective diff failed: {e:?}"));
        let (read_str, changes_str) = run_diff_fn(a, b, opts, true)
            .unwrap_or_else(|e| panic!("{label}: streaming diff failed: {e:?}"));
        assert_eq!(
            read_str, read_sel,
            "{label}: compared quad count mismatch (streaming={read_str}, selective={read_sel})"
        );
        assert_eq!(
            changes_str,
            changes_sel,
            "{label}: diff changes mismatch (streaming={}, selective={})",
            changes_str.len(),
            changes_sel.len()
        );
        changes_str
    }

    fn open_diff_store(root: &std::path::Path) -> Store {
        open_diff_store_with(root, StoreOptions::default())
    }

    /// [`open_diff_store`] whose compactions renumber the vocabulary and drop the terms no
    /// quad uses any more, which a `partitioned` compaction does not.
    fn open_flat_diff_store(root: &std::path::Path) -> Store {
        open_diff_store_with(root, crate::store::flat_options())
    }

    fn open_diff_store_with(root: &std::path::Path, options: StoreOptions) -> Store {
        let store = Store::open(
            root,
            StoreOptions {
                bulk_threshold: 100_000,
                ..options
            },
        )
        .unwrap();
        store
            .set_retention(crate::history::Retention {
                keep_commits: Some(200),
                keep_age_ms: None,
                max_bytes: None,
            })
            .unwrap();
        store
    }

    #[test]
    fn streaming_diff_matches_selective_base_to_base_shifted_vocab_and_inline() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_flat_diff_store(&dir.path().join("db"));

        // Generation 1: mix of IRIs, inline literals (int/double/bool/decimal/date),
        // non-canonical vocab literals, blank nodes, and named graphs.
        let mut seed = String::from("INSERT DATA { ");
        for i in 0..80 {
            seed.push_str(&format!(
                "<urn:item:{i:03}> <urn:p:num> {i} ; \
                 <urn:p:dbl> \"{i}.5\"^^<http://www.w3.org/2001/XMLSchema#double> ; \
                 <urn:p:noncanon> \"0{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> ; \
                 <urn:p:flag> {} ; \
                 <urn:p:str> \"val-{i}\" . ",
                i % 2 == 0
            ));
        }
        seed.push_str(
            "GRAPH <urn:g:alpha> { \
               _:b1 <urn:p:link> <urn:item:010> . \
               <urn:item:005> <urn:p:date> \"2026-05-01\"^^<http://www.w3.org/2001/XMLSchema#date> . \
             } \
             GRAPH <urn:g:beta> { \
               <urn:item:020> <urn:p:dec> \"12.34\"^^<http://www.w3.org/2001/XMLSchema#decimal> . \
             } }",
        );
        crate::sparql::update::update(&store, &seed, &Default::default()).unwrap();
        store.compact().unwrap();
        let sa = store.snapshot();

        // Mutate: insert lexically earlier/interleaved IRIs so every base vocab ID shifts,
        // remove some quads, and add new ones, then compact into Generation 2.
        let mut edit = String::from("DELETE DATA { ");
        for i in (0..80).step_by(4) {
            edit.push_str(&format!("<urn:item:{i:03}> <urn:p:num> {i} . "));
        }
        edit.push_str("<urn:item:001> <urn:p:str> \"val-1\" . }; INSERT DATA { ");
        for i in 0..40 {
            edit.push_str(&format!(
                "<urn:aaa:shift:{i:03}> <urn:p:shift> <urn:item:{:03}> . ",
                i * 2
            ));
            edit.push_str(&format!("<urn:item:{i:03}> <urn:p:extra> \"extra-{i}\" . "));
        }
        edit.push_str(
            "GRAPH <urn:g:alpha> { <urn:aaa:shift:000> <urn:p:link> <urn:item:010> . } }",
        );
        crate::sparql::update::update(&store, &edit, &Default::default()).unwrap();
        store.compact().unwrap();
        let sb = store.snapshot();

        assert!(!Arc::ptr_eq(&sa.generation, &sb.generation));
        // Confirm base vocab IDs shifted between generations.
        let id_a = sa.lookup_iri("urn:item:010").unwrap();
        let id_b = sb.lookup_iri("urn:item:010").unwrap();
        assert_eq!(id_a.tag(), Tag::Vocab);
        assert_eq!(id_b.tag(), Tag::Vocab);
        assert_ne!(id_a, id_b, "expected shifted base vocabulary IDs");

        let opts = DiffOptions::default();
        let fwd = assert_streaming_matches_selective(&sa, &sb, &opts, "base-to-base fwd");
        assert!(!fwd.is_empty());
        let rev = assert_streaming_matches_selective(&sb, &sa, &opts, "base-to-base rev");
        assert_eq!(fwd.len(), rev.len());
    }

    #[test]
    fn streaming_diff_matches_selective_base_to_delta_non_monotonic_tags() {
        // Test BOTH `small_target_dvocab` (`b.dvocab_len * 16 < na`) and inline `dvb`
        // lookup (`b.dvocab_len * 16 >= na`) with base-to-delta non-monotonic target tags.
        for &(base_pad_terms, case_name) in &[
            (200usize, "base-to-delta small_target_dvocab"),
            (4usize, "base-to-delta inline_dvb"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = open_flat_diff_store(&dir.path().join("db"));

            // Seed Generation 1 with base-vocab terms that will later move to target's
            // delta vocabulary, interleaved lexically with regular base-to-base terms.
            let mut seed = String::from("INSERT DATA { ");
            for i in 0..base_pad_terms {
                seed.push_str(&format!("<urn:pad:{i:04}> <urn:p:keep> {i} . "));
            }
            seed.push_str(
                "<urn:b2d:01_a> <urn:p:keep> <urn:b2d:02_m> . \
                 <urn:b2d:02_m> <urn:p:keep> <urn:b2d:03_z> . \
                 <urn:b2d:03_z> <urn:p:keep> \"unchanged-b2d\" . \
                 <urn:b2d:01_a> <urn:p:keep> \"removed-b2d-quad\" . \
                 <urn:b2d:02_m> <urn:p:keep> <urn:only_in_a> . \
                 GRAPH <urn:g:moved> { \
                   <urn:b2d:03_z> <urn:p:keep> <urn:pad:0000> . \
                   <urn:pad:0001> <urn:p:keep> <urn:b2d:01_a> . \
                 } \
                 GRAPH <urn:g:stable> { \
                   <urn:b2d:01_a> <urn:p:keep> 42 . \
                   <urn:pad:0002> <urn:p:keep> 99 . \
                 } }",
            );
            crate::sparql::update::update(&store, &seed, &Default::default()).unwrap();
            store.compact().unwrap();
            let sa = store.snapshot();
            assert_eq!(
                sa.dvocab_len, 0,
                "{case_name}: sa should have no delta terms"
            );

            // Drop all `<urn:b2d:*>`, `<urn:only_in_a>`, and `<urn:g:moved>` quads and
            // compact so those IRIs disappear completely from Generation 2's base vocab.
            crate::sparql::update::update(
                &store,
                "DELETE DATA { \
                   <urn:b2d:01_a> <urn:p:keep> <urn:b2d:02_m> . \
                   <urn:b2d:02_m> <urn:p:keep> <urn:b2d:03_z> . \
                   <urn:b2d:03_z> <urn:p:keep> \"unchanged-b2d\" . \
                   <urn:b2d:01_a> <urn:p:keep> \"removed-b2d-quad\" . \
                   <urn:b2d:02_m> <urn:p:keep> <urn:only_in_a> . \
                   GRAPH <urn:g:moved> { \
                     <urn:b2d:03_z> <urn:p:keep> <urn:pad:0000> . \
                     <urn:pad:0001> <urn:p:keep> <urn:b2d:01_a> . \
                   } \
                   GRAPH <urn:g:stable> { \
                     <urn:b2d:01_a> <urn:p:keep> 42 . \
                   } \
                 }",
                &Default::default(),
            )
            .unwrap();
            store.compact().unwrap();

            // Re-insert them via SPARQL Update in REVERSE/SCRAMBLED order so their target
            // `Tag::Delta` IDs break both tag monotonicity (Tag::Vocab -> Tag::Delta) and
            // lexical order (`03_z` < `01_a` < `02_m` in delta IDs!).
            crate::sparql::update::update(
                &store,
                "INSERT DATA { \
                   <urn:b2d:03_z> <urn:p:keep> \"unchanged-b2d\" . \
                   <urn:b2d:01_a> <urn:p:keep> <urn:b2d:02_m> . \
                   <urn:b2d:02_m> <urn:p:keep> <urn:b2d:03_z> . \
                   <urn:b2d:03_z> <urn:p:keep> <urn:brand_new_delta_only> . \
                   <urn:b2d:01_a> <urn:p:keep> <urn:pad:0003> . \
                   GRAPH <urn:g:moved> { \
                     <urn:b2d:03_z> <urn:p:keep> <urn:pad:0000> . \
                     <urn:pad:0001> <urn:p:keep> <urn:b2d:01_a> . \
                     <urn:b2d:02_m> <urn:p:keep> <urn:brand_new_delta_only> . \
                   } \
                   GRAPH <urn:g:stable> { \
                     <urn:b2d:01_a> <urn:p:keep> 42 . \
                   } \
                 }",
                &Default::default(),
            )
            .unwrap();
            // Also keep `"removed-b2d-quad"` in target's dvocab by inserting & deleting a
            // different quad referencing it, so the quad itself is absent while all terms exist!
            crate::sparql::update::update(
                &store,
                "INSERT DATA { <urn:pad:0000> <urn:p:keep> \"removed-b2d-quad\" }",
                &Default::default(),
            )
            .unwrap();
            crate::sparql::update::update(
                &store,
                "DELETE DATA { <urn:pad:0000> <urn:p:keep> \"removed-b2d-quad\" }",
                &Default::default(),
            )
            .unwrap();
            let sb = store.snapshot();

            assert!(!Arc::ptr_eq(&sa.generation, &sb.generation));
            for iri in [
                "urn:b2d:01_a",
                "urn:b2d:02_m",
                "urn:b2d:03_z",
                "urn:g:moved",
            ] {
                assert_eq!(
                    sa.lookup_iri(iri).unwrap().tag(),
                    Tag::Vocab,
                    "{case_name}: {iri} must be Tag::Vocab in sa"
                );
                assert_eq!(
                    sb.lookup_iri(iri).unwrap().tag(),
                    Tag::Delta,
                    "{case_name}: {iri} must be Tag::Delta in sb"
                );
            }
            // Confirm reverse delta order broke lexical order.
            assert!(
                sb.lookup_iri("urn:b2d:03_z").unwrap() < sb.lookup_iri("urn:b2d:01_a").unwrap(),
                "{case_name}: expected reversed delta IDs"
            );

            // Confirm we actually exercised the intended dvocab merge strategy.
            let is_small =
                sb.dvocab_len > 0 && sb.dvocab_len.saturating_mul(16) < sa.generation.vocab.len();
            assert_eq!(
                is_small,
                base_pad_terms == 200,
                "{case_name}: unexpected dvocab branch (dvocab_len={}, na={})",
                sb.dvocab_len,
                sa.generation.vocab.len()
            );

            // Whole-store differential check in both directions (base-to-delta AND delta-to-base).
            let whole = DiffOptions::default();
            let fwd = assert_streaming_matches_selective(
                &sa,
                &sb,
                &whole,
                &format!("{case_name} whole fwd"),
            );
            let rev = assert_streaming_matches_selective(
                &sb,
                &sa,
                &whole,
                &format!("{case_name} whole rev"),
            );
            assert_eq!(fwd.len(), rev.len());
            // Verify expected changes: 2 removals (`removed-b2d-quad`, `only_in_a`), 3 additions.
            assert_eq!(
                fwd.iter().filter(|(_, add)| !*add).count(),
                2,
                "{case_name}"
            );
            assert_eq!(fwd.iter().filter(|(_, add)| *add).count(), 3, "{case_name}");

            // Named graph differential checks: default graph, moved graph (Vocab->Delta),
            // stable graph (Vocab->Vocab containing base-to-delta subjects).
            for g in [
                GraphName::DefaultGraph,
                GraphName::NamedNode(oxrdf::NamedNode::new_unchecked("urn:g:moved")),
                GraphName::NamedNode(oxrdf::NamedNode::new_unchecked("urn:g:stable")),
            ] {
                let g_opts = DiffOptions {
                    graph: Some(g.clone()),
                    ..Default::default()
                };
                assert_streaming_matches_selective(
                    &sa,
                    &sb,
                    &g_opts,
                    &format!("{case_name} graph {g} fwd"),
                );
                assert_streaming_matches_selective(
                    &sb,
                    &sa,
                    &g_opts,
                    &format!("{case_name} graph {g} rev"),
                );
            }
        }
    }

    #[test]
    fn streaming_diff_matches_selective_delta_to_base_delta_to_delta_and_mixed() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_flat_diff_store(&dir.path().join("db"));

        // Generation 1 base.
        crate::sparql::update::update(
            &store,
            "INSERT DATA { \
               <urn:base:1> <urn:p:1> <urn:base:2> . \
               <urn:base:2> <urn:p:1> <urn:base:3> . \
               <urn:base:to_del> <urn:p:1> <urn:base:1> . \
               <urn:base:to_b2d> <urn:p:1> <urn:base:1> . \
             }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();

        // Add delta inserts (creating Tag::Delta terms in order: d_z, d_a, d_drop, d_keep_delta)
        // plus a base-only delta insert and a base deletion tombstone.
        crate::sparql::update::update(
            &store,
            "INSERT DATA { \
               <urn:d:z> <urn:p:1> <urn:d:a> . \
               <urn:d:a> <urn:p:1> <urn:base:1> . \
               <urn:d:drop> <urn:p:1> <urn:base:2> . \
               <urn:d:keep_delta> <urn:p:1> <urn:d:z> . \
               <urn:d:keep_delta> <urn:p:1> <urn:base:to_b2d> . \
               <urn:base:1> <urn:p:1> <urn:base:3> . \
             }; \
             DELETE DATA { <urn:base:to_del> <urn:p:1> <urn:base:1> . }",
            &Default::default(),
        )
        .unwrap();
        let sa = store.snapshot();
        assert_eq!(sa.lookup_iri("urn:d:z").unwrap().tag(), Tag::Delta);
        assert_eq!(sa.lookup_iri("urn:d:a").unwrap().tag(), Tag::Delta);
        assert_eq!(sa.lookup_iri("urn:d:keep_delta").unwrap().tag(), Tag::Delta);
        assert_eq!(sa.lookup_iri("urn:base:to_b2d").unwrap().tag(), Tag::Vocab);
        assert_eq!(sa.delta.deletes(), 1);

        // Generation 2A (pure compaction -> delta-to-base).
        store.compact().unwrap();
        let sb_compact = store.snapshot();
        assert!(!Arc::ptr_eq(&sa.generation, &sb_compact.generation));
        assert_eq!(sb_compact.lookup_iri("urn:d:z").unwrap().tag(), Tag::Vocab);
        let compact_changes = assert_streaming_matches_selective(
            &sa,
            &sb_compact,
            &DiffOptions::default(),
            "delta-to-base compact",
        );
        assert!(
            compact_changes.is_empty(),
            "compaction must produce zero net diff"
        );
        assert_streaming_matches_selective(
            &sb_compact,
            &sa,
            &DiffOptions::default(),
            "base-to-delta-src compact",
        );

        // Generation 2B: remove `<urn:d:keep_delta>`, `<urn:d:drop>`, `<urn:base:to_b2d>`,
        // compact so they leave base vocab, then re-insert `<urn:base:to_b2d>` and
        // `<urn:d:keep_delta>` in reversed order so we simultaneously exercise:
        // - delta-to-base (`urn:d:z`, `urn:d:a`)
        // - delta-to-delta with different delta IDs (`urn:d:keep_delta`)
        // - delta-to-mixed (`urn:d:keep_delta` [Delta->Delta] + `urn:d:z` [Delta->Vocab])
        // - base-to-delta (`urn:base:to_b2d` [Vocab->Delta])
        // - unmappable delta removal (`urn:d:drop` [Delta->None])
        // - base deletions in target (`sb.delta.del`)
        crate::sparql::update::update(
            &store,
            "DELETE DATA { \
               <urn:d:drop> <urn:p:1> <urn:base:2> . \
               <urn:d:keep_delta> <urn:p:1> <urn:d:z> . \
               <urn:d:keep_delta> <urn:p:1> <urn:base:to_b2d> . \
               <urn:base:to_b2d> <urn:p:1> <urn:base:1> . \
             }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { \
               <urn:new:first_delta> <urn:p:1> 1 . \
               <urn:base:to_b2d> <urn:p:1> <urn:base:1> . \
               <urn:d:keep_delta> <urn:p:1> <urn:d:z> . \
               <urn:d:keep_delta> <urn:p:1> <urn:base:to_b2d> . \
             }; \
             DELETE DATA { <urn:base:2> <urn:p:1> <urn:base:3> . }",
            &Default::default(),
        )
        .unwrap();
        let sb_mixed = store.snapshot();

        assert_eq!(sb_mixed.lookup_iri("urn:d:z").unwrap().tag(), Tag::Vocab);
        assert_eq!(
            sb_mixed.lookup_iri("urn:d:keep_delta").unwrap().tag(),
            Tag::Delta
        );
        assert_eq!(
            sb_mixed.lookup_iri("urn:base:to_b2d").unwrap().tag(),
            Tag::Delta
        );
        assert!(sb_mixed.lookup_iri("urn:d:drop").is_none());
        assert_ne!(
            sa.lookup_iri("urn:d:keep_delta").unwrap(),
            sb_mixed.lookup_iri("urn:d:keep_delta").unwrap()
        );
        assert_eq!(sb_mixed.delta.deletes(), 1);

        assert_streaming_matches_selective(&sa, &sb_mixed, &DiffOptions::default(), "mixed fwd");
        assert_streaming_matches_selective(&sb_mixed, &sa, &DiffOptions::default(), "mixed rev");
    }

    #[test]
    fn streaming_diff_matches_selective_deletions_named_graphs_and_filters() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_diff_store(&dir.path().join("db"));

        crate::sparql::update::update(
            &store,
            "INSERT DATA { \
               <urn:s:1> <urn:p> 1 . \
               <urn:s:2> <urn:p> 2 . \
               GRAPH <urn:g:only_a> { <urn:s:a> <urn:p> <urn:o:a> . } \
               GRAPH <urn:g:both> { <urn:s:b1> <urn:p> 10 . <urn:s:b2> <urn:p> 20 . } \
               GRAPH <urn:g:del_all> { <urn:s:d1> <urn:p> 30 . <urn:s:d2> <urn:p> 31 . } \
             }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();
        // Delete one quad in `g:both` and all quads in `g:del_all` inside `sa`'s delta.
        crate::sparql::update::update(
            &store,
            "DELETE DATA { \
               GRAPH <urn:g:both> { <urn:s:b2> <urn:p> 20 . } \
               GRAPH <urn:g:del_all> { <urn:s:d1> <urn:p> 30 . <urn:s:d2> <urn:p> 31 . } \
             }",
            &Default::default(),
        )
        .unwrap();
        let sa = store.snapshot();

        // Compact into a new generation, drop `g:only_a`, add `g:only_b`, and delete `s:1` in delta.
        crate::sparql::update::update(
            &store,
            "DELETE DATA { GRAPH <urn:g:only_a> { <urn:s:a> <urn:p> <urn:o:a> . } }; \
             INSERT DATA { \
               GRAPH <urn:g:both> { <urn:s:b3> <urn:p> 21 . } \
               GRAPH <urn:g:only_b> { <urn:s:ob> <urn:p> 99 . } \
             }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();
        crate::sparql::update::update(
            &store,
            "DELETE DATA { <urn:s:1> <urn:p> 1 . }",
            &Default::default(),
        )
        .unwrap();
        let sb = store.snapshot();

        // Whole store, every graph (including missing graphs), and term filter.
        assert_streaming_matches_selective(&sa, &sb, &DiffOptions::default(), "graphs whole");
        for g in [
            GraphName::DefaultGraph,
            GraphName::NamedNode(oxrdf::NamedNode::new_unchecked("urn:g:only_a")),
            GraphName::NamedNode(oxrdf::NamedNode::new_unchecked("urn:g:only_b")),
            GraphName::NamedNode(oxrdf::NamedNode::new_unchecked("urn:g:both")),
            GraphName::NamedNode(oxrdf::NamedNode::new_unchecked("urn:g:del_all")),
            GraphName::NamedNode(oxrdf::NamedNode::new_unchecked("urn:g:neither")),
        ] {
            let opts = DiffOptions {
                graph: Some(g.clone()),
                ..Default::default()
            };
            assert_streaming_matches_selective(&sa, &sb, &opts, &format!("graph {g} fwd"));
            assert_streaming_matches_selective(&sb, &sa, &opts, &format!("graph {g} rev"));
        }

        let term_s1 = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("urn:s:1"));
        let term_b3 = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("urn:s:b3"));
        let term_opts = DiffOptions::default().only_terms([&term_s1, &term_b3]);
        let filtered = assert_streaming_matches_selective(&sa, &sb, &term_opts, "only_terms");
        assert_eq!(filtered.len(), 2);

        // Shared-generation shortcut (`compare_deltas`) still works directly via `compare_states`.
        let sb_head = store.snapshot();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:same_gen> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        let sb_next = store.snapshot();
        assert!(Arc::ptr_eq(&sb_head.generation, &sb_next.generation));
        let mut net = Net {
            admission: None,
            map: FxHashMap::default(),
            opts: &DiffOptions::default(),
            readable: FxHashMap::default(),
            tally: None,
        };
        let compared = compare_states(&sb_head, &sb_next, &mut net).unwrap();
        assert_eq!(net.map.len(), 1);
        assert!(
            compared <= 4,
            "shared-generation shortcut should touch only delta rows, got {compared}"
        );
    }

    #[test]
    fn streaming_diff_large_whole_store_dispatch_limits_and_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            &dir.path().join("db"),
            StoreOptions {
                bulk_threshold: 2_000,
                ..Default::default()
            },
        )
        .unwrap();
        store
            .set_retention(crate::history::Retention {
                keep_commits: Some(50),
                keep_age_ms: None,
                max_bytes: None,
            })
            .unwrap();

        // Bulk load > STREAMING_DIFF_MIN_ROWS (4_500 quads in default graph + 20 in a small named graph).
        let mut body = String::from("INSERT DATA { ");
        for i in 0..4_500usize {
            body.push_str(&format!(
                "<urn:large:s{i:05}> <urn:large:p> <urn:large:o{i:05}> . "
            ));
        }
        for i in 0..20usize {
            body.push_str(&format!(
                "GRAPH <urn:large:tiny_graph> {{ <urn:tiny:s{i:02}> <urn:large:p> {i} . }} "
            ));
        }
        body.push('}');
        crate::sparql::update::update(&store, &body, &Default::default()).unwrap();
        store.compact().unwrap();
        let c1 = store.head_commit().seq;
        let sa = store.snapshot();
        assert!(
            sa.generation.vocab.len() >= 9_000,
            "compacted generation 1 should populate base vocab"
        );

        // Make 6 net changes (3 deletes, 3 inserts) and compact into a new generation.
        crate::sparql::update::update(
            &store,
            "DELETE DATA { \
               <urn:large:s00010> <urn:large:p> <urn:large:o00010> . \
               <urn:large:s02000> <urn:large:p> <urn:large:o02000> . \
               <urn:large:s04499> <urn:large:p> <urn:large:o04499> . \
             }; \
             INSERT DATA { \
               <urn:large:new0> <urn:large:p> <urn:large:v0> . \
               <urn:large:new1> <urn:large:p> <urn:large:v1> . \
               <urn:large:new2> <urn:large:p> <urn:large:v2> . \
             }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();
        let sb = store.snapshot();
        assert!(!Arc::ptr_eq(&sa.generation, &sb.generation));

        // Verify dispatch policy: whole-store uses streaming, selective tiny graph stays selective.
        assert!(
            should_use_streaming_diff(&sa, &sb, &[], &[], false).unwrap(),
            "large whole-store diff should select streaming path"
        );
        let tiny_g = GraphName::NamedNode(oxrdf::NamedNode::new_unchecked("urn:large:tiny_graph"));
        let tiny_pa = vec![graph_id(&sa.generation, &tiny_g).unwrap().0];
        let tiny_pb = vec![graph_id(&sb.generation, &tiny_g).unwrap().0];
        assert!(
            !should_use_streaming_diff(&sa, &sb, &tiny_pa, &tiny_pb, false).unwrap(),
            "small selective graph probe must stay on selective path"
        );

        // Differential check on the large pair.
        let changes =
            assert_streaming_matches_selective(&sa, &sb, &DiffOptions::default(), "large 4520");
        assert_eq!(changes.len(), 6);

        // `max_quads = 10` SUCCEEDS via streaming (no 4,520-row sort buffer!),
        // whereas `max_quads = 5` FAILS cleanly with `BudgetKind::Rows`.
        let ok_changes = compare_changes(
            &sa,
            &sb,
            &DiffOptions {
                max_quads: 10,
                ..Default::default()
            },
        )
        .expect("streaming diff with 6 net changes should pass max_quads=10");
        assert_eq!(ok_changes.len(), 6);

        let err = compare_changes(
            &sa,
            &sb,
            &DiffOptions {
                max_quads: 5,
                ..Default::default()
            },
        )
        .expect_err("6 net changes must fail max_quads=5");
        assert!(
            matches!(
                err,
                Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Rows && b.limit == 5
            ),
            "expected Rows BudgetExceeded(5), got {err:?}"
        );

        // 12 unchanged delta-to-base rows (compaction) must NOT falsely fail max_quads=10,
        // while 12 actual net changes MUST fail max_quads=10 with Rows budget.
        let mut delta_batch = String::from("INSERT DATA { ");
        for i in 0..12usize {
            delta_batch.push_str(&format!("<urn:exc:d{i:02}> <urn:large:p> {i} . "));
        }
        delta_batch.push('}');
        crate::sparql::update::update(&store, &delta_batch, &Default::default()).unwrap();
        let sb_with_delta = store.snapshot();
        store.compact().unwrap();
        let sc = store.snapshot();
        let compact_ok = compare_changes(
            &sb_with_delta,
            &sc,
            &DiffOptions {
                max_quads: 10,
                ..Default::default()
            },
        )
        .expect("0-change compaction with 12 delta-to-base rows should pass max_quads=10");
        assert!(compact_ok.is_empty());

        let net_err = compare_changes(
            &sa,
            &sc,
            &DiffOptions {
                max_quads: 10,
                ..Default::default()
            },
        )
        .expect_err("18 actual net changes must fail max_quads=10");
        assert!(
            matches!(
                net_err,
                Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Rows && b.limit == 10
            ),
            "expected Rows BudgetExceeded(10) on 18 net changes, got {net_err:?}"
        );

        // Cancellation via AtomicBool.
        let cancelled = compare_changes(
            &sa,
            &sb,
            &DiffOptions {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..Default::default()
            },
        );
        assert!(
            matches!(cancelled, Err(Error::Cancelled)),
            "expected Cancelled, got {cancelled:?}"
        );

        // Cancellation triggered mid-vocab-merge via `task::Cancellation`.
        let flag = Arc::new(AtomicBool::new(false));
        let calls = std::cell::Cell::new(0usize);
        let cancel_admit = |_bytes: u64| {
            let n = calls.get() + 1;
            calls.set(n);
            if n == 2 {
                flag.store(true, Ordering::Relaxed);
            }
            Ok(())
        };
        let cancel_opts = DiffOptions {
            cancellation: Some(crate::task::Cancellation::from_flags([flag.clone()])),
            ..Default::default()
        };
        let mut cancel_net = Net {
            admission: Some(&cancel_admit),
            map: FxHashMap::default(),
            opts: &cancel_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        let mid_cancel = compare_states_streaming(&sa, &sb, &[], &[], &mut cancel_net);
        assert!(
            matches!(mid_cancel, Err(Error::Cancelled)),
            "expected mid-merge Cancelled, got {mid_cancel:?}"
        );

        // Expired deadline returns Timeout.
        let timed_out = compare_changes(
            &sa,
            &sb,
            &DiffOptions {
                deadline: Some(Instant::now() - std::time::Duration::from_secs(1)),
                ..Default::default()
            },
        );
        assert!(
            matches!(timed_out, Err(Error::Timeout)),
            "expected Timeout, got {timed_out:?}"
        );

        // End-to-end Store::diff across generations matches expected net changes.
        let diff = store
            .diff(&At::Commit(c1), &At::Head, &DiffOptions::default())
            .unwrap();
        assert_eq!(diff.added, 15);
        assert_eq!(diff.removed, 3);
    }

    #[test]
    fn streaming_diff_tight_memory_admission_counts_dictionary_and_net() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            &dir.path().join("db"),
            StoreOptions {
                bulk_threshold: 2_000,
                ..Default::default()
            },
        )
        .unwrap();

        let mut body = String::from("INSERT DATA { ");
        for i in 0..4_200usize {
            body.push_str(&format!(
                "<urn:mem:s{i:05}> <urn:mem:p> <urn:mem:o{i:05}> . "
            ));
        }
        body.push('}');
        crate::sparql::update::update(&store, &body, &Default::default()).unwrap();
        store.compact().unwrap();
        let sa = store.snapshot();

        // Also capture an identical-content compacted generation (0 net changes) so we can
        // measure dictionary + cursor overhead independently of net result charges.
        store.compact().unwrap();
        let sa_same = store.snapshot();
        assert!(!Arc::ptr_eq(&sa.generation, &sa_same.generation));

        // Modify 10 quads and create a new generation, plus add 2 base-to-delta terms.
        crate::sparql::update::update(
            &store,
            "DELETE DATA { \
               <urn:mem:s00000> <urn:mem:p> <urn:mem:o00000> . \
               <urn:mem:s00001> <urn:mem:p> <urn:mem:o00001> . \
               <urn:mem:s00002> <urn:mem:p> <urn:mem:o00002> . \
               <urn:mem:s00003> <urn:mem:p> <urn:mem:o00003> . \
               <urn:mem:s00004> <urn:mem:p> <urn:mem:o00004> . \
             }; \
             INSERT DATA { \
               <urn:mem:new0> <urn:mem:p> <urn:mem:nv0> . \
               <urn:mem:new1> <urn:mem:p> <urn:mem:nv1> . \
               <urn:mem:new2> <urn:mem:p> <urn:mem:nv2> . \
               <urn:mem:new3> <urn:mem:p> <urn:mem:nv3> . \
               <urn:mem:new4> <urn:mem:p> <urn:mem:nv4> . \
             }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();
        // Re-insert s00000 into target delta so `b_delta_reachable` and `a_to_b_delta` are active too.
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:mem:s00000> <urn:mem:p> <urn:mem:o00000> . }",
            &Default::default(),
        )
        .unwrap();
        let sb = store.snapshot();

        let dict_bytes = sa.generation.vocab.len() * size_of::<Id>() as u64;
        assert!(dict_bytes > 0);

        // 1. Measure exact total admission for streaming (0-diff and 9-diff) and selective paths.
        let measure = |target: &Snapshot, streaming: bool| -> (u64, Vec<(QuadKey, bool)>) {
            let used = std::cell::Cell::new(0u64);
            let admit = |bytes: u64| {
                used.set(used.get().saturating_add(bytes));
                Ok(())
            };
            let opts = DiffOptions::default();
            let mut net = Net {
                admission: Some(&admit),
                map: FxHashMap::default(),
                opts: &opts,
                readable: FxHashMap::default(),
                tally: None,
            };
            if streaming {
                compare_states_streaming(&sa, target, &[], &[], &mut net).unwrap();
            } else {
                compare_states_selective(&sa, target, &[], &[], &mut net).unwrap();
            }
            let mut changes: Vec<(QuadKey, bool)> = net.map.into_iter().collect();
            changes.sort_unstable_by(|x, y| (x.1, &x.0).cmp(&(y.1, &y.0)));
            (used.get(), changes)
        };

        let (zero_diff_bytes, zero_changes) = measure(&sa_same, true);
        assert!(zero_changes.is_empty());
        let (streaming_bytes, streaming_changes) = measure(&sb, true);
        let (selective_bytes, selective_changes) = measure(&sb, false);
        assert_eq!(streaming_changes, selective_changes);
        assert_eq!(streaming_changes.len(), 9);
        assert!(
            zero_diff_bytes > dict_bytes,
            "0-diff admission ({zero_diff_bytes}) must include dictionary map ({dict_bytes}) plus cursor scratch"
        );
        assert!(
            streaming_bytes > zero_diff_bytes,
            "9-diff admission ({streaming_bytes}) must exceed 0-diff admission ({zero_diff_bytes}) because net results and exceptions are charged"
        );
        assert!(
            streaming_bytes < selective_bytes / 4,
            "expected streaming admission ({streaming_bytes}) << selective ({selective_bytes}) on low-diff large store"
        );

        let run_with_cap = |cap: u64| -> Result<(usize, u64)> {
            let used = std::cell::Cell::new(0u64);
            let admit = |bytes: u64| {
                let next = used.get().saturating_add(bytes);
                if next > cap {
                    return Err(Error::BudgetExceeded(crate::Budget {
                        kind: crate::BudgetKind::Memory,
                        limit: cap,
                        requested: next,
                    }));
                }
                used.set(next);
                Ok(())
            };
            let opts = DiffOptions::default();
            let mut net = Net {
                admission: Some(&admit),
                map: FxHashMap::default(),
                opts: &opts,
                readable: FxHashMap::default(),
                tally: None,
            };
            compare_states_streaming(&sa, &sb, &[], &[], &mut net)?;
            Ok((net.map.len(), used.get()))
        };

        // 2. Test explicit tight capacity boundaries directly (no binary-search monotonicity assumption):
        //    (a) below dictionary map size -> refuses before scanning
        let err_dict =
            run_with_cap(dict_bytes - 1).expect_err("cap below dictionary map size must refuse");
        assert!(
            matches!(err_dict, Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Memory),
            "expected Memory BudgetExceeded below dict_bytes, got {err_dict:?}"
        );

        //    (b) dictionary map alone -> refuses cursor scratch / net result
        let err_dict_only = run_with_cap(dict_bytes)
            .expect_err("cap fitting only dictionary map must refuse cursor scratch/net result");
        assert!(
            matches!(err_dict_only, Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Memory),
            "expected Memory BudgetExceeded at dict_bytes, got {err_dict_only:?}"
        );

        //    (c) dictionary + cursor scratch (0-diff peak) -> refuses when 9 net changes are charged
        let err_no_net = run_with_cap(zero_diff_bytes)
            .expect_err("cap covering only 0-diff dictionary+cursor must refuse 9 net changes");
        assert!(
            matches!(err_no_net, Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Memory),
            "expected Memory BudgetExceeded at zero_diff_bytes, got {err_no_net:?}"
        );

        //    (d) measured streaming peak -> succeeds cleanly and stays within cap
        let (count, used) =
            run_with_cap(streaming_bytes).expect("cap at measured streaming peak must succeed");
        assert_eq!(count, 9);
        assert!(used <= streaming_bytes);
    }

    #[test]
    fn streaming_diff_filtered_target_delta_rows_do_not_reject_max_quads() {
        // Finding 1 / Round 2 Finding 3: > 2 * max_quads reachable target delta rows
        // (reusing one shared subject and moved predicate with distinct inline integer
        // objects, on a source >= STREAMING_DIFF_MIN_ROWS so public dispatch selects
        // streaming) with an absent `only_terms` filter must succeed with an empty diff
        // instead of failing `BudgetKind::Rows`.
        let dir = tempfile::tempdir().unwrap();
        let store = open_flat_diff_store(&dir.path().join("db"));

        let mut init_nq = String::with_capacity(4_200 * 64);
        for i in 0..4_100usize {
            init_nq.push_str(&format!(
                "<urn:f1:base_s{i:05}> <urn:f1:base_p> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
            ));
        }
        init_nq.push_str(
            "<urn:f1:shared_s> <urn:f1:moved_p> \"0\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n\
             <urn:f1:shared_s> <urn:f1:anchor_p> \"anchor\" .\n",
        );
        store
            .load_base(&[crate::io::Source::from_bytes(
                init_nq.into_bytes(),
                oxrdfio::RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let sa = store.snapshot();
        assert!(sa.len() >= STREAMING_DIFF_MIN_ROWS);
        assert_eq!(sa.lookup_iri("urn:f1:shared_s").unwrap().tag(), Tag::Vocab);
        assert_eq!(sa.lookup_iri("urn:f1:moved_p").unwrap().tag(), Tag::Vocab);

        // Rebuild Gen 2 without `<urn:f1:moved_p>` while keeping `<urn:f1:shared_s>` in
        // base vocab, then insert 8,500 target delta rows (> 2 * 4,097 = 8,194) reusing
        // `<urn:f1:shared_s>` and `<urn:f1:moved_p>` with distinct inline integer objects.
        crate::sparql::update::update(
            &store,
            "DELETE DATA { <urn:f1:shared_s> <urn:f1:moved_p> 0 . }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();

        let target_rows = 8_500usize;
        let mut ins_body = String::from("INSERT DATA { ");
        for i in 0..target_rows {
            ins_body.push_str(&format!("<urn:f1:shared_s> <urn:f1:moved_p> {i} . "));
        }
        ins_body.push('}');
        crate::sparql::update::update(&store, &ins_body, &Default::default()).unwrap();
        let sb = store.snapshot();
        assert_eq!(sb.lookup_iri("urn:f1:shared_s").unwrap().tag(), Tag::Vocab);
        assert_eq!(sb.lookup_iri("urn:f1:moved_p").unwrap().tag(), Tag::Delta);
        assert!(
            should_use_streaming_diff(&sa, &sb, &[], &[], false).unwrap(),
            "public dispatch must select streaming diff for >= 4,096 source rows"
        );

        let max_quads = 4_097u64;
        // Explicitly assert that > 2 * max_quads target delta rows enter the reachable partition.
        let probe_opts = DiffOptions::default();
        let probe_net = Net {
            admission: None,
            map: FxHashMap::default(),
            opts: &probe_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        let base_map = build_base_vocab_map(&sa, &sb, &probe_net).unwrap();
        let reachable_target_delta_rows = Delta::range(&sb.delta.ins[Perm::Gspo.index()], &[])
            .filter(|k| {
                has_delta_slot(k) && base_map.b_delta_reachable.all_delta_slots_reachable(k)
            })
            .count() as u64;
        assert_eq!(reachable_target_delta_rows, target_rows as u64);
        assert!(
            reachable_target_delta_rows > 2 * max_quads,
            "expected > {} reachable target delta rows, got {}",
            2 * max_quads,
            reachable_target_delta_rows
        );

        let absent = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("urn:f1:absent"));
        let opts = DiffOptions {
            max_quads,
            ..Default::default()
        }
        .only_terms([&absent]);

        let public_changes = compare_changes(&sa, &sb, &opts)
            .expect("public streaming diff must succeed on > 2 * max_quads filtered target rows");
        assert!(public_changes.is_empty());

        let (_, streaming_changes) = run_diff_fn(&sa, &sb, &opts, true)
            .expect("streaming diff must succeed on > 2 * max_quads filtered target rows");
        assert!(streaming_changes.is_empty());

        let unbounded_filtered = DiffOptions::default().only_terms([&absent]);
        let (_, selective_changes) = run_diff_fn(&sa, &sb, &unbounded_filtered, false).unwrap();
        assert_eq!(streaming_changes, selective_changes);
    }

    #[test]
    fn streaming_diff_dense_base_to_delta_and_delta_to_base_bound_staging() {
        // Finding 2: > EXCEPTIONAL_STAGE_CAP (5,000 > 4,096) dense base-to-delta AND
        // delta-to-base rows spill to O(1)-staging membership probes and match selective
        // diff with bounded memory admission (both empty net diff and small net diff).
        let dir = tempfile::tempdir().unwrap();
        let store = open_flat_diff_store(&dir.path().join("db"));

        let dense_n = EXCEPTIONAL_STAGE_CAP + 904; // 5,000 rows
        let mut init_nq = String::new();
        for i in 0..dense_n {
            init_nq.push_str(&format!(
                "<urn:dense:s{i:05}> <urn:dense:moved_p> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
            ));
        }
        init_nq.push_str("<urn:dense:anchor> <urn:dense:anchor_p> \"anchor\" .\n");
        store
            .load_base(&[crate::io::Source::from_bytes(
                init_nq.into_bytes(),
                oxrdfio::RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let sa = store.snapshot();
        assert_eq!(
            sa.lookup_iri("urn:dense:moved_p").unwrap().tag(),
            Tag::Vocab
        );

        // Drop all `<urn:dense:moved_p>` quads via bulk-free delete + compact so `moved_p`
        // leaves Gen 2's base vocab, then re-insert the EXACT same 5,000 quads into Gen 2's
        // delta so every single one of those 5,000 rows is base-to-delta with 0 net diff!
        crate::sparql::update::update(
            &store,
            "DELETE WHERE { ?s <urn:dense:moved_p> ?o }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();

        let mut ins_body = String::from("INSERT DATA { ");
        for i in 0..dense_n {
            ins_body.push_str(&format!("<urn:dense:s{i:05}> <urn:dense:moved_p> {i} . "));
        }
        ins_body.push('}');
        crate::sparql::update::update(&store, &ins_body, &Default::default()).unwrap();
        let sb_identical = store.snapshot();
        assert_eq!(
            sb_identical.lookup_iri("urn:dense:moved_p").unwrap().tag(),
            Tag::Delta
        );

        // 1. Empty net diff with 5,000 base-to-delta rows (forward: u2_probe_mode) and
        //    5,000 delta-to-base rows (reverse: u1_delta_probe_mode), under max_quads = 10.
        let opts = DiffOptions {
            max_quads: 10,
            ..Default::default()
        };
        let mut net_fwd = Net {
            admission: None,
            map: FxHashMap::default(),
            opts: &opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa, &sb_identical, &[], &[], &mut net_fwd)
            .expect("dense 5,000 base-to-delta with 0 net diff must succeed under max_quads=10");
        assert!(net_fwd.map.is_empty());

        let mut net_rev = Net {
            admission: None,
            map: FxHashMap::default(),
            opts: &opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sb_identical, &sa, &[], &[], &mut net_rev)
            .expect("dense 5,000 delta-to-base with 0 net diff must succeed under max_quads=10");
        assert!(net_rev.map.is_empty());

        // Verify admitted memory for dense 5,000 base-to-delta stays bounded (no b_delta_rows
        // staging and source staging capped at EXCEPTIONAL_STAGE_CAP).
        let used = std::cell::Cell::new(0u64);
        let admit = |bytes: u64| {
            used.set(used.get().saturating_add(bytes));
            Ok(())
        };
        let unbounded = DiffOptions::default();
        let mut metered_net = Net {
            admission: Some(&admit),
            map: FxHashMap::default(),
            opts: &unbounded,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa, &sb_identical, &[], &[], &mut metered_net).unwrap();
        assert!(metered_net.map.is_empty());
        // Dictionary + EXCEPTIONAL_STAGE_CAP keys (128 KiB) + reverse cache is well under
        // staging all 5,000 source + 5,000 target rows + full keys (and much smaller than selective).
        let max_expected = sa.generation.vocab.len() * size_of::<Id>() as u64
            + (EXCEPTIONAL_STAGE_CAP as u64) * size_of::<Key>() as u64 * 2
            + (512 << 10);
        assert!(
            used.get() < max_expected,
            "dense base-to-delta admission ({}) exceeded bounded staging ceiling ({max_expected})",
            used.get()
        );

        // 2. Now mutate 4 rows (2 removed, 2 added) and verify exact differential equality
        //    in BOTH directions (exercising u2_probe_mode AND u1_delta_probe_mode with diffs!).
        crate::sparql::update::update(
            &store,
            "DELETE DATA { \
               <urn:dense:s00000> <urn:dense:moved_p> 0 . \
               <urn:dense:s04999> <urn:dense:moved_p> 4999 . \
             }; \
             INSERT DATA { \
               <urn:dense:extra1> <urn:dense:moved_p> 90001 . \
               <urn:dense:s00001> <urn:dense:moved_p> 90002 . \
             }",
            &Default::default(),
        )
        .unwrap();
        let sb_mut = store.snapshot();
        let fwd = assert_streaming_matches_selective(
            &sa,
            &sb_mut,
            &DiffOptions::default(),
            "dense b2d fwd",
        );
        assert_eq!(fwd.len(), 4);
        let rev = assert_streaming_matches_selective(
            &sb_mut,
            &sa,
            &DiffOptions::default(),
            "dense d2b rev",
        );
        assert_eq!(rev.len(), 4);
    }

    #[test]
    fn streaming_diff_honors_cancellation_on_held_delta_lock_skipped_rows_and_sort() {
        // Finding 3: (a) held DeltaVocab write lock must honor deadline/cancellation,
        // (b) skipped rows in prepass and main scan must poll cancellation, and
        // (c) `sort_keys_checked` must poll cancellation on large slices.
        let dir = tempfile::tempdir().unwrap();
        let store = open_flat_diff_store(&dir.path().join("db"));

        // Gen 1: base quad + 1 delta term (`<urn:lock:d0>`).
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:lock:base> <urn:lock:p> 1 . }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:lock:d0> <urn:lock:p> 2 . }",
            &Default::default(),
        )
        .unwrap();
        let sa = store.snapshot();

        // Gen 2: different generation with `<urn:lock:base>` and `<urn:lock:d0>`.
        store.compact().unwrap();
        let sb = store.snapshot();
        assert!(!Arc::ptr_eq(&sa.generation, &sb.generation));

        // (a) Hold `sa.generation.dvocab` write lock on another thread; `copy_dvocab_key`
        //     must time out cleanly instead of blocking indefinitely.
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gen_a = Arc::clone(&sa.generation);
        let holder = std::thread::spawn(move || {
            let _guard = gen_a.dvocab.write_guard_for_test();
            let _ = locked_tx.send(());
            let _ = release_rx.recv_timeout(std::time::Duration::from_secs(10));
        });
        locked_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();

        let (res_tx, res_rx) = std::sync::mpsc::channel();
        let sa_c = sa.clone();
        let sb_c = sb.clone();
        std::thread::spawn(move || {
            let opts = DiffOptions {
                deadline: Some(Instant::now() + std::time::Duration::from_millis(50)),
                ..Default::default()
            };
            let mut net = Net {
                admission: None,
                map: FxHashMap::default(),
                opts: &opts,
                readable: FxHashMap::default(),
                tally: None,
            };
            let _ = res_tx.send(compare_states_streaming(&sa_c, &sb_c, &[], &[], &mut net));
        });
        let got = res_rx.recv_timeout(std::time::Duration::from_secs(2));
        let _ = release_tx.send(());
        holder.join().unwrap();
        let lock_res =
            got.expect("compare_states_streaming must not hang on held dvocab write lock");
        assert!(
            matches!(lock_res, Err(Error::Timeout)),
            "expected Timeout on held dvocab write lock, got {lock_res:?}"
        );

        // (b1) Skipped rows in source overlay prepass: Row 1 (`<urn:a_first> <urn:skip:p>
        //      <urn:delta_trigger_13>`) is unmappable in `sb_skip`, caches `<urn:delta_trigger_13>`
        //      in both `delta_a_to_b` and `keys_a.seen`, inserts Row 1 into `net.map`, and flips
        //      the cancel flag on that `net.toggle` admission. Rows 2..=5,001 are 5,000
        //      base/inline-only rows (`<urn:m_skip>`, no `Tag::Delta` slots) skipped by the
        //      prepass, followed by Row 5,002 (`<urn:zz_after_skip> <urn:skip:p>
        //      <urn:delta_trigger_13>`) which reuses the already-cached `<urn:delta_trigger_13>`
        //      (never touching `dvocab` / `copy_dvocab_key`!). Removing the periodic prepass
        //      poll reaches Row 5,002, admits `<urn:zz_after_skip>`, and inserts a 2nd entry
        //      into `skip_net.map`, deterministically failing both assertions below.
        let skip_dir = tempfile::tempdir().unwrap();
        let skip_store = open_flat_diff_store(&skip_dir.path().join("db"));
        let skip_first_s = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("urn:a_first"));
        let skip_p = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("urn:skip:p"));
        let skip_delta_o =
            oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("urn:delta_trigger_13"));
        crate::sparql::update::update(
            &skip_store,
            "INSERT DATA { \
               <urn:a_first> <urn:skip:p> 0 . \
               <urn:m_skip> <urn:skip:p> 0 . \
               <urn:zz_after_skip> <urn:skip:p> 0 . \
             }",
            &Default::default(),
        )
        .unwrap();
        skip_store.compact().unwrap();

        let mut ins_skip =
            String::from("INSERT DATA { <urn:a_first> <urn:skip:p> <urn:delta_trigger_13> . ");
        for i in 1..=5_000usize {
            ins_skip.push_str(&format!("<urn:m_skip> <urn:skip:p> {i} . "));
        }
        ins_skip.push_str("<urn:zz_after_skip> <urn:skip:p> <urn:delta_trigger_13> . }");
        crate::sparql::update::update(&skip_store, &ins_skip, &Default::default()).unwrap();
        let sa_skip = skip_store.snapshot();
        assert_eq!(sa_skip.delta.inserts(), 5_002);
        assert_eq!(sa_skip.dvocab_len, 1);

        // Remove `<urn:delta_trigger_13>` before compacting Gen 2 so Row 1 and Row 5,002
        // are both unmappable removals sharing the single cached `Tag::Delta` object.
        crate::sparql::update::update(
            &skip_store,
            "DELETE WHERE { ?s <urn:skip:p> <urn:delta_trigger_13> }",
            &Default::default(),
        )
        .unwrap();
        skip_store.compact().unwrap();
        let sb_skip = skip_store.snapshot();
        assert!(sb_skip.lookup_iri("urn:delta_trigger_13").is_none());

        let prepass_trigger_bytes = (256
            + crate::id::term_key(&skip_first_s).len()
            + crate::id::term_key(&skip_p).len()
            + crate::id::term_key(&skip_delta_o).len()) as u64;
        let flag = Arc::new(AtomicBool::new(false));
        let flipped_on_row1_emit = std::cell::Cell::new(false);
        let post_flip_admits = std::cell::Cell::new(0usize);
        let admit = |bytes: u64| {
            if flipped_on_row1_emit.get() {
                post_flip_admits.set(post_flip_admits.get() + 1);
            } else if bytes == prepass_trigger_bytes {
                flag.store(true, Ordering::Relaxed);
                flipped_on_row1_emit.set(true);
            }
            Ok(())
        };
        let skip_opts = DiffOptions {
            cancellation: Some(crate::task::Cancellation::from_flags([flag.clone()])),
            ..Default::default()
        };
        let mut skip_net = Net {
            admission: Some(&admit),
            map: FxHashMap::default(),
            opts: &skip_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        let skip_res = compare_states_streaming(&sa_skip, &sb_skip, &[], &[], &mut skip_net);
        assert!(
            flipped_on_row1_emit.get(),
            "expected cancel flag to flip on row 1 emission inside prepass"
        );
        assert!(
            matches!(skip_res, Err(Error::Cancelled)),
            "expected Cancelled while scanning 5,000 skipped prepass rows, got {skip_res:?}"
        );
        assert_eq!(
            skip_net.map.len(),
            1,
            "prepass must cancel before reaching trailing cached-delta sentinel row"
        );
        assert_eq!(
            post_flip_admits.get(),
            0,
            "prepass must cancel before admitting trailing sentinel key"
        );

        // (b2) Skipped rows in main scan (`next_regular_a`) AFTER entering the main cursor:
        //      Row 1 of `a_cursor` is an unmappable base quad in the default graph matching
        //      `only_terms`, whose `net.toggle` admission fires strictly AFTER the prepass
        //      completes and flips the cancel flag. Rows 2..=5,001 are 5,000 `a.delta.ins`
        //      delta-tagged rows skipped by `next_regular_a`, followed by Row 5,002 (another
        //      unmappable base quad in named graph `<urn:ms:z_graph>`). Removing main-scan
        //      skipped-row polling reaches Row 5,002 and inserts a 2nd entry into `net.map`.
        let ms_dir = tempfile::tempdir().unwrap();
        let ms_store = open_flat_diff_store(&ms_dir.path().join("db"));
        let trigger_obj = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            "urn:ms:unmappable_trigger_13",
        ));
        let first_s = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("urn:a_first"));
        let ms_p = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("urn:ms:p"));
        crate::sparql::update::update(
            &ms_store,
            "INSERT DATA { \
               <urn:a_first> <urn:ms:p> <urn:ms:unmappable_trigger_13> . \
               <urn:ms:anchor> <urn:ms:p> \"anchor\" . \
               GRAPH <urn:ms:z_graph> { \
                 <urn:ms:after_skip> <urn:ms:p> <urn:ms:unmappable_trigger_13> . \
               } \
             }",
            &Default::default(),
        )
        .unwrap();
        ms_store.compact().unwrap();

        let mut ms_ins = String::from("INSERT DATA { ");
        for i in 1..=5_000usize {
            ms_ins.push_str(&format!("<urn:ms:delta_s> <urn:ms:p> {i} . "));
        }
        ms_ins.push('}');
        crate::sparql::update::update(&ms_store, &ms_ins, &Default::default()).unwrap();
        let sa_ms = ms_store.snapshot();
        assert_eq!(sa_ms.delta.inserts(), 5_000);
        assert_eq!(sa_ms.dvocab_len, 1);

        // Gen 2 removes `<urn:ms:unmappable_trigger_13>` and `<urn:ms:delta_s>` and compacts.
        crate::sparql::update::update(
            &ms_store,
            "DELETE WHERE { ?s <urn:ms:p> <urn:ms:unmappable_trigger_13> }; \
             DELETE WHERE { GRAPH <urn:ms:z_graph> { ?s ?p ?o } }; \
             DELETE WHERE { <urn:ms:delta_s> <urn:ms:p> ?o }",
            &Default::default(),
        )
        .unwrap();
        ms_store.compact().unwrap();
        let sb_ms = ms_store.snapshot();
        assert!(sb_ms.lookup_iri("urn:ms:unmappable_trigger_13").is_none());
        assert!(sb_ms.lookup_iri("urn:ms:delta_s").is_none());

        let trigger_toggle_bytes = (256
            + crate::id::term_key(&first_s).len()
            + crate::id::term_key(&ms_p).len()
            + crate::id::term_key(&trigger_obj).len()) as u64;
        let ms_flag = Arc::new(AtomicBool::new(false));
        let entered_main_scan = std::cell::Cell::new(false);
        let ms_post_flip_admits = std::cell::Cell::new(0usize);
        let ms_admit = |bytes: u64| {
            if entered_main_scan.get() {
                ms_post_flip_admits.set(ms_post_flip_admits.get() + 1);
            } else if bytes == trigger_toggle_bytes {
                ms_flag.store(true, Ordering::Relaxed);
                entered_main_scan.set(true);
            }
            Ok(())
        };
        let ms_opts = DiffOptions {
            cancel: Some(ms_flag.clone()),
            ..Default::default()
        }
        .only_terms([&trigger_obj]);
        let mut ms_net = Net {
            admission: Some(&ms_admit),
            map: FxHashMap::default(),
            opts: &ms_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        let ms_res = compare_states_streaming(&sa_ms, &sb_ms, &[], &[], &mut ms_net);
        assert!(
            entered_main_scan.get(),
            "expected cancel flag to flip on row 1 inside next_regular_a"
        );
        assert!(
            matches!(ms_res, Err(Error::Cancelled)),
            "expected Cancelled while skipping 5,000 delta rows in next_regular_a, got {ms_res:?}"
        );
        assert_eq!(
            ms_net.map.len(),
            1,
            "main scan must cancel before reaching trailing named-graph row"
        );
        assert_eq!(
            ms_post_flip_admits.get(),
            0,
            "no further admissions must occur after main-scan cancellation"
        );

        // (c) `sort_keys_checked` sorts correctly and honors cancellation mid-sort AFTER
        //     the entry check has passed (removing interior sift-down polling fails this).
        let mut keys: Vec<Key> = (0..1_024u64)
            .rev()
            .map(|i| [1, i * 7 % 1_024, i, i ^ 0x55])
            .collect();
        let mut expected = keys.clone();
        expected.sort_unstable();
        sort_keys_checked(&mut keys, &DiffOptions::default()).unwrap();
        assert_eq!(keys, expected);

        let mut cancelled_keys: Vec<Key> = (0..1_024u64).rev().map(|i| [0, 0, 0, i]).collect();
        let mut checks = 0usize;
        let sort_err = sort_keys_checked_with(&mut cancelled_keys, || {
            checks += 1;
            if checks >= 2 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(
            matches!(sort_err, Err(Error::Cancelled)),
            "expected Cancelled on first interior sort poll, got {sort_err:?}"
        );
        assert_eq!(
            checks, 2,
            "expected entry check (1) + first interior sift-down check (2)"
        );
        assert!(
            !cancelled_keys.windows(2).all(|w| w[0] <= w[1]),
            "sort must abort mid-heapsort before the slice becomes sorted"
        );
    }

    #[test]
    fn metered_id_map_pre_admits_bucket_boundaries_and_reuses_after_clear() {
        // Finding 4: verify exact bucket-boundary admission before allocation, refusal at
        // peak - 1, and zero double-charging across repeated `clear()` cycles.
        use sparkles_budget::sizes::table_bytes_for;

        let cap_1 = 3usize;
        let cap_2 = 7usize;
        let cap_3 = 14usize;
        let b1 = table_bytes_for::<(u64, Id)>(cap_1) as u64;
        let b2 = table_bytes_for::<(u64, Id)>(cap_2) as u64;
        let b3 = table_bytes_for::<(u64, Id)>(cap_3) as u64;

        let opts = DiffOptions::default();
        let used = std::cell::Cell::new(0u64);
        let admit = |bytes: u64| {
            used.set(used.get().saturating_add(bytes));
            Ok(())
        };
        let net = Net {
            admission: Some(&admit),
            map: FxHashMap::default(),
            opts: &opts,
            readable: FxHashMap::default(),
            tally: None,
        };

        let mut map: MeteredIdMap<u64> = MeteredIdMap::new(cap_3);
        // Insert 1..=3 -> first bucket table (cap 3) charged once.
        for i in 0..3u64 {
            map.insert(i, Id::new(crate::id::Tag::Vocab, i), &net)
                .unwrap();
        }
        assert_eq!(used.get(), b1);
        assert_eq!(map.table_capacity, cap_1);

        // Insert 4..=7 -> grows to cap 7; peak during rehash is b1 + b2.
        for i in 3..7u64 {
            map.insert(i, Id::new(crate::id::Tag::Vocab, i), &net)
                .unwrap();
        }
        assert_eq!(used.get(), b1 + b2);
        assert_eq!(map.table_capacity, cap_2);

        // Insert 8..=14 -> grows to cap 14; peak during rehash is b2 + b3.
        for i in 7..14u64 {
            map.insert(i, Id::new(crate::id::Tag::Vocab, i), &net)
                .unwrap();
        }
        let expected_peak = b2 + b3;
        assert_eq!(used.get(), expected_peak);
        assert_eq!(map.table_capacity, cap_3);

        // Trigger multiple `clear()` cycles (3 full refills = 42 new keys): ZERO extra bytes!
        for cycle in 1..=3u64 {
            for j in 0..14u64 {
                let k = cycle * 100 + j;
                map.insert(k, Id::new(crate::id::Tag::Vocab, k), &net)
                    .unwrap();
            }
        }
        assert_eq!(
            used.get(),
            expected_peak,
            "post-clear reuse must charge zero duplicate bytes"
        );
        assert_eq!(map.table_capacity, cap_3);

        // Tight cap 1 byte below first bucket allocation must refuse BEFORE inserting.
        let tight_used = std::cell::Cell::new(0u64);
        let tight_admit = |bytes: u64| {
            let next = tight_used.get().saturating_add(bytes);
            if next > b1 - 1 {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: b1 - 1,
                    requested: next,
                }));
            }
            tight_used.set(next);
            Ok(())
        };
        let tight_net = Net {
            admission: Some(&tight_admit),
            map: FxHashMap::default(),
            opts: &opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        let mut tight_map: MeteredIdMap<u64> = MeteredIdMap::new(cap_3);
        let err = tight_map
            .insert(1, Id::new(crate::id::Tag::Vocab, 1), &tight_net)
            .expect_err("cap below initial bucket size must refuse");
        assert!(matches!(
            err,
            Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Memory
        ));
        assert!(tight_map.map.is_empty());
        assert_eq!(tight_map.table_capacity, 0);
    }

    #[test]
    fn push_admitted_key_uses_bounded_chunk_growth_under_tight_caps() {
        // Finding 5: pushing 1,500 keys under both honest and opaque tight memory caps
        // must never degrade into 1-row quadratic reallocations.
        let opts = DiffOptions::default();

        // 1. Honest tight cap allowing exactly 1,500 keys (48,000 bytes).
        let cap_bytes = 1_500u64 * size_of::<Key>() as u64;
        let used = std::cell::Cell::new(0u64);
        let admit = |bytes: u64| {
            let next = used.get().saturating_add(bytes);
            if next > cap_bytes {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: cap_bytes,
                    requested: next,
                }));
            }
            used.set(next);
            Ok(())
        };
        let net = Net {
            admission: Some(&admit),
            map: FxHashMap::default(),
            opts: &opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        let mut keys = Vec::new();
        let mut admitted_cap = 0usize;
        let mut reallocs = 0usize;
        let mut prev_cap = 0usize;
        for i in 0..1_500u64 {
            push_admitted_key(
                &mut keys,
                &mut admitted_cap,
                [0, 0, 0, i],
                EXCEPTIONAL_STAGE_CAP,
                &net,
            )
            .unwrap();
            if keys.capacity() != prev_cap {
                reallocs += 1;
                prev_cap = keys.capacity();
            }
        }
        assert_eq!(keys.len(), 1_500);
        assert_eq!(used.get(), cap_bytes);
        // Doubling 64->128->256->512->1024 then single jump to 1500 = 6 allocations!
        assert!(
            reallocs <= 8,
            "honest tight cap should jump in bounded steps, got {reallocs} reallocs"
        );
        // Key 1,501 must fail cleanly.
        assert!(matches!(
            push_admitted_key(
                &mut keys,
                &mut admitted_cap,
                [0, 0, 0, 1_500],
                EXCEPTIONAL_STAGE_CAP,
                &net,
            ),
            Err(Error::BudgetExceeded(ref b)) if b.kind == crate::BudgetKind::Memory
        ));

        // 2. Opaque tight cap (reports limit=0 in BudgetExceeded) allowing 1,536 keys (24 * 64).
        let opaque_cap = 1_536u64 * size_of::<Key>() as u64;
        let opaque_used = std::cell::Cell::new(0u64);
        let opaque_admit = |bytes: u64| {
            let next = opaque_used.get().saturating_add(bytes);
            if next > opaque_cap {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            opaque_used.set(next);
            Ok(())
        };
        let opaque_net = Net {
            admission: Some(&opaque_admit),
            map: FxHashMap::default(),
            opts: &opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        let mut opaque_keys = Vec::new();
        let mut opaque_admitted = 0usize;
        let mut opaque_reallocs = 0usize;
        let mut opaque_prev = 0usize;
        for i in 0..1_536u64 {
            push_admitted_key(
                &mut opaque_keys,
                &mut opaque_admitted,
                [0, 0, 0, i],
                EXCEPTIONAL_STAGE_CAP,
                &opaque_net,
            )
            .unwrap();
            if opaque_keys.capacity() != opaque_prev {
                opaque_reallocs += 1;
                opaque_prev = opaque_keys.capacity();
            }
        }
        assert_eq!(opaque_keys.len(), 1_536);
        assert!(
            opaque_reallocs <= 12,
            "opaque tight cap must use bounded halving chunks, got {opaque_reallocs} reallocs"
        );
    }

    #[test]
    fn public_store_diff_exercises_streaming_compare_step_with_wal_cancellations() {
        // Finding 6a: force `Store::diff` through `[Step::Log, Step::Compare, Step::Log]`
        // with > STREAMING_DIFF_MIN_ROWS quads, retained WAL edits on both sides, and
        // cross-step cancelling changes, verifying ordered signed quad keys in both directions.
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            &dir.path().join("db"),
            StoreOptions {
                bulk_threshold: 10,
                change_log: false,
                ..Default::default()
            },
        )
        .unwrap();
        store
            .set_retention(crate::history::Retention {
                keep_commits: Some(200),
                keep_age_ms: None,
                max_bytes: None,
            })
            .unwrap();

        // Commit 1 (Bulk): 4,500 quads -> Gen 1 base.
        let mut base_nq = String::new();
        for i in 0..4_500usize {
            base_nq.push_str(&format!(
                "<urn:pub:s{i:05}> <urn:pub:p> <urn:pub:o{i:05}> .\n"
            ));
        }
        base_nq.push_str("<urn:pub:cancel_del> <urn:pub:p> \"will-return-in-bulk\" .\n");
        base_nq.push_str("<urn:pub:stay_del> <urn:pub:p> \"deleted-in-step1\" .\n");
        store
            .load(&[crate::io::Source::from_bytes(
                base_nq.into_bytes(),
                oxrdfio::RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let c_from = store.head_commit().seq;
        let snap_from = store.snapshot();

        // Commit 2 (WAL in Gen 1 -> Step::Log before Compare):
        // - insert `cancel_ins` (will be deleted in Commit 4 after bulk!)
        // - delete `cancel_del` (will be re-inserted by Commit 3 bulk!)
        // - delete `stay_del` (survives as Remove)
        // - insert `stay_pre` (survives as Add)
        crate::sparql::update::update(
            &store,
            "INSERT DATA { \
               <urn:pub:cancel_ins> <urn:pub:p> \"cancelled-after-bulk\" . \
               <urn:pub:stay_pre> <urn:pub:p> \"added-before-bulk\" . \
             }; \
             DELETE DATA { \
               <urn:pub:cancel_del> <urn:pub:p> \"will-return-in-bulk\" . \
               <urn:pub:stay_del> <urn:pub:p> \"deleted-in-step1\" . \
             }",
            &Default::default(),
        )
        .unwrap();
        let c_pre_bulk = store.head_commit().seq;

        // Commit 3 (Bulk load -> creates Gen 2 with Step::Compare { a: c_pre_bulk, b: c_bulk }):
        // Re-inserts `cancel_del` and adds 20 bulk quads.
        let mut bulk2 =
            String::from("<urn:pub:cancel_del> <urn:pub:p> \"will-return-in-bulk\" .\n");
        for i in 0..20usize {
            bulk2.push_str(&format!(
                "<urn:pub:bulk2_{i:02}> <urn:pub:p> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
            ));
        }
        store
            .load(&[crate::io::Source::from_bytes(
                bulk2.into_bytes(),
                oxrdfio::RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let c_bulk = store.head_commit().seq;

        // Commit 4 (WAL in Gen 2 -> Step::Log after Compare):
        // Deletes `cancel_ins` (cancels Commit 2 insert across the bulk step!) and adds `stay_post`.
        crate::sparql::update::update(
            &store,
            "DELETE DATA { <urn:pub:cancel_ins> <urn:pub:p> \"cancelled-after-bulk\" . }; \
             INSERT DATA { <urn:pub:stay_post> <urn:pub:p> \"added-after-bulk\" . }",
            &Default::default(),
        )
        .unwrap();
        let c_to = store.head_commit().seq;
        let snap_to = store.snapshot();

        // Confirm the history planner actually builds `[Log, Compare, Log]`.
        let steps = store.diff_plan(c_from, c_to).unwrap();
        assert_eq!(
            steps.len(),
            3,
            "expected [Log, Compare, Log] plan, got {steps:?}"
        );
        assert!(matches!(steps[0], Step::Log { .. }));
        assert_eq!(
            steps[1],
            Step::Compare {
                a: c_pre_bulk,
                b: c_bulk
            }
        );
        assert!(matches!(steps[2], Step::Log { .. }));

        // Forward and reverse public `Store::diff` must match direct selective comparison
        // on exact ordered signed quad keys `(DiffOp, QuadKey)`.
        let diff_fwd = store
            .diff(
                &At::Commit(c_from),
                &At::Commit(c_to),
                &DiffOptions::default(),
            )
            .unwrap();
        assert_eq!(diff_fwd.method, DiffMethod::Compare);
        assert!(diff_fwd.log_changes > 0);
        assert!(
            diff_fwd.compared >= 2 * STREAMING_DIFF_MIN_ROWS,
            "expected streaming cross-gen Compare step to read >= {} quads, got {}",
            2 * STREAMING_DIFF_MIN_ROWS,
            diff_fwd.compared
        );

        let (_, expected_fwd) =
            run_diff_fn(&snap_from, &snap_to, &DiffOptions::default(), false).unwrap();
        let actual_fwd: Vec<(QuadKey, bool)> = diff_fwd
            .keys()
            .map(|(op, k)| (k.clone(), op == DiffOp::Add))
            .collect();
        assert_eq!(actual_fwd, expected_fwd);
        assert_eq!(diff_fwd.removed, 1);
        assert_eq!(diff_fwd.added, 22);

        let diff_rev = store
            .diff(
                &At::Commit(c_to),
                &At::Commit(c_from),
                &DiffOptions::default(),
            )
            .unwrap();
        assert_eq!(diff_rev.method, DiffMethod::Compare);
        let (_, expected_rev) =
            run_diff_fn(&snap_to, &snap_from, &DiffOptions::default(), false).unwrap();
        let actual_rev: Vec<(QuadKey, bool)> = diff_rev
            .keys()
            .map(|(op, k)| (k.clone(), op == DiffOp::Add))
            .collect();
        assert_eq!(actual_rev, expected_rev);
        assert_eq!(diff_rev.removed, 22);
        assert_eq!(diff_rev.added, 1);
    }

    #[test]
    fn streaming_diff_covers_block_boundary_lang_triple_terms_and_empty_endpoints() {
        // Finding 6b: 32,768-row block boundary, language-tagged literals, RDF 1.2 triple
        // terms, and empty endpoints.
        let dir = tempfile::tempdir().unwrap();
        let store = open_flat_diff_store(&dir.path().join("db"));

        // 1. Empty endpoint `a` (Gen 1 empty) vs non-empty `b` (Gen 2 with > BLOCK_ROWS quads,
        //    language-tagged literals, and RDF 1.2 triple terms).
        let snap_empty_a = store.snapshot();

        let total_rows = crate::index::BLOCK_ROWS + 512; // 33,280 rows -> >= 2 base blocks
        let mut nq = String::with_capacity(total_rows * 48);
        for i in 0..total_rows {
            nq.push_str(&format!("<urn:blk:s{i:06}> <urn:blk:p> \"{i}\" .\n"));
        }
        // Language-tagged literals and RDF 1.2 triple terms (including nested triple terms).
        nq.push_str(
            "<urn:lang:1> <urn:lang:label> \"hello\"@en .\n\
             <urn:lang:1> <urn:lang:label> \"bonjour\"@fr .\n\
             <urn:lang:1> <urn:lang:label> \"color\"@en-US .\n\
             <urn:t12:claim1> <urn:t12:asserts> <<( <urn:t12:s1> <urn:t12:p1> \"v1\"@en )>> .\n\
             <urn:t12:claim2> <urn:t12:asserts> <<( <urn:t12:s2> <urn:t12:p2> <urn:t12:o2> )>> .\n\
             <urn:t12:nested_keep> <urn:t12:asserts> <<( <urn:t12:outer_s1> <urn:t12:outer_p1> <<( <urn:t12:inner_s1> <urn:t12:inner_p1> \"inner1\"@en )>> )>> .\n\
             <urn:t12:nested_move> <urn:t12:asserts> <<( <urn:t12:outer_s2> <urn:t12:outer_p2> <<( <urn:t12:inner_s2> <urn:t12:inner_p2> <urn:t12:inner_o2> )>> )>> .\n",
        );
        store
            .load(&[crate::io::Source::from_bytes(
                nq.into_bytes(),
                oxrdfio::RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let sa = store.snapshot();
        assert!(
            sa.perm(Perm::Gspo).blocks.len() >= 2,
            "expected >= 2 GSPO blocks past BLOCK_ROWS ({}), got {}",
            crate::index::BLOCK_ROWS,
            sa.perm(Perm::Gspo).blocks.len()
        );

        // Empty `a` -> non-empty `b` and non-empty `a` -> empty `b` (empty vocab endpoint).
        let from_empty = assert_streaming_matches_selective(
            &snap_empty_a,
            &sa,
            &DiffOptions::default(),
            "empty->full",
        );
        assert_eq!(from_empty.len(), sa.len() as usize);
        let to_empty = assert_streaming_matches_selective(
            &sa,
            &snap_empty_a,
            &DiffOptions::default(),
            "full->empty",
        );
        assert_eq!(to_empty.len(), sa.len() as usize);

        // 2. Mutate right at block boundaries (row 0, BLOCK_ROWS - 1, BLOCK_ROWS, last row),
        //    plus language-tagged literals and RDF 1.2 triple terms (including base->delta!).
        let bnd_prev = crate::index::BLOCK_ROWS - 1;
        let bnd_next = crate::index::BLOCK_ROWS;
        let last = total_rows - 1;
        crate::sparql::update::update(
            &store,
            &format!(
                "DELETE DATA {{ \
                   <urn:blk:s000000> <urn:blk:p> \"0\" . \
                   <urn:blk:s{bnd_prev:06}> <urn:blk:p> \"{bnd_prev}\" . \
                   <urn:blk:s{bnd_next:06}> <urn:blk:p> \"{bnd_next}\" . \
                   <urn:blk:s{last:06}> <urn:blk:p> \"{last}\" . \
                   <urn:lang:1> <urn:lang:label> \"bonjour\"@fr . \
                   <urn:t12:claim2> <urn:t12:asserts> <<( <urn:t12:s2> <urn:t12:p2> <urn:t12:o2> )>> . \
                   <urn:t12:nested_move> <urn:t12:asserts> <<( <urn:t12:outer_s2> <urn:t12:outer_p2> <<( <urn:t12:inner_s2> <urn:t12:inner_p2> <urn:t12:inner_o2> )>> )>> . \
                 }}; \
                 INSERT DATA {{ \
                   <urn:blk:s{bnd_prev:06}> <urn:blk:p> \"boundary-prev\" . \
                   <urn:blk:s{bnd_next:06}> <urn:blk:p> \"boundary-next\" . \
                   <urn:lang:1> <urn:lang:label> \"hola\"@es . \
                   <urn:t12:claim3> <urn:t12:asserts> <<( <urn:t12:s3> <urn:t12:p3> \"v3\"@es )>> . \
                   <urn:t12:nested_add> <urn:t12:asserts> <<( <urn:t12:outer_s3> <urn:t12:outer_p3> <<( <urn:t12:inner_s3> <urn:t12:inner_p3> \"inner3\"@fr )>> )>> . \
                 }}"
            ),
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();
        // Re-insert `claim2` and `nested_move` triple terms into target delta (base-to-delta
        // nested RDF 1.2 triple term!) and add a boundary delta deletion in `sb.delta.del`.
        crate::sparql::update::update(
            &store,
            "INSERT DATA { \
               <urn:t12:claim2> <urn:t12:asserts> <<( <urn:t12:s2> <urn:t12:p2> <urn:t12:o2> )>> . \
               <urn:t12:nested_move> <urn:t12:asserts> <<( <urn:t12:outer_s2> <urn:t12:outer_p2> <<( <urn:t12:inner_s2> <urn:t12:inner_p2> <urn:t12:inner_o2> )>> )>> . \
             }; \
             DELETE DATA { \
               <urn:blk:s000001> <urn:blk:p> \"1\" . \
             }",
            &Default::default(),
        )
        .unwrap();
        let sb = store.snapshot();
        assert!(sb.perm(Perm::Gspo).blocks.len() >= 2);
        assert_eq!(sb.lookup_iri("urn:t12:claim2").unwrap().tag(), Tag::Delta);

        let nested_move_term = oxrdf::Term::Triple(Box::new(oxrdf::Triple::new(
            oxrdf::NamedNode::new_unchecked("urn:t12:outer_s2"),
            oxrdf::NamedNode::new_unchecked("urn:t12:outer_p2"),
            oxrdf::Term::Triple(Box::new(oxrdf::Triple::new(
                oxrdf::NamedNode::new_unchecked("urn:t12:inner_s2"),
                oxrdf::NamedNode::new_unchecked("urn:t12:inner_p2"),
                oxrdf::NamedNode::new_unchecked("urn:t12:inner_o2"),
            ))),
        )));
        let nested_move_key = crate::id::term_key(&nested_move_term);
        assert_eq!(
            sa.lookup_key(&nested_move_key).unwrap().tag(),
            Tag::Vocab,
            "nested RDF 1.2 triple term must be Tag::Vocab in Gen 1"
        );
        assert_eq!(
            sb.lookup_key(&nested_move_key).unwrap().tag(),
            Tag::Delta,
            "nested RDF 1.2 triple term must move to Tag::Delta in Gen 2"
        );

        let bnd_fwd = assert_streaming_matches_selective(
            &sa,
            &sb,
            &DiffOptions::default(),
            "block-boundary+lang+rdf12 fwd",
        );
        assert_eq!(bnd_fwd.len(), 11);
        let bnd_rev = assert_streaming_matches_selective(
            &sb,
            &sa,
            &DiffOptions::default(),
            "block-boundary+lang+rdf12 rev",
        );
        assert_eq!(bnd_rev.len(), 11);

        // 3. Tombstoned-empty endpoint: clear all quads in a new generation's delta without
        //    compacting (non-empty `vocab`, 0 live quads).
        crate::sparql::update::update(&store, "CLEAR ALL", &Default::default()).unwrap();
        let sb_tombstoned_empty = store.snapshot();
        assert_eq!(sb_tombstoned_empty.len(), 0);
        assert!(!sb_tombstoned_empty.generation.vocab.is_empty());
        let tomb_fwd = assert_streaming_matches_selective(
            &sa,
            &sb_tombstoned_empty,
            &DiffOptions::default(),
            "full->tombstoned-empty",
        );
        assert_eq!(tomb_fwd.len(), sa.len() as usize);
        let tomb_rev = assert_streaming_matches_selective(
            &sb_tombstoned_empty,
            &sa,
            &DiffOptions::default(),
            "tombstoned-empty->full",
        );
        assert_eq!(tomb_rev.len(), sa.len() as usize);
    }

    #[test]
    fn streaming_diff_dense_probes_enforce_cold_lookup_memory_and_cancellation() {
        // Round 2 Finding 1: dense fallback probes in BOTH directions (`u1_delta_probe_mode`
        // probing `b` and `u2_probe_mode` probing `a`) must execute controlled point lookups
        // (`contains_prepared`) with live cancellation and pre-decode memory admission.
        let dir = tempfile::tempdir().unwrap();
        let store = open_flat_diff_store(&dir.path().join("db"));

        // Seed 2,500 base rows (> SEG_ROWS = 2,048) with `<urn:probe:moved_p>` in Gen 1 so
        // `sa.perm(Perm::Spo)` has a full segment workspace (~107 KiB) to decode cold.
        let n_rows = crate::index::SEG_ROWS + 452; // 2,500 rows
        let mut init_nq = String::with_capacity(n_rows * 64);
        for i in 0..n_rows {
            init_nq.push_str(&format!(
                "<urn:probe:s{i:05}> <urn:probe:moved_p> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
            ));
        }
        init_nq.push_str("<urn:probe:anchor> <urn:probe:anchor_p> \"anchor\" .\n");
        store
            .load_base(&[crate::io::Source::from_bytes(
                init_nq.into_bytes(),
                oxrdfio::RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let sa = store.snapshot();
        assert_eq!(
            sa.lookup_iri("urn:probe:moved_p").unwrap().tag(),
            Tag::Vocab
        );

        // Rebuild Gen 2 without `<urn:probe:moved_p>`, then re-insert the same rows (minus 2,
        // plus 2) into Gen 2's delta so all surviving rows cross base<->delta.
        crate::sparql::update::update(
            &store,
            "DELETE WHERE { ?s <urn:probe:moved_p> ?o }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();

        let mut ins_body = String::from("INSERT DATA { ");
        for i in 1..(n_rows - 1) {
            ins_body.push_str(&format!("<urn:probe:s{i:05}> <urn:probe:moved_p> {i} . "));
        }
        ins_body.push_str(
            "<urn:probe:extra_a> <urn:probe:moved_p> 90001 . \
             <urn:probe:s00002> <urn:probe:moved_p> 90002 . }",
        );
        crate::sparql::update::update(&store, &ins_body, &Default::default()).unwrap();
        let sb = store.snapshot();
        assert_eq!(
            sb.lookup_iri("urn:probe:moved_p").unwrap().tag(),
            Tag::Delta
        );

        let cold_clone = |snap: &Snapshot| -> Snapshot {
            let mut c = snap.clone();
            c.cache = Arc::new(crate::index::BlockCache::new(64 << 20));
            c
        };
        let probe_quad_in_sa = [
            sa.lookup_iri("urn:probe:s00001").unwrap(),
            sa.lookup_iri("urn:probe:moved_p").unwrap(),
            crate::id::inline_id(&oxrdf::Term::Literal(oxrdf::Literal::from(1i64))).unwrap(),
            Id::DEFAULT_GRAPH,
        ];
        let unbounded_prep =
            crate::access::Preparation::new(crate::task::Control::default(), u64::MAX).unwrap();

        // 1. Cold point probes succeed in BOTH dense directions (using `max_quads = 16` so
        //    staging spills at 16 rows and probes the remaining ~2,480 rows against cold SPO).
        let probe_opts = DiffOptions {
            max_quads: 16,
            ..Default::default()
        };

        // 1a. Direction `sb -> sa` (`u1_delta_probe_mode` probing `cold_sa.contains_prepared`).
        let seg_workspace = (crate::index::SEG_ROWS as u64) * 52 + 1024;
        let cold_sa_1 = cold_clone(&sa);
        let cold_sb_1 = cold_clone(&sb);
        let used_d2b = std::cell::Cell::new(0u64);
        let pre_probe_d2b = std::cell::Cell::new(None);
        let admit_d2b = |bytes: u64| {
            if pre_probe_d2b.get().is_none() && bytes >= seg_workspace / 2 {
                pre_probe_d2b.set(Some(used_d2b.get()));
            }
            used_d2b.set(used_d2b.get().saturating_add(bytes));
            Ok(())
        };
        let mut net_d2b = Net {
            admission: Some(&admit_d2b),
            map: FxHashMap::default(),
            opts: &probe_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&cold_sb_1, &cold_sa_1, &[], &[], &mut net_d2b)
            .expect("cold u1_delta_probe_mode must succeed");
        assert_eq!(net_d2b.map.len(), 4);
        assert!(
            cold_sa_1.cache.hits() > 0,
            "cold u1_delta_probe_mode must populate and reuse Perm::Spo cache"
        );
        let (_, expected_rev) = run_diff_fn(&sb, &sa, &DiffOptions::default(), false).unwrap();
        let mut actual_rev: Vec<(QuadKey, bool)> = net_d2b.map.into_iter().collect();
        actual_rev.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        assert_eq!(actual_rev, expected_rev);

        // 1b. Direction `sa -> sb` (`u2_probe_mode` probing `cold_sa.contains_prepared`).
        let cold_sa_2 = cold_clone(&sa);
        let cold_sb_2 = cold_clone(&sb);
        let used_b2d = std::cell::Cell::new(0u64);
        let pre_probe_b2d = std::cell::Cell::new(None);
        let admit_b2d = |bytes: u64| {
            if pre_probe_b2d.get().is_none() && bytes >= seg_workspace / 2 {
                pre_probe_b2d.set(Some(used_b2d.get()));
            }
            used_b2d.set(used_b2d.get().saturating_add(bytes));
            Ok(())
        };
        let mut net_b2d = Net {
            admission: Some(&admit_b2d),
            map: FxHashMap::default(),
            opts: &probe_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&cold_sa_2, &cold_sb_2, &[], &[], &mut net_b2d)
            .expect("cold u2_probe_mode must succeed");
        assert_eq!(net_b2d.map.len(), 4);
        assert!(
            cold_sa_2.cache.hits() > 0,
            "cold u2_probe_mode must probe Perm::Spo cold and reuse cached columns"
        );
        let (_, expected_fwd) = run_diff_fn(&sa, &sb, &DiffOptions::default(), false).unwrap();
        let mut actual_fwd: Vec<(QuadKey, bool)> = net_b2d.map.into_iter().collect();
        actual_fwd.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        assert_eq!(actual_fwd, expected_fwd);

        // 2. Memory refusal BEFORE decode in BOTH directions: cap budget strictly between
        //    pre-probe usage and `pre_probe + seg_workspace`, verify `BudgetKind::Memory`,
        //    and prove `cold_sa.perm(Perm::Spo)` was NEVER decoded into `cold_sa.cache`.
        let pre_probe_1 = pre_probe_d2b
            .get()
            .expect("u1_delta_probe_mode must admit SPO workspace");
        let pre_probe_2 = pre_probe_b2d
            .get()
            .expect("u2_probe_mode must admit SPO workspace");

        // 2a. `u1_delta_probe_mode` refusal before decode.
        let cold_sa_ref_1 = cold_clone(&sa);
        let cold_sb_ref_1 = cold_clone(&sb);
        let cap_1 = pre_probe_1 + (seg_workspace / 2);
        let acc_1 = std::cell::Cell::new(0u64);
        let admit_ref_1 = |bytes: u64| {
            let next = acc_1.get().saturating_add(bytes);
            if next > cap_1 {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: cap_1,
                    requested: next,
                }));
            }
            acc_1.set(next);
            Ok(())
        };
        let mut net_ref_1 = Net {
            admission: Some(&admit_ref_1),
            map: FxHashMap::default(),
            opts: &probe_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        let err_1 =
            compare_states_streaming(&cold_sb_ref_1, &cold_sa_ref_1, &[], &[], &mut net_ref_1)
                .expect_err("u1_delta_probe_mode must refuse cold SPO decode above memory cap");
        assert!(matches!(
            err_1,
            Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Memory
        ));
        let hits_before_1 = cold_sa_ref_1.cache.hits();
        assert!(
            cold_sa_ref_1
                .contains_prepared(&probe_quad_in_sa, &unbounded_prep)
                .unwrap()
        );
        assert_eq!(
            cold_sa_ref_1.cache.hits(),
            hits_before_1,
            "cold SPO columns must NOT have been decoded before memory refusal (u1_delta_probe_mode)"
        );
        assert!(
            cold_sa_ref_1
                .contains_prepared(&probe_quad_in_sa, &unbounded_prep)
                .unwrap()
        );
        assert_eq!(cold_sa_ref_1.cache.hits(), hits_before_1 + 4);

        // 2b. `u2_probe_mode` refusal before decode.
        let cold_sa_ref_2 = cold_clone(&sa);
        let cold_sb_ref_2 = cold_clone(&sb);
        let cap_2 = pre_probe_2 + (seg_workspace / 2);
        let acc_2 = std::cell::Cell::new(0u64);
        let admit_ref_2 = |bytes: u64| {
            let next = acc_2.get().saturating_add(bytes);
            if next > cap_2 {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: cap_2,
                    requested: next,
                }));
            }
            acc_2.set(next);
            Ok(())
        };
        let mut net_ref_2 = Net {
            admission: Some(&admit_ref_2),
            map: FxHashMap::default(),
            opts: &probe_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        let err_2 =
            compare_states_streaming(&cold_sa_ref_2, &cold_sb_ref_2, &[], &[], &mut net_ref_2)
                .expect_err("u2_probe_mode must refuse cold SPO decode above memory cap");
        assert!(matches!(
            err_2,
            Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Memory
        ));
        let hits_before_2 = cold_sa_ref_2.cache.hits();
        assert!(
            cold_sa_ref_2
                .contains_prepared(&probe_quad_in_sa, &unbounded_prep)
                .unwrap()
        );
        assert_eq!(
            cold_sa_ref_2.cache.hits(),
            hits_before_2,
            "cold SPO columns must NOT have been decoded before memory refusal (u2_probe_mode)"
        );
        assert!(
            cold_sa_ref_2
                .contains_prepared(&probe_quad_in_sa, &unbounded_prep)
                .unwrap()
        );
        assert_eq!(cold_sa_ref_2.cache.hits(), hits_before_2 + 4);

        // 3. Cancellation inside the probe path in BOTH directions (flip cancel flag on the
        //    first SPO workspace admission inside the probe loop, verify `Error::Cancelled`
        //    and that probing aborts before finishing all rows).
        // 3a. `u1_delta_probe_mode` cancellation inside staged drain / probe loop.
        let cold_sa_c1 = cold_clone(&sa);
        let cold_sb_c1 = cold_clone(&sb);
        let cancel_1 = Arc::new(AtomicBool::new(false));
        let triggered_c1 = std::cell::Cell::new(false);
        let admit_c1 = |bytes: u64| {
            if !triggered_c1.get() && bytes >= seg_workspace / 2 {
                cancel_1.store(true, Ordering::Relaxed);
                triggered_c1.set(true);
            }
            Ok(())
        };
        let opts_c1 = DiffOptions {
            max_quads: 16,
            cancel: Some(cancel_1.clone()),
            ..Default::default()
        };
        let mut net_c1 = Net {
            admission: Some(&admit_c1),
            map: FxHashMap::default(),
            opts: &opts_c1,
            readable: FxHashMap::default(),
            tally: None,
        };
        let res_c1 = compare_states_streaming(&cold_sb_c1, &cold_sa_c1, &[], &[], &mut net_c1);
        assert!(
            triggered_c1.get(),
            "cancel must trigger inside u1 probe path"
        );
        assert!(
            matches!(res_c1, Err(Error::Cancelled)),
            "expected Cancelled inside u1_delta_probe_mode, got {res_c1:?}"
        );
        assert!(
            net_c1.map.len() < 4,
            "u1 probe must stop before completing all 4 net changes"
        );

        // 3b. `u2_probe_mode` cancellation inside Universe 2 probe loop.
        let cold_sa_c2 = cold_clone(&sa);
        let cold_sb_c2 = cold_clone(&sb);
        let cancel_2 = Arc::new(AtomicBool::new(false));
        let triggered_c2 = std::cell::Cell::new(false);
        let admit_c2 = |bytes: u64| {
            if !triggered_c2.get() && bytes >= seg_workspace / 2 {
                cancel_2.store(true, Ordering::Relaxed);
                triggered_c2.set(true);
            }
            Ok(())
        };
        let opts_c2 = DiffOptions {
            max_quads: 16,
            cancel: Some(cancel_2.clone()),
            ..Default::default()
        };
        let mut net_c2 = Net {
            admission: Some(&admit_c2),
            map: FxHashMap::default(),
            opts: &opts_c2,
            readable: FxHashMap::default(),
            tally: None,
        };
        let res_c2 = compare_states_streaming(&cold_sa_c2, &cold_sb_c2, &[], &[], &mut net_c2);
        assert!(
            triggered_c2.get(),
            "cancel must trigger inside u2 probe path"
        );
        assert!(
            matches!(res_c2, Err(Error::Cancelled)),
            "expected Cancelled inside u2_probe_mode, got {res_c2:?}"
        );
        assert!(
            net_c2.map.len() < 4,
            "u2 probe must stop before completing all 4 net changes"
        );
    }

    #[test]
    fn streaming_diff_honors_max_quads_staging_cap_and_opaque_memory_probe_fallback() {
        // Round 2 Finding 2:
        // (1) Switch to controlled probes before exceptional staging crosses `opts.max_quads`
        //     (so matching/filtered exceptional rows succeed without exceeding `max_quads`).
        // (2) When staging cannot grow under a tight opaque memory cap (e.g. 1 Key credit vs
        //     64-key growth), switch to controlled probes instead of aborting with a false
        //     memory refusal.
        let dir = tempfile::tempdir().unwrap();
        let store = open_flat_diff_store(&dir.path().join("db"));

        // Seed 200 rows using `<urn:mq:p_b2d>` (will move base->delta) + anchor.
        let mut init_nq = String::new();
        for i in 0..200usize {
            init_nq.push_str(&format!(
                "<urn:mq:s{i:04}> <urn:mq:p_b2d> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
            ));
        }
        init_nq.push_str("<urn:mq:anchor> <urn:mq:anchor_p> \"anchor\" .\n");
        store
            .load_base(&[crate::io::Source::from_bytes(
                init_nq.into_bytes(),
                oxrdfio::RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let sa = store.snapshot();

        // Gen 2 drops `<urn:mq:p_b2d>` from base, compacts, then re-inserts the exact 200
        // rows into Gen 2's delta.
        crate::sparql::update::update(
            &store,
            "DELETE WHERE { ?s <urn:mq:p_b2d> ?o }",
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();

        let mut ins_body = String::from("INSERT DATA { ");
        for i in 0..200usize {
            ins_body.push_str(&format!("<urn:mq:s{i:04}> <urn:mq:p_b2d> {i} . "));
        }
        ins_body.push('}');
        crate::sparql::update::update(&store, &ins_body, &Default::default()).unwrap();
        let sb = store.snapshot();

        // (1) `max_quads = 16` (< 64 default chunk and < 200 exceptional rows):
        //     Verify both matching rows (0 net diff) and filtered rows (`only_terms` absent)
        //     succeed in BOTH directions without staging > 16 keys (no 64-key chunk admitted).
        let cap_16_opts = DiffOptions {
            max_quads: 16,
            ..Default::default()
        };
        for (label, lhs, rhs) in [
            ("max_quads=16 b2d matching", &sa, &sb),
            ("max_quads=16 d2b matching", &sb, &sa),
        ] {
            let saw_64_key_chunk = std::cell::Cell::new(false);
            let admit = |bytes: u64| {
                if bytes == 64 * size_of::<Key>() as u64 {
                    saw_64_key_chunk.set(true);
                }
                Ok(())
            };
            let mut net = Net {
                admission: Some(&admit),
                map: FxHashMap::default(),
                opts: &cap_16_opts,
                readable: FxHashMap::default(),
                tally: None,
            };
            compare_states_streaming(lhs, rhs, &[], &[], &mut net)
                .unwrap_or_else(|e| panic!("{label} failed: {e:?}"));
            assert!(net.map.is_empty(), "{label} must have empty net diff");
            assert!(
                !saw_64_key_chunk.get(),
                "{label} must cap staging admission at max_quads=16, not 64 keys"
            );
        }

        // Also verify filtered non-matching exceptional rows under `max_quads = 16`.
        let absent = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("urn:mq:absent"));
        let filtered_16_opts = DiffOptions {
            max_quads: 16,
            ..Default::default()
        }
        .only_terms([&absent]);
        crate::sparql::update::update(
            &store,
            "DELETE DATA { <urn:mq:s0000> <urn:mq:p_b2d> 0 . }; \
             INSERT DATA { <urn:mq:extra> <urn:mq:p_b2d> 9999 . }",
            &Default::default(),
        )
        .unwrap();
        let sb_mut = store.snapshot();
        let (_, filtered_fwd) = run_diff_fn(&sa, &sb_mut, &filtered_16_opts, true)
            .expect("max_quads=16 filtered b2d must succeed");
        assert!(filtered_fwd.is_empty());
        let (_, filtered_rev) = run_diff_fn(&sb_mut, &sa, &filtered_16_opts, true)
            .expect("max_quads=16 filtered d2b must succeed");
        assert!(filtered_rev.is_empty());
        let unbounded_filtered = DiffOptions::default().only_terms([&absent]);
        assert_eq!(
            filtered_fwd,
            run_diff_fn(&sa, &sb_mut, &unbounded_filtered, false)
                .unwrap()
                .1
        );
        assert_eq!(
            filtered_rev,
            run_diff_fn(&sb_mut, &sa, &unbounded_filtered, false)
                .unwrap()
                .1
        );

        // (2a) Tight opaque memory cap (`limit: 0, requested: 0`) with 1 Key (32 bytes) credit
        //      vs 64-key growth (2,048 bytes): delta-to-delta matching rows across generations
        //      fall back to controlled probes and succeed instead of aborting!
        let d2d_dir = tempfile::tempdir().unwrap();
        let d2d_store = open_flat_diff_store(&d2d_dir.path().join("db"));
        crate::sparql::update::update(
            &d2d_store,
            "INSERT DATA { <urn:o:base> <urn:o:bp> 0 . }",
            &Default::default(),
        )
        .unwrap();
        d2d_store.compact().unwrap();
        // Insert 10 delta-tagged rows into Gen 1's delta using short IRIs (keys <= 20 bytes).
        let mut d1_ins = String::from("INSERT DATA { ");
        for i in 0..10usize {
            d1_ins.push_str(&format!("<urn:o:s> <urn:o:p> {i} . "));
        }
        d1_ins.push('}');
        crate::sparql::update::update(&d2d_store, &d1_ins, &Default::default()).unwrap();
        let sa_d2d = d2d_store.snapshot();
        assert_eq!(sa_d2d.lookup_iri("urn:o:s").unwrap().tag(), Tag::Delta);

        // Gen 2 deletes `<urn:o:s>` rows, compacts, then re-inserts the same 10 rows into
        // Gen 2's delta (so all 10 rows are delta-to-delta matching!).
        crate::sparql::update::update(
            &d2d_store,
            "DELETE WHERE { <urn:o:s> <urn:o:p> ?o }",
            &Default::default(),
        )
        .unwrap();
        d2d_store.compact().unwrap();
        crate::sparql::update::update(&d2d_store, &d1_ins, &Default::default()).unwrap();
        let sb_d2d = d2d_store.snapshot();
        assert_eq!(sb_d2d.lookup_iri("urn:o:s").unwrap().tag(), Tag::Delta);

        // Freeze an opaque memory cap (`limit: 0, requested: 0`) at exactly +1 Key (32 bytes)
        // remaining RIGHT when the first 64-key staging chunk (`64 * 32 = 2,048` bytes) is
        // attempted, so staging cannot allocate even its first chunk and must switch to
        // controlled probes instead of aborting with a false memory refusal.
        let base_opts = DiffOptions::default();
        let opaque_limit = std::cell::Cell::new(None::<u64>);
        let used_at_stage = std::cell::Cell::new(0u64);
        let opaque_used = std::cell::Cell::new(0u64);
        let refused_staging = std::cell::Cell::new(false);
        let d2d_one_key_attempts = std::cell::Cell::new(0usize);
        let opaque_admit = |bytes: u64| {
            if opaque_limit.get().is_none() && bytes == 64 * size_of::<Key>() as u64 {
                used_at_stage.set(opaque_used.get());
                opaque_limit.set(Some(opaque_used.get() + size_of::<Key>() as u64));
            }
            if opaque_limit.get().is_some() && bytes == size_of::<Key>() as u64 {
                d2d_one_key_attempts.set(d2d_one_key_attempts.get() + 1);
            }
            let next = opaque_used.get().saturating_add(bytes);
            if opaque_limit.get().is_some_and(|cap| next > cap) {
                if bytes == 64 * size_of::<Key>() as u64 {
                    refused_staging.set(true);
                }
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            opaque_used.set(next);
            Ok(())
        };
        let mut opaque_net = Net {
            admission: Some(&opaque_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_d2d, &sb_d2d, &[], &[], &mut opaque_net).expect(
            "tight opaque cap refusing 64-key staging must fall back to probes and succeed",
        );
        assert!(
            refused_staging.get(),
            "opaque cap must have actually refused the 64-key staging chunk"
        );
        assert_eq!(
            d2d_one_key_attempts.get(),
            0,
            "Universe 2 delta-to-delta fallback must probe overlays directly without spending 1-key stage credit"
        );
        assert_eq!(
            opaque_used.get(),
            used_at_stage.get(),
            "overlay-only fallback must preserve the remaining 1-key credit for later emissions"
        );
        assert!(opaque_net.map.is_empty());

        // (2b) Tight opaque cap allowing 64 keys + 1 Key (32 bytes) credit on 80 exceptional
        //      delta-to-base rows (`a_delta_to_b_base` -> `u1_delta_probe_mode`): target terms
        //      are `Tag::Vocab` in Gen 2 and the 80 matching rows live in `sb_g.delta.ins`,
        //      so refusing the 64->128 growth on row 65 drains via controlled probes and
        //      succeeds instead of aborting with a false memory refusal.
        let d2b_dir = tempfile::tempdir().unwrap();
        let d2b_store = open_flat_diff_store(&d2b_dir.path().join("db"));
        crate::sparql::update::update(
            &d2b_store,
            "INSERT DATA { <urn:g:a> <urn:g:ap> 0 . }",
            &Default::default(),
        )
        .unwrap();
        d2b_store.compact().unwrap();
        let mut g_ins = String::from("INSERT DATA { ");
        for i in 0..80usize {
            g_ins.push_str(&format!("<urn:g:s> <urn:g:p> {i} . "));
        }
        g_ins.push('}');
        crate::sparql::update::update(&d2b_store, &g_ins, &Default::default()).unwrap();
        let sa_g = d2b_store.snapshot();
        assert_eq!(sa_g.lookup_iri("urn:g:s").unwrap().tag(), Tag::Delta);

        // Compact only a single sentinel row with `<urn:g:s>` and `<urn:g:p>` so both terms
        // become `Tag::Vocab` in Gen 2, then re-insert the 80 matching rows into Gen 2's delta.
        crate::sparql::update::update(
            &d2b_store,
            "DELETE WHERE { <urn:g:s> <urn:g:p> ?o }; \
             INSERT DATA { <urn:g:s> <urn:g:p> 999 . }",
            &Default::default(),
        )
        .unwrap();
        d2b_store.compact().unwrap();
        crate::sparql::update::update(
            &d2b_store,
            &format!("DELETE DATA {{ <urn:g:s> <urn:g:p> 999 . }}; {g_ins}"),
            &Default::default(),
        )
        .unwrap();
        let sb_g = d2b_store.snapshot();
        assert_eq!(sb_g.lookup_iri("urn:g:s").unwrap().tag(), Tag::Vocab);
        assert_eq!(sb_g.lookup_iri("urn:g:p").unwrap().tag(), Tag::Vocab);

        let g_cap = std::cell::Cell::new(0u64);
        let g_saw_first = std::cell::Cell::new(false);
        let g_refused_second = std::cell::Cell::new(false);
        let g_used = std::cell::Cell::new(0u64);
        let g_admit = |bytes: u64| {
            if !g_saw_first.get() {
                g_used.set(g_used.get().saturating_add(bytes));
                if bytes == 64 * size_of::<Key>() as u64 {
                    g_saw_first.set(true);
                    // Freeze opaque cap at exactly +1 Key (32 bytes) past the 64-key chunk.
                    g_cap.set(g_used.get() + size_of::<Key>() as u64);
                }
                return Ok(());
            }
            let next = g_used.get().saturating_add(bytes);
            if next > g_cap.get() {
                if bytes == 64 * size_of::<Key>() as u64 {
                    g_refused_second.set(true);
                }
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            g_used.set(next);
            Ok(())
        };
        let mut net_g = Net {
            admission: Some(&g_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_g, &sb_g, &[], &[], &mut net_g)
            .expect("u1_delta 64->128 opaque refusal with 1 Key credit must fall back to probes");
        assert!(g_saw_first.get());
        assert!(g_refused_second.get());
        assert!(net_g.map.is_empty());

        // (2c) Tight opaque cap allowing 64 keys + 1 Key (32 bytes) credit on 80 exceptional
        //      delta-to-delta rows (`a_to_b_delta` -> `u2_probe_mode`): refuses 64->128 growth
        //      on row 65, drains via controlled probes, and succeeds with exact empty diff.
        let d80_dir = tempfile::tempdir().unwrap();
        let d80_store = open_flat_diff_store(&d80_dir.path().join("db"));
        crate::sparql::update::update(
            &d80_store,
            "INSERT DATA { <urn:h:a> <urn:h:p> 0 . }",
            &Default::default(),
        )
        .unwrap();
        d80_store.compact().unwrap();
        let mut h_ins = String::from("INSERT DATA { ");
        for i in 0..80usize {
            h_ins.push_str(&format!("<urn:h:s> <urn:h:p> {i} . "));
        }
        h_ins.push('}');
        crate::sparql::update::update(&d80_store, &h_ins, &Default::default()).unwrap();
        let sa_80 = d80_store.snapshot();
        crate::sparql::update::update(
            &d80_store,
            "DELETE WHERE { <urn:h:s> <urn:h:p> ?o }",
            &Default::default(),
        )
        .unwrap();
        d80_store.compact().unwrap();
        crate::sparql::update::update(&d80_store, &h_ins, &Default::default()).unwrap();
        let sb_80 = d80_store.snapshot();

        let used_before_second_chunk = std::cell::Cell::new(0u64);
        let saw_first_chunk = std::cell::Cell::new(false);
        let refused_second_chunk = std::cell::Cell::new(false);
        let opaque_80_used = std::cell::Cell::new(0u64);
        let opaque_80_admit = |bytes: u64| {
            if !saw_first_chunk.get() {
                opaque_80_used.set(opaque_80_used.get().saturating_add(bytes));
                if bytes == 64 * size_of::<Key>() as u64 {
                    saw_first_chunk.set(true);
                    // Freeze opaque cap at exactly +1 Key (32 bytes) past the 64-key chunk!
                    used_before_second_chunk.set(opaque_80_used.get() + size_of::<Key>() as u64);
                }
                return Ok(());
            }
            let next = opaque_80_used.get().saturating_add(bytes);
            if next > used_before_second_chunk.get() {
                if bytes == 64 * size_of::<Key>() as u64 {
                    refused_second_chunk.set(true);
                }
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            opaque_80_used.set(next);
            Ok(())
        };
        let mut net_80 = Net {
            admission: Some(&opaque_80_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_80, &sb_80, &[], &[], &mut net_80)
            .expect("u2 64->128 opaque staging refusal with 1 Key credit must fall back to probes");
        assert!(saw_first_chunk.get());
        assert!(refused_second_chunk.get());
        assert!(net_80.map.is_empty());

        // (2d) Round 3 Finding 1a: 1 delta-to-base row whose matching row lives strictly in
        //      `b`'s physical base (`b.delta.inserts() == 0`, not target overlay) under a tight
        //      opaque cap leaving only 1 Key (32 bytes < 256-byte SPO `Preparation` context).
        //      The one-time exact-tail stage admission fits the row and merges cleanly against
        //      `b_cursor` without entering `probe_contains` or failing with a memory refusal.
        let pb_dir = tempfile::tempdir().unwrap();
        let pb_store = open_flat_diff_store(&pb_dir.path().join("db"));
        crate::sparql::update::update(
            &pb_store,
            "INSERT DATA { <urn:pb:a> <urn:pb:ap> 0 . }",
            &Default::default(),
        )
        .unwrap();
        pb_store.compact().unwrap();
        crate::sparql::update::update(
            &pb_store,
            "INSERT DATA { <urn:pb:s> <urn:pb:p> 1 . }",
            &Default::default(),
        )
        .unwrap();
        let sa_pb = pb_store.snapshot();
        assert_eq!(sa_pb.lookup_iri("urn:pb:s").unwrap().tag(), Tag::Delta);
        pb_store.compact().unwrap();
        let mut sb_pb = (*pb_store.snapshot()).clone();
        sb_pb.cache = Arc::new(crate::index::BlockCache::new(64 << 20));
        assert_eq!(sb_pb.delta.inserts(), 0);
        assert_eq!(sb_pb.lookup_iri("urn:pb:s").unwrap().tag(), Tag::Vocab);

        let pb_cap = std::cell::Cell::new(None::<u64>);
        let pb_used = std::cell::Cell::new(0u64);
        let pb_refused_64 = std::cell::Cell::new(false);
        let pb_admitted_one_key = std::cell::Cell::new(false);
        let pb_admit = |bytes: u64| {
            if pb_cap.get().is_none() && bytes == 64 * size_of::<Key>() as u64 {
                // Freeze opaque cap at +1 Key (32 bytes, < 256-byte Preparation context).
                pb_cap.set(Some(pb_used.get() + size_of::<Key>() as u64));
            }
            let next = pb_used.get().saturating_add(bytes);
            if pb_cap.get().is_some_and(|cap| next > cap) {
                if bytes == 64 * size_of::<Key>() as u64 {
                    pb_refused_64.set(true);
                }
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            if pb_cap.get().is_some() && bytes == size_of::<Key>() as u64 {
                pb_admitted_one_key.set(true);
            }
            pb_used.set(next);
            Ok(())
        };
        let mut net_pb = Net {
            admission: Some(&pb_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_pb, &sb_pb, &[], &[], &mut net_pb)
            .expect("1-key opaque cap must fit physical-base delta-to-base row via exact tail");
        assert!(pb_refused_64.get());
        assert!(pb_admitted_one_key.get());
        assert!(net_pb.map.is_empty());

        // (2e) Round 3 Finding 1b: partially filled stage (65 keys) spilling to physical-base
        //      `probe_contains` under a tight opaque cap releases its drained staging credit
        //      BEFORE probing so the small physical-base SPO decode fits without extra charge,
        //      while refusing repeated 1-row growth past row 65.
        let p66_dir = tempfile::tempdir().unwrap();
        let p66_store = open_flat_diff_store(&p66_dir.path().join("db"));
        crate::sparql::update::update(
            &p66_store,
            "INSERT DATA { <urn:p66:a> <urn:p66:ap> 0 . }",
            &Default::default(),
        )
        .unwrap();
        p66_store.compact().unwrap();
        let mut p66_ins = String::from("INSERT DATA { ");
        for i in 0..66usize {
            p66_ins.push_str(&format!("<urn:p66:s> <urn:p66:p> {i} . "));
        }
        p66_ins.push('}');
        crate::sparql::update::update(&p66_store, &p66_ins, &Default::default()).unwrap();
        let sa_p66 = p66_store.snapshot();
        assert_eq!(sa_p66.lookup_iri("urn:p66:s").unwrap().tag(), Tag::Delta);

        // Keep 10 matching rows in Gen 2's physical base (`workspace = 11 * 52 + 1024 = 1,596`
        // + `CONTEXT_BYTES = 256` = `1,852 <= 2,080` bytes released from dropping the 65-key
        // stage!) and re-insert the remaining 56 matching rows into Gen 2's delta (all base
        // `Tag::Vocab` terms) so every row matches with zero extra `keys_b` admissions while
        // rows 0..10 genuinely probe cold `sb_p66.perm(Perm::Spo)` using the freed credit.
        let mut p66_del = String::from("DELETE DATA { ");
        let mut p66_reins = String::from("INSERT DATA { ");
        for i in 10..66usize {
            p66_del.push_str(&format!("<urn:p66:s> <urn:p66:p> {i} . "));
            p66_reins.push_str(&format!("<urn:p66:s> <urn:p66:p> {i} . "));
        }
        p66_del.push('}');
        p66_reins.push('}');
        crate::sparql::update::update(&p66_store, &p66_del, &Default::default()).unwrap();
        p66_store.compact().unwrap();
        crate::sparql::update::update(&p66_store, &p66_reins, &Default::default()).unwrap();
        let mut sb_p66 = (*p66_store.snapshot()).clone();
        sb_p66.cache = Arc::new(crate::index::BlockCache::new(64 << 20));
        assert_eq!(sb_p66.perm(Perm::Spo).rows, 11);
        assert_eq!(sb_p66.delta.inserts(), 56);

        let p66_cap = std::cell::Cell::new(0u64);
        let p66_saw_64 = std::cell::Cell::new(false);
        let p66_one_key_attempts = std::cell::Cell::new(0usize);
        let p66_used = std::cell::Cell::new(0u64);
        let p66_admit = |bytes: u64| {
            if !p66_saw_64.get() {
                p66_used.set(p66_used.get().saturating_add(bytes));
                if bytes == 64 * size_of::<Key>() as u64 {
                    p66_saw_64.set(true);
                    // Leave room for 2 Keys (64 bytes, still << 64-key chunk) so a second
                    // exact 1-key request would succeed if attempted; spill must happen first.
                    p66_cap.set(p66_used.get() + 2 * size_of::<Key>() as u64);
                }
                return Ok(());
            }
            if bytes == size_of::<Key>() as u64 {
                p66_one_key_attempts.set(p66_one_key_attempts.get() + 1);
            }
            let next = p66_used.get().saturating_add(bytes);
            if next > p66_cap.get() {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            p66_used.set(next);
            Ok(())
        };
        let mut net_p66 = Net {
            admission: Some(&p66_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_p66, &sb_p66, &[], &[], &mut net_p66)
            .expect("65-key stage spill must release drained credit before physical-base probe");
        assert!(p66_saw_64.get());
        assert_eq!(
            p66_one_key_attempts.get(),
            1,
            "exact 1-key stage admission must be attempted at most once (no repeated 1-row growth)"
        );
        assert!(net_p66.map.is_empty());
        assert!(
            sb_p66.cache.hits() > 0,
            "physical-base probe must have run against cold Perm::Spo and reused cached columns"
        );

        // (2f) Round 5 Finding 1: large partially-filled stage (> 65 keys -> 130 source rows
        //      under a 1-key-beyond-128 opaque cap) with objects 98..=129 (32 rows + 1 anchor
        //      = 33 physical base rows -> workspace + Preparation = 2,996 bytes > 2,080 bytes
        //      of a single 65-key chunk, <= 4,128 bytes of full 129-key stage!) in the physical
        //      target and objects 0..=97 (98 rows) in the overlay. Stripping overlay matches
        //      first releases full stage credit before the first cold physical-base SPO probe.
        let p130_dir = tempfile::tempdir().unwrap();
        let p130_store = open_flat_diff_store(&p130_dir.path().join("db"));
        crate::sparql::update::update(
            &p130_store,
            "INSERT DATA { <urn:p130:a> <urn:p130:ap> 0 . }",
            &Default::default(),
        )
        .unwrap();
        p130_store.compact().unwrap();
        let mut p130_ins = String::from("INSERT DATA { ");
        for i in 0..130usize {
            p130_ins.push_str(&format!("<urn:p130:s> <urn:p130:p> {i} . "));
        }
        p130_ins.push('}');
        crate::sparql::update::update(&p130_store, &p130_ins, &Default::default()).unwrap();
        let sa_p130 = p130_store.snapshot();
        assert_eq!(sa_p130.lookup_iri("urn:p130:s").unwrap().tag(), Tag::Delta);

        let mut p130_del = String::from("DELETE DATA { ");
        let mut p130_reins = String::from("INSERT DATA { ");
        for i in 0..98usize {
            p130_del.push_str(&format!("<urn:p130:s> <urn:p130:p> {i} . "));
            p130_reins.push_str(&format!("<urn:p130:s> <urn:p130:p> {i} . "));
        }
        p130_del.push('}');
        p130_reins.push('}');
        crate::sparql::update::update(&p130_store, &p130_del, &Default::default()).unwrap();
        p130_store.compact().unwrap();
        crate::sparql::update::update(&p130_store, &p130_reins, &Default::default()).unwrap();
        let mut sb_p130 = (*p130_store.snapshot()).clone();
        sb_p130.cache = Arc::new(crate::index::BlockCache::new(64 << 20));
        assert_eq!(sb_p130.perm(Perm::Spo).rows, 33);
        assert_eq!(sb_p130.delta.inserts(), 98);

        let p130_cap = std::cell::Cell::new(None::<u64>);
        let p130_chunks_64 = std::cell::Cell::new(0usize);
        let p130_one_key_attempts = std::cell::Cell::new(0usize);
        let p130_used = std::cell::Cell::new(0u64);
        let p130_admit = |bytes: u64| {
            if p130_cap.get().is_none() {
                p130_used.set(p130_used.get().saturating_add(bytes));
                if bytes == 64 * size_of::<Key>() as u64 {
                    let count = p130_chunks_64.get() + 1;
                    p130_chunks_64.set(count);
                    if count == 2 {
                        // Freeze opaque cap at +1 Key (32 bytes) beyond 128 staged keys.
                        p130_cap.set(Some(p130_used.get() + size_of::<Key>() as u64));
                    }
                }
                return Ok(());
            }
            if bytes == size_of::<Key>() as u64 {
                p130_one_key_attempts.set(p130_one_key_attempts.get() + 1);
            }
            let next = p130_used.get().saturating_add(bytes);
            if p130_cap.get().is_some_and(|cap| next > cap) {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            p130_used.set(next);
            Ok(())
        };
        let mut net_p130 = Net {
            admission: Some(&p130_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_p130, &sb_p130, &[], &[], &mut net_p130).expect(
            "129-key large stage spill must make full stage credit available before cold SPO probe",
        );
        assert_eq!(p130_chunks_64.get(), 2);
        assert_eq!(p130_one_key_attempts.get(), 1);
        assert!(net_p130.map.is_empty());
        assert!(
            sb_p130.cache.hits() > 0,
            "130-row large spill must probe cold physical-base Perm::Spo for rows 98..=129"
        );

        // (2g) Round 5 Finding 2: delta-to-delta match + tombstoned-predicate target addition
        //      under a tight 32-byte spare opaque cap. Spilling the prepass delta-to-delta row
        //      to `u2_delta_probe_mode` must NOT set `u2_base_probe_mode` or force the later
        //      base-reachable target addition through a 256-byte physical source SPO Preparation.
        let u2t_dir = tempfile::tempdir().unwrap();
        let u2t_store = open_flat_diff_store(&u2t_dir.path().join("db"));
        crate::sparql::update::update(
            &u2t_store,
            "INSERT DATA { \
               <urn:u2t:s1> <urn:u2t:p_tomb> 1 . \
               <urn:u2t:s1> <urn:u2t:anchor> 0 . \
             }",
            &Default::default(),
        )
        .unwrap();
        u2t_store.compact().unwrap();
        // Tombstone `<urn:u2t:p_tomb>` in `sa` (still `Tag::Vocab` in `sa.generation.vocab`,
        // so reachable in `b_delta_reachable`!) and add a delta-to-delta matching row.
        crate::sparql::update::update(
            &u2t_store,
            "DELETE DATA { <urn:u2t:s1> <urn:u2t:p_tomb> 1 . }; \
             INSERT DATA { <urn:u2t:ds> <urn:u2t:dp> 1 . }",
            &Default::default(),
        )
        .unwrap();
        let mut sa_u2t = (*u2t_store.snapshot()).clone();
        sa_u2t.cache = Arc::new(crate::index::BlockCache::new(64 << 20));
        assert_eq!(
            sa_u2t.lookup_iri("urn:u2t:p_tomb").unwrap().tag(),
            Tag::Vocab
        );
        assert_eq!(sa_u2t.lookup_iri("urn:u2t:ds").unwrap().tag(), Tag::Delta);

        // Gen 2 drops `<urn:u2t:p_tomb>` from base, compacts, then inserts BOTH the
        // delta-to-delta match and a new target addition using the tombstoned predicate.
        crate::sparql::update::update(
            &u2t_store,
            "DELETE DATA { <urn:u2t:ds> <urn:u2t:dp> 1 . }",
            &Default::default(),
        )
        .unwrap();
        u2t_store.compact().unwrap();
        crate::sparql::update::update(
            &u2t_store,
            "INSERT DATA { \
               <urn:u2t:ds> <urn:u2t:dp> 1 . \
               <urn:u2t:s1> <urn:u2t:p_tomb> 2 . \
             }",
            &Default::default(),
        )
        .unwrap();
        let sb_u2t = u2t_store.snapshot();
        assert_eq!(sb_u2t.lookup_iri("urn:u2t:s1").unwrap().tag(), Tag::Vocab);
        assert_eq!(
            sb_u2t.lookup_iri("urn:u2t:p_tomb").unwrap().tag(),
            Tag::Delta
        );
        assert_eq!(sb_u2t.lookup_iri("urn:u2t:ds").unwrap().tag(), Tag::Delta);

        // (i) Measure exact admission bytes for the unfiltered run when 64-key staging is
        //     refused (only the 1 emitted target addition is charged; zero 1-key stage and
        //     zero 256-byte physical source SPO `Preparation`).
        let u2t_measure_used = std::cell::Cell::new(0u64);
        let u2t_measure_at_stage = std::cell::Cell::new(0u64);
        let u2t_measure_refused_64 = std::cell::Cell::new(false);
        let u2t_measure_admit = |bytes: u64| {
            if !u2t_measure_refused_64.get() && bytes == 64 * size_of::<Key>() as u64 {
                u2t_measure_at_stage.set(u2t_measure_used.get());
                u2t_measure_refused_64.set(true);
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            u2t_measure_used.set(u2t_measure_used.get().saturating_add(bytes));
            Ok(())
        };
        let mut net_u2t_measure = Net {
            admission: Some(&u2t_measure_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_u2t, &sb_u2t, &[], &[], &mut net_u2t_measure).unwrap();
        assert!(u2t_measure_refused_64.get());
        assert_eq!(net_u2t_measure.map.len(), 1);
        let u2t_emit_bytes = u2t_measure_used.get();
        // Verify `emit_bytes + 32` is strictly below `used_at_stage + 64 * sizeof(Key)` so
        // the tight opaque cap below genuinely refuses 64-key staging AND has only 32 bytes
        // spare (< 256-byte SPO Preparation) after emitting the tombstoned-predicate addition!
        assert!(
            u2t_emit_bytes + (size_of::<Key>() as u64)
                < u2t_measure_at_stage.get() + 64 * (size_of::<Key>() as u64)
        );

        // (ii) Run unfiltered under a tight opaque cap leaving exactly 32 bytes (1 Key) spare
        //      beyond the true emission cost (< 256-byte SPO `Preparation` and < 64-key stage):
        //      must refuse 64-key staging, spend zero 1-key stage credit, NEVER open physical
        //      source `Perm::Spo`, and emit the exact 1 tombstoned-predicate target addition.
        let mut sa_u2t_cold = sa_u2t.clone();
        sa_u2t_cold.cache = Arc::new(crate::index::BlockCache::new(64 << 20));
        let u2t_cap = u2t_emit_bytes + size_of::<Key>() as u64;
        let u2t_used = std::cell::Cell::new(0u64);
        let u2t_refused_64 = std::cell::Cell::new(false);
        let u2t_one_key_attempts = std::cell::Cell::new(0usize);
        let u2t_admit = |bytes: u64| {
            if u2t_refused_64.get() && bytes == size_of::<Key>() as u64 {
                u2t_one_key_attempts.set(u2t_one_key_attempts.get() + 1);
            }
            let next = u2t_used.get().saturating_add(bytes);
            if next > u2t_cap {
                if bytes == 64 * size_of::<Key>() as u64 {
                    u2t_refused_64.set(true);
                }
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            u2t_used.set(next);
            Ok(())
        };
        let mut net_u2t = Net {
            admission: Some(&u2t_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_u2t_cold, &sb_u2t, &[], &[], &mut net_u2t).expect(
            "u2 overlay-only fallback must emit tombstoned-predicate addition with 32-byte spare cap and zero SPO prep",
        );
        assert!(u2t_refused_64.get());
        assert_eq!(u2t_one_key_attempts.get(), 0);
        assert_eq!(
            u2t_used.get(),
            u2t_emit_bytes,
            "all 32 spare bytes must remain untouched (no 1-key stage or 256-byte SPO prep)"
        );
        assert_eq!(net_u2t.map.len(), 1);
        let (_, expected_u2t) = run_diff_fn(&sa_u2t, &sb_u2t, &base_opts, false).unwrap();
        let actual_u2t: Vec<(QuadKey, bool)> = net_u2t.map.into_iter().collect();
        assert_eq!(actual_u2t, expected_u2t);
        // Verify `sa_u2t_cold.perm(Perm::Spo)` is still completely cold (0 cache hits on probe 1).
        let probe_anchor_q = [
            sa_u2t_cold.lookup_iri("urn:u2t:s1").unwrap(),
            sa_u2t_cold.lookup_iri("urn:u2t:anchor").unwrap(),
            crate::id::inline_id(&oxrdf::Term::Literal(oxrdf::Literal::from(0i64))).unwrap(),
            Id::DEFAULT_GRAPH,
        ];
        let unbounded_prep =
            crate::access::Preparation::new(crate::task::Control::default(), u64::MAX).unwrap();
        let hits_before = sa_u2t_cold.cache.hits();
        assert!(
            sa_u2t_cold
                .contains_prepared(&probe_anchor_q, &unbounded_prep)
                .unwrap()
        );
        assert_eq!(
            sa_u2t_cold.cache.hits(),
            hits_before,
            "Universe 2 overlay-only fallback must never decode physical source Perm::Spo"
        );

        // (2h) Round 6 Finding 1: after a prepass delta-to-delta refusal sets
        //      `u2_delta_probe_mode`, a post-compaction base-ID overlay row (`from_ins == true`,
        //      all base IDs) before a mandatory source-only removal must stay on the overlay
        //      membership path instead of restarting staging or consuming 32 bytes for a 1-key
        //      exact tail that would starve the mandatory removal.
        let u2o_dir = tempfile::tempdir().unwrap();
        let u2o_store = open_flat_diff_store(&u2o_dir.path().join("db"));
        crate::sparql::update::update(
            &u2o_store,
            "INSERT DATA { \
               <urn:u:a> <urn:u:ap> 0 . \
               <urn:u:b> <urn:u:bp> 1 . \
               <urn:u:z> <urn:u:zp> 1 . \
             }",
            &Default::default(),
        )
        .unwrap();
        u2o_store.compact().unwrap();
        // Delete `<urn:u:b> <urn:u:bp> 1`, insert `<urn:u:b> <urn:u:bp> 2` (base-ID overlay
        // row ordering BEFORE `<urn:u:z> <urn:u:zp> 1` in GSPO!), and insert a short
        // delta-to-delta match `<urn:u:ds> <urn:u:dp> 1`.
        crate::sparql::update::update(
            &u2o_store,
            "DELETE DATA { <urn:u:b> <urn:u:bp> 1 . }; \
             INSERT DATA { \
               <urn:u:b> <urn:u:bp> 2 . \
               <urn:u:ds> <urn:u:dp> 1 . \
             }",
            &Default::default(),
        )
        .unwrap();
        let sa_u2o = u2o_store.snapshot();
        assert_eq!(sa_u2o.lookup_iri("urn:u:b").unwrap().tag(), Tag::Vocab);
        assert_eq!(sa_u2o.lookup_iri("urn:u:bp").unwrap().tag(), Tag::Vocab);
        assert_eq!(sa_u2o.lookup_iri("urn:u:ds").unwrap().tag(), Tag::Delta);

        // Delete the two matches and the source-only row, compact, then re-insert only the
        // two matches in Gen 2's target overlay.
        crate::sparql::update::update(
            &u2o_store,
            "DELETE DATA { \
               <urn:u:b> <urn:u:bp> 2 . \
               <urn:u:ds> <urn:u:dp> 1 . \
               <urn:u:z> <urn:u:zp> 1 . \
             }",
            &Default::default(),
        )
        .unwrap();
        u2o_store.compact().unwrap();
        crate::sparql::update::update(
            &u2o_store,
            "INSERT DATA { \
               <urn:u:b> <urn:u:bp> 2 . \
               <urn:u:ds> <urn:u:dp> 1 . \
             }",
            &Default::default(),
        )
        .unwrap();
        let sb_u2o = u2o_store.snapshot();
        assert_eq!(sb_u2o.lookup_iri("urn:u:bp").unwrap().tag(), Tag::Delta);
        assert_eq!(sb_u2o.lookup_iri("urn:u:ds").unwrap().tag(), Tag::Delta);

        // Measure the exact total bytes required for the source-only removal when 64-key
        // staging is refused, then freeze the opaque cap with ZERO spare bytes beyond that
        // mandatory removal (strictly < 2,048 bytes past staging).
        let u2o_measure_used = std::cell::Cell::new(0u64);
        let u2o_measure_at_stage = std::cell::Cell::new(0u64);
        let u2o_measure_refused_64 = std::cell::Cell::new(false);
        let u2o_measure_admit = |bytes: u64| {
            if !u2o_measure_refused_64.get() && bytes == 64 * size_of::<Key>() as u64 {
                u2o_measure_at_stage.set(u2o_measure_used.get());
                u2o_measure_refused_64.set(true);
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            u2o_measure_used.set(u2o_measure_used.get().saturating_add(bytes));
            Ok(())
        };
        let mut net_u2o_measure = Net {
            admission: Some(&u2o_measure_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_u2o, &sb_u2o, &[], &[], &mut net_u2o_measure).unwrap();
        assert!(u2o_measure_refused_64.get());
        assert_eq!(net_u2o_measure.map.len(), 1);
        let u2o_exact_cap = u2o_measure_used.get();
        assert!(
            u2o_exact_cap < u2o_measure_at_stage.get() + 64 * (size_of::<Key>() as u64),
            "mandatory removal allowance must stay below 64-key staging chunk"
        );

        let u2o_used = std::cell::Cell::new(0u64);
        let u2o_refused_64 = std::cell::Cell::new(0usize);
        let u2o_one_key_attempts = std::cell::Cell::new(0usize);
        let u2o_admit = |bytes: u64| {
            if u2o_refused_64.get() > 0 && bytes == size_of::<Key>() as u64 {
                u2o_one_key_attempts.set(u2o_one_key_attempts.get() + 1);
            }
            let next = u2o_used.get().saturating_add(bytes);
            if next > u2o_exact_cap {
                if bytes == 64 * size_of::<Key>() as u64 {
                    u2o_refused_64.set(u2o_refused_64.get() + 1);
                }
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            u2o_used.set(next);
            Ok(())
        };
        let mut net_u2o = Net {
            admission: Some(&u2o_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_u2o, &sb_u2o, &[], &[], &mut net_u2o).expect(
            "base-ID overlay match after u2_delta_probe_mode must not spend removal credit",
        );
        assert_eq!(u2o_refused_64.get(), 1);
        assert_eq!(u2o_one_key_attempts.get(), 0);
        assert_eq!(u2o_used.get(), u2o_exact_cap);
        let (_, expected_u2o) = run_diff_fn(&sa_u2o, &sb_u2o, &base_opts, false).unwrap();
        let actual_u2o: Vec<(QuadKey, bool)> = net_u2o.map.into_iter().collect();
        assert_eq!(actual_u2o, expected_u2o);

        // (2i) Round 6 Finding 2: exercise the large-spill physical-probe memory-refusal retry
        //      and exact prefix replay directly. With 258 source delta-to-base rows (257 staged
        //      keys = 8,224 bytes): Row 0 is a real removal in the replayed prefix, rows 1..=120
        //      match in the physical base (121 base rows -> workspace + Preparation = 7,572 bytes),
        //      and rows 121..=257 match in the overlay. Pass 1 strips 136 overlay matches, leaving
        //      121 > 65 staged keys. Chunk 1 pops 65 keys (leaving 56 keys trapped, freeing 6,432
        //      bytes), so the first cold SPO probe needs 7,572 - 6,432 = 1,140 bytes > the
        //      ~774-byte removal allowance and is REFUSED, triggering the full-stage drop (freeing
        //      all 8,224 >= 7,572 bytes), chunk retry, and 56-row prefix replay that emits Row 0!
        let r258_dir = tempfile::tempdir().unwrap();
        let r258_store = open_flat_diff_store(&r258_dir.path().join("db"));
        crate::sparql::update::update(
            &r258_store,
            "INSERT DATA { <urn:r:a> <urn:r:ap> 0 . }",
            &Default::default(),
        )
        .unwrap();
        r258_store.compact().unwrap();
        let mut r258_ins = String::from("INSERT DATA { ");
        for i in 0..258usize {
            r258_ins.push_str(&format!("<urn:r:s> <urn:r:p> {i} . "));
        }
        r258_ins.push('}');
        crate::sparql::update::update(&r258_store, &r258_ins, &Default::default()).unwrap();
        let sa_r258 = r258_store.snapshot();
        assert_eq!(sa_r258.lookup_iri("urn:r:s").unwrap().tag(), Tag::Delta);

        let mut r258_del = String::from("DELETE DATA { <urn:r:s> <urn:r:p> 0 . ");
        let mut r258_reins = String::from("INSERT DATA { ");
        for i in 121..258usize {
            r258_del.push_str(&format!("<urn:r:s> <urn:r:p> {i} . "));
            r258_reins.push_str(&format!("<urn:r:s> <urn:r:p> {i} . "));
        }
        r258_del.push('}');
        r258_reins.push('}');
        crate::sparql::update::update(&r258_store, &r258_del, &Default::default()).unwrap();
        r258_store.compact().unwrap();
        crate::sparql::update::update(&r258_store, &r258_reins, &Default::default()).unwrap();
        let mut sb_r258 = (*r258_store.snapshot()).clone();
        sb_r258.cache = Arc::new(crate::index::BlockCache::new(64 << 20));
        assert_eq!(sb_r258.perm(Perm::Spo).rows, 121);
        assert_eq!(sb_r258.delta.inserts(), 137);

        // Compute the exact budget needed for the single Row 0 removal (`keys_b` + `net.toggle`).
        let r258_removal_cost = {
            let removal_used = std::cell::Cell::new(0u64);
            let removal_admit = |bytes: u64| {
                removal_used.set(removal_used.get().saturating_add(bytes));
                Ok(())
            };
            let mut kb_tmp =
                Keys::with_controls(&sb_r258.generation, Some(&removal_admit), &base_opts);
            let mut n_tmp = Net {
                admission: Some(&removal_admit),
                map: FxHashMap::default(),
                opts: &base_opts,
                readable: FxHashMap::default(),
                tally: None,
            };
            let row0_q = [
                sb_r258.lookup_iri("urn:r:s").unwrap(),
                sb_r258.lookup_iri("urn:r:p").unwrap(),
                crate::id::inline_id(&oxrdf::Term::Literal(oxrdf::Literal::from(0i64))).unwrap(),
                Id::DEFAULT_GRAPH,
            ];
            let qk = kb_tmp.quad(&row0_q).unwrap();
            n_tmp.toggle(qk, false).unwrap();
            removal_used.get()
        };
        // Sanity check: chunk 1 frees 6,432 bytes, SPO needs 7,572 bytes (short by 1,140),
        // so `removal_cost` MUST be < 1,140 to guarantee Chunk 1's first cold probe is refused!
        assert!(
            r258_removal_cost < 1_140,
            "expected single removal cost ({r258_removal_cost}) < 1,140-byte chunk-1 probe shortfall"
        );

        let r258_cap = std::cell::Cell::new(None::<u64>);
        let r258_used = std::cell::Cell::new(0u64);
        let r258_refused_first_probe = std::cell::Cell::new(false);
        let r258_one_key_attempts = std::cell::Cell::new(0usize);
        let r258_admit = |bytes: u64| {
            if r258_cap.get().is_none() {
                r258_used.set(r258_used.get().saturating_add(bytes));
                // Stage grows 0->64 (+64), 64->128 (+64), 128->256 (+128 = 4,096 bytes).
                if bytes == 128 * size_of::<Key>() as u64 {
                    // Freeze opaque cap at +1 Key + exact Row 0 removal cost beyond 256 keys!
                    r258_cap.set(Some(
                        r258_used.get() + size_of::<Key>() as u64 + r258_removal_cost,
                    ));
                }
                return Ok(());
            }
            if bytes == size_of::<Key>() as u64 {
                r258_one_key_attempts.set(r258_one_key_attempts.get() + 1);
            }
            let next = r258_used.get().saturating_add(bytes);
            if r258_cap.get().is_some_and(|cap| next > cap) {
                // Chunk 1's first cold SPO probe asks for 7,572 - 6,432 = 1,140 bytes!
                if bytes > r258_removal_cost && bytes < 64 * size_of::<Key>() as u64 {
                    r258_refused_first_probe.set(true);
                }
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            r258_used.set(next);
            Ok(())
        };
        let mut net_r258 = Net {
            admission: Some(&r258_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_r258, &sb_r258, &[], &[], &mut net_r258).expect(
            "257-key large spill must refuse chunk-1 probe, drop stage, retry, and replay Row 0",
        );
        assert!(
            r258_refused_first_probe.get(),
            "chunk 1 physical SPO probe must have been refused before dropping remaining 56 staged keys"
        );
        assert_eq!(r258_one_key_attempts.get(), 1);
        assert!(sb_r258.cache.hits() > 0);
        let (_, expected_r258) = run_diff_fn(&sa_r258, &sb_r258, &base_opts, false).unwrap();
        let actual_r258: Vec<(QuadKey, bool)> = net_r258.map.into_iter().collect();
        assert_eq!(actual_r258.len(), 1);
        assert_eq!(actual_r258, expected_r258);

        // (2j) Round 7 P2: a single post-compaction base-ID overlay row (`from_ins == true`,
        //      no prepass delta rows so `ReverseTranslator.key_buf` starts empty) whose moved
        //      predicate IRI encodes to > 32 bytes must still use the 1-key exact tail (32
        //      bytes) before `u2_delta_probe_mode` begins, so an empty diff succeeds under a
        //      tight opaque cap with exactly 32 bytes remaining at the first 64-key request.
        let r7_dir = tempfile::tempdir().unwrap();
        let r7_store = open_flat_diff_store(&r7_dir.path().join("db"));
        let long_pred = "urn:r7:long_predicate_iri_strictly_over_thirty_two_bytes";
        assert!(
            crate::id::iri_key(long_pred).len() > size_of::<Key>(),
            "encoded predicate key must exceed 32 bytes"
        );
        let mut r7_init = String::with_capacity(4_100 * 64);
        for i in 0..4_095usize {
            r7_init.push_str(&format!(
                "<urn:r7:a{i:04}> <urn:r7:ap> \"0\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
            ));
        }
        r7_init.push_str(&format!(
            "<urn:r7:s> <{long_pred}> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
        ));
        r7_store
            .load_base(&[crate::io::Source::from_bytes(
                r7_init.into_bytes(),
                oxrdfio::RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        // Delete the distinct-predicate row and reinsert with a different inline object as
        // the ONLY overlay insert in source (all base IDs, `dvocab_len == 0`).
        crate::sparql::update::update(
            &r7_store,
            &format!(
                "DELETE DATA {{ <urn:r7:s> <{long_pred}> 1 . }}; \
                 INSERT DATA {{ <urn:r7:s> <{long_pred}> 2 . }}"
            ),
            &Default::default(),
        )
        .unwrap();
        let sa_r7 = r7_store.snapshot();
        assert_eq!(sa_r7.dvocab_len, 0);
        assert_eq!(sa_r7.delta.inserts(), 1);
        assert_eq!(sa_r7.lookup_iri(long_pred).unwrap().tag(), Tag::Vocab);

        // Compact without the distinct-predicate row, then reinsert it in Gen 2's overlay
        // so the long predicate receives a target `Tag::Delta` ID.
        crate::sparql::update::update(
            &r7_store,
            &format!("DELETE DATA {{ <urn:r7:s> <{long_pred}> 2 . }}"),
            &Default::default(),
        )
        .unwrap();
        r7_store.compact().unwrap();
        crate::sparql::update::update(
            &r7_store,
            &format!("INSERT DATA {{ <urn:r7:s> <{long_pred}> 2 . }}"),
            &Default::default(),
        )
        .unwrap();
        let sb_r7 = r7_store.snapshot();
        assert_eq!(sb_r7.lookup_iri(long_pred).unwrap().tag(), Tag::Delta);
        assert!(should_use_streaming_diff(&sa_r7, &sb_r7, &[], &[], false).unwrap());

        let r7_cap = std::cell::Cell::new(None::<u64>);
        let r7_used = std::cell::Cell::new(0u64);
        let r7_refused_64 = std::cell::Cell::new(false);
        let r7_one_key_attempts = std::cell::Cell::new(0usize);
        let r7_admit = |bytes: u64| {
            if r7_cap.get().is_none() && bytes == 64 * size_of::<Key>() as u64 {
                // Freeze opaque cap with exactly 32 bytes (1 Key) remaining.
                r7_cap.set(Some(r7_used.get() + size_of::<Key>() as u64));
            }
            if r7_cap.get().is_some() && bytes == size_of::<Key>() as u64 {
                r7_one_key_attempts.set(r7_one_key_attempts.get() + 1);
            }
            let next = r7_used.get().saturating_add(bytes);
            if r7_cap.get().is_some_and(|cap| next > cap) {
                if bytes == 64 * size_of::<Key>() as u64 {
                    r7_refused_64.set(true);
                }
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            r7_used.set(next);
            Ok(())
        };
        let mut net_r7 = Net {
            admission: Some(&r7_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_r7, &sb_r7, &[], &[], &mut net_r7).expect(
            "single base-ID overlay row with >32-byte target delta key must fit in 32-byte exact tail",
        );
        assert!(r7_refused_64.get());
        assert_eq!(r7_one_key_attempts.get(), 1);
        assert!(net_r7.map.is_empty());

        // (2k) Round 8 P2: mixed-order base-ID overlay match first, then physical-base match
        //      second under a 128-byte cap remaining at the first U2 stage request (< 256-byte
        //      SPO `Preparation`). When row 2 (physical base) fails 64-key growth, row 1 (the
        //      overlay-only staged key) is evicted into `u2_delta_probe_mode` and the already-
        //      admitted 32-byte stage slot is reused for row 2 so the empty diff succeeds with
        //      zero SPO `Preparation` and only 1 exact-tail attempt.
        let r8_dir = tempfile::tempdir().unwrap();
        let r8_store = open_flat_diff_store(&r8_dir.path().join("db"));
        let mut r8_init = String::with_capacity(4_100 * 64);
        for i in 0..4_095usize {
            r8_init.push_str(&format!(
                "<urn:r8:a{i:04}> <urn:r8:ap> \"0\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
            ));
        }
        r8_init.push_str(
            "<urn:r8:b> <urn:r8:p1> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n\
             <urn:r8:c> <urn:r8:p2> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
        );
        r8_store
            .load_base(&[crate::io::Source::from_bytes(
                r8_init.into_bytes(),
                oxrdfio::RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        // Make `<urn:r8:b> <urn:r8:p1> 2` a base-ID overlay row ordering BEFORE physical-base
        // `<urn:r8:c> <urn:r8:p2> 1` in GSPO order (`dvocab_len == 0`).
        crate::sparql::update::update(
            &r8_store,
            "DELETE DATA { <urn:r8:b> <urn:r8:p1> 1 . }; \
             INSERT DATA { <urn:r8:b> <urn:r8:p1> 2 . }",
            &Default::default(),
        )
        .unwrap();
        let mut sa_r8 = (*r8_store.snapshot()).clone();
        sa_r8.cache = Arc::new(crate::index::BlockCache::new(64 << 20));
        assert_eq!(sa_r8.dvocab_len, 0);
        assert_eq!(sa_r8.delta.inserts(), 1);
        assert_eq!(sa_r8.lookup_iri("urn:r8:p1").unwrap().tag(), Tag::Vocab);
        assert_eq!(sa_r8.lookup_iri("urn:r8:p2").unwrap().tag(), Tag::Vocab);

        // Compact without `<urn:r8:p1>` and `<urn:r8:p2>`, then reinsert both matches into
        // Gen 2's target overlay so both predicates become target `Tag::Delta` IDs.
        crate::sparql::update::update(
            &r8_store,
            "DELETE DATA { \
               <urn:r8:b> <urn:r8:p1> 2 . \
               <urn:r8:c> <urn:r8:p2> 1 . \
             }",
            &Default::default(),
        )
        .unwrap();
        r8_store.compact().unwrap();
        crate::sparql::update::update(
            &r8_store,
            "INSERT DATA { \
               <urn:r8:b> <urn:r8:p1> 2 . \
               <urn:r8:c> <urn:r8:p2> 1 . \
             }",
            &Default::default(),
        )
        .unwrap();
        let sb_r8 = r8_store.snapshot();
        assert_eq!(sb_r8.lookup_iri("urn:r8:p1").unwrap().tag(), Tag::Delta);
        assert_eq!(sb_r8.lookup_iri("urn:r8:p2").unwrap().tag(), Tag::Delta);
        assert!(should_use_streaming_diff(&sa_r8, &sb_r8, &[], &[], false).unwrap());

        let r8_cap = std::cell::Cell::new(None::<u64>);
        let r8_used = std::cell::Cell::new(0u64);
        let r8_refused_64 = std::cell::Cell::new(0usize);
        let r8_one_key_attempts = std::cell::Cell::new(0usize);
        let r8_admit = |bytes: u64| {
            if r8_cap.get().is_none() && bytes == 64 * size_of::<Key>() as u64 {
                // Freeze opaque cap with 128 bytes remaining (< 256-byte SPO Preparation).
                r8_cap.set(Some(r8_used.get() + 128));
            }
            if r8_cap.get().is_some() && bytes == size_of::<Key>() as u64 {
                r8_one_key_attempts.set(r8_one_key_attempts.get() + 1);
            }
            let next = r8_used.get().saturating_add(bytes);
            if r8_cap.get().is_some_and(|cap| next > cap) {
                if bytes >= 63 * size_of::<Key>() as u64 {
                    r8_refused_64.set(r8_refused_64.get() + 1);
                }
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            r8_used.set(next);
            Ok(())
        };
        let mut net_r8 = Net {
            admission: Some(&r8_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_r8, &sb_r8, &[], &[], &mut net_r8).expect(
            "overlay-then-physical U2 rows must evict overlay row and reuse 32-byte slot under 128-byte cap",
        );
        assert!(r8_refused_64.get() >= 2);
        assert_eq!(r8_one_key_attempts.get(), 1);
        assert!(net_r8.map.is_empty());
        // Verify `sa_r8.perm(Perm::Spo)` was NEVER decoded (0 cache hits on probe 1).
        let r8_probe_q = [
            sa_r8.lookup_iri("urn:r8:c").unwrap(),
            sa_r8.lookup_iri("urn:r8:p2").unwrap(),
            crate::id::inline_id(&oxrdf::Term::Literal(oxrdf::Literal::from(1i64))).unwrap(),
            Id::DEFAULT_GRAPH,
        ];
        let r8_hits_before = sa_r8.cache.hits();
        assert!(
            sa_r8
                .contains_prepared(&r8_probe_q, &unbounded_prep)
                .unwrap()
        );
        assert_eq!(
            sa_r8.cache.hits(),
            r8_hits_before,
            "overlay-then-physical slot reuse must never decode physical source Perm::Spo"
        );

        // (2l) Round 9 P2: 64 matching base-ID overlay rows + 1 matching physical-base row
        //      sharing a >32-byte predicate moved to target delta vocab, with exactly 32 bytes
        //      remaining after the 64-key stage. Trying the 1-key exact tail BEFORE overlay
        //      eviction admits the 65th row in 32 bytes and merge-matches all 65 rows without
        //      evicting the 64 overlay rows into >32-byte reverse translation scratch.
        let r9_dir = tempfile::tempdir().unwrap();
        let r9_store = open_flat_diff_store(&r9_dir.path().join("db"));
        let r9_pred = "urn:r9:long_shared_predicate_iri_over_thirty_two_bytes";
        assert!(crate::id::iri_key(r9_pred).len() > size_of::<Key>());
        let mut r9_init = String::with_capacity(4_100 * 64);
        for i in 0..4_095usize {
            r9_init.push_str(&format!(
                "<urn:r9:a{i:04}> <urn:r9:ap> \"0\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
            ));
        }
        r9_init.push_str(&format!(
            "<urn:r9:b> <{r9_pred}> \"0\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n\
             <urn:r9:c> <{r9_pred}> \"999\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
        ));
        r9_store
            .load_base(&[crate::io::Source::from_bytes(
                r9_init.into_bytes(),
                oxrdfio::RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        // Delete `<urn:r9:b> <r9_pred> 0` and insert 64 base-ID overlay rows `<urn:r9:b> <r9_pred> 1..=64`
        // (sorting BEFORE physical-base `<urn:r9:c> <r9_pred> 999` in GSPO, `dvocab_len == 0`).
        let mut r9_ov = format!("DELETE DATA {{ <urn:r9:b> <{r9_pred}> 0 . }}; INSERT DATA {{ ");
        for i in 1..=64usize {
            r9_ov.push_str(&format!("<urn:r9:b> <{r9_pred}> {i} . "));
        }
        r9_ov.push('}');
        crate::sparql::update::update(&r9_store, &r9_ov, &Default::default()).unwrap();
        let sa_r9 = r9_store.snapshot();
        assert_eq!(sa_r9.dvocab_len, 0);
        assert_eq!(sa_r9.delta.inserts(), 64);
        assert_eq!(sa_r9.lookup_iri(r9_pred).unwrap().tag(), Tag::Vocab);

        // Compact without `<r9_pred>`, then reinsert all 65 matching rows in Gen 2's overlay.
        crate::sparql::update::update(
            &r9_store,
            &format!("DELETE WHERE {{ ?s <{r9_pred}> ?o }}"),
            &Default::default(),
        )
        .unwrap();
        r9_store.compact().unwrap();
        let mut r9_reins = format!("INSERT DATA {{ <urn:r9:c> <{r9_pred}> 999 . ");
        for i in 1..=64usize {
            r9_reins.push_str(&format!("<urn:r9:b> <{r9_pred}> {i} . "));
        }
        r9_reins.push('}');
        crate::sparql::update::update(&r9_store, &r9_reins, &Default::default()).unwrap();
        let sb_r9 = r9_store.snapshot();
        assert_eq!(sb_r9.lookup_iri(r9_pred).unwrap().tag(), Tag::Delta);
        assert!(should_use_streaming_diff(&sa_r9, &sb_r9, &[], &[], false).unwrap());

        let r9_cap = std::cell::Cell::new(None::<u64>);
        let r9_used = std::cell::Cell::new(0u64);
        let r9_refused_second_64 = std::cell::Cell::new(false);
        let r9_one_key_attempts = std::cell::Cell::new(0usize);
        let r9_admit = |bytes: u64| {
            if r9_cap.get().is_none() {
                r9_used.set(r9_used.get().saturating_add(bytes));
                if bytes == 64 * size_of::<Key>() as u64 {
                    // Freeze opaque cap with exactly 32 bytes (1 Key) remaining past 64-key stage.
                    r9_cap.set(Some(r9_used.get() + size_of::<Key>() as u64));
                }
                return Ok(());
            }
            if bytes == size_of::<Key>() as u64 {
                r9_one_key_attempts.set(r9_one_key_attempts.get() + 1);
            }
            let next = r9_used.get().saturating_add(bytes);
            if r9_cap.get().is_some_and(|cap| next > cap) {
                if bytes == 64 * size_of::<Key>() as u64 {
                    r9_refused_second_64.set(true);
                }
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: 0,
                }));
            }
            r9_used.set(next);
            Ok(())
        };
        let mut net_r9 = Net {
            admission: Some(&r9_admit),
            map: FxHashMap::default(),
            opts: &base_opts,
            readable: FxHashMap::default(),
            tally: None,
        };
        compare_states_streaming(&sa_r9, &sb_r9, &[], &[], &mut net_r9).expect(
            "64 overlay + 1 physical row sharing >32-byte predicate must use 32-byte exact tail before eviction",
        );
        assert!(r9_refused_second_64.get());
        assert_eq!(r9_one_key_attempts.get(), 1);
        assert!(net_r9.map.is_empty());
    }
}
