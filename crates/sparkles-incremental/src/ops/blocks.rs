//! The kept rows of an ordered window as a list of blocks with counts (spec F13 §4.4).
//!
//! A sorted vector shifts every later row on an insertion, and it finds the row at a
//! position of the bag only by adding up the copies before it. Here the rows stand in
//! blocks of at most [`BLOCK_MAX`] entries, and each block keeps its number of copies.
//! An insertion or removal shifts at most one block, and a position is found by passing
//! over whole blocks. The list also keeps the size of its keys' strings, so that a pass
//! knows the state's memory without visiting the rows.

use super::super::zset::Row;
use sparkles_core::sparql::sortkey::SortKey;
use std::sync::Arc;

/// The most entries of a block.
pub(super) const BLOCK_MAX: usize = 256;
/// The entries of a block that a build fills, which leaves room for insertions.
const BLOCK_FILL: usize = 192;
/// A block with fewer entries joins a neighbour that has room.
const BLOCK_MIN: usize = 48;

/// One kept row.
#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub row: Row,
    /// the copies kept, at least 1
    pub w: i64,
    pub keys: Arc<[SortKey]>,
    pub serial: u64,
}

impl Entry {
    fn payload(&self) -> u64 {
        self.keys.iter().map(SortKey::payload_bytes).sum()
    }
}

/// The place of an entry: its block and its index there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct At {
    pub block: usize,
    pub index: usize,
}

#[derive(Debug)]
struct Block {
    entries: Vec<Entry>,
    held: i64,
}

impl Clone for Block {
    fn clone(&self) -> Block {
        let mut entries = Vec::with_capacity(self.entries.capacity());
        entries.extend_from_slice(&self.entries);
        Block {
            entries,
            held: self.held,
        }
    }
}

/// Entries in order. No block is empty.
#[derive(Clone, Debug, Default)]
pub(super) struct Blocks {
    blocks: Vec<Block>,
    len: usize,
    held: i64,
    /// the entry slots the blocks allocate
    slots: usize,
    /// the bytes of the keys' strings
    payload: u64,
}

impl Blocks {
    pub fn len(&self) -> usize {
        self.len
    }

    /// The copies of the kept rows.
    pub fn held(&self) -> i64 {
        self.held
    }

    #[cfg(test)]
    pub fn slots(&self) -> usize {
        self.slots
    }

    /// The bytes of the block list, the entries' slots and the keys' strings.
    pub fn bytes(&self) -> u64 {
        (self.slots * size_of::<Entry>() + self.blocks.capacity() * size_of::<Block>()) as u64
            + self.payload
    }

    /// The bytes that a list of `n` entries allocates besides its keys' strings.
    pub fn bytes_for(n: usize) -> u64 {
        (n * size_of::<Entry>()
            + (n / BLOCK_FILL + 1).next_power_of_two().max(4) * size_of::<Block>()) as u64
    }

    /// Append an entry that orders after every other. `more` is the number of entries
    /// known to follow, which sizes a new block.
    pub fn push(&mut self, e: Entry, more: usize) {
        if self
            .blocks
            .last()
            .is_none_or(|b| b.entries.len() >= BLOCK_FILL)
        {
            let entries = Vec::with_capacity((more + 1).min(BLOCK_FILL));
            self.slots += entries.capacity();
            self.blocks.push(Block { entries, held: 0 });
        }
        let at = At {
            block: self.blocks.len() - 1,
            index: self.blocks.last().expect("a block").entries.len(),
        };
        self.insert(at, e);
    }

    /// Insert `e` before the entry at `at`, which may be the end of a block.
    pub fn insert(&mut self, at: At, e: Entry) {
        if self.blocks.is_empty() {
            self.push(e, 0);
            return;
        }
        let At {
            mut block,
            mut index,
        } = at;
        // the end of the list is the end of its last block
        if block == self.blocks.len() {
            block -= 1;
            index = self.blocks[block].entries.len();
        }
        if self.blocks[block].entries.len() == BLOCK_MAX {
            let b = &mut self.blocks[block];
            let tail: Vec<Entry> = b.entries.drain(BLOCK_MAX / 2..).collect();
            let held: i64 = tail.iter().map(|e| e.w).sum();
            b.held -= held;
            self.slots += tail.capacity();
            self.blocks.insert(
                block + 1,
                Block {
                    entries: tail,
                    held,
                },
            );
            if index > BLOCK_MAX / 2 {
                block += 1;
                index -= BLOCK_MAX / 2;
            }
        }
        self.len += 1;
        self.held += e.w;
        self.payload += e.payload();
        let b = &mut self.blocks[block];
        if b.entries.len() == b.entries.capacity() {
            let before = b.entries.capacity();
            let to = (before * 2).clamp(4, BLOCK_MAX);
            b.entries.reserve_exact(to - before);
            self.slots += b.entries.capacity() - before;
        }
        b.held += e.w;
        b.entries.insert(index, e);
    }

    pub fn get(&self, at: At) -> &Entry {
        &self.blocks[at.block].entries[at.index]
    }

    pub fn last(&self) -> Option<&Entry> {
        self.blocks.last()?.entries.last()
    }

    /// Add `w` to the copies of the entry at `at`, which keeps at least one.
    pub fn add(&mut self, at: At, w: i64) {
        let b = &mut self.blocks[at.block];
        b.entries[at.index].w += w;
        debug_assert!(b.entries[at.index].w > 0);
        b.held += w;
        self.held += w;
    }

    pub fn remove(&mut self, at: At) -> Entry {
        let b = &mut self.blocks[at.block];
        let e = b.entries.remove(at.index);
        b.held -= e.w;
        self.held -= e.w;
        self.len -= 1;
        self.payload -= e.payload();
        self.settle(at.block);
        e
    }

    /// Drop an empty block, and join a short one with a neighbour that has room.
    fn settle(&mut self, block: usize) {
        let n = self.blocks[block].entries.len();
        if n == 0 {
            self.slots -= self.blocks[block].entries.capacity();
            self.blocks.remove(block);
        } else if n < BLOCK_MIN {
            let fits = |i: usize| {
                self.blocks
                    .get(i)
                    .is_some_and(|b| b.entries.len() + n <= BLOCK_FILL)
            };
            let first = if block > 0 && fits(block - 1) {
                block - 1
            } else if fits(block + 1) {
                block
            } else {
                return;
            };
            let next = self.blocks.remove(first + 1);
            let b = &mut self.blocks[first];
            let before = b.entries.capacity();
            b.entries.reserve_exact(next.entries.len());
            self.slots = self.slots - before - next.entries.capacity() + b.entries.capacity();
            b.entries.extend(next.entries);
            b.held += next.held;
        }
        if self.blocks.capacity() > 2 * self.blocks.len() + 64 {
            self.blocks.shrink_to_fit();
        }
    }

    /// Drop copies from the end until at most `cap` are left, giving each entry that
    /// loses its last copy to `gone`.
    pub fn trim(&mut self, cap: i64, mut gone: impl FnMut(Entry)) {
        while self.held > cap {
            let excess = self.held - cap;
            let block = self.blocks.len() - 1;
            let index = self.blocks[block].entries.len() - 1;
            let at = At { block, index };
            if self.get(at).w <= excess {
                gone(self.remove(at));
            } else {
                self.add(at, -excess);
            }
        }
    }

    /// The first place whose entry does not satisfy `before`, which holds for a prefix
    /// of the entries.
    pub fn partition(&self, before: impl Fn(&Entry) -> bool) -> At {
        let block = self
            .blocks
            .partition_point(|b| before(b.entries.last().expect("a full block")));
        let index = self
            .blocks
            .get(block)
            .map_or(0, |b| b.entries.partition_point(&before));
        At { block, index }
    }

    /// The entries from `at` on, with their places.
    pub fn from(&self, at: At) -> impl Iterator<Item = (At, &Entry)> {
        self.blocks
            .iter()
            .enumerate()
            .skip(at.block)
            .flat_map(move |(block, b)| {
                let start = if block == at.block { at.index } else { 0 };
                b.entries[start.min(b.entries.len())..]
                    .iter()
                    .enumerate()
                    .map(move |(i, e)| {
                        (
                            At {
                                block,
                                index: start + i,
                            },
                            e,
                        )
                    })
            })
    }

    pub fn iter(&self) -> impl Iterator<Item = &Entry> {
        self.blocks.iter().flat_map(|b| &b.entries)
    }

    pub fn into_entries(self) -> impl Iterator<Item = Entry> {
        self.blocks.into_iter().flat_map(|b| b.entries)
    }

    /// The number of copies before each block.
    pub fn starts(&self) -> Vec<i64> {
        self.blocks
            .iter()
            .scan(0i64, |at, b| {
                let start = *at;
                *at += b.held;
                Some(start)
            })
            .collect()
    }

    /// The bytes of [`starts`](Self::starts).
    pub fn starts_bytes(&self) -> u64 {
        (self.blocks.len() * size_of::<i64>()) as u64
    }

    /// The number of copies before the entry at `at`, from the blocks' `starts`.
    pub fn rank(&self, starts: &[i64], at: At) -> i64 {
        let before = &self.blocks[at.block].entries[..at.index];
        starts[at.block] + before.iter().map(|e| e.w).sum::<i64>()
    }

    /// The entries from the one that holds the copy at `rank`, each with the number of
    /// copies before it.
    pub fn iter_from_rank(&self, rank: i64) -> impl Iterator<Item = (i64, &Entry)> {
        let mut start = 0i64;
        let mut block = 0;
        while let Some(b) = self.blocks.get(block)
            && start + b.held <= rank
        {
            start += b.held;
            block += 1;
        }
        self.blocks[block..]
            .iter()
            .flat_map(|b| &b.entries)
            .scan(start, |at, e| {
                let before = *at;
                *at += e.w;
                Some((before, e))
            })
            .skip_while(move |(at, e)| at + e.w <= rank)
    }

    /// Give each entry in order its keys, stopping at the first error, after which no
    /// entry has any.
    pub fn set_keys<E>(
        &mut self,
        mut keys: impl FnMut(&Entry) -> Result<Arc<[SortKey]>, E>,
    ) -> Result<(), E> {
        let mut payload = 0;
        for e in self.blocks.iter_mut().flat_map(|b| &mut b.entries) {
            match keys(e) {
                Ok(k) => {
                    e.keys = k;
                    payload += e.payload();
                }
                Err(err) => {
                    self.clear_keys();
                    return Err(err);
                }
            }
        }
        self.payload = payload;
        Ok(())
    }

    /// Drop every entry's keys, as in rows loaded from a checkpoint.
    pub fn clear_keys(&mut self) {
        let none: Arc<[SortKey]> = Arc::from([]);
        for e in self.blocks.iter_mut().flat_map(|b| &mut b.entries) {
            e.keys = none.clone();
        }
        self.payload = 0;
    }

    /// The list of `entries`, for tests.
    #[cfg(test)]
    pub fn of(entries: Vec<Entry>) -> Blocks {
        let mut out = Blocks::default();
        let mut more = entries.len();
        for e in entries {
            more -= 1;
            out.push(e, more);
        }
        out
    }

    /// Check the counts against the entries.
    #[cfg(test)]
    pub fn check(&self) {
        let mut slots = 0;
        for b in &self.blocks {
            assert!((1..=BLOCK_MAX).contains(&b.entries.len()));
            assert_eq!(b.held, b.entries.iter().map(|e| e.w).sum::<i64>());
            assert!(b.entries.iter().all(|e| e.w > 0));
            slots += b.entries.capacity();
        }
        assert_eq!(slots, self.slots);
        assert_eq!(self.len, self.iter().count());
        assert_eq!(self.held, self.iter().map(|e| e.w).sum::<i64>());
        assert_eq!(self.payload, self.iter().map(Entry::payload).sum::<u64>());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles_core::id::Id;
    use sparkles_core::sparql::value::Value;

    fn entry(key: i64, w: i64) -> Entry {
        let text = Value::Str(format!("{key:06}").as_str().into());
        Entry {
            row: Box::new([Id(key as u64)]),
            w,
            keys: Arc::from([SortKey::new(Some(text))]),
            serial: key as u64,
        }
    }

    /// A list of blocks follows a sorted vector through random edits, and its counts
    /// and byte totals stay those of its entries.
    #[test]
    fn blocks_follow_a_sorted_vector() {
        use rand::{RngExt, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(1294);
        let mut blocks = Blocks::default();
        let mut model: Vec<(i64, i64)> = Vec::new();
        for i in 0..1000 {
            blocks.push(entry(i * 4, 1), 999 - i as usize);
            model.push((i * 4, 1));
        }
        blocks.check();
        for step in 0..6000 {
            // the list grows, shrinks nearly to nothing and grows again
            let grow = if (2000..5000).contains(&step) { 1 } else { 8 };
            let key = rng.random_range(0..4000i64);
            let at = blocks.partition(|e| e.serial < key as u64);
            let i = model.partition_point(|m| m.0 < key);
            let same = model.get(i).is_some_and(|m| m.0 == key);
            if rng.random_range(0..10) < grow {
                let w = rng.random_range(1..4);
                if same {
                    blocks.add(at, w);
                    model[i].1 += w;
                } else {
                    blocks.insert(at, entry(key, w));
                    model.insert(i, (key, w));
                }
            } else if i < model.len() {
                assert_eq!(blocks.remove(at).serial, model.remove(i).0 as u64);
            }
            if step % 97 == 0 {
                blocks.check();
                let got: Vec<_> = blocks.iter().map(|e| (e.serial as i64, e.w)).collect();
                assert_eq!(got, model);
                let starts = blocks.starts();
                let rank = rng.random_range(0..blocks.held() + 5);
                let mut before = 0;
                let want: Vec<_> = model
                    .iter()
                    .map(|&(k, w)| {
                        before += w;
                        (before - w, k, w)
                    })
                    .filter(|(b, _, w)| b + w > rank)
                    .collect();
                let got: Vec<_> = blocks
                    .iter_from_rank(rank)
                    .map(|(b, e)| (b, e.serial as i64, e.w))
                    .collect();
                assert_eq!(got, want);
                for (at, e) in blocks.from(At { block: 0, index: 0 }).step_by(37) {
                    let i = model.partition_point(|m| m.0 < e.serial as i64);
                    let want: i64 = model[..i].iter().map(|m| m.1).sum();
                    assert_eq!(blocks.rank(&starts, at), want);
                }
            }
        }
        let cap = blocks.held() / 2 + 1;
        let mut gone = 0;
        blocks.trim(cap, |_| gone += 1);
        blocks.check();
        assert_eq!(blocks.held(), cap);
        assert!(gone > 0);
        blocks.clear_keys();
        blocks.check();
    }
}
