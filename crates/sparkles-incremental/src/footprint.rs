//! Footprints: which changed quads can affect a circuit (spec F13 §3.3).
//!
//! A footprint lists, for every triple pattern and path of a query, its graph and its
//! constant subject, predicate and object. A commit whose changes match no entry cannot
//! change the result, so the pass skips the circuit after one hash probe per changed
//! quad.

use oxrdf::Term;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::id::Id;
use sparkles_core::store::Snapshot;
use std::sync::{Arc, OnceLock};

/// The graph an entry reads.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FGraph {
    /// any graph (a query with a dataset clause)
    Any,
    /// the default graph (the union of the named graphs when the store says so)
    Default,
    /// any named graph (`GRAPH ?g`)
    Named,
    /// this named graph
    Graph(Term),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
    pub g: FGraph,
    pub s: Option<Term>,
    pub p: Option<Term>,
    pub o: Option<Term>,
}

#[derive(Clone, Debug, Default)]
pub struct Footprint {
    pub entries: Vec<Entry>,
    /// every change matches
    pub all: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RGraph {
    Any,
    Default,
    Named,
    Graph(Id),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct REntry {
    g: RGraph,
    s: Option<Id>,
    o: Option<Id>,
    p: Option<Id>,
}

/// A footprint with its constants resolved against a snapshot (or against id tables).
#[derive(Clone, Debug, Default)]
pub struct Resolved {
    all: bool,
    by_p: FxHashMap<Id, Vec<REntry>>,
    any_p: Vec<REntry>,
    /// Graph-unrestricted (`RGraph::Any`) triple patterns indexed in O(1) hash sets so
    /// large rule footprints (such as query-time specialization) match without linear scans.
    any_preds: FxHashSet<Id>,
    any_ps: FxHashSet<(Id, Id)>,
    any_po: FxHashSet<(Id, Id)>,
    any_pso: FxHashSet<[Id; 3]>,
    any_free: Vec<(Option<Id>, Option<Id>)>,
    union: bool,
    /// the generation and delta vocabulary size the constants were resolved against
    at: (u64, u64),
    unresolved: bool,
    subscription: Option<(Arc<()>, u16)>,
}

impl Footprint {
    /// A footprint that matches every quad.
    pub fn all() -> Footprint {
        Footprint {
            entries: Vec::new(),
            all: true,
        }
    }

    /// Whether no entry and no wildcard is recorded.
    pub fn is_empty(&self) -> bool {
        !self.all && self.entries.is_empty()
    }

    pub fn add(&mut self, e: Entry) {
        if !self.entries.contains(&e) {
            self.entries.push(e);
        }
    }

    /// Add a whole-graph entry matching every triple in `g`.
    pub fn add_graph(&mut self, g: FGraph) {
        self.add(Entry {
            g,
            s: None,
            p: None,
            o: None,
        });
    }

    pub fn extend(&mut self, other: &Footprint) {
        self.all |= other.all;
        for e in &other.entries {
            self.add(e.clone());
        }
    }

    /// The footprint with its constants as ids of `snap`. A constant `snap` does not
    /// hold matches no quad, so its entry is left out.
    pub fn resolve(&self, snap: &Snapshot) -> Resolved {
        self.resolve_with(snap, |t| {
            Ok::<_, std::convert::Infallible>(snap.lookup_term(t))
        })
        .unwrap()
    }

    pub(crate) fn resolve_with<E>(
        &self,
        snap: &Snapshot,
        lookup: impl Fn(&Term) -> Result<Option<Id>, E>,
    ) -> Result<Resolved, E> {
        let mut r = Resolved {
            all: self.all,
            union: snap.union_default_graph,
            at: (snap.generation.uid, snap.dvocab_len),
            ..Default::default()
        };
        let id = |t: &Option<Term>| -> Result<Option<Option<Id>>, E> {
            match t {
                None => Ok(Some(None)),
                Some(t) => Ok(lookup(t)?.map(Some)),
            }
        };
        for e in &self.entries {
            let g = match &e.g {
                FGraph::Any => RGraph::Any,
                FGraph::Default => RGraph::Default,
                FGraph::Named => RGraph::Named,
                FGraph::Graph(t) => match lookup(t)? {
                    Some(i) => RGraph::Graph(i),
                    None => {
                        r.unresolved = true;
                        continue;
                    }
                },
            };
            let (Some(s), Some(p), Some(o)) = (id(&e.s)?, id(&e.p)?, id(&e.o)?) else {
                r.unresolved = true;
                continue;
            };
            if g == RGraph::Any {
                r.add_triple_pattern(s, p, o);
            } else {
                let re = REntry { g, s, o, p };
                match p {
                    Some(p) => r.by_p.entry(p).or_default().push(re),
                    None => r.any_p.push(re),
                }
            }
        }
        Ok(r)
    }
}

impl Resolved {
    /// A resolved footprint that matches every quad.
    pub fn all() -> Resolved {
        Resolved {
            all: true,
            ..Default::default()
        }
    }

    /// Whether every quad matches.
    pub fn everything(&self) -> bool {
        self.all
    }

    /// The number of distinct resolved pattern entries held.
    pub fn pattern_count(&self) -> usize {
        self.any_preds.len()
            + self.any_ps.len()
            + self.any_po.len()
            + self.any_pso.len()
            + self.any_free.len()
            + self.by_p.values().map(Vec::len).sum::<usize>()
            + self.any_p.len()
    }

    /// Add a graph-unrestricted (`RGraph::Any`) triple pattern by resolved ids.
    pub fn add_triple_pattern(&mut self, s: Option<Id>, p: Option<Id>, o: Option<Id>) {
        if self.all {
            return;
        }
        self.subscription = None;
        match (s, p, o) {
            (None, None, None) => {
                self.all = true;
            }
            (s, None, o) => {
                self.any_free.push((s, o));
            }
            (None, Some(p), None) => {
                self.any_preds.insert(p);
            }
            (Some(s), Some(p), None) => {
                self.any_ps.insert((p, s));
            }
            (None, Some(p), Some(o)) => {
                self.any_po.insert((p, o));
            }
            (Some(s), Some(p), Some(o)) => {
                self.any_pso.insert([s, p, o]);
            }
        }
    }

    /// Whether the resolution still holds for `snap`.
    pub fn current(&self, snap: &Snapshot) -> bool {
        // IDs in a committed generation are stable as the dictionary grows.
        self.at.0 == snap.generation.uid
            && self.union == snap.union_default_graph
            && (self.at.1 == snap.dvocab_len || (!self.unresolved && self.at.1 < snap.dvocab_len))
    }

    fn entry_matches(&self, e: &REntry, q: &[Id; 4]) -> bool {
        let g_ok = match e.g {
            RGraph::Any => true,
            RGraph::Default => {
                q[3] == Id::DEFAULT_GRAPH || (self.union && q[3] != Id::DEFAULT_GRAPH)
            }
            RGraph::Named => q[3] != Id::DEFAULT_GRAPH,
            RGraph::Graph(g) => q[3] == g,
        };
        g_ok && e.s.is_none_or(|s| s == q[0])
            && e.p.is_none_or(|p| p == q[1])
            && e.o.is_none_or(|o| o == q[2])
    }

    /// Whether a triple `[s, p, o]` matches any graph-unrestricted pattern in this
    /// resolved footprint.
    pub fn matches_triple(&self, t: &[Id; 3]) -> bool {
        if self.all {
            return true;
        }
        let [s, p, o] = *t;
        self.any_preds.contains(&p)
            || self.any_ps.contains(&(p, s))
            || self.any_po.contains(&(p, o))
            || self.any_pso.contains(t)
            || self
                .any_free
                .iter()
                .any(|&(fs, fo)| fs.is_none_or(|x| x == s) && fo.is_none_or(|x| x == o))
    }

    /// Whether a predicate `p` matches a whole-predicate `(None, Some(p), None)` entry.
    pub fn matches_predicate(&self, p: Id) -> bool {
        self.all || self.any_preds.contains(&p)
    }

    /// A negative answer proves a miss without looking at individual
    /// quads. Wildcards must still run the exact visibility-aware check.
    pub(crate) fn may_read(&self, mut has: impl FnMut(Id) -> bool) -> bool {
        self.all
            || !self.any_p.is_empty()
            || !self.any_free.is_empty()
            || self.by_p.keys().chain(&self.any_preds).any(|&p| has(p))
            || self.any_ps.iter().chain(&self.any_po).any(|&(p, _)| has(p))
            || self.any_pso.iter().any(|t| has(t[1]))
    }

    /// Whether a changed quad can affect the circuit.
    pub fn matches(&self, q: &[Id; 4]) -> bool {
        if self.matches_triple(&[q[0], q[1], q[2]]) {
            return true;
        }
        if let Some(es) = self.by_p.get(&q[1])
            && es.iter().any(|e| self.entry_matches(e, q))
        {
            return true;
        }
        self.any_p.iter().any(|e| self.entry_matches(e, q))
    }

    /// Whether any of the changes can affect the circuit.
    pub fn touches<'a>(&self, mut quads: impl Iterator<Item = &'a [Id; 4]>) -> bool {
        quads.any(|q| self.matches(q))
    }
}

/// Inverted subscriptions for one runtime. Each predicate bucket holds
/// the bits of the circuits that read it. Both kinds of collision only
/// add candidates. The exact visibility and quad checks still decide hits.
/// A fresh epoch bounds stale registrations without a lock on cell drop.
pub(crate) struct Subscriptions {
    epoch: Arc<()>,
    count: u16,
    readers: [u64; 256],
    wildcard: u64,
}

impl Default for Subscriptions {
    fn default() -> Self {
        Self {
            epoch: Arc::new(()),
            count: 0,
            readers: [0; 256],
            wildcard: 0,
        }
    }
}

fn bucket(p: Id) -> usize {
    (p.0.wrapping_mul(0x9e3779b97f4a7c15) >> 56) as usize
}

impl Subscriptions {
    fn register(&mut self, r: &mut Resolved) {
        if self.count == 4096 {
            *self = Self::default();
        }
        let bit = 1u64 << (self.count % 64);
        if r.may_read(|p| {
            self.readers[bucket(p)] |= bit;
            false
        }) {
            self.wildcard |= bit;
        }
        r.subscription = Some((self.epoch.clone(), self.count));
        self.count += 1;
    }
}

struct Audience {
    epoch: Arc<()>,
    count: u16,
    readers: u64,
}

/// Shared by all consumers of one immutable delta. The inverted index
/// is consulted once, even if several workers process the delta.
#[derive(Default)]
pub(crate) struct PredicateIndex {
    changed: [u64; 4],
    audience: OnceLock<Audience>,
}

impl PredicateIndex {
    pub(crate) fn of(d: &crate::circuit::DeltaSet) -> Option<Self> {
        if d.added.is_empty() && d.removed.is_empty() {
            return None;
        }
        let mut index = Self::default();
        for q in d.added.iter().chain(&d.removed) {
            index.mark(q[1]);
        }
        Some(index)
    }

    fn mark(&mut self, p: Id) {
        let i = bucket(p);
        self.changed[i / 64] |= 1 << (i % 64);
    }

    pub(crate) fn routes(
        &self,
        r: &mut Resolved,
        subscriptions: &parking_lot::Mutex<Subscriptions>,
    ) -> bool {
        let audience = self.audience.get_or_init(|| {
            let dispatch = subscriptions.lock();
            let mut readers = dispatch.wildcard;
            for (i, &word) in self.changed.iter().enumerate() {
                let mut bits = word;
                while bits != 0 {
                    readers |= dispatch.readers[i * 64 + bits.trailing_zeros() as usize];
                    bits &= bits - 1;
                }
            }
            Audience {
                epoch: dispatch.epoch.clone(),
                count: dispatch.count,
                readers,
            }
        });
        if let Some((epoch, ticket)) = &r.subscription
            && Arc::ptr_eq(epoch, &audience.epoch)
            && *ticket < audience.count
        {
            return audience.readers & (1 << (ticket % 64)) != 0;
        }
        // New resolutions and registrations after the round took its
        // snapshot must match against the changed predicates directly.
        let mut dispatch = subscriptions.lock();
        if r.subscription
            .as_ref()
            .is_none_or(|(epoch, _)| !Arc::ptr_eq(epoch, &dispatch.epoch))
        {
            dispatch.register(r);
        }
        drop(dispatch);
        r.may_read(|p| {
            let i = bucket(p);
            self.changed[i / 64] & (1 << (i % 64)) != 0
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_tracks_new_resolutions_wildcards_and_epoch_changes() {
        let registry = parking_lot::Mutex::new(Subscriptions::default());
        let mut a = Resolved::default();
        a.add_triple_pattern(None, Some(Id(1)), None);
        let mut b = Resolved::default();
        b.add_triple_pattern(Some(Id(5)), Some(Id(2)), None);
        let mut wildcard = Resolved::all();
        let changed = || {
            let mut d = PredicateIndex::default();
            d.mark(Id(2));
            d
        };
        for _ in 0..2 {
            let d = changed();
            assert!(!d.routes(&mut a, &registry));
            assert!(d.routes(&mut b, &registry));
            assert!(d.routes(&mut wildcard, &registry));
        }
        let previous = changed();
        assert!(!previous.routes(&mut a, &registry));
        *registry.lock() = Subscriptions::default();
        assert!(changed().routes(&mut b, &registry));
        a.add_triple_pattern(None, Some(Id(2)), None);
        assert!(previous.routes(&mut a, &registry));
        assert!(changed().routes(&mut a, &registry));
    }

    #[test]
    fn triple_pattern_matching_and_wildcards() {
        let mut r = Resolved::default();
        let (s, p, o) = (Id(10), Id(20), Id(30));
        r.add_triple_pattern(None, Some(p), Some(o));
        assert!(r.matches_triple(&[s, p, o]));
        assert!(r.matches_triple(&[Id(99), p, o]));
        assert!(!r.matches_triple(&[s, p, Id(31)]));
        assert!(!r.matches_predicate(p));
        r.add_triple_pattern(None, Some(p), None);
        assert!(r.matches_predicate(p));
        assert!(r.matches(&[s, p, Id(31), Id::DEFAULT_GRAPH]));
        assert_eq!(r.pattern_count(), 2);
        r.add_triple_pattern(None, None, None);
        assert!(r.everything());
        assert!(r.matches_triple(&[Id(1), Id(2), Id(3)]));
    }
}
