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

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;
use tantivy::fieldnorm::FieldNormReader;
use tantivy::postings::{Postings, SegmentPostings};
use tantivy::query::{
    Bm25StatisticsProvider, EmptyScorer, EnableScoring, Explanation, Query, Scorer, Weight,
};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::{DocId, DocSet, Score, Searcher, SegmentReader, TERMINATED, Term};

/// Maximum prefix term expansions per segment per field in a [`Bm25fPhraseQuery`] prefix
/// slot, matching Tantivy's `PhrasePrefixQuery` per-segment bound.
const MAX_PREFIX_EXPANSIONS_PER_SEGMENT: usize = 50;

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
}

impl Bm25fTermQuery {
    /// Creates a new BM25F term query over `fields` with saturation parameter `k1`.
    pub fn new(fields: Vec<Bm25fFieldSpec>, k1: f32, doc_count_term: Option<Term>) -> Self {
        Self {
            fields,
            k1: k1.max(0.0),
            doc_count_term,
        }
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
) -> tantivy::Result<(u64, u64)> {
    let Some(marker) = doc_count_term else {
        let live = searcher.num_docs();
        let physical = stats.total_num_docs()?;
        return Ok((live, physical));
    };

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
    if alive.is_none() {
        let mut single_df: Option<u64> = None;
        let mut active = 0usize;
        for term in terms {
            let df = seg.inverted_index(term.field())?.doc_freq(term)?;
            if df > 0 {
                active += 1;
                if active == 1 {
                    single_df = Some(u64::from(df));
                } else {
                    single_df = None;
                }
            }
        }
        if active == 0 {
            return Ok(0);
        }
        if let Some(df) = single_df {
            return Ok(df);
        }
    }

    let mut postings: Vec<SegmentPostings> = Vec::with_capacity(terms.len());
    for term in terms {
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
/// across all segments of `searcher`, using O(`terms.len()`) memory and zero bitsets.
fn exact_live_union_doc_freq(
    searcher: &Searcher,
    terms: &[&Term],
    live_total_docs: u64,
) -> tantivy::Result<u64> {
    if terms.is_empty() || live_total_docs == 0 {
        return Ok(0);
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
}

struct Bm25fScoring {
    idf: f64,
    k1: f64,
    total_docs: u64,
    doc_freq: u64,
}

struct Bm25fTermWeight {
    fields: Vec<PreparedField>,
    scoring: Option<Bm25fScoring>,
}

impl Query for Bm25fTermQuery {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        match scoring {
            EnableScoring::Enabled {
                searcher,
                statistics_provider,
            } => self.build_weighted(searcher, statistics_provider),
            EnableScoring::Disabled { .. } => {
                let fields = self
                    .fields
                    .iter()
                    .filter(|f| !f.terms.is_empty())
                    .map(|f| PreparedField {
                        field: f.field,
                        terms: f.terms.clone(),
                        weight: f.weight,
                        b: f.b,
                        avgdl: 1.0,
                        norm_lut: Arc::new([f64::from(f.weight); 256]),
                    })
                    .collect();
                Ok(Box::new(Bm25fTermWeight {
                    fields,
                    scoring: None,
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
    fn build_weighted(
        &self,
        searcher: &Searcher,
        stats: &dyn Bm25StatisticsProvider,
    ) -> tantivy::Result<Box<dyn Weight>> {
        let (live_docs, physical_docs) =
            collection_doc_counts(searcher, stats, self.doc_count_term.as_ref())?;
        if live_docs == 0 || physical_docs == 0 {
            return Ok(Box::new(Bm25fTermWeight {
                fields: Vec::new(),
                scoring: None,
            }));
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
                prepared.push(PreparedField {
                    field: spec.field,
                    terms: active_terms,
                    weight: spec.weight,
                    b: spec.b,
                    avgdl,
                    norm_lut: build_norm_lut(spec.weight, spec.b, avgdl),
                });
            }
        }

        if prepared.is_empty() {
            return Ok(Box::new(Bm25fTermWeight {
                fields: Vec::new(),
                scoring: None,
            }));
        }

        let all_terms: Vec<&Term> = prepared.iter().flat_map(|f| f.terms.iter()).collect();
        let doc_freq = exact_live_union_doc_freq(searcher, &all_terms, live_docs)?;
        if doc_freq == 0 {
            return Ok(Box::new(Bm25fTermWeight {
                fields: Vec::new(),
                scoring: None,
            }));
        }
        let idf = bm25_idf(doc_freq, live_docs);

        Ok(Box::new(Bm25fTermWeight {
            fields: prepared,
            scoring: Some(Bm25fScoring {
                idf,
                k1: f64::from(self.k1),
                total_docs: live_docs,
                doc_freq,
            }),
        }))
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
            boost: f64::from(boost),
            k1,
            scoring_enabled,
        }))
    }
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
        })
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
        let (live_docs, physical_docs) =
            collection_doc_counts(searcher, stats, self.doc_count_term.as_ref())?;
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
            let df = exact_live_union_doc_freq(searcher, &slot_terms, live_docs)?;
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
