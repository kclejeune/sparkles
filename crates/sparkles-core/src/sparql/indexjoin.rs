//! Batched index joins and fused subject stars.
//!
//! An index join reads a triple pattern only where its key variable takes a value of the
//! input. The input's distinct keys, sorted, become key ranges of a permutation sorted
//! on the key, and ranges whose blocks are adjacent are read by one scan: a coordinated
//! seek per cluster of keys, which for dense keys is one sweep over the pattern. Each
//! input row is then joined with the rows of its key, so the input's order and its
//! duplicates are kept. The planner offers it next to the merge and hash joins and costs
//! it per key, per block touched and per row read (see the cost model below).
//!
//! Consecutive index joins on one subject variable whose patterns have constant
//! predicates (a star) are fused into one operator. It reads the keys once and, per
//! query, either walks each subject's run in SPO once, picking out the star's
//! predicates, or probes every pattern's own permutation, whichever touches fewer
//! blocks; the output is formed once, without the chain's intermediate tables.
//!
//! Every read goes through the snapshot's scans, so the delta, graph filters, the union
//! default graph and past snapshots behave exactly as in a plain scan.

use super::ctx::{Ctx, OwnedCharge};
use super::expr::Expr;
use super::join::{gallop_to, search};
use super::plan::{GraphFilter, Kind, Node, ScanSpec};
use super::table::{Table, VarId};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::index::{BLOCK_ROWS, Block, ColMask, G, Key, O, P, Perm, S, bound_cols, pad};
use crate::store::Chunk;
use std::ops::Bound;
use std::sync::Arc;

/// An index join: `children[0]` is the input, `probes` are read for its keys.
#[derive(Clone)]
pub struct IndexJoinSpec {
    /// the input's variable whose values select the rows of the patterns (always bound
    /// in the input)
    pub key: VarId,
    /// the patterns read per key; several make a fused star, joined left to right
    pub probes: Vec<Probe>,
}

/// One pattern of an index join.
#[derive(Clone)]
pub struct Probe {
    /// the pattern's scan, with the key as its first free column
    pub scan: ScanSpec,
    /// FILTER conjuncts over the pattern's variables, tested on its rows
    pub filter: Vec<Expr>,
    /// the pattern as part of a subject star (key subject, constant predicate)
    pub star: Option<StarPattern>,
}

/// A star pattern `?key <p> o` as read from the subject's SPO run.
#[derive(Clone, Debug, PartialEq)]
pub struct StarPattern {
    pub p: u64,
    /// a constant object (otherwise the object is a variable)
    pub o: Option<u64>,
    pub graph: GraphFilter,
    /// drop rows that differ only by graph (merged default graph)
    pub dedup: bool,
}

// ------------------------------------------------------------------------------
// cost model
// ------------------------------------------------------------------------------

// Costs are in the planner's unit, one row read by a scan. They were measured on warm
// stores of 1.05M and 10.5M triples (the ignored tests in `costcal_tests`), where a scan
// reads a row in 1.3 to 1.6 ns and a probe spends 160 to 270 ns per key.

/// Finding one key's rows: its range, the binary searches in its block and the spans of
/// the key in the rows read.
const KEY_COST: f64 = 140.0;
/// Added to a key's cost for each doubling of the pattern's rows per input key: keys far
/// apart search farther and miss the CPU caches more often.
const KEY_GAP_COST: f64 = 6.0;
/// The same with the galloping reader, which finds a key from the one before in the
/// block it already holds: 25 to 40 ns per key plus 3.5 to 11.5 ns per doubling of the
/// rows per key, where a scan reads a row in 2.2 ns (and the binary searches took 200 to
/// 280 ns per key), fitted on keys spread at random over patterns of 40k to 2.5M rows.
/// Keys close together cost less (35 to 90 ns at any count), which the estimate, knowing
/// only how many keys there are, does not see.
const GALLOP_KEY_COST: f64 = 15.0;
const GALLOP_KEY_GAP_COST: f64 = 3.5;
/// A block the keys touch: fetching it from the block cache and finding the first key.
const BLOCK_COST: f64 = 256.0;
/// A row read: copied out of its block, then joined with the input rows of its key, 25 to
/// 50 ns with its output row. Merge and hash joins count their output rows too, so this
/// is what probing adds per row, taken at the low end because the rows read are estimated
/// from the pattern's average rows per key.
const ROW_COST: f64 = 8.0;
/// Probing is offered when it costs less than this many times scanning the pattern, which
/// is about what reading it whole and merging its rows costs.
const PROBE_LIMIT: f64 = 2.0;
/// Starting one scan of a cluster of keys, and decoding a block, in rows read: these
/// decide how a fused star is read.
const SEEK_COST: f64 = 64.0;
const BLOCK_DECODE: f64 = (BLOCK_ROWS / 8) as f64;

#[cfg(test)]
thread_local! {
    /// tests: offer an index join whenever it applies, whatever it costs
    pub(crate) static FORCE_INDEX_JOIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// tests: read fused stars by subject walks (`Some(true)`) or per pattern
    pub(crate) static FORCE_WALK: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Whole-set capacity measurements during one probe read.
    static PROBE_CAPACITY_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Physical compatibility checks, for regressions that must bound candidate work.
    static COMBINE_CANDIDATES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn forced() -> bool {
    #[cfg(test)]
    return FORCE_INDEX_JOIN.with(|f| f.get());
    #[cfg(not(test))]
    false
}

fn forced_walk() -> Option<bool> {
    #[cfg(test)]
    return FORCE_WALK.with(|f| f.get());
    #[cfg(not(test))]
    None
}

/// Estimated cost of probing a pattern of `rows` rows for `keys` distinct keys with
/// `per_key` rows each, and the share of the pattern's rows it reads.
fn probe_cost(keys: f64, rows: f64, per_key: f64, gallop: bool) -> (f64, f64) {
    let blocks = (rows / BLOCK_ROWS as f64).ceil().max(1.0);
    // blocks holding at least one of `keys` keys spread over the pattern
    let touched = blocks * (1.0 - (1.0 - 1.0 / blocks).powf(keys));
    let read = (keys * per_key).min(rows);
    let gap = (rows / keys).max(1.0);
    let (key, key_gap) = if gallop {
        (GALLOP_KEY_COST, GALLOP_KEY_GAP_COST)
    } else {
        (KEY_COST, KEY_GAP_COST)
    };
    let probe = keys * (key + key_gap * gap.log2()) + touched * BLOCK_COST + read * ROW_COST;
    (probe, if rows > 0.0 { read / rows } else { 0.0 })
}

// ------------------------------------------------------------------------------
// planning
// ------------------------------------------------------------------------------

/// Index join alternatives for joining `a` and `b` in the join ordering: either side
/// probing the other when that is a triple pattern scan (with filters) sorted on a
/// variable the first side always binds.
pub(super) fn candidates(a: &Node, b: &Node, ctx: &Ctx) -> Vec<Node> {
    if !ctx.opt.batched_join {
        return Vec::new();
    }
    [candidate(a, b, ctx), candidate(b, a, ctx)]
        .into_iter()
        .flatten()
        .collect()
}

/// The scan under a probe side, without copying the filters over it.
fn probe_scan(n: &Node) -> Option<(&Node, &ScanSpec)> {
    scan_with_filters(n, |_| Some(()))
}

/// Range and spatial windows narrow the scan, so replay their predicates
/// alongside ordinary filters when the probe chooses another permutation.
fn scan_with_filters(
    n: &Node,
    mut visit: impl FnMut(&[Expr]) -> Option<()>,
) -> Option<(&Node, &ScanSpec)> {
    let mut n = n;
    loop {
        match &n.kind {
            Kind::Filter(es) if !es.iter().any(Expr::has_exists) => {
                visit(es)?;
                n = &n.children[0];
            }
            Kind::Scan(spec) => return Some((n, spec)),
            Kind::RangeScan(spec, range) => {
                visit(&range.filter)?;
                return Some((n, spec));
            }
            Kind::SpatialScan(spec) => {
                visit(&spec.pushed_exprs)?;
                visit(&spec.filter)?;
                return Some((n, &spec.scan));
            }
            _ => return None,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The filters [`probe_leaf`] copied on this thread since the last reset.
    pub(super) static PROBE_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The scan under a probe side, with the filters over it.
pub(super) fn probe_leaf(n: &Node) -> Option<(&Node, &ScanSpec, Vec<Expr>)> {
    let mut filter = Vec::new();
    let (scan, spec) = scan_with_filters(n, |es| {
        #[cfg(test)]
        PROBE_COPIES.with(|copies| copies.set(copies.get() + es.len()));
        filter.extend(es.iter().cloned());
        Some(())
    })?;
    Some((scan, spec, filter))
}

fn var_str(ctx: &Ctx, v: VarId) -> String {
    let n = ctx.var_name(v);
    if n.starts_with(' ') {
        "?_".into()
    } else {
        format!("?{n}")
    }
}

fn filter_str(ctx: &Ctx, filter: &[Expr]) -> String {
    filter
        .iter()
        .map(|e| e.display(ctx))
        .collect::<Vec<_>>()
        .join(" && ")
}

fn candidate(drive: &Node, probe: &Node, ctx: &Ctx) -> Option<Node> {
    if matches!(probe.kind, Kind::Union) {
        return union_offer(drive, probe, ctx, None).map(|offer| offer.build(drive.clone(), probe));
    }
    let offer = offer(drive, probe, ctx, true)?;
    Some(offer.build(drive.clone(), probe))
}

/// The one direction that can be offered when a VALUES leaf binds a graph name.
pub(super) fn graph_binding_candidate(drive: &Node, probe: &Node, ctx: &Ctx) -> Option<Node> {
    ctx.opt
        .batched_join
        .then(|| candidate(drive, probe, ctx))
        .flatten()
}

/// The most that [`index_join`] of `drive` into `probe` allocates at once, counting what
/// the join keeps: the copy of the filters over the pattern,
/// the keys, the order, the description, which renders the filters, and the operator.
pub(super) fn index_join_bound(
    layout: &mut super::checked_layout::Layout<'_>,
    drive: &Node,
    probe: &Node,
    ctx: &Ctx,
) -> Result<()> {
    if matches!(probe.kind, Kind::Union) {
        for branch in &probe.children {
            if probe_scan(branch).is_none() {
                return Ok(());
            }
            index_join_bound(layout, drive, branch, ctx)?;
        }
        super::plan::union_bound(layout, drive.vars.len(), probe.vars.len())?;
        super::plan::union_bound(layout, drive.certain.len(), probe.certain.len())?;
        return super::plan::dist_bound(layout, drive.vars.len(), probe.vars.len());
    }
    struct Count(usize);
    impl std::fmt::Write for Count {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0 = self.0.saturating_add(s.len());
            Ok(())
        }
    }
    let mut n = probe;
    let (mut count, mut text) = (0usize, Count(0));
    let mut filter = |layout: &mut super::checked_layout::Layout<'_>, es: &[Expr]| -> Result<()> {
        for e in es {
            count += 1;
            layout.expression(e)?;
            text.0 = text.0.saturating_add(8);
            let _ = e.write_description(ctx, &mut text);
        }
        Ok(())
    };
    let spec = loop {
        match &n.kind {
            Kind::Filter(es) if !es.iter().any(Expr::has_exists) => {
                filter(layout, es)?;
                n = &n.children[0];
            }
            Kind::Scan(spec) => break Some(spec),
            Kind::RangeScan(spec, range) => {
                filter(layout, &range.filter)?;
                break Some(spec);
            }
            Kind::SpatialScan(spec) => {
                filter(layout, &spec.pushed_exprs)?;
                filter(layout, &spec.filter)?;
                break Some(&spec.scan);
            }
            _ => break None,
        }
    };
    layout.slots::<Expr>(count.max(4).saturating_mul(6))?;
    let names = ctx.var_names.read();
    let name = probe
        .vars
        .iter()
        .map(|&v| names[v as usize].len())
        .max()
        .unwrap_or(0);
    drop(names);
    // the keys and the order the join keeps
    layout.slots::<VarId>(probe.vars.len().saturating_add(1).max(4).saturating_mul(3))?;
    layout.slots::<VarId>(drive.sorted.len().max(4).saturating_mul(3))?;
    // the spelled key, the rendered filters, their list and the joined description
    layout.slots::<String>(count)?;
    let desc_len = match &n.kind {
        Kind::SpatialScan(sp) => sp.scan_desc.len().max(n.desc.len()),
        _ => n.desc.len(),
    };
    layout.add(
        text.0
            .saturating_add(name.saturating_mul(2))
            .saturating_add(desc_len)
            .saturating_add(64)
            .saturating_mul(6),
    )?;
    super::plan::union_bound(layout, drive.vars.len(), probe.vars.len())?;
    super::plan::union_bound(layout, drive.certain.len(), probe.vars.len())?;
    super::plan::dist_bound(layout, drive.vars.len(), probe.vars.len())?;
    layout.slots::<IndexJoinSpec>(1)?;
    layout.slots::<Probe>(1)?;
    if let Some(spec) = spec {
        layout.scan(spec)?;
        layout.graph(&spec.graph)?;
    }
    layout.slots::<Node>(1)
}

/// The index join of `drive` into the pattern `probe`, or `drive` back when none is
/// offered.
pub(super) fn index_join(
    drive: Node,
    key: VarId,
    probe: &Node,
    ctx: &Ctx,
) -> std::result::Result<Node, Box<Node>> {
    if matches!(probe.kind, Kind::Union) {
        return match union_offer(&drive, probe, ctx, Some(key)) {
            Some(offer) => Ok(offer.build(drive, probe)),
            None => Err(Box::new(drive)),
        };
    }
    match offer(&drive, probe, ctx, true).filter(|o| o.key == key) {
        Some(offer) => Ok(offer.build(drive, probe)),
        None => Err(Box::new(drive)),
    }
}

/// The index join of `drive` into the pattern `probe` whatever probing every key would
/// cost, for an input read a few rows at a time (see `cursor::ripple`). `None` when the
/// pattern cannot be probed on a variable `drive` always binds, or conservative
/// output and working-memory bounds do not justify its eager batch expansion.
pub(super) fn index_join_for_first_rows(
    drive: &Node,
    probe: &Node,
    ctx: &Ctx,
    batch_rows: usize,
) -> Option<Node> {
    // first_rows_fit bounds eager expansion from physical rows alone.
    if ctx.snap.derived_layer().is_some()
        || !ctx.opt.batched_join
        || ctx.max_rows_produced != u64::MAX
    {
        return None;
    }
    let offer = offer(drive, probe, ctx, false)?;
    if !first_rows_fit(ctx, drive, probe, offer.spec, offer.key, batch_rows) {
        return None;
    }
    Some(offer.build(drive.clone(), probe))
}

/// The eager probe kernel forms its whole batch before the cursor can yield. Do
/// not replace a streaming hash join with an unbounded multiplicity expansion.
fn first_rows_fit(
    ctx: &Ctx,
    drive: &Node,
    probe: &Node,
    scan: &ScanSpec,
    key: VarId,
    batch_rows: usize,
) -> bool {
    fn scan_rows(ctx: &Ctx, scan: &ScanSpec) -> u64 {
        if let Some(n) = ctx.snap.predicate_count(scan.perm, &scan.prefix) {
            return n;
        }
        let index = ctx.snap.perm(scan.perm);
        let (lo, hi) = index.block_range(&scan.prefix);
        let base = if lo < hi {
            index.blocks[hi - 1].row_start + u64::from(index.blocks[hi - 1].rows)
                - index.blocks[lo].row_start
        } else {
            0
        };
        base.saturating_add(crate::store::Delta::count_prefix(
            &ctx.snap.delta.ins[scan.perm.index()],
            &scan.prefix,
        ))
    }
    fn unique(ctx: &Ctx, node: &Node, key: VarId, left: &mut usize) -> bool {
        if *left == 0 {
            return false;
        }
        *left -= 1;
        match &node.kind {
            Kind::Scan(scan)
                if node.vars == [key]
                    && scan.eqs.is_empty()
                    && scan.cols.iter().all(|(_, v)| *v == key)
                    && (scan.prefix.len()..4).all(|col| {
                        scan.perm.order()[col] == G || scan.cols.contains(&(col, key))
                    }) =>
            {
                let fixed = scan.graph_col < scan.prefix.len()
                    || matches!(scan.graph, GraphFilter::Default | GraphFilter::One(_))
                    || scan.graph.set_ids().is_some_and(|ids| ids.len() <= 1);
                if fixed {
                    return true;
                }
                let stats = &ctx.snap.generation.stats;
                ctx.snap.delta.is_empty()
                    && ctx.snap.derived_layer().is_none()
                    && stats.quads == ctx.snap.perm(Perm::Pso).rows
                    && matches!(stats.graphs.as_slice(), [(g, n)] if *n == stats.quads && scan.graph.accepts(*g))
            }
            Kind::Values(table) => table.len() <= 1,
            Kind::SharedValues(table) => table.len() <= 1,
            Kind::Project(_) | Kind::Filter(_) | Kind::Sort(_) if node.children.len() == 1 => {
                unique(ctx, &node.children[0], key, left)
            }
            Kind::Extend(v, _) if *v != key && node.children.len() == 1 => {
                unique(ctx, &node.children[0], key, left)
            }
            _ => false,
        }
    }
    let rows = scan_rows(ctx, scan);
    let fanout = rows.min(key_fanout(ctx, scan, key).unwrap_or(u64::MAX));
    let input = match &drive.kind {
        Kind::Values(table) => (table.len() as u64).min(batch_rows.max(1) as u64),
        Kind::SharedValues(table) => (table.len() as u64).min(batch_rows.max(1) as u64),
        _ => batch_rows.max(1) as u64,
    };
    let multiplicity = if unique(ctx, drive, key, &mut 64) {
        1
    } else {
        input
    };
    let Some(output) = input
        .checked_mul(fanout)
        .zip(rows.checked_mul(multiplicity))
        .map(|(a, b)| a.min(b))
    else {
        return false;
    };
    // Unknown repeated keys must not amplify a whole probe relation merely to
    // answer one ASK. The ordinary costed hash cursor remains the fallback.
    if output > rows.max(input) || rows.max(input).max(output) > ctx.max_rows as u64 {
        return false;
    }
    let width = drive.vars.len()
        + probe
            .vars
            .iter()
            .filter(|v| !drive.vars.contains(v))
            .count();
    let bytes = rows
        .checked_mul(probe.vars.len() as u64 * 16 + 32)
        .and_then(|n| {
            output
                .checked_mul(width as u64 * 16 + 32)
                .and_then(|m| n.checked_add(m))
        })
        .and_then(|n| {
            input
                .checked_mul(drive.vars.len() as u64 * 16 + 64)
                .and_then(|m| n.checked_add(m))
        })
        .and_then(|n| {
            n.checked_add(crate::index::BLOCK_ROWS as u64 * 32 + ctx.nvars() as u64 * 96 + 8192)
        });
    bytes.is_some_and(|n| n <= ctx.memory_room())
}

/// The most rows `scan` has for any one value of its variable `key`, from the exact
/// statistics of a constant predicate: every other distinct subject or object of the
/// predicate accounts for at least one of its rows. `None` when the scan has no
/// constant predicate, `key` is not its subject or object, the delta is not empty or
/// the statistics do not describe the base.
pub(super) fn key_fanout(ctx: &Ctx, scan: &ScanSpec, key: VarId) -> Option<u64> {
    let order = scan.perm.order();
    let pcol = order
        .iter()
        .position(|c| *c == P)
        .filter(|c| *c < scan.prefix.len())?;
    if ctx.snap.derived_layer().is_some()
        || !ctx.snap.delta.is_empty()
        || ctx
            .snap
            .predicate_count(Perm::Pso, &[scan.prefix[pcol]])
            .is_none()
    {
        return None;
    }
    let stat = ctx.snap.generation.stats.predicate(scan.prefix[pcol])?;
    let (col, _) = scan.cols.iter().find(|(_, v)| *v == key)?;
    let distinct = match order[*col] {
        S => stat.distinct_subjects,
        O => stat.distinct_objects,
        _ => return None,
    };
    (distinct > 0 && distinct <= stat.count).then(|| stat.count - distinct + 1)
}

#[cfg(test)]
mod first_rows_admission_tests {
    use super::*;
    use crate::io::Source;
    use crate::store::{Store, StoreOptions};

    #[test]
    fn layer_only_probes_do_not_use_physical_bounds_or_bridge_virtual_gaps() {
        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write_as(crate::commit::CommitKind::Reason);
        let [p, a, b, c] = ["urn:p", "urn:a", "urn:b", "urn:c"]
            .map(|iri| txn.intern_key(&crate::id::iri_key(iri)).unwrap().0);
        let rows = (0..256)
            .map(|i| [b, p, Id::from_i64(i).unwrap().0])
            .collect();
        txn.stage_derived(crate::store::DerivedFacts {
            rows,
            ..Default::default()
        })
        .unwrap();
        txn.commit().unwrap();
        let snap = store.snapshot();
        assert!(snap.delta.is_empty());
        let mut ctx = Ctx::new(snap.clone());
        ctx.max_rows = 100;
        let key = ctx.var("s");
        let value = ctx.var("o");
        let scan = ScanSpec {
            perm: Perm::Pso,
            prefix: vec![p],
            cols: vec![(1, key), (2, value)],
            eqs: Vec::new(),
            graph: GraphFilter::Named,
            graph_col: 3,
            dedup: false,
            src: None,
        };
        let mut probe = Node::leaf(Kind::Scan(scan), vec![key, value], 1.0, "probe".into());
        probe.sorted = vec![key, value];
        let mut table = Table::new(vec![key]);
        table.cols[0].push(Id(b));
        table.len = 1;
        let driver = Node::leaf(Kind::Values(table), vec![key], 1.0, "driver".into());
        let ranges = Ranges::Keys {
            prefix: &[p],
            keys: &[a, c],
        };
        let mut plain = Ctx::new(snap.asserted());
        plain.max_rows = ctx.max_rows;
        assert_eq!(plain.var("s"), key);
        assert_eq!(plain.var("o"), value);
        assert!(index_join_for_first_rows(&driver, &probe, &plain, 4096).is_some());
        assert!(index_join_for_first_rows(&driver, &probe, &ctx, 4096).is_none());
        assert_eq!(clusters(&plain, Perm::Pso, &ranges).0, [(0, 2)]);
        assert_eq!(clusters(&ctx, Perm::Pso, &ranges).0, [(0, 1), (1, 2)]);
    }

    #[test]
    fn first_rows_admission_uses_actual_fanout_and_unique_keys() {
        let store = Store::in_memory(StoreOptions::default());
        let mut data = String::new();
        for i in 0..1000 {
            data.push_str(&format!("<urn:key> <urn:p> {i} . <urn:f{i}> <urn:q> {i} . <urn:d{i}> <urn:point> <urn:tag> .\n"));
        }
        store
            .load_base(&[Source::from_bytes(
                data.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let mut ctx = Ctx::new(store.snapshot());
        let key = ctx.var("key");
        let value = ctx.var("value");
        ctx.max_rows = 10_000;
        let scan = |p| ScanSpec {
            perm: Perm::Pso,
            prefix: vec![p],
            cols: vec![(1, key), (2, value)],
            eqs: Vec::new(),
            graph: GraphFilter::Default,
            graph_col: 3,
            dedup: false,
            src: None,
        };
        let probe = |s: ScanSpec| {
            let mut node = Node::leaf(Kind::Scan(s), vec![key, value], 0.001, "probe".into());
            node.sorted = vec![key, value];
            node
        };
        let p = probe(scan(ctx.snap.lookup_iri("urn:p").unwrap().0));
        let q = probe(scan(ctx.snap.lookup_iri("urn:q").unwrap().0));
        let mut table = Table::new(vec![key]);
        table.cols[0] = vec![ctx.snap.lookup_iri("urn:f0").unwrap(); 2000];
        table.len = 2000;
        let driver = Node::leaf(Kind::Values(table), vec![key], 0.001, "driver".into());
        assert!(index_join_for_first_rows(&driver, &p, &ctx, 4096).is_none());
        assert!(index_join_for_first_rows(&driver, &q, &ctx, 4096).is_some());
        let unique = Node::leaf(
            Kind::Scan(ScanSpec {
                perm: Perm::Pos,
                prefix: vec![
                    ctx.snap.lookup_iri("urn:point").unwrap().0,
                    ctx.snap.lookup_iri("urn:tag").unwrap().0,
                ],
                cols: vec![(2, key)],
                eqs: Vec::new(),
                graph: GraphFilter::Default,
                graph_col: 3,
                dedup: false,
                src: None,
            }),
            vec![key],
            0.001,
            "unique driver".into(),
        );
        assert!(index_join_for_first_rows(&unique, &p, &ctx, 4096).is_some());
        let mut projected = p.clone();
        projected.vars = vec![key];
        projected.certain = vec![key];
        projected.sorted = vec![key];
        assert!(
            index_join_for_first_rows(&projected, &p, &ctx, 4096).is_none(),
            "projecting a scan key does not remove its duplicates"
        );
        ctx.max_rows_produced = 10_000;
        assert!(index_join_for_first_rows(&driver, &q, &ctx, 4096).is_none());
        ctx.max_rows_produced = u64::MAX;
        ctx.mem_limit = 1;
        assert!(index_join_for_first_rows(&driver, &q, &ctx, 4096).is_none());
        ctx.mem_limit = u64::MAX;
        ctx.opt.batched_join = false;
        assert!(index_join_for_first_rows(&driver, &q, &ctx, 4096).is_none());
        ctx.opt.batched_join = true;
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:f0> <urn:q> 9999 }",
            &Default::default(),
        )
        .unwrap();
        let mut changed = Ctx::new(store.snapshot());
        assert_eq!(changed.var("key"), key);
        assert_eq!(changed.var("value"), value);
        changed.max_rows = 10_000;
        assert!(
            index_join_for_first_rows(&driver, &q, &changed, 4096).is_none(),
            "a delta must not reuse stale functional-predicate statistics"
        );
        assert!(
            index_join_for_first_rows(&driver, &q, &ctx, 4096).is_some(),
            "the retained old snapshot still has valid statistics"
        );
    }
}

/// What the join ordering needs to know about a pattern to cost probing it: the
/// variable it is read sorted on, its rows in the permutation, and its rows per key.
#[derive(Clone, Copy, Debug)]
pub(super) struct ProbeSide {
    pub key: VarId,
    // A triple has at most two more non-graph columns. Store only what
    // differs by key so the DP needs no heap allocation per alternative.
    other_keys: [VarId; 2],
    other_per_key: [f64; 2],
    others: u8,
    pub(super) rows: f64,
    branches: u32,
    per_key: f64,
    /// per-row residual filter refinement cost (non-zero for `SpatialScan` residual tests)
    row_filter_cost: f64,
    /// the keys are found by the galloping reader
    gallop: bool,
    /// a star pattern on the key, which a fused star reads with the index joins on the
    /// key below it (when fused stars are costed so)
    pub star: bool,
}

/// The pattern under `probe` as the probed side of an index join, if it can be one.
pub(super) fn probe_side(probe: &Node, ctx: &Ctx) -> Option<ProbeSide> {
    if !matches!(probe.kind, Kind::Union) {
        return leaf_side(probe, ctx);
    }
    let mut sides = probe
        .certain
        .iter()
        .filter_map(|&key| union_side(probe, ctx, key));
    let mut side = sides.next()?;
    for (i, other) in sides.enumerate() {
        *side.other_keys.get_mut(i)? = other.key;
        side.other_per_key[i] = other.per_key;
        side.others += 1;
    }
    Some(side)
}

// Each arm can use a different permutation. Unlike an ordinary scan,
// a UNION has no single ordering that tells us which key to probe.
fn union_side(probe: &Node, ctx: &Ctx, key: VarId) -> Option<ProbeSide> {
    if ctx.calls_extensions || probe.children.is_empty() {
        return None;
    }
    let mut side = ProbeSide {
        key,
        other_keys: [0; 2],
        other_per_key: [0.0; 2],
        others: 0,
        rows: 0.0,
        per_key: 0.0,
        row_filter_cost: 0.0,
        gallop: ctx.opt.gallop_index_join,
        star: false,
        branches: probe.children.len().try_into().ok()?,
    };
    for arm in &probe.children {
        let (scan, spec) = scan_with_filters(arm, |es| {
            es.iter().all(super::exprcache::repeatable).then_some(())
        })?;
        if !arm.certain.contains(&key)
            || spec.cols.iter().find(|c| c.1 == key)?.0 == spec.graph_col
            || (super::plan::reorder_perm(spec, key)? == spec.perm
                && spec.cols.first() != Some(&(spec.prefix.len(), key)))
        {
            return None;
        }
        side.rows += ctx.snap.estimate(spec.perm, &spec.prefix) as f64;
        side.per_key += scan.est / scan.d(key);
        if let Kind::SpatialScan(sp) = &scan.kind {
            side.row_filter_cost = side.row_filter_cost.max(sp.refine_cost);
        }
    }
    Some(side)
}

fn leaf_side(probe: &Node, ctx: &Ctx) -> Option<ProbeSide> {
    let (scan, spec) = probe_scan(probe)?;
    let &key = probe.sorted.first()?;
    if spec.cols.first() != Some(&(spec.prefix.len(), key)) || spec.graph_col == spec.prefix.len() {
        return None;
    }
    let (per_key, row_filter_cost) = match &scan.kind {
        Kind::SpatialScan(sp) => (sp.scan_per_key, sp.refine_cost),
        _ => (scan.est / scan.d(key), 0.0),
    };
    Some(ProbeSide {
        key,
        other_keys: [0; 2],
        other_per_key: [0.0; 2],
        others: 0,
        branches: 1,
        rows: ctx.snap.estimate(spec.perm, &spec.prefix) as f64,
        per_key,
        row_filter_cost,
        gallop: ctx.opt.gallop_index_join,
        star: ctx.opt.fused_star_costs && ctx.opt.star_fusion && star_pattern(spec, key).is_some(),
    })
}

/// The keys a fused star would probe its patterns for, when plan `n` is (under its
/// filters) an index join on `key` of star patterns: the distinct keys of the input of
/// the lowest index join of the chain.
pub(super) fn chain_keys(n: &Node, key: VarId) -> Option<f64> {
    let mut n = n;
    while let Kind::Filter(es) = &n.kind {
        if es.iter().any(Expr::has_exists) {
            return None;
        }
        n = &n.children[0];
    }
    match &n.kind {
        Kind::IndexJoin(j) if j.key == key && j.probes.iter().all(|p| p.star.is_some()) => {
            let c = &n.children[0];
            Some(chain_keys(c, key).unwrap_or_else(|| c.d(key).min(c.est).max(1.0)))
        }
        _ => None,
    }
}

/// The key and the keys a fused star would probe for (see [`chain_keys`]), when plan
/// `n` is an index join of star patterns.
pub(super) fn chain_of(n: &Node) -> Option<(VarId, f64)> {
    let mut m = n;
    while let Kind::Filter(_) = &m.kind {
        m = &m.children[0];
    }
    let Kind::IndexJoin(j) = &m.kind else {
        return None;
    };
    chain_keys(n, j.key).map(|k| (j.key, k))
}

impl ProbeSide {
    pub(super) fn alternatives(&self) -> impl Iterator<Item = Self> + '_ {
        std::iter::once(*self).chain((0..usize::from(self.others)).map(|i| Self {
            key: self.other_keys[i],
            per_key: self.other_per_key[i],
            others: 0,
            ..*self
        }))
    }

    /// The estimated cost of probing the pattern, which costs `pat_cost` to read whole
    /// with its filters, for `keys_in` distinct keys, if probing is worth offering: the
    /// probes, and the filters on the rows read.
    pub(super) fn cost(&self, keys_in: f64, pat_cost: f64) -> Option<f64> {
        // Each branch pays for its own seeks. Estimate an average arm
        // here so the DP can keep a fixed-size probe descriptor.
        let n = f64::from(self.branches);
        let (probe, share) = probe_cost(keys_in, self.rows / n, self.per_key / n, self.gallop);
        let probe = n * probe;
        if !(probe < PROBE_LIMIT * self.rows || forced()) {
            return None;
        }
        let read = (keys_in * self.per_key).min(self.rows);
        Some(probe + (pat_cost - self.rows).max(0.0) * share + read * self.row_filter_cost)
    }
}

/// The cost of an index join whose input costs `drive_cost` for `drive_est` rows and
/// whose pattern costs `probe_cost` to probe, with `est` output rows.
pub(super) fn join_cost(drive_cost: f64, drive_est: f64, probe_cost: f64, est: f64) -> f64 {
    if forced() {
        drive_cost + 1.0
    } else {
        drive_cost + drive_est + probe_cost + est
    }
}

struct UnionOffer {
    spec: IndexJoinSpec,
    cost: f64,
    est: f64,
    desc: String,
}

fn union_offer(
    drive: &Node,
    union: &Node,
    ctx: &Ctx,
    selected: Option<VarId>,
) -> Option<UnionOffer> {
    let (key, cost) = probe_side(union, ctx)?
        .alternatives()
        .filter(|s| selected.is_none_or(|k| k == s.key) && drive.certain.contains(&s.key))
        .filter_map(|s| {
            Some((
                s.key,
                s.cost(drive.d(s.key).min(drive.est).max(1.0), union.cost)?,
            ))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    let shared: Vec<_> = drive
        .vars
        .iter()
        .copied()
        .filter(|v| union.vars.contains(v))
        .collect();
    let est = super::plan::join_est_with(drive, union, &shared, ctx).0;
    let mut probes = Vec::with_capacity(union.children.len());
    let mut desc = format!("on {} | UNION", var_str(ctx, key));
    for arm in &union.children {
        let (_, scan, filter) = probe_leaf(arm)?;
        desc.push_str(" | ");
        desc.push_str(&arm.desc);
        let scan = super::plan::reorder_scan(scan, key)?;
        if scan.cols.first() != Some(&(scan.prefix.len(), key)) {
            return None;
        }
        probes.push(Probe {
            scan,
            filter,
            star: None,
        });
    }
    Some(UnionOffer {
        spec: IndexJoinSpec { key, probes },
        cost: join_cost(drive.cost, drive.est, cost, est),
        est,
        desc,
    })
}

impl UnionOffer {
    fn build(self, drive: Node, union: &Node) -> Node {
        let mut vars = drive.vars.clone();
        vars.extend(union.vars.iter().filter(|v| !drive.vars.contains(v)));
        let mut certain = drive.certain.clone();
        certain.extend(union.certain.iter().filter(|v| !drive.certain.contains(v)));
        let sorted = drive
            .sorted
            .iter()
            .take_while(|v| **v == self.spec.key || !union.vars.contains(v))
            .copied()
            .collect();
        let dist = super::plan::merge_dist(&drive, union, self.est, None);
        Node {
            kind: Kind::UnionIndexJoin(Box::new(self.spec)),
            children: vec![drive],
            vars,
            certain,
            sorted,
            dist,
            cost: self.cost,
            est: self.est,
            desc: self.desc,
        }
    }
}

/// An index join worth offering, before its input is moved into it.
struct Offer<'p> {
    spec: &'p ScanSpec,
    filter: Vec<Expr>,
    key: VarId,
    est: f64,
    /// the key with how the join was estimated, when not from distinct values
    star: Option<(VarId, super::plan::JoinModel)>,
    cost: f64,
    sorted: Vec<VarId>,
    desc: String,
}

/// `gated`: offered only when probing the input's keys costs less than reading the
/// pattern (see [`ProbeSide::cost`]).
fn offer<'p>(drive: &Node, probe: &'p Node, ctx: &Ctx, gated: bool) -> Option<Offer<'p>> {
    let (scan, spec, filter) = probe_leaf(probe)?;
    let side = probe_side(probe, ctx)?;
    let key = side.key;
    if !drive.vars.contains(&key) {
        return None;
    }
    if !drive.certain.contains(&key) {
        tracing::debug!(
            target: "sparkles::sparql::indexjoin",
            "index join on {} not offered: the input does not always bind it",
            var_str(ctx, key)
        );
        return None;
    }
    let keys_in = match chain_keys(drive, key) {
        Some(k) if side.star => k,
        _ => drive.d(key).min(drive.est).max(1.0),
    };
    let probe_cost = if gated {
        side.cost(keys_in, probe.cost)
    } else {
        Some(side.cost(keys_in, probe.cost).unwrap_or(probe.cost))
    };
    let Some(probe_cost) = probe_cost else {
        tracing::debug!(
            target: "sparkles::sparql::indexjoin",
            "index join on {} into {} not offered: probing {keys_in:.0} keys costs more than scanning {:.0} rows",
            var_str(ctx, key),
            scan.desc,
            side.rows
        );
        return None;
    };
    let mut keys = vec![key];
    keys.extend(
        probe
            .vars
            .iter()
            .filter(|v| **v != key && drive.vars.contains(v)),
    );
    let (est, star) = {
        #[cfg(test)]
        let _stage = crate::test_alloc::Stage::enter(8);
        super::plan::join_est_with(drive, probe, &keys, ctx)
    };
    // the input's order is kept, except where a shared variable unbound in the input
    // takes the pattern's value
    let sorted = drive
        .sorted
        .iter()
        .take_while(|v| !keys[1..].contains(v))
        .copied()
        .collect();
    let cost = join_cost(drive.cost, drive.est, probe_cost, est);
    let scan_desc = match &scan.kind {
        Kind::SpatialScan(sp) => sp.scan_desc.as_str(),
        _ => scan.desc.as_str(),
    };
    let base = scan_desc.split(" | ").next().unwrap_or_default();
    let desc = if filter.is_empty() {
        format!("on {} | {base}", var_str(ctx, key))
    } else {
        format!(
            "on {} | {base} | {}",
            var_str(ctx, key),
            filter_str(ctx, &filter)
        )
    };
    Some(Offer {
        spec,
        filter,
        key,
        est,
        star,
        cost,
        sorted,
        desc,
    })
}

impl Offer<'_> {
    fn build(self, drive: Node, probe: &Node) -> Node {
        let mut vars = drive.vars.clone();
        let mut certain = drive.certain.clone();
        for &v in &probe.vars {
            if !vars.contains(&v) {
                vars.push(v);
            }
            if !certain.contains(&v) {
                certain.push(v);
            }
        }
        let dist = super::plan::merge_dist(&drive, probe, self.est, self.star);
        Node {
            kind: Kind::IndexJoin(Box::new(IndexJoinSpec {
                key: self.key,
                probes: vec![Probe {
                    scan: self.spec.clone(),
                    filter: self.filter,
                    star: star_pattern(self.spec, self.key),
                }],
            })),
            children: vec![drive],
            vars,
            certain,
            sorted: self.sorted,
            est: self.est,
            cost: self.cost,
            dist,
            desc: self.desc,
        }
    }
}

/// The scan as a star pattern: the key is its subject, the predicate a constant, the
/// object a constant or another variable, and the graph no variable.
fn star_pattern(spec: &ScanSpec, key: VarId) -> Option<StarPattern> {
    if !spec.eqs.is_empty() {
        return None;
    }
    let order = spec.perm.order();
    let (mut p, mut o, mut g) = (None, None, None);
    for (i, &v) in spec.prefix.iter().enumerate() {
        match order[i] {
            P => p = Some(v),
            O => o = Some(v),
            G => g = Some(v),
            _ => return None,
        }
    }
    for &(kc, v) in &spec.cols {
        match order[kc] {
            S if v == key => {}
            O => {}
            _ => return None,
        }
    }
    Some(StarPattern {
        p: p?,
        o,
        graph: match g {
            Some(g) => GraphFilter::One(g),
            None => spec.graph.clone(),
        },
        dedup: spec.dedup,
    })
}

/// Fuse chains of index joins on one subject variable over star patterns (with the
/// filters placed between them moved above) into one operator reading them together.
pub(super) fn fuse_stars(n: Node, ctx: &Ctx) -> Node {
    if !ctx.opt.star_fusion || !ctx.opt.batched_join {
        return n;
    }
    fuse(n, ctx)
}

fn fuse(mut n: Node, ctx: &Ctx) -> Node {
    if matches!(
        n.kind,
        Kind::Filter(_) | Kind::Join { .. } | Kind::IndexJoin(_) | Kind::Sort(_)
    ) {
        n.children = std::mem::take(&mut n.children)
            .into_iter()
            .map(|c| fuse(c, ctx))
            .collect();
    }
    let Kind::IndexJoin(top) = &n.kind else {
        return n;
    };
    let mut filters = Vec::new();
    let mut inner = &n.children[0];
    while let Kind::Filter(es) = &inner.kind {
        if es.iter().any(Expr::has_exists) {
            return n;
        }
        filters.extend(es.iter().cloned());
        inner = &inner.children[0];
    }
    let Kind::IndexJoin(low) = &inner.kind else {
        return n;
    };
    if low.key != top.key {
        return n;
    }
    if let Err(why) = fusable(low, top, inner) {
        tracing::debug!(target: "sparkles::sparql::indexjoin", "star on {} not fused: {why}", var_str(ctx, top.key));
        return n;
    }
    let spec = IndexJoinSpec {
        key: top.key,
        probes: low.probes.iter().chain(&top.probes).cloned().collect(),
    };
    let mut desc = format!("on {} | {}", var_str(ctx, spec.key), star_desc(&spec, ctx));
    let pf: Vec<Expr> = spec
        .probes
        .iter()
        .flat_map(|p| p.filter.iter().cloned())
        .collect();
    if !pf.is_empty() {
        desc += &format!(" | {}", filter_str(ctx, &pf));
    }
    let fused = Node {
        kind: Kind::IndexJoin(Box::new(spec)),
        children: inner.children.clone(),
        vars: n.vars.clone(),
        certain: n.certain.clone(),
        sorted: n.sorted.clone(),
        est: n.est,
        cost: n.cost,
        dist: n.dist.clone(),
        desc,
    };
    if filters.is_empty() {
        return fused;
    }
    // the filters read only variables bound below the star's later patterns, whose own
    // variables are new: they keep their outcome above them
    let desc = filter_str(ctx, &filters);
    Node {
        kind: Kind::Filter(filters),
        vars: fused.vars.clone(),
        certain: fused.certain.clone(),
        sorted: fused.sorted.clone(),
        est: fused.est,
        cost: fused.cost + fused.est,
        dist: fused.dist.clone(),
        desc,
        children: vec![fused],
    }
}

/// Whether the patterns of two index joins on one key (`low` below `top`) can be read
/// as one star, or why not.
fn fusable(
    low: &IndexJoinSpec,
    top: &IndexJoinSpec,
    inner: &Node,
) -> std::result::Result<(), &'static str> {
    let probes: Vec<&Probe> = low.probes.iter().chain(&top.probes).collect();
    let stars: Vec<&StarPattern> = probes
        .iter()
        .map(|p| p.star.as_ref())
        .collect::<Option<_>>()
        .ok_or("a pattern is not on the subject with a constant predicate")?;
    if stars
        .iter()
        .any(|s| s.graph != stars[0].graph || s.dedup != stars[0].dedup)
    {
        return Err("the patterns read different graphs");
    }
    // each pattern's rows form their own range of the subject's run
    for (i, a) in stars.iter().enumerate() {
        for b in &stars[i + 1..] {
            if a.p == b.p && (a.o.is_none() || b.o.is_none() || a.o == b.o) {
                return Err("two patterns overlap on one predicate");
            }
        }
    }
    // every pattern binds only new variables besides the key, so the patterns join on
    // the key alone and the input's values never change
    let drive = &inner.children[0];
    let mut seen: Vec<VarId> = drive.vars.clone();
    for p in &probes {
        for &(_, v) in &p.scan.cols[1..] {
            if seen.contains(&v) {
                return Err("a pattern shares a variable besides the subject");
            }
            seen.push(v);
        }
    }
    Ok(())
}

fn star_desc(spec: &IndexJoinSpec, ctx: &Ctx) -> String {
    let term = |id: u64| {
        ctx.plan_term(Id(id))
            .map_or_else(|| format!("{:?}", Id(id)), |t| super::plan::short(&t))
    };
    spec.probes
        .iter()
        .map(|p| {
            let s = p.star.as_ref().expect("fused patterns are star patterns");
            let o = match (s.o, p.scan.cols.get(1)) {
                (Some(o), _) => term(o),
                (None, Some(&(_, v))) => var_str(ctx, v),
                (None, None) => "?_".into(),
            };
            format!("{} {o}", term(s.p))
        })
        .collect::<Vec<_>>()
        .join(" ; ")
}

// ------------------------------------------------------------------------------
// execution
// ------------------------------------------------------------------------------

/// What an index join read (EXPLAIN).
#[derive(Default, Debug)]
pub(super) struct Stats {
    /// distinct keys of the input
    pub keys: usize,
    /// scans started (one per cluster of keys in adjacent blocks)
    pub seeks: usize,
    /// base blocks the scans read
    pub blocks: usize,
    /// rows in the keys' ranges
    pub rows: usize,
    /// how a fused star was read
    pub mode: &'static str,
}

impl Stats {
    pub fn note(&self) -> String {
        let mode = if self.mode.is_empty() {
            String::new()
        } else {
            format!("{}: ", self.mode)
        };
        format!(
            "[{mode}{} keys, {} seeks, {} blocks, {} rows read]",
            self.keys, self.seeks, self.blocks, self.rows
        )
    }

    pub fn counters(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut m = serde_json::Map::new();
        m.insert("keys".into(), self.keys.into());
        m.insert("seeks".into(), self.seeks.into());
        m.insert("blocks".into(), self.blocks.into());
        m.insert("rowsRead".into(), self.rows.into());
        if !self.mode.is_empty() {
            m.insert("mode".into(), self.mode.into());
        }
        m
    }
}

/// Key ranges of one permutation, sorted and disjoint, computed on demand (there is one
/// per key and pattern).
enum Ranges<'a> {
    /// `prefix + [key]` for every key
    Keys { prefix: &'a [u64], keys: &'a [u64] },
    /// `[s, p, o]` (`o` when constant) per subject and star pattern, the patterns in
    /// `(p, o)` order
    Star {
        keys: &'a [u64],
        pats: &'a [(u64, Option<u64>)],
    },
    /// every row under the prefix
    All(&'a [u64]),
}

impl Ranges<'_> {
    fn len(&self) -> usize {
        match self {
            Ranges::Keys { keys, .. } => keys.len(),
            Ranges::Star { keys, pats } => keys.len() * pats.len(),
            Ranges::All(_) => 1,
        }
    }

    fn get(&self, i: usize) -> (Key, Key) {
        match self {
            Ranges::Keys { prefix, keys } => {
                let k = keys[i];
                let max = u64::MAX;
                match *prefix {
                    [] => ([k, 0, 0, 0], [k, max, max, max]),
                    [a] => ([*a, k, 0, 0], [*a, k, max, max]),
                    [a, b] => ([*a, *b, k, 0], [*a, *b, k, max]),
                    [a, b, c] => ([*a, *b, *c, k], [*a, *b, *c, k]),
                    _ => unreachable!("a probe needs a free key column"),
                }
            }
            Ranges::Star { keys, pats } => {
                let (p, o) = pats[i % pats.len()];
                let s = keys[i / pats.len()];
                (
                    [s, p, o.unwrap_or(0), 0],
                    [s, p, o.unwrap_or(u64::MAX), u64::MAX],
                )
            }
            Ranges::All(prefix) => (pad(prefix, 0), pad(prefix, u64::MAX)),
        }
    }

    /// The number of leading key columns that range `i` fixes: its rows are those whose
    /// first `depth` columns equal its lower end's.
    fn depth(&self, i: usize) -> usize {
        match self {
            Ranges::Keys { prefix, .. } => prefix.len() + 1,
            Ranges::Star { pats, .. } => 2 + pats[i % pats.len()].1.is_some() as usize,
            Ranges::All(prefix) => prefix.len(),
        }
    }

    /// The pattern a range belongs to (its position in the star's `(p, o)` order).
    fn part(&self, i: usize) -> usize {
        match self {
            Ranges::Star { pats, .. } => i % pats.len(),
            _ => 0,
        }
    }

    /// Key columns that decide whether a row lies in a range.
    fn bound_mask(&self) -> ColMask {
        match self {
            Ranges::Star { pats, .. } => {
                if pats.iter().any(|p| p.1.is_some()) {
                    0b111
                } else {
                    0b11
                }
            }
            _ if self.len() == 0 => 0,
            _ => {
                let (lo, hi) = self.get(0);
                bound_cols(&lo, &hi)
            }
        }
    }

    /// First range index in `[from, to)` whose upper end is at least `k`.
    fn seek(&self, from: usize, to: usize, k: &Key) -> usize {
        let (mut a, mut b) = (from, to);
        while a < b {
            let m = a + (b - a) / 2;
            if self.get(m).1 < *k {
                a = m + 1;
            } else {
                b = m;
            }
        }
        a
    }
}

/// The blocks `[b0, b1)` of `idx` that can hold keys in `[lo, hi]`, searched from the
/// blocks of the range before (`from`) when `gallop`, else in all blocks.
#[inline]
fn block_range(
    idx: &crate::index::PermIndex,
    lo: &Key,
    hi: &Key,
    from: (usize, usize),
    gallop: bool,
) -> (usize, usize) {
    if !gallop {
        return idx.key_block_range(lo, hi);
    }
    let m = &idx.blocks;
    let b0 = gallop_to(from.0, m.len(), |b| m[b].last < *lo);
    let b1 = gallop_to(from.1.max(b0), m.len(), |b| m[b].first <= *hi);
    (b0, b1)
}

/// Bound the work before the first row. When half the window has been
/// consumed, request only the newly exposed ranges, never the overlap.
const PREFETCH_RANGES: usize = 16_384;
// One key can span a whole permutation. Both passes stop at the same
// prefix of distinct blocks, including when a range crosses the cutoff.
const PREFETCH_BLOCKS: usize = 64;
const PREFETCH_CHECK_STEPS: u32 = 1024;

struct ReadAhead {
    until: usize,
    end: usize,
}

impl ReadAhead {
    fn after_first(start: usize, end: usize) -> Self {
        Self {
            until: start.saturating_add(PREFETCH_RANGES),
            end,
        }
    }

    #[inline]
    fn advance(&mut self, r: usize) -> Option<std::ops::Range<usize>> {
        if self.until >= self.end || r < self.until - PREFETCH_RANGES / 2 || r >= self.end {
            return None;
        }
        // A clustered scan can seek past many absent keys in one step.
        let from = self.until.max(r);
        self.until = r.saturating_add(PREFETCH_RANGES).min(self.end);
        Some(from..self.until)
    }
}

/// Start the read-ahead with the same column mask as the consuming reader.
fn prefetch(ctx: &Ctx, perm: Perm, ranges: &Ranges, cols: ColMask, rule: &RowRule) -> Result<()> {
    if ranges.len() < 2 {
        return ctx.check();
    }
    let mut mask = cols | ranges.bound_mask();
    if !matches!(rule.graph, GraphFilter::All) {
        mask |= 1 << rule.graph_col;
    }
    for &(a, b) in rule.eqs {
        mask |= (1 << a) | (1 << b);
    }
    prefetch_window(
        ctx,
        perm,
        ranges,
        mask,
        0..ranges.len().min(PREFETCH_RANGES),
    )
}

fn prefetch_window(
    ctx: &Ctx,
    perm: Perm,
    ranges: &Ranges,
    mask: ColMask,
    window: std::ops::Range<usize>,
) -> Result<()> {
    ctx.check()?;
    #[cfg(test)]
    if !ctx.opt.prefetch_blocks {
        return Ok(());
    }
    let large = ranges.len() > PREFETCH_RANGES;
    if large && !crate::index::io_hints() {
        return Ok(());
    }
    // Keep optional parallel decoding under its existing one-request
    // admission bound. A sliding window asks only for file pages.
    let decode = !large && ctx.opt.parallel_decode;
    let idx = ctx.snap.perm(perm);
    let mut last = None;
    let mut last_span: Option<(usize, (usize, usize))> = None;
    // the segments of the current block that the ranges so far read
    let mut seen: (usize, u64) = (usize::MAX, 0);
    // created at the first block the cache lacks, so a warm request builds nothing
    let mut warm: Option<crate::index::WarmColumns> = None;
    if idx.segmented() {
        // A single probe suffices for small joins. For large ones the
        // previous window can have warmed just the first shared block.
        let cached = |i| {
            let (lo, hi) = ranges.get(i);
            let (b0, b1) = idx.key_block_range(&lo, &hi);
            b0 < b1 && idx.range_cached(&ctx.snap.cache, b0, &lo, &hi, mask)
        };
        if cached(window.start) && (!large || cached(window.end - 1)) {
            return ctx.check();
        }
        // the directories the reads below search, asked for together on a cold server
        let mut steps = 0u32;
        let mut remaining = PREFETCH_BLOCKS;
        'directories: for i in window.clone() {
            steps += 1;
            if steps >= PREFETCH_CHECK_STEPS {
                steps = 0;
                ctx.check()?;
            }
            let (lo, hi) = ranges.get(i);
            let (b0, b1) = idx.key_block_range(&lo, &hi);
            for b in b0..b1 {
                steps += 1;
                if steps >= PREFETCH_CHECK_STEPS {
                    steps = 0;
                    ctx.check()?;
                }
                if last != Some(b) {
                    if remaining == 0 {
                        break 'directories;
                    }
                    remaining -= 1;
                    last = Some(b);
                    idx.prefetch_directory(b);
                }
            }
        }
        last = None;
    }
    // a check reads the clock when the request has a deadline, so the loop checks once
    // per `PREFETCH_CHECK_STEPS` ranges and blocks rather than at every one
    let mut steps = 0u32;
    let mut remaining = PREFETCH_BLOCKS;
    for i in window {
        steps += 1;
        if steps >= PREFETCH_CHECK_STEPS {
            steps = 0;
            ctx.check()?;
        }
        let (lo, hi) = ranges.get(i);
        let (b0, b1) = idx.key_block_range(&lo, &hi);
        for b in b0..b1 {
            steps += 1;
            if steps >= PREFETCH_CHECK_STEPS {
                steps = 0;
                ctx.check()?;
            }
            // Sorted, disjoint ranges can share a block only consecutively.
            if seen.0 != b {
                if remaining == 0 {
                    // Do not start a parallel decode with a partial candidate set.
                    return ctx.check();
                }
                remaining -= 1;
                seen = (b, 0);
            }
            // a range of a few rows of the block: the segments the reader decodes, asked
            // for once when consecutive ranges share them
            if let Some((lb, (s0, s1))) = last_span
                && lb == b
                && idx.segment_first(b, s0) <= lo
                && (idx.last_segment(b, s1 - 1) || hi < idx.segment_first(b, s1))
            {
                continue;
            }
            if let Some(span) = idx.read_span(&ctx.snap.cache, b, &lo, &hi, mask) {
                last_span = Some((b, span));
                // ranges that read more than a quarter of the block's segments read it
                // whole, and so do the readers after them
                seen.1 |= ((1u64 << (span.1 - span.0)) - 1) << span.0;
                if seen.1.count_ones() as usize > idx.dense_limit(b) {
                    idx.mark_dense(b);
                    last_span = None;
                    if last != Some(b) {
                        last = Some(b);
                        if idx.prefetch(&ctx.snap.cache, b, mask) && decode {
                            warm.get_or_insert_with(|| ctx.snap.cache.warm_columns(idx))
                                .add(b, mask);
                        }
                    }
                    continue;
                }
                if idx.prefetch_segments(&ctx.snap.cache, b, span, mask) && decode {
                    warm.get_or_insert_with(|| ctx.snap.cache.warm_columns(idx))
                        .add_segments(b, span, mask);
                }
                continue;
            }
            // consecutive ranges often share a block
            if last != Some(b) {
                last = Some(b);
                if idx.prefetch(&ctx.snap.cache, b, mask) && decode {
                    warm.get_or_insert_with(|| ctx.snap.cache.warm_columns(idx))
                        .add(b, mask);
                }
            }
        }
    }
    if let Some(warm) = warm {
        warm.finish(&|| ctx.check())?;
    }
    ctx.check()
}

/// Clusters of consecutive ranges read by one scan each: a range joins the cluster when
/// its first block is no further than just past the cluster's blocks, and no delta
/// change lies between it and the cluster (the scan would merge those row by row).
/// Returns the clusters as range index spans and the base blocks they read.
fn clusters(ctx: &Ctx, perm: Perm, ranges: &Ranges) -> (Vec<(usize, usize)>, usize) {
    let mut out = Vec::new();
    let blocks = visit_clusters(ctx, perm, ranges, |span| {
        out.push(span);
        Ok(())
    })
    .expect("collecting spans is infallible");
    (out, blocks)
}

fn visit_clusters(
    ctx: &Ctx,
    perm: Perm,
    ranges: &Ranges,
    mut emit: impl FnMut((usize, usize)) -> Result<()>,
) -> Result<usize> {
    let idx = ctx.snap.perm(perm);
    let pi = perm.index();
    let (ins, del) = (&ctx.snap.delta.ins[pi], &ctx.snap.delta.del[pi]);
    let delta = !ins.is_empty() || !del.is_empty();
    // Even adjacent base blocks can enclose a large virtual product.
    let layered = ctx.snap.derived_layer().is_some();
    let gallop = ctx.opt.gallop_index_join;
    let mut blocks = 0;
    // (first range, first block, end block, upper end of the last range)
    let mut cur: Option<(usize, usize, usize, Key)> = None;
    let mut at = (0, 0);
    for i in 0..ranges.len() {
        let (lo, hi) = ranges.get(i);
        let (b0, b1) = block_range(idx, &lo, &hi, at, gallop);
        at = (b0, b1);
        let join = !layered
            && cur.is_some_and(|(_, _, c1, prev)| {
                b0 <= c1
                    && !(delta && {
                        let gap = (Bound::Excluded(prev), Bound::Excluded(lo));
                        ins.intersects(gap) || del.intersects(gap)
                    })
            });
        match &mut cur {
            Some((_, _, c1, prev)) if join => {
                *c1 = (*c1).max(b1);
                *prev = hi;
            }
            _ => {
                if let Some((s, c0, c1, _)) = cur {
                    emit((s, i))?;
                    blocks += c1 - c0;
                }
                cur = Some((i, b0, b1, hi));
            }
        }
    }
    if let Some((s, c0, c1, _)) = cur {
        emit((s, ranges.len()))?;
        blocks += c1 - c0;
    }
    Ok(blocks)
}

/// How the rows of a permutation are checked: a scan's graph filter, repeated
/// variables and merged-graph duplicates.
struct RowRule<'a> {
    graph: &'a GraphFilter,
    graph_col: usize,
    eqs: &'a [(usize, usize)],
    dedup: bool,
}

/// First row in `[i, e)` of a sorted block for which `pred` holds (`pred` false, then
/// true).
fn first_row(b: &Block, mut i: usize, mut e: usize, pred: impl Fn(&Key) -> bool) -> usize {
    while i < e {
        let m = i + (e - i) / 2;
        if pred(&b.key(m)) {
            e = m;
        } else {
            i = m + 1;
        }
    }
    i
}

/// Visited work units between cancellation polls inside index-join probe readers.
const POLL_WORK: usize = 4096;

#[cfg(test)]
thread_local! {
    /// Optional test hook: countdown of reader cancellation polls after which to set
    /// `ctx.cancel = true` mid-scan (`0` = inactive).
    static CANCEL_ON_POLL: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
fn poll_cancel(ctx: &Ctx) -> Result<()> {
    #[cfg(test)]
    CANCEL_ON_POLL.with(|n| {
        let v = n.get();
        if v > 0 {
            n.set(v - 1);
            if v == 1 {
                ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    });
    ctx.check()
}

/// The table header allowance covers its slot in the probe vector.
/// Both schema vectors are built from exact-size iterators.
fn schema_bytes(width: usize) -> u64 {
    128u64.saturating_add(
        (width as u64).saturating_mul((size_of::<VarId>() + size_of::<Vec<Id>>()) as u64),
    )
}

/// Exact retained capacity bytes of one probe table, matching `cursor::capacity_bytes`.
pub(super) fn table_capacity_bytes(table: &Table) -> u64 {
    column_bytes(table)
        .saturating_add(table.vars.capacity() as u64 * size_of::<VarId>() as u64)
        .saturating_add(table.sorted.capacity() as u64 * size_of::<VarId>() as u64)
        .saturating_add(table.cols.capacity() as u64 * size_of::<Vec<Id>>() as u64)
        .saturating_add(128)
}

fn column_bytes(table: &Table) -> u64 {
    let ids = if table.cols.is_empty() {
        table.len as u64
    } else {
        table.cols.iter().map(|c| c.capacity() as u64).sum()
    };
    ids.saturating_mul(size_of::<Id>() as u64)
}

fn tables_capacity_bytes(out: &[Table]) -> u64 {
    #[cfg(test)]
    PROBE_CAPACITY_SCANS.with(|n| n.set(n.get() + 1));
    out.iter()
        .fold(0u64, |acc, t| acc.saturating_add(table_capacity_bytes(t)))
}

#[inline]
fn needs_growth(tab: &Table, add: usize) -> bool {
    add > 0
        && (tab.cols.is_empty()
            || tab
                .cols
                .iter()
                .any(|c| c.len().saturating_add(add) > c.capacity()))
}

/// The charge covers all probe tables, even when a reader sees only one.
/// The row limit applies to the current reader, including its delta scans.
struct ProbeBudget<'a> {
    bytes: u64,
    rows: usize,
    admit: &'a mut dyn FnMut(u64) -> Result<()>,
}

impl<'a> ProbeBudget<'a> {
    fn new(out: &[Table], admit: &'a mut dyn FnMut(u64) -> Result<()>) -> Result<Self> {
        let bytes = tables_capacity_bytes(out);
        admit(bytes)?;
        Ok(Self {
            bytes,
            rows: out.iter().map(Table::len).sum(),
            admit,
        })
    }

    #[inline]
    fn append(
        &mut self,
        ctx: &Ctx,
        tab: &mut Table,
        add: usize,
        write: impl FnOnce(&mut Table),
    ) -> Result<()> {
        let rows = self.rows.saturating_add(add);
        ctx.check_output_rows(rows)?;
        let growth = if needs_growth(tab, add) {
            poll_cancel(ctx)?;
            // Only this table's column storage changes. Zero-width tables
            // account for one virtual Id per row.
            let fixed = self.bytes - column_bytes(tab);
            let next = if tab.cols.is_empty() {
                tab.len.saturating_add(add) as u64
            } else {
                tab.cols
                    .iter()
                    .map(|c| {
                        sparkles_budget::sizes::vec_grown(
                            c.capacity(),
                            c.len(),
                            add,
                            size_of::<Id>(),
                        ) as u64
                    })
                    .sum()
            };
            let projected = fixed.saturating_add(next.saturating_mul(size_of::<Id>() as u64));
            (self.admit)(projected)?;
            Some(fixed)
        } else {
            None
        };
        write(tab);
        tab.len += add;
        self.rows = rows;
        if let Some(fixed) = growth {
            self.bytes = fixed.saturating_add(column_bytes(tab));
            (self.admit)(self.bytes)?;
        }
        Ok(())
    }
}

/// Append the rows of `ranges` in `perm`, read cluster by cluster, to `out[part(r)]`:
/// the key columns `cols[part(r)]` of every row of range `r` that passes `rule`.
#[allow(clippy::too_many_arguments)]
fn read_ranges(
    ctx: &Ctx,
    perm: Perm,
    ranges: &Ranges,
    clusters: &[(usize, usize)],
    cols: &[Vec<usize>],
    rule: &RowRule,
    out: &mut [Table],
    stats: &mut Stats,
    budget: &mut ProbeBudget<'_>,
) -> Result<()> {
    let mut mask = ranges.bound_mask();
    for cs in cols {
        for &c in cs {
            mask |= 1 << c;
        }
    }
    if !matches!(rule.graph, GraphFilter::All) {
        mask |= 1 << rule.graph_col;
    }
    for &(a, b) in rule.eqs {
        mask |= (1 << a) | (1 << b);
    }
    // A one-range delta fallback from the galloping reader stays within
    // its own cluster. Its caller already advances the outer window.
    let mut ahead = ReadAhead::after_first(
        clusters.first().map_or(0, |c| c.0),
        clusters.last().map_or(0, |c| c.1),
    );
    for &(c0, c1) in clusters {
        poll_cancel(ctx)?;
        if let Some(window) = ahead.advance(c0) {
            prefetch_window(ctx, perm, ranges, mask, window)?;
        }
        stats.seeks += 1;
        let mut r = c0;
        let mut last: Option<(usize, Key)> = None;
        let mut visited = 0usize;
        let (lo, _) = ranges.get(c0);
        let (_, hi) = ranges.get(c1 - 1);
        let scan_checks = std::cell::Cell::new(0usize);
        ctx.snap.scan_between_cols_checked(
            perm,
            lo,
            hi,
            mask,
            || {
                let n = scan_checks.get().wrapping_add(1);
                scan_checks.set(n);
                if n.is_multiple_of(256) {
                    poll_cancel(ctx)?;
                }
                Ok(())
            },
            |chunk| {
                match chunk {
                    Chunk::Block(b, s, e) => {
                        visited += 1;
                        let mut i = s;
                        while i < e && r < c1 {
                            let (lo, hi) = ranges.get(r);
                            let k = b.key(i);
                            if k < lo {
                                let next_i = first_row(b, i, e, |k| *k >= lo);
                                visited += (next_i - i).max(1);
                                if visited >= POLL_WORK {
                                    visited = 0;
                                    poll_cancel(ctx)?;
                                }
                                i = next_i;
                                continue;
                            }
                            if k > hi {
                                let next_r = ranges.seek(r, c1, &k);
                                visited += (next_r - r).max(1);
                                if visited >= POLL_WORK {
                                    visited = 0;
                                    poll_cancel(ctx)?;
                                }
                                r = next_r;
                                continue;
                            }
                            // the range may go on in the next chunk: `r` moves on only once
                            // a larger key is seen
                            let j = first_row(b, i, e, |k| *k > hi);
                            stats.rows += j - i;
                            visited += j - i;
                            let plain = !rule.dedup
                                && rule.eqs.is_empty()
                                && (matches!(rule.graph, GraphFilter::All)
                                    || b.cols[rule.graph_col][i..j]
                                        .iter()
                                        .all(|&g| rule.graph.accepts(g)));
                            if plain {
                                let t = ranges.part(r);
                                budget.append(ctx, &mut out[t], j - i, |tab| {
                                    for (n, &c) in cols[t].iter().enumerate() {
                                        tab.cols[n].extend(b.cols[c][i..j].iter().map(|&x| Id(x)));
                                    }
                                })?;
                            } else {
                                for (step, x) in (i..j).enumerate() {
                                    if step & (POLL_WORK - 1) == (POLL_WORK - 1) {
                                        poll_cancel(ctx)?;
                                    }
                                    push_row(
                                        ctx,
                                        rule,
                                        ranges,
                                        cols,
                                        &b.key(x),
                                        r,
                                        &mut last,
                                        out,
                                        budget,
                                    )?;
                                }
                            }
                            i = j;
                            if visited >= POLL_WORK {
                                visited = 0;
                                poll_cancel(ctx)?;
                            }
                        }
                    }
                    Chunk::Row(k) => {
                        visited += 1;
                        if r < c1 && k > ranges.get(r).1 {
                            r = ranges.seek(r, c1, &k);
                        }
                        if r < c1 && k >= ranges.get(r).0 {
                            stats.rows += 1;
                            push_row(ctx, rule, ranges, cols, &k, r, &mut last, out, budget)?;
                        }
                    }
                }
                if visited >= POLL_WORK {
                    visited = 0;
                    poll_cancel(ctx)?;
                }
                if r < c1
                    && let Some(window) = ahead.advance(r)
                {
                    prefetch_window(ctx, perm, ranges, mask, window)?;
                }
                Ok(r < c1)
            },
        )?;
        ctx.check_output_rows(budget.rows)?;
        (budget.admit)(budget.bytes)?;
    }
    Ok(())
}

/// How row `i` of a block compares with the first `d` columns of `k`.
#[inline]
fn lead_cmp(b: &Block, i: usize, k: &Key, d: usize) -> std::cmp::Ordering {
    for (c, x) in k.iter().enumerate().take(d) {
        match b.cols[c][i].cmp(x) {
            std::cmp::Ordering::Equal => {}
            o => return o,
        }
    }
    std::cmp::Ordering::Equal
}

/// Append the rows of `ranges` in `perm` to `out[part(r)]`, like [`read_ranges`], with
/// one cursor over the permutation instead of a scan per cluster. Each range finds its
/// first block by galloping over the blocks' first and last keys from the range before,
/// and its rows by galloping in the block from where the range before ended, so keys
/// that lie close together cost a few comparisons each. The cursor keeps the block it
/// is in. A range with delta changes in it is read by a scan that merges them.
#[allow(clippy::too_many_arguments)]
fn read_ranges_gallop(
    ctx: &Ctx,
    perm: Perm,
    ranges: &Ranges,
    cols: &[Vec<usize>],
    rule: &RowRule,
    out: &mut [Table],
    stats: &mut Stats,
    budget: &mut ProbeBudget<'_>,
) -> Result<()> {
    let mut mask = ranges.bound_mask();
    for cs in cols {
        for &c in cs {
            mask |= 1 << c;
        }
    }
    if !matches!(rule.graph, GraphFilter::All) {
        mask |= 1 << rule.graph_col;
    }
    for &(a, b) in rule.eqs {
        mask |= (1 << a) | (1 << b);
    }
    let idx = ctx.snap.perm(perm);
    let metas = &idx.blocks;
    let pi = perm.index();
    let (ins, del) = (&ctx.snap.delta.ins[pi], &ctx.snap.delta.del[pi]);
    let delta = !ins.is_empty() || !del.is_empty();
    let plain_rule = !rule.dedup && rule.eqs.is_empty();
    // the first block that can hold the next range, the block the cursor holds (with 0,
    // or one of its segments, with the segment plus one), and the row of what it holds
    // where the range before ended
    let mut b = 0usize;
    let mut cur: Option<(usize, usize, Block)> = None;
    // the last block whose ranges ahead `segment_part` walked
    let mut looked = usize::MAX;
    let mut row = 0usize;
    let mut visited = 0usize;
    let mut ahead = ReadAhead::after_first(0, ranges.len());
    for r in 0..ranges.len() {
        if let Some(window) = ahead.advance(r) {
            prefetch_window(ctx, perm, ranges, mask, window)?;
        }
        visited += 1;
        if visited >= POLL_WORK {
            visited = 0;
            poll_cancel(ctx)?;
        }
        let (lo, hi) = ranges.get(r);
        b = gallop_to(b, metas.len(), |x| metas[x].last < lo);
        if delta && (b == metas.len() || metas[b].first > hi) {
            // no base block reaches the range, so no deletion is in it either: its rows
            // are the delta's inserted keys, read straight from the delta
            let mut last: Option<(usize, Key)> = None;
            let mut next = Bound::Included(lo);
            let mut keys = [[0; 4]; 64];
            let mut first = true;
            loop {
                let n = ins.read_run(next, hi, &mut keys);
                let run = &keys[..n];
                if n > 0 {
                    next = Bound::Excluded(keys[n - 1]);
                }
                if run.is_empty() {
                    break;
                }
                // one seek for a range the delta holds keys in, as a merging scan counts
                stats.seeks += first as usize;
                first = false;
                stats.rows += run.len();
                visited += run.len().max(1);
                if visited >= POLL_WORK {
                    visited = 0;
                    poll_cancel(ctx)?;
                }
                for (step, k) in run.iter().enumerate() {
                    if step & (POLL_WORK - 1) == (POLL_WORK - 1) {
                        poll_cancel(ctx)?;
                    }
                    push_row(ctx, rule, ranges, cols, k, r, &mut last, out, budget)?;
                }
            }
            continue;
        }
        if delta && {
            let rng = (Bound::Included(lo), Bound::Included(hi));
            ins.intersects(rng) || del.intersects(rng)
        } {
            read_ranges(
                ctx,
                perm,
                ranges,
                &[(r, r + 1)],
                cols,
                rule,
                out,
                stats,
                budget,
            )?;
            continue;
        }
        let d = ranges.depth(r);
        let t = ranges.part(r);
        let mut last: Option<(usize, Key)> = None;
        let mut x = b;
        // the segment the range goes on in, after it reached the end of the one before
        let mut next_seg: Option<usize> = None;
        while x < metas.len() && metas[x].first <= hi {
            // a held whole block is kept, and otherwise a range of a few rows reads the
            // segments that can hold it (spec X07 §6.5)
            let part = match (&cur, next_seg) {
                (Some((cb, 0, _)), _) if *cb == x => 0,
                (_, Some(s)) => s + 1,
                // the held segment reaches the range's start: ranges come in key order, so
                // the range starts in it, and keys close together need no search
                (Some((cb, cp, held)), _)
                    if *cb == x && *cp != 0 && lead_cmp(held, held.len() - 1, &lo, d).is_ge() =>
                {
                    // a range that runs on into later segments, which may be cold, has the
                    // walk of `segment_part` over all of them before it reads any row
                    let s = *cp - 1;
                    let mut end = s + 1;
                    while !idx.last_segment(x, end - 1) && idx.segment_first(x, end) <= hi {
                        end += 1;
                    }
                    if end > s + 1 {
                        segment_part(ctx, idx, ranges, (r, x), mask, Some((s, end)), &mut looked)?
                    } else {
                        *cp
                    }
                }
                // another segment of the held block, whose columns the cache did not hold
                // whole when it was read
                (Some((cb, cp, _)), _) if *cb == x && *cp != 0 => {
                    let span = idx.segment_span(x, &lo, &hi);
                    segment_part(ctx, idx, ranges, (r, x), mask, span, &mut looked)?
                }
                _ => {
                    let span = idx.read_span(&ctx.snap.cache, x, &lo, &hi, mask);
                    segment_part(ctx, idx, ranges, (r, x), mask, span, &mut looked)?
                }
            };
            let from = match &cur {
                Some((cb, cp, _)) if *cb == x && *cp == part => Some(row),
                _ => {
                    // a block other than the next one is found by a search
                    let held = cur.as_ref().map(|(cb, _, _)| *cb);
                    if !held.is_some_and(|cb| cb + 1 == x || cb == x) {
                        stats.seeks += 1;
                    }
                    if held != Some(x) {
                        stats.blocks += 1;
                    }
                    let blk = match part {
                        0 => ctx.snap.cache.get_cols(idx, x, mask)?,
                        p => ctx.snap.cache.get_segment(idx, x, p - 1, mask, true)?,
                    };
                    cur = Some((x, part, blk));
                    None
                }
            };
            let blk = &cur.as_ref().expect("the cursor holds a block").2;
            let n = blk.len();
            let before = |i: usize| lead_cmp(blk, i, &lo, d).is_lt();
            // in a new block, with no position to start from, a binary search
            let i = match from {
                Some(from) => gallop_to(from, n, before),
                None => search(0, n, before),
            };
            let j = gallop_to(i, n, |i| lead_cmp(blk, i, &lo, d).is_le());
            stats.rows += j - i;
            visited += (j - i).max(1);
            if visited >= POLL_WORK {
                visited = 0;
                poll_cancel(ctx)?;
            }
            let plain = plain_rule
                && (matches!(rule.graph, GraphFilter::All)
                    || blk.cols[rule.graph_col][i..j]
                        .iter()
                        .all(|&g| rule.graph.accepts(g)));
            if plain {
                budget.append(ctx, &mut out[t], j - i, |tab| {
                    for (k, &c) in cols[t].iter().enumerate() {
                        tab.cols[k].extend(blk.cols[c][i..j].iter().map(|&v| Id(v)));
                    }
                })?;
            } else {
                for (step, y) in (i..j).enumerate() {
                    if step & (POLL_WORK - 1) == (POLL_WORK - 1) {
                        poll_cancel(ctx)?;
                    }
                    push_row(
                        ctx,
                        rule,
                        ranges,
                        cols,
                        &blk.key(y),
                        r,
                        &mut last,
                        out,
                        budget,
                    )?;
                }
            }
            row = j;
            if j < n {
                break;
            }
            // the range may go on in the next segment of the block, or in the next block
            if part != 0 && !idx.last_segment(x, part - 1) {
                if idx.segment_first(x, part) > hi {
                    break;
                }
                next_seg = Some(part);
                continue;
            }
            next_seg = None;
            x += 1;
        }
    }
    ctx.check_output_rows(budget.rows)?;
    (budget.admit)(budget.bytes)?;
    Ok(())
}

/// The part of block `x` that the reader of range `r` holds next: 0 for the whole
/// columns, or one more than the first segment of `span`. At the first range of a block
/// whose span has a cold segment, it reads the block whole when the ranges ahead read
/// much of it ([`dense_ahead`]), instead of segment by segment until it turns dense.
/// This also covers blocks straddling prefetch windows. `looked` keeps that walk
/// to once per block.
#[inline(always)]
fn segment_part(
    ctx: &Ctx,
    idx: &crate::index::PermIndex,
    ranges: &Ranges,
    (r, x): (usize, usize),
    mask: ColMask,
    span: Option<(usize, usize)>,
    looked: &mut usize,
) -> Result<usize> {
    let Some((s0, s1)) = span else {
        return Ok(0);
    };
    if *looked != x {
        return first_look(ctx, idx, ranges, (r, x), mask, (s0, s1), looked);
    }
    Ok(s0 + 1)
}

/// The part of [`segment_part`] at a block's first range with a cold segment, kept out of
/// line so that the code of the reader's loop does not grow with it.
#[cold]
#[inline(never)]
fn first_look(
    ctx: &Ctx,
    idx: &crate::index::PermIndex,
    ranges: &Ranges,
    (r, x): (usize, usize),
    mask: ColMask,
    (s0, s1): (usize, usize),
    looked: &mut usize,
) -> Result<usize> {
    // a range's span starts at the segment before its first key's, which a reader of the
    // range before has often just read, so any cold segment of the span counts
    if (s0..s1).any(|s| !ctx.snap.cache.has_segment(idx, x, s, mask)) {
        *looked = x;
        if dense_ahead(ctx, idx, ranges, r, x)? {
            idx.mark_dense(x);
            return Ok(0);
        }
    }
    Ok(s0 + 1)
}

/// Whether the ranges from `r` on that lie in block `x` read more than a quarter of its
/// segments, so that the reader should read the block whole now instead of reading
/// segments one by one until the block turns dense (spec X07 §6.5). Ranges come in key
/// order, so the walk stops at the first range past the block, or as soon as the answer
/// is known. Many ranges in a few segments make a long walk, which checks the request
/// every `PREFETCH_CHECK_STEPS` ranges.
#[cold]
#[inline(never)]
fn dense_ahead(
    ctx: &Ctx,
    idx: &crate::index::PermIndex,
    ranges: &Ranges,
    r: usize,
    x: usize,
) -> Result<bool> {
    let limit = idx.dense_limit(x);
    let last = idx.blocks[x].last;
    let mut seen = 0u64;
    for i in r..ranges.len() {
        if (i - r) % PREFETCH_CHECK_STEPS as usize == PREFETCH_CHECK_STEPS as usize - 1 {
            ctx.check()?;
        }
        let (lo, hi) = ranges.get(i);
        if lo > last {
            break;
        }
        match idx.segment_span(x, &lo, &hi) {
            None => return Ok(true),
            Some((s0, s1)) => seen |= ((1u64 << (s1 - s0)) - 1) << s0,
        }
        if seen.count_ones() as usize > limit {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Append row `k` of range `r` to its pattern's table if it passes `rule` (see
/// [`read_ranges`]); `last` holds the range's last row for dropping merged-graph
/// duplicates. Enforces row limits against accepted rows only and charges actual `Vec`
/// capacity before growth.
#[allow(clippy::too_many_arguments)]
fn push_row(
    ctx: &Ctx,
    rule: &RowRule,
    ranges: &Ranges,
    cols: &[Vec<usize>],
    k: &Key,
    r: usize,
    last: &mut Option<(usize, Key)>,
    out: &mut [Table],
    budget: &mut ProbeBudget<'_>,
) -> Result<()> {
    if !rule.graph.accepts(k[rule.graph_col]) || rule.eqs.iter().any(|&(a, b)| k[a] != k[b]) {
        return Ok(());
    }
    let t = ranges.part(r);
    let cs = &cols[t];
    if rule.dedup {
        let mut proj = [0u64; 4];
        for (i, &c) in cs.iter().enumerate() {
            proj[i] = k[c];
        }
        if *last == Some((r, proj)) {
            return Ok(());
        }
        *last = Some((r, proj));
    }
    budget.append(ctx, &mut out[t], 1, |tab| {
        for (i, &c) in cs.iter().enumerate() {
            tab.cols[i].push(Id(k[c]));
        }
    })
}

/// The rows of every pattern for the keys (all rows when `all`), each table sorted on
/// the key (its first column), with the pattern's filter applied. `admit` holds a live
/// charge in the query memory ledger across reading and [`filter_probes`].
fn read_probes(
    ctx: &Ctx,
    spec: &IndexJoinSpec,
    keys: &[u64],
    all: bool,
    stats: &mut Stats,
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<Vec<Table>> {
    admit(spec.probes.iter().fold(0u64, |n, p| {
        n.saturating_add(schema_bytes(p.scan.cols.len()))
    }))?;
    let mut out: Vec<Table> = spec
        .probes
        .iter()
        .map(|p| Table::new(p.scan.cols.iter().map(|c| c.1).collect()))
        .collect();
    let mut budget = ProbeBudget::new(&out, admit)?;
    let gallop = ctx.opt.gallop_index_join && ctx.snap.derived_layer().is_none();
    let star = spec.probes.len() > 1 && !all && spec.probes.iter().all(|p| p.star.is_some());
    // Only a fused star compares all the cluster lists with a subject walk.
    // A UNION streams each arm's spans directly to the reader.
    let mut per_pattern = Vec::new();
    if star {
        let cost =
            |seeks: usize, blocks: usize| seeks as f64 * SEEK_COST + blocks as f64 * BLOCK_DECODE;
        per_pattern = spec
            .probes
            .iter()
            .map(|p| {
                let ranges = Ranges::Keys {
                    prefix: &p.scan.prefix,
                    keys,
                };
                clusters(ctx, p.scan.perm, &ranges)
            })
            .collect();
        let stars: Vec<&StarPattern> = spec
            .probes
            .iter()
            .map(|p| p.star.as_ref().expect("fused patterns are star patterns"))
            .collect();
        let mut order: Vec<usize> = (0..stars.len()).collect();
        order.sort_by_key(|&i| (stars[i].p, stars[i].o.unwrap_or(0)));
        let pats: Vec<(u64, Option<u64>)> =
            order.iter().map(|&i| (stars[i].p, stars[i].o)).collect();
        let walk = Ranges::Star { keys, pats: &pats };
        let (wcl, wblocks) = clusters(ctx, Perm::Spo, &walk);
        let per_cost: f64 = per_pattern.iter().map(|(cl, b)| cost(cl.len(), *b)).sum();
        let take_walk = forced_walk().unwrap_or(cost(wcl.len(), wblocks) < per_cost);
        if take_walk {
            stats.mode = "subject runs";
            let (sc, oc) = (Perm::Spo.col_of(S), Perm::Spo.col_of(O));
            let cols: Vec<Vec<usize>> = order
                .iter()
                .map(|&i| {
                    if stars[i].o.is_some() {
                        vec![sc]
                    } else {
                        vec![sc, oc]
                    }
                })
                .collect();
            let rule = RowRule {
                graph: &stars[0].graph,
                graph_col: Perm::Spo.col_of(G),
                eqs: &[],
                dedup: stars[0].dedup,
            };
            // tables in the walk's pattern order, then back in the probes' order
            let mut parts: Vec<Table> =
                order.iter().map(|&i| std::mem::take(&mut out[i])).collect();
            let mask = cols.iter().flatten().fold(0, |m, &c| m | (1 << c));
            prefetch(ctx, Perm::Spo, &walk, mask, &rule)?;
            if gallop {
                read_ranges_gallop(
                    ctx,
                    Perm::Spo,
                    &walk,
                    &cols,
                    &rule,
                    &mut parts,
                    stats,
                    &mut budget,
                )?;
            } else {
                stats.blocks += wblocks;
                read_ranges(
                    ctx,
                    Perm::Spo,
                    &walk,
                    &wcl,
                    &cols,
                    &rule,
                    &mut parts,
                    stats,
                    &mut budget,
                )?;
            }
            for (t, &i) in parts.into_iter().zip(&order) {
                out[i] = t;
            }
            filter_probes(ctx, spec, &mut out, &mut budget)?;
            return Ok(out);
        }
        stats.mode = "per pattern";
    }
    for (i, (p, t)) in spec.probes.iter().zip(out.iter_mut()).enumerate() {
        let ranges = if all {
            Ranges::All(&p.scan.prefix)
        } else {
            Ranges::Keys {
                prefix: &p.scan.prefix,
                keys,
            }
        };
        budget.rows = 0;
        let rule = RowRule {
            graph: &p.scan.graph,
            graph_col: p.scan.graph_col,
            eqs: &p.scan.eqs,
            dedup: p.scan.dedup,
        };
        let cols = [p.scan.cols.iter().map(|c| c.0).collect::<Vec<_>>()];
        let mask = cols[0].iter().fold(0, |m, &c| m | (1 << c));
        prefetch(ctx, p.scan.perm, &ranges, mask, &rule)?;
        let out_slice = std::slice::from_mut(t);
        if gallop {
            read_ranges_gallop(
                ctx,
                p.scan.perm,
                &ranges,
                &cols,
                &rule,
                out_slice,
                stats,
                &mut budget,
            )?;
        } else {
            let mut read = |spans: &[(usize, usize)]| {
                read_ranges(
                    ctx,
                    p.scan.perm,
                    &ranges,
                    spans,
                    &cols,
                    &rule,
                    out_slice,
                    stats,
                    &mut budget,
                )
            };
            let blocks = if let Some((cl, blocks)) = per_pattern.get(i) {
                read(cl)?;
                *blocks
            } else {
                visit_clusters(ctx, p.scan.perm, &ranges, |span| read(&[span]))?
            };
            stats.blocks += blocks;
        }
    }
    filter_probes(ctx, spec, &mut out, &mut budget)?;
    Ok(out)
}

fn filter_probes(
    ctx: &Ctx,
    spec: &IndexJoinSpec,
    out: &mut [Table],
    budget: &mut ProbeBudget<'_>,
) -> Result<()> {
    debug_assert_eq!(budget.bytes, tables_capacity_bytes(out));
    // Even an unchanged owned charge can return unused cursor grant space.
    (budget.admit)(budget.bytes)?;
    let mut filtered = false;
    for (p, t) in spec.probes.iter().zip(out.iter_mut()) {
        if !p.filter.is_empty() && !t.is_empty() {
            super::exec::apply_filter(ctx, t, &p.filter)?;
            filtered = true;
        }
    }
    if filtered {
        budget.bytes = tables_capacity_bytes(out);
    }
    (budget.admit)(budget.bytes)
}

/// Row spans of each key of `keys` (sorted, distinct) in a column sorted on the key,
/// each searched from the end of the one before by galloping when `gallop`, else by a
/// binary search over the rest of the column.
fn spans(col: &[Id], keys: &[u64], gallop: bool) -> Vec<(u32, u32)> {
    let mut out = Vec::with_capacity(keys.len());
    let mut i = 0;
    for &k in keys {
        let e = if gallop {
            i = gallop_to(i, col.len(), |x| col[x].0 < k);
            gallop_to(i, col.len(), |x| col[x].0 == k)
        } else {
            i += col[i..].partition_point(|x| x.0 < k);
            i + col[i..].partition_point(|x| x.0 == k)
        };
        out.push((i as u32, e as u32));
        i = e;
    }
    out
}

/// Probe every UNION arm with one sorted set of input keys per batch.
/// Iterate input rows first, preserving the input order even across arms.
/// A missing branch column is UNDEF and every matching arm emits a row.
pub(super) fn run_union(
    ctx: &Ctx,
    spec: &IndexJoinSpec,
    left: &Table,
    vars: &[VarId],
) -> Result<(Table, Stats)> {
    let mut stats = Stats::default();
    let mut output_charge = ctx.incremental_charge()?;
    output_charge(schema_bytes(vars.len()))?;
    let mut out = Table::new(vars.to_vec());
    if left.is_empty() {
        return Ok((out, stats));
    }
    let kc = left
        .col_of(spec.key)
        .ok_or_else(|| Error::invalid("missing UNION probe key"))?;
    let col = &left.cols[kc];
    let _held = ctx.charge((col.len() as u64).saturating_mul(size_of::<u64>() as u64))?;
    let mut keys: Vec<u64> = col.iter().map(|id| id.0).collect();
    if left.sorted.first() != Some(&spec.key) {
        keys.sort_unstable();
    }
    keys.dedup();
    stats.keys = keys.len();
    let mut probe_charge = ctx.incremental_charge()?;
    let all = col.iter().any(|id| id.is_undef());
    let tables = {
        // Only one arm's column mapping is live at a time. Cluster spans
        // go straight to the reader, even when every key starts a new one.
        let width = spec
            .probes
            .iter()
            .map(|p| p.scan.cols.len())
            .max()
            .unwrap_or(0);
        let _columns = ctx.charge((width * size_of::<usize>()) as u64)?;
        read_probes(ctx, spec, &keys, all, &mut stats, &mut probe_charge)?
    };
    let mut budget = ProbeBudget::new(std::slice::from_ref(&out), &mut output_charge)?;
    let mut work = 0usize;
    for (i, key) in col.iter().enumerate() {
        if i.is_multiple_of(POLL_WORK) {
            ctx.check()?;
        }
        for table in &tables {
            let values = &table.cols[0];
            let (start, end) = if key.is_undef() {
                (0, table.len)
            } else {
                let start = values.partition_point(|v| v < key);
                (start, start + values[start..].partition_point(|v| v == key))
            };
            for j in start..end {
                work += 1;
                if work.is_multiple_of(POLL_WORK) {
                    ctx.check()?;
                }
                if table.vars.iter().enumerate().skip(1).any(|(c, v)| {
                    left.col_of(*v).is_some_and(|l| {
                        let a = left.cols[l][i];
                        !a.is_undef() && a != table.cols[c][j]
                    })
                }) {
                    continue;
                }
                budget.append(ctx, &mut out, 1, |out| {
                    for (dest, &v) in out.cols.iter_mut().zip(vars) {
                        let id = left
                            .col_of(v)
                            .map(|l| left.cols[l][i])
                            .filter(|id| !id.is_undef())
                            .or_else(|| table.col_of(v).map(|c| table.cols[c][j]))
                            .unwrap_or(Id::UNDEF);
                        dest.push(id);
                    }
                })?;
            }
        }
    }
    Ok((out, stats))
}

/// Run an index join over its input table: the rows of every input row, in input
/// order, joined with its key's rows of each pattern (nested in pattern order).
pub(super) fn run(
    ctx: &Ctx,
    spec: &IndexJoinSpec,
    left: &Table,
    vars: &[VarId],
) -> Result<(Table, Stats)> {
    let mut stats = Stats::default();
    let kc = left
        .col_of(spec.key)
        .ok_or_else(|| Error::invalid("index join key missing from its input"))?;
    let col = &left.cols[kc];
    // the planner admits keys the input always binds; an unbound one (never expected)
    // is compatible with every row, so then the patterns are read whole
    let unbound = col.iter().any(|x| x.is_undef());
    let mut keys: Vec<u64> = col.iter().filter(|x| !x.is_undef()).map(|x| x.0).collect();
    if left.sorted.first() != Some(&spec.key) {
        keys.sort_unstable();
    }
    keys.dedup();
    stats.keys = keys.len();
    if unbound {
        stats.mode = "all rows";
    }
    let _held = ctx.charge(super::ctx::table_bytes(keys.len(), 1))?;
    let mut probe_charge = ctx.incremental_charge()?;
    let rs = if left.is_empty() {
        spec.probes
            .iter()
            .map(|p| Table::new(p.scan.cols.iter().map(|c| c.1).collect()))
            .collect()
    } else {
        read_probes(ctx, spec, &keys, unbound, &mut stats, &mut probe_charge)?
    };
    let out = combine(ctx, spec, left, kc, &keys, unbound, &rs)?;
    Ok((out.project(vars), stats))
}

/// The rows of the pattern under `probe` (a triple pattern scan with its filters, sorted
/// on its key) whose key takes a value of `left`, read by probing the left side's
/// distinct keys. An OPTIONAL reads its right side so when every left row binds the
/// key: a right row with another key value is compatible with no left row, so the
/// OPTIONAL's result is the same. `None` when the pattern cannot be probed, a left row
/// leaves the key unbound, or probing the keys costs more than reading the pattern.
/// The rows come in key order, as the scan returns them.
pub(super) fn probe_for(ctx: &Ctx, probe: &Node, left: &Table) -> Result<Option<(Table, Stats)>> {
    // an application callback in the pattern's filters runs once per row the pattern
    // reads, which probing would change
    if !(ctx.opt.batched_join && ctx.opt.probed_optional) || ctx.calls_extensions {
        return Ok(None);
    }
    let Some((_, scan, filter)) = probe_leaf(probe) else {
        return Ok(None);
    };
    let Some(side) = probe_side(probe, ctx) else {
        return Ok(None);
    };
    let Some(kc) = left.col_of(side.key) else {
        return Ok(None);
    };
    let col = &left.cols[kc];
    let worth = |keys: usize| {
        side.cost(keys as f64, probe.cost)
            .is_some_and(|c| c < probe.cost)
    };
    // Probing costs more with more keys. The left side's rows bound its keys, and a
    // left side sorted on the key counts them by its runs, up to the most keys for
    // which probing pays; an unsorted one is not sorted only to find that probing does
    // not pay.
    let sorted = left.sorted.first() == Some(&side.key);
    if !worth(col.len()) {
        if !sorted || !worth(1) {
            return Ok(None);
        }
        // An empty or one-row left side has at most one key, which pays. A longer one
        // has the most keys that pay in [1, len).
        if col.len() > 1 {
            let (mut most, mut over) = (1, col.len());
            while over - most > 1 {
                let m = most + (over - most) / 2;
                if worth(m) { most = m } else { over = m }
            }
            let mut runs = 1;
            for w in col.windows(2) {
                runs += usize::from(w[0] != w[1]);
                if runs > most {
                    return Ok(None);
                }
            }
        }
    }
    if col.iter().any(|x| x.is_undef()) {
        return Ok(None);
    }
    let held = ctx.charge(super::ctx::table_bytes(col.len(), 1))?;
    let mut keys: Vec<u64> = col.iter().map(|x| x.0).collect();
    if !sorted {
        keys.sort_unstable();
    }
    keys.dedup();
    let spec = IndexJoinSpec {
        key: side.key,
        probes: vec![Probe {
            scan: scan.clone(),
            filter,
            star: None,
        }],
    };
    let mut stats = Stats {
        keys: keys.len(),
        ..Stats::default()
    };
    let mut probe_charge = ctx.incremental_charge()?;
    let mut t = if keys.is_empty() {
        Table::new(scan.cols.iter().map(|c| c.1).collect())
    } else {
        read_probes(ctx, &spec, &keys, false, &mut stats, &mut probe_charge)?
            .pop()
            .expect("one probe")
    };
    drop(held);
    // the probe table's first column is the key, read in key order
    if t.cols[0].is_sorted() {
        t.sorted = vec![side.key];
    }
    let extra = probe
        .vars
        .iter()
        .filter(|v| t.col_of(**v).is_none())
        .count();
    probe_charge(
        table_capacity_bytes(&t)
            .saturating_add(t.len as u64 * extra as u64 * size_of::<Id>() as u64)
            .saturating_add(probe.vars.len() as u64 * 40),
    )?;
    let projected = t.project(&probe.vars);
    probe_charge(table_capacity_bytes(&projected))?;
    Ok(Some((projected, stats)))
}

/// Prepared right-side probe plan for streaming cursor `LeftJoin` optional-probe:
/// reuses [`probe_leaf`] / [`probe_side`] eligibility and [`probe_for`]'s cost
/// threshold so bounded left-side batches probe the right-side pattern directly
/// instead of materializing the full right-hand scan.
pub(super) struct OptionalProbeSpec {
    pub spec: IndexJoinSpec,
    pub key: VarId,
    pub right_vars: Vec<VarId>,
    pub right_desc: String,
    /// Maximum cumulative distinct keys for which probing costs less than scanning
    /// the right pattern whole.
    pub max_keys: usize,
}

impl OptionalProbeSpec {
    /// Build a cursor optional-probe spec for a `Kind::LeftJoin` node when its right
    /// child is a probeable, non-observable pattern sorted on a variable that the left
    /// child certainly binds and probing at least one key beats scanning the right side.
    pub(super) fn new(ctx: &Ctx, node: &Node) -> Option<Self> {
        let Kind::LeftJoin { expr } = &node.kind else {
            return None;
        };
        if !(ctx.opt.batched_join && ctx.opt.probed_optional) || ctx.calls_extensions {
            return None;
        }
        if expr
            .as_ref()
            .is_some_and(|e| super::exprcache::observable(ctx, e).is_some())
        {
            return None;
        }
        let left = node.children.first()?;
        let right = node.children.get(1)?;
        if super::join::inequality::node_observable(ctx, right) {
            return None;
        }
        let (_, scan, filter) = probe_leaf(right)?;
        if filter
            .iter()
            .any(|e| super::exprcache::observable(ctx, e).is_some())
        {
            return None;
        }
        let side = probe_side(right, ctx)?;
        if !left.vars.contains(&side.key) || !left.certain.contains(&side.key) {
            return None;
        }
        let worth = |keys: usize| {
            side.cost(keys as f64, right.cost)
                .is_some_and(|c| c < right.cost)
        };
        if !worth(1) {
            return None;
        }
        // Binary search the exact largest distinct-key count for which probing beats
        // scanning the full right pattern.
        let cap = (side.rows.ceil() as usize).max(1);
        let mut lo = 1usize;
        let mut hi = 1usize;
        while hi < cap && worth(hi) {
            lo = hi;
            hi = hi.saturating_mul(2).min(cap);
        }
        if worth(hi) {
            lo = hi;
        } else {
            while hi - lo > 1 {
                let mid = lo + (hi - lo) / 2;
                if worth(mid) {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
        }
        Some(Self {
            spec: IndexJoinSpec {
                key: side.key,
                probes: vec![Probe {
                    scan: scan.clone(),
                    filter,
                    star: None,
                }],
            },
            key: side.key,
            right_vars: right.vars.clone(),
            right_desc: right.desc.clone(),
            max_keys: lo,
        })
    }

    /// Probe the right-side pattern for `keys` (sorted, distinct, non-UNDEF) and
    /// accumulate index-join statistics into `stats`, returning the projected table
    /// alongside the live [`OwnedCharge`] carried continuously across reading,
    /// [`filter_probes`], and projection.
    pub(super) fn probe_keys(
        &self,
        ctx: &Arc<Ctx>,
        keys: &[u64],
        stats: &mut Stats,
    ) -> Result<(Table, OwnedCharge)> {
        ctx.check()?;
        stats.keys = stats.keys.saturating_add(keys.len());
        let mut charge = OwnedCharge::new(ctx, 0)?;
        let mut t = if keys.is_empty() {
            let t = Table::new(self.spec.probes[0].scan.cols.iter().map(|c| c.1).collect());
            charge.resize(table_capacity_bytes(&t))?;
            t
        } else {
            read_probes(ctx, &self.spec, keys, false, stats, &mut |b| {
                charge.resize(b)
            })?
            .pop()
            .expect("one probe")
        };
        if !t.cols.is_empty() && t.cols[0].is_sorted() {
            t.sorted = vec![self.key];
        }
        // Charge any missing UNDEF columns before projecting, then reconcile to the
        // projected table's actual capacity without releasing the live lease.
        let extra = self
            .right_vars
            .iter()
            .filter(|v| t.col_of(**v).is_none())
            .count();
        charge.resize(
            table_capacity_bytes(&t)
                .saturating_add(t.len as u64 * extra as u64 * size_of::<Id>() as u64)
                .saturating_add(self.right_vars.len() as u64 * 40),
        )?;
        let t = t.project(&self.right_vars);
        charge.resize(table_capacity_bytes(&t))?;
        Ok((t, charge))
    }
}

/// Whether the second column is ordered within every primary-key span. Check the
/// actual table so alternate readers and filtered scans retain their fallback.
fn ordered_secondary(ctx: &Ctx, table: &Table) -> Result<bool> {
    for i in 0..table.len().saturating_sub(1) {
        if i % 4096 == 0 {
            ctx.check()?;
        }
        if table.cols[0][i] == table.cols[0][i + 1] && table.cols[1][i] > table.cols[1][i + 1] {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Join every input row with the rows of its key in each pattern's table.
fn combine(
    ctx: &Ctx,
    spec: &IndexJoinSpec,
    left: &Table,
    kc: usize,
    keys: &[u64],
    unbound: bool,
    rs: &[Table],
) -> Result<Table> {
    let m = rs.len();
    // The odometer increments the last valid row to its exclusive end.
    crate::sparql::table::row_end(left.len)?;
    for right in rs {
        crate::sparql::table::row_end(right.len)?;
    }
    // the patterns' other variables: shared with the input (checked, filled where the
    // input leaves them unbound), shared between patterns (checked), or new
    let mut shared: Vec<(usize, usize, usize)> = Vec::new();
    let mut across: Vec<((usize, usize), (usize, usize))> = Vec::new();
    let mut new: Vec<(usize, usize)> = Vec::new();
    for (k, t) in rs.iter().enumerate() {
        for (c, v) in t.vars.iter().enumerate().skip(1) {
            if let Some(lc) = left.col_of(*v) {
                shared.push((lc, k, c));
            } else if let Some(&(k0, c0)) = new.iter().find(|(k0, c0)| rs[*k0].vars[*c0] == *v) {
                across.push(((k0, c0), (k, c)));
            } else {
                new.push((k, c));
            }
        }
    }
    let width = left.width() + new.len() + 1;
    let gallop = ctx.opt.gallop_index_join;
    // the spans of each key in every pattern, a row of `m` per key
    let rows_of = |keys: &[u64]| -> Vec<(u32, u32)> {
        let per: Vec<Vec<(u32, u32)>> =
            rs.iter().map(|t| spans(&t.cols[0], keys, gallop)).collect();
        (0..keys.len())
            .flat_map(|x| per.iter().map(move |p| p[x]))
            .collect()
    };
    let key_spans = rows_of(keys);
    // an unbound input key ranges over every key the first pattern holds
    let all_spans = if unbound {
        let mut ks: Vec<u64> = rs[0].cols[0].iter().map(|x| x.0).collect();
        ks.dedup();
        rows_of(&ks)
    } else {
        Vec::new()
    };
    let mut li: Vec<u32> = Vec::new();
    let mut pj: Vec<Vec<u32>> = vec![Vec::new(); m];
    let mut js: Vec<u32> = vec![0; m];
    // A two-column probe can share both variables with the input. Selecting only
    // its primary key then compares each input row with the key's whole fanout.
    // Narrow that span by the bound secondary key before forming combinations.
    let secondary = if m == 1
        && rs[0].width() == 2
        && let Some(&(lc, _, _)) = shared.iter().find(|&&(_, k, c)| k == 0 && c == 1)
        && ordered_secondary(ctx, &rs[0])?
    {
        Some(lc)
    } else {
        None
    };
    let compatible = |i: usize, js: &[u32]| {
        #[cfg(test)]
        COMBINE_CANDIDATES.with(|n| n.set(n.get() + 1));
        shared.iter().all(|&(lc, k, c)| {
            let a = left.cols[lc][i];
            a.is_undef() || a == rs[k].cols[c][js[k] as usize]
        }) && across.iter().all(|&((k0, c0), (k1, c1))| {
            rs[k0].cols[c0][js[k0] as usize] == rs[k1].cols[c1][js[k1] as usize]
        })
    };
    // the product of input row `i` with one key's spans, the first pattern outermost
    let emit = |i: usize,
                spans: &[(u32, u32)],
                js: &mut [u32],
                li: &mut Vec<u32>,
                pj: &mut [Vec<u32>]|
     -> Result<()> {
        let narrowed;
        let spans = if let Some(lc) = secondary.filter(|&lc| !left.cols[lc][i].is_undef()) {
            let (start, end) = spans[0];
            let values = &rs[0].cols[1][start as usize..end as usize];
            let value = left.cols[lc][i];
            let lo = values.partition_point(|v| *v < value);
            let hi = values.partition_point(|v| *v <= value);
            narrowed = [(start + lo as u32, start + hi as u32)];
            &narrowed[..]
        } else {
            spans
        };
        if spans.iter().any(|(s, e)| s >= e) {
            return Ok(());
        }
        let product = spans
            .iter()
            .fold(1usize, |n, (s, e)| n.saturating_mul((e - s) as usize));
        if product > 1024 {
            ctx.check_output(li.len().saturating_add(product), width)?;
        }
        for (j, s) in js.iter_mut().zip(spans) {
            *j = s.0;
        }
        loop {
            if compatible(i, js) {
                li.push(i as u32);
                for (k, &j) in js.iter().enumerate() {
                    pj[k].push(j);
                }
            }
            // next combination: the last pattern varies fastest
            let mut k = m;
            loop {
                if k == 0 {
                    return Ok(());
                }
                k -= 1;
                js[k] += 1;
                if js[k] < spans[k].1 {
                    break;
                }
                js[k] = spans[k].0;
            }
        }
    };
    // an input whose key column is in order, flagged so or not, finds each key from the
    // one before
    let sorted_key = left.sorted.first() == Some(&spec.key)
        || (gallop && !unbound && left.cols[kc].windows(2).all(|w| w[0] <= w[1]));
    let mut x = 0usize;
    for i in 0..left.len() {
        if i % 4096 == 0 {
            ctx.check()?;
            ctx.check_output(li.len(), width)?;
        }
        let v = left.cols[kc][i];
        if v.is_undef() {
            for row in all_spans.chunks(m) {
                emit(i, row, &mut js, &mut li, &mut pj)?;
            }
            continue;
        }
        x = if sorted_key && gallop {
            gallop_to(x, keys.len(), |k| keys[k] < v.0)
        } else if sorted_key {
            x + keys[x..].partition_point(|k| *k < v.0)
        } else {
            keys.partition_point(|k| *k < v.0)
        };
        emit(i, &key_spans[x * m..(x + 1) * m], &mut js, &mut li, &mut pj)?;
    }
    ctx.check_output(li.len(), width)?;
    // the input's columns, the key and shared variables filled from the patterns where
    // the input leaves them unbound, then the new columns
    let mut vars = left.vars.clone();
    let mut cols = Vec::with_capacity(width);
    let mut filled: Vec<VarId> = Vec::new();
    for (lc, col) in left.cols.iter().enumerate() {
        let fill = if lc == kc {
            unbound.then_some((0, 0))
        } else {
            shared.iter().find(|s| s.0 == lc).map(|s| (s.1, s.2))
        };
        if fill.is_some() {
            filled.push(left.vars[lc]);
        }
        cols.push(
            li.iter()
                .enumerate()
                .map(|(n, &i)| {
                    let v = col[i as usize];
                    match fill {
                        Some((k, c)) if v.is_undef() => rs[k].cols[c][pj[k][n] as usize],
                        _ => v,
                    }
                })
                .collect(),
        );
    }
    for &(k, c) in &new {
        vars.push(rs[k].vars[c]);
        cols.push(pj[k].iter().map(|&j| rs[k].cols[c][j as usize]).collect());
    }
    let sorted = left
        .sorted
        .iter()
        .take_while(|v| !filled.contains(v))
        .copied()
        .collect();
    Ok(Table {
        vars,
        cols,
        len: li.len(),
        sorted,
    })
}

#[cfg(test)]
mod prefetch_tests {
    use super::*;
    use crate::index::ALL_COLS;
    use crate::store::{Store, StoreOptions};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    /// The rule of a scan of the default graph: no graph column, no repeated variables.
    fn rule() -> RowRule<'static> {
        RowRule {
            graph: &GraphFilter::All,
            graph_col: Perm::Spo.col_of(G),
            eqs: &[],
            dedup: false,
        }
    }

    #[test]
    fn read_ahead_is_bounded_and_never_repeats_the_overlap() {
        let size = PREFETCH_RANGES;
        for end in [0, 1, size - 1, size, size + 1, 3 * size + 7] {
            let mut ahead = ReadAhead::after_first(0, end);
            let mut covered = size.min(end);
            for r in 0..end {
                if let Some(window) = ahead.advance(r) {
                    assert_eq!(window.start, covered);
                    assert_eq!(r + size / 2, window.start);
                    assert!(!window.is_empty());
                    assert!(window.end <= end && window.end <= r + size);
                    covered = window.end;
                }
                assert!(r < covered);
            }
            assert_eq!(covered, end);
        }
        let mut ahead = ReadAhead::after_first(0, 9 * size);
        assert_eq!(ahead.advance(5 * size), Some(5 * size..6 * size));
        assert_eq!(ahead.advance(5 * size), None);
        assert_eq!(ahead.advance(9 * size), None);
        assert_eq!(
            ReadAhead::after_first(5 * size, 5 * size + 1).advance(5 * size),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn high_fanout_ranges_share_one_block_allowance_per_window() {
        use crate::index::{PermIndex, PermWriter};

        if !crate::index::io_hints() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut writer = PermWriter::create(dir.path(), Perm::Spo).unwrap();
        // One block for the first key, then more than a full window for the next.
        for i in 0..(PREFETCH_BLOCKS + 2) * BLOCK_ROWS {
            writer
                .push([u64::from(i >= BLOCK_ROWS), 1, i as u64, 0])
                .unwrap();
        }
        writer.finish(dir.path(), Perm::Spo).unwrap();
        let idx = PermIndex::open(dir.path(), Perm::Spo).unwrap();
        assert!(idx.segmented());
        let store = Store::in_memory(StoreOptions::default());
        let mut snap = (*store.snapshot()).clone();
        drop(store);
        Arc::get_mut(&mut snap.generation).unwrap().perms[Perm::Spo.index()] = idx;
        let ctx = Ctx::new(Arc::new(snap));
        let keys: Vec<_> = (0..=PREFETCH_RANGES as u64).collect();
        let ranges = Ranges::Keys {
            prefix: &[],
            keys: &keys,
        };
        let idx = ctx.snap.perm(Perm::Spo);
        let trace = idx.trace_hints();
        prefetch(&ctx, Perm::Spo, &ranges, ALL_COLS, &rule()).unwrap();
        let spans = trace.spans();
        assert_eq!(spans.len(), PREFETCH_BLOCKS);
        let cutoff = idx.blocks[PREFETCH_BLOCKS].offset as usize;
        assert!(spans.iter().all(|&(_, end)| end <= cutoff));
        for b in 0..idx.blocks.len() {
            assert_eq!(idx.directory_hinted(b), b < PREFETCH_BLOCKS);
        }
    }

    #[test]
    fn later_windows_observe_cancellation_and_deadlines() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        let keys: Vec<u64> = (0..PREFETCH_RANGES as u64 + 1).collect();
        let ranges = Ranges::Keys {
            prefix: &[],
            keys: &keys,
        };
        let tail = PREFETCH_RANGES..keys.len();
        ctx.cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            prefetch_window(&ctx, Perm::Spo, &ranges, ALL_COLS, tail.clone()),
            Err(Error::Cancelled)
        ));
        ctx.cancel.store(false, Ordering::Relaxed);
        ctx.deadline = Some(Instant::now());
        assert!(matches!(
            prefetch_window(&ctx, Perm::Spo, &ranges, ALL_COLS, tail),
            Err(Error::Timeout)
        ));
    }

    /// A prefetch checks the request a bounded number of times, not once per range and
    /// block: with a deadline each check reads the clock (spec X07 §9, gate 4).
    #[test]
    fn prefetch_checks_the_request_a_bounded_number_of_times() {
        let store = Store::in_memory(StoreOptions::default());
        let keys: Vec<u64> = (0..1000).collect();
        let ranges = Ranges::Keys {
            prefix: &[],
            keys: &keys,
        };
        let mut ctx = Ctx::new(store.snapshot());
        ctx.deadline = Some(Instant::now() + Duration::from_secs(600));
        let before = crate::sparql::ctx::CHECKS.with(|n| n.get());
        prefetch(&ctx, Perm::Spo, &ranges, ALL_COLS, &rule()).unwrap();
        let checks = crate::sparql::ctx::CHECKS.with(|n| n.get()) - before;
        assert!(checks <= 4, "{checks} checks for 1,000 ranges");
    }

    #[test]
    fn prefetch_propagates_request_checks_even_when_optional_work_is_disabled() {
        let store = Store::in_memory(StoreOptions::default());
        let ranges = Ranges::Keys {
            prefix: &[],
            keys: &[1, 2],
        };
        for enabled in [false, true] {
            let mut ctx = Ctx::new(store.snapshot());
            ctx.opt.prefetch_blocks = enabled;
            ctx.opt.parallel_decode = enabled;
            ctx.cancel.store(true, Ordering::Relaxed);
            assert!(matches!(
                prefetch(&ctx, Perm::Spo, &ranges, ALL_COLS, &rule()),
                Err(Error::Cancelled)
            ));
            ctx.cancel.store(false, Ordering::Relaxed);
            ctx.deadline = Some(Instant::now() - Duration::from_secs(1));
            assert!(matches!(
                prefetch(&ctx, Perm::Spo, &ranges, ALL_COLS, &rule()),
                Err(Error::Timeout)
            ));
            ctx.deadline = None;
            prefetch(&ctx, Perm::Spo, &ranges, ALL_COLS, &rule()).unwrap();
        }
    }
}

#[cfg(test)]
mod combine_tests {
    use super::*;
    use crate::error::{Budget, BudgetKind};
    use crate::store::{Store, StoreOptions};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    fn spec() -> IndexJoinSpec {
        IndexJoinSpec {
            key: 0,
            probes: vec![Probe {
                scan: ScanSpec {
                    perm: Perm::Pos,
                    prefix: vec![7],
                    cols: vec![(1, 0), (2, 1)],
                    eqs: Vec::new(),
                    graph: GraphFilter::All,
                    graph_col: 3,
                    dedup: false,
                    src: None,
                },
                filter: Vec::new(),
                star: None,
            }],
        }
    }

    fn table(rows: &[[u64; 2]]) -> Table {
        let mut table = Table::new(vec![0, 1]);
        for row in rows {
            table.push_row(&[Id(row[0]), Id(row[1])]);
        }
        table.sorted = vec![0];
        table
    }

    fn run(ctx: &Ctx, left: &Table, right: Table) -> Result<Table> {
        let mut keys: Vec<u64> = left.cols[0]
            .iter()
            .filter(|v| !v.is_undef())
            .map(|v| v.0)
            .collect();
        keys.sort_unstable();
        keys.dedup();
        let unbound = left.cols[0].iter().any(|v| v.is_undef());
        combine(ctx, &spec(), left, 0, &keys, unbound, &[right])
    }

    fn rows(table: &Table) -> Vec<(u64, u64)> {
        table.cols[0]
            .iter()
            .zip(&table.cols[1])
            .map(|(a, b)| (a.0, b.0))
            .collect()
    }

    #[test]
    fn bound_secondary_keys_avoid_enumerating_the_primary_span() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let left = Table {
            vars: vec![0, 1],
            cols: vec![vec![Id(10); 128], (1000..1128).map(Id).collect()],
            len: 128,
            sorted: vec![0, 1],
        };
        let right = Table {
            vars: vec![0, 1],
            cols: vec![vec![Id(10); 4096], (1000..5096).map(Id).collect()],
            len: 4096,
            sorted: vec![0, 1],
        };
        COMBINE_CANDIDATES.with(|n| n.set(0));
        let output = combine(&ctx, &spec(), &left, 0, &[10], false, &[right]).unwrap();
        assert_eq!(output.cols, left.cols);
        assert_eq!(output.len(), left.len());
        let candidates = COMBINE_CANDIDATES.with(|n| n.get());
        assert_eq!(candidates, 128, "physical candidates checked");
    }

    #[test]
    fn secondary_spans_preserve_duplicates_unbound_rows_and_input_order() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let left = table(&[[10, 1001], [10, 1001], [10, 0], [20, 1003], [20, 9999]]);
        let right = table(&[[10, 1000], [10, 1001], [10, 1001], [20, 1003]]);
        let output = run(&ctx, &left, right).unwrap();
        assert_eq!(
            rows(&output),
            vec![
                (10, 1001),
                (10, 1001),
                (10, 1001),
                (10, 1001),
                (10, 1000),
                (10, 1001),
                (10, 1001),
                (20, 1003),
            ]
        );
    }

    #[test]
    fn secondary_spans_fill_an_unbound_primary_key() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let left = table(&[[0, 1001], [10, 0]]);
        let right = table(&[[10, 1001], [10, 1002], [20, 1001], [20, 1003]]);
        assert_eq!(
            rows(&run(&ctx, &left, right).unwrap()),
            vec![(10, 1001), (20, 1001), (10, 1001), (10, 1002)]
        );
    }

    #[test]
    fn unordered_secondary_values_keep_the_complete_compatibility_scan() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let left = table(&[[10, 1001]]);
        let right = table(&[[10, 1002], [10, 1001], [10, 1000]]);
        COMBINE_CANDIDATES.with(|n| n.set(0));
        assert_eq!(rows(&run(&ctx, &left, right).unwrap()), vec![(10, 1001)]);
        assert_eq!(COMBINE_CANDIDATES.with(|n| n.get()), 3);
    }

    #[test]
    fn narrowed_and_fallback_combinations_keep_resource_checks() {
        let store = Store::in_memory(StoreOptions::default());
        for secondary_bound in [true, false] {
            let value = if secondary_bound { 1001 } else { 0 };
            let left = table(&[[10, value], [10, value]]);
            let right = table(&[[10, 1001], [10, 1001]]);
            let mut ctx = Ctx::new(store.snapshot());
            ctx.max_rows = 3;
            assert!(matches!(
                run(&ctx, &left, right.clone()),
                Err(Error::BudgetExceeded(Budget {
                    kind: BudgetKind::Rows,
                    ..
                }))
            ));
            let mut ctx = Ctx::new(store.snapshot());
            ctx.max_rows_produced = 3;
            assert!(matches!(
                run(&ctx, &left, right.clone()),
                Err(Error::BudgetExceeded(Budget {
                    kind: BudgetKind::RowsProduced,
                    ..
                }))
            ));
            let mut ctx = Ctx::new(store.snapshot());
            ctx.mem_limit = 1;
            assert!(matches!(
                run(&ctx, &left, right.clone()),
                Err(Error::BudgetExceeded(Budget {
                    kind: BudgetKind::Memory,
                    ..
                }))
            ));
            let ctx = Ctx::new(store.snapshot());
            ctx.cancel.store(true, Ordering::Relaxed);
            assert!(matches!(
                run(&ctx, &left, right.clone()),
                Err(Error::Cancelled)
            ));
            let mut ctx = Ctx::new(store.snapshot());
            ctx.deadline = Some(Instant::now() - Duration::from_secs(1));
            assert!(matches!(run(&ctx, &left, right), Err(Error::Timeout)));
        }
    }
}

#[cfg(test)]
mod dense_ahead_tests {
    use super::*;
    use crate::io::{RdfFormat, Source};
    use crate::store::{Store, StoreOptions};

    #[test]
    fn sparse_union_streams_clusters_within_the_admitted_schema_budget() {
        let store = Store::in_memory(StoreOptions::default());
        // Interleaved delta rows split every two adjacent probe keys.
        let data: String = (0..512)
            .map(|i| format!("<urn:s> <urn:p> {} . ", 2 * i + 1))
            .collect();
        crate::sparql::update::update(
            &store,
            &format!("INSERT DATA {{ {data} }}"),
            &Default::default(),
        )
        .unwrap();
        let snap = store.snapshot();
        let mut left = Table::new(vec![0]);
        for i in 0..512 {
            left.push_row(&[Id::from_i64(2 * i).unwrap()]);
        }
        let probe = Probe {
            scan: ScanSpec {
                perm: Perm::Pos,
                prefix: vec![snap.lookup_iri("urn:p").unwrap().0],
                cols: vec![(1, 0), (2, 1)],
                eqs: Vec::new(),
                graph: GraphFilter::Default,
                graph_col: 3,
                dedup: false,
                src: None,
            },
            star: None,
            filter: Vec::new(),
        };
        let spec = IndexJoinSpec {
            key: 0,
            probes: vec![probe; 8],
        };
        let schemas = 9 * table_capacity_bytes(&Table::new(vec![0, 1]));
        let keys = (left.len() * size_of::<u64>()) as u64;
        let columns = (2 * size_of::<usize>()) as u64;
        let mut ctx = Ctx::new(snap.clone());
        ctx.opt.gallop_index_join = false;
        ctx.mem_limit = schemas + keys + columns;
        let (out, stats) = run_union(&ctx, &spec, &left, &[0, 1]).unwrap();
        assert!(out.is_empty());
        assert_eq!(stats.seeks, left.len() * spec.probes.len());
        assert_eq!(ctx.live_bytes(), 0);
        let mut tight = Ctx::new(snap);
        tight.opt.gallop_index_join = false;
        tight.mem_limit = ctx.mem_limit - 1;
        assert!(matches!(run_union(&tight, &spec, &left, &[0, 1]),
            Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory && b.requested == ctx.mem_limit));
        assert_eq!(tight.live_bytes(), 0);
    }

    #[test]
    fn probe_growth_keeps_one_live_charge_without_rescanning_siblings() {
        use crate::error::BudgetKind;
        use crate::sparql::query_memory::LEDGER_OPS;

        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"@prefix e: <http://e/> . e:s e:p 1,2,3,4 ; e:q 7,8 .".to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        // One range also visits the delta, crossing a column growth boundary.
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <http://e/s> <http://e/p> 5,6 }",
            &crate::sparql::QueryOptions::default(),
        )
        .unwrap();
        let snap = store.snapshot();
        let keys = [snap.lookup_iri("http://e/s").unwrap().0];
        let probe = |iri: &str, var| {
            let scan = ScanSpec {
                perm: Perm::Pso,
                prefix: vec![snap.lookup_iri(iri).unwrap().0],
                cols: vec![(Perm::Pso.col_of(S), 0), (Perm::Pso.col_of(O), var)],
                eqs: Vec::new(),
                graph: GraphFilter::All,
                graph_col: Perm::Pso.col_of(G),
                dedup: false,
                src: None,
            };
            Probe {
                star: star_pattern(&scan, 0),
                scan,
                filter: Vec::new(),
            }
        };
        let spec = IndexJoinSpec {
            key: 0,
            probes: vec![probe("http://e/q", 1), probe("http://e/p", 2)],
        };
        for gallop in [false, true] {
            for walk in [false, true] {
                let read = |ctx: &Ctx, admit: &mut dyn FnMut(u64) -> Result<()>| {
                    let previous = FORCE_WALK.with(|f| f.replace(Some(walk)));
                    let result =
                        read_probes(ctx, &spec, &keys, false, &mut Stats::default(), admit);
                    FORCE_WALK.with(|f| f.set(previous));
                    result
                };
                let mut ctx = Ctx::new(snap.clone());
                ctx.opt.gallop_index_join = gallop;
                // A subject walk has one reader. Separate patterns each get their own.
                ctx.max_rows = if walk { 8 } else { 6 };
                let charge = ctx.charge(0).unwrap();
                PROBE_CAPACITY_SCANS.with(|n| n.set(0));
                let mut changes = 0;
                let out = read(&ctx, &mut |bytes| {
                    if bytes != charge.bytes() {
                        changes += 1;
                    }
                    charge.resize(bytes)
                })
                .unwrap();
                let scans = PROBE_CAPACITY_SCANS.with(std::cell::Cell::get);
                assert_eq!([out[0].len(), out[1].len()], [2, 6]);
                assert_eq!(out[0].vars, [0, 1]);
                assert_eq!(out[1].vars, [0, 2]);
                let retained = tables_capacity_bytes(&out);
                assert_eq!(charge.bytes(), retained);
                // Allow the initial measurement and one debug reconciliation.
                assert!(scans <= 2, "walk={walk}, gallop={gallop}, scans={scans}");
                drop(out);
                drop(charge);

                ctx.max_rows -= 1;
                assert!(matches!(
                    read(&ctx, &mut |_| Ok(())),
                    Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows
                ));
                let mut limited = Ctx::new(snap.clone());
                limited.opt.gallop_index_join = gallop;
                limited.mem_limit = retained - 1;
                let held = limited.charge(0).unwrap();
                assert!(matches!(
                    read(&limited, &mut |bytes| held.resize(bytes)),
                    Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
                ));
                assert!(held.bytes() < retained);

                // Run the same star through the real cursor accounting path. Each
                // changed size needs one lock, including the initial admission.
                let mut left = Table::new(vec![0]);
                left.push_row(&[Id(keys[0])]);
                let join = |ctx: &Ctx| {
                    let previous = FORCE_WALK.with(|f| f.replace(Some(walk)));
                    let result = run(ctx, &spec, &left, &[0, 1, 2]);
                    FORCE_WALK.with(|f| f.set(previous));
                    result
                };
                let mut cursor = Ctx::new(snap.clone());
                cursor.opt.gallop_index_join = gallop;
                cursor.enable_cursor_accounting().unwrap();
                let live = super::super::ctx::table_bytes(1, 1) + retained;
                cursor.mem_limit = live - 1;
                assert!(matches!(
                    join(&cursor),
                    Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
                        && b.requested == live
                ));
                assert!(cursor.has_mem_refusal());
                assert_eq!(cursor.live_bytes(), 0);

                let mut cursor = Ctx::new(snap.clone());
                cursor.opt.gallop_index_join = gallop;
                cursor.enable_cursor_accounting().unwrap();
                // Combine checks twelve rows with three variables and one extra slot.
                cursor.mem_limit = live + super::super::ctx::table_bytes(12, 4);
                let before = LEDGER_OPS.with(std::cell::Cell::get);
                let (joined, _) = join(&cursor).unwrap();
                let locks = LEDGER_OPS.with(std::cell::Cell::get) - before;
                assert_eq!(joined.len(), 12);
                assert_eq!(cursor.live_bytes(), 0);
                assert_eq!(cursor.mem_peak(), cursor.mem_limit);
                assert!(!cursor.has_mem_refusal());
                // Three locks for keys, two for probe owner lookup and release,
                // and two per output check in combine.
                assert!(locks <= changes + 9, "{locks} locks for {changes} changes");
            }
        }
    }

    #[test]
    fn bounds_include_every_suffix_of_the_fixed_prefix() {
        let check = |ranges: Ranges<'_>, i, prefix: &[u64]| {
            assert_eq!(ranges.get(i), (pad(prefix, 0), pad(prefix, u64::MAX)));
        };
        let keys = [3, 7];
        for n in 0..=3 {
            let prefix = &[2, 4, 6][..n];
            check(
                Ranges::Keys {
                    prefix,
                    keys: &keys,
                },
                1,
                &[prefix, &[7]].concat(),
            );
        }
        let pats = [(4, None), (6, Some(0)), (8, Some(u64::MAX))];
        for (i, prefix) in [&[7, 4][..], &[7, 6, 0], &[7, 8, u64::MAX]]
            .into_iter()
            .enumerate()
        {
            check(
                Ranges::Star {
                    keys: &keys,
                    pats: &pats,
                },
                i + pats.len(),
                prefix,
            );
        }
    }

    /// A segmented generation with one predicate over 80,000 subjects, and a block of its
    /// PSO rows that holds many segments.
    fn store() -> (tempfile::TempDir, Store) {
        store_of(1)
    }

    /// [`store`] with `rows` values per subject, so that subjects cross segment bounds.
    fn store_of(rows: usize) -> (tempfile::TempDir, Store) {
        store_with(|_| rows)
    }

    /// [`store`] with `rows(i)` values for subject `i`.
    fn store_with(rows: impl Fn(u64) -> usize) -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let mut nt = String::new();
        for i in 0..80_000u64 {
            for v in 0..rows(i) {
                nt.push_str(&format!("<http://e/s{i:06}> <http://e/p> \"v{i}-{v}\" .\n"));
            }
        }
        s.load(&[Source::from_bytes(
            nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
        (dir, s)
    }

    #[test]
    fn large_clustered_and_galloping_reads_preserve_all_subjects() {
        let (_dir, s) = store();
        let snap = s.snapshot();
        let idx = snap.perm(Perm::Pso);
        let mut keys = Vec::new();
        for b in 0..idx.blocks.len() {
            let block = idx.decode_block(b).unwrap();
            keys.extend((0..block.len()).map(|i| block.key(i)[1]));
        }
        assert!(keys.len() > 3 * PREFETCH_RANGES);
        let prefix = [snap.lookup_iri("http://e/p").unwrap().0];
        let ranges = Ranges::Keys {
            prefix: &prefix,
            keys: &keys,
        };
        let ctx = Ctx::new(snap.clone());
        let rule = RowRule {
            graph: &GraphFilter::All,
            graph_col: Perm::Pso.col_of(G),
            eqs: &[],
            dedup: false,
        };
        let cols = [vec![1]];
        for gallop in [true, false] {
            let mut out = vec![Table::new(vec![0])];
            let mut admit = |_| Ok(());
            let mut budget = ProbeBudget::new(&out, &mut admit).unwrap();
            let mut stats = Stats::default();
            prefetch(&ctx, Perm::Pso, &ranges, 1 << 1, &rule).unwrap();
            if gallop {
                read_ranges_gallop(
                    &ctx,
                    Perm::Pso,
                    &ranges,
                    &cols,
                    &rule,
                    &mut out,
                    &mut stats,
                    &mut budget,
                )
                .unwrap();
            } else {
                let (cl, _) = clusters(&ctx, Perm::Pso, &ranges);
                read_ranges(
                    &ctx,
                    Perm::Pso,
                    &ranges,
                    &cl,
                    &cols,
                    &rule,
                    &mut out,
                    &mut stats,
                    &mut budget,
                )
                .unwrap();
            }
            assert!(
                out[0].cols[0]
                    .iter()
                    .map(|id| id.0)
                    .eq(keys.iter().copied())
            );
        }
    }

    #[test]
    fn many_keys_in_a_block_read_it_whole_and_few_keys_read_segments() {
        let (_dir, s) = store();
        let snap = s.snapshot();
        let idx = snap.perm(Perm::Pso);
        assert!(idx.segmented());
        let b = (0..idx.blocks.len())
            .find(|&b| idx.segment_count(b).is_some_and(|n| n >= 8))
            .expect("a block of 8 segments or more");
        let ctx = Ctx::new(snap.clone());
        let blk = idx.decode_block(b).unwrap();
        let p = blk.key(0)[0];
        let subjects: Vec<u64> = (0..blk.len()).map(|y| blk.key(y)[1]).collect();
        // one key per segment, in every segment: more than a quarter of the segments
        let n = idx.segment_count(b).unwrap();
        let rows = blk.len().div_ceil(n);
        let spread: Vec<u64> = subjects.iter().step_by(rows).copied().collect();
        let ranges = Ranges::Keys {
            prefix: &[p],
            keys: &spread,
        };
        assert!(dense_ahead(&ctx, idx, &ranges, 0, b).unwrap());
        // keys in the first segment only, and a single key, read their segments
        let first: Vec<u64> = subjects[..rows.min(50)].to_vec();
        let ranges = Ranges::Keys {
            prefix: &[p],
            keys: &first,
        };
        assert!(!dense_ahead(&ctx, idx, &ranges, 0, b).unwrap());
        let one = [subjects[rows * 2]];
        let ranges = Ranges::Keys {
            prefix: &[p],
            keys: &one,
        };
        assert!(!dense_ahead(&ctx, idx, &ranges, 0, b).unwrap());
        // the walk starts at the range it is given: from the last key of the spread on,
        // only one segment is left
        let ranges = Ranges::Keys {
            prefix: &[p],
            keys: &spread,
        };
        assert!(!dense_ahead(&ctx, idx, &ranges, spread.len() - 1, b).unwrap());
        // a long walk over many ranges in few segments answers a cancelled request
        let few: Vec<u64> = subjects[..rows].to_vec();
        let ranges = Ranges::Keys {
            prefix: &[p],
            keys: &few,
        };
        ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(few.len() > PREFETCH_CHECK_STEPS as usize);
        assert!(matches!(
            dense_ahead(&ctx, idx, &ranges, 0, b),
            Err(Error::Cancelled)
        ));
    }

    /// The segments of block `b` that the cache holds one by one.
    fn single_segments(snap: &crate::store::Snapshot, b: usize) -> usize {
        let idx = snap.perm(Perm::Pso);
        snap.cache.held_parts(&[idx])[0]
            .iter()
            .filter(|&&(blk, part, _)| blk as usize == b && part != 0)
            .count()
    }

    #[test]
    fn a_join_reads_a_block_whole_at_its_first_cold_segment() {
        for preseed in [false, true] {
            let (_dir, s) = store();
            let snap = s.snapshot();
            let idx = snap.perm(Perm::Pso);
            let b = (0..idx.blocks.len())
                .find(|&b| idx.segment_count(b).is_some_and(|n| n >= 8))
                .expect("a block of 8 segments or more");
            let blk = idx.decode_block(b).unwrap();
            let p = blk.key(0)[0];
            let n = idx.segment_count(b).unwrap();
            let rows = blk.len().div_ceil(n);
            let keys: Vec<u64> = (0..blk.len())
                .step_by(rows)
                .map(|y| blk.key(y)[1])
                .collect();
            let ranges = Ranges::Keys {
                prefix: &[p],
                keys: &keys,
            };
            let mask = 0b111;
            // the first segment warm, the others cold: the walk runs at the next one
            if preseed {
                snap.cache.get_segment(idx, b, 0, mask, false).unwrap();
            }
            let ctx = Ctx::new(snap.clone());
            let rule = RowRule {
                graph: &GraphFilter::All,
                graph_col: Perm::Pso.col_of(G),
                eqs: &[],
                dedup: false,
            };
            let mut out = vec![Table::new(vec![0])];
            let mut admit = |_| Ok(());
            let mut budget = ProbeBudget::new(&out, &mut admit).unwrap();
            let mut stats = Stats::default();
            read_ranges_gallop(
                &ctx,
                Perm::Pso,
                &ranges,
                &[vec![2]],
                &rule,
                &mut out,
                &mut stats,
                &mut budget,
            )
            .unwrap();
            assert_eq!(out[0].len(), keys.len());
            assert!(idx.is_dense(b));
            assert!(snap.cache.has_cols(idx, b, mask));
            // no segment past the preseeded one was decoded on its own
            assert_eq!(
                single_segments(&snap, b),
                preseed as usize,
                "preseed {preseed}"
            );
        }
    }

    #[test]
    fn a_range_that_runs_on_from_a_warm_segment_into_a_cold_one_has_the_walk() {
        let (_dir, s) = store_of(3);
        let snap = s.snapshot();
        let idx = snap.perm(Perm::Pso);
        let b = (0..idx.blocks.len())
            .find(|&b| idx.segment_count(b).is_some_and(|n| n >= 8))
            .expect("a block of 8 segments or more");
        let blk = idx.decode_block(b).unwrap();
        let p = blk.key(0)[0];
        let n = idx.segment_count(b).unwrap();
        let (_, end0) = idx.segment_rows(b, 0);
        // the subject in the last row of segment 0 has rows in segment 1 too
        let straddle = blk.key(end0 - 1)[1];
        assert_eq!(blk.key(end0)[1], straddle, "a subject across the bound");
        let mut keys = vec![blk.key(0)[1], straddle];
        for t in 2..n {
            let (r0, _) = idx.segment_rows(b, t);
            keys.push(blk.key(r0 + 1)[1]);
        }
        keys.dedup();
        let ranges = Ranges::Keys {
            prefix: &[p],
            keys: &keys,
        };
        let mask = 0b111;
        snap.cache.get_segment(idx, b, 0, mask, false).unwrap();
        let ctx = Ctx::new(snap.clone());
        let rule = RowRule {
            graph: &GraphFilter::All,
            graph_col: Perm::Pso.col_of(G),
            eqs: &[],
            dedup: false,
        };
        let mut out = vec![Table::new(vec![0])];
        let mut admit = |_| Ok(());
        let mut budget = ProbeBudget::new(&out, &mut admit).unwrap();
        let mut stats = Stats::default();
        read_ranges_gallop(
            &ctx,
            Perm::Pso,
            &ranges,
            &[vec![2]],
            &rule,
            &mut out,
            &mut stats,
            &mut budget,
        )
        .unwrap();
        assert_eq!(out[0].len(), keys.len() * 3);
        assert!(snap.cache.has_cols(idx, b, mask));
        // segment 1 was not decoded on its own before the block was read whole
        assert_eq!(single_segments(&snap, b), 1);
    }

    #[test]
    fn a_range_over_several_warm_segments_into_a_cold_one_has_the_walk() {
        // subject 1 has 5,000 rows, from segment 0 of block 0 into segment 2
        let (_dir, s) = store_with(|i| if i == 1 { 5000 } else { 1 });
        let snap = s.snapshot();
        let idx = snap.perm(Perm::Pso);
        let b = 0;
        let n = idx.segment_count(b).unwrap();
        assert!(n >= 8);
        let blk = idx.decode_block(b).unwrap();
        let p = blk.key(0)[0];
        let big = blk.key(1)[1];
        let (r2, _) = idx.segment_rows(b, 2);
        assert_eq!(blk.key(r2)[1], big, "subject 1 reaches segment 2");
        let mut keys = vec![blk.key(0)[1], big];
        for t in 3..n {
            let (r0, _) = idx.segment_rows(b, t);
            keys.push(blk.key(r0 + 1)[1]);
        }
        let ranges = Ranges::Keys {
            prefix: &[p],
            keys: &keys,
        };
        let mask = 0b111;
        for seg in 0..2 {
            snap.cache.get_segment(idx, b, seg, mask, false).unwrap();
        }
        let ctx = Ctx::new(snap.clone());
        let rule = RowRule {
            graph: &GraphFilter::All,
            graph_col: Perm::Pso.col_of(G),
            eqs: &[],
            dedup: false,
        };
        let mut out = vec![Table::new(vec![0])];
        let mut admit = |_| Ok(());
        let mut budget = ProbeBudget::new(&out, &mut admit).unwrap();
        let mut stats = Stats::default();
        read_ranges_gallop(
            &ctx,
            Perm::Pso,
            &ranges,
            &[vec![2]],
            &rule,
            &mut out,
            &mut stats,
            &mut budget,
        )
        .unwrap();
        assert_eq!(out[0].len(), keys.len() - 1 + 5000);
        assert!(snap.cache.has_cols(idx, b, mask));
        // segment 2 was not decoded on its own before the block was read whole
        assert_eq!(single_segments(&snap, b), 2);
    }

    #[test]
    fn row_budget_counts_accepted_rows_not_raw_run_length() {
        // Regression (P1-5): a run with many quads outside the active graph (or dropped by
        // eqs / dedup) exceeding `max_rows` raw must still succeed when accepted rows fit.
        use crate::error::{Budget, BudgetKind};

        let s = Store::in_memory(StoreOptions::default());
        let mut nq = String::new();
        for i in 0..200 {
            nq.push_str(&format!(
                "<http://e/s> <http://e/p> \"other{i:04}\" <http://e/g_other> .\n"
            ));
        }
        for i in 0..3 {
            nq.push_str(&format!(
                "<http://e/s> <http://e/p> \"active{i}\" <http://e/g_active> .\n"
            ));
        }
        s.load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        // Also add a delta-only key `ex:s_delta` with 200 rejected + 3 accepted delta quads.
        let mut upd = String::from("INSERT DATA {\n");
        for i in 0..200 {
            upd.push_str(&format!(
                "  GRAPH <http://e/g_other> {{ <http://e/s_delta> <http://e/p> \"d_other{i:04}\" . }}\n"
            ));
        }
        for i in 0..3 {
            upd.push_str(&format!(
                "  GRAPH <http://e/g_active> {{ <http://e/s_delta> <http://e/p> \"d_active{i}\" . }}\n"
            ));
        }
        upd.push_str("}\n");
        crate::sparql::update::update(&s, &upd, &crate::sparql::QueryOptions::default()).unwrap();

        let snap = s.snapshot();
        let p = snap.lookup_iri("http://e/p").unwrap().0;
        let s_base = snap.lookup_iri("http://e/s").unwrap().0;
        let s_delta = snap.lookup_iri("http://e/s_delta").unwrap().0;
        let g_active = snap.lookup_iri("http://e/g_active").unwrap().0;

        for key in [s_base, s_delta] {
            let keys = [key];
            let ranges = Ranges::Keys {
                prefix: &[p],
                keys: &keys,
            };
            let rule = RowRule {
                graph: &GraphFilter::One(g_active),
                graph_col: Perm::Pso.col_of(G),
                eqs: &[],
                dedup: false,
            };
            let cols = [vec![Perm::Pso.col_of(S), Perm::Pso.col_of(O)]];

            // Galloping reader with max_rows = 10 (< 203 raw, > 3 accepted) succeeds.
            let mut ctx = Ctx::new(snap.clone());
            ctx.max_rows = 10;
            ctx.max_rows_produced = 10;
            let mut out = vec![Table::new(vec![0, 1])];
            let mut admit = |_| Ok(());
            let mut budget = ProbeBudget::new(&out, &mut admit).unwrap();
            let mut stats = Stats::default();
            read_ranges_gallop(
                &ctx,
                Perm::Pso,
                &ranges,
                &cols,
                &rule,
                &mut out,
                &mut stats,
                &mut budget,
            )
            .expect("accepted rows (3) fit within max_rows=10 despite 203 raw rows");
            assert_eq!(out[0].len(), 3);

            // Clustered reader with max_rows = 10 also succeeds.
            let mut out_c = vec![Table::new(vec![0, 1])];
            let mut admit = |_| Ok(());
            let mut budget = ProbeBudget::new(&out_c, &mut admit).unwrap();
            let (cl, _) = clusters(&ctx, Perm::Pso, &ranges);
            read_ranges(
                &ctx,
                Perm::Pso,
                &ranges,
                &cl,
                &cols,
                &rule,
                &mut out_c,
                &mut stats,
                &mut budget,
            )
            .expect("clustered reader succeeds when accepted rows fit");
            assert_eq!(out_c[0].len(), 3);

            // Setting max_rows = 2 (< 3 accepted) MUST refuse on the 3rd accepted row.
            ctx.max_rows = 2;
            let mut out_fail = vec![Table::new(vec![0, 1])];
            let mut admit = |_| Ok(());
            let mut budget = ProbeBudget::new(&out_fail, &mut admit).unwrap();
            let err = read_ranges_gallop(
                &ctx,
                Perm::Pso,
                &ranges,
                &cols,
                &rule,
                &mut out_fail,
                &mut stats,
                &mut budget,
            )
            .unwrap_err();
            assert!(
                matches!(
                    err,
                    Error::BudgetExceeded(Budget {
                        kind: BudgetKind::Rows,
                        ..
                    })
                ),
                "expected Rows budget error, got {err:?}"
            );
        }

        // Merged-graph deduplication: 200 duplicate graphs for 3 triples with max_rows = 10.
        let s2 = Store::in_memory(StoreOptions::default());
        let mut nq2 = String::new();
        for g in 0..80 {
            for o in 0..3 {
                nq2.push_str(&format!(
                    "<http://e/s> <http://e/p> \"v{o}\" <http://e/g{g:03}> .\n"
                ));
            }
        }
        s2.load(&[Source::from_bytes(
            nq2.into_bytes(),
            RdfFormat::NQuads,
            None,
        )])
        .unwrap();
        let snap2 = s2.snapshot();
        let p2 = snap2.lookup_iri("http://e/p").unwrap().0;
        let k2 = [snap2.lookup_iri("http://e/s").unwrap().0];
        let ranges2 = Ranges::Keys {
            prefix: &[p2],
            keys: &k2,
        };
        let rule2 = RowRule {
            graph: &GraphFilter::All,
            graph_col: Perm::Pso.col_of(G),
            eqs: &[],
            dedup: true,
        };
        let mut ctx2 = Ctx::new(snap2);
        ctx2.max_rows = 10;
        ctx2.max_rows_produced = 10;
        let mut out2 = vec![Table::new(vec![0, 1])];
        let mut admit = |_| Ok(());
        let mut budget = ProbeBudget::new(&out2, &mut admit).unwrap();
        let mut stats2 = Stats::default();
        read_ranges_gallop(
            &ctx2,
            Perm::Pso,
            &ranges2,
            &[vec![Perm::Pso.col_of(S), Perm::Pso.col_of(O)]],
            &rule2,
            &mut out2,
            &mut stats2,
            &mut budget,
        )
        .expect("deduped accepted rows (3) fit within max_rows=10 despite 240 raw rows");
        assert_eq!(out2[0].len(), 3);
    }

    #[test]
    fn readers_poll_cancellation_mid_scan_in_inner_loops_and_skipped_chunks() {
        // Regression (P1-6):
        // 1. Single-key block loop in `read_ranges_gallop` polls cancellation even when
        //    all rows are rejected by the graph filter (output never grows).
        // 2. Single-key delta loop in `read_ranges_gallop` polls cancellation even when
        //    all delta rows are rejected by the graph filter.
        // 3. Clustered `read_ranges` polls cancellation across skipped chunks/rows.
        struct ResetHook;
        impl Drop for ResetHook {
            fn drop(&mut self) {
                CANCEL_ON_POLL.with(|n| n.set(0));
            }
        }
        let _reset = ResetHook;

        // 1. Single-key base block loop with 10,000 graph-rejected rows.
        let s = Store::in_memory(StoreOptions::default());
        let mut nq = String::new();
        for i in 0..10_000 {
            nq.push_str(&format!(
                "<http://e/hot> <http://e/p> \"v{i:05}\" <http://e/g_other> .\n"
            ));
        }
        nq.push_str("<http://e/sentinel> <http://e/p> \"ok\" <http://e/g_active> .\n");
        s.load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        // 2. Single-key delta loop with 10,000 graph-rejected delta rows.
        let mut upd = String::from("INSERT DATA {\n");
        for i in 0..10_000 {
            upd.push_str(&format!(
                "  GRAPH <http://e/g_other> {{ <http://e/hot_delta> <http://e/p> \"dv{i:05}\" . }}\n"
            ));
        }
        upd.push_str("}\n");
        crate::sparql::update::update(&s, &upd, &crate::sparql::QueryOptions::default()).unwrap();

        let snap = s.snapshot();
        let p = snap.lookup_iri("http://e/p").unwrap().0;
        let hot = snap.lookup_iri("http://e/hot").unwrap().0;
        let hot_delta = snap.lookup_iri("http://e/hot_delta").unwrap().0;
        let g_active = snap.lookup_iri("http://e/g_active").unwrap().0;
        let rule = RowRule {
            graph: &GraphFilter::One(g_active),
            graph_col: Perm::Pso.col_of(G),
            eqs: &[],
            dedup: false,
        };
        let cols = [vec![Perm::Pso.col_of(S), Perm::Pso.col_of(O)]];

        // Trigger cancellation on the 2nd poll AFTER entering the reader (not pre-cancelled).
        for (label, key) in [("base block loop", hot), ("delta loop", hot_delta)] {
            let ctx = Ctx::new(snap.clone());
            let keys = [key];
            let ranges = Ranges::Keys {
                prefix: &[p],
                keys: &keys,
            };
            let mut out = vec![Table::new(vec![0, 1])];
            let mut admit = |_| Ok(());
            let mut budget = ProbeBudget::new(&out, &mut admit).unwrap();
            let mut stats = Stats::default();
            CANCEL_ON_POLL.with(|n| n.set(2));
            let err = read_ranges_gallop(
                &ctx,
                Perm::Pso,
                &ranges,
                &cols,
                &rule,
                &mut out,
                &mut stats,
                &mut budget,
            )
            .expect_err(label);
            assert!(
                matches!(err, Error::Cancelled),
                "{label}: expected mid-scan Cancelled, got {err:?}"
            );
            assert_eq!(out[0].len(), 0, "{label}: output stayed empty");
            assert_eq!(
                CANCEL_ON_POLL.with(std::cell::Cell::get),
                0,
                "{label}: hook must have fired inside reader"
            );
        }

        // 3. Clustered `read_ranges` skipping > 10,000 rows between two endpoint keys.
        let s3 = Store::in_memory(StoreOptions::default());
        let mut nt3 = String::new();
        for i in 0..12_000u64 {
            nt3.push_str(&format!("<http://e/s{i:06}> <http://e/p> \"v{i}\" .\n"));
        }
        s3.load(&[Source::from_bytes(
            nt3.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
        let snap3 = s3.snapshot();
        let p3 = snap3.lookup_iri("http://e/p").unwrap().0;
        let k_first = snap3.lookup_iri("http://e/s000000").unwrap().0;
        let k_last = snap3.lookup_iri("http://e/s011999").unwrap().0;
        let mut keys3 = [k_first, k_last];
        keys3.sort_unstable();
        let ranges3 = Ranges::Keys {
            prefix: &[p3],
            keys: &keys3,
        };
        let rule3 = RowRule {
            graph: &GraphFilter::All,
            graph_col: Perm::Pso.col_of(G),
            eqs: &[],
            dedup: false,
        };
        let ctx3 = Ctx::new(snap3);
        let mut out3 = vec![Table::new(vec![0, 1])];
        let mut admit = |_| Ok(());
        let mut budget = ProbeBudget::new(&out3, &mut admit).unwrap();
        let mut stats3 = Stats::default();
        // Force both endpoints into a single cluster so all intermediate blocks are skipped.
        CANCEL_ON_POLL.with(|n| n.set(2));
        let err3 = read_ranges(
            &ctx3,
            Perm::Pso,
            &ranges3,
            &[(0, 2)],
            &cols,
            &rule3,
            &mut out3,
            &mut stats3,
            &mut budget,
        )
        .expect_err("clustered skipped chunks must poll cancellation mid-scan");
        assert!(
            matches!(err3, Error::Cancelled),
            "expected mid-scan Cancelled on skipped chunks, got {err3:?}"
        );
        assert_eq!(CANCEL_ON_POLL.with(std::cell::Cell::get), 0);
    }

    #[test]
    fn readers_poll_cancellation_during_deletion_heavy_delta_merge() {
        // Regression (P1-6): when a probed range's base rows are all deleted in the
        // snapshot delta, the delta merge consumes deletions without emitting any chunk
        // to `read_ranges`. Both clustered `read_ranges` and `read_ranges_gallop` (which
        // delegates delta-intersecting ranges to `read_ranges`) must still poll
        // cancellation inside the delta merge via `scan_between_cols_checked`.
        struct ResetHook;
        impl Drop for ResetHook {
            fn drop(&mut self) {
                CANCEL_ON_POLL.with(|n| n.set(0));
            }
        }
        let _reset = ResetHook;

        let s = Store::in_memory(StoreOptions::default());
        let mut nt = String::new();
        let mut del = String::from("DELETE DATA {\n");
        for i in 0..2_000u64 {
            let t = format!("<http://e/del_hot> <http://e/p> \"v{i:05}\" .\n");
            nt.push_str(&t);
            del.push_str(&t);
        }
        del.push_str("}\n");
        s.load_base(&[Source::from_bytes(
            nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
        crate::sparql::update::update(&s, &del, &crate::sparql::QueryOptions::default()).unwrap();

        let snap = s.snapshot();
        let p = snap.lookup_iri("http://e/p").unwrap().0;
        let del_hot = snap.lookup_iri("http://e/del_hot").unwrap().0;
        let keys = [del_hot];
        let ranges = Ranges::Keys {
            prefix: &[p],
            keys: &keys,
        };
        let rule = RowRule {
            graph: &GraphFilter::All,
            graph_col: Perm::Pso.col_of(G),
            eqs: &[],
            dedup: false,
        };
        let cols = [vec![Perm::Pso.col_of(S), Perm::Pso.col_of(O)]];

        // 1. Clustered `read_ranges` cancels inside the delta merge with 0 rows emitted.
        {
            let ctx = Ctx::new(snap.clone());
            let mut out = vec![Table::new(vec![0, 1])];
            let mut admit = |_| Ok(());
            let mut budget = ProbeBudget::new(&out, &mut admit).unwrap();
            let mut stats = Stats::default();
            CANCEL_ON_POLL.with(|n| n.set(2));
            let err = read_ranges(
                &ctx,
                Perm::Pso,
                &ranges,
                &[(0, 1)],
                &cols,
                &rule,
                &mut out,
                &mut stats,
                &mut budget,
            )
            .expect_err("clustered reader must cancel inside deletion-heavy delta merge");
            assert!(
                matches!(err, Error::Cancelled),
                "expected Cancelled, got {err:?}"
            );
            assert_eq!(out[0].len(), 0);
            assert_eq!(stats.rows, 0);
            assert_eq!(CANCEL_ON_POLL.with(std::cell::Cell::get), 0);
        }

        // 2. Galloping `read_ranges_gallop` cancels via the same delta-merge path.
        {
            let ctx = Ctx::new(snap);
            let mut out = vec![Table::new(vec![0, 1])];
            let mut admit = |_| Ok(());
            let mut budget = ProbeBudget::new(&out, &mut admit).unwrap();
            let mut stats = Stats::default();
            CANCEL_ON_POLL.with(|n| n.set(2));
            let err = read_ranges_gallop(
                &ctx,
                Perm::Pso,
                &ranges,
                &cols,
                &rule,
                &mut out,
                &mut stats,
                &mut budget,
            )
            .expect_err("galloping reader must cancel inside deletion-heavy delta merge");
            assert!(
                matches!(err, Error::Cancelled),
                "expected Cancelled, got {err:?}"
            );
            assert_eq!(out[0].len(), 0);
            assert_eq!(stats.rows, 0);
            assert_eq!(CANCEL_ON_POLL.with(std::cell::Cell::get), 0);
        }
    }

    #[test]
    fn optional_probe_holds_live_charge_through_filter_probes_and_projection() {
        // Regression (P1-4): `OptionalProbeSpec::probe_keys` returns an `OwnedCharge`
        // matching the projected table's actual Vec capacity, carried continuously in the
        // ledger across reading, `filter_probes`, and projection.
        let s = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from("@prefix ex: <http://example.org/> .\n");
        for i in 0..500 {
            ttl.push_str(&format!("ex:hot ex:label \"item {i:04}\"@en .\n"));
        }
        s.load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
        let snap = s.snapshot();
        let p = snap.lookup_iri("http://example.org/label").unwrap().0;
        let hot = snap.lookup_iri("http://example.org/hot").unwrap().0;
        let ctx = Arc::new(Ctx::new(snap));
        let spec = OptionalProbeSpec {
            spec: IndexJoinSpec {
                key: 0,
                probes: vec![Probe {
                    scan: ScanSpec {
                        perm: Perm::Pso,
                        prefix: vec![p],
                        cols: vec![(Perm::Pso.col_of(S), 0), (Perm::Pso.col_of(O), 1)],
                        eqs: Vec::new(),
                        graph: GraphFilter::All,
                        graph_col: Perm::Pso.col_of(G),
                        dedup: false,
                        src: None,
                    },
                    filter: Vec::new(),
                    star: None,
                }],
            },
            key: 0,
            right_vars: vec![0, 1, 2],
            right_desc: "test".into(),
            max_keys: 16,
        };
        let mut stats = Stats::default();
        let (table, charge) = spec.probe_keys(&ctx, &[hot], &mut stats).unwrap();
        assert_eq!(table.len(), 500);
        assert_eq!(table.width(), 3);
        assert_eq!(
            charge.bytes(),
            table_capacity_bytes(&table),
            "OwnedCharge must match projected table's exact Vec capacity"
        );
    }
}
