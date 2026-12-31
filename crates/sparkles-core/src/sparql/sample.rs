//! FILTER selectivity measured on a sample of the index.
//!
//! Without better knowledge the planner assumes that a FILTER conjunct keeps 30% of its
//! input. A conjunct whose variables are all bound by one triple pattern of its group is
//! instead tested on a sample of that pattern's rows, and the share of the sample it
//! keeps becomes its selectivity. The sample is read from the sorted index:
//!
//! * A pattern of at most [`WHOLE_RANGE`] rows, or in at most [`SAMPLE_BLOCKS`] blocks
//!   ([`SORTED_BLOCKS`] when it is sorted on the conjunct's variable, see below), is
//!   read whole with the snapshot's delta merged in, and [`SAMPLE_ROWS`] rows spread over
//!   it are tested.
//! * A larger pattern is sampled per block. The first and last keys of its blocks, which
//!   the block metadata holds in memory, cost nothing to read. When they are fewer than
//!   half of [`SAMPLE_ROWS`], one or two blocks are decoded as well, preferably ones the
//!   block cache holds, and give [`DECODED_ROWS`] rows each. The delta is left out, which
//!   only matters for an estimate when it is large next to the base.
//!
//! Rows are taken at a position within each equal share of a range that a hash picks, so
//! that a sample does not fall into step with values that repeat at a fixed distance.
//!
//! The pattern is read from a permutation sorted on another variable when it has one.
//! Its rows then hold the conjunct's values in no particular order, and every sampled row
//! counts the same. A pattern sorted on the conjunct's variable holds a narrow slice of
//! its values per block, so each block's rows count in proportion to the block's size. A
//! conjunct that keeps no sampled row is taken to keep half a row of the sample.
//!
//! Selectivities are kept with the snapshot, under the pattern and the conjunct's text,
//! so later queries at the same commit reuse them. Within one query they are kept by the
//! conjunct's text (see [`Ctx::sampled`]), so that every plan the join ordering compares
//! sees the same estimate for a conjunct.

use super::ctx::{Charge, Ctx};
use super::expr::Expr;
use super::plan::{Kind, Node, ScanSpec};
use super::table::{Table, VarId};
use crate::error::Result;
use crate::id::{Id, Tag};
use crate::index::{ColMask, Key, bound_cols, pad};
use crate::store::{Chunk, Snapshot};

/// A FILTER conjunct's selectivity measured on a sample of `rows` rows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sampled {
    pub sel: f64,
    pub rows: u32,
}

/// Rows a sample of a small pattern tests at most.
const SAMPLE_ROWS: usize = 256;
/// Blocks a sample decodes at most, except a sorted pattern read whole (see
/// [`SORTED_BLOCKS`]). Decoding a column of a block takes 150 to 250 µs when its pages are
/// in memory, as long as planning a typical query.
const SAMPLE_BLOCKS: usize = 2;
/// A pattern sorted on the filtered variable in at most this many blocks is read whole:
/// its blocks hold narrow slices of the values, which their first and last keys alone
/// would place too coarsely.
const SORTED_BLOCKS: usize = 4;
/// The blocks of a larger pattern whose first and last keys, which the block metadata
/// holds in memory, join its sample, at most.
const STRATA: usize = SAMPLE_ROWS / 2;
/// Rows taken from each decoded block of a larger pattern.
const DECODED_ROWS: usize = 128;
/// A pattern with at most this many rows is read whole.
const WHOLE_RANGE: u64 = 4096;

/// Keep bounds on a single variable as one sample and one
/// selectivity throughout join ordering. Matching both bounds can be far
/// rarer than the product of the two marginal probabilities. Only group
/// runs of simple comparisons, without moving any function calls.
pub(super) fn pair_bounds(filters: &mut Vec<Expr>) {
    fn key(expr: &Expr) -> Option<VarId> {
        let Expr::Cmp(a, b, _) = expr else {
            return None;
        };
        match (&**a, &**b) {
            (Expr::Var(v), Expr::Lit(..) | Expr::Const(_))
            | (Expr::Lit(..) | Expr::Const(_), Expr::Var(v)) => Some(*v),
            _ => None,
        }
    }
    fn conjunction(es: &mut [Expr], v: VarId) -> Expr {
        if es.len() == 1 {
            return std::mem::replace(&mut es[0], Expr::Var(v));
        }
        let (a, b) = es.split_at_mut(es.len() / 2);
        Expr::And(Box::new(conjunction(a, v)), Box::new(conjunction(b, v)))
    }
    let mut write = 0;
    let mut start = 0;
    while start < filters.len() {
        if key(&filters[start]).is_none() {
            filters.swap(write, start);
            start += 1;
            write += 1;
            continue;
        };
        let mut stop = start + 1;
        while stop < filters.len() && key(&filters[stop]).is_some() {
            stop += 1;
        }
        // Preserve the common case's order. Interleaved lower and upper
        // bounds on different columns need grouping before they are sampled.
        if stop - start > 2 {
            filters[start..stop].sort_unstable_by_key(key);
        }
        while start < stop {
            let v = key(&filters[start]).expect("run of simple comparisons");
            let mut end = start + 1;
            while end < stop && key(&filters[end]) == Some(v) {
                end += 1;
            }
            filters[write] = conjunction(&mut filters[start..end], v);
            write += 1;
            start = end;
        }
    }
    filters.truncate(write);
}

/// Measure the selectivity of the conjuncts in `filters` that one triple pattern of the
/// group binds (`leaves` are the patterns' access paths), keeping it in the query's
/// context for the planner.
pub(super) fn prepare(
    ctx: &Ctx,
    leaves: &[Vec<Node>],
    filters: &[Expr],
    budget: Option<&Charge<'_>>,
) -> Result<()> {
    ctx.check()?;
    if ctx.snap.derived_layer().is_some() || leaves.iter().any(|l| matches!(l[0].kind, Kind::Empty))
    {
        return Ok(());
    }
    for f in filters {
        ctx.check()?;
        if super::exprcache::impurity(f).is_some() {
            continue;
        }
        // A single scan binds at most the four quad columns. Deduplicate while
        // visiting the expression so repeated occurrences do not allocate.
        let mut vars = [0; 4];
        let mut len = 0;
        let visit = f.visit_vars(&mut |v| -> std::result::Result<(), ()> {
            if !vars[..len].contains(&v) {
                *vars.get_mut(len).ok_or(())? = v;
                len += 1;
            }
            Ok(())
        });
        if visit.is_err() || len == 0 {
            continue;
        }
        let vars = &mut vars[..len];
        vars.sort_unstable();
        // The smallest pattern binding every variable of the conjunct.
        let Some(opts) = leaves
            .iter()
            .filter(|l| {
                matches!(l[0].kind, Kind::Scan(_)) && vars.iter().all(|v| l[0].vars.contains(v))
            })
            .min_by(|a, b| a[0].est.total_cmp(&b[0].est))
        else {
            continue;
        };
        // Read sorted on another variable when the pattern has one.
        let spec = opts
            .iter()
            .filter_map(|o| match &o.kind {
                Kind::Scan(s) => Some(s),
                _ => None,
            })
            .min_by_key(|s| s.cols.first().is_some_and(|(_, v)| vars.contains(v)));
        let Some(spec) = spec else { continue };
        let scratch = budget.map(Charge::part);
        if let Some(held) = &scratch {
            let Ok(text) = f.description_bytes(ctx) else {
                continue;
            };
            let names = {
                let names = ctx.var_names.read();
                vars.iter().map(|&v| names[v as usize].len()).sum::<usize>()
            };
            // The filter text grows as it is written. While it is live the
            // snapshot cache lookup also formats the scan and the same text.
            let workspace = text
                .saturating_add(names)
                .saturating_add(512)
                .saturating_mul(6);
            if held.add(workspace as u64).is_err() {
                continue;
            }
        }
        let text = f.display(ctx);
        if ctx.sampled(&text).is_some() {
            continue;
        }
        let Some(cols) = vars
            .iter()
            .map(|v| spec.cols.iter().find(|(_, x)| x == v).copied())
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let key = sample_key(ctx, spec, &cols, &text);
        if let Some(s) = ctx.snap.counts.sampled(&key) {
            ctx.check()?;
            ctx.set_sampled(scratch, text, s);
            continue;
        }
        match ctx.with_sampling_trial(|trial| selectivity(trial, spec, f, vars, &cols)) {
            Ok(Some(s)) => {
                ctx.snap.counts.set_sampled(key, s);
                ctx.set_sampled(scratch, text, s);
            }
            Ok(None) => {}
            Err(e) => {
                ctx.check()?;
                tracing::debug!(target: "sparkles::sparql::sample", "no sampled selectivity for {text}: {e}");
                if matches!(
                    e,
                    crate::error::Error::Cancelled | crate::error::Error::Timeout
                ) {
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}

fn sample_key(ctx: &Ctx, spec: &ScanSpec, cols: &[(usize, VarId)], text: &str) -> String {
    format!(
        "{}|{:?}|{:?}|{:?}|{}|{}",
        spec.perm.name(),
        spec.prefix,
        spec.eqs,
        spec.graph,
        cols.iter()
            .map(|(kc, v)| format!("{kc}={}", ctx.var_name(*v)))
            .collect::<Vec<_>>()
            .join(","),
        text
    )
}

/// Measure the selectivity of `f` on a sample of the rows of `spec`.
fn selectivity(
    ctx: &Ctx,
    spec: &ScanSpec,
    f: &Expr,
    vars: &[VarId],
    cols: &[(usize, VarId)],
) -> Result<Option<Sampled>> {
    let mut mask: ColMask = 0;
    for &(kc, _) in cols {
        mask |= 1 << kc;
    }
    for &(a, b) in &spec.eqs {
        mask |= 1 << a | 1 << b;
    }
    if spec.graph != super::plan::GraphFilter::All {
        mask |= 1 << spec.graph_col;
    }
    // a scan sorted on another variable holds the conjunct's values in no particular
    // order, so every sampled row counts the same; one sorted on them holds a narrow
    // slice of them per block, so each block counts by its rows
    let pooled = spec.cols.first().is_some_and(|(_, v)| !vars.contains(v));
    let rows = sample(&ctx.snap, spec, mask, pooled)?;
    let rows: Vec<(Key, f64)> = rows
        .into_iter()
        .filter(|(k, _)| {
            spec.graph.accepts(k[spec.graph_col]) && spec.eqs.iter().all(|&(a, b)| k[a] == k[b])
        })
        .collect();
    if rows.is_empty() {
        return Ok(None);
    }
    let pass = test(ctx, &rows, cols, f)?;
    let total: f64 = rows.iter().map(|(_, w)| w).sum();
    let kept: f64 = rows
        .iter()
        .zip(&pass)
        .filter(|(_, p)| **p)
        .map(|((_, w), _)| w)
        .sum();
    let n = rows.len();
    let sel = if kept > 0.0 {
        (kept / total).min(1.0)
    } else {
        0.5 / n as f64
    };
    Ok(Some(Sampled {
        sel,
        rows: n as u32,
    }))
}

/// Whether each sampled row passes `f`, whose variables are in the key columns `cols`.
fn test(ctx: &Ctx, rows: &[(Key, f64)], cols: &[(usize, VarId)], f: &Expr) -> Result<Vec<bool>> {
    let exprs = std::slice::from_ref(f);
    if let [(kc, v)] = cols {
        // once per distinct value, on vocabulary keys where the conjunct allows it
        let mut uniq: Vec<Id> = rows.iter().map(|(k, _)| Id(k[*kc])).collect();
        uniq.sort_unstable();
        uniq.dedup();
        // Sampled values are scattered even when the eventual scan is dense.
        // Overlap their cold vocabulary reads instead of faulting once per value.
        let vocab = &ctx.snap.generation.vocab;
        let mut ranks = [0; SAMPLE_ROWS];
        for chunk in uniq.chunks(SAMPLE_ROWS) {
            let mut n = 0;
            for &id in chunk {
                if id.tag() == Tag::Vocab {
                    ranks[n] = vocab.rank_or_end(id).0;
                    n += 1;
                }
            }
            vocab.prefetch_values(&ranks[..n]);
        }
        let (hit, _) = super::exprcache::filter_values(ctx, &uniq, *v, exprs)?;
        return Ok(rows
            .iter()
            .map(|(k, _)| hit[uniq.binary_search(&Id(k[*kc])).unwrap_or(0)])
            .collect());
    }
    let mut t = Table::new(cols.iter().map(|(_, v)| *v).collect());
    for (k, _) in rows {
        let row: Vec<Id> = cols.iter().map(|(kc, _)| Id(k[*kc])).collect();
        t.push_row(&row);
    }
    super::exec::filter_mask(ctx, &t, exprs)
}

/// Rows of the scan `spec` spread over its range, each with the number of rows it stands
/// for, or with the same weight when `pooled`. Only the key columns in `mask` (and those
/// of the range) are certain to be read; the others may read as 0.
fn sample(
    snap: &Snapshot,
    spec: &ScanSpec,
    mask: ColMask,
    pooled: bool,
) -> Result<Vec<(Key, f64)>> {
    let (lo, hi) = (pad(&spec.prefix, 0), pad(&spec.prefix, u64::MAX));
    let base = snap.perm(spec.perm);
    let (b0, b1) = base.key_block_range(&lo, &hi);
    let read_whole = if pooled { SAMPLE_BLOCKS } else { SORTED_BLOCKS };
    if b1 - b0 <= read_whole || snap.estimate(spec.perm, &spec.prefix) <= WHOLE_RANGE {
        return whole(snap, spec, mask | bound_cols(&lo, &hi));
    }
    // the strata: every block of the range, or STRATA of them evenly spread
    let nb = b1 - b0;
    let strata: Vec<usize> = if nb <= STRATA {
        (b0..b1).collect()
    } else {
        (0..STRATA)
            .map(|i| b0 + (2 * i + 1) * nb / (2 * STRATA))
            .collect()
    };
    let scale = nb as f64 / strata.len() as f64;
    let inside = |k: &Key| *k >= lo && *k <= hi;
    let free = strata
        .iter()
        .map(|&b| {
            let m = &base.blocks[b];
            usize::from(inside(&m.first)) + usize::from(inside(&m.last) && m.last != m.first)
        })
        .sum::<usize>();
    // blocks inside the range to decode, preferring ones the cache holds
    let want = if free >= SAMPLE_ROWS / 2 {
        0
    } else if free >= SAMPLE_ROWS / 4 {
        1
    } else {
        SAMPLE_BLOCKS
    };
    let interior: Vec<usize> = strata
        .iter()
        .copied()
        .filter(|&b| inside(&base.blocks[b].first) && inside(&base.blocks[b].last))
        .collect();
    let mut decode: Vec<usize> = interior
        .iter()
        .copied()
        .filter(|&b| snap.cache.has_cols(base, b, mask))
        .take(want)
        .collect();
    for i in 0..want {
        if decode.len() >= want || interior.is_empty() {
            break;
        }
        let b = interior[(2 * i + 1) * interior.len() / (2 * want)];
        if !decode.contains(&b) {
            decode.push(b);
        }
    }
    let mut out = Vec::with_capacity(free + decode.len() * DECODED_ROWS);
    for &b in &strata {
        let m = &base.blocks[b];
        // a block at the range's ends holds some rows outside it
        let rows = if inside(&m.first) && inside(&m.last) {
            m.rows as f64
        } else {
            m.rows as f64 / 2.0
        } * scale;
        let weight = |n: usize| if pooled { 1.0 } else { rows / n as f64 };
        if decode.contains(&b) {
            let blk = snap.cache.get_cols(base, b, mask)?;
            let k = DECODED_ROWS.min(blk.len());
            for i in 0..k {
                out.push((blk.key(spot(i, k, blk.len(), b as u64)), weight(k)));
            }
            continue;
        }
        let keys: Vec<Key> = [m.first, m.last]
            .into_iter()
            .filter(inside)
            .collect::<Vec<_>>();
        let keys = if keys.len() == 2 && keys[0] == keys[1] {
            &keys[..1]
        } else {
            &keys[..]
        };
        for &k in keys {
            out.push((k, weight(keys.len())));
        }
    }
    Ok(out)
}

/// The row of `n` that stands for the `i`-th of `k` equal shares of them: a position in
/// the share picked by a hash of `i` and `seed`, so that a sample does not fall into step
/// with values that repeat at a fixed distance, yet is the same in every run.
fn spot(i: usize, k: usize, n: usize, seed: u64) -> usize {
    let (lo, hi) = (i * n / k, (i + 1) * n / k);
    let mut x = (seed << 32 ^ i as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    lo + (x % (hi - lo).max(1) as u64) as usize
}

/// Up to [`SAMPLE_ROWS`] rows of a small scan spread over it, read whole with the delta.
fn whole(snap: &Snapshot, spec: &ScanSpec, mask: ColMask) -> Result<Vec<(Key, f64)>> {
    let n = snap.count(spec.perm, &spec.prefix)? as usize;
    if n == 0 {
        return Ok(Vec::new());
    }
    let k = SAMPLE_ROWS.min(n);
    let w = n as f64 / k as f64;
    let pos = |i: usize| spot(i, k, n, 0);
    let (lo, hi) = (pad(&spec.prefix, 0), pad(&spec.prefix, u64::MAX));
    let mut out = Vec::with_capacity(k);
    let mut row = 0;
    snap.scan_between_cols(spec.perm, lo, hi, mask, |c| {
        match c {
            Chunk::Block(b, s, e) => {
                while out.len() < k && pos(out.len()) < row + (e - s) {
                    out.push((b.key(s + pos(out.len()) - row), w));
                }
                row += e - s;
            }
            Chunk::Row(key) => {
                if out.len() < k && pos(out.len()) == row {
                    out.push((key, w));
                }
                row += 1;
            }
        }
        Ok(out.len() < k)
    })?;
    Ok(out)
}

/// The planner multiplies samples of distinct filter expressions. Paired
/// bounds contribute their joint sample once. Unsampled expressions use
/// [`FILTER_SELECTIVITY`](super::plan::FILTER_SELECTIVITY) for each of the others.
pub(super) fn combine(sampled: impl IntoIterator<Item = Option<f64>>) -> f64 {
    let (mut p, mut n) = (1.0, 0);
    for s in sampled {
        match s {
            Some(s) => p *= s,
            None => n += 1,
        }
    }
    p * super::plan::FILTER_SELECTIVITY.powi(n)
}

/// A note for EXPLAIN on the selectivity of conjuncts of which at least one was sampled.
pub(super) fn note(sampled: &[Option<Sampled>]) -> Option<String> {
    if sampled.iter().all(Option::is_none) {
        return None;
    }
    let parts: Vec<String> = sampled
        .iter()
        .map(|s| match s {
            Some(s) => format!("{} of {} sampled rows", round(s.sel), s.rows),
            None => format!("{} assumed", super::plan::FILTER_SELECTIVITY),
        })
        .collect();
    Some(format!("[selectivity {}]", parts.join(" × ")))
}

/// A selectivity with three significant digits.
fn round(x: f64) -> String {
    if x >= 0.1 || x <= 0.0 {
        format!("{x:.3}")
    } else {
        let digits = (-x.log10()).ceil() as usize + 2;
        format!("{x:.digits$}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{G, O, Perm};
    use crate::io::{RdfFormat, Source};
    use crate::store::{Store, StoreOptions};
    use oxrdf::{Literal, NamedNode, Term};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn fixture() -> (Ctx, ScanSpec, VarId) {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s> <urn:p> \"v\" .".to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let ctx = Ctx::new(store.snapshot());
        let v = ctx.var("v");
        let pred = ctx
            .snap
            .lookup_term(&Term::NamedNode(NamedNode::new_unchecked("urn:p")))
            .unwrap();
        let col = |c| Perm::Pos.order().iter().position(|&x| x == c).unwrap();
        let scan = ScanSpec {
            perm: Perm::Pos,
            prefix: vec![pred.0],
            cols: vec![(col(O), v)],
            eqs: Vec::new(),
            graph: super::super::plan::GraphFilter::Default,
            graph_col: col(G),
            dedup: false,
            src: None,
        };
        (ctx, scan, v)
    }

    #[test]
    fn same_variable_bounds_are_tested_on_the_same_rows() {
        use super::super::expr::CmpOp;
        let (_, mut scan, v) = fixture();
        let store = Store::in_memory(StoreOptions::default());
        let data: String = (0..100)
            .map(|i| format!("<urn:s{i}> <urn:p> {i} .\n"))
            .collect();
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let ctx = Ctx::new(store.snapshot());
        assert_eq!(ctx.var("v"), v);
        scan.prefix[0] = ctx.snap.lookup_iri("urn:p").unwrap().0;
        let cmp = |op, i| {
            Expr::Cmp(
                Box::new(Expr::Var(v)),
                Box::new(Expr::Const(Id::from_i64(i).unwrap())),
                op,
            )
        };
        let mut filters = vec![cmp(CmpOp::Ge, 49), cmp(CmpOp::Lt, 51)];
        pair_bounds(&mut filters);
        assert_eq!(filters.len(), 1);
        let leaves = [vec![Node::leaf(
            Kind::Scan(scan),
            vec![v],
            100.0,
            String::new(),
        )]];
        prepare(&ctx, &leaves, &filters, None).unwrap();
        assert_eq!(ctx.sampled(&filters[0].display(&ctx)).unwrap().sel, 0.02);
    }

    #[test]
    fn snapshot_filter_sample_hit_does_not_open_a_trial() {
        let (ctx, scan, v) = fixture();
        let leaves = [vec![Node::leaf(
            Kind::Scan(scan),
            vec![v],
            1.0,
            String::new(),
        )]];
        let filter = Expr::Bound(v);
        let text = filter.display(&ctx);
        prepare(&ctx, &leaves, std::slice::from_ref(&filter), None).unwrap();
        let cached = ctx.sampled(&text).expect("pure FILTER was sampled");

        let mut next = Ctx::new(ctx.snap.clone());
        assert_eq!(next.var("v"), v);
        const SETUP: usize = 256 * 1024;
        next.var(&"padding".repeat(SETUP / 7));
        next.mem_limit = 16 * 1024;
        let peak = crate::test_alloc::record_peak_live(|| {
            prepare(&next, &leaves, std::slice::from_ref(&filter), None).unwrap();
        });
        assert_eq!(next.sampled(&text), Some(cached));
        assert!(peak < SETUP / 2, "cache hit allocated {peak} bytes");
        let miss = Expr::Not(Box::new(filter));
        let text = miss.display(&next);
        prepare(&next, &leaves, &[miss], None).unwrap();
        assert_eq!(next.sampled(&text), None);
    }

    #[test]
    fn registered_filter_is_ineligible_for_sampling() {
        use super::super::expr::Func;
        use super::super::extensions::{ScalarContext, ScalarDescriptor};

        let (ctx, scan, v) = fixture();
        let calls = Arc::new(AtomicUsize::new(0));
        let output = calls.clone();
        let descriptor = ScalarDescriptor::new(
            "urn:registered",
            1..=1,
            move |_: &ScalarContext<'_>, _: &[Term]| {
                output.fetch_add(1, Ordering::Relaxed);
                Ok(Term::Literal(Literal::from(true)))
            },
        )
        .unwrap();
        let filter = Expr::Call(Func::Registered(Arc::new(descriptor)), vec![Expr::Var(v)]);
        let text = filter.display(&ctx);
        // An estimate from the snapshot cache must not make this expression eligible.
        let key = sample_key(&ctx, &scan, &scan.cols, &text);
        ctx.snap
            .counts
            .set_sampled(key, Sampled { sel: 1.0, rows: 1 });
        let leaves = [vec![Node::leaf(
            Kind::Scan(scan),
            vec![v],
            1.0,
            String::new(),
        )]];
        prepare(&ctx, &leaves, &[filter], None).unwrap();
        assert_eq!(ctx.sampled(&text), None);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }
}
