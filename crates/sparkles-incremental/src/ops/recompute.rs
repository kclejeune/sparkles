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
use super::super::pass::{GraphSel, Pass, Which};
use super::super::persist::{Reader, Writer};
use super::super::prov::{AChanges, Ann};
use super::super::zset::{Changes, Row, ZSet};
use oxrdf::Term;
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::algebra::{GraphPattern, QueryDataset};
use spargebra::term::{NamedNodePattern, TermPattern};
use sparkles_budget::sizes::{table_bytes, table_grown};
use sparkles_core::error::Result;
use sparkles_core::id::Id;
use std::sync::Arc;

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

/// The most changed triples a pass joins before it evaluates the node again, unless the
/// node keeps more rows than that.
const MAX_ENUMERATED: usize = 4096;

/// The most triples a pass's joins visit, and solutions they produce, before it evaluates
/// the node again, unless the node keeps more rows than a sixteenth of that.
const MAX_JOIN_WORK: u64 = 1 << 20;

/// A position of a triple pattern of an [`Entailed`] pattern.
#[derive(Clone, Debug)]
enum Slot {
    /// the variable of this index
    Var(usize),
    Const(Term),
}

/// A basic graph pattern, as triple patterns over numbered variables. A blank node of the
/// pattern is a variable no projection names.
#[derive(Clone, Debug)]
pub(crate) struct Entailed {
    patterns: Vec<[Slot; 3]>,
    vars: Vec<String>,
    /// the most join work a pass does before it evaluates the node again
    pub(crate) max_work: u64,
}

/// A position resolved at a pass.
#[derive(Clone, Copy, Debug)]
enum At {
    Var(usize),
    Id(Id),
}

impl Entailed {
    /// The pattern of a whole query that is a basic graph pattern, projected or not, of
    /// stored triples. A property function computes its answers from triples its pattern
    /// does not name, so a pattern that calls one is evaluated again.
    fn of(pattern: &GraphPattern) -> Option<Entailed> {
        let patterns = match pattern {
            GraphPattern::Bgp { patterns } => patterns,
            GraphPattern::Project { inner, .. } => match inner.as_ref() {
                GraphPattern::Bgp { patterns } => patterns,
                _ => return None,
            },
            _ => return None,
        };
        if sparkles_core::sparql::arqpf::has_calls(patterns) {
            return None;
        }
        let mut e = Entailed {
            patterns: Vec::with_capacity(patterns.len()),
            vars: Vec::new(),
            max_work: MAX_JOIN_WORK,
        };
        let var = |name: String, vars: &mut Vec<String>| -> usize {
            match vars.iter().position(|v| *v == name) {
                Some(i) => i,
                None => {
                    vars.push(name);
                    vars.len() - 1
                }
            }
        };
        for tp in patterns {
            let mut slot = |t: &TermPattern| -> Option<Slot> {
                Some(match t {
                    TermPattern::Variable(v) => Slot::Var(var(v.as_str().to_string(), &mut e.vars)),
                    // a name no query variable has
                    TermPattern::BlankNode(b) => {
                        Slot::Var(var(format!(" {}", b.as_str()), &mut e.vars))
                    }
                    TermPattern::NamedNode(n) => Slot::Const(Term::NamedNode(n.clone())),
                    TermPattern::Literal(l) => Slot::Const(Term::Literal(l.clone())),
                    TermPattern::Triple(_) => return None,
                })
            };
            let s = slot(&tp.subject)?;
            let o = slot(&tp.object)?;
            let p = match &tp.predicate {
                NamedNodePattern::NamedNode(n) => {
                    if super::super::compile::computed_predicate(n.as_str()) {
                        return None;
                    }
                    Slot::Const(Term::NamedNode(n.clone()))
                }
                NamedNodePattern::Variable(v) => {
                    Slot::Var(var(v.as_str().to_string(), &mut e.vars))
                }
            };
            e.patterns.push([s, p, o]);
        }
        Some(e)
    }

    /// The change of the pattern's solutions over the schema `schema` in this pass, with
    /// the lease that charges it, or `None` when the pass must evaluate the pattern again:
    /// the dataset's default graph is not the merge of stored graphs, the pass cannot
    /// compare the snapshots, the change is large, or its joins would visit more triples
    /// or hold more memory than the pass allows.
    fn delta(
        &self,
        p: &mut Pass,
        schema: &[u32],
        kept: usize,
    ) -> Result<Option<(Changes, ScratchLease)>> {
        let Some(inf) = p.inference.clone() else {
            return Ok(None);
        };
        let Some(old) = p.old.clone() else {
            return Ok(None);
        };
        if inf.rdfs.is_some()
            || !Arc::ptr_eq(&old.generation, &p.new.generation)
            || p.new.union_default_graph
            || old.union_default_graph
            || !p.vis.everything()
        {
            return Ok(None);
        }
        let mut scratch = Scratch {
            work: 0,
            max_work: self.max_work.max((kept as u64).saturating_mul(16)),
            bytes: 0,
            max_bytes: p.max_memory_bytes,
            lease: p.scratch_lease(),
            over: false,
        };
        // the graphs whose merge is the default graph
        let mut graphs = vec![Id::DEFAULT_GRAPH];
        for iri in &inf.default_graph_extra {
            if let Some(g) = p.new.lookup_iri(iri).or_else(|| old.lookup_iri(iri))
                && !graphs.contains(&g)
            {
                graphs.push(g);
            }
        }
        // the triples of the merge that changed
        let mut seen: FxHashSet<[Id; 3]> = FxHashSet::default();
        let mut changed: Vec<([Id; 3], i64)> = Vec::new();
        for k in 0..p.added.len() + p.removed.len() {
            let q = if k < p.added.len() {
                p.added[k]
            } else {
                p.removed[k - p.added.len()]
            };
            if !graphs.contains(&q[3]) {
                continue;
            }
            let t = [q[0], q[1], q[2]];
            if seen.contains(&t) {
                continue;
            }
            if !scratch.grow(SET_ENTRY)? {
                return Ok(None);
            }
            seen.insert(t);
            p.tick()?;
            let before = in_merge(p, Which::Old, &graphs, t)?;
            let after = in_merge(p, Which::New, &graphs, t)?;
            if before != after {
                if !scratch.grow(CHANGED_ENTRY)? {
                    return Ok(None);
                }
                changed.push((t, if after { 1 } else { -1 }));
            }
            if changed.len() > MAX_ENUMERATED.max(kept) {
                return Ok(None);
            }
        }
        drop(seen);
        if changed.is_empty() {
            return Ok(Some((Changes::new(), scratch.lease)));
        }
        // the constants, which no quad holds when the store does not know them
        let mut patterns = Vec::with_capacity(self.patterns.len());
        for tp in &self.patterns {
            let mut r = [At::Var(0); 3];
            for (k, slot) in tp.iter().enumerate() {
                r[k] = match slot {
                    Slot::Var(v) => At::Var(*v),
                    Slot::Const(t) => match p.constant(t) {
                        Some(id) => At::Id(id),
                        None => return Ok(Some((Changes::new(), scratch.lease))),
                    },
                };
            }
            patterns.push(r);
        }
        // the solutions are projected onto the schema as the joins produce them, since a
        // projection keeps their multiplicity
        let cols: Vec<Option<usize>> = schema
            .iter()
            .map(|&v| self.vars.iter().position(|x| *x == p.vars[v as usize]))
            .collect();
        let mut j = Join {
            patterns: &patterns,
            graphs: &graphs,
            cols: &cols,
            out: FxHashMap::default(),
            out_entry: OUT_ENTRY.saturating_add(super::super::zset::row_bytes(cols.len())),
            scratch,
        };
        // each changed triple at each pattern, joined with the merge after the change
        // before it and before the change after it
        let n = self.vars.len();
        for i in 0..patterns.len() {
            for &(t, w) in &changed {
                let mut b = vec![None; n];
                if !unify(&patterns[i], t, &mut b) {
                    continue;
                }
                let mut done = vec![false; patterns.len()];
                done[i] = true;
                if !j.join(p, i, &mut done, &b, w)? {
                    return Ok(None);
                }
            }
        }
        let Join { out, scratch, .. } = j;
        Ok(Some((
            out.into_iter().filter(|(_, w)| *w != 0).collect(),
            scratch.lease,
        )))
    }
}

/// The charge of an entry of a hash set of triples, with the table's control byte and
/// slack.
const SET_ENTRY: u64 = 3 * 8 + 8;
/// The charge of a changed triple with its weight.
const CHANGED_ENTRY: u64 = 4 * 8;
/// The charge of an entry of the projected change, besides its row.
const OUT_ENTRY: u64 = std::mem::size_of::<(Row, i64)>() as u64 + 8;
/// The size of a triple a join holds while it extends a solution with it.
const TRIPLE: usize = std::mem::size_of::<[Id; 3]>();

/// The work and memory the enumeration of one pass's change has spent, with their bounds.
struct Scratch {
    work: u64,
    max_work: u64,
    bytes: u64,
    max_bytes: Option<u64>,
    lease: ScratchLease,
    /// a bound was reached, and the pass evaluates the node again
    over: bool,
}

impl Scratch {
    /// Count one unit of work and charge `bytes` more, or `false` when a bound would be
    /// passed, in which case the pass evaluates the node again. The budget's refusal is a
    /// bound like the others, since the evaluation the pass falls back to is charged in
    /// its own right.
    fn grow(&mut self, bytes: u64) -> Result<bool> {
        Ok(self.step() && self.charge(bytes)?)
    }

    /// Count one unit of work, or `false` when the work bound would be passed.
    fn step(&mut self) -> bool {
        if self.over {
            return false;
        }
        self.work += 1;
        if self.work > self.max_work {
            self.over = true;
            return false;
        }
        true
    }

    /// Charge `bytes` more without counting work, or `false` when a bound would be
    /// passed.
    fn charge(&mut self, bytes: u64) -> Result<bool> {
        if self.over {
            return Ok(false);
        }
        let next = self.bytes.saturating_add(bytes);
        if self.max_bytes.is_some_and(|m| next > m) {
            self.over = true;
            return Ok(false);
        }
        if next > self.lease.bytes() {
            match self.lease.try_set(next) {
                Ok(()) => {}
                Err(sparkles_core::error::Error::BudgetExceeded(_)) => {
                    self.over = true;
                    return Ok(false);
                }
                Err(e) => return Err(e),
            }
        }
        self.bytes = next;
        Ok(true)
    }

    /// Release `bytes` of scratch that the enumeration no longer holds.
    fn shrink(&mut self, bytes: u64) {
        self.bytes = self.bytes.saturating_sub(bytes);
        self.lease
            .release(self.lease.bytes().saturating_sub(self.bytes));
    }
}

/// The joins of one pass's enumeration, with the projected change they accumulate.
struct Join<'a> {
    patterns: &'a [[At; 3]],
    graphs: &'a [Id],
    cols: &'a [Option<usize>],
    out: FxHashMap<Row, i64>,
    /// the charge of a new entry of `out`
    out_entry: u64,
    scratch: Scratch,
}

impl Join<'_> {
    /// Extend the solution `b` with the patterns not `done`, the most bound first: those
    /// before `pivot` over the merge after the change, those after it over the merge
    /// before. `false` when a bound of the scratch was reached.
    fn join(
        &mut self,
        p: &mut Pass,
        pivot: usize,
        done: &mut [bool],
        b: &[Option<Id>],
        w: i64,
    ) -> Result<bool> {
        let bound = |a: &At, b: &[Option<Id>]| match a {
            At::Id(id) => Some(*id),
            At::Var(v) => b[*v],
        };
        let patterns = self.patterns;
        let next = (0..patterns.len())
            .filter(|&j| !done[j])
            .max_by_key(|&j| patterns[j].iter().filter(|a| bound(a, b).is_some()).count());
        let Some(j) = next else {
            p.tick()?;
            let row: Row = self
                .cols
                .iter()
                .map(|c| c.and_then(|c| b[c]).unwrap_or(Id::UNDEF))
                .collect();
            if let Some(x) = self.out.get_mut(&row) {
                *x += w;
                return self.scratch.grow(0);
            }
            if !self.scratch.grow(self.out_entry)? {
                return Ok(false);
            }
            self.out.insert(row, w);
            return Ok(true);
        };
        let which = if j < pivot { Which::New } else { Which::Old };
        let [s, pr, o] = patterns[j].map(|a| bound(&a, b));
        // the triples of the merge, each once. Every row a scan examines counts as work,
        // those of other graphs and repeats included, and the set's table is charged at
        // the capacity it grows to, beside the one it grows from, before it grows.
        let mut found: FxHashSet<[Id; 3]> = FxHashSet::default();
        let mut set_bytes = 0u64;
        let graphs = self.graphs;
        let pass: &Pass = p;
        for &g in graphs {
            let scratch = &mut self.scratch;
            pass.scan_examined(which, s, pr, o, GraphSel::Exact(g), &mut |q, hit| {
                if !scratch.step() {
                    return Ok(false);
                }
                if scratch.work.is_multiple_of(1024) {
                    pass.check_control()?;
                }
                if !hit {
                    return Ok(true);
                }
                let t = [q[0], q[1], q[2]];
                if found.contains(&t) {
                    return Ok(true);
                }
                let to = table_grown(found.capacity(), found.len(), 1);
                if to != found.capacity() {
                    let bytes = table_bytes(to, TRIPLE) as u64;
                    if !scratch.charge(bytes)? {
                        return Ok(false);
                    }
                    found.reserve(1);
                    scratch.shrink(set_bytes);
                    set_bytes = bytes;
                }
                found.insert(t);
                Ok(true)
            })?;
            if self.scratch.over {
                return Ok(false);
            }
        }
        // the sorted list is charged beside the set it is made from, which is then freed
        let level = (found.len() * TRIPLE) as u64;
        if !self.scratch.charge(level)? {
            return Ok(false);
        }
        // made at exactly the charged capacity: collecting the set would give a list of
        // at least 4 slots, more than 1 to 3 triples were charged for
        let mut list: Vec<[Id; 3]> = Vec::with_capacity(found.len());
        list.extend(found);
        let mut found = list;
        self.scratch.shrink(set_bytes);
        found.sort_unstable();
        done[j] = true;
        let mut ok = true;
        for t in found {
            p.tick()?;
            let mut nb = b.to_vec();
            if unify(&patterns[j], t, &mut nb) && !self.join(p, pivot, done, &nb, w)? {
                ok = false;
                break;
            }
        }
        done[j] = false;
        // the triples this level found are freed, and what deeper levels added to the
        // change stays charged
        if ok {
            self.scratch.shrink(level);
        }
        Ok(ok)
    }
}

/// Whether the merge of `graphs` at snapshot `w` holds `t`.
fn in_merge(p: &Pass, w: Which, graphs: &[Id], t: [Id; 3]) -> Result<bool> {
    for &g in graphs {
        let mut found = false;
        p.scan(
            w,
            Some(t[0]),
            Some(t[1]),
            Some(t[2]),
            GraphSel::Exact(g),
            &mut |_| {
                found = true;
                Ok(false)
            },
        )?;
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Bind the variables of `tp` to `t`, or `false` when they do not match.
fn unify(tp: &[At; 3], t: [Id; 3], b: &mut [Option<Id>]) -> bool {
    for k in 0..3 {
        match tp[k] {
            At::Id(id) => {
                if id != t[k] {
                    return false;
                }
            }
            At::Var(v) => match b[v] {
                Some(x) if x != t[k] => return false,
                Some(_) => {}
                None => b[v] = Some(t[k]),
            },
        }
    }
    true
}
