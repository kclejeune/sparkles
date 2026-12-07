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
//! access, a store whose default graph is the union of its graphs, a rewritten store
//! and a change of more triples than the node keeps rows evaluate the query again.

use super::super::footprint::{Footprint, Resolved};
use super::super::pass::{GraphSel, Pass, Which};
use super::super::persist::{Reader, Writer};
use super::super::prov::{AChanges, Ann};
use super::super::zset::{Changes, Row, ZSet};
use oxrdf::Term;
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::algebra::{GraphPattern, QueryDataset};
use spargebra::term::{NamedNodePattern, TermPattern};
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

    pub fn delta(&mut self, p: &mut Pass, schema: &[u32]) -> Result<Changes> {
        if p.full
            && self.dataset.is_none()
            && let Some(e) = &self.entailed
            && let Some(d) = e.delta(p, schema, self.prev.len())?
        {
            return self.apply(p, schema, d);
        }
        if !p.full {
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
}

/// A position resolved at a pass.
#[derive(Clone, Copy, Debug)]
enum At {
    Var(usize),
    Id(Id),
}

impl Entailed {
    /// The pattern of a whole query that is a basic graph pattern, projected or not.
    fn of(pattern: &GraphPattern) -> Option<Entailed> {
        let patterns = match pattern {
            GraphPattern::Bgp { patterns } => patterns,
            GraphPattern::Project { inner, .. } => match inner.as_ref() {
                GraphPattern::Bgp { patterns } => patterns,
                _ => return None,
            },
            _ => return None,
        };
        let mut e = Entailed {
            patterns: Vec::with_capacity(patterns.len()),
            vars: Vec::new(),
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
                NamedNodePattern::NamedNode(n) => Slot::Const(Term::NamedNode(n.clone())),
                NamedNodePattern::Variable(v) => {
                    Slot::Var(var(v.as_str().to_string(), &mut e.vars))
                }
            };
            e.patterns.push([s, p, o]);
        }
        Some(e)
    }

    /// The change of the pattern's solutions over the schema `schema` in this pass, or
    /// `None` when the pass must evaluate the pattern again: the dataset's default graph
    /// is not the merge of stored graphs, the pass cannot compare the snapshots, or the
    /// change is large.
    fn delta(&self, p: &mut Pass, schema: &[u32], kept: usize) -> Result<Option<Changes>> {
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
        let quads: Vec<[Id; 4]> = p.added.iter().chain(p.removed.iter()).copied().collect();
        for q in quads {
            if !graphs.contains(&q[3]) {
                continue;
            }
            let t = [q[0], q[1], q[2]];
            if !seen.insert(t) {
                continue;
            }
            p.tick()?;
            let before = in_merge(p, Which::Old, &graphs, t)?;
            let after = in_merge(p, Which::New, &graphs, t)?;
            if before != after {
                changed.push((t, if after { 1 } else { -1 }));
            }
            if changed.len() > MAX_ENUMERATED.max(kept) {
                return Ok(None);
            }
        }
        if changed.is_empty() {
            return Ok(Some(Changes::new()));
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
                        None => return Ok(Some(Changes::new())),
                    },
                };
            }
            patterns.push(r);
        }
        // each changed triple at each pattern, joined with the merge after the change
        // before it and before the change after it
        let mut full: FxHashMap<Box<[Id]>, i64> = FxHashMap::default();
        let n = self.vars.len();
        for i in 0..patterns.len() {
            for &(t, w) in &changed {
                let mut b = vec![None; n];
                if !unify(&patterns[i], t, &mut b) {
                    continue;
                }
                let mut done = vec![false; patterns.len()];
                done[i] = true;
                join(p, &patterns, &graphs, i, &mut done, &b, w, &mut full)?;
            }
        }
        // the solutions over the schema
        let cols: Vec<Option<usize>> = schema
            .iter()
            .map(|&v| self.vars.iter().position(|x| *x == p.vars[v as usize]))
            .collect();
        let mut out: FxHashMap<Row, i64> = FxHashMap::default();
        for (m, w) in full {
            if w == 0 {
                continue;
            }
            p.tick()?;
            let row: Row = cols.iter().map(|c| c.map_or(Id::UNDEF, |c| m[c])).collect();
            *out.entry(row).or_default() += w;
        }
        Ok(Some(out.into_iter().filter(|(_, w)| *w != 0).collect()))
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

/// Extend the solution `b` with the patterns not `done`, the most bound first: those
/// before `pivot` over the merge after the change, those after it over the merge before.
#[allow(clippy::too_many_arguments)]
fn join(
    p: &mut Pass,
    patterns: &[[At; 3]],
    graphs: &[Id],
    pivot: usize,
    done: &mut [bool],
    b: &[Option<Id>],
    w: i64,
    out: &mut FxHashMap<Box<[Id]>, i64>,
) -> Result<()> {
    let bound = |a: &At, b: &[Option<Id>]| match a {
        At::Id(id) => Some(*id),
        At::Var(v) => b[*v],
    };
    let next = (0..patterns.len())
        .filter(|&j| !done[j])
        .max_by_key(|&j| patterns[j].iter().filter(|a| bound(a, b).is_some()).count());
    let Some(j) = next else {
        p.tick()?;
        let m: Box<[Id]> = b.iter().map(|x| x.unwrap_or(Id::UNDEF)).collect();
        *out.entry(m).or_default() += w;
        return Ok(());
    };
    let which = if j < pivot { Which::New } else { Which::Old };
    let [s, pr, o] = patterns[j].map(|a| bound(&a, b));
    // the triples of the merge, each once
    let mut found: FxHashSet<[Id; 3]> = FxHashSet::default();
    for &g in graphs {
        p.scan(which, s, pr, o, GraphSel::Exact(g), &mut |q| {
            found.insert([q[0], q[1], q[2]]);
            Ok(true)
        })?;
    }
    let mut found: Vec<[Id; 3]> = found.into_iter().collect();
    found.sort_unstable();
    done[j] = true;
    for t in found {
        p.tick()?;
        let mut nb = b.to_vec();
        if unify(&patterns[j], t, &mut nb) {
            join(p, patterns, graphs, pivot, done, &nb, w, out)?;
        }
    }
    done[j] = false;
    Ok(())
}
