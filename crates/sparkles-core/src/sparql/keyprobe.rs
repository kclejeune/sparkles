//! Join estimates from probing a sample of the keys of a small input.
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
//! The values are counted in order, so each block of a pattern is read at most once, and
//! blocks wholly inside one value's range are counted from their metadata. The blocks to
//! read that the block cache does not hold count against a budget of [`DECODES`] per
//! group, so that planning decodes few blocks; a pattern that would exceed it is not
//! probed. A small pattern whose blocks the cache does not hold is not read for its
//! values at all: the query that plans with the other estimates reads them, and later
//! queries probe. Measurements are kept with the snapshot, so later queries at the same
//! commit reuse them.

use super::ctx::Ctx;
use super::plan::{Kind, Node, ScanSpec};
use super::table::{Table, VarId};
use crate::error::Result;
use crate::id::Id;
use crate::index::{Key, Perm, bound_cols, pad};
use crate::store::{Chunk, Delta, Snapshot};
use std::hash::{Hash, Hasher};

/// A triple pattern of at most this many rows is a small input.
const SOURCE_ROWS: f64 = 1024.0;
/// Rows of the small input whose values are probed at most.
const KEYS: usize = 32;
/// Blocks outside the block cache that the probes of a group may decode, at about 50 to
/// 200 µs each.
const DECODES: usize = 2;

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
    /// a VALUES table: its rows and three values of the variable's column
    Values(usize, [u64; 3]),
}

type ScanSig = (Perm, Vec<u64>, Vec<(usize, VarId)>);

fn scan_sig(s: &ScanSpec) -> ScanSig {
    (s.perm, s.prefix.clone(), s.cols.clone())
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
}

/// How a plan holds the leaves on a probed variable.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Side {
    /// it holds the small input
    pub source: bool,
    /// the probed pattern it holds, if one
    pub target: Option<u32>,
    /// it holds another leaf on the variable, or more than one probed pattern
    pub other: bool,
}

impl Side {
    pub(super) fn merge(self, o: Side) -> Side {
        Side {
            source: self.source || o.source,
            target: self.target.or(o.target),
            other: self.other || o.other || (self.target.is_some() && o.target.is_some()),
        }
    }
}

/// Find the small input of each variable that several inputs of a group bind, and probe
/// the group's other patterns on the variable with a sample of its values.
pub(super) fn prepare(ctx: &Ctx, leaves: &[Vec<Node>]) {
    if ctx.snap.derived_layer().is_some() {
        return;
    }
    let mut vars: Vec<VarId> = leaves.iter().flat_map(|l| l[0].vars.clone()).collect();
    vars.sort_unstable();
    let shared: Vec<VarId> = vars
        .chunk_by(|a, b| a == b)
        .filter(|c| c.len() > 1)
        .map(|c| c[0])
        .collect();
    let mut budget = DECODES;
    for v in shared {
        if ctx.probes.lock().contains_key(&v) {
            continue;
        }
        match probe_var(ctx, leaves, v, &mut budget) {
            Ok(Some(p)) => {
                ctx.probes.lock().insert(v, p);
            }
            Ok(None) => {}
            Err(e) => {
                tracing::debug!(target: "sparkles::sparql::keyprobe", "no key probes for ?{}: {e}", ctx.var_name(v))
            }
        }
    }
}

/// The values of `v` in the small input `src`, with their rows: from a VALUES table or
/// read from the pattern's scan, and whether they are all of its values. A scan stops
/// reading at four times the rows of a small input, so a pattern estimated too small
/// gives the values of its first rows only.
fn source_values(ctx: &Ctx, src: &Node, v: VarId) -> Result<Option<(Vec<Id>, bool)>> {
    let mut read_all = true;
    let mut vals: Vec<Id> = match &src.kind {
        Kind::Values(t) => {
            let Some(c) = t.col_of(v) else {
                return Ok(None);
            };
            t.cols[c]
                .iter()
                .copied()
                .filter(|id| !id.is_undef())
                .collect()
        }
        Kind::Scan(spec) => {
            let Some(&(kc, _)) = spec.cols.iter().find(|(_, x)| *x == v) else {
                return Ok(None);
            };
            let (lo, hi) = (pad(&spec.prefix, 0), pad(&spec.prefix, u64::MAX));
            let mut mask = 1 << kc;
            for &(a, b) in &spec.eqs {
                mask |= 1 << a | 1 << b;
            }
            if spec.graph != super::plan::GraphFilter::All {
                mask |= 1 << spec.graph_col;
            }
            // a pattern whose blocks are not cached yet is left to a later query, after
            // this one has read them (the columns of the range are read only for the
            // blocks at its ends)
            let base = ctx.snap.perm(spec.perm);
            let (b0, b1) = base.key_block_range(&lo, &hi);
            let bounds = bound_cols(&lo, &hi);
            if (b0..b1).any(|b| {
                let m = &base.blocks[b];
                let whole = m.first >= lo && m.last <= hi;
                !ctx.snap
                    .cache
                    .has_cols(base, b, if whole { mask } else { mask | bounds })
            }) {
                return Ok(None);
            }
            let limit = 4 * SOURCE_ROWS as usize;
            let mut out = Vec::new();
            let keep = |k: &Key| {
                spec.graph.accepts(k[spec.graph_col]) && spec.eqs.iter().all(|&(a, b)| k[a] == k[b])
            };
            ctx.snap.scan_between_cols(spec.perm, lo, hi, mask, |c| {
                match c {
                    Chunk::Block(b, s, e) => {
                        for i in s..e {
                            let k = b.key(i);
                            if keep(&k) {
                                out.push(Id(k[kc]));
                            }
                        }
                    }
                    Chunk::Row(k) => {
                        if keep(&k) {
                            out.push(Id(k[kc]));
                        }
                    }
                }
                let more = out.len() < limit;
                read_all &= more;
                Ok(more)
            })?;
            out
        }
        _ => return Ok(None),
    };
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
    budget: &mut usize,
) -> Result<Option<VarProbe>> {
    // the small input: the VALUES table or the pattern of fewest rows that always binds v
    let small = leaves
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            let n = &l[0];
            n.certain.contains(&v)
                && match &n.kind {
                    Kind::Values(_) => true,
                    Kind::Scan(_) => n.est <= SOURCE_ROWS,
                    _ => false,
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
        Kind::Scan(_) => Sig::Scan(
            leaves[si]
                .iter()
                .filter_map(|o| match &o.kind {
                    Kind::Scan(s) => Some(scan_sig(s)),
                    _ => None,
                })
                .collect(),
        ),
        _ => return Ok(None),
    };
    let Some((vals, read_all)) = source_values(ctx, src, v)? else {
        return Ok(None);
    };
    // rows of the small input spread over its values in order
    let k = KEYS.min(vals.len());
    let keys: Vec<Id> = (0..k)
        .map(|i| vals[(2 * i + 1) * vals.len() / (2 * k)])
        .collect();
    let complete = covers_every_value(&vals, &keys, read_all);
    let mut targets = Vec::new();
    for (i, opts) in leaves.iter().enumerate() {
        if i == si || !opts[0].vars.contains(&v) {
            continue;
        }
        // an access path sorted on v, read for one value of it by its key prefix
        let Some(spec) = opts.iter().find_map(|o| match &o.kind {
            Kind::Scan(s) if s.cols.first().is_some_and(|c| c.1 == v) && s.eqs.is_empty() => {
                Some(s)
            }
            _ => None,
        }) else {
            continue;
        };
        if let Some(m) = measure(ctx, spec, &keys, complete, budget)? {
            let sigs = opts
                .iter()
                .filter_map(|o| match &o.kind {
                    Kind::Scan(s) => Some(scan_sig(s)),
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
    }
    if targets.is_empty() {
        return Ok(None);
    }
    let first = !matches!(&src.kind, Kind::Scan(s) if super::charsets::is_star(ctx, s, v));
    Ok(Some(VarProbe {
        source,
        first,
        targets,
    }))
}

/// Count the rows of the pattern `spec` (sorted on the probed variable) for each of
/// `keys`, within the `budget` of blocks to decode.
fn measure(
    ctx: &Ctx,
    spec: &ScanSpec,
    keys: &[Id],
    complete: bool,
    budget: &mut usize,
) -> Result<Option<Measure>> {
    // the pattern's range and the values probed decide the measure
    let mut h = rustc_hash::FxHasher::default();
    keys.hash(&mut h);
    let key = format!(
        "probe|{}|{:?}|{:?}|{}|{:x}|{}",
        spec.perm.name(),
        spec.prefix,
        spec.graph,
        keys.len(),
        h.finish(),
        complete
    );
    if let Some(m) = ctx.snap.counts.probed(&key) {
        return Ok(m);
    }
    let Some(counts) = count_keys(&ctx.snap, spec, keys, budget)? else {
        // too many blocks to decode now; they may be cached for a later query
        return Ok(None);
    };
    let n = counts.len() as f64;
    let m = Some(Measure {
        m: counts.iter().sum::<u64>() as f64 / n,
        f: counts.iter().filter(|&&c| c > 0).count() as f64 / n,
        rows: 0.0,
        d: 0.0,
        keys: counts.len() as u32,
        complete,
    });
    ctx.snap.counts.set_probed(key, m);
    Ok(m)
}

/// The rows of the pattern `spec` (sorted on the probed variable) for each of the sorted
/// `keys`, reading each block of the pattern at most once and counting the blocks wholly
/// inside a key's range from their metadata. `None`, before anything is read, when the
/// blocks to read that the cache does not hold are more than `budget`, which the ones
/// read are taken from.
fn count_keys(
    snap: &Snapshot,
    spec: &ScanSpec,
    keys: &[Id],
    budget: &mut usize,
) -> Result<Option<Vec<u64>>> {
    let base = snap.perm(spec.perm);
    let pi = spec.perm.index();
    let mut prefix = spec.prefix.clone();
    prefix.push(0);
    let delta = Delta::count_prefix(&snap.delta.ins[pi], &spec.prefix) > 0
        || Delta::count_prefix(&snap.delta.del[pi], &spec.prefix) > 0;
    // the key column, the one after the pattern's constants
    let kc = spec.prefix.len();
    let (plo, phi) = (pad(&spec.prefix, 0), pad(&spec.prefix, u64::MAX));
    // the blocks to read for each key, with the columns to read: within the pattern's
    // range the constants are the same in every row and only the key column is read,
    // which the scans and joins of the pattern read too
    let reads = |k: Id, prefix: &mut Vec<u64>| {
        *prefix.last_mut().unwrap() = k.0;
        let (lo, hi) = (pad(prefix, 0), pad(prefix, u64::MAX));
        let (b0, b1) = base.key_block_range(&lo, &hi);
        (b0..b1).filter_map(move |b| {
            let m = &base.blocks[b];
            if m.first >= lo && m.last <= hi {
                return None;
            }
            let inside = m.first >= plo && m.last <= phi;
            Some((
                b,
                inside,
                if inside {
                    1 << kc
                } else {
                    bound_cols(&lo, &hi)
                },
            ))
        })
    };
    // first, from the metadata alone, whether the blocks outside the cache fit the budget
    let mut cold: Vec<usize> = Vec::new();
    for &k in keys {
        for (b, _, mask) in reads(k, &mut prefix) {
            if !cold.contains(&b) && !snap.cache.has_cols(base, b, mask) {
                cold.push(b);
            }
        }
    }
    if cold.len() > *budget {
        return Ok(None);
    }
    *budget -= cold.len();
    let mut cur: Option<(usize, crate::index::Block)> = None;
    let mut out = Vec::with_capacity(keys.len());
    for &k in keys {
        *prefix.last_mut().unwrap() = k.0;
        let (lo, hi) = (pad(&prefix, 0), pad(&prefix, u64::MAX));
        let (b0, b1) = base.key_block_range(&lo, &hi);
        let mut c = 0u64;
        for b in b0..b1 {
            let m = &base.blocks[b];
            if m.first >= lo && m.last <= hi {
                c += m.rows as u64;
                continue;
            }
            let inside = m.first >= plo && m.last <= phi;
            let mask = if inside {
                1 << kc
            } else {
                bound_cols(&lo, &hi)
            };
            if cur.as_ref().is_none_or(|x| x.0 != b) {
                cur = Some((b, snap.cache.get_cols(base, b, mask)?));
            }
            let blk = &cur.as_ref().unwrap().1;
            c += if inside {
                let col = &blk.cols[kc];
                let s = col.partition_point(|&x| x < k.0);
                (col[s..].partition_point(|&x| x == k.0)) as u64
            } else {
                let (s, e) = blk.key_range(&lo, &hi);
                (e - s) as u64
            };
        }
        if delta {
            // the updates since the base was built, counted exactly
            c = snap.count(spec.perm, &prefix)?;
        }
        out.push(c);
    }
    Ok(Some(out))
}

/// How plan `n` holds the leaves on `v`, the variable of `p`.
fn side_of(p: &VarProbe, n: &Node, v: VarId, out: &mut Side) {
    let leaf = |spec: &ScanSpec, out: &mut Side| {
        if !spec.cols.iter().any(|c| c.1 == v) {
            return;
        }
        let sig = scan_sig(spec);
        if matches!(&p.source, Sig::Scan(s) if s.contains(&sig)) {
            out.source = true;
        } else if let Some(t) = p.targets.iter().position(|(s, _)| s.contains(&sig)) {
            *out = out.merge(Side {
                target: Some(t as u32),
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
    ctx.probes.lock().get(&v).is_some_and(|p| p.first)
}

/// How plan `n` holds the leaves on `v`, when `v` was probed.
pub(super) fn side(ctx: &Ctx, n: &Node, v: VarId) -> Option<Side> {
    let probes = ctx.probes.lock();
    let p = probes.get(&v)?;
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
    let _ = src;
    if tgt.other {
        return None;
    }
    let t = tgt.target?;
    let probes = ctx.probes.lock();
    Some((probes.get(&v)?.targets[t as usize].1, a_src))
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
