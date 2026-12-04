//! SHACL property paths (SHACL §2.3.1): parsing from the shapes graph, SPARQL syntax,
//! RDF serialization and evaluation over the data graph.

use crate::data::DataGraph;
use crate::memo::{hash_buckets_for_len, hash_bytes_for_len, hash_table_bytes};
use crate::shapes::G;
use crate::vocab::{rdf, sh};
use anyhow::{Result, anyhow, bail};
use oxrdf::{BlankNode, NamedNode, Term, Triple};
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_budget::{MemoryLease, ParentHandle};
use sparkles_core::id::Id;
use std::collections::VecDeque;
use std::fmt;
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
        Self::parse(g, node, 0, deadline)
    }

    fn parse(
        g: &G<'_>,
        node: &Term,
        depth: usize,
        deadline: Option<Instant>,
    ) -> Result<PropertyPath> {
        crate::data::check_deadline(deadline)?;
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
            let items = g.list(node, deadline)?;
            if items.len() < 2 {
                bail!("a sequence path needs at least two members: {node}");
            }
            return Ok(PropertyPath::Sequence(
                items
                    .iter()
                    .map(|i| Self::parse(g, i, depth + 1, deadline))
                    .collect::<Result<_>>()?,
            ));
        }
        let one = |p| -> Result<Option<Box<PropertyPath>>> {
            match g.object(node, p) {
                Some(t) => Ok(Some(Box::new(Self::parse(g, &t, depth + 1, deadline)?))),
                None => Ok(None),
            }
        };
        if let Some(p) = one(sh::INVERSE_PATH)? {
            return Ok(PropertyPath::Inverse(p));
        }
        if let Some(l) = g.object(node, sh::ALTERNATIVE_PATH) {
            let items = g.list(&l, deadline)?;
            if items.len() < 2 {
                bail!("an alternative path needs at least two members: {node}");
            }
            return Ok(PropertyPath::Alternative(
                items
                    .iter()
                    .map(|i| Self::parse(g, i, depth + 1, deadline))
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
type PathMapEntry = (PathCacheKey, Arc<CachedSlice>);

/// A deduplicated value slice stored in [`PathCache`].
///
/// The optional parent [`MemoryLease`] is declared after `ids` so the heap slice is
/// freed before its parent reservation is released, including when a reader holds an
/// `Arc` clone past shard eviction.
pub(crate) struct CachedSlice {
    ids: Box<[Id]>,
    _lease: Option<MemoryLease>,
}

/// Heap allocation size of `ArcInner<CachedSlice>` (strong/weak atomic counts plus the
/// `CachedSlice` fields, aligned).
const ARC_CACHED_SLICE_HEADER: usize = {
    let raw = 2 * std::mem::size_of::<usize>() + std::mem::size_of::<CachedSlice>();
    let align = if std::mem::align_of::<CachedSlice>() > std::mem::align_of::<usize>() {
        std::mem::align_of::<CachedSlice>()
    } else {
        std::mem::align_of::<usize>()
    };
    (raw + align - 1) & !(align - 1)
};

#[inline]
const fn arc_cached_slice_bytes(len: usize) -> usize {
    ARC_CACHED_SLICE_HEADER.saturating_add(len.saturating_mul(std::mem::size_of::<Id>()))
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
        &self.ids
    }

    #[inline]
    fn retained_bytes(&self) -> usize {
        arc_cached_slice_bytes(self.ids.len())
    }
}

/// Distinct value nodes produced by path evaluation, avoiding copies on cache hits.
pub(crate) enum PathValues {
    Cached(Arc<CachedSlice>),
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

#[derive(Default)]
struct PathShardState {
    map: FxHashMap<PathCacheKey, Arc<CachedSlice>>,
    order: VecDeque<PathCacheKey>,
    payload_bytes: usize,
    // Declared LAST so `map` and `order` drop before releasing their parent credit.
    container_lease: Option<MemoryLease>,
}

type PathShard = RwLock<PathShardState>;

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
    hits: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    evictions: std::sync::atomic::AtomicUsize,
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
            hits: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            evictions: std::sync::atomic::AtomicUsize::new(0),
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
        let shards = (0..num_shards)
            .map(|_| RwLock::new(PathShardState::default()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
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
            hits: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            evictions: std::sync::atomic::AtomicUsize::new(0),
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
    /// Capping `max_entries < max_buckets / 2` guarantees hashbrown's SwissTable always
    /// rehashes tombstones in place once at `max_buckets` rather than doubling capacity.
    fn layout_for_cap(cap_bytes: usize) -> (usize, usize, usize, usize, usize) {
        let shard_size = std::mem::size_of::<PathShard>();
        let container_limits = |shard_budget: usize| -> (usize, usize) {
            let max_container = shard_budget / 2;
            let mut max_buckets = 0usize;
            let mut max_entries = 0usize;
            let mut buckets = 4usize;
            loop {
                let entries = (buckets / 2).saturating_sub(1);
                let steady = hash_table_bytes::<PathMapEntry>(buckets)
                    .saturating_add(queue_bytes_for_cap(entries));
                // Ensure even the final doubling into `buckets` fits within `shard_budget`.
                let prev_map = if buckets > 4 {
                    hash_table_bytes::<PathMapEntry>(buckets / 2)
                } else {
                    0
                };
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
            let min_total = num_shards.saturating_mul(shard_size + MIN_SHARD_BUDGET_BYTES);
            if cap_bytes >= min_total {
                let shard_budget = (cap_bytes - num_shards * shard_size) / num_shards;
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
        if cap_bytes >= shard_size + MIN_SINGLE_SHARD_BUDGET_BYTES {
            let shard_budget = cap_bytes - shard_size;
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

    #[inline]
    fn shard_idx(&self, sub: SubPathId, node: Id) -> usize {
        let h = (sub.0 as u64).wrapping_mul(0x517cc1b727220a95)
            ^ node.0.wrapping_mul(0x9e3779b97f4a7c15);
        ((h ^ (h >> 32)) as usize) & (self.shards.len() - 1)
    }

    #[inline]
    pub(crate) fn get(&self, sub: SubPathId, node: Id) -> Option<Arc<CachedSlice>> {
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
            self.hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
            return PathValues::Cached(Arc::clone(existing));
        }

        // Compute conservative peak bytes (including old + new buffer overlap when growing
        // hashbrown — including possible tombstone rehash doubling up to `max_buckets_per_shard` —
        // or VecDeque) and FIFO-evict until the new entry fits within budget and `max_entries_per_shard`.
        let max_buckets = self.max_buckets_per_shard;
        let peak_for = |state: &PathShardState| -> (usize, usize, usize) {
            let cur_buckets = hash_buckets_for_len(state.map.capacity());
            let cur_map = hash_table_bytes::<PathMapEntry>(cur_buckets);
            let cur_q = queue_bytes_for_cap(state.order.capacity());
            let next_len = state.map.len() + 1;
            let map_might_grow = next_len > state.map.capacity()
                || (cur_buckets < max_buckets && next_len >= cur_buckets / 2);
            let next_buckets = if map_might_grow {
                cur_buckets.saturating_mul(2).max(4).min(max_buckets)
            } else {
                cur_buckets
            };
            let next_map = hash_table_bytes::<PathMapEntry>(next_buckets);
            let map_grow_peak = if next_map > cur_map { next_map } else { 0 };
            let q_grows = next_len > state.order.capacity();
            let next_q = if q_grows {
                queue_bytes_for_cap(next_len)
            } else {
                cur_q
            };
            let q_grow_peak = if next_q > cur_q { next_q } else { 0 };
            let container_peak = cur_map
                .saturating_add(cur_q)
                .saturating_add(map_grow_peak)
                .saturating_add(q_grow_peak);
            let total_peak = container_peak
                .saturating_add(state.payload_bytes)
                .saturating_add(entry_bytes);
            (total_peak, container_peak, cur_map.saturating_add(cur_q))
        };

        loop {
            let (total_peak, _, _) = peak_for(&state);
            if state.map.len() < self.max_entries_per_shard && total_peak <= self.shard_byte_budget
            {
                break;
            }
            let Some(old_key) = state.order.pop_front() else {
                return PathValues::Owned(vals);
            };
            if let Some(old_val) = state.map.remove(&old_key) {
                state.payload_bytes = state.payload_bytes.saturating_sub(old_val.retained_bytes());
                drop(old_val);
                #[cfg(test)]
                self.evictions
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }

        let (total_peak, container_peak, prev_container_bytes) = peak_for(&state);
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

        let arc = Arc::new(CachedSlice {
            ids: vals.into_boxed_slice(),
            _lease: entry_lease,
        });
        state.map.insert(key, Arc::clone(&arc));
        state.order.push_back(key);
        state.payload_bytes += entry_bytes;

        // Release temporary growth-overlap credit after the old container buffer is freed.
        let steady_container = hash_bytes_for_len::<PathMapEntry>(state.map.capacity())
            .saturating_add(queue_bytes_for_cap(state.order.capacity()))
            .max(prev_container_bytes) as u64;
        if let Some(lease) = &mut state.container_lease
            && lease.bytes() > steady_container
        {
            let _ = lease.shrink(lease.bytes() - steady_container);
        }

        PathValues::Cached(arc)
    }

    #[cfg(test)]
    pub(crate) fn hits(&self) -> usize {
        self.hits.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn evictions(&self) -> usize {
        self.evictions.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn allocated_bytes_upper_bound(&self) -> usize {
        let mut total = self.shards.len() * std::mem::size_of::<PathShard>();
        for shard in self.shards.iter() {
            let state = shard.read().unwrap();
            total += hash_bytes_for_len::<PathMapEntry>(state.map.capacity());
            total += queue_bytes_for_cap(state.order.capacity());
            total += state.payload_bytes;
        }
        total
    }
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
                    let step = eval_subpath_inner(arena, cache, *inner, data, node, true, check)?;
                    if step.is_empty() {
                        return Ok(PathValues::Owned(vec![node]));
                    }
                    let mut out = vec![node];
                    let mut seen = FxHashSet::default();
                    seen.insert(node);
                    for &v in step.as_slice() {
                        check()?;
                        if v == node {
                            continue;
                        }
                        let sub_closure = eval_closure_cached(
                            arena, cache, sub, sub, *inner, true, data, v, check,
                        )?;
                        for (j, &w) in sub_closure.as_slice().iter().enumerate() {
                            if j.is_multiple_of(256) {
                                check()?;
                            }
                            if seen.insert(w) {
                                out.push(w);
                            }
                        }
                    }
                    Ok(PathValues::Owned(out))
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
                    let step = eval_subpath_inner(arena, cache, *inner, data, node, true, check)?;
                    match step.as_slice() {
                        [] => Ok(PathValues::Owned(Vec::new())),
                        [only] if *only != node => eval_closure_cached(
                            arena,
                            cache,
                            *zero_or_more,
                            *zero_or_more,
                            *inner,
                            true,
                            data,
                            *only,
                            check,
                        ),
                        many => {
                            let mut out = Vec::new();
                            let mut seen = FxHashSet::default();
                            for &v in many {
                                check()?;
                                if v == node {
                                    if seen.insert(node) {
                                        out.push(node);
                                    }
                                    continue;
                                }
                                let sub_closure = eval_closure_cached(
                                    arena,
                                    cache,
                                    *zero_or_more,
                                    *zero_or_more,
                                    *inner,
                                    true,
                                    data,
                                    v,
                                    check,
                                )?;
                                for (j, &w) in sub_closure.as_slice().iter().enumerate() {
                                    if j.is_multiple_of(256) {
                                        check()?;
                                    }
                                    if seen.insert(w) {
                                        out.push(w);
                                    }
                                }
                            }
                            Ok(PathValues::Owned(out))
                        }
                    }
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
}
