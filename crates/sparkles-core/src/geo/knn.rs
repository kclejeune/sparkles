//! k-nearest-neighbour ordering: an indexed scan's rows in increasing lower bound of
//! their distance to a constant, in batches, each joined with the rest of the group
//! (the template plan), until `k` rows whose exact distance is below the next bound
//! exist. When the row's projected CRS can invalidate the bound, the search runs to
//! exhaustion. Rows whose distance is an error come first, as SPARQL orders them.
//!
//! The operator hands the top-k above it a superset of its first `k` rows: every row
//! whose key is an error (when the template keeps them), and every row of the batches
//! run. A row it did not produce has a distance of at least the bound the search stopped
//! at, which is above the `k`-th distance found, so the top-k's answer is the one it
//! would compute over the whole group (up to ties at the `k`-th distance).
//!
//! The exact distance of a row is the ordering key itself, evaluated on the template's
//! rows, so it is the value the top-k sorts by. The rows whose key is an error are those
//! whose literal has no distance to the constant: not a geometry, malformed, empty, in a
//! CRS without a transform to or from the constant's, or over the operation limit. They
//! are found by reading the scan's literals (without parsing what the index holds); a
//! `FILTER(BOUND(?d))` or a bound on the distance removes them, and the scan read with
//! them.

use super::GeomRef;
use super::column::{
    ColumnEntry, Slot, classify_controlled, round_out, wgs84_all_coords_in_bounds,
};
use super::config::DistanceModel;
use super::exec::{Counters, config, state};
use super::geom::Geom;
use super::index::wgs84_box_in_bounds;
use super::ops::{distance, in_crs};
use super::search::{self, Rechecked, SearchStats};
use super::tree::PackedTree;
use crate::error::{Error, Result};
use crate::id::{Id, Tag};
use crate::index::{G, O, S};
use crate::sparql::ctx::{Charge, Ctx};
use crate::sparql::cursor::collect_plan;
use crate::sparql::exec::PlanInfo;
use crate::sparql::expr::{Expr, Row, ebv, eval};
use crate::sparql::geojoin::{SpatialKnnJoinSpec, SpatialKnnSpec};
use crate::sparql::geopf::{ScanShape, number, scope_covers};
use crate::sparql::plan::{GraphFilter, Kind, Node, PathEnd, ScanSpec};
use crate::sparql::table::Materialized;
use crate::sparql::table::{Table, VarId};
use crate::sparql::value::{Value, order_cmp};
use crate::store::{AuxiliaryIndex, Chunk, Delta};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicU64, Ordering};

/// Template runs kept for EXPLAIN.
const RUNS_SHOWN: usize = 4;
/// Rows whose distance is an error handed to the template at once.
pub(crate) const ERROR_BATCH: usize = 4096;

pub(crate) fn batch_target(k: usize) -> usize {
    k.saturating_mul(2).max(64)
}

/// Both drivers reserve any heap growth before offering a distance.
/// Equal distances remain eligible for the template's remaining keys.
pub(crate) fn offer_nearest(best: &mut BinaryHeap<Key>, need: usize, distance: f64) {
    if best.len() < need {
        best.push(Key(distance));
    } else if best.peek().is_some_and(|m| distance < m.0) {
        best.pop();
        best.push(Key(distance));
    }
}

/// A distance ordered for the heap of the nearest keys (`total_cmp`).
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Key(pub(crate) f64);

impl Eq for Key {}
impl PartialOrd for Key {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Key {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&o.0)
    }
}

/// The heap is full only after discounting rows whose key is an error.
/// Keep ties at the boundary, including geodesic rounding uncertainty.
pub(crate) fn nearer_than_bound(
    best: &BinaryHeap<Key>,
    need: usize,
    bound: f64,
    metres_per_unit: f64,
) -> bool {
    best.len() >= need
        && bound > search::PRUNE_EPS_M
        && best
            .peek()
            .is_some_and(|m| m.0 < (bound - search::PRUNE_EPS_M) / metres_per_unit)
}

/// Runs of the template over batches of the scan's rows.
struct Runner<'ctx, 'plan> {
    ctx: &'ctx Ctx,
    spec: &'plan SpatialKnnSpec,
    template: &'plan Node,
    vars: &'plan [VarId],
    out: Materialized<'ctx>,
    runs: Vec<PlanInfo>,
    batches: u64,
    empty_batches: u64,
    /// rows whose key was evaluated
    keyed: u64,
}

impl Runner<'_, '_> {
    /// Run the template over the scan's rows `(s, o, g)`; returns the ordering key of
    /// each of its rows (`None`: an error).
    fn run(&mut self, rows: &[[Id; 3]]) -> Result<Vec<Option<f64>>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let mut t = self.template.clone();
        let mut leaf = &mut t;
        for &i in &self.spec.placeholder {
            leaf = leaf
                .children
                .get_mut(i)
                .ok_or_else(|| Error::invalid("nearest-neighbour template without its input"))?;
        }
        let spec = self.spec;
        let cols: Vec<usize> = leaf
            .vars
            .iter()
            .map(|v| {
                if Some(*v) == spec.subj_var {
                    0
                } else if *v == spec.geom_var {
                    1
                } else {
                    2
                }
            })
            .collect();
        let mut batch = Table::new(leaf.vars.clone());
        let mut row = vec![Id::UNDEF; cols.len()];
        for r in rows {
            for (x, &c) in row.iter_mut().zip(&cols) {
                *x = r[c];
            }
            batch.push_row(&row);
        }
        leaf.est = rows.len() as f64;
        leaf.kind = Kind::Values(batch);
        let (input, info) = collect_plan(self.ctx, &t)?;
        let res = input.as_table();
        self.batches += 1;
        self.empty_batches += u64::from(res.is_empty());
        if self.runs.len() < RUNS_SHOWN {
            self.runs.push(info);
        }
        let map = res.var_map(self.ctx.nvars());
        let mut keys = Vec::with_capacity(res.len());
        for i in 0..res.len() {
            if i.is_multiple_of(1024) {
                self.ctx.check()?;
            }
            let row = Row {
                table: res,
                i,
                map: &map,
                dec: None,
                exists: None,
            };
            let k = match eval(&spec.order, &row, self.ctx) {
                Ok(v) => match v.value(self.ctx) {
                    Ok(val) => number(&val),
                    Err(_) => {
                        if self.ctx.has_memory_failure() {
                            self.ctx.check()?;
                        }
                        None
                    }
                },
                Err(_) => {
                    if self.ctx.has_memory_failure() {
                        self.ctx.check()?;
                    }
                    None
                }
            };
            keys.push(k);
        }
        self.ctx.check()?;
        self.keyed += keys.len() as u64;
        let projected = input.project(self.ctx, self.vars)?;
        self.out.append_copy(self.ctx, &projected)?;
        Ok(keys)
    }
}

/// Execute a [`SpatialKnnSpec`] with its template plan; returns the rows (a superset of
/// the first `k` in the ordering), the counters and the template's runs for EXPLAIN.
pub fn spatial_knn(
    ctx: &Ctx,
    spec: &SpatialKnnSpec,
    template: &Node,
    vars: &[VarId],
) -> Result<(Table, Counters, Vec<PlanInfo>)> {
    // Explicitly raw low-level application API. The engine uses the protected
    // materialized entry and transfers its actual output credit into its result.
    let (output, counters, plans) = spatial_knn_materialized(ctx, spec, template, vars)?;
    Ok((output.into_application_table(), counters, plans))
}

pub(crate) fn spatial_knn_materialized<'ctx>(
    ctx: &'ctx Ctx,
    spec: &SpatialKnnSpec,
    template: &Node,
    vars: &[VarId],
) -> Result<(Materialized<'ctx>, Counters, Vec<PlanInfo>)> {
    ctx.snap.check_index_config(AuxiliaryIndex::Geo)?;
    let shape = ScanShape::of(&spec.scan)
        .ok_or_else(|| Error::invalid("nearest-neighbour search of an unexpected pattern"))?;
    let subj = match shape.subj {
        Some(PathEnd::Const(s)) => Some(s),
        _ => None,
    };
    let mut run = Runner {
        ctx,
        spec,
        template,
        vars,
        out: Materialized::empty_fast(ctx, vars, &[])?,
        runs: Vec::new(),
        batches: 0,
        empty_batches: 0,
        keyed: 0,
    };
    let mut st = SearchStats::default();
    // the rows whose key is an error come first
    let mut errors = 0usize;
    let mut error_rows = 0usize;
    // their literals (the search hands out some of them: they are not run twice)
    let mut taken: FxHashSet<Id> = FxHashSet::default();
    if spec.errors {
        let rows;
        (rows, taken) = rows_without_distance(
            ctx,
            spec,
            subj,
            #[cfg(test)]
            |_| {},
        )?;
        error_rows = rows.len();
        for chunk in rows.chunks(ERROR_BATCH) {
            errors += run.run(chunk)?.iter().filter(|k| k.is_none()).count();
        }
    }
    let need = spec.k.saturating_sub(errors);
    if need > 0 {
        let can_prune_top_k = spec.can_prune_top_k(ctx);
        let batch = batch_target(spec.k);
        let mut pending: Vec<[Id; 3]> = Vec::new();
        // the `need` smallest keys so far (the largest on top)
        let mut best: BinaryHeap<Key> = BinaryHeap::new();
        let take = |keys: Vec<Option<f64>>, best: &mut BinaryHeap<Key>| {
            for k in keys.into_iter().flatten() {
                offer_nearest(best, need, k);
            }
        };
        let graph = shape.graph_filter(&spec.scan);
        search::nearest_with_max(
            ctx,
            &[spec.pred],
            &spec.q,
            &graph,
            spec.scan.dedup,
            spec.max_metres,
            &mut st,
            &mut |hits, bound| {
                pending.extend(
                    hits.iter()
                        .filter(|h| subj.is_none_or(|s| s == h.s) && !taken.contains(&h.o))
                        .map(|h| [h.s, h.o, h.g]),
                );
                let beyond_max = search::exceeds_max_metres(bound, spec.max_metres);
                if pending.len() < batch && bound.is_finite() && !beyond_max {
                    return Ok(true);
                }
                let keys = run.run(&pending)?;
                pending.clear();
                if beyond_max {
                    return Ok(false);
                }
                if !can_prune_top_k {
                    return Ok(true);
                }
                take(keys, &mut best);
                // no row after this one is nearer than `bound` (allowing for geodesic vs
                // spherical tiny-angle rounding)
                let proven = nearer_than_bound(&best, need, bound, spec.metres_per_unit);
                Ok(!proven)
            },
        )?;
        if !pending.is_empty() {
            run.run(&pending)?;
        }
    }
    let mut c = Counters::new();
    c.insert("candidates".into(), st.candidates.into());
    c.insert("refined".into(), run.keyed.into());
    c.insert("matched".into(), (run.out.as_table().len() as u64).into());
    c.insert("treeNodesVisited".into(), st.nodes.into());
    c.insert("rechecked".into(), st.rechecked.into());
    c.insert("batches".into(), run.batches.into());
    c.insert("emptyBatches".into(), run.empty_batches.into());
    c.insert("errorRows".into(), (error_rows as u64).into());
    c.insert("index".into(), state(ctx).to_string().into());
    c.insert("fallback".into(), st.fallback.into());
    Ok((run.out, c, run.runs))
}

/// The scan's rows `(s, o, g)` whose literal has no distance to the constant, in scan
/// order (what the nearest-first search never hands out, and what it hands out but
/// cannot be measured), and those literals.
pub(crate) fn rows_without_distance(
    ctx: &Ctx,
    spec: &SpatialKnnSpec,
    subj: Option<Id>,
    #[cfg(test)] observe: impl Fn(&Geom),
) -> Result<(Vec<[Id; 3]>, FxHashSet<Id>)> {
    let mut held = ctx.retained_charge(0)?;
    rows_without_distance_inner(
        ctx,
        spec,
        subj,
        &mut |bytes| {
            if let Some(h) = &mut held {
                h.resize(bytes)?;
            }
            Ok(())
        },
        #[cfg(test)]
        observe,
    )
}

/// [`rows_without_distance`] with pre-admission of `memo`, `rechecked`, cached query
/// transforms, output rows, and the returned exclusion set before capacity growth.
pub(crate) fn rows_without_distance_charged(
    ctx: &Ctx,
    spec: &SpatialKnnSpec,
    subj: Option<Id>,
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<(Vec<[Id; 3]>, FxHashSet<Id>)> {
    rows_without_distance_inner(
        ctx,
        spec,
        subj,
        admit,
        #[cfg(test)]
        |_| {},
    )
}

/// Whether an indexed `ColumnEntry` is proven to have a transform-free, error-free,
/// finite distance to `q` on the WGS 84 subset without decoding its geometry coordinates.
///
/// `q_in_bounds` must be precomputed once per scan via [`wgs84_all_coords_in_bounds`].
#[inline]
fn entry_proven_measurable_wgs84(
    entry: &ColumnEntry,
    q: &Geom,
    q_in_bounds: bool,
    op_vertices: u64,
) -> bool {
    q_in_bounds
        && entry.crs().known().is_some_and(|c| c.is_wgs84())
        && entry
            .meta()
            .is_some_and(|m| !m.is_empty() && m.wgs84_in_bounds())
        && wgs84_box_in_bounds(entry.bbox84())
        && u64::from(entry.vertices()).saturating_add(u64::from(q.vertices)) <= op_vertices
}

/// Whether the snapshot's spatial index base certifies that every in-scope base quad on
/// `pred` is a non-empty, full-coordinate in-bounds WGS 84 geometry whose distance to `q`
/// is transform-free, finite, and within `ctx.geo.op_vertices()`.
fn base_proven_clean_wgs84_with(
    ctx: &Ctx,
    pred: Id,
    q: &Geom,
    q_in_bounds: bool,
    graph: &GraphFilter,
) -> Result<bool> {
    // A base certificate plus a delta check says nothing about inferred rows.
    if !q_in_bounds || ctx.snap.derived_layer().is_some() {
        return Ok(false);
    }
    let snap = &*ctx.snap;
    let Some(view) = snap.geo.as_deref() else {
        return Ok(false);
    };
    let Some(base) = view.usable() else {
        return Ok(false);
    };
    if base.generation != snap.generation.uid {
        return Ok(false);
    }
    if Some(pred) == search::wgs84_lat(snap) {
        return Ok(false);
    }
    let Some(slot) = view.predicate_slot(pred) else {
        return Ok(false);
    };
    let Some(cert) = base.slot_cert(slot) else {
        return Ok(false);
    };
    if !cert.is_clean_wgs84() {
        return Ok(false);
    }
    if u64::from(cert.max_vertices).saturating_add(u64::from(q.vertices)) > ctx.geo.op_vertices() {
        return Ok(false);
    }
    scope_covers(&view.config, graph, ctx)
}

/// Whether `scan` on `pred` is proven to have zero distance-error rows against `q` on the
/// WGS 84 fast path without scanning the base or decoding geometry coordinates.
///
/// Requires both a certified WGS 84 base slot and zero live delta insertions matching
/// `scan.prefix` (triple access masks are reconciled through `snap.delta.ins` / `del`).
pub(crate) fn scan_proven_error_free_wgs84(
    ctx: &Ctx,
    scan: &ScanSpec,
    pred: Id,
    q: &Geom,
    graph: &GraphFilter,
) -> Result<bool> {
    let q_in_bounds = wgs84_all_coords_in_bounds(q);
    if !base_proven_clean_wgs84_with(ctx, pred, q, q_in_bounds, graph)? {
        return Ok(false);
    }
    let lo = crate::index::pad(&scan.prefix, 0);
    let hi = crate::index::pad(&scan.prefix, u64::MAX);
    Ok(!ctx.snap.delta.ins[scan.perm.index()].intersects(lo..=hi))
}

fn rows_without_distance_inner(
    ctx: &Ctx,
    spec: &SpatialKnnSpec,
    subj: Option<Id>,
    admit: &mut dyn FnMut(u64) -> Result<()>,
    #[cfg(test)] observe: impl Fn(&Geom),
) -> Result<(Vec<[Id; 3]>, FxHashSet<Id>)> {
    fn next_cap(len: usize, cap: usize, extra: usize) -> usize {
        if len.saturating_add(extra) <= cap {
            cap
        } else {
            cap.saturating_mul(2).max(len.saturating_add(extra)).max(8)
        }
    }
    let snap = &*ctx.snap;
    let scan = &spec.scan;
    // Compute the constant's full-coordinate WGS 84 bounds qualification once per scan.
    let q_wgs84 = spec.q.crs.known().is_some_and(|c| c.is_wgs84());
    let q_in_bounds = wgs84_all_coords_in_bounds(&spec.q);
    let base_clean = ScanShape::of(scan)
        .filter(|shape| shape.pred == spec.pred)
        .map(|shape| {
            let gf = shape.graph_filter(scan);
            base_proven_clean_wgs84_with(ctx, spec.pred, &spec.q, q_in_bounds, &gf)
        })
        .transpose()?
        .unwrap_or(false);
    let lo = crate::index::pad(&scan.prefix, 0);
    let hi = crate::index::pad(&scan.prefix, u64::MAX);
    if base_clean && !snap.delta.ins[scan.perm.index()].intersects(lo..=hi) {
        return Ok((Vec::new(), FxHashSet::default()));
    }
    let base = snap.geo.as_deref().and_then(|v| v.base.clone());
    let cfg = config(ctx);
    let order = scan.perm.order();
    let col = |c: usize| order.iter().position(|&x| x == c).unwrap_or(usize::MAX);
    let (sc, oc, gc) = (col(S), col(O), col(G));
    let mut test = Measurable {
        q: &spec.q,
        q_wgs84,
        q_in_bounds,
        q_as_wgs84: None,
        q_as_wgs84_bytes: 0,
        w_first: spec.w_first,
        op_vertices: ctx.geo.op_vertices(),
        model: cfg.distance,
        metres_per_unit: spec.metres_per_unit,
        crs: FxHashMap::default(),
    };
    let mut rechecked = Rechecked::new(ctx)?;
    // literal → whether its distance is an error
    let memo_charge = ctx.charge(0)?;
    let mut memo: FxHashMap<u64, bool> = FxHashMap::default();
    let mut out = Vec::new();
    let mut bad_lits = 0usize;
    let mut last: Option<[u64; 3]> = None;
    let mut n = 0usize;
    let mut err = None;
    let bytes_for =
        |out_cap: usize, memo_cap: usize, re_bytes: u64, taken_cap: usize, q84_bytes: u64| -> u64 {
            (out_cap as u64 * size_of::<[Id; 3]>() as u64)
                .saturating_add(memo_cap as u64 * (size_of::<u64>() + size_of::<bool>() + 1) as u64)
                .saturating_add(re_bytes)
                .saturating_add(taken_cap as u64 * (size_of::<Id>() + 1) as u64)
                .saturating_add(q84_bytes)
        };
    let mut row = |k: [u64; 4]| -> Result<()> {
        n += 1;
        if n.is_multiple_of(4096) {
            ctx.check()?;
        }
        if !scan.graph.accepts(k[scan.graph_col]) {
            return Ok(());
        }
        // a merged default graph: one row per triple, as the scan keeps
        if scan.dedup {
            let t = [k[0], k[1], k[2]];
            if last == Some(t) {
                return Ok(());
            }
            last = Some(t);
        }
        let get = |c: usize| k.get(c).copied().map(Id);
        let (s, o, g) = (get(sc), get(oc), get(gc));
        let Some(o) = o else {
            return Ok(());
        };
        let s = s.unwrap_or(Id::UNDEF);
        if subj.is_some_and(|x| x != s) {
            return Ok(());
        }
        let bad = if let Some(&cached) = memo.get(&o.0) {
            cached
        } else {
            let memo_admitted_cap = next_cap(memo.len(), memo.capacity(), 1);
            if memo.len() == memo.capacity() {
                admit(bytes_for(
                    out.capacity(),
                    memo_admitted_cap,
                    rechecked.retained_bytes(),
                    0,
                    test.retained_bytes(),
                ))?;
            }
            let is_bad = if !matches!(o.tag(), Tag::Vocab | Tag::Delta) {
                true
            } else if let Some(slot) = base.as_ref().and_then(|b| b.column.get(o.0)) {
                match &slot {
                    Slot::Geom(e)
                        if entry_proven_measurable_wgs84(
                            e,
                            &spec.q,
                            q_in_bounds,
                            test.op_vertices,
                        ) =>
                    {
                        false
                    }
                    Slot::Geom(e) => match e.geom(snap).ok() {
                        Some(g) => {
                            #[cfg(test)]
                            observe(&g);
                            !test.measurable(&g, &mut |q84_bytes| {
                                admit(bytes_for(
                                    out.capacity(),
                                    memo_admitted_cap,
                                    rechecked.retained_bytes(),
                                    0,
                                    q84_bytes,
                                ))
                            })?
                        }
                        None => true,
                    },
                    s if s.rechecked() => {
                        if rechecked.needs_growth(o.0) {
                            admit(bytes_for(
                                out.capacity(),
                                memo_admitted_cap,
                                rechecked.projected_bytes_after_insert(),
                                0,
                                test.retained_bytes(),
                            ))?;
                        }
                        match rechecked.entry(o.0)?.and_then(|e| e.geom(snap).ok()) {
                            Some(g) => {
                                #[cfg(test)]
                                observe(&g);
                                !test.measurable(&g, &mut |q84_bytes| {
                                    admit(bytes_for(
                                        out.capacity(),
                                        memo_admitted_cap,
                                        rechecked.retained_bytes(),
                                        0,
                                        q84_bytes,
                                    ))
                                })?
                            }
                            None => true,
                        }
                    }
                    _ => true,
                }
            } else {
                let parse_charge = ctx.charge(0)?;
                let slot = classify_controlled(ctx, o, &cfg, false, &parse_charge)?;
                let geom = match &slot {
                    Slot::Geom(e) => e.geom(snap).ok(),
                    s if s.rechecked() => {
                        if rechecked.needs_growth(o.0) {
                            admit(bytes_for(
                                out.capacity(),
                                memo_admitted_cap,
                                rechecked.projected_bytes_after_insert(),
                                0,
                                test.retained_bytes(),
                            ))?;
                        }
                        rechecked.entry(o.0)?.and_then(|e| e.geom(snap).ok())
                    }
                    _ => None,
                };
                let bad = match geom {
                    Some(g) => {
                        #[cfg(test)]
                        observe(&g);
                        !test.measurable(&g, &mut |q84_bytes| {
                            admit(bytes_for(
                                out.capacity(),
                                memo_admitted_cap,
                                rechecked.retained_bytes(),
                                0,
                                q84_bytes,
                            ))
                        })?
                    }
                    None => true,
                };
                drop(parse_charge);
                bad
            };
            memo_charge.add(32)?;
            memo.insert(o.0, is_bad);
            if is_bad {
                bad_lits += 1;
            }
            is_bad
        };
        if bad {
            if out.len() == out.capacity() {
                admit(bytes_for(
                    next_cap(out.len(), out.capacity(), 1),
                    memo.capacity(),
                    rechecked.retained_bytes(),
                    0,
                    test.retained_bytes(),
                ))?;
            }
            out.push([s, o, g.unwrap_or(Id::DEFAULT_GRAPH)]);
        }
        Ok(())
    };
    if base_clean {
        // The base is certified clean WGS 84 within `op_vertices`; only live delta
        // insertions matching `scan.prefix` can contain error rows.
        for k in Delta::key_range(&snap.delta.ins[scan.perm.index()], lo, hi) {
            row(*k)?;
        }
    } else {
        snap.scan(scan.perm, &scan.prefix, |c| {
            let r = match c {
                Chunk::Block(b, s, e) => (s..e).try_for_each(|i| row(b.key(i))),
                Chunk::Row(k) => row(k),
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
    }
    // Release any cached transformed query geometry before sizing `taken`.
    drop(test);
    let taken_cap = if bad_lits == 0 {
        0
    } else {
        bad_lits.next_power_of_two().max(8)
    };
    admit(bytes_for(
        out.capacity(),
        memo.capacity(),
        rechecked.retained_bytes(),
        taken_cap,
        0,
    ))?;
    let mut taken: FxHashSet<Id> = FxHashSet::default();
    if bad_lits > 0 {
        taken.reserve(bad_lits);
        for (o, bad) in memo {
            if bad {
                taken.insert(Id(o));
            }
        }
    }
    Ok((out, taken))
}

/// Whether the distance between a geometry and the constant can be computed, as the
/// function computes it: within the operation limit, with a transform between the
/// two CRSs in the direction of the call (the first argument's CRS is the frame), and
/// with a finite result (for out-of-range geographic coordinates).
struct Measurable<'a> {
    q: &'a GeomRef,
    q_wgs84: bool,
    /// Precomputed once per scan via [`wgs84_all_coords_in_bounds`] when `q_wgs84`.
    q_in_bounds: bool,
    /// Lazily cached `in_crs(q, CRS84)` transform and its [`wgs84_all_coords_in_bounds`]
    /// result when `!q_wgs84`, computed at most once per scan.
    q_as_wgs84: Option<Option<(Geom, bool)>>,
    /// Bytes charged to the scan's admission callback for `q_as_wgs84`.
    q_as_wgs84_bytes: u64,
    w_first: bool,
    op_vertices: u64,
    model: DistanceModel,
    metres_per_unit: f64,
    /// Projected CRS IRI → whether the constant has a transform into it
    crs: FxHashMap<String, bool>,
}

impl Measurable<'_> {
    fn retained_bytes(&self) -> u64 {
        self.q_as_wgs84_bytes
    }

    /// Check measurability for geographic pairs that `distance_m` shifts to WGS 84 via
    /// `pair_wgs84`: reserves scan-local credit before transforming and caching the query
    /// constant once per scan, transforms `g` at most once, and skips exact distance
    /// evaluation whenever both transformed WGS 84 geometries have all coordinates within
    /// `[-180, 180]` lon and `[-90, 90]` lat.
    fn measurable_pair_wgs84(
        &mut self,
        g: &Geom,
        g_wgs84: bool,
        admit_q84: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<bool> {
        let wgs84 = super::crs::CrsRef::Known(super::crs::CRS84);
        let (q84, q84_in_bounds): (&Geom, bool) = if self.q_wgs84 {
            (self.q, self.q_in_bounds)
        } else {
            if self.q_as_wgs84.is_none() {
                let est = self.q.mem_size() as u64;
                admit_q84(est)?;
                match in_crs(self.q, &wgs84) {
                    Ok(cow) => {
                        let owned = cow.into_owned();
                        let in_bounds = wgs84_all_coords_in_bounds(&owned);
                        let actual = owned.mem_size() as u64;
                        if actual != est {
                            admit_q84(actual)?;
                        }
                        self.q_as_wgs84_bytes = actual;
                        self.q_as_wgs84 = Some(Some((owned, in_bounds)));
                    }
                    Err(_) => {
                        admit_q84(0)?;
                        self.q_as_wgs84_bytes = 0;
                        self.q_as_wgs84 = Some(None);
                    }
                }
            }
            let Some((q_geom, in_bounds)) = self.q_as_wgs84.as_ref().and_then(|o| o.as_ref())
            else {
                return Ok(false);
            };
            (q_geom, *in_bounds)
        };
        let g84 = if g_wgs84 {
            std::borrow::Cow::Borrowed(g)
        } else {
            match in_crs(g, &wgs84) {
                Ok(cow) => cow,
                Err(_) => return Ok(false),
            }
        };
        if q84_in_bounds && wgs84_all_coords_in_bounds(&g84) {
            return Ok(true);
        }
        let res = if self.w_first {
            distance::distance_m(&g84, q84, self.model)
        } else {
            distance::distance_m(q84, &g84, self.model)
        };
        Ok(res.is_ok_and(|m| (m / self.metres_per_unit).is_finite()))
    }

    fn measurable(
        &mut self,
        g: &Geom,
        admit_q84: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<bool> {
        if g.empty
            || self.q.empty
            || g.crs.known().is_none()
            || u64::from(g.vertices).saturating_add(u64::from(self.q.vertices)) > self.op_vertices
        {
            return Ok(false);
        }
        let g_wgs84 = g.crs.known().is_some_and(|c| c.is_wgs84());
        if self.w_first {
            if g.crs.known().is_some_and(|c| c.is_geographic()) {
                // `distance_m` shifts both geographic arguments to WGS 84 (`pair_wgs84`).
                self.measurable_pair_wgs84(g, g_wgs84, admit_q84)
            } else {
                // `distance_m` transforms the constant into the row's projected CRS (`pair`).
                let q = self.q;
                Ok(*self
                    .crs
                    .entry(g.crs.iri().to_string())
                    .or_insert_with(|| in_crs(q, &g.crs).is_ok()))
            }
        } else if self.q.crs.known().is_some_and(|c| c.is_geographic()) {
            // `q` is geographic, so `distance_m` shifts both arguments to WGS 84 (`pair_wgs84`).
            self.measurable_pair_wgs84(g, g_wgs84, admit_q84)
        } else {
            Ok(in_crs(g, &self.q.crs).is_ok())
        }
    }
}

// ------------------------------------------------------- per-row k-NN join --

/// Radius at least as large as every radius of curvature of the WGS 84 ellipsoid (and
/// haversine sphere), used for conservative geometry-to-box distance lower bounds.
const R_MAX: f64 = 6_400_000.0;

#[derive(Clone, Copy)]
struct QueryBound {
    c: [f64; 2],
    reach: f64,
}

impl QueryBound {
    fn of(q: &Geom) -> Option<Self> {
        let b = q.bbox84()?;
        let c = [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0];
        if b[0] == b[2] && b[1] == b[3] {
            return Some(Self { c, reach: 0.0 });
        }
        let min_abs_lat = if b[1] <= 0.0 && b[3] >= 0.0 {
            0.0
        } else {
            b[1].abs().min(b[3].abs())
        };
        let half_lat = ((b[3] - b[1]) / 2.0).to_radians();
        let half_lon = ((b[2] - b[0]) / 2.0).to_radians();
        let reach = R_MAX * (half_lat + min_abs_lat.to_radians().cos() * half_lon);
        Some(Self { c, reach })
    }

    #[inline]
    fn of_box(&self, b: [f32; 4]) -> f64 {
        (distance::lower_bound_m(self.c, b.map(f64::from)) - self.reach).max(0.0)
    }
}

struct RightItem {
    geom: GeomRef,
    bbox84: [f64; 4],
    rows: Vec<usize>,
}

fn exact_dist_m(
    q: &Geom,
    r: &Geom,
    left_first: bool,
    model: DistanceModel,
    op_vertices: u64,
) -> Option<f64> {
    if u64::from(q.vertices) + u64::from(r.vertices) > op_vertices {
        return None;
    }
    let res = if left_first {
        distance::distance_m(q, r, model)
    } else {
        distance::distance_m(r, q, model)
    };
    res.ok().filter(|d| d.is_finite())
}

fn build_eval_row(
    right: &Table,
    ri: usize,
    bind_dist_var: Option<VarId>,
    dist_units: Option<f64>,
    ctx: &Ctx,
) -> (Table, Vec<Option<usize>>) {
    let mut vars = right.vars.clone();
    if let Some(dv) = bind_dist_var
        && !vars.contains(&dv)
    {
        vars.push(dv);
    }
    let mut t = Table::new(vars);
    let mut row = Vec::with_capacity(t.width());
    for c in 0..right.width() {
        row.push(right.cols[c][ri]);
    }
    if t.width() > right.width() {
        let id = dist_units
            .map(|d| ctx.intern_value(&Value::Double(d.into())))
            .unwrap_or(Id::UNDEF);
        row.push(id);
    }
    t.push_row(&row);
    let map = t.var_map(ctx.nvars());
    (t, map)
}

fn passes_post_filters(
    spec: &SpatialKnnJoinSpec,
    right: &Table,
    ri: usize,
    dist_units: Option<f64>,
    ctx: &Ctx,
) -> Result<bool> {
    if spec.post_filters.is_empty() {
        return Ok(true);
    }
    let (t, map) = build_eval_row(right, ri, spec.bind_dist_var, dist_units, ctx);
    let row = Row {
        table: &t,
        i: 0,
        map: &map,
        dec: None,
        exists: None,
    };
    for f in &spec.post_filters {
        match ebv(f, &row, ctx) {
            Ok(true) => {}
            Ok(false) => return Ok(false),
            Err(_) => {
                if ctx.has_memory_failure() {
                    ctx.check()?;
                }
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn decode_charged_id(
    id: Id,
    ctx: &Ctx,
    cand_charge: &Charge<'_>,
    retained: &mut u64,
) -> Result<Option<Value>> {
    if id == Id::UNDEF {
        return Ok(None);
    }
    let base = *retained;
    // Admit both the temporary decoded `Term` and its `Value::from_term` copy before
    // allocating the decoded term from vocabulary/delta/local storage.
    let term = ctx.covered_batch_term(id, |bytes| {
        cand_charge.cover(base.saturating_add(bytes.saturating_mul(2)), 0)
    })?;
    let val = term.as_ref().map(Value::from_term);
    drop(term);
    let kept = val.as_ref().map_or(0, value_heap_bytes);
    *retained = base.saturating_add(kept);
    cand_charge.resize(*retained)?;
    Ok(val)
}

fn eval_rest_order<'ctx>(
    spec: &SpatialKnnJoinSpec,
    right: &Table,
    ri: usize,
    dist_units: Option<f64>,
    ctx: &'ctx Ctx,
) -> Result<(Vec<Option<Value>>, Option<Charge<'ctx>>)> {
    if spec.rest_order.is_empty() {
        return Ok((Vec::new(), None));
    }
    let slots_bytes =
        (spec.rest_order.len() as u64).saturating_mul(std::mem::size_of::<Option<Value>>() as u64);
    let cand_charge = ctx.charge(slots_bytes)?;
    let mut retained = slots_bytes;
    let mut vals = Vec::with_capacity(spec.rest_order.len());
    for (expr, _) in &spec.rest_order {
        let val = match expr {
            Expr::Var(v) if spec.bind_dist_var == Some(*v) => {
                dist_units.map(|d| Value::Double(d.into()))
            }
            Expr::Var(v) => match right.col_of(*v) {
                Some(col) => {
                    decode_charged_id(right.cols[col][ri], ctx, &cand_charge, &mut retained)?
                }
                None => None,
            },
            Expr::Const(id) | Expr::Lit(id, _) => {
                decode_charged_id(*id, ctx, &cand_charge, &mut retained)?
            }
            _ => None,
        };
        vals.push(val);
    }
    Ok((vals, Some(cand_charge)))
}

fn term_heap_bytes(t: &oxrdf::Term) -> u64 {
    match t {
        oxrdf::Term::NamedNode(n) => (n.as_str().len() as u64).saturating_add(24),
        oxrdf::Term::BlankNode(b) => (b.as_str().len() as u64).saturating_add(24),
        oxrdf::Term::Literal(l) => (l.value().len() as u64)
            .saturating_add(l.datatype().as_str().len() as u64)
            .saturating_add(l.language().map_or(0, |s| s.len() as u64))
            .saturating_add(48),
        oxrdf::Term::Triple(tr) => triple_heap_bytes(tr),
    }
}

fn triple_heap_bytes(t: &oxrdf::Triple) -> u64 {
    let s = match &t.subject {
        oxrdf::NamedOrBlankNode::NamedNode(n) => (n.as_str().len() as u64).saturating_add(24),
        oxrdf::NamedOrBlankNode::BlankNode(b) => (b.as_str().len() as u64).saturating_add(24),
    };
    let p = (t.predicate.as_str().len() as u64).saturating_add(24);
    let o = term_heap_bytes(&t.object);
    s.saturating_add(p).saturating_add(o).saturating_add(64)
}

fn value_heap_bytes(v: &Value) -> u64 {
    match v {
        Value::Iri(s) | Value::BNode(s) | Value::Str(s) => (s.len() as u64).saturating_add(16),
        Value::Lang(s, l) | Value::LangDir(s, l, _) => {
            ((s.len() + l.len()) as u64).saturating_add(32)
        }
        Value::Other { lex, dt } => ((lex.len() + dt.len()) as u64).saturating_add(32),
        Value::Triple(t) => triple_heap_bytes(t),
        Value::BigInteger(n) => n.heap_bytes().saturating_add(32),
        Value::BigDecimal(n) => n.heap_bytes().saturating_add(32),
        Value::Bool(_)
        | Value::Integer(_)
        | Value::Decimal(_)
        | Value::Float(_)
        | Value::Double(_)
        | Value::DateTime(_)
        | Value::Date(_)
        | Value::Time(_)
        | Value::Duration(_)
        | Value::YearMonth(_)
        | Value::DayTime(_) => 0,
    }
}

pub(crate) type KnnWinner = (Option<f64>, usize);

struct TopEntry<'ctx> {
    dist: Option<f64>,
    rest: Vec<Option<Value>>,
    /// Live memory credit for `rest` slots and its `Value` heap payloads, held from
    /// before evaluation until this entry is evicted or consumed.
    _charge: Option<Charge<'ctx>>,
    ri: usize,
}

#[derive(Clone, Copy)]
enum Cutoff {
    /// Fewer than `need` candidates retained so far.
    Open,
    /// `need` error (`None`) candidates already retained; no finite distance can enter.
    ErrorOnly,
    /// `need` candidates retained and the worst has this finite distance in query units.
    Finite(f64),
}

fn cmp_top_entry(
    a: &TopEntry<'_>,
    b: &TopEntry<'_>,
    rest_order: &[(Expr, bool)],
) -> std::cmp::Ordering {
    let primary = match (a.dist, b.dist) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (Some(x), Some(y)) => x.total_cmp(&y),
    };
    if primary != std::cmp::Ordering::Equal {
        return primary;
    }
    for (i, (_, asc)) in rest_order.iter().enumerate() {
        let ord = order_cmp(a.rest[i].as_ref(), b.rest[i].as_ref());
        if ord != std::cmp::Ordering::Equal {
            return if *asc { ord } else { ord.reverse() };
        }
    }
    a.ri.cmp(&b.ri)
}

/// Strictly bounded top-`need` accumulator (max-heap where `heap[0]` is the worst
/// retained candidate). Admits heap capacity growth on `wcharge` before growing `heap`,
/// while each `TopEntry` carries its own pre-admitted secondary sort-key `Charge` across
/// evaluation, retention, and eviction.
struct TopNeed<'a, 'ctx> {
    need: usize,
    rest_order: &'a [(Expr, bool)],
    heap: Vec<TopEntry<'ctx>>,
}

impl<'a, 'ctx> TopNeed<'a, 'ctx> {
    fn new(need: usize, rest_order: &'a [(Expr, bool)]) -> Self {
        Self {
            need,
            rest_order,
            heap: Vec::new(),
        }
    }

    #[inline]
    fn cutoff(&self) -> Cutoff {
        if self.heap.len() < self.need {
            Cutoff::Open
        } else {
            match self.heap[0].dist {
                None => Cutoff::ErrorOnly,
                Some(d) => Cutoff::Finite(d),
            }
        }
    }

    #[inline]
    fn full_of_errors(&self) -> bool {
        matches!(self.cutoff(), Cutoff::ErrorOnly)
    }

    #[inline]
    fn can_beat_dist(&self, d_u: f64) -> bool {
        match self.cutoff() {
            Cutoff::Open => true,
            Cutoff::ErrorOnly => false,
            // Equal distances can still win by secondary key or source row.
            Cutoff::Finite(worst) => d_u <= worst,
        }
    }

    #[inline]
    fn bytes_for(&self, cap: usize) -> u64 {
        (cap as u64).saturating_mul(std::mem::size_of::<TopEntry<'ctx>>() as u64)
    }

    #[inline]
    fn bytes_estimate(&self) -> u64 {
        self.bytes_for(self.heap.capacity())
    }

    /// Admit heap capacity growth on `wcharge` before pushing. Each entry's own `_charge`
    /// already covers its `rest` key storage and `Value` heap payloads, so simultaneous
    /// old + new payloads during eviction are continuously covered with zero gap.
    fn push(
        &mut self,
        entry: TopEntry<'ctx>,
        wcharge: &Charge<'_>,
        extra_bytes: u64,
    ) -> Result<bool> {
        if self.need == 0 {
            return Ok(false);
        }
        if self.heap.len() < self.need {
            let cur_cap = self.heap.capacity();
            let next_cap = if self.heap.len() == cur_cap {
                if cur_cap == 0 {
                    self.need.clamp(1, 8)
                } else {
                    cur_cap.saturating_mul(2).min(self.need)
                }
            } else {
                cur_cap
            };
            let need_bytes = self.bytes_for(next_cap).saturating_add(extra_bytes);
            wcharge.cover(need_bytes, 4096)?;
            if next_cap > cur_cap {
                self.heap.reserve_exact(next_cap - self.heap.len());
            }
            self.heap.push(entry);
            self.sift_up(self.heap.len() - 1);
            Ok(true)
        } else if cmp_top_entry(&entry, &self.heap[0], self.rest_order) == std::cmp::Ordering::Less
        {
            // Both `self.heap[0]._charge` and `entry._charge` are live during replacement;
            // replacing drops the evicted entry and releases its charge cleanly.
            self.heap[0] = entry;
            self.sift_down(0);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn sift_up(&mut self, mut idx: usize) {
        while idx > 0 {
            let parent = (idx - 1) / 2;
            if cmp_top_entry(&self.heap[idx], &self.heap[parent], self.rest_order)
                == std::cmp::Ordering::Greater
            {
                self.heap.swap(idx, parent);
                idx = parent;
            } else {
                break;
            }
        }
    }

    fn sift_down(&mut self, mut idx: usize) {
        let len = self.heap.len();
        loop {
            let left = 2 * idx + 1;
            if left >= len {
                break;
            }
            let right = left + 1;
            let largest = if right < len
                && cmp_top_entry(&self.heap[right], &self.heap[left], self.rest_order)
                    == std::cmp::Ordering::Greater
            {
                right
            } else {
                left
            };
            if cmp_top_entry(&self.heap[largest], &self.heap[idx], self.rest_order)
                == std::cmp::Ordering::Greater
            {
                self.heap.swap(idx, largest);
                idx = largest;
            } else {
                break;
            }
        }
    }

    /// Sort in place (O(1) extra space) and pre-admit the retained winners vector before
    /// allocating it so the caller can drop its transient worker charge with no uncharged gap.
    fn into_winners_charged(
        mut self,
        offset: usize,
        ctx: &'ctx Ctx,
    ) -> Result<(Vec<KnnWinner>, Charge<'ctx>)> {
        let rest_order = self.rest_order;
        self.heap
            .sort_unstable_by(|a, b| cmp_top_entry(a, b, rest_order));
        let win_len = self.heap.len().saturating_sub(offset);
        let wbytes = (win_len as u64)
            .saturating_mul(std::mem::size_of::<KnnWinner>() as u64)
            .saturating_add(std::mem::size_of::<Vec<KnnWinner>>() as u64);
        let rcharge = ctx.charge(wbytes)?;
        let mut winners = Vec::with_capacity(win_len);
        for e in self.heap.into_iter().skip(offset) {
            winners.push((e.dist, e.ri));
        }
        Ok((winners, rcharge))
    }
}

/// Pre-admit growth on `wcharge` before pushing into the best-first R-tree priority queue.
fn push_pq(
    pq: &mut BinaryHeap<Reverse<(Key, usize)>>,
    item: Reverse<(Key, usize)>,
    top_bytes: u64,
    wcharge: &Charge<'_>,
) -> Result<()> {
    const ENTRY_BYTES: u64 = std::mem::size_of::<Reverse<(Key, usize)>>() as u64;
    if pq.len() == pq.capacity() {
        let cur_cap = pq.capacity();
        let next_cap = if cur_cap == 0 {
            16
        } else {
            cur_cap.saturating_mul(2)
        };
        let next_pq_bytes = (next_cap as u64).saturating_mul(ENTRY_BYTES);
        wcharge.cover(top_bytes.saturating_add(next_pq_bytes), 4096)?;
        pq.reserve_exact(next_cap - pq.len());
    }
    pq.push(item);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn consider_row<'ctx>(
    top: &mut TopNeed<'_, 'ctx>,
    spec: &SpatialKnnJoinSpec,
    right: &Table,
    ri: usize,
    dist_units: Option<f64>,
    ctx: &'ctx Ctx,
    wcharge: &Charge<'_>,
    extra_bytes: u64,
) -> Result<bool> {
    match dist_units {
        Some(d_u) if !top.can_beat_dist(d_u) => return Ok(false),
        _ => {}
    }
    if !passes_post_filters(spec, right, ri, dist_units, ctx)? {
        return Ok(false);
    }
    let (rest, cand_charge) = eval_rest_order(spec, right, ri, dist_units, ctx)?;
    top.push(
        TopEntry {
            dist: dist_units,
            rest,
            _charge: cand_charge,
            ri,
        },
        wcharge,
        extra_bytes,
    )
}

/// The right input is packed once, independently of the number of probe rows.
/// Only geometries certified in the measurement frame participate in pruning.
pub(crate) struct KnnBuild {
    model: DistanceModel,
    placed: Vec<RightItem>,
    exceptional: Vec<RightItem>,
    error_right_rows: Vec<usize>,
    max_placed_vertices: u32,
    tree: Option<PackedTree>,
    _lease: crate::sparql::query_memory::QueryMemoryLease,
}

fn slots<T>(n: usize) -> Result<u64> {
    n.checked_mul(size_of::<T>())
        .map(|bytes| bytes as u64)
        .ok_or_else(|| Error::invalid("nearest-neighbour scratch size overflow"))
}

pub(crate) struct Winners {
    pub rows: Vec<KnnWinner>,
    _lease: crate::sparql::query_memory::QueryMemoryLease,
}

impl KnnBuild {
    pub(crate) fn new(
        ctx: &Ctx,
        spec: &SpatialKnnJoinSpec,
        right: &Table,
        col: usize,
    ) -> Result<Self> {
        ctx.snap.check_index_config(AuxiliaryIndex::Geo)?;
        let n = right.len();
        let _order = ctx.charge(slots::<(Id, usize)>(n)?)?;
        let mut order = Vec::with_capacity(n);
        for (ri, &id) in right.cols[col].iter().enumerate() {
            if ri.is_multiple_of(1024) {
                ctx.check()?;
            }
            order.push((id, ri));
        }
        order.sort_unstable();
        ctx.check()?;
        let groups = order.chunk_by(|a, b| a.0 == b.0).count();
        let bytes = slots::<RightItem>(groups)?
            .checked_mul(2)
            .and_then(|b| b.checked_add(slots::<usize>(n).ok()?.checked_mul(2)?))
            .ok_or_else(|| Error::invalid("nearest-neighbour group size overflow"))?;
        let scratch = ctx.charge(bytes)?;
        let mut retained = bytes;
        let mut placed = Vec::with_capacity(groups);
        let mut exceptional = Vec::with_capacity(groups);
        let mut error_right_rows = Vec::with_capacity(n);
        let mut max_placed_vertices = 0;
        for (i, group) in order.chunk_by(|a, b| a.0 == b.0).enumerate() {
            if i.is_multiple_of(256) {
                ctx.check()?;
            }
            let geom = super::memo::by_id_checked(ctx, group[0].0)?.filter(|g| !g.empty);
            let mut rows = Vec::with_capacity(if geom.is_some() { group.len() } else { 0 });
            for (j, &(_, ri)) in group.iter().enumerate() {
                if j.is_multiple_of(1024) {
                    ctx.check()?;
                }
                if geom.is_some() {
                    rows.push(ri);
                } else {
                    error_right_rows.push(ri);
                }
            }
            let Some(geom) = geom else { continue };
            // The memo may decline or evict this entry while the build still
            // owns its Arc. Cover each distinct payload for the build's lifetime.
            retained = retained
                .checked_add(geom.mem_size() as u64)
                .ok_or_else(|| Error::invalid("nearest-neighbour geometry size overflow"))?;
            scratch.resize(retained)?;
            let bbox84 = geom.bbox84().unwrap_or([f64::NAN; 4]);
            let bounded = (spec.left_first || geom.crs.known().is_some_and(|c| c.is_geographic()))
                && super::column::geom_all_coords_in_wgs84_bounds(&geom);
            let item = RightItem { geom, bbox84, rows };
            if bounded {
                max_placed_vertices = max_placed_vertices.max(item.geom.vertices);
                placed.push(item);
            } else {
                exceptional.push(item);
            }
        }
        drop(order);
        drop(_order);
        ctx.check()?;
        scratch.add(PackedTree::estimate_bytes(placed.len()))?;
        let tree = super::index::pack_tree(placed.iter().map(|it| round_out(it.bbox84)))?;
        let held = retained
            .checked_sub(slots::<usize>(error_right_rows.len())?)
            .and_then(|n| n.checked_add(tree.as_ref().map_or(0, PackedTree::bytes)))
            .ok_or_else(|| Error::invalid("nearest-neighbour index size overflow"))?;
        Ok(Self {
            model: config(ctx).distance,
            placed,
            exceptional,
            error_right_rows,
            max_placed_vertices,
            tree,
            _lease: scratch.output_lease(held)?,
        })
    }

    pub(crate) fn items(&self) -> u64 {
        (self.placed.len() + self.exceptional.len()) as u64
    }

    pub(crate) fn winners(
        &self,
        ctx: &Ctx,
        spec: &SpatialKnnJoinSpec,
        right: &Table,
        id: Id,
    ) -> Result<(Winners, [u64; 3])> {
        ctx.check()?;
        let q = super::memo::by_id_checked(ctx, id)?;
        let ((rows, charge), counts) = self.probe(ctx, spec, right, q.as_ref(), &|_, _| {})?;
        let lease = charge.output_lease(slots::<KnnWinner>(rows.capacity())?)?;
        Ok((
            Winners {
                rows,
                _lease: lease,
            },
            counts,
        ))
    }

    #[allow(clippy::type_complexity)]
    fn probe<'ctx>(
        &self,
        ctx: &'ctx Ctx,
        spec: &SpatialKnnJoinSpec,
        right: &Table,
        q_opt: Option<&GeomRef>,
        on_poll: &impl Fn(&'static str, usize),
    ) -> Result<((Vec<KnnWinner>, Charge<'ctx>), [u64; 3])> {
        let Self {
            placed,
            exceptional,
            error_right_rows,
            tree,
            max_placed_vertices,
            ..
        } = self;
        let max_placed_vertices = *max_placed_vertices;
        let model = self.model;
        let op_vertices = ctx.geo.op_vertices();
        let need = spec.offset.saturating_add(spec.limit).min(right.len());
        let mut local_cands = 0u64;
        let mut local_refined = 0u64;
        let mut local_nodes = 0u64;
        let wcharge = ctx.charge(0)?;
        let mut top = TopNeed::new(need, &spec.rest_order);

        let Some(q) = q_opt.filter(|g| !g.empty) else {
            if !spec.drop_errors {
                for ri in 0..right.len() {
                    if ri.is_multiple_of(256) {
                        ctx.check()?;
                    }
                    consider_row(&mut top, spec, right, ri, None, ctx, &wcharge, 0)?;
                }
            }
            let out = top.into_winners_charged(spec.offset, ctx)?;
            drop(wcharge);
            return Ok((out, [0; 3]));
        };

        let q_geographic = q.crs.known().is_some_and(|c| c.is_geographic());
        let tree_eligible = q_geographic
            && super::column::geom_all_coords_in_wgs84_bounds(q)
            && tree.is_some()
            && QueryBound::of(q).is_some();

        if tree_eligible {
            let bound = QueryBound::of(q).unwrap();
            let tree_ref = tree.as_ref().unwrap();
            let tr = tree_ref.tree();
            let mut steps = 0usize;

            // Error rows sort first when `drop_errors` is false.
            if !spec.drop_errors {
                for &ri in error_right_rows {
                    steps += 1;
                    if steps.is_multiple_of(256) {
                        ctx.check()?;
                    }
                    consider_row(&mut top, spec, right, ri, None, ctx, &wcharge, 0)?;
                }
                if u64::from(q.vertices) + u64::from(max_placed_vertices) > op_vertices {
                    for it in placed {
                        steps += 1;
                        if steps.is_multiple_of(256) {
                            on_poll("oversized", steps);
                            ctx.check()?;
                        }
                        if u64::from(q.vertices) + u64::from(it.geom.vertices) > op_vertices {
                            for &ri in &it.rows {
                                steps += 1;
                                if steps.is_multiple_of(256) {
                                    ctx.check()?;
                                }
                                consider_row(&mut top, spec, right, ri, None, ctx, &wcharge, 0)?;
                            }
                        }
                    }
                }
            }

            if !top.full_of_errors() {
                let mut pq: BinaryHeap<Reverse<(Key, usize)>> = BinaryHeap::new();
                let root = tr.root();
                let pq_entry_bytes = std::mem::size_of::<Reverse<(Key, usize)>>() as u64;
                push_pq(
                    &mut pq,
                    Reverse((Key(bound.of_box(tr.bbox(root))), root)),
                    top.bytes_estimate(),
                    &wcharge,
                )?;

                while let Some(Reverse((Key(lb_m), pos))) = pq.pop() {
                    steps += 1;
                    if steps.is_multiple_of(256) {
                        on_poll("tree", steps);
                        ctx.check()?;
                    }
                    if search::exceeds_max_metres(lb_m, spec.max_metres) {
                        break;
                    }
                    match top.cutoff() {
                        Cutoff::Open => {}
                        Cutoff::ErrorOnly => break,
                        Cutoff::Finite(worst_u) => {
                            let cutoff_m = if spec.metres_per_unit == 1.0 {
                                worst_u
                            } else {
                                (worst_u * spec.metres_per_unit).next_up().next_up()
                            } + search::PRUNE_EPS_M;
                            if lb_m > cutoff_m {
                                break;
                            }
                        }
                    }
                    if tr.is_item(pos) {
                        let idx = tr.item(pos);
                        let it = &placed[idx];
                        local_cands += 1;
                        local_refined += 1;
                        let Some(d_m) =
                            exact_dist_m(q, &it.geom, spec.left_first, model, op_vertices)
                        else {
                            continue;
                        };
                        if let Some((lim, incl)) = spec.max_metres
                            && !(d_m < lim || (incl && d_m == lim))
                        {
                            continue;
                        }
                        let d_u = d_m / spec.metres_per_unit;
                        if let Some((lim_u, incl_u)) = spec.max_units
                            && !(d_u < lim_u || (incl_u && d_u == lim_u))
                        {
                            continue;
                        }
                        if !top.can_beat_dist(d_u) {
                            continue;
                        }
                        let pq_bytes = (pq.capacity() as u64).saturating_mul(pq_entry_bytes);
                        for &ri in &it.rows {
                            steps += 1;
                            if steps.is_multiple_of(256) {
                                on_poll("tree", steps);
                                ctx.check()?;
                            }
                            consider_row(
                                &mut top,
                                spec,
                                right,
                                ri,
                                Some(d_u),
                                ctx,
                                &wcharge,
                                pq_bytes,
                            )?;
                            if !top.can_beat_dist(d_u) {
                                break;
                            }
                        }
                    } else {
                        local_nodes += 1;
                        let cutoff_m = match top.cutoff() {
                            Cutoff::Open => None,
                            Cutoff::ErrorOnly => break,
                            Cutoff::Finite(worst_u) => Some(
                                if spec.metres_per_unit == 1.0 {
                                    worst_u
                                } else {
                                    (worst_u * spec.metres_per_unit).next_up().next_up()
                                } + search::PRUNE_EPS_M,
                            ),
                        };
                        let top_bytes = top.bytes_estimate();
                        for ch in tr.children(pos) {
                            let clb = bound.of_box(tr.bbox(ch));
                            if search::exceeds_max_metres(clb, spec.max_metres) {
                                continue;
                            }
                            if let Some(cm) = cutoff_m
                                && clb > cm
                            {
                                continue;
                            }
                            push_pq(&mut pq, Reverse((Key(clb), ch)), top_bytes, &wcharge)?;
                        }
                    }
                }
            }
        }
        // Exceptional rows have no safe bound. Refine those directly even
        // when the regular tree was pruned. For an unbounded query every
        // row is exceptional.
        if !tree_eligible || !exceptional.is_empty() {
            let mut steps = 0usize;
            if !tree_eligible && !spec.drop_errors {
                for &ri in error_right_rows {
                    steps += 1;
                    if steps.is_multiple_of(256) {
                        ctx.check()?;
                    }
                    consider_row(&mut top, spec, right, ri, None, ctx, &wcharge, 0)?;
                }
            }
            {
                let linear = if tree_eligible { &[][..] } else { &placed[..] };
                for it in linear.iter().chain(exceptional) {
                    steps += 1;
                    if steps.is_multiple_of(256) {
                        on_poll("linear", steps);
                        ctx.check()?;
                    }
                    local_cands += 1;
                    local_refined += 1;
                    match exact_dist_m(q, &it.geom, spec.left_first, model, op_vertices) {
                        Some(d_m) => {
                            if let Some((lim, incl)) = spec.max_metres
                                && !(d_m < lim || (incl && d_m == lim))
                            {
                                continue;
                            }
                            let d_u = d_m / spec.metres_per_unit;
                            if let Some((lim_u, incl_u)) = spec.max_units
                                && !(d_u < lim_u || (incl_u && d_u == lim_u))
                            {
                                continue;
                            }
                            if !top.can_beat_dist(d_u) {
                                continue;
                            }
                            for &ri in &it.rows {
                                steps += 1;
                                if steps.is_multiple_of(256) {
                                    on_poll("linear", steps);
                                    ctx.check()?;
                                }
                                consider_row(
                                    &mut top,
                                    spec,
                                    right,
                                    ri,
                                    Some(d_u),
                                    ctx,
                                    &wcharge,
                                    0,
                                )?;
                                if !top.can_beat_dist(d_u) {
                                    break;
                                }
                            }
                        }
                        None => {
                            if !spec.drop_errors {
                                for &ri in &it.rows {
                                    steps += 1;
                                    if steps.is_multiple_of(256) {
                                        ctx.check()?;
                                    }
                                    consider_row(
                                        &mut top, spec, right, ri, None, ctx, &wcharge, 0,
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
        }

        let out = top.into_winners_charged(spec.offset, ctx)?;
        drop(wcharge);
        Ok((out, [local_cands, local_refined, local_nodes]))
    }
}

/// Execute a per-row [`SpatialKnnJoinSpec`]: pack distinct right geometries into an
/// R-tree once and run one k-NN search per distinct left geometry in parallel.
pub fn spatial_knn_join(
    ctx: &Ctx,
    spec: &SpatialKnnJoinSpec,
    left: &Table,
    right: &Table,
    vars: &[VarId],
) -> Result<(Table, Counters)> {
    spatial_knn_join_inner(ctx, spec, left, right, vars, |_, _| {})
}

fn spatial_knn_join_inner(
    ctx: &Ctx,
    spec: &SpatialKnnJoinSpec,
    left: &Table,
    right: &Table,
    vars: &[VarId],
    on_poll: impl Fn(&'static str, usize) + Sync,
) -> Result<(Table, Counters)> {
    let mut c = Counters::new();
    if left.is_empty() || right.is_empty() || spec.limit == 0 {
        c.insert("leftGroups".into(), 0u64.into());
        c.insert("rightItems".into(), 0u64.into());
        c.insert("candidates".into(), 0u64.into());
        c.insert("refined".into(), 0u64.into());
        c.insert("matched".into(), 0u64.into());
        c.insert("treeNodesVisited".into(), 0u64.into());
        c.insert("index".into(), state(ctx).to_string().into());
        c.insert("fallback".into(), false.into());
        return Ok((Table::new(vars.to_vec()), c));
    }
    let Some(lcol) = left.col_of(spec.left_geom_var) else {
        return Ok((Table::new(vars.to_vec()), c));
    };
    let Some(rcol) = right.col_of(spec.right_geom_var) else {
        return Ok((Table::new(vars.to_vec()), c));
    };
    let scratch = ctx.charge(0)?;
    const GROUP_ENTRY_BYTES: u64 = (std::mem::size_of::<(Id, Vec<usize>)>() + 32) as u64;

    // 1. Group left rows by distinct geometry literal id (preserving first-seen order).
    scratch.add((left.len() as u64).saturating_mul(std::mem::size_of::<usize>() as u64))?;
    let mut left_index: FxHashMap<Id, usize> = FxHashMap::default();
    let mut left_groups: Vec<(Id, Vec<usize>)> = Vec::new();
    let mut charged_left_groups = 0usize;
    for i in 0..left.len() {
        if i.is_multiple_of(4096) {
            ctx.check()?;
        }
        let id = left.cols[lcol][i];
        if let Some(&idx) = left_index.get(&id) {
            left_groups[idx].1.push(i);
        } else {
            let idx = left_groups.len();
            if idx >= charged_left_groups {
                let batch = 256usize.min(left.len().saturating_sub(idx)).max(1);
                scratch.add((batch as u64).saturating_mul(GROUP_ENTRY_BYTES))?;
                charged_left_groups = charged_left_groups.saturating_add(batch);
            }
            left_index.insert(id, idx);
            left_groups.push((id, vec![i]));
        }
    }
    drop(left_index);

    let build = KnnBuild::new(ctx, spec, right, rcol)?;

    // Pre-parse distinct left geometries sequentially so any CRS / GML warnings and
    // memo charges run cleanly before parallel search.
    scratch.add(
        (left_groups.len() as u64).saturating_mul(std::mem::size_of::<Option<GeomRef>>() as u64),
    )?;
    let mut left_geoms: Vec<Option<GeomRef>> = Vec::with_capacity(left_groups.len());
    for (i, (id, _)) in left_groups.iter().enumerate() {
        if i.is_multiple_of(1024) {
            ctx.check()?;
        }
        left_geoms.push(super::memo::by_id_checked(ctx, *id)?);
    }

    let total_candidates = AtomicU64::new(0);
    let total_refined = AtomicU64::new(0);
    let total_nodes = AtomicU64::new(0);

    // 3. Run one k-NN search per distinct left geometry in parallel.
    scratch.add(
        (left_groups.len() as u64)
            .saturating_mul(std::mem::size_of::<(Vec<KnnWinner>, Charge<'_>)>() as u64),
    )?;
    let per_group: Result<Vec<(Vec<KnnWinner>, Charge<'_>)>> = left_geoms
        .par_iter()
        .enumerate()
        .map(|(gi, q_opt)| {
            if gi.is_multiple_of(64) {
                ctx.check()?;
            }
            let (out, [local_cands, local_refined, local_nodes]) =
                build.probe(ctx, spec, right, q_opt.as_ref(), &on_poll)?;
            total_candidates.fetch_add(local_cands, Ordering::Relaxed);
            total_refined.fetch_add(local_refined, Ordering::Relaxed);
            total_nodes.fetch_add(local_nodes, Ordering::Relaxed);
            Ok(out)
        })
        .collect();

    let per_group = per_group?;

    // 4. Materialize output table (checking row & output budgets).
    let total_rows: usize = left_groups
        .iter()
        .zip(&per_group)
        .map(|((_, lrows), (winners, _))| lrows.len().saturating_mul(winners.len()))
        .sum();
    ctx.check_rows(total_rows)?;
    ctx.check_output(total_rows, vars.len())?;

    enum ColSrc {
        Left(usize),
        Right(usize),
        Dist,
        Undef,
    }
    let srcs: Vec<ColSrc> = vars
        .iter()
        .map(|v| {
            if let Some(lc) = left.col_of(*v) {
                ColSrc::Left(lc)
            } else if spec.bind_dist_var == Some(*v)
                && spec
                    .right_project
                    .as_ref()
                    .is_none_or(|proj| proj.contains(v))
            {
                ColSrc::Dist
            } else if let Some(rc) = right.col_of(*v)
                && spec
                    .right_project
                    .as_ref()
                    .is_none_or(|proj| proj.contains(v))
            {
                ColSrc::Right(rc)
            } else {
                ColSrc::Undef
            }
        })
        .collect();

    let max_winners = if spec.bind_dist_var.is_some() {
        per_group.iter().map(|(w, _)| w.len()).max().unwrap_or(0)
    } else {
        0
    };
    scratch.add((max_winners as u64).saturating_mul(std::mem::size_of::<Id>() as u64))?;
    let mut out = Table::new(vars.to_vec());
    let mut row = vec![Id::UNDEF; vars.len()];
    let mut interned_dists: Vec<Id> = Vec::with_capacity(max_winners);
    let mut emitted = 0usize;
    for ((_, lrows), (winners, _)) in left_groups.iter().zip(&per_group) {
        if winners.is_empty() {
            continue;
        }
        interned_dists.clear();
        if spec.bind_dist_var.is_some() {
            for (wi, &(d, _)) in winners.iter().enumerate() {
                if wi.is_multiple_of(256) {
                    ctx.check()?;
                }
                interned_dists.push(
                    d.map(|val| ctx.intern_value(&Value::Double(val.into())))
                        .unwrap_or(Id::UNDEF),
                );
            }
        }
        for &li in lrows {
            for (wi, &(_, ri)) in winners.iter().enumerate() {
                emitted += 1;
                if emitted.is_multiple_of(1024) {
                    ctx.check()?;
                }
                for (dst, src) in row.iter_mut().zip(&srcs) {
                    *dst = match *src {
                        ColSrc::Left(lc) => left.cols[lc][li],
                        ColSrc::Right(rc) => right.cols[rc][ri],
                        ColSrc::Dist => interned_dists[wi],
                        ColSrc::Undef => Id::UNDEF,
                    };
                }
                out.push_row(&row);
            }
        }
    }

    c.insert("leftGroups".into(), (left_groups.len() as u64).into());
    c.insert("rightItems".into(), build.items().into());
    c.insert(
        "candidates".into(),
        total_candidates.load(Ordering::Relaxed).into(),
    );
    c.insert(
        "refined".into(),
        total_refined.load(Ordering::Relaxed).into(),
    );
    c.insert("matched".into(), (out.len() as u64).into());
    c.insert(
        "treeNodesVisited".into(),
        total_nodes.load(Ordering::Relaxed).into(),
    );
    c.insert("index".into(), state(ctx).to_string().into());
    c.insert("fallback".into(), false.into());
    Ok((out, c))
}

#[cfg(test)]
#[test]
fn knn_build_owns_unmemoized_geometry_payloads() {
    use crate::io::{RdfFormat, Source};
    use crate::store::{Store, StoreOptions};
    use oxrdf::{Literal, NamedNode, Term};
    let store = Store::in_memory(StoreOptions::default());
    let lines: Vec<_> = (1..=24)
        .map(|i| format!("LINESTRING({}{i} 1)", "0 0,".repeat(1023)))
        .collect();
    let data: String = lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            format!(
                "<urn:s{i}> <urn:p> \"{line}\"^^<{}> .\n",
                super::WKT_LITERAL
            )
        })
        .collect();
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let mut right = Table::new(vec![1]);
    for line in lines {
        let id = snap
            .lookup_term(&Term::Literal(Literal::new_typed_literal(
                line,
                NamedNode::new_unchecked(super::WKT_LITERAL),
            )))
            .unwrap();
        right.push_row(&[id]);
    }
    let spec = SpatialKnnJoinSpec {
        left_geom_var: 0,
        right_geom_var: 1,
        left_first: true,
        metres_per_unit: 1.0,
        bind_dist_var: None,
        max_metres: None,
        max_units: None,
        drop_errors: true,
        post_filters: vec![],
        rest_order: vec![],
        offset: 0,
        limit: 1,
        right_project: None,
        key: 0,
    };
    let mut ctx = Ctx::new(snap);
    ctx.geo = super::memo::GeoMemo::with_budget(0);
    ctx.mem_limit = 128 << 10;
    let result = KnnBuild::new(&ctx, &spec, &right, 0);
    assert!(matches!(result, Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory));
    assert_eq!(ctx.live_bytes_for_tests(), 0);
    let mut ctx = Ctx::new(ctx.snap.clone());
    ctx.geo = super::memo::GeoMemo::with_budget(0);
    ctx.mem_limit = 1 << 20;
    let build = KnnBuild::new(&ctx, &spec, &right, 0).unwrap();
    assert_eq!(build.items(), 24);
    let held = ctx.live_bytes_for_tests();
    eprintln!("24 unindexed geometries, 24,576 vertices, {held} bytes held");
    assert!(held >= 24 * 1024 * 16);
    drop(build);
    assert_eq!(ctx.live_bytes_for_tests(), 0);
}

#[cfg(test)]
#[test]
fn fallback_knn_keeps_geometry_credit_during_measurement() {
    use crate::index::Perm;
    use crate::io::{RdfFormat, Source};
    use crate::sparql::expr::Expr;
    use crate::sparql::plan::{GraphFilter, ScanSpec};
    use crate::store::{Store, StoreOptions};
    use oxrdf::{NamedNode, Term};

    let store = Store::in_memory(StoreOptions::default());
    let line = format!(
        "<http://www.opengis.net/def/crs/EPSG/0/3857> LINESTRING({}1 1)",
        "0 0,".repeat(255)
    );
    let data = format!(
        "<urn:feature> <urn:geometry> \"{line}\"^^<{}> .",
        super::WKT_LITERAL
    );
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let ctx = Ctx::new(store.snapshot());
    assert!(
        ctx.snap
            .geo
            .as_ref()
            .and_then(|v| v.base.as_ref())
            .is_none()
    );
    let pred = ctx
        .snap
        .lookup_term(&Term::NamedNode(NamedNode::new_unchecked("urn:geometry")))
        .unwrap();
    let order = Perm::Pos.order();
    let col = |c| order.iter().position(|&x| x == c).unwrap();
    let spec = SpatialKnnSpec {
        scan: ScanSpec {
            perm: Perm::Pos,
            prefix: vec![pred.0],
            cols: vec![(col(O), 0), (col(S), 1)],
            eqs: Vec::new(),
            graph: GraphFilter::Default,
            graph_col: col(G),
            dedup: false,
            src: None,
        },
        pred,
        geom_var: 0,
        subj_var: Some(1),
        graph_var: None,
        q: std::sync::Arc::new(super::parse("POINT(0 0)", super::WKT_LITERAL).unwrap()),
        k: 1,
        metres_per_unit: 1.0,
        errors: true,
        placeholder: Vec::new(),
        key: 0,
        order: Expr::Var(0),
        w_first: false,
        max_metres: None,
    };
    let observations = std::cell::Cell::new(0);
    let (rows, skipped) = rows_without_distance(&ctx, &spec, None, |g| {
        assert_eq!(g.vertices, 256);
        assert!(ctx.live_bytes_for_tests() >= g.mem_size() as u64);
        observations.set(observations.get() + 1);
    })
    .unwrap();
    assert_eq!(observations.get(), 1);
    assert!(rows.is_empty() && skipped.is_empty());
    assert_eq!(ctx.live_bytes_for_tests(), 0);
}

#[cfg(test)]
#[test]
fn spatial_knn_join_cancels_deterministically_at_active_poll_sites() {
    use crate::io::{RdfFormat, Source};
    use crate::store::{Store, StoreOptions};
    use oxrdf::{Literal, NamedNode, Term};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let wkt_dt = NamedNode::new_unchecked(super::WKT_LITERAL);
    let make_id = |ctx: &Ctx, wkt: &str| {
        ctx.snap
            .lookup_term(&Term::Literal(Literal::new_typed_literal(
                wkt,
                wkt_dt.clone(),
            )))
            .unwrap()
    };

    // Build one store with:
    // - 1 CRS84 left point + 600 distinct CRS84 right points (for tree & oversized scan)
    // - 1 oversized 6-vertex CRS84 right linestring (triggers oversized scan when max_op_vertices = 5)
    // - 1 EPSG:3857 left point + 600 distinct EPSG:3857 right points (for linear fallback)
    let store = Store::in_memory(StoreOptions::default());
    let mut nt = String::new();
    nt.push_str(&format!(
        "<urn:l_geo> <urn:g> \"POINT(0 0)\"^^<{}> .\n",
        super::WKT_LITERAL
    ));
    nt.push_str(&format!(
        "<urn:l_proj> <urn:g> \"<http://www.opengis.net/def/crs/EPSG/0/3857> POINT(0 0)\"^^<{}> .\n",
        super::WKT_LITERAL
    ));
    nt.push_str(&format!(
        "<urn:r_big> <urn:g> \"LINESTRING(0 0, 1 0, 2 0, 3 0, 4 0, 5 0)\"^^<{}> .\n",
        super::WKT_LITERAL
    ));
    for i in 0..600usize {
        let lon = (i as f64) * 0.01 + 0.01;
        nt.push_str(&format!(
            "<urn:rg{i}> <urn:g> \"POINT({lon:.4} 0)\"^^<{}> .\n",
            super::WKT_LITERAL
        ));
        nt.push_str(&format!(
            "<urn:rp{i}> <urn:g> \"<http://www.opengis.net/def/crs/EPSG/0/3857> POINT({i} 10)\"^^<{}> .\n",
            super::WKT_LITERAL
        ));
    }
    store
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();

    // Helper to run `spatial_knn_join_inner` directly on materialized tables (no planning
    // or input scans) and flip `ctx.cancel` deterministically on the first poll of `phase`.
    let run_case =
        |phase: &'static str, left_wkt: &str, right_wkts: &[String], drop_errors: bool| {
            let mut ctx = Ctx::new(snap.clone());
            ctx.geo.set_op_vertices(5);
            let cancel = Arc::new(AtomicBool::new(false));
            ctx.cancel = cancel.clone();
            let mut left = Table::new(vec![0]);
            left.push_row(&[make_id(&ctx, left_wkt)]);
            let mut right = Table::new(vec![1]);
            for w in right_wkts {
                right.push_row(&[make_id(&ctx, w)]);
            }
            let spec = SpatialKnnJoinSpec {
                left_geom_var: 0,
                right_geom_var: 1,
                left_first: true,
                metres_per_unit: 1.0,
                bind_dist_var: Some(2),
                max_metres: None,
                max_units: None,
                drop_errors,
                post_filters: Vec::new(),
                rest_order: Vec::new(),
                offset: 0,
                limit: 600,
                right_project: None,
                key: 0,
            };
            let polls_seen = AtomicUsize::new(0);
            let cancel_hook = cancel.clone();
            let res = spatial_knn_join_inner(&ctx, &spec, &left, &right, &[0, 1, 2], |p, _| {
                if p == phase && polls_seen.fetch_add(1, Ordering::Relaxed) == 0 {
                    cancel_hook.store(true, Ordering::Release);
                }
            });
            assert!(
                matches!(res, Err(Error::Cancelled)),
                "phase {phase}: expected Cancelled, got {res:?}"
            );
            assert_eq!(
                polls_seen.load(Ordering::Relaxed),
                1,
                "phase {phase}: cancellation must trigger inside target poll site"
            );
        };

    let mut geo_right: Vec<String> = (0..600)
        .map(|i| format!("POINT({:.4} 0)", (i as f64) * 0.01 + 0.01))
        .collect();
    geo_right.push("LINESTRING(0 0, 1 0, 2 0, 3 0, 4 0, 5 0)".to_string());
    let proj_right: Vec<String> = (0..600)
        .map(|i| format!("<http://www.opengis.net/def/crs/EPSG/0/3857> POINT({i} 10)"))
        .collect();

    // 1. Oversized-item scan (drop_errors = false, max_op_vertices = 5).
    run_case("oversized", "POINT(0 0)", &geo_right, false);
    // 2. Active R-tree best-first search loop (drop_errors = true).
    run_case("tree", "POINT(0 0)", &geo_right, true);
    // 3. Active linear fallback loop (projected EPSG:3857).
    run_case(
        "linear",
        "<http://www.opengis.net/def/crs/EPSG/0/3857> POINT(0 0)",
        &proj_right,
        true,
    );
}

#[cfg(test)]
mod fastpath_tests {
    use super::*;
    use crate::geo::GeoConfig;
    use crate::geo::persist::{self, Header};
    use crate::index::Perm;
    use crate::io::{RdfFormat, Source};
    use crate::sparql::ctx::Optimizations;
    use crate::sparql::plan::{ActiveGraph, GraphFilter, Planner, ScanSpec};
    use crate::sparql::{CursorOptions, FallbackPolicy, QueryOptions, query, select_cursor};
    use crate::store::{Snapshot, Store, StoreOptions};
    use oxrdf::{NamedNode, Term};
    use std::sync::Arc;

    const PFX: &str = "PREFIX ex: <http://example.org/> \
        PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
        PREFIX geof: <http://www.opengis.net/def/function/geosparql/> \
        PREFIX uom: <http://www.opengis.net/def/uom/OGC/1.0/> ";

    fn exec_rows(
        snap: &Arc<Snapshot>,
        q: &str,
        spatial_knn: bool,
        cursor: bool,
    ) -> Vec<Vec<Option<Term>>> {
        let full = format!("{PFX}{q}");
        let mut opt = Optimizations::ALL;
        opt.spatial_knn = spatial_knn;
        let opts = QueryOptions {
            optimizations: Some(opt),
            no_cache: true,
            ..Default::default()
        };
        if !cursor {
            return query(snap.clone(), &full, &opts)
                .unwrap()
                .test_application_rows();
        }
        let mut cur = select_cursor(
            snap.clone(),
            &full,
            &opts,
            &CursorOptions {
                batch_rows: 4,
                fallback: FallbackPolicy::RejectMaterialization,
                ..Default::default()
            },
        )
        .unwrap();
        let mut out = Vec::new();
        while let Some(batch) = cur.next_batch().unwrap() {
            for i in 0..batch.len() {
                out.push(batch.row(i).unwrap().values().to_vec());
            }
        }
        out
    }

    fn assert_knn_parity(snap: &Arc<Snapshot>, q: &str) -> Vec<Vec<Option<Term>>> {
        let expected = exec_rows(snap, q, false, false);
        let fast_eager = exec_rows(snap, q, true, false);
        let fast_cursor = exec_rows(snap, q, true, true);
        assert_eq!(fast_eager, expected, "eager mismatch for {q}");
        assert_eq!(fast_cursor, expected, "cursor mismatch for {q}");
        expected
    }

    fn find_knn_spec(snap: &Arc<Snapshot>, q: &str) -> Option<SpatialKnnSpec> {
        fn walk(n: &Node) -> Option<SpatialKnnSpec> {
            if let Kind::SpatialKnn(sp) = &n.kind {
                return Some((**sp).clone());
            }
            n.children.iter().find_map(walk)
        }
        let parsed = spargebra::SparqlParser::new()
            .parse_query(&format!("{PFX}{q}"))
            .unwrap();
        let spargebra::Query::Select {
            dataset, pattern, ..
        } = parsed
        else {
            panic!("expected SELECT");
        };
        let mut ctx = Ctx::new(snap.clone());
        ctx.geo.set_op_vertices(snap.geo_op_vertices);
        if let Some(d) = dataset {
            ctx.dataset.default =
                Some(d.default.iter().map(|n| ctx.graph_id(n.as_str())).collect());
            ctx.dataset.named = Some(
                d.named
                    .iter()
                    .flatten()
                    .map(|n| ctx.graph_id(n.as_str()))
                    .collect(),
            );
        }
        let plan = Planner::new(&ctx)
            .plan(&pattern, &ActiveGraph::Default, Vec::new())
            .unwrap();
        walk(&plan)
    }

    fn base_of(snap: &Snapshot) -> Arc<crate::geo::index::GeoBase> {
        snap.geo
            .as_deref()
            .and_then(|v| v.usable())
            .cloned()
            .expect("ready geo base")
    }

    fn load_trig(store: &Store, data: &str) {
        store
            .load(&[Source::from_bytes(
                data.as_bytes().to_vec(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();
    }

    fn make_wgs84_grid(n: usize) -> String {
        let mut ttl = String::from(
            "@prefix ex: <http://example.org/> .\n\
             @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
        );
        for i in 0..n {
            let lon = (i as f64) * 0.01 + 0.01;
            let lat = ((i % 10) as f64) * 0.01;
            if i % 5 == 0 {
                // Mix EPSG:4326 (lat-first WGS 84) with CRS84 to verify both WGS 84 CRSs.
                ttl.push_str(&format!(
                    "ex:p{i} geo:asWKT \"<http://www.opengis.net/def/crs/EPSG/0/4326> POINT({lat:.4} {lon:.4})\"^^geo:wktLiteral .\n"
                ));
            } else {
                ttl.push_str(&format!(
                    "ex:p{i} geo:asWKT \"POINT({lon:.4} {lat:.4})\"^^geo:wktLiteral .\n"
                ));
            }
        }
        ttl
    }

    #[test]
    fn clean_wgs84_reopened_skips_error_scan_and_decodes_zero_base_rows() {
        let dir = tempfile::tempdir().unwrap();
        let data = make_wgs84_grid(400);
        {
            let ds = Store::open(dir.path(), StoreOptions::default()).unwrap();
            load_trig(&ds, &data);
            ds.compact().unwrap();
            let s = ds.enable_geo(GeoConfig::default()).unwrap();
            assert_eq!(s.state, "ready");
        }
        // Reopen from disk so column.spkg + rtree.spkg v4 are mmap'd with 0 decoded bytes.
        let ds = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let status = ds.wait_geo().unwrap();
        assert_eq!(status.state, "ready");
        assert!(status.files.unwrap().opened, "must reopen from v4 files");

        let snap = ds.snapshot();
        let base = base_of(&snap);
        let as_wkt = snap
            .lookup_term(&Term::NamedNode(NamedNode::new_unchecked(
                crate::geo::vocab::AS_WKT,
            )))
            .unwrap();
        let slot = snap.geo.as_deref().unwrap().predicate_slot(as_wkt).unwrap();
        let cert = base.slot_cert(slot).unwrap();
        assert!(cert.is_clean_wgs84());
        assert_eq!(cert.total_in_scope, 400);
        assert_eq!(cert.max_vertices, 1);
        assert_eq!(base.column.decoded_bytes(), 0);

        // Both argument directions eliminate `errors` at plan time and decode zero rows
        // in `rows_without_distance`.
        for q in [
            "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) } ORDER BY ?d ?g LIMIT 3",
            "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(\"POINT(0 0)\"^^geo:wktLiteral, ?w) AS ?d) } ORDER BY ?d ?g LIMIT 3",
        ] {
            let sp = find_knn_spec(&snap, q).expect("SpatialKnn planned");
            assert!(
                !sp.errors,
                "clean WGS84 fast path must set errors=false: {q}"
            );

            // Direct call to `rows_without_distance` with `errors = true` also takes O(1)
            // zero-decode fast path.
            let ctx = Ctx::new(snap.clone());
            let mut forced = sp.clone();
            forced.errors = true;
            let (err_rows, taken) = rows_without_distance(&ctx, &forced, None, |_| {
                panic!("clean WGS84 fast path must not decode geometries");
            })
            .unwrap();
            assert!(err_rows.is_empty() && taken.is_empty());
        }
        assert_eq!(
            base.column.decoded_bytes(),
            0,
            "rows_without_distance fast path must decode 0 bytes"
        );

        // Full query execution (eager + cursor) matches unindexed and decodes only a small
        // nearest subset rather than all 400 geometries. Measure fast-path decoded bytes
        // BEFORE running the unindexed full scan on the same snapshot.
        let q = "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) } ORDER BY ?d ?g LIMIT 3";
        let got_fast = exec_rows(&snap, q, true, false);
        assert_eq!(got_fast.len(), 3);
        let decoded_fast = base.column.decoded_bytes();
        assert!(decoded_fast > 0);
        let got = assert_knn_parity(&snap, q);
        assert_eq!(got_fast, got);
        // Decode all 400 base geometries in a fresh reopen to compare byte footprint.
        drop(snap);
        drop(base);
        drop(ds);
        let ds2 = Store::open(dir.path(), StoreOptions::default()).unwrap();
        ds2.wait_geo().unwrap();
        let snap2 = ds2.snapshot();
        let base2 = base_of(&snap2);
        let _ = exec_rows(&snap2, q, false, false);
        let decoded_full = base2.column.decoded_bytes();
        assert!(
            decoded_fast < decoded_full / 3,
            "fast path decoded {decoded_fast} bytes vs full scan {decoded_full} bytes"
        );

        // Tampering with rtree.spkg version (v3 or v5) or slot_certs cleanly refuses and rebuilds.
        let rtree_path =
            persist::dir_of(snap2.generation.dir.as_ref().unwrap()).join(persist::RTREE_FILE);
        drop(snap2);
        drop(base2);
        drop(ds2);
        for bad_ver in [3u32, persist::FILE_VERSION + 1] {
            let mut raw = std::fs::read(&rtree_path).unwrap();
            let mut h = Header::decode(&raw).unwrap();
            h.version = bad_ver;
            raw[..persist::HEADER_BYTES].copy_from_slice(&h.encode());
            std::fs::write(&rtree_path, raw).unwrap();
            let ds3 = Store::open(dir.path(), StoreOptions::default()).unwrap();
            let st3 = ds3.wait_geo().unwrap();
            assert_eq!(st3.state, "ready");
            assert!(
                !st3.files.unwrap().opened,
                "version {bad_ver} must be refused and rebuilt"
            );
            assert_eq!(assert_knn_parity(&ds3.snapshot(), q), got);
        }
    }

    #[test]
    fn error_ahead_of_k_valid_in_each_argument_direction() {
        // Case 1 (asymmetric w_first=true failure): EPSG:3857 point + WGS84 points with
        // query constant at the North Pole (latitude 90°N, outside Web Mercator's domain).
        // - `geof:metricDistance(?w, POINT(0 90))` (`w_first=true`): transforms query into
        //   EPSG:3857 -> FAILS -> ex:merc MUST sort FIRST ahead of k-1 valid WGS84 rows!
        // - `geof:metricDistance(POINT(0 90), ?w)` (`w_first=false`): transforms EPSG:3857
        //   point into CRS84 -> SUCCEEDS -> no error row!
        let mut ttl = make_wgs84_grid(40);
        ttl.push_str(
            "ex:merc geo:asWKT \"<http://www.opengis.net/def/crs/EPSG/0/3857> POINT(0 0)\"^^geo:wktLiteral .\n",
        );
        let store = Store::in_memory(StoreOptions::default());
        load_trig(&store, &ttl);
        store.enable_geo(GeoConfig::default()).unwrap();
        let snap = store.snapshot();

        let q_w_first = "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(0 90)\"^^geo:wktLiteral) AS ?d) } ORDER BY ?d ?g LIMIT 3";
        let sp = find_knn_spec(&snap, q_w_first).expect("SpatialKnn");
        assert!(
            sp.errors,
            "mixed EPSG:3857 slot must not use WGS84 fast path"
        );
        let rows_w_first = assert_knn_parity(&snap, q_w_first);
        assert_eq!(rows_w_first.len(), 3);
        assert_eq!(
            rows_w_first[0][0],
            Some(Term::NamedNode(NamedNode::new_unchecked(
                "http://example.org/merc"
            )))
        );
        assert_eq!(
            rows_w_first[0][1], None,
            "transform failure must sort first as UNDEF"
        );
        assert!(rows_w_first[1][1].is_some() && rows_w_first[2][1].is_some());

        let q_q_first = "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(\"POINT(0 90)\"^^geo:wktLiteral, ?w) AS ?d) } ORDER BY ?d ?g LIMIT 3";
        let rows_q_first = assert_knn_parity(&snap, q_q_first);
        assert_eq!(rows_q_first.len(), 3);
        assert!(
            rows_q_first.iter().all(|r| r[1].is_some()),
            "w_first=false transforms EPSG:3857 POINT(0 0) into CRS84 cleanly: {rows_q_first:?}"
        );

        // Case 2 (asymmetric w_first=false failure): off-domain UTM 31N point
        // `POINT(10000000000 0)` overflows `tm::inverse` (UTM -> CRS84 returns None),
        // while query `POINT(3 0)` succeeds `from_lonlat` (CRS84 -> UTM 31N)!
        let mut ttl2 = make_wgs84_grid(40);
        ttl2.push_str(
            "ex:utm_bad geo:asWKT \"<http://www.opengis.net/def/crs/EPSG/0/32631> POINT(10000000000 0)\"^^geo:wktLiteral .\n",
        );
        let store2 = Store::in_memory(StoreOptions::default());
        load_trig(&store2, &ttl2);
        store2.enable_geo(GeoConfig::default()).unwrap();
        let snap2 = store2.snapshot();

        let q2_q_first = "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(\"POINT(3 0)\"^^geo:wktLiteral, ?w) AS ?d) } ORDER BY ?d ?g LIMIT 3";
        let rows2_q_first = assert_knn_parity(&snap2, q2_q_first);
        assert_eq!(rows2_q_first.len(), 3);
        assert_eq!(
            rows2_q_first[0][0],
            Some(Term::NamedNode(NamedNode::new_unchecked(
                "http://example.org/utm_bad"
            )))
        );
        assert_eq!(
            rows2_q_first[0][1], None,
            "off-domain UTM inverse transform failure must sort first in w_first=false"
        );
        assert!(rows2_q_first[1][1].is_some() && rows2_q_first[2][1].is_some());

        let q2_w_first = "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(3 0)\"^^geo:wktLiteral) AS ?d) } ORDER BY ?d ?g LIMIT 3";
        let rows2_w_first = assert_knn_parity(&snap2, q2_w_first);
        assert_eq!(rows2_w_first.len(), 3);
        assert!(
            rows2_w_first.iter().all(|r| r[1].is_some()),
            "w_first=true transforms POINT(3 0) into UTM 31N cleanly: {rows2_w_first:?}"
        );

        // Case 3 (error in BOTH directions): malformed / unknown-CRS literal ahead of k valid rows.
        let mut ttl3 = make_wgs84_grid(40);
        ttl3.push_str("ex:bad_wkt geo:asWKT \"POINT(1)\"^^geo:wktLiteral .\n");
        let store3 = Store::in_memory(StoreOptions::default());
        load_trig(&store3, &ttl3);
        store3.enable_geo(GeoConfig::default()).unwrap();
        let snap3 = store3.snapshot();
        for q in [
            "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) } ORDER BY ?d ?g LIMIT 3",
            "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(\"POINT(0 0)\"^^geo:wktLiteral, ?w) AS ?d) } ORDER BY ?d ?g LIMIT 3",
        ] {
            let rows3 = assert_knn_parity(&snap3, q);
            assert_eq!(rows3.len(), 3);
            assert_eq!(
                rows3[0][0],
                Some(Term::NamedNode(NamedNode::new_unchecked(
                    "http://example.org/bad_wkt"
                )))
            );
            assert_eq!(rows3[0][1], None);
        }
    }

    #[test]
    fn non_literal_and_non_geom_objects_on_same_predicate_disable_fast_path() {
        // Test every non-geometry object kind on `geo:asWKT`: inline integer (non-vocab!),
        // IRI (`Slot::Other`), blank node, and plain string literal (`Slot::Other`).
        let cases = [
            ("inline_int", "ex:bad geo:asWKT 42 .\n"),
            ("iri", "ex:bad geo:asWKT ex:notAGeometry .\n"),
            ("bnode", "ex:bad geo:asWKT _:b1 .\n"),
            ("plain_string", "ex:bad geo:asWKT \"hello\" .\n"),
        ];
        for (label, extra) in cases {
            let mut ttl = make_wgs84_grid(30);
            ttl.push_str(extra);
            let dir = tempfile::tempdir().unwrap();
            {
                let ds = Store::open(dir.path(), StoreOptions::default()).unwrap();
                load_trig(&ds, &ttl);
                ds.compact().unwrap();
                ds.enable_geo(GeoConfig::default()).unwrap();
            }
            let ds = Store::open(dir.path(), StoreOptions::default()).unwrap();
            ds.wait_geo().unwrap();
            let snap = ds.snapshot();
            let base = base_of(&snap);
            let as_wkt = snap
                .lookup_term(&Term::NamedNode(NamedNode::new_unchecked(
                    crate::geo::vocab::AS_WKT,
                )))
                .unwrap();
            let slot = snap.geo.as_deref().unwrap().predicate_slot(as_wkt).unwrap();
            assert!(
                !base.slot_cert(slot).unwrap().is_clean_wgs84(),
                "{label}: slot cert must be uncertified"
            );
            for q in [
                "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) } ORDER BY ?d ?g LIMIT 3",
                "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(\"POINT(0 0)\"^^geo:wktLiteral, ?w) AS ?d) } ORDER BY ?d ?g LIMIT 3",
            ] {
                let sp = find_knn_spec(&snap, q).expect("SpatialKnn");
                assert!(sp.errors, "{label}: errors must stay true");
                let rows = assert_knn_parity(&snap, q);
                assert_eq!(rows.len(), 3, "{label}");
                assert_eq!(
                    rows[0][0],
                    Some(Term::NamedNode(NamedNode::new_unchecked(
                        "http://example.org/bad"
                    ))),
                    "{label}: error row must sort first"
                );
                assert_eq!(rows[0][1], None, "{label}");
            }
        }

        // Per-slot isolation: a non-literal on `geo:asGeoJSON` must NOT taint `geo:asWKT`.
        let mut ttl = make_wgs84_grid(20);
        ttl.push_str("ex:badJson geo:asGeoJSON 99 .\n");
        let store = Store::in_memory(StoreOptions::default());
        load_trig(&store, &ttl);
        store.compact().unwrap();
        store.enable_geo(GeoConfig::default()).unwrap();
        let snap = store.snapshot();
        let q = "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) } ORDER BY ?d ?g LIMIT 3";
        let sp = find_knn_spec(&snap, q).expect("SpatialKnn");
        assert!(
            !sp.errors,
            "dirty geo:asGeoJSON must not prevent geo:asWKT fast path"
        );
        assert_knn_parity(&snap, q);
    }

    #[test]
    fn merged_graphs_delta_insertions_deletions_and_mask_reconciliation() {
        let dir = tempfile::tempdir().unwrap();
        let mut trig = String::from(
            "@prefix ex: <http://example.org/> .\n\
             @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
        );
        trig.push_str("ex:g1 {\n");
        for i in 0..80 {
            let lon = (i as f64) * 0.02 + 0.1;
            trig.push_str(&format!(
                "  ex:p{i} geo:asWKT \"POINT({lon:.4} 0)\"^^geo:wktLiteral .\n"
            ));
        }
        trig.push_str("  ex:shared geo:asWKT \"POINT(0.05 0)\"^^geo:wktLiteral .\n}\n");
        trig.push_str("ex:g2 {\n");
        trig.push_str("  ex:shared geo:asWKT \"POINT(0.05 0)\"^^geo:wktLiteral .\n");
        for i in 80..120 {
            let lon = (i as f64) * 0.02 + 0.1;
            trig.push_str(&format!(
                "  ex:p{i} geo:asWKT \"POINT({lon:.4} 0)\"^^geo:wktLiteral .\n"
            ));
        }
        trig.push_str("}\n");

        {
            let ds = Store::open(dir.path(), StoreOptions::default()).unwrap();
            load_trig(&ds, &trig);
            ds.compact().unwrap();
            ds.enable_geo(GeoConfig::default()).unwrap();
        }
        let ds = Store::open(dir.path(), StoreOptions::default()).unwrap();
        ds.wait_geo().unwrap();

        // 1. Clean merged default graph (`FROM ex:g1 FROM ex:g2`, dedup=true): fast path engages.
        let q_merged = "SELECT ?g ?d FROM ex:g1 FROM ex:g2 \
            { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) } \
            ORDER BY ?d ?g LIMIT 3";
        let snap0 = ds.snapshot();
        let sp0 = find_knn_spec(&snap0, q_merged).expect("SpatialKnn merged");
        assert!(
            sp0.scan.dedup,
            "merged FROM graphs must set scan.dedup=true"
        );
        assert!(
            !sp0.errors,
            "clean merged graph must eliminate errors at plan time"
        );
        let rows0 = assert_knn_parity(&snap0, q_merged);
        assert_eq!(rows0.len(), 3);
        assert_eq!(
            rows0[0][0],
            Some(Term::NamedNode(NamedNode::new_unchecked(
                "http://example.org/shared"
            )))
        );
        // `ex:shared` must appear once despite existing in both ex:g1 and ex:g2.
        assert_ne!(rows0[1][0], rows0[0][0]);

        // 2. Delta deletion of nearest base row (`ex:shared` from both graphs): base stays clean.
        ds.update(
            "PREFIX ex: <http://example.org/> PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
             DELETE DATA { \
               GRAPH ex:g1 { ex:shared geo:asWKT \"POINT(0.05 0)\"^^geo:wktLiteral } \
               GRAPH ex:g2 { ex:shared geo:asWKT \"POINT(0.05 0)\"^^geo:wktLiteral } \
             }",
        )
        .unwrap();
        let snap1 = ds.snapshot();
        let sp1 = find_knn_spec(&snap1, q_merged).expect("SpatialKnn after delete");
        assert!(
            sp1.scan.dedup,
            "merged FROM graphs must set scan.dedup=true"
        );
        assert!(
            !sp1.errors,
            "pure base deletion with no delta inserts keeps fast path"
        );
        let rows1 = assert_knn_parity(&snap1, q_merged);
        assert_eq!(
            rows1[0][0],
            Some(Term::NamedNode(NamedNode::new_unchecked(
                "http://example.org/p0"
            )))
        );

        // 3. Reopen fresh to measure 0 base decodes during delta-only error scan!
        drop(snap0);
        drop(snap1);
        drop(ds);
        let ds = Store::open(dir.path(), StoreOptions::default()).unwrap();
        ds.wait_geo().unwrap();
        let base_before = base_of(&ds.snapshot());
        assert_eq!(base_before.column.decoded_bytes(), 0);

        // Insert a valid closer WGS84 point into delta.
        ds.update(
            "PREFIX ex: <http://example.org/> PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
             INSERT DATA { GRAPH ex:g1 { ex:near_delta geo:asWKT \"POINT(0.01 0)\"^^geo:wktLiteral } }",
        )
        .unwrap();
        let snap2 = ds.snapshot();
        let sp2 = find_knn_spec(&snap2, q_merged).expect("SpatialKnn with valid delta");
        assert!(
            sp2.scan.dedup,
            "merged FROM graphs must set scan.dedup=true"
        );
        assert!(
            sp2.errors,
            "non-empty delta.ins runs delta-only error check"
        );
        let ctx2 = Ctx::new(snap2.clone());
        let (err2, taken2) = rows_without_distance(&ctx2, &sp2, None, |_| {
            panic!("valid WGS84 delta row must not decode geometries");
        })
        .unwrap();
        assert!(err2.is_empty() && taken2.is_empty());
        assert_eq!(
            base_of(&snap2).column.decoded_bytes(),
            0,
            "delta-only error scan must decode 0 base geometries"
        );
        let rows2 = assert_knn_parity(&snap2, q_merged);
        assert_eq!(
            rows2[0][0],
            Some(Term::NamedNode(NamedNode::new_unchecked(
                "http://example.org/near_delta"
            )))
        );

        // 4. Insert a duplicate non-literal error (`42`) into BOTH ex:g1 and ex:g2 via delta!
        ds.update(
            "PREFIX ex: <http://example.org/> PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
             INSERT DATA { \
               GRAPH ex:g1 { ex:bad_delta a ex:Hidden ; geo:asWKT 42 } \
               GRAPH ex:g2 { ex:bad_delta geo:asWKT 42 } \
             }",
        )
        .unwrap();
        let snap3 = ds.snapshot();
        let rows3 = assert_knn_parity(&snap3, q_merged);
        assert_eq!(rows3.len(), 3);
        assert_eq!(
            rows3[0][0],
            Some(Term::NamedNode(NamedNode::new_unchecked(
                "http://example.org/bad_delta"
            )))
        );
        assert_eq!(rows3[0][1], None);
        // Must be deduplicated to ONE error row across ex:g1 and ex:g2, followed by valid rows!
        assert_eq!(
            rows3[1][0],
            Some(Term::NamedNode(NamedNode::new_unchecked(
                "http://example.org/near_delta"
            )))
        );
        assert!(rows3[1][1].is_some() && rows3[2][1].is_some());

        // 5. Triple access mask hiding `ex:Hidden` (`ex:bad_delta`) reconciles via `snap.delta.ins`!
        let mut policy = crate::access::GraphAccess::all();
        let rules = crate::access::TripleRules {
            rules: vec![crate::access::Rule {
                protection: Arc::new(crate::access::Protection {
                    name: "hide-bad".into(),
                    predicates: Some(vec![crate::geo::vocab::AS_WKT.into()]),
                    classes: Some(vec!["http://example.org/Hidden".into()]),
                    subclasses: false,
                    graphs: None,
                    pattern: None,
                    prefixes: Default::default(),
                    hide_inferences: false,
                }),
                read: crate::access::Graphs::none(),
                write: crate::access::Graphs::All,
            }],
            caller: crate::access::Caller::default(),
            limits: crate::access::Limits::default(),
        };
        policy.triples = Some(Arc::new(rules));
        let masked = policy.masked(&snap3).unwrap();
        let rows_masked = assert_knn_parity(&masked, q_merged);
        assert_eq!(rows_masked.len(), 3);
        assert_eq!(
            rows_masked[0][0],
            Some(Term::NamedNode(NamedNode::new_unchecked(
                "http://example.org/near_delta"
            )))
        );
        assert!(rows_masked.iter().all(|r| r[1].is_some()));

        // 6. Deleting the delta error rows restores clean results.
        ds.update(
            "PREFIX ex: <http://example.org/> PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
             DELETE DATA { \
               GRAPH ex:g1 { ex:bad_delta geo:asWKT 42 } \
               GRAPH ex:g2 { ex:bad_delta geo:asWKT 42 } \
             }",
        )
        .unwrap();
        let snap4 = ds.snapshot();
        let rows4 = assert_knn_parity(&snap4, q_merged);
        assert_eq!(rows4, rows2);
    }

    #[test]
    fn operation_limit_boundaries_in_base_and_delta() {
        let mut ttl = make_wgs84_grid(30);
        // Add a 5-vertex WGS 84 linestring far away from POINT(0 0).
        ttl.push_str(
            "ex:line5 geo:asWKT \"LINESTRING(50 0, 51 0, 52 0, 53 0, 54 0)\"^^geo:wktLiteral .\n",
        );

        // Boundary 1: op_vertices = 6 (5 + 1 == 6 <= 6) -> fast path ENGAGES!
        let store_ok = Store::in_memory(StoreOptions {
            geo_op_vertices: 6,
            ..StoreOptions::default()
        });
        load_trig(&store_ok, &ttl);
        store_ok.compact().unwrap();
        store_ok.enable_geo(GeoConfig::default()).unwrap();
        let snap_ok = store_ok.snapshot();
        for q in [
            "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) } ORDER BY ?d ?g LIMIT 3",
            "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(\"POINT(0 0)\"^^geo:wktLiteral, ?w) AS ?d) } ORDER BY ?d ?g LIMIT 3",
        ] {
            let sp = find_knn_spec(&snap_ok, q).expect("SpatialKnn at exact boundary");
            assert!(
                !sp.errors,
                "max_vertices(5) + q.vertices(1) == op_vertices(6) must use fast path"
            );
            let rows = assert_knn_parity(&snap_ok, q);
            assert_eq!(rows.len(), 3);
            assert!(rows.iter().all(|r| r[1].is_some()));
        }

        // Boundary 2: op_vertices = 5 (5 + 1 == 6 > 5) -> fast path REFUSES, ex:line5 sorts FIRST!
        let store_over = Store::in_memory(StoreOptions {
            geo_op_vertices: 5,
            ..StoreOptions::default()
        });
        load_trig(&store_over, &ttl);
        store_over.compact().unwrap();
        store_over.enable_geo(GeoConfig::default()).unwrap();
        let snap_over = store_over.snapshot();
        for q in [
            "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) } ORDER BY ?d ?g LIMIT 3",
            "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(\"POINT(0 0)\"^^geo:wktLiteral, ?w) AS ?d) } ORDER BY ?d ?g LIMIT 3",
        ] {
            let sp = find_knn_spec(&snap_over, q).expect("SpatialKnn over boundary");
            assert!(
                sp.errors,
                "max_vertices(5) + q.vertices(1) > op_vertices(5) must fall back"
            );
            let rows = assert_knn_parity(&snap_over, q);
            assert_eq!(rows.len(), 3);
            assert_eq!(
                rows[0][0],
                Some(Term::NamedNode(NamedNode::new_unchecked(
                    "http://example.org/line5"
                )))
            );
            assert_eq!(
                rows[0][1], None,
                "oversized geometry must sort first as UNDEF"
            );
            assert!(rows[1][1].is_some() && rows[2][1].is_some());
        }

        // Boundary 3: clean 1-vertex base + oversized 5-vertex delta geometry under op_vertices = 5.
        let store_delta = Store::in_memory(StoreOptions {
            geo_op_vertices: 5,
            ..StoreOptions::default()
        });
        load_trig(&store_delta, &make_wgs84_grid(30));
        store_delta.compact().unwrap();
        store_delta.enable_geo(GeoConfig::default()).unwrap();
        store_delta
            .update(
                "PREFIX ex: <http://example.org/> PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
                 INSERT DATA { ex:delta_line5 geo:asWKT \"LINESTRING(50 0, 51 0, 52 0, 53 0, 54 0)\"^^geo:wktLiteral }",
            )
            .unwrap();
        let snap_delta = store_delta.snapshot();
        for q in [
            "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(0 0)\"^^geo:wktLiteral) AS ?d) } ORDER BY ?d ?g LIMIT 3",
            "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(\"POINT(0 0)\"^^geo:wktLiteral, ?w) AS ?d) } ORDER BY ?d ?g LIMIT 3",
        ] {
            let rows = assert_knn_parity(&snap_delta, q);
            assert_eq!(rows.len(), 3);
            assert_eq!(
                rows[0][0],
                Some(Term::NamedNode(NamedNode::new_unchecked(
                    "http://example.org/delta_line5"
                )))
            );
            assert_eq!(rows[0][1], None);
            assert!(rows[1][1].is_some() && rows[2][1].is_some());
        }
    }

    #[test]
    fn scan_proven_error_free_rejects_unindexed_and_non_wgs84_query() {
        let store = Store::in_memory(StoreOptions::default());
        load_trig(&store, &make_wgs84_grid(10));
        store.compact().unwrap();
        store.enable_geo(GeoConfig::default()).unwrap();
        let snap = store.snapshot();
        let pred = snap
            .lookup_term(&Term::NamedNode(NamedNode::new_unchecked(
                crate::geo::vocab::AS_WKT,
            )))
            .unwrap();
        let order = Perm::Pso.order();
        let col = |c| order.iter().position(|&x| x == c).unwrap();
        let scan = ScanSpec {
            perm: Perm::Pso,
            prefix: vec![pred.0],
            cols: vec![(col(S), 0), (col(O), 1)],
            eqs: Vec::new(),
            graph: GraphFilter::Default,
            graph_col: col(G),
            dedup: false,
            src: None,
        };
        let ctx = Ctx::new(snap.clone());
        let wgs84_q = super::super::parse("POINT(0 0)", super::super::WKT_LITERAL).unwrap();
        assert!(
            scan_proven_error_free_wgs84(&ctx, &scan, pred, &wgs84_q, &GraphFilter::Default)
                .unwrap()
        );
        // Empty query geometry is rejected.
        let empty_q = super::super::parse("POINT EMPTY", super::super::WKT_LITERAL).unwrap();
        assert!(
            !scan_proven_error_free_wgs84(&ctx, &scan, pred, &empty_q, &GraphFilter::Default)
                .unwrap()
        );
        // Projected query geometry is rejected.
        let proj_q = super::super::parse(
            "<http://www.opengis.net/def/crs/EPSG/0/3857> POINT(0 0)",
            super::super::WKT_LITERAL,
        )
        .unwrap();
        assert!(
            !scan_proven_error_free_wgs84(&ctx, &scan, pred, &proj_q, &GraphFilter::Default)
                .unwrap()
        );
        // Out-of-bounds WGS 84 query geometry (latitude > 90°, longitude > 180°, or a
        // polygon whose interior ring exceeds ±90° even though its exterior is in-bounds)
        // is rejected.
        for bad_wkt in [
            "POINT(0 91)",
            "POINT(0 -91)",
            "POINT(181 0)",
            "POINT(-181 0)",
            "POLYGON ((0 75, 1 75, 1 76, 0 76, 0 75), (60 91, 60 92, 61 92, 61 91, 60 91))",
        ] {
            let bad_q = super::super::parse(bad_wkt, super::super::WKT_LITERAL).unwrap();
            assert!(
                !scan_proven_error_free_wgs84(&ctx, &scan, pred, &bad_q, &GraphFilter::Default)
                    .unwrap(),
                "out-of-bounds query {bad_wkt} must not use fast path"
            );
        }
        // Non-WGS84 geographic query geometry (NAD83 EPSG:4269 under geo-epsg) is rejected.
        #[cfg(feature = "geo-epsg")]
        {
            let nad83_q = super::super::parse(
                "<http://www.opengis.net/def/crs/EPSG/0/4269> POINT(40 -105)",
                super::super::WKT_LITERAL,
            )
            .unwrap();
            assert!(
                nad83_q
                    .crs
                    .known()
                    .is_some_and(|c| c.is_geographic() && !c.is_wgs84())
            );
            assert!(
                !scan_proven_error_free_wgs84(&ctx, &scan, pred, &nad83_q, &GraphFilter::Default)
                    .unwrap()
            );
        }
    }

    #[test]
    fn out_of_range_wgs84_coordinates_not_certified_and_sort_first() {
        // Exact regression fixtures: POINT(0 75), 130 nearby valid WGS 84 points, and:
        // 1. A distant MULTIPOINT containing out-of-range latitudes 91°, 92°, 93°.
        // 2. A distant POLYGON whose exterior ring is in-bounds ([60..61, 0..1]) while
        //    its interior ring has out-of-range latitudes 91°, 92° (which `geo::BoundingRect`
        //    omits from `bbox84()`).
        // Both produce non-finite geodesic distances (unbound `?d`), which must sort first
        // under `ORDER BY ?d LIMIT 1` in both argument directions on reopened bases and deltas.
        let mut clean_ttl = String::from(
            "@prefix ex: <http://example.org/> .\n\
             @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
        );
        for i in 0..130 {
            let lon = (i as f64) * 0.005;
            let lat = 75.0 + ((i % 10) as f64) * 0.005;
            clean_ttl.push_str(&format!(
                "ex:near{i} geo:asWKT \"POINT({lon:.4} {lat:.4})\"^^geo:wktLiteral .\n"
            ));
        }

        let cases = [
            (
                "multipoint",
                "MULTIPOINT ((60 91), (60 92), (60 93), (60 0))",
            ),
            (
                "polygon_interior_ring",
                "POLYGON ((60 0, 61 0, 61 1, 60 1, 60 0), (60 91, 60 92, 61 92, 61 91, 60 91))",
            ),
        ];

        for (label, bad_wkt) in cases {
            let mut ttl = clean_ttl.clone();
            ttl.push_str(&format!(
                "ex:bad_lat geo:asWKT \"{bad_wkt}\"^^geo:wktLiteral .\n"
            ));

            let dir = tempfile::tempdir().unwrap();
            {
                let ds = Store::open(dir.path(), StoreOptions::default()).unwrap();
                load_trig(&ds, &ttl);
                ds.compact().unwrap();
                ds.enable_geo(GeoConfig::default()).unwrap();
            }
            let ds = Store::open(dir.path(), StoreOptions::default()).unwrap();
            ds.wait_geo().unwrap();
            let snap = ds.snapshot();

            let as_wkt = snap
                .lookup_term(&Term::NamedNode(NamedNode::new_unchecked(
                    crate::geo::vocab::AS_WKT,
                )))
                .unwrap();
            let slot = snap.geo.as_deref().unwrap().predicate_slot(as_wkt).unwrap();
            assert!(
                !base_of(&snap).slot_cert(slot).unwrap().is_clean_wgs84(),
                "{label}: slot containing out-of-range WGS 84 coords must not be certified"
            );

            for q in [
                "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(0 75)\"^^geo:wktLiteral) AS ?d) } ORDER BY ?d ?g LIMIT 1",
                "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(\"POINT(0 75)\"^^geo:wktLiteral, ?w) AS ?d) } ORDER BY ?d ?g LIMIT 1",
            ] {
                let sp = find_knn_spec(&snap, q).expect("SpatialKnn");
                assert!(
                    sp.errors,
                    "{label}: out-of-range WGS 84 geometry must keep errors=true: {q}"
                );
                let rows = assert_knn_parity(&snap, q);
                assert_eq!(rows.len(), 1, "{label}: {q}");
                assert_eq!(
                    rows[0][0],
                    Some(Term::NamedNode(NamedNode::new_unchecked(
                        "http://example.org/bad_lat"
                    ))),
                    "{label}: out-of-range latitude row with non-finite distance must sort first: {q}"
                );
                assert_eq!(
                    rows[0][1], None,
                    "{label}: distance must be unbound (error): {q}"
                );
            }

            // Also verify inserting the same out-of-range geometry via delta on a clean base
            // is caught by the delta-only error scan (both entry shortcut and Measurable).
            let store_delta = Store::in_memory(StoreOptions::default());
            load_trig(&store_delta, &clean_ttl);
            store_delta.enable_geo(GeoConfig::default()).unwrap();
            store_delta
                .update(&format!(
                    "PREFIX ex: <http://example.org/> PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
                     INSERT DATA {{ ex:delta_bad_lat geo:asWKT \"{bad_wkt}\"^^geo:wktLiteral }}"
                ))
                .unwrap();
            let snap_delta = store_delta.snapshot();
            for q in [
                "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"POINT(0 75)\"^^geo:wktLiteral) AS ?d) } ORDER BY ?d ?g LIMIT 1",
                "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(\"POINT(0 75)\"^^geo:wktLiteral, ?w) AS ?d) } ORDER BY ?d ?g LIMIT 1",
            ] {
                let rows = assert_knn_parity(&snap_delta, q);
                assert_eq!(rows.len(), 1, "{label} delta: {q}");
                assert_eq!(
                    rows[0][0],
                    Some(Term::NamedNode(NamedNode::new_unchecked(
                        "http://example.org/delta_bad_lat"
                    ))),
                    "{label}: delta out-of-range latitude row must sort first: {q}"
                );
                assert_eq!(rows[0][1], None, "{label} delta: {q}");
            }
        }
    }

    #[cfg(feature = "geo-epsg")]
    #[test]
    fn mixed_crs_measurable_caches_transformed_query_and_avoids_retransform() {
        let q = Arc::new(
            super::super::parse(
                "<http://www.opengis.net/def/crs/EPSG/0/4269> POINT(40 -105)",
                super::super::WKT_LITERAL,
            )
            .unwrap(),
        );
        let mut m = Measurable {
            q: &q,
            q_wgs84: false,
            q_in_bounds: false,
            q_as_wgs84: None,
            q_as_wgs84_bytes: 0,
            w_first: false,
            op_vertices: 1000,
            model: DistanceModel::Geodesic,
            metres_per_unit: 1.0,
            crs: FxHashMap::default(),
        };
        let merc = super::super::parse(
            "<http://www.opengis.net/def/crs/EPSG/0/3857> POINT(1000 2000)",
            super::super::WKT_LITERAL,
        )
        .unwrap();
        let nad83 = super::super::parse(
            "<http://www.opengis.net/def/crs/EPSG/0/4269> POINT(41 -104)",
            super::super::WKT_LITERAL,
        )
        .unwrap();
        let crs84 = super::super::parse("POINT(-105 40)", super::super::WKT_LITERAL).unwrap();
        let mut admitted = Vec::new();
        assert!(m.q_as_wgs84.is_none());
        assert_eq!(m.retained_bytes(), 0);
        assert!(
            m.measurable(&merc, &mut |b| {
                admitted.push(b);
                Ok(())
            })
            .unwrap()
        );
        assert_eq!(admitted, vec![q.mem_size() as u64]);
        assert!(m.retained_bytes() > 0);
        assert!(matches!(m.q_as_wgs84, Some(Some((_, true)))));
        assert!(
            m.measurable(&nad83, &mut |b| {
                admitted.push(b);
                Ok(())
            })
            .unwrap()
        );
        assert!(
            m.measurable(&crs84, &mut |b| {
                admitted.push(b);
                Ok(())
            })
            .unwrap()
        );
        // Cached after first transform: no further admission calls.
        assert_eq!(admitted.len(), 1);

        // End-to-end mixed-CRS query parity in both argument directions.
        let mut ttl = make_wgs84_grid(30);
        ttl.push_str(
            "ex:merc geo:asWKT \"<http://www.opengis.net/def/crs/EPSG/0/3857> POINT(1000 2000)\"^^geo:wktLiteral .\n\
             ex:nad83 geo:asWKT \"<http://www.opengis.net/def/crs/EPSG/0/4269> POINT(40 -105)\"^^geo:wktLiteral .\n",
        );
        let store = Store::in_memory(StoreOptions::default());
        load_trig(&store, &ttl);
        store.enable_geo(GeoConfig::default()).unwrap();
        let snap = store.snapshot();
        for q_str in [
            "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(\"<http://www.opengis.net/def/crs/EPSG/0/4269> POINT(40 -105)\"^^geo:wktLiteral, ?w) AS ?d) } ORDER BY ?d ?g LIMIT 3",
            "SELECT ?g ?d { ?g geo:asWKT ?w BIND(geof:metricDistance(?w, \"<http://www.opengis.net/def/crs/EPSG/0/4269> POINT(40 -105)\"^^geo:wktLiteral) AS ?d) } ORDER BY ?d ?g LIMIT 3",
        ] {
            let rows = assert_knn_parity(&snap, q_str);
            assert_eq!(rows.len(), 3, "{q_str}");
            assert!(rows.iter().all(|r| r[1].is_some()), "{q_str}: {rows:?}");
        }
    }

    #[cfg(feature = "geo-epsg")]
    #[test]
    fn mixed_crs_q_as_wgs84_is_charged_and_propagates_admission_error() {
        use crate::error::{Budget, BudgetKind, Error};

        let budget_err = |limit, requested| {
            Error::BudgetExceeded(Budget {
                kind: BudgetKind::Memory,
                limit,
                requested,
            })
        };

        // Build a large NAD83 linestring so `q.mem_size()` is well above container overhead.
        let pts: Vec<String> = (0..600)
            .map(|i| format!("{} {}", 40.0 + f64::from(i) * 0.0001, -105.0))
            .collect();
        let wkt = format!(
            "<http://www.opengis.net/def/crs/EPSG/0/4269> LINESTRING({})",
            pts.join(", ")
        );
        let q = Arc::new(super::super::parse(&wkt, super::super::WKT_LITERAL).unwrap());
        let q_bytes = q.mem_size() as u64;
        assert!(q_bytes > 8000, "expected large q_bytes, got {q_bytes}");

        // 1. Unit check: failing admission before transforming `q` propagates as an error
        //    and leaves `q_as_wgs84` unpopulated with zero retained bytes.
        let crs84 = super::super::parse("POINT(-105 40)", super::super::WKT_LITERAL).unwrap();
        let mut m = Measurable {
            q: &q,
            q_wgs84: false,
            q_in_bounds: false,
            q_as_wgs84: None,
            q_as_wgs84_bytes: 0,
            w_first: false,
            op_vertices: 2000,
            model: DistanceModel::Geodesic,
            metres_per_unit: 1.0,
            crs: FxHashMap::default(),
        };
        let err = m
            .measurable(&crs84, &mut |b| Err(budget_err(1024, b)))
            .unwrap_err();
        assert!(matches!(err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Memory));
        assert!(m.q_as_wgs84.is_none());
        assert_eq!(m.retained_bytes(), 0);

        // 2. Unit check: if `in_crs(q, CRS84)` fails, the pre-reserved credit is released back to 0.
        let bad_utm = Arc::new(
            super::super::parse(
                "<http://www.opengis.net/def/crs/EPSG/0/32610> POINT(10000000000 0)",
                super::super::WKT_LITERAL,
            )
            .unwrap(),
        );
        let mut m_bad = Measurable {
            q: &bad_utm,
            q_wgs84: false,
            q_in_bounds: false,
            q_as_wgs84: None,
            q_as_wgs84_bytes: 0,
            w_first: true,
            op_vertices: 2000,
            model: DistanceModel::Geodesic,
            metres_per_unit: 1.0,
            crs: FxHashMap::default(),
        };
        let mut seen_bad = Vec::new();
        assert!(
            !m_bad
                .measurable(&crs84, &mut |b| {
                    seen_bad.push(b);
                    Ok(())
                })
                .unwrap()
        );
        assert_eq!(seen_bad, vec![bad_utm.mem_size() as u64, 0]);
        assert_eq!(m_bad.retained_bytes(), 0);

        // 3. End-to-end `rows_without_distance_charged`: verifies `q_as_wgs84` is included
        //    in scan admission while `Measurable` is live, released when `Measurable` drops,
        //    and rejects the scan when the admission cap is below `q_bytes`.
        let ttl = "@prefix ex: <http://example.org/> .\n\
                   @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n\
                   ex:a geo:asWKT \"POINT(-105 40)\"^^geo:wktLiteral .\n\
                   ex:b geo:asWKT \"POINT(-104 41)\"^^geo:wktLiteral .\n";
        let store = Store::in_memory(StoreOptions::default());
        load_trig(&store, ttl);
        store.enable_geo(GeoConfig::default()).unwrap();
        let snap = store.snapshot();
        let query = format!(
            "SELECT ?g ?d {{ ?g geo:asWKT ?w BIND(geof:metricDistance(\"{wkt}\"^^geo:wktLiteral, ?w) AS ?d) }} ORDER BY ?d ?g LIMIT 2"
        );
        let spec = find_knn_spec(&snap, &query).expect("expected SpatialKnnSpec");
        let ctx = Ctx::new(snap);

        let mut history = Vec::new();
        let (rows, taken) = rows_without_distance_charged(&ctx, &spec, None, &mut |b| {
            history.push(b);
            Ok(())
        })
        .unwrap();
        assert!(rows.is_empty());
        assert!(taken.is_empty());
        let peak = history.iter().copied().max().unwrap_or(0);
        let final_charge = history.last().copied().unwrap_or(0);
        assert!(
            peak >= q_bytes,
            "scan admission must reserve q_as_wgs84 ({q_bytes} B); history={history:?}"
        );
        assert!(
            final_charge < q_bytes,
            "q_as_wgs84 credit must be released once Measurable drops; history={history:?}"
        );

        // Tight cap above initial `memo` growth (80 B) but below `q_bytes`: must error.
        let cap = 1024;
        assert!(cap < q_bytes);
        let err = rows_without_distance_charged(&ctx, &spec, None, &mut |b| {
            if b > cap {
                Err(budget_err(cap, b))
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(matches!(err, Error::BudgetExceeded(b) if b.kind == BudgetKind::Memory));
    }
}

#[test]
fn nearest_bound_requires_a_full_heap_and_excludes_ties() {
    let best = BinaryHeap::from([Key(1.0)]);
    let tied = 1000.0 + search::PRUNE_EPS_M;
    assert!(!nearer_than_bound(&best, 2, 2000.0, 1000.0));
    assert!(!nearer_than_bound(&best, 1, tied, 1000.0));
    assert!(nearer_than_bound(&best, 1, tied.next_up(), 1000.0));
    assert!(!nearer_than_bound(&best, 1, f64::NAN, 1000.0));
}
