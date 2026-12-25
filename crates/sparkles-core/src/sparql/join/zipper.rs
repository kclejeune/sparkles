//! Lower bounds of one sorted id column in another, the first step of merge left joins
//! and merge anti joins.

use super::gallop;
use crate::error::Result;
use crate::id::Id;
use crate::sparql::ctx::Ctx;

/// Zipper steps between cancellation checks.
const ZIP_CHECK_STEPS: usize = 65536;
/// Zippers run side by side over separate parts of the inputs.
const ZIP_LANES: usize = 4;
/// Inputs with fewer rows than this are merged by one zipper.
const ZIP_LANES_MIN_ROWS: usize = 4096;

/// For each id of the sorted column `a`, the index of the first id of the sorted column
/// `b` that is not less than it (`b.len()` when there is none).
///
/// When one column is much larger than the other, it gallops over the larger one: over
/// `b` from each row of `a`, or over `a` from each row of `b`, filling the rows of `a`
/// between two rows of `b` with the bound they share. Otherwise it runs a branch-free
/// zipper, where each step advances the side with the smaller id. A zipper step depends on
/// the ids that the previous step read, so one zipper waits for a load on every step.
/// Larger inputs are therefore split at [`ZIP_LANES`] points of the merged order, and the
/// independent zippers of the parts advance in the same loop, which lets the CPU overlap
/// their loads. Each part's rows of `b` end at the lower bound of the next part's first
/// row of `a`, which bounds every lower bound inside the part. The inner loops stop for a
/// cancellation check every [`ZIP_CHECK_STEPS`] steps and make no calls.
pub(crate) fn lower_bounds(ctx: &Ctx, a: &[Id], b: &[Id]) -> Result<Vec<u32>> {
    let end = crate::sparql::table::row_end(b.len())?;
    let mut first = vec![end; a.len()];
    if b.len() > 8 * a.len() {
        let mut j = 0;
        for (i, &x) in a.iter().enumerate() {
            if i.is_multiple_of(ZIP_CHECK_STEPS) {
                ctx.check()?;
            }
            if j < b.len() && b[j] < x {
                j = gallop(b, j, |y| *y < x);
            }
            first[i] = j as u32;
        }
        return Ok(first);
    }
    if a.len() > 8 * b.len() {
        // The rows of `a` below each row of `b`, and then the rows equal to it, which
        // take the first row of its run of equal keys.
        let mut i = 0;
        let mut run = 0;
        for (j, &y) in b.iter().enumerate() {
            if j.is_multiple_of(ZIP_CHECK_STEPS) {
                ctx.check()?;
            }
            if j == 0 || b[j - 1] != y {
                run = j;
            }
            let below = gallop(a, i, |x| *x < y);
            let equal = gallop(a, below, |x| *x <= y);
            first[i..below].fill(j as u32);
            first[below..equal].fill(run as u32);
            i = equal;
        }
        return Ok(first);
    }
    if a.len() + b.len() < ZIP_LANES_MIN_ROWS {
        zip_lower_bounds(ctx, a, b, &mut first, 0, 0)?;
        return Ok(first);
    }
    // Part k starts at the first row of `a` at which the zipper has taken k/ZIP_LANES of
    // its a.len() + b.len() steps. The step count before row i is i plus its lower bound.
    let total = a.len() + b.len();
    let mut start = [(0, 0); ZIP_LANES + 1];
    for (k, s) in start.iter_mut().enumerate().skip(1) {
        let target = total * k / ZIP_LANES;
        let (mut lo, mut hi) = (0, a.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if mid + b.partition_point(|y| *y < a[mid]) < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        *s = if lo < a.len() {
            (lo, b.partition_point(|y| *y < a[lo]))
        } else {
            (a.len(), b.len())
        };
    }
    let (mut i, mut j) = ([0; ZIP_LANES], [0; ZIP_LANES]);
    let (mut end_a, mut end_b) = ([0; ZIP_LANES], [0; ZIP_LANES]);
    for k in 0..ZIP_LANES {
        (i[k], j[k]) = start[k];
        (end_a[k], end_b[k]) = start[k + 1];
    }
    // all parts together until one of them runs out of rows on either side
    loop {
        ctx.check()?;
        let mut steps = ZIP_CHECK_STEPS / ZIP_LANES;
        for k in 0..ZIP_LANES {
            steps = steps.min(end_a[k] - i[k]).min(end_b[k] - j[k]);
        }
        if steps == 0 {
            break;
        }
        for _ in 0..steps {
            for k in 0..ZIP_LANES {
                let (x, y) = (a[i[k]], b[j[k]]);
                first[i[k]] = j[k] as u32;
                i[k] += (x <= y) as usize;
                j[k] += (x > y) as usize;
            }
        }
    }
    // then each part's remaining rows alone
    for k in 0..ZIP_LANES {
        let (ea, eb) = (end_a[k], end_b[k]);
        zip_lower_bounds(ctx, &a[..ea], &b[..eb], &mut first[..ea], i[k], j[k])?;
    }
    Ok(first)
}

/// One zipper of [`lower_bounds`] from rows `i` of `a` and `j` of `b`. Rows of `a` left
/// when `b` runs out get `b.len()`.
fn zip_lower_bounds(
    ctx: &Ctx,
    a: &[Id],
    b: &[Id],
    first: &mut [u32],
    mut i: usize,
    mut j: usize,
) -> Result<()> {
    while i < a.len() && j < b.len() {
        ctx.check()?;
        // every step advances i or j by one, so these many steps stay in bounds
        let steps = (a.len() - i).min(b.len() - j).min(ZIP_CHECK_STEPS);
        for _ in 0..steps {
            let (x, y) = (a[i], b[j]);
            first[i] = j as u32;
            i += (x <= y) as usize;
            j += (x > y) as usize;
        }
    }
    first[i..a.len()].fill(crate::sparql::table::row_end(b.len())?);
    Ok(())
}

/// Which rows of the sorted column `a` have no equal id in the sorted column `b`.
///
/// Uses the same galloping and [`ZIP_LANES`]-way branch-free zipper strategy as
/// [`lower_bounds`], writing the 1-byte keep mask directly without allocating an
/// intermediate lower-bound vector or reloading `b` in a second pass.
pub(crate) fn anti_keep(ctx: &Ctx, a: &[Id], b: &[Id]) -> Result<Vec<bool>> {
    if a.is_empty() {
        return Ok(Vec::new());
    }
    let mut keep = vec![true; a.len()];
    if b.is_empty() {
        return Ok(keep);
    }
    if b.len() > 8 * a.len() {
        let mut j = 0;
        for (i, &x) in a.iter().enumerate() {
            if i.is_multiple_of(ZIP_CHECK_STEPS) {
                ctx.check()?;
            }
            if j < b.len() && b[j] < x {
                j = gallop(b, j, |y| *y < x);
            }
            keep[i] = j >= b.len() || b[j] != x;
        }
        return Ok(keep);
    }
    if a.len() > 8 * b.len() {
        let mut i = 0;
        for (j, &y) in b.iter().enumerate() {
            if j.is_multiple_of(ZIP_CHECK_STEPS) {
                ctx.check()?;
            }
            if j > 0 && b[j - 1] == y {
                continue;
            }
            let below = gallop(a, i, |x| *x < y);
            let equal = gallop(a, below, |x| *x <= y);
            keep[below..equal].fill(false);
            i = equal;
            if i == a.len() {
                break;
            }
        }
        return Ok(keep);
    }
    if a.len() + b.len() < ZIP_LANES_MIN_ROWS {
        zip_anti_keep(ctx, a, b, None, &mut keep, 0, 0)?;
        return Ok(keep);
    }
    let total = a.len() + b.len();
    let mut start = [(0, 0); ZIP_LANES + 1];
    for (k, s) in start.iter_mut().enumerate().skip(1) {
        let target = total * k / ZIP_LANES;
        let (mut lo, mut hi) = (0, a.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if mid + b.partition_point(|y| *y < a[mid]) < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        *s = if lo < a.len() {
            (lo, b.partition_point(|y| *y < a[lo]))
        } else {
            (a.len(), b.len())
        };
    }
    let (mut i, mut j) = ([0; ZIP_LANES], [0; ZIP_LANES]);
    let (mut end_a, mut end_b) = ([0; ZIP_LANES], [0; ZIP_LANES]);
    for k in 0..ZIP_LANES {
        (i[k], j[k]) = start[k];
        (end_a[k], end_b[k]) = start[k + 1];
    }
    loop {
        ctx.check()?;
        let mut steps = ZIP_CHECK_STEPS / ZIP_LANES;
        for k in 0..ZIP_LANES {
            steps = steps.min(end_a[k] - i[k]).min(end_b[k] - j[k]);
        }
        if steps == 0 {
            break;
        }
        for _ in 0..steps {
            for k in 0..ZIP_LANES {
                let (x, y) = (a[i[k]], b[j[k]]);
                keep[i[k]] = x != y;
                i[k] += (x <= y) as usize;
                j[k] += (x > y) as usize;
            }
        }
    }
    for k in 0..ZIP_LANES {
        let (ea, eb) = (end_a[k], end_b[k]);
        zip_anti_keep(
            ctx,
            &a[..ea],
            &b[..eb],
            b.get(eb).copied(),
            &mut keep[..ea],
            i[k],
            j[k],
        )?;
    }
    Ok(keep)
}

/// One branch-free anti-join zipper lane over `a[i..]` and `b[j..]`. When `b` runs out
/// before `a`, a key in `a[i..]` can still match `sentinel` (the first element of `b`
/// after this lane's slice, when a duplicate key in `a` straddles a lane boundary).
fn zip_anti_keep(
    ctx: &Ctx,
    a: &[Id],
    b: &[Id],
    sentinel: Option<Id>,
    keep: &mut [bool],
    mut i: usize,
    mut j: usize,
) -> Result<()> {
    while i < a.len() && j < b.len() {
        ctx.check()?;
        let steps = (a.len() - i).min(b.len() - j).min(ZIP_CHECK_STEPS);
        for _ in 0..steps {
            let (x, y) = (a[i], b[j]);
            keep[i] = x != y;
            i += (x <= y) as usize;
            j += (x > y) as usize;
        }
    }
    if i < a.len() {
        match sentinel {
            Some(s) => {
                let rows = a[i..].chunks(ZIP_CHECK_STEPS);
                for (a, keep) in rows.zip(keep[i..].chunks_mut(ZIP_CHECK_STEPS)) {
                    ctx.check()?;
                    for (k, x) in keep.iter_mut().zip(a) {
                        *k = *x != s;
                    }
                }
            }
            None => keep[i..a.len()].fill(true),
        }
    }
    Ok(())
}

/// Which rows of the sorted column `a` have an equal id in the sorted column `b`.
///
/// Uses the same galloping and [`ZIP_LANES`]-way branch-free zipper strategy as
/// [`anti_keep`], writing the 1-byte keep mask directly without allocating an
/// intermediate lower-bound vector.
pub(crate) fn semi_keep(ctx: &Ctx, a: &[Id], b: &[Id]) -> Result<Vec<bool>> {
    if a.is_empty() {
        return Ok(Vec::new());
    }
    let mut keep = vec![false; a.len()];
    if b.is_empty() {
        return Ok(keep);
    }
    if b.len() > 8 * a.len() {
        let mut j = 0;
        for (i, &x) in a.iter().enumerate() {
            if i.is_multiple_of(ZIP_CHECK_STEPS) {
                ctx.check()?;
            }
            if j < b.len() && b[j] < x {
                j = gallop(b, j, |y| *y < x);
            }
            keep[i] = j < b.len() && b[j] == x;
        }
        return Ok(keep);
    }
    if a.len() > 8 * b.len() {
        let mut i = 0;
        for (j, &y) in b.iter().enumerate() {
            if j.is_multiple_of(ZIP_CHECK_STEPS) {
                ctx.check()?;
            }
            if j > 0 && b[j - 1] == y {
                continue;
            }
            let below = gallop(a, i, |x| *x < y);
            let equal = gallop(a, below, |x| *x <= y);
            keep[below..equal].fill(true);
            i = equal;
            if i == a.len() {
                break;
            }
        }
        return Ok(keep);
    }
    if a.len() + b.len() < ZIP_LANES_MIN_ROWS {
        zip_semi_keep(ctx, a, b, None, &mut keep, 0, 0)?;
        return Ok(keep);
    }
    let total = a.len() + b.len();
    let mut start = [(0, 0); ZIP_LANES + 1];
    for (k, s) in start.iter_mut().enumerate().skip(1) {
        let target = total * k / ZIP_LANES;
        let (mut lo, mut hi) = (0, a.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if mid + b.partition_point(|y| *y < a[mid]) < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        *s = if lo < a.len() {
            (lo, b.partition_point(|y| *y < a[lo]))
        } else {
            (a.len(), b.len())
        };
    }
    let (mut i, mut j) = ([0; ZIP_LANES], [0; ZIP_LANES]);
    let (mut end_a, mut end_b) = ([0; ZIP_LANES], [0; ZIP_LANES]);
    for k in 0..ZIP_LANES {
        (i[k], j[k]) = start[k];
        (end_a[k], end_b[k]) = start[k + 1];
    }
    loop {
        ctx.check()?;
        let mut steps = ZIP_CHECK_STEPS / ZIP_LANES;
        for k in 0..ZIP_LANES {
            steps = steps.min(end_a[k] - i[k]).min(end_b[k] - j[k]);
        }
        if steps == 0 {
            break;
        }
        for _ in 0..steps {
            for k in 0..ZIP_LANES {
                let (x, y) = (a[i[k]], b[j[k]]);
                keep[i[k]] = x == y;
                i[k] += (x <= y) as usize;
                j[k] += (x > y) as usize;
            }
        }
    }
    for k in 0..ZIP_LANES {
        let (ea, eb) = (end_a[k], end_b[k]);
        zip_semi_keep(
            ctx,
            &a[..ea],
            &b[..eb],
            b.get(eb).copied(),
            &mut keep[..ea],
            i[k],
            j[k],
        )?;
    }
    Ok(keep)
}

fn zip_semi_keep(
    ctx: &Ctx,
    a: &[Id],
    b: &[Id],
    sentinel: Option<Id>,
    keep: &mut [bool],
    mut i: usize,
    mut j: usize,
) -> Result<()> {
    while i < a.len() && j < b.len() {
        ctx.check()?;
        let steps = (a.len() - i).min(b.len() - j).min(ZIP_CHECK_STEPS);
        for _ in 0..steps {
            let (x, y) = (a[i], b[j]);
            keep[i] = x == y;
            i += (x <= y) as usize;
            j += (x > y) as usize;
        }
    }
    if i < a.len()
        && let Some(s) = sentinel
    {
        for (idx, r) in (i..a.len()).enumerate() {
            if idx.is_multiple_of(ZIP_CHECK_STEPS) {
                ctx.check()?;
            }
            keep[r] = a[r] == s;
        }
    }
    Ok(())
}

/// Count how many rows of the sorted column `a` have an equal id in the sorted column `b`,
/// counting each qualifying occurrence in `a` regardless of multiplicity in `b`, with zero
/// heap allocation.
pub(crate) fn semi_count(ctx: &Ctx, a: &[Id], b: &[Id]) -> Result<usize> {
    if a.is_empty() || b.is_empty() {
        return Ok(0);
    }
    if b.len() > 8 * a.len() {
        let mut count = 0usize;
        let mut j = 0;
        for (i, &x) in a.iter().enumerate() {
            if i.is_multiple_of(ZIP_CHECK_STEPS) {
                ctx.check()?;
            }
            if j < b.len() && b[j] < x {
                j = gallop(b, j, |y| *y < x);
            }
            count += (j < b.len() && b[j] == x) as usize;
        }
        return Ok(count);
    }
    if a.len() > 8 * b.len() {
        let mut count = 0usize;
        let mut i = 0;
        for (j, &y) in b.iter().enumerate() {
            if j.is_multiple_of(ZIP_CHECK_STEPS) {
                ctx.check()?;
            }
            if j > 0 && b[j - 1] == y {
                continue;
            }
            let below = gallop(a, i, |x| *x < y);
            let equal = gallop(a, below, |x| *x <= y);
            count += equal - below;
            i = equal;
            if i == a.len() {
                break;
            }
        }
        return Ok(count);
    }
    if a.len() + b.len() < ZIP_LANES_MIN_ROWS {
        return zip_semi_count(ctx, a, b, None, 0, 0);
    }
    let total = a.len() + b.len();
    let mut start = [(0, 0); ZIP_LANES + 1];
    for (k, s) in start.iter_mut().enumerate().skip(1) {
        let target = total * k / ZIP_LANES;
        let (mut lo, mut hi) = (0, a.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if mid + b.partition_point(|y| *y < a[mid]) < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        *s = if lo < a.len() {
            (lo, b.partition_point(|y| *y < a[lo]))
        } else {
            (a.len(), b.len())
        };
    }
    let (mut i, mut j) = ([0; ZIP_LANES], [0; ZIP_LANES]);
    let (mut end_a, mut end_b) = ([0; ZIP_LANES], [0; ZIP_LANES]);
    for k in 0..ZIP_LANES {
        (i[k], j[k]) = start[k];
        (end_a[k], end_b[k]) = start[k + 1];
    }
    let mut count = 0usize;
    loop {
        ctx.check()?;
        let mut steps = ZIP_CHECK_STEPS / ZIP_LANES;
        for k in 0..ZIP_LANES {
            steps = steps.min(end_a[k] - i[k]).min(end_b[k] - j[k]);
        }
        if steps == 0 {
            break;
        }
        for _ in 0..steps {
            for k in 0..ZIP_LANES {
                let (x, y) = (a[i[k]], b[j[k]]);
                count += (x == y) as usize;
                i[k] += (x <= y) as usize;
                j[k] += (x > y) as usize;
            }
        }
    }
    for k in 0..ZIP_LANES {
        let (ea, eb) = (end_a[k], end_b[k]);
        count += zip_semi_count(ctx, &a[..ea], &b[..eb], b.get(eb).copied(), i[k], j[k])?;
    }
    Ok(count)
}

fn zip_semi_count(
    ctx: &Ctx,
    a: &[Id],
    b: &[Id],
    sentinel: Option<Id>,
    mut i: usize,
    mut j: usize,
) -> Result<usize> {
    let mut count = 0usize;
    while i < a.len() && j < b.len() {
        ctx.check()?;
        let steps = (a.len() - i).min(b.len() - j).min(ZIP_CHECK_STEPS);
        for _ in 0..steps {
            let (x, y) = (a[i], b[j]);
            count += (x == y) as usize;
            i += (x <= y) as usize;
            j += (x > y) as usize;
        }
    }
    if i < a.len()
        && let Some(s) = sentinel
    {
        for (idx, &x) in a[i..].iter().enumerate() {
            if idx.is_multiple_of(ZIP_CHECK_STEPS) {
                ctx.check()?;
            }
            count += (x == s) as usize;
        }
    }
    Ok(count)
}

/// Count how many rows of the sorted column `a` have no equal id in the sorted column `b`,
/// counting each qualifying occurrence in `a` with zero heap allocation.
pub(crate) fn anti_count(ctx: &Ctx, a: &[Id], b: &[Id]) -> Result<usize> {
    Ok(a.len() - semi_count(ctx, a, b)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::sparql::ctx::CHECKS;
    use crate::store::{Store, StoreOptions};
    use std::sync::atomic::Ordering;

    /// The cancellation checks that `f` makes.
    fn checks<T>(f: impl FnOnce() -> T) -> (T, u64) {
        let before = CHECKS.with(|n| n.get());
        let out = f();
        (out, (CHECKS.with(|n| n.get()) - before) as u64)
    }

    /// Galloping over a much longer `b` checks every [`ZIP_CHECK_STEPS`] rows of `a`.
    #[test]
    fn lower_bounds_check_while_galloping_over_b() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let n = 2 * ZIP_CHECK_STEPS + 1;
        let a: Vec<Id> = (0..n as u64).map(|i| Id(9 * i)).collect();
        let b: Vec<Id> = (0..9 * n as u64).map(Id).collect();
        let (first, seen) = checks(|| lower_bounds(&ctx, &a, &b).unwrap());
        assert_eq!(seen, 3);
        assert!(first.iter().enumerate().all(|(i, &j)| j as usize == 9 * i));
        ctx.cancel.store(true, Ordering::Relaxed);
        assert!(matches!(lower_bounds(&ctx, &a, &b), Err(Error::Cancelled)));
    }

    /// The rows of a lane that are left when its part of `b` has run out are compared
    /// with the sentinel, with a check every [`ZIP_CHECK_STEPS`] rows.
    #[test]
    fn anti_keep_checks_in_the_sentinel_tail() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        // one zipper step uses up `b`, and the last row equals the sentinel
        let n = 2 * ZIP_CHECK_STEPS + 1;
        let a: Vec<Id> = (1..=n as u64).map(Id).collect();
        let run = |keep: &mut [bool]| {
            let sentinel = Some(Id(n as u64));
            zip_anti_keep(&ctx, &a, &[Id(0)], sentinel, keep, 0, 0)
        };
        let mut keep = vec![false; n];
        let (r, seen) = checks(|| run(&mut keep));
        r.unwrap();
        // one check of the zipper and three of the tail
        assert_eq!(seen, 4);
        assert!(keep[..n - 1].iter().all(|k| *k) && !keep[n - 1]);
        ctx.cancel.store(true, Ordering::Relaxed);
        assert!(matches!(run(&mut keep), Err(Error::Cancelled)));
    }
}
