//! The columnar derived tier: the facts the rules derive, in memory, by fact id and
//! sorted per predicate.
//!
//! A derived fact gets a dense `u32` id in the order of its first derivation, from the
//! graph's offset on, and the tier keeps its subject, object and predicate in one row of
//! 24 bytes by id ([`Row`]), so a fact is read from its id with one cache line, and the
//! facts of one merge are an interval of ids, which the semi-naive ranges of the engine
//! read. A hit in the graph's triple index checks its fact against the probed triple,
//! which three columns by id answered with three cache misses and the row answers with
//! one for most facts, since a row of 24 bytes straddles a 64-byte cache line in two of
//! eight places. Each predicate is a
//! relation with two orders of its ids, by subject then object and by object then
//! subject, as sorted runs ([`order::Order`], [`run::Run`]), and a list of its ids in
//! order. A probe with a bound predicate and subject searches the subject order, one with
//! a bound object the object order, and one with a bound predicate alone reads the list,
//! as it read the predicate's row list before.
//! Orders over the whole tier by subject and by object serve atoms with a variable
//! predicate and are built on demand.
//!
//! The row costs 24 bytes per fact, of which 4 are padding free for a later column, the
//! predicate's list of ids 4 and the two orders 10, with their fence keys, so a fact costs
//! 38 bytes in the tier, besides the graph's triple index that finds a fact by its triple.
//! The rows, lists and tables of the previous tier cost about 135 bytes.
//!
//! Deletion marks a fact dead in a bitmap. A dead fact stays in the orders, which skip
//! it, until a compaction drops it; a relation with a quarter of its facts dead is
//! rebuilt. A second bitmap marks the facts that count as explicit.

pub(crate) mod compact;
pub(crate) mod rows;
use rows::Rows;
pub(crate) mod join;
pub(crate) mod order;
pub(crate) mod records;
pub(crate) mod run;

use crate::budget::{BudgetFailure, Held, Meter, table_bytes};
use order::Order;
use rayon::prelude::*;
use run::Run;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use std::ops::Range;

pub(crate) type Triple = [u64; 3];

/// Batches smaller than this build their runs on the calling thread.
const PAR_MIN: usize = 1 << 14;

/// A fact: its subject, object and the index of its relation, in 24 bytes, so that the
/// three are read with one cache line in six of eight places and two otherwise. The last
/// four bytes are padding, free for a later column.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Row {
    pub s: u64,
    pub o: u64,
    pub ri: u32,
    _pad: u32,
}

impl Row {
    #[inline]
    fn new(s: u64, o: u64, ri: u32) -> Row {
        Row { s, o, ri, _pad: 0 }
    }
}

/// The row's bytes per fact.
pub(crate) const ROW: usize = size_of::<Row>();

/// Candidate ids for one access: pieces of sorted runs, or ranges of ids, in the order
/// the access visits them. A piece of a run that an id range meets only in part is
/// filtered by the range when visited, so [`len`](Self::len) is an upper bound of the
/// ids visited.
#[derive(Clone)]
pub(crate) struct Cands<'a> {
    parts: SmallVec<[Part<'a>; 4]>,
    lo: u32,
    hi: u32,
}

#[derive(Clone, Copy)]
enum Part<'a> {
    /// ids of a run, filtered by the range when the flag is set
    Ids(&'a [u32], bool),
    Range(u32, u32),
}

impl<'a> Cands<'a> {
    pub fn empty() -> Cands<'a> {
        Cands::with_bounds(0, 0)
    }

    /// The ids `[lo, hi)`, or nothing when `lo >= hi`.
    pub fn range(lo: u32, hi: u32) -> Cands<'a> {
        let mut c = Cands::with_bounds(lo, hi);
        if lo < hi {
            c.parts.push(Part::Range(lo, hi));
        }
        c
    }

    /// These ids, all of them.
    pub fn ids(ids: &'a [u32]) -> Cands<'a> {
        let mut c = Cands::with_bounds(0, u32::MAX);
        c.push_ids(ids, false);
        c
    }

    fn with_bounds(lo: u32, hi: u32) -> Cands<'a> {
        Cands {
            parts: SmallVec::new(),
            lo,
            hi,
        }
    }

    /// Add a piece. The ids of a filtered piece ascend.
    #[inline]
    pub(super) fn push_ids(&mut self, ids: &'a [u32], filtered: bool) {
        if !ids.is_empty() {
            self.parts.push(Part::Ids(ids, filtered));
        }
    }

    /// Add a piece, pre-admitting any `SmallVec` heap spill into `held` before allocating
    /// and updating `charged` to the live spilled byte count.
    #[inline]
    pub(super) fn try_push_ids_charged(
        &mut self,
        ids: &'a [u32],
        filtered: bool,
        held: &mut Held,
        charged: &mut usize,
    ) -> Result<(), BudgetFailure> {
        if ids.is_empty() {
            return Ok(());
        }
        if self.parts.len() == self.parts.capacity() {
            let old_bytes = *charged;
            let next = self.parts.capacity().saturating_mul(2).max(8);
            let next_bytes = next
                .checked_mul(size_of::<Part<'a>>())
                .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
            held.try_grow(next_bytes)?;
            self.parts.reserve_exact(next - self.parts.len());
            if old_bytes > 0 {
                held.shrink(old_bytes.min(held.bytes()));
            }
            let actual = self.parts.capacity().saturating_mul(size_of::<Part<'a>>());
            *charged = next_bytes;
            if actual > next_bytes {
                held.grow(actual - next_bytes)?;
                *charged = actual;
            }
        }
        self.parts.push(Part::Ids(ids, filtered));
        Ok(())
    }

    /// The ids visited at most.
    #[inline]
    pub fn len(&self) -> usize {
        self.parts
            .iter()
            .map(|p| match p {
                Part::Ids(s, _) => s.len(),
                Part::Range(a, b) => (b - a) as usize,
            })
            .sum()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// Whether a piece is filtered by the range when visited, so that
    /// [`len`](Self::len) counts ids that are not visited.
    fn filtered(&self) -> bool {
        self.parts.iter().any(|p| matches!(p, Part::Ids(_, true)))
    }

    /// The pieces without the ids the range leaves out. A filtered piece holds the ids
    /// of one key in one run, which ascend, so the range admits one interval of it,
    /// found by two searches and without a read of the ids between them.
    fn admitted(&self) -> SmallVec<[Part<'a>; 4]> {
        let (lo, hi) = (self.lo, self.hi);
        self.parts
            .iter()
            .map(|p| match *p {
                Part::Ids(s, true) => {
                    let a = s.partition_point(|&id| id < lo);
                    let b = s.partition_point(|&id| id < hi).max(a);
                    Part::Ids(&s[a..b], false)
                }
                p => p,
            })
            .collect()
    }

    /// The ids visited, exactly: [`len`](Self::len), or the ids the range admits when a
    /// piece is filtered by it.
    pub fn count(&self) -> usize {
        if self.filtered() {
            self.admitted().iter().map(Part::len).sum()
        } else {
            self.len()
        }
    }

    /// Up to `n` of the ids visited, evenly spaced in their order. A relation's ids and
    /// the ids of a probe ascend, whatever runs hold them, so the same facts give the
    /// same ids however they fall into runs, as long as no fact is dead: a dead fact
    /// stays among the candidates until a compaction of its run drops it.
    pub fn spread(&self, n: usize) -> Vec<u32> {
        let n = n.max(1);
        let parts = if self.filtered() {
            self.admitted()
        } else {
            self.parts.clone()
        };
        let len: usize = parts.iter().map(Part::len).sum();
        let step = len.div_ceil(n).max(1);
        (0..len)
            .step_by(step)
            .filter_map(|k| Self::nth(&parts, k))
            .collect()
    }

    /// Candidate `k` in order, of pieces that the range does not filter.
    fn nth(parts: &[Part<'a>], mut k: usize) -> Option<u32> {
        for p in parts {
            let n = p.len();
            if k < n {
                return Some(match *p {
                    Part::Ids(s, _) => s[k],
                    Part::Range(a, _) => a + k as u32,
                });
            }
            k -= n;
        }
        None
    }

    /// The ids, in order.
    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        let (lo, hi) = (self.lo, self.hi);
        self.parts.iter().flat_map(move |p| match *p {
            Part::Ids(s, false) => Iter::Ids(s.iter()),
            Part::Ids(s, true) => Iter::Filtered(s.iter(), lo, hi),
            Part::Range(a, b) => Iter::Range(a..b),
        })
    }

    /// Calls `f` with the ids in order until it returns false, and returns false then.
    /// An evaluation's scan visits its candidates this way: each piece is a plain loop
    /// over a slice or a range, so the loop around a candidate is a few instructions
    /// and the processor keeps the memory reads of several candidates in flight.
    #[inline(always)]
    pub fn try_each(&self, mut f: impl FnMut(u32) -> bool) -> bool {
        let (lo, hi) = (self.lo, self.hi);
        for p in &self.parts {
            match *p {
                Part::Ids(s, false) => {
                    for &id in s {
                        if !f(id) {
                            return false;
                        }
                    }
                }
                Part::Ids(s, true) => {
                    for &id in s {
                        if id >= lo && id < hi && !f(id) {
                            return false;
                        }
                    }
                }
                Part::Range(a, b) => {
                    for id in a..b {
                        if !f(id) {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }

    /// The first `n` candidates and the rest.
    pub fn split_at(&self, n: usize) -> (Cands<'a>, Cands<'a>) {
        let (mut head, mut tail) = (
            Cands::with_bounds(self.lo, self.hi),
            Cands::with_bounds(self.lo, self.hi),
        );
        let mut left = n;
        for p in &self.parts {
            let (a, b) = p.split_at(left);
            left -= a.len();
            head.add(a);
            tail.add(b);
        }
        (head, tail)
    }

    /// Pieces of at most `n` candidates.
    pub fn chunks(&self, n: usize) -> Vec<Cands<'a>> {
        let n = n.max(1);
        let mut out = Vec::new();
        let mut cur = Cands::with_bounds(self.lo, self.hi);
        let mut room = n;
        for p in &self.parts {
            let mut p = *p;
            loop {
                let (a, b) = p.split_at(room);
                room -= a.len();
                cur.add(a);
                if room == 0 {
                    out.push(std::mem::replace(
                        &mut cur,
                        Cands::with_bounds(self.lo, self.hi),
                    ));
                    room = n;
                }
                if b.len() == 0 {
                    break;
                }
                p = b;
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        out
    }

    fn add(&mut self, p: Part<'a>) {
        if p.len() > 0 {
            self.parts.push(p);
        }
    }

    /// Convert into an owning cursor for iterative stepping without holding borrows.
    #[inline]
    pub fn into_cursor(self) -> CandsCursor<'a> {
        CandsCursor {
            cands: self,
            part: 0,
            pos: 0,
        }
    }
}

/// Owning iterative cursor over a [`Cands`] slice set.
pub(crate) struct CandsCursor<'a> {
    cands: Cands<'a>,
    part: usize,
    pos: usize,
}

impl<'a> CandsCursor<'a> {
    /// Heap bytes owned by the cursor when `parts` spilled beyond inline capacity.
    #[inline]
    pub fn spilled_bytes(&self) -> usize {
        if self.cands.parts.spilled() {
            self.cands.parts.capacity() * std::mem::size_of::<Part<'a>>()
        } else {
            0
        }
    }

    /// Yield the next admitted candidate row id, or `None` when exhausted.
    #[inline]
    pub fn next(&mut self) -> Option<u32> {
        let (lo, hi) = (self.cands.lo, self.cands.hi);
        while let Some(&p) = self.cands.parts.get(self.part) {
            match p {
                Part::Ids(s, false) => {
                    if let Some(&id) = s.get(self.pos) {
                        self.pos += 1;
                        return Some(id);
                    }
                }
                Part::Ids(s, true) => {
                    while let Some(&id) = s.get(self.pos) {
                        self.pos += 1;
                        if id >= lo && id < hi {
                            return Some(id);
                        }
                    }
                }
                Part::Range(a, b) => {
                    let cur = a.saturating_add(self.pos as u32);
                    if cur < b {
                        self.pos += 1;
                        return Some(cur);
                    }
                }
            }
            self.part += 1;
            self.pos = 0;
        }
        None
    }
}

impl<'a> Part<'a> {
    fn len(&self) -> usize {
        match self {
            Part::Ids(s, _) => s.len(),
            Part::Range(a, b) => (b - a) as usize,
        }
    }

    fn split_at(self, n: usize) -> (Part<'a>, Part<'a>) {
        let n = n.min(self.len());
        match self {
            Part::Ids(s, f) => {
                let (a, b) = s.split_at(n);
                (Part::Ids(a, f), Part::Ids(b, f))
            }
            Part::Range(a, b) => (Part::Range(a, a + n as u32), Part::Range(a + n as u32, b)),
        }
    }
}

enum Iter<'a> {
    Ids(std::slice::Iter<'a, u32>),
    Filtered(std::slice::Iter<'a, u32>, u32, u32),
    Range(std::ops::Range<u32>),
}

impl Iterator for Iter<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        match self {
            Iter::Ids(it) => it.next().copied(),
            Iter::Filtered(it, lo, hi) => it.find(|&&id| id >= *lo && id < *hi).copied(),
            Iter::Range(r) => r.next(),
        }
    }
}

/// The facts of one predicate: its two orders and its dead facts.
pub(crate) struct Rel {
    pub p: u64,
    /// the ids, ascending, as the row list of a predicate was before the tier: a probe
    /// with the predicate alone reads them, and a count over an id range is a binary
    /// search in them
    pub ids: Vec<u32>,
    /// by subject, then id
    pub subj: Order,
    /// by object, then id
    pub obj: Order,
    /// dead facts still in the orders and the ids
    pub dead: u32,
    /// one past the largest id a compaction dropped from `ids`, or 0 when none was: a
    /// count of the relation's facts over a range that reaches below it reads the rows
    /// ([`Tier::count_rows_where`])
    pub dropped_hi: u32,
    /// number of dead ids dropped from `ids` by compaction, so whole-tier counts stay O(1)
    pub dropped: u32,
}

impl Rel {
    /// Drop the dead ids from `ids`, noting the largest in
    /// [`dropped_hi`](Self::dropped_hi) and the count in [`dropped`](Self::dropped).
    fn retain_alive(&mut self, keep: impl Fn(u32) -> bool) {
        let mut hi = self.dropped_hi;
        let mut dropped = self.dropped;
        self.ids.retain(|&id| {
            let alive = keep(id);
            if !alive {
                hi = hi.max(id + 1);
                dropped += 1;
            }
            alive
        });
        self.dropped_hi = hi;
        self.dropped = dropped;
    }

    /// The ids in `[lo, hi)`.
    #[inline]
    fn ids_in(&self, lo: u32, hi: u32) -> &[u32] {
        let a = if lo == 0 {
            0
        } else {
            self.ids.partition_point(|&id| id < lo)
        };
        let b = self.ids.partition_point(|&id| id < hi);
        &self.ids[a..b.max(a)]
    }
}

pub(crate) struct Tier {
    pub(crate) records: Option<records::Records>,
    /// the first id: ids before it are the base tier's
    offset: u32,
    /// the facts by id, each with the index of its relation in `rels`
    rows: Rows,
    rels: Vec<Rel>,
    /// the predicate of each relation, by its index in `rels`: a dense copy of `Rel::p`,
    /// so that reading a fact's triple reads eight bytes of one small array and not a
    /// field of the relation's large record
    preds: Vec<u64>,
    rel_of: FxHashMap<u64, u32>,
    /// by subject and by object over the whole tier, built on demand
    by_s: Option<Order>,
    by_o: Option<Order>,
    /// one bit per fact, set when it is dead (empty while none is)
    pub dead: Vec<u64>,
    dead_rows: u32,
    /// one bit per fact, set when it counts as explicit
    pub flags: Vec<u64>,
    /// a compaction takes no run with an id of this or more: the start of the delta of
    /// an iteration in progress
    floor: u32,
}

impl Tier {
    /// The final row scan still needs predicate IDs, flags and tombstones.
    pub(super) fn drop_probe_orders(&mut self) {
        self.by_s = None;
        self.by_o = None;
        self.records = None;
        self.rels = Vec::new();
        self.rel_of = FxHashMap::default();
    }

    pub fn new(offset: u32) -> Tier {
        Tier {
            records: None,
            offset,
            rows: Rows::new(),
            rels: Vec::new(),
            preds: Vec::new(),
            rel_of: FxHashMap::default(),
            by_s: None,
            by_o: None,
            dead: Vec::new(),
            dead_rows: 0,
            flags: Vec::new(),
            floor: u32::MAX,
        }
    }

    /// Protect the facts from id `floor` on from compaction, until the next call: an
    /// iteration reads them as its delta, and a run that a compaction merged across the
    /// delta's start would be read in part and counted by a scan.
    pub fn set_compaction_floor(&mut self, floor: u32) {
        self.floor = floor;
    }

    /// Lower the floor to `id` when it is above: a batch added between runs may be the
    /// delta a later run starts from, so later batches leave its runs alone until the
    /// engine sets the floor again.
    pub fn lower_floor(&mut self, id: u32) {
        self.floor = self.floor.min(id);
    }

    pub fn set_offset(&mut self, offset: u32) {
        debug_assert_eq!(self.rows.len(), 0);
        self.offset = offset;
    }

    #[inline]
    pub fn offset(&self) -> u32 {
        self.offset
    }

    /// The id after the last fact.
    #[inline]
    pub fn len(&self) -> u32 {
        self.offset + self.rows.len() as u32
    }

    /// The facts, dead ones included.
    #[inline]
    pub fn count(&self) -> usize {
        self.rows.len()
    }

    pub fn capacity(&self) -> usize {
        self.rows.capacity()
    }

    pub(crate) fn row_width(&self) -> usize {
        self.rows.width()
    }

    pub(crate) fn plan_rows(&self, cap: usize, fits: impl FnOnce() -> bool) -> Option<rows::Plan> {
        self.rows.plan(cap, fits)
    }

    pub(crate) fn apply_rows(&mut self, plan: rows::Plan) {
        self.rows.apply(plan);
    }

    pub fn reserve_exact(&mut self, n: usize) {
        self.rows.reserve_exact(n);
    }

    #[inline]
    fn at(&self, id: u32) -> usize {
        (id - self.offset) as usize
    }

    #[inline]
    pub fn triple(&self, id: u32) -> Triple {
        let r = self.rows.get(self.at(id));
        [r.s, self.preds[r.ri as usize], r.o]
    }

    /// Whether fact `id` is the triple `t`: one read of the row and of its relation's
    /// predicate.
    #[inline]
    pub fn eq(&self, id: u32, t: &Triple) -> bool {
        let r = self.rows.get(self.at(id));
        // one test of the three, without a branch on each component read from the row,
        // which the processor would otherwise follow before it issues the next probe
        (r.s == t[0]) & (r.o == t[2]) & (self.preds[r.ri as usize] == t[1])
    }

    /// The facts in id order, dead ones included.
    pub fn facts(&self) -> impl Iterator<Item = Triple> + '_ {
        self.facts_range(0, self.rows.len())
    }

    /// The facts at row indexes `[a, b)`, in id order, dead ones included.
    pub fn facts_range(&self, a: usize, b: usize) -> impl Iterator<Item = Triple> + '_ {
        (a..b)
            .map(|i| self.rows.get(i))
            .map(|r| [r.s, self.preds[r.ri as usize], r.o])
    }

    /// The bytes of the relation and predicate buffers and of the table that a fact with
    /// predicate `p` makes grow when it is pushed, and the bytes of the buffers they
    /// replace: none when the predicate has a relation. A moving growth allocates the
    /// new buffers while the old ones are alive, so the caller charges the first before
    /// the push and releases the second after it.
    #[inline]
    pub fn rel_growth(&self, p: u64) -> (usize, usize) {
        if self.rel_of.contains_key(&p) {
            return (0, 0);
        }
        let (mut grow, mut old) = (0, 0);
        if self.rels.len() == self.rels.capacity() {
            grow += (self.rels.capacity() * 2).max(4) * size_of::<Rel>();
            old += self.rels.capacity() * size_of::<Rel>();
        }
        if self.preds.len() == self.preds.capacity() {
            grow += (self.preds.capacity() * 2).max(4) * size_of::<u64>();
            old += self.preds.capacity() * size_of::<u64>();
        }
        if self.rel_of.len() == self.rel_of.capacity() {
            grow += table_bytes(
                crate::budget::table_grown(self.rel_of.capacity(), self.rel_of.len(), 1),
                size_of::<(u64, u32)>(),
            );
            old += table_bytes(self.rel_of.capacity(), size_of::<(u64, u32)>());
        }
        (grow, old)
    }

    /// Append a fact; the caller indexes it ([`index_new`](Self::index_new)) and
    /// charges [`rel_growth`](Self::rel_growth) first and releases its old bytes after.
    #[inline]
    pub fn push(&mut self, t: Triple) {
        let ri = match self.rel_of.get(&t[1]) {
            Some(&i) => i,
            None => {
                let i = self.rels.len() as u32;
                self.rels.push(Rel {
                    p: t[1],
                    ids: Vec::new(),
                    subj: Order::default(),
                    obj: Order::default(),
                    dead: 0,
                    dropped_hi: 0,
                    dropped: 0,
                });
                self.preds.push(t[1]);
                self.rel_of.insert(t[1], i);
                i
            }
        };
        self.rows.push(Row::new(t[0], t[2], ri));
    }

    #[inline]
    pub fn alive(&self, id: u32) -> bool {
        let i = self.at(id);
        self.dead
            .get(i / 64)
            .is_none_or(|w| w & (1 << (i % 64)) == 0)
    }

    /// The bytes the dead bitmap allocates to hold a bit for `id`, and the bytes of the
    /// allocation it releases then: both zero when the bit fits.
    pub fn dead_growth(&self, id: u32) -> (usize, usize) {
        bitmap_growth(&self.dead, self.at(id))
    }

    /// Pre-grow the dead bitmap backing capacity so subsequent [`kill`](Self::kill) calls
    /// for ids up to `id` never reallocate.
    pub fn reserve_dead(&mut self, id: u32) {
        let w = self.at(id) / 64;
        let cap = self.dead.capacity();
        if w >= cap {
            self.dead
                .reserve_exact(bitmap_grown(cap, w) - self.dead.len());
        }
    }

    /// Mark a live fact dead.
    pub fn kill(&mut self, id: u32) {
        let i = self.at(id);
        set_bit(&mut self.dead, i, true);
        self.dead_rows += 1;
        self.rels[self.rows.get(i).ri as usize].dead += 1;
        for o in [&mut self.by_s, &mut self.by_o].into_iter().flatten() {
            o.dead += 1;
        }
    }

    pub fn dead_rows(&self) -> u32 {
        self.dead_rows
    }

    #[inline]
    pub fn flagged(&self, id: u32) -> bool {
        let i = self.at(id);
        self.flags
            .get(i / 64)
            .is_some_and(|w| w & (1 << (i % 64)) != 0)
    }

    /// The bytes the flags allocate to hold a bit for `id`, and the bytes of the
    /// allocation they release then: both zero when the bit fits.
    pub fn flag_growth(&self, id: u32) -> (usize, usize) {
        bitmap_growth(&self.flags, self.at(id))
    }

    /// Pre-grow the flags bitmap backing capacity so subsequent [`set_flag`](Self::set_flag)
    /// calls for ids up to `id` never reallocate.
    pub fn reserve_flags(&mut self, id: u32) {
        let w = self.at(id) / 64;
        let cap = self.flags.capacity();
        if w >= cap {
            self.flags
                .reserve_exact(bitmap_grown(cap, w) - self.flags.len());
        }
    }

    pub fn set_flag(&mut self, id: u32, on: bool) {
        let i = self.at(id);
        if !on && self.flags.len() <= i / 64 {
            return;
        }
        set_bit(&mut self.flags, i, on);
    }

    #[cfg(test)]
    pub fn rels(&self) -> &[Rel] {
        &self.rels
    }

    #[inline]
    pub(crate) fn rel(&self, p: u64) -> Option<&Rel> {
        self.rel_of.get(&p).map(|&i| &self.rels[i as usize])
    }

    #[inline]
    fn rows(&self) -> &Rows {
        &self.rows
    }

    pub fn predicate_count(&self) -> usize {
        self.rels.len()
    }

    /// Calls `f` with each predicate of a fact from id `lo` on.
    pub fn predicates_since(&self, lo: u32, mut f: impl FnMut(u64)) {
        for r in &self.rels {
            if r.ids.last().is_some_and(|&id| id >= lo) {
                f(r.p);
            }
        }
    }

    /// Facts whose predicate satisfies `keep` and whose id is in `[lo, hi)`, dead ones
    /// included, also those a compaction dropped from their relation's list of ids.
    /// A relation whose list is whole over the range is counted from the list, and the
    /// others from the rows, in one pass over the range: a compaction drops ids only
    /// after deletions, such as the rewrites of an `owl:sameAs` merge.
    pub fn count_rows_where(&self, lo: u32, hi: u32, mut keep: impl FnMut(u64) -> bool) -> usize {
        let lo = lo.max(self.offset);
        let hi = hi.min(self.len());
        if lo >= hi {
            return 0;
        }
        let whole_tier = lo == self.offset && hi == self.len();
        let mut n = 0;
        let mut any_dropped = false;
        for r in &self.rels {
            if !keep(r.p) {
                continue;
            }
            if whole_tier {
                n += r.ids.len() + r.dropped as usize;
            } else if r.dropped_hi > lo {
                any_dropped = true;
            } else {
                n += r.ids_in(lo, hi).len();
            }
        }
        if any_dropped {
            for id in lo..hi {
                let row = self.rows.get((id - self.offset) as usize);
                let r = &self.rels[row.ri as usize];
                if r.dropped_hi > lo && keep(r.p) {
                    n += 1;
                }
            }
        }
        n
    }

    /// Facts with predicate `p` and an id in `[lo, hi)`, dead ones included.
    pub fn count_p(&self, p: u64, lo: u32, hi: u32) -> usize {
        let lo = lo.max(self.offset);
        if lo >= hi {
            return 0;
        }
        self.rel(p).map_or(0, |r| r.ids_in(lo, hi).len())
    }

    /// Distinct subjects and objects of predicate `p`, upper bounds.
    pub fn pstats(&self, p: u64) -> (usize, usize) {
        self.rel(p)
            .map_or((0, 0), |r| (r.subj.distinct(), r.obj.distinct()))
    }

    /// Distinct subjects, when the order by subject exists.
    pub fn distinct_subjects(&self) -> Option<usize> {
        self.by_s.as_ref().map(Order::distinct)
    }

    pub fn distinct_objects(&self) -> Option<usize> {
        self.by_o.as_ref().map(Order::distinct)
    }

    pub fn has_order(&self, subjects: bool) -> bool {
        if subjects {
            self.by_s.is_some()
        } else {
            self.by_o.is_some()
        }
    }

    /// Candidate ids for a pattern with the given bound positions and an id in
    /// `[lo, hi)`: a superset, which the caller checks component by component. A
    /// pattern with every position bound is the triple index's, not the tier's.
    pub fn cands(
        &self,
        s: Option<u64>,
        p: Option<u64>,
        o: Option<u64>,
        lo: u32,
        hi: u32,
    ) -> Cands<'_> {
        let lo = lo.max(self.offset);
        if lo >= hi {
            return Cands::empty();
        }
        let off = self.offset;
        let rows = &self.rows;
        let key_s = move |id: u32| rows.get((id - off) as usize).s;
        let key_o = move |id: u32| rows.get((id - off) as usize).o;
        let mut c = Cands::with_bounds(lo, hi);
        match (s, p, o) {
            (Some(s), Some(p), None) => {
                if let Some(r) = self.rel(p) {
                    r.subj.probe(s, lo, hi, &key_s, &mut c);
                }
            }
            (None, Some(p), Some(o)) => {
                if let Some(r) = self.rel(p) {
                    r.obj.probe(o, lo, hi, &key_o, &mut c);
                }
            }
            (None, Some(p), None) => {
                if let Some(r) = self.rel(p) {
                    c.push_ids(r.ids_in(lo, hi), false);
                }
            }
            (Some(s), None, o) => match (&self.by_s, o, &self.by_o) {
                (Some(m), _, _) => m.probe(s, lo, hi, &key_s, &mut c),
                (None, Some(o), Some(m)) => m.probe(o, lo, hi, &key_o, &mut c),
                _ => return Cands::range(lo, hi),
            },
            (None, None, Some(o)) => match &self.by_o {
                Some(m) => m.probe(o, lo, hi, &key_o, &mut c),
                None => return Cands::range(lo, hi),
            },
            (None, None, None) | (Some(_), Some(_), Some(_)) => return Cands::range(lo, hi),
        }
        c
    }

    /// Like [`cands`](Self::cands), pre-admitting any candidate-list heap spill into `held`
    /// before allocating and returning `(cands, spilled_bytes)`.
    pub fn try_cands_charged(
        &self,
        s: Option<u64>,
        p: Option<u64>,
        o: Option<u64>,
        lo: u32,
        hi: u32,
        held: &mut Held,
    ) -> Result<(Cands<'_>, usize), BudgetFailure> {
        let lo = lo.max(self.offset);
        if lo >= hi {
            return Ok((Cands::empty(), 0));
        }
        let off = self.offset;
        let rows = &self.rows;
        let key_s = move |id: u32| rows.get((id - off) as usize).s;
        let key_o = move |id: u32| rows.get((id - off) as usize).o;
        let mut c = Cands::with_bounds(lo, hi);
        let mut charged = 0usize;
        let res = match (s, p, o) {
            (Some(s), Some(p), None) => match self.rel(p) {
                Some(r) => r
                    .subj
                    .try_probe_charged(s, lo, hi, &key_s, &mut c, held, &mut charged),
                None => Ok(()),
            },
            (None, Some(p), Some(o)) => match self.rel(p) {
                Some(r) => r
                    .obj
                    .try_probe_charged(o, lo, hi, &key_o, &mut c, held, &mut charged),
                None => Ok(()),
            },
            (None, Some(p), None) => {
                if let Some(r) = self.rel(p) {
                    c.push_ids(r.ids_in(lo, hi), false);
                }
                Ok(())
            }
            (Some(s), None, o) => match (&self.by_s, o, &self.by_o) {
                (Some(m), _, _) => {
                    m.try_probe_charged(s, lo, hi, &key_s, &mut c, held, &mut charged)
                }
                (None, Some(o), Some(m)) => {
                    m.try_probe_charged(o, lo, hi, &key_o, &mut c, held, &mut charged)
                }
                _ => return Ok((Cands::range(lo, hi), 0)),
            },
            (None, None, Some(o)) => match &self.by_o {
                Some(m) => m.try_probe_charged(o, lo, hi, &key_o, &mut c, held, &mut charged),
                None => return Ok((Cands::range(lo, hi), 0)),
            },
            (None, None, None) | (Some(_), Some(_), Some(_)) => {
                return Ok((Cands::range(lo, hi), 0));
            }
        };
        if let Err(e) = res {
            drop(c);
            if charged > 0 {
                held.shrink(charged.min(held.bytes()));
            }
            return Err(e);
        }
        Ok((c, charged))
    }

    /// The heap of the rows, the relations with their orders, the orders over the whole
    /// tier and the bitmaps, by capacity.
    pub fn heap_bytes(&self) -> usize {
        let mut n = self.rows.capacity() * self.rows.width();
        n += self.records.as_ref().map_or(0, records::Records::bytes);
        n += self.rels.capacity() * size_of::<Rel>();
        n += self.preds.capacity() * size_of::<u64>();
        n += self
            .rels
            .iter()
            .map(|r| r.ids.capacity() * size_of::<u32>() + r.subj.heap_bytes() + r.obj.heap_bytes())
            .sum::<usize>();
        n += table_bytes(self.rel_of.capacity(), size_of::<(u64, u32)>());
        for o in [&self.by_s, &self.by_o].into_iter().flatten() {
            n += o.heap_bytes();
        }
        n += (self.dead.capacity() + self.flags.capacity()) * size_of::<u64>();
        n
    }

    /// Build the order by subject (`subjects`) or by object over the whole tier, its
    /// bytes charged to `m` before it is built.
    pub fn ensure_order(&mut self, subjects: bool, m: &mut Meter<'_>) -> Result<(), BudgetFailure> {
        if self.has_order(subjects) {
            return Ok(());
        }
        let n = self.rows.len();
        let live = n - self.dead_rows as usize;
        let off = self.offset;
        let (rows, dead) = (&self.rows, &self.dead);
        let keep = |id: u32| alive_in(dead, (id - off) as usize);
        // the ids, the sort's buffers and the run of the live ones, then the run's list;
        // the dead facts are sorted too, so that their keys count as the merges would
        // have counted them
        m.add(n * size_of::<u32>() + compact::sort_bytes(n) + Run::bytes_for(live))?;
        let ids: Vec<u32> = (off..off + n as u32).collect();
        let (run, keys, ghosts) = if subjects {
            compact::sorted_live(&ids, &|id: u32| rows.get((id - off) as usize).s, &keep, m)?
        } else {
            compact::sorted_live(&ids, &|id: u32| rows.get((id - off) as usize).o, &keep, m)?
        };
        drop(ids);
        m.sub(n * size_of::<u32>() + compact::sort_bytes(n));
        let order = Order::built(run, keys, ghosts, m)?;
        if subjects {
            self.by_s = Some(order);
        } else {
            self.by_o = Some(order);
        }
        Ok(())
    }

    /// Index the facts from row index `start` on: compact the runs each of their
    /// relations has below the floor, then append the new facts as one run per order,
    /// sorted. Growth is charged to `m` (and its strictness) before it is allocated.
    pub fn index_new(&mut self, start: usize, m: &mut Meter<'_>) -> Result<(), BudgetFailure> {
        let n = self.rows.len() - start;
        if n == 0 {
            return Ok(());
        }
        let off = self.offset;
        let floor = self.floor;
        let first = off + start as u32;
        // the new ids grouped by relation: a counting sort
        let nrels = self.rels.len();
        // the grouped ids, the two counting arrays and the tasks' results
        let scratch = n * size_of::<u32>()
            + 2 * (nrels + 1) * size_of::<usize>()
            + nrels * size_of::<Result<(usize, usize), BudgetFailure>>();
        m.add(scratch)?;
        let mut counts = vec![0usize; nrels + 1];
        let grouped = if nrels == 1 {
            counts[1] = n;
            (first..first + n as u32).collect::<Vec<_>>()
        } else {
            for i in start..self.rows.len() {
                let r = self.rows.get(i);
                counts[r.ri as usize + 1] += 1;
            }
            for i in 0..nrels {
                counts[i + 1] += counts[i];
            }
            let mut at = counts.clone();
            let mut grouped = vec![0u32; n];
            for j in 0..n {
                let r = self.rows.get(start + j);
                grouped[at[r.ri as usize]] = first + j as u32;
                at[r.ri as usize] += 1;
            }
            grouped
        };
        let Tier {
            rows,
            rels,
            by_s,
            by_o,
            dead,
            ..
        } = self;
        let (rows, dead): (&Rows, &[u64]) = (rows, dead);
        let keep = move |id: u32| alive_in(dead, (id - off) as usize);
        // each order sorts by its key and then id, so that the ids a probe finds ascend
        // within a run
        let key_s = move |id: u32| rows.get((id - off) as usize).s;
        let key_o = move |id: u32| rows.get((id - off) as usize).o;
        let (budget, strict) = (m.budget(), m.strict());
        let grouped_ref = &grouped;
        let counts = &counts;
        let t0 = std::time::Instant::now();
        // the bytes the task charged and the entries its compactions rewrote
        let task = |(ri, rel): (usize, &mut Rel)| -> Result<(usize, usize), BudgetFailure> {
            let mut meter = Meter::new(budget, strict);
            let new = &grouped_ref[counts[ri]..counts[ri + 1]];
            let mut rewrote = 0;
            if floor > 0 {
                // a relation with a quarter of its facts dead is rebuilt without them
                let all = rel.dead > 0 && rel.dead as usize * 4 >= rel.subj.len();
                if all {
                    rel.retain_alive(keep);
                }
                let (d, w) = compaction(&mut rel.subj, floor, all, &key_s, &keep, &mut meter)?;
                rewrote += w;
                rewrote += compaction(&mut rel.obj, floor, all, &key_o, &keep, &mut meter)?.1;
                rel.dead -= d as u32;
            }
            if !new.is_empty() {
                // the ids, which ascend already, in a list that doubles
                let (len, cap) = (rel.ids.len(), rel.ids.capacity());
                if len + new.len() > cap {
                    let grown = (cap * 2).max(len + new.len()).max(16);
                    meter.add(grown * size_of::<u32>())?;
                    rel.ids.reserve_exact(grown - len);
                    meter.sub(cap * size_of::<u32>());
                }
                rel.ids.extend_from_slice(new);
                let scratch = compact::sort_bytes(new.len());
                meter.add(scratch + 2 * Run::bytes_for(new.len()))?;
                // the keys no fact of the relation has had are new
                let (run, fresh) = compact::sorted(new, &key_s, rel.subj.is_new(), &|k| {
                    !rel.subj.holds(k, &key_s)
                });
                rel.subj.push_charged(run, fresh, &mut meter)?;
                let (run, fresh) = compact::sorted(new, &key_o, rel.obj.is_new(), &|k| {
                    !rel.obj.holds(k, &key_o)
                });
                rel.obj.push_charged(run, fresh, &mut meter)?;
                meter.sub(scratch);
            }
            Ok((meter.into_bytes(), rewrote))
        };
        let done: Vec<Result<(usize, usize), BudgetFailure>> = if n < PAR_MIN {
            rels.iter_mut().enumerate().map(task).collect()
        } else {
            rels.par_iter_mut().enumerate().map(task).collect()
        };
        let mut first_err = None;
        let mut rewrote = 0;
        for d in done {
            match d {
                Ok((b, w)) => {
                    m.adopt(b);
                    rewrote += w;
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        let t_rels = std::time::Instant::now();
        // the orders over the whole tier take the new facts as one run each; the new
        // ids in order take the place of the grouped ones
        drop(grouped);
        let all: Vec<u32> = if by_s.is_some() || by_o.is_some() {
            (first..off + (start + n) as u32).collect()
        } else {
            Vec::new()
        };
        for (order, subjects) in [(by_s, true), (by_o, false)] {
            let Some(order) = order else { continue };
            if floor > 0 {
                let whole = order.dead > 0 && order.dead as usize * 4 >= order.len();
                let (d, w) = if subjects {
                    compaction(order, floor, whole, &key_s, &keep, m)?
                } else {
                    compaction(order, floor, whole, &key_o, &keep, m)?
                };
                rewrote += w;
                order.dead -= d as u32;
            }
            let scratch = compact::sort_bytes(n);
            m.add(scratch + Run::bytes_for(n))?;
            let (run, fresh) = if subjects {
                compact::sorted(&all, &key_s, order.is_new(), &|k| !order.holds(k, &key_s))
            } else {
                compact::sorted(&all, &key_o, order.is_new(), &|k| !order.holds(k, &key_o))
            };
            order.push_charged(run, fresh, m)?;
            m.sub(scratch);
        }
        drop(all);
        m.sub(scratch);
        tracing::trace!(
            new = n,
            rewrote,
            rels_ms = (t_rels - t0).as_millis() as u64,
            whole_ms = t_rels.elapsed().as_millis() as u64,
            "index"
        );
        Ok(())
    }

    /// Prepare all tier allocations, order compactions, sorted runs, and bitmap capacity
    /// growths for appending a single-predicate batch of distinct, non-live `triples`
    /// without mutating `self`. All retained post-commit growth is charged to `commit_held`
    /// and all temporary sort/merge buffers to `scratch_held`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_single_predicate_batch(
        &self,
        triples: &[Triple],
        max_kill: Option<u32>,
        max_flag: Option<u32>,
        commit_held: &mut Held,
        scratch_held: &mut Held,
        ctx: &str,
        check: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<PreparedTierBatch> {
        check()?;
        if let Some(r) = max_kill {
            let (grow, _) = self.dead_growth(r);
            commit_held
                .try_grow(grow)
                .map_err(|e| e.with_context(ctx.into()))?;
        }
        if let Some(r) = max_flag {
            let (grow, _) = self.flag_growth(r);
            commit_held
                .try_grow(grow)
                .map_err(|e| e.with_context(ctx.into()))?;
        }
        if triples.is_empty() {
            return Ok(PreparedTierBatch {
                max_kill,
                max_flag,
                pred: 0,
                row_plan: None,
                ids_retain_alive: false,
                ids_next_cap: 0,
                rel_subj: None,
                rel_obj: None,
                by_s: None,
                by_o: None,
            });
        }

        let n = triples.len();
        let pred = triples[0][1];
        debug_assert!(triples.iter().all(|t| t[1] == pred));
        let off = self.offset;
        let start = self.rows.len();
        let first = self.len();
        let floor = self.floor;

        let (rel_grow, _) = self.rel_growth(pred);
        commit_held
            .try_grow(rel_grow)
            .map_err(|e| e.with_context(ctx.into()))?;

        let mut next = self.rows.capacity();
        while next < start + n {
            next = (next * 2).max(16);
        }
        let mut fits = self.rows.can_pack(next);
        if fits {
            for block in triples.chunks(1024) {
                check()?;
                if !block.iter().all(rows::fits) {
                    fits = false;
                    break;
                }
            }
        }
        let row_plan = self.rows.plan(next, || fits);
        if let Some(plan) = row_plan {
            commit_held
                .try_grow(plan.bytes())
                .map_err(|e| e.with_context(ctx.into()))?;
        }

        let keep = |id: u32| alive_in(&self.dead, (id - off) as usize);
        let existing_rel = self.rel(pred);
        let ids_retain_alive = existing_rel
            .is_some_and(|r| floor > 0 && r.dead > 0 && r.dead as usize * 4 >= r.subj.len());
        let (ids_len_after, ids_cap) = match existing_rel {
            None => (0, 0),
            Some(r) => {
                let len = if ids_retain_alive {
                    let mut alive = 0usize;
                    for (i, &id) in r.ids.iter().enumerate() {
                        if i & 0x3FF == 0 {
                            #[cfg(test)]
                            bump_order_prep(|p| p.recount_visited = i);
                            check()?;
                        }
                        if keep(id) {
                            alive += 1;
                        }
                    }
                    #[cfg(test)]
                    bump_order_prep(|p| p.recount_visited = r.ids.len());
                    alive
                } else {
                    r.ids.len()
                };
                (len, r.ids.capacity())
            }
        };
        let ids_next_cap = if ids_len_after + n > ids_cap {
            let grown = (ids_cap * 2).max(ids_len_after + n).max(16);
            commit_held
                .try_grow(grown * size_of::<u32>())
                .map_err(|e| e.with_context(ctx.into()))?;
            grown
        } else {
            0
        };

        let new_ids_bytes = n * size_of::<u32>();
        scratch_held
            .try_grow(new_ids_bytes)
            .map_err(|e| e.with_context(ctx.into()))?;
        let new_ids: Vec<u32> = (first..first + n as u32).collect();

        let existing_key_s = |id: u32| self.rows.get((id - off) as usize).s;
        let existing_key_o = |id: u32| self.rows.get((id - off) as usize).o;
        let new_key_s = |id: u32| triples[(id - first) as usize][0];
        let new_key_o = |id: u32| triples[(id - first) as usize][2];

        let rel_subj = Some(prepare_order_update(
            existing_rel.map(|r| &r.subj),
            &new_ids,
            floor,
            ids_retain_alive,
            &existing_key_s,
            &new_key_s,
            &keep,
            commit_held,
            scratch_held,
            ctx,
            "subject order",
            check,
        )?);
        let rel_obj = Some(prepare_order_update(
            existing_rel.map(|r| &r.obj),
            &new_ids,
            floor,
            ids_retain_alive,
            &existing_key_o,
            &new_key_o,
            &keep,
            commit_held,
            scratch_held,
            ctx,
            "object order",
            check,
        )?);
        let by_s = match &self.by_s {
            Some(order) => {
                let all = order.dead > 0 && order.dead as usize * 4 >= order.len();
                Some(prepare_order_update(
                    Some(order),
                    &new_ids,
                    floor,
                    all,
                    &existing_key_s,
                    &new_key_s,
                    &keep,
                    commit_held,
                    scratch_held,
                    ctx,
                    "whole-tier subject order",
                    check,
                )?)
            }
            None => None,
        };
        let by_o = match &self.by_o {
            Some(order) => {
                let all = order.dead > 0 && order.dead as usize * 4 >= order.len();
                Some(prepare_order_update(
                    Some(order),
                    &new_ids,
                    floor,
                    all,
                    &existing_key_o,
                    &new_key_o,
                    &keep,
                    commit_held,
                    scratch_held,
                    ctx,
                    "whole-tier object order",
                    check,
                )?)
            }
            None => None,
        };

        drop(new_ids);
        scratch_held.shrink(new_ids_bytes);

        Ok(PreparedTierBatch {
            max_kill,
            max_flag,
            pred,
            row_plan,
            ids_retain_alive,
            ids_next_cap,
            rel_subj,
            rel_obj,
            by_s,
            by_o,
        })
    }

    /// Infallibly commit a [`PreparedTierBatch`] whose allocations have already been
    /// pre-admitted into the owning graph's budget holder.
    pub(crate) fn commit_single_predicate_batch(
        &mut self,
        triples: &[Triple],
        batch: PreparedTierBatch,
    ) {
        if let Some(r) = batch.max_kill {
            self.reserve_dead(r);
        }
        if let Some(r) = batch.max_flag {
            self.reserve_flags(r);
        }
        if triples.is_empty() {
            return;
        }
        let first = self.len();
        if let Some(plan) = batch.row_plan {
            self.rows.apply(plan);
        }
        for &t in triples {
            self.push(t);
        }
        let ri = self.rel_of[&batch.pred] as usize;
        let off = self.offset;
        let dead = &self.dead;
        let rel = &mut self.rels[ri];
        if batch.ids_retain_alive {
            rel.retain_alive(|id| alive_in(dead, (id - off) as usize));
        }
        if batch.ids_next_cap > 0 {
            rel.ids.reserve_exact(batch.ids_next_cap - rel.ids.len());
        }
        rel.ids.extend(first..first + triples.len() as u32);
        let dropped = apply_order_update(
            &mut rel.subj,
            batch.rel_subj.expect("prepared rel_subj order update"),
        );
        let _ = apply_order_update(
            &mut rel.obj,
            batch.rel_obj.expect("prepared rel_obj order update"),
        );
        rel.dead -= dropped as u32;
        if let (Some(order), Some(update)) = (&mut self.by_s, batch.by_s) {
            let dropped = apply_order_update(order, update);
            order.dead -= dropped as u32;
        }
        if let (Some(order), Some(update)) = (&mut self.by_o, batch.by_o) {
            let dropped = apply_order_update(order, update);
            order.dead -= dropped as u32;
        }
        self.lower_floor(first);
    }
}

struct PreparedCompaction {
    which: Range<usize>,
    run: Run,
    dropped: usize,
    new_ghosts: Option<Vec<u64>>,
}

struct PreparedOrderUpdate {
    compact: Option<PreparedCompaction>,
    run: Run,
    fresh: usize,
    next_runs_cap: usize,
}

pub(crate) struct PreparedTierBatch {
    max_kill: Option<u32>,
    max_flag: Option<u32>,
    pred: u64,
    row_plan: Option<rows::Plan>,
    ids_retain_alive: bool,
    ids_next_cap: usize,
    rel_subj: Option<PreparedOrderUpdate>,
    rel_obj: Option<PreparedOrderUpdate>,
    by_s: Option<PreparedOrderUpdate>,
    by_o: Option<PreparedOrderUpdate>,
}

#[allow(clippy::too_many_arguments)]
fn prepare_order_update(
    existing: Option<&Order>,
    new_ids: &[u32],
    floor: u32,
    all: bool,
    existing_key: &(impl Fn(u32) -> u64 + Sync),
    new_key: &(impl Fn(u32) -> u64 + Sync),
    keep: &(impl Fn(u32) -> bool + Sync),
    commit_held: &mut Held,
    scratch_held: &mut Held,
    ctx: &str,
    order_label: &str,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<PreparedOrderUpdate> {
    let stage_ctx = || format!("{ctx}: {order_label}");
    check()?;
    let compact = if let Some(order) = existing
        && floor > 0
        && let Some(which) = order.compaction(floor, all)
    {
        let runs = &order.runs()[which.clone()];
        let total: usize = runs.iter().map(Run::len).sum();
        let scratch = compact::merge_bytes(total);
        scratch_held
            .try_grow(scratch)
            .map_err(|e| e.with_context(stage_ctx()))?;
        let run_max_bytes = Run::bytes_for(total);
        commit_held
            .try_grow(run_max_bytes)
            .map_err(|e| e.with_context(stage_ctx()))?;
        let run = compact::merged_controlled(runs, existing_key, keep, check)?;
        let run_actual_bytes = run.heap_bytes();
        if run_max_bytes > run_actual_bytes {
            commit_held.shrink(run_max_bytes - run_actual_bytes);
        }
        let dropped = total - run.len();
        let new_ghosts = if dropped > 0 {
            let gone_bytes = dropped * size_of::<u64>();
            scratch_held
                .try_grow(gone_bytes)
                .map_err(|e| e.with_context(stage_ctx()))?;
            let mut gone =
                compact::dropped_keys_controlled(runs, existing_key, keep, dropped, check)?;
            let still_held = |k: u64| {
                run.holds(k, existing_key)
                    || order.runs()[..which.start]
                        .iter()
                        .any(|r| r.holds(k, existing_key))
                    || order.runs()[which.end..]
                        .iter()
                        .any(|r| r.holds(k, existing_key))
            };
            // Compact `gone` in place so each key is checked with `still_held` at most once.
            let mut fresh_ghosts = 0usize;
            for read in 0..gone.len() {
                if read & 0x3FF == 0 {
                    check()?;
                }
                let k = gone[read];
                if !still_held(k) {
                    gone[fresh_ghosts] = k;
                    fresh_ghosts += 1;
                }
                #[cfg(test)]
                bump_order_prep(|p| p.ghost_checked += 1);
            }
            gone.truncate(fresh_ghosts);
            let merged_ghosts = if fresh_ghosts > 0 {
                let cap_len = order.ghosts().len() + fresh_ghosts;
                commit_held
                    .try_grow(cap_len * size_of::<u64>())
                    .map_err(|e| e.with_context(stage_ctx()))?;
                let mut all_ghosts = Vec::with_capacity(cap_len);
                let old_ghosts = order.ghosts();
                let mut oi = 0usize;
                let mut ni = 0usize;
                let mut merge_ticks = 0usize;
                loop {
                    if merge_ticks & 0x3FF == 0 {
                        check()?;
                    }
                    merge_ticks += 1;
                    match (old_ghosts.get(oi).copied(), gone.get(ni).copied()) {
                        (Some(a), Some(b)) if a < b => {
                            all_ghosts.push(a);
                            oi += 1;
                        }
                        (Some(a), Some(b)) if b < a => {
                            all_ghosts.push(b);
                            ni += 1;
                        }
                        (Some(a), Some(_)) => {
                            all_ghosts.push(a);
                            oi += 1;
                            ni += 1;
                        }
                        (Some(a), None) => {
                            all_ghosts.push(a);
                            oi += 1;
                        }
                        (None, Some(b)) => {
                            all_ghosts.push(b);
                            ni += 1;
                        }
                        (None, None) => break,
                    }
                }
                Some(all_ghosts)
            } else {
                None
            };
            drop(gone);
            scratch_held.shrink(gone_bytes);
            merged_ghosts
        } else {
            None
        };
        scratch_held.shrink(scratch);
        Some(PreparedCompaction {
            which,
            run,
            dropped,
            new_ghosts,
        })
    } else {
        None
    };

    check()?;
    let n = new_ids.len();
    let sort_scratch = compact::sort_bytes(n);
    scratch_held
        .try_grow(sort_scratch)
        .map_err(|e| e.with_context(stage_ctx()))?;
    commit_held
        .try_grow(Run::bytes_for(n))
        .map_err(|e| e.with_context(stage_ctx()))?;
    let (run, fresh) = match (existing, &compact) {
        (None, _) => compact::sorted_controlled(new_ids, new_key, true, &|_| true, check)?,
        (Some(order), None) => compact::sorted_controlled(
            new_ids,
            new_key,
            order.is_new(),
            &|k| !order.holds(k, existing_key),
            check,
        )?,
        (Some(order), Some(pc)) => {
            let ghosts = pc.new_ghosts.as_deref().unwrap_or(order.ghosts());
            let is_new =
                pc.run.len() == 0 && order.runs().len() == pc.which.len() && ghosts.is_empty();
            compact::sorted_controlled(
                new_ids,
                new_key,
                is_new,
                &|k| {
                    !(pc.run.holds(k, existing_key)
                        || order.runs()[..pc.which.start]
                            .iter()
                            .any(|r| r.holds(k, existing_key))
                        || order.runs()[pc.which.end..]
                            .iter()
                            .any(|r| r.holds(k, existing_key))
                        || ghosts.binary_search(&k).is_ok())
                },
                check,
            )?
        }
    };
    scratch_held.shrink(sort_scratch);

    let (len_after_compact, cap) = match (existing, &compact) {
        (None, _) => (0, 0),
        (Some(order), None) => (order.runs().len(), order.runs_capacity()),
        (Some(order), Some(pc)) => (
            order.runs().len() - pc.which.len() + usize::from(pc.run.len() > 0),
            order.runs_capacity(),
        ),
    };
    let next_runs_cap = if run.len() > 0 && len_after_compact >= cap {
        let next = (cap * 2).max(len_after_compact + 1).max(4);
        commit_held
            .try_grow(next * size_of::<Run>())
            .map_err(|e| e.with_context(stage_ctx()))?;
        next
    } else {
        0
    };

    Ok(PreparedOrderUpdate {
        compact,
        run,
        fresh,
        next_runs_cap,
    })
}

fn apply_order_update(order: &mut Order, update: PreparedOrderUpdate) -> usize {
    let mut dropped = 0usize;
    if let Some(pc) = update.compact {
        dropped = pc.dropped;
        order.replace(pc.which, pc.run);
        if let Some(ghosts) = pc.new_ghosts {
            order.set_ghosts(ghosts);
        }
    }
    if update.next_runs_cap > 0 {
        order.reserve_runs_exact(update.next_runs_cap);
    }
    order.push(update.run, update.fresh);
    dropped
}

#[cfg(test)]
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct OrderPrepProgress {
    pub recount_visited: usize,
    pub merge_emitted: usize,
    pub ghost_checked: usize,
    pub sort_compared: usize,
    pub(super) in_batch_sort: bool,
}

#[cfg(test)]
thread_local! {
    static ORDER_PREP_PROGRESS: std::cell::Cell<Option<OrderPrepProgress>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
#[inline]
pub(super) fn bump_order_prep(f: impl FnOnce(&mut OrderPrepProgress)) {
    ORDER_PREP_PROGRESS.with(|cell| {
        if let Some(mut progress) = cell.get() {
            f(&mut progress);
            cell.set(Some(progress));
        }
    });
}

#[cfg(test)]
pub(crate) struct OrderPrepProgressGuard;

#[cfg(test)]
impl Drop for OrderPrepProgressGuard {
    fn drop(&mut self) {
        ORDER_PREP_PROGRESS.with(|cell| cell.set(None));
    }
}

#[cfg(test)]
pub(crate) fn track_order_prep_progress() -> OrderPrepProgressGuard {
    ORDER_PREP_PROGRESS.with(|cell| cell.set(Some(OrderPrepProgress::default())));
    OrderPrepProgressGuard
}

#[cfg(test)]
pub(crate) fn read_order_prep_progress() -> OrderPrepProgress {
    ORDER_PREP_PROGRESS.with(|cell| cell.get().unwrap_or_default())
}

/// Merge the runs the order's policy names below `floor`, or with `all` every run
/// below it, without dead facts, keeping the keys left without a fact as ghosts. Returns
/// the dead facts dropped and the entries read.
fn compaction(
    order: &mut Order,
    floor: u32,
    all: bool,
    key: &(impl Fn(u32) -> u64 + Sync),
    keep: &(impl Fn(u32) -> bool + Sync),
    m: &mut Meter<'_>,
) -> Result<(usize, usize), BudgetFailure> {
    let Some(which) = order.compaction(floor, all) else {
        return Ok((0, 0));
    };
    let runs = &order.runs()[which.clone()];
    let total: usize = runs.iter().map(Run::len).sum();
    let old: usize = runs.iter().map(Run::heap_bytes).sum();
    let scratch = compact::merge_bytes(total);
    m.add(scratch + Run::bytes_for(total))?;
    let run = compact::merged(runs, key, keep);
    let dropped = total - run.len();
    let gone = if dropped > 0 {
        m.add(dropped * size_of::<u64>())?;
        compact::dropped_keys(runs, key, keep, dropped)
    } else {
        Vec::new()
    };
    order.replace(which, run);
    m.sub(scratch + old);
    if dropped > 0 {
        order.keep_ghosts(&gone, key, m)?;
        drop(gone);
        m.sub(dropped * size_of::<u64>());
    }
    Ok((dropped, total))
}

#[inline]
fn alive_in(dead: &[u64], i: usize) -> bool {
    dead.get(i / 64).is_none_or(|w| w & (1 << (i % 64)) == 0)
}

/// The words a bitmap of capacity `cap` grows to for word `w`.
fn bitmap_grown(cap: usize, w: usize) -> usize {
    (cap * 2).max(w + 1).max(4)
}

/// The allocation `bits` makes to hold bit `i`, while the old one is alive, and the old
/// one's bytes, released after: both zero when the capacity holds the bit.
fn bitmap_growth(bits: &Vec<u64>, i: usize) -> (usize, usize) {
    let (w, cap) = (i / 64, bits.capacity());
    if w < cap {
        (0, 0)
    } else {
        (
            bitmap_grown(cap, w) * size_of::<u64>(),
            cap * size_of::<u64>(),
        )
    }
}

fn set_bit(bits: &mut Vec<u64>, i: usize, on: bool) {
    let w = i / 64;
    if bits.len() <= w {
        let cap = bits.capacity();
        if w + 1 > cap {
            bits.reserve_exact(bitmap_grown(cap, w) - bits.len());
        }
        bits.resize(w + 1, 0);
    }
    if on {
        bits[w] |= 1 << (i % 64);
    } else {
        bits[w] &= !(1 << (i % 64));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::Budget;

    /// A fact with a new predicate charges the relation and predicate buffers it grows
    /// in full, since a moving growth allocates them while the old ones are alive, and
    /// returns the old ones' bytes for release after the push.
    #[test]
    fn a_new_predicate_charges_the_whole_grown_buffers() {
        let mut t = Tier::new(0);
        for p in 1..=4u64 {
            t.push([1, p, 2]);
        }
        let (rels, preds) = (t.rels.capacity(), t.preds.capacity());
        assert_eq!((t.rels.len(), t.preds.len()), (rels, preds));
        let (grow, old) = t.rel_growth(5);
        let full = (rels * 2) * size_of::<Rel>() + (preds * 2) * size_of::<u64>();
        assert!(grow >= full, "{grow} < {full}");
        assert!(old >= rels * size_of::<Rel>() + preds * size_of::<u64>());
        assert_eq!(t.rel_growth(4), (0, 0));
        t.push([1, 5, 2]);
        assert!(
            t.rels.capacity() * size_of::<Rel>() + t.preds.capacity() * size_of::<u64>() <= grow
        );
    }

    fn tier(ts: &[Triple]) -> Tier {
        let mut t = Tier::new(0);
        for &x in ts {
            t.push(x);
        }
        let b = Budget::unlimited();
        let mut m = Meter::new(&b, true);
        t.index_new(0, &mut m).unwrap();
        t
    }

    fn ids(c: Cands<'_>) -> Vec<u32> {
        c.iter().collect()
    }

    #[test]
    fn spread_and_count_of_candidates() {
        // 40 facts of one subject
        let ts: Vec<Triple> = (0..40).map(|i| [1, 10, 100 + i]).collect();
        let t = tier(&ts);
        let all = t.cands(Some(1), Some(10), None, 0, 40);
        assert_eq!((all.len(), all.count()), (40, 40));
        assert_eq!(all.spread(4), [0, 10, 20, 30]);
        // more asked for than there are: each once
        assert_eq!(all.spread(100).len(), 40);
        assert!(Cands::empty().spread(4).is_empty());
        assert_eq!(Cands::range(5, 9).spread(2), [5, 7]);
        // a part of the run: the count and the spread are of the ids the range admits
        let part = t.cands(Some(1), Some(10), None, 10, 20);
        assert_eq!(ids(part.clone()), (10..20).collect::<Vec<u32>>());
        assert_eq!(part.count(), 10);
        assert_eq!(part.spread(5), [10, 12, 14, 16, 18]);
    }

    /// The same facts in one run and in several give a probe the same count and the same
    /// spread of ids.
    #[test]
    fn spread_and_count_follow_the_facts_not_the_runs() {
        let ts: Vec<Triple> = (0..300)
            .map(|i| [1 + i % 3, 10, 1000 - i])
            .chain((0..50).map(|i| [1, 11, i]))
            .collect();
        let whole = tier(&ts);
        let mut split = Tier::new(0);
        let b = Budget::unlimited();
        let mut m = Meter::new(&b, true);
        let mut from = 0;
        for chunk in ts.chunks(37) {
            for &x in chunk {
                split.push(x);
            }
            split.index_new(from, &mut m).unwrap();
            from += chunk.len();
        }
        for (s, p, o) in [
            (Some(1), Some(10), None),
            (Some(2), Some(10), None),
            (None, Some(10), Some(900)),
            (None, Some(10), None),
            (None, Some(11), None),
        ] {
            for (lo, hi) in [(0, 350), (0, 111), (74, 350)] {
                let (a, b) = (whole.cands(s, p, o, lo, hi), split.cands(s, p, o, lo, hi));
                assert_eq!(a.count(), b.count(), "{s:?} {p:?} {o:?} {lo} {hi}");
                assert_eq!(a.spread(7), b.spread(7), "{s:?} {p:?} {o:?} {lo} {hi}");
                assert_eq!(a.spread(64), b.spread(64), "{s:?} {p:?} {o:?} {lo} {hi}");
            }
        }
    }

    #[test]
    fn probes_and_counts() {
        let mut t = tier(&[[1, 10, 2], [1, 10, 3], [2, 11, 3], [1, 12, 4], [5, 10, 2]]);
        assert_eq!(t.triple(3), [1, 12, 4]);
        assert_eq!(ids(t.cands(Some(1), Some(10), None, 0, 5)), [0, 1]);
        assert_eq!(ids(t.cands(Some(1), Some(10), None, 1, 5)), [1]);
        assert_eq!(ids(t.cands(None, Some(10), Some(2), 0, 5)), [0, 4]);
        assert_eq!(ids(t.cands(None, Some(10), Some(2), 0, 1)), [0]);
        assert_eq!(
            ids(t.cands(None, Some(10), Some(3), 0, 1)),
            Vec::<u32>::new()
        );
        assert_eq!(ids(t.cands(None, Some(11), None, 0, 5)), [2]);
        assert_eq!(t.count_p(10, 0, 5), 3);
        assert_eq!(t.count_p(10, 1, 4), 1);
        assert_eq!(t.pstats(10), (2, 2));
        assert_eq!(t.predicate_count(), 3);
        let mut since = Vec::new();
        t.predicates_since(3, |p| since.push(p));
        since.sort();
        assert_eq!(since, [10, 12]);
        // without an order by subject, a variable predicate scans the range
        assert_eq!(t.cands(Some(1), None, None, 0, 5).len(), 5);
        let b = Budget::unlimited();
        t.ensure_order(true, &mut Meter::new(&b, true)).unwrap();
        assert_eq!(ids(t.cands(Some(1), None, None, 0, 5)), [0, 1, 3]);
        assert_eq!(t.distinct_subjects(), Some(3));
        // more facts: a second run per order, and the order by subject follows
        t.push([1, 10, 1]);
        t.push([7, 13, 1]);
        t.index_new(5, &mut Meter::new(&b, true)).unwrap();
        assert_eq!(ids(t.cands(Some(1), Some(10), None, 0, 7)), [0, 1, 5]);
        assert_eq!(ids(t.cands(Some(1), None, None, 0, 7)), [0, 1, 3, 5]);
        assert_eq!(ids(t.cands(None, Some(13), None, 0, 7)), [6]);
        assert_eq!(t.count_p(10, 5, 7), 1);
    }

    #[test]
    fn dead_facts_are_dropped_by_compaction() {
        let mut t = tier(&[[1, 10, 2], [1, 10, 3], [2, 10, 4], [3, 10, 5]]);
        assert!(t.alive(1));
        t.kill(1);
        assert!(!t.alive(1) && t.alive(0));
        assert_eq!(t.dead_rows(), 1);
        assert_eq!(t.rels()[0].dead, 1);
        // a quarter dead: the next merge rebuilds the relation without the dead fact
        t.push([9, 10, 9]);
        let b = Budget::unlimited();
        t.index_new(4, &mut Meter::new(&b, true)).unwrap();
        assert_eq!(t.rels()[0].dead, 0);
        assert_eq!(t.rels()[0].subj.len(), 4);
        assert_eq!(ids(t.cands(Some(1), Some(10), None, 0, 5)), [0]);
        assert_eq!(t.count_p(10, 0, 5), 4);
        assert!(!t.alive(1));
    }

    /// The ghosts a compaction or a whole-tier order keeps for the keys of dead facts are
    /// charged before they are made: the heap at the peak stays within the charge.
    #[test]
    fn ghosts_are_charged() {
        let n = 8192u64;
        // two merges of facts with distinct subjects and objects, all of them then dead
        let mut t = Tier::new(0);
        for i in 0..n / 2 {
            t.push([i, 10, n + i]);
        }
        let b = Budget::unlimited();
        t.index_new(0, &mut Meter::new(&b, true)).unwrap();
        for i in n / 2..n {
            t.push([i, 10, n + i]);
        }
        t.index_new(n as usize / 2, &mut Meter::new(&b, true))
            .unwrap();
        for id in 0..n as u32 {
            t.kill(id);
        }
        // the whole-tier order over dead facts alone
        let b = Budget::unlimited();
        let mut m = Meter::new(&b, true);
        let (r, heap) = crate::alloc_probe::peak_of(|| t.ensure_order(true, &mut m));
        r.unwrap();
        assert!(heap <= b.peak(), "order: heap {heap}, charged {}", b.peak());
        assert_eq!(t.distinct_subjects(), Some(n as usize));
        // a merge whose compaction rebuilds the relation and drops every dead fact
        t.set_compaction_floor(u32::MAX);
        t.push([n, 10, 2 * n]);
        let b = Budget::unlimited();
        let mut m = Meter::new(&b, true);
        let (r, heap) = crate::alloc_probe::peak_of(|| t.index_new(n as usize, &mut m));
        r.unwrap();
        assert!(heap <= b.peak(), "merge: heap {heap}, charged {}", b.peak());
        assert_eq!(t.rels()[0].subj.len(), 1);
        assert_eq!(t.pstats(10), (n as usize + 1, n as usize + 1));
    }

    #[test]
    fn flags_grow_as_charged() {
        let mut t = tier(&[[1, 10, 2]]);
        assert_eq!(t.flag_growth(0), (4 * 8, 0));
        assert_eq!(t.dead_growth(0), (4 * 8, 0));
        t.set_flag(0, true);
        assert!(t.flagged(0));
        assert_eq!(t.flag_growth(0), (0, 0));
        t.set_flag(0, false);
        assert!(!t.flagged(0));
    }

    #[test]
    fn cands_split_and_chunk() {
        let a: Vec<u32> = (0..10).collect();
        let mut c = Cands::range(0, 0);
        c.hi = 100;
        c.push_ids(&a, false);
        c.parts.push(Part::Range(50, 55));
        assert_eq!(c.len(), 15);
        let (h, t) = c.split_at(12);
        assert_eq!(ids(h), (0..10).chain(50..52).collect::<Vec<_>>());
        assert_eq!(ids(t), [52, 53, 54]);
        let chunks = c.chunks(4);
        assert_eq!(chunks.len(), 4);
        let all: Vec<u32> = chunks.iter().flat_map(|c| c.iter()).collect();
        assert_eq!(all, ids(c));
        assert_eq!(chunks[3].len(), 3);
    }
}
