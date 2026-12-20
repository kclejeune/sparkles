//! BM25 over the caller's readable documents. A query keeps one bit per
//! document slot and intersects the term postings with it, including during
//! fuzzy expansion. Subject, language and property filters do not change IDF.
use super::*;

pub(super) struct Visible {
    bits: Vec<Vec<u64>>,
    docs: u64,
    tokens: u64,
    _lease: crate::sparql::query_memory::QueryMemoryLease,
}

impl Visible {
    pub(super) fn build(
        ctx: &Ctx,
        resolved: &Resolved,
        ids: &IdCache,
        field: Field,
        base: &Snapshot,
        pinned: bool,
    ) -> Result<Option<Self>> {
        let snap = &ctx.snap;
        let access = ctx.graphs.as_deref();
        if snap.mask.is_none() && access.is_none_or(|a| a.reads_everything()) {
            return Ok(None);
        }
        let segments = resolved
            .searcher
            .segment_readers()
            .iter()
            .chain(resolved.overlay.iter().flat_map(Searcher::segment_readers));
        let bytes = segments
            .clone()
            .map(|seg| u64::from(seg.max_doc()).div_ceil(64) * 8 + size_of::<Vec<u64>>() as u64)
            .sum();
        let lease = ctx.memory_lease(bytes)?;
        let mut bits = Vec::with_capacity(segments.clone().count());
        let mut docs = 0;
        let mut tokens = 0;
        let _scratch = ctx.charge(128 * HIT_BYTES)?;
        let mut page = Vec::with_capacity(128);
        for (ordinal, seg) in segments.enumerate() {
            ctx.check()?;
            let committed = ordinal < resolved.searcher.segment_readers().len();
            let norms = seg.get_fieldnorms_reader(field).map_err(text_err)?;
            let mut words = vec![0u64; (seg.max_doc() as usize).div_ceil(64)];
            let mut alive = seg.doc_ids_alive();
            loop {
                page.clear();
                page.extend(
                    alive
                        .by_ref()
                        .take(128)
                        .map(|doc| (0.0, DocAddress::new(ordinal as u32, doc))),
                );
                if page.is_empty() {
                    break;
                }
                ctx.check()?;
                let terms = hit_terms(
                    ctx,
                    resolved,
                    ids,
                    &page,
                    Need {
                        s: true,
                        p: true,
                        o: true,
                        g: true,
                        hash: false,
                    },
                )?;
                for (i, (_, address)) in page.iter().enumerate() {
                    let q = [terms.s[i], terms.p[i], terms.o[i], terms.g[i]];
                    if q.contains(&Id::UNDEF)
                        || access.is_some_and(|a| !a.readable_id(snap, q[3]))
                        || snap
                            .mask
                            .as_ref()
                            .is_some_and(|m| m.hides(&q.map(|id| id.0)))
                        || (resolved.adjusted && committed && !pinned && !base.contains(&q)?)
                        || ((resolved.adjusted || !resolved.uncertain.is_empty())
                            && !snap.contains(&q)?)
                    {
                        continue;
                    }
                    let doc = address.doc_id;
                    words[doc as usize / 64] |= 1 << (doc % 64);
                    docs += 1;
                    tokens += u64::from(norms.fieldnorm(doc));
                }
            }
            bits.push(words);
        }
        Ok(Some(Self {
            bits,
            docs,
            tokens,
            _lease: lease,
        }))
    }

    pub(super) fn contains(&self, segment: usize, doc: DocId) -> bool {
        self.bits[segment][doc as usize / 64] & (1 << (doc % 64)) != 0
    }
}

pub(super) struct Stats<'a> {
    pub(super) ctx: &'a Ctx,
    pub(super) resolved: &'a Resolved,
    pub(super) visible: &'a Visible,
}

impl Stats<'_> {
    pub(super) fn frequency(
        &self,
        segment: usize,
        term: &Term,
        first: bool,
    ) -> tantivy::Result<u64> {
        let reader = self.resolved.segment(segment as u32);
        let inv = reader.inverted_index(term.field())?;
        let Some(mut postings) = inv.read_postings(term, IndexRecordOption::Basic)? else {
            return Ok(0);
        };
        let mut count = 0;
        let mut visited = 0usize;
        while postings.doc() != TERMINATED {
            if visited.is_multiple_of(256) {
                self.ctx
                    .check()
                    .map_err(|e| tantivy::TantivyError::InvalidArgument(e.to_string()))?;
            }
            if self.visible.contains(segment, postings.doc()) {
                count += 1;
                if first {
                    break;
                }
            }
            visited += 1;
            postings.advance();
        }
        Ok(count)
    }
}

impl Bm25StatisticsProvider for Stats<'_> {
    fn total_num_tokens(&self, _: Field) -> tantivy::Result<u64> {
        Ok(self.visible.tokens.max(1))
    }

    fn total_num_docs(&self) -> tantivy::Result<u64> {
        Ok(self.visible.docs.max(1))
    }

    fn doc_freq(&self, term: &Term) -> tantivy::Result<u64> {
        (0..self.visible.bits.len())
            .map(|seg| self.frequency(seg, term, false))
            .sum()
    }
}
