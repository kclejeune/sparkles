//! Partial compaction: a new generation that rewrites only the blocks of each
//! permutation that the delta touches, and copies the others as they are encoded.
//!
//! A delta key belongs to the first block whose last key is not below it (the last
//! block takes the keys past the end). Each run of consecutive blocks that holds delta
//! keys is decoded, merged with the delta and encoded again into as few blocks as its
//! rows need, of even size. Every other block is copied byte for byte, so the new
//! permutation reads the same as a full build of the same quads would, block boundaries
//! aside. An ordered tail of new IRIs extends the encoded vocabulary without
//! moving existing IDs. A `partitioned` generation also fits interleaved keys into free
//! labels. The statistics are updated from the delta and exact counts of the old
//! generation, and the predicate patterns from the old generation's tables and the
//! subjects the delta touches ([`crate::patterns::rewrite`]).
//!
//! The C13 spec (Phase 2) has the design and the cost model.

mod six;
use super::*;
use crate::builder::correlations::{self, NodeTally, Rest, RestTally};
use crate::builder::stats_collector::{
    StatsCredit, admit_vec_grow, incremental_pool_for, partial_pool_for,
};
use crate::builder::{CharSet, MAX_CHARSETS, PredicateStat};
use crate::index::{BLOCK_ROWS, BlockMeta, PermWriter};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use sparkles_budget::{MemoryLease, ParentHandle};

/// The block cache of the statistics update.
const STATS_CACHE_BYTES: u64 = 64 << 20;

/// What the statistics update holds besides its charged arrays: the decoded blocks in its
/// private cache, and the distinct items of each of its two node tallies.
#[derive(Clone, Copy)]
struct StatsScratch {
    cache: u64,
    hub: usize,
}

impl StatsScratch {
    const FULL: StatsScratch = StatsScratch {
        cache: STATS_CACHE_BYTES,
        hub: HUB_BYTES,
    };

    /// A quarter of `limit` at most, so that the update fits beside its arrays.
    fn within(limit: Option<u64>) -> StatsScratch {
        let Some(limit) = limit else {
            return Self::FULL;
        };
        StatsScratch {
            cache: (limit / 8).min(STATS_CACHE_BYTES),
            hub: usize::try_from(limit / 16)
                .unwrap_or(usize::MAX)
                .min(HUB_BYTES),
        }
    }

    fn bytes(self) -> u64 {
        self.cache + 2 * self.hub as u64
    }
}

/// The cost model of the automatic choice, in milliseconds of a compaction's wall time
/// per unit, measured on the 10.5M-triple benchmark data (the C13 spec, Phase 2): a full
/// build per quad, a partial compaction per block it rewrites and per block it copies,
/// and its statistics update per delta quad.
const FULL_MS_PER_QUAD: f64 = 1.0e-3;
const REWRITE_MS_PER_BLOCK: f64 = 0.65;
const COPY_MS_PER_BLOCK: f64 = 0.05;
const STATS_MS_PER_DELTA_QUAD: f64 = 6.5e-3;
/// Blocks after a partial compaction, at most, as a multiple of the blocks a full build
/// would write. Past it the automatic choice rebuilds everything, which packs them again.
pub(crate) const MAX_FRAGMENTATION: f64 = 1.25;

/// Whether a compaction may rewrite only the blocks the delta touches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PartialMode {
    /// when the base IDs stay fixed and the delta touches few enough blocks
    #[default]
    Auto,
    /// never: every compaction rebuilds the whole generation
    Off,
    /// whenever the base IDs stay fixed, however many blocks it touches
    Always,
}

impl PartialMode {
    pub fn as_str(self) -> &'static str {
        match self {
            PartialMode::Auto => "auto",
            PartialMode::Off => "off",
            PartialMode::Always => "always",
        }
    }

    pub fn parse(s: &str) -> Option<PartialMode> {
        match s.trim() {
            "auto" => Some(PartialMode::Auto),
            "off" | "false" | "no" => Some(PartialMode::Off),
            "always" => Some(PartialMode::Always),
            _ => None,
        }
    }
}

/// What a permutation's new file is made of, in key order.
#[derive(Debug)]
enum Seg {
    /// Consecutive old blocks, copied without decoding.
    Copy { lo: usize, hi: usize },
    /// old blocks `lo..hi` merged with their delta keys into `rows` rows (with no old
    /// blocks, the inserted keys alone)
    Run { lo: usize, hi: usize, rows: u64 },
}

/// The blocks a partial compaction rewrites and copies.
#[derive(Default)]
pub(crate) struct PartialPlan {
    extension: Option<Extension>,
    perms: Vec<Vec<Seg>>,
    /// old blocks rewritten
    pub rewritten: u64,
    /// Compressed column bytes decoded, and all compressed column bytes.
    pub rewritten_bytes: u64,
    pub column_bytes: u64,
    /// old blocks in all
    pub blocks: u64,
    /// blocks the new permutations will have
    pub blocks_after: u64,
    /// blocks a full build would write
    pub blocks_full: u64,
    /// quads the new generation will hold, and quads in the delta
    pub quads: u64,
    pub delta_quads: u64,
}

impl PartialPlan {
    /// The share of old blocks rewritten (for measurements).
    #[cfg(test)]
    pub fn share(&self) -> f64 {
        self.rewritten as f64 / self.blocks.max(1) as f64
    }

    /// Blocks after the compaction as a multiple of a full build's.
    pub fn fragmentation(&self) -> f64 {
        self.blocks_after as f64 / self.blocks_full.max(1) as f64
    }

    /// The estimated milliseconds of this partial compaction and of a full build.
    pub fn estimate_ms(&self) -> (f64, f64) {
        // The copy component is I/O. Price it in average-sized blocks of
        // this generation. Decode and encode work still scales with rows.
        let copied = if self.column_bytes == 0 {
            (self.blocks - self.rewritten) as f64
        } else {
            self.blocks as f64 * (self.column_bytes - self.rewritten_bytes) as f64
                / self.column_bytes as f64
        };
        let partial = self.rewritten as f64 * REWRITE_MS_PER_BLOCK
            + copied * COPY_MS_PER_BLOCK
            + self.delta_quads as f64 * STATS_MS_PER_DELTA_QUAD;
        (partial, self.quads as f64 * FULL_MS_PER_QUAD)
    }

    /// Why the automatic choice builds in full rather than by this plan (`None`: it
    /// follows the plan).
    pub fn auto_refusal(&self) -> Option<String> {
        let (partial, full) = self.estimate_ms();
        if partial >= full {
            return Some(format!(
                "a full build is estimated to be quicker ({full:.0} ms against {partial:.0} ms)"
            ));
        }
        if self.fragmentation() > MAX_FRAGMENTATION {
            return Some(format!(
                "it would leave {} blocks where a full build writes {}",
                self.blocks_after, self.blocks_full
            ));
        }
        None
    }
}

struct Extension {
    keys: Vec<Vec<u8>>,
    placements: Vec<six::Placement>,
    translated: Box<Snapshot>,
}

/// The bytes of a new term besides its key: its entry and its placement, both in vectors
/// that grow, its key's vector and its slot in the map from old to new IDs.
const TERM_BYTES: u64 = 256;
/// The nodes one translated quad copies, in all seven trees, and the bytes one inserted
/// quad takes in seven sparsely filled trees.
const TRANSLATED_PATH_BYTES: u64 = 64 << 10;
const TRANSLATED_ROW_BYTES: u64 = 1 << 10;

// Each quad position leads one permutation. Only visit the delta-ID range
// in each tree, and translate each changed quad once even if it has several
// new terms. The snapshot's other persistent subtrees remain shared. `admit` is
// asked for the bytes of each part of the extension before it is allocated.
fn new_terms(
    snap: &Snapshot,
    check: &dyn Fn() -> Result<()>,
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<std::result::Result<Option<Extension>, String>> {
    let g = &snap.generation;
    // Both index formats plan the vocabulary extension before writing any
    // output. Decline incremental statistics here so a full build can repair them.
    check()?;
    if g.stats.verify_sets().is_err() {
        return Ok(Err("stats.bin failed validation".into()));
    }
    let mut ids = FxHashMap::default();
    let mut entries = Vec::new();
    let mut last = None;
    let changed = |perm: Perm| {
        snap.delta.ins[perm.index()].range(
            [Id::delta(0).0, 0, 0, 0]
                ..=[Id::delta(id::PAYLOAD_MASK).0, u64::MAX, u64::MAX, u64::MAX],
        )
    };
    let by_position = [Perm::Spo, Perm::Pso, Perm::Osp, Perm::Gspo];
    for perm in by_position {
        for (i, key) in changed(perm).enumerate() {
            if i.is_multiple_of(1024) {
                check()?;
            }
            let id = Id(key[0]);
            if ids.contains_key(&id) {
                continue;
            }
            let refusal =
                || Err("inserted terms not in the vocabulary would move existing IDs".into());
            if g.vocab.is_empty() {
                return Ok(refusal());
            }
            if g.meta.directory.is_none() && last.is_none() {
                last = Some(
                    g.vocab
                        .get(crate::vocab::VocabRank(g.vocab.len() - 1))
                        .ok_or_else(|| Error::Corrupt("invalid final vocabulary key".into()))?,
                );
            }
            // Charge the key and its entries before copying any of its bytes.
            let term = g
                .dvocab
                .get_admitted(id.payload(), |len| admit(len as u64 + TERM_BYTES))?
                .ok_or_else(|| Error::Corrupt("missing delta vocabulary key".into()))?;
            ids.insert(id, Id::UNDEF);
            // No literal or triple-term boundary, numeric value, FSST
            // split or existing ID may move under a partial rewrite.
            if last
                .as_ref()
                .is_some_and(|key| !term.starts_with(b"<") || *key >= term)
            {
                return Ok(refusal());
            }
            entries.push((term, id));
        }
    }
    if entries.is_empty() {
        return Ok(Ok(None));
    }
    sparkles_budget::sort_checked(&mut entries, check)?;
    let placements = if let Some(d) = &g.meta.directory {
        let Some(labels) = six::place(&g.vocab, d.shift, &entries, check)? else {
            return Ok(Err("the insertion gap has no free vocabulary labels".into()));
        };
        labels
    } else {
        Vec::new()
    };
    let mut keys = Vec::with_capacity(entries.len());
    for (i, (key, id)) in entries.into_iter().enumerate() {
        if i.is_multiple_of(1024) {
            check()?;
        }
        let index = if let Some(p) = placements.get(i) {
            p.id
        } else {
            g.vocab
                .len()
                .checked_add(i as u64)
                .and_then(|n| crate::vocab::VocabRank(n).format5_id())
                .ok_or_else(|| Error::invalid("vocabulary ID overflow"))?
        };
        ids.insert(id, index);
        keys.push(key);
    }
    // Each translated quad rewrites a path in every tree. The copied nodes never
    // exceed whole trees, whose leaves stay at least a quarter full.
    let changed_rows: u64 = by_position
        .into_iter()
        .map(|perm| changed(perm).count() as u64)
        .sum();
    let whole = (snap.delta.inserts() as u64).saturating_mul(TRANSLATED_ROW_BYTES);
    admit(
        changed_rows
            .saturating_mul(TRANSLATED_PATH_BYTES)
            .min(whole.saturating_add(TRANSLATED_PATH_BYTES)),
    )?;
    let mut translated = Box::new(snap.clone());
    for (position, perm) in by_position.into_iter().enumerate() {
        for (i, key) in changed(perm).enumerate() {
            if i.is_multiple_of(1024) {
                check()?;
            }
            let q = perm.to_quad(key);
            if q[..position].iter().any(|x| x.tag() == Tag::Delta) {
                continue;
            }
            let remapped = q.map(|id| ids.get(&id).copied().unwrap_or(id));
            if !translated.delta.remove_inserted(&q) || !translated.delta.insert_quad(&remapped) {
                return Err(Error::Corrupt("duplicate quad extending vocabulary".into()));
            }
        }
    }
    Ok(Ok(Some(Extension {
        keys,
        placements,
        translated,
    })))
}

pub(super) use six::compact as compact_six;

pub(super) fn can_update_patterns(snap: &Snapshot, opts: &crate::builder::BuildOptions) -> bool {
    let g = &snap.generation;
    !opts.patterns
        || g.patterns.file.is_some()
        || (g.meta.patterns.is_some()
            && g.patterns.missing.as_deref() != Some(crate::patterns::DISABLED_FOR_BUILD))
}

fn rebuild_reifiers(
    dir: &Path,
    vocabulary: &Vocab,
    interrupt: &crate::builder::InterruptFn,
    limit: Option<u64>,
    admit: &mut dyn FnMut(u64) -> Result<()>,
    open_pos: impl FnOnce() -> Result<PermIndex>,
) -> Result<crate::reifiers::ReifierInfo> {
    let Some(id) = vocabulary.find_id(crate::reifiers::RDF_REIFIES_KEY) else {
        return Ok(crate::reifiers::ReifierInfo::empty());
    };
    let pos = open_pos()?;
    crate::reifiers::build_within(dir, vocabulary, &pos, id, limit, &|| interrupt(), admit)
}

fn rewrite_patterns(
    snap: &Snapshot,
    dir: &Path,
    enabled: bool,
    interrupt: &crate::builder::InterruptFn,
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<crate::patterns::PatternInfo> {
    if enabled {
        crate::patterns::rewrite(snap, dir, &|| interrupt(), admit)
    } else {
        Ok(crate::patterns::PatternInfo::skipped(
            crate::patterns::DISABLED_FOR_BUILD,
        ))
    }
}

/// Reserve the incremental statistics share, both hub tallies, the private
/// block cache and seven simultaneous writers before constructing a plan.
/// Under a binding budget leave vocabulary extensions and reifier sorting to
/// the individually metered full merge. A partitioned generation is not
/// estimated here, since [`six::compact`] charges its phases as it runs them.
pub(super) fn fits(snap: &Snapshot, opts: &crate::builder::BuildOptions) -> bool {
    let Some(limit) = opts.memory_budget else {
        return true;
    };
    let g = &snap.generation;
    if g.meta.directory.is_some() {
        return true;
    }
    if g.vocab.find_id(crate::reifiers::RDF_REIFIES_KEY).is_some()
        || [Perm::Spo, Perm::Pso, Perm::Osp, Perm::Gspo]
            .iter()
            .any(|p| {
                snap.delta.ins[p.index()]
                    .range(
                        [Id::delta(0).0, 0, 0, 0]
                            ..=[Id::delta(id::PAYLOAD_MASK).0, u64::MAX, u64::MAX, u64::MAX],
                    )
                    .next()
                    .is_some()
            })
    {
        return false;
    }
    // Include planner segments, pattern tables and their growth even if
    // every row is a different subject and every touched signature changes.
    let rows = g.meta.quads.saturating_add(snap.delta.inserts() as u64);
    let fixed = STATS_CACHE_BYTES + 2 * HUB_BYTES as u64 + (7 * 8 + 16) * (1 << 20);
    fixed
        .saturating_add(limit / 5)
        .saturating_add(rows.saturating_mul(1024))
        <= limit
}

/// The plan of a partial compaction of `snap`, or why there can be none.
#[cfg(test)]
pub(crate) fn plan(snap: &Snapshot) -> std::result::Result<PartialPlan, String> {
    plan_checked(snap, &|| Ok(())).unwrap()
}

pub(super) fn plan_checked(
    snap: &Snapshot,
    check: &dyn Fn() -> Result<()>,
) -> Result<std::result::Result<PartialPlan, String>> {
    let g = &snap.generation;
    if g.dir.is_none() {
        return Ok(Err("the generation has no index files".into()));
    }
    if g.meta.directory.is_some() {
        return Ok(Err("partitioned generations require full compaction".into()));
    }
    let extension = match new_terms(snap, check, &mut |_| Ok(()))? {
        Ok(extension) => extension,
        Err(reason) => return Ok(Err(reason)),
    };
    let mut plan = PartialPlan {
        extension,
        delta_quads: (snap.delta.inserts() + snap.delta.deletes()) as u64,
        ..Default::default()
    };
    let snap = plan
        .extension
        .as_ref()
        .map_or(snap, |tail| &*tail.translated);
    for p in Perm::ALL {
        check()?;
        let idx = g.perm(p);
        let segs = plan_perm(
            idx,
            &snap.delta.ins[p.index()],
            &snap.delta.del[p.index()],
            check,
        )?;
        let mut rows = 0;
        plan.column_bytes += column_end(idx.blocks.last());
        for (i, s) in segs.iter().enumerate() {
            if i.is_multiple_of(4096) {
                check()?;
            }
            match *s {
                Seg::Copy { lo, hi } => {
                    plan.blocks_after += (hi - lo) as u64;
                    let last = &idx.blocks[hi - 1];
                    rows += last.row_start + u64::from(last.rows) - idx.blocks[lo].row_start;
                }
                Seg::Run { lo, hi, rows: n } => {
                    plan.rewritten += (hi - lo) as u64;
                    if hi > lo {
                        plan.rewritten_bytes +=
                            column_end(Some(&idx.blocks[hi - 1])) - idx.blocks[lo].offset;
                    }
                    plan.blocks_after += n.div_ceil(BLOCK_ROWS as u64);
                    rows += n;
                }
            }
        }
        plan.blocks += idx.blocks.len() as u64;
        plan.blocks_full += rows.div_ceil(BLOCK_ROWS as u64);
        if p == Perm::Spo {
            plan.quads = rows;
        }
        plan.perms.push(segs);
    }
    Ok(Ok(plan))
}

fn column_end(block: Option<&BlockMeta>) -> u64 {
    block.map_or(0, |b| {
        b.offset + b.col_len.iter().copied().map(u64::from).sum::<u64>()
    })
}

/// Walk both ordered delta runs together. Skip untouched ranges with a
/// binary search and retain one descriptor per range, even on a huge base.
fn plan_perm(
    idx: &PermIndex,
    ins: &KeySet,
    del: &KeySet,
    check: &dyn Fn() -> Result<()>,
) -> Result<Vec<Seg>> {
    let blocks = &idx.blocks;
    if blocks.is_empty() {
        return Ok(match ins.len() {
            0 => Vec::new(),
            n => vec![Seg::Run {
                lo: 0,
                hi: 0,
                rows: n as u64,
            }],
        });
    }
    // The delta trees already maintain exact subtree cardinalities on
    // every insert, removal and rollback. Two rank differences give the
    // counts per touched block without walking all keys in a dense run.
    use std::ops::Bound::{Excluded, Unbounded};
    let mut segs = Vec::new();
    let mut next = 0;
    let mut lower = Unbounded;
    while next < blocks.len() {
        check()?;
        let first = [ins, del]
            .into_iter()
            .filter_map(|set| set.range((lower, Unbounded)).next())
            .min();
        let Some(first) = first else { break };
        let b = next + blocks[next..blocks.len() - 1].partition_point(|m| m.last < *first);
        if next < b {
            segs.push(Seg::Copy { lo: next, hi: b });
        }
        next = b + 1;
        let upper = if next == blocks.len() {
            Unbounded
        } else {
            std::ops::Bound::Included(blocks[b].last)
        };
        let count = |set: &KeySet| set.count_range((lower, upper)) as u64;
        let rows = (u64::from(blocks[b].rows) + count(ins))
            .checked_sub(count(del))
            .ok_or_else(|| Error::Corrupt("negative rows in partial compaction".into()))?;
        lower = Excluded(blocks[b].last);
        if let Some(Seg::Run {
            hi, rows: total, ..
        }) = segs.last_mut()
        {
            *hi = next;
            *total += rows;
        } else {
            segs.push(Seg::Run {
                lo: b,
                hi: next,
                rows,
            });
        }
    }
    if next < blocks.len() {
        segs.push(Seg::Copy {
            lo: next,
            hi: blocks.len(),
        });
    }
    Ok(segs)
}

/// Splits a run of `rows` rows into the fewest blocks of at most [`BLOCK_ROWS`] rows,
/// of sizes that differ by one at most.
struct Cuts {
    base: u64,
    extra: u64,
    block: u64,
    filled: u64,
}

impl Cuts {
    fn new(rows: u64) -> Cuts {
        let k = rows.div_ceil(BLOCK_ROWS as u64).max(1);
        Cuts {
            base: rows / k,
            extra: rows % k,
            block: 0,
            filled: 0,
        }
    }

    /// One more row: whether it ends a block.
    fn row(&mut self) -> bool {
        self.filled += 1;
        let size = self.base + u64::from(self.block < self.extra);
        if self.filled == size {
            self.block += 1;
            self.filled = 0;
            true
        } else {
            false
        }
    }
}

/// Write permutation `idx.perm` of the new generation in `dir` by `segs`, with the delta
/// keys `ins` and `del` of that permutation. Returns its rows.
fn rewrite(
    dir: &Path,
    idx: &PermIndex,
    segs: &[Seg],
    ins: &KeySet,
    del: &KeySet,
    interrupt: &crate::builder::InterruptFn,
) -> Result<u64> {
    let mut w = PermWriter::create(dir, idx.perm)?;
    let mut ins = ins.iter().peekable();
    let mut del = del.iter().peekable();
    let nb = idx.blocks.len();
    let mut decoded = 0usize;
    for seg in segs {
        match *seg {
            Seg::Copy { lo, hi } => {
                for b in lo..hi {
                    if b.is_multiple_of(16) {
                        interrupt()?;
                    }
                    w.push_block(idx, b)?;
                }
            }
            Seg::Run { lo, hi, rows } => {
                if hi == lo + 1 && (1..=BLOCK_ROWS as u64).contains(&rows) && idx.patchable(lo, 0) {
                    w.patch_block(idx, lo, rows as usize, &mut ins, &mut del, &**interrupt)?;
                    continue;
                }
                let mut cuts = Cuts::new(rows);
                let mut written = 0u64;
                let mut emit = |w: &mut PermWriter, k: Key| -> Result<()> {
                    if written.is_multiple_of(4096) {
                        interrupt()?;
                    }
                    w.push(k)?;
                    written += 1;
                    if cuts.row() {
                        w.end_block()?;
                    }
                    Ok(())
                };
                if nb == 0 {
                    for k in ins.by_ref() {
                        emit(&mut w, *k)?;
                    }
                }
                for b in lo..hi {
                    decoded += 1;
                    if decoded.is_multiple_of(16) {
                        interrupt()?;
                    }
                    let last = (b + 1 < nb).then(|| idx.blocks[b].last);
                    let mine = |k: &&Key| last.is_none_or(|l| **k <= l);
                    let block = idx.decode_block(b)?;
                    for i in 0..block.len() {
                        // A run of deletions never reaches the emitter's poll.
                        if i.is_multiple_of(4096) {
                            interrupt()?;
                        }
                        let k = block.key(i);
                        while let Some(n) = ins.next_if(|n| mine(n) && **n < k) {
                            emit(&mut w, *n)?;
                        }
                        if del.next_if(|d| **d == k).is_none() {
                            emit(&mut w, k)?;
                        }
                    }
                    while let Some(n) = ins.next_if(mine) {
                        emit(&mut w, *n)?;
                    }
                    if let Some(d) = del.peek().filter(|d| mine(d)) {
                        return Err(Error::Corrupt(format!(
                            "{}: deleted key {d:?} is not in block {b}",
                            idx.perm.name()
                        )));
                    }
                }
                if written != rows {
                    return Err(Error::Corrupt(format!(
                        "{}: blocks {lo}..{hi} gave {written} rows, {rows} expected",
                        idx.perm.name()
                    )));
                }
                w.end_block()?;
            }
        }
    }
    if ins.peek().is_some() || del.peek().is_some() {
        return Err(Error::Corrupt(format!(
            "{}: delta keys past the last block",
            idx.perm.name()
        )));
    }
    w.finish(dir, idx.perm)
}

/// Write the generation of `snap` (base and delta) to `dir` by `plan`: the vocabulary
/// shared, the permutations rewritten where the delta touches them, the statistics
/// updated.
pub(crate) fn write(
    snap: &Snapshot,
    plan: &PartialPlan,
    dir: &Path,
    next_bnode: u64,
    prefixes: BTreeMap<String, String>,
    bopts: &crate::builder::BuildOptions,
    interrupt: &crate::builder::InterruptFn,
) -> Result<IndexMeta> {
    let g = &snap.generation;
    // a branch's linked generation reads its upstream's files
    let from = match g.linked() {
        Some(l) => l.base_dir().to_path_buf(),
        None => g
            .dir
            .clone()
            .ok_or_else(|| Error::invalid("the generation has no index files"))?,
    };
    std::fs::create_dir_all(dir)?;
    let extended;
    let (snap, vocabulary) = if let Some(tail) = &plan.extension {
        g.vocab.extend_iris(dir, &tail.keys, interrupt)?;
        extended = Vocab::open_codec(dir, g.vocab.is_fsst())?;
        (&*tail.translated, &extended)
    } else {
        share_vocabulary(&from, dir, interrupt)?;
        (snap, &*g.vocab)
    };
    interrupt()?;
    // the permutations and the statistics, which read only the old generation
    let t0 = std::time::Instant::now();
    let (rows, stats) = rayon::join(
        || -> Result<Vec<u64>> {
            let r = Perm::ALL
                .par_iter()
                .zip(&plan.perms)
                .map(|(&p, segs)| {
                    rewrite(
                        dir,
                        g.perm(p),
                        segs,
                        &snap.delta.ins[p.index()],
                        &snap.delta.del[p.index()],
                        interrupt,
                    )
                })
                .collect();
            tracing::debug!(target: "sparkles::store::partial", "partial compaction: blocks written in {:?}", t0.elapsed());
            r
        },
        || {
            rayon::join(
                || {
                    let r = incremental_pool_for(bopts)
                        .and_then(|pool| update_stats(snap, vocabulary, &pool, StatsScratch::FULL));
                    tracing::debug!(
                        target: "sparkles::store::partial",
                        "partial compaction: statistics updated in {:?}",
                        t0.elapsed()
                    );
                    r
                },
                || {
                    let r = rewrite_patterns(snap, dir, bopts.patterns, interrupt, &mut |_| Ok(()));
                    tracing::debug!(
                        target: "sparkles::store::partial",
                        "partial compaction: predicate patterns written in {:?}",
                        t0.elapsed()
                    );
                    r
                },
            )
        },
    );
    let (stats, patterns) = stats;
    let (rows, stats, patterns) = (rows?, stats?, patterns?);
    let quads = rows[Perm::Spo.index()];
    for (perm, &n) in Perm::ALL.into_iter().zip(&rows) {
        crate::builder::check_permutation_rows(perm, n, quads)?;
    }
    interrupt()?;
    if stats.value.quads != quads {
        return Err(Error::Corrupt(format!(
            "the statistics count {} quads, the permutations {quads}",
            stats.value.quads
        )));
    }
    let reifiers = rebuild_reifiers(dir, vocabulary, interrupt, None, &mut |_| Ok(()), || {
        PermIndex::open(dir, Perm::Pos)
    })?;
    let features = if plan.extension.is_some() {
        g.vocab_codec().features()
    } else {
        g.meta.features.clone()
    };
    let meta = IndexMeta::generation(
        quads,
        vocabulary.len(),
        next_bnode.max(g.meta.next_bnode),
        prefixes,
        features,
        patterns,
        reifiers,
    );
    stats.write(dir)?;
    meta.sync_flat_compaction(dir, || Ok(()))?;
    Ok(meta)
}

/// Inserted and deleted delta keys per distinct prefix of `len` columns.
fn groups<'a>(
    ins: &'a KeySet,
    del: &'a KeySet,
    len: usize,
) -> impl Iterator<Item = (Key, (u64, u64))> + 'a {
    prefix_groups(ins.iter(), del.iter(), len)
}

// Both delta trees are sorted. Keep only the current prefix and its counts,
// even when every edge of a high-degree node changed.
fn prefix_groups<'a>(
    ins: impl Iterator<Item = &'a Key>,
    del: impl Iterator<Item = &'a Key>,
    len: usize,
) -> impl Iterator<Item = (Key, (u64, u64))> {
    let mut ins = ins.peekable();
    let mut del = del.peekable();
    std::iter::from_fn(move || {
        let first = ins.peek().into_iter().chain(del.peek()).min()?;
        let key = pad(&first[..len], 0);
        let same = |k: &&Key| k[..len] == key[..len];
        let (mut added, mut removed) = (0, 0);
        while ins.next_if(same).is_some() {
            added += 1;
        }
        while del.next_if(same).is_some() {
            removed += 1;
        }
        Some((key, (added, removed)))
    })
}

/// The arrays and their credit cross the join together. Drop the arrays first.
struct ChargedStats {
    value: Stats,
    credit: MemoryLease,
}

impl ChargedStats {
    fn copy_from(old: &Stats, pool: &ParentHandle) -> Result<Self> {
        let mut credit = pool.reserve(0).expect("zero-byte reservation");
        old.verify_sets()?;
        let nodes = old
            .correlations
            .get()
            .map_or(0, |c| c.node_sets.copy_bytes());
        credit.try_admit(old.heap_bytes() + old.charsets.copy_bytes() + nodes)?;
        Ok(Self {
            value: old.clone(),
            credit,
        })
    }

    fn write(mut self, path: &Path) -> Result<()> {
        self.credit
            .try_admit(crate::builder::binary::BUFFER as u64)?;
        self.value.write_files(path)
    }
}

// The original prefix is sorted by id. Changes also arrive in id order, so
// only the last appended id can recur. Grow the result directly, keeping the
// old allocation charged until the replacement has been admitted.
fn count_entry<'a, T>(
    rows: &'a mut Vec<T>,
    original: usize,
    new: T,
    id: impl Fn(&T) -> u64,
    credit: &mut MemoryLease,
) -> Result<&'a mut T> {
    let key = id(&new);
    let i = if rows.last().is_some_and(|row| id(row) == key) {
        rows.len() - 1
    } else if let Ok(i) = rows[..original].binary_search_by_key(&key, id) {
        i
    } else {
        let mut bytes = (rows.capacity() * size_of::<T>()) as u64;
        admit_vec_grow(rows, &mut bytes, credit, 1)?;
        rows.push(new);
        rows.len() - 1
    };
    Ok(&mut rows[i])
}

/// The statistics of `snap`'s base merged with its delta, as a full build would count
/// them. The characteristic sets beyond [`MAX_CHARSETS`] are the exception: a full build
/// keeps the most common sets among those it sees, and this keeps the most common among
/// the old ones and those the delta makes.
fn update_stats(
    snap: &Snapshot,
    vocabulary: &Vocab,
    pool: &ParentHandle,
    scratch: StatsScratch,
) -> Result<ChargedStats> {
    let g = &snap.generation;
    let old = &g.stats;
    let mut result = ChargedStats::copy_from(old, pool)?;
    let ChargedStats { value: st, credit } = &mut result;
    // probes come in key order: a small cache of its own decodes each block once, and
    // keeps the old generation's blocks out of the store's cache
    let cache = BlockCache::new(scratch.cache);
    let d = &snap.delta;
    let set = |p: Perm| (&d.ins[p.index()], &d.del[p.index()]);
    st.quads = old.quads + d.inserts() as u64 - d.deletes() as u64;
    // how many distinct prefixes appear and disappear: each changed one's old count
    // and its new
    let distinct = |p: Perm,
                    len: usize,
                    only: Option<u64>,
                    visit: &mut dyn FnMut(Key, i64) -> Result<()>|
     -> Result<i64> {
        let (i, x) = set(p);
        let mut change = 0;
        for (k, (n_ins, n_del)) in groups(i, x, len) {
            if only.is_some_and(|id| k[0] != id) {
                continue;
            }
            let before = g.perm(p).count(&cache, &k[..len])?;
            let after = (before + n_ins).saturating_sub(n_del);
            let by = i64::from(after > 0) - i64::from(before > 0);
            if by != 0 {
                change += by;
                visit(k, by)?;
            }
        }
        Ok(change)
    };
    let add = |n: u64, by: i64| n.saturating_add_signed(by);
    st.distinct_subjects = add(
        old.distinct_subjects,
        distinct(Perm::Spo, 1, None, &mut |_, _| Ok(()))?,
    );
    st.distinct_objects = add(
        old.distinct_objects,
        distinct(Perm::Osp, 1, None, &mut |_, _| Ok(()))?,
    );
    // predicates: quads, distinct subjects and objects
    let preds = &mut st.predicates;
    let original = preds.len();
    let (i, x) = set(Perm::Pso);
    for (k, (n_ins, n_del)) in groups(i, x, 1) {
        let e = count_entry(
            preds,
            original,
            PredicateStat {
                p: k[0],
                ..Default::default()
            },
            |p| p.p,
            credit,
        )?;
        e.count = (e.count + n_ins).saturating_sub(n_del);
    }
    if preds.len() != original {
        preds.sort_unstable_by_key(|p| p.p);
    }
    preds.retain(|p| p.count > 0);
    st.distinct_predicates = preds.len() as u64;
    distinct(Perm::Pso, 2, None, &mut |k, by| {
        if let Ok(i) = preds.binary_search_by_key(&k[0], |p| p.p) {
            preds[i].distinct_subjects = add(preds[i].distinct_subjects, by);
        }
        Ok(())
    })?;
    distinct(Perm::Pos, 2, None, &mut |k, by| {
        if let Ok(i) = preds.binary_search_by_key(&k[0], |p| p.p) {
            preds[i].distinct_objects = add(preds[i].distinct_objects, by);
        }
        Ok(())
    })?;
    // graphs
    let graphs = &mut st.graphs;
    let original = graphs.len();
    let (i, x) = set(Perm::Gspo);
    for (k, (n_ins, n_del)) in groups(i, x, 1) {
        let e = count_entry(graphs, original, (k[0], 0), |g| g.0, credit)?;
        e.1 = (e.1 + n_ins).saturating_sub(n_del);
    }
    if graphs.len() != original {
        graphs.sort_unstable_by_key(|g| g.0);
    }
    graphs.retain(|&(_, n)| n > 0);
    // classes: distinct instances by rdf:type
    let rdf_type = vocabulary
        .find_id(&id::iri_key(oxrdf::vocab::rdf::TYPE.as_str()))
        .map(|id| id.0);
    if let Some(t) = rdf_type {
        let classes = &mut st.classes;
        let original = classes.len();
        classes.sort_unstable_by_key(|c| c.0);
        distinct(Perm::Pos, 3, Some(t), &mut |k, by| {
            let e = count_entry(classes, original, (k[1], 0), |c| c.0, credit)?;
            e.1 = add(e.1, by);
            Ok(())
        })?;
        classes.retain(|&(_, n)| n > 0);
        classes.sort_unstable_by_key(|&(id, n)| (std::cmp::Reverse(n), id));
    }
    update_charsets(snap, &cache, rdf_type, st, pool, credit, scratch.hub)?;
    Ok(result)
}

/// How a partial compaction places a holder whose set is not kept. While the remainder
/// is empty, a new set joins the kept ones, as a full build would count it. Once the
/// remainder holds anything, the kept sets stay as they are until the next full build,
/// and the holder joins the remainder. A holder is then kept exactly when its set is, so
/// taking out its old set is exact either way.
struct Placing {
    sets: FxHashMap<Box<[u64]>, (u64, Vec<u64>)>,
    rest: Option<RestTally>,
    frozen: bool,
    /// subjects outside the kept sets, for statistics without a remainder
    others: u64,
    credit: sparkles_budget::MemoryLease,
    items: usize,
    peak_sets: usize,
}

impl Placing {
    fn new(
        sets: Vec<CharSet>,
        rest: Option<&Rest>,
        others: u64,
        pool: &sparkles_budget::ParentHandle,
    ) -> Result<Placing> {
        let items = sets.iter().map(|c| c.preds.len()).sum();
        let mut place = Placing {
            frozen: rest.is_some_and(|r| r.n > 0),
            sets: Default::default(),
            rest: None,
            others,
            credit: pool.reserve(0).expect("zero-byte reservation"),
            items,
            peak_sets: sets.len(),
        };
        place.admit(rest.map_or(0, |r| r.items.len()))?;
        place.sets = sets
            .into_iter()
            .map(|c| (c.preds.into_boxed_slice(), (c.subjects, c.triples)))
            .collect();
        place.rest = rest.map(RestTally::of);
        Ok(place)
    }

    // Include growth overlap in both maps, the final vectors and the two
    // arrays per signature. A removed set frees its payload but the table
    // retains its buckets, even when the last holder disappears.
    fn admit(&mut self, extra_rest: usize) -> Result<()> {
        let rest = self
            .rest
            .as_ref()
            .map_or(0, |r| r.items.len())
            .saturating_add(extra_rest);
        let need = self
            .peak_sets
            .saturating_mul(256)
            .saturating_add(self.items.saturating_mul(16))
            .saturating_add(rest.saturating_mul(128)) as u64;
        if need > self.credit.bytes() {
            self.credit.try_admit(need - self.credit.bytes())?;
        }
        Ok(())
    }

    fn remove(&mut self, items: &[u64], counts: &[u64]) {
        if items.is_empty() {
            return;
        }
        match self.sets.get_mut(items) {
            Some((n, t)) => {
                *n -= 1;
                for (x, c) in t.iter_mut().zip(counts) {
                    *x = x.saturating_sub(*c);
                }
                if *n == 0 {
                    self.sets.remove(items);
                    self.items -= items.len();
                }
            }
            None => match &mut self.rest {
                Some(r) => r.add(1, items, counts, -1),
                None => self.others = self.others.saturating_sub(1),
            },
        }
    }

    fn add(&mut self, items: &[u64], counts: &[u64]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        match self.sets.get_mut(items) {
            Some((n, t)) => {
                *n += 1;
                for (x, c) in t.iter_mut().zip(counts) {
                    *x += c;
                }
            }
            None if self.frozen => {
                self.admit(items.len())?;
                if let Some(r) = &mut self.rest {
                    r.add(1, items, counts, 1);
                }
            }
            None => {
                self.items += items.len();
                self.peak_sets = self.peak_sets.max(self.sets.len() + 1);
                self.admit(0)?;
                self.sets
                    .insert(items.to_vec().into_boxed_slice(), (1, counts.to_vec()));
            }
        }
        Ok(())
    }

    /// The kept sets, the remainder (when there is one) and the holders outside the kept
    /// sets.
    fn finish(
        mut self,
        cap: usize,
        retained: &mut MemoryLease,
    ) -> Result<(Vec<CharSet>, Option<Rest>, u64)> {
        if self.rest.is_some() && self.sets.len() > cap {
            let evicted = self.sets.len() - cap;
            let widest = self.sets.keys().map(|set| set.len()).max().unwrap_or(0);
            self.admit(self.items.min(evicted.saturating_mul(widest)))?;
        }
        // Transfer the grant without a release/reacquire gap. Subject
        // arrays remain live while the node remainder is still growing.
        retained
            .try_merge(&mut self.credit)
            .expect("same statistics pool");
        Ok(match self.rest {
            Some(mut r) => {
                let kept = correlations::keep_top(self.sets, cap, &mut r);
                let r = r.finish();
                let n = r.n;
                (kept, Some(r), n)
            }
            None => {
                let mut v: Vec<CharSet> = self
                    .sets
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
                let others = self.others + v.iter().skip(cap).map(|c| c.subjects).sum::<u64>();
                v.truncate(cap);
                (v, None, others)
            }
        })
    }
}

/// Two live tallies and one scratch signature. The charge per distinct item
/// covers vector doubling, overlap during growth and the separate class list.
/// Repeated edges of a hub require no additional space.
const HUB_BYTES: usize = 64 << 20;
fn admit_width(width: usize, hub: usize) -> Result<()> {
    let requested = width.saturating_mul(256);
    if requested > hub {
        return Err(Error::BudgetExceeded(crate::Budget {
            kind: crate::BudgetKind::Memory,
            limit: hub as u64,
            requested: requested as u64,
        }));
    }
    Ok(())
}

/// Read adjacent short predicate groups together. A long group switches
/// to a prefix count and resumes at its successor, independent of fan-in.
fn incoming(
    snap: &Snapshot,
    cache: &BlockCache,
    x: u64,
    old: &mut NodeTally,
    new: &mut NodeTally,
    hub: usize,
) -> Result<()> {
    let admit = |width: usize| admit_width(width, hub);
    let ops = snap.generation.perm(Perm::Ops);
    let d = &snap.delta;
    let mut delta = prefix_groups(
        Delta::range(&d.ins[Perm::Ops.index()], &[x]),
        Delta::range(&d.del[Perm::Ops.index()], &[x]),
        2,
    )
    .peekable();
    let mut record = |q: u64, before: u64| -> Result<()> {
        while let Some((k, (added, removed))) = delta.next_if(|(k, _)| k[1] < q) {
            if added > removed {
                new.inn(k[1], added - removed, admit)?;
            }
        }
        let (ins, del) = delta.next_if(|(k, _)| k[1] == q).map_or((0, 0), |(_, n)| n);
        let after = (before + ins).saturating_sub(del);
        if before != 0 {
            old.inn(q, before, admit)?;
        }
        if after != 0 {
            new.inn(q, after, admit)?;
        }
        Ok(())
    };
    let mut p = 0;
    loop {
        let mut group = None;
        let mut count = 0;
        const SKIP: u64 = 256;
        ops.for_each_key_range_cols(
            cache,
            &[x, p, 0, 0],
            &[x, u64::MAX, u64::MAX, u64::MAX],
            0b0011,
            |b, s, e| {
                for &q in &b.cols[1][s..e] {
                    if group != Some(q) {
                        if let Some(prev) = group {
                            record(prev, count)?;
                        }
                        group = Some(q);
                        count = 0;
                    }
                    count += 1;
                    if count == SKIP {
                        return Ok(false);
                    }
                }
                Ok(true)
            },
        )?;
        let Some(q) = group else { break };
        if count < SKIP {
            record(q, count)?;
            if q == u64::MAX {
                return Ok(());
            }
            break;
        }
        record(q, ops.count(cache, &[x, q])?)?;
        let Some(next) = q.checked_add(1) else {
            return Ok(());
        };
        p = next;
    }
    record(u64::MAX, 0)
}

fn update_charsets(
    snap: &Snapshot,
    cache: &BlockCache,
    rdf_type: Option<u64>,
    st: &mut Stats,
    pool: &ParentHandle,
    retained: &mut MemoryLease,
    hub: usize,
) -> Result<()> {
    let admit = |width: usize| admit_width(width, hub);
    let d = &snap.delta;
    if d.is_empty() {
        return Ok(());
    }
    let touched = |p: Perm| groups(&d.ins[p.index()], &d.del[p.index()], 1).map(|(k, _)| k[0]);
    let mut subjects = touched(Perm::Spo).peekable();
    let mut objects = touched(Perm::Ops).peekable();
    let mut subject_sets = Placing::new(
        std::mem::take(&mut st.charsets).into_vec(),
        st.correlations.get().map(|c| &c.subject_rest),
        st.charset_others,
        pool,
    )?;
    let mut node_sets = st
        .correlations
        .get_mut()
        .map(|c| {
            Placing::new(
                std::mem::take(&mut c.node_sets).into_vec(),
                Some(&c.node_rest),
                c.node_rest.n,
                pool,
            )
        })
        .transpose()?;
    let (mut old, mut new) = (NodeTally::default(), NodeTally::default());
    let (mut items, mut counts) = (Vec::new(), Vec::new());
    // Merge the two ordered lists of touched ids. A node appearing in both
    // directions, including a self-loop, has its outgoing rows scanned once.
    loop {
        let subject = subjects.peek().copied();
        let object = node_sets.as_ref().and_then(|_| objects.peek().copied());
        let Some(x) = subject.into_iter().chain(object).min() else {
            break;
        };
        if subject == Some(x) {
            subjects.next();
        }
        if object == Some(x) {
            objects.next();
        }
        old.clear();
        new.clear();
        let mut add = Delta::range(&d.ins[Perm::Spo.index()], &[x]).peekable();
        let mut gone = Delta::range(&d.del[Perm::Spo.index()], &[x]).peekable();
        snap.generation
            .perm(Perm::Spo)
            .for_each_range(cache, &[x], |b, lo, hi| {
                for i in lo..hi {
                    let k = b.key(i);
                    old.out(k[1], k[2], rdf_type, admit)?;
                    while let Some(n) = add.next_if(|n| **n < k) {
                        new.out(n[1], n[2], rdf_type, admit)?;
                    }
                    if gone.next_if(|g| **g == k).is_none() {
                        new.out(k[1], k[2], rdf_type, admit)?;
                    }
                }
                Ok(())
            })?;
        for k in add {
            new.out(k[1], k[2], rdf_type, admit)?;
        }
        let mut replace = |place: &mut Placing, before: &NodeTally, after: &NodeTally| {
            before.signature(&mut items, &mut counts);
            place.remove(&items, &counts);
            after.signature(&mut items, &mut counts);
            place.add(&items, &counts)
        };
        if subject == Some(x) {
            replace(&mut subject_sets, &old, &new)?;
        }
        if let Some(place) = &mut node_sets {
            incoming(snap, cache, x, &mut old, &mut new, hub)?;
            replace(place, &old, &new)?;
        }
    }
    let (kept, rest, others) = subject_sets.finish(MAX_CHARSETS, retained)?;
    st.charsets = kept.into();
    st.charset_others = others;
    if let (Some(c), Some(r), Some(place)) = (st.correlations.get_mut(), rest, node_sets) {
        // Set indices and maxima can both change, even for an untouched link.
        c.links = None;
        c.subject_rest = r;
        let (kept, rest, _) = place.finish(correlations::MAX_NODE_SETS, retained)?;
        c.node_sets = kept.into();
        if let Some(r) = rest {
            c.node_rest = r;
        }
    }
    Ok(())
}

fn share_vocabulary(
    from: &Path,
    dir: &Path,
    interrupt: &crate::builder::InterruptFn,
) -> Result<()> {
    // Only these immutable, generation-local files are identical in their
    // entirety. Each directory owns its own name, so dropping either generation
    // leaves the other readable. Never link the mutable delta vocabulary or WAL.
    let mut reflink = true;
    for f in [
        "vocab.dat",
        "vocab.off",
        "vocab.idx",
        crate::vocab::numeric::FILE,
        crate::vocab::fsst::FILE,
    ] {
        interrupt()?;
        let src = from.join(f);
        let meta = match src.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        // A relative symlink need not resolve in the new generation.
        let mode = if meta.is_file() {
            CloneMode::Link
        } else {
            CloneMode::Auto
        };
        super::clone::share_file(&src, &dir.join(f), meta.len(), mode, &mut reflink, None)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incoming_merges_short_and_skipped_predicates_with_delta_only_groups() {
        let db = Store::in_memory(StoreOptions::default());
        let mut data =
            String::from("<urn:s> <urn:0> <urn:other> .\n<urn:s> <urn:z> <urn:other> .\n");
        for (p, n) in [("a", 2), ("b", 256), ("c", 300), ("d", 1)] {
            for i in 0..n {
                data.push_str(&format!("<urn:s{i}> <urn:{p}> <urn:o> .\n"));
            }
        }
        db.load_base(&[Source::from_bytes(
            data.into_bytes(),
            crate::io::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
        crate::sparql::update::update(
            &db,
            "DELETE DATA { <urn:s0> <urn:b> <urn:o> . <urn:s0> <urn:d> <urn:o> } ;
            INSERT DATA { <urn:s> <urn:0> <urn:o> . <urn:s> <urn:z> <urn:o> }",
            &Default::default(),
        )
        .unwrap();
        let snap = db.snapshot();
        let mut old = NodeTally::default();
        let mut new = NodeTally::default();
        incoming(
            &snap,
            &BlockCache::new(1 << 20),
            snap.lookup_iri("urn:o").unwrap().0,
            &mut old,
            &mut new,
            HUB_BYTES,
        )
        .unwrap();
        let (mut items, mut counts) = (Vec::new(), Vec::new());
        old.signature(&mut items, &mut counts);
        assert_eq!(counts, [2, 256, 300, 1]);
        new.signature(&mut items, &mut counts);
        assert_eq!(counts, [1, 2, 255, 300, 1]);
    }

    fn plan(rewritten: u64, blocks: u64, after: u64, quads: u64, delta: u64) -> PartialPlan {
        PartialPlan {
            rewritten,
            blocks,
            blocks_after: after,
            blocks_full: quads.div_ceil(BLOCK_ROWS as u64) * 7,
            quads,
            delta_quads: delta,
            ..Default::default()
        }
    }

    // Leave exactly `bytes` free in the real collector pool.
    fn tight_pool(bytes: u64) -> (ParentHandle, MemoryLease) {
        let pool = incremental_pool_for(&crate::builder::BuildOptions::default()).unwrap();
        let Err(sparkles_budget::ParentRefused::Limit { limit, .. }) = pool.reserve(u64::MAX)
        else {
            panic!("expected a finite shared grant")
        };
        let other = pool.reserve(limit - bytes).unwrap();
        (pool, other)
    }

    #[test]
    fn incremental_copy_and_growth_are_admitted_before_allocation() {
        let base = Stats {
            predicates: vec![PredicateStat {
                p: 1,
                ..Default::default()
            }],
            graphs: vec![(2, 1)],
            classes: vec![(3, 1)],
            charsets: vec![CharSet {
                preds: vec![1],
                subjects: 1,
                triples: vec![1],
            }]
            .into(),
            ..Default::default()
        };
        let bytes = base.heap_bytes();
        let (pool, _other) = tight_pool(bytes);
        let last_byte = pool.reserve(1).unwrap();
        assert!(matches!(
            ChargedStats::copy_from(&base, &pool),
            Err(Error::BudgetExceeded(_))
        ));
        drop(last_byte);
        let mut result = ChargedStats::copy_from(&base, &pool).unwrap();
        let rows = &mut result.value.graphs;
        let before = rows.capacity();
        assert!(matches!(
            count_entry(rows, 1, (4, 0), |g| g.0, &mut result.credit),
            Err(Error::BudgetExceeded(_))
        ));
        assert_eq!(rows.capacity(), before);
        assert_eq!(*rows, base.graphs);
        drop(result);
        assert!(pool.reserve(bytes).is_ok());
    }

    #[test]
    fn finished_sets_retain_credit_until_consumed() {
        let (pool, _other) = tight_pool(272);
        let mut place = Placing::new(Vec::new(), None, 0, &pool).unwrap();
        place.add(&[1], &[1]).unwrap();
        let mut result = ChargedStats::copy_from(&Stats::default(), &pool).unwrap();
        let (kept, _, _) = place.finish(1, &mut result.credit).unwrap();
        result.value.charsets = kept.into();
        assert!(pool.reserve(1).is_err());
        drop(result);
        assert!(pool.reserve(1).is_ok());
    }

    #[test]
    fn incremental_maps_share_one_grant_and_release_it_after_refusal() {
        let pool = incremental_pool_for(&crate::builder::BuildOptions::default()).unwrap();
        let mut a = Placing::new(Vec::new(), None, 0, &pool).unwrap();
        let mut b = Placing::new(Vec::new(), None, 0, &pool).unwrap();
        let Err(Error::BudgetExceeded(budget)) = a.credit.try_admit(u64::MAX) else {
            panic!("expected a finite shared grant")
        };
        a.credit.try_admit(budget.limit).unwrap();
        assert!(matches!(b.add(&[1], &[1]), Err(Error::BudgetExceeded(_))));
        assert!(b.sets.is_empty());
        drop((a, b));
        assert!(pool.reserve(budget.limit).is_ok());
    }

    #[test]
    fn degree_scratch_is_bounded_by_items_including_type_classes() {
        let mut tally = NodeTally::default();
        let p = Id::new(crate::id::Tag::Vocab, 1).0;
        let mut widths = Vec::new();
        for i in 0..1_000_000 {
            tally
                .out(p, i, None, |width| {
                    widths.push(width);
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(widths, [1]);
        let t = Id::new(crate::id::Tag::Vocab, 2).0;
        let mut admit = |width| {
            widths.push(width);
            admit_width(width, HUB_BYTES)
        };
        tally
            .out(t, Id::new(crate::id::Tag::Vocab, 3).0, Some(t), &mut admit)
            .unwrap();
        tally.inn(t, 1_000_000, &mut admit).unwrap();
        assert_eq!(widths, [1, 2, 3, 4]);
        assert!(admit_width(HUB_BYTES / 256, HUB_BYTES).is_ok());
        assert!(matches!(
            admit_width(HUB_BYTES / 256 + 1, HUB_BYTES),
            Err(Error::BudgetExceeded(_))
        ));
    }

    #[test]
    fn the_automatic_choice_weighs_blocks_and_delta_against_quads() {
        // 10.5M quads, 2254 blocks: a small delta, then one in every block
        assert_eq!(
            plan(100, 2254, 2254, 10_500_000, 1_000).auto_refusal(),
            None
        );
        assert_eq!(
            plan(2254, 2254, 2254, 10_500_000, 100_000).auto_refusal(),
            None
        );
        // a delta as large as the base: the statistics cost more than a rebuild
        let why = plan(70, 70, 70, 300_000, 300_000).auto_refusal().unwrap();
        assert!(why.contains("estimated to be quicker"), "{why}");
        // too many short blocks
        let why = plan(10, 2254, 3000, 10_500_000, 1_000)
            .auto_refusal()
            .unwrap();
        assert!(why.contains("blocks where a full build writes"), "{why}");
    }

    #[test]
    fn runs_split_into_even_blocks() {
        let n = BLOCK_ROWS as u64 * 2 + 3;
        let mut c = Cuts::new(n);
        let ends: Vec<u64> = (1..=n).filter(|_| c.row()).collect();
        // three blocks, the first one row longer (n is 1 more than a multiple of 3)
        let base = n / 3;
        assert_eq!(n % 3, 1);
        assert_eq!(ends, vec![base + 1, 2 * base + 1, n]);
    }
}
