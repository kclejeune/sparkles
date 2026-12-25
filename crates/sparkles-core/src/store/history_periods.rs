//! Periods: for each matching quad, the ranges of commits during which it held
//! ([`Store::history_periods`]), folded from the change log's additions and removals.
//!
//! The fold reads every record of the log that may match and the state at the head of
//! the read, so what a quad's last record leaves open is decided by a state and not by
//! the absence of a record. A commit whose changes are not recorded ends a period with
//! an unknown bound, since the quad may have been removed, or removed and added again,
//! in it.

use super::changelog::{LogFilter, Unrecorded, UnrecordedReason};
use super::diff::{Keys, QuadKey, key_id, key_quad, visible_key};
use super::history_query::check_history_access;
use super::*;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::hash_map::Entry;

/// What an entry of the event table takes besides the terms of its quad.
const QUAD_BYTES: u64 = 96;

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
/// its periods. `present` is whether the state at `head` has the quad.
fn fold(events: &[(u64, bool)], holes: &Holes, present: bool, head: u64, out: &mut Vec<Span>) {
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
    for &(n, added) in events {
        match (open, added) {
            (None, true) => open = Some(n),
            (Some(f), true) => {
                // it was removed in between, in a commit that is not recorded
                out.push(lost(f, holes.between(f, n).map_or(n - 1, |h| h.1)));
                open = Some(n);
            }
            (Some(f), false) => {
                match holes.between(f, n) {
                    None => out.push(whole(f, n, Some(n - 1))),
                    Some((_, last)) => {
                        out.push(lost(f, last));
                        out.push(found(f, n, Some(n - 1)));
                    }
                }
                open = None;
            }
            (None, false) => out.push(found(known, n, Some(n - 1))),
        }
        known = n;
    }
    match (open, present) {
        (Some(f), present) => match holes.between(f, end) {
            None if present => out.push(whole(f, end, None)),
            hole => {
                out.push(lost(f, hole.map_or(head, |h| h.1)));
                if present {
                    out.push(found(f, end, None));
                }
            }
        },
        (None, true) => out.push(found(known, end, None)),
        (None, false) => {}
    }
}

/// The ids that a list of constants has in the state (`None`: no constants).
fn ids(snap: &Snapshot, keys: &Option<Vec<Vec<u8>>>) -> Option<FxHashSet<Id>> {
    keys.as_ref()
        .map(|keys| keys.iter().filter_map(|k| key_id(snap, k)).collect())
}

/// Visit the quads of the state that match, in index order, until `f` returns `false`.
fn state_quads(
    snap: &Snapshot,
    filter: &LogFilter,
    check: &dyn Fn() -> Result<()>,
    f: &mut dyn FnMut([Id; 4]) -> Result<bool>,
) -> Result<()> {
    let [g, s, p, o] = [0, 1, 2, 3].map(|i| ids(snap, &filter.keys[i]));
    if [&g, &s, &p, &o]
        .into_iter()
        .any(|l| l.as_ref().is_some_and(FxHashSet::is_empty))
    {
        return Ok(());
    }
    let sorted = |l: &FxHashSet<Id>| {
        let mut v: Vec<u64> = l.iter().map(|i| i.0).collect();
        v.sort_unstable();
        v
    };
    let one = |perm: Perm, a: &FxHashSet<Id>| -> (Perm, Vec<Vec<u64>>) {
        (perm, sorted(a).into_iter().map(|a| vec![a]).collect())
    };
    let two = |perm: Perm, a: &FxHashSet<Id>, b: &FxHashSet<Id>| -> (Perm, Vec<Vec<u64>>) {
        if a.len().saturating_mul(b.len()) > MAX_PREFIXES {
            return one(perm, a);
        }
        let b = sorted(b);
        (
            perm,
            sorted(a)
                .into_iter()
                .flat_map(|a| b.iter().map(move |b| vec![a, *b]))
                .collect(),
        )
    };
    let (perm, prefixes) = match (&s, &p, &o, &g) {
        (Some(s), Some(p), ..) => two(Perm::Spo, s, p),
        (Some(s), None, Some(o), _) => two(Perm::Sop, s, o),
        (None, Some(p), Some(o), _) => two(Perm::Pos, p, o),
        (Some(s), None, None, _) => one(Perm::Spo, s),
        (None, Some(p), None, _) => one(Perm::Pso, p),
        (None, None, Some(o), _) => one(Perm::Osp, o),
        (None, None, None, Some(g)) => one(Perm::Gspo, g),
        (None, None, None, None) => (Perm::Spo, vec![Vec::new()]),
    };
    let has = |l: &Option<FxHashSet<Id>>, id: Id| l.as_ref().is_none_or(|l| l.contains(&id));
    let mut visit = |key: &Key| -> Result<bool> {
        let q = perm.to_quad(key);
        if has(&s, q[0]) && has(&p, q[1]) && has(&o, q[2]) && has(&g, q[3]) {
            return f(q);
        }
        Ok(true)
    };
    let mut more = true;
    for prefix in &prefixes {
        check()?;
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
        if !more {
            break;
        }
    }
    Ok(())
}

impl ChangeLog {
    /// The periods of the quads that match `q`, up to the state of `snap`. Bounds given
    /// as [`HistoryBound::At`] must already be resolved.
    ///
    /// A query keeps the matching changes of the whole log in memory until it ends.
    /// `admit` is given the bytes they and the listed periods take, whenever that grows,
    /// and refuses the query with an error. The quads that the log mentions come first,
    /// in the order of their terms, and then those that it does not, which are read from
    /// the state as they are listed.
    pub(crate) fn periods(
        &self,
        q: &HistoryQuery,
        snap: &Arc<Snapshot>,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<HistoryPeriods> {
        if q.op.is_some() || q.descending {
            return Err(Error::invalid(
                "a query for periods takes no operation and no order",
            ));
        }
        let head = snap.commit;
        let check = || q.check();
        let upto = self.prepare(q, head, Some(&check))?;
        let (from, to) = self.bounds(q, head, &check, None)?;
        let filter = q.filter();
        let access = q.access.as_ref().filter(|a| !a.reads_everything());
        let mut readable: FxHashMap<Arc<[u8]>, bool> = FxHashMap::default();
        let mut events: FxHashMap<QuadKey, Vec<(u64, bool)>> = FxHashMap::default();
        let mut bytes = 0u64;
        let mut unrecorded = self.scan(
            1,
            upto,
            &filter,
            false,
            true,
            false,
            None,
            &mut || q.check(),
            None,
            &mut |c, added, k: &QuadKey| {
                if access.is_some_and(|a| !visible_key(a, &mut readable, k)) {
                    return Ok(true);
                }
                let list = match events.entry(k.clone()) {
                    Entry::Occupied(e) => e.into_mut(),
                    Entry::Vacant(e) => {
                        bytes = bytes
                            .saturating_add(QUAD_BYTES)
                            .saturating_add(super::changelog::quad_bytes(k));
                        e.insert(Vec::new())
                    }
                };
                let held = list.capacity();
                list.push((c.seq, added));
                bytes = bytes
                    .saturating_add(((list.capacity() - held) * size_of::<(u64, bool)>()) as u64);
                admit(bytes)?;
                Ok(true)
            },
        )?;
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
        let mut spans = Vec::new();
        // List what a quad's periods have in the range; `false` past the limit.
        let mut list = |k: &QuadKey, spans: &mut Vec<Span>, bytes: &mut u64| -> Result<bool> {
            for s in spans.drain(..) {
                if s.earliest > to || s.latest < from {
                    continue;
                }
                if q.limit > 0 && result.periods.len() >= q.limit {
                    result.truncated = true;
                    return Ok(false);
                }
                let Some(quad) = key_quad(k) else { continue };
                *bytes = bytes
                    .saturating_add(super::changelog::quad_bytes(k))
                    .saturating_add(size_of::<HistoryPeriod>() as u64);
                admit(*bytes)?;
                result.periods.push(HistoryPeriod {
                    quad,
                    from: s.from,
                    to: s.to,
                    from_unknown: s.from_unknown,
                    to_unknown: s.to_unknown,
                });
            }
            Ok(true)
        };
        let mut logged: Vec<&QuadKey> = events.keys().collect();
        logged.sort_unstable();
        for (i, k) in logged.into_iter().enumerate() {
            if i & 0xFF == 0 {
                q.check()?;
            }
            let ids = [1, 2, 3, 0].map(|i| key_id(&state, &k[i]));
            let present = match ids {
                [Some(s), Some(p), Some(o), Some(g)] => state.contains(&[s, p, o, g])?,
                _ => false,
            };
            fold(&events[k], &holes, present, head, &mut spans);
            if !list(k, &mut spans, &mut bytes)? {
                return Ok(result);
            }
        }
        let mut keys = Keys::new(&state.generation);
        state_quads(&state, &filter, &check, &mut |ids| {
            let k = keys.quad(&ids)?;
            if events.contains_key(&k) || access.is_some_and(|a| !visible_key(a, &mut readable, &k))
            {
                return Ok(true);
            }
            spans.clear();
            fold(&[], &holes, true, head, &mut spans);
            list(&k, &mut spans, &mut bytes)
        })?;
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
    /// up to [`Store::history_cache_capacity`].
    pub fn history_periods(&self, q: &HistoryQuery) -> Result<HistoryPeriods> {
        // The head is bound before the evidence admission, as for the changes.
        let head = self.head_commit();
        let snap = self.snapshot();
        self.admit_history(q.access.as_deref())?;
        check_history_access(q.access.as_ref())?;
        let Some(log) = &self.changelog else {
            return Err(Error::HistoryUnsupported(
                "this store has no change log".into(),
            ));
        };
        let q = self.resolve_bounds(q, head)?;
        let limit = self.history_cache_capacity();
        log.periods(&q, &snap, &mut |requested| {
            if requested > limit {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit,
                    requested,
                }));
            }
            Ok(())
        })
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
        fold(events, &holes(h), present, head, &mut out);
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
    fn unknown_periods_keep_the_commits_they_may_cover() {
        let mut out = Vec::new();
        fold(&[(2, true)], &holes(&[(4, 5)]), true, 9, &mut out);
        assert_eq!((out[0].earliest, out[0].latest), (2, 4));
        assert_eq!((out[1].earliest, out[1].latest), (4, 9));
    }
}
