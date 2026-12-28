//! Experimental whole-group comparison. The switch is local to a test thread
//! until the cost coefficients and crossover have been timed on Intel.
//! Only plain, bounded, filter-free BGPs enter the comparison. Both candidates
//! therefore see the same scans, without duplicating callbacks or consuming a
//! filter from the other plan.

use super::{DP_BITMASK_MAX, MULTIWAY_PLAN_PHASE, PlanCredit, order_inner};
use crate::error::Result;
use crate::sparql::ctx::Ctx;
use crate::sparql::join::leapfrog::LeapfrogJoin;
use crate::sparql::plan::{JoinAlgo, Kind, Node, Planner};
use crate::sparql::table::Table;
use std::cell::Cell;

thread_local! {
    pub(crate) static THRESHOLD: Cell<Option<f64>> = const { Cell::new(None) };
    pub(crate) static PRICES: Cell<Option<(f64, f64)>> = const { Cell::new(None) };
    pub(crate) static SEEKS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn eligible(items: &[Vec<Node>]) -> bool {
    (3..=DP_BITMASK_MAX).contains(&items.len())
        && items
            .iter()
            .flatten()
            .all(|n| matches!(n.kind, Kind::Scan(_)))
}

/// A work estimate in scan-row units. The base plan cost includes the trie
/// prefix seeks and branch imbalance from estimate_wcoj_cost. Charge another
/// row per cache line written and a read/write pass over spilled build bytes.
fn extra(ctx: &Ctx, node: &Node, room: f64) -> Result<f64> {
    ctx.check()?;
    let mut cost = node.est * node.vars.len() as f64 * 8.0 / 64.0;
    let mut scratch = 0.0;
    match (&node.kind, node.children.as_slice()) {
        (Kind::Join { keys, algo }, [l, r]) => {
            if *algo == JoinAlgo::Hash {
                scratch = (l.est * (l.vars.len() + 2) as f64)
                    .min(r.est * (r.vars.len() + 2) as f64)
                    * 8.0;
            }
            for &key in keys {
                // Unequal average run lengths increase duplicate run work.
                let a = (l.est / l.d(key).max(1.0)).max(1.0);
                let b = (r.est / r.d(key).max(1.0)).max(1.0);
                cost += (a.max(b) / a.min(b)).log2() * l.est.min(r.est) / 4.0;
            }
        }
        (Kind::IndexJoin(probes) | Kind::UnionIndexJoin(probes), [input]) => {
            cost += input.d(probes.key).min(input.est) * probes.probes.len() as f64;
        }
        (Kind::MultiwayJoin(spec), _) => {
            scratch = LeapfrogJoin::estimated_state_bytes(&ctx.snap, spec, false) as f64;
        }
        (Kind::Sort(_), _) => scratch = node.est * (node.vars.len() + 1) as f64 * 8.0,
        _ => {}
    }
    if scratch > room {
        cost += if ctx.spill.is_some() && !matches!(node.kind, Kind::MultiwayJoin(_)) {
            2.0 * (scratch - room) / 8.0
        } else {
            f64::INFINITY
        };
    }
    for child in &node.children {
        cost += extra(ctx, child, room)?;
    }
    Ok(cost)
}

pub(super) fn compare(pl: &Planner, items: Vec<Vec<Node>>, threshold: f64) -> Result<Node> {
    let room = pl.ctx.memory_room() as f64;
    let _credit = PlanCredit::new(pl, MULTIWAY_PLAN_PHASE, |layout| {
        layout.slots::<Vec<Node>>(items.len())?;
        for group in &items {
            layout.slots::<Node>(group.len())?;
            for n in group {
                layout.node(n)?;
            }
        }
        Ok(())
    })?;
    let binary = order_inner(pl, items.clone(), &mut Vec::new(), false)?;
    let previous = super::FORCE_MULTIWAY_JOIN.replace(true);
    let candidate = order_inner(pl, items, &mut Vec::new(), true);
    super::FORCE_MULTIWAY_JOIN.set(previous);
    let hybrid = candidate?;
    let b = binary.cost + extra(pl.ctx, &binary, room)?;
    let h = hybrid.cost + extra(pl.ctx, &hybrid, room)?;
    PRICES.set(Some((b, h)));
    Ok(if h.is_finite() && h < b * threshold {
        hybrid
    } else {
        binary
    })
}

/// The only runtime switch is at a fully materialized inner join, before
/// emitting any pair. Never reorder a promised output, rescan a child, or
/// change a join with unbound keys, a residual predicate or a second key.
pub(crate) fn replan(ctx: &Ctx, node: &Node, l: &Table, r: &Table) -> Result<bool> {
    if THRESHOLD.get().is_none() || !node.sorted.is_empty() {
        return Ok(false);
    }
    let Kind::Join {
        algo: JoinAlgo::Hash,
        keys,
    } = &node.kind
    else {
        return Ok(false);
    };
    let ([key], [left, right]) = (keys.as_slice(), node.children.as_slice()) else {
        return Ok(false);
    };
    if l.sorted.first() != Some(key)
        || r.sorted.first() != Some(key)
        || l.vars.iter().any(|v| v != key && r.vars.contains(v))
    {
        return Ok(false);
    }
    let changed = |actual: usize, estimate: f64| actual as f64 > 4.0 * estimate.max(1.0);
    if !changed(l.len, left.est) && !changed(r.len, right.est) {
        return Ok(false);
    }
    for table in [l, r] {
        let Some(c) = table.col_of(*key) else {
            return Ok(false);
        };
        for part in table.cols[c].chunks(1024) {
            ctx.check()?;
            if part.iter().any(|v| v.is_undef()) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[test]
fn replan_only_complete_sorted_inputs_before_emission() {
    use crate::id::Id;
    use crate::sparql::{exec, plan};
    use crate::store::{Store, StoreOptions};
    let store = Store::in_memory(StoreOptions::default());
    let ctx = Ctx::new(store.snapshot());
    let key = ctx.var("k");
    let mut l = Table::new(vec![key]);
    let mut r = Table::new(vec![key]);
    for i in 0..32 {
        l.push_row(&[Id::from_i64(i / 2).unwrap()]);
        r.push_row(&[Id::from_i64(i).unwrap()]);
    }
    l.sorted.push(key);
    r.sorted.push(key);
    let mut node = plan::hash_join(
        exec::values_leaf(l.clone()),
        exec::values_leaf(r.clone()),
        vec![key],
        &ctx,
    );
    node.sorted.clear();
    THRESHOLD.set(Some(1.0));
    assert!(!replan(&ctx, &node, &l, &r).unwrap());
    node.children[0].est = 1.0;
    assert!(replan(&ctx, &node, &l, &r).unwrap());
    let (result, _) = crate::sparql::cursor::collect_plan(&ctx, &node).unwrap();
    assert_eq!(result.as_table().cols, l.cols);
    node.sorted.push(key);
    assert!(!replan(&ctx, &node, &l, &r).unwrap());
    node.sorted.clear();
    l.cols[0][0] = Id::UNDEF;
    assert!(!replan(&ctx, &node, &l, &r).unwrap());
    THRESHOLD.set(None);
}

#[test]
fn physical_cost_reflects_width_skew_and_spill_room() {
    use crate::id::Id;
    use crate::sparql::{exec, plan};
    use crate::store::{Store, StoreOptions};
    let store = Store::in_memory(StoreOptions::default());
    let mut ctx = Ctx::new(store.snapshot());
    let key = ctx.var("k");
    let mut input = Table::new(vec![key]);
    for i in 0..32 {
        input.push_row(&[Id::from_i64(i).unwrap()]);
    }
    let mut node = plan::hash_join(
        exec::values_leaf(input.clone()),
        exec::values_leaf(input),
        vec![key],
        &ctx,
    );
    for child in &mut node.children {
        child.dist.insert(key, 32.0);
    }
    let narrow = extra(&ctx, &node, 4096.0).unwrap();
    node.vars.push(ctx.var("payload"));
    let wide = extra(&ctx, &node, 4096.0).unwrap();
    assert!(wide > narrow);
    node.children[1].dist.insert(key, 1.0);
    let skewed = extra(&ctx, &node, 4096.0).unwrap();
    assert!(skewed > wide);
    assert!(extra(&ctx, &node, 64.0).unwrap().is_infinite());
    let dir = tempfile::tempdir().unwrap();
    let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
        dir: dir.path().to_path_buf(),
        max_bytes: 64 << 20,
        query_bytes: 64 << 20,
        min_free_bytes: 0,
        encrypted: false,
    })
    .unwrap();
    ctx.spill = Some(std::sync::Arc::new(spill.query(None)));
    let spilled = extra(&ctx, &node, 64.0).unwrap();
    assert!(spilled.is_finite() && spilled > skewed);
}
