//! Basic graph patterns: joins of triple patterns, maintained without state.
//!
//! The change of `P1 ⋈ … ⋈ Pn` is the sum over `i` of `P1..P(i−1)` at the new snapshot,
//! joined with the change of `Pi`, joined with `P(i+1)..Pn` at the old snapshot. Each
//! term starts from the changed quads that match `Pi` and probes the other patterns
//! through the store's permutations, choosing the smallest estimated range first.
//!
//! Blank nodes of the patterns and the inner variables of rewritten paths are hidden
//! slots: they join like variables and are projected away, so a solution's weight
//! counts its ways of matching.

use super::super::budget::ScratchLease;
use super::super::pass::{GraphSel, Pass, Which};
use super::super::prov::{AChanges, Ann, Provenance};
use super::super::zset::{Changes, Row};
use oxrdf::Term;
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::algebra::GraphPattern;
use spargebra::term::{NamedNodePattern, TermPattern};
use sparkles_budget::sizes::{table_bytes, table_grown};
use sparkles_core::error::Result;
use sparkles_core::id::Id;
use std::sync::Arc;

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

    /// Check whether `q` matches all constant positions of `self` without mutating a binding
    /// vector (fast rejection before allocating lazy traversal scratch).
    fn matches_consts(&self, q: &[Id; 4]) -> bool {
        let ok = |r: R, x: Id| match r {
            R::Never => false,
            R::Id(c) => c == x,
            R::Var(_) => true,
        };
        ok(self.s, q[0])
            && ok(self.p, q[1])
            && ok(self.o, q[2])
            && match self.g {
                RG::Never => false,
                RG::Default | RG::Union => q[3] == Id::DEFAULT_GRAPH,
                RG::Id(g) => q[3] == g,
                RG::Var(_) => q[3] != Id::DEFAULT_GRAPH,
            }
    }

    /// Positions a successful or partially failed bind can change.
    fn unbound(&self, b: &[Id]) -> [Option<usize>; 4] {
        let graph = match self.g {
            RG::Var(i) => R::Var(i),
            _ => R::Never,
        };
        [self.s, self.p, self.o, graph].map(|slot| match slot {
            R::Var(i) if b[i].is_undef() => Some(i),
            _ => None,
        })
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
    /// [`visit_probe`](Self::visit_probe).
    pub(crate) fn resolve(&self, p: &Pass) -> Vec<RPat> {
        self.resolve_with(p, |t| Ok::<_, std::convert::Infallible>(p.constant(t)))
            .unwrap()
    }

    fn resolve_with<E>(
        &self,
        p: &Pass,
        lookup: impl Fn(&Term) -> std::result::Result<Option<Id>, E>,
    ) -> std::result::Result<Vec<RPat>, E> {
        let r = |s: &Slot| match s {
            Slot::Var(v) => Ok(R::Var(*v)),
            Slot::Const(t) => lookup(t).map(|id| id.map_or(R::Never, R::Id)),
        };
        let union = p.new.union_default_graph || p.merged_graphs.is_some();
        let mut out = Vec::with_capacity(self.pats.len());
        for pt in &self.pats {
            out.push(RPat {
                s: r(&pt.s)?,
                p: r(&pt.p)?,
                o: r(&pt.o)?,
                g: match &pt.g {
                    GSlot::Default if union => RG::Union,
                    GSlot::Default => RG::Default,
                    GSlot::Const(t) => lookup(t)?.map_or(RG::Never, RG::Id),
                    GSlot::Var(v) => RG::Var(*v),
                },
            });
        }
        Ok(out)
    }

    /// Freeze the scan bounds before backtracking changes the binding.
    fn bounds(rp: &RPat, b: &[Id]) -> (Option<Id>, Option<Id>, Option<Id>, GraphSel) {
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
        (val(rp.s), val(rp.p), val(rp.o), sel)
    }

    fn estimate(p: &Pass, w: Which, rp: &RPat, b: &[Id]) -> u64 {
        if rp.never() {
            return 0;
        }
        let (s, pr, o, g) = Self::bounds(rp, b);
        p.estimate(w, s, pr, o, g)
    }

    #[allow(clippy::too_many_arguments)]
    fn extend(
        &self,
        p: &Pass,
        rps: &[RPat],
        which: &dyn Fn(usize) -> Which,
        rest: &mut Vec<usize>,
        b: &mut [Id],
        w: i64,
        out: &mut Changes,
        out_lease: &mut ScratchLease,
    ) -> Result<()> {
        Self::walk(
            p,
            rps,
            which,
            rest,
            b,
            &mut Vec::new(),
            false,
            &mut |b, _| {
                p.preadmit_changes_push(out, self.out.len(), out_lease)?;
                let row: Row = self.out.iter().map(|&s| b[s]).collect();
                out.push((row, w));
                Ok(())
            },
        )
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

    /// Stream one source per visible triple. All named scans order graph
    /// last, including across the base/delta merge and block boundaries.
    fn sources(
        p: &Pass,
        w: Which,
        rp: RPat,
        bounds: (Option<Id>, Option<Id>, Option<Id>, GraphSel),
        annotated: bool,
        f: &mut dyn FnMut([Id; 4]) -> Result<()>,
    ) -> Result<()> {
        let (s, pr, o, g) = bounds;
        let g = if matches!(rp.g, RG::Union) {
            p.union_selection()
        } else {
            g
        };
        let mut best: Option<[Id; 4]> = None;
        p.scan(w, s, pr, o, g, &mut |q| {
            if !matches!(rp.g, RG::Union) {
                f(q)?;
                return Ok(true);
            }
            if let Some(old) = best {
                if old[..3] == q[..3] {
                    if annotated
                        && !matches!(p.prov, Provenance::Count)
                        && p.fact_key_of(&q) < p.fact_key_of(&old)
                    {
                        best = Some(q);
                    }
                    return Ok(true);
                }
                f(old)?;
            }
            best = Some(q);
            Ok(true)
        })?;
        if let Some(q) = best {
            f(q)?;
        }
        Ok(())
    }

    /// A pattern writes at most four previously empty slots. Restore all
    /// of them even when a repeated variable fails halfway through a bind.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn walk(
        p: &Pass,
        rps: &[RPat],
        which: &dyn Fn(usize) -> Which,
        rest: &mut Vec<usize>,
        b: &mut [Id],
        trail: &mut Vec<[Id; 4]>,
        annotated: bool,
        emit: &mut dyn FnMut(&[Id], &[[Id; 4]]) -> Result<()>,
    ) -> Result<()> {
        p.tick()?;
        if rest.is_empty() {
            return emit(b, trail);
        }
        let k = if rest.len() == 1 {
            0
        } else {
            (0..rest.len())
                .min_by_key(|&k| {
                    let j = rest[k];
                    (
                        Self::estimate(p, which(j), &rps[j], b),
                        std::cmp::Reverse(rps[j].bound(b)),
                    )
                })
                .unwrap()
        };
        let j = rest.swap_remove(k);
        let rp = rps[j];
        if !rp.never() {
            let bounds = Self::bounds(&rp, b);
            let clear = rp.unbound(b);
            let stream = rest.len() < 8;
            let mut visit = |src: [Id; 4]| {
                let mut q = src;
                if matches!(rp.g, RG::Union) {
                    q[3] = Id::DEFAULT_GRAPH;
                }
                if rp.bind(&q, b) {
                    if annotated {
                        trail.push(src);
                    }
                    Self::walk(p, rps, which, rest, b, trail, annotated, emit)?;
                    if annotated {
                        trail.pop();
                    }
                }
                for i in clear.into_iter().flatten() {
                    b[i] = Id::UNDEF;
                }
                Ok(())
            };
            if stream {
                Self::sources(p, which(j), rp, bounds, annotated, &mut visit)?;
            } else {
                // Limit simultaneously pinned scans for very deep joins.
                let mut lease = p.scratch_lease();
                let mut rows = Vec::new();
                Self::sources(p, which(j), rp, bounds, annotated, &mut |src| {
                    push_buffered(&mut rows, &mut lease, src)
                })?;
                for src in rows {
                    visit(src)?;
                }
            }
        }
        rest.push(j);
        let last = rest.len() - 1;
        rest.swap(k, last);
        Ok(())
    }

    /// [`extend`](Self::extend) that keeps the stored quads each derivation matched, for
    /// its annotation (spec F13 §5). `w` is the derivation's weight and `sign` the sign
    /// of its annotation, which differ when the representative of a triple of the union
    /// default graph changes while the triple stays.
    #[allow(clippy::too_many_arguments)]
    fn extend_a(
        &self,
        p: &Pass,
        rps: &[RPat],
        which: &dyn Fn(usize) -> Which,
        rest: &mut Vec<usize>,
        b: &mut [Id],
        w: i64,
        sign: i64,
        trail: &mut Vec<[Id; 4]>,
        out: &mut AChanges,
        out_ann_bytes: &mut u64,
        out_lease: &mut ScratchLease,
    ) -> Result<()> {
        Self::walk(
            p,
            rps,
            which,
            rest,
            b,
            trail,
            !matches!(p.prov, Provenance::Count),
            &mut |b, trail| {
                let a = p.fact_ann(trail).scaled(sign);
                p.preadmit_achanges_push(out, self.out.len(), out_ann_bytes, a.bytes(), out_lease)?;
                let row: Row = self.out.iter().map(|&s| b[s]).collect();
                out.push((row, w, a));
                Ok(())
            },
        )
    }

    /// [`init`](Self::init) with annotations. The query engine does not report the
    /// quads behind a row, so the patterns are matched here, at the new snapshot.
    pub(super) fn init_annotated(&mut self, p: &mut Pass, schema: &[u32]) -> Result<AChanges> {
        // A BGP has exactly one count per derivation, including duplicate
        // projections. Keep this below DISTINCT and null extension.
        if matches!(p.prov, Provenance::Count) && p.inference.is_none() {
            let mark = p.output_lease_mark();
            let rows = self.init(p, schema)?;
            let _inputs = p.take_output_leases_since(mark);
            return Self::count_rows(p, rows);
        }
        self.init_a(p)
    }

    fn count_rows(p: &mut Pass, rows: Changes) -> Result<AChanges> {
        let mut lease = p.scratch_lease();
        let mut out = AChanges::new();
        let mut bytes = 0;
        for (row, w) in rows {
            p.tick()?;
            let ann = Ann::Count(w);
            p.preadmit_achanges_push(&out, row.len(), &mut bytes, ann.bytes(), &mut lease)?;
            out.push((row, w, ann));
        }
        p.push_output_lease(lease);
        Ok(out)
    }

    /// Match the annotated pattern directly when no projected schema is available.
    pub fn init_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        let rps = self.resolve(p);
        let mut out = AChanges::new();
        let mut out_lease = p.scratch_lease();
        let mut out_ann_bytes = 0u64;
        let mut rest: Vec<usize> = (0..rps.len()).collect();
        let mut b = vec![Id::UNDEF; self.slots];
        self.extend_a(
            p,
            &rps,
            &|_| Which::New,
            &mut rest,
            &mut b,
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
    fn union_seeds(p: &Pass, lease: &mut ScratchLease) -> Result<Vec<Seed>> {
        use sparkles_budget::sizes::{table_bytes_for, vec_grown};
        let mut seen_lease = p.scratch_lease();
        let mut seen: rustc_hash::FxHashSet<[Id; 3]> = Default::default();
        let mut out = Vec::new();
        for q in p.added.iter().chain(p.removed.iter()) {
            p.tick()?;
            if q[3] == Id::DEFAULT_GRAPH {
                continue;
            }
            let t = [q[0], q[1], q[2]];
            if seen.len() == seen.capacity() && !seen.contains(&t) {
                let cap = table_grown(seen.capacity(), seen.len(), 1);
                seen_lease.try_set(
                    (table_bytes_for::<[Id; 3]>(seen.capacity()) + table_bytes_for::<[Id; 3]>(cap))
                        as u64,
                )?;
            }
            if !seen.insert(t) {
                continue;
            }
            let at = [t[0], t[1], t[2], Id::DEFAULT_GRAPH];
            let old = Self::representative(p, Which::Old, t)?;
            let new = Self::representative(p, Which::New, t)?;
            if old == new {
                continue;
            }
            let add = if old.is_some() && new.is_some() { 2 } else { 1 };
            if out.capacity() - out.len() < add {
                let width = std::mem::size_of::<Seed>();
                let cap = vec_grown(out.capacity(), out.len(), add, width);
                lease.try_set(((out.capacity() + cap) * width) as u64)?;
                out.reserve_exact(cap - out.len());
            }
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
        if matches!(p.prov, Provenance::Count) && p.new.union_default_graph && p.inference.is_none()
        {
            // The count changes only with triple presence, never with the
            // identity of a union representative.
            let mark = p.output_lease_mark();
            let rows = self.delta(p)?;
            let _inputs = p.take_output_leases_since(mark);
            return Self::count_rows(p, rows);
        }
        let mut out = AChanges::new();
        if p.added.is_empty() && p.removed.is_empty() {
            return Ok(out);
        }
        let mut out_lease = p.scratch_lease();
        let mut out_ann_bytes = 0u64;
        let rps = self.resolve(p);
        let n = rps.len();
        let mut seed_lease = p.scratch_lease();
        let union_seeds = if rps.iter().any(|r| matches!(r.g, RG::Union)) {
            Self::union_seeds(p, &mut seed_lease)?
        } else {
            Vec::new()
        };
        let mut trail = Vec::with_capacity(n);
        let mut rest = Vec::with_capacity(n);
        let mut b = vec![Id::UNDEF; self.slots];
        for i in 0..n {
            if rps[i].never() {
                continue;
            }
            rest.clear();
            rest.extend((0..n).filter(|&j| j != i));
            let which = |j: usize| if j < i { Which::New } else { Which::Old };
            let union = matches!(rps[i].g, RG::Union);
            let ordinary = p
                .added
                .iter()
                .map(|q| (*q, *q, 1, 1))
                .chain(p.removed.iter().map(|q| (*q, *q, -1, -1)));
            let merged = union_seeds.iter().copied();
            for (q, src, w, s) in ordinary
                .take(if union { 0 } else { usize::MAX })
                .chain(merged.take(if union { usize::MAX } else { 0 }))
            {
                p.tick()?;
                if !rps[i].matches_consts(&q) {
                    continue;
                }
                b.fill(Id::UNDEF);
                if rps[i].bind(&q, &mut b) {
                    trail.clear();
                    trail.push(src);
                    self.extend_a(
                        p,
                        &rps,
                        &which,
                        &mut rest,
                        &mut b,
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
            &mut b,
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
        self.delta_rows(p)
    }

    pub(crate) fn delta_rows(&self, p: &mut Pass) -> Result<Changes> {
        let mut out = Changes::new();
        if p.added.is_empty() && p.removed.is_empty() {
            return Ok(out);
        }
        let mut out_lease = p.scratch_lease();
        // The resolved patterns, join order and bindings overlap all probes.
        let mut workspace = p.scratch_lease();
        let bytes = self
            .pats
            .len()
            .saturating_mul(size_of::<RPat>() + size_of::<usize>())
            .saturating_add(self.slots.saturating_mul(size_of::<Id>()));
        workspace.try_reserve(bytes as u64)?;
        let rps = self.resolve_with(p, |t| {
            let mut lease = p.scratch_lease();
            p.new
                .lookup_term_controlled(t, &mut |bytes| lease.try_set(bytes as u64), &mut || {
                    p.check_control()
                })
        })?;
        let n = rps.len();
        if rps.iter().any(|r| matches!(r.g, RG::Union)) {
            p.union_changes()?;
        }
        let union_changes = p.cached_union_changes();
        let mut rest = Vec::with_capacity(n);
        let mut b = vec![Id::UNDEF; self.slots];
        for i in 0..n {
            if rps[i].never() {
                continue;
            }
            rest.clear();
            rest.extend((0..n).filter(|&j| j != i));
            let which = |j: usize| if j < i { Which::New } else { Which::Old };
            let union = matches!(rps[i].g, RG::Union);
            let ordinary = p
                .added
                .iter()
                .map(|q| (*q, *q, 1, 1))
                .chain(p.removed.iter().map(|q| (*q, *q, -1, -1)));
            let merged = union_changes.iter().map(|(t, w)| {
                let q = [t[0], t[1], t[2], Id::DEFAULT_GRAPH];
                (q, q, *w, *w)
            });
            for (q, _, w, _) in ordinary
                .take(if union { 0 } else { usize::MAX })
                .chain(merged.take(if union { usize::MAX } else { 0 }))
            {
                p.tick()?;
                if !rps[i].matches_consts(&q) {
                    continue;
                }
                b.fill(Id::UNDEF);
                if rps[i].bind(&q, &mut b) {
                    self.extend(
                        p,
                        &rps,
                        &which,
                        &mut rest,
                        &mut b,
                        w,
                        &mut out,
                        &mut out_lease,
                    )?;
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
        let mut out = Changes::new();
        let mut lease = p.scratch_lease();
        self.visit_probe(p, &rps, w, seed, |row| {
            p.preadmit_changes_push(&out, row.len(), &mut lease)?;
            out.push((row.into(), 1));
            Ok(())
        })?;
        Ok((out, lease))
    }

    /// Visit each solution, including repeated projections, with a single
    /// row buffer shared by all matches of this probe.
    pub(super) fn visit_probe(
        &self,
        p: &Pass,
        rps: &[RPat],
        w: Which,
        seed: &[(usize, Id)],
        mut emit: impl FnMut(&[Id]) -> Result<()>,
    ) -> Result<()> {
        let mut scratch = p.scratch_lease();
        scratch.try_reserve((self.out.len() * size_of::<Id>()) as u64)?;
        let mut row = Vec::with_capacity(self.out.len());
        self.walk_probe(p, rps, w, seed, false, &mut |b, _| {
            row.clear();
            row.extend(self.out.iter().map(|&s| b[s]));
            emit(&row)
        })
    }

    /// A witness consumer needs the matching quads without a projected row.
    #[allow(clippy::type_complexity)]
    pub(super) fn walk_probe(
        &self,
        p: &Pass,
        rps: &[RPat],
        w: Which,
        seed: &[(usize, Id)],
        annotated: bool,
        emit: &mut dyn FnMut(&[Id], &[[Id; 4]]) -> Result<()>,
    ) -> Result<()> {
        let mut scratch = p.scratch_lease();
        let quads = if annotated { rps.len() } else { 0 };
        scratch.try_reserve(
            (self.slots * size_of::<Id>()
                + rps.len() * size_of::<usize>()
                + quads * size_of::<[Id; 4]>()) as u64,
        )?;
        let mut b = vec![Id::UNDEF; self.slots];
        for &(pos, v) in seed {
            b[self.out[pos]] = v;
        }
        let mut rest = (0..rps.len()).collect();
        Self::walk(
            p,
            rps,
            &|_| w,
            &mut rest,
            &mut b,
            &mut Vec::with_capacity(quads),
            annotated,
            emit,
        )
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

    /// Build a default-graph [`Bgp`] from a whole-query BGP (projected or unprojected) for
    /// bounded merged-default-graph delta enumeration under materialized inferences.
    /// Returns `None` for non-BGP patterns, triple-term patterns, property-function calls,
    /// or computed GeoSPARQL predicates.
    pub(crate) fn from_entailed_pattern(pattern: &GraphPattern) -> Option<Bgp> {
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
        let mut pats = Vec::with_capacity(patterns.len());
        let mut names: Vec<String> = Vec::new();
        let intern_var = |name: String, names: &mut Vec<String>| -> usize {
            match names.iter().position(|v| *v == name) {
                Some(i) => i,
                None => {
                    names.push(name);
                    names.len() - 1
                }
            }
        };
        for tp in patterns {
            let mut slot = |t: &TermPattern| -> Option<Slot> {
                Some(match t {
                    TermPattern::Variable(v) => {
                        Slot::Var(intern_var(v.as_str().to_string(), &mut names))
                    }
                    // A name no query variable has.
                    TermPattern::BlankNode(b) => {
                        Slot::Var(intern_var(format!(" {}", b.as_str()), &mut names))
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
                    Slot::Var(intern_var(v.as_str().to_string(), &mut names))
                }
            };
            pats.push(Pat {
                s,
                p,
                o,
                g: GSlot::Default,
            });
        }
        let slots = names.len();
        Some(Bgp {
            pats,
            slots,
            out: Vec::new(),
            names,
            source: pattern.clone(),
        })
    }

    /// Bounded delta-join over the merge of the default graph and `inference.default_graph_extra`.
    /// Returns `Ok(None)` when the dataset's inference/visibility precludes enumeration or when
    /// the work/memory budget is reached so the caller falls back to full re-evaluation.
    pub(crate) fn delta_merged_bounded(
        &self,
        p: &mut Pass,
        schema: &[u32],
        kept: usize,
        max_work: u64,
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
        let mut scratch = BoundedScratch {
            work: 0,
            max_work: max_work.max((kept as u64).saturating_mul(16)),
            bytes: 0,
            max_bytes: p.max_memory_bytes,
            lease: p.scratch_lease(),
            over: false,
        };
        let mut graphs = vec![Id::DEFAULT_GRAPH];
        for iri in &inf.default_graph_extra {
            if let Some(g) = p.new.lookup_iri(iri).or_else(|| old.lookup_iri(iri))
                && !graphs.contains(&g)
            {
                graphs.push(g);
            }
        }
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
            if !scratch.grow(MERGED_SET_ENTRY)? {
                return Ok(None);
            }
            seen.insert(t);
            p.tick()?;
            let before = in_merge(p, Which::Old, &graphs, t)?;
            let after = in_merge(p, Which::New, &graphs, t)?;
            if before != after {
                if !scratch.grow(MERGED_CHANGED_ENTRY)? {
                    return Ok(None);
                }
                changed.push((t, if after { 1 } else { -1 }));
            }
            if changed.len() > MAX_MERGED_ENUMERATED.max(kept) {
                return Ok(None);
            }
        }
        drop(seen);
        if changed.is_empty() {
            return Ok(Some((Changes::new(), scratch.lease)));
        }
        let rps = self.resolve(p);
        if rps.iter().any(RPat::never) {
            return Ok(Some((Changes::new(), scratch.lease)));
        }
        let cols: Vec<Option<usize>> = schema
            .iter()
            .map(|&v| self.names.iter().position(|x| *x == p.vars[v as usize]))
            .collect();
        let mut join = BoundedMergedJoin {
            rps: &rps,
            graphs: &graphs,
            cols: &cols,
            out: FxHashMap::default(),
            out_entry: MERGED_OUT_ENTRY.saturating_add(super::super::zset::row_bytes(cols.len())),
            scratch,
        };
        let n = rps.len();
        let b_bytes = (self.slots.saturating_mul(std::mem::size_of::<Id>())) as u64;
        let rest_len = n.saturating_sub(1);
        let rest_bytes = (rest_len.saturating_mul(std::mem::size_of::<usize>())) as u64;
        let mut b: Vec<Id> = Vec::new();
        let mut b_charged = false;
        let mut rest: Vec<usize> = Vec::new();
        let mut rest_charged = false;
        let mut pivot_steps: u64 = 0;
        for (i, rp) in rps.iter().enumerate() {
            p.tick()?;
            let mut rest_ready = false;
            for &(t, w) in &changed {
                pivot_steps = pivot_steps.wrapping_add(1);
                if pivot_steps.is_multiple_of(1024) {
                    p.check_control()?;
                }
                if !join.scratch.step() {
                    return Ok(None);
                }
                let q = [t[0], t[1], t[2], Id::DEFAULT_GRAPH];
                if !rp.matches_consts(&q) {
                    continue;
                }
                if !b_charged && b_bytes > 0 {
                    if !join.scratch.charge(b_bytes)? {
                        return Ok(None);
                    }
                    b.reserve_exact(self.slots);
                    b.resize(self.slots, Id::UNDEF);
                    b_charged = true;
                } else {
                    b.fill(Id::UNDEF);
                }
                if !rp.bind(&q, &mut b) {
                    continue;
                }
                if !rest_ready {
                    if !rest_charged && rest_bytes > 0 {
                        if !join.scratch.charge(rest_bytes)? {
                            return Ok(None);
                        }
                        rest.reserve_exact(rest_len);
                        rest_charged = true;
                    }
                    rest.clear();
                    rest.extend((0..n).filter(|&j| j != i));
                    rest_ready = true;
                }
                if !join.extend(p, i, &mut rest, &mut b, w)? {
                    return Ok(None);
                }
            }
        }
        drop(rest);
        if rest_charged {
            join.scratch.shrink(rest_bytes);
        }
        drop(b);
        if b_charged {
            join.scratch.shrink(b_bytes);
        }
        let BoundedMergedJoin { out, scratch, .. } = join;
        Ok(Some((
            out.into_iter().filter(|(_, w)| *w != 0).collect(),
            scratch.lease,
        )))
    }
}

/// The most changed triples a bounded merged-graph pass joins before falling back to
/// full evaluation, unless the node keeps more rows than that.
const MAX_MERGED_ENUMERATED: usize = 4096;
/// The charge of an entry of a hash set of triples, with the table's control byte and slack.
const MERGED_SET_ENTRY: u64 = 3 * 8 + 8;
/// The charge of a changed triple with its weight.
const MERGED_CHANGED_ENTRY: u64 = 4 * 8;
/// The charge of an entry of the projected change, besides its row.
const MERGED_OUT_ENTRY: u64 = std::mem::size_of::<(Row, i64)>() as u64 + 8;
/// The size of a triple held while extending a bounded merged-graph join.
const MERGED_TRIPLE_BYTES: usize = std::mem::size_of::<[Id; 3]>();

struct BoundedScratch {
    work: u64,
    max_work: u64,
    bytes: u64,
    max_bytes: Option<u64>,
    lease: ScratchLease,
    over: bool,
}

impl BoundedScratch {
    fn grow(&mut self, bytes: u64) -> Result<bool> {
        Ok(self.step() && self.charge(bytes)?)
    }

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

    fn shrink(&mut self, bytes: u64) {
        self.bytes = self.bytes.saturating_sub(bytes);
        self.lease
            .release(self.lease.bytes().saturating_sub(self.bytes));
    }
}

struct BoundedMergedJoin<'a> {
    rps: &'a [RPat],
    graphs: &'a [Id],
    cols: &'a [Option<usize>],
    out: FxHashMap<Row, i64>,
    out_entry: u64,
    scratch: BoundedScratch,
}

impl BoundedMergedJoin<'_> {
    fn extend(
        &mut self,
        p: &mut Pass,
        pivot: usize,
        rest: &mut Vec<usize>,
        b: &mut [Id],
        w: i64,
    ) -> Result<bool> {
        if rest.is_empty() {
            p.tick()?;
            let row: Row = self
                .cols
                .iter()
                .map(|c| c.map_or(Id::UNDEF, |idx| b[idx]))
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
        }
        let (k, _) = rest
            .iter()
            .enumerate()
            .max_by_key(|(_, j)| self.rps[**j].bound(b))
            .expect("rest is not empty");
        let j = rest.swap_remove(k);
        let which = if j < pivot { Which::New } else { Which::Old };
        let rp = self.rps[j];
        let val = |r: R| match r {
            R::Id(c) => Some(c),
            R::Var(s) if !b[s].is_undef() => Some(b[s]),
            _ => None,
        };
        let (s, pr, o) = (val(rp.s), val(rp.p), val(rp.o));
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
                    let bytes = table_bytes(to, MERGED_TRIPLE_BYTES) as u64;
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
                rest.push(j);
                let last = rest.len() - 1;
                rest.swap(k, last);
                return Ok(false);
            }
        }
        // The merged graph has set semantics. Each distinct triple is
        // probed once and the binding is restored even on a partial match.
        let clear = rp.unbound(b);
        let mut ok = true;
        for t in found {
            p.tick()?;
            let q = [t[0], t[1], t[2], Id::DEFAULT_GRAPH];
            if rp.bind(&q, b) {
                ok = self.extend(p, pivot, rest, b, w)?;
            }
            for i in clear.into_iter().flatten() {
                b[i] = Id::UNDEF;
            }
            if !ok {
                break;
            }
        }
        rest.push(j);
        let last = rest.len() - 1;
        rest.swap(k, last);
        self.scratch.shrink(set_bytes);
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

fn push_buffered(rows: &mut Vec<[Id; 4]>, lease: &mut ScratchLease, src: [Id; 4]) -> Result<()> {
    if rows.len() == rows.capacity() {
        let width = size_of::<[Id; 4]>();
        let old = rows.capacity();
        let cap = sparkles_budget::sizes::vec_grown(old, rows.len(), 1, width);
        lease.try_reserve((cap * width) as u64)?;
        rows.reserve_exact(cap - rows.len());
        lease.release((old * width) as u64);
    }
    rows.push(src);
    Ok(())
}

#[test]
fn deep_join_reserves_both_buffers() {
    let budget = crate::budget::ViewBudget::new(Some(383), None);
    let mut lease = budget.scratch_lease();
    let mut rows = Vec::new();
    for _ in 0..4 {
        push_buffered(&mut rows, &mut lease, [Id(1); 4]).unwrap();
    }
    assert!(push_buffered(&mut rows, &mut lease, [Id(1); 4]).is_err());
    assert_eq!(rows.len(), 4);
    assert_eq!(lease.bytes(), 128);
    budget.set_local_limit(Some(384));
    push_buffered(&mut rows, &mut lease, [Id(1); 4]).unwrap();
    assert_eq!(lease.bytes(), 256);
}
