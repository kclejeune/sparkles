//! One maintenance pass: the snapshots before and after the changes, the changes
//! themselves, and what the operators read through them (spec F13 §3.2, §3.3).
//!
//! The pass reads two snapshots. `new` is the store's snapshot at the commit the pass
//! reaches. `old` is the same snapshot with the pass's changes undone
//! ([`Snapshot::before_changes`]), which costs a few tree insertions per changed quad and
//! never materializes a past state. Operators probe the store's permutations at either
//! snapshot instead of keeping copies of their inputs.
//!
//! The changes are filtered by the circuit's access view before the pass sees them, and
//! every scan applies the same filter, so a circuit reads what a query of its principal
//! reads. Protections that depend on the data never reach a pass: such a circuit is one
//! `recompute` node over its masked snapshot.

use super::budget::{BudgetHandle, ScratchLease};
use super::prov::{self, AChanges, Ann, AnnMap};
use super::terms::Terms;
use super::zset::{Changes, Row, row_bytes};
use oxrdf::{Term, Variable};
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::Query;
use spargebra::algebra::{Expression, GraphPattern};
use sparkles_core::access::GraphAccess;
use sparkles_core::error::{Error, Result};
use sparkles_core::id::{self, Id, Tag};
use sparkles_core::index::Perm;
use sparkles_core::sparql::ctx::Ctx;
use sparkles_core::sparql::expr;
use sparkles_core::sparql::pool::QueryPool;
use sparkles_core::sparql::table::{Table, VarId};
use sparkles_core::sparql::value::Value;
use sparkles_core::store::{Chunk, Snapshot};
use sparkles_core::task::Control;
use std::cell::RefCell;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// An estimate's snapshot (`true`: the new one), permutation and key prefix.
type EstimateKey = (bool, Perm, Prefix);

/// Estimates are optional hints. The pass never inserts more than this
/// many distinct prefixes, even without a configured memory ceiling.
const MAX_ESTIMATES: usize = 4096;

#[derive(Default)]
struct Estimates {
    map: hashbrown::HashMap<EstimateKey, u64, rustc_hash::FxBuildHasher>,
    lease: Option<ScratchLease>,
}

impl Estimates {
    fn remember(&mut self, p: &Pass, key: EstimateKey, n: u64) {
        if self.map.len() == MAX_ESTIMATES {
            return;
        }
        if self.map.len() == self.map.capacity() {
            // The cache never deletes entries. The reported capacity
            // therefore identifies its current physical table exactly.
            let lease = self.lease.get_or_insert_with(|| p.scratch_lease());
            let old = lease.bytes();
            let next = sparkles_budget::sizes::table_capacity(self.map.len() + 1);
            let bytes = sparkles_budget::sizes::table_bytes_for::<(EstimateKey, u64)>(next) as u64;
            if lease.try_reserve(bytes).is_err() {
                return;
            }
            if self.map.try_reserve(1).is_err() {
                lease.release(bytes);
                return;
            }
            debug_assert_eq!(self.map.allocation_size() as u64, bytes);
            lease.release(old);
        }
        self.map.insert(key, n);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Prefix([u64; 3], usize);

impl Prefix {
    fn new<const N: usize>(ids: [u64; N]) -> Self {
        let mut values = [0; 3];
        values[..N].copy_from_slice(&ids);
        Self(values, N)
    }
    fn ids(&self) -> &[u64] {
        &self.0[..self.1]
    }
}

/// Which snapshot a probe reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    New,
    Old,
}

/// The graph a scan matches.
#[derive(Clone, Copy, Debug)]
pub enum GraphSel {
    /// exactly this graph
    Exact(Id),
    /// the default graph (not the union: callers handle that)
    Default,
    /// any named graph
    Named,
}

/// What a circuit's principal may read, checked quad by quad.
pub struct Vis {
    access: Option<Arc<GraphAccess>>,
    graphs: RefCell<FxHashMap<Id, bool>>,
    preds: RefCell<FxHashMap<(Id, Id), bool>>,
}

impl Vis {
    /// The view of `access`, bound to `snap` (`None`: everything).
    pub fn new(access: Option<&Arc<GraphAccess>>, snap: &Arc<Snapshot>) -> Vis {
        let access = access
            .filter(|a| !a.reads_everything())
            .map(|a| a.bound(snap));
        Vis {
            access,
            graphs: Default::default(),
            preds: Default::default(),
        }
    }

    pub fn everything(&self) -> bool {
        self.access.is_none()
    }

    pub fn visible(&self, snap: &Snapshot, q: &[Id; 4]) -> bool {
        let Some(a) = &self.access else {
            return true;
        };
        let g_ok = *self
            .graphs
            .borrow_mut()
            .entry(q[3])
            .or_insert_with(|| a.readable_id(snap, q[3]));
        if !g_ok {
            return false;
        }
        // protections that depend on the data make the whole query one `recompute`
        // node, which reads the masked snapshot: the delta is not filtered by them
        let Some(t) = a
            .triples
            .as_ref()
            .filter(|t| t.hides() && t.state_independent())
        else {
            return true;
        };
        *self
            .preds
            .borrow_mut()
            .entry((q[1], q[3]))
            .or_insert_with(|| {
                let Some(Term::NamedNode(p)) = snap.term(q[1]) else {
                    return true;
                };
                let g = sparkles_core::access::graph_term(snap, q[3]);
                !t.hides_quad(p.as_str(), g.as_ref())
            })
    }
}

/// Counters of one pass.
#[derive(Clone, Copy, Debug, Default)]
pub struct PassStats {
    /// time spent evaluating `recompute` nodes
    pub recompute: Duration,
    /// `recompute` nodes evaluated
    pub recomputes: u64,
}

#[derive(Clone, Copy)]
pub(super) struct BuildChecks<'a> {
    pub check: &'a dyn Fn() -> Result<()>,
    pub cancellation: &'a sparkles_core::task::Cancellation,
}

pub struct Pass<'a> {
    pub new: Arc<Snapshot>,
    /// `new` before the changes (absent when the pass builds from scratch)
    pub old: Option<Arc<Snapshot>>,
    /// the changes the principal can see
    pub added: &'a [[Id; 4]],
    pub removed: &'a [[Id; 4]],
    pub terms: &'a mut Terms,
    pub vis: &'a Vis,
    pub access: Option<Arc<GraphAccess>>,
    pub(super) control: &'a Control,
    pub(super) build_checks: Option<BuildChecks<'a>>,
    /// the circuit's variable names
    pub vars: &'a [String],
    pub stats: PassStats,
    /// every `recompute` node evaluates (a build or a reset)
    pub full: bool,
    pub(crate) log_paths: bool,
    pub(crate) paths_logged: bool,
    /// the budget of one evaluation's intermediate results
    pub max_memory_bytes: Option<u64>,
    /// hierarchical budget handle for the owning circuit, when attached
    pub(crate) budget: Option<BudgetHandle>,
    /// query pool backing the owning circuit's memory domain, when attached
    pub(crate) pool: Option<Arc<QueryPool>>,
    /// current window scratch bytes reserved on `budget` during this pass
    window_scratch: u64,
    /// scratch leases for intermediate operator outputs carried across boundaries
    output_leases: Vec<ScratchLease>,
    /// the query's base IRI
    pub base: Option<oxiri::Iri<String>>,
    /// the dataset's inference, which evaluations read with
    pub inference: Option<Arc<super::inference::Inference>>,
    pub(crate) merged_graphs: Option<[Id; super::inference::MERGE_LIMIT]>,
    /// how the circuit's aggregates treat errors, the dataset's reading
    pub aggregate_errors: sparkles_core::sparql::AggregateErrors,
    /// the annotation the circuit keeps (spec F13 §5)
    pub prov: super::prov::Provenance,
    /// the keys of quads met so far, when the circuit keeps an annotation
    pub facts: Option<RefCell<&'a mut super::prov::FactCache>>,
    /// the quads scans visited, for tests
    #[cfg(test)]
    pub scanned: std::cell::Cell<u64>,
    /// the estimates read so far, by snapshot (`true`: the new one), permutation and
    /// prefix, since an estimate walks the metadata of every block in its range
    estimates: RefCell<Estimates>,
    /// the estimates computed rather than found, for tests
    #[cfg(test)]
    pub estimated: std::cell::Cell<u64>,
    ctx: Option<Arc<Ctx>>,
    /// Dedicated context for grouping accumulators, backed directly by `self.terms`
    /// during each call so `Tag::Local` ids resolve and intern on demand.
    agg_ctx: Option<Arc<Ctx>>,
    union_changes: Option<Vec<([Id; 3], i64)>>,
    union_lease: Option<ScratchLease>,
    work: std::cell::Cell<u64>,
}

/// Changes from absorbing annotations into an arrangement, with their live charge.
pub(super) struct EffectiveChanges {
    rows: AChanges,
    ann_bytes: u64,
    lease: ScratchLease,
}

impl EffectiveChanges {
    pub(super) fn new(pass: &Pass<'_>) -> Self {
        Self {
            rows: AChanges::new(),
            ann_bytes: 0,
            lease: pass.scratch_lease(),
        }
    }

    pub(super) fn push(
        &mut self,
        pass: &Pass<'_>,
        width: usize,
        state: &mut AnnMap,
        (row, weight, ann): (Row, i64, Ann),
    ) -> Result<()> {
        let bound = ann.effective_bytes(state.get(&row), pass.prov.max_witnesses());
        pass.preadmit_achanges_push(
            &self.rows,
            width,
            &mut self.ann_bytes,
            bound,
            &mut self.lease,
        )?;
        let effective = prov::absorb_row(state, &row, ann, pass.prov);
        let excess = bound - effective.bytes_with_spare_supports();
        self.ann_bytes -= excess;
        self.lease.release(excess);
        self.rows.push((row, weight, effective));
        Ok(())
    }

    pub(super) fn into_parts(self) -> (AChanges, ScratchLease) {
        (self.rows, self.lease)
    }
}

impl<'a> Pass<'a> {
    pub(super) fn check_control(&self) -> Result<()> {
        self.control.check()?;
        if let Some(checks) = self.build_checks {
            (checks.check)()?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        new: Arc<Snapshot>,
        old: Option<Arc<Snapshot>>,
        added: &'a [[Id; 4]],
        removed: &'a [[Id; 4]],
        terms: &'a mut Terms,
        vis: &'a Vis,
        access: Option<Arc<GraphAccess>>,
        control: &'a Control,
        vars: &'a [String],
    ) -> Pass<'a> {
        let full = old.is_none();
        let aggregate_errors = new.aggregate_errors;
        Pass {
            new,
            old,
            added,
            removed,
            terms,
            vis,
            access,
            control,
            build_checks: None,
            vars,
            stats: PassStats::default(),
            full,
            log_paths: false,
            paths_logged: false,
            max_memory_bytes: None,
            budget: None,
            pool: None,
            window_scratch: 0,
            output_leases: Vec::new(),
            base: None,
            inference: None,
            merged_graphs: None,
            aggregate_errors,
            prov: super::prov::Provenance::None,
            facts: None,
            #[cfg(test)]
            scanned: std::cell::Cell::new(0),
            estimates: RefCell::default(),
            #[cfg(test)]
            estimated: std::cell::Cell::new(0),
            ctx: None,
            agg_ctx: None,
            union_changes: None,
            union_lease: None,
            work: Default::default(),
        }
    }

    /// Count one row or unit of work, and check the deadline and the cancel flag every
    /// 1,024 calls. The throttle is in here, so a loop calls this once per row. A call
    /// behind the loop's own interval would check only once per million rows; such a
    /// place calls [`check_control`](Self::check_control) instead.
    pub fn tick(&self) -> Result<()> {
        self.work.set(self.work.get() + 1);
        if self.work.get().is_multiple_of(1024) {
            self.check_control()?;
        }
        Ok(())
    }

    pub(crate) fn budget_handle(&self) -> Option<BudgetHandle> {
        self.budget.clone()
    }

    pub(crate) fn scratch_lease(&self) -> ScratchLease {
        ScratchLease::new(self.budget.clone())
    }

    pub(crate) fn output_lease_mark(&self) -> usize {
        self.output_leases.len()
    }

    pub(crate) fn push_output_lease(&mut self, lease: ScratchLease) {
        if lease.bytes() > 0 {
            self.output_leases.push(lease);
        }
    }

    pub(crate) fn take_output_leases_since(&mut self, mark: usize) -> Vec<ScratchLease> {
        self.output_leases.split_off(mark)
    }

    pub(crate) fn take_output_lease(&mut self) -> ScratchLease {
        let mut total = 0u64;
        for mut l in self.output_leases.drain(..) {
            total = total.saturating_add(l.take_bytes());
        }
        ScratchLease::from_reserved(self.budget.clone(), total)
    }

    /// Pre-admit growth of a [`Changes`] output vector before pushing one row of `width`
    /// ids, covering both the backing `Vec` slots and the boxed row allocations.
    pub(crate) fn preadmit_changes_push(
        &self,
        out: &Changes,
        width: usize,
        lease: &mut ScratchLease,
    ) -> Result<()> {
        let next_cap = sparkles_budget::sizes::vec_grown(
            out.capacity(),
            out.len(),
            1,
            std::mem::size_of::<(Row, i64)>(),
        );
        let vec_bytes = (next_cap as u64) * std::mem::size_of::<(Row, i64)>() as u64;
        let row_payload = (out.len() as u64 + 1).saturating_mul((width as u64) * 8);
        let need = vec_bytes.saturating_add(row_payload);
        if need > lease.bytes() {
            lease.try_set(need)?;
        }
        Ok(())
    }

    /// Pre-admit growth of an [`AChanges`] output vector before pushing one annotated
    /// row of `width` ids and `ann_bytes` annotation bytes.
    pub(crate) fn preadmit_achanges_push(
        &self,
        out: &AChanges,
        width: usize,
        ann_bytes_total: &mut u64,
        next_ann_bytes: u64,
        lease: &mut ScratchLease,
    ) -> Result<()> {
        let next_cap = sparkles_budget::sizes::vec_grown(
            out.capacity(),
            out.len(),
            1,
            std::mem::size_of::<(Row, i64, super::prov::Ann)>(),
        );
        let vec_bytes =
            (next_cap as u64) * std::mem::size_of::<(Row, i64, super::prov::Ann)>() as u64;
        let row_payload = (out.len() as u64 + 1).saturating_mul((width as u64) * 8);
        let next_ann_total = ann_bytes_total.saturating_add(next_ann_bytes);
        let need = vec_bytes
            .saturating_add(row_payload)
            .saturating_add(next_ann_total);
        if need > lease.bytes() {
            lease.try_set(need)?;
        }
        *ann_bytes_total = next_ann_total;
        Ok(())
    }

    pub(crate) fn reserve_pass(&mut self, delta: u64) -> Result<()> {
        if delta == 0 {
            return Ok(());
        }
        if let Some(budget) = &self.budget {
            budget.try_reserve_pass(delta)?;
        }
        Ok(())
    }

    pub(crate) fn release_pass(&mut self, delta: u64) {
        if delta == 0 {
            return;
        }
        if let Some(budget) = &self.budget {
            budget.release_pass(delta);
        }
    }

    pub(crate) fn move_scratch_to_pass(&mut self, lease: &mut ScratchLease, bytes: u64) -> u64 {
        if bytes == 0 {
            return 0;
        }
        if let Some(budget) = &self.budget {
            budget.move_scratch_to_pass(lease, bytes)
        } else {
            let take = bytes.min(lease.bytes());
            lease.release(take);
            take
        }
    }

    /// Reconcile an operator's tracked byte estimate during a pass so growth is
    /// pre-admitted against both the local budget and the parent pool.
    pub(crate) fn sync_op_state(&mut self, tracked: &mut u64, current: u64) -> Result<()> {
        if current > *tracked {
            let delta = current - *tracked;
            self.reserve_pass(delta)?;
            *tracked = current;
        } else if current < *tracked {
            let delta = *tracked - current;
            self.release_pass(delta);
            *tracked = current;
        }
        Ok(())
    }

    /// Admit a window operator's estimated peak memory (`total_used`, which includes its
    /// existing `base_state` bytes already accounted in the circuit's persistent state).
    pub(crate) fn charge_window(&mut self, total_used: u64, base_state: u64) -> Result<()> {
        if let Some(max) = self.max_memory_bytes
            && total_used > max
        {
            return Err(Error::BudgetExceeded(sparkles_core::error::Budget {
                kind: sparkles_core::error::BudgetKind::Memory,
                limit: max,
                requested: total_used,
            }));
        }
        let extra = total_used.saturating_sub(base_state);
        if extra > self.window_scratch {
            let delta = extra - self.window_scratch;
            self.reserve_pass(delta)?;
            self.window_scratch = extra;
        } else if extra < self.window_scratch {
            let delta = self.window_scratch - extra;
            self.release_pass(delta);
            self.window_scratch = extra;
        }
        Ok(())
    }

    /// Transition window scratch bytes into persistent pass-time state accounting after
    /// `Window::kept` has been replaced/updated, releasing only the scratch excess while
    /// keeping the newly retained window state charged for enclosing operators.
    pub(crate) fn commit_window_state(&mut self, next_state: u64, base_state: u64) -> Result<()> {
        let kept_growth = next_state.saturating_sub(base_state);
        let prev_scratch = self.window_scratch;
        self.window_scratch = 0;
        if kept_growth > prev_scratch {
            self.reserve_pass(kept_growth - prev_scratch)?;
        } else if prev_scratch > kept_growth {
            self.release_pass(prev_scratch - kept_growth);
        }
        Ok(())
    }

    pub(crate) fn clear_window_scratch(&mut self) {
        if self.window_scratch > 0 {
            let prev = self.window_scratch;
            self.window_scratch = 0;
            self.release_pass(prev);
        }
    }

    pub fn snap(&self, w: Which) -> &Arc<Snapshot> {
        match w {
            Which::New => &self.new,
            Which::Old => self.old.as_ref().unwrap_or(&self.new),
        }
    }

    /// The key of quad `q` of this pass's id space (spec F13 §5.1).
    pub fn fact_key(&self, q: &[Id; 4]) -> super::prov::FactKey {
        if let Some(k) = self.facts.as_ref().and_then(|f| f.borrow().get(q)) {
            return k;
        }
        let k = self.fact_key_of(q);
        if let Some(f) = self.facts.as_ref() {
            f.borrow_mut().insert(*q, k);
        }
        k
    }

    /// [`fact_key`](Self::fact_key) without the cache.
    pub fn fact_key_of(&self, q: &[Id; 4]) -> super::prov::FactKey {
        let key = |i: Id| self.terms.key(&self.new, i).unwrap_or_default();
        let g = (q[3] != Id::DEFAULT_GRAPH).then(|| key(q[3]));
        super::prov::FactKey::of_keys(&key(q[0]), &key(q[1]), &key(q[2]), g.as_deref())
    }

    /// The annotation of one derivation that matched `quads`.
    pub fn fact_ann(&self, quads: &[[Id; 4]]) -> super::prov::Ann {
        let atoms = match self.prov {
            super::prov::Provenance::Count => Vec::new(),
            _ => quads
                .iter()
                .map(|q| super::prov::Atom::Fact(self.fact_key(q)))
                .collect(),
        };
        super::prov::Ann::derivation(self.prov, atoms)
    }

    /// The annotation of one derivation that holds because operator `node` has no
    /// match for the values `vals` of circuit variables (spec F13 §5.2).
    pub fn absent_ann(&mut self, node: u32, vals: &[(u32, Id)]) -> super::prov::Ann {
        let atoms = match self.prov {
            super::prov::Provenance::Count => Vec::new(),
            _ => {
                let keys: Vec<(&str, Option<Vec<u8>>)> = vals
                    .iter()
                    .map(|&(v, i)| {
                        let k = (!i.is_undef())
                            .then(|| self.terms.key(&self.new, i).unwrap_or_default());
                        (self.vars[v as usize].as_str(), k)
                    })
                    .collect();
                let refs: Vec<(&str, Option<&[u8]>)> =
                    keys.iter().map(|(n, k)| (*n, k.as_deref())).collect();
                vec![super::prov::Atom::Absent(super::prov::Absence::of_keys(
                    node, &refs,
                ))]
            }
        };
        super::prov::Ann::derivation(self.prov, atoms)
    }

    /// The id of a constant at this pass (`None`: no quad holds it).
    pub fn constant(&self, t: &Term) -> Option<Id> {
        self.new.lookup_term(t)
    }

    /// The index's estimate of the quads [`scan`](Self::scan) visits, without decoding
    /// a block. Repeated prefixes reuse the estimate while space permits.
    pub fn estimate(
        &self,
        w: Which,
        s: Option<Id>,
        p: Option<Id>,
        o: Option<Id>,
        g: GraphSel,
    ) -> u64 {
        let (perm, prefix) = scan_prefix(s, p, o, g);
        let key = (matches!(w, Which::New), perm, prefix);
        if let Some(&n) = self.estimates.borrow().map.get(&key) {
            return n;
        }
        #[cfg(test)]
        self.estimated.set(self.estimated.get() + 1);
        let n = self.snap(w).estimate(perm, prefix.ids());
        self.estimates.borrow_mut().remember(self, key, n);
        n
    }

    /// Visit the visible quads of snapshot `w` with the given positions bound, in graph
    /// `g`. The callback returns `false` to stop.
    pub fn scan(
        &self,
        w: Which,
        s: Option<Id>,
        p: Option<Id>,
        o: Option<Id>,
        g: GraphSel,
        f: &mut dyn FnMut([Id; 4]) -> Result<bool>,
    ) -> Result<()> {
        self.scan_with(w, s, p, o, g, |q, hit| if hit { f(q) } else { Ok(true) })
    }

    /// [`scan`](Self::scan), calling `f` with every quad the index examines, with whether
    /// it has the bound positions, is in graph `g` and is visible, so that a caller can
    /// count the rows a scan reads besides those it matches.
    pub fn scan_examined(
        &self,
        w: Which,
        s: Option<Id>,
        p: Option<Id>,
        o: Option<Id>,
        g: GraphSel,
        f: &mut dyn FnMut([Id; 4], bool) -> Result<bool>,
    ) -> Result<()> {
        self.scan_with(w, s, p, o, g, f)
    }

    fn scan_with(
        &self,
        w: Which,
        s: Option<Id>,
        p: Option<Id>,
        o: Option<Id>,
        g: GraphSel,
        mut f: impl FnMut([Id; 4], bool) -> Result<bool>,
    ) -> Result<()> {
        let snap = self.snap(w);
        // A merge needs triple-major order even for an entirely unbound
        // pattern. A GSPO prefix would omit its other graphs.
        let merged = matches!(g, GraphSel::Default) && self.merged_graphs.is_some();
        let (perm, prefix) = scan_prefix(s, p, o, if merged { GraphSel::Named } else { g });
        let mut stop = false;
        let mut each = |q: [Id; 4]| -> Result<bool> {
            self.tick()?;
            #[cfg(test)]
            self.scanned.set(self.scanned.get() + 1);
            if s.is_some_and(|x| x != q[0])
                || p.is_some_and(|x| x != q[1])
                || o.is_some_and(|x| x != q[2])
            {
                return f(q, false);
            }
            let g_ok = match g {
                GraphSel::Exact(x) => q[3] == x,
                GraphSel::Default if merged => self.union_member(q[3]),
                GraphSel::Default => q[3] == Id::DEFAULT_GRAPH,
                GraphSel::Named => q[3] != Id::DEFAULT_GRAPH,
            };
            if !g_ok || !self.vis.visible(&self.new, &q) {
                return f(q, false);
            }
            f(q, true)
        };
        snap.scan_checked(
            perm,
            prefix.ids(),
            || self.tick(),
            |c| {
                match c {
                    Chunk::Block(b, from, to) => {
                        for i in from..to {
                            if !each(perm.to_quad(&b.key(i)))? {
                                stop = true;
                                break;
                            }
                        }
                    }
                    Chunk::Row(k) => {
                        if !each(perm.to_quad(&k))? {
                            stop = true;
                        }
                    }
                }
                Ok(!stop)
            },
        )
    }

    pub(crate) fn union_selection(&self) -> GraphSel {
        if self.merged_graphs.is_some() {
            GraphSel::Default
        } else {
            GraphSel::Named
        }
    }

    fn union_member(&self, graph: Id) -> bool {
        match &self.merged_graphs {
            Some(ids) => graph == Id::DEFAULT_GRAPH || ids.contains(&graph),
            None => graph != Id::DEFAULT_GRAPH,
        }
    }

    /// Whether snapshot `w` holds a visible quad `(s, p, o)` in a named graph: the
    /// triple is in the union default graph.
    pub fn in_union(&self, w: Which, t: [Id; 3]) -> Result<bool> {
        let mut found = false;
        self.scan(
            w,
            Some(t[0]),
            Some(t[1]),
            Some(t[2]),
            self.union_selection(),
            &mut |_| {
                found = true;
                Ok(false)
            },
        )?;
        Ok(found)
    }

    pub(crate) fn cached_union_changes(&self) -> &[([Id; 3], i64)] {
        self.union_changes.as_deref().unwrap_or_default()
    }

    /// The changes of the union default graph: each triple whose presence in some
    /// visible named graph changed, with `+1` or `−1`.
    pub fn union_changes(&mut self) -> Result<&[([Id; 3], i64)]> {
        if self.union_changes.is_none() {
            use sparkles_budget::sizes::{table_bytes_for, table_grown, vec_grown};
            let mut seen_lease = self.scratch_lease();
            let mut out_lease = self.scratch_lease();
            let mut seen: FxHashSet<[Id; 3]> = FxHashSet::default();
            let mut out = Vec::new();
            for q in self.added.iter().chain(self.removed.iter()) {
                self.tick()?;
                if !self.union_member(q[3]) {
                    continue;
                }
                let t = [q[0], q[1], q[2]];
                if seen.len() == seen.capacity() && !seen.contains(&t) {
                    let cap = table_grown(seen.capacity(), seen.len(), 1);
                    seen_lease.try_set(
                        (table_bytes_for::<[Id; 3]>(seen.capacity())
                            + table_bytes_for::<[Id; 3]>(cap)) as u64,
                    )?;
                }
                if !seen.insert(t) {
                    continue;
                }
                let before = self.in_union(Which::Old, t)?;
                let after = self.in_union(Which::New, t)?;
                if before != after {
                    if out.len() == out.capacity() {
                        let cap = vec_grown(out.capacity(), out.len(), 1, 32);
                        out_lease.try_set(((out.capacity() + cap) * 32) as u64)?;
                    }
                    out.push((t, if after { 1 } else { -1 }));
                }
            }
            out_lease.try_set((out.capacity() * 32) as u64)?;
            self.union_lease = Some(out_lease);
            self.union_changes = Some(out);
        }
        Ok(self.union_changes.as_deref().unwrap_or_default())
    }

    /// The context expressions are evaluated in. An `EXISTS` in an expression reads
    /// the snapshot as the circuit's principal reads it, through the same grant binding,
    /// masking and dataset restriction as a one-off query, and keeps the pass's
    /// deadline, cancellation and memory budget.
    fn ctx(&mut self) -> Result<&Ctx> {
        if self.ctx.is_none() {
            let graphs = self.access.as_ref().map(|a| a.bound(&self.new));
            let snap = match &graphs {
                Some(a) => a.masked(&self.new)?,
                None => self.new.clone(),
            };
            let mut c = Ctx::new(snap);
            c.use_cache = false;
            c.aggregate_errors = self.aggregate_errors;
            c.base_iri = self.base.clone();
            c.deadline = self.control.deadline;
            c.cancel = self.control.cancel.flag();
            c.cancellation = self.cancellation();
            if let Some(m) = self
                .budget
                .as_ref()
                .and_then(BudgetHandle::remaining_local)
                .or(self.max_memory_bytes)
            {
                c.mem_limit = m;
            }
            if let Some(budget) = &self.budget
                && let Some((parent, grant)) = budget.child_parent(self.pool.as_ref())?
            {
                c.set_grant(grant);
                c.set_memory_parent(parent)?;
            }
            c.allow_service = false;
            c.forbid_service = true;
            sparkles_core::sparql::restrict_ctx(&mut c, graphs.as_ref())?;
            // Shared, so that an EXISTS pattern pulls only its first solution.
            self.ctx = Some(c.into_shared());
        }
        Ok(self.ctx.as_deref().expect("made above"))
    }

    /// The cancellation sources of the read that builds, or of the pass's control beside
    /// its flag.
    fn cancellation(&self) -> Option<sparkles_core::task::Cancellation> {
        let control = self.control.cancel.sources();
        match self.build_checks {
            Some(checks) => Some(match control {
                Some(own) => checks.cancellation.combine(own),
                None => checks.cancellation.clone(),
            }),
            None => control.cloned(),
        }
    }

    /// Run `f` with a [`Ctx`] backed directly by `self.terms`, so `Tag::Local` ids
    /// resolve and intern on demand without copying historical local keys and while
    /// enforcing the pass's memory budget, deadline, and cancellation flag.
    pub(crate) fn with_agg_ctx<T>(&mut self, f: impl FnOnce(&Ctx) -> Result<T>) -> Result<T> {
        if self.agg_ctx.is_none() {
            let mut c = Ctx::new(self.new.clone());
            c.use_cache = false;
            c.aggregate_errors = self.aggregate_errors;
            c.base_iri = self.base.clone();
            c.deadline = self.control.deadline;
            c.cancel = self.control.cancel.flag();
            c.cancellation = self.cancellation();
            if let Some(m) = self
                .budget
                .as_ref()
                .and_then(BudgetHandle::remaining_local)
                .or(self.max_memory_bytes)
            {
                c.mem_limit = m;
            }
            if let Some(budget) = &self.budget
                && let Some((parent, grant)) = budget.child_parent(self.pool.as_ref())?
            {
                c.set_grant(grant);
                c.set_memory_parent(parent)?;
            }
            c.allow_service = false;
            c.forbid_service = true;
            self.agg_ctx = Some(c.into_shared());
        }
        let ctx = self.agg_ctx.as_ref().expect("made above").clone();
        struct Restore<'a> {
            ctx: Arc<Ctx>,
            terms: &'a mut Terms,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                *self.terms = self.ctx.take_circuit_terms();
            }
        }
        let moved = std::mem::take(self.terms);
        ctx.swap_circuit_terms(moved);
        let guard = Restore {
            ctx: ctx.clone(),
            terms: self.terms,
        };
        let res = f(&ctx);
        drop(guard);
        let val = res?;
        ctx.check()?;
        Ok(val)
    }

    /// Evaluate `e` over rows of `schema` (circuit variables): the id of each value, or
    /// `None` for an error or an unbound result. With `ebv`, the effective boolean
    /// value as `true`/`false` ids.
    pub fn eval(
        &mut self,
        schema: &[u32],
        rows: &[&[Id]],
        e: &Expression,
        ebv: bool,
    ) -> Result<Vec<Option<Id>>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let vars = self.vars;
        let ctx_vars: Vec<VarId> = {
            let ctx = self.ctx()?;
            schema.iter().map(|&v| ctx.var(&vars[v as usize])).collect()
        };
        // the rows as ids of the expression's context
        let mut local: Vec<(Id, Term)> = Vec::new();
        for r in rows {
            for &i in r.iter() {
                if i.tag() == Tag::Local
                    && let Some(t) = self.terms.term(&self.new, i)
                {
                    local.push((i, t));
                }
            }
        }
        let ctx = Arc::clone(self.ctx.as_ref().expect("initialized above"));
        let ctx = ctx.as_ref();
        let to_ctx: FxHashMap<Id, Id> = local
            .into_iter()
            .map(|(i, t)| (i, ctx.intern_term(&t)))
            .collect();
        let mut table = Table::new(ctx_vars);
        for r in rows {
            let row: Vec<Id> = r
                .iter()
                .map(|i| to_ctx.get(i).copied().unwrap_or(*i))
                .collect();
            table.push_row(&row);
        }
        let empty = FxHashMap::default();
        // an EXISTS is evaluated by substitution of the row's bindings, as the planner
        // evaluates one in a one-off query
        let exists = |p: &GraphPattern| {
            let mut names = Vec::new();
            sparkles_core::sparql::plan::collect_pattern_vars(p, &mut names);
            let mut vars: Vec<VarId> = names.iter().map(|n| ctx.var(n)).collect();
            vars.sort_unstable();
            vars.dedup();
            Arc::new(expr::ExistsSpec::new(
                p.clone(),
                sparkles_core::sparql::plan::ActiveGraph::Default,
                vars,
                Vec::new(),
            ))
        };
        let compiled = expr::Compiler {
            ctx,
            subst: &empty,
            exists: &exists,
        }
        .compile(e);
        let map = table.var_map(ctx.nvars());
        enum Out {
            Id(Option<Id>),
            Term(Term),
        }
        let outs_credit = ctx.charge((rows.len() * std::mem::size_of::<Out>()) as u64)?;
        let mut outs: Vec<Out> = Vec::with_capacity(rows.len());
        for i in 0..rows.len() {
            if i.is_multiple_of(1024) {
                ctx.check()?;
            }
            let row = expr::Row {
                table: &table,
                i,
                map: &map,
                dec: None,
                exists: None,
            };
            if ebv {
                let b = match expr::ebv(&compiled, &row, ctx) {
                    Ok(b) => b,
                    Err(_) if ctx.has_memory_failure() => {
                        ctx.check()?;
                        false
                    }
                    Err(_) => false,
                };
                outs.push(Out::Id(Some(Id::from_bool(b))));
                continue;
            }
            let out = match expr::eval(&compiled, &row, ctx) {
                Err(_) => {
                    if ctx.has_memory_failure() {
                        ctx.check()?;
                    }
                    Out::Id(None)
                }
                Ok(expr::Val::Id(i)) | Ok(expr::Val::Dec(i, _)) => {
                    if i.tag() == Tag::Local
                        || (i.tag() == Tag::BNode && i.payload() & Id::LOCAL_BNODE_BIT != 0)
                    {
                        ctx.term_checked_into(i, &outs_credit)?
                            .map_or(Out::Id(None), Out::Term)
                    } else {
                        Out::Id(Some(i))
                    }
                }
                Ok(expr::Val::V(Value::Integer(n))) => match Id::from_i64(i64::from(n)) {
                    Some(i) => Out::Id(Some(i)),
                    None => {
                        outs_credit.add(128)?;
                        Out::Term(Value::Integer(n).to_term())
                    }
                },
                Ok(expr::Val::V(Value::Bool(b))) => Out::Id(Some(Id::from_bool(b))),
                Ok(expr::Val::V(v)) => {
                    outs_credit.add(sparkles_core::sparql::ctx::ValueCache::entry_bytes(&v))?;
                    Out::Term(v.to_term())
                }
            };
            outs.push(out);
        }
        ctx.check()?;
        let snap = self.new.clone();
        let interned: Vec<Option<Id>> = outs
            .into_iter()
            .map(|o| match o {
                Out::Id(x) => x,
                Out::Term(t) => Some(self.terms.intern(&snap, &t)),
            })
            .collect();
        drop(outs_credit);
        Ok(interned)
    }

    /// The value of an id of this circuit's space.
    pub fn value(&self, i: Id) -> Option<Value> {
        match i.tag() {
            Tag::Undef => None,
            Tag::Vocab | Tag::Delta => self.new.key(i).map(|k| Value::from_key(&k)),
            _ if i.is_inline() => id::inline_to_literal(i).map(|l| Value::from_literal(&l)),
            _ => self.terms.term(&self.new, i).map(|t| Value::from_term(&t)),
        }
    }

    /// The id of a computed value.
    pub fn value_id(&mut self, v: &Value) -> Id {
        if let Value::Integer(n) = v
            && let Some(i) = Id::from_i64(i64::from(*n))
        {
            return i;
        }
        if let Value::Bool(b) = v {
            return Id::from_bool(*b);
        }
        let snap = self.new.clone();
        self.terms.intern(&snap, &v.to_term())
    }

    /// The id of a term.
    pub fn intern(&mut self, t: &Term) -> Id {
        let snap = self.new.clone();
        self.terms.intern(&snap, t)
    }

    /// Evaluate `pattern` with the query engine at the new snapshot, as the circuit's
    /// principal and with the dataset's inference: its solutions over the variables
    /// `vars`, as rows of this circuit's id space with their multiplicities.
    pub fn evaluate(
        &mut self,
        pattern: &GraphPattern,
        vars: &[u32],
        dataset: Option<&spargebra::algebra::QueryDataset>,
    ) -> Result<Changes> {
        let variables: Vec<Variable> = vars
            .iter()
            .map(|&v| Variable::new_unchecked(self.vars[v as usize].clone()))
            .collect();
        let q = Query::Select {
            dataset: dataset.cloned(),
            pattern: GraphPattern::Project {
                inner: Box::new(pattern.clone()),
                variables,
            },
            base_iri: self.base.clone(),
        };
        let width = vars.len();
        let mut z = super::zset::ZSet::new();
        let mut z_lease = self.scratch_lease();
        self.run_query(&q, width, &mut |row, decoded| {
            let next_bytes = (z.len() as u64 + 1)
                .saturating_mul(row_bytes(width))
                .saturating_add(decoded);
            if next_bytes > z_lease.bytes() {
                z_lease.try_set(next_bytes)?;
            }
            z.add(row, 1);
            Ok(())
        })?;
        let changes = z.into_changes();
        let changes_bytes = (changes.len() as u64).saturating_mul(row_bytes(width));
        z_lease.try_set(changes_bytes)?;
        self.push_output_lease(z_lease);
        Ok(changes)
    }

    /// Evaluate the whole SELECT pattern `pattern`, whose variables are `vars`, and
    /// return its rows in the order of its answer, each run of equal rows once with its
    /// number of rows.
    pub fn evaluate_ordered(
        &mut self,
        pattern: &GraphPattern,
        vars: &[u32],
        dataset: Option<&spargebra::algebra::QueryDataset>,
    ) -> Result<Vec<(Row, u64)>> {
        let q = Query::Select {
            dataset: dataset.cloned(),
            pattern: pattern.clone(),
            base_iri: self.base.clone(),
        };
        let width = vars.len();
        let mut out: Vec<(Row, u64)> = Vec::new();
        let mut lease = self.scratch_lease();
        self.run_query(&q, width, &mut |row, decoded| {
            if let Some(last) = out.last_mut()
                && last.0 == row
            {
                last.1 += 1;
                return Ok(());
            }
            let slot = std::mem::size_of::<(Row, u64)>();
            let slots = sparkles_budget::sizes::vec_grown(out.capacity(), out.len(), 1, slot);
            let next = (slots as u64 * slot as u64)
                .saturating_add((out.len() as u64 + 1) * width as u64 * 8)
                .saturating_add(decoded);
            if next > lease.bytes() {
                lease.try_set(next)?;
            }
            out.push((row, 1));
            Ok(())
        })?;
        self.push_output_lease(lease);
        Ok(out)
    }

    /// Run `q`, whose answer has `width` columns, and give `sink` each row in the
    /// circuit's ids with the bytes of the terms decoded so far.
    fn run_query(
        &mut self,
        q: &Query,
        width: usize,
        sink: &mut dyn FnMut(Row, u64) -> Result<()>,
    ) -> Result<()> {
        let t0 = Instant::now();
        let child = match &self.budget {
            Some(b) => b.child_parent(self.pool.as_ref())?,
            None => None,
        };
        let (parent, grant) = match child {
            Some((p, g)) => (Some(p), g),
            None => (None, None),
        };
        let max_memory_bytes = self
            .budget
            .as_ref()
            .and_then(BudgetHandle::remaining_local)
            .or(self.max_memory_bytes);
        let opts = sparkles_core::sparql::QueryOptions {
            graphs: self.access.clone(),
            deadline: self.control.deadline,
            cancel: Some(self.control.cancel.flag()),
            cancellation: self.cancellation(),
            no_cache: true,
            max_memory_bytes,
            grant,
            allow_service: false,
            forbid_service: true,
            defaults_applied: true,
            aggregate_errors: Some(self.aggregate_errors),
            rdfs: self.inference.as_ref().and_then(|i| i.rdfs.clone()),
            default_graph_extra: self
                .inference
                .as_ref()
                .map(|i| i.default_graph_extra.clone())
                .unwrap_or_default(),
            ..Default::default()
        };
        let r = if parent.is_some() {
            sparkles_core::sparql::execute_query_with_parent(
                self.new.clone(),
                q,
                &opts,
                0.0,
                parent,
            )?
        } else {
            sparkles_core::sparql::execute_query(self.new.clone(), q, &opts, 0.0)?
        };
        let snap = self.new.clone();
        if r.table().width() != width {
            return Err(Error::Corrupt(
                "a recompute node's evaluation returned other columns".into(),
            ));
        }
        let mut decoded: FxHashMap<Id, Id> = FxHashMap::default();
        let mut terms_tracked = self.terms.bytes();
        for i in 0..r.table().len() {
            let mut row: Vec<Id> = Vec::with_capacity(width);
            for c in 0..width {
                let id = r.table().get(i, c)?;
                let local = id.tag() == Tag::Local
                    || (id.tag() == Tag::BNode && id.payload() & Id::LOCAL_BNODE_BIT != 0);
                if !local {
                    row.push(id);
                    continue;
                }
                let m = match decoded.get(&id) {
                    Some(m) => *m,
                    None => {
                        let m = match r.term(id)? {
                            Some(t) => self.terms.intern(&snap, t.as_term()),
                            None => Id::UNDEF,
                        };
                        decoded.insert(id, m);
                        m
                    }
                };
                row.push(m);
            }
            sink(row.into(), decoded.len() as u64 * 24)?;
            if i % 1024 == 1023 {
                let now_terms = self.terms.bytes();
                self.sync_op_state(&mut terms_tracked, now_terms)?;
            }
            if i % 4096 == 4095 {
                self.check_control()?;
            }
        }
        let now_terms = self.terms.bytes();
        self.sync_op_state(&mut terms_tracked, now_terms)?;
        drop(decoded);
        drop(r);
        self.stats.recompute += t0.elapsed();
        self.stats.recomputes += 1;
        Ok(())
    }
}

/// The permutation and key prefix that a scan with these positions bound reads.
fn scan_prefix(s: Option<Id>, p: Option<Id>, o: Option<Id>, g: GraphSel) -> (Perm, Prefix) {
    match (s, p, o, g) {
        (Some(s), Some(p), Some(o), _) => (Perm::Spo, Prefix::new([s.0, p.0, o.0])),
        (Some(s), Some(p), None, _) => (Perm::Spo, Prefix::new([s.0, p.0])),
        (Some(s), None, Some(o), _) => (Perm::Sop, Prefix::new([s.0, o.0])),
        (None, Some(p), Some(o), _) => (Perm::Pos, Prefix::new([p.0, o.0])),
        (Some(s), None, None, _) => (Perm::Spo, Prefix::new([s.0])),
        (None, Some(p), None, _) => (Perm::Pso, Prefix::new([p.0])),
        (None, None, Some(o), _) => (Perm::Osp, Prefix::new([o.0])),
        (None, None, None, GraphSel::Exact(g)) => (Perm::Gspo, Prefix::new([g.0])),
        (None, None, None, GraphSel::Default) => (Perm::Gspo, Prefix::new([Id::DEFAULT_GRAPH.0])),
        (None, None, None, GraphSel::Named) => (Perm::Spo, Prefix::new([])),
    }
}

#[cfg(test)]
#[test]
fn pass_refuses_decoding_a_locally_bound_result() {
    use oxrdf::Literal;
    use sparkles_core::store::{Store, StoreOptions};

    let snap = Store::in_memory(StoreOptions::default()).snapshot();
    let vis = Vis::new(None, &snap);
    let control = Control::none();
    let vars = ["value".to_owned()];
    let expression = Expression::Variable(Variable::new_unchecked("value"));
    let mut terms = Terms::default();
    for (value, fits) in [("small".to_owned(), true), ("x".repeat(8 << 10), false)] {
        let term = Term::Literal(Literal::new_simple_literal(value));
        let id = terms.intern(&snap, &term);
        assert_eq!(id.tag(), Tag::Local);
        let row = [id];
        let mut pass = Pass::new(
            snap.clone(),
            None,
            &[],
            &[],
            &mut terms,
            &vis,
            None,
            &control,
            &vars,
        );
        pass.max_memory_bytes = Some(24 << 10);
        let result = pass.eval(&[0], &[&row], &expression, false);
        if fits {
            assert_eq!(result.unwrap(), vec![Some(id)]);
        } else {
            assert!(
                matches!(result, Err(Error::BudgetExceeded(b)) if b.kind == sparkles_core::BudgetKind::Memory),
                "{result:?}"
            );
        }
    }
}

#[test]
fn estimates_are_optional_charged_and_bounded() {
    use sparkles_core::store::{Store, StoreOptions};
    let snap = Store::in_memory(StoreOptions::default()).snapshot();
    let vis = Vis::new(None, &snap);
    let control = Control::none();
    let mut terms = Terms::default();
    let budget = crate::budget::ViewBudget::new(Some(1), None);
    let mut p = Pass::new(snap, None, &[], &[], &mut terms, &vis, None, &control, &[]);
    p.budget = Some(budget.handle());
    let estimate = |i| p.estimate(Which::New, Some(Id(i)), None, None, GraphSel::Default);
    assert_eq!(estimate(1), estimate(1));
    assert_eq!(p.estimated.get(), 2);
    budget.set_local_limit(Some(1 << 20));
    assert_eq!(estimate(1), estimate(1));
    assert_eq!(p.estimated.get(), 3);
    // Three entries fill the first table. A replacement alone would fit,
    // but it must coexist with the original until rehashing completes.
    estimate(2);
    estimate(3);
    let old = p.estimates.borrow().map.allocation_size() as u64;
    let next = sparkles_budget::sizes::table_bytes_for::<(EstimateKey, u64)>(7) as u64;
    budget.set_local_limit(Some(old + next - 1));
    estimate(4);
    assert_eq!(p.estimates.borrow().map.len(), 3);
    assert_eq!(budget.handle().remaining_local(), Some(next - 1));
    budget.set_local_limit(Some(1 << 20));
    for i in 4..8192 {
        estimate(i);
    }
    let left = budget.handle().remaining_local().unwrap();
    assert_eq!(p.estimates.borrow().map.len(), MAX_ESTIMATES);
    assert_eq!(
        left + p.estimates.borrow().map.allocation_size() as u64,
        1 << 20
    );
    let before = p.estimated.get();
    estimate(8191);
    assert_eq!(p.estimated.get(), before + 1);
    drop(p);
    assert_eq!(budget.handle().remaining_local(), Some(1 << 20));
}
