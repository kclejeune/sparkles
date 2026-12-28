//! Factorized aggregation (pre-aggregation / multiplicity pushdown) for branching joins.
//!
//! When an aggregation `GROUP BY keys (aggs)` sits over an inner-join tree (including
//! `Kind::Join` and `Kind::IndexJoin` / fused subject stars), any branch `R` whose
//! non-key variables are dead after the join contributes only a per-key multiplicity
//! `mult_R(k) >= 1` for each join key tuple `k` (provided every join key is certainly
//! bound on both sides, so SPARQL's `UNDEF`-compatibility rule cannot match across keys).
//!
//! Two exact rewrites apply:
//! 1. **Multiplicity-insensitive aggregates** (`MIN`, `MAX`, `COUNT(DISTINCT e)`,
//!    `SUM(DISTINCT e)`, `AVG(DISTINCT e)`, or bare `GROUP BY` with no aggregates):
//!    dead-variable branches are lowered to semi-joins (`Kind::HalfJoin { anti: false }`).
//! 2. **Multiplicity-sensitive aggregates** (`COUNT(*)`, `COUNT(e)`, `SUM(e)`, `AVG(e)`,
//!    optionally mixed with multiplicity-insensitive aggregates): dead-variable branches
//!    are pre-aggregated by their join keys `K` into `(K, mult_R)` (which single-scan
//!    branches lower directly to `Kind::GroupCountScan`), and the top aggregation runs as
//!    `Kind::WeightedGroup`, folding each surviving row in O(1) time with the exact product
//!    of its branch multiplicities (`u128` promoting to arbitrary-precision `BigInt`).
//!
//! For IEEE-754 `xsd:float` and `xsd:double` `SUM`/`AVG`, SPARQL 1.1/1.2 leaves join
//! multiset fold order unspecified; `WeightedGroup` scales each row in O(1) while
//! preserving `-0.0`, `NaN`, `±Inf`, and numeric promotion.

use super::bignum::{
    AGG_MAX_DEC_DIGITS, AGG_MAX_INT_DIGITS, AGG_SUM_SCRATCH_BYTES, BigDec, BigInt,
};
use super::ctx::{Charge, Ctx};
use super::expr::{Expr, Row, Val};
use super::indexjoin::{IndexJoinSpec, Probe};
use super::plan::{Agg, JoinAlgo, Kind, Node, ScanSpec, group, push_distinct_half_join};
use super::table::{Table, VarId};
use super::value::{Value, order_cmp};
use crate::error::{Error, Result};
use crate::id::{Id, Tag};
use crate::index::{O, P, S};
use crate::sparql::charged::{IdMap, IdSet};
use oxsdatatypes::{Double, Float};
use rustc_hash::FxHashSet;
use spargebra::algebra::AggregateFunction;
use std::cmp::Ordering;

/// Classification of the aggregate list for factorization eligibility.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AggClass {
    /// Every aggregate is insensitive to positive row multiplicity (e.g. `MIN`, `MAX`,
    /// `COUNT/SUM/AVG(DISTINCT expr)`, or no aggregates at all).
    MultiplicityInsensitive,
    /// All aggregates are exact under positive row weights (`COUNT(*)`, `COUNT(expr)`,
    /// `SUM(expr)`, `AVG(expr)`, plus any multiplicity-insensitive aggregates).
    WeightedExact,
    /// Contains an aggregate that cannot be factorized (e.g. `SAMPLE`, `GROUP_CONCAT`,
    /// `COUNT(DISTINCT *)`, `FOLD`, registered/custom aggregates, or non-deterministic /
    /// observable / `EXISTS` expressions).
    Ineligible,
}

fn classify_aggs(ctx: &Ctx, aggs: &[(VarId, Agg)]) -> AggClass {
    let mut needs_weights = false;
    for (_, agg) in aggs {
        if agg.fold.is_some() || agg.registered.is_some() {
            return AggClass::Ineligible;
        }
        if let Some(e) = &agg.expr
            && (e.has_exists()
                || super::exprcache::observable(ctx, e).is_some()
                || !super::cache::deterministic(e))
        {
            return AggClass::Ineligible;
        }
        match (&agg.func, agg.distinct, &agg.expr) {
            (AggregateFunction::Min | AggregateFunction::Max, _, Some(_)) => {}
            (
                AggregateFunction::Count | AggregateFunction::Sum | AggregateFunction::Avg,
                true,
                Some(_),
            ) => {}
            (AggregateFunction::Count, false, _) => {
                needs_weights = true;
            }
            (AggregateFunction::Sum | AggregateFunction::Avg, false, Some(_)) => {
                needs_weights = true;
            }
            _ => return AggClass::Ineligible,
        }
    }
    if needs_weights {
        AggClass::WeightedExact
    } else {
        AggClass::MultiplicityInsensitive
    }
}

fn live_vars(keys: &[VarId], aggs: &[(VarId, Agg)]) -> FxHashSet<VarId> {
    let mut live: FxHashSet<VarId> = keys.iter().copied().collect();
    let mut ev = Vec::new();
    for (_, agg) in aggs {
        if let Some(e) = &agg.expr {
            ev.clear();
            e.vars(&mut ev);
            live.extend(ev.iter().copied());
        }
    }
    live
}

fn expr_safe(ctx: &Ctx, e: &Expr) -> bool {
    !e.has_exists()
        && super::exprcache::observable(ctx, e).is_none()
        && super::cache::deterministic(e)
}

fn shared_vars(l: &Node, r: &Node) -> Vec<VarId> {
    l.vars
        .iter()
        .copied()
        .filter(|v| r.vars.contains(v))
        .collect()
}

fn count_star_agg() -> Agg {
    Agg {
        func: AggregateFunction::Count,
        expr: None,
        distinct: false,
        fold: None,
        registered: None,
    }
}

fn scan_node_from_spec(spec: ScanSpec, est: f64, desc: String) -> Node {
    let vars: Vec<VarId> = spec.cols.iter().map(|(_, v)| *v).collect();
    let mut cols = spec.cols.clone();
    cols.sort_by_key(|c| c.0);
    let sorted: Vec<VarId> = cols
        .into_iter()
        .take_while(|(kc, _)| *kc != spec.graph_col)
        .map(|(_, v)| v)
        .collect();
    let mut n = Node::leaf(Kind::Scan(spec), vars, est.max(1.0), desc);
    n.sorted = sorted;
    n
}

fn probe_scan_rows(ctx: &Ctx, spec: &ScanSpec) -> f64 {
    ctx.snap
        .count_checked(spec.perm, &spec.prefix, &|| ctx.check())
        .map_or(f64::INFINITY, |n| (n as f64).max(1.0))
}

fn probe_distinct_keys(ctx: &Ctx, spec: &ScanSpec, key: VarId, probe_rows: f64) -> f64 {
    let order = spec.perm.order();
    if let Some(pcol) = order[..spec.prefix.len()].iter().position(|c| *c == P)
        && let Some(stat) = ctx.snap.generation.stats.predicate(spec.prefix[pcol])
        && let Some(&(kcol, _)) = spec.cols.iter().find(|&&(_, v)| v == key)
    {
        let d = match order[kcol] {
            S => stat.distinct_subjects,
            O => stat.distinct_objects,
            _ => 0,
        };
        if d > 0 {
            return (d as f64).min(probe_rows);
        }
    }
    probe_rows.sqrt().max(1.0)
}

fn probe_node(ctx: &Ctx, probe: Probe) -> Node {
    let est = probe_scan_rows(ctx, &probe.scan);
    let vars: Vec<VarId> = probe.scan.cols.iter().map(|(_, v)| *v).collect();
    let desc = format!(
        "{:?} {}",
        probe.scan.perm,
        vars.iter()
            .map(|v| format!("?{}", ctx.var_name(*v)))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let scan = scan_node_from_spec(probe.scan, est, desc);
    if probe.filter.is_empty() {
        scan
    } else {
        let fdesc = probe
            .filter
            .iter()
            .map(|e| e.display(ctx))
            .collect::<Vec<_>>()
            .join(" && ");
        Node {
            kind: Kind::Filter(probe.filter),
            vars: scan.vars.clone(),
            certain: scan.certain.clone(),
            sorted: scan.sorted.clone(),
            est: (scan.est * 0.5).max(1.0),
            cost: scan.cost + scan.est * 0.5,
            dist: scan.dist.clone(),
            desc: fdesc,
            children: vec![scan],
        }
    }
}

fn can_pre_aggregate(ctx: &Ctx, branch: &Node, shared: &[VarId], live: &FxHashSet<VarId>) -> bool {
    if super::join::inequality::node_observable(ctx, branch) {
        return false;
    }
    let mut has_dead_non_key = false;
    for &v in &branch.vars {
        if !shared.contains(&v) {
            if live.contains(&v) {
                return false;
            }
            has_dead_non_key = true;
        }
    }
    has_dead_non_key
}

fn pre_aggregate_branch(
    ctx: &Ctx,
    branch: Node,
    shared: &[VarId],
    weight_vars: &mut Vec<VarId>,
) -> Node {
    let wvar = ctx.fresh_var();
    weight_vars.push(wvar);
    group(branch, shared.to_vec(), vec![(wvar, count_star_agg())], ctx)
}

fn combine_join_nodes(ctx: &Ctx, left: Node, right: Node, shared: Vec<VarId>) -> Node {
    let merge_ok =
        !shared.is_empty() && left.sorted.starts_with(&shared) && right.sorted.starts_with(&shared);
    let algo = if merge_ok {
        JoinAlgo::Merge
    } else {
        JoinAlgo::Hash
    };
    let mut vars = left.vars.clone();
    for &v in &right.vars {
        if !vars.contains(&v) {
            vars.push(v);
        }
    }
    let mut certain = left.certain.clone();
    for &v in &right.certain {
        if !certain.contains(&v) {
            certain.push(v);
        }
    }
    let sorted = if merge_ok { shared.clone() } else { Vec::new() };
    let est = left.est.max(1.0);
    let cost = left.cost + right.cost + left.est + right.est;
    let mut dist = left.dist.clone();
    for (&v, &d) in &right.dist {
        dist.entry(v).and_modify(|e| *e = e.min(d)).or_insert(d);
    }
    let desc = format!(
        "on {}",
        shared
            .iter()
            .map(|v| format!("?{}", ctx.var_name(*v)))
            .collect::<Vec<_>>()
            .join(" ")
    );
    Node {
        kind: Kind::Join { algo, keys: shared },
        children: vec![left, right],
        vars,
        certain,
        sorted,
        est,
        cost,
        dist,
        desc,
    }
}

fn refresh_join_metadata(ctx: &Ctx, node: &mut Node) {
    let shared = shared_vars(&node.children[0], &node.children[1]);
    let merge_ok = !shared.is_empty()
        && node.children[0].sorted.starts_with(&shared)
        && node.children[1].sorted.starts_with(&shared);
    let algo = if merge_ok {
        JoinAlgo::Merge
    } else {
        JoinAlgo::Hash
    };
    let mut vars = node.children[0].vars.clone();
    for &v in &node.children[1].vars {
        if !vars.contains(&v) {
            vars.push(v);
        }
    }
    let mut certain = node.children[0].certain.clone();
    for &v in &node.children[1].certain {
        if !certain.contains(&v) {
            certain.push(v);
        }
    }
    let sorted = if merge_ok { shared.clone() } else { Vec::new() };
    let desc = format!(
        "on {}",
        shared
            .iter()
            .map(|v| format!("?{}", ctx.var_name(*v)))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let (left, right) = (&node.children[0], &node.children[1]);
    let (est, model) = super::plan::join_est_with(left, right, &shared, ctx);
    let dist = super::plan::merge_dist(left, right, est, model);
    node.kind = Kind::Join { algo, keys: shared };
    node.vars = vars;
    node.certain = certain;
    node.sorted = sorted;
    node.est = est;
    node.dist = dist;
    node.desc = desc;
    node.cost =
        node.children[0].cost + node.children[1].cost + node.children[0].est + node.children[1].est;
}

fn is_same_key_inner_join(node: &Node, shared: &[VarId]) -> bool {
    matches!(
        &node.kind,
        Kind::Join { algo, keys } if *algo != JoinAlgo::Cross && keys.as_slice() == shared
    )
}

/// Partition `IndexJoin` probes into cost-justified dead-branch probes (only `key` is
/// shared with the input or other probes, all other probe variables are dead, and
/// extracting THIS probe into a standalone scan/pre-aggregation does not turn a selective
/// key-driven lookup into a broad full-prefix scan).
fn partition_dead_probes(
    ctx: &Ctx,
    input: &Node,
    key: VarId,
    probes: &[Probe],
    live: &FxHashSet<VarId>,
) -> Vec<bool> {
    let mut dead = vec![false; probes.len()];
    if !input.certain.contains(&key) || super::join::inequality::node_observable(ctx, input) {
        return dead;
    }
    let driver_keys = input.d(key).min(input.est).max(1.0);
    for (i, p) in probes.iter().enumerate() {
        if !p.filter.iter().all(|e| expr_safe(ctx, e)) {
            continue;
        }
        let pvars: Vec<VarId> = p.scan.cols.iter().map(|(_, v)| *v).collect();
        if !pvars.contains(&key) {
            continue;
        }
        let mut has_non_key = false;
        let mut ok = true;
        for &v in &pvars {
            if v == key {
                continue;
            }
            has_non_key = true;
            if live.contains(&v) || input.vars.contains(&v) {
                ok = false;
                break;
            }
            // Must not be referenced by any other probe.
            let shared_other = probes
                .iter()
                .enumerate()
                .any(|(j, other)| j != i && other.scan.cols.iter().any(|(_, ov)| *ov == v));
            if shared_other {
                ok = false;
                break;
            }
        }
        if !has_non_key || !ok {
            continue;
        }
        // Per-probe selectivity guard: compare THIS probe's standalone scan cost against
        // THIS probe's own estimated per-key fan-out and distinct-key coverage (never
        // using another probe's fan-out to authorize a full scan of a selective probe).
        let probe_rows = probe_scan_rows(ctx, &p.scan);
        if !probe_rows.is_finite() {
            continue;
        }
        let probe_distinct = probe_distinct_keys(ctx, &p.scan, key, probe_rows);
        let probe_fanout = (probe_rows / probe_distinct.max(1.0)).max(1.0);
        let probe_fanout = super::plan::degree(ctx, &p.scan, key)
            .map_or(probe_fanout, |max| probe_fanout.min(max as f64));
        let matched_rows = driver_keys * probe_fanout;
        if probe_fanout > 1.25 && probe_rows <= matched_rows * 4.0 {
            dead[i] = true;
        }
    }
    dead
}

fn rebuild_index_join(ctx: &Ctx, input: Node, key: VarId, probes: Vec<Probe>) -> Node {
    let mut vars = input.vars.clone();
    let mut certain = input.certain.clone();
    for p in &probes {
        for &(_, v) in &p.scan.cols {
            if !vars.contains(&v) {
                vars.push(v);
            }
            if !certain.contains(&v) {
                certain.push(v);
            }
        }
    }
    let desc = format!("on ?{} ({} probe(s))", ctx.var_name(key), probes.len());
    Node {
        kind: Kind::IndexJoin(Box::new(IndexJoinSpec { key, probes })),
        sorted: input.sorted.clone(),
        est: input.est,
        cost: input.cost + input.est,
        dist: input.dist.clone(),
        vars,
        certain,
        desc,
        children: vec![input],
    }
}

/// Lower dead `IndexJoin` probes into `HalfJoin { anti: false }` for
/// multiplicity-insensitive aggregations.
fn lower_index_join_semi(ctx: &Ctx, node: &mut Node, live: &FxHashSet<VarId>) {
    match &node.kind {
        Kind::Project(vars) if node.children.len() == 1 => {
            let next: FxHashSet<VarId> =
                vars.iter().copied().filter(|v| live.contains(v)).collect();
            lower_index_join_semi(ctx, &mut node.children[0], &next);
        }
        Kind::Filter(es) if node.children.len() == 1 => {
            if !es.iter().all(|e| expr_safe(ctx, e)) {
                return;
            }
            let mut next = live.clone();
            let mut ev = Vec::new();
            for e in es {
                ev.clear();
                e.vars(&mut ev);
                next.extend(ev.iter().copied());
            }
            lower_index_join_semi(ctx, &mut node.children[0], &next);
            node.vars = node.children[0].vars.clone();
            node.certain = node.children[0].certain.clone();
            node.sorted = node.children[0].sorted.clone();
        }
        Kind::Extend(v, e) if node.children.len() == 1 => {
            if !expr_safe(ctx, e) {
                return;
            }
            let v = *v;
            let mut next = live.clone();
            next.remove(&v);
            let mut ev = Vec::new();
            e.vars(&mut ev);
            next.extend(ev.iter().copied());
            lower_index_join_semi(ctx, &mut node.children[0], &next);
            node.vars = node.children[0].vars.clone();
            if !node.vars.contains(&v) {
                node.vars.push(v);
            }
            node.certain = node.children[0].certain.clone();
            node.sorted = node.children[0].sorted.clone();
        }
        Kind::HalfJoin { .. } | Kind::Minus { .. } if node.children.len() == 2 => {
            let shared = shared_vars(&node.children[0], &node.children[1]);
            let mut left_live: FxHashSet<VarId> = live
                .iter()
                .copied()
                .filter(|v| node.children[0].vars.contains(v))
                .collect();
            left_live.extend(shared.iter().copied());
            lower_index_join_semi(ctx, &mut node.children[0], &left_live);
            node.vars = node.children[0].vars.clone();
            node.certain = node.children[0].certain.clone();
            node.sorted = node.children[0].sorted.clone();
        }
        Kind::Join { .. } if node.children.len() == 2 => {
            let shared = shared_vars(&node.children[0], &node.children[1]);
            let mut left_live: FxHashSet<VarId> = live
                .iter()
                .copied()
                .filter(|v| node.children[0].vars.contains(v))
                .collect();
            left_live.extend(shared.iter().copied());
            let mut right_live: FxHashSet<VarId> = live
                .iter()
                .copied()
                .filter(|v| node.children[1].vars.contains(v))
                .collect();
            right_live.extend(shared.iter().copied());
            let (l, r) = node.children.split_at_mut(1);
            lower_index_join_semi(ctx, &mut l[0], &left_live);
            lower_index_join_semi(ctx, &mut r[0], &right_live);
            refresh_join_metadata(ctx, node);
        }
        Kind::IndexJoin(spec) if node.children.len() == 1 => {
            let key = spec.key;
            let dead_mask = partition_dead_probes(ctx, &node.children[0], key, &spec.probes, live);
            if !dead_mask.iter().any(|&d| d) {
                let mut input_live: FxHashSet<VarId> = live
                    .iter()
                    .copied()
                    .filter(|v| node.children[0].vars.contains(v))
                    .collect();
                input_live.insert(key);
                for p in &spec.probes {
                    for &(_, v) in &p.scan.cols {
                        if node.children[0].vars.contains(&v) {
                            input_live.insert(v);
                        }
                    }
                }
                lower_index_join_semi(ctx, &mut node.children[0], &input_live);
                return;
            }
            let owned = std::mem::replace(
                node,
                Node::leaf(Kind::Empty, Vec::new(), 0.0, String::new()),
            );
            let Kind::IndexJoin(spec) = owned.kind else {
                unreachable!()
            };
            let mut input = owned.children.into_iter().next().unwrap();
            let mut keep = Vec::new();
            let mut dead = Vec::new();
            for (p, is_dead) in spec.probes.into_iter().zip(dead_mask) {
                if is_dead {
                    dead.push(p);
                } else {
                    keep.push(p);
                }
            }
            let mut input_live: FxHashSet<VarId> = live
                .iter()
                .copied()
                .filter(|v| input.vars.contains(v))
                .collect();
            input_live.insert(key);
            for p in &keep {
                for &(_, v) in &p.scan.cols {
                    if input.vars.contains(&v) {
                        input_live.insert(v);
                    }
                }
            }
            lower_index_join_semi(ctx, &mut input, &input_live);
            let mut cur = if keep.is_empty() {
                input
            } else {
                rebuild_index_join(ctx, input, key, keep)
            };
            let desc = format!("on ?{}", ctx.var_name(key));
            for p in dead {
                let r = probe_node(ctx, p);
                let vars = cur.vars.clone();
                let certain = cur.certain.clone();
                let sorted = cur.sorted.clone();
                let dist = cur.dist.clone();
                let cur_est = cur.est;
                let cur_cost = cur.cost + r.cost;
                cur = Node {
                    kind: Kind::HalfJoin { anti: false },
                    children: vec![cur, r],
                    vars,
                    certain,
                    sorted,
                    est: cur_est,
                    cost: cur_cost,
                    dist,
                    desc: desc.clone(),
                };
            }
            *node = cur;
        }
        _ => {}
    }
}

/// Recursively pre-aggregate dead-variable inner-join branches into `(K, weight_var)`
/// subplans, appending each synthetic weight variable to `weight_vars`.
fn factorize_tree(
    ctx: &Ctx,
    node: &mut Node,
    live: &FxHashSet<VarId>,
    weight_vars: &mut Vec<VarId>,
) {
    match &node.kind {
        Kind::Project(vars) if node.children.len() == 1 => {
            let next: FxHashSet<VarId> =
                vars.iter().copied().filter(|v| live.contains(v)).collect();
            let prev = weight_vars.len();
            factorize_tree(ctx, &mut node.children[0], &next, weight_vars);
            let added = &weight_vars[prev..];
            if !added.is_empty() {
                if let Kind::Project(pvars) = &mut node.kind {
                    for &w in added {
                        if !pvars.contains(&w) {
                            pvars.push(w);
                        }
                    }
                }
                for &w in added {
                    if !node.vars.contains(&w) {
                        node.vars.push(w);
                    }
                    if !node.certain.contains(&w) {
                        node.certain.push(w);
                    }
                }
            }
            node.sorted = node.children[0]
                .sorted
                .iter()
                .take_while(|v| node.vars.contains(v))
                .copied()
                .collect();
        }
        Kind::Filter(es) if node.children.len() == 1 => {
            if !es.iter().all(|e| expr_safe(ctx, e)) {
                return;
            }
            let mut next = live.clone();
            let mut ev = Vec::new();
            for e in es {
                ev.clear();
                e.vars(&mut ev);
                next.extend(ev.iter().copied());
            }
            factorize_tree(ctx, &mut node.children[0], &next, weight_vars);
            node.vars = node.children[0].vars.clone();
            node.certain = node.children[0].certain.clone();
            node.sorted = node.children[0].sorted.clone();
        }
        Kind::Extend(v, e) if node.children.len() == 1 => {
            if !expr_safe(ctx, e) {
                return;
            }
            let v = *v;
            let mut next = live.clone();
            next.remove(&v);
            let mut ev = Vec::new();
            e.vars(&mut ev);
            next.extend(ev.iter().copied());
            factorize_tree(ctx, &mut node.children[0], &next, weight_vars);
            node.vars = node.children[0].vars.clone();
            if !node.vars.contains(&v) {
                node.vars.push(v);
            }
            node.certain = node.children[0].certain.clone();
            node.sorted = node.children[0].sorted.clone();
        }
        Kind::HalfJoin { .. } | Kind::Minus { .. } if node.children.len() == 2 => {
            let shared = shared_vars(&node.children[0], &node.children[1]);
            let mut left_live: FxHashSet<VarId> = live
                .iter()
                .copied()
                .filter(|v| node.children[0].vars.contains(v))
                .collect();
            left_live.extend(shared.iter().copied());
            factorize_tree(ctx, &mut node.children[0], &left_live, weight_vars);
            node.vars = node.children[0].vars.clone();
            node.certain = node.children[0].certain.clone();
            node.sorted = node.children[0].sorted.clone();
        }
        Kind::Join { algo, .. } if *algo != JoinAlgo::Cross && node.children.len() == 2 => {
            let shared = shared_vars(&node.children[0], &node.children[1]);
            if shared.is_empty() {
                return;
            }
            let all_certain = shared.iter().all(|k| {
                node.children[0].certain.contains(k) && node.children[1].certain.contains(k)
            });
            let both_non_observable =
                !super::join::inequality::node_observable(ctx, &node.children[0])
                    && !super::join::inequality::node_observable(ctx, &node.children[1]);
            let mut left_live: FxHashSet<VarId> = live
                .iter()
                .copied()
                .filter(|v| node.children[0].vars.contains(v))
                .collect();
            left_live.extend(shared.iter().copied());
            let mut right_live: FxHashSet<VarId> = live
                .iter()
                .copied()
                .filter(|v| node.children[1].vars.contains(v))
                .collect();
            right_live.extend(shared.iter().copied());

            let prev = weight_vars.len();
            if all_certain && both_non_observable {
                let pre_r = can_pre_aggregate(ctx, &node.children[1], &shared, live);
                let pre_l = can_pre_aggregate(ctx, &node.children[0], &shared, live);

                if pre_r {
                    if is_same_key_inner_join(&node.children[1], &shared) {
                        let before_r = weight_vars.len();
                        factorize_tree(ctx, &mut node.children[1], &right_live, weight_vars);
                        if weight_vars.len() == before_r {
                            let r = std::mem::replace(
                                &mut node.children[1],
                                Node::leaf(Kind::Empty, Vec::new(), 0.0, String::new()),
                            );
                            node.children[1] = pre_aggregate_branch(ctx, r, &shared, weight_vars);
                        }
                    } else {
                        let r = std::mem::replace(
                            &mut node.children[1],
                            Node::leaf(Kind::Empty, Vec::new(), 0.0, String::new()),
                        );
                        node.children[1] = pre_aggregate_branch(ctx, r, &shared, weight_vars);
                    }
                } else {
                    factorize_tree(ctx, &mut node.children[1], &right_live, weight_vars);
                }

                if pre_l {
                    if is_same_key_inner_join(&node.children[0], &shared) {
                        let before_l = weight_vars.len();
                        factorize_tree(ctx, &mut node.children[0], &left_live, weight_vars);
                        if weight_vars.len() == before_l {
                            let l = std::mem::replace(
                                &mut node.children[0],
                                Node::leaf(Kind::Empty, Vec::new(), 0.0, String::new()),
                            );
                            node.children[0] = pre_aggregate_branch(ctx, l, &shared, weight_vars);
                        }
                    } else {
                        let l = std::mem::replace(
                            &mut node.children[0],
                            Node::leaf(Kind::Empty, Vec::new(), 0.0, String::new()),
                        );
                        node.children[0] = pre_aggregate_branch(ctx, l, &shared, weight_vars);
                    }
                } else {
                    factorize_tree(ctx, &mut node.children[0], &left_live, weight_vars);
                }
            } else {
                // Either join keys are not certainly bound on both sides (SPARQL UNDEF
                // compatibility matches across keys) or one side is observable: do not
                // pre-aggregate across this join, but recurse into non-observable children.
                let (l, r) = node.children.split_at_mut(1);
                if !super::join::inequality::node_observable(ctx, &l[0]) {
                    factorize_tree(ctx, &mut l[0], &left_live, weight_vars);
                }
                if !super::join::inequality::node_observable(ctx, &r[0]) {
                    factorize_tree(ctx, &mut r[0], &right_live, weight_vars);
                }
            }

            if weight_vars.len() > prev {
                refresh_join_metadata(ctx, node);
            }
        }
        Kind::IndexJoin(spec) if node.children.len() == 1 => {
            let key = spec.key;
            let dead_mask = partition_dead_probes(ctx, &node.children[0], key, &spec.probes, live);
            if !dead_mask.iter().any(|&d| d) {
                let mut input_live: FxHashSet<VarId> = live
                    .iter()
                    .copied()
                    .filter(|v| node.children[0].vars.contains(v))
                    .collect();
                input_live.insert(key);
                for p in &spec.probes {
                    for &(_, v) in &p.scan.cols {
                        if node.children[0].vars.contains(&v) {
                            input_live.insert(v);
                        }
                    }
                }
                let prev = weight_vars.len();
                factorize_tree(ctx, &mut node.children[0], &input_live, weight_vars);
                if weight_vars.len() > prev {
                    for &w in &weight_vars[prev..] {
                        if !node.vars.contains(&w) {
                            node.vars.push(w);
                        }
                        if !node.certain.contains(&w) {
                            node.certain.push(w);
                        }
                    }
                    node.sorted = node.children[0].sorted.clone();
                }
                return;
            }
            let owned = std::mem::replace(
                node,
                Node::leaf(Kind::Empty, Vec::new(), 0.0, String::new()),
            );
            let Kind::IndexJoin(spec) = owned.kind else {
                unreachable!()
            };
            let mut input = owned.children.into_iter().next().unwrap();
            let mut keep = Vec::new();
            let mut dead = Vec::new();
            for (p, is_dead) in spec.probes.into_iter().zip(dead_mask) {
                if is_dead {
                    dead.push(p);
                } else {
                    keep.push(p);
                }
            }
            let mut input_live: FxHashSet<VarId> = live
                .iter()
                .copied()
                .filter(|v| input.vars.contains(v))
                .collect();
            input_live.insert(key);
            for p in &keep {
                for &(_, v) in &p.scan.cols {
                    if input.vars.contains(&v) {
                        input_live.insert(v);
                    }
                }
            }
            let mut cur = if keep.is_empty() {
                if can_pre_aggregate(ctx, &input, &[key], live) {
                    pre_aggregate_branch(ctx, input, &[key], weight_vars)
                } else {
                    factorize_tree(ctx, &mut input, &input_live, weight_vars);
                    input
                }
            } else {
                factorize_tree(ctx, &mut input, &input_live, weight_vars);
                rebuild_index_join(ctx, input, key, keep)
            };
            for p in dead {
                let pnode = probe_node(ctx, p);
                let pre = pre_aggregate_branch(ctx, pnode, &[key], weight_vars);
                cur = combine_join_nodes(ctx, cur, pre, vec![key]);
            }
            *node = cur;
        }
        _ => {}
    }
}

/// Extract a small inner join of ordinary scans regardless of which of its
/// inputs the join ordering made into index probes. A projection, a residual
/// filter or a non-inner join can change which rows reach the aggregate.
fn avg_scans<'a>(node: &'a Node, scans: &mut Vec<&'a ScanSpec>) -> Option<()> {
    match &node.kind {
        Kind::Scan(scan) => scans.push(scan),
        Kind::Sort(_) => avg_scans(&node.children[0], scans)?,
        Kind::Join { algo, .. } if *algo != JoinAlgo::Cross => {
            for child in &node.children {
                avg_scans(child, scans)?;
            }
        }
        Kind::IndexJoin(j) => {
            avg_scans(&node.children[0], scans)?;
            for p in &j.probes {
                if !p.filter.is_empty() || scans.len() >= 4 {
                    return None;
                }
                scans.push(&p.scan);
            }
        }
        _ => return None,
    }
    (scans.len() <= 4).then_some(())
}

/// Group values by their parent before multiplying them by the parent's
/// categories, or by the categories the parent lacks. Both SUMs must see
/// errors. In particular a failed inner SUM stays unbound and poisons the
/// outer SUM, even when COUNT omitted the failed argument.
pub(super) fn partial_avg(
    ctx: &Ctx,
    child: &mut Node,
    keys: &[VarId],
    aggs: &[(VarId, Agg)],
) -> Option<Node> {
    use super::expr::{ArithOp, Func};
    use super::plan::{join, ordinary_group, project};
    let ([feature], [(result, avg)]) = (keys, aggs) else {
        return None;
    };
    if !matches!(avg.func, AggregateFunction::Avg)
        || avg.distinct
        || avg.registered.is_some()
        || avg.fold.is_some()
        || ctx.aggregate_errors != super::AggregateErrors::default()
        || ctx.calls_extensions
        || ctx.snap.derived_layer().is_some()
        || child.vars.len() != 4
        || !child.certain.contains(feature)
    {
        return None;
    }
    let arg = avg.expr.as_ref()?;
    if !expr_safe(ctx, arg) {
        return None;
    }
    let [price] = *arg.var_set().as_slice() else {
        return None;
    };
    if price == *feature {
        return None;
    }
    // A partial SUM has to fit as an RDF term even if a later division
    // would shrink it. Allow floating casts, or stored numeric terms whose
    // integer and fractional digits plus 20 digits of growth fit together.
    match arg {
        Expr::Call(Func::Cast(dt), _)
            if matches!(
                dt.as_str(),
                "http://www.w3.org/2001/XMLSchema#float"
                    | "http://www.w3.org/2001/XMLSchema#double"
            ) => {}
        Expr::Var(_) => {
            let generation = &ctx.snap.generation;
            let bytes = generation
                .vocab
                .max_key_bound()
                .max(generation.dvocab.with(|v| v.max_key_len()));
            if bytes.saturating_mul(2).saturating_add(20) > super::bignum::MAX_DIGITS as u64 {
                return None;
            }
        }
        _ => return None,
    }
    let mut scans = Vec::with_capacity(4);
    let anti = match &child.kind {
        Kind::Filter(es) => {
            let [e] = es.as_slice() else { return None };
            let (spec, true) = super::exists::exists_of(e)? else {
                return None;
            };
            if super::exprcache::observable(ctx, e).is_some() {
                return None;
            }
            let cross = &child.children[0];
            if !matches!(
                cross.kind,
                Kind::Join {
                    algo: JoinAlgo::Cross,
                    ..
                }
            ) {
                return None;
            }
            let features = cross
                .children
                .iter()
                .position(|n| n.vars.as_slice() == keys)?;
            if super::join::inequality::node_observable(ctx, &cross.children[features]) {
                return None;
            }
            avg_scans(&cross.children[1 - features], &mut scans)?;
            Some((features, spec))
        }
        Kind::Join { .. } | Kind::IndexJoin(_) => {
            avg_scans(child, &mut scans)?;
            None
        }
        _ => return None,
    };
    // A value and its parent must be two properties of the same row
    // variable. No other column of that row survives partial grouping.
    let edge = |s: &ScanSpec| {
        if !s.eqs.is_empty() || s.cols.len() != 2 || s.prefix.len() != 1 || s.perm.order()[0] != P {
            return None;
        }
        let var = |component| {
            s.cols
                .iter()
                .find(|(c, _)| s.perm.order()[*c] == component)
                .map(|c| c.1)
        };
        Some((var(S)?, var(O)?))
    };
    let offer = scans
        .iter()
        .find_map(|s| edge(s).filter(|e| e.1 == price))?
        .0;
    let product = scans
        .iter()
        .find_map(|s| edge(s).filter(|e| e.0 == offer && e.1 != price))?
        .1;
    if product == *feature || offer == *feature || product == offer || price == offer {
        return None;
    }
    let feature_scan = if let Some((_, spec)) = anti {
        if !spec.vars.contains(&product)
            || !spec.vars.contains(feature)
            || spec.vars.contains(&price)
            || spec.vars.contains(&offer)
        {
            return None;
        }
        None
    } else {
        Some(
            scans
                .iter()
                .position(|s| edge(s) == Some((product, *feature)))?,
        )
    };
    let mut by_product = None;
    let mut by_price = None;
    let mut selection = None;
    for (i, scan) in scans.iter().enumerate() {
        if Some(i) == feature_scan {
            continue;
        }
        let target = match edge(scan) {
            Some(pair) if pair == (offer, product) => &mut by_product,
            Some(pair) if pair == (offer, price) => &mut by_price,
            None if scan.cols.len() == 1 && scan.cols[0].1 == product => &mut selection,
            _ => return None,
        };
        if target.replace(i).is_some() {
            return None;
        }
    }
    let (by_product, by_price) = (by_product?, by_price?);
    let (input, features, filter) = if let Some(index) = feature_scan {
        let leaf = |i: usize| {
            probe_node(
                ctx,
                Probe {
                    scan: scans[i].clone(),
                    filter: vec![],
                    star: None,
                },
            )
        };
        let mut products = leaf(by_product);
        if let Some(i) = selection {
            products = join(leaf(i), products, ctx);
        }
        (join(products, leaf(by_price), ctx), leaf(index), None)
    } else {
        let (index, _) = anti?;
        let mut node = std::mem::replace(child, Node::unit());
        let mut cross = node.children.pop()?;
        let features = cross.children.remove(index);
        (cross.children.pop()?, features, Some(node))
    };
    let (value, sum, count, total, rows) = (
        ctx.fresh_var(),
        ctx.fresh_var(),
        ctx.fresh_var(),
        ctx.fresh_var(),
        ctx.fresh_var(),
    );
    let extend = |input, var, expr: Expr| {
        let desc = format!("?{} = {}", ctx.var_name(var), expr.display(ctx));
        let mut node = Node::unary(Kind::Extend(var, expr), input, desc);
        node.vars.push(var);
        node.dist.insert(var, node.est);
        node
    };
    let agg = |func, v| Agg {
        func,
        expr: Some(Expr::Var(v)),
        ..count_star_agg()
    };
    let input = extend(input, value, arg.clone());
    let mut partial = ordinary_group(
        input,
        vec![product],
        vec![
            (sum, agg(AggregateFunction::Sum, value)),
            (count, agg(AggregateFunction::Count, value)),
        ],
        ctx,
    );
    partial.desc.push_str(" [partial AVG]");
    let mut joined = join(features, partial, ctx);
    if let Some(filter) = filter {
        joined = Node::unary(filter.kind, joined, filter.desc);
    }
    let grouped = ordinary_group(
        joined,
        keys.to_vec(),
        vec![
            (total, agg(AggregateFunction::Sum, sum)),
            (rows, agg(AggregateFunction::Sum, count)),
        ],
        ctx,
    );
    let quotient = Expr::Arith(
        Box::new(Expr::Var(total)),
        Box::new(Expr::Var(rows)),
        ArithOp::AvgDiv,
    );
    Some(project(
        extend(grouped, *result, quotient),
        vec![*feature, *result],
        ctx,
    ))
}

/// Attempt to factorize an aggregation `Group(keys, aggs, child)`.
///
/// Mutates `child` in-place when rewriting:
/// - For multiplicity-insensitive aggregates, lowers dead branches to `HalfJoin` and returns
///   `None` so `plan::group` wraps the rewritten child in a standard `Kind::Group`.
/// - For eligible multiplicity-sensitive aggregates,
///   pre-aggregates dead branches into per-key multiplicity subplans and returns
///   `Some(weight_vars)` to wrap in `Kind::WeightedGroup`.
pub(super) fn try_factorize_group(
    child: &mut Node,
    keys: &[VarId],
    aggs: &[(VarId, Agg)],
    ctx: &Ctx,
) -> Option<Vec<VarId>> {
    let class = classify_aggs(ctx, aggs);
    if class == AggClass::Ineligible {
        return None;
    }
    let live = live_vars(keys, aggs);

    if class == AggClass::MultiplicityInsensitive {
        push_distinct_half_join(ctx, child, &live);
        lower_index_join_semi(ctx, child, &live);
        return None;
    }

    // Grouped COUNT can carry the branch multiplicities as ordinary integer
    // arguments through partition files. Other weighted folds need their own
    // aggregate state, so keep their existing partitioned plan.
    if ctx.spill.is_some()
        && !keys.is_empty()
        && !aggs
            .iter()
            .all(|(_, a)| matches!(a.func, AggregateFunction::Count) && !a.distinct)
    {
        return None;
    }

    let mut weight_vars = Vec::new();
    factorize_tree(ctx, child, &live, &mut weight_vars);
    if weight_vars.is_empty() {
        None
    } else {
        Some(weight_vars)
    }
}

/// Construct a `Kind::WeightedGroup` plan node over a factorized `child`.
pub(super) fn weighted_group_node(
    child: Node,
    keys: Vec<VarId>,
    aggs: Vec<(VarId, Agg)>,
    weight_vars: Vec<VarId>,
    ctx: &Ctx,
) -> Node {
    let est = if keys.is_empty() {
        1.0
    } else {
        keys.iter()
            .map(|k| child.d(*k))
            .fold(1.0, f64::max)
            .min(child.est)
            .max(1.0)
    };
    let mut vars = keys.clone();
    vars.extend(aggs.iter().map(|(v, _)| *v));
    let mut desc = format!(
        "by {} aggs {} [factorized, {} weight{}]",
        keys.iter()
            .map(|v| format!("?{}", ctx.var_name(*v)))
            .collect::<Vec<_>>()
            .join(" "),
        aggs.iter()
            .map(|(v, a)| format!("?{}={:?}", ctx.var_name(*v), a.func))
            .collect::<Vec<_>>()
            .join(" "),
        weight_vars.len(),
        if weight_vars.len() == 1 { "" } else { "s" }
    );
    if ctx.aggregate_errors != super::AggregateErrors::default()
        && aggs.iter().any(|(_, a)| {
            matches!(
                a.func,
                AggregateFunction::Min | AggregateFunction::Max | AggregateFunction::Avg
            )
        })
    {
        desc.push_str(&format!(" [aggregate errors: {}]", ctx.aggregate_errors));
    }
    let dist = vars.iter().map(|&v| (v, est)).collect();
    let certain = keys
        .iter()
        .filter(|k| child.certain.contains(k))
        .copied()
        .collect();
    let mut child = child;
    let kind = if ctx.spill.is_some() && !keys.is_empty() {
        // COUNT contributes the product of the branch counts, or zero on
        // unbound/error. Bind computed arguments once before partitioning.
        // A balanced tree avoids linear expression depth for a many-arm star.
        fn product(vars: &[VarId]) -> Expr {
            if let [v] = vars {
                return Expr::Var(*v);
            }
            let (l, r) = vars.split_at(vars.len() / 2);
            Expr::Arith(
                Box::new(product(l)),
                Box::new(product(r)),
                super::expr::ArithOp::Mul,
            )
        }
        let weight = product(&weight_vars);
        let mut aggs = aggs;
        for (_, agg) in &mut aggs {
            debug_assert!(matches!(agg.func, AggregateFunction::Count) && !agg.distinct);
            let contribution = match agg.expr.take() {
                None => weight.clone(),
                Some(arg) => {
                    let column = match arg {
                        Expr::Var(v) => v,
                        expr => {
                            let v = ctx.fresh_var();
                            child =
                                Node::unary(Kind::Extend(v, expr), child, "COUNT argument".into());
                            child.vars.push(v);
                            child.dist.insert(v, child.est);
                            v
                        }
                    };
                    Expr::If(
                        Box::new(Expr::Bound(column)),
                        Box::new(weight.clone()),
                        Box::new(Expr::Const(Id::from_i64(0).unwrap())),
                    )
                }
            };
            agg.func = AggregateFunction::Sum;
            agg.expr = Some(contribution);
        }
        Kind::Group { keys, aggs }
    } else {
        Kind::WeightedGroup {
            keys,
            aggs,
            weight_vars,
        }
    };
    Node {
        kind,
        vars,
        certain,
        sorted: Vec::new(),
        est,
        cost: child.cost + child.est * 1.5,
        dist,
        desc,
        children: vec![child],
    }
}

// ------------------------------------------------------------------------------
// Arbitrary-precision O(1) weighted accumulators & WeightedGroup execution
// ------------------------------------------------------------------------------

/// Exact non-negative integer multiplicity or count, using `u128` on the fast path and
/// promoting cleanly to arbitrary-precision `BigInt` on overflow.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Weight {
    U128(u128),
    Big(Box<BigInt>),
}

impl Weight {
    #[inline]
    fn zero() -> Self {
        Self::U128(0)
    }

    #[inline]
    fn one() -> Self {
        Self::U128(1)
    }

    #[inline]
    fn is_zero(&self) -> bool {
        match self {
            Self::U128(n) => *n == 0,
            Self::Big(b) => b.is_zero(),
        }
    }

    fn heap_bytes(&self) -> u64 {
        match self {
            Self::U128(_) => 0,
            Self::Big(b) => size_of::<BigInt>() as u64 + b.heap_bytes(),
        }
    }

    fn to_bigint(&self) -> BigInt {
        match self {
            Self::U128(n) => BigInt::from_u128(*n),
            Self::Big(b) => (**b).clone(),
        }
    }

    fn to_f64(&self) -> f64 {
        match self {
            Self::U128(n) => *n as f64,
            Self::Big(b) => b.to_f64(),
        }
    }

    fn add_assign(&mut self, ctx: &Ctx, rhs: &Weight, charge: &Charge<'_>) -> Result<()> {
        if rhs.is_zero() {
            return Ok(());
        }
        let old_bytes = self.heap_bytes();
        match (&*self, rhs) {
            (Self::U128(a), Self::U128(b)) => {
                if let Some(sum) = a.checked_add(*b) {
                    *self = Self::U128(sum);
                    return Ok(());
                }
                let _scratch = ctx.charge(AGG_SUM_SCRATCH_BYTES)?;
                let bi = BigInt::from_u128(*a)
                    .checked_add_with_limit(&BigInt::from_u128(*b), AGG_MAX_INT_DIGITS)
                    .ok_or_else(|| Error::invalid("weighted count overflow"))?;
                let next = Self::Big(Box::new(bi));
                let new_bytes = next.heap_bytes();
                if new_bytes > old_bytes {
                    charge.add(new_bytes - old_bytes)?;
                }
                *self = next;
                Ok(())
            }
            _ => {
                let _scratch = ctx.charge(AGG_SUM_SCRATCH_BYTES)?;
                let bi = self
                    .to_bigint()
                    .checked_add_with_limit(&rhs.to_bigint(), AGG_MAX_INT_DIGITS)
                    .ok_or_else(|| Error::invalid("weighted count overflow"))?;
                let next = Self::Big(Box::new(bi));
                let new_bytes = next.heap_bytes();
                if new_bytes > old_bytes {
                    charge.add(new_bytes - old_bytes)?;
                }
                *self = next;
                Ok(())
            }
        }
    }

    fn mul_assign(&mut self, ctx: &Ctx, rhs: &Weight, charge: &Charge<'_>) -> Result<()> {
        if self.is_zero() || rhs.is_zero() {
            *self = Self::U128(0);
            return Ok(());
        }
        let old_bytes = self.heap_bytes();
        match (&*self, rhs) {
            (Self::U128(a), Self::U128(b)) => {
                if let Some(prod) = a.checked_mul(*b) {
                    *self = Self::U128(prod);
                    return Ok(());
                }
                let _scratch = ctx.charge(AGG_SUM_SCRATCH_BYTES)?;
                let bi = BigInt::from_u128(*a)
                    .checked_mul_with_limit(&BigInt::from_u128(*b), AGG_MAX_INT_DIGITS)
                    .ok_or_else(|| Error::invalid("weighted multiplicity overflow"))?;
                let next = Self::Big(Box::new(bi));
                let new_bytes = next.heap_bytes();
                if new_bytes > old_bytes {
                    charge.add(new_bytes - old_bytes)?;
                }
                *self = next;
                Ok(())
            }
            _ => {
                let _scratch = ctx.charge(AGG_SUM_SCRATCH_BYTES)?;
                let bi = self
                    .to_bigint()
                    .checked_mul_with_limit(&rhs.to_bigint(), AGG_MAX_INT_DIGITS)
                    .ok_or_else(|| Error::invalid("weighted multiplicity overflow"))?;
                let next = Self::Big(Box::new(bi));
                let new_bytes = next.heap_bytes();
                if new_bytes > old_bytes {
                    charge.add(new_bytes - old_bytes)?;
                }
                *self = next;
                Ok(())
            }
        }
    }

    fn intern(&self, ctx: &Ctx) -> Result<Id> {
        match self {
            Self::U128(n) => {
                if let Ok(i) = i64::try_from(*n)
                    && let Some(id) = Id::from_i64(i)
                {
                    return Ok(id);
                }
                ctx.try_intern_value(&Value::from_bigint(BigInt::from_u128(*n)))
            }
            Self::Big(b) => ctx.try_intern_value(&Value::from_bigint((**b).clone())),
        }
    }
}

fn value_retained_bytes(v: &Value) -> u64 {
    match v {
        Value::Iri(s) | Value::BNode(s) | Value::Str(s) => s.len() as u64 + 24,
        Value::Lang(s, l) => (s.len() + l.len()) as u64 + 48,
        Value::LangDir(s, l, _) => (s.len() + l.len()) as u64 + 56,
        Value::Other { lex, dt } => (lex.len() + dt.len()) as u64 + 48,
        Value::BigInteger(b) => b.heap_bytes() + 24,
        Value::BigDecimal(b) => b.heap_bytes() + 24,
        Value::Triple(_) => 128,
        _ => 0,
    }
}

fn resize_delta(charge: &Charge<'_>, old: u64, new: u64) -> Result<()> {
    if new > old {
        charge.add(new - old)
    } else if old > new {
        let cur = charge.bytes();
        charge.resize(cur.saturating_sub(old - new))
    } else {
        Ok(())
    }
}

enum WeightedSum {
    Empty,
    Int(i128),
    BigInt(Box<BigInt>),
    BigDec(Box<BigDec>),
    Float(f32),
    Double(f64),
    Error,
}

impl WeightedSum {
    fn heap_bytes(&self) -> u64 {
        match self {
            Self::BigInt(b) => size_of::<BigInt>() as u64 + b.heap_bytes(),
            Self::BigDec(b) => size_of::<BigDec>() as u64 + b.heap_bytes(),
            _ => 0,
        }
    }

    fn add_weighted_value(
        &mut self,
        ctx: &Ctx,
        id: Id,
        weight: &Weight,
        charge: &Charge<'_>,
    ) -> Result<()> {
        if matches!(self, Self::Error) {
            return Ok(());
        }
        if id.is_undef() {
            let old = self.heap_bytes();
            *self = Self::Error;
            resize_delta(charge, old, 0)?;
            return Ok(());
        }
        let old_bytes = self.heap_bytes();

        // Fast path for inline integers.
        if id.tag() == Tag::Int {
            let x = id.as_i64();
            match self {
                Self::Empty => {
                    if let Weight::U128(w) = weight
                        && let Ok(wi) = i128::try_from(*w)
                        && let Some(prod) = i128::from(x).checked_mul(wi)
                    {
                        *self = Self::Int(prod);
                        return Ok(());
                    }
                    let _scratch = ctx.charge(AGG_SUM_SCRATCH_BYTES)?;
                    match BigInt::from_i64(x)
                        .checked_mul_with_limit(&weight.to_bigint(), AGG_MAX_INT_DIGITS)
                    {
                        Some(p) => {
                            let next = Self::BigInt(Box::new(p));
                            resize_delta(charge, old_bytes, next.heap_bytes())?;
                            *self = next;
                        }
                        None => {
                            *self = Self::Error;
                            resize_delta(charge, old_bytes, 0)?;
                        }
                    }
                    return Ok(());
                }
                Self::Int(cur) => {
                    if let Weight::U128(w) = weight
                        && let Ok(wi) = i128::try_from(*w)
                        && let Some(prod) = i128::from(x).checked_mul(wi)
                        && let Some(sum) = cur.checked_add(prod)
                    {
                        *cur = sum;
                        return Ok(());
                    }
                    let _scratch = ctx.charge(AGG_SUM_SCRATCH_BYTES)?;
                    let term = BigInt::from_i64(x)
                        .checked_mul_with_limit(&weight.to_bigint(), AGG_MAX_INT_DIGITS);
                    match term.and_then(|t| {
                        BigInt::from_i128(*cur).checked_add_with_limit(&t, AGG_MAX_INT_DIGITS)
                    }) {
                        Some(s) => {
                            let next = Self::BigInt(Box::new(s));
                            resize_delta(charge, old_bytes, next.heap_bytes())?;
                            *self = next;
                        }
                        None => {
                            *self = Self::Error;
                            resize_delta(charge, old_bytes, 0)?;
                        }
                    }
                    return Ok(());
                }
                _ => {}
            }
        }

        let decode = ctx.charge(0)?;
        let Some(val) = ctx.value_checked_into(id, &decode)? else {
            *self = Self::Error;
            resize_delta(charge, old_bytes, 0)?;
            return Ok(());
        };

        match val {
            Value::Integer(v) => {
                let bi = BigInt::from_i64(i64::from(v));
                self.add_bigint_weighted(ctx, &bi, weight, charge)?;
            }
            Value::BigInteger(b) => {
                self.add_bigint_weighted(ctx, &b, weight, charge)?;
            }
            Value::Decimal(d) => {
                let bd = BigDec::from_oxs_decimal(d);
                self.add_bigdec_weighted(ctx, &bd, weight, charge)?;
            }
            Value::BigDecimal(b) => {
                self.add_bigdec_weighted(ctx, &b, weight, charge)?;
            }
            Value::Float(f) => {
                // Scale in f64 (with BigDec fallback if weight >= 2^1024) so e.g.
                // 2^-100 * 2^129 does not overflow f32 prematurely, and if the subtotal
                // is already Double keep full f64 precision.
                let scaled_f64 = scale_f64(ctx, f64::from(f32::from(f)), weight)?;
                if matches!(self, Self::Double(_)) {
                    self.add_f64_term(scaled_f64, charge)?;
                } else {
                    self.add_f32_term(scaled_f64 as f32, charge)?;
                }
            }
            Value::Double(d) => {
                let term = scale_f64(ctx, f64::from(d), weight)?;
                self.add_f64_term(term, charge)?;
            }
            _ => {
                *self = Self::Error;
                resize_delta(charge, old_bytes, 0)?;
            }
        }
        Ok(())
    }

    fn add_bigint_weighted(
        &mut self,
        ctx: &Ctx,
        x: &BigInt,
        weight: &Weight,
        charge: &Charge<'_>,
    ) -> Result<()> {
        let old_bytes = self.heap_bytes();
        let _scratch = ctx.charge(AGG_SUM_SCRATCH_BYTES)?;
        let Some(term) = x.checked_mul_with_limit(&weight.to_bigint(), AGG_MAX_INT_DIGITS) else {
            *self = Self::Error;
            resize_delta(charge, old_bytes, 0)?;
            return Ok(());
        };
        match self {
            Self::Empty => {
                if let Some(v) = term.to_i128() {
                    *self = Self::Int(v);
                } else {
                    let next = Self::BigInt(Box::new(term));
                    resize_delta(charge, old_bytes, next.heap_bytes())?;
                    *self = next;
                }
            }
            Self::Int(cur) => {
                if let Some(v) = term.to_i128()
                    && let Some(sum) = cur.checked_add(v)
                {
                    *cur = sum;
                    return Ok(());
                }
                match BigInt::from_i128(*cur).checked_add_with_limit(&term, AGG_MAX_INT_DIGITS) {
                    Some(s) => {
                        let next = Self::BigInt(Box::new(s));
                        resize_delta(charge, old_bytes, next.heap_bytes())?;
                        *self = next;
                    }
                    None => {
                        *self = Self::Error;
                        resize_delta(charge, old_bytes, 0)?;
                    }
                }
            }
            Self::BigInt(cur) => match cur.checked_add_with_limit(&term, AGG_MAX_INT_DIGITS) {
                Some(s) => {
                    let next = Self::BigInt(Box::new(s));
                    resize_delta(charge, old_bytes, next.heap_bytes())?;
                    *self = next;
                }
                None => {
                    *self = Self::Error;
                    resize_delta(charge, old_bytes, 0)?;
                }
            },
            Self::BigDec(cur) => {
                let dec_term = BigDec::from_bigint(term);
                match cur.checked_add_with_limit(&dec_term, AGG_MAX_DEC_DIGITS) {
                    Some(s) => {
                        let next = Self::BigDec(Box::new(s));
                        resize_delta(charge, old_bytes, next.heap_bytes())?;
                        *self = next;
                    }
                    None => {
                        *self = Self::Error;
                        resize_delta(charge, old_bytes, 0)?;
                    }
                }
            }
            Self::Float(cur) => {
                *cur += term.to_f32();
            }
            Self::Double(cur) => {
                *cur += term.to_f64();
            }
            Self::Error => {}
        }
        Ok(())
    }

    fn add_bigdec_weighted(
        &mut self,
        ctx: &Ctx,
        x: &BigDec,
        weight: &Weight,
        charge: &Charge<'_>,
    ) -> Result<()> {
        let old_bytes = self.heap_bytes();
        let _scratch = ctx.charge(AGG_SUM_SCRATCH_BYTES)?;
        let w_dec = BigDec::from_bigint(weight.to_bigint());
        let Some(term) = x.checked_mul_with_limit(&w_dec, AGG_MAX_DEC_DIGITS) else {
            *self = Self::Error;
            resize_delta(charge, old_bytes, 0)?;
            return Ok(());
        };
        match self {
            Self::Empty => {
                let next = Self::BigDec(Box::new(term));
                resize_delta(charge, old_bytes, next.heap_bytes())?;
                *self = next;
            }
            Self::Int(cur) => {
                let cur_dec = BigDec::from_bigint(BigInt::from_i128(*cur));
                match cur_dec.checked_add_with_limit(&term, AGG_MAX_DEC_DIGITS) {
                    Some(s) => {
                        let next = Self::BigDec(Box::new(s));
                        resize_delta(charge, old_bytes, next.heap_bytes())?;
                        *self = next;
                    }
                    None => {
                        *self = Self::Error;
                        resize_delta(charge, old_bytes, 0)?;
                    }
                }
            }
            Self::BigInt(cur) => {
                let cur_dec = BigDec::from_bigint((**cur).clone());
                match cur_dec.checked_add_with_limit(&term, AGG_MAX_DEC_DIGITS) {
                    Some(s) => {
                        let next = Self::BigDec(Box::new(s));
                        resize_delta(charge, old_bytes, next.heap_bytes())?;
                        *self = next;
                    }
                    None => {
                        *self = Self::Error;
                        resize_delta(charge, old_bytes, 0)?;
                    }
                }
            }
            Self::BigDec(cur) => match cur.checked_add_with_limit(&term, AGG_MAX_DEC_DIGITS) {
                Some(s) => {
                    let next = Self::BigDec(Box::new(s));
                    resize_delta(charge, old_bytes, next.heap_bytes())?;
                    *self = next;
                }
                None => {
                    *self = Self::Error;
                    resize_delta(charge, old_bytes, 0)?;
                }
            },
            Self::Float(cur) => {
                *cur += term.to_f32();
            }
            Self::Double(cur) => {
                *cur += term.to_f64();
            }
            Self::Error => {}
        }
        Ok(())
    }

    fn add_f32_term(&mut self, term: f32, charge: &Charge<'_>) -> Result<()> {
        let old_bytes = self.heap_bytes();
        match self {
            // Match ordinary SUM's `0 + (-0.0) = +0.0` semantics.
            Self::Empty => *self = Self::Float(0.0f32 + term),
            Self::Int(cur) => *self = Self::Float((*cur as f32) + term),
            Self::BigInt(cur) => {
                let v = cur.to_f32() + term;
                *self = Self::Float(v);
                resize_delta(charge, old_bytes, 0)?;
            }
            Self::BigDec(cur) => {
                let v = cur.to_f32() + term;
                *self = Self::Float(v);
                resize_delta(charge, old_bytes, 0)?;
            }
            Self::Float(cur) => *cur += term,
            Self::Double(cur) => *cur += f64::from(term),
            Self::Error => {}
        }
        Ok(())
    }

    fn add_f64_term(&mut self, term: f64, charge: &Charge<'_>) -> Result<()> {
        let old_bytes = self.heap_bytes();
        match self {
            // Match ordinary SUM's `0 + (-0.0) = +0.0` semantics.
            Self::Empty => *self = Self::Double(0.0f64 + term),
            Self::Int(cur) => *self = Self::Double((*cur as f64) + term),
            Self::BigInt(cur) => {
                let v = cur.to_f64() + term;
                *self = Self::Double(v);
                resize_delta(charge, old_bytes, 0)?;
            }
            Self::BigDec(cur) => {
                let v = cur.to_f64() + term;
                *self = Self::Double(v);
                resize_delta(charge, old_bytes, 0)?;
            }
            Self::Float(cur) => *self = Self::Double(f64::from(*cur) + term),
            Self::Double(cur) => *cur += term,
            Self::Error => {}
        }
        Ok(())
    }
}

fn scale_f64(ctx: &Ctx, x: f64, weight: &Weight) -> Result<f64> {
    if x == 0.0 || !x.is_finite() {
        // `weight >= 1` is always a finite positive integer, so 0 * w = 0 (same sign),
        // ±Inf * w = ±Inf, and NaN * w = NaN.
        return Ok(x);
    }
    let wf = weight.to_f64();
    if wf.is_finite() {
        return Ok(x * wf);
    }
    let _scratch = ctx.charge(AGG_SUM_SCRATCH_BYTES)?;
    let Some(xd) = BigDec::from_exact_f64(x) else {
        return Ok(f64::INFINITY.copysign(x));
    };
    let wd = BigDec::from_bigint(weight.to_bigint());
    match xd.checked_mul_with_limit(&wd, AGG_MAX_DEC_DIGITS) {
        Some(prod) => Ok(prod.to_f64()),
        None => Ok(f64::INFINITY.copysign(x)),
    }
}

fn div_f64_by_weight(ctx: &Ctx, x: f64, rows: &Weight) -> Result<f64> {
    if !x.is_finite() || x == 0.0 {
        return Ok(x);
    }
    let rf = rows.to_f64();
    if rf.is_finite() {
        return Ok(x / rf);
    }
    let _scratch = ctx.charge(AGG_SUM_SCRATCH_BYTES)?;
    let Some(xd) = BigDec::from_exact_f64(x) else {
        return Ok(0.0f64.copysign(x));
    };
    match xd.checked_avg_bigint(&rows.to_bigint()) {
        Some(q) => Ok(q.to_f64()),
        None => Ok(0.0f64.copysign(x)),
    }
}

enum WeightedAcc {
    Count(Weight),
    Sum {
        acc: WeightedSum,
        rows: Weight,
        errs: Weight,
        is_avg: bool,
    },
    Best {
        is_max: bool,
        best_id: Option<Id>,
        best_val: Option<Value>,
        best_bytes: u64,
        errs: u64,
    },
}

impl WeightedAcc {
    fn new(agg: &Agg) -> Self {
        match agg.func {
            AggregateFunction::Count => Self::Count(Weight::zero()),
            AggregateFunction::Sum => Self::Sum {
                acc: WeightedSum::Empty,
                rows: Weight::zero(),
                errs: Weight::zero(),
                is_avg: false,
            },
            AggregateFunction::Avg => Self::Sum {
                acc: WeightedSum::Empty,
                rows: Weight::zero(),
                errs: Weight::zero(),
                is_avg: true,
            },
            AggregateFunction::Min => Self::Best {
                is_max: false,
                best_id: None,
                best_val: None,
                best_bytes: 0,
                errs: 0,
            },
            AggregateFunction::Max => Self::Best {
                is_max: true,
                best_id: None,
                best_val: None,
                best_bytes: 0,
                errs: 0,
            },
            _ => unreachable!("classified ineligible"),
        }
    }

    fn add_weighted(
        &mut self,
        ctx: &Ctx,
        id: Option<Id>,
        weight: &Weight,
        charge: &Charge<'_>,
    ) -> Result<()> {
        if weight.is_zero() {
            return Ok(());
        }
        match self {
            Self::Count(n) => {
                if id.is_none_or(|id| !id.is_undef()) {
                    n.add_assign(ctx, weight, charge)?;
                }
            }
            Self::Sum {
                acc, rows, errs, ..
            } => {
                rows.add_assign(ctx, weight, charge)?;
                let id = id.unwrap_or(Id::UNDEF);
                if id.is_undef() {
                    errs.add_assign(ctx, weight, charge)?;
                }
                acc.add_weighted_value(ctx, id, weight, charge)?;
            }
            Self::Best {
                is_max,
                best_id,
                best_val,
                best_bytes,
                errs,
            } => {
                let id = id.unwrap_or(Id::UNDEF);
                if id.is_undef() {
                    *errs = errs.saturating_add(1);
                    return Ok(());
                }
                let decode = ctx.charge(0)?;
                let Some(val) = ctx.value_checked_into(id, &decode)? else {
                    *errs = errs.saturating_add(1);
                    return Ok(());
                };
                let replace = match best_val.as_ref() {
                    None => true,
                    Some(cur) => {
                        let cmp = order_cmp(Some(&val), Some(cur));
                        if *is_max {
                            cmp == Ordering::Greater
                        } else {
                            cmp == Ordering::Less
                        }
                    }
                };
                if replace {
                    let new_bytes = value_retained_bytes(&val);
                    resize_delta(charge, *best_bytes, new_bytes)?;
                    *best_bytes = new_bytes;
                    *best_id = Some(id);
                    *best_val = Some(val);
                }
            }
        }
        Ok(())
    }

    fn finish(self, ctx: &Ctx) -> Result<Id> {
        match self {
            Self::Count(n) => n.intern(ctx),
            Self::Sum {
                acc,
                rows,
                errs,
                is_avg,
            } => {
                if !rows.is_zero()
                    && errs == rows
                    && is_avg
                    && ctx.aggregate_errors.avg_of_errors_zero()
                {
                    return ctx.try_intern_value(&Value::Integer(0.into()));
                }
                match acc {
                    WeightedSum::Error => Ok(Id::UNDEF),
                    WeightedSum::Empty => ctx.try_intern_value(&Value::Integer(0.into())),
                    WeightedSum::Int(n) => {
                        if !is_avg {
                            ctx.try_intern_value(&Value::from_bigint(BigInt::from_i128(n)))
                        } else {
                            finish_bigdec_avg(ctx, BigDec::from_bigint(BigInt::from_i128(n)), &rows)
                        }
                    }
                    WeightedSum::BigInt(bi) => {
                        if !is_avg {
                            if bi.fits_limits() {
                                ctx.try_intern_value(&Value::from_bigint(*bi))
                            } else {
                                Ok(Id::UNDEF)
                            }
                        } else {
                            finish_bigdec_avg(ctx, BigDec::from_bigint(*bi), &rows)
                        }
                    }
                    WeightedSum::BigDec(bd) => {
                        if !is_avg {
                            if bd.fits_limits() {
                                ctx.try_intern_value(&Value::from_bigdec(*bd))
                            } else {
                                Ok(Id::UNDEF)
                            }
                        } else {
                            finish_bigdec_avg(ctx, *bd, &rows)
                        }
                    }
                    WeightedSum::Float(f) => {
                        let out = if is_avg {
                            div_f64_by_weight(ctx, f64::from(f), &rows)? as f32
                        } else {
                            f
                        };
                        ctx.try_intern_value(&Value::Float(Float::from(out)))
                    }
                    WeightedSum::Double(d) => {
                        let out = if is_avg {
                            div_f64_by_weight(ctx, d, &rows)?
                        } else {
                            d
                        };
                        ctx.try_intern_value(&Value::Double(Double::from(out)))
                    }
                }
            }
            Self::Best {
                is_max,
                best_id,
                errs,
                ..
            } => Ok(super::group::acc::finish_best(ctx, !is_max, errs, best_id)),
        }
    }
}

fn finish_bigdec_avg(ctx: &Ctx, sum: BigDec, rows: &Weight) -> Result<Id> {
    if rows.is_zero() {
        return ctx.try_intern_value(&Value::Integer(0.into()));
    }
    let _scratch = ctx.charge(AGG_SUM_SCRATCH_BYTES)?;
    match sum.checked_avg_bigint(&rows.to_bigint()) {
        Some(q) if q.fits_limits() => ctx.try_intern_value(&Value::from_bigdec(q)),
        _ => Ok(Id::UNDEF),
    }
}

enum ArgSource<'a> {
    Star,
    Col(Option<usize>),
    Expr(&'a Expr),
}

fn decode_weight(ctx: &Ctx, id: Id) -> Result<Weight> {
    if id.tag() == Tag::Int {
        let v = id.as_i64();
        return if v >= 0 {
            Ok(Weight::U128(v as u128))
        } else {
            Err(Error::invalid(
                "negative multiplicity weight in factorized aggregation",
            ))
        };
    }
    if id.is_undef() {
        return Err(Error::invalid(
            "unexpected UNDEF multiplicity weight in factorized aggregation",
        ));
    }
    let decode = ctx.charge(0)?;
    match ctx.value_checked_into(id, &decode)? {
        Some(Value::Integer(v)) => {
            let n = i64::from(v);
            if n >= 0 {
                Ok(Weight::U128(n as u128))
            } else {
                Err(Error::invalid(
                    "negative multiplicity weight in factorized aggregation",
                ))
            }
        }
        Some(Value::BigInteger(b)) => {
            if b.is_negative() {
                return Err(Error::invalid(
                    "negative BigInteger multiplicity weight in factorized aggregation",
                ));
            }
            if let Some(n) = b.to_i128()
                && n >= 0
            {
                Ok(Weight::U128(n as u128))
            } else {
                Ok(Weight::Big(Box::new((*b).clone())))
            }
        }
        Some(Value::Decimal(d)) => {
            // Defensive: weights are always integers.
            Err(Error::invalid(format!(
                "non-integer decimal weight {d} in factorized aggregation"
            )))
        }
        _ => Err(Error::invalid(
            "non-integer multiplicity weight in factorized aggregation",
        )),
    }
}

fn eval_agg_expr(
    ctx: &Ctx,
    e: &Expr,
    table: &Table,
    row: usize,
    map: &[Option<usize>],
) -> Result<Id> {
    match super::expr::eval_charged(
        e,
        &Row {
            table,
            i: row,
            map,
            dec: None,
            exists: None,
        },
        ctx,
    ) {
        Ok(charged) => match charged.val {
            Val::Id(id) | Val::Dec(id, _) => Ok(id),
            Val::V(v) => ctx.try_intern_value(&v),
        },
        Err(_) => {
            ctx.check()?;
            Ok(Id::UNDEF)
        }
    }
}

#[inline]
fn check_group_rows(ctx: &Ctx, n: usize, eager: bool) -> Result<()> {
    if eager {
        ctx.check_output_rows(n)
    } else {
        ctx.check_rows(n)
    }
}

/// Execute `Kind::WeightedGroup` over `input`, multiplying each row's `weight_vars`
/// columns to obtain its exact positive multiplicity.
pub(crate) fn exec_weighted_group(
    ctx: &Ctx,
    input: &Table,
    keys: &[VarId],
    aggs: &[(VarId, Agg)],
    weight_vars: &[VarId],
    eager: bool,
) -> Result<Table> {
    let mut out_vars: Vec<VarId> = Vec::with_capacity(keys.len() + aggs.len());
    out_vars.extend_from_slice(keys);
    out_vars.extend(aggs.iter().map(|(v, _)| *v));

    if input.is_empty() {
        if keys.is_empty() {
            check_group_rows(ctx, 1, eager)?;
            let mut cols = Vec::with_capacity(aggs.len());
            for (_, agg) in aggs {
                let id = WeightedAcc::new(agg).finish(ctx)?;
                cols.push(vec![id]);
            }
            return Ok(Table {
                vars: out_vars,
                cols,
                len: 1,
                sorted: Vec::new(),
            });
        }
        return Ok(Table::empty(out_vars));
    }

    let key_cols: Vec<Option<usize>> = keys.iter().map(|k| input.col_of(*k)).collect();
    let weight_cols: Vec<usize> = weight_vars
        .iter()
        .map(|w| {
            input.col_of(*w).ok_or_else(|| {
                Error::invalid("WeightedGroup input missing synthetic weight column")
            })
        })
        .collect::<Result<_>>()?;

    let mut needs_var_map = false;
    let sources: Vec<ArgSource<'_>> = aggs
        .iter()
        .map(|(_, agg)| match &agg.expr {
            None => ArgSource::Star,
            Some(Expr::Var(v)) => ArgSource::Col(input.col_of(*v)),
            Some(e) => {
                needs_var_map = true;
                ArgSource::Expr(e)
            }
        })
        .collect();

    let init_bytes = ((aggs.len() + keys.len()) * size_of::<Vec<u8>>() + 128) as u64;
    let mem = ctx.charge(init_bytes)?;
    let var_map = if needs_var_map {
        mem.add(ctx.nvars() as u64 * 16 + 128)?;
        input.var_map(ctx.nvars())
    } else {
        Vec::new()
    };

    let mut states: Vec<Vec<WeightedAcc>> = (0..aggs.len()).map(|_| Vec::new()).collect();
    let mut distinct_sets: Vec<Option<IdSet<(usize, Id)>>> = aggs
        .iter()
        .map(|(_, agg)| agg.distinct.then(IdSet::default))
        .collect();

    let mut single_groups: IdMap<Id, usize> = IdMap::default();
    let mut multi_groups: IdMap<Box<[Id]>, usize> = IdMap::default();
    let mut group_keys: Vec<Vec<Id>> = (0..keys.len()).map(|_| Vec::new()).collect();
    let mut num_groups: usize = 0;

    let per_group_bytes =
        (aggs.len() * size_of::<WeightedAcc>() + keys.len() * size_of::<Id>() + 64) as u64;

    if keys.is_empty() {
        check_group_rows(ctx, 1, eager)?;
        mem.add(per_group_bytes)?;
        for (idx, (_, agg)) in aggs.iter().enumerate() {
            states[idx].push(WeightedAcc::new(agg));
        }
        num_groups = 1;
    }

    let mut key_buf: Vec<Id> = Vec::with_capacity(keys.len());
    let unit_weight = Weight::one();

    for row in 0..input.len() {
        if row & 4095 == 0 {
            ctx.check()?;
        }

        // Charge per-row temporary weight products to a row-scoped Charge so temporary
        // BigInt allocations are released at the end of each row.
        let row_mem = ctx.charge(0)?;
        let mut weight = Weight::one();
        for &wc in &weight_cols {
            let w = decode_weight(ctx, input.cols[wc][row])?;
            weight.mul_assign(ctx, &w, &row_mem)?;
            if weight.is_zero() {
                break;
            }
        }
        if weight.is_zero() {
            continue;
        }

        let slot = if keys.is_empty() {
            0
        } else if keys.len() == 1 {
            let k = key_cols[0].map_or(Id::UNDEF, |c| input.cols[c][row]);
            if let Some(&s) = single_groups.get(&k) {
                s
            } else {
                let next_groups = num_groups + 1;
                check_group_rows(ctx, next_groups, eager)?;
                mem.add(per_group_bytes + 32)?;
                let s = num_groups;
                num_groups = next_groups;
                single_groups.insert(k, s);
                group_keys[0].push(k);
                for (idx, (_, agg)) in aggs.iter().enumerate() {
                    states[idx].push(WeightedAcc::new(agg));
                }
                s
            }
        } else {
            key_buf.clear();
            for &kc in &key_cols {
                key_buf.push(kc.map_or(Id::UNDEF, |c| input.cols[c][row]));
            }
            if let Some(&s) = multi_groups.get(key_buf.as_slice()) {
                s
            } else {
                let next_groups = num_groups + 1;
                check_group_rows(ctx, next_groups, eager)?;
                mem.add(per_group_bytes + (keys.len() as u64 * 8) + 64)?;
                let s = num_groups;
                num_groups = next_groups;
                let boxed: Box<[Id]> = key_buf.as_slice().into();
                multi_groups.insert(boxed, s);
                for (ki, &kv) in key_buf.iter().enumerate() {
                    group_keys[ki].push(kv);
                }
                for (idx, (_, agg)) in aggs.iter().enumerate() {
                    states[idx].push(WeightedAcc::new(agg));
                }
                s
            }
        };

        for idx in 0..aggs.len() {
            let arg_id = match sources[idx] {
                ArgSource::Star => None,
                ArgSource::Col(Some(c)) => Some(input.cols[c][row]),
                ArgSource::Col(None) => Some(Id::UNDEF),
                ArgSource::Expr(e) => Some(eval_agg_expr(ctx, e, input, row, &var_map)?),
            };
            if let Some(seen) = &mut distinct_sets[idx] {
                if let Some(id) = arg_id
                    && !id.is_undef()
                {
                    let key = (slot, id);
                    if seen.contains(&key) {
                        continue;
                    }
                    // Pre-allocation memory admission before inserting into the hash set.
                    mem.add(64)?;
                    seen.insert(key);
                }
                states[idx][slot].add_weighted(ctx, arg_id, &unit_weight, &mem)?;
            } else {
                states[idx][slot].add_weighted(ctx, arg_id, &weight, &mem)?;
            }
        }
    }

    let out_bytes = (out_vars.len() as u64)
        .saturating_mul(num_groups as u64)
        .saturating_mul(size_of::<Id>() as u64);
    mem.add(out_bytes)?;

    let mut out_cols: Vec<Vec<Id>> = Vec::with_capacity(out_vars.len());
    out_cols.extend(group_keys);
    for state_col in states {
        let mut col = Vec::with_capacity(num_groups);
        for (g, st) in state_col.into_iter().enumerate() {
            if g & 4095 == 0 {
                ctx.check()?;
            }
            col.push(st.finish(ctx)?);
        }
        out_cols.push(col);
    }

    Ok(Table {
        vars: out_vars,
        cols: out_cols,
        len: num_groups,
        sorted: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::{RdfFormat, Source};
    use crate::sparql::cursor::{CursorOptions, FallbackPolicy, QueryExecution, query_cursor};
    use crate::sparql::{Optimizations, PlanInfo, QueryOptions, QueryResult, query};
    use crate::store::{Snapshot, Store, StoreOptions};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    const PREFIXES: &str =
        "PREFIX ex: <http://ex.org/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> ";

    fn make_store(data: &str) -> Store {
        let s = Store::in_memory(StoreOptions::default());
        s.load(&[Source::from_bytes(
            data.as_bytes().to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
        s
    }

    fn opt_factorized(enabled: bool) -> Optimizations {
        let mut opt = Optimizations::ALL;
        opt.factorized_agg = enabled;
        opt
    }

    fn run_opt(snap: Arc<Snapshot>, text: &str, opt: Optimizations) -> QueryResult {
        let q = format!("{PREFIXES}{text}");
        let opts = QueryOptions {
            optimizations: Some(opt),
            no_cache: true,
            ..Default::default()
        };
        query(snap, &q, &opts).unwrap_or_else(|e| panic!("{text}: {e}"))
    }

    fn sorted_rows(r: &QueryResult) -> Vec<String> {
        let mut v: Vec<String> = r
            .test_application_rows()
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|t| t.map_or("UNDEF".to_string(), |t| t.to_string()))
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .collect();
        v.sort();
        v
    }

    fn has_op(p: &PlanInfo, op: &str) -> bool {
        p.operator == op || p.children.iter().any(|c| has_op(c, op))
    }

    /// Differential check toggling ONLY `factorized_agg` (all other optimizer flags identical).
    fn check_diff(snap: &Arc<Snapshot>, text: &str) -> QueryResult {
        let on = run_opt(snap.clone(), text, opt_factorized(true));
        let off = run_opt(snap.clone(), text, opt_factorized(false));
        assert_eq!(
            on.variables(),
            off.variables(),
            "output schema mismatch for: {text}"
        );
        assert_eq!(
            sorted_rows(&on),
            sorted_rows(&off),
            "result mismatch for: {text}\nplan:\n{:#?}",
            on.plan()
        );
        on
    }

    fn star_dataset() -> Store {
        let mut ttl = String::from(
            "@prefix ex: <http://ex.org/> .\n@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
        );
        for k in 0..12 {
            let g = k % 3;
            let h = k % 2;
            ttl.push_str(&format!("ex:k{k} ex:group ex:g{g} .\n"));
            ttl.push_str(&format!("ex:k{k} ex:sub ex:h{h} .\n"));
            ttl.push_str(&format!("ex:k{k} ex:val {} .\n", (k as i64) * 5 - 10));
            if k % 2 == 0 {
                ttl.push_str(&format!("ex:k{k} ex:optval {} .\n", k + 1));
            }
            for a in 0..(k % 4 + 1) {
                ttl.push_str(&format!("ex:k{k} ex:p1 ex:a{k}_{a} .\n"));
            }
            for b in 0..(k % 3 + 2) {
                ttl.push_str(&format!("ex:k{k} ex:p2 ex:b{k}_{b} .\n"));
            }
            if k < 10 {
                for c in 0..(k % 5 + 1) {
                    ttl.push_str(&format!("ex:k{k} ex:p3 ex:c{k}_{c} .\n"));
                }
            }
            // Deep branching chain: k -> mid -> leaf
            for m in 0..2 {
                ttl.push_str(&format!("ex:k{k} ex:mid ex:m{k}_{m} .\n"));
                for l in 0..(m + 2) {
                    ttl.push_str(&format!("ex:m{k}_{m} ex:leaf ex:l{k}_{m}_{l} .\n"));
                }
            }
        }
        make_store(&ttl)
    }

    const AVG_DATA: &str = r#"
        @prefix ex: <http://ex.org/> .
        ex:p1 a ex:T ; ex:feature ex:a, ex:b .
        ex:p2 a ex:T ; ex:feature ex:a .
        ex:p3 a ex:T ; ex:feature ex:b .
        ex:o1 ex:product ex:p1 ; ex:price 0 .
        ex:o2 ex:product ex:p1 ; ex:price 1 .
        ex:o3 ex:product ex:p2 ; ex:price 1 .
        ex:o4 ex:product ex:p3 ; ex:price 1.25 .
    "#;
    const WITH: &str = "?p a ex:T ; ex:feature ?f . ?o ex:product ?p ; ex:price ?v .";
    const WITHOUT: &str = "{ SELECT DISTINCT ?f { ?other a ex:T ; ex:feature ?f } }
        ?p a ex:T . ?o ex:product ?p ; ex:price ?v .
        FILTER NOT EXISTS { ?p ex:feature ?f }";

    fn average(body: &str, expression: &str) -> String {
        format!("SELECT ?f (AVG({expression}) AS ?avg) {{ {body} }} GROUP BY ?f")
    }

    #[test]
    fn partial_avg_matches_both_sides_and_preserves_numeric_types() {
        let snap = make_store(AVG_DATA).snapshot();
        for body in [WITH, WITHOUT] {
            for arg in ["?v", "xsd:float(xsd:string(?v))", "xsd:double(?v)"] {
                let result = check_diff(&snap, &average(body, arg));
                assert!(
                    crate::sparql::opt_tests::has_desc(result.plan(), "partial AVG"),
                    "{body} {arg}: {:#?}",
                    result.plan()
                );
                assert!(!has_op(result.plan(), "WeightedGroupBy"));
                if arg == "?v" && body == WITH {
                    assert!(
                        sorted_rows(&result)
                            .iter()
                            .any(|r| r.contains("0.666666666666666666666667"))
                    );
                }
            }
        }
        let empty = make_store(&format!(
            "{AVG_DATA} ex:p2 ex:feature ex:b . ex:p3 ex:feature ex:a ."
        ));
        assert!(sorted_rows(&check_diff(&empty.snapshot(), &average(WITHOUT, "?v"))).is_empty());
    }

    #[test]
    fn partial_avg_propagates_errors_and_declines_unsafe_correlations() {
        let data = format!(r#"{AVG_DATA} ex:o5 ex:product ex:p2 ; ex:price "bad" ."#);
        let snap = make_store(&data).snapshot();
        for body in [WITH, WITHOUT] {
            let q = average(body, "xsd:float(xsd:string(?v))");
            let r = check_diff(&snap, &q);
            assert!(crate::sparql::opt_tests::has_desc(r.plan(), "partial AVG"));
            assert_eq!(
                sorted_rows(&r)
                    .iter()
                    .filter(|s| s.ends_with("UNDEF"))
                    .count(),
                1
            );
            let options = QueryOptions {
                aggregate_errors: Some(crate::sparql::AggregateErrors::Spec),
                no_cache: true,
                ..Default::default()
            };
            let r = query(snap.clone(), &format!("{PREFIXES}{q}"), &options).unwrap();
            assert!(!crate::sparql::opt_tests::has_desc(r.plan(), "partial AVG"));
        }
        for body in [
            WITHOUT.replace("?p ex:feature ?f", "?p ex:feature ?f . ?o ex:price ?v"),
            WITHOUT.replace("?p ex:feature ?f", "?p ex:feature ?f . ?o ex:product ?p"),
        ] {
            let r = check_diff(&snap, &average(&body, "?v"));
            assert!(!crate::sparql::opt_tests::has_desc(r.plan(), "partial AVG"));
        }
        let r = run_opt(snap, &average(WITH, "RAND() * ?v"), opt_factorized(true));
        assert!(!crate::sparql::opt_tests::has_desc(r.plan(), "partial AVG"));
    }

    #[test]
    fn partial_avg_spills_ordinary_groups() {
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..8000 {
            ttl.push_str(&format!("ex:p{i} a ex:T ; ex:feature ex:f{i} . ex:o{i} ex:product ex:p{i} ; ex:price 1, 3 .\n"));
        }
        assert_group_spill(
            &make_store(&ttl),
            &average(WITH, "xsd:double(?v)"),
            "partial AVG",
        );
    }

    #[test]
    fn factorize_star_count_and_grouped_aggs() {
        let s = star_dataset();
        let snap = s.snapshot();

        // 1. Ungrouped 3-way star COUNT(*)
        let r = check_diff(
            &snap,
            "SELECT (COUNT(*) AS ?c) WHERE { ?k ex:p1 ?x . ?k ex:p2 ?y . ?k ex:p3 ?z }",
        );
        assert!(has_op(r.plan(), "WeightedGroupBy"), "{:#?}", r.plan());

        // 2. Grouped 3-way star COUNT(*)
        let r = check_diff(
            &snap,
            "SELECT ?g (COUNT(*) AS ?c) WHERE { ?k ex:group ?g . ?k ex:p1 ?x . ?k ex:p2 ?y . ?k ex:p3 ?z } GROUP BY ?g",
        );
        assert!(has_op(r.plan(), "WeightedGroupBy"), "{:#?}", r.plan());

        // 3. Multi-key GROUP BY with mixed COUNT(*), COUNT(?v), SUM(?v), AVG(?v), MIN(?v), MAX(?v), COUNT(DISTINCT ?v)
        let r = check_diff(
            &snap,
            "SELECT ?g ?h (COUNT(*) AS ?c) (COUNT(?v) AS ?cv) (COUNT(DISTINCT ?v) AS ?cdv) \
                    (SUM(?v) AS ?sv) (AVG(?v) AS ?av) (MIN(?v) AS ?mn) (MAX(?v) AS ?mx) \
             WHERE { ?k ex:group ?g . ?k ex:sub ?h . ?k ex:val ?v . ?k ex:p1 ?x . ?k ex:p2 ?y } \
             GROUP BY ?g ?h",
        );
        assert!(has_op(r.plan(), "WeightedGroupBy"), "{:#?}", r.plan());

        // 4. Expression inside aggregate: SUM(?v * 2 + 1) and AVG(?v + 3)
        let r = check_diff(
            &snap,
            "SELECT ?g (SUM(?v * 2 + 1) AS ?s) (AVG(?v + 3) AS ?a) \
             WHERE { ?k ex:group ?g . ?k ex:val ?v . ?k ex:p1 ?x . ?k ex:p2 ?y } \
             GROUP BY ?g",
        );
        assert!(has_op(r.plan(), "WeightedGroupBy"), "{:#?}", r.plan());

        // 5. Deep branching tree (recursive factorization): ?k -> ?m -> ?l
        let r = check_diff(
            &snap,
            "SELECT ?g (COUNT(*) AS ?c) \
             WHERE { ?k ex:group ?g . ?k ex:mid ?m . ?m ex:leaf ?l } \
             GROUP BY ?g",
        );
        assert!(has_op(r.plan(), "WeightedGroupBy"), "{:#?}", r.plan());

        // 6. COUNT(?opt) where ?opt is OPTIONAL on the live side
        let r = check_diff(
            &snap,
            "SELECT ?g (COUNT(*) AS ?all) (COUNT(?ov) AS ?bound_ov) \
             WHERE { ?k ex:group ?g . OPTIONAL { ?k ex:optval ?ov } ?k ex:p1 ?x . ?k ex:p2 ?y } \
             GROUP BY ?g",
        );
        assert!(has_op(r.plan(), "WeightedGroupBy"), "{:#?}", r.plan());
    }

    #[test]
    fn factorize_multiplicity_insensitive_semi_join() {
        let s = star_dataset();
        let snap = s.snapshot();

        for q in [
            "SELECT ?g (MIN(?v) AS ?mn) (MAX(?v) AS ?mx) WHERE { ?k ex:group ?g . ?k ex:val ?v . ?k ex:p1 ?x . ?k ex:p2 ?y } GROUP BY ?g",
            "SELECT ?g (COUNT(DISTINCT ?v) AS ?cd) WHERE { ?k ex:group ?g . ?k ex:val ?v . ?k ex:p1 ?x . ?k ex:p2 ?y } GROUP BY ?g",
            "SELECT (COUNT(DISTINCT ?v) AS ?cd) (SUM(DISTINCT ?v) AS ?sd) (AVG(DISTINCT ?v) AS ?ad) WHERE { ?k ex:val ?v . ?k ex:p1 ?x . ?k ex:p2 ?y }",
            "SELECT ?g WHERE { ?k ex:group ?g . ?k ex:p1 ?x . ?k ex:p2 ?y } GROUP BY ?g",
        ] {
            let r = check_diff(&snap, q);
            assert!(
                has_op(r.plan(), "SemiJoin"),
                "expected SemiJoin for {q}, got:\n{:#?}",
                r.plan()
            );
            assert!(!has_op(r.plan(), "WeightedGroupBy"));
        }

        // COUNT(DISTINCT *) depends on dead variables -> must NOT factorize or semi-join
        let r = check_diff(
            &snap,
            "SELECT (COUNT(DISTINCT *) AS ?c) WHERE { ?k ex:p1 ?x . ?k ex:p2 ?y }",
        );
        assert!(!has_op(r.plan(), "WeightedGroupBy"));
        assert!(!has_op(r.plan(), "SemiJoin"));
    }

    #[test]
    fn factorize_numeric_types_errors_and_overflow() {
        let ttl = r#"
            @prefix ex: <http://ex.org/> .
            @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .

            ex:k1 ex:g ex:dec ; ex:v "1.25"^^xsd:decimal ; ex:p ex:a1, ex:a2, ex:a3 .
            ex:k2 ex:g ex:dec ; ex:v "-0.50"^^xsd:decimal ; ex:p ex:b1, ex:b2 .

            ex:k3 ex:g ex:dbl ; ex:v "1.5e0"^^xsd:double ; ex:p ex:c1, ex:c2, ex:c3, ex:c4 .
            ex:k4 ex:g ex:dbl ; ex:v "-0.0e0"^^xsd:double ; ex:p ex:d1, ex:d2 .

            ex:k5 ex:g ex:nan ; ex:v "NaN"^^xsd:double ; ex:p ex:e1, ex:e2 .
            ex:k6 ex:g ex:nan ; ex:v "2.0e0"^^xsd:double ; ex:p ex:f1, ex:f2 .

            ex:k7 ex:g ex:big ; ex:v "9000000000000000000"^^xsd:integer ; ex:p ex:g1, ex:g2, ex:g3 .
            ex:k8 ex:g ex:big ; ex:v "9000000000000000000"^^xsd:integer ; ex:p ex:h1, ex:h2 .

            ex:k9 ex:g ex:err ; ex:v "not_a_number" ; ex:p ex:i1, ex:i2 .
            ex:k10 ex:g ex:err ; ex:v 10 ; ex:p ex:j1, ex:j2 .

            ex:k11 ex:g ex:mix ; ex:v 2 ; ex:p ex:k1, ex:k2 .
            ex:k12 ex:g ex:mix ; ex:v "0.5"^^xsd:decimal ; ex:p ex:l1, ex:l2, ex:l3 .
        "#;
        let s = make_store(ttl);
        let snap = s.snapshot();

        let r = check_diff(
            &snap,
            "SELECT ?g (COUNT(*) AS ?c) (COUNT(?v) AS ?cv) (SUM(?v) AS ?s) (AVG(?v) AS ?a) (MIN(?v) AS ?mn) (MAX(?v) AS ?mx) \
             WHERE { ?k ex:g ?g . ?k ex:v ?v . ?k ex:p ?dead } \
             GROUP BY ?g",
        );
        assert!(has_op(r.plan(), "WeightedGroupBy"), "{:#?}", r.plan());
    }

    #[test]
    fn factorize_empty_join_and_uncertain_join_keys() {
        let s = star_dataset();
        let snap = s.snapshot();

        // 1. Empty ungrouped join: COUNT=0, SUM=0, AVG=0, MIN=UNDEF, MAX=UNDEF
        check_diff(
            &snap,
            "SELECT (COUNT(*) AS ?c) (SUM(?v) AS ?s) (AVG(?v) AS ?a) (MIN(?v) AS ?mn) (MAX(?v) AS ?mx) \
             WHERE { ?k ex:val ?v . ?k ex:nonexistent ?dead }",
        );

        // 2. Empty grouped join: 0 rows
        let r = check_diff(
            &snap,
            "SELECT ?g (COUNT(*) AS ?c) (SUM(?v) AS ?s) \
             WHERE { ?k ex:group ?g . ?k ex:val ?v . ?k ex:nonexistent ?dead } \
             GROUP BY ?g",
        );
        assert_eq!(r.len(), 0);

        // 3. Uncertain join key via OPTIONAL: UNDEF in SPARQL Join is compatible with any
        //    binding, so factorization MUST NOT pre-aggregate across the uncertain join key!
        let ttl = r#"
            @prefix ex: <http://ex.org/> .
            ex:s1 ex:a 1 ; ex:k ex:k1 .
            ex:s2 ex:a 2 .
            ex:k1 ex:p ex:x1, ex:x2 .
            ex:k2 ex:p ex:x3, ex:x4, ex:x5 .
        "#;
        let s2 = make_store(ttl);
        let snap2 = s2.snapshot();
        check_diff(
            &snap2,
            "SELECT (COUNT(*) AS ?c) (SUM(?a) AS ?sum_a) \
             WHERE { { ?s ex:a ?a . OPTIONAL { ?s ex:k ?k } } { ?k ex:p ?dead } }",
        );
        check_diff(
            &snap2,
            "SELECT ?a (COUNT(*) AS ?c) \
             WHERE { { ?s ex:a ?a . OPTIONAL { ?s ex:k ?k } } { ?k ex:p ?dead } } \
             GROUP BY ?a",
        );
    }

    #[test]
    fn factorize_large_multiplicities_beyond_2_pow_60_and_2_pow_64() {
        // Direct unit test of `exec_weighted_group` with synthetic weights whose product
        // exceeds both 2^60 (inline Id::from_i64 limit) and 2^64 (u64::MAX).
        let s = make_store("@prefix ex: <http://ex.org/> . ex:a ex:p ex:b .");
        let snap = s.snapshot();
        let ctx = Ctx::new(snap);

        let v_val = ctx.var("v");
        let v_w1 = ctx.var("w1");
        let v_w2 = ctx.var("w2");
        let v_cnt = ctx.var("c");
        let v_sum = ctx.var("s");
        let v_avg = ctx.var("a");

        // w1 = 2^35, w2 = 2^35 => w1 * w2 = 2^70 > 2^64 > 2^60!
        let w_factor: i64 = 1i64 << 35;
        let w_id = ctx
            .try_intern_value(&Value::Integer(w_factor.into()))
            .unwrap();
        let val_id = ctx.try_intern_value(&Value::Integer(3.into())).unwrap();

        let input = Table {
            vars: vec![v_val, v_w1, v_w2],
            cols: vec![vec![val_id], vec![w_id], vec![w_id]],
            len: 1,
            sorted: Vec::new(),
        };
        let aggs = vec![
            (v_cnt, count_star_agg()),
            (
                v_sum,
                Agg {
                    func: AggregateFunction::Sum,
                    expr: Some(Expr::Var(v_val)),
                    distinct: false,
                    fold: None,
                    registered: None,
                },
            ),
            (
                v_avg,
                Agg {
                    func: AggregateFunction::Avg,
                    expr: Some(Expr::Var(v_val)),
                    distinct: false,
                    fold: None,
                    registered: None,
                },
            ),
        ];

        let out = exec_weighted_group(&ctx, &input, &[], &aggs, &[v_w1, v_w2], true).unwrap();
        assert_eq!(out.len, 1);

        let cnt_id = out.cols[0][0];
        let sum_id = out.cols[1][0];
        let avg_id = out.cols[2][0];
        assert_eq!(
            cnt_id.tag(),
            Tag::Local,
            "COUNT >= 2^60 must be interned as non-inline Tag::Local, not inline or UNDEF"
        );
        assert!(!sum_id.is_undef(), "SUM >= 2^64 must never become UNDEF");
        assert!(
            !avg_id.is_undef(),
            "AVG denominator >= 2^64 must stay exact"
        );

        let expected_cnt: u128 = 1u128 << 70;
        let expected_sum: u128 = expected_cnt * 3;
        let cnt_val = ctx.cursor_value_checked(cnt_id).unwrap().unwrap();
        let sum_val = ctx.cursor_value_checked(sum_id).unwrap().unwrap();
        let avg_val = ctx.cursor_value_checked(avg_id).unwrap().unwrap();
        assert_eq!(
            cnt_val.to_term().to_string(),
            format!("\"{expected_cnt}\"^^<http://www.w3.org/2001/XMLSchema#integer>")
        );
        assert_eq!(
            sum_val.to_term().to_string(),
            format!("\"{expected_sum}\"^^<http://www.w3.org/2001/XMLSchema#integer>")
        );
        assert_eq!(
            avg_val.to_term().to_string(),
            "\"3\"^^<http://www.w3.org/2001/XMLSchema#decimal>"
        );

        // Also test feeding that non-inline BigInteger weight (2^70) back into another
        // WeightedGroup (recursive pre-aggregation > 2^60) -> product = 2^140 > u128::MAX!
        let input2 = Table {
            vars: vec![v_w1, v_w2],
            cols: vec![vec![cnt_id], vec![cnt_id]],
            len: 1,
            sorted: Vec::new(),
        };
        let out2 = exec_weighted_group(
            &ctx,
            &input2,
            &[],
            &[(v_cnt, count_star_agg())],
            &[v_w1, v_w2],
            true,
        )
        .unwrap();
        let cnt2_id = out2.cols[0][0];
        assert!(!cnt2_id.is_undef());
        let expected_cnt2 = BigInt::from_u128(expected_cnt)
            .checked_mul(&BigInt::from_u128(expected_cnt))
            .unwrap();
        let cnt2_val = ctx.cursor_value_checked(cnt2_id).unwrap().unwrap();
        assert_eq!(
            cnt2_val.to_term().to_string(),
            format!("\"{expected_cnt2}\"^^<http://www.w3.org/2001/XMLSchema#integer>")
        );
    }

    #[test]
    fn factorize_observable_service_with_empty_left_not_swapped_to_half_join() {
        // Left side is empty; right side is an unreachable SERVICE (observable).
        // Original Join skips the right side and returns empty; swapping to HalfJoin
        // would execute SERVICE first and fail with a transport error.
        let s = make_store("@prefix ex: <http://ex.org/> . ex:a ex:p ex:b .");
        let snap = s.snapshot();
        let q = "SELECT ?x (MIN(?y) AS ?m) WHERE { \
                   ?x ex:nonexistent ?dead . \
                   SERVICE <http://127.0.0.1:1/unreachable> { ?x ex:p ?y } \
                 } GROUP BY ?x";
        let r = run_opt(snap.clone(), q, opt_factorized(true));
        assert_eq!(r.len(), 0);
        assert!(!has_op(r.plan(), "SemiJoin"), "{:#?}", r.plan());

        // Unswapped path: observable SERVICE on the LEFT, dead branch on the RIGHT.
        // Must also reject SemiJoin lowering.
        let q_left = "SELECT ?x (MIN(?y) AS ?m) WHERE { \
                        SERVICE <http://127.0.0.1:1/unreachable> { ?x ex:p ?y } \
                        ?x ex:nonexistent ?dead . \
                      } GROUP BY ?x";
        let (_, info) = crate::sparql::explain(
            snap,
            &format!("{PREFIXES}{q_left}"),
            &QueryOptions {
                optimizations: Some(opt_factorized(true)),
                no_cache: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!has_op(&info, "SemiJoin"), "{info:#?}");
    }

    #[test]
    fn weighted_counts_survive_partitioned_grouping() {
        let mut data = String::from("@prefix ex: <http://ex.org/> .");
        for k in 0..8000 {
            data.push_str(&format!(
                " ex:k{k} ex:group ex:g{k} ; ex:val {} ; ex:p1 1,2,3 ; ex:p2 4,5 .",
                k % 2
            ));
        }
        let s = make_store(&data);
        let text = "SELECT ?g (COUNT(*) AS ?n) (COUNT(?v) AS ?c) (COUNT(1 / ?v) AS ?valid)
            { ?k ex:group ?g ; ex:val ?v ; ex:p1 ?x ; ex:p2 ?y } GROUP BY ?g";
        assert_group_spill(&s, text, "factorized");
    }

    fn assert_group_spill(s: &Store, text: &str, marker: &str) {
        let dir = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 1 << 28,
            query_bytes: 1 << 28,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let expected = sorted_rows(&run_opt(s.snapshot(), text, opt_factorized(false)));
        let opts = QueryOptions {
            optimizations: Some(opt_factorized(true)),
            no_cache: true,
            spill: Some(spill.clone()),
            max_memory_bytes: Some(3 << 20),
            ..Default::default()
        };
        let QueryExecution::Select(mut c) = query_cursor(
            s.snapshot(),
            &format!("{PREFIXES}{text}"),
            &opts,
            &CursorOptions {
                batch_rows: 256,
                fallback: FallbackPolicy::RejectMaterialization,
                ..Default::default()
            },
        )
        .unwrap() else {
            panic!()
        };
        let mut actual = Vec::new();
        while let Some(batch) = c.next_batch().unwrap() {
            for row in 0..batch.len() {
                actual.push(
                    (0..batch.width())
                        .map(|col| {
                            batch
                                .term(row, col)
                                .unwrap()
                                .map_or("UNDEF".to_string(), |v| v.to_string())
                        })
                        .collect::<Vec<_>>()
                        .join(" | "),
                );
            }
        }
        actual.sort();
        assert_eq!(actual, expected);
        let plan = format!("{:?}", c.plan());
        assert!(
            plan.contains(marker) && plan.contains("spilledBytes"),
            "{plan}"
        );
        assert!(spill.written_bytes() > 0);
        drop(c);
        assert_eq!(spill.reserved_bytes(), 0);
    }

    #[test]
    fn factorize_strict_cursor_and_spill_compatibility() {
        let s = star_dataset();
        let snap = s.snapshot();
        let q = format!(
            "{PREFIXES}SELECT ?g (COUNT(*) AS ?c) (SUM(?v) AS ?s) \
             WHERE {{ ?k ex:group ?g . ?k ex:val ?v . ?k ex:p1 ?x . ?k ex:p2 ?y }} GROUP BY ?g"
        );

        // 1. Strict cursor (RejectMaterialization) runs WeightedGroupBy natively without refusal.
        let opts = QueryOptions {
            optimizations: Some(opt_factorized(true)),
            no_cache: true,
            ..Default::default()
        };
        let QueryExecution::Select(mut cursor) = query_cursor(
            snap.clone(),
            &q,
            &opts,
            &CursorOptions {
                fallback: FallbackPolicy::RejectMaterialization,
                ..Default::default()
            },
        )
        .expect("WeightedGroupBy must be admitted under RejectMaterialization") else {
            panic!("expected SELECT cursor");
        };
        let mut cursor_rows: Vec<String> = Vec::new();
        while let Some(batch) = cursor.next_batch().unwrap() {
            for r_idx in 0..batch.len() {
                let mut cells = Vec::new();
                for c_idx in 0..batch.width() {
                    let t = batch.term(r_idx, c_idx).unwrap();
                    cells.push(t.map_or("UNDEF".to_string(), |t| t.to_string()));
                }
                cursor_rows.push(cells.join(" | "));
            }
        }
        cursor_rows.sort();
        let eager_ref = run_opt(
            snap.clone(),
            "SELECT ?g (COUNT(*) AS ?c) (SUM(?v) AS ?s) \
             WHERE { ?k ex:group ?g . ?k ex:val ?v . ?k ex:p1 ?x . ?k ex:p2 ?y } GROUP BY ?g",
            opt_factorized(false),
        );
        assert_eq!(cursor_rows, sorted_rows(&eager_ref));

        // 2. Mixed SUM and COUNT keep the ordinary spillable grouping.
        let dir = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 1 << 28,
            query_bytes: 1 << 28,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let spill_opts = QueryOptions {
            optimizations: Some(opt_factorized(true)),
            no_cache: true,
            spill: Some(spill),
            ..Default::default()
        };
        let r = query(snap, &q, &spill_opts).unwrap();
        assert!(
            !has_op(r.plan(), "WeightedGroupBy"),
            "spilling query should keep standard GroupBy:\n{:#?}",
            r.plan()
        );
        assert_eq!(r.len(), 3);
    }

    #[test]
    fn factorize_selective_index_join_driver_not_extracted_into_full_scan() {
        // 3 selective keys match ex:rare (avoids single-row point-pattern inlining);
        // ex:tag has 500 subjects with 1 tag each. Extracting ex:tag would scan 500 rows
        // instead of probing 3 keys.
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..3 {
            ttl.push_str(&format!("ex:s{i} ex:rare \"hit\" .\n"));
        }
        for i in 0..500 {
            ttl.push_str(&format!("ex:s{i} ex:tag ex:t{i} .\n"));
        }
        let s = make_store(&ttl);
        let snap = s.snapshot();
        let r = check_diff(
            &snap,
            "SELECT ?s (COUNT(*) AS ?c) WHERE { ?s ex:rare \"hit\" . ?s ex:tag ?t } GROUP BY ?s",
        );
        assert!(
            !has_op(r.plan(), "WeightedGroupBy"),
            "selective IndexJoin should not extract broad probe:\n{:#?}",
            r.plan()
        );
        assert!(
            has_op(r.plan(), "IndexJoin"),
            "selective driver should retain IndexJoin:\n{:#?}",
            r.plan()
        );
    }

    #[test]
    fn factorize_massive_fanout_avoids_cartesian_blowup() {
        // 5 keys, each with 100 p1 edges, 100 p2 edges, 100 p3 edges:
        // Naive join would materialize 5 * 100^3 = 5,000,000 rows!
        // Factorized aggregation processes 5 rows (1 per key).
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for k in 0..5 {
            ttl.push_str(&format!("ex:k{k} ex:val {} .\n", k + 1));
            for i in 0..100 {
                ttl.push_str(&format!("ex:k{k} ex:p1 ex:a{i} .\n"));
                ttl.push_str(&format!("ex:k{k} ex:p2 ex:b{i} .\n"));
                ttl.push_str(&format!("ex:k{k} ex:p3 ex:c{i} .\n"));
            }
        }
        let s = make_store(&ttl);
        let snap = s.snapshot();

        let r = run_opt(
            snap,
            "SELECT (COUNT(*) AS ?c) (SUM(?v) AS ?s) \
             WHERE { ?k ex:val ?v . ?k ex:p1 ?x . ?k ex:p2 ?y . ?k ex:p3 ?z }",
            opt_factorized(true),
        );
        assert!(has_op(r.plan(), "WeightedGroupBy"), "{:#?}", r.plan());
        let rows = sorted_rows(&r);
        // 5 * 1_000_000 = 5_000_000 rows; SUM = (1+2+3+4+5) * 1_000_000 = 15_000_000
        assert_eq!(rows.len(), 1);
        assert!(rows[0].contains("5000000"), "unexpected row: {}", rows[0]);
        assert!(rows[0].contains("15000000"), "unexpected row: {}", rows[0]);
    }

    #[test]
    fn factorize_descending_large_string_min_releases_replaced_bytes() {
        // Load 50 descending 4 KiB strings (~200 KiB total) into the store so they reside
        // in the snapshot vocabulary, then fold them into MIN(?s) with a 96 KiB query
        // memory budget (enough for a single vocabulary block decode + one surviving
        // string, but well below 200 KiB if replaced extrema were not released).
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        let pad = "x".repeat(4000);
        for i in 0..50 {
            ttl.push_str(&format!("ex:k{i:02} ex:s \"{i:04}_{pad}\" .\n"));
            ttl.push_str(&format!("ex:k{i:02} ex:p ex:d{i}_1, ex:d{i}_2 .\n"));
        }
        let s = make_store(&ttl);
        let snap = s.snapshot();
        let mut ctx = Ctx::new(snap.clone());
        ctx.mem_limit = 96 * 1024;
        let v_s = ctx.var("s");
        let v_w = ctx.var("w");
        let v_min = ctx.var("m");
        let w1 = Id::from_i64(2).unwrap();

        let mut s_col = Vec::with_capacity(50);
        let mut w_col = Vec::with_capacity(50);
        for i in (0..50).rev() {
            let text = format!("{i:04}_{pad}");
            let term = oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(text));
            let id = snap.lookup_term(&term).expect("term in snapshot");
            s_col.push(id);
            w_col.push(w1);
        }
        let input = Table {
            vars: vec![v_s, v_w],
            cols: vec![s_col, w_col],
            len: 50,
            sorted: Vec::new(),
        };
        let aggs = vec![(
            v_min,
            Agg {
                func: AggregateFunction::Min,
                expr: Some(Expr::Var(v_s)),
                distinct: false,
                fold: None,
                registered: None,
            },
        )];
        let out = exec_weighted_group(&ctx, &input, &[], &aggs, &[v_w], true)
            .expect("replaced MIN strings should release charge and fit 96 KiB");
        let min_val = ctx.cursor_value_checked(out.cols[0][0]).unwrap().unwrap();
        assert!(min_val.to_term().to_string().starts_with("\"0000_"));
    }

    #[test]
    fn factorize_avg_24_place_rounding_4096_digit_headroom_and_float_edge_cases() {
        // 1. AVG of 2 over 3 rows -> 24-place ARQ rounding 0.666666666666666666666667
        let ttl = r#"
            @prefix ex: <http://ex.org/> .
            @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
            ex:k1 ex:v 0 ; ex:p ex:a1 .
            ex:k2 ex:v 1 ; ex:p ex:b1, ex:b2 .
            ex:k3 ex:nz "-0.0e0"^^xsd:double ; ex:p ex:c1, ex:c2, ex:c3 .
            ex:k4 ex:nzf "-0.0e0"^^xsd:float ; ex:p ex:d1, ex:d2 .
        "#;
        let s = make_store(ttl);
        let snap = s.snapshot();
        let r_avg = check_diff(
            &snap,
            "SELECT (AVG(?v) AS ?a) WHERE { ?k ex:v ?v . ?k ex:p ?dead }",
        );
        assert!(
            has_op(r_avg.plan(), "WeightedGroupBy"),
            "{:#?}",
            r_avg.plan()
        );
        assert_eq!(
            sorted_rows(&r_avg),
            vec!["\"0.666666666666666666666667\"^^<http://www.w3.org/2001/XMLSchema#decimal>"]
        );

        // 2. All-`-0.0` SUM matches ordinary SUM (`0 + (-0.0) = +0.0`) for Double and Float.
        let r_nz = check_diff(
            &snap,
            "SELECT (SUM(?nz) AS ?s) WHERE { ?k ex:nz ?nz . ?k ex:p ?dead }",
        );
        assert!(has_op(r_nz.plan(), "WeightedGroupBy"), "{:#?}", r_nz.plan());
        assert!(!sorted_rows(&r_nz)[0].contains("-0"));

        let r_nzf = check_diff(
            &snap,
            "SELECT (SUM(?nzf) AS ?s) WHERE { ?k ex:nzf ?nzf . ?k ex:p ?dead }",
        );
        assert!(
            has_op(r_nzf.plan(), "WeightedGroupBy"),
            "{:#?}",
            r_nzf.plan()
        );
        assert!(!sorted_rows(&r_nzf)[0].contains("-0"));

        // 3. Intermediate 4,096-digit headroom: AVG of two copies of 4,096 nines stays exact.
        let nines = "9".repeat(4096);
        let ttl_big = format!(
            "@prefix ex: <http://ex.org/> .\n@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
             ex:k1 ex:big \"{nines}\"^^xsd:integer ; ex:p ex:a1, ex:a2 .\n"
        );
        let s_big = make_store(&ttl_big);
        let snap_big = s_big.snapshot();
        let r_big = check_diff(
            &snap_big,
            "SELECT (AVG(?b) AS ?a) WHERE { ?k ex:big ?b . ?k ex:p ?dead }",
        );
        assert!(
            has_op(r_big.plan(), "WeightedGroupBy"),
            "{:#?}",
            r_big.plan()
        );
        assert_eq!(
            sorted_rows(&r_big),
            vec![format!(
                "\"{nines}\"^^<http://www.w3.org/2001/XMLSchema#decimal>"
            )]
        );

        // 4. f32 scaling overflow guard: val = 2^-100 (f32), weight = 2^129 =>
        //    SUM = 2^29 (f32, finite!), AVG = 2^-100 (f32, not NaN!).
        let ctx = Ctx::new(snap);
        let v_f = ctx.var("f");
        let v_w1 = ctx.var("w1");
        let v_w2 = ctx.var("w2");
        let v_sum = ctx.var("s");
        let v_avg = ctx.var("a");

        let f_val = 2.0f32.powi(-100);
        let f_id = ctx
            .try_intern_value(&Value::Float(Float::from(f_val)))
            .unwrap();
        // w1 = 2^65 (BigInteger), w2 = 2^64 (BigInteger) => w1 * w2 = 2^129 > f32::MAX!
        let w1_id = ctx
            .try_intern_value(&Value::from_bigint(BigInt::from_u128(1u128 << 65)))
            .unwrap();
        let w2_id = ctx
            .try_intern_value(&Value::from_bigint(BigInt::from_u128(1u128 << 64)))
            .unwrap();

        let input = Table {
            vars: vec![v_f, v_w1, v_w2],
            cols: vec![vec![f_id], vec![w1_id], vec![w2_id]],
            len: 1,
            sorted: Vec::new(),
        };
        let aggs = vec![
            (
                v_sum,
                Agg {
                    func: AggregateFunction::Sum,
                    expr: Some(Expr::Var(v_f)),
                    distinct: false,
                    fold: None,
                    registered: None,
                },
            ),
            (
                v_avg,
                Agg {
                    func: AggregateFunction::Avg,
                    expr: Some(Expr::Var(v_f)),
                    distinct: false,
                    fold: None,
                    registered: None,
                },
            ),
        ];
        let out = exec_weighted_group(&ctx, &input, &[], &aggs, &[v_w1, v_w2], true).unwrap();
        let sum_v = ctx.cursor_value_checked(out.cols[0][0]).unwrap().unwrap();
        let avg_v = ctx.cursor_value_checked(out.cols[1][0]).unwrap().unwrap();
        let Value::Float(sf) = sum_v else {
            panic!("expected Float SUM, got {sum_v:?}");
        };
        let Value::Float(af) = avg_v else {
            panic!("expected Float AVG, got {avg_v:?}");
        };
        assert_eq!(f32::from(sf), 2.0f32.powi(29));
        assert_eq!(f32::from(af), f_val);
    }

    #[test]
    fn factorize_respects_memory_budget_and_cancellation() {
        let s = star_dataset();
        let snap = s.snapshot();
        let q = format!(
            "{PREFIXES}SELECT ?g (COUNT(*) AS ?c) (SUM(?v) AS ?s) \
             WHERE {{ ?k ex:group ?g . ?k ex:val ?v . ?k ex:p1 ?x . ?k ex:p2 ?y }} GROUP BY ?g"
        );

        // Pre-triggered cancellation
        let cancel = Arc::new(AtomicBool::new(true));
        let err = query(
            snap.clone(),
            &q,
            &QueryOptions {
                optimizations: Some(opt_factorized(true)),
                no_cache: true,
                cancel: Some(cancel),
                ..Default::default()
            },
        )
        .err()
        .expect("expected cancellation error");
        assert!(
            matches!(err, crate::error::Error::Cancelled),
            "expected Cancelled, got {err:?}"
        );

        // Extremely tight memory limit
        let err = query(
            snap,
            &q,
            &QueryOptions {
                optimizations: Some(opt_factorized(true)),
                no_cache: true,
                max_memory_bytes: Some(128),
                ..Default::default()
            },
        )
        .err()
        .expect("expected memory limit error");
        assert!(
            err.to_string().to_lowercase().contains("memory")
                || err.to_string().to_lowercase().contains("budget"),
            "expected memory limit error, got {err:?}"
        );
    }

    #[test]
    fn ungrouped_star_count_factorizes_with_spill_and_keeps_merge_joins() {
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for h in 0..40 {
            ttl.push_str(&format!("ex:h{h} ex:grp ex:g{} .\n", h % 4));
            for i in 0..10 {
                ttl.push_str(&format!("ex:h{h} ex:b1 ex:x{h}_{i} .\n"));
                ttl.push_str(&format!("ex:h{h} ex:b2 ex:y{h}_{i} .\n"));
            }
        }
        let store = make_store(&ttl);
        store.compact().unwrap();
        let snap = store.snapshot();

        let dir = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 1 << 28,
            query_bytes: 1 << 28,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();

        let q = format!(
            "{PREFIXES}SELECT (COUNT(*) AS ?n) \
             WHERE {{ ?h ex:grp ?g . ?h ex:b1 ?x . ?h ex:b2 ?y }}"
        );
        let r_fact = query(
            snap.clone(),
            &q,
            &QueryOptions {
                optimizations: Some(opt_factorized(true)),
                no_cache: true,
                spill: Some(spill.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let r_plain = query(
            snap.clone(),
            &q,
            &QueryOptions {
                optimizations: Some(opt_factorized(false)),
                no_cache: true,
                spill: Some(spill.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(sorted_rows(&r_fact), sorted_rows(&r_plain));
        assert_eq!(
            sorted_rows(&r_fact),
            vec!["\"4000\"^^<http://www.w3.org/2001/XMLSchema#integer>"]
        );

        fn count_op(plan: &PlanInfo, op: &str) -> usize {
            usize::from(plan.operator == op)
                + plan.children.iter().map(|c| count_op(c, op)).sum::<usize>()
        }
        fn has_description(plan: &PlanInfo, needle: &str) -> bool {
            plan.description.contains(needle)
                || plan.children.iter().any(|c| has_description(c, needle))
        }
        // Ungrouped COUNT(*) keeps O(1) accumulator state, so it must still factorize
        // when disk spilling is enabled, with a single top-level WeightedGroupBy and
        // sort-preserving MergeJoins (no flat-hash-table fallback from GroupCountFromIndex).
        assert_eq!(
            count_op(r_fact.plan(), "WeightedGroupBy"),
            1,
            "expected single WeightedGroupBy without nested re-aggregation:\n{:#?}",
            r_fact.plan()
        );
        assert!(
            !has_op(r_fact.plan(), "HashJoin")
                && !has_description(r_fact.plan(), "flat hash table"),
            "expected sort-preserving MergeJoins without hash fallback:\n{:#?}",
            r_fact.plan()
        );
        assert!(
            r_fact.plan().children[0].children[0].children[0].estimated_rows <= 100.0,
            "expected join estimated_rows to reflect pre-aggregated fan-in, got:\n{:#?}",
            r_fact.plan()
        );

        // When factorization declines a nested branching COUNT(*) (e.g., OPTIONAL inside
        // the join tree), planning must fall through to CountJoin rather than plain GroupBy.
        let q_opt = format!(
            "{PREFIXES}SELECT (COUNT(*) AS ?n) \
             WHERE {{ {{ ?h ex:grp ?g . OPTIONAL {{ ?h ex:b1 ?x }} }} . ?h ex:b2 ?y }}"
        );
        let r_opt = query(
            snap.clone(),
            &q_opt,
            &QueryOptions {
                optimizations: Some(opt_factorized(true)),
                no_cache: true,
                spill: Some(spill),
                ..Default::default()
            },
        )
        .unwrap();
        let r_opt_plain = query(
            snap,
            &q_opt,
            &QueryOptions {
                optimizations: Some(opt_factorized(false)),
                no_cache: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(sorted_rows(&r_opt), sorted_rows(&r_opt_plain));
        assert!(
            has_op(r_opt.plan(), "CountJoin"),
            "expected CountJoin fallback when factorization declines nested branching COUNT(*):\n{:#?}",
            r_opt.plan()
        );
    }
}
