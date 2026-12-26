//! Seeded execution: a column of node ids that one query of a request read, joined into
//! a later query of the same request on the same snapshot, without writing the nodes as
//! terms and looking them up again.
//!
//! The later query names the column as a placeholder, a `VALUES ?v {}` with no rows over
//! the seed's variable ([`Seed::placeholder`]). The planner puts the ids where it
//! stands. A query without [`QueryOptions::seed`](super::QueryOptions::seed) plans the
//! same pattern as the empty table that it is in SPARQL.

use super::QueryOptions;
use super::ctx::Ctx;
use super::plan::{Kind, Node};
use super::pool::PoolGrant;
use super::table::{Table, VarId};
use crate::error::{Budget, BudgetKind, Error, Result};
use crate::id::{Id, Tag};
use crate::store::Snapshot;
use oxrdf::Variable;
use spargebra::algebra::GraphPattern;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

/// How many items a pass over the nodes of a seed handles between two checks.
const POLL: usize = 1024;

/// How many ids are sorted between two checks.
const SORTED: usize = 1 << 14;

/// The cancellation sources and the deadline of a request, for its work between queries.
pub struct Controls<'a> {
    opts: &'a QueryOptions,
    deadline: Option<Instant>,
}

impl<'a> Controls<'a> {
    /// The controls of `opts`, whose relative timeout ends at `deadline`.
    pub fn new(opts: &'a QueryOptions, deadline: Option<Instant>) -> Controls<'a> {
        Controls {
            opts,
            deadline: super::earlier_deadline(opts.deadline, deadline),
        }
    }

    pub fn check(&self) -> Result<()> {
        if let Some(c) = &self.opts.cancel
            && c.load(Ordering::Relaxed)
        {
            return Err(Error::Cancelled);
        }
        if let Some(c) = &self.opts.cancellation {
            c.check()?;
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    /// [`check`](Self::check) for item `i` of a pass, once every few items.
    #[inline]
    pub fn poll(&self, i: usize) -> Result<()> {
        if i.is_multiple_of(POLL) {
            self.check()
        } else {
            Ok(())
        }
    }
}

/// Memory of a request outside its queries, admitted to the request's limit and its grant
/// before it is allocated, and given back on drop.
struct Held {
    grant: Option<Arc<PoolGrant>>,
    limit: Option<u64>,
    bytes: u64,
}

impl Held {
    fn new(opts: &QueryOptions) -> Held {
        Held {
            grant: opts.grant.clone(),
            limit: opts.max_memory_bytes,
            bytes: 0,
        }
    }

    fn add(&mut self, bytes: u64) -> Result<()> {
        let requested = self.bytes.saturating_add(bytes);
        if let Some(limit) = self.limit
            && requested > limit
        {
            return Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::Memory,
                limit,
                requested,
            }));
        }
        if let Some(g) = &self.grant {
            g.charge(bytes)?;
        }
        self.bytes = requested;
        Ok(())
    }

    fn release(&mut self, bytes: u64) {
        self.bytes -= bytes;
        if let Some(g) = &self.grant {
            g.release(bytes);
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.release(self.bytes);
    }
}

fn id_bytes(n: usize) -> u64 {
    (n as u64).saturating_mul(size_of::<Id>() as u64)
}

/// The ids of a seed with their admission.
struct Ids {
    /// sorted and distinct
    ids: Vec<Id>,
    held: Held,
}

/// Distinct node ids of one snapshot, bound to one variable of a query.
#[derive(Clone)]
pub struct Seed {
    var: String,
    ids: Arc<Ids>,
    generation: Arc<crate::store::Generation>,
    commit: u64,
}

impl std::fmt::Debug for Seed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Seed")
            .field("var", &self.var)
            .field("ids", &self.len())
            .field("commit", &self.commit)
            .finish()
    }
}

/// Whether `id` names a stored IRI or blank node, so that it means the same node in
/// every query of its snapshot. An id that one query minted does not.
fn persistent(id: Id) -> bool {
    match id.tag() {
        Tag::Vocab | Tag::Delta => true,
        Tag::BNode => id.payload() & Id::LOCAL_BNODE_BIT == 0,
        _ => false,
    }
}

impl Seed {
    /// The ids of results of queries on `snap`, bound to `var`. `None` when one of them
    /// has a meaning only inside the query that returned it, or is no dictionary term;
    /// the caller then passes the nodes as terms. The ids count against the memory limit
    /// and the grant of `controls` while they are read and as long as the seed lives.
    pub fn new(
        snap: &Snapshot,
        var: &str,
        ids: impl IntoIterator<Item = Id>,
        controls: &Controls<'_>,
    ) -> Result<Option<Seed>> {
        controls.check()?;
        let mut held = Held::new(controls.opts);
        let mut out: Vec<Id> = Vec::new();
        for (i, id) in ids.into_iter().enumerate() {
            controls.poll(i)?;
            if !persistent(id) {
                return Ok(None);
            }
            if out.len() == out.capacity() {
                let old = out.capacity();
                let grown = (old * 2).max(16);
                held.add(id_bytes(grown))?;
                out.reserve_exact(grown - old);
                held.release(id_bytes(old));
            }
            out.push(id);
        }
        sort(&mut out, &mut held, controls)?;
        let mut kept = 0;
        for i in 0..out.len() {
            controls.poll(i)?;
            if kept == 0 || out[kept - 1] != out[i] {
                out[kept] = out[i];
                kept += 1;
            }
        }
        out.truncate(kept);
        Ok(Some(Seed {
            var: var.to_string(),
            ids: Arc::new(Ids { ids: out, held }),
            generation: snap.generation.clone(),
            commit: snap.commit,
        }))
    }

    /// The pattern that stands for the seed in a query.
    pub fn placeholder(var: Variable) -> GraphPattern {
        GraphPattern::Values {
            variables: vec![var],
            bindings: Vec::new(),
        }
    }

    /// How many nodes the seed holds.
    pub fn len(&self) -> usize {
        self.ids.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.ids.is_empty()
    }

    /// Refuse a snapshot whose ids are not the seed's.
    pub(super) fn check(&self, snap: &Snapshot) -> Result<()> {
        if Arc::ptr_eq(&self.generation, &snap.generation) && self.commit == snap.commit {
            Ok(())
        } else {
            Err(Error::invalid(
                "the seed of the query was read on another snapshot",
            ))
        }
    }

    /// The plan of a `VALUES` over `variables` without rows, when it is this seed's
    /// placeholder.
    pub(super) fn leaf(&self, ctx: &Ctx, variables: &[Variable]) -> Result<Option<Node>> {
        let [variable] = variables else {
            return Ok(None);
        };
        if variable.as_str() != self.var {
            return Ok(None);
        }
        // the rows count for each placeholder, and the memory once, in `admit`
        ctx.check_output_rows(self.len())?;
        let var = ctx.var(&self.var);
        let table = ctx.seed_table(|| self.admit(ctx, var))?;
        let est = table.len() as f64;
        let mut node = Node::leaf(
            Kind::SharedValues(table),
            vec![var],
            est,
            format!("{est} seeded rows"),
        );
        node.certain = vec![var];
        node.sorted = vec![var];
        node.cost = est * 0.25;
        Ok(Some(node))
    }

    /// The seed as a table of the query of `ctx`, which the query owns until its context
    /// drops. The query's account also takes the seed's own ids, so that the limit of
    /// the query covers both. A grant counts those ids twice while the query runs.
    fn admit(&self, ctx: &Ctx, var: VarId) -> Result<Table> {
        ctx.charge_owned(id_bytes(self.len()).saturating_add(self.ids.held.bytes))?;
        let mut table = Table::new(vec![var]);
        table.cols[0] = self.ids.ids.clone();
        table.len = self.len();
        table.sorted = vec![var];
        Ok(table)
    }
}

/// Sort `ids` in runs, then merge the runs, with a check between two bounded steps.
fn sort(ids: &mut Vec<Id>, held: &mut Held, controls: &Controls<'_>) -> Result<()> {
    for run in ids.chunks_mut(SORTED) {
        controls.check()?;
        run.sort_unstable();
    }
    let n = ids.len();
    if n <= SORTED {
        return Ok(());
    }
    let (before, scratch) = (id_bytes(ids.capacity()), id_bytes(n));
    held.add(scratch)?;
    let mut out: Vec<Id> = Vec::with_capacity(n);
    let mut width = SORTED;
    while width < n {
        out.clear();
        for start in (0..n).step_by(2 * width) {
            let mid = (start + width).min(n);
            let end = (mid + width).min(n);
            let (mut a, mut b) = (start, mid);
            while a < mid || b < end {
                controls.poll(out.len())?;
                if b == end || a < mid && ids[a] <= ids[b] {
                    out.push(ids[a]);
                    a += 1;
                } else {
                    out.push(ids[b]);
                    b += 1;
                }
            }
        }
        std::mem::swap(ids, &mut out);
        width *= 2;
    }
    // either buffer may be the one that stays
    drop(out);
    held.release((before + scratch).saturating_sub(id_bytes(ids.capacity())));
    Ok(())
}

#[cfg(test)]
#[path = "seed_tests.rs"]
mod tests;
