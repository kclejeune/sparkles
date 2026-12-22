//! BM25 over the caller's readable documents. A query keeps one bit per
//! document slot and intersects the term postings with it, including during
//! fuzzy expansion. Subject, language and property filters do not change IDF.
use super::*;

pub(crate) struct Visible {
    revision: std::sync::Weak<Snapshot>,
    access: Option<std::sync::Weak<crate::access::GraphAccess>>,
    field: Field,
    reader: Searcher,
    overlay: Option<Searcher>,
    totals: parking_lot::Mutex<[Option<(Field, u64)>; 8]>,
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
    ) -> Result<Option<Arc<Self>>> {
        let snap = &ctx.snap;
        let access = ctx.graphs.as_deref();
        if snap.mask.is_none() && access.is_none_or(|a| a.reads_everything()) {
            return Ok(None);
        }
        let mut cache = loop {
            ctx.check()?;
            if let Some(guard) = ctx
                .text_visibility
                .try_lock_for(std::time::Duration::from_millis(10))
            {
                break guard;
            }
        };
        let revision = Arc::downgrade(snap);
        let policy = ctx.graphs.as_ref().map(Arc::downgrade);
        // A transient overlay built after a snapshot switch can have
        // different document addresses on each search. Reuse only a pinned
        // searcher or the overlay owned by this context.
        let reusable = resolved.overlay.as_ref().is_none_or(|overlay| {
            ctx.text_overlay
                .get()
                .and_then(|o| o.searcher.as_ref())
                .is_some_and(|cached| std::ptr::eq(overlay.generation(), cached.generation()))
        });
        if reusable
            && let Some(v) = cache.as_ref()
            && v.revision.ptr_eq(&revision)
            && std::ptr::eq(v.reader.generation(), resolved.searcher.generation())
            && match (&v.overlay, &resolved.overlay) {
                (Some(a), Some(b)) => std::ptr::eq(a.generation(), b.generation()),
                (None, None) => true,
                _ => false,
            }
            && match (&policy, &v.access) {
                (Some(a), Some(b)) => a.ptr_eq(b),
                (None, None) => true,
                _ => false,
            }
        {
            return Ok(Some(v.clone()));
        }
        let segments = resolved
            .searcher
            .segment_readers()
            .iter()
            .chain(resolved.overlay.iter().flat_map(Searcher::segment_readers));
        let bytes = segments
            .clone()
            .map(|seg| u64::from(seg.max_doc()).div_ceil(64) * 8 + size_of::<Vec<u64>>() as u64)
            .sum::<u64>()
            .saturating_add(size_of::<[Option<(Field, u64)>; 8]>() as u64);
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
        let visible = Arc::new(Self {
            revision,
            access: policy,
            field,
            reader: resolved.searcher.clone(),
            overlay: resolved.overlay.clone(),
            totals: parking_lot::Mutex::new([None; 8]),
            bits,
            docs,
            tokens,
            _lease: lease,
        });
        if reusable {
            *cache = Some(visible.clone());
        }
        Ok(Some(visible))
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
    fn total_num_tokens(&self, field: Field) -> tantivy::Result<u64> {
        if field == self.visible.field {
            return Ok(self.visible.tokens.max(1));
        }
        // A language-specific field has its own norms but the same readable slots.
        // Keep the cache inside the exact visibility snapshot. Do not hold
        // the lock across a cancellable scan or publish partial totals.
        let slot = field.field_id() as usize % 8;
        if let Some((cached, total)) = self.visible.totals.lock()[slot]
            && cached == field
        {
            return Ok(total);
        }
        let mut total = 0;
        for (ordinal, words) in self.visible.bits.iter().enumerate() {
            let norms = self
                .resolved
                .segment(ordinal as u32)
                .get_fieldnorms_reader(field)?;
            for (i, &word) in words.iter().enumerate() {
                if i.is_multiple_of(64) {
                    self.ctx
                        .check()
                        .map_err(|e| tantivy::TantivyError::InvalidArgument(e.to_string()))?;
                }
                let mut live = word;
                while live != 0 {
                    total += u64::from(norms.fieldnorm(i as u32 * 64 + live.trailing_zeros()));
                    live &= live - 1;
                }
            }
        }
        let total = total.max(1);
        self.visible.totals.lock()[slot] = Some((field, total));
        Ok(total)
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
