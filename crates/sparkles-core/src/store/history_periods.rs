//! Periods: for each matching quad, the ranges of commits during which it held
//! ([`Store::history_periods`]), folded from the change log's additions and removals.
//!
//! The fold reads every record of the log that may match and the state at the head of
//! the read, so what a quad's last record leaves open is decided by a state and not by
//! the absence of a record. A commit whose changes are not recorded ends a period with
//! an unknown bound, since the quad may have been removed, or removed and added again,
//! in it.

use super::changelog::{
    BudgetGuard, LogFilter, MemoryBudget, Unrecorded, UnrecordedReason, arc_slice_bytes, quad_bytes,
};
use super::diff::{Keys, QuadKey, key_id, key_quad, sort_checked_with, visible_key};
use super::history_query::check_history_access;
use super::*;
use rustc_hash::FxHashMap;

/// What the terms read from the state may take before they are dropped and read again.
const STATE_TERMS_BYTES: u64 = 8 << 20;

/// Constants looked up as index prefixes. A query that names more pairs of terms scans
/// by one of them and filters by the other.
const MAX_PREFIXES: usize = 4096;

/// A range of commits during which a quad held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryPeriod {
    pub quad: Quad,
    /// the commit that added the quad (`None`: it is not known which did)
    pub from: Option<u64>,
    /// the last commit whose state had the quad. `None` with [`Self::to_unknown`] unset
    /// means that the quad still holds in the state the query read.
    pub to: Option<u64>,
    /// The quad held before the first commit it can be followed from: before the log
    /// began, or since a commit whose changes are not recorded.
    pub from_unknown: bool,
    /// A commit whose changes are not recorded came while the quad held, so its removal
    /// may have been missed.
    pub to_unknown: bool,
}

/// The periods a history query found.
#[derive(Clone, Debug)]
pub struct HistoryPeriods {
    /// the range of commits asked for (`from > to` when it is empty)
    pub from: u64,
    pub to: u64,
    /// the newest commit the query could see, whose state ends the open periods
    pub head: u64,
    pub periods: Vec<HistoryPeriod>,
    /// commits up to the head whose changes are not recorded
    pub unrecorded: Vec<Unrecorded>,
    /// the limit cut the list short
    pub truncated: bool,
}

/// A period before it is given its quad, with the range of commits it may cover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    from: Option<u64>,
    to: Option<u64>,
    from_unknown: bool,
    to_unknown: bool,
    earliest: u64,
    latest: u64,
}

/// The unrecorded commits, ascending and disjoint.
struct Holes(Vec<(u64, u64)>);

impl Holes {
    fn new(holes: &[Unrecorded]) -> Self {
        let mut v: Vec<(u64, u64)> = holes.iter().map(|h| (h.from, h.to)).collect();
        v.sort_unstable();
        Self(v)
    }

    /// The first and last unrecorded commit strictly between two commits.
    fn between(&self, after: u64, before: u64) -> Option<(u64, u64)> {
        let i = self.0.partition_point(|h| h.1 <= after);
        let j = self.0.partition_point(|h| h.0 < before);
        (i < j).then(|| (self.0[i].0.max(after + 1), self.0[j - 1].1.min(before - 1)))
    }
}

/// Fold the recorded changes of one quad (`true` for an addition), in commit order, into
/// its periods, giving each to `out` until it returns `false`. `present` is whether the
/// state at `head` has the quad. Returns whether `out` took every period.
fn fold(
    events: &[(u64, bool)],
    holes: &Holes,
    present: bool,
    head: u64,
    check: &dyn Fn() -> Result<()>,
    out: &mut dyn FnMut(Span) -> Result<bool>,
) -> Result<bool> {
    let end = head.saturating_add(1);
    // the commit that added the quad, while a period is open
    let mut open: Option<u64> = None;
    // the last commit whose record says what the state had
    let mut known = 0;
    let lost = |f: u64, last_hole: u64| Span {
        from: Some(f),
        to: None,
        from_unknown: false,
        to_unknown: true,
        earliest: f,
        latest: last_hole.saturating_sub(1).max(f),
    };
    // the period that a removal or the end of the read shows, whose start is not recorded
    let found = |known: u64, before: u64, to: Option<u64>| Span {
        from: None,
        to,
        from_unknown: true,
        to_unknown: false,
        earliest: holes.between(known, before).map_or(known, |h| h.0),
        latest: before - 1,
    };
    let whole = |f: u64, before: u64, to: Option<u64>| Span {
        from: Some(f),
        to,
        from_unknown: false,
        to_unknown: false,
        earliest: f,
        latest: before - 1,
    };
    for (i, &(n, added)) in events.iter().enumerate() {
        if i & 0x3FF == 0x3FF {
            check()?;
        }
        let more = match (open, added) {
            (None, true) => {
                open = Some(n);
                true
            }
            (Some(f), true) => {
                // it was removed in between, in a commit that is not recorded
                open = Some(n);
                out(lost(f, holes.between(f, n).map_or(n - 1, |h| h.1)))?
            }
            (Some(f), false) => {
                open = None;
                match holes.between(f, n) {
                    None => out(whole(f, n, Some(n - 1)))?,
                    Some((_, last)) => out(lost(f, last))? && out(found(f, n, Some(n - 1)))?,
                }
            }
            (None, false) => out(found(known, n, Some(n - 1)))?,
        };
        if !more {
            return Ok(false);
        }
        known = n;
    }
    match (open, present) {
        (Some(f), present) => match holes.between(f, end) {
            None if present => out(whole(f, end, None)),
            hole => Ok(out(lost(f, hole.map_or(head, |h| h.1)))?
                && (!present || out(found(f, end, None))?)),
        },
        (None, true) => out(found(known, end, None)),
        (None, false) => Ok(true),
    }
}

/// The ids that a list of constants has in the state, ascending (`None`: no constants),
/// charged to `held` before the list grows.
fn ids(
    snap: &Snapshot,
    keys: &Option<Vec<Vec<u8>>>,
    check: &dyn Fn() -> Result<()>,
    held: &mut BudgetGuard<'_>,
) -> Result<Option<Vec<u64>>> {
    let Some(keys) = keys else { return Ok(None) };
    let mut ids: Vec<u64> = Vec::new();
    for (i, k) in keys.iter().enumerate() {
        if i & 0xFF == 0 {
            check()?;
        }
        if let Some(id) = key_id(snap, k) {
            held.push(&mut ids, id.0)?;
        }
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(Some(ids))
}

/// Visit the quads of the state that match, in index order, until `f` returns `false`.
/// The ids of the filter's constants are charged to `held`. The prefixes scanned are made
/// from them one at a time.
fn state_quads(
    snap: &Snapshot,
    filter: &LogFilter,
    check: &dyn Fn() -> Result<()>,
    held: &mut BudgetGuard<'_>,
    f: &mut dyn FnMut([Id; 4]) -> Result<bool>,
) -> Result<()> {
    let g = ids(snap, &filter.keys[0], check, held)?;
    let s = ids(snap, &filter.keys[1], check, held)?;
    let p = ids(snap, &filter.keys[2], check, held)?;
    let o = ids(snap, &filter.keys[3], check, held)?;
    if [&g, &s, &p, &o]
        .into_iter()
        .any(|l| l.as_ref().is_some_and(Vec::is_empty))
    {
        return Ok(());
    }
    // the index, and the constants of its first and second columns
    let (perm, first, second) = match (&s, &p, &o, &g) {
        (Some(s), Some(p), ..) => (Perm::Spo, Some(s), Some(p)),
        (Some(s), None, Some(o), _) => (Perm::Sop, Some(s), Some(o)),
        (None, Some(p), Some(o), _) => (Perm::Pos, Some(p), Some(o)),
        (Some(s), None, None, _) => (Perm::Spo, Some(s), None),
        (None, Some(p), None, _) => (Perm::Pso, Some(p), None),
        (None, None, Some(o), _) => (Perm::Osp, Some(o), None),
        (None, None, None, Some(g)) => (Perm::Gspo, Some(g), None),
        (None, None, None, None) => (Perm::Spo, None, None),
    };
    let pairs = |b: &Vec<u64>| first.map_or(0, |a| a.len().saturating_mul(b.len()));
    let second = second.filter(|b| pairs(b) <= MAX_PREFIXES);
    let has =
        |l: &Option<Vec<u64>>, id: Id| l.as_ref().is_none_or(|l| l.binary_search(&id.0).is_ok());
    let mut visit = |key: &Key| -> Result<bool> {
        let q = perm.to_quad(key);
        if has(&s, q[0]) && has(&p, q[1]) && has(&o, q[2]) && has(&g, q[3]) {
            return f(q);
        }
        Ok(true)
    };
    let mut scan = |prefix: &[u64]| -> Result<bool> {
        check()?;
        let mut more = true;
        snap.scan_checked(perm, prefix, check, |c| {
            match c {
                Chunk::Block(b, start, end) => {
                    for i in start..end {
                        if i & 0x3FF == 0 {
                            check()?;
                        }
                        more = visit(&b.key(i))?;
                        if !more {
                            break;
                        }
                    }
                }
                Chunk::Row(k) => more = visit(&k)?,
            }
            Ok(more)
        })?;
        Ok(more)
    };
    let Some(first) = first else {
        scan(&[])?;
        return Ok(());
    };
    for &a in first {
        match second {
            None => {
                if !scan(&[a])? {
                    return Ok(());
                }
            }
            Some(second) => {
                for &b in second {
                    if !scan(&[a, b])? {
                        return Ok(());
                    }
                }
            }
        }
    }
    Ok(())
}

/// The memory a query for periods holds, by what holds it. Everything is charged before
/// it is allocated.
struct Charges<'a> {
    /// the keys of the query's constants, their hashes and their ids in the state
    filter: BudgetGuard<'a>,
    /// the recorded changes by quad: the table, the keys and their lists
    events: BudgetGuard<'a>,
    /// the graphs the caller may read, as looked up
    memo: BudgetGuard<'a>,
    /// the unrecorded ranges and the order of the quads
    lists: BudgetGuard<'a>,
    /// the periods listed
    result: BudgetGuard<'a>,
}

/// Whether the caller may see a change of `k`, charging what the answer remembers.
fn visible(
    access: Option<&Arc<crate::access::GraphAccess>>,
    readable: &mut FxHashMap<Arc<[u8]>, bool>,
    memo: &mut BudgetGuard<'_>,
    k: &QuadKey,
) -> Result<bool> {
    let Some(a) = access else { return Ok(true) };
    if !a.read.is_all() && !readable.contains_key(&k[0]) {
        memo.reserve_entry(readable)?;
        memo.grow(arc_slice_bytes(k[0].len()))?;
    }
    Ok(visible_key(a, readable, k))
}

/// The periods found so far.
struct Listing<'a> {
    from: u64,
    to: u64,
    limit: usize,
    periods: Vec<HistoryPeriod>,
    truncated: bool,
    charge: BudgetGuard<'a>,
}

impl Listing<'_> {
    /// List a period of `k` when it may cover a commit of the range. `false` past the
    /// limit.
    fn add(&mut self, k: &QuadKey, s: Span) -> Result<bool> {
        if s.earliest > self.to || s.latest < self.from {
            return Ok(true);
        }
        if self.limit > 0 && self.periods.len() >= self.limit {
            self.truncated = true;
            return Ok(false);
        }
        self.charge.grow(quad_bytes(k))?;
        let Some(quad) = key_quad(k) else {
            return Ok(true);
        };
        self.charge.push(
            &mut self.periods,
            HistoryPeriod {
                quad,
                from: s.from,
                to: s.to,
                from_unknown: s.from_unknown,
                to_unknown: s.to_unknown,
            },
        )?;
        Ok(true)
    }
}

impl ChangeLog {
    /// The periods of the quads that match `q`, up to the state of `snap`. The range is
    /// that of `range`, which is `q` or holds the bounds of `q` alone, so that resolving
    /// them copies no constants. Bounds given as [`HistoryBound::At`] must already be
    /// resolved.
    ///
    /// A query keeps the matching changes of the whole log in memory until it ends. What
    /// it holds must fit the capacity of the store's history cache, and `admit`, such as
    /// a query's own budget, is told each new total before it is held and can refuse it.
    /// The quads that the log mentions come first, in the order of their terms, and then
    /// those that it does not, which are read from the state as they are listed.
    pub(crate) fn periods(
        &self,
        q: &HistoryQuery,
        range: &HistoryQuery,
        snap: &Arc<Snapshot>,
        admit: Option<&dyn Fn(u64) -> Result<()>>,
    ) -> Result<HistoryPeriods> {
        if q.op.is_some() || q.descending {
            return Err(Error::invalid(
                "a query for periods takes no operation and no order",
            ));
        }
        let head = snap.commit;
        let check = || q.check();
        let controls = q.controls();
        let budget = MemoryBudget::new(self.history_cache_bytes()).admitted_by(admit);
        let upto = self.prepare_unflushed(q, head, Some(&check))?;
        self.flush_with(false, &controls, Some(&budget))?;
        let (from, to) = self.bounds(range, head, &check, Some(&budget))?;
        let access = q.access.as_ref().filter(|a| !a.reads_everything());
        let mut held = Charges {
            filter: budget.guard(),
            events: budget.guard(),
            memo: budget.guard(),
            lists: budget.guard(),
            result: budget.guard(),
        };
        let filter = q.filter_within(&mut held.filter)?;
        let mut readable: FxHashMap<Arc<[u8]>, bool> = FxHashMap::default();
        let mut events: FxHashMap<QuadKey, Vec<(u64, bool)>> = FxHashMap::default();
        let mut unrecorded = self.scan_with_control(
            1,
            upto,
            &filter,
            false,
            true,
            false,
            Some(&controls),
            Some(&budget),
            &mut || q.check(),
            None,
            &mut |c, added, k: &QuadKey| {
                if !visible(access, &mut readable, &mut held.memo, k)? {
                    return Ok(true);
                }
                if !events.contains_key(k) {
                    held.events.reserve_entry(&mut events)?;
                    held.events.grow(quad_bytes(k))?;
                }
                let list = events.entry(k.clone()).or_default();
                held.events.push(list, (c.seq, added))?;
                Ok(true)
            },
        )?;
        let ranges = size_of::<Unrecorded>() + size_of::<(u64, u64)>();
        held.lists
            .grow((unrecorded.capacity() as u64 + 1).saturating_mul(ranges as u64))?;
        if upto < head {
            // a read-only log that ends before the state
            unrecorded.push(Unrecorded {
                from: upto + 1,
                to: head,
                reason: UnrecordedReason::Gap,
            });
        }
        let holes = Holes::new(&unrecorded);
        let mut result = HistoryPeriods {
            from,
            to,
            head,
            periods: Vec::new(),
            unrecorded,
            truncated: false,
        };
        if from > to {
            return Ok(result);
        }
        let state = snap.asserted();
        let mut listing = Listing {
            from,
            to,
            limit: q.limit,
            periods: Vec::new(),
            truncated: false,
            charge: held.result,
        };
        let mut logged: Vec<&QuadKey> = Vec::new();
        held.lists.reserve(&mut logged, events.len())?;
        for (i, k) in events.keys().enumerate() {
            if i & 0x3FF == 0 {
                q.check()?;
            }
            logged.push(k);
        }
        sort_checked_with(&mut logged, check)?;
        let mut more = true;
        for (i, k) in logged.into_iter().enumerate() {
            if i & 0xFF == 0 {
                q.check()?;
            }
            let ids = [1, 2, 3, 0].map(|i| key_id(&state, &k[i]));
            let present = match ids {
                [Some(s), Some(p), Some(o), Some(g)] => state.contains(&[s, p, o, g])?,
                _ => false,
            };
            more = fold(&events[k], &holes, present, head, &check, &mut |s| {
                listing.add(k, s)
            })?;
            if !more {
                break;
            }
        }
        if more {
            let terms = std::cell::RefCell::new(budget.guard());
            let admit = |bytes: u64| terms.borrow_mut().grow(bytes);
            let mut keys = Keys::with_admission(&state.generation, Some(&admit));
            state_quads(&state, &filter, &check, &mut held.filter, &mut |ids| {
                if terms.borrow().held() > STATE_TERMS_BYTES {
                    keys = Keys::with_admission(&state.generation, Some(&admit));
                    terms.borrow_mut().resize(0)?;
                }
                let k = match keys.quad(&ids) {
                    // the terms of the quads before this one need not stay cached
                    Err(Error::BudgetExceeded(_)) => {
                        keys = Keys::with_admission(&state.generation, Some(&admit));
                        terms.borrow_mut().resize(0)?;
                        keys.quad(&ids)?
                    }
                    k => k?,
                };
                if events.contains_key(&k) || !visible(access, &mut readable, &mut held.memo, &k)? {
                    return Ok(true);
                }
                fold(&[], &holes, true, head, &check, &mut |s| listing.add(&k, s))
            })?;
        }
        result.periods = listing.periods;
        result.truncated = listing.truncated;
        Ok(result)
    }
}

impl Store {
    /// The periods during which the quads that match `q` held, newest state included
    /// (see [`HistoryPeriod`]). `from` and `to` keep the periods that may cover a commit
    /// of that range, with their whole extent. Quads in graphs or of triples the caller
    /// may not read are left out, and the callers that [`Store::history_changes`]
    /// refuses are refused.
    ///
    /// The matching changes of the whole log are held in memory while the query runs,
    /// up to [`Store::history_cache_capacity`]. The query's cancellation and deadline
    /// also end its waits for a writer and for the log.
    pub fn history_periods(&self, q: &HistoryQuery) -> Result<HistoryPeriods> {
        // The head is bound before the evidence admission, as for the changes.
        let controls = q.controls();
        let head = self.head_commit_until(&controls)?;
        let snap = self.snapshot();
        self.admit_history(q.access.as_deref())?;
        check_history_access(q.access.as_ref())?;
        let Some(log) = &self.changelog else {
            return Err(Error::HistoryUnsupported(
                "this store has no change log".into(),
            ));
        };
        let range = HistoryQuery {
            from: q.from.clone(),
            to: q.to.clone(),
            ..Default::default()
        };
        let range = self.resolve_bounds(&range, head, &controls)?;
        log.periods(q, &range, &snap, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn holes(h: &[(u64, u64)]) -> Holes {
        Holes(h.to_vec())
    }

    type Bounds = (Option<u64>, Option<u64>, bool, bool);

    fn folded(events: &[(u64, bool)], h: &[(u64, u64)], present: bool, head: u64) -> Vec<Bounds> {
        let mut out = Vec::new();
        let more = fold(events, &holes(h), present, head, &|| Ok(()), &mut |s| {
            out.push(s);
            Ok(true)
        });
        assert!(more.unwrap());
        out.into_iter()
            .map(|s| (s.from, s.to, s.from_unknown, s.to_unknown))
            .collect()
    }

    #[test]
    fn recorded_changes_fold_into_exact_periods() {
        assert_eq!(
            folded(&[(2, true), (5, false), (7, true)], &[], true, 9),
            vec![
                (Some(2), Some(4), false, false),
                (Some(7), None, false, false)
            ]
        );
        assert_eq!(folded(&[], &[], false, 9), vec![]);
    }

    #[test]
    fn a_quad_older_than_the_log_starts_at_an_unknown_bound() {
        assert_eq!(
            folded(&[], &[(1, 4)], true, 9),
            vec![(None, None, true, false)]
        );
        assert_eq!(
            folded(&[(6, false)], &[(1, 4)], false, 9),
            vec![(None, Some(5), true, false)]
        );
        // a hole before the first addition says nothing about the period after it
        assert_eq!(
            folded(&[(6, true)], &[(1, 4)], true, 9),
            vec![(Some(6), None, false, false)]
        );
    }

    #[test]
    fn an_unrecorded_commit_ends_a_period_with_an_unknown_bound() {
        // added at 2, a hole at 4, still there: whether it is one period is unknown
        assert_eq!(
            folded(&[(2, true)], &[(4, 4)], true, 9),
            vec![(Some(2), None, false, true), (None, None, true, false)]
        );
        assert_eq!(
            folded(&[(2, true)], &[(4, 4)], false, 9),
            vec![(Some(2), None, false, true)]
        );
        assert_eq!(
            folded(&[(2, true), (6, false)], &[(4, 4)], false, 9),
            vec![(Some(2), None, false, true), (None, Some(5), true, false)]
        );
        assert_eq!(
            folded(&[(2, true), (6, true)], &[(4, 4)], true, 9),
            vec![(Some(2), None, false, true), (Some(6), None, false, false)]
        );
        // removed at 3, and there again after a hole
        assert_eq!(
            folded(&[(2, true), (3, false)], &[(5, 5)], true, 9),
            vec![(Some(2), Some(2), false, false), (None, None, true, false)]
        );
    }

    #[test]
    fn the_fold_of_one_quad_stops_when_it_is_cancelled() {
        let events: Vec<_> = (1..=100_000).map(|n| (n, n % 2 == 1)).collect();
        let checks = std::cell::Cell::new(0);
        let mut listed = 0;
        let cancelled = fold(
            &events,
            &holes(&[]),
            false,
            100_000,
            &|| {
                checks.set(checks.get() + 1);
                if checks.get() > 2 {
                    return Err(Error::Cancelled);
                }
                Ok(())
            },
            &mut |_| {
                listed += 1;
                Ok(true)
            },
        );
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        assert!(listed > 0 && listed < 2_000, "{listed}");
    }

    /// Integers have an id in every state, so each constant is held although none matches.
    #[test]
    fn the_ids_of_a_filter_are_charged_when_nothing_matches() {
        let s = Store::in_memory(StoreOptions::default());
        let snap = s.snapshot();
        let filter = HistoryQuery {
            objects: (0..2_000)
                .map(|i| Term::from(oxrdf::Literal::from(i64::from(i))))
                .collect(),
            ..Default::default()
        }
        .filter();
        let run = |bytes: u64| {
            let budget = MemoryBudget::new(bytes);
            let mut held = budget.guard();
            state_quads(&snap, &filter, &|| Ok(()), &mut held, &mut |_| {
                panic!("the store is empty")
            })
            .map(|()| held.held())
        };
        assert!(run(1 << 20).unwrap() >= 16_000);
        assert!(matches!(run(8_000), Err(Error::BudgetExceeded(_))));
    }

    /// The ids of a filter are found in its keys, which are the only copy of a literal.
    #[test]
    fn a_literal_of_a_filter_is_not_decoded_to_find_its_id() {
        use oxrdf::Literal;
        use oxrdf::vocab::xsd;
        const LONG: usize = 1 << 20;
        let s = Store::in_memory(StoreOptions::default());
        let snap = s.snapshot();
        let digits = "1".repeat(LONG);
        let long = [
            Literal::new_simple_literal("x".repeat(LONG)),
            Literal::new_language_tagged_literal_unchecked("x".repeat(LONG), "en"),
            Literal::new_typed_literal("x".repeat(LONG), NamedNode::new_unchecked("urn:t")),
            Literal::new_typed_literal("x", NamedNode::new_unchecked("t".repeat(LONG))),
            Literal::new_typed_literal(&digits, xsd::INTEGER),
            Literal::new_typed_literal(&digits, xsd::DECIMAL),
            Literal::new_typed_literal(&digits, xsd::DOUBLE),
            Literal::new_typed_literal(&digits, xsd::DATE_TIME),
        ];
        for l in long {
            let keys = Some(vec![crate::id::term_key(&Term::from(l))]);
            let budget = MemoryBudget::new(1 << 10);
            let mut held = budget.guard();
            let mut found = None;
            let largest = crate::test_alloc::record_largest(|| {
                found = Some(ids(&snap, &keys, &|| Ok(()), &mut held));
            });
            assert_eq!(found.unwrap().unwrap(), Some(vec![]));
            assert!(largest < 4 << 10, "{largest}");
        }
        // a literal in its canonical form has the same id as its term
        for l in [
            Literal::from(7),
            Literal::from(-1.5),
            Literal::from(true),
            Literal::new_typed_literal("2.5", xsd::DECIMAL),
            Literal::new_typed_literal("2026-01-02T03:04:05Z", xsd::DATE_TIME),
            Literal::new_typed_literal("2026-01-02", xsd::DATE),
            Literal::new_typed_literal("07", xsd::INTEGER),
            Literal::new_simple_literal("7"),
            Literal::new_language_tagged_literal_unchecked("7", "en"),
        ] {
            let t = Term::from(l);
            let id = crate::id::inline_id(&t);
            assert_eq!(key_id(&snap, &crate::id::term_key(&t)), id, "{t}");
        }
    }

    #[test]
    fn unknown_periods_keep_the_commits_they_may_cover() {
        let mut out = Vec::new();
        fold(
            &[(2, true)],
            &holes(&[(4, 5)]),
            true,
            9,
            &|| Ok(()),
            &mut |s| {
                out.push(s);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!((out[0].earliest, out[0].latest), (2, 4));
        assert_eq!((out[1].earliest, out[1].latest), (4, 9));
    }
}
