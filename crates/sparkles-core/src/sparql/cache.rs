//! Query (sub)result cache (QLever `QueryResultCache`).
//!
//! Executed operator subtrees are cached under a canonical key built from the plan
//! (operators, descriptions, variable *names*, constants) plus the snapshot version and
//! the query dataset, so a later query containing the same subtree — even with different
//! variable ids — reuses the result. Results containing query-local terms, and subtrees
//! with non-deterministic functions or SERVICE, are never cached.

use super::ctx::Ctx;
use super::expr::{Expr, Func};
use super::plan::{GraphFilter, Kind, Node};
use super::svccache::{NsKey, NsKeyRef, ServiceStore};
use super::table::{Table, VarId};
use crate::id::{Id, Tag};
use crate::index::{Key, Perm};
use crate::store::Snapshot;
use parking_lot::Mutex;
use spargebra::algebra::Function;
use std::fmt::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A cached result with variables stored by name.
pub struct Entry {
    vars: Vec<String>,
    sorted: Vec<String>,
    // The entry's Arc already pins these columns for the full duration of a hit.
    cols: Vec<Vec<Id>>,
    // Include the namespace key and descriptors even when the table has no rows.
    weight: u64,
    len: usize,
    /// how a later commit can reuse the entry, for a subtree with a footprint computed
    /// on a plain snapshot
    reuse: Option<Reuse>,
    _lease: Option<sparkles_budget::MemoryLease>,
}

#[derive(Clone)]
struct Weighter;
impl quick_cache::Weighter<NsKey, Arc<Entry>> for Weighter {
    fn weight(&self, _: &NsKey, v: &Arc<Entry>) -> u64 {
        v.weight
    }
}

/// The storage of cached results that stores can share, with the storage of remote
/// SERVICE results. A server holds one for all its datasets.
pub struct ResultStore {
    pub(crate) retained: crate::store::caches::Retained,
    cache: Option<quick_cache::sync::Cache<NsKey, Arc<Entry>, Weighter>>,
    max_entry_bytes: u64,
    service: Arc<ServiceStore>,
}

impl ResultStore {
    /// Storage of at most `bytes` for results (0 turns it off) and `service_bytes` for
    /// remote SERVICE results.
    pub fn new(bytes: u64, service_bytes: u64) -> ResultStore {
        Self::with_shards(bytes, service_bytes, super::svccache::host_shards(bytes))
    }

    /// [`new`](Self::new) asking for `shards` shards, of which the cache keeps at most
    /// [`MAX_SHARDS`](super::svccache::MAX_SHARDS), so an entry up to an eighth of the
    /// budget always fits its shard.
    fn with_shards(bytes: u64, service_bytes: u64, shards: usize) -> ResultStore {
        ResultStore {
            retained: Default::default(),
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
                u.bytes += v.weight;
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
    /// the cached results that later commits may still answer, by key without its view
    /// prefix
    anchors: Mutex<Anchors>,
}

impl ResultCache {
    pub(crate) fn bind_pool(&self, pool: &Arc<super::pool::QueryPool>) {
        self.store.retained.bind(pool);
        self.store.service.retained.bind(pool);
    }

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
            anchors: Mutex::new(Anchors::default()),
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
            anchors: Mutex::new(Anchors::default()),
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

    /// Upper bound for a cached result, including its columns and metadata.
    pub(crate) fn max_entry_bytes(&self) -> u64 {
        self.store.max_entry_bytes
    }

    /// Look up a cached result stored under exactly `key`. The request's row and memory
    /// budgets apply before the columns are copied, exactly as they would to recomputing
    /// the result.
    pub fn get(&self, key: &CacheKey, ctx: &Ctx) -> crate::error::Result<Option<Table>> {
        self.get_planned(key, None, ctx)
    }

    /// Look up a cursor subtree, holding a hit under a
    /// charge of its own. `admit` gets the shape of the copy a hit makes, as rows,
    /// columns and sort variables, and returns the copy's charge, or `None` when the
    /// query cannot hold it. The columns are copied only once the charge is taken, and
    /// an entry that is refused counts as a miss, since the query computes its result.
    pub(crate) fn probe_with_plan<C>(
        &self,
        key: &CacheKey,
        plan: &KeyPlan<'_>,
        ctx: &Ctx,
        admit: impl FnOnce(usize, usize, usize) -> Option<C>,
    ) -> crate::error::Result<Probe<C>> {
        if self.store.cache.is_none() {
            return Ok(Probe::Miss);
        }
        let Some(e) = self.lookup(key, Some(plan), ctx)? else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return Ok(Probe::Miss);
        };
        let charge = match ctx.check_output_rows(e.len) {
            Ok(()) => admit(e.len, e.cols.len(), e.sorted.len()),
            Err(crate::error::Error::BudgetExceeded(_)) => None,
            Err(error) => return Err(error),
        };
        let Some(charge) = charge else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return Ok(Probe::Refused);
        };
        self.hits.fetch_add(1, Ordering::Relaxed);
        let vars: Vec<VarId> = e.vars.iter().map(|n| ctx.var(key.resolve(n))).collect();
        let sorted: Vec<VarId> = e.sorted.iter().map(|n| ctx.var(key.resolve(n))).collect();
        let table = Table {
            vars,
            cols: e.cols.clone(),
            len: e.len,
            sorted,
        };
        Ok(Probe::Hit(table, charge))
    }

    fn get_planned(
        &self,
        key: &CacheKey,
        plan: Option<&KeyPlan<'_>>,
        ctx: &Ctx,
    ) -> crate::error::Result<Option<Table>> {
        if self.store.cache.is_none() {
            return Ok(None);
        }
        Ok(match self.lookup(key, plan, ctx)? {
            Some(e) => {
                ctx.check_output(e.len, e.cols.len())?;
                self.hits.fetch_add(1, Ordering::Relaxed);
                let vars: Vec<VarId> = e.vars.iter().map(|n| ctx.var(key.resolve(n))).collect();
                let sorted: Vec<VarId> = e.sorted.iter().map(|n| ctx.var(key.resolve(n))).collect();
                Some(Table {
                    vars,
                    cols: e.cols.clone(),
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

    /// A whole-input cursor keeps credit for a cache hit. Entries stay
    /// plain data; the caller acquires its own capacity before copying any columns.
    pub(super) fn get_owned<'ctx>(
        &self,
        key: &CacheKey,
        plan: &KeyPlan<'_>,
        ctx: &'ctx Ctx,
    ) -> crate::error::Result<Option<super::table::Materialized<'ctx>>> {
        use super::table::Materialized;
        use crate::algo::memory;
        use crate::id::Id;
        if self.store.cache.is_none() {
            return Ok(None);
        }
        let Some(e) = self.lookup(key, Some(plan), ctx)? else {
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
        out.table.cols = e.cols.clone();
        out.table.len = e.len;
        if super::algosvc::table_capacity(&out.table)? != bytes {
            return Err(crate::error::Error::invalid(
                "algorithm result clone exceeded its admitted capacity",
            ));
        }
        Ok(Some(out))
    }

    /// Cache a result stored under exactly `key` unless it holds query-local terms or is
    /// too large.
    pub fn put(&self, key: CacheKey, t: &Table, ctx: &Ctx) {
        self.put_planned(key, None, t, ctx);
    }

    /// [`put`](Self::put) for the executor, which also passes the subtree `plan` the key
    /// describes. A result of a subtree with a footprint on a plain snapshot keeps that
    /// snapshot's pin in its entry, and the view notes where later commits find it.
    pub(crate) fn put_with_plan(&self, key: CacheKey, plan: KeyPlan<'_>, t: &Table, ctx: &Ctx) {
        self.put_planned(key, Some(plan), t, ctx);
    }

    fn put_planned(&self, key: CacheKey, plan: Option<KeyPlan<'_>>, t: &Table, ctx: &Ctx) {
        let Some(c) = &self.store.cache else { return };
        let bytes = t.cols.iter().fold(0u64, |sum, col| {
            sum.saturating_add(size_of_val(col.as_slice()) as u64)
        });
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
        let mut anchor = None;
        let reuse = match (&key.stable, plan) {
            (Some(stable), Some(plan))
                if key.key.len() <= MAX_ANCHOR_KEY
                    && key.key.len() - stable.prefix <= MAX_ANCHOR_KEY =>
            {
                plan.into_footprint().and_then(|footprint| {
                    let pin = Pin::of(&ctx.snap)?;
                    let generation = pin.generation();
                    let slot = PinSlot::new(pin);
                    anchor = Some((stable.prefix, generation, slot.revoker()));
                    Some(Reuse { footprint, slot })
                })
            }
            _ => None,
        };
        let store = |v: &VarId| key.canonical(&ctx.var_name(*v));
        let vars: Vec<_> = t.vars.iter().map(store).collect();
        let sorted: Vec<_> = t.sorted.iter().map(store).collect();
        // Include column descriptors and names even for an empty, wide table.
        let names = vars
            .iter()
            .chain(&sorted)
            .map(|s| size_of::<String>() + s.capacity())
            .sum::<usize>();
        let retained = bytes
            .saturating_add(
                (size_of::<Entry>()
                    + 2 * size_of::<usize>()
                    + size_of::<NsKey>()
                    + names
                    + t.cols.len() * size_of::<Vec<Id>>()
                    + key.key.len()) as u64,
            )
            .saturating_add(reuse.as_ref().map_or(0, Reuse::bytes));
        if retained > self.store.max_entry_bytes {
            return;
        }
        let Ok(lease) = self.store.retained.reserve(retained) else {
            return;
        };
        let entry = Arc::new(Entry {
            _lease: lease,
            vars,
            sorted,
            cols: t.cols.clone(),
            weight: retained,
            len: t.len(),
            reuse,
        });
        let rest = anchor.map(|(prefix, generation, revoke)| {
            (
                key.key[prefix..].to_owned(),
                Arc::<str>::from(key.key.as_str()),
                generation,
                revoke,
            )
        });
        let ns_key = NsKey {
            ns: self.ns,
            key: key.key,
        };
        c.insert(ns_key.clone(), entry);
        if let Some((rest, stored, generation, revoke)) = rest {
            let mut retired = Vec::new();
            let rejected = {
                let mut anchors = self.anchors.lock();
                let still_winner = c
                    .get(&ns_key)
                    .and_then(|e| e.reuse.as_ref().map(|r| revoke.owns(&r.slot)))
                    .unwrap_or(false);
                if still_winner {
                    anchors.insert(rest, stored, generation, revoke, &mut retired);
                    None
                } else {
                    Some(revoke)
                }
            };
            drop(rejected);
            drop(retired);
        }
    }

    /// The entry stored under `key`, or, with the subtree's `plan`, the entry of an
    /// anchor with the same key at another commit when a proof shows that no quad its
    /// subtree reads changed since. A proven entry moves to this snapshot's state, so the
    /// next proof starts there. The footprint of the plan is built only when such an
    /// anchor exists.
    fn lookup(
        &self,
        key: &CacheKey,
        plan: Option<&KeyPlan<'_>>,
        ctx: &Ctx,
    ) -> crate::error::Result<Option<Arc<Entry>>> {
        let Some(c) = self.store.cache.as_ref() else {
            return Ok(None);
        };
        let get = |key: &str| c.get(&NsKeyRef { ns: self.ns, key });
        if let Some(e) = get(&key.key) {
            return Ok(Some(e));
        }
        let (Some(stable), Some(plan)) = (&key.stable, plan) else {
            return Ok(None);
        };
        let rest = &key.key[stable.prefix..];
        let Some(stored) = self.anchors.lock().map.get(rest).map(|a| a.stored.clone()) else {
            return Ok(None);
        };
        let Some(e) = get(&stored) else {
            let removed = {
                let mut anchors = self.anchors.lock();
                if anchors
                    .map
                    .get(rest)
                    .is_some_and(|a| Arc::ptr_eq(&a.stored, &stored))
                {
                    anchors.remove(rest)
                } else {
                    None
                }
            };
            drop(removed);
            return Ok(None);
        };
        let Some(reuse) = &e.reuse else {
            return Ok(None);
        };
        let commit = ctx.snap.commit;
        let Some(pin) = reuse.slot.pin_for(commit) else {
            return Ok(None);
        };
        if plan.footprint() != Some(&reuse.footprint) {
            return Ok(None);
        }
        if !unchanged(&pin, &ctx.snap, &reuse.footprint, &mut || ctx.check())? {
            reuse.slot.failed(commit);
            return Ok(None);
        }
        if !pin.same_state(&ctx.snap)
            && let Some(next) = Pin::of(&ctx.snap)
        {
            reuse.slot.advance(&pin, next);
        }
        Ok(Some(e))
    }

    /// Drop this view's entries. Another namespace's stay.
    pub fn clear(&self) {
        let old_anchors = std::mem::take(&mut *self.anchors.lock());
        drop(old_anchors);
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
                .map(|(_, v)| v.weight)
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
    /// how a later commit can reuse the entry, for a key of a plain snapshot
    stable: Option<Stable>,
}

/// Where a cache key of a plain snapshot continues after its generation and commit.
struct Stable {
    prefix: usize,
}

/// What [`ResultCache::probe_with_plan`] found.
pub(crate) enum Probe<C> {
    /// No entry answers the key.
    Miss,
    /// An entry answers the key, and the query cannot hold a copy of it.
    Refused,
    /// A copy of the entry, under the charge the caller took for it.
    Hit(Table, C),
}

/// The subtree a cache key describes, with its footprint, built when a reuse proof or
/// an insertion first needs it. The executor keeps it beside the key for one evaluation
/// of the subtree, so the key itself stays plain shared data.
pub(crate) struct KeyPlan<'n> {
    /// The subtree, or `None` once only its footprint is kept.
    node: Option<&'n Node>,
    footprint: std::cell::OnceCell<Option<Footprint>>,
}

impl<'n> KeyPlan<'n> {
    pub(crate) fn new(node: &'n Node) -> KeyPlan<'n> {
        KeyPlan {
            node: Some(node),
            footprint: std::cell::OnceCell::new(),
        }
    }

    /// The plan of a subtree that is no longer at hand, by the footprint taken from it
    /// with [`KeyPlan::take_footprint`]. A cursor keeps it while it pulls the subtree's
    /// rows, to store them when they are all out.
    pub(crate) fn of_footprint(footprint: Option<Footprint>) -> KeyPlan<'static> {
        KeyPlan {
            node: None,
            footprint: std::cell::OnceCell::from(footprint),
        }
    }

    /// The footprint of the subtree.
    fn footprint(&self) -> Option<&Footprint> {
        self.footprint
            .get_or_init(|| self.node.and_then(footprint_of))
            .as_ref()
    }

    /// The footprint of the subtree, built now when no proof needed it.
    fn into_footprint(self) -> Option<Footprint> {
        let node = self.node;
        self.footprint
            .into_inner()
            .unwrap_or_else(|| node.and_then(footprint_of))
    }

    /// [`KeyPlan::into_footprint`], for [`KeyPlan::of_footprint`].
    pub(crate) fn take_footprint(self) -> Option<Footprint> {
        self.into_footprint()
    }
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
    // the view key starts `g{generation}|c{commit}|`, and the rest does not name the commit
    let stable = (!ctx.calls_extensions && plain(&ctx.snap))
        .then(|| {
            let prefix = key.match_indices('|').nth(1)?.0 + 1;
            Some(Stable { prefix })
        })
        .flatten();
    Some(CacheKey { key, anon, stable })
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
    // The generation and commit above identify one immutable layer. The
    // asserted view of the very same commit must have a distinct key.
    if ctx.snap.derived_layer().is_some() {
        s.write_str("layer|")?;
    }
    // a view that hides triples reads other data than the commit holds
    if let Some(m) = &ctx.snap.mask {
        write!(s, "m{}|", m.key)?;
    }
    Ok(())
}

fn raw_key(n: &Node, ctx: &Ctx) -> Option<String> {
    let mut s = view_key(ctx);
    s.reserve(256);
    // Scalar geometry calls can be nested anywhere in a cached subtree without
    // a spatial plan node. Held and repaired snapshots can share a commit and
    // cache, so distinguish unreadable settings from defaults and key the two
    // settings used by scalar evaluation without hashing the full index config.
    if ctx
        .snap
        .index_failure(crate::store::AuxiliaryIndex::Geo)
        .is_some()
    {
        s.push_str("geo:degraded|");
    } else if let Some(view) = &ctx.snap.geo {
        let cfg = &view.config;
        let _ = write!(s, "geo:{}:{}|", cfg.distance.as_str(), cfg.max_vertices);
    }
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
            if let Some((m, inc)) = sp.max_metres {
                let _ = write!(s, "m{:x}{}", m.to_bits(), u8::from(inc));
            }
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
            // FROM can resolve to the same active graph for principals with
            // different scoring corpora. The active dataset alone cannot key it.
            if ctx.graphs.as_ref().is_some_and(|a| !a.reads_everything()) || ctx.snap.mask.is_some()
            {
                return false;
            }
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
        Kind::UnionIndexJoin(j) => j.probes.iter().all(|p| {
            // Branch-local column assignments and residuals distinguish
            // otherwise identical permutations and prefixes.
            let _ = write!(
                s,
                "{:?}{:?}{:?}{:?}{:?}{};",
                p.scan.perm, p.scan.prefix, p.scan.graph, p.scan.eqs, p.scan.cols, p.scan.dedup
            );
            p.filter.iter().all(|e| {
                let _ = write!(s, "{:?}", e.cache_key(ctx));
                deterministic(e)
            })
        }),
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
                for e in a.registered_args() {
                    let _ = write!(s, "arg/{};", e.display(ctx));
                }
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
            if let Some(path) = &spec.compound {
                let _ = write!(s, " compound={path:?}");
            }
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

// ------------------------------------------------------------ reuse across commits ------
//
// A cached value keyed by a commit is still the answer at a later commit when no quad
// that differs between the two states can be one the value reads. The proof below
// establishes that for plain committed snapshots of one generation by walking the
// symmetric difference of their deltas, restricted to the graphs the value reads, and
// gives up after a bounded number of steps. The RDFS schema reader, the query result
// cache and the algorithm projection cache share it.
//
// The state a value was last proven for (a [`Pin`]) lives with the value itself: in the
// result cache's entry, in the projection cache's entry and in the RDFS reader, so it is
// released when the cache evicts or clears the value or never admits it.

/// The most differing quads in the walked graphs that a reuse proof reads before it
/// gives up.
pub(crate) const PROOF_MAX_QUADS: u64 = 4096;
/// The most cancellation polls a reuse proof makes before it gives up. The delta walk
/// polls once per 64 leaf or key steps, so this bounds the walk at 262,144 steps.
pub(crate) const PROOF_MAX_POLLS: u64 = 4096;
/// The most quad patterns a footprint holds. A larger one is not worth proving.
pub(crate) const FOOTPRINT_MAX_ATOMS: usize = 64;
/// The tree levels a proof's leaf cursor is assumed to stack at most. A delta key set's
/// branches hold at least half of their 32 children, so 32 levels cover any set an
/// address space can hold, and a cursor's stack doubles to at most twice its height.
const PROOF_CURSOR_LEVELS: usize = 32;

/// The graphs a footprint atom reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Graphs {
    All,
    Default,
    Named,
    /// sorted graph ids, shared by the atoms of one graph scope
    Set(Arc<[u64]>),
}

impl Graphs {
    /// The graphs of `filter`. A graph set is copied once; clones share it.
    pub(crate) fn of(filter: &GraphFilter) -> Graphs {
        match filter {
            GraphFilter::All => Graphs::All,
            GraphFilter::Default => Graphs::Default,
            GraphFilter::Named => Graphs::Named,
            GraphFilter::One(g) => Graphs::Set(Arc::from([*g])),
            GraphFilter::Set(_) | GraphFilter::PreparedSet(_) => {
                let mut ids = filter.set_ids().unwrap_or_default().to_vec();
                ids.sort_unstable();
                ids.dedup();
                Graphs::Set(ids.into())
            }
        }
    }

    /// The heap bytes [`of`](Self::of) allocates for `filter`, before it does.
    pub(crate) fn bytes_of(filter: &GraphFilter) -> u64 {
        match filter {
            GraphFilter::All | GraphFilter::Default | GraphFilter::Named => 0,
            GraphFilter::One(_) => (2 * size_of::<usize>() + size_of::<u64>()) as u64,
            GraphFilter::Set(_) | GraphFilter::PreparedSet(_) => {
                let n = filter.set_ids().map_or(0, <[u64]>::len) as u64;
                // the sorted copy, then the shared slice it becomes
                2 * n * size_of::<u64>() as u64 + 2 * size_of::<usize>() as u64
            }
        }
    }
}

/// A quad pattern with a constant predicate: every quad a cached value reads matches
/// one atom of its footprint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Atom {
    /// constants by quad position (subject, predicate, object, graph)
    quad: [Option<u64>; 4],
    graphs: Graphs,
}

impl Atom {
    /// The atom of `quad` in `graphs`, or `None` when the predicate is not a constant.
    /// `u64::MAX`, which a GSPO prefix uses for any graph, is no constant.
    pub(crate) fn new(quad: [Option<u64>; 4], graphs: Graphs) -> Option<Atom> {
        let quad = quad.map(|c| c.filter(|&c| c != u64::MAX));
        quad[1]?;
        Some(Atom { quad, graphs })
    }

    /// The atom of a scan of `perm` with the constant key prefix `prefix` in `graphs`.
    pub(crate) fn scan(perm: Perm, prefix: &[u64], graphs: Graphs) -> Option<Atom> {
        let order = perm.order();
        let mut quad = [None; 4];
        for (i, &c) in prefix.iter().enumerate().take(4) {
            quad[order[i]] = Some(c);
        }
        Atom::new(quad, graphs)
    }

    /// Whether `q` can be a quad this atom reads. A freshly interned term may be the
    /// term a constant of the plan did not resolve to when the value was computed, so
    /// it matches any constant.
    fn matches(&self, q: &[Id; 4], fresh: &dyn Fn(Id) -> bool) -> bool {
        let fixed = (0..4).all(|i| self.quad[i].is_none_or(|c| q[i].0 == c || fresh(q[i])));
        fixed
            && match &self.graphs {
                Graphs::All => true,
                Graphs::Default => q[3] == Id::DEFAULT_GRAPH,
                Graphs::Named => q[3] != Id::DEFAULT_GRAPH,
                Graphs::Set(ids) => ids.binary_search(&q[3].0).is_ok() || fresh(q[3]),
            }
    }

    /// Add the graph id intervals this atom can read to `spans`, and say whether a
    /// freshly interned graph can be one of them only because it may be a constant the
    /// plan did not resolve. The ids of a graph set in `seen` are already there.
    fn spans<'a>(&'a self, spans: &mut Vec<(u64, u64)>, seen: &mut Vec<&'a Arc<[u64]>>) -> bool {
        let default = Id::DEFAULT_GRAPH.0;
        if let Some(g) = self.quad[3] {
            spans.push((g, g));
            return true;
        }
        match &self.graphs {
            Graphs::All => spans.push((0, u64::MAX)),
            Graphs::Default => spans.push((default, default)),
            Graphs::Named => {
                if default > 0 {
                    spans.push((0, default - 1));
                }
                if default < u64::MAX {
                    spans.push((default + 1, u64::MAX));
                }
            }
            Graphs::Set(ids) => {
                if !seen.iter().any(|s| Arc::ptr_eq(s, ids)) {
                    seen.push(ids);
                    spans.extend(ids.iter().map(|&g| (g, g)));
                }
                return true;
            }
        }
        false
    }
}

/// The quads a cached value is a function of, as quad patterns with constant
/// predicates. A value whose reads cannot be bounded this way has no footprint.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Footprint {
    atoms: Vec<Atom>,
    /// The caller checks that every term the value depends on resolves to the same id in
    /// both states, so a freshly interned term matches no constant.
    resolved: bool,
}

impl Footprint {
    /// A footprint with room for `atoms` atoms.
    pub(crate) fn with_capacity(atoms: usize) -> Footprint {
        Footprint {
            atoms: Vec::with_capacity(atoms),
            resolved: false,
        }
    }

    /// A footprint whose caller checks the resolution of every term it depends on.
    pub(crate) fn resolved() -> Footprint {
        Footprint {
            atoms: Vec::new(),
            resolved: true,
        }
    }

    /// Add `atom`, or say that the footprint grew too large.
    pub(crate) fn push(&mut self, atom: Atom) -> bool {
        if !self.atoms.contains(&atom) {
            if self.atoms.len() >= FOOTPRINT_MAX_ATOMS {
                return false;
            }
            self.atoms.push(atom);
        }
        true
    }

    /// The heap bytes of a footprint of `atoms` atoms, without their graph sets.
    pub(crate) fn bytes_for(atoms: usize) -> u64 {
        (atoms * size_of::<Atom>()) as u64
    }

    /// The heap bytes the footprint holds, counting each shared graph set once.
    pub(crate) fn bytes(&self) -> u64 {
        let mut sets: Vec<&Arc<[u64]>> = Vec::new();
        let mut bytes = Footprint::bytes_for(self.atoms.capacity());
        for a in &self.atoms {
            if let Graphs::Set(ids) = &a.graphs
                && !sets.iter().any(|s| Arc::ptr_eq(s, ids))
            {
                sets.push(ids);
                bytes += (ids.len() * size_of::<u64>() + 2 * size_of::<usize>()) as u64;
            }
        }
        bytes
    }

    /// The most heap bytes a proof of this footprint allocates: its ranges, and the two
    /// leaf cursors that walk the delta trees. Counted without allocating, so a caller
    /// can admit the bytes before the proof.
    pub(crate) fn proof_bytes(&self) -> u64 {
        let mut spans = 1usize;
        for (i, a) in self.atoms.iter().enumerate() {
            spans += match &a.graphs {
                // a graph set shared by earlier atoms is walked once
                Graphs::Set(ids) if a.quad[3].is_none() => {
                    let seen = self.atoms[..i].iter().any(|b| {
                        b.quad[3].is_none()
                            && matches!(&b.graphs, Graphs::Set(other) if Arc::ptr_eq(other, ids))
                    });
                    if seen { 0 } else { ids.len() }
                }
                _ => 2,
            };
        }
        let per = 2 * size_of::<(u64, u64)>() + size_of::<(Key, Key)>() + size_of::<usize>();
        let cursors = 2 * PROOF_CURSOR_LEVELS * 2 * size_of::<(usize, usize)>();
        (spans * per + self.atoms.len() * size_of::<usize>() + cursors) as u64
    }

    /// The disjoint GSPO key ranges a proof walks: the graphs the atoms can read, and the
    /// graphs interned after `dvocab_len` when one of them can stand for a graph constant
    /// that did not resolve.
    fn ranges(&self, dvocab_len: u64) -> Vec<(Key, Key)> {
        let mut spans = Vec::new();
        let mut seen = Vec::new();
        let mut fresh = false;
        for a in &self.atoms {
            fresh |= a.spans(&mut spans, &mut seen);
        }
        if fresh && !self.resolved && dvocab_len <= crate::id::PAYLOAD_MASK {
            spans.push((
                Id::delta(dvocab_len).0,
                Id::delta(crate::id::PAYLOAD_MASK).0,
            ));
        }
        spans.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(spans.len());
        for (lo, hi) in spans {
            match merged.last_mut() {
                Some(last) if lo <= last.1.saturating_add(1) => last.1 = last.1.max(hi),
                _ => merged.push((lo, hi)),
            }
        }
        merged
            .into_iter()
            .map(|(lo, hi)| ([lo, 0, 0, 0], [hi, u64::MAX, u64::MAX, u64::MAX]))
            .collect()
    }
}

/// Whether `snap` is a committed state that a reuse proof can compare: the live data of
/// a branch at a commit, with no hidden triples, attached overlay, pinned evidence
/// configuration or linked upstream generation, and not a past state.
pub(crate) fn plain(snap: &Snapshot) -> bool {
    snap.cacheable
        && snap.derived_layer().is_none()
        && !snap.historical
        && snap.mask.is_none()
        && snap.overlay_holds.is_none()
        && !snap.restored_base
        && snap.pinned_evidence.is_none()
        && snap.history_charge.is_none()
        && snap.generation.link.is_none()
}

#[cfg(test)]
static LIVE_PINS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The pins that exist in this process.
#[cfg(test)]
pub(crate) fn live_pins() -> usize {
    LIVE_PINS.load(Ordering::SeqCst)
}

/// Counts the live pins, for tests that check that pins are released.
#[cfg(test)]
struct Live;

#[cfg(test)]
impl Live {
    fn new() -> Live {
        LIVE_PINS.fetch_add(1, Ordering::SeqCst);
        Live
    }
}

#[cfg(test)]
impl Clone for Live {
    fn clone(&self) -> Live {
        Live::new()
    }
}

#[cfg(test)]
impl Drop for Live {
    fn drop(&mut self) {
        LIVE_PINS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The state of a plain snapshot that a cached value was computed at, or last proven
/// for. It keeps the snapshot's GSPO insert and delete key sets, the two a proof reads,
/// which share their nodes with later deltas of the generation, so holding them costs
/// the nodes that later writes copied.
#[derive(Clone)]
pub(crate) struct Pin {
    dataset: uuid::Uuid,
    branch: uuid::Uuid,
    generation: u64,
    pub(crate) commit: u64,
    dvocab_len: u64,
    ins: crate::store::KeySet,
    del: crate::store::KeySet,
    #[cfg(test)]
    _live: Live,
}

impl Pin {
    /// The pin of `snap`, when it is plain.
    pub(crate) fn of(snap: &Snapshot) -> Option<Pin> {
        let [ins, del] = snap.delta.change_keys();
        plain(snap).then(|| Pin {
            dataset: snap.dataset_id,
            branch: snap.branch_id,
            generation: snap.generation.uid,
            commit: snap.commit,
            dvocab_len: snap.dvocab_len,
            ins: ins.clone(),
            del: del.clone(),
            #[cfg(test)]
            _live: Live::new(),
        })
    }

    /// Whether `snap` is a plain state of this pin's branch and generation whose terms
    /// include the pin's.
    fn comparable(&self, snap: &Snapshot) -> bool {
        plain(snap)
            && self.dataset == snap.dataset_id
            && self.branch == snap.branch_id
            && self.generation == snap.generation.uid
            && snap.dvocab_len >= self.dvocab_len
    }

    /// Whether `snap` is this pin's state.
    pub(crate) fn same_state(&self, snap: &Snapshot) -> bool {
        self.comparable(snap) && self.commit == snap.commit && self.dvocab_len == snap.dvocab_len
    }

    /// Whether `other` pins the same state as this pin.
    pub(crate) fn same_pin(&self, other: &Pin) -> bool {
        self.dataset == other.dataset
            && self.branch == other.branch
            && self.generation == other.generation
            && self.commit == other.commit
            && self.dvocab_len == other.dvocab_len
    }

    /// The generation the pin's state belongs to.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

/// Whether no quad that differs between the pinned state and `snap` can be one that
/// `fp` reads. `Ok(false)` when that is not so, when `snap` is not comparable with the
/// pin, or when the proof needs more than [`PROOF_MAX_QUADS`] differing quads or
/// [`PROOF_MAX_POLLS`] polls. `check` is the caller's request check, polled during the
/// walk, and its error is returned as it is.
pub(crate) fn unchanged(
    pin: &Pin,
    snap: &Snapshot,
    fp: &Footprint,
    check: &mut dyn FnMut() -> crate::error::Result<()>,
) -> crate::error::Result<bool> {
    if !pin.comparable(snap) {
        return Ok(false);
    }
    if pin.commit == snap.commit && pin.dvocab_len == snap.dvocab_len {
        return Ok(true);
    }
    check()?;
    let fresh_from = pin.dvocab_len;
    let fresh = |id: Id| !fp.resolved && id.tag() == Tag::Delta && id.payload() >= fresh_from;
    let ranges = fp.ranges(fresh_from);
    let quads = std::cell::Cell::new(0u64);
    let polls = std::cell::Cell::new(0u64);
    let failed: std::cell::RefCell<Option<crate::error::Error>> = Default::default();
    let check = std::cell::RefCell::new(check);
    let cancel = || {
        polls.set(polls.get() + 1);
        if polls.get() > PROOF_MAX_POLLS {
            return true;
        }
        match (check.borrow_mut())() {
            Ok(()) => false,
            Err(e) => {
                *failed.borrow_mut() = Some(e);
                true
            }
        }
    };
    let [ins, del] = snap.delta.change_keys();
    for (a, b) in [(ins, &pin.ins), (del, &pin.del)] {
        for (lo, hi) in &ranges {
            let whole = a.symmetric_difference_range_cancellable(b, lo, hi, &cancel, |k| {
                quads.set(quads.get() + 1);
                if quads.get() > PROOF_MAX_QUADS {
                    return false;
                }
                let q = Perm::Gspo.to_quad(k);
                !fp.atoms.iter().any(|atom| atom.matches(&q, &fresh))
            });
            if let Some(e) = failed.borrow_mut().take() {
                return Err(e);
            }
            if !whole {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// The state a cached value was computed at or last proven for, which the anchor that
/// notes the value can revoke. The value's cache entry owns the slot, so evicting or
/// clearing the entry drops the pin, and the anchor holds a [`PinRevoke`], so retiring
/// the anchor drops the pin while the entry stays to answer its own commit.
pub(crate) struct PinSlot(Arc<Mutex<PinState>>);

struct PinState {
    /// `None` once the anchor is retired
    pin: Option<Pin>,
    /// the last commit a proof failed for
    failed: u64,
}

impl PinSlot {
    pub(crate) fn new(pin: Pin) -> PinSlot {
        PinSlot(Arc::new(Mutex::new(PinState {
            pin: Some(pin),
            failed: u64::MAX,
        })))
    }

    /// The handle that revokes the slot's pin when it is dropped.
    pub(crate) fn revoker(&self) -> PinRevoke {
        PinRevoke(Arc::downgrade(&self.0))
    }

    /// The pin a proof at `commit` starts from, unless the slot is revoked or a proof
    /// already failed for that commit.
    pub(crate) fn pin_for(&self, commit: u64) -> Option<Pin> {
        let state = self.0.lock();
        if state.failed == commit {
            return None;
        }
        state.pin.clone()
    }

    /// Note that a proof failed for `commit`.
    pub(crate) fn failed(&self, commit: u64) {
        self.0.lock().failed = commit;
    }

    /// Move the slot from `from`, which a proof started at, to `next`, unless another
    /// reader moved it or its anchor revoked it meanwhile.
    pub(crate) fn advance(&self, from: &Pin, next: Pin) {
        let mut state = self.0.lock();
        if state.pin.as_ref().is_some_and(|p| p.same_pin(from)) {
            state.pin = Some(next);
            state.failed = u64::MAX;
        }
    }

    /// The bytes of the slot without the pin's shared key sets.
    pub(crate) fn bytes() -> u64 {
        (size_of::<PinState>() + 2 * size_of::<usize>() + size_of::<Mutex<()>>()) as u64
    }
}

/// Revokes the pin of a [`PinSlot`] when dropped, held by the anchor that notes it.
pub(crate) struct PinRevoke(std::sync::Weak<Mutex<PinState>>);

impl PinRevoke {
    /// Whether this revoker belongs to `slot`.
    pub(crate) fn owns(&self, slot: &PinSlot) -> bool {
        std::sync::Weak::as_ptr(&self.0) == Arc::as_ptr(&slot.0)
    }
}

impl Drop for PinRevoke {
    fn drop(&mut self) {
        if let Some(state) = self.0.upgrade() {
            let pin = state.lock().pin.take();
            drop(pin);
        }
    }
}

/// The footprint of a cached result and the state it was computed at or last proven
/// for, kept in its cache entry so the cache releases the pin with the entry.
struct Reuse {
    footprint: Footprint,
    slot: PinSlot,
}

impl Reuse {
    fn bytes(&self) -> u64 {
        // Entry already includes the inline Option<Reuse>.
        self.footprint.bytes() + PinSlot::bytes()
    }
}

/// Where a cached result that later commits may still answer is stored: the key of the
/// commit it was computed at. The entry holds the footprint and the pin, which the
/// anchor revokes when it is replaced, evicted or cleared.
struct Anchor {
    stored: Arc<str>,
    generation: u64,
    /// insertion order, for eviction
    seq: u64,
    _revoke: PinRevoke,
}

/// The most anchors a result cache view keeps.
const MAX_ANCHORS: usize = 256;
/// The longest key an anchor is kept for, and the most key bytes the anchors of a view
/// hold.
const MAX_ANCHOR_KEY: usize = 16 * 1024;
const MAX_ANCHOR_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
struct Anchors {
    /// by the key without its view prefix
    map: std::collections::HashMap<String, Anchor>,
    bytes: usize,
    seq: u64,
}

impl Anchors {
    fn remove(&mut self, rest: &str) -> Option<Anchor> {
        let (k, a) = self.map.remove_entry(rest)?;
        self.bytes = self.bytes.saturating_sub(k.len() + a.stored.len());
        Some(a)
    }

    /// Note `stored` as the entry a later commit finds for `rest`. Any anchor this
    /// replaces, retires or evicts is pushed onto `retired` so the caller drops its pin
    /// outside the anchor lock.
    fn insert(
        &mut self,
        rest: String,
        stored: Arc<str>,
        generation: u64,
        revoke: PinRevoke,
        retired: &mut Vec<Anchor>,
    ) {
        let size = rest.len() + stored.len();
        if rest.len() > MAX_ANCHOR_KEY || stored.len() > MAX_ANCHOR_KEY {
            if let Some(old) = self.remove(&rest) {
                retired.push(old);
            }
            return;
        }
        // anchors of another generation never prove again
        if self.map.values().any(|a| a.generation != generation) {
            let stale: Vec<String> = self
                .map
                .iter()
                .filter(|(_, a)| a.generation != generation)
                .map(|(k, _)| k.clone())
                .collect();
            for k in stale {
                if let Some(old) = self.remove(&k) {
                    retired.push(old);
                }
            }
        }
        if let Some(old) = self.remove(&rest) {
            retired.push(old);
        }
        while !self.map.is_empty()
            && (self.map.len() >= MAX_ANCHORS || self.bytes + size > MAX_ANCHOR_BYTES)
        {
            let oldest = self
                .map
                .iter()
                .min_by_key(|(_, a)| a.seq)
                .map(|(k, _)| k.clone())
                .expect("not empty");
            if let Some(old) = self.remove(&oldest) {
                retired.push(old);
            }
        }
        self.seq += 1;
        self.bytes += size;
        self.map.insert(
            rest,
            Anchor {
                stored,
                generation,
                seq: self.seq,
                _revoke: revoke,
            },
        );
    }
}

/// Whether `e` is a function of the row alone: no EXISTS, no registered or extension
/// function (a registry can change without a commit) and nothing that reads the clock
/// or is random.
fn closed(e: &Expr) -> bool {
    if !deterministic(e) {
        return false;
    }
    fn walk(e: &Expr) -> bool {
        match e {
            Expr::Call(Func::Ext(_) | Func::Registered(_), _) => false,
            Expr::Call(_, l) | Expr::Coalesce(l) => l.iter().all(walk),
            Expr::Or(a, b)
            | Expr::And(a, b)
            | Expr::Eq(a, b)
            | Expr::SameTerm(a, b)
            | Expr::Cmp(a, b, _)
            | Expr::Arith(a, b, _) => walk(a) && walk(b),
            Expr::Not(a) | Expr::Neg(a) | Expr::Pos(a) => walk(a),
            Expr::In(a, l, _) => walk(a) && l.iter().all(walk),
            Expr::If(a, b, c) => walk(a) && walk(b) && walk(c),
            Expr::Exists(_) => false,
            Expr::Const(_) | Expr::Lit(..) | Expr::Var(_) | Expr::Bound(_) => true,
        }
    }
    walk(e)
}

/// The footprint of a subtree whose every operator reads only quads of scans with a
/// constant predicate and combines their rows with closed expressions, or `None`.
fn footprint_of(n: &Node) -> Option<Footprint> {
    use spargebra::algebra::AggregateFunction;
    let mut fp = Footprint::default();
    // the graph scopes seen so far, so the atoms of one scope share its graph set
    let mut scopes: Vec<(&GraphFilter, Graphs)> = Vec::new();
    fn graphs<'n>(scopes: &mut Vec<(&'n GraphFilter, Graphs)>, filter: &'n GraphFilter) -> Graphs {
        if let Some((_, g)) = scopes.iter().find(|(f, _)| {
            std::ptr::eq(*f, filter)
                || match (f.set_ids(), filter.set_ids()) {
                    (Some(a), Some(b)) => a == b,
                    _ => false,
                }
        }) {
            return g.clone();
        }
        let g = Graphs::of(filter);
        if matches!(g, Graphs::Set(_)) {
            scopes.push((filter, g.clone()));
        }
        g
    }
    fn push<'n>(
        fp: &mut Footprint,
        scopes: &mut Vec<(&'n GraphFilter, Graphs)>,
        perm: Perm,
        prefix: &[u64],
        filter: &'n GraphFilter,
    ) -> bool {
        Atom::scan(perm, prefix, graphs(scopes, filter)).is_some_and(|a| fp.push(a))
    }
    let mut todo = vec![n];
    while let Some(n) = todo.pop() {
        let ok = match &n.kind {
            Kind::Scan(spec)
            | Kind::CountScan { spec, .. }
            | Kind::CountDistinctScan { spec, .. }
            | Kind::GroupCountScan { spec, .. } => {
                push(&mut fp, &mut scopes, spec.perm, &spec.prefix, &spec.graph)
            }
            Kind::RangeScan(spec, range) => {
                push(&mut fp, &mut scopes, spec.perm, &spec.prefix, &spec.graph)
                    && range.filter.iter().all(closed)
            }
            Kind::CountFilterScan { spec, filter, .. } => {
                push(&mut fp, &mut scopes, spec.perm, &spec.prefix, &spec.graph)
                    && filter.iter().all(closed)
            }
            Kind::IndexJoin(j) | Kind::UnionIndexJoin(j) => j.probes.iter().all(|p| {
                push(
                    &mut fp,
                    &mut scopes,
                    p.scan.perm,
                    &p.scan.prefix,
                    &p.scan.graph,
                ) && p.filter.iter().all(closed)
                    && p.star.as_ref().is_none_or(|st| {
                        Atom::new(
                            [None, Some(st.p), st.o, None],
                            graphs(&mut scopes, &st.graph),
                        )
                        .is_some_and(|a| fp.push(a))
                    })
            }),
            Kind::MultiwayJoin(spec) => spec
                .atoms
                .iter()
                .all(|a| push(&mut fp, &mut scopes, a.perm, &a.prefix, &a.graph)),
            Kind::Join { .. }
            | Kind::Union
            | Kind::Minus { .. }
            | Kind::HalfJoin { .. }
            | Kind::Sort(_)
            | Kind::Project(_)
            | Kind::Distinct
            | Kind::Slice { .. }
            | Kind::CountJoin { .. }
            | Kind::CountHalfJoin { .. }
            | Kind::CountJoinRuns { .. }
            | Kind::Empty => true,
            Kind::Values(t) => !t.cols.iter().flatten().any(|id| id.tag() == Tag::Local),
            Kind::Filter(es) => es.iter().all(closed),
            Kind::Extend(_, e) | Kind::Assign(_, e) => closed(e),
            Kind::LeftJoin { expr } => expr.as_ref().is_none_or(closed),
            Kind::KeyedLeftJoin { expr, .. }
            | Kind::KeyedJoin { expr, .. }
            | Kind::RangeLeftJoin { expr, .. }
            | Kind::RangeJoin { expr, .. } => closed(expr),
            Kind::OrderBy { keys, .. } => keys.iter().all(|(e, _)| closed(e)),
            Kind::Group { aggs, .. } => aggs.iter().all(|(_, a)| {
                a.registered.is_none()
                    && a.fold.is_none()
                    && !matches!(a.func, AggregateFunction::Custom(_))
                    && a.expr.as_ref().is_none_or(closed)
            }),
            _ => false,
        };
        if !ok {
            return None;
        }
        todo.extend(&n.children);
    }
    Some(fp)
}

#[cfg(test)]
#[path = "cross_commit_tests.rs"]
mod cross_commit_tests;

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

/// A cache key is plain data that threads share.
#[allow(dead_code)]
fn _assert_cache_key_sync() {
    fn is_sync<T: Send + Sync>() {}
    is_sync::<CacheKey>();
}

#[cfg(test)]
mod shard_tests {
    use super::*;

    /// The public lookup and insertion take a key and a context alone, and answer the
    /// exact key.
    #[test]
    fn retained_results_charge_empty_columns_and_release_after_clear() {
        let store = crate::store::Store::in_memory(Default::default());
        let ctx = Ctx::new(store.snapshot());
        let cache = ResultCache::new(1 << 20, 0.0);
        let pool = super::super::pool::QueryPool::with_retained_capacity(1024, 4096).unwrap();
        cache.bind_pool(&pool);
        let key = || CacheKey {
            key: "exact".into(),
            anon: Vec::new(),
            stable: None,
        };
        let table = Table {
            vars: (0..16).map(|i| ctx.var(&format!("v{i}"))).collect(),
            cols: vec![vec![]; 16],
            len: 0,
            sorted: vec![],
        };
        let busy = pool.retained_parent().reserve(4096).unwrap();
        cache.put(key(), &table, &ctx);
        assert!(cache.get(&key(), &ctx).unwrap().is_none());
        drop(busy);
        cache.put(key(), &table, &ctx);
        assert!(cache.get(&key(), &ctx).unwrap().is_some());
        assert!(pool.domain_stats().retained_reserved >= 16 * size_of::<Vec<Id>>() as u64);
        assert_eq!(cache.bytes(), pool.domain_stats().retained_reserved);
        assert_eq!(cache.store.usage()[&cache.ns].bytes, cache.bytes());
        let small = ResultCache::new(4096, 0.0);
        small.put(key(), &table, &ctx);
        assert_eq!(small.entries(), 0, "metadata alone exceeds the entry limit");
        cache.clear();
        assert_eq!(pool.domain_stats().retained_reserved, 0);
    }

    #[test]
    fn public_get_and_put_answer_the_exact_key() {
        let store = crate::store::Store::in_memory(Default::default());
        let ctx = Ctx::new(store.snapshot());
        let cache = ResultCache::new(1 << 20, 0.0);
        let key = || CacheKey {
            key: "g0|c0|exact".to_string(),
            anon: Vec::new(),
            stable: Some(Stable { prefix: 6 }),
        };
        assert!(cache.get(&key(), &ctx).unwrap().is_none());
        let x = ctx.var("x");
        let table = Table {
            vars: vec![x],
            cols: vec![vec![Id(7), Id(9)]],
            len: 2,
            sorted: vec![x],
        };
        cache.put(key(), &table, &ctx);
        let got = cache.get(&key(), &ctx).unwrap().expect("cached");
        assert_eq!(got.cols, table.cols);
        assert_eq!(got.vars, table.vars);
        assert_eq!(cache.hits(), 1);
        assert_eq!(cache.misses(), 1);
        // without a plan the entry is noted for no reuse, so it holds no pin
        assert!(cache.anchors.lock().map.is_empty());
    }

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
                _lease: None,
                vars: vec!["x".into()],
                sorted: vec![],
                cols: vec![vec![Id(0); rows]],
                weight: store.max_entry_bytes,
                len: rows,
                reuse: None,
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
