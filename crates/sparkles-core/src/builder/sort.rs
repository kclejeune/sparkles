//! In-memory sort and merge rows. Spill files and permutation
//! writers always receive logical 64-bit keys.
use super::{Key, Perm, Result, runs};
use crate::id::{Id, Tag};
use rayon::prelude::*;
use std::path::Path;

pub(super) trait Row: Copy + Default + Ord + Send + Sync {
    const COMPACT: bool;
    fn pack(key: Key) -> Result<Self>;
    // Run files carry logical keys, even on the partitioned grid. Undo
    // the expansion only for the in-memory merge comparison.
    fn from_run(mut key: Key, shift: Option<u8>, order: Perm) -> Result<Self> {
        if Self::COMPACT
            && let Some(bits) = shift
        {
            for x in &mut key {
                if Id(*x).tag() == Tag::Vocab {
                    let payload = Id(*x).payload();
                    if payload == 0 || payload.trailing_zeros() < u32::from(bits) {
                        return Err(crate::Error::Corrupt(
                            "off-grid vocabulary id in run".into(),
                        ));
                    }
                    *x = Id::new(Tag::Vocab, (payload >> bits) - 1).0;
                }
            }
        }
        Self::pack_ordered(key, order)
    }
    fn pack_ordered(key: Key, _order: Perm) -> Result<Self> {
        Self::pack(key)
    }
    fn retained_spo(_rows: Vec<Self>) -> Option<Vec<Compact>> {
        None
    }
    fn expand(self, shift: Option<u8>, order: Perm) -> Key;
    fn sort_as(rows: &mut [Self], from: Perm, to: Perm);

    fn write(
        path: &Path,
        rows: &[Self],
        group: usize,
        shift: Option<u8>,
        order: Perm,
    ) -> Result<u64> {
        runs::write_run_from(
            path,
            rows.len(),
            group,
            &Default::default(),
            |range, out| {
                out.extend(
                    rows[range]
                        .iter()
                        .copied()
                        .map(|row| row.expand(shift, order)),
                );
            },
        )
    }
}

fn permute<T: Copy + Send>(rows: &mut [[T; 4]], from: Perm, to: Perm) {
    if from != to {
        let order = to
            .order()
            .map(|slot| from.order().iter().position(|&i| i == slot).unwrap());
        rows.par_iter_mut()
            .with_min_len(1 << 14)
            .for_each(|row| *row = order.map(|i| row[i]));
    }
}

impl Row for Key {
    const COMPACT: bool = false;
    fn pack(key: Key) -> Result<Self> {
        Ok(key)
    }
    fn expand(self, _shift: Option<u8>, _order: Perm) -> Key {
        self
    }
    fn sort_as(rows: &mut [Self], from: Perm, to: Perm) {
        permute(rows, from, to);
        rows.par_sort_unstable();
    }
    fn write(
        path: &Path,
        rows: &[Self],
        group: usize,
        _shift: Option<u8>,
        _order: Perm,
    ) -> Result<u64> {
        runs::write_run(path, rows, group)
    }
}

pub(super) type Compact = [u32; 4];
const MASK: u64 = (1 << 28) - 1;
pub(super) fn fits(id: u64) -> bool {
    id & crate::id::PAYLOAD_MASK <= MASK
}

fn expand_slot(id: u32, shift: Option<u8>) -> u64 {
    let value = u64::from(id);
    let tag = (value & !MASK) << 32;
    let payload = value & MASK;
    // Only vocabulary ranks use the grid, in any column.
    if let Some(shift) = shift
        && tag == (Tag::Vocab as u64) << crate::id::PAYLOAD_BITS
    {
        tag | ((payload + 1) << shift)
    } else {
        tag | payload
    }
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

    fn expand(self, shift: Option<u8>, _order: Perm) -> Key {
        self.map(|id| expand_slot(id, shift))
    }

    fn write(
        path: &Path,
        rows: &[Self],
        group: usize,
        shift: Option<u8>,
        _order: Perm,
    ) -> Result<u64> {
        runs::write_packed(path, rows, group, |row, c| expand_slot(row[c], shift))
    }

    fn sort_as(rows: &mut [Self], from: Perm, to: Perm) {
        permute(rows, from, to);
        radix(rows, 0);
    }
}

// A default graph leaves two words for the three terms. Keep the object
// verbatim, including wide inline literals. Blank nodes precede vocabulary
// ranks, so their 31-bit payloads can share a word with a single tag bit.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Triple(u64, u64);

impl Triple {
    const VOCAB: u64 = 1 << 31;

    fn resource(raw: u64) -> Result<u64> {
        let id = Id(raw);
        if id.payload() < Self::VOCAB {
            match id.tag() {
                Tag::BNode => return Ok(id.payload()),
                Tag::Vocab => return Ok(Self::VOCAB | id.payload()),
                _ => {}
            }
        }
        Err(crate::Error::Corrupt(
            "invalid packed triple resource".into(),
        ))
    }
}

impl Row for Triple {
    const COMPACT: bool = true;

    fn pack([s, p, o, g]: Key) -> Result<Self> {
        if g != Id::DEFAULT_GRAPH.0 {
            return Err(crate::Error::Corrupt("named graph in packed triple".into()));
        }
        Ok(Self((Self::resource(s)? << 32) | Self::resource(p)?, o))
    }

    fn pack_ordered(key: Key, order: Perm) -> Result<Self> {
        if order == Perm::Osp {
            let [o, s, p, g] = key;
            let Self(pair, object) = Self::pack([s, p, o, g])?;
            Ok(Self(object, pair))
        } else {
            Self::pack(key)
        }
    }

    fn expand(self, shift: Option<u8>, order: Perm) -> Key {
        let (pair, object) = match order {
            Perm::Osp => (self.1, self.0),
            Perm::Spo | Perm::Pso => (self.0, self.1),
            _ => unreachable!("only primary triple orders are sorted"),
        };
        let label = |rank| {
            Id::new(
                Tag::Vocab,
                match shift {
                    Some(bits) => (rank + 1) << bits,
                    None => rank,
                },
            )
            .0
        };
        let resource = |word| {
            if word < Self::VOCAB {
                Id::bnode(word).0
            } else {
                label(word - Self::VOCAB)
            }
        };
        let a = resource(pair >> 32);
        let b = resource(pair & u64::from(u32::MAX));
        let o = if shift.is_some() && Id(object).tag() == Tag::Vocab {
            label(Id(object).payload())
        } else {
            object
        };
        if order == Perm::Osp {
            [o, a, b, Id::DEFAULT_GRAPH.0]
        } else {
            [a, b, o, Id::DEFAULT_GRAPH.0]
        }
    }

    fn sort_as(rows: &mut [Self], from: Perm, to: Perm) {
        if from != to {
            rows.par_iter_mut().with_min_len(1 << 14).for_each(|row| {
                if from == Perm::Osp {
                    std::mem::swap(&mut row.0, &mut row.1);
                }
                if from == Perm::Pso || to == Perm::Pso {
                    row.0 = row.0.rotate_left(32);
                }
                if to == Perm::Osp {
                    std::mem::swap(&mut row.0, &mut row.1);
                }
            });
        }
        rows.par_sort_unstable();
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

    #[test]
    fn packed_triples_preserve_wide_objects_in_all_primary_orders() {
        assert_eq!(size_of::<Triple>(), 16);
        let max = (1 << 31) - 1;
        let vocab = |rank| Id::new(Tag::Vocab, rank).0;
        let graph = Id::DEFAULT_GRAPH.0;
        for bad in [Id::bnode(max + 1).0, vocab(max + 1), graph] {
            assert!(Triple::pack([bad, vocab(0), 0, graph]).is_err());
            assert!(Triple::pack([vocab(0), bad, 0, graph]).is_err());
        }
        assert!(Triple::pack([vocab(1); 4]).is_err());
        let mut keys = Vec::new();
        for s in [vocab(max), Id::bnode(max).0, vocab(0), Id::bnode(0).0] {
            for p in [vocab(3), vocab(max)] {
                for o in [
                    Id::new(Tag::Int, crate::id::PAYLOAD_MASK).0,
                    vocab(max),
                    Id::bnode(1 << 40).0,
                    vocab(0),
                    Id::new(Tag::Decimal, 1 << 58).0,
                    vocab(0),
                ] {
                    keys.push([s, p, o, graph]);
                }
            }
        }
        let mut rows: Vec<_> = keys.iter().map(|&key| Triple::pack(key).unwrap()).collect();
        let mut from = Perm::Spo;
        for to in [
            Perm::Spo,
            Perm::Osp,
            Perm::Pso,
            Perm::Spo,
            Perm::Pso,
            Perm::Osp,
            Perm::Spo,
        ] {
            Triple::sort_as(&mut rows, from, to);
            for shift in [None, Some(24)] {
                let mut expected: Vec<_> = keys
                    .iter()
                    .map(|key| {
                        super::super::reorder(Perm::Spo, to, key).map(|v| match shift {
                            Some(n) if Id(v).tag() == Tag::Vocab => {
                                vocab((Id(v).payload() + 1) << n)
                            }
                            _ => v,
                        })
                    })
                    .collect();
                expected.sort_unstable();
                for (row, key) in rows.iter().zip(expected) {
                    assert_eq!(row.expand(shift, to), key);
                    assert!(Triple::from_run(key, shift, to).unwrap() == *row);
                }
            }
            from = to;
        }
    }

    #[test]
    fn packed_run_preserves_the_full_width_block_encoding() {
        let original = tempfile::NamedTempFile::new().unwrap();
        let packed = tempfile::NamedTempFile::new().unwrap();
        let rows = (0..=runs::RUN_BLOCK as u64)
            .map(|rank| {
                Compact::pack([
                    Id::new(Tag::Vocab, rank).0,
                    Id::bnode(8).0,
                    Id::new(Tag::Int, rank % 103).0,
                    Id::DEFAULT_GRAPH.0,
                ])
                .unwrap()
            })
            .collect::<Vec<_>>();
        for shift in [None, Some(31)] {
            let keys: Vec<_> = rows
                .iter()
                .map(|row| row.expand(shift, Perm::Spo))
                .collect();
            runs::write_run(original.path(), &keys, 2).unwrap();
            Compact::write(packed.path(), &rows, 2, shift, Perm::Spo).unwrap();
            assert_eq!(
                std::fs::read(original.path()).unwrap(),
                std::fs::read(packed.path()).unwrap()
            );
            for (&key, &row) in keys.iter().zip(&rows) {
                assert_eq!(Compact::from_run(key, shift, Perm::Spo).unwrap(), row);
            }
        }
        for bad in [0, 1, 1 << 30] {
            let key = [Id::new(Tag::Vocab, bad).0; 4];
            assert!(Compact::from_run(key, Some(31), Perm::Spo).is_err());
        }
    }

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
            assert_eq!(row.expand(None, Perm::Spo), key);
            key[0] = Id::new(Tag::Vocab, 1 << shift).0;
            key[1] = Id::new(Tag::Vocab, terms << shift).0;
            assert_eq!(row.expand(Some(shift), Perm::Spo), key);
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
                    .map(|row| row.expand(None, p))
                    .eq(full.iter().copied())
            );
            prev = p;
        }
    }
}
