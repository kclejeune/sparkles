//! Immutable dictionary entries recovered before the first writer mark.
//! A stage can retain a shorter prefix without copying keys or the index.
use std::hash::BuildHasher;
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct Prefix {
    data: Arc<Arena>,
    len: usize,
}

struct Arena {
    bytes: Vec<u8>,
    ends: Vec<usize>,
    index: hashbrown::HashTable<usize>,
}

impl Arena {
    fn key(&self, id: usize) -> &[u8] {
        let start = if id == 0 { 0 } else { self.ends[id - 1] };
        &self.bytes[start..self.ends[id]]
    }

    fn find(&self, key: &[u8]) -> Option<usize> {
        self.index
            .find(rustc_hash::FxBuildHasher.hash_one(key), |&i| {
                self.key(i) == key
            })
            .copied()
    }
}

impl Prefix {
    pub(super) fn open(keys: &[&[u8]]) -> Self {
        // Parsed entries occupy disjoint ranges of the already checked wire.
        let mut data = Arena {
            bytes: Vec::with_capacity(keys.iter().map(|k| k.len()).sum()),
            ends: Vec::with_capacity(keys.len()),
            index: hashbrown::HashTable::with_capacity(keys.len()),
        };
        for &key in keys {
            if data.find(key).is_some() {
                continue;
            }
            let i = data.ends.len();
            data.bytes.extend_from_slice(key);
            data.ends.push(data.bytes.len());
            let (ends, bytes) = (&data.ends, &data.bytes);
            data.index
                .insert_unique(rustc_hash::FxBuildHasher.hash_one(key), i, |&id| {
                    let start = if id == 0 { 0 } else { ends[id - 1] };
                    rustc_hash::FxBuildHasher.hash_one(&bytes[start..ends[id]])
                });
        }
        Self {
            len: data.ends.len(),
            data: Arc::new(data),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }
    pub(super) fn truncate(&mut self, len: usize) {
        self.len = self.len.min(len);
    }
    pub(super) fn get(&self, id: usize) -> Option<&[u8]> {
        (id < self.len).then(|| self.data.key(id))
    }
    pub(super) fn find(&self, key: &[u8]) -> Option<u64> {
        self.data
            .find(key)
            .filter(|&i| i < self.len)
            .map(|i| i as u64)
    }
    pub(super) fn payload(&self) -> usize {
        self.len.checked_sub(1).map_or(0, |i| self.data.ends[i])
    }
    pub(super) fn retained(&self) -> u64 {
        let entries = self.data.ends.capacity() as u64;
        let buckets = super::append_vocab_hashtable_buckets(self.data.index.capacity());
        super::append_vocab_hashtable_bytes::<usize>(buckets)
            .unwrap_or(u64::MAX)
            .saturating_add(self.data.bytes.capacity() as u64)
            .saturating_add(entries.saturating_mul(size_of::<usize>() as u64))
            .saturating_add(128)
    }
}
