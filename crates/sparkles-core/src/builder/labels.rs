//! One blank-node dictionary per document. Keep the first labels in compact
//! arenas. Once a shard fills, put new labels in an anonymous file in the
//! unpublished generation. Neither table ever renumbers an existing label.

use super::positional::Positioned;
use super::{KeySet, ParseDisk};
use crate::error::{Error, Result};
use crate::id::Id;
use parking_lot::Mutex;
use std::collections::hash_map::RandomState;
use std::fs::File;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const SHARDS: usize = 32;

/// Blank node labels shared by every parser of one document.
pub struct LabelScope {
    shards: Vec<Mutex<Shard>>,
    pub(super) archive_ordinals: Option<u64>,
    /// The nodes that a source with stored nodes may name.
    pub(super) stored: Option<IssuedNodes>,
    hash: RandomState,
    tmp: PathBuf,
    per_shard: usize,
    disk: ParseDisk,
}

/// The blank nodes issued before a build: those before `first` in the build's own range,
/// and those of the other ranges with an ordinal below `ordinals`.
#[derive(Clone, Copy)]
pub(super) struct IssuedNodes {
    pub ordinals: u64,
    pub first: u64,
}

impl IssuedNodes {
    /// The payload of `id` when it is one of these nodes, by the rule of
    /// `WriteTxn::bnode_allocated`.
    fn check(self, id: Id) -> Result<u64> {
        crate::store::check_stored_kind(id)?;
        let id = id.payload();
        let ordinal = crate::branch::bnode_ordinal(id);
        // An in-memory store has no branch registry, so `ordinals` is 0 there and only
        // the comparison in the build's own range can tell its nodes.
        let issued = if ordinal == crate::branch::bnode_ordinal(self.first) {
            id < self.first
        } else {
            ordinal < self.ordinals
        };
        if !issued {
            return Err(crate::store::unallocated_lookup());
        }
        Ok(id)
    }
}

#[derive(Default)]
struct Shard {
    labels: KeySet,
    used: usize,
    ids: Vec<u64>,
    spill: Option<Spill>,
}

fn allocate(next: &AtomicU64) -> Result<u64> {
    next.try_update(
        Ordering::Relaxed,
        Ordering::Relaxed,
        crate::branch::advance_bnode,
    )
    .map_err(|_| Error::invalid("bulk blank node id overflow"))
}

impl LabelScope {
    pub(super) fn new(tmp: &Path, bytes: usize, disk: ParseDisk) -> Self {
        Self {
            archive_ordinals: None,
            stored: None,
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
            hash: RandomState::new(),
            tmp: tmp.into(),
            per_shard: bytes / SHARDS,
            disk,
        }
    }

    pub(super) fn get(&self, label: &str, next: &AtomicU64) -> Result<u64> {
        if let Some(ordinals) = self.archive_ordinals {
            let id = crate::store::parse_bnode_label(label)
                .ok_or_else(|| Error::invalid("invalid stored blank node in archive"))?
                .payload();
            let ordinal = crate::branch::bnode_ordinal(id);
            // A branch export can continue allocating in a nonzero range.
            // As in WriteTxn::bnode_allocated, other ranges can be inherited
            // from a fork or merge and need only have been issued.
            let frontier = next.load(Ordering::Relaxed);
            if ordinal >= ordinals
                || (ordinal == crate::branch::bnode_ordinal(frontier) && id >= frontier)
            {
                return Err(Error::invalid(
                    "blank node outside archive allocation range",
                ));
            }
            return Ok(id);
        }
        if let Some(issued) = self.stored
            && let Some(id) = crate::io::stored_id(label)
        {
            return issued.check(id);
        }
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
            shard.spill = Some(Spill::new(&self.tmp, &self.disk)?);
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
    // Field order closes the anonymous file before releasing its promise.
    file: Positioned<Arc<File>>,
    space: SpillSpace,
    end: u64,
}

struct SpillSpace {
    disk: ParseDisk,
    // Standalone encoders may have no generation estimate.
    standalone: Option<(PathBuf, crate::disk::Reservation)>,
    held: u64,
}

impl SpillSpace {
    fn reserve(&mut self, file: &File, end: u64) -> Result<()> {
        if end <= self.held {
            return Ok(());
        }
        // Amortize ledger locks and filesystem probes across small appends.
        // A tight volume need only admit this record, not the whole window.
        let mut target = if self.held == 0 {
            end
        } else {
            end.max(self.held.saturating_add(64 << 10))
        };
        let mut grow = |n| match &mut self.standalone {
            Some((dir, volume)) => volume.resize_spill(dir, file, n),
            None => self.disk.admit(n - self.held),
        };
        match grow(target) {
            Err(Error::StorageFull(_)) if target > end => {
                target = end;
                grow(target)?;
            }
            r => r?,
        }
        self.held = target;
        Ok(())
    }
}

impl Drop for SpillSpace {
    fn drop(&mut self) {
        self.disk.release(self.held);
    }
}

impl Spill {
    fn new(tmp: &Path, disk: &ParseDisk) -> Result<Self> {
        let file = Arc::new(tempfile::tempfile_in(tmp)?);
        let standalone = if let Some(state) = &disk.0 {
            state.lock().volume.track_spill(&file);
            None
        } else {
            Some((tmp.to_owned(), crate::disk::Reservation::new(tmp, 0, 0)?))
        };
        let mut spill = Self {
            file: Positioned::new(file),
            space: SpillSpace {
                disk: disk.clone(),
                standalone,
                held: 0,
            },
            end: START,
        };
        spill.space.reserve(spill.file.get_ref(), START)?;
        spill.file.write_all_at(HEADER, 0)?;
        spill.file.get_ref().set_len(START)?;
        Ok(spill)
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
        let end = self
            .end
            .checked_add(24)
            .and_then(|n| n.checked_add(label.len() as u64))
            .ok_or_else(|| Error::StorageFull("blank node spill size overflow".into()))?;
        self.space.reserve(self.file.get_ref(), end)?;
        let id = allocate(next)?;
        let record = [head, id, label.len() as u64].map(u64::to_le_bytes);
        self.file.write_all_at(record.as_flattened(), self.end)?;
        self.file.write_all_at(label, self.end + 24)?;
        self.file.write_all_at(&self.end.to_le_bytes(), slot)?;
        self.end = end;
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
    fn blank_node_ids_stop_before_other_ordinals_and_query_local_payloads() {
        for boundary in [
            crate::branch::bnode_range_start(2),
            crate::id::Id::LOCAL_BNODE_BIT,
        ] {
            let next = AtomicU64::new(boundary - 2);
            assert_eq!(allocate(&next).unwrap(), boundary - 2);
            assert!(allocate(&next).is_err());
            assert_eq!(next.load(Ordering::Relaxed), boundary - 1);
        }
    }

    #[test]
    fn spill_compares_full_labels_and_validates_chains() {
        let dir = tempfile::tempdir().unwrap();
        let mut spill = Spill::new(dir.path(), &ParseDisk::default()).unwrap();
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
    fn volume_blank_node_spills_compete_with_other_writers_and_release_on_scope_drop() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let capacity = 24 << 20;
        let _fake = crate::disk::fake::install(root, capacity);
        let reserved = |bytes| crate::disk::Reservation::new(root, 0, bytes);
        let builder = super::super::Builder::new(root, Default::default())
            .unwrap()
            .with_volume(reserved(512).unwrap().building(root));
        let scope = LabelScope::new(builder.tmp.path(), 0, builder.parse_disk.clone());
        let next = AtomicU64::new(0);
        let blocked = reserved(capacity - 512).unwrap();
        assert!(matches!(
            scope.get("first", &next),
            Err(Error::StorageFull(_))
        ));
        assert_eq!(next.load(Ordering::Relaxed), 0);
        drop(blocked);
        let sibling = reserved(4 << 20).unwrap();
        let mut labels = Vec::new();
        for i in 0..8192 {
            let label = format!("{i}-{}", "x".repeat(1024));
            match scope.get(&label, &next) {
                Ok(id) => labels.push((label, id)),
                Err(Error::StorageFull(_)) => break,
                Err(e) => panic!("{e}"),
            }
        }
        assert!((1000..8192).contains(&labels.len()));
        assert_eq!(next.load(Ordering::Relaxed), labels.len() as u64);
        // Duplicate lookups append nothing, even on a full volume.
        let (label, id) = &labels[0];
        assert_eq!(scope.get(label, &next).unwrap(), *id);
        assert!(reserved(1 << 20).is_err());
        drop(sibling);
        assert!(scope.get(&"y".repeat(2048), &next).is_ok());
        drop(scope);
        assert!(reserved(capacity - 512).is_ok());
        assert!(reserved(capacity - 511).is_err());
        drop(builder);
        assert!(reserved(capacity).is_ok());
    }

    #[test]
    fn spilled_labels_stay_local_to_the_document() {
        let dir = tempfile::tempdir().unwrap();
        let next = AtomicU64::new(9);
        let a = LabelScope::new(dir.path(), 0, ParseDisk::default());
        let b = LabelScope::new(dir.path(), 0, ParseDisk::default());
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
