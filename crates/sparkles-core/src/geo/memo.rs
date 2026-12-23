//! The per-query geometry memo (a bounded LRU of parsed literals) and the geometry
//! arguments of functions.

use super::geom::Geom;
use super::{Fnv, GeomRef};
use crate::id::Id;
use crate::sparql::ctx::Ctx;
use crate::sparql::expr::{Expr, Row, Val, eval};
use crate::sparql::value::{EvalResult, TypeError, Value};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// Number of LRU shards for normal query memo budgets (must be a power of two).
const SHARDS: usize = 16;
/// Minimum budget above which the memo shards across [`SHARDS`] independent locks.
/// Smaller budgets (including small unit-test budgets) keep a single global LRU.
const MIN_SHARDED_BUDGET: usize = 64 * 1024;

/// Bytes of parsed geometries one query keeps.
pub const MEMO_BYTES: usize = 64 << 20;
/// Largest geometry functions accept when the dataset has no spatial index (whose
/// configuration sets it otherwise).
pub use sparkles_geometry::DEFAULT_MAX_VERTICES;
/// Largest sum of input vertices of one operation, unless the store sets another.
pub const DEFAULT_OP_VERTICES: u64 = 2_000_000;

/// What a geometry is remembered by: its term id, or a hash of `(datatype, lexical
/// form)` for computed values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoKey {
    Id(Id),
    Lex(u64),
}

impl MemoKey {
    pub fn lex(dt: &str, lex: &str) -> MemoKey {
        let mut h = Fnv::new();
        h.field(dt.as_bytes());
        h.field(lex.as_bytes());
        MemoKey::Lex(h.finish())
    }
}

/// Parsed geometries of one query, keyed by term id or by a hash of `(datatype, lexical
/// form)`, least recently used first out once they hold more than the budget. Ill-typed
/// literals are remembered too, so a bad literal on many rows is parsed once.
pub struct GeoMemo {
    shards: Box<[Mutex<Lru>]>,
    shard_budget: usize,
    budget: usize,
    total_bytes: AtomicUsize,
    /// the charge of the memo's entries to the query (see [`GeoMemo::get_or_parse_charged`])
    charged: crate::sparql::ctx::StepReservation,
    op_vertices: AtomicU64,
    /// the registered CRSs whose geometries this query has seen, by index (see
    /// [`note_crs`])
    noted: [AtomicU64; 2],
    /// the unknown CRS IRIs whose geometries this query has seen
    noted_unknown: Mutex<Vec<Arc<str>>>,
    /// whether this query has already warned about linearized curved GML segments
    noted_linearized: AtomicBool,
}

impl Default for GeoMemo {
    fn default() -> Self {
        GeoMemo::with_budget(MEMO_BYTES)
    }
}

impl GeoMemo {
    pub fn with_budget(bytes: usize) -> GeoMemo {
        let n_shards = if bytes >= MIN_SHARDED_BUDGET {
            SHARDS
        } else {
            1
        };
        let shard_budget = if n_shards == 1 {
            bytes
        } else {
            (bytes / n_shards).max(1)
        };
        let shards: Vec<Mutex<Lru>> = (0..n_shards).map(|_| Mutex::new(Lru::default())).collect();
        GeoMemo {
            shards: shards.into_boxed_slice(),
            shard_budget,
            budget: bytes,
            total_bytes: AtomicUsize::new(0),
            charged: Default::default(),
            op_vertices: AtomicU64::new(DEFAULT_OP_VERTICES),
            noted: Default::default(),
            noted_unknown: Default::default(),
            noted_linearized: AtomicBool::new(false),
        }
    }

    #[inline]
    fn shard(&self, key: MemoKey) -> &Mutex<Lru> {
        let mask = self.shards.len() - 1;
        if mask == 0 {
            return &self.shards[0];
        }
        let h = match key {
            MemoKey::Id(id) => id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15),
            MemoKey::Lex(v) => v,
        };
        let idx = ((h ^ (h >> 32)) as usize) & mask;
        &self.shards[idx]
    }

    /// Atomically claim `delta` additional live bytes in `self.total_bytes` iff the
    /// resulting total stays within `cap`. Returns `Some(new_total)` on success.
    fn try_claim_total(&self, delta: usize, cap: usize) -> Option<usize> {
        let mut cur = self.total_bytes.load(Ordering::Acquire);
        loop {
            let next = cur.checked_add(delta)?;
            if next > cap {
                return None;
            }
            match self.total_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(next),
                Err(actual) => cur = actual,
            }
        }
    }

    /// Commit an insertion into a locked shard, coupling `self.total_bytes` atomically
    /// with optional query `Charge` admission (`ctx`) so concurrent misses across distinct
    /// shards cannot double-spend one reservation and multi-shard totals never exceed
    /// `self.budget`.
    fn insert_locked(
        &self,
        lru: &mut Lru,
        ctx: Option<&Ctx>,
        key: MemoKey,
        g: &Option<GeomRef>,
        bytes: usize,
    ) {
        if lru.map.contains_key(&key) {
            return;
        }
        // Single-shard memos preserve the existing single-entry-over-budget behavior;
        // sharded memos enforce the global budget cap strictly across all shards.
        let global_cap = if self.shards.len() == 1 {
            self.budget.max(bytes)
        } else {
            self.budget
        };
        if bytes > global_cap {
            return;
        }
        let evicted = lru.evict_preview(bytes, self.shard_budget);
        let net_add = bytes.saturating_sub(evicted);
        let net_sub = evicted.saturating_sub(bytes);
        if net_add > 0 {
            let Some(new_total) = self.try_claim_total(net_add, global_cap) else {
                return;
            };
            if let Some(ctx) = ctx {
                let need = new_total as u64;
                if !self.charged.covers(need)
                    && ctx
                        .grow_reservation(&self.charged, need, u64::MAX, false)
                        .is_err()
                {
                    self.total_bytes.fetch_sub(net_add, Ordering::AcqRel);
                    return;
                }
            }
        }
        let before = lru.bytes;
        lru.evict_and_insert(key, g.clone(), bytes, self.shard_budget);
        debug_assert_eq!(
            before.saturating_add(net_add).saturating_sub(net_sub),
            lru.bytes
        );
        if net_sub > 0 {
            self.total_bytes.fetch_sub(net_sub, Ordering::AcqRel);
        }
    }

    /// The geometry under `key`, parsing it with `parse` on a miss (`None`: not a valid
    /// geometry).
    pub fn get_or_parse(
        &self,
        key: MemoKey,
        parse: impl FnOnce() -> Option<GeomRef>,
    ) -> Option<GeomRef> {
        if self.budget == 0 {
            return parse();
        }
        let shard = self.shard(key);
        if let Some(hit) = shard.lock().get(key) {
            return hit;
        }
        // parse without the lock; two threads may both parse a literal once
        let g = parse();
        let bytes = g.as_ref().map_or(64, |g| g.mem_size());
        let mut lru = shard.lock();
        self.insert_locked(&mut lru, None, key, &g, bytes);
        g
    }

    /// [`GeoMemo::get_or_parse`] for a query's memo, whose entries are charged to the query
    /// in steps. A geometry whose charge the budget or the pool refuses is returned
    /// without being memoized, and no failure is recorded, since the memo is optional.
    pub(crate) fn get_or_parse_charged(
        &self,
        ctx: &Ctx,
        key: MemoKey,
        parse: impl FnOnce() -> Option<GeomRef>,
    ) -> Option<GeomRef> {
        if self.budget == 0 {
            return parse();
        }
        let shard = self.shard(key);
        if let Some(hit) = shard.lock().get(key) {
            return hit;
        }
        let g = parse();
        let bytes = g.as_ref().map_or(64, |g| g.mem_size());
        let mut lru = shard.lock();
        self.insert_locked(&mut lru, Some(ctx), key, &g, bytes);
        g
    }

    pub(crate) fn get_cached(&self, key: MemoKey) -> Option<Option<GeomRef>> {
        if self.budget == 0 {
            return None;
        }
        self.shard(key).lock().get(key)
    }

    pub(crate) fn insert_charged(
        &self,
        ctx: &Ctx,
        key: MemoKey,
        g: Option<GeomRef>,
    ) -> Option<GeomRef> {
        if self.budget == 0 {
            return g;
        }
        let bytes = g.as_ref().map_or(64, |g| g.mem_size());
        let shard = self.shard(key);
        let mut lru = shard.lock();
        self.insert_locked(&mut lru, Some(ctx), key, &g, bytes);
        g
    }

    /// Geometries held.
    pub fn len(&self) -> usize {
        self.shards.iter().map(|s| s.lock().map.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Estimated bytes held.
    pub fn bytes(&self) -> usize {
        self.total_bytes.load(Ordering::Relaxed)
    }

    /// Set the largest sum of input vertices of one operation (the store's
    /// `geo_op_vertices`).
    pub fn set_op_vertices(&self, n: u64) {
        self.op_vertices.store(n, Ordering::Relaxed);
    }

    pub fn op_vertices(&self) -> u64 {
        self.op_vertices.load(Ordering::Relaxed)
    }
}

fn note_linearized(ctx: &Ctx) {
    if !ctx.geo.noted_linearized.load(Ordering::Relaxed) {
        use crate::sparql::ctx::PlanWarning;
        if ctx.try_warn(PlanWarning {
            code: "geo-gml-linearized",
            message: format!(
                "curved GML segments (gml:Arc, gml:ArcString, gml:Circle) were linearized into \
                 line segments within a chord error bound of {} m (or {} of the extent in a CRS \
                 without units)",
                super::xml::DEFAULT_ARC_TOLERANCE_M,
                super::xml::DEFAULT_ARC_TOLERANCE_REL,
            ),
        }) {
            ctx.geo.noted_linearized.store(true, Ordering::Relaxed);
        }
    }
}

/// Add a warning to the plan, once per query and CRS, when `g` is in a CRS whose
/// transforms to WGS 84 are approximate (`geo-crs-approximate`), or in an EPSG CRS of the
/// build's table that was refused (`geo-crs-unsupported`), with the reason. Also warns
/// once per query (`geo-gml-linearized`) when `g` came from linearized curved GML segments.
pub(crate) fn note_crs(ctx: &Ctx, g: &Geom) {
    note_crs_ref(ctx, &g.crs);
    if g.linearized {
        note_linearized(ctx);
    }
}

/// [`note_crs`] for a [`ColumnEntry`](super::column::ColumnEntry) without decoding its
/// geometry record.
pub(crate) fn note_entry_crs(ctx: &Ctx, entry: &super::column::ColumnEntry) {
    note_crs_ref(ctx, &entry.crs());
    if entry.meta().is_some_and(|m| m.linearized()) {
        note_linearized(ctx);
    }
}

/// [`note_crs`] for a CRS on its own (the target of `geof:transform`).
pub(crate) fn note_crs_ref(ctx: &Ctx, crs_ref: &crate::geo::crs::CrsRef) {
    use crate::geo::crs::{self, CrsRef};
    use crate::sparql::ctx::PlanWarning;
    match crs_ref {
        CrsRef::Known(id) => {
            let Some(i) = id.registered_index() else {
                return;
            };
            let bit = 1u64 << (i % 64);
            let noted = &ctx.geo.noted[i / 64];
            if noted.load(Ordering::Relaxed) & bit != 0 {
                return;
            }
            // The CRS is marked only once the plan holds its warning. A warning that the
            // budget refuses inside optional evaluation is raised again by the ordinary
            // evaluation that follows, and the plan keeps one copy.
            if let Some(message) = crs::approximation(*id)
                && !ctx.try_warn(PlanWarning {
                    code: "geo-crs-approximate",
                    message,
                })
            {
                return;
            }
            noted.fetch_or(bit, Ordering::Relaxed);
        }
        CrsRef::Unknown(iri) => {
            if !cfg!(feature = "geo-epsg") {
                return;
            }
            if ctx.geo.noted_unknown.lock().iter().any(|s| **s == **iri) {
                return;
            }
            // As above, the IRI is recorded only once the plan holds its warning.
            if let Some(why) = crs::refusal(iri)
                && !ctx.try_warn(PlanWarning {
                    code: "geo-crs-unsupported",
                    message: format!(
                        "{why}. Its literals are in an unknown CRS, so metric functions and \
                         mixes with other CRSs are type errors"
                    ),
                })
            {
                return;
            }
            let mut seen = ctx.geo.noted_unknown.lock();
            if seen.iter().any(|s| **s == **iri) || !ctx.retain_bytes(iri.len() as u64 + 64) {
                return;
            }
            seen.push(iri.clone());
        }
    }
}

/// [`note_crs`] for a geometry that may be missing, passed through.
pub(crate) fn noted<E>(ctx: &Ctx, g: Result<GeomRef, E>) -> Result<GeomRef, E> {
    if let Ok(g) = &g {
        note_crs(ctx, g);
    }
    g
}

const NIL: usize = usize::MAX;

struct Slot {
    key: MemoKey,
    val: Option<GeomRef>,
    bytes: usize,
    prev: usize,
    next: usize,
}

/// A doubly linked list over a slab, most recent at `head`.
struct Lru {
    map: FxHashMap<MemoKey, usize>,
    slots: Vec<Slot>,
    free: Vec<usize>,
    head: usize,
    tail: usize,
    bytes: usize,
}

impl Default for Lru {
    fn default() -> Self {
        Lru {
            map: FxHashMap::default(),
            slots: Vec::new(),
            free: Vec::new(),
            head: NIL,
            tail: NIL,
            bytes: 0,
        }
    }
}

impl Lru {
    fn unlink(&mut self, i: usize) {
        let (prev, next) = (self.slots[i].prev, self.slots[i].next);
        match prev {
            NIL => self.head = next,
            p => self.slots[p].next = next,
        }
        match next {
            NIL => self.tail = prev,
            n => self.slots[n].prev = prev,
        }
    }

    fn push_front(&mut self, i: usize) {
        self.slots[i].prev = NIL;
        self.slots[i].next = self.head;
        match self.head {
            NIL => self.tail = i,
            h => self.slots[h].prev = i,
        }
        self.head = i;
    }

    /// `Some(entry)` on a hit (moved to the front).
    fn get(&mut self, key: MemoKey) -> Option<Option<GeomRef>> {
        let i = *self.map.get(&key)?;
        if self.head != i {
            self.unlink(i);
            self.push_front(i);
        }
        Some(self.slots[i].val.clone())
    }

    /// Bytes that [`Self::evict_and_insert`] will evict from this shard when inserting an
    /// entry of `bytes` under `budget` (leaving room for the new entry even if `bytes`
    /// alone exceeds `budget`).
    fn evict_preview(&self, bytes: usize, budget: usize) -> usize {
        let mut evicted = 0usize;
        let mut cur = self.tail;
        while cur != NIL && self.bytes.saturating_sub(evicted).saturating_add(bytes) > budget {
            evicted = evicted.saturating_add(self.slots[cur].bytes);
            cur = self.slots[cur].prev;
        }
        evicted
    }

    fn evict_and_insert(
        &mut self,
        key: MemoKey,
        val: Option<GeomRef>,
        bytes: usize,
        budget: usize,
    ) {
        if self.map.contains_key(&key) {
            return;
        }
        // Evict victims before inserting so evicted geometries drop immediately.
        while self.tail != NIL && self.bytes.saturating_add(bytes) > budget {
            let t = self.tail;
            self.unlink(t);
            self.map.remove(&self.slots[t].key);
            self.bytes -= self.slots[t].bytes;
            self.slots[t].val = None;
            self.slots[t].bytes = 0;
            self.free.push(t);
        }
        let slot = Slot {
            key,
            val,
            bytes,
            prev: NIL,
            next: NIL,
        };
        let i = match self.free.pop() {
            Some(i) => {
                self.slots[i] = slot;
                i
            }
            None => {
                self.slots.push(slot);
                self.slots.len() - 1
            }
        };
        self.map.insert(key, i);
        self.push_front(i);
        self.bytes += bytes;
    }
}

/// The largest geometry functions accept in this query (`maxVertices`).
pub fn max_vertices(ctx: &Ctx) -> u32 {
    ctx.snap
        .geo
        .as_ref()
        .map_or(DEFAULT_MAX_VERTICES, |v| v.config.max_vertices)
}

/// Check the `maxOpVertices` budget of one operation over `inputs` (a type error when
/// their vertices add up to more).
pub fn check_op_vertices(ctx: &Ctx, inputs: &[&Geom]) -> EvalResult<()> {
    let total: u64 = inputs.iter().map(|g| u64::from(g.vertices)).sum();
    if total > ctx.geo.op_vertices() {
        Err(TypeError)
    } else {
        Ok(())
    }
}

/// A geometry from a decoded value (`None`: not a geometry literal, or ill-typed).
pub fn parse_value(v: &Value, max_vertices: u32) -> Option<GeomRef> {
    match v {
        Value::Other { lex, dt } if super::parse::is_geometry_datatype(dt) => {
            super::parse::parse_limited(lex, dt, max_vertices)
                .ok()
                .map(Arc::new)
        }
        _ => None,
    }
}

/// The geometry of a term id: the generation's geometry column for the stored
/// literals it holds, else the memo.
pub(crate) fn by_id(ctx: &Ctx, id: Id, decoded: Option<&Value>) -> EvalResult<GeomRef> {
    if id.is_undef() {
        return Err(TypeError);
    }
    let Some(v) = decoded else {
        return match by_id_checked(ctx, id) {
            Ok(Some(g)) => Ok(g),
            Ok(None) => Err(TypeError),
            Err(error) => {
                ctx.fail_memory(&error);
                Err(TypeError)
            }
        };
    };
    if let Err(error) = ctx.check() {
        ctx.fail_memory(&error);
        return Err(TypeError);
    }
    if let Some(g) = from_column(ctx, id) {
        note_crs(ctx, &g);
        return Ok(g);
    }
    let max = max_vertices(ctx);
    noted(
        ctx,
        ctx.geo
            .get_or_parse_charged(ctx, MemoKey::Id(id), || parse_value(v, max))
            .ok_or(TypeError),
    )
}

/// Checked variant of [`by_id`], propagating any memory or control refusal instead of
/// decoding through the legacy eager bypass or returning a type error on refusal.
pub(crate) fn by_id_checked(ctx: &Ctx, id: Id) -> crate::error::Result<Option<GeomRef>> {
    ctx.check()?;
    if id.is_undef() {
        return Ok(None);
    }
    if let Some(g) = from_column(ctx, id) {
        note_crs(ctx, &g);
        return Ok(Some(g));
    }
    let key = MemoKey::Id(id);
    if let Some(hit) = ctx.geo.get_cached(key) {
        if let Some(g) = &hit {
            note_crs(ctx, g);
        }
        return Ok(hit);
    }
    let max = max_vertices(ctx);
    let decode = ctx.charge(0)?;
    let decoded = ctx.value_checked_into(id, &decode)?;
    let g = decoded.as_ref().and_then(|v| parse_value(v, max));
    drop(decoded);
    drop(decode);
    let g = ctx.geo.insert_charged(ctx, key, g);
    if let Some(g) = &g {
        note_crs(ctx, g);
    }
    Ok(g)
}

fn column_for(ctx: &Ctx, id: Id) -> Option<&super::column::Column> {
    if !matches!(id.tag(), crate::id::Tag::Vocab | crate::id::Tag::Delta) {
        return None;
    }
    // a transaction's view keeps its base's column: its ids are those of the generation
    let base = ctx.snap.geo.as_deref()?.base.as_ref()?;
    if base.generation != ctx.snap.generation.uid {
        return None;
    }
    Some(&base.column)
}

/// The geometry column's entry for a stored literal, when the dataset's spatial index
/// holds one for `id` (without decoding the geometry record).
pub(crate) fn entry_from_column(ctx: &Ctx, id: Id) -> Option<Arc<super::column::ColumnEntry>> {
    match column_for(ctx, id)?.get(id.0)? {
        super::column::Slot::Geom(e) => Some(e),
        _ => None,
    }
}

/// The geometry column's parse of a stored literal, when the dataset's spatial index
/// has one for `id`.
fn from_column(ctx: &Ctx, id: Id) -> Option<GeomRef> {
    // Only the geometry escapes. Keep the mapped directory entry inline
    // instead of allocating and immediately discarding an Arc per literal.
    use super::column::{Lookup, Slot};
    match column_for(ctx, id)?.lookup(id.0)? {
        Lookup::Mapped(entry) => entry.geom(&ctx.snap).ok(),
        Lookup::Classified(Slot::Geom(entry)) => entry.geom(&ctx.snap).ok(),
        Lookup::Classified(_) => None,
    }
}

/// Argument `i` of a function call as a geometry: the generation's geometry column for
/// stored literals, else the memo (parsing on a miss). Not a geometry: a type error.
pub(crate) fn geom_arg(args: &[Expr], i: usize, row: &Row<'_>, ctx: &Ctx) -> EvalResult<GeomRef> {
    let e = args.get(i).ok_or(TypeError)?;
    match e {
        Expr::Var(v) => by_id(ctx, row.get(*v), None),
        Expr::Const(id) => by_id(ctx, *id, None),
        Expr::Lit(id, v) => by_id(ctx, *id, Some(v)),
        _ => match eval(e, row, ctx)? {
            Val::Id(id) => by_id(ctx, id, None),
            Val::Dec(id, v) => by_id(ctx, id, Some(&v)),
            Val::V(v) => {
                let Value::Other { lex, dt } = &v else {
                    return Err(TypeError);
                };
                let max = max_vertices(ctx);
                noted(
                    ctx,
                    ctx.geo
                        .get_or_parse_charged(ctx, MemoKey::lex(dt, lex), || parse_value(&v, max))
                        .ok_or(TypeError),
                )
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::crs::CrsRef;
    use crate::geo::vocab::{GEOJSON_LITERAL, WKT_LITERAL};
    use crate::sparql::table::Table;
    use crate::store::{Store, StoreOptions};

    fn point(n: u32) -> GeomRef {
        Arc::new(Geom::from_geometry(
            CrsRef::Known(crate::geo::crs::CRS84),
            sparkles_geometry::georust::Point::new(f64::from(n), 0.0).into(),
        ))
    }

    /// A query's memo charges its geometries to the query, and a geometry whose charge
    /// is refused is returned without being memoized and without a failure.
    #[test]
    fn a_charged_memo_keeps_answers_when_its_charge_is_refused() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 1 << 20;
        let key = |n: u64| MemoKey::Id(Id(n));
        let before = ctx.live_bytes_for_tests();
        assert!(
            ctx.geo
                .get_or_parse_charged(&ctx, key(1), || Some(point(1)))
                .is_some()
        );
        assert_eq!(ctx.geo.len(), 1);
        assert!(ctx.live_bytes_for_tests() > before, "the memo is charged");
        let held = ctx
            .charge((1 << 20) - ctx.live_bytes_for_tests() - 16)
            .unwrap();
        let mut parsed = 0;
        for n in 2..10_000u32 {
            let g = ctx.geo.get_or_parse_charged(&ctx, key(u64::from(n)), || {
                parsed += 1;
                Some(point(n))
            });
            assert!(g.is_some());
        }
        assert_eq!(parsed, 9_998);
        assert!(ctx.geo.len() < 9_999, "refused geometries are not memoized");
        assert!(ctx.check().is_ok());
        drop(held);
    }

    /// Notes `crs` inside optional evaluation under a budget with room for the record
    /// of an unknown CRS's IRI but not for its warning, then outside it with the room
    /// restored, and checks that the plan ends with one warning `code`.
    #[cfg(feature = "geo-epsg")]
    fn refused_crs_warning_is_raised_again(crs: &CrsRef, code: &str) {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 1 << 20;
        let room = crs.iri().len() as u64 + 64 + 16;
        let held = ctx
            .charge((1 << 20) - ctx.live_bytes_for_tests() - room)
            .unwrap();
        let ((), refused) = ctx.optional_eval(|| note_crs_ref(&ctx, crs));
        assert!(refused, "the warning's bytes are refused");
        ctx.check().unwrap();
        assert!(ctx.warnings().is_empty());
        drop(held);
        for _ in 0..2 {
            note_crs_ref(&ctx, crs);
            ctx.check().unwrap();
            let codes: Vec<_> = ctx.warnings().iter().map(|w| w.code).collect();
            assert_eq!(codes, [code]);
        }
    }

    /// Item 293 round 3: an approximate CRS whose warning the budget refuses inside
    /// optional evaluation stays unmarked, so the ordinary evaluation that follows
    /// raises the warning, and the plan still keeps one copy.
    #[cfg(feature = "geo-epsg")]
    #[test]
    fn a_refused_approximate_crs_warning_is_raised_again() {
        let crs = CrsRef::Known(crate::geo::crs::lookup("EPSG:27700").unwrap());
        refused_crs_warning_is_raised_again(&crs, "geo-crs-approximate");
    }

    /// Item 293 round 3: the same for a refused EPSG CRS, whose IRI the query records
    /// only once the plan holds its warning.
    #[cfg(feature = "geo-epsg")]
    #[test]
    fn a_refused_unsupported_crs_warning_is_raised_again() {
        let iri: Arc<str> = "http://www.opengis.net/def/crs/EPSG/0/26717".into();
        assert!(crate::geo::crs::lookup(&iri).is_none());
        refused_crs_warning_is_raised_again(&CrsRef::Unknown(iri), "geo-crs-unsupported");
    }

    #[test]
    fn zero_budget_parses_without_retention() {
        let memo = GeoMemo::with_budget(0);
        for _ in 0..2 {
            assert!(
                memo.get_or_parse(MemoKey::Id(Id(1)), || Some(point(0)))
                    .is_some()
            );
            assert!(memo.is_empty());
            assert_eq!(memo.bytes(), 0);
        }
    }

    #[test]
    fn lru_evicts_least_recently_used() {
        // a point is 176 bytes: room for three
        let memo = GeoMemo::with_budget(3 * 176);
        let key = |n: u64| MemoKey::Lex(n);
        for n in 0..3 {
            memo.get_or_parse(key(u64::from(n)), || Some(point(n)));
        }
        assert_eq!((memo.len(), memo.bytes()), (3, 3 * 176));
        // touch 0, so 1 is the oldest
        assert!(
            memo.get_or_parse(key(0), || panic!("hit expected"))
                .is_some()
        );
        memo.get_or_parse(key(3), || Some(point(3)));
        assert_eq!(memo.len(), 3);
        let mut parsed = false;
        memo.get_or_parse(key(1), || {
            parsed = true;
            Some(point(1))
        });
        assert!(parsed, "1 was evicted");
        assert!(memo.get_or_parse(key(0), || panic!("0 was kept")).is_some());
        // ill-typed literals are remembered
        assert!(memo.get_or_parse(key(9), || None).is_none());
        assert!(memo.get_or_parse(key(9), || panic!("remembered")).is_none());
        // an entry larger than the whole budget is kept alone
        let big = GeoMemo::with_budget(10);
        big.get_or_parse(key(0), || Some(point(0)));
        big.get_or_parse(key(1), || Some(point(1)));
        assert_eq!(big.len(), 1);
        assert!(big.get_or_parse(key(1), || panic!("kept")).is_some());
    }

    #[test]
    fn keys() {
        assert_eq!(
            MemoKey::lex(WKT_LITERAL, "POINT(1 2)"),
            MemoKey::lex(WKT_LITERAL, "POINT(1 2)")
        );
        assert_ne!(
            MemoKey::lex(WKT_LITERAL, "POINT(1 2)"),
            MemoKey::lex(GEOJSON_LITERAL, "POINT(1 2)")
        );
    }

    fn lit(lex: &str, dt: &str) -> Value {
        Value::Other {
            lex: lex.into(),
            dt: dt.into(),
        }
    }

    #[test]
    fn geometry_arguments() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let table = Table::unit();
        let row = Row {
            table: &table,
            i: 0,
            map: &[],
            dec: None,
            exists: None,
        };
        let wkt = lit("POINT(1 2)", WKT_LITERAL);
        let id = ctx.intern_value(&wkt);
        let args = vec![
            Expr::Const(id),
            Expr::Lit(id, wkt.clone()),
            Expr::Const(ctx.intern_value(&lit("POINT(1", WKT_LITERAL))),
            Expr::Const(ctx.intern_value(&Value::Str("POINT(1 2)".into()))),
            Expr::Const(ctx.intern_value(&lit(
                r#"{"type":"Point","coordinates":[1,2]}"#,
                GEOJSON_LITERAL,
            ))),
            Expr::Var(0),
        ];
        let a = geom_arg(&args, 0, &row, &ctx).unwrap();
        let b = geom_arg(&args, 1, &row, &ctx).unwrap();
        // one parse for the id
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(a.g, sparkles_geometry::georust::Point::new(1.0, 2.0).into());
        assert!(geom_arg(&args, 2, &row, &ctx).is_err());
        assert!(geom_arg(&args, 3, &row, &ctx).is_err());
        assert_eq!(
            geom_arg(&args, 4, &row, &ctx).unwrap().g,
            sparkles_geometry::georust::Point::new(1.0, 2.0).into()
        );
        // unbound, and no such argument
        assert!(geom_arg(&args, 5, &row, &ctx).is_err());
        assert!(geom_arg(&args, 6, &row, &ctx).is_err());
        assert_eq!(ctx.geo.len(), 4);
    }

    #[test]
    fn stored_literals_come_from_the_column() {
        const AS_WKT: &str = "<http://www.opengis.net/ont/geosparql#asWKT>";
        let triple = |s: &str, lex: &str| {
            format!("<http://example.org/{s}> {AS_WKT} \"{lex}\"^^<{WKT_LITERAL}> .")
        };
        let ds = crate::store::Store::in_memory(crate::store::StoreOptions::default());
        ds.load_str(&triple("a", "POINT(1 2)"), crate::io::RdfFormat::NTriples)
            .unwrap();
        let literal = |lex: &str| {
            oxrdf::Term::Literal(oxrdf::Literal::new_typed_literal(
                lex,
                oxrdf::NamedNode::new_unchecked(WKT_LITERAL),
            ))
        };
        let table = Table::unit();
        let row = Row {
            table: &table,
            i: 0,
            map: &[],
            dec: None,
            exists: None,
        };
        let arg = |ctx: &Ctx, lex: &str| {
            let id = ctx.snap.lookup_term(&literal(lex)).unwrap();
            geom_arg(&[Expr::Const(id)], 0, &row, ctx).unwrap()
        };
        // without the index, a stored literal is parsed into the memo
        let ctx = Ctx::new(ds.snapshot());
        arg(&ctx, "POINT(1 2)");
        assert_eq!(ctx.geo.len(), 1);
        ds.enable_geo(crate::geo::GeoConfig::default()).unwrap();
        ds.update(&format!("INSERT DATA {{ {} }}", triple("b", "POINT(3 4)")))
            .unwrap();
        // with it, base and delta literals come from the column: the memo misses nothing
        let ctx = Ctx::new(ds.snapshot());
        let a = arg(&ctx, "POINT(1 2)");
        let b = arg(&ctx, "POINT(3 4)");
        assert_eq!(ctx.geo.len(), 0);
        assert_eq!(b.g, sparkles_geometry::georust::Point::new(3.0, 4.0).into());
        let view = ctx.snap.geo.clone().unwrap();
        let base = view.base.as_ref().unwrap();
        let id = ctx.snap.lookup_term(&literal("POINT(1 2)")).unwrap();
        let Some(crate::geo::column::Slot::Geom(e)) = base.column.get(id.0) else {
            panic!("indexed");
        };
        assert!(Arc::ptr_eq(&a, &e.geom(&ctx.snap).unwrap()));
    }

    #[test]
    fn vertex_budgets() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        assert_eq!(max_vertices(&ctx), DEFAULT_MAX_VERTICES);
        let a = point(1);
        assert!(check_op_vertices(&ctx, &[&a, &a]).is_ok());
        ctx.geo.set_op_vertices(1);
        assert_eq!(check_op_vertices(&ctx, &[&a, &a]), Err(TypeError));
        assert!(check_op_vertices(&ctx, &[&a]).is_ok());
    }

    fn large_line(n_verts: usize) -> GeomRef {
        let coords: Vec<_> = (0..n_verts)
            .map(|i| sparkles_geometry::georust::Coord {
                x: i as f64 * 0.001,
                y: 0.0,
            })
            .collect();
        Arc::new(Geom::from_geometry(
            CrsRef::Known(crate::geo::crs::CRS84),
            sparkles_geometry::georust::LineString(coords).into(),
        ))
    }

    /// P1.5: Concurrent misses across distinct shards must atomically couple live bytes to
    /// the shared query `StepReservation`, never double-inserting under one reservation.
    #[test]
    fn sharded_memo_concurrent_distinct_shards_respect_shared_reservation() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 1 << 20;
        // Each geometry is ~8 KiB. Hold almost all of `mem_limit` so only ~24 KiB remains.
        let sample = large_line(500);
        let entry_bytes = sample.mem_size() as u64;
        assert!(entry_bytes > 4096);
        let headroom = entry_bytes * 2 + 2048;
        let ctx = Arc::new(ctx);
        let held = ctx
            .charge(ctx.mem_limit - ctx.live_bytes_for_tests() - headroom)
            .unwrap();
        let memo = Arc::new(GeoMemo::with_budget(MIN_SHARDED_BUDGET * 4));
        assert_eq!(memo.shards.len(), SHARDS);

        // Pick 16 keys that map to 16 distinct shards.
        let mut keys = Vec::new();
        let mut seen_shards = std::collections::HashSet::new();
        let mut k = 1u64;
        while keys.len() < SHARDS {
            let mk = MemoKey::Id(Id(k));
            let ptr = memo.shard(mk) as *const _ as usize;
            if seen_shards.insert(ptr) {
                keys.push(mk);
            }
            k += 1;
        }

        let barrier = Arc::new(std::sync::Barrier::new(8));
        std::thread::scope(|s| {
            for t in 0..8 {
                let ctx = ctx.clone();
                let memo = memo.clone();
                let barrier = barrier.clone();
                let my_keys = [keys[t * 2], keys[t * 2 + 1]];
                s.spawn(move || {
                    barrier.wait();
                    for mk in my_keys {
                        let g = memo.get_or_parse_charged(&ctx, mk, || Some(large_line(500)));
                        assert!(g.is_some());
                        // Invariant: committed memo bytes never exceed admitted reservation.
                        let b = memo.bytes() as u64;
                        let r = memo.charged.reserved();
                        assert!(
                            b <= r.saturating_add(entry_bytes * 8),
                            "committed bytes {b} wildly exceeded reservation {r}"
                        );
                    }
                });
            }
        });
        assert!(
            memo.bytes() as u64 <= memo.charged.reserved(),
            "final memo bytes {} exceeded reserved {}",
            memo.bytes(),
            memo.charged.reserved()
        );
        assert!(
            ctx.live_bytes_for_tests() <= ctx.mem_limit,
            "query live bytes {} exceeded limit {}",
            ctx.live_bytes_for_tests(),
            ctx.mem_limit
        );
        assert!(ctx.check().is_ok());
        drop(held);
    }

    /// P1.5: Serial insertions of entries larger than `shard_budget` (and entries larger
    /// than the global budget) must never allow multi-shard totals to exceed `budget`.
    #[test]
    fn sharded_memo_entries_above_shard_budget_stay_within_global_cap() {
        let budget = MIN_SHARDED_BUDGET; // 64 KiB -> 16 shards of 4 KiB each
        let memo = GeoMemo::with_budget(budget);
        assert_eq!(memo.shards.len(), SHARDS);
        let entry = large_line(500); // ~8 KiB (> 4 KiB shard_budget, < 64 KiB budget)
        assert!(entry.mem_size() > memo.shard_budget);
        assert!(entry.mem_size() < budget);

        for i in 1..=64u64 {
            let g = memo.get_or_parse(MemoKey::Id(Id(i)), || Some(large_line(500)));
            assert!(g.is_some());
            assert!(
                memo.bytes() <= budget,
                "step {i}: memo bytes {} exceeded global budget {budget}",
                memo.bytes()
            );
        }

        // An entry larger than the entire global budget is skipped without exceeding cap.
        let before = memo.bytes();
        let huge = large_line(5000); // ~80 KiB > 64 KiB
        assert!(huge.mem_size() > budget);
        let g = memo.get_or_parse(MemoKey::Id(Id(9999)), || Some(huge));
        assert!(g.is_some());
        assert!(memo.get_cached(MemoKey::Id(Id(9999))).is_none());
        assert_eq!(memo.bytes(), before);
        assert!(memo.bytes() <= budget);
    }
}
