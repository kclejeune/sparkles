//! An ordered window: `ORDER BY` with `LIMIT k OFFSET m`, either of which may be absent,
//! and `LIMIT` without `ORDER BY` (spec F13 §4.4).
//!
//! The operator keeps the best `k + m + r` rows of its input in order, where `r`, the
//! reserve, is `max(k, 100)` rows, and emits the change of the rows at positions
//! `m..m + k`. Without a `LIMIT` it keeps every row. Every row it does not keep orders at
//! or after every row it keeps, and it may keep only some copies of a row. A row enters
//! the kept rows when it orders no later than the last of them, or when they hold the
//! whole input. A change that removes a row from the window promotes the next kept row.
//! When the kept rows fall below `k + m` while the input holds more, the best rows of the
//! input refill the reserve, so a run of deletions costs one refill per `r` of them. The
//! input's rows then come from the state of an operator that holds them all, from the
//! query engine's bounded top-k where its evaluation gives the circuit's ids, or from the
//! input's own operators.
//!
//! The kept rows stand in blocks that count their copies ([`Blocks`]), so a pass that
//! changes a few rows reads those rows and the window's two edges, wherever the window
//! starts and however many rows it keeps.
//!
//! Rows the order does not tell apart keep the order in which they entered the kept rows,
//! which a checkpoint and a generation switch keep, since the rows are saved in order and
//! the order depends on the terms and not on their ids. Keys that `ORDER BY` does not
//! order totally, which are composite literals and triple terms, make the operator
//! rebuild its rows at each pass that changes its input, since a sorted list needs a
//! total order.
//!
//! `LIMIT` without `ORDER BY` leaves the choice of rows to the implementation. The window
//! then orders the rows by the N-Triples forms of their terms, column by column, so a
//! view reports the same rows after any history that leads to the same data. That order
//! is not the result's, and the window reports no positions.
//!
//! The operator at the root of a SELECT also reports the rows that enter and leave the
//! window with their positions ([`Moves`]). Each kept row has a serial, and its copies are
//! numbered, so a copy that stays in the window is recognised however far it moves. The
//! rows that stay keep their relative order.
//!
//! With provenance, a row of the window carries the annotation of its input row, which
//! counts every copy's derivations, whether or not the window holds all the copies.

use super::super::pass::Pass;
use super::super::persist::{Reader, Writer};
use super::super::prov::{self, AChanges, Ann, AnnMap};
use super::super::zset::{Changes, Row, consolidate, row_bytes};
use super::Node;
use super::blocks::{At, Blocks, Entry};
use super::moves;
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::algebra::GraphPattern;
use sparkles_core::error::Result;
use sparkles_core::sparql::sortkey::{SortKey, TopK, cmp_keys};
use sparkles_core::sparql::value::Value;
use std::cmp::Ordering;
use std::sync::Arc;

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

/// The copies `lo..hi` of the entry `serial` stand at the window positions from `pos`.
#[derive(Clone, Debug)]
struct Segment {
    serial: u64,
    lo: i64,
    hi: i64,
    pos: u64,
    row: Row,
    /// the window holds all the kept copies of the entry
    whole: bool,
}

/// A changed input row with the keys it orders by.
type Keyed = (Row, i64, Arc<[SortKey]>);

/// What a pass records of the window before it changes the kept rows.
enum Before {
    /// every segment of the window
    All(Vec<Segment>),
    /// the segments near the edges and those of the changed rows. The pass changes at
    /// most `reach` copies, so any other row of the window keeps its copies there.
    Near {
        reach: u64,
        segments: Vec<Segment>,
        /// the entries whose copies the pass changes
        touched: FxHashSet<u64>,
    },
    /// the window's rows, for a pass that makes every entry again
    Rows(Vec<(Row, u64)>),
}

/// The annotations that a pass changed, as they were, and the input rows it changed.
#[derive(Default)]
struct AnnUndo {
    before: FxHashMap<Row, Option<Ann>>,
}

#[derive(Clone, Debug)]
pub struct Window {
    pub inner: Node,
    /// the key columns of the input, with `true` for ascending. Without `ORDER BY` they
    /// are every column.
    pub keys: Vec<(usize, bool)>,
    /// `usize::MAX` without a `LIMIT`
    pub limit: usize,
    pub offset: usize,
    /// whether the pass records [`Moves`] (the window of a SELECT's result)
    pub positions: bool,
    /// the keys compare the terms' N-Triples forms, for `LIMIT` without `ORDER BY`
    pub by_terms: bool,
    /// the input as algebra, when the query engine's evaluation of it gives the ids of
    /// the input's operators
    pub source: Option<GraphPattern>,
    asc: Vec<bool>,
    kept: Blocks,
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
    /// the circuit's annotations
    pub prov: prov::Provenance,
    /// the kept rows' annotations, when the circuit keeps them
    anns: AnnMap,
    /// the moves of the latest pass, when `positions` is set
    pub moves: Option<Moves>,
    /// the refills of the reserve, since the operator was made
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
            by_terms: false,
            source: None,
            asc,
            kept: Blocks::default(),
            total: 0,
            stale: false,
            partial: false,
            prefix_ready: false,
            serial: 0,
            prov: prov::Provenance::None,
            anns: AnnMap::default(),
            moves: None,
            refills: 0,
        }
    }

    /// The window of `LIMIT` without `ORDER BY`, over the N-Triples forms of every column
    /// of the input, which `columns` lists in the order in which they are compared.
    pub fn by_terms(inner: Node, columns: &[usize], limit: usize, offset: usize) -> Window {
        let keys = columns.iter().map(|&c| (c, true)).collect();
        Window {
            by_terms: true,
            ..Window::new(inner, keys, limit, offset)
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

    /// The first position of the window and the first after it.
    fn range(&self) -> (i64, i64) {
        let big = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        (big(self.offset), self.need())
    }

    fn need(&self) -> i64 {
        i64::try_from(self.limit.saturating_add(self.offset)).unwrap_or(i64::MAX)
    }

    fn key_of(&self, p: &Pass, r: &[sparkles_core::id::Id]) -> Vec<SortKey> {
        #[cfg(test)]
        count_down(&CANCEL_AFTER);
        self.keys
            .iter()
            .map(|&(c, _)| {
                if self.by_terms {
                    let term = p.terms.term(&p.new, r[c]);
                    SortKey::new(term.map(|t| Value::Str(t.to_string().into())))
                } else {
                    SortKey::new(p.value(r[c]))
                }
            })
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
        let mut partial = false;
        let mut kept = std::mem::take(&mut self.kept);
        let keyed = kept.set_keys(|e| {
            p.tick()?;
            let k = self.key_of(p, &e.row);
            partial |= !total_keys(&k);
            // `bytes` counts each row's `SortKey` slots already, so only the strings are
            // new.
            used = used.saturating_add(k.iter().map(SortKey::payload_bytes).sum::<u64>());
            charge(p, used, base_state)?;
            Ok(k.into())
        });
        self.kept = kept;
        if let Err(e) = keyed.and_then(|()| p.check_control()) {
            self.kept.clear_keys();
            p.clear_window_scratch();
            return Err(e);
        }
        p.commit_window_state(self.bytes(), base_state)?;
        self.partial = partial;
        self.stale = false;
        Ok(())
    }

    /// The changes with their rows' keys.
    fn keyed(&self, p: &mut Pass, c: Changes) -> Result<Vec<Keyed>> {
        p.check_control()?;
        let width = self.inner.schema.len();
        let slot = std::mem::size_of::<Keyed>() as u64;
        let base_state = self.bytes();
        let mut used = base_state.saturating_add((c.len() as u64).saturating_mul(slot));
        charge(p, used, base_state)?;
        let mut out = Vec::with_capacity(c.len());
        for (r, w) in c {
            p.tick()?;
            let k = self.key_of(p, &r);
            used = used.saturating_add(heap_bytes(&k, width));
            charge(p, used, base_state)?;
            out.push((r, w, k.into()));
        }
        p.check_control()?;
        Ok(out)
    }

    /// The place of `row`, whose keys are `keys`, among the kept rows.
    fn find(&self, row: &[sparkles_core::id::Id], keys: &[SortKey]) -> Option<At> {
        let lo = self
            .kept
            .partition(|e| self.cmp(&e.keys, keys) == Ordering::Less);
        let (at, e) = self
            .kept
            .from(lo)
            .take(1)
            .find(|(_, e)| *e.row == *row)
            .or_else(|| {
                let hi = self
                    .kept
                    .partition(|e| self.cmp(&e.keys, keys) != Ordering::Greater);
                self.kept
                    .from(lo)
                    .take_while(|(at, _)| *at < hi)
                    .find(|(_, e)| *e.row == *row)
            })?;
        (self.cmp(&e.keys, keys) == Ordering::Equal).then_some(at)
    }

    /// The window as segments of the kept rows.
    fn segments(&self) -> Vec<Segment> {
        let (start, _) = self.range();
        self.segments_from(start).collect()
    }

    /// The segments of the entries from the one that holds the copy at `rank`.
    fn segments_from(&self, rank: i64) -> impl Iterator<Item = Segment> {
        self.slices_from(rank).map(|(e, lo, hi, pos)| Segment {
            serial: e.serial,
            lo,
            hi,
            pos,
            row: e.row.clone(),
            whole: hi - lo == e.w,
        })
    }

    fn slices_from(&self, rank: i64) -> impl Iterator<Item = (&Entry, i64, i64, u64)> {
        let (start, end) = self.range();
        self.kept
            .iter_from_rank(rank.max(start))
            .take_while(move |(at, _)| *at < end)
            .map(move |(at, e)| {
                #[cfg(test)]
                scan_step(&OUTPUT_SCAN_STEP);
                let lo = at.max(start);
                let hi = (at + e.w).min(end);
                (e, lo - at, hi - at, (lo - start) as u64)
            })
    }

    fn segment_slices(&self) -> impl Iterator<Item = (&Entry, i64, i64, u64)> {
        self.slices_from(self.range().0)
    }

    /// The segment of the entry at `at`, when the window holds a copy of it.
    fn segment_at(&self, starts: &[i64], at: At) -> Option<Segment> {
        let (start, end) = self.range();
        let e = self.kept.get(at);
        let rank = self.kept.rank(starts, at);
        let lo = rank.max(start);
        let hi = (rank + e.w).min(end);
        (lo < hi).then(|| Segment {
            serial: e.serial,
            lo: lo - rank,
            hi: hi - rank,
            pos: (lo - start) as u64,
            row: e.row.clone(),
            whole: hi - lo == e.w,
        })
    }

    /// The copies of the entry of `row` in the window.
    fn visible(&self, starts: &[i64], row: &[sparkles_core::id::Id], keys: &[SortKey]) -> i64 {
        self.find(row, keys).map_or(0, |at| {
            let (start, end) = self.range();
            let rank = self.kept.rank(starts, at);
            ((rank + self.kept.get(at).w).min(end) - rank.max(start)).max(0)
        })
    }

    /// The slots of the kept rows' blocks, for tests of its memory.
    #[cfg(test)]
    pub fn slots(&self) -> usize {
        self.kept.slots()
    }

    /// The kept copies.
    #[cfg(test)]
    pub(crate) fn held(&self) -> i64 {
        self.kept.held()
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

    pub(crate) fn for_each_row_checked<E>(
        &self,
        mut check: impl FnMut() -> std::result::Result<(), E>,
        mut f: impl FnMut(&Row, i64) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        for (i, (e, lo, hi, _)) in self.segment_slices().enumerate() {
            if i.is_multiple_of(256) {
                check()?;
            }
            f(&e.row, hi - lo)?;
        }
        Ok(())
    }

    /// Visit the rows from the window position `pos` on while `f` returns `true`.
    pub(crate) fn for_rows_from(&self, pos: u64, mut f: impl FnMut(&Row, i64) -> bool) {
        let start = self.range().0;
        let _ = self
            .slices_from(start.saturating_add_unsigned(pos))
            .try_for_each(|(e, lo, hi, _)| f(&e.row, hi - lo).then_some(()));
    }

    /// The number of runs in the current window.
    pub(crate) fn row_count(&self) -> usize {
        let (start, end) = self.range();
        if start == 0 && end >= self.kept.held() {
            return self.kept.len();
        }
        self.segment_slices().count()
    }

    pub fn rows(&self) -> Vec<(Row, i64)> {
        self.segment_slices()
            .map(|(e, lo, hi, _)| (e.row.clone(), hi - lo))
            .collect()
    }

    /// The bytes of `n` segments and their rows.
    fn segment_bytes(&self, n: usize) -> u64 {
        (n as u64).saturating_mul(
            std::mem::size_of::<Segment>() as u64 + row_bytes(self.inner.schema.len()),
        )
    }

    /// The most segments the window has.
    fn segment_count(&self) -> usize {
        self.kept.len().min(self.limit)
    }

    /// The segments that a pass of at most `reach` changed copies can move over an edge
    /// of the window, and those of the entries at `touched`, in order.
    fn near(
        &self,
        reach: u64,
        touched: &[At],
        lease: &mut super::super::budget::ScratchLease,
    ) -> Result<Vec<Segment>> {
        // a row that stays in the window moves by at most `reach` copies, so a zone of
        // twice that width holds after the pass every row that was as near before it
        let zone = i64::try_from(reach.saturating_mul(2)).unwrap_or(i64::MAX);
        let (start, end) = self.range();
        let most = (4 * reach as usize + touched.len()).min(self.segment_count());
        lease.try_reserve(
            self.segment_bytes(most.next_power_of_two())
                .saturating_add(self.kept.starts_bytes()),
        )?;
        let mut out = Vec::with_capacity(most);
        out.extend(
            self.segments_from(start)
                .take_while(|s| s.pos < zone as u64),
        );
        if end - zone < self.kept.held() {
            out.extend(self.segments_from(end - zone));
        }
        if !touched.is_empty() {
            let starts = self.kept.starts();
            out.extend(
                touched
                    .iter()
                    .filter_map(|&at| self.segment_at(&starts, at)),
            );
        }
        out.sort_unstable_by_key(|s| s.pos);
        out.dedup_by_key(|s| s.serial);
        Ok(out)
    }

    /// Record what the diff of a pass that applies `changes` needs of the window as it
    /// is. A pass that may refill the reserve, or that changes a good share of the
    /// window, records all of it.
    fn before(
        &self,
        p: &Pass,
        changes: &[Keyed],
        lease: &mut super::super::budget::ScratchLease,
    ) -> Result<Before> {
        let mut reach = 0u64;
        let mut lost = 0i64;
        for (_, w, _) in changes {
            reach = reach.saturating_add(w.unsigned_abs());
            lost = lost.saturating_add((-w).max(0));
        }
        let held = self.kept.held();
        let refills = held != self.total && held.saturating_sub(lost) < self.need();
        let window = held.min(self.need()).saturating_sub(self.range().0).max(0) as u64;
        if refills || reach.saturating_mul(4) >= window {
            lease.try_reserve(self.segment_bytes(self.segment_count()))?;
            return Ok(Before::All(self.segments()));
        }
        let mut touched = FxHashSet::default();
        let mut places = Vec::with_capacity(changes.len());
        lease.try_reserve(
            sparkles_budget::sizes::table_bytes(
                sparkles_budget::sizes::table_capacity(changes.len()),
                std::mem::size_of::<u64>(),
            ) as u64
                + (changes.len() * std::mem::size_of::<At>()) as u64,
        )?;
        for (row, _, keys) in changes {
            p.tick()?;
            if let Some(at) = self.find(row, keys) {
                touched.insert(self.kept.get(at).serial);
                places.push(at);
            }
        }
        Ok(Before::Near {
            reach,
            segments: self.near(reach, &places, lease)?,
            touched,
        })
    }

    /// The copies of `old` that are not in `new`, as runs with their positions. `stays`
    /// tells the segments that are certain to hold the same copies in the other window.
    fn leaving(
        old: &[Segment],
        new: &FxHashMap<u64, (i64, i64)>,
        stays: impl Fn(&Segment) -> bool,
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
                None if stays(s) => continue,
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

    /// The change of the window from what `before` records to the current rows, and its
    /// moves. `changed` are the input rows the pass changed.
    fn diff(
        &mut self,
        p: &mut Pass,
        old_lease: super::super::budget::ScratchLease,
        before: Before,
        changed: &[(Row, Arc<[SortKey]>)],
    ) -> Result<Changes> {
        let width = self.inner.schema.len();
        let mut diff_lease = p.scratch_lease();
        let (removed, added, moves_scratch) = match before {
            Before::Rows(old) => {
                let new = self.window_runs(&mut diff_lease)?;
                self.sequence_diff(p, &old, &new, &mut diff_lease)?
            }
            Before::All(old) => {
                diff_lease.try_reserve(self.segment_bytes(self.segment_count()))?;
                let new = self.segments();
                Self::segment_diff(&old, &new, |_| false, width, &mut diff_lease)?
            }
            Before::Near {
                reach,
                segments: old,
                mut touched,
            } => {
                let mut places = Vec::with_capacity(changed.len());
                for (row, keys) in changed {
                    p.tick()?;
                    if let Some(at) = self.find(row, keys) {
                        touched.insert(self.kept.get(at).serial);
                        places.push(at);
                    }
                }
                let new = self.near(reach, &places, &mut diff_lease)?;
                let last = (self.limit as u64).saturating_sub(reach);
                let stays = |s: &Segment| {
                    s.whole
                        && s.pos >= reach
                        && s.pos.saturating_add((s.hi - s.lo) as u64) <= last
                        && !touched.contains(&s.serial)
                };
                Self::segment_diff(&old, &new, stays, width, &mut diff_lease)?
            }
        };
        drop(old_lease);
        // Release scratch for the dropped index maps and segments while keeping
        // `removed` and `added` covered.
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

    /// The runs that leave and enter between two lists of segments, and the bytes of the
    /// lists.
    fn segment_diff(
        old: &[Segment],
        new: &[Segment],
        stays: impl Fn(&Segment) -> bool,
        width: usize,
        lease: &mut super::super::budget::ScratchLease,
    ) -> Result<(Vec<MoveRun>, Vec<MoveRun>, u64)> {
        let idx_entry = std::mem::size_of::<(u64, (i64, i64))>();
        for n in [old.len(), new.len()] {
            lease.try_reserve(sparkles_budget::sizes::table_bytes(
                sparkles_budget::sizes::table_capacity(n),
                idx_entry,
            ) as u64)?;
        }
        let base_bytes = lease.bytes();
        let idx = |v: &[Segment]| -> FxHashMap<u64, (i64, i64)> {
            v.iter().map(|s| (s.serial, (s.lo, s.hi))).collect()
        };
        let (oi, ni) = (idx(old), idx(new));
        let (removed, rem) = Self::leaving(old, &ni, &stays, width, base_bytes, lease)?;
        let base_bytes = base_bytes.saturating_add(rem);
        let (added, add) = Self::leaving(new, &oi, &stays, width, base_bytes, lease)?;
        Ok((removed, added, rem.saturating_add(add)))
    }

    /// The window's rows with their copies.
    fn window_runs(
        &self,
        lease: &mut super::super::budget::ScratchLease,
    ) -> Result<Vec<(Row, u64)>> {
        lease.try_reserve(self.segment_bytes(self.segment_count()))?;
        Ok(self
            .segment_slices()
            .map(|(e, lo, hi, _)| (e.row.clone(), (hi - lo) as u64))
            .collect())
    }

    /// The runs that leave and enter between two sequences of rows, and their bytes.
    fn sequence_diff(
        &self,
        p: &Pass,
        old: &[(Row, u64)],
        new: &[(Row, u64)],
        lease: &mut super::super::budget::ScratchLease,
    ) -> Result<(Vec<MoveRun>, Vec<MoveRun>, u64)> {
        let width = self.inner.schema.len();
        let moves = sequence_moves(&mut || p.check_control(), old, new, width, lease)?;
        let bytes = moves.bytes(self.inner.schema.len());
        Ok((moves.removed, moves.added, bytes))
    }

    /// Drop copies from the end until the kept rows fit the cap. The rows that lose
    /// their last copy lose their annotation.
    fn trim(&mut self, undo: &mut AnnUndo) {
        let cap = self.cap();
        let anns = &mut self.anns;
        self.kept.trim(cap, |e| forget(anns, undo, &e.row));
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
        self.fill_rows(p, rows, keep, false, &mut AnnUndo::default())
    }

    fn fill_rows(
        &mut self,
        p: &mut Pass,
        rows: Changes,
        keep: bool,
        prefix: bool,
        undo: &mut AnnUndo,
    ) -> Result<()> {
        p.check_control()?;
        let cap = usize::try_from(self.cap()).unwrap_or(usize::MAX);
        let width = self.inner.schema.len();
        let mut top: TopK<(Row, i64, Option<usize>)> = TopK::new(cap, self.asc.clone());
        let mut partial = false;
        let mut total = 0i64;
        // the window's rows stay allocated until the new ones replace them
        let per = std::mem::size_of::<(&[sparkles_core::id::Id], usize)>() as u64 + 16;
        let base_state = self.bytes();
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
            partial |= !total_keys(&keys);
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
            for (n, entry) in counts.iter_mut().zip(self.kept.iter()) {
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
            self.kept = Blocks::default();
            self.place(p, sorted)
        };
        if let Err(e) = placed {
            self.kept = Blocks::default();
            self.total = total;
            return Err(e);
        }
        self.total = total;
        self.partial = partial;
        self.prefix_ready = !partial;
        self.trim(undo);
        p.commit_window_state(self.bytes(), base_state)?;
        Ok(())
    }

    /// The heap's rows in order as the kept rows, each with all its copies.
    fn place(&mut self, p: &mut Pass, sorted: Vec<HeapEntry>) -> Result<()> {
        let mut place_lease = p.scratch_lease();
        place_lease.try_reserve(Blocks::bytes_for(sorted.len()))?;
        let mut kept = Blocks::default();
        let mut more = sorted.len();
        for e in sorted {
            p.tick()?;
            #[cfg(test)]
            count_down(&CANCEL_PLACING);
            let (row, w, _) = e.payload;
            more -= 1;
            let e = Entry {
                row,
                w,
                keys: e.keys.into(),
                serial: self.next_serial(),
            };
            kept.push(e, more);
        }
        p.check_control()?;
        self.kept = kept;
        drop(place_lease);
        Ok(())
    }

    /// Merge the heap's rows into the kept rows that the input still holds, whose copies
    /// in the input are `counts`. A kept row keeps at most its input's copies, its other
    /// copies in the heap join its entry, and the heap's other rows take their places
    /// after the kept rows they tie with.
    fn reconcile(&mut self, p: &mut Pass, sorted: Vec<HeapEntry>, counts: &[i64]) -> Result<()> {
        let mut rec_lease = p.scratch_lease();
        let extra_bytes =
            (counts.len() as u64).saturating_mul(2 * std::mem::size_of::<i64>() as u64);
        rec_lease.try_reserve(extra_bytes)?;
        let mut extra = vec![0i64; counts.len()];
        let kept_w: Vec<i64> = self.kept.iter().map(|e| e.w).collect();
        let fresh_slot = std::mem::size_of::<(Row, i64, Vec<SortKey>)>() as u64;
        let mut fresh = Vec::new();
        for e in sorted {
            p.tick()?;
            let (row, full, at) = e.payload;
            match at {
                Some(i) => {
                    let retained = counts[i].min(kept_w[i]);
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
        drop(kept_w);
        let mut more = self.kept.len().saturating_add(fresh.len());
        rec_lease.try_reserve(Blocks::bytes_for(more))?;
        let old = std::mem::take(&mut self.kept);
        let mut kept = Blocks::default();
        let mut fresh = fresh.into_iter().peekable();
        for (i, mut e) in old.into_entries().enumerate() {
            more -= 1;
            let w = counts[i].min(e.w).saturating_add(extra[i]);
            if w <= 0 {
                continue;
            }
            while let Some(f) = fresh.next_if(|f| self.cmp(&f.2, &e.keys) == Ordering::Less) {
                p.tick()?;
                #[cfg(test)]
                count_down(&CANCEL_PLACING);
                kept.push(self.fresh_entry(f), more);
                more -= 1;
            }
            p.tick()?;
            #[cfg(test)]
            count_down(&CANCEL_PLACING);
            e.w = w;
            kept.push(e, more);
        }
        for f in fresh {
            p.tick()?;
            #[cfg(test)]
            count_down(&CANCEL_PLACING);
            more -= 1;
            kept.push(self.fresh_entry(f), more);
        }
        p.check_control()?;
        self.kept = kept;
        drop(extra);
        drop(rec_lease);
        Ok(())
    }

    fn fresh_entry(&mut self, (row, w, keys): (Row, i64, Vec<SortKey>)) -> Entry {
        Entry {
            row,
            w,
            keys: keys.into(),
            serial: self.next_serial(),
        }
    }

    /// The memory of one kept row besides its keys' strings.
    fn per_row(&self) -> u64 {
        (std::mem::size_of::<Entry>()
            + KEYS_HEADER
            + self.keys.len() * std::mem::size_of::<SortKey>()) as u64
            + row_bytes(self.inner.schema.len())
    }

    /// The input's rows for a refill, and whether they are only its best `cap` copies.
    /// An operator that keeps its whole result gives it from its state, in the ids and
    /// values the circuit has. Otherwise the query engine's bounded top-k gives the best
    /// rows where [`source`](Self::source) allows, and the input's operators give them
    /// all where it does not.
    fn refill_rows(&mut self, p: &mut Pass) -> Result<(Changes, bool)> {
        if let Some(rows) = self.inner.state_rows(p)? {
            return Ok((rows, false));
        }
        if let Some(rows) = self.refill_prefix(p)? {
            return Ok((rows, true));
        }
        Ok((consolidate(self.inner.init(p)?), false))
    }

    /// Ask for the whole ordered prefix including OFFSET and the reserve.
    /// ORDER BY runs before projection so a projected duplicate still
    /// contributes one position per match. The input's operators keep the state that
    /// the pass's changes gave them.
    fn refill_prefix(&self, p: &mut Pass) -> Result<Option<Changes>> {
        use spargebra::algebra::{Expression, GraphPattern as G, OrderExpression};
        let Some(source) = &self.source else {
            return Ok(None);
        };
        if !self.prefix_ready
            || self.by_terms
            || self.limit == usize::MAX
            || !p.prov.is_none()
            || p.inference.is_some()
            || p.new.union_default_graph
            || self.keys.is_empty()
        {
            return Ok(None);
        }
        let Ok(length) = usize::try_from(self.cap()) else {
            return Ok(None);
        };
        let name = |col: usize| &p.vars[self.inner.schema[col] as usize];
        // Both this algebra and evaluate's SELECT wrapper overlap. The
        // query engine charges its own TopK through the child grant.
        let mut plan = p.scratch_lease();
        let names = self.inner.schema.iter().fold(0usize, |sum, &col| {
            sum.saturating_add(std::mem::size_of::<oxrdf::Variable>() + p.vars[col as usize].len())
        });
        let keys = self.keys.len() * std::mem::size_of::<OrderExpression>();
        let bytes = source_bytes(source)
            .saturating_add(4 * std::mem::size_of::<G>() + names + keys)
            .saturating_mul(2);
        plan.try_reserve(bytes as u64)?;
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
                inner: Box::new(source.clone()),
                expression,
            }),
            start: 0,
            length: Some(length),
        };
        p.evaluate(&ordered, &self.inner.schema, None).map(Some)
    }

    #[cfg(test)]
    fn inner_init(&mut self, p: &mut Pass) -> Result<Changes> {
        Ok(consolidate(self.inner.init(p)?))
    }

    /// Fill the empty window from the input's rows `rows`, whose annotations are `anns`,
    /// and return the window's rows.
    fn build(&mut self, p: &mut Pass, rows: Changes, anns: Option<Anns>) -> Result<Changes> {
        self.anns = AnnMap::default();
        self.fill(p, rows, false)?;
        if let Some(anns) = anns {
            self.take_annotations(p, anns, &mut AnnUndo::default())?;
        }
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

    pub fn init(&mut self, p: &mut Pass) -> Result<Changes> {
        self.moves = None;
        self.stale = false;
        let mark = p.output_lease_mark();
        let rows = consolidate(self.inner.init(p)?);
        let rows_leases = p.take_output_leases_since(mark);
        let out = self.build(p, rows, None)?;
        drop(rows_leases);
        Ok(out)
    }

    pub fn delta(&mut self, p: &mut Pass) -> Result<Changes> {
        self.moves = None;
        let mark = p.output_lease_mark();
        let c = consolidate(self.inner.delta(p)?);
        let c_leases = p.take_output_leases_since(mark);
        if c.is_empty() {
            drop(c_leases);
            if self.positions {
                self.moves = Some(Moves::default());
            }
            return Ok(Vec::new());
        }
        self.refresh(p)?;
        let keyed = self.keyed(p, c)?;
        drop(c_leases);
        self.step(p, keyed, false, &mut AnnUndo::default())
    }

    /// Apply the input's `changes` to the kept rows, whose keys are computed, and return
    /// the change of the window.
    fn step(
        &mut self,
        p: &mut Pass,
        keyed: Vec<Keyed>,
        annotated: bool,
        undo: &mut AnnUndo,
    ) -> Result<Changes> {
        let base_state = self.bytes();
        let mut old_lease = p.scratch_lease();
        if self.partial || keyed.iter().any(|(_, _, k)| !total_keys(k)) {
            // no sorted list without a total order: the input's rows again
            let before = Before::Rows(self.window_runs(&mut old_lease)?);
            let complete = self.kept.held() == self.total;
            let mark = p.output_lease_mark();
            let (rows, anns) = if complete {
                p.clear_window_scratch();
                (self.rows_after(p, keyed)?, None)
            } else {
                drop(keyed);
                p.clear_window_scratch();
                self.input_rows(p, annotated)?
            };
            let leases = p.take_output_leases_since(mark);
            let old = std::mem::take(&mut self.anns);
            self.fill(p, rows, false)?;
            self.anns = old;
            if let Some(anns) = anns {
                self.take_annotations(p, anns, undo)?;
            }
            drop(leases);
            if annotated && complete {
                let kept: FxHashSet<&Row> = self.kept.iter().map(|e| &e.row).collect();
                let gone: Vec<Row> = self
                    .anns
                    .keys()
                    .filter(|r| !kept.contains(r))
                    .cloned()
                    .collect();
                drop(kept);
                for row in gone {
                    forget(&mut self.anns, undo, &row);
                }
            }
            return self.diff(p, old_lease, before, &[]);
        }
        let before = self.before(p, &keyed, &mut old_lease)?;
        // Pre-admit the split remove/add vectors before partitioning `keyed`, and the
        // changed rows that the diff looks up again.
        let mut split_lease = p.scratch_lease();
        let slot = std::mem::size_of::<Keyed>() as u64;
        split_lease.try_reserve((keyed.len() as u64).saturating_mul(2 * slot))?;
        let mut changed = Vec::new();
        if matches!(before, Before::Near { .. }) {
            old_lease.try_reserve(
                (keyed.len() as u64).saturating_mul(slot + row_bytes(self.inner.schema.len())),
            )?;
            changed.extend(keyed.iter().map(|(r, _, k)| (r.clone(), k.clone())));
        }
        // removals first, so that an insert sees the kept rows without them
        let (rem, add): (Vec<_>, Vec<_>) = keyed.into_iter().partition(|(_, w, _)| *w < 0);
        for (r, w, k) in rem {
            p.tick()?;
            self.total += w;
            if let Some(at) = self.find(&r, &k) {
                let take = self.kept.get(at).w.min(-w);
                if take == self.kept.get(at).w {
                    let e = self.kept.remove(at);
                    forget(&mut self.anns, undo, &e.row);
                } else {
                    self.kept.add(at, -take);
                }
            }
        }
        for (r, w, k) in add {
            p.tick()?;
            let complete = self.kept.held() == self.total;
            self.total += w;
            if let Some(at) = self.find(&r, &k) {
                self.kept.add(at, w);
                continue;
            }
            // A row that ties with the last kept row may have copies that are not kept,
            // whose derivations this change does not carry.
            let enters = complete
                || self.kept.last().is_some_and(|l| {
                    let o = self.cmp(&k, &l.keys);
                    o == Ordering::Less || (o == Ordering::Equal && !annotated)
                });
            if !enters {
                continue;
            }
            let at = self
                .kept
                .partition(|e| self.cmp(&e.keys, &k) != Ordering::Greater);
            let serial = self.next_serial();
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
            self.trim(undo);
        }
        self.trim(undo);
        drop(split_lease);
        p.commit_window_state(self.bytes(), base_state)?;
        if self.kept.held() < self.need() && self.total > self.kept.held() {
            // the reserve ran out
            self.refills += 1;
            let mark = p.output_lease_mark();
            let (rows, prefix, anns) = if annotated {
                let (rows, anns) = self.input_rows(p, true)?;
                (rows, false, anns)
            } else {
                let (rows, prefix) = self.refill_rows(p)?;
                (rows, prefix, None)
            };
            let leases = p.take_output_leases_since(mark);
            self.fill_rows(p, rows, true, prefix, undo)?;
            if let Some(anns) = anns {
                self.take_annotations(p, anns, undo)?;
            }
            drop(leases);
        }
        self.diff(p, old_lease, before, &changed)
    }

    /// The rows of a window that keeps its whole input after `changes`, without
    /// evaluating the input.
    fn rows_after(&self, p: &mut Pass, changes: Vec<Keyed>) -> Result<Changes> {
        let width = self.inner.schema.len();
        let mut lease = p.scratch_lease();
        let entry = std::mem::size_of::<(Row, i64)>() as u64 + row_bytes(width);
        let n = self.kept.len().saturating_add(changes.len());
        let table = sparkles_budget::sizes::table_bytes(
            sparkles_budget::sizes::table_capacity(changes.len()),
            std::mem::size_of::<(Row, i64)>(),
        );
        lease.try_reserve(
            (n as u64)
                .saturating_mul(entry)
                .saturating_add(table as u64),
        )?;
        let mut change: FxHashMap<Row, i64> = changes.into_iter().map(|(r, w, _)| (r, w)).collect();
        let mut out = Changes::with_capacity(n);
        for e in self.kept.iter() {
            p.tick()?;
            let w = e.w + change.remove(&e.row).unwrap_or(0);
            if w > 0 {
                out.push((e.row.clone(), w));
            }
        }
        out.extend(change.into_iter().filter(|(_, w)| *w > 0));
        p.push_output_lease(lease);
        Ok(out)
    }

    /// The input's rows from its own operators, with their annotations if `annotated`.
    fn input_rows(&mut self, p: &mut Pass, annotated: bool) -> Result<(Changes, Option<Anns>)> {
        if !annotated {
            return Ok((consolidate(self.inner.init(p)?), None));
        }
        let rows = self.inner.init_a(p)?;
        let (c, a) = split(rows);
        Ok((c, Some(a)))
    }

    /// Give the kept rows the annotations of the input's rows after a fill, and drop
    /// those of the rows no longer kept.
    fn take_annotations(&mut self, p: &mut Pass, mut anns: Anns, undo: &mut AnnUndo) -> Result<()> {
        let (mode, width) = (p.prov, self.inner.schema.len());
        let max = mode.max_witnesses();
        let mut old = std::mem::take(&mut self.anns);
        let mut tracked = prov::map_bytes(&old, width);
        let old_bytes = tracked;
        let mut new = AnnMap::default();
        for e in self.kept.iter() {
            p.tick()?;
            let mut a = Ann::zero(mode);
            if let Some(d) = anns.remove(&e.row) {
                let growth = super::annotation_growth_for(&new, &e.row, &d, false, max);
                p.sync_op_state(
                    &mut tracked,
                    old_bytes + prov::map_bytes(&new, width) + growth,
                )?;
                a.absorb(d, max);
            }
            let was = old.remove(&e.row);
            if was.as_ref() != Some(&a) {
                undo.before.entry(e.row.clone()).or_insert(was);
            }
            if !a.is_zero() {
                new.insert(e.row.clone(), a);
            }
        }
        for (row, a) in old.iter() {
            undo.before
                .entry(row.clone())
                .or_insert_with(|| Some(a.clone()));
        }
        drop(old);
        self.anns = new;
        p.sync_op_state(&mut tracked, prov::map_bytes(&self.anns, width))
    }

    /// [`init`](Self::init) with annotations.
    pub fn init_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        self.moves = None;
        self.stale = false;
        let mark = p.output_lease_mark();
        let (rows, anns) = self.input_rows(p, true)?;
        let leases = p.take_output_leases_since(mark);
        let out = self.build(p, rows, anns)?;
        drop(leases);
        let mode = p.prov;
        Ok(out
            .into_iter()
            .map(|(r, w)| {
                let a = prov::get(&self.anns, &r, mode);
                (r, w, a)
            })
            .collect())
    }

    /// [`delta`](Self::delta) with annotations. A row that enters the window brings its
    /// input row's annotation, a row that leaves takes it back, and a change of a kept
    /// row's annotation passes when the window holds the row.
    pub fn delta_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        self.moves = None;
        let (mode, width) = (p.prov, self.inner.schema.len());
        let max = mode.max_witnesses();
        let (c, anns) = split(self.inner.delta_a(p)?);
        if c.is_empty() && anns.is_empty() {
            if self.positions {
                self.moves = Some(Moves::default());
            }
            return Ok(Vec::new());
        }
        self.refresh(p)?;
        let mut undo = AnnUndo::default();
        let out = if c.is_empty() {
            if self.positions {
                self.moves = Some(Moves::default());
            }
            Vec::new()
        } else {
            let keyed = self.keyed(p, c)?;
            let filled = self.refills;
            let partial = self.partial || keyed.iter().any(|(_, _, k)| !total_keys(k));
            let complete = self.kept.held() == self.total;
            let out = self.step(p, keyed, true, &mut undo)?;
            if self.refills != filled || (partial && !complete) {
                // the input's annotations were read again after its change
                return Ok(self.annotate(p, out, undo));
            }
            out
        };
        let mut tracked = prov::map_bytes(&self.anns, width);
        for (row, d) in anns {
            p.tick()?;
            let k = self.key_of(p, &row);
            let kept = if self.partial {
                self.kept.iter().any(|e| e.row == row)
            } else {
                self.find(&row, &k).is_some()
            };
            if !kept {
                continue;
            }
            let growth = super::annotation_growth_for(&self.anns, &row, &d, false, max);
            p.sync_op_state(&mut tracked, prov::map_bytes(&self.anns, width) + growth)?;
            undo.before
                .entry(row.clone())
                .or_insert_with(|| self.anns.get(&row).cloned());
            prov::absorb_row(&mut self.anns, &row, d, mode);
        }
        p.sync_op_state(&mut tracked, prov::map_bytes(&self.anns, width))?;
        Ok(self.annotate(p, out, undo))
    }

    /// The window's change `out` with the change of each row's annotation, from the
    /// annotations before the pass that `undo` keeps.
    fn annotate(&self, p: &Pass, out: Changes, undo: AnnUndo) -> AChanges {
        let mode = p.prov;
        let zero = || Ann::zero(mode);
        let mut moved: FxHashMap<Row, i64> = out.into_iter().collect();
        for row in undo.before.keys() {
            moved.entry(row.clone()).or_insert(0);
        }
        let starts = self.kept.starts();
        // without a total order no search finds a row
        let seen: Option<FxHashMap<&Row, i64>> = self.partial.then(|| {
            self.segment_slices()
                .map(|(e, lo, hi, _)| (&e.row, hi - lo))
                .collect()
        });
        moved
            .into_iter()
            .filter_map(|(row, dw)| {
                let now = match &seen {
                    Some(seen) => seen.get(&row).copied().unwrap_or(0),
                    None => self.visible(&starts, &row, &self.key_of(p, &row)),
                };
                let new = if now > 0 {
                    prov::get(&self.anns, &row, mode)
                } else {
                    zero()
                };
                let old = if now - dw > 0 {
                    match undo.before.get(&row) {
                        Some(a) => a.clone().unwrap_or_else(zero),
                        None => prov::get(&self.anns, &row, mode),
                    }
                } else {
                    zero()
                };
                let d = new.sub(&old);
                (dw != 0 || !d.is_zero()).then_some((row, dw, d))
            })
            .collect()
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
        let mut out = if self.by_terms {
            "in the order of the rows' N-Triples forms".to_string()
        } else {
            format!("ORDER BY {}", keys.join(" "))
        };
        if self.limit == usize::MAX {
            if self.offset > 0 {
                out += &format!(" OFFSET {}", self.offset);
            }
            return out;
        }
        out += &format!(" LIMIT {} OFFSET {}", self.limit, self.offset);
        out + &format!(", reserve {}", self.limit.max(MIN_RESERVE))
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

    /// The memory of the kept rows, their annotations and the moves of the latest pass,
    /// from counts that the pass keeps.
    pub fn bytes(&self) -> u64 {
        let per = self.per_row() - std::mem::size_of::<Entry>() as u64;
        let width = self.inner.schema.len();
        let moves = self.moves.as_ref().map_or(0, |m| m.bytes(width));
        self.kept.bytes()
            + self.kept.len() as u64 * per
            + moves
            + prov::map_bytes(&self.anns, width)
    }

    pub fn clear(&mut self) {
        self.kept = Blocks::default();
        self.total = 0;
        self.stale = false;
        self.partial = false;
        self.prefix_ready = false;
        self.anns = AnnMap::default();
        self.moves = None;
    }

    pub fn save(&self, w: &mut Writer) -> Result<()> {
        w.u64(WINDOW_STATE_VERSION);
        w.i64(self.total);
        w.u64(self.kept.len() as u64);
        for e in self.kept.iter() {
            w.row(&e.row)?;
            w.i64(e.w);
        }
        prov::save_map(w, &self.anns)
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<()> {
        use sparkles_core::error::Error;
        let version = r.u64()?;
        if version != WINDOW_STATE_VERSION {
            return Err(Error::Unsupported(format!(
                "unsupported window operator checkpoint state version {version}"
            )));
        }
        let total = r.i64()?;
        let n = r.u64()?;
        let width = self.inner.schema.len();
        let mut kept = Blocks::default();
        let mut held = 0i64;
        let per = self.per_row();
        for i in 0..n {
            let row = r.row()?;
            let w = r.i64()?;
            if row.len() != width || w <= 0 {
                return Err(Error::Corrupt(
                    "a view's window holds a row of another width or weight".into(),
                ));
            }
            held = held
                .checked_add(w)
                .ok_or_else(|| Error::Corrupt("a view's window holds too many rows".into()))?;
            r.charge_state(per)?;
            self.serial += 1;
            let e = Entry {
                row,
                w,
                keys: Arc::from([]),
                serial: self.serial,
            };
            kept.push(e, usize::try_from(n - i - 1).unwrap_or(0));
        }
        if held > total {
            return Err(Error::Corrupt(
                "a view's window holds more rows than its input".into(),
            ));
        }
        let anns = prov::load_map(r, self.prov)?;
        // the set refers to the kept rows, so it costs its slots alone
        let mut seen_lease = r.scratch_lease();
        seen_lease.try_reserve(sparkles_budget::sizes::table_bytes_for::<&Row>(
            sparkles_budget::sizes::table_capacity(kept.len()),
        ) as u64)?;
        let mut seen = FxHashSet::with_capacity_and_hasher(kept.len(), Default::default());
        if !kept.iter().all(|e| seen.insert(&e.row)) {
            return Err(Error::Corrupt("a view's window holds a row twice".into()));
        }
        if anns.keys().any(|row| !seen.contains(row)) {
            return Err(Error::Corrupt(
                "a view's window annotates a row it does not hold".into(),
            ));
        }
        drop(seen);
        drop(seen_lease);
        self.kept = kept;
        self.anns = anns;
        self.total = total;
        self.stale = true;
        self.prefix_ready = held == total;
        self.moves = None;
        Ok(())
    }
}

/// The input's annotations by row, each once.
type Anns = FxHashMap<Row, Ann>;

/// The weights and the annotations of annotated changes, each row once.
fn split(c: AChanges) -> (Changes, Anns) {
    let mut weights = Changes::new();
    let mut anns = Anns::default();
    for (r, w, a) in prov::consolidate(c) {
        if w != 0 {
            weights.push((r.clone(), w));
        }
        if !a.is_zero() {
            anns.insert(r, a);
        }
    }
    (weights, anns)
}

/// Drop the annotation of a row that is no longer kept, remembering it as it was.
fn forget(anns: &mut AnnMap, undo: &mut AnnUndo, row: &Row) {
    if let Some(a) = anns.remove(row) {
        undo.before.entry(row.clone()).or_insert(Some(a));
    }
}

/// The moves between two sequences of rows of `width` ids, whose lists `lease` covers
/// afterwards.
pub(crate) fn sequence_moves(
    check: &mut dyn FnMut() -> Result<()>,
    old: &[(Row, u64)],
    new: &[(Row, u64)],
    width: usize,
    lease: &mut super::super::budget::ScratchLease,
) -> Result<Moves> {
    lease.try_reserve(moves::between_scratch(old.len(), new.len()))?;
    let a: Vec<(&Row, u64)> = old.iter().map(|(r, n)| (r, *n)).collect();
    let b: Vec<(&Row, u64)> = new.iter().map(|(r, n)| (r, *n)).collect();
    let d = moves::between(&a, &b, check)?;
    let bytes = (d.removed.len() + d.added.len()) as u64
        * (std::mem::size_of::<MoveRun>() as u64 + width as u64 * 8);
    lease.try_reserve(bytes)?;
    let owned = |v: Vec<moves::Run<&Row>>| -> Vec<MoveRun> {
        v.into_iter()
            .map(|r| (r.pos, r.row.clone(), r.count))
            .collect()
    };
    Ok(Moves {
        removed: owned(d.removed),
        added: owned(d.added),
    })
}

/// Whether every pair of rows with these keys compares by one total order.
fn total_keys(keys: &[SortKey]) -> bool {
    keys.iter().all(SortKey::orders_totally)
}

/// The approximate bytes of an algebra expression, from the length of its text.
fn source_bytes(source: &GraphPattern) -> usize {
    source.to_string().len().saturating_mul(8)
}

/// The version of the operator's state in a checkpoint. Version 0 is the state before
/// the operator had one, which a compiler key of its own refuses first.
const WINDOW_STATE_VERSION: u64 = 1;

/// The reference counts in front of a row's shared keys.
const KEYS_HEADER: usize = 2 * std::mem::size_of::<usize>();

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

#[cfg(test)]
#[path = "window_unit_tests.rs"]
mod tests;
