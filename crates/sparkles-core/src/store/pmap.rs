//! [`PMap`], a persistent ordered map: the B+ tree of [`KeySet`] with a value beside
//! each key and without its range counts.
//!
//! A clone shares every node, and a write copies only the nodes on the path from the root
//! to the leaf it changes, so a snapshot keeps its map while the writer goes on. A commit
//! that changes one entry of a map of a million entries therefore copies four or five
//! nodes, where a `BTreeMap` behind an `Arc` would copy the whole map. Leaves hold their
//! entries in one sorted array, and each branch keeps the largest key under each of its
//! children to route a descent. A node holds its arrays in place, so it is one allocation,
//! a copy allocates once and a descent follows one pointer for each level.
//!
//! Keys that own heap memory, such as the byte strings of the control keyspace, compare
//! through a pointer, and a binary search over them stops at an equal key.
//!
//! A write copies every shared node it changes before it changes any, so a key or value
//! whose `Clone` panics during those copies leaves the map as it was. The largest keys
//! that branches keep for routing are cloned after a leaf changes, so a key whose `Clone`
//! panics there can leave a map that the writer goes on using inconsistent. The maps here
//! hold integer and byte-string keys, whose clones fail only when an allocation fails,
//! which aborts the process.
//!
//! [`KeySet`]: super::keyset::KeySet

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::convert::Infallible;
use std::mem::{MaybeUninit, needs_drop, size_of};
use std::ops::{Bound, Deref, DerefMut, RangeBounds};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{Ordering as AtomicOrdering, fence};

/// Most entries in a leaf of a map that does not name its own capacity. It suits entries
/// that own no heap memory, whose copies are cheap.
pub(crate) const LEAF_CAP: usize = 32;

/// Most children of a branch. A copy of a branch counts a new reference to each child, an
/// atomic write that touches the child, so branches stay narrow.
const BRANCH_CAP: usize = 16;

/// The most levels of a tree. A node below the root holds at least a quarter of its
/// capacity, so a deeper tree would hold more than 4^31 entries.
const MAX_DEPTH: usize = 32;

/// The most nodes a build from sorted entries makes between two calls of its check. With
/// leaves of 16 entries, and at every level of branches, that is 256 entries or children.
const CHECK_NODES: usize = 16;

/// Up to `N` values stored in place, so that a node is one allocation and a descent
/// follows one pointer for each level.
struct Slots<T, const N: usize> {
    /// the first `len` items are initialized
    len: usize,
    items: [MaybeUninit<T>; N],
}

impl<T, const N: usize> Slots<T, N> {
    #[inline]
    fn new() -> Self {
        // both halves of a full node that splits must hold an item
        const { assert!(N >= 2, "a node holds at least two entries") };
        Slots {
            len: 0,
            items: [const { MaybeUninit::uninit() }; N],
        }
    }

    #[inline]
    fn push(&mut self, value: T) {
        self.items[self.len].write(value);
        self.len += 1;
    }

    /// Insert `value` at `at`, moving the items from there on up by one.
    #[inline]
    fn insert(&mut self, at: usize, value: T) {
        let len = self.len;
        assert!(at <= len && len < N, "an insert into a node with room");
        // SAFETY: `at <= len < N`, so the initialized items `at..len` move to
        // `at + 1..len + 1`, which lies in the array, and the write fills the gap.
        unsafe {
            let p = self.items.as_mut_ptr().add(at);
            ptr::copy(p, p.add(1), len - at);
            (*p).write(value);
        }
        self.len = len + 1;
    }

    /// Append clones of the items of `from`.
    #[inline]
    fn extend_from(&mut self, from: &[T])
    where
        T: Clone,
    {
        assert!(self.len + from.len() <= N, "a copy that fits");
        for item in from.iter() {
            // the length grows with each clone, so a panicking one drops those before it
            self.push(item.clone());
        }
    }

    /// Take out the item at `at`, moving the items after it down by one.
    fn remove(&mut self, at: usize) -> T {
        let len = self.len;
        assert!(at < len, "a removal of an item in the node");
        self.len = len - 1;
        // SAFETY: `at < len`, so the item is initialized and is read once: the items
        // after it move over it, and the length no longer covers the last of them.
        unsafe {
            let p = self.items.as_mut_ptr().add(at);
            let value = (*p).assume_init_read();
            ptr::copy(p.add(1), p, len - at - 1);
            value
        }
    }

    /// Move the last `n` items to the front of `right`.
    fn give(&mut self, right: &mut Self, n: usize) {
        assert!(n <= self.len && right.len + n <= N, "a move that fits");
        // SAFETY: the items of `right` move up within its array by `n`, and the last `n`
        // initialized items of `self`, a separate array, fill the gap. The lengths then
        // cover each moved item once.
        unsafe {
            let r = right.items.as_mut_ptr();
            ptr::copy(r, r.add(n), right.len);
            ptr::copy_nonoverlapping(self.items.as_ptr().add(self.len - n), r, n);
        }
        self.len -= n;
        right.len += n;
    }

    /// Move the first `n` items of `right` to the end of this.
    fn take(&mut self, right: &mut Self, n: usize) {
        assert!(n <= right.len && self.len + n <= N, "a move that fits");
        // SAFETY: the first `n` initialized items of `right`, a separate array, move to
        // the free slots after the items of `self`, and the rest move down over them. The
        // lengths then cover each moved item once.
        unsafe {
            let r = right.items.as_mut_ptr();
            ptr::copy_nonoverlapping(r, self.items.as_mut_ptr().add(self.len), n);
            ptr::copy(r.add(n), r, right.len - n);
        }
        self.len += n;
        right.len -= n;
    }

    /// Move items between this and its right neighbour until this holds `n`.
    fn balance(&mut self, right: &mut Self, n: usize) {
        if n < self.len {
            self.give(right, self.len - n);
        } else {
            self.take(right, n - self.len);
        }
    }
}

impl<T, const N: usize> Deref for Slots<T, N> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        // SAFETY: the first `len` items are initialized, and `len <= N`.
        unsafe { std::slice::from_raw_parts(self.items.as_ptr().cast(), self.len) }
    }
}

impl<T, const N: usize> DerefMut for Slots<T, N> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: the first `len` items are initialized, and `len <= N`.
        unsafe { std::slice::from_raw_parts_mut(self.items.as_mut_ptr().cast(), self.len) }
    }
}

impl<T, const N: usize> Drop for Slots<T, N> {
    #[inline]
    fn drop(&mut self) {
        if needs_drop::<T>() {
            // SAFETY: the slice covers the initialized items, which nothing reads after.
            unsafe { ptr::drop_in_place(&mut **self) }
        }
    }
}

type Leaf<K, V, const L: usize> = Slots<(K, V), L>;

enum Node<K, V, const L: usize> {
    Leaf(Leaf<K, V, L>),
    Branch(Branch<K, V, L>),
}

struct Branch<K, V, const L: usize> {
    /// the largest key under each child
    lasts: Slots<K, BRANCH_CAP>,
    children: Slots<Arc<Node<K, V, L>>, BRANCH_CAP>,
}

/// The bytes of the one allocation that holds a node of a `PMap<K, V, L>` with its reference
/// counts, not counting what its keys and values own on the heap.
pub(crate) const fn node_bound<K, V, const L: usize>() -> usize {
    // A node aligned past its counts starts after padding. Its size is a multiple of its
    // alignment, which is at least that of a `usize`, so none follows it.
    let counts = 2 * size_of::<usize>();
    counts.next_multiple_of(align_of::<Node<K, V, L>>()) + size_of::<Node<K, V, L>>()
}

/// The node behind `node`, copied first when another map shares it.
#[inline]
fn own<K: Clone, V: Clone, const L: usize>(node: &mut Arc<Node<K, V, L>>) -> &mut Node<K, V, L> {
    if Arc::strong_count(node) != 1 {
        *node = copy(node);
    }
    // SAFETY: the count was one or the node is new.
    unsafe { unshared(node) }
}

/// The node behind `node`.
///
/// # Safety
///
/// `node` must be the only strong reference to it.
#[inline(always)]
unsafe fn unshared<K, V, const L: usize>(node: &mut Arc<Node<K, V, L>>) -> &mut Node<K, V, L> {
    // This pairs with the release of a clone that another thread dropped last, as
    // `Arc::get_mut` does. That function also locks the weak count, with two atomic
    // writes for each level of a descent, which cost a write to an unshared map more than
    // the rest of its descent.
    fence(AtomicOrdering::Acquire);
    // SAFETY: the caller holds the one strong reference, and no weak reference to a node is
    // ever made. That reference is borrowed mutably for as long as the result lives, so no
    // other reference to the node can exist or appear.
    unsafe { &mut *Arc::as_ptr(node).cast_mut() }
}

/// A copy of `node` that shares its children.
#[inline(never)]
fn copy<K: Clone, V: Clone, const L: usize>(node: &Node<K, V, L>) -> Arc<Node<K, V, L>> {
    match node {
        Node::Leaf(from) => new_leaf(|to| to.extend_from(from)),
        Node::Branch(from) => new_node(Node::Branch(Branch::new()), |to| {
            if let Node::Branch(to) = to {
                to.lasts.extend_from(&from.lasts);
                to.children.extend_from(&from.children);
            }
        }),
    }
}

/// A new leaf with the entries that `fill` appends to it.
#[inline]
fn new_leaf<K, V, const L: usize>(fill: impl FnOnce(&mut Leaf<K, V, L>)) -> Arc<Node<K, V, L>> {
    new_node(Node::Leaf(Slots::new()), |to| {
        if let Node::Leaf(to) = to {
            fill(to);
        }
    })
}

/// A node that starts as the empty node `empty` and that `fill` completes in its
/// allocation, since a node filled on the stack would be copied twice. When `fill` panics,
/// the node drops the entries it has.
#[inline(always)]
fn new_node<K, V, const L: usize>(
    empty: Node<K, V, L>,
    fill: impl FnOnce(&mut Node<K, V, L>),
) -> Arc<Node<K, V, L>> {
    let mut new = Arc::new_uninit();
    Arc::get_mut(&mut new)
        .expect("the node is new")
        .write(empty);
    // SAFETY: `write` initialized the node.
    let mut new = unsafe { new.assume_init() };
    // SAFETY: the node is new, and nothing has cloned its reference.
    fill(unsafe { unshared(&mut new) });
    new
}

/// Whether keys of type `K` compare cheaply, as integers do. Counting the lesser keys of a
/// node, which takes no branch, then suits them better than a binary search.
const fn plain<K>() -> bool {
    !needs_drop::<K>() && size_of::<K>() <= 16
}

/// The position of the element of `s` that `cmp` finds equal, or where it would go.
/// Over keys that are not [`plain`] the search returns at the first equal element.
#[inline]
fn find<K, T>(s: &[T], cmp: impl Fn(&T) -> Ordering) -> Result<usize, usize> {
    if plain::<K>() {
        let at = lower::<K, _>(s, |x| cmp(x) == Ordering::Less);
        return match s.get(at) {
            Some(x) if cmp(x) == Ordering::Equal => Ok(at),
            _ => Err(at),
        };
    }
    let (mut lo, mut hi) = (0, s.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match cmp(&s[mid]) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Ok(mid),
        }
    }
    Err(lo)
}

/// The number of leading elements of `s` that `before` holds for, when it holds for a
/// prefix of `s`.
#[inline]
fn lower<K, T>(s: &[T], before: impl Fn(&T) -> bool) -> usize {
    if plain::<K>() {
        return s.iter().map(|x| before(x) as usize).sum();
    }
    let (mut lo, mut hi) = (0, s.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if before(&s[mid]) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Where `k` falls among the sorted entries `v`.
#[inline]
fn search<K: Borrow<Q>, V, Q: Ord + ?Sized>(v: &[(K, V)], k: &Q) -> Result<usize, usize> {
    find::<K, _>(v, |e| e.0.borrow().cmp(k))
}

/// The position of an entry: the child taken at each branch from the root, and the
/// entry's place in its leaf.
struct Path {
    steps: [u8; MAX_DEPTH],
    depth: usize,
    pos: usize,
}

impl Path {
    #[inline]
    fn new() -> Self {
        Path {
            steps: [0; MAX_DEPTH],
            depth: 0,
            pos: 0,
        }
    }

    fn steps(&self) -> &[u8] {
        &self.steps[..self.depth]
    }
}

impl<K, V, const L: usize> Branch<K, V, L> {
    #[inline]
    fn new() -> Self {
        Branch {
            lasts: Slots::new(),
            children: Slots::new(),
        }
    }

    /// The child whose range holds `k`: the first whose largest key is not less than
    /// `k`, or the last child.
    #[inline]
    fn route<Q: Ord + ?Sized>(&self, k: &Q) -> usize
    where
        K: Borrow<Q>,
    {
        // the last child takes every key above the others' bounds, so its own is not compared
        let bounds = &self.lasts[..self.children.len() - 1];
        if plain::<K>() {
            return lower::<K, _>(bounds, |l| l.borrow() < k);
        }
        find::<K, _>(bounds, |l| l.borrow().cmp(k)).unwrap_or_else(|i| i)
    }
}

impl<K, V, const L: usize> Node<K, V, L> {
    fn last(&self) -> &K {
        match self {
            Node::Leaf(v) => &v.last().expect("a leaf in a tree is not empty").0,
            Node::Branch(b) => b.lasts.last().expect("a branch has children"),
        }
    }

    /// Entries: the pairs of a leaf, the children of a branch.
    fn width(&self) -> usize {
        match self {
            Node::Leaf(v) => v.len(),
            Node::Branch(b) => b.children.len(),
        }
    }

    /// The path to `k`, when the tree holds it.
    fn locate<Q: Ord + ?Sized>(&self, k: &Q) -> Option<Path>
    where
        K: Borrow<Q>,
    {
        let mut path = Path::new();
        let mut n = self;
        loop {
            match n {
                Node::Leaf(v) => {
                    path.pos = search(v, k).ok()?;
                    return Some(path);
                }
                Node::Branch(b) => {
                    let i = b.route(k);
                    path.steps[path.depth] = i as u8;
                    path.depth += 1;
                    n = &b.children[i];
                }
            }
        }
    }

    fn get<Q: Ord + ?Sized>(&self, k: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        let mut n = self;
        loop {
            match n {
                Node::Leaf(v) => return search(v, k).ok().map(|i| &v[i].1),
                Node::Branch(b) => n = &b.children[b.route(k)],
            }
        }
    }
}

/// What an insert into a node did: the right half it split off when it was full, and the
/// new entry's place in its leaf.
struct Inserted<K, V, const L: usize> {
    split: Option<Arc<Node<K, V, L>>>,
    /// the new entry's leaf is in the right half
    right: bool,
}

/// Move the upper half of `v`, which is full, to a new node's slots, and return them.
fn halve<T, const N: usize>(v: &mut Slots<T, N>) -> Slots<T, N> {
    let mut right = Slots::new();
    v.give(&mut right, N - N / 2);
    right
}

impl<K: Ord + Clone, V: Clone, const L: usize> Node<K, V, L> {
    /// The value at `path`, copying the nodes on it that another map shares.
    fn value_at(&mut self, path: &Path) -> &mut V {
        let mut n = self;
        for &i in path.steps() {
            let Node::Branch(b) = n else {
                unreachable!("a path steps through branches")
            };
            n = own(&mut b.children[i as usize]);
        }
        let Node::Leaf(v) = n else {
            unreachable!("a path ends at a leaf")
        };
        &mut v[path.pos].1
    }

    /// Insert an entry at `path`, whose nodes no other map shares, below `depth` of its
    /// steps. `path` comes to lead to the entry from this node, or from the right half
    /// when the node splits and `right` is set.
    fn insert_at(&mut self, path: &mut Path, depth: usize, k: K, value: V) -> Inserted<K, V, L> {
        let (mut split, mut right) = (None, false);
        match self {
            Node::Leaf(v) => {
                if v.len() < L {
                    v.insert(path.pos, (k, value));
                } else {
                    let mut r = halve(v);
                    if path.pos > v.len() {
                        path.pos -= v.len();
                        right = true;
                        r.insert(path.pos, (k, value));
                    } else {
                        v.insert(path.pos, (k, value));
                    }
                    split = Some(Arc::new(Node::Leaf(r)));
                }
            }
            Node::Branch(b) => {
                let i = path.steps[depth] as usize;
                let child = Arc::get_mut(&mut b.children[i]).expect("the path is unshared");
                let below = child.insert_at(path, depth + 1, k, value);
                // the child's largest key changed if it split or took a new largest key
                if child.last() != &b.lasts[i] {
                    b.lasts[i] = child.last().clone();
                }
                if let Some(new) = below.split {
                    let last = new.last().clone();
                    let (mut at, mut step) = (i + 1, i + below.right as usize);
                    if b.children.len() < BRANCH_CAP {
                        b.lasts.insert(at, last);
                        b.children.insert(at, new);
                    } else {
                        let mut r = Branch {
                            lasts: halve(&mut b.lasts),
                            children: halve(&mut b.children),
                        };
                        let half = b.children.len();
                        right = at > half;
                        let to = if right { &mut r } else { &mut *b };
                        if right {
                            (at, step) = (at - half, step - half);
                        }
                        to.lasts.insert(at, last);
                        to.children.insert(at, new);
                        split = Some(Arc::new(Node::Branch(r)));
                    }
                    path.steps[depth] = step as u8;
                }
            }
        }
        Inserted { split, right }
    }
}

/// Remove the entry at the end of `steps` below `node`, in the leaf's place `pos`, and
/// return its value and whether the node's largest key changed. The nodes that another
/// map shares are copied. A child left with fewer than a quarter of its capacity is merged
/// with a neighbour, or the two share their entries evenly when together they are more
/// than one node holds.
fn remove_at<K: Ord + Clone, V: Clone, const L: usize>(
    node: &mut Arc<Node<K, V, L>>,
    steps: &[u8],
    pos: usize,
) -> (V, bool) {
    if let Node::Leaf(v) = &**node
        && Arc::strong_count(node) != 1
    {
        // a copy without the entry, whose key would be cloned only to be dropped
        let last = pos + 1 == v.len();
        let value = v[pos].1.clone();
        *node = new_leaf(|to| {
            to.extend_from(&v[..pos]);
            to.extend_from(&v[pos + 1..]);
        });
        return (value, last);
    }
    match own(node) {
        Node::Leaf(v) => {
            let value = v.remove(pos).1;
            (value, pos == v.len())
        }
        Node::Branch(b) => {
            let i = steps[0] as usize;
            let last = i + 1 == b.children.len();
            let cap = match &*b.children[i] {
                Node::Leaf(_) => L,
                Node::Branch(_) => BRANCH_CAP,
            };
            // A child at a quarter of its capacity can fall below it and merge with a
            // neighbour. Copying that neighbour now, before the leaf changes, keeps a
            // panicking copy from leaving the tree half changed.
            if b.children[i].width() <= cap / 4 && b.children.len() > 1 {
                own(&mut b.children[if last { i - 1 } else { i + 1 }]);
            }
            let child = &mut b.children[i];
            let (value, moved) = remove_at(child, &steps[1..], pos);
            let width = child.width();
            if width == 0 {
                b.children.remove(i);
                b.lasts.remove(i);
                return (value, i == b.children.len());
            }
            if moved {
                b.lasts[i] = child.last().clone();
            }
            if width < cap / 4 && b.children.len() > 1 {
                let j = if last { i - 1 } else { i };
                // a merge keeps the larger bound of the pair, so the branch's largest
                // key stays
                rebalance(b, j, cap);
            }
            (value, moved && last)
        }
    }
}

/// Whether an entry goes at `pos` of `leaf` without a change to any other node: the leaf
/// has room and keeps its largest key.
fn fits<K, V, const L: usize>(leaf: &Leaf<K, V, L>, pos: usize) -> bool {
    pos < leaf.len() && leaf.len() < L
}

/// Share the entries of the last two nodes of a new level evenly when the last one is
/// less than half full.
fn even_tail<K: Ord + Clone, V: Clone, const L: usize>(
    level: &mut [Arc<Node<K, V, L>>],
    cap: usize,
) {
    if let [.., left, right] = level
        && right.width() < cap / 2
    {
        let (left, right) = (own(left), own(right));
        let keep = (left.width() + right.width()) / 2;
        balance(left, right, keep);
    }
}

/// Move entries between two siblings until the left one holds `keep`.
fn balance<K, V, const L: usize>(left: &mut Node<K, V, L>, right: &mut Node<K, V, L>, keep: usize) {
    match (left, right) {
        (Node::Leaf(l), Node::Leaf(r)) => l.balance(r, keep),
        (Node::Branch(l), Node::Branch(r)) => {
            l.children.balance(&mut r.children, keep);
            l.lasts.balance(&mut r.lasts, keep);
        }
        _ => unreachable!("siblings are at the same level"),
    }
}

/// Merge children `j` and `j + 1` of `b`, or share their entries evenly when together
/// they are more than `cap`.
fn rebalance<K: Ord + Clone, V: Clone, const L: usize>(
    b: &mut Branch<K, V, L>,
    j: usize,
    cap: usize,
) {
    let [left, right] = &mut b.children[j..j + 2] else {
        unreachable!("a pair of siblings")
    };
    // copy both siblings before either changes, so that a panicking copy leaves `b` whole
    let (left, right) = (own(left), own(right));
    let total = left.width() + right.width();
    let keep = if total > cap { total / 2 } else { total };
    balance(left, right, keep);
    if keep == total {
        b.children.remove(j + 1);
        // the merged node keeps the larger bound of the pair
        b.lasts.remove(j);
    } else {
        b.lasts[j] = left.last().clone();
    }
}

/// A persistent ordered map (see the module docs), whose leaves hold at most `L` entries.
pub struct PMap<K, V, const L: usize = LEAF_CAP> {
    root: Option<Arc<Node<K, V, L>>>,
    len: usize,
}

impl<K, V, const L: usize> Clone for PMap<K, V, L> {
    /// A clone shares every node with this map.
    fn clone(&self) -> Self {
        PMap {
            root: self.root.clone(),
            len: self.len,
        }
    }
}

impl<K, V, const L: usize> Default for PMap<K, V, L> {
    fn default() -> Self {
        PMap { root: None, len: 0 }
    }
}

impl<K, V, const L: usize> PMap<K, V, L> {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Estimated retained heap bytes of every node in this map (including free slots and
    /// 16 bytes of allocator metadata per node).
    pub(crate) fn retained_bytes(&self) -> u64 {
        const ALLOC_META: u64 = 16;
        let mut nodes = 0u64;
        let mut stack: Vec<&Node<K, V, L>> = self.root.iter().map(|r| &**r).collect();
        while let Some(node) = stack.pop() {
            nodes += 1;
            if let Node::Branch(b) = node {
                stack.extend(b.children.iter().map(|c| &**c));
            }
        }
        nodes.saturating_mul(node_bound::<K, V, L>() as u64 + ALLOC_META)
    }

    /// The bytes of the nodes that `base`, an earlier state of this map, does not hold,
    /// without what their keys and values own on the heap. The walk passes over shared
    /// subtrees.
    pub(crate) fn bytes_beside(&self, base: &Self) -> u64
    where
        K: Ord,
    {
        let mut nodes = 0u64;
        let mut stack: Vec<&Arc<Node<K, V, L>>> = self.root.iter().collect();
        while let Some(node) = stack.pop() {
            if Arc::strong_count(node) > 1 && base.holds(node) {
                continue;
            }
            nodes += 1;
            if let Node::Branch(b) = &**node {
                stack.extend(b.children.iter());
            }
        }
        nodes.saturating_mul(node_bound::<K, V, L>() as u64)
    }

    /// Whether `node` is a node of this map: the descent to its largest key passes it.
    fn holds(&self, node: &Arc<Node<K, V, L>>) -> bool
    where
        K: Ord,
    {
        let key: &K = node.last();
        let mut at = self.root.as_ref();
        while let Some(n) = at {
            if Arc::ptr_eq(n, node) {
                return true;
            }
            at = match &**n {
                Node::Leaf(_) => None,
                Node::Branch(b) => Some(&b.children[b.route::<K>(key)]),
            };
        }
        false
    }

    /// O(log P) upper bound on the bytes mutating `k` (insert or remove) can allocate
    /// or copy: every node along the root-to-leaf path, a split or rebalance sibling at
    /// each level and a new root.
    /// Returns 0 when `k` is already present, cannot be removed, and every node on its
    /// path is exclusively owned (in-place update with no CoW copy, split, or rebalance).
    pub(crate) fn mutation_cow_bound(&self, k: &K, may_remove: bool) -> u64
    where
        K: Ord,
    {
        let Some(mut node) = self.root.as_ref() else {
            return node_bound::<K, V, L>() as u64;
        };
        let mut depth = 0u64;
        let mut any_shared = false;
        let present = loop {
            depth += 1;
            any_shared |= Arc::strong_count(node) != 1;
            match node.as_ref() {
                Node::Leaf(v) => break v.binary_search_by(|(x, _)| x.cmp(k)).is_ok(),
                Node::Branch(b) => {
                    let i = b.route(k);
                    node = &b.children[i];
                }
            }
        };
        if present && !any_shared && !may_remove {
            return 0;
        }
        (2 * depth + 1).saturating_mul(node_bound::<K, V, L>() as u64)
    }

    /// Whether `other` is this map or an unchanged clone of it: both are empty, or both
    /// share one root. A map changed after a clone has a copied root.
    pub fn same(&self, other: &Self) -> bool {
        self.len == other.len
            && match (&self.root, &other.root) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }

    pub fn get<Q: Ord + ?Sized>(&self, k: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.root.as_ref()?.get(k)
    }

    pub fn contains_key<Q: Ord + ?Sized>(&self, k: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.get(k).is_some()
    }

    fn locate<Q: Ord + ?Sized>(&self, k: &Q) -> Option<Path>
    where
        K: Borrow<Q>,
    {
        self.root.as_ref()?.locate(k)
    }

    fn empty_iter(&self) -> Iter<'_, K, V, L> {
        Iter {
            stack: Vec::new(),
            leaf: &[],
            pos: 0,
            end: None,
        }
    }

    /// The entries in key order.
    pub fn iter(&self) -> Iter<'_, K, V, L> {
        let mut it = self.empty_iter();
        if let Some(r) = &self.root {
            it.descend(r, |_| false);
        }
        it
    }

    /// The entries whose keys lie in `range`, in key order. A range whose start comes
    /// after its end is empty.
    pub fn range<Q: Ord + ?Sized, R: RangeBounds<Q>>(&self, range: R) -> Iter<'_, K, V, L>
    where
        K: Borrow<Q>,
    {
        let mut it = self.empty_iter();
        let empty = match (range.start_bound(), range.end_bound()) {
            (Bound::Included(a), Bound::Included(b)) => a > b,
            (Bound::Included(a) | Bound::Excluded(a), Bound::Excluded(b) | Bound::Included(b)) => {
                a >= b
            }
            _ => false,
        };
        let Some(root) = self.root.as_ref().filter(|_| !empty) else {
            return it;
        };
        match range.start_bound() {
            Bound::Unbounded => it.descend(root, |_| false),
            Bound::Included(lo) => it.descend(root, |x| x.borrow() < lo),
            Bound::Excluded(lo) => it.descend(root, |x| x.borrow() <= lo),
        }
        it.end = match range.end_bound() {
            Bound::Unbounded => None,
            Bound::Included(hi) => seek(root, |x| x.borrow() <= hi),
            Bound::Excluded(hi) => seek(root, |x| x.borrow() < hi),
        };
        it
    }
}

/// The leaf where `k` belongs under `root`, and whether it is there. `path` comes to lead
/// to it, or to where it would go. The descent copies the nodes that another map shares.
#[inline]
fn unshare_to<'a, K: Ord + Clone, V: Clone, const L: usize>(
    root: &'a mut Arc<Node<K, V, L>>,
    k: &K,
    path: &mut Path,
) -> (&'a mut Leaf<K, V, L>, bool) {
    let mut n = own(root);
    loop {
        match n {
            Node::Leaf(v) => {
                let found = search(v, k);
                path.pos = found.unwrap_or_else(|at| at);
                return (v, found.is_ok());
            }
            Node::Branch(b) => {
                let i = b.route(k);
                path.steps[path.depth] = i as u8;
                path.depth += 1;
                n = own(&mut b.children[i]);
            }
        }
    }
}

impl<K: Ord + Clone, V: Clone, const L: usize> PMap<K, V, L> {
    /// A map of the entries of `iter`, whose keys must ascend strictly. It fills each
    /// node from the left, which compares each key once and copies no node.
    ///
    /// # Panics
    ///
    /// When a key is not greater than the one before it.
    pub fn from_sorted_iter(iter: impl IntoIterator<Item = (K, V)>) -> Self {
        match Self::try_from_sorted_iter(iter, || Ok::<(), Infallible>(())) {
            Ok(map) => map,
            Err(never) => match never {},
        }
    }

    /// Like [`from_sorted_iter`](Self::from_sorted_iter), stopping at the first error of
    /// `check`. The build calls it at the start, at the start of each level of branches
    /// and after every [`CHECK_NODES`] nodes of a level.
    ///
    /// # Panics
    ///
    /// When a key is not greater than the one before it.
    pub(crate) fn try_from_sorted_iter<E>(
        iter: impl IntoIterator<Item = (K, V)>,
        mut check: impl FnMut() -> Result<(), E>,
    ) -> Result<Self, E> {
        check()?;
        let mut len = 0;
        let mut level: Vec<Arc<Node<K, V, L>>> = Vec::new();
        let mut leaf = Leaf::new();
        for (k, v) in iter {
            if leaf.len() == L {
                level.push(Arc::new(Node::Leaf(std::mem::replace(
                    &mut leaf,
                    Slots::new(),
                ))));
                if level.len().is_multiple_of(CHECK_NODES) {
                    check()?;
                }
            }
            let prev = leaf
                .last()
                .map(|e| &e.0)
                .or_else(|| Some(level.last()?.last()));
            assert!(prev.is_none_or(|p| *p < k), "the keys ascend");
            leaf.push((k, v));
            len += 1;
        }
        if leaf.is_empty() {
            return Ok(PMap::new());
        }
        level.push(Arc::new(Node::Leaf(leaf)));
        even_tail(&mut level, L);
        while level.len() > 1 {
            check()?;
            let mut above = Vec::with_capacity(level.len().div_ceil(BRANCH_CAP));
            let mut below = level.into_iter().peekable();
            while below.peek().is_some() {
                let mut b = Branch::new();
                for child in below.by_ref().take(BRANCH_CAP) {
                    b.lasts.push(child.last().clone());
                    b.children.push(child);
                }
                above.push(Arc::new(Node::Branch(b)));
                if above.len().is_multiple_of(CHECK_NODES) {
                    check()?;
                }
            }
            even_tail(&mut above, BRANCH_CAP);
            level = above;
        }
        Ok(PMap {
            root: level.pop(),
            len,
        })
    }

    /// Set `k` to `value`, and return the value it had. The descent copies the nodes on
    /// its path that a clone shares.
    pub fn insert(&mut self, k: K, value: V) -> Option<V> {
        let mut path = Path::new();
        if let Some(root) = &mut self.root {
            let (leaf, found) = unshare_to(root, &k, &mut path);
            if found {
                return Some(std::mem::replace(&mut leaf[path.pos].1, value));
            }
            if fits(leaf, path.pos) {
                leaf.insert(path.pos, (k, value));
                self.len += 1;
                return None;
            }
        }
        self.insert_at(&mut path, k, value);
        None
    }

    /// Insert a new entry at `path`, whose nodes no other map shares. `path` comes to
    /// lead to the entry.
    fn insert_at(&mut self, path: &mut Path, k: K, value: V) {
        let Some(root) = &mut self.root else {
            let mut leaf = Leaf::new();
            leaf.push((k, value));
            self.root = Some(Arc::new(Node::Leaf(leaf)));
            self.len = 1;
            return;
        };
        let node = Arc::get_mut(root).expect("the path is unshared");
        let Inserted { split, right } = node.insert_at(path, 0, k, value);
        if let Some(new) = split {
            let mut b = Branch::new();
            // the new root's bounds are cloned before the old root leaves `self`
            b.lasts.push(root.last().clone());
            b.lasts.push(new.last().clone());
            b.children.push(root.clone());
            b.children.push(new);
            *root = Arc::new(Node::Branch(b));
            path.steps.copy_within(..path.depth, 1);
            path.steps[0] = right as u8;
            path.depth += 1;
        }
        self.len += 1;
    }

    /// The value at `path`, copying the nodes on it that another map shares.
    fn value_at(&mut self, path: &Path) -> &mut V {
        own(self.root.as_mut().expect("a map with a path has a root")).value_at(path)
    }

    /// The value of `k`, for a change. A key that is not in the map copies no node, and
    /// the copy of the path to one that is compares no keys.
    pub fn get_mut<Q: Ord + ?Sized>(&mut self, k: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let path = self.locate(k)?;
        Some(self.value_at(&path))
    }

    /// The value of `k`, inserted with `make` when the map does not hold `k`. One descent
    /// compares keys. An insert that splits a node, or that takes the map's largest key,
    /// walks its path again without comparing.
    pub fn get_or_insert_with(&mut self, k: K, make: impl FnOnce() -> V) -> &mut V {
        let mut path = Path::new();
        if let Some(root) = &mut self.root {
            let (leaf, found) = unshare_to(root, &k, &mut path);
            if found || fits(leaf, path.pos) {
                // SAFETY: `leaf` borrows from `self` for as long as the result does, and
                // this branch uses `self` no more. The borrow checker extends a borrow
                // that one branch returns over the other branch as well, hence the detour.
                let leaf = unsafe { &mut *ptr::from_mut(leaf) };
                if !found {
                    leaf.insert(path.pos, (k, make()));
                    self.len += 1;
                }
                return &mut leaf[path.pos].1;
            }
        }
        self.insert_at(&mut path, k, make());
        self.value_at(&path)
    }

    /// Remove `k` and return its value. A key that is not in the map copies no node.
    pub fn remove<Q: Ord + ?Sized>(&mut self, k: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let path = self.locate(k)?;
        let root = self.root.as_mut().expect("a map with a key has a root");
        let (value, _) = remove_at(root, path.steps(), path.pos);
        // only now, since a panicking copy of a node leaves the entry in place
        self.len -= 1;
        // a branch left with one child gives way to it
        loop {
            match self.root.as_deref() {
                Some(Node::Leaf(v)) if v.is_empty() => self.root = None,
                Some(Node::Branch(b)) if b.children.len() == 1 => {
                    self.root = Some(b.children[0].clone());
                }
                _ => break,
            }
        }
        Some(value)
    }
}

/// The leaf of the first entry under `n` whose key `before` is false for, and the
/// entry's position in it (`before` holds for a prefix of the keys in order). `None` when
/// it holds for every key.
fn seek<K, V, const L: usize>(
    mut n: &Node<K, V, L>,
    before: impl Fn(&K) -> bool,
) -> Option<(&[(K, V)], usize)> {
    loop {
        match n {
            Node::Leaf(v) => {
                let pos = lower::<K, _>(v, |e| before(&e.0));
                return (pos < v.len()).then_some((&v[..], pos));
            }
            Node::Branch(b) => n = b.children.get(lower::<K, _>(&b.lasts, &before))?,
        }
    }
}

/// The children of a branch, as an iterator holds them.
type Children<'a, K, V, const L: usize> = &'a [Arc<Node<K, V, L>>];

/// The entries of a [`PMap`] range, in order. It keeps the path from the root to its
/// leaf, so stepping to the next leaf compares no keys.
pub struct Iter<'a, K, V, const L: usize> {
    /// for each branch above the leaf, its children and the position of the child the
    /// walk is in
    stack: Vec<(Children<'a, K, V, L>, usize)>,
    leaf: &'a [(K, V)],
    pos: usize,
    /// the leaf and position of the first entry past the range, `None` for the end of
    /// the map
    end: Option<(&'a [(K, V)], usize)>,
}

impl<'a, K, V, const L: usize> Iter<'a, K, V, L> {
    /// Descend from `n` to the first entry whose key `before` is false for, keeping the
    /// path. The walk ends at once when there is none.
    fn descend(&mut self, mut n: &'a Node<K, V, L>, before: impl Fn(&K) -> bool) {
        loop {
            match n {
                Node::Leaf(v) => {
                    self.leaf = v;
                    self.pos = lower::<K, _>(v, |e| before(&e.0));
                    if self.pos == v.len() {
                        self.finish();
                    }
                    return;
                }
                Node::Branch(b) => {
                    let i = lower::<K, _>(&b.lasts, &before);
                    if i == b.children.len() {
                        self.finish();
                        return;
                    }
                    self.stack.push((&b.children, i));
                    n = &b.children[i];
                }
            }
        }
    }

    fn finish(&mut self) {
        self.stack.clear();
        self.leaf = &[];
        self.pos = 0;
        self.end = None;
    }

    /// Move to the first entry of the next leaf; false at the end of the map.
    fn next_leaf(&mut self) -> bool {
        while let Some((children, i)) = self.stack.last_mut() {
            *i += 1;
            if *i < children.len() {
                let mut n: &'a Node<K, V, L> = &children[*i];
                loop {
                    match n {
                        Node::Leaf(v) => {
                            (self.leaf, self.pos) = (v, 0);
                            return true;
                        }
                        Node::Branch(b) => {
                            self.stack.push((&b.children, 0));
                            n = &b.children[0];
                        }
                    }
                }
            }
            self.stack.pop();
        }
        self.finish();
        false
    }
}

impl<'a, K, V, const L: usize> Iterator for Iter<'a, K, V, L> {
    type Item = (&'a K, &'a V);

    #[inline]
    fn next(&mut self) -> Option<(&'a K, &'a V)> {
        if self.pos >= self.leaf.len() && !self.next_leaf() {
            return None;
        }
        if let Some((leaf, pos)) = self.end
            && std::ptr::eq(leaf, self.leaf)
            && self.pos >= pos
        {
            self.finish();
            return None;
        }
        let (k, v) = &self.leaf[self.pos];
        self.pos += 1;
        Some((k, v))
    }
}

impl<'a, K, V, const L: usize> IntoIterator for &'a PMap<K, V, L> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V, L>;
    fn into_iter(self) -> Iter<'a, K, V, L> {
        self.iter()
    }
}

impl<K: std::fmt::Debug, V: std::fmt::Debug, const L: usize> std::fmt::Debug for PMap<K, V, L> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<K: PartialEq, V: PartialEq, const L: usize> PartialEq for PMap<K, V, L> {
    fn eq(&self, other: &Self) -> bool {
        self.same(other) || (self.len == other.len && self.iter().eq(other.iter()))
    }
}

impl<K: Eq, V: Eq, const L: usize> Eq for PMap<K, V, L> {}

impl<K: Ord + Clone, V: Clone, const L: usize> FromIterator<(K, V)> for PMap<K, V, L> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut m = PMap::new();
        for (k, v) in iter {
            m.insert(k, v);
        }
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            // splitmix64
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// Check the tree's invariants under `n` and return its number of entries: sorted
    /// keys, bounds that are each child's largest key, nodes within their capacity and,
    /// below the root, never empty, and leaves all at one depth.
    fn sane<K: Ord + Clone + std::fmt::Debug, V, const L: usize>(
        n: &Node<K, V, L>,
        root: bool,
        depth: usize,
        leaf_depth: &mut Option<usize>,
    ) -> usize {
        match n {
            Node::Leaf(v) => {
                assert!(v.len() <= L);
                assert!(root || !v.is_empty());
                assert!(v.windows(2).all(|w| w[0].0 < w[1].0));
                assert_eq!(*leaf_depth.get_or_insert(depth), depth);
                v.len()
            }
            Node::Branch(b) => {
                assert!(b.children.len() <= BRANCH_CAP);
                assert!(b.children.len() >= if root { 2 } else { 1 });
                assert_eq!(b.children.len(), b.lasts.len());
                assert!(b.lasts.windows(2).all(|w| w[0] < w[1]));
                let mut total = 0;
                for (c, l) in b.children.iter().zip(&*b.lasts) {
                    assert_eq!(c.last(), l);
                    total += sane(c, false, depth + 1, leaf_depth);
                }
                total
            }
        }
    }

    fn check<K, V, const L: usize>(m: &PMap<K, V, L>, model: &BTreeMap<K, V>)
    where
        K: Ord + Clone + std::fmt::Debug,
        V: PartialEq + std::fmt::Debug,
    {
        assert_eq!(m.len(), model.len());
        assert_eq!(m.is_empty(), model.is_empty());
        if let Some(r) = &m.root {
            assert_eq!(sane(r, true, 0, &mut None), m.len());
        }
        assert!(m.iter().eq(model.iter()));
    }

    #[test]
    fn an_empty_map_has_nothing() {
        let m: PMap<u64, u64> = PMap::new();
        assert!(m.is_empty());
        assert_eq!(m.get(&1), None);
        assert_eq!(m.iter().count(), 0);
        assert_eq!(m.range(3..).count(), 0);
        assert_eq!(m, PMap::default());
    }

    #[test]
    fn matches_an_ordered_map_under_random_writes() {
        for (seed, span) in [(1u64, 50u64), (2, 2_000), (3, 100_000)] {
            let mut rng = Rng(seed);
            let mut m: PMap<u64, u64> = PMap::new();
            let mut model = BTreeMap::new();
            let mut versions: Vec<(PMap<u64, u64>, BTreeMap<u64, u64>)> = Vec::new();
            for step in 0..20_000u64 {
                let k = rng.below(span);
                match rng.below(10) {
                    0..=4 => assert_eq!(m.insert(k, step), model.insert(k, step)),
                    5..=7 => assert_eq!(m.remove(&k), model.remove(&k)),
                    8 => {
                        let a = m.get_mut(&k).map(|v| {
                            *v += 1;
                            *v
                        });
                        let b = model.get_mut(&k).map(|v| {
                            *v += 1;
                            *v
                        });
                        assert_eq!(a, b);
                    }
                    _ => {
                        *m.get_or_insert_with(k, || 7) += 1;
                        *model.entry(k).or_insert(7) += 1;
                    }
                }
                assert_eq!(m.get(&k), model.get(&k));
                if step % 997 == 0 {
                    check(&m, &model);
                    versions.push((m.clone(), model.clone()));
                }
                if step % 211 == 0 {
                    let (a, b) = (rng.below(span + 2), rng.below(span + 2));
                    let (lo, hi) = (a.min(b), a.max(b));
                    assert!(m.range(lo..hi).eq(model.range(lo..hi)));
                    assert!(m.range(lo..=hi).eq(model.range(lo..=hi)));
                    assert!(m.range(lo..).eq(model.range(lo..)));
                    assert!(m.range(..hi).eq(model.range(..hi)));
                    assert!(
                        m.range((Bound::Excluded(lo), Bound::Included(hi)))
                            .eq(model.range((Bound::Excluded(lo), Bound::Included(hi))))
                    );
                }
            }
            check(&m, &model);
            // every snapshot kept its entries while the writer went on
            for (snap, model) in &versions {
                check(snap, model);
            }
            // and removing everything leaves an empty map
            let keys: Vec<u64> = model.keys().copied().collect();
            for k in keys {
                assert!(m.remove(&k).is_some());
                model.remove(&k);
            }
            check(&m, &model);
            assert!(m.root.is_none());
        }
    }

    #[test]
    fn maps_with_heap_keys_match_an_ordered_map() {
        // smaller nodes, and the search that stops at an equal key

        let mut rng = Rng(11);
        let mut m: PMap<String, Box<u64>, 16> = PMap::new();
        let mut model: BTreeMap<String, Box<u64>> = BTreeMap::new();
        let mut versions = Vec::new();
        for step in 0..30_000u64 {
            let k = format!("{:05}", rng.below(3_000));
            match rng.below(8) {
                0..=3 => assert_eq!(
                    m.insert(k.clone(), Box::new(step)),
                    model.insert(k.clone(), Box::new(step))
                ),
                4..=6 => assert_eq!(m.remove(k.as_str()), model.remove(k.as_str())),
                _ => {
                    **m.get_or_insert_with(k.clone(), || Box::new(0)) += 1;
                    **model.entry(k.clone()).or_insert_with(|| Box::new(0)) += 1;
                }
            }
            assert_eq!(m.get(k.as_str()), model.get(k.as_str()));
            if step % 1_009 == 0 {
                check(&m, &model);
                versions.push((m.clone(), model.clone()));
                let lo = format!("{:05}", rng.below(3_000));
                let from = (Bound::Included(lo.as_str()), Bound::Unbounded);
                assert!(
                    m.range::<str, _>(from)
                        .take(40)
                        .eq(model.range::<str, _>(from).take(40))
                );
            }
        }
        check(&m, &model);
        for (snap, model) in &versions {
            check(snap, model);
        }
    }

    #[test]
    fn byte_keys_look_up_by_slice() {
        let mut m: PMap<Box<[u8]>, Arc<[u8]>, 16> = PMap::new();
        let mut model: BTreeMap<Box<[u8]>, Arc<[u8]>> = BTreeMap::new();
        let mut rng = Rng(9);
        for i in 0..5_000u64 {
            let k: Box<[u8]> = format!("k/{:x}/{}", rng.below(64), rng.below(500))
                .into_bytes()
                .into();
            let v: Arc<[u8]> = i.to_le_bytes().as_slice().into();
            if rng.below(4) == 0 {
                assert_eq!(m.remove(&*k), model.remove(&*k));
            } else {
                assert_eq!(m.insert(k.clone(), v.clone()), model.insert(k, v));
            }
        }
        check(&m, &model);
        for p in ["k/1", "k/a/", "k/ff", "k/", "z", ""] {
            let start: &[u8] = p.as_bytes();
            let a: Vec<_> = m
                .range::<[u8], _>((Bound::Included(start), Bound::Unbounded))
                .take_while(|(k, _)| k.starts_with(start))
                .collect();
            let b: Vec<_> = model
                .range::<[u8], _>((Bound::Included(start), Bound::Unbounded))
                .take_while(|(k, _)| k.starts_with(start))
                .collect();
            assert_eq!(a, b);
        }
    }

    #[test]
    fn a_range_past_the_end_or_reversed_is_empty() {
        let m: PMap<u64, ()> = (0..1_000).map(|k| (k * 2, ())).collect();
        assert_eq!(m.range(5_000..).count(), 0);
        assert_eq!(m.range(1_999..).count(), 0);
        assert_eq!(m.range(1_998..).count(), 1);
        assert_eq!(m.range(10..10).count(), 0);
        assert_eq!(m.range(10..=10).count(), 1);
        assert_eq!(
            m.range((Bound::Excluded(10), Bound::Excluded(10))).count(),
            0
        );
        #[allow(clippy::reversed_empty_ranges)]
        let reversed = m.range(20..10).count();
        assert_eq!(reversed, 0);
        assert_eq!(m.range(..0).count(), 0);
        assert_eq!(m.range(..=0).count(), 1);
    }

    /// The nodes of `m` that no other map shares.
    fn unshared<K, V, const L: usize>(m: &PMap<K, V, L>) -> usize {
        let mut n = 0;
        let mut stack: Vec<&Arc<Node<K, V, L>>> = m.root.iter().collect();
        while let Some(node) = stack.pop() {
            if Arc::strong_count(node) != 1 {
                continue;
            }
            n += 1;
            if let Node::Branch(b) = &**node {
                stack.extend(&*b.children);
            }
        }
        n
    }

    fn depth<K, V, const L: usize>(m: &PMap<K, V, L>) -> usize {
        let mut d = 0;
        let mut n = m.root.as_deref();
        while let Some(node) = n {
            d += 1;
            n = match node {
                Node::Leaf(_) => None,
                Node::Branch(b) => Some(&b.children[0]),
            };
        }
        d
    }

    #[test]
    fn a_write_to_a_clone_copies_one_path() {
        let base: PMap<u64, u64> = (0..1_000_000u64).map(|k| (k * 3, k)).collect();
        let d = depth(&base);
        assert!(d >= 4, "a million entries make a tree of {d} levels");
        let mut rng = Rng(5);
        for _ in 0..100 {
            let k = rng.below(3_000_000);
            // an update, an insert of a new key and a removal each copy at most the
            // nodes of one root-to-leaf path (a split or merge adds a node per level)
            let mut m = base.clone();
            m.insert(k / 3 * 3, 0);
            assert_eq!(unshared(&m), d);
            let mut m = base.clone();
            if m.insert(k / 3 * 3 + 1, 0).is_none() {
                assert!(unshared(&m) <= 2 * d + 1);
            }
            let mut m = base.clone();
            m.remove(&(k / 3 * 3));
            assert!(unshared(&m) <= 2 * d);
            let mut m = base.clone();
            *m.get_mut(&(k / 3 * 3)).unwrap() += 1;
            assert_eq!(unshared(&m), d);
            assert_eq!(base.get(&(k / 3 * 3)), Some(&(k / 3)));
        }
        assert_eq!(base.len(), 1_000_000);
        assert!(
            base.iter()
                .map(|(k, _)| *k)
                .eq((0..1_000_000u64).map(|k| k * 3))
        );
    }

    #[test]
    fn a_missing_key_copies_nothing() {
        let base: PMap<u64, u64> = (0..10_000u64).map(|k| (k * 2, k)).collect();
        let mut m = base.clone();
        assert_eq!(m.remove(&1), None);
        assert_eq!(m.get_mut(&3), None);
        assert_eq!(unshared(&m), 0);
        assert!(m.same(&base));
    }

    #[test]
    fn writes_to_two_clones_stay_apart() {
        let base: PMap<u64, u64> = (0..5_000u64).map(|k| (k, k)).collect();
        let mut a = base.clone();
        let mut b = base.clone();
        for k in 0..2_500u64 {
            a.remove(&(k * 2));
            b.insert(k * 2, 0);
            b.insert(10_000 + k, 1);
        }
        assert_eq!(base.len(), 5_000);
        assert!(base.iter().all(|(k, v)| k == v));
        assert_eq!(a.len(), 2_500);
        assert!(a.iter().all(|(k, _)| k % 2 == 1));
        assert_eq!(b.len(), 7_500);
        assert!(
            b.iter()
                .take(5_000)
                .all(|(k, v)| if k % 2 == 0 { *v == 0 } else { k == v })
        );
        assert_ne!(a, b);
        assert_eq!(base, base.clone());
        let rebuilt: PMap<u64, u64> = base.iter().map(|(k, v)| (*k, *v)).collect();
        assert_eq!(base, rebuilt);
        assert!(!base.same(&rebuilt));
    }

    #[test]
    fn sequential_and_reverse_fills_split_and_merge() {
        for reverse in [false, true] {
            let mut m: PMap<u32, u32> = PMap::new();
            let mut model = BTreeMap::new();
            let keys: Vec<u32> = if reverse {
                (0..50_000).rev().collect()
            } else {
                (0..50_000).collect()
            };
            for &k in &keys {
                m.insert(k, k);
                model.insert(k, k);
            }
            check(&m, &model);
            // drain from the middle out, which merges and redistributes at every level
            for &k in keys.iter().skip(10_000).take(35_000) {
                assert_eq!(m.remove(&k), model.remove(&k));
            }
            check(&m, &model);
        }
    }

    /// Sizes around the capacities of a leaf and of one and two levels of branches.
    fn level_sizes(l: usize) -> impl Iterator<Item = usize> {
        let b = BRANCH_CAP;
        [0, 1, 2]
            .into_iter()
            .chain([l / 2, l, 2 * l, l * b, l * b + l / 2, l * b * b].map(|n| n - 1))
            .chain([l / 2, l, 2 * l, l * b, l * b + l / 2, l * b * b])
            .chain([l / 2, l, 2 * l, l * b, l * b + l / 2, l * b * b].map(|n| n + 1))
    }

    #[test]
    fn a_map_built_from_sorted_entries_takes_writes() {
        for n in level_sizes(16) {
            let mut m: PMap<String, u64, 16> =
                PMap::from_sorted_iter((0..n as u64).map(|k| (format!("{k:06}"), k)));
            let mut model: BTreeMap<String, u64> =
                (0..n as u64).map(|k| (format!("{k:06}"), k)).collect();
            check(&m, &model);
            assert!(n == 0 || nodes(&m) <= 2 + 2 * n.div_ceil(16));
            let base = m.clone();
            let kept = model.clone();
            let mut rng = Rng(n as u64);
            for step in 0..500 {
                // half of the keys are new
                let k = format!("{:06}{}", rng.below(n as u64 + 2), ["", "x"][step % 2]);
                if rng.below(3) == 0 {
                    assert_eq!(m.remove(&k), model.remove(&k));
                } else {
                    *m.get_or_insert_with(k.clone(), || 9) += 1;
                    *model.entry(k).or_insert(9) += 1;
                }
            }
            check(&m, &model);
            check(&base, &kept);
        }
    }

    #[test]
    #[should_panic(expected = "the keys ascend")]
    fn a_sorted_build_refuses_an_equal_key() {
        PMap::<_, _, 16>::from_sorted_iter([(1u64, ()), (2, ()), (2, ())]);
    }

    #[test]
    #[should_panic(expected = "the keys ascend")]
    fn a_sorted_build_refuses_a_lower_key_at_the_start_of_a_leaf() {
        PMap::<_, _, 16>::from_sorted_iter((0..16u64).chain([3]).map(|k| (k, ())));
    }

    fn nodes<K, V, const L: usize>(m: &PMap<K, V, L>) -> usize {
        let mut n = 0;
        let mut stack: Vec<&Arc<Node<K, V, L>>> = m.root.iter().collect();
        while let Some(node) = stack.pop() {
            n += 1;
            if let Node::Branch(b) = &**node {
                stack.extend(&*b.children);
            }
        }
        n
    }

    #[test]
    fn the_bounds_cover_the_nodes_a_write_allocates() {
        let node = node_bound::<u64, [u64; 3], LEAF_CAP>() as u64;
        for n in level_sizes(LEAF_CAP) {
            let base: PMap<u64, [u64; 3]> =
                PMap::from_sorted_iter((0..n as u64).map(|k| (k * 2, [k; 3])));
            assert_eq!(base.retained_bytes(), nodes(&base) as u64 * (node + 16));
            let mut rng = Rng(n as u64);
            let mut m = base.clone();
            for _ in 0..200 {
                let k = rng.below(2 * n as u64 + 2);
                // every node the write leaves unshared is one it allocated
                let mut w = m.clone();
                let bound = w.mutation_cow_bound(&k, false);
                w.get_or_insert_with(k, Default::default)[0] += 1;
                assert!(unshared(&w) as u64 * node <= bound);
                // an update of a map that owns its path allocates nothing
                assert_eq!(w.mutation_cow_bound(&k, false), 0);
                let mut w = m.clone();
                let bound = w.mutation_cow_bound(&k, true);
                w.remove(&k);
                assert!(unshared(&w) as u64 * node <= bound);
                if rng.below(2) == 0 {
                    m = w;
                }
            }
        }
    }

    #[test]
    fn every_entry_is_dropped_once() {
        let value = Arc::new(());
        let mut rng = Rng(21);
        let mut m: PMap<u64, Arc<()>> =
            PMap::from_sorted_iter((0..1_000).map(|k| (k, value.clone())));
        let mut versions = Vec::new();
        for step in 0..5_000 {
            let k = rng.below(2_000);
            match rng.below(3) {
                0 => drop(m.insert(k, value.clone())),
                1 => drop(m.get_or_insert_with(k, || value.clone())),
                _ => drop(m.remove(&k)),
            }
            if step % 500 == 0 {
                versions.push(m.clone());
            }
        }
        drop(versions);
        assert_eq!(Arc::strong_count(&value), m.len() + 1);
        drop(m);
        assert_eq!(Arc::strong_count(&value), 1);
    }

    thread_local! {
        /// The clone of a [`Bomb`] that panics, counting down from one, or 0 for none.
        static FUSE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// A value that owns heap memory, as the control entries do, and whose clone panics
    /// when [`FUSE`] runs out.
    #[derive(Debug, PartialEq)]
    struct Bomb(Box<u64>);

    impl Clone for Bomb {
        fn clone(&self) -> Self {
            burn();
            Bomb(self.0.clone())
        }
    }

    /// Count down [`FUSE`], and panic when it runs out.
    fn burn() {
        FUSE.with(|f| match f.get() {
            0 => {}
            1 => {
                f.set(0);
                panic!("the clone of a bomb");
            }
            n => f.set(n - 1),
        });
    }

    /// Run `op` with the `n`th clone that burns the fuse panicking, and return whether it
    /// finished.
    fn finishes(n: usize, op: impl FnOnce()) -> bool {
        // keep the expected panics out of the test output
        static QUIET: std::sync::Once = std::sync::Once::new();
        QUIET.call_once(|| {
            let prev = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                if info.payload().downcast_ref::<&str>() != Some(&"the clone of a bomb") {
                    prev(info);
                }
            }));
        });
        FUSE.with(|f| f.set(n));
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(op)).is_ok();
        FUSE.with(|f| f.set(0));
        done
    }

    /// Run `op` on a copy of `m` that shares every node with `m`, with the `n`th clone of
    /// a value panicking, and return the copy and whether `op` finished.
    fn with_fuse(
        m: &PMap<u64, Bomb, 16>,
        n: usize,
        op: &dyn Fn(&mut PMap<u64, Bomb, 16>),
    ) -> (PMap<u64, Bomb, 16>, bool) {
        let mut w = m.clone();
        let done = finishes(n, || op(&mut w));
        (w, done)
    }

    /// A key or value that counts its live copies through its second field, and whose
    /// clone burns [`FUSE`].
    #[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
    struct Counted(u64, Arc<()>);

    impl Clone for Counted {
        fn clone(&self) -> Self {
            burn();
            Counted(self.0, self.1.clone())
        }
    }

    #[test]
    fn a_panicking_clone_drops_the_clones_before_it() {
        let live = Arc::new(());
        let entry = |k| (Counted(k, live.clone()), Counted(k, live.clone()));
        let m: PMap<Counted, Counted, 16> = PMap::from_sorted_iter((0..100).map(entry));
        let root = m.root.as_ref().expect("the map has entries");
        let Node::Branch(b) = &**root else {
            panic!("the map has two levels");
        };
        let leaf = &b.children[0];
        let held = Arc::strong_count(&live);
        let copy_branch = || drop(copy(root));
        let copy_leaf = || drop(copy(leaf));
        let remove = || drop(m.clone().remove(&Counted(3, live.clone())));
        let ops: [&dyn Fn(); 3] = [&copy_branch, &copy_leaf, &remove];
        for op in ops {
            let mut panics = 0;
            while !finishes(panics + 1, op) {
                assert_eq!(Arc::strong_count(&live), held);
                panics += 1;
            }
            assert_eq!(Arc::strong_count(&live), held);
            assert!(panics > 5, "{panics} panics");
        }
    }

    #[test]
    fn a_checked_sorted_build_stops_at_every_level() {
        use std::cell::Cell;
        let n = 20_000u64;
        // the build with its check failing at call `stop`, the calls it made, and those
        // after it had read every entry
        let build = |stop: usize| {
            let (calls, late, left) = (Cell::new(0usize), Cell::new(0usize), Cell::new(n));
            let entries = (0..n).map(|k| {
                left.set(n - k - 1);
                (k, k)
            });
            let built = PMap::<u64, u64, 2>::try_from_sorted_iter(entries, || {
                calls.set(calls.get() + 1);
                late.set(late.get() + (left.get() == 0) as usize);
                if calls.get() == stop { Err(()) } else { Ok(()) }
            });
            (built, calls.get(), late.get())
        };
        let (built, calls, late) = build(usize::MAX);
        let built = built.expect("no check failed");
        check(&built, &(0..n).map(|k| (k, k)).collect());
        assert!(calls >= nodes(&built) / CHECK_NODES);
        // each level of branches is checked at least once
        assert!(late >= depth(&built) - 1, "{late} late checks");
        for stop in 1..=calls {
            let (built, made, _) = build(stop);
            assert!(built.is_err(), "the check failed at call {stop}");
            assert_eq!(made, stop);
        }
    }

    #[test]
    fn a_checked_sorted_build_reads_at_most_256_entries_between_checks() {
        use std::cell::Cell;
        let (read, checked) = (Cell::new(0usize), Cell::new(0usize));
        let entries = (0..5000u64).map(|k| {
            // the entry that opens a leaf is read before the check of the full ones
            assert!(read.get() - checked.get() <= 256, "entry {k}");
            read.set(read.get() + 1);
            (k, k)
        });
        PMap::<u64, u64, 16>::try_from_sorted_iter(entries, || {
            checked.set(read.get());
            Ok::<(), Infallible>(())
        })
        .unwrap();
        assert_eq!(read.get(), 5000);
    }

    #[test]
    fn the_node_bound_is_the_size_of_the_shared_allocation() {
        // only its layout is used
        #[allow(dead_code)]
        #[repr(align(64))]
        struct Wide(u8);
        fn shared<K, V, const L: usize>() -> usize {
            // the counts and the value of an `Arc`, laid out in order
            let counts = std::alloc::Layout::new::<[usize; 2]>();
            let node = std::alloc::Layout::new::<Node<K, V, L>>();
            counts
                .extend(node)
                .expect("a small layout")
                .0
                .pad_to_align()
                .size()
        }
        assert_eq!(
            node_bound::<u64, [u64; 3], 32>(),
            shared::<u64, [u64; 3], 32>()
        );
        assert_eq!(
            node_bound::<Box<[u8]>, Arc<[u8]>, 16>(),
            shared::<Box<[u8]>, Arc<[u8]>, 16>()
        );
        assert_eq!(node_bound::<u64, Wide, 2>(), shared::<u64, Wide, 2>());
        assert!(node_bound::<u64, Wide, 2>() > 16 + size_of::<Node<u64, Wide, 2>>());
    }

    #[test]
    fn a_panicking_value_clone_leaves_the_map_as_it_was() {
        let mut rng = Rng(7);
        let mut m: PMap<u64, Bomb, 16> = PMap::new();
        let mut model: BTreeMap<u64, Bomb> = BTreeMap::new();
        let (mut panics, mut deepest, mut peak) = (0, 0, 0);
        for step in 0..1_500u64 {
            // fill the map over three levels, then drain it by removing keys it holds,
            // which merges and redistributes the nodes of a shared tree
            let drain = step >= 900;
            // 0 inserts, 1 updates, 2 updates or inserts and 3 removes
            let kind = match rng.below(10) {
                x if x < if drain { 1 } else { 6 } => 0,
                6 => 1,
                7 => 2,
                _ => 3,
            };
            let k = match model.len() as u64 {
                n if drain && kind == 3 && n > 0 => {
                    *model.keys().nth(rng.below(n) as usize).expect("a held key")
                }
                _ => rng.below(1_000),
            };
            let op = move |w: &mut PMap<u64, Bomb, 16>| match kind {
                0 => {
                    w.insert(k, Bomb(Box::new(step)));
                }
                1 => {
                    if let Some(v) = w.get_mut(&k) {
                        *v.0 += 1;
                    }
                }
                2 => *w.get_or_insert_with(k, || Bomb(Box::new(0))).0 += 1,
                _ => {
                    w.remove(&k);
                }
            };
            let mut after = model.clone();
            match kind {
                0 => {
                    after.insert(k, Bomb(Box::new(step)));
                }
                1 => {
                    if let Some(v) = after.get_mut(&k) {
                        *v.0 += 1;
                    }
                }
                2 => *after.entry(k).or_insert_with(|| Bomb(Box::new(0))).0 += 1,
                _ => {
                    after.remove(&k);
                }
            }
            // every clone the write makes, in turn, until it finishes
            for n in 1.. {
                let (w, done) = with_fuse(&m, n, &op);
                check(&m, &model);
                if done {
                    check(&w, &after);
                    m = w;
                    break;
                }
                panics += 1;
                check(&w, &model);
            }
            model = after;
            deepest = deepest.max(depth(&m));
            peak = peak.max(model.len());
        }
        assert!(deepest >= 3, "the tree reached {deepest} levels");
        let left = model.len();
        assert!(2 * left < peak, "{left} of {peak} entries are left");
        assert!(panics > 1_000, "{panics} panics");
    }
}
