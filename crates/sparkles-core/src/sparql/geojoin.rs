//! Spatial joins and k-nearest-neighbour ordering in the planner.
//!
//! ```sparql
//! ?a geo:asWKT ?wa . ?b geo:asWKT ?wb FILTER(geof:sfContains(?wa, ?wb))
//! ?g geo:asWKT ?w BIND(geof:metricDistance(?w, "POINT(9 1)"^^geo:wktLiteral) AS ?d)
//!   FILTER(BOUND(?d)) } ORDER BY ?d LIMIT 2
//! ```
//!
//! * A FILTER conjunct `geof:R(?a, ?b)` (a relation that needs the geometries to meet),
//!   `geof:relate(?a, ?b, pattern)` with such a pattern, or `geof:distance(?a, ?b, u) < r`
//!   with a constant `r`, whose two geometries are bound by different join components,
//!   joins those components with a [`SpatialJoinSpec`] instead of a cross product and a
//!   filter. A component that is a plain scan of an indexed predicate is searched in the
//!   spatial index instead of being read; any other is planned as usual and its distinct
//!   geometries are packed into a tree for the query.
//! * `ORDER BY ASC(geof:distance(?w, C, u)) LIMIT k` (or a variable bound to it) over a
//!   group whose geometries come from one indexed scan becomes a
//!   [`SpatialKnnSpec`] below the top-k: the group runs over the scan's rows in
//!   increasing distance, in batches, until `k` rows are proven.
//!
//! Both keep the plain plan's answers: the trees only propose candidates, and every
//! candidate is tested with the code the `geof:` functions use. A shape that is
//! recognized but cannot be rewritten (a disjointness test, a lower bound on a distance,
//! an angular unit, an index that is not ready, …) keeps the generic plan, and the plan
//! carries a warning naming the reason.

use super::ctx::Ctx;
use super::expr::Expr;
use super::plan::{Node, ScanSpec};
use super::table::VarId;
use crate::geo::{GeomRef, Relation};
use crate::id::Id;
#[cfg(feature = "geo")]
use crate::store::AuxiliaryIndex;
use std::sync::Arc;

/// The exact test of a spatial join of the left geometry `?a` with the right one `?b`.
#[derive(Clone, Debug)]
pub enum JoinTest {
    /// `geof:<relation>(?a, ?b)`; never a disjoint relation
    Relation(Relation),
    /// `geof:relate(?a, ?b, pattern)`, with a pattern that needs the geometries to meet
    Relate(Arc<str>),
    /// `geof:distance(?a, ?b, u)` below `metres` (`<=` when inclusive)
    Within { metres: f64, inclusive: bool },
}

#[cfg(feature = "geo")]
impl JoinTest {
    /// The join replaces the scalar distance call and must enforce the same
    /// configuration check. Topological tests do not use the distance model.
    pub(crate) fn check_config(&self, ctx: &Ctx) -> crate::error::Result<()> {
        if matches!(self, Self::Within { .. }) {
            ctx.snap.check_index_config(AuxiliaryIndex::Geo)?;
        }
        Ok(())
    }
}

/// One input of a spatial join.
#[derive(Clone)]
pub enum JoinSide {
    /// a scan of an indexed predicate, probed in the spatial index instead of being read
    /// as a table
    Index {
        scan: ScanSpec,
        pred: Id,
        geom_var: VarId,
        subj_var: Option<VarId>,
        graph_var: Option<VarId>,
    },
    /// the join node's child `child`, any plan; its distinct geometries are boxed and
    /// packed into a tree for the query
    Plan { child: usize, geom_var: VarId },
}

/// A join of two inputs on a spatial test of one geometry from each.
#[derive(Clone)]
pub struct SpatialJoinSpec {
    pub test: JoinTest,
    pub left: JoinSide,
    pub right: JoinSide,
    /// conjuncts over the joined rows evaluated as an ordinary filter (the pushed
    /// conjunct is not among them, unless `test` only bounds it)
    pub filter: Vec<Expr>,
    /// result-cache key of the test, the sides' scans and constants
    pub key: u64,
}

/// The rows of a template plan in increasing distance of an indexed scan's geometry to a
/// constant, until the first `k` are proven (the top-k above finishes the order).
///
/// The node's only child is the template: the group's plan with the indexed scan
/// replaced by an empty `Values` leaf at `placeholder`, which each batch of candidates
/// fills.
#[derive(Clone)]
pub struct SpatialKnnSpec {
    pub scan: ScanSpec,
    pub pred: Id,
    pub geom_var: VarId,
    pub subj_var: Option<VarId>,
    pub graph_var: Option<VarId>,
    /// the constant geometry distances are measured to
    pub q: GeomRef,
    pub k: usize,
    /// metres in one unit of the ordering key
    pub metres_per_unit: f64,
    /// the template may keep rows whose distance is an error (they sort first)
    pub errors: bool,
    /// child positions from the template's root to the placeholder leaf
    pub placeholder: Vec<usize>,
    /// result-cache key of the scan, the constant, `k` and the unit
    pub key: u64,
    /// the ordering key as the template's rows evaluate it: the distance call, or the
    /// variable bound to it
    pub order: Expr,
    /// the scan's geometry is the call's first argument (the distance is measured in
    /// its CRS)
    pub w_first: bool,
    /// Optional conservative upper distance pruning bound in metres `(metres, inclusive)`.
    /// Derived from a finite constant upper bound (`<` or `<=`) on the distance expression
    /// or its in-scope `Extend` variable; the original `BIND` and exact `FILTER` stay in
    /// the template so exact unit comparisons and ties are preserved.
    pub max_metres: Option<(f64, bool)>,
}

/// Per-row k-nearest-neighbour join (`LATERAL { SELECT ... ORDER BY dist LIMIT k }` or
/// `SERVICE spatialSearch:` with `numNearestNeighbors`): child 0 is the left input and
/// child 1 is the right base input, evaluated once and packed into an R-tree searched in
/// parallel for every distinct left geometry.
#[derive(Clone)]
pub struct SpatialKnnJoinSpec {
    pub left_geom_var: VarId,
    pub right_geom_var: VarId,
    /// True when `left_geom_var` is the first argument of the distance call (its CRS
    /// decides the measurement frame).
    pub left_first: bool,
    /// Metres in one unit of the distance expression (`1.0` for `geof:metricDistance`).
    pub metres_per_unit: f64,
    /// Variable bound to the distance inside the LATERAL body, if any.
    pub bind_dist_var: Option<VarId>,
    /// Optional upper bound on distance in metres `(metres, inclusive)`. When derived
    /// from a non-metre distance filter, this holds a conservative pruning envelope while
    /// [`Self::max_units`] enforces the exact original-unit comparison.
    pub max_metres: Option<(f64, bool)>,
    /// Optional exact upper bound in the distance expression's own unit `(units, inclusive)`
    /// for non-metre distance filters, preserving bit-for-bit IEEE-754 boundary parity.
    pub max_units: Option<(f64, bool)>,
    /// Whether rows whose distance is an error are dropped (e.g. `FILTER(BOUND(?d))` or
    /// a comparison on `?d`).
    pub drop_errors: bool,
    /// Residual filters over right-side variables + `bind_dist_var`.
    pub post_filters: Vec<Expr>,
    /// Secondary `ORDER BY` keys after `ASC(dist)` over right-side variables +
    /// `bind_dist_var`.
    pub rest_order: Vec<(Expr, bool)>,
    /// `OFFSET` of the per-row slice.
    pub offset: usize,
    /// `LIMIT` of the per-row slice.
    pub limit: usize,
    /// Right-side projection variables (`None` when the subquery has no `Project`).
    pub right_project: Option<Vec<VarId>>,
    /// Result-cache key of the per-row k-NN parameters.
    pub key: u64,
}

// Both execution modes consume the same SpatialJoinSpec.
#[cfg(feature = "geo")]
pub(super) use on::{joined_filter, spatial_joins};

#[cfg(not(feature = "geo"))]
pub(super) fn spatial_joins(
    _: &mut Vec<Node>,
    _: &mut Vec<Expr>,
    _: &Ctx,
) -> crate::error::Result<()> {
    Ok(())
}

#[cfg(feature = "geo")]
fn shared_columns<'a>(
    left: &'a [VarId],
    right: &'a [VarId],
) -> impl Iterator<Item = (usize, usize)> + 'a {
    left.iter()
        .enumerate()
        .filter_map(move |(i, v)| right.iter().position(|x| x == v).map(|j| (i, j)))
}

/// One column map for eager and streaming joins. The first entries project
/// output columns and the suffix holds equality keys, including keys that
/// the caller does not project. Only ordinary scans can share variables,
/// so a shared key is always bound. Index sides have disjoint schemas.
#[cfg(feature = "geo")]
pub(crate) struct OutputMap {
    columns: Vec<(usize, usize)>,
    width: usize,
}

#[cfg(feature = "geo")]
impl OutputMap {
    const ABSENT: usize = usize::MAX;

    pub(crate) fn new(vars: &[VarId], left: &[VarId], right: &[VarId]) -> Self {
        let width = vars.len();
        let mut columns = Vec::with_capacity(width + shared_columns(left, right).count());
        for v in vars {
            let index = |side: &[VarId]| side.iter().position(|x| x == v).unwrap_or(Self::ABSENT);
            columns.push((index(left), index(right)));
        }
        columns.extend(shared_columns(left, right));
        Self { columns, width }
    }

    pub(crate) fn shared(&self) -> bool {
        self.columns.len() != self.width
    }

    pub(crate) fn matches(&self, left: impl Fn(usize) -> Id, right: impl Fn(usize) -> Id) -> bool {
        self.columns[self.width..]
            .iter()
            .all(|&(l, r)| left(l) == right(r))
    }

    // A rejected pair must never leave a partially appended row. Callers
    // retain their own output admission, cancellation and resumption state.
    fn emit(
        &self,
        left: impl Fn(usize) -> Id,
        right: impl Fn(usize) -> Id,
        mut put: impl FnMut(usize, Id),
    ) -> bool {
        if !self.matches(&left, &right) {
            return false;
        }
        for (i, &(l, r)) in self.columns[..self.width].iter().enumerate() {
            put(
                i,
                if l != Self::ABSENT {
                    left(l)
                } else if r != Self::ABSENT {
                    right(r)
                } else {
                    Id::UNDEF
                },
            );
        }
        true
    }

    pub(crate) fn write_row(&self, left: &[Id], right: &[Id], row: &mut [Id]) -> bool {
        self.emit(|i| left[i], |j| right[j], |i, v| row[i] = v)
    }

    pub(crate) fn append(
        &self,
        left: impl Fn(usize) -> Id,
        right: impl Fn(usize) -> Id,
        out: &mut super::table::Table,
    ) {
        if self.emit(left, right, |i, v| out.cols[i].push(v)) {
            out.len += 1;
        }
    }
}

/// An `ORDER BY … LIMIT k` node as a k-nearest-neighbour search when its shape allows,
/// else `n` unchanged.
pub(super) fn spatial_knn(n: Node, ctx: &Ctx) -> crate::error::Result<Node> {
    #[cfg(not(feature = "geo"))]
    {
        let _ = ctx;
        Ok(n)
    }
    #[cfg(feature = "geo")]
    on::spatial_knn(n, ctx)
}

/// A `LATERAL` whose right side ranks an independent pattern by ascending distance to a
/// geometry variable of `left` under `LIMIT k`, planned as a per-row [`SpatialKnnJoinSpec`].
pub(super) fn lateral_knn(
    p: &mut super::plan::Planner<'_>,
    left: &Node,
    right: &spargebra::algebra::GraphPattern,
    g: &super::plan::ActiveGraph,
) -> crate::error::Result<Option<Node>> {
    #[cfg(not(feature = "geo"))]
    {
        let _ = (p, left, right, g);
        Ok(None)
    }
    #[cfg(feature = "geo")]
    on::lateral_knn(p, left, right, g)
}

#[cfg(feature = "geo")]
mod on {
    use super::super::expr::CmpOp;
    use super::super::geopf::{
        ScanShape, constant_geom, distance_text, fold_const_checked, geof_call, number,
        scope_covers, unit_iri, warn,
    };
    use super::super::plan::{self, Kind, merge_dist, short};
    use super::super::table::Table;
    use super::super::value::Value;
    use super::*;
    use crate::error::Result;
    use crate::geo::exec::{config, radius_windows, summary};
    use crate::geo::index::{GeoBase, GeoView};
    use crate::geo::ops::relate;
    use crate::geo::units::{self, UnitKind};
    use crate::geo::{Fnv, GeoConfig, Geom, IndexState};
    use rustc_hash::{FxHashMap, FxHashSet};

    const NOT_JOINED: &str = "geo-not-joined";
    const NOT_KNN: &str = "geo-not-knn";
    /// The description of the placeholder leaf of a k-NN template.
    const PLACEHOLDER: &str = "nearest candidates";
    /// Index boxes sampled for the estimate of a join.
    const SAMPLE: usize = 1024;
    /// Metres per radian of arc on a sphere at least as large as every radius of
    /// curvature of the WGS 84 ellipsoid: no distance between two points exceeds their
    /// central angle times this.
    const REACH_PER_RADIAN: f64 = 6_400_000.0;

    fn var(e: &Expr) -> Option<VarId> {
        match e {
            Expr::Var(v) => Some(*v),
            _ => None,
        }
    }

    fn name(ctx: &Ctx, v: VarId) -> String {
        format!("?{}", ctx.var_name(v))
    }

    // ------------------------------------------------------------------ joins ------

    /// What a join conjunct tests, once recognized.
    struct Shape {
        test: JoinTest,
        /// the conjunct stays as the exact test (the kernel's test only bounds it)
        keep: bool,
        /// for the plan's description, between the two variables
        text: String,
    }

    type JoinConjunct = (VarId, VarId, std::result::Result<Shape, String>);

    /// A conjunct comparing two geometry variables `(a, b)` (in argument order) that a
    /// spatial join could serve: its test, or why it cannot serve it.
    fn conjunct(e: &Expr, ctx: &Ctx) -> Result<Option<JoinConjunct>> {
        if let Some((fname, args)) = geof_call(e) {
            let rel = Relation::from_local(fname);
            if rel.is_none() && fname != "relate" {
                return Ok(None);
            }
            if args.len() != if rel.is_some() { 2 } else { 3 } {
                return Ok(None);
            }
            let (Some(a), Some(b)) = (var(&args[0]), var(&args[1])) else {
                return Ok(None);
            };
            if a == b {
                return Ok(None);
            }
            let shape = match rel {
                Some(r) if !r.index_usable() => Err(format!(
                    "geof:{fname} holds for geometries that do not meet, which no tree finds"
                )),
                Some(r) => Ok(Shape {
                    test: JoinTest::Relation(r),
                    keep: false,
                    text: fname.to_string(),
                }),
                None => match fold_const_checked(&args[2], ctx)? {
                    Some(Value::Str(p)) => match relate::pattern_needs_intersection(&p) {
                        Ok(true) => Ok(Shape {
                            text: format!("relate {p}"),
                            test: JoinTest::Relate(p),
                            keep: false,
                        }),
                        Ok(false) => Err(format!(
                            "geof:relate pattern {p:?} holds for geometries that do not intersect"
                        )),
                        Err(_) => Err(format!("geof:relate: invalid pattern {p:?}")),
                    },
                    _ => Err("geof:relate: the pattern is not a constant string".into()),
                },
            };
            return Ok(Some((a, b, shape)));
        }
        // distance(?a, ?b, unit) < r and the mirrored forms
        let Expr::Cmp(x, y, op) = e else {
            return Ok(None);
        };
        let (call, bound, upper) = match (geof_call(x), geof_call(y), op) {
            (Some(c), _, CmpOp::Lt | CmpOp::Le) => (c, &**y, true),
            (_, Some(c), CmpOp::Gt | CmpOp::Ge) => (c, &**x, true),
            (Some(c), _, _) => (c, &**y, false),
            (_, Some(c), _) => (c, &**x, false),
            _ => return Ok(None),
        };
        let (fname, args) = call;
        match (fname, args.len()) {
            ("distance", 3) | ("metricDistance", 2) => {}
            _ => return Ok(None),
        }
        let (Some(a), Some(b)) = (var(&args[0]), var(&args[1])) else {
            return Ok(None);
        };
        if a == b {
            return Ok(None);
        }
        Ok(Some((
            a,
            b,
            distance_shape(fname, args, bound, upper, *op, ctx)?,
        )))
    }

    /// The test of `geof:<fname>(?a, ?b[, unit]) < bound` (`upper`: the bound is above
    /// the distance).
    fn distance_shape(
        fname: &str,
        args: &[Expr],
        bound: &Expr,
        upper: bool,
        op: CmpOp,
        ctx: &Ctx,
    ) -> Result<std::result::Result<Shape, String>> {
        if !upper {
            return Ok(Err(format!(
                "a lower bound on geof:{fname} keeps far geometries"
            )));
        }
        let Some(r) = fold_const_checked(bound, ctx)?.as_ref().and_then(number) else {
            return Ok(Err(format!(
                "the bound on geof:{fname} is not a constant number"
            )));
        };
        let (unit, unit_text) = if fname == "metricDistance" {
            (units::Unit::METRE, None)
        } else {
            let Some(iri) = fold_const_checked(&args[2], ctx)?
                .as_ref()
                .and_then(unit_iri)
            else {
                return Ok(Err(format!("geof:{fname}: the unit is not a constant IRI")));
            };
            let Some(u) = units::unit(&iri) else {
                return Ok(Err(format!("geof:{fname}: unknown unit <{iri}>")));
            };
            let local = iri.rsplit(['#', '/']).next().unwrap_or(&iri).to_string();
            (u, Some(local))
        };
        let inclusive = matches!(op, CmpOp::Le | CmpOp::Ge);
        // the kernel tests in metres: exactly for metres; for other units within a bound
        // that every match keeps, with the conjunct itself as the exact test
        let (metres, keep) = match unit.kind {
            UnitKind::Length if unit.factor == 1.0 => (r, false),
            UnitKind::Length => (r * unit.factor * (1.0 + 1e-9), true),
            UnitKind::Angle => (r * unit.factor * REACH_PER_RADIAN * (1.0 + 1e-9), true),
            UnitKind::Area => return Ok(Err(format!("geof:{fname}: the unit is not a length"))),
        };
        let cmp = if inclusive { "≤" } else { "<" };
        let text = match unit_text {
            None => format!("{fname} {cmp} {}", distance_text(r)),
            Some(u) => format!("{fname} {cmp} {r} {u}"),
        };
        Ok(Ok(Shape {
            test: JoinTest::Within {
                metres,
                inclusive: inclusive || keep,
            },
            keep,
            text,
        }))
    }

    // A shared scan key can be much less selective than the spatial
    // predicate. Consider just a two-scan component before choosing a
    // join order. Both plans retain all shared columns. The pair emitters
    // check those equalities before producing a row.
    pub(in crate::sparql) fn joined_filter(
        items: &mut [Vec<Node>],
        filters: &mut Vec<Expr>,
        ctx: &Ctx,
    ) -> Result<Option<Node>> {
        if !ctx.opt.spatial_join || ctx.snap.derived_layer().is_some() || ctx.calls_extensions {
            return Ok(None);
        }
        let Some((a, b, Ok(shape))) = conjunct(&filters[0], ctx)? else {
            return Ok(None);
        };
        let l = &items[0][0];
        let r = &items[1][0];
        let reversed = r.vars.contains(&a);
        let (x, y) = if reversed { (r, l) } else { (l, r) };
        if !matches!(x.kind, Kind::Scan(_))
            || !matches!(y.kind, Kind::Scan(_))
            || !x.vars.contains(&a)
            || x.vars.contains(&b)
            || !y.vars.contains(&b)
            || y.vars.contains(&a)
        {
            return Ok(None);
        }
        let keys: Vec<_> = shared_columns(&x.vars, &y.vars)
            .map(|(i, _)| x.vars[i])
            .collect();
        let est = plan::join_est(x, y, &keys);
        if keys.is_empty() || est <= 8.0 * (x.est + y.est) {
            return Ok(None);
        }
        if let Some(share) = layer_share(ctx, &shape.test, (x, a), (y, b))?
            && share * x.est * y.est >= est
        {
            return Ok(None);
        }
        shape.test.check_config(ctx)?;
        let x = items[usize::from(reversed)].swap_remove(0);
        let y = items[usize::from(!reversed)].swap_remove(0);
        let mut joined = join_node(x, y, (a, b), shape, filters.pop().unwrap(), ctx)?;
        joined.est = joined.est.min(est);
        Ok(Some(joined))
    }

    pub(in crate::sparql) fn spatial_joins(
        parts: &mut Vec<Node>,
        filters: &mut Vec<Expr>,
        ctx: &Ctx,
    ) -> Result<()> {
        // Neither the spatial index nor its delta contains virtual geometries.
        // Leave the filter on the ordinary join of the visible scans.
        if ctx.snap.derived_layer().is_some() {
            return Ok(());
        }
        let mut i = 0;
        while parts.len() >= 2 && i < filters.len() {
            let Some((a, b, shape)) = conjunct(&filters[i], ctx)? else {
                i += 1;
                continue;
            };
            let at = |v: VarId| parts.iter().position(|p| p.vars.contains(&v));
            let (Some(x), Some(y)) = (at(a), at(b)) else {
                i += 1;
                continue;
            };
            if x == y || !ctx.opt.spatial_join {
                i += 1;
                continue;
            }
            let shape = match shape {
                Ok(s) => s,
                Err(why) => {
                    warn(
                        ctx,
                        NOT_JOINED,
                        format!(
                            "spatial filter on {} and {} not joined: {why}",
                            name(ctx, a),
                            name(ctx, b)
                        ),
                    );
                    i += 1;
                    continue;
                }
            };
            shape.test.check_config(ctx)?;
            let conj = filters.remove(i);
            let hi = parts.remove(x.max(y));
            let lo = parts.remove(x.min(y));
            let (l, r) = if x < y { (lo, hi) } else { (hi, lo) };
            let n = join_node(l, r, (a, b), shape, conj, ctx)?;
            parts.push(n);
        }
        Ok(())
    }

    /// The join side of the component `n` for its geometry `v`: a plain scan of an
    /// indexed predicate is searched in the index (when it is ready and covers what the
    /// scan reads); anything else is planned as usual.
    fn index_side(n: &Node, v: VarId, test: &JoinTest, ctx: &Ctx) -> Result<Option<JoinSide>> {
        let Kind::Scan(spec) = &n.kind else {
            return Ok(None);
        };
        let Some(shape) = ScanShape::of(spec) else {
            return Ok(None);
        };
        if shape.obj != v {
            return Ok(None);
        }
        let Some(view) = ctx.snap.geo.as_deref() else {
            return Ok(None);
        };
        let Some(base) = view.usable() else {
            return Ok(None);
        };
        if view.predicate_slot(shape.pred).is_none() {
            return Ok(None);
        }
        if !scope_covers(&view.config, &shape.graph_filter(spec), ctx)? {
            return Ok(None);
        }
        // literals in a CRS the index cannot place are not in it, but two of them in the
        // same CRS can be in a relation: such a scan is read instead
        if !matches!(test, JoinTest::Within { .. }) && base.column.counts().unknown_crs > 0 {
            return Ok(None);
        }
        Ok(Some(JoinSide::Index {
            scan: spec.clone(),
            pred: shape.pred,
            geom_var: v,
            subj_var: shape.subj_var(),
            graph_var: shape.graph_var(),
        }))
    }

    /// The most boxes sampled per layer.
    const LAYER_SAMPLE: usize = 128;

    /// Stratify the sample by predicate before applying the subject and graph
    /// restrictions. Base rows follow configuration order. Recent rows can mix
    /// predicates, so take a bounded sample of their physical positions directly.
    fn layer_boxes(ctx: &Ctx, node: &Node, var: VarId) -> Result<Vec<[f64; 4]>> {
        let mut boxes = Vec::with_capacity(LAYER_SAMPLE);
        let Kind::Scan(scan) = &node.kind else {
            return Ok(boxes);
        };
        let Some(shape) = ScanShape::of(scan).filter(|s| s.obj == var) else {
            return Ok(boxes);
        };
        let Some(view) = ctx.snap.geo.as_deref() else {
            return Ok(boxes);
        };
        let Some(base) = view.usable() else {
            return Ok(boxes);
        };
        let Some(slot) = view.predicate_slot(shape.pred).map(usize::from) else {
            return Ok(boxes);
        };
        let graph = shape.graph_filter(scan);
        if !scope_covers(&view.config, &graph, ctx)? {
            return Ok(boxes);
        }
        let filter =
            crate::geo::search::Filter::new(&ctx.snap, std::slice::from_ref(&shape.pred), &graph);
        let Some(prefix) = base.slot_rows.get(..slot) else {
            return Ok(boxes);
        };
        let Some(start) = prefix
            .iter()
            .try_fold(0usize, |s, &n| s.checked_add(n as usize))
        else {
            return Ok(boxes);
        };
        let n = base.slot_rows.get(slot).copied().unwrap_or(0) as usize;
        let recent = &view.overlay.rows;
        let Some(total) = n
            .checked_add(recent.len())
            .and_then(|v| v.checked_add(view.tail.len()))
        else {
            return Ok(boxes);
        };
        let draws = total.min(SAMPLE);
        let mut seen = 0usize;
        for i in 0..draws {
            if i.is_multiple_of(128) {
                ctx.check()?;
            }
            let pos = ((i as u128 * total as u128) / draws as u128) as usize;
            let (row, bbox) = if pos < n {
                let Some(r) = start.checked_add(pos).and_then(|at| base.rows.get(at)) else {
                    continue;
                };
                if !filter.base_valid(r) {
                    continue;
                }
                let Some(e) = base.column.base_entry(r.o) else {
                    continue;
                };
                (r, e.bbox84())
            } else {
                let j = pos - n;
                let Some(t) = recent.get(j).or_else(|| view.tail.get(j - recent.len())) else {
                    continue;
                };
                if !filter.delta_valid(&t.row) {
                    continue;
                }
                (&t.row, t.entry.bbox84())
            };
            if matches!(shape.subj, Some(plan::PathEnd::Const(s)) if s.0 != row.s) {
                continue;
            }
            // Deterministic reservoir sampling avoids bias toward a cluster
            // sorted early by subject id.
            seen += 1;
            if seen <= LAYER_SAMPLE {
                boxes.push(bbox);
            } else {
                use std::hash::BuildHasher;
                let j = rustc_hash::FxBuildHasher.hash_one((row.s, row.o, i)) as usize % seen;
                if j < LAYER_SAMPLE {
                    boxes[j] = bbox;
                }
            }
        }
        Ok(boxes)
    }

    fn overlap_share(
        ctx: &Ctx,
        test: &JoinTest,
        left: &[[f64; 4]],
        right: &[[f64; 4]],
    ) -> Result<Option<f64>> {
        if left.is_empty() || right.is_empty() {
            return Ok(None);
        }
        let mut pairs = 0usize;
        for &b in left {
            ctx.check()?;
            let windows = match test {
                JoinTest::Within { metres, .. } => radius_windows(b, *metres),
                _ => vec![b],
            };
            for r in right {
                if windows
                    .iter()
                    .any(|w| w[0] <= r[2] && r[0] <= w[2] && w[1] <= r[3] && r[1] <= w[3])
                {
                    pairs += 1;
                }
            }
        }
        Ok(Some(pairs as f64 / (left.len() * right.len()) as f64))
    }

    fn layer_share(
        ctx: &Ctx,
        test: &JoinTest,
        left: (&Node, VarId),
        right: (&Node, VarId),
    ) -> Result<Option<f64>> {
        if ctx.snap.geo.as_deref().and_then(GeoView::usable).is_none()
            || !matches!(left.0.kind, Kind::Scan(_))
            || !matches!(right.0.kind, Kind::Scan(_))
        {
            return Ok(None);
        }
        let scratch = ctx.charge(0)?;
        if !scratch
            .try_resize_optional((2 * LAYER_SAMPLE + 2) as u64 * size_of::<[f64; 4]>() as u64)
        {
            return Ok(None);
        }
        let a = layer_boxes(ctx, left.0, left.1)?;
        let b = layer_boxes(ctx, right.0, right.1)?;
        overlap_share(ctx, test, &a, &b)
    }

    /// The share of the index's rows whose box a sample of its own boxes meets (within
    /// the distance of the test), or `None` without a tree.
    pub(super) fn sample_share(test: &JoinTest, ctx: &Ctx) -> Result<Option<f64>> {
        let Some(tree) = ctx
            .snap
            .geo
            .as_deref()
            .and_then(GeoView::usable)
            .and_then(|base| base.tree.as_ref())
        else {
            return Ok(None);
        };
        let items = tree.tree().level_boxes(0);
        let total = items.len() / 4;
        if total == 0 {
            return Ok(None);
        }
        let (mut sum, mut k) = (0.0, 0usize);
        for i in (0..total).step_by(total.div_ceil(SAMPLE).max(1)) {
            if k.is_multiple_of(64) {
                ctx.check()?;
            }
            let b = [
                f64::from(items[4 * i]),
                f64::from(items[4 * i + 1]),
                f64::from(items[4 * i + 2]),
                f64::from(items[4 * i + 3]),
            ];
            let windows = match test {
                JoinTest::Within { metres, .. } => radius_windows(b, *metres),
                _ => vec![b],
            };
            sum += tree.estimate(&windows);
            k += 1;
        }
        Ok(Some((sum / k as f64 / total as f64).clamp(0.0, 1.0)))
    }

    fn join_node(
        l: Node,
        r: Node,
        (a, b): (VarId, VarId),
        shape: Shape,
        conj: Expr,
        ctx: &Ctx,
    ) -> Result<Node> {
        let (n, m) = (l.est, r.est);
        // Prefer overlap of the queried layers. General subplans without a
        // sample retain the index-wide prior.
        let share = match layer_share(ctx, &shape.test, (&l, a), (&r, b))? {
            Some(s) => Some(s),
            None => sample_share(&shape.test, ctx)?,
        };
        let cands = match share {
            Some(s) => n * m * s,
            None => n.max(m),
        };
        let est = (0.5 * cands).max(if n > 0.0 && m > 0.0 { 1.0 } else { 0.0 });
        let mut vars = l.vars.clone();
        vars.extend(r.vars.iter().filter(|v| !l.vars.contains(v)));
        let mut certain = l.certain.clone();
        certain.extend(r.certain.iter().filter(|v| !l.certain.contains(v)));
        let dist = merge_dist(&l, &r, est, None);
        // packing or probing the boxes, and the exact test of each candidate
        let mut cost = (n + m) * (n.min(m) + 2.0).log2() + cands;
        let mut children = Vec::new();
        let mut index_pred = None;
        // Index/index emission assumes disjoint schemas. Shared-key joins
        // use the plan/plan path even when both scans have an index.
        let shared = shared_columns(&l.vars, &r.vars).next().is_some();
        let mut side = |p: Node, v: VarId| -> Result<JoinSide> {
            let indexed = if shared {
                None
            } else {
                index_side(&p, v, &shape.test, ctx)?
            };
            Ok(match indexed {
                Some(s) => {
                    if let JoinSide::Index { pred, .. } = &s {
                        index_pred.get_or_insert(*pred);
                    }
                    s
                }
                None => {
                    cost += p.cost;
                    // the fusion of subject stars that follows the join ordering does not
                    // look into a spatial join
                    children.push(super::super::indexjoin::fuse_stars(p, ctx));
                    JoinSide::Plan {
                        child: children.len() - 1,
                        geom_var: v,
                    }
                }
            })
        };
        let left = side(l, a)?;
        let right = side(r, b)?;
        let how = match index_pred {
            Some(p) => format!(
                "index nested loop on {}",
                ctx.plan_term(p).map_or_else(|| "?".into(), |t| short(&t))
            ),
            None => "tree join".into(),
        };
        let desc = format!("{} {} {} [{how}]", name(ctx, a), shape.text, name(ctx, b));
        let mut h = Fnv::new();
        match &shape.test {
            JoinTest::Relation(r) => h.field(r.local().as_bytes()),
            JoinTest::Relate(p) => h.field(format!("relate {p}").as_bytes()),
            JoinTest::Within { metres, inclusive } => {
                h.field(&metres.to_bits().to_le_bytes());
                h.field(&[u8::from(*inclusive)]);
            }
        }
        h.field(conj.display(ctx).as_bytes());
        for s in [&left, &right] {
            h.field(side_key(s, ctx).as_bytes());
        }
        let spec = SpatialJoinSpec {
            test: shape.test,
            left,
            right,
            filter: if shape.keep { vec![conj] } else { Vec::new() },
            key: h.finish(),
        };
        Ok(Node {
            kind: Kind::SpatialJoin(Box::new(spec)),
            children,
            vars,
            certain,
            sorted: Vec::new(),
            est,
            cost,
            dist,
            desc,
        })
    }

    fn side_key(s: &JoinSide, ctx: &Ctx) -> String {
        match s {
            JoinSide::Index {
                scan,
                pred,
                geom_var,
                subj_var,
                graph_var,
            } => format!(
                "index {scan:?} {} {} {:?} {:?}",
                pred.0,
                name(ctx, *geom_var),
                subj_var.map(|v| name(ctx, v)),
                graph_var.map(|v| name(ctx, v))
            ),
            JoinSide::Plan { child, geom_var } => {
                format!("plan {child} {}", name(ctx, *geom_var))
            }
        }
    }

    // -------------------------------------------------------------------- k-NN ------

    /// An ordering key `geof:metricDistance(?w, C)` or `geof:distance(?w, C, unit)` (either
    /// argument order) with a constant geometry `C`.
    struct Distance {
        w: VarId,
        w_first: bool,
        q: Geom,
        fname: &'static str,
        /// the unit of the key (metres for `metricDistance`)
        unit: std::result::Result<units::Unit, String>,
        /// the unit's local name, for the description
        unit_text: Option<String>,
    }

    fn distance_call(
        e: &Expr,
        ctx: &Ctx,
        cfg: &GeoConfig,
    ) -> Result<Option<std::result::Result<Distance, String>>> {
        let Some((fname, args)) = geof_call(e) else {
            return Ok(None);
        };
        let fname = match (fname, args.len()) {
            ("metricDistance", 2) => "metricDistance",
            ("distance", 3) => "distance",
            _ => return Ok(None),
        };
        let (w, w_first, other) = match (var(&args[0]), var(&args[1])) {
            (Some(w), None) => (w, true, &args[1]),
            (None, Some(w)) => (w, false, &args[0]),
            _ => return Ok(None),
        };
        if !other.var_set().is_empty() || other.has_exists() {
            return Ok(None);
        }
        let q = match constant_geom(other, ctx, cfg)? {
            Ok(q) => q,
            Err(m) => return Ok(Some(Err(format!("geof:{fname}: {m}")))),
        };
        let (unit, unit_text) = if fname == "metricDistance" {
            (Ok(units::Unit::METRE), None)
        } else {
            match fold_const_checked(&args[2], ctx)?
                .as_ref()
                .and_then(unit_iri)
            {
                Some(iri) => (
                    units::unit(&iri).ok_or_else(|| format!("unknown unit <{iri}>")),
                    Some(iri.rsplit(['#', '/']).next().unwrap_or(&iri).to_string()),
                ),
                None => (Err("the unit is not a constant IRI".to_string()), None),
            }
        };
        Ok(Some(Ok(Distance {
            w,
            w_first,
            q,
            fname,
            unit,
            unit_text,
        })))
    }

    /// The unary operators over a group's joins (filters, binds, optional parts on the
    /// right), top down, and the joins below them.
    fn split_chain<'a>(mut n: &'a Node, ctx: &Ctx) -> (Vec<&'a Node>, &'a Node) {
        let mut chain = Vec::new();
        loop {
            let peel = match &n.kind {
                Kind::Filter(_)
                | Kind::Extend(..)
                | Kind::LeftJoin { .. }
                | Kind::KeyedLeftJoin { .. }
                | Kind::RangeLeftJoin { .. } => true,
                Kind::HalfJoin { .. } => {
                    n.children.len() == 2
                        && !super::super::join::inequality::node_observable(ctx, &n.children[1])
                }
                _ => false,
            };
            if !peel {
                break;
            }
            chain.push(n);
            n = &n.children[0];
        }
        (chain, n)
    }

    /// Variables connected to the indexed scan by the group's join inputs.
    fn connected_vars(n: &Node, geometry: VarId) -> FxHashSet<VarId> {
        fn inputs(n: &Node, out: &mut Vec<Vec<VarId>>) {
            match &n.kind {
                Kind::Join { .. } | Kind::RangeJoin { .. } => {
                    for child in &n.children {
                        inputs(child, out);
                    }
                }
                Kind::Sort(_) | Kind::Filter(_) => inputs(&n.children[0], out),
                Kind::IndexJoin(j) => {
                    inputs(&n.children[0], out);
                    out.extend(
                        j.probes
                            .iter()
                            .map(|p| p.scan.cols.iter().map(|c| c.1).collect()),
                    );
                }
                _ => out.push(n.vars.clone()),
            }
        }
        let mut parts = Vec::new();
        inputs(n, &mut parts);
        let mut by_var: FxHashMap<VarId, Vec<usize>> = FxHashMap::default();
        for (i, part) in parts.iter().enumerate() {
            for v in part {
                by_var.entry(*v).or_default().push(i);
            }
        }
        let mut taken = vec![false; parts.len()];
        let mut vars = FxHashSet::default();
        let mut pending = vec![geometry];
        while let Some(v) = pending.pop() {
            if !vars.insert(v) {
                continue;
            }
            if let Some(adjacent) = by_var.get(&v) {
                for &i in adjacent {
                    if !taken[i] {
                        taken[i] = true;
                        pending.extend(parts[i].iter().copied());
                    }
                }
            }
        }
        vars
    }

    /// Lift only pure filters whose variables were bound at their original input.
    fn liftable(filters: &[Expr], bound: &[VarId]) -> bool {
        filters.iter().all(|e| {
            super::super::cache::deterministic(e) && e.var_set().iter().all(|v| bound.contains(v))
        })
    }

    /// Decompose the indexed component while preserving independent subtrees.
    fn flatten(
        n: &Node,
        ctx: &Ctx,
        connected: &FxHashSet<VarId>,
        leaves: &mut Vec<Node>,
        filters: &mut Vec<Expr>,
    ) -> bool {
        if !n.vars.iter().any(|v| connected.contains(v)) {
            // Preserve the independent subtree's binding scope and local filters.
            // Per-batch repetition needs the cache's conservative eligibility rules
            // to exclude volatile expressions, callbacks and external services.
            if super::super::cache::key(n, ctx).is_none() {
                return false;
            }
            leaves.push(n.clone());
            return true;
        }
        match &n.kind {
            Kind::Join { .. } => n
                .children
                .iter()
                .all(|c| flatten(c, ctx, connected, leaves, filters)),
            Kind::RangeJoin { expr, .. } => {
                if !liftable(std::slice::from_ref(expr), &n.certain) {
                    return false;
                }
                filters.push(expr.clone());
                n.children
                    .iter()
                    .all(|c| flatten(c, ctx, connected, leaves, filters))
            }
            Kind::Sort(_) => flatten(&n.children[0], ctx, connected, leaves, filters),
            Kind::Filter(es) if liftable(es, &n.children[0].certain) => {
                filters.extend(es.iter().cloned());
                flatten(&n.children[0], ctx, connected, leaves, filters)
            }
            Kind::IndexJoin(j) => {
                if !flatten(&n.children[0], ctx, connected, leaves, filters) {
                    return false;
                }
                // each probe as the scan it reads
                for p in &j.probes {
                    let vars: Vec<VarId> = p.scan.cols.iter().map(|c| c.1).collect();
                    // A probe filters its own rows before meeting the other inputs.
                    // Their bindings must not become visible to a lifted expression.
                    if !liftable(&p.filter, &vars) {
                        return false;
                    }
                    let est = ctx
                        .snap
                        .count_checked(p.scan.perm, &p.scan.prefix, &|| ctx.check())
                        .map_or(n.est, |c| c as f64);
                    let mut leaf = Node::leaf(
                        Kind::Scan(p.scan.clone()),
                        vars.clone(),
                        est,
                        format!("{} {:?}", p.scan.perm.name().to_uppercase(), p.scan.prefix),
                    );
                    leaf.sorted = vars;
                    leaves.push(leaf);
                    filters.extend(p.filter.iter().cloned());
                }
                true
            }
            Kind::Scan(_)
            | Kind::RangeScan(..)
            | Kind::Values(_)
            | Kind::SharedValues(_)
            | Kind::VectorSearch(_)
            | Kind::HybridSearch(_)
            | Kind::SpatialScan(_)
            | Kind::SpatialRelate(_) => {
                leaves.push(n.clone());
                true
            }
            Kind::SpatialPf(_) | Kind::TextSearch(_) if n.children.is_empty() => {
                leaves.push(n.clone());
                true
            }
            _ => false,
        }
    }

    /// Apply lifted pure filters once their original bindings are certainly available.
    fn ready_filters(n: Node, pending: &mut Vec<Expr>, ctx: &Ctx) -> Result<Node> {
        let mut ready = Vec::new();
        pending.retain(|e| {
            if e.var_set().iter().all(|v| n.certain.contains(v)) {
                ready.push(e.clone());
                false
            } else {
                true
            }
        });
        if ready.is_empty() {
            Ok(n)
        } else {
            plan::filter_checked(n, ready, ctx)
        }
    }

    pub(super) fn spatial_knn(n: Node, ctx: &Ctx) -> Result<Node> {
        if ctx.snap.derived_layer().is_some() {
            return Ok(n);
        }
        let Kind::OrderBy {
            keys,
            limit: Some(k),
        } = &n.kind
        else {
            return Ok(n);
        };
        let k = *k;
        let Some((key, asc)) = keys.first() else {
            return Ok(n);
        };
        if keys
            .iter()
            .any(|(e, _)| super::super::exprcache::observable(ctx, e).is_some())
        {
            return Ok(n);
        }
        let child = &n.children[0];
        let (chain, _) = split_chain(child, ctx);
        let call = match key {
            Expr::Var(d) => {
                let bound = chain.iter().find_map(|c| match &c.kind {
                    Kind::Extend(v, e) if v == d => Some(e),
                    _ => None,
                });
                match bound {
                    Some(e) => e,
                    None => return Ok(n),
                }
            }
            e => e,
        };
        let cfg = config(ctx);
        let Some(dist) = distance_call(call, ctx, &cfg)? else {
            return Ok(n);
        };
        if !ctx.opt.spatial_knn || k == 0 {
            return Ok(n);
        }
        let dist = match dist {
            Ok(d) => d,
            Err(why) => {
                warn(
                    ctx,
                    NOT_KNN,
                    format!("nearest-neighbour order not used: {why}"),
                );
                return Ok(n);
            }
        };
        ctx.snap.check_index_config(AuxiliaryIndex::Geo)?;
        let w = dist.w;
        let knn = if *asc {
            knn_node(child, key, call, dist, k, ctx)?
        } else {
            Err("the order is descending".into())
        };
        Ok(match knn {
            Ok(node) => {
                let mut n = n;
                n.cost += node.cost - n.children[0].cost;
                n.children[0] = node;
                n
            }
            Err(why) => {
                warn(
                    ctx,
                    NOT_KNN,
                    format!(
                        "nearest-neighbour order on {} not used: {why}",
                        name(ctx, w)
                    ),
                );
                n
            }
        })
    }

    /// Whether the conjunct removes the rows whose ordering key is an error.
    fn drops_errors(e: &Expr, key: &str, call: &str, ctx: &Ctx) -> bool {
        let is_key = |x: &Expr| {
            let d = x.display(ctx);
            d == key || d == call
        };
        match e {
            Expr::Bound(v) => is_key(&Expr::Var(*v)),
            Expr::Cmp(a, b, _) => is_key(a) || is_key(b),
            _ => false,
        }
    }

    /// Whether every indexed/delta geometry for `pred` is guaranteed geographic (no
    /// projected CRS and no `too_large` skipped geometry whose CRS could be projected),
    /// so WGS 84 geodesic `lower_bound_m` is a sound lower bound for `distance(?w, q)`.
    fn predicate_all_geographic(view: &GeoView, base: &GeoBase, pred: Id, slot: u16) -> bool {
        let counts = base.column.counts();
        let no_known_projected = !counts
            .crs
            .keys()
            .any(|iri| crate::geo::crs::lookup(iri).is_some_and(|c| !c.is_geographic()));
        if counts.too_large == 0 && no_known_projected {
            return true;
        }
        if !base.slot_cert(slot).is_some_and(|c| c.is_clean_wgs84()) {
            return false;
        }
        let pred_u64 = pred.0;
        let no_pred_skipped = !view
            .overlay
            .skipped
            .iter()
            .chain(view.skipped.iter())
            .any(|r| r.p == pred_u64);
        let delta_geographic = view
            .overlay
            .rows
            .iter()
            .chain(view.tail.iter())
            .filter(|r| r.row.p == pred_u64)
            .all(|r| r.entry.crs().known().is_some_and(|c| c.is_geographic()));
        no_pred_skipped && delta_geographic
    }

    impl SpatialKnnSpec {
        /// A projected row can be closer in its own CRS than the next spherical
        /// bound. A retained radius already passed this check in `knn_node`, but
        /// an unbounded search needs the same proof before stopping at the kth key.
        pub(crate) fn can_prune_top_k(&self, ctx: &Ctx) -> bool {
            if !self.w_first || self.max_metres.is_some() {
                return true;
            }
            let Some(view) = ctx.snap.geo.as_deref() else {
                return false;
            };
            view.usable()
                .zip(view.predicate_slot(self.pred))
                .is_some_and(|(base, slot)| predicate_all_geographic(view, base, self.pred, slot))
        }
    }

    /// Target distance expression for k-NN upper-bound extraction.
    struct KnnDistRef<'a> {
        call_key: &'a str,
        w: VarId,
        w_first: bool,
        other_key: &'a str,
        metres_per_unit: f64,
    }

    /// Distance-expression unit factor if `x` refers to the same distance as `target`
    /// or to its unambiguous in-scope `Extend` target `bind_var`.
    fn knn_dist_ref_factor(
        x: &Expr,
        bind_var: Option<VarId>,
        target: &KnnDistRef<'_>,
        ctx: &Ctx,
    ) -> Result<Option<f64>> {
        if bind_var.is_some_and(|dv| matches!(x, Expr::Var(v) if *v == dv))
            || x.cache_key(ctx) == target.call_key
        {
            return Ok(Some(target.metres_per_unit));
        }
        let Some((fname, args)) = geof_call(x) else {
            return Ok(None);
        };
        let (a_w, a_other, factor) = match (fname, args.len()) {
            ("metricDistance", 2) => {
                if target.w_first {
                    (&args[0], &args[1], 1.0)
                } else {
                    (&args[1], &args[0], 1.0)
                }
            }
            ("distance", 3) => {
                let Some(val) = fold_const_checked(&args[2], ctx)? else {
                    return Ok(None);
                };
                let Some(iri) = unit_iri(&val) else {
                    return Ok(None);
                };
                let Some(u) = units::unit(&iri) else {
                    return Ok(None);
                };
                if u.kind != UnitKind::Length {
                    return Ok(None);
                }
                if target.w_first {
                    (&args[0], &args[1], u.factor)
                } else {
                    (&args[1], &args[0], u.factor)
                }
            }
            _ => return Ok(None),
        };
        if var(a_w) == Some(target.w) && a_other.cache_key(ctx) == target.other_key {
            Ok(Some(factor))
        } else {
            Ok(None)
        }
    }

    /// Inspect a single filter conjunct for a finite constant upper bound (`<` or `<=`)
    /// on the k-NN distance expression, tightening `max_metres` conservatively using the
    /// same outward-rounding rules as [`lateral_knn`].
    fn collect_knn_upper_bound(
        f: &Expr,
        bind_var: Option<VarId>,
        target: &KnnDistRef<'_>,
        ctx: &Ctx,
        max_metres: &mut Option<(f64, bool)>,
    ) -> Result<()> {
        let Expr::Cmp(a, b, op) = f else {
            return Ok(());
        };
        let oriented = if let Some(factor) = knn_dist_ref_factor(a.as_ref(), bind_var, target, ctx)?
        {
            Some((b.as_ref(), *op, factor))
        } else {
            knn_dist_ref_factor(b.as_ref(), bind_var, target, ctx)?.map(|factor| {
                (
                    a.as_ref(),
                    match *op {
                        CmpOp::Lt => CmpOp::Gt,
                        CmpOp::Le => CmpOp::Ge,
                        CmpOp::Gt => CmpOp::Lt,
                        CmpOp::Ge => CmpOp::Le,
                    },
                    factor,
                )
            })
        };
        let Some((other, norm_op, factor)) = oriented else {
            return Ok(());
        };
        if !matches!(norm_op, CmpOp::Lt | CmpOp::Le) {
            return Ok(());
        }
        let Some(val) = fold_const_checked(other, ctx)? else {
            return Ok(());
        };
        let Some(num) = number(&val) else {
            return Ok(());
        };
        if !num.is_finite() {
            return Ok(());
        }
        let incl = matches!(norm_op, CmpOp::Le);
        // `geo::search::exceeds_max_metres` adds a conservative `PRUNE_EPS_M` outward
        // rounding allowance when comparing lower bounds against `max_metres`, so exact
        // boundary matches (including `<= 0` when GeographicLib rounds tiny separations
        // to `0.0`) are never pruned.
        if num < 0.0 || (num == 0.0 && !incl) {
            tighten_max(max_metres, 0.0, false);
        } else if factor == 1.0 {
            tighten_max(max_metres, num, incl);
        } else {
            // Keep exact comparison in the original unit in the template's FILTER while
            // tightening the pruning envelope conservatively so `num * factor` rounding
            // never drops a boundary match.
            let prune_m = (num * factor).next_up().next_up();
            if prune_m.is_finite() {
                tighten_max(max_metres, prune_m, true);
            }
        }
        Ok(())
    }

    /// Estimate the cost of executing the `chain` unary/optional operators over one k-NN
    /// template batch of `batch_rows` rows emerging from `t_core`.
    fn chain_batch_cost(chain: &[&Node], mut rows: f64, ctx: &Ctx) -> f64 {
        let costing = plan::Costing::of(ctx);
        let mut cost = 0.0;
        for c in chain.iter().rev() {
            let orig_in = c.children[0].est.max(1.0);
            let ratio = (c.est / orig_in).clamp(0.0, 10.0);
            match &c.kind {
                Kind::Filter(_) | Kind::Extend(..) => {
                    cost += rows;
                    rows = (rows * ratio).max(if rows > 0.0 { 1.0 } else { 0.0 });
                }
                Kind::LeftJoin { .. } => {
                    let right = &c.children[1];
                    let out = (rows * ratio).max(rows);
                    let probe =
                        (ctx.opt.batched_join && ctx.opt.probed_optional && !ctx.calls_extensions)
                            .then(|| super::super::indexjoin::probe_side(right, ctx))
                            .flatten()
                            .and_then(|side| {
                                let keys = rows.max(1.0);
                                side.cost(keys, right.cost).filter(|&pc| pc < right.cost)
                            });
                    cost += match probe {
                        Some(pc) => pc + rows + out,
                        None => {
                            right.cost + plan::hash_base(costing.hash_build, rows, right.est) + out
                        }
                    };
                    rows = out;
                }
                Kind::KeyedLeftJoin { .. } | Kind::RangeLeftJoin { .. } => {
                    let right = &c.children[1];
                    let out = (rows * ratio).max(rows);
                    cost += right.cost + plan::hash_base(costing.hash_build, rows, right.est) + out;
                    rows = out;
                }
                Kind::HalfJoin { .. } => {
                    let right = &c.children[1];
                    let out = (rows * ratio).max(if rows > 0.0 { 1.0 } else { 0.0 });
                    cost += right.cost + plan::hash_base(costing.hash_build, rows, right.est) + out;
                    rows = out;
                }
                _ => {
                    cost += (c.cost - c.children[0].cost).max(0.0);
                }
            }
        }
        cost
    }

    /// Whether the geometry scan binding `w` was planned as a probed `IndexJoin` inside
    /// `core` (indicating a selective partner-first plan that avoided scanning `asWKT`).
    fn scan_probed_in_core(n: &Node, w: VarId) -> bool {
        match &n.kind {
            Kind::IndexJoin(j) => {
                j.probes
                    .iter()
                    .any(|p| p.scan.cols.iter().any(|&(_, v)| v == w))
                    || n.children.iter().any(|c| scan_probed_in_core(c, w))
            }
            _ => n.children.iter().any(|c| scan_probed_in_core(c, w)),
        }
    }

    fn knn_node(
        child: &Node,
        key: &Expr,
        call: &Expr,
        dist: Distance,
        k: usize,
        ctx: &Ctx,
    ) -> Result<std::result::Result<Node, String>> {
        /// Estimated row-unit cost of decoding a geometry and computing exact distance.
        const DIST_EVAL_COST: f64 = 16.0;
        /// Per-batch fixed overhead for cloning/building the template cursor.
        const BATCH_OVERHEAD: f64 = 32.0;

        let w = dist.w;
        if ctx.calls_extensions {
            return Ok(Err("the query calls application extensions".into()));
        }
        if super::super::join::inequality::node_observable(ctx, child) {
            return Ok(Err(
                "the query contains observable or side-effecting expressions".into(),
            ));
        }
        let unit = match dist.unit {
            Ok(u) => u,
            Err(why) => return Ok(Err(why)),
        };
        let metres_per_unit = match unit.kind {
            UnitKind::Length => unit.factor,
            UnitKind::Angle => return Ok(Err("the unit is an angle".into())),
            UnitKind::Area => return Ok(Err("the unit is not a length".into())),
        };
        if dist.q.empty {
            return Ok(Err("the constant geometry is empty".into()));
        }
        if !dist.q.crs.known().is_some_and(|c| c.is_geographic()) {
            return Ok(Err(
                "the constant geometry is not in longitude and latitude".into(),
            ));
        }
        let Some(view) = ctx.snap.geo.as_deref() else {
            return Ok(Err("the dataset has no spatial index".into()));
        };
        match view.state() {
            IndexState::Ready => {}
            IndexState::Building(p) => {
                return Ok(Err(format!(
                    "the spatial index is building ({:.0}%)",
                    p * 100.0
                )));
            }
            s => return Ok(Err(format!("the spatial index is {s}"))),
        }
        let Some(base) = view.usable() else {
            return Ok(Err("the spatial index is not usable".into()));
        };
        let (chain, core) = split_chain(child, ctx);
        let connected = connected_vars(core, w);
        let mut leaves = Vec::new();
        let mut filters = Vec::new();
        if !flatten(core, ctx, &connected, &mut leaves, &mut filters) {
            return Ok(Err(
                "the group is not a join of patterns under its filters and binds".into(),
            ));
        }
        let at: Vec<usize> = (0..leaves.len())
            .filter(|&i| leaves[i].vars.contains(&w))
            .collect();
        let [at] = at.as_slice() else {
            return Ok(Err(format!(
                "{} is bound by more than one pattern",
                name(ctx, w)
            )));
        };
        let scan_node = leaves.remove(*at);
        let Kind::Scan(spec) = &scan_node.kind else {
            return Ok(Err(format!("{} is not read by a plain scan", name(ctx, w))));
        };
        let spec = spec.clone();
        let Some(shape) = ScanShape::of(&spec).filter(|s| s.obj == w) else {
            return Ok(Err(format!("{} is not the object of a scan", name(ctx, w))));
        };
        let Some(slot) = view.predicate_slot(shape.pred) else {
            let p = ctx
                .plan_term(shape.pred)
                .map_or_else(|| "?".into(), |t| short(&t));
            return Ok(Err(format!("{p} is not an indexed predicate")));
        };
        if !scope_covers(&view.config, &shape.graph_filter(&spec), ctx)? {
            return Ok(Err(
                "the query reads graphs out of the spatial index's scope".into(),
            ));
        }

        // Identify unambiguous Extend scope for `key = Expr::Var(d)` and extract any
        // finite constant upper distance bound (`<` or `<=`) from filters in scope.
        let (bind_var, extend_pos, var_scope_clean) = match key {
            Expr::Var(d) => {
                let pos = chain
                    .iter()
                    .position(|c| matches!(&c.kind, Kind::Extend(v, _) if v == d));
                let clean = pos.is_some_and(|p| {
                    !chain[p].children[0].vars.contains(d)
                        && !chain[..p].iter().any(|c| match &c.kind {
                            Kind::Extend(v, _) => v == d,
                            Kind::LeftJoin { .. }
                            | Kind::KeyedLeftJoin { .. }
                            | Kind::RangeLeftJoin { .. } => c.children[1].vars.contains(d),
                            _ => false,
                        })
                        && !chain
                            .iter()
                            .any(|c| matches!(&c.kind, Kind::Extend(v, _) if *v == w))
                });
                (Some(*d), pos, clean)
            }
            _ => (
                None,
                None,
                !chain
                    .iter()
                    .any(|c| matches!(&c.kind, Kind::Extend(v, _) if *v == w)),
            ),
        };

        let call_key = call.cache_key(ctx);
        let other_key = match geof_call(call) {
            Some((_, args)) if args.len() >= 2 => args[usize::from(dist.w_first)].cache_key(ctx),
            _ => String::new(),
        };
        let target = KnnDistRef {
            call_key: &call_key,
            w,
            w_first: dist.w_first,
            other_key: &other_key,
            metres_per_unit,
        };
        let mut max_metres: Option<(f64, bool)> = None;
        if var_scope_clean || bind_var.is_none() {
            for (idx, c) in chain.iter().enumerate() {
                if let Kind::Filter(es) = &c.kind
                    && !super::super::join::inequality::node_observable(ctx, &c.children[0])
                {
                    let allow_var = var_scope_clean
                        && bind_var.is_some()
                        && extend_pos.is_some_and(|p| idx < p);
                    for e in es.iter().cloned().flat_map(Expr::conjuncts) {
                        collect_knn_upper_bound(
                            &e,
                            allow_var.then_some(bind_var).flatten(),
                            &target,
                            ctx,
                            &mut max_metres,
                        )?;
                    }
                }
            }
            if !super::super::join::inequality::node_observable(ctx, core) {
                for e in filters.iter().cloned().flat_map(Expr::conjuncts) {
                    collect_knn_upper_bound(&e, None, &target, ctx, &mut max_metres)?;
                }
            }
        }
        // When `?w` is the first argument, projected geometries measure Euclidean distance
        // in their own CRS whose scale factor can be < 1 relative to WGS 84 geodesics;
        // likewise, coordinates outside standard WGS 84 bounds (including polygon interior
        // rings) can wrap modulo 360° under geodesic distance below their spherical lower
        // bound. Leave those combinations on the unbounded path.
        if max_metres.is_some()
            && ((dist.w_first && !predicate_all_geographic(view, base, shape.pred, slot))
                || !view.all_in_wgs84_bounds()
                || !crate::geo::column::geom_all_coords_in_wgs84_bounds(&dist.q))
        {
            max_metres = None;
        }

        // rows whose distance is an error sort first, unless an in-scope filter on the
        // key removes them, or the scan is proven error-free on the WGS 84 fast path.
        let (key_text, call_text) = (key.display(ctx), call.display(ctx));
        let graph_filter = shape.graph_filter(&spec);
        let filter_drops_errors = chain
            .iter()
            .enumerate()
            .filter_map(|(idx, c)| match &c.kind {
                Kind::Filter(es) => Some((idx, es.iter())),
                _ => None,
            })
            .flat_map(|(idx, es)| {
                let allow_var =
                    var_scope_clean && bind_var.is_some() && extend_pos.is_some_and(|p| idx < p);
                es.map(move |e| (allow_var, e))
            })
            .chain(filters.iter().map(|e| (false, e)))
            .any(|(allow_var, e)| {
                e.clone().conjuncts().into_iter().any(|conj| {
                    if allow_var {
                        drops_errors(&conj, &key_text, &call_text, ctx)
                    } else {
                        drops_errors(&conj, &call_text, &call_text, ctx)
                    }
                })
            });
        let errors = !filter_drops_errors
            && !crate::geo::knn::scan_proven_error_free_wgs84(
                ctx,
                &spec,
                shape.pred,
                &dist.q,
                &graph_filter,
            )?;

        // Read the scan's connected patterns per batch, probing the batch's keys.
        // Independent components are joined on their own keys before crossing them
        // with the batch, so their joins do not enumerate a cross product first.
        let mut bound = scan_node.vars.clone();
        let mut joined = Vec::new();
        while !leaves.is_empty() {
            let Some(i) = leaves
                .iter()
                .position(|l| l.vars.iter().any(|v| bound.contains(v)))
            else {
                break;
            };
            let l = leaves.remove(i);
            bound.extend(l.vars.iter().copied());
            joined.push(l);
        }
        let has_partners = !joined.is_empty() || !leaves.is_empty();
        // `GRAPH ?g` binds `?g` via a `GraphNames` or named-graphs `Values` leaf, but
        // `NearestIter` already filters candidates by `graph_filter` (`GraphFilter::Named`),
        // so a lone graph-binding partner does not drop candidates from the spatial search.
        let only_graph_names = leaves.is_empty()
            && !joined.is_empty()
            && shape.graph_var().is_some_and(|gv| {
                joined.iter().all(|l| {
                    matches!(
                        l.kind,
                        Kind::GraphNames(_) | Kind::Values(_) | Kind::SharedValues(_)
                    ) && l.vars == [gv]
                })
            });
        let probed_in_core = scan_probed_in_core(core, w);

        // Estimate how many candidates the nearest-first search will draw before either
        // proving `k` rows or reaching `max_metres`.
        let scan_est = scan_node.est.max(1.0);
        let radius_cap = max_metres.and_then(|(r_m, incl)| {
            if r_m < 0.0 || (r_m == 0.0 && !incl) {
                return Some(0.0);
            }
            let bbox = dist.q.bbox84()?;
            let windows = radius_windows(bbox, r_m);
            Some(view.estimate(&[slot], &windows).min(scan_est))
        });
        let pass_rate = if only_graph_names {
            1.0
        } else {
            (core.est / scan_est).clamp(1.0 / scan_est, 1.0)
        };
        let cands_for_k = ((k as f64) / pass_rate).min(scan_est);
        let est_cands = match radius_cap {
            Some(cap) => cands_for_k.min(cap),
            None => cands_for_k,
        };

        // the template: a batch of the scan's rows joined with the other patterns, the
        // filters among them, then the operators above the joins
        let batch = k.saturating_mul(2).max(64) as f64;
        let eff_batch = batch.min(est_cands.max(1.0)).min(scan_est).max(1.0);
        let mut ph = Node::leaf(
            Kind::Values(Table::new(scan_node.vars.clone())),
            scan_node.vars.clone(),
            eff_batch,
            PLACEHOLDER.into(),
        );
        ph.dist = scan_node
            .vars
            .iter()
            .map(|&v| (v, eff_batch.min(scan_node.d(v))))
            .collect();
        let mut pending = filters.clone();
        let mut t = ready_filters(ph, &mut pending, ctx)?;
        for leaf in joined {
            t = plan::join(t, leaf, ctx);
            t = ready_filters(t, &mut pending, ctx)?;
        }
        while !leaves.is_empty() {
            let mut component = leaves.remove(0);
            while let Some(i) = leaves
                .iter()
                .position(|l| l.vars.iter().any(|v| component.vars.contains(v)))
            {
                component = plan::join(component, leaves.remove(i), ctx);
            }
            t = plan::join(t, component, ctx);
            t = ready_filters(t, &mut pending, ctx)?;
        }
        if !pending.is_empty() {
            return Ok(Err(
                "a probe filter needs bindings outside its join group".into()
            ));
        }
        t = super::super::indexjoin::fuse_stars(t, ctx);
        let t_core_cost = t.cost;
        for c in chain.iter().rev() {
            let mut c = (*c).clone();
            c.cost = c.cost - c.children[0].cost + t.cost;
            c.children[0] = t;
            c.sorted.clear();
            t = c;
        }
        let mut placeholder = Vec::new();
        if !path_to(&t, &mut placeholder) {
            return Ok(Err("the template lost its placeholder".into()));
        }

        // Compare estimated KNN candidate + repeated-template work against the original
        // selective plan when other join patterns are present.
        let batches = if est_cands <= 0.0 {
            0.0
        } else {
            (est_cands / eff_batch).ceil().max(1.0)
        };
        let batch_core_rows = (eff_batch * pass_rate).max(if est_cands > 0.0 { 1.0 } else { 0.0 });
        let t_batch_cost = t_core_cost + chain_batch_cost(&chain, batch_core_rows, ctx);
        let knn_out_est = if est_cands <= 0.0 {
            0.0
        } else {
            (est_cands * pass_rate).min(child.est).max(1.0)
        };
        let error_scan_cost = if errors { scan_est } else { 0.0 };
        let tree_search_cost =
            est_cands + 4.0 * view.levels() as f64 + 0.25 * est_cands * (est_cands + 2.0).log2();
        let knn_cost = error_scan_cost
            + tree_search_cost
            + batches * t_batch_cost
            + (batches - 1.0).max(0.0) * BATCH_OVERHEAD;
        if has_partners && !only_graph_names && (probed_in_core || batches >= 4.0) {
            let dist_eval_rows = extend_pos
                .map_or(child.est, |p| chain[p].children[0].est)
                .max(child.est);
            let k_log = (k as f64).max(2.0).log2() * 0.5;
            let orig_total = child.cost + dist_eval_rows * DIST_EVAL_COST + child.est * k_log;
            let knn_total = knn_cost + knn_out_est * DIST_EVAL_COST + knn_out_est * k_log;
            if knn_total > orig_total {
                return Ok(Err(format!(
                    "selective plan (cost {:.0}) beats nearest-neighbour search (cost {:.0})",
                    orig_total, knn_total
                )));
            }
        }

        let mut h = Fnv::new();
        h.field(format!("{spec:?}").as_bytes());
        h.field(&shape.pred.0.to_le_bytes());
        h.field(key_text.as_bytes());
        h.field(call_text.as_bytes());
        h.field(&(k as u64).to_le_bytes());
        h.field(&metres_per_unit.to_bits().to_le_bytes());
        h.field(&[u8::from(errors), u8::from(dist.w_first)]);
        match max_metres {
            Some((m, inc)) => {
                h.field(&[1]);
                h.field(&m.to_bits().to_le_bytes());
                h.field(&[u8::from(inc)]);
            }
            None => h.field(&[0]),
        }
        let bound_desc = match max_metres {
            Some((m, inc)) => {
                let cmp = if inc { "<=" } else { "<" };
                if m.fract() == 0.0 {
                    format!(" ({cmp} {m:.0}m)")
                } else {
                    format!(" ({cmp} {m}m)")
                }
            }
            None => String::new(),
        };
        let desc = format!(
            "{} k={k} {}{} {}{bound_desc}",
            name(ctx, w),
            dist.fname,
            dist.unit_text.map(|u| format!(" {u}")).unwrap_or_default(),
            summary(&dist.q)
        );
        let est = child.est.min(knn_out_est.max(k as f64));
        let cost = knn_cost;
        let mut dists = child.dist.clone();
        for d in dists.values_mut() {
            *d = d.min(est.max(1.0));
        }
        let knn = SpatialKnnSpec {
            scan: spec,
            pred: shape.pred,
            geom_var: w,
            subj_var: shape.subj_var(),
            graph_var: shape.graph_var(),
            q: Arc::new(dist.q),
            k,
            metres_per_unit,
            errors,
            placeholder,
            key: h.finish(),
            order: key.clone(),
            w_first: dist.w_first,
            max_metres,
        };
        Ok(Ok(Node {
            kind: Kind::SpatialKnn(Box::new(knn)),
            vars: child.vars.clone(),
            certain: child.certain.clone(),
            sorted: Vec::new(),
            est,
            cost,
            dist: dists,
            desc,
            children: vec![t],
        }))
    }

    /// The child positions from `n` to the placeholder leaf.
    fn path_to(n: &Node, path: &mut Vec<usize>) -> bool {
        if matches!(n.kind, Kind::Values(_)) && n.desc == PLACEHOLDER {
            return true;
        }
        for (i, c) in n.children.iter().enumerate() {
            path.push(i);
            if path_to(c, path) {
                return true;
            }
            path.pop();
        }
        false
    }

    fn split_ast_and(
        e: &spargebra::algebra::Expression,
        out: &mut Vec<spargebra::algebra::Expression>,
    ) {
        if let spargebra::algebra::Expression::And(a, b) = e {
            split_ast_and(a, out);
            split_ast_and(b, out);
        } else {
            out.push(e.clone());
        }
    }

    fn tighten_max(cur: &mut Option<(f64, bool)>, metres: f64, inclusive: bool) {
        *cur = Some(match *cur {
            None => (metres, inclusive),
            Some((m, inc)) => {
                if metres < m {
                    (metres, inclusive)
                } else if metres == m {
                    (m, inc && inclusive)
                } else {
                    (m, inc)
                }
            }
        });
    }

    /// Recognize `LATERAL { [SELECT ...] { body [BIND(dist AS ?d)] [FILTER ...] } ORDER BY ASC(dist) [...] LIMIT k }`
    /// where `body` is independent of `left` and plan it as a per-row [`SpatialKnnJoinSpec`].
    pub(super) fn lateral_knn(
        p: &mut plan::Planner<'_>,
        left: &Node,
        right: &spargebra::algebra::GraphPattern,
        g: &plan::ActiveGraph,
    ) -> Result<Option<Node>> {
        use spargebra::algebra::{GraphPattern as GP, OrderExpression};
        let ctx = p.ctx;
        if ctx.snap.derived_layer().is_some() || !ctx.opt.spatial_knn || ctx.calls_extensions {
            return Ok(None);
        }

        // 1. Optional outer Project (either above or below Slice: standard SPARQL
        // sub-SELECT parses as `Slice(Project(OrderBy(...)))`).
        let (proj_outer, after_outer_proj) = match right {
            GP::Project { inner, variables } => (
                Some(
                    variables
                        .iter()
                        .map(|v| ctx.var(v.as_str()))
                        .collect::<Vec<_>>(),
                ),
                inner.as_ref(),
            ),
            other => (None, other),
        };

        // 2. Required Slice with positive LIMIT.
        let GP::Slice {
            inner: after_slice,
            start: offset,
            length: Some(limit),
        } = after_outer_proj
        else {
            return Ok(None);
        };
        let (offset, limit) = (*offset, *limit);
        if limit == 0 {
            return Ok(None);
        }

        // Optional inner Project directly under Slice.
        let (proj_inner, after_proj) = match after_slice.as_ref() {
            GP::Project { inner, variables } if proj_outer.is_none() => (
                Some(
                    variables
                        .iter()
                        .map(|v| ctx.var(v.as_str()))
                        .collect::<Vec<_>>(),
                ),
                inner.as_ref(),
            ),
            other => (None, other),
        };
        let right_project = proj_outer.or(proj_inner);

        // 3. Required OrderBy with ascending primary key.
        let GP::OrderBy {
            inner: after_order,
            expression: order_exprs,
        } = after_proj
        else {
            return Ok(None);
        };
        let Some(OrderExpression::Asc(first_key_ast)) = order_exprs.first() else {
            return Ok(None);
        };
        let rest_order_ast = &order_exprs[1..];

        // 4. Peel outer Filter and Extend layers above the right body.
        let mut cur = after_order.as_ref();
        let mut peeled_filters = Vec::new();
        let mut peeled_extends = Vec::new();
        loop {
            match cur {
                GP::Filter { expr, inner } => {
                    split_ast_and(expr, &mut peeled_filters);
                    cur = inner.as_ref();
                }
                GP::Extend {
                    inner,
                    variable,
                    expression,
                } => {
                    peeled_extends.push((variable.clone(), expression.clone()));
                    cur = inner.as_ref();
                }
                _ => break,
            }
        }
        let body_core = cur;

        // 5. Identify the distance expression and optional bound distance variable.
        let first_key = p.compile_in_branch(first_key_ast, g)?;
        let (bind_dist_var, dist_expr) = match &first_key {
            &Expr::Var(dv) => {
                let Some(pos) = peeled_extends
                    .iter()
                    .position(|(v, _)| ctx.var(v.as_str()) == dv)
                else {
                    return Ok(None);
                };
                let (_, ext_ast) = peeled_extends.remove(pos);
                let compiled = p.compile_in_branch(&ext_ast, g)?;
                (Some(dv), compiled)
            }
            _ => (None, first_key.clone()),
        };

        // 6. Verify `dist_expr` is `geof:metricDistance(?a, ?b)` or `geof:distance(?a, ?b, const_unit)`.
        let Some((fname, args)) = geof_call(&dist_expr) else {
            return Ok(None);
        };
        let metres_per_unit = match fname {
            "metricDistance" if args.len() == 2 => 1.0,
            "distance" if args.len() == 3 => {
                let Some(val) = fold_const_checked(&args[2], ctx)? else {
                    return Ok(None);
                };
                let Some(iri) = unit_iri(&val) else {
                    return Ok(None);
                };
                let Some(u) = units::unit(&iri) else {
                    return Ok(None);
                };
                if u.kind != UnitKind::Length {
                    return Ok(None);
                }
                u.factor
            }
            _ => return Ok(None),
        };
        let (Some(v0), Some(v1)) = (var(&args[0]), var(&args[1])) else {
            return Ok(None);
        };
        if v0 == v1 {
            return Ok(None);
        }
        let (left_geom_var, right_geom_var, left_first) =
            match (left.vars.contains(&v0), left.vars.contains(&v1)) {
                (true, false) => (v0, v1, true),
                (false, true) => (v1, v0, false),
                _ => return Ok(None),
            };
        if p.subst.contains_key(&left_geom_var) {
            return Ok(None);
        }
        // Under SEP-0006 LATERAL scoping, a sub-SELECT Project hides variables it does
        // not project, so `left_geom_var` is only substituted if projected (or unprojected).
        if right_project
            .as_ref()
            .is_some_and(|proj| !proj.contains(&left_geom_var))
        {
            return Ok(None);
        }
        if bind_dist_var.is_some_and(|dv| left.vars.contains(&dv) || dv == right_geom_var) {
            return Ok(None);
        }

        // 7. Re-attach remaining non-distance Extends onto `right_base` (if independent of
        // `left` and `bind_dist_var`).
        let mut right_base = body_core.clone();
        for (v, expr_ast) in peeled_extends.into_iter().rev() {
            let compiled = p.compile_in_branch(&expr_ast, g)?;
            let ev = compiled.var_set();
            if !super::super::cache::deterministic(&compiled)
                || ev.iter().any(|x| left.vars.contains(x))
                || bind_dist_var.is_some_and(|dv| ev.contains(&dv))
                || left.vars.contains(&ctx.var(v.as_str()))
            {
                return Ok(None);
            }
            right_base = GP::Extend {
                inner: Box::new(right_base),
                variable: v,
                expression: expr_ast,
            };
        }

        // 8. Classify peeled filter conjuncts.
        let dist_text = dist_expr.display(ctx);
        let key_text = first_key.display(ctx);
        let dist_key = dist_expr.cache_key(ctx);
        // Recognizes either the bound/ordered distance expression (in `metres_per_unit`)
        // or an explicit `geof:metricDistance` call on the same pair and orientation (so
        // QLever's metre-based `maxDistance` stays exact without dividing and multiplying
        // through a kilometre binding unit, while non-metre separate `geof:distance`
        // filters keep exact comparison in their own unit).
        let dist_ref_factor = |x: &Expr| -> Result<Option<f64>> {
            if bind_dist_var.is_some_and(|dv| matches!(x, Expr::Var(v) if *v == dv))
                || x.cache_key(ctx) == dist_key
            {
                return Ok(Some(metres_per_unit));
            }
            let Some((fname, args)) = geof_call(x) else {
                return Ok(None);
            };
            if fname != "metricDistance" || args.len() != 2 {
                return Ok(None);
            }
            let (Some(a0), Some(a1)) = (var(&args[0]), var(&args[1])) else {
                return Ok(None);
            };
            let expected = if left_first {
                (left_geom_var, right_geom_var)
            } else {
                (right_geom_var, left_geom_var)
            };
            Ok(((a0, a1) == expected).then_some(1.0))
        };
        let mut drop_errors = false;
        let mut max_metres: Option<(f64, bool)> = None;
        let mut max_units: Option<(f64, bool)> = None;
        let mut post_filters = Vec::new();
        for f_ast in peeled_filters {
            let f = p.compile_in_branch(&f_ast, g)?;
            if let Expr::Bound(v) = f
                && bind_dist_var == Some(v)
            {
                drop_errors = true;
                continue;
            }
            if let Expr::Cmp(a, b, op) = &f {
                let oriented = if let Some(factor) = dist_ref_factor(a.as_ref())? {
                    Some((b.as_ref(), *op, factor))
                } else {
                    dist_ref_factor(b.as_ref())?.map(|factor| {
                        (
                            a.as_ref(),
                            match *op {
                                CmpOp::Lt => CmpOp::Gt,
                                CmpOp::Le => CmpOp::Ge,
                                CmpOp::Gt => CmpOp::Lt,
                                CmpOp::Ge => CmpOp::Le,
                            },
                            factor,
                        )
                    })
                };
                if let Some((other, norm_op, factor)) = oriented
                    && let Some(val) = fold_const_checked(other, ctx)?
                    && let Some(num) = number(&val)
                    && num.is_finite()
                {
                    drop_errors = true;
                    if num >= 0.0 {
                        match norm_op {
                            CmpOp::Lt | CmpOp::Le => {
                                let incl = matches!(norm_op, CmpOp::Le);
                                if factor == 1.0 {
                                    tighten_max(&mut max_metres, num, incl);
                                } else {
                                    // Keep exact comparison in the original unit (`max_units`)
                                    // while tightening the tree-pruning envelope conservatively
                                    // so `num * factor` rounding never drops a boundary match.
                                    let prune_m = (num * factor).next_up().next_up();
                                    tighten_max(&mut max_metres, prune_m, true);
                                    tighten_max(&mut max_units, num, incl);
                                }
                                continue;
                            }
                            _ => {}
                        }
                    }
                }
            }
            let fvars = f.var_set();
            let touches_left = fvars.iter().any(|x| left.vars.contains(x));
            let touches_dist = bind_dist_var.is_some_and(|dv| fvars.contains(&dv));
            if touches_left {
                return Ok(None);
            }
            if !touches_dist {
                right_base = GP::Filter {
                    expr: f_ast,
                    inner: Box::new(right_base),
                };
            } else {
                if !super::super::cache::deterministic(&f) {
                    return Ok(None);
                }
                if drops_errors(&f, &key_text, &dist_text, ctx) {
                    drop_errors = true;
                }
                post_filters.push(f);
            }
        }

        // 9. Verify `right_base` mentions no variable of `left`.
        let mut right_names = Vec::new();
        plan::collect_pattern_vars(&right_base, &mut right_names);
        if right_names.iter().any(|n| left.vars.contains(&ctx.var(n))) {
            return Ok(None);
        }

        // 10. Plan `right_base` once and verify purity & geometry binding.
        let right_node = p.plan(&right_base, g, Vec::new())?;
        if !right_node.vars.contains(&right_geom_var)
            || right_node.vars.iter().any(|v| left.vars.contains(v))
            || super::super::cache::key(&right_node, ctx).is_none()
        {
            return Ok(None);
        }

        // 11. Compile secondary ORDER BY keys: restrict to plain right-side variables and
        // constants so secondary key evaluation decodes directly through pre-admitted
        // term lookup without allocating uncharged computed intermediates.
        let mut rest_order = Vec::with_capacity(rest_order_ast.len());
        for oe in rest_order_ast {
            let (ast, asc) = match oe {
                OrderExpression::Asc(e) => (e, true),
                OrderExpression::Desc(e) => (e, false),
            };
            let compiled = p.compile_in_branch(ast, g)?;
            if !matches!(compiled, Expr::Var(_) | Expr::Const(_) | Expr::Lit(_, _)) {
                return Ok(None);
            }
            let ovars = compiled.var_set();
            if ovars.iter().any(|x| left.vars.contains(x)) {
                return Ok(None);
            }
            rest_order.push((compiled, asc));
        }

        // The per-row search replaces the distance expression, including
        // its configured model, even when the right side has no index.
        ctx.snap.check_index_config(AuxiliaryIndex::Geo)?;

        // 12. Compute output variables, certainty, cardinality, cost, cache key and description.
        let mut vars = left.vars.clone();
        let mut certain = left.certain.clone();
        let mut right_out = Vec::new();
        match &right_project {
            Some(proj) => {
                for &v in proj {
                    if !right_out.contains(&v) {
                        right_out.push(v);
                    }
                }
            }
            None => {
                right_out.extend(right_node.vars.iter().copied());
                if let Some(dv) = bind_dist_var
                    && !right_out.contains(&dv)
                {
                    right_out.push(dv);
                }
            }
        }
        for &v in &right_out {
            if !vars.contains(&v) {
                vars.push(v);
            }
            let is_right_certain =
                right_node.certain.contains(&v) || (bind_dist_var == Some(v) && drop_errors);
            if is_right_certain && !certain.contains(&v) {
                certain.push(v);
            }
        }
        let est = (left.est * (limit as f64).min(right_node.est.max(1.0))).max(1.0);
        let cost = left.cost
            + right_node.cost
            + left.est.max(1.0) * (limit as f64) * right_node.est.max(2.0).log2()
            + est;
        let dist = vars
            .iter()
            .map(|v| {
                let d = left
                    .dist
                    .get(v)
                    .or_else(|| right_node.dist.get(v))
                    .copied()
                    .unwrap_or(est);
                (*v, d.min(est))
            })
            .collect();
        let mut h = Fnv::new();
        h.field(b"spatial_knn_join");
        h.field(ctx.var_name(left_geom_var).as_bytes());
        h.field(ctx.var_name(right_geom_var).as_bytes());
        h.field(&[u8::from(left_first), u8::from(drop_errors)]);
        h.field(&metres_per_unit.to_bits().to_le_bytes());
        h.field(&(offset as u64).to_le_bytes());
        h.field(&(limit as u64).to_le_bytes());
        match max_metres {
            Some((m, inc)) => {
                h.field(&[1]);
                h.field(&m.to_bits().to_le_bytes());
                h.field(&[u8::from(inc)]);
            }
            None => h.field(&[0]),
        }
        match max_units {
            Some((u, inc)) => {
                h.field(&[1]);
                h.field(&u.to_bits().to_le_bytes());
                h.field(&[u8::from(inc)]);
            }
            None => h.field(&[0]),
        }
        match bind_dist_var {
            Some(v) => {
                h.field(&[1]);
                h.field(ctx.var_name(v).as_bytes());
            }
            None => h.field(&[0]),
        }
        match &right_project {
            Some(proj) => {
                h.field(&[1]);
                h.field(&(proj.len() as u64).to_le_bytes());
                for &v in proj {
                    h.field(ctx.var_name(v).as_bytes());
                }
            }
            None => h.field(&[0]),
        }
        h.field(&(post_filters.len() as u64).to_le_bytes());
        for f in &post_filters {
            h.field(f.cache_key(ctx).as_bytes());
        }
        h.field(&(rest_order.len() as u64).to_le_bytes());
        for (e, asc) in &rest_order {
            h.field(&[u8::from(*asc)]);
            h.field(e.cache_key(ctx).as_bytes());
        }
        let bound_desc = match (max_units, max_metres) {
            (Some((u, inc_u)), Some((m, inc_m))) => format!(
                " ({} {u} unit[{metres_per_unit}m], prune {} {m:.0}m)",
                if inc_u { "<=" } else { "<" },
                if inc_m { "<=" } else { "<" }
            ),
            (Some((u, inc_u)), None) => format!(
                " ({} {u} unit[{metres_per_unit}m])",
                if inc_u { "<=" } else { "<" }
            ),
            (None, Some((m, inc))) => format!(" ({} {m:.0}m)", if inc { "<=" } else { "<" }),
            (None, None) => String::new(),
        };
        let mut desc = format!(
            "per-row {} nearest {} to {}{}",
            limit,
            name(ctx, right_geom_var),
            name(ctx, left_geom_var),
            bound_desc
        );
        if !post_filters.is_empty() {
            let fs: Vec<_> = post_filters.iter().map(|f| f.display(ctx)).collect();
            desc.push_str(&format!(" filter[{}]", fs.join(" && ")));
        }
        if !rest_order.is_empty() {
            let os: Vec<_> = rest_order
                .iter()
                .map(|(e, asc)| {
                    format!("{}({})", if *asc { "ASC" } else { "DESC" }, e.display(ctx))
                })
                .collect();
            desc.push_str(&format!(" order[{}]", os.join(", ")));
        }
        let spec = SpatialKnnJoinSpec {
            left_geom_var,
            right_geom_var,
            left_first,
            metres_per_unit,
            bind_dist_var,
            max_metres,
            max_units,
            drop_errors,
            post_filters,
            rest_order,
            offset,
            limit,
            right_project,
            key: h.finish(),
        };
        Ok(Some(Node {
            kind: Kind::SpatialKnnJoin(Box::new(spec)),
            children: vec![left.clone(), right_node],
            vars,
            certain,
            sorted: Vec::new(),
            est,
            cost,
            dist,
            desc,
        }))
    }
}

#[cfg(all(test, feature = "geo"))]
mod tests {
    use super::super::ctx::{Ctx, Optimizations};
    use super::super::plan::{ActiveGraph, Planner};
    use super::super::{QueryOptions, QueryResult, query};
    use super::*;
    use crate::geo::GeoConfig;
    use crate::io::{RdfFormat, Source};
    use crate::sparql::exec::PlanInfo;
    use crate::store::{Snapshot, Store, StoreOptions};

    const PREFIXES: &str = "PREFIX ex: <http://example.org/> \
        PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
        PREFIX geof: <http://www.opengis.net/def/function/geosparql/> \
        PREFIX uom: <http://www.opengis.net/def/uom/OGC/1.0/> ";

    /// A grid of squares and their centre points.
    fn store() -> Store {
        let s = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from(
            "@prefix ex: <http://example.org/> .\n\
             @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
        );
        for i in 0..20 {
            for j in 0..10 {
                let (x, y) = (f64::from(i), f64::from(j));
                ttl.push_str(&format!(
                    "ex:s{i}_{j} a ex:Square ; geo:asWKT \"POLYGON(({x} {y}, {} {y}, {} {}, \
                     {x} {}, {x} {y}))\"^^geo:wktLiteral .\n\
                     ex:p{i}_{j} a ex:Point ; geo:asWKT \"POINT({} {})\"^^geo:wktLiteral .\n",
                    x + 1.0,
                    x + 1.0,
                    y + 1.0,
                    y + 1.0,
                    x + 0.5,
                    y + 0.5
                ));
            }
        }
        s.load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
        s
    }

    fn opts(on: bool) -> QueryOptions {
        let mut o = Optimizations::ALL;
        o.spatial_join = on;
        o.spatial_knn = on;
        QueryOptions {
            optimizations: Some(o),
            no_cache: true,
            ..Default::default()
        }
    }

    fn run(snap: &Arc<Snapshot>, q: &str, on: bool) -> QueryResult {
        query(snap.clone(), &format!("{PREFIXES}{q}"), &opts(on)).unwrap()
    }

    fn rows(r: &QueryResult) -> Vec<String> {
        let mut v: Vec<String> = r
            .test_application_rows()
            .into_iter()
            .map(|r| format!("{r:?}"))
            .collect();
        v.sort();
        v
    }

    fn find<'a>(p: &'a PlanInfo, op: &str) -> Option<&'a PlanInfo> {
        if p.operator == op {
            return Some(p);
        }
        p.children.iter().find_map(|c| find(c, op))
    }

    fn plan(snap: &Arc<Snapshot>, q: &str) -> (Ctx, Node) {
        let q = spargebra::SparqlParser::new()
            .parse_query(&format!("{PREFIXES}{q}"))
            .unwrap();
        let spargebra::Query::Select { pattern, .. } = q else {
            panic!()
        };
        let ctx = Ctx::new(snap.clone());
        let n = Planner::new(&ctx)
            .plan(&pattern, &ActiveGraph::Default, Vec::new())
            .unwrap();
        (ctx, n)
    }

    fn find_node<'a>(n: &'a Node, op: &str) -> Option<&'a Node> {
        if n.operator() == op {
            return Some(n);
        }
        n.children.iter().find_map(|c| find_node(c, op))
    }

    /// The result-cache key of the plan's `op` node.
    fn key(snap: &Arc<Snapshot>, q: &str, op: &str) -> String {
        let (ctx, n) = plan(snap, q);
        let node = find_node(&n, op).unwrap_or_else(|| panic!("{q}: no {op}"));
        super::super::cache::key(node, &ctx).unwrap().key
    }

    const JOIN: &str = "SELECT ?s ?p { ?s a ex:Square ; geo:asWKT ?ws . ?p a ex:Point ; \
        geo:asWKT ?wp FILTER(geof:sfContains(?ws, ?wp)) }";

    fn nearest(point: &str, k: usize, unit: &str) -> String {
        format!(
            "SELECT ?p ?d {{ ?p geo:asWKT ?w \
             BIND(geof:distance(?w, \"POINT({point})\"^^geo:wktLiteral, {unit}) AS ?d) \
             FILTER(BOUND(?d)) }} ORDER BY ?d LIMIT {k}"
        )
    }

    #[test]
    fn eager_and_cursor_emission_check_unprojected_keys_before_writing() {
        use super::OutputMap;
        use crate::id::Id;
        use crate::sparql::table::Table;
        let map = OutputMap::new(&[2, 1, 3], &[0, 1], &[2, 0]);
        let left = [Id(100), Id(101)];
        let mut row = [Id::UNDEF; 3];
        let mut out = Table::new(vec![2, 1, 3]);
        for key in [99, 100, 100] {
            let right = [Id(102), Id(key)];
            let previous = row;
            let accepted = map.write_row(&left, &right, &mut row);
            map.append(|i| left[i], |i| right[i], &mut out);
            assert_eq!(accepted, key == 100);
            if accepted {
                assert_eq!(row, [Id(102), Id(101), Id::UNDEF]);
                for (i, value) in row.iter().enumerate() {
                    assert_eq!(out.get(out.len() - 1, i), *value);
                }
            } else {
                assert_eq!(row, previous);
                assert!(out.cols.iter().all(Vec::is_empty));
            }
        }
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn shared_scan_keys_are_checked_for_each_spatial_pair() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from(
            "@prefix ex: <http://example.org/> . @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n",
        );
        // The geometries coincide in both groups. An unchecked Cartesian
        // expansion would duplicate every result with the other group.
        for group in 0..2 {
            for i in 0..48 {
                ttl.push_str(&format!(r#"ex:g{group} ex:left "POINT({i} 0)"^^geo:wktLiteral ; ex:right "POINT({i} 0)"^^geo:wktLiteral .
"#));
            }
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let q = "SELECT * { ?g ex:left ?a ; ex:right ?b . FILTER(geof:sfIntersects(?a, ?b)) }";
        let got = run(&snap, q, true);
        assert_eq!(rows(&got), rows(&run(&snap, q, false)));
        assert_eq!(rows(&got).len(), 96);
        assert!(
            find(got.plan(), "SpatialJoin").is_some(),
            "{:?}",
            got.plan()
        );
    }

    #[test]
    fn clustered_layer_estimate_ignores_unrelated_self_overlap() {
        let s = Store::in_memory(StoreOptions::default());
        let mut data = String::new();
        for i in 0..256 {
            for (p, x) in [("west", -100), ("east", 100)] {
                data.push_str(&format!("<urn:{p}{i}> <urn:{p}> \"POINT({x} 0)\"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .\n"));
            }
        }
        s.load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
        s.compact().unwrap();
        s.enable_geo(GeoConfig {
            predicates: vec!["urn:west".into(), "urn:east".into()],
            ..Default::default()
        })
        .unwrap();
        let snap = s.snapshot();
        let q =
            "SELECT ?a ?b { ?a <urn:west> ?x . ?b <urn:east> ?y FILTER(geof:sfIntersects(?x,?y)) }";
        let (ctx, root) = plan(&snap, q);
        let join = find_node(&root, "SpatialJoin").unwrap();
        let crate::sparql::plan::Kind::SpatialJoin(spec) = &join.kind else {
            unreachable!()
        };
        let prior = super::on::sample_share(&spec.test, &ctx).unwrap().unwrap();
        let exact = run(&snap, q, true);
        let c = find(exact.plan(), "SpatialJoin")
            .unwrap()
            .counters
            .as_ref()
            .unwrap();
        eprintln!(
            "cluster pairs=65536 prior_candidates={} layer_estimate={} actual_candidates={} actual_rows={}",
            prior * 65536.0,
            join.est,
            c["candidates"],
            exact.table().len()
        );
        assert!(prior > 0.4);
        assert_eq!(join.est, 1.0);
        assert_eq!(exact.table().len(), 0);
        assert_eq!(c["candidates"], 0);
    }

    #[test]
    fn cache_keys_cover_every_constant() {
        let s = store();
        s.enable_geo(GeoConfig::default()).unwrap();
        let snap = s.snapshot();
        let k = |q: &str| key(&snap, q, "SpatialKnn");
        let base = k(&nearest("3 3", 5, "uom:metre"));
        assert_eq!(base, k(&nearest("3 3", 5, "uom:metre")));
        for other in [
            nearest("3 3.5", 5, "uom:metre"),
            nearest("3 3", 6, "uom:metre"),
            nearest("3 3", 5, "uom:kilometre"),
            "SELECT ?p ?d { ?p geo:asWKT ?w \
             BIND(geof:distance(?w, \"POINT(3 3)\"^^geo:wktLiteral, uom:metre) AS ?d) \
             FILTER(?d <= 200000) } ORDER BY ?d LIMIT 5"
                .to_string(),
            "SELECT ?p ?d { ?p geo:asWKT ?w \
             BIND(geof:distance(?w, \"POINT(3 3)\"^^geo:wktLiteral, uom:metre) AS ?d) \
             FILTER(?d < 200000) } ORDER BY ?d LIMIT 5"
                .to_string(),
        ] {
            assert_ne!(base, k(&other), "{other}");
        }
        assert_ne!(
            k("SELECT ?p ?d { ?p geo:asWKT ?w \
               BIND(geof:distance(?w, \"POINT(3 3)\"^^geo:wktLiteral, uom:metre) AS ?d) \
               FILTER(?d <= 200000) } ORDER BY ?d LIMIT 5"),
            k("SELECT ?p ?d { ?p geo:asWKT ?w \
               BIND(geof:distance(?w, \"POINT(3 3)\"^^geo:wktLiteral, uom:metre) AS ?d) \
               FILTER(?d < 200000) } ORDER BY ?d LIMIT 5"),
        );
        assert_ne!(
            k("SELECT ?p ?d { ?p geo:asWKT ?w \
               BIND(geof:distance(?w, \"POINT(3 3)\"^^geo:wktLiteral, uom:metre) AS ?d) \
               FILTER(?d <= 200000) } ORDER BY ?d LIMIT 5"),
            k("SELECT ?p ?d { ?p geo:asWKT ?w \
               BIND(geof:distance(?w, \"POINT(3 3)\"^^geo:wktLiteral, uom:metre) AS ?d) \
               FILTER(?d <= 300000) } ORDER BY ?d LIMIT 5"),
        );
        let j = |r: u32| {
            key(
                &snap,
                &format!(
                    "SELECT ?a ?b {{ ?a geo:asWKT ?wa . ?b geo:asWKT ?wb \
                     FILTER(geof:metricDistance(?wa, ?wb) < {r}) }}"
                ),
                "SpatialJoin",
            )
        };
        assert_ne!(j(1000), j(2000));
        assert_eq!(j(1000), j(1000));
        assert_ne!(
            key(&snap, JOIN, "SpatialJoin"),
            key(
                &snap,
                &JOIN.replace("sfContains", "sfIntersects"),
                "SpatialJoin"
            )
        );
    }

    #[test]
    fn a_building_index_keeps_the_answers() {
        let s = store();
        s.pause_geo_build(true);
        s.enable_geo(GeoConfig::default()).unwrap();
        let snap = s.snapshot();
        // the join packs its own trees
        let fast = run(&snap, JOIN, true);
        assert_eq!(rows(&fast), rows(&run(&snap, JOIN, false)));
        assert_eq!(fast.table().len(), 200);
        let j = find(fast.plan(), "SpatialJoin").expect("joined");
        assert!(j.description.ends_with("[tree join]"), "{}", j.description);
        // the nearest-neighbour order waits for the index
        let q = nearest("3.2 3.2", 4, "uom:metre");
        let r = run(&snap, &q, true);
        assert!(find(r.plan(), "SpatialKnn").is_none());
        assert!(
            r.plan()
                .warnings
                .iter()
                .any(|w| w.code == "geo-not-knn" && w.message.contains("building")),
            "{:?}",
            r.plan().warnings
        );
        s.pause_geo_build(false);
        s.wait_geo();
        let snap = s.snapshot();
        let fast = run(&snap, &q, true);
        assert!(find(fast.plan(), "SpatialKnn").is_some());
        assert_eq!(rows(&fast), rows(&run(&snap, &q, false)));
        assert_eq!(rows(&fast), rows(&r));
        assert_eq!(run(&snap, JOIN, true).table().len(), 200);
    }

    #[test]
    fn clean_wgs84_knn_eliminates_error_scan_at_plan_time() {
        let s = store();
        s.compact().unwrap();
        s.enable_geo(GeoConfig::default()).unwrap();
        let snap = s.snapshot();
        // Without FILTER(BOUND(?d)), the clean WGS84 grid still sets errors=false.
        let q = "SELECT ?p ?d { ?p geo:asWKT ?w \
            BIND(geof:distance(?w, \"POINT(3.2 3.2)\"^^geo:wktLiteral, uom:metre) AS ?d) } \
            ORDER BY ?d ?p LIMIT 4";
        let (_, root) = plan(&snap, q);
        let knn = find_node(&root, "SpatialKnn").expect("SpatialKnn planned");
        let crate::sparql::plan::Kind::SpatialKnn(spec) = &knn.kind else {
            panic!("expected SpatialKnn");
        };
        assert!(
            !spec.errors,
            "clean WGS84 predicate must eliminate error scan"
        );
        let fast = run(&snap, q, true);
        let slow = run(&snap, q, false);
        assert_eq!(rows(&fast), rows(&slow));
        assert_eq!(
            find(fast.plan(), "SpatialKnn")
                .unwrap()
                .counters
                .as_ref()
                .unwrap()["errorRows"],
            0
        );
    }
}
