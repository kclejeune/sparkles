//! `LATERAL` (Jena ARQ, SPARQL proposal SEP-0006): `Lateral(L, R)` evaluates `R` once
//! per solution μ of `L`, with the variables μ binds replaced by their values, and
//! merges each solution of the substituted `R` with μ. A variable μ leaves unbound is not
//! replaced. Inside a sub-select of `R`, a variable the sub-select does not project is a
//! different variable and is not replaced either (see [`Planner::scoped`]).
//!
//! # Plans
//!
//! When substitution cannot change `R`'s solutions, `Lateral(L, R)` is the join of `L`
//! and `R` ([`join_equivalent`]), and the planner plans it as one, inside its group's
//! join order. That holds when `R` mentions no variable in scope in `L`, or when `R` is
//! in the algebra whose substituted solutions are its solutions restricted to μ: basic
//! graph patterns, paths that cannot match a zero-length path, joins, `GRAPH` and
//! deterministic FILTERs, with no variable of `L` *risky* in `R` (used by a FILTER over a
//! pattern that does not always bind it). This is the analysis, and the argument, of the
//! EXISTS decorrelation in [`super::exists`].
//!
//! Any other lateral is a [`Kind::Lateral`] operator over `L`'s plan. It groups `L`'s
//! rows by their values of the variables `R` mentions, plans `R` for each group with
//! those values as constants of the planner (as `EXISTS` is evaluated per row), runs it
//! and joins its solutions with the group's rows.
//!
//! # Parallel groups
//!
//! The eager executor runs the groups of a large left side on the rayon pool, in batches
//! of [`PARALLEL_GROUPS`], and appends each batch in the order its keys first appeared,
//! so the rows and their order are those of a sequential run. A worker plans and runs a
//! group on a stack sized for the right side, reads under the caller's tier policy and
//! holds its result's memory until the batch is merged. A batch therefore needs the
//! memory of its groups together, where a sequential run needs one group at a time.

use super::ctx::Ctx;
use super::cursor::collect_plan;
use super::exec::join_tables;
use super::plan::{ActiveGraph, Kind, Node, Planner, collect_pattern_vars, join_est};
use super::query_memory::QueryMemoryLease;
use super::table::{Materialized, Table, VarId};
use crate::error::Result;
use crate::id::Id;
use crate::store::tier::LocalOnly;
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::algebra::GraphPattern;

/// A `LATERAL` evaluated per group of the left side's rows.
#[derive(Clone)]
pub struct LateralSpec {
    /// the right side
    pub pattern: GraphPattern,
    /// the active graph of the right side
    pub graph: ActiveGraph,
    /// the variables of the left side that the right side mentions: substituted per
    /// group when bound
    pub keys: Vec<VarId>,
    /// the constants in force where the LATERAL was planned (initial bindings, the row
    /// of an enclosing EXISTS or LATERAL)
    pub outer: Vec<(VarId, Id)>,
    /// which of `outer` a sub-select hides (see [`Planner::scoped`])
    pub outer_scoped: Vec<VarId>,
    /// an OPTIONAL evaluated per left row (ARQ's property functions read the left
    /// side's values): a left row without solutions on the right is kept, and the
    /// expression is the OPTIONAL's filter
    pub optional: Option<Option<spargebra::algebra::Expression>>,
    /// Jena's `SERVICE <loop:>`: the substitution also reaches the variables of
    /// sub-selects that do not project them, and the keys are every variable of the
    /// left side that the right side mentions anywhere
    pub unscoped: bool,
    /// `SERVICE <loop:…>` over a remote endpoint: the right side is sent there, for
    /// several groups at once with `bulk` (see [`super::enhancer`])
    pub service: Option<Box<super::enhancer::RemoteLoop>>,
}

/// The groups that run in parallel before their results are merged. The query is checked
/// for cancellation and its row limits between batches as well as inside each group.
const PARALLEL_GROUPS: usize = 256;

#[cfg(test)]
type BatchHook = Box<dyn FnMut(usize)>;

#[cfg(test)]
thread_local! {
    /// Tests: called on the query's thread after each parallel batch is merged, with the
    /// rows merged so far.
    static BATCH_HOOK: std::cell::RefCell<Option<BatchHook>> =
        const { std::cell::RefCell::new(None) };
}

/// The names of the variables `R` mentions where substitution reaches them: in scope,
/// in FILTERs, BIND and OPTIONAL expressions and EXISTS patterns, and projected by its
/// sub-selects.
fn mentioned(right: &GraphPattern) -> Vec<String> {
    let mut names = Vec::new();
    collect_pattern_vars(right, &mut names);
    names.sort_unstable();
    names.dedup();
    names
}

/// The variables that can be bound in `L`'s solutions and are not constants already.
fn left_names(p: &Planner<'_>, left: &GraphPattern) -> FxHashSet<String> {
    let mut out = FxHashSet::default();
    left.on_in_scope_variable(|v| {
        if !p.subst.contains_key(&p.ctx.var(v.as_str())) {
            out.insert(v.as_str().to_string());
        }
    });
    out
}

/// Whether `Lateral(left, right)` has the solutions of the join of `left` and `right`
/// (see the module documentation).
pub(super) fn join_equivalent(p: &Planner<'_>, left: &GraphPattern, right: &GraphPattern) -> bool {
    if p.ctx
        .extensions
        .as_ref()
        .is_some_and(|r| r.references(right))
    {
        return false;
    }
    let lv = left_names(p, left);
    if mentioned(right).iter().all(|n| !lv.contains(n)) {
        return true;
    }
    let mut risky = FxHashSet::default();
    match super::exists::certain(p.ctx, right, &mut risky) {
        Ok(_) => risky.iter().all(|v| !lv.contains(&p.ctx.var_name(*v))),
        Err(_) => false,
    }
}

/// The plan of `Lateral(left, right)` that evaluates `right` per group of `left`'s rows.
pub(super) fn plan(
    p: &mut Planner<'_>,
    left: Node,
    right: &GraphPattern,
    g: &ActiveGraph,
) -> Result<Node> {
    plan_with(p, left, right, g, None, false)
}

/// The plan of `LeftJoin(left, right, expr)` that evaluates `right` per group of
/// `left`'s rows, as ARQ evaluates an OPTIONAL with substitution.
pub(super) fn plan_optional(
    p: &mut Planner<'_>,
    left: Node,
    right: &GraphPattern,
    expr: Option<&spargebra::algebra::Expression>,
    g: &ActiveGraph,
) -> Result<Node> {
    plan_with(p, left, right, g, Some(expr.cloned()), false)
}

/// The plan of `left` joined (or, with `optional`, left-joined) with
/// `SERVICE <loop:> { right }` over the dataset itself: a `LATERAL` whose substitution
/// reaches into sub-selects, evaluated against the query's default graph as a separate
/// query would be.
pub(super) fn plan_loop_self(
    p: &mut Planner<'_>,
    left: Node,
    right: &GraphPattern,
    optional: Option<Option<spargebra::algebra::Expression>>,
) -> Result<Node> {
    plan_with(p, left, right, &ActiveGraph::Default, optional, true)
}

fn plan_with(
    p: &mut Planner<'_>,
    left: Node,
    right: &GraphPattern,
    g: &ActiveGraph,
    optional: Option<Option<spargebra::algebra::Expression>>,
    unscoped: bool,
) -> Result<Node> {
    if optional.is_none()
        && !unscoped
        && let Some(knn_join) = super::geojoin::lateral_knn(p, &left, right, g)?
    {
        return Ok(knn_join);
    }
    let ctx = p.ctx;
    let names = if unscoped {
        super::enhancer::all_vars(right)
    } else {
        mentioned(right)
    };
    let keys: Vec<VarId> = names
        .iter()
        .map(|n| ctx.var(n))
        .filter(|v| left.vars.contains(v))
        .collect();
    // Schema-only outer inputs allow planning required property arguments without
    // executing callbacks. Actual bound substitutions are installed per left row.
    let calls_extensions = ctx.extensions.as_ref().is_some_and(|r| r.references(right));
    let old_inputs = p.property_inputs.clone();
    let old_scoped = if calls_extensions {
        Some(p.scoped.clone())
    } else {
        None
    };
    if calls_extensions {
        p.property_inputs.extend(keys.iter().copied());
        if !unscoped {
            p.scoped.extend(keys.iter().copied());
        }
    }
    let planned = p.plan(right, g, Vec::new());
    p.property_inputs = old_inputs;
    if let Some(scoped) = old_scoped {
        p.scoped = scoped;
    }
    let r = planned?;
    if keys.is_empty() && optional.is_none() && !calls_extensions {
        return Ok(super::plan::join(left, r, ctx));
    }
    let mut vars = left.vars.clone();
    let mut certain = left.certain.clone();
    for v in &r.vars {
        if !vars.contains(v) {
            vars.push(*v);
        }
    }
    if optional.is_none() {
        for v in &r.certain {
            if !certain.contains(v) {
                certain.push(*v);
            }
        }
    }
    let est = match optional {
        Some(_) => join_est(&left, &r, &keys).max(left.est).max(1.0),
        None => join_est(&left, &r, &keys).max(1.0),
    };
    // a group plans and runs the right side, a fraction of its unsubstituted cost
    let groups = keys
        .iter()
        .map(|k| left.dist.get(k).copied().unwrap_or(left.est))
        .fold(1.0f64, |a, b| a * b.max(1.0))
        .min(left.est.max(1.0));
    let cost = left.cost + groups * (64.0 + r.cost / groups.max(1.0)) + est;
    let dist = vars
        .iter()
        .map(|v| {
            let d = left
                .dist
                .get(v)
                .or_else(|| r.dist.get(v))
                .copied()
                .unwrap_or(est);
            (*v, d.min(est))
        })
        .collect();
    let desc = format!(
        "{}per row on {}",
        if optional.is_some() { "OPTIONAL " } else { "" },
        keys.iter()
            .map(|k| format!("?{}", ctx.var_name(*k)))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let mut outer: Vec<(VarId, Id)> = p.subst.iter().map(|(v, id)| (*v, *id)).collect();
    outer.sort_unstable_by_key(|(v, _)| *v);
    let mut outer_scoped: Vec<VarId> = p.scoped.iter().copied().collect();
    outer_scoped.sort_unstable();
    let spec = LateralSpec {
        pattern: right.clone(),
        graph: g.clone(),
        keys,
        outer,
        outer_scoped,
        optional,
        unscoped,
        service: None,
    };
    Ok(Node {
        kind: Kind::Lateral(Box::new(spec)),
        children: vec![left],
        vars,
        certain,
        sorted: Vec::new(),
        est,
        cost,
        dist,
        desc,
    })
}

/// Run a [`LateralSpec`] over the left side's rows `l`: the rows of `vars` and run
/// statistics (groups evaluated, inner solutions, plan count, and whether batched
/// execution ran).
pub(super) fn run(
    ctx: &Ctx,
    spec: &LateralSpec,
    l: &Table,
    vars: &[VarId],
    cache: Option<&mut Option<Box<super::lateral_batch::Template>>>,
    left_estimate: f64,
) -> Result<(Materialized<'static>, super::lateral_batch::LateralRunStats)> {
    if let Some((rows, stats)) = super::lateral_batch::run_lateral(ctx, spec, l, vars, cache)? {
        return Ok((Materialized::plain(rows), stats));
    }
    let mut layout = super::checked_layout::Layout::unchecked(false);
    layout.slots::<Option<usize>>(spec.keys.len())?;
    layout.slots::<Id>(spec.keys.len())?;
    let scratch = ctx.charge(layout.bytes())?;
    let cols: Vec<Option<usize>> = spec.keys.iter().map(|k| l.col_of(*k)).collect();
    let mut groups: FxHashMap<Vec<Id>, Vec<usize>> = FxHashMap::default();
    let mut order: Vec<Vec<Id>> = Vec::new();
    let calls_extensions = ctx
        .extensions
        .as_ref()
        .is_some_and(|r| r.references(&spec.pattern));
    let per_solution = calls_extensions
        || !super::exists::pure_pattern(&spec.pattern)
        || spec
            .optional
            .as_ref()
            .and_then(Option::as_ref)
            .is_some_and(|e| !super::exists::pure(e));
    let mut out = Table::new(vars.to_vec());
    let mut solutions = 0;
    if !per_solution {
        // The row numbers of the groups, whose lists grow by doubling.
        scratch.add((l.len() as u64).saturating_mul(2 * size_of::<usize>() as u64))?;
    }
    let mut admitted = 0;
    for i in 0..l.len() {
        if i.is_multiple_of(1024) {
            ctx.check()?;
        }
        let key: Vec<Id> = cols
            .iter()
            .map(|c| c.map_or(Id::UNDEF, |c| l.cols[c][i]))
            .collect();
        // A volatile call observes each solution, including duplicates. No
        // grouping index is needed when every group is a singleton.
        if per_solution {
            solutions +=
                ctx.with_bnode_scope(|| run_group(ctx, spec, l, &key, &[i], vars, &mut out))?;
            continue;
        }
        if order.len() == admitted {
            // Admit the next groups before their keys are stored. The number doubles, as
            // the capacity of the index and of the key list does.
            let next = (admitted * 2).clamp(1, l.len());
            scratch.add(((next - admitted) as u64).saturating_mul(group_bytes(spec.keys.len())))?;
            admitted = next;
        }
        groups
            .entry(key)
            .or_insert_with_key(|k| {
                order.push(k.clone());
                Vec::new()
            })
            .push(i);
    }
    let count = if per_solution { l.len() } else { order.len() };
    // The eager kernel has consumed the left input. A short cursor batch
    // (including a pushed-down limit) never starts speculative work.
    let output = if left_estimate >= 1024.0
        && l.len() >= 1024
        && order.len() > 1
        && spec.service.is_none()
        && !spec.unscoped
        && spec.optional.is_none()
        && !per_solution
        && rayon::current_num_threads() > 1
    {
        use rayon::prelude::*;
        drop(out);
        let mut merged = Materialized::empty_fast(ctx, vars, &[])?;
        let slots = order.len().min(PARALLEL_GROUPS) * size_of::<GroupResult>();
        scratch.add(slots as u64)?;
        // A worker has neither the stack nor the tier policy of the query's thread.
        let depth = super::depth::pattern_depth(&spec.pattern);
        let local = LocalOnly::active();
        let run = |key: &Vec<Id>| -> Result<GroupResult> {
            let _local = local.then(LocalOnly::enter);
            super::depth::with_stack(depth, || {
                ctx.with_group_plans(|| {
                    // Without columns until the group has admitted its table.
                    let mut rows = Table::empty(Vec::new());
                    let (n, hold) =
                        run_group_into(ctx, spec, l, key, &groups[key], vars, &mut rows, true)?;
                    Ok((rows, n, hold))
                })
            })
        };
        for batch in order.chunks(PARALLEL_GROUPS) {
            ctx.check()?;
            let results =
                LocalOnly::parallel(|| batch.par_iter().map(run).collect::<Result<Vec<_>>>())?;
            solutions += append_parallel_batch(ctx, &mut merged, results)?;
            #[cfg(test)]
            BATCH_HOOK.with_borrow_mut(|hook| {
                if let Some(hook) = hook {
                    hook(merged.table.len());
                }
            });
        }
        merged.into_lease_owned(ctx)?
    } else {
        for key in &order {
            solutions += run_group(ctx, spec, l, key, &groups[key], vars, &mut out)?;
        }
        Materialized::plain(out)
    };
    Ok((
        output,
        super::lateral_batch::LateralRunStats {
            groups: count,
            solutions,
            plans: count,
            batched: false,
        },
    ))
}

/// The bytes one group adds to the index by key and to the key list, with the spare
/// capacity both have after they grow, and the first allocation of its list of rows.
fn group_bytes(width: usize) -> u64 {
    let key = size_of::<Vec<Id>>();
    let entry = key + size_of::<Vec<usize>>() + 1;
    let keys = width.saturating_mul(2 * size_of::<Id>());
    (3 * entry + 2 * key + 4 * size_of::<usize>()).saturating_add(keys) as u64
}

/// The joined rows of one group, the number of its inner solutions and the memory of the
/// rows. A group without rows has a table without columns and holds no memory.
type GroupResult = (Table, usize, Option<QueryMemoryLease>);

// Admit growing the destination while all worker tables are still paid for.
// Its capacity stays charged while later batches run and passes to the parent.
fn append_parallel_batch(
    ctx: &Ctx,
    merged: &mut Materialized<'_>,
    results: Vec<GroupResult>,
) -> Result<usize> {
    let total = results.iter().fold(merged.table.len(), |n, (rows, ..)| {
        n.saturating_add(rows.len())
    });
    ctx.check_output_rows(total)?;
    merged.reserve_rows(ctx, total)?;
    let mut solutions = 0;
    // The indexed parallel iterator retains the sequential key order.
    for (rows, n, _hold) in results {
        ctx.check()?;
        solutions += n;
        if !rows.is_empty() {
            merged.table.append(rows);
        }
    }
    Ok(solutions)
}

/// Evaluate one outer key group of `spec` by per-key substitution and append its joined
/// rows to `out`, returning the number of inner solutions produced.
pub(super) fn run_group(
    ctx: &Ctx,
    spec: &LateralSpec,
    l: &Table,
    key: &[Id],
    group_rows: &[usize],
    vars: &[VarId],
    out: &mut Table,
) -> Result<usize> {
    run_group_into(ctx, spec, l, key, group_rows, vars, out, false).map(|(n, _)| n)
}

// Sibling workers retain their results until the ordered merge. Admit the
// product before joining, while the right plan's own leases are still held.
fn reserve_group(ctx: &Ctx, left: usize, right: usize, width: usize) -> Result<QueryMemoryLease> {
    let rows = super::ctx::table_bytes(left.saturating_mul(right), width);
    ctx.memory_lease(rows.saturating_add(columns_bytes(width)).saturating_add(64))
}

/// The variable and column vectors of a table with `width` columns, and the column map
/// that a join builds beside them.
fn columns_bytes(width: usize) -> u64 {
    super::exec::materialize_bytes(0, width)
}

/// What the join of a group needs beside its result: the copy of the left rows, the pair
/// of row numbers of each joined row, and the joined table before its projection to
/// `width` columns, which moves the columns it keeps.
fn join_copies(left: usize, l: &Table, r: &Table, right: usize, width: usize) -> u64 {
    let joined = l.width().saturating_add(r.width());
    let rows = left.saturating_mul(right);
    [
        super::ctx::table_bytes(left, l.width()),
        columns_bytes(l.width()),
        super::ctx::table_bytes(rows, 1),
        columns_bytes(joined),
        super::exec::materialize_bytes(rows, joined.saturating_sub(width)),
    ]
    .into_iter()
    .fold(64, u64::saturating_add)
}

#[allow(clippy::too_many_arguments)]
fn run_group_into(
    ctx: &Ctx,
    spec: &LateralSpec,
    l: &Table,
    key: &[Id],
    group_rows: &[usize],
    vars: &[VarId],
    out: &mut Table,
    parallel: bool,
) -> Result<(usize, Option<QueryMemoryLease>)> {
    ctx.check()?;
    let calls_extensions = ctx
        .extensions
        .as_ref()
        .is_some_and(|r| r.references(&spec.pattern));
    let lease_mark = ctx.plan_lease_count();
    let _lease_guard = LeaseGuard(ctx, lease_mark);
    let mut p = Planner::new(ctx);
    p.subst.extend(spec.outer.iter().copied());
    p.scoped.extend(spec.outer_scoped.iter().copied());
    if calls_extensions {
        p.property_inputs.extend(spec.keys.iter().copied());
        if !spec.unscoped {
            p.scoped.extend(spec.keys.iter().copied());
        }
    }
    for (k, id) in spec.keys.iter().zip(key) {
        if !id.is_undef() {
            p.subst.insert(*k, *id);
            if !spec.unscoped {
                p.scoped.insert(*k);
            }
        }
    }
    let graph = match &spec.graph {
        ActiveGraph::Var(v) => match p.subst.get(v) {
            Some(id) => ActiveGraph::Named(*id),
            None => spec.graph.clone(),
        },
        g => g.clone(),
    };
    super::lateral_batch::note_lateral_plan();
    let node = p.plan(&spec.pattern, &graph, Vec::new())?;
    let (input, _) = collect_plan(ctx, &node)?;
    let r = input.as_table();
    let solutions = r.len();
    if r.is_empty() && spec.optional.is_none() {
        return Ok((0, None));
    }
    let right_rows = if spec.optional.is_some() {
        solutions.max(1)
    } else {
        solutions
    };
    let hold = parallel
        .then(|| reserve_group(ctx, group_rows.len(), right_rows, vars.len()))
        .transpose()?;
    let _copies = parallel
        .then(|| ctx.memory_lease(join_copies(group_rows.len(), l, r, right_rows, vars.len())))
        .transpose()?;
    let rows = l.take_rows(group_rows);
    let joined = match &spec.optional {
        Some(expr) => {
            let expr = expr.as_ref().map(|e| p.compile(e, &graph)).transpose()?;
            let mut note = None;
            super::exec::left_join(ctx, &rows, r, expr.as_ref(), &mut note)?
        }
        None => join_tables(ctx, &rows, r, &[], false)?,
    };
    ctx.check_output(out.len() + joined.len(), vars.len())?;
    if parallel {
        *out = joined.project(vars);
    } else {
        out.append(joined.project(vars));
    }
    Ok((solutions, hold))
}

struct LeaseGuard<'a>(&'a Ctx, usize);

impl Drop for LeaseGuard<'_> {
    fn drop(&mut self) {
        self.0.truncate_plan_leases(self.1);
    }
}

#[cfg(test)]
#[test]
fn parallel_group_credit_precedes_the_join_and_lasts_until_merge() {
    let store = crate::store::Store::in_memory(Default::default());
    let mut ctx = Ctx::new(store.snapshot());
    ctx.mem_limit = 25_000;
    let first = reserve_group(&ctx, 32, 32, 2).unwrap();
    assert!(reserve_group(&ctx, 32, 32, 2).is_err());
    drop(first);
    assert!(reserve_group(&ctx, 32, 32, 2).is_ok());
    assert!(reserve_group(&ctx, usize::MAX, 2, 1).is_err());
}

#[cfg(test)]
#[test]
fn a_wide_group_is_admitted_with_its_columns_and_an_empty_one_has_none() {
    const WIDTH: usize = 2000;
    let store = crate::store::Store::in_memory(Default::default());
    let mut ctx = Ctx::new(store.snapshot());
    let vars: Vec<VarId> = (0..WIDTH as VarId).collect();
    let columns = (WIDTH * (size_of::<VarId>() + size_of::<Vec<Id>>())) as u64;
    // One row of a wide table costs its column vectors as well as its cells, and so do
    // the copies beside it.
    let cells = (WIDTH * size_of::<Id>()) as u64;
    ctx.mem_limit = 1 << 30;
    let before = ctx.live_bytes();
    let one = reserve_group(&ctx, 1, 1, WIDTH).unwrap();
    assert!(ctx.live_bytes() - before >= columns + cells);
    drop(one);
    let wide = Table::new(vars.clone());
    let narrow = Table::new(vec![0]);
    assert!(join_copies(1, &wide, &narrow, 1, WIDTH) >= 2 * columns + cells);
    // A batch of empty groups merges into a wide result within the budget of that result
    // alone, where one more wide table would not fit.
    ctx.mem_limit = ctx.live_bytes() + columns + columns / 2;
    let mut merged = Materialized::empty_fast(&ctx, &vars, &[]).unwrap();
    assert!(ctx.memory_lease(columns).is_err());
    let batch = (0..PARALLEL_GROUPS)
        .map(|_| (Table::empty(Vec::new()), 0, None))
        .collect();
    assert_eq!(append_parallel_batch(&ctx, &mut merged, batch).unwrap(), 0);
    assert_eq!((merged.table.len(), merged.table.width()), (0, WIDTH));
}

#[cfg(test)]
#[test]
fn parallel_lateral_retains_previous_batches_during_worker_admission() {
    let store = crate::store::Store::in_memory(Default::default());
    let mut ctx = Ctx::new(store.snapshot());
    ctx.mem_limit = 36_000;
    let vars = [0, 1];
    let mut merged = Materialized::empty_fast(&ctx, &vars, &[]).unwrap();
    for _ in 0..2 {
        let batch = (0..256)
            .map(|_| {
                let lease = ctx.memory_lease(80).unwrap();
                let mut table = Table::new(vars.to_vec());
                table.push_row(&[Id::UNDEF; 2]);
                (table, 1, Some(lease))
            })
            .collect();
        assert_eq!(
            append_parallel_batch(&ctx, &mut merged, batch).unwrap(),
            256
        );
    }
    assert_eq!(merged.table.len(), 512);
    // A worker needing 28 KiB would fit alongside just one 4 KiB batch.
    // The second batch is still live when the next worker starts.
    assert!(reserve_group(&ctx, 256, 7, 2).is_err());
    let output = merged.into_lease_owned(&ctx).unwrap();
    assert!(reserve_group(&ctx, 256, 7, 2).is_err());
    drop(output);
    assert!(reserve_group(&ctx, 256, 7, 2).is_ok());
}

#[cfg(test)]
#[path = "lateral_parallel_tests.rs"]
mod parallel_tests;
