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
//! subject, as sorted runs ([`order::Order`], [`run::Run`]), and its ids in order, whose
//! long intervals are kept as their ends ([`ids::IdList`]). A probe with a bound
//! predicate and subject searches the subject order, one with a bound object the object
//! order, and one with a bound predicate alone reads the ids.
//! Orders over the whole tier by subject and by object serve atoms with a variable
//! predicate and are built on demand.
//!
//! The row costs 24 bytes per fact, of which 4 are padding free for a later column, or 12
//! when the subjects and objects fit 32 bits ([`rows`]). The predicate's ids cost at most 4
//! and next to nothing for the interval a closure derives, and the two orders 10, with
//! their fence keys. A packed fact of a closure thus costs 22 bytes in the tier and any
//! fact at most 38, besides the graph's triple index that finds a fact by its triple.
//! The rows, lists and tables of the previous tier cost about 135 bytes.
//!
//! Deletion marks a fact dead in a bitmap. A dead fact stays in the orders, which skip
//! it, until a compaction drops it; a relation with a quarter of its facts dead is
//! rebuilt. A second bitmap marks the facts that count as explicit.

pub(crate) mod compact;
pub(crate) mod ids;
pub(crate) mod rows;
use rows::Rows;
pub(crate) mod join;
pub(crate) mod order;
pub(crate) mod records;
pub(crate) mod run;

use crate::budget::{BudgetFailure, Held, Meter, table_bytes};
use compact::Batch;
use ids::{CHECK_EVERY, IdList};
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
    /// the ids of a relation in `[lo, hi)`, read from its segments as they are visited, so
    /// that a list of many segments takes no more room here than one. It is empty only
    /// when `lo == hi`.
    List(&'a IdList, u32, u32),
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

    /// Add a relation's ids in the range as one piece, which needs no heap however many
    /// segments they are in.
    #[inline]
    fn push_list(&mut self, ids: &'a IdList) {
        let mut pieces = ids.pieces(self.lo, self.hi);
        if let Some(b) = pieces.next() {
            self.parts.push(if pieces.next().is_none() {
                Part::of(b)
            } else {
                Part::List(ids, self.lo, self.hi)
            });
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
        self.parts.iter().map(Part::len).sum()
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
        let mut out = Vec::with_capacity(len.div_ceil(step));
        // the candidates before the next one to take, counted from the next piece on
        let mut skip = 0;
        let mut take = |b: Batch<'_>| {
            while skip < b.len() {
                out.push(b.get(skip));
                skip += step;
            }
            skip -= b.len();
        };
        for p in &parts {
            match *p {
                Part::Ids(s, _) => take(Batch::Ids(s)),
                Part::Range(a, b) => take(Batch::Range(a, b)),
                Part::List(l, lo, hi) => l.pieces(lo, hi).for_each(&mut take),
            }
        }
        out
    }

    /// The ids, in order.
    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        let (lo, hi) = (self.lo, self.hi);
        self.parts.iter().flat_map(move |p| match *p {
            Part::Ids(s, false) => Iter::Ids(s.iter()),
            Part::Ids(s, true) => Iter::Filtered(s.iter(), lo, hi),
            Part::Range(a, b) => Iter::Range(a..b),
            Part::List(l, lo, hi) => Iter::List(l.pieces(lo, hi), Batch::Range(0, 0)),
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
                Part::List(l, lo, hi) => {
                    for b in l.pieces(lo, hi) {
                        let go = match b {
                            Batch::Range(a, b) => (a..b).all(&mut f),
                            Batch::Ids(s) => s.iter().all(|&id| f(id)),
                        };
                        if !go {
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
                if b.is_empty() {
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
        if !p.is_empty() {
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
            piece: Batch::Range(0, 0),
            from: 0,
        }
    }
}

/// Owning iterative cursor over a [`Cands`] slice set.
pub(crate) struct CandsCursor<'a> {
    cands: Cands<'a>,
    part: usize,
    pos: usize,
    /// what is left of the current piece of a [`Part::List`], and the id after the piece
    piece: Batch<'a>,
    from: u32,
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
                Part::List(l, lo, hi) => {
                    if let Some(id) = self.piece.pop_front() {
                        return Some(id);
                    }
                    if let Some(b) = l.pieces(self.from.max(lo), hi).next() {
                        self.from = b.get(b.len() - 1) + 1;
                        self.piece = b;
                        continue;
                    }
                    self.from = 0;
                }
            }
            self.part += 1;
            self.pos = 0;
        }
        None
    }
}

impl<'a> Part<'a> {
    /// A piece the range does not filter.
    fn of(b: Batch<'a>) -> Part<'a> {
        match b {
            Batch::Range(lo, hi) => Part::Range(lo, hi),
            Batch::Ids(ids) => Part::Ids(ids, false),
        }
    }

    fn len(&self) -> usize {
        match self {
            Part::Ids(s, _) => s.len(),
            Part::Range(a, b) => (b - a) as usize,
            Part::List(l, lo, hi) => l.count(*lo, *hi),
        }
    }

    /// Whether there is no id, without a count of them.
    fn is_empty(&self) -> bool {
        match self {
            Part::Ids(s, _) => s.is_empty(),
            Part::Range(a, b) | Part::List(_, a, b) => a == b,
        }
    }

    fn split_at(self, n: usize) -> (Part<'a>, Part<'a>) {
        match self {
            Part::Ids(s, f) => {
                let (a, b) = s.split_at(n.min(s.len()));
                (Part::Ids(a, f), Part::Ids(b, f))
            }
            Part::Range(a, b) => {
                let mid = a + n.min((b - a) as usize) as u32;
                (Part::Range(a, mid), Part::Range(mid, b))
            }
            Part::List(l, lo, hi) => {
                // the first id of the second part, which is empty without one
                let mid = match n {
                    0 => lo,
                    n => l.nth(lo, hi, n).unwrap_or(hi),
                };
                (Part::List(l, lo, mid), Part::List(l, mid, hi))
            }
        }
    }
}

enum Iter<'a> {
    Ids(std::slice::Iter<'a, u32>),
    Filtered(std::slice::Iter<'a, u32>, u32, u32),
    Range(std::ops::Range<u32>),
    /// the pieces left and what is left of the current one
    List(ids::Pieces<'a>, Batch<'a>),
}

impl Iterator for Iter<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        match self {
            Iter::Ids(it) => it.next().copied(),
            Iter::Filtered(it, lo, hi) => it.find(|&&id| id >= *lo && id < *hi).copied(),
            Iter::Range(r) => r.next(),
            Iter::List(pieces, b) => loop {
                if let Some(id) = b.pop_front() {
                    return Some(id);
                }
                *b = pieces.next()?;
            },
        }
    }
}

/// Why new facts were not indexed.
#[derive(Debug)]
pub(crate) enum IndexError {
    Budget(BudgetFailure),
    /// the run was cancelled or passed its deadline
    Stopped,
}

/// [`IndexError::Stopped`] in an [`anyhow::Error`].
#[derive(Debug, thiserror::Error)]
#[error("reasoning cancelled")]
pub(crate) struct IndexStopped;

impl IndexError {
    /// The error of an indexing that nothing stops.
    pub fn unstopped(self) -> BudgetFailure {
        match self {
            IndexError::Budget(e) => e,
            IndexError::Stopped => unreachable!("nothing stops this indexing"),
        }
    }
}

impl From<BudgetFailure> for IndexError {
    fn from(e: BudgetFailure) -> Self {
        IndexError::Budget(e)
    }
}

impl From<IndexError> for anyhow::Error {
    fn from(e: IndexError) -> Self {
        match e {
            IndexError::Budget(e) => e.into(),
            IndexError::Stopped => IndexStopped.into(),
        }
    }
}

/// The facts of one predicate: its two orders and its dead facts.
pub(crate) struct Rel {
    pub p: u64,
    /// the ids, ascending, as the row list of a predicate was before the tier: a probe
    /// with the predicate alone reads them, and a count over an id range is a binary
    /// search in them
    pub ids: IdList,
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
    /// [`dropped_hi`](Self::dropped_hi) and the count in [`dropped`](Self::dropped). The
    /// ids left are `kept`, and the list gets room for `room` more when it is rebuilt
    /// ([`IdList::retain`]), whose bytes the caller charges first. An error of `check`
    /// drops nothing.
    fn retain_alive<E>(
        &mut self,
        kept: usize,
        room: usize,
        keep: impl Fn(u32) -> bool,
        check: impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        let mut hi = self.dropped_hi;
        let mut dropped = self.dropped;
        let note = |id: u32| {
            hi = hi.max(id + 1);
            dropped += 1;
        };
        self.ids.retain(kept, room, keep, note, check)?;
        self.dropped_hi = hi;
        self.dropped = dropped;
        Ok(())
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

    /// Refuse `n` more facts when their ids, or the end of their range, would pass
    /// `u32::MAX`.
    #[inline]
    pub fn admit_ids(&self, n: usize) -> Result<(), BudgetFailure> {
        let first = self.len();
        if n <= (u32::MAX - first) as usize {
            return Ok(());
        }
        Err(BudgetFailure::capacity(format!(
            "derived tier row id space exhausted: {first} + {n} exceeds u32::MAX"
        )))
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
                    ids: IdList::default(),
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
            if r.ids.last().is_some_and(|id| id >= lo) {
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
                n += r.ids.count(lo, hi);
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
        self.rel(p).map_or(0, |r| r.ids.count(lo, hi))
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
                    c.push_list(&r.ids);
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
                    c.push_list(&r.ids);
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
            .map(|r| r.ids.heap_bytes() + r.subj.heap_bytes() + r.obj.heap_bytes())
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
        // the sort's buffers and the run of the live ids, then the run's list; the dead
        // facts are sorted too, so that their keys count as the merges would have counted
        // them
        let narrow = rows.packed();
        let scratch = compact::sort_bytes(n, narrow);
        m.add(scratch + Run::bytes_for(live))?;
        let ids = Batch::Range(off, off + n as u32);
        let (run, keys, ghosts) = if subjects {
            let key_s = |id: u32| rows.get((id - off) as usize).s;
            compact::sorted_live(ids, &key_s, narrow, &keep, m)?
        } else {
            let key_o = |id: u32| rows.get((id - off) as usize).o;
            compact::sorted_live(ids, &key_o, narrow, &keep, m)?
        };
        m.sub(scratch);
        let order = Order::built(run, keys, ghosts, m)?;
        if subjects {
            self.by_s = Some(order);
        } else {
            self.by_o = Some(order);
        }
        Ok(())
    }

    /// [`index_new_controlled`](Self::index_new_controlled), which nothing stops.
    #[cfg(test)]
    pub fn index_new(&mut self, start: usize, m: &mut Meter<'_>) -> Result<(), BudgetFailure> {
        self.index_new_controlled(start, m, &|| false)
            .map_err(IndexError::unstopped)
    }

    /// Index the facts from row index `start` on: compact the runs each of their
    /// relations has below the floor, then append the new facts as one run per order,
    /// sorted. Growth is charged to `m` (and its strictness) before it is allocated. The
    /// scans of ids and rows ask `stopped` every [`CHECK_EVERY`] of them, and the tasks
    /// before each relation and order; the tier is unusable after an error.
    pub fn index_new_controlled(
        &mut self,
        start: usize,
        m: &mut Meter<'_>,
        stopped: &(dyn Fn() -> bool + Sync),
    ) -> Result<(), IndexError> {
        let check = || {
            if stopped() {
                Err(IndexError::Stopped)
            } else {
                Ok(())
            }
        };
        let n = self.rows.len() - start;
        if n == 0 {
            return Ok(());
        }
        let off = self.offset;
        let floor = self.floor;
        let first = off + start as u32;
        let whole = Batch::Range(first, first + n as u32);
        let nrels = self.rels.len();
        // a batch of one relation, such as a closure, is an interval of ids and needs no
        // grouping
        let only = self.rows.get(start).ri;
        let mut one = true;
        if nrels > 1 {
            for i in 0..n {
                if i.is_multiple_of(CHECK_EVERY) {
                    check()?;
                }
                if self.rows.get(start + i).ri != only {
                    one = false;
                    break;
                }
            }
        }
        // the grouped ids, the two counting arrays and the tasks' results
        let mut scratch = nrels * size_of::<Result<(usize, usize), IndexError>>();
        if !one {
            scratch += n * size_of::<u32>() + 2 * (nrels + 1) * size_of::<usize>();
        }
        m.add(scratch)?;
        // the new ids grouped by relation: a counting sort
        let mut counts = Vec::new();
        let grouped = if one {
            Vec::new()
        } else {
            counts = vec![0usize; nrels + 1];
            for i in 0..n {
                if i.is_multiple_of(CHECK_EVERY) {
                    check()?;
                }
                let r = self.rows.get(start + i);
                counts[r.ri as usize + 1] += 1;
            }
            for i in 0..nrels {
                counts[i + 1] += counts[i];
            }
            let mut at = counts.clone();
            let mut grouped = vec![0u32; n];
            for j in 0..n {
                if j.is_multiple_of(CHECK_EVERY) {
                    check()?;
                }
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
        let narrow = rows.packed();
        let (budget, strict) = (m.budget(), m.strict());
        let (grouped_ref, counts_ref) = (&grouped, &counts);
        let new_of = |ri: usize| {
            if !one {
                Batch::Ids(&grouped_ref[counts_ref[ri]..counts_ref[ri + 1]])
            } else if ri == only as usize {
                whole
            } else {
                Batch::Ids(&[])
            }
        };
        let t0 = std::time::Instant::now();
        // the bytes the task charged and the entries its compactions rewrote
        let task = |(ri, rel): (usize, &mut Rel)| -> Result<(usize, usize), IndexError> {
            check()?;
            let mut meter = Meter::new(budget, strict);
            let new = new_of(ri);
            let mut rewrote = 0;
            if floor > 0 {
                // a relation with a quarter of its facts dead is rebuilt without them
                let all = rel.dead > 0 && rel.dead as usize * 4 >= rel.subj.len();
                if all {
                    let (mut kept, old) = (0, rel.ids.heap_bytes());
                    if !rel.ids.is_flat() {
                        for (i, id) in rel.ids.iter().enumerate() {
                            if i.is_multiple_of(CHECK_EVERY) {
                                check()?;
                            }
                            kept += usize::from(keep(id));
                        }
                    }
                    let grow = rel.ids.retain_bytes(kept, 0);
                    meter.add(grow)?;
                    rel.retain_alive(kept, 0, keep, check)?;
                    if grow > 0 {
                        meter.sub(old);
                    }
                }
                let (d, w) =
                    compaction(&mut rel.subj, floor, all, &key_s, narrow, &keep, &mut meter)?;
                rewrote += w;
                rewrote +=
                    compaction(&mut rel.obj, floor, all, &key_o, narrow, &keep, &mut meter)?.1;
                rel.dead -= d as u32;
            }
            if !new.is_empty() {
                // the ids, which ascend already
                let (grow, old) = rel.ids.growth(new);
                meter.add(grow)?;
                rel.ids.append(new);
                meter.sub(old);
                let scratch = compact::sort_bytes(new.len(), narrow);
                meter.add(scratch + 2 * Run::bytes_for(new.len()))?;
                // the keys no fact of the relation has had are new
                let (run, fresh) = compact::sorted(new, &key_s, narrow, rel.subj.is_new(), &|k| {
                    !rel.subj.holds(k, &key_s)
                });
                rel.subj.push_charged(run, fresh, &mut meter)?;
                let (run, fresh) = compact::sorted(new, &key_o, narrow, rel.obj.is_new(), &|k| {
                    !rel.obj.holds(k, &key_o)
                });
                rel.obj.push_charged(run, fresh, &mut meter)?;
                meter.sub(scratch);
            }
            Ok((meter.into_bytes(), rewrote))
        };
        let done: Vec<Result<(usize, usize), IndexError>> = if n < PAR_MIN {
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
        // the orders over the whole tier take the new facts as one run each
        drop((grouped, counts));
        m.sub(scratch);
        for (order, subjects) in [(by_s, true), (by_o, false)] {
            let Some(order) = order else { continue };
            check()?;
            if floor > 0 {
                let all = order.dead > 0 && order.dead as usize * 4 >= order.len();
                let (d, w) = if subjects {
                    compaction(order, floor, all, &key_s, narrow, &keep, m)?
                } else {
                    compaction(order, floor, all, &key_o, narrow, &keep, m)?
                };
                rewrote += w;
                order.dead -= d as u32;
            }
            let scratch = compact::sort_bytes(n, narrow);
            m.add(scratch + Run::bytes_for(n))?;
            let (run, fresh) = if subjects {
                compact::sorted(whole, &key_s, narrow, order.is_new(), &|k| {
                    !order.holds(k, &key_s)
                })
            } else {
                compact::sorted(whole, &key_o, narrow, order.is_new(), &|k| {
                    !order.holds(k, &key_o)
                })
            };
            order.push_charged(run, fresh, m)?;
            m.sub(scratch);
        }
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
        self.admit_ids(triples.len())
            .map_err(|e| e.with_context(ctx.into()))?;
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
                ids_kept: None,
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
        let ids_kept = match existing_rel {
            Some(r) if ids_retain_alive => {
                let mut alive = 0usize;
                for (i, id) in r.ids.iter().enumerate() {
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
                Some(alive)
            }
            _ => None,
        };
        let new_ids = Batch::Range(first, first + n as u32);
        let ids_bytes = match existing_rel {
            Some(r) => r.ids.admit(ids_kept, new_ids),
            None => IdList::default().admit(None, new_ids),
        };
        commit_held
            .try_grow(ids_bytes)
            .map_err(|e| e.with_context(ctx.into()))?;
        // the keys of the facts the tier holds come from its rows as they are now, and the
        // batch's from the rows it is about to enter
        let narrow = Widths {
            existing: self.rows.packed(),
            new: fits,
        };

        let existing_key_s = |id: u32| self.rows.get((id - off) as usize).s;
        let existing_key_o = |id: u32| self.rows.get((id - off) as usize).o;
        let new_key_s = |id: u32| triples[(id - first) as usize][0];
        let new_key_o = |id: u32| triples[(id - first) as usize][2];

        let rel_subj = Some(prepare_order_update(
            existing_rel.map(|r| &r.subj),
            new_ids,
            floor,
            narrow,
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
            new_ids,
            floor,
            narrow,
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
                    new_ids,
                    floor,
                    narrow,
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
                    new_ids,
                    floor,
                    narrow,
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

        Ok(PreparedTierBatch {
            max_kill,
            max_flag,
            pred,
            row_plan,
            ids_kept,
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
        if let Some(kept) = batch.ids_kept {
            let Ok(()) = rel.retain_alive(
                kept,
                IdList::room(triples.len()),
                |id| alive_in(dead, (id - off) as usize),
                || Ok::<(), std::convert::Infallible>(()),
            );
        }
        rel.ids
            .append(Batch::Range(first, first + triples.len() as u32));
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
    /// the ids a retain of the live ones keeps, when one is due
    ids_kept: Option<usize>,
    rel_subj: Option<PreparedOrderUpdate>,
    rel_obj: Option<PreparedOrderUpdate>,
    by_s: Option<PreparedOrderUpdate>,
    by_o: Option<PreparedOrderUpdate>,
}

/// Whether the keys of a prepared batch fit entries of 8 bytes ([`compact`]): those of the
/// facts the tier holds and those of the batch, which can turn packed rows wide.
#[derive(Clone, Copy)]
struct Widths {
    existing: bool,
    new: bool,
}

#[allow(clippy::too_many_arguments)]
fn prepare_order_update(
    existing: Option<&Order>,
    new_ids: Batch<'_>,
    floor: u32,
    narrow: Widths,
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
        let scratch = compact::merge_bytes(total, narrow.existing);
        scratch_held
            .try_grow(scratch)
            .map_err(|e| e.with_context(stage_ctx()))?;
        let run_max_bytes = Run::bytes_for(total);
        commit_held
            .try_grow(run_max_bytes)
            .map_err(|e| e.with_context(stage_ctx()))?;
        let run = compact::merged_controlled(runs, existing_key, narrow.existing, keep, check)?;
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
    let sort_scratch = compact::sort_bytes(n, narrow.new);
    scratch_held
        .try_grow(sort_scratch)
        .map_err(|e| e.with_context(stage_ctx()))?;
    commit_held
        .try_grow(Run::bytes_for(n))
        .map_err(|e| e.with_context(stage_ctx()))?;
    let (run, fresh) = match (existing, &compact) {
        (None, _) => {
            compact::sorted_controlled(new_ids, new_key, narrow.new, true, &|_| true, check)?
        }
        (Some(order), None) => compact::sorted_controlled(
            new_ids,
            new_key,
            narrow.new,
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
                narrow.new,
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
/// below it, without dead facts, keeping the keys left without a fact as ghosts. With
/// `narrow`, the rows are packed. Returns
/// the dead facts dropped and the entries read.
fn compaction(
    order: &mut Order,
    floor: u32,
    all: bool,
    key: &(impl Fn(u32) -> u64 + Sync),
    narrow: bool,
    keep: &(impl Fn(u32) -> bool + Sync),
    m: &mut Meter<'_>,
) -> Result<(usize, usize), BudgetFailure> {
    let Some(which) = order.compaction(floor, all) else {
        return Ok((0, 0));
    };
    let runs = &order.runs()[which.clone()];
    let total: usize = runs.iter().map(Run::len).sum();
    let old: usize = runs.iter().map(Run::heap_bytes).sum();
    let scratch = compact::merge_bytes(total, narrow);
    m.add(scratch + Run::bytes_for(total))?;
    let run = compact::merged(runs, key, narrow, keep);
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

    /// The facts pushed and indexed in batches of these lengths, in packed rows or wide
    /// ones, with the largest budget peak of indexing a batch beyond what the tier held,
    /// on one thread so that the probe of the heap sees every allocation.
    fn indexed(ts: &[Triple], batches: &[usize], packed: bool) -> (Tier, usize) {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        pool.install(|| {
            let mut t = Tier::new(1);
            if packed {
                let plan = t.plan_rows(ts.len().max(PAR_MIN), || ts.iter().all(rows::fits));
                t.apply_rows(plan.unwrap());
                assert_eq!(t.row_width(), rows::COMPACT_ROW);
            }
            t.set_compaction_floor(u32::MAX);
            let (mut start, mut most) = (0, 0);
            for &n in batches {
                for &x in &ts[start..start + n] {
                    t.push(x);
                }
                let b = Budget::unlimited();
                let mut m = Meter::new(&b, true);
                let (r, heap) = crate::alloc_probe::peak_of(|| t.index_new(start, &mut m));
                r.unwrap();
                // the pool may allocate a little for its jobs
                assert!(heap <= b.peak() + 4096, "heap {heap}, charged {}", b.peak());
                most = most.max(b.peak());
                start += n;
            }
            assert_eq!(start, ts.len());
            (t, most)
        })
    }

    /// Every kind of probe over a few ranges of ids, and the planner's counts.
    fn assert_same_probes(a: &Tier, b: &Tier, ts: &[Triple]) {
        assert!(a.facts().eq(b.facts()));
        let end = a.len();
        for &[s, p, o] in ts.iter().step_by(ts.len() / 40 + 1) {
            assert_eq!(a.pstats(p), b.pstats(p));
            for (lo, hi) in [(0, end), (end / 3, end), (end / 3, end / 2), (7, 8)] {
                assert_eq!(a.count_p(p, lo, hi), b.count_p(p, lo, hi));
                for (s, p, o) in [
                    (Some(s), Some(p), None),
                    (None, Some(p), Some(o)),
                    (None, Some(p), None),
                    (Some(s), None, None),
                    (None, None, Some(o)),
                ] {
                    let (x, y) = (a.cands(s, p, o, lo, hi), b.cands(s, p, o, lo, hi));
                    assert_eq!(x.count(), y.count());
                    assert_eq!(x.spread(9), y.spread(9));
                    let want = ids(y);
                    assert_eq!(ids(x), want);
                    let budget = Budget::unlimited();
                    let mut held = Held::new(&budget);
                    let (c, spilled) = a.try_cands_charged(s, p, o, lo, hi, &mut held).unwrap();
                    assert_eq!(held.bytes(), spilled);
                    assert_eq!(ids(c), want);
                }
            }
        }
    }

    /// The pairs of one closure in packed rows: sorting them charges and allocates half
    /// the entries of wide rows, their ids cost a segment, and every probe reads the same
    /// ids as over wide rows.
    #[test]
    fn a_packed_closure_sorts_in_half_the_scratch() {
        for n in [40_000usize, 70_000] {
            // the objects of a subject descend, so that neither order comes sorted
            let ts: Vec<Triple> = (0..n as u64)
                .map(|i| [(i * 7919) % 211, 10, (3 << 60) | (1_000_000 - i)])
                .collect();
            let (packed, narrow_peak) = indexed(&ts, &[n], true);
            let (wide, wide_peak) = indexed(&ts, &[n], false);
            assert_same_probes(&packed, &wide, &ts);
            // one thread sorts 70,000 entries by digits, through a second buffer
            let entries = n * if n >= 1 << 16 { 2 } else { 1 };
            // each of the two meters may take a step beyond what it needs
            let slack = 64 << 10;
            assert!(
                narrow_peak + 8 * entries <= wide_peak + slack,
                "{narrow_peak} against {wide_peak}"
            );
            // the runs, the entries and small change: no list of the ids
            let bound = 8 * entries + 2 * Run::bytes_for(n) + slack;
            assert!(narrow_peak <= bound, "{narrow_peak} over {bound}");
            assert!(packed.rels()[0].ids.heap_bytes() <= 64);
            // besides the rows, two runs and no more than small change are kept
            let kept = packed.heap_bytes() - packed.capacity() * packed.row_width();
            assert!(
                kept <= 2 * Run::bytes_for(n) + 4096,
                "{kept} bytes are kept"
            );
        }
    }

    /// Batches of one relation and of several, long and short, with facts that die between
    /// them and the compactions that drop those, read alike in packed and wide rows and as
    /// a scan of the facts does.
    #[test]
    fn mixed_batches_read_alike_in_both_widths() {
        let mut ts: Vec<Triple> = Vec::new();
        let mut batches = Vec::new();
        let mut batch = |n: u64, p: &dyn Fn(u64) -> u64| {
            let from = ts.len() as u64;
            ts.extend((from..from + n).map(|i| [i * 31 % 97, p(i), (5 << 60) | (i * 17 % 4001)]));
            batches.push(n as usize);
        };
        batch(9000, &|_| 10);
        batch(3000, &|i| 10 + i % 3);
        batch(2000, &|_| 11);
        batch(5, &|_| 10);
        batch(6000, &|_| 10);
        let (packed, _) = indexed(&ts, &batches, true);
        let (wide, _) = indexed(&ts, &batches, false);
        assert_same_probes(&packed, &wide, &ts);
        for mut t in [packed, wide] {
            // a third of predicate 10 dies, and the next batch rebuilds its relation
            let dies = |t: &Tier, id: u32| t.triple(id)[1] == 10 && id.is_multiple_of(3);
            let end = t.len();
            for id in t.offset()..end {
                if dies(&t, id) {
                    t.kill(id);
                }
            }
            t.push([1, 10, 2]);
            let b = Budget::unlimited();
            let mut m = Meter::new(&b, true);
            t.index_new(ts.len(), &mut m).unwrap();
            assert_eq!(t.rels()[0].dead, 0);
            for p in 10..13 {
                for (lo, hi) in [(0, end + 1), (4000, 13_000)] {
                    let want: Vec<u32> = (lo.max(t.offset())..hi)
                        .filter(|&id| t.triple(id)[1] == p && t.alive(id))
                        .collect();
                    assert_eq!(t.count_p(p, lo, hi), want.len());
                    assert_eq!(ids(t.cands(None, Some(p), None, lo, hi)), want);
                }
            }
            // the rows of the dropped facts still count
            let all = t.count_rows_where(0, end + 1, |p| p == 10);
            let rows = t.facts().filter(|x| x[1] == 10).count();
            assert_eq!(all, rows);
        }
    }

    /// A batch of many relations charges its counts until they are freed, through the
    /// orders over the whole tier, where the peak is.
    #[test]
    fn the_counts_of_many_relations_stay_charged() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        pool.install(|| {
            let mut t = Tier::new(1);
            let b = Budget::unlimited();
            let mut m = Meter::new(&b, true);
            t.ensure_order(true, &mut m).unwrap();
            t.ensure_order(false, &mut m).unwrap();
            // the counts take 64 kB, more than the steps the meters take beyond their needs
            for i in 0..64_000u64 {
                t.push([(i * 7919) % 10_007, 10 + i % 8000, i]);
            }
            let b = Budget::unlimited();
            let mut m = Meter::new(&b, true);
            let (r, heap) = crate::alloc_probe::peak_of(|| t.index_new(0, &mut m));
            r.unwrap();
            assert!(heap <= b.peak() + 4096, "heap {heap}, charged {}", b.peak());
        });
    }

    /// The ids of a relation in many separate intervals take no heap to read, so a budget
    /// without room for one more byte admits them, and every way to read them agrees.
    #[test]
    fn separated_intervals_are_read_without_allocating() {
        let mut t = Tier::new(1);
        let b = Budget::unlimited();
        let mut m = Meter::new(&b, true);
        let mut want = Vec::new();
        for round in 0..9u64 {
            let start = t.count();
            // every third batch is short, so lists stand between the intervals
            let n = if round % 3 == 2 { 7 } else { 1500 };
            for i in 0..n {
                want.push(t.len());
                t.push([i, 10, round]);
            }
            t.index_new(start, &mut m).unwrap();
            let start = t.count();
            t.push([round, 11, round]);
            t.index_new(start, &mut m).unwrap();
        }
        let end = t.len();
        assert_eq!(t.rel(10).unwrap().ids.pieces(0, end).count(), 9);
        let full = Budget::new(Some(0));
        for (lo, hi) in [(0, end), (2, end - 3), (1600, 4600), (1500, 1503), (5, 5)] {
            let mut held = Held::new(&full);
            let ((c, d), heap) = crate::alloc_probe::peak_of(|| {
                let c = t.cands(None, Some(10), None, lo, hi);
                let d = t.try_cands_charged(None, Some(10), None, lo, hi, &mut held);
                (c, d.unwrap())
            });
            assert_eq!((heap, d.1, held.bytes()), (0, 0, 0));
            let want: Vec<u32> = want
                .iter()
                .copied()
                .filter(|&id| id >= lo && id < hi)
                .collect();
            assert_eq!((c.len(), c.count()), (want.len(), want.len()));
            assert_eq!(c.is_empty(), want.is_empty());
            assert_eq!(ids(c.clone()), want);
            let mut seen = Vec::new();
            assert!(c.try_each(|id| {
                seen.push(id);
                true
            }));
            assert_eq!(seen, want);
            if want.len() > 20 {
                let mut left = 20;
                assert!(!c.try_each(|_| {
                    left -= 1;
                    left > 0
                }));
                assert_eq!(left, 0);
            }
            let mut cursor = d.0.into_cursor();
            assert_eq!(cursor.spilled_bytes(), 0);
            assert!(std::iter::from_fn(|| cursor.next()).eq(want.iter().copied()));
            for n in [1, 9, 1000] {
                let step = want.len().div_ceil(n).max(1);
                let spread: Vec<u32> = want.iter().copied().step_by(step).collect();
                assert_eq!(c.spread(n), spread);
            }
            for n in [0, 1, 1499, 1500, 1501, 1507, want.len(), want.len() + 1] {
                let (a, b) = c.split_at(n);
                let (x, y) = want.split_at(n.min(want.len()));
                assert_eq!((a.is_empty(), b.is_empty()), (x.is_empty(), y.is_empty()));
                assert_eq!(ids(a), x);
                assert_eq!(ids(b), y);
            }
            for n in [64, 1500, 1501, 100_000] {
                let chunks = c.chunks(n);
                assert_eq!(chunks.len(), want.len().div_ceil(n));
                assert!(
                    chunks
                        .iter()
                        .zip(want.chunks(n))
                        .all(|(a, b)| a.iter().eq(b.iter().copied()))
                );
            }
        }
    }

    /// The scan that finds a batch of one relation and those of a rebuild stop with their
    /// run, at whichever check it stops.
    #[test]
    fn indexing_stops_at_its_checks() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // two intervals of predicate 10, a third of them dead, then a batch of it
        let build = || {
            let mut t = Tier::new(1);
            let b = Budget::unlimited();
            let mut m = Meter::new(&b, true);
            for p in [10, 11, 10] {
                let start = t.count();
                for i in 0..3000 {
                    t.push([i, p, start as u64]);
                }
                t.index_new(start, &mut m).unwrap();
            }
            for id in (1..t.len()).filter(|id| id.is_multiple_of(3)) {
                t.kill(id);
            }
            for i in 0..3000 {
                t.push([i, 10, 77]);
            }
            t
        };
        let run = |stop_at: usize| {
            let mut t = build();
            let b = Budget::unlimited();
            let mut m = Meter::new(&b, true);
            let asked = AtomicUsize::new(0);
            let r = t.index_new_controlled(9000, &mut m, &|| {
                asked.fetch_add(1, Ordering::Relaxed) >= stop_at
            });
            (r, asked.into_inner(), t)
        };
        let (r, checks, t) = run(usize::MAX);
        r.unwrap();
        // three of the detection, one per relation, and those of the two scans of the ids
        assert!(checks >= 3 + 2 + 2 * 5, "{checks} checks");
        assert_eq!(t.rel(10).unwrap().ids.len(), 4000 + 3000);
        for stop_at in 0..checks {
            let (r, asked, t) = run(stop_at);
            assert!(matches!(r, Err(IndexError::Stopped)), "check {stop_at}");
            assert!(asked > stop_at);
            if stop_at < 3 {
                assert_eq!(asked, stop_at + 1);
                assert_eq!(t.rel(10).unwrap().ids.len(), 6000);
            }
        }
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
