//! Query (sub)result cache (QLever `QueryResultCache`).
//!
//! Executed operator subtrees are cached under a canonical key built from the plan
//! (operators, descriptions, variable *names*, constants) plus the snapshot version and
//! the query dataset, so a later query containing the same subtree — even with different
//! variable ids — reuses the result. Results containing query-local terms, and subtrees
//! with non-deterministic functions or SERVICE, are never cached.

use super::ctx::Ctx;
use super::expr::{Expr, Func};
use super::plan::{Kind, Node};
use super::svccache::{NsKey, NsKeyRef, ServiceStore};
use super::table::{Table, VarId};
use crate::id::{Id, Tag};
use spargebra::algebra::Function;
use std::fmt::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A cached result with variables stored by name.
pub struct Entry {
    vars: Vec<String>,
    sorted: Vec<String>,
    cols: Arc<Vec<Vec<Id>>>,
    len: usize,
}

impl Entry {
    fn bytes(&self) -> u64 {
        (self.len * self.cols.len() * 8 + 64) as u64
    }
}

#[derive(Clone)]
struct Weighter;
impl quick_cache::Weighter<NsKey, Arc<Entry>> for Weighter {
    fn weight(&self, k: &NsKey, v: &Arc<Entry>) -> u64 {
        v.bytes() + k.key.len() as u64
    }
}

/// The storage of cached results that stores can share, with the storage of remote
/// SERVICE results. A server holds one for all its datasets.
pub struct ResultStore {
    cache: Option<quick_cache::sync::Cache<NsKey, Arc<Entry>, Weighter>>,
    max_entry_bytes: u64,
    service: Arc<ServiceStore>,
}

impl ResultStore {
    /// Storage of at most `bytes` for results (0 turns it off) and `service_bytes` for
    /// remote SERVICE results.
    pub fn new(bytes: u64, service_bytes: u64) -> ResultStore {
        Self::with_shards(bytes, service_bytes, super::svccache::host_shards())
    }

    /// [`new`](Self::new) asking for `shards` shards, of which the cache keeps at most
    /// [`MAX_SHARDS`](super::svccache::MAX_SHARDS), so an entry up to an eighth of the
    /// budget always fits its shard.
    fn with_shards(bytes: u64, service_bytes: u64, shards: usize) -> ResultStore {
        ResultStore {
            cache: (bytes > 0).then(|| super::svccache::bounded_cache(bytes, shards, Weighter)),
            max_entry_bytes: bytes / 8,
            service: Arc::new(ServiceStore::new(service_bytes)),
        }
    }

    pub fn capacity(&self) -> u64 {
        self.cache.as_ref().map_or(0, |c| c.capacity())
    }

    pub fn bytes(&self) -> u64 {
        self.cache.as_ref().map_or(0, |c| c.weight())
    }

    pub fn entries(&self) -> usize {
        self.cache.as_ref().map_or(0, |c| c.len())
    }

    /// The remote SERVICE results' storage.
    pub fn service(&self) -> &Arc<ServiceStore> {
        &self.service
    }

    /// Bytes and entries by namespace, in one pass.
    pub fn usage(&self) -> std::collections::HashMap<u32, crate::index::NamespaceUsage> {
        let mut out: std::collections::HashMap<u32, crate::index::NamespaceUsage> =
            Default::default();
        if let Some(c) = &self.cache {
            for (k, v) in c.iter() {
                let u = out.entry(k.ns).or_default();
                u.bytes += v.bytes() + k.key.len() as u64;
                u.entries += 1;
            }
        }
        out
    }
}

static RESULT_CACHE_UIDS: AtomicU64 = AtomicU64::new(1);

/// A store's view of the cache of query results. Hits and misses are the view's own.
pub struct ResultCache {
    /// process-unique identity of this result cache view
    uid: u64,
    /// the cache of remote SERVICE results, cleared with this one, which the view of a
    /// transaction's uncommitted data shares with the store
    pub service: Arc<super::svccache::ServiceCache>,
    store: Arc<ResultStore>,
    ns: u32,
    /// whether other views share the storage
    shared: bool,
    /// minimum computation time (ms) for a result to be worth caching
    pub min_ms: f64,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl ResultCache {
    pub fn new(bytes: u64, min_ms: f64) -> ResultCache {
        ResultCache::with_service(bytes, min_ms, 0)
    }

    /// A result cache of its own with a cache of remote SERVICE results of
    /// `service_bytes`.
    pub fn with_service(bytes: u64, min_ms: f64, service_bytes: u64) -> ResultCache {
        let store = Arc::new(ResultStore::new(bytes, service_bytes));
        ResultCache {
            uid: RESULT_CACHE_UIDS.fetch_add(1, Ordering::Relaxed),
            service: Arc::new(super::svccache::ServiceCache::view(
                store.service().clone(),
                0,
                false,
            )),
            store,
            ns: 0,
            shared: false,
            min_ms,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// A cache that keeps no query results and shares `of`'s cache of remote SERVICE
    /// results, for a view of a transaction's uncommitted data. Its local results differ
    /// from those of the commit it starts from, so none are read or kept, while an
    /// endpoint's answer, which a caller's scope keys, is the same, and the service
    /// enhancer's functions in an update see the caller's entries.
    pub(crate) fn sharing_service(of: &ResultCache) -> ResultCache {
        let mut c = ResultCache::new(0, 0.0);
        c.service = of.service.clone();
        c
    }

    /// A view of `store` for namespace `ns`.
    pub fn attach(store: &Arc<ResultStore>, ns: u32, min_ms: f64) -> ResultCache {
        ResultCache {
            uid: RESULT_CACHE_UIDS.fetch_add(1, Ordering::Relaxed),
            service: Arc::new(super::svccache::ServiceCache::attach(store.service(), ns)),
            store: store.clone(),
            ns,
            shared: true,
            min_ms,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    pub(crate) fn uid(&self) -> u64 {
        self.uid
    }

    pub fn enabled(&self) -> bool {
        self.store.cache.is_some()
    }

    /// The namespace of this view's entries.
    pub fn namespace(&self) -> u32 {
        self.ns
    }

    /// Look up a cached result. The request's row and memory budgets apply before the
    /// columns are copied, exactly as they would to recomputing the result.
    pub fn get(&self, key: &CacheKey, ctx: &Ctx) -> crate::error::Result<Option<Table>> {
        let Some(c) = self.store.cache.as_ref() else {
            return Ok(None);
        };
        let lookup = NsKeyRef {
            ns: self.ns,
            key: &key.key,
        };
        Ok(match c.get(&lookup) {
            Some(e) => {
                ctx.check_output(e.len, e.cols.len())?;
                self.hits.fetch_add(1, Ordering::Relaxed);
                let vars: Vec<VarId> = e.vars.iter().map(|n| ctx.var(key.resolve(n))).collect();
                let sorted: Vec<VarId> = e.sorted.iter().map(|n| ctx.var(key.resolve(n))).collect();
                Some(Table {
                    vars,
                    cols: (*e.cols).clone(),
                    len: e.len,
                    sorted,
                })
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        })
    }

    /// Only algorithm-owned execution uses this private clone boundary. Entries stay
    /// plain data; the caller acquires its own capacity before copying any columns.
    pub(super) fn get_owned<'ctx>(
        &self,
        key: &CacheKey,
        ctx: &'ctx Ctx,
    ) -> crate::error::Result<Option<super::table::Materialized<'ctx>>> {
        use super::table::Materialized;
        use crate::algo::memory;
        use crate::id::Id;
        let Some(c) = self.store.cache.as_ref() else {
            return Ok(None);
        };
        let lookup = NsKeyRef {
            ns: self.ns,
            key: &key.key,
        };
        let Some(e) = c.get(&lookup) else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return Ok(None);
        };
        ctx.check_output_rows(e.len)?;
        let data = e.cols.iter().try_fold(0u64, |n, c| {
            memory::sum(&[n, memory::bytes::<Id>(c.len())?])
        })?;
        let bytes = memory::sum(&[
            data.max(if e.cols.is_empty() {
                memory::bytes::<Id>(e.len)?
            } else {
                0
            }),
            memory::bytes::<VarId>(e.vars.len())?,
            memory::bytes::<VarId>(e.sorted.len())?,
            memory::bytes::<Vec<Id>>(e.cols.len())?,
            128,
        ])?;
        let mut out =
            Materialized::with_lease(Table::empty(Vec::new()), Some(ctx.output_lease(bytes)?));
        self.hits.fetch_add(1, Ordering::Relaxed);
        out.table.vars = e.vars.iter().map(|n| ctx.var(key.resolve(n))).collect();
        out.table.sorted = e.sorted.iter().map(|n| ctx.var(key.resolve(n))).collect();
        out.table.cols = (*e.cols).clone();
        out.table.len = e.len;
        if super::algosvc::table_capacity(&out.table)? != bytes {
            return Err(crate::error::Error::invalid(
                "algorithm result clone exceeded its admitted capacity",
            ));
        }
        Ok(Some(out))
    }

    /// Cache a result unless it holds query-local terms or is too large.
    pub fn put(&self, key: CacheKey, t: &Table, ctx: &Ctx) {
        let Some(c) = &self.store.cache else { return };
        let bytes = (t.len() * t.width() * 8) as u64;
        if bytes > self.store.max_entry_bytes {
            return;
        }
        let local = t.cols.iter().flatten().any(|id| {
            id.tag() == Tag::Local
                || (id.tag() == Tag::BNode && id.payload() & Id::LOCAL_BNODE_BIT != 0)
        });
        if local {
            return;
        }
        let store = |v: &VarId| key.canonical(&ctx.var_name(*v));
        c.insert(
            NsKey {
                ns: self.ns,
                key: key.key.clone(),
            },
            Arc::new(Entry {
                vars: t.vars.iter().map(store).collect(),
                sorted: t.sorted.iter().map(store).collect(),
                cols: Arc::new(t.cols.clone()),
                len: t.len(),
            }),
        );
    }

    /// Drop this view's entries. Another namespace's stay.
    pub fn clear(&self) {
        let Some(c) = &self.store.cache else { return };
        if self.shared {
            let ns = self.ns;
            c.retain(|k, _| k.ns != ns);
        } else {
            c.clear();
        }
    }
    /// The entries of this view's namespace.
    pub fn entries(&self) -> usize {
        match &self.store.cache {
            Some(c) if self.shared => c.iter().filter(|(k, _)| k.ns == self.ns).count(),
            Some(c) => c.len(),
            None => 0,
        }
    }
    /// The bytes of this view's namespace.
    pub fn bytes(&self) -> u64 {
        match &self.store.cache {
            Some(c) if self.shared => c
                .iter()
                .filter(|(k, _)| k.ns == self.ns)
                .map(|(k, v)| v.bytes() + k.key.len() as u64)
                .sum(),
            Some(c) => c.weight(),
            None => 0,
        }
    }
    /// The bytes the storage may hold, shared with other views or not.
    pub fn capacity(&self) -> u64 {
        self.store.capacity()
    }
    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }
    pub fn misses(&self) -> u64 {
        self.misses.load(Ordering::Relaxed)
    }
}

/// Same result for the same variable bindings across queries, without side effects.
pub(crate) fn deterministic(e: &Expr) -> bool {
    // The shared classifier is query-local. Cached results also outlive a query's
    // clock, so check NOW separately in a second linear walk.
    super::exprcache::impurity(e).is_none() && timeless(e)
}

fn timeless(e: &Expr) -> bool {
    match e {
        Expr::Call(Func::Builtin(Function::Now), _) => false,
        Expr::Call(Func::Ext(name), _) if name.ends_with("#now") => false,
        Expr::Call(_, l) | Expr::Coalesce(l) => l.iter().all(timeless),
        Expr::Or(a, b)
        | Expr::And(a, b)
        | Expr::Eq(a, b)
        | Expr::SameTerm(a, b)
        | Expr::Cmp(a, b, _)
        | Expr::Arith(a, b, _) => timeless(a) && timeless(b),
        Expr::Not(a) | Expr::Neg(a) | Expr::Pos(a) => timeless(a),
        Expr::In(a, l, _) => timeless(a) && l.iter().all(timeless),
        Expr::If(a, b, c) => timeless(a) && timeless(b) && timeless(c),
        Expr::Exists(_) => false,
        Expr::Const(_) | Expr::Lit(..) | Expr::Var(_) | Expr::Bound(_) => true,
    }
}

/// A cache key plus the generated variable names it abstracts over.
///
/// Generated variables (spargebra's random names for aggregates and anonymous
/// patterns, the planner's hidden `" _N"` / blank-node variables) differ on every parse;
/// they are replaced by positional placeholders so identical queries share entries.
pub struct CacheKey {
    pub key: String,
    anon: Vec<String>,
}

impl CacheKey {
    fn canonical(&self, name: &str) -> String {
        match self.anon.iter().position(|a| a == name) {
            Some(i) => format!("\u{a7}{i}"),
            None => name.to_string(),
        }
    }
    fn resolve<'a>(&'a self, name: &'a str) -> &'a str {
        match name
            .strip_prefix('\u{a7}')
            .and_then(|i| i.parse::<usize>().ok())
        {
            Some(i) => &self.anon[i],
            None => name,
        }
    }
}

fn anon_regex() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    // `?` + a generated variable name, not followed by further name characters.
    // spargebra formats a random u128 with `{:x}` (no zero padding), so the hex names
    // are up to 32 digits long; ≤ 16 digits has probability 2^-64.
    RE.get_or_init(|| {
        regex::Regex::new(r"\?([0-9a-f]{17,32}| _\d+| bn\d+_[A-Za-z0-9_.-]+)([^A-Za-z0-9_]|$)")
            .unwrap()
    })
}

/// The most variables the nodes of a subtree with a cache key may have, summed over its
/// nodes. A key writes the variables of every node of its subtree, so the keys of a
/// subtree's nodes grow with the cube of its depth: the eager run of a chain of 2000 triple
/// patterns spent minutes writing them. A larger subtree is not cached. A key of this many
/// variables is about 100 KB, and the subtrees of ordinary queries stay far below it.
const KEY_MAX_VARS: usize = 16_384;

/// Whether the variables of the nodes of `n` are within [`KEY_MAX_VARS`], read without
/// walking further than that.
fn small_enough(n: &Node) -> bool {
    let mut left = KEY_MAX_VARS;
    let mut todo = vec![n];
    while let Some(n) = todo.pop() {
        match left.checked_sub(n.vars.len() + 1) {
            Some(l) => left = l,
            None => return false,
        }
        todo.extend(&n.children);
    }
    true
}

/// Canonical cache key of a subtree, or `None` if it must not be cached.
pub fn key(n: &Node, ctx: &Ctx) -> Option<CacheKey> {
    if !small_enough(n) {
        return None;
    }
    let raw = raw_key(n, ctx)?;
    let mut anon: Vec<String> = Vec::new();
    // only rename actual variables of this query (never IRI / literal text)
    let key = rename_anon(raw, |tok| {
        if !ctx.has_var(tok) {
            return None;
        }
        Some(match anon.iter().position(|a| a == tok) {
            Some(i) => i,
            None => {
                anon.push(tok.to_string());
                anon.len() - 1
            }
        })
    });
    Some(CacheKey { key, anon })
}

/// `raw` with each generated variable name that [`anon_regex`] matches and `index` knows
/// replaced by `\u{a7}` and its index.
///
/// Every query with a cacheable subtree builds a key, so this runs on the path of each
/// small query, where the regular expression with its capture groups took about a fifth
/// of a short property path query's time. A key that is all ASCII, as nearly all are, is
/// scanned by [`rename_anon_ascii`], which matches exactly what the expression matches
/// there. Other keys go through the expression, whose `\d` also matches digits outside
/// ASCII.
fn rename_anon(raw: String, mut index: impl FnMut(&str) -> Option<usize>) -> String {
    if !raw.contains('?') {
        return raw;
    }
    if raw.is_ascii() {
        return rename_anon_ascii(&raw, index);
    }
    anon_regex()
        .replace_all(&raw, |c: &regex::Captures<'_>| match index(&c[1]) {
            Some(i) => format!("?\u{a7}{i}{}", &c[2]),
            None => c[0].to_string(),
        })
        .into_owned()
}

/// Where the generated variable name that starts at `at` ends, when [`anon_regex`] matches
/// there: the name is one of its three forms and the next byte, if any, cannot continue a
/// name. Each form is a run of bytes that its last class would also take, so the longest
/// run is the only candidate, as it is for the expression.
fn anon_name_end(b: &[u8], at: usize) -> Option<usize> {
    let run = |from: usize, class: fn(&u8) -> bool| {
        from + b[from.min(b.len())..]
            .iter()
            .take_while(|c| class(c))
            .count()
    };
    let digit = |c: &u8| c.is_ascii_digit();
    let end = match *b.get(at)? {
        // 17 to 32 lowercase hex digits
        b'0'..=b'9' | b'a'..=b'f' => {
            let end = run(at, |c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
            if !(17..=32).contains(&(end - at)) {
                return None;
            }
            end
        }
        b' ' => match *b.get(at + 1)? {
            // ` _` and digits
            b'_' => {
                let end = run(at + 2, digit);
                if end == at + 2 {
                    return None;
                }
                end
            }
            // ` bn`, digits, `_` and a label
            b'b' if b.get(at + 2) == Some(&b'n') => {
                let digits = run(at + 3, digit);
                if digits == at + 3 || b.get(digits) != Some(&b'_') {
                    return None;
                }
                let end = run(digits + 1, |c| {
                    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-')
                });
                if end == digits + 1 {
                    return None;
                }
                end
            }
            _ => return None,
        },
        _ => return None,
    };
    match b.get(end) {
        Some(c) if c.is_ascii_alphanumeric() || *c == b'_' => None,
        _ => Some(end),
    }
}

/// [`rename_anon`] for a key that is all ASCII.
fn rename_anon_ascii(raw: &str, mut index: impl FnMut(&str) -> Option<usize>) -> String {
    use std::fmt::Write;
    let b = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    // `raw[copied..]` is still to be written, and the search goes on from `from`
    let (mut copied, mut from) = (0, 0);
    while let Some(q) = b[from..].iter().position(|&c| c == b'?').map(|i| from + i) {
        let Some(end) = anon_name_end(b, q + 1) else {
            from = q + 1;
            continue;
        };
        // The expression takes the byte after the name into its match, so the search goes
        // on after that byte, even when it is a `?`.
        from = (end + 1).min(b.len());
        if let Some(i) = index(&raw[q + 1..end]) {
            out.push_str(&raw[copied..q]);
            let _ = write!(out, "?\u{a7}{i}");
            copied = end;
        }
    }
    out.push_str(&raw[copied..]);
    out
}

/// What the data a query reads is a function of: the generation instance and the commit
/// (a compaction makes a new instance; a past state shares its generation's instance),
/// the graphs of the request, and the mask of a view that hides triples.
pub(super) fn view_key(ctx: &Ctx) -> String {
    let mut s = String::with_capacity(64);
    let _ = write_view_key(ctx, &mut s);
    s
}

/// The shared encoding, also used by pre-admitted algorithm key storage.
pub(super) fn write_view_key(ctx: &Ctx, mut s: impl std::fmt::Write) -> std::fmt::Result {
    let ds = &ctx.dataset;
    write!(
        s,
        "g{}|c{}|{:?}|{:?}|{}|{}|",
        ctx.snap.generation.uid,
        ctx.snap.commit,
        ds.default,
        ds.named,
        ds.union_default,
        // a request may override the store's union default graph
        ctx.snap.union_default_graph
    )?;
    // a view that hides triples reads other data than the commit holds
    if let Some(m) = &ctx.snap.mask {
        write!(s, "m{}|", m.key)?;
    }
    Ok(())
}

fn raw_key(n: &Node, ctx: &Ctx) -> Option<String> {
    let mut s = view_key(ctx);
    s.reserve(256);
    // Another reading of errors changes the answers of aggregates, including those of
    // subqueries planned while the query runs, such as a correlated LATERAL's right
    // side, whose Group is not a child of the node the key describes.
    if ctx.aggregate_errors != super::AggregateErrors::default() {
        let _ = write!(s, "a{}|", ctx.aggregate_errors);
    }
    write_node(n, ctx, &mut s).then_some(s)
}

/// The spatial index's epoch and configuration hash as the snapshot sees them.
fn geo_view_key(ctx: &Ctx) -> (u64, u64) {
    ctx.snap
        .geo
        .as_ref()
        .map_or((0, 0), |v| (v.epoch, v.config.hash()))
}

fn write_node(n: &Node, ctx: &Ctx, s: &mut String) -> bool {
    let names = |vs: &[VarId]| {
        vs.iter()
            .map(|v| format!("?{}", ctx.var_name(*v)))
            .collect::<Vec<_>>()
            .join(",")
    };
    let _ = write!(s, "({} [{}] {{{}}}", n.operator(), n.desc, names(&n.vars));
    let ok = match &n.kind {
        Kind::Service { .. }
        | Kind::BoundService(_)
        | Kind::VectorSearch(_)
        | Kind::HybridSearch(_)
        | Kind::GraphNames(_)
        | Kind::GraphBranches(_) => false,
        // the caller's own SERVICE cache entries, which change without a commit and
        // belong to one caller
        Kind::Values(_) if n.desc.starts_with(super::svcfn::LS_DESC) => false,
        Kind::SharedValues(_) => false,
        Kind::Values(t) => {
            // include the actual rows (local ids make it uncacheable)
            if t.cols.iter().flatten().any(|id| id.tag() == Tag::Local) {
                false
            } else {
                for i in 0..t.len().min(10_000) {
                    for c in &t.cols {
                        let _ = write!(s, "{:x},", c[i].0);
                    }
                    s.push(';');
                }
                t.len() <= 10_000
            }
        }
        Kind::Scan(spec)
        | Kind::CountScan { spec, .. }
        | Kind::CountDistinctScan { spec, .. }
        | Kind::GroupCountScan { spec, .. } => {
            let _ = write!(s, "{:?}{:?}{:?}", spec.prefix, spec.graph, spec.eqs);
            true
        }
        Kind::CountFilterScan { spec, filter, .. } => {
            let _ = write!(s, "{:?}{:?}{:?}", spec.prefix, spec.graph, spec.eqs);
            filter.iter().all(deterministic)
        }
        Kind::RangeScan(spec, range) => {
            let _ = write!(s, "{:?}{:?}{:?}", spec.prefix, spec.graph, spec.eqs);
            range.filter.iter().all(deterministic)
        }
        Kind::OrderedTopK(t) => {
            let _ = write!(
                s,
                "{:?}{:?}{:?}{:?}",
                t.scan.prefix, t.scan.graph, t.scan.eqs, t.pieces
            );
            t.filter.iter().chain(&t.range_filter).all(deterministic)
        }
        Kind::SpatialScan(sp) => {
            // the constant geometries, tests and windows, and the index's epoch and
            // configuration (a rebuild or reconfiguration changes the candidates' source)
            let (epoch, config) = geo_view_key(ctx);
            let _ = write!(
                s,
                "{:?}{:?}{:?}k{:x}e{epoch}h{config:x}",
                sp.scan.prefix, sp.scan.graph, sp.scan.eqs, sp.key
            );
            sp.filter.iter().all(deterministic)
        }
        Kind::SpatialJoin(sp) => {
            // the sides' scans and plans are part of `key` and of the children
            let (epoch, config) = geo_view_key(ctx);
            let _ = write!(s, "k{:x}e{epoch}h{config:x}", sp.key);
            sp.filter.iter().all(deterministic)
        }
        Kind::SpatialKnn(sp) => {
            let (epoch, config) = geo_view_key(ctx);
            let _ = write!(
                s,
                "{:?}{:?}{:?}k{:x}e{epoch}h{config:x}",
                sp.scan.prefix, sp.scan.graph, sp.scan.eqs, sp.key
            );
            true
        }
        Kind::SpatialKnnJoin(sp) => {
            let (epoch, config) = geo_view_key(ctx);
            let _ = write!(
                s,
                "kj{:x}e{epoch}h{config:x}l?{}r?{}",
                sp.key,
                ctx.var_name(sp.left_geom_var),
                ctx.var_name(sp.right_geom_var),
            );
            if let Some(dv) = sp.bind_dist_var {
                let _ = write!(s, "d?{}", ctx.var_name(dv));
            }
            if let Some(proj) = &sp.right_project {
                let _ = write!(s, "p[{}]", names(proj));
            }
            if let Some((u, inc)) = sp.max_units {
                let _ = write!(s, "u{:x}{}", u.to_bits(), u8::from(inc));
            }
            for f in &sp.post_filters {
                let _ = write!(s, "f({})", f.cache_key(ctx));
            }
            for (e, asc) in &sp.rest_order {
                let _ = write!(s, "o{}({})", if *asc { '+' } else { '-' }, e.cache_key(ctx));
            }
            sp.post_filters.iter().all(deterministic)
                && sp.rest_order.iter().all(|(e, _)| deterministic(e))
        }
        Kind::SpatialRelate(sp) => {
            let (epoch, config) = geo_view_key(ctx);
            let _ = write!(
                s,
                "{:?}{:?}k{:x}e{epoch}h{config:x}",
                sp.graph, sp.graph_var, sp.key
            );
            true
        }
        Kind::SpatialPf(sp) => {
            let (epoch, config) = geo_view_key(ctx);
            let _ = write!(
                s,
                "{:?}{:?}{:?}k{:x}e{epoch}h{config:x}",
                sp.graph, sp.graph_var, sp.subject, sp.key
            );
            true
        }
        // the class of a class-set count by id, beside its IRI in the text
        Kind::PatternCount(spec) => {
            let _ = write!(s, "{{{}}}", spec.cache_key());
            true
        }
        // the change log grows and retention trims it: not cached
        Kind::HistoryChanges(_) => false,
        // views move with their own passes: not cached
        Kind::ViewRead(_) => false,
        Kind::AlgoCall(spec) => {
            // every parameter is in the spec, ids and variables included
            let _ = write!(s, "{spec:?}");
            true
        }
        Kind::PathSearch(spec) => {
            // every parameter is in the spec, ids and variables included
            let _ = write!(s, "{spec:?}");
            true
        }
        Kind::TextSearch(t) => {
            // An immutable unavailable view must never reuse a ready view's result,
            // even when its generation, commit and epoch otherwise match.
            #[cfg(feature = "text")]
            if ctx
                .snap
                .text
                .as_ref()
                .is_some_and(|v| v.overlay_base.is_some() || !v.is_available())
            {
                return false;
            }
            // the view's epoch changes with every rebuild of the index
            let epoch = ctx.snap.text.as_ref().map_or(0, |v| v.epoch);
            #[cfg(feature = "text")]
            let _ = write!(
                s,
                "owner:{};",
                ctx.snap.text.as_ref().map_or(0, |v| v.owner)
            );
            // a query's LIMIT can set the search's limit without changing its text
            let _ = write!(
                s,
                "{:?}{:?}{:?}l{:?}{}",
                t.graph, t.graph_var, t.subject, t.limit, epoch
            );
            true
        }
        Kind::IndexJoin(j) => {
            for p in &j.probes {
                let _ = write!(
                    s,
                    "{:?}{:?}{:?}{:?};",
                    p.scan.perm, p.scan.prefix, p.scan.graph, p.scan.eqs
                );
            }
            j.probes.iter().all(|p| p.filter.iter().all(deterministic))
        }
        Kind::MultiwayJoin(spec) => {
            let _ = write!(s, "mw{:?}:", spec.vars);
            for a in &spec.atoms {
                let _ = write!(s, "{:?}{:?}{:?}{:?};", a.perm, a.prefix, a.cols, a.graph);
            }
            true
        }
        Kind::ReifierScan(spec) => {
            let has_local = std::iter::once(&spec.reifier)
                .chain(spec.parts.iter())
                .any(|p| matches!(p, super::plan::PathEnd::Const(id) if id.tag() == Tag::Local));
            if has_local {
                return false;
            }
            let _ = write!(
                s,
                "rs:{:?}:{:?}:{:?}:{:?}:{:x}",
                spec.graph, spec.reifies, spec.reifier, spec.parts, spec.probe_hash
            );
            true
        }
        Kind::Lateral(l) => {
            // the right side's text and the constants in force; its blank node labels
            // and generated names are local to it
            let _ = write!(
                s,
                "{}|{:?}|{}|{:?}|{:?}|{:?}|{:?}",
                l.pattern,
                l.optional,
                l.unscoped,
                match &l.graph {
                    super::plan::ActiveGraph::Var(v) => format!("?{}", ctx.var_name(*v)),
                    g => format!("{g:?}"),
                },
                l.keys.iter().map(|k| ctx.var_name(*k)).collect::<Vec<_>>(),
                l.outer
                    .iter()
                    .map(|(v, id)| (ctx.var_name(*v), id.0))
                    .collect::<Vec<_>>(),
                l.outer_scoped
                    .iter()
                    .map(|v| ctx.var_name(*v))
                    .collect::<Vec<_>>(),
            );
            // a remote loop's results are the endpoint's, and the right side and the
            // condition of an OPTIONAL one are compiled only as rows reach them
            l.service.is_none()
                && super::exists::pure_pattern(&l.pattern)
                && l.optional
                    .as_ref()
                    .and_then(Option::as_ref)
                    .is_none_or(super::exists::pure)
        }
        Kind::RegisteredProperty(_) => false,
        Kind::PropertyFn(spec) => {
            let _ = write!(s, "{:?}", spec);
            true
        }
        Kind::Filter(es) => es.iter().all(deterministic),
        Kind::Extend(_, e) | Kind::Assign(_, e) | Kind::Unfold { expr: e, .. } => deterministic(e),
        Kind::LeftJoin { expr } => expr.as_ref().is_none_or(deterministic),
        Kind::KeyedLeftJoin { expr, .. }
        | Kind::KeyedJoin { expr, .. }
        | Kind::RangeLeftJoin { expr, .. }
        | Kind::RangeJoin { expr, .. } => deterministic(expr),
        Kind::OrderBy { keys, limit } => {
            let _ = write!(s, "limit={limit:?}");
            keys.iter().all(|(e, _)| deterministic(e))
        }
        Kind::Group { aggs, .. } | Kind::WeightedGroup { aggs, .. } => {
            for (v, a) in aggs {
                let _ = write!(
                    s,
                    "?{}={:?}/{}/{};",
                    ctx.var_name(*v),
                    a.func,
                    a.distinct,
                    a.expr.as_ref().map(|e| e.display(ctx)).unwrap_or_default()
                );
                if let Some(f) = &a.fold {
                    let _ = write!(
                        s,
                        "fold/{}/{};",
                        f.value.as_ref().map(|e| e.display(ctx)).unwrap_or_default(),
                        f.order
                            .iter()
                            .map(|(e, asc)| format!("{asc}:{}", e.display(ctx)))
                            .collect::<Vec<_>>()
                            .join(",")
                    );
                }
            }
            aggs.iter().all(|(_, a)| {
                a.registered.is_none()
                    && a.expr.as_ref().is_none_or(deterministic)
                    && a.fold.as_ref().is_none_or(|f| {
                        f.value.as_ref().is_none_or(deterministic)
                            && f.order.iter().all(|(e, _)| deterministic(e))
                    })
            })
        }
        Kind::Path {
            spec,
            bound_from_left,
        } => {
            let _ = write!(
                s,
                "{:?}{:?}{}{}{:?}{:?}{}{:?}{:?}",
                spec.subj,
                spec.obj,
                spec.min,
                spec.max_one,
                spec.simple,
                spec.preds,
                bound_from_left,
                spec.graph,
                spec.count
            );
            if let Some(g) = spec.graph_var {
                let _ = write!(s, " graph=?{}", ctx.var_name(g));
            }
            true
        }
        _ => true,
    };
    if !ok {
        return false;
    }
    for c in &n.children {
        if !write_node(c, ctx, s) {
            return false;
        }
    }
    s.push(')');
    true
}

#[cfg(test)]
mod tests {
    use super::{Expr, Func, anon_regex, deterministic};

    #[test]
    fn volatile_aliases_and_dynamic_calls_are_not_deterministic() {
        for name in [
            "http://jena.apache.org/ARQ/function#now",
            "http://jena.apache.org/ARQ/function#uuid",
            "http://jena.apache.org/ARQ/function#struuid",
            "http://jena.apache.org/ARQ/function#eval",
            "http://jena.apache.org/ARQ/function#wait",
            "http://jena.apache.org/ARQ/function#print",
            "http://jena.apache.org/ARQ/function#execTime",
            "http://www.w3.org/2005/xpath-functions#apply",
        ] {
            assert!(
                !deterministic(&Expr::Call(Func::Ext(name.into()), vec![])),
                "{name}"
            );
        }
        for name in [
            "http://jena.apache.org/ARQ/function#strlen",
            "http://www.opengis.net/def/function/geosparql/metricDistance",
        ] {
            assert!(
                deterministic(&Expr::Call(Func::Ext(name.into()), vec![])),
                "{name}"
            );
        }
    }

    #[test]
    fn cache_purity_keeps_effects_and_query_time_out_when_nested() {
        use spargebra::algebra::Function;

        for local in ["wait", "print", "execTime"] {
            let effect = Expr::Call(
                Func::Ext(format!("http://jena.apache.org/ARQ/function#{local}")),
                vec![Expr::Var(0)],
            );
            let nested = Expr::Call(Func::Builtin(Function::StrLen), vec![effect]);
            assert!(!deterministic(&nested), "{local}");
        }
        let now = Expr::Call(Func::Builtin(Function::Now), vec![]);
        assert!(super::super::exprcache::impurity(&now).is_none());
        assert!(!deterministic(&now));
        assert!(!deterministic(&Expr::Coalesce(vec![Expr::Var(0), now])));
        assert!(deterministic(&Expr::Call(
            Func::Ext("http://jena.apache.org/ARQ/function#strlen".into()),
            vec![Expr::Var(0)],
        )));
    }

    #[test]
    fn generated_names_without_zero_padding_are_recognized() {
        // `format!("{:x}", u128)` drops leading zeros: 1 in 16 names is shorter than 32
        for name in [
            "747f263623102c9077294cf98085481f",
            "4b0701a3941a6fac1867cf67729c4f",
            "1234567890abcdef1",
        ] {
            let text = format!("(Bind [?c := ?{name}] {{?t}})");
            let c = anon_regex().captures(&text).expect(name);
            assert_eq!(&c[1], name);
        }
        // ordinary short variable names are left alone
        assert!(anon_regex().captures("(Bind [?c := ?abc] {?t})").is_none());
    }
}

#[cfg(test)]
mod shard_tests {
    use super::*;

    /// The largest entry `put` accepts is kept, whatever number of shards the host asks
    /// for. The default asks for four per CPU, so 64 on a host with 16 CPUs.
    #[test]
    fn largest_accepted_result_is_kept_on_any_host() {
        let budget = 64u64 << 20;
        for shards in [1, 4, 16, 64, 128, 256, 1024] {
            let store = ResultStore::with_shards(budget, 0, shards);
            let c = store.cache.as_ref().unwrap();
            let key = NsKey {
                ns: 0,
                key: "k0".to_string(),
            };
            let rows = ((store.max_entry_bytes - 64 - key.key.len() as u64) / 8) as usize;
            let entry = Arc::new(Entry {
                vars: vec!["x".into()],
                sorted: vec![],
                cols: Arc::new(vec![vec![Id(0); rows]]),
                len: rows,
            });
            c.insert(key.clone(), entry);
            assert!(
                c.get(&NsKeyRef {
                    ns: 0,
                    key: &key.key
                })
                .is_some(),
                "{shards} shards ({} of {} bytes) dropped an entry that put accepts",
                c.num_shards(),
                c.shard_capacity()
            );
        }
    }
}

#[cfg(test)]
mod rename_tests {
    use super::{anon_regex, rename_anon, rename_anon_ascii};

    /// What the regular expression alone makes of a key, which [`rename_anon`] must match.
    fn by_regex(raw: &str, mut index: impl FnMut(&str) -> Option<usize>) -> String {
        anon_regex()
            .replace_all(raw, |c: &regex::Captures<'_>| match index(&c[1]) {
                Some(i) => format!("?\u{a7}{i}{}", &c[2]),
                None => c[0].to_string(),
            })
            .into_owned()
    }

    /// An index like the cache key's: a name is known when `known` says so, and gets the
    /// position of its first use.
    fn indexer(known: fn(&str) -> bool) -> impl FnMut(&str) -> Option<usize> {
        let mut seen: Vec<String> = Vec::new();
        move |name| {
            if !known(name) {
                return None;
            }
            Some(match seen.iter().position(|s| s == name) {
                Some(i) => i,
                None => {
                    seen.push(name.to_string());
                    seen.len() - 1
                }
            })
        }
    }

    const HEX17: &str = "0123456789abcdef0";
    const HEX32: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn ascii_scan_matches_the_expression_on_edge_cases() {
        let cases = [
            String::new(),
            "no variables".into(),
            "?".into(),
            "?x ?y".into(),
            format!("?{HEX17}"),
            format!("?{HEX17} ?{HEX17}|?{HEX32})"),
            // 16 and 33 digits are not generated names
            format!("?{} ?{HEX32}0 ", &HEX17[..16]),
            // a name character after the digits
            format!("?{HEX17}g ?{HEX17}_ ?{HEX17}A ?{HEX17}-"),
            // the byte after a name is part of the match, so a `?` there starts no name
            format!("?{HEX17}?{HEX32} ?{HEX17}"),
            format!("? _1?{HEX17} ? _2"),
            "? _12 ? _ ? _x ? _3a ? _4_".into(),
            "? bn1_a ? bn12_a.b-c_d ? bn_a ? bn1 ? bn1_ ? bn1_a?".into(),
            "? bn1_a.? bn2_b".into(),
            "?? _1?? bn1_x??".into(),
            format!("<http://e/?q={HEX17}> \"? _1\" ?{HEX17}"),
        ];
        for known in [
            (|_| true) as fn(&str) -> bool,
            |_| false,
            |n| n.len() % 2 == 0,
        ] {
            for raw in &cases {
                assert_eq!(
                    rename_anon_ascii(raw, indexer(known)),
                    by_regex(raw, indexer(known)),
                    "{raw:?}"
                );
                assert_eq!(
                    rename_anon(raw.clone(), indexer(known)),
                    by_regex(raw, indexer(known)),
                    "{raw:?}"
                );
            }
        }
    }

    /// Keys assembled at random from the pieces that matter to the expression.
    #[test]
    fn ascii_scan_matches_the_expression_on_generated_keys() {
        let pieces = [
            "?",
            " ",
            "_",
            "bn",
            "b",
            "n",
            "1",
            "42",
            "a",
            "f",
            "g",
            "Z",
            ".",
            "-",
            "|",
            "(",
            ")",
            "0123456789abcdef",
            "0123456789abcde",
            "x",
        ];
        // a small deterministic generator, so that a failure can be reproduced
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..20_000 {
            let n = 1 + (next() % 12) as usize;
            let raw: String = (0..n)
                .map(|_| pieces[(next() % pieces.len() as u64) as usize])
                .collect();
            for known in [(|_| true) as fn(&str) -> bool, |n| n.len() % 2 == 0] {
                assert_eq!(
                    rename_anon_ascii(&raw, indexer(known)),
                    by_regex(&raw, indexer(known)),
                    "{raw:?}"
                );
            }
        }
    }

    /// A key with text outside ASCII goes through the expression, whose digits include
    /// those of other scripts.
    #[test]
    fn other_scripts_use_the_expression() {
        for raw in [
            format!("\"caf\u{e9}\" ?{HEX17} ? _1"),
            "? _\u{663}?".to_string(),
            format!("? bn\u{663}_a ?{HEX32}\u{e9}"),
        ] {
            assert_eq!(
                rename_anon(raw.clone(), indexer(|_| true)),
                by_regex(&raw, indexer(|_| true)),
                "{raw:?}"
            );
        }
    }
}
