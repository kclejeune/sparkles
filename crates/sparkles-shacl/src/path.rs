//! SHACL property paths (SHACL §2.3.1): parsing from the shapes graph, SPARQL syntax,
//! RDF serialization and evaluation over the data graph.

use crate::data::DataGraph;
use crate::memo::{hash_buckets_for_len, hash_table_bytes};
use crate::shapes::G;
use crate::vocab::{rdf, sh};
use anyhow::{Result, anyhow, bail};
use oxrdf::{BlankNode, NamedNode, Term, Triple};
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_budget::{MemoryLease, ParentHandle};
use sparkles_core::id::Id;
use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

/// A SHACL property path.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PropertyPath {
    Predicate(NamedNode),
    Inverse(Box<PropertyPath>),
    Sequence(Vec<PropertyPath>),
    Alternative(Vec<PropertyPath>),
    ZeroOrMore(Box<PropertyPath>),
    OneOrMore(Box<PropertyPath>),
    ZeroOrOne(Box<PropertyPath>),
}

impl PropertyPath {
    /// Parse the path rooted at `node` of a shapes graph.
    pub(crate) fn from_graph(
        g: &G<'_>,
        node: &Term,
        deadline: Option<Instant>,
    ) -> Result<PropertyPath> {
        Self::parse(g, node, 0, deadline, &|_| Ok(()))
    }

    pub(crate) fn parse(
        g: &G<'_>,
        node: &Term,
        depth: usize,
        deadline: Option<Instant>,
        charge: &crate::constraints::Charge<'_>,
    ) -> Result<PropertyPath> {
        crate::data::check_deadline(deadline)?;
        // Repeated references in a small RDF graph can expand exponentially.
        // Charge each occurrence before allocating the expanded path.
        charge(
            2 * size_of::<PropertyPath>() as u64
                + match node {
                    Term::NamedNode(n) => n.as_str().len() as u64,
                    _ => 0,
                },
        )?;
        if depth > 64 {
            bail!("property path nested too deeply at {node}");
        }
        match node {
            Term::NamedNode(n) => return Ok(PropertyPath::Predicate(n.clone())),
            Term::Literal(_) => bail!("a literal is not a property path: {node}"),
            Term::Triple(_) => bail!("a triple term is not a property path: {node}"),
            Term::BlankNode(_) => {}
        }
        if g.has(node, rdf::FIRST) {
            let items = g.list_controlled(node, deadline, charge)?;
            if items.len() < 2 {
                bail!("a sequence path needs at least two members: {node}");
            }
            return Ok(PropertyPath::Sequence(
                items
                    .iter()
                    .map(|i| Self::parse(g, i, depth + 1, deadline, charge))
                    .collect::<Result<_>>()?,
            ));
        }
        let one = |p| -> Result<Option<Box<PropertyPath>>> {
            match g.object(node, p) {
                Some(t) => Ok(Some(Box::new(Self::parse(
                    g,
                    &t,
                    depth + 1,
                    deadline,
                    charge,
                )?))),
                None => Ok(None),
            }
        };
        if let Some(p) = one(sh::INVERSE_PATH)? {
            return Ok(PropertyPath::Inverse(p));
        }
        if let Some(l) = g.object(node, sh::ALTERNATIVE_PATH) {
            let items = g.list_controlled(&l, deadline, charge)?;
            if items.len() < 2 {
                bail!("an alternative path needs at least two members: {node}");
            }
            return Ok(PropertyPath::Alternative(
                items
                    .iter()
                    .map(|i| Self::parse(g, i, depth + 1, deadline, charge))
                    .collect::<Result<_>>()?,
            ));
        }
        if let Some(p) = one(sh::ZERO_OR_MORE_PATH)? {
            return Ok(PropertyPath::ZeroOrMore(p));
        }
        if let Some(p) = one(sh::ONE_OR_MORE_PATH)? {
            return Ok(PropertyPath::OneOrMore(p));
        }
        if let Some(p) = one(sh::ZERO_OR_ONE_PATH)? {
            return Ok(PropertyPath::ZeroOrOne(p));
        }
        Err(anyhow!("not a SHACL property path: {node}"))
    }

    /// The predicate if this is a plain predicate path.
    pub fn as_predicate(&self) -> Option<&NamedNode> {
        match self {
            PropertyPath::Predicate(p) => Some(p),
            _ => None,
        }
    }

    /// SPARQL 1.1 property path syntax (used for `$PATH` substitution).
    pub fn to_sparql(&self) -> String {
        self.to_sparql_checked(|| Ok(()))
            .expect("uncontrolled rendering")
    }

    pub(crate) fn to_sparql_checked(
        &self,
        check: impl Fn() -> sparkles_core::Result<()>,
    ) -> sparkles_core::Result<String> {
        let mut out = String::new();
        self.write_sparql(&mut out, false, &check)?;
        Ok(out)
    }

    fn write_sparql(
        &self,
        out: &mut String,
        wrap: bool,
        check: &impl Fn() -> sparkles_core::Result<()>,
    ) -> sparkles_core::Result<()> {
        use PropertyPath::*;
        check()?;
        let wrap = wrap && !matches!(self, Predicate(_));
        if wrap {
            out.push('(');
        }
        match self {
            Predicate(predicate) => {
                #[cfg(test)]
                ObservePathRender::predicate();
                out.push('<');
                append_checked(out, predicate.as_str(), check)?;
                out.push('>');
            }
            Inverse(path) => {
                out.push('^');
                path.write_sparql(out, true, check)?;
            }
            Sequence(paths) | Alternative(paths) => {
                let separator = if matches!(self, Sequence(_)) {
                    '/'
                } else {
                    '|'
                };
                for (i, path) in paths.iter().enumerate() {
                    if i != 0 {
                        out.push(separator);
                    }
                    path.write_sparql(out, true, check)?;
                }
            }
            ZeroOrMore(path) | OneOrMore(path) | ZeroOrOne(path) => {
                path.write_sparql(out, true, check)?;
                out.push(match self {
                    ZeroOrMore(_) => '*',
                    OneOrMore(_) => '+',
                    _ => '?',
                });
            }
        }
        if wrap {
            out.push(')');
        }
        Ok(())
    }

    /// Serialize as SHACL path RDF (fresh blank nodes); returns the path node.
    pub fn to_rdf(&self, out: &mut Vec<Triple>) -> Term {
        fn list(items: &[PropertyPath], out: &mut Vec<Triple>) -> Term {
            let mut head: Term = rdf::NIL.into_owned().into();
            for it in items.iter().rev() {
                let cell = BlankNode::default();
                let v = it.to_rdf(out);
                out.push(Triple::new(cell.clone(), rdf::FIRST.into_owned(), v));
                out.push(Triple::new(cell.clone(), rdf::REST.into_owned(), head));
                head = cell.into();
            }
            head
        }
        let unary = |p: oxrdf::NamedNodeRef<'_>, inner: &PropertyPath, out: &mut Vec<Triple>| {
            let b = BlankNode::default();
            let v = inner.to_rdf(out);
            out.push(Triple::new(b.clone(), p.into_owned(), v));
            Term::from(b)
        };
        match self {
            PropertyPath::Predicate(p) => p.clone().into(),
            PropertyPath::Inverse(p) => unary(sh::INVERSE_PATH, p, out),
            PropertyPath::ZeroOrMore(p) => unary(sh::ZERO_OR_MORE_PATH, p, out),
            PropertyPath::OneOrMore(p) => unary(sh::ONE_OR_MORE_PATH, p, out),
            PropertyPath::ZeroOrOne(p) => unary(sh::ZERO_OR_ONE_PATH, p, out),
            PropertyPath::Sequence(ps) => list(ps, out),
            PropertyPath::Alternative(ps) => {
                let b = BlankNode::default();
                let l = list(ps, out);
                out.push(Triple::new(b.clone(), sh::ALTERNATIVE_PATH.into_owned(), l));
                b.into()
            }
        }
    }

    /// Parse a path from an arbitrary graph node (e.g. `sh:resultPath` of a report).
    pub fn from_rdf(graph: &oxrdf::Graph, node: &Term) -> Result<PropertyPath> {
        Self::from_graph(&G { g: graph }, node, None)
    }
}

impl fmt::Display for PropertyPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_sparql())
    }
}

// ============================================================================ evaluation

/// A path with predicates resolved to store ids.
#[derive(Clone, Debug)]
pub(crate) enum CPath {
    Pred(Id),
    Inverse(Box<CPath>),
    Seq(Vec<CPath>),
    Alt(Vec<CPath>),
    ZeroOrMore(Box<CPath>),
    OneOrMore(Box<CPath>),
    ZeroOrOne(Box<CPath>),
}

impl CPath {
    pub fn compile(p: &PropertyPath, resolve: &mut impl FnMut(&NamedNode) -> Id) -> CPath {
        Self::compile_checked(p, resolve, &|| Ok(()))
            .expect("an uncontrolled path translation cannot time out")
    }

    pub fn compile_checked(
        p: &PropertyPath,
        resolve: &mut impl FnMut(&NamedNode) -> Id,
        check: &impl Fn() -> sparkles_core::Result<()>,
    ) -> sparkles_core::Result<CPath> {
        check()?;
        let mut child = |x: &PropertyPath| Self::compile_checked(x, resolve, check).map(Box::new);
        Ok(match p {
            PropertyPath::Predicate(n) => {
                #[cfg(test)]
                ObservePathCompile::predicate();
                CPath::Pred(resolve(n))
            }
            PropertyPath::Inverse(x) => CPath::Inverse(child(x)?),
            PropertyPath::ZeroOrMore(x) => CPath::ZeroOrMore(child(x)?),
            PropertyPath::OneOrMore(x) => CPath::OneOrMore(child(x)?),
            PropertyPath::ZeroOrOne(x) => CPath::ZeroOrOne(child(x)?),
            PropertyPath::Sequence(xs) => CPath::Seq(
                xs.iter()
                    .map(|x| Self::compile_checked(x, resolve, check))
                    .collect::<sparkles_core::Result<_>>()?,
            ),
            PropertyPath::Alternative(xs) => CPath::Alt(
                xs.iter()
                    .map(|x| Self::compile_checked(x, resolve, check))
                    .collect::<sparkles_core::Result<_>>()?,
            ),
        })
    }

    /// Value nodes reachable from `node` (distinct, in discovery order).
    pub fn eval(&self, data: &DataGraph, node: Id) -> anyhow::Result<Vec<Id>> {
        self.eval_checked(data, node, || Ok(()))
    }

    pub fn eval_checked(
        &self,
        data: &DataGraph,
        node: Id,
        check: impl Fn() -> sparkles_core::Result<()>,
    ) -> anyhow::Result<Vec<Id>> {
        let mut out = Vec::new();
        let mut seen = FxHashSet::default();
        self.eval_into(data, node, false, &check, &mut |v| {
            if seen.insert(v) {
                out.push(v);
            }
        })?;
        Ok(out)
    }

    /// The distinct value nodes reachable from `node`, or `None` as soon as there are
    /// more than `limit` of them. The predicate steps stream their index scans and the
    /// last step of a sequence emits as it scans, so a node with many incoming or
    /// outgoing edges stops the walk once the limit is passed instead of reading every
    /// edge first. The steps before the last one of a sequence are still collected.
    #[cfg(test)]
    pub fn eval_bounded(
        &self,
        data: &DataGraph,
        node: Id,
        limit: usize,
    ) -> anyhow::Result<Option<Vec<Id>>> {
        let mut out = Vec::new();
        let opts = Default::default();
        let mut work = crate::incremental::bounded::Work::new(&opts, u64::MAX);
        let n = self.stream_bounded(data, node, limit, &mut work, &mut |v| {
            out.push(v);
            true
        })?;
        Ok(n.map(|_| out))
    }

    /// Stream the distinct value nodes reachable from `node` to `f` as the walk finds
    /// them, and `f` returns `false` to stop the walk. Returns how many there were, or
    /// `None` when `f` stopped the walk or there were more than `limit` of them. The
    /// predicate steps stream their index scans and the last step of a sequence emits
    /// as it scans, so the edges after the stopping value are not read. The steps
    /// before the last one of a sequence are still collected.
    pub fn stream_bounded(
        &self,
        data: &DataGraph,
        node: Id,
        limit: usize,
        work: &mut crate::incremental::bounded::Work<'_>,
        f: &mut dyn FnMut(Id) -> bool,
    ) -> anyhow::Result<Option<usize>> {
        use sparkles_core::error::{Budget, BudgetKind, Error};
        let mut seen = FxHashSet::default();
        let result =
            crate::incremental::bounded::visit(self, data, node, false, work, &mut |v, work| {
                if !seen.contains(&v) {
                    work.charge()?;
                    if seen.len() == limit || !f(v) {
                        return Err(Error::BudgetExceeded(Budget {
                            kind: BudgetKind::ValidationWork,
                            limit: limit as u64,
                            requested: (limit as u64).saturating_add(1),
                        }));
                    }
                    seen.insert(v);
                }
                Ok(())
            });
        match result {
            Ok(()) => Ok(Some(seen.len())),
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ValidationWork => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn eval_into(
        &self,
        data: &DataGraph,
        node: Id,
        inverse: bool,
        check: &impl Fn() -> sparkles_core::Result<()>,
        emit: &mut dyn FnMut(Id),
    ) -> anyhow::Result<()> {
        check()?;
        match self {
            CPath::Pred(p) => {
                let vs = if inverse {
                    data.subjects_checked(*p, node, check)?
                } else {
                    data.objects_checked(node, *p, check)?
                };
                for value in vs {
                    check()?;
                    emit(value);
                }
            }
            CPath::Inverse(x) => x.eval_into(data, node, !inverse, check, emit)?,
            CPath::Alt(xs) => {
                for x in xs {
                    x.eval_into(data, node, inverse, check, emit)?;
                }
            }
            CPath::Seq(xs) => {
                let mut cur = vec![node];
                let order: Box<dyn Iterator<Item = &CPath>> = if inverse {
                    Box::new(xs.iter().rev())
                } else {
                    Box::new(xs.iter())
                };
                for x in order {
                    check()?;
                    let mut next = Vec::new();
                    let mut seen = FxHashSet::default();
                    for n in cur {
                        x.eval_into(data, n, inverse, check, &mut |v| {
                            if seen.insert(v) {
                                next.push(v);
                            }
                        })?;
                    }
                    cur = next;
                }
                for value in cur {
                    check()?;
                    emit(value);
                }
            }
            CPath::ZeroOrOne(x) => {
                emit(node);
                x.eval_into(data, node, inverse, check, emit)?;
            }
            CPath::ZeroOrMore(x) | CPath::OneOrMore(x) => {
                let zero = matches!(self, CPath::ZeroOrMore(_));
                let mut seen = FxHashSet::default();
                if zero {
                    seen.insert(node);
                    emit(node);
                }
                let mut frontier = vec![node];
                while let Some(n) = frontier.pop() {
                    let mut step = Vec::new();
                    x.eval_into(data, n, inverse, check, &mut |v| step.push(v))?;
                    for v in step {
                        check()?;
                        if seen.insert(v) {
                            emit(v);
                            frontier.push(v);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

// ============================================================================ bounded suffix & closure cache

/// Compact identifier for a canonicalized, inverse-pushed sub-path in a [`PathArena`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SubPathId(u32);

/// Canonicalized, inverse-pushed sub-path node.
///
/// Pushing `Inverse` down to leaf predicates and reversing sequences ensures that
/// structurally equivalent suffixes (such as `^(a / b)` and `^b / ^a`, or the
/// `rdfs:subClassOf*` tail of `rdf:type / rdfs:subClassOf*`) share one [`SubPathId`]
/// across all shapes and node expressions in a validation run.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum NormPath {
    Identity,
    Pred {
        pred: Id,
        inverse: bool,
    },
    SeqStep {
        head: SubPathId,
        tail: SubPathId,
    },
    Alt(Vec<SubPathId>),
    ZeroOrOne(SubPathId),
    ZeroOrMore(SubPathId),
    OneOrMore {
        inner: SubPathId,
        zero_or_more: SubPathId,
    },
}

/// Arena of canonicalized sub-paths compiled once per validation [`Engine`](crate::validate::Engine).
#[derive(Default)]
pub(crate) struct PathArena {
    nodes: Vec<NormPath>,
    intern: FxHashMap<NormPath, SubPathId>,
}

impl PathArena {
    fn intern(&mut self, node: NormPath) -> SubPathId {
        if let Some(&id) = self.intern.get(&node) {
            return id;
        }
        let id = SubPathId(
            u32::try_from(self.nodes.len()).expect("SHACL path arena exceeded u32::MAX sub-paths"),
        );
        self.nodes.push(node.clone());
        self.intern.insert(node, id);
        id
    }

    #[inline]
    fn get(&self, id: SubPathId) -> &NormPath {
        &self.nodes[id.0 as usize]
    }

    /// Lower a compiled [`CPath`] into canonical inverse-pushed sub-paths with
    /// right-nested sequence suffixes.
    pub(crate) fn lower_checked(
        &mut self,
        path: &CPath,
        check: &impl Fn() -> sparkles_core::Result<()>,
    ) -> sparkles_core::Result<SubPathId> {
        self.lower_inner(path, false, check)
    }

    fn lower_inner(
        &mut self,
        path: &CPath,
        inverse: bool,
        check: &impl Fn() -> sparkles_core::Result<()>,
    ) -> sparkles_core::Result<SubPathId> {
        check()?;
        match path {
            CPath::Pred(pred) => Ok(self.intern(NormPath::Pred {
                pred: *pred,
                inverse,
            })),
            CPath::Inverse(inner) => self.lower_inner(inner, !inverse, check),
            CPath::Alt(branches) => {
                let mut lowered = Vec::with_capacity(branches.len());
                for (i, branch) in branches.iter().enumerate() {
                    if i.is_multiple_of(256) {
                        check()?;
                    }
                    lowered.push(self.lower_inner(branch, inverse, check)?);
                }
                match lowered.as_slice() {
                    [] => Ok(self.intern(NormPath::Alt(Vec::new()))),
                    [only] => Ok(*only),
                    _ => Ok(self.intern(NormPath::Alt(lowered))),
                }
            }
            CPath::Seq(steps) => {
                if steps.is_empty() {
                    return Ok(self.intern(NormPath::Identity));
                }
                // Lower in execution order: forward for `!inverse`, reversed for `inverse`.
                let mut lowered = Vec::with_capacity(steps.len());
                if inverse {
                    for (i, step) in steps.iter().rev().enumerate() {
                        if i.is_multiple_of(256) {
                            check()?;
                        }
                        lowered.push(self.lower_inner(step, true, check)?);
                    }
                } else {
                    for (i, step) in steps.iter().enumerate() {
                        if i.is_multiple_of(256) {
                            check()?;
                        }
                        lowered.push(self.lower_inner(step, false, check)?);
                    }
                }
                // Fold right-to-left iteratively so every suffix gets its own `SubPathId`
                // without deep Rust stack recursion.
                let mut tail = lowered.pop().expect("non-empty sequence");
                while let Some(head) = lowered.pop() {
                    tail = self.intern(NormPath::SeqStep { head, tail });
                }
                Ok(tail)
            }
            CPath::ZeroOrOne(inner) => {
                let inner = self.lower_inner(inner, inverse, check)?;
                Ok(self.intern(NormPath::ZeroOrOne(inner)))
            }
            CPath::ZeroOrMore(inner) => {
                let inner = self.lower_inner(inner, inverse, check)?;
                Ok(self.intern(NormPath::ZeroOrMore(inner)))
            }
            CPath::OneOrMore(inner) => {
                let inner = self.lower_inner(inner, inverse, check)?;
                let zero_or_more = self.intern(NormPath::ZeroOrMore(inner));
                Ok(self.intern(NormPath::OneOrMore {
                    inner,
                    zero_or_more,
                }))
            }
        }
    }
}

/// Default upper bound on memory retained by [`PathCache`] (16 MiB).
const DEFAULT_PATH_CACHE_BYTES: usize = 16 << 20;

/// Below this explicit memory budget, disable path caching so tight memory caps are not
/// disturbed by auxiliary cache overhead.
const MIN_PATH_CACHE_BUDGET: u64 = 256 * 1024;

/// Maximum lock shards for concurrent parallel validation.
const MAX_PATH_CACHE_SHARDS: usize = 32;

/// Minimum usable budget per shard when selecting a multi-shard layout.
const MIN_SHARD_BUDGET_BYTES: usize = 2048;

/// Minimum usable budget for a single-shard cache (allows tiny explicit caps in tests).
const MIN_SINGLE_SHARD_BUDGET_BYTES: usize = 512;

type PathCacheKey = (SubPathId, Id);
type PathMapEntry = (PathCacheKey, CachedSlice);

/// Exact heap allocation size of `ArcInner<T>` (two `AtomicUsize` refcounts plus aligned `T`),
/// matching `sparkles_budget`'s `arc_layout`.
const fn arc_inner_bytes<T>() -> usize {
    let counts = 2 * std::mem::size_of::<AtomicUsize>();
    let align_t = std::mem::align_of::<T>();
    let align_u = std::mem::align_of::<AtomicUsize>();
    let align = if align_t > align_u { align_t } else { align_u };
    let t_offset = (counts + align_t - 1) & !(align_t - 1);
    let raw = t_offset + std::mem::size_of::<T>();
    (raw + align - 1) & !(align - 1)
}

#[cfg(test)]
thread_local! {
    static TEST_LIVE_BYTES: std::cell::RefCell<Option<Arc<AtomicUsize>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
#[inline]
fn test_add_live_bytes(bytes: usize) {
    TEST_LIVE_BYTES.with(|cell| {
        if let Some(counter) = cell.borrow().as_ref() {
            counter.fetch_add(bytes, Ordering::AcqRel);
        }
    });
}

#[cfg(test)]
#[inline]
fn test_sub_live_bytes(bytes: usize) {
    TEST_LIVE_BYTES.with(|cell| {
        if let Some(counter) = cell.borrow().as_ref() {
            counter.fetch_sub(bytes, Ordering::AcqRel);
        }
    });
}

/// Sized `Arc` owner with no `Weak`/raw conversions whose `Drop` consumes the `Arc` through
/// `Arc::into_inner` so the `ArcInner<T>` heap box is deallocated before `T` (and any
/// `MemoryLease` inside `T`) is dropped. Mirrors `sparkles_budget::Shared`.
struct Shared<T>(Option<Arc<T>>);

impl<T> Shared<T> {
    fn new(value: T) -> Self {
        #[cfg(test)]
        test_add_live_bytes(arc_inner_bytes::<T>());
        Self(Some(Arc::new(value)))
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> std::ops::Deref for Shared<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0.as_deref().expect("live shared owner")
    }
}

impl<T> Drop for Shared<T> {
    fn drop(&mut self) {
        if let Some(value) = self.0.take().and_then(Arc::into_inner) {
            #[cfg(test)]
            test_sub_live_bytes(arc_inner_bytes::<T>());
            drop(value);
        }
    }
}

/// Heap `[Id]` buffer wrapper with zero extra fields so tests can verify the buffer is freed
/// before its enclosing `CachedSliceInner`'s parent lease is released.
struct SlicePayload(Box<[Id]>);

impl SlicePayload {
    fn from_vec(vals: Vec<Id>) -> Self {
        let boxed = vals.into_boxed_slice();
        #[cfg(test)]
        test_add_live_bytes(std::mem::size_of_val(boxed.as_ref()));
        Self(boxed)
    }

    #[inline]
    fn as_slice(&self) -> &[Id] {
        &self.0
    }
}

#[cfg(test)]
impl Drop for SlicePayload {
    fn drop(&mut self) {
        let bytes = std::mem::size_of_val(self.0.as_ref());
        let old = std::mem::replace(&mut self.0, Box::new([]));
        drop(old);
        test_sub_live_bytes(bytes);
    }
}

/// Per-shard live payload byte counter that carries its own parent reservation for its
/// `ArcInner` allocation, so an evicted reader outliving `PathCache` teardown keeps both the
/// slice and the counter's `Arc` box reserved until the last reference drops.
struct LiveCounterInner {
    bytes: AtomicUsize,
    _lease: Option<MemoryLease>,
}

const ARC_LIVE_COUNTER_BYTES: usize = arc_inner_bytes::<LiveCounterInner>();

#[derive(Clone)]
struct LiveCounter(Shared<LiveCounterInner>);

impl LiveCounter {
    fn try_new(parent: Option<&ParentHandle>) -> Result<Self, sparkles_budget::ParentRefused> {
        let lease = match parent {
            Some(p) => Some(p.reserve(ARC_LIVE_COUNTER_BYTES as u64)?),
            None => None,
        };
        Ok(Self(Shared::new(LiveCounterInner {
            bytes: AtomicUsize::new(0),
            _lease: lease,
        })))
    }

    #[inline]
    fn load(&self) -> usize {
        self.0.bytes.load(Ordering::Acquire)
    }

    #[inline]
    fn add(&self, bytes: usize) {
        self.0.bytes.fetch_add(bytes, Ordering::AcqRel);
    }

    #[inline]
    fn sub(&self, bytes: usize) {
        self.0.bytes.fetch_sub(bytes, Ordering::AcqRel);
    }
}

/// Decrements the owning shard's live payload byte counter when the last [`CachedSlice`]
/// reference drops (including after shard eviction while an active reader still holds it).
struct LiveBytesGuard {
    counter: LiveCounter,
    bytes: usize,
}

impl Drop for LiveBytesGuard {
    fn drop(&mut self) {
        self.counter.sub(self.bytes);
    }
}

/// Inner payload of a [`CachedSlice`].
///
/// Field drop order is significant:
/// 1. `Shared<CachedSliceInner>::drop` deallocates the `ArcInner` box via `Arc::into_inner`
///    before dropping `CachedSliceInner`.
/// 2. `ids` frees the `[Id]` heap buffer.
/// 3. `_lease` releases the entry's parent credit only after both allocations are freed.
/// 4. `_live_guard` decrements the shard's live byte counter and drops its `LiveCounter`
///    handle (which, if last, frees the counter's `ArcInner` box before releasing its lease).
struct CachedSliceInner {
    ids: SlicePayload,
    _lease: Option<MemoryLease>,
    _live_guard: LiveBytesGuard,
}

/// A deduplicated value slice stored in [`PathCache`].
#[derive(Clone)]
pub(crate) struct CachedSlice(Shared<CachedSliceInner>);

/// Heap allocation size of `ArcInner<CachedSliceInner>`.
const ARC_CACHED_SLICE_HEADER: usize = arc_inner_bytes::<CachedSliceInner>();

#[inline]
const fn arc_cached_slice_bytes(len: usize) -> usize {
    ARC_CACHED_SLICE_HEADER.saturating_add(len.saturating_mul(std::mem::size_of::<Id>()))
}

/// Usable entry capacity of a hashbrown SwissTable with `buckets` physical buckets.
#[inline]
const fn usable_capacity(buckets: usize) -> usize {
    if buckets == 0 {
        0
    } else if buckets < 8 {
        buckets - 1
    } else {
        (buckets / 8) * 7
    }
}

#[inline]
const fn queue_bytes_for_cap(cap: usize) -> usize {
    if cap == 0 {
        0
    } else {
        let slots = cap.next_power_of_two();
        let slots = if slots < 8 { 8 } else { slots };
        slots.saturating_mul(std::mem::size_of::<PathCacheKey>())
    }
}

impl CachedSlice {
    #[inline]
    pub(crate) fn as_slice(&self) -> &[Id] {
        self.0.ids.as_slice()
    }
}

/// Distinct value nodes produced by path evaluation, avoiding copies on cache hits.
pub(crate) enum PathValues {
    Cached(CachedSlice),
    Owned(Vec<Id>),
}

impl PathValues {
    #[inline]
    pub(crate) fn as_slice(&self) -> &[Id] {
        match self {
            Self::Cached(c) => c.as_slice(),
            Self::Owned(v) => v.as_slice(),
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    #[inline]
    pub(crate) fn into_vec(self) -> Vec<Id> {
        match self {
            Self::Cached(c) => c.as_slice().to_vec(),
            Self::Owned(v) => v,
        }
    }
}

struct PathShardState {
    map: FxHashMap<PathCacheKey, CachedSlice>,
    order: VecDeque<PathCacheKey>,
    /// Monotonic physical bucket count of `map` (unlike `HashMap::capacity()`, this never
    /// shrinks when SwissTable tombstones accumulate).
    physical_buckets: usize,
    /// Monotonic physical capacity of `order`.
    physical_queue_cap: usize,
    /// Total bytes across all live `CachedSlice`s allocated by this shard, including
    /// evicted slices still held by active readers.
    live_payload_bytes: LiveCounter,
    // Declared LAST so `map` and `order` drop before releasing their parent credit.
    container_lease: Option<MemoryLease>,
}

impl PathShardState {
    fn new(live_payload_bytes: LiveCounter) -> Self {
        Self {
            map: FxHashMap::default(),
            order: VecDeque::new(),
            physical_buckets: 0,
            physical_queue_cap: 0,
            live_payload_bytes,
            container_lease: None,
        }
    }
}

type PathShard = RwLock<PathShardState>;

/// Fixed per-shard overhead: the `RwLock<PathShardState>` element in `shards` plus its
/// self-leased `LiveCounter` `ArcInner`.
const SHARD_FIXED_OVERHEAD: usize = std::mem::size_of::<PathShard>() + ARC_LIVE_COUNTER_BYTES;

/// Query-scoped, strictly byte-bounded sharded cache for complex SHACL property-path
/// suffixes and transitive closures.
pub(crate) struct PathCache {
    cap_bytes: usize,
    shard_byte_budget: usize,
    max_entry_bytes: usize,
    max_buckets_per_shard: usize,
    max_entries_per_shard: usize,
    parent: Option<ParentHandle>,
    shards: Box<[PathShard]>,
    // Declared AFTER `shards` so the shard array drops before releasing its parent credit.
    array_lease: Option<MemoryLease>,
    #[cfg(test)]
    hits: AtomicUsize,
    #[cfg(test)]
    evictions: AtomicUsize,
}

impl PathCache {
    pub(crate) fn new(
        mem_budget: Option<u64>,
        parent: Option<ParentHandle>,
        enabled: bool,
    ) -> Self {
        if !enabled {
            return Self::disabled(parent);
        }
        Self::with_cap_bytes(Self::cap_from_budget(mem_budget), parent)
    }

    pub(crate) fn disabled(parent: Option<ParentHandle>) -> Self {
        Self {
            cap_bytes: 0,
            shard_byte_budget: 0,
            max_entry_bytes: 0,
            max_buckets_per_shard: 0,
            max_entries_per_shard: 0,
            parent,
            shards: Box::new([]),
            array_lease: None,
            #[cfg(test)]
            hits: AtomicUsize::new(0),
            #[cfg(test)]
            evictions: AtomicUsize::new(0),
        }
    }

    pub(crate) fn with_cap_bytes(cap_bytes: usize, parent: Option<ParentHandle>) -> Self {
        let (num_shards, shard_byte_budget, max_entry_bytes, max_buckets, max_entries) =
            Self::layout_for_cap(cap_bytes);
        if num_shards == 0 || max_entries == 0 {
            return Self::disabled(parent);
        }
        let array_bytes = num_shards * std::mem::size_of::<PathShard>();
        let array_lease = match &parent {
            Some(p) => match p.reserve(array_bytes as u64) {
                Ok(lease) => Some(lease),
                Err(_) => return Self::disabled(parent),
            },
            None => None,
        };
        let mut shards_vec = Vec::with_capacity(num_shards);
        for _ in 0..num_shards {
            let Ok(counter) = LiveCounter::try_new(parent.as_ref()) else {
                drop(shards_vec);
                drop(array_lease);
                return Self::disabled(parent);
            };
            shards_vec.push(RwLock::new(PathShardState::new(counter)));
        }
        let shards = shards_vec.into_boxed_slice();
        Self {
            cap_bytes,
            shard_byte_budget,
            max_entry_bytes,
            max_buckets_per_shard: max_buckets,
            max_entries_per_shard: max_entries,
            parent,
            shards,
            array_lease,
            #[cfg(test)]
            hits: AtomicUsize::new(0),
            #[cfg(test)]
            evictions: AtomicUsize::new(0),
        }
    }

    fn cap_from_budget(mem_budget: Option<u64>) -> usize {
        match mem_budget {
            Some(m) if m < MIN_PATH_CACHE_BUDGET => 0,
            Some(m) => ((m / 8) as usize).min(DEFAULT_PATH_CACHE_BYTES),
            None => DEFAULT_PATH_CACHE_BYTES,
        }
    }

    /// Pick `(num_shards, shard_byte_budget, max_entry_bytes, max_buckets, max_entries)`.
    /// Capping `max_entries < usable_capacity(max_buckets) / 2` guarantees hashbrown's
    /// SwissTable always rehashes tombstones in place once at `max_buckets` rather than
    /// doubling capacity under FIFO churn.
    fn layout_for_cap(cap_bytes: usize) -> (usize, usize, usize, usize, usize) {
        let container_limits = |shard_budget: usize| -> (usize, usize) {
            let max_container = shard_budget / 2;
            let mut max_buckets = 0usize;
            let mut max_entries = 0usize;
            // Start at 8 buckets (usable = 7, usable / 2 = 3, max_entries = 2) because a
            // 4-bucket table has usable = 3 (usable / 2 = 1) and can double even at 1 item.
            let mut buckets = 8usize;
            loop {
                let entries = (usable_capacity(buckets) / 2).saturating_sub(1);
                let steady = hash_table_bytes::<PathMapEntry>(buckets)
                    .saturating_add(queue_bytes_for_cap(entries));
                // Ensure even the final doubling into `buckets` fits within `shard_budget`.
                let prev_map = hash_table_bytes::<PathMapEntry>(buckets / 2);
                let grow_peak = steady.saturating_add(prev_map);
                if entries > 0 && steady <= max_container && grow_peak <= shard_budget {
                    max_buckets = buckets;
                    max_entries = entries;
                } else {
                    break;
                }
                match buckets.checked_mul(2) {
                    Some(next) => buckets = next,
                    None => break,
                }
            }
            (max_buckets, max_entries)
        };
        let mut num_shards = MAX_PATH_CACHE_SHARDS;
        while num_shards >= 1 {
            let min_total =
                num_shards.saturating_mul(SHARD_FIXED_OVERHEAD + MIN_SHARD_BUDGET_BYTES);
            if cap_bytes >= min_total {
                let shard_budget = (cap_bytes - num_shards * SHARD_FIXED_OVERHEAD) / num_shards;
                let (max_buckets, max_entries) = container_limits(shard_budget);
                if max_entries > 0 {
                    return (
                        num_shards,
                        shard_budget,
                        shard_budget / 2,
                        max_buckets,
                        max_entries,
                    );
                }
            }
            num_shards /= 2;
        }
        if cap_bytes >= SHARD_FIXED_OVERHEAD + MIN_SINGLE_SHARD_BUDGET_BYTES {
            let shard_budget = cap_bytes - SHARD_FIXED_OVERHEAD;
            let (max_buckets, max_entries) = container_limits(shard_budget);
            if max_entries > 0 {
                return (1, shard_budget, shard_budget / 2, max_buckets, max_entries);
            }
        }
        (0, 0, 0, 0, 0)
    }

    /// Tighten the cache capacity if an enclosing caller supplies a smaller memory budget.
    pub(crate) fn tighten_budget(&mut self, mem_budget: Option<u64>) {
        if self.shards.is_empty() {
            return;
        }
        let new_cap = Self::cap_from_budget(mem_budget);
        if new_cap < self.cap_bytes {
            // Release existing shards before releasing `array_lease`, then rebuild.
            self.shards = Box::new([]);
            self.array_lease = None;
            let parent = self.parent.clone();
            *self = Self::with_cap_bytes(new_cap, parent);
        }
    }

    #[inline]
    pub(crate) fn is_enabled(&self) -> bool {
        !self.shards.is_empty() && self.shard_byte_budget > 0
    }

    /// Maximum number of `Id`s that can ever fit in a single cached slice.
    #[inline]
    pub(crate) fn max_entry_ids(&self) -> usize {
        self.max_entry_bytes.saturating_sub(ARC_CACHED_SLICE_HEADER) / std::mem::size_of::<Id>()
    }

    #[inline]
    fn shard_idx(&self, sub: SubPathId, node: Id) -> usize {
        let h = (sub.0 as u64).wrapping_mul(0x517cc1b727220a95)
            ^ node.0.wrapping_mul(0x9e3779b97f4a7c15);
        ((h ^ (h >> 32)) as usize) & (self.shards.len() - 1)
    }

    #[inline]
    pub(crate) fn get(&self, sub: SubPathId, node: Id) -> Option<CachedSlice> {
        if self.shards.is_empty() {
            return None;
        }
        let hit = self.shards[self.shard_idx(sub, node)]
            .read()
            .unwrap()
            .map
            .get(&(sub, node))
            .cloned();
        #[cfg(test)]
        if hit.is_some() {
            self.hits.fetch_add(1, Ordering::Relaxed);
        }
        hit
    }

    /// Pre-admit and insert `(sub, node) -> vals` into the cache, evicting oldest entries in
    /// the shard as needed. Falls back cleanly (returning `PathValues::Owned(vals)`) if the
    /// entry exceeds the shard/entry byte cap or the parent memory budget refuses admission.
    pub(crate) fn insert(&self, sub: SubPathId, node: Id, vals: Vec<Id>) -> PathValues {
        if self.shards.is_empty() {
            return PathValues::Owned(vals);
        }
        let entry_bytes = arc_cached_slice_bytes(vals.len());
        if entry_bytes > self.max_entry_bytes {
            return PathValues::Owned(vals);
        }
        let key = (sub, node);
        let mut state = self.shards[self.shard_idx(sub, node)].write().unwrap();
        if let Some(existing) = state.map.get(&key) {
            return PathValues::Cached(existing.clone());
        }

        // Compute conservative peak bytes using true monotonic physical container sizes and
        // live payload bytes (which still include evicted slices held by active readers).
        // Because `max_entries_per_shard < usable_capacity(max_buckets_per_shard) / 2`,
        // hashbrown always rehashes tombstones in place once at `max_buckets_per_shard`.
        let max_buckets = self.max_buckets_per_shard;
        let peak_for = |state: &PathShardState| -> (usize, usize) {
            let cur_buckets = state.physical_buckets;
            let cur_map = hash_table_bytes::<PathMapEntry>(cur_buckets);
            let cur_q = queue_bytes_for_cap(state.physical_queue_cap);
            let next_len = state.map.len() + 1;
            let next_buckets = if cur_buckets == 0 {
                // First insert allocates 4 buckets (conservatively cap at 8 if allowed).
                8usize.min(max_buckets)
            } else if cur_buckets < max_buckets
                && (next_len > state.map.capacity() || next_len >= usable_capacity(cur_buckets) / 2)
            {
                cur_buckets.saturating_mul(2).min(max_buckets)
            } else {
                cur_buckets
            };
            let next_map = hash_table_bytes::<PathMapEntry>(next_buckets);
            let map_grow_peak = if next_map > cur_map { next_map } else { 0 };
            let q_grows = next_len > state.order.capacity();
            let next_q = if q_grows {
                queue_bytes_for_cap(next_len).max(cur_q)
            } else {
                cur_q
            };
            let q_grow_peak = if next_q > cur_q { next_q } else { 0 };
            let container_peak = cur_map
                .saturating_add(cur_q)
                .saturating_add(map_grow_peak)
                .saturating_add(q_grow_peak);
            let live_payload = state.live_payload_bytes.load();
            let total_peak = container_peak
                .saturating_add(live_payload)
                .saturating_add(entry_bytes);
            (total_peak, container_peak)
        };

        loop {
            let (total_peak, _) = peak_for(&state);
            if state.map.len() < self.max_entries_per_shard && total_peak <= self.shard_byte_budget
            {
                break;
            }
            let Some(old_key) = state.order.pop_front() else {
                return PathValues::Owned(vals);
            };
            if let Some(old_val) = state.map.remove(&old_key) {
                // Dropping `old_val` immediately decrements `live_payload_bytes` if no
                // reader holds a clone, or keeps those bytes charged while still held.
                drop(old_val);
                #[cfg(test)]
                self.evictions.fetch_add(1, Ordering::Relaxed);
            }
        }

        let (total_peak, container_peak) = peak_for(&state);
        if total_peak > self.shard_byte_budget {
            return PathValues::Owned(vals);
        }

        // Pre-admit container growth peak and entry payload against any enclosing memory parent.
        let mut entry_lease = None;
        let mut grew_container_by = 0u64;
        if let Some(parent) = &self.parent {
            let held = state.container_lease.as_ref().map_or(0, MemoryLease::bytes);
            let need_container = (container_peak as u64).saturating_sub(held);
            if need_container > 0 {
                let grow_res = match &mut state.container_lease {
                    Some(lease) => lease.try_grow(need_container),
                    None => match parent.reserve(need_container) {
                        Ok(lease) => {
                            state.container_lease = Some(lease);
                            Ok(())
                        }
                        Err(e) => Err(e),
                    },
                };
                if grow_res.is_err() {
                    return PathValues::Owned(vals);
                }
                grew_container_by = need_container;
            }
            match parent.reserve(entry_bytes as u64) {
                Ok(lease) => entry_lease = Some(lease),
                Err(_) => {
                    if grew_container_by > 0
                        && let Some(lease) = &mut state.container_lease
                    {
                        let _ = lease.shrink(grew_container_by);
                    }
                    return PathValues::Owned(vals);
                }
            }
        }

        state.live_payload_bytes.add(entry_bytes);
        let slice = CachedSlice(Shared::new(CachedSliceInner {
            ids: SlicePayload::from_vec(vals),
            _lease: entry_lease,
            _live_guard: LiveBytesGuard {
                counter: state.live_payload_bytes.clone(),
                bytes: entry_bytes,
            },
        }));
        state.map.insert(key, slice.clone());
        state.order.push_back(key);
        state.physical_buckets = state
            .physical_buckets
            .max(hash_buckets_for_len(state.map.capacity()));
        state.physical_queue_cap = state.physical_queue_cap.max(state.order.capacity());
        debug_assert!(
            state.physical_buckets <= self.max_buckets_per_shard,
            "hashbrown grew past max_buckets_per_shard: {} > {} (len={}, cap={})",
            state.physical_buckets,
            self.max_buckets_per_shard,
            state.map.len(),
            state.map.capacity()
        );

        // Release temporary growth-overlap credit after the old container buffer is freed.
        let steady_container = hash_table_bytes::<PathMapEntry>(state.physical_buckets)
            .saturating_add(queue_bytes_for_cap(state.physical_queue_cap))
            as u64;
        if let Some(lease) = &mut state.container_lease
            && lease.bytes() > steady_container
        {
            let _ = lease.shrink(lease.bytes() - steady_container);
        }

        PathValues::Cached(slice)
    }

    #[cfg(test)]
    pub(crate) fn hits(&self) -> usize {
        self.hits.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn evictions(&self) -> usize {
        self.evictions.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn max_physical_buckets(&self) -> usize {
        self.shards
            .iter()
            .map(|s| s.read().unwrap().physical_buckets)
            .max()
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn max_buckets_per_shard(&self) -> usize {
        self.max_buckets_per_shard
    }

    #[cfg(test)]
    pub(crate) fn allocated_bytes_upper_bound(&self) -> usize {
        let mut total = self.shards.len() * SHARD_FIXED_OVERHEAD;
        for shard in self.shards.iter() {
            let state = shard.read().unwrap();
            total += hash_table_bytes::<PathMapEntry>(state.physical_buckets);
            total += queue_bytes_for_cap(state.physical_queue_cap);
            total += state.live_payload_bytes.load();
        }
        total
    }
}

#[cfg(test)]
thread_local! {
    static PRED_STEP_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn take_pred_step_reads() -> usize {
    PRED_STEP_READS.replace(0)
}

/// Evaluate a lowered [`SubPathId`] over `data` using the bounded [`PathCache`].
pub(crate) fn eval_subpath_checked(
    arena: &PathArena,
    cache: &PathCache,
    sub: SubPathId,
    data: &DataGraph,
    node: Id,
    check: &impl Fn() -> sparkles_core::Result<()>,
) -> anyhow::Result<PathValues> {
    eval_subpath_inner(arena, cache, sub, data, node, true, check)
}

fn eval_subpath_inner(
    arena: &PathArena,
    cache: &PathCache,
    sub: SubPathId,
    data: &DataGraph,
    node: Id,
    is_root: bool,
    check: &impl Fn() -> sparkles_core::Result<()>,
) -> anyhow::Result<PathValues> {
    stacker::maybe_grow(32 * 1024, 1024 * 1024, || {
        check()?;
        match arena.get(sub) {
            NormPath::Identity => Ok(PathValues::Owned(vec![node])),
            NormPath::Pred { pred, inverse } => {
                if !is_root && let Some(hit) = cache.get(sub, node) {
                    return Ok(PathValues::Cached(hit));
                }
                #[cfg(test)]
                PRED_STEP_READS.with(|c| c.set(c.get() + 1));
                let vs = if *inverse {
                    data.subjects_checked(*pred, node, check)?
                } else {
                    data.objects_checked(node, *pred, check)?
                };
                if !is_root {
                    Ok(cache.insert(sub, node, vs))
                } else {
                    Ok(PathValues::Owned(vs))
                }
            }
            NormPath::SeqStep { head, tail } => {
                if !is_root && let Some(hit) = cache.get(sub, node) {
                    return Ok(PathValues::Cached(hit));
                }
                let mid = eval_subpath_inner(arena, cache, *head, data, node, is_root, check)?;
                match mid.as_slice() {
                    [] => {
                        if !is_root {
                            Ok(cache.insert(sub, node, Vec::new()))
                        } else {
                            Ok(PathValues::Owned(Vec::new()))
                        }
                    }
                    [only] => {
                        let res =
                            eval_subpath_inner(arena, cache, *tail, data, *only, false, check)?;
                        if is_root {
                            Ok(res)
                        } else {
                            Ok(cache.insert(sub, node, res.into_vec()))
                        }
                    }
                    many => {
                        let mut out = Vec::new();
                        let mut seen = FxHashSet::default();
                        for (i, &m) in many.iter().enumerate() {
                            if i.is_multiple_of(256) {
                                check()?;
                            }
                            let tail_vals =
                                eval_subpath_inner(arena, cache, *tail, data, m, false, check)?;
                            for (j, &v) in tail_vals.as_slice().iter().enumerate() {
                                if j.is_multiple_of(256) {
                                    check()?;
                                }
                                if seen.insert(v) {
                                    out.push(v);
                                }
                            }
                        }
                        if !is_root {
                            Ok(cache.insert(sub, node, out))
                        } else {
                            Ok(PathValues::Owned(out))
                        }
                    }
                }
            }
            NormPath::Alt(branches) => {
                if !is_root && let Some(hit) = cache.get(sub, node) {
                    return Ok(PathValues::Cached(hit));
                }
                let mut out = Vec::new();
                let mut seen = FxHashSet::default();
                for &branch in branches {
                    check()?;
                    let vals =
                        eval_subpath_inner(arena, cache, branch, data, node, is_root, check)?;
                    for (j, &v) in vals.as_slice().iter().enumerate() {
                        if j.is_multiple_of(256) {
                            check()?;
                        }
                        if seen.insert(v) {
                            out.push(v);
                        }
                    }
                }
                if !is_root {
                    Ok(cache.insert(sub, node, out))
                } else {
                    Ok(PathValues::Owned(out))
                }
            }
            NormPath::ZeroOrOne(inner) => {
                if !is_root && let Some(hit) = cache.get(sub, node) {
                    return Ok(PathValues::Cached(hit));
                }
                let step = eval_subpath_inner(arena, cache, *inner, data, node, is_root, check)?;
                let mut out = Vec::with_capacity(1 + step.as_slice().len());
                let mut seen = FxHashSet::default();
                seen.insert(node);
                out.push(node);
                for (j, &v) in step.as_slice().iter().enumerate() {
                    if j.is_multiple_of(256) {
                        check()?;
                    }
                    if seen.insert(v) {
                        out.push(v);
                    }
                }
                if !is_root {
                    Ok(cache.insert(sub, node, out))
                } else {
                    Ok(PathValues::Owned(out))
                }
            }
            NormPath::ZeroOrMore(inner) => {
                if let Some(hit) = cache.get(sub, node) {
                    return Ok(PathValues::Cached(hit));
                }
                if is_root {
                    eval_root_closure(arena, cache, sub, sub, *inner, true, data, node, check)
                } else {
                    eval_closure_cached(arena, cache, sub, sub, *inner, true, data, node, check)
                }
            }
            NormPath::OneOrMore {
                inner,
                zero_or_more,
            } => {
                if let Some(hit) = cache.get(sub, node) {
                    return Ok(PathValues::Cached(hit));
                }
                if is_root {
                    eval_root_closure(
                        arena,
                        cache,
                        sub,
                        *zero_or_more,
                        *inner,
                        false,
                        data,
                        node,
                        check,
                    )
                } else {
                    eval_closure_cached(
                        arena,
                        cache,
                        sub,
                        *zero_or_more,
                        *inner,
                        false,
                        data,
                        node,
                        check,
                    )
                }
            }
        }
    })
}

enum ClosureAttempt {
    Complete(PathValues),
    Oversized {
        visited: Vec<Id>,
        remaining_frontier: Vec<Id>,
    },
}

/// Evaluate a root `ZeroOrMore` (`zero = true`) or `OneOrMore` (`zero = false`) closure.
///
/// Caches each immediate successor's `ZeroOrMore` closure when it fits within
/// `max_entry_ids` and is admitted to the cache, skips successors already covered in `seen`,
/// and switches to a single shared root frontier as soon as any successor closure exceeds
/// the per-entry cap or is refused cache admission (e.g., under parent memory pressure) so
/// cycles and converging DAGs never re-traverse already-visited nodes.
#[allow(clippy::too_many_arguments)]
fn eval_root_closure(
    arena: &PathArena,
    cache: &PathCache,
    _self_id: SubPathId,
    zero_or_more_id: SubPathId,
    inner: SubPathId,
    zero: bool,
    data: &DataGraph,
    node: Id,
    check: &impl Fn() -> sparkles_core::Result<()>,
) -> anyhow::Result<PathValues> {
    let step = eval_subpath_inner(arena, cache, inner, data, node, true, check)?;
    if step.is_empty() {
        return Ok(PathValues::Owned(if zero {
            vec![node]
        } else {
            Vec::new()
        }));
    }
    // Single non-self successor fast path for `OneOrMore`: `R+(node) == R*(only)`.
    if !zero
        && let [only] = step.as_slice()
        && *only != node
    {
        return eval_closure_cached(
            arena,
            cache,
            zero_or_more_id,
            zero_or_more_id,
            inner,
            true,
            data,
            *only,
            check,
        );
    }

    let mut out = Vec::new();
    let mut seen = FxHashSet::default();
    if zero {
        seen.insert(node);
        out.push(node);
    }
    let mut shared_frontier = Vec::new();
    let max_entry_ids = cache.max_entry_ids();
    let mut use_shared_frontier = !cache.is_enabled() || max_entry_ids == 0;

    for &v in step.as_slice() {
        check()?;
        if v == node {
            if seen.insert(node) {
                out.push(node);
            }
            continue;
        }
        if seen.contains(&v) {
            continue;
        }
        if let Some(hit) = cache.get(zero_or_more_id, v) {
            for (j, &w) in hit.as_slice().iter().enumerate() {
                if j.is_multiple_of(256) {
                    check()?;
                }
                if seen.insert(w) {
                    out.push(w);
                }
            }
            continue;
        }
        if !use_shared_frontier {
            match try_eval_closure_cacheable(
                arena,
                cache,
                zero_or_more_id,
                inner,
                data,
                v,
                max_entry_ids,
                check,
            )? {
                ClosureAttempt::Complete(sub_vals) => {
                    if matches!(sub_vals, PathValues::Owned(_)) {
                        // Cache admission failed (e.g., parent memory refusal or pinned
                        // shard bytes): fall back to the shared root frontier for the
                        // remaining successors so shared tails are not re-traversed.
                        use_shared_frontier = true;
                    }
                    for (j, &w) in sub_vals.as_slice().iter().enumerate() {
                        if j.is_multiple_of(256) {
                            check()?;
                        }
                        if seen.insert(w) {
                            out.push(w);
                        }
                    }
                }
                ClosureAttempt::Oversized {
                    visited,
                    remaining_frontier,
                } => {
                    use_shared_frontier = true;
                    for f in remaining_frontier {
                        if f != node && !seen.contains(&f) {
                            shared_frontier.push(f);
                        }
                    }
                    for (j, w) in visited.into_iter().enumerate() {
                        if j.is_multiple_of(256) {
                            check()?;
                        }
                        if seen.insert(w) {
                            out.push(w);
                        }
                    }
                }
            }
        } else {
            seen.insert(v);
            out.push(v);
            shared_frontier.push(v);
        }
    }

    while let Some(n) = shared_frontier.pop() {
        check()?;
        let next_step = eval_subpath_inner(arena, cache, inner, data, n, false, check)?;
        for &w in next_step.as_slice() {
            check()?;
            if seen.contains(&w) {
                continue;
            }
            if w == node {
                seen.insert(node);
                out.push(node);
                continue;
            }
            if let Some(hit) = cache.get(zero_or_more_id, w) {
                for (j, &u) in hit.as_slice().iter().enumerate() {
                    if j.is_multiple_of(256) {
                        check()?;
                    }
                    if seen.insert(u) {
                        out.push(u);
                    }
                }
                continue;
            }
            seen.insert(w);
            out.push(w);
            shared_frontier.push(w);
        }
    }

    Ok(PathValues::Owned(out))
}

/// Attempt to compute and cache `ZeroOrMore(inner)` starting at `start` while its size
/// stays within `max_entry_ids`. If the closure grows past `max_entry_ids` (so it can
/// never be admitted to the cache), stops immediately and returns the visited nodes plus
/// remaining frontier for the caller's shared root traversal.
#[allow(clippy::too_many_arguments)]
fn try_eval_closure_cacheable(
    arena: &PathArena,
    cache: &PathCache,
    zero_or_more_id: SubPathId,
    inner: SubPathId,
    data: &DataGraph,
    start: Id,
    max_entry_ids: usize,
    check: &impl Fn() -> sparkles_core::Result<()>,
) -> anyhow::Result<ClosureAttempt> {
    check()?;
    if let Some(hit) = cache.get(zero_or_more_id, start) {
        return Ok(ClosureAttempt::Complete(PathValues::Cached(hit)));
    }
    let mut out = vec![start];
    let mut seen = FxHashSet::default();
    seen.insert(start);
    let mut frontier = vec![start];

    while let Some(n) = frontier.pop() {
        check()?;
        let step = eval_subpath_inner(arena, cache, inner, data, n, false, check)?;
        for &v in step.as_slice() {
            check()?;
            if seen.contains(&v) {
                continue;
            }
            if let Some(hit) = cache.get(zero_or_more_id, v) {
                for (j, &w) in hit.as_slice().iter().enumerate() {
                    if j.is_multiple_of(256) {
                        check()?;
                    }
                    if seen.insert(w) {
                        out.push(w);
                    }
                }
                continue;
            }
            seen.insert(v);
            out.push(v);
            frontier.push(v);
        }
        if out.len() > max_entry_ids {
            return Ok(ClosureAttempt::Oversized {
                visited: out,
                remaining_frontier: frontier,
            });
        }
    }

    Ok(ClosureAttempt::Complete(cache.insert(
        zero_or_more_id,
        start,
        out,
    )))
}

/// Compute a full `ZeroOrMore` (`zero = true`) or `OneOrMore` (`zero = false`) closure
/// iteratively, splicing in any already-cached complete sub-closures without recursing
/// on cycles, then caching `(self_id, start)` within the cache budget.
#[allow(clippy::too_many_arguments)]
fn eval_closure_cached(
    arena: &PathArena,
    cache: &PathCache,
    self_id: SubPathId,
    zero_or_more_id: SubPathId,
    inner: SubPathId,
    zero: bool,
    data: &DataGraph,
    start: Id,
    check: &impl Fn() -> sparkles_core::Result<()>,
) -> anyhow::Result<PathValues> {
    check()?;
    if let Some(hit) = cache.get(self_id, start) {
        return Ok(PathValues::Cached(hit));
    }
    let mut out = Vec::new();
    let mut seen = FxHashSet::default();
    let mut frontier = Vec::new();
    if zero {
        seen.insert(start);
        out.push(start);
    }

    let first_step = eval_subpath_inner(arena, cache, inner, data, start, false, check)?;
    for &v in first_step.as_slice() {
        check()?;
        if v == start {
            if seen.insert(start) {
                out.push(start);
            }
            continue;
        }
        if let Some(hit) = cache.get(zero_or_more_id, v) {
            for (j, &w) in hit.as_slice().iter().enumerate() {
                if j.is_multiple_of(256) {
                    check()?;
                }
                if seen.insert(w) {
                    out.push(w);
                }
            }
            continue;
        }
        if !zero && let Some(hit) = cache.get(self_id, v) {
            if seen.insert(v) {
                out.push(v);
            }
            for (j, &w) in hit.as_slice().iter().enumerate() {
                if j.is_multiple_of(256) {
                    check()?;
                }
                if seen.insert(w) {
                    out.push(w);
                }
            }
            continue;
        }
        if seen.insert(v) {
            out.push(v);
            frontier.push(v);
        }
    }

    while let Some(n) = frontier.pop() {
        check()?;
        let step = eval_subpath_inner(arena, cache, inner, data, n, false, check)?;
        for &v in step.as_slice() {
            check()?;
            if seen.contains(&v) {
                continue;
            }
            if v == start {
                seen.insert(start);
                out.push(start);
                continue;
            }
            if let Some(hit) = cache.get(zero_or_more_id, v) {
                for (j, &w) in hit.as_slice().iter().enumerate() {
                    if j.is_multiple_of(256) {
                        check()?;
                    }
                    if seen.insert(w) {
                        out.push(w);
                    }
                }
                continue;
            }
            if !zero && let Some(hit) = cache.get(self_id, v) {
                if seen.insert(v) {
                    out.push(v);
                }
                for (j, &w) in hit.as_slice().iter().enumerate() {
                    if j.is_multiple_of(256) {
                        check()?;
                    }
                    if seen.insert(w) {
                        out.push(w);
                    }
                }
                continue;
            }
            seen.insert(v);
            out.push(v);
            frontier.push(v);
        }
    }

    Ok(cache.insert(self_id, start, out))
}

/// Append UTF-8 text while checking between bounded copies.
pub(crate) fn append_checked(
    out: &mut String,
    mut text: &str,
    check: &impl Fn() -> sparkles_core::Result<()>,
) -> sparkles_core::Result<()> {
    while !text.is_empty() {
        check()?;
        let mut end = text.len().min(4096);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        out.push_str(&text[..end]);
        text = &text[end..];
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    static PATH_PREDICATES: std::cell::RefCell<Option<PathCompilationProbe>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
struct PathCompilationProbe {
    visited: usize,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

#[cfg(test)]
pub(crate) struct ObservePathCompile;

#[cfg(test)]
impl ObservePathCompile {
    pub(crate) fn start() -> Self {
        Self::observe(None)
    }

    pub(crate) fn cancel_during_compile(
        flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self::observe(Some(flag))
    }

    fn observe(cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>) -> Self {
        PATH_PREDICATES
            .with(|probe| probe.replace(Some(PathCompilationProbe { visited: 0, cancel })));
        Self
    }

    pub(crate) fn count(&self) -> usize {
        PATH_PREDICATES.with(|probe| probe.borrow().as_ref().unwrap().visited)
    }

    fn predicate() {
        PATH_PREDICATES.with(|probe| {
            if let Some(probe) = probe.borrow_mut().as_mut() {
                probe.visited += 1;
                if probe.visited == 5 {
                    if let Some(flag) = &probe.cancel {
                        flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    } else {
                        crate::data::set_deadline_checks_left(Some(0));
                    }
                }
            }
        })
    }
}

#[cfg(test)]
impl Drop for ObservePathCompile {
    fn drop(&mut self) {
        PATH_PREDICATES.with(|probe| probe.replace(None));
        crate::data::set_deadline_checks_left(None);
    }
}

#[cfg(test)]
thread_local! {
    static RENDERED_PATH_PREDICATES: std::cell::Cell<Option<(usize, bool)>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) struct ObservePathRender;

#[cfg(test)]
impl ObservePathRender {
    pub(crate) fn start(expire: bool) -> Self {
        RENDERED_PATH_PREDICATES.set(Some((0, expire)));
        Self
    }

    pub(crate) fn count(&self) -> usize {
        RENDERED_PATH_PREDICATES.get().unwrap().0
    }

    fn predicate() {
        if let Some((visited, expire)) = RENDERED_PATH_PREDICATES.get() {
            RENDERED_PATH_PREDICATES.set(Some((visited + 1, expire)));
            if expire && visited == 4 {
                crate::data::set_deadline_checks_left(Some(0));
            }
        }
    }
}

#[cfg(test)]
impl Drop for ObservePathRender {
    fn drop(&mut self) {
        RENDERED_PATH_PREDICATES.set(None);
        crate::data::set_deadline_checks_left(None);
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use crate::shapes::Shapes;
    use crate::validate::{Engine, ValidateOptions};
    use crate::vocab::SH_NS;
    use oxrdf::NamedNode;
    use sparkles_budget::{MemoryDomain, ParentRefused, Scope};
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    use std::collections::BTreeSet;
    use std::fmt::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn load_ttl(ttl: &str) -> Store {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        store
    }

    fn resolve_id(dg: &DataGraph, iri: &str) -> Id {
        dg.snap
            .lookup_iri(iri)
            .unwrap_or_else(|| Id::local(u64::MAX >> 8))
    }

    fn bounded_parent(limit: u64) -> (ParentHandle, Arc<AtomicU64>, Arc<AtomicU64>) {
        let live = Arc::new(AtomicU64::new(0));
        let peak = Arc::new(AtomicU64::new(0));
        let live_r = Arc::clone(&live);
        let peak_r = Arc::clone(&peak);
        let live_f = Arc::clone(&live);
        let domain = sparkles_budget::MemoryDomain::new();
        let handle = domain.parent(
            move |bytes| {
                let mut cur = live_r.load(Ordering::Relaxed);
                loop {
                    let next = cur
                        .checked_add(bytes)
                        .ok_or(sparkles_budget::ParentRefused::Overflow)?;
                    if next > limit {
                        return Err(sparkles_budget::ParentRefused::Limit {
                            limit,
                            requested: bytes,
                            scope: sparkles_budget::Scope::Work,
                        });
                    }
                    match live_r.compare_exchange_weak(
                        cur,
                        next,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => {
                            peak_r.fetch_max(next, Ordering::Relaxed);
                            return Ok(());
                        }
                        Err(actual) => cur = actual,
                    }
                }
            },
            move |bytes| {
                live_f.fetch_sub(bytes, Ordering::Relaxed);
            },
        );
        (handle, live, peak)
    }

    fn as_set(ids: &[Id]) -> BTreeSet<Id> {
        let set: BTreeSet<Id> = ids.iter().copied().collect();
        assert_eq!(set.len(), ids.len(), "path output must be deduplicated");
        set
    }

    #[test]
    fn high_fan_in_type_subclass_closure_reuses_cache_and_matches_uncached() {
        let mut ttl = String::from(
            "@prefix ex: <http://ex.org/> .\n\
             @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
             ex:Mid0 rdfs:subClassOf ex:Super0 .\n\
             ex:Mid1 rdfs:subClassOf ex:Super0 .\n\
             ex:Mid2 rdfs:subClassOf ex:Super1 .\n\
             ex:Mid3 rdfs:subClassOf ex:Super1 .\n\
             ex:Super0 rdfs:subClassOf ex:Root .\n\
             ex:Super1 rdfs:subClassOf ex:Root .\n\
             ex:Orphan rdfs:subClassOf ex:OtherRoot .\n",
        );
        for c in 0..8 {
            writeln!(ttl, "ex:Leaf{c} rdfs:subClassOf ex:Mid{} .", c / 2).unwrap();
        }
        for i in 0..400 {
            if i % 10 == 0 {
                writeln!(ttl, "ex:x{i} a ex:Target , ex:Orphan .").unwrap();
            } else if i % 7 == 0 {
                writeln!(
                    ttl,
                    "ex:x{i} a ex:Target , ex:Leaf{} , ex:Leaf{} .",
                    i % 8,
                    (i + 1) % 8
                )
                .unwrap();
            } else {
                writeln!(ttl, "ex:x{i} a ex:Target , ex:Leaf{} .", i % 8).unwrap();
            }
        }
        let store = load_ttl(&ttl);
        let snap = store.snapshot();

        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
                 @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
                 ex:S a sh:NodeShape ;
                     sh:targetClass ex:Target ;
                     sh:property [
                         sh:path ( rdf:type [ sh:zeroOrMorePath rdfs:subClassOf ] ) ;
                         sh:hasValue ex:Root ;
                         sh:minCount 2 ;
                         sh:nodeKind sh:IRI ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();

        let (dg, ids) = DataGraph::new(snap.clone(), None, &[], &[], &shapes).unwrap();
        let cached_engine = Engine::new(
            &shapes,
            &dg,
            ids.clone(),
            &ValidateOptions {
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap();
        let cached = cached_engine.run_all_for_test().unwrap();
        assert!(
            cached_engine.path_cache_hits() >= 350,
            "expected high suffix-closure cache reuse, got {} hits",
            cached_engine.path_cache_hits()
        );
        assert!(cached_engine.path_cache_bytes() > 0);
        assert_eq!(cached.results.len(), 40);

        // Tight budget disables PathCache and must produce the identical violation set.
        let uncached_engine = Engine::new(
            &shapes,
            &dg,
            ids,
            &ValidateOptions {
                parallel: false,
                query_memory: Some(64 * 1024),
                ..Default::default()
            },
        )
        .unwrap();
        let uncached = uncached_engine.run_all_for_test().unwrap();
        assert_eq!(uncached_engine.path_cache_hits(), 0);
        assert_eq!(uncached_engine.path_cache_bytes(), 0);
        assert_eq!(cached.conforms, uncached.conforms);
        assert_eq!(cached.results.len(), uncached.results.len());
        let mut a: Vec<_> = cached
            .results
            .iter()
            .map(|r| {
                (
                    r.focus_node.to_string(),
                    r.source_constraint_component.as_str().to_string(),
                )
            })
            .collect();
        let mut b: Vec<_> = uncached
            .results
            .iter()
            .map(|r| {
                (
                    r.focus_node.to_string(),
                    r.source_constraint_component.as_str().to_string(),
                )
            })
            .collect();
        a.sort();
        b.sort();
        assert_eq!(a, b);
    }

    #[test]
    fn inverse_sequence_order_and_nested_inverses_match_reference() {
        // Asymmetric graph where a/b/c != c/b/a and ^(a/b/c) == ^c/^b/^a.
        let ttl = "@prefix ex: <http://ex.org/> .
            ex:n0 ex:a ex:n1 , ex:n2 .
            ex:n1 ex:b ex:n3 .
            ex:n2 ex:b ex:n3 , ex:n4 .
            ex:n3 ex:c ex:n5 .
            ex:n4 ex:c ex:n5 , ex:n6 .
            ex:n6 ex:b ex:n7 .
            ex:n7 ex:b ex:n8 .
            ex:n5 ex:b ex:n7 .
            ex:n9 ex:a ex:n9 .";
        let store = load_ttl(ttl);
        let shapes = Shapes::default();
        let (dg, _) = DataGraph::new(store.snapshot(), None, &[], &[], &shapes).unwrap();

        let p_a = CPath::Pred(resolve_id(&dg, "http://ex.org/a"));
        let p_b = CPath::Pred(resolve_id(&dg, "http://ex.org/b"));
        let p_c = CPath::Pred(resolve_id(&dg, "http://ex.org/c"));

        let seq_abc = CPath::Seq(vec![p_a.clone(), p_b.clone(), p_c.clone()]);
        let inv_seq_abc = CPath::Inverse(Box::new(seq_abc.clone()));
        let double_inv = CPath::Inverse(Box::new(inv_seq_abc.clone()));
        let rev_inv_seq = CPath::Seq(vec![
            CPath::Inverse(Box::new(p_c.clone())),
            CPath::Inverse(Box::new(p_b.clone())),
            CPath::Inverse(Box::new(p_a.clone())),
        ]);
        let inv_seq_closure = CPath::Inverse(Box::new(CPath::Seq(vec![
            p_a.clone(),
            CPath::ZeroOrMore(Box::new(p_b.clone())),
        ])));
        let alt_nested = CPath::Alt(vec![
            CPath::Seq(vec![p_a.clone(), p_b.clone()]),
            CPath::Inverse(Box::new(p_c.clone())),
        ]);
        let zoo_inv = CPath::Inverse(Box::new(CPath::ZeroOrOne(Box::new(CPath::Seq(vec![
            p_b.clone(),
            p_c.clone(),
        ])))));

        let mut arena = PathArena::default();
        let id_inv_seq = arena.lower_checked(&inv_seq_abc, &|| Ok(())).unwrap();
        let id_rev_inv = arena.lower_checked(&rev_inv_seq, &|| Ok(())).unwrap();
        assert_eq!(
            id_inv_seq, id_rev_inv,
            "^(a / b / c) and ^c / ^b / ^a must canonicalize to the same SubPathId"
        );
        let id_seq = arena.lower_checked(&seq_abc, &|| Ok(())).unwrap();
        let id_double = arena.lower_checked(&double_inv, &|| Ok(())).unwrap();
        assert_eq!(id_seq, id_double);

        let paths = [
            seq_abc,
            inv_seq_abc,
            double_inv,
            rev_inv_seq,
            inv_seq_closure,
            alt_nested,
            zoo_inv,
        ];
        let sub_ids: Vec<_> = paths
            .iter()
            .map(|p| arena.lower_checked(p, &|| Ok(())).unwrap())
            .collect();
        let cache = PathCache::new(None, None, true);

        let nodes: Vec<Id> = (0..10)
            .map(|i| resolve_id(&dg, &format!("http://ex.org/n{i}")))
            .collect();
        // Evaluate twice so both cache-miss and cache-hit paths are checked.
        for _pass in 0..2 {
            for (path, &sub) in paths.iter().zip(&sub_ids) {
                for &n in &nodes {
                    let expected = as_set(&path.eval(&dg, n).unwrap());
                    let actual = as_set(
                        eval_subpath_checked(&arena, &cache, sub, &dg, n, &|| Ok(()))
                            .unwrap()
                            .as_slice(),
                    );
                    assert_eq!(actual, expected, "mismatch for path {path:?} at {n:?}");
                }
            }
        }
        // Explicitly verify ^(a/b/c) from n5 reaches n0, NOT vice versa.
        let n0 = nodes[0];
        let n5 = nodes[5];
        assert_eq!(
            as_set(
                eval_subpath_checked(&arena, &cache, id_inv_seq, &dg, n5, &|| Ok(()))
                    .unwrap()
                    .as_slice()
            ),
            BTreeSet::from([n0])
        );
        assert!(
            eval_subpath_checked(&arena, &cache, id_inv_seq, &dg, n0, &|| Ok(()))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn zero_length_identity_vs_genuine_nonempty_cycles_matches_reference() {
        let ttl = "@prefix ex: <http://ex.org/> .
            ex:iso a ex:N .
            ex:a ex:p ex:b .
            ex:b ex:p ex:c .
            ex:self ex:p ex:self , ex:c .
            ex:c1 ex:p ex:c2 .
            ex:c2 ex:p ex:c1 .
            ex:in ex:p ex:c1 .
            ex:cyc3a ex:p ex:cyc3b .
            ex:cyc3b ex:p ex:cyc3c .
            ex:cyc3c ex:p ex:cyc3a .
            ex:s1 ex:link ex:in .
            ex:s2 ex:link ex:c1 .
            ex:s3 ex:link ex:iso .
            ex:s4 ex:link ex:self .
            ex:s5 ex:link ex:a .";
        let store = load_ttl(ttl);
        let shapes = Shapes::default();
        let (dg, _) = DataGraph::new(store.snapshot(), None, &[], &[], &shapes).unwrap();

        let p = CPath::Pred(resolve_id(&dg, "http://ex.org/p"));
        let link = CPath::Pred(resolve_id(&dg, "http://ex.org/link"));

        let zom = CPath::ZeroOrMore(Box::new(p.clone()));
        let oom = CPath::OneOrMore(Box::new(p.clone()));
        let seq_zom = CPath::Seq(vec![link.clone(), zom.clone()]);
        let seq_oom = CPath::Seq(vec![link.clone(), oom.clone()]);
        let oom_nullable = CPath::OneOrMore(Box::new(CPath::ZeroOrOne(Box::new(p.clone()))));
        let inv_oom = CPath::Inverse(Box::new(oom.clone()));

        let all_paths = [zom, oom, seq_zom, seq_oom, oom_nullable, inv_oom];
        let mut arena = PathArena::default();
        let sub_ids: Vec<_> = all_paths
            .iter()
            .map(|cp| arena.lower_checked(cp, &|| Ok(())).unwrap())
            .collect();

        let names = [
            "iso", "a", "b", "c", "self", "c1", "c2", "in", "cyc3a", "cyc3b", "cyc3c", "s1", "s2",
            "s3", "s4", "s5",
        ];
        let nodes: Vec<Id> = names
            .iter()
            .map(|n| resolve_id(&dg, &format!("http://ex.org/{n}")))
            .collect();

        // Order 1: ZeroOrMore before OneOrMore on shared cache.
        let cache1 = PathCache::new(None, None, true);
        for _pass in 0..2 {
            for (path, &sub) in all_paths.iter().zip(&sub_ids) {
                for &n in &nodes {
                    let expected = as_set(&path.eval(&dg, n).unwrap());
                    let actual = as_set(
                        eval_subpath_checked(&arena, &cache1, sub, &dg, n, &|| Ok(()))
                            .unwrap()
                            .as_slice(),
                    );
                    assert_eq!(actual, expected, "order1 mismatch for {path:?} at {n:?}");
                }
            }
        }

        // Order 2: OneOrMore before ZeroOrMore on shared cache.
        let cache2 = PathCache::new(None, None, true);
        for _pass in 0..2 {
            for (path, &sub) in all_paths.iter().zip(&sub_ids).rev() {
                for &n in nodes.iter().rev() {
                    let expected = as_set(&path.eval(&dg, n).unwrap());
                    let actual = as_set(
                        eval_subpath_checked(&arena, &cache2, sub, &dg, n, &|| Ok(()))
                            .unwrap()
                            .as_slice(),
                    );
                    assert_eq!(actual, expected, "order2 mismatch for {path:?} at {n:?}");
                }
            }
        }

        // Spot-check key cycle invariants explicitly.
        let id_of = |name: &str| resolve_id(&dg, &format!("http://ex.org/{name}"));
        let oom_sub = sub_ids[1];
        assert!(
            eval_subpath_checked(&arena, &cache1, oom_sub, &dg, id_of("iso"), &|| Ok(()))
                .unwrap()
                .is_empty()
        );
        assert!(
            !eval_subpath_checked(&arena, &cache1, oom_sub, &dg, id_of("a"), &|| Ok(()))
                .unwrap()
                .as_slice()
                .contains(&id_of("a"))
        );
        assert!(
            !eval_subpath_checked(&arena, &cache1, oom_sub, &dg, id_of("in"), &|| Ok(()))
                .unwrap()
                .as_slice()
                .contains(&id_of("in"))
        );
        assert!(
            eval_subpath_checked(&arena, &cache1, oom_sub, &dg, id_of("self"), &|| Ok(()))
                .unwrap()
                .as_slice()
                .contains(&id_of("self"))
        );
        assert!(
            eval_subpath_checked(&arena, &cache1, oom_sub, &dg, id_of("c1"), &|| Ok(()))
                .unwrap()
                .as_slice()
                .contains(&id_of("c1"))
        );
    }

    #[test]
    fn tight_memory_cap_enforces_byte_ceiling_eviction_and_parent_lease_release() {
        // 160-node chain has quadratic closure sum (160 * 161 / 2 = 12,880 IDs > 100 KiB).
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..160 {
            writeln!(ttl, "ex:n{i} ex:next ex:n{} .", i + 1).unwrap();
        }
        let store = load_ttl(&ttl);
        let shapes = Shapes::default();
        let (dg, _) = DataGraph::new(store.snapshot(), None, &[], &[], &shapes).unwrap();

        let next = CPath::Pred(resolve_id(&dg, "http://ex.org/next"));
        let zom = CPath::ZeroOrMore(Box::new(next.clone()));
        let oom = CPath::OneOrMore(Box::new(next));
        let mut arena = PathArena::default();
        let zom_sub = arena.lower_checked(&zom, &|| Ok(())).unwrap();
        let oom_sub = arena.lower_checked(&oom, &|| Ok(())).unwrap();

        let cap = 4096usize;
        let (parent, live, peak) = bounded_parent(cap as u64);
        {
            let cache = PathCache::with_cap_bytes(cap, Some(parent.clone()));
            assert!(cache.is_enabled());
            for i in (0..160).rev() {
                let n = resolve_id(&dg, &format!("http://ex.org/n{i}"));
                let got_zom =
                    eval_subpath_checked(&arena, &cache, zom_sub, &dg, n, &|| Ok(())).unwrap();
                let exp_zom = as_set(&zom.eval(&dg, n).unwrap());
                assert_eq!(as_set(got_zom.as_slice()), exp_zom);
                assert!(
                    cache.allocated_bytes_upper_bound() <= cap,
                    "cache bytes {} exceeded cap {cap}",
                    cache.allocated_bytes_upper_bound()
                );

                let got_oom =
                    eval_subpath_checked(&arena, &cache, oom_sub, &dg, n, &|| Ok(())).unwrap();
                let exp_oom = as_set(&oom.eval(&dg, n).unwrap());
                assert_eq!(as_set(got_oom.as_slice()), exp_oom);
                assert!(
                    cache.allocated_bytes_upper_bound() <= cap,
                    "cache bytes {} exceeded cap {cap}",
                    cache.allocated_bytes_upper_bound()
                );
            }
            assert!(
                cache.evictions() > 0,
                "expected FIFO evictions under tight cap"
            );
            assert!(
                peak.load(Ordering::Relaxed) <= cap as u64,
                "parent peak {} exceeded cap {cap}",
                peak.load(Ordering::Relaxed)
            );

            // Verify a returned CachedSlice keeps its parent lease alive past eviction.
            let n159 = resolve_id(&dg, "http://ex.org/n159");
            let held_slice =
                eval_subpath_checked(&arena, &cache, zom_sub, &dg, n159, &|| Ok(())).unwrap();
            drop(cache);
            if matches!(held_slice, PathValues::Cached(_)) {
                assert!(
                    live.load(Ordering::Relaxed) > 0,
                    "live returned CachedSlice must keep its parent credit reserved until dropped"
                );
            }
            drop(held_slice);
        }
        assert_eq!(
            live.load(Ordering::Relaxed),
            0,
            "all parent credit must be released when cache and returned slices drop"
        );

        // Verify disabled and tightened caches allocate 0 bytes and release leases.
        let (parent2, live2, _) = bounded_parent(64 * 1024);
        let disabled = PathCache::new(Some(64 * 1024), Some(parent2.clone()), true);
        assert!(!disabled.is_enabled());
        assert_eq!(disabled.allocated_bytes_upper_bound(), 0);
        assert_eq!(live2.load(Ordering::Relaxed), 0);

        let mut tightened = PathCache::new(Some(512 * 1024), Some(parent2), true);
        assert!(tightened.is_enabled());
        assert!(live2.load(Ordering::Relaxed) > 0);
        tightened.tighten_budget(Some(64 * 1024));
        assert!(!tightened.is_enabled());
        assert_eq!(tightened.allocated_bytes_upper_bound(), 0);
        assert_eq!(live2.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn graph_view_isolation_respected_by_cached_complex_paths() {
        let store = Store::in_memory(StoreOptions::default());
        let mut nq = String::new();
        // g1 has C1 -> Root; excluded graph has Bad -> Root; g2 has C2 -> Root.
        writeln!(
            nq,
            "<http://ex.org/C1> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/Root> <http://ex.org/g1> ."
        )
        .unwrap();
        writeln!(
            nq,
            "<http://ex.org/C2> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/Root> <http://ex.org/g2> ."
        )
        .unwrap();
        writeln!(
            nq,
            "<http://ex.org/Bad> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/Root> <http://ex.org/excl> ."
        )
        .unwrap();
        for i in 0..280 {
            let cls = match i % 3 {
                0 => "C1",
                1 => "C2",
                _ => "Bad",
            };
            writeln!(
                nq,
                "<http://ex.org/x{i}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Target> <http://ex.org/g1> ."
            )
            .unwrap();
            writeln!(
                nq,
                "<http://ex.org/x{i}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/{cls}> <http://ex.org/g1> ."
            )
            .unwrap();
        }
        store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        let snap = store.snapshot();

        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
                 @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
                 ex:S a sh:NodeShape ;
                     sh:targetClass ex:Target ;
                     sh:property [
                         sh:path ( rdf:type [ sh:zeroOrMorePath rdfs:subClassOf ] ) ;
                         sh:hasValue ex:Root ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();

        // View 1: g1 only -> only C1 reaches Root (C2 and Bad fail).
        let opts_g1 = ValidateOptions {
            data_graph: Some("http://ex.org/g1".into()),
            parallel: false,
            ..Default::default()
        };
        let r1 = crate::validate(&snap, &shapes, &opts_g1).unwrap();
        let expected_fail_g1 = (0..280).filter(|i| i % 3 != 0).count();
        assert_eq!(r1.results.len(), expected_fail_g1);

        // View 2: g1 + extra g2 -> C1 and C2 reach Root; Bad (in excl) still fails.
        let opts_g1_g2 = ValidateOptions {
            data_graph: Some("http://ex.org/g1".into()),
            extra_graphs: vec!["http://ex.org/g2".into()],
            exclude_graphs: vec!["http://ex.org/excl".into()],
            parallel: false,
            ..Default::default()
        };
        let r2 = crate::validate(&snap, &shapes, &opts_g1_g2).unwrap();
        let expected_fail_g1_g2 = (0..280).filter(|i| i % 3 == 2).count();
        assert_eq!(r2.results.len(), expected_fail_g1_g2);

        // Compare against per-focus validate_node oracle.
        let mut oracle_count = 0usize;
        for i in 0..280 {
            let term = Term::NamedNode(NamedNode::new_unchecked(format!("http://ex.org/x{i}")));
            oracle_count += crate::validate_node(&snap, &shapes, &term, &opts_g1_g2)
                .unwrap()
                .results
                .len();
        }
        assert_eq!(r2.results.len(), oracle_count);
    }

    #[test]
    fn ordered_node_expr_limit_over_one_or_more_matches_cache_on_and_off() {
        // Immediate neighbors `ex:a1`, `ex:a2` precede grandchildren `ex:b1`, `ex:b2` in
        // deterministic BFS-like discovery order. Splicing `ex:a1`'s cached closure would
        // reorder `ex:b1` ahead of `ex:a2`, changing `shnex:limit 2` results.
        let store = load_ttl(
            "@prefix ex: <http://ex.org/> .
             ex:root a ex:Root ; ex:p ex:a1 , ex:a2 .
             ex:a1 ex:p ex:b1 , ex:b2 .
             ex:a2 ex:p ex:c1 .",
        );
        let snap = store.snapshot();

        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix shnex: <http://www.w3.org/ns/shacl-node-expr#> .
                 @prefix ex: <http://ex.org/> .
                 ex:S a sh:NodeShape ;
                     sh:targetClass ex:Root ;
                     sh:property [
                         sh:path ex:firstTwo ;
                         sh:values [
                             shnex:limit 2 ;
                             shnex:nodes [ shnex:pathValues [ sh:oneOrMorePath ex:p ] ] ;
                         ] ;
                         sh:in ( ex:a1 ex:a2 ) ;
                         sh:minCount 2 ;
                         sh:maxCount 2 ;
                     ] ;
                     sh:property [
                         sh:path [ sh:oneOrMorePath ex:p ] ;
                         sh:minCount 5 ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();

        let cache_on = crate::validate(
            &snap,
            &shapes,
            &ValidateOptions {
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap();
        let cache_off = crate::validate(
            &snap,
            &shapes,
            &ValidateOptions {
                parallel: false,
                query_memory: Some(64 * 1024),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            cache_on.conforms,
            "expected conformance with cache on: {cache_on:?}"
        );
        assert_eq!(cache_on, cache_off);

        // Also evaluate the shnex:limit expression directly across cache-on and cache-off.
        let root_term = Term::NamedNode(NamedNode::new_unchecked("http://ex.org/root"));
        let limit_expr = shapes
            .shapes
            .iter()
            .find_map(|s| s.values)
            .expect("sh:values expression");
        let on_vals = crate::eval_expression(
            &snap,
            &shapes,
            limit_expr,
            Some(&root_term),
            &[],
            &ValidateOptions {
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap();
        let off_vals = crate::eval_expression(
            &snap,
            &shapes,
            limit_expr,
            Some(&root_term),
            &[],
            &ValidateOptions {
                parallel: false,
                query_memory: Some(64 * 1024),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(on_vals, off_vals);
        assert_eq!(on_vals.len(), 2);
    }

    struct TestLiveBytesScope;

    impl TestLiveBytesScope {
        fn install() -> (Self, Arc<AtomicUsize>) {
            let counter = Arc::new(AtomicUsize::new(0));
            TEST_LIVE_BYTES.with(|cell| {
                *cell.borrow_mut() = Some(Arc::clone(&counter));
            });
            (Self, counter)
        }
    }

    impl Drop for TestLiveBytesScope {
        fn drop(&mut self) {
            TEST_LIVE_BYTES.with(|cell| {
                *cell.borrow_mut() = None;
            });
        }
    }

    #[test]
    fn fifo_churn_and_held_evicted_slices_never_exceed_budget_or_grow_table() {
        // Exercise multiple caps including a 64-bucket shard cap across 700 FIFO insert/evict
        // cycles per tested shard, holding evicted CachedSlice references across subsequent
        // inserts and past cache teardown.
        let mut saw_64_bucket_churn = false;
        for cap in [4096usize, 8192, 16384, 64 * 1024, 192 * 1024] {
            let (parent, live, peak) = bounded_parent(cap as u64);
            let mut held_evicted: Vec<PathValues> = Vec::new();
            let mut held_shards = FxHashSet::default();
            {
                let cache = PathCache::with_cap_bytes(cap, Some(parent));
                assert!(cache.is_enabled());
                let sub = SubPathId(0);
                // Generate 700 keys targeting shard 0 so even 32-shard caps (such as the
                // 64-bucket shard case) hammer one shard through 700 FIFO cycles.
                let mut shard0_keys = Vec::with_capacity(700);
                let mut candidate = 1u64;
                while shard0_keys.len() < 700 {
                    let key_id = Id(candidate);
                    if cache.shard_idx(sub, key_id) == 0 {
                        shard0_keys.push(key_id);
                    }
                    candidate += 1;
                }
                for (i, &key_id) in shard0_keys.iter().enumerate() {
                    let vals = vec![
                        Id(key_id.0 + 1000),
                        Id(key_id.0 + 2000),
                        Id(key_id.0 + 3000),
                    ];
                    let res = cache.insert(sub, key_id, vals);
                    // Hold several early slices past their eventual FIFO eviction.
                    if i < 4 && matches!(res, PathValues::Cached(_)) {
                        held_shards.insert(cache.shard_idx(sub, key_id));
                        held_evicted.push(res);
                    }
                    assert!(
                        cache.max_physical_buckets() <= cache.max_buckets_per_shard(),
                        "cap {cap} iter {i}: physical buckets {} exceeded max {}",
                        cache.max_physical_buckets(),
                        cache.max_buckets_per_shard()
                    );
                    assert!(
                        cache.allocated_bytes_upper_bound() <= cap,
                        "cap {cap} iter {i}: upper bound {} exceeded cap {cap}",
                        cache.allocated_bytes_upper_bound()
                    );
                    assert!(
                        peak.load(Ordering::Relaxed) <= cap as u64,
                        "cap {cap} iter {i}: parent peak {} exceeded cap {cap}",
                        peak.load(Ordering::Relaxed)
                    );
                }
                if cache.max_buckets_per_shard() == 64 {
                    assert_eq!(
                        cache.max_physical_buckets(),
                        64,
                        "cap {cap}: expected 64-bucket shard to actually reach 64 buckets during churn"
                    );
                    saw_64_bucket_churn = true;
                }
                assert!(
                    cache.evictions() > 100,
                    "cap {cap}: expected heavy FIFO churn evictions, got {}",
                    cache.evictions()
                );
                // While held_evicted slices remain alive, both their slice allocations and
                // their owning shard's LiveCounter Arc stay charged until dropped.
                if !held_evicted.is_empty() {
                    let expected_held = held_evicted.len() * arc_cached_slice_bytes(3)
                        + held_shards.len() * ARC_LIVE_COUNTER_BYTES;
                    drop(cache);
                    assert_eq!(
                        live.load(Ordering::Relaxed) as usize,
                        expected_held,
                        "cap {cap}: evicted slices and live counters held by readers must remain charged until dropped"
                    );
                }
            }
            drop(held_evicted);
            assert_eq!(
                live.load(Ordering::Relaxed),
                0,
                "cap {cap}: all parent reservations must release when cache and readers drop"
            );
        }
        assert!(
            saw_64_bucket_churn,
            "expected test suite to exercise a 64-bucket FIFO churn case"
        );
    }

    #[test]
    fn cache_release_callback_sees_freed_allocations_and_counter_lifetime_past_teardown() {
        let (_scope, tracked_live) = TestLiveBytesScope::install();
        let cap = 4096u64;
        let reserved = Arc::new(AtomicU64::new(0));
        let release_calls = Arc::new(AtomicUsize::new(0));
        let release_order_violations = Arc::new(AtomicUsize::new(0));
        let domain = MemoryDomain::new();

        let r_res = Arc::clone(&reserved);
        let r_rel = Arc::clone(&reserved);
        let live_cb = Arc::clone(&tracked_live);
        let calls_cb = Arc::clone(&release_calls);
        let viol_cb = Arc::clone(&release_order_violations);
        let parent = domain.parent(
            move |bytes| {
                let mut cur = r_res.load(Ordering::Acquire);
                loop {
                    let next = cur.checked_add(bytes).ok_or(ParentRefused::Overflow)?;
                    if next > cap {
                        return Err(ParentRefused::Limit {
                            limit: cap,
                            requested: bytes,
                            scope: Scope::Work,
                        });
                    }
                    match r_res.compare_exchange_weak(
                        cur,
                        next,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => return Ok(()),
                        Err(actual) => cur = actual,
                    }
                }
            },
            move |bytes| {
                calls_cb.fetch_add(1, Ordering::Relaxed);
                let after_reserved = r_rel.fetch_sub(bytes, Ordering::AcqRel) - bytes;
                let cur_live = live_cb.load(Ordering::Acquire) as u64;
                if cur_live > after_reserved {
                    viol_cb.fetch_add(1, Ordering::Relaxed);
                }
            },
        );

        let cache = PathCache::with_cap_bytes(cap as usize, Some(parent));
        assert!(cache.is_enabled());
        assert_eq!(cache.shards.len(), 1);
        let sub = SubPathId(0);

        let mut held_evicted = Vec::new();
        for i in 0..80u64 {
            let res = cache.insert(sub, Id(i + 1), vec![Id(i + 10), Id(i + 20), Id(i + 30)]);
            if held_evicted.len() < 2 && matches!(res, PathValues::Cached(_)) {
                held_evicted.push(res);
            }
        }
        assert_eq!(held_evicted.len(), 2);
        assert!(cache.evictions() > 10);

        // Tear down the cache while both evicted readers are still alive.
        drop(cache);
        let expected_after_teardown = 2 * arc_cached_slice_bytes(3) + ARC_LIVE_COUNTER_BYTES;
        assert_eq!(
            tracked_live.load(Ordering::Acquire),
            expected_after_teardown,
            "held evicted slices and their shard LiveCounter Arc must stay live after cache teardown"
        );
        assert_eq!(
            reserved.load(Ordering::Acquire) as usize,
            expected_after_teardown,
            "parent credit must still cover both evicted slices and their LiveCounter Arc"
        );

        // Dropping the first held slice frees its ArcInner + Box<[Id]> before releasing its
        // entry lease, while the second slice keeps the LiveCounter Arc reserved.
        drop(held_evicted.pop());
        let expected_after_one = arc_cached_slice_bytes(3) + ARC_LIVE_COUNTER_BYTES;
        assert_eq!(tracked_live.load(Ordering::Acquire), expected_after_one);
        assert_eq!(
            reserved.load(Ordering::Acquire) as usize,
            expected_after_one
        );

        // Dropping the last held slice frees its ArcInner + Box<[Id]>, releases its entry
        // lease, then frees the LiveCounter ArcInner before releasing the counter lease.
        drop(held_evicted.pop());
        assert_eq!(tracked_live.load(Ordering::Acquire), 0);
        assert_eq!(reserved.load(Ordering::Acquire), 0);
        assert!(release_calls.load(Ordering::Acquire) > 10);
        assert_eq!(
            release_order_violations.load(Ordering::Acquire),
            0,
            "every release callback must observe live_bytes <= remaining reserved_bytes"
        );
    }

    #[test]
    fn root_closure_parent_refusal_switches_to_shared_frontier_with_linear_reads() {
        // Converging DAG: root -> s0..s15 -> t0 -> t1 -> ... -> t39 (57 nodes total, 40-node
        // shared tail). The 41-node closure of each s_i fits well below max_entry_ids, so
        // admission fails ONLY because the parent refuses entry reservations.
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..16 {
            writeln!(ttl, "ex:root ex:p ex:s{i} .").unwrap();
            writeln!(ttl, "ex:s{i} ex:p ex:t0 .").unwrap();
        }
        for i in 0..39 {
            writeln!(ttl, "ex:t{i} ex:p ex:t{} .", i + 1).unwrap();
        }
        let store = load_ttl(&ttl);
        let shapes = Shapes::default();
        let (dg, _) = DataGraph::new(store.snapshot(), None, &[], &[], &shapes).unwrap();
        let p = CPath::Pred(resolve_id(&dg, "http://ex.org/p"));
        let zom = CPath::ZeroOrMore(Box::new(p.clone()));
        let oom = CPath::OneOrMore(Box::new(p));
        let mut arena = PathArena::default();
        let zom_id = arena.lower_checked(&zom, &|| Ok(())).unwrap();
        let oom_id = arena.lower_checked(&oom, &|| Ok(())).unwrap();

        // Allow cache construction (shard array + shard counters), then refuse all further
        // entry/container reservations.
        let domain = MemoryDomain::new();
        let live = Arc::new(AtomicU64::new(0));
        let refuse_entries = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let refusals = Arc::new(AtomicUsize::new(0));
        let l_res = Arc::clone(&live);
        let l_rel = Arc::clone(&live);
        let flag = Arc::clone(&refuse_entries);
        let ref_cnt = Arc::clone(&refusals);
        let parent = domain.parent(
            move |bytes| {
                if flag.load(Ordering::Acquire) {
                    ref_cnt.fetch_add(1, Ordering::Relaxed);
                    return Err(ParentRefused::Limit {
                        limit: 0,
                        requested: bytes,
                        scope: Scope::Work,
                    });
                }
                l_res.fetch_add(bytes, Ordering::AcqRel);
                Ok(())
            },
            move |bytes| {
                l_rel.fetch_sub(bytes, Ordering::AcqRel);
            },
        );

        let cache = PathCache::with_cap_bytes(16 * 1024, Some(parent));
        assert!(cache.is_enabled());
        assert!(
            cache.max_entry_ids() >= 60,
            "expected max_entry_ids >= 60 so 41-node closures are below per-entry cap, got {}",
            cache.max_entry_ids()
        );
        refuse_entries.store(true, Ordering::Release);

        let root = resolve_id(&dg, "http://ex.org/root");
        for (path, sub) in [(&zom, zom_id), (&oom, oom_id)] {
            take_pred_step_reads();
            let got = eval_subpath_checked(&arena, &cache, sub, &dg, root, &|| Ok(())).unwrap();
            let reads = take_pred_step_reads();
            let exp = as_set(&path.eval(&dg, root).unwrap());
            assert_eq!(as_set(got.as_slice()), exp);
            // 57 total nodes: root (1) + s0..s15 (16) + t0..t39 (40).
            // Without switching to the shared frontier on parent refusal, 16 successors
            // re-traverse the 40-node tail (657 reads).
            assert!(
                reads <= 60,
                "parent refusal overshot linear edge reads: {reads} reads for 57 nodes"
            );
        }
        assert!(
            refusals.load(Ordering::Relaxed) >= 2,
            "expected parent to refuse cache entry admission"
        );
        drop(cache);
        assert_eq!(live.load(Ordering::Acquire), 0);
    }

    #[test]
    fn root_closure_oversized_cycle_and_converging_dag_avoid_redundant_edge_reads() {
        // Case A: Converging DAG — root -> s0..s15 -> hub -> c0 -> ... -> c99.
        // Choose a small cache cap so max_entry_ids < 40 (closures of s_i and hub exceed cap).
        let mut dag_ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..16 {
            writeln!(dag_ttl, "ex:root ex:p ex:s{i} .").unwrap();
            writeln!(dag_ttl, "ex:s{i} ex:p ex:hub .").unwrap();
        }
        writeln!(dag_ttl, "ex:hub ex:p ex:c0 .").unwrap();
        for i in 0..99 {
            writeln!(dag_ttl, "ex:c{i} ex:p ex:c{} .", i + 1).unwrap();
        }
        let dag_store = load_ttl(&dag_ttl);
        let shapes = Shapes::default();
        let (dag_dg, _) = DataGraph::new(dag_store.snapshot(), None, &[], &[], &shapes).unwrap();
        let p_dag = CPath::Pred(resolve_id(&dag_dg, "http://ex.org/p"));
        let zom_dag = CPath::ZeroOrMore(Box::new(p_dag.clone()));
        let oom_dag = CPath::OneOrMore(Box::new(p_dag));
        let mut arena = PathArena::default();
        let zom_id = arena.lower_checked(&zom_dag, &|| Ok(())).unwrap();
        let oom_id = arena.lower_checked(&oom_dag, &|| Ok(())).unwrap();

        let small_cache = PathCache::with_cap_bytes(1024, None);
        assert!(small_cache.is_enabled());
        assert!(
            small_cache.max_entry_ids() < 50,
            "expected max_entry_ids < 50 so closures exceed per-entry cap, got {}",
            small_cache.max_entry_ids()
        );

        let root_dag = resolve_id(&dag_dg, "http://ex.org/root");
        for (path, sub) in [(&zom_dag, zom_id), (&oom_dag, oom_id)] {
            take_pred_step_reads();
            let got =
                eval_subpath_checked(&arena, &small_cache, sub, &dag_dg, root_dag, &|| Ok(()))
                    .unwrap();
            let reads = take_pred_step_reads();
            let exp = as_set(&path.eval(&dag_dg, root_dag).unwrap());
            assert_eq!(as_set(got.as_slice()), exp);
            // Total reachable nodes = root (1) + s0..s15 (16) + hub (1) + c0..c99 (100) = 118.
            // Without shared frontier, 16 siblings would each re-read all 101 hub+chain nodes (> 1600 reads).
            assert!(
                reads <= 125,
                "converging DAG overshot linear edge reads: {reads} reads for 118 nodes"
            );
        }

        // Case B: Directed cycle — root -> v0..v15 where v0 -> v1 -> ... -> v99 -> v0.
        let mut cyc_ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..16 {
            writeln!(cyc_ttl, "ex:root ex:p ex:v{i} .").unwrap();
        }
        for i in 0..100 {
            writeln!(cyc_ttl, "ex:v{i} ex:p ex:v{} .", (i + 1) % 100).unwrap();
        }
        let cyc_store = load_ttl(&cyc_ttl);
        let (cyc_dg, _) = DataGraph::new(cyc_store.snapshot(), None, &[], &[], &shapes).unwrap();
        let p_cyc = CPath::Pred(resolve_id(&cyc_dg, "http://ex.org/p"));
        let zom_cyc = CPath::ZeroOrMore(Box::new(p_cyc.clone()));
        let oom_cyc = CPath::OneOrMore(Box::new(p_cyc));
        let mut cyc_arena = PathArena::default();
        let zom_cyc_id = cyc_arena.lower_checked(&zom_cyc, &|| Ok(())).unwrap();
        let oom_cyc_id = cyc_arena.lower_checked(&oom_cyc, &|| Ok(())).unwrap();
        let root_cyc = resolve_id(&cyc_dg, "http://ex.org/root");

        for (path, sub) in [(&zom_cyc, zom_cyc_id), (&oom_cyc, oom_cyc_id)] {
            let cyc_cache = PathCache::with_cap_bytes(1024, None);
            take_pred_step_reads();
            let got =
                eval_subpath_checked(&cyc_arena, &cyc_cache, sub, &cyc_dg, root_cyc, &|| Ok(()))
                    .unwrap();
            let reads = take_pred_step_reads();
            let exp = as_set(&path.eval(&cyc_dg, root_cyc).unwrap());
            assert_eq!(as_set(got.as_slice()), exp);
            // Total nodes = root (1) + v0..v99 (100) = 101.
            assert!(
                reads <= 105,
                "directed cycle overshot linear edge reads: {reads} reads for 101 nodes"
            );
        }
    }
}

#[cfg(test)]
mod bounded_walk_tests {
    use super::*;
    use crate::shapes::Shapes;
    use oxrdf::NamedNode;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};

    const EX: &str = "http://ex.org/";

    fn graph(ttl: &str) -> (Store, DataGraph) {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                format!("@prefix ex: <{EX}> .\n{ttl}").into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let shapes = Shapes::parse("", RdfFormat::Turtle, None).unwrap();
        let (data, _) = DataGraph::new(store.snapshot(), None, &[], &[], &shapes).unwrap();
        (store, data)
    }

    fn pred(local: &str) -> PropertyPath {
        PropertyPath::Predicate(NamedNode::new(format!("{EX}{local}")).unwrap())
    }

    fn compile(data: &DataGraph, p: &PropertyPath) -> CPath {
        CPath::compile(p, &mut |n| {
            data.snap
                .lookup_iri(n.as_str())
                .unwrap_or(Id::local(u64::MAX >> 8))
        })
    }

    fn id(data: &DataGraph, local: &str) -> Id {
        data.snap.lookup_iri(&format!("{EX}{local}")).unwrap()
    }

    #[test]
    fn bounded_paths_match_the_shared_endpoint_fixture() {
        use PropertyPath as P;
        let mut fixture = include_str!("../../../testsuite/consolidation/paths.tsv")
            .lines()
            .filter(|line| !line.starts_with('#'));
        let (_, data) = graph(fixture.next().unwrap());
        for line in fixture {
            let [start, path, ends, _] = line.split('\t').collect::<Vec<_>>().try_into().unwrap();
            let expression = match path {
                "ex:p+" => P::OneOrMore(Box::new(pred("p"))),
                "ex:p*" => P::ZeroOrMore(Box::new(pred("p"))),
                "^(ex:p/ex:q)" => P::Inverse(Box::new(P::Sequence(vec![pred("p"), pred("q")]))),
                "(ex:p|ex:q)+" => {
                    P::OneOrMore(Box::new(P::Alternative(vec![pred("p"), pred("q")])))
                }
                "ex:p/ex:p" => P::Sequence(vec![pred("p"), pred("p")]),
                "!ex:p" => continue, // Only SPARQL has negated property sets.
                _ => panic!("unknown fixture path {path}"),
            };
            let mut expected = ends.split(',').map(|e| id(&data, e)).collect::<Vec<_>>();
            expected.sort_unstable();
            let c = compile(&data, &expression);
            let node = id(&data, start);
            let mut actual = c
                .eval_bounded(&data, node, expected.len())
                .unwrap()
                .unwrap();
            actual.sort_unstable();
            assert_eq!(actual, expected, "{line}");
            assert!(
                c.eval_bounded(&data, node, expected.len() - 1)
                    .unwrap()
                    .is_none()
            );
        }
    }

    /// Within its limit the bounded walk finds what the unbounded evaluation finds, for
    /// every path form; past it, `None`.
    #[test]
    fn bounded_walk_equals_eval_within_the_limit() {
        let (_s, data) = graph(
            "ex:a ex:p ex:b , ex:c . ex:b ex:p ex:d . ex:c ex:q ex:d . ex:d ex:p ex:a .
             ex:x ex:p ex:b . ex:y ex:q ex:c . ex:d ex:r ex:e .",
        );
        use PropertyPath as P;
        let paths = [
            pred("p"),
            P::Inverse(Box::new(pred("p"))),
            P::Sequence(vec![pred("p"), pred("p")]),
            P::Inverse(Box::new(P::Sequence(vec![pred("p"), pred("q")]))),
            P::Sequence(vec![]),
            P::Alternative(vec![pred("p"), pred("q"), pred("r")]),
            P::ZeroOrMore(Box::new(pred("p"))),
            P::OneOrMore(Box::new(P::Alternative(vec![pred("p"), pred("q")]))),
            P::Inverse(Box::new(P::OneOrMore(Box::new(pred("p"))))),
            P::ZeroOrOne(Box::new(P::Inverse(Box::new(pred("q"))))),
            P::Sequence(vec![P::ZeroOrMore(Box::new(pred("p"))), pred("r")]),
            pred("missing"),
        ];
        for p in &paths {
            let c = compile(&data, p);
            for start in ["a", "b", "c", "d", "x"] {
                let node = id(&data, start);
                let mut full = c.eval(&data, node).unwrap();
                full.sort_unstable();
                let mut bounded = c.eval_bounded(&data, node, full.len()).unwrap().unwrap();
                bounded.sort_unstable();
                assert_eq!(bounded, full, "{} from {start}", p.to_sparql());
                if !full.is_empty() {
                    assert_eq!(
                        c.eval_bounded(&data, node, full.len() - 1).unwrap(),
                        None,
                        "{} from {start}",
                        p.to_sparql()
                    );
                }
            }
        }
    }

    /// A reverse star stops at the first value past the limit: the scan of the hub's
    /// incoming edges streams, and its remaining edges are not read.
    #[test]
    fn reverse_star_stops_inside_the_scan() {
        let n = 5000;
        let mut ttl = String::new();
        for i in 0..n {
            ttl.push_str(&format!("ex:s{i} ex:link ex:hub .\n"));
        }
        let (_s, data) = graph(&ttl);
        let hub = id(&data, "hub");
        let star = compile(
            &data,
            &PropertyPath::Inverse(Box::new(PropertyPath::Sequence(vec![pred("link")]))),
        );
        crate::data::take_rows_streamed();
        let mut seen = 0usize;
        let opts = Default::default();
        let mut work = crate::incremental::bounded::Work::new(&opts, u64::MAX);
        let done = star
            .stream_bounded(&data, hub, n, &mut work, &mut |_| {
                seen += 1;
                seen <= 10
            })
            .unwrap();
        assert!(done.is_none());
        assert_eq!(seen, 11, "the walk stops at the first value past the limit");
        // the rows the index scan read, not the values the walk passed on: a walk that
        // collected the hub's edges before emitting would read all of them
        assert_eq!(
            crate::data::take_rows_streamed(),
            11,
            "the scan stops at the first row past the limit"
        );
        assert_eq!(star.eval_bounded(&data, hub, 10).unwrap(), None);
        assert_eq!(crate::data::take_rows_streamed(), 11);
        assert_eq!(star.eval_bounded(&data, hub, n).unwrap().unwrap().len(), n);
        assert_eq!(crate::data::take_rows_streamed(), n);
    }
}
