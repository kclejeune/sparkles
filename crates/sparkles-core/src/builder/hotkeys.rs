//! The keys that recur across batches, kept once for the whole load.
//!
//! Each batch writes its distinct keys as a partial vocabulary, so a key that many
//! batches use is written, read back and merged once per batch. On the full DBpedia
//! load the partial vocabularies hold about three times the bytes of their distinct
//! keys. Most of the repeats are some tens of millions of IRIs that appear in tens to
//! hundreds of batches each.
//!
//! When a batch is written, each of its keys is looked up here first. A key that is
//! already hot gets its hot id. A key that an earlier batch wrote is made hot while
//! the memory budget allows. Other keys are recorded as seen and stay in the batch.
//! The batch writes the hot ids it uses as a list (see [`write_list`]), and its quads
//! refer to a hot key by its place in that list after the ranks of the batch's own
//! keys. The hot keys are written once, as one more partial vocabulary, when the parse
//! ends.
//!
//! Whether an earlier batch wrote a key is answered by a Bloom filter. A false
//! positive makes a key hot that did not need to be, which costs memory but changes
//! nothing else. Every key gets the same global id whichever partial vocabulary holds
//! it, so the index does not depend on which keys are hot.
//!
//! The hot keys and their table cost about the budget (`BuildOptions::hot_key_bytes`),
//! and the filter takes at most [`SEEN_BYTES`]. Both are held until the parse ends, which is
//! when a load's memory peaks. This trades that memory for fewer bytes of partial
//! vocabularies and a shorter vocabulary merge.

use super::{KeySet, codec};
use crate::error::{Error, Result};
use crate::index::read_varint_checked;
use crate::vocab::write_varint;
use parking_lot::Mutex;
use rayon::prelude::*;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// The hot keys are split into this many shards, each behind a lock of its own.
const SHARDS: usize = 256;
/// The bytes of the Bloom filter of seen keys, over all shards.
pub(super) const SEEN_BYTES: usize = 64 << 20;

/// Total bytes allocated across all shards for the seen-key Bloom filter at `budget`.
pub(super) fn bloom_bytes(budget: usize) -> usize {
    if budget == 0 {
        return 0;
    }
    let words = (budget / 4).min(SEEN_BYTES) / (8 * SHARDS);
    words.max(1) * 8 * SHARDS
}
/// The location and order arrays used to sort each hot id after parsing.
const SORT_BYTES: u64 = 12;
/// Skip long literals (e.g. multi-kilobyte abstracts) before touching the Bloom filter or
/// hot-key budget so one-off strings cannot pollute the filter or displace repeated IRIs.
const MAX_HOT_KEY_BYTES: usize = 256;

pub(super) struct HotKeys {
    budget: u64,
    words: usize,
    used: AtomicU64,
    /// set once the budget is spent, after which no key is made hot or recorded
    full: AtomicBool,
    next: AtomicU32,
    shards: Box<[Mutex<Shard>]>,
}

#[derive(Default)]
struct Shard {
    keys: KeySet,
    /// the hot id of each key of `keys`
    ids: Vec<u32>,
    /// the Bloom filter of the keys seen in this shard, allocated at its first use
    seen: Vec<u64>,
}

impl HotKeys {
    pub(super) fn new(budget: u64) -> HotKeys {
        HotKeys {
            budget,
            words: (budget as usize / 4).min(SEEN_BYTES) / (8 * SHARDS),
            used: AtomicU64::new(0),
            full: AtomicBool::new(budget == 0),
            next: AtomicU32::new(0),
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
        }
    }

    /// The number of hot keys.
    pub(super) fn len(&self) -> u32 {
        self.next.load(Ordering::Relaxed)
    }

    // The table uses the low and top bits, so the shard and Bloom filter
    // take theirs from a remix of the key hash.
    fn mix(hash: u64) -> u64 {
        let m = (hash ^ (hash >> 29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        m ^ (m >> 32)
    }

    /// Within each chunk the rank slots first link the keys of one shard
    /// in input order. Replace each link with the result while holding just
    /// that shard's lock. Rehashing avoids a separate hash array per batch.
    pub(super) fn classify_batch(&self, keys: &KeySet, rank: &mut [u32]) {
        const CHUNK: usize = 1 << 14;
        rank.par_chunks_mut(CHUNK)
            .enumerate()
            .for_each(|(chunk, slots)| {
                let base = chunk * CHUNK;
                let mut heads = [u32::MAX; SHARDS];
                for (i, slot) in slots.iter_mut().enumerate().rev() {
                    let key = keys.key((base + i) as u32);
                    if key.len() <= MAX_HOT_KEY_BYTES {
                        let shard = (Self::mix(KeySet::hash(key)) >> 56) as usize;
                        *slot = std::mem::replace(&mut heads[shard], i as u32);
                    }
                }
                // Start chunks at different locks to spread out contention.
                for j in 0..SHARDS {
                    let si = (j + chunk) % SHARDS;
                    let mut i = heads[si];
                    if i == u32::MAX {
                        continue;
                    }
                    let mut shard = self.shards[si].lock();
                    while i != u32::MAX {
                        let key = keys.key((base + i as usize) as u32);
                        let slot = &mut slots[i as usize];
                        i = *slot;
                        *slot = self
                            .classify_locked(&mut shard, KeySet::hash(key), key)
                            .unwrap_or(u32::MAX);
                    }
                }
            });
    }

    #[cfg(test)]
    fn classify(&self, key: &[u8]) -> Option<u32> {
        if key.len() > MAX_HOT_KEY_BYTES {
            return None;
        }
        let hash = KeySet::hash(key);
        let mut shard = self.shards[(Self::mix(hash) >> 56) as usize].lock();
        self.classify_locked(&mut shard, hash, key)
    }

    fn classify_locked(&self, shard: &mut Shard, hash: u64, key: &[u8]) -> Option<u32> {
        if let Some(i) = shard.keys.find(hash, key) {
            return Some(shard.ids[i as usize]);
        }
        if self.full.load(Ordering::Relaxed) {
            return None;
        }
        if shard.seen.is_empty() {
            shard.seen = vec![0; self.words.max(1)];
        }
        let m = Self::mix(hash);
        let word = (m >> 12) as usize % shard.seen.len();
        let bits = (1 << (m & 63)) | (1 << ((m >> 6) & 63));
        if shard.seen[word] & bits != bits {
            shard.seen[word] |= bits;
            return None;
        }
        let (new, old) = shard.keys.growth(&shard.ids, key.len());
        let cost = new as u64 + SORT_BYTES;
        if self
            .used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(cost).filter(|&n| n <= self.budget)
            })
            .is_err()
        {
            self.full.store(true, Ordering::Relaxed);
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        shard.keys.insert(hash, key);
        shard.ids.push(id);
        if old != 0 {
            self.used.fetch_sub(old as u64, Ordering::Relaxed);
        }
        Some(id)
    }

    /// Write the hot keys with `write`, sorted, and free them. Returns what `write`
    /// returns and the hot id of each key in sorted order.
    pub(super) fn write<T>(
        self,
        write: impl FnOnce(&mut dyn Iterator<Item = &[u8]>) -> Result<T>,
    ) -> Result<(T, Vec<u32>)> {
        let shards: Vec<Shard> = self
            .shards
            .into_vec()
            .into_iter()
            .map(|s| {
                let mut s = s.into_inner();
                s.seen = Vec::new();
                s
            })
            .collect();
        let n = self.next.into_inner() as usize;
        // the shard and the index in it of each hot id
        let mut at = vec![(u32::MAX, 0u32); n];
        for (si, s) in shards.iter().enumerate() {
            for (i, &id) in s.ids.iter().enumerate() {
                let slot = at
                    .get_mut(id as usize)
                    .ok_or_else(|| Error::Corrupt("hot key id".into()))?;
                *slot = (si as u32, i as u32);
            }
        }
        let key = |id: u32| {
            let (s, i) = at[id as usize];
            shards[s as usize].keys.key(i)
        };
        let mut order: Vec<u32> = (0..n as u32).collect();
        // The sort's 16 bytes per key fit in what the parsers held until now.
        super::keysort::sort(key, &mut order);
        let out = write(&mut order.iter().map(|&id| key(id)))?;
        Ok((out, order))
    }
}

/// Write the increasing hot `ids` a batch uses to `path`. Returns the size of the file.
///
/// The file holds the differences of the ids as varints, compressed with the loader's
/// codec, after the length of the varints as a little-endian `u32`.
pub(super) fn write_list(
    path: &Path,
    ids: impl Iterator<Item = u32>,
    disk: &super::ParseDisk,
) -> Result<u64> {
    let mut raw = Vec::new();
    let mut prev = 0;
    for id in ids {
        write_varint(&mut raw, (id - prev) as u64);
        prev = id;
    }
    let comp = codec::compress(&raw)?;
    disk.admit(4 + comp.len() as u64)?;
    let mut f = BufWriter::new(File::create(path)?);
    f.write_all(&(raw.len() as u32).to_le_bytes())?;
    f.write_all(&comp)?;
    f.flush()?;
    Ok(4 + comp.len() as u64)
}

/// Read the `n` hot ids of a batch that [`write_list`] wrote to `path`.
pub(super) fn read_list(path: &Path, n: u64) -> Result<Vec<u32>> {
    let bad = || Error::Corrupt(format!("hot key list {}", path.display()));
    let bytes = std::fs::read(path)?;
    let (len, comp) = bytes.split_first_chunk::<4>().ok_or_else(bad)?;
    let len = u32::from_le_bytes(*len) as usize;
    if len as u64 > n.saturating_mul(5) {
        return Err(bad());
    }
    let mut raw = Vec::new();
    codec::decompress(comp, len, &mut raw, "hot key list")?;
    let mut ids = Vec::with_capacity(n as usize);
    let (mut pos, mut id) = (0, 0u64);
    while pos < raw.len() {
        id += read_varint_checked(&raw, &mut pos).ok_or_else(bad)?;
        ids.push(u32::try_from(id).map_err(|_| bad())?);
    }
    if ids.len() as u64 != n {
        return Err(bad());
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouped_ranks_track_keys_across_chunks_and_budget_exhaustion() {
        let mut keys = KeySet::default();
        for i in 0..35_000u32 {
            keys.id(&i.to_le_bytes());
        }
        keys.id(&[b'x'; MAX_HOT_KEY_BYTES + 1]);
        for budget in [0, 32 << 10, 8 << 20] {
            let hot = HotKeys::new(budget);
            let mut rank = vec![u32::MAX; keys.len()];
            for _ in 0..3 {
                rank.fill(u32::MAX);
                hot.classify_batch(&keys, &mut rank);
            }
            let mut ids = Vec::new();
            for (i, &id) in rank.iter().enumerate() {
                assert_eq!(id, hot.classify(keys.key(i as u32)).unwrap_or(u32::MAX));
                if id != u32::MAX {
                    ids.push(id);
                }
            }
            ids.sort_unstable();
            assert!(ids.into_iter().eq(0..hot.len()));
            assert_eq!(rank.last(), Some(&u32::MAX));
            assert!(hot.used.load(Ordering::Relaxed) <= budget);
            if budget == 8 << 20 {
                assert_eq!(hot.len(), 35_000);
            }
        }
    }

    #[test]
    fn a_key_seen_twice_is_made_hot() {
        let hot = HotKeys::new(1 << 20);
        assert_eq!(hot.classify(b"a"), None);
        assert_eq!(hot.classify(b"b"), None);
        assert_eq!(hot.classify(b"a"), Some(0));
        assert_eq!(hot.classify(b"a"), Some(0));
        assert_eq!(hot.classify(b"b"), Some(1));
        let ((), order) = hot
            .write(|keys| {
                assert_eq!(keys.collect::<Vec<_>>(), [&b"a"[..], b"b"]);
                Ok(())
            })
            .unwrap();
        assert_eq!(order, [0, 1]);
    }

    #[test]
    fn a_list_of_hot_ids_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("b0.h");
        let ids = [0, 1, 7, 300, 70_000, u32::MAX - 1];
        write_list(&p, ids.iter().copied(), &Default::default()).unwrap();
        assert_eq!(read_list(&p, ids.len() as u64).unwrap(), ids);
        assert!(read_list(&p, 5).is_err());
    }

    #[test]
    fn no_key_is_made_hot_past_the_budget() {
        let hot =
            HotKeys::new(KeySet::default().growth(&Vec::<u32>::new(), 1).0 as u64 + SORT_BYTES);
        for k in [b"a", b"b", b"a", b"b"] {
            hot.classify(k);
        }
        assert_eq!(hot.len(), 1);
        assert_eq!(hot.classify(b"a"), Some(0));
        assert_eq!(hot.classify(b"b"), None);
        assert!(HotKeys::new(0).classify(b"a").is_none());
    }

    #[test]
    fn oversized_keys_are_never_made_hot() {
        let hot = HotKeys::new(1 << 20);
        let long = vec![b'x'; MAX_HOT_KEY_BYTES + 1];
        assert_eq!(hot.classify(&long), None);
        assert_eq!(hot.classify(&long), None);
        assert_eq!(hot.len(), 0);
        let max_ok = vec![b'y'; MAX_HOT_KEY_BYTES];
        assert_eq!(hot.classify(&max_ok), None);
        assert_eq!(hot.classify(&max_ok), Some(0));
        assert_eq!(hot.len(), 1);
    }
}
