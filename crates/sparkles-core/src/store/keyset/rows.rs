//! Dense leaf ordinals into paged canonical SPOG storage. Only a leaf,
//! never an individual row, owns an Arc. Refcounts count leaf versions,
//! so slot reuse cannot change a still-readable snapshot or borrowed key.
use super::{Key, KeySet, LEAF_CAP, Meter, Node, split_with_room, with_room};
use crate::index::Perm;
use parking_lot::RwLock;
use std::sync::{Arc, OnceLock};

type Pool = Arc<RwLock<Arena>>;
const PAGE: usize = 64;
#[derive(Default, Clone, Copy)]
struct Slot {
    key: Key,
    refs: usize,
}
#[derive(Default)]
struct Arena {
    // Grow the pointer directory without moving or doubling all row storage.
    #[allow(clippy::vec_box)]
    pages: Vec<Box<[Slot; PAGE]>>,
    used: usize,
    free: Option<u32>,
}
impl Arena {
    fn at(&self, i: u32) -> &Slot {
        &self.pages[i as usize / PAGE][i as usize % PAGE]
    }
    fn at_mut(&mut self, i: u32) -> &mut Slot {
        &mut self.pages[i as usize / PAGE][i as usize % PAGE]
    }
    fn put(&mut self, key: Key, meter: &mut impl Meter) -> Option<u32> {
        let i = if let Some(i) = self.free {
            self.free = u32::try_from(self.at(i).key[0]).ok();
            i
        } else {
            let i = u32::try_from(self.used).ok()?;
            if self.used.is_multiple_of(PAGE) {
                let old = self.pages.capacity();
                self.pages.push(Box::new([Slot::default(); PAGE]));
                meter.add(size_of::<[Slot; PAGE]>() as u64);
                if self.pages.capacity() != old {
                    meter.add((self.pages.capacity() * size_of::<usize>()) as u64);
                }
            }
            self.used += 1;
            i
        };
        *self.at_mut(i) = Slot { key, refs: 1 };
        Some(i)
    }
    fn release(&mut self, i: u32) {
        let next = self.free.map_or(u64::MAX, u64::from);
        let slot = self.at_mut(i);
        slot.refs -= 1;
        if slot.refs == 0 {
            slot.key[0] = next;
            self.free = Some(i);
        }
    }
}

// Temporary owner while the seven paths are installed.
pub(super) struct Row {
    pool: Pool,
    id: u32,
}
impl Drop for Row {
    fn drop(&mut self) {
        self.pool.write().release(self.id);
    }
}
impl Row {
    pub(super) fn new(sets: &[KeySet; 7], key: Key, meter: &mut impl Meter) -> Option<Self> {
        let mut node = sets[0].root.as_deref();
        let pool = loop {
            match node {
                None => {
                    meter.add((size_of::<RwLock<Arena>>() + 16) as u64);
                    break Pool::default();
                }
                Some(Node::Branch(b)) => node = Some(&b.children[0]),
                Some(Node::Leaf(Leaf::Direct(_))) => return None,
                Some(Node::Leaf(Leaf::Dense(d))) => break d.pool.clone(),
            }
        };
        let id = pool.write().put(key, meter)?;
        Some(Self { pool, id })
    }
}

pub(super) struct Dense {
    pool: Pool,
    perm: Perm,
    ids: Vec<u32>,
    // Only for the public borrowing API. Invalidate on every unique edit.
    projected: OnceLock<Box<[Key]>>,
}
impl Dense {
    fn new(pool: Pool, perm: Perm, ids: Vec<u32>) -> Box<Self> {
        Box::new(Self {
            pool,
            perm,
            ids,
            projected: OnceLock::new(),
        })
    }
    fn with<R>(&self, f: impl FnOnce(&dyn Fn(usize) -> Key) -> R) -> R {
        let arena = self.pool.read();
        let order = self.perm.order();
        f(&|i| {
            let key = arena.at(self.ids[i]).key;
            order.map(|c| key[c])
        })
    }
}
impl Drop for Dense {
    fn drop(&mut self) {
        let mut arena = self.pool.write();
        for &id in &self.ids {
            arena.release(id);
        }
    }
}

pub(super) enum Leaf {
    Direct(Vec<Key>),
    Dense(Box<Dense>),
}
impl Leaf {
    pub(super) fn first(k: Key, row: Option<(&Row, Perm)>) -> Self {
        if let Some((r, perm)) = row {
            r.pool.write().at_mut(r.id).refs += 1;
            Self::Dense(Dense::new(
                r.pool.clone(),
                perm,
                with_room(&[r.id], LEAF_CAP),
            ))
        } else {
            Self::Direct(with_room(&[k], LEAF_CAP))
        }
    }
    pub(super) fn copy(&self) -> Self {
        match self {
            Self::Direct(keys) => Self::Direct(with_room(keys, LEAF_CAP)),
            Self::Dense(d) => {
                let mut arena = d.pool.write();
                for &i in &d.ids {
                    arena.at_mut(i).refs += 1;
                }
                Self::Dense(Dense::new(
                    d.pool.clone(),
                    d.perm,
                    with_room(&d.ids, LEAF_CAP),
                ))
            }
        }
    }
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Direct(v) => v.len(),
            Self::Dense(d) => d.ids.len(),
        }
    }
    pub(super) fn bytes(&self, copy: bool) -> usize {
        match self {
            Self::Direct(v) => (if copy { LEAF_CAP + 1 } else { v.capacity() }) * size_of::<Key>(),
            Self::Dense(d) => {
                size_of::<Dense>()
                    + (if copy { LEAF_CAP + 1 } else { d.ids.capacity() }) * size_of::<u32>()
                    + if copy {
                        // Prepay the infallible borrowing API, including on CoW.
                        LEAF_CAP * size_of::<Key>()
                    } else {
                        d.projected.get().map_or(0, |v| size_of_val(&**v))
                    }
            }
        }
    }
    pub(super) fn key(&self, i: usize) -> Key {
        match self {
            Self::Direct(v) => v[i],
            Self::Dense(d) => d.with(|key| key(i)),
        }
    }
    pub(super) fn as_slice(&self) -> &[Key] {
        match self {
            Self::Direct(v) => v,
            Self::Dense(d) => d
                .projected
                .get_or_init(|| d.with(|key| (0..d.ids.len()).map(key).collect())),
        }
    }
    pub(super) fn fill(&self, from: usize, out: &mut [Key]) {
        match self {
            Self::Direct(v) => out.copy_from_slice(&v[from..from + out.len()]),
            Self::Dense(d) => d.with(|key| {
                for (i, k) in out.iter_mut().enumerate() {
                    *k = key(from + i);
                }
            }),
        }
    }
    pub(super) fn partition_point(&self, before: impl Fn(&Key) -> bool) -> usize {
        match self {
            Self::Direct(v) => v.partition_point(before),
            Self::Dense(d) => d.with(|key| {
                let (mut l, mut h) = (0, d.ids.len());
                while l < h {
                    let m = (l + h) / 2;
                    if before(&key(m)) {
                        l = m + 1;
                    } else {
                        h = m;
                    }
                }
                l
            }),
        }
    }
    pub(super) fn binary_search(&self, k: &Key) -> Result<usize, usize> {
        if let Self::Direct(v) = self {
            return v.binary_search(k);
        }
        let i = self.partition_point(|x| x < k);
        if i < self.len() && self.key(i) == *k {
            Ok(i)
        } else {
            Err(i)
        }
    }
    pub(super) fn insert(
        &mut self,
        i: usize,
        k: Key,
        row: Option<(&Row, Perm)>,
        meter: &mut impl Meter,
    ) {
        if let Self::Dense(d) = self {
            let mut arena = d.pool.write();
            let id = if let Some((r, p)) = row
                && p == d.perm
                && Arc::ptr_eq(&r.pool, &d.pool)
            {
                arena.at_mut(r.id).refs += 1;
                Some(r.id)
            } else {
                None
            };
            if let Some(id) = id {
                d.projected.take();
                d.ids.insert(i, id);
                return;
            }
            drop(arena);
            // A standalone edit (including a permission mask) has no
            // canonical row. Copy only this leaf and never allocate pages
            // or directory capacity in the snapshot's shared arena.
            let mut keys = Vec::with_capacity(LEAF_CAP + 1);
            meter.add((keys.capacity() * size_of::<Key>()) as u64);
            d.with(|key| keys.extend((0..d.ids.len()).map(key)));
            *self = Self::Direct(keys);
        }
        if let Self::Direct(v) = self {
            v.insert(i, k);
        }
    }
    pub(super) fn remove(&mut self, i: usize) {
        match self {
            Self::Direct(v) => {
                v.remove(i);
            }
            Self::Dense(d) => {
                d.projected.take();
                d.pool.write().release(d.ids.remove(i));
            }
        }
    }
    pub(super) fn split(&mut self, at: usize) -> Self {
        match self {
            Self::Direct(v) => Self::Direct(split_with_room(v, at, LEAF_CAP)),
            Self::Dense(d) => {
                d.projected.take();
                Self::Dense(Dense::new(
                    d.pool.clone(),
                    d.perm,
                    split_with_room(&mut d.ids, at, LEAF_CAP),
                ))
            }
        }
    }
    pub(super) fn extend(&mut self, mut right: Self) {
        match (self, &mut right) {
            (Self::Direct(a), Self::Direct(b)) => a.append(b),
            (Self::Dense(a), Self::Dense(b))
                if a.perm == b.perm && Arc::ptr_eq(&a.pool, &b.pool) =>
            {
                a.projected.take();
                a.ids.append(&mut b.ids);
            }
            (a, b) => {
                let mut v = with_room(a.as_slice(), LEAF_CAP);
                v.extend_from_slice(b.as_slice());
                *a = Self::Direct(v);
            }
        }
    }
}

#[test]
fn format7_single_copy_delta() {
    use crate::id::Id;
    const N: u64 = 4096;
    let quad = |i: u64| [i * 37 % N, i % 7, i, i % 11].map(Id);
    let mut dense: [KeySet; 7] = Default::default();
    let mut direct: [KeySet; 7] = Default::default();
    let mut charged = 0u64;
    for i in 0..N {
        let q = quad(i);
        assert!(super::insert_quad(&mut dense, &q, &mut charged).0);
        for p in Perm::ALL {
            assert!(direct[p.index()].insert(p.to_key(&q)));
        }
    }
    let compare = |sets: &[KeySet; 7], reference: &[KeySet; 7]| {
        for (d, r) in sets.iter().zip(reference) {
            assert_eq!(d.len(), r.len());
            assert!(d.values([0; 4], [u64::MAX; 4]).eq(r.iter().copied()));
            for k in r.iter().step_by(101) {
                assert!(d.contains(k));
                assert_eq!(d.count_range(*k..), r.count_range(*k..));
            }
        }
    };
    compare(&dense, &direct);
    let bytes = |sets: &[KeySet; 7]| {
        sets.iter()
            .map(|s| s.unshared_bytes(|| Ok(())).unwrap().0)
            .sum::<u64>()
    };
    let mut node = dense[0].root.as_deref().unwrap();
    while let Node::Branch(b) = node {
        node = &b.children[0];
    }
    let Node::Leaf(Leaf::Dense(d)) = node else {
        panic!()
    };
    let pool = d.pool.clone();
    let arena = pool.read();
    assert_eq!(arena.used, N as usize);
    assert!(
        arena
            .pages
            .iter()
            .flat_map(|p| p.iter())
            .all(|s| s.refs == 7)
    );
    let total = bytes(&dense)
        + (size_of::<RwLock<Arena>>()
            + 16
            + arena.pages.capacity() * size_of::<usize>()
            + arena.pages.len() * size_of::<[Slot; PAGE]>()) as u64;
    eprintln!("4096 rows, dense {total}, direct {} bytes", bytes(&direct));
    assert!(total * 2 < bytes(&direct));
    assert!(charged >= total);
    drop(arena);
    let pinned = dense.clone();
    let old = direct.clone();
    for i in 0..N {
        if i % 4 != 0 {
            for p in Perm::ALL {
                let key = p.to_key(&quad(i));
                assert!(dense[p.index()].remove(&key));
                assert!(direct[p.index()].remove(&key));
            }
        }
    }
    compare(&dense, &direct);
    compare(&pinned, &old);
    drop(pinned);
    for i in N..N + N / 2 {
        let q = quad(i);
        assert!(super::insert_quad(&mut dense, &q, &mut ()).0);
        assert!(!super::insert_quad(&mut dense, &q, &mut ()).0);
        for p in Perm::ALL {
            assert!(direct[p.index()].insert(p.to_key(&q)));
        }
    }
    assert_eq!(pool.read().used, N as usize);
    compare(&dense, &direct);
    for (d, r) in dense.iter().zip(&direct) {
        assert!(d.iter().eq(r.iter()));
    }
}

#[test]
fn format7_temporary_permutations_do_not_grow_the_snapshot_arena() {
    let mut deleted: [KeySet; 7] = Default::default();
    super::insert_quad(&mut deleted, &[crate::id::Id(1); 4], &mut ());
    let Some(Node::Leaf(Leaf::Dense(d))) = deleted[0].root.as_deref() else {
        panic!()
    };
    let size = || {
        let a = d.pool.read();
        (a.pages.len(), a.pages.capacity())
    };
    let original = size();
    let mut temporary = deleted.clone();
    let mut meter = 0;
    for i in 2..1024 {
        for set in &mut temporary {
            assert!(set.insert_metered([i; 4], &mut meter));
        }
    }
    drop(temporary);
    assert_eq!(size(), original);
}
