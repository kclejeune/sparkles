//! Basic graph patterns: joins of triple patterns, maintained without state.
//!
//! The change of `P1 ⋈ … ⋈ Pn` is the sum over `i` of `P1..P(i−1)` at the new snapshot,
//! joined with the change of `Pi`, joined with `P(i+1)..Pn` at the old snapshot. Each
//! term starts from the changed quads that match `Pi` and probes the other patterns
//! through the store's permutations, choosing at each step the pattern with the most
//! positions bound. A pattern's matches are never copied.
//!
//! Blank nodes of the patterns and the inner variables of rewritten paths are hidden
//! slots: they join like variables and are projected away, so a solution's weight
//! counts its ways of matching.

use super::super::budget::ScratchLease;
use super::super::pass::{GraphSel, Pass, Which};
use super::super::prov::AChanges;
use super::super::zset::{Changes, Row};
use oxrdf::Term;
use spargebra::algebra::GraphPattern;
use sparkles_core::error::Result;
use sparkles_core::id::Id;

/// A seed of an annotated delta: the quad to bind, the stored quad its annotation
/// names, the weight and the annotation's sign.
type Seed = ([Id; 4], [Id; 4], i64, i64);

/// A position of a pattern.
#[derive(Clone, Debug)]
pub enum Slot {
    Var(usize),
    Const(Term),
}

/// The graph of a pattern.
#[derive(Clone, Debug)]
pub enum GSlot {
    Default,
    Const(Term),
    Var(usize),
}

#[derive(Clone, Debug)]
pub struct Pat {
    pub s: Slot,
    pub p: Slot,
    pub o: Slot,
    pub g: GSlot,
}

#[derive(Clone, Debug)]
pub struct Bgp {
    pub pats: Vec<Pat>,
    /// the number of slots (variables, blank nodes and hidden variables)
    pub slots: usize,
    /// the slot of each schema column
    pub out: Vec<usize>,
    /// the slot names, for EXPLAIN
    pub names: Vec<String>,
    /// the patterns as algebra, which the query engine evaluates to build the node
    pub source: GraphPattern,
}

/// A position resolved at one pass.
#[derive(Clone, Copy, Debug)]
enum R {
    Var(usize),
    Id(Id),
    /// a constant no quad holds
    Never,
}

#[derive(Clone, Copy, Debug)]
enum RG {
    Default,
    Union,
    Id(Id),
    Var(usize),
    Never,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RPat {
    s: R,
    p: R,
    o: R,
    g: RG,
}

impl RPat {
    fn never(&self) -> bool {
        matches!(self.s, R::Never)
            || matches!(self.p, R::Never)
            || matches!(self.o, R::Never)
            || matches!(self.g, RG::Never)
    }

    /// The positions bound under binding `b`.
    fn bound(&self, b: &[Id]) -> usize {
        let v = |r: R| match r {
            R::Id(_) | R::Never => 1,
            R::Var(s) => !b[s].is_undef() as usize,
        };
        let g = match self.g {
            RG::Id(_) => 1,
            RG::Var(s) => !b[s].is_undef() as usize,
            _ => 0,
        };
        // a bound subject or object narrows more than a bound predicate
        v(self.s) * 3 + v(self.o) * 3 + v(self.p) * 2 + g
    }

    /// Bind quad `q` into `b`; `false` when it does not match.
    fn bind(&self, q: &[Id; 4], b: &mut [Id]) -> bool {
        let mut one = |r: R, x: Id| -> bool {
            match r {
                R::Never => false,
                R::Id(c) => c == x,
                R::Var(s) => {
                    if b[s].is_undef() {
                        b[s] = x;
                        true
                    } else {
                        b[s] == x
                    }
                }
            }
        };
        if !(one(self.s, q[0]) && one(self.p, q[1]) && one(self.o, q[2])) {
            return false;
        }
        match self.g {
            RG::Never => false,
            RG::Default | RG::Union => q[3] == Id::DEFAULT_GRAPH,
            RG::Id(g) => q[3] == g,
            RG::Var(s) => {
                if q[3] == Id::DEFAULT_GRAPH {
                    false
                } else if b[s].is_undef() {
                    b[s] = q[3];
                    true
                } else {
                    b[s] == q[3]
                }
            }
        }
    }
}

impl Bgp {
    /// The patterns with their constants resolved at the pass, for
    /// [`probe_with`](Self::probe_with).
    pub(crate) fn resolve(&self, p: &Pass) -> Vec<RPat> {
        let r = |s: &Slot| match s {
            Slot::Var(v) => R::Var(*v),
            Slot::Const(t) => p.constant(t).map_or(R::Never, R::Id),
        };
        let union = p.new.union_default_graph;
        self.pats
            .iter()
            .map(|pt| RPat {
                s: r(&pt.s),
                p: r(&pt.p),
                o: r(&pt.o),
                g: match &pt.g {
                    GSlot::Default if union => RG::Union,
                    GSlot::Default => RG::Default,
                    GSlot::Const(t) => p.constant(t).map_or(RG::Never, RG::Id),
                    GSlot::Var(v) => RG::Var(*v),
                },
            })
            .collect()
    }

    /// Visit the quads of snapshot `w` that match `rp` under binding `b`; in the union
    /// default graph, each triple once with the default graph's id.
    fn scan(
        p: &Pass,
        w: Which,
        rp: &RPat,
        b: &[Id],
        f: &mut dyn FnMut([Id; 4]) -> Result<()>,
    ) -> Result<()> {
        if rp.never() {
            return Ok(());
        }
        let val = |r: R| match r {
            R::Id(c) => Some(c),
            R::Var(s) if !b[s].is_undef() => Some(b[s]),
            _ => None,
        };
        let (s, pr, o) = (val(rp.s), val(rp.p), val(rp.o));
        match rp.g {
            RG::Never => Ok(()),
            RG::Union => {
                let mut seen = rustc_hash::FxHashSet::default();
                p.scan(w, s, pr, o, GraphSel::Named, &mut |q| {
                    if seen.insert([q[0], q[1], q[2]]) {
                        f([q[0], q[1], q[2], Id::DEFAULT_GRAPH])?;
                    }
                    Ok(true)
                })
            }
            g => {
                let sel = match g {
                    RG::Default => GraphSel::Default,
                    RG::Id(x) => GraphSel::Exact(x),
                    RG::Var(v) if !b[v].is_undef() => GraphSel::Exact(b[v]),
                    _ => GraphSel::Named,
                };
                p.scan(w, s, pr, o, sel, &mut |q| {
                    f(q)?;
                    Ok(true)
                })
            }
        }
    }

    /// The index's estimate of the quads that [`scan`](Self::scan) visits for pattern
    /// `rp` under binding `b`.
    fn estimate(p: &Pass, w: Which, rp: &RPat, b: &[Id]) -> u64 {
        if rp.never() {
            return 0;
        }
        let val = |r: R| match r {
            R::Id(c) => Some(c),
            R::Var(s) if !b[s].is_undef() => Some(b[s]),
            _ => None,
        };
        let sel = match rp.g {
            RG::Default => GraphSel::Default,
            RG::Id(x) => GraphSel::Exact(x),
            RG::Var(v) if !b[v].is_undef() => GraphSel::Exact(b[v]),
            _ => GraphSel::Named,
        };
        p.estimate(w, val(rp.s), val(rp.p), val(rp.o), sel)
    }

    /// Extend binding `b` by the patterns in `rest`, each read at `which(j)`.
    #[allow(clippy::too_many_arguments)]
    fn extend(
        &self,
        p: &mut Pass,
        rps: &[RPat],
        which: &dyn Fn(usize) -> Which,
        rest: &mut Vec<usize>,
        b: &[Id],
        w: i64,
        out: &mut Changes,
        out_lease: &mut ScratchLease,
    ) -> Result<()> {
        p.tick()?;
        if rest.is_empty() {
            p.preadmit_changes_push(out, self.out.len(), out_lease)?;
            let row: Row = self.out.iter().map(|&s| b[s]).collect();
            out.push((row, w));
            return Ok(());
        }
        let (k, _) = rest
            .iter()
            .enumerate()
            .max_by_key(|(_, j)| rps[**j].bound(b))
            .expect("rest is not empty");
        let j = rest.swap_remove(k);
        let mut found_lease = p.scratch_lease();
        let mut found: Vec<Vec<Id>> = Vec::new();
        let row_sz = (b.len() as u64) * 8 + std::mem::size_of::<Vec<Id>>() as u64;
        Self::scan(p, which(j), &rps[j], b, &mut |q| {
            let mut nb = b.to_vec();
            if rps[j].bind(&q, &mut nb) {
                let next_cap = sparkles_budget::sizes::vec_grown(
                    found.capacity(),
                    found.len(),
                    1,
                    std::mem::size_of::<Vec<Id>>(),
                );
                let need = (next_cap as u64) * std::mem::size_of::<Vec<Id>>() as u64
                    + (found.len() as u64 + 1).saturating_mul(row_sz);
                if need > found_lease.bytes() {
                    found_lease.try_set(need)?;
                }
                found.push(nb);
            }
            Ok(())
        })?;
        for nb in found {
            self.extend(p, rps, which, rest, &nb, w, out, out_lease)?;
        }
        drop(found_lease);
        rest.push(j);
        let last = rest.len() - 1;
        rest.swap(k, last);
        Ok(())
    }

    /// The quad that represents triple `t` of the union default graph at snapshot `w`:
    /// of the visible named-graph quads that hold it, the one with the smallest fact key
    /// (spec F13 §5.1). One quad keeps a triple's annotation as small as a quad's, while
    /// its witnesses name a stored quad.
    fn representative(p: &Pass, w: Which, t: [Id; 3]) -> Result<Option<[Id; 4]>> {
        let mut best: Option<(super::super::prov::FactKey, [Id; 4])> = None;
        p.scan(
            w,
            Some(t[0]),
            Some(t[1]),
            Some(t[2]),
            GraphSel::Named,
            &mut |q| {
                let k = p.fact_key_of(&q);
                if best.is_none_or(|(b, _)| k < b) {
                    best = Some((k, q));
                }
                Ok(true)
            },
        )?;
        Ok(best.map(|(_, q)| q))
    }

    /// Visit the matches of `rp` under `b` at snapshot `w`, each with the stored quad
    /// behind it: the quad itself, or for the union default graph its triple's
    /// representative.
    fn scan_sources(
        p: &Pass,
        w: Which,
        rp: &RPat,
        b: &[Id],
        f: &mut dyn FnMut([Id; 4], [Id; 4]),
    ) -> Result<()> {
        if !matches!(rp.g, RG::Union) {
            return Self::scan(p, w, rp, b, &mut |q| {
                f(q, q);
                Ok(())
            });
        }
        let mut found: Vec<[Id; 4]> = Vec::new();
        Self::scan(p, w, rp, b, &mut |q| {
            found.push(q);
            Ok(())
        })?;
        for q in found {
            if let Some(src) = Self::representative(p, w, [q[0], q[1], q[2]])? {
                f(q, src);
            }
        }
        Ok(())
    }

    /// [`extend`](Self::extend) that keeps the stored quads each derivation matched, for
    /// its annotation (spec F13 §5). `w` is the derivation's weight and `sign` the sign
    /// of its annotation, which differ when the representative of a triple of the union
    /// default graph changes while the triple stays.
    #[allow(clippy::too_many_arguments)]
    fn extend_a(
        &self,
        p: &mut Pass,
        rps: &[RPat],
        which: &dyn Fn(usize) -> Which,
        rest: &mut Vec<usize>,
        b: &[Id],
        w: i64,
        sign: i64,
        trail: &mut Vec<[Id; 4]>,
        out: &mut AChanges,
        out_ann_bytes: &mut u64,
        out_lease: &mut ScratchLease,
    ) -> Result<()> {
        p.tick()?;
        if rest.is_empty() {
            let a = p.fact_ann(trail).scaled(sign);
            p.preadmit_achanges_push(out, self.out.len(), out_ann_bytes, a.bytes(), out_lease)?;
            let row: Row = self.out.iter().map(|&s| b[s]).collect();
            out.push((row, w, a));
            return Ok(());
        }
        // the build matches every pattern here rather than through the query engine, so
        // it reads the pattern with the fewest estimated quads next
        let (k, _) = rest
            .iter()
            .enumerate()
            .min_by_key(|(_, j)| {
                let rp = &rps[**j];
                (
                    Self::estimate(p, which(**j), rp, b),
                    std::cmp::Reverse(rp.bound(b)),
                )
            })
            .expect("rest is not empty");
        let j = rest.swap_remove(k);
        let mut found_lease = p.scratch_lease();
        let mut found: Vec<(Vec<Id>, [Id; 4])> = Vec::new();
        let mut scan_err: Option<sparkles_core::error::Error> = None;
        let row_sz = (b.len() as u64) * 8 + std::mem::size_of::<(Vec<Id>, [Id; 4])>() as u64;
        Self::scan_sources(p, which(j), &rps[j], b, &mut |q, src| {
            if scan_err.is_some() {
                return;
            }
            let mut nb = b.to_vec();
            if rps[j].bind(&q, &mut nb) {
                let next_cap = sparkles_budget::sizes::vec_grown(
                    found.capacity(),
                    found.len(),
                    1,
                    std::mem::size_of::<(Vec<Id>, [Id; 4])>(),
                );
                let need = (next_cap as u64) * std::mem::size_of::<(Vec<Id>, [Id; 4])>() as u64
                    + (found.len() as u64 + 1).saturating_mul(row_sz);
                if need > found_lease.bytes()
                    && let Err(e) = found_lease.try_set(need)
                {
                    scan_err = Some(e);
                    return;
                }
                found.push((nb, src));
            }
        })?;
        if let Some(e) = scan_err {
            return Err(e);
        }
        for (nb, src) in found {
            trail.push(src);
            self.extend_a(
                p,
                rps,
                which,
                rest,
                &nb,
                w,
                sign,
                trail,
                out,
                out_ann_bytes,
                out_lease,
            )?;
            trail.pop();
        }
        drop(found_lease);
        rest.push(j);
        let last = rest.len() - 1;
        rest.swap(k, last);
        Ok(())
    }

    /// [`init`](Self::init) with annotations. The query engine does not report the
    /// quads behind a row, so the patterns are matched here, at the new snapshot.
    pub fn init_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        let rps = self.resolve(p);
        let mut out = AChanges::new();
        let mut out_lease = p.scratch_lease();
        let mut out_ann_bytes = 0u64;
        let mut rest: Vec<usize> = (0..rps.len()).collect();
        let b = vec![Id::UNDEF; self.slots];
        self.extend_a(
            p,
            &rps,
            &|_| Which::New,
            &mut rest,
            &b,
            1,
            1,
            &mut Vec::new(),
            &mut out,
            &mut out_ann_bytes,
            &mut out_lease,
        )?;
        p.push_output_lease(out_lease);
        Ok(out)
    }

    /// The changes of the union default graph's representatives: for each triple whose
    /// named-graph quads changed, the triple with the representative it loses or gains,
    /// the weight of its change of presence and the sign of the annotation's change.
    fn union_seeds(p: &Pass) -> Result<Vec<Seed>> {
        let mut seen: rustc_hash::FxHashSet<[Id; 3]> = Default::default();
        let mut out = Vec::new();
        for q in p.added.iter().chain(p.removed.iter()) {
            if q[3] == Id::DEFAULT_GRAPH {
                continue;
            }
            let t = [q[0], q[1], q[2]];
            if !seen.insert(t) {
                continue;
            }
            let at = [t[0], t[1], t[2], Id::DEFAULT_GRAPH];
            let old = Self::representative(p, Which::Old, t)?;
            let new = Self::representative(p, Which::New, t)?;
            match (old, new) {
                (None, Some(r)) => out.push((at, r, 1, 1)),
                (Some(r), None) => out.push((at, r, -1, -1)),
                (Some(a), Some(b)) if a != b => {
                    out.push((at, a, 0, -1));
                    out.push((at, b, 0, 1));
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// [`delta`](Self::delta) with annotations: each derivation's annotation names the
    /// changed quad and the quads it joined. A pattern over the union default graph is
    /// seeded by the changes of its triples' representatives.
    pub fn delta_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        let mut out = AChanges::new();
        if p.added.is_empty() && p.removed.is_empty() {
            return Ok(out);
        }
        let mut out_lease = p.scratch_lease();
        let mut out_ann_bytes = 0u64;
        let rps = self.resolve(p);
        let n = rps.len();
        let union_seeds = if rps.iter().any(|r| matches!(r.g, RG::Union)) {
            Self::union_seeds(p)?
        } else {
            Vec::new()
        };
        let mut trail = Vec::with_capacity(n);
        for i in 0..n {
            if rps[i].never() {
                continue;
            }
            let seeds: Vec<Seed> = if matches!(rps[i].g, RG::Union) {
                union_seeds.clone()
            } else {
                p.added
                    .iter()
                    .map(|q| (*q, *q, 1, 1))
                    .chain(p.removed.iter().map(|q| (*q, *q, -1, -1)))
                    .collect()
            };
            let mut rest: Vec<usize> = (0..n).filter(|&j| j != i).collect();
            let which = |j: usize| if j < i { Which::New } else { Which::Old };
            for (q, src, w, s) in seeds {
                let mut b = vec![Id::UNDEF; self.slots];
                if rps[i].bind(&q, &mut b) {
                    trail.clear();
                    trail.push(src);
                    self.extend_a(
                        p,
                        &rps,
                        &which,
                        &mut rest,
                        &b,
                        w,
                        s,
                        &mut trail,
                        &mut out,
                        &mut out_ann_bytes,
                        &mut out_lease,
                    )?;
                }
            }
        }
        p.push_output_lease(out_lease);
        Ok(out)
    }

    /// [`probe`](Self::probe) with annotations.
    pub fn probe_a(&self, p: &mut Pass, w: Which, seed: &[(usize, Id)]) -> Result<AChanges> {
        let (out, lease) = self.probe_a_charged(p, w, seed)?;
        drop(lease);
        Ok(out)
    }

    /// Like [`probe_a`](Self::probe_a), keeping the probe's [`ScratchLease`] alive until
    /// the caller consumes and drops the returned annotated rows.
    pub(crate) fn probe_a_charged(
        &self,
        p: &mut Pass,
        w: Which,
        seed: &[(usize, Id)],
    ) -> Result<(AChanges, super::super::budget::ScratchLease)> {
        let rps = self.resolve(p);
        let mut b = vec![Id::UNDEF; self.slots];
        for &(pos, v) in seed {
            b[self.out[pos]] = v;
        }
        let mut out = AChanges::new();
        let mut out_lease = p.scratch_lease();
        let mut out_ann_bytes = 0u64;
        let mut rest: Vec<usize> = (0..rps.len()).collect();
        self.extend_a(
            p,
            &rps,
            &|_| w,
            &mut rest,
            &b,
            1,
            1,
            &mut Vec::new(),
            &mut out,
            &mut out_ann_bytes,
            &mut out_lease,
        )?;
        Ok((out, out_lease))
    }

    /// The stored quads of snapshot `w` that some pattern matches with its constants,
    /// each visited once per pattern; for resolving fact keys. A pattern over the union
    /// default graph visits the named-graph quads that hold its triples. `f` returns
    /// `false` to stop the visit, which ends at the first error too.
    pub fn visit(
        &self,
        p: &Pass,
        w: Which,
        f: &mut dyn FnMut([Id; 4]) -> Result<bool>,
    ) -> Result<()> {
        let rps = self.resolve(p);
        for rp in &rps {
            if rp.never() {
                continue;
            }
            let c = |r: R| match r {
                R::Id(c) => Some(c),
                _ => None,
            };
            let sel = match rp.g {
                RG::Never => continue,
                RG::Default => GraphSel::Default,
                RG::Union | RG::Var(_) => GraphSel::Named,
                RG::Id(g) => GraphSel::Exact(g),
            };
            let mut go = true;
            p.scan(w, c(rp.s), c(rp.p), c(rp.o), sel, &mut |q| {
                go = f(q)?;
                Ok(go)
            })?;
            if !go {
                break;
            }
        }
        Ok(())
    }

    pub fn init(&mut self, p: &mut Pass, schema: &[u32]) -> Result<Changes> {
        p.evaluate(&self.source, schema, None)
    }

    pub fn delta(&mut self, p: &mut Pass) -> Result<Changes> {
        let mut out = Changes::new();
        if p.added.is_empty() && p.removed.is_empty() {
            return Ok(out);
        }
        let mut out_lease = p.scratch_lease();
        let rps = self.resolve(p);
        let n = rps.len();
        let union_changes: Vec<([Id; 3], i64)> = if rps.iter().any(|r| matches!(r.g, RG::Union)) {
            p.union_changes()?.to_vec()
        } else {
            Vec::new()
        };
        for i in 0..n {
            if rps[i].never() {
                continue;
            }
            let seeds: Vec<([Id; 4], i64)> = if matches!(rps[i].g, RG::Union) {
                union_changes
                    .iter()
                    .map(|(t, w)| ([t[0], t[1], t[2], Id::DEFAULT_GRAPH], *w))
                    .collect()
            } else {
                p.added
                    .iter()
                    .map(|q| (*q, 1))
                    .chain(p.removed.iter().map(|q| (*q, -1)))
                    .collect()
            };
            let mut rest: Vec<usize> = (0..n).filter(|&j| j != i).collect();
            let which = |j: usize| if j < i { Which::New } else { Which::Old };
            for (q, w) in seeds {
                let mut b = vec![Id::UNDEF; self.slots];
                if rps[i].bind(&q, &mut b) {
                    self.extend(p, &rps, &which, &mut rest, &b, w, &mut out, &mut out_lease)?;
                }
            }
        }
        p.push_output_lease(out_lease);
        Ok(out)
    }

    /// The node's rows at snapshot `w` that agree with `seed` (schema positions and
    /// their values).
    pub fn probe(&self, p: &mut Pass, w: Which, seed: &[(usize, Id)]) -> Result<Changes> {
        let (out, lease) = self.probe_charged(p, w, seed)?;
        drop(lease);
        Ok(out)
    }

    /// Like [`probe`](Self::probe), keeping the probe's [`ScratchLease`] alive until
    /// the caller consumes and drops the returned rows.
    pub(crate) fn probe_charged(
        &self,
        p: &mut Pass,
        w: Which,
        seed: &[(usize, Id)],
    ) -> Result<(Changes, super::super::budget::ScratchLease)> {
        let rps = self.resolve(p);
        self.probe_with_charged(p, &rps, w, seed)
    }

    /// [`probe`](Self::probe) with the patterns that [`resolve`](Self::resolve) gave
    /// at this pass, for a caller that probes many times.
    pub(crate) fn probe_with_charged(
        &self,
        p: &mut Pass,
        rps: &[RPat],
        w: Which,
        seed: &[(usize, Id)],
    ) -> Result<(Changes, super::super::budget::ScratchLease)> {
        let mut b = vec![Id::UNDEF; self.slots];
        for &(pos, v) in seed {
            b[self.out[pos]] = v;
        }
        let mut out = Changes::new();
        let mut out_lease = p.scratch_lease();
        let mut rest: Vec<usize> = (0..rps.len()).collect();
        self.extend(p, rps, &|_| w, &mut rest, &b, 1, &mut out, &mut out_lease)?;
        Ok((out, out_lease))
    }

    pub fn describe(&self) -> String {
        let slot = |s: &Slot| match s {
            Slot::Var(v) => self.names[*v].clone(),
            Slot::Const(t) => t.to_string(),
        };
        self.pats
            .iter()
            .map(|pt| {
                let t = format!("{} {} {}", slot(&pt.s), slot(&pt.p), slot(&pt.o));
                match &pt.g {
                    GSlot::Default => t,
                    GSlot::Const(g) => format!("GRAPH {g} {{ {t} }}"),
                    GSlot::Var(v) => format!("GRAPH {} {{ {t} }}", self.names[*v]),
                }
            })
            .collect::<Vec<_>>()
            .join(" . ")
    }
}
