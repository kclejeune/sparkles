//! Bounded characteristic pairs. Pick equally spaced SPO rows before the node
//! pass. Each worker labels just the sampled endpoints in its disjoint range.
//! The sample, set numbers and maxima are independent of worker scheduling.

use super::{CharSet, Columns, Result, in_item, sig_hash};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(super) const LIMIT: usize = 1 << 15;

/// Midpoint of stratum i, identical for the in-memory and block readers.
pub(super) fn position(i: usize, rows: u64, n: usize) -> u64 {
    ((2 * i + 1) as u128 * rows as u128 / (2 * n) as u128) as u64
}

/// Peak vectors for the edges, two endpoints per edge, sorted signature index,
/// degrees, sorted pairs and output. The node pass already budgets block scratch.
pub(crate) fn scratch(rows: u64, predicates: usize) -> u64 {
    rows.min(LIMIT as u64) * 96
        + predicates.min(LIMIT) as u64 * 48
        + rows.saturating_mul(2).min(super::MAX_NODE_SETS as u64) * 16
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Links {
    /// Predicate, maximum outgoing degree, maximum incoming degree, by predicate.
    pub degrees: Vec<(u64, u64, u64)>,
    /// Predicate, subject set, object set, sampled quads, in key order.
    pub pairs: Vec<(u64, u32, u32, u32)>,
    pub sampled: u32,
}

impl Links {
    pub(crate) fn heap_bytes(&self) -> u64 {
        (self.degrees.capacity() * size_of::<(u64, u64, u64)>()
            + self.pairs.capacity() * size_of::<(u64, u32, u32, u32)>()) as u64
    }
}

pub(super) struct Sample {
    edges: Vec<[u64; 3]>,
    nodes: Vec<(u64, AtomicU64)>,
    degrees: Vec<(u64, AtomicU64, AtomicU64)>,
}

pub(super) fn sample_edges(
    spo: &Columns,
    rows: u64,
    n: usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<Vec<[u64; 3]>> {
    let mut edges = Vec::with_capacity(n);
    let mut buf = super::ColumnBuffer::default();
    let mut start = 0;
    let mut positions = (0..n).map(|i| position(i, rows, n)).peekable();
    // Below one sample per segment, jump straight to the frame containing
    // each midpoint. Dense samples share a single read per block column.
    let width = spo.segs.seg_rows;
    let sparse = spo.resident.is_none() && rows > n as u64 * width as u64;
    for (b, meta) in spo.blocks.iter().enumerate() {
        check()?;
        let end = start + u64::from(meta.rows);
        while let Some(&next) = positions.peek()
            && next < end
        {
            let at = (next - start) as usize;
            let segment = at / width;
            let (from, to) = if sparse {
                spo.segment_rows(b, segment)
            } else {
                (0, meta.rows as usize)
            };
            let mut column = |c| {
                if sparse {
                    spo.segment(b, c, segment, &mut buf)
                } else {
                    spo.column(b, c, &mut buf)
                }
            };
            let (s, p, o) = (column(0)?, column(1)?, column(2)?);
            while let Some(row) = positions.next_if(|&row| row < start + to as u64) {
                let i = (row - start) as usize - from;
                edges.push([s[i], p[i], o[i]]);
            }
        }
        start = end;
    }
    Ok(edges)
}

impl Sample {
    pub(super) fn new(
        spo: &Columns,
        rows: u64,
        predicates: &[crate::builder::PredicateStat],
        sampled: Option<Vec<[u64; 3]>>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Self> {
        let n = rows.min(LIMIT as u64) as usize;
        let edges = if let Some(edges) = sampled {
            if edges.len() != n {
                return Err(crate::Error::Corrupt("SPO link sample size".into()));
            }
            edges
        } else {
            sample_edges(spo, rows, n, check)?
        };
        let mut nodes = Vec::with_capacity(2 * n);
        for &[s, _, o] in &edges {
            nodes.push((s, AtomicU64::new(0)));
            nodes.push((o, AtomicU64::new(0)));
        }
        nodes.sort_unstable_by_key(|x| x.0);
        nodes.dedup_by_key(|x| x.0);
        let degrees = predicates
            .iter()
            .take(LIMIT)
            .map(|p| (p.p, AtomicU64::new(0), AtomicU64::new(0)))
            .collect();
        Ok(Self {
            edges,
            nodes,
            degrees,
        })
    }

    pub(super) fn visit(&self, lo: u64) -> impl FnMut(u64, &[u64], &[u64]) + '_ {
        let mut next = self.nodes.partition_point(|x| x.0 < lo);
        move |node, items, counts| {
            if let Some((id, slot)) = self.nodes.get(next)
                && node == *id
            {
                slot.store(sig_hash(items), Relaxed);
                next += 1;
            }
            for (&item, &count) in items.iter().zip(counts) {
                let p = if super::is_in_item(item) {
                    super::Id::new(super::Tag::Vocab, item).0
                } else {
                    item
                };
                if let Ok(i) = self.degrees.binary_search_by_key(&p, |x| x.0) {
                    let (_, out, inn) = &self.degrees[i];
                    let max = if item == p {
                        out
                    } else if in_item(p) == Some(item) {
                        inn
                    } else {
                        continue;
                    };
                    if count > max.load(Relaxed) {
                        max.fetch_max(count, Relaxed);
                    }
                }
            }
        }
    }

    pub(super) fn finish(self, sets: &[CharSet]) -> Links {
        let mut by_hash: Vec<_> = sets
            .iter()
            .enumerate()
            .map(|(i, s)| (sig_hash(&s.preds), i as u32))
            .collect();
        by_hash.sort_unstable();
        let set = |id| {
            let node = self.nodes.binary_search_by_key(&id, |x| x.0).ok()?;
            let hash = self.nodes[node].1.load(Relaxed);
            let i = by_hash.partition_point(|x| x.0 < hash);
            let &(h, s) = by_hash.get(i)?;
            (h == hash && by_hash.get(i + 1).is_none_or(|x| x.0 != h)).then_some(s)
        };
        let sampled = self.edges.len() as u32;
        let mut pairs = Vec::with_capacity(self.edges.len());
        for [s, p, o] in self.edges {
            if let (Some(a), Some(b)) = (set(s), set(o)) {
                pairs.push((p, a, b, 1u32));
            }
        }
        pairs.sort_unstable();
        pairs.dedup_by(|a, b| {
            if (a.0, a.1, a.2) != (b.0, b.1, b.2) {
                return false;
            }
            b.3 += a.3;
            true
        });
        pairs.shrink_to_fit();
        let degrees = self
            .degrees
            .into_iter()
            .map(|(p, a, b)| (p, a.into_inner(), b.into_inner()))
            .collect();
        Links {
            pairs,
            degrees,
            sampled,
        }
    }
}
