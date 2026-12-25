//! Position arithmetic for ordered results (spec F13 §4.4).
//!
//! A positioned diff lists the copies that leave a sequence with their positions before
//! the change and the copies that enter it with their positions after the change. The
//! copies that stay keep their relative order. A client applies a diff by removing the
//! first list from its rows and then inserting the second at its positions in order.
//! This module makes the diff between two sequences and the single diff that two
//! consecutive diffs amount to.

use rustc_hash::FxHashMap;
use sparkles_core::error::Result;
use std::hash::Hash;

/// `count` copies of `row` at the consecutive positions from `pos`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Run<T> {
    pub pos: u64,
    pub count: u64,
    pub row: T,
}

/// A positioned diff, each list in ascending order of positions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Diff<T> {
    pub removed: Vec<Run<T>>,
    pub added: Vec<Run<T>>,
}

fn total<T>(runs: &[Run<T>]) -> u64 {
    runs.iter().map(|r| r.count).sum()
}

/// Append a run, joining it to the last one when it continues that run.
fn push<T: PartialEq>(out: &mut Vec<Run<T>>, pos: u64, count: u64, row: T) {
    if count == 0 {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.pos + last.count == pos
        && last.row == row
    {
        last.count += count;
        return;
    }
    out.push(Run { pos, count, row });
}

/// The scratch bytes that [`between`] uses at most for sequences of `old` and `new` runs
/// whose rows are references.
pub(crate) fn between_scratch(old: usize, new: usize) -> u64 {
    let index = sparkles_budget::sizes::table_bytes(
        sparkles_budget::sizes::table_capacity(old),
        size_of::<(&(), (usize, usize))>(),
    );
    // the chain of equal rows, the pairs with their links, the tails and the kept copies
    let links = old.saturating_mul(2 * size_of::<usize>());
    let pairs = new.saturating_mul(5 * size_of::<usize>());
    let runs = (old.saturating_add(new)).saturating_mul(2 * size_of::<Run<&()>>());
    index
        .saturating_add(links)
        .saturating_add(pairs)
        .saturating_add(runs) as u64
}

/// The diff from `old` to `new`, each a sequence of rows with their copies. Equal rows
/// are paired in order, and the largest set of pairs whose order agrees stays.
pub(crate) fn between<T: Eq + Hash + Copy>(
    old: &[(T, u64)],
    new: &[(T, u64)],
    check: &mut dyn FnMut() -> Result<()>,
) -> Result<Diff<T>> {
    const NONE: usize = usize::MAX;
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let a = &old[prefix..old.len() - suffix];
    let b = &new[prefix..new.len() - suffix];
    let start: u64 = old[..prefix].iter().map(|r| r.1).sum();
    // for each row of the old middle, its first and last run not yet paired
    let mut index: FxHashMap<T, (usize, usize)> = FxHashMap::default();
    index.reserve(a.len());
    let mut chain = vec![NONE; a.len()];
    for (i, (row, _)) in a.iter().enumerate() {
        if i % 1024 == 1023 {
            check()?;
        }
        index
            .entry(*row)
            .and_modify(|(_, last)| {
                chain[*last] = i;
                *last = i;
            })
            .or_insert((i, i));
    }
    // the longest increasing run of old places among the pairs, taken in new order
    let mut pairs: Vec<(usize, usize, usize)> = Vec::with_capacity(b.len());
    let mut tails: Vec<usize> = Vec::with_capacity(b.len());
    for (j, (row, _)) in b.iter().enumerate() {
        if j % 1024 == 1023 {
            check()?;
        }
        let Some((first, _)) = index.get_mut(row) else {
            continue;
        };
        if *first == NONE {
            continue;
        }
        let i = *first;
        *first = chain[i];
        let at = tails.partition_point(|&t| pairs[t].0 < i);
        let before = if at == 0 { NONE } else { tails[at - 1] };
        let n = pairs.len();
        pairs.push((i, j, before));
        if at == tails.len() {
            tails.push(n);
        } else {
            tails[at] = n;
        }
    }
    drop(index);
    let mut stays = Vec::with_capacity(tails.len());
    let mut at = tails.last().copied().unwrap_or(NONE);
    while at != NONE {
        let (i, j, before) = pairs[at];
        stays.push((i, j));
        at = before;
    }
    stays.reverse();
    // a pair keeps the copies both runs have, and the rest leave or enter at its end
    let side = |runs: &[(T, u64)], place: &dyn Fn(&(usize, usize)) -> usize| {
        let mut out = Vec::new();
        let mut pos = start;
        let mut stay = stays.iter().peekable();
        for (i, (row, n)) in runs.iter().enumerate() {
            let kept = match stay.next_if(|s| place(s) == i) {
                Some(&(i, j)) => a[i].1.min(b[j].1),
                None => 0,
            };
            push(&mut out, pos + kept, n - kept, *row);
            pos += n;
        }
        out
    };
    Ok(Diff {
        removed: side(a, &|s| s.0),
        added: side(b, &|s| s.1),
    })
}

/// Maps the ranks of the copies that stay in a sequence to positions among all of its
/// copies, where `runs` are the others. Ranks are asked for in ascending order.
struct Expand<'a, T> {
    runs: &'a [Run<T>],
    /// the copies of the runs already passed
    passed: u64,
}

impl<'a, T> Expand<'a, T> {
    fn new(runs: &'a [Run<T>]) -> Self {
        Expand { runs, passed: 0 }
    }

    /// The position of the copy `rank`, and how many of the copies from it on stand at
    /// consecutive positions.
    fn at(&mut self, rank: u64) -> (u64, u64) {
        while let Some((first, rest)) = self.runs.split_first()
            && first.pos <= rank + self.passed
        {
            self.passed += first.count;
            self.runs = rest;
        }
        let pos = rank + self.passed;
        let run = self.runs.first().map_or(u64::MAX, |r| r.pos - pos);
        (pos, run)
    }
}

/// The copies of `runs` outside `others`, two lists of runs over one sequence, with
/// their ranks among the copies that `others` leaves.
fn outside<'a, T: Clone>(
    runs: &'a [Run<T>],
    others: &'a [Run<T>],
) -> impl Iterator<Item = (u64, u64, &'a T)> + 'a {
    let mut o = 0;
    let mut passed = 0u64;
    let mut out = Vec::new();
    for r in runs {
        let (mut pos, end) = (r.pos, r.pos + r.count);
        while pos < end {
            while let Some(x) = others.get(o)
                && x.pos + x.count <= pos
            {
                passed += x.count;
                o += 1;
            }
            match others.get(o) {
                Some(x) if x.pos <= pos => pos = end.min(x.pos + x.count),
                next => {
                    let stop = next.map_or(end, |x| end.min(x.pos));
                    out.push((pos - passed, stop - pos, &r.row));
                    pos = stop;
                }
            }
        }
    }
    out.into_iter()
}

/// The runs `first`, whose ranks are among the copies that `second` leaves out, placed
/// in the sequence that `second` belongs to and merged with it.
fn merge<'a, T: Clone + PartialEq + 'a>(
    first: impl Iterator<Item = (u64, u64, &'a T)>,
    second: &[Run<T>],
) -> Vec<Run<T>> {
    let mut placed: Vec<Run<T>> = Vec::new();
    let mut expand = Expand::new(second);
    for (mut rank, mut count, row) in first {
        while count > 0 {
            let (pos, room) = expand.at(rank);
            let n = count.min(room);
            push(&mut placed, pos, n, row.clone());
            rank += n;
            count -= n;
        }
    }
    let mut out = Vec::with_capacity(placed.len() + second.len());
    let mut a = placed.into_iter().peekable();
    let mut b = second.iter().cloned().peekable();
    loop {
        let next = match (a.peek(), b.peek()) {
            (Some(x), Some(y)) if x.pos < y.pos => a.next(),
            (Some(_), None) => a.next(),
            (_, Some(_)) => b.next(),
            (None, None) => return out,
        };
        let r = next.expect("a peeked run");
        push(&mut out, r.pos, r.count, r.row);
    }
}

/// The diff that amounts to `a` followed by `b`. A copy that `a` adds and `b` removes
/// appears in neither list, and a copy that `a` removes and `b` returns to its place
/// stays when nothing beside it differs.
pub(crate) fn compose<T: Clone + PartialEq>(a: &Diff<T>, b: &Diff<T>) -> Diff<T> {
    let removed = merge(outside(&b.removed, &a.added), &a.removed);
    let added = merge(outside(&a.added, &b.removed), &b.added);
    settle(Diff { removed, added })
}

/// Drop the copies that leave and enter between the same two staying copies at the start
/// or at the end of both lists there.
fn settle<T: Clone + PartialEq>(d: Diff<T>) -> Diff<T> {
    /// The runs of one gap as copies of each row, and the position of the first.
    struct Gap<'a, T> {
        pos: u64,
        runs: std::collections::VecDeque<(u64, &'a T)>,
    }
    /// The next gap of `runs` from `at` on, whose rank among the staying copies is
    /// returned beside it.
    fn gap<'a, T>(
        runs: &'a [Run<T>],
        at: &mut usize,
        passed: &mut u64,
    ) -> Option<(u64, Gap<'a, T>)> {
        let first = runs.get(*at)?;
        let rank = first.pos - *passed;
        let mut g = Gap {
            pos: first.pos,
            runs: Default::default(),
        };
        while let Some(r) = runs.get(*at)
            && r.pos - *passed == rank
        {
            g.runs.push_back((r.count, &r.row));
            *passed += r.count;
            *at += 1;
        }
        Some((rank, g))
    }
    fn emit<T: Clone + PartialEq>(out: &mut Vec<Run<T>>, g: Gap<'_, T>) {
        let mut pos = g.pos;
        for (n, row) in g.runs {
            push(out, pos, n, row.clone());
            pos += n;
        }
    }
    let mut out = Diff {
        removed: Vec::with_capacity(d.removed.len()),
        added: Vec::with_capacity(d.added.len()),
    };
    let (mut i, mut j, mut pi, mut pj) = (0, 0, 0u64, 0u64);
    let mut r = gap(&d.removed, &mut i, &mut pi);
    let mut a = gap(&d.added, &mut j, &mut pj);
    loop {
        match (r.take(), a.take()) {
            (None, None) => return out,
            (Some((x, mut g)), Some((y, mut h))) if x == y => {
                while let (Some(p), Some(q)) = (g.runs.front_mut(), h.runs.front_mut())
                    && p.1 == q.1
                {
                    let n = p.0.min(q.0);
                    (p.0, q.0) = (p.0 - n, q.0 - n);
                    (g.pos, h.pos) = (g.pos + n, h.pos + n);
                    if p.0 == 0 {
                        g.runs.pop_front();
                    }
                    if q.0 == 0 {
                        h.runs.pop_front();
                    }
                }
                while let (Some(p), Some(q)) = (g.runs.back_mut(), h.runs.back_mut())
                    && p.1 == q.1
                {
                    let n = p.0.min(q.0);
                    (p.0, q.0) = (p.0 - n, q.0 - n);
                    if p.0 == 0 {
                        g.runs.pop_back();
                    }
                    if q.0 == 0 {
                        h.runs.pop_back();
                    }
                }
                emit(&mut out.removed, g);
                emit(&mut out.added, h);
                r = gap(&d.removed, &mut i, &mut pi);
                a = gap(&d.added, &mut j, &mut pj);
            }
            (Some((x, g)), other) if other.as_ref().is_none_or(|(y, _)| x < *y) => {
                emit(&mut out.removed, g);
                r = gap(&d.removed, &mut i, &mut pi);
                a = other;
            }
            (other, Some((_, h))) => {
                emit(&mut out.added, h);
                a = gap(&d.added, &mut j, &mut pj);
                r = other;
            }
            (Some(_), None) => unreachable!("a gap without a partner is emitted above"),
        }
    }
}

/// The diff that undoes `d`.
#[cfg(test)]
pub(crate) fn inverse<T>(d: Diff<T>) -> Diff<T> {
    Diff {
        removed: d.added,
        added: d.removed,
    }
}

/// Apply `d` to a sequence of rows with their copies, in time linear in both. `None`
/// when a removed run names a row that does not stand at its positions, or a position
/// lies outside the sequence.
pub(crate) fn apply<T: Clone + PartialEq>(rows: &[(T, u64)], d: &Diff<T>) -> Option<Vec<(T, u64)>> {
    let len: u64 = rows.iter().map(|r| r.1).sum();
    let end = len.checked_sub(total(&d.removed))? + total(&d.added);
    // the copies that stay, as slices of the sequence's runs
    let mut stay: Vec<(T, u64)> = Vec::with_capacity(rows.len());
    let mut removed = d.removed.iter().peekable();
    let mut taken = 0; // copies of the run at the front already removed
    let mut pos = 0u64;
    for (row, n) in rows {
        let stop = pos + n;
        while pos < stop {
            let Some(r) = removed.peek() else {
                stay.push((row.clone(), stop - pos));
                pos = stop;
                break;
            };
            let from = r.pos + taken;
            if from > pos {
                let k = (from - pos).min(stop - pos);
                stay.push((row.clone(), k));
                pos += k;
                continue;
            }
            if r.row != *row {
                return None;
            }
            let k = (r.count - taken).min(stop - pos);
            pos += k;
            taken += k;
            if taken == r.count {
                removed.next();
                taken = 0;
            }
        }
    }
    if removed.next().is_some() {
        return None;
    }
    let mut out: Vec<(T, u64)> = Vec::with_capacity(stay.len() + d.added.len());
    let mut put = |row: T, n: u64| match out.last_mut() {
        Some(last) if last.0 == row => last.1 += n,
        _ => out.push((row, n)),
    };
    let mut stay = stay.into_iter();
    let mut head = stay.next();
    let mut pos = 0u64;
    for a in &d.added {
        while pos < a.pos {
            let (row, n) = head.take()?;
            let k = n.min(a.pos - pos);
            pos += k;
            head = if k < n {
                put(row.clone(), k);
                Some((row, n - k))
            } else {
                put(row, k);
                stay.next()
            };
        }
        if pos != a.pos {
            return None;
        }
        put(a.row.clone(), a.count);
        pos += a.count;
    }
    for (row, n) in head.into_iter().chain(stay) {
        put(row, n);
        pos += n;
    }
    (pos == end).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::{RngExt, SeedableRng};

    /// The sequence as runs of equal rows.
    fn runs(v: &[u8]) -> Vec<(u8, u64)> {
        let mut out: Vec<(u8, u64)> = Vec::new();
        for &x in v {
            match out.last_mut() {
                Some(l) if l.0 == x => l.1 += 1,
                _ => out.push((x, 1)),
            }
        }
        out
    }

    /// A client that applies a diff copy by copy, as the live query documentation says.
    fn client(rows: &mut Vec<u8>, d: &Diff<u8>) {
        for r in d.removed.iter().rev() {
            for k in (0..r.count).rev() {
                assert_eq!(rows.remove((r.pos + k) as usize), r.row);
            }
        }
        for a in &d.added {
            for k in 0..a.count {
                rows.insert((a.pos + k) as usize, a.row);
            }
        }
    }

    fn diff(old: &[u8], new: &[u8]) -> Diff<u8> {
        between(&runs(old), &runs(new), &mut || Ok(())).unwrap()
    }

    /// Edit a sequence at random: removals, insertions and moves of a few copies.
    fn edit(rng: &mut StdRng, rows: &[u8]) -> Vec<u8> {
        let mut v = rows.to_vec();
        for _ in 0..rng.random_range(0..5) {
            if !v.is_empty() && rng.random_bool(0.5) {
                let i = rng.random_range(0..v.len());
                let x = v.remove(i);
                if rng.random_bool(0.4) {
                    v.insert(rng.random_range(0..=v.len()), x);
                }
            } else {
                let i = rng.random_range(0..=v.len());
                v.insert(i, rng.random_range(0..8));
            }
        }
        v
    }

    /// Chains of random edits: each diff takes a client from one sequence to the next,
    /// and the composed diff takes it from the first to the last, in either grouping.
    #[test]
    fn composed_diffs_match_a_client_that_applies_each() {
        let mut rng = StdRng::seed_from_u64(1296);
        for _ in 0..4000 {
            let n = rng.random_range(0..14);
            let mut seqs = vec![(0..n).map(|_| rng.random_range(0..8)).collect::<Vec<u8>>()];
            let mut diffs = Vec::new();
            for _ in 0..rng.random_range(2..6) {
                let old = seqs.last().unwrap();
                let new = edit(&mut rng, old);
                let d = diff(old, &new);
                let mut c = old.clone();
                client(&mut c, &d);
                assert_eq!(c, new, "{old:?} {d:?}");
                assert_eq!(apply(&runs(old), &d), Some(runs(&new)));
                assert_eq!(apply(&runs(&new), &inverse(d.clone())), Some(runs(old)));
                diffs.push(d);
                seqs.push(new);
            }
            let left = diffs[1..]
                .iter()
                .fold(diffs[0].clone(), |a, b| compose(&a, b));
            let last = diffs.len() - 1;
            let right = diffs[..last]
                .iter()
                .rev()
                .fold(diffs[last].clone(), |b, a| compose(a, &b));
            for d in [&left, &right] {
                let mut c = seqs[0].clone();
                client(&mut c, d);
                assert_eq!(&c, seqs.last().unwrap(), "{seqs:?} {d:?}");
                assert_eq!(apply(&runs(&seqs[0]), d), Some(runs(&c)));
            }
        }
    }

    /// A diff followed by its inverse is empty, so a change that is undone within one
    /// coalescing interval sends nothing.
    #[test]
    fn a_change_and_its_inverse_cancel() {
        let mut rng = StdRng::seed_from_u64(7);
        for _ in 0..500 {
            let old: Vec<u8> = (0..rng.random_range(0..12u8)).collect();
            // distinct rows, so that a gap's lists hold the same rows in the same order
            let mut new: Vec<u8> = old
                .iter()
                .copied()
                .filter(|_| rng.random_bool(0.7))
                .collect();
            new.insert(rng.random_range(0..=new.len()), 100);
            let d = diff(&old, &new);
            let none = compose(&d, &inverse(d.clone()));
            assert_eq!(
                none,
                Diff {
                    removed: vec![],
                    added: vec![]
                },
                "{old:?} {new:?}"
            );
        }
    }

    /// The diff keeps the longest agreeing order: one row that moves far is one removal
    /// and one insertion.
    #[test]
    fn a_moved_row_is_one_removal_and_one_insertion() {
        let old: Vec<u8> = (0..50).collect();
        let mut new = old.clone();
        let x = new.remove(3);
        new.insert(40, x);
        let d = diff(&old, &new);
        assert_eq!(
            d.removed,
            [Run {
                pos: 3,
                count: 1,
                row: 3
            }]
        );
        assert_eq!(
            d.added,
            [Run {
                pos: 40,
                count: 1,
                row: 3
            }]
        );
    }

    /// A diff that does not fit the sequence is refused.
    #[test]
    fn a_diff_of_another_sequence_does_not_apply() {
        let d = diff(&[1, 2, 3], &[1, 3, 4]);
        assert_eq!(apply(&runs(&[1, 3, 3]), &d), None);
        assert_eq!(apply(&runs(&[1]), &d), None);
    }
}
