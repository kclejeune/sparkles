//! One blank-node dictionary per document. Keep the first labels in compact
//! arenas. Once a shard fills, put new labels in an anonymous file in the
//! unpublished generation. Neither table ever renumbers an existing label.

use super::KeySet;
use crate::error::{Error, Result};
use parking_lot::Mutex;
use std::collections::hash_map::RandomState;
use std::fs::File;
use std::hash::BuildHasher;
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const SHARDS: usize = 32;

/// Blank node labels shared by every parser of one document.
pub struct LabelScope {
    shards: Vec<Mutex<Shard>>,
    hash: RandomState,
    tmp: PathBuf,
    per_shard: usize,
}

#[derive(Default)]
struct Shard {
    labels: KeySet,
    used: usize,
    ids: Vec<u64>,
    spill: Option<Spill>,
}

fn allocate(next: &AtomicU64) -> Result<u64> {
    next.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        (n < crate::id::Id::LOCAL_BNODE_BIT).then(|| n + 1)
    })
    .map_err(|_| Error::invalid("bulk blank node id overflow"))
}

impl LabelScope {
    pub(super) fn new(tmp: &Path, bytes: usize) -> Self {
        Self {
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
            hash: RandomState::new(),
            tmp: tmp.into(),
            per_shard: bytes / SHARDS,
        }
    }

    pub(super) fn get(&self, label: &str, next: &AtomicU64) -> Result<u64> {
        let bytes = label.as_bytes();
        let hash = self.hash.hash_one(bytes);
        let mut shard = self.shards[hash as usize % SHARDS].lock();
        let local = KeySet::hash(bytes);
        if let Some(i) = shard.labels.find(local, bytes) {
            return Ok(shard.ids[i as usize]);
        }
        if shard.spill.is_none() {
            let (new, old) = shard.labels.growth(&shard.ids, bytes.len());
            if shard.used + new <= self.per_shard {
                shard.used = shard.used + new - old;
                let id = allocate(next)?;
                shard.labels.insert(local, bytes);
                shard.ids.push(id);
                return Ok(id);
            }
            shard.spill = Some(Spill::new(&self.tmp)?);
        }
        shard.spill.as_mut().unwrap().get(hash, bytes, next)
    }
}

// A sparse directory of u64 chain heads, then append-only records. An offset
// always points backwards. The hash only selects a chain, never an identity.
const HEADER: &[u8; 8] = b"SPKLBL\0\x01";
const BUCKETS: u64 = 1 << 16;
const START: u64 = 8 + 8 * BUCKETS;
struct Spill {
    file: File,
    end: u64,
}

impl Spill {
    fn new(tmp: &Path) -> Result<Self> {
        let mut file = tempfile::tempfile_in(tmp)?;
        file.write_all(HEADER)?;
        file.set_len(START)?;
        Ok(Self { file, end: START })
    }

    fn get(&mut self, hash: u64, label: &[u8], next: &AtomicU64) -> Result<u64> {
        let bad = || Error::Corrupt("blank node spill".into());
        let mut word = [0; 8];
        self.file.read_exact_at(&mut word, 0)?;
        if &word != HEADER {
            return Err(bad());
        }
        let slot = 8 + (hash / SHARDS as u64 % BUCKETS) * 8;
        self.file.read_exact_at(&mut word, slot)?;
        let head = u64::from_le_bytes(word);
        let mut at = head;
        let mut bound = self.end;
        while at != 0 {
            if at < START || at > bound.saturating_sub(24) {
                return Err(bad());
            }
            let mut record = [0; 24];
            self.file.read_exact_at(&mut record, at)?;
            let [prev, id, len] = std::array::from_fn(|i| {
                u64::from_le_bytes(record[8 * i..8 * i + 8].try_into().unwrap())
            });
            if len > bound - at - 24 {
                return Err(bad());
            }
            if len == label.len() as u64 && self.matches(at + 24, label)? {
                return Ok(id);
            }
            bound = at;
            at = prev;
        }
        let id = allocate(next)?;
        let record = [head, id, label.len() as u64].map(u64::to_le_bytes);
        self.file.write_all_at(record.as_flattened(), self.end)?;
        self.file.write_all_at(label, self.end + 24)?;
        self.file.write_all_at(&self.end.to_le_bytes(), slot)?;
        self.end += 24 + label.len() as u64;
        Ok(id)
    }

    fn matches(&self, mut offset: u64, label: &[u8]) -> Result<bool> {
        let mut buf = [0; 4096];
        for chunk in label.chunks(buf.len()) {
            self.file.read_exact_at(&mut buf[..chunk.len()], offset)?;
            if &buf[..chunk.len()] != chunk {
                return Ok(false);
            }
            offset += chunk.len() as u64;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_node_ids_stop_before_query_local_payloads() {
        let next = AtomicU64::new(crate::id::Id::LOCAL_BNODE_BIT - 1);
        assert_eq!(allocate(&next).unwrap(), crate::id::Id::LOCAL_BNODE_BIT - 1);
        assert!(allocate(&next).is_err());
    }

    #[test]
    fn spill_compares_full_labels_and_validates_chains() {
        let dir = tempfile::tempdir().unwrap();
        let mut spill = Spill::new(dir.path()).unwrap();
        let next = AtomicU64::new(42);
        let mut label = vec![b'a'; 5000];
        assert_eq!(spill.get(0, &label, &next).unwrap(), 42);
        label[4999] = b'b';
        assert_eq!(spill.get(0, &label, &next).unwrap(), 43);
        label[4999] = b'a';
        assert_eq!(spill.get(0, &label, &next).unwrap(), 42);
        spill
            .file
            .write_all_at(&START.to_le_bytes(), START)
            .unwrap();
        assert!(matches!(spill.get(0, b"c", &next), Err(Error::Corrupt(_))));
        spill.file.write_all_at(&[2], 7).unwrap();
        assert!(matches!(spill.get(1, b"a", &next), Err(Error::Corrupt(_))));
    }

    #[test]
    fn spilled_labels_stay_local_to_the_document() {
        let dir = tempfile::tempdir().unwrap();
        let next = AtomicU64::new(9);
        let a = LabelScope::new(dir.path(), 0);
        let b = LabelScope::new(dir.path(), 0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..50 {
                        assert_eq!(a.get("same", &next).unwrap(), 9);
                    }
                });
            }
        });
        assert_eq!(b.get("same", &next).unwrap(), 10);
        assert_eq!(next.load(Ordering::Relaxed), 11);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
