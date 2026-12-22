//! Dense, fixed-width operator rows. Index entries refer directly to the
//! columns. Moving the last row into a hole repairs both indexes and the
//! two neighbouring links, even if both rows belonged to the same bucket.

use hashbrown::HashTable;
use rustc_hash::{FxBuildHasher, FxHasher};
use sparkles_budget::sizes::{table_bytes_for, table_capacity, table_grown, vec_grown};
use sparkles_core::id::Id;
use std::hash::{BuildHasher, Hash, Hasher};
use std::mem::size_of;

const END: usize = usize::MAX;

#[derive(Debug, Default)]
pub struct RowSlab<V> {
    pub(super) width: usize,
    cols: Vec<Id>,
    values: Vec<V>,
    rows: HashTable<usize>,
    pub(super) key: Option<Vec<usize>>,
    heads: HashTable<usize>,
    links: Vec<[usize; 2]>,
}

// A shared arrangement computes its growth before detaching. Preserve
// the spare capacity that this estimate uses on the very first write.
impl<V: Clone> Clone for RowSlab<V> {
    fn clone(&self) -> Self {
        fn copy<T: Clone>(v: &Vec<T>) -> Vec<T> {
            let mut out = Vec::with_capacity(v.capacity());
            out.extend_from_slice(v);
            out
        }
        Self {
            width: self.width,
            cols: copy(&self.cols),
            values: copy(&self.values),
            rows: self.rows.clone(),
            key: self.key.clone(),
            heads: self.heads.clone(),
            links: copy(&self.links),
        }
    }
}

fn key_hash(values: impl Iterator<Item = Id>) -> u64 {
    let mut h = FxHasher::default();
    for v in values {
        v.hash(&mut h);
    }
    h.finish()
}

fn row(cols: &[Id], width: usize, i: usize) -> &[Id] {
    &cols[i * width..][..width]
}

fn growth<T>(v: &Vec<T>, add: usize) -> usize {
    if v.capacity() - v.len() >= add {
        0
    } else {
        vec_grown(v.capacity(), v.len(), add, size_of::<T>()) * size_of::<T>()
    }
}

fn table_growth(t: &HashTable<usize>) -> usize {
    if t.len() < t.capacity() {
        return 0;
    }
    replacement_bytes::<usize>(t.capacity(), t.allocation_size())
}

/// The old table remains charged until rehashing finishes. Project the
/// complete new allocation from the physical size of the old one.
pub(super) fn replacement_bytes<T>(capacity: usize, allocation: usize) -> usize {
    // Tombstones can reduce capacity below the physical bucket count.
    // Round back up to the nominal load limit even when reported
    // capacity and physical capacity map to the same allocation.
    let mut cap = table_capacity(capacity);
    while table_bytes_for::<T>(cap) < allocation {
        cap = table_grown(cap, cap, 1);
    }
    table_bytes_for::<T>(table_grown(cap, cap, 1))
}

impl<V: Copy + Default> RowSlab<V> {
    pub fn new(width: usize, key: Option<Vec<usize>>) -> Self {
        Self {
            width,
            key,
            ..Default::default()
        }
    }
    pub fn clear(&mut self) {
        *self = Self::new(self.width, self.key.take());
    }
    pub fn len(&self) -> usize {
        self.values.len()
    }
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
    fn find(&self, r: &[Id]) -> Option<usize> {
        self.rows
            .find(FxBuildHasher.hash_one(r), |&i| {
                row(&self.cols, self.width, i) == r
            })
            .copied()
    }
    pub fn get(&self, r: &[Id]) -> Option<V> {
        self.find(r).map(|i| self.values[i])
    }
    pub fn iter(&self) -> impl Iterator<Item = (&[Id], V)> {
        self.values
            .iter()
            .enumerate()
            .map(|(i, &v)| (row(&self.cols, self.width, i), v))
    }
    pub fn bucket(&self, k: &[Id]) -> impl Iterator<Item = (&[Id], V)> + '_ {
        let key = self.key.as_ref().expect("keyed slab");
        let mut next = self
            .heads
            .find(key_hash(k.iter().copied()), |&i| {
                let r = row(&self.cols, self.width, i);
                key.iter().map(|&c| r[c]).eq(k.iter().copied())
            })
            .copied()
            .unwrap_or(END);
        std::iter::from_fn(move || {
            if next == END {
                return None;
            }
            let i = next;
            next = self.links[i][1];
            Some((row(&self.cols, self.width, i), self.values[i]))
        })
    }
    pub fn bytes(&self) -> u64 {
        (self.cols.capacity() * size_of::<Id>()
            + self.values.capacity() * size_of::<V>()
            + self.links.capacity() * size_of::<[usize; 2]>()
            + self.rows.allocation_size()
            + self.heads.allocation_size()) as u64
    }
    /// Peak additional storage, including the old buffers during growth.
    pub fn growth(&self) -> u64 {
        let mut n =
            growth(&self.cols, self.width) + growth(&self.values, 1) + table_growth(&self.rows);
        if self.key.is_some() {
            n += growth(&self.links, 1) + table_growth(&self.heads);
        }
        n as u64
    }
    /// Only an insertion can need additional space. When spare capacity
    /// already covers it, avoid probing the row index a second time.
    pub(super) fn growth_for(&self, row: &[Id], present: bool) -> u64 {
        if !present {
            return 0;
        }
        let growth = self.growth();
        if growth != 0 && self.find(row).is_some() {
            0
        } else {
            growth
        }
    }

    pub fn set(&mut self, r: &[Id], value: Option<V>) {
        assert_eq!(r.len(), self.width);
        match (self.find(r), value) {
            (Some(i), Some(v)) => self.values[i] = v,
            (Some(i), None) => self.remove(i),
            (None, None) => {}
            (None, Some(v)) => {
                let i = self.len();
                self.cols.extend_from_slice(r);
                self.values.push(v);
                let at = |i| row(&self.cols, self.width, i);
                self.rows.insert_unique(FxBuildHasher.hash_one(r), i, |&j| {
                    FxBuildHasher.hash_one(at(j))
                });
                if let Some(key) = &self.key {
                    let hash = |i| key_hash(key.iter().map(|&c| at(i)[c]));
                    let h = hash(i);
                    let next = if let Some(head) = self
                        .heads
                        .find_mut(h, |&j| key.iter().all(|&c| at(j)[c] == r[c]))
                    {
                        self.links[*head][0] = i;
                        std::mem::replace(head, i)
                    } else {
                        self.heads.insert_unique(h, i, |&j| hash(j));
                        END
                    };
                    self.links.push([END, next]);
                }
            }
        }
    }
    fn remove(&mut self, i: usize) {
        if self.len() == 1 {
            self.clear();
            return;
        }
        let last = self.len() - 1;
        let at = |i| row(&self.cols, self.width, i);
        self.rows
            .find_entry(FxBuildHasher.hash_one(at(i)), |&j| j == i)
            .unwrap()
            .remove();
        if let Some(key) = &self.key {
            let hash = |i| key_hash(key.iter().map(|&c| at(i)[c]));
            let [prev, next] = self.links[i];
            if prev != END {
                self.links[prev][1] = next;
            } else if next == END {
                self.heads
                    .find_entry(hash(i), |&j| j == i)
                    .unwrap()
                    .remove();
            } else {
                *self.heads.find_mut(hash(i), |&j| j == i).unwrap() = next;
            }
            if next != END {
                self.links[next][0] = prev;
            }
            if i != last {
                let [prev, next] = self.links[last];
                if prev == END {
                    *self.heads.find_mut(hash(last), |&j| j == last).unwrap() = i;
                } else {
                    self.links[prev][1] = i;
                }
                if next != END {
                    self.links[next][0] = i;
                }
            }
            self.links.swap_remove(i);
        }
        if i != last {
            *self
                .rows
                .find_mut(FxBuildHasher.hash_one(at(last)), |&j| j == last)
                .unwrap() = i;
            self.cols.copy_within(last * self.width.., i * self.width);
        }
        self.cols.truncate(last * self.width);
        self.values.swap_remove(i);
    }
}

#[cfg(test)]
#[test]
fn slab_moves_repair_both_indexes() {
    let mut slab = RowSlab::new(2, Some(vec![1]));
    for n in 0..300 {
        let before = slab.bytes() + slab.growth();
        slab.set(&[Id(n), Id(n % 5)], Some(n));
        assert!(slab.bytes() <= before);
    }
    for i in 0..300 {
        let n = (i * 37) % 300;
        slab.set(&[Id(n), Id(n % 5)], None);
        assert_eq!(slab.get(&[Id(n), Id(n % 5)]), None);
        let mut count = 0;
        for k in 0..5 {
            for (r, v) in slab.bucket(&[Id(k)]) {
                assert_eq!(r, &[Id(v), Id(k)]);
                assert_eq!(slab.get(r), Some(v));
                count += 1;
            }
        }
        assert_eq!(count, slab.len());
    }
    assert_eq!(slab.bytes(), 0);
    let mut empty = RowSlab::new(0, Some(vec![]));
    empty.set(&[], Some(-1));
    assert_eq!(empty.bucket(&[]).next(), Some((&[][..], -1)));
    empty.set(&[], None);
    assert!(empty.is_empty());
}

#[test]
fn tombstones_admit_the_full_replacement_table() {
    for heads in [false, true] {
        let mut slab = RowSlab::new(1, Some(vec![0]));
        let hash = |id| {
            if heads {
                key_hash([id].into_iter())
            } else {
                FxBuildHasher.hash_one(&[id][..])
            }
        };
        // Force one long cluster, then erase from its middle so the
        // deleted slot cannot become EMPTY.
        let ids: Vec<_> = (0..)
            .map(Id)
            .filter(|&id| hash(id) & 31 == 0)
            .take(28)
            .collect();
        for &id in &ids {
            slab.set(&[id], Some(1));
        }
        slab.set(&[ids[12]], None);
        let index = if heads { &slab.heads } else { &slab.rows };
        assert_eq!(index.capacity(), 27);
        let admitted = table_growth(index);
        // The colliding keys fill successive groups using triangular
        // probing. Start at the first unused bucket of the last group
        // to avoid recycling the tombstone (20 on NEON, 28 on SSE2).
        let width = sparkles_budget::sizes::table_control_group_width();
        let groups = ids.len() / width;
        let empty = (groups * (groups + 1) / 2 * width + ids.len() % width) & 31;
        let replacement = (0..)
            .map(Id)
            .find(|&id| hash(id) & 31 == empty as u64)
            .unwrap();
        slab.set(&[replacement], Some(1));
        let index = if heads { &slab.heads } else { &slab.rows };
        assert_eq!(index.capacity(), 56);
        assert!(admitted >= index.allocation_size(), "heads={heads}");
    }
}
