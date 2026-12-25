//! Sorting new facts into a run and merging the sorted runs of an order into one. The key
//! of a fact is read once into a buffer of keyed entries, so the sort or merge
//! itself compares buffered keys, and the run is built from the sorted entries without
//! reading the keys again. An order sorts by key and then id, which is the order of the
//! entries. The ids of new facts ascend, so a sort by key that keeps the order of equal
//! keys sorts them by key and then id: a large batch on few threads sorts by least
//! significant digit, in one pass per digit of eleven bits in which its keys differ, and
//! other batches sort by comparison, in parallel. Two runs merge in one pass, and more are
//! sorted, which happens only when a compaction takes a tail of small runs. Every buffer
//! is made at the size [`sort_bytes`] or [`merge_bytes`] charges for and never grows.
//!
//! An entry takes 16 bytes, or 8 when the keys come from packed rows
//! ([`super::rows`]), whose terms fit 32 bits that order as the terms do ([`Narrow`]).
//! The caller says which with `narrow`, and both give the same run.

use super::rows;
use super::run::Run;
use crate::budget::{BudgetFailure, Meter};
use rayon::prelude::*;

/// Batches smaller than this are sorted on the calling thread.
const PAR_MIN: usize = 1 << 14;

/// Batches of this size or more sort by digits when the pool has at most
/// [`RADIX_THREADS`] threads: a pass per digit over the entries costs less than a
/// comparison sort of them on one thread, and more threads sort by comparison in parallel.
const RADIX_MIN: usize = 1 << 16;
const RADIX_THREADS: usize = 3;

/// The bits of a digit: a pass counts into 2,048 buckets.
const DIGIT: u32 = 11;
const BUCKETS: usize = 1 << DIGIT;

/// A fact's key and its id, which sort by key and then id.
trait Entry: Copy + Ord + Default + Send + Sync {
    fn new(key: u64, id: u32) -> Self;
    /// A number that orders as the key does, and that a sort by digits reads.
    fn rank(self) -> u64;
    fn key(self) -> u64;
    fn id(self) -> u32;

    #[inline]
    fn pair(self) -> (u64, u32) {
        (self.key(), self.id())
    }
}

/// An entry of any key, in 16 bytes.
type Wide = (u64, u32);

impl Entry for Wide {
    #[inline]
    fn new(key: u64, id: u32) -> Self {
        (key, id)
    }

    #[inline]
    fn rank(self) -> u64 {
        self.0
    }

    #[inline]
    fn key(self) -> u64 {
        self.0
    }

    #[inline]
    fn id(self) -> u32 {
        self.1
    }
}

/// An entry of a packed row's key, in 8 bytes: the key's 32 bits above the id, so that
/// comparing the number compares the key and then the id.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Narrow(u64);

impl Entry for Narrow {
    #[inline]
    fn new(key: u64, id: u32) -> Self {
        Narrow((u64::from(rows::narrow(key)) << 32) | u64::from(id))
    }

    #[inline]
    fn rank(self) -> u64 {
        self.0 >> 32
    }

    #[inline]
    fn key(self) -> u64 {
        rows::widen((self.0 >> 32) as u32)
    }

    #[inline]
    fn id(self) -> u32 {
        self.0 as u32
    }
}

/// The ids of a batch, ascending: an interval, or a list of them.
#[derive(Clone, Copy)]
pub(crate) enum Batch<'a> {
    /// the ids `[lo, hi)`, none when `lo >= hi`
    Range(u32, u32),
    Ids(&'a [u32]),
}

impl Batch<'_> {
    #[inline]
    pub fn len(&self) -> usize {
        match *self {
            Batch::Range(lo, hi) => hi.saturating_sub(lo) as usize,
            Batch::Ids(s) => s.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Id `i` in order, of the first [`len`](Self::len).
    #[inline]
    pub fn get(&self, i: usize) -> u32 {
        match *self {
            Batch::Range(lo, _) => lo + i as u32,
            Batch::Ids(s) => s[i],
        }
    }

    /// The interval the ids fill, if they fill one.
    pub fn contiguous(&self) -> Option<(u32, u32)> {
        match *self {
            Batch::Range(lo, hi) => (lo < hi).then_some((lo, hi)),
            Batch::Ids(s) => {
                let (&lo, &last) = (s.first()?, s.last()?);
                ((last - lo) as usize == s.len() - 1).then_some((lo, last + 1))
            }
        }
    }

    /// Take the first id off the batch.
    #[inline]
    pub fn pop_front(&mut self) -> Option<u32> {
        match self {
            Batch::Range(lo, hi) => (lo < hi).then(|| {
                *lo += 1;
                *lo - 1
            }),
            Batch::Ids(s) => {
                let (&first, rest) = s.split_first()?;
                *s = rest;
                Some(first)
            }
        }
    }

    pub fn extend_into(&self, out: &mut Vec<u32>) {
        match *self {
            Batch::Range(lo, hi) => out.extend(lo..hi),
            Batch::Ids(s) => out.extend_from_slice(s),
        }
    }
}

/// Whether a batch of `n` new facts sorts by digits.
fn by_digits(n: usize) -> bool {
    n >= RADIX_MIN && rayon::current_num_threads() <= RADIX_THREADS
}

/// The heap of the buffers a sort of `n` new facts holds at once, besides the run it
/// builds: the keyed entries, and for a sort by digits a second buffer of them and the
/// counts of a pass.
pub(crate) fn sort_bytes(n: usize, narrow: bool) -> usize {
    let e = merge_bytes(n, narrow);
    if by_digits(n) {
        2 * e + BUCKETS * size_of::<usize>()
    } else {
        e
    }
}

/// The heap of the buffers a merge of runs with `n` entries in all holds at once, besides
/// the run it builds: the keyed entries. A merge never sorts by digits, since the ids of
/// several runs do not ascend.
pub(crate) fn merge_bytes(n: usize, narrow: bool) -> usize {
    n * if narrow {
        size_of::<Narrow>()
    } else {
        size_of::<Wide>()
    }
}

/// The ids keyed, in their order, in a buffer of exactly their number.
fn keyed<E: Entry>(ids: Batch<'_>, key: &(impl Fn(u32) -> u64 + Sync)) -> Vec<E> {
    let f = |i: usize| {
        let id = ids.get(i);
        E::new(key(id), id)
    };
    let mut e: Vec<E> = Vec::with_capacity(ids.len());
    if ids.len() >= PAR_MIN {
        (0..ids.len())
            .into_par_iter()
            .map(f)
            .collect_into_vec(&mut e);
    } else {
        e.extend((0..ids.len()).map(f));
    }
    e
}

fn sort<E: Entry>(e: &mut [E]) {
    if e.len() >= PAR_MIN {
        e.par_sort_unstable();
    } else {
        e.sort_unstable();
    }
}

/// Split a large run by its highest differing byte. Each bucket can
/// finish independently. Distribution swaps equal keys too, so the final
/// comparison includes the full key and fact ID. The two fixed directories
/// live on the stack and the run needs no additional heap admission.
fn parallel_radix<E: Entry>(e: &mut [E]) {
    const BINS: usize = 256;
    let first = e[0].rank();
    let differ = e
        .par_iter()
        .with_min_len(PAR_MIN)
        .map(|x| x.rank() ^ first)
        .reduce(|| 0, |a, b| a | b);
    if differ == 0 {
        // Incoming IDs already ascend.
        return;
    }
    let shift = (63 - differ.leading_zeros()) & !7;
    let bucket = |x: E| ((x.rank() >> shift) & 255) as usize;
    let mut end = [0usize; BINS];
    for &x in e.iter() {
        end[bucket(x)] += 1;
    }
    // A skewed top byte leaves almost all the work in one bucket.
    if *end.iter().max().unwrap() > e.len() / 2 {
        return sort(e);
    }
    let mut next = [0usize; BINS];
    let mut offset = 0;
    for (start, count) in next.iter_mut().zip(&mut end) {
        *start = offset;
        offset += *count;
        *count = offset;
    }
    for b in 0..BINS {
        while next[b] < end[b] {
            let target = bucket(e[next[b]]);
            e.swap(next[b], next[target]);
            next[target] += 1;
        }
    }
    fn finish<E: Entry>(entries: &mut [E], ends: &[usize], start: usize) {
        if ends.len() == 1 || entries.len() < PAR_MIN {
            return sort(entries);
        }
        let mid = ends.len() / 2;
        let split = ends[mid - 1];
        let (left, right) = entries.split_at_mut(split - start);
        rayon::join(
            || finish(left, &ends[..mid], start),
            || finish(right, &ends[mid..], split),
        );
    }
    finish(e, &end, 0);
}

/// Sort entries whose ids ascend by key, and so by key and then id, by least significant
/// digit: a counting pass per digit in which the keys differ, between the entries and a
/// second buffer of their size.
fn digit_sorted<E: Entry>(e: Vec<E>) -> Vec<E> {
    let Some(first) = e.first().map(|x| x.rank()) else {
        return e;
    };
    let differ = e.iter().fold(0u64, |d, x| d | (x.rank() ^ first));
    let mut src = e;
    let mut dst: Vec<E> = Vec::with_capacity(src.len());
    let mask = (BUCKETS - 1) as u64;
    for shift in (0..u64::BITS).step_by(DIGIT as usize) {
        if (differ >> shift) & mask == 0 {
            continue;
        }
        if dst.is_empty() {
            dst.resize(src.len(), E::default());
        }
        let digit = |x: &E| ((x.rank() >> shift) & mask) as usize;
        let mut at = vec![0usize; BUCKETS];
        for x in &src {
            at[digit(x)] += 1;
        }
        let mut sum = 0;
        for c in &mut at {
            let n = *c;
            *c = sum;
            sum += n;
        }
        for &x in &src {
            let b = digit(&x);
            dst[at[b]] = x;
            at[b] += 1;
        }
        std::mem::swap(&mut src, &mut dst);
    }
    src
}

/// The entries of `ids`, which ascend, sorted by key and then id.
fn sorted_entries<E: Entry>(ids: Batch<'_>, key: &(impl Fn(u32) -> u64 + Sync)) -> Vec<E> {
    debug_assert!(
        !matches!(ids, Batch::Ids(s) if !s.is_sorted()),
        "a batch's ids ascend"
    );
    let mut e: Vec<E> = keyed(ids, key);
    // Ordered closure batches and constant type columns already have
    // ascending ids within each key. Stop at the first inversion.
    if e.is_sorted() {
        return e;
    }
    if by_digits(e.len()) {
        e = digit_sorted(e);
    } else if e.len() >= 4 * RADIX_MIN {
        parallel_radix(&mut e);
    } else {
        sort(&mut e);
    }
    e
}

/// The distinct keys of sorted entries for which `fresh` holds, in parallel for many.
fn count_fresh<E: Entry>(e: &[E], fresh: &(impl Fn(u64) -> bool + Sync)) -> usize {
    let first = |i: usize| i == 0 || e[i - 1].rank() != e[i].rank();
    if e.len() >= PAR_MIN {
        (0..e.len())
            .into_par_iter()
            .with_min_len(PAR_MIN)
            .filter(|&i| first(i) && fresh(e[i].key()))
            .count()
    } else {
        (0..e.len())
            .filter(|&i| first(i) && fresh(e[i].key()))
            .count()
    }
}

/// The run of `ids`, which ascend, sorted by `key` and then id, and the number of its
/// distinct keys for which `fresh` holds, or of all of them when `all_fresh`: the
/// entries are keyed once and sorted, and the run is built from them. With `narrow`, every
/// key is that of a packed row.
pub(crate) fn sorted(
    ids: Batch<'_>,
    key: &(impl Fn(u32) -> u64 + Sync),
    narrow: bool,
    all_fresh: bool,
    fresh: &(impl Fn(u64) -> bool + Sync),
) -> (Run, usize) {
    if narrow {
        sorted_in::<Narrow>(ids, key, all_fresh, fresh)
    } else {
        sorted_in::<Wide>(ids, key, all_fresh, fresh)
    }
}

fn sorted_in<E: Entry>(
    ids: Batch<'_>,
    key: &(impl Fn(u32) -> u64 + Sync),
    all_fresh: bool,
    fresh: &(impl Fn(u64) -> bool + Sync),
) -> (Run, usize) {
    let e: Vec<E> = sorted_entries(ids, key);
    if all_fresh {
        return Run::from_sorted_counting(e.iter().map(|x| x.pair()));
    }
    let n = count_fresh(&e, fresh);
    (Run::from_sorted(e.iter().map(|x| x.pair())), n)
}

/// Each key of sorted entries once, with whether `keep` accepts an id that has it.
fn key_groups<'a, E: Entry>(
    e: &'a [E],
    keep: &'a impl Fn(u32) -> bool,
) -> impl Iterator<Item = (u64, bool)> + 'a {
    let mut i = 0;
    std::iter::from_fn(move || {
        let k = e.get(i)?.key();
        let mut live = false;
        while i < e.len() && e[i].key() == k {
            live |= keep(e[i].id());
            i += 1;
        }
        Some((k, live))
    })
}

/// The run of the ids among `ids`, which ascend, that `keep` accepts, sorted by `key`
/// and then id, with the distinct keys of all of `ids` and those of them that only
/// refused ids have, sorted, in a list charged to `m` before it is made. The entries of
/// all of `ids` are sorted, so the sort's buffers are those of `ids.len()` entries.
pub(crate) fn sorted_live(
    ids: Batch<'_>,
    key: &(impl Fn(u32) -> u64 + Sync),
    narrow: bool,
    keep: &(impl Fn(u32) -> bool + Sync),
    m: &mut Meter<'_>,
) -> Result<(Run, usize, Vec<u64>), BudgetFailure> {
    if narrow {
        sorted_live_in::<Narrow>(ids, key, keep, m)
    } else {
        sorted_live_in::<Wide>(ids, key, keep, m)
    }
}

fn sorted_live_in<E: Entry>(
    ids: Batch<'_>,
    key: &(impl Fn(u32) -> u64 + Sync),
    keep: &(impl Fn(u32) -> bool + Sync),
    m: &mut Meter<'_>,
) -> Result<(Run, usize, Vec<u64>), BudgetFailure> {
    let mut e: Vec<E> = sorted_entries(ids, key);
    let (keys, dead) =
        key_groups(&e, keep).fold((0, 0), |(n, d), (_, live)| (n + 1, d + usize::from(!live)));
    m.add(dead * size_of::<u64>())?;
    let mut ghosts = Vec::with_capacity(dead);
    ghosts.extend(key_groups(&e, keep).filter(|g| !g.1).map(|g| g.0));
    e.retain(|x| keep(x.id()));
    Ok((Run::from_sorted(e.iter().map(|x| x.pair())), keys, ghosts))
}

/// The keys of the ids of `runs` that `keep` refuses, `dropped` of them, sorted and
/// without repeats, in a list of capacity `dropped`.
pub(crate) fn dropped_keys(
    runs: &[Run],
    key: &impl Fn(u32) -> u64,
    keep: &impl Fn(u32) -> bool,
    dropped: usize,
) -> Vec<u64> {
    let mut k: Vec<u64> = Vec::with_capacity(dropped);
    for r in runs {
        k.extend(r.ids().iter().copied().filter(|&id| !keep(id)).map(key));
    }
    debug_assert_eq!(k.len(), dropped);
    k.sort_unstable();
    k.dedup();
    k
}

/// The runs merged into one, without the ids `keep` refuses.
pub(crate) fn merged(
    runs: &[Run],
    key: &(impl Fn(u32) -> u64 + Sync),
    narrow: bool,
    keep: &(impl Fn(u32) -> bool + Sync),
) -> Run {
    if narrow {
        merged_in::<Narrow>(runs, key, keep)
    } else {
        merged_in::<Wide>(runs, key, keep)
    }
}

fn merged_in<E: Entry>(
    runs: &[Run],
    key: &(impl Fn(u32) -> u64 + Sync),
    keep: &(impl Fn(u32) -> bool + Sync),
) -> Run {
    let kept = |r: &Run| -> Vec<E> {
        let mut e: Vec<E> = keyed(Batch::Ids(r.ids()), key);
        e.retain(|x| keep(x.id()));
        e
    };
    match runs {
        [] => Run::from_sorted(std::iter::empty()),
        [r] => Run::from_sorted(kept(r).into_iter().map(E::pair)),
        [a, b] => {
            let (a, b) = (kept(a), kept(b));
            Run::from_sorted(
                Merge {
                    a: &a,
                    b: &b,
                    i: 0,
                    j: 0,
                }
                .map(E::pair),
            )
        }
        many => {
            let total: usize = many.iter().map(Run::len).sum();
            let mut all: Vec<E> = Vec::with_capacity(total);
            for r in many {
                all.extend(
                    r.ids()
                        .iter()
                        .filter(|&&id| keep(id))
                        .map(|&id| E::new(key(id), id)),
                );
            }
            sort(&mut all);
            Run::from_sorted(all.into_iter().map(E::pair))
        }
    }
}

/// The entries of two sorted buffers, in order.
struct Merge<'a, E> {
    a: &'a [E],
    b: &'a [E],
    i: usize,
    j: usize,
}

impl<E: Entry> Iterator for Merge<'_, E> {
    type Item = E;

    #[inline]
    fn next(&mut self) -> Option<E> {
        let (a, b) = (self.a.get(self.i), self.b.get(self.j));
        let out = match (a, b) {
            (Some(&x), Some(&y)) if x <= y => {
                self.i += 1;
                Some(x)
            }
            (Some(&x), None) => {
                self.i += 1;
                Some(x)
            }
            (_, Some(&y)) => {
                self.j += 1;
                Some(y)
            }
            (None, None) => None,
        };
        #[cfg(test)]
        if out.is_some() {
            super::bump_order_prep(|p| p.merge_emitted += 1);
        }
        out
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.a.len() - self.i + self.b.len() - self.j;
        (n, Some(n))
    }
}

impl<E: Entry> ExactSizeIterator for Merge<'_, E> {}

fn keyed_controlled<E: Entry>(
    ids: Batch<'_>,
    key: &(impl Fn(u32) -> u64 + Sync),
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Vec<E>> {
    check()?;
    let mut e: Vec<E> = Vec::with_capacity(ids.len());
    for i in 0..ids.len() {
        if i & 0x3FF == 0 {
            check()?;
        }
        let id = ids.get(i);
        e.push(E::new(key(id), id));
    }
    Ok(e)
}

fn sift_down<T: Ord>(slice: &mut [T], mut root: usize, end: usize) {
    loop {
        let left = root * 2 + 1;
        if left >= end {
            break;
        }
        let mut child = left;
        if left + 1 < end && slice[left + 1] > slice[left] {
            child = left + 1;
        }
        if slice[root] < slice[child] {
            slice.swap(root, child);
            root = child;
        } else {
            break;
        }
    }
}

fn heapsort_controlled<T: Ord>(
    slice: &mut [T],
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let n = slice.len();
    if n < 2 {
        return Ok(());
    }
    for (tick, start) in (0..n / 2).rev().enumerate() {
        if tick & 0xFF == 0 {
            check()?;
        }
        sift_down(slice, start, n);
    }
    for (tick, end) in (1..n).rev().enumerate() {
        if tick & 0xFF == 0 {
            check()?;
        }
        slice.swap(0, end);
        sift_down(slice, 0, end);
    }
    Ok(())
}

/// Zero-allocation in-place 3-way introsort polling `check` throughout partitioning and
/// depth-limited heapsort fallback so large preparation sorts respond promptly to cancellation.
fn sort_controlled<T: Ord>(
    slice: &mut [T],
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    const LEAF: usize = 256;
    if slice.len() <= LEAF {
        check()?;
        slice.sort_unstable();
        return Ok(());
    }
    let max_depth = (usize::BITS - slice.len().leading_zeros()) * 2;
    let mut stack = [(0usize, 0usize, 0u32); 128];
    let mut top = 1usize;
    stack[0] = (0, slice.len(), max_depth);
    while top > 0 {
        top -= 1;
        let (lo, hi, depth) = stack[top];
        check()?;
        let len = hi - lo;
        if len <= LEAF {
            slice[lo..hi].sort_unstable();
            #[cfg(test)]
            super::bump_order_prep(|p| {
                if p.in_batch_sort {
                    p.sort_compared += len;
                }
            });
            continue;
        }
        if depth == 0 {
            heapsort_controlled(&mut slice[lo..hi], check)?;
            continue;
        }
        let mid = lo + len / 2;
        if slice[mid] < slice[lo] {
            slice.swap(lo, mid);
        }
        if slice[hi - 1] < slice[lo] {
            slice.swap(lo, hi - 1);
        }
        if slice[mid] < slice[hi - 1] {
            slice.swap(mid, hi - 1);
        }
        let mut lt = lo;
        let mut i = lo;
        let mut gt = hi - 1;
        let mut ticks = 0usize;
        while i < gt {
            if ticks & 0x3FF == 0 {
                check()?;
            }
            ticks += 1;
            #[cfg(test)]
            super::bump_order_prep(|p| {
                if p.in_batch_sort {
                    p.sort_compared += 1;
                }
            });
            match slice[i].cmp(&slice[hi - 1]) {
                std::cmp::Ordering::Less => {
                    slice.swap(lt, i);
                    lt += 1;
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    gt -= 1;
                    slice.swap(i, gt);
                }
                std::cmp::Ordering::Equal => {
                    i += 1;
                }
            }
        }
        slice.swap(gt, hi - 1);
        let left = (lo, lt);
        let right = (gt + 1, hi);
        if left.1 - left.0 >= right.1 - right.0 {
            if left.1 - left.0 > 1 {
                stack[top] = (left.0, left.1, depth - 1);
                top += 1;
            }
            if right.1 - right.0 > 1 {
                stack[top] = (right.0, right.1, depth - 1);
                top += 1;
            }
        } else {
            if right.1 - right.0 > 1 {
                stack[top] = (right.0, right.1, depth - 1);
                top += 1;
            }
            if left.1 - left.0 > 1 {
                stack[top] = (left.0, left.1, depth - 1);
                top += 1;
            }
        }
    }
    Ok(())
}

fn digit_sorted_controlled<E: Entry>(
    e: Vec<E>,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Vec<E>> {
    let Some(first) = e.first().map(|x| x.rank()) else {
        return Ok(e);
    };
    let mut differ = 0u64;
    for (i, x) in e.iter().enumerate() {
        if i & 0x3FF == 0 {
            check()?;
        }
        differ |= x.rank() ^ first;
    }
    let mut src = e;
    let mut dst: Vec<E> = Vec::with_capacity(src.len());
    let mask = (BUCKETS - 1) as u64;
    for shift in (0..u64::BITS).step_by(DIGIT as usize) {
        check()?;
        if (differ >> shift) & mask == 0 {
            continue;
        }
        if dst.is_empty() {
            dst.resize(src.len(), E::default());
        }
        let digit = |x: &E| ((x.rank() >> shift) & mask) as usize;
        let mut at = vec![0usize; BUCKETS];
        for (i, x) in src.iter().enumerate() {
            if i & 0x3FF == 0 {
                check()?;
            }
            at[digit(x)] += 1;
        }
        let mut sum = 0;
        for c in &mut at {
            let n = *c;
            *c = sum;
            sum += n;
        }
        for (i, &x) in src.iter().enumerate() {
            if i & 0x3FF == 0 {
                check()?;
            }
            let b = digit(&x);
            dst[at[b]] = x;
            at[b] += 1;
            #[cfg(test)]
            super::bump_order_prep(|p| {
                if p.in_batch_sort {
                    p.sort_compared += 1;
                }
            });
        }
        std::mem::swap(&mut src, &mut dst);
    }
    Ok(src)
}

/// [`sorted`] polling `check` periodically across keying, sorting, fresh counting, and run
/// construction.
pub(crate) fn sorted_controlled(
    ids: Batch<'_>,
    key: &(impl Fn(u32) -> u64 + Sync),
    narrow: bool,
    all_fresh: bool,
    fresh: &(impl Fn(u64) -> bool + Sync),
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<(Run, usize)> {
    if narrow {
        sorted_controlled_in::<Narrow>(ids, key, all_fresh, fresh, check)
    } else {
        sorted_controlled_in::<Wide>(ids, key, all_fresh, fresh, check)
    }
}

fn sorted_controlled_in<E: Entry>(
    ids: Batch<'_>,
    key: &(impl Fn(u32) -> u64 + Sync),
    all_fresh: bool,
    fresh: &(impl Fn(u64) -> bool + Sync),
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<(Run, usize)> {
    debug_assert!(
        !matches!(ids, Batch::Ids(s) if !s.is_sorted()),
        "a batch's ids ascend"
    );
    let mut e: Vec<E> = keyed_controlled(ids, key, check)?;
    {
        #[cfg(test)]
        struct BatchSortGuard;
        #[cfg(test)]
        impl Drop for BatchSortGuard {
            fn drop(&mut self) {
                super::bump_order_prep(|p| p.in_batch_sort = false);
            }
        }
        #[cfg(test)]
        let _guard = {
            super::bump_order_prep(|p| p.in_batch_sort = true);
            BatchSortGuard
        };
        if by_digits(e.len()) {
            e = digit_sorted_controlled(e, check)?;
        } else {
            sort_controlled(&mut e, check)?;
        }
    }
    if all_fresh {
        return Run::from_sorted_counting_controlled(e.iter().map(|x| x.pair()), check);
    }
    let mut n = 0usize;
    for i in 0..e.len() {
        if i & 0x3FF == 0 {
            check()?;
        }
        if (i == 0 || e[i - 1].rank() != e[i].rank()) && fresh(e[i].key()) {
            n += 1;
        }
    }
    let run = Run::from_sorted_controlled(e.iter().map(|x| x.pair()), check)?;
    Ok((run, n))
}

/// [`dropped_keys`] polling `check` periodically across collection and sorting.
pub(crate) fn dropped_keys_controlled(
    runs: &[Run],
    key: &impl Fn(u32) -> u64,
    keep: &impl Fn(u32) -> bool,
    dropped: usize,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Vec<u64>> {
    let mut k: Vec<u64> = Vec::with_capacity(dropped);
    let mut ticks = 0usize;
    for r in runs {
        for &id in r.ids() {
            if ticks & 0x3FF == 0 {
                check()?;
            }
            ticks += 1;
            if !keep(id) {
                k.push(key(id));
            }
        }
    }
    debug_assert_eq!(k.len(), dropped);
    sort_controlled(&mut k, check)?;
    let mut write = 0usize;
    for read in 0..k.len() {
        if read & 0x3FF == 0 {
            check()?;
        }
        if write == 0 || k[read] != k[write - 1] {
            k[write] = k[read];
            write += 1;
        }
    }
    k.truncate(write);
    Ok(k)
}

/// [`merged`] polling `check` periodically across filtering, sorting/merging, and run
/// construction.
pub(crate) fn merged_controlled(
    runs: &[Run],
    key: &(impl Fn(u32) -> u64 + Sync),
    narrow: bool,
    keep: &(impl Fn(u32) -> bool + Sync),
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Run> {
    if narrow {
        merged_controlled_in::<Narrow>(runs, key, keep, check)
    } else {
        merged_controlled_in::<Wide>(runs, key, keep, check)
    }
}

fn merged_controlled_in<E: Entry>(
    runs: &[Run],
    key: &(impl Fn(u32) -> u64 + Sync),
    keep: &(impl Fn(u32) -> bool + Sync),
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Run> {
    let kept = |r: &Run, check: &mut dyn FnMut() -> anyhow::Result<()>| -> anyhow::Result<Vec<E>> {
        check()?;
        let mut e: Vec<E> = Vec::with_capacity(r.len());
        for (i, &id) in r.ids().iter().enumerate() {
            if i & 0x3FF == 0 {
                check()?;
            }
            if keep(id) {
                e.push(E::new(key(id), id));
            }
        }
        Ok(e)
    };
    match runs {
        [] => Run::from_sorted_controlled(std::iter::empty(), check),
        [r] => {
            let e = kept(r, check)?;
            Run::from_sorted_controlled(e.into_iter().map(E::pair), check)
        }
        [a, b] => {
            let a = kept(a, check)?;
            let b = kept(b, check)?;
            Run::from_sorted_controlled(
                Merge {
                    a: &a,
                    b: &b,
                    i: 0,
                    j: 0,
                }
                .map(E::pair),
                check,
            )
        }
        many => {
            let total: usize = many.iter().map(Run::len).sum();
            let mut all: Vec<E> = Vec::with_capacity(total);
            let mut ticks = 0usize;
            for r in many {
                for &id in r.ids() {
                    if ticks & 0x3FF == 0 {
                        check()?;
                    }
                    ticks += 1;
                    if keep(id) {
                        all.push(E::new(key(id), id));
                    }
                }
            }
            sort_controlled(&mut all, check)?;
            Run::from_sorted_controlled(all.into_iter().map(E::pair), check)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_equal_a_sort() {
        let keys: Vec<u64> = (0..300u32).map(|i| (i as u64 * 7919) % 50).collect();
        let key = |id: u32| keys[id as usize];
        let mut runs = Vec::new();
        for r in [0..100u32, 100..130, 130..300] {
            let ids: Vec<u32> = r.collect();
            runs.push(sorted(Batch::Ids(&ids), &key, false, true, &|_| true).0);
        }
        let keep = |id: u32| !id.is_multiple_of(11);
        let want = {
            let ids: Vec<u32> = (0..300).filter(|&id| keep(id)).collect();
            sorted(Batch::Ids(&ids), &key, false, true, &|_| true).0
        };
        assert_eq!(merged(&runs, &key, false, &keep).ids(), want.ids());
        // a new order counts the keys as it builds the run, and the probe counts the same
        let ids: Vec<u32> = (0..300).collect();
        assert_eq!(sorted(Batch::Ids(&ids), &key, false, true, &|_| true).1, 50);
        assert_eq!(
            sorted(Batch::Ids(&ids), &key, false, false, &|_| true).1,
            50
        );
        assert_eq!(
            sorted(Batch::Ids(&ids), &key, false, false, &|k| k < 10).1,
            10
        );
        let two = {
            let ids: Vec<u32> = (0..130).filter(|&id| keep(id)).collect();
            sorted(Batch::Ids(&ids), &key, false, true, &|_| true).0
        };
        let m = merged(&runs[..2], &key, false, &keep);
        assert_eq!(m.ids(), two.ids());
        assert_eq!(merged(&runs[..1], &key, false, &|_| true).len(), 100);
        assert_eq!(merged(&[], &key, false, &keep).len(), 0);
        // the entries sort by key and then id
        let ids = want.ids();
        assert!(
            ids.windows(2)
                .all(|w| (key(w[0]), w[0]) < (key(w[1]), w[1]))
        );
    }

    #[test]
    fn parallel_radix_preserves_full_keys_and_fact_order() {
        for shift in [0, 24, 56] {
            let mut entries: Vec<_> = (0..100_000u32)
                .map(|i| {
                    let byte = u64::from(i.wrapping_mul(37) % 256);
                    ((byte << shift) | u64::from(i % 3), i)
                })
                .collect();
            let mut expected = entries.clone();
            expected.sort_unstable();
            parallel_radix(&mut entries);
            assert_eq!(entries, expected);
        }
    }

    /// A sort by digits equals the comparison sort, over keys that differ in few digits,
    /// in every digit, or not at all, and its second buffer is all it allocates.
    #[test]
    fn digits_sort_like_comparisons() {
        let n = RADIX_MIN;
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for (lo, hi) in [(0u64, 1 << 20), (0, u64::MAX), (1 << 40, (1 << 40) + 1000)] {
            let keys: Vec<u64> = (0..n).map(|_| lo + next() % (hi - lo)).collect();
            let mut e: Vec<Wide> = Vec::with_capacity(n);
            e.extend(keys.iter().enumerate().map(|(i, &k)| (k, i as u32)));
            let mut want = e.clone();
            want.sort_unstable();
            let (got, peak) = crate::alloc_probe::peak_of(|| digit_sorted(e));
            assert_eq!(got, want);
            assert!(
                peak <= n * size_of::<Wide>() + BUCKETS * size_of::<usize>(),
                "peak {peak}"
            );
        }
        let same: Vec<Wide> = (0..n as u32).map(|i| (7, i)).collect();
        assert_eq!(digit_sorted(same.clone()), same);
        assert!(digit_sorted::<Wide>(Vec::new()).is_empty());
    }

    /// The buffers of a sort and of a merge hold what [`sort_bytes`] and [`merge_bytes`]
    /// charge for, besides the run. The batches stay under [`PAR_MIN`]: the parallel path
    /// makes the same buffers, and the probe would also count the pool's jobs the calling
    /// thread runs while it waits, which are not the sort's.
    #[test]
    fn buffers_fit_the_charge() {
        let n = PAR_MIN / 2;
        let ids: Vec<u32> = (0..n as u32).collect();
        let key = |id: u32| (id as u64 * 2_654_435_761) % 1000;
        let (run, peak) = crate::alloc_probe::peak_of(|| {
            sorted(Batch::Ids(&ids), &key, false, true, &|_| true).0
        });
        assert!(
            peak <= sort_bytes(ids.len(), false) + Run::bytes_for(ids.len()),
            "sort peak {peak}"
        );
        let b = sorted(
            Batch::Range(n as u32, 2 * n as u32),
            &key,
            false,
            true,
            &|_| true,
        )
        .0;
        let runs = [run, b];
        let total = runs[0].len() + runs[1].len();
        let (_, peak) = crate::alloc_probe::peak_of(|| merged(&runs, &key, false, &|_| true));
        assert!(
            peak <= merge_bytes(total, false) + Run::bytes_for(total),
            "merge peak {peak}"
        );
        // a merge of runs over the digit threshold is charged its keyed entries alone, on
        // any number of threads
        assert_eq!(merge_bytes(RADIX_MIN, false), RADIX_MIN * size_of::<Wide>());
        for narrow in [false, true] {
            assert!(sort_bytes(RADIX_MIN, narrow) >= merge_bytes(RADIX_MIN, narrow));
        }
    }

    /// Terms that fit a packed row, over every tag and with repeats.
    fn packed_key(id: u32) -> u64 {
        let x = id.wrapping_mul(0x9E37_79B1);
        (u64::from(x >> 28) << 60) | (u64::from(x % 5000) << 8)
    }

    /// Entries of 8 bytes order as entries of 16 do and give back their key and id.
    #[test]
    fn narrow_entries_order_as_wide_ones() {
        let edge = [0, 1, (1 << 28) - 1];
        let mut keys: Vec<u64> = (0..16u64)
            .flat_map(|tag| edge.map(|x| (tag << 60) | x))
            .collect();
        keys.extend((0..100).map(packed_key));
        let pairs: Vec<Wide> = keys
            .iter()
            .flat_map(|&k| [0, 7, u32::MAX].map(|id| (k, id)))
            .collect();
        for &(ka, ia) in &pairs {
            let a = Narrow::new(ka, ia);
            assert_eq!(a.pair(), (ka, ia));
            for &(kb, ib) in &pairs {
                let b = Narrow::new(kb, ib);
                assert_eq!(a.cmp(&b), (ka, ia).cmp(&(kb, ib)));
                assert_eq!(a.rank().cmp(&b.rank()), ka.cmp(&kb));
            }
        }
    }

    /// Both widths of entry give the same runs, keys and ghosts through every sort and
    /// merge, for batches on either side of the parallel and digit thresholds.
    #[test]
    fn narrow_entries_give_the_same_runs() {
        let keep = |id: u32| !id.is_multiple_of(7);
        let fresh = |k: u64| k.is_multiple_of(3);
        let budget = crate::budget::Budget::unlimited();
        for n in [0, 1, 1000, PAR_MIN as u32 + 1, 5 * RADIX_MIN as u32] {
            let ids: Vec<u32> = (0..n).map(|i| 2 * i + 1).collect();
            for batch in [Batch::Range(10, 10 + n), Batch::Ids(&ids)] {
                for all in [false, true] {
                    let (a, na) = sorted(batch, &packed_key, false, all, &fresh);
                    let (b, nb) = sorted(batch, &packed_key, true, all, &fresh);
                    assert_eq!((a.ids(), na), (b.ids(), nb));
                    let (c, nc) =
                        sorted_controlled(batch, &packed_key, true, all, &fresh, &mut || Ok(()))
                            .unwrap();
                    assert_eq!((a.ids(), na), (c.ids(), nc));
                }
                let mut m = Meter::new(&budget, true);
                let a = sorted_live(batch, &packed_key, false, &keep, &mut m).unwrap();
                let b = sorted_live(batch, &packed_key, true, &keep, &mut m).unwrap();
                assert_eq!((a.0.ids(), a.1, a.2), (b.0.ids(), b.1, b.2));
            }
            let e: Vec<Narrow> = keyed(Batch::Range(0, n), &packed_key);
            let mut want = e.clone();
            want.sort_unstable();
            assert_eq!(digit_sorted(e), want);
            let runs: Vec<Run> = [(0, n), (n, n + n / 2), (n + n / 2, 2 * n)]
                .map(|(lo, hi)| sorted(Batch::Range(lo, hi), &packed_key, true, true, &|_| true).0)
                .into();
            for k in 0..=runs.len() {
                let a = merged(&runs[..k], &packed_key, false, &keep);
                let b = merged(&runs[..k], &packed_key, true, &keep);
                assert_eq!(a.ids(), b.ids());
                let c = merged_controlled(&runs[..k], &packed_key, true, &keep, &mut || Ok(()))
                    .unwrap();
                assert_eq!(a.ids(), c.ids());
            }
        }
    }

    /// Packed keys halve the buffers of a sort and a merge, and what they allocate stays
    /// within the halved charge.
    #[test]
    fn narrow_buffers_halve_the_charge() {
        for n in [1000, PAR_MIN / 2, RADIX_MIN] {
            assert_eq!(2 * merge_bytes(n, true), merge_bytes(n, false));
            assert!(sort_bytes(n, true) < sort_bytes(n, false));
        }
        let n = (PAR_MIN / 2) as u32;
        let (run, peak) = crate::alloc_probe::peak_of(|| {
            sorted(Batch::Range(0, n), &packed_key, true, true, &|_| true).0
        });
        let bound = sort_bytes(n as usize, true) + Run::bytes_for(n as usize);
        assert!(peak <= bound, "sort peak {peak} over {bound}");
        let next = sorted(Batch::Range(n, 2 * n), &packed_key, true, true, &|_| true).0;
        let runs = [run, next];
        let (_, peak) = crate::alloc_probe::peak_of(|| merged(&runs, &packed_key, true, &|_| true));
        let bound = merge_bytes(2 * n as usize, true) + Run::bytes_for(2 * n as usize);
        assert!(peak <= bound, "merge peak {peak} over {bound}");
    }
}
