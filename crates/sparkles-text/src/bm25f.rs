//! BM25F (field-weighted BM25) queries, weights, and streaming scorers for Tantivy.
//!
//! Both single-term ([`Bm25fTermQuery`]) and phrase ([`Bm25fPhraseQuery`]) queries combine
//! length-normalized, field-weighted term frequencies into a single pseudo-frequency
//! before applying `k1` saturation and a single document-level IDF:
//!
//! ```text
//! pseudo_tf(q, d) = sum_{f in F} (w_f * tf_{q,d,f}) / ((1 - b_f) + b_f * dl_{d,f} / avgdl_f)
//! score(q, d)     = IDF(q) * (k1 + 1) / (1 + k1 / pseudo_tf)
//! ```
//!
//! * **Live exact distinct-entity DF:** Multi-field IDF uses the exact number of live
//!   distinct documents matching in at least one searched field, checking each segment's
//!   `alive_bitset` whenever a segment has deletes while keeping O(1) frequency shortcuts
//!   for delete-free segments.
//! * **Unified mixed-analyzer phrases:** [`Bm25fPhraseQuery`] accepts both single-token
//!   and multi-token per-field specs (e.g. when one field's analyzer drops a stop word in
//!   `"the quick"`), combining all field contributions under a single `k1` saturation.
//! * **Per-segment prefix bounds:** Multi-token phrase-prefix queries (`"quick bro"*`)
//!   expand up to 50 completions per segment independently (matching Tantivy's per-segment
//!   bound), while single-token quoted prefixes (`"bro"*` or analyzer-collapsed `"the bro"*`)
//!   preserve full prefix coverage via a min-heap k-way postings union.
//! * **Numerical stability:** All intermediates use `f64` and `(k1 + 1) / (1 + k1 / pseudo_tf)`.

use crate::Analyzer;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use tantivy::fastfield::AliveBitSet;
use tantivy::fieldnorm::FieldNormReader;
use tantivy::index::SegmentId;
use tantivy::postings::{BlockSegmentPostings, Postings, SegmentPostings};
use tantivy::query::{
    Bm25StatisticsProvider, EmptyScorer, EnableScoring, Explanation, Query, Scorer, Weight,
};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::{DocId, DocSet, Opstamp, Score, Searcher, SegmentReader, TERMINATED, Term};

/// Maximum prefix term expansions per segment per field in a [`Bm25fPhraseQuery`] prefix
/// slot, matching Tantivy's `PhrasePrefixQuery` per-segment bound.
const MAX_PREFIX_EXPANSIONS_PER_SEGMENT: usize = 50;

/// Tantivy's bitpacked postings block size (128 documents per block).
const POSTINGS_BLOCK_SIZE: usize = 128;

/// Maximum cached union-DF entries across per-segment maps before eviction.
const MAX_UNION_DF_ENTRIES: usize = 16_384;

/// Maximum total cached block-max entries across all segments (~4 MiB).
const MAX_BLOCK_MAX_BLOCKS: usize = 262_144;

/// Maximum tracked terms waiting to be promoted into `block_max`.
const MAX_BLOCK_MAX_SEEN: usize = 16_384;

// -------------------------------------------------- directed FP upper-bound math --

/// Advances a non-negative finite `f64` upward by `ulps` representable values (clamping to
/// `+inf` on overflow), guaranteeing strict enclosure of IEEE-754 rounding error.
#[inline]
pub(crate) fn bump_f64_up(x: f64, ulps: u64) -> f64 {
    if !x.is_finite() || x < 0.0 {
        return f64::INFINITY;
    }
    let bits = if x == 0.0 { 0u64 } else { x.to_bits() };
    let bumped = bits.saturating_add(ulps);
    let max_finite = f64::MAX.to_bits();
    if bumped > max_finite {
        f64::INFINITY
    } else {
        f64::from_bits(bumped)
    }
}

/// Computes an upper bound on `a + b` for non-negative `f64` values that strictly encloses
/// the exact real sum `a +_R b`.
#[inline]
pub(crate) fn add_f64_up(a: f64, b: f64) -> f64 {
    if a == 0.0 {
        return b;
    }
    if b == 0.0 {
        return a;
    }
    let s = a + b;
    if s.is_finite() {
        bump_f64_up(s, 1)
    } else {
        f64::INFINITY
    }
}

/// Advances a non-negative finite `f32` upward by `ulps` representable values (clamping to
/// `+inf` on overflow).
#[inline]
pub(crate) fn bump_f32_up(x: f32, ulps: u32) -> f32 {
    if !x.is_finite() || x < 0.0 {
        return f32::INFINITY;
    }
    let bits = if x == 0.0 { 0u32 } else { x.to_bits() };
    let bumped = bits.saturating_add(ulps);
    let max_finite = f32::MAX.to_bits();
    if bumped > max_finite {
        f32::INFINITY
    } else {
        f32::from_bits(bumped)
    }
}

/// Computes an upper bound on `a + b` for non-negative `f32` values that strictly encloses
/// the exact real sum `a +_R b`.
#[inline]
pub(crate) fn add_f32_up(a: f32, b: f32) -> f32 {
    if a == 0.0 {
        return b;
    }
    if b == 0.0 {
        return a;
    }
    let s = a + b;
    if s.is_finite() {
        bump_f32_up(s, 1)
    } else {
        f32::INFINITY
    }
}

// --------------------------------------------------- exact-signature stats cache --

/// Immutable live generation identity of one Tantivy segment.
type SegmentLiveKey = (SegmentId, Option<Opstamp>, u32, u32);

/// Canonical searcher live generation (sorted by `SegmentId`).
type SearcherGenKey = Vec<SegmentLiveKey>;

/// Canonical exact-signature union DF key: sorted, deduplicated
/// `(field_id, field_analyzer, serialized_term_bytes)`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct UnionDfKey {
    terms: Vec<(u32, Option<Analyzer>, Vec<u8>)>,
}

impl UnionDfKey {
    fn from_terms(terms: &[&Term], field_analyzers: &[(Field, Option<Analyzer>)]) -> Self {
        let mut entries: Vec<(u32, Option<Analyzer>, Vec<u8>)> = terms
            .iter()
            .map(|t| {
                let field = t.field();
                let analyzer = field_analyzers
                    .iter()
                    .find(|(f, _)| *f == field)
                    .and_then(|(_, a)| *a);
                (
                    field.field_id(),
                    analyzer,
                    t.serialized_value_bytes().to_vec(),
                )
            })
            .collect();
        entries.sort_unstable();
        entries.dedup();
        Self { terms: entries }
    }
}

/// Key for per-segment immutable block-max summaries.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct BlockMaxKey {
    segment_id: SegmentId,
    field_id: u32,
    term_bytes: Vec<u8>,
    b_bits: u32,
    avgdl_bits: u64,
    weight_bits: u32,
}

/// Exact upper-bound summary for one 128-doc (or tail VInt) postings block.
#[derive(Clone, Copy, Debug)]
struct BlockMaxEntry {
    last_doc: DocId,
    max_contrib: f64,
}

/// Cached per-block normalized-TF upper bounds for one `(segment, field, term)`.
#[derive(Clone, Debug)]
struct TermBlockMax {
    blocks: Vec<BlockMaxEntry>,
    global_max_contrib: f64,
}

/// Snapshot of cache hit/miss and Block-Max WAND pruning counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bm25fCacheStats {
    pub union_df_searcher_hits: u64,
    pub union_df_segment_hits: u64,
    pub union_df_misses: u64,
    pub block_max_hits: u64,
    pub block_max_builds: u64,
    pub pruned_blocks: u64,
}

#[derive(Default, Debug)]
struct Bm25fStatsCacheState {
    searcher_gen: SearcherGenKey,
    collection_counts: FxHashMap<(u32, Vec<u8>), (u64, u64)>,
    searcher_union_df: FxHashMap<UnionDfKey, u64>,
    segment_union_df: FxHashMap<SegmentLiveKey, FxHashMap<UnionDfKey, u64>>,
    segment_union_df_entries: usize,
    block_max: FxHashMap<BlockMaxKey, Arc<TermBlockMax>>,
    block_max_total_blocks: usize,
    block_max_seen: FxHashSet<BlockMaxKey>,
}

/// Generation-scoped, exact-signature cache for BM25F live union document frequencies and
/// per-segment Block-Max upper bounds.
///
/// Entries are strictly keyed by live segment generation `(SegmentId, delete_opstamp,
/// num_docs, max_doc)` and exact `(Field, Option<Analyzer>, term_bytes)` signatures so
/// different field subsets, analyzers, deletions, and segment merges never alias.
#[derive(Default, Debug)]
pub struct Bm25fStatsCache {
    state: Mutex<Bm25fStatsCacheState>,
    union_df_searcher_hits: AtomicU64,
    union_df_segment_hits: AtomicU64,
    union_df_misses: AtomicU64,
    block_max_hits: AtomicU64,
    block_max_builds: AtomicU64,
    pruned_blocks: AtomicU64,
}

impl Bm25fStatsCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stats(&self) -> Bm25fCacheStats {
        Bm25fCacheStats {
            union_df_searcher_hits: self.union_df_searcher_hits.load(AtomicOrdering::Relaxed),
            union_df_segment_hits: self.union_df_segment_hits.load(AtomicOrdering::Relaxed),
            union_df_misses: self.union_df_misses.load(AtomicOrdering::Relaxed),
            block_max_hits: self.block_max_hits.load(AtomicOrdering::Relaxed),
            block_max_builds: self.block_max_builds.load(AtomicOrdering::Relaxed),
            pruned_blocks: self.pruned_blocks.load(AtomicOrdering::Relaxed),
        }
    }

    fn record_pruned_block(&self) {
        self.pruned_blocks.fetch_add(1, AtomicOrdering::Relaxed);
    }

    fn sync_generation(state: &mut Bm25fStatsCacheState, current_gen: &SearcherGenKey) {
        if &state.searcher_gen == current_gen {
            return;
        }
        state.searcher_gen = current_gen.clone();
        state.collection_counts.clear();
        state.searcher_union_df.clear();

        let live_keys: FxHashSet<SegmentLiveKey> = current_gen.iter().copied().collect();
        let live_seg_ids: FxHashSet<SegmentId> =
            current_gen.iter().map(|(id, _, _, _)| *id).collect();

        state
            .segment_union_df
            .retain(|seg_key, _| live_keys.contains(seg_key));
        state.segment_union_df_entries = state.segment_union_df.values().map(FxHashMap::len).sum();

        state
            .block_max
            .retain(|k, _| live_seg_ids.contains(&k.segment_id));
        state.block_max_total_blocks = state.block_max.values().map(|v| v.blocks.len()).sum();

        state
            .block_max_seen
            .retain(|k| live_seg_ids.contains(&k.segment_id));
    }

    fn get_block_max(&self, key: &BlockMaxKey) -> Option<Arc<TermBlockMax>> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let found = state.block_max.get(key).cloned();
        if found.is_some() {
            self.block_max_hits.fetch_add(1, AtomicOrdering::Relaxed);
        }
        found
    }

    /// Marks `key` as seen once; returns `true` if it was already seen before (caller may
    /// promote it into `block_max` on this second access).
    fn note_block_max_access(&self, key: &BlockMaxKey) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.block_max_seen.contains(key) {
            return true;
        }
        if state.block_max_seen.len() >= MAX_BLOCK_MAX_SEEN {
            state.block_max_seen.clear();
        }
        state.block_max_seen.insert(key.clone());
        false
    }

    fn insert_block_max(&self, key: BlockMaxKey, summary: Arc<TermBlockMax>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let blocks_len = summary.blocks.len();
        if blocks_len > MAX_BLOCK_MAX_BLOCKS {
            return;
        }
        if state.block_max.contains_key(&key) {
            return;
        }
        if state.block_max_total_blocks.saturating_add(blocks_len) > MAX_BLOCK_MAX_BLOCKS {
            state.block_max.clear();
            state.block_max_total_blocks = 0;
        }
        state.block_max_total_blocks += blocks_len;
        state.block_max_seen.remove(&key);
        state.block_max.insert(key, summary);
        self.block_max_builds.fetch_add(1, AtomicOrdering::Relaxed);
    }
}

/// Only segments whose alive set is fully determined by `(segment_id, delete_opstamp)` are
/// cacheable (protects against synthetic custom alive bitsets with `delete_opstamp == None`).
#[inline]
fn segment_is_cacheable(seg: &SegmentReader) -> bool {
    seg.alive_bitset().is_none() || seg.delete_opstamp().is_some()
}

#[inline]
fn segment_live_key(seg: &SegmentReader) -> SegmentLiveKey {
    (
        seg.segment_id(),
        seg.delete_opstamp(),
        seg.num_docs(),
        seg.max_doc(),
    )
}

fn searcher_live_gen(searcher: &Searcher) -> Option<SearcherGenKey> {
    let readers = searcher.segment_readers();
    let mut live_gen = Vec::with_capacity(readers.len());
    for seg in readers {
        if !segment_is_cacheable(seg) {
            return None;
        }
        live_gen.push(segment_live_key(seg));
    }
    live_gen.sort_unstable();
    Some(live_gen)
}

/// Per-field specification inside a [`Bm25fTermQuery`].
#[derive(Clone, Debug)]
pub struct Bm25fFieldSpec {
    /// Tantivy schema field to read postings and field norms from.
    pub field: Field,
    /// Analyzed term(s) for this query word in `field` (typically one term; multiple when
    /// an analyzer splits a word such as CJK bigrams).
    pub terms: Vec<Term>,
    /// Field boost weight `w_f` (finite and `> 0.0`).
    pub weight: f32,
    /// Field length normalization parameter `b_f` in `0.0..=1.0`.
    pub b: f32,
}

/// A BM25F query for a single logical query term across one or more fields.
#[derive(Clone, Debug)]
pub struct Bm25fTermQuery {
    fields: Vec<Bm25fFieldSpec>,
    k1: f32,
    /// Optional marker term whose live document frequency gives the entity collection size
    /// `N` (e.g. `_doc_kind = "entity"`). When `None`, `searcher.num_docs()` is used.
    doc_count_term: Option<Term>,
    /// Query-level boost folded from `Ast::Boost` (default `1.0`).
    query_boost: f32,
    /// Exact `(Field, Option<Analyzer>)` signature for cache keying.
    field_analyzers: Vec<(Field, Option<Analyzer>)>,
    /// Optional generation-scoped cache shared across queries on an `EntityIndex`.
    cache: Option<Arc<Bm25fStatsCache>>,
}

impl Bm25fTermQuery {
    /// Creates a new BM25F term query over `fields` with saturation parameter `k1`.
    pub fn new(fields: Vec<Bm25fFieldSpec>, k1: f32, doc_count_term: Option<Term>) -> Self {
        Self {
            fields,
            k1: k1.max(0.0),
            doc_count_term,
            query_boost: 1.0,
            field_analyzers: Vec::new(),
            cache: None,
        }
    }

    pub(crate) fn with_stats_context(
        mut self,
        cache: Option<Arc<Bm25fStatsCache>>,
        field_analyzers: Vec<(Field, Option<Analyzer>)>,
    ) -> Self {
        self.cache = cache;
        self.field_analyzers = field_analyzers;
        self
    }

    pub(crate) fn multiply_boost(&mut self, factor: f32) {
        self.query_boost *= factor;
    }

    /// Returns the configured per-field specifications.
    pub fn fields(&self) -> &[Bm25fFieldSpec] {
        &self.fields
    }

    /// Returns the BM25F saturation parameter `k1`.
    pub fn k1(&self) -> f32 {
        self.k1
    }
}

/// Computes Lucene/Tantivy non-negative BM25 IDF in `f64`.
#[inline]
pub(crate) fn bm25_idf(doc_freq: u64, total_docs: u64) -> f64 {
    if total_docs == 0 {
        return 0.0;
    }
    let df = doc_freq.min(total_docs) as f64;
    let n = total_docs as f64;
    (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
}

/// Computes the 256-entry `f64` lookup table mapping `fieldnorm_id` to
/// `w_f / ((1 - b_f) + b_f * dl / avgdl_f)`.
fn build_norm_lut(weight: f32, b: f32, avgdl: f64) -> Arc<[f64; 256]> {
    let w = f64::from(weight);
    let b = f64::from(b);
    let avg = if avgdl > 0.0 { avgdl } else { 1.0 };
    let mut lut = [0.0f64; 256];
    for (id, slot) in lut.iter_mut().enumerate() {
        let dl = f64::from(FieldNormReader::id_to_fieldnorm(id as u8));
        let denom = (1.0 - b) + b * (dl / avg);
        *slot = if denom > 0.0 { w / denom } else { w };
    }
    Arc::new(lut)
}

/// Numerically stable BM25F final score computation in `f64` that never produces `NaN` or
/// `Infinity` for finite non-negative parameters.
#[inline]
fn bm25f_score(idf: f64, boost: f64, k1: f64, pseudo_tf: f64) -> Score {
    if pseudo_tf <= 0.0 || pseudo_tf.is_nan() || idf <= 0.0 || boost <= 0.0 {
        return 0.0;
    }
    let tf_sat = if k1 == 0.0 {
        1.0
    } else if pseudo_tf.is_infinite() {
        k1 + 1.0
    } else {
        (k1 + 1.0) / (1.0 + k1 / pseudo_tf)
    };
    let raw = idf * boost * tf_sat;
    if raw.is_nan() || raw <= 0.0 {
        0.0
    } else if raw >= f64::from(f32::MAX) {
        f32::MAX
    } else {
        raw as Score
    }
}

/// Returns `(live_total_docs, physical_total_docs)` for the entity collection.
///
/// Uses O(1) per-segment shortcuts when a segment has no deletes or when every document in
/// the segment carries `doc_count_term`, falling back to a `Basic` postings scan with
/// `alive_bitset` only for mixed segments with outstanding deletes.
fn collection_doc_counts(
    searcher: &Searcher,
    stats: &dyn Bm25StatisticsProvider,
    doc_count_term: Option<&Term>,
    cache: Option<&Bm25fStatsCache>,
) -> tantivy::Result<(u64, u64)> {
    let Some(marker) = doc_count_term else {
        let live = searcher.num_docs();
        let physical = stats.total_num_docs()?;
        return Ok((live, physical));
    };

    let cache_gen = cache.and_then(|_| searcher_live_gen(searcher));
    let marker_key = cache_gen.as_ref().map(|_| {
        (
            marker.field().field_id(),
            marker.serialized_value_bytes().to_vec(),
        )
    });
    if let (Some(cache), Some(live_gen), Some(mkey)) =
        (cache, cache_gen.as_ref(), marker_key.as_ref())
    {
        let mut state = cache.state.lock().unwrap_or_else(|e| e.into_inner());
        Bm25fStatsCache::sync_generation(&mut state, live_gen);
        if let Some(&counts) = state.collection_counts.get(mkey) {
            return Ok(counts);
        }
    }

    let mut live = 0u64;
    let mut physical = 0u64;
    for seg in searcher.segment_readers() {
        let inv = seg.inverted_index(marker.field())?;
        let df = inv.doc_freq(marker)?;
        physical = physical.saturating_add(u64::from(df));
        if df == 0 {
            continue;
        }
        let Some(alive) = seg.alive_bitset() else {
            live = live.saturating_add(u64::from(df));
            continue;
        };
        if df == seg.max_doc() {
            // Every physical doc in this segment carries the entity marker.
            live = live.saturating_add(u64::from(seg.num_docs()));
            continue;
        }
        if let Some(mut p) = inv.read_postings(marker, IndexRecordOption::Basic)? {
            let mut d = p.doc();
            while d != TERMINATED {
                if alive.is_alive(d) {
                    live = live.saturating_add(1);
                }
                d = p.advance();
            }
        }
    }

    if let (Some(cache), Some(live_gen), Some(mkey)) = (cache, cache_gen.as_ref(), marker_key) {
        let mut state = cache.state.lock().unwrap_or_else(|e| e.into_inner());
        Bm25fStatsCache::sync_generation(&mut state, live_gen);
        state.collection_counts.insert(mkey, (live, physical));
    }

    Ok((live, physical))
}

/// Counts live distinct documents containing at least one of `terms` within a single
/// segment, using an O(1) frequency shortcut for delete-free single-term segments.
/// Min-heap k-way union over an arbitrary number of `SegmentPostings` cursors.
///
/// Only advances cursors positioned at the current minimum `DocId` (or below a `seek`
/// target), giving `O(total_postings * log(active_cursors))` work instead of `O(docs * cursors)`.
struct PostingsUnion {
    postings: Vec<SegmentPostings>,
    heap: BinaryHeap<Reverse<(DocId, usize)>>,
    doc: DocId,
    /// Cursor indices currently positioned at `self.doc`.
    at_doc: Vec<usize>,
    size_hint: u32,
}

impl PostingsUnion {
    fn new(postings: Vec<SegmentPostings>) -> Option<Self> {
        let mut size_hint = 0u32;
        let mut entries = Vec::with_capacity(postings.len());
        for (idx, p) in postings.iter().enumerate() {
            let d = p.doc();
            if d != TERMINATED {
                size_hint = size_hint.max(p.size_hint());
                entries.push(Reverse((d, idx)));
            }
        }
        if entries.is_empty() {
            return None;
        }
        let mut union = Self {
            postings,
            heap: BinaryHeap::from(entries),
            doc: TERMINATED,
            at_doc: Vec::new(),
            size_hint,
        };
        union.pull_min();
        (union.doc != TERMINATED).then_some(union)
    }

    fn pull_min(&mut self) {
        self.at_doc.clear();
        let Some(Reverse((min_doc, first_idx))) = self.heap.pop() else {
            self.doc = TERMINATED;
            return;
        };
        self.doc = min_doc;
        self.at_doc.push(first_idx);
        while let Some(&Reverse((d, _))) = self.heap.peek() {
            if d != min_doc {
                break;
            }
            let Reverse((_, idx)) = self.heap.pop().unwrap();
            self.at_doc.push(idx);
        }
    }

    #[inline]
    fn doc(&self) -> DocId {
        self.doc
    }

    #[inline]
    fn term_freq(&self) -> u32 {
        self.at_doc
            .iter()
            .map(|&idx| self.postings[idx].term_freq())
            .sum()
    }

    #[inline]
    fn size_hint(&self) -> u32 {
        self.size_hint
    }

    fn advance(&mut self) -> DocId {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        for &idx in &self.at_doc {
            let next = self.postings[idx].advance();
            if next != TERMINATED {
                self.heap.push(Reverse((next, idx)));
            }
        }
        self.pull_min();
        self.doc
    }

    fn seek(&mut self, target: DocId) -> DocId {
        if target <= self.doc || self.doc == TERMINATED {
            return self.doc;
        }
        for &idx in &self.at_doc {
            let next = self.postings[idx].seek(target);
            if next != TERMINATED {
                self.heap.push(Reverse((next, idx)));
            }
        }
        self.at_doc.clear();
        while let Some(&Reverse((d, _))) = self.heap.peek() {
            if d >= target {
                break;
            }
            let Reverse((_, idx)) = self.heap.pop().unwrap();
            let next = self.postings[idx].seek(target);
            if next != TERMINATED {
                self.heap.push(Reverse((next, idx)));
            }
        }
        self.pull_min();
        self.doc
    }
}

fn segment_live_union_df(seg: &SegmentReader, terms: &[&Term]) -> tantivy::Result<u64> {
    if terms.is_empty() {
        return Ok(0);
    }
    let alive = seg.alive_bitset();
    let mut active: Vec<(u32, &Term)> = Vec::with_capacity(terms.len());
    for &term in terms {
        if active.iter().any(|(_, prev)| {
            prev.field() == term.field()
                && prev.serialized_value_bytes() == term.serialized_value_bytes()
        }) {
            continue;
        }
        let df = seg.inverted_index(term.field())?.doc_freq(term)?;
        if df > 0 {
            active.push((df, term));
        }
    }
    if active.is_empty() {
        return Ok(0);
    }
    if alive.is_none() && active.len() == 1 {
        return Ok(u64::from(active[0].0));
    }

    if active.len() == 1 {
        // Single active term on a segment with deletes: scan directly without a heap.
        let term = active[0].1;
        let Some(mut p) = seg
            .inverted_index(term.field())?
            .read_postings(term, IndexRecordOption::Basic)?
        else {
            return Ok(0);
        };
        let mut count = 0u64;
        let mut d = p.doc();
        while d != TERMINATED {
            if alive.is_none_or(|a| a.is_alive(d)) {
                count = count.saturating_add(1);
            }
            d = p.advance();
        }
        return Ok(count);
    }

    if alive.is_none() {
        // Sort ascending by df so the largest list is last; when smaller lists are much
        // smaller than the largest list, inclusion-exclusion `|S U L| = |S| + |L| - |S ∩ L|`
        // skips decoding almost all blocks of `L` via `seek`.
        active.sort_unstable_by_key(|&(df, _)| df);
        let max_df = u64::from(active[active.len() - 1].0);
        let small_sum: u64 = active[..active.len() - 1]
            .iter()
            .map(|&(df, _)| u64::from(df))
            .sum();
        if small_sum.saturating_mul(4) < max_df {
            let big_term = active[active.len() - 1].1;
            let Some(mut big) = seg
                .inverted_index(big_term.field())?
                .read_postings(big_term, IndexRecordOption::Basic)?
            else {
                return Ok(0);
            };
            let mut small_union = 0u64;
            let mut inter = 0u64;
            if active.len() == 2 {
                let small_term = active[0].1;
                if let Some(mut small) = seg
                    .inverted_index(small_term.field())?
                    .read_postings(small_term, IndexRecordOption::Basic)?
                {
                    let mut d = small.doc();
                    while d != TERMINATED {
                        small_union = small_union.saturating_add(1);
                        if big.doc() < d {
                            big.seek(d);
                        }
                        if big.doc() == d {
                            inter = inter.saturating_add(1);
                        }
                        d = small.advance();
                    }
                }
            } else {
                let mut postings = Vec::with_capacity(active.len() - 1);
                for &(_, term) in &active[..active.len() - 1] {
                    if let Some(p) = seg
                        .inverted_index(term.field())?
                        .read_postings(term, IndexRecordOption::Basic)?
                        && p.doc() != TERMINATED
                    {
                        postings.push(p);
                    }
                }
                if let Some(mut union) = PostingsUnion::new(postings) {
                    let mut d = union.doc();
                    while d != TERMINATED {
                        small_union = small_union.saturating_add(1);
                        if big.doc() < d {
                            big.seek(d);
                        }
                        if big.doc() == d {
                            inter = inter.saturating_add(1);
                        }
                        d = union.advance();
                    }
                }
            }
            return Ok(small_union.saturating_add(max_df).saturating_sub(inter));
        }
    }

    if active.len() == 2 {
        // Direct two-pointer merge without heap overhead.
        let p0 = seg
            .inverted_index(active[0].1.field())?
            .read_postings(active[0].1, IndexRecordOption::Basic)?;
        let p1 = seg
            .inverted_index(active[1].1.field())?
            .read_postings(active[1].1, IndexRecordOption::Basic)?;
        match (p0, p1) {
            (Some(mut a), Some(mut b)) => {
                let mut count = 0u64;
                let mut da = a.doc();
                let mut db = b.doc();
                while da != TERMINATED || db != TERMINATED {
                    let cur = match da.cmp(&db) {
                        Ordering::Less => {
                            let c = da;
                            da = a.advance();
                            c
                        }
                        Ordering::Greater => {
                            let c = db;
                            db = b.advance();
                            c
                        }
                        Ordering::Equal => {
                            let c = da;
                            da = a.advance();
                            db = b.advance();
                            c
                        }
                    };
                    if alive.is_none_or(|al| al.is_alive(cur)) {
                        count = count.saturating_add(1);
                    }
                }
                return Ok(count);
            }
            (Some(mut p), None) | (None, Some(mut p)) => {
                let mut count = 0u64;
                let mut d = p.doc();
                while d != TERMINATED {
                    if alive.is_none_or(|al| al.is_alive(d)) {
                        count = count.saturating_add(1);
                    }
                    d = p.advance();
                }
                return Ok(count);
            }
            (None, None) => return Ok(0),
        }
    }

    let mut postings: Vec<SegmentPostings> = Vec::with_capacity(active.len());
    for &(_, term) in &active {
        let inv = seg.inverted_index(term.field())?;
        if let Some(p) = inv.read_postings(term, IndexRecordOption::Basic)?
            && p.doc() != TERMINATED
        {
            postings.push(p);
        }
    }
    let Some(mut union) = PostingsUnion::new(postings) else {
        return Ok(0);
    };

    let mut count = 0u64;
    let mut cur = union.doc();
    while cur != TERMINATED {
        if alive.is_none_or(|a| a.is_alive(cur)) {
            count = count.saturating_add(1);
        }
        cur = union.advance();
    }
    Ok(count)
}

/// Computes the exact number of live distinct documents containing at least one of `terms`
/// across all segments of `searcher`, consulting `cache` only when the searcher's live
/// generation and exact `(Field, Option<Analyzer>, term_bytes)` signature match.
fn exact_live_union_doc_freq(
    searcher: &Searcher,
    terms: &[&Term],
    live_total_docs: u64,
    field_analyzers: &[(Field, Option<Analyzer>)],
    cache: Option<&Bm25fStatsCache>,
) -> tantivy::Result<u64> {
    if terms.is_empty() || live_total_docs == 0 {
        return Ok(0);
    }

    // Fast path when caching is active and all segments have cacheable live generations.
    if let Some(cache) = cache
        && let Some(live_gen) = searcher_live_gen(searcher)
    {
        let key = UnionDfKey::from_terms(terms, field_analyzers);
        {
            let mut state = cache.state.lock().unwrap_or_else(|e| e.into_inner());
            Bm25fStatsCache::sync_generation(&mut state, &live_gen);
            if let Some(&cached) = state.searcher_union_df.get(&key) {
                cache
                    .union_df_searcher_hits
                    .fetch_add(1, AtomicOrdering::Relaxed);
                return Ok(cached.min(live_total_docs));
            }
        }

        let mut total = 0u64;
        for seg in searcher.segment_readers() {
            let seg_key = segment_live_key(seg);
            // Check per-segment cache so unchanged segments avoid re-scanning after
            // incremental commits or deletes in other segments.
            let seg_cached = {
                let state = cache.state.lock().unwrap_or_else(|e| e.into_inner());
                state
                    .segment_union_df
                    .get(&seg_key)
                    .and_then(|m| m.get(&key))
                    .copied()
            };
            let seg_df = if let Some(df) = seg_cached {
                cache
                    .union_df_segment_hits
                    .fetch_add(1, AtomicOrdering::Relaxed);
                df
            } else {
                cache.union_df_misses.fetch_add(1, AtomicOrdering::Relaxed);
                let df = segment_live_union_df(seg, terms)?;
                let mut state = cache.state.lock().unwrap_or_else(|e| e.into_inner());
                Bm25fStatsCache::sync_generation(&mut state, &live_gen);
                if state.segment_union_df_entries >= MAX_UNION_DF_ENTRIES {
                    state.segment_union_df.clear();
                    state.segment_union_df_entries = 0;
                }
                let entry = state.segment_union_df.entry(seg_key).or_default();
                if entry.insert(key.clone(), df).is_none() {
                    state.segment_union_df_entries += 1;
                }
                df
            };
            total = total.saturating_add(seg_df);
        }

        let total = total.min(live_total_docs);
        let mut state = cache.state.lock().unwrap_or_else(|e| e.into_inner());
        Bm25fStatsCache::sync_generation(&mut state, &live_gen);
        if state.searcher_union_df.len() >= MAX_UNION_DF_ENTRIES {
            state.searcher_union_df.clear();
        }
        state.searcher_union_df.insert(key, total);
        return Ok(total);
    }

    let mut total = 0u64;
    for seg in searcher.segment_readers() {
        total = total.saturating_add(segment_live_union_df(seg, terms)?);
    }
    Ok(total.min(live_total_docs))
}

/// Expands terms starting with `prefix` in `field` within a single segment `seg`.
///
/// Multi-token positional phrase prefixes pass `Some(MAX_PREFIX_EXPANSIONS_PER_SEGMENT)`
/// (50 per segment); one-token quoted prefixes pass `None` to preserve full prefix coverage.
fn expand_segment_prefix_terms(
    seg: &SegmentReader,
    field: Field,
    prefix: &str,
    limit: Option<usize>,
) -> tantivy::Result<Vec<Term>> {
    let inv = seg.inverted_index(field)?;
    let prefix_bytes = prefix.as_bytes();
    let mut stream = inv.terms().range().ge(prefix_bytes).into_stream()?;
    let mut out = Vec::new();
    while stream.advance() {
        let key = stream.key();
        if !key.starts_with(prefix_bytes) {
            break;
        }
        if let Ok(word) = std::str::from_utf8(key) {
            out.push(Term::from_field_text(field, word));
            if let Some(max) = limit
                && out.len() >= max
            {
                break;
            }
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ BM25F term --

#[derive(Clone)]
struct PreparedField {
    field: Field,
    terms: Vec<Term>,
    weight: f32,
    b: f32,
    avgdl: f64,
    norm_lut: Arc<[f64; 256]>,
    max_norm: f64,
}

impl PreparedField {
    fn new(field: Field, terms: Vec<Term>, weight: f32, b: f32, avgdl: f64) -> Self {
        let norm_lut = build_norm_lut(weight, b, avgdl);
        let max_norm = norm_lut.iter().copied().fold(0.0f64, f64::max);
        Self {
            field,
            terms,
            weight,
            b,
            avgdl,
            norm_lut,
            max_norm,
        }
    }
}

#[derive(Clone)]
struct Bm25fScoring {
    idf: f64,
    k1: f64,
    total_docs: u64,
    doc_freq: u64,
}

pub(crate) struct Bm25fTermWeight {
    fields: Vec<PreparedField>,
    scoring: Option<Bm25fScoring>,
    query_boost: f64,
    cache: Option<Arc<Bm25fStatsCache>>,
}

impl Query for Bm25fTermQuery {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        match scoring {
            EnableScoring::Enabled {
                searcher,
                statistics_provider,
            } => Ok(Box::new(
                self.build_typed_weight(searcher, statistics_provider)?,
            )),
            EnableScoring::Disabled { .. } => {
                let fields = self
                    .fields
                    .iter()
                    .filter(|f| !f.terms.is_empty())
                    .map(|f| {
                        let norm_lut = Arc::new([f64::from(f.weight); 256]);
                        PreparedField {
                            field: f.field,
                            terms: f.terms.clone(),
                            weight: f.weight,
                            b: f.b,
                            avgdl: 1.0,
                            norm_lut,
                            max_norm: f64::from(f.weight),
                        }
                    })
                    .collect();
                Ok(Box::new(Bm25fTermWeight {
                    fields,
                    scoring: None,
                    query_boost: f64::from(self.query_boost),
                    cache: self.cache.clone(),
                }))
            }
        }
    }

    fn query_terms<'a>(&'a self, visitor: &mut dyn FnMut(&'a Term, bool)) {
        for spec in &self.fields {
            for term in &spec.terms {
                visitor(term, true);
            }
        }
    }
}

impl Bm25fTermQuery {
    pub(crate) fn build_typed_weight(
        &self,
        searcher: &Searcher,
        stats: &dyn Bm25StatisticsProvider,
    ) -> tantivy::Result<Bm25fTermWeight> {
        let (live_docs, physical_docs) = collection_doc_counts(
            searcher,
            stats,
            self.doc_count_term.as_ref(),
            self.cache.as_deref(),
        )?;
        if live_docs == 0 || physical_docs == 0 {
            return Ok(Bm25fTermWeight {
                fields: Vec::new(),
                scoring: None,
                query_boost: f64::from(self.query_boost),
                cache: self.cache.clone(),
            });
        }

        let phys_f64 = physical_docs as f64;
        let mut prepared = Vec::with_capacity(self.fields.len());

        for spec in &self.fields {
            if spec.terms.is_empty() {
                continue;
            }
            let total_tokens = stats.total_num_tokens(spec.field)?;
            let avgdl = if total_tokens == 0 {
                1.0
            } else {
                total_tokens as f64 / phys_f64
            };
            let mut active_terms = Vec::with_capacity(spec.terms.len());
            for term in &spec.terms {
                if stats.doc_freq(term)? > 0 {
                    active_terms.push(term.clone());
                }
            }
            if !active_terms.is_empty() {
                prepared.push(PreparedField::new(
                    spec.field,
                    active_terms,
                    spec.weight,
                    spec.b,
                    avgdl,
                ));
            }
        }

        if prepared.is_empty() {
            return Ok(Bm25fTermWeight {
                fields: Vec::new(),
                scoring: None,
                query_boost: f64::from(self.query_boost),
                cache: self.cache.clone(),
            });
        }

        let all_terms: Vec<&Term> = prepared.iter().flat_map(|f| f.terms.iter()).collect();
        let doc_freq = exact_live_union_doc_freq(
            searcher,
            &all_terms,
            live_docs,
            &self.field_analyzers,
            self.cache.as_deref(),
        )?;
        if doc_freq == 0 {
            return Ok(Bm25fTermWeight {
                fields: Vec::new(),
                scoring: None,
                query_boost: f64::from(self.query_boost),
                cache: self.cache.clone(),
            });
        }
        let idf = bm25_idf(doc_freq, live_docs);

        Ok(Bm25fTermWeight {
            fields: prepared,
            scoring: Some(Bm25fScoring {
                idf,
                k1: f64::from(self.k1),
                total_docs: live_docs,
                doc_freq,
            }),
            query_boost: f64::from(self.query_boost),
            cache: self.cache.clone(),
        })
    }
}

struct FieldPosting {
    field_idx: usize,
    postings: SegmentPostings,
    fieldnorms: FieldNormReader,
    norm_lut: Arc<[f64; 256]>,
}

struct Bm25fTermScorer {
    postings: Vec<FieldPosting>,
    doc: DocId,
    idf: f64,
    boost: f64,
    k1: f64,
    scoring_enabled: bool,
}

// -------------------------------------------- Block-Max WAND cursor & summaries --

/// Error returned by tie-preserving Block-Max WAND pruning helpers.
pub(crate) enum PruneError<E> {
    Tantivy(tantivy::TantivyError),
    Callback(E),
}

impl<E> From<tantivy::TantivyError> for PruneError<E> {
    fn from(e: tantivy::TantivyError) -> Self {
        Self::Tantivy(e)
    }
}

enum ShallowSeek {
    MovedPastPivot,
    InRange {
        valid_until: DocId,
        max_contrib: f64,
        moved_to_pivot: bool,
    },
}

/// Scans a `BlockSegmentPostings` once to compute exact per-block normalized-TF maxima.
fn build_term_block_max(
    mut bsp: BlockSegmentPostings,
    fieldnorms: &FieldNormReader,
    norm_lut: &[f64; 256],
) -> TermBlockMax {
    let mut blocks = Vec::new();
    let mut global_max_contrib = 0.0f64;
    loop {
        let len = bsp.block_len();
        if len == 0 {
            break;
        }
        let docs = bsp.docs();
        let freqs = bsp.freqs();
        let has_freqs = freqs.len() == docs.len();
        let mut block_max = 0.0f64;
        for (i, &d) in docs.iter().enumerate() {
            let tf = if has_freqs { freqs[i] } else { 1 };
            let fn_id = fieldnorms.fieldnorm_id(d) as usize;
            let contrib = f64::from(tf) * norm_lut[fn_id];
            if contrib > block_max {
                block_max = contrib;
            }
        }
        let last_doc = docs[len - 1];
        if block_max > global_max_contrib {
            global_max_contrib = block_max;
        }
        blocks.push(BlockMaxEntry {
            last_doc,
            max_contrib: block_max,
        });
        if len < POSTINGS_BLOCK_SIZE {
            break;
        }
        bsp.advance();
    }
    TermBlockMax {
        blocks,
        global_max_contrib,
    }
}

/// Block-aware postings cursor for one `(field, term)` inside a segment.
struct Bm25fFieldCursor {
    orig_idx: usize,
    bsp: BlockSegmentPostings,
    idx: usize,
    block_len: usize,
    doc: DocId,
    loaded_block_last_doc: DocId,
    loaded_block_max: Option<f64>,
    fieldnorms: FieldNormReader,
    norm_lut: Arc<[f64; 256]>,
    max_norm: f64,
    cached_blocks: Option<Arc<TermBlockMax>>,
    block_idx: usize,
    global_max_contrib: f64,
    /// Sequential block-max recorder populated for free when an uncached posting walks
    /// every block in order from block 0 to EOF.
    record_key: Option<(Arc<Bm25fStatsCache>, BlockMaxKey)>,
    recorded: Vec<BlockMaxEntry>,
    recorded_max: f64,
    recording_complete: bool,
    recorded_last_block_end: Option<DocId>,
}

impl Bm25fFieldCursor {
    #[allow(clippy::too_many_arguments)]
    fn open(
        orig_idx: usize,
        reader: &SegmentReader,
        pf: &PreparedField,
        term: &Term,
        fieldnorms: FieldNormReader,
        cache: Option<&Arc<Bm25fStatsCache>>,
    ) -> tantivy::Result<Option<Self>> {
        let inv = reader.inverted_index(pf.field)?;
        let Some(term_info) = inv.get_term_info(term)? else {
            return Ok(None);
        };
        if term_info.doc_freq == 0 {
            return Ok(None);
        }
        let bsp =
            inv.read_block_postings_from_terminfo(&term_info, IndexRecordOption::WithFreqs)?;
        let block_len = bsp.block_len();
        if block_len == 0 {
            return Ok(None);
        }
        let doc = bsp.doc(0);
        if doc == TERMINATED {
            return Ok(None);
        }
        let loaded_block_last_doc = bsp.docs()[block_len - 1];

        let mut cached_blocks: Option<Arc<TermBlockMax>> = None;
        let mut record_key: Option<(Arc<Bm25fStatsCache>, BlockMaxKey)> = None;
        if term_info.doc_freq as usize > POSTINGS_BLOCK_SIZE
            && let Some(cache_arc) = cache
        {
            let bm_key = BlockMaxKey {
                segment_id: reader.segment_id(),
                field_id: pf.field.field_id(),
                term_bytes: term.serialized_value_bytes().to_vec(),
                b_bits: pf.b.to_bits(),
                avgdl_bits: pf.avgdl.to_bits(),
                weight_bits: pf.weight.to_bits(),
            };
            if let Some(found) = cache_arc.get_block_max(&bm_key) {
                cached_blocks = Some(found);
            } else if cache_arc.note_block_max_access(&bm_key) {
                // Second access to a multi-block term on this segment: build exact
                // per-block upper bounds once so this and all future queries skip blocks
                // without decompressing them.
                let scan_bsp = inv
                    .read_block_postings_from_terminfo(&term_info, IndexRecordOption::WithFreqs)?;
                let built = Arc::new(build_term_block_max(scan_bsp, &fieldnorms, &pf.norm_lut));
                cache_arc.insert_block_max(bm_key, Arc::clone(&built));
                cached_blocks = Some(built);
            } else {
                record_key = Some((Arc::clone(cache_arc), bm_key));
            }
        }

        let global_max_contrib = cached_blocks
            .as_ref()
            .map_or(f64::INFINITY, |tbm| tbm.global_max_contrib);

        Ok(Some(Self {
            orig_idx,
            bsp,
            idx: 0,
            block_len,
            doc,
            loaded_block_last_doc,
            loaded_block_max: None,
            fieldnorms,
            norm_lut: Arc::clone(&pf.norm_lut),
            max_norm: pf.max_norm,
            cached_blocks,
            block_idx: 0,
            global_max_contrib,
            record_key,
            recorded: Vec::new(),
            recorded_max: 0.0,
            recording_complete: true,
            recorded_last_block_end: None,
        }))
    }

    #[inline]
    fn doc(&self) -> DocId {
        self.doc
    }

    #[inline]
    fn doc_freq(&self) -> u32 {
        self.bsp.doc_freq()
    }

    #[inline]
    fn contrib_at_current(&self) -> f64 {
        let tf = f64::from(self.bsp.freq(self.idx));
        let fn_id = self.fieldnorms.fieldnorm_id(self.doc) as usize;
        tf * self.norm_lut[fn_id]
    }

    fn refresh_loaded_block(&mut self) {
        self.block_len = self.bsp.block_len();
        self.loaded_block_max = None;
        if self.block_len == 0 || self.idx >= self.block_len {
            self.doc = TERMINATED;
            self.loaded_block_last_doc = TERMINATED;
        } else {
            self.doc = self.bsp.doc(self.idx);
            self.loaded_block_last_doc = self.bsp.docs()[self.block_len - 1];
        }
    }

    #[inline]
    fn advance(&mut self) -> DocId {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        if self.idx + 1 < self.block_len {
            self.idx += 1;
            self.doc = self.bsp.doc(self.idx);
            return self.doc;
        }
        if self.block_len == POSTINGS_BLOCK_SIZE {
            self.maybe_record_loaded_block();
            self.bsp.advance();
            self.idx = 0;
            self.refresh_loaded_block();
        } else {
            self.maybe_record_loaded_block();
            self.doc = TERMINATED;
            self.loaded_block_last_doc = TERMINATED;
        }
        self.doc
    }

    #[inline]
    fn seek(&mut self, target: DocId) -> DocId {
        if target <= self.doc || self.doc == TERMINATED {
            return self.doc;
        }
        if target <= self.loaded_block_last_doc {
            // Target lies inside the currently loaded block.
            let docs = self.bsp.docs();
            let rel = match docs[self.idx..].binary_search(&target) {
                Ok(off) | Err(off) => off,
            };
            self.idx += rel;
            if self.idx < self.block_len {
                self.doc = docs[self.idx];
                return self.doc;
            }
        }
        let prev_last = self.loaded_block_last_doc;
        if target > prev_last && self.record_key.is_some() && self.recording_complete {
            // Only preserve sequential recording if this seek advances to the immediately
            // adjacent next block (no skipped blocks).
            if self.block_len == POSTINGS_BLOCK_SIZE && target == prev_last.saturating_add(1) {
                self.maybe_record_loaded_block();
            } else {
                self.recording_complete = false;
            }
        }
        self.idx = self.bsp.seek(target);
        self.refresh_loaded_block();
        self.doc
    }

    /// Cheap L1-only upper bound on the currently loaded block using `max_tf * max_norm`
    /// without reading `fieldnorms`.
    fn loaded_block_cheap_upper(&self) -> f64 {
        let freqs = self.bsp.freqs();
        let max_tf = if freqs.len() == self.block_len {
            freqs.iter().copied().max().unwrap_or(0)
        } else {
            1
        };
        f64::from(max_tf) * self.max_norm
    }

    /// Exact maximum normalized-TF contribution across all docs in the currently loaded block.
    fn loaded_block_exact_max(&mut self) -> f64 {
        if let Some(m) = self.loaded_block_max {
            return m;
        }
        let docs = self.bsp.docs();
        let freqs = self.bsp.freqs();
        let has_freqs = freqs.len() == docs.len();
        let mut block_max = 0.0f64;
        for (i, &d) in docs.iter().enumerate() {
            let tf = if has_freqs { freqs[i] } else { 1 };
            let fn_id = self.fieldnorms.fieldnorm_id(d) as usize;
            let contrib = f64::from(tf) * self.norm_lut[fn_id];
            if contrib > block_max {
                block_max = contrib;
            }
        }
        self.loaded_block_max = Some(block_max);
        block_max
    }

    fn maybe_record_loaded_block(&mut self) {
        if self.record_key.is_none() || !self.recording_complete || self.block_len == 0 {
            return;
        }
        let last_doc = self.loaded_block_last_doc;
        if self.recorded_last_block_end == Some(last_doc) {
            return;
        }
        let max_contrib = self.loaded_block_exact_max();
        if max_contrib > self.recorded_max {
            self.recorded_max = max_contrib;
        }
        self.recorded.push(BlockMaxEntry {
            last_doc,
            max_contrib,
        });
        self.recorded_last_block_end = Some(last_doc);
    }

    fn finish_recording(&mut self) {
        if self.doc != TERMINATED || !self.recording_complete || self.recorded.is_empty() {
            return;
        }
        if let Some((cache, key)) = self.record_key.take() {
            let summary = Arc::new(TermBlockMax {
                blocks: std::mem::take(&mut self.recorded),
                global_max_contrib: self.recorded_max,
            });
            cache.insert_block_max(key, summary);
        }
    }

    /// Returns a sound block-max upper bound valid on `[target ..= valid_until]` without
    /// decompressing blocks when `cached_blocks` is available. When uncached and `target`
    /// lies past the loaded block, seeks directly to `target` (sound whenever WAND proved
    /// no doc `< target` can reach threshold).
    fn shallow_seek_for_wand(&mut self, target: DocId) -> ShallowSeek {
        if self.doc == TERMINATED {
            return ShallowSeek::MovedPastPivot;
        }
        if self.doc > target {
            return ShallowSeek::InRange {
                valid_until: self.doc - 1,
                max_contrib: 0.0,
                moved_to_pivot: false,
            };
        }
        if let Some(ref tbm) = self.cached_blocks {
            while self.block_idx < tbm.blocks.len() && tbm.blocks[self.block_idx].last_doc < target
            {
                self.block_idx += 1;
            }
            if self.block_idx >= tbm.blocks.len() {
                // WAND already proved no doc < target can reach threshold, and this
                // posting has no docs >= target, so terminate the cursor cleanly.
                self.doc = TERMINATED;
                self.loaded_block_last_doc = TERMINATED;
                self.recording_complete = false;
                return ShallowSeek::MovedPastPivot;
            }
            let entry = tbm.blocks[self.block_idx];
            return ShallowSeek::InRange {
                valid_until: entry.last_doc,
                max_contrib: entry.max_contrib,
                moved_to_pivot: false,
            };
        }

        let mut moved_to_pivot = false;
        if target > self.loaded_block_last_doc {
            let d = self.seek(target);
            if d == TERMINATED || d > target {
                return ShallowSeek::MovedPastPivot;
            }
            moved_to_pivot = true;
        }
        let max_contrib = self.loaded_block_exact_max();
        ShallowSeek::InRange {
            valid_until: self.loaded_block_last_doc,
            max_contrib,
            moved_to_pivot,
        }
    }
}

impl Bm25fTermWeight {
    fn open_scorer(
        &self,
        reader: &SegmentReader,
        boost: Score,
    ) -> tantivy::Result<Option<Bm25fTermScorer>> {
        if self.fields.is_empty() {
            return Ok(None);
        }
        let scoring_enabled = self.scoring.is_some();
        let record_opt = if scoring_enabled {
            IndexRecordOption::WithFreqs
        } else {
            IndexRecordOption::Basic
        };
        let mut postings = Vec::new();
        for (field_idx, pf) in self.fields.iter().enumerate() {
            let inv = reader.inverted_index(pf.field)?;
            let mut fieldnorms: Option<FieldNormReader> = None;
            for term in &pf.terms {
                if let Some(p) = inv.read_postings(term, record_opt)? {
                    if p.doc() == TERMINATED {
                        continue;
                    }
                    let fn_reader = match &fieldnorms {
                        Some(r) => r.clone(),
                        None => {
                            let r = if scoring_enabled {
                                reader
                                    .fieldnorms_readers()
                                    .get_field(pf.field)?
                                    .unwrap_or_else(|| {
                                        FieldNormReader::constant(reader.max_doc(), 1)
                                    })
                            } else {
                                FieldNormReader::constant(reader.max_doc(), 1)
                            };
                            fieldnorms = Some(r.clone());
                            r
                        }
                    };
                    postings.push(FieldPosting {
                        field_idx,
                        postings: p,
                        fieldnorms: fn_reader,
                        norm_lut: pf.norm_lut.clone(),
                    });
                }
            }
        }
        if postings.is_empty() {
            return Ok(None);
        }
        let doc = postings
            .iter()
            .map(|p| p.postings.doc())
            .min()
            .unwrap_or(TERMINATED);
        let (idf, k1) = match &self.scoring {
            Some(s) => (s.idf, s.k1),
            None => (1.0, 0.0),
        };
        Ok(Some(Bm25fTermScorer {
            postings,
            doc,
            idf,
            boost: f64::from(boost) * self.query_boost,
            k1,
            scoring_enabled,
        }))
    }

    fn open_cursors(&self, reader: &SegmentReader) -> tantivy::Result<Vec<Bm25fFieldCursor>> {
        if self.fields.is_empty() || self.scoring.is_none() {
            return Ok(Vec::new());
        }
        let mut cursors = Vec::new();
        let mut orig_idx = 0usize;
        for pf in &self.fields {
            let mut fieldnorms: Option<FieldNormReader> = None;
            for term in &pf.terms {
                let fn_reader = match &fieldnorms {
                    Some(r) => r.clone(),
                    None => {
                        let r = reader
                            .fieldnorms_readers()
                            .get_field(pf.field)?
                            .unwrap_or_else(|| FieldNormReader::constant(reader.max_doc(), 1));
                        fieldnorms = Some(r.clone());
                        r
                    }
                };
                if let Some(c) = Bm25fFieldCursor::open(
                    orig_idx,
                    reader,
                    pf,
                    term,
                    fn_reader,
                    self.cache.as_ref(),
                )? {
                    cursors.push(c);
                    orig_idx += 1;
                }
            }
        }
        Ok(cursors)
    }

    /// Executes tie-preserving Block-Max WAND over a single segment, invoking `callback`
    /// for every live filtered document whose exact score is `>= threshold` (never pruning
    /// at equality). Returns the final updated threshold.
    pub(crate) fn for_each_pruning_ge<E>(
        &self,
        mut threshold: Score,
        reader: &SegmentReader,
        alive: Option<&AliveBitSet>,
        mut filter: Option<&mut Box<dyn Scorer>>,
        callback: &mut dyn FnMut(DocId, Score) -> std::result::Result<Score, E>,
    ) -> std::result::Result<Score, PruneError<E>> {
        let Some(scoring) = &self.scoring else {
            return Ok(threshold);
        };
        if let Some(f) = filter.as_ref()
            && f.doc() == TERMINATED
        {
            return Ok(threshold);
        }
        let idf = scoring.idf;
        let k1 = scoring.k1;
        let boost = self.query_boost;
        let global_max_score = bm25f_score(idf, boost, k1, f64::INFINITY);
        if global_max_score.total_cmp(&threshold) == Ordering::Less {
            if let Some(cache) = &self.cache {
                cache.record_pruned_block();
            }
            return Ok(threshold);
        }

        let mut cursors = self.open_cursors(reader)?;
        if cursors.is_empty() {
            return Ok(threshold);
        }

        if cursors.len() == 1 {
            let mut cursor = cursors.pop().unwrap();
            threshold = self.prune_single_cursor(
                &mut cursor,
                threshold,
                idf,
                boost,
                k1,
                alive,
                filter,
                callback,
            )?;
            cursor.finish_recording();
            return Ok(threshold);
        }

        // Multi-field BM25F Block-Max WAND across all field postings of this term.
        cursors.sort_unstable_by_key(Bm25fFieldCursor::doc);
        let mut scratch_contribs: Vec<(usize, f64)> = Vec::with_capacity(cursors.len());

        loop {
            if cursors.is_empty() {
                break;
            }
            debug_assert!(cursors.windows(2).all(|w| w[0].doc() <= w[1].doc()));

            // 1. Find pivot using safe upper-bound sum of global field maxima.
            let mut sum_global = 0.0f64;
            let mut before_pivot_len = 0usize;
            let mut pivot_doc = TERMINATED;
            while before_pivot_len < cursors.len() {
                sum_global = add_f64_up(sum_global, cursors[before_pivot_len].global_max_contrib);
                let pseudo_upper = bump_f64_up(sum_global, before_pivot_len as u64);
                let score_upper = bm25f_score(idf, boost, k1, pseudo_upper);
                if score_upper.total_cmp(&threshold) != Ordering::Less {
                    pivot_doc = cursors[before_pivot_len].doc();
                    break;
                }
                before_pivot_len += 1;
            }
            if pivot_doc == TERMINATED {
                break;
            }
            let mut pivot_len = before_pivot_len + 1;
            while pivot_len < cursors.len() && cursors[pivot_len].doc() == pivot_doc {
                pivot_len += 1;
            }

            // 2. Optional filter fast-forward.
            if let Some(f) = filter.as_mut() {
                let fd = if f.doc() < pivot_doc {
                    f.seek(pivot_doc)
                } else {
                    f.doc()
                };
                if fd == TERMINATED {
                    break;
                }
                if fd > pivot_doc {
                    for c in &mut cursors {
                        if c.doc() < fd {
                            c.seek(fd);
                        }
                    }
                    retain_and_sort_cursors(&mut cursors);
                    continue;
                }
            }

            // 3. Block-Max upper-bound check when threshold is active.
            if threshold.is_finite() {
                let mut sum_block = 0.0f64;
                let mut min_valid_until = TERMINATED;
                let mut any_moved_past = false;
                let mut any_moved_to_pivot = false;
                for c in &mut cursors[..pivot_len] {
                    match c.shallow_seek_for_wand(pivot_doc) {
                        ShallowSeek::MovedPastPivot => {
                            any_moved_past = true;
                            break;
                        }
                        ShallowSeek::InRange {
                            valid_until,
                            max_contrib,
                            moved_to_pivot,
                        } => {
                            if valid_until < min_valid_until {
                                min_valid_until = valid_until;
                            }
                            if moved_to_pivot {
                                any_moved_to_pivot = true;
                            }
                            sum_block = add_f64_up(sum_block, max_contrib);
                        }
                    }
                }
                if any_moved_past {
                    retain_and_sort_cursors(&mut cursors);
                    continue;
                }
                if any_moved_to_pivot {
                    cursors[..pivot_len].sort_unstable_by_key(Bm25fFieldCursor::doc);
                    before_pivot_len = cursors[..pivot_len]
                        .iter()
                        .take_while(|c| c.doc() < pivot_doc)
                        .count();
                }
                let pseudo_block_upper = bump_f64_up(sum_block, pivot_len.saturating_sub(1) as u64);
                let block_score_upper = bm25f_score(idf, boost, k1, pseudo_block_upper);
                if block_score_upper.total_cmp(&threshold) == Ordering::Less {
                    if let Some(cache) = &self.cache {
                        cache.record_pruned_block();
                    }
                    let next_block = if min_valid_until == TERMINATED {
                        TERMINATED
                    } else {
                        min_valid_until.saturating_add(1)
                    };
                    let next_after = if pivot_len < cursors.len() {
                        cursors[pivot_len].doc()
                    } else {
                        TERMINATED
                    };
                    let next_target = next_block.min(next_after);
                    // Advance the cursor in `0..pivot_len` with highest global max (or
                    // largest doc_freq) to `next_target`.
                    let mut chosen = pivot_len - 1;
                    for i in 0..pivot_len - 1 {
                        if cursors[i]
                            .global_max_contrib
                            .total_cmp(&cursors[chosen].global_max_contrib)
                            .then_with(|| cursors[i].doc_freq().cmp(&cursors[chosen].doc_freq()))
                            == Ordering::Greater
                        {
                            chosen = i;
                        }
                    }
                    let moved = cursors[chosen].seek(next_target);
                    if moved == TERMINATED {
                        cursors[chosen].finish_recording();
                        cursors.remove(chosen);
                    } else {
                        cursors.sort_unstable_by_key(Bm25fFieldCursor::doc);
                    }
                    continue;
                }
            }

            // 4. Skip deleted pivot docs before aligning earlier cursors.
            if alive.is_some_and(|a| !a.is_alive(pivot_doc)) {
                for c in &mut cursors[before_pivot_len..pivot_len] {
                    c.advance();
                }
                retain_and_sort_cursors(&mut cursors);
                continue;
            }

            // 5. Align cursors before the pivot to `pivot_doc`.
            let mut aligned = true;
            for i in (0..before_pivot_len).rev() {
                let d = cursors[i].seek(pivot_doc);
                if d != pivot_doc {
                    aligned = false;
                    break;
                }
            }
            if !aligned {
                retain_and_sort_cursors(&mut cursors);
                continue;
            }

            // 6. All cursors in `0..pivot_len` are on `pivot_doc`: score in exact original
            //    posting order for bit-for-bit parity with `Bm25fTermScorer`.
            let pseudo_tf = if pivot_len == 1 {
                cursors[0].contrib_at_current()
            } else if pivot_len == 2 {
                cursors[0].contrib_at_current() + cursors[1].contrib_at_current()
            } else {
                scratch_contribs.clear();
                for c in &cursors[..pivot_len] {
                    scratch_contribs.push((c.orig_idx, c.contrib_at_current()));
                }
                scratch_contribs.sort_unstable_by_key(|&(ord, _)| ord);
                let mut acc = 0.0f64;
                for &(_, c) in &scratch_contribs {
                    acc += c;
                }
                acc
            };
            let score = bm25f_score(idf, boost, k1, pseudo_tf);
            if score.total_cmp(&threshold) != Ordering::Less {
                threshold = callback(pivot_doc, score).map_err(PruneError::Callback)?;
            }

            // 7. Advance all cursors at `pivot_doc`.
            for c in &mut cursors[..pivot_len] {
                c.advance();
            }
            retain_and_sort_cursors(&mut cursors);
        }

        for c in &mut cursors {
            c.finish_recording();
        }
        Ok(threshold)
    }

    #[allow(clippy::too_many_arguments)]
    fn prune_single_cursor<E>(
        &self,
        cursor: &mut Bm25fFieldCursor,
        mut threshold: Score,
        idf: f64,
        boost: f64,
        k1: f64,
        alive: Option<&AliveBitSet>,
        mut filter: Option<&mut Box<dyn Scorer>>,
        callback: &mut dyn FnMut(DocId, Score) -> std::result::Result<Score, E>,
    ) -> std::result::Result<Score, PruneError<E>> {
        // Fast path when TermBlockMax is cached: skip blocks without decompressing them!
        if let Some(tbm) = cursor.cached_blocks.clone() {
            if bm25f_score(idf, boost, k1, tbm.global_max_contrib).total_cmp(&threshold)
                == Ordering::Less
            {
                if let Some(cache) = &self.cache {
                    cache.record_pruned_block();
                }
                return Ok(threshold);
            }
            let mut bidx = 0usize;
            while bidx < tbm.blocks.len() {
                let entry = tbm.blocks[bidx];
                let block_score = bm25f_score(idf, boost, k1, entry.max_contrib);
                if block_score.total_cmp(&threshold) == Ordering::Less {
                    if let Some(cache) = &self.cache {
                        cache.record_pruned_block();
                    }
                    bidx += 1;
                    continue;
                }
                let block_start = if bidx == 0 {
                    0
                } else {
                    tbm.blocks[bidx - 1].last_doc.saturating_add(1)
                };
                if let Some(f) = filter.as_mut() {
                    let fd = if f.doc() < block_start {
                        f.seek(block_start)
                    } else {
                        f.doc()
                    };
                    if fd == TERMINATED {
                        return Ok(threshold);
                    }
                    if fd > entry.last_doc {
                        while bidx < tbm.blocks.len() && tbm.blocks[bidx].last_doc < fd {
                            bidx += 1;
                        }
                        continue;
                    }
                }
                let mut doc = if cursor.doc() < block_start {
                    cursor.seek(block_start)
                } else {
                    cursor.doc()
                };
                while doc != TERMINATED && doc <= entry.last_doc {
                    if let Some(f) = filter.as_mut() {
                        let fd = if f.doc() < doc { f.seek(doc) } else { f.doc() };
                        if fd == TERMINATED {
                            return Ok(threshold);
                        }
                        if fd > doc {
                            doc = cursor.seek(fd);
                            continue;
                        }
                    }
                    if alive.is_none_or(|a| a.is_alive(doc)) {
                        let score = bm25f_score(idf, boost, k1, cursor.contrib_at_current());
                        if score.total_cmp(&threshold) != Ordering::Less {
                            threshold = callback(doc, score).map_err(PruneError::Callback)?;
                            if block_score.total_cmp(&threshold) == Ordering::Less {
                                break;
                            }
                        }
                    }
                    doc = cursor.advance();
                }
                bidx += 1;
            }
            return Ok(threshold);
        }

        // Uncached single-cursor path: check cheap `max_tf * max_norm` first, then exact
        // block max, while recording blocks sequentially so subsequent queries get zero-
        // decompression Block-Max WAND.
        let mut doc = cursor.doc();
        while doc != TERMINATED {
            let block_last = cursor.loaded_block_last_doc;
            if let Some(f) = filter.as_mut() {
                let fd = if f.doc() < doc { f.seek(doc) } else { f.doc() };
                if fd == TERMINATED {
                    return Ok(threshold);
                }
                if fd > block_last {
                    doc = cursor.seek(fd);
                    continue;
                }
            }

            if threshold.is_finite() {
                let cheap_score = bm25f_score(idf, boost, k1, cursor.loaded_block_cheap_upper());
                if cheap_score.total_cmp(&threshold) == Ordering::Less {
                    if let Some(cache) = &self.cache {
                        cache.record_pruned_block();
                    }
                    if block_last == TERMINATED {
                        break;
                    }
                    doc = cursor.seek(block_last.saturating_add(1));
                    continue;
                }
                let exact_block_score =
                    bm25f_score(idf, boost, k1, cursor.loaded_block_exact_max());
                if exact_block_score.total_cmp(&threshold) == Ordering::Less {
                    if let Some(cache) = &self.cache {
                        cache.record_pruned_block();
                    }
                    if block_last == TERMINATED {
                        break;
                    }
                    doc = cursor.seek(block_last.saturating_add(1));
                    continue;
                }
            }

            let block_max_score = if threshold.is_finite() {
                Some(bm25f_score(idf, boost, k1, cursor.loaded_block_exact_max()))
            } else {
                None
            };

            while doc != TERMINATED && doc <= block_last {
                if let Some(f) = filter.as_mut() {
                    let fd = if f.doc() < doc { f.seek(doc) } else { f.doc() };
                    if fd == TERMINATED {
                        return Ok(threshold);
                    }
                    if fd > doc {
                        doc = cursor.seek(fd);
                        continue;
                    }
                }
                if alive.is_none_or(|a| a.is_alive(doc)) {
                    let score = bm25f_score(idf, boost, k1, cursor.contrib_at_current());
                    if score.total_cmp(&threshold) != Ordering::Less {
                        threshold = callback(doc, score).map_err(PruneError::Callback)?;
                        if let Some(bms) = block_max_score
                            && bms.total_cmp(&threshold) == Ordering::Less
                        {
                            if block_last != TERMINATED {
                                doc = cursor.seek(block_last.saturating_add(1));
                            } else {
                                doc = TERMINATED;
                            }
                            break;
                        }
                    }
                }
                doc = cursor.advance();
            }
        }
        Ok(threshold)
    }
}

fn retain_and_sort_cursors(cursors: &mut Vec<Bm25fFieldCursor>) {
    let mut i = 0;
    while i < cursors.len() {
        if cursors[i].doc() == TERMINATED {
            cursors[i].finish_recording();
            cursors.swap_remove(i);
        } else {
            i += 1;
        }
    }
    cursors.sort_unstable_by_key(Bm25fFieldCursor::doc);
}

impl Weight for Bm25fTermWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        Ok(match self.open_scorer(reader, boost)? {
            Some(s) => Box::new(s),
            None => Box::new(EmptyScorer),
        })
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        let mut scorer = self.open_scorer(reader, 1.0)?.ok_or_else(|| {
            tantivy::TantivyError::InvalidArgument(format!("doc {doc} does not match"))
        })?;
        if scorer.seek(doc) != doc {
            return Err(tantivy::TantivyError::InvalidArgument(format!(
                "doc {doc} does not match"
            )));
        }
        let score = scorer.score();
        let Some(s) = &self.scoring else {
            return Ok(Explanation::new("BM25F (unscored)", score));
        };
        let mut explanation = Explanation::new_with_string(
            format!(
                "BM25F(k1={}, idf={:.4}, df={}, N={})",
                s.k1, s.idf, s.doc_freq, s.total_docs
            ),
            score,
        );
        for p in &scorer.postings {
            if p.postings.doc() == doc {
                let pf = &self.fields[p.field_idx];
                let tf = f64::from(p.postings.term_freq());
                let fn_id = p.fieldnorms.fieldnorm_id(doc);
                let dl = FieldNormReader::id_to_fieldnorm(fn_id);
                let contrib = (tf * p.norm_lut[fn_id as usize]).min(f64::from(f32::MAX)) as Score;
                explanation.add_detail(Explanation::new_with_string(
                    format!(
                        "field {:?}: tf={tf}, dl={dl}, avgdl={:.2}, w={}, b={}",
                        pf.field, pf.avgdl, pf.weight, pf.b
                    ),
                    contrib,
                ));
            }
        }
        Ok(explanation)
    }

    fn for_each_pruning(
        &self,
        threshold: Score,
        reader: &SegmentReader,
        callback: &mut dyn FnMut(DocId, Score) -> Score,
    ) -> tantivy::Result<()> {
        let mut cur_threshold = threshold;
        match self.for_each_pruning_ge::<std::convert::Infallible>(
            threshold,
            reader,
            None,
            None,
            &mut |doc, score| {
                if score > cur_threshold {
                    cur_threshold = callback(doc, score);
                }
                Ok(cur_threshold)
            },
        ) {
            Ok(_) => Ok(()),
            Err(PruneError::Tantivy(e)) => Err(e),
            Err(PruneError::Callback(never)) => match never {},
        }
    }
}

impl DocSet for Bm25fTermScorer {
    fn advance(&mut self) -> DocId {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        let cur = self.doc;
        let mut min_doc = TERMINATED;
        for p in &mut self.postings {
            let d = if p.postings.doc() == cur {
                p.postings.advance()
            } else {
                p.postings.doc()
            };
            if d < min_doc {
                min_doc = d;
            }
        }
        self.doc = min_doc;
        min_doc
    }

    fn seek(&mut self, target: DocId) -> DocId {
        if target <= self.doc {
            return self.doc;
        }
        let mut min_doc = TERMINATED;
        for p in &mut self.postings {
            let d = if p.postings.doc() < target {
                p.postings.seek(target)
            } else {
                p.postings.doc()
            };
            if d < min_doc {
                min_doc = d;
            }
        }
        self.doc = min_doc;
        min_doc
    }

    fn doc(&self) -> DocId {
        self.doc
    }

    fn size_hint(&self) -> u32 {
        self.postings
            .iter()
            .map(|p| p.postings.size_hint())
            .max()
            .unwrap_or(0)
    }
}

impl Scorer for Bm25fTermScorer {
    fn score(&mut self) -> Score {
        if !self.scoring_enabled {
            return 1.0;
        }
        let doc = self.doc;
        let mut pseudo_tf = 0.0f64;
        for p in &self.postings {
            if p.postings.doc() == doc {
                let tf = f64::from(p.postings.term_freq());
                let fn_id = p.fieldnorms.fieldnorm_id(doc) as usize;
                pseudo_tf += tf * p.norm_lut[fn_id];
            }
        }
        bm25f_score(self.idf, self.boost, self.k1, pseudo_tf)
    }
}

// ------------------------------------------------ BM25F multi-term disjunction --

/// A multi-term disjunction (`OR`) of [`Bm25fTermQuery`] clauses with deterministic
/// clause-order scoring and tie-preserving Block-Max WAND execution.
#[derive(Clone, Debug)]
pub struct Bm25fDisjunctionQuery {
    clauses: Vec<Bm25fTermQuery>,
    query_boost: f32,
}

impl Bm25fDisjunctionQuery {
    pub fn new(clauses: Vec<Bm25fTermQuery>) -> Self {
        Self {
            clauses,
            query_boost: 1.0,
        }
    }

    pub(crate) fn multiply_boost(&mut self, factor: f32) {
        self.query_boost *= factor;
    }

    pub(crate) fn build_typed_weight(
        &self,
        searcher: &Searcher,
        stats: &dyn Bm25StatisticsProvider,
    ) -> tantivy::Result<Bm25fDisjunctionWeight> {
        let mut weights = Vec::with_capacity(self.clauses.len());
        let mut cache = None;
        for clause in &self.clauses {
            if cache.is_none() {
                cache = clause.cache.clone();
            }
            let w = clause.build_typed_weight(searcher, stats)?;
            if !w.fields.is_empty() && w.scoring.is_some() {
                weights.push(w);
            }
        }
        Ok(Bm25fDisjunctionWeight {
            clauses: weights,
            query_boost: f64::from(self.query_boost),
            scoring_enabled: true,
            cache,
        })
    }
}

pub(crate) struct Bm25fDisjunctionWeight {
    clauses: Vec<Bm25fTermWeight>,
    query_boost: f64,
    scoring_enabled: bool,
    cache: Option<Arc<Bm25fStatsCache>>,
}

impl Query for Bm25fDisjunctionQuery {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        match scoring {
            EnableScoring::Enabled {
                searcher,
                statistics_provider,
            } => Ok(Box::new(
                self.build_typed_weight(searcher, statistics_provider)?,
            )),
            EnableScoring::Disabled { .. } => {
                let mut weights = Vec::with_capacity(self.clauses.len());
                for clause in &self.clauses {
                    let fields = clause
                        .fields
                        .iter()
                        .filter(|f| !f.terms.is_empty())
                        .map(|f| {
                            let norm_lut = Arc::new([f64::from(f.weight); 256]);
                            PreparedField {
                                field: f.field,
                                terms: f.terms.clone(),
                                weight: f.weight,
                                b: f.b,
                                avgdl: 1.0,
                                norm_lut,
                                max_norm: f64::from(f.weight),
                            }
                        })
                        .collect();
                    weights.push(Bm25fTermWeight {
                        fields,
                        scoring: None,
                        query_boost: f64::from(clause.query_boost),
                        cache: clause.cache.clone(),
                    });
                }
                Ok(Box::new(Bm25fDisjunctionWeight {
                    clauses: weights,
                    query_boost: f64::from(self.query_boost),
                    scoring_enabled: false,
                    cache: None,
                }))
            }
        }
    }

    fn query_terms<'a>(&'a self, visitor: &mut dyn FnMut(&'a Term, bool)) {
        for clause in &self.clauses {
            clause.query_terms(visitor);
        }
    }
}

struct Bm25fDisjunctionScorer {
    clauses: Vec<Bm25fTermScorer>,
    doc: DocId,
    scoring_enabled: bool,
}

impl DocSet for Bm25fDisjunctionScorer {
    fn advance(&mut self) -> DocId {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        let cur = self.doc;
        let mut min_doc = TERMINATED;
        for c in &mut self.clauses {
            let d = if c.doc() == cur { c.advance() } else { c.doc() };
            if d < min_doc {
                min_doc = d;
            }
        }
        self.doc = min_doc;
        min_doc
    }

    fn seek(&mut self, target: DocId) -> DocId {
        if target <= self.doc {
            return self.doc;
        }
        let mut min_doc = TERMINATED;
        for c in &mut self.clauses {
            let d = if c.doc() < target {
                c.seek(target)
            } else {
                c.doc()
            };
            if d < min_doc {
                min_doc = d;
            }
        }
        self.doc = min_doc;
        min_doc
    }

    fn doc(&self) -> DocId {
        self.doc
    }

    fn size_hint(&self) -> u32 {
        self.clauses
            .iter()
            .map(DocSet::size_hint)
            .max()
            .unwrap_or(0)
    }
}

impl Scorer for Bm25fDisjunctionScorer {
    fn score(&mut self) -> Score {
        if !self.scoring_enabled {
            return 1.0;
        }
        let doc = self.doc;
        let mut total = 0.0f32;
        for c in &mut self.clauses {
            if c.doc() == doc {
                total += c.score();
            }
        }
        total
    }
}

enum ClauseShallowSeek {
    MovedPastPivot,
    InRange {
        valid_until: DocId,
        upper_score: Score,
        moved_to_pivot: bool,
    },
}

struct ClauseWand {
    clause_ord: usize,
    cursors: Vec<Bm25fFieldCursor>,
    doc: DocId,
    idf: f64,
    boost: f64,
    k1: f64,
    clause_max_score: Score,
}

impl ClauseWand {
    fn open(
        clause_ord: usize,
        weight: &Bm25fTermWeight,
        reader: &SegmentReader,
        outer_boost: f64,
    ) -> tantivy::Result<Option<Self>> {
        let Some(scoring) = &weight.scoring else {
            return Ok(None);
        };
        let cursors = weight.open_cursors(reader)?;
        if cursors.is_empty() {
            return Ok(None);
        }
        let doc = cursors
            .iter()
            .map(Bm25fFieldCursor::doc)
            .min()
            .unwrap_or(TERMINATED);
        if doc == TERMINATED {
            return Ok(None);
        }
        let boost = weight.query_boost * outer_boost;
        let mut global_pseudo_sum = 0.0f64;
        for c in &cursors {
            global_pseudo_sum = add_f64_up(global_pseudo_sum, c.global_max_contrib);
        }
        let global_pseudo_upper =
            bump_f64_up(global_pseudo_sum, cursors.len().saturating_sub(1) as u64);
        let clause_max_score = bm25f_score(scoring.idf, boost, scoring.k1, global_pseudo_upper);
        Ok(Some(Self {
            clause_ord,
            cursors,
            doc,
            idf: scoring.idf,
            boost,
            k1: scoring.k1,
            clause_max_score,
        }))
    }

    #[inline]
    fn doc(&self) -> DocId {
        self.doc
    }

    fn advance(&mut self) -> DocId {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        let cur = self.doc;
        let mut min_doc = TERMINATED;
        for c in &mut self.cursors {
            let d = if c.doc() == cur { c.advance() } else { c.doc() };
            if d < min_doc {
                min_doc = d;
            }
        }
        self.doc = min_doc;
        min_doc
    }

    fn seek(&mut self, target: DocId) -> DocId {
        if target <= self.doc || self.doc == TERMINATED {
            return self.doc;
        }
        let mut min_doc = TERMINATED;
        for c in &mut self.cursors {
            let d = if c.doc() < target {
                c.seek(target)
            } else {
                c.doc()
            };
            if d < min_doc {
                min_doc = d;
            }
        }
        self.doc = min_doc;
        min_doc
    }

    fn finish_recording(&mut self) {
        for c in &mut self.cursors {
            c.finish_recording();
        }
    }

    /// Computes exact BM25F score at `doc` summing internal field postings in their exact
    /// original order `0..P` for bit-for-bit parity with `Bm25fTermScorer`.
    #[inline]
    fn score_at(&self, doc: DocId) -> Score {
        if self.doc != doc {
            return 0.0;
        }
        let mut pseudo_tf = 0.0f64;
        for c in &self.cursors {
            if c.doc() == doc {
                pseudo_tf += c.contrib_at_current();
            }
        }
        bm25f_score(self.idf, self.boost, self.k1, pseudo_tf)
    }

    fn block_max_at(&mut self, target: DocId) -> ClauseShallowSeek {
        if self.doc == TERMINATED || self.doc > target {
            return ClauseShallowSeek::MovedPastPivot;
        }
        let mut min_valid_until = TERMINATED;
        let mut sum_contrib = 0.0f64;
        let mut active_count = 0usize;
        let mut new_min_doc = TERMINATED;

        for c in &mut self.cursors {
            let d = c.doc();
            if d == TERMINATED {
                continue;
            }
            if d > target {
                if d - 1 < min_valid_until {
                    min_valid_until = d - 1;
                }
                if d < new_min_doc {
                    new_min_doc = d;
                }
                continue;
            }
            match c.shallow_seek_for_wand(target) {
                ShallowSeek::MovedPastPivot => {
                    let moved = c.doc();
                    if moved != TERMINATED {
                        if moved - 1 < min_valid_until {
                            min_valid_until = moved - 1;
                        }
                        if moved < new_min_doc {
                            new_min_doc = moved;
                        }
                    }
                }
                ShallowSeek::InRange {
                    valid_until,
                    max_contrib,
                    ..
                } => {
                    if valid_until < min_valid_until {
                        min_valid_until = valid_until;
                    }
                    sum_contrib = add_f64_up(sum_contrib, max_contrib);
                    active_count += 1;
                    let cd = c.doc();
                    if cd < new_min_doc {
                        new_min_doc = cd;
                    }
                }
            }
        }

        self.doc = new_min_doc;
        if self.doc > target || active_count == 0 {
            return ClauseShallowSeek::MovedPastPivot;
        }
        let pseudo_upper = bump_f64_up(sum_contrib, active_count.saturating_sub(1) as u64);
        let upper_score = bm25f_score(self.idf, self.boost, self.k1, pseudo_upper);
        ClauseShallowSeek::InRange {
            valid_until: min_valid_until,
            upper_score,
            moved_to_pivot: self.doc == target,
        }
    }
}

fn retain_and_sort_clauses(clauses: &mut Vec<ClauseWand>) {
    let mut i = 0;
    while i < clauses.len() {
        if clauses[i].doc() == TERMINATED {
            clauses[i].finish_recording();
            clauses.swap_remove(i);
        } else {
            i += 1;
        }
    }
    clauses.sort_unstable_by_key(ClauseWand::doc);
}

impl Bm25fDisjunctionWeight {
    fn open_scorer(
        &self,
        reader: &SegmentReader,
        boost: Score,
    ) -> tantivy::Result<Option<Bm25fDisjunctionScorer>> {
        let effective_boost = (f64::from(boost) * self.query_boost) as Score;
        let mut scorers = Vec::with_capacity(self.clauses.len());
        for clause in &self.clauses {
            if let Some(s) = clause.open_scorer(reader, effective_boost)? {
                scorers.push(s);
            }
        }
        if scorers.is_empty() {
            return Ok(None);
        }
        let doc = scorers.iter().map(DocSet::doc).min().unwrap_or(TERMINATED);
        Ok(Some(Bm25fDisjunctionScorer {
            clauses: scorers,
            doc,
            scoring_enabled: self.scoring_enabled,
        }))
    }

    /// Executes tie-preserving Block-Max WAND across all BM25F clauses on a single segment.
    ///
    /// Upper bounds strictly enclose per-field normalized contributions and multi-clause
    /// floating-point sums (never pruning at equality), and evaluated candidate documents
    /// sum matching clauses in deterministic original clause order for bit-for-bit parity.
    pub(crate) fn for_each_pruning_ge<E>(
        &self,
        mut threshold: Score,
        reader: &SegmentReader,
        alive: Option<&AliveBitSet>,
        mut filter: Option<&mut Box<dyn Scorer>>,
        callback: &mut dyn FnMut(DocId, Score) -> std::result::Result<Score, E>,
    ) -> std::result::Result<Score, PruneError<E>> {
        if !self.scoring_enabled || self.clauses.is_empty() {
            return Ok(threshold);
        }
        if let Some(f) = filter.as_ref()
            && f.doc() == TERMINATED
        {
            return Ok(threshold);
        }

        let mut clauses = Vec::with_capacity(self.clauses.len());
        for (ord, w) in self.clauses.iter().enumerate() {
            if let Some(cw) = ClauseWand::open(ord, w, reader, self.query_boost)? {
                clauses.push(cw);
            }
        }
        if clauses.is_empty() {
            return Ok(threshold);
        }

        // Single active clause in this segment: delegate to single-clause pruning!
        if clauses.len() == 1 {
            let ord = clauses[0].clause_ord;
            let mut single = self.clauses[ord].clone_with_boost(self.query_boost);
            drop(clauses);
            single.cache = self.cache.clone();
            return single.for_each_pruning_ge(threshold, reader, alive, filter, callback);
        }

        // Segment-level quick skip if even all clauses together cannot reach `threshold`.
        let mut all_max_sum = 0.0f32;
        for c in &clauses {
            all_max_sum = add_f32_up(all_max_sum, c.clause_max_score);
        }
        let all_max_upper = bump_f32_up(all_max_sum, clauses.len().saturating_sub(1) as u32);
        if all_max_upper.total_cmp(&threshold) == Ordering::Less {
            if let Some(cache) = &self.cache {
                cache.record_pruned_block();
            }
            return Ok(threshold);
        }

        clauses.sort_unstable_by_key(ClauseWand::doc);
        let mut scratch_scores: Vec<(usize, Score)> = Vec::with_capacity(clauses.len());

        loop {
            if clauses.is_empty() {
                break;
            }
            debug_assert!(clauses.windows(2).all(|w| w[0].doc() <= w[1].doc()));

            // 1. Tie-preserving WAND pivot selection (`upper >= threshold`).
            let mut sum_max = 0.0f32;
            let mut before_pivot_len = 0usize;
            let mut pivot_doc = TERMINATED;
            while before_pivot_len < clauses.len() {
                sum_max = add_f32_up(sum_max, clauses[before_pivot_len].clause_max_score);
                let upper = bump_f32_up(sum_max, before_pivot_len as u32);
                if upper.total_cmp(&threshold) != Ordering::Less {
                    pivot_doc = clauses[before_pivot_len].doc();
                    break;
                }
                before_pivot_len += 1;
            }
            if pivot_doc == TERMINATED {
                break;
            }
            let mut pivot_len = before_pivot_len + 1;
            while pivot_len < clauses.len() && clauses[pivot_len].doc() == pivot_doc {
                pivot_len += 1;
            }

            // 2. Optional filter fast-forward.
            if let Some(f) = filter.as_mut() {
                let fd = if f.doc() < pivot_doc {
                    f.seek(pivot_doc)
                } else {
                    f.doc()
                };
                if fd == TERMINATED {
                    break;
                }
                if fd > pivot_doc {
                    for c in &mut clauses {
                        if c.doc() < fd {
                            c.seek(fd);
                        }
                    }
                    retain_and_sort_clauses(&mut clauses);
                    continue;
                }
            }

            // 3. Block-Max upper-bound check when threshold is active.
            if threshold.is_finite() {
                let mut bsum = 0.0f32;
                let mut min_valid_until = TERMINATED;
                let mut any_moved_past = false;
                let mut any_moved_to_pivot = false;
                for c in &mut clauses[..pivot_len] {
                    match c.block_max_at(pivot_doc) {
                        ClauseShallowSeek::MovedPastPivot => {
                            any_moved_past = true;
                            break;
                        }
                        ClauseShallowSeek::InRange {
                            valid_until,
                            upper_score,
                            moved_to_pivot,
                        } => {
                            if valid_until < min_valid_until {
                                min_valid_until = valid_until;
                            }
                            if moved_to_pivot {
                                any_moved_to_pivot = true;
                            }
                            bsum = add_f32_up(bsum, upper_score);
                        }
                    }
                }
                if any_moved_past {
                    retain_and_sort_clauses(&mut clauses);
                    continue;
                }
                if any_moved_to_pivot {
                    clauses[..pivot_len].sort_unstable_by_key(ClauseWand::doc);
                    before_pivot_len = clauses[..pivot_len]
                        .iter()
                        .take_while(|c| c.doc() < pivot_doc)
                        .count();
                }
                let block_upper = bump_f32_up(bsum, pivot_len.saturating_sub(1) as u32);
                if block_upper.total_cmp(&threshold) == Ordering::Less {
                    if let Some(cache) = &self.cache {
                        cache.record_pruned_block();
                    }
                    let next_block = if min_valid_until == TERMINATED {
                        TERMINATED
                    } else {
                        min_valid_until.saturating_add(1)
                    };
                    let next_after = if pivot_len < clauses.len() {
                        clauses[pivot_len].doc()
                    } else {
                        TERMINATED
                    };
                    let next_target = next_block.min(next_after);
                    let mut chosen = pivot_len - 1;
                    for i in 0..pivot_len - 1 {
                        if clauses[i]
                            .clause_max_score
                            .total_cmp(&clauses[chosen].clause_max_score)
                            == Ordering::Greater
                        {
                            chosen = i;
                        }
                    }
                    let moved = clauses[chosen].seek(next_target);
                    if moved == TERMINATED {
                        clauses[chosen].finish_recording();
                        clauses.remove(chosen);
                    } else {
                        clauses.sort_unstable_by_key(ClauseWand::doc);
                    }
                    continue;
                }
            }

            // 4. Skip deleted pivot docs without aligning earlier clauses.
            if alive.is_some_and(|a| !a.is_alive(pivot_doc)) {
                for c in &mut clauses[before_pivot_len..pivot_len] {
                    c.advance();
                }
                retain_and_sort_clauses(&mut clauses);
                continue;
            }

            // 5. Align clauses before pivot to `pivot_doc`.
            let mut aligned = true;
            for i in (0..before_pivot_len).rev() {
                let d = clauses[i].seek(pivot_doc);
                if d != pivot_doc {
                    aligned = false;
                    break;
                }
            }
            if !aligned {
                retain_and_sort_clauses(&mut clauses);
                continue;
            }

            // 6. All clauses in `0..pivot_len` match `pivot_doc`: sum in exact original
            //    `clause_ord` order for bit-for-bit parity with `Bm25fDisjunctionScorer`.
            let score = if pivot_len == 1 {
                clauses[0].score_at(pivot_doc)
            } else if pivot_len == 2 {
                clauses[0].score_at(pivot_doc) + clauses[1].score_at(pivot_doc)
            } else {
                scratch_scores.clear();
                for c in &clauses[..pivot_len] {
                    scratch_scores.push((c.clause_ord, c.score_at(pivot_doc)));
                }
                scratch_scores.sort_unstable_by_key(|&(ord, _)| ord);
                let mut acc = 0.0f32;
                for &(_, s) in &scratch_scores {
                    acc += s;
                }
                acc
            };
            if score.total_cmp(&threshold) != Ordering::Less {
                threshold = callback(pivot_doc, score).map_err(PruneError::Callback)?;
            }

            // 7. Advance all clauses positioned on `pivot_doc`.
            for c in &mut clauses[..pivot_len] {
                c.advance();
            }
            retain_and_sort_clauses(&mut clauses);
        }

        for c in &mut clauses {
            c.finish_recording();
        }
        Ok(threshold)
    }
}

impl Bm25fTermWeight {
    fn clone_with_boost(&self, outer_boost: f64) -> Self {
        Self {
            fields: self.fields.clone(),
            scoring: self.scoring.clone(),
            query_boost: self.query_boost * outer_boost,
            cache: self.cache.clone(),
        }
    }
}

impl Weight for Bm25fDisjunctionWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        Ok(match self.open_scorer(reader, boost)? {
            Some(s) => Box::new(s),
            None => Box::new(EmptyScorer),
        })
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        let mut scorer = self.open_scorer(reader, 1.0)?.ok_or_else(|| {
            tantivy::TantivyError::InvalidArgument(format!("doc {doc} does not match"))
        })?;
        if scorer.seek(doc) != doc {
            return Err(tantivy::TantivyError::InvalidArgument(format!(
                "doc {doc} does not match"
            )));
        }
        let score = scorer.score();
        if !self.scoring_enabled {
            return Ok(Explanation::new("BM25F disjunction (unscored)", score));
        }
        let mut explanation = Explanation::new("BM25F disjunction sum of ...", score);
        for clause in &self.clauses {
            let boosted = clause.clone_with_boost(self.query_boost);
            if let Ok(detail) = boosted.explain(reader, doc) {
                explanation.add_detail(detail);
            }
        }
        Ok(explanation)
    }

    fn for_each_pruning(
        &self,
        threshold: Score,
        reader: &SegmentReader,
        callback: &mut dyn FnMut(DocId, Score) -> Score,
    ) -> tantivy::Result<()> {
        let mut cur_threshold = threshold;
        match self.for_each_pruning_ge::<std::convert::Infallible>(
            threshold,
            reader,
            None,
            None,
            &mut |doc, score| {
                if score > cur_threshold {
                    cur_threshold = callback(doc, score);
                }
                Ok(cur_threshold)
            },
        ) {
            Ok(_) => Ok(()),
            Err(PruneError::Tantivy(e)) => Err(e),
            Err(PruneError::Callback(never)) => match never {},
        }
    }
}

// ---------------------------------------------------------------- BM25F phrase --

/// Phrase matching mode for [`Bm25fPhraseQuery`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bm25fPhraseMode {
    /// Exact consecutive phrase (honoring relative token offsets).
    Exact,
    /// Lucene sloppy phrase (`"a b"~n`): words in any order within a window of width `n`.
    Sloppy(u32),
    /// Phrase prefix (`"quick bro"*`): single-token prefixes expand all matching segment
    /// terms; multi-token positional phrases expand up to 50 completions per segment.
    Prefix,
}

/// Per-field specification inside a [`Bm25fPhraseQuery`].
///
/// Accepts `terms.len() >= 1` so mixed-analyzer queries where one field drops stop words
/// (producing 1 token) while another preserves 2+ tokens share a single BM25F saturation.
#[derive(Clone, Debug)]
pub struct Bm25fPhraseFieldSpec {
    pub field: Field,
    /// `(relative_offset, term)` pairs (at least 1 term).
    pub terms: Vec<(usize, Term)>,
    pub weight: f32,
    pub b: f32,
}

/// A BM25F phrase query across one or more fields honoring configured `k1`, per-field
/// `w_f` and `b_f`, per-segment prefix expansion (uncapped for single-token prefixes,
/// up to 50 completions per segment for multi-token positional phrases), and single
/// cross-field saturation even across mixed-analyzer token counts.
#[derive(Clone, Debug)]
pub struct Bm25fPhraseQuery {
    fields: Vec<Bm25fPhraseFieldSpec>,
    mode: Bm25fPhraseMode,
    k1: f32,
    doc_count_term: Option<Term>,
    field_analyzers: Vec<(Field, Option<Analyzer>)>,
    cache: Option<Arc<Bm25fStatsCache>>,
}

impl Bm25fPhraseQuery {
    /// Creates a multi-field BM25F phrase query. Validates that sloppy phrases with 2+
    /// terms do not repeat a word within the same field.
    pub fn new(
        fields: Vec<Bm25fPhraseFieldSpec>,
        mode: Bm25fPhraseMode,
        k1: f32,
        doc_count_term: Option<Term>,
    ) -> Result<Self, String> {
        if let Bm25fPhraseMode::Sloppy(_) = mode {
            for spec in &fields {
                if spec.terms.len() < 2 {
                    continue;
                }
                let mut distinct: Vec<&Term> = spec.terms.iter().map(|(_, t)| t).collect();
                distinct.sort();
                distinct.dedup();
                if distinct.len() < spec.terms.len() {
                    return Err("a phrase with a slop cannot repeat a word".into());
                }
            }
        }
        Ok(Self {
            fields,
            mode,
            k1: k1.max(0.0),
            doc_count_term,
            field_analyzers: Vec::new(),
            cache: None,
        })
    }

    pub(crate) fn with_stats_context(
        mut self,
        cache: Option<Arc<Bm25fStatsCache>>,
        field_analyzers: Vec<(Field, Option<Analyzer>)>,
    ) -> Self {
        self.cache = cache;
        self.field_analyzers = field_analyzers;
        self
    }
}

#[derive(Clone)]
struct PreparedPhraseField {
    field: Field,
    /// Exact terms for `Exact` / `Sloppy` (len >= 1), or head terms `0..n-1` for `Prefix`
    /// (may be empty if the field analyzed to a single prefix token).
    exact_terms: Vec<(i64, Term)>,
    /// For `Prefix`: `(offset, prefix_str)` expanded per segment (uncapped when
    /// `exact_terms` is empty; up to 50 completions per segment for positional phrases).
    prefix_slot: Option<(i64, String)>,
    weight: f32,
    b: f32,
    avgdl: f64,
    norm_lut: Arc<[f64; 256]>,
}

struct Bm25fPhraseWeight {
    fields: Vec<PreparedPhraseField>,
    mode: Bm25fPhraseMode,
    scoring: Option<Bm25fScoring>,
}

impl Query for Bm25fPhraseQuery {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        match scoring {
            EnableScoring::Enabled {
                searcher,
                statistics_provider,
            } => self.build_weighted(searcher, statistics_provider),
            EnableScoring::Disabled { .. } => {
                let mut prepared = Vec::with_capacity(self.fields.len());
                for spec in &self.fields {
                    if spec.terms.is_empty() {
                        continue;
                    }
                    let SplitPhraseSpec {
                        exact_terms,
                        prefix_slot,
                    } = split_phrase_spec(spec, self.mode);
                    prepared.push(PreparedPhraseField {
                        field: spec.field,
                        exact_terms,
                        prefix_slot,
                        weight: spec.weight,
                        b: spec.b,
                        avgdl: 1.0,
                        norm_lut: Arc::new([f64::from(spec.weight); 256]),
                    });
                }
                Ok(Box::new(Bm25fPhraseWeight {
                    fields: prepared,
                    mode: self.mode,
                    scoring: None,
                }))
            }
        }
    }

    fn query_terms<'a>(&'a self, visitor: &mut dyn FnMut(&'a Term, bool)) {
        for spec in &self.fields {
            for (_, t) in &spec.terms {
                visitor(t, true);
            }
        }
    }
}

struct SplitPhraseSpec {
    exact_terms: Vec<(i64, Term)>,
    prefix_slot: Option<(i64, String)>,
}

fn split_phrase_spec(spec: &Bm25fPhraseFieldSpec, mode: Bm25fPhraseMode) -> SplitPhraseSpec {
    match mode {
        Bm25fPhraseMode::Prefix => {
            let (last_off, last_term) = spec.terms.last().unwrap();
            let last_val = last_term.value();
            let prefix_str = last_val.as_str().unwrap_or_default().to_owned();
            let head = spec.terms[..spec.terms.len() - 1]
                .iter()
                .map(|(o, t)| (*o as i64, t.clone()))
                .collect();
            SplitPhraseSpec {
                exact_terms: head,
                prefix_slot: Some((*last_off as i64, prefix_str)),
            }
        }
        _ => SplitPhraseSpec {
            exact_terms: spec
                .terms
                .iter()
                .map(|(o, t)| (*o as i64, t.clone()))
                .collect(),
            prefix_slot: None,
        },
    }
}

impl Bm25fPhraseQuery {
    fn build_weighted(
        &self,
        searcher: &Searcher,
        stats: &dyn Bm25StatisticsProvider,
    ) -> tantivy::Result<Box<dyn Weight>> {
        let (live_docs, physical_docs) = collection_doc_counts(
            searcher,
            stats,
            self.doc_count_term.as_ref(),
            self.cache.as_deref(),
        )?;
        if live_docs == 0 || physical_docs == 0 {
            return Ok(Box::new(Bm25fPhraseWeight {
                fields: Vec::new(),
                mode: self.mode,
                scoring: None,
            }));
        }

        let phys_f64 = physical_docs as f64;
        let mut prepared = Vec::with_capacity(self.fields.len());

        for spec in &self.fields {
            if spec.terms.is_empty() {
                continue;
            }
            let SplitPhraseSpec {
                exact_terms,
                prefix_slot,
            } = split_phrase_spec(spec, self.mode);
            let mut all_exact_present = true;
            for (_, t) in &exact_terms {
                if stats.doc_freq(t)? == 0 {
                    all_exact_present = false;
                    break;
                }
            }
            if !all_exact_present {
                continue;
            }

            let total_tokens = stats.total_num_tokens(spec.field)?;
            let avgdl = if total_tokens == 0 {
                1.0
            } else {
                total_tokens as f64 / phys_f64
            };
            prepared.push(PreparedPhraseField {
                field: spec.field,
                exact_terms,
                prefix_slot,
                weight: spec.weight,
                b: spec.b,
                avgdl,
                norm_lut: build_norm_lut(spec.weight, spec.b, avgdl),
            });
        }

        if prepared.is_empty() {
            return Ok(Box::new(Bm25fPhraseWeight {
                fields: Vec::new(),
                mode: self.mode,
                scoring: None,
            }));
        }

        // Compute phrase IDF as the sum of exact live distinct-entity IDFs across
        // phrase positions (right-aligned for mixed token counts so content tokens align).
        let max_exact_slots = prepared
            .iter()
            .map(|f| f.exact_terms.len())
            .max()
            .unwrap_or(0);
        let mut idf = 0.0f64;
        for rev_slot in 0..max_exact_slots {
            let slot_terms: Vec<&Term> = prepared
                .iter()
                .filter_map(|f| {
                    let len = f.exact_terms.len();
                    (rev_slot < len).then(|| &f.exact_terms[len - 1 - rev_slot].1)
                })
                .collect();
            let df = exact_live_union_doc_freq(
                searcher,
                &slot_terms,
                live_docs,
                &self.field_analyzers,
                self.cache.as_deref(),
            )?;
            if df > 0 {
                idf += bm25_idf(df, live_docs);
            }
        }

        if self.mode == Bm25fPhraseMode::Prefix {
            // Compute live distinct-entity DF for the prefix slot matching each field's
            // expansion policy: uncapped for 1-token prefixes, 50 per segment for
            // multi-token positional phrases.
            let mut prefix_df = 0u64;
            for seg in searcher.segment_readers() {
                let mut seg_terms: Vec<Term> = Vec::new();
                for pf in &prepared {
                    if let Some((_, ref prefix_str)) = pf.prefix_slot {
                        let limit = (!pf.exact_terms.is_empty())
                            .then_some(MAX_PREFIX_EXPANSIONS_PER_SEGMENT);
                        seg_terms.extend(expand_segment_prefix_terms(
                            seg, pf.field, prefix_str, limit,
                        )?);
                    }
                }
                if !seg_terms.is_empty() {
                    let refs: Vec<&Term> = seg_terms.iter().collect();
                    prefix_df = prefix_df.saturating_add(segment_live_union_df(seg, &refs)?);
                }
            }
            let prefix_df = prefix_df.min(live_docs);
            if prefix_df > 0 {
                idf += bm25_idf(prefix_df, live_docs);
            }
        }

        if idf <= 0.0 {
            return Ok(Box::new(Bm25fPhraseWeight {
                fields: Vec::new(),
                mode: self.mode,
                scoring: None,
            }));
        }

        Ok(Box::new(Bm25fPhraseWeight {
            fields: prepared,
            mode: self.mode,
            scoring: Some(Bm25fScoring {
                idf,
                k1: f64::from(self.k1),
                total_docs: live_docs,
                doc_freq: 0,
            }),
        }))
    }
}

enum FieldMatcherKind {
    /// Single exact term (no positions needed; used when a field's analyzer collapsed a
    /// multi-word phrase to 1 token, e.g. by removing stop words).
    SingleTerm(Box<SegmentPostings>),
    /// Single prefix slot expanded per segment with min-heap k-way postings union
    /// (e.g. `"bro"*` or `"the bro"*` after stop-word removal).
    SinglePrefix(Box<PostingsUnion>),
    /// Multi-token exact, sloppy, or prefix phrase requiring position intersection.
    Multi {
        exact: Vec<(i64, SegmentPostings)>,
        prefix_offset: i64,
        prefix_postings: Vec<SegmentPostings>,
        positions: Vec<Vec<u32>>,
        prefix_positions: Vec<u32>,
        tmp_positions: Vec<u32>,
        mode: Bm25fPhraseMode,
    },
}

struct PhraseFieldMatcher {
    field_idx: usize,
    kind: FieldMatcherKind,
    doc: DocId,
    phrase_tf: u32,
    fieldnorms: FieldNormReader,
    norm_lut: Arc<[f64; 256]>,
}

impl PhraseFieldMatcher {
    fn open(
        field_idx: usize,
        pf: &PreparedPhraseField,
        mode: Bm25fPhraseMode,
        scoring_enabled: bool,
        reader: &SegmentReader,
    ) -> tantivy::Result<Option<Self>> {
        let inv = reader.inverted_index(pf.field)?;
        let fieldnorms = if scoring_enabled {
            reader
                .fieldnorms_readers()
                .get_field(pf.field)?
                .unwrap_or_else(|| FieldNormReader::constant(reader.max_doc(), 1))
        } else {
            FieldNormReader::constant(reader.max_doc(), 1)
        };
        let freq_opt = if scoring_enabled {
            IndexRecordOption::WithFreqs
        } else {
            IndexRecordOption::Basic
        };

        // Case 1: single exact term (no prefix)
        if pf.prefix_slot.is_none() && pf.exact_terms.len() == 1 {
            let Some(p) = inv.read_postings(&pf.exact_terms[0].1, freq_opt)? else {
                return Ok(None);
            };
            let doc = p.doc();
            if doc == TERMINATED {
                return Ok(None);
            }
            let phrase_tf = if scoring_enabled { p.term_freq() } else { 1 };
            return Ok(Some(Self {
                field_idx,
                kind: FieldMatcherKind::SingleTerm(Box::new(p)),
                doc,
                phrase_tf,
                fieldnorms,
                norm_lut: pf.norm_lut.clone(),
            }));
        }

        // Case 2: single prefix slot (no head exact terms -> full prefix coverage via min-heap union)
        if pf.exact_terms.is_empty()
            && let Some((_, ref prefix_str)) = pf.prefix_slot
        {
            let terms = expand_segment_prefix_terms(reader, pf.field, prefix_str, None)?;
            let mut ps = Vec::with_capacity(terms.len());
            for t in &terms {
                if let Some(p) = inv.read_postings(t, freq_opt)?
                    && p.doc() != TERMINATED
                {
                    ps.push(p);
                }
            }
            let Some(union) = PostingsUnion::new(ps) else {
                return Ok(None);
            };
            let doc = union.doc();
            let phrase_tf = if scoring_enabled {
                union.term_freq()
            } else {
                1
            };
            return Ok(Some(Self {
                field_idx,
                kind: FieldMatcherKind::SinglePrefix(Box::new(union)),
                doc,
                phrase_tf,
                fieldnorms,
                norm_lut: pf.norm_lut.clone(),
            }));
        }

        // Case 3: multi-token exact, sloppy, or prefix phrase
        let mut exact = Vec::with_capacity(pf.exact_terms.len());
        for (off, term) in &pf.exact_terms {
            match inv.read_postings(term, IndexRecordOption::WithFreqsAndPositions)? {
                Some(p) if p.doc() != TERMINATED => exact.push((*off, p)),
                _ => return Ok(None),
            }
        }
        let (prefix_offset, prefix_postings) = match &pf.prefix_slot {
            Some((off, prefix_str)) => {
                let terms = expand_segment_prefix_terms(
                    reader,
                    pf.field,
                    prefix_str,
                    Some(MAX_PREFIX_EXPANSIONS_PER_SEGMENT),
                )?;
                let mut ps = Vec::with_capacity(terms.len());
                for t in &terms {
                    if let Some(p) =
                        inv.read_postings(t, IndexRecordOption::WithFreqsAndPositions)?
                        && p.doc() != TERMINATED
                    {
                        ps.push(p);
                    }
                }
                if ps.is_empty() {
                    return Ok(None);
                }
                (*off, ps)
            }
            None => (0, Vec::new()),
        };

        let start = exact[0].1.doc();
        let mut m = Self {
            field_idx,
            kind: FieldMatcherKind::Multi {
                positions: vec![Vec::new(); exact.len()],
                exact,
                prefix_offset,
                prefix_postings,
                prefix_positions: Vec::new(),
                tmp_positions: Vec::new(),
                mode,
            },
            doc: 0,
            phrase_tf: 0,
            fieldnorms,
            norm_lut: pf.norm_lut.clone(),
        };
        m.doc = m.settle_multi(start);
        Ok((m.doc != TERMINATED).then_some(m))
    }

    fn settle_multi(&mut self, mut target: DocId) -> DocId {
        let FieldMatcherKind::Multi {
            exact,
            prefix_offset,
            prefix_postings,
            positions,
            prefix_positions,
            tmp_positions,
            mode,
        } = &mut self.kind
        else {
            unreachable!();
        };
        loop {
            'all: loop {
                if target == TERMINATED {
                    return TERMINATED;
                }
                for (_, p) in exact.iter_mut() {
                    let d = if p.doc() < target {
                        p.seek(target)
                    } else {
                        p.doc()
                    };
                    if d > target {
                        target = d;
                        continue 'all;
                    }
                }
                if !prefix_postings.is_empty() {
                    let mut min_prefix = TERMINATED;
                    for p in prefix_postings.iter_mut() {
                        let d = if p.doc() < target {
                            p.seek(target)
                        } else {
                            p.doc()
                        };
                        if d < min_prefix {
                            min_prefix = d;
                        }
                    }
                    if min_prefix > target {
                        target = min_prefix;
                        continue 'all;
                    }
                }
                break;
            }
            for ((_, p), out) in exact.iter_mut().zip(positions.iter_mut()) {
                p.positions(out);
            }
            let count = match *mode {
                Bm25fPhraseMode::Exact => count_exact_matches(exact, positions, None),
                Bm25fPhraseMode::Prefix => {
                    prefix_positions.clear();
                    for p in prefix_postings.iter_mut() {
                        if p.doc() == target {
                            p.positions(tmp_positions);
                            prefix_positions.extend_from_slice(tmp_positions);
                        }
                    }
                    prefix_positions.sort_unstable();
                    prefix_positions.dedup();
                    if prefix_positions.is_empty() {
                        0
                    } else {
                        count_exact_matches(
                            exact,
                            positions,
                            Some((*prefix_offset, prefix_positions.as_slice())),
                        )
                    }
                }
                Bm25fPhraseMode::Sloppy(slop) => {
                    u32::from(within_slop(exact, positions, i64::from(slop)))
                }
            };
            if count > 0 {
                self.phrase_tf = count;
                return target;
            }
            target = exact[0].1.advance();
        }
    }

    fn advance(&mut self, scoring_enabled: bool) -> DocId {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        match &mut self.kind {
            FieldMatcherKind::SingleTerm(p) => {
                self.doc = p.advance();
                if self.doc != TERMINATED && scoring_enabled {
                    self.phrase_tf = p.term_freq();
                }
                self.doc
            }
            FieldMatcherKind::SinglePrefix(union) => {
                self.doc = union.advance();
                if self.doc != TERMINATED && scoring_enabled {
                    self.phrase_tf = union.term_freq();
                }
                self.doc
            }
            FieldMatcherKind::Multi { exact, .. } => {
                let next = exact[0].1.advance();
                self.doc = self.settle_multi(next);
                self.doc
            }
        }
    }

    fn seek(&mut self, target: DocId, scoring_enabled: bool) -> DocId {
        if target <= self.doc {
            return self.doc;
        }
        match &mut self.kind {
            FieldMatcherKind::SingleTerm(p) => {
                self.doc = p.seek(target);
                if self.doc != TERMINATED && scoring_enabled {
                    self.phrase_tf = p.term_freq();
                }
                self.doc
            }
            FieldMatcherKind::SinglePrefix(union) => {
                self.doc = union.seek(target);
                if self.doc != TERMINATED && scoring_enabled {
                    self.phrase_tf = union.term_freq();
                }
                self.doc
            }
            FieldMatcherKind::Multi { .. } => {
                self.doc = self.settle_multi(target);
                self.doc
            }
        }
    }

    fn size_hint(&self) -> u32 {
        match &self.kind {
            FieldMatcherKind::SingleTerm(p) => p.size_hint(),
            FieldMatcherKind::SinglePrefix(union) => union.size_hint(),
            FieldMatcherKind::Multi { exact, .. } => {
                exact.iter().map(|(_, p)| p.size_hint()).min().unwrap_or(0)
            }
        }
    }
}

fn count_exact_matches(
    exact: &[(i64, SegmentPostings)],
    positions: &[Vec<u32>],
    prefix_slot: Option<(i64, &[u32])>,
) -> u32 {
    let mut count = 0u32;
    let first_off = exact[0].0;
    for &p0 in &positions[0] {
        let base = i64::from(p0) - first_off;
        let mut matched = true;
        for idx in 1..exact.len() {
            let want = base + exact[idx].0;
            if want < 0 || positions[idx].binary_search(&(want as u32)).is_err() {
                matched = false;
                break;
            }
        }
        if matched && let Some((pref_off, pref_pos)) = prefix_slot {
            let want = base + pref_off;
            if want < 0 || pref_pos.binary_search(&(want as u32)).is_err() {
                matched = false;
            }
        }
        if matched {
            count = count.saturating_add(1);
        }
    }
    count
}

fn within_slop(exact: &[(i64, SegmentPostings)], positions: &[Vec<u32>], slop: i64) -> bool {
    let pos = |i: usize, k: usize| i64::from(positions[i][k]) - exact[i].0;
    let mut at = vec![0usize; exact.len()];
    let mut max = (0..at.len()).map(|i| pos(i, 0)).max().unwrap_or(0);
    loop {
        let (low, min) = (0..at.len())
            .map(|i| (i, pos(i, at[i])))
            .min_by_key(|&(_, p)| p)
            .unwrap();
        if max - min <= slop {
            return true;
        }
        at[low] += 1;
        if at[low] == positions[low].len() {
            return false;
        }
        max = max.max(pos(low, at[low]));
    }
}

struct Bm25fPhraseScorer {
    matchers: Vec<PhraseFieldMatcher>,
    doc: DocId,
    idf: f64,
    boost: f64,
    k1: f64,
    scoring_enabled: bool,
}

impl Bm25fPhraseWeight {
    fn open_scorer(
        &self,
        reader: &SegmentReader,
        boost: Score,
    ) -> tantivy::Result<Option<Bm25fPhraseScorer>> {
        if self.fields.is_empty() {
            return Ok(None);
        }
        let scoring_enabled = self.scoring.is_some();
        let mut matchers = Vec::new();
        for (field_idx, pf) in self.fields.iter().enumerate() {
            if let Some(m) =
                PhraseFieldMatcher::open(field_idx, pf, self.mode, scoring_enabled, reader)?
            {
                matchers.push(m);
            }
        }
        if matchers.is_empty() {
            return Ok(None);
        }
        let doc = matchers.iter().map(|m| m.doc).min().unwrap_or(TERMINATED);
        let (idf, k1) = match &self.scoring {
            Some(s) => (s.idf, s.k1),
            None => (1.0, 0.0),
        };
        Ok(Some(Bm25fPhraseScorer {
            matchers,
            doc,
            idf,
            boost: f64::from(boost),
            k1,
            scoring_enabled,
        }))
    }
}

impl Weight for Bm25fPhraseWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        Ok(match self.open_scorer(reader, boost)? {
            Some(s) => Box::new(s),
            None => Box::new(EmptyScorer),
        })
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        let mut scorer = self.open_scorer(reader, 1.0)?.ok_or_else(|| {
            tantivy::TantivyError::InvalidArgument(format!("doc {doc} does not match"))
        })?;
        if scorer.seek(doc) != doc {
            return Err(tantivy::TantivyError::InvalidArgument(format!(
                "doc {doc} does not match"
            )));
        }
        let score = scorer.score();
        let Some(s) = &self.scoring else {
            return Ok(Explanation::new("BM25F phrase (unscored)", score));
        };
        let mut explanation = Explanation::new_with_string(
            format!(
                "BM25F phrase({:?}, k1={}, idf={:.4}, N={})",
                self.mode, s.k1, s.idf, s.total_docs
            ),
            score,
        );
        for m in &scorer.matchers {
            if m.doc == doc {
                let pf = &self.fields[m.field_idx];
                let tf = f64::from(m.phrase_tf);
                let fn_id = m.fieldnorms.fieldnorm_id(doc);
                let dl = FieldNormReader::id_to_fieldnorm(fn_id);
                let contrib = (tf * m.norm_lut[fn_id as usize]).min(f64::from(f32::MAX)) as Score;
                explanation.add_detail(Explanation::new_with_string(
                    format!(
                        "field {:?}: phrase_tf={tf}, dl={dl}, avgdl={:.2}, w={}, b={}",
                        pf.field, pf.avgdl, pf.weight, pf.b
                    ),
                    contrib,
                ));
            }
        }
        Ok(explanation)
    }
}

impl DocSet for Bm25fPhraseScorer {
    fn advance(&mut self) -> DocId {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        let cur = self.doc;
        let scoring_enabled = self.scoring_enabled;
        let mut min_doc = TERMINATED;
        for m in &mut self.matchers {
            let d = if m.doc == cur {
                m.advance(scoring_enabled)
            } else {
                m.doc
            };
            if d < min_doc {
                min_doc = d;
            }
        }
        self.doc = min_doc;
        min_doc
    }

    fn seek(&mut self, target: DocId) -> DocId {
        if target <= self.doc {
            return self.doc;
        }
        let scoring_enabled = self.scoring_enabled;
        let mut min_doc = TERMINATED;
        for m in &mut self.matchers {
            let d = if m.doc < target {
                m.seek(target, scoring_enabled)
            } else {
                m.doc
            };
            if d < min_doc {
                min_doc = d;
            }
        }
        self.doc = min_doc;
        min_doc
    }

    fn doc(&self) -> DocId {
        self.doc
    }

    fn size_hint(&self) -> u32 {
        self.matchers
            .iter()
            .map(PhraseFieldMatcher::size_hint)
            .max()
            .unwrap_or(0)
    }
}

impl Scorer for Bm25fPhraseScorer {
    fn score(&mut self) -> Score {
        if !self.scoring_enabled {
            return 1.0;
        }
        let doc = self.doc;
        let mut pseudo_tf = 0.0f64;
        for m in &self.matchers {
            if m.doc == doc {
                let tf = f64::from(m.phrase_tf);
                let fn_id = m.fieldnorms.fieldnorm_id(doc) as usize;
                pseudo_tf += tf * m.norm_lut[fn_id];
            }
        }
        bm25f_score(self.idf, self.boost, self.k1, pseudo_tf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tantivy::schema::{Schema, TEXT};
    use tantivy::{Index, TantivyDocument};

    #[test]
    fn directed_fp_upper_bounds_strictly_enclose_any_summation_order() {
        // Adversarial f64 values where `(a + b) + c > (c + a) + b`.
        let vals_f64 = [
            [1e-16_f64, 1e-16, 1.0, 0.0],
            [
                1.0,
                f64::EPSILON * 0.6,
                f64::EPSILON * 0.6,
                f64::EPSILON * 0.6,
            ],
            [1e-308, 1e-308, 1e-307, 1e-100],
            [f64::MAX * 0.4, f64::MAX * 0.4, f64::MAX * 0.4, 1.0],
        ];
        for arr in vals_f64 {
            let exact_orders = [
                ((arr[0] + arr[1]) + arr[2]) + arr[3],
                ((arr[3] + arr[2]) + arr[1]) + arr[0],
                (arr[0] + arr[2]) + (arr[1] + arr[3]),
                ((arr[1] + arr[3]) + arr[0]) + arr[2],
            ];
            let max_exact = exact_orders.into_iter().fold(0.0f64, f64::max);
            // Compute upper bound in reverse order (worst case for naive summation).
            let mut acc = 0.0f64;
            for &v in arr.iter().rev() {
                acc = add_f64_up(acc, v);
            }
            let upper = bump_f64_up(acc, (arr.len() - 1) as u64);
            assert!(
                upper >= max_exact,
                "f64 upper {upper:e} failed to enclose exact {max_exact:e} for {arr:?}"
            );
        }

        // Adversarial f32 values where clause-order permutations differ in ULPs.
        let vals_f32 = [
            [1e-7_f32, 1e-7, 1.0, 0.0],
            [
                1.0,
                f32::EPSILON * 0.6,
                f32::EPSILON * 0.6,
                f32::EPSILON * 0.6,
            ],
            [f32::MIN_POSITIVE, f32::MIN_POSITIVE, 1e-38, 1.0],
            [f32::MAX * 0.4, f32::MAX * 0.4, f32::MAX * 0.4, 1.0],
        ];
        for arr in vals_f32 {
            let exact_orders = [
                ((arr[0] + arr[1]) + arr[2]) + arr[3],
                ((arr[3] + arr[2]) + arr[1]) + arr[0],
                (arr[0] + arr[2]) + (arr[1] + arr[3]),
                ((arr[1] + arr[3]) + arr[0]) + arr[2],
            ];
            let max_exact = exact_orders.into_iter().fold(0.0f32, f32::max);
            let mut acc = 0.0f32;
            for &v in arr.iter().rev() {
                acc = add_f32_up(acc, v);
            }
            let upper = bump_f32_up(acc, (arr.len() - 1) as u32);
            assert!(
                upper >= max_exact,
                "f32 upper {upper:e} failed to enclose exact {max_exact:e} for {arr:?}"
            );
        }
    }

    #[test]
    fn segment_live_union_df_matches_ground_truth_across_skew_overlap_and_deletes() {
        let mut sb = Schema::builder();
        let f_id = sb.add_u64_field("id", tantivy::schema::INDEXED);
        let f_a = sb.add_text_field("a", TEXT);
        let f_b = sb.add_text_field("b", TEXT);
        let f_c = sb.add_text_field("c", TEXT);
        let schema = sb.build();
        let index = Index::create_in_ram(schema);
        let mut writer = index.writer_with_num_threads(1, 15_000_000).unwrap();

        // 500 docs with heavily skewed DFs across a (15 docs), b (30 docs), c (420 docs)
        // to exercise both 2-way and 3-way inclusion-exclusion and 2-pointer merges.
        let mut set_a = FxHashSet::default();
        let mut set_b = FxHashSet::default();
        let mut set_c = FxHashSet::default();
        for i in 0..500u64 {
            let mut doc = TantivyDocument::default();
            doc.add_u64(f_id, i);
            if i % 33 == 0 {
                doc.add_text(f_a, "fox");
                set_a.insert(i);
            }
            if i % 17 == 0 {
                doc.add_text(f_b, "fox");
                set_b.insert(i);
            }
            if i < 420 {
                doc.add_text(f_c, "fox");
                set_c.insert(i);
            }
            writer.add_document(doc).unwrap();
        }
        writer.commit().unwrap();

        let reader = index.reader().unwrap();
        let searcher = reader.searcher();
        let ta = Term::from_field_text(f_a, "fox");
        let tb = Term::from_field_text(f_b, "fox");
        let tc = Term::from_field_text(f_c, "fox");

        let union_count = |sets: &[&FxHashSet<u64>]| -> u64 {
            let mut u = FxHashSet::default();
            for s in sets {
                u.extend(s.iter().copied());
            }
            u.len() as u64
        };

        let check_all =
            |s: &Searcher, sa: &FxHashSet<u64>, sb: &FxHashSet<u64>, sc: &FxHashSet<u64>| {
                let total = s.num_docs();
                assert_eq!(
                    exact_live_union_doc_freq(s, &[&ta, &tc], total, &[], None).unwrap(),
                    union_count(&[sa, sc])
                );
                assert_eq!(
                    exact_live_union_doc_freq(s, &[&ta, &tb], total, &[], None).unwrap(),
                    union_count(&[sa, sb])
                );
                assert_eq!(
                    exact_live_union_doc_freq(s, &[&ta, &tb, &tc], total, &[], None).unwrap(),
                    union_count(&[sa, sb, sc])
                );
                // Duplicate term in input must still yield exact union DF.
                assert_eq!(
                    exact_live_union_doc_freq(s, &[&ta, &ta], total, &[], None).unwrap(),
                    sa.len() as u64
                );
            };

        check_all(&searcher, &set_a, &set_b, &set_c);

        // Delete a subset of docs and verify exact live union DF with `alive_bitset`.
        for del in (0..500u64).step_by(5) {
            writer.delete_term(Term::from_field_u64(f_id, del));
            set_a.remove(&del);
            set_b.remove(&del);
            set_c.remove(&del);
        }
        writer.commit().unwrap();
        reader.reload().unwrap();
        check_all(&reader.searcher(), &set_a, &set_b, &set_c);
    }
}
