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
//!    `Kind::WeightedGroup`, folding each surviving row with the product of its branch
//!    multiplicities.

use super::ctx::{Charge, Ctx};
use super::exec::{AggState, ScratchAdmit, SumAdmit};
use super::expr::{Expr, Row, Val};
use super::indexjoin::{IndexJoinSpec, Probe};
use super::plan::{Agg, JoinAlgo, Kind, Node, ScanSpec, group, push_distinct_half_join};
use super::table::{Table, VarId};
use super::value::Value;
use crate::error::Result;
use crate::id::{Id, Tag};
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::algebra::AggregateFunction;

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

fn probe_node(ctx: &Ctx, probe: Probe, est: f64) -> Node {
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
    node.kind = Kind::Join { algo, keys: shared };
    node.vars = vars;
    node.certain = certain;
    node.sorted = sorted;
    node.desc = desc;
    node.cost =
        node.children[0].cost + node.children[1].cost + node.children[0].est + node.children[1].est;
}

/// Partition `IndexJoin` probes into dead-branch probes (only `key` is shared with the
/// input or other probes, and all other probe variables are dead) and remaining probes.
fn partition_dead_probes(
    ctx: &Ctx,
    input: &Node,
    key: VarId,
    probes: &[Probe],
    live: &FxHashSet<VarId>,
) -> Vec<bool> {
    let mut dead = vec![false; probes.len()];
    if !input.certain.contains(&key) {
        return dead;
    }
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
        if has_non_key && ok {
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
            let est = node.est;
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
                let r = probe_node(ctx, p, est);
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
            if all_certain {
                let pre_r = can_pre_aggregate(ctx, &node.children[1], &shared, live);
                let pre_l = can_pre_aggregate(ctx, &node.children[0], &shared, live);

                if pre_r {
                    let r = std::mem::replace(
                        &mut node.children[1],
                        Node::leaf(Kind::Empty, Vec::new(), 0.0, String::new()),
                    );
                    node.children[1] = pre_aggregate_branch(ctx, r, &shared, weight_vars);
                } else {
                    factorize_tree(ctx, &mut node.children[1], &right_live, weight_vars);
                }

                if pre_l {
                    let l = std::mem::replace(
                        &mut node.children[0],
                        Node::leaf(Kind::Empty, Vec::new(), 0.0, String::new()),
                    );
                    node.children[0] = pre_aggregate_branch(ctx, l, &shared, weight_vars);
                } else {
                    factorize_tree(ctx, &mut node.children[0], &left_live, weight_vars);
                }
            } else {
                // Join keys are not certainly bound on both sides: do not pre-aggregate
                // across this join (SPARQL UNDEF compatibility matches across keys), but
                // still recurse into children where inner joins may be certain.
                let (l, r) = node.children.split_at_mut(1);
                factorize_tree(ctx, &mut l[0], &left_live, weight_vars);
                factorize_tree(ctx, &mut r[0], &right_live, weight_vars);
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
            let est = node.est;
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
                let pnode = probe_node(ctx, p, est);
                let pre = pre_aggregate_branch(ctx, pnode, &[key], weight_vars);
                cur = combine_join_nodes(ctx, cur, pre, vec![key]);
            }
            *node = cur;
        }
        _ => {}
    }
}

/// Attempt to factorize an aggregation `Group(keys, aggs, child)`.
///
/// Mutates `child` in-place when rewriting:
/// - For multiplicity-insensitive aggregates, lowers dead branches to `HalfJoin` and returns
///   `None` so `plan::group` wraps the rewritten child in a standard `Kind::Group`.
/// - For multiplicity-sensitive aggregates, pre-aggregates dead branches into per-key
///   multiplicity subplans and returns `Some(weight_vars)` to wrap in `Kind::WeightedGroup`.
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
    Node {
        kind: Kind::WeightedGroup {
            keys,
            aggs,
            weight_vars,
        },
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
// WeightedGroup execution
// ------------------------------------------------------------------------------

struct FactorizeAdmit<'a>(&'a Charge<'a>);

impl ScratchAdmit for FactorizeAdmit<'_> {}

impl SumAdmit for FactorizeAdmit<'_> {
    fn admit(&mut self, old: u64, new: u64) -> Result<bool> {
        if new > old {
            self.0.add(new - old)?;
        }
        Ok(true)
    }
}

enum ArgSource<'a> {
    Star,
    Col(Option<usize>),
    Expr(&'a Expr),
}

fn decode_weight(ctx: &Ctx, id: Id) -> Result<u128> {
    if id.tag() == Tag::Int {
        let v = id.as_i64();
        return Ok(u128::try_from(v).unwrap_or(0));
    }
    if id.is_undef() {
        return Ok(0);
    }
    match ctx.cursor_value_checked(id)? {
        Some(Value::Integer(v)) => Ok(u128::try_from(i64::from(v)).unwrap_or(0)),
        Some(Value::BigInteger(b)) => Ok(b.to_string().parse::<u128>().unwrap_or(0)),
        _ => Ok(0),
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

fn fold_weight(
    state: &mut AggState,
    ctx: &Ctx,
    agg: &Agg,
    id: Option<Id>,
    mut weight: u128,
    admit: &mut dyn SumAdmit,
) -> Result<()> {
    while weight > 0 {
        let chunk = weight.min(u64::MAX as u128) as u64;
        state.add_weighted(ctx, agg, id, chunk, admit)?;
        weight -= chunk as u128;
    }
    Ok(())
}

/// Execute `Kind::WeightedGroup` over `input`, multiplying each row's `weight_vars`
/// columns to obtain its exact positive multiplicity.
pub(super) fn exec_weighted_group(
    ctx: &Ctx,
    input: &Table,
    keys: &[VarId],
    aggs: &[(VarId, Agg)],
    weight_vars: &[VarId],
) -> Result<Table> {
    let mut out_vars: Vec<VarId> = Vec::with_capacity(keys.len() + aggs.len());
    out_vars.extend_from_slice(keys);
    out_vars.extend(aggs.iter().map(|(v, _)| *v));

    if input.is_empty() {
        if keys.is_empty() {
            let mut cols = Vec::with_capacity(aggs.len());
            for (_, agg) in aggs {
                let id = AggState::new(agg).finish(ctx, agg)?;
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
            input
                .col_of(*w)
                .expect("WeightedGroup input missing synthetic weight column")
        })
        .collect();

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

    let mem = ctx.charge(0)?;
    let var_map = if needs_var_map {
        mem.add(ctx.nvars() as u64 * 16 + 128)?;
        input.var_map(ctx.nvars())
    } else {
        Vec::new()
    };

    let mut states: Vec<Vec<AggState>> = (0..aggs.len()).map(|_| Vec::new()).collect();
    let mut distinct_sets: Vec<Option<FxHashSet<(u32, Id)>>> = aggs
        .iter()
        .map(|(_, agg)| agg.distinct.then(FxHashSet::default))
        .collect();

    let mut single_groups: FxHashMap<Id, usize> = FxHashMap::default();
    let mut multi_groups: FxHashMap<Box<[Id]>, usize> = FxHashMap::default();
    let mut group_keys: Vec<Vec<Id>> = (0..keys.len()).map(|_| Vec::new()).collect();
    let mut num_groups: usize = 0;

    let per_group_bytes =
        (aggs.len() * size_of::<AggState>() + keys.len() * size_of::<Id>() + 64) as u64;

    if keys.is_empty() {
        mem.add(per_group_bytes)?;
        for (idx, (_, agg)) in aggs.iter().enumerate() {
            states[idx].push(AggState::new(agg));
        }
        num_groups = 1;
    }

    let mut key_buf: Vec<Id> = Vec::with_capacity(keys.len());
    let mut admit = FactorizeAdmit(&mem);

    for row in 0..input.len() {
        if row & 4095 == 0 {
            ctx.check()?;
        }

        let mut weight: u128 = 1;
        for &wc in &weight_cols {
            let w = decode_weight(ctx, input.cols[wc][row])?;
            weight = weight.saturating_mul(w);
            if weight == 0 {
                break;
            }
        }
        if weight == 0 {
            continue;
        }

        let slot = if keys.is_empty() {
            0
        } else if keys.len() == 1 {
            let k = key_cols[0].map_or(Id::UNDEF, |c| input.cols[c][row]);
            if let Some(&s) = single_groups.get(&k) {
                s
            } else {
                mem.add(per_group_bytes + 32)?;
                let s = num_groups;
                num_groups += 1;
                single_groups.insert(k, s);
                group_keys[0].push(k);
                for (idx, (_, agg)) in aggs.iter().enumerate() {
                    states[idx].push(AggState::new(agg));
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
                mem.add(per_group_bytes + (keys.len() as u64 * 8) + 64)?;
                let s = num_groups;
                num_groups += 1;
                let boxed: Box<[Id]> = key_buf.as_slice().into();
                multi_groups.insert(boxed, s);
                for (ki, &kv) in key_buf.iter().enumerate() {
                    group_keys[ki].push(kv);
                }
                for (idx, (_, agg)) in aggs.iter().enumerate() {
                    states[idx].push(AggState::new(agg));
                }
                s
            }
        };

        for (idx, (_, agg)) in aggs.iter().enumerate() {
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
                    if !seen.insert((slot as u32, id)) {
                        continue;
                    }
                    mem.add(64)?;
                }
                states[idx][slot].add_weighted(ctx, agg, arg_id, 1, &mut admit)?;
            } else {
                fold_weight(&mut states[idx][slot], ctx, agg, arg_id, weight, &mut admit)?;
            }
        }
    }

    let out_bytes = (out_vars.len() as u64)
        .saturating_mul(num_groups as u64)
        .saturating_mul(size_of::<Id>() as u64);
    mem.add(out_bytes)?;

    let mut out_cols: Vec<Vec<Id>> = Vec::with_capacity(out_vars.len());
    out_cols.extend(group_keys);
    for (idx, (_, agg)) in aggs.iter().enumerate() {
        let mut col = Vec::with_capacity(num_groups);
        for (g, st) in states[idx].drain(..).enumerate() {
            if g & 4095 == 0 {
                ctx.check()?;
            }
            col.push(st.finish(ctx, agg)?);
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
    use crate::io::{RdfFormat, Source};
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

    fn check_diff(snap: &Arc<Snapshot>, text: &str) -> QueryResult {
        let on = run_opt(snap.clone(), text, Optimizations::ALL);
        let off = run_opt(snap.clone(), text, Optimizations::NONE);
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
            Optimizations::ALL,
        );
        assert!(has_op(r.plan(), "WeightedGroupBy"), "{:#?}", r.plan());
        let rows = sorted_rows(&r);
        // 5 * 1_000_000 = 5_000_000 rows; SUM = (1+2+3+4+5) * 1_000_000 = 15_000_000
        assert_eq!(rows.len(), 1);
        assert!(rows[0].contains("5000000"), "unexpected row: {}", rows[0]);
        assert!(rows[0].contains("15000000"), "unexpected row: {}", rows[0]);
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
                optimizations: Some(Optimizations::ALL),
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
                optimizations: Some(Optimizations::ALL),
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
}
