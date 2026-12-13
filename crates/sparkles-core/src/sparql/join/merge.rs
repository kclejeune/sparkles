//! The merge join kernel: two key columns sorted the same way, joined run by run.
//!
//! The kernel takes the lower bound of every left key in the right column from the
//! branch-free zipper of [`super::zipper`], which gallops when one side is much larger,
//! and then expands, counts or decides each left row against the run of right rows that
//! starts at its lower bound. A compare per row would mispredict when the two sides'
//! keys interleave, so the decisions are made without one where they can be. The
//! eager executor hands the kernel whole columns, and the cursor hands it the keys of
//! the left rows a loaded right batch decides, keeping the runs that cross its batch
//! boundaries and the spooling of long runs to itself.
use super::gallop;
use super::hash::NO_ROW;
use super::zipper::{
    anti_count as zipper_anti_count, anti_keep as zipper_anti_keep, lower_bounds,
    semi_count as zipper_semi_count, semi_keep as zipper_semi_keep,
};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::sparql::ctx::Ctx;
use crate::sparql::exec::{self, run_end};
use crate::sparql::exists::Warmup;
use crate::sparql::expr::Expr;
use crate::sparql::table::{Table, VarId};

/// The lower bound of every key of `lk` in `rk`, both sorted: the first right row whose
/// key is not less than the left row's, or `rk.len()`.
pub(crate) fn bounds(ctx: &Ctx, lk: &[Id], rk: &[Id]) -> Result<Vec<u32>> {
    lower_bounds(ctx, lk, rk)
}

/// Which rows of sorted `lk` have no equal key in sorted `rk`, computed directly in one
/// pass without materializing intermediate lower bounds.
pub(crate) fn anti_keep(ctx: &Ctx, lk: &[Id], rk: &[Id]) -> Result<Vec<bool>> {
    zipper_anti_keep(ctx, lk, rk)
}

/// Which rows of sorted `lk` have an equal key in sorted `rk`, computed directly in one
/// pass without materializing intermediate lower bounds.
pub(crate) fn semi_keep(ctx: &Ctx, lk: &[Id], rk: &[Id]) -> Result<Vec<bool>> {
    zipper_semi_keep(ctx, lk, rk)
}

/// Count rows of sorted `lk` that have an equal key in sorted `rk` with zero allocation.
pub(crate) fn semi_count(ctx: &Ctx, lk: &[Id], rk: &[Id]) -> Result<usize> {
    zipper_semi_count(ctx, lk, rk)
}

/// Count rows of sorted `lk` that have no equal key in sorted `rk` with zero allocation.
pub(crate) fn anti_count(ctx: &Ctx, lk: &[Id], rk: &[Id]) -> Result<usize> {
    zipper_anti_count(ctx, lk, rk)
}

/// Pair the left rows from `from` with the right runs of their keys, given the lower
/// bounds `first` of the left keys in `rk`: a left row whose key the right column holds
/// pairs with every row of the run that `compatible` accepts, as (left row, right
/// row), and in an OPTIONAL join a left row with no accepted pair pairs with
/// [`NO_ROW`]. At most `room` pairs are appended to `lrows` and `rrows`, a run whose
/// length does not fit is left whole for the next call, and the number of left rows
/// decided is returned, so that the caller resumes at `from` plus it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn expand(
    ctx: &Ctx,
    lk: &[Id],
    rk: &[Id],
    first: &[u32],
    from: usize,
    optional: bool,
    room: usize,
    compatible: impl Fn(usize, usize) -> bool,
    lrows: &mut Vec<u32>,
    rrows: &mut Vec<u32>,
) -> Result<usize> {
    crate::sparql::table::row_end(lk.len())?;
    crate::sparql::table::row_end(rk.len())?;
    let limit = lrows.len().saturating_add(room);
    let mut run = (usize::MAX, 0usize);
    let mut done = 0;
    // candidates tested since the last cancellation check, since a rejected candidate
    // takes no room
    let mut steps = 0usize;
    for (j, (&at, &key)) in first[from..].iter().zip(&lk[from..]).enumerate() {
        if j.is_multiple_of(4096) {
            ctx.check()?;
        }
        let at = at as usize;
        let left = from + j;
        let row = left as u32;
        if at < rk.len() && rk[at] == key {
            if run.0 != at {
                run = (at, run_end(rk, at));
            }
            let n = run.1 - at;
            if lrows.len() + n > limit {
                break;
            }
            let before = lrows.len();
            for right in at..run.1 {
                steps += 1;
                if steps.is_multiple_of(POLL) {
                    ctx.check()?;
                }
                if compatible(left, right) {
                    lrows.push(row);
                    rrows.push(right as u32);
                }
            }
            if optional && lrows.len() == before {
                lrows.push(row);
                rrows.push(NO_ROW);
            }
        } else if optional {
            if lrows.len() == limit {
                break;
            }
            lrows.push(row);
            rrows.push(NO_ROW);
        }
        done = j + 1;
    }
    Ok(done)
}

/// The scratch bytes that an interior merge takes for each pair it may decide, for
/// output rows of `width` variables without the marker: the lower bound of a left row
/// and the two row numbers of the pair, and the pair's row of the table that the
/// condition reads, with its verdict. The size of a batch and the charge both come from
/// this expression, so the batch leaves the room that the charge takes.
pub(crate) fn decide_row(width: usize) -> u64 {
    12 + width as u64 * 8 + 1
}

/// The scratch bytes that deciding takes whatever the number of pairs: the slack of the
/// bounds and pairs, the column headers and variables of the pair table, and the
/// variable map that evaluating the condition builds.
pub(crate) fn decide_fixed(ctx: &Ctx, width: usize) -> u64 {
    128 + width as u64 * 28 + ctx.nvars() as u64 * 16 + 256
}

/// Candidate pairs an eager conditional merge tests together.
pub(crate) const CONDITION_CHUNK: usize = 4096;

/// Candidates scanned between cancellation and deadline checks in the deciding path.
pub(crate) const DECIDE_POLL: usize = 1024;

/// Test the condition of an OPTIONAL on the pairs `lrows` and `rrows` that the merge
/// kernel gave for left rows, before any output row is copied: the pairs that pass
/// stay, and a left row none of whose pairs passed stays once with no right row.
/// The pairs are rows of `left` and `right` from `li` and
/// `ri`, and `vars` are the output variables that `columns` fill, without the marker.
/// The caller holds the charge for the scratch, [`decide_row`] for each pair and
/// [`decide_fixed`]. `open` carries the verdict across chunks of a single left row's
/// right run and states whether this chunk ends that row.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decide_pairs(
    ctx: &Ctx,
    condition: &Expr,
    vars: &[VarId],
    columns: &[(Option<usize>, Option<usize>)],
    (left, right, li, ri): (&Table, &Table, usize, usize),
    lrows: &mut Vec<u32>,
    rrows: &mut Vec<u32>,
    open: Option<(bool, &mut bool)>,
    warmup: Option<&mut Warmup>,
) -> Result<()> {
    ctx.check()?;
    let mut pairs = 0usize;
    for chunk in rrows.chunks(DECIDE_POLL) {
        pairs += chunk.iter().filter(|j| **j != NO_ROW).count();
        ctx.check()?;
    }
    if pairs == 0 {
        ctx.check()?;
        return Ok(());
    }
    let dense = pairs == rrows.len();
    let mut matched = Table::new(vars.to_vec());
    for (to, &(l, r)) in matched.cols.iter_mut().zip(columns) {
        to.reserve_exact(pairs);
        match (l, r) {
            (Some(c), _) => {
                let source = &left.cols[c];
                for (lc, rc) in lrows.chunks(DECIDE_POLL).zip(rrows.chunks(DECIDE_POLL)) {
                    if dense {
                        to.extend(lc.iter().map(|&i| source[li + i as usize]));
                    } else {
                        let rows = lc.iter().zip(rc.iter()).filter(|(_, j)| **j != NO_ROW);
                        to.extend(rows.map(|(&i, _)| source[li + i as usize]));
                    }
                    ctx.check()?;
                }
            }
            (None, Some(c)) => {
                let source = &right.cols[c];
                for rc in rrows.chunks(DECIDE_POLL) {
                    if dense {
                        to.extend(rc.iter().map(|&j| source[ri + j as usize]));
                    } else {
                        let rows = rc.iter().filter(|j| **j != NO_ROW);
                        to.extend(rows.map(|&j| source[ri + j as usize]));
                    }
                    ctx.check()?;
                }
            }
            (None, None) => {
                let mut left_pairs = pairs;
                while left_pairs > 0 {
                    let step = left_pairs.min(DECIDE_POLL);
                    to.extend(std::iter::repeat_n(Id::UNDEF, step));
                    left_pairs -= step;
                    ctx.check()?;
                }
            }
        }
    }
    matched.len = pairs;
    let passed = open.as_ref().is_some_and(|(_, passed)| **passed);
    let mut verdicts = OptionalVerdicts::evaluate(ctx, &matched, condition, passed, warmup)?;
    drop(matched);
    ctx.check()?;
    let complete = open.as_ref().is_none_or(|(complete, _)| *complete);
    // The rows kept are no more than the rows read, so they are written in place.
    let (mut w, mut k) = (0, 0);
    while k < lrows.len() {
        let row = lrows[k];
        while k < lrows.len() && lrows[k] == row {
            if rrows[k] != NO_ROW && verdicts.pair() {
                lrows[w] = row;
                rrows[w] = rrows[k];
                w += 1;
            }
            k += 1;
            if k.is_multiple_of(DECIDE_POLL) {
                ctx.check()?;
            }
        }
        if complete && verdicts.extension() {
            lrows[w] = row;
            rrows[w] = NO_ROW;
            w += 1;
        }
    }
    if let Some((_, passed)) = open {
        *passed = verdicts.passed;
    }
    lrows.truncate(w);
    rrows.truncate(w);
    ctx.check()?;
    Ok(())
}

/// The verdict of an OPTIONAL condition for each candidate and each left row's
/// extension. The extension survives only if no candidate passed, including candidates
/// in earlier chunks.
pub(crate) struct OptionalVerdicts {
    pairs: std::vec::IntoIter<bool>,
    passed: bool,
}

impl OptionalVerdicts {
    pub(crate) fn evaluate(
        ctx: &Ctx,
        matched: &Table,
        expr: &Expr,
        passed: bool,
        warmup: Option<&mut Warmup>,
    ) -> Result<Self> {
        Ok(Self {
            pairs: exec::condition_mask(ctx, matched, expr, warmup)?.into_iter(),
            passed,
        })
    }

    #[inline]
    pub(crate) fn pair(&mut self) -> bool {
        let keep = self.pairs.next();
        debug_assert!(keep.is_some(), "a verdict for each candidate pair");
        let keep = keep.unwrap_or(false);
        self.passed |= keep;
        keep
    }

    pub(crate) fn passed(&self) -> bool {
        self.passed
    }

    #[inline]
    pub(crate) fn extension(&mut self) -> bool {
        !std::mem::take(&mut self.passed)
    }
}

/// Candidates tested between two checks of cancellation and the deadline.
const POLL: usize = 4096;

/// The pairs of an inner merge join of the sorted key columns `a` and `b` in one pass:
/// a zipper that gallops over the side whose key is behind and pairs the rows of two
/// equal-key runs that `compatible` accepts, as (left row, right row). `admit` is asked
/// every [`POLL`] steps with the pairs so far. When the key is `exact`, every pair of
/// two equal-key runs is accepted, so a run product of more than 64 pairs is admitted
/// before it is expanded rather than after; a filtered join admits only the pairs it
/// gave, since the product bounds them loosely.
#[allow(clippy::too_many_arguments)]
pub(crate) fn zip(
    ctx: &Ctx,
    a: &[Id],
    b: &[Id],
    exact: bool,
    compatible: impl Fn(usize, usize) -> bool,
    admit: impl Fn(usize) -> Result<()>,
    lrows: &mut Vec<u32>,
    rrows: &mut Vec<u32>,
) -> Result<()> {
    crate::sparql::table::row_end(a.len())?;
    crate::sparql::table::row_end(b.len())?;
    let (mut i, mut j) = (0usize, 0usize);
    let mut steps = 0usize;
    while i < a.len() && j < b.len() {
        steps += 1;
        if steps.is_multiple_of(POLL) {
            ctx.check()?;
            admit(lrows.len())?;
        }
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i = gallop(a, i, |x| *x < b[j]),
            std::cmp::Ordering::Greater => j = gallop(b, j, |x| *x < a[i]),
            std::cmp::Ordering::Equal => {
                let ie = run_end(a, i);
                let je = run_end(b, j);
                // an equal-key run emits up to the product of its lengths, which is
                // admitted before it is expanded; small runs are covered by the
                // periodic check above
                let run = (ie - i).saturating_mul(je - j);
                if exact && run > 64 {
                    admit(lrows.len().saturating_add(run))?;
                }
                for ii in i..ie {
                    for jj in j..je {
                        steps += 1;
                        if steps.is_multiple_of(POLL) {
                            ctx.check()?;
                            admit(lrows.len())?;
                        }
                        if compatible(ii, jj) {
                            lrows.push(ii as u32);
                            rrows.push(jj as u32);
                        }
                    }
                }
                i = ie;
                j = je;
            }
        }
    }
    Ok(())
}

/// Pair the left row `left` with the right rows `rows`, one run of its key, from
/// `rows.start`, as [`expand`] does for a run that fits its room, but at most `room`
/// candidates at a time: the pairs that `compatible` accepts are appended, and the
/// position after the last candidate tested is returned, so that the caller resumes a
/// run longer than its room there and checks its output between the calls. The caller
/// extends an OPTIONAL row that no candidate of the whole run matched.
#[allow(clippy::too_many_arguments)]
pub(crate) fn expand_run(
    ctx: &Ctx,
    left: usize,
    rows: std::ops::Range<usize>,
    room: usize,
    compatible: impl Fn(usize, usize) -> bool,
    lrows: &mut Vec<u32>,
    rrows: &mut Vec<u32>,
) -> Result<usize> {
    let end = rows.end.min(rows.start.saturating_add(room.max(1)));
    crate::sparql::table::row_slot(left)?;
    crate::sparql::table::row_end(end)?;
    for right in rows.start..end {
        if (right - rows.start).is_multiple_of(POLL) {
            ctx.check()?;
        }
        if compatible(left, right) {
            lrows.push(left as u32);
            rrows.push(right as u32);
        }
    }
    Ok(end)
}

/// Compare lexicographically in the common physical order. The caller
/// includes only variables that both inputs bind in this prefix.
pub(crate) fn compare(
    left: &Table,
    i: usize,
    right: &Table,
    j: usize,
    keys: &[Vec<usize>; 2],
) -> std::cmp::Ordering {
    keys[0]
        .iter()
        .map(|&c| left.cols[c][i])
        .cmp(keys[1].iter().map(|&c| right.cols[c][j]))
}

/// Visit matching tuple runs in left-major order. A count consumes the
/// lengths directly and only a materializing join expands the ranges.
pub(crate) fn matching_runs(
    ctx: &Ctx,
    left: &Table,
    right: &Table,
    keys: &[Vec<usize>; 2],
    mut visit: impl FnMut(std::ops::Range<usize>, std::ops::Range<usize>) -> Result<()>,
) -> Result<()> {
    use std::cmp::Ordering;
    let end = |table: &Table, start: usize, cols: &[usize]| {
        let mut n = start + 1;
        while n < table.len
            && cols
                .iter()
                .all(|&c| table.cols[c][start] == table.cols[c][n])
        {
            if (n - start).is_multiple_of(POLL) {
                ctx.check()?;
            }
            n += 1;
        }
        Ok::<_, Error>(n)
    };
    let (mut i, mut j, mut steps) = (0, 0, 0usize);
    while i < left.len && j < right.len {
        if steps.is_multiple_of(POLL) {
            ctx.check()?;
        }
        steps += 1;
        let cmp = compare(left, i, right, j, keys);
        let (li, rj) = (i, j);
        if cmp != Ordering::Greater {
            i = end(left, i, &keys[0])?;
        }
        if cmp != Ordering::Less {
            j = end(right, j, &keys[1])?;
        }
        if cmp == Ordering::Equal {
            visit(li..i, rj..j)?;
        }
    }
    Ok(())
}

/// Count rows from ordered exact keys and return the lower bound of the last left
/// key. The cursor uses that bound to resume in the right batch.
pub(crate) fn count(ctx: &Ctx, lk: &[Id], rk: &[Id], optional: bool) -> Result<(u64, usize)> {
    // Indices and run lengths fit in u32, and their product fits in u64.
    if lk.len() > u32::MAX as usize || rk.len() > u32::MAX as usize {
        return Err(Error::invalid("a merge count input has too many rows"));
    }
    let Some(last) = lk.last() else {
        return Ok((0, 0));
    };
    ctx.check()?;
    // Each left row contributes one when its right key is unique or missing.
    // Examine only the right rows that could match the covered left rows.
    if optional {
        let end = rk.partition_point(|k| k <= last);
        let keys = &rk[..end];
        let mut unique = true;
        for start in (0..keys.len().saturating_sub(1)).step_by(POLL) {
            ctx.check()?;
            let end = (start + POLL + 1).min(keys.len());
            if keys[start..end].windows(2).any(|pair| pair[0] == pair[1]) {
                unique = false;
                break;
            }
        }
        if unique {
            return Ok((
                lk.len() as u64,
                end - usize::from(keys.last() == Some(last)),
            ));
        }
    }
    let _scratch = ctx.charge((lk.len() as u64 + rk.len() as u64) * 4 + 128)?;
    let first = bounds(ctx, lk, rk)?;
    // Only the prefix of left keys whose bounds are inside the right column can match.
    let covered = first.partition_point(|&at| (at as usize) < rk.len());
    let mut runs = vec![1u32; rk.len()];
    let mut len = 1u32;
    for (base, keys) in rk.windows(2).enumerate().rev() {
        if base.is_multiple_of(ZIP_COUNT_POLL) {
            ctx.check()?;
        }
        len = 1 + u32::from(keys[0] == keys[1]) * len;
        runs[base] = len;
    }
    let unmatched = u64::from(optional);
    let mut count = unmatched * lk.len() as u64;
    for (keys, positions) in lk[..covered]
        .chunks(ZIP_COUNT_POLL)
        .zip(first[..covered].chunks(ZIP_COUNT_POLL))
    {
        ctx.check()?;
        for (&key, &at) in keys.iter().zip(positions) {
            let at = at as usize;
            count += u64::from(rk[at] == key) * (u64::from(runs[at]) - unmatched);
        }
    }
    Ok((count, first[lk.len() - 1] as usize))
}

const ZIP_COUNT_POLL: usize = 65536;

/// Which left rows pass a semi join (`keep_matched`) or an anti join or MINUS (not
/// `keep_matched`) on the key, given the lower bounds `first` of the left keys in `rk`:
/// a left row is matched when the right row at its lower bound holds its key. The
/// verdicts are computed without a branch per row.
#[cfg(test)]
pub(crate) fn filter(lk: &[Id], rk: &[Id], first: &[u32], keep_matched: bool) -> Vec<bool> {
    first
        .iter()
        .zip(lk)
        .map(|(&at, &key)| {
            let at = at as usize;
            let hit = at < rk.len() && rk[at.min(rk.len().saturating_sub(1))] == key;
            hit == keep_matched
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, StoreOptions};

    fn ids(values: &[i64]) -> Vec<Id> {
        values.iter().map(|v| Id::from_i64(*v).unwrap()).collect()
    }

    /// The expanded pairs, the count and the filter agree with a nested loop over the
    /// keys, with runs on both sides and keys only one side has.
    #[test]
    fn expansion_count_and_filter_agree_with_a_nested_loop() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let lk = ids(&[1, 2, 2, 4, 5, 5, 5, 9]);
        let rk = ids(&[0, 2, 2, 2, 3, 5, 6, 6, 9, 9]);
        let first = bounds(&ctx, &lk, &rk).unwrap();
        let mut expected = Vec::new();
        for (i, l) in lk.iter().enumerate() {
            for (j, r) in rk.iter().enumerate() {
                if l == r {
                    expected.push((i as u32, j as u32));
                }
            }
        }
        for optional in [false, true] {
            let mut want = expected.clone();
            if optional {
                for i in [0u32, 3] {
                    want.push((i, NO_ROW));
                }
                want.sort_by_key(|&(i, j)| (i, j == NO_ROW, j));
            }
            for room in [1usize, 2, 3, 7, 1000] {
                let (mut lrows, mut rrows) = (Vec::new(), Vec::new());
                let mut from = 0;
                while from < lk.len() {
                    let done = expand(
                        &ctx,
                        &lk,
                        &rk,
                        &first,
                        from,
                        optional,
                        room,
                        |_, _| true,
                        &mut lrows,
                        &mut rrows,
                    )
                    .unwrap();
                    if done == 0 {
                        // a run larger than the room is expanded with a room that holds it
                        let n = run_end(&rk, first[from] as usize) - first[from] as usize;
                        assert!(n > room, "room {room} from {from}");
                        from += expand(
                            &ctx,
                            &lk,
                            &rk,
                            &first,
                            from,
                            optional,
                            n,
                            |_, _| true,
                            &mut lrows,
                            &mut rrows,
                        )
                        .unwrap();
                        continue;
                    }
                    from += done;
                }
                let got: Vec<(u32, u32)> = lrows.into_iter().zip(rrows).collect();
                assert_eq!(got, want, "optional {optional} room {room}");
            }
            assert_eq!(
                count(&ctx, &lk, &rk, optional).unwrap().0,
                want.len() as u64,
                "optional {optional}"
            );
        }
        let matched: Vec<bool> = lk.iter().map(|l| rk.contains(l)).collect();
        assert_eq!(filter(&lk, &rk, &first, true), matched);
        assert_eq!(
            filter(&lk, &rk, &first, false),
            matched.iter().map(|m| !m).collect::<Vec<_>>()
        );
    }

    /// Pairs a second shared variable rejects are not produced, so a run's length bounds
    /// the room it needs while the pairs it gives count only when accepted, and an
    /// OPTIONAL row none of whose candidates passes is kept alone.
    #[test]
    fn incompatible_pairs_of_a_run_are_dropped_before_they_count() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let lk = ids(&[1, 1, 1, 2]);
        let rk = ids(&[1, 1, 1, 2]);
        let first = bounds(&ctx, &lk, &rk).unwrap();
        // left row i pairs with right row j only when i == j, and row 3 with none
        let same = |l: usize, r: usize| l == r && l != 3;
        for optional in [false, true] {
            let (mut l, mut r) = (Vec::new(), Vec::new());
            let mut from = 0;
            while from < lk.len() {
                from += expand(
                    &ctx, &lk, &rk, &first, from, optional, 3, same, &mut l, &mut r,
                )
                .unwrap();
            }
            let mut want = vec![(0, 0), (1, 1), (2, 2)];
            if optional {
                want.push((3, NO_ROW));
            }
            assert_eq!(l.into_iter().zip(r).collect::<Vec<_>>(), want);
        }
    }

    /// A run expanded a piece at a time through `expand_run` gives the pairs `expand`
    /// gives it whole, and a run of rejected candidates stops at a cancellation within
    /// one poll of candidates, whatever room the caller gave.
    #[test]
    fn a_run_expands_in_pieces_and_stops_at_a_cancellation() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let lk = ids(&[5]);
        let rk = ids(&vec![5i64; 10_000]);
        let first = bounds(&ctx, &lk, &rk).unwrap();
        let odd = |_: usize, r: usize| r % 2 == 1;
        let (mut l, mut r) = (Vec::new(), Vec::new());
        assert_eq!(
            expand(
                &ctx,
                &lk,
                &rk,
                &first,
                0,
                false,
                rk.len(),
                odd,
                &mut l,
                &mut r
            )
            .unwrap(),
            1
        );
        let (mut pl, mut pr) = (Vec::new(), Vec::new());
        let mut at = 0;
        while at < rk.len() {
            at = expand_run(&ctx, 0, at..rk.len(), 300, odd, &mut pl, &mut pr).unwrap();
        }
        assert_eq!((pl, pr), (l, r));
        let tested = std::cell::Cell::new(0usize);
        let cancelling = |_: usize, _: usize| {
            tested.set(tested.get() + 1);
            if tested.get() == 10 {
                ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            false
        };
        let (mut l, mut r) = (Vec::new(), Vec::new());
        let stopped = expand(
            &ctx,
            &lk,
            &rk,
            &first,
            0,
            false,
            rk.len(),
            cancelling,
            &mut l,
            &mut r,
        );
        assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");
        assert!(tested.get() <= 10 + POLL, "{}", tested.get());
        // the same from a run expanded alone, with the cancellation cleared first
        ctx.cancel
            .store(false, std::sync::atomic::Ordering::Relaxed);
        tested.set(0);
        let stopped = expand_run(&ctx, 0, 0..rk.len(), rk.len(), cancelling, &mut l, &mut r);
        assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");
        assert!(
            tested.get() >= 10 && tested.get() <= 10 + POLL,
            "{}",
            tested.get()
        );
    }

    /// The one-pass zipper gives the pairs the lower-bound expansion gives, with runs on
    /// both sides, keys only one side has and a compatibility test.
    #[test]
    fn the_zipper_agrees_with_the_lower_bound_expansion() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let lk = ids(&[1, 2, 2, 4, 5, 5, 5, 9, 9]);
        let rk = ids(&[0, 2, 2, 2, 3, 5, 6, 6, 9, 9]);
        let first = bounds(&ctx, &lk, &rk).unwrap();
        for test in [0usize, 1] {
            let compatible = |l: usize, r: usize| test == 0 || !(l + r).is_multiple_of(3);
            let (mut el, mut er) = (Vec::new(), Vec::new());
            let mut from = 0;
            while from < lk.len() {
                from += expand(
                    &ctx, &lk, &rk, &first, from, false, 1000, compatible, &mut el, &mut er,
                )
                .unwrap();
            }
            let (mut zl, mut zr) = (Vec::new(), Vec::new());
            zip(
                &ctx,
                &lk,
                &rk,
                test == 0,
                compatible,
                |_| Ok(()),
                &mut zl,
                &mut zr,
            )
            .unwrap();
            assert_eq!((zl, zr), (el, er), "test {test}");
        }
        // An exact run whose product exceeds 64 pairs is admitted with its whole product
        // before it is expanded, and then with the pairs so far every POLL candidates,
        // where the first candidate of a run is the zipper's step after the step that
        // found the run. A filtered run admits only the pairs it gave.
        assert_eq!(POLL, 4096, "the admitted counts below assume this poll");
        let long = ids(&vec![3i64; 100]);
        let admitted = std::cell::RefCell::new(Vec::new());
        let record = |pairs: usize| {
            admitted.borrow_mut().push(pairs);
            Ok(())
        };
        let (mut l, mut r) = (Vec::new(), Vec::new());
        zip(
            &ctx,
            &long,
            &long,
            true,
            |_, _| true,
            record,
            &mut l,
            &mut r,
        )
        .unwrap();
        assert_eq!(l.len(), 10_000);
        assert_eq!(admitted.take(), vec![10_000, 4094, 8190]);
        let (mut l, mut r) = (Vec::new(), Vec::new());
        zip(
            &ctx,
            &long,
            &long,
            false,
            |a, b| a == b,
            record,
            &mut l,
            &mut r,
        )
        .unwrap();
        assert_eq!(l.len(), 100);
        assert!(l.iter().zip(&r).all(|(a, b)| a == b));
        // 41 pairs of the diagonal before candidate 4094 (row 40, column 94) and 82
        // before candidate 8190 (row 81, column 90)
        assert_eq!(admitted.take(), vec![41, 82]);
        // A refusal of the product stops the exact join before any pair, and a refusal at
        // a poll stops the filtered join with the pairs it had made.
        let refuse = |pairs: usize| {
            if pairs > 50 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        let (mut l, mut r) = (Vec::new(), Vec::new());
        let refused = zip(
            &ctx,
            &long,
            &long,
            true,
            |_, _| true,
            refuse,
            &mut l,
            &mut r,
        );
        assert!(matches!(refused, Err(Error::Cancelled)), "{refused:?}");
        assert!(l.is_empty());
        let (mut l, mut r) = (Vec::new(), Vec::new());
        let refused = zip(
            &ctx,
            &long,
            &long,
            false,
            |a, b| a == b,
            refuse,
            &mut l,
            &mut r,
        );
        assert!(matches!(refused, Err(Error::Cancelled)), "{refused:?}");
        assert_eq!(l.len(), 82);
        // Runs of unequal lengths end where each side's key changes, and the distinct key
        // after them pairs too. The product admitted is the runs' and not the columns'.
        let mut a = vec![3i64; 100];
        a.push(7);
        let mut b = vec![3i64; 70];
        b.extend([7, 7]);
        let (a, b) = (ids(&a), ids(&b));
        let (mut l, mut r) = (Vec::new(), Vec::new());
        zip(&ctx, &a, &b, true, |_, _| true, record, &mut l, &mut r).unwrap();
        let mut want: Vec<(u32, u32)> = (0..100u32)
            .flat_map(|i| (0..70u32).map(move |j| (i, j)))
            .collect();
        want.extend([(100, 70), (100, 71)]);
        assert_eq!(l.into_iter().zip(r).collect::<Vec<_>>(), want);
        assert_eq!(admitted.take(), vec![7000, 4094]);
        // A run of rejected candidates stops at a cancellation within one poll.
        let tested = std::cell::Cell::new(0usize);
        let cancelling = |_: usize, _: usize| {
            tested.set(tested.get() + 1);
            if tested.get() == 10 {
                ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            false
        };
        let (mut l, mut r) = (Vec::new(), Vec::new());
        let stopped = zip(
            &ctx, &long, &long, false, cancelling, record, &mut l, &mut r,
        );
        assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");
        assert!(
            tested.get() >= 10 && tested.get() <= 10 + POLL,
            "{}",
            tested.get()
        );
        assert!(l.is_empty() && admitted.take().is_empty());
        ctx.cancel
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    #[test]
    fn an_empty_right_column_matches_nothing() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let lk = ids(&[1, 2]);
        let first = bounds(&ctx, &lk, &[]).unwrap();
        assert_eq!(count(&ctx, &lk, &[], false).unwrap(), (0, 0));
        assert_eq!(count(&ctx, &lk, &[], true).unwrap(), (2, 0));
        assert_eq!(filter(&lk, &[], &first, false), vec![true, true]);
        let (mut l, mut r) = (Vec::new(), Vec::new());
        assert_eq!(
            expand(
                &ctx,
                &lk,
                &[],
                &first,
                0,
                true,
                10,
                |_, _| true,
                &mut l,
                &mut r
            )
            .unwrap(),
            2
        );
        assert_eq!((l, r), (vec![0, 1], vec![NO_ROW, NO_ROW]));
    }

    #[test]
    fn optional_count_checks_duplicates_across_poll_boundaries() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        let mut right = ids(&(0..(POLL as i64 + 3)).collect::<Vec<_>>());
        let left = ids(&[1, POLL as i64 - 1, POLL as i64 + 1]);
        ctx.mem_limit = 1;
        assert_eq!(count(&ctx, &left, &right, true).unwrap(), (3, POLL + 1));
        // This pair straddles two checks of cancellation and the deadline.
        right[POLL] = right[POLL - 1];
        assert!(matches!(
            count(&ctx, &left, &right, true),
            Err(Error::BudgetExceeded(_))
        ));
        ctx.mem_limit = 1 << 20;
        assert_eq!(count(&ctx, &left, &right, true).unwrap(), (4, POLL + 1));
        assert_eq!(count(&ctx, &left, &right, false).unwrap(), (4, POLL + 1));
    }

    #[test]
    fn anti_keep_matches_bounds_and_filter_across_all_strategies() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());

        // Empty sides, small zipper, galloping a >> b, galloping b >> a, and 4-lane zipper
        // including long duplicate runs that straddle lane boundaries.
        let mut dup_a = Vec::with_capacity(5000);
        for k in 0..500 {
            for _ in 0..10 {
                dup_a.push(k * 3);
            }
        }
        let mut dup_b = Vec::with_capacity(5000);
        for k in 0..500 {
            if k % 2 == 0 {
                for _ in 0..10 {
                    dup_b.push(k * 3);
                }
            } else {
                for _ in 0..10 {
                    dup_b.push(k * 3 + 1);
                }
            }
        }
        let cases: Vec<(Vec<i64>, Vec<i64>)> = vec![
            (vec![], vec![]),
            (vec![], vec![1, 2, 3]),
            (vec![1, 2, 3], vec![]),
            (
                vec![1, 2, 2, 4, 5, 5, 5, 9],
                vec![0, 2, 2, 2, 3, 5, 6, 6, 9, 9],
            ),
            ((0..100).map(|i| i * 10).collect(), (0..2000).collect()),
            ((0..2000).collect(), (0..100).map(|i| i * 10).collect()),
            (
                (0..3000).map(|i| i * 2).collect(),
                (0..3000).map(|i| i * 3).collect(),
            ),
            (dup_a, dup_b),
            (vec![7; 4500], vec![7; 4500]),
            (
                vec![7; 4500],
                vec![6; 2250].into_iter().chain(vec![7; 2250]).collect(),
            ),
            (
                vec![7; 4500],
                vec![6; 2250].into_iter().chain(vec![8; 2250]).collect(),
            ),
        ];

        for (a_vals, b_vals) in cases {
            let a = ids(&a_vals);
            let b = ids(&b_vals);
            let first = bounds(&ctx, &a, &b).unwrap();
            let expected = filter(&a, &b, &first, false);
            let actual = anti_keep(&ctx, &a, &b).unwrap();
            assert_eq!(
                actual,
                expected,
                "mismatch for len ({}, {})",
                a.len(),
                b.len()
            );
        }
    }
}
