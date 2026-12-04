//! BM25F (field-weighted BM25) queries, weights, and streaming scorers for Tantivy.
//!
//! Both single-term ([`Bm25fTermQuery`]) and multi-token phrase ([`Bm25fPhraseQuery`])
//! queries combine length-normalized, field-weighted term frequencies into a single
//! pseudo-frequency before applying `k1` saturation and a single document-level IDF:
//!
//! ```text
//! pseudo_tf(q, d) = sum_{f in F} (w_f * tf_{q,d,f}) / ((1 - b_f) + b_f * dl_{d,f} / avgdl_f)
//! score(q, d)     = IDF(q) * (k1 + 1) / (1 + k1 / pseudo_tf)
//! ```
//!
//! * **Exact distinct-entity DF:** Multi-field IDF uses the exact number of distinct
//!   documents matching in at least one searched field, computed via a zero-allocation
//!   k-way merge over `Basic` postings (with an O(1) fast path when a single field/term
//!   matches), avoiding independence-assumption rarity inversions on correlated corpora.
//! * **Numerical stability:** All intermediate calculations use `f64` and the
//!   `(k1 + 1) / (1 + k1 / pseudo_tf)` form so extreme finite weights or `k1` values can
//!   never overflow into `Infinity / Infinity = NaN`.
//! * **Performance:** Per-field length normalization factors are precomputed into a
//!   256-entry `f64` lookup table indexed by Tantivy's `fieldnorm_id`.

use std::sync::Arc;
use tantivy::fieldnorm::FieldNormReader;
use tantivy::postings::{Postings, SegmentPostings};
use tantivy::query::{
    Bm25StatisticsProvider, EmptyScorer, EnableScoring, Explanation, Query, Scorer, Weight,
};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::{DocId, DocSet, Score, Searcher, SegmentReader, TERMINATED, Term};

/// Maximum prefix term expansions per field in a [`Bm25fPhraseQuery`] prefix slot,
/// matching Tantivy's `PhrasePrefixQuery` default bound.
const MAX_PREFIX_EXPANSIONS: usize = 50;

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
    /// Optional marker term whose document frequency gives the entity collection size `N`
    /// (e.g. `_doc_kind = "entity"` when entity documents share an index with per-quad
    /// documents). When `None`, `total_num_docs()` is used.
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

/// Computes the exact number of distinct documents containing at least one of `terms`
/// across all segments of `searcher`, using O(`terms.len()`) memory and zero bitsets.
fn exact_union_doc_freq(
    searcher: &Searcher,
    stats: &dyn Bm25StatisticsProvider,
    terms: &[&Term],
    total_docs: u64,
) -> tantivy::Result<u64> {
    if terms.is_empty() || total_docs == 0 {
        return Ok(0);
    }
    if terms.len() == 1 {
        return Ok(stats.doc_freq(terms[0])?.min(total_docs));
    }

    let mut total = 0u64;
    let mut postings: Vec<SegmentPostings> = Vec::with_capacity(terms.len());
    for seg in searcher.segment_readers() {
        postings.clear();
        let mut single_df: Option<u64> = None;
        let mut active_in_seg = 0usize;
        for term in terms {
            let inv = seg.inverted_index(term.field())?;
            let df = inv.doc_freq(term)?;
            if df > 0 {
                active_in_seg += 1;
                if active_in_seg == 1 {
                    single_df = Some(u64::from(df));
                } else {
                    single_df = None;
                }
            }
        }
        if active_in_seg == 0 {
            continue;
        }
        if let Some(df) = single_df {
            total = total.saturating_add(df);
            continue;
        }
        for term in terms {
            let inv = seg.inverted_index(term.field())?;
            if let Some(p) = inv.read_postings(term, IndexRecordOption::Basic)?
                && p.doc() != TERMINATED
            {
                postings.push(p);
            }
        }
        let mut cur = postings.iter().map(DocSet::doc).min().unwrap_or(TERMINATED);
        while cur != TERMINATED {
            total = total.saturating_add(1);
            let mut next_min = TERMINATED;
            for p in &mut postings {
                let d = if p.doc() == cur { p.advance() } else { p.doc() };
                if d < next_min {
                    next_min = d;
                }
            }
            cur = next_min;
        }
    }
    Ok(total.min(total_docs))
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
        let total_docs = match &self.doc_count_term {
            Some(marker) => stats.doc_freq(marker)?,
            None => stats.total_num_docs()?,
        };
        if total_docs == 0 {
            return Ok(Box::new(Bm25fTermWeight {
                fields: Vec::new(),
                scoring: None,
            }));
        }

        let n_f64 = total_docs as f64;
        let mut prepared = Vec::with_capacity(self.fields.len());

        for spec in &self.fields {
            if spec.terms.is_empty() {
                continue;
            }
            let total_tokens = stats.total_num_tokens(spec.field)?;
            let avgdl = if total_tokens == 0 {
                1.0
            } else {
                total_tokens as f64 / n_f64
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
        let doc_freq = exact_union_doc_freq(searcher, stats, &all_terms, total_docs)?;
        if doc_freq == 0 {
            return Ok(Box::new(Bm25fTermWeight {
                fields: Vec::new(),
                scoring: None,
            }));
        }
        let idf = bm25_idf(doc_freq, total_docs);

        Ok(Box::new(Bm25fTermWeight {
            fields: prepared,
            scoring: Some(Bm25fScoring {
                idf,
                k1: f64::from(self.k1),
                total_docs,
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
    /// Phrase prefix (`"quick bro"*`): final term matches any token sharing its prefix.
    Prefix,
}

/// Per-field specification inside a [`Bm25fPhraseQuery`].
#[derive(Clone, Debug)]
pub struct Bm25fPhraseFieldSpec {
    pub field: Field,
    /// `(relative_offset, term)` pairs (at least 2 terms).
    pub terms: Vec<(usize, Term)>,
    pub weight: f32,
    pub b: f32,
}

/// A BM25F phrase query across one or more fields honoring configured `k1`, per-field
/// `w_f` and `b_f`, and single cross-field saturation for exact, sloppy, and prefix
/// multi-token phrases.
#[derive(Clone, Debug)]
pub struct Bm25fPhraseQuery {
    fields: Vec<Bm25fPhraseFieldSpec>,
    mode: Bm25fPhraseMode,
    k1: f32,
    doc_count_term: Option<Term>,
}

impl Bm25fPhraseQuery {
    /// Creates a multi-field BM25F phrase query. Validates that sloppy phrases do not
    /// repeat a word within the same field.
    pub fn new(
        fields: Vec<Bm25fPhraseFieldSpec>,
        mode: Bm25fPhraseMode,
        k1: f32,
        doc_count_term: Option<Term>,
    ) -> Result<Self, String> {
        if let Bm25fPhraseMode::Sloppy(_) = mode {
            for spec in &fields {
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
    /// Exact terms for `Exact` / `Sloppy`, or the first `n - 1` terms for `Prefix`.
    exact_terms: Vec<(i64, Term)>,
    /// For `Prefix`: `(offset, expanded_terms)` of the trailing prefix slot.
    prefix_slot: Option<(i64, Vec<Term>)>,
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

/// Expands up to [`MAX_PREFIX_EXPANSIONS`] terms starting with `prefix` in `field` across
/// all segments of `searcher`.
fn expand_prefix_terms(
    searcher: &Searcher,
    field: Field,
    prefix: &str,
) -> tantivy::Result<Vec<Term>> {
    let mut found: Vec<String> = Vec::new();
    let prefix_bytes = prefix.as_bytes();
    for seg in searcher.segment_readers() {
        let inv = seg.inverted_index(field)?;
        let mut stream = inv.terms().range().ge(prefix_bytes).into_stream()?;
        while stream.advance() {
            let key = stream.key();
            if !key.starts_with(prefix_bytes) {
                break;
            }
            let Ok(word) = std::str::from_utf8(key) else {
                continue;
            };
            if let Err(pos) = found.binary_search_by(|s| s.as_str().cmp(word)) {
                if found.len() < MAX_PREFIX_EXPANSIONS {
                    found.insert(pos, word.to_owned());
                } else {
                    break;
                }
            }
        }
    }
    Ok(found
        .into_iter()
        .map(|w| Term::from_field_text(field, &w))
        .collect())
}

impl Query for Bm25fPhraseQuery {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        match scoring {
            EnableScoring::Enabled {
                searcher,
                statistics_provider,
            } => self.build_weighted(searcher, statistics_provider),
            EnableScoring::Disabled { searcher_opt, .. } => {
                let mut prepared = Vec::with_capacity(self.fields.len());
                for spec in &self.fields {
                    if spec.terms.len() < 2 {
                        continue;
                    }
                    let (exact_terms, prefix_slot) = match self.mode {
                        Bm25fPhraseMode::Prefix => {
                            let (last_off, last_term) = spec.terms.last().unwrap();
                            let last_val = last_term.value();
                            let prefix_str = last_val.as_str().unwrap_or_default();
                            let expanded = match searcher_opt {
                                Some(s) => expand_prefix_terms(s, spec.field, prefix_str)?,
                                None => vec![last_term.clone()],
                            };
                            if expanded.is_empty() {
                                continue;
                            }
                            let head = spec.terms[..spec.terms.len() - 1]
                                .iter()
                                .map(|(o, t)| (*o as i64, t.clone()))
                                .collect();
                            (head, Some((*last_off as i64, expanded)))
                        }
                        _ => (
                            spec.terms
                                .iter()
                                .map(|(o, t)| (*o as i64, t.clone()))
                                .collect(),
                            None,
                        ),
                    };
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

impl Bm25fPhraseQuery {
    fn build_weighted(
        &self,
        searcher: &Searcher,
        stats: &dyn Bm25StatisticsProvider,
    ) -> tantivy::Result<Box<dyn Weight>> {
        let total_docs = match &self.doc_count_term {
            Some(marker) => stats.doc_freq(marker)?,
            None => stats.total_num_docs()?,
        };
        if total_docs == 0 {
            return Ok(Box::new(Bm25fPhraseWeight {
                fields: Vec::new(),
                mode: self.mode,
                scoring: None,
            }));
        }

        let n_f64 = total_docs as f64;
        let mut prepared = Vec::with_capacity(self.fields.len());

        for spec in &self.fields {
            if spec.terms.len() < 2 {
                continue;
            }
            let (exact_terms, prefix_slot) = match self.mode {
                Bm25fPhraseMode::Prefix => {
                    let head = &spec.terms[..spec.terms.len() - 1];
                    let mut all_present = true;
                    for (_, t) in head {
                        if stats.doc_freq(t)? == 0 {
                            all_present = false;
                            break;
                        }
                    }
                    if !all_present {
                        continue;
                    }
                    let (last_off, last_term) = spec.terms.last().unwrap();
                    let last_val = last_term.value();
                    let prefix_str = last_val.as_str().unwrap_or_default();
                    let expanded = expand_prefix_terms(searcher, spec.field, prefix_str)?;
                    if expanded.is_empty() {
                        continue;
                    }
                    (
                        head.iter().map(|(o, t)| (*o as i64, t.clone())).collect(),
                        Some((*last_off as i64, expanded)),
                    )
                }
                _ => {
                    let mut all_present = true;
                    for (_, t) in &spec.terms {
                        if stats.doc_freq(t)? == 0 {
                            all_present = false;
                            break;
                        }
                    }
                    if !all_present {
                        continue;
                    }
                    (
                        spec.terms
                            .iter()
                            .map(|(o, t)| (*o as i64, t.clone()))
                            .collect(),
                        None,
                    )
                }
            };

            let total_tokens = stats.total_num_tokens(spec.field)?;
            let avgdl = if total_tokens == 0 {
                1.0
            } else {
                total_tokens as f64 / n_f64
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

        // Compute phrase IDF as the sum of exact distinct-entity IDFs across phrase
        // positions (matching Tantivy's `Bm25Weight::for_terms` additive phrase IDF).
        let max_exact_slots = prepared
            .iter()
            .map(|f| f.exact_terms.len())
            .max()
            .unwrap_or(0);
        let mut idf = 0.0f64;
        for slot in 0..max_exact_slots {
            let slot_terms: Vec<&Term> = prepared
                .iter()
                .filter_map(|f| f.exact_terms.get(slot).map(|(_, t)| t))
                .collect();
            let df = exact_union_doc_freq(searcher, stats, &slot_terms, total_docs)?;
            if df > 0 {
                idf += bm25_idf(df, total_docs);
            }
        }
        if self.mode == Bm25fPhraseMode::Prefix {
            let prefix_terms: Vec<&Term> = prepared
                .iter()
                .filter_map(|f| f.prefix_slot.as_ref())
                .flat_map(|(_, ts)| ts.iter())
                .collect();
            let df = exact_union_doc_freq(searcher, stats, &prefix_terms, total_docs)?;
            if df > 0 {
                idf += bm25_idf(df, total_docs);
            }
        }

        Ok(Box::new(Bm25fPhraseWeight {
            fields: prepared,
            mode: self.mode,
            scoring: Some(Bm25fScoring {
                idf,
                k1: f64::from(self.k1),
                total_docs,
                doc_freq: 0,
            }),
        }))
    }
}

struct PhraseFieldMatcher {
    field_idx: usize,
    exact: Vec<(i64, SegmentPostings)>,
    prefix_offset: i64,
    prefix_postings: Vec<SegmentPostings>,
    positions: Vec<Vec<u32>>,
    prefix_positions: Vec<u32>,
    tmp_positions: Vec<u32>,
    mode: Bm25fPhraseMode,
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
        let mut exact = Vec::with_capacity(pf.exact_terms.len());
        for (off, term) in &pf.exact_terms {
            match inv.read_postings(term, IndexRecordOption::WithFreqsAndPositions)? {
                Some(p) if p.doc() != TERMINATED => exact.push((*off, p)),
                _ => return Ok(None),
            }
        }
        let (prefix_offset, prefix_postings) = match &pf.prefix_slot {
            Some((off, terms)) => {
                let mut ps = Vec::new();
                for t in terms {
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
        let fieldnorms = if scoring_enabled {
            reader
                .fieldnorms_readers()
                .get_field(pf.field)?
                .unwrap_or_else(|| FieldNormReader::constant(reader.max_doc(), 1))
        } else {
            FieldNormReader::constant(reader.max_doc(), 1)
        };
        let mut m = Self {
            field_idx,
            positions: vec![Vec::new(); exact.len()],
            exact,
            prefix_offset,
            prefix_postings,
            prefix_positions: Vec::new(),
            tmp_positions: Vec::new(),
            mode,
            doc: 0,
            phrase_tf: 0,
            fieldnorms,
            norm_lut: pf.norm_lut.clone(),
        };
        let start = m.exact[0].1.doc();
        m.doc = m.settle(start);
        Ok((m.doc != TERMINATED).then_some(m))
    }

    fn settle(&mut self, mut target: DocId) -> DocId {
        loop {
            'all: loop {
                if target == TERMINATED {
                    return TERMINATED;
                }
                for (_, p) in &mut self.exact {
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
                if !self.prefix_postings.is_empty() {
                    let mut min_prefix = TERMINATED;
                    for p in &mut self.prefix_postings {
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
            let count = self.match_count(target);
            if count > 0 {
                self.phrase_tf = count;
                return target;
            }
            target = self.exact[0].1.advance();
        }
    }

    fn match_count(&mut self, target: DocId) -> u32 {
        for ((_, p), out) in self.exact.iter_mut().zip(&mut self.positions) {
            p.positions(out);
        }
        match self.mode {
            Bm25fPhraseMode::Exact => self.exact_match_count(false),
            Bm25fPhraseMode::Prefix => {
                self.prefix_positions.clear();
                for p in &mut self.prefix_postings {
                    if p.doc() == target {
                        p.positions(&mut self.tmp_positions);
                        self.prefix_positions.extend_from_slice(&self.tmp_positions);
                    }
                }
                self.prefix_positions.sort_unstable();
                self.prefix_positions.dedup();
                if self.prefix_positions.is_empty() {
                    0
                } else {
                    self.exact_match_count(true)
                }
            }
            Bm25fPhraseMode::Sloppy(slop) => u32::from(self.within_slop(i64::from(slop))),
        }
    }

    fn exact_match_count(&self, include_prefix: bool) -> u32 {
        let mut count = 0u32;
        let first_off = self.exact[0].0;
        for &p0 in &self.positions[0] {
            let base = i64::from(p0) - first_off;
            let mut matched = true;
            for idx in 1..self.exact.len() {
                let want = base + self.exact[idx].0;
                if want < 0 || self.positions[idx].binary_search(&(want as u32)).is_err() {
                    matched = false;
                    break;
                }
            }
            if matched && include_prefix {
                let want = base + self.prefix_offset;
                if want < 0 || self.prefix_positions.binary_search(&(want as u32)).is_err() {
                    matched = false;
                }
            }
            if matched {
                count = count.saturating_add(1);
            }
        }
        count
    }

    fn within_slop(&self, slop: i64) -> bool {
        let pos = |i: usize, k: usize| i64::from(self.positions[i][k]) - self.exact[i].0;
        let mut at = vec![0usize; self.exact.len()];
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
            if at[low] == self.positions[low].len() {
                return false;
            }
            max = max.max(pos(low, at[low]));
        }
    }

    fn advance(&mut self) -> DocId {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        let next = self.exact[0].1.advance();
        self.doc = self.settle(next);
        self.doc
    }

    fn seek(&mut self, target: DocId) -> DocId {
        if target <= self.doc {
            return self.doc;
        }
        self.doc = self.settle(target);
        self.doc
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
        let mut min_doc = TERMINATED;
        for m in &mut self.matchers {
            let d = if m.doc == cur { m.advance() } else { m.doc };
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
        for m in &mut self.matchers {
            let d = if m.doc < target {
                m.seek(target)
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
            .filter_map(|m| m.exact.iter().map(|(_, p)| p.size_hint()).min())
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
