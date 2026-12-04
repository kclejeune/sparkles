//! k-nearest-neighbour ordering: an indexed scan's rows in increasing lower bound of
//! their distance to a constant, in batches, each joined with the rest of the group
//! (the template plan), until `k` rows whose exact distance is below the next bound
//! exist. Rows whose distance is an error come first, as SPARQL orders them.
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
use super::column::{Slot, classify_controlled, round_out};
use super::config::DistanceModel;
use super::exec::{Counters, config, state};
use super::geom::Geom;
use super::ops::{distance, in_crs};
use super::search::{self, Rechecked, SearchStats};
use super::tree::PackedTree;
use crate::error::{Error, Result};
use crate::id::{Id, Tag};
use crate::index::{G, O, S};
use crate::sparql::ctx::{Charge, Ctx};
use crate::sparql::exec::{PlanInfo, execute_materialized};
use crate::sparql::expr::{Expr, Row, ebv, eval};
use crate::sparql::geojoin::{SpatialKnnJoinSpec, SpatialKnnSpec};
use crate::sparql::geopf::{ScanShape, number};
use crate::sparql::plan::{Kind, Node, PathEnd};
use crate::sparql::table::Materialized;
use crate::sparql::table::{Table, VarId};
use crate::sparql::value::{Value, order_cmp};
use crate::store::Chunk;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicU64, Ordering};

/// Template runs kept for EXPLAIN.
const RUNS_SHOWN: usize = 4;
/// Rows whose distance is an error handed to the template at once.
const ERROR_BATCH: usize = 4096;

/// A distance ordered for the heap of the nearest keys (`total_cmp`).
#[derive(Clone, Copy, PartialEq)]
struct Key(f64);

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
        let (input, info) = execute_materialized(self.ctx, &t)?;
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
        let batch = spec.k.saturating_mul(2).max(64);
        let mut pending: Vec<[Id; 3]> = Vec::new();
        // the `need` smallest keys so far (the largest on top)
        let mut best: BinaryHeap<Key> = BinaryHeap::new();
        let take = |keys: Vec<Option<f64>>, best: &mut BinaryHeap<Key>| {
            for k in keys.into_iter().flatten() {
                if best.len() < need {
                    best.push(Key(k));
                } else if best.peek().is_some_and(|m| k < m.0) {
                    best.pop();
                    best.push(Key(k));
                }
            }
        };
        let graph = shape.graph_filter(&spec.scan);
        search::nearest_with(
            ctx,
            &[spec.pred],
            &spec.q,
            &graph,
            spec.scan.dedup,
            &mut st,
            &mut |hits, bound| {
                pending.extend(
                    hits.iter()
                        .filter(|h| subj.is_none_or(|s| s == h.s) && !taken.contains(&h.o))
                        .map(|h| [h.s, h.o, h.g]),
                );
                if pending.len() < batch && bound.is_finite() {
                    return Ok(true);
                }
                let keys = run.run(&pending)?;
                pending.clear();
                take(keys, &mut best);
                // no row after this one is nearer than `bound`
                let proven = best.len() >= need
                    && best
                        .peek()
                        .is_some_and(|m| m.0 < bound / spec.metres_per_unit);
                Ok(!proven)
            },
        )?;
        if !pending.is_empty() {
            let keys = run.run(&pending)?;
            take(keys, &mut best);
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

/// [`rows_without_distance`] with pre-admission of `memo`, `rechecked`, output rows, and
/// the returned exclusion set before capacity growth.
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
    let base = snap.geo.as_deref().and_then(|v| v.base.clone());
    let cfg = config(ctx);
    let scan = &spec.scan;
    let order = scan.perm.order();
    let col = |c: usize| order.iter().position(|&x| x == c).unwrap_or(usize::MAX);
    let (sc, oc, gc) = (col(S), col(O), col(G));
    let mut test = Measurable {
        q: &spec.q,
        w_first: spec.w_first,
        op_vertices: ctx.geo.op_vertices(),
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
    let bytes_for = |out_cap: usize, memo_cap: usize, re_bytes: u64, taken_cap: usize| -> u64 {
        (out_cap as u64 * size_of::<[Id; 3]>() as u64)
            .saturating_add(memo_cap as u64 * (size_of::<u64>() + size_of::<bool>() + 1) as u64)
            .saturating_add(re_bytes)
            .saturating_add(taken_cap as u64 * (size_of::<Id>() + 1) as u64)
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
            if memo.len() == memo.capacity() {
                admit(bytes_for(
                    out.capacity(),
                    next_cap(memo.len(), memo.capacity(), 1),
                    rechecked.retained_bytes(),
                    0,
                ))?;
            }
            let is_bad = if !matches!(o.tag(), Tag::Vocab | Tag::Delta) {
                true
            } else {
                let parse_charge = ctx.charge(0)?;
                let slot = match base.as_ref().and_then(|b| b.column.get(o.0)) {
                    Some(slot) => slot,
                    None => classify_controlled(ctx, o, &cfg, false, &parse_charge)?,
                };
                let geom = match &slot {
                    Slot::Geom(e) => e.geom(snap).ok(),
                    s if s.rechecked() => {
                        if rechecked.needs_growth(o.0) {
                            admit(bytes_for(
                                out.capacity(),
                                memo.capacity(),
                                rechecked.projected_bytes_after_insert(),
                                0,
                            ))?;
                        }
                        rechecked.entry(o.0)?.and_then(|e| e.geom(snap).ok())
                    }
                    _ => None,
                };
                let bad = geom.is_none_or(|g| {
                    #[cfg(test)]
                    observe(&g);
                    !test.measurable(&g)
                });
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
                ))?;
            }
            out.push([s, o, g.unwrap_or(Id::DEFAULT_GRAPH)]);
        }
        Ok(())
    };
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
/// function computes it: within the operation limit, and with a transform between the
/// two CRSs in the direction of the call (the first argument's CRS is the frame).
struct Measurable<'a> {
    q: &'a GeomRef,
    w_first: bool,
    op_vertices: u64,
    /// CRS IRI → whether the constant has a transform into it
    crs: FxHashMap<String, bool>,
}

impl Measurable<'_> {
    fn measurable(&mut self, g: &Geom) -> bool {
        if g.empty
            || g.crs.known().is_none()
            || u64::from(g.vertices) + u64::from(self.q.vertices) > self.op_vertices
        {
            return false;
        }
        let wgs84 = g.crs.known().is_some_and(|c| c.is_wgs84());
        if self.w_first {
            // the constant into the row's CRS (nothing to do between WGS 84 geographic CRSs)
            wgs84 || {
                let q = self.q;
                *self
                    .crs
                    .entry(g.crs.iri().to_string())
                    .or_insert_with(|| in_crs(q, &g.crs).is_ok())
            }
        } else {
            // the row into the constant's (geographic) CRS
            wgs84 || in_crs(g, &self.q.crs).is_ok()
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

type KnnWinner = (Option<f64>, usize);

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
            Cutoff::Finite(worst) => {
                if self.rest_order.is_empty() {
                    d_u < worst
                } else {
                    d_u <= worst
                }
            }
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
        None if top.full_of_errors() && spec.rest_order.is_empty() => return Ok(false),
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
    let model = config(ctx).distance;
    let op_vertices = ctx.geo.op_vertices();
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

    // 2. Group right rows by distinct geometry literal id and parse each once.
    scratch.add((right.len() as u64).saturating_mul(std::mem::size_of::<usize>() as u64))?;
    let mut right_index: FxHashMap<Id, usize> = FxHashMap::default();
    let mut right_groups: Vec<(Id, Vec<usize>)> = Vec::new();
    let mut charged_right_groups = 0usize;
    for i in 0..right.len() {
        if i.is_multiple_of(4096) {
            ctx.check()?;
        }
        let id = right.cols[rcol][i];
        if let Some(&idx) = right_index.get(&id) {
            right_groups[idx].1.push(i);
        } else {
            let idx = right_groups.len();
            if idx >= charged_right_groups {
                let batch = 256usize.min(right.len().saturating_sub(idx)).max(1);
                scratch.add((batch as u64).saturating_mul(GROUP_ENTRY_BYTES))?;
                charged_right_groups = charged_right_groups.saturating_add(batch);
            }
            right_index.insert(id, idx);
            right_groups.push((id, vec![i]));
        }
    }
    drop(right_index);

    scratch
        .add((right_groups.len() as u64).saturating_mul(std::mem::size_of::<RightItem>() as u64))?;
    let mut placed: Vec<RightItem> = Vec::new();
    let mut unplaced: Vec<RightItem> = Vec::new();
    let mut error_right_rows: Vec<usize> = Vec::new();
    let mut max_placed_vertices: u32 = 0;
    let mut all_placed_geographic = true;

    for (i, (id, rows)) in right_groups.into_iter().enumerate() {
        if i.is_multiple_of(1024) {
            ctx.check()?;
        }
        match super::memo::by_id_checked(ctx, id)? {
            Some(g) if !g.empty => {
                if let Some(bbox84) = g.bbox84() {
                    max_placed_vertices = max_placed_vertices.max(g.vertices);
                    if !g.crs.known().is_some_and(|c| c.is_geographic()) {
                        all_placed_geographic = false;
                    }
                    placed.push(RightItem {
                        geom: g,
                        bbox84,
                        rows,
                    });
                } else {
                    unplaced.push(RightItem {
                        geom: g,
                        bbox84: [f64::NAN; 4],
                        rows,
                    });
                }
            }
            _ => error_right_rows.extend(rows),
        }
    }

    scratch.add(PackedTree::estimate_bytes(placed.len()))?;
    let tree = PackedTree::pack(placed.iter().map(|it| round_out(it.bbox84)));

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

    let need = spec.offset.saturating_add(spec.limit).min(right.len());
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
            let mut local_cands = 0u64;
            let mut local_refined = 0u64;
            let mut local_nodes = 0u64;
            let wcharge = ctx.charge(0)?;
            let mut top = TopNeed::new(need, &spec.rest_order);

            let Some(q) = q_opt.as_ref().filter(|g| !g.empty) else {
                if !spec.drop_errors {
                    for ri in 0..right.len() {
                        if ri.is_multiple_of(256) {
                            ctx.check()?;
                        }
                        consider_row(&mut top, spec, right, ri, None, ctx, &wcharge, 0)?;
                        if top.full_of_errors() && spec.rest_order.is_empty() {
                            break;
                        }
                    }
                }
                let out = top.into_winners_charged(spec.offset, ctx)?;
                drop(wcharge);
                return Ok(out);
            };

            let q_geographic = q.crs.known().is_some_and(|c| c.is_geographic());
            let tree_eligible = q_geographic
                && (spec.left_first || all_placed_geographic)
                && tree.is_some()
                && QueryBound::of(q).is_some();

            if tree_eligible {
                let bound = QueryBound::of(q).unwrap();
                let tree_ref = tree.as_ref().unwrap();
                let tr = tree_ref.tree();
                let mut steps = 0usize;

                // Error rows sort first when `drop_errors` is false.
                if !spec.drop_errors {
                    for &ri in &error_right_rows {
                        steps += 1;
                        if steps.is_multiple_of(256) {
                            ctx.check()?;
                        }
                        consider_row(&mut top, spec, right, ri, None, ctx, &wcharge, 0)?;
                        if top.full_of_errors() && spec.rest_order.is_empty() {
                            break;
                        }
                    }
                    if !(top.full_of_errors() && spec.rest_order.is_empty()) {
                        'unplaced: for it in &unplaced {
                            for &ri in &it.rows {
                                steps += 1;
                                if steps.is_multiple_of(256) {
                                    on_poll("unplaced", steps);
                                    ctx.check()?;
                                }
                                consider_row(&mut top, spec, right, ri, None, ctx, &wcharge, 0)?;
                                if top.full_of_errors() && spec.rest_order.is_empty() {
                                    break 'unplaced;
                                }
                            }
                        }
                    }
                    if !(top.full_of_errors() && spec.rest_order.is_empty())
                        && u64::from(q.vertices) + u64::from(max_placed_vertices) > op_vertices
                    {
                        'oversized: for it in &placed {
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
                                    consider_row(
                                        &mut top, spec, right, ri, None, ctx, &wcharge, 0,
                                    )?;
                                    if top.full_of_errors() && spec.rest_order.is_empty() {
                                        break 'oversized;
                                    }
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
                        if let Some((lim, incl)) = spec.max_metres
                            && (lb_m > lim || (!incl && lb_m >= lim && lb_m > 0.0))
                        {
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
                                };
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
                                Cutoff::Finite(worst_u) => Some(if spec.metres_per_unit == 1.0 {
                                    worst_u
                                } else {
                                    (worst_u * spec.metres_per_unit).next_up().next_up()
                                }),
                            };
                            let top_bytes = top.bytes_estimate();
                            for ch in tr.children(pos) {
                                let clb = bound.of_box(tr.bbox(ch));
                                if let Some((lim, incl)) = spec.max_metres
                                    && (clb > lim || (!incl && clb >= lim && clb > 0.0))
                                {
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
            } else {
                // Non-geographic left geometry or mixed projected CRS with right-first:
                // exact linear evaluation over right items with bounded `TopNeed` and
                // periodic cancellation/budget checks.
                let mut steps = 0usize;
                if !spec.drop_errors {
                    for &ri in &error_right_rows {
                        steps += 1;
                        if steps.is_multiple_of(256) {
                            ctx.check()?;
                        }
                        consider_row(&mut top, spec, right, ri, None, ctx, &wcharge, 0)?;
                        if top.full_of_errors() && spec.rest_order.is_empty() {
                            break;
                        }
                    }
                }
                if !(top.full_of_errors() && spec.rest_order.is_empty()) {
                    'linear: for it in placed.iter().chain(unplaced.iter()) {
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
                                        if top.full_of_errors() && spec.rest_order.is_empty() {
                                            break 'linear;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let out = top.into_winners_charged(spec.offset, ctx)?;
            drop(wcharge);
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
    c.insert(
        "rightItems".into(),
        ((placed.len() + unplaced.len()) as u64).into(),
    );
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
