//! The full-result cache for a cursor, as the eager executor uses it for the root of a
//! plan. A cursor looks the root up when it opens. A hit serves the cached table batch
//! by batch under a charge of the whole table, and a hit the budget cannot hold runs the
//! plan instead. A miss copies the root's batches as they are pulled and stores the copy
//! once the cursor completes. The copy is the cache's storage in the making, as the
//! eager executor's copy into the cache is, so it is not charged to the query and leaves
//! the query's budget and peak as they were. It is given up once it passes the largest
//! entry the cache keeps, so a streamed answer holds at most that much more memory than
//! without the cache (an eighth of the cache, 32 MiB by default). A cursor that stops
//! early or fails stores nothing.
//!
//! The eager executor also caches the subtrees below the root, and a cursor does not:
//! its operators pull their inputs batch by batch and never hold a subtree's whole
//! result.

use super::capacity_bytes;
use crate::error::{Error, Result};
use crate::sparql::cache::{CacheKey, Footprint, KeyPlan};
use crate::sparql::ctx::{Ctx, OwnedCharge};
use crate::sparql::exec;
use crate::sparql::plan::Node;
use crate::sparql::table::Table;
use std::sync::Arc;

/// What the result cache has for the root of a cursor's plan.
pub(super) enum Lookup {
    /// The root is not cached: a cheap leaf, an algorithm call, a query with initial
    /// bindings or a cache that is off.
    Off,
    /// The cached result, with its charge.
    Hit(Table, OwnedCharge),
    /// The copy that fills the cache from the cursor's batches.
    Fill(Box<Fill>),
}

/// Look up the result of `node`, the root of a cursor's plan, as
/// `exec::execute_owned_with_diagnostics` looks up a node it runs. `bound` says
/// whether the cursor fills columns with initial bindings after its plan runs, which
/// the plan's key does not describe.
pub(super) fn open(ctx: &Arc<Ctx>, node: &Node, bound: bool) -> Result<Lookup> {
    let results = &ctx.snap.results;
    if bound
        || !ctx.snap.cacheable
        || !ctx.use_cache
        || !results.enabled()
        || !exec::caches(&node.kind)
        || ctx.source_preparation.is_some()
        || node.graph_singleton().is_some()
        || exec::contains_algorithm(node)
    {
        return Ok(Lookup::Off);
    }
    let Some(key) = crate::sparql::cache::key(node, ctx) else {
        return Ok(Lookup::Off);
    };
    let plan = KeyPlan::new(node);
    // A cached result the budget cannot hold is not served: the plan runs as a cursor
    // instead, which may keep within the budget where the whole result does not.
    let hit = match results.get_with_plan(&key, &plan, ctx) {
        Ok(hit) => hit,
        // the lookup checks the cached rows against the output budgets first
        Err(Error::BudgetExceeded(_)) => None,
        Err(e) => return Err(e),
    };
    if let Some(table) = hit
        && let Some(charge) = OwnedCharge::try_new_optional(ctx, capacity_bytes(&table))
    {
        return Ok(Lookup::Hit(table, charge));
    }
    let mut vars = node.vars.clone();
    vars.sort_unstable();
    Ok(Lookup::Fill(Box::new(Fill {
        key,
        footprint: plan.take_footprint(),
        vars,
        table: None,
        limit: results.max_entry_bytes(),
    })))
}

/// A copy of the batches of a cursor's root, for the result cache.
pub(super) struct Fill {
    key: CacheKey,
    footprint: Option<Footprint>,
    /// The root's variables, sorted, which every batch holds.
    vars: Vec<crate::sparql::table::VarId>,
    table: Option<Table>,
    /// The cache's weight of the largest entry it keeps.
    limit: u64,
}

impl Fill {
    /// Copy `batch`, or say with `false` that the copy is given up: the batch holds
    /// other variables than the root, or the copy outgrows what the cache keeps.
    pub(super) fn push(&mut self, batch: &Table) -> bool {
        let table = match &mut self.table {
            Some(table) => table,
            None => {
                let mut vars = batch.vars.clone();
                vars.sort_unstable();
                if vars != self.vars {
                    return false;
                }
                self.table.insert(Table::empty(batch.vars.clone()))
            }
        };
        if table.vars != batch.vars {
            return false;
        }
        let Some(len) = table.len.checked_add(batch.len) else {
            return false;
        };
        // the cache's weight of the copy, eight bytes a cell
        if (len as u64).saturating_mul(table.width() as u64 * 8) > self.limit {
            return false;
        }
        for (col, from) in table.cols.iter_mut().zip(&batch.cols) {
            col.extend_from_slice(from);
        }
        table.len = len;
        true
    }

    /// Store the copy of a cursor that completed in `exec_ms` of pulling, when that is
    /// as long as a result must take to be worth keeping.
    pub(super) fn finish(self, ctx: &Ctx, exec_ms: f64) {
        let results = &ctx.snap.results;
        if exec_ms < results.min_ms {
            return;
        }
        let table = self.table.unwrap_or_else(|| Table::empty(self.vars));
        let plan = KeyPlan::of_footprint(self.footprint);
        results.put_with_plan(self.key, plan, &table, ctx);
    }
}
