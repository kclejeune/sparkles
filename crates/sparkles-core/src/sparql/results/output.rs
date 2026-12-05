//! Call-owned scratch for the checked eager SELECT writers. Public result/cell
//! ownership and large parallel chunks are separate, still-gated migrations.
use super::QueryResult;
use super::cache::FormatCache;
use super::source::CellView;
use crate::error::Result;
use crate::sparql::ctx::RowCredit;
use oxrdf::Term;
use std::borrow::Cow;

/// One writer's reused row. Each decode first drops the previous row's terms, so the
/// credit's high-water mark bounds what the writer holds at any time.
pub(super) struct ScratchRow<'a> {
    // Rust destroys fields in declaration order: free all strings and nested terms
    // before their actual query/parent credit can notify a returning owner.
    pub(super) terms: Vec<Option<Term>>,
    pub(super) cells: Vec<(usize, CellView<'static>)>,
    // The reused reconstruction buffer is freed before the credit that admitted it.
    key: Vec<u8>,
    credit: RowCredit<'a>,
    keys: RowCredit<'a>,
    r: &'a QueryResult,
}

impl<'a> ScratchRow<'a> {
    /// A scratch row for the writer of `r`, admitting the row's term slots.
    pub(super) fn new(r: &'a QueryResult) -> Result<Self> {
        r.inner.ctx.check_memory_failure()?;
        let credit = RowCredit::new(&r.inner.ctx);
        let width = r.inner.table.width();
        credit.add(Self::slots(r, width)?)?;
        Ok(Self {
            terms: Vec::with_capacity(width),
            cells: Vec::new(),
            key: Vec::new(),
            credit,
            keys: RowCredit::new(&r.inner.ctx),
            r,
        })
    }

    /// A scratch row for a cached SELECT writer, admitting only the sparse cell slots.
    pub(super) fn new_cached(r: &'a QueryResult) -> Result<Self> {
        r.inner.ctx.check_memory_failure()?;
        let credit = RowCredit::new(&r.inner.ctx);
        let width = r.inner.table.width();
        credit.add(Self::cell_slots(r, width)?)?;
        Ok(Self {
            terms: Vec::new(),
            cells: Vec::with_capacity(width),
            key: Vec::new(),
            credit,
            keys: RowCredit::new(&r.inner.ctx),
            r,
        })
    }

    fn slots(r: &QueryResult, width: usize) -> Result<u64> {
        width
            .checked_mul(std::mem::size_of::<Option<Term>>())
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| r.inner.ctx.memory_exceeded(u64::MAX))
    }

    fn cell_slots(r: &QueryResult, width: usize) -> Result<u64> {
        width
            .checked_mul(std::mem::size_of::<(usize, CellView<'static>)>())
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| r.inner.ctx.memory_exceeded(u64::MAX))
    }

    /// Decode row `index` into this scratch, replacing the previous row.
    pub(super) fn load(&mut self, index: usize) -> Result<&[Option<Term>]> {
        let r = self.r;
        // A refusal recorded while the last row was written stays the writer's error.
        r.inner.ctx.check_memory_failure()?;
        self.terms.clear();
        self.credit.reset();
        self.credit.add(Self::slots(r, r.inner.table.width())?)?;
        for col in &r.inner.table.cols {
            r.inner.ctx.output_term_into(
                col[index],
                &self.credit,
                &self.keys,
                &mut self.key,
                &mut self.terms,
            )?;
        }
        #[cfg(test)]
        crate::algo::memory::probe::at(crate::algo::memory::probe::Point::Allocation(
            "scratch-row-decoded",
            index,
        ));
        r.inner.ctx.check_memory_failure()?;
        Ok(&self.terms)
    }

    /// Resolve row `index` against `cache`, skipping decoding for cache hits and decoding
    /// misses and non-cacheable IDs under the row's credit before any byte is written.
    pub(super) fn load_cached(
        &mut self,
        index: usize,
        cache: &FormatCache<'_>,
    ) -> Result<&[(usize, CellView<'static>)]> {
        let r = self.r;
        r.inner.ctx.check_memory_failure()?;
        self.cells.clear();
        self.credit.reset();
        let width = r.inner.table.width();
        self.credit.add(Self::cell_slots(r, width)?)?;
        if self.cells.capacity() < width {
            self.cells.reserve_exact(width - self.cells.len());
        }
        for (c, col) in r.inner.table.cols.iter().enumerate() {
            let id = col[index];
            if id.is_undef() {
                continue;
            }
            if let Some(span) = cache.get_span(id) {
                self.cells.push((c, CellView::Cached(span)));
                continue;
            }
            r.inner
                .ctx
                .output_term_with(id, &self.credit, &self.keys, &mut self.key, |term| {
                    if let Some(term) = term {
                        self.cells.push((
                            c,
                            CellView::Term {
                                id,
                                term: Cow::Owned(term),
                            },
                        ));
                    }
                })?;
        }
        #[cfg(test)]
        crate::algo::memory::probe::at(crate::algo::memory::probe::Point::Allocation(
            "scratch-row-decoded",
            index,
        ));
        r.inner.ctx.check_memory_failure()?;
        Ok(&self.cells)
    }

    /// Decode one row into its own scratch.
    #[cfg(test)]
    pub(super) fn decode(r: &'a QueryResult, index: usize) -> Result<Self> {
        let mut row = Self::new(r)?;
        row.load(index)?;
        Ok(row)
    }
}
