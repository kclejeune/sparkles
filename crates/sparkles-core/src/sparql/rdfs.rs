//! RDFS on read: queries answered over the RDFS closure of each graph with respect to a
//! fixed schema, computed at query time instead of materialized (Jena's
//! `DatasetGraphRDFS`, Fuseki's `--rdfs FILE` and the `ja:DatasetRDFS` assembler).
//!
//! The semantics are those of Jena's `MatchRDFS`. The schema alone defines the
//! vocabulary: `rdfs:subClassOf` and `rdfs:subPropertyOf` are closed transitively over
//! it, and `rdfs:domain` and `rdfs:range` apply to the property that declares them (a
//! subproperty does not inherit them). Data triples with these predicates are matched
//! as plain triples, and the schema's own triples are not added to the data. Jena
//! answers a triple pattern by its shape (which positions are constants), and so does
//! this module:
//!
//! | pattern | answers |
//! |---|---|
//! | `s P o`, `P` not one of the three below | stored `s P o`, and `s Q o` for each subproperty `Q` of `P` |
//! | `s rdfs:subClassOf o`, `s rdfs:subPropertyOf o` | stored triples |
//! | `s rdf:type o`, `s` or `o` a constant | stored types, domains of the properties of `s`, ranges of the properties pointing at `s` (literals included), and their superclasses |
//! | `?s rdf:type ?o` | the same, without range types for literals, plus `s Q o` for a `Q` below `rdf:type` (when the schema has a class hierarchy) |
//! | `s ?p o`, `s` a constant | the triples of `s` and what one rule step derives from them, superproperties only when the schema has a class hierarchy |
//! | `?s ?p o`, `o` a constant | stored triples of `o`, its instances as for `rdf:type`, and the superproperties of every predicate |
//! | `?s ?p ?o` | everything above |
//!
//! A schema with no `rdfs:subClassOf`, `rdfs:domain` or `rdfs:range` triple answers type
//! patterns from stored triples alone, as Jena's does.
//!
//! [`rewrite`] turns the query algebra into one over stored triples: each triple pattern
//! whose answers can change becomes a union of patterns with the schema's terms as
//! constants, under `DISTINCT` on the pattern's variables (an RDF graph is a set; Jena
//! may repeat a derived triple). Patterns that cannot change stay in their basic graph
//! pattern. The rewrite is graph-agnostic, so it applies in every graph the pattern is
//! matched in, and each graph is closed on its own, as in Jena, where every graph of the
//! dataset is wrapped with the schema.
//!
//! A property registered as a property function (see [`super::extensions`]) is a call,
//! not stored data. The rewrite leaves a triple pattern that names one as the query
//! wrote it and never adds one as a branch, as a subproperty, as the property of a
//! domain or range, or as the predicate of a superproperty pair. A schema that mentions
//! a registered property therefore changes no answer through it and calls nothing the
//! query does not call.

mod explain;
pub use explain::{AssertedResolver, SchemaLeaves, WorkspaceResolver};

use super::cache::{Atom, Footprint, Graphs, Pin};
use super::checked_layout::Layout;
use super::ctx::{Charge, Ctx};
use crate::error::Result;
use crate::id::Id;
use crate::index::Perm;
use crate::store::Snapshot;
use oxrdf::vocab::{rdf, rdfs};
use oxrdf::{NamedNode, NamedNodeRef, Term, Triple, Variable};
use parking_lot::Mutex;
use spargebra::algebra::{
    AggregateExpression, Expression, Function, GraphPattern, OrderExpression,
    PropertyPathExpression,
};
use spargebra::term::{GroundTerm, NamedNodePattern, TermPattern, TriplePattern};
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

type Set = BTreeSet<NamedNode>;
type Map = BTreeMap<NamedNode, Set>;

/// The vocabulary of an RDFS schema, as RDFS on read uses it (Jena's `SetupRDFS`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RdfsSchema {
    /// class → its strict superclasses (itself only through a cycle)
    sup_class: Map,
    /// class → its strict subclasses
    sub_class: Map,
    sup_prop: Map,
    sub_prop: Map,
    /// property → the classes of its `rdfs:domain` triples
    domain: Map,
    range: Map,
    /// schema triples with one of the four predicates that were read
    pub triples: usize,
    /// such triples left out because a term is not an IRI (a blank node class cannot be
    /// a constant of the rewritten query)
    pub skipped: usize,
}

impl RdfsSchema {
    /// The schema of these triples: their `rdfs:subClassOf`, `rdfs:subPropertyOf`,
    /// `rdfs:domain` and `rdfs:range` statements between IRIs.
    pub fn from_triples<'a>(triples: impl IntoIterator<Item = &'a Triple>) -> RdfsSchema {
        Self::from_triples_controlled(triples, &mut || Ok(())).expect("unlimited schema build")
    }

    /// Build a schema while checking the caller's cancellation and deadline controls.
    pub fn from_triples_controlled<'a>(
        triples: impl IntoIterator<Item = &'a Triple>,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<RdfsSchema> {
        check()?;
        let mut s = RdfsSchema::default();
        let (mut sc, mut sp) = (Map::new(), Map::new());
        for t in triples {
            check()?;
            let p = t.predicate.as_ref();
            let edges = if p == rdfs::SUB_CLASS_OF {
                &mut sc
            } else if p == rdfs::SUB_PROPERTY_OF {
                &mut sp
            } else if p == rdfs::DOMAIN {
                &mut s.domain
            } else if p == rdfs::RANGE {
                &mut s.range
            } else {
                continue;
            };
            let (oxrdf::NamedOrBlankNode::NamedNode(a), Term::NamedNode(b)) =
                (&t.subject, &t.object)
            else {
                s.skipped += 1;
                continue;
            };
            if edges.entry(a.clone()).or_default().insert(b.clone()) {
                s.triples += 1;
            }
        }
        (s.sup_class, s.sub_class) = closure_controlled(&sc, check)?;
        (s.sup_prop, s.sub_prop) = closure_controlled(&sp, check)?;
        Ok(s)
    }

    /// Whether the schema changes no answer.
    pub fn is_empty(&self) -> bool {
        self.sub_class.is_empty()
            && self.sub_prop.is_empty()
            && self.domain.is_empty()
            && self.range.is_empty()
    }

    /// Classes with a superclass, properties with a superproperty, properties with a
    /// domain, and properties with a range.
    pub fn counts(&self) -> [usize; 4] {
        [
            self.sup_class.len(),
            self.sup_prop.len(),
            self.domain.len(),
            self.range.len(),
        ]
    }

    /// The schema's triples, closed: a subclass and subproperty triple for each pair of
    /// the closure, and the domain and range triples.
    pub fn triples(&self) -> Vec<Triple> {
        let mut out = Vec::new();
        for (m, p) in [
            (&self.sup_class, rdfs::SUB_CLASS_OF),
            (&self.sup_prop, rdfs::SUB_PROPERTY_OF),
            (&self.domain, rdfs::DOMAIN),
            (&self.range, rdfs::RANGE),
        ] {
            for [a, b] in pairs(m) {
                out.push(Triple::new(a.clone(), p.into_owned(), b.clone()));
            }
        }
        out
    }

    /// Jena's `hasClassDeclarations`: some `rdfs:subClassOf`.
    fn has_classes(&self) -> bool {
        !self.sub_class.is_empty()
    }

    /// Jena's `hasOnlyPropertyDeclarations`: no class hierarchy, domain or range.
    fn only_properties(&self) -> bool {
        self.sub_class.is_empty() && self.domain.is_empty() && self.range.is_empty()
    }

    /// Whether `a pred b` is a triple of the closed schema that [`RdfsSchema::triples`]
    /// lists, for `pred` one of the four schema predicates.
    pub(crate) fn closes(&self, a: &NamedNode, pred: NamedNodeRef<'_>, b: &NamedNode) -> bool {
        let m = if pred == rdfs::SUB_CLASS_OF {
            &self.sup_class
        } else if pred == rdfs::SUB_PROPERTY_OF {
            &self.sup_prop
        } else if pred == rdfs::DOMAIN {
            &self.domain
        } else if pred == rdfs::RANGE {
            &self.range
        } else {
            return false;
        };
        m.get(a).is_some_and(|s| s.contains(b))
    }

    fn get<'m>(m: &'m Map, k: NamedNodeRef<'_>) -> Option<&'m Set> {
        m.get(&k.into_owned()).filter(|s| !s.is_empty())
    }

    /// The classes `c` and its superclasses.
    fn sup_inc<'s>(&'s self, c: &'s NamedNode) -> impl Iterator<Item = &'s NamedNode> {
        std::iter::once(c).chain(Self::get(&self.sup_class, c.as_ref()).into_iter().flatten())
    }

    /// The classes a domain or range set gives a resource: the classes and their
    /// superclasses.
    #[cfg(test)]
    fn closed(&self, classes: &Set) -> Set {
        classes
            .iter()
            .flat_map(|c| self.sup_inc(c))
            .cloned()
            .collect()
    }
}

fn pairs(m: &Map) -> impl Iterator<Item = [&NamedNode; 2]> {
    m.iter().flat_map(|(a, bs)| bs.iter().map(move |b| [a, b]))
}

/// The transitive closure of direct edges `a → b` as (strict successors, strict
/// predecessors): the nodes reachable in one or more steps (Jena's `Transitive`).
fn closure_controlled(edges: &Map, check: &mut dyn FnMut() -> Result<()>) -> Result<(Map, Map)> {
    let mut up = Map::new();
    let mut down = Map::new();
    for start in edges.keys() {
        check()?;
        let mut seen = Set::new();
        let mut stack: Vec<&NamedNode> = edges[start].iter().collect();
        while let Some(n) = stack.pop() {
            check()?;
            if seen.insert(n.clone())
                && let Some(next) = edges.get(n)
            {
                stack.extend(next);
            }
        }
        for n in &seen {
            down.entry(n.clone()).or_default().insert(start.clone());
        }
        up.insert(start.clone(), seen);
    }
    Ok((up, down))
}

/// Where RDFS on read takes its schema from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaSource {
    /// a schema read once, from a file or a request body
    Fixed(Arc<RdfsSchema>),
    /// a graph of the dataset (`None`: the default graph), read in the state each query
    /// sees
    Graph(Option<String>),
}

/// A snapshot's state: its generation, delta version and commit, and the mask of a view
/// that hides triples (0: none).
type StateKey = (usize, u64, u64, u64);

/// The schema predicates, which are all a graph schema reads.
const SCHEMA_PREDICATES: [NamedNodeRef<'static>; 4] = [
    rdfs::SUB_CLASS_OF,
    rdfs::SUB_PROPERTY_OF,
    rdfs::DOMAIN,
    rdfs::RANGE,
];

/// What a graph schema was read from in a plain state: the ids its graph and the four
/// schema predicates resolved to, and the quads it reads.
#[derive(Clone)]
struct Reuse {
    pin: Pin,
    /// the graph, then [`SCHEMA_PREDICATES`]
    resolved: [Option<Id>; 5],
    footprint: Footprint,
}

impl Reuse {
    fn resolve(snap: &Snapshot, graph: Option<&str>) -> [Option<Id>; 5] {
        let mut out = [None; 5];
        out[0] = match graph {
            None => Some(Id::DEFAULT_GRAPH),
            Some(iri) => snap.lookup_iri(iri),
        };
        for (slot, p) in out[1..].iter_mut().zip(SCHEMA_PREDICATES) {
            *slot = snap.lookup_iri(p.as_str());
        }
        out
    }

    fn of(snap: &Snapshot, graph: Option<&str>) -> Option<Reuse> {
        let pin = Pin::of(snap)?;
        let resolved = Reuse::resolve(snap, graph);
        let mut footprint = Footprint::resolved();
        if let Some(g) = resolved[0] {
            for p in resolved[1..].iter().flatten() {
                let atom = Atom::new([None, Some(p.0), None, Some(g.0)], Graphs::All)?;
                if !footprint.push(atom) {
                    return None;
                }
            }
        }
        Some(Reuse {
            pin,
            resolved,
            footprint,
        })
    }
}

/// The schema of a graph source and the plain state it was read or last proven at.
struct Anchor {
    schema: Arc<RdfsSchema>,
    reuse: Reuse,
}

impl std::fmt::Debug for Anchor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Anchor")
            .field("commit", &self.reuse.pin.commit)
            .field("resolved", &self.reuse.resolved)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
thread_local! {
    /// Runs once on this thread between a schema reader's miss and its lookup of the
    /// builds in progress, for tests of that interleaving.
    pub(crate) static MISS_HOOK: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

/// RDFS on read for a dataset: the schema's source, and the schema of a graph source as
/// last read.
///
/// A graph schema reads only the four schema predicates in its graph. A later commit
/// reuses the schema of an earlier plain state when the graph and the predicates resolve
/// to the same ids and a bounded walk of the deltas between the two states finds no
/// changed quad of those predicates in that graph (see [`super::cache::unchanged`]).
/// Concurrent readers of one state that miss build its schema once: the first registers
/// the build under the state's key, and the others wait for that build's schema while
/// they poll their own controls. Readers of other states build theirs at the same time.
#[derive(Debug)]
pub struct RdfsOnRead {
    pub source: SchemaSource,
    /// the snapshot last read, and its schema
    last: Mutex<Option<(StateKey, Arc<RdfsSchema>)>>,
    /// the schema of the last plain state read or proven, which later plain states may
    /// reuse
    anchor: Mutex<Option<Anchor>>,
    /// the schemas being built, by the state they are built for
    building: Mutex<HashMap<StateKey, Arc<Flight>>>,
    /// the times the schema graph was read
    builds: AtomicU64,
}

/// A schema build that readers of the same state wait for.
#[derive(Debug, Default)]
struct Flight {
    /// the built schema, or `None` when the build failed and a waiter must build again
    done: Mutex<Option<Option<Arc<RdfsSchema>>>>,
    ready: parking_lot::Condvar,
}

impl Flight {
    fn finish(&self, schema: Option<Arc<RdfsSchema>>) {
        let mut done = self.done.lock();
        if done.is_none() {
            *done = Some(schema);
        }
        self.ready.notify_all();
    }
}

/// Removes a build from the map of builds when its builder returns, and wakes the
/// waiters with the schema or with the failure.
struct Building<'a> {
    reader: &'a RdfsOnRead,
    key: StateKey,
    flight: Arc<Flight>,
}

impl Drop for Building<'_> {
    fn drop(&mut self) {
        {
            let mut building = self.reader.building.lock();
            if building
                .get(&self.key)
                .is_some_and(|f| Arc::ptr_eq(f, &self.flight))
            {
                building.remove(&self.key);
            }
        }
        self.flight.finish(None);
    }
}

impl RdfsOnRead {
    pub fn new(source: SchemaSource) -> RdfsOnRead {
        RdfsOnRead {
            source,
            last: Mutex::new(None),
            anchor: Mutex::new(None),
            building: Mutex::new(HashMap::new()),
            builds: AtomicU64::new(0),
        }
    }

    /// The times a graph source was read.
    #[cfg(test)]
    pub(crate) fn builds(&self) -> u64 {
        self.builds.load(Ordering::Relaxed)
    }

    /// The schema builds in progress.
    #[cfg(test)]
    pub(crate) fn building(&self) -> usize {
        self.building.lock().len()
    }

    /// A fixed schema.
    pub fn fixed(schema: RdfsSchema) -> RdfsOnRead {
        RdfsOnRead::new(SchemaSource::Fixed(Arc::new(schema)))
    }

    /// The schema a query of `snap` uses. A graph source is read again when the snapshot
    /// is another state than the one read last.
    pub fn schema(&self, snap: &Snapshot) -> Result<Arc<RdfsSchema>> {
        self.schema_controlled(snap, &mut || Ok(()))
    }

    /// Read or build this snapshot's schema within the request's controls.
    pub fn schema_controlled(
        &self,
        snap: &Snapshot,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Arc<RdfsSchema>> {
        self.schema_controlled_with_memory(snap, None, check)
    }

    /// Read or build this snapshot's schema within the request's controls and an
    /// optional explanation answer memory limit (bounded via [`ExplainWorkspace`]).
    pub fn schema_controlled_with_memory(
        &self,
        snap: &Snapshot,
        max_memory: Option<usize>,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Arc<RdfsSchema>> {
        let workspace = ExplainWorkspace::for_answer_limit(max_memory);
        self.schema_controlled_with_workspace(snap, &workspace, check)
    }

    /// Read or build this snapshot's schema within the request's controls and a shared
    /// [`ExplainWorkspace`], releasing the temporary build triples once the schema is built.
    pub(crate) fn schema_controlled_with_workspace(
        &self,
        snap: &Snapshot,
        workspace: &ExplainWorkspace,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Arc<RdfsSchema>> {
        let mut hold = workspace.hold(0)?;
        self.schema_with(snap, check, &mut |id, check| {
            let term = workspace.decode_term(snap, id, check)?;
            if let Some(t) = &term {
                hold.add(crate::explain::term_bytes(t))?;
            }
            Ok(term)
        })
    }

    /// Read or build this query's schema under its context's controls and decode budget.
    pub(crate) fn schema_in_ctx(&self, ctx: &Ctx) -> Result<Arc<RdfsSchema>> {
        let decoded = ctx.charge(0)?;
        self.schema_with(&ctx.snap, &mut || ctx.check(), &mut |id, check| {
            check()?;
            ctx.term_checked_into(id, &decoded)
        })
    }

    fn schema_with(
        &self,
        snap: &Snapshot,
        check: &mut dyn FnMut() -> Result<()>,
        decode: &mut TermDecode<'_>,
    ) -> Result<Arc<RdfsSchema>> {
        check()?;
        let graph = match &self.source {
            SchemaSource::Fixed(s) => return Ok(s.clone()),
            SchemaSource::Graph(g) => g,
        };
        // A transaction's view keeps the committed version and commit while its data
        // differs, so its schema is neither read from nor kept in the cache.
        if !snap.cacheable || snap.derived_layer().is_some() {
            self.builds.fetch_add(1, Ordering::Relaxed);
            return Ok(Arc::new(schema_of_graph_with(
                snap,
                graph.as_deref(),
                check,
                decode,
            )?));
        }
        let key = (
            Arc::as_ptr(&snap.generation) as usize,
            snap.version,
            snap.commit,
            snap.mask.as_ref().map_or(0, |m| m.id),
        );
        loop {
            if let Some(s) = self.cached(snap, key, graph.as_deref(), check)? {
                return Ok(s);
            }
            #[cfg(test)]
            if let Some(hook) = MISS_HOOK.with(std::cell::Cell::take) {
                hook();
            }
            // The first reader of this state builds its schema; the others wait for that
            // build, polling their own controls, and take its schema. A failed build
            // leaves them to try again. A build of this state that finished since the
            // miss above has published its schema as the last one read, so a reader that
            // finds no build checks that first, without a proof under the lock.
            let (flight, leader) = {
                let mut building = self.building.lock();
                match building.get(&key) {
                    Some(f) => (f.clone(), false),
                    None => {
                        if let Some((k, s)) = &*self.last.lock()
                            && *k == key
                        {
                            return Ok(s.clone());
                        }
                        let f = Arc::new(Flight::default());
                        building.insert(key, f.clone());
                        (f, true)
                    }
                }
            };
            if !leader {
                let mut done = flight.done.lock();
                loop {
                    if let Some(result) = &*done {
                        match result {
                            Some(s) => return Ok(s.clone()),
                            None => break,
                        }
                    }
                    parking_lot::MutexGuard::unlocked(&mut done, &mut *check)?;
                    // the build may have finished while the controls were polled
                    if done.is_none() {
                        flight
                            .ready
                            .wait_for(&mut done, std::time::Duration::from_millis(2));
                    }
                }
                continue;
            }
            let build = Building {
                reader: self,
                key,
                flight,
            };
            self.builds.fetch_add(1, Ordering::Relaxed);
            let s = Arc::new(schema_of_graph_with(snap, graph.as_deref(), check, decode)?);
            *self.last.lock() = Some((key, s.clone()));
            if let Some(reuse) = Reuse::of(snap, graph.as_deref()) {
                *self.anchor.lock() = Some(Anchor {
                    schema: s.clone(),
                    reuse,
                });
            }
            build.flight.finish(Some(s.clone()));
            return Ok(s);
        }
    }

    /// The schema of the state last read, when `snap` is that state, or of the anchor,
    /// when `snap` is a plain state that resolves the graph and the schema predicates to
    /// the same ids and no quad of those predicates in that graph changed since.
    fn cached(
        &self,
        snap: &Snapshot,
        key: StateKey,
        graph: Option<&str>,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<Arc<RdfsSchema>>> {
        if let Some((k, s)) = &*self.last.lock()
            && *k == key
        {
            return Ok(Some(s.clone()));
        }
        let Some((schema, reuse)) = self
            .anchor
            .lock()
            .as_ref()
            .map(|a| (a.schema.clone(), a.reuse.clone()))
        else {
            return Ok(None);
        };
        if !super::cache::plain(snap) || Reuse::resolve(snap, graph) != reuse.resolved {
            return Ok(None);
        }
        if !super::cache::unchanged(&reuse.pin, snap, &reuse.footprint, check)? {
            return Ok(None);
        }
        if !reuse.pin.same_state(snap)
            && let Some(pin) = Pin::of(snap)
        {
            let mut anchor = self.anchor.lock();
            if let Some(a) = anchor.as_mut()
                && Arc::ptr_eq(&a.schema, &schema)
            {
                a.reuse.pin = pin;
            }
        }
        *self.last.lock() = Some((key, schema.clone()));
        Ok(Some(schema))
    }
}

/// Explicit workspace accounting for vocabulary reconstruction and decoded terms
/// during an explanation request.
///
/// When the caller sets an answer memory limit (`ExplainLimits::max_memory`), the
/// answer itself stays checked against that exact limit (`Derivation::heap_bytes`),
/// while the transient decode workspace is bounded to `2 * answer_limit + 256` bytes.
/// That bound allows any term that fits the answer limit to be reconstructed while
/// old and new scratch buffers or scratch and decoded output coexist, while refusing
/// oversized keys and accumulated proof-search or schema decodes before allocating.
pub struct ExplainWorkspace {
    limit: Option<usize>,
    retained: Cell<usize>,
    scratch: Cell<usize>,
    memory: std::cell::RefCell<Option<sparkles_budget::MemoryLease>>,
}

/// Scoped hold of retained decoded bytes on an [`ExplainWorkspace`], automatically
/// released when dropped.
pub(crate) struct WorkspaceHold<'a> {
    workspace: &'a ExplainWorkspace,
    bytes: usize,
}

impl<'a> WorkspaceHold<'a> {
    pub(crate) fn add(&mut self, bytes: usize) -> Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        let next = self.workspace.retained.get().saturating_add(bytes);
        self.workspace.check_total(
            next.saturating_add(self.workspace.scratch.get()),
            "retaining decoded explanation terms",
        )?;
        self.workspace.retained.set(next);
        self.bytes = self.bytes.saturating_add(bytes);
        Ok(())
    }

    pub(crate) fn release(&mut self, bytes: usize) {
        let drop_bytes = bytes.min(self.bytes);
        if drop_bytes == 0 {
            return;
        }
        self.bytes -= drop_bytes;
        self.workspace
            .retained
            .set(self.workspace.retained.get().saturating_sub(drop_bytes));
    }

    pub(crate) fn resize(&mut self, bytes: usize) -> Result<()> {
        if bytes > self.bytes {
            self.add(bytes - self.bytes)
        } else {
            self.release(self.bytes - bytes);
            Ok(())
        }
    }

    pub(crate) fn absorb(&mut self, mut other: WorkspaceHold<'a>) {
        debug_assert!(std::ptr::eq(self.workspace, other.workspace));
        self.bytes = self.bytes.saturating_add(other.bytes);
        other.bytes = 0;
    }

    pub(crate) fn split(&mut self, bytes: usize) -> WorkspaceHold<'a> {
        let moved = bytes.min(self.bytes);
        self.bytes -= moved;
        WorkspaceHold {
            workspace: self.workspace,
            bytes: moved,
        }
    }
}

impl Drop for WorkspaceHold<'_> {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.workspace
                .retained
                .set(self.workspace.retained.get().saturating_sub(self.bytes));
        }
    }
}

impl ExplainWorkspace {
    pub fn for_answer_limit(max_memory: Option<usize>) -> Self {
        Self::with_memory_parent(max_memory, None)
    }

    fn with_memory_parent(
        max_memory: Option<usize>,
        parent: Option<sparkles_budget::ParentHandle>,
    ) -> Self {
        Self {
            limit: max_memory.map(|limit| limit.saturating_mul(2).saturating_add(256)),
            retained: Cell::new(0),
            scratch: Cell::new(0),
            memory: std::cell::RefCell::new(
                parent.map(|p| p.reserve(0).expect("zero reservation")),
            ),
        }
    }

    /// Bytes currently retained in this workspace by live proof-search state.
    pub fn retained(&self) -> usize {
        self.retained.get()
    }

    fn check_total(&self, total: usize, what: &str) -> Result<()> {
        if let Some(limit) = self.limit
            && total > limit
        {
            return Err(explain::budget(format!(
                "{what} needs {total} bytes, over its workspace memory limit of {limit}"
            )));
        }
        if let Some(memory) = &mut *self.memory.borrow_mut() {
            memory
                .try_grow((total as u64).saturating_sub(memory.bytes()))
                .map_err(crate::access::preparation::parent_error)?;
        }
        Ok(())
    }

    /// Hold `bytes` of retained decoded state in this workspace until the returned guard drops.
    pub(crate) fn hold(&self, bytes: usize) -> Result<WorkspaceHold<'_>> {
        let mut guard = WorkspaceHold {
            workspace: self,
            bytes: 0,
        };
        guard.add(bytes)?;
        Ok(guard)
    }

    /// Decode a graph id's display name within this workspace and request controls.
    pub fn graph_name(
        &self,
        snap: &Snapshot,
        graph: Id,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<String>> {
        check()?;
        if graph == Id::DEFAULT_GRAPH {
            self.check_total(
                self.retained.get().saturating_add("default".len()),
                "decoding an explanation graph name",
            )?;
            return Ok(Some("default".to_string()));
        }
        Ok(match self.decode_term(snap, graph, check)? {
            Some(Term::NamedNode(name)) => Some(name.into_string()),
            _ => None,
        })
    }

    /// Build an asserted leaf derivation from a borrowed triple, decoding the graph name
    /// first and admitting the output copy together with the graph name before cloning
    /// `triple`.
    pub fn asserted_leaf(
        &self,
        snap: &Snapshot,
        graph: Id,
        triple: &[Term; 3],
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<crate::explain::Derivation> {
        let graph_name = self.graph_name(snap, graph, check)?;
        let copy_bytes = triple
            .iter()
            .map(crate::explain::term_bytes)
            .fold(0usize, usize::saturating_add)
            .saturating_add(graph_name.as_ref().map_or(0, String::len));
        let _copy_hold = self.hold(copy_bytes)?;
        Ok(crate::explain::Derivation::asserted(
            triple.clone(),
            graph_name,
        ))
    }

    /// Decode one stored term while accounting for coexisting old/new scratch buffers,
    /// coexisting scratch and decoded output, and already-retained bytes.
    pub(crate) fn decode_term(
        &self,
        snap: &Snapshot,
        id: Id,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<Term>> {
        snap.term_controlled_owned(
            id,
            &mut |old_cap, new_cap| {
                let peak = self
                    .retained
                    .get()
                    .saturating_add(old_cap)
                    .saturating_add(new_cap);
                self.check_total(peak, "reconstructing an explanation vocabulary key")
            },
            &mut |cap| {
                self.scratch.set(cap);
                Ok(())
            },
            &mut |scratch_cap, key_len| {
                let output_est = key_len.saturating_add(std::mem::size_of::<Term>());
                let peak = self
                    .retained
                    .get()
                    .saturating_add(scratch_cap)
                    .saturating_add(output_est);
                self.check_total(peak, "decoding an explanation term")
            },
            check,
        )
    }
}

/// Decode a graph id's display name for an explanation leaf under request controls and
/// workspace memory accounting.
pub fn explain_graph_name_controlled(
    snap: &Snapshot,
    graph: Id,
    max_memory: Option<usize>,
    check: &mut dyn FnMut() -> Result<()>,
) -> Result<Option<String>> {
    ExplainWorkspace::for_answer_limit(max_memory).graph_name(snap, graph, check)
}

/// The schema in graph `graph` (`None`: the default graph) of a snapshot.
pub fn schema_of_graph(snap: &Snapshot, graph: Option<&str>) -> Result<RdfsSchema> {
    schema_of_graph_controlled(snap, graph, &mut || Ok(()))
}

fn schema_of_graph_controlled(
    snap: &Snapshot,
    graph: Option<&str>,
    check: &mut dyn FnMut() -> Result<()>,
) -> Result<RdfsSchema> {
    schema_of_graph_with(snap, graph, check, &mut |id, check| {
        snap.term_controlled(id, &mut |_| Ok(()), check)
    })
}

type TermDecode<'a> = dyn FnMut(Id, &mut dyn FnMut() -> Result<()>) -> Result<Option<Term>> + 'a;

fn schema_of_graph_with(
    snap: &Snapshot,
    graph: Option<&str>,
    check: &mut dyn FnMut() -> Result<()>,
    decode: &mut TermDecode<'_>,
) -> Result<RdfsSchema> {
    check()?;
    let g = match graph {
        None => Id::DEFAULT_GRAPH,
        Some(iri) => match snap.lookup_iri(iri) {
            Some(g) => g,
            None => return Ok(RdfsSchema::default()),
        },
    };
    let mut triples = Vec::new();
    for p in SCHEMA_PREDICATES {
        let Some(pid) = snap.lookup_iri(p.as_str()) else {
            continue;
        };
        let mut visit = |k: crate::index::Key| -> Result<()> {
            check()?;
            let q = Perm::Pos.to_quad(&k);
            if q[3] != g {
                return Ok(());
            }
            let (Some(s), Some(o)) = (decode(q[0], check)?, decode(q[2], check)?) else {
                return Ok(());
            };
            let s = match s {
                Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
                Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
                _ => return Ok(()),
            };
            triples.push(Triple::new(s, p.into_owned(), o));
            Ok(())
        };
        snap.scan(Perm::Pos, &[pid.0], |chunk| {
            match chunk {
                crate::store::Chunk::Block(block, start, end) => {
                    for i in start..end {
                        visit(block.key(i))?;
                    }
                }
                crate::store::Chunk::Row(key) => visit(key)?,
            }
            Ok(true)
        })?;
    }
    RdfsSchema::from_triples_controlled(&triples, check)
}

/// A caller may supply names that the SPARQL grammar cannot spell. Only
/// variables in the original algebra can receive a substitution. In
/// particular, a renamed blank node may still be a list head and the
/// subject of a stored triple after the rewrite splits their patterns.
pub(super) fn initial_bindings<'a>(
    ctx: &Ctx,
    original: &GraphPattern,
    bindings: &'a [(String, Term)],
) -> impl Iterator<Item = &'a (String, Term)> {
    let names =
        (!bindings.is_empty() && ctx.rdfs.as_ref().is_some_and(|s| !s.is_empty())).then(|| {
            let mut names = HashSet::new();
            collect_all_var_names(original, &mut names);
            names
        });
    bindings.iter().filter(move |(name, _)| {
        names
            .as_ref()
            .is_none_or(|names| names.contains(name.trim_start_matches(['?', '$'])))
    })
}

/// Whether `n` is `rdf:type` with its inferred types read through the RDFS schema, and
/// no extension gives a property of that name.
pub(super) fn virtual_type(ctx: &Ctx, n: &NamedNode) -> bool {
    n.as_ref() == TYPE
        && ctx.rdfs.as_ref().is_some_and(|s| !s.only_properties())
        && ctx
            .extensions
            .as_ref()
            .is_none_or(|r| r.property(n.as_str()).is_none())
}

/// Repeated links use the bound-subject MatchRDFS shape, even when the
/// traversal runs backwards. Build the relation inside the active graph so
/// the ordinary path operator can walk it in either direction.
pub(super) fn virtual_link<'a>(
    ctx: &'a Ctx,
    path: &PropertyPathExpression,
    a: Variable,
    b: Variable,
) -> Result<Option<(GraphPattern, Charge<'a>)>> {
    let Some(schema) = ctx.rdfs.as_deref().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if let PropertyPathExpression::NamedNode(n) = path
        && !virtual_type(ctx, n)
    {
        return Ok(None);
    }
    // Keep the rewrite charged until the planner has consumed the algebra.
    let charge = ctx.charge(1024)?;
    let admit = |bytes: usize| {
        ctx.check()?;
        charge.add(bytes as u64)
    };
    let mut used_vars = HashSet::new();
    for name in ctx.var_names.read().iter() {
        admit(96 + name.len())?;
        used_vars.insert(name.clone());
    }
    let rw = Rewriter {
        s: schema,
        n: Cell::new(0),
        calls: ctx.extensions.as_deref(),
        used_vars,
        budget: None,
    };
    let s = TermPattern::Variable(a.clone());
    let o = TermPattern::Variable(b.clone());
    let distinct = |branches, variables| GraphPattern::Distinct {
        inner: Box::new(GraphPattern::Project {
            inner: Box::new(union(branches)),
            variables,
        }),
    };
    let edge = match path {
        PropertyPathExpression::NamedNode(_) => {
            distinct(rw.types(&s, &o, true, true, false, &admit)?, vec![a, b])
        }
        PropertyPathExpression::NegatedPropertySet(excluded) => {
            let p = rw.fresh();
            let edges = distinct(
                rw.any_predicate(&s, &p, &o, true, &admit)?,
                vec![a.clone(), p.clone(), b.clone()],
            );
            let mut exclusions = Vec::new();
            for n in excluded {
                admit(2 * size_of::<Expression>() + n.as_str().len())?;
                exclusions.push(Expression::NamedNode(n.clone()));
            }
            GraphPattern::Project {
                inner: Box::new(GraphPattern::Filter {
                    expr: Expression::Not(Box::new(Expression::In(
                        Box::new(Expression::Variable(p)),
                        exclusions,
                    ))),
                    inner: Box::new(edges),
                }),
                variables: vec![a, b],
            }
        }
        _ => return Ok(None),
    };
    Ok(Some((edge, charge)))
}

impl RdfsSchema {
    /// Superproperties of a stored edge in a symmetric description.
    pub(super) fn describe_predicates(
        &self,
        ctx: &Ctx,
        p: Id,
        mut emit: impl FnMut(Id) -> Result<()>,
    ) -> Result<()> {
        let Some(Term::NamedNode(n)) = ctx.term_checked(p)? else {
            return Ok(());
        };
        let registered = |n: &NamedNode| {
            ctx.extensions
                .as_ref()
                .is_some_and(|r| r.property(n.as_str()).is_some())
        };
        if !registered(&n) {
            for sup in self
                .sup_prop
                .get(&n)
                .into_iter()
                .flatten()
                .filter(|n| !registered(n))
            {
                ctx.check()?;
                emit(ctx.intern_iri_checked(sup.as_str())?)?;
            }
        }
        Ok(())
    }

    /// Indexed scans for the subjects of derived types pointing at a class.
    /// The range rule takes its subject from the object of the premise.
    pub(super) fn describe_instances(
        &self,
        ctx: &Ctx,
        node: Id,
        mut scan: impl FnMut(Id, Option<Id>, bool) -> Result<()>,
    ) -> Result<()> {
        let Some(Term::NamedNode(class)) = ctx.term_checked(node)? else {
            return Ok(());
        };
        let registered = |n: &NamedNode| {
            ctx.extensions
                .as_ref()
                .is_some_and(|r| r.property(n.as_str()).is_some())
        };
        if registered(&TYPE.into_owned()) {
            return Ok(());
        }
        for sub in self.sub_class.get(&class).into_iter().flatten() {
            ctx.check()?;
            scan(
                ctx.intern_iri_checked(TYPE.as_str())?,
                Some(ctx.intern_iri_checked(sub.as_str())?),
                false,
            )?;
        }
        for (map, range) in [(&self.domain, false), (&self.range, true)] {
            for (p, classes) in map {
                ctx.check()?;
                if !registered(p)
                    && classes.iter().any(|c| {
                        c == &class
                            || self
                                .sup_class
                                .get(c)
                                .is_some_and(|sup| sup.contains(&class))
                    })
                {
                    scan(ctx.intern_iri_checked(p.as_str())?, None, range)?;
                }
            }
        }
        Ok(())
    }

    /// Derived outgoing triples of a single resource. The caller supplies only
    /// stored edges in the requested graph and retains the source of each edge.
    pub(super) fn describe_edge(
        &self,
        ctx: &Ctx,
        p: Id,
        o: Id,
        incoming: bool,
        mut emit: impl FnMut(Id, Id) -> Result<()>,
    ) -> Result<()> {
        let Some(Term::NamedNode(property)) = ctx.term_checked(p)? else {
            return Ok(());
        };
        let registered = |n: &NamedNode| {
            ctx.extensions
                .as_ref()
                .is_some_and(|r| r.property(n.as_str()).is_some())
        };
        if registered(&property) {
            return Ok(());
        }
        if !incoming && self.has_classes() {
            for sup in self
                .sup_prop
                .get(&property)
                .into_iter()
                .flatten()
                .filter(|n| !registered(n))
            {
                ctx.check()?;
                emit(ctx.intern_iri_checked(sup.as_str())?, o)?;
            }
        }
        if registered(&TYPE.into_owned()) {
            return Ok(());
        }
        let mut ty = |class: &NamedNode| {
            ctx.check()?;
            emit(
                ctx.intern_iri_checked(TYPE.as_str())?,
                ctx.intern_iri_checked(class.as_str())?,
            )
        };
        if !incoming
            && property.as_ref() == TYPE
            && let Some(Term::NamedNode(c)) = ctx.term_checked(o)?
        {
            for sup in self.sup_class.get(&c).into_iter().flatten() {
                ty(sup)?;
            }
        }
        let map = if incoming { &self.range } else { &self.domain };
        for c in map.get(&property).into_iter().flatten() {
            for sup in self.sup_inc(c) {
                ty(sup)?;
            }
        }
        Ok(())
    }

    pub(super) fn describe_ranges(
        &self,
        ctx: &Ctx,
        mut visit: impl FnMut(Id) -> Result<()>,
    ) -> Result<()> {
        for p in self.range.keys() {
            ctx.check()?;
            if let Some(id) = ctx.snap.lookup_iri(p.as_str()) {
                visit(id)?;
            }
        }
        Ok(())
    }
}

/// The query pattern with RDFS on read applied, when the context has a schema.
/// `initial_bindings` names are reserved so freshly generated variables never collide with
/// externally bound variables.
///
/// The returned charge holds the storage of the rewritten property paths. The caller keeps
/// it until the planner has consumed the algebra.
pub(crate) fn apply<'a, 'c>(
    ctx: &'c Ctx,
    gp: &'a GraphPattern,
    initial_bindings: &[(String, Term)],
) -> Result<(Cow<'a, GraphPattern>, Option<Charge<'c>>)> {
    let Some(schema) = ctx.rdfs.as_deref().filter(|s| !s.is_empty()) else {
        return Ok((Cow::Borrowed(gp), None));
    };
    let charge = ctx.charge(0)?;
    let rewritten = rewrite_calls(
        gp,
        schema,
        ctx.extensions.as_deref(),
        initial_bindings
            .iter()
            .map(|(name, _)| name.trim_start_matches(['?', '$'])),
        Some((ctx, &charge)),
    )?;
    Ok((Cow::Owned(rewritten), Some(charge)))
}

/// `gp` over stored triples, answering as RDFS on read with `schema` answers.
pub fn rewrite(gp: &GraphPattern, schema: &RdfsSchema) -> GraphPattern {
    rewrite_calls(gp, schema, None, std::iter::empty(), None).expect("unlimited rewrite")
}

/// [`rewrite`], leaving the properties that `calls` registers out of every pattern the
/// rewrite adds and their own patterns as written, and reserving `reserved` variable names.
/// The rewritten paths are admitted to `budget`.
fn rewrite_calls<'b>(
    gp: &GraphPattern,
    schema: &RdfsSchema,
    calls: Option<&super::extensions::ExtensionRegistry>,
    reserved: impl IntoIterator<Item = &'b str>,
    budget: Option<(&Ctx, &Charge<'_>)>,
) -> Result<GraphPattern> {
    let mut g = gp.clone();
    if schema.is_empty() {
        return Ok(g);
    }
    // Blank nodes of the patterns become variables, so that the parts a pattern is split
    // into still share them. Labels are scoped to one basic graph pattern, and the
    // projection of the query was fixed when it was parsed, so none becomes visible.
    blank_to_var(&mut g);
    let mut used_vars: HashSet<String> = reserved.into_iter().map(str::to_owned).collect();
    collect_all_var_names(&g, &mut used_vars);
    let rw = Rewriter {
        s: schema,
        n: Cell::new(0),
        calls: calls.filter(|r| !r.is_empty()),
        used_vars,
        budget,
    };
    rw.walk(&mut g)?;
    Ok(g)
}

const TYPE: NamedNodeRef<'static> = rdf::TYPE;

/// The most constants a pattern is expanded into as a union of patterns; more are joined
/// as a table.
const MAX_UNION: usize = 16;

struct Rewriter<'a> {
    s: &'a RdfsSchema,
    n: Cell<u32>,
    /// the registered property functions, which the rewrite never adds
    calls: Option<&'a super::extensions::ExtensionRegistry>,
    /// variable names already present in the input query, which `fresh` must avoid
    used_vars: HashSet<String>,
    /// the query, and the charge that holds the paths the rewrite keeps; `None` without a
    /// limit
    budget: Option<(&'a Ctx, &'a Charge<'a>)>,
}

/// How [`Rewriter::path_changes`] reads the closures of a path.
#[derive(Clone, Copy)]
enum Closures {
    /// as written
    Written,
    /// as `plan::counted` writes them
    Counted,
    /// as `plan::connected` writes them
    Connected,
}

/// A table of schema terms joined with a pattern.
enum Table {
    /// no row matches
    Empty,
    /// every row matches and binds nothing
    Unit,
    Values(GraphPattern),
}

impl<'a> Rewriter<'a> {
    /// Admit `bytes` that the rewritten algebra keeps, before they are allocated.
    fn admit(&self, bytes: u64) -> Result<()> {
        let Some((ctx, charge)) = self.budget else {
            return Ok(());
        };
        ctx.check()?;
        charge.add(bytes)
    }

    /// Admit storage that the rewrite drops again, before it is allocated.
    fn hold(
        &self,
        measure: impl FnOnce(&mut Layout<'_>) -> Result<()>,
    ) -> Result<Option<Charge<'a>>> {
        let Some((ctx, _)) = self.budget else {
            return Ok(None);
        };
        ctx.check()?;
        ctx.charge(path_bytes(measure)?).map(Some)
    }

    /// Whether `p` is a registered property function, a call rather than stored data.
    fn call(&self, p: &NamedNode) -> bool {
        self.calls.is_some_and(|r| r.property(p.as_str()).is_some())
    }

    /// Whether `p` has a subproperty that is not a registered property.
    fn has_subproperties(&self, p: &NamedNode) -> bool {
        RdfsSchema::get(&self.s.sub_prop, p.as_ref())
            .is_some_and(|subs| subs.iter().any(|q| !self.call(q)))
    }

    fn fresh(&self) -> Variable {
        loop {
            let n = self.n.get();
            self.n.set(n + 1);
            let name = format!("__rdfs{n}");
            if !self.used_vars.contains(&name) {
                return Variable::new_unchecked(name);
            }
        }
    }

    fn walk(&self, gp: &mut GraphPattern) -> Result<()> {
        use GraphPattern as G;
        match gp {
            G::Bgp { patterns } => {
                if let Some(new) = self.bgp(patterns) {
                    *gp = new;
                }
            }
            G::Path {
                subject,
                path,
                object,
            } => {
                if self.path_changes(path, true, Closures::Written) {
                    *gp = self.path(subject, path, object)?;
                }
            }
            G::Join { left, right }
            | G::Lateral { left, right }
            | G::Union { left, right }
            | G::Minus { left, right }
            | G::SemiJoin { left, right }
            | G::AntiJoin { left, right } => {
                self.walk(left)?;
                self.walk(right)?;
            }
            G::LeftJoin {
                left,
                right,
                expression,
            } => {
                self.walk(left)?;
                self.walk(right)?;
                if let Some(e) = expression {
                    self.expr(e)?;
                }
            }
            G::Filter { expr, inner } => {
                self.expr(expr)?;
                self.walk(inner)?;
            }
            G::Extend {
                inner, expression, ..
            }
            | G::Assign {
                inner, expression, ..
            }
            | G::Unfold {
                inner, expression, ..
            } => {
                self.expr(expression)?;
                self.walk(inner)?;
            }
            G::Graph { inner, .. }
            | G::Project { inner, .. }
            | G::Distinct { inner }
            | G::Reduced { inner }
            | G::Slice { inner, .. } => self.walk(inner)?,
            G::OrderBy { inner, expression } => {
                for o in expression {
                    match o {
                        OrderExpression::Asc(e) | OrderExpression::Desc(e) => self.expr(e)?,
                    }
                }
                self.walk(inner)?;
            }
            G::Group {
                inner, aggregates, ..
            } => {
                for (_, a) in aggregates {
                    match a {
                        AggregateExpression::CountSolutions { .. } => {}
                        AggregateExpression::FunctionCall { expr, .. } => self.expr(expr)?,
                        AggregateExpression::Call { args, .. } => {
                            for arg in args {
                                self.expr(arg)?;
                            }
                        }
                        AggregateExpression::Fold {
                            expr, value, order, ..
                        } => {
                            self.expr(expr)?;
                            if let Some(v) = value {
                                self.expr(v)?;
                            }
                            for o in order {
                                match o {
                                    OrderExpression::Asc(e) | OrderExpression::Desc(e) => {
                                        self.expr(e)?
                                    }
                                }
                            }
                        }
                    }
                }
                self.walk(inner)?;
            }
            // the remote endpoint answers SERVICE; tables hold no patterns
            G::Service { .. } | G::Values { .. } => {}
        }
        Ok(())
    }

    fn expr(&self, e: &mut Expression) -> Result<()> {
        use Expression as E;
        match e {
            E::Exists(p) => self.walk(p)?,
            E::Or(a, b)
            | E::And(a, b)
            | E::Equal(a, b)
            | E::SameTerm(a, b)
            | E::Greater(a, b)
            | E::GreaterOrEqual(a, b)
            | E::Less(a, b)
            | E::LessOrEqual(a, b)
            | E::Add(a, b)
            | E::Subtract(a, b)
            | E::Multiply(a, b)
            | E::Divide(a, b) => {
                self.expr(a)?;
                self.expr(b)?;
            }
            E::In(a, l) => {
                self.expr(a)?;
                l.iter_mut().try_for_each(|x| self.expr(x))?;
            }
            E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => self.expr(a)?,
            E::If(a, b, c) => {
                self.expr(a)?;
                self.expr(b)?;
                self.expr(c)?;
            }
            E::Coalesce(l) | E::FunctionCall(_, l) => {
                l.iter_mut().try_for_each(|x| self.expr(x))?;
            }
            E::NamedNode(_) | E::Literal(_) | E::Variable(_) | E::Bound(_) => {}
        }
        Ok(())
    }

    /// A basic graph pattern with its changed patterns replaced, or `None` when none
    /// changes.
    fn bgp(&self, patterns: &[TriplePattern]) -> Option<GraphPattern> {
        let group = call_group(self.calls, patterns);
        let mut kept = Vec::new();
        let mut rewritten = Vec::new();
        let mut called = Vec::new();
        for (t, in_group) in patterns.iter().zip(group) {
            if in_group {
                called.push(t.clone());
                continue;
            }
            match self.rewrite_triple(&t.subject, &t.predicate, &t.object) {
                Some(r) => rewritten.push(r),
                None => kept.push(t.clone()),
            }
        }
        if rewritten.is_empty() {
            return None;
        }
        let kept_has_const_endpoint = kept.iter().any(triple_has_const_endpoint);
        let kept_has_const_type = kept
            .iter()
            .any(|t| is_type_pred(&t.predicate) && !is_var(&t.object));
        let mut driving_var_counts: BTreeMap<Variable, usize> = BTreeMap::new();
        for t in &kept {
            let mut vars = Vec::new();
            collect_triple_vars(t, &mut vars);
            for v in vars {
                *driving_var_counts.entry(v).or_insert(0) += 1;
            }
        }
        let mut driving_has_const_endpoint = kept_has_const_endpoint;
        let driving_has_const_type = kept_has_const_type;
        let record_driving =
            |r: &RewrittenTriple, counts: &mut BTreeMap<Variable, usize>, has_const: &mut bool| {
                for v in &r.vars {
                    *counts.entry(v.clone()).or_insert(0) += 1;
                }
                *has_const |= r.has_const_endpoint;
            };

        let mut driving = Vec::new();
        let mut candidates = Vec::new();
        for r in rewritten {
            if !r.can_exists
                || (!r.is_type && r.vars.len() >= 2)
                || (!r.is_type && r.has_const_endpoint && !kept_has_const_endpoint)
            {
                record_driving(&r, &mut driving_var_counts, &mut driving_has_const_endpoint);
                driving.push(r);
            } else {
                candidates.push(r);
            }
        }

        // Order candidates so that if one must seed the driving group or bind a missing
        // variable, the most selective pattern is chosen first.
        candidates.sort_by_key(RewrittenTriple::selectivity_key);

        if kept.is_empty() && driving.is_empty() && !candidates.is_empty() {
            let seed = candidates.remove(0);
            record_driving(
                &seed,
                &mut driving_var_counts,
                &mut driving_has_const_endpoint,
            );
            driving.push(seed);
        }

        // Any candidate that introduces a variable not yet bound by the driving group
        // must join as a driving pattern rather than a `FILTER EXISTS` probe.
        loop {
            let mut moved = false;
            let mut next = Vec::with_capacity(candidates.len());
            for r in candidates {
                if !moved && !r.vars.iter().all(|v| driving_var_counts.contains_key(v)) {
                    record_driving(&r, &mut driving_var_counts, &mut driving_has_const_endpoint);
                    driving.push(r);
                    moved = true;
                } else {
                    next.push(r);
                }
            }
            candidates = next;
            if !moved {
                break;
            }
        }

        let multi_var_join = driving_var_counts.values().filter(|&&c| c >= 2).count() >= 2;
        let driving_selective_for_type =
            driving_has_const_endpoint || driving_has_const_type || multi_var_join;

        let mut probes = Vec::new();
        for r in candidates {
            let use_exists = r.vars.is_empty()
                || (r.is_type && driving_selective_for_type)
                || (!r.is_type && r.has_const_endpoint && kept_has_const_endpoint)
                || (!r.is_type && r.vars.len() == 1 && driving_has_const_endpoint);
            if use_exists {
                probes.push(r);
            } else {
                driving.push(r);
            }
        }

        driving.sort_by_key(RewrittenTriple::selectivity_key);

        let mut out = (!kept.is_empty()).then_some(GraphPattern::Bgp { patterns: kept });
        for d in driving {
            let p = d.into_distinct();
            out = Some(match out {
                None => p,
                Some(l) => join(l, p),
            });
        }
        if let Some(inner) = out {
            let mut filtered = inner;
            for probe in probes {
                filtered = GraphPattern::Filter {
                    expr: probe.into_exists_expr(),
                    inner: Box::new(filtered),
                };
            }
            out = Some(filtered);
        }
        // the calls and their list cells, as written, after the patterns that bind
        // their inputs
        if !called.is_empty() {
            let called = GraphPattern::Bgp { patterns: called };
            out = Some(match out {
                None => called,
                Some(l) => join(l, called),
            });
        }
        out
    }

    /// The answers to one triple pattern, or `None` when they are the stored triples.
    fn triple(
        &self,
        s: &TermPattern,
        p: &NamedNodePattern,
        o: &TermPattern,
    ) -> Option<GraphPattern> {
        self.rewrite_triple(s, p, o)
            .map(RewrittenTriple::into_distinct)
    }

    /// The rewritten branches of one triple pattern, or `None` when no RDFS derivation
    /// applies and the stored triple pattern itself suffices.
    fn rewrite_triple(
        &self,
        s: &TermPattern,
        p: &NamedNodePattern,
        o: &TermPattern,
    ) -> Option<RewrittenTriple> {
        let changes = match p {
            // a call is answered by its function, as the query wrote it
            NamedNodePattern::NamedNode(p) if self.call(p) => false,
            NamedNodePattern::NamedNode(p) if p.as_ref() == TYPE => !self.s.only_properties(),
            NamedNodePattern::NamedNode(p)
                if p.as_ref() == rdfs::SUB_CLASS_OF || p.as_ref() == rdfs::SUB_PROPERTY_OF =>
            {
                false
            }
            NamedNodePattern::NamedNode(p) => self.has_subproperties(p),
            NamedNodePattern::Variable(_) => true,
        };
        if !changes {
            return None;
        }
        let is_type = is_type_pred(p);
        let is_var_pred = matches!(p, NamedNodePattern::Variable(_));
        let has_const_endpoint = !is_var(s) || (!is_type && !is_var(o));
        let can_exists = !is_var_pred
            && !matches!(s, TermPattern::Triple(_))
            && !matches!(o, TermPattern::Triple(_));
        // a variable repeated within the pattern: the later occurrences become fresh
        // variables, equal to the first
        let mut vars: Vec<Variable> = Vec::new();
        let mut eqs: Vec<(Variable, Variable)> = Vec::new();
        let mut distinct = |t: &TermPattern| -> TermPattern {
            match t {
                TermPattern::Variable(v) if vars.contains(v) => {
                    let f = self.fresh();
                    eqs.push((v.clone(), f.clone()));
                    TermPattern::Variable(f)
                }
                TermPattern::Variable(v) => {
                    vars.push(v.clone());
                    t.clone()
                }
                _ => {
                    collect_vars(t, &mut vars);
                    t.clone()
                }
            }
        };
        let s = distinct(s);
        let p = match p {
            NamedNodePattern::Variable(v) => match distinct(&TermPattern::Variable(v.clone())) {
                TermPattern::Variable(v) => NamedNodePattern::Variable(v),
                _ => unreachable!(),
            },
            p => p.clone(),
        };
        let o = distinct(o);
        let branches = match &p {
            NamedNodePattern::NamedNode(pn) if pn.as_ref() == TYPE => {
                let both = is_var(&s) && is_var(&o);
                let b = self
                    .types(&s, &o, true, !both, both, &|_| Ok(()))
                    .expect("unlimited rewrite");
                if b.len() == 1 && matches!(&b[0], GraphPattern::Bgp { .. }) {
                    return None;
                }
                b
            }
            NamedNodePattern::NamedNode(pn) => {
                let subs: Vec<&NamedNode> = RdfsSchema::get(&self.s.sub_prop, pn.as_ref())
                    .into_iter()
                    .flatten()
                    .filter(|q| !self.call(q))
                    .collect();
                if subs.is_empty() {
                    return None;
                }
                if subs.len() > MAX_UNION {
                    let q = self.fresh();
                    let pat = GraphPattern::Bgp {
                        patterns: vec![TriplePattern {
                            subject: s.clone(),
                            predicate: NamedNodePattern::Variable(q.clone()),
                            object: o.clone(),
                        }],
                    };
                    let rows = std::iter::once(pn.clone())
                        .chain(subs.into_iter().cloned())
                        .map(|x| vec![x]);
                    with_table(pat, &[&TermPattern::Variable(q)], rows)
                        .into_iter()
                        .collect()
                } else {
                    let mut b = Vec::with_capacity(1 + subs.len());
                    b.push(tp(&s, pn, &o));
                    for q in subs {
                        b.push(tp(&s, q, &o));
                    }
                    b
                }
            }
            NamedNodePattern::Variable(pv) => {
                let b = self
                    .any_predicate(&s, pv, &o, !is_var(&s), &|_| Ok(()))
                    .expect("unlimited rewrite");
                if b.len() == 1 && matches!(&b[0], GraphPattern::Bgp { .. }) {
                    return None;
                }
                b
            }
        };
        let can_exists = can_exists && !branches.iter().any(has_builtin_pf);
        Some(RewrittenTriple {
            vars,
            eqs,
            branches,
            is_type,
            can_exists,
            has_const_endpoint,
        })
    }

    /// Answers of `s rdf:type o`: the stored types (with `stored`), the superclasses of
    /// stored types, the domains and ranges of the properties of `s` and their
    /// superclasses (a literal gets range types only with `literal_range`), and with
    /// `subproperties`, `s Q o` for the properties `Q` below `rdf:type`.
    fn types(
        &self,
        s: &TermPattern,
        o: &TermPattern,
        stored: bool,
        literal_range: bool,
        subproperties: bool,
        admit: &dyn Fn(usize) -> Result<()>,
    ) -> Result<Vec<GraphPattern>> {
        let ty = TYPE.into_owned();
        let mut b = Vec::new();
        let merged_stored = stored
            && matches!(o, TermPattern::NamedNode(t)
                if RdfsSchema::get(&self.s.sub_class, t.as_ref())
                    .is_some_and(|subs| subs.len() > MAX_UNION));
        if stored && !merged_stored {
            b.push(tp(s, &ty, o));
        }
        if self.s.only_properties() {
            return Ok(b);
        }
        // superclasses of stored types
        match o {
            TermPattern::NamedNode(t) => match RdfsSchema::get(&self.s.sub_class, t.as_ref()) {
                // many subclasses: one scan joined with a table of them
                Some(subs) if subs.len() > MAX_UNION => {
                    let c = TermPattern::Variable(self.fresh());
                    let rows: Vec<Vec<NamedNode>> = if merged_stored {
                        std::iter::once(t.clone())
                            .chain(subs.iter().cloned())
                            .map(|x| vec![x])
                            .collect()
                    } else {
                        subs.iter().map(|c| vec![c.clone()]).collect()
                    };
                    if let Some(g) = with_table(tp(s, &ty, &c), &[&c], rows.into_iter()) {
                        b.push(g);
                    }
                }
                subs => {
                    for c in subs.into_iter().flatten() {
                        b.push(tp(s, &ty, &TermPattern::NamedNode(c.clone())));
                    }
                }
            },
            TermPattern::Variable(_) => {
                let c = TermPattern::Variable(self.fresh());
                if let Table::Values(v) =
                    schema_table([&c, o], pairs(&self.s.sup_class), |_| true, admit)?
                {
                    b.push(join(tp(s, &ty, &c), v));
                }
            }
            _ => {}
        }
        let classes_for = |p: &NamedNode, classes: &Set| {
            admit(0)?;
            if self.call(p) {
                return Ok(Table::Empty);
            }
            // The triple pattern, fresh variable and surrounding union branch.
            admit(1024 + p.as_str().len())?;
            schema_table(
                [o],
                classes.iter().flat_map(|c| self.s.sup_inc(c)).map(|c| [c]),
                |_| true,
                admit,
            )
        };
        // domains: s p ?y
        for (p, classes) in &self.s.domain {
            match classes_for(p, classes)? {
                Table::Empty => {}
                Table::Unit => {
                    let y = TermPattern::Variable(self.fresh());
                    b.push(tp(s, p, &y));
                }
                Table::Values(v) => {
                    let y = TermPattern::Variable(self.fresh());
                    b.push(join(tp(s, p, &y), v));
                }
            }
        }
        // ranges: ?y p s
        let literal_s = matches!(s, TermPattern::Literal(_));
        if literal_range || !literal_s {
            for (p, classes) in &self.s.range {
                let tab = classes_for(p, classes)?;
                if matches!(tab, Table::Empty) {
                    continue;
                }
                let y = TermPattern::Variable(self.fresh());
                let mut pat = tp(&y, p, s);
                if let (false, TermPattern::Variable(v)) = (literal_range, s) {
                    pat = GraphPattern::Filter {
                        expr: Expression::Not(Box::new(Expression::FunctionCall(
                            Function::IsLiteral,
                            vec![Expression::Variable(v.clone())],
                        ))),
                        inner: Box::new(pat),
                    };
                }
                match tab {
                    Table::Empty => unreachable!(),
                    Table::Unit => b.push(pat),
                    Table::Values(v) => b.push(join(pat, v)),
                }
            }
        }
        if subproperties && self.s.has_classes() {
            for (q, sups) in &self.s.sup_prop {
                if sups.contains(&ty) && !self.call(q) {
                    b.push(tp(s, q, o));
                }
            }
        }
        Ok(b)
    }

    /// Answers of `s ?p o`, by Jena's shapes: a constant subject, a constant object, or
    /// neither.
    fn any_predicate(
        &self,
        s: &TermPattern,
        pv: &Variable,
        o: &TermPattern,
        subject_bound: bool,
        admit: &dyn Fn(usize) -> Result<()>,
    ) -> Result<Vec<GraphPattern>> {
        let p = TermPattern::Variable(pv.clone());
        let mut b = vec![GraphPattern::Bgp {
            patterns: vec![TriplePattern {
                subject: s.clone(),
                predicate: NamedNodePattern::Variable(pv.clone()),
                object: o.clone(),
            }],
        }];
        // superproperties of stored predicates (from a constant subject, Jena applies
        // them only when the schema has a class hierarchy)
        if !subject_bound || self.s.has_classes() {
            let q = self.fresh();
            let pat = GraphPattern::Bgp {
                patterns: vec![TriplePattern {
                    subject: s.clone(),
                    predicate: NamedNodePattern::Variable(q.clone()),
                    object: o.clone(),
                }],
            };
            if let Table::Values(v) = schema_table(
                [&TermPattern::Variable(q), &p],
                pairs(&self.s.sup_prop),
                |[a, b]| !self.call(a) && !self.call(b),
                admit,
            )? {
                b.push(join(pat, v));
            }
        }
        // derived types, under rdf:type (and, unless the subject is a constant, its
        // superproperties)
        let (literal_range, subproperties) = if subject_bound {
            (false, false)
        } else if is_var(o) {
            (false, true)
        } else {
            (true, false)
        };
        // a registered `rdf:type` is a call, which no type branch may add
        let types = if self.call(&TYPE.into_owned()) {
            Vec::new()
        } else {
            self.types(s, o, false, literal_range, subproperties, admit)?
        };
        let mut preds = vec![TYPE.into_owned()];
        if !subject_bound {
            preds.extend(
                RdfsSchema::get(&self.s.sup_prop, TYPE)
                    .into_iter()
                    .flatten()
                    .filter(|q| !self.call(q))
                    .cloned(),
            );
        }
        for t in types {
            admit(256)?;
            let g = if preds.len() == 1 {
                GraphPattern::Extend {
                    inner: Box::new(t),
                    variable: pv.clone(),
                    expression: Expression::NamedNode(preds[0].clone()),
                }
            } else {
                match with_table(t, &[&p], preds.iter().map(|x| vec![x.clone()])) {
                    Some(g) => g,
                    None => continue,
                }
            };
            b.push(g);
        }
        Ok(b)
    }

    /// Whether a path's answers can change: at the top (`top`), through its links and
    /// negated property sets; inside `*`, `+` and `?`, through links with subproperties.
    /// Inside `multi(…)` and `shortest(…)` this answers for the path that `plan::counted`
    /// or `plan::connected` makes, by `closures`, without making it. A change to either
    /// must change this.
    fn path_changes(&self, path: &PropertyPathExpression, top: bool, closures: Closures) -> bool {
        use PropertyPathExpression as P;
        match path {
            P::NamedNode(p) => {
                if self.call(p)
                    || p.as_ref() == rdfs::SUB_CLASS_OF
                    || p.as_ref() == rdfs::SUB_PROPERTY_OF
                {
                    false
                } else if p.as_ref() == TYPE {
                    top && !self.s.only_properties()
                } else {
                    self.has_subproperties(p)
                }
            }
            P::NegatedPropertySet(_) => top,
            P::Reverse(x) => self.path_changes(x, top, closures),
            P::Sequence(a, b) | P::Alternative(a, b) => {
                self.path_changes(a, top, closures) || self.path_changes(b, top, closures)
            }
            // counted, `p?` is the short range `p{0,1}`
            P::ZeroOrOne(x) => {
                self.path_changes(x, top && matches!(closures, Closures::Counted), closures)
            }
            P::ZeroOrMore(x) | P::OneOrMore(x) => self.path_changes(x, false, closures),
            // a set form inside `shortest(…)` is dropped, and inside `multi(…)` it stays
            // as written
            P::Distinct(x) => {
                let inside = match closures {
                    Closures::Connected => Closures::Connected,
                    Closures::Written | Closures::Counted => Closures::Written,
                };
                self.path_changes(x, top, inside)
            }
            P::Shortest(x) => self.path_changes(x, top, Closures::Connected),
            P::Multi(x) => {
                let inside = match closures {
                    Closures::Connected => Closures::Connected,
                    Closures::Written | Closures::Counted => Closures::Counted,
                };
                self.path_changes(x, top, inside)
            }
            // a short range is rewritten as its sequences, so its links count as at the
            // top; connected, `p{n,}` starts with the range `p{n}`
            P::Range { path: x, min, max } => {
                let steps = match (max, closures) {
                    (None, Closures::Connected) if *min >= 2 => Some(*min),
                    _ => *max,
                };
                self.path_changes(x, top && steps.is_some_and(|m| m <= RANGE_UNROLL), closures)
            }
        }
    }

    /// A path pattern over stored triples. Sequences, alternatives and inverses are split
    /// into triple patterns; inside `*`, `+` and `?`, a link becomes the alternative of
    /// it and its subproperties. An ARQ range of at most [`RANGE_UNROLL`] steps becomes
    /// the union of its sequences, so that each entailed link counts once; inside a
    /// longer range, a link that holds through a property and its subproperty counts
    /// twice. Each part is admitted before it is made.
    fn path(
        &self,
        s: &TermPattern,
        path: &PropertyPathExpression,
        o: &TermPattern,
    ) -> Result<GraphPattern> {
        use PropertyPathExpression as P;
        // the pattern, fresh variable and surrounding projection or union branch
        self.admit(1024)?;
        if let P::NamedNode(_) | P::NegatedPropertySet(_) = path {
            self.admit(path_bytes(|layout| layout.path(path))?)?;
        }
        Ok(match path {
            // a path link reads stored triples, also of a registered property, which
            // as a triple pattern would be a call
            P::NamedNode(p) if self.call(p) => GraphPattern::Path {
                subject: s.clone(),
                path: path.clone(),
                object: o.clone(),
            },
            P::NamedNode(p) => {
                let pred = NamedNodePattern::NamedNode(p.clone());
                self.triple(s, &pred, o).unwrap_or_else(|| tp(s, p, o))
            }
            P::Reverse(x) => self.path(o, x, s)?,
            P::Sequence(a, b) => {
                let v = TermPattern::Variable(self.fresh());
                let mut vars = Vec::new();
                collect_vars(s, &mut vars);
                collect_vars(o, &mut vars);
                vars.dedup();
                GraphPattern::Project {
                    inner: Box::new(join(self.path(s, a, &v)?, self.path(&v, b, o)?)),
                    variables: dedup(vars),
                }
            }
            P::Alternative(a, b) => GraphPattern::Union {
                left: Box::new(self.path(s, a, o)?),
                right: Box::new(self.path(s, b, o)?),
            },
            // the pairs of the rewritten path, each once
            P::Distinct(x) | P::Shortest(x) => {
                let (_reached_charge, reached) = if matches!(path, P::Shortest(_)) {
                    let held = self.hold(|layout| layout.connected_path(x))?;
                    (held, Some(super::plan::connected(x)))
                } else {
                    (None, None)
                };
                let x = reached.as_ref().unwrap_or(x);
                let mut vars = Vec::new();
                collect_vars(s, &mut vars);
                collect_vars(o, &mut vars);
                GraphPattern::Distinct {
                    inner: Box::new(GraphPattern::Project {
                        inner: Box::new(self.path(s, x, o)?),
                        variables: dedup(vars),
                    }),
                }
            }
            P::Multi(x) => {
                // counted closures have the same layout
                let _counted = self.hold(|layout| layout.path(x))?;
                self.path(s, &super::plan::counted(x), o)?
            }
            P::NegatedPropertySet(list) => {
                let f = self.fresh();
                let pred = NamedNodePattern::Variable(f.clone());
                let inner = self
                    .triple(s, &pred, o)
                    .unwrap_or_else(|| GraphPattern::Bgp {
                        patterns: vec![TriplePattern {
                            subject: s.clone(),
                            predicate: pred,
                            object: o.clone(),
                        }],
                    });
                let mut vars = Vec::new();
                collect_vars(s, &mut vars);
                collect_vars(o, &mut vars);
                GraphPattern::Project {
                    inner: Box::new(GraphPattern::Filter {
                        expr: Expression::Not(Box::new(Expression::In(
                            Box::new(Expression::Variable(f)),
                            list.iter().cloned().map(Expression::NamedNode).collect(),
                        ))),
                        inner: Box::new(inner),
                    }),
                    variables: dedup(vars),
                }
            }
            P::Range {
                path: x,
                min,
                max: Some(max),
            } if *max <= RANGE_UNROLL => {
                let branches = (*min..=*max)
                    .map(|k| match k {
                        0 => {
                            self.admit(path_bytes(|layout| layout.path(path))?)?;
                            Ok(GraphPattern::Path {
                                subject: s.clone(),
                                path: P::Range {
                                    path: x.clone(),
                                    min: 0,
                                    max: Some(0),
                                },
                                object: o.clone(),
                            })
                        }
                        k => {
                            let _steps = self.hold(|layout| {
                                (0..k).try_for_each(|_| {
                                    layout.slots::<P>(2)?;
                                    layout.path(x)
                                })
                            })?;
                            let mut seq = (**x).clone();
                            for _ in 1..k {
                                seq = P::Sequence(Box::new(seq), x.clone());
                            }
                            self.path(s, &seq, o)
                        }
                    })
                    .collect::<Result<_>>()?;
                union(branches)
            }
            P::ZeroOrMore(_) | P::OneOrMore(_) | P::ZeroOrOne(_) | P::Range { .. } => {
                GraphPattern::Path {
                    subject: s.clone(),
                    path: self.links(path)?,
                    object: o.clone(),
                }
            }
        })
    }

    /// A path with each link that has subproperties replaced by the alternative of the
    /// link and its subproperties. Each node is admitted before it is made.
    fn links(&self, path: &PropertyPathExpression) -> Result<PropertyPathExpression> {
        use PropertyPathExpression as P;
        let b = |x: &P| self.links(x).map(Box::new);
        self.admit(size_of::<P>() as u64)?;
        if let P::NamedNode(_) | P::NegatedPropertySet(_) = path {
            self.admit(path_bytes(|layout| layout.path(path))?)?;
        }
        Ok(match path {
            P::NamedNode(p) => {
                let mut out = P::NamedNode(p.clone());
                if p.as_ref() != TYPE
                    && p.as_ref() != rdfs::SUB_CLASS_OF
                    && p.as_ref() != rdfs::SUB_PROPERTY_OF
                    && !self.call(p)
                {
                    for q in RdfsSchema::get(&self.s.sub_prop, p.as_ref())
                        .into_iter()
                        .flatten()
                        .filter(|q| !self.call(q))
                    {
                        self.admit((2 * size_of::<P>() + q.as_str().len()) as u64)?;
                        out = P::Alternative(Box::new(out), Box::new(P::NamedNode(q.clone())));
                    }
                }
                out
            }
            P::NegatedPropertySet(_) => path.clone(),
            P::Reverse(x) => P::Reverse(b(x)?),
            P::Sequence(x, y) => P::Sequence(b(x)?, b(y)?),
            P::Alternative(x, y) => P::Alternative(b(x)?, b(y)?),
            P::ZeroOrMore(x) => P::ZeroOrMore(b(x)?),
            P::OneOrMore(x) => P::OneOrMore(b(x)?),
            P::ZeroOrOne(x) => P::ZeroOrOne(b(x)?),
            P::Range { path, min, max } => P::Range {
                path: b(path)?,
                min: *min,
                max: *max,
            },
            P::Distinct(x) => P::Distinct(b(x)?),
            P::Multi(x) => P::Multi(b(x)?),
            P::Shortest(x) => P::Shortest(b(x)?),
        })
    }
}

/// The bytes that `measure` adds to an unlimited layout.
fn path_bytes(measure: impl FnOnce(&mut Layout<'_>) -> Result<()>) -> Result<u64> {
    let mut layout = Layout::unchecked(false);
    measure(&mut layout)?;
    Ok(layout.bytes())
}

/// The longest ARQ path range rewritten as the union of its sequences (see
/// [`Rewriter::path`]).
const RANGE_UNROLL: u64 = 8;

/// One rewritten triple pattern before placement in a BGP's driving join or as a
/// `FILTER EXISTS` probe.
struct RewrittenTriple {
    /// Distinct variables of the original triple pattern, in order of appearance.
    vars: Vec<Variable>,
    /// Repeated-variable equalities introduced while renaming duplicates.
    eqs: Vec<(Variable, Variable)>,
    /// Branches whose union answers the triple pattern over stored triples.
    branches: Vec<GraphPattern>,
    /// Whether the predicate is `rdf:type`.
    is_type: bool,
    /// Whether the pattern can be evaluated as `FILTER EXISTS` when all its variables
    /// are already bound (constant predicate, no quoted triple terms).
    can_exists: bool,
    /// Whether the pattern has a constant subject or a constant non-`rdf:type` object.
    has_const_endpoint: bool,
}

impl RewrittenTriple {
    /// Selectivity ordering key: constant-endpoint non-type patterns first, then
    /// fewer variables and fewer union branches.
    fn selectivity_key(&self) -> (bool, bool, usize, usize) {
        (
            !self.has_const_endpoint,
            self.is_type,
            self.vars.len(),
            self.branches.len(),
        )
    }

    /// Wrap the branches in `Distinct(Project(...))`, preserving per-triple set
    /// semantics and repeated-variable equalities.
    fn into_distinct(self) -> GraphPattern {
        let mut all = self.vars.clone();
        all.extend(self.eqs.iter().map(|(_, f)| f.clone()));
        let mut g = GraphPattern::Distinct {
            inner: Box::new(GraphPattern::Project {
                inner: Box::new(union(self.branches)),
                variables: all,
            }),
        };
        if !self.eqs.is_empty() {
            let cond = self
                .eqs
                .into_iter()
                .map(|(a, b)| {
                    Expression::SameTerm(
                        Box::new(Expression::Variable(a)),
                        Box::new(Expression::Variable(b)),
                    )
                })
                .reduce(|c, e| Expression::And(Box::new(c), Box::new(e)))
                .expect("a repeated variable");
            g = GraphPattern::Project {
                inner: Box::new(GraphPattern::Filter {
                    expr: cond,
                    inner: Box::new(g),
                }),
                variables: self.vars,
            };
        }
        g
    }

    /// Build `EXISTS { ... }` for a pattern whose variables are already certainly bound.
    /// Existential evaluation preserves per-triple set semantics without materializing
    /// or deduplicating the full branch union.
    fn into_exists_expr(self) -> Expression {
        let mut inner = union(self.branches);
        if !self.eqs.is_empty() {
            let cond = self
                .eqs
                .into_iter()
                .map(|(a, b)| {
                    Expression::SameTerm(
                        Box::new(Expression::Variable(a)),
                        Box::new(Expression::Variable(b)),
                    )
                })
                .reduce(|c, e| Expression::And(Box::new(c), Box::new(e)))
                .expect("a repeated variable");
            inner = GraphPattern::Filter {
                expr: cond,
                inner: Box::new(inner),
            };
        }
        Expression::Exists(Box::new(inner))
    }
}

fn is_var(t: &TermPattern) -> bool {
    matches!(t, TermPattern::Variable(_) | TermPattern::BlankNode(_))
}

fn is_type_pred(p: &NamedNodePattern) -> bool {
    matches!(p, NamedNodePattern::NamedNode(pn) if pn.as_ref() == TYPE)
}

fn triple_has_const_endpoint(t: &TriplePattern) -> bool {
    !is_var(&t.subject) || (!is_type_pred(&t.predicate) && !is_var(&t.object))
}

fn collect_triple_vars(t: &TriplePattern, out: &mut Vec<Variable>) {
    collect_vars(&t.subject, out);
    if let NamedNodePattern::Variable(v) = &t.predicate
        && !out.contains(v)
    {
        out.push(v.clone());
    }
    collect_vars(&t.object, out);
}

/// Whether `iri` names a built-in property function whose evaluation depends on bound
/// inputs rather than plain triple matching (ARQ's `list:`/`apf:` library, `rdfs:member`,
/// text/vector/hybrid/cache search, and spatial property functions).
fn is_builtin_pf(iri: &str) -> bool {
    super::arqpf::PfKind::of(iri).is_some()
        || iri == super::arqpf::RDFS_MEMBER
        || iri == super::textpf::TEXT_QUERY
        || iri == super::textpf::TEXT_ENTITY
        || iri == crate::vector::VECTOR_SEARCH
        || iri == super::hybrid::HYBRID_SEARCH
        || iri == super::svcfn::CACHE_LS
        || iri == super::georewrite::SPATIAL_EQUALS
        || crate::geo::SpatialPfKind::from_iri(iri).is_some()
}

/// Whether `gp` mentions any built-in property function predicate (directly in a BGP or
/// as a constant in a `VALUES` table).
fn has_builtin_pf(gp: &GraphPattern) -> bool {
    use GraphPattern as G;
    match gp {
        G::Bgp { patterns } => patterns.iter().any(|t| match &t.predicate {
            NamedNodePattern::NamedNode(p) => is_builtin_pf(p.as_str()),
            NamedNodePattern::Variable(_) => false,
        }),
        G::Values { bindings, .. } => bindings.iter().any(|row| {
            row.iter().any(
                |cell| matches!(cell, Some(GroundTerm::NamedNode(n)) if is_builtin_pf(n.as_str())),
            )
        }),
        G::Join { left, right }
        | G::Lateral { left, right }
        | G::Union { left, right }
        | G::Minus { left, right }
        | G::SemiJoin { left, right }
        | G::AntiJoin { left, right }
        | G::LeftJoin { left, right, .. } => has_builtin_pf(left) || has_builtin_pf(right),
        G::Filter { inner, .. }
        | G::Extend { inner, .. }
        | G::Assign { inner, .. }
        | G::Unfold { inner, .. }
        | G::Graph { inner, .. }
        | G::Project { inner, .. }
        | G::Distinct { inner }
        | G::Reduced { inner }
        | G::Slice { inner, .. }
        | G::OrderBy { inner, .. }
        | G::Group { inner, .. } => has_builtin_pf(inner),
        G::Path { .. } | G::Service { .. } => false,
    }
}

/// Collect every variable name occurring anywhere in `gp` (patterns, projections,
/// groupings, expressions, values, and named-graph/service positions).
fn collect_all_var_names(gp: &GraphPattern, out: &mut HashSet<String>) {
    fn term(t: &TermPattern, out: &mut HashSet<String>) {
        match t {
            TermPattern::Variable(v) => {
                out.insert(v.as_str().to_string());
            }
            TermPattern::Triple(tr) => {
                term(&tr.subject, out);
                if let NamedNodePattern::Variable(v) = &tr.predicate {
                    out.insert(v.as_str().to_string());
                }
                term(&tr.object, out);
            }
            _ => {}
        }
    }
    fn expr(e: &Expression, out: &mut HashSet<String>) {
        use Expression as E;
        match e {
            E::Variable(v) | E::Bound(v) => {
                out.insert(v.as_str().to_string());
            }
            E::Exists(p) => collect_all_var_names(p, out),
            E::Or(a, b)
            | E::And(a, b)
            | E::Equal(a, b)
            | E::SameTerm(a, b)
            | E::Greater(a, b)
            | E::GreaterOrEqual(a, b)
            | E::Less(a, b)
            | E::LessOrEqual(a, b)
            | E::Add(a, b)
            | E::Subtract(a, b)
            | E::Multiply(a, b)
            | E::Divide(a, b) => {
                expr(a, out);
                expr(b, out);
            }
            E::In(a, l) => {
                expr(a, out);
                for x in l {
                    expr(x, out);
                }
            }
            E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => expr(a, out),
            E::If(a, b, c) => {
                expr(a, out);
                expr(b, out);
                expr(c, out);
            }
            E::Coalesce(l) | E::FunctionCall(_, l) => {
                for x in l {
                    expr(x, out);
                }
            }
            E::NamedNode(_) | E::Literal(_) => {}
        }
    }
    use GraphPattern as G;
    match gp {
        G::Bgp { patterns } => {
            for t in patterns {
                term(&t.subject, out);
                if let NamedNodePattern::Variable(v) = &t.predicate {
                    out.insert(v.as_str().to_string());
                }
                term(&t.object, out);
            }
        }
        G::Path {
            subject, object, ..
        } => {
            term(subject, out);
            term(object, out);
        }
        G::Join { left, right }
        | G::Lateral { left, right }
        | G::Union { left, right }
        | G::Minus { left, right }
        | G::SemiJoin { left, right }
        | G::AntiJoin { left, right } => {
            collect_all_var_names(left, out);
            collect_all_var_names(right, out);
        }
        G::LeftJoin {
            left,
            right,
            expression,
        } => {
            collect_all_var_names(left, out);
            collect_all_var_names(right, out);
            if let Some(e) = expression {
                expr(e, out);
            }
        }
        G::Filter { expr: e, inner } => {
            expr(e, out);
            collect_all_var_names(inner, out);
        }
        G::Extend {
            inner,
            variable,
            expression,
        }
        | G::Assign {
            inner,
            variable,
            expression,
        } => {
            out.insert(variable.as_str().to_string());
            expr(expression, out);
            collect_all_var_names(inner, out);
        }
        G::Unfold {
            inner,
            expression,
            variable,
            second,
        } => {
            out.insert(variable.as_str().to_string());
            if let Some(sec) = second {
                out.insert(sec.as_str().to_string());
            }
            expr(expression, out);
            collect_all_var_names(inner, out);
        }
        G::Graph { name, inner } | G::Service { name, inner, .. } => {
            if let NamedNodePattern::Variable(v) = name {
                out.insert(v.as_str().to_string());
            }
            collect_all_var_names(inner, out);
        }
        G::Project { inner, variables } => {
            for v in variables {
                out.insert(v.as_str().to_string());
            }
            collect_all_var_names(inner, out);
        }
        G::Distinct { inner } | G::Reduced { inner } | G::Slice { inner, .. } => {
            collect_all_var_names(inner, out);
        }
        G::OrderBy { inner, expression } => {
            for o in expression {
                match o {
                    OrderExpression::Asc(e) | OrderExpression::Desc(e) => expr(e, out),
                }
            }
            collect_all_var_names(inner, out);
        }
        G::Group {
            inner,
            variables,
            aggregates,
        } => {
            for v in variables {
                out.insert(v.as_str().to_string());
            }
            for (v, a) in aggregates {
                out.insert(v.as_str().to_string());
                match a {
                    AggregateExpression::CountSolutions { .. } => {}
                    AggregateExpression::FunctionCall { expr: e, .. } => expr(e, out),
                    AggregateExpression::Call { args, .. } => {
                        for e in args {
                            expr(e, out);
                        }
                    }
                    AggregateExpression::Fold {
                        expr: e,
                        value,
                        order,
                        ..
                    } => {
                        expr(e, out);
                        if let Some(val) = value {
                            expr(val, out);
                        }
                        for o in order {
                            match o {
                                OrderExpression::Asc(oe) | OrderExpression::Desc(oe) => {
                                    expr(oe, out)
                                }
                            }
                        }
                    }
                }
            }
            collect_all_var_names(inner, out);
        }
        G::Values { variables, .. } => {
            for v in variables {
                out.insert(v.as_str().to_string());
            }
        }
    }
}

fn tp(s: &TermPattern, p: &NamedNode, o: &TermPattern) -> GraphPattern {
    GraphPattern::Bgp {
        patterns: vec![TriplePattern {
            subject: s.clone(),
            predicate: NamedNodePattern::NamedNode(p.clone()),
            object: o.clone(),
        }],
    }
}

fn join(l: GraphPattern, r: GraphPattern) -> GraphPattern {
    GraphPattern::Join {
        left: Box::new(l),
        right: Box::new(r),
    }
}

fn union(branches: Vec<GraphPattern>) -> GraphPattern {
    // A schema can contribute thousands of domain and range branches. Keep
    // flattening and dropping the tree logarithmic in stack depth, and
    // consume the branches in order without allocating intermediate vectors.
    fn balanced(it: &mut std::vec::IntoIter<GraphPattern>, len: usize) -> GraphPattern {
        match len {
            0 => GraphPattern::Values {
                variables: Vec::new(),
                bindings: Vec::new(),
            },
            1 => it.next().expect("one remaining branch"),
            _ => {
                let mid = len / 2;
                GraphPattern::Union {
                    left: Box::new(balanced(it, mid)),
                    right: Box::new(balanced(it, len - mid)),
                }
            }
        }
    }
    let len = branches.len();
    balanced(&mut branches.into_iter(), len)
}

/// `pattern` joined with a table whose columns are `cols`: a constant column keeps the
/// rows that hold it there, a variable column binds it. `None` when no row is left.
fn with_table(
    pattern: GraphPattern,
    cols: &[&TermPattern],
    rows: impl Iterator<Item = Vec<NamedNode>>,
) -> Option<GraphPattern> {
    match table(cols, rows) {
        Table::Empty => None,
        Table::Unit => Some(pattern),
        Table::Values(v) => Some(join(pattern, v)),
    }
}

/// Consume schema rows by reference. The virtual link has distinct variable
/// columns, so deduplicate borrowed rows before cloning terms into VALUES.
/// The ordinary rewrite can also have constants, which need table's unification.
fn schema_table<'a, const N: usize>(
    cols: [&TermPattern; N],
    rows: impl Iterator<Item = [&'a NamedNode; N]>,
    keep: impl Fn([&NamedNode; N]) -> bool,
    admit: &dyn Fn(usize) -> Result<()>,
) -> Result<Table> {
    let mut variables = Vec::new();
    for col in cols {
        let TermPattern::Variable(v) = col else {
            return Ok(table(
                &cols,
                rows.filter(|r| keep(*r))
                    .map(|row| row.into_iter().cloned().collect()),
            ));
        };
        variables.push(v.clone());
    }
    let mut unique = BTreeSet::new();
    for row in rows {
        admit(0)?;
        if keep(row) && !unique.contains(&row) {
            // B-tree storage plus the binding vector and its cells. Both
            // collections coexist while the sorted rows are converted.
            admit(96 + size_of::<Vec<Option<GroundTerm>>>() + N * size_of::<Option<GroundTerm>>())?;
            unique.insert(row);
        }
    }
    if unique.is_empty() {
        return Ok(Table::Empty);
    }
    let mut bindings = Vec::with_capacity(unique.len());
    for row in unique {
        admit(row.iter().map(|n| n.as_str().len()).sum())?;
        bindings.push(
            row.into_iter()
                .map(|n| Some(GroundTerm::NamedNode(n.clone())))
                .collect(),
        );
    }
    Ok(Table::Values(GraphPattern::Values {
        variables,
        bindings,
    }))
}

fn table(cols: &[&TermPattern], rows: impl Iterator<Item = Vec<NamedNode>>) -> Table {
    let mut variables: Vec<Variable> = Vec::new();
    let mut slot: Vec<Option<usize>> = Vec::new();
    for c in cols {
        match c {
            TermPattern::Variable(v) => match variables.iter().position(|x| x == v) {
                Some(i) => slot.push(Some(i)),
                None => {
                    variables.push(v.clone());
                    slot.push(Some(variables.len() - 1));
                }
            },
            TermPattern::NamedNode(_) => slot.push(None),
            // a class or property is an IRI: no row holds a literal, blank node or
            // triple term
            _ => return Table::Empty,
        }
    }
    let mut out: BTreeSet<Vec<NamedNode>> = BTreeSet::new();
    'rows: for row in rows {
        let mut bound: Vec<Option<NamedNode>> = vec![None; variables.len()];
        for (i, x) in row.into_iter().enumerate() {
            match (cols[i], slot[i]) {
                (TermPattern::NamedNode(n), None) if *n != x => continue 'rows,
                (_, None) => {}
                (_, Some(j)) => match &bound[j] {
                    Some(y) if *y != x => continue 'rows,
                    _ => bound[j] = Some(x),
                },
            }
        }
        out.insert(bound.into_iter().map(|b| b.expect("bound")).collect());
    }
    if out.is_empty() {
        return Table::Empty;
    }
    if variables.is_empty() {
        return Table::Unit;
    }
    Table::Values(GraphPattern::Values {
        variables,
        bindings: out
            .into_iter()
            .map(|r| {
                r.into_iter()
                    .map(|n| Some(GroundTerm::NamedNode(n)))
                    .collect()
            })
            .collect(),
    })
}

fn collect_vars(t: &TermPattern, out: &mut Vec<Variable>) {
    match t {
        TermPattern::Variable(v) => {
            if !out.contains(v) {
                out.push(v.clone());
            }
        }
        TermPattern::Triple(t) => {
            collect_vars(&t.subject, out);
            if let NamedNodePattern::Variable(v) = &t.predicate
                && !out.contains(v)
            {
                out.push(v.clone());
            }
            collect_vars(&t.object, out);
        }
        _ => {}
    }
}

fn dedup(mut v: Vec<Variable>) -> Vec<Variable> {
    let mut seen = Vec::new();
    v.retain(|x| {
        if seen.contains(x) {
            false
        } else {
            seen.push(x.clone());
            true
        }
    });
    v
}

/// Turn the blank nodes of every pattern that [`Rewriter::walk`] rewrites into variables,
/// those of an `EXISTS` in any expression included. A remote endpoint answers SERVICE, so
/// its pattern stays as written.
fn blank_to_var(gp: &mut GraphPattern) {
    use super::walk::{AlgebraMut, Visit, rewrite_algebra};
    use GraphPattern as G;
    fn term(t: &mut TermPattern) {
        match t {
            TermPattern::BlankNode(b) => {
                *t = TermPattern::Variable(Variable::new_unchecked(format!(
                    "{BLANK_PREFIX}{}",
                    b.as_str()
                )));
            }
            TermPattern::Triple(tr) => {
                term(&mut tr.subject);
                term(&mut tr.object);
            }
            TermPattern::NamedNode(_) | TermPattern::Literal(_) | TermPattern::Variable(_) => {}
        }
    }
    rewrite_algebra(AlgebraMut::Pattern(gp), &mut |item| {
        match item {
            AlgebraMut::Pattern(G::Service { .. }) => return Visit::SkipChildren,
            AlgebraMut::Pattern(G::Bgp { patterns }) => {
                for t in patterns {
                    term(&mut t.subject);
                    term(&mut t.object);
                }
            }
            AlgebraMut::Pattern(G::Path {
                subject, object, ..
            }) => {
                term(subject);
                term(object);
            }
            AlgebraMut::Pattern(_) | AlgebraMut::Expr(_) => {}
        }
        Visit::Continue
    });
}

/// The prefix of the variables that stand for the query's blank nodes after the rewrite.
/// SPARQL variable names cannot contain `-`, so no query can write one.
const BLANK_PREFIX: &str = "__rdfs-b_";

/// The label of a blank node of the query, written or renamed by the rewrite, so that a
/// registered call's list argument is still read as the list the query wrote.
pub(crate) fn list_node(t: &TermPattern) -> Option<&str> {
    match t {
        TermPattern::BlankNode(b) => Some(b.as_str()),
        TermPattern::Variable(v) => v.as_str().strip_prefix(BLANK_PREFIX),
        _ => None,
    }
}

/// Which patterns of a basic graph pattern are registered calls or the cells of their
/// list arguments: the `rdf:first` and `rdf:rest` patterns of the blank nodes reached
/// from a list-shaped argument through `rdf:rest`.
fn call_group(
    calls: Option<&super::extensions::ExtensionRegistry>,
    patterns: &[TriplePattern],
) -> Vec<bool> {
    use super::extensions::ArgumentShape;
    let mut group = vec![false; patterns.len()];
    let Some(r) = calls else {
        return group;
    };
    let mut heads: Vec<&str> = Vec::new();
    for (t, g) in patterns.iter().zip(group.iter_mut()) {
        let NamedNodePattern::NamedNode(p) = &t.predicate else {
            continue;
        };
        let Some(d) = r.property(p.as_str()) else {
            continue;
        };
        *g = true;
        for (x, shape) in [(&t.subject, &d.subject), (&t.object, &d.object)] {
            if matches!(shape, ArgumentShape::List(_))
                && let Some(head) = list_node(x)
            {
                heads.push(head);
            }
        }
    }
    if heads.is_empty() {
        return group;
    }
    // A cell may itself be a call when `rdf:first` or `rdf:rest` is registered, so the
    // walk tracks the cells it has visited apart from the group.
    let mut visited = vec![false; patterns.len()];
    loop {
        let mut grew = false;
        for (i, t) in patterns.iter().enumerate() {
            let NamedNodePattern::NamedNode(p) = &t.predicate else {
                continue;
            };
            let (first, rest) = (p.as_ref() == rdf::FIRST, p.as_ref() == rdf::REST);
            if visited[i] || !(first || rest) {
                continue;
            }
            if list_node(&t.subject).is_some_and(|b| heads.contains(&b)) {
                visited[i] = true;
                group[i] = true;
                grew = true;
                if rest && let Some(next) = list_node(&t.object) {
                    heads.push(next);
                }
            }
        }
        if !grew {
            return group;
        }
    }
}

#[cfg(test)]
mod control_tests {
    use super::*;

    #[test]
    fn closure_build_checks_controls_inside_hierarchy_traversal() {
        let triples: Vec<_> = (0..30)
            .map(|i| {
                Triple::new(
                    NamedNode::new(format!("http://ex.org/C{i}")).unwrap(),
                    rdfs::SUB_CLASS_OF.into_owned(),
                    NamedNode::new(format!("http://ex.org/C{}", i + 1)).unwrap(),
                )
            })
            .collect();
        let mut calls = 0;
        let e = RdfsSchema::from_triples_controlled(&triples, &mut || {
            calls += 1;
            if calls == 40 {
                Err(crate::Error::Cancelled)
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(matches!(e, crate::Error::Cancelled));
        assert_eq!(calls, 40);
        // A cancelled partial build never becomes a cached or complete schema.
        assert_eq!(RdfsSchema::from_triples(&triples).counts()[0], 30);
    }
}

#[cfg(test)]
mod bgp_rewrite_tests {
    use super::*;
    use crate::io::{RdfFormat, Source};
    use crate::sparql::{QueryOptions, query};
    use crate::store::{Store, StoreOptions};
    use oxrdf::{GraphName, NamedOrBlankNode, Quad};

    const UB: &str = "http://swat.cse.lehigh.edu/onto/univ-bench.owl#";
    const EX: &str = "http://example.org/";

    fn iri(base: &str, local: &str) -> NamedNode {
        NamedNode::new(format!("{base}{local}")).unwrap()
    }

    fn parse_where(sparql: &str) -> GraphPattern {
        let q = spargebra::SparqlParser::new().parse_query(sparql).unwrap();
        match q {
            spargebra::Query::Select { pattern, .. } => match pattern {
                GraphPattern::Project { inner, .. } => *inner,
                other => other,
            },
            _ => panic!("expected SELECT"),
        }
    }

    fn count_distinct(gp: &GraphPattern) -> usize {
        use GraphPattern as G;
        match gp {
            G::Distinct { inner } => 1 + count_distinct(inner),
            G::Join { left, right }
            | G::Lateral { left, right }
            | G::Union { left, right }
            | G::Minus { left, right }
            | G::SemiJoin { left, right }
            | G::AntiJoin { left, right }
            | G::LeftJoin { left, right, .. } => count_distinct(left) + count_distinct(right),
            G::Filter { inner, .. }
            | G::Extend { inner, .. }
            | G::Assign { inner, .. }
            | G::Unfold { inner, .. }
            | G::Graph { inner, .. }
            | G::Project { inner, .. }
            | G::Reduced { inner }
            | G::Slice { inner, .. }
            | G::OrderBy { inner, .. }
            | G::Group { inner, .. } => count_distinct(inner),
            G::Bgp { .. } | G::Path { .. } | G::Service { .. } | G::Values { .. } => 0,
        }
    }

    fn count_exists_filters(gp: &GraphPattern) -> usize {
        use GraphPattern as G;
        match gp {
            G::Filter { expr, inner } => {
                usize::from(matches!(expr, Expression::Exists(_))) + count_exists_filters(inner)
            }
            G::Join { left, right }
            | G::Lateral { left, right }
            | G::Union { left, right }
            | G::Minus { left, right }
            | G::SemiJoin { left, right }
            | G::AntiJoin { left, right }
            | G::LeftJoin { left, right, .. } => {
                count_exists_filters(left) + count_exists_filters(right)
            }
            G::Distinct { inner }
            | G::Extend { inner, .. }
            | G::Assign { inner, .. }
            | G::Unfold { inner, .. }
            | G::Graph { inner, .. }
            | G::Project { inner, .. }
            | G::Reduced { inner }
            | G::Slice { inner, .. }
            | G::OrderBy { inner, .. }
            | G::Group { inner, .. } => count_exists_filters(inner),
            G::Bgp { .. } | G::Path { .. } | G::Service { .. } | G::Values { .. } => 0,
        }
    }

    /// Build a LUBM-shaped RDFS schema (subClassOf, subPropertyOf, domain, range).
    fn lubm_schema() -> RdfsSchema {
        let mut t = Vec::new();
        let sc = |a: &str, b: &str| {
            Triple::new(
                iri(UB, a),
                rdfs::SUB_CLASS_OF.into_owned(),
                Term::NamedNode(iri(UB, b)),
            )
        };
        let sp = |a: &str, b: &str| {
            Triple::new(
                iri(UB, a),
                rdfs::SUB_PROPERTY_OF.into_owned(),
                Term::NamedNode(iri(UB, b)),
            )
        };
        let dom = |p: &str, c: &str| {
            Triple::new(
                iri(UB, p),
                rdfs::DOMAIN.into_owned(),
                Term::NamedNode(iri(UB, c)),
            )
        };
        let rng = |p: &str, c: &str| {
            Triple::new(
                iri(UB, p),
                rdfs::RANGE.into_owned(),
                Term::NamedNode(iri(UB, c)),
            )
        };
        for (a, b) in [
            ("UndergraduateStudent", "Student"),
            ("GraduateStudent", "Person"),
            ("ResearchAssistant", "Person"),
            ("GraduateCourse", "Course"),
            ("Article", "Publication"),
            ("Book", "Publication"),
            ("ConferencePaper", "Article"),
            ("JournalArticle", "Article"),
            ("FullProfessor", "Professor"),
            ("AssociateProfessor", "Professor"),
            ("AssistantProfessor", "Professor"),
            ("Professor", "Faculty"),
            ("Lecturer", "Faculty"),
            ("Faculty", "Employee"),
            ("Department", "Organization"),
            ("University", "Organization"),
            ("ResearchGroup", "Organization"),
        ] {
            t.push(sc(a, b));
        }
        for (a, b) in [
            ("headOf", "worksFor"),
            ("worksFor", "memberOf"),
            ("undergraduateDegreeFrom", "degreeFrom"),
        ] {
            t.push(sp(a, b));
        }
        for (p, c) in [
            ("advisor", "Person"),
            ("degreeFrom", "Person"),
            ("undergraduateDegreeFrom", "Person"),
            ("emailAddress", "Person"),
            ("publicationAuthor", "Publication"),
            ("teacherOf", "Faculty"),
        ] {
            t.push(dom(p, c));
        }
        for (p, c) in [
            ("advisor", "Professor"),
            ("degreeFrom", "University"),
            ("undergraduateDegreeFrom", "University"),
            ("publicationAuthor", "Person"),
            ("teacherOf", "Course"),
            ("hasAlumnus", "Person"),
        ] {
            t.push(rng(p, c));
        }
        RdfsSchema::from_triples(&t)
    }

    /// Materialize the per-graph RDFS closure of `quads` under `schema` (matching Jena's
    /// `MatchRDFS` semantics: subPropertyOf, subClassOf, domain, range + superclass closure).
    fn materialize_quads(quads: &[Quad], schema: &RdfsSchema) -> Vec<Quad> {
        use std::collections::{HashMap, HashSet};
        let mut by_graph: HashMap<GraphName, HashSet<(NamedOrBlankNode, NamedNode, Term)>> =
            HashMap::new();
        for q in quads {
            by_graph.entry(q.graph_name.clone()).or_default().insert((
                q.subject.clone(),
                q.predicate.clone(),
                q.object.clone(),
            ));
        }
        let ty = rdf::TYPE.into_owned();
        let mut out = Vec::new();
        for (g, triples) in by_graph {
            let mut closed = triples.clone();
            for (s, p, o) in &triples {
                // subPropertyOf (applied once from stored triples, matching MatchRDFS)
                if let Some(sups) = RdfsSchema::get(&schema.sup_prop, p.as_ref()) {
                    for sup in sups {
                        closed.insert((s.clone(), sup.clone(), o.clone()));
                    }
                }
                // subClassOf for stored rdf:type
                if p.as_ref() == rdf::TYPE
                    && let Term::NamedNode(c) = o
                    && let Some(sups) = RdfsSchema::get(&schema.sup_class, c.as_ref())
                {
                    for sup in sups {
                        closed.insert((s.clone(), ty.clone(), Term::NamedNode(sup.clone())));
                    }
                }
                // domain (with superclass closure)
                if let Some(doms) = RdfsSchema::get(&schema.domain, p.as_ref()) {
                    for c in schema.closed(doms) {
                        closed.insert((s.clone(), ty.clone(), Term::NamedNode(c)));
                    }
                }
                // range (with superclass closure, non-literal objects only)
                if let Some(rngs) = RdfsSchema::get(&schema.range, p.as_ref()) {
                    let obj_sub = match o {
                        Term::NamedNode(n) => Some(NamedOrBlankNode::NamedNode(n.clone())),
                        Term::BlankNode(b) => Some(NamedOrBlankNode::BlankNode(b.clone())),
                        _ => None,
                    };
                    if let Some(os) = obj_sub {
                        for c in schema.closed(rngs) {
                            closed.insert((os.clone(), ty.clone(), Term::NamedNode(c)));
                        }
                    }
                }
            }
            for (s, p, o) in closed {
                out.push(Quad::new(s, p, o, g.clone()));
            }
        }
        out
    }

    fn load_quads(quads: &[Quad]) -> Store {
        let store = Store::in_memory(StoreOptions {
            result_cache_bytes: 0,
            ..Default::default()
        });
        let mut nq = String::new();
        for q in quads {
            nq.push_str(&q.to_string());
            nq.push_str(" .\n");
        }
        store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        store
    }

    /// Execute `sparql` and return the exact sorted bag (multiset) of projected rows.
    fn eval_bag(store: &Store, sparql: &str, opts: &QueryOptions) -> Vec<Vec<Option<String>>> {
        let r = query(store.snapshot(), sparql, opts).unwrap();
        let mut rows: Vec<Vec<Option<String>>> = r
            .rows()
            .unwrap()
            .iter()
            .map(|row| {
                row.values()
                    .iter()
                    .map(|t| t.as_ref().map(ToString::to_string))
                    .collect()
            })
            .collect();
        rows.sort();
        rows
    }

    /// The blank nodes of a pattern become variables in every expression position, not
    /// only in those that a filter or a BIND holds.
    #[test]
    fn blank_nodes_become_variables_in_every_position() {
        use crate::sparql::walk::tests::{POSITIONS, pattern};
        for (text, patterns) in POSITIONS {
            let mut p = pattern(text);
            blank_to_var(&mut p);
            let shown = format!("{p:?}");
            assert!(!shown.contains("BlankNode"), "{text}: {shown}");
            assert_eq!(shown.matches(BLANK_PREFIX).count(), *patterns, "{text}");
        }
        // SERVICE keeps its text
        let mut p = pattern("SELECT * { SERVICE <urn:e> { ?s <urn:p> _:b1 } }");
        blank_to_var(&mut p);
        assert!(format!("{p:?}").contains("BlankNode"));
    }

    /// A blank node that joins two patterns of an EXISTS joins them wherever the EXISTS
    /// stands: `:x`, which `:a` reaches through the subproperty, has no `:k`.
    #[test]
    fn exists_joins_its_blank_nodes_in_order_by_and_aggregates() {
        let n = |name| iri(EX, name);
        let one = oxrdf::Literal::from(1);
        let schema = RdfsSchema::from_triples(&[Triple::new(
            n("q"),
            rdfs::SUB_PROPERTY_OF.into_owned(),
            n("p"),
        )]);
        let store = load_quads(&[
            Quad::new(n("a"), n("q"), n("x"), GraphName::DefaultGraph),
            Quad::new(n("y"), n("k"), one, GraphName::DefaultGraph),
            Quad::new(
                n("a"),
                n("v"),
                oxrdf::Literal::from(2),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                n("b"),
                n("v"),
                oxrdf::Literal::from(1),
                GraphName::DefaultGraph,
            ),
        ]);
        let opts = QueryOptions {
            rdfs: Some(Arc::new(RdfsOnRead::fixed(schema))),
            ..Default::default()
        };
        let e = "EXISTS { ?s ex:p _:b . _:b ex:k 1 }";
        let ordered = |q: &str| -> Vec<String> {
            query(store.snapshot(), &format!("PREFIX ex: <{EX}> {q}"), &opts)
                .unwrap()
                .rows()
                .unwrap()
                .iter()
                .map(|row| {
                    row.values()[0]
                        .as_ref()
                        .map_or("-".into(), |t| t.to_string())
                })
                .collect()
        };
        // no subject has the EXISTS, so ?o alone orders the rows
        assert!(ordered(&format!("SELECT ?s {{ ?s ex:v ?o FILTER {e} }}")).is_empty());
        assert_eq!(
            ordered(&format!("SELECT ?s {{ ?s ex:v ?o }} ORDER BY DESC({e}) ?o")),
            [n("b").to_string(), n("a").to_string()]
        );
        let sum = ordered(&format!(
            "SELECT (SUM(IF({e}, 1, 0)) AS ?n) {{ ?s ex:v ?o }}"
        ));
        assert!(sum[0].starts_with("\"0\""), "{sum:?}");
        for fold in [
            format!("FOLD(IF({e}, 9, ?o) ORDER BY ?o)"),
            format!("FOLD(?s, IF({e}, 9, ?o))"),
            format!("FOLD(?o ORDER BY DESC({e}) ?o)"),
        ] {
            let plain = fold.replace(e, "false");
            assert_eq!(
                ordered(&format!("SELECT ({fold} AS ?l) {{ ?s ex:v ?o }}")),
                ordered(&format!("SELECT ({plain} AS ?l) {{ ?s ex:v ?o }}")),
                "{fold}"
            );
        }
    }

    #[test]
    fn jena_applies_domain_and_range_only_to_stored_predicates() {
        let n = |name| iri(EX, name);
        let schema = RdfsSchema::from_triples(&[
            Triple::new(n("sub"), rdfs::SUB_PROPERTY_OF.into_owned(), n("p")),
            Triple::new(n("p"), rdfs::DOMAIN.into_owned(), n("D")),
            Triple::new(n("p"), rdfs::RANGE.into_owned(), n("R")),
        ]);
        let store = load_quads(&[
            Quad::new(n("a"), n("sub"), n("b"), GraphName::DefaultGraph),
            Quad::new(n("c"), n("p"), n("d"), GraphName::DefaultGraph),
        ]);
        let opts = QueryOptions {
            rdfs: Some(Arc::new(RdfsOnRead::fixed(schema))),
            ..Default::default()
        };
        for (pattern, expected) in [
            ("?x ex:p ?y", vec!["a", "c"]),
            ("?x a ex:D", vec!["c"]),
            ("?x a ex:R", vec!["d"]),
        ] {
            let q = format!("PREFIX ex: <{EX}> SELECT ?x {{ {pattern} }}");
            assert_eq!(
                eval_bag(&store, &q, &opts),
                expected
                    .into_iter()
                    .map(|x| vec![Some(n(x).to_string())])
                    .collect::<Vec<_>>(),
                "{q}"
            );
        }
    }

    #[test]
    fn leaf_classes_stay_in_bgp_and_bound_types_become_exists_probes() {
        let s = lubm_schema();
        let pfx = format!(
            "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>\nPREFIX ub: <{UB}>\n"
        );

        // q1: GraduateStudent has no subclasses/domain/range -> whole BGP unchanged!
        let q1 = parse_where(&format!(
            "{pfx}SELECT ?X WHERE {{ ?X rdf:type ub:GraduateStudent . ?X ub:takesCourse <http://d0/GC0> . }}"
        ));
        let r1 = rewrite(&q1, &s);
        assert!(
            matches!(r1, GraphPattern::Bgp { .. }),
            "q1 should stay a pure BGP: {r1:?}"
        );

        // q10: takesCourse <GC0> drives, Student becomes FILTER EXISTS (no Distinct!)
        let q10 = parse_where(&format!(
            "{pfx}SELECT ?X WHERE {{ ?X rdf:type ub:Student . ?X ub:takesCourse <http://d0/GC0> . }}"
        ));
        let r10 = rewrite(&q10, &s);
        assert_eq!(
            count_distinct(&r10),
            0,
            "q10 should not materialize Student with Distinct: {r10:?}"
        );
        assert_eq!(
            count_exists_filters(&r10),
            1,
            "q10 should probe Student via EXISTS: {r10:?}"
        );

        // q3: publicationAuthor <AP0> drives, Publication becomes FILTER EXISTS
        let q3 = parse_where(&format!(
            "{pfx}SELECT ?X WHERE {{ ?X rdf:type ub:Publication . ?X ub:publicationAuthor <http://d0/AP0> . }}"
        ));
        let r3 = rewrite(&q3, &s);
        assert_eq!(
            count_distinct(&r3),
            0,
            "q3 should not materialize Publication: {r3:?}"
        );
        assert_eq!(
            count_exists_filters(&r3),
            1,
            "q3 should probe Publication via EXISTS: {r3:?}"
        );

        // q5: memberOf <Dept0> drives (1 Distinct), Person becomes FILTER EXISTS
        let q5 = parse_where(&format!(
            "{pfx}SELECT ?X WHERE {{ ?X rdf:type ub:Person . ?X ub:memberOf <http://d0> . }}"
        ));
        let r5 = rewrite(&q5, &s);
        assert_eq!(
            count_distinct(&r5),
            1,
            "q5 should only Distinct memberOf <Dept0>: {r5:?}"
        );
        assert_eq!(
            count_exists_filters(&r5),
            1,
            "q5 should probe Person via EXISTS: {r5:?}"
        );

        // q4: worksFor <Dept0> stays in driving Join (1 Distinct), Professor becomes FILTER EXISTS
        let q4 = parse_where(&format!(
            "{pfx}SELECT ?X ?Y1 ?Y2 ?Y3 WHERE {{ ?X rdf:type ub:Professor . ?X ub:worksFor <http://d0> . ?X ub:name ?Y1 . ?X ub:emailAddress ?Y2 . ?X ub:telephone ?Y3 . }}"
        ));
        let r4 = rewrite(&q4, &s);
        assert_eq!(
            count_distinct(&r4),
            1,
            "q4 should keep worksFor <Dept0> as driving Join: {r4:?}"
        );
        assert_eq!(
            count_exists_filters(&r4),
            1,
            "q4 should probe Professor via EXISTS: {r4:?}"
        );

        // q7: teacherOf + takesCourse drive, Course and Student both become FILTER EXISTS
        let q7 = parse_where(&format!(
            "{pfx}SELECT ?X ?Y WHERE {{ ?X rdf:type ub:Student . ?Y rdf:type ub:Course . ?X ub:takesCourse ?Y . <http://d0/AP0> ub:teacherOf ?Y . }}"
        ));
        let r7 = rewrite(&q7, &s);
        assert_eq!(
            count_distinct(&r7),
            0,
            "q7 should not materialize Student or Course: {r7:?}"
        );
        assert_eq!(
            count_exists_filters(&r7),
            2,
            "q7 should probe Student and Course via EXISTS: {r7:?}"
        );

        // q2: GraduateStudent & Department stay in BGP, memberOf in driving Join, University as EXISTS
        let q2 = parse_where(&format!(
            "{pfx}SELECT ?X ?Y ?Z WHERE {{ ?X rdf:type ub:GraduateStudent . ?Y rdf:type ub:University . ?Z rdf:type ub:Department . ?X ub:memberOf ?Z . ?Z ub:subOrganizationOf ?Y . ?X ub:undergraduateDegreeFrom ?Y . }}"
        ));
        let r2 = rewrite(&q2, &s);
        assert_eq!(
            count_distinct(&r2),
            1,
            "q2 should only Distinct memberOf: {r2:?}"
        );
        assert_eq!(
            count_exists_filters(&r2),
            1,
            "q2 should probe University via EXISTS: {r2:?}"
        );
    }

    #[test]
    fn many_subclasses_and_subproperties_merge_into_single_values_table() {
        let mut triples = Vec::new();
        for i in 0..20 {
            triples.push(Triple::new(
                iri(EX, &format!("SubC{i}")),
                rdfs::SUB_CLASS_OF.into_owned(),
                Term::NamedNode(iri(EX, "RootC")),
            ));
            triples.push(Triple::new(
                iri(EX, &format!("subP{i}")),
                rdfs::SUB_PROPERTY_OF.into_owned(),
                Term::NamedNode(iri(EX, "rootP")),
            ));
        }
        let schema = RdfsSchema::from_triples(&triples);
        let q_cls = parse_where(&format!(
            "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> PREFIX ex: <{EX}> SELECT ?x WHERE {{ ?x rdf:type ex:RootC }}"
        ));
        let r_cls = rewrite(&q_cls, &schema);
        // Distinct(Project([?x], Join(Bgp(?x a ?__rdfs0), Values(?__rdfs0)))) — no Union!
        let has_union = |gp: &GraphPattern| -> bool {
            fn walk(gp: &GraphPattern) -> bool {
                match gp {
                    GraphPattern::Union { .. } => true,
                    GraphPattern::Join { left, right } => walk(left) || walk(right),
                    GraphPattern::Distinct { inner }
                    | GraphPattern::Project { inner, .. }
                    | GraphPattern::Filter { inner, .. } => walk(inner),
                    _ => false,
                }
            }
            walk(gp)
        };
        assert!(
            !has_union(&r_cls),
            "stored class should merge into subclass VALUES table: {r_cls:?}"
        );

        let q_prop = parse_where(&format!(
            "PREFIX ex: <{EX}> SELECT ?x ?y WHERE {{ ?x ex:rootP ?y }}"
        ));
        let r_prop = rewrite(&q_prop, &schema);
        assert!(
            !has_union(&r_prop),
            "many subproperties should use single VALUES table: {r_prop:?}"
        );
    }

    #[test]
    fn differential_bags_against_materialized_closure_lubm_and_edge_cases() {
        let schema = lubm_schema();
        let ty = rdf::TYPE.into_owned();
        let g_def = GraphName::DefaultGraph;
        let g1 = GraphName::NamedNode(iri(EX, "g1"));
        let g2 = GraphName::NamedNode(iri(EX, "g2"));
        let q = |s: NamedNode, p: NamedNode, o: Term, g: &GraphName| Quad::new(s, p, o, g.clone());
        let u = |local: &str| iri(UB, local);
        let e = |local: &str| iri(EX, local);

        // Construct data with deliberate overlapping derivation routes to test bag
        // multiplicities:
        // - grad0 is asserted as GraduateStudent AND Person, has emailAddress (domain Person)
        //   AND is publicationAuthor object (range Person) -> 4 routes to ub:Person!
        // - grad0 has BOTH memberOf AND worksFor AND headOf to dept0 -> 3 routes to ub:memberOf!
        // - ug0 is asserted as BOTH Student AND UndergraduateStudent -> 2 routes to ub:Student!
        // - pub0 is asserted as BOTH Publication AND JournalArticle AND has publicationAuthor (domain Publication) -> 3 routes!
        // - course0 is asserted as BOTH Course AND GraduateCourse AND is teacherOf object (range Course) -> 3 routes!
        // - univ0 is asserted as University AND is undergraduateDegreeFrom object (range University) -> 2 routes!
        // - Multiplicity check: grad0 has 2 tags (ex:tag "t1", "t2") so SELECT ?X with ?X ex:tag ?T
        //   MUST return grad0 with multiplicity 2 (not 2*4=8 and not 1)!
        let mut quads = vec![
            // Default graph
            q(
                e("grad0"),
                ty.clone(),
                Term::NamedNode(u("GraduateStudent")),
                &g_def,
            ),
            q(e("grad0"), ty.clone(), Term::NamedNode(u("Person")), &g_def),
            q(
                e("grad0"),
                u("emailAddress"),
                Term::Literal("g0@u0.edu".into()),
                &g_def,
            ),
            q(
                e("grad0"),
                u("memberOf"),
                Term::NamedNode(e("dept0")),
                &g_def,
            ),
            q(
                e("grad0"),
                u("worksFor"),
                Term::NamedNode(e("dept0")),
                &g_def,
            ),
            q(e("grad0"), u("headOf"), Term::NamedNode(e("dept0")), &g_def),
            q(
                e("grad0"),
                u("undergraduateDegreeFrom"),
                Term::NamedNode(e("univ0")),
                &g_def,
            ),
            q(
                e("grad0"),
                u("takesCourse"),
                Term::NamedNode(e("course0")),
                &g_def,
            ),
            q(
                e("grad0"),
                u("advisor"),
                Term::NamedNode(e("prof0")),
                &g_def,
            ),
            q(e("grad0"), e("tag"), Term::Literal("t1".into()), &g_def),
            q(e("grad0"), e("tag"), Term::Literal("t2".into()), &g_def),
            q(e("ug0"), ty.clone(), Term::NamedNode(u("Student")), &g_def),
            q(
                e("ug0"),
                ty.clone(),
                Term::NamedNode(u("UndergraduateStudent")),
                &g_def,
            ),
            q(e("ug0"), u("memberOf"), Term::NamedNode(e("dept0")), &g_def),
            q(
                e("ug0"),
                u("takesCourse"),
                Term::NamedNode(e("course0")),
                &g_def,
            ),
            q(
                e("ug0"),
                u("emailAddress"),
                Term::Literal("ug0@u0.edu".into()),
                &g_def,
            ),
            q(e("ug0"), u("advisor"), Term::NamedNode(e("prof0")), &g_def),
            q(e("ug0"), e("tag"), Term::Literal("t1".into()), &g_def),
            q(
                e("prof0"),
                ty.clone(),
                Term::NamedNode(u("AssociateProfessor")),
                &g_def,
            ),
            q(
                e("prof0"),
                ty.clone(),
                Term::NamedNode(u("Professor")),
                &g_def,
            ),
            q(
                e("prof0"),
                u("worksFor"),
                Term::NamedNode(e("dept0")),
                &g_def,
            ),
            q(e("prof0"), u("headOf"), Term::NamedNode(e("dept0")), &g_def),
            q(
                e("prof0"),
                u("teacherOf"),
                Term::NamedNode(e("course0")),
                &g_def,
            ),
            q(
                e("prof0"),
                u("name"),
                Term::Literal("Prof Zero".into()),
                &g_def,
            ),
            q(
                e("prof0"),
                u("emailAddress"),
                Term::Literal("p0@u0.edu".into()),
                &g_def,
            ),
            q(
                e("prof0"),
                u("telephone"),
                Term::Literal("555-0000".into()),
                &g_def,
            ),
            q(
                e("dept0"),
                ty.clone(),
                Term::NamedNode(u("Department")),
                &g_def,
            ),
            q(
                e("dept0"),
                u("subOrganizationOf"),
                Term::NamedNode(e("univ0")),
                &g_def,
            ),
            q(
                e("univ0"),
                ty.clone(),
                Term::NamedNode(u("University")),
                &g_def,
            ),
            q(
                e("univ0"),
                u("hasAlumnus"),
                Term::NamedNode(e("grad0")),
                &g_def,
            ),
            q(
                e("course0"),
                ty.clone(),
                Term::NamedNode(u("Course")),
                &g_def,
            ),
            q(
                e("course0"),
                ty.clone(),
                Term::NamedNode(u("GraduateCourse")),
                &g_def,
            ),
            q(
                e("pub0"),
                ty.clone(),
                Term::NamedNode(u("Publication")),
                &g_def,
            ),
            q(
                e("pub0"),
                ty.clone(),
                Term::NamedNode(u("JournalArticle")),
                &g_def,
            ),
            q(
                e("pub0"),
                u("publicationAuthor"),
                Term::NamedNode(e("prof0")),
                &g_def,
            ),
            q(
                e("pub0"),
                u("publicationAuthor"),
                Term::NamedNode(e("grad0")),
                &g_def,
            ),
            // Self-loop for repeated-variable tests (?x ?p ?x, ?x ub:memberOf ?x, ?x rdf:type ?x)
            q(e("self0"), u("headOf"), Term::NamedNode(e("self0")), &g_def),
            q(
                e("self0"),
                u("memberOf"),
                Term::NamedNode(e("self0")),
                &g_def,
            ),
            q(e("self0"), e("tag"), Term::Literal("s1".into()), &g_def),
            q(e("self0"), e("tag"), Term::Literal("s2".into()), &g_def),
            q(
                u("Person"),
                u("emailAddress"),
                Term::Literal("meta@u0.edu".into()),
                &g_def,
            ),
            q(u("Person"), e("tag"), Term::Literal("m1".into()), &g_def),
            // Named graphs g1 and g2: split triples across graphs so cross-graph leakage
            // would produce wrong matches.
            q(
                e("gx"),
                u("takesCourse"),
                Term::NamedNode(e("course0")),
                &g1,
            ),
            q(
                e("gx"),
                ty.clone(),
                Term::NamedNode(u("UndergraduateStudent")),
                &g1,
            ),
            q(e("gx"), ty.clone(), Term::NamedNode(u("Student")), &g1),
            q(
                e("gy"),
                u("takesCourse"),
                Term::NamedNode(e("course0")),
                &g1,
            ),
            // gy is a Student ONLY in g2, NOT in g1!
            q(
                e("gy"),
                ty.clone(),
                Term::NamedNode(u("UndergraduateStudent")),
                &g2,
            ),
        ];

        // Add a second department/grad to exercise multi-row joins
        quads.push(q(
            e("dept1"),
            ty.clone(),
            Term::NamedNode(u("Department")),
            &g_def,
        ));
        quads.push(q(
            e("dept1"),
            u("subOrganizationOf"),
            Term::NamedNode(e("univ0")),
            &g_def,
        ));

        let base_store = load_quads(&quads);
        let mat_store = load_quads(&materialize_quads(&quads, &schema));
        let on_read = QueryOptions {
            rdfs: Some(Arc::new(RdfsOnRead::fixed(schema))),
            ..Default::default()
        };
        let plain = QueryOptions::default();
        let pfx = format!(
            "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>\nPREFIX ub: <{UB}>\nPREFIX ex: <{EX}>\n"
        );

        let queries = [
            // LUBM q2
            (
                "lubm_q2",
                "SELECT ?X ?Y ?Z WHERE { ?X rdf:type ub:GraduateStudent . ?Y rdf:type ub:University . ?Z rdf:type ub:Department . ?X ub:memberOf ?Z . ?Z ub:subOrganizationOf ?Y . ?X ub:undergraduateDegreeFrom ?Y . }",
            ),
            // LUBM q3
            (
                "lubm_q3",
                "SELECT ?X WHERE { ?X rdf:type ub:Publication . ?X ub:publicationAuthor ex:prof0 . }",
            ),
            // LUBM q4
            (
                "lubm_q4",
                "SELECT ?X ?Y1 ?Y2 ?Y3 WHERE { ?X rdf:type ub:Professor . ?X ub:worksFor ex:dept0 . ?X ub:name ?Y1 . ?X ub:emailAddress ?Y2 . ?X ub:telephone ?Y3 . }",
            ),
            // LUBM q5
            (
                "lubm_q5",
                "SELECT ?X WHERE { ?X rdf:type ub:Person . ?X ub:memberOf ex:dept0 . }",
            ),
            // LUBM q7
            (
                "lubm_q7",
                "SELECT ?X ?Y WHERE { ?X rdf:type ub:Student . ?Y rdf:type ub:Course . ?X ub:takesCourse ?Y . ex:prof0 ub:teacherOf ?Y . }",
            ),
            // LUBM q8
            (
                "lubm_q8",
                "SELECT ?X ?Y ?Z WHERE { ?X rdf:type ub:Student . ?Y rdf:type ub:Department . ?X ub:memberOf ?Y . ?Y ub:subOrganizationOf ex:univ0 . ?X ub:emailAddress ?Z . }",
            ),
            // LUBM q9
            (
                "lubm_q9",
                "SELECT ?X ?Y ?Z WHERE { ?X rdf:type ub:Student . ?Y rdf:type ub:Faculty . ?Z rdf:type ub:Course . ?X ub:advisor ?Y . ?Y ub:teacherOf ?Z . ?X ub:takesCourse ?Z . }",
            ),
            // LUBM q10
            (
                "lubm_q10",
                "SELECT ?X WHERE { ?X rdf:type ub:Student . ?X ub:takesCourse ex:course0 . }",
            ),
            // LUBM q13
            (
                "lubm_q13",
                "SELECT ?X WHERE { ?X rdf:type ub:Person . ex:univ0 ub:hasAlumnus ?X . }",
            ),
            // Exact bag multiplicity preservation: 2 tags on grad0 * 1 per-triple Person match = 2
            (
                "bag_multiplicity_overlapping_type",
                "SELECT ?X WHERE { ?X ex:tag ?T . ?X rdf:type ub:Person . ?X ub:takesCourse ex:course0 . }",
            ),
            // Exact bag multiplicity preservation: 2 tags on grad0 * 1 per-triple memberOf match = 2
            (
                "bag_multiplicity_overlapping_subprop",
                "SELECT ?X WHERE { ?X ex:tag ?T . ?X ub:memberOf ex:dept0 . ?X ub:takesCourse ex:course0 . }",
            ),
            // Repeated variables: ?X ub:memberOf ?X joined with tags
            (
                "repeated_var_subprop",
                "SELECT ?X WHERE { ?X ex:tag ?T . ?X ub:memberOf ?X . }",
            ),
            // Repeated variables: ?X rdf:type ?X joined with tags
            (
                "repeated_var_type",
                "SELECT ?X WHERE { ?X ex:tag ?T . ?X rdf:type ?X . }",
            ),
            // Repeated variables with variable predicate: ?X ?P ?X
            (
                "repeated_var_pred",
                "SELECT ?X ?P WHERE { ?X ex:tag ?T . ?X ?P ?X . }",
            ),
            // Variable predicate joined with selective triple and rewritten type
            (
                "var_pred_joined",
                "SELECT ?X ?P ?O WHERE { ?X ub:takesCourse ex:course0 . ?X rdf:type ub:Student . ?X ?P ?O . }",
            ),
            // Ground rewritten triple in BGP
            (
                "ground_rewritten_triple",
                "SELECT ?X WHERE { ?X ex:tag ?T . ex:grad0 rdf:type ub:Person . ex:grad0 ub:memberOf ex:dept0 . }",
            ),
            // Named graph scope: GRAPH ?g must not leak gy's type from g2 into g1
            (
                "graph_var_scope",
                "SELECT ?G ?X WHERE { GRAPH ?G { ?X ub:takesCourse ex:course0 . ?X rdf:type ub:Student . } }",
            ),
            // Named graph scope: GRAPH ex:g1
            (
                "graph_const_scope",
                "SELECT ?X WHERE { GRAPH ex:g1 { ?X ub:takesCourse ex:course0 . ?X rdf:type ub:Student . } }",
            ),
            // Domain + range inference without asserted rdf:type
            (
                "domain_and_range_bound",
                "SELECT ?X ?Y WHERE { ?X ub:advisor ?Y . ?X rdf:type ub:Person . ?Y rdf:type ub:Professor . }",
            ),
        ];

        for (name, body) in queries {
            let sparql = format!("{pfx}{body}");
            let got = eval_bag(&base_store, &sparql, &on_read);
            let want = eval_bag(&mat_store, &sparql, &plain);
            assert_eq!(
                got, want,
                "bag mismatch on {name}:\n  on-read:      {got:?}\n  materialized: {want:?}"
            );
        }
    }

    /// `shortest(p{33,})` copies `p`, so nested ranges double the path at each level. The
    /// query's budget refuses the expanded path before it is made, also when only the
    /// check for a rewrite reads it.
    #[test]
    fn nested_shortest_ranges_are_admitted_before_they_expand() {
        const DEPTH: u32 = 8;
        const LIMIT: u64 = 64 << 10;
        let link = iri(EX, &"p".repeat(1000));
        let name = link.as_str().len() as u64;
        let copies = (1u64 << DEPTH) * name;
        let mut path = PropertyPathExpression::NamedNode(link.clone());
        for _ in 0..DEPTH {
            path = PropertyPathExpression::Range {
                path: Box::new(path),
                min: 33,
                max: None,
            };
        }
        let var = |n: &str| TermPattern::Variable(Variable::new_unchecked(n));
        let query = GraphPattern::Path {
            subject: var("s"),
            path: PropertyPathExpression::Shortest(Box::new(path)),
            object: var("o"),
        };
        let schema = |sup: &NamedNode| {
            Arc::new(RdfsSchema::from_triples(&[Triple::new(
                iri(EX, "sub"),
                rdfs::SUB_PROPERTY_OF.into_owned(),
                Term::NamedNode(sup.clone()),
            )]))
        };
        let store = Store::in_memory(StoreOptions::default());
        let with = |schema: Arc<RdfsSchema>, limit: u64| {
            let mut ctx = Ctx::new(store.snapshot());
            ctx.mem_limit = limit;
            ctx.rdfs = Some(schema);
            ctx
        };

        // the whole expanded path is requested at once, and nothing stays charged
        let ctx = with(schema(&link), LIMIT);
        match apply(&ctx, &query, &[]) {
            Err(crate::error::Error::BudgetExceeded(b)) => {
                assert_eq!(b.kind, crate::error::BudgetKind::Memory);
                assert!(b.requested >= copies, "{} < {copies}", b.requested);
            }
            Err(e) => panic!("expected a memory refusal, got {e}"),
            Ok(_) => panic!("the expanded path fits in {LIMIT} bytes"),
        }
        assert_eq!(ctx.live_bytes(), 0);

        // a schema that changes no link leaves the path as written, within the same budget
        let ctx = with(schema(&iri(EX, "other")), LIMIT);
        let (same, charge) = apply(&ctx, &query, &[]).unwrap();
        assert_eq!(*same, query);
        assert_eq!(charge.expect("a schema").bytes(), 0);

        // with room for it, the rewritten path stays charged until the caller drops it
        let ctx = with(schema(&link), 64 << 20);
        let (rewritten, charge) = apply(&ctx, &query, &[]).unwrap();
        assert_ne!(*rewritten, query);
        assert!(charge.as_ref().expect("a schema").bytes() >= copies);
        drop(charge);
        assert_eq!(ctx.live_bytes(), 0);
    }

    /// The check for a rewrite reads `shortest(…)` and `multi(…)` as the paths the planner
    /// makes of them.
    #[test]
    fn path_changes_match_the_expanded_paths() {
        use PropertyPathExpression as P;
        let schema = RdfsSchema::from_triples(&[
            Triple::new(
                iri(EX, "sub"),
                rdfs::SUB_PROPERTY_OF.into_owned(),
                Term::NamedNode(iri(EX, "p")),
            ),
            Triple::new(
                iri(EX, "C"),
                rdfs::SUB_CLASS_OF.into_owned(),
                Term::NamedNode(iri(EX, "D")),
            ),
        ]);
        let rw = Rewriter {
            s: &schema,
            n: Cell::new(0),
            calls: None,
            used_vars: HashSet::new(),
            budget: None,
        };
        let range = |min, max| move |x| P::Range { path: x, min, max };
        let wrap: Vec<Box<dyn Fn(Box<P>) -> P>> = vec![
            Box::new(P::Reverse),
            Box::new(P::ZeroOrMore),
            Box::new(P::OneOrMore),
            Box::new(P::ZeroOrOne),
            Box::new(P::Distinct),
            Box::new(P::Multi),
            Box::new(P::Shortest),
            Box::new(range(0, None)),
            Box::new(range(1, None)),
            Box::new(range(2, None)),
            Box::new(range(9, None)),
            Box::new(range(2, Some(3))),
            Box::new(range(2, Some(9))),
        ];
        let mut paths = vec![
            P::NamedNode(TYPE.into_owned()),
            P::NamedNode(iri(EX, "p")),
            P::NamedNode(iri(EX, "q")),
            P::NegatedPropertySet(vec![iri(EX, "q")]),
        ];
        for _ in 0..2 {
            let inner = paths.clone();
            for w in &wrap {
                paths.extend(inner.iter().map(|x| w(Box::new(x.clone()))));
            }
        }
        for x in &paths {
            for top in [true, false] {
                for (closures, expanded) in [
                    (Closures::Connected, super::super::plan::connected(x)),
                    (Closures::Counted, super::super::plan::counted(x)),
                ] {
                    assert_eq!(
                        rw.path_changes(x, top, closures),
                        rw.path_changes(&expanded, top, Closures::Written),
                        "{x} as {expanded}, top: {top}"
                    );
                }
            }
        }
    }

    #[test]
    fn fresh_avoids_user_variables_in_values_and_exists_probes() {
        let mut schema_triples = Vec::new();
        for i in 0..20 {
            schema_triples.push(Triple::new(
                iri(EX, &format!("SubC{i}")),
                rdfs::SUB_CLASS_OF.into_owned(),
                Term::NamedNode(iri(EX, "RootC")),
            ));
            schema_triples.push(Triple::new(
                iri(EX, &format!("subP{i}")),
                rdfs::SUB_PROPERTY_OF.into_owned(),
                Term::NamedNode(iri(EX, "rootP")),
            ));
        }
        schema_triples.push(Triple::new(
            iri(EX, "domProp"),
            rdfs::DOMAIN.into_owned(),
            Term::NamedNode(iri(EX, "DomC")),
        ));
        let schema = RdfsSchema::from_triples(&schema_triples);

        let g_def = GraphName::DefaultGraph;
        let ty = rdf::TYPE.into_owned();
        let quads = vec![
            Quad::new(
                iri(EX, "a"),
                iri(EX, "subP3"),
                Term::NamedNode(iri(EX, "o")),
                g_def.clone(),
            ),
            Quad::new(
                iri(EX, "a"),
                iri(EX, "anchor"),
                Term::NamedNode(iri(EX, "k")),
                g_def.clone(),
            ),
            Quad::new(
                iri(EX, "a"),
                ty.clone(),
                Term::NamedNode(iri(EX, "SubC5")),
                g_def.clone(),
            ),
            Quad::new(
                iri(EX, "a"),
                iri(EX, "domProp"),
                Term::Literal("v".into()),
                g_def,
            ),
        ];
        let base_store = load_quads(&quads);
        let mat_store = load_quads(&materialize_quads(&quads, &schema));
        let on_read = QueryOptions {
            rdfs: Some(Arc::new(RdfsOnRead::fixed(schema))),
            ..Default::default()
        };
        let plain = QueryOptions::default();
        let pfx = format!(
            "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>\nPREFIX ex: <{EX}>\n"
        );

        let cases = [
            // >16 subproperties -> VALUES table fresh variable must not collide with ?__rdfs0
            (
                "many_subprop_user_var",
                "SELECT ?__rdfs0 WHERE { ?__rdfs0 ex:rootP ex:o . }",
            ),
            // >16 subclasses in EXISTS probe -> VALUES table fresh variable must not collide
            (
                "many_subclass_exists_user_var",
                "SELECT ?__rdfs0 WHERE { ?__rdfs0 ex:anchor ex:k . ?__rdfs0 rdf:type ex:RootC . }",
            ),
            // Domain inference in EXISTS probe -> existential object fresh var must not collide
            (
                "domain_exists_user_var",
                "SELECT ?__rdfs0 WHERE { ?__rdfs0 ex:anchor ex:k . ?__rdfs0 rdf:type ex:DomC . }",
            ),
        ];
        let expected_a = vec![vec![Some(format!("<{EX}a>"))]];
        for (name, body) in cases {
            let sparql = format!("{pfx}{body}");
            let got = eval_bag(&base_store, &sparql, &on_read);
            let want = eval_bag(&mat_store, &sparql, &plain);
            assert_eq!(got, expected_a, "{name}: expected <{EX}a>, got {got:?}");
            assert_eq!(got, want, "{name}: mismatch vs materialized closure");
        }

        // `QueryOptions::initial_bindings` binding `__rdfs0` (even when absent from the
        // query pattern) must also be reserved so `fresh()` does not collide with it in
        // merged `VALUES` tables.
        for bound_name in ["__rdfs0", "?__rdfs0", "$__rdfs0"] {
            let opts_with_init = QueryOptions {
                rdfs: on_read.rdfs.clone(),
                initial_bindings: vec![(
                    bound_name.to_string(),
                    Term::NamedNode(iri(EX, "unrelated")),
                )],
                ..Default::default()
            };
            let sparql = format!("{pfx}SELECT ?s WHERE {{ ?s ex:rootP ex:o . }}");
            let got = eval_bag(&base_store, &sparql, &opts_with_init);
            assert_eq!(
                got, expected_a,
                "initial_bindings({bound_name}) collided with fresh() in many-subproperty VALUES"
            );
        }
    }

    #[test]
    fn builtin_arq_property_function_subproperty_stays_off_exists_probe() {
        let list_length = NamedNode::new("http://jena.apache.org/ARQ/list#length").unwrap();
        let schema = RdfsSchema::from_triples(&[Triple::new(
            list_length,
            rdfs::SUB_PROPERTY_OF.into_owned(),
            Term::NamedNode(iri(EX, "size")),
        )]);
        let pfx = format!("PREFIX ex: <{EX}>\n");
        let sparql = format!("{pfx}SELECT ?x WHERE {{ ?x ex:tag \"t1\" . ?x ex:size 2 . }}");
        let rewritten = rewrite(&parse_where(&sparql), &schema);
        assert_eq!(
            count_exists_filters(&rewritten),
            0,
            "subproperty containing built-in ARQ PF must not become FILTER EXISTS: {rewritten:?}"
        );
        assert_eq!(
            count_distinct(&rewritten),
            1,
            "subproperty containing built-in ARQ PF must stay on Distinct branch: {rewritten:?}"
        );

        let g_def = GraphName::DefaultGraph;
        let quads = vec![
            Quad::new(
                iri(EX, "a"),
                iri(EX, "tag"),
                Term::Literal("t1".into()),
                g_def.clone(),
            ),
            Quad::new(
                iri(EX, "a"),
                iri(EX, "size"),
                Term::Literal(oxrdf::Literal::from(2i64)),
                g_def.clone(),
            ),
            Quad::new(
                iri(EX, "l1"),
                iri(EX, "tag"),
                Term::Literal("t1".into()),
                g_def.clone(),
            ),
            Quad::new(
                iri(EX, "l1"),
                rdf::FIRST.into_owned(),
                Term::Literal(oxrdf::Literal::from(10i64)),
                g_def.clone(),
            ),
            Quad::new(
                iri(EX, "l1"),
                rdf::REST.into_owned(),
                Term::NamedNode(iri(EX, "l2")),
                g_def.clone(),
            ),
            Quad::new(
                iri(EX, "l2"),
                rdf::FIRST.into_owned(),
                Term::Literal(oxrdf::Literal::from(20i64)),
                g_def.clone(),
            ),
            Quad::new(
                iri(EX, "l2"),
                rdf::REST.into_owned(),
                Term::NamedNode(rdf::NIL.into_owned()),
                g_def,
            ),
        ];
        let store = load_quads(&quads);
        let on_read = QueryOptions {
            rdfs: Some(Arc::new(RdfsOnRead::fixed(schema))),
            ..Default::default()
        };
        // On the independent Distinct branch, `?x list:length 2` runs with `?x` unbound
        // and yields no list matches, so only the asserted `ex:a ex:size 2` matches.
        // Converting `?x ex:size 2` to `FILTER EXISTS` would substitute `?x = ex:l1` into
        // `list:length` and spuriously return `ex:l1`.
        let got = eval_bag(&store, &sparql, &on_read);
        let expected = vec![vec![Some(format!("<{EX}a>"))]];
        assert_eq!(got, expected);

        // `rdfs:member` and spatial property functions must also stay off `FILTER EXISTS`.
        for pf_iri in [
            crate::sparql::arqpf::RDFS_MEMBER,
            "http://jena.apache.org/spatial#nearby",
        ] {
            let pf_schema = RdfsSchema::from_triples(&[Triple::new(
                NamedNode::new(pf_iri).unwrap(),
                rdfs::SUB_PROPERTY_OF.into_owned(),
                Term::NamedNode(iri(EX, "size")),
            )]);
            let rw = rewrite(&parse_where(&sparql), &pf_schema);
            assert_eq!(
                count_exists_filters(&rw),
                0,
                "built-in PF {pf_iri} must not become FILTER EXISTS: {rw:?}"
            );
            assert_eq!(
                count_distinct(&rw),
                1,
                "built-in PF {pf_iri} must stay on Distinct branch: {rw:?}"
            );
        }
    }

    #[test]
    fn repeated_var_exists_probe_and_compound_graph_patterns() {
        let schema = lubm_schema();
        let ty = rdf::TYPE.into_owned();
        let g_def = GraphName::DefaultGraph;
        let q = |s: NamedNode, p: NamedNode, o: Term| Quad::new(s, p, o, g_def.clone());
        let u = |local: &str| iri(UB, local);
        let e = |local: &str| iri(EX, local);

        let quads = vec![
            // Self-loop entity with constant anchor, duplicate driving rows, and overlapping routes
            q(e("self0"), e("anchor"), Term::NamedNode(e("a0"))),
            q(e("self0"), e("dup"), Term::Literal("d1".into())),
            q(e("self0"), e("dup"), Term::Literal("d2".into())),
            q(e("self0"), u("headOf"), Term::NamedNode(e("self0"))),
            q(e("self0"), u("memberOf"), Term::NamedNode(e("self0"))),
            // Non-self-loop entity with the same anchor and duplicate driving rows
            q(e("nonself"), e("anchor"), Term::NamedNode(e("a0"))),
            q(e("nonself"), e("dup"), Term::Literal("d1".into())),
            q(e("nonself"), e("dup"), Term::Literal("d2".into())),
            q(e("nonself"), u("memberOf"), Term::NamedNode(e("dept0"))),
            // Class-as-subject self-type via domain (ub:Person emailAddress ... -> ub:Person a ub:Person)
            q(u("Person"), e("anchor"), Term::NamedNode(e("a0"))),
            q(u("Person"), e("dup"), Term::Literal("d1".into())),
            q(u("Person"), e("dup"), Term::Literal("d2".into())),
            q(
                u("Person"),
                u("emailAddress"),
                Term::Literal("p@u0.edu".into()),
            ),
            // Students / courses / advisors for blank-node, OPTIONAL, MINUS, UNION tests
            q(
                e("s1"),
                ty.clone(),
                Term::NamedNode(u("UndergraduateStudent")),
            ),
            q(e("s1"), ty.clone(), Term::NamedNode(u("Student"))),
            q(e("s1"), u("takesCourse"), Term::NamedNode(e("course0"))),
            q(e("s1"), u("advisor"), Term::NamedNode(e("prof0"))),
            q(e("s1"), e("dup"), Term::Literal("x1".into())),
            q(e("s1"), e("dup"), Term::Literal("x2".into())),
            q(e("s2"), u("takesCourse"), Term::NamedNode(e("course0"))),
            q(e("s2"), u("advisor"), Term::NamedNode(e("prof0"))),
            q(e("s2"), e("dup"), Term::Literal("x1".into())),
            q(e("prof0"), ty, Term::NamedNode(u("AssociateProfessor"))),
            q(e("prof0"), u("worksFor"), Term::NamedNode(e("dept0"))),
        ];

        let base_store = load_quads(&quads);
        let mat_store = load_quads(&materialize_quads(&quads, &schema));
        let on_read = QueryOptions {
            rdfs: Some(Arc::new(RdfsOnRead::fixed(schema.clone()))),
            ..Default::default()
        };
        let plain = QueryOptions::default();
        let pfx = format!(
            "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>\nPREFIX ub: <{UB}>\nPREFIX ex: <{EX}>\n"
        );

        // Verify EXISTS is actually selected for anchored repeated-variable patterns
        let rep_subprop = format!(
            "{pfx}SELECT ?X WHERE {{ ?X ex:anchor ex:a0 . ?X ex:dup ?D . ?X ub:memberOf ?X . }}"
        );
        assert_eq!(
            count_exists_filters(&rewrite(&parse_where(&rep_subprop), &schema)),
            1,
            "anchored repeated-var subproperty should use FILTER EXISTS"
        );
        let rep_type = format!(
            "{pfx}SELECT ?X WHERE {{ ?X ex:anchor ex:a0 . ?X ex:dup ?D . ?X rdf:type ?X . }}"
        );
        assert_eq!(
            count_exists_filters(&rewrite(&parse_where(&rep_type), &schema)),
            1,
            "anchored repeated-var rdf:type should use FILTER EXISTS"
        );

        let queries = [
            (
                "anchored_repeated_var_subprop_dups",
                "SELECT ?X WHERE { ?X ex:anchor ex:a0 . ?X ex:dup ?D . ?X ub:memberOf ?X . }",
            ),
            (
                "anchored_repeated_var_type_dups",
                "SELECT ?X WHERE { ?X ex:anchor ex:a0 . ?X ex:dup ?D . ?X rdf:type ?X . }",
            ),
            (
                "shared_bgp_blank_node",
                "SELECT ?Y WHERE { _:b ub:takesCourse ex:course0 . _:b rdf:type ub:Student . _:b ub:advisor ?Y . _:b ex:dup ?D . }",
            ),
            (
                "probe_inside_optional",
                "SELECT ?X ?A WHERE { ?X ub:takesCourse ex:course0 . OPTIONAL { ?X ub:takesCourse ex:course0 . ?X rdf:type ub:Student . ?X ub:advisor ?A . } }",
            ),
            (
                "probe_inside_minus",
                "SELECT ?X WHERE { ?X ub:takesCourse ex:course0 . MINUS { ?X ub:takesCourse ex:course0 . ?X rdf:type ub:Student . } }",
            ),
            (
                "probe_inside_union",
                "SELECT ?X WHERE { { ?X ub:takesCourse ex:course0 . ?X rdf:type ub:Student . } UNION { ?X ub:worksFor ex:dept0 . ?X rdf:type ub:Professor . } }",
            ),
        ];

        for (name, body) in queries {
            let sparql = format!("{pfx}{body}");
            let got = eval_bag(&base_store, &sparql, &on_read);
            let want = eval_bag(&mat_store, &sparql, &plain);
            assert_eq!(
                got, want,
                "bag mismatch on {name}:\n  on-read:      {got:?}\n  materialized: {want:?}"
            );
        }
    }
}
