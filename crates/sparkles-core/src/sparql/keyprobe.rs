//! Join estimates from bounded local samples of scan, VALUES and subplan keys.
//!
//! When one input of a group is small, a VALUES table or a triple pattern of few rows,
//! the values its join variable takes can be read at planning time. A sample of them is
//! looked up in each triple pattern of the group that binds the variable, by an exact
//! count of the pattern's rows for that value, as an index join would read them. The
//! mean count per sampled row of the small input is the number of rows of the pattern
//! that join each of its rows, and the share of sampled values with a count above zero is
//! the share of its values that the pattern holds. Both replace the assumptions of the
//! estimate from distinct values: that every value of the side with fewer distinct values
//! is on the other side (less QLever's correction of 0.7), and that each has the pattern's
//! average number of rows. This is index-based join sampling as Leis et al. describe it
//! ("Cardinality Estimation Done Right: Index-Based Join Sampling", CIDR 2017), from one
//! small input.
//!
//! A join on the variable of a plan holding the small input with a plan holding one other
//! pattern on the variable that was probed is estimated as the rows of the first, times
//! the mean count, times the share of the probed pattern's rows that the second plan
//! keeps. Whatever else restricts either plan is taken to be independent of the values
//! the small input holds. When the small input is itself a pattern the characteristic
//! sets count, a join that the sets estimate keeps their estimate, since they hold how
//! the predicates of a star occur together where a probe sees one pattern. Otherwise the
//! small input's values are a subset the sets know nothing of, and the probes come
//! first. Other joins keep the estimate from distinct values.
//!
//! The measurements are kept with the snapshot. A group shares a budget for
//! block decodes, metadata visits and rows inspected across sources and targets.
//! Unsupported subplans and incomplete target counts keep the fallback estimate.

use super::ctx::{Charge, Ctx};
use super::plan::{Kind, Node, ScanSpec};
use super::table::{Table, VarId};
use crate::error::Result;
use crate::id::Id;
use crate::index::{Block, ColMask, Key, Perm, bound_cols, pad};
use crate::store::{Chunk, Delta};
use std::hash::{Hash, Hasher};

/// A triple pattern of at most this many rows is a small input.
const SOURCE_ROWS: f64 = 1024.0;
/// Rows of the small input whose values are probed at most.
const KEYS: usize = 32;
/// A group admits two general reads plus eight single-column searches
/// within a sorted prefix. Cache residency never changes either limit.
const DECODES: usize = 2;
const INTERIORS: usize = 8;
const READS: usize = DECODES + INTERIORS;

/// What probing a pattern for the values of a small input measured.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measure {
    /// mean rows of the pattern per row of the small input
    pub m: f64,
    /// share of the small input's rows whose value the pattern holds
    pub f: f64,
    /// the pattern's rows and distinct values of the variable, as the planner estimates
    /// them
    pub rows: f64,
    pub d: f64,
    /// the values probed, and whether they were every distinct value of the small input
    pub keys: u32,
    pub complete: bool,
}

impl Measure {
    /// The share of the small input's rows that the pattern holds. A sample that found
    /// no value of a pattern, without being every value of the input, says only that the
    /// share is small: it is taken as `1 / (keys + 2)`, the rule of succession, instead of
    /// 0, so that a join of a few matching values among many is not estimated at one row.
    #[inline]
    fn share(&self) -> f64 {
        if self.f > 0.0 || self.complete {
            self.f
        } else {
            1.0 / (f64::from(self.keys) + 2.0)
        }
    }

    /// The mean rows of the pattern per row of the small input: for a sample without a
    /// hit, the share above times the pattern's average rows per value.
    #[inline]
    fn mean(&self) -> f64 {
        if self.m > 0.0 || self.complete {
            self.m
        } else {
            self.share() * self.rows / self.d.max(1.0)
        }
    }
}

/// A small input of a group: its signature, for recognizing it in plans.
#[derive(Clone, Debug, PartialEq)]
enum Sig {
    /// a scan of a triple pattern, by its access paths
    Scan(Vec<ScanSig>),
    Subplan(ScanSig, Option<ScanSig>, bool),
    /// a VALUES table: its rows and three values of the variable's column
    Values(usize, [u64; 3]),
}

// Used only for estimate lookup. Include the row-acceptance rules and avoid
// cloning the prefix and column vectors at every visit to a scan.
type ScanSig = u64;

fn scan_sig(s: &ScanSpec) -> Option<ScanSig> {
    // This is also called inside DP. Decline oversized FROM lists rather
    // than hashing an unbounded list at every split.
    if s.graph.set_ids().is_some_and(|ids| ids.len() > 256) {
        return None;
    }
    let mut h = rustc_hash::FxHasher::default();
    (
        s.perm,
        &s.prefix,
        &s.cols,
        &s.eqs,
        &s.graph,
        s.graph_col,
        s.dedup,
    )
        .hash(&mut h);
    Some(h.finish())
}

fn values_sig(t: &Table, v: VarId) -> Option<(usize, [u64; 3])> {
    let c = t.col_of(v)?;
    let col = &t.cols[c];
    if col.is_empty() {
        return None;
    }
    Some((
        col.len(),
        [col[0].0, col[col.len() / 2].0, col[col.len() - 1].0],
    ))
}

/// The small input of one variable and the patterns probed with its values.
pub(super) struct VarProbe {
    source: Sig,
    /// the small input is not a star pattern on the variable, so its values are a subset
    /// the characteristic sets know nothing of, and probes come before the sets
    first: bool,
    /// the probed patterns, by their access paths
    targets: Vec<(Vec<ScanSig>, Measure)>,
    /// One multiplicity per sampled object and spoke of a fixed-subject star.
    /// Counts stay aligned, including repeated keys.
    fanouts: Vec<Vec<u64>>,
}

impl VarProbe {
    fn heap_bytes(&self) -> u64 {
        let source = match &self.source {
            Sig::Scan(s) => s.capacity() * size_of::<ScanSig>(),
            _ => 0,
        };
        let targets = self.targets.capacity() * size_of::<(Vec<ScanSig>, Measure)>()
            + self
                .targets
                .iter()
                .map(|(v, _)| v.capacity() * size_of::<ScanSig>())
                .sum::<usize>();
        let counts = self.fanouts.capacity() * size_of::<Vec<u64>>()
            + self
                .fanouts
                .iter()
                .map(|v| v.capacity() * size_of::<u64>())
                .sum::<usize>();
        (source + targets + counts) as u64
    }
}

/// The join search owns its descriptors. Release the map and its live
/// charge together before execution, including on cancellation or error.
pub(super) struct Group<'a> {
    ctx: &'a Ctx,
    held: Charge<'a>,
}

impl Drop for Group<'_> {
    fn drop(&mut self) {
        *self.ctx.probes.lock() = None;
    }
}

impl<'a> Group<'a> {
    fn start(ctx: &'a Ctx) -> Option<Self> {
        let held = ctx.try_charge_optional(0)?;
        let mut slot = ctx.probes.lock();
        if slot.is_some() {
            // A nested planner cannot replace another live group's map.
            return None;
        }
        *slot = Some(Default::default());
        Some(Self { ctx, held })
    }

    fn retain(&self, v: VarId, probe: VarProbe) -> Result<()> {
        let ctx = self.ctx;
        let mut slot = ctx.probes.lock();
        let probes = slot.as_mut().expect("active probe group");
        let mut bytes = self.held.bytes() + probe.heap_bytes();
        let _moving;
        if probes.len() == probes.capacity() {
            let table = super::set_table_bytes::<(VarId, VarProbe)>;
            let Some(old) = super::set_buckets_of(probes.capacity()).and_then(table) else {
                return ctx.check();
            };
            let Some(new) = super::set_buckets(probes.len() + 1).and_then(table) else {
                return ctx.check();
            };
            // Both tables are live during growth, only the larger one survives.
            let Some(moving) = ctx.try_charge_optional(old) else {
                return ctx.check();
            };
            _moving = moving;
            bytes += new - old;
        }
        if self.held.try_resize_optional(bytes) {
            probes.insert(v, probe);
        }
        ctx.check()
    }
}

/// How a plan holds the leaves on a probed variable.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Side {
    /// it holds the small input
    pub source: bool,
    /// the probed pattern it holds, if one
    targets: u32,
    /// it holds another leaf on the variable, or more than one probed pattern
    pub other: bool,
}

impl Side {
    pub(super) fn merge(self, o: Side) -> Side {
        Side {
            source: self.source || o.source,
            targets: self.targets | o.targets,
            other: self.other || o.other || self.targets & o.targets != 0,
        }
    }
}

/// Find the small input of each variable that several inputs of a group bind, and probe
/// the group's other patterns on the variable with a sample of its values.
pub(super) fn prepare<'a>(ctx: &'a Ctx, leaves: &[Vec<Node>]) -> Result<Option<Group<'a>>> {
    ctx.check()?;
    if ctx.snap.derived_layer().is_some() || ctx.snap.has_cold_ranges() || ctx.snap.has_mask() {
        return Ok(None);
    }
    let _local = crate::store::tier::LocalOnly::enter();
    // Group holders by variable and preserve their original order. A
    // wide chain otherwise scans all leaves twice for every shared key.
    let slots = leaves.iter().map(|l| l[0].vars.len()).sum::<usize>();
    let Some(_var_credit) =
        ctx.try_charge_optional((slots as u64).saturating_mul(size_of::<(VarId, usize)>() as u64))
    else {
        return ctx.check().map(|()| None);
    };
    let mut vars = Vec::with_capacity(slots);
    for (i, leaf) in leaves.iter().enumerate() {
        vars.extend(leaf[0].vars.iter().map(|&v| (v, i)));
    }
    vars.sort_unstable();
    let mut shared = vars
        .chunk_by(|a, b| a.0 == b.0)
        .filter(|c| c.len() > 1)
        .peekable();
    if shared.peek().is_none() {
        return Ok(None);
    }
    // Only a group with a shared key needs the two bounded sample buffers,
    // key counts and target descriptors. Products never reserve them.
    // Allow for up to 32 aligned count vectors and the nested signature
    // vectors while constructing a descriptor, before retaining it below.
    let paths = leaves.iter().map(Vec::len).sum::<usize>();
    let scratch = 2 * MAX_ROWS * size_of::<Id>() + 16384 + paths * 2 * size_of::<ScanSig>();
    let Some(_scratch) = ctx.try_charge_optional(scratch as u64) else {
        return ctx.check().map(|()| None);
    };
    let Some(group) = Group::start(ctx) else {
        return Ok(None);
    };
    let mut budget = Budget::default();
    for holders in shared {
        let v = holders[0].0;
        ctx.check()?;
        if budget.work.rows == 0 {
            break;
        }
        match probe_var(ctx, leaves, v, &mut budget, holders.iter().map(|&(_, i)| i)) {
            Ok(Some(p)) => group.retain(v, p)?,
            Ok(None) => {}
            Err(e) => {
                ctx.check()?;
                tracing::debug!(target: "sparkles::sparql::keyprobe", "no key probes for ?{}: {e}", ctx.var_name(v))
            }
        }
    }
    ctx.check()?;
    Ok(Some(group))
}

/// The probe budget also bounds work on hot blocks and on a heavily filtered
/// source. Metadata samples never claim to have exhausted a source.
#[derive(Default)]
struct Budget {
    work: Work,
    pins: [Option<Block>; READS],
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Work {
    reads: [Option<(Perm, usize, ColMask)>; READS],
    decodes: usize,
    blocks: usize,
    rows: usize,
}

impl Default for Work {
    fn default() -> Self {
        Self {
            reads: [None; READS],
            decodes: DECODES,
            blocks: 512,
            rows: 4 * MAX_ROWS,
        }
    }
}

impl Work {
    // New slots are never reassigned. Replaying a cached measurement
    // preserves earlier pins despite adding logical reads without pins.
    fn admit(&mut self, perm: Perm, b: usize, mask: ColMask, interior: bool) -> Option<usize> {
        if let Some(slot) = self
            .reads
            .iter()
            .position(|r| r.is_some_and(|(p, n, cols)| p == perm && b == n && cols & mask == mask))
        {
            return Some(slot);
        }
        let slot = if interior {
            debug_assert_eq!(mask.count_ones(), 1);
            DECODES + self.reads[DECODES..].iter().position(Option::is_none)?
        } else {
            self.decodes = self.decodes.checked_sub(1)?;
            self.decodes
        };
        self.reads[slot] = Some((perm, b, mask));
        Some(slot)
    }
}

impl Budget {
    fn read(&mut self, ctx: &Ctx, slot: usize) -> Result<&Block> {
        // A cached measurement can leave a logical read without a pin.
        // Load its entire admitted mask on first use.
        if self.pins[slot].is_none() {
            let (perm, b, mask) = self.work.reads[slot].expect("admitted probe block");
            self.pins[slot] = Some(ctx.snap.cache.get_cols(ctx.snap.perm(perm), b, mask)?);
        }
        Ok(self.pins[slot].as_ref().unwrap())
    }
}

const MAX_ROWS: usize = 4096;

/// The scan for a source prefix or a filtered target key. Targets must
/// finish, so reserve all their blocks. Sources may stop after a few rows.
struct PrefixScan {
    lo: Key,
    hi: Key,
    blocks: std::ops::Range<usize>,
    merge: bool,
}

impl PrefixScan {
    /// Admit the reads of a prefix scan to `work`. For a scan that must read its whole
    /// prefix, `planned` carries the rows that this scan and the ones planned before it
    /// are known to inspect. A scan is declined here, before any read, when they exceed the
    /// row budget. Blocks that straddle the prefix's ends are not known without a
    /// read, so the visit still enforces the budget.
    fn plan(
        ctx: &Ctx,
        spec: &ScanSpec,
        prefix: &[u64],
        work: &mut Work,
        planned: Option<&mut u64>,
    ) -> Option<Self> {
        let (lo, hi) = (pad(prefix, 0), pad(prefix, u64::MAX));
        let base = ctx.snap.perm(spec.perm);
        let (b0, b1) = base.key_block_range(&lo, &hi);
        work.blocks = work.blocks.checked_sub(b1 - b0)?;
        let pi = spec.perm.index();
        let deleted = Delta::count_prefix(&ctx.snap.delta.del[pi], prefix);
        let inserted = Delta::count_prefix(&ctx.snap.delta.ins[pi], prefix);
        let merge = deleted != 0 || inserted != 0;
        let scan = Self {
            lo,
            hi,
            blocks: b0..b1,
            merge,
        };
        if deleted >= work.rows as u64 {
            return None;
        }
        if merge {
            // The merge owns its reads and cannot reuse our pins.
            work.decodes = work.decodes.checked_sub(b1 - b0)?;
            work.rows -= deleted as usize;
        }
        let Some(planned) = planned else {
            return Some(scan);
        };
        let whole = base.blocks[b0..b1]
            .iter()
            .filter(|m| m.first >= lo && m.last <= hi)
            .map(|m| u64::from(m.rows))
            .sum::<u64>();
        *planned += whole.saturating_sub(deleted) + inserted;
        if *planned > work.rows as u64 {
            return None;
        }
        if !merge {
            for b in scan.blocks.clone() {
                scan.slot(ctx, spec, b, work)?;
            }
        }
        Some(scan)
    }

    fn slot(&self, ctx: &Ctx, spec: &ScanSpec, b: usize, work: &mut Work) -> Option<(usize, bool)> {
        let m = &ctx.snap.perm(spec.perm).blocks[b];
        let whole = m.first >= self.lo && m.last <= self.hi;
        let mut mask = super::exec::scan_mask(spec);
        if !whole {
            mask |= bound_cols(&self.lo, &self.hi);
        }
        Some((work.admit(spec.perm, b, mask, false)?, whole))
    }

    /// Visit at most a bounded prefix with exactly the scan's equality, graph and
    /// projection rules. A count is usable only if this returns Some(true).
    fn visit(
        self,
        ctx: &Ctx,
        spec: &ScanSpec,
        budget: &mut Budget,
        mut visit: impl FnMut(Key) -> bool,
    ) -> Result<Option<bool>> {
        let (lo, hi) = (self.lo, self.hi);
        let mut last = None;
        let mut complete = true;
        let mut row = |key: Key, remaining: &mut usize| -> Result<bool> {
            if *remaining == 0 {
                complete = false;
                return Ok(false);
            }
            *remaining -= 1;
            if remaining.is_multiple_of(256) {
                ctx.check()?;
            }
            if !super::exec::scan_row_accepts(spec, &key) {
                return Ok(true);
            }
            if spec.dedup {
                let mut projected = [0; 4];
                for (i, &(c, _)) in spec.cols.iter().enumerate() {
                    projected[i] = key[c];
                }
                if last == Some(projected) {
                    return Ok(true);
                }
                last = Some(projected);
            }
            complete = visit(key);
            Ok(complete)
        };
        if !self.merge {
            let base = ctx.snap.perm(spec.perm);
            for b in self.blocks.clone() {
                ctx.check()?;
                let m = &base.blocks[b];
                let Some((slot, whole)) = self.slot(ctx, spec, b, &mut budget.work) else {
                    return Ok(None);
                };
                let block = budget.read(ctx, slot)?.clone();
                let (s, e) = if whole {
                    (0, m.rows as usize)
                } else {
                    block.key_range(&lo, &hi)
                };
                for i in s..e {
                    if !row(block.key(i), &mut budget.work.rows)? {
                        return Ok(Some(false));
                    }
                }
            }
            return Ok(Some(true));
        }
        ctx.snap.scan_between_cols_checked(
            spec.perm,
            lo,
            hi,
            crate::index::ALL_COLS,
            || ctx.check(),
            |chunk| {
                match chunk {
                    Chunk::Block(b, s, e) => {
                        for i in s..e {
                            if !row(b.key(i), &mut budget.work.rows)? {
                                return Ok(false);
                            }
                        }
                    }
                    Chunk::Row(key) => return row(key, &mut budget.work.rows),
                }
                Ok(true)
            },
        )?;
        Ok(Some(complete))
    }
}

/// A projected scan or a two-input equijoin on the sampled variable. Simulate
/// only the key and its multiplicity. No expressions, services or executor
/// pipelines run while planning.
struct Subplan<'a> {
    scan: &'a ScanSpec,
    probe: Option<&'a ScanSpec>,
    distinct: bool,
}

impl<'a> Subplan<'a> {
    fn of(n: &'a Node, v: VarId) -> Option<Self> {
        let mut node = n;
        let mut distinct = false;
        for _ in 0..8 {
            match &node.kind {
                Kind::Project(_) | Kind::Sort(_) => (),
                Kind::Distinct if node.vars == [v] => distinct = true,
                _ => break,
            }
            node = node.children.first()?;
        }
        let scan = |n: &'a Node| match &n.kind {
            Kind::Scan(s) => Some(s),
            Kind::Sort(_) => match &n.children.first()?.kind {
                Kind::Scan(s) => Some(s),
                _ => None,
            },
            _ => None,
        };
        let (driver, probe) = match &node.kind {
            Kind::Scan(s) => (s, None),
            Kind::Join { keys, .. } if keys == &[v] => {
                let (a, b) = (scan(&node.children[0])?, scan(&node.children[1])?);
                if sorted_on(b, v) {
                    (a, Some(b))
                } else if sorted_on(a, v) {
                    (b, Some(a))
                } else {
                    return None;
                }
            }
            Kind::IndexJoin(j)
                if j.key == v && j.probes.len() == 1 && j.probes[0].filter.is_empty() =>
            {
                let driver = scan(node.children.first()?)?;
                let target = &j.probes[0].scan;
                if !sorted_on(target, v)
                    || target
                        .cols
                        .iter()
                        .any(|&(_, x)| x != v && driver.cols.iter().any(|&(_, y)| x == y))
                {
                    return None;
                }
                (driver, Some(target))
            }
            _ => return None,
        };
        Some(Self {
            scan: driver,
            probe,
            distinct,
        })
    }

    fn signature(&self) -> Option<Sig> {
        let target = match self.probe {
            Some(s) => Some(scan_sig(s)?),
            None => None,
        };
        Some(Sig::Subplan(scan_sig(self.scan)?, target, self.distinct))
    }
}

fn sorted_on(s: &ScanSpec, v: VarId) -> bool {
    s.cols.first() == Some(&(s.prefix.len(), v)) && s.prefix.len() < 4
}

fn source_values(
    ctx: &Ctx,
    src: &Node,
    v: VarId,
    budget: &mut Budget,
) -> Result<Option<(Vec<Id>, bool)>> {
    let mut vals = Vec::new();
    let mut read_all;
    if let Kind::Values(t) = &src.kind {
        let Some(c) = t.col_of(v) else {
            return Ok(None);
        };
        let col = &t.cols[c];
        let n = col.len().min(MAX_ROWS).min(budget.work.rows);
        budget.work.rows -= n;
        read_all = col.len() == n;
        vals.extend(
            (0..n)
                .map(|i| col[(i as u128 * col.len() as u128 / n as u128) as usize])
                .filter(|id| !id.is_undef()),
        );
    } else {
        let Some(sub) = Subplan::of(src, v) else {
            return Ok(None);
        };
        let spec = sub.scan;
        let Some(&(kc, _)) = spec.cols.iter().find(|x| x.1 == v) else {
            return Ok(None);
        };
        let (lo, hi) = (pad(&spec.prefix, 0), pad(&spec.prefix, u64::MAX));
        let base = ctx.snap.perm(spec.perm);
        let (b0, b1) = base.key_block_range(&lo, &hi);
        // A short run of block boundaries poorly represents a large,
        // unrestricted predicate. Leave those joins to the available
        // correlation statistics. Restricted scans still need actual keys.
        if matches!(src.kind, Kind::Scan(_))
            && src.est > SOURCE_ROWS
            && b1 - b0 < 4
            && spec.prefix.len() == 1
            && spec.perm.order()[0] == crate::index::P
            && spec.eqs.is_empty()
            && ctx.opt.characteristic_sets
            && ctx.snap.delta.is_empty()
            && ctx.snap.generation.stats.correlations.get().is_some()
        {
            return Ok(None);
        }
        if matches!(src.kind, Kind::Scan(_))
            && src.est > SOURCE_ROWS
            && b1 - b0 >= 4
            && ctx.snap.delta.is_empty()
            && !spec.dedup
        {
            let n = (b1 - b0)
                .min(KEYS)
                .min(budget.work.blocks)
                .min(budget.work.rows);
            budget.work.blocks -= n;
            budget.work.rows -= n;
            for i in 0..n {
                let offset = (2 * i + 1) as u128 * (b1 - b0) as u128 / (2 * n) as u128;
                let k = base.blocks[b0 + offset as usize].first;
                if k >= lo && k <= hi && super::exec::scan_row_accepts(spec, &k) {
                    vals.push(Id(k[kc]));
                }
            }
            read_all = false;
        } else {
            let limit = if sub.probe.is_some() { KEYS } else { MAX_ROWS };
            let Some(scan) = PrefixScan::plan(ctx, spec, &spec.prefix, &mut budget.work, None)
            else {
                return Ok(None);
            };
            let Some(all) = scan.visit(ctx, spec, budget, |key| {
                vals.push(Id(key[kc]));
                vals.len() < limit
            })?
            else {
                return Ok(None);
            };
            read_all = all;
        }
        if let Some(target) = sub.probe {
            vals.sort_unstable();
            let Some(counts) = count_keys(ctx, target, &vals, budget)? else {
                return Ok(None);
            };
            let mut joined = Vec::new();
            for (id, n) in vals.into_iter().zip(counts) {
                let n = if sub.distinct { u64::from(n > 0) } else { n };
                let take = n.min((MAX_ROWS - joined.len()) as u64);
                joined.extend(std::iter::repeat_n(id, take as usize));
                if take < n {
                    read_all = false;
                    break;
                }
            }
            vals = joined;
        }
        if sub.distinct {
            vals.sort_unstable();
            vals.dedup();
        }
    }
    if vals.is_empty() {
        return Ok(None);
    }
    vals.sort_unstable();
    Ok(Some((vals, read_all)))
}

/// Whether the sorted `keys` are every distinct value of the sorted `vals`, which only
/// values read whole (`read_all`) can tell.
pub(super) fn covers_every_value(vals: &[Id], keys: &[Id], read_all: bool) -> bool {
    if !read_all {
        return false;
    }
    let mut ki = 0;
    for (i, &x) in vals.iter().enumerate() {
        if i > 0 && vals[i - 1] == x {
            continue;
        }
        while ki < keys.len() && keys[ki] < x {
            ki += 1;
        }
        if ki >= keys.len() || keys[ki] != x {
            return false;
        }
    }
    true
}

fn probe_var(
    ctx: &Ctx,
    leaves: &[Vec<Node>],
    v: VarId,
    budget: &mut Budget,
    holders: impl Iterator<Item = usize> + Clone,
) -> Result<Option<VarProbe>> {
    // the small input: the VALUES table or the pattern of fewest rows that always binds v
    let small = holders
        .clone()
        .map(|i| (i, &leaves[i]))
        .filter(|(_, l)| {
            let n = &l[0];
            n.certain.contains(&v)
                && match &n.kind {
                    Kind::Values(_) => true,
                    Kind::Scan(_) => true,
                    _ => Subplan::of(n, v).is_some(),
                }
        })
        .min_by(|a, b| a.1[0].est.total_cmp(&b.1[0].est));
    let Some((si, src)) = small else {
        return Ok(None);
    };
    let src = &src[0];
    let source = match &src.kind {
        Kind::Values(t) => match values_sig(t, v) {
            Some((n, s)) => Sig::Values(n, s),
            None => return Ok(None),
        },
        Kind::Scan(s) if scan_sig(s).is_none() => return Ok(None),
        Kind::Scan(_) => Sig::Scan(
            leaves[si]
                .iter()
                .filter_map(|o| match &o.kind {
                    Kind::Scan(s) => scan_sig(s),
                    _ => None,
                })
                .collect(),
        ),
        _ => match Subplan::of(src, v).and_then(|s| s.signature()) {
            Some(sig) => sig,
            None => return Ok(None),
        },
    };
    let Some((vals, read_all)) = source_values(ctx, src, v, budget)? else {
        return Ok(None);
    };
    // rows of the small input spread over its values in order
    let k = KEYS.min(vals.len());
    let keys: Vec<Id> = (0..k)
        .map(|i| vals[(2 * i + 1) * vals.len() / (2 * k)])
        .collect();
    let complete = covers_every_value(&vals, &keys, read_all);
    let anchored = leaves.len() > 2
        && matches!(&src.kind, Kind::Scan(s)
        if s.prefix.len() == 2 && s.perm.order()[2] == crate::index::O && sorted_on(s,v));
    let mut fanouts = Vec::new();
    let mut targets = Vec::new();
    for i in holders {
        let opts = &leaves[i];
        if targets.len() == u32::BITS as usize {
            break;
        }
        ctx.check()?;
        if i == si || !opts[0].vars.contains(&v) {
            continue;
        }
        // an access path sorted on v, read for one value of it by its key prefix
        let Some(spec) = opts.iter().find_map(|o| match &o.kind {
            Kind::Scan(s) if sorted_on(s, v) => Some(s),
            _ => None,
        }) else {
            continue;
        };
        let Some(counts) = target_counts(ctx, spec, &keys, budget)? else {
            continue;
        };
        let m = measurement(&counts, complete);
        if anchored {
            fanouts.push(counts);
        }
        let sigs = opts
            .iter()
            .filter_map(|o| match &o.kind {
                Kind::Scan(s) => scan_sig(s),
                _ => None,
            })
            .collect();
        let n = &opts[0];
        targets.push((
            sigs,
            Measure {
                rows: n.est,
                d: n.d(v),
                ..m
            },
        ));
    }
    if targets.is_empty() {
        return Ok(None);
    }
    let first = !matches!(&src.kind, Kind::Scan(s) if super::charsets::is_star(ctx, s, v));
    Ok(Some(VarProbe {
        source,
        first,
        targets,
        fanouts,
    }))
}

// A result depends on which blocks earlier probes have already admitted.
// Replay the exact logical transition on a hit. Physical pins remain local
// to the group and never escape into the snapshot cache.
#[derive(PartialEq, Eq, Hash)]
pub(super) struct ProbeKey {
    scan: ScanSig,
    keys: Box<[Id]>,
    before: Work,
}

#[derive(Clone)]
pub(super) struct CachedCounts {
    counts: Vec<u64>,
    after: Work,
}

fn target_counts(
    ctx: &Ctx,
    spec: &ScanSpec,
    keys: &[Id],
    budget: &mut Budget,
) -> Result<Option<Vec<u64>>> {
    let Some(scan) = scan_sig(spec) else {
        return Ok(None);
    };
    if ctx.snap.len() <= KEYS as u64 {
        return count_keys(ctx, spec, keys, budget);
    }
    let key = ProbeKey {
        scan,
        keys: keys.into(),
        before: budget.work,
    };
    if let Some(hit) = ctx.snap.counts.probed(&key) {
        budget.work = hit.after;
        return Ok(Some(hit.counts));
    }
    let Some(counts) = count_keys(ctx, spec, keys, budget)? else {
        return Ok(None);
    };
    ctx.snap.counts.set_probed(
        key,
        CachedCounts {
            counts: counts.clone(),
            after: budget.work,
        },
    );
    Ok(Some(counts))
}

fn measurement(counts: &[u64], complete: bool) -> Measure {
    let n = counts.len() as f64;
    Measure {
        m: counts.iter().map(|&c| c as f64).sum::<f64>() / n,
        f: counts.iter().filter(|&&c| c > 0).count() as f64 / n,
        rows: 0.0,
        d: 0.0,
        keys: counts.len() as u32,
        complete,
    }
}

/// Count the targets under the same budget as the source. Only an unfiltered
/// prefix can count interior blocks without visiting their rows.
fn count_keys(
    ctx: &Ctx,
    spec: &ScanSpec,
    keys: &[Id],
    budget: &mut Budget,
) -> Result<Option<Vec<u64>>> {
    use super::plan::GraphFilter;
    let snap = &ctx.snap;
    let base = snap.perm(spec.perm);
    let pi = spec.perm.index();
    let mut prefix = spec.prefix.clone();
    prefix.push(0);
    let graphs = &snap.generation.stats.graphs;
    let kc = spec.prefix.len();
    let (start, end) = (pad(&spec.prefix, 0), pad(&spec.prefix, u64::MAX));
    let unfiltered_base = spec.eqs.is_empty()
        && !spec.dedup
        && (spec.graph == GraphFilter::All
            || base.rows == 0
            || (graphs.len() == 1 && graphs[0].1 == base.rows && spec.graph.accepts(graphs[0].0)));
    // Preflight the entire target on a copy. Repeated keys, overlapping
    // masks and slots already admitted by this group need no extra reads.
    // No pin, cache or group counter changes if even the last key is too wide.
    let mut work = budget.work;
    let mut planned = 0;
    let mut out = vec![0u64; keys.len()];
    let mut scans = Vec::new();
    let mut edges = Vec::new();
    let distinct = || {
        keys.iter()
            .copied()
            .enumerate()
            .filter(|&(i, k)| i == 0 || keys[i - 1] != k)
    };
    for (i, key) in distinct() {
        ctx.check()?;
        prefix[kc] = key.0;
        if !unfiltered_base {
            let Some(scan) = PrefixScan::plan(ctx, spec, &prefix, &mut work, Some(&mut planned))
            else {
                return Ok(None);
            };
            scans.push((i, scan));
            continue;
        }
        let (lo, hi) = (pad(&prefix, 0), pad(&prefix, u64::MAX));
        let (b0, b1) = base.key_block_range(&lo, &hi);
        if b1 - b0 > work.blocks {
            return Ok(None);
        }
        work.blocks -= b1 - b0;
        for b in b0..b1 {
            let m = &base.blocks[b];
            if m.first >= lo && m.last <= hi {
                out[i] += u64::from(m.rows);
                continue;
            }
            let interior = m.first >= start && m.last <= end;
            let mask = if interior {
                1 << kc
            } else {
                bound_cols(&lo, &hi)
            };
            let Some(slot) = work.admit(spec.perm, b, mask, interior) else {
                return Ok(None);
            };
            edges.push((i, slot, interior));
        }
        if spec.graph != GraphFilter::All && !snap.delta.ins[pi].is_empty() {
            let inserts = Delta::count_prefix(&snap.delta.ins[pi], &prefix);
            if inserts > work.rows as u64 {
                return Ok(None);
            }
            work.rows -= inserts as usize;
        }
    }
    budget.work = work;
    for (i, scan) in scans {
        if scan.visit(ctx, spec, budget, |_| {
            out[i] += 1;
            true
        })? != Some(true)
        {
            return Ok(None);
        }
    }
    for (i, slot, interior) in edges {
        ctx.check()?;
        let blk = budget.read(ctx, slot)?;
        let key = keys[i].0;
        let (s, e) = if interior {
            let col = &blk.cols[kc];
            (
                col.partition_point(|&v| v < key),
                col.partition_point(|&v| v <= key),
            )
        } else {
            prefix[kc] = key;
            blk.key_range(&pad(&prefix, 0), &pad(&prefix, u64::MAX))
        };
        out[i] += (e - s) as u64;
    }
    if unfiltered_base && !snap.delta.is_empty() {
        // Deletions were in the accepted base. Inserts can name other
        // graphs, even for a single-graph generation.
        for (i, key) in distinct() {
            prefix[kc] = key.0;
            out[i] = out[i].saturating_sub(Delta::count_prefix(&snap.delta.del[pi], &prefix));
            if spec.graph == GraphFilter::All {
                out[i] += Delta::count_prefix(&snap.delta.ins[pi], &prefix);
            } else if !snap.delta.ins[pi].is_empty() {
                for (j, k) in Delta::range(&snap.delta.ins[pi], &prefix).enumerate() {
                    if j.is_multiple_of(256) {
                        ctx.check()?;
                    }
                    out[i] += u64::from(spec.graph.accepts(k[spec.graph_col]));
                }
            }
        }
    }
    for i in 1..keys.len() {
        if keys[i - 1] == keys[i] {
            out[i] = out[i - 1];
        }
    }
    Ok(Some(out))
}

/// How plan `n` holds the leaves on `v`, the variable of `p`.
fn side_of(p: &VarProbe, n: &Node, v: VarId, out: &mut Side) {
    if matches!(p.source, Sig::Subplan(..))
        && let Some(sub) = Subplan::of(n, v)
        && sub.signature().as_ref() == Some(&p.source)
    {
        out.source = true;
        return;
    }
    let leaf = |spec: &ScanSpec, out: &mut Side| {
        if !spec.cols.iter().any(|c| c.1 == v) {
            return;
        }
        let Some(sig) = scan_sig(spec) else {
            out.other = true;
            return;
        };
        if matches!(&p.source, Sig::Scan(s) if s.contains(&sig)) {
            out.source = true;
        } else if let Some(t) = p.targets.iter().position(|(s, _)| s.contains(&sig)) {
            *out = out.merge(Side {
                targets: 1 << t,
                ..Default::default()
            });
        } else {
            out.other = true;
        }
    };
    match &n.kind {
        Kind::Scan(spec) | Kind::RangeScan(spec, _) => leaf(spec, out),
        Kind::SpatialScan(s) => leaf(&s.scan, out),
        Kind::Values(t) => {
            if t.vars.contains(&v) {
                match (&p.source, values_sig(t, v)) {
                    (Sig::Values(a, b), Some((c, d))) if *a == c && *b == d => out.source = true,
                    _ => out.other = true,
                }
            }
        }
        Kind::IndexJoin(j) => {
            for pr in &j.probes {
                leaf(&pr.scan, out);
            }
            side_of(p, &n.children[0], v, out);
        }
        Kind::Join { .. } | Kind::Filter(_) | Kind::Sort(_) => {
            for c in &n.children {
                side_of(p, c, v, out);
            }
        }
        _ => {
            if n.vars.contains(&v) {
                out.other = true;
            }
        }
    }
}

/// Whether joins on `v` are estimated from probes before characteristic sets: when its
/// small input is a VALUES table or a pattern that the sets do not count (a constant
/// object, or `v` not its subject).
pub(super) fn first(ctx: &Ctx, v: VarId) -> bool {
    ctx.probes
        .lock()
        .as_ref()
        .and_then(|m| m.get(&v))
        .is_some_and(|p| p.first)
}

/// How plan `n` holds the leaves on `v`, when `v` was probed.
pub(super) fn side(ctx: &Ctx, n: &Node, v: VarId) -> Option<Side> {
    let probes = ctx.probes.lock();
    let p = probes.as_ref()?.get(&v)?;
    let mut s = Side::default();
    side_of(p, n, v, &mut s);
    Some(s)
}

/// The measurement for a join on `v` of plans holding the leaves `a` and `b`: when one
/// holds the small input and the other one probed pattern and no other leaf on `v`, the
/// pattern's measure and whether `a` is the side with the small input.
pub(super) fn applies(ctx: &Ctx, v: VarId, a: Side, b: Side) -> Option<(Measure, bool)> {
    let (src, tgt, a_src) = match (a.source, b.source) {
        (true, false) => (a, b, true),
        (false, true) => (b, a, false),
        _ => return None,
    };
    if tgt.other || !tgt.targets.is_power_of_two() {
        return None;
    }
    let t = tgt.targets.trailing_zeros() as usize;
    let probes = ctx.probes.lock();
    let p = probes.as_ref()?.get(&v)?;
    let mut m = p.targets.get(t)?.1;
    // A preceding spoke can select precisely the offered objects that have
    // high fanout on this one. Condition the mean on those surviving rows.
    if !src.other
        && src.targets != 0
        && let Some(counts) = p.fanouts.get(t)
    {
        let (mut rows, mut joined, mut hits, mut distinct) = (0.0, 0.0, 0.0, 0.0);
        for (i, &count) in counts.iter().enumerate() {
            let mut weight = 1.0;
            let mut prior = src.targets;
            while prior != 0 {
                let spoke = p.fanouts.get(prior.trailing_zeros() as usize)?;
                weight *= *spoke.get(i)? as f64;
                prior &= prior - 1;
            }
            if weight > 0.0 {
                rows += weight;
                joined += weight * count as f64;
                distinct += 1.0;
                hits += f64::from(count != 0);
            }
        }
        if rows > 0.0 && joined.is_finite() {
            m.m = joined / rows;
            m.f = hits / distinct;
            m.keys = distinct as u32;
        }
    }
    Some((m, a_src))
}

/// The estimated rows of a join of `s_est` rows holding the small input with `t_est`
/// rows holding a probed pattern measured as `m`.
#[inline]
pub(super) fn est(s_est: f64, t_est: f64, m: &Measure) -> f64 {
    let e = s_est * m.mean() * (t_est / m.rows.max(1.0));
    e.max(if s_est > 0.0 && t_est > 0.0 { 1.0 } else { 0.0 })
}

/// The distinct values of the join variable after such a join, from `ds` and `dt`.
#[inline]
pub(super) fn distinct(ds: f64, dt: f64, m: &Measure) -> f64 {
    (ds * m.share() * (dt / m.d.max(1.0)).min(1.0))
        .min(ds)
        .min(dt)
}

/// Exercise the metadata-only path on the multi-block characteristic-set fixture.
#[cfg(test)]
pub(super) fn check_block_sample(ctx: &Ctx) {
    use crate::index::Perm;
    let base = ctx.snap.perm(Perm::Spo);
    assert!(base.blocks.len() >= 4);
    let src = Node::leaf(
        Kind::Scan(ScanSpec {
            perm: Perm::Spo,
            prefix: vec![],
            cols: vec![(0, 0), (1, 1), (2, 2)],
            eqs: vec![],
            graph: super::plan::GraphFilter::Default,
            graph_col: 3,
            dedup: false,
            src: None,
        }),
        vec![0, 1, 2],
        base.rows as f64,
        String::new(),
    );
    let mut budget = Budget::default();
    budget.work.decodes = 0;
    budget.work.blocks = 2;
    budget.work.rows = 2;
    let (keys, complete) = source_values(ctx, &src, 0, &mut budget).unwrap().unwrap();
    assert!(!complete);
    let n = base.blocks.len();
    assert_eq!(
        keys,
        [
            Id(base.blocks[n / 4].first[0]),
            Id(base.blocks[3 * n / 4].first[0])
        ]
    );
    assert_eq!(
        (budget.work.rows, budget.work.blocks, budget.work.decodes),
        (0, 0, 0)
    );
    assert!(source_values(ctx, &src, 0, &mut budget).unwrap().is_none());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::index::{BLOCK_ROWS, Perm};
    use crate::io::{RdfFormat, Source};
    use crate::sparql::plan::GraphFilter;
    use crate::store::{Store, StoreOptions};

    #[test]
    fn probe_retention_admits_the_map_and_all_nested_buffers() {
        let probe = || VarProbe {
            source: Sig::Scan(vec![11, 22]),
            first: true,
            targets: vec![(vec![33, 44, 55], measurement(&[1, 2], true))],
            fanouts: vec![vec![1, 2]],
        };
        let nested =
            7 * size_of::<u64>() + size_of::<(Vec<ScanSig>, Measure)>() + size_of::<Vec<u64>>();
        assert_eq!(probe().heap_bytes(), nested as u64);
        let bytes = nested as u64 + super::super::set_table_bytes::<(VarId, VarProbe)>(4).unwrap();
        let store = Store::in_memory(StoreOptions::default());
        for room in [bytes - 1, bytes] {
            let mut ctx = Ctx::new(store.snapshot());
            ctx.mem_limit = ctx.live_bytes() + room;
            let before = ctx.live_bytes();
            let group = Group::start(&ctx).unwrap();
            group.retain(0, probe()).unwrap();
            assert_eq!(
                ctx.probes.lock().as_ref().unwrap().contains_key(&0),
                room == bytes
            );
            assert_eq!(
                ctx.live_bytes() - before,
                if room == bytes { bytes } else { 0 }
            );
            drop(group);
            assert!(ctx.probes.lock().is_none());
            assert_eq!(ctx.live_bytes(), before);
        }
    }

    #[test]
    fn wide_target_leaves_later_probes_and_large_source_samples_usable() {
        use std::fmt::Write;
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::new();
        for (p, blocks, stride) in [("source", 4, 1), ("wide", 9, 1), ("short", 1, BLOCK_ROWS)] {
            for i in 0..blocks * BLOCK_ROWS {
                writeln!(ttl, "<urn:s> <urn:{p}> {} .", i * stride).unwrap();
            }
        }
        store
            .load_base(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let ctx = Ctx::new(store.snapshot());
        let base = ctx.snap.perm(Perm::Pos);
        let scan = |p: &str, blocks: usize| {
            let prefix = vec![ctx.snap.lookup_iri(&format!("urn:{p}")).unwrap().0];
            let (lo, hi) = base.block_range(&prefix);
            assert_eq!(hi - lo, blocks);
            ScanSpec {
                perm: Perm::Pos,
                prefix,
                cols: vec![(1, 0), (2, 1)],
                eqs: vec![],
                graph: GraphFilter::Default,
                graph_col: 3,
                dedup: false,
                src: None,
            }
        };
        let leaf = |spec, blocks| {
            vec![Node::leaf(
                Kind::Scan(spec),
                vec![0, 1],
                (blocks * BLOCK_ROWS) as f64,
                String::new(),
            )]
        };
        let keys: Vec<_> = (0..9)
            .map(|i| Id::from_i64((i * BLOCK_ROWS) as i64).unwrap())
            .collect();
        let wide = scan("wide", 9);
        let short = scan("short", 1);
        let mut values = Table::new(vec![0]);
        for &id in &keys {
            values.push_row(&[id]);
        }
        let leaves = [
            vec![Node::leaf(
                Kind::Values(values),
                vec![0],
                keys.len() as f64,
                String::new(),
            )],
            leaf(wide.clone(), 9),
            leaf(short.clone(), 1),
        ];
        let mut budget = Budget::default();
        let probe = probe_var(&ctx, &leaves, 0, &mut budget, 0..leaves.len())
            .unwrap()
            .unwrap();
        assert_eq!(probe.targets.len(), 1);
        let (sigs, m) = &probe.targets[0];
        assert_eq!(sigs, &[scan_sig(&short).unwrap()]);
        assert_eq!(est(9.0, BLOCK_ROWS as f64, m), 9.0);
        assert_eq!(budget.work.blocks, 512 - keys.len());
        assert_eq!(budget.work.rows, 4 * MAX_ROWS - keys.len());
        assert_eq!(budget.pins.iter().flatten().count(), 1);
        // Seven interior slots remain. Eight new interior reads or three
        // filtered reads must each decline without consuming any of them.
        let before = budget.work;
        assert!(
            count_keys(&ctx, &wide, &keys[..8], &mut budget)
                .unwrap()
                .is_none()
        );
        let mut filtered = wide.clone();
        filtered.graph = GraphFilter::Named;
        assert!(
            count_keys(&ctx, &filtered, &keys[..3], &mut budget)
                .unwrap()
                .is_none()
        );
        assert!(budget.work == before);
        assert_eq!(budget.pins.iter().flatten().count(), 1);
        let (start, end) = base.block_range(&wide.prefix);
        assert!((start..end).all(|b| !ctx.snap.cache.has_cols(base, b, 1 << 1)));

        // A metadata sample alone is insufficient. The four sampled keys
        // must actually produce an estimate against four target blocks.
        let leaves = [leaf(scan("source", 4), 4), leaf(wide, 9)];
        let mut budget = Budget::default();
        let probe = probe_var(&ctx, &leaves, 0, &mut budget, 0..leaves.len())
            .unwrap()
            .unwrap();
        let m = &probe.targets[0].1;
        assert!(!m.complete);
        assert_eq!(m.keys, 4);
        let n = (4 * BLOCK_ROWS) as f64;
        assert_eq!(est(n, m.rows, m), n);
        assert_eq!(budget.pins.iter().flatten().count(), 4);
    }

    /// `rows` subjects of one object in the default graph, and a filtered scan of them:
    /// the removal of duplicates makes a count inspect each row.
    fn hot(rows: usize) -> (Store, ScanSpec, Id) {
        let store = Store::in_memory(StoreOptions::default());
        let ttl = (0..rows)
            .map(|i| format!("<urn:s{i}> <urn:p> <urn:hot> .\n"))
            .collect::<String>();
        store
            .load_base(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let spec = ScanSpec {
            perm: Perm::Pos,
            prefix: vec![snap.lookup_iri("urn:p").unwrap().0],
            cols: vec![(1, 0), (2, 1)],
            eqs: vec![],
            graph: GraphFilter::Default,
            graph_col: 3,
            dedup: true,
            src: None,
        };
        let key = snap.lookup_iri("urn:hot").unwrap();
        (store, spec, key)
    }

    #[test]
    fn a_filtered_target_over_the_row_budget_is_declined_before_any_read() {
        let (store, spec, key) = hot(BLOCK_ROWS + 10);
        let ctx = Ctx::new(store.snapshot());
        let base = ctx.snap.perm(Perm::Pos);
        assert_eq!(base.block_range(&[spec.prefix[0], key.0]), (0, 2));
        let mut budget = Budget::default();
        let before = budget.work;
        assert!(
            count_keys(&ctx, &spec, &[key], &mut budget)
                .unwrap()
                .is_none()
        );
        assert!(budget.work == before);
        assert!(budget.pins.iter().all(Option::is_none));
        // the subjects: a constant column, such as the object here, always counts as cached
        assert!((0..2).all(|b| !ctx.snap.cache.has_cols(base, b, 1 << 2)));
    }

    #[test]
    fn the_row_preflight_adds_up_the_pending_rows_of_every_key() {
        let (store, spec, _) = hot(1);
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:x> <urn:p> <urn:a>, <urn:b> . <urn:y> <urn:p> <urn:a>, <urn:b> }",
            &Default::default(),
        )
        .unwrap();
        let ctx = Ctx::new(store.snapshot());
        assert!(!ctx.snap.delta.is_empty());
        let keys = ["urn:a", "urn:b"].map(|n| ctx.snap.lookup_iri(n).unwrap());
        let mut budget = Budget::default();
        budget.work.rows = 3;
        let before = budget.work;
        assert!(
            count_keys(&ctx, &spec, &keys, &mut budget)
                .unwrap()
                .is_none()
        );
        assert!(budget.work == before);
        budget.work.rows = 4;
        assert_eq!(
            count_keys(&ctx, &spec, &keys, &mut budget)
                .unwrap()
                .unwrap(),
            [2, 2]
        );
        assert_eq!(budget.work.rows, 0);
    }

    #[test]
    fn cancellation_mid_sample_stops_the_read_and_keeps_no_partial_count() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (store, spec, key) = hot(4000);

        // a cancellation between two checks stops the sample at the next one
        let ctx = Ctx::new(store.snapshot());
        let mut budget = Budget::default();
        let prefix = [spec.prefix[0], key.0];
        let scan = PrefixScan::plan(&ctx, &spec, &prefix, &mut budget.work, None).unwrap();
        let mut seen = 0;
        let stopped = scan.visit(&ctx, &spec, &mut budget, |_| {
            seen += 1;
            if seen == 300 {
                ctx.cancel.store(true, Ordering::Relaxed);
            }
            true
        });
        assert!(matches!(stopped, Err(Error::Cancelled)));
        assert!((300..=300 + 256).contains(&seen), "{seen}");

        // Cancel the preparation of a group at each of its checks in turn. None of them
        // leaves a probe map or a charge behind. The snapshot may keep a count that had
        // finished before the cancellation, since it is exact, and never a partial one.
        // Each round loads its own store, so that no round reads what another cached.
        for n in 0.. {
            let (store, spec, key) = hot(4000);
            let mut values = Table::new(vec![0]);
            values.push_row(&[key]);
            let leaves = [
                vec![Node::leaf(
                    Kind::Values(values),
                    vec![0],
                    1.0,
                    String::new(),
                )],
                vec![Node::leaf(
                    Kind::Scan(spec),
                    vec![0, 1],
                    4000.0,
                    String::new(),
                )],
            ];
            let mut ctx = Ctx::new(store.snapshot());
            let checks = AtomicUsize::new(0);
            ctx.cancellation = Some(crate::task::Cancellation::from_check(move || {
                checks.fetch_add(1, Ordering::Relaxed) >= n
            }));
            let before = ctx.live_bytes();
            let prepared = prepare(&ctx, &leaves);
            let mut cached = 0;
            ctx.snap.counts.each_probed(|k, m| {
                assert_eq!((&*k.keys, &*m.counts), (&[key][..], &[4000][..]), "{n}");
                cached += 1;
            });
            match prepared {
                Err(e) => {
                    assert!(matches!(e, Error::Cancelled), "check {n}: {e}");
                    assert!(ctx.probes.lock().is_none(), "check {n}");
                    assert_eq!(ctx.live_bytes(), before, "check {n}");
                    // the 4000 rows alone take 15 checks, so no count has finished here
                    assert!(n >= 15 || cached == 0, "check {n}");
                }
                Ok(group) => {
                    assert!(group.is_some());
                    assert!(ctx.probes.lock().as_ref().unwrap().contains_key(&0));
                    assert_eq!(cached, 1);
                    assert!(n > 15, "{n}");
                    break;
                }
            }
        }
    }

    #[test]
    fn cached_counts_replay_budget_and_cannot_admit_an_extra_read() {
        let store = Store::in_memory(StoreOptions::default());
        let ttl = (0..100)
            .map(|i| format!("<urn:s> <urn:p> {i} .\n"))
            .collect::<String>();
        store
            .load_base(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let ctx = Ctx::new(store.snapshot());
        let mut spec = ScanSpec {
            perm: Perm::Pos,
            prefix: vec![ctx.snap.lookup_iri("urn:p").unwrap().0],
            cols: vec![(1, 0), (2, 1)],
            eqs: vec![],
            graph: GraphFilter::Default,
            graph_col: 3,
            dedup: false,
            src: None,
        };
        let keys = [Id::from_i64(3).unwrap(), Id::from_i64(6).unwrap()];
        let mut first = Budget::default();
        let mut replay = Budget::default();
        for b in [&mut first, &mut replay] {
            assert_eq!(
                target_counts(&ctx, &spec, &keys, b).unwrap().unwrap(),
                [1, 1]
            );
            assert_eq!(b.work.decodes, DECODES);
            assert_eq!(b.work.reads.iter().flatten().count(), 1);
            assert_eq!(b.work.blocks, 510);
        }
        assert!(first.pins.iter().any(Option::is_some));
        assert!(replay.pins.iter().all(Option::is_none));
        assert_eq!(
            count_keys(&ctx, &spec, &keys, &mut replay)
                .unwrap()
                .unwrap(),
            [1, 1]
        );
        assert_eq!(replay.work.reads, first.work.reads);
        let mut spent = Budget::default();
        spent.work.reads[DECODES..].fill(Some((Perm::Spo, 0, 1)));
        assert!(
            target_counts(&ctx, &spec, &keys, &mut spent)
                .unwrap()
                .is_none()
        );
        spec.graph = GraphFilter::Set((0..257).collect());
        assert!(scan_sig(&spec).is_none());
    }

    #[test]
    fn samples_count_only_matching_projected_rows_and_reject_partial_counts() {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load_base(&[Source::from_bytes(
                b"<urn:g> { <urn:a> <urn:p> <urn:a>, <urn:b> }
              <urn:h> { <urn:a> <urn:p> <urn:a>, <urn:c> }"
                    .to_vec(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();
        let ctx = Ctx::new(store.snapshot());
        let id = |name| ctx.snap.lookup_iri(name).unwrap();
        let mut scan = ScanSpec {
            perm: Perm::Pso,
            prefix: vec![id("urn:p").0],
            cols: vec![(1, 0), (2, 1)],
            eqs: vec![],
            graph: GraphFilter::All,
            graph_col: 3,
            dedup: true,
            src: None,
        };
        let keys = [id("urn:a"), id("urn:a")];
        let mut budget = Budget::default();
        budget.work.blocks = 20;
        budget.work.rows = 100;
        let mut count = |s: &ScanSpec| count_keys(&ctx, s, &keys, &mut budget).unwrap().unwrap();
        assert_eq!(count(&scan), [3, 3]);
        scan.graph = GraphFilter::One(id("urn:g").0);
        assert_eq!(count(&scan), [2, 2]);
        scan.eqs.push((1, 2));
        scan.cols.pop();
        assert_eq!(count(&scan), [1, 1]);
        scan.graph = GraphFilter::All;
        assert_eq!(count(&scan), [1, 1]);
        scan.dedup = false;
        assert_eq!(count(&scan), [2, 2]);
        budget.work.rows = 1;
        assert!(
            count_keys(&ctx, &scan, &keys, &mut budget)
                .unwrap()
                .is_none()
        );
        budget.work.blocks = 0;
        budget.work.rows = 100;
        assert!(
            count_keys(&ctx, &scan, &keys, &mut budget)
                .unwrap()
                .is_none()
        );
    }
}
