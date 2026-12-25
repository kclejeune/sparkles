//! Paged publication of a circuit's result (spec F13 §3.3).
//!
//! A published [`ViewTable`] is a list of shared [`ViewPage`]s. A pass that changes a
//! few rows makes the next version from the current one by copying only the pages the
//! change touches and sharing the others, so the cost of publishing a small change to a
//! large view is the touched pages and the page list, not every row.
//!
//! An unordered result keeps a [`SlotIndex`] from each published row to its place. A
//! changed weight rewrites the row's page, a new row fills the place of a removed row or
//! goes after the last one, and a removed row that no new row replaces takes the last row
//! in its place. Every page except the last then stays full. The index is built with
//! room for an eighth more rows than it holds, so churn of the same size inserts in place
//! and only clears and refills the same allocation when the room runs out. A view that
//! shrinks to one page drops its index, and one whose index is four times larger than a
//! fresh one would be builds a smaller index.
//!
//! An ordered result has no index, since an entering row moves every row after it. A
//! window reports the positions at which rows left and entered, and these tell which
//! pages recur, so a pass reads the rows of the other pages only. The next table of a
//! query that is evaluated again as a whole, or of a window that reports no moves, is
//! planned by reading the rows in order against the current pages and
//! reusing each page whose rows recur unchanged and in sequence, so a change in the middle
//! of the window copies the pages around it and shares the pages before and after it.
//! A page that matches past the next expected page waits for the next row. When that row
//! starts a page the match would skip, the skipped page is matched instead only once all
//! of its rows recur, and otherwise the rows read since are planned again after the
//! waiting page. A waiting page as long as the skipped page is then reused, while a
//! shorter one, such as a one-row last page, is copied and gives up none of the pages it
//! would skip. A repeated first row then neither gives up the unchanged pages between nor
//! a page that matched in full.
//! Pages of such a table hold up to [`VIEW_PAGE_ROWS`] rows each.
//!
//! Every plan computes the bytes it will allocate before it allocates them, so that the
//! circuit admits the new pages first and a refusal leaves the published version, the
//! index and the result as they were.

use super::ops::window::Moves;
use super::zset::{Changes, ZSet};
use hashbrown::HashTable;
use rustc_hash::{FxBuildHasher, FxHashMap};
use sparkles_budget::sizes::{table_bytes_for, table_capacity};
use sparkles_core::error::Result;
use sparkles_core::id::Id;
use sparkles_core::sparql::viewsvc::{VIEW_PAGE_ROWS, ViewPage, ViewPageBuilder, ViewTable};
use std::hash::BuildHasher;
use std::sync::{Arc, Weak};

fn hash_row(ids: &[Id]) -> u64 {
    FxBuildHasher.hash_one(ids)
}

fn hash_weighted(row: (&[Id], i64)) -> u64 {
    FxBuildHasher.hash_one(row)
}

/// The pages a table of `rows` rows splits into when every page but the last is full.
pub(crate) fn uniform_page_count(rows: usize) -> usize {
    rows.div_ceil(VIEW_PAGE_ROWS)
}

/// The length of page `page` of a table of `rows` rows whose pages are full but the last.
fn uniform_page_len(rows: usize, page: usize) -> usize {
    (rows - page * VIEW_PAGE_ROWS).min(VIEW_PAGE_ROWS)
}

/// The bytes the pages of a fresh table of `rows` rows retain.
pub(crate) fn uniform_pages_bytes(width: usize, rows: usize) -> Result<u64> {
    let pages = uniform_page_count(rows);
    if pages == 0 {
        return Ok(0);
    }
    let full = u64::try_from(pages - 1).map_err(|_| overflow())?;
    full.checked_mul(ViewPage::bytes_for(width, VIEW_PAGE_ROWS))
        .and_then(|b| {
            b.checked_add(ViewPage::bytes_for(
                width,
                uniform_page_len(rows, pages - 1),
            ))
        })
        .ok_or_else(overflow)
}

fn overflow() -> sparkles_core::error::Error {
    super::budget::budget_error(sparkles_budget::ParentRefused::Overflow)
}

/// The page lengths of a run of rows split into `ceil(rows / VIEW_PAGE_ROWS)` pages of
/// nearly equal length, the longer pages first.
#[derive(Clone, Copy)]
struct Run {
    pages: usize,
    base: usize,
    extra: usize,
    next: usize,
}

impl Run {
    fn balanced(rows: usize) -> Run {
        let pages = uniform_page_count(rows);
        Run {
            pages,
            base: rows.checked_div(pages).unwrap_or(0),
            extra: rows.checked_rem(pages).unwrap_or(0),
            next: 0,
        }
    }

    /// One page of `rows` rows.
    fn one(rows: usize) -> Run {
        Run {
            pages: 1,
            base: rows,
            extra: 0,
            next: 0,
        }
    }
}

impl Iterator for Run {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        if self.next == self.pages {
            return None;
        }
        let len = self.base + usize::from(self.next < self.extra);
        self.next += 1;
        Some(len)
    }
}

/// Where each row of an unordered published table stands. The index belongs to one
/// table and is valid only while that table is the circuit's published one.
pub(crate) struct SlotIndex {
    table: Weak<ViewTable>,
    slots: HashTable<u32>,
    /// the entries the allocation holds once cleared, which removed entries can lower
    /// `slots.capacity()` below until it is cleared
    pub(crate) capacity: usize,
    /// a number of this index's allocation, which a refill keeps and a build changes
    #[cfg(test)]
    pub(crate) serial: u64,
    /// times the index was cleared and filled again in its own allocation
    #[cfg(test)]
    pub(crate) refills: usize,
}

/// The rows an index built for `rows` rows has room for: an eighth more, so that a pass
/// that removes and adds as many rows as it inserts in place.
fn index_room(rows: usize) -> usize {
    rows.saturating_add(rows / 8)
}

impl SlotIndex {
    /// The bytes an index of `rows` rows allocates when built for them.
    pub(crate) fn bytes_for(rows: usize) -> u64 {
        if rows == 0 {
            0
        } else {
            table_bytes_for::<u32>(table_capacity(index_room(rows))) as u64
        }
    }

    /// Whether a fresh table of `rows` rows keeps an index. A table of one page is
    /// published again whole at little cost, so it saves the index's memory, and places
    /// must fit in `u32`.
    pub(crate) fn worth(rows: usize) -> bool {
        rows > VIEW_PAGE_ROWS && u32::try_from(rows).is_ok()
    }

    /// An index of every row of `table`, or `None` when its places do not fit in `u32`.
    pub(crate) fn build(table: &Arc<ViewTable>) -> Option<SlotIndex> {
        u32::try_from(table.len()).ok()?;
        let slots = if table.is_empty() {
            HashTable::new()
        } else {
            HashTable::with_capacity(index_room(table.len()))
        };
        let mut index = SlotIndex {
            table: Arc::downgrade(table),
            capacity: slots.capacity(),
            slots,
            #[cfg(test)]
            serial: {
                static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            #[cfg(test)]
            refills: 0,
        };
        index.fill(table);
        Some(index)
    }

    /// Insert every row of `table` into the empty index, which has room for them.
    fn fill(&mut self, table: &Arc<ViewTable>) {
        debug_assert!(self.slots.is_empty() && self.slots.capacity() >= table.len());
        for (slot, (ids, _)) in table.iter().enumerate() {
            self.slots.insert_unique(hash_row(ids), slot as u32, |&s| {
                hash_row(table.row(s as usize).0)
            });
        }
        self.table = Arc::downgrade(table);
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.slots.allocation_size() as u64
    }

    /// Whether the index describes `table`.
    pub(crate) fn describes(&self, table: &Arc<ViewTable>) -> bool {
        std::ptr::eq(self.table.as_ptr(), Arc::as_ptr(table))
    }

    pub(crate) fn find(&self, table: &ViewTable, ids: &[Id]) -> Option<u32> {
        self.slots
            .find(hash_row(ids), |&s| table.row(s as usize).0 == ids)
            .copied()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }
}

/// What a place of the next unordered table holds.
#[derive(Clone, Copy)]
enum Src<'a> {
    /// the row at this place of the current table, with its weight
    Old(u32, i64),
    /// a row the current table lacks
    New(&'a [Id], i64),
}

/// The changes an unordered table takes from one pass, with the pages they copy.
pub(crate) struct SlotPlan<'a> {
    old: Arc<ViewTable>,
    len: usize,
    /// changed places, ascending
    assign: Vec<(u32, Src<'a>)>,
    /// pages of the next table to copy, ascending
    touched: Vec<usize>,
    /// places of rows that leave
    deleted: Vec<u32>,
    /// rows that move, from and to
    moved: Vec<(u32, u32)>,
    /// what becomes of the index
    step: IndexStep,
    /// the bytes a build of the index adds beyond the index it replaces
    index_growth: u64,
}

/// How a plan keeps the index of an unordered table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IndexStep {
    /// insert the new rows, which fit in the room the index has left
    Insert,
    /// clear the index and insert every row again in the same allocation, which removed
    /// rows left too little room in for the new ones
    Refill,
    /// build a new index sized for the next table, which outgrew the index or is much
    /// smaller than it
    Build,
    /// drop the index, since the next table fits in one page
    Drop,
}

/// The scratch bytes a plan for `changes` changes uses at most.
pub(crate) fn slot_plan_scratch(changes: usize) -> u64 {
    let maps = table_bytes_for::<(u32, i64)>(table_capacity(changes));
    let vecs = changes
        * (std::mem::size_of::<(u32, Src<'_>)>()
            + std::mem::size_of::<(&[Id], i64)>()
            + std::mem::size_of::<usize>()
            + 3 * std::mem::size_of::<u32>()
            + std::mem::size_of::<(u32, u32)>())
        + std::mem::size_of::<usize>();
    (maps + vecs) as u64
}

impl<'a> SlotPlan<'a> {
    /// Plan from the committed result and the consolidated delta. The result
    /// is untouched until the entire publication has been admitted.
    pub(crate) fn new(
        old: &Arc<ViewTable>,
        index: &SlotIndex,
        changes: &'a Changes,
        result: &ZSet,
    ) -> Option<SlotPlan<'a>> {
        if ViewTable::needs_starts(old.pages().iter().map(|p| p.len())) || !index.describes(old) {
            return None;
        }
        let n = old.len();
        // Both annotated and plain deltas are consolidated before publication.
        // Each row can therefore name at most one slot or one new assignment.
        let mut deleted = Vec::with_capacity(changes.len());
        let mut updated = FxHashMap::with_capacity_and_hasher(changes.len(), FxBuildHasher);
        let mut fresh_order = Vec::with_capacity(changes.len());
        for (row, delta) in changes {
            let w = result.get(row) + delta;
            match index.find(old, row) {
                Some(slot) if w <= 0 => deleted.push(slot),
                Some(slot) if w != old.row(slot as usize).1 => {
                    updated.insert(slot, w);
                }
                None if w > 0 => fresh_order.push((&row[..], w)),
                _ => {}
            }
        }
        deleted.sort_unstable();
        let len = n - deleted.len() + fresh_order.len();
        u32::try_from(len).ok()?;
        let mut assign: Vec<(u32, Src<'a>)> = Vec::with_capacity(changes.len());
        let mut moved: Vec<(u32, u32)> = Vec::new();
        let fills = deleted.len().min(fresh_order.len());
        for (&slot, &(ids, w)) in deleted.iter().zip(&fresh_order) {
            assign.push((slot, Src::New(ids, w)));
        }
        for (k, &(ids, w)) in fresh_order[fills..].iter().enumerate() {
            assign.push(((n + k) as u32, Src::New(ids, w)));
        }
        let holes = &deleted[fills..];
        if !holes.is_empty() {
            // rows after the new end move into the holes before it
            let low = holes.partition_point(|&h| (h as usize) < len);
            let mut high = holes[low..].iter().peekable();
            let mut tail = Vec::with_capacity(low);
            for t in len..n {
                if high.peek().is_some_and(|&&h| h as usize == t) {
                    high.next();
                } else {
                    tail.push(t as u32);
                }
            }
            debug_assert_eq!(tail.len(), low);
            moved.reserve_exact(low);
            for (&hole, &src) in holes[..low].iter().zip(&tail) {
                let w = updated
                    .get(&src)
                    .copied()
                    .unwrap_or_else(|| old.row(src as usize).1);
                assign.push((hole, Src::Old(src, w)));
                moved.push((src, hole));
            }
        }
        for (&slot, &w) in &updated {
            if (slot as usize) < len {
                assign.push((slot, Src::Old(slot, w)));
            }
        }
        assign.sort_unstable_by_key(|&(slot, _)| slot);
        let mut touched: Vec<usize> = Vec::with_capacity(assign.len() + 1);
        for &(slot, _) in &assign {
            let page = slot as usize / VIEW_PAGE_ROWS;
            if touched.last() != Some(&page) {
                touched.push(page);
            }
        }
        let pages = uniform_page_count(len);
        if pages > 0 {
            let last = pages - 1;
            let old_len = old.pages().get(last).map_or(0, |p| p.len());
            if old_len != uniform_page_len(len, last) && touched.last() != Some(&last) {
                touched.push(last);
            }
        }
        let inserted = fresh_order.len();
        // `capacity` is the entries the index holds plus the room it has left. A removed
        // entry may leave a tombstone that keeps its room, so only that room is counted.
        let room = index.slots.capacity() - index.slots.len();
        let step = if !SlotIndex::worth(len) {
            IndexStep::Drop
        } else if SlotIndex::bytes_for(len).saturating_mul(4) < index.bytes() {
            IndexStep::Build
        } else if inserted <= room {
            IndexStep::Insert
        } else if len <= index.capacity {
            // the headroom sizes only a new allocation, and a cleared one that holds
            // the next table's rows is filled again in place
            IndexStep::Refill
        } else {
            IndexStep::Build
        };
        // a build drops the current index before it allocates the next one, so only
        // the growth beyond the current index is admitted
        let index_growth = if step == IndexStep::Build {
            SlotIndex::bytes_for(len).saturating_sub(index.bytes())
        } else {
            0
        };
        Some(SlotPlan {
            old: old.clone(),
            len,
            assign,
            touched,
            deleted,
            moved,
            step,
            index_growth,
        })
    }

    /// The bytes of the next table that the plan allocates: the table with its page
    /// list, and the pages it copies.
    pub(crate) fn alloc_bytes(&self) -> Result<u64> {
        let width = self.old.width;
        let pages = uniform_page_count(self.len);
        self.touched
            .iter()
            .try_fold(ViewTable::spine_bytes_for(pages, false), |acc, &p| {
                acc.checked_add(ViewPage::bytes_for(width, uniform_page_len(self.len, p)))
                    .ok_or_else(overflow)
            })
    }

    /// The bytes the index adds for the plan. A build drops the current index, whose
    /// bytes are charged, before it allocates the next one, so a smaller index adds none.
    pub(crate) fn index_alloc_bytes(&self) -> u64 {
        self.index_growth
    }

    /// Make the next table, sealing each new page with `seal` and the table with
    /// `share`, and move `index` to it.
    pub(crate) fn apply(
        self,
        index: &mut Option<SlotIndex>,
        mut seal: impl FnMut(ViewPage) -> Arc<ViewPage>,
        share: impl FnOnce(ViewTable) -> Arc<ViewTable>,
    ) -> Arc<ViewTable> {
        let old = &self.old;
        let width = old.width;
        let count = uniform_page_count(self.len);
        let mut pages: Vec<Arc<ViewPage>> = Vec::with_capacity(count);
        let mut touched = self.touched.iter().peekable();
        let mut assign = self.assign.iter().peekable();
        for p in 0..count {
            if touched.next_if_eq(&&p).is_none() {
                pages.push(old.pages()[p].clone());
                continue;
            }
            let rows = uniform_page_len(self.len, p);
            let mut page = ViewPageBuilder::with_capacity(width, rows);
            for slot in p * VIEW_PAGE_ROWS..p * VIEW_PAGE_ROWS + rows {
                match assign.next_if(|&&(s, _)| s as usize == slot) {
                    Some(&(_, Src::Old(src, w))) => page.push(old.row(src as usize).0, w),
                    Some(&(_, Src::New(ids, w))) => page.push(ids, w),
                    None => {
                        let (ids, w) = old.row(slot);
                        page.push(ids, w);
                    }
                }
            }
            pages.push(seal(page.finish()));
        }
        debug_assert!(assign.next().is_none());
        let table = share(ViewTable::from_pages(width, pages));
        let ix = match (self.step, index.as_mut()) {
            (IndexStep::Drop, _) | (_, None) => {
                *index = None;
                return table;
            }
            (IndexStep::Build, _) => {
                *index = None;
                *index = SlotIndex::build(&table);
                return table;
            }
            (IndexStep::Refill, Some(ix)) => {
                // the allocation holds every row of the next table, so no entry moves
                ix.slots.clear();
                ix.fill(&table);
                #[cfg(test)]
                {
                    ix.refills += 1;
                }
                return table;
            }
            (IndexStep::Insert, Some(ix)) => ix,
        };
        for &slot in &self.deleted {
            if let Ok(entry) = ix
                .slots
                .find_entry(hash_row(old.row(slot as usize).0), |&s| s == slot)
            {
                entry.remove();
            }
        }
        for &(src, dst) in &self.moved {
            if let Ok(mut entry) = ix
                .slots
                .find_entry(hash_row(old.row(src as usize).0), |&s| s == src)
            {
                *entry.get_mut() = dst;
            }
        }
        for &(slot, src) in &self.assign {
            if let Src::New(ids, _) = src {
                // the plan found room for every new row, so no entry is hashed again
                ix.slots
                    .insert_unique(hash_row(ids), slot, |&s| hash_row(table.row(s as usize).0));
            }
        }
        ix.table = Arc::downgrade(&table);
        table
    }
}

/// One page of the next ordered table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutPage {
    /// the current table's page, shared
    Reuse(usize),
    /// a new page of this many rows
    Fresh(usize),
}

/// The pages of the next ordered table: which current pages recur, and the runs of rows
/// between them, which split into new pages of nearly equal length.
pub(crate) struct OrderedPlan {
    old: Arc<ViewTable>,
    /// reused pages and runs, where `Fresh(n)` is a run of `n` rows
    segs: Vec<OutPage>,
}

/// No further current page.
const NO_PAGE: usize = usize::MAX;

/// Plans an ordered table while the window's rows pass in order.
pub(crate) struct OrderedPlanner<'t> {
    old: &'t ViewTable,
    /// for each first row's hash, the earliest current page it starts that a later row
    /// may still reuse
    first: FxHashMap<u64, usize>,
    /// for each current page, the next page whose first row has the same hash
    same_first: Vec<usize>,
    segs: Vec<OutPage>,
    /// rows read since the last reused page that go to new pages
    fresh: usize,
    /// a current page whose first rows the latest rows repeat, and how many
    cand: Option<(usize, usize)>,
    /// the first current page a later row may reuse
    next_old: usize,
    /// a matched page past `next_old` whose reuse waits for the next row, which may
    /// start one of the pages it would skip
    pending: Option<usize>,
    /// a waiting page `j`, and a page `i` before it that it would skip whose first `k`
    /// rows the latest rows repeat: `i` replaces `j` only once all its rows recur
    contest: Option<Contest>,
    /// rows to plan again, each the first rows of a current page that lost a contest,
    /// latest on top
    replay: Vec<Replay>,
}

#[derive(Clone, Copy)]
struct Contest {
    waiting: usize,
    earlier: usize,
    matched: usize,
}

/// Rows `next..end` of current page `page`, which go through the planner again.
#[derive(Clone, Copy)]
struct Replay {
    page: usize,
    next: usize,
    end: usize,
}

/// The scratch bytes an ordered plan over a table of `pages` pages uses at most: the
/// first-row map and chain while planning, and the reused pages and runs, of which there
/// are at most one per current page and one between each two of them.
pub(crate) fn ordered_plan_scratch(pages: usize) -> u64 {
    // A lost contest either advances `next_old` or leaves it where the contest began,
    // and then its replayed rows match the earlier page again as a candidate that ends
    // before that page's last row, so they start no contest of their own. At most one
    // replay per page is pending.
    (table_bytes_for::<(u64, usize)>(table_capacity(pages))
        + pages * std::mem::size_of::<usize>()
        + (2 * pages + 1) * std::mem::size_of::<OutPage>()
        + pages * std::mem::size_of::<Replay>()) as u64
}

impl<'t> OrderedPlanner<'t> {
    /// A planner that is told which pages recur and looks for none.
    fn unmatched(old: &'t ViewTable) -> Self {
        OrderedPlanner {
            old,
            first: FxHashMap::default(),
            same_first: Vec::new(),
            segs: Vec::with_capacity(2 * old.pages().len() + 1),
            fresh: 0,
            cand: None,
            next_old: 0,
            pending: None,
            contest: None,
            replay: Vec::new(),
        }
    }

    pub(crate) fn new(old: &'t ViewTable) -> Self {
        let count = old.pages().len();
        let mut first: FxHashMap<u64, usize> =
            FxHashMap::with_capacity_and_hasher(count, FxBuildHasher);
        let mut same_first = vec![NO_PAGE; count];
        for (j, page) in old.pages().iter().enumerate().rev() {
            if let Some(next) = first.insert(hash_weighted(page.row(old.width, 0)), j) {
                same_first[j] = next;
            }
        }
        OrderedPlanner {
            old,
            first,
            same_first,
            segs: Vec::with_capacity(2 * count + 1),
            fresh: 0,
            cand: None,
            next_old: 0,
            pending: None,
            contest: None,
            replay: Vec::new(),
        }
    }

    fn page_len(&self, j: usize) -> usize {
        self.old.pages()[j].len()
    }

    pub(crate) fn push(&mut self, ids: &[Id], w: i64) {
        loop {
            self.drain_replay();
            if self.step(ids, w) {
                return;
            }
        }
    }

    /// Plan the rows of lost contests again, the latest first.
    fn drain_replay(&mut self) {
        let old = self.old;
        while let Some(top) = self.replay.len().checked_sub(1) {
            let Replay { page, next, end } = self.replay[top];
            if next == end {
                self.replay.pop();
                continue;
            }
            self.replay[top].next += 1;
            let (ids, w) = old.pages()[page].row(old.width, next);
            if !self.step(ids, w) {
                // a contest this row ended queued its rows above, which come first
                self.replay[top].next -= 1;
            }
        }
    }

    /// Give the waiting page of a lost contest its place, and queue the rows the
    /// contest read for planning after it. A waiting page shorter than the page it
    /// contested is a weaker match than the full pages it would skip, so its rows are
    /// copied instead and the skipped pages stay available to the rows that follow.
    fn lose_contest(&mut self, c: Contest) {
        if self.page_len(c.waiting) < self.page_len(c.earlier) {
            self.fresh += self.page_len(c.waiting);
        } else {
            self.take_page(c.waiting);
        }
        if c.matched > 0 {
            if self.replay.len() == self.replay.capacity() {
                self.replay.reserve_exact(1);
            }
            self.replay.push(Replay {
                page: c.earlier,
                next: 0,
                end: c.matched,
            });
        }
    }

    /// Plan one row, or return `false` when it ended a contest whose rows go first.
    fn step(&mut self, ids: &[Id], w: i64) -> bool {
        if let Some(c) = self.contest.take() {
            let earlier = &self.old.pages()[c.earlier];
            if earlier.row(self.old.width, c.matched) == (ids, w) {
                if c.matched + 1 == earlier.len() {
                    // the earlier page recurs in full, so the waiting page's rows are
                    // copied
                    self.fresh += self.page_len(c.waiting);
                    self.reuse(c.earlier);
                } else {
                    self.contest = Some(Contest {
                        matched: c.matched + 1,
                        ..c
                    });
                }
                return true;
            }
            self.lose_contest(c);
            return false;
        }
        if let Some(j) = self.pending.take() {
            // A page past `next_old` matched, which would give up the pages between. When
            // the next row starts one of them that is at least as long, the match may be
            // ambiguous, such as a short last page that starts with a value the rows
            // repeat, so the earlier page is matched against the rows that follow and
            // replaces the waiting page only if all its rows recur.
            match self.starting_page(ids, w) {
                Some(i) if i < j && self.page_len(i) >= self.page_len(j) => {
                    self.contest = Some(Contest {
                        waiting: j,
                        earlier: i,
                        matched: 0,
                    });
                    return self.step(ids, w);
                }
                _ => self.take_page(j),
            }
        }
        if let Some((j, k)) = self.cand.take() {
            if self.old.pages()[j].row(self.old.width, k) == (ids, w) {
                if k + 1 == self.page_len(j) {
                    self.reuse(j);
                } else {
                    self.cand = Some((j, k + 1));
                }
                return true;
            }
            self.fresh += k;
        }
        if let Some(j) = self.starting_page(ids, w) {
            self.start(j);
            return true;
        }
        self.fresh += 1;
        true
    }

    /// Begin matching page `j` at its first row, which the latest row repeats.
    fn start(&mut self, j: usize) {
        if self.page_len(j) == 1 {
            self.reuse(j);
        } else {
            self.cand = Some((j, 1));
        }
    }

    /// The earliest current page from `next_old` on that starts with the row.
    fn starting_page(&mut self, ids: &[Id], w: i64) -> Option<usize> {
        let head = self.first.get_mut(&hash_weighted((ids, w)))?;
        // pages before `next_old` are never reused, and `next_old` only grows
        while *head != NO_PAGE && *head < self.next_old {
            *head = self.same_first[*head];
        }
        let mut j = *head;
        while j != NO_PAGE {
            if self.old.pages()[j].row(self.old.width, 0) == (ids, w) {
                return Some(j);
            }
            j = self.same_first[j];
        }
        None
    }

    /// Reuse page `j`, whose rows the latest rows repeat, or wait for the next row first
    /// when the reuse would skip pages.
    fn reuse(&mut self, j: usize) {
        if j > self.next_old {
            self.pending = Some(j);
        } else {
            self.take_page(j);
        }
    }

    fn take_page(&mut self, j: usize) {
        self.next_old = j + 1;
        let len = self.page_len(j);
        if self.fresh > 0 && self.fresh + len <= VIEW_PAGE_ROWS {
            // copy a page rather than leave a short new page beside it
            self.fresh += len;
            return;
        }
        if self.fresh == 0
            && let Some(&OutPage::Reuse(i)) = self.segs.last()
            && self.page_len(i) + len <= VIEW_PAGE_ROWS
        {
            // two short pages that removed rows made neighbours become one new page
            self.segs.pop();
            self.fresh = self.page_len(i) + len;
            return;
        }
        self.flush();
        self.segs.push(OutPage::Reuse(j));
    }

    fn flush(&mut self) {
        if self.fresh == 0 {
            return;
        }
        if let Some(&OutPage::Reuse(i)) = self.segs.last()
            && self.page_len(i) + self.fresh <= VIEW_PAGE_ROWS
        {
            self.segs.pop();
            self.fresh += self.page_len(i);
        }
        match self.segs.last_mut() {
            Some(OutPage::Fresh(m)) => *m += self.fresh,
            _ => self.segs.push(OutPage::Fresh(self.fresh)),
        }
        self.fresh = 0;
    }

    pub(crate) fn finish(mut self, old: &Arc<ViewTable>) -> OrderedPlan {
        // the rows ended before the earlier page of a contest recurred in full
        while let Some(c) = self.contest.take() {
            self.lose_contest(c);
            self.drain_replay();
        }
        if let Some(j) = self.pending.take() {
            self.take_page(j);
        }
        if let Some((_, k)) = self.cand.take() {
            self.fresh += k;
        }
        self.flush();
        OrderedPlan {
            old: old.clone(),
            segs: self.segs,
        }
    }
}

impl OrderedPlan {
    /// The page lengths of each reused page or run.
    fn runs(&self) -> impl Iterator<Item = (OutPage, Run)> + '_ {
        self.segs.iter().map(|&seg| match seg {
            OutPage::Reuse(j) => (seg, Run::one(self.old.pages()[j].len())),
            OutPage::Fresh(n) => (seg, Run::balanced(n)),
        })
    }

    fn page_count(&self) -> usize {
        self.runs().map(|(_, run)| run.pages).sum()
    }

    /// The bytes of the next table that the plan allocates: the table with its page
    /// lists, and the pages it copies.
    pub(crate) fn alloc_bytes(&self) -> Result<u64> {
        let width = self.old.width;
        let starts = ViewTable::needs_starts(self.runs().flat_map(|(_, run)| run));
        self.runs().try_fold(
            ViewTable::spine_bytes_for(self.page_count(), starts),
            |acc, (seg, run)| match seg {
                OutPage::Reuse(_) => Ok(acc),
                OutPage::Fresh(_) => run.into_iter().try_fold(acc, |acc, n| {
                    acc.checked_add(ViewPage::bytes_for(width, n))
                        .ok_or_else(overflow)
                }),
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn page_lens(&self) -> Vec<usize> {
        self.runs().flat_map(|(_, run)| run).collect()
    }

    #[cfg(test)]
    pub(crate) fn run_count(&self) -> usize {
        self.segs.len()
    }

    #[cfg(test)]
    pub(crate) fn runs_bytes(&self) -> u64 {
        (self.segs.capacity() * std::mem::size_of::<OutPage>()) as u64
    }

    /// Make the next table from the window's rows. `rows` visits them from a position on
    /// while its callback returns `true`, and holds the rows the plan was made from.
    pub(crate) fn apply(
        self,
        rows: impl Fn(u64, &mut dyn FnMut(&[Id], i64) -> bool),
        mut seal: impl FnMut(ViewPage) -> Arc<ViewPage>,
    ) -> ViewTable {
        let old = &self.old;
        let width = old.width;
        let mut out: Vec<Arc<ViewPage>> = Vec::with_capacity(self.page_count());
        let mut pos = 0u64;
        for (seg, mut run) in self.runs() {
            if let OutPage::Reuse(j) = seg {
                out.push(old.pages()[j].clone());
                pos += old.pages()[j].copies();
                continue;
            }
            let Some(mut left) = run.next() else {
                continue;
            };
            let mut page = ViewPageBuilder::with_capacity(width, left);
            let mut copies = 0u64;
            let mut done = false;
            rows(pos, &mut |ids, w| {
                page.push(ids, w);
                copies += w.unsigned_abs();
                left -= 1;
                if left > 0 {
                    return true;
                }
                out.push(seal(std::mem::take(&mut page).finish()));
                match run.next() {
                    Some(n) => {
                        page = ViewPageBuilder::with_capacity(width, n);
                        left = n;
                        true
                    }
                    None => {
                        done = true;
                        false
                    }
                }
            });
            assert!(done, "the window holds fewer rows than its plan");
            pos += copies;
        }
        ViewTable::from_pages(width, out)
    }

    /// The plan of the table that follows `old` when `moves` lead from its rows to the
    /// window's, which `rows` visits as in [`apply`](Self::apply). A page recurs when no
    /// copy left it, none entered between its rows and none joined its first or last
    /// row, so only the rows of the other pages are read. `None` when the moves and the
    /// rows do not agree.
    pub(crate) fn from_moves(
        old: &Arc<ViewTable>,
        moves: &Moves,
        rows: impl Fn(u64, &mut dyn FnMut(&[Id], i64) -> bool),
    ) -> Option<OrderedPlan> {
        let width = old.width;
        // the rows at the positions `from..to`, which start and end with whole rows
        let count = |from: u64, to: u64| -> Option<usize> {
            let (mut n, mut at) = (0usize, from);
            if from < to {
                rows(from, &mut |_, w| {
                    n += 1;
                    at += w.unsigned_abs();
                    at < to
                });
            }
            (at == to).then_some(n)
        };
        let mut plan = OrderedPlanner::unmatched(old);
        // the runs that end at or before the latest position asked for, and their copies
        let (mut gone, mut gone_copies) = (0usize, 0u64);
        let mut removed_before = |at: u64| -> u64 {
            while let Some((pos, _, n)) = moves.removed.get(gone)
                && pos + n <= at
            {
                gone += 1;
                gone_copies += n;
            }
            let part = moves.removed.get(gone);
            gone_copies + part.map_or(0, |(pos, ..)| at.saturating_sub(*pos))
        };
        // The copies that stay are numbered in order, and a run of added copies stands
        // before the one whose number is its position less the added copies before it.
        let (mut came, mut came_copies) = (0usize, 0u64);
        let (mut start, mut kept, mut done) = (0u64, 0u64, 0u64);
        for (j, page) in old.pages().iter().enumerate() {
            let end = start + page.copies();
            let kept_end = end.checked_sub(removed_before(end))?;
            let whole = kept_end.checked_sub(kept)? == end - start;
            start = end;
            let first = std::mem::replace(&mut kept, kept_end);
            while let Some((pos, _, n)) = moves.added.get(came)
                && pos.checked_sub(came_copies)? < first
            {
                came += 1;
                came_copies += n;
            }
            if !whole {
                continue;
            }
            let (mut at, mut copies, mut recurs) = (first, came_copies, true);
            let mut beside = None;
            let mut entered = moves.added[came..].iter().peekable();
            while let Some((pos, _, n)) = entered.next() {
                let gap = pos.checked_sub(copies)?;
                if gap > kept_end {
                    break;
                }
                copies += n;
                let next = entered.peek().map(|(pos, ..)| pos.wrapping_sub(copies));
                let (starts, ends) = (beside != Some(gap), next != Some(gap));
                beside = Some(gap);
                // The copies of a row stand together, so of the runs that enter at one
                // place only the first can join the row before them and only the last
                // the row after them.
                let joins = |i: usize| {
                    let mut same = false;
                    rows(*pos, &mut |ids, _| {
                        same = page.row(width, i).0 == ids;
                        false
                    });
                    same
                };
                if gap > first && gap < kept_end
                    || gap == first && ends && joins(0)
                    || gap == kept_end && starts && joins(page.len() - 1)
                {
                    recurs = false;
                    break;
                }
                if gap == first {
                    at += n;
                }
            }
            if recurs {
                let at = at + came_copies;
                plan.fresh += count(done, at)?;
                plan.take_page(j);
                done = at + page.copies();
            }
        }
        let added: u64 = moves.added.iter().map(|(_, _, n)| n).sum();
        plan.fresh += count(done, kept + added)?;
        Some(plan.finish(old))
    }
}

/// Make a fresh table of `rows` rows whose pages are full but the last.
pub(crate) fn fresh_table(
    width: usize,
    rows: usize,
    fill: impl FnOnce(&mut dyn FnMut(&[Id], i64)),
    mut seal: impl FnMut(ViewPage) -> Arc<ViewPage>,
) -> ViewTable {
    let count = uniform_page_count(rows);
    let mut pages: Vec<Arc<ViewPage>> = Vec::with_capacity(count);
    let mut cur: Option<ViewPageBuilder> = None;
    let mut done = 0usize;
    fill(&mut |ids, w| {
        let page = cur.get_or_insert_with(|| {
            ViewPageBuilder::with_capacity(width, uniform_page_len(rows, pages.len()))
        });
        page.push(ids, w);
        done += 1;
        if page.len() == VIEW_PAGE_ROWS || done == rows {
            pages.push(seal(cur.take().expect("a page in progress").finish()));
        }
    });
    debug_assert_eq!(done, rows);
    ViewTable::from_pages(width, pages)
}
