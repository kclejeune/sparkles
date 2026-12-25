//! In-memory sort rows. Only the sort representation changes. Spill files
//! and permutation writers always receive logical 64-bit keys.
use super::{Key, Perm, Result, runs};
use rayon::prelude::*;
use std::path::Path;

pub(super) trait Row: Copy + Default + Eq + Send + Sync {
    const COMPACT: bool;
    fn pack(key: Key) -> Result<Self>;
    fn retained_spo(_rows: Vec<Self>) -> Option<Vec<Compact>> {
        None
    }
    fn expand(self, shift: Option<u8>) -> Key;
    fn sort(rows: &mut [Self]);
    fn write(path: &Path, rows: &[Self], group: usize, shift: Option<u8>) -> Result<u64>;

    fn reorder(self, order: [usize; 4]) -> Self;

    fn sort_as(rows: &mut [Self], from: Perm, to: Perm) {
        if from != to {
            let order = to
                .order()
                .map(|slot| from.order().iter().position(|&i| i == slot).unwrap());
            rows.par_iter_mut()
                .with_min_len(1 << 14)
                .for_each(|row| *row = row.reorder(order));
        }
        Self::sort(rows);
    }
}

impl Row for Key {
    const COMPACT: bool = false;
    fn pack(key: Key) -> Result<Self> {
        Ok(key)
    }
    fn expand(self, _shift: Option<u8>) -> Key {
        self
    }
    fn reorder(self, order: [usize; 4]) -> Self {
        order.map(|i| self[i])
    }
    fn sort(rows: &mut [Self]) {
        rows.par_sort_unstable();
    }
    fn write(path: &Path, rows: &[Self], group: usize, _shift: Option<u8>) -> Result<u64> {
        runs::write_run(path, rows, group)
    }
}

pub(super) type Compact = [u32; 4];
const MASK: u64 = (1 << 28) - 1;
pub(super) fn fits(id: u64) -> bool {
    id & crate::id::PAYLOAD_MASK <= MASK
}

impl Row for Compact {
    const COMPACT: bool = true;
    fn retained_spo(rows: Vec<Self>) -> Option<Vec<Compact>> {
        Some(rows)
    }

    fn pack(key: Key) -> Result<Self> {
        if !key.into_iter().all(fits) {
            return Err(crate::Error::Corrupt(
                "wide id in a compact sort batch".into(),
            ));
        }
        Ok(key.map(|id| ((id >> 32) | (id & MASK)) as u32))
    }

    fn expand(self, shift: Option<u8>) -> Key {
        self.map(|id| {
            let value = u64::from(id);
            let tag = (value & !MASK) << 32;
            let payload = value & MASK;
            // Full `partitioned` grids start at one. Only vocabulary ranks use
            // the grid, regardless of the column after reordering.
            if let Some(shift) = shift
                && tag == (crate::id::Tag::Vocab as u64) << crate::id::PAYLOAD_BITS
            {
                tag | ((payload + 1) << shift)
            } else {
                tag | payload
            }
        })
    }

    fn reorder(self, order: [usize; 4]) -> Self {
        order.map(|i| self[i])
    }
    fn sort(rows: &mut [Self]) {
        radix(rows, 0);
    }

    fn write(path: &Path, rows: &[Self], group: usize, shift: Option<u8>) -> Result<u64> {
        runs::write_run_from(
            path,
            rows.len(),
            group,
            &Default::default(),
            |range, out| {
                out.extend(rows[range].iter().copied().map(|row| row.expand(shift)));
            },
        )
    }
}

// In-place MSD partitioning. The first nonconstant byte separates
// independent buckets. No second scatter array competes with the rows.
fn radix(rows: &mut [Compact], mut byte: usize) {
    if rows.len() < 4096 {
        rows.sort_unstable();
        return;
    }
    while byte < 16 {
        let digit = |k: &Compact| (k[byte / 4] >> (24 - (byte % 4) * 8)) as u8 as usize;
        let mut counts = [0usize; 256];
        for k in rows.iter() {
            counts[digit(k)] += 1;
        }
        if counts[digit(&rows[0])] == rows.len() {
            byte += 1;
            continue;
        }
        let mut total = 0;
        let mut next = counts.map(|n| {
            let start = total;
            total += n;
            start
        });
        let mut end = 0;
        for (i, n) in counts.iter().enumerate() {
            end += n;
            while next[i] < end {
                let j = digit(&rows[next[i]]);
                if i != j {
                    rows.swap(next[i], next[j]);
                }
                next[j] += 1;
            }
        }
        if byte < 15 {
            let mut rest = rows;
            let mut parts = Vec::new();
            for n in counts.into_iter().filter(|&n| n > 0) {
                let (part, tail) = rest.split_at_mut(n);
                rest = tail;
                if n > 1 {
                    parts.push(part);
                }
            }
            parts.into_par_iter().for_each(|part| radix(part, byte + 1));
        }
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{Id, Tag};
    #[test]
    fn format6_compact_grid_boundaries() {
        for terms in [1, 2, MASK, MASK + 1] {
            let shift = crate::format6::writer::shift(terms).unwrap();
            let mut key = [
                Id::new(Tag::Vocab, 0).0,
                Id::new(Tag::Vocab, terms - 1).0,
                Id::bnode(MASK).0,
                Id::DEFAULT_GRAPH.0,
            ];
            let row = Compact::pack(key).unwrap();
            assert_eq!(row.expand(None), key);
            key[0] = Id::new(Tag::Vocab, 1 << shift).0;
            key[1] = Id::new(Tag::Vocab, terms << shift).0;
            assert_eq!(row.expand(Some(shift)), key);
        }
        assert!(Compact::pack([Id::new(Tag::Vocab, MASK + 1).0; 4]).is_err());
    }

    #[test]
    fn compact_order_handles_tags_duplicates_and_skew() {
        assert!(!fits(Id::new(Tag::Vocab, MASK + 1).0));
        let mut full = (0..32000u64)
            .rev()
            .map(|i| {
                [
                    Id::new(Tag::Vocab, MASK).0,
                    Id::bnode(i % 2).0,
                    Id::new(if i % 4 == 0 { Tag::Vocab } else { Tag::Int }, i % 8192).0,
                    Id::DEFAULT_GRAPH.0,
                ]
            })
            .collect::<Vec<Key>>();
        let mut small = full
            .iter()
            .map(|&k| Compact::pack(k).unwrap())
            .collect::<Vec<_>>();
        let mut prev = Perm::Spo;
        for p in Perm::ALL {
            Compact::sort_as(&mut small, prev, p);
            for row in &mut full {
                *row = super::super::reorder(prev, p, row);
            }
            full.sort_unstable();
            assert!(
                small
                    .iter()
                    .copied()
                    .map(|row| row.expand(None))
                    .eq(full.iter().copied())
            );
            prev = p;
        }
    }
}
