//! An ordered window: `ORDER BY` with `LIMIT k OFFSET m` (spec F13 §4.4).
//!
//! The operator keeps the best `k + m + r` rows of its input in order, where `r`, the
//! reserve, is `max(k, 100)` rows, and emits the change of the rows at positions
//! `m..m + k`. Every row it does not keep orders at or after every row it keeps, and it
//! may keep only some copies of a row. A row enters the kept rows when it orders no later
//! than the last of them, or when they hold the whole input. A change that removes a row
//! from the window promotes the next kept row. When the kept rows fall below `k + m` while
//! the input holds more, the input is evaluated again by its own operators and the best
//! rows refill the reserve, so a run of deletions costs one evaluation per `r` of them.
//!
//! Rows the order does not tell apart keep the order in which they entered the kept rows,
//! which a checkpoint and a generation switch keep, since the rows are saved in order and
//! the order depends on the terms and not on their ids. Keys whose order is not total,
//! such as dates with and without a timezone or NaN, make the operator rebuild its rows
//! from its input at each pass that changes it, since a sorted vector needs a total order.
//!
//! The operator at the root of a SELECT also reports the rows that enter and leave the
//! window with their positions ([`Moves`]). Each kept row has a serial, and its copies are
//! numbered, so a copy that stays in the window is recognised however far it moves. The
//! rows that stay keep their relative order.

use super::super::pass::Pass;
use super::super::persist::{Reader, Writer};
use super::super::prov::{AChanges, Ann};
use super::super::zset::{Changes, Row, consolidate, row_bytes};
use super::Node;
use rustc_hash::FxHashMap;
use sparkles_core::error::Result;
use sparkles_core::sparql::sortkey::{SortKey, TopK, cmp_keys};
use std::cmp::Ordering;
use std::convert::Infallible;

/// The least reserve of a window, in rows.
pub const MIN_RESERVE: usize = 100;

/// A test hook: a count of steps and the flag it raises when the count reaches zero.
#[cfg(test)]
type Hook = std::cell::RefCell<Option<(u64, std::sync::Arc<std::sync::atomic::AtomicBool>)>>;

#[cfg(test)]
pub(crate) type ScanHook = std::cell::RefCell<Option<Box<dyn FnMut()>>>;

#[cfg(test)]
thread_local! {
    /// the comparisons of [`Window::cmp`] on this thread, for tests of the work
    static CMPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// the most rows a refill's reconciliation tracked on this thread, for tests of
    /// its memory
    static RECONCILED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// a flag that [`Window::key_of`] raises once it has computed this many keys, for
    /// tests of a cancellation that arrives during a phase
    pub(crate) static CANCEL_AFTER: Hook =
        const { std::cell::RefCell::new(None) };
    /// the same for the rows that [`Window::place`] and [`Window::reconcile`] install
    pub(crate) static CANCEL_PLACING: Hook =
        const { std::cell::RefCell::new(None) };
    pub(crate) static OUTPUT_SCAN_STEP: ScanHook = const { std::cell::RefCell::new(None) };
    pub(crate) static BYTE_SCAN_STEP: ScanHook = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn scan_step(hook: &'static std::thread::LocalKey<ScanHook>) {
    hook.with(|slot| {
        if let Some(step) = slot.borrow_mut().as_mut() {
            step();
        }
    });
}

/// Count one step of a test hook down and raise its flag at zero.
#[cfg(test)]
fn count_down(hook: &'static std::thread::LocalKey<Hook>) {
    hook.with(|c| {
        if let Some((n, flag)) = c.borrow_mut().as_mut() {
            *n = n.saturating_sub(1);
            if *n == 0 {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    });
}

/// One contiguous run of identical rows entering or leaving a window: `(position, row, count)`.
type MoveRun = (u64, Row, u64);

/// Rows of the window that entered or left it in a pass, each with the position of its
/// first copy (0 is the first row the query returns) and the number of copies, which
/// stand at consecutive positions. Removed rows carry their position before the pass and
/// added rows their position after it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moves {
    pub removed: Vec<MoveRun>,
    pub added: Vec<MoveRun>,
}

impl Moves {
    pub(crate) fn bytes(&self, width: usize) -> u64 {
        let slot = std::mem::size_of::<(u64, Row, u64)>() as u64;
        let row_sz = (width as u64) * 8;
        (self.removed.capacity() as u64 + self.added.capacity() as u64)
            .saturating_mul(slot)
            .saturating_add(
                (self.removed.len() as u64 + self.added.len() as u64).saturating_mul(row_sz),
            )
    }
}

#[derive(Clone, Debug)]
struct Entry {
    row: Row,
    /// the copies kept, at least 1
    w: i64,
    keys: Vec<SortKey>,
    serial: u64,
}

/// The copies `lo..hi` of the entry `serial` stand at the window positions from `pos`.
#[derive(Clone, Debug)]
struct Segment {
    serial: u64,
    lo: i64,
    hi: i64,
    pos: u64,
    row: Row,
}

#[derive(Clone, Debug)]
pub struct Window {
    pub inner: Node,
    /// the key columns of the input, with `true` for ascending
    pub keys: Vec<(usize, bool)>,
    pub limit: usize,
    pub offset: usize,
    /// whether the pass records [`Moves`] (the window of a SELECT's result)
    pub positions: bool,
    asc: Vec<bool>,
    kept: Vec<Entry>,
    /// the copies `kept` holds
    held: i64,
    /// the input's total weight
    total: i64,
    /// the keys are not computed (after a load)
    stale: bool,
    /// a kept key is not totally ordered: each changing pass rebuilds the rows
    partial: bool,
    /// A full input scan established total ordering beyond the kept rows.
    /// Existing checkpoints only describe the prefix.
    prefix_ready: bool,
    serial: u64,
    /// the moves of the latest pass, when `positions` is set
    pub moves: Option<Moves>,
    /// the evaluations of the input that refilled the reserve, since the operator was
    /// made
    pub refills: u64,
}

impl Window {
    pub fn new(inner: Node, keys: Vec<(usize, bool)>, limit: usize, offset: usize) -> Window {
        let asc = keys.iter().map(|k| k.1).collect();
        Window {
            inner,
            keys,
            limit,
            offset,
            positions: false,
            asc,
            kept: Vec::new(),
            held: 0,
            total: 0,
            stale: false,
            partial: false,
            prefix_ready: false,
            serial: 0,
            moves: None,
            refills: 0,
        }
    }

    /// The most copies the operator keeps: the window, the rows before it and the reserve.
    pub fn cap(&self) -> i64 {
        let n = self
            .limit
            .saturating_add(self.offset)
            .saturating_add(self.limit.max(MIN_RESERVE));
        i64::try_from(n).unwrap_or(i64::MAX)
    }

    fn need(&self) -> i64 {
        i64::try_from(self.limit.saturating_add(self.offset)).unwrap_or(i64::MAX)
    }

    fn key_of(&self, p: &Pass, r: &[sparkles_core::id::Id]) -> Vec<SortKey> {
        #[cfg(test)]
        count_down(&CANCEL_AFTER);
        self.keys
            .iter()
            .map(|&(c, _)| SortKey::new(p.value(r[c])))
            .collect()
    }

    fn cmp(&self, a: &[SortKey], b: &[SortKey]) -> Ordering {
        #[cfg(test)]
        CMPS.with(|c| c.set(c.get() + 1));
        cmp_keys(a, b, &self.asc)
    }

    fn next_serial(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }

    /// Compute the keys of rows loaded from a checkpoint in place without allocating an
    /// outer vector of key vectors. On cancellation or budget refusal, clears any
    /// partially populated keys so the rows stay cleanly stale.
    fn refresh(&mut self, p: &mut Pass) -> Result<()> {
        if !self.stale {
            return Ok(());
        }
        p.check_control()?;
        let base_state = self.bytes();
        let mut used = base_state;
        let len = self.kept.len();
        for i in 0..len {
            if let Err(e) = p.tick() {
                for e in &mut self.kept[..i] {
                    e.keys = Vec::new();
                }
                p.clear_window_scratch();
                return Err(e);
            }
            let k = self.key_of(p, &self.kept[i].row);
            // `bytes` counts each row's `SortKey` slots already, and populating `e.keys`
            // in place allocates no outer vector, so only key heap payloads are new.
            used = used.saturating_add(k.iter().map(SortKey::payload_bytes).sum::<u64>());
            if let Err(e) = charge(p, used, base_state) {
                drop(k);
                for e in &mut self.kept[..i] {
                    e.keys = Vec::new();
                }
                p.clear_window_scratch();
                return Err(e);
            }
            self.kept[i].keys = k;
        }
        if let Err(e) = p.check_control() {
            for e in &mut self.kept {
                e.keys = Vec::new();
            }
            p.clear_window_scratch();
            return Err(e);
        }
        p.commit_window_state(self.bytes(), base_state)?;
        self.partial = self
            .kept
            .iter()
            .any(|e| e.keys.iter().any(|k| !k.totally_ordered()));
        self.stale = false;
        Ok(())
    }

    /// The changes with their rows' keys.
    #[allow(clippy::type_complexity)]
    fn keyed(&self, p: &mut Pass, c: Changes) -> Result<Vec<(Row, i64, Vec<SortKey>)>> {
        p.check_control()?;
        let width = self.inner.schema.len();
        let slot = std::mem::size_of::<(Row, i64, Vec<SortKey>)>() as u64;
        let base_state = self.bytes();
        let mut used = base_state.saturating_add((c.len() as u64).saturating_mul(slot));
        charge(p, used, base_state)?;
        let mut out = Vec::with_capacity(c.len());
        for (r, w) in c {
            p.tick()?;
            let k = self.key_of(p, &r);
            used = used.saturating_add(heap_bytes(&k, width));
            charge(p, used, base_state)?;
            out.push((r, w, k));
        }
        p.check_control()?;
        Ok(out)
    }

    /// The index of `row`, whose keys are `keys`, among the kept rows.
    fn find(&self, row: &[sparkles_core::id::Id], keys: &[SortKey]) -> Option<usize> {
        let lo = self
            .kept
            .partition_point(|e| self.cmp(&e.keys, keys) == Ordering::Less);
        self.kept[lo..]
            .iter()
            .take_while(|e| self.cmp(&e.keys, keys) == Ordering::Equal)
            .position(|e| *e.row == *row)
            .map(|i| lo + i)
    }

    /// The window as segments of the kept rows.
    fn segments(&self) -> Vec<Segment> {
        self.segment_slices()
            .map(|(e, lo, hi, pos)| Segment {
                serial: e.serial,
                lo,
                hi,
                pos,
                row: e.row.clone(),
            })
            .collect()
    }

    fn segment_slices(&self) -> impl Iterator<Item = (&Entry, i64, i64, u64)> {
        self.scan_segments().flatten()
    }

    fn scan_segments(&self) -> impl Iterator<Item = Option<(&Entry, i64, i64, u64)>> {
        let big = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        let start = big(self.offset);
        let end = start.saturating_add(big(self.limit));
        self.kept.iter().scan(0i64, move |at, e| {
            if *at >= end {
                return None;
            }
            #[cfg(test)]
            scan_step(&OUTPUT_SCAN_STEP);
            let lo = (*at).max(start);
            let hi = (*at + e.w).min(end);
            let slice = (lo < hi).then(|| (e, lo - *at, hi - *at, (lo - start) as u64));
            *at += e.w;
            Some(slice)
        })
    }

    /// The slots of the kept rows' vector, for tests of its memory.
    #[cfg(test)]
    pub fn slots(&self) -> usize {
        self.kept.capacity()
    }

    /// Visit the rows of the window in order with their multiplicity (`(&Row, i64)`)
    /// without allocating an intermediate `Vec<Segment>`.
    pub(crate) fn for_each_row<E>(
        &self,
        mut f: impl FnMut(&Row, i64) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        self.segment_slices()
            .try_for_each(|(e, lo, hi, _)| f(&e.row, hi - lo))
    }

    /// Poll even on entries skipped by the window's offset.
    pub(crate) fn for_each_row_checked<E>(
        &self,
        mut check: impl FnMut() -> std::result::Result<(), E>,
        mut f: impl FnMut(&Row, i64) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        for (i, segment) in self.scan_segments().enumerate() {
            if i.is_multiple_of(256) {
                check()?;
            }
            if let Some((e, lo, hi, _)) = segment {
                f(&e.row, hi - lo)?;
            }
        }
        Ok(())
    }

    /// The number of runs in the current window.
    pub(crate) fn row_count(&self) -> usize {
        self.segment_slices().count()
    }

    pub fn rows(&self) -> Vec<(Row, i64)> {
        self.segments()
            .into_iter()
            .map(|s| (s.row, s.hi - s.lo))
            .collect()
    }

    /// The copies of `old` that are not in `new`, as runs with their positions.
    fn leaving(
        old: &[Segment],
        new: &FxHashMap<u64, (i64, i64)>,
        width: usize,
        base_bytes: u64,
        lease: &mut super::super::budget::ScratchLease,
    ) -> Result<(Vec<MoveRun>, u64)> {
        let mut out = Vec::new();
        let slot = std::mem::size_of::<(u64, Row, u64)>() as u64;
        let row_sz = (width as u64) * 8;
        let mut out_bytes = 0u64;
        for s in old {
            // the copies of [lo, hi) outside the entry's copies in the other window
            let parts = match new.get(&s.serial) {
                Some(&(nlo, nhi)) => [(s.lo, s.hi.min(nlo)), (s.lo.max(nhi), s.hi)],
                None => [(s.lo, s.hi), (0, 0)],
            };
            for (a, b) in parts {
                if a < b {
                    let next_cap = sparkles_budget::sizes::vec_grown(
                        out.capacity(),
                        out.len(),
                        1,
                        slot as usize,
                    );
                    out_bytes = (next_cap as u64)
                        .saturating_mul(slot)
                        .saturating_add((out.len() as u64 + 1).saturating_mul(row_sz));
                    let need = base_bytes.saturating_add(out_bytes);
                    if need > lease.bytes() {
                        lease.try_set(need)?;
                    }
                    out.push((s.pos + (a - s.lo) as u64, s.row.clone(), (b - a) as u64));
                }
            }
        }
        Ok((out, out_bytes))
    }

    /// The change of the window from `old` to the current rows, and its moves.
    fn diff(
        &mut self,
        p: &mut Pass,
        old_lease: super::super::budget::ScratchLease,
        old: Vec<Segment>,
    ) -> Result<Changes> {
        let width = self.inner.schema.len();
        let mut diff_lease = p.scratch_lease();
        let new_est = (self.kept.len().min(self.limit) as u64)
            .saturating_mul(std::mem::size_of::<Segment>() as u64 + row_bytes(width));
        diff_lease.try_reserve(new_est)?;
        let new = self.segments();
        let idx_entry = std::mem::size_of::<(u64, (i64, i64))>();
        let oi_bytes = sparkles_budget::sizes::table_bytes(
            sparkles_budget::sizes::table_capacity(old.len()),
            idx_entry,
        ) as u64;
        let ni_bytes = sparkles_budget::sizes::table_bytes(
            sparkles_budget::sizes::table_capacity(new.len()),
            idx_entry,
        ) as u64;
        let base_bytes = new_est.saturating_add(oi_bytes).saturating_add(ni_bytes);
        if base_bytes > diff_lease.bytes() {
            diff_lease.try_set(base_bytes)?;
        }
        let idx = |v: &[Segment]| -> FxHashMap<u64, (i64, i64)> {
            v.iter().map(|s| (s.serial, (s.lo, s.hi))).collect()
        };
        let (oi, ni) = (idx(&old), idx(&new));
        let (removed, rem_bytes) = Self::leaving(&old, &ni, width, base_bytes, &mut diff_lease)?;
        let (added, add_bytes) = Self::leaving(
            &new,
            &oi,
            width,
            base_bytes.saturating_add(rem_bytes),
            &mut diff_lease,
        )?;
        drop(oi);
        drop(ni);
        drop(new);
        drop(old);
        drop(old_lease);
        // Release scratch for the dropped index maps and `new` segments while keeping
        // `removed` and `added` covered.
        let moves_scratch = rem_bytes.saturating_add(add_bytes);
        if diff_lease.bytes() > moves_scratch {
            diff_lease.release(diff_lease.bytes() - moves_scratch);
        }
        let mut out_lease = p.scratch_lease();
        let mut out = Changes::new();
        for (_, r, n) in &removed {
            p.preadmit_changes_push(&out, width, &mut out_lease)?;
            out.push((r.clone(), -(*n as i64)));
        }
        for (_, r, n) in &added {
            p.preadmit_changes_push(&out, width, &mut out_lease)?;
            out.push((r.clone(), *n as i64));
        }
        if self.positions {
            let moves = Moves { removed, added };
            let moves_bytes = moves.bytes(width);
            let moved = p.move_scratch_to_pass(&mut diff_lease, moves_bytes);
            if moves_bytes > moved {
                p.reserve_pass(moves_bytes - moved)?;
            }
            self.moves = Some(moves);
        } else {
            drop(removed);
            drop(added);
        }
        drop(diff_lease);
        let out = super::super::circuit::consolidate_budgeted(
            out,
            width,
            p.budget_handle(),
            &mut out_lease,
        )?;
        p.push_output_lease(out_lease);
        Ok(out)
    }

    /// Drop copies from the end until the kept rows fit the cap.
    fn trim(&mut self) {
        let cap = self.cap();
        if self.held <= cap {
            return;
        }
        while self.held > cap {
            let excess = self.held - cap;
            let last = self.kept.last_mut().expect("held copies");
            if last.w <= excess {
                self.held -= last.w;
                self.kept.pop();
            } else {
                last.w -= excess;
                self.held -= excess;
            }
        }
        if self.kept.capacity() > 2 * self.kept.len() + 64 {
            self.kept.shrink_to_fit();
        }
    }

    /// The best rows of `rows`, the input's whole result. With `keep`, the kept rows that
    /// the input still holds stay in their order, clipped to the input's copies, since
    /// an operator evaluated again can give other rows than its maintained state (a
    /// `SAMPLE` keeps its value while the group holds it, and a fresh one takes the
    /// smallest). The other rows of the best `cap` then join them at their places, and
    /// copies of a row that is kept already join its entry.
    ///
    /// Only the kept rows are reconciled, so the bookkeeping is bounded by the window and
    /// not by the input. The heap, its keys' strings, the kept rows a refill still holds
    /// and the reconciliation are charged to the pass's memory budget at every row. A
    /// pass that fails while the rows are placed leaves the window empty with the input's
    /// total, a consistent state, and the runtime then fails the view, which a rebuild
    /// starts again from `init`.
    fn fill(&mut self, p: &mut Pass, rows: Changes, keep: bool) -> Result<()> {
        self.fill_rows(p, rows, keep, false)
    }

    fn fill_rows(&mut self, p: &mut Pass, rows: Changes, keep: bool, prefix: bool) -> Result<()> {
        p.check_control()?;
        let cap = usize::try_from(self.cap()).unwrap_or(usize::MAX);
        let width = self.inner.schema.len();
        let mut top: TopK<(Row, i64, Option<usize>)> = TopK::new(cap, self.asc.clone());
        let mut partial = false;
        let mut total = 0i64;
        // the window's rows stay allocated until the new ones replace them
        let per = std::mem::size_of::<(&[sparkles_core::id::Id], usize)>() as u64 + 16;
        let base_state = self.build_bytes(p)?;
        let keep_len = if keep { self.kept.len() } else { 0 };
        let est_index_cap = sparkles_budget::sizes::table_capacity(keep_len) as u64;
        let est_index_bytes = est_index_cap.saturating_mul(per);
        let counts_bytes = (keep_len as u64).saturating_mul(std::mem::size_of::<i64>() as u64);
        let base = base_state
            .saturating_add(est_index_bytes)
            .saturating_add(counts_bytes);
        if keep_len > 0 {
            charge(p, base, base_state)?;
        }
        // a refill tracks each kept row's copies in the input, and nothing else
        let index: FxHashMap<&[sparkles_core::id::Id], usize> = if keep {
            self.kept
                .iter()
                .enumerate()
                .map(|(i, e)| (&*e.row, i))
                .collect()
        } else {
            FxHashMap::default()
        };
        let mut counts = vec![0i64; keep_len];
        let base = base_state
            .saturating_add((index.capacity() as u64).saturating_mul(per))
            .saturating_add(counts_bytes);
        let slot = std::mem::size_of::<HeapEntry>() as u64;
        let mut payloads = 0u64;
        for (r, w) in rows {
            total = total.saturating_add(w);
            if w <= 0 {
                continue;
            }
            p.tick()?;
            let keys = self.key_of(p, &r);
            partial |= keys.iter().any(|k| !k.totally_ordered());
            let at = index.get(&*r).copied();
            if let Some(i) = at {
                counts[i] = counts[i].saturating_add(w);
            }
            let entry_bytes = heap_bytes(&keys, width);
            let next_kept = top.kept().saturating_add(1).min(cap);
            let next_slots = if next_kept == 0 {
                0
            } else {
                (next_kept.next_power_of_two() as u64).saturating_mul(slot)
            };
            charge(
                p,
                base.saturating_add(payloads)
                    .saturating_add(entry_bytes)
                    .saturating_add(next_slots),
                base_state,
            )?;
            payloads = payloads.saturating_add(entry_bytes);
            if let Some(out) = top.offer(keys, (r, w, at)) {
                payloads = payloads.saturating_sub(heap_bytes(&out.keys, width));
            }
        }
        drop(index);
        if prefix {
            // The maintained delta already removed every lost copy. A LIMIT
            // can cut through any tied run, including copies of a survivor.
            // Keep its identity and at least its remaining weight. Every
            // omitted row orders no earlier than the last row in the prefix.
            total = self.total;
            for (n, entry) in counts.iter_mut().zip(&self.kept) {
                *n = (*n).max(entry.w);
            }
        }
        #[cfg(test)]
        RECONCILED.with(|c| c.set(c.get().max(counts.len())));
        // the sort's positions and slots, and the empty input's state
        let slots = if top.kept() == 0 {
            0
        } else {
            (top.kept().next_power_of_two() as u64).saturating_mul(slot)
        };
        let sorting = (top.kept() as u64).saturating_mul(slot + 24);
        charge(
            p,
            base.saturating_add(payloads)
                .saturating_add(slots)
                .saturating_add(sorting),
            base_state,
        )?;
        p.check_control()?;
        let sorted = top.into_sorted();
        p.check_control()?;
        let placed = if keep && !partial {
            self.reconcile(p, sorted, &counts)
        } else {
            self.kept.clear();
            self.held = 0;
            self.place(p, sorted)
        };
        if let Err(e) = placed {
            self.kept.clear();
            self.held = 0;
            self.total = total;
            return Err(e);
        }
        self.total = total;
        self.partial = partial;
        self.prefix_ready = !partial;
        self.trim();
        let next_state = self.build_bytes(p)?;
        p.commit_window_state(next_state, base_state)?;
        Ok(())
    }

    /// The heap's rows in order as the kept rows, each with all its copies.
    fn place(&mut self, p: &mut Pass, sorted: Vec<HeapEntry>) -> Result<()> {
        let mut place_lease = p.scratch_lease();
        place_lease.try_reserve(
            (sorted.len() as u64).saturating_mul(std::mem::size_of::<Entry>() as u64),
        )?;
        let mut kept = Vec::with_capacity(sorted.len());
        let mut held = 0i64;
        for e in sorted {
            p.tick()?;
            #[cfg(test)]
            count_down(&CANCEL_PLACING);
            let (row, w, _) = e.payload;
            held = held.saturating_add(w);
            kept.push(Entry {
                row,
                w,
                keys: e.keys,
                serial: self.next_serial(),
            });
        }
        p.check_control()?;
        self.kept = kept;
        self.held = held;
        drop(place_lease);
        Ok(())
    }

    /// Merge the heap's rows into the kept rows that the input still holds, whose copies
    /// in the input are `counts`. A kept row keeps at most its input's copies, its other
    /// copies in the heap join its entry, and the heap's other rows take their places
    /// after the kept rows they tie with.
    fn reconcile(&mut self, p: &mut Pass, sorted: Vec<HeapEntry>, counts: &[i64]) -> Result<()> {
        let mut rec_lease = p.scratch_lease();
        let extra_bytes = (counts.len() as u64).saturating_mul(std::mem::size_of::<i64>() as u64);
        rec_lease.try_reserve(extra_bytes)?;
        let mut extra = vec![0i64; counts.len()];
        let fresh_slot = std::mem::size_of::<(Row, i64, Vec<SortKey>)>() as u64;
        let mut fresh = Vec::new();
        for e in sorted {
            p.tick()?;
            let (row, full, at) = e.payload;
            match at {
                Some(i) => {
                    let retained = counts[i].min(self.kept[i].w);
                    extra[i] = extra[i].saturating_add((full - retained).max(0));
                }
                None => {
                    let next_cap = sparkles_budget::sizes::vec_grown(
                        fresh.capacity(),
                        fresh.len(),
                        1,
                        fresh_slot as usize,
                    );
                    let need =
                        extra_bytes.saturating_add((next_cap as u64).saturating_mul(fresh_slot));
                    if need > rec_lease.bytes() {
                        rec_lease.try_set(need)?;
                    }
                    fresh.push((row, full, e.keys));
                }
            }
        }
        let kept_bytes = (self.kept.len().saturating_add(fresh.len()) as u64)
            .saturating_mul(std::mem::size_of::<Entry>() as u64);
        rec_lease.try_reserve(kept_bytes)?;
        let old = std::mem::take(&mut self.kept);
        self.held = 0;
        let mut kept = Vec::with_capacity(old.len().saturating_add(fresh.len()));
        let mut held = 0i64;
        let mut fresh = fresh.into_iter().peekable();
        for (i, mut e) in old.into_iter().enumerate() {
            let w = counts[i].min(e.w).saturating_add(extra[i]);
            if w <= 0 {
                continue;
            }
            while let Some(f) = fresh.next_if(|f| self.cmp(&f.2, &e.keys) == Ordering::Less) {
                p.tick()?;
                #[cfg(test)]
                count_down(&CANCEL_PLACING);
                held = held.saturating_add(f.1);
                kept.push(Entry {
                    row: f.0,
                    w: f.1,
                    keys: f.2,
                    serial: self.next_serial(),
                });
            }
            p.tick()?;
            #[cfg(test)]
            count_down(&CANCEL_PLACING);
            e.w = w;
            held = held.saturating_add(w);
            kept.push(e);
        }
        for f in fresh {
            p.tick()?;
            #[cfg(test)]
            count_down(&CANCEL_PLACING);
            held = held.saturating_add(f.1);
            kept.push(Entry {
                row: f.0,
                w: f.1,
                keys: f.2,
                serial: self.next_serial(),
            });
        }
        p.check_control()?;
        self.kept = kept;
        self.held = held;
        drop(extra);
        drop(rec_lease);
        Ok(())
    }

    /// The memory of one kept row besides its keys' strings.
    fn per_row(&self) -> u64 {
        (std::mem::size_of::<Entry>() + self.keys.len() * std::mem::size_of::<SortKey>()) as u64
            + row_bytes(self.inner.schema.len())
    }

    /// Ask for the whole ordered prefix including OFFSET and the reserve.
    /// ORDER BY runs before projection so a projected duplicate still
    /// contributes one position per match. Only a stateless scan can reuse
    /// the maintained total without reinitializing any child operators.
    fn refill_prefix(&self, p: &mut Pass) -> Result<Option<Changes>> {
        use spargebra::algebra::{Expression, GraphPattern as G, OrderExpression};
        use spargebra::term::{NamedNodePattern, TermPattern};
        let super::Op::Project(project) = &self.inner.op else {
            return Ok(None);
        };
        let Some(bgp) = project.inner.as_bgp() else {
            return Ok(None);
        };
        let G::Bgp { patterns } = &bgp.source else {
            return Ok(None);
        };
        let [triple] = patterns.as_slice() else {
            return Ok(None);
        };
        let (TermPattern::Variable(s), NamedNodePattern::NamedNode(pred), TermPattern::Variable(o)) =
            (&triple.subject, &triple.predicate, &triple.object)
        else {
            return Ok(None);
        };
        if !self.prefix_ready
            || !p.prov.is_none()
            || p.inference.is_some()
            || p.new.union_default_graph
            || project.cols.iter().any(Option::is_none)
            || self.keys.is_empty()
        {
            return Ok(None);
        }
        let Ok(length) = usize::try_from(self.cap()) else {
            return Ok(None);
        };
        // Both this algebra and evaluate's SELECT wrapper overlap. The
        // query engine charges its own TopK through the child grant.
        let name = |col: usize| &p.vars[self.inner.schema[col] as usize];
        let bytes = self.keys.iter().fold(
            4 * std::mem::size_of::<G>()
                + std::mem::size_of_val(triple)
                + s.as_str().len()
                + o.as_str().len()
                + pred.as_str().len(),
            |sum, &(col, _)| {
                sum.saturating_add(std::mem::size_of::<OrderExpression>() + name(col).len())
            },
        );
        let mut plan = p.scratch_lease();
        let projection = self.inner.schema.iter().fold(0usize, |sum, &col| {
            sum.saturating_add(std::mem::size_of::<oxrdf::Variable>() + p.vars[col as usize].len())
        });
        plan.try_reserve(bytes.saturating_mul(2).saturating_add(projection) as u64)?;
        let expression = self
            .keys
            .iter()
            .map(|&(col, asc)| {
                let e = Expression::Variable(oxrdf::Variable::new_unchecked(name(col).clone()));
                if asc {
                    OrderExpression::Asc(e)
                } else {
                    OrderExpression::Desc(e)
                }
            })
            .collect();
        let ordered = G::Slice {
            inner: Box::new(G::OrderBy {
                inner: Box::new(bgp.source.clone()),
                expression,
            }),
            start: 0,
            length: Some(length),
        };
        p.evaluate(&ordered, &self.inner.schema, None).map(Some)
    }

    fn inner_init(&mut self, p: &mut Pass) -> Result<Changes> {
        if p.prov.is_none() {
            return Ok(consolidate(self.inner.init(p)?));
        }
        Ok(strip(self.inner.init_a(p)?))
    }

    fn inner_delta(&mut self, p: &mut Pass) -> Result<Changes> {
        if p.prov.is_none() {
            return Ok(consolidate(self.inner.delta(p)?));
        }
        Ok(strip(self.inner.delta_a(p)?))
    }

    pub fn init(&mut self, p: &mut Pass) -> Result<Changes> {
        self.moves = None;
        self.stale = false;
        let mark = p.output_lease_mark();
        let rows = self.inner_init(p)?;
        let rows_leases = p.take_output_leases_since(mark);
        self.fill(p, rows, false)?;
        drop(rows_leases);
        let width = self.inner.schema.len();
        let mut out_lease = p.scratch_lease();
        let mut out = Changes::new();
        let push = |row: &Row, w| -> Result<()> {
            p.preadmit_changes_push(&out, width, &mut out_lease)?;
            out.push((row.clone(), w));
            Ok(())
        };
        if p.build_checks.is_some() {
            self.for_each_row_checked(|| p.check_control(), push)?;
            p.check_control()?;
        } else {
            self.for_each_row(push)?;
        }
        p.push_output_lease(out_lease);
        Ok(out)
    }

    pub fn delta(&mut self, p: &mut Pass) -> Result<Changes> {
        self.moves = None;
        let mark = p.output_lease_mark();
        let c = self.inner_delta(p)?;
        let c_leases = p.take_output_leases_since(mark);
        if c.is_empty() {
            drop(c_leases);
            if self.positions {
                self.moves = Some(Moves::default());
            }
            return Ok(Vec::new());
        }
        self.refresh(p)?;
        let base_state = self.bytes();
        let mut old_lease = p.scratch_lease();
        let width = self.inner.schema.len();
        let seg_est = (self.kept.len().min(self.limit) as u64)
            .saturating_mul(std::mem::size_of::<Segment>() as u64 + row_bytes(width));
        old_lease.try_reserve(seg_est)?;
        let old = self.segments();
        let keyed = self.keyed(p, c)?;
        drop(c_leases);
        let partial = self.partial
            || keyed
                .iter()
                .any(|(_, _, k)| k.iter().any(|k| !k.totally_ordered()));
        if partial {
            // no sorted vector without a total order: the input's rows again
            drop(keyed);
            p.clear_window_scratch();
            let rmark = p.output_lease_mark();
            let rows = self.inner_init(p)?;
            let r_leases = p.take_output_leases_since(rmark);
            self.fill(p, rows, false)?;
            drop(r_leases);
            return self.diff(p, old_lease, old);
        }
        // Pre-admit the split remove/add vectors before partitioning `keyed`.
        let split_slot = std::mem::size_of::<(Row, i64, Vec<SortKey>)>() as u64;
        let mut split_lease = p.scratch_lease();
        split_lease.try_reserve((keyed.len() as u64).saturating_mul(split_slot))?;
        // removals first, so that an insert sees the kept rows without them
        let (rem, add): (Vec<_>, Vec<_>) = keyed.into_iter().partition(|(_, w, _)| *w < 0);
        for (r, w, k) in rem {
            p.tick()?;
            self.total += w;
            if let Some(i) = self.find(&r, &k) {
                let e = &mut self.kept[i];
                let take = e.w.min(-w);
                e.w -= take;
                self.held -= take;
                if e.w == 0 {
                    self.kept.remove(i);
                }
            }
        }
        for (r, w, k) in add {
            p.tick()?;
            let complete = self.held == self.total;
            self.total += w;
            if let Some(i) = self.find(&r, &k) {
                self.kept[i].w += w;
                self.held += w;
                continue;
            }
            let enters = complete
                || self
                    .kept
                    .last()
                    .is_some_and(|l| self.cmp(&k, &l.keys) != Ordering::Greater);
            if !enters {
                continue;
            }
            let at = self
                .kept
                .partition_point(|e| self.cmp(&e.keys, &k) != Ordering::Greater);
            let serial = self.next_serial();
            self.held += w;
            self.kept.insert(
                at,
                Entry {
                    row: r,
                    w,
                    keys: k,
                    serial,
                },
            );
            // a large insert into a window that held its whole input stays bounded
            if self.held > self.cap() {
                self.trim();
            }
        }
        self.trim();
        drop(split_lease);
        p.commit_window_state(self.bytes(), base_state)?;
        if self.held < self.need() && self.total > self.held {
            // the reserve ran out: the input's own operators give its rows again
            self.refills += 1;
            let rmark = p.output_lease_mark();
            let (rows, prefix) = match self.refill_prefix(p)? {
                Some(rows) => (rows, true),
                None => (self.inner_init(p)?, false),
            };
            let r_leases = p.take_output_leases_since(rmark);
            self.fill_rows(p, rows, true, prefix)?;
            drop(r_leases);
        }
        self.diff(p, old_lease, old)
    }

    /// [`init`](Self::init) with annotations. The window's rows carry unknown
    /// derivations, as a `recompute` node's do.
    pub fn init_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        let mode = p.prov;
        Ok(self
            .init(p)?
            .into_iter()
            .map(|(r, w)| (r, w, Ann::unknown(mode, w)))
            .collect())
    }

    pub fn delta_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        let mode = p.prov;
        Ok(self
            .delta(p)?
            .into_iter()
            .map(|(r, w)| (r, w, Ann::unknown(mode, w)))
            .collect())
    }

    pub fn describe(&self, vars: &[String]) -> String {
        let keys: Vec<String> = self
            .keys
            .iter()
            .map(|&(c, asc)| {
                let v = &vars[self.inner.schema[c] as usize];
                if asc {
                    format!("?{v}")
                } else {
                    format!("DESC(?{v})")
                }
            })
            .collect();
        format!(
            "ORDER BY {} LIMIT {} OFFSET {}, reserve {}",
            keys.join(" "),
            self.limit,
            self.offset,
            self.limit.max(MIN_RESERVE)
        )
    }

    /// Whether the keys are not computed.
    #[cfg(test)]
    pub(crate) fn stale(&self) -> bool {
        self.stale
    }

    /// Mark the keys as not computed, as a load does.
    #[cfg(test)]
    pub(crate) fn mark_stale(&mut self) {
        self.stale = true;
    }

    /// Whether the window holds a key without a total order and so rebuilds its rows.
    #[cfg(test)]
    pub(crate) fn partial(&self) -> bool {
        self.partial
    }

    pub fn bytes(&self) -> u64 {
        self.bytes_checked(&mut || Ok::<(), Infallible>(()))
            .unwrap()
    }

    fn build_bytes(&self, p: &Pass) -> Result<u64> {
        if p.build_checks.is_none() {
            return Ok(self.bytes());
        }
        let bytes = self.bytes_checked(&mut || p.check_control())?;
        p.check_control()?;
        Ok(bytes)
    }

    pub(super) fn bytes_checked<E>(
        &self,
        check: &mut impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<u64, E> {
        // the vector's slots, whether used or not, then each row's ids and keys,
        // plus any retained ordered-window movement lists.
        let slots = self.kept.capacity() as u64 * std::mem::size_of::<Entry>() as u64;
        let per = self.per_row() - std::mem::size_of::<Entry>() as u64;
        let moves = self
            .moves
            .as_ref()
            .map_or(0, |m| m.bytes(self.inner.schema.len()));
        let mut bytes = slots + moves;
        for (i, e) in self.kept.iter().enumerate() {
            if i.is_multiple_of(256) {
                check()?;
            }
            #[cfg(test)]
            scan_step(&BYTE_SCAN_STEP);
            bytes += per + e.keys.iter().map(SortKey::payload_bytes).sum::<u64>();
        }
        Ok(bytes)
    }

    pub fn clear(&mut self) {
        self.kept = Vec::new();
        self.held = 0;
        self.total = 0;
        self.stale = false;
        self.partial = false;
        self.prefix_ready = false;
        self.moves = None;
    }

    pub fn save(&self, w: &mut Writer) -> Result<()> {
        w.i64(self.total);
        w.u64(self.kept.len() as u64);
        for e in &self.kept {
            w.row(&e.row)?;
            w.i64(e.w);
        }
        Ok(())
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<()> {
        let total = r.i64()?;
        let n = r.u64()?;
        let width = self.inner.schema.len();
        let mut kept = Vec::new();
        let mut held = 0i64;
        let per = self.per_row();
        for _ in 0..n {
            let row = r.row()?;
            let w = r.i64()?;
            if row.len() != width || w <= 0 {
                return Err(sparkles_core::error::Error::Corrupt(
                    "a view's window holds a row of another width or weight".into(),
                ));
            }
            held = held.checked_add(w).ok_or_else(|| {
                sparkles_core::error::Error::Corrupt("a view's window holds too many rows".into())
            })?;
            r.charge_state(per)?;
            self.serial += 1;
            kept.push(Entry {
                row,
                w,
                keys: Vec::new(),
                serial: self.serial,
            });
        }
        if held > total {
            return Err(sparkles_core::error::Error::Corrupt(
                "a view's window holds more rows than its input".into(),
            ));
        }
        let mut seen = rustc_hash::FxHashSet::default();
        if !kept.iter().all(|e| seen.insert(&*e.row)) {
            return Err(sparkles_core::error::Error::Corrupt(
                "a view's window holds a row twice".into(),
            ));
        }
        drop(seen);
        self.kept = kept;
        self.held = held;
        self.total = total;
        self.stale = true;
        self.prefix_ready = held == total;
        self.moves = None;
        Ok(())
    }
}

/// A row in the heap of a fill: the row, its copies in the input and its index among
/// the kept rows.
type HeapEntry = sparkles_core::sparql::sortkey::Entry<(Row, i64, Option<usize>)>;

/// The memory a heap entry holds besides its slot: its keys and their strings and its
/// row's ids.
fn heap_bytes(keys: &[SortKey], width: usize) -> u64 {
    key_bytes(keys).saturating_add(row_bytes(width))
}

/// The memory of a row's keys: their vector and their strings.
fn key_bytes(keys: &[SortKey]) -> u64 {
    let strings: u64 = keys.iter().map(SortKey::payload_bytes).sum();
    (std::mem::size_of_val(keys) as u64).saturating_add(strings)
}

/// Fail with a memory budget error when `used` passes the pass's budget or parent pool.
fn charge(p: &mut Pass, used: u64, base_state: u64) -> Result<()> {
    p.charge_window(used, base_state)
}

fn strip(c: AChanges) -> Changes {
    consolidate(c.into_iter().map(|(r, w, _)| (r, w)).collect())
}

#[cfg(test)]
#[path = "window_unit_tests.rs"]
mod tests;
