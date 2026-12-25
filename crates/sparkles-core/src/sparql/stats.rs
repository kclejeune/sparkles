//! Exact counts from the index statistics on any snapshot.
//!
//! A generation's statistics count over every quad of its base index: the distinct
//! subjects, predicates and objects, the quads and the distinct subjects and objects of
//! each predicate, and the distinct instances of each `rdf:type` class. A query sees that
//! base with the snapshot's delta applied, and it may read only some of the graphs. The
//! delta holds inserted quads that are not in the base and deleted quads that are, so a
//! snapshot's quads are the base minus the deleted plus the inserted, without overlap.
//! The counts here start from the statistics and are corrected for both differences:
//!
//! * Base quads in graphs the query does not read are taken out. Each one is a row less.
//!   A value one of them holds is a distinct value less, unless a base quad of a read
//!   graph holds it too, which one index probe per value decides. This part depends only
//!   on the generation and is kept with it.
//! * Each inserted or deleted quad of a read graph is a row more or less. A value it
//!   holds is a distinct value more when no quad of a read graph held it before, and one
//!   less when none holds it after, again one probe per value. This part is kept with the
//!   snapshot, so repeated queries at one commit do not redo it.
//!
//! The work grows with the delta and with the quads of unread graphs, not with the
//! data. The planner takes these counts only when that work is smaller than reading the
//! scan they replace, and the result equals the scan's in every case.

use super::plan::GraphFilter;
use crate::builder::Stats;
use crate::error::Result;
use crate::index::{ALL_COLS, Block, ColMask, Key, Perm, PermIndex, bound_cols, pad};
use crate::store::KeySet;
use crate::store::{Delta, Snapshot};
use crate::text::MaskTextIdentity;
use parking_lot::Mutex;
use rustc_hash::{FxBuildHasher, FxHashMap};
use std::sync::{Arc, Weak};

/// Maximum quads per fixed subject or object across all graphs. Filtering and
/// projection cannot increase it. A delta can, so only use unmodified bases.
pub(super) fn max_degree(ctx: &super::ctx::Ctx, p: u64, component: usize) -> Option<u64> {
    if !ctx.opt.node_sets || !ctx.snap.delta.is_empty() {
        return None;
    }
    let links = ctx
        .snap
        .generation
        .stats
        .correlations
        .get()?
        .links
        .as_ref()?;
    let (_, out, inn) = links.degrees[links.degrees.binary_search_by_key(&p, |x| x.0).ok()?];
    match component {
        crate::index::S if out > 0 => Some(out),
        crate::index::O if inn > 0 => Some(inn),
        _ => None,
    }
}

/// Rows a scan reads in the time of one index probe, for weighing a correction that
/// probes the index against the scan it replaces. A probe measured at 30 to 60 rows of a
/// run-counting scan; the lower end is taken because later queries at the same snapshot
/// reuse the correction.
pub const PROBE_ROWS: u64 = 32;

#[cfg(test)]
thread_local! {
    /// Lifts the work limit in tests, so that every correction runs on small data.
    pub static UNLIMITED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The key column holding the graph in every permutation but GSPO.
const GRAPH_COL: usize = 3;

/// What a count counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Measure {
    /// quads (the rows of a scan that reads a single graph)
    Rows,
    /// distinct values of the first `n` key columns, with `n` at most 3 so that the graph
    /// is not one of them
    Distinct(usize),
}

/// A count the statistics can answer: over a permutation's keys that start with `prefix`
/// and lie in a graph `graphs` accepts.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CountKey {
    pub perm: Perm,
    pub prefix: Vec<u64>,
    /// one count per value of the key column after the prefix, instead of a single count
    pub grouped: bool,
    pub measure: Measure,
    pub graphs: GraphFilter,
}

impl CountKey {
    /// The group a key belongs to (0 for a single count).
    fn group(&self, k: &Key) -> u64 {
        if self.grouped {
            k[self.prefix.len()]
        } else {
            0
        }
    }
}

/// The answer to a [`CountKey`].
#[derive(Debug)]
pub struct Counts {
    /// (value of the grouped column, count) in value order, without zero counts; a single
    /// count has the value 0
    pub counts: Vec<(u64, u64)>,
    /// quads of the delta the statistics were corrected for
    pub delta: usize,
    /// base quads of graphs the query does not read that were taken out
    pub unread: u64,
}

impl Counts {
    /// The sum of the counts (the single count when not grouped).
    pub fn total(&self) -> u64 {
        self.counts.iter().map(|c| c.1).sum()
    }

    /// The EXPLAIN note for a plan answered from these counts.
    pub fn note(&self) -> String {
        let mut s = String::from(" [from statistics");
        if self.delta > 0 {
            s.push_str(&format!(", corrected for {} delta quads", self.delta));
        }
        if self.unread > 0 {
            s.push_str(&format!(
                ", without {} quads of graphs not read",
                self.unread
            ));
        }
        s.push(']');
        s
    }
}

/// The named graphs a graph view reads, and whether they are all the snapshot has.
pub(crate) type VisibleGraphs = (Arc<Vec<crate::id::Id>>, bool);

/// A non-owning entry in [`CountCache::views`], so visible graph lists never outlive
/// the query or caller that holds them without credit.
type CachedVisibleGraphs = (Weak<Vec<crate::id::Id>>, bool);

static COUNT_CACHE_UIDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Which non-owning mask deduplication table a [`MaskSlot`] belongs to.
/// Legacy unbudgeted callers (`GraphAccess::masked`) and controlled callers
/// (`GraphAccess::masked_controlled`) never share physical mask slots so a legacy
/// caller cannot acquire a mask paid for by a controlled preparation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MaskCacheKind {
    Legacy,
    Controlled,
}

/// Counts already worked out, kept with a generation (the part that depends only on the
/// base) or with a snapshot (the final answers), and the FILTER selectivities and key
/// probes measured on a snapshot (see [`super::sample`] and [`super::keyprobe`]).
pub struct CountCache {
    /// process-unique identity of the snapshot view that owns this cache
    uid: u64,
    counts: Mutex<FxHashMap<CountKey, Arc<Counts>>>,
    sampled: Mutex<FxHashMap<String, super::sample::Sampled>>,
    probed: Mutex<FxHashMap<super::keyprobe::ProbeKey, super::keyprobe::CachedCounts>>,
    /// non-owning cache of the named graphs each read rule of a graph view sees (see
    /// [`crate::access::GraphAccess::visible_named`]); entries live only while a caller
    /// holds the `Arc<Vec<Id>>`
    views: Mutex<FxHashMap<String, CachedVisibleGraphs>>,
    /// non-owning slots for legacy masked snapshots (`GraphAccess::masked`)
    masks: Mutex<MaskSlots>,
    /// non-owning slots for controlled masked snapshots (`GraphAccess::masked_controlled`),
    /// kept separate from legacy `masks` so legacy callers cannot upgrade paid masks
    controlled_masks: Mutex<MaskSlots>,
    /// the correction of each predicate pattern table for the snapshot's delta (see
    /// [`super::patternplan`]), `None` when the delta touches too many subjects
    patterns: Mutex<FxHashMap<PatternKey, Option<Arc<crate::patterns::Correction>>>>,
}

impl Default for CountCache {
    fn default() -> Self {
        Self {
            uid: COUNT_CACHE_UIDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            counts: Default::default(),
            sampled: Default::default(),
            probed: Default::default(),
            views: Default::default(),
            masks: Default::default(),
            controlled_masks: Default::default(),
            patterns: Default::default(),
        }
    }
}

/// A pattern table and the size of the delta its correction was worked out for.
type PatternKey = (crate::patterns::Scope, usize, usize);

/// Where the masked snapshot of one view is deduplicated while live: a second concurrent
/// request waits for the first and reuses the live `Arc<Snapshot>` without keeping it
/// alive after the last owning view or caller drops.
pub(crate) type MaskSlot = Arc<Mutex<Weak<Snapshot>>>;

type MaskSlots = hashbrown::HashMap<MaskKey<String>, MaskSlot, FxBuildHasher>;

#[derive(PartialEq, Eq, Hash)]
struct MaskKey<S> {
    policy: S,
    text: MaskTextIdentity,
}

impl hashbrown::Equivalent<MaskKey<String>> for MaskKey<&str> {
    fn equivalent(&self, key: &MaskKey<String>) -> bool {
        self.text == key.text && self.policy == key.policy
    }
}

impl CountCache {
    /// Entries kept before the cache starts over.
    const ENTRIES: usize = 1024;
    /// Maximum live entries retained in the non-owning visible-graph and mask maps.
    const VIEW_ENTRIES: usize = 64;
    /// Maximum serialized key length admitted to the non-owning view and mask maps.
    const MAX_CACHE_KEY_BYTES: usize = 4096;

    fn get(&self, k: &CountKey) -> Option<Arc<Counts>> {
        self.counts.lock().get(k).cloned()
    }

    fn put(&self, k: &CountKey, c: Arc<Counts>) {
        let mut m = self.counts.lock();
        if m.len() >= Self::ENTRIES {
            m.clear();
        }
        m.insert(k.clone(), c);
    }

    /// A selectivity measured on a sample, by the pattern and conjunct it was measured for.
    pub(super) fn sampled(&self, k: &str) -> Option<super::sample::Sampled> {
        self.sampled.lock().get(k).copied()
    }

    pub(super) fn set_sampled(&self, k: String, s: super::sample::Sampled) {
        let mut m = self.sampled.lock();
        if m.len() >= Self::ENTRIES {
            m.clear();
        }
        m.insert(k, s);
    }

    /// Counts aligned to the sampled keys, including fixed-subject stars.
    pub(super) fn probed(
        &self,
        k: &super::keyprobe::ProbeKey,
    ) -> Option<super::keyprobe::CachedCounts> {
        self.probed.lock().get(k).cloned()
    }

    pub(super) fn set_probed(
        &self,
        k: super::keyprobe::ProbeKey,
        m: super::keyprobe::CachedCounts,
    ) {
        let mut p = self.probed.lock();
        if p.len() >= Self::ENTRIES {
            p.clear();
        }
        p.insert(k, m);
    }

    /// Call `f` with every cached probe count.
    #[cfg(test)]
    pub(super) fn each_probed(
        &self,
        mut f: impl FnMut(&super::keyprobe::ProbeKey, &super::keyprobe::CachedCounts),
    ) {
        for (k, m) in self.probed.lock().iter() {
            f(k, m);
        }
    }

    /// The visible named graphs of a graph view's read rule, by the rule's key, if a
    /// live caller still retains them. Dead entries are pruned on lookup.
    pub(crate) fn view(&self, k: &str) -> Option<VisibleGraphs> {
        let mut m = self.views.lock();
        if let Some((weak, all)) = m.get(k) {
            if let Some(ids) = weak.upgrade() {
                return Some((ids, *all));
            }
            m.remove(k);
        }
        None
    }

    pub(crate) fn uid(&self) -> u64 {
        self.uid
    }

    /// The slot of a legacy masked snapshot, by its policy and text state.
    pub(crate) fn mask_slot(&self, policy: &str, text: MaskTextIdentity) -> MaskSlot {
        if policy.len() > Self::MAX_CACHE_KEY_BYTES {
            return MaskSlot::default();
        }
        let mut m = self.masks.lock();
        if let Some(s) = m.get(&MaskKey { policy, text }) {
            return s.clone();
        }
        m.retain(|_, slot| slot.try_lock().is_none_or(|guard| guard.strong_count() > 0));
        // a few views at a time in practice; a burst of distinct ones starts over
        if m.len() >= Self::VIEW_ENTRIES {
            m.clear();
        }
        let s = MaskSlot::default();
        m.insert(
            MaskKey {
                policy: policy.into(),
                text,
            },
            s.clone(),
        );
        s
    }

    pub(crate) fn prepared_mask_slot(
        &self,
        policy: &str,
        text: MaskTextIdentity,
        preparation: &crate::access::Preparation,
    ) -> Result<Option<MaskSlot>> {
        preparation.check()?;
        if policy.len() > Self::MAX_CACHE_KEY_BYTES {
            return Ok(None);
        }
        let slots = preparation.lock(&self.controlled_masks)?;
        let slot = slots.get(&MaskKey { policy, text }).cloned();
        preparation.check()?;
        Ok(slot)
    }

    /// Only complete successful controlled masks enter the non-owning controlled
    /// deduplication table. Controlled cold builders may race, never install an empty
    /// slot or evict live views on refusal, never share slots with legacy callers, and
    /// never keep a masked snapshot alive past its last owner.
    pub(crate) fn cache_prepared_mask(
        &self,
        policy: String,
        text: MaskTextIdentity,
        value: &Arc<Snapshot>,
        preparation: &crate::access::Preparation,
    ) -> Result<Option<MaskSlot>> {
        // Bound hashing, equality and relocation on both lookup and insertion.
        if policy.len() > Self::MAX_CACHE_KEY_BYTES {
            preparation.check()?;
            return Ok(None);
        }
        let _workspace = preparation.reserve(32 << 10)?;
        let mut slots = preparation.lock(&self.controlled_masks)?;
        slots.retain(|_, slot| slot.try_lock().is_none_or(|guard| guard.strong_count() > 0));
        let key = MaskKey { policy, text };
        // Retain kept live slots and those locked by a concurrent reader.
        if slots.len() >= Self::VIEW_ENTRIES || slots.contains_key(&key) {
            preparation.check()?;
            return Ok(None);
        }
        slots.try_reserve(1).map_err(|_| preparation.exhausted())?;
        preparation.check()?;
        let slot = Arc::new(Mutex::new(Arc::downgrade(value)));
        slots.insert(key, slot.clone());
        Ok(Some(slot))
    }

    /// Best-effort removal of a mask slot whose owning masked snapshot has just been
    /// dropped, if no concurrent builder has replaced it with a live snapshot.
    pub(crate) fn evict_mask_slot(
        &self,
        kind: MaskCacheKind,
        policy: &str,
        text: MaskTextIdentity,
        slot: &MaskSlot,
    ) {
        let key = MaskKey { policy, text };
        let mut m = match kind {
            MaskCacheKind::Legacy => self.masks.lock(),
            MaskCacheKind::Controlled => self.controlled_masks.lock(),
        };
        let should_remove = m
            .get(&key)
            .filter(|current| Arc::ptr_eq(current, slot))
            .is_some_and(|current| current.try_lock().is_some_and(|g| g.strong_count() == 0));
        if should_remove {
            m.remove(&key);
        }
    }

    /// The correction of the pattern table of `scope` for the delta of `snap`, worked out
    /// by `compute` once per snapshot. An error (a cancelled query) is not kept.
    pub(crate) fn pattern_correction(
        &self,
        scope: crate::patterns::Scope,
        snap: &Snapshot,
        compute: impl FnOnce(&Snapshot) -> Result<Option<crate::patterns::Correction>>,
    ) -> Option<Arc<crate::patterns::Correction>> {
        let spo = Perm::Spo.index();
        let key = (scope, snap.delta.ins[spo].len(), snap.delta.del[spo].len());
        if let Some(c) = self.patterns.lock().get(&key) {
            return c.clone();
        }
        let c = compute(snap).ok()?.map(Arc::new);
        let mut m = self.patterns.lock();
        if m.len() >= 16 {
            m.clear();
        }
        m.insert(key, c.clone());
        c
    }

    pub(crate) fn put_view(&self, k: String, v: &VisibleGraphs) {
        if k.len() > Self::MAX_CACHE_KEY_BYTES {
            return;
        }
        let mut m = self.views.lock();
        m.retain(|_, (weak, _)| weak.strong_count() > 0);
        if m.len() >= Self::VIEW_ENTRIES {
            m.clear();
        }
        m.insert(k, (Arc::downgrade(&v.0), v.1));
    }

    #[cfg(test)]
    pub(crate) fn mask_entry_count(&self) -> usize {
        self.masks.lock().len() + self.controlled_masks.lock().len()
    }

    #[cfg(test)]
    pub(crate) fn live_mask_count(&self) -> usize {
        let count = |map: &Mutex<MaskSlots>| {
            map.lock()
                .values()
                .filter(|slot| slot.try_lock().is_some_and(|g| g.strong_count() > 0))
                .count()
        };
        count(&self.masks) + count(&self.controlled_masks)
    }

    #[cfg(test)]
    pub(crate) fn legacy_mask_entry_count(&self) -> usize {
        self.masks.lock().len()
    }

    #[cfg(test)]
    pub(crate) fn controlled_mask_entry_count(&self) -> usize {
        self.controlled_masks.lock().len()
    }

    #[cfg(test)]
    pub(crate) fn view_entry_count(&self) -> usize {
        self.views.lock().len()
    }

    #[cfg(test)]
    pub(crate) fn live_view_count(&self) -> usize {
        self.views
            .lock()
            .values()
            .filter(|(weak, _)| weak.strong_count() > 0)
            .count()
    }
}

/// The exact answer to `key` on `snap`, or `None` when the statistics do not hold it or
/// correcting them for the snapshot's delta and the quads in unread graphs would cost more
/// than `budget` rows of a scan. `rdf_type` is the snapshot's id of `rdf:type` (class counts); `check` is called now
/// and then for cancellation and deadlines.
pub fn exact_counts(
    snap: &Snapshot,
    key: &CountKey,
    rdf_type: Option<u64>,
    budget: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<Option<Arc<Counts>>> {
    if snap.derived_layer().is_some() || key.perm == Perm::Gspo {
        return Ok(None);
    }
    if let Some(c) = snap.counts.get(key) {
        return Ok(Some(c));
    }
    let generation = &snap.generation;
    let stats = &generation.stats;
    let Some(counts) = base_stats(stats, key, rdf_type) else {
        return Ok(None);
    };
    let unread: u64 = stats
        .graphs
        .iter()
        .filter(|(g, _)| !key.graphs.accepts(*g))
        .map(|(_, n)| n)
        .sum();
    #[cfg(test)]
    let budget = if UNLIMITED.get() { u64::MAX } else { budget };
    let per_quad = match key.measure {
        Measure::Rows => 1,
        Measure::Distinct(_) => PROBE_ROWS,
    };
    let cached = generation.counts.get(key);
    let mut work = 0u64;
    if unread > 0 && cached.is_none() {
        work = unread.saturating_mul(per_quad);
    }
    let pi = key.perm.index();
    let room = (budget.saturating_sub(work) / per_quad) as usize;
    let changes = (Delta::count_prefix(&snap.delta.ins[pi], &key.prefix)
        + Delta::count_prefix(&snap.delta.del[pi], &key.prefix))
    .min(room.saturating_add(1) as u64);
    work = work.saturating_add(changes.saturating_mul(per_quad));
    if work > budget {
        return Ok(None);
    }
    check()?;
    let base = match cached {
        Some(b) => b,
        None if unread == 0 => Arc::new(Counts {
            counts,
            delta: 0,
            unread: 0,
        }),
        None => {
            let b = Arc::new(without_unread(snap, key, counts, unread, check)?);
            generation.counts.put(key, b.clone());
            b
        }
    };
    let out = if changes == 0 {
        base
    } else {
        Arc::new(with_delta(snap, key, &base, unread == 0, check)?)
    };
    snap.counts.put(key, out.clone());
    Ok(Some(out))
}

/// The statistics' answer to `key` over every graph of the base, in group order and
/// without zero counts.
fn base_stats(stats: &Stats, key: &CountKey, rdf_type: Option<u64>) -> Option<Vec<(u64, u64)>> {
    use Measure::{Distinct, Rows};
    let mut v = match (key.perm, key.prefix.as_slice(), key.grouped, key.measure) {
        (Perm::Spo | Perm::Sop, [], false, Distinct(1)) => vec![(0, stats.distinct_subjects)],
        (Perm::Pso | Perm::Pos, [], false, Distinct(1)) => vec![(0, stats.distinct_predicates)],
        (Perm::Osp | Perm::Ops, [], false, Distinct(1)) => vec![(0, stats.distinct_objects)],
        // the statistics list every predicate of the base: one not listed has no quads
        (Perm::Pso, [p], false, Distinct(2)) => {
            vec![(0, stats.predicate(*p).map_or(0, |s| s.distinct_subjects))]
        }
        (Perm::Pos, [p], false, Distinct(2)) => {
            vec![(0, stats.predicate(*p).map_or(0, |s| s.distinct_objects))]
        }
        (Perm::Pos, [t], true, Distinct(3)) if Some(*t) == rdf_type => {
            let mut c = stats.classes.clone();
            c.sort_unstable();
            c
        }
        (Perm::Pso | Perm::Pos, [], true, Rows) => {
            stats.predicates.iter().map(|s| (s.p, s.count)).collect()
        }
        // the distinct subjects and objects of every predicate (schema reports)
        (Perm::Pso, [], true, Distinct(2)) => stats
            .predicates
            .iter()
            .map(|s| (s.p, s.distinct_subjects))
            .collect(),
        (Perm::Pos, [], true, Distinct(2)) => stats
            .predicates
            .iter()
            .map(|s| (s.p, s.distinct_objects))
            .collect(),
        _ => return None,
    };
    v.retain(|c| c.1 > 0);
    Some(v)
}

/// `counts` (over every graph of the base) without the base quads of graphs that `key`
/// does not read.
fn without_unread(
    snap: &Snapshot,
    key: &CountKey,
    counts: Vec<(u64, u64)>,
    unread: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<Counts> {
    let generation = &snap.generation;
    let gspo = generation.perm(Perm::Gspo);
    let mut less: FxHashMap<u64, u64> = FxHashMap::default();
    let mut values: Vec<Key> = Vec::new();
    let plen = key.prefix.len();
    for &(g, _) in &generation.stats.graphs {
        if key.graphs.accepts(g) {
            continue;
        }
        gspo.for_each_range_until(&snap.cache, &[g], |b, s, e| {
            for i in s..e {
                let k = key.perm.to_key(&Perm::Gspo.to_quad(&b.key(i)));
                if k[..plen] != key.prefix[..] {
                    continue;
                }
                match key.measure {
                    Measure::Rows => *less.entry(key.group(&k)).or_default() += 1,
                    Measure::Distinct(n) => values.push(project(&k, n)),
                }
            }
            check()?;
            Ok(true)
        })?;
    }
    if let Measure::Distinct(n) = key.measure {
        values.sort_unstable();
        values.dedup();
        let mut probe = Prober::new(snap, key, false);
        for (i, x) in values.iter().enumerate() {
            if i % 1024 == 1023 {
                check()?;
            }
            if !probe.holds(&x[..n], None)? {
                *less.entry(key.group(x)).or_default() += 1;
            }
        }
    }
    let counts = counts
        .into_iter()
        .filter_map(|(g, n)| {
            let n = n - less.get(&g).copied().unwrap_or(0).min(n);
            (n > 0).then_some((g, n))
        })
        .collect();
    Ok(Counts {
        counts,
        delta: 0,
        unread,
    })
}

/// `base` (the counts of the base in the read graphs) with the snapshot's delta applied.
/// `all_read` says that every base quad lies in a read graph.
fn with_delta(
    snap: &Snapshot,
    key: &CountKey,
    base: &Counts,
    all_read: bool,
    check: &dyn Fn() -> Result<()>,
) -> Result<Counts> {
    let pi = key.perm.index();
    let del = &snap.delta.del[pi];
    let read = |k: &&Key| key.graphs.accepts(k[GRAPH_COL]);
    let ins = Delta::range(&snap.delta.ins[pi], &key.prefix).filter(read);
    let dels = Delta::range(del, &key.prefix).filter(read);
    let mut change: FxHashMap<u64, i64> = FxHashMap::default();
    let mut delta = 0usize;
    match key.measure {
        Measure::Rows => {
            for k in ins {
                *change.entry(key.group(k)).or_default() += 1;
                delta += 1;
            }
            for k in dels {
                *change.entry(key.group(k)).or_default() -= 1;
                delta += 1;
            }
        }
        Measure::Distinct(n) => {
            // (value, inserted) for each changed quad of a read graph
            let mut values: Vec<(Key, bool)> = ins
                .map(|k| (project(k, n), true))
                .chain(dels.map(|k| (project(k, n), false)))
                .collect();
            delta = values.len();
            values.sort_unstable();
            let mut probe = Prober::new(snap, key, all_read);
            let mut i = 0;
            while i < values.len() {
                if i % 1024 == 0 {
                    check()?;
                }
                let x = values[i].0;
                let mut j = i;
                let (mut inserted, mut deleted) = (false, false);
                while j < values.len() && values[j].0 == x {
                    inserted |= values[j].1;
                    deleted |= !values[j].1;
                    j += 1;
                }
                i = j;
                let x = &x[..n];
                // deleted quads were in the base; inserted ones are there afterwards
                let before = deleted || probe.holds(x, None)?;
                let after = inserted
                    || if deleted {
                        probe.holds(x, Some(del))?
                    } else {
                        before
                    };
                if before != after {
                    let g = key.group(&pad(x, 0));
                    *change.entry(g).or_default() += if after { 1 } else { -1 };
                }
            }
        }
    }
    let mut changed: Vec<(u64, i64)> = change.into_iter().filter(|c| c.1 != 0).collect();
    changed.sort_unstable();
    let mut counts = Vec::with_capacity(base.counts.len() + changed.len());
    let (mut a, mut b) = (base.counts.iter().peekable(), changed.iter().peekable());
    loop {
        let (g, n) = match (a.peek(), b.peek()) {
            (None, None) => break,
            (Some(&&(ga, na)), Some(&&(gb, nb))) if ga == gb => {
                a.next();
                b.next();
                (ga, na as i64 + nb)
            }
            (Some(&&(ga, na)), Some(&&(gb, _))) if ga < gb => {
                a.next();
                (ga, na as i64)
            }
            (Some(&&(ga, na)), None) => {
                a.next();
                (ga, na as i64)
            }
            (_, Some(&&(gb, nb))) => {
                b.next();
                (gb, nb)
            }
        };
        debug_assert!(n >= 0, "negative count for group {g}");
        if n > 0 {
            counts.push((g, n as u64));
        }
    }
    Ok(Counts {
        counts,
        delta,
        unread: base.unread,
    })
}

/// The first `n` columns of a key, the others zero.
fn project(k: &Key, n: usize) -> Key {
    let mut x = [0; 4];
    x[..n].copy_from_slice(&k[..n]);
    x
}

/// Probes of one permutation of the base, for keys in ascending order: the block of the
/// last probe is kept, so the probes of nearby keys find it without a cache lookup.
struct Prober<'a> {
    snap: &'a Snapshot,
    key: &'a CountKey,
    idx: &'a PermIndex,
    /// every base quad lies in a read graph
    all_read: bool,
    /// (block number, decoded columns, block)
    held: Option<(usize, ColMask, Block)>,
}

impl<'a> Prober<'a> {
    fn new(snap: &'a Snapshot, key: &'a CountKey, all_read: bool) -> Prober<'a> {
        Prober {
            snap,
            key,
            idx: snap.generation.perm(key.perm),
            all_read,
            held: None,
        }
    }

    /// Whether a base quad of a read graph has a key starting with `x`, leaving out the
    /// quads in `deleted` when given. Every quad read before the answer is a quad of an
    /// unread graph or a deleted one, so a probe costs no more than those quads.
    fn holds(&mut self, x: &[u64], deleted: Option<&KeySet>) -> Result<bool> {
        let (lo, hi) = (pad(x, 0), pad(x, u64::MAX));
        let (b0, b1) = self.idx.key_block_range(&lo, &hi);
        let mut mask = bound_cols(&lo, &hi);
        if deleted.is_some() {
            mask = ALL_COLS;
        } else if !self.all_read {
            mask |= 1 << GRAPH_COL;
        }
        for b in b0..b1 {
            if self
                .held
                .as_ref()
                .is_none_or(|h| h.0 != b || h.1 & mask != mask)
            {
                let blk = self.snap.cache.get_cols(self.idx, b, mask)?;
                self.held = Some((b, mask, blk));
            }
            let blk = &self.held.as_ref().unwrap().2;
            let (s, e) = blk.key_range(&lo, &hi);
            if (s..e).any(|i| {
                (self.all_read || self.key.graphs.accepts(blk.cols[GRAPH_COL][i]))
                    && deleted.is_none_or(|d| !d.contains(&blk.key(i)))
            }) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// The directory belongs to the same immutable generation as GSPO. Older bases
/// may lack it. Decline before planning if the directory is incomplete or any
/// possible count would need the general aggregate's integer conversion.
pub(super) fn graph_directory_valid(ctx: &super::ctx::Ctx) -> Result<bool> {
    let generation = &ctx.snap.generation;
    let rows = generation.perm(Perm::Gspo).rows;
    if ctx.snap.derived_layer().is_some()
        || rows != generation.meta.quads
        || rows != generation.stats.quads
        || rows
            .checked_add(ctx.snap.delta.inserts() as u64)
            .and_then(|n| i64::try_from(n).ok())
            .and_then(crate::id::Id::from_i64)
            .is_none()
    {
        return Ok(false);
    }
    let mut total = 0u64;
    let mut prev = None;
    for &(g, n) in &generation.stats.graphs {
        ctx.check()?;
        if n == 0 || prev.is_some_and(|last| last >= g) || n > rows - total {
            return Ok(false);
        }
        total += n;
        prev = Some(g);
    }
    Ok(total == rows)
}

/// Merge three sorted graph streams without visiting every quad of a changed
/// graph. Prefix rank gives the delta count, then a strict seek skips the run.
pub(super) fn graph_sizes(
    ctx: &super::ctx::Ctx,
    graph: &GraphFilter,
    mut emit: impl FnMut(u64, u64) -> Result<()>,
) -> Result<()> {
    fn changes(set: &KeySet) -> impl Iterator<Item = (u64, u64)> + '_ {
        use std::ops::Bound::{Excluded, Unbounded};
        let mut next = set.first();
        std::iter::from_fn(move || {
            let g = next?[0];
            next = set
                .range((Excluded([g, u64::MAX, u64::MAX, u64::MAX]), Unbounded))
                .next();
            Some((g, Delta::count_prefix(set, &[g])))
        })
    }
    let [ins, del] = ctx.snap.delta.change_keys();
    let mut base = ctx.snap.generation.stats.graphs.iter().copied().peekable();
    let mut added = changes(ins).peekable();
    let mut removed = changes(del).peekable();
    let mut layer = ctx.snap.derived_layer().map(|l| (l.graph().0, l.len()));
    let mut allowed = graph.set_ids();
    while let Some(g) = [base.peek(), added.peek(), removed.peek(), layer.as_ref()]
        .into_iter()
        .flatten()
        .map(|x| x.0)
        .min()
    {
        ctx.check()?;
        let same = |x: &(u64, u64)| x.0 == g;
        let n = base.next_if(same).map_or(0, |x| x.1);
        let plus = added.next_if(same).map_or(0, |x| x.1);
        let minus = removed.next_if(same).map_or(0, |x| x.1);
        let virtual_rows = layer.take_if(|entry| same(entry)).map_or(0, |x| x.1);
        let live = n
            .checked_sub(minus)
            .and_then(|n| n.checked_add(virtual_rows))
            .and_then(|n| n.checked_add(plus))
            .ok_or_else(|| crate::Error::Corrupt("inconsistent GSPO graph count".into()))?;
        if live == 0 || g == crate::id::Id::DEFAULT_GRAPH.0 {
            continue;
        }
        if let Some(ids) = &mut allowed {
            while ids.first().is_some_and(|&id| id < g) {
                ctx.check()?;
                *ids = &ids[1..];
            }
            if ids.first() != Some(&g) {
                continue;
            }
        } else if !graph.accepts(g) {
            continue;
        }
        emit(g, live)?;
    }
    Ok(())
}
