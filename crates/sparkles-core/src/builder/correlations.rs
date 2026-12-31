//! Statistics of how the items of a node occur together, beyond the subject sets of
//! [`Stats::charsets`] (spec X15, correlation-aware estimation).
//!
//! The subject sets keep the [`MAX_CHARSETS`] sets of the most subjects. The subjects of
//! the other sets form the **remainder**, of which these statistics keep the number of
//! subjects and, per item, the subjects having it and its triples over them. A star's
//! rows over the remainder are then estimated with its items taken to be independent
//! within the remainder, and every triple of every item is accounted for.
//!
//! A **node set** is a characteristic set over both directions: the predicates a node is
//! the subject of (the predicate id, as in a subject set), the predicates it is the object
//! of (an [`in_item`]) and its classes (a [`class_item`]). Every node that is the subject
//! or the object of a quad has one, so the rows of a star of in-items and out-items on one
//! variable, such as an object join `?a p ?v . ?b q ?v` or a chain `?a p ?v . ?v q ?b`, can
//! be summed over the sets that hold it. They are counted after the permutations are
//! written, in one pass over SPO and OPS together, both sorted on the node. The same cap
//! and remainder apply to them. Past the candidate limit, a second pass counts the
//! signatures with the most nodes by a sketch (see [`node_sets_with_links`]). The limit
//! is on both count and bytes of distinct signatures, independent of thread count.
//! When the subject pass exhausts its byte allowance the count limit also falls
//! from [`MAX_NODE_SETS_SEEN`] to [`MAX_NODE_SETS`].
//!
//! The member `correlations` of `stats.json` holds both, with a version of its own that
//! is read before anything else of it. A version this build does not read is refused:
//! the member is dropped with its reason, and the planner estimates as without it.
//! Releases before these statistics ignore the member.

use super::memory::{self, MIB};
use super::positional::Positioned;
use super::{CharSet, MAX_CHARSETS, class_item};
use crate::error::{Error, Result};
use crate::id::{self, Id, Tag};
use crate::index::{Perm, PermIndex};
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::de::{self, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// The version of `correlations` this build writes and reads (see
/// [`crate::formats::PLANNER_STATISTICS`]).
pub const VERSION: u32 = 2;
pub(crate) mod links;

/// Node sets kept at most, those of the most nodes.
pub const MAX_NODE_SETS: usize = MAX_CHARSETS;

/// Distinct node sets counted while the pass runs, at most, over all its threads (the
/// default of [`super::BuildOptions::node_sets_seen`]). Past the count or byte
/// limit the pass keeps up to [`MAX_NODE_SETS`] best-ranked signatures (see
/// [`Admitted`]). The nodes of the others go to the remainder with their items.
pub const MAX_NODE_SETS_SEEN: usize = 1 << 20;

/// The tag of an in-item: no term has it, and it sorts after every predicate and before
/// the classes.
const IN_TAG: u64 = 0xE;

/// The item standing for "is the object of predicate `p`" (a base vocabulary id) in a node
/// set.
pub fn in_item(p: u64) -> Option<u64> {
    (Id(p).tag() == Tag::Vocab).then_some(IN_TAG << id::PAYLOAD_BITS | (p & id::PAYLOAD_MASK))
}

/// Whether `item` is an in-item.
pub fn is_in_item(item: u64) -> bool {
    item >> id::PAYLOAD_BITS == IN_TAG
}

/// The holders (subjects or nodes) of the sets not kept, with per item the holders having
/// it and its triples over them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rest {
    pub n: u64,
    /// (item, holders, triples), sorted by item, without zero holders
    pub items: Vec<(u64, u64, u64)>,
}

impl Rest {
    /// The holders having `item` and its triples over them.
    pub fn item(&self, item: u64) -> Option<(u64, u64)> {
        self.items
            .binary_search_by_key(&item, |x| x.0)
            .ok()
            .map(|i| (self.items[i].1, self.items[i].2))
    }

    /// Bytes this holds beyond its own size.
    pub fn heap_bytes(&self) -> u64 {
        self.items.capacity() as u64 * 24
    }
}

/// A remainder while it is counted or changed: per item (holders, triples).
#[derive(Default)]
pub(crate) struct RestTally {
    pub n: i64,
    pub items: FxHashMap<u64, (i64, i64)>,
}

impl RestTally {
    pub fn of(r: &Rest) -> RestTally {
        RestTally {
            n: r.n as i64,
            items: r
                .items
                .iter()
                .map(|&(i, h, t)| (i, (h as i64, t as i64)))
                .collect(),
        }
    }

    /// Add `holders` holders of the set `items`, with `triples` per item over them, or
    /// take them out with `sign` -1.
    pub fn add(&mut self, holders: u64, items: &[u64], triples: &[u64], sign: i64) {
        self.n += sign * holders as i64;
        for (&i, &t) in items.iter().zip(triples) {
            let e = self.items.entry(i).or_default();
            e.0 += sign * holders as i64;
            e.1 += sign * t as i64;
        }
    }

    pub fn merge(&mut self, o: RestTally) {
        self.n += o.n;
        for (i, (h, t)) in o.items {
            let e = self.items.entry(i).or_default();
            e.0 += h;
            e.1 += t;
        }
    }

    pub fn finish(self) -> Rest {
        let mut items: Vec<(u64, u64, u64)> = self
            .items
            .into_iter()
            .filter(|&(_, (h, _))| h > 0)
            .map(|(i, (h, t))| (i, h as u64, t.max(0) as u64))
            .collect();
        items.sort_unstable_by_key(|x| x.0);
        Rest {
            n: self.n.max(0) as u64,
            items,
        }
    }
}

/// Sets counted by their items: holders and triples per item.
pub(crate) type SetMap = FxHashMap<Box<[u64]>, (u64, Vec<u64>)>;

/// The sets of `sets` with the most holders, at most `cap`, most first; the others are
/// added to `rest`.
pub(crate) fn keep_top(sets: SetMap, cap: usize, rest: &mut RestTally) -> Vec<CharSet> {
    let mut v: Vec<CharSet> = sets
        .into_iter()
        .map(|(preds, (subjects, triples))| CharSet {
            preds: preds.into_vec(),
            subjects,
            triples,
        })
        .collect();
    v.sort_unstable_by(|a, b| {
        b.subjects
            .cmp(&a.subjects)
            .then_with(|| a.preds.cmp(&b.preds))
    });
    for c in v.iter().skip(cap) {
        rest.add(c.subjects, &c.preds, &c.triples, 1);
    }
    v.truncate(cap);
    v.shrink_to_fit();
    v
}

/// The statistics of [`Stats::correlations`](super::Stats::correlations).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Correlations {
    /// [`VERSION`]; written first
    pub version: u32,
    /// the subjects whose characteristic sets are not in `Stats::charsets`
    pub subject_rest: Rest,
    /// the node sets, most nodes first (the `subjects` of each counts its nodes)
    pub node_sets: super::Sets,
    /// the nodes whose node sets are not in `node_sets`
    pub node_rest: Rest,
    /// Absent on v1 generations and after an incremental update of the sets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<links::Links>,
}

impl Correlations {
    /// Bytes this holds beyond its own size.
    pub fn heap_bytes(&self) -> u64 {
        self.subject_rest.heap_bytes()
            + self.node_rest.heap_bytes()
            + self.node_sets.heap_bytes()
            + self.links.as_ref().map_or(0, links::Links::heap_bytes)
    }
}

/// `stats.json`'s `correlations`: absent (statistics written before it, or a build that
/// leaves it out), present, or refused because of a version this build does not read.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum CorrelationSlot {
    #[default]
    Absent,
    Present(Box<Correlations>),
    /// the version found, or 0 for a member without one
    Refused(u32),
}

impl CorrelationSlot {
    pub fn is_absent(&self) -> bool {
        matches!(self, CorrelationSlot::Absent)
    }

    /// Whether writing the statistics leaves the member out: when it is absent, or
    /// refused, so that the next full build writes it again.
    pub fn is_unwritten(&self) -> bool {
        !matches!(self, CorrelationSlot::Present(_))
    }

    /// The statistics, when this build reads them.
    pub fn get(&self) -> Option<&Correlations> {
        match self {
            CorrelationSlot::Present(c) => Some(c),
            _ => None,
        }
    }

    pub fn get_mut(&mut self) -> Option<&mut Correlations> {
        match self {
            CorrelationSlot::Present(c) => Some(c),
            _ => None,
        }
    }

    /// Why the statistics are not used, when a stats file holds them in a form this build
    /// does not read.
    pub fn refusal(&self) -> Option<String> {
        match self {
            CorrelationSlot::Refused(0) => Some(format!(
                "stats.json: correlations have no version; Sparkles {} reads versions 1 and {VERSION}",
                crate::formats::SPARKLES_VERSION
            )),
            CorrelationSlot::Refused(v) => Some(format!(
                "stats.json: correlations have version {v}; Sparkles {} reads versions 1 and {VERSION}, \
                 so the planner does without them until the next full compaction writes them again",
                crate::formats::SPARKLES_VERSION
            )),
            _ => None,
        }
    }

    pub fn heap_bytes(&self) -> u64 {
        match self {
            CorrelationSlot::Present(c) => {
                std::mem::size_of::<Correlations>() as u64 + c.heap_bytes()
            }
            _ => 0,
        }
    }
}

impl Serialize for CorrelationSlot {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            CorrelationSlot::Present(c) => c.serialize(s),
            // a refused or absent member is not written again
            _ => s.serialize_none(),
        }
    }
}

impl<'de> Deserialize<'de> for CorrelationSlot {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        d.deserialize_map(SlotVisitor)
    }
}

struct SlotVisitor;

impl<'de> Visitor<'de> for SlotVisitor {
    type Value = CorrelationSlot;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the correlations of the planner statistics")
    }

    fn visit_unit<E: de::Error>(self) -> std::result::Result<CorrelationSlot, E> {
        Ok(CorrelationSlot::Absent)
    }

    fn visit_map<A: MapAccess<'de>>(
        self,
        mut m: A,
    ) -> std::result::Result<CorrelationSlot, A::Error> {
        // the version comes first in files this build writes; members before it are
        // kept as values until it is known
        let mut version: Option<u32> = None;
        let mut early: Vec<(String, serde_json::Value)> = Vec::new();
        let mut c = Correlations::default();
        while let Some(k) = m.next_key::<String>()? {
            if k == "version" {
                let v: u32 = m.next_value()?;
                if !crate::formats::PLANNER_STATISTICS.reads(v) {
                    while m.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                    return Ok(CorrelationSlot::Refused(v));
                }
                version = Some(v);
                for (k, value) in early.drain(..) {
                    if k != "links" || v == VERSION {
                        set_member(&mut c, &k, value).map_err(de::Error::custom)?;
                    }
                }
                continue;
            }
            if version.is_none() {
                early.push((k, m.next_value()?));
                continue;
            }
            match k.as_str() {
                "subjectRest" => c.subject_rest = m.next_value()?,
                "nodeSets" => c.node_sets = m.next_value()?,
                "nodeRest" => c.node_rest = m.next_value()?,
                "links" if version == Some(VERSION) => c.links = m.next_value()?,
                // members added later within this version are additive
                _ => {
                    m.next_value::<IgnoredAny>()?;
                }
            }
        }
        match version {
            Some(v) => {
                c.version = v;
                if v == 1 {
                    c.links = None;
                }
                Ok(CorrelationSlot::Present(Box::new(c)))
            }
            None => Ok(CorrelationSlot::Refused(0)),
        }
    }
}

fn set_member(c: &mut Correlations, k: &str, v: serde_json::Value) -> serde_json::Result<()> {
    match k {
        "subjectRest" => c.subject_rest = serde_json::from_value(v)?,
        "nodeSets" => c.node_sets = serde_json::from_value(v)?,
        "nodeRest" => c.node_rest = serde_json::from_value(v)?,
        "links" => c.links = serde_json::from_value(v)?,
        _ => {}
    }
    Ok(())
}

/// The items of one node counted row by row, so that a node with many rows holds one
/// count per item and not its rows: its outgoing rows in SPO order, then its incoming
/// rows in OPS order.
#[derive(Default)]
pub(crate) struct NodeTally {
    items: Vec<u64>,
    counts: Vec<u64>,
    classes: Vec<(u64, u64)>,
}

impl NodeTally {
    pub(crate) fn clear(&mut self) {
        self.items.clear();
        self.counts.clear();
        self.classes.clear();
    }

    fn bump(
        &mut self,
        item: u64,
        n: u64,
        admit: &mut impl FnMut(usize) -> Result<()>,
    ) -> Result<()> {
        match self.items.last() {
            Some(&x) if x == item => *self.counts.last_mut().unwrap() += n,
            _ => {
                admit(self.items.len() + self.classes.len() + 1)?;
                self.items.push(item);
                self.counts.push(n);
            }
        }
        Ok(())
    }

    pub(crate) fn out(
        &mut self,
        p: u64,
        o: u64,
        rdf_type: Option<u64>,
        mut admit: impl FnMut(usize) -> Result<()>,
    ) -> Result<()> {
        self.bump(p, 1, &mut admit)?;
        if Some(p) == rdf_type
            && let Some(c) = class_item(o)
        {
            match self.classes.last_mut() {
                Some((x, n)) if *x == c => *n += 1,
                _ => {
                    admit(self.items.len() + self.classes.len() + 1)?;
                    self.classes.push((c, 1));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn inn(
        &mut self,
        p: u64,
        n: u64,
        mut admit: impl FnMut(usize) -> Result<()>,
    ) -> Result<()> {
        if let Some(i) = in_item(p) {
            self.bump(i, n, &mut admit)?;
        }
        Ok(())
    }

    /// The items, sorted (predicates, then incoming items, then classes), with the
    /// triples of each.
    pub(crate) fn signature(&self, items: &mut Vec<u64>, counts: &mut Vec<u64>) {
        items.clear();
        counts.clear();
        items.extend_from_slice(&self.items);
        counts.extend_from_slice(&self.counts);
        for &(c, n) in &self.classes {
            items.push(c);
            counts.push(n);
        }
    }
}

/// What one piece of the node pass counted.
struct Piece {
    sets: SetMap,
    rest: RestTally,
    set_bytes: usize,
    tally_width: usize,
    credit: sparkles_budget::MemoryLease,
    refused: bool,
}

impl Piece {
    fn new(pool: &sparkles_budget::ParentHandle) -> Result<Self> {
        Ok(Self {
            sets: SetMap::default(),
            rest: RestTally::default(),
            set_bytes: 0,
            tally_width: 0,
            credit: pool.reserve(0).map_err(memory::refused)?,
            refused: false,
        })
    }

    // A single node can have a very wide signature. Bound the scratch
    // vectors while visiting it, before the completed signature is ranked.
    fn check_tally(&mut self, width: usize) -> Result<()> {
        if width > self.tally_width {
            self.tally_width = width.next_multiple_of(1024);
            self.charge(0)?;
        }
        Ok(())
    }

    // Include the global hash and ranking copies, the worker's signature
    // and counts and room to reduce worker maps. Keep high-water credit
    // after pruning since hash tables keep their capacity.
    fn charge(&mut self, extra: usize) -> Result<()> {
        let need = self.set_bytes + extra + 128 * (self.rest.items.len() + self.tally_width);
        if need as u64 > self.credit.bytes() {
            self.credit
                .try_grow(need as u64 - self.credit.bytes())
                .map_err(|e| {
                    self.refused = matches!(e, sparkles_budget::ParentRefused::Limit { .. });
                    memory::refused(e)
                })?;
        }
        Ok(())
    }
}

/// [`node_sets_with_links`] under the default build options, without the links.
#[cfg(test)]
pub(crate) fn node_sets_seen(
    dir: &Path,
    rdf_type: Option<u64>,
    threads: usize,
    seen: usize,
    interrupted: &(dyn Fn() -> Result<()> + Sync),
) -> Result<(Vec<CharSet>, Rest)> {
    node_sets_with_links(
        dir,
        rdf_type,
        threads,
        seen,
        &[],
        &super::BuildOptions::default(),
        interrupted,
    )
    .map(|(sets, rest, _)| (sets, rest))
}

/// Count the node sets of the generation in `dir`, whose SPO and OPS are written, on
/// `threads` threads, with at most `seen` distinct sets counted while a pass runs.
///
/// The result does not depend on `threads` or on the order the threads meet the nodes.
/// When the distinct signatures fit both `seen` and the byte allowance, one pass
/// counts them all exactly. Otherwise the first pass fills a count-min sketch and
/// a second pass counts up to `min(seen, MAX_NODE_SETS)` signatures with the most
/// nodes by the sketch, ties broken by a stable hash. Either way every kept
/// signature holds all its nodes and the remainder all the others.
///
/// The links between the kept sets are sampled for `predicates`.
pub(crate) fn node_sets_with_links(
    dir: &Path,
    rdf_type: Option<u64>,
    threads: usize,
    seen: usize,
    predicates: &[super::PredicateStat],
    opts: &super::BuildOptions,
    interrupted: &(dyn Fn() -> Result<()> + Sync),
) -> Result<(Vec<CharSet>, Rest, links::Links)> {
    // Streaming compaction also reserves its binding parent allowance.
    // Derive the local ceiling from the caller's build options so an explicit
    // `BuildOptions::memory_budget` is respected instead of host defaults.
    let plan = memory::BuildPlan::new(&mut opts.clone())?;
    node_sets_budgeted(
        dir,
        rdf_type,
        threads,
        seen,
        plan.bytes,
        predicates,
        None,
        None,
        interrupted,
    )
}

/// An in-memory sort ends in SPO order. Capture the link sample before
/// releasing wide rows or deciding whether the compact rows fit the scan.
#[derive(Default)]
pub(super) struct SortedSpo {
    compact: Option<Vec<super::sort::Compact>>,
    sample: Option<Vec<[u64; 3]>>,
}

impl SortedSpo {
    pub(super) fn retain<R: super::sort::Row>(
        rows: Vec<R>,
        shift: Option<u8>,
        metadata: &Mutex<super::vocabmerge::Metadata>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Self> {
        // The sample lives across the end of the sort and the node pass.
        // If the metadata grant is full, use the ordinary block reader.
        let bytes = (links::LIMIT * size_of::<[u64; 3]>()) as u64;
        let sample = if rows.len() >= links::LIMIT && metadata.lock().lease.try_grow(bytes).is_ok()
        {
            let mut edges = Vec::with_capacity(links::LIMIT);
            for i in 0..links::LIMIT {
                if i.is_multiple_of(256) {
                    check()?;
                }
                let at = links::position(i, rows.len() as u64, links::LIMIT);
                let [s, p, o, _] = rows[at as usize].expand(shift, Perm::Spo);
                edges.push([s, p, o]);
            }
            Some(edges)
        } else {
            None
        };
        Ok(Self {
            compact: R::retained_spo(rows),
            sample,
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn node_sets_budgeted(
    dir: &Path,
    rdf_type: Option<u64>,
    threads: usize,
    seen: usize,
    bytes: usize,
    predicates: &[super::PredicateStat],
    resident: Option<SortedSpo>,
    full: Option<&crate::format6::writer::full::Full>,
    interrupted: &(dyn Fn() -> Result<()> + Sync),
) -> Result<(Vec<CharSet>, Rest, links::Links)> {
    let mut spo = Columns::open(dir, Perm::Spo, bytes / 10, full)?;
    // Use only the mapping allowance already reserved for SPO. In
    // particular, never take memory from the node sets or OPS scratch.
    let SortedSpo { compact, sample } = resident.unwrap_or_default();
    if let Some(rows) = compact
        && rows.len() as u64 == spo.rows
        && rows.capacity() <= bytes / 10 / size_of::<super::sort::Compact>()
    {
        spo.resident = Some((rows, full.map(|f| f.shift)));
    }
    let ops = Columns::open(dir, Perm::Ops, bytes / 10, full)?;
    let pool = memory::pool(bytes / 2);
    // Size the exact pass for the builder's maximum parallelism, even
    // when running with fewer threads. Each worker can see every signature.
    const WORKERS: usize = 12;
    let threads = threads.min(WORKERS).min((bytes / (128 * MIB)).max(1));
    // pieces of the node ids, split at block boundaries of both permutations
    let mut cuts: Vec<u64> = spo
        .blocks
        .iter()
        .chain(ops.blocks.iter())
        .map(|m| m.first[0])
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let pieces = (threads.max(1) * 8).min(cuts.len().max(1));
    let bounds: Vec<u64> = (0..pieces)
        .map(|i| cuts.get(i * cuts.len() / pieces).copied().unwrap_or(0))
        .collect();
    let ranges: Vec<(u64, Option<u64>)> = (0..bounds.len())
        .map(|i| {
            let lo = if i == 0 { 0 } else { bounds[i] };
            (lo, bounds.get(i + 1).copied())
        })
        .filter(|(lo, hi)| hi.is_none_or(|h| h > *lo))
        .collect();
    // a sketch of about one counter per four rows of either permutation, up to 2^20 a row
    let rows: u64 = spo
        .blocks
        .iter()
        .chain(ops.blocks.iter())
        .try_fold(0u64, |n, m| n.checked_add(m.rows as u64))
        .ok_or_else(|| Error::invalid("node set row count overflow"))?;
    let width = (rows / 4).clamp(1 << 10, 1 << 20).next_power_of_two() as usize;
    let sketch_credit = pool
        .reserve(Sketch::bytes(width, rows))
        .map_err(memory::refused)?;
    let sketch = Sketch::new(width, rows);
    let link_credit = pool
        .reserve(links::scratch(rows / 2, predicates.len()))
        .map_err(memory::refused)?;
    let sample = links::Sample::new(&spo, rows / 2, predicates, sample, interrupted)?;
    // Leave half the variable pool for scratch and wide individual nodes.
    // The sum over distinct signatures is monotone and order-independent.
    // A worker's live balance or the sum of worker copies would be neither.
    let variable = bytes / 2 - (sketch_credit.bytes() + link_credit.bytes()) as usize;
    let first = count_pass(
        Some(&sample),
        &spo,
        &ops,
        &ranges,
        threads,
        rdf_type,
        seen,
        Rank::Exact {
            bytes: variable / (2 * WORKERS),
            fill: &sketch,
        },
        &pool,
        interrupted,
    )?;
    let (sets, rest) = match first {
        Ok(done) => done,
        // Rank only as many as the output holds. In this pass each worker
        // may hold twice that many signatures between prunes.
        Err(()) => match count_pass(
            None,
            &spo,
            &ops,
            &ranges,
            threads,
            rdf_type,
            seen.min(MAX_NODE_SETS),
            Rank::Sketch(&sketch),
            &pool,
            interrupted,
        )? {
            Ok(done) => done,
            Err(()) => unreachable!("a pass without a sketch to fill finishes"),
        },
    };
    let mut rest = rest;
    let kept = keep_top(sets, MAX_NODE_SETS, &mut rest);
    interrupted()?;
    let links = sample.finish(&kept);
    Ok((kept, rest.finish(), links))
}

/// One pass of the node count over `ranges` on `threads` threads, admitting signatures by
/// `rank`. The exact pass fills the sketch and returns `Err(())` if it
/// exceeds its byte or count limit. A second pass then ranks signatures
/// by the filled sketch. The counts of admitted signatures are exact.
#[allow(clippy::too_many_arguments)]
fn count_pass(
    sample: Option<&links::Sample>,
    spo: &Columns,
    ops: &Columns,
    ranges: &[(u64, Option<u64>)],
    threads: usize,
    rdf_type: Option<u64>,
    seen: usize,
    rank: Rank<'_>,
    pool: &sparkles_budget::ParentHandle,
    interrupted: &(dyn Fn() -> Result<()> + Sync),
) -> Result<std::result::Result<(SetMap, RestTally), ()>> {
    let admitted = Admitted {
        state: Mutex::new(AdmitState::default()),
        cap: seen,
        rank,
        overflowed: std::sync::atomic::AtomicBool::new(false),
    };
    let next = std::sync::atomic::AtomicUsize::new(0);
    let threads = threads.max(1).min(ranges.len().max(1));
    let refusal = Mutex::new(None);
    let results: Vec<Result<Piece>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| -> Result<Piece> {
                    let mut acc = Piece::new(pool)?;
                    let mut worst = None;
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(&(lo, hi)) = ranges.get(i) else {
                            return Ok(acc);
                        };
                        interrupted()?;
                        if let Err(e) = count_piece(
                            spo,
                            ops,
                            lo,
                            hi,
                            rdf_type,
                            &admitted,
                            &mut worst,
                            &mut acc,
                            sample,
                            interrupted,
                        ) {
                            // Only a refusal from this worker's own lease is
                            // retryable. Never mask I/O or caller errors.
                            if !acc.refused {
                                return Err(e);
                            }
                            next.store(ranges.len(), Ordering::Relaxed);
                            *refusal.lock() = Some(e);
                            return Ok(acc);
                        }
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join().unwrap_or_else(|_| {
                    Err(crate::error::Error::Corrupt(
                        "node set pass panicked".into(),
                    ))
                })
            })
            .collect()
    });
    if let Some(error) = refusal.into_inner() {
        for result in results {
            result?;
        }
        drop(admitted);
        if threads == 1 {
            tracing::warn!(target: "sparkles::builder", "node sets exceed the build memory allowance even with one worker");
            return Err(error);
        }
        tracing::info!(target: "sparkles::builder", workers = threads / 2,
            "retrying node set pass with fewer workers to fit the build memory allowance");
        // Duplicate signatures and remainder items can exhaust the pool
        // even after pruning. Retry this pass alone with fewer copies.
        // Sampling writes the same endpoints and takes maxima, but the
        // additive sketch must start empty when repeating the first pass.
        interrupted()?;
        if let Rank::Exact { fill, .. } = rank {
            fill.clear();
        }
        return count_pass(
            sample,
            spo,
            ops,
            ranges,
            threads / 2,
            rdf_type,
            seen,
            rank,
            pool,
            interrupted,
        );
    }
    let overflowed = admitted
        .overflowed
        .load(std::sync::atomic::Ordering::Relaxed);
    if overflowed && let Rank::Exact { bytes, .. } = rank {
        // the results are dropped; a pass ranked by the sketch follows
        for r in results {
            r?;
        }
        tracing::debug!(target: "sparkles::builder", seen, bytes, kept = seen.min(MAX_NODE_SETS),
            "node signature limit reached, counting by sketch");
        return Ok(Err(()));
    }
    // the signatures admitted at the end are the `seen` best-ranked of the data, each
    // with all its nodes; a piece's sets admitted earlier and pushed out later go to the
    // remainder with the nodes that went there directly
    let state = admitted.state.into_inner();
    drop(state.ranked);
    let mut sets = SetMap::default();
    let mut rest = RestTally::default();
    for r in results {
        let p = r?;
        rest.merge(p.rest);
        for (k, (n, t)) in p.sets {
            if !state.sigs.contains(&k) {
                rest.add(n, &k, &t, 1);
                continue;
            }
            match sets.get_mut(&k) {
                Some((m, u)) => {
                    *m += n;
                    for (x, y) in u.iter_mut().zip(&t) {
                        *x += y;
                    }
                }
                None => {
                    sets.insert(k, (n, t));
                }
            }
        }
    }
    Ok(Ok((sets, rest)))
}

/// Reading every page of a large mapped permutation retains input pages in
/// RSS. Keep the checked segment directory and read only the columns needed
/// for this block with positional I/O beyond the mapped allowance.
struct Columns {
    resident: Option<(Vec<super::sort::Compact>, Option<u8>)>,
    index: PermIndex,
    file: Option<Positioned>,
    positional_ranges: bool,
}

/// One descriptor per active scan, independent of the number of ranges.
#[derive(Default)]
struct ColumnBuffer {
    range: Option<(usize, Positioned)>,
    bytes: Vec<u8>,
}

impl std::ops::Deref for Columns {
    type Target = PermIndex;
    fn deref(&self) -> &Self::Target {
        &self.index
    }
}

impl Columns {
    fn open(
        dir: &Path,
        perm: Perm,
        allowance: usize,
        full: Option<&crate::format6::writer::full::Full>,
    ) -> Result<Self> {
        if let Some(full) = full {
            let index = full.index(perm, allowance)?;
            return Ok(Self {
                positional_ranges: index.disk_bytes() > allowance as u64,
                index,
                file: None,
                resident: None,
            });
        }
        let index = PermIndex::open(dir, perm)?;
        let file = (index.disk_bytes() > allowance as u64)
            .then(|| File::open(dir.join(format!("{}.dat", perm.name()))))
            .transpose()?;
        Ok(Self {
            index,
            file: file.map(Positioned::new),
            positional_ranges: false,
            resident: None,
        })
    }

    fn positional_file<'a>(
        &'a self,
        b: usize,
        range: &'a mut Option<(usize, Positioned)>,
    ) -> Result<Option<&'a Positioned>> {
        if !self.positional_ranges {
            return Ok(self.file.as_ref());
        }
        let (start, path) = self.index.build_member(b);
        if range.as_ref().is_none_or(|(at, _)| *at != start) {
            *range = Some((start, Positioned::new(File::open(path)?)));
        }
        Ok(range.as_ref().map(|(_, file)| file))
    }

    fn segment(
        &self,
        b: usize,
        c: usize,
        s: usize,
        buf: &mut ColumnBuffer,
    ) -> Result<crate::index::Col> {
        let Some(file) = self.positional_file(b, &mut buf.range)? else {
            // Only small permutations within the mapping allowance reach here.
            return self.decode_segment(b, c, s, false);
        };
        let (off, len) = self.frames_span(b, c, s, s + 1)?;
        let (from, to) = self.segment_rows(b, s);
        if len > (to - from) * 32 {
            return Err(Error::Corrupt(format!(
                "{} block {b} segment {s} column {c}",
                self.perm.name()
            )));
        }
        buf.bytes.resize(len, 0);
        file.read_exact_at(&mut buf.bytes, off as u64)?;
        self.index.decode_segment_bytes(b, &buf.bytes, to - from)
    }

    fn column(&self, b: usize, c: usize, buf: &mut ColumnBuffer) -> Result<crate::index::Col> {
        if let Some((rows, shift)) = &self.resident {
            use super::sort::Row;
            let m = &self.blocks[b];
            let start = m.row_start as usize;
            let values = rows[start..start + m.rows as usize]
                .iter()
                .map(|row| row.expand(*shift, Perm::Spo)[c])
                .collect::<Vec<_>>();
            return Ok(values.into());
        }
        let Some(file) = self.positional_file(b, &mut buf.range)? else {
            return self.decode_col(b, c);
        };
        let m = &self.blocks[b];
        let bad = || Error::Corrupt(format!("{} block {b} column {c}", self.perm.name()));
        let off = m
            .offset
            .checked_add(m.col_len[..c].iter().map(|&n| u64::from(n)).sum())
            .ok_or_else(bad)?;
        let len = m.col_len[c] as usize;
        // Every frame starts with a length and encodes at most ten bytes
        // per row. Check before allocating even for a corrupt directory.
        let rows = m.rows as usize;
        if rows > crate::index::BLOCK_ROWS || len > rows * 32 {
            return Err(bad());
        }
        buf.bytes.resize(len, 0);
        file.read_exact_at(&mut buf.bytes, off)?;
        self.index.decode_block_column(b, c, &buf.bytes)
    }
}

/// The blocks of `perm` that hold keys whose first column is in `[lo, hi)`.
fn blocks_of(perm: &PermIndex, lo: u64, hi: Option<u64>) -> std::ops::Range<usize> {
    let b0 = perm.blocks.partition_point(|m| m.last[0] < lo);
    let b1 = match hi {
        Some(h) => perm.blocks.partition_point(|m| m.first[0] < h),
        None => perm.blocks.len(),
    };
    b0..b1.max(b0)
}

/// Rows of one permutation, read block by block, with the columns `cols` decoded.
struct Rows<'a> {
    perm: &'a Columns,
    buf: ColumnBuffer,
    blocks: std::ops::Range<usize>,
    cols: &'a [usize],
    cur: Vec<crate::index::Col>,
    i: usize,
    n: usize,
}

impl<'a> Rows<'a> {
    fn new(perm: &'a Columns, blocks: std::ops::Range<usize>, cols: &'a [usize]) -> Rows<'a> {
        Rows {
            perm,
            buf: ColumnBuffer::default(),
            blocks,
            cols,
            cur: Vec::new(),
            i: 0,
            n: 0,
        }
    }

    /// The column values of the next row, or `None` at the end.
    fn next(&mut self, out: &mut [u64; 3]) -> Result<bool> {
        if let Some((rows, shift)) = &self.perm.resident {
            use super::sort::Row;
            if self.i >= self.n {
                let Some(b) = self.blocks.next() else {
                    return Ok(false);
                };
                let m = &self.perm.blocks[b];
                self.i = m.row_start as usize;
                self.n = self.i + m.rows as usize;
            }
            let row = rows[self.i].expand(*shift, Perm::Spo);
            self.i += 1;
            out.copy_from_slice(&row[..3]);
            return Ok(true);
        }
        while self.i >= self.n {
            let Some(b) = self.blocks.next() else {
                return Ok(false);
            };
            self.cur.clear();
            for &c in self.cols {
                self.cur.push(self.perm.column(b, c, &mut self.buf)?);
            }
            self.i = 0;
            self.n = self.perm.blocks[b].rows as usize;
        }
        for (k, c) in self.cur.iter().enumerate() {
            out[k] = c[self.i];
        }
        self.i += 1;
        Ok(true)
    }
}

/// Count the node sets of the nodes in `[lo, hi)` into `acc`, reading their outgoing
/// rows from SPO and their incoming rows from OPS together, in node order.
#[allow(clippy::too_many_arguments)]
fn count_piece(
    spo: &Columns,
    ops: &Columns,
    lo: u64,
    hi: Option<u64>,
    rdf_type: Option<u64>,
    admitted: &Admitted,
    worst: &mut Option<Ranked>,
    acc: &mut Piece,
    sample: Option<&links::Sample>,
    interrupted: &(dyn Fn() -> Result<()> + Sync),
) -> Result<()> {
    let mut visit = sample.map(|s| s.visit(lo));
    let inside = |x: u64| x >= lo && hi.is_none_or(|h| x < h);
    let mut s = Rows::new(spo, blocks_of(spo, lo, hi), &[0, 1, 2]);
    let mut o = Rows::new(ops, blocks_of(ops, lo, hi), &[0, 1]);
    let (mut sr, mut or) = ([0u64; 3], [0u64; 3]);
    // the next row of each in the piece's range, skipping those before it
    let mut steps = 0usize;
    let mut adv = |r: &mut Rows, k: &mut [u64; 3]| -> Result<bool> {
        loop {
            steps += 1;
            if steps.is_multiple_of(4096) {
                interrupted()?;
            }
            if !r.next(k)? {
                return Ok(false);
            }
            if k[0] < lo {
                continue;
            }
            return Ok(inside(k[0]));
        }
    };
    let mut s_ok = adv(&mut s, &mut sr)?;
    let mut o_ok = adv(&mut o, &mut or)?;
    let mut tally = NodeTally::default();
    let (mut items, mut counts) = (Vec::new(), Vec::new());
    while s_ok || o_ok {
        let node = match (s_ok, o_ok) {
            (true, true) => sr[0].min(or[0]),
            (true, false) => sr[0],
            _ => or[0],
        };
        while s_ok && sr[0] == node {
            tally.out(sr[1], sr[2], rdf_type, |width| acc.check_tally(width))?;
            s_ok = adv(&mut s, &mut sr)?;
        }
        while o_ok && or[0] == node {
            tally.inn(or[1], 1, |width| acc.check_tally(width))?;
            o_ok = adv(&mut o, &mut or)?;
        }
        tally.signature(&mut items, &mut counts);
        tally.clear();
        if let Some(f) = &mut visit {
            f(node, &items, &counts);
        }
        if items.is_empty() {
            continue;
        }
        if let Rank::Exact { fill, .. } = admitted.rank {
            fill.add(sig_hash(&items));
            // The second pass will recompute all counts. Continue sampling
            // and filling the sketch without touching the shared set table.
            if admitted.overflowed.load(Ordering::Relaxed) {
                continue;
            }
        }
        tally_node(admitted, worst, acc, &items, &counts)?;
    }
    Ok(())
}

/// A stable 64-bit hash of a signature, the same in every build and on every host.
fn sig_hash(items: &[u64]) -> u64 {
    // splitmix64's finalizer over a running sum, item by item
    let mix = |mut z: u64| {
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    items.iter().fold(items.len() as u64, |h, &x| {
        mix(h.wrapping_add(0x9e37_79b9_7f4a_7c15).wrapping_add(x) ^ h.rotate_left(17))
    })
}

/// A count-min sketch of the nodes per signature: four rows of `width` counters, each
/// signature counted in one counter of each row and estimated by the smallest. Its counts
/// are sums, the same whatever the order the threads add them in.
struct Sketch {
    width: usize,
    counts: Counters,
}

// Disjoint ranges visit each subject or object once. Even if all hashes
// collide, a cell cannot exceed the combined SPO and OPS row count.
enum Counters {
    Narrow(Vec<AtomicU32>),
    Wide(Vec<AtomicU64>),
}

impl Sketch {
    const ROWS: usize = 4;

    fn bytes(width: usize, rows: u64) -> u64 {
        let size = if u32::try_from(rows).is_ok() {
            size_of::<AtomicU32>()
        } else {
            size_of::<AtomicU64>()
        };
        (width * Self::ROWS * size) as u64
    }

    fn new(width: usize, rows: u64) -> Sketch {
        debug_assert!(width.is_power_of_two());
        let cells = 0..width * Self::ROWS;
        let counts = if u32::try_from(rows).is_ok() {
            Counters::Narrow(cells.map(|_| AtomicU32::new(0)).collect())
        } else {
            Counters::Wide(cells.map(|_| AtomicU64::new(0)).collect())
        };
        Sketch { width, counts }
    }

    fn slot(&self, h: u64, row: usize) -> usize {
        // double hashing: the low and high halves of the hash
        let step = (h >> 32) | 1;
        row * self.width
            + ((h as u32 as u64).wrapping_add(row as u64 * step) as usize & (self.width - 1))
    }

    fn clear(&self) {
        match &self.counts {
            Counters::Narrow(c) => c.iter().for_each(|n| n.store(0, Ordering::Relaxed)),
            Counters::Wide(c) => c.iter().for_each(|n| n.store(0, Ordering::Relaxed)),
        }
    }

    fn add(&self, h: u64) {
        for row in 0..Self::ROWS {
            let i = self.slot(h, row);
            match &self.counts {
                Counters::Narrow(c) => {
                    c[i].fetch_add(1, Ordering::Relaxed);
                }
                Counters::Wide(c) => {
                    c[i].fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    fn estimate(&self, h: u64) -> u64 {
        (0..Self::ROWS)
            .map(|row| match &self.counts {
                Counters::Narrow(c) => u64::from(c[self.slot(h, row)].load(Ordering::Relaxed)),
                Counters::Wide(c) => c[self.slot(h, row)].load(Ordering::Relaxed),
            })
            .min()
            .unwrap_or(0)
    }
}

/// The first pass needs all signatures or none. The second ranks them
/// by their nodes in a filled sketch, most first, ties broken by hash.
#[derive(Clone, Copy)]
enum Rank<'a> {
    Exact { bytes: usize, fill: &'a Sketch },
    Sketch(&'a Sketch),
}

/// A signature with its rank: smaller ranks better, and the signature itself breaks a tie
/// of hashes, so that the order is total.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Ranked {
    fewer: u64,
    hash: u64,
    sig: Box<[u64]>,
}

/// The exact pass stores distinct signatures until either limit is reached.
/// The ranked pass shares among its threads the `cap`
/// best-ranked of those met so far. A signature met while fewer than `cap` are admitted
/// is admitted, and once `cap` are, it is admitted only by pushing out the worst-ranked.
/// The worst admitted rank only improves, so a signature turned away or pushed out never
/// returns. A signature among the `cap` best-ranked of the whole data is therefore
/// admitted the first time any thread meets it and never pushed out, and holds all its
/// nodes, whichever order the threads meet them in. A partial compaction relies on that
/// when it removes a node's old signature.
struct Admitted<'a> {
    state: Mutex<AdmitState>,
    cap: usize,
    rank: Rank<'a>,
    /// Whether a signature was turned away or pushed out.
    overflowed: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct AdmitState {
    sigs: FxHashSet<Box<[u64]>>,
    distinct_bytes: usize,
    /// the admitted signatures by rank, the worst on top
    ranked: std::collections::BinaryHeap<Ranked>,
}

impl Admitted<'_> {
    /// Whether `items` is admitted now. `worst` caches the worst admitted rank a thread
    /// last saw once `cap` are admitted: a signature ranked below it is turned away
    /// without the lock, since that rank only improves.
    fn admit(&self, items: &[u64], worst: &mut Option<Ranked>) -> bool {
        let sketch = match self.rank {
            Rank::Sketch(sketch) => sketch,
            Rank::Exact { bytes, .. } => {
                let mut st = self.state.lock();
                if st.sigs.contains(items) {
                    return true;
                }
                let size = set_bytes(items);
                if st.sigs.len() == self.cap || size > bytes - st.distinct_bytes {
                    self.overflowed.store(true, Ordering::Relaxed);
                    return false;
                }
                st.distinct_bytes += size;
                st.sigs.insert(items.into());
                return true;
            }
        };
        let hash = sig_hash(items);
        let fewer = u64::MAX - sketch.estimate(hash);
        let below = |w: &Ranked| (fewer, hash, items) > (w.fewer, w.hash, &w.sig[..]);
        if worst.as_ref().is_some_and(below) {
            // Once overflow is known, keep rejections read-only across workers.
            if !self.overflowed.load(Ordering::Relaxed) {
                self.overflowed.store(true, Ordering::Relaxed);
            }
            return false;
        }
        let mut st = self.state.lock();
        if st.sigs.contains(items) {
            return true;
        }
        let me = Ranked {
            fewer,
            hash,
            sig: items.to_vec().into_boxed_slice(),
        };
        let admit = if st.sigs.len() < self.cap {
            true
        } else {
            self.overflowed
                .store(true, std::sync::atomic::Ordering::Relaxed);
            match st.ranked.peek() {
                Some(w) if me < *w => {
                    let out = st.ranked.pop().expect("a worst signature");
                    st.sigs.remove(&out.sig);
                    true
                }
                _ => false,
            }
        };
        if admit {
            st.sigs.insert(me.sig.clone());
            st.ranked.push(me);
        }
        if st.sigs.len() >= self.cap {
            *worst = st.ranked.peek().cloned();
        }
        admit
    }

    /// Move the sets of `acc` that were pushed out since the thread admitted them into its
    /// remainder. They never return, so a thread's sets stay within twice the cap however
    /// often the admitted signatures change.
    fn prune(&self, acc: &mut Piece) {
        let st = self.state.lock();
        let rest = &mut acc.rest;
        acc.sets.retain(|k, (n, t)| {
            let keep = st.sigs.contains(k);
            if !keep {
                acc.set_bytes -= set_bytes(k);
                rest.add(*n, k, t, 1);
            }
            keep
        });
    }
}

fn set_bytes(items: &[u64]) -> usize {
    384 + 32 * items.len()
}

/// Count one node of signature `items`, with `counts` triples per item, into `acc`: into
/// its set when the signature is admitted, and into the remainder otherwise.
fn tally_node(
    admitted: &Admitted,
    worst: &mut Option<Ranked>,
    acc: &mut Piece,
    items: &[u64],
    counts: &[u64],
) -> Result<()> {
    if let Some((n, t)) = acc.sets.get_mut(items) {
        *n += 1;
        for (x, c) in t.iter_mut().zip(counts) {
            *x += c;
        }
        return Ok(());
    }
    let size = set_bytes(items);
    acc.charge(size)?;
    if !admitted.admit(items, worst) {
        if matches!(admitted.rank, Rank::Exact { .. }) {
            return Ok(());
        }
        acc.rest.add(1, items, counts, 1);
        return acc.charge(0);
    }
    acc.set_bytes += size;
    acc.sets
        .insert(items.to_vec().into_boxed_slice(), (1, counts.to_vec()));
    if acc.sets.len() >= admitted.cap.saturating_mul(2).max(2) {
        admitted.prune(acc);
        acc.charge(0)?;
    }
    Ok(())
}

/// What is wrong with the shape of `c` among the statistics `s`, for `sparkles check`.
pub fn check(s: &super::Stats, c: &Correlations) -> Option<String> {
    let sets = |name: &str, v: &super::Sets| -> Option<String> {
        for (i, set) in v.rows().enumerate() {
            if !set.well_formed()
                || set.subjects == 0
                || set
                    .pairs()
                    .enumerate()
                    .any(|(j, (p, n))| n < set.subjects || j > 0 && set.pair(j - 1).0 >= p)
            {
                return Some(format!("{name} set {i} is malformed"));
            }
        }
        None
    };
    let rest = |name: &str, r: &Rest| -> Option<String> {
        if r.items.windows(2).any(|w| w[0].0 >= w[1].0)
            || r.items.iter().any(|&(_, h, t)| h == 0 || h > r.n || t < h)
        {
            return Some(format!("the {name} remainder is malformed"));
        }
        None
    };
    if let Some(links) = &c.links
        && (links.degrees.windows(2).any(|w| w[0].0 >= w[1].0)
            || links.degrees.iter().any(|&(p, a, b)| {
                s.predicate(p)
                    .is_none_or(|stat| a == 0 || b == 0 || a.max(b) > stat.count)
            })
            || links
                .pairs
                .iter()
                .any(|&(_, a, b, n)| a.max(b) as usize >= c.node_sets.len() || n == 0)
            || links.pairs.windows(2).any(|w| {
                let key = |(p, a, b, _)| (p, a, b);
                key(w[0]) >= key(w[1])
            })
            || links.pairs.iter().map(|x| u64::from(x.3)).sum::<u64>() > u64::from(links.sampled))
    {
        return Some("malformed characteristic pairs or predicate degrees".into());
    }
    sets("subject", &s.charsets)
        .or_else(|| sets("node", &c.node_sets))
        .or_else(|| rest("subject", &c.subject_rest))
        .or_else(|| rest("node", &c.node_rest))
        .or_else(|| {
            (c.subject_rest.n != s.charset_others).then(|| {
                format!(
                    "the subject remainder holds {} subjects, the statistics count {} outside the kept sets",
                    c.subject_rest.n, s.charset_others
                )
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admitted(cap: usize, sketch: &Sketch) -> Admitted<'_> {
        Admitted {
            state: Mutex::new(AdmitState::default()),
            cap,
            rank: Rank::Sketch(sketch),
            overflowed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Distinct signatures, best-ranked by hash first.
    fn by_rank(n: u64) -> Vec<Vec<u64>> {
        let mut v: Vec<Vec<u64>> = (0..n).map(|i| vec![i + 1]).collect();
        v.sort_by_key(|s| sig_hash(s));
        v
    }

    #[test]
    fn a_signature_turned_away_without_the_lock_is_an_overflow() {
        let sigs = by_rank(2);
        // the better-ranked one first: the other is turned away by the thread's cached
        // worst rank, without the lock, and the pass must still see an overflow
        for order in [[0, 1], [1, 0]] {
            let sketch = Sketch::new(1, 0);
            let a = admitted(1, &sketch);
            let (mut worst, mut acc) = (None, Piece::new(&memory::pool(32 * MIB)).unwrap());
            for &i in &order {
                tally_node(&a, &mut worst, &mut acc, &sigs[i], &[1]).unwrap();
            }
            assert!(
                a.overflowed.load(std::sync::atomic::Ordering::Relaxed),
                "order {order:?}"
            );
            assert_eq!(acc.sets.len() as i64 + acc.rest.n, 2);
            let kept: Vec<_> = a.state.lock().sigs.iter().cloned().collect();
            assert_eq!(kept, vec![sigs[0].clone().into_boxed_slice()]);
        }
    }

    #[test]
    fn pushed_out_signatures_leave_the_thread_sets() {
        // every signature ranks better than those before it, so each pushes one out
        let sigs = by_rank(10_000);
        let sketch = Sketch::new(1, 0);
        let a = admitted(4, &sketch);
        let (mut worst, mut acc) = (None, Piece::new(&memory::pool(32 * MIB)).unwrap());
        for s in sigs.iter().rev() {
            tally_node(&a, &mut worst, &mut acc, s, &[2]).unwrap();
            assert!(acc.sets.len() <= 8, "{} sets held", acc.sets.len());
        }
        a.prune(&mut acc);
        let st = a.state.lock();
        assert_eq!(st.sigs.len(), 4);
        assert!(acc.sets.keys().all(|k| st.sigs.contains(k)));
        assert_eq!(acc.sets.len(), 4);
        assert_eq!(acc.rest.n, 10_000 - 4);
        let held: u64 = acc.sets.values().map(|(n, _)| n).sum();
        assert_eq!(held, 4);
        for s in &sigs[..4] {
            assert!(st.sigs.contains(&s[..]));
        }
    }

    #[test]
    fn positional_and_mapped_columns_agree_across_segments() {
        use crate::index::{BLOCK_ROWS, PermWriter};
        let dir = tempfile::tempdir().unwrap();
        let mut w = PermWriter::create(dir.path(), Perm::Spo).unwrap();
        for i in 0..(BLOCK_ROWS as u64 + 77) {
            w.push([i, i % 5, u64::MAX - i, 0]).unwrap();
        }
        w.finish(dir.path(), Perm::Spo).unwrap();
        let cols = Columns::open(dir.path(), Perm::Spo, 0, None).unwrap();
        assert!(cols.file.is_some());
        for n in [0, 1, 3, 17, 33, links::LIMIT] {
            let got = links::sample_edges(&cols, cols.rows, n, &|| Ok(())).unwrap();
            let expected = (0..n)
                .map(|i| {
                    let row = links::position(i, cols.rows, n);
                    [row, row % 5, u64::MAX - row]
                })
                .collect::<Vec<_>>();
            assert_eq!(got, expected);
        }
        let mut buf = ColumnBuffer::default();
        for block in 0..cols.blocks.len() {
            for column in 0..4 {
                assert_eq!(
                    cols.column(block, column, &mut buf).unwrap(),
                    cols.decode_col(block, column).unwrap()
                );
            }
        }
    }

    #[test]
    fn sparse_sample_matches_full_column_decode_at_the_production_limit() {
        use crate::index::{BLOCK_ROWS, PermWriter, SEG_ROWS};
        let dir = tempfile::tempdir().unwrap();
        let mut w = PermWriter::create(dir.path(), Perm::Spo).unwrap();
        // Skip entire segments and put the last midpoint in a partial segment.
        let n = links::LIMIT;
        let rows = n * SEG_ROWS + BLOCK_ROWS + 3 * SEG_ROWS / 4;
        for i in 0..rows as u64 {
            w.push([i, i % 13, u64::MAX - i, 0]).unwrap();
        }
        w.finish(dir.path(), Perm::Spo).unwrap();
        let cols = Columns::open(dir.path(), Perm::Spo, 0, None).unwrap();
        assert!(cols.file.is_some() && cols.resident.is_none());
        assert!(cols.rows > (n * cols.segs.seg_rows) as u64);
        let sampled = links::sample_edges(&cols, cols.rows, n, &|| Ok(())).unwrap();

        // Reproduce the original sampler from whole block columns, independently
        // of the segment offsets and the positional reader.
        let mut expected = Vec::with_capacity(n);
        for (b, block) in cols.blocks.iter().enumerate() {
            let [s, p, o] = [0, 1, 2].map(|c| cols.decode_col(b, c).unwrap());
            while expected.len() < n {
                let row = links::position(expected.len(), cols.rows, n) - block.row_start;
                if row >= u64::from(block.rows) {
                    break;
                }
                let i = row as usize;
                expected.push([s[i], p[i], o[i]]);
            }
        }
        assert_eq!(expected.len(), n);
        assert_eq!(sampled, expected);
    }

    #[test]
    fn sparse_sample_skips_unselected_frames_and_checks_selected_codecs() {
        use crate::index::{PermWriter, SEG_ROWS};
        let dir = tempfile::tempdir().unwrap();
        let mut w = PermWriter::create(dir.path(), Perm::Spo).unwrap();
        for i in 0..(4 * SEG_ROWS) as u64 {
            w.push([i, 1, 2, 0]).unwrap();
        }
        w.finish(dir.path(), Perm::Spo).unwrap();
        // Give segment 0 a BP01 tag in a legacy column. The sole midpoint
        // lies in segment 2. A dense read would trip the codec check.
        let file = Positioned::new(
            File::options()
                .write(true)
                .open(dir.path().join("spo.dat"))
                .unwrap(),
        );
        file.write_all_at(b"BP1\xff", 0).unwrap();
        drop(file);
        let cols = Columns::open(dir.path(), Perm::Spo, 0, None).unwrap();
        let edges = links::sample_edges(&cols, cols.rows, 1, &|| Ok(())).unwrap();
        assert_eq!(edges, [[2 * SEG_ROWS as u64, 1, 2]]);
        let err = links::sample_edges(&cols, cols.rows, 3, &|| Ok(())).unwrap_err();
        assert!(
            err.to_string().contains("mismatched segment frame"),
            "{err}"
        );
    }

    #[test]
    fn positional_statistics_follow_range_offsets_and_restore_grid_labels() {
        let root = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir_in(root.path()).unwrap();
        let mut meta = crate::builder::IndexMeta {
            terms: 12_345,
            quads: 12_345,
            created: crate::builder::now_rfc3339(),
            ..Default::default()
        };
        crate::format6::writer::Build {
            dir: root.path(),
            scratch: scratch.path(),
            dataset: uuid::Uuid::new_v4(),
            generation: 1,
            shift: 40,
            interrupt: &|| Ok(()),
        }
        .fixture(
            &mut meta,
            |i| format!("<urn:s{i:05}").into_bytes(),
            4097,
            8194,
            crate::builder::VocabCodec::Front,
        )
        .unwrap();
        let index = PermIndex::open_ranges(
            root.path(),
            Perm::Spo,
            meta.directory.as_deref().unwrap(),
            &mut crate::budgeted::Unlimited,
        )
        .unwrap();
        let cols = Columns {
            index,
            file: None,
            positional_ranges: true,
            resident: None,
        };
        let got = links::sample_edges(&cols, cols.rows, 5, &|| Ok(())).unwrap();
        for (i, edge) in got.iter().enumerate() {
            let row = links::position(i, cols.rows, 5);
            let label = |r| Id::new(Tag::Vocab, (r + 1) << 40).0;
            assert_eq!(*edge, [label(row), label(0), label(row)]);
        }
        let mut buf = ColumnBuffer::default();
        for block in (0..cols.blocks.len()).rev() {
            for c in 0..4 {
                assert_eq!(
                    cols.column(block, c, &mut buf).unwrap(),
                    cols.decode_col(block, c).unwrap()
                );
            }
        }
    }

    #[test]
    fn sketch_width_tracks_the_worst_collision() {
        for (bound, bytes) in [(u64::from(u32::MAX), 16), (1 << 32, 32)] {
            assert_eq!(Sketch::bytes(1, bound), bytes);
            let sketch = Sketch::new(1, bound);
            std::thread::scope(|s| {
                for i in 0..4 {
                    s.spawn(|| {
                        for h in 0..1000 {
                            sketch.add(h);
                        }
                    });
                    assert!(sketch.estimate(i) <= 4000);
                }
            });
            assert_eq!(sketch.estimate(0), 4000);
        }
    }

    #[test]
    fn sketch_error_on_skew_stays_below_one_percent_of_the_population() {
        let sketch = Sketch::new(1024, u32::MAX.into());
        let mut population = 0;
        let exact: Vec<_> = (1..=4096u64)
            .map(|i| {
                let hash = sig_hash(&[
                    1,
                    i + 1,
                    in_item(Id::new(crate::id::Tag::Vocab, i).0).unwrap(),
                ]);
                let count = 10000 / i;
                population += count;
                for _ in 0..count {
                    sketch.add(hash);
                }
                (hash, count)
            })
            .collect();
        for (hash, count) in exact {
            let estimated = sketch.estimate(hash);
            assert!(estimated >= count);
            assert!((estimated - count) * 100 < population);
        }
    }

    #[test]
    fn wide_repeated_sets_and_remainders_fit_a_shared_pool() {
        use crate::index::PermWriter;
        use std::sync::{Barrier, atomic::AtomicUsize};

        // Each block repeats all 2,048 signatures. Self loops give each node
        // 16 outgoing and 16 incoming items, with one distinct predicate per
        // signature. Four copies of even the winning 1,024 sets need 5.5 MiB.
        let dir = tempfile::tempdir().unwrap();
        let id = |i| Id::new(Tag::Vocab, i).0;
        for perm in [Perm::Spo, Perm::Ops] {
            let mut writer = PermWriter::create(dir.path(), perm).unwrap();
            for i in 0..8192 {
                let node = id(10000 + i);
                for p in (0..15).chain([15 + i % 2048]) {
                    writer.push([node, id(p), node, 0]).unwrap();
                }
            }
            writer.finish(dir.path(), perm).unwrap();
        }
        let spo = Columns::open(dir.path(), Perm::Spo, 0, None).unwrap();
        let ops = Columns::open(dir.path(), Perm::Ops, 0, None).unwrap();
        let ranges: Vec<_> = (0..4)
            .map(|i| {
                let lo = id(10000 + i * 2048);
                (lo, Some(lo + 2048))
            })
            .collect();
        // An empty sketch makes all signatures tie, so hash determines
        // which half survives, regardless of which worker meets them first.
        let sketch = Sketch::new(1, 0);
        let run = |threads, seen, rank| {
            // Start one range on each worker, even on a busy test host.
            let start = Barrier::new(threads);
            let calls = AtomicUsize::new(0);
            let (sets, mut rest) = count_pass(
                None,
                &spo,
                &ops,
                &ranges,
                threads,
                None,
                seen,
                rank,
                &memory::pool(4 * MIB),
                &|| {
                    if calls.fetch_add(1, Ordering::Relaxed) < threads {
                        start.wait();
                    }
                    Ok(())
                },
            )
            .unwrap()
            .unwrap();
            (keep_top(sets, MAX_NODE_SETS, &mut rest), rest.finish())
        };
        let one = run(1, 1024, Rank::Sketch(&sketch));
        assert_eq!(one.0.len(), 1024);
        assert!(
            one.0
                .iter()
                .all(|s| s.subjects == 4 && s.triples == [4; 32])
        );
        assert_eq!(one.1.n, 4096);
        assert_eq!(one.1.items.len(), 2 * (15 + 1024));
        assert!(run(4, 1024, Rank::Sketch(&sketch)) == one);

        // Retrying the exact pass must discard every partial sketch count.
        let fill = Sketch::new(1, 0);
        let exact = run(
            4,
            2048,
            Rank::Exact {
                bytes: 3 * MIB,
                fill: &fill,
            },
        );
        assert_eq!(exact.0.len(), 2048);
        assert_eq!(exact.1.n, 0);
        assert_eq!(fill.estimate(0), 8192);

        // The first pass must finish the sketch after its distinct-byte
        // allowance runs out, even when the count limit is never reached.
        for threads in [1, 4] {
            let fill = Sketch::new(1, 0);
            assert!(
                count_pass(
                    None,
                    &spo,
                    &ops,
                    &ranges,
                    threads,
                    None,
                    MAX_NODE_SETS_SEEN,
                    Rank::Exact {
                        bytes: MIB,
                        fill: &fill
                    },
                    &memory::pool(4 * MIB),
                    &|| Ok(()),
                )
                .unwrap()
                .is_err()
            );
            assert_eq!(fill.estimate(0), 8192);
        }

        let count = |threads| {
            node_sets_budgeted(
                dir.path(),
                None,
                threads,
                1024,
                512 * MIB,
                &[],
                None,
                None,
                &|| Ok(()),
            )
            .unwrap()
        };
        let full = count(1);
        assert_eq!(full.0.len(), 1024);
        assert_eq!(full.1.n, 4096);
        assert!(count(4) == full);
    }

    #[test]
    fn signature_limit_refuses_wide_sets_instead_of_changing_ranking() {
        let mut piece = Piece::new(&memory::pool(1024)).unwrap();
        let mut worst = None;
        let sketch = Sketch::new(1, 0);
        let a = admitted(256, &sketch);
        let error = tally_node(&a, &mut worst, &mut piece, &[1; 128], &[1; 128]).unwrap_err();
        assert!(matches!(error, Error::BudgetExceeded(_)));
        assert!(piece.sets.is_empty());
    }
}
