//! In-memory sort rows. Only the sort representation changes. Spill files
//! and permutation writers always receive logical 64-bit keys.
use super::{Key, Perm, Result, runs};
use crate::id::{Id, Tag};
use rayon::prelude::*;
use std::path::Path;

pub(super) trait Row: Copy + Default + Eq + Send + Sync {
    const COMPACT: bool;
    fn pack(key: Key) -> Result<Self>;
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
        runs::write_run_from_fast(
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
        par_radix_sort(rows);
    }
    fn write(
        path: &Path,
        rows: &[Self],
        group: usize,
        _shift: Option<u8>,
        _order: Perm,
    ) -> Result<u64> {
        runs::write_run_fast(path, rows, group)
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

    fn expand(self, shift: Option<u8>, _order: Perm) -> Key {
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

    fn sort_as(rows: &mut [Self], from: Perm, to: Perm) {
        permute(rows, from, to);
        par_radix_sort(rows);
    }

    fn write(
        path: &Path,
        rows: &[Self],
        group: usize,
        shift: Option<u8>,
        order: Perm,
    ) -> Result<u64> {
        runs::write_run_from_fast(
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

// A default graph leaves two words for the three terms. Keep the object
// verbatim, including wide inline literals. Blank nodes precede vocabulary
// ranks, so their 31-bit payloads can share a word with a single tag bit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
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
        par_radix_sort(rows);
    }

    fn write(
        path: &Path,
        rows: &[Self],
        group: usize,
        shift: Option<u8>,
        order: Perm,
    ) -> Result<u64> {
        runs::write_run_from_fast(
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

/// Fixed-width big-endian unsigned key view for in-place parallel radix sort.
pub(super) trait RadixKey: Copy + Ord + Send + Sync {
    const WORDS: usize;
    fn word(&self, idx: usize) -> u64;

    #[inline]
    fn byte(&self, byte: usize) -> u8 {
        (self.word(byte / 8) >> (56 - (byte % 8) * 8)) as u8
    }
}

impl RadixKey for Compact {
    const WORDS: usize = 2;
    #[inline]
    fn word(&self, idx: usize) -> u64 {
        let base = idx * 2;
        (u64::from(self[base]) << 32) | u64::from(self[base + 1])
    }
}

impl RadixKey for Triple {
    const WORDS: usize = 2;
    #[inline]
    fn word(&self, idx: usize) -> u64 {
        if idx == 0 { self.0 } else { self.1 }
    }
}

impl<const N: usize> RadixKey for [u64; N] {
    const WORDS: usize = N;
    #[inline]
    fn word(&self, idx: usize) -> u64 {
        self[idx]
    }
}

/// Parallel in-place 8-bit American Flag MSD radix sort with zero auxiliary row buffers.
///
/// Word-level `or`/`and` scans jump directly past leading constant bytes (e.g. fixed tags
/// or zero high bytes on 64-bit IDs), histograms run in parallel on large slices, and
/// cycle-following in-place scatter halves memory writes before recursing in parallel
/// across the 256 buckets. Callers must execute this inside a builder-owned Rayon pool.
pub(super) fn par_radix_sort<T: RadixKey>(rows: &mut [T]) {
    msd_radix::<T, true>(rows, 0);
}

/// Strictly sequential in-place 8-bit American Flag MSD radix sort. Never touches any
/// Rayon pool, avoiding global-pool deadlocks for medium-sized groups run outside a
/// builder-owned pool.
pub(super) fn seq_radix_sort<T: RadixKey>(rows: &mut [T]) {
    msd_radix::<T, false>(rows, 0);
}

fn find_first_diff_byte<T: RadixKey, const PARALLEL: bool>(
    rows: &[T],
    start_byte: usize,
) -> Option<usize> {
    let mut w = start_byte / 8;
    let bit_off = (start_byte % 8) * 8;
    while w < T::WORDS {
        let (or_bits, and_bits) =
            if PARALLEL && rows.len() >= 65_536 && rayon::current_num_threads() > 1 {
                rows.par_chunks(32_768)
                    .map(|chunk| {
                        let mut or_v = 0u64;
                        let mut and_v = u64::MAX;
                        for k in chunk {
                            let v = k.word(w);
                            or_v |= v;
                            and_v &= v;
                        }
                        (or_v, and_v)
                    })
                    .reduce(|| (0u64, u64::MAX), |(o1, a1), (o2, a2)| (o1 | o2, a1 & a2))
            } else {
                let mut or_v = 0u64;
                let mut and_v = u64::MAX;
                for k in rows {
                    let v = k.word(w);
                    or_v |= v;
                    and_v &= v;
                }
                (or_v, and_v)
            };
        let mut diff = or_bits ^ and_bits;
        if w == start_byte / 8 && bit_off > 0 {
            diff &= u64::MAX >> bit_off;
        }
        if diff != 0 {
            return Some(w * 8 + (diff.leading_zeros() as usize) / 8);
        }
        w += 1;
    }
    None
}

// In-place 8-bit American Flag MSD radix sort with cycle-following scatter.
fn msd_radix<T: RadixKey, const PARALLEL: bool>(rows: &mut [T], mut byte: usize) {
    const LEAF: usize = 512;
    let total_bytes = T::WORDS * 8;
    if rows.len() <= LEAF {
        rows.sort_unstable();
        return;
    }
    if byte >= total_bytes {
        return;
    }
    // Skip leading constant bytes at word boundaries or on large slices in one scan.
    if byte.is_multiple_of(8) || rows.len() >= 65_536 {
        let Some(next_byte) = find_first_diff_byte::<T, PARALLEL>(rows, byte) else {
            return;
        };
        byte = next_byte;
    }
    while byte < total_bytes {
        let counts = if PARALLEL && rows.len() >= 65_536 && rayon::current_num_threads() > 1 {
            rows.par_chunks(32_768)
                .map(|chunk| {
                    let mut c = [0usize; 256];
                    for k in chunk {
                        c[k.byte(byte) as usize] += 1;
                    }
                    c
                })
                .reduce(
                    || [0usize; 256],
                    |mut a, b| {
                        for i in 0..256 {
                            a[i] += b[i];
                        }
                        a
                    },
                )
        } else {
            let mut c = [0usize; 256];
            for k in rows.iter() {
                c[k.byte(byte) as usize] += 1;
            }
            c
        };
        if counts[rows[0].byte(byte) as usize] == rows.len() {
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
        for (i, &n) in counts.iter().enumerate() {
            end += n;
            while next[i] < end {
                let mut cur = rows[next[i]];
                loop {
                    let j = cur.byte(byte) as usize;
                    if j == i {
                        rows[next[i]] = cur;
                        next[i] += 1;
                        break;
                    }
                    let dst = next[j];
                    next[j] = dst + 1;
                    std::mem::swap(&mut cur, &mut rows[dst]);
                }
            }
        }
        if byte + 1 < total_bytes {
            let parallel = PARALLEL && rows.len() >= 16_384 && rayon::current_num_threads() > 1;
            let mut rest = rows;
            if parallel {
                let mut parts = Vec::new();
                for n in counts.into_iter().filter(|&n| n > 0) {
                    let (part, tail) = rest.split_at_mut(n);
                    rest = tail;
                    if n > 1 {
                        parts.push(part);
                    }
                }
                parts
                    .into_par_iter()
                    .for_each(|part| msd_radix::<T, true>(part, byte + 1));
            } else {
                for n in counts.into_iter().filter(|&n| n > 0) {
                    let (part, tail) = rest.split_at_mut(n);
                    rest = tail;
                    if n > 1 {
                        msd_radix::<T, false>(part, byte + 1);
                    }
                }
            }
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
                assert!(rows.iter().map(|row| row.expand(shift, to)).eq(expected));
            }
            from = to;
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

    #[test]
    fn par_radix_sort_matches_std_sort_for_all_key_types_at_scale() {
        // Exercise the parallel histogram (> 65_536 rows), constant-byte skipping,
        // heavy skew, duplicates, and all-equal slices across all RadixKey types.
        const N: usize = 70_000;
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut next_u64 = || {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            x
        };

        // 1. Triple with heavy predicate skew and mixed inline/vocab objects
        let mut triples: Vec<Triple> = (0..N)
            .map(|i| {
                let r = next_u64();
                let s = Id::new(Tag::Vocab, (r % 4096) + 1).0;
                let p = Id::new(Tag::Vocab, if i % 2 == 0 { 7 } else { (r >> 16) % 19 }).0;
                let o = if i % 3 == 0 {
                    Id::new(Tag::Int, r & ((1 << 58) - 1)).0
                } else {
                    Id::new(Tag::Vocab, (r >> 24) % 8192).0
                };
                Triple::pack([s, p, o, Id::DEFAULT_GRAPH.0]).unwrap()
            })
            .collect();
        let mut expected_triples = triples.clone();
        expected_triples.sort_unstable();
        par_radix_sort(&mut triples);
        assert_eq!(triples, expected_triples);

        // 2. [u64; 2] (Regroup<2> secondary key layout with constant high tag bytes)
        let mut pairs: Vec<[u64; 2]> = (0..N)
            .map(|i| {
                let r = next_u64();
                let a = Id::new(Tag::Vocab, if i % 4 == 0 { 99 } else { r & 0x3_FFFF }).0;
                let b = Id::new(Tag::Vocab, (r >> 20) & 0x7_FFFF).0;
                [a, b]
            })
            .collect();
        let mut expected_pairs = pairs.clone();
        expected_pairs.sort_unstable();
        par_radix_sort(&mut pairs);
        assert_eq!(pairs, expected_pairs);

        // 3. Key ([u64; 4]) with constant graph column and full-width objects
        let mut keys: Vec<Key> = (0..N)
            .map(|_| [next_u64() & 0xFFFF, next_u64() & 0xFF, next_u64(), 0])
            .collect();
        let mut expected_keys = keys.clone();
        expected_keys.sort_unstable();
        par_radix_sort(&mut keys);
        assert_eq!(keys, expected_keys);

        // 4. All-equal slice exits cleanly without panicking
        let mut same = vec![[1u64, 2, 3, 4]; N];
        par_radix_sort(&mut same);
        assert!(same.iter().all(|&v| v == [1, 2, 3, 4]));
    }
}
