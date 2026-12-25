//! A history query read a page of whole commits at a time (item 829), for the cursor's
//! history reader. Each page scans what is left of the query's range of commits and
//! stops at the first commit boundary after a budget of changes, so a commit is never
//! split across pages and a commit larger than the budget is held whole, as an eager
//! read holds it. Every allocation a page makes is admitted before it is made: the
//! frame and the decoded form of each record read, the vector of the page's changes,
//! each change's quad, the access memo, and for a read-only log read newest first the
//! offsets of one segment's records.
//!
//! The reader pins the log at the first commit of its range ([`LogPin`]), so retention
//! keeps the commits it has still to read and the log cannot be turned off under it. A
//! read-only log has neither retention nor a switch and is not pinned; its pages resume
//! from the position where the previous page stopped.
use super::readonly::RoCursor;
use super::*;
use crate::store::diff::{key_quad, visible_key};
use crate::store::history_query::{HistoryChange, HistoryQuery};
use std::cell::Cell;

/// The quad is stored inline in the page. Retain its strings and boxes
/// after decoding, releasing the temporary key conversion allowance.
fn quad_payload(quad: &oxrdf::Quad) -> u64 {
    let subject = match &quad.subject {
        oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
        oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
    };
    let graph = match &quad.graph_name {
        oxrdf::GraphName::NamedNode(n) => n.as_str().len(),
        oxrdf::GraphName::BlankNode(b) => b.as_str().len(),
        oxrdf::GraphName::DefaultGraph => 0,
    };
    (subject
        + quad.predicate.as_str().len()
        + graph
        + crate::access::preparation::term_heap_bytes(&quad.object)) as u64
}

/// A history reader's hold on the commits from `at` on (see [`ChangeLog`]'s `pins`).
pub(crate) struct LogPin {
    log: Arc<ChangeLog>,
    at: u64,
}

impl Drop for LogPin {
    fn drop(&mut self) {
        let mut pins = self.log.pins.lock();
        if let Some(n) = pins.get_mut(&self.at) {
            *n -= 1;
            if *n == 0 {
                pins.remove(&self.at);
            }
        }
    }
}

impl ChangeLog {
    fn require_on(&self) -> Result<()> {
        if !self.is_enabled() {
            return Err(Error::HistoryUnsupported(
                "the change log of this dataset is off; history queries need it".into(),
            ));
        }
        Ok(())
    }

    /// Pin the commits from `at` on. `None` for a read-only log, which needs no pin.
    /// The caller checks that the log is on once the pin is held.
    fn pin(self: &Arc<Self>, at: u64) -> Option<LogPin> {
        if self.readonly.is_some() {
            return None;
        }
        *self.pins.lock().entry(at).or_insert(0) += 1;
        Some(LogPin {
            log: self.clone(),
            at,
        })
    }

    /// Start reading `q` in pages over the commits up to `upto`. The checks, the flush
    /// and the resolution of the range are those of [`ChangeLog::query`], made once.
    #[cfg(test)]
    pub(crate) fn pages(self: &Arc<Self>, q: HistoryQuery, upto: u64) -> Result<HistoryPages> {
        self.pages_hooked(q, upto, &mut || Ok(()), &mut || Ok(()))
    }

    /// Start the lazy cursor's history read with its full execution controls.
    pub(crate) fn pages_checked(
        self: &Arc<Self>,
        q: HistoryQuery,
        upto: u64,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<HistoryPages> {
        self.open_pages(q, upto, Some(check), &mut || Ok(()), &mut || Ok(()))
    }

    /// [`ChangeLog::pages`], calling `after_prepare` once the flush is done and before
    /// the range is pinned, and `after_range` once the range is resolved and before it
    /// is pinned, which tests use to run retention or a change of settings there.
    #[cfg(test)]
    fn pages_hooked(
        self: &Arc<Self>,
        q: HistoryQuery,
        upto: u64,
        after_prepare: &mut dyn FnMut() -> Result<()>,
        after_range: &mut dyn FnMut() -> Result<()>,
    ) -> Result<HistoryPages> {
        self.open_pages(q, upto, None, after_prepare, after_range)
    }

    fn open_pages(
        self: &Arc<Self>,
        q: HistoryQuery,
        upto: u64,
        check: Option<&dyn Fn() -> Result<()>>,
        after_prepare: &mut dyn FnMut() -> Result<()>,
        after_range: &mut dyn FnMut() -> Result<()>,
    ) -> Result<HistoryPages> {
        // The checks and the flush come first, unpinned, so the retention that the
        // flush runs drops what it drops for an eager query. Then every commit is
        // pinned while the range is resolved, so retention cannot drop a commit of the
        // range between its resolution and its pin. The pin is taken under `inner`
        // (before `pins`, the lock order), which retention holds while it reads the
        // pins and drops segments: a retention pass that read them before has
        // finished, and every later one sees the pin.
        let upto = self.prepare(&q, upto, check)?;
        after_prepare()?;
        let (hold, resets) = {
            let _inner = self.inner.lock();
            (self.pin(0), self.resets.load(Ordering::Acquire))
        };
        // The log is on while the pin is held: turning it off swaps the switch with
        // `pins` locked, so it either finished before the pin and is seen here, or sees
        // the pin and is refused. The bounds are resolved only against a log that stays.
        self.require_on()?;
        #[cfg(test)]
        open_tests::observe(open_tests::Event::HoldingPin);
        let query_check = || q.check();
        if let Some(check) = check {
            check()?;
        }
        let (from, to) = self.bounds(&q, upto, check.unwrap_or(&query_check), None)?;
        after_range()?;
        #[cfg(test)]
        open_tests::observe(open_tests::Event::ResolvedBounds);
        if let Some(check) = check {
            check()?;
        }
        // an empty range reads nothing and holds no pin
        let pin = (from <= to).then(|| self.pin(from)).flatten();
        drop(hold);
        Ok(HistoryPages {
            log: self.clone(),
            filter: q.filter(),
            q,
            from,
            to,
            done: from > to,
            ro: RoCursor::default(),
            pin,
            resets,
        })
    }
}

/// A history query read in pages (see the module documentation).
pub(crate) struct HistoryPages {
    log: Arc<ChangeLog>,
    q: HistoryQuery,
    filter: LogFilter,
    /// what is left of the range: the next page reads commits `from` through `to`
    from: u64,
    to: u64,
    done: bool,
    /// where a read-only log's next page starts
    ro: RoCursor,
    pin: Option<LogPin>,
    /// the log's count of resets when the range was pinned
    resets: u64,
}

/// One page: the matching changes of whole commits, in the order of the query.
pub(crate) struct Page {
    pub(crate) changes: Vec<HistoryChange>,
    /// the page reached its limit, which ends the read
    pub(crate) truncated: bool,
}

/// The bytes a page holds, as admitted: its changes, the record being read, the
/// access-control memo of the graphs it has read, and what a read-only cursor keeps
/// between pages.
pub(super) struct Held<'a, 'b> {
    page: Cell<u64>,
    record: Cell<u64>,
    memo: Cell<u64>,
    kept: Cell<u64>,
    /// the changes in the page
    pub(super) len: Cell<usize>,
    admit: std::cell::RefCell<&'a mut Admit<'b>>,
}

impl Held<'_, '_> {
    fn admit(&self) -> Result<()> {
        let total = self.page.get() + self.record.get() + self.memo.get() + self.kept.get();
        (self.admit.borrow_mut())(total)
    }
    pub(super) fn record(&self, bytes: u64) -> Result<()> {
        self.record.set(bytes);
        self.admit()
    }
    pub(super) fn kept(&self, bytes: u64) -> Result<()> {
        self.kept.set(bytes);
        self.admit()
    }
}

impl HistoryPages {
    /// Whether the range has been read to its end.
    pub(crate) fn done(&self) -> bool {
        self.done
    }

    /// What the reader keeps allocated between pages: for a read-only log read newest
    /// first, the offsets of a segment's records.
    fn kept_bytes(&self) -> u64 {
        self.ro.kept_bytes()
    }

    /// The caller has dropped the last page: `resize` is told the bytes that stay
    /// charged, those the pages keep until the next page.
    pub(crate) fn page_dropped(&self, resize: &mut Admit<'_>) -> Result<()> {
        resize(self.kept_bytes())
    }

    #[cfg(test)]
    pub(crate) fn next(
        &mut self,
        budget: usize,
        limit: usize,
        admit: &mut Admit<'_>,
    ) -> Result<Page> {
        self.next_checked(budget, limit, None, admit)
    }

    /// The next page has at least `budget` changes unless the range ends. A zero budget
    /// means at least one matching change. The pager keeps whole commits until it meets
    /// the budget or reaches `limit`. Reaching `limit` truncates and ends the read. A live
    /// page with a zero limit terminates before any reads or admission.
    /// `admit` receives the bytes the page holds before each allocation. The pager uses
    /// the supplied stop check throughout the page, or the history query's own controls
    /// when no check is supplied. The pin goes with the read's end.
    pub(crate) fn next_checked(
        &mut self,
        budget: usize,
        limit: usize,
        check: Option<&dyn Fn() -> Result<()>>,
        admit: &mut Admit<'_>,
    ) -> Result<Page> {
        let budget = budget.max(1);
        if self.done {
            return Ok(Page {
                changes: Vec::new(),
                truncated: false,
            });
        }
        if limit == 0 {
            self.done = true;
            self.pin = None;
            return Ok(Page {
                changes: Vec::new(),
                truncated: true,
            });
        }
        let q = &self.q;
        let query_check = || q.check();
        let check = check.unwrap_or(&query_check);
        check()?;
        let held = Held {
            page: Cell::new(0),
            record: Cell::new(0),
            memo: Cell::new(0),
            kept: Cell::new(self.ro.kept_bytes()),
            len: Cell::new(0),
            admit: std::cell::RefCell::new(admit),
        };
        let access = q.access.as_ref().filter(|a| !a.reads_everything());
        let mut readable: FxHashMap<Arc<[u8]>, bool> = FxHashMap::default();
        let mut changes: Vec<HistoryChange> = Vec::new();
        let mut truncated = false;
        // the commit whose changes were visited last, and the commit the next page
        // starts at
        let current: Cell<Option<u64>> = Cell::new(None);
        let resume: Cell<Option<u64>> = Cell::new(None);
        let mut full = |seq: u64| {
            let stop = held.len.get() >= budget && current.get().is_some_and(|c| c != seq);
            if stop {
                resume.set(Some(seq));
            }
            stop
        };
        let mut visit = |c: &Arc<ChangeCommit>, add: bool, k: &QuadKey| -> Result<bool> {
            check()?;
            if current.get() != Some(c.seq) {
                if current.get().is_some() && changes.len() >= budget {
                    resume.set(Some(c.seq));
                    return Ok(false);
                }
                current.set(Some(c.seq));
            }
            let op = if add { DiffOp::Add } else { DiffOp::Remove };
            if q.op.is_some_and(|o| o != op) {
                return Ok(true);
            }
            if let Some(a) = access {
                // The memo keeps each graph key it has seen, which holds the key's
                // text after its record is released, and grows its table: both are
                // admitted before they are made.
                if !a.read.is_all() && !readable.contains_key(&k[0]) {
                    let mut memo = held.memo.get() + arc_slice_bytes(k[0].len());
                    if readable.len() == readable.capacity() {
                        let old = memo_table_bytes(readable.capacity());
                        let new = memo_table_bytes(readable.capacity() + 1);
                        held.memo.set(memo + new);
                        held.admit()?;
                        check()?;
                        readable.try_reserve(1).map_err(|_| {
                            Error::HistoryUnsupported(
                                "history access memo allocation was refused".into(),
                            )
                        })?;
                        memo = memo - old + memo_table_bytes(readable.capacity());
                    }
                    held.memo.set(memo);
                    held.admit()?;
                    check()?;
                }
                if !visible_key(a, &mut readable, k) {
                    return Ok(true);
                }
            }
            let bound = quad_bytes(k);
            let mut add_bytes = bound;
            if changes.last().is_none_or(|l| !Arc::ptr_eq(&l.commit, c)) {
                // the commit's metadata stays with the page once its record is gone
                add_bytes += arc_slice_bytes(std::mem::size_of::<ChangeCommit>())
                    + [&c.author, &c.message]
                        .into_iter()
                        .flatten()
                        .map(|s| arc_slice_bytes(s.len()))
                        .sum::<u64>();
            }
            if changes.len() == changes.capacity() {
                // a reallocation holds the old vector beside the new one, until it is
                // done and before the change is decoded
                let size = std::mem::size_of::<HistoryChange>() as u64;
                let old = changes.capacity() as u64 * size;
                let more = changes.capacity().max(64);
                let grown = held.page.get() + more as u64 * size;
                held.page.set(grown + old);
                held.admit()?;
                check()?;
                changes.try_reserve_exact(more).map_err(|_| {
                    Error::HistoryUnsupported("history page allocation was refused".into())
                })?;
                held.page.set(grown);
                held.admit()?;
                check()?;
            }
            held.page.set(held.page.get() + add_bytes);
            held.admit()?;
            check()?;
            if let Some(quad) = key_quad(k) {
                let retained = quad_payload(&quad);
                debug_assert!(retained <= bound);
                held.page.set(held.page.get() - bound + retained);
                changes.push(HistoryChange {
                    commit: c.clone(),
                    op,
                    quad,
                });
                held.len.set(changes.len());
            } else {
                held.page.set(held.page.get() - add_bytes);
            }
            // a page that reaches its limit stops at once: the caller refuses it
            if changes.len() >= limit {
                truncated = true;
                return Ok(false);
            }
            Ok(true)
        };
        #[cfg(not(feature = "failpoints"))]
        let mut storage_check = check;
        #[cfg(feature = "failpoints")]
        let mut storage_check = {
            let mut n = 0u64;
            move || {
                n += 1;
                // Observe the same cadence as the direct history scan, but
                // keep checking controls on every storage callback.
                if n.is_multiple_of(256) {
                    crate::store::history_query::observed_scan_check(n, q.deadline, check)
                } else {
                    check()
                }
            }
        };
        let ro_ended = if let Some(reader) = &self.log.readonly {
            reader.page(
                &mut self.ro,
                self.from,
                self.to,
                &self.filter,
                q.descending,
                budget,
                &mut storage_check,
                &held,
                &mut visit,
            )?
        } else {
            let mut admit_record = |b: u64| held.record(b);
            self.log.scan(
                self.from,
                self.to,
                &self.filter,
                q.descending,
                false,
                false,
                None,
                &mut storage_check,
                Some(&mut PageHooks {
                    admit: &mut admit_record,
                    full: &mut full,
                }),
                &mut visit,
            ).map_err(|err| match err {
                Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound && self.pin.is_some() =>
                    Error::Conflict("a pinned history segment was deleted during the read, possibly by branch or dataset deletion".into()),
                other => other,
            })?;
            // A reset discards the records that the pin holds, as when a replica adopts
            // another state of its head. It runs under the log's lock, so a scan that
            // still sees the old count read all of its page before it.
            if self.log.resets.load(Ordering::Acquire) != self.resets {
                return Err(Error::Conflict(
                    "the change log was replaced while this query was reading it; run the \
                     query again"
                        .into(),
                ));
            }
            false
        };
        drop(visit);
        // the memo goes with the page's read
        drop(readable);
        held.memo.set(0);
        let _ = held.record(0);
        check()?;
        let ended = if self.log.readonly.is_some() {
            ro_ended
        } else {
            match resume.get() {
                Some(seq) if q.descending => {
                    self.to = seq;
                    false
                }
                Some(seq) => {
                    self.from = seq;
                    false
                }
                None => true,
            }
        };
        if ended || truncated {
            self.done = true;
            self.pin = None;
        }
        Ok(Page { changes, truncated })
    }
}

#[cfg(test)]
#[path = "pager_tests.rs"]
mod tests;
