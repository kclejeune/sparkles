//! One authorized immutable version per read. No circuit lock survives a pull.

use super::*;
use crate::budget::{ScratchLease, ViewBudget};
use sparkles_core::sparql::viewsvc::{RewindPos, RewindRow, ViewPos};

type WeightedRow = (Vec<Option<Term>>, i64);

/// A lazy snapshot of a table view. Each item owns at most the requested
/// number of weighted rows and its own memory reservation. Drop each item
/// before pulling the next to keep decoded memory bounded by one chunk.
pub struct ViewChunks {
    snapshot: RewoundView,
    _history: ScratchLease,
    budget: ViewBudget,
    pos: ViewPos,
    /// where a read in the order of an earlier commit stands
    rewind: RewindPos,
    removed: usize,
    remaining: usize,
    chunk_rows: usize,
    deadline: Option<Instant>,
}

impl ViewChunks {
    pub(super) fn new(
        snapshot: RewoundView,
        history: ScratchLease,
        budget: ViewBudget,
        chunk_rows: usize,
        deadline: Option<Instant>,
    ) -> Self {
        let stored = snapshot.version.table.len();
        Self {
            remaining: snapshot.order.as_ref().map_or_else(
                || stored.saturating_add(snapshot.removed.len()),
                |order| order.most_runs(stored),
            ),
            snapshot,
            _history: history,
            budget,
            pos: ViewPos::default(),
            rewind: RewindPos::default(),
            removed: 0,
            chunk_rows,
            deadline,
        }
    }

    /// The projected names, including when the result is empty.
    pub fn columns(&self) -> &[String] {
        &self.snapshot.version.columns
    }

    /// The commit all chunks reflect.
    pub fn commit(&self) -> u64 {
        self.snapshot.commit
    }

    pub(super) fn decode(&mut self, check: &dyn Fn() -> Result<()>) -> Result<ViewRows> {
        let version = &self.snapshot.version;
        let mut lease = self.budget.scratch_lease();
        let slots = self.remaining.min(self.chunk_rows);
        lease.try_reserve(
            super::read::columns_bytes(&version.columns)
                .saturating_add(slots.saturating_mul(size_of::<WeightedRow>()) as u64),
        )?;
        let columns = version.columns.to_vec();
        let mut rows = Vec::with_capacity(slots);
        while rows.len() < slots && self.remaining > 0 {
            check()?;
            self.remaining -= 1;
            if let Some(order) = &self.snapshot.order {
                let (terms, weight) = match order.next(&version.table, &mut self.rewind) {
                    None => {
                        self.remaining = 0;
                        break;
                    }
                    Some(RewindRow::Restored(terms, n)) => {
                        let terms = terms.to_vec();
                        lease.try_reserve(row_retained_bytes(&terms))?;
                        (terms, n)
                    }
                    Some(RewindRow::Stored(ids, n)) => {
                        lease.try_reserve((ids.len() * size_of::<Option<Term>>()) as u64)?;
                        let mut terms = Vec::with_capacity(ids.len());
                        for &id in ids {
                            terms.push(version.terms.term_budgeted(
                                &version.snap,
                                id,
                                &mut lease,
                            )?);
                        }
                        (terms, n)
                    }
                };
                rows.push((terms, weight as i64));
                continue;
            }
            let Some((ids, weight)) = version.table.next_row(&mut self.pos) else {
                let (terms, weight) = &self.snapshot.removed[self.removed];
                lease.try_reserve(row_retained_bytes(terms))?;
                rows.push((terms.clone(), *weight));
                self.removed += 1;
                continue;
            };
            let before = lease.bytes();
            lease.try_reserve((ids.len() * size_of::<Option<Term>>()) as u64)?;
            let mut terms = Vec::with_capacity(ids.len());
            for &id in ids {
                terms.push(version.terms.term_budgeted(&version.snap, id, &mut lease)?);
            }
            let mut weight = weight;
            if !self.snapshot.added.is_empty()
                && let Some(added) = self.snapshot.added.get_mut(&terms)
            {
                let consumed = weight.min(*added);
                *added -= consumed;
                weight -= consumed;
            }
            if weight > 0 {
                rows.push((terms, weight));
            } else {
                drop(terms);
                lease.try_set(before)?;
            }
        }
        Ok(ViewRows {
            columns,
            rows,
            commit: self.snapshot.commit,
            evaluated_under: version.evaluated_under,
            lease: self.budget.detach_scratch_lease(&mut lease),
        })
    }
}

impl Iterator for ViewChunks {
    type Item = Result<ViewRows>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let deadline = self.deadline;
        match self.decode(&|| {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                Err(Error::Timeout)
            } else {
                Ok(())
            }
        }) {
            Ok(chunk) if chunk.rows.is_empty() => None,
            Err(e) => {
                self.remaining = 0;
                Some(Err(e))
            }
            chunk => Some(chunk),
        }
    }
}
