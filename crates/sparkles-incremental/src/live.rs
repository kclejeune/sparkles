//! Live queries (spec F13 §2.3): a query whose result a subscriber receives once and
//! then as the change of each commit that changes it.
//!
//! A [`LiveQuery`] is a subscription to a circuit that the [`Runtime`](super::Runtime)
//! keeps, shared with every view and live query that asks the same question with the
//! same access. The runtime's passes leave events in the subscription's queue, and
//! [`LiveQuery::next`] or [`LiveQuery::recv`] takes them out. The rows of an event are
//! decoded once per pass and shared by every subscriber.

use super::compile::Kind;
use super::ops::moves::{self, Diff, Run};
use oxrdf::Term;
use parking_lot::{Condvar, Mutex, MutexGuard};
use sparkles_budget::MemoryLease;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// A row of a live query's result with its multiplicity in an event.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LiveRow {
    /// the row's terms in the order of the query's columns (`None`: unbound)
    pub terms: Vec<Option<Term>>,
    /// how many times the row was added or removed
    pub count: u64,
    /// The row's position in an ordered window's result, 0 for the first row (spec F13
    /// §4.4), and `None` for a query without `ORDER BY`. The copies of a row
    /// with a count above 1 stand at the consecutive positions from it. A removed row
    /// has its position before the change and an added row its position after it, and
    /// the rows that stay keep their relative order, so removing the removed rows and
    /// then inserting the added ones in ascending position gives the new result.
    pub position: Option<u64>,
}

/// An event of a live query.
#[derive(Clone, Debug)]
pub enum LiveEvent {
    /// The whole result at `commit`. `reset` is set when it replaces a copy the
    /// subscriber already holds, after a change the runtime could not follow
    /// commit by commit. An ASK query's result is `value`.
    Snapshot {
        commit: u64,
        vars: Arc<[String]>,
        rows: Arc<[LiveRow]>,
        value: Option<bool>,
        reset: bool,
    },
    /// The change of the result from commit `from` to commit `commit`.
    Diff {
        commit: u64,
        from: u64,
        removed: Arc<[LiveRow]>,
        added: Arc<[LiveRow]>,
    },
    /// An ASK query's value changed between commit `from` and commit `commit`.
    Value { commit: u64, from: u64, value: bool },
    /// The subscription ended with this error (`over-budget`, `pass-timeout`,
    /// `view-failed`, `forbidden`).
    Error { code: String, message: String },
}

impl LiveEvent {
    /// The commit the event brings the subscriber to.
    pub fn commit(&self) -> Option<u64> {
        match self {
            LiveEvent::Snapshot { commit, .. }
            | LiveEvent::Diff { commit, .. }
            | LiveEvent::Value { commit, .. } => Some(*commit),
            LiveEvent::Error { .. } => None,
        }
    }

    /// Whether the event's rows carry positions, which an ordered query's do.
    pub fn positioned(&self) -> bool {
        let any = |rows: &[LiveRow]| rows.iter().any(|r| r.position.is_some());
        match self {
            LiveEvent::Snapshot { rows, .. } => any(rows),
            LiveEvent::Diff { removed, added, .. } => any(removed) || any(added),
            _ => false,
        }
    }

    /// The rows the event carries, for queue bounds.
    fn rows(&self) -> usize {
        match self {
            LiveEvent::Snapshot { rows, .. } => rows.len(),
            LiveEvent::Diff { removed, added, .. } => removed.len() + added.len(),
            _ => 1,
        }
    }

    /// One event with the effect of `self` followed by `next` (spec F13 §2.3,
    /// `coalesceMs`), or `None` when they do not merge (an error, or a change that does
    /// not follow on).
    pub fn merge(&self, next: &LiveEvent) -> Option<LiveEvent> {
        if self.positioned() || next.positioned() {
            return Some(self.compose_positioned(next)?.build());
        }
        match (self, next) {
            (
                LiveEvent::Diff {
                    from,
                    commit,
                    removed,
                    added,
                },
                LiveEvent::Diff {
                    from: f2,
                    commit: c2,
                    removed: r2,
                    added: a2,
                },
            ) if commit == f2 => {
                let mut net: rustc_hash::FxHashMap<&Vec<Option<Term>>, i64> = Default::default();
                let mut order: Vec<&Vec<Option<Term>>> = Vec::new();
                for (rows, sign) in [(removed, -1i64), (added, 1), (r2, -1), (a2, 1)] {
                    for r in rows.iter() {
                        let n = net.entry(&r.terms).or_insert_with(|| {
                            order.push(&r.terms);
                            0
                        });
                        *n += sign * r.count as i64;
                    }
                }
                let (mut rem, mut add) = (Vec::new(), Vec::new());
                for terms in order {
                    let n = net[terms];
                    let row = LiveRow {
                        terms: terms.clone(),
                        count: n.unsigned_abs(),
                        position: None,
                    };
                    match n.cmp(&0) {
                        std::cmp::Ordering::Less => rem.push(row),
                        std::cmp::Ordering::Greater => add.push(row),
                        std::cmp::Ordering::Equal => {}
                    }
                }
                Some(LiveEvent::Diff {
                    commit: *c2,
                    from: *from,
                    removed: rem.into(),
                    added: add.into(),
                })
            }
            (
                LiveEvent::Value { from, commit, .. },
                LiveEvent::Value {
                    from: f2,
                    commit: c2,
                    value,
                },
            ) if commit == f2 => Some(LiveEvent::Value {
                commit: *c2,
                from: *from,
                value: *value,
            }),
            (
                LiveEvent::Snapshot {
                    vars, value: None, ..
                },
                LiveEvent::Diff { .. },
            ) => {
                let LiveEvent::Snapshot {
                    commit,
                    rows,
                    reset,
                    ..
                } = self
                else {
                    unreachable!()
                };
                let as_diff = LiveEvent::Diff {
                    commit: *commit,
                    from: *commit,
                    removed: Arc::from(Vec::new()),
                    added: rows.clone(),
                };
                match as_diff.merge(next)? {
                    LiveEvent::Diff {
                        commit,
                        added,
                        removed,
                        ..
                    } if removed.is_empty() => Some(LiveEvent::Snapshot {
                        commit,
                        vars: vars.clone(),
                        rows: added,
                        value: None,
                        reset: *reset,
                    }),
                    _ => None,
                }
            }
            (
                LiveEvent::Snapshot {
                    vars,
                    value: Some(_),
                    reset,
                    ..
                },
                LiveEvent::Value { commit, value, .. },
            ) => Some(LiveEvent::Snapshot {
                commit: *commit,
                vars: vars.clone(),
                rows: Arc::from(Vec::new()),
                value: Some(*value),
                reset: *reset,
            }),
            _ => None,
        }
    }
}

/// The scratch for each row of two positioned events while they are composed: a run of 24
/// bytes in at most sixteen places.
const COMPOSE_ROW_BYTES: u64 = 384;

/// A positioned diff's rows by reference.
type RowDiff<'a> = Diff<&'a Vec<Option<Term>>>;

/// The rows of a diff event as runs, or `None` when one has no position.
fn runs<'a>(removed: &'a [LiveRow], added: &'a [LiveRow]) -> Option<RowDiff<'a>> {
    let side = |rows: &'a [LiveRow]| {
        rows.iter()
            .map(|r| {
                Some(Run {
                    pos: r.position?,
                    count: r.count,
                    row: &r.terms,
                })
            })
            .collect::<Option<Vec<_>>>()
    };
    Some(Diff {
        removed: side(removed)?,
        added: side(added)?,
    })
}

fn positioned_rows(runs: &[Run<&Vec<Option<Term>>>]) -> Arc<[LiveRow]> {
    runs.iter()
        .map(|r| LiveRow {
            terms: r.row.clone(),
            count: r.count,
            position: Some(r.pos),
        })
        .collect()
}

/// The event that two events with positions amount to, with their rows by reference.
/// A row whose run the second event splits appears more than once, so the event can take
/// more memory than the two.
enum Composed<'a> {
    Diff {
        commit: u64,
        from: u64,
        net: RowDiff<'a>,
    },
    Snapshot {
        commit: u64,
        vars: &'a Arc<[String]>,
        rows: Vec<Run<&'a Vec<Option<Term>>>>,
        reset: bool,
    },
}

impl Composed<'_> {
    /// The [`row_bytes`](LiveEvent::row_bytes) of the event before its rows are copied.
    fn row_bytes(&self) -> u64 {
        let sum = |runs: &[Run<&Vec<Option<Term>>>]| {
            runs.iter()
                .map(|r| size_of::<LiveRow>() as u64 + crate::circuit::decoded_row_bytes(r.row))
                .fold(0, u64::saturating_add)
        };
        match self {
            Composed::Diff { net, .. } => sum(&net.removed).saturating_add(sum(&net.added)),
            Composed::Snapshot { rows, .. } => sum(rows),
        }
    }

    fn build(&self) -> LiveEvent {
        match self {
            Composed::Diff { commit, from, net } => LiveEvent::Diff {
                commit: *commit,
                from: *from,
                removed: positioned_rows(&net.removed),
                added: positioned_rows(&net.added),
            },
            Composed::Snapshot {
                commit,
                vars,
                rows,
                reset,
            } => LiveEvent::Snapshot {
                commit: *commit,
                vars: (*vars).clone(),
                rows: positioned_rows(rows),
                value: None,
                reset: *reset,
            },
        }
    }
}

impl LiveEvent {
    /// [`merge`](Self::merge) for rows with positions: the positioned diff that two
    /// consecutive ones amount to, or the ordered result after a diff.
    fn compose_positioned<'a>(&'a self, next: &'a LiveEvent) -> Option<Composed<'a>> {
        let LiveEvent::Diff {
            from: f2,
            commit: c2,
            removed: r2,
            added: a2,
        } = next
        else {
            return None;
        };
        let second = runs(r2, a2)?;
        match self {
            LiveEvent::Diff {
                from,
                commit,
                removed,
                added,
            } if commit == f2 => Some(Composed::Diff {
                commit: *c2,
                from: *from,
                net: moves::compose(&runs(removed, added)?, &second),
            }),
            LiveEvent::Snapshot {
                commit,
                vars,
                rows,
                value: None,
                reset,
            } if commit == f2 => {
                let old: Vec<_> = rows.iter().map(|r| (&r.terms, r.count)).collect();
                let mut at = 0;
                let rows = moves::apply(&old, &second)?
                    .into_iter()
                    .map(|(row, count)| {
                        let pos = at;
                        at += count;
                        Run { pos, count, row }
                    })
                    .collect();
                Some(Composed::Snapshot {
                    commit: *c2,
                    vars,
                    rows,
                    reset: *reset,
                })
            }
            _ => None,
        }
    }

    /// The bytes of the event's decoded rows.
    #[cfg(test)]
    fn row_bytes(&self) -> u64 {
        let sum = |rows: &[LiveRow]| {
            std::mem::size_of_val(rows) as u64
                + rows
                    .iter()
                    .map(|r| crate::circuit::decoded_row_bytes(&r.terms))
                    .sum::<u64>()
        };
        match self {
            LiveEvent::Snapshot { rows, .. } => sum(rows),
            LiveEvent::Diff { removed, added, .. } => sum(removed) + sum(added),
            _ => 0,
        }
    }
}

/// How a live query starts.
#[derive(Clone, Debug, Default)]
pub struct LiveOptions {
    /// resume after this commit (`Last-Event-ID`): the first event is the change from
    /// it to the circuit's commit when the runtime can compute it, and a `reset`
    /// otherwise
    pub after: Option<u64>,
    /// The order that the rows held at `after` are in, from [`LiveQuery::order`]. An
    /// ordered query resumes with a positioned diff only in the same order, since rows
    /// that `ORDER BY` does not tell apart may stand otherwise after a restart.
    pub order: Option<u64>,
    /// the budget of the circuit and the decoded event queue (the runtime's default when `None`)
    pub max_memory_bytes: Option<u64>,
    /// the principal the per-principal limit counts against
    pub principal: Option<String>,
}

/// The most rows a subscription's queue holds before its events are replaced by a
/// `reset` taken when the subscriber reads again.
pub(crate) const QUEUE_ROWS: usize = if cfg!(test) { 1_000 } else { 1_000_000 };

/// The charge shared by all queues receiving the same event.
pub(crate) struct QueuedLease {
    bytes: u64,
    _parent: Option<MemoryLease>,
}

impl QueuedLease {
    pub(crate) fn new(bytes: u64, parent: Option<MemoryLease>) -> Option<Arc<Self>> {
        (bytes > 0).then(|| {
            Arc::new(Self {
                bytes,
                _parent: parent,
            })
        })
    }
}

/// Support-aware evidence configuration stamp (`managed_generation`, `evidence_key`)
/// observed when a live event was produced.
#[derive(Clone, Debug)]
pub(crate) struct EvidenceStamp {
    pub(crate) managed_gen: u64,
    pub(crate) key: Option<String>,
    /// the order an ordered result's rows were in, which says nothing about evidence
    pub(crate) order: Option<u64>,
}

impl PartialEq for EvidenceStamp {
    fn eq(&self, o: &Self) -> bool {
        self.managed_gen == o.managed_gen && self.key == o.key
    }
}

impl Eq for EvidenceStamp {}

/// One queued live event paired with the detached pool lease covering its decoded rows.
///
/// `event` is declared before `lease` so `Arc<[LiveRow]>` payloads drop strictly before
/// parent credit returns to the pool.
#[doc(hidden)]
pub struct QueuedEvent {
    pub event: LiveEvent,
    pub(crate) pinned: Option<Pinned>,
    pub(crate) stamp: Option<EvidenceStamp>,
    /// the order of the rows an ordered query's subscriber holds after the event
    pub order: Option<u64>,
    lease: Option<Arc<QueuedLease>>,
}

impl QueuedEvent {
    pub(crate) fn new(event: LiveEvent, lease: Option<Arc<QueuedLease>>) -> Self {
        Self {
            event,
            pinned: None,
            stamp: None,
            order: None,
            lease,
        }
    }

    pub(crate) fn stamped(
        event: LiveEvent,
        lease: Option<Arc<QueuedLease>>,
        stamp: Option<EvidenceStamp>,
    ) -> Self {
        Self {
            event,
            pinned: None,
            order: stamp.as_ref().and_then(|s| s.order),
            stamp,
            lease,
        }
    }
}

pub(crate) struct Pinned {
    pub(crate) version: Arc<sparkles_core::sparql::viewsvc::ViewVersion>,
    pub(crate) ordered: bool,
    pub(crate) budget: crate::budget::ViewBudget,
    pub(crate) next: usize,
    pub(crate) position: u64,
}

impl QueuedEvent {
    #[doc(hidden)]
    pub fn error(code: &str, message: &str) -> Self {
        Self::new(
            LiveEvent::Error {
                code: code.into(),
                message: message.into(),
            },
            None,
        )
    }

    /// Visit a pinned snapshot one decoded row at a time. A row the encoder
    /// declines stays at the same position for the following page.
    #[doc(hidden)]
    pub fn visit_page(
        &mut self,
        limit: usize,
        mut accept: impl FnMut(&LiveRow) -> bool,
    ) -> sparkles_core::Result<Option<bool>> {
        let Some(p) = &mut self.pinned else {
            return Ok(None);
        };
        let v = &p.version;
        let mut scratch = p.budget.scratch_lease();
        for _ in 0..limit {
            if p.next == v.table.len() {
                break;
            }
            let (ids, weight) = v.table.row(p.next);
            scratch.try_set((ids.len() * size_of::<Option<Term>>()) as u64)?;
            // This private budget runs outside the circuit lock. Return
            // the previous row's detached credit before decoding the next.
            drop(p.budget.drain_retired());
            let mut terms = Vec::with_capacity(ids.len());
            for &id in ids {
                terms.push(v.terms.term_budgeted(&v.snap, id, &mut scratch)?);
            }
            let count = weight.unsigned_abs();
            if !accept(&LiveRow {
                terms,
                count,
                position: p.ordered.then_some(p.position),
            }) {
                break;
            }
            p.next += 1;
            p.position += count;
        }
        drop(scratch);
        drop(p.budget.drain_retired());
        Ok(Some(p.next < v.table.len()))
    }
}

#[derive(Default)]
struct Queue {
    initial: bool,
    events: VecDeque<QueuedEvent>,
    rows: usize,
    bytes: u64,
    /// the queue overflowed: the next read takes a fresh `reset`
    overflow: bool,
    closed: bool,
}

/// What a pass and a subscriber share.
pub(crate) struct Shared {
    pub(crate) paged: bool,
    pub(crate) pool: Option<Arc<sparkles_core::sparql::pool::QueryPool>>,
    byte_limit: u64,
    restricted: bool,
    managed: Option<sparkles_core::view_contract::bridge::LiveEvidenceGuard>,
    queue: Mutex<Queue>,
    cv: Condvar,
    notify: tokio::sync::Notify,
}

impl Shared {
    pub(crate) fn new(
        byte_limit: u64,
        restricted: bool,
        managed: Option<sparkles_core::view_contract::bridge::LiveEvidenceGuard>,
    ) -> Self {
        Self {
            paged: false,
            pool: None,
            byte_limit,
            restricted,
            managed,
            queue: Mutex::default(),
            cv: Condvar::new(),
            notify: tokio::sync::Notify::new(),
        }
    }

    /// Whether a queued data event's evidence stamp still matches the live family
    /// registry (and the registry is not unavailable). Always true for unrestricted
    /// subscriptions or unstamped events (such as terminal errors).
    pub(crate) fn stamp_current(&self, stamp: &Option<EvidenceStamp>) -> bool {
        if !self.restricted {
            return true;
        }
        let Some(managed) = &self.managed else {
            return true;
        };
        let Some(expected) = stamp else {
            return true;
        };
        managed.matches(expected.managed_gen, &expected.key)
    }

    pub(crate) fn defer_snapshot(&self, initial: bool) {
        let mut q = self.queue.lock();
        q.initial = initial;
        q.overflow = true;
    }

    pub(crate) fn byte_limit(&self) -> u64 {
        self.byte_limit
    }

    /// Whether this subscriber is open, not already overflowed, and has room for `rows`
    /// more queued rows without overflowing `QUEUE_ROWS`.
    pub(crate) fn can_accept_rows(&self, rows: usize) -> bool {
        let q = self.queue.lock();
        !q.closed && !q.overflow && q.rows.saturating_add(rows) <= QUEUE_ROWS
    }

    /// Mark an open, non-overflowed subscriber as overflowed without materializing a
    /// new event, returning any displaced queued events to drop outside locks.
    pub(crate) fn mark_overflow(&self) -> Vec<QueuedEvent> {
        let mut q = self.queue.lock();
        if q.closed || q.overflow {
            return Vec::new();
        }
        let displaced: Vec<QueuedEvent> = q.events.drain(..).collect();
        q.rows = 0;
        q.bytes = 0;
        q.overflow = true;
        drop(q);
        self.cv.notify_all();
        self.notify.notify_one();
        displaced
    }

    pub(crate) fn push_leased(
        &self,
        e: LiveEvent,
        lease: Option<Arc<QueuedLease>>,
        stamp: Option<EvidenceStamp>,
    ) -> Vec<QueuedEvent> {
        let mut q = self.queue.lock();
        if q.closed {
            return vec![QueuedEvent::stamped(e, lease, stamp)];
        }
        let mut displaced = Vec::new();
        let end = matches!(e, LiveEvent::Error { .. });
        let stamp = if end { None } else { stamp };
        if !q.overflow || end {
            let next_rows = q.rows.saturating_add(e.rows());
            let next_bytes = q
                .bytes
                .saturating_add(lease.as_ref().map_or(0, |l| l.bytes));
            if (next_rows > QUEUE_ROWS || next_bytes > self.byte_limit) && !end {
                displaced.extend(q.events.drain(..));
                displaced.push(QueuedEvent::stamped(e, lease, stamp));
                q.rows = 0;
                q.bytes = 0;
                q.overflow = true;
            } else {
                q.rows = next_rows;
                q.bytes = next_bytes;
                q.events.push_back(QueuedEvent::stamped(e, lease, stamp));
            }
        } else {
            displaced.push(QueuedEvent::stamped(e, lease, stamp));
        }
        if end {
            q.closed = true;
        }
        drop(q);
        self.cv.notify_all();
        self.notify.notify_one();
        displaced
    }

    /// Replace all queued data events with `e` (a fresh `reset` or terminal `Error`),
    /// returning displaced events to drop outside locks so a subscriber cannot observe
    /// superseded pre-change events ahead of the replacement.
    pub(crate) fn replace_leased(
        &self,
        e: LiveEvent,
        lease: Option<Arc<QueuedLease>>,
        stamp: Option<EvidenceStamp>,
    ) -> Vec<QueuedEvent> {
        let mut q = self.queue.lock();
        if q.closed {
            return vec![QueuedEvent::stamped(e, lease, stamp)];
        }
        let mut displaced: Vec<QueuedEvent> = q.events.drain(..).collect();
        q.rows = 0;
        q.bytes = 0;
        q.overflow = false;
        let end = matches!(e, LiveEvent::Error { .. });
        let stamp = if end { None } else { stamp };
        let rows = e.rows();
        let bytes = lease.as_ref().map_or(0, |l| l.bytes);
        if (rows > QUEUE_ROWS || bytes > self.byte_limit) && !end {
            displaced.push(QueuedEvent::stamped(e, lease, stamp));
            q.overflow = true;
        } else {
            q.rows = rows;
            q.bytes = bytes;
            q.events.push_back(QueuedEvent::stamped(e, lease, stamp));
        }
        if end {
            q.closed = true;
        }
        drop(q);
        self.cv.notify_all();
        self.notify.notify_one();
        displaced
    }

    /// End the stream and take its data events. A terminal error can still be read
    /// after runtime shutdown, and it carries no event lease.
    pub(crate) fn close(&self, keep_error: bool) -> VecDeque<QueuedEvent> {
        let mut q = self.queue.lock();
        q.closed = true;
        let mut drained = std::mem::take(&mut q.events);
        q.rows = 0;
        q.bytes = 0;
        q.overflow = false;
        if keep_error
            && drained
                .back()
                .is_some_and(|e| matches!(e.event, LiveEvent::Error { .. }))
        {
            q.events.push_back(drained.pop_back().unwrap());
            q.rows = 1;
        }
        drop(q);
        self.wake_all();
        drained
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.queue.lock().closed
    }

    /// Wake every waiting reader, blocking or asynchronous, and the next one to wait.
    fn wake_all(&self) {
        self.cv.notify_all();
        self.notify.notify_waiters();
        self.notify.notify_one();
    }
}

/// Shared admission for the datasets of one server. The counters stay with
/// their subscribers even when a dataset closes or installs new options.
#[derive(Clone, Default)]
pub struct LiveAdmission(Arc<Mutex<Counts>>);

impl std::fmt::Debug for LiveAdmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveAdmission").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Counts {
    total: usize,
    by_principal: rustc_hash::FxHashMap<String, usize>,
}

pub(crate) struct Count {
    admission: LiveAdmission,
    local: Arc<AtomicUsize>,
    principal: Option<String>,
}

impl LiveAdmission {
    pub(crate) fn admit(
        &self,
        local: &Arc<AtomicUsize>,
        principal: Option<&str>,
        total: usize,
        per_principal: usize,
    ) -> sparkles_core::Result<Count> {
        let mut counts = self.0.lock();
        if counts.total >= total {
            return Err(crate::error(
                "too-many-live-queries",
                format!("the server runs its limit of {total} live queries"),
            ));
        }
        if let Some(p) = principal {
            if counts.by_principal.get(p).copied().unwrap_or(0) >= per_principal {
                return Err(crate::error(
                    "too-many-live-queries",
                    format!("{p} runs its limit of {per_principal} live queries"),
                ));
            }
            *counts.by_principal.entry(p.to_owned()).or_default() += 1;
        }
        counts.total += 1;
        local.fetch_add(1, Ordering::AcqRel);
        Ok(Count {
            admission: self.clone(),
            local: local.clone(),
            principal: principal.map(str::to_owned),
        })
    }
}

impl Drop for Count {
    fn drop(&mut self) {
        let mut counts = self.admission.0.lock();
        self.local.fetch_sub(1, Ordering::AcqRel);
        counts.total -= 1;
        if let Some(p) = &self.principal {
            let n = counts.by_principal.get_mut(p).expect("admitted principal");
            *n -= 1;
            if *n == 0 {
                counts.by_principal.remove(p);
            }
        }
    }
}

/// A live query. Dropping it ends the subscription.
pub struct LiveQuery {
    pub(crate) shared: Arc<Shared>,
    pub(crate) slot: Arc<super::runtime::Cell>,
    pub(crate) kind: Kind,
    pub(crate) vars: Arc<[String]>,
    /// the order of the rows of the latest event taken
    pub(crate) order: Mutex<Option<u64>>,
    pub(crate) _count: Count,
}

impl std::fmt::Debug for LiveQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveQuery")
            .field("kind", &self.kind)
            .field("vars", &self.vars)
            .finish()
    }
}

impl LiveQuery {
    /// SELECT, ASK or CONSTRUCT.
    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The names of the result's columns (`subject`, `predicate` and `object` for
    /// CONSTRUCT, none for ASK).
    pub fn vars(&self) -> &[String] {
        &self.vars
    }

    /// The name of the order that an ordered query's rows are in after the latest event
    /// taken, to resume with [`LiveOptions::order`]. `None` for other queries.
    pub fn order(&self) -> Option<u64> {
        *self.order.lock()
    }

    fn deliver(&self, e: QueuedEvent) -> LiveEvent {
        if e.event.commit().is_some() {
            *self.order.lock() = e.order;
        }
        e.event
    }

    fn take(&self, q: &mut MutexGuard<'_, Queue>) -> Option<QueuedEvent> {
        loop {
            if q.overflow {
                // passes hold the circuit's lock while they queue events, so the queue's
                // lock is let go and taken again after the circuit's
                let e = MutexGuard::unlocked(q, || {
                    #[cfg(test)]
                    take_hook(TakeHookPhase::OverflowRecheckStart);
                    let mut displaced = Vec::new();
                    let (out, retired) = {
                        let mut slot = self.slot.state.lock();
                        let mut q = self.shared.queue.lock();
                        if !q.overflow {
                            (None, Vec::new())
                        } else {
                            q.overflow = false;
                            q.rows = 0;
                            q.bytes = 0;
                            // the reset covers the data events, but not an error that ends the stream
                            let mut kept = VecDeque::new();
                            for ev in q.events.drain(..) {
                                if matches!(ev.event, LiveEvent::Error { .. }) {
                                    kept.push_back(ev);
                                } else {
                                    displaced.push(ev);
                                }
                            }
                            q.events = kept;
                            let (mut event, mut retired) = slot.resync_budgeted(&self.shared);
                            if std::mem::take(&mut q.initial)
                                && let LiveEvent::Snapshot { reset, .. } = &mut event.event
                            {
                                *reset = false;
                            }
                            if !matches!(event.event, LiveEvent::Error { .. })
                                && !self.shared.stamp_current(&event.stamp)
                            {
                                displaced.push(event);
                                retired.extend(slot.detach_sub(&self.shared));
                                event = QueuedEvent::new(
                                    LiveEvent::Error {
                                        code: "access-changed".into(),
                                        message: "the evidence configuration changed; reconnect to read under the new rules".into(),
                                    },
                                    None,
                                );
                            }
                            if matches!(event.event, LiveEvent::Error { .. }) {
                                q.closed = true;
                            }
                            (Some(event), retired)
                        }
                    };
                    drop(displaced);
                    drop(retired);
                    #[cfg(test)]
                    if out.is_none() {
                        take_hook(TakeHookPhase::OverflowRecheckNoneBeforeRelock);
                    }
                    out
                });
                if e.is_some() {
                    return e;
                }
                continue;
            }
            // Consumption-time evidence check: a restricted subscriber must never pop a
            // queued data event produced under a superseded managed/evidence state.
            if let Some(front) = q.events.front()
                && !matches!(front.event, LiveEvent::Error { .. })
                && !self.shared.stamp_current(&front.stamp)
            {
                let e = MutexGuard::unlocked(q, || {
                    #[cfg(test)]
                    take_hook(TakeHookPhase::StaleRecheckStart);
                    let mut displaced = Vec::new();
                    let (out, retired) = {
                        let mut slot = self.slot.state.lock();
                        let mut q = self.shared.queue.lock();
                        if q.overflow {
                            (None, Vec::new())
                        } else if let Some(front) = q.events.front() {
                            if matches!(front.event, LiveEvent::Error { .. })
                                || self.shared.stamp_current(&front.stamp)
                            {
                                let ev = q.events.pop_front().unwrap();
                                q.rows = q.rows.saturating_sub(ev.event.rows());
                                q.bytes = q
                                    .bytes
                                    .saturating_sub(ev.lease.as_ref().map_or(0, |l| l.bytes));
                                (Some(ev), Vec::new())
                            } else {
                                q.rows = 0;
                                q.bytes = 0;
                                q.overflow = false;
                                q.closed = true;
                                displaced.extend(q.events.drain(..));
                                let retired = slot.detach_sub(&self.shared);
                                (
                                    Some(QueuedEvent::new(
                                        LiveEvent::Error {
                                            code: "access-changed".into(),
                                            message: "the evidence configuration changed; reconnect to read under the new rules".into(),
                                        },
                                        None,
                                    )),
                                    retired,
                                )
                            }
                        } else {
                            (None, Vec::new())
                        }
                    };
                    drop(displaced);
                    drop(retired);
                    #[cfg(test)]
                    if out.is_none() {
                        take_hook(TakeHookPhase::StaleRecheckNoneBeforeRelock);
                    }
                    out
                });
                if e.is_some() {
                    return e;
                }
                continue;
            }
            let e = q.events.pop_front()?;
            q.rows = q.rows.saturating_sub(e.event.rows());
            q.bytes = q
                .bytes
                .saturating_sub(e.lease.as_ref().map_or(0, |l| l.bytes));
            return Some(e);
        }
    }

    /// The next event, waiting until there is one. `None` once the subscription has
    /// ended (after an `error` event, or when the runtime closed it).
    pub fn next(&self) -> Option<LiveEvent> {
        self.next_until(None)
    }

    /// [`next`](Self::next), waiting at most `timeout`: `None` when it passes or the
    /// subscription has ended ([`is_closed`](Self::is_closed) tells which).
    pub fn next_timeout(&self, timeout: Duration) -> Option<LiveEvent> {
        self.next_until(Some(Instant::now() + timeout))
    }

    fn next_until(&self, until: Option<Instant>) -> Option<LiveEvent> {
        let mut q = self.shared.queue.lock();
        loop {
            if let Some(e) = self.take(&mut q) {
                drop(q);
                return Some(self.deliver(e));
            }
            if q.closed {
                return None;
            }
            match until {
                None => self.shared.cv.wait(&mut q),
                Some(t) => {
                    if self.shared.cv.wait_until(&mut q, t).timed_out() {
                        let out = self.take(&mut q);
                        drop(q);
                        return out.map(|e| self.deliver(e));
                    }
                }
            }
        }
    }

    /// The next event if one is waiting.
    pub fn try_next(&self) -> Option<LiveEvent> {
        let mut q = self.shared.queue.lock();
        let out = self.take(&mut q);
        drop(q);
        out.map(|e| self.deliver(e))
    }

    /// The next event, awaiting it. `None` once the subscription has ended.
    pub async fn recv(&self) -> Option<LiveEvent> {
        self.recv_leased().await.map(|e| self.deliver(e))
    }

    /// Retain the queue's decoded grant until delivery completes.
    #[doc(hidden)]
    pub async fn recv_leased(&self) -> Option<QueuedEvent> {
        loop {
            // registered before the queue is read, so that a wake in between is kept
            let mut notified = std::pin::pin!(self.shared.notify.notified());
            notified.as_mut().enable();
            {
                let mut q = self.shared.queue.lock();
                if let Some(e) = self.take(&mut q) {
                    drop(q);
                    return Some(e);
                }
                if q.closed {
                    return None;
                }
            }
            notified.await;
        }
    }

    /// Discard incomplete changes and resynchronize on the next read.
    #[doc(hidden)]
    pub fn request_reset(&self) {
        drop(self.shared.mark_overflow());
    }

    /// Merge two consecutive events, or return `None` when they do not merge or when the
    /// subscription's budget or the pool has no room for the merged copy beside its
    /// scratch. The room is reserved before any row is copied.
    #[doc(hidden)]
    pub fn merge_leased(&self, a: &QueuedEvent, b: &QueuedEvent) -> Option<QueuedEvent> {
        if a.pinned.is_some() || b.pinned.is_some() {
            return None;
        }
        let rows = (a.event.rows() + b.event.rows()) as u64;
        let reserve = |bytes: u64| {
            if bytes > self.shared.byte_limit {
                return None;
            }
            let parent = self.shared.pool.as_ref().map(|p| p.work_parent());
            parent.map(|p| p.reserve(bytes)).transpose().ok()
        };
        let (event, bytes, mut credit, scratch);
        if a.event.positioned() || b.event.positioned() {
            // The runs hold their rows by reference. Composing them keeps a few lists,
            // which can grow to twice their length.
            scratch = rows.checked_mul(COMPOSE_ROW_BYTES)?;
            credit = reserve(scratch)?;
            let composed = a.event.compose_positioned(&b.event)?;
            bytes = composed.row_bytes();
            if scratch.checked_add(bytes)? > self.shared.byte_limit {
                return None;
            }
            if let Some(c) = &mut credit {
                c.try_grow(bytes).ok()?;
            }
            event = composed.build();
        } else {
            let size = |e: &QueuedEvent| e.lease.as_ref().map_or(0, |l| l.bytes);
            bytes = size(a).checked_add(size(b))?;
            scratch = rows.checked_mul(192)?;
            credit = reserve(bytes.checked_add(scratch)?)?;
            event = a.event.merge(&b.event)?;
        }
        if let Some(c) = &mut credit {
            c.shrink(scratch).ok()?;
        }
        let mut merged = QueuedEvent::new(event, QueuedLease::new(bytes, credit));
        merged.order = b.order;
        Some(merged)
    }

    /// End the subscription and wake every thread waiting for its next event.
    /// Events still queued are dropped.
    pub fn close(&self) {
        drop(self.shared.close(false));
    }

    /// Whether the subscription has ended and its queue is empty.
    pub fn is_closed(&self) -> bool {
        let q = self.shared.queue.lock();
        q.closed && q.events.is_empty() && !q.overflow
    }
}

impl Drop for LiveQuery {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TakeHookPhase {
    OverflowRecheckStart,
    OverflowRecheckNoneBeforeRelock,
    StaleRecheckStart,
    StaleRecheckNoneBeforeRelock,
}

#[cfg(test)]
type TakeHookFn = Box<dyn FnMut(TakeHookPhase) + 'static>;

#[cfg(test)]
thread_local! {
    static TAKE_HOOK: std::cell::RefCell<Option<TakeHookFn>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn take_hook(phase: TakeHookPhase) {
    TAKE_HOOK.with(|slot| {
        if let Some(cb) = slot.borrow_mut().as_mut() {
            cb(phase);
        }
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{LiveOptions, Runtime, RuntimeOptions};
    use sparkles_core::access::{GraphAccess, GraphRule, Graphs, Preparation};
    use sparkles_core::evidence::{ClaimKind, ConflictMode, Policy, Settings};
    use sparkles_core::managed::{OwnerEntry, OwnerKind};
    use sparkles_core::store::{Store, StoreOptions};
    use sparkles_core::task::Control;

    struct TakeHookGuard;

    impl Drop for TakeHookGuard {
        fn drop(&mut self) {
            TAKE_HOOK.with(|slot| {
                *slot.borrow_mut() = None;
            });
        }
    }

    fn set_take_hook(cb: impl FnMut(TakeHookPhase) + 'static) -> TakeHookGuard {
        TAKE_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(cb));
        });
        TakeHookGuard
    }

    /// Merging diffs with positions copies a row once for each run that the second diff
    /// splits it into. The merge is refused before the copies are made when they pass the
    /// subscription's budget or the pool, and otherwise charged for what they take.
    #[test]
    fn a_positioned_merge_is_admitted_by_what_it_makes() {
        let huge = 100_000;
        let row = |text: String, position, count| LiveRow {
            terms: vec![Some(oxrdf::Literal::new_simple_literal(text).into())],
            count,
            position: Some(position),
        };
        let queued = |event: LiveEvent| {
            let bytes = event.row_bytes();
            QueuedEvent::new(event, QueuedLease::new(bytes, None))
        };
        let first = |diff: bool| {
            let rows: Arc<[LiveRow]> = Arc::from(vec![row("x".repeat(huge), 0, 10)]);
            queued(if diff {
                LiveEvent::Diff {
                    commit: 2,
                    from: 1,
                    removed: Arc::from(Vec::new()),
                    added: rows,
                }
            } else {
                LiveEvent::Snapshot {
                    commit: 2,
                    vars: Arc::from(vec!["v".to_string()]),
                    rows,
                    value: None,
                    reset: false,
                }
            })
        };
        // four rows between the copies of the first, which leave five runs of it
        let next = queued(LiveEvent::Diff {
            commit: 3,
            from: 2,
            removed: Arc::from(Vec::new()),
            added: (0..4).map(|i| row(format!("{i}"), 3 * i + 2, 1)).collect(),
        });
        let s = Store::in_memory(StoreOptions::default());
        let pool = sparkles_core::sparql::pool::QueryPool::new(16 << 20);
        let rt = Runtime::open_with_pool(
            None,
            s.dataset_id(),
            RuntimeOptions::default(),
            Some(pool.clone()),
        );
        rt.set_host(Arc::new(crate::runtime::OpenHost));
        let live = |max: u64| {
            let o = LiveOptions {
                max_memory_bytes: Some(max),
                ..Default::default()
            };
            rt.live(&s, "SELECT ?v WHERE { ?s ?p ?v } ORDER BY ?v", None, &o)
                .unwrap()
        };
        for diff in [true, false] {
            let first = first(diff);
            let whole = first.event.merge(&next.event).expect("consecutive");
            let bytes = whole.row_bytes();
            assert!(bytes > 5 * huge as u64);
            let scratch = 5 * COMPOSE_ROW_BYTES;
            assert!(
                live(bytes + scratch - 1)
                    .merge_leased(&first, &next)
                    .is_none()
            );
            let fits = live(bytes + scratch);
            let before = pool.granted();
            let merged = fits.merge_leased(&first, &next).expect("it fits");
            assert_eq!(format!("{:?}", merged.event), format!("{whole:?}"));
            assert_eq!(merged.lease.as_ref().unwrap().bytes, bytes);
            assert_eq!(pool.granted(), before + bytes, "the scratch is returned");
            drop(merged);
            assert_eq!(pool.granted(), before);
            // the pool refuses it as well
            let filler = pool
                .work_parent()
                .reserve(pool.capacity() - before - bytes)
                .unwrap();
            assert!(fits.merge_leased(&first, &next).is_none());
            assert_eq!(pool.granted(), before + filler.bytes());
        }
    }

    pub(crate) fn enable_evidence_policy(store: &Store, output_iri: &str) {
        let settings = Settings {
            enabled: true,
            source_records: vec!["urn:ev:sources".to_string()],
            proposals: vec!["urn:ev:proposals".to_string()],
            decisions: vec!["urn:ev:decisions".to_string()],
            supports: vec!["urn:ev:supports".to_string()],
            projections: vec![output_iri.to_string()],
            policies: [(
                "p".to_string(),
                Policy {
                    version: 1,
                    admitted_kinds: vec![ClaimKind::Reported],
                    required_scope: Vec::new(),
                    conflicts: ConflictMode::AdmitLabelled,
                    boundary: vec!["urn:ev:sources".to_string(), "urn:ev:proposals".to_string()],
                    decisions: "urn:ev:decisions".to_string(),
                    supports: "urn:ev:supports".to_string(),
                    output: output_iri.to_string(),
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let canonical = settings.canonical(&Control::none()).unwrap();
        let bytes = canonical.bytes().to_vec();
        store
            .enable_managed(
                OwnerKind::Evidence,
                OwnerEntry::for_settings(1, settings.managed_graphs(), &bytes),
                &bytes,
            )
            .unwrap();
    }

    #[test]
    fn take_revalidates_newly_queued_event_after_stale_recheck_returns_none() {
        const PUBLIC: &str = "urn:public";
        const OUTPUT: &str = "urn:ev:accepted";
        let store = Arc::new(Store::in_memory(StoreOptions::default()));
        sparkles_core::sparql::update::update(
            &store,
            &format!("INSERT DATA {{ GRAPH <{PUBLIC}> {{ <urn:s> <urn:p> 1 }} }}"),
            &Default::default(),
        )
        .unwrap();
        let reader = Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new([PUBLIC, OUTPUT], &[])),
            Graphs::none(),
        ));
        let rt = Runtime::open(None, store.dataset_id(), RuntimeOptions::default());
        let sub = Arc::new(
            rt.live(
                &store,
                &format!("SELECT ?s WHERE {{ GRAPH <{PUBLIC}> {{ ?s <urn:p> 1 }} }}"),
                Some(reader),
                &LiveOptions::default(),
            )
            .unwrap(),
        );
        // Advance managed generation to 1 so the unread initial event (gen 0) is stale.
        let prep = Preparation::new(Control::none(), 64 << 20).unwrap();
        store.activate_memory_configuration_history(&prep).unwrap();
        let gen1 = store.managed_generation();
        assert!(gen1 > 0);
        let gen1_stamp = EvidenceStamp {
            managed_gen: gen1,
            key: None,
            order: None,
        };
        let commit = store.head_commit().seq;
        let vars: Arc<[String]> = Arc::from(vec!["s".to_string()]);

        let sub_for_hook = Arc::clone(&sub);
        let store_for_hook = Arc::clone(&store);
        let mut saw_start = false;
        let mut saw_before_relock = false;
        let _guard = set_take_hook(move |phase| match phase {
            TakeHookPhase::StaleRecheckStart if !saw_start => {
                saw_start = true;
                // A concurrent round replaces the stale event with a gen-1 reset, and a
                // second reader consumes it via `&LiveQuery::try_next`, emptying the queue
                // before the first reader acquires `(slot.state, shared.queue)`.
                let sub_reader = Arc::clone(&sub_for_hook);
                let vars_reader = Arc::clone(&vars);
                let stamp_reader = gen1_stamp.clone();
                std::thread::spawn(move || {
                    let _displaced = sub_reader.shared.replace_leased(
                        LiveEvent::Snapshot {
                            commit,
                            vars: vars_reader,
                            rows: Arc::from(Vec::new()),
                            value: None,
                            reset: true,
                        },
                        None,
                        Some(stamp_reader),
                    );
                    let popped = sub_reader.try_next();
                    assert!(
                        matches!(popped, Some(LiveEvent::Snapshot { reset: true, .. })),
                        "concurrent reader must drain replacement reset, got {popped:?}"
                    );
                })
                .join()
                .unwrap();
            }
            TakeHookPhase::StaleRecheckNoneBeforeRelock if !saw_before_relock => {
                saw_before_relock = true;
                // Between releasing the inner locks and `MutexGuard::unlocked` reacquiring `q`,
                // another pass enqueues a gen-1 event and a further managed publication moves
                // the live configuration to gen 2, making that newly queued event stale.
                let _displaced = sub_for_hook.shared.replace_leased(
                    LiveEvent::Snapshot {
                        commit,
                        vars: Arc::clone(&vars),
                        rows: Arc::from(Vec::new()),
                        value: None,
                        reset: true,
                    },
                    None,
                    Some(gen1_stamp.clone()),
                );
                enable_evidence_policy(&store_for_hook, OUTPUT);
                assert!(store_for_hook.managed_generation() > gen1);
            }
            _ => {}
        });

        let ev = sub
            .try_next()
            .expect("first reader must receive terminal access-changed error");
        match ev {
            LiveEvent::Error { code, .. } => assert_eq!(code, "access-changed"),
            other => panic!(
                "stale event queued during guard reacquisition must not bypass stamp_current, got {other:?}"
            ),
        }
        assert!(
            sub.try_next().is_none(),
            "subscription must close after access-changed"
        );
    }

    #[test]
    fn take_rechecks_overflow_after_overflow_recheck_returns_none() {
        const PUBLIC: &str = "urn:public";
        let store = Arc::new(Store::in_memory(StoreOptions::default()));
        sparkles_core::sparql::update::update(
            &store,
            &format!("INSERT DATA {{ GRAPH <{PUBLIC}> {{ <urn:s> <urn:p> 1 }} }}"),
            &Default::default(),
        )
        .unwrap();
        let reader = Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new([PUBLIC], &[])),
            Graphs::none(),
        ));
        let rt = Runtime::open(None, store.dataset_id(), RuntimeOptions::default());
        let sub = Arc::new(
            rt.live(
                &store,
                &format!("SELECT ?s WHERE {{ GRAPH <{PUBLIC}> {{ ?s <urn:p> 1 }} }}"),
                Some(reader),
                &LiveOptions::default(),
            )
            .unwrap(),
        );
        // Drain initial snapshot, then mark overflow.
        assert!(matches!(sub.try_next(), Some(LiveEvent::Snapshot { .. })));
        let _displaced = sub.shared.mark_overflow();

        let commit = store.head_commit().seq;
        let vars: Arc<[String]> = Arc::from(vec!["s".to_string()]);
        let cur_stamp = EvidenceStamp {
            managed_gen: store.managed_generation(),
            key: None,
            order: None,
        };
        let sub_for_hook = Arc::clone(&sub);
        let mut saw_start = false;
        let mut saw_before_relock = false;
        let _guard = set_take_hook(move |phase| match phase {
            TakeHookPhase::OverflowRecheckStart if !saw_start => {
                saw_start = true;
                // Clear overflow via `replace_leased` and have a concurrent reader drain
                // the replacement so the overflow recheck sees `!q.overflow` and returns None.
                let sub_reader = Arc::clone(&sub_for_hook);
                let vars_reader = Arc::clone(&vars);
                let stamp_reader = cur_stamp.clone();
                std::thread::spawn(move || {
                    let _displaced = sub_reader.shared.replace_leased(
                        LiveEvent::Snapshot {
                            commit,
                            vars: vars_reader,
                            rows: Arc::from(Vec::new()),
                            value: None,
                            reset: true,
                        },
                        None,
                        Some(stamp_reader),
                    );
                    assert!(matches!(
                        sub_reader.try_next(),
                        Some(LiveEvent::Snapshot { reset: true, .. })
                    ));
                })
                .join()
                .unwrap();
            }
            TakeHookPhase::OverflowRecheckNoneBeforeRelock if !saw_before_relock => {
                saw_before_relock = true;
                // Mark overflow again before `MutexGuard::unlocked` reacquires `q`.
                let _displaced = sub_for_hook.shared.mark_overflow();
            }
            _ => {}
        });

        let ev = sub.try_next().expect(
            "re-overflowed queue during guard reacquisition must resync rather than returning None",
        );
        match ev {
            LiveEvent::Snapshot { reset, rows, .. } => {
                assert!(reset, "overflow resync must emit a reset snapshot");
                assert_eq!(rows.len(), 1);
            }
            other => panic!("expected resync Snapshot after re-overflow, got {other:?}"),
        }
    }
}
