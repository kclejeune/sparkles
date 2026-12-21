//! A subtree outside the incremental fragment (spec F13 §3.4). It is evaluated by the
//! query engine at the new snapshot of every pass whose changes match its footprint, and
//! its change is the difference from its previous output, which it keeps. The rest of
//! the circuit stays incremental, and the node is exact.
//!
//! A whole query that a dataset's materialized inferences make one such node is not
//! evaluated again when it is a basic graph pattern (projected or not) without a dataset
//! clause. Its default graph is then the merge of the stored default graph and the graphs
//! of inferences, and the triples of that merge a commit changes are the triples of the
//! commit's changed quads in those graphs whose presence in the merge changed. The node
//! joins each changed triple at each triple pattern with the merge after the change for
//! the patterns before it and before the change for those after it, which gives the
//! exact change of the solutions ([`Entailed`]). RDFS on read, a view restricted by
//! access, a store whose default graph is the union of its graphs, a rewritten store,
//! a pattern that calls a property function or a computed GeoSPARQL predicate, a change
//! of more triples than the node keeps rows, and joins that would examine more rows or
//! hold more scratch memory than the pass allows evaluate the query again. The joins'
//! scratch is charged to the pass's budget before it grows.

use super::super::budget::ScratchLease;
use super::super::footprint::{FGraph, Footprint, Resolved};
use super::super::pass::Pass;
use super::super::persist::{Reader, Writer};
use super::super::prov::{AChanges, Ann};
use super::super::zset::{Changes, ZSet};
use super::bgp::Bgp;
use spargebra::algebra::{GraphPattern, QueryDataset};
use sparkles_core::error::Result;

#[derive(Clone, Debug)]
pub struct Recompute {
    /// the subtree, with its active graph
    pub pattern: GraphPattern,
    pub footprint: Footprint,
    /// why the subtree is not incremental, for EXPLAIN
    pub reason: String,
    /// the query's dataset clause, for a whole query evaluated again
    pub dataset: Option<QueryDataset>,
    prev: ZSet,
    resolved: Option<Resolved>,
    /// the pattern as a basic graph pattern whose change a pass enumerates, when it is
    /// one
    entailed: Option<Entailed>,
    /// the passes whose change was enumerated rather than evaluated, for tests
    pub(crate) enumerated: u64,
}

impl Recompute {
    pub fn new(pattern: GraphPattern, footprint: Footprint, reason: String) -> Recompute {
        let entailed = Entailed::of(&pattern);
        Recompute {
            pattern,
            footprint,
            reason,
            dataset: None,
            prev: ZSet::new(),
            resolved: None,
            entailed,
            enumerated: 0,
        }
    }

    pub fn init(&mut self, p: &mut Pass, schema: &[u32]) -> Result<Changes> {
        let mut tracked = self.bytes(schema.len());
        let mark = p.output_lease_mark();
        let rows = p.evaluate(&self.pattern, schema, self.dataset.as_ref())?;
        let rows_leases = p.take_output_leases_since(mark);
        self.prev = ZSet::new();
        p.sync_op_state(&mut tracked, 0)?;
        let per_row = super::super::zset::row_bytes(schema.len());
        for (r, w) in &rows {
            p.tick()?;
            if *w != 0 && self.prev.get(r) == 0 {
                let next = (self.prev.len() as u64 + 1).saturating_mul(per_row);
                if next > tracked {
                    p.sync_op_state(&mut tracked, next)?;
                }
            }
            self.prev.add(r.clone(), *w);
        }
        p.sync_op_state(&mut tracked, self.bytes(schema.len()))?;
        for lease in rows_leases {
            p.push_output_lease(lease);
        }
        Ok(rows)
    }

    // footprint_of records a whole-graph entry for every nullable path,
    // even when a surrounding slice or subquery is evaluated as a unit.
    pub(super) fn depends_on_default_existence(&self) -> bool {
        self.footprint.entries.iter().any(|e| {
            matches!(e.g, FGraph::Default) && e.s.is_none() && e.p.is_none() && e.o.is_none()
        })
    }

    pub fn delta(&mut self, p: &mut Pass, schema: &[u32]) -> Result<Changes> {
        if p.full
            && self.dataset.is_none()
            && let Some(e) = &self.entailed
            && let Some((d, lease)) = e.delta(p, schema, self.prev.len())?
        {
            let out = self.apply(p, schema, d);
            drop(lease);
            return out;
        }
        let check_union = p.new.union_default_graph
            && p.access.as_ref().is_some_and(|a| !a.reads_all())
            && self.depends_on_default_existence();
        if !p.full && !check_union {
            if p.added.is_empty() && p.removed.is_empty() {
                return Ok(Vec::new());
            }
            if !self.resolved.as_ref().is_some_and(|r| r.current(&p.new)) {
                self.resolved = Some(self.footprint.resolve(&p.new));
            }
            let r = self.resolved.as_ref().expect("resolved above");
            if !r.touches(p.added.iter().chain(p.removed.iter())) {
                return Ok(Vec::new());
            }
        }
        let mut tracked = self.bytes(schema.len());
        let mark = p.output_lease_mark();
        let raw = p.evaluate(&self.pattern, schema, self.dataset.as_ref())?;
        let raw_leases = p.take_output_leases_since(mark);
        let per_row = super::super::zset::row_bytes(schema.len());
        let mut now_lease = p.scratch_lease();
        let mut now = ZSet::new();
        for (r, w) in raw {
            p.tick()?;
            if w != 0 && now.get(&r) == 0 {
                let next = (now.len() as u64 + 1).saturating_mul(per_row);
                if next > now_lease.bytes() {
                    now_lease.try_set(next)?;
                }
            }
            now.add(r, w);
        }
        drop(raw_leases);
        let mut out_lease = p.scratch_lease();
        let mut d = Changes::new();
        for (r, w) in now.iter() {
            p.tick()?;
            let diff = w - self.prev.get(r);
            if diff != 0 {
                p.preadmit_changes_push(&d, schema.len(), &mut out_lease)?;
                d.push((r.clone(), diff));
            }
        }
        for (r, w) in self.prev.iter() {
            p.tick()?;
            if now.get(r) == 0 {
                p.preadmit_changes_push(&d, schema.len(), &mut out_lease)?;
                d.push((r.clone(), -w));
            }
        }
        let old_prev = std::mem::replace(&mut self.prev, now);
        drop(old_prev);
        let next_bytes = self.bytes(schema.len());
        if next_bytes > tracked {
            let need = next_bytes - tracked;
            let moved = p.move_scratch_to_pass(&mut now_lease, need);
            tracked = tracked.saturating_add(moved);
            if next_bytes > tracked {
                p.sync_op_state(&mut tracked, next_bytes)?;
            }
        } else {
            p.sync_op_state(&mut tracked, next_bytes)?;
        }
        drop(now_lease);
        p.push_output_lease(out_lease);
        Ok(d)
    }

    /// Add the enumerated change `d` to the kept output and return it.
    fn apply(&mut self, p: &mut Pass, schema: &[u32], d: Changes) -> Result<Changes> {
        self.enumerated += 1;
        let mut tracked = self.bytes(schema.len());
        let per_row = super::super::zset::row_bytes(schema.len());
        let mut out_lease = p.scratch_lease();
        let mut out = Changes::new();
        for (r, w) in d {
            p.tick()?;
            if self.prev.get(&r) == 0 {
                let next = (self.prev.len() as u64 + 1).saturating_mul(per_row);
                if next > tracked {
                    p.sync_op_state(&mut tracked, next)?;
                }
            }
            p.preadmit_changes_push(&out, schema.len(), &mut out_lease)?;
            self.prev.add(r.clone(), w);
            out.push((r, w));
        }
        p.sync_op_state(&mut tracked, self.bytes(schema.len()))?;
        p.push_output_lease(out_lease);
        Ok(out)
    }

    /// [`init`](Self::init) with annotations. The query engine does not report a row's
    /// derivations, so every derivation's atoms are unknown.
    pub fn init_a(&mut self, p: &mut Pass, schema: &[u32]) -> Result<AChanges> {
        let mode = p.prov;
        Ok(self
            .init(p, schema)?
            .into_iter()
            .map(|(r, w)| (r, w, Ann::unknown(mode, w)))
            .collect())
    }

    pub fn delta_a(&mut self, p: &mut Pass, schema: &[u32]) -> Result<AChanges> {
        let mode = p.prov;
        Ok(self
            .delta(p, schema)?
            .into_iter()
            .map(|(r, w)| (r, w, Ann::unknown(mode, w)))
            .collect())
    }

    pub fn bytes(&self, width: usize) -> u64 {
        self.prev.bytes(width)
    }

    pub fn clear(&mut self) {
        self.prev = ZSet::new();
        self.resolved = None;
    }

    /// Bound the join work of the passes that enumerate this node's change.
    #[cfg(test)]
    pub(crate) fn set_max_join_work(&mut self, w: u64) {
        if let Some(e) = &mut self.entailed {
            e.max_work = w;
        }
    }

    /// Whether a pass can enumerate the change of this node's output rather than evaluate
    /// it again, when the dataset's inference allows it.
    pub fn enumerable(&self) -> bool {
        self.dataset.is_none() && self.entailed.is_some()
    }

    pub fn save(&self, w: &mut Writer) -> Result<()> {
        w.zset(&self.prev)
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<()> {
        self.prev = r.zset()?;
        self.resolved = None;
        Ok(())
    }
}

/// The most triples a pass's joins visit, and solutions they produce, before it evaluates
/// the node again, unless the node keeps more rows than a sixteenth of that.
const MAX_JOIN_WORK: u64 = 1 << 20;

/// A basic graph pattern wrapper delegating bounded merged-default-graph delta joins
/// to [`Bgp::delta_merged_bounded`].
#[derive(Clone, Debug)]
pub(crate) struct Entailed {
    bgp: Bgp,
    /// the most join work a pass does before it evaluates the node again
    pub(crate) max_work: u64,
}

impl Entailed {
    fn of(pattern: &GraphPattern) -> Option<Entailed> {
        Some(Entailed {
            bgp: Bgp::from_entailed_pattern(pattern)?,
            max_work: MAX_JOIN_WORK,
        })
    }

    fn delta(
        &self,
        p: &mut Pass,
        schema: &[u32],
        kept: usize,
    ) -> Result<Option<(Changes, ScratchLease)>> {
        self.bgp
            .delta_merged_bounded(p, schema, kept, self.max_work)
    }
}
