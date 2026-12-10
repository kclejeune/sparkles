//! The full-result cache for a cursor, as the eager executor uses it for the root of a
//! plan. A cursor looks the root up when it opens. A hit serves the cached table batch
//! by batch under a charge of the whole table, and a hit the budget cannot hold runs the
//! plan instead and leaves the entry as it is. A miss copies the root's batches as they
//! are pulled and stores the copy once the cursor completes.
//!
//! The copy is the cache's storage in the making, as the eager executor's copy into the
//! cache is, so it is not charged to the query's budget and leaves the query's budget
//! and peak as they were. It is charged to the server's memory pool instead, through the
//! query's grant, so that slow readers cannot hold copies beyond the pool. The copy is
//! given up when the pool cannot grow it, when it would take more than half of what the
//! grant could still grow by, and once it passes the largest entry the cache keeps (an
//! eighth of the cache, 32 MiB by default). A query without a grant has no pool to
//! charge, and its copy is bounded by that largest entry alone. A cursor that stops
//! early or fails stores nothing.
//!
//! The eager executor also caches the subtrees below the root, and a cursor does not:
//! its operators pull their inputs batch by batch and never hold a subtree's whole
//! result. A root that is a projection or a slice of one scan is not cached either. A
//! SELECT reads it in place from the index, which is as cheap to repeat as the scans the
//! cache leaves out, and the cursor then does no work for the cache when it opens.

use super::capacity_bytes;
use crate::error::Result;
use crate::sparql::cache::{CacheKey, Footprint, KeyPlan, Probe};
use crate::sparql::ctx::{Ctx, OwnedCharge};
use crate::sparql::exec;
use crate::sparql::plan::{Kind, Node};
use crate::sparql::pool::PoolGrant;
use crate::sparql::table::Table;
use std::sync::Arc;

/// What the result cache has for the root of a cursor's plan.
pub(super) enum Lookup {
    /// The root is not cached: a cheap leaf, a projection or slice of one, an algorithm
    /// call, a query with initial bindings, a cache that is off, or an entry that the
    /// query cannot hold.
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
        || over_one_scan(node)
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
    // instead, which may keep within the budget where the whole result does not. The
    // entry stays, so the cursor does not copy its rows again.
    let probe = results.probe_with_plan(&key, &plan, ctx, |rows, width, sorted| {
        OwnedCharge::try_new_optional(ctx, copy_bytes(rows, width, sorted))
    })?;
    match probe {
        Probe::Hit(table, charge) => {
            debug_assert!(capacity_bytes(&table) <= charge.bytes());
            Ok(Lookup::Hit(table, charge))
        }
        Probe::Refused => Ok(Lookup::Off),
        Probe::Miss => {
            let mut vars = node.vars.clone();
            vars.sort_unstable();
            Ok(Lookup::Fill(Box::new(Fill {
                key,
                footprint: plan.take_footprint(),
                vars,
                table: None,
                limit: results.max_entry_bytes(),
                charge: PoolCharge {
                    grant: ctx.grant().cloned(),
                    bytes: 0,
                },
            })))
        }
    }
}

/// Whether `node` is a projection or a slice from the start of one scan or range scan,
/// the plans a SELECT cursor reads in place from the index without caching.
fn over_one_scan(node: &Node) -> bool {
    match &node.kind {
        Kind::Scan(_) | Kind::RangeScan(..) => true,
        Kind::Project(_) | Kind::Slice { offset: 0, .. } if node.children.len() == 1 => {
            over_one_scan(&node.children[0])
        }
        _ => false,
    }
}

/// The bytes of the copy of a cached entry of `rows` rows, `width` columns and `sorted`
/// sort variables, as [`capacity_bytes`] counts the table the copy makes.
fn copy_bytes(rows: usize, width: usize, sorted: usize) -> u64 {
    let cells = (rows as u64).saturating_mul(width as u64).saturating_mul(8);
    cells
        .max(
            (rows as u64)
                .saturating_mul(8)
                .saturating_mul(u64::from(width == 0)),
        )
        .saturating_add(width as u64 * 4)
        .saturating_add(sorted as u64 * 4)
        .saturating_add(width as u64 * 24)
        .saturating_add(128)
}

/// Bytes of the server's memory pool that a [`Fill`] holds through the query's grant,
/// given back when it drops.
struct PoolCharge {
    grant: Option<Arc<PoolGrant>>,
    bytes: u64,
}

impl PoolCharge {
    /// Take `more` bytes from the pool, or say with `false` that the copy is given up:
    /// the pool cannot cover them, or they would leave the query less room to grow than
    /// the copy takes.
    fn grow(&mut self, more: u64) -> bool {
        let Some(grant) = &self.grant else {
            return true;
        };
        let total = self.bytes.saturating_add(more);
        if total > grant.growth_room().saturating_add(self.bytes) / 2 || grant.charge(more).is_err()
        {
            return false;
        }
        self.bytes = total;
        true
    }
}

impl Drop for PoolCharge {
    fn drop(&mut self) {
        if let Some(grant) = &self.grant
            && self.bytes > 0
        {
            grant.release(self.bytes);
        }
    }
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
    /// The pool's bytes for the copy's columns.
    charge: PoolCharge,
}

impl Fill {
    /// Copy `batch`, or say with `false` that the copy is given up: the batch holds
    /// other variables than the root, the copy outgrows what the cache keeps, or the
    /// server's memory pool cannot hold it.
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
        let row_bytes = table.width() as u64 * 8;
        if (len as u64).saturating_mul(row_bytes) > self.limit {
            return false;
        }
        // The columns grow by doubling, as a vector does, up to the rows the cache keeps,
        // and the pool is charged for each growth before the columns take it.
        let capacity = table.cols.first().map_or(usize::MAX, Vec::capacity);
        if len > capacity {
            let most = usize::try_from(self.limit / row_bytes).unwrap_or(usize::MAX);
            let target = capacity.saturating_mul(2).min(most).max(len);
            if !self.charge.grow((target - capacity) as u64 * row_bytes) {
                return false;
            }
            for col in &mut table.cols {
                col.reserve_exact(target - col.len());
            }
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
