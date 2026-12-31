//! Evaluation of a `text:query` call: the Tantivy query, its hits, and the terms of each
//! hit as ids.
//!
//! A document keeps its quad's terms in columns (fast fields). The terms of the hits are
//! read segment by segment, and each distinct term is decoded and looked up in the
//! vocabulary once, in sorted order. Only the columns the call's outputs need are read:
//! a call whose literal is not used afterwards never reads the object column, and the
//! predicate and graph columns are read only for the property and graph outputs. The
//! output is built column by column.

impl super::TextView {
    // An unlimited or over-limit search must still report max_hits
    // overflow. Planning must never resolve a pending or historical view.
    pub(crate) fn accepts_prefix(&self, limit: Option<usize>) -> bool {
        matches!((&self.source,limit),(super::ViewSource::Ready(view),Some(n))
            if self.overlay_base.is_none() && n<=view.index.config.max_hits)
    }
}

mod visible;
pub(crate) use visible::Visible;

use super::imp::{Resolved, graph_name, key_hash, term_key, text_err};
use super::{DEFAULT_GRAPH_IRI, unavailable};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::sparql::ctx::{Charge, Ctx};
use crate::sparql::plan::{GraphFilter, PathEnd, TextSpec};
use crate::sparql::table::{Table, VarId};
use crate::store::Snapshot;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::Arc;
use tantivy::columnar::BytesColumn;
use tantivy::query::{
    Bm25StatisticsProvider, Bm25Weight, BooleanQuery, ConstScoreQuery, EnableScoring, Occur, Query,
    TermQuery, TermSetQuery,
};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::{DocAddress, DocId, DocSet, Score, Searcher, TERMINATED, Term};

/// Evaluate a `text:query` call against the snapshot's text view.
pub fn search(ctx: &Ctx, spec: &TextSpec, vars: &[VarId]) -> Result<Table> {
    search_in(ctx, spec, vars, None, false)
}

/// [`search`] restricted to hits whose subject is one of `subjects`, when given (the
/// subjects of a join's other side). The restriction is a filter of the search, so it
/// changes no score. With `lenient`, a query string that does not parse matches
/// nothing instead of failing the query (a value bound by the data, not a constant).
pub fn search_in(
    ctx: &Ctx,
    spec: &TextSpec,
    vars: &[VarId],
    subjects: Option<&[Id]>,
    lenient: bool,
) -> Result<Table> {
    let charge = ctx.charge(0)?;
    let mut table = Table::new(vars.to_vec());
    if let Some(mut reader) = Reader::open_in(ctx, spec, vars, subjects, lenient, &mut |n| {
        charge.resize(n)
    })? {
        ctx.check_output(reader.remaining(), vars.len())?;
        reader.next(ctx, usize::MAX, &mut table)?;
    }
    Ok(table)
}

/// Maximum documents visited between cancellation checks in either collector.
const CHECK_PAGE: usize = 128;

#[cfg(test)]
thread_local! {
    static CANCEL_COUNT_AFTER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Count literal hits without ranking or retaining addresses. Only the
/// execution snapshot can establish whether the scoped query is sufficient.
pub(crate) fn count_documents(ctx: &Ctx, spec: &TextSpec) -> Result<Option<u64>> {
    if !spec.counts_documents()
        || adjustment_base(&ctx.snap).is_some()
        || ctx.snap.mask.is_some()
        || ctx.graphs.as_ref().is_some_and(|a| !a.reads_everything())
    {
        return Ok(None);
    }
    let Some(p) = prepare(ctx, spec, None, false)? else {
        return Ok(Some(0));
    };
    let r = p.resolved;
    if p.visible.is_some() || r.adjusted || r.overlay.is_some() || !r.uncertain.is_empty() {
        return Ok(None);
    }
    let weight = p
        .scope
        .query
        .weight(EnableScoring::disabled_from_searcher(&r.searcher))
        .map_err(text_err)?;
    let mut total = 0u64;
    let term = p.scope.query.is::<TermQuery>();
    for reader in r.searcher.segment_readers() {
        ctx.check()?;
        let _held = p.scope.charge_scorer(ctx, reader)?;
        let alive = reader.alive_bitset();
        // TermWeight reads doc_freq directly only when no deletions apply.
        // Other weights may enumerate an entire segment inside count().
        let hits = if term && alive.is_none() {
            u64::from(weight.count(reader).map_err(text_err)?)
        } else {
            let mut scorer = weight.scorer(reader, 1.0).map_err(text_err)?;
            let mut doc = scorer.doc();
            let mut visited = 0usize;
            let mut hits = 0u64;
            while doc != TERMINATED {
                if visited.is_multiple_of(CHECK_PAGE) {
                    #[cfg(test)]
                    if visited != 0 && CANCEL_COUNT_AFTER.get() == visited {
                        CANCEL_COUNT_AFTER.set(0);
                        ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    ctx.check()?;
                }
                visited += 1;
                hits += u64::from(alive.is_none_or(|set| set.is_alive(doc)));
                doc = scorer.advance();
            }
            hits
        };
        total = total
            .checked_add(hits)
            .ok_or_else(|| text_err("hit count overflow"))?;
    }
    ctx.check()?;
    let max = p.sh.config.max_hits;
    if let Some(k) = spec.limit.filter(|&k| k <= max) {
        total = total.min(k as u64);
    } else if total > max as u64 {
        return Err(Error::BudgetExceeded(crate::Budget {
            kind: crate::BudgetKind::Rows,
            limit: max as u64,
            requested: total,
        }));
    }
    ctx.check_output_rows(usize::try_from(total).map_err(|_| text_err("hit count overflow"))?)?;
    Ok(Some(total))
}

/// A query pins its private index and its credit together. A different snapshot,
/// even at the same commit, can have different staged changes or a different mask.
pub(crate) struct QueryOverlay {
    revision: std::sync::Weak<Snapshot>,
    searcher: Option<Searcher>,
    _lease: crate::sparql::query_memory::QueryMemoryLease,
}

// Only execution may seal a pending batch. Keep a bounded weak witness
// of successful resolutions, so planning never seals or opens an index.
// A weak reference prevents address reuse without retaining any reader.
type Witness = std::sync::Weak<super::imp::Slot>;
static SEALED: parking_lot::Mutex<[Witness; 16]> =
    parking_lot::Mutex::new([const { Witness::new() }; 16]);

fn witness_slot(view: &super::ReadyView) -> usize {
    (Arc::as_ptr(&view.slot).addr() >> 4) % 16
}

impl super::TextView {
    /// Raw document frequency is a cost hint, never an answer count.
    /// Restrict the probe to one analyzed term on an unrestricted view.
    pub(crate) fn estimate_term(&self, ctx: &Ctx, spec: &TextSpec) -> Option<usize> {
        if spec.entity
            || spec.needs_input()
            || self.uncommitted
            || self.overlay_base.is_some()
            || self.seq != ctx.snap.commit
            || ctx.snap.historical
            || ctx.snap.mask.is_some()
            || ctx.graphs.as_ref().is_some_and(|a| !a.reads_everything())
            || spec.query.is_empty()
            || spec.query.len() > 256
            || !spec.query.chars().all(char::is_alphanumeric)
        {
            return None;
        }
        let super::ViewSource::Ready(ready) = &self.source else {
            return None;
        };
        if !SEALED.lock()[witness_slot(ready)].ptr_eq(&Arc::downgrade(&ready.slot)) {
            return None;
        }
        let r = self.resolved().ok()?;
        if r.adjusted || r.overlay.is_some() || !r.uncertain.is_empty() {
            return None;
        }
        let (field, analyzer) = ready.index.fields.text_for(spec.lang.as_deref());
        let (parsed, _) = parse(ctx, spec, r, field, analyzer, None, true).ok()??;
        let mut terms = 0;
        let mut freq = None;
        parsed.query.query_terms(&mut |term, _| {
            terms += 1;
            if terms == 1 && term.field() == field {
                freq = r.searcher.doc_freq(term).ok();
            }
        });
        if terms != 1 {
            return None;
        }
        Some(
            usize::try_from(freq?)
                .ok()?
                .min(spec.limit.unwrap_or(usize::MAX)),
        )
    }
}

/// What a search needs once its call is checked against the view and its query parsed.
struct Prepared<'a> {
    visible: Option<Arc<Visible>>,
    sh: &'a std::sync::Arc<super::imp::Shared>,
    resolved: &'a Resolved,
    field: Field,
    matchers: super::lucene::Matchers,
    scope: Scoped<'a>,
}

/// Check a call against the snapshot's text view and parse its query, or `None` when
/// nothing can match (a query string that does not parse, with `lenient`).
fn prepare<'a>(
    ctx: &'a Ctx,
    spec: &TextSpec,
    subjects: Option<&[Id]>,
    lenient: bool,
) -> Result<Option<Prepared<'a>>> {
    let snap = &ctx.snap;
    if snap.historical && snap.text.is_none() {
        return Err(Error::HistoryUnsupported(format!(
            "historical full-text search requires an active index in the current generation or an indexed named snapshot; this query reads commit {}",
            snap.commit
        )));
    }
    let Some(view) = &snap.text else {
        snap.check_index_config(crate::store::AuxiliaryIndex::Text)?;
        return Err(Error::invalid(
            "dataset has no full-text index; enable it with `sparkles text-index` or --text",
        ));
    };
    if view.uncommitted {
        return Err(super::uncommitted_changes());
    }
    let ready = view.ready(snap.commit)?;
    if view.seq != snap.commit {
        return Err(unavailable("dataset", "stale", view.seq, snap.commit));
    }
    let sh = &ready.index;
    for p in &spec.predicates {
        if !sh.config.predicates.contains(p) {
            return Err(Error::invalid(format!(
                "text:query: <{p}> is not text-indexed"
            )));
        }
    }
    ctx.check()?;
    let resolved = view.resolved()?;
    SEALED.lock()[witness_slot(ready)] = Arc::downgrade(&ready.slot);
    // a language with an analyzer searches its stemmed text; fuzzy terms expand against
    // the searcher's terms of that field
    let (field, analyzer) = sh.fields.text_for(spec.lang.as_deref());
    let visible = visible::Visible::build(ctx, resolved, &sh.ids, field, snap, false)?;
    let Some((parsed, parsed_bitsets)) = parse(
        ctx,
        spec,
        resolved,
        field,
        analyzer,
        visible.as_deref(),
        lenient,
    )?
    else {
        return Ok(None);
    };
    let Some(scope) = scoped(
        ctx,
        spec,
        &sh.fields,
        parsed.query,
        subjects,
        parsed_bitsets,
    )?
    else {
        return Ok(None);
    };
    Ok(Some(Prepared {
        visible,
        sh,
        resolved,
        field,
        matchers: parsed.matchers,
        scope,
    }))
}

fn parse(
    ctx: &Ctx,
    spec: &TextSpec,
    resolved: &Resolved,
    field: Field,
    analyzer: Option<super::Analyzer>,
    visible: Option<&visible::Visible>,
    lenient: bool,
) -> Result<Option<(super::lucene::Parsed, usize)>> {
    let check = || ctx.check().map_err(|e| e.to_string());
    let has_term = |segment, term: &Term| {
        let stats = visible::Stats {
            ctx,
            resolved,
            visible: visible.expect("restricted query"),
        };
        stats
            .frequency(segment, term, true)
            .map(|n| n != 0)
            .map_err(|e| e.to_string())
    };
    let parsed = super::lucene::parse_visible(
        &spec.query,
        &resolved.searcher,
        field,
        analyzer,
        resolved.overlay.as_ref(),
        Some(&check),
        visible.map(|_| &has_term as &super::lucene::VisibleTerm<'_>),
    );
    ctx.check()?;
    match parsed {
        Ok(p) => Ok(Some(p)),
        Err(_) if lenient => Ok(None),
        Err(e) => Err(Error::invalid(format!("text:query: {e}"))),
    }
}

fn adjustment_base(snap: &Snapshot) -> Option<&Snapshot> {
    let view = snap.text.as_deref()?;
    match &view.source {
        super::ViewSource::Pin(_) => Some(snap),
        _ => view.overlay_base.as_deref(),
    }
}

/// A transaction or historical query searches the committed corpus and its private
/// overlay with one query and one set of BM25 statistics.
struct Adjusted<'a> {
    visible: Option<Arc<Visible>>,
    pinned: bool,
    dedup: bool,
    sh: &'a Arc<super::imp::Shared>,
    resolved: Resolved,
    field: Field,
    matchers: super::lucene::Matchers,
    scope: Scoped<'a>,
}

fn prepare_adjusted<'a>(
    ctx: &'a Ctx,
    spec: &TextSpec,
    subjects: Option<&[Id]>,
    lenient: bool,
    base: &'a Snapshot,
    charge: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<Option<Adjusted<'a>>> {
    ctx.check()?;
    let target = ctx.snap.text.as_ref().expect("adjustment has a text view");
    let (view, pinned) = match &target.source {
        super::ViewSource::Pin(pin) => (pin.open(ctx)?, true),
        _ => (
            base.text
                .as_deref()
                .expect("adjustment has a base text view"),
            false,
        ),
    };
    let sh = &view.ready(base.commit)?.index;
    if view.seq != base.commit {
        return Err(unavailable("dataset", "stale", view.seq, base.commit));
    }
    for p in &spec.predicates {
        if !sh.config.predicates.contains(p) {
            return Err(Error::invalid(format!(
                "text:query: <{p}> is not text-indexed"
            )));
        }
    }
    let mut resolved = view.resolved()?.clone();
    if !pinned {
        let revision = Arc::downgrade(&ctx.snap);
        if let Some(cached) = ctx
            .text_overlay
            .get()
            .filter(|o| o.revision.ptr_eq(&revision))
        {
            resolved.overlay = cached.searcher.clone();
        } else if ctx.text_overlay.get().is_none() {
            let held = ctx.charge(0)?;
            let mut bytes = 0;
            let searcher =
                super::imp::build_overlay(ctx, base, sh, &resolved.searcher, &mut |n| {
                    held.resize(n)?;
                    bytes = n;
                    Ok(())
                })?;
            let overlay = Box::new(QueryOverlay {
                revision,
                searcher,
                _lease: held.output_lease(bytes)?,
            });
            let cached = ctx.text_overlay.get_or_init(|| overlay);
            resolved.overlay = cached.searcher.clone();
        } else {
            resolved.overlay =
                super::imp::build_overlay(ctx, base, sh, &resolved.searcher, charge)?;
        }
    }
    resolved.adjusted = true;
    resolved.uncertain = Arc::new(FxHashSet::default());
    let (field, analyzer) = sh.fields.text_for(spec.lang.as_deref());
    let visible = visible::Visible::build(ctx, &resolved, &sh.ids, field, base, pinned)?;
    let Some((parsed, parsed_bitsets)) = parse(
        ctx,
        spec,
        &resolved,
        field,
        analyzer,
        visible.as_deref(),
        lenient,
    )?
    else {
        return Ok(None);
    };
    let Some(scope) = scoped(
        ctx,
        spec,
        &sh.fields,
        parsed.query,
        subjects,
        parsed_bitsets,
    )?
    else {
        return Ok(None);
    };
    Ok(Some(Adjusted {
        visible,
        pinned,
        dedup: spec.dedup && spec.limit.is_some_and(|n| n <= sh.config.max_hits),
        sh,
        resolved,
        field,
        matchers: parsed.matchers,
        scope,
    }))
}

/// An empty committed corpus or field needs a positive average field length so
/// matching documents of a newly indexed term get finite scores.
struct CommittedStats<'a>(&'a Searcher);

impl Bm25StatisticsProvider for CommittedStats<'_> {
    fn total_num_tokens(&self, field: Field) -> tantivy::Result<u64> {
        let tokens = self.0.total_num_tokens(field)?;
        if tokens == 0 {
            self.total_num_docs()
        } else {
            Ok(tokens)
        }
    }

    fn total_num_docs(&self) -> tantivy::Result<u64> {
        Ok(self.0.total_num_docs()?.max(1))
    }

    fn doc_freq(&self, term: &Term) -> tantivy::Result<u64> {
        self.0.doc_freq(term)
    }
}

#[derive(Clone, Copy)]
struct RankedHit<K>(Score, DocAddress, K);

/// Reproduce the F03 document key without retaining or copying large literals.
/// The ordinary collector uses a zero-sized key and keeps its address order.
fn logical_key(ctx: &Ctx, quad: [Id; 4]) -> Result<[u8; 16]> {
    use sha2::Digest;
    let mut hash = sha2::Sha256::new();
    for id in quad {
        let mut add = |k: &[u8]| -> Result<()> {
            super::imp::hash_document_term(&mut hash, k);
            Ok(())
        };
        if id == Id::DEFAULT_GRAPH {
            add(&[])?;
        } else if id.tag() == crate::id::Tag::BNode {
            add(&term_key(&ctx.snap, id).expect("blank node key"))?;
        } else {
            ctx.with_controlled_key(id, add)?
                .ok_or_else(|| text_err("missing document term"))?;
        }
    }
    Ok(hash.finalize()[..16].try_into().unwrap())
}

impl<K: Ord> Ord for RankedHit<K> {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .0
            .total_cmp(&self.0)
            .then(self.2.cmp(&other.2))
            .then(self.1.cmp(&other.1))
    }
}

impl<K: Ord> PartialOrd for RankedHit<K> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<K: Ord> PartialEq for RankedHit<K> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl<K: Ord> Eq for RankedHit<K> {}

fn adjusted_hit_bytes(count: usize, bytes: u64) -> Result<u64> {
    (count as u64).checked_mul(bytes).ok_or_else(|| {
        Error::BudgetExceeded(crate::Budget {
            kind: crate::BudgetKind::Memory,
            limit: u64::MAX,
            requested: u64::MAX,
        })
    })
}

#[cfg(test)]
thread_local! {
    static ADJUSTED_DECODED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ADJUSTED_SCORE_GATED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ADJUSTED_VISIBILITY_CHECKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

struct AdjustedTopK<'a, K> {
    top: Option<usize>,
    cap: usize,
    max: usize,
    total: u64,
    refused: Option<Error>,
    hits: BinaryHeap<RankedHit<K>>,
    charge: &'a mut dyn FnMut(u64) -> Result<()>,
}

impl<K: Ord + Copy> AdjustedTopK<'_, K> {
    /// Only strictly worse bounded candidates can be rejected. Restricted
    /// searches compare logical keys first, including at the heap cutoff.
    #[inline]
    fn rejects(&self, candidate: RankedHit<K>) -> bool {
        self.top.is_some()
            && self.hits.len() == self.cap
            && self.hits.peek().is_none_or(|worst| candidate > *worst)
    }

    fn admit(&mut self, hit: RankedHit<K>) -> Result<()> {
        if self.top.is_none() {
            self.total = self
                .total
                .checked_add(1)
                .ok_or_else(|| text_err("hit count overflow"))?;
            if self.refused.is_some() || self.total > self.max as u64 {
                return Ok(());
            }
        }
        if self.hits.len() == self.cap {
            if let Some(mut worst) = self.hits.peek_mut()
                && hit < *worst
            {
                *worst = hit;
            }
            return Ok(());
        }
        if self.hits.len() == self.hits.capacity() {
            let old = self.hits.capacity();
            let new = old
                .checked_mul(2)
                .unwrap_or(self.cap)
                .max(GROW)
                .min(self.cap);
            let overlapping = old
                .checked_add(new)
                .ok_or_else(|| text_err("hit capacity overflow"))?;
            if let Err(error) = (self.charge)(adjusted_hit_bytes(
                overlapping,
                size_of::<RankedHit<K>>() as u64,
            )?) {
                if self.top.is_some() {
                    return Err(error);
                }
                // Preserve the exact count and the precedence of row limits.
                self.hits = BinaryHeap::new();
                (self.charge)(0)?;
                self.refused = Some(error);
                return Ok(());
            }
            self.hits.reserve_exact(new - old);
            (self.charge)(adjusted_hit_bytes(
                self.hits.capacity(),
                size_of::<RankedHit<K>>() as u64,
            )?)?;
        }
        self.hits.push(hit);
        Ok(())
    }
}

/// Only currently competitive triples need to be remembered. Once evicted,
/// their old score can never beat the new threshold. Keep the best address of
/// each duplicate, even when it appears in another segment.
#[derive(Default)]
struct DistinctHits<K> {
    by_triple: std::collections::BTreeMap<[Id; 3], RankedHit<K>>,
    order: std::collections::BTreeSet<(RankedHit<K>, [Id; 3])>,
}

impl<K: Ord + Copy> DistinctHits<K> {
    // During deduplication the heap is empty until the final transfer.
    // Only visible triples contribute to the cutoff, with the same tie order.
    fn rejects(&self, collector: &AdjustedTopK<'_, K>, candidate: RankedHit<K>) -> bool {
        collector.rejects(candidate)
            || (collector.top.is_some()
                && self.order.len() == collector.cap
                && self
                    .order
                    .last()
                    .is_some_and(|(worst, _)| candidate > *worst))
    }

    fn admit(
        &mut self,
        key: [Id; 3],
        hit: RankedHit<K>,
        collector: &AdjustedTopK<'_, K>,
        charge: &crate::sparql::ctx::Charge<'_>,
    ) -> Result<()> {
        if let Some(&old) = self.by_triple.get(&key) {
            if old <= hit {
                return Ok(());
            }
            self.order.remove(&(old, key));
        } else if self.order.len() == collector.cap {
            let Some(&(worst, victim)) = self.order.last() else {
                return Ok(());
            };
            if hit >= worst {
                return Ok(());
            }
            self.order.pop_last();
            self.by_triple.remove(&victim);
        } else {
            // Two B-trees with at least five occupied slots per non-root node.
            // Include both roots and room for a split before inserting.
            let slots = self
                .order
                .len()
                .checked_add(12)
                .ok_or_else(|| text_err("hit count overflow"))?;
            charge.resize(adjusted_hit_bytes(slots, 256 + 4 * size_of::<K>() as u64)?)?;
        }
        self.order.insert((hit, key));
        self.by_triple.insert(key, hit);
        Ok(())
    }
}

/// A bound under the *query's* statistics. At fixed frequency BM25's
/// denominator is nondecreasing in the fieldnorm id, including f32 rounding.
/// Take the minimum norm separately for each observed frequency. A segment's
/// stored winning pair can lose under another corpus average. Unusual
/// frequencies and nonfinite scores simply decline pruning.
fn term_block_bound(
    weight: &Bm25Weight,
    freqs: &[u32],
    norms: impl Iterator<Item = u8>,
) -> Option<Score> {
    let mut mins = [None::<u8>; 8];
    for (&tf, norm) in freqs.iter().zip(norms) {
        let slot = mins.get_mut(tf.checked_sub(1)? as usize)?;
        *slot = Some(slot.map_or(norm, |prev| prev.min(norm)));
    }
    let mut upper = 0.0f32;
    for (i, norm) in mins.into_iter().enumerate() {
        if let Some(norm) = norm {
            let score = weight.score(norm, i as u32 + 1);
            if !score.is_finite() {
                return None;
            }
            upper = upper.max(score);
        }
    }
    Some(upper)
}

impl Adjusted<'_> {
    /// Collect only actual visible hits. The committed searcher can retain later
    /// additions and earlier removals from its batch, so a hit must belong to the
    /// committed state as well as to the read's target state.
    fn hits(
        &self,
        ctx: &Ctx,
        base: &Snapshot,
        top: Option<usize>,
        charge: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Vec<(Score, DocAddress)>> {
        if self.visible.is_some() {
            self.collect(ctx, base, top, charge, logical_key)
        } else {
            self.collect(ctx, base, top, charge, |_, _| Ok(()))
        }
    }

    fn collect<K: Copy + Ord + Default>(
        &self,
        ctx: &Ctx,
        base: &Snapshot,
        top: Option<usize>,
        charge: &mut dyn FnMut(u64) -> Result<()>,
        tie: impl Fn(&Ctx, [Id; 4]) -> Result<K>,
    ) -> Result<Vec<(Score, DocAddress)>> {
        let resolved = &self.resolved;
        let snap = &ctx.snap;
        let committed_stats = CommittedStats(&resolved.searcher);
        let local = self.visible.as_ref().map(|visible| visible::Stats {
            ctx,
            resolved,
            visible,
        });
        let stats: &dyn Bm25StatisticsProvider = match &local {
            Some(s) => s,
            None => &committed_stats,
        };

        let max = self.sh.config.max_hits;
        let cap = top.unwrap_or(max);
        let mut collector = AdjustedTopK {
            top,
            cap,
            max,
            total: 0,
            refused: None,
            hits: BinaryHeap::new(),
            charge,
        };
        let mut distinct = DistinctHits::default();
        let distinct_charge = ctx.charge(0)?;
        let check_visibility =
            resolved.adjusted || snap.mask.is_some() || !resolved.uncertain.is_empty();
        let decode = check_visibility || self.dedup || local.is_some();
        let page_len = if decode { CHECK_PAGE } else { 0 };
        let _page_charge = ctx.charge(adjusted_hit_bytes(page_len, HIT_BYTES)?)?;
        let mut page = Vec::with_capacity(page_len);
        let flush = |page: &mut Vec<(Score, DocAddress)>,
                     committed: bool,
                     collector: &mut AdjustedTopK<'_, K>,
                     distinct: &mut DistinctHits<K>|
         -> Result<()> {
            ctx.check()?;
            #[cfg(test)]
            ADJUSTED_DECODED.with(|n| n.set(n.get() + page.len()));
            let terms = hit_terms(
                ctx,
                resolved,
                &self.sh.ids,
                page,
                Need {
                    s: true,
                    p: true,
                    o: true,
                    g: true,
                    hash: false,
                },
            )?;
            for (i, &(score, address)) in page.iter().enumerate() {
                ctx.check()?;
                let quad = [terms.s[i], terms.p[i], terms.o[i], terms.g[i]];
                if quad.contains(&Id::UNDEF) {
                    continue;
                }
                let candidate = RankedHit(score, address, tie(ctx, quad)?);
                if distinct.rejects(collector, candidate) {
                    #[cfg(test)]
                    ADJUSTED_SCORE_GATED.with(|n| n.set(n.get() + 1));
                    continue;
                }
                #[cfg(test)]
                ADJUSTED_VISIBILITY_CHECKED.with(|n| n.set(n.get() + 1));
                if (resolved.adjusted && committed && !self.pinned && !base.contains(&quad)?)
                    || (check_visibility && !snap.contains(&quad)?)
                    || snap
                        .mask
                        .as_ref()
                        .is_some_and(|m| m.hides(&quad.map(|id| id.0)))
                {
                    continue;
                }
                if self.dedup {
                    distinct.admit(
                        [quad[0], quad[1], quad[2]],
                        candidate,
                        collector,
                        &distinct_charge,
                    )?;
                } else {
                    collector.admit(candidate)?;
                }
            }
            page.clear();
            Ok(())
        };
        let mut segment = 0u32;
        for (searcher, committed) in std::iter::once((&resolved.searcher, true))
            .chain(resolved.overlay.as_ref().map(|overlay| (overlay, false)))
        {
            ctx.check()?;
            let scoring = if resolved.adjusted || local.is_some() {
                EnableScoring::enabled_from_statistics_provider(stats, searcher)
            } else {
                EnableScoring::enabled_from_searcher(searcher)
            };
            // Only the literal parser's bare text term has this scoring
            // contract. Boolean scopes, phrases and unlimited hit counting
            // stay on the ordinary scorer.
            let term = self
                .scope
                .query
                .downcast_ref::<TermQuery>()
                .map(TermQuery::term)
                .filter(|t| top.is_some() && t.field() == self.field);
            let term_weight = if let Some(t) = term {
                let provider: &dyn Bm25StatisticsProvider = if resolved.adjusted || local.is_some()
                {
                    stats
                } else {
                    searcher
                };
                Some((
                    t,
                    Bm25Weight::for_terms(provider, std::slice::from_ref(t)).map_err(text_err)?,
                ))
            } else {
                None
            };
            let weight = if term_weight.is_none() {
                Some(self.scope.query.weight(scoring).map_err(text_err)?)
            } else {
                None
            };
            ctx.check()?;
            for reader in searcher.segment_readers() {
                ctx.check()?;
                let _scorer_charge = self.scope.charge_scorer(ctx, reader)?;
                let alive = reader.alive_bitset();
                let visible = |doc| {
                    alive.is_none_or(|set| set.is_alive(doc))
                        && self
                            .visible
                            .as_ref()
                            .is_none_or(|v| v.contains(segment as usize, doc))
                };
                let mut emit = |doc,
                                score,
                                collector: &mut AdjustedTopK<'_, K>,
                                distinct: &mut DistinctHits<K>|
                 -> Result<()> {
                    let address = DocAddress::new(segment, doc);
                    if !decode {
                        collector.admit(RankedHit(score, address, K::default()))?;
                    } else if distinct.rejects(collector, RankedHit(score, address, K::default())) {
                        #[cfg(test)]
                        ADJUSTED_SCORE_GATED.with(|n| n.set(n.get() + 1));
                    } else {
                        page.push((score, address));
                        if page.len() == CHECK_PAGE {
                            flush(&mut page, committed, collector, distinct)?;
                        }
                    }
                    Ok(())
                };
                if let Some((term, bm25)) = &term_weight {
                    let inv = reader.inverted_index(self.field).map_err(text_err)?;
                    if let Some(mut block) = inv
                        .read_block_postings(term, IndexRecordOption::WithFreqs)
                        .map_err(text_err)?
                    {
                        let norms = reader.get_fieldnorms_reader(self.field).map_err(text_err)?;
                        let mut left = block.doc_freq() as usize;
                        while left != 0 {
                            ctx.check()?;
                            let n = block.block_len();
                            if n == 0 || n > left {
                                return Err(text_err("invalid text posting block"));
                            }
                            let docs = &block.docs()[..n];
                            let freqs = &block.freqs()[..n];
                            let worst = if self.dedup {
                                distinct
                                    .order
                                    .last()
                                    .filter(|_| distinct.order.len() == cap)
                                    .map(|(h, _)| h.0)
                            } else {
                                collector
                                    .hits
                                    .peek()
                                    .filter(|_| collector.hits.len() == cap)
                                    .map(|h| h.0)
                            };
                            // Equal scores still need their logical key / address,
                            // and only admitted visible hits define this threshold.
                            let skip = worst.is_some_and(|cut| {
                                term_block_bound(
                                    bm25,
                                    freqs,
                                    docs.iter().map(|&d| norms.fieldnorm_id(d)),
                                )
                                .is_some_and(|upper| upper < cut)
                            });
                            if skip {
                                #[cfg(test)]
                                ADJUSTED_SCORE_GATED.with(|v| v.set(v.get() + n as u64));
                            } else {
                                for (&doc, &tf) in docs.iter().zip(freqs) {
                                    if visible(doc) {
                                        emit(
                                            doc,
                                            bm25.score(norms.fieldnorm_id(doc), tf),
                                            &mut collector,
                                            &mut distinct,
                                        )?;
                                    }
                                }
                            }
                            left -= n;
                            if left != 0 {
                                block.advance();
                            }
                        }
                    }
                } else {
                    let mut scorer = weight
                        .as_ref()
                        .expect("ordinary scorer")
                        .scorer(reader, 1.0)
                        .map_err(text_err)?;
                    let mut doc = scorer.doc();
                    let mut visited = 0usize;
                    while doc != TERMINATED {
                        if visited.is_multiple_of(CHECK_PAGE) {
                            ctx.check()?;
                        }
                        visited += 1;
                        if visible(doc) {
                            emit(doc, scorer.score(), &mut collector, &mut distinct)?;
                        }
                        doc = scorer.advance();
                    }
                }
                if !page.is_empty() {
                    flush(&mut page, committed, &mut collector, &mut distinct)?;
                }
                segment = segment
                    .checked_add(1)
                    .ok_or_else(|| text_err("segment count overflow"))?;
            }
        }
        ctx.check()?;
        if self.dedup {
            for (i, (hit, _)) in distinct.order.into_iter().enumerate() {
                if i.is_multiple_of(CHECK_PAGE) {
                    ctx.check()?;
                }
                collector.admit(hit)?;
            }
            drop(distinct.by_triple);
            drop(distinct_charge);
        }
        let AdjustedTopK {
            max,
            total,
            refused,
            hits,
            charge,
            ..
        } = collector;
        if total > max as u64 {
            return Err(Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Rows,
                limit: max as u64,
                requested: total,
            }));
        }
        if let Some(error) = refused {
            ctx.check_output_rows(total as usize)?;
            return Err(error);
        }
        // Converting the retained heap to the reader's ordered list holds two buffers.
        let heap_bytes = adjusted_hit_bytes(hits.capacity(), size_of::<RankedHit<K>>() as u64)?;
        charge(heap_bytes.saturating_add(adjusted_hit_bytes(hits.len(), HIT_BYTES)?))?;
        let mut heap = hits;
        let mut hits = Vec::with_capacity(heap.len());
        while let Some(RankedHit(score, address, _)) = heap.pop() {
            if hits.len().is_multiple_of(1024) {
                ctx.check()?;
            }
            hits.push((score, address));
        }
        drop(heap);
        hits.reverse();
        charge(adjusted_hit_bytes(hits.capacity(), HIT_BYTES)?)?;
        Ok(hits)
    }
}

/// Decode one bounded slice of ranked hits, regardless of the output row width.
const PAGE: usize = 256;
const DECODE_SCRATCH: usize = 2 * size_of::<u32>()
    + size_of::<Option<u64>>()
    + size_of::<u64>()
    + 2 * size_of::<Id>()
    + size_of::<usize>()
    + size_of::<u64>();
const GROW: usize = 1024;
const HIT_BYTES: u64 = std::mem::size_of::<(Score, DocAddress)>() as u64;

/// One global ranking across committed and private segments, with a resumable
/// page decoder. No segment retains a separate vector of winners.
pub(crate) struct LiteralReader {
    spec: TextSpec,
    vars: Vec<VarId>,
    /// The searcher that the hits' document addresses belong to.
    resolved: Resolved,
    sh: std::sync::Arc<super::imp::Shared>,
    field: Field,
    matchers: super::lucene::Matchers,
    hits: Vec<(Score, DocAddress)>,
    /// the first hit of the decoded page, and its terms
    page: Option<(usize, HitTerms)>,
    /// the next hit to read
    at: usize,
    st: RowState,
}

#[expect(
    clippy::large_enum_variant,
    reason = "keep the common per-quad reader inline in its cursor without an extra allocation"
)]
pub(crate) enum Reader {
    Literal(LiteralReader),
    Entity(super::entities::Reader),
}

impl Reader {
    pub(crate) fn open(
        ctx: &Ctx,
        spec: &TextSpec,
        vars: &[VarId],
        charge: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Option<Reader>> {
        Self::open_in(ctx, spec, vars, None, false, charge)
    }

    pub(crate) fn open_in(
        ctx: &Ctx,
        spec: &TextSpec,
        vars: &[VarId],
        subjects: Option<&[Id]>,
        lenient: bool,
        charge: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Option<Self>> {
        if spec.entity {
            super::entities::Reader::open(ctx, spec, vars, subjects, lenient, charge)
                .map(|r| r.map(Self::Entity))
        } else {
            LiteralReader::open_in(ctx, spec, vars, subjects, lenient, charge)
                .map(|r| r.map(Self::Literal))
        }
    }

    pub(crate) fn remaining(&self) -> usize {
        match self {
            Self::Literal(r) => r.remaining(),
            Self::Entity(r) => r.remaining(),
        }
    }

    pub(crate) fn decode_bytes(&self) -> usize {
        match self {
            Self::Literal(r) => r.decode_bytes(),
            Self::Entity(_) => 0,
        }
    }

    pub(crate) fn next(&mut self, ctx: &Ctx, cap: usize, table: &mut Table) -> Result<bool> {
        match self {
            Self::Literal(r) => r.next(ctx, cap, table),
            Self::Entity(r) => r.next(ctx, cap, table),
        }
    }
}

impl LiteralReader {
    fn open_in(
        ctx: &Ctx,
        spec: &TextSpec,
        vars: &[VarId],
        subjects: Option<&[Id]>,
        lenient: bool,
        charge: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Option<Self>> {
        let mut overlay_bytes = 0;
        let base = adjustment_base(&ctx.snap);
        let prepared = if let Some(base) = base {
            let Some(prepared) = prepare_adjusted(ctx, spec, subjects, lenient, base, &mut |n| {
                charge(n)?;
                overlay_bytes = n;
                Ok(())
            })?
            else {
                return Ok(None);
            };
            prepared
        } else {
            let Some(p) = prepare(ctx, spec, subjects, lenient)? else {
                return Ok(None);
            };
            Adjusted {
                visible: p.visible,
                pinned: false,
                dedup: spec.dedup && spec.limit.is_some_and(|n| n <= p.sh.config.max_hits),
                sh: p.sh,
                resolved: p.resolved.clone(),
                field: p.field,
                matchers: p.matchers,
                scope: p.scope,
            }
        };
        let limit = spec.limit.filter(|&n| n <= prepared.sh.config.max_hits);
        let hits = prepared.hits(ctx, base.unwrap_or(&ctx.snap), limit, &mut |n| {
            charge(
                overlay_bytes
                    .checked_add(n)
                    .ok_or_else(|| text_err("hit size overflow"))?,
            )
        })?;
        ctx.check_output_rows(hits.len())?;
        // Unlimited searches count visible documents against maxHits before
        // collapsing graph copies. A top-k search already collapsed them.
        let mut st = RowState::default();
        if spec.dedup && !prepared.dedup && !hits.is_empty() {
            let buckets = hits
                .len()
                .checked_mul(8)
                .and_then(|n| (n / 7).max(4).checked_next_power_of_two())
                .ok_or_else(|| text_err("triple set size overflow"))?;
            let seen = adjusted_hit_bytes(buckets, size_of::<[Id; 3]>() as u64 + 1)?;
            let retained = adjusted_hit_bytes(hits.capacity(), HIT_BYTES)?;
            charge(
                overlay_bytes
                    .checked_add(retained)
                    .and_then(|n| n.checked_add(seen))
                    .and_then(|n| n.checked_add(16))
                    .ok_or_else(|| text_err("text memory size overflow"))?,
            )?;
            st.seen = Some(FxHashSet::with_capacity_and_hasher(
                hits.len(),
                Default::default(),
            ));
        }
        Ok(Some(Self {
            spec: spec.clone(),
            vars: vars.to_vec(),
            sh: prepared.sh.clone(),
            resolved: prepared.resolved,
            field: prepared.field,
            matchers: prepared.matchers,
            hits,
            page: None,
            at: 0,
            st,
        }))
    }

    /// Consume a fresh per-literal search without interning its BM25
    /// scores or assembling rows for the two hidden hybrid outputs.
    pub(crate) fn visit_ranked(
        mut self,
        ctx: &Ctx,
        mut visit: impl FnMut(Id, Id, Score),
    ) -> Result<()> {
        debug_assert_eq!(self.at, 0);
        let out = Outputs::new(
            &self.spec,
            &self.vars,
            &self.resolved,
            &self.sh.ids,
            ctx.snap.mask.is_some(),
        );
        for page in self.hits.chunks(PAGE) {
            ctx.check()?;
            let terms = out.terms(ctx, &self.resolved, page)?;
            for (i, &(score, _)) in page.iter().enumerate() {
                if let Some([s, _, _, g]) =
                    out.visible_terms(ctx, &self.resolved, &terms, i, &mut self.st)?
                {
                    visit(s, g, score);
                }
            }
        }
        Ok(())
    }

    /// Maximum transient room for the next page, including the hash column.
    pub(crate) fn decode_bytes(&self) -> usize {
        self.remaining().min(PAGE) * (4 * size_of::<Id>() + size_of::<u64>() + DECODE_SCRATCH)
    }

    /// The hits not read yet, which bound the rows still to come.
    pub(crate) fn remaining(&self) -> usize {
        self.hits.len() - self.at
    }

    /// Append the next rows to `t` until it holds `cap` of them, and return whether the
    /// hits have ended.
    pub(crate) fn next(&mut self, ctx: &Ctx, cap: usize, t: &mut Table) -> Result<bool> {
        let out = Outputs::new(
            &self.spec,
            &self.vars,
            &self.resolved,
            &self.sh.ids,
            ctx.snap.mask.is_some(),
        );
        let first = t.len();
        loop {
            if t.len() >= cap || self.at >= self.hits.len() {
                break;
            }
            let start = match &self.page {
                Some((start, terms)) if self.at < start + terms.len() => *start,
                _ => {
                    self.page = None;
                    let end = self.hits.len().min(self.at + PAGE);
                    let terms = out.terms(ctx, &self.resolved, &self.hits[self.at..end])?;
                    self.page = Some((self.at, terms));
                    self.at
                }
            };
            let (_, terms) = self.page.as_ref().expect("a decoded page");
            let hits = &self.hits[start..start + terms.len()];
            let next = out.rows(
                ctx,
                &self.resolved,
                hits,
                terms,
                self.at - start,
                cap - t.len(),
                t,
                &mut self.st,
            )?;
            self.at = start + next;
        }
        let ended = self.at >= self.hits.len();
        if let (Some(opts), Some(c)) = (&self.spec.highlight, out.clit) {
            highlight(
                ctx,
                &self.resolved,
                self.field,
                opts,
                &self.matchers,
                &mut t.cols[c][first..],
                PAGE,
            )?;
        }
        if ended {
            self.st.finish();
            self.page = None;
        }
        Ok(ended)
    }
}

impl Drop for LiteralReader {
    fn drop(&mut self) {
        // the hits skipped before a consumer stopped early
        self.st.finish();
    }
}

/// Jena's highlight: each literal of `col` becomes its highlighted fragments. A literal
/// is highlighted once per call, and a literal interns to the same id at every call.
fn highlight(
    ctx: &Ctx,
    resolved: &Resolved,
    field: Field,
    opts: &super::HighlightOpts,
    matchers: &super::lucene::Matchers,
    col: &mut [Id],
    remember: usize,
) -> Result<()> {
    let mut analyzer = resolved
        .searcher
        .index()
        .tokenizer_for_field(field)
        .map_err(text_err)?;
    // Decode and intern in input order. Workers only transform disjoint
    // literal strings and never publish temporary IDs or change the snapshot.
    if col.len() >= 64
        && remember >= 64
        && ctx.mem_limit == u64::MAX
        && ctx.grant().is_none()
        && rayon::current_num_threads() > 1
    {
        use rayon::prelude::*;
        type Item = (Id, oxrdf::Literal, Option<String>);
        const CHUNK: usize = 64;
        let _tables = ctx.charge(
            (sparkles_budget::sizes::table_bytes_for::<(Id, Id)>(col.len().min(remember))
                + CHUNK * size_of::<Item>()) as u64,
        )?;
        let mut done = FxHashMap::default();
        done.reserve(col.len().min(remember));
        let mut pending = Vec::<Item>::with_capacity(CHUNK);
        // Keep a bounded memo even for eager pulls of many pages.
        for page in col.chunks_mut(remember) {
            done.clear();
            for part in page.chunks_mut(CHUNK) {
                ctx.check()?;
                let decode = ctx.charge(0)?;
                for &id in part.iter() {
                    if let std::collections::hash_map::Entry::Vacant(slot) = done.entry(id) {
                        slot.insert(id);
                        if let Some(oxrdf::Term::Literal(lit)) =
                            ctx.term_checked_into(id, &decode)?
                        {
                            pending.push((id, lit, None));
                        }
                    }
                }
                pending
                    .par_iter_mut()
                    .for_each_with(analyzer.clone(), |a, (_, lit, result)| {
                        *result = super::highlight::highlight(lit.value(), opts, matchers, a);
                    });
                for (id, lit, result) in pending.drain(..) {
                    if let Some(text) = result {
                        decode.add(text.len() as u64 + 64)?;
                        let value = match lit.language() {
                            Some(lang) => {
                                oxrdf::Literal::new_language_tagged_literal_unchecked(text, lang)
                            }
                            None => oxrdf::Literal::new_typed_literal(text, lit.datatype()),
                        };
                        done.insert(id, ctx.intern_term(&oxrdf::Term::Literal(value)));
                    }
                }
                for id in part {
                    *id = done[id];
                }
            }
        }
        return ctx.check();
    }
    let done_charge = ctx.charge(0)?;
    let mut done: FxHashMap<Id, Id> = Default::default();
    let mut charged = 0u64;
    for (i, id) in col.iter_mut().enumerate() {
        if i % 4096 == 4095 {
            ctx.check()?;
        }
        if let Some(&h) = done.get(id) {
            *id = h;
            continue;
        }
        let decode = ctx.charge(0)?;
        let h = match ctx.term_checked_into(*id, &decode)? {
            Some(oxrdf::Term::Literal(l)) => {
                match super::highlight::highlight(l.value(), opts, matchers, &mut analyzer) {
                    Some(text) => {
                        decode.add(text.len() as u64 + 64)?;
                        let lit = match l.language() {
                            Some(lang) => {
                                oxrdf::Literal::new_language_tagged_literal_unchecked(text, lang)
                            }
                            None => oxrdf::Literal::new_typed_literal(text, l.datatype()),
                        };
                        let interned = ctx.intern_term(&oxrdf::Term::Literal(lit));
                        drop(l);
                        drop(decode);
                        ctx.check()?;
                        interned
                    }
                    None => *id,
                }
            }
            _ => *id,
        };
        // a literal highlighted again interns to the same id
        if remember > 0 {
            if done.len() >= remember {
                done.clear();
            }
            if done.len() == done.capacity() {
                use sparkles_budget::sizes::{table_bytes_for, table_grown};
                let next = table_grown(done.capacity(), done.len(), 1);
                let need = table_bytes_for::<(Id, Id)>(next) as u64;
                done_charge.resize(charged.saturating_add(need))?;
                done.reserve(1);
                charged = need;
                done_charge.resize(charged)?;
            }
            done.insert(*id, h);
        }
        *id = h;
    }
    ctx.check()?;
    Ok(())
}

/// The subject terms live until the query and its scorers have been dropped.
struct Scoped<'a> {
    query: Box<dyn Query>,
    scorer_bitsets: usize,
    _subjects: Option<Charge<'a>>,
}

impl Scoped<'_> {
    // Tantivy packs documents in 64-bit buckets, including deleted slots.
    // Keep this charge until the segment scorer is dropped.
    fn charge_scorer<'a>(
        &self,
        ctx: &'a Ctx,
        reader: &tantivy::SegmentReader,
    ) -> Result<Charge<'a>> {
        let words = u64::from(reader.max_doc()).div_ceil(64);
        ctx.charge(adjusted_hit_bytes(
            self.scorer_bitsets,
            words * size_of::<u64>() as u64,
        )?)
    }
}

fn subject_terms<'a>(ctx: &'a Ctx, field: Field, ids: &[Id]) -> Result<(Vec<Term>, Charge<'a>)> {
    use crate::id::Tag;
    // As in the entity reader, allow for the term vectors, headers and
    // filter set. Literal indexes additionally store variable-length keys.
    let held = ctx.charge(adjusted_hit_bytes(ids.len(), 256)?)?;
    let mut terms = Vec::with_capacity(ids.len());
    for &id in ids {
        ctx.check()?;
        match id.tag() {
            Tag::BNode => {
                let key = term_key(&ctx.snap, id).expect("blank node key");
                terms.push(Term::from_field_bytes(field, &key));
            }
            Tag::Vocab | Tag::Delta => {
                // Admission must happen outside the vocabulary lock. Borrow
                // the key again to build the term directly, with room for
                // both its payload and the term set's automaton.
                let Some(len) = ctx.with_controlled_key(id, |k| Ok(k.len()))? else {
                    continue;
                };
                held.add(adjusted_hit_bytes(len, 2)?)?;
                if let Some(term) =
                    ctx.with_controlled_key(id, |k| Ok(Term::from_field_bytes(field, k)))?
                {
                    terms.push(term);
                }
            }
            _ => {}
        }
    }
    Ok((terms, held))
}

/// The parsed query restricted to the call's predicates, language, subject, the given
/// subjects and graphs. A subject the index cannot hold yields no match.
fn scoped<'a>(
    ctx: &'a Ctx,
    spec: &TextSpec,
    f: &super::imp::Fields,
    text: Box<dyn Query>,
    subjects: Option<&[Id]>,
    parsed_bitsets: usize,
) -> Result<Option<Scoped<'a>>> {
    let snap = &ctx.snap;
    let mut filters: Vec<(Occur, Box<dyn Query>)> = Vec::new();
    let str_terms = |field: Field, vals: &mut dyn Iterator<Item = String>| -> Box<dyn Query> {
        Box::new(TermSetQuery::new(
            vals.map(|v| Term::from_field_text(field, &v)),
        ))
    };
    if !spec.predicates.is_empty() {
        filters.push((
            Occur::Must,
            str_terms(f.p, &mut spec.predicates.iter().cloned()),
        ));
    }
    if let Some(lang) = &spec.lang {
        filters.push((
            Occur::Must,
            Box::new(TermQuery::new(
                Term::from_field_text(f.lang, lang),
                IndexRecordOption::Basic,
            )),
        ));
    }
    if let PathEnd::Const(s) = &spec.subject {
        let Some(k) = term_key(snap, *s) else {
            return Ok(None);
        };
        filters.push((
            Occur::Must,
            Box::new(TermQuery::new(
                Term::from_field_bytes(f.s, &k),
                IndexRecordOption::Basic,
            )),
        ));
    }
    let mut subject_charge = None;
    if let Some(ids) = subjects {
        let (keys, held) = subject_terms(ctx, f.s, ids)?;
        if keys.is_empty() {
            return Ok(None);
        }
        subject_charge = Some(held);
        filters.push((Occur::Must, Box::new(TermSetQuery::new(keys))));
    }
    let default_term = || Term::from_field_text(f.g, DEFAULT_GRAPH_IRI);
    match &spec.graph {
        GraphFilter::All => {}
        GraphFilter::Default => filters.push((
            Occur::Must,
            Box::new(TermQuery::new(default_term(), IndexRecordOption::Basic)),
        )),
        GraphFilter::Named => filters.push((
            Occur::MustNot,
            Box::new(TermQuery::new(default_term(), IndexRecordOption::Basic)),
        )),
        GraphFilter::One(g) => {
            let names: Vec<String> = graph_name(snap, Id(*g)).into_iter().collect();
            filters.push((Occur::Must, str_terms(f.g, &mut names.into_iter())));
        }
        GraphFilter::Set(_) | GraphFilter::PreparedSet(_) => {
            let names: Vec<String> = spec
                .graph
                .set_ids()
                .unwrap()
                .iter()
                .filter_map(|g| graph_name(snap, Id(*g)))
                .collect();
            filters.push((Occur::Must, str_terms(f.g, &mut names.into_iter())));
        }
    }
    if filters.is_empty() {
        return Ok(Some(Scoped {
            query: text,
            scorer_bitsets: parsed_bitsets,
            _subjects: None,
        }));
    }
    // Each term set above targets one field. Its automaton scorer builds
    // one bitset, even if another clause matches no documents.
    let bitsets = filters
        .iter()
        .filter(|(_, q)| q.is::<TermSetQuery>())
        .count();
    let mut must = vec![(Occur::Must, text)];
    let has_positive = filters.iter().any(|(o, _)| *o == Occur::Must);
    let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
    for (o, q) in filters {
        match o {
            Occur::Must => clauses.push((Occur::Must, q)),
            other => must.push((other, q)),
        }
    }
    if has_positive {
        // the filters match without adding to the score
        must.push((
            Occur::Must,
            Box::new(ConstScoreQuery::new(
                Box::new(BooleanQuery::new(clauses)),
                0.0,
            )),
        ));
    }
    Ok(Some(Scoped {
        query: Box::new(BooleanQuery::new(must)),
        scorer_bitsets: parsed_bitsets
            .checked_add(bitsets)
            .ok_or_else(|| text_err("scorer bitset count overflow"))?,
        _subjects: subject_charge,
    }))
}

/// Where a call's outputs go, and which of a hit's terms they need.
struct Outputs<'a> {
    vars: &'a [VarId],
    /// output columns of the subject, score, literal, graph slot, `GRAPH ?g` and property
    cs: Option<usize>,
    cscore: Option<usize>,
    clit: Option<usize>,
    cg_out: Option<usize>,
    cgv: Option<usize>,
    cprop: Option<usize>,
    crank: Option<usize>,
    need: Need,
    ids: &'a IdCache,
}

/// The columns a search reads. A document the searcher may hold for a quad the snapshot
/// lacks needs all four terms and the hash of its subject and object, to be checked.
#[derive(Clone, Copy)]
struct Need {
    s: bool,
    p: bool,
    o: bool,
    g: bool,
    hash: bool,
}

/// The terms of a list of hits (`Id::UNDEF` where a term is missing or not read).
#[derive(Default)]
struct HitTerms {
    s: Vec<Id>,
    p: Vec<Id>,
    o: Vec<Id>,
    g: Vec<Id>,
    /// see [`super::imp::doc_hash`] (only with `Need::hash`)
    hash: Vec<u64>,
    _lease: Option<crate::sparql::query_memory::QueryMemoryLease>,
}

impl HitTerms {
    /// The hits whose terms these are.
    fn len(&self) -> usize {
        self.s.len()
    }
}

impl<'a> Outputs<'a> {
    fn new(
        spec: &'a TextSpec,
        vars: &'a [VarId],
        resolved: &Resolved,
        ids: &'a IdCache,
        masked: bool,
    ) -> Outputs<'a> {
        let col = |v: Option<VarId>| v.and_then(|v| vars.iter().position(|x| *x == v));
        let cs = match spec.subject {
            PathEnd::Var(v) => col(Some(v)),
            PathEnd::Const(_) => None,
        };
        let (cscore, clit, cg_out, cgv, cprop) = (
            col(spec.score),
            col(spec.literal),
            col(spec.graph_out),
            col(spec.graph_var),
            col(spec.prop),
        );
        let crank = col(spec.rank);
        let hash = !resolved.uncertain.is_empty();
        // a view that hides triples checks every hit's quad against its mask
        let all = hash || masked;
        let need = Need {
            s: cs.is_some() || spec.dedup || all,
            p: cprop.is_some() || spec.dedup || all,
            o: clit.is_some() || spec.dedup || all,
            g: cg_out.is_some() || cgv.is_some() || all,
            hash,
        };
        Outputs {
            vars,
            cs,
            cscore,
            clit,
            cg_out,
            cgv,
            cprop,
            crank,
            need,
            ids,
        }
    }

    /// The terms of `hits` that the outputs need.
    fn terms(
        &self,
        ctx: &Ctx,
        resolved: &Resolved,
        hits: &[(Score, DocAddress)],
    ) -> Result<HitTerms> {
        hit_terms(ctx, resolved, self.ids, hits, self.need)
    }

    /// Resolve visibility and merged-graph deduplication before either a
    /// property-function row or a hybrid ranking consumes the hit.
    fn visible_terms(
        &self,
        ctx: &Ctx,
        resolved: &Resolved,
        terms: &HitTerms,
        i: usize,
        st: &mut RowState,
    ) -> Result<Option<[Id; 4]>> {
        let snap = &ctx.snap;
        let need = self.need;
        let (s, p, o, g) = (terms.s[i], terms.p[i], terms.o[i], terms.g[i]);
        let hash = if need.hash { terms.hash[i] } else { 0 };
        // a document the searcher may hold for a quad this snapshot does not have
        // (whose terms it may not have either)
        let uncertain = need.hash && resolved.uncertain.contains(&hash);
        let missing = (need.s && s == Id::UNDEF)
            || (need.p && p == Id::UNDEF)
            || (need.o && o == Id::UNDEF)
            || (need.g && g == Id::UNDEF);
        if missing {
            st.stale_hits += usize::from(!uncertain);
            return Ok(None);
        }
        if uncertain && !snap.contains(&[s, p, o, g])? {
            return Ok(None);
        }
        if snap
            .mask
            .as_ref()
            .is_some_and(|m| m.hides(&[s.0, p.0, o.0, g.0]))
        {
            return Ok(None);
        }
        if st.seen.as_mut().is_some_and(|seen| !seen.insert([s, p, o])) {
            return Ok(None);
        }
        Ok(Some([s, p, o, g]))
    }

    /// Append the output rows of `hits[from..]` (best first) to `t`, at most `want` of
    /// them, and return the position of the first hit not read. `terms` are the terms of
    /// `hits`, and `st` carries what a row depends on from the hits before `from`.
    #[allow(clippy::too_many_arguments)]
    fn rows(
        &self,
        ctx: &Ctx,
        resolved: &Resolved,
        hits: &[(Score, DocAddress)],
        terms: &HitTerms,
        from: usize,
        want: usize,
        t: &mut Table,
        st: &mut RowState,
    ) -> Result<usize> {
        // a score interns to the same id at every call
        let mut last_score = None;
        let mut row = vec![Id::UNDEF; self.vars.len()];
        let mut added = 0;
        let mut i = from;
        while i < hits.len() {
            if (i - from).is_multiple_of(128) {
                ctx.check()?;
            }
            if added >= want {
                break;
            }
            let score = hits[i].0;
            let terms = self.visible_terms(ctx, resolved, terms, i, st)?;
            i += 1;
            let Some([s, p, o, g]) = terms else { continue };
            row.fill(Id::UNDEF);
            if let Some(c) = self.cs {
                row[c] = s;
            }
            if let Some(c) = self.cscore {
                let bits = score.to_bits();
                row[c] = match last_score {
                    Some((previous, id)) if previous == bits => id,
                    _ => {
                        let id =
                            ctx.intern_value(&crate::sparql::value::Value::Float(score.into()));
                        last_score = Some((bits, id));
                        id
                    }
                };
            }
            if let Some(c) = self.clit {
                row[c] = o;
            }
            if let Some(c) = self.cg_out {
                row[c] = graph_term(ctx, g, &mut st.default_graph);
            }
            if let Some(c) = self.cgv {
                if row[c] != Id::UNDEF && row[c] != g {
                    continue; // ?g used both as GRAPH ?g and as the graph slot
                }
                row[c] = g;
            }
            if let Some(c) = self.cprop {
                row[c] = p;
            }
            if let Some(c) = self.crank {
                let r = match st.rank {
                    Some((bits, r)) if bits == score.to_bits() => r,
                    _ => st.emitted + 1,
                };
                st.rank = Some((score.to_bits(), r));
                row[c] = Id::from_i64(r as i64).expect("a rank fits an inline integer");
            }
            t.push_row(&row);
            added += 1;
            st.emitted += 1;
        }
        Ok(i)
    }
}

/// What a row depends on from the hits before it, kept across the calls that decode one
/// hit list: the triples seen (with a merged default graph), the rank of the last score,
/// and the rows emitted so far.
#[derive(Default)]
struct RowState {
    seen: Option<FxHashSet<[Id; 3]>>,
    default_graph: Option<Id>,
    stale_hits: usize,
    /// the rank of the rows with the last score: tied rows share the first one's
    rank: Option<(u32, usize)>,
    emitted: usize,
}

impl RowState {
    /// Report the hits skipped because their terms are not in the snapshot.
    fn finish(&mut self) {
        let stale_hits = std::mem::take(&mut self.stale_hits);
        if stale_hits > 0 {
            tracing::warn!(
                target: "sparkles::text::search",
                "text:query skipped {stale_hits} hits whose terms are not in the snapshot"
            );
        }
    }
}

/// The graph slot's value for graph `g`: the default graph is named by its IRI.
fn graph_term(ctx: &Ctx, g: Id, default_graph: &mut Option<Id>) -> Id {
    if g != Id::DEFAULT_GRAPH {
        return g;
    }
    *default_graph.get_or_insert_with(|| {
        ctx.intern_term(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            DEFAULT_GRAPH_IRI,
        )))
    })
}

/// The terms of `hits` that `need` asks for, segment by segment.
fn hit_terms(
    ctx: &Ctx,
    resolved: &Resolved,
    cache: &IdCache,
    hits: &[(Score, DocAddress)],
    need: Need,
) -> Result<HitTerms> {
    let snap = &ctx.snap;
    let n = hits.len();
    let term_bytes = adjusted_hit_bytes(
        n,
        (4 * size_of::<Id>() + usize::from(need.hash) * size_of::<u64>()) as u64,
    )?;
    let mut out = HitTerms {
        _lease: Some(ctx.memory_lease(term_bytes)?),
        s: vec![Id::UNDEF; n],
        p: vec![Id::UNDEF; n],
        o: vec![Id::UNDEF; n],
        g: vec![Id::UNDEF; n],
        hash: if need.hash { vec![0; n] } else { Vec::new() },
    };
    if !(need.s || need.p || need.o || need.g) {
        return Ok(out);
    }
    // Keep scratch credit only during decoding. Each column is decoded in turn.
    // The ordinal cache miss path simultaneously holds the result, missing positions,
    // requested ordinals and their decoded ids.
    let _scratch = ctx.charge(adjusted_hit_bytes(n, DECODE_SCRATCH as u64)?)?;
    // hit positions in (segment, doc) order
    let mut order: Vec<u32> = (0..n as u32).collect();
    order.sort_unstable_by_key(|&i| hits[i as usize].1);
    let mut docs = Vec::with_capacity(n);
    let mut start = 0;
    while start < n {
        ctx.check()?;
        let seg = hits[order[start] as usize].1.segment_ord;
        let end = start
            + order[start..]
                .iter()
                .take_while(|&&i| hits[i as usize].1.segment_ord == seg)
                .count();
        let run = &order[start..end];
        docs.clear();
        docs.extend(run.iter().map(|&i| hits[i as usize].1.doc_id));
        let ff = resolved.segment(seg).fast_fields();
        let bytes = |name: &str| -> Result<BytesColumn> {
            ff.bytes(name)
                .map_err(text_err)?
                .ok_or_else(|| text_err(format!("no {name} column")))
        };
        let strs = |name: &str| -> Result<BytesColumn> {
            Ok(ff
                .str(name)
                .map_err(text_err)?
                .ok_or_else(|| text_err(format!("no {name} column")))?
                .into())
        };
        let segment = resolved.segment(seg).segment_id();
        // subjects and objects: from the id cache, or looked up and cached; with
        // documents to check against the snapshot, their keys are hashed too
        for (on, column, ids) in [
            (need.s, Column::S, &mut out.s),
            (need.o, Column::O, &mut out.o),
        ] {
            if !on {
                continue;
            }
            let col = bytes(column.name())?;
            let ords = Ords::of(&col, &docs);
            let lookup = |k: &[u8]| match column {
                Column::S => subject_id(snap, k),
                Column::O => snap.lookup_key(k).unwrap_or(Id::UNDEF),
            };
            if need.hash {
                let mut vals = Vec::with_capacity(ords.distinct.len());
                decode(&col, &ords.distinct, |k| {
                    let h = key_hash(k);
                    let h = if column == Column::O {
                        h.rotate_left(32)
                    } else {
                        h
                    };
                    vals.push((lookup(k), h));
                })?;
                for (&i, v) in run.iter().zip(ords.per_doc(&vals, (Id::UNDEF, 0))) {
                    ids[i as usize] = v.0;
                    out.hash[i as usize] ^= v.1;
                }
            } else if resolved.adjusted {
                let mut vals = Vec::with_capacity(ords.distinct.len());
                decode(&col, &ords.distinct, |k| vals.push(lookup(k)))?;
                for (&i, id) in run.iter().zip(ords.per_doc(&vals, Id::UNDEF)) {
                    ids[i as usize] = id;
                }
            } else {
                let key = (segment, column);
                let vals = cache.ids(snap.generation.uid, key, &ords.distinct, |missing| {
                    let mut v = Vec::with_capacity(missing.len());
                    decode(&col, missing, |k| v.push(lookup(k)))?;
                    Ok(v)
                })?;
                for (&i, id) in run.iter().zip(ords.per_doc(&vals, Id::UNDEF)) {
                    ids[i as usize] = id;
                }
            }
        }
        if need.p {
            let vals = per_doc(&strs("p")?, &docs, Id::UNDEF, |k| {
                std::str::from_utf8(k)
                    .ok()
                    .and_then(|p| snap.lookup_iri(p))
                    .unwrap_or(Id::UNDEF)
            })?;
            for (&i, id) in run.iter().zip(vals) {
                out.p[i as usize] = id;
            }
        }
        if need.g {
            let vals = per_doc(&strs("g")?, &docs, Id::UNDEF, |k| {
                std::str::from_utf8(k)
                    .ok()
                    .and_then(|g| graph_id(snap, g))
                    .unwrap_or(Id::UNDEF)
            })?;
            for (&i, id) in run.iter().zip(vals) {
                out.g[i as usize] = id;
            }
        }
        start = end;
    }
    Ok(out)
}

/// The term ordinals some documents have in a dictionary-encoded column.
struct Ords {
    /// the distinct ordinals, ascending
    distinct: Vec<u64>,
    /// each document's ordinal
    of_doc: Vec<Option<u64>>,
}

impl Ords {
    fn of(col: &BytesColumn, docs: &[DocId]) -> Ords {
        let mut of_doc = vec![None; docs.len()];
        col.ords().first_vals(docs, &mut of_doc);
        let mut distinct = Vec::with_capacity(docs.len());
        distinct.extend(of_doc.iter().flatten().copied());
        distinct.sort_unstable();
        distinct.dedup();
        Ords { distinct, of_doc }
    }

    /// Each document's value, given the values of the distinct ordinals.
    fn per_doc<'a, T: Copy>(&'a self, vals: &'a [T], missing: T) -> impl Iterator<Item = T> + 'a {
        self.of_doc.iter().map(move |o| {
            o.and_then(|o| vals.get(self.distinct.binary_search(&o).ok()?).copied())
                .unwrap_or(missing)
        })
    }
}

/// Decode the terms of ascending ordinals, in order: the vocabulary's order too, so the
/// lookups that follow touch its blocks in order.
fn decode(col: &BytesColumn, ords: &[u64], mut f: impl FnMut(&[u8])) -> Result<()> {
    col.dictionary()
        .sorted_ords_to_term_cb(ords, &mut f)
        .map_err(text_err)?;
    Ok(())
}

/// The value of `f` for the term each of `docs` (ascending) has in a dictionary-encoded
/// column, or `missing`. Each distinct term is decoded and passed to `f` once.
fn per_doc<T: Copy>(
    col: &BytesColumn,
    docs: &[DocId],
    missing: T,
    mut f: impl FnMut(&[u8]) -> T,
) -> Result<Vec<T>> {
    let ords = Ords::of(col, docs);
    let mut vals = Vec::with_capacity(ords.distinct.len());
    decode(col, &ords.distinct, |k| vals.push(f(k)))?;
    Ok(ords.per_doc(&vals, missing).collect())
}

/// A column whose terms the id cache holds.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Column {
    S,
    O,
}

impl Column {
    fn name(self) -> &'static str {
        match self {
            Column::S => "s",
            Column::O => "o",
        }
    }
}

/// A text column of one segment.
type ColumnKey = (tantivy::index::SegmentId, Column);
const ORDINALS: usize = 256;
const ID_CACHE_BYTES: usize = 16 << 20;
type PageSlot = Option<Box<OrdinalPage>>;
/// A page belongs to exactly one segment, column and aligned ordinal interval.
struct OrdinalPage {
    key: ColumnKey,
    base: u64,
    ids: [Id; ORDINALS],
}

#[derive(Default)]
pub(crate) struct IdCache(parking_lot::Mutex<IdCacheState>);

/// Direct mapping evicts just one page on collision. The byte limit covers both
/// the slot directory and every allocated page, including partially filled ones.
#[derive(Default)]
struct IdCacheState {
    generation: u64,
    slots: Box<[PageSlot]>,
}

impl IdCacheState {
    fn new(generation: u64, budget: usize) -> Self {
        let count = budget / (size_of::<PageSlot>() + size_of::<OrdinalPage>());
        Self {
            generation,
            slots: std::iter::repeat_with(|| None).take(count).collect(),
        }
    }

    fn location(&self, key: ColumnKey, ord: u64) -> Option<(usize, u64, usize)> {
        use std::hash::BuildHasher;
        if self.slots.is_empty() {
            return None;
        }
        let base = ord / ORDINALS as u64;
        let hash = rustc_hash::FxBuildHasher.hash_one((key, base));
        Some((
            hash as usize % self.slots.len(),
            base,
            ord as usize % ORDINALS,
        ))
    }

    fn get(&self, key: ColumnKey, ord: u64) -> Option<Id> {
        let (slot, base, i) = self.location(key, ord)?;
        let page = self.slots[slot].as_ref()?;
        (page.key == key && page.base == base && page.ids[i] != Id::UNDEF).then_some(page.ids[i])
    }

    fn put(&mut self, key: ColumnKey, ord: u64, id: Id) {
        let Some((slot, base, i)) = self.location(key, ord) else {
            return;
        };
        let page = self.slots[slot].get_or_insert_with(|| {
            Box::new(OrdinalPage {
                key,
                base,
                ids: [Id::UNDEF; ORDINALS],
            })
        });
        if page.key != key || page.base != base {
            page.key = key;
            page.base = base;
            page.ids.fill(Id::UNDEF);
        }
        page.ids[i] = id;
    }
}

impl IdCache {
    /// The ids of the distinct ascending ordinals `ords` of a segment's column: cached,
    /// or else from `lookup`, which gets the missing ordinals (ascending) and returns
    /// their ids in order (`Id::UNDEF` for a term not found).
    fn ids(
        &self,
        generation: u64,
        key: (tantivy::index::SegmentId, Column),
        ords: &[u64],
        lookup: impl FnOnce(&[u64]) -> Result<Vec<Id>>,
    ) -> Result<Vec<Id>> {
        let mut out = vec![Id::UNDEF; ords.len()];
        let mut missing = Vec::with_capacity(ords.len());
        {
            let mut st = self.0.lock();
            if st.generation != generation || st.slots.is_empty() {
                *st = IdCacheState::new(generation, ID_CACHE_BYTES);
            }
            for (i, &o) in ords.iter().enumerate() {
                match st.get(key, o) {
                    Some(id) => out[i] = id,
                    None => missing.push(i),
                }
            }
        }
        if missing.is_empty() {
            return Ok(out);
        }
        let want: Vec<u64> = missing.iter().map(|&i| ords[i]).collect();
        let found = lookup(&want)?;
        let mut st = self.0.lock();
        if st.generation == generation {
            for (&o, &id) in want.iter().zip(&found) {
                if id != Id::UNDEF {
                    st.put(key, o, id);
                }
            }
        }
        drop(st);
        for (i, id) in missing.into_iter().zip(found) {
            out[i] = id;
        }
        Ok(out)
    }
}

/// The id of a document's subject key (`_` and the big-endian id for a blank node).
fn subject_id(snap: &Snapshot, k: &[u8]) -> Id {
    match k.split_first() {
        Some((b'_', rest)) if rest.len() == 8 => {
            Id::bnode(u64::from_be_bytes(rest.try_into().unwrap()))
        }
        _ => snap.lookup_key(k).unwrap_or(Id::UNDEF),
    }
}

/// The id of a document's graph name.
fn graph_id(snap: &Snapshot, g: &str) -> Option<Id> {
    if g == DEFAULT_GRAPH_IRI {
        Some(Id::DEFAULT_GRAPH)
    } else if let Some(label) = g.strip_prefix("_:") {
        crate::store::parse_bnode_label(label)
    } else {
        snap.lookup_iri(g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::triples::Mask;
    use crate::store::{Store, StoreOptions};
    use crate::text::TextConfig;
    use std::sync::OnceLock;

    impl Adjusted<'_> {
        /// Exhaustive reference implementation: decodes columns and checks visibility
        /// for every alive hit before heap admission.
        fn hits_exhaustive(
            &self,
            ctx: &Ctx,
            base: &Snapshot,
            top: Option<usize>,
        ) -> Result<Vec<(Score, DocAddress)>> {
            let resolved = &self.resolved;
            let snap = &ctx.snap;
            let committed_stats = CommittedStats(&resolved.searcher);
            let local = self.visible.as_ref().map(|visible| visible::Stats {
                ctx,
                resolved,
                visible,
            });
            let stats: &dyn Bm25StatisticsProvider = match &local {
                Some(s) => s,
                None => &committed_stats,
            };
            let max = self.sh.config.max_hits;
            let cap = top.unwrap_or(max);
            let mut total = 0u64;
            let mut hits = BinaryHeap::new();
            let mut segment = 0u32;
            for (searcher, committed) in std::iter::once((&resolved.searcher, true))
                .chain(resolved.overlay.as_ref().map(|overlay| (overlay, false)))
            {
                let weight = self
                    .scope
                    .query
                    .weight(EnableScoring::enabled_from_statistics_provider(
                        stats, searcher,
                    ))
                    .map_err(text_err)?;
                for reader in searcher.segment_readers() {
                    let mut scorer = weight.scorer(reader, 1.0).map_err(text_err)?;
                    let alive = reader.alive_bitset();
                    let mut all = Vec::new();
                    let mut doc = scorer.doc();
                    while doc != TERMINATED {
                        if alive.is_none_or(|set| set.is_alive(doc))
                            && self
                                .visible
                                .as_ref()
                                .is_none_or(|v| v.contains(segment as usize, doc))
                        {
                            all.push((scorer.score(), DocAddress::new(segment, doc)));
                        }
                        doc = scorer.advance();
                    }
                    if !all.is_empty() {
                        let terms = hit_terms(
                            ctx,
                            resolved,
                            &self.sh.ids,
                            &all,
                            Need {
                                s: true,
                                p: true,
                                o: true,
                                g: true,
                                hash: false,
                            },
                        )?;
                        for (i, &(score, address)) in all.iter().enumerate() {
                            let quad = [terms.s[i], terms.p[i], terms.o[i], terms.g[i]];
                            if quad.contains(&Id::UNDEF)
                                || (committed && !self.pinned && !base.contains(&quad)?)
                                || !snap.contains(&quad)?
                                || snap
                                    .mask
                                    .as_ref()
                                    .is_some_and(|m| m.hides(&quad.map(|id| id.0)))
                            {
                                continue;
                            }
                            if top.is_none() {
                                total += 1;
                                if total > max as u64 {
                                    continue;
                                }
                            }
                            let hit = RankedHit(
                                score,
                                address,
                                self.visible
                                    .as_ref()
                                    .map(|_| logical_key(ctx, quad))
                                    .transpose()?,
                            );
                            if hits.len() == cap {
                                if let Some(mut worst) = hits.peek_mut()
                                    && hit < *worst
                                {
                                    *worst = hit;
                                }
                            } else {
                                hits.push(hit);
                            }
                        }
                    }
                    segment += 1;
                }
            }
            if total > max as u64 {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Rows,
                    limit: max as u64,
                    requested: total,
                }));
            }
            Ok(hits
                .into_sorted_vec()
                .into_iter()
                .map(|h| (h.0, h.1))
                .collect())
        }
    }

    fn text_spec(query: &str, limit: Option<usize>) -> TextSpec {
        TextSpec {
            entity: false,
            subject: PathEnd::Var(0),
            query: query.to_owned(),
            query_var: None,
            predicates: Vec::new(),
            lang: None,
            limit,
            score: Some(1),
            literal: Some(2),
            graph_out: None,
            graph_var: None,
            prop: None,
            rank: Some(3),
            highlight: None,
            graph: GraphFilter::All,
            dedup: false,
        }
    }

    fn make_mask(id: u64, mut hidden: Vec<[u64; 4]>) -> Arc<Mask> {
        hidden.sort_unstable();
        hidden.dedup();
        Arc::new(Mask {
            source: None,
            id,
            key: format!("test-mask-{id}"),
            hidden,
            retained: 0,
            text_delta: None,
            cache_link: OnceLock::new(),
            session_hold: None,
        })
    }

    fn hit_bits(hits: &[(Score, DocAddress)]) -> Vec<(u32, DocAddress)> {
        hits.iter().map(|&(s, a)| (s.to_bits(), a)).collect()
    }

    #[test]
    fn warm_single_graph_entity_limit_one_admits_the_filter_bitset() {
        use crate::io::{RdfFormat, Source};
        use sparkles_text::entity::{EntityConfig, EntityFieldConfig};

        let store = Store::in_memory(StoreOptions::default());
        let data: String = (0..1025)
            .map(|i| format!("<urn:s{i}> <urn:label> \"fox\" <urn:g> .\n"))
            .collect();
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let config = EntityConfig::new(vec![EntityFieldConfig::new("label", ["urn:label"])]);
        store
            .enable_text(TextConfig {
                entities: Some(config.try_into().unwrap()),
                ..Default::default()
            })
            .unwrap();
        let snap = store.snapshot();
        let mut spec = text_spec("fox", Some(1));
        spec.entity = true;
        spec.graph = GraphFilter::One(snap.lookup_iri("urn:g").unwrap().0);
        let warm = search(&Ctx::new(snap.clone()), &spec, &[0]).unwrap();
        assert_eq!(warm.len(), 1);

        // One encoded graph key, one retained hit and one 1,025-slot
        // bitset, including the final partially occupied word.
        let bytes = 256 + 256 + 1025u64.div_ceil(64) * 8;
        // Isolate scorer admission from output row and score interning costs.
        let open = |ctx: &Ctx| -> Result<usize> {
            let held = ctx.charge(0)?;
            let reader = Reader::open(ctx, &spec, &[0], &mut |n| held.resize(n))?.unwrap();
            Ok(reader.remaining())
        };
        let mut tight = Ctx::new(snap.clone());
        tight.mem_limit = bytes - 1;
        let Err(Error::BudgetExceeded(b)) = open(&tight) else {
            panic!("the graph filter must be admitted before scoring");
        };
        assert_eq!(b.kind, crate::BudgetKind::Memory);
        assert_eq!(b.requested, bytes);
        assert_eq!(tight.live_bytes(), 0);

        let mut exact = Ctx::new(snap);
        exact.mem_limit = bytes;
        assert_eq!(open(&exact).unwrap(), 1);
        assert_eq!(exact.live_bytes(), 0);
    }

    #[test]
    fn count_documents_polls_inside_a_segment() {
        use crate::io::{RdfFormat, Source};
        let store = Store::in_memory(StoreOptions::default());
        let data: String = (0..1024)
            .map(|i| format!("<urn:s{i}> <urn:label> \"fox\" .\n"))
            .collect();
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.enable_text(TextConfig::default()).unwrap();
        let ctx = Ctx::new(store.snapshot());
        let mut spec = text_spec("fox", None);
        // The default graph adds a required clause to the term query.
        spec.graph = GraphFilter::Default;
        assert_eq!(count_documents(&ctx, &spec).unwrap(), Some(1024));
        CANCEL_COUNT_AFTER.set(128);
        let result = count_documents(&ctx, &spec);
        CANCEL_COUNT_AFTER.set(0);
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(ctx.live_bytes(), 0);
    }

    #[test]
    fn scorer_admits_parsed_and_scoped_segment_bitsets_even_without_hits() {
        use crate::io::{RdfFormat, Source};
        let store = Store::in_memory(StoreOptions::default());
        let data: String = (0..1025)
            .map(|i| format!("<urn:s{i}> <urn:label> \"fox\" .\n"))
            .collect();
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.enable_text(TextConfig::default()).unwrap();
        let snap = store.snapshot();
        let ids = [snap.lookup_iri("urn:s0").unwrap()];
        let ctx = Ctx::new(snap.clone());
        let max_doc = prepare(&ctx, &text_spec("absent", Some(1)), None, false)
            .unwrap()
            .unwrap()
            .resolved
            .searcher
            .segment_readers()
            .iter()
            .map(|r| r.max_doc())
            .max()
            .unwrap();
        // The scoped cases retain one subject term alongside the scorer
        // bitsets. Derive its payload independently from the document key.
        let subject_bytes = 256 + 2 * term_key(&snap, ids[0]).unwrap().len() as u64;
        let one = u64::from(max_doc).div_ceil(64) * 8;
        eprintln!("max_doc={max_doc} bytes_per_scorer_bitset={one}");
        for (query, scoped, bitsets) in [
            ("absent*", false, 1),
            ("ab?ent", false, 1),
            ("/absent.*/", false, 1),
            ("[x TO z]", false, 1),
            ("[x TO *]", false, 1),
            (r#""absent"*"#, false, 1),
            ("(absent* OR /missing.*/)^2 -[x TO z]", false, 3),
            ("absent", true, 2),
            ("absent* OR [x TO z]", true, 4),
            ("absent", false, 0),
            ("absent AND [* TO *]", false, 0),
            (r#""absent word"*"#, false, 0),
        ] {
            let mut spec = text_spec(query, Some(1));
            let subjects = scoped.then_some(ids.as_slice());
            if scoped {
                spec.predicates.push("urn:label".into());
            }
            let bytes = one * bitsets + if scoped { subject_bytes } else { 0 };
            if bytes > 0 {
                let mut ctx = Ctx::new(snap.clone());
                ctx.mem_limit = bytes - 1;
                if !scoped {
                    assert!(
                        matches!(count_documents(&ctx, &spec), Err(Error::BudgetExceeded(b))
                        if b.kind == crate::BudgetKind::Memory && b.requested == bytes)
                    );
                    assert_eq!(ctx.live_bytes(), 0);
                }
                let result = search_in(&ctx, &spec, &[0], subjects, false);
                let Err(Error::BudgetExceeded(b)) = result else {
                    panic!("{query} must reserve {bytes} bytes before visiting any hits");
                };
                assert_eq!(b.kind, crate::BudgetKind::Memory);
                assert_eq!(b.requested, bytes, "{query}");
                assert_eq!(ctx.live_bytes(), 0);
            }
            let mut ctx = Ctx::new(snap.clone());
            ctx.mem_limit = bytes.max(1);
            if !scoped {
                assert_eq!(count_documents(&ctx, &spec).unwrap(), Some(0));
            }
            assert!(
                search_in(&ctx, &spec, &[0], subjects, false)
                    .unwrap()
                    .is_empty(),
                "{query}"
            );
            assert_eq!(ctx.live_bytes(), 0);
        }
    }

    #[test]
    fn ordinal_eviction_is_page_local_and_byte_bounded() {
        let segment =
            tantivy::index::SegmentId::from_uuid_string("a5c4dfcbdfe645089129e308e26d5523")
                .unwrap();
        let key = (segment, Column::S);
        let bytes = size_of::<PageSlot>() + size_of::<OrdinalPage>();
        let mut tiny = IdCacheState::new(1, bytes - 1);
        tiny.put(key, 1, Id(10));
        assert_eq!(tiny.get(key, 1), None);
        let mut cache = IdCacheState::new(1, bytes);
        cache.put(key, 1, Id(10));
        cache.put(key, 2, Id(20));
        assert_eq!(cache.get(key, 1), Some(Id(10)));
        for page in 1..10000 {
            let ord = page * ORDINALS as u64 + 2;
            cache.put(key, ord, Id(page));
            assert_eq!(cache.get(key, ord), Some(Id(page)));
            assert_eq!(cache.get(key, ord - ORDINALS as u64), None);
            assert_eq!(cache.get(key, 1), None);
            assert_eq!(cache.get((segment, Column::O), ord), None);
        }
        assert_eq!(cache.slots.len(), 1);
        eprintln!("ordinal cache bytes={bytes} page replacements=9999");
        let shared = IdCache::default();
        for generation in [1, 2, 1] {
            let ids = shared
                .ids(generation, key, &[1, 2], |_| {
                    Ok(vec![Id(generation), Id::UNDEF])
                })
                .unwrap();
            assert_eq!(ids, [Id(generation), Id::UNDEF]);
            shared
                .ids(generation, key, &[1, 2], |ords| {
                    assert_eq!(ords, [2]);
                    Ok(vec![Id(42)])
                })
                .unwrap();
        }
    }

    #[test]
    fn segment_ranking_bounds_overflow_and_checks_masks_and_duplicates_before_topk() {
        let store = Store::in_memory(StoreOptions::default());
        store
            .enable_text(TextConfig {
                max_hits: 8,
                ..Default::default()
            })
            .unwrap();
        let mut hidden = Vec::new();
        for batch in 0..4 {
            let mut tx = store.write();
            for i in 0..128 {
                let (subject, text) = if i == 0 {
                    (format!("urn:hidden:{batch}"), "quokka quokka quokka quokka")
                } else if i < 127 {
                    ("urn:duplicate".into(), "quokka quokka")
                } else {
                    (format!("urn:other:{batch}"), "quokka and other words")
                };
                let q = oxrdf::Quad::new(
                    oxrdf::NamedNode::new_unchecked(subject),
                    oxrdf::NamedNode::new_unchecked("urn:label"),
                    oxrdf::Literal::from(text),
                    oxrdf::NamedNode::new_unchecked(format!("urn:g:{batch}:{i}")),
                );
                let quad = tx.encode_quad(&q, &mut Default::default()).unwrap();
                if i == 0 {
                    hidden.push(quad.map(|v| v.0));
                }
                assert!(tx.insert(quad).unwrap());
            }
            tx.commit().unwrap();
            // Resolve each revision independently to preserve segment boundaries.
            let ctx = Ctx::new(store.snapshot());
            search(&ctx, &text_spec("quokka", Some(1)), &[0, 1, 2, 3]).unwrap();
        }
        let mut snap = (*store.snapshot()).clone();
        snap.mask = Some(make_mask(42, hidden));
        let ctx = Ctx::new(Arc::new(snap));
        let mut peak = 0;
        let mut track = |bytes| {
            peak = peak.max(bytes);
            Ok(())
        };
        let spec = text_spec("quokka", Some(9));
        let first = prepare(&ctx, &spec, None, false).unwrap().unwrap();
        let second = prepare(&ctx, &spec, None, false).unwrap().unwrap();
        assert!(Arc::ptr_eq(
            first.visible.as_ref().unwrap(),
            second.visible.as_ref().unwrap()
        ));
        let segments = first.resolved.searcher.segment_readers().len();
        let result = Reader::open(&ctx, &spec, &[0, 1, 2, 3], &mut track);
        assert!(
            matches!(result,Err(Error::BudgetExceeded(b)) if b.limit == 8 && b.requested == 508)
        );
        assert!(peak <= 8 * size_of::<RankedHit<[u8; 16]>>() as u64);
        eprintln!("segments={segments} raw=512 visible=508 cap=8 peak_hit_bytes={peak}");
        let mut spec = spec;
        spec.dedup = true;
        spec.limit = Some(8);
        let all = search(&ctx, &spec, &[0, 1, 2, 3]).unwrap();
        assert_eq!(all.len(), 5);
        assert_eq!(all.get(0, 0), ctx.snap.lookup_iri("urn:duplicate").unwrap());
        spec.limit = Some(3);
        let mut reader = Reader::open(&ctx, &spec, &[0, 1, 2, 3], &mut |_| Ok(()))
            .unwrap()
            .unwrap();
        let mut streamed = Table::new(vec![0, 1, 2, 3]);
        for n in 1..=3 {
            assert_eq!(reader.next(&ctx, n, &mut streamed).unwrap(), n == 3);
            assert_eq!(streamed.row(n - 1), all.row(n - 1));
        }
        assert_eq!(streamed.get(1, 3), streamed.get(2, 3));
        spec.limit = Some(1);
        ADJUSTED_DECODED.with(|n| n.set(0));
        ADJUSTED_SCORE_GATED.with(|n| n.set(0));
        let best = search(&ctx, &spec, &[0, 1, 2, 3]).unwrap();
        assert_eq!(best.row(0), all.row(0));
        assert!(ADJUSTED_SCORE_GATED.with(|n| n.get()) > 128);
        let decoded = ADJUSTED_DECODED.with(|n| n.get());
        eprintln!("deduplicated top-1 decoded {decoded} of 512 hits");
        // Every tied candidate needs its logical key. Only the four
        // strictly lower scores can be skipped before decoding.
        assert!((504..=508).contains(&decoded));
    }

    #[test]
    fn term_block_bounds_follow_query_statistics() {
        let freqs = [1, 2, 1, 8, 2];
        let norms = [3, 18, 5, 220, 24];
        for average in [0.01, 1.0, 10.0, 10_000.0] {
            let w = Bm25Weight::for_one_term(9, 100, average);
            let best = term_block_bound(&w, &freqs, norms.into_iter()).unwrap();
            let exact = norms
                .into_iter()
                .zip(freqs)
                .map(|(n, f)| w.score(n, f))
                .fold(0.0f32, f32::max);
            assert_eq!(best.to_bits(), exact.to_bits());
            assert!(term_block_bound(&w, &[9], [0].into_iter()).is_none());
        }
    }

    #[test]
    fn adjusted_topk_rejects_preserves_ties_and_unlimited_counting() {
        let mut charge = |_: u64| Ok(());
        let mut topk = AdjustedTopK {
            top: Some(2),
            cap: 2,
            max: 10,
            total: 0,
            refused: None,
            hits: BinaryHeap::new(),
            charge: &mut charge,
        };
        let a = RankedHit(5.0, DocAddress::new(0, 10), ());
        let b = RankedHit(5.0, DocAddress::new(0, 20), ());
        assert!(!topk.rejects(a));
        topk.admit(a).unwrap();
        assert!(!topk.rejects(b));
        topk.admit(b).unwrap();
        // Heap is full with worst = (5.0, seg0:20).
        // Higher score: must NOT reject.
        assert!(!topk.rejects(RankedHit(6.0, DocAddress::new(1, 99), ())));
        // Equal score, smaller DocAddress: must NOT reject (preserves deterministic tie-breaking).
        assert!(!topk.rejects(RankedHit(5.0, DocAddress::new(0, 15), ())));
        // Exact equality (score and DocAddress): must NOT reject.
        assert!(!topk.rejects(RankedHit(5.0, DocAddress::new(0, 20), ())));
        // Equal score, larger DocAddress: strictly inferior -> reject.
        assert!(topk.rejects(RankedHit(5.0, DocAddress::new(0, 21), ())));
        // Strictly lower score: reject.
        assert!(topk.rejects(RankedHit(4.9999, DocAddress::new(0, 0), ())));

        // Unlimited mode never rejects, even after `cap` hits are retained.
        let mut unlim_charge = |_: u64| Ok(());
        let mut unlim = AdjustedTopK {
            top: None,
            cap: 1,
            max: 1,
            total: 0,
            refused: None,
            hits: BinaryHeap::new(),
            charge: &mut unlim_charge,
        };
        unlim.admit(a).unwrap();
        assert!(!unlim.rejects(RankedHit(0.01, DocAddress::new(9, 999), ())));
    }

    #[test]
    fn adjusted_hits_score_gating_matches_exhaustive_across_deletes_masks_ties_and_overflow() {
        let store = Store::in_memory(StoreOptions::default());
        store
            .enable_text(TextConfig {
                max_hits: 500,
                ..Default::default()
            })
            .unwrap();

        // Populate 360 committed quads spanning multiple CHECK_PAGE (128) batches:
        // - doc 0..3: highest scorers ("quokka quokka quokka quokka" repeated)
        // - doc 3..180: identical single-token ties ("quokka")
        // - doc 180..360: low scorers ("quokka" buried in long padding text)
        let mut quads_nt = String::new();
        for i in 0..360usize {
            let lit = if i < 3 {
                "quokka quokka quokka quokka quokka"
            } else if i < 180 {
                "quokka"
            } else {
                "quokka alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi"
            };
            quads_nt.push_str(&format!("<urn:doc:{i:04}> <urn:label> \"{lit}\" .\n"));
        }
        store
            .load(&[crate::io::Source::from_bytes(
                quads_nt.into_bytes(),
                crate::io::RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        // Start a write transaction that:
        // 1. Deletes the highest-scoring committed doc (<urn:doc:0000>),
        // 2. Adds a high-scoring overlay doc (<urn:overlay:top>),
        // 3. Adds tied overlay docs (<urn:overlay:tie:0..5>),
        // 4. Adds low-scoring overlay docs (<urn:overlay:low:0..40>).
        let mut tx = store.write();
        let top_deleted_quad = oxrdf::Quad::new(
            oxrdf::NamedNode::new_unchecked("urn:doc:0000"),
            oxrdf::NamedNode::new_unchecked("urn:label"),
            oxrdf::Literal::from("quokka quokka quokka quokka quokka"),
            oxrdf::GraphName::DefaultGraph,
        );
        let del_id = tx
            .encode_quad(&top_deleted_quad, &mut Default::default())
            .unwrap();
        assert!(tx.delete(del_id).unwrap());

        let overlay_top = oxrdf::Quad::new(
            oxrdf::NamedNode::new_unchecked("urn:overlay:top"),
            oxrdf::NamedNode::new_unchecked("urn:label"),
            oxrdf::Literal::from("quokka quokka quokka quokka quokka quokka"),
            oxrdf::GraphName::DefaultGraph,
        );
        let ov_top_id = tx
            .encode_quad(&overlay_top, &mut Default::default())
            .unwrap();
        assert!(tx.insert(ov_top_id).unwrap());

        for j in 0..5usize {
            let q = oxrdf::Quad::new(
                oxrdf::NamedNode::new_unchecked(format!("urn:overlay:tie:{j:02}")),
                oxrdf::NamedNode::new_unchecked("urn:label"),
                oxrdf::Literal::from("quokka"),
                oxrdf::GraphName::DefaultGraph,
            );
            let id = tx.encode_quad(&q, &mut Default::default()).unwrap();
            assert!(tx.insert(id).unwrap());
        }
        for j in 0..40usize {
            let q = oxrdf::Quad::new(
                oxrdf::NamedNode::new_unchecked(format!("urn:overlay:low:{j:02}")),
                oxrdf::NamedNode::new_unchecked("urn:label"),
                oxrdf::Literal::from(
                    "quokka alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi",
                ),
                oxrdf::GraphName::DefaultGraph,
            );
            let id = tx.encode_quad(&q, &mut Default::default()).unwrap();
            assert!(tx.insert(id).unwrap());
        }

        let base_snap = tx.base().clone();
        let tx_snap = Arc::new(tx.view());

        // Helper to collect quad IDs for masking tests.
        let quad_for = |snap: &Snapshot, subj: &str, lit: &str| -> [u64; 4] {
            let s = snap.lookup_iri(subj).unwrap();
            let p = snap.lookup_iri("urn:label").unwrap();
            let o = snap
                .lookup_term(&oxrdf::Term::Literal(oxrdf::Literal::from(lit)))
                .unwrap();
            [s.0, p.0, o.0, Id::DEFAULT_GRAPH.0]
        };

        // 1. Deleted highest scorer + overlay scoring + exact ties (no mask).
        let spec = text_spec("quokka", Some(5));
        let ctx = Ctx::new(tx_snap.clone());
        let prepared = prepare_adjusted(&ctx, &spec, None, false, &base_snap, &mut |_| Ok(()))
            .unwrap()
            .unwrap();
        let mut wildcard = text_spec("quok*", Some(5));
        wildcard.predicates.push("urn:label".into());
        let scoped = prepare_adjusted(&ctx, &wildcard, None, false, &base_snap, &mut |_| Ok(()))
            .unwrap()
            .unwrap();
        assert_eq!(scoped.scope.scorer_bitsets, 2);
        assert_eq!(
            scoped
                .hits(&ctx, &base_snap, Some(5), &mut |_| Ok(()))
                .unwrap(),
            scoped.hits_exhaustive(&ctx, &base_snap, Some(5)).unwrap(),
        );
        let reused = prepare_adjusted(&ctx, &spec, None, false, &base_snap, &mut |_| Ok(()))
            .unwrap()
            .unwrap();
        assert_eq!(
            prepared
                .resolved
                .overlay
                .as_ref()
                .unwrap()
                .segment_reader(0)
                .segment_id(),
            reused
                .resolved
                .overlay
                .as_ref()
                .unwrap()
                .segment_reader(0)
                .segment_id()
        );
        let expected = search(&ctx, &spec, &[0, 1, 2, 3]).unwrap();
        let mut reader = Reader::open(&ctx, &spec, &[0, 1, 2, 3], &mut |_| Ok(()))
            .unwrap()
            .unwrap();
        let mut streamed = Table::new(vec![0, 1, 2, 3]);
        for n in 1..=5 {
            reader.next(&ctx, n, &mut streamed).unwrap();
        }
        assert_eq!(expected.cols, streamed.cols);
        for k in [0usize, 1, 2, 5, 12, 50, 200] {
            ADJUSTED_SCORE_GATED.with(|n| n.set(0));
            ADJUSTED_VISIBILITY_CHECKED.with(|n| n.set(0));
            let got = prepared
                .hits(&ctx, &base_snap, Some(k), &mut |_| Ok(()))
                .unwrap();
            let gated = ADJUSTED_SCORE_GATED.with(|n| n.get());
            let checked = ADJUSTED_VISIBILITY_CHECKED.with(|n| n.get());
            let expected = prepared.hits_exhaustive(&ctx, &base_snap, Some(k)).unwrap();
            assert_eq!(
                hit_bits(&got),
                hit_bits(&expected),
                "unmasked parity mismatch for k={k}"
            );
            if k == 0 {
                assert_eq!(checked, 0, "k=0 must not run visibility checks");
                assert!(gated > 0);
            } else if k <= 12 {
                assert!(
                    gated > 150,
                    "expected score-first gating to skip low scorers for k={k}, gated={gated}, checked={checked}"
                );
            }
        }

        // 2. Sparse masking: hide <urn:doc:0001>, <urn:overlay:top>, and every 10th tie doc.
        let mut sparse_hidden = vec![
            quad_for(
                &tx_snap,
                "urn:doc:0001",
                "quokka quokka quokka quokka quokka",
            ),
            quad_for(
                &tx_snap,
                "urn:overlay:top",
                "quokka quokka quokka quokka quokka quokka",
            ),
        ];
        for i in (3..180).step_by(10) {
            sparse_hidden.push(quad_for(&tx_snap, &format!("urn:doc:{i:04}"), "quokka"));
        }
        let mut sparse_snap = (*tx_snap).clone();
        sparse_snap.mask = Some(make_mask(1, sparse_hidden));
        let sparse_ctx = Ctx::new(Arc::new(sparse_snap));
        let sparse_prep =
            prepare_adjusted(&sparse_ctx, &spec, None, false, &base_snap, &mut |_| Ok(()))
                .unwrap()
                .unwrap();
        for k in [1usize, 3, 10, 40] {
            ADJUSTED_SCORE_GATED.with(|n| n.set(0));
            let got = sparse_prep
                .hits(&sparse_ctx, &base_snap, Some(k), &mut |_| Ok(()))
                .unwrap();
            let gated = ADJUSTED_SCORE_GATED.with(|n| n.get());
            let expected = sparse_prep
                .hits_exhaustive(&sparse_ctx, &base_snap, Some(k))
                .unwrap();
            assert_eq!(
                hit_bits(&got),
                hit_bits(&expected),
                "sparse mask parity mismatch for k={k}"
            );
            if k <= 10 {
                assert!(gated > 150, "expected gating under sparse mask for k={k}");
            }
        }

        // 3. Nearly-total masking: hide all high scorers, all ties, and 95% of low scorers,
        //    leaving only 6 visible docs scattered at the tail (including 1 in overlay).
        let mut dense_hidden = Vec::new();
        for i in 1..3usize {
            dense_hidden.push(quad_for(
                &tx_snap,
                &format!("urn:doc:{i:04}"),
                "quokka quokka quokka quokka quokka",
            ));
        }
        for i in 3..180usize {
            dense_hidden.push(quad_for(&tx_snap, &format!("urn:doc:{i:04}"), "quokka"));
        }
        for i in 180..360usize {
            if i != 190 && i != 260 && i != 355 && i != 358 && i != 359 {
                dense_hidden.push(quad_for(
                    &tx_snap,
                    &format!("urn:doc:{i:04}"),
                    "quokka alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi",
                ));
            }
        }
        dense_hidden.push(quad_for(
            &tx_snap,
            "urn:overlay:top",
            "quokka quokka quokka quokka quokka quokka",
        ));
        for j in 0..5usize {
            dense_hidden.push(quad_for(
                &tx_snap,
                &format!("urn:overlay:tie:{j:02}"),
                "quokka",
            ));
        }
        for j in 0..39usize {
            dense_hidden.push(quad_for(
                &tx_snap,
                &format!("urn:overlay:low:{j:02}"),
                "quokka alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi",
            ));
        }
        let mut dense_snap = (*tx_snap).clone();
        dense_snap.mask = Some(make_mask(2, dense_hidden));
        let dense_ctx = Ctx::new(Arc::new(dense_snap));
        let dense_prep =
            prepare_adjusted(&dense_ctx, &spec, None, false, &base_snap, &mut |_| Ok(()))
                .unwrap()
                .unwrap();
        for k in [1usize, 3, 6, 10] {
            let got = dense_prep
                .hits(&dense_ctx, &base_snap, Some(k), &mut |_| Ok(()))
                .unwrap();
            let expected = dense_prep
                .hits_exhaustive(&dense_ctx, &base_snap, Some(k))
                .unwrap();
            assert_eq!(
                hit_bits(&got),
                hit_bits(&expected),
                "nearly-total mask parity mismatch for k={k}"
            );
            assert_eq!(got.len(), k.min(6));
        }

        // 4. Unlimited result counting & max_hits overflow must visit every eligible hit.
        //    Here total visible hits = 359 committed + 46 overlay = 405 <= 500 -> succeeds.
        let unlim_got = prepared
            .hits(&ctx, &base_snap, None, &mut |_| Ok(()))
            .unwrap();
        let unlim_expected = prepared.hits_exhaustive(&ctx, &base_snap, None).unwrap();
        assert_eq!(unlim_got.len(), 405);
        assert_eq!(hit_bits(&unlim_got), hit_bits(&unlim_expected));

        // Now verify overflow reporting with a smaller max_hits (200 < 405):
        drop(tx);
        let small_store = Store::in_memory(StoreOptions::default());
        small_store
            .enable_text(TextConfig {
                max_hits: 200,
                ..Default::default()
            })
            .unwrap();
        let mut small_nt = String::new();
        for i in 0..250usize {
            small_nt.push_str(&format!("<urn:s:{i:04}> <urn:label> \"quokka\" .\n"));
        }
        small_store
            .load(&[crate::io::Source::from_bytes(
                small_nt.into_bytes(),
                crate::io::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let mut small_tx = small_store.write();
        let extra = oxrdf::Quad::new(
            oxrdf::NamedNode::new_unchecked("urn:s:overlay"),
            oxrdf::NamedNode::new_unchecked("urn:label"),
            oxrdf::Literal::from("quokka"),
            oxrdf::GraphName::DefaultGraph,
        );
        let extra_id = small_tx
            .encode_quad(&extra, &mut Default::default())
            .unwrap();
        assert!(small_tx.insert(extra_id).unwrap());
        let small_base = small_tx.base().clone();
        let small_ctx = Ctx::new(Arc::new(small_tx.view()));
        let small_spec = text_spec("quokka", None);
        let small_prep = prepare_adjusted(
            &small_ctx,
            &small_spec,
            None,
            false,
            &small_base,
            &mut |_| Ok(()),
        )
        .unwrap()
        .unwrap();
        let err = small_prep
            .hits(&small_ctx, &small_base, None, &mut |_| Ok(()))
            .unwrap_err();
        let ref_err = small_prep
            .hits_exhaustive(&small_ctx, &small_base, None)
            .unwrap_err();
        match (err, ref_err) {
            (Error::BudgetExceeded(got_b), Error::BudgetExceeded(exp_b)) => {
                assert_eq!(got_b.kind, exp_b.kind);
                assert_eq!(got_b.limit, 200);
                assert_eq!(got_b.requested, 251);
                assert_eq!(got_b.requested, exp_b.requested);
            }
            (g, e) => panic!("expected BudgetExceeded, got ({g:?}, {e:?})"),
        }
    }
}
