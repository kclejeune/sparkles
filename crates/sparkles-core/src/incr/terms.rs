//! The id space of a circuit: the ids of the store's current generation, plus local ids
//! for terms the store does not hold, such as values computed by `BIND` or an aggregate
//! and the skolem blank nodes of a CONSTRUCT template.
//!
//! A term is always represented by the store's id when the snapshot of the latest pass
//! holds it, so equal terms have equal ids. When a later commit adds a term that the
//! circuit holds as a local id, [`Terms::absorbed`] reports the pair and the circuit
//! rewrites its state.

use crate::id::{self, Id, Tag};
use crate::sparql::viewsvc::PublishedBytes;
use crate::store::Snapshot;
use oxrdf::Term;
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Weak};

/// Both the mutable dictionary and its immutable versions share this backing.
#[derive(Debug)]
struct Key {
    bytes: Arc<[u8]>,
    publication: Mutex<KeyPublication>,
}

#[derive(Debug, Default)]
struct KeyPublication {
    // The lease follows the backing. The metric follows the frozen tables.
    memory: Option<sparkles_budget::MemoryLease>,
    metric: Weak<PublishedBytes>,
}

impl Drop for KeyPublication {
    fn drop(&mut self) {
        if let Some(memory) = self.memory.take() {
            super::runtime::RuntimeOperation::release_publication(memory);
        }
    }
}

const KEY_PUBLICATION_BYTES: u64 = (std::mem::size_of::<PublishedBytes>() + 16) as u64;

impl Key {
    fn storage_bytes(len: usize) -> u64 {
        (len + std::mem::size_of::<Self>() + 32) as u64
    }

    fn retained_bytes(&self) -> u64 {
        Self::storage_bytes(self.bytes.len())
    }

    fn freeze(
        self: &Arc<Self>,
        pool: Option<&Arc<AtomicU64>>,
        credit: &mut impl FnMut(u64) -> Option<sparkles_budget::MemoryLease>,
    ) -> (FrozenKey, u64) {
        let mut detached = 0;
        let published = pool.map(|pool| {
            let mut publication = self.publication.lock();
            let bytes = self.retained_bytes();
            if publication.memory.is_none() {
                publication.memory = credit(bytes);
            }
            if publication.memory.is_some() {
                detached = bytes;
            }
            if let Some(metric) = publication.metric.upgrade() {
                return metric;
            }
            let metric = Arc::new(PublishedBytes::new(
                pool,
                bytes + KEY_PUBLICATION_BYTES,
                credit(KEY_PUBLICATION_BYTES),
            ));
            publication.metric = Arc::downgrade(&metric);
            metric
        });
        (
            FrozenKey {
                key: self.clone(),
                published,
            },
            detached,
        )
    }
}

#[derive(Debug)]
struct FrozenKey {
    key: Arc<Key>,
    published: Option<Arc<PublishedBytes>>,
}

/// Conservative SIMD control-group width for `hashbrown::RawTable` (covers 16 B SSE2/NEON
/// and 32 B AVX2 groups).
const HASH_GROUP_WIDTH: usize = 32;

fn hashtable_buckets(cap: usize) -> usize {
    if cap == 0 {
        0
    } else {
        cap.saturating_mul(8).div_ceil(7).max(4).next_power_of_two()
    }
}

fn hashtable_bytes<T>(buckets: usize) -> Option<u64> {
    if buckets == 0 {
        return Some(0);
    }
    let size = u64::try_from(std::mem::size_of::<T>()).ok()?;
    let ctrl_align = u64::try_from(std::mem::align_of::<T>().max(HASH_GROUP_WIDTH)).ok()?;
    let buckets = u64::try_from(buckets).ok()?;
    let data_bytes = buckets.checked_mul(size)?;
    let mask = ctrl_align.checked_sub(1)?;
    let ctrl_offset = data_bytes.checked_add(mask)? & !mask;
    ctrl_offset
        .checked_add(buckets)?
        .checked_add(HASH_GROUP_WIDTH as u64)
}

#[derive(Clone, Debug, Default)]
pub struct Terms {
    // Drop the lookup table's aliases before releasing the keys' backing.
    index: FxHashMap<Arc<[u8]>, u64>,
    keys: Vec<Arc<Key>>,
    key_bytes: u64,
    detached_bytes: u64,
}

/// An immutable term table frozen with one view version so streaming cursors can decode
/// `Tag::Local` ids without touching the circuit's lock.
#[derive(Debug, Default)]
pub struct ViewTerms {
    keys: Arc<[FrozenKey]>,
    key_bytes: u64,
    published_key_bytes: u64,
    pub(crate) published: Option<PublishedBytes>,
}

impl ViewTerms {
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn key_bytes(&self, index: usize) -> Option<&[u8]> {
        self.keys.get(index).map(|k| k.key.bytes.as_ref())
    }

    /// The term of an id of this version's space.
    pub fn term(&self, snap: &Snapshot, i: Id) -> Option<Term> {
        match i.tag() {
            Tag::Local => self.key_bytes(i.payload() as usize).map(id::key_to_term),
            Tag::Undef => None,
            _ => snap.term(i),
        }
    }

    pub(crate) fn term_budgeted(
        &self,
        snap: &Snapshot,
        id: Id,
        lease: &mut super::budget::ScratchLease,
    ) -> crate::error::Result<Option<Term>> {
        term_budgeted(|i| self.key_bytes(i), snap, id, lease)
    }

    /// The bytes owned by the table, excluding the shared key backings.
    pub(crate) fn table_bytes(&self) -> u64 {
        (std::mem::size_of::<Self>() + self.keys.len() * std::mem::size_of::<FrozenKey>() + 16)
            as u64
    }

    pub(crate) fn key_storage_bytes(&self) -> u64 {
        self.key_bytes
    }

    pub(crate) fn published_bytes(&self) -> u64 {
        self.published.as_ref().map_or(0, PublishedBytes::bytes) + self.published_key_bytes
    }

    /// The bytes an unshared term table keeps allocated on the heap.
    pub fn retained_bytes(&self) -> u64 {
        self.table_bytes()
            + self.key_bytes
            + self.published_key_bytes.saturating_sub(self.key_bytes)
    }
}

/// The heap estimate for decoding a vocabulary key into an owned term.
pub(super) fn decoded_key_heap_bytes(key: &[u8]) -> u64 {
    match key.first() {
        Some(b'(') => {
            let mut pos = 1;
            let mut bytes =
                (std::mem::size_of::<oxrdf::Triple>() + 3 * std::mem::size_of::<Term>()) as u64;
            for _ in 0..3 {
                let len = crate::vocab::read_varint(key, &mut pos) as usize;
                bytes = bytes.saturating_add(decoded_key_heap_bytes(&key[pos..pos + len]));
                pos += len;
            }
            bytes
        }
        Some(b'_') => 32,
        // The row's slots are already admitted. Encoded scalar keys cover
        // the value, language and datatype strings that decoding owns.
        _ => key.len() as u64,
    }
}

pub(super) fn term_budgeted<'a>(
    local_key: impl FnOnce(usize) -> Option<&'a [u8]>,
    snap: &Snapshot,
    i: Id,
    lease: &mut super::budget::ScratchLease,
) -> crate::error::Result<Option<Term>> {
    if matches!(i.tag(), Tag::Undef | Tag::Special) {
        return Ok(None);
    }
    let mut scratch = lease.sibling();
    let decode = |key: &[u8]| {
        lease.try_reserve(decoded_key_heap_bytes(key))?;
        Ok::<_, crate::error::Error>(id::key_to_term(key))
    };
    match i.tag() {
        Tag::Local => local_key(i.payload() as usize).map(decode).transpose(),
        Tag::Delta => snap
            .generation
            .dvocab
            .with(|v| v.get(i.payload()).map(decode).transpose()),
        Tag::Vocab => snap
            .generation
            .vocab
            .get_with_checked(i.payload(), |bytes| scratch.try_set(bytes as u64), decode)?
            .transpose(),
        _ => {
            lease.try_reserve(id::inline_decode_peak_bytes(i.tag()) as u64)?;
            Ok(snap.term(i))
        }
    }
}

impl Terms {
    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    pub fn key_bytes(&self, index: usize) -> Option<&[u8]> {
        self.keys.get(index).map(|k| k.bytes.as_ref())
    }

    pub(crate) fn find_local_key(&self, key: &[u8]) -> Option<u64> {
        self.index.get(key).copied()
    }

    /// Conservative physical heap bytes currently held by `keys` and `index` container
    /// buffers (`Vec<Arc<Key>>` capacity plus `FxHashMap<Arc<[u8]>, u64>` hash table).
    pub fn table_bytes(&self) -> u64 {
        let keys_bytes =
            (self.keys.capacity() as u64).saturating_mul(std::mem::size_of::<Arc<Key>>() as u64);
        let map_bytes =
            hashtable_bytes::<(Arc<[u8]>, u64)>(hashtable_buckets(self.index.capacity()))
                .unwrap_or(u64::MAX);
        keys_bytes.saturating_add(map_bytes)
    }

    /// Peak physical heap bytes held by `keys` and `index` during an insertion of one new
    /// key, including simultaneous old and new buffers whenever either container grows.
    fn growth_peak_table_bytes(&self) -> Option<(u64, u64)> {
        let ptr_size = u64::try_from(std::mem::size_of::<Arc<Key>>()).ok()?;
        let cur_keys_cap = self.keys.capacity();
        let keys_peak = if self.keys.len() >= cur_keys_cap {
            let next_cap = if cur_keys_cap == 0 {
                4
            } else {
                cur_keys_cap.checked_mul(2)?
            };
            u64::try_from(cur_keys_cap.checked_add(next_cap)?)
                .ok()?
                .checked_mul(ptr_size)?
        } else {
            u64::try_from(cur_keys_cap).ok()?.checked_mul(ptr_size)?
        };
        let cur_map_buckets = hashtable_buckets(self.index.capacity());
        let cur_map_bytes = hashtable_bytes::<(Arc<[u8]>, u64)>(cur_map_buckets)?;
        let map_peak = if self.index.len() >= self.index.capacity() {
            let next_buckets = if cur_map_buckets == 0 {
                8
            } else {
                cur_map_buckets.checked_mul(2)?
            };
            let next_map_bytes = hashtable_bytes::<(Arc<[u8]>, u64)>(next_buckets)?;
            cur_map_bytes.checked_add(next_map_bytes)?
        } else {
            cur_map_bytes
        };
        Some((keys_peak, map_peak))
    }

    pub(crate) fn insert_peak_bytes(&self, key_len: usize) -> Option<u64> {
        let (keys_peak, map_peak) = self.growth_peak_table_bytes()?;
        self.key_bytes
            .checked_add(Key::storage_bytes(key_len))?
            .checked_add(keys_peak)?
            .checked_add(map_peak)
    }

    pub(crate) fn push_local_key(&mut self, key: &[u8]) -> Id {
        self.local(key)
    }

    #[cfg(test)]
    pub(crate) fn backing_ptrs(&self) -> (usize, Option<usize>) {
        (
            self.keys.as_ptr() as usize,
            self.keys.first().map(|k| Arc::as_ptr(k) as usize),
        )
    }

    pub fn bytes(&self) -> u64 {
        self.key_bytes.saturating_add(self.table_bytes())
    }

    /// Projected bytes of freezing this term table into a [`ViewTerms`], excluding the
    /// shared local key backings already counted in [`Self::bytes`]. Matches
    /// `ViewTerms::retained_bytes() - ViewTerms::key_storage_bytes()` (or
    /// `ViewTerms::published_bytes() - ViewTerms::key_storage_bytes()` when `has_pool`).
    pub(crate) fn projected_frozen_bytes(&self, has_pool: bool) -> crate::error::Result<u64> {
        let keys = u64::try_from(self.keys.len())
            .map_err(|_| super::budget::budget_error(sparkles_budget::ParentRefused::Overflow))?;
        let table = (std::mem::size_of::<ViewTerms>() as u64)
            .checked_add(
                keys.checked_mul(std::mem::size_of::<FrozenKey>() as u64)
                    .ok_or_else(|| {
                        super::budget::budget_error(sparkles_budget::ParentRefused::Overflow)
                    })?,
            )
            .and_then(|n| n.checked_add(16))
            .ok_or_else(|| super::budget::budget_error(sparkles_budget::ParentRefused::Overflow))?;
        if !has_pool {
            return Ok(table);
        }
        table
            .checked_add(16)
            .and_then(|n| n.checked_add(keys.checked_mul(KEY_PUBLICATION_BYTES)?))
            .ok_or_else(|| super::budget::budget_error(sparkles_budget::ParentRefused::Overflow))
    }

    pub(crate) fn detached_bytes(&self) -> u64 {
        self.detached_bytes
    }

    /// Freeze the current local term table into an immutable snapshot.
    pub fn snapshot(&self) -> ViewTerms {
        self.frozen(None, &mut |_| None).0
    }

    fn frozen(
        &self,
        pool: Option<&Arc<AtomicU64>>,
        credit: &mut impl FnMut(u64) -> Option<sparkles_budget::MemoryLease>,
    ) -> (ViewTerms, u64) {
        if self.keys.is_empty() {
            return (ViewTerms::default(), 0);
        }
        let mut key_bytes = 0;
        let mut published_key_bytes = 0;
        let mut detached_bytes = 0;
        let keys = self
            .keys
            .iter()
            .map(|key| {
                let (key, detached) = key.freeze(pool, credit);
                key_bytes += key.key.retained_bytes();
                published_key_bytes += key.published.as_deref().map_or(0, PublishedBytes::bytes);
                detached_bytes += detached;
                key
            })
            .collect();
        (
            ViewTerms {
                keys,
                key_bytes,
                published_key_bytes,
                published: None,
            },
            detached_bytes,
        )
    }

    pub(crate) fn snapshot_in(
        &mut self,
        pool: Option<&Arc<AtomicU64>>,
        mut credit: impl FnMut(u64) -> Option<sparkles_budget::MemoryLease>,
    ) -> ViewTerms {
        let (table, detached) = self.frozen(pool, &mut credit);
        if pool.is_some() {
            self.detached_bytes = detached;
        }
        table
    }

    /// The id of the term with vocabulary key `key`.
    pub fn intern_key(&mut self, snap: &Snapshot, key: &[u8]) -> Id {
        let t = id::key_to_term(key);
        self.intern(snap, &t)
    }

    /// Like [`intern_key`](Self::intern_key), pre-admitting any newly inserted local key
    /// via `reserve` before allocating and inserting it.
    pub(crate) fn intern_key_budgeted(
        &mut self,
        snap: &Snapshot,
        key: &[u8],
        mut reserve: impl FnMut(u64) -> crate::error::Result<()>,
    ) -> crate::error::Result<Id> {
        let t = id::key_to_term(key);
        if let Term::BlankNode(b) = &t
            && let Some(id) = crate::store::parse_bnode_label(b.as_str())
        {
            return Ok(id);
        }
        if let Some(i) = id::inline_id(&t) {
            return Ok(i);
        }
        let encoded = id::term_key(&t);
        if !matches!(t, Term::BlankNode(_))
            && let Some(i) = snap.lookup_key(&encoded)
        {
            return Ok(i);
        }
        if let Some(&n) = self.index.get(encoded.as_slice()) {
            return Ok(Id::local(n));
        }
        let before = self.bytes();
        let peak = self
            .insert_peak_bytes(encoded.len())
            .ok_or_else(|| super::budget::budget_error(sparkles_budget::ParentRefused::Overflow))?;
        reserve(peak.saturating_sub(before))?;
        Ok(self.local(&encoded))
    }

    /// The id of `t`: the store's when `snap` holds it, else a local one.
    pub fn intern(&mut self, snap: &Snapshot, t: &Term) -> Id {
        if let Term::BlankNode(b) = t
            && let Some(id) = crate::store::parse_bnode_label(b.as_str())
        {
            return id;
        }
        if let Some(i) = id::inline_id(t) {
            return i;
        }
        let key = id::term_key(t);
        if !matches!(t, Term::BlankNode(_))
            && let Some(i) = snap.lookup_key(&key)
        {
            return i;
        }
        self.local(&key)
    }

    /// Like [`intern`](Self::intern), admitting canonical-literal formatting scratch,
    /// temporary key-encoding buffers, table-growth peaks, and actual settled local-key
    /// and container capacities BEFORE allocating them.
    ///
    /// `temp_charge(true, n)` / `temp_charge(false, n)` admit and release transient
    /// scratch; `retained_charge(true, n)` / `retained_charge(false, n)` admit peak
    /// growth and release only the replaced old table allocation so retained credit tracks
    /// the actual settled capacities reported by [`Self::bytes`].
    pub fn intern_budgeted<E>(
        &mut self,
        snap: &Snapshot,
        t: &Term,
        mut temp_charge: impl FnMut(bool, usize) -> std::result::Result<(), E>,
        mut retained_charge: impl FnMut(bool, usize) -> std::result::Result<(), E>,
        overflow: impl FnOnce() -> E,
    ) -> std::result::Result<Id, E> {
        if let Term::BlankNode(b) = t
            && let Some(id) = crate::store::parse_bnode_label(b.as_str())
        {
            return Ok(id);
        }
        let inline_scratch = id::inline_id_scratch_bytes(t);
        if inline_scratch > 0 {
            temp_charge(true, inline_scratch)?;
        }
        let inlined = id::inline_id(t);
        if inline_scratch > 0 {
            let _ = temp_charge(false, inline_scratch);
        }
        if let Some(i) = inlined {
            return Ok(i);
        }
        let Some(len) = id::term_key_len(t.as_ref()) else {
            return Err(overflow());
        };
        temp_charge(true, len)?;
        let mut key = Vec::with_capacity(len);
        let key_cap = key.capacity();
        if key_cap > len
            && let Err(e) = temp_charge(true, key_cap - len)
        {
            drop(key);
            let _ = temp_charge(false, len);
            return Err(e);
        }
        id::write_term_ref_key(t.as_ref(), &mut key);
        debug_assert_eq!(key.len(), len);
        if !matches!(t, Term::BlankNode(_))
            && let Some(i) = snap.lookup_key(&key)
        {
            drop(key);
            let _ = temp_charge(false, key_cap);
            return Ok(i);
        }
        if let Some(&n) = self.index.get(key.as_slice()) {
            drop(key);
            let _ = temp_charge(false, key_cap);
            return Ok(Id::local(n));
        }
        let before_bytes = self.bytes();
        let Some(peak_bytes) = self.insert_peak_bytes(key.len()) else {
            drop(key);
            let _ = temp_charge(false, key_cap);
            return Err(overflow());
        };
        let Ok(peak_delta) = usize::try_from(peak_bytes.saturating_sub(before_bytes)) else {
            drop(key);
            let _ = temp_charge(false, key_cap);
            return Err(overflow());
        };
        if peak_delta > 0
            && let Err(e) = retained_charge(true, peak_delta)
        {
            drop(key);
            let _ = temp_charge(false, key_cap);
            return Err(e);
        }
        let id = self.local(&key);
        let after_bytes = self.bytes();
        let settled_delta =
            usize::try_from(after_bytes.saturating_sub(before_bytes)).unwrap_or(usize::MAX);
        debug_assert!(
            settled_delta <= peak_delta,
            "insert_peak_bytes must cover settled local vocabulary capacities (settled={settled_delta}, peak={peak_delta})"
        );
        if peak_delta > settled_delta {
            let _ = retained_charge(false, peak_delta - settled_delta);
        } else if settled_delta > peak_delta
            && let Err(e) = retained_charge(true, settled_delta - peak_delta)
        {
            drop(key);
            let _ = temp_charge(false, key_cap);
            return Err(e);
        }
        drop(key);
        let _ = temp_charge(false, key_cap);
        Ok(id)
    }

    fn local(&mut self, key: &[u8]) -> Id {
        if let Some(&n) = self.index.get(key) {
            return Id::local(n);
        }
        let n = self.keys.len() as u64;
        let bytes: Arc<[u8]> = Arc::from(key);
        self.keys.push(Arc::new(Key {
            bytes: bytes.clone(),
            publication: Mutex::new(KeyPublication::default()),
        }));
        self.index.insert(bytes, n);
        self.key_bytes = self.key_bytes.saturating_add(Key::storage_bytes(key.len()));
        Id::local(n)
    }

    /// The term of an id of this space.
    pub fn term(&self, snap: &Snapshot, i: Id) -> Option<Term> {
        match i.tag() {
            Tag::Local => self
                .keys
                .get(i.payload() as usize)
                .map(|k| id::key_to_term(&k.bytes)),
            Tag::Undef => None,
            _ => snap.term(i),
        }
    }

    /// Decode an owned term only after admitting storage for its decoded representation.
    pub(crate) fn term_budgeted(
        &self,
        snap: &Snapshot,
        id: Id,
        lease: &mut super::budget::ScratchLease,
    ) -> crate::error::Result<Option<Term>> {
        term_budgeted(|i| self.key_bytes(i), snap, id, lease)
    }

    pub(crate) fn key_budgeted(
        &self,
        snap: &Snapshot,
        id: Id,
        lease: &mut super::budget::ScratchLease,
    ) -> crate::error::Result<Option<Vec<u8>>> {
        let mut scratch = lease.sibling();
        let copy = |key: &[u8]| {
            lease.try_reserve(key.len() as u64)?;
            Ok::<_, crate::error::Error>(key.to_vec())
        };
        match id.tag() {
            Tag::Local => self.key_bytes(id.payload() as usize).map(copy).transpose(),
            Tag::Delta => snap
                .generation
                .dvocab
                .with(|v| v.get(id.payload()).map(copy).transpose()),
            Tag::Vocab => snap
                .generation
                .vocab
                .get_with_checked(id.payload(), |bytes| scratch.try_set(bytes as u64), copy)?
                .transpose(),
            _ => Ok(self.key(snap, id)),
        }
    }

    /// The vocabulary key of an id, which means the same term in every generation.
    pub fn key(&self, snap: &Snapshot, i: Id) -> Option<Vec<u8>> {
        match i.tag() {
            Tag::Local => self
                .keys
                .get(i.payload() as usize)
                .map(|k| k.bytes.to_vec()),
            Tag::Vocab | Tag::Delta => snap.key(i).map(|k| k.into_owned()),
            Tag::Undef => None,
            _ => snap.term(i).map(|t| id::term_key(&t)),
        }
    }

    /// The local ids whose terms `snap`'s delta vocabulary added since it held
    /// `from_len` terms, with the store's ids they become. They leave this space.
    pub fn absorbed(&mut self, snap: &Snapshot, from_len: u64) -> Vec<(Id, Id)> {
        let mut out = Vec::new();
        if self.index.is_empty() {
            return out;
        }
        for i in from_len..snap.dvocab_len {
            if let Some(k) = snap.generation.dvocab.get(i)
                && let Some(n) = self.index.remove(k.as_slice())
            {
                out.push((Id::local(n), Id::delta(i)));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, StoreOptions};
    use oxrdf::{Literal, NamedNode};

    #[test]
    fn r5_p1_intern_budgeted_tracks_settled_table_capacities_and_inline_scratch() {
        let store = Store::in_memory(StoreOptions::default());
        let snap = store.snapshot();
        let mut terms = Terms::default();

        let mut temp_live = 0usize;
        let mut temp_peak = 0usize;
        let mut retained_live = 0usize;
        let mut retained_peak = 0usize;

        // 1. Insert 250 distinct local keys (crossing 225 keys where `keys.capacity() == 256`
        //    and `index.capacity() == 448`), verifying retained credit matches actual settled
        //    table capacities after every insert and covers the physical 14,864-byte buffers.
        for i in 0..250usize {
            let term = Term::NamedNode(NamedNode::new_unchecked(format!("http://ex.org/k{i}")));
            let id = terms
                .intern_budgeted(
                    &snap,
                    &term,
                    |admit, n| -> Result<(), &'static str> {
                        if admit {
                            temp_live += n;
                            temp_peak = temp_peak.max(temp_live);
                        } else {
                            temp_live -= n;
                        }
                        Ok(())
                    },
                    |admit, n| -> Result<(), &'static str> {
                        if admit {
                            retained_live += n;
                            retained_peak = retained_peak.max(retained_live);
                        } else {
                            retained_live -= n;
                        }
                        Ok(())
                    },
                    || "overflow",
                )
                .expect("unbounded local insert succeeds");
            assert_eq!(id.tag(), Tag::Local);
            assert_eq!(temp_live, 0, "temp scratch must return to zero at key {i}");
            assert_eq!(
                retained_live as u64,
                terms.bytes(),
                "retained credit must equal settled Terms::bytes() at key {i}"
            );
            if i + 1 == 225 {
                let vec_buf = terms.keys.capacity() * std::mem::size_of::<Arc<Key>>();
                let map_buckets = hashtable_buckets(terms.index.capacity());
                let map_min_buf =
                    map_buckets * std::mem::size_of::<(Arc<[u8]>, u64)>() + map_buckets + 16;
                assert!(
                    terms.table_bytes() as usize >= vec_buf + map_min_buf,
                    "settled table_bytes ({}) must cover physical vec ({vec_buf}) + map ({map_min_buf}) buffers at 225 keys",
                    terms.table_bytes()
                );
                assert!(
                    terms.table_bytes() >= 14_864,
                    "settled table_bytes at 225 keys must cover >= 14,864 physical bytes, got {}",
                    terms.table_bytes()
                );
            }
        }
        assert!(
            retained_peak > retained_live,
            "growth peak ({retained_peak}) must have admitted overlapping old+new table buffers above settled ({retained_live})"
        );

        // 2. Refusal right before a resize leaves the table and retained credit untouched.
        while terms.index.len() < terms.index.capacity() {
            let idx = terms.len();
            let term =
                Term::NamedNode(NamedNode::new_unchecked(format!("http://ex.org/fill{idx}")));
            terms
                .intern_budgeted(
                    &snap,
                    &term,
                    |admit, n| -> Result<(), &'static str> {
                        if admit {
                            temp_live += n;
                        } else {
                            temp_live -= n;
                        }
                        Ok(())
                    },
                    |admit, n| -> Result<(), &'static str> {
                        if admit {
                            retained_live += n;
                        } else {
                            retained_live -= n;
                        }
                        Ok(())
                    },
                    || "overflow",
                )
                .unwrap();
        }
        assert_eq!(terms.index.len(), terms.index.capacity());
        let len_before = terms.len();
        let bytes_before = terms.bytes();
        let cap_before = terms.index.capacity();
        let trigger = Term::NamedNode(NamedNode::new_unchecked("http://ex.org/trigger_resize"));
        let refused_cap = retained_live + 512;
        let res = terms.intern_budgeted(
            &snap,
            &trigger,
            |admit, n| -> Result<(), &'static str> {
                if admit {
                    temp_live += n;
                } else {
                    temp_live -= n;
                }
                Ok(())
            },
            |admit, n| -> Result<(), &'static str> {
                if admit {
                    if retained_live + n > refused_cap {
                        return Err("memory");
                    }
                    retained_live += n;
                } else {
                    retained_live -= n;
                }
                Ok(())
            },
            || "overflow",
        );
        assert_eq!(res, Err("memory"));
        assert_eq!(temp_live, 0);
        assert_eq!(terms.len(), len_before);
        assert_eq!(terms.bytes(), bytes_before);
        assert_eq!(terms.index.capacity(), cap_before);
        assert_eq!(retained_live as u64, bytes_before);

        // 3. Canonical-literal formatting scratch is admitted BEFORE calling `id::inline_id`.
        let subnormal = oxsdatatypes::Double::from(f64::from_bits(0x10));
        let subnormal_lit = Term::Literal(Literal::new_typed_literal(
            subnormal.to_string(),
            oxrdf::vocab::xsd::DOUBLE,
        ));
        let mut tight_temp_live = 0usize;
        let refused_inline = terms.intern_budgeted(
            &snap,
            &subnormal_lit,
            |admit, n| -> Result<(), &'static str> {
                if admit {
                    if tight_temp_live + n > 512 {
                        return Err("inline_scratch");
                    }
                    tight_temp_live += n;
                } else {
                    tight_temp_live -= n;
                }
                Ok(())
            },
            |_, _| Ok(()),
            || "overflow",
        );
        assert_eq!(refused_inline, Err("inline_scratch"));
        assert_eq!(tight_temp_live, 0);

        let mut enough_temp_live = 0usize;
        let mut enough_temp_peak = 0usize;
        let inlined_id = terms
            .intern_budgeted(
                &snap,
                &subnormal_lit,
                |admit, n| -> Result<(), &'static str> {
                    if admit {
                        if enough_temp_live + n > id::INLINE_DOUBLE_DECODE_PEAK_BYTES {
                            return Err("inline_scratch");
                        }
                        enough_temp_live += n;
                        enough_temp_peak = enough_temp_peak.max(enough_temp_live);
                    } else {
                        enough_temp_live -= n;
                    }
                    Ok(())
                },
                |_, _| Err("must_not_retain_inline"),
                || "overflow",
            )
            .expect("inline double fits when 1024-byte formatting scratch is available");
        assert_eq!(inlined_id.tag(), Tag::Double);
        assert_eq!(enough_temp_live, 0);
        assert_eq!(enough_temp_peak, id::INLINE_DOUBLE_DECODE_PEAK_BYTES);
    }
}
