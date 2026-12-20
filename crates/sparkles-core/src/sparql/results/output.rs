//! Call-owned scratch for the checked eager SELECT writers. Public result/cell
//! ownership and large parallel chunks are separate, still-gated migrations.
use super::QueryResult;
use super::cache::FormatCache;
use super::encode::is_inline_direct_id;
use super::source::{RowView, ScratchCell};
use crate::error::{Error, Result};
use crate::id::Tag;
use crate::sparql::ctx::RowCredit;
use oxrdf::Term;
use std::borrow::Cow;

/// One writer's reused row. Each decode first drops the previous row's terms, so the
/// credit's high-water mark bounds what the writer holds at any time.
pub(super) struct ScratchRow<'a> {
    // Rust destroys fields in declaration order: free all strings, key buffers and
    // nested terms before their actual query/parent credit can notify a returning owner.
    pub(super) terms: Vec<Option<Term>>,
    pub(super) cells: Vec<(usize, ScratchCell<'static>)>,
    // Reused reconstruction and flat raw-key buffers freed before `keys` credit.
    key: Vec<u8>,
    raw_keys: Vec<u8>,
    key_reserved: u64,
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
            raw_keys: Vec::new(),
            key_reserved: 0,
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
            raw_keys: Vec::new(),
            key_reserved: 0,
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
            .checked_mul(std::mem::size_of::<(usize, ScratchCell<'static>)>())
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

    /// Resolve row `index` against `cache`, skipping decoding for cache hits, keeping
    /// eligible base-vocabulary keys and inline IDs without allocating owned `Term`s,
    /// and falling back to owned `Term` decoding for complex/delta/local/invalid keys.
    pub(super) fn load_cached(
        &mut self,
        index: usize,
        cache: &FormatCache<'_>,
    ) -> Result<RowView<'_>> {
        let r = self.r;
        r.inner.ctx.check_memory_failure()?;
        self.cells.clear();
        self.raw_keys.clear();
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
                self.cells.push((c, ScratchCell::Cached(span)));
                continue;
            }
            if is_inline_direct_id(id) {
                self.cells.push((c, ScratchCell::Inline(id)));
                continue;
            }
            if id.tag() == Tag::Vocab {
                let key_need = std::cell::Cell::new(self.key_reserved);
                let raw_cap = std::cell::Cell::new(self.raw_keys.capacity() as u64);
                let mut pushed_raw = false;
                let mut missing = false;
                let found = r.inner.ctx.snap.generation.vocab.get_with_checked_in(
                    r.inner.ctx.snap.generation.vocab.rank_or_end(id).0,
                    &mut self.key,
                    |need| {
                        let k = (need as u64).saturating_mul(2);
                        let next_key = key_need.get().max(k);
                        key_need.set(next_key);
                        self.keys.reserve(next_key.saturating_add(raw_cap.get()))
                    },
                    |key_bytes| -> Result<()> {
                        if crate::id::TextKey::parse(key_bytes).is_some()
                            && let Ok(start) = u32::try_from(self.raw_keys.len())
                            && let Ok(len) = u32::try_from(key_bytes.len())
                        {
                            let needed = self.raw_keys.len().saturating_add(key_bytes.len());
                            if needed > self.raw_keys.capacity() {
                                let next_cap = needed
                                    .max(self.raw_keys.capacity().saturating_mul(2))
                                    .max(256);
                                // Admit old + new capacity overlap during reallocation.
                                let peak = key_need
                                    .get()
                                    .saturating_add(raw_cap.get())
                                    .saturating_add(next_cap as u64);
                                self.keys.reserve(peak)?;
                                self.raw_keys
                                    .try_reserve_exact(next_cap - self.raw_keys.len())
                                    .map_err(|_| {
                                        Error::invalid("scratch key buffer allocation failed")
                                    })?;
                                raw_cap.set(self.raw_keys.capacity() as u64);
                            }
                            self.raw_keys.extend_from_slice(key_bytes);
                            self.cells.push((c, ScratchCell::RawKey { id, start, len }));
                            pushed_raw = true;
                        }
                        Ok(())
                    },
                )?;
                self.key_reserved = key_need.get();
                match found {
                    Some(res) => res?,
                    None => missing = true,
                }
                if pushed_raw || missing {
                    continue;
                }
            }
            r.inner
                .ctx
                .output_term_with(id, &self.credit, &self.keys, &mut self.key, |term| {
                    if let Some(term) = term {
                        self.cells.push((
                            c,
                            ScratchCell::Term {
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
        Ok(RowView::ScratchCells {
            cells: &self.cells,
            raw_keys: &self.raw_keys,
        })
    }

    /// Decode one row into its own scratch.
    #[cfg(test)]
    pub(super) fn decode(r: &'a QueryResult, index: usize) -> Result<Self> {
        let mut row = Self::new(r)?;
        row.load(index)?;
        Ok(row)
    }
}
