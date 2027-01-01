//! Derive PSO from an already deduplicated SPO chunk. A stable distribution
//! by predicate preserves the complete (subject, object, graph) suffix.
//! Distribute small stripes independently and visit a predicate's spans in
//! stripe order, so the scatter never needs a second copy of the chunk.

use super::{Perm, Result, runs, sort::Row};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::{ops::Range, sync::OnceLock};

const STRIPE: usize = 1 << 16;

struct Span {
    predicate: u64,
    start: usize,
    len: usize,
}

pub(super) struct Distribution(Vec<Span>);

impl Distribution {
    /// Use only the remap allowance, released before sorting. Fall back to
    /// the ordinary sort for small chunks or high predicate cardinality.
    /// Even then the rows still have SPO column layout, ready for OSP. Each
    /// stripe polls `interrupted`, whose error is never taken for a fallback.
    pub(super) fn scatter<R: Row>(
        rows: &mut [R],
        bytes: usize,
        interrupted: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<Option<Self>> {
        let stopped = OnceLock::new();
        let dist = Self::stripes(rows, bytes, &|| {
            interrupted().map_err(|e| drop(stopped.set(e))).is_ok()
        });
        match stopped.into_inner() {
            Some(error) => Err(error),
            None => Ok(dist),
        }
    }

    /// Gives up when a stripe does not suit the distribution or `proceed` is false.
    fn stripes<R: Row>(
        rows: &mut [R],
        bytes: usize,
        proceed: &(dyn Fn() -> bool + Sync),
    ) -> Option<Self> {
        if rows.len() < runs::PAR_SORT_MIN {
            return None;
        }
        let stripes = rows.len().div_ceil(STRIPE);
        let workers = rayon::current_num_threads().min(stripes);
        // Each worker has one scratch stripe and a pre-sized table (allow
        // four buckets per entry including control bytes and alignment).
        // The stripe lists and the flattened directory coexist briefly.
        let spare = bytes.checked_sub(workers * (STRIPE * size_of::<R>() + 4096) + stripes * 64)?;
        let limit = (spare / (workers * 128 + stripes * 2 * size_of::<Span>())).min(4096);
        if limit == 0 {
            return None;
        }
        let lists = rows
            .par_chunks_mut(STRIPE)
            .enumerate()
            .map(|(i, stripe)| {
                if !proceed() {
                    return None;
                }
                let mut offsets = FxHashMap::default();
                offsets.reserve(limit);
                for row in stripe.iter() {
                    let p = row.expand(None, Perm::Spo)[1];
                    if offsets.len() == limit && !offsets.contains_key(&p) {
                        return None;
                    }
                    *offsets.entry(p).or_insert(0usize) += 1;
                }
                let mut spans = Vec::with_capacity(offsets.len());
                let mut pos = 0;
                for (&predicate, count) in &mut offsets {
                    let len = *count;
                    spans.push(Span {
                        predicate,
                        start: i * STRIPE + pos,
                        len,
                    });
                    *count = pos;
                    pos += len;
                }
                if spans.len() > 1 {
                    let mut tmp = vec![R::default(); stripe.len()];
                    for &row in stripe.iter() {
                        let pos = offsets.get_mut(&row.expand(None, Perm::Spo)[1]).unwrap();
                        tmp[*pos] = row;
                        *pos += 1;
                    }
                    stripe.copy_from_slice(&tmp);
                }
                Some(spans)
            })
            .collect::<Option<Vec<_>>>()?;
        let mut spans = Vec::with_capacity(lists.iter().map(Vec::len).sum());
        for list in lists {
            spans.extend(list);
        }
        spans.par_sort_unstable_by_key(|span| (span.predicate, span.start));
        // Reuse the predicate word for the span's end in the logical stream.
        let mut end = 0;
        for span in &mut spans {
            end += span.len;
            span.predicate = end as u64;
        }
        Some(Self(spans))
    }

    pub(super) fn fill<R: Row>(
        &self,
        rows: &[R],
        range: Range<usize>,
        shift: Option<u8>,
        out: &mut Vec<super::Key>,
    ) {
        let i = self
            .0
            .partition_point(|s| s.predicate <= range.start as u64);
        for span in &self.0[i..] {
            let end = span.predicate as usize;
            let base = end - span.len;
            let start = span.start + range.start.saturating_sub(base);
            let stop = span.start + range.end.min(end) - base;
            out.extend(rows[start..stop].iter().map(|row| {
                let [s, p, o, g] = row.expand(shift, Perm::Spo);
                [p, s, o, g]
            }));
            if end >= range.end {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Error, index::Key};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn an_interrupt_is_an_error_and_not_a_fallback() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        for distinct in [16, u64::MAX] {
            // Few predicates derive PSO, and distinct ones would fall back.
            let mut rows: Vec<Key> = (0..4 * STRIPE as u64)
                .map(|i| [i, i % distinct, 17, 0])
                .collect();
            let calls = AtomicUsize::new(0);
            let stop_at = if distinct == 16 { 2 } else { 1 };
            let result = pool.install(|| {
                Distribution::scatter(&mut rows, 32 << 20, &|| {
                    if calls.fetch_add(1, Ordering::Relaxed) + 1 >= stop_at {
                        return Err(Error::Cancelled);
                    }
                    Ok(())
                })
            });
            assert!(matches!(result, Err(Error::Cancelled)));
            // The remaining stripes are not scattered.
            assert_eq!(calls.into_inner(), stop_at);
        }
    }

    #[test]
    fn stripes_keep_graph_ties_and_reject_unbounded_tables() {
        let mut rows: Vec<Key> = (0..3 * STRIPE as u64)
            .map(|i| [i / 64, (i / 4) % 16, 17, i % 4])
            .collect();
        let mut expected = rows.clone();
        for k in &mut expected {
            k.swap(0, 1);
        }
        expected.sort_unstable();
        assert!(
            Distribution::scatter(&mut rows, 1, &|| Ok(()))
                .unwrap()
                .is_none()
        );
        let dist = Distribution::scatter(&mut rows, 32 << 20, &|| Ok(()))
            .unwrap()
            .unwrap();
        let mut out = Vec::new();
        for start in (0..rows.len()).step_by(7777) {
            dist.fill(&rows, start..(start + 7777).min(rows.len()), None, &mut out);
        }
        assert_eq!(out, expected);
        // A later stripe may exceed the limit after earlier ones scattered.
        // The fallback sort must still see the same SPO-layout multiset.
        for (i, row) in rows[STRIPE..].iter_mut().enumerate() {
            row[1] = i as u64;
        }
        let mut expected = rows.clone();
        assert!(
            Distribution::scatter(&mut rows, 32 << 20, &|| Ok(()))
                .unwrap()
                .is_none()
        );
        rows.sort_unstable();
        expected.sort_unstable();
        assert_eq!(rows, expected);
    }
}
