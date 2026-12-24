//! Optional reconstruction on sealed projection inputs. The coordinator owns
//! the meter. Workers never grow a buffer beyond its admitted capacity.
use super::*;

fn workers(limits: &Limits, n: usize) -> usize {
    let grain = if cfg!(test) { 2 } else { 512 };
    if limits.charge.is_some()
        || limits.cancelled.is_some()
        || limits.deadline.is_some()
        || limits.dl_work.is_some()
        || limits.dl_attempt_work.is_some()
        || limits.dl_attempt_width.is_some()
    {
        return 1;
    }
    threads_of(limits).min(n.div_ceil(grain)).max(1)
}

fn chunks<T: Send>(out: &mut [T], threads: usize, run: impl Fn(usize, &mut [T]) + Sync) {
    if threads == 1 || out.is_empty() {
        run(0, out);
        return;
    }
    let size = out.len().div_ceil(threads);
    helpers::scope(|scope| {
        let mut parts = out.chunks_mut(size).enumerate();
        let (_, first) = parts.next().unwrap();
        for (i, part) in parts {
            let run = &run;
            scope.spawn(move || run(i * size, part));
        }
        run(0, first);
    });
}

// Sparse, generation-stamped membership and a discovery queue. The bound is
// independent of the signature. Wide roots use the ordinary checked walk.
const WIDTH: usize = 4096;
struct Walk {
    stamps: Vec<(u32, u32)>,
    queue: Vec<u32>,
    generation: u32,
}

impl Walk {
    fn admit<'a, 'm>(meter: &'a Meter<'m>, threads: usize) -> Option<MeterGuard<'a, 'm>> {
        MeterGuard::admit(meter, threads.checked_mul(WIDTH * 5 * size_of::<u32>())?)
    }

    fn new() -> Self {
        Self {
            stamps: vec![(0, 0); 2 * WIDTH],
            queue: Vec::with_capacity(WIDTH),
            generation: 0,
        }
    }

    fn reset(&mut self) {
        self.queue.clear();
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.stamps.fill((0, 0));
            self.generation = 1;
        }
    }

    #[inline]
    fn add(&mut self, id: u32) -> Option<()> {
        let mut slot = (id.wrapping_mul(0x9e3779b9) >> (32 - (2 * WIDTH).ilog2())) as usize;
        loop {
            let entry = &mut self.stamps[slot];
            if entry.0 != self.generation {
                if self.queue.len() == WIDTH {
                    return None;
                }
                *entry = (self.generation, id);
                self.queue.push(id);
                return Some(());
            }
            if entry.1 == id {
                return Some(());
            }
            slot = (slot + 1) & (2 * WIDTH - 1);
        }
    }

    fn descendants(&mut self, tax: &Taxonomy, node: usize) -> Option<()> {
        self.reset();
        self.add(node as u32)?;
        let mut i = 0;
        while i < self.queue.len() {
            for &child in &tax.node(self.queue[i] as usize).children {
                self.add(child as u32)?;
            }
            i += 1;
        }
        Some(())
    }
}

/// Every node owns a contiguous range of original class IDs and a second
/// range of R proxies. L proxies can start walks but never appear in a column.
pub(super) struct Dense<'a, 'm> {
    offsets: Vec<(usize, usize)>,
    classes: Vec<u32>,
    targets: Vec<u32>,
    cols: Vec<Vec<u32>>,
    charge: MeterGuard<'a, 'm>,
}

impl Dense<'_, '_> {
    pub(super) fn classes(&self, n: usize) -> &[u32] {
        &self.classes[self.offsets[n].0..self.offsets[n + 1].0]
    }

    pub(super) fn targets(&self, n: usize) -> &[u32] {
        &self.targets[self.offsets[n].1..self.offsets[n + 1].1]
    }

    /// Transfer a single-owner column and its existing charge. Equivalences
    /// and joint nodes shared with R probes still need the sealed copy.
    pub(super) fn take_single(&mut self, n: usize) -> Option<(usize, Vec<u32>)> {
        let &[cid] = self.classes(n) else {
            return None;
        };
        if !self.targets(n).is_empty() {
            return None;
        }
        let col = std::mem::take(&mut self.cols[n]);
        self.charge.bytes -= vec_bytes(&col);
        Some((cid as usize, col))
    }

    pub(super) fn column(&self, n: usize) -> &[u32] {
        &self.cols[n]
    }
}

pub(super) fn dense<'a, 'm>(
    tax: &Taxonomy,
    class_id: &FxHashMap<&str, u32>,
    core: bool,
    meter: &'a Meter<'m>,
    limits: &Limits,
) -> Result<Option<Dense<'a, 'm>>, Error> {
    let n = tax.nodes().len();
    let threads = workers(limits, n);
    if threads == 1 || n > u32::MAX as usize {
        return Ok(None);
    }
    let scope = MeterScope::new(meter);
    let start = meter.mark();
    let make = || -> Result<_, Error> {
        let mut offsets = vec_with_cap_admitted(meter, n + 1, limits)?;
        let mut classes = Vec::new();
        let mut targets = Vec::new();
        offsets.push((0, 0));
        for node in tax.nodes() {
            for c in &node.classes {
                if let Some(&cid) = class_id.get(c.as_str()) {
                    admit(meter.push(&mut classes, cid), limits)?;
                } else if let Some(t) = proxy_id(c, "R:") {
                    admit(meter.push(&mut targets, t), limits)?;
                }
            }
            offsets.push((classes.len(), targets.len()));
        }
        let mut cols = vec_filled_admitted(meter, n, Vec::<u32>::new(), limits)?;
        let scratch = MeterScope::new(meter);
        let mut counts = vec_filled_admitted(meter, n, 0usize, limits)?;
        let _walks = Walk::admit(meter, threads).ok_or_else(|| mem_err(limits))?;
        let range = |i: usize| &classes[offsets[i].0..offsets[i + 1].0];
        chunks(&mut counts, threads, |at, counts| {
            let mut walk = Walk::new();
            for (i, count) in counts.iter_mut().enumerate() {
                let n = at + i;
                if n <= taxonomy::BOTTOM_NODE
                    || ((!core || range(n).is_empty()) && offsets[n].1 == offsets[n + 1].1)
                {
                    continue;
                }
                *count = if walk.descendants(tax, n).is_some() {
                    walk.queue.iter().map(|&x| range(x as usize).len()).sum()
                } else {
                    usize::MAX
                };
            }
        });
        for (i, (&count, col)) in counts.iter().zip(&mut cols).enumerate() {
            if count == usize::MAX {
                let descs = walk_descendants_checked(tax, i, meter, limits)?
                    .ok_or_else(|| mem_err(limits))?;
                for &x in std::iter::once(&i).chain(&descs) {
                    extend_slice_admitted(meter, col, range(x), limits)?;
                }
                let bytes = vec_bytes(&descs);
                drop(descs);
                meter.free(bytes);
            } else if count > 0 {
                admit(meter.grow(count * size_of::<u32>()), limits)?;
                *col = Vec::with_capacity(count);
            }
        }
        chunks(&mut cols, threads, |at, cols| {
            let mut walk = Walk::new();
            for (i, col) in cols.iter_mut().enumerate() {
                let n = at + i;
                if counts[n] == 0 {
                    continue;
                }
                if counts[n] != usize::MAX {
                    walk.descendants(tax, n).expect("same sealed taxonomy");
                    for &x in &walk.queue {
                        col.extend_from_slice(range(x as usize));
                    }
                    debug_assert_eq!(col.len(), counts[n]);
                }
                col.sort_unstable();
                col.dedup();
            }
        });
        drop((_walks, counts));
        scratch.settle(0, cols.iter().map(vec_bytes).sum());
        Ok((offsets, classes, targets, cols))
    };
    match make() {
        Ok((offsets, classes, targets, cols)) => {
            let bytes = meter.mark() - start;
            scope.settle(0, bytes);
            Ok(Some(Dense {
                offsets,
                classes,
                targets,
                cols,
                charge: MeterGuard { meter, bytes },
            }))
        }
        Err(Error::Memory { .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Count by destination, then fill each range backwards in reverse source
/// order. This uses one offset per destination, independent of worker count.
#[allow(clippy::too_many_arguments)]
pub(super) fn columns(
    base: &[Vec<u32>],
    mirrors: &[Vec<u32>],
    reached: &[Vec<u32>],
    slots: &[Vec<u32>],
    unsat: &[bool],
    skip: impl Fn(usize) -> bool + Sync,
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<Option<Vec<Vec<u32>>>, Error> {
    let threads = workers(limits, base.len());
    if threads == 1 {
        return Ok(None);
    }
    let scope = MeterScope::new(meter);
    let make = || -> Result<_, Error> {
        let mut offsets = vec_filled_admitted(meter, base.len() + 1, 0usize, limits)?;
        let sources = || {
            reached
                .iter()
                .enumerate()
                .filter(|(s, _)| !unsat[*s] && !slots[*s].is_empty())
        };
        for (_, dests) in sources() {
            for &d in dests {
                if !skip(d as usize) {
                    offsets[d as usize] += 1;
                }
            }
        }
        let mut total = 0usize;
        for offset in &mut offsets {
            total = total.checked_add(*offset).ok_or_else(|| mem_err(limits))?;
            *offset = total;
        }
        let mut ids = vec_filled_admitted(meter, total, 0u32, limits)?;
        for (s, dests) in sources().rev() {
            for &d in dests {
                let d = d as usize;
                if !skip(d) {
                    offsets[d] -= 1;
                    ids[offsets[d]] = s as u32;
                }
            }
        }
        let sources_at = |d: usize| &ids[offsets[d]..offsets[d + 1]];
        let mut sizes = vec_filled_admitted(meter, base.len(), 0usize, limits)?;
        chunks(&mut sizes, threads, |at, sizes| {
            for (i, size) in sizes.iter_mut().enumerate() {
                let d = at + i;
                if skip(d) {
                    continue;
                }
                *size = base[d]
                    .iter()
                    .map(|&x| 1 + mirrors[x as usize].len())
                    .chain(sources_at(d).iter().map(|&s| slots[s as usize].len()))
                    .fold(0, usize::saturating_add);
            }
        });
        let mut cols = vec_filled_admitted(meter, base.len(), Vec::new(), limits)?;
        let bytes = sizes
            .iter()
            .copied()
            .try_fold(0usize, usize::checked_add)
            .and_then(|n| n.checked_mul(size_of::<u32>()))
            .ok_or_else(|| mem_err(limits))?;
        admit(meter.grow(bytes), limits)?;
        chunks(&mut cols, threads, |at, cols| {
            for (i, col) in cols.iter_mut().enumerate() {
                let d = at + i;
                if sizes[d] == 0 {
                    continue;
                }
                *col = Vec::with_capacity(sizes[d]);
                for &x in &base[d] {
                    col.push(x);
                    col.extend_from_slice(&mirrors[x as usize]);
                }
                for &s in sources_at(d) {
                    col.extend_from_slice(&slots[s as usize]);
                }
                debug_assert_eq!(col.len(), sizes[d]);
                col.sort_unstable();
                col.dedup();
            }
        });
        Ok((cols, bytes))
    };
    match make() {
        Ok((cols, bytes)) => {
            scope.settle(0, vec_bytes(&cols) + bytes);
            Ok(Some(cols))
        }
        Err(Error::Memory { .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

// Reachability from the top seeds is common to every row. Each remaining
// search is independent, including through cycles. Bound work on dense SCCs
// and leave the input unchanged for the general Tarjan closer on refusal.
fn reach(walk: &mut Walk, subs: &[(bool, Vec<u32>)], seeds: &[u32]) -> Option<bool> {
    walk.reset();
    for &x in seeds {
        walk.add(x)?;
    }
    let mut unsat = false;
    let mut i = 0;
    let mut remaining = 128 * 1024usize;
    while i < walk.queue.len() {
        let (bottom, edges) = &subs[walk.queue[i] as usize];
        unsat |= *bottom;
        remaining = remaining.checked_sub(edges.len())?;
        for &x in edges {
            walk.add(x)?;
        }
        i += 1;
    }
    Some(unsat)
}

pub(super) fn close(
    subs: &mut [(bool, Vec<u32>)],
    top: &[u32],
    meter: &Meter<'_>,
    limits: &Limits,
) -> Option<Vec<u32>> {
    let threads = workers(limits, subs.len());
    if threads == 1 {
        return None;
    }
    let scope = MeterScope::new(meter);
    let _walks = Walk::admit(meter, threads)?;
    let mut walk = Walk::new();
    let top_unsat = reach(&mut walk, subs, top)?;
    walk.queue.sort_unstable();
    let mut closed_top = Vec::new();
    extend_slice_admitted(meter, &mut closed_top, &walk.queue, limits).ok()?;
    drop(walk);
    // Count the exact union, retaining already closed buffers in place.
    let mut sizes = vec_filled_admitted(meter, subs.len(), (false, 0usize), limits).ok()?;
    let wide = AtomicBool::new(false);
    chunks(&mut sizes, threads, |at, sizes| {
        let mut walk = Walk::new();
        for (i, (bottom, size)) in sizes.iter_mut().enumerate() {
            if wide.load(Ordering::Relaxed) {
                break;
            }
            let root = (at + i) as u32;
            let Some(unsat) = reach(&mut walk, subs, &[root]) else {
                wide.store(true, Ordering::Relaxed);
                break;
            };
            *bottom = unsat || top_unsat;
            for &x in &closed_top {
                if walk.add(x).is_none() {
                    wide.store(true, Ordering::Relaxed);
                    return;
                }
            }
            // Every input row is sorted and unique, and its closure
            // contains it. Equal length therefore proves equality.
            if walk.queue.len() != subs[at + i].1.len() {
                *size = walk.queue.len();
            }
        }
    });
    if wide.into_inner() {
        return None;
    }
    let mut changed = vec_filled_admitted(meter, subs.len(), Vec::new(), limits).ok()?;
    let bytes = sizes
        .iter()
        .map(|s| s.1)
        .try_fold(0usize, usize::checked_add)?
        .checked_mul(size_of::<u32>())?;
    if !meter.grow(bytes) {
        return None;
    }
    chunks(&mut changed, threads, |at, rows| {
        let mut walk = Walk::new();
        for (i, row) in rows.iter_mut().enumerate() {
            let n = at + i;
            if sizes[n].1 == 0 {
                continue;
            }
            reach(&mut walk, subs, &[n as u32]).expect("same sealed rows");
            for &x in &closed_top {
                walk.add(x).expect("same closed top");
            }
            debug_assert_eq!(walk.queue.len(), sizes[n].1);
            walk.queue.sort_unstable();
            *row = walk.queue.to_vec();
        }
    });
    let mut dropped = 0;
    for ((slot, row), (bottom, _)) in subs.iter_mut().zip(changed).zip(sizes) {
        slot.0 = bottom;
        if !row.is_empty() {
            dropped += vec_bytes(&slot.1);
            slot.1 = row;
        }
    }
    drop(_walks);
    scope.settle(dropped, bytes + vec_bytes(&closed_top));
    Some(closed_top)
}

/// An empty list of non-neutral operands denotes top for an intersection
/// and bottom for a union. A present but empty operand is a real empty row.
pub(super) struct Level<'a, 'm> {
    pub rows: Vec<(bool, Vec<u32>)>,
    _headers: MeterGuard<'a, 'm>,
}

// Scan the shortest sorted operand and advance each other slice only
// forwards. A worker reuses its cursors across rows, independent of how
// many IDs the operands contain. None means all operands were neutral.
fn intersection<'r>(
    operands: impl Iterator<Item = &'r [u32]>,
    cursors: &mut Vec<&'r [u32]>,
    mut emit: impl FnMut(u32),
) -> Option<usize> {
    cursors.clear();
    cursors.extend(operands);
    let (index, _) = cursors.iter().enumerate().min_by_key(|(_, r)| r.len())?;
    let first = cursors.swap_remove(index);
    let mut count = 0;
    'candidate: for &x in first {
        for other in &mut *cursors {
            while other.first().is_some_and(|&y| y < x) {
                *other = &other[1..];
            }
            let Some(&y) = other.first() else {
                break 'candidate;
            };
            if y != x {
                continue 'candidate;
            }
        }
        emit(x);
        count += 1;
    }
    Some(count)
}

#[cfg(test)]
pub(super) static FAIL_LEVEL_ALLOC: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
pub(super) static FAIL_LEVEL_ALLOC_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());
#[cfg(test)]
thread_local! {
    pub(super) static IN_ALLOC_FAIL_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn try_vec_exact<T>(cap: usize) -> Option<Vec<T>> {
    #[cfg(test)]
    {
        let mut cur = FAIL_LEVEL_ALLOC.load(std::sync::atomic::Ordering::Acquire);
        while cur != 0 {
            match FAIL_LEVEL_ALLOC.compare_exchange_weak(
                cur,
                cur - 1,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            ) {
                Ok(_) => {
                    if cur == 1 {
                        return None;
                    }
                    break;
                }
                Err(next) => cur = next,
            }
        }
    }
    let mut vec = Vec::new();
    vec.try_reserve_exact(cap).ok()?;
    Some(vec)
}

fn level<'a, 'm, 'r>(
    n: usize,
    kids: impl Fn(usize) -> &'r [u32] + Sync,
    input: impl Fn(u32) -> Option<&'r [u32]> + Sync,
    meter: &'a Meter<'m>,
    limits: &Limits,
) -> Option<Level<'a, 'm>> {
    use std::sync::atomic::{AtomicBool, Ordering};

    #[cfg(test)]
    let _alloc_test_guard = (!IN_ALLOC_FAIL_TEST.with(std::cell::Cell::get)).then(|| {
        FAIL_LEVEL_ALLOC_LOCK
            .read()
            .unwrap_or_else(|e| e.into_inner())
    });

    let threads = workers(limits, n);
    if threads == 1 {
        return None;
    }
    let headers = MeterGuard::admit(meter, n.checked_mul(size_of::<(bool, Vec<u32>)>())?)?;
    let mut rows = try_vec_exact(n)?;
    rows.resize_with(n, || (false, Vec::new()));
    let operands = |i| kids(i).iter().copied().filter_map(&input);
    // Both passes read the same sealed inputs. Charge one cursor per child
    // per worker, then admit only the IDs that survive the intersection.
    let arity = (0..n).map(|i| kids(i).len()).max()?;
    let cursor_bytes = arity
        .checked_mul(threads)?
        .checked_mul(size_of::<&[u32]>())?;
    let size_bytes = n.checked_mul(size_of::<Option<usize>>())?;
    let _scratch = MeterGuard::admit(meter, cursor_bytes.checked_add(size_bytes)?)?;
    let mut sizes = try_vec_exact(n)?;
    sizes.resize(n, None);
    let failed = AtomicBool::new(false);
    chunks(&mut sizes, threads, |at, part| {
        let Some(mut cursors) = try_vec_exact(arity) else {
            failed.store(true, Ordering::Release);
            return;
        };
        for (i, size) in part.iter_mut().enumerate() {
            if failed.load(Ordering::Relaxed) {
                return;
            }
            *size = intersection(operands(at + i), &mut cursors, |_| {});
        }
    });
    if failed.load(Ordering::Acquire) {
        return None;
    }
    let bytes = sizes
        .iter()
        .flatten()
        .copied()
        .try_fold(0usize, usize::checked_add)?
        .checked_mul(size_of::<u32>())?;
    let payload = MeterGuard::admit(meter, bytes)?;
    chunks(&mut rows, threads, |at, part| {
        let Some(mut cursors) = try_vec_exact(arity) else {
            failed.store(true, Ordering::Release);
            return;
        };
        for (i, (neutral, row)) in part.iter_mut().enumerate() {
            if failed.load(Ordering::Relaxed) {
                return;
            }
            let Some(size) = sizes[at + i] else {
                *neutral = true;
                continue;
            };
            if size != 0 {
                let Some(mut out) = try_vec_exact(size) else {
                    failed.store(true, Ordering::Release);
                    return;
                };
                intersection(operands(at + i), &mut cursors, |x| out.push(x));
                debug_assert_eq!(out.len(), size);
                *row = out;
            }
        }
    });
    if failed.load(Ordering::Acquire) {
        return None;
    }
    std::mem::forget(payload);
    Some(Level {
        rows,
        _headers: headers,
    })
}

/// lower_expr flattens intersections. Every child is therefore already
/// available from the core or a probe, even when its expression is nested.
pub(super) fn targets<'a, 'm>(
    dag: &TargetDag,
    core: (&[bool], &[Vec<u32>]),
    probes: (&[bool], &[Vec<u32>]),
    meter: &'a Meter<'m>,
    limits: &Limits,
) -> Option<Level<'a, 'm>> {
    level(
        dag.nodes.len(),
        |i| match &dag.nodes[i] {
            TargetKey::Inter(kids) => kids,
            _ => &[],
        },
        |id| {
            let i = id as usize;
            match dag.nodes[i] {
                TargetKey::Top => None,
                TargetKey::Bottom => Some(&[]),
                TargetKey::CoreClass(c) => (!core.0[c as usize]).then_some(&core.1[c as usize]),
                TargetKey::Exist(..) | TargetKey::Union(_) => {
                    (!probes.0[i]).then_some(&probes.1[i])
                }
                TargetKey::Inter(_) => unreachable!("flattened target intersection"),
            }
        },
        meter,
        limits,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn unions<'a, 'm>(
    dag: &SourceDag,
    defs: &[usize],
    unsat: &[bool],
    slots: &[Vec<u32>],
    subs: &[(bool, Vec<u32>)],
    extra: &[Vec<u32>],
    meter: &'a Meter<'m>,
    limits: &Limits,
) -> Option<Level<'a, 'm>> {
    // lower_expr likewise flattens unions and absorbs syntactic top.
    level(
        defs.len(),
        |i| {
            let SourceKey::Union(kids) = &dag.nodes[dag.proj_source[defs[i]] as usize] else {
                unreachable!()
            };
            kids
        },
        |id| {
            let i = id as usize;
            let slot = match dag.nodes[i] {
                SourceKey::Bottom => return None,
                SourceKey::Top | SourceKey::Union(_) => unreachable!("flattened source union"),
                SourceKey::CoreClass(c) => c as usize,
                _ if unsat[i] => return None,
                _ => slots[i][0] as usize,
            };
            if slot < subs.len() {
                (!subs[slot].0).then_some(&subs[slot].1)
            } else {
                Some(&extra[slot - subs.len()])
            }
        },
        meter,
        limits,
    )
}
