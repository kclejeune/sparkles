//! The follower: reads each watched branch's commits in order and matches them.
//!
//! One thread serves every branch. For each branch with a watch it keeps a cursor, a
//! delta subscription and, for each graph with a subtree watch, the graph's asserted
//! hierarchy as a map from child to parents. The map is kept in IRIs, which survive
//! the store's generation changes, and copied into ids of the current generation for
//! the walks. It is loaded once from the state at the cursor and then kept current
//! from each commit's hierarchy changes, in commit order, so the state before and after
//! each commit is known exactly.
//!
//! A changed quad in a watched graph matches the entity watches whose entity it names.
//! For subtree watches, each IRI it names is walked upward through its parents, in the
//! hierarchy before the commit and, when the commit changed the hierarchy, after it,
//! and the walk matches every subtree watch whose entity it reaches within the watch's
//! depth. The cost of a commit is its changes times the ancestors each walk visits,
//! whatever the size of a subtree.
//!
//! The watches whose owners see the same of a graph share a [`View`] of it. Triple
//! protections that decide a quad by its predicate and graph take the hidden changes and
//! the hidden hierarchy triples out of the view, so a watch matches only what its owner
//! could read in the change feed. An owner whose protections depend on the data has no
//! view, as it has no change feed, and its watches match nothing.
//!
//! A watch with the scope `inferred` also climbs the classification kept of its graph
//! when the page is read, joined with the asserted hierarchy, so that a class a reasoner
//! placed below the entity matches. That classification may be of an earlier or later
//! commit than those matched, and a commit is not matched again when a newer one is
//! kept. Only an owner who reads the whole dataset sees it. A classification that is kept
//! but cannot be read holds the branch at the commit, which is read again at the next
//! step. After [`HOLD`] the other matches go on. A commit that matches an inferred watch
//! without the classification is then marked as not exact, and the watch gets one
//! unverified match in place of the other commits it may have missed.

use super::http::{Sight, graph_term};
use super::{MATCH_MEMBERS, MAX_GRAPH_EDGES, Match, Owner, Scope, Watch, now_text};
use crate::auth::Kind;
use crate::notify::config::WatchSettings;
use crate::state::{AppState, Dataset};
#[cfg(feature = "ontology")]
use sparkles::handles::ontology::kept::{HierarchyGroup, KeptHierarchy};
use sparkles::history::{At, HistoryOptions};
use sparkles::id::Id;
use sparkles::index::Perm;
use sparkles::store::{
    ChangesOptions, Chunk, CommitDelta, DeltaSubscription, Snapshot, Store, TermKind,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// How often the follower looks at the branches when nothing wakes it.
const TICK: Duration = Duration::from_secs(1);
/// The commits one page of deltas holds.
const PAGE: usize = 64;
/// The pages one branch reads before the follower turns to the next branch.
const PAGES: usize = 16;
/// How long a branch waits at a commit for a kept classification that cannot be read.
const HOLD: Duration = Duration::from_secs(60);
/// The time the kept classifications of one page of commits may take to load.
#[cfg(feature = "ontology")]
const KEPT_READ: Duration = Duration::from_secs(10);

pub const SUBCLASS: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
pub const SUBPROPERTY: &str = "http://www.w3.org/2000/01/rdf-schema#subPropertyOf";
pub const BROADER: &str = "http://www.w3.org/2004/02/skos/core#broader";
pub const NARROWER: &str = "http://www.w3.org/2004/02/skos/core#narrower";
/// The hierarchy predicates, and whether the subject is the child. A predicate's place
/// here is its bit in the masks of [`Hierarchy::parents`] and [`View::hidden`].
const HIERARCHY: [(&str, bool); 4] = [
    (SUBCLASS, true),
    (SUBPROPERTY, true),
    (BROADER, true),
    (NARROWER, false),
];

/// Start the follower thread, which ends once the server is gone.
pub fn spawn(weak: Weak<AppState>) {
    let r = std::thread::Builder::new()
        .name("sparkles-watches".into())
        .spawn(move || {
            let mut f = Followers::default();
            loop {
                let Some(st) = weak.upgrade() else { return };
                let v = st.watches.version();
                f.step(&st);
                super::deliver::flush(&st);
                st.watches.wait(v, TICK);
            }
        });
    if let Err(e) = r {
        tracing::error!(target: "sparkles::watches", "cannot start the watch follower: {e}");
    }
}

/// The followers of every watched branch.
pub struct Followers {
    by_branch: HashMap<uuid::Uuid, Follower>,
    /// [`HOLD`], which tests shorten
    hold: Duration,
}

impl Default for Followers {
    fn default() -> Followers {
        Followers {
            by_branch: HashMap::new(),
            hold: HOLD,
        }
    }
}

impl Followers {
    /// Wait `hold` for a kept classification that cannot be read (tests).
    #[cfg(any(test, feature = "failpoints"))]
    pub fn set_hold(&mut self, hold: Duration) {
        self.hold = hold;
    }

    /// The names every follower keeps (tests).
    #[cfg(all(any(test, feature = "failpoints"), feature = "auth"))]
    pub fn names(&self) -> usize {
        self.by_branch.values().map(Follower::names).sum()
    }

    /// Read every watched branch's new commits and record the matches.
    pub fn step(&mut self, st: &Arc<AppState>) {
        let Ok((watches, cursors, version)) = st.watches.snapshot(st) else {
            self.by_branch.clear();
            return;
        };
        let bounds = crate::notify::settings(st).watches;
        let mut groups: BTreeMap<uuid::Uuid, Vec<Watch>> = BTreeMap::new();
        for w in watches {
            groups.entry(w.branch_id).or_default().push(w);
        }
        self.by_branch.retain(|id, _| groups.contains_key(id));
        let mut gone: Vec<uuid::Uuid> = Vec::new();
        for (bid, ws) in groups {
            let (main, name) = match locate(st, &ws[0].dataset, bid) {
                Place::Found(d, n) => (d, n),
                Place::Unknown => continue,
                Place::Gone => {
                    gone.push(bid);
                    continue;
                }
            };
            let dataset = main.name.clone();
            let ds = match st.branch_dataset(&main, &name) {
                Ok(ds) if ds.store.branch_id() == bid => ds,
                _ => continue,
            };
            let cursor = cursors
                .get(&bid)
                .copied()
                .unwrap_or_else(|| ws.iter().map(|w| w.since).min().unwrap_or(0));
            let f = self
                .by_branch
                .entry(bid)
                .or_insert_with(|| Follower::new(cursor));
            if f.bloated() {
                // names of hierarchy nodes and watches that are gone: start again from
                // the follower's cursor, reading the hierarchy there
                *f = f.rebuilt();
            }
            if f.version != version {
                f.sync(ws, version, cursor);
            }
            let before = f.cursor;
            let out = f.run(st, &ds, &main, &name, &bounds, self.hold);
            let known: BTreeSet<String> = f.watches.iter().map(|w| w.id.clone()).collect();
            let saved = st.watches.record(
                st,
                bid,
                out.cursor,
                out.found,
                &out.truncated,
                (&dataset, &name),
                &known,
            );
            if !saved {
                f.rewind(before);
            }
        }
        if !gone.is_empty() {
            st.watches.remove_where(st, |w| gone.contains(&w.branch_id));
            for g in gone {
                self.by_branch.remove(&g);
            }
        }
    }
}

/// Where a watch's branch is now.
pub enum Place {
    /// open, in this dataset under this branch name
    Found(Arc<crate::state::Dataset>, String),
    /// not known now: a dataset that could hold the branch is opening, failed to open,
    /// is being deleted or renamed, has its store swapped by a restore, or was left
    /// closed by a rename or restore whose recovery failed
    Unknown,
    /// no dataset of the catalog holds the branch
    Gone,
}

/// Find branch `bid`, last seen in dataset `dataset`. A dataset keeps its branches'
/// ids through a rename, so every dataset of the catalog is searched. The branch is
/// gone only when the server is past its startup, every declared dataset is open,
/// no deletion, rename or restore in place is under way or starts while the catalog
/// is read, and none holds the branch, so a deletion or a rename that is still
/// draining, a restore, and a dataset that has not opened or failed to, removes no
/// watch.
pub fn locate(st: &AppState, dataset: &str, bid: uuid::Uuid) -> Place {
    // a deletion, rename or restore that starts after the check below can take a
    // dataset out of the catalog while it is read, which the count tells
    let lives = st.lifecycle();
    // the catalog lists open datasets only: one that is still opening, held back by
    // startup, kept closed after a failed open, or closed by a swap or a rename,
    // including one whose recovery failed, may hold the branch
    let mut unsure = st.any_leaving()
        || st.phase() == crate::obs::Phase::Starting
        || !st.unavailable_datasets().is_empty()
        || !st.catalog.closed().is_empty();
    #[cfg(any(test, feature = "failpoints"))]
    if let Some(f) = st.watches.before_scan.lock().as_mut() {
        f();
    }
    let mut names: Vec<String> = st.catalog.list().into_iter().map(|i| i.name).collect();
    // the last known dataset first, which holds the branch unless it was renamed
    names.sort_by_key(|n| n != dataset);
    for name in names {
        let Some(d) = st.get(&name) else {
            unsure = true;
            continue;
        };
        match d.store.listed_branch_name(bid, &Default::default()) {
            Ok(Some(b)) => return Place::Found(d, b),
            Ok(None) => {}
            Err(_) => unsure = true,
        }
    }
    if unsure || st.lifecycle() != lives {
        Place::Unknown
    } else {
        Place::Gone
    }
}

/// What one run of a follower found.
pub struct Out {
    pub cursor: u64,
    pub found: Vec<(String, Match)>,
    pub truncated: BTreeMap<String, bool>,
    /// watch → the commits it may have matched through a kept classification that could
    /// not be read
    unsure: BTreeMap<usize, Unsure>,
}

/// Commits that one unverified match stands for.
struct Unsure {
    /// the last of them
    last: u64,
    /// who made all of them, `None` when they have several authors, so that the match is
    /// the watch owner's own only when every commit is
    author: Option<String>,
}

/// One watch as the follower reads it.
struct W {
    id: String,
    owner: Owner,
    graph: Option<String>,
    /// the entity's name
    entity: u32,
    scope: Scope,
    depth: Option<u32>,
    /// the watch matches only commits after this one
    since: u64,
}

/// The follower's own numbers for IRIs, which do not change with the store's
/// generations.
#[derive(Default)]
struct Names {
    iris: Vec<Arc<str>>,
    index: HashMap<Arc<str>, u32>,
}

impl Names {
    fn intern(&mut self, s: &str) -> u32 {
        if let Some(&n) = self.index.get(s) {
            return n;
        }
        let n = self.iris.len() as u32;
        let a: Arc<str> = s.into();
        self.iris.push(a.clone());
        self.index.insert(a, n);
        n
    }

    fn get(&self, s: &str) -> Option<u32> {
        self.index.get(s).copied()
    }

    fn iri(&self, n: u32) -> &str {
        &self.iris[n as usize]
    }
}

/// The asserted hierarchy of one watched graph, in names.
#[derive(Default)]
struct Hierarchy {
    /// child → parent → the hierarchy predicates that state the edge, by bit
    parents: HashMap<u32, BTreeMap<u32, u8>>,
    edges: usize,
    /// more than [`MAX_GRAPH_EDGES`] edges: none are kept and subtrees are not followed
    over: bool,
}

impl Hierarchy {
    fn add(&mut self, child: u32, parent: u32, by: u8) {
        if self.over {
            return;
        }
        let m = self
            .parents
            .entry(child)
            .or_default()
            .entry(parent)
            .or_default();
        if *m == 0 {
            self.edges += 1;
        }
        *m |= by;
        if self.edges > MAX_GRAPH_EDGES {
            self.parents.clear();
            self.edges = 0;
            self.over = true;
        }
    }

    fn remove(&mut self, child: u32, parent: u32, by: u8) {
        let Some(ps) = self.parents.get_mut(&child) else {
            return;
        };
        if let Some(m) = ps.get_mut(&parent) {
            *m &= !by;
            if *m == 0 {
                ps.remove(&parent);
                self.edges -= 1;
            }
        }
        if ps.is_empty() {
            self.parents.remove(&child);
        }
    }
}

/// The store ids of the current generation.
#[derive(Default)]
struct Binding {
    uid: Option<u64>,
    /// graph id → the graph's key
    graphs: HashMap<Id, Option<String>>,
    /// hierarchy predicate id → its bit and whether its subject is the child
    predicates: HashMap<Id, (u8, bool)>,
    /// store id → name, for the names that have one
    names: HashMap<Id, u32>,
    /// ids decoded once and found to be no name, at most [`UNKNOWN`]
    unknown: HashSet<Id>,
    /// a watched graph or a hierarchy predicate has no id yet
    missing: bool,
}

/// The most ids [`Binding::unknown`] keeps before it starts again.
const UNKNOWN: usize = 1 << 20;
/// The names a follower keeps beyond four times those it uses before it starts again.
const NAMES_FLOOR: usize = if cfg!(any(test, feature = "failpoints")) {
    64
} else {
    1 << 16
};

/// What the owners of some watches of one graph see of it, and those watches.
struct View {
    graph: Option<String>,
    sight: Sight,
    /// the hierarchy predicates the owners do not see in the graph, by bit
    hidden: u8,
    /// entity name → the watches whose entity it is
    entities: HashMap<u32, Vec<usize>>,
    /// the watches with a subtree, asserted or inferred
    subtrees: Vec<usize>,
    /// those with an inferred one whose owners may read the kept classification
    inferred: Vec<usize>,
}

impl View {
    /// Whether the owners do not see the graph's quads with the predicate `p`.
    fn hides(&self, snap: &Snapshot, p: Id) -> bool {
        let Some(rules) = &self.sight.rules else {
            return false;
        };
        match snap.term(p) {
            Some(oxrdf::Term::NamedNode(p)) => {
                rules.hides_quad(p.as_str(), graph_term(self.graph.as_deref()).as_ref())
            }
            _ => true,
        }
    }
}

/// The views of the watched graphs, decided for one page of commits after the page is
/// read, since a view that the change feed refuses by then may not see the page.
struct Views {
    list: Vec<View>,
    by_graph: HashMap<Option<String>, Vec<usize>>,
    /// each watch's view, `None` for an owner who can no longer follow the graph
    of: Vec<Option<usize>>,
    /// the hierarchy of the classification kept of a graph with an inferred subtree
    kept: HashMap<Option<String>, KeptHierarchy>,
    /// the graphs whose kept classification could not be read
    unread: BTreeSet<Option<String>>,
}

/// The dataset and branch a follower reads, to authorize the owners on.
struct On<'a> {
    st: &'a Arc<AppState>,
    main: &'a Dataset,
    branch: &'a str,
    /// the branch's own dataset object
    #[cfg_attr(not(feature = "ontology"), allow(dead_code))]
    ds: &'a Arc<Dataset>,
    /// how long to wait for a kept classification that cannot be read
    hold: Duration,
}

/// How a commit matched one watch.
#[derive(Default)]
struct Hit {
    /// the names that are the entity or below it in the asserted hierarchy
    names: BTreeSet<u32>,
    /// the names that are below it with the kept classification
    placed: BTreeSet<u32>,
    /// a walk stopped at a bound
    partial: bool,
}

/// watch → how it matched
type Hits = HashMap<usize, Hit>;

pub struct Follower {
    cursor: u64,
    version: u64,
    watches: Vec<W>,
    names: Names,
    /// graphs with a subtree watch
    graphs: BTreeMap<Option<String>, Hierarchy>,
    /// the graphs whose hierarchy must be read at the cursor
    load: BTreeSet<Option<String>>,
    binding: Binding,
    /// the store the subscription is on, by address, and the subscription
    sub: Option<(usize, DeltaSubscription)>,
    /// since when a kept classification could not be read
    unread: Option<Instant>,
}

impl Follower {
    pub fn new(cursor: u64) -> Follower {
        Follower {
            cursor,
            version: u64::MAX,
            watches: Vec::new(),
            names: Names::default(),
            graphs: BTreeMap::new(),
            load: BTreeSet::new(),
            binding: Binding::default(),
            sub: None,
            unread: None,
        }
    }

    /// A new follower at this one's cursor. A wait for a kept classification goes on
    /// with it, since a hierarchy past [`MAX_GRAPH_EDGES`] starts it again at each step.
    fn rebuilt(&self) -> Follower {
        Follower {
            unread: self.unread,
            ..Follower::new(self.cursor)
        }
    }

    /// Whether the follower keeps many more names than its hierarchies and watches use,
    /// which hierarchy nodes and watches that came and went leave behind.
    fn bloated(&self) -> bool {
        let used: usize = self
            .graphs
            .values()
            .map(|h| h.parents.len() + h.edges)
            .sum::<usize>()
            + self.watches.len();
        self.names.iris.len() > NAMES_FLOOR.max(4 * used)
    }

    /// The names the follower keeps (tests).
    #[cfg(all(any(test, feature = "failpoints"), feature = "auth"))]
    pub fn names(&self) -> usize {
        self.names.iris.len()
    }

    /// Read again from commit `cursor`, with the hierarchy read at it.
    fn rewind(&mut self, cursor: u64) {
        if cursor < self.cursor {
            self.cursor = cursor;
            self.load.extend(self.graphs.keys().cloned());
        }
    }

    /// Take the branch's current watches. `cursor` is the saved cursor, which a new
    /// watch can hold below the follower's own: the follower then reads from it again.
    pub fn sync(&mut self, ws: Vec<Watch>, version: u64, cursor: u64) {
        self.version = version;
        self.rewind(cursor);
        self.watches = ws
            .into_iter()
            .map(|w| W {
                id: w.id,
                owner: w.owner,
                graph: w.graph,
                entity: self.names.intern(&w.entity),
                scope: w.scope,
                depth: w.depth,
                since: w.since,
            })
            .collect();
        let wanted: BTreeSet<Option<String>> = self
            .watches
            .iter()
            .filter(|w| w.scope != Scope::Entity)
            .map(|w| w.graph.clone())
            .collect();
        self.graphs.retain(|g, _| wanted.contains(g));
        for g in wanted {
            if !self.graphs.contains_key(&g) {
                self.load.insert(g);
            }
        }
        self.binding.uid = None;
    }

    /// Read the hierarchy of the graphs in `load`, or of every graph with `all`, from
    /// `snap`.
    fn load_graphs(&mut self, snap: &Snapshot, all: bool) {
        let keys: Vec<Option<String>> = if all {
            self.graphs
                .keys()
                .cloned()
                .chain(self.load.iter().cloned())
                .collect()
        } else {
            self.load.iter().cloned().collect()
        };
        for g in keys {
            let h = read_hierarchy(snap, g.as_deref(), &mut self.names);
            self.graphs.insert(g, h);
        }
        self.load.clear();
        self.binding.uid = None;
    }

    /// Bind the names to the ids of `snap`'s generation.
    fn bind(&mut self, snap: &Snapshot) {
        let uid = snap.generation.uid;
        if self.binding.uid == Some(uid) {
            if self.binding.missing {
                self.bind_missing(snap);
            }
            return;
        }
        let mut b = Binding {
            uid: Some(uid),
            ..Default::default()
        };
        let mut keys: BTreeSet<Option<String>> =
            self.watches.iter().map(|w| w.graph.clone()).collect();
        keys.extend(self.graphs.keys().cloned());
        for g in keys {
            let id = match &g {
                None => Some(Id::DEFAULT_GRAPH),
                Some(iri) => snap.lookup_iri(iri),
            };
            if let Some(id) = id {
                b.graphs.insert(id, g);
            }
        }
        for (i, (p, child_is_subject)) in HIERARCHY.into_iter().enumerate() {
            if let Some(id) = snap.lookup_iri(p) {
                b.predicates.insert(id, (1u8 << i, child_is_subject));
            }
        }
        for (n, iri) in self.names.iris.iter().enumerate() {
            if let Some(id) = snap.lookup_iri(iri) {
                b.names.insert(id, n as u32);
            }
        }
        self.binding = b;
        self.binding.missing =
            self.missing_keys().next().is_some() || self.binding.predicates.len() < HIERARCHY.len();
    }

    /// The graph keys without an id.
    fn missing_keys(&self) -> impl Iterator<Item = Option<String>> + '_ {
        let bound: BTreeSet<&Option<String>> = self.binding.graphs.values().collect();
        self.watches
            .iter()
            .map(|w| w.graph.clone())
            .chain(self.graphs.keys().cloned())
            .filter(move |g| !bound.contains(g))
    }

    /// Look up the graphs and hierarchy predicates that had no id, which a commit in
    /// the same generation can add.
    fn bind_missing(&mut self, snap: &Snapshot) {
        let keys: BTreeSet<Option<String>> = self.missing_keys().collect();
        for g in keys {
            let id = match &g {
                None => Some(Id::DEFAULT_GRAPH),
                Some(iri) => snap.lookup_iri(iri),
            };
            if let Some(id) = id {
                self.binding.unknown.remove(&id);
                self.binding.graphs.insert(id, g);
            }
        }
        for (i, (p, child_is_subject)) in HIERARCHY.into_iter().enumerate() {
            if let Some(id) = snap.lookup_iri(p) {
                let by = (1u8 << i, child_is_subject);
                self.binding.predicates.insert(id, by);
            }
        }
        self.binding.missing =
            self.missing_keys().next().is_some() || self.binding.predicates.len() < HIERARCHY.len();
    }

    /// The name of the IRI with store id `id`, if it is one.
    fn name_of(&mut self, snap: &Snapshot, id: Id) -> Option<u32> {
        if let Some(&n) = self.binding.names.get(&id) {
            return Some(n);
        }
        if self.binding.unknown.contains(&id) {
            return None;
        }
        let n = match snap.term(id) {
            Some(oxrdf::Term::NamedNode(iri)) => self.names.get(iri.as_str()),
            _ => None,
        };
        match n {
            Some(n) => {
                self.binding.names.insert(id, n);
            }
            None => {
                if self.binding.unknown.len() >= UNKNOWN {
                    self.binding.unknown.clear();
                }
                self.binding.unknown.insert(id);
            }
        }
        n
    }

    /// Name the IRI with store id `id`, interning it.
    fn intern_id(&mut self, snap: &Snapshot, id: Id) -> Option<u32> {
        if let Some(&n) = self.binding.names.get(&id) {
            return Some(n);
        }
        let Some(oxrdf::Term::NamedNode(iri)) = snap.term(id) else {
            return None;
        };
        let n = self.names.intern(iri.as_str());
        self.binding.unknown.remove(&id);
        self.binding.names.insert(id, n);
        Some(n)
    }

    /// What the owners of the watches see of their graphs now.
    fn views(&self, on: &On) -> Views {
        let mut views = Views {
            list: Vec::new(),
            by_graph: HashMap::new(),
            of: Vec::with_capacity(self.watches.len()),
            kept: HashMap::new(),
            unread: BTreeSet::new(),
        };
        // decided once per owner and graph
        let mut known: HashMap<(String, Option<&str>), Option<usize>> = HashMap::new();
        for (i, w) in self.watches.iter().enumerate() {
            let graph = w.graph.as_deref();
            let v = *known.entry((w.owner.key(), graph)).or_insert_with(|| {
                let sight = owner_sight(on.st, &w.owner, on.main, on.branch, graph)?;
                let same = views.by_graph.entry(w.graph.clone()).or_default();
                if let Some(&v) = same.iter().find(|&&v| {
                    let s = &views.list[v].sight;
                    s.view == sight.view && s.everything == sight.everything
                }) {
                    return Some(v);
                }
                let term = graph_term(graph);
                let hidden = HIERARCHY
                    .iter()
                    .enumerate()
                    .filter(|(_, (p, _))| {
                        let r = sight.rules.as_ref();
                        r.is_some_and(|r| r.hides_quad(p, term.as_ref()))
                    })
                    .fold(0u8, |m, (i, _)| m | 1u8 << i);
                same.push(views.list.len());
                views.list.push(View {
                    graph: w.graph.clone(),
                    sight,
                    hidden,
                    entities: HashMap::new(),
                    subtrees: Vec::new(),
                    inferred: Vec::new(),
                });
                Some(views.list.len() - 1)
            });
            if let Some(v) = v {
                let view = &mut views.list[v];
                view.entities.entry(w.entity).or_default().push(i);
                if w.scope != Scope::Entity {
                    view.subtrees.push(i);
                }
                if w.scope == Scope::Inferred && view.sight.everything {
                    view.inferred.push(i);
                }
            }
            views.of.push(v);
        }
        views
    }

    /// The [`views`](Self::views) of one page with the kept classifications its inferred
    /// watches follow. `None` while one of them cannot be read and the branch still
    /// waits for it.
    fn page_views(&mut self, on: &On) -> Option<Views> {
        let mut views = self.views(on);
        let graphs: BTreeSet<Option<String>> = views
            .list
            .iter()
            .filter(|v| !v.inferred.is_empty())
            .map(|v| v.graph.clone())
            .collect();
        let started = Instant::now();
        let mut failed = None;
        for g in graphs {
            match kept_hierarchy(on, g.as_deref(), started) {
                Ok(Some(k)) => {
                    views.kept.insert(g, k);
                }
                Ok(None) => {}
                Err(e) => {
                    views.unread.insert(g);
                    failed = Some(e);
                }
            }
        }
        let Some(e) = failed else {
            self.unread = None;
            return Some(views);
        };
        let since = *self.unread.get_or_insert_with(|| {
            tracing::warn!(target: "sparkles::watches", "a classification kept of {}@{} cannot be read, so its watches wait up to {:?} for it: {e}", on.main.name, on.branch, on.hold);
            started
        });
        (since.elapsed() >= on.hold).then_some(views)
    }

    /// Read the branch's new commits.
    fn run(
        &mut self,
        st: &Arc<AppState>,
        ds: &Arc<Dataset>,
        main: &Dataset,
        branch: &str,
        bounds: &WatchSettings,
        hold: Duration,
    ) -> Out {
        let store: &Store = &ds.store;
        let on = On {
            st,
            main,
            branch,
            ds,
            hold,
        };
        let dataset = main.name.as_str();
        let fresh = self
            .sub
            .as_ref()
            .is_none_or(|(s, _)| *s != std::ptr::from_ref(store) as usize);
        if fresh {
            self.sub = Some((std::ptr::from_ref(store) as usize, store.subscribe_deltas()));
            if !self.graphs.is_empty() {
                self.load.extend(self.graphs.keys().cloned());
            }
        }
        let mut out = Out {
            cursor: self.cursor,
            found: Vec::new(),
            truncated: BTreeMap::new(),
            unsure: BTreeMap::new(),
        };
        let live = store.snapshot();
        if !self.load.is_empty() {
            if live.commit == self.cursor {
                self.load_graphs(&live, false);
            } else {
                match store.snapshot_at(&At::Commit(self.cursor), &HistoryOptions::default()) {
                    Ok((snap, _)) => self.load_graphs(&snap, false),
                    Err(e) => {
                        // the hierarchy can be read only at the head: the commits up
                        // to it are unverified, and matching goes on from there
                        tracing::warn!(target: "sparkles::watches", "the state at commit {} of {dataset}@{branch} is not readable, so its watches get an unverified match up to the head: {e}", self.cursor);
                        self.unverified(store, live.commit, &self.views(&on), &mut out);
                        self.load_graphs(&live, true);
                        self.cursor = live.commit;
                    }
                }
            }
        }
        'pages: for _ in 0..PAGES {
            if self.cursor >= store.snapshot().commit {
                break;
            }
            let o = ChangesOptions {
                max_commits: PAGE,
                ..Default::default()
            };
            let page = match store.commit_deltas(self.cursor, &o) {
                Ok(p) => p,
                Err(e) => {
                    // the changes are gone: every watch may have changed
                    let head = store.snapshot();
                    tracing::warn!(target: "sparkles::watches", "the changes after commit {} of {dataset}@{branch} are not readable, so its watches get an unverified match: {e}", self.cursor);
                    self.unverified(store, head.commit, &self.views(&on), &mut out);
                    self.load_graphs(&head, true);
                    self.cursor = head.commit;
                    break;
                }
            };
            if page.commits.is_empty() {
                break;
            }
            self.bind(&page.snapshot);
            let mut views: Option<Views> = None;
            for c in &page.commits {
                if !c.complete {
                    // the changes of `c` are unknown, and the hierarchy can be read
                    // again only at the page's head: everything up to it is unverified
                    let at = page.snapshot.commit.max(c.seq);
                    let views = self.views(&on);
                    self.unverified(store, c.seq, &views, &mut out);
                    if at > c.seq {
                        self.unverified(store, at, &views, &mut out);
                    }
                    self.load_graphs(&page.snapshot, true);
                    self.bind(&page.snapshot);
                    self.cursor = at;
                    continue 'pages;
                }
                if !self.commit(store, &page.snapshot, c, bounds, &on, &mut views, &mut out) {
                    break 'pages;
                }
                self.cursor = c.seq;
            }
        }
        for (i, Unsure { last, author }) in std::mem::take(&mut out.unsure) {
            let (time, _) = meta(store, last);
            // the owner of an inferred watch hides nothing
            let m = unverified_match(&self.watches[i], last, time, author, None);
            out.found.push((self.watches[i].id.clone(), m));
        }
        for w in &self.watches {
            let over =
                w.scope != Scope::Entity && self.graphs.get(&w.graph).is_some_and(|h| h.over);
            out.truncated.insert(w.id.clone(), over);
        }
        out.cursor = self.cursor;
        out
    }

    /// Commit `seq` may have changed every watch: record an unverified match.
    fn unverified(&self, store: &Store, seq: u64, views: &Views, out: &mut Out) {
        let (time, author) = meta(store, seq);
        for (w, v) in self.watches.iter().zip(&views.of) {
            let Some(v) = *v else { continue };
            let view = views.list[v].sight.view.clone();
            let m = unverified_match(w, seq, time.clone(), author.clone(), view);
            out.found.push((w.id.clone(), m));
        }
    }

    /// Match one commit whose changes are listed. `views` are those of its page, decided
    /// at the page's first commit that changes a watched graph. `false` when the commit
    /// waits for a kept classification, and nothing of it was read then.
    #[allow(clippy::too_many_arguments)]
    fn commit(
        &mut self,
        store: &Store,
        snap: &Snapshot,
        c: &CommitDelta,
        bounds: &WatchSettings,
        on: &On,
        views: &mut Option<Views>,
        out: &mut Out,
    ) -> bool {
        let changes: Vec<([Id; 4], bool)> = c
            .removed
            .iter()
            .map(|q| (*q, false))
            .chain(c.added.iter().map(|q| (*q, true)))
            .filter(|(q, _)| self.binding.graphs.contains_key(&q[3]))
            .collect();
        if changes.is_empty() {
            return true;
        }
        if views.is_none() {
            *views = self.page_views(on);
        }
        let Some(views) = views.as_ref() else {
            return false;
        };
        // the hierarchy changes, whose IRIs are named first so that a new child counts
        let mut edges: Vec<(Option<String>, u32, u32, u8, bool)> = Vec::new();
        for (q, add) in &changes {
            let g = &self.binding.graphs[&q[3]];
            if !self.graphs.contains_key(g) {
                continue;
            }
            let Some(&(by, child_is_subject)) = self.binding.predicates.get(&q[1]) else {
                continue;
            };
            let (c, p) = if child_is_subject {
                (q[0], q[2])
            } else {
                (q[2], q[0])
            };
            let g = g.clone();
            if let (Some(c), Some(p)) = (self.intern_id(snap, c), self.intern_id(snap, p)) {
                edges.push((g, c, p, by, *add));
            }
        }
        // the names that the changes each view shows mention
        let mut named: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); views.list.len()];
        let mut hides: HashMap<(usize, Id), bool> = HashMap::new();
        // (graph, term) looked up in the classification kept of the graph
        let mut looked: HashSet<(Id, Id)> = HashSet::new();
        for (q, _) in &changes {
            let g = &self.binding.graphs[&q[3]];
            let Some(vs) = views.by_graph.get(g) else {
                continue;
            };
            let kept = views.kept.get(g);
            let mut ns: [Option<u32>; 3] = [None; 3];
            for (n, &t) in ns.iter_mut().zip(&q[..3]) {
                if snap.term_kind(t) != TermKind::Iri {
                    continue;
                }
                *n = self.name_of(snap, t);
                // a class can be in the classification and in no asserted edge
                if let Some(k) = kept
                    && n.is_none()
                    && looked.insert((q[3], t))
                    && let Some(oxrdf::Term::NamedNode(iri)) = snap.term(t)
                    && k.groups(iri.as_str()).next().is_some()
                {
                    *n = self.intern_id(snap, t);
                }
            }
            for &v in vs {
                let hidden = *hides
                    .entry((v, q[1]))
                    .or_insert_with(|| views.list[v].hides(snap, q[1]));
                if !hidden {
                    named[v].extend(ns.iter().flatten());
                }
            }
        }
        let mut hits = Hits::new();
        self.probe(views, &named, bounds, &mut hits);
        if !edges.is_empty() {
            for (g, c, p, by, add) in &edges {
                if let Some(h) = self.graphs.get_mut(g) {
                    if *add {
                        h.add(*c, *p, *by);
                    } else {
                        h.remove(*c, *p, *by);
                    }
                }
            }
            self.probe(views, &named, bounds, &mut hits);
        }
        // the inferred watches that this commit is not checked against in full
        let mut unchecked: BTreeSet<usize> = BTreeSet::new();
        for view in &views.list {
            if !views.unread.contains(&view.graph)
                || !changes
                    .iter()
                    .any(|(q, _)| self.binding.graphs[&q[3]] == view.graph)
            {
                continue;
            }
            // a commit from before a watch was made is no part of what it missed
            let of = view.inferred.iter().copied();
            unchecked.extend(of.filter(|&i| c.seq > self.watches[i].since));
        }
        if hits.is_empty() && unchecked.is_empty() {
            return true;
        }
        let (time, author) = meta(store, c.seq);
        for &i in unchecked.iter().filter(|i| !hits.contains_key(i)) {
            let u = out.unsure.entry(i).or_insert_with(|| Unsure {
                last: c.seq,
                author: author.clone(),
            });
            u.last = c.seq;
            if u.author != author {
                u.author = None;
            }
        }
        let mut hits: Vec<_> = hits.into_iter().collect();
        hits.sort_by_key(|(i, _)| *i);
        for (i, hit) in hits {
            let w = &self.watches[i];
            let Some(v) = views.of[i] else { continue };
            let inferred = !hit.placed.is_subset(&hit.names);
            let partial = hit.partial;
            let mut ns = hit.names;
            ns.extend(hit.placed);
            let count = ns.len();
            let summary = count > bounds.large_commit as usize;
            let mut members: Vec<String> = if summary {
                Vec::new()
            } else {
                ns.iter().map(|&n| self.names.iri(n).to_string()).collect()
            };
            members.sort();
            members.truncate(MATCH_MEMBERS);
            out.found.push((
                w.id.clone(),
                Match {
                    commit: c.seq,
                    time: time.clone(),
                    own: author.as_deref() == Some(w.owner.key().as_str()),
                    author: author.clone(),
                    members,
                    count,
                    summary,
                    partial,
                    // the classification may place more of the commit's names below it
                    exact: !unchecked.contains(&i),
                    inferred,
                    view: views.list[v].sight.view.clone(),
                },
            ));
        }
        true
    }

    /// Match the names `named` in each view against its watches, in the hierarchy the
    /// view shows as it is now.
    fn probe(
        &self,
        views: &Views,
        named: &[BTreeSet<u32>],
        bounds: &WatchSettings,
        hits: &mut Hits,
    ) {
        for (view, ns) in views.list.iter().zip(named) {
            let entities = &view.entities;
            let h = self.graphs.get(&view.graph).filter(|h| !h.over);
            for &n in ns {
                // distance 0: the entity itself, for every scope
                if let Some(ws) = entities.get(&n) {
                    for &i in ws {
                        hits.entry(i).or_default().names.insert(n);
                    }
                }
                if view.subtrees.is_empty() {
                    continue;
                }
                let max = bounds.max_ancestors as usize;
                if let Some(k) = views.kept.get(&view.graph)
                    && !view.inferred.is_empty()
                {
                    let mut climb = Climb::new(&self.names, h, k, max);
                    let stopped = climb.run(self.names.iri(n), |anc, depth| {
                        let ws = self.names.get(anc).and_then(|a| entities.get(&a));
                        for &i in ws.into_iter().flatten() {
                            let w = &self.watches[i];
                            if w.scope == Scope::Inferred && w.depth.is_none_or(|d| depth <= d) {
                                hits.entry(i).or_default().placed.insert(n);
                            }
                        }
                    });
                    if stopped {
                        for i in &view.inferred {
                            if let Some(e) = hits.get_mut(i) {
                                e.partial = true;
                            }
                        }
                    }
                }
                let Some(h) = h else { continue };
                let stopped = walk(n, h, view.hidden, max, |anc, depth| {
                    if let Some(ws) = entities.get(&anc) {
                        for &i in ws {
                            let w = &self.watches[i];
                            if w.scope != Scope::Entity && w.depth.is_none_or(|d| depth <= d) {
                                hits.entry(i).or_default().names.insert(n);
                            }
                        }
                    }
                });
                if stopped {
                    // the walk did not see every ancestor: any subtree watch here may
                    // have missed this IRI
                    for &i in &view.subtrees {
                        if let Some(e) = hits.get_mut(&i) {
                            e.partial = true;
                        }
                    }
                }
            }
        }
    }
}

/// Visit the ancestors of `start` breadth first with their distance, at most `max` of
/// them and `8 × max` edges; a cycle is visited once. An edge that only the predicates
/// `hidden` state is not there. `true` when a bound stopped it.
fn walk(start: u32, h: &Hierarchy, hidden: u8, max: usize, mut f: impl FnMut(u32, u32)) -> bool {
    let mut seen: HashSet<u32> = HashSet::new();
    seen.insert(start);
    let mut queue: VecDeque<(u32, u32)> = VecDeque::new();
    queue.push_back((start, 0));
    let (mut visited, mut examined) = (0usize, 0usize);
    let max_edges = max.saturating_mul(8);
    while let Some((n, d)) = queue.pop_front() {
        let Some(ps) = h.parents.get(&n) else {
            continue;
        };
        for (&p, &by) in ps {
            if by & !hidden == 0 {
                continue;
            }
            examined += 1;
            if examined > max_edges {
                return true;
            }
            if !seen.insert(p) {
                continue;
            }
            visited += 1;
            if visited > max {
                return true;
            }
            f(p, d + 1);
            queue.push_back((p, d + 1));
        }
    }
    false
}

/// Where a [`Climb`] is.
enum Step<'a> {
    Iri(&'a str),
    Group(HierarchyGroup),
}

/// A walk up the asserted hierarchy `h` joined with the classification `kept`. An
/// asserted edge and a direct edge between two groups of the classification are one
/// level each, and the names of one group are at the same level.
struct Climb<'a> {
    names: &'a Names,
    h: Option<&'a Hierarchy>,
    kept: &'a KeptHierarchy,
    max: usize,
    iris: HashSet<&'a str>,
    groups: HashSet<HierarchyGroup>,
    /// Steps that stay at a level go to the front and those that leave it to the back,
    /// so the queue is in the order of the levels.
    queue: VecDeque<(Step<'a>, u32)>,
    /// the steps that may still be taken or queued
    left: usize,
}

impl<'a> Climb<'a> {
    /// A walk with the bounds of [`walk`]: at most `max` ancestors and `8 × max` steps,
    /// where an edge, a group of a name and a name of a group are a step each.
    fn new(
        names: &'a Names,
        h: Option<&'a Hierarchy>,
        kept: &'a KeptHierarchy,
        max: usize,
    ) -> Climb<'a> {
        Climb {
            names,
            h,
            kept,
            max,
            iris: HashSet::new(),
            groups: HashSet::new(),
            queue: VecDeque::new(),
            left: max.saturating_mul(8),
        }
    }

    /// Queue `step` at `level`, which is the current one with `near`. `false` when no
    /// step is left, and the queue does not grow then.
    fn push(&mut self, step: Step<'a>, level: u32, near: bool) -> bool {
        if self.left == 0 {
            return false;
        }
        self.left -= 1;
        let seen = match &step {
            Step::Iri(iri) => self.iris.contains(iri),
            Step::Group(g) => self.groups.contains(g),
        };
        if seen {
            return true;
        }
        if near {
            self.queue.push_front((step, level));
        } else {
            self.queue.push_back((step, level));
        }
        true
    }

    /// Visit the ancestors of `start` with their distance, nearest first. `true` when a
    /// bound stopped it.
    fn run(&mut self, start: &'a str, mut f: impl FnMut(&'a str, u32)) -> bool {
        let (names, h, kept) = (self.names, self.h, self.kept);
        self.queue.push_back((Step::Iri(start), 0));
        let mut visited = 0usize;
        while let Some((at, d)) = self.queue.pop_front() {
            match at {
                Step::Iri(iri) => {
                    if !self.iris.insert(iri) {
                        continue;
                    }
                    if iri != start {
                        visited += 1;
                        if visited > self.max {
                            return true;
                        }
                        f(iri, d);
                    }
                    let above = h.and_then(|h| h.parents.get(&names.get(iri)?));
                    for &p in above.into_iter().flat_map(BTreeMap::keys) {
                        if !self.push(Step::Iri(names.iri(p)), d + 1, false) {
                            return true;
                        }
                    }
                    for g in kept.groups(iri) {
                        if !self.push(Step::Group(g), d, true) {
                            return true;
                        }
                    }
                }
                Step::Group(g) => {
                    if !self.groups.insert(g) {
                        continue;
                    }
                    for p in kept.parents(g) {
                        if !self.push(Step::Group(p), d + 1, false) {
                            return true;
                        }
                    }
                    for m in kept.members(g) {
                        if !self.push(Step::Iri(m), d, true) {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }
}

/// A match of `w` that says commit `seq` may have changed it.
fn unverified_match(
    w: &W,
    seq: u64,
    time: String,
    author: Option<String>,
    view: Option<String>,
) -> Match {
    Match {
        commit: seq,
        time,
        own: author.as_deref() == Some(w.owner.key().as_str()),
        author,
        members: Vec::new(),
        count: 0,
        summary: false,
        partial: false,
        exact: false,
        inferred: false,
        view,
    }
}

/// The hierarchy of the classification kept of `graph`, if there is one, read until
/// [`KEPT_READ`] after `started`. An error says that one may be kept and was not read.
#[cfg(feature = "ontology")]
fn kept_hierarchy(
    on: &On,
    graph: Option<&str>,
    started: Instant,
) -> sparkles::Result<Option<KeptHierarchy>> {
    let targets = match on.st.watches.import_targets.get() {
        Some(f) => f(on.st, on.ds),
        None => Default::default(),
    };
    let opts = crate::jobs::classify::background_read_options(on.st, on.ds, started + KEPT_READ);
    on.ds
        .dataset
        .ontology()
        .kept_hierarchy(graph, &targets, &opts)
}

#[cfg(not(feature = "ontology"))]
fn kept_hierarchy(_: &On, _: Option<&str>, _: Instant) -> sparkles::Result<Option<KeptHierarchy>> {
    Ok(None)
}

#[cfg(not(feature = "ontology"))]
use no_ontology::{HierarchyGroup, KeptHierarchy};

/// A build without the ontology routes keeps no classification.
#[cfg(not(feature = "ontology"))]
mod no_ontology {
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub enum HierarchyGroup {}
    pub enum KeptHierarchy {}

    impl KeptHierarchy {
        pub fn groups(&self, _: &str) -> std::iter::Empty<HierarchyGroup> {
            match *self {}
        }

        pub fn members(&self, _: HierarchyGroup) -> std::iter::Empty<&str> {
            match *self {}
        }

        pub fn parents(&self, _: HierarchyGroup) -> std::iter::Empty<HierarchyGroup> {
            match *self {}
        }
    }
}

/// The hierarchy of graph `g` (the default graph for `None`) in `snap`.
fn read_hierarchy(snap: &Snapshot, g: Option<&str>, names: &mut Names) -> Hierarchy {
    let mut h = Hierarchy::default();
    let gid = match g {
        None => Some(Id::DEFAULT_GRAPH),
        Some(iri) => snap.lookup_iri(iri),
    };
    let Some(gid) = gid else { return h };
    for (i, (p, child_is_subject)) in HIERARCHY.into_iter().enumerate() {
        let Some(pid) = snap.lookup_iri(p) else {
            continue;
        };
        let mut each = |q: [Id; 4]| {
            if q[3] != gid || h.over {
                return;
            }
            let (Some(oxrdf::Term::NamedNode(s)), Some(oxrdf::Term::NamedNode(o))) =
                (snap.term(q[0]), snap.term(q[2]))
            else {
                return;
            };
            let (c, pa) = if child_is_subject { (s, o) } else { (o, s) };
            let (c, pa) = (names.intern(c.as_str()), names.intern(pa.as_str()));
            h.add(c, pa, 1u8 << i);
        };
        let r = snap.scan(Perm::Pos, &[pid.0], |c| {
            match c {
                Chunk::Block(b, s, e) => {
                    for i in s..e {
                        each(Perm::Pos.to_quad(&b.key(i)));
                    }
                }
                Chunk::Row(k) => each(Perm::Pos.to_quad(&k)),
            }
            Ok(true)
        });
        if let Err(e) = r {
            tracing::warn!(target: "sparkles::watches", "cannot read the hierarchy of a watched graph: {e}");
        }
    }
    h
}

/// A commit's time and author from the change log.
fn meta(store: &Store, seq: u64) -> (String, Option<String>) {
    match store.commit_record(seq) {
        Some(c) => (
            chrono::DateTime::from_timestamp_millis(c.timestamp_ms)
                .map(now_text)
                .unwrap_or_else(|| now_text(chrono::Utc::now())),
            c.author.map(|a| a.to_string()),
        ),
        None => (now_text(chrono::Utc::now()), None),
    }
}

/// What `owner` sees of `graph` of dataset `main` on `branch` under the current policy,
/// `None` when it cannot follow the graph's changes.
pub fn owner_sight(
    st: &AppState,
    owner: &Owner,
    main: &Dataset,
    branch: &str,
    graph: Option<&str>,
) -> Option<Sight> {
    let p = owner_principal(st, owner)?;
    super::http::sight(&p, main, branch, graph).ok()
}

/// The principal `owner` acts as now, `None` when it no longer exists or is not
/// admitted, or when auth was turned on or off since the watch was made.
pub(crate) fn owner_principal(st: &AppState, owner: &Owner) -> Option<crate::auth::Principal> {
    let Some(_auth) = st.auth.as_ref() else {
        return (owner.kind == Kind::Local).then(crate::auth::Principal::local);
    };
    if owner.kind == Kind::Local {
        return None;
    }
    #[cfg(feature = "auth")]
    {
        use crate::auth::{Access, Principal, PrincipalInfo, Scheme};
        // the groups its provider or proxy last asserted, saved on the watch or not
        let who = st.watches.vouched_owner(owner).identity();
        let grants = _auth.policy().identity_grants(&who)?;
        Some(
            Principal::new(owner.kind, &owner.name, Scheme::Session, Access::of(grants)).with_info(
                PrincipalInfo {
                    owner: Some(who),
                    ..Default::default()
                },
            ),
        )
    }
    #[cfg(not(feature = "auth"))]
    None
}

#[cfg(all(test, feature = "ontology"))]
mod tests {
    use super::*;
    use sparkles::handles::ontology::classify::ClassifyRequest;
    use sparkles::handles::ontology::{ImportTargets, OntologyRequest};
    use sparkles::sparql::QueryOptions;

    /// The kept hierarchy of the classes that `body` states.
    fn kept(body: &str) -> KeptHierarchy {
        let ds = sparkles::Dataset::memory();
        ds.update(&format!(
            "PREFIX owl: <http://www.w3.org/2002/07/owl#>
             PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             INSERT DATA {{ <urn:X> a owl:Class . {body} }}"
        ))
        .unwrap();
        let (o, c) = (OntologyRequest::default(), ClassifyRequest::default());
        let opts = QueryOptions::default();
        ds.ontology().classify(&o, &c, &opts).unwrap();
        ds.ontology()
            .kept_hierarchy(None, &ImportTargets::default(), &opts)
            .unwrap()
            .unwrap()
    }

    /// Climb from `urn:X`: whether a bound stopped it, the names visited, and the room
    /// the queue took, which a `VecDeque` never gives back.
    fn climbed(
        names: &Names,
        h: &Hierarchy,
        k: &KeptHierarchy,
        max: usize,
    ) -> (bool, usize, usize) {
        let mut c = Climb::new(names, Some(h), k, max);
        let mut visited = 0;
        let stopped = c.run("urn:X", |_, _| visited += 1);
        (stopped, visited, c.queue.capacity())
    }

    #[test]
    fn a_climb_queues_no_more_than_its_bound() {
        const FAN: usize = 200;
        let each = |f: &dyn Fn(usize) -> String| (0..FAN).map(f).collect::<String>();
        let mut names = Names::default();
        let mut asserted = Hierarchy::default();
        let x = names.intern("urn:X");
        for i in 0..FAN {
            let p = names.intern(&format!("urn:P{i}"));
            asserted.add(x, p, 1);
        }
        let none = Hierarchy::default();
        let parents =
            each(&|i| format!("<urn:P{i}> a owl:Class . <urn:X> rdfs:subClassOf <urn:P{i}> . "));
        let equals = each(&|i| format!("<urn:P{i}> a owl:Class ; owl:equivalentClass <urn:X> . "));
        for (what, h, k) in [
            ("asserted parents", &asserted, kept("")),
            ("classified parents", &none, kept(&parents)),
            ("equivalent names", &none, kept(&equals)),
        ] {
            let (stopped, visited, room) = climbed(&names, h, &k, 1);
            assert!(stopped, "{what}");
            assert!(visited <= 1, "{what}: {visited}");
            // eight steps, however the queue rounds its room up
            assert!(room <= 16, "{what}: room for {room}");
            // a bound above the fan-out visits every name
            let (stopped, visited, _) = climbed(&names, h, &k, 10 * FAN);
            assert!(!stopped, "{what}");
            assert!(visited >= FAN, "{what}: {visited}");
        }
    }
}
