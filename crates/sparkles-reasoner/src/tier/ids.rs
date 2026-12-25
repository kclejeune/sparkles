//! The ids of one relation, ascending. A batch that an operator derives for one predicate
//! takes an interval of ids, so the list keeps a long interval as its two ends and only
//! scattered or short batches as ids of 4 bytes. A closure of tens of millions of facts
//! then costs one segment, where a plain list held 4 bytes per fact and the capacity of
//! its last doubling.
//!
//! The segments ascend and do not overlap. An interval shorter than [`SPAN_MIN`] joins the
//! list before it, so a list of `n` ids has at most `2 * n / SPAN_MIN + 1` segments and a
//! probe that reads all of them visits few pieces. Each growth is known before it is made
//! ([`IdList::growth`]), so the caller charges it first.

use super::compact::Batch;

/// The fewest contiguous ids that start a segment of their own.
pub(crate) const SPAN_MIN: usize = 1024;

enum Seg {
    /// the ids `[lo, hi)`
    Span(u32, u32),
    /// Only the first segment can be an empty list, which a retain that kept no id left.
    List(Vec<u32>),
}

/// The ids a scan reads between two checks of whether its run stopped.
pub(crate) const CHECK_EVERY: usize = 1024;

const SEG: usize = size_of::<Seg>();
const ID: usize = size_of::<u32>();

impl Seg {
    /// The first id, or 0 for an empty list.
    fn lo(&self) -> u32 {
        match self {
            Seg::Span(lo, _) => *lo,
            Seg::List(v) => v.first().copied().unwrap_or(0),
        }
    }

    /// One past the last id, or 0 for an empty list.
    fn hi(&self) -> u32 {
        match self {
            Seg::Span(_, hi) => *hi,
            Seg::List(v) => v.last().map_or(0, |&id| id + 1),
        }
    }

    /// The ids in `[lo, hi)`.
    fn clip(&self, lo: u32, hi: u32) -> Batch<'_> {
        match self {
            Seg::Span(a, b) => Batch::Range((*a).max(lo), (*b).min(hi)),
            Seg::List(v) => {
                let a = v.partition_point(|&id| id < lo);
                let b = v.partition_point(|&id| id < hi).max(a);
                Batch::Ids(&v[a..b])
            }
        }
    }
}

/// How a batch enters the list.
enum Step {
    /// the last interval ends where the batch starts
    Extend,
    NewSpan(u32, u32),
    /// a new list with this capacity
    NewList(usize),
    /// into the last list, which first grows to this capacity if one is given
    Grow(Option<usize>),
}

/// The pieces of an [`IdList`] in a range of ids, read from its segments as they are
/// visited.
#[derive(Clone)]
pub(crate) struct Pieces<'a> {
    segs: std::slice::Iter<'a, Seg>,
    lo: u32,
    hi: u32,
}

impl<'a> Iterator for Pieces<'a> {
    type Item = Batch<'a>;

    #[inline]
    fn next(&mut self) -> Option<Batch<'a>> {
        loop {
            let s = self.segs.next()?;
            if s.lo() >= self.hi {
                return None;
            }
            let b = s.clip(self.lo, self.hi);
            if !b.is_empty() {
                return Some(b);
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct IdList {
    segs: Vec<Seg>,
    len: usize,
}

impl IdList {
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn last(&self) -> Option<u32> {
        self.segs.last().and_then(|s| s.hi().checked_sub(1))
    }

    pub fn heap_bytes(&self) -> usize {
        self.segs.capacity() * SEG
            + self
                .segs
                .iter()
                .map(|s| match s {
                    Seg::Span(..) => 0,
                    Seg::List(v) => v.capacity() * ID,
                })
                .sum::<usize>()
    }

    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.segs.iter().flat_map(|s| {
            let (span, list): (std::ops::Range<u32>, &[u32]) = match s {
                Seg::Span(lo, hi) => (*lo..*hi, <&[u32]>::default()),
                Seg::List(v) => (0..0, v.as_slice()),
            };
            span.chain(list.iter().copied())
        })
    }

    /// The ids in `[lo, hi)`, in order, as pieces that are not empty.
    #[inline]
    pub fn pieces(&self, lo: u32, hi: u32) -> Pieces<'_> {
        let from = self.segs.partition_point(|s| s.hi() <= lo);
        Pieces {
            segs: self.segs[from..].iter(),
            lo,
            hi,
        }
    }

    /// Id `k` in order of those in `[lo, hi)`, if they are more than `k`.
    pub fn nth(&self, lo: u32, hi: u32, mut k: usize) -> Option<u32> {
        for b in self.pieces(lo, hi) {
            if k < b.len() {
                return Some(b.get(k));
            }
            k -= b.len();
        }
        None
    }

    /// The number of ids in `[lo, hi)`.
    pub fn count(&self, lo: u32, hi: u32) -> usize {
        self.pieces(lo, hi).map(|b| b.len()).sum()
    }

    /// Whether the ids are one list or none, which [`retain`](Self::retain) filters in
    /// place.
    pub fn is_flat(&self) -> bool {
        matches!(self.segs.as_slice(), [] | [Seg::List(_)])
    }

    /// How `b` enters the list, when the last segment holds `kept` ids by then (or as many
    /// as now).
    fn step(&self, kept: Option<usize>, b: Batch<'_>) -> Step {
        let n = b.len();
        let span = b.contiguous();
        if let (Some(Seg::Span(_, end)), Some((lo, _))) = (self.segs.last(), span)
            && *end == lo
        {
            return Step::Extend;
        }
        if let Some((lo, hi)) = span
            && n >= SPAN_MIN
        {
            return Step::NewSpan(lo, hi);
        }
        let Some(Seg::List(v)) = self.segs.last() else {
            return Step::NewList(n.max(16));
        };
        let (need, cap) = (kept.unwrap_or(v.len()) + n, v.capacity());
        Step::Grow(if need > cap {
            Some((cap * 2).max(need).max(16))
        } else {
            None
        })
    }

    /// The bytes the segment vector allocates for one more segment, and those it releases.
    fn seg_growth(&self) -> (usize, usize) {
        let cap = self.segs.capacity();
        if self.segs.len() < cap {
            (0, 0)
        } else {
            ((cap * 2).max(1) * SEG, cap * SEG)
        }
    }

    /// The bytes [`append`](Self::append) of `b` allocates, while what it replaces is
    /// alive, and the bytes it releases after.
    pub fn growth(&self, b: Batch<'_>) -> (usize, usize) {
        self.growth_after(None, b)
    }

    fn growth_after(&self, kept: Option<usize>, b: Batch<'_>) -> (usize, usize) {
        if b.is_empty() {
            return (0, 0);
        }
        match self.step(kept, b) {
            Step::Extend | Step::Grow(None) => (0, 0),
            Step::NewSpan(..) => self.seg_growth(),
            Step::NewList(cap) => {
                let (grow, old) = self.seg_growth();
                (grow + cap * ID, old)
            }
            Step::Grow(Some(cap)) => match self.segs.last() {
                Some(Seg::List(v)) => (cap * ID, v.capacity() * ID),
                _ => unreachable!("only a list grows"),
            },
        }
    }

    /// The bytes allocated by a [`retain`](Self::retain) that keeps `kept` ids, when one
    /// is due, followed by the [`append`](Self::append) of `b`.
    pub fn admit(&self, kept: Option<usize>, b: Batch<'_>) -> usize {
        match kept {
            Some(k) if !self.is_flat() => self.retain_bytes(k, Self::room(b.len())),
            _ => self.growth_after(kept, b).0,
        }
    }

    /// The ids a retain leaves room for when a contiguous batch of `n` follows it: a long
    /// batch becomes a segment and needs none.
    pub fn room(n: usize) -> usize {
        if n < SPAN_MIN { n } else { 0 }
    }

    fn push_seg(&mut self, s: Seg) {
        if self.segs.len() == self.segs.capacity() {
            let cap = (self.segs.capacity() * 2).max(1);
            self.segs.reserve_exact(cap - self.segs.len());
        }
        self.segs.push(s);
    }

    /// Append ids that ascend and are above every id of the list.
    pub fn append(&mut self, b: Batch<'_>) {
        if b.is_empty() {
            return;
        }
        debug_assert!(self.last().is_none_or(|last| last < b.get(0)));
        let n = b.len();
        match self.step(None, b) {
            Step::Extend => {
                if let Some(Seg::Span(_, hi)) = self.segs.last_mut() {
                    *hi += n as u32;
                }
            }
            Step::NewSpan(lo, hi) => self.push_seg(Seg::Span(lo, hi)),
            Step::NewList(cap) => {
                let mut v = Vec::with_capacity(cap);
                b.extend_into(&mut v);
                self.push_seg(Seg::List(v));
            }
            Step::Grow(cap) => {
                if let Some(Seg::List(v)) = self.segs.last_mut() {
                    if let Some(cap) = cap {
                        v.reserve_exact(cap - v.len());
                    }
                    b.extend_into(v);
                }
            }
        }
        self.len += n;
    }

    /// The bytes a [`retain`](Self::retain) with these arguments allocates.
    pub fn retain_bytes(&self, kept: usize, room: usize) -> usize {
        if self.is_flat() {
            0
        } else {
            (kept + room) * ID + 2 * SEG
        }
    }

    /// Keep the ids `keep` accepts, `kept` of them, and call `dropped` with the others. A
    /// flat list is filtered in place, and `kept` is not read. Any other becomes one list
    /// with room for `room` more ids and one more segment, and an error of `check`, which
    /// is asked every [`CHECK_EVERY`] ids, leaves it as it was.
    pub fn retain<E>(
        &mut self,
        kept: usize,
        room: usize,
        keep: impl Fn(u32) -> bool,
        mut dropped: impl FnMut(u32),
        mut check: impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        check()?;
        let mut visit = |id: u32| {
            let alive = keep(id);
            if !alive {
                dropped(id);
            }
            alive
        };
        if self.is_flat() {
            if let Some(Seg::List(v)) = self.segs.last_mut() {
                v.retain(|&id| visit(id));
                self.len = v.len();
            }
            return Ok(());
        }
        let mut v = Vec::with_capacity(kept + room);
        for (i, id) in self.iter().enumerate() {
            if i % CHECK_EVERY == CHECK_EVERY - 1 {
                check()?;
            }
            if visit(id) {
                v.push(id);
            }
        }
        debug_assert_eq!(v.len(), kept);
        self.len = v.len();
        let mut segs = Vec::with_capacity(2);
        segs.push(Seg::List(v));
        self.segs = segs;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alloc_probe::peak_of;

    /// Append `b`, checking what it allocates against what it announces.
    fn append(l: &mut IdList, b: Batch<'_>) {
        let before = l.heap_bytes();
        let (grow, old) = l.growth(b);
        let ((), peak) = peak_of(|| l.append(b));
        assert!(peak <= grow, "peak {peak} over the announced {grow}");
        assert_eq!(l.heap_bytes(), before + grow - old);
    }

    #[test]
    fn mixed_batches_read_like_a_plain_list() {
        let min = SPAN_MIN as u32;
        let scattered: Vec<u32> = (0..3000).map(|i| 5 * min + 3 * i).collect();
        let at = scattered[scattered.len() - 1] + 1;
        let batches = [
            Batch::Range(2, 7),
            Batch::Range(9, 12),
            // long enough for a segment, then extended by a short batch
            Batch::Range(20, 20 + min),
            Batch::Range(20 + min, 25 + min),
            Batch::Ids(&scattered),
            // a slice that is an interval
            Batch::Ids(&[]),
            Batch::Range(at + 1, at + 1 + 4 * min),
            Batch::Range(at + 5 * min, at + 5 * min + 1),
        ];
        let mut l = IdList::default();
        let mut want: Vec<u32> = Vec::new();
        for b in batches {
            append(&mut l, b);
            b.extend_into(&mut want);
            assert_eq!(l.len(), want.len());
            assert_eq!(l.last(), want.last().copied());
        }
        assert!(l.iter().eq(want.iter().copied()));
        assert_eq!(l.segs.len(), 5);
        let end = *want.last().unwrap() + 2;
        for lo in (0..end).step_by(501) {
            for hi in (0..end).step_by(733).chain([end]) {
                let mut got = Vec::new();
                for b in l.pieces(lo, hi) {
                    assert!(!b.is_empty());
                    b.extend_into(&mut got);
                }
                let ids: Vec<u32> = want
                    .iter()
                    .copied()
                    .filter(|&id| id >= lo && id < hi)
                    .collect();
                assert_eq!(got, ids, "[{lo}, {hi})");
                assert_eq!(l.count(lo, hi), ids.len());
            }
        }
    }

    /// One interval costs a segment whatever its length, and consecutive batches of one
    /// predicate stay one segment.
    #[test]
    fn a_closure_costs_one_segment() {
        let mut l = IdList::default();
        for i in 0..64u32 {
            append(&mut l, Batch::Range(1 + i * 50_000, 1 + (i + 1) * 50_000));
        }
        assert_eq!(l.len(), 3_200_000);
        assert_eq!(l.heap_bytes(), SEG);
    }

    /// A stopped retain leaves a list of several segments as it was.
    #[test]
    fn a_stopped_retain_changes_nothing() {
        let mut l = IdList::default();
        l.append(Batch::Range(0, 3000));
        l.append(Batch::Range(4000, 7000));
        let want: Vec<u32> = l.iter().collect();
        for stop_at in 0..4 {
            let mut asked = 0;
            let r = l.retain(
                3000,
                0,
                |id| id.is_multiple_of(2),
                |_| {},
                || {
                    asked += 1;
                    if asked > stop_at { Err(asked) } else { Ok(()) }
                },
            );
            assert_eq!(r, Err(stop_at + 1));
            assert_eq!(l.len(), want.len());
            assert!(l.iter().eq(want.iter().copied()));
        }
    }

    /// A retain and the batch after it allocate what [`IdList::admit`] says, whether the
    /// list is flat or not and whether the batch is short or long.
    #[test]
    fn retains_fit_their_admission() {
        let long = 2 * SPAN_MIN as u32;
        for flat in [false, true] {
            for n in [3, long] {
                for modulus in [1, 4, u32::MAX] {
                    let mut l = IdList::default();
                    if flat {
                        let odd: Vec<u32> = (0..long).map(|i| 2 * i + 1).collect();
                        l.append(Batch::Ids(&odd));
                    } else {
                        l.append(Batch::Range(0, long));
                        l.append(Batch::Range(long + 5, long + 9));
                    }
                    assert_eq!(l.is_flat(), flat);
                    // keeps every id, few of them, or at most one
                    let keep = |id: u32| id.is_multiple_of(modulus);
                    let mut want: Vec<u32> = l.iter().filter(|&id| keep(id)).collect();
                    let kept = want.len();
                    let gone = l.len() - kept;
                    let b = Batch::Range(10 * long, 10 * long + n);
                    let admitted = l.admit(Some(kept), b);
                    let mut dropped = 0;
                    let ((), peak) = peak_of(|| {
                        let check = || Ok::<(), std::convert::Infallible>(());
                        let Ok(()) =
                            l.retain(kept, IdList::room(b.len()), keep, |_| dropped += 1, check);
                        l.append(b);
                    });
                    assert!(peak <= admitted, "peak {peak} over {admitted}");
                    assert_eq!(dropped, gone);
                    b.extend_into(&mut want);
                    assert_eq!(l.len(), want.len());
                    assert!(l.iter().eq(want.iter().copied()));
                    assert_eq!(l.count(0, u32::MAX), want.len());
                }
            }
        }
    }
}
