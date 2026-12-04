//! BM25F (field-weighted BM25) query, weight, and streaming scorer for Tantivy.
//!
//! Unlike naive multi-field scoring that sums independent per-field BM25 scores (which
//! double-counts IDF and resets term-frequency saturation per field), BM25F combines
//! length-normalized, field-weighted term frequencies into a single pseudo-frequency
//! before applying `k1` saturation and a single document-level IDF:
//!
//! ```text
//! pseudo_tf(t, d) = sum_{f in F} (w_f * tf_{t,d,f}) / ((1 - b_f) + b_f * dl_{d,f} / avgdl_f)
//! score(t, d)     = IDF(t) * (pseudo_tf * (k1 + 1)) / (pseudo_tf + k1)
//! ```
//!
//! For a single field with `w = 1.0`, `b = 0.75`, and `k1 = 1.2`, this reduces
//! identically to standard BM25. Per-field length normalization factors are precomputed
//! into a 256-entry lookup table indexed by Tantivy's `fieldnorm_id`, matching Tantivy's
//! own `Bm25Weight` performance characteristics with zero per-hit divisions.

use std::sync::Arc;
use tantivy::fieldnorm::FieldNormReader;
use tantivy::postings::{Postings, SegmentPostings};
use tantivy::query::{
    Bm25StatisticsProvider, EmptyScorer, EnableScoring, Explanation, Query, Scorer, Weight,
};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::{DocId, DocSet, Score, SegmentReader, TERMINATED, Term};

/// Per-field specification inside a [`Bm25fTermQuery`].
#[derive(Clone, Debug)]
pub struct Bm25fFieldSpec {
    /// Tantivy schema field to read postings and field norms from.
    pub field: Field,
    /// Analyzed term(s) for this query word in `field` (typically one term; multiple when
    /// an analyzer splits a word such as CJK bigrams).
    pub terms: Vec<Term>,
    /// Field boost weight `w_f` (must be finite and `> 0.0`).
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

/// Computes Lucene/Tantivy non-negative BM25 IDF from an estimated document frequency
/// and collection size `N`.
#[inline]
pub(crate) fn bm25_idf(doc_freq: f64, total_docs: f64) -> f32 {
    if total_docs <= 0.0 {
        return 0.0;
    }
    let df = doc_freq.clamp(0.0, total_docs);
    (1.0 + (total_docs - df + 0.5) / (df + 0.5)).ln() as f32
}

/// Computes the 256-entry lookup table mapping `fieldnorm_id` to
/// `w_f / ((1 - b_f) + b_f * dl / avgdl_f)`.
fn build_norm_lut(weight: f32, b: f32, avgdl: f32) -> Arc<[f32; 256]> {
    let avg = if avgdl > 0.0 { avgdl } else { 1.0 };
    let mut lut = [0.0f32; 256];
    for (id, slot) in lut.iter_mut().enumerate() {
        let dl = FieldNormReader::id_to_fieldnorm(id as u8) as f32;
        let denom = (1.0 - b) + b * (dl / avg);
        *slot = if denom > 0.0 { weight / denom } else { weight };
    }
    Arc::new(lut)
}

#[derive(Clone)]
struct PreparedField {
    field: Field,
    terms: Vec<Term>,
    weight: f32,
    b: f32,
    avgdl: f32,
    norm_lut: Arc<[f32; 256]>,
}

struct Bm25fScoring {
    idf: f32,
    k1: f32,
    total_docs: u64,
    est_doc_freq: f64,
}

struct Bm25fTermWeight {
    fields: Vec<PreparedField>,
    scoring: Option<Bm25fScoring>,
}

impl Query for Bm25fTermQuery {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        match scoring {
            EnableScoring::Enabled {
                statistics_provider,
                ..
            } => self.build_weighted(statistics_provider),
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
                        norm_lut: Arc::new([f.weight; 256]),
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
        let mut max_df = 0u64;
        let mut prob_absent = 1.0f64;

        for spec in &self.fields {
            if spec.terms.is_empty() {
                continue;
            }
            let total_tokens = stats.total_num_tokens(spec.field)?;
            let avgdl = if total_tokens == 0 {
                1.0
            } else {
                (total_tokens as f64 / n_f64) as f32
            };
            let mut active_terms = Vec::with_capacity(spec.terms.len());
            for term in &spec.terms {
                let df = stats.doc_freq(term)?.min(total_docs);
                if df > 0 {
                    max_df = max_df.max(df);
                    prob_absent *= 1.0 - (df as f64 / n_f64);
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

        if max_df == 0 || prepared.is_empty() {
            return Ok(Box::new(Bm25fTermWeight {
                fields: Vec::new(),
                scoring: None,
            }));
        }

        // Probabilistic union DF estimate: exact when a single field/term matches or
        // when any field covers all docs, bounded in [max_df, total_docs], O(|fields|).
        let est_doc_freq = (n_f64 * (1.0 - prob_absent)).clamp(max_df as f64, n_f64);
        let idf = bm25_idf(est_doc_freq, n_f64);

        Ok(Box::new(Bm25fTermWeight {
            fields: prepared,
            scoring: Some(Bm25fScoring {
                idf,
                k1: self.k1,
                total_docs,
                est_doc_freq,
            }),
        }))
    }
}

struct FieldPosting {
    field_idx: usize,
    postings: SegmentPostings,
    fieldnorms: FieldNormReader,
    norm_lut: Arc<[f32; 256]>,
}

struct Bm25fTermScorer {
    postings: Vec<FieldPosting>,
    doc: DocId,
    idf_boost: f32,
    k1: f32,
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
        let (idf_boost, k1) = match &self.scoring {
            Some(s) => (s.idf * boost, s.k1),
            None => (1.0, 0.0),
        };
        Ok(Some(Bm25fTermScorer {
            postings,
            doc,
            idf_boost,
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
                "BM25F(k1={}, idf={:.4}, est_df={:.2}, N={})",
                s.k1, s.idf, s.est_doc_freq, s.total_docs
            ),
            score,
        );
        for p in &scorer.postings {
            if p.postings.doc() == doc {
                let pf = &self.fields[p.field_idx];
                let tf = p.postings.term_freq() as f32;
                let fn_id = p.fieldnorms.fieldnorm_id(doc);
                let dl = FieldNormReader::id_to_fieldnorm(fn_id);
                let contrib = tf * p.norm_lut[fn_id as usize];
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
        let mut pseudo_tf = 0.0f32;
        for p in &self.postings {
            if p.postings.doc() == doc {
                let tf = p.postings.term_freq() as f32;
                let fn_id = p.fieldnorms.fieldnorm_id(doc) as usize;
                pseudo_tf += tf * p.norm_lut[fn_id];
            }
        }
        if pseudo_tf <= 0.0 {
            return 0.0;
        }
        let tf_sat = if self.k1 == 0.0 {
            1.0
        } else {
            (pseudo_tf * (self.k1 + 1.0)) / (pseudo_tf + self.k1)
        };
        self.idf_boost * tf_sat
    }
}
