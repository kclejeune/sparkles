//! A compiled circuit with its state: the result it keeps current, the commit it
//! reflects, and the passes that move it (spec F13 §3.3, §3.4).

use super::budget::ViewBudget;
use super::compile::{Compiled, Kind};
use super::footprint::{FGraph, Footprint, Resolved};
use super::inference::{Inference, InferenceFootprint};
use super::ops::window::{Moves, sequence_moves};
use super::ops::{Node, Op, PlanNode};
use super::pass::{Pass, PassStats, Vis};
use super::persist::{Reader, Writer};
use super::prov::{self, AChanges, AnnMap, Annotation, FactCache, FactKey, Provenance};
use super::published::{self, OrderedPlan, OrderedPlanner, SlotIndex, SlotPlan};
use super::terms::Terms;
use super::zset::{Changes, Row, ZSet};
use oxrdf::Term;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_budget::{MemoryLease, ParentHandle};
use sparkles_core::access::GraphAccess;
use sparkles_core::error::{Error, Result};
use sparkles_core::id::Id;
use sparkles_core::sparql::pool::QueryPool;
use sparkles_core::sparql::viewsvc::{
    PublishedBytes, VIEW_PAGE_ROWS, ViewPage, ViewPatterns, ViewTable, ViewVersion,
};
use sparkles_core::store::{ChangesOptions, Snapshot, Store};
use sparkles_core::task::Control;
use std::borrow::Cow;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, OnceLock};

/// Quads of a delta, borrowed from the shared delta or filtered into a copy.
type Quads<'a> = Cow<'a, [[Id; 4]]>;

/// The most net changes a pass applies; more are cheaper to evaluate from scratch.
pub const MAX_PASS_CHANGES: usize = 1_000_000;

/// The net changes from one commit to a later one, as ids of the later snapshot.
pub struct DeltaSet {
    pub after: u64,
    /// the snapshot the changes lead to
    pub snapshot: Arc<Snapshot>,
    pub added: Vec<[Id; 4]>,
    pub removed: Vec<[Id; 4]>,
    /// `false` when some commit's changes are not known (a large bulk commit, a gap the
    /// change feed cannot bridge, terms the generation lacks): passes evaluate again
    pub complete: bool,
    old: OldSnapshot,
}

/// The snapshot before a set's changes, built by the first reader that needs it.
#[derive(Default)]
struct OldSnapshot {
    made: OnceLock<std::result::Result<Arc<Snapshot>, String>>,
    /// held by the reader that builds it, so that the others wait instead of building too
    making: parking_lot::Mutex<()>,
}

impl From<Arc<Snapshot>> for OldSnapshot {
    fn from(snapshot: Arc<Snapshot>) -> OldSnapshot {
        OldSnapshot {
            made: OnceLock::from(Ok(snapshot)),
            making: Default::default(),
        }
    }
}

/// Checks a control on every 1024th change that a loop collects, so that a cancelled
/// writer does not wait for a long run of commits.
struct Poll<'a> {
    control: &'a Control,
    seen: usize,
}

impl<'a> Poll<'a> {
    fn new(control: &'a Control) -> Poll<'a> {
        Poll { control, seen: 0 }
    }

    /// Count one change, and tell whether the control has ended the work.
    fn stopped(&mut self) -> bool {
        self.seen += 1;
        self.seen.is_multiple_of(1024) && self.control.check().is_err()
    }
}

impl DeltaSet {
    /// The net changes after commit `after` up to the store's head. A cancellation or a
    /// deadline of `control` ends the collection and leaves the set incomplete.
    pub fn read(store: &Store, after: u64, control: &Control) -> DeltaSet {
        let snap = store.snapshot();
        let mut d = DeltaSet {
            after,
            snapshot: snap.clone(),
            added: Vec::new(),
            removed: Vec::new(),
            complete: true,
            old: OldSnapshot::default(),
        };
        if after >= snap.commit {
            return d;
        }
        let mut net: FxHashMap<[Id; 4], i64> = FxHashMap::default();
        let mut poll = Poll::new(control);
        let mut at = after;
        let o = ChangesOptions {
            max_commits: 1000,
            max_quads: MAX_PASS_CHANGES as u64,
            ..Default::default()
        };
        'pages: while at < snap.commit {
            let page = match store.commit_deltas_with(at, &o, control) {
                Ok(p) => p,
                Err(_) => {
                    d.complete = false;
                    break;
                }
            };
            if page.snapshot.generation.uid != snap.generation.uid || page.commits.is_empty() {
                d.complete = false;
                break;
            }
            for c in &page.commits {
                if c.seq > snap.commit {
                    break;
                }
                if !c.complete {
                    d.complete = false;
                    break 'pages;
                }
                for (qs, sign) in [(&c.removed, -1), (&c.added, 1)] {
                    for q in qs {
                        if poll.stopped() {
                            d.complete = false;
                            break 'pages;
                        }
                        let n = net.entry(*q).or_default();
                        *n += sign;
                        if *n == 0 {
                            net.remove(q);
                        } else if net.len() > MAX_PASS_CHANGES {
                            d.complete = false;
                            break 'pages;
                        }
                    }
                }
                at = c.seq;
            }
            if !d.complete || net.len() > MAX_PASS_CHANGES {
                d.complete = false;
                break;
            }
        }
        if d.complete {
            for (q, n) in net {
                if poll.stopped() {
                    d.complete = false;
                    d.added = Vec::new();
                    d.removed = Vec::new();
                    break;
                }
                match n.cmp(&0) {
                    std::cmp::Ordering::Greater => d.added.push(q),
                    std::cmp::Ordering::Less => d.removed.push(q),
                    std::cmp::Ordering::Equal => {}
                }
            }
        }
        d
    }

    /// The changes after commit `after` up to the store's head one commit at a time,
    /// each set leading to the snapshot of its own commit (spec F13 §3.6). The run's net
    /// changes are reversed once to give the snapshot at `after`
    /// ([`Snapshot::before_changes`]), and each commit's snapshot is built forward from
    /// the previous one as [`Steps::next`] yields it, so no history is read and at most
    /// two derived snapshots are alive. The last set leads to the head's own snapshot.
    /// `None` when some commit's changes are not known, when the commits list more than
    /// [`MAX_PASS_CHANGES`] changes together, when a generation switch interrupts the
    /// listing, or when `control` ends it: a reader then evaluates again at the head,
    /// under the same control.
    pub fn steps(store: &Store, after: u64, control: &Control) -> Option<Steps> {
        let snap = store.snapshot();
        let mut commits = std::collections::VecDeque::new();
        let mut net: FxHashMap<[Id; 4], i64> = FxHashMap::default();
        let mut poll = Poll::new(control);
        let o = ChangesOptions {
            max_commits: 1000,
            max_quads: MAX_PASS_CHANGES as u64,
            ..Default::default()
        };
        let mut at = after;
        let mut listed = 0usize;
        while at < snap.commit {
            let page = store.commit_deltas_with(at, &o, control).ok()?;
            if page.snapshot.generation.uid != snap.generation.uid || page.commits.is_empty() {
                return None;
            }
            for c in page.commits {
                if c.seq > snap.commit {
                    break;
                }
                if !c.complete {
                    return None;
                }
                listed += c.added.len() + c.removed.len();
                if listed > MAX_PASS_CHANGES {
                    return None;
                }
                for (qs, sign) in [(&c.removed, -1), (&c.added, 1)] {
                    for q in qs {
                        if poll.stopped() {
                            return None;
                        }
                        *net.entry(*q).or_insert(0) += sign;
                    }
                }
                at = c.seq;
                commits.push_back(c);
            }
        }
        let (mut added, mut removed) = (Vec::new(), Vec::new());
        for (q, n) in net {
            if poll.stopped() {
                return None;
            }
            match n.cmp(&0) {
                std::cmp::Ordering::Greater => added.push(q),
                std::cmp::Ordering::Less => removed.push(q),
                std::cmp::Ordering::Equal => {}
            }
        }
        let start = if commits.is_empty() {
            snap.clone()
        } else {
            Arc::new(
                snap.before_changes_with(&added, &removed, after, control)
                    .ok()?,
            )
        };
        Some(Steps {
            head: snap,
            commits,
            prev: start,
            prev_seq: after,
        })
    }

    /// A set without changes that leads to `snap` (a build).
    pub fn at(snap: Arc<Snapshot>) -> DeltaSet {
        DeltaSet {
            after: snap.commit,
            snapshot: snap,
            added: Vec::new(),
            removed: Vec::new(),
            complete: true,
            old: OldSnapshot::default(),
        }
    }

    /// The changes of a commit that is not published yet, from the state it starts from
    /// to `snapshot`. Changes that are not listed, are too many for a pass or do not get
    /// their memory from `admit` make the set incomplete. An error is the writer's
    /// cancellation or deadline.
    pub(crate) fn candidate(
        c: &sparkles_core::store::CommitCandidate<'_>,
        admit: &mut dyn FnMut(u64) -> bool,
    ) -> Result<DeltaSet> {
        let net = c.net(MAX_PASS_CHANGES, admit)?;
        let complete = net.is_some();
        let (added, removed) = net.unwrap_or_default();
        Ok(DeltaSet {
            after: c.base.commit,
            snapshot: c.snapshot.clone(),
            added,
            removed,
            complete,
            old: c.base.clone().into(),
        })
    }

    /// The snapshot before the changes, built on first use.
    pub fn old(&self) -> Result<Arc<Snapshot>> {
        self.old_with(&Control::none())
    }

    /// [`old`](Self::old) that ends with the cancellation or the deadline of `control`. The
    /// set is as before then, and the next reader builds the snapshot.
    pub(crate) fn old_with(&self, control: &Control) -> Result<Arc<Snapshot>> {
        let made =
            |old: &std::result::Result<Arc<Snapshot>, String>| old.clone().map_err(Error::Corrupt);
        if let Some(old) = self.old.made.get() {
            return made(old);
        }
        let _making = loop {
            control.check()?;
            let wait = std::time::Duration::from_millis(10);
            if let Some(making) = self.old.making.try_lock_for(wait) {
                break making;
            }
        };
        if let Some(old) = self.old.made.get() {
            return made(old);
        }
        let old =
            match self
                .snapshot
                .before_changes_with(&self.added, &self.removed, self.after, control)
            {
                Err(e @ (Error::Cancelled | Error::Timeout)) => return Err(e),
                old => old.map(Arc::new).map_err(|e| e.to_string()),
            };
        made(self.old.made.get_or_init(|| old))
    }
}

/// The changes of a run of commits one commit at a time ([`DeltaSet::steps`]), in
/// commit order. Each set's `after` is the previous set's commit.
pub struct Steps {
    head: Arc<Snapshot>,
    commits: std::collections::VecDeque<sparkles_core::store::CommitDelta>,
    /// the snapshot of the latest set yielded, or at the run's start
    prev: Arc<Snapshot>,
    prev_seq: u64,
}

impl Steps {
    /// The commits left to yield.
    pub fn len(&self) -> usize {
        self.commits.len()
    }

    pub fn is_empty(&self) -> bool {
        self.commits.is_empty()
    }

    /// The next commit's changes, leading from the previous set's snapshot to its own.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<Result<DeltaSet>> {
        self.next_with(&Control::none())
    }

    /// [`next`](Self::next) that ends with the cancellation or the deadline of `control`.
    /// The commit is still the next one then.
    pub(crate) fn next_with(&mut self, control: &Control) -> Option<Result<DeltaSet>> {
        let c = self.commits.front()?;
        // a commit's additions and removals applied forward: the snapshot that the
        // reversal of the opposite changes would give
        let snapshot = if self.commits.len() == 1 {
            self.head.clone()
        } else {
            let made = self
                .prev
                .before_changes_with(&c.removed, &c.added, c.seq, control);
            match made {
                Ok(s) => Arc::new(s),
                Err(e) => return Some(Err(e)),
            }
        };
        let c = self.commits.pop_front()?;
        let d = DeltaSet {
            after: self.prev_seq,
            snapshot: snapshot.clone(),
            added: c.added,
            removed: c.removed,
            complete: true,
            old: self.prev.clone().into(),
        };
        self.prev = snapshot;
        self.prev_seq = c.seq;
        Some(Ok(d))
    }
}

/// What a pass did to a circuit.
pub enum Advance {
    /// the changes do not touch the circuit's footprint (or there were none)
    Skipped,
    /// the circuit's result changed by these rows (possibly none)
    Changed(Changes),
    /// the circuit was evaluated again; its result changed by these rows, compared with
    /// the result it held before, which after a failed pass may include that pass's
    /// changes
    Reset(Changes),
}

/// Like [`Advance`], carrying the [`ScratchLease`](super::budget::ScratchLease) that
/// covers the returned [`Changes`] vector until the caller consumes and drops it.
pub(crate) enum ChargedAdvance {
    Skipped,
    Changed(Changes, super::budget::ScratchLease),
    Reset(Changes, super::budget::ScratchLease),
}

pub struct Circuit {
    pub kind: Kind,
    pub vars: Vec<String>,
    pub(crate) template_columns: Option<Arc<[String]>>,
    pub(crate) rebuild_patterns: Option<Arc<ViewPatterns>>,
    pub root: Node,
    pub footprint: Footprint,
    resolved: Option<Resolved>,
    pub terms: Terms,
    /// the result, with multiplicities
    pub result: ZSet,
    /// the commit the result reflects
    pub applied: u64,
    /// the snapshot of the latest pass
    pub snap: Option<Arc<Snapshot>>,
    /// The mask that produced the result, including the reservation for its lifetime.
    pub(crate) evidence_mask: Option<Arc<crate::runtime::support::BuildMask>>,
    /// evidence projection visibility key of the latest pass
    evidence_key: Option<String>,
    /// managed publication generation paired with `evidence_key` on the latest pass
    managed_generation: u64,
    /// whose view of the dataset the circuit reads
    pub access: Option<Arc<GraphAccess>>,
    /// counters of the latest pass
    pub last: PassStats,
    pub max_memory_bytes: Option<u64>,
    /// the query's base IRI, for expressions and evaluations
    pub base: Option<oxiri::Iri<String>>,
    /// what the dataset's queries read beyond the stored quads: the circuit is then one
    /// `recompute` node evaluated with it
    pub inference: Option<Arc<Inference>>,
    pub(crate) inferred_query: Option<Arc<spargebra::Query>>,
    pub(crate) inferred_plan: bool,
    pub(crate) merged_bgp: bool,
    /// how the circuit's aggregates treat errors (`None`: the snapshot's reading); a
    /// runtime sets the dataset's
    pub aggregate_errors: Option<sparkles_core::sparql::AggregateErrors>,
    /// the query's pattern and dataset clause
    pub pattern: spargebra::algebra::GraphPattern,
    pub dataset: Option<spargebra::algebra::QueryDataset>,
    /// resolved schema footprint when `inference` is set
    schema_resolved: Option<Resolved>,
    /// Whether the circuit keeps its result. A sink that consumes only the changes,
    /// such as an internal circuit's accumulator, sets it to `false`: the result then
    /// stays empty, and the operators keep only the state they need.
    pub keep_result: bool,
    /// The latest immutable shared view version, replaced whenever a pass updates the
    /// result so streaming cursors read without holding the circuit's lock.
    pub(crate) version: Option<Arc<ViewVersion>>,
    pub(crate) version_pool: Option<Arc<AtomicU64>>,
    /// where each row of an unordered version's table stands, so that a pass copies
    /// only the pages its changes touch
    pub(crate) slots: Option<SlotIndex>,
    /// whether the published table may lack changes that the result holds, after a pass
    /// that changed the result failed before its version was installed, so that the
    /// next version is made from every row
    pub(crate) version_stale: bool,
    /// whether a pass changed the operators or the result and then failed before its
    /// commit was applied, so that the next pass evaluates the query again at its
    /// snapshot instead of applying changes from the restored commit to state that
    /// already holds some of them
    pub(crate) rebuild_pending: bool,
    /// The name of the order an ordered result's rows are in. Rows that the query's order
    /// does not tell apart can stand otherwise in another circuit of the same query, or
    /// after an evaluation whose moves are not known, and the name then differs.
    order_id: u64,
    /// the moves of an ordered result between two evaluations of the whole query
    reset_moves: Option<Moves>,
    /// the annotation the circuit keeps besides the weights (spec F13 §5)
    prov: Provenance,
    /// the annotations of the result's rows
    ann: AnnMap,
    facts: FactCache,
    /// the quads the latest build's pattern matching visited, which tests read
    #[cfg(test)]
    pub(crate) build_scanned: u64,
    /// the index estimates the latest build computed, which tests read
    #[cfg(test)]
    pub(crate) build_estimated: u64,
    /// number of times `publish_version_budgeted` checked admission for a published version
    #[cfg(test)]
    pub(crate) version_publish_attempts: usize,
    /// number of times `publish_version_with_rows` allocated a published version
    #[cfg(test)]
    pub(crate) version_allocs: usize,
    /// query pool backing this circuit's accounting domain, when attached
    pool: Option<Arc<QueryPool>>,
    defer_retired: bool,
    /// hierarchical budget for operator state, result, terms, provenance, history/tally,
    /// pass scratch, and nested SPARQL evaluation. Declared last so all payloads drop
    /// strictly before parent credit returns.
    budget: ViewBudget,
}

/// How the next published table is made.
enum TablePlan<'a> {
    /// every row copied into new pages
    Fresh {
        rows: usize,
        delta: &'a [(Row, i64)],
        changed: FxHashSet<&'a [Id]>,
    },
    /// an unordered table's changed places, sharing the other pages
    Slots(SlotPlan<'a>),
    /// an ordered table's pages, reusing those the order kept
    Ordered(OrderedPlan),
}

/// State visible to readers until a rebuild or remap succeeds. The
/// annotation keys belong to the frozen version's id space.
struct HeldPublication {
    version: Option<Arc<ViewVersion>>,
    annotations: AnnMap,
    applied: u64,
    lease: super::budget::ScratchLease,
}

type LiveDiffRows = (
    Arc<[super::live::LiveRow]>,
    Arc<[super::live::LiveRow]>,
    super::budget::ScratchLease,
);

pub(crate) fn reserve_vec_slot<T>(
    rows: &Vec<T>,
    lease: &mut super::budget::ScratchLease,
) -> Result<()> {
    let slot = std::mem::size_of::<T>();
    let cap = sparkles_budget::sizes::vec_grown(rows.capacity(), rows.len(), 1, slot);
    lease.try_reserve((cap.saturating_sub(rows.capacity()) * slot) as u64)
}

pub(crate) fn into_arc_rows<T>(
    rows: Vec<T>,
    lease: &mut super::budget::ScratchLease,
) -> Result<Arc<[T]>> {
    let slot = std::mem::size_of::<T>() as u64;
    let old_bytes = rows.capacity() as u64 * slot;
    lease.try_reserve(rows.len() as u64 * slot)?;
    let rows = rows.into();
    lease.release(old_bytes);
    Ok(rows)
}

/// Approximate heap bytes of one decoded term row.
pub(crate) fn decoded_row_bytes(row: &[Option<Term>]) -> u64 {
    fn term_bytes(t: &Term) -> u64 {
        match t {
            Term::NamedNode(n) => n.as_str().len() as u64,
            Term::BlankNode(b) => b.as_str().len() as u64,
            Term::Literal(l) => {
                let lang_or_datatype = match l.language() {
                    Some(lang) => lang.len(),
                    None if l.datatype() == oxrdf::vocab::xsd::STRING => 0,
                    None => l.datatype().as_str().len(),
                };
                (l.value().len() + lang_or_datatype) as u64
            }
            Term::Triple(tr) => {
                let subject = match &tr.subject {
                    oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
                    oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
                };
                (std::mem::size_of::<oxrdf::Triple>() + subject + tr.predicate.as_str().len())
                    as u64
                    + term_bytes(&tr.object)
            }
        }
    }
    let slots = std::mem::size_of_val(row) as u64;
    slots.saturating_add(row.iter().flatten().map(term_bytes).sum())
}

/// Consolidate `c` while pre-admitting the intermediate `ZSet` and compacted output
/// buffer, and reconcile `out_lease` to the returned `Changes` vector's exact size.
pub(crate) fn consolidate_budgeted(
    c: Changes,
    width: usize,
    budget: Option<super::budget::BudgetHandle>,
    out_lease: &mut super::budget::ScratchLease,
) -> Result<Changes> {
    let slot = std::mem::size_of::<(Row, i64)>() as u64;
    let row = (width as u64) * 8;
    let mut c = c;
    if c.len() <= 1 {
        c.retain(|(_, w)| *w != 0);
        if c.is_empty() {
            drop(c);
            out_lease.release(out_lease.bytes());
            return Ok(Changes::new());
        }
        out_lease.try_set(c.capacity() as u64 * slot + row)?;
        return Ok(c);
    }

    out_lease.try_set(c.capacity() as u64 * slot + c.len() as u64 * row)?;
    let mut map_lease = super::budget::ScratchLease::new(budget);
    let mut z = ZSet::new();
    let mut map_slots = 0u64;
    for (r, w) in c {
        if w != 0 && z.get(&r) == 0 {
            let slots = (z.len() as u64 + 1) * (super::zset::row_bytes(width) - row);
            if slots > map_slots {
                map_lease.try_reserve(slots - map_slots)?;
                map_slots = slots;
            }
            out_lease.transfer_to(&mut map_lease, row);
            z.add(r, w);
        } else {
            let (old, new) = z.add(r, w);
            out_lease.release(row);
            if old != 0 && new == 0 {
                map_lease.release(row);
            }
        }
    }
    // The source vector is consumed. Only new vector slots need admission; the map
    // moves its existing row payloads into them.
    out_lease.release(out_lease.bytes());
    finish_consolidation(z, row, &mut map_lease, out_lease)
}

fn finish_consolidation(
    z: ZSet,
    row_bytes: u64,
    map_lease: &mut super::budget::ScratchLease,
    out_lease: &mut super::budget::ScratchLease,
) -> Result<Changes> {
    let n = z.len() as u64;
    out_lease.try_reserve(n * std::mem::size_of::<(Row, i64)>() as u64)?;
    map_lease.transfer_to(out_lease, n * row_bytes);
    let out = z.into_changes();
    Ok(out)
}

/// Split annotated changes into consolidated `(Changes, w_lease)` and `(AChanges, a_lease)`
/// without unbudgeted cloning or consolidation.
fn split_budgeted(
    c: AChanges,
    width: usize,
    budget: Option<super::budget::BudgetHandle>,
    a_lease: super::budget::ScratchLease,
) -> Result<(
    Changes,
    super::budget::ScratchLease,
    AChanges,
    super::budget::ScratchLease,
)> {
    let row_sz = (width as u64) * 8;
    let r_bytes = super::zset::row_bytes(width);
    let mut map_lease = super::budget::ScratchLease::new(budget.clone());
    let mut z = ZSet::new();
    for (r, w, _) in &c {
        if *w == 0 {
            continue;
        }
        if z.get(r) == 0 {
            let need = (z.len() as u64 + 1).saturating_mul(r_bytes);
            if need > map_lease.bytes() {
                map_lease.try_set(need)?;
            }
        }
        z.add_borrowed(r, *w);
    }
    let mut w_lease = super::budget::ScratchLease::new(budget);
    let out = finish_consolidation(z, row_sz, &mut map_lease, &mut w_lease)?;
    Ok((out, w_lease, c, a_lease))
}

impl Circuit {
    /// A circuit of `c` read with `access`. Guards that a request decides at its
    /// snapshot keep their graphs out, since a circuit cannot decide them again at each
    /// commit.
    pub fn new(c: Compiled, access: Option<Arc<GraphAccess>>) -> Circuit {
        let access = access.map(|a| a.settled());
        let template_columns = if let Op::Distinct(distinct) = &c.root.op
            && let Op::Template(template) = &distinct.inner.op
            && template.has_blanks()
        {
            Some(
                template
                    .inner
                    .schema
                    .iter()
                    .map(|&i| c.vars[i as usize].clone())
                    .collect(),
            )
        } else {
            None
        };
        Circuit {
            kind: c.kind,
            template_columns,
            rebuild_patterns: (!c.rebuild_patterns.native.is_empty())
                .then(|| Arc::new(c.rebuild_patterns)),
            vars: c.vars,
            root: c.root,
            footprint: c.footprint,
            resolved: None,
            terms: Terms::default(),
            result: ZSet::new(),
            applied: 0,
            snap: None,
            evidence_mask: None,
            evidence_key: None,
            managed_generation: 0,
            access,
            last: PassStats::default(),
            max_memory_bytes: None,
            base: c.base,
            inference: None,
            inferred_query: None,
            inferred_plan: false,
            merged_bgp: false,
            aggregate_errors: None,
            pattern: c.pattern,
            dataset: c.dataset,
            schema_resolved: None,
            keep_result: true,
            version: None,
            version_pool: None,
            slots: None,
            version_stale: false,
            rebuild_pending: false,
            order_id: new_order_id(),
            reset_moves: None,
            prov: Provenance::None,
            ann: AnnMap::default(),
            facts: FactCache::default(),
            #[cfg(test)]
            build_scanned: 0,
            #[cfg(test)]
            build_estimated: 0,
            #[cfg(test)]
            version_publish_attempts: 0,
            #[cfg(test)]
            version_allocs: 0,
            pool: None,
            defer_retired: false,
            budget: ViewBudget::new(None, None),
        }
    }

    /// Bind this circuit's accounting before building state. An explicit parent
    /// supplies the caller's limits. Pair a query-pool parent with its pool so nested
    /// SPARQL shares that domain. Without an explicit parent the pool supplies one.
    pub fn set_pool(&mut self, pool: Option<Arc<QueryPool>>, parent: Option<ParentHandle>) {
        self.budget
            .set_parent(parent.or_else(|| pool.as_ref().map(QueryPool::work_parent)));
        self.pool = pool;
    }

    pub(crate) fn set_runtime_pool(
        &mut self,
        pool: Option<Arc<QueryPool>>,
        parent: Option<ParentHandle>,
    ) {
        self.defer_retired = true;
        self.set_pool(pool, parent);
    }

    fn drain_standalone(&self) {
        if !self.defer_retired {
            drop(self.drain_retired());
        }
    }

    /// Set the circuit's local byte limit (`None`: unlimited locally).
    pub(crate) fn set_local_limit(&mut self, limit: Option<u64>) {
        self.max_memory_bytes = limit;
        self.budget.set_local_limit(limit);
    }

    pub(crate) fn local_limit(&self) -> Option<u64> {
        self.budget.local_limit()
    }

    pub(crate) fn budget_handle(&self) -> super::budget::BudgetHandle {
        self.budget.handle()
    }

    /// The live bytes charged to this circuit, with the scratch its consumer reserved
    /// through [`Self::scratch_lease`].
    #[doc(hidden)]
    pub fn live_bytes(&self) -> u64 {
        self.budget.live_bytes()
    }

    /// Charge a consumer’s temporary allocations to this circuit.
    #[doc(hidden)]
    pub fn scratch_lease(&self) -> super::budget::ScratchLease {
        self.budget.scratch_lease()
    }

    pub(crate) fn detach_scratch_lease(
        &self,
        lease: &mut super::budget::ScratchLease,
    ) -> Option<MemoryLease> {
        self.budget.detach_scratch_lease(lease)
    }

    pub(crate) fn set_reclaim_external(&self, hook: Option<super::budget::ReclaimHook>) {
        self.budget.set_reclaim_external(hook);
    }

    /// Drain excess [`MemoryLease`]s split during shrinks so the caller can drop them
    /// outside runtime and cell locks.
    pub(crate) fn drain_retired(&self) -> Vec<MemoryLease> {
        self.budget.drain_retired()
    }

    /// Free all operator, result, move, term, provenance and snapshot state and detach all
    /// persistent state credit down to zero (when no external/scratch bytes remain).
    pub(crate) fn clear_state(&mut self) {
        self.root.clear();
        self.result = ZSet::new();
        self.terms = Terms::default();
        self.ann = AnnMap::default();
        self.facts.clear();
        self.evidence_mask = None;
        self.resolved = None;
        self.schema_resolved = None;
        self.snap = None;
        self.version = None;
        self.slots = None;
        self.reset_moves = None;
        self.rebuild_pending = false;
        self.budget.clear_state();
    }

    /// Read the published snapshot of the commit whose candidate the latest pass read.
    /// Both show the same quads of one generation, and only the published one has the
    /// index views of the commit.
    pub(crate) fn adopt_published(&mut self, snap: &Arc<Snapshot>) {
        if let Some(held) = &mut self.snap
            && held.commit == snap.commit
            && held.generation.uid == snap.generation.uid
        {
            *held = snap.clone();
        }
    }

    /// Transfer this circuit's pool and live budget to a replacement circuit during an
    /// inference switch without a transient 2× reservation peak.
    pub(crate) fn take_budget(&mut self) -> (Option<Arc<QueryPool>>, ViewBudget) {
        (self.pool.take(), std::mem::take(&mut self.budget))
    }

    /// Install a transferred pool and budget onto a fresh replacement circuit.
    pub(crate) fn install_budget(&mut self, pool: Option<Arc<QueryPool>>, budget: ViewBudget) {
        self.defer_retired = true;
        self.pool = pool;
        self.budget = budget;
        self.budget.set_local_limit(self.max_memory_bytes);
    }

    /// Reconcile a transferred budget downward after the old circuit's operators were
    /// detached (caller drops the old circuit strictly before dropping retired leases).
    pub(crate) fn shrink_budget_state(&self) {
        self.budget.shrink_state_to(self.accounted_bytes());
    }

    pub(crate) fn try_set_external(&self, bytes: u64) -> Result<()> {
        self.budget.set_local_limit(self.max_memory_bytes);
        self.budget.try_set_external(bytes)
    }

    pub(crate) fn commit_external_from_scratch(
        &self,
        bytes: u64,
        lease: &mut super::budget::ScratchLease,
    ) -> Result<()> {
        self.budget.set_local_limit(self.max_memory_bytes);
        self.budget.commit_external_from_scratch(bytes, lease)
    }

    pub(crate) fn set_external_best_effort(&self, bytes: u64) {
        self.budget.set_external_best_effort(bytes);
    }

    /// Keep annotation `mode` from the next build on (spec F13 §5). The circuit must
    /// be built after this, and a state of another setting is not loaded.
    pub fn set_provenance(&mut self, mode: Provenance) -> Result<()> {
        mode.check()?;
        self.prov = mode;
        self.ann.clear();
        self.facts.clear();
        let mut next = 0;
        self.root.enable_prov(mode, &mut next);
        Ok(())
    }

    pub fn provenance(&self) -> Provenance {
        self.prov
    }

    /// Whether the circuit has a fixed-point operator (spec F13 §4.3), whose state its
    /// checkpoints hold in format 2.
    pub fn has_fixpoint(&self) -> bool {
        self.root.has_fixpoint()
    }

    /// The annotation of a row of the result, as a reader sees it.
    pub fn annotation(&self, row: &[Id]) -> Option<Annotation> {
        if self.prov.is_none() {
            return None;
        }
        let max = self.prov.max_witnesses();
        Some(
            self.ann
                .get(row)
                .map_or_else(|| prov::Ann::zero(self.prov).report(max), |a| a.report(max)),
        )
    }

    pub(crate) fn annotation_charged(
        &self,
        row: &[Id],
        lease: &mut super::budget::ScratchLease,
    ) -> Result<Annotation> {
        if let Some(annotation) = self.ann.get(row) {
            // The public report copies bounded witnesses and their atoms.
            lease.try_reserve(annotation.bytes().saturating_mul(4))?;
        }
        Ok(self.annotation(row).unwrap_or_default())
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn annotated_rows_charged(
        &self,
        lease: &mut super::budget::ScratchLease,
    ) -> Result<Vec<(Vec<Option<Term>>, u64, Annotation)>> {
        if let Some(v) = self.pending_version() {
            let mut rows = Vec::new();
            for (row, weight) in v.table.iter() {
                reserve_vec_slot(&rows, lease)?;
                rows.push((
                    Self::published_terms(v, row, lease)?,
                    weight.unsigned_abs(),
                    self.annotation_charged(row, lease)?,
                ));
            }
            return Ok(rows);
        }
        let Some(snap) = &self.snap else {
            return Ok(Vec::new());
        };
        let mut rows = Vec::new();
        for (row, weight) in self.result.iter() {
            reserve_vec_slot(&rows, lease)?;
            let terms = self.decode_row_budgeted(snap, None, row, lease)?;
            rows.push((
                terms,
                weight.unsigned_abs(),
                self.annotation_charged(row, lease)?,
            ));
        }
        Ok(rows)
    }

    /// The whole result as terms with each row's annotation (`None` without
    /// provenance).
    pub fn annotated_rows(&self) -> Vec<(Vec<Option<Term>>, i64, Option<Annotation>)> {
        if let Some(v) = self.pending_version() {
            return v
                .table
                .iter()
                .map(|(row, weight)| {
                    let terms = row.iter().map(|&id| v.terms.term(&v.snap, id)).collect();
                    (terms, weight, self.annotation(row))
                })
                .collect();
        }
        let Some(snap) = &self.snap else {
            return Vec::new();
        };
        self.result
            .iter()
            .map(|(r, w)| {
                (
                    r.iter().map(|&i| self.terms.term(snap, i)).collect(),
                    w,
                    self.annotation(r),
                )
            })
            .collect()
    }

    /// The result's rows with their annotations as the state keeps them, for tests.
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn raw_annotations(&self) -> Vec<(Vec<Option<Term>>, i64, Option<prov::Ann>)> {
        let Some(snap) = &self.snap else {
            return Vec::new();
        };
        self.result
            .iter()
            .map(|(r, w)| {
                (
                    r.iter().map(|&i| self.terms.term(snap, i)).collect(),
                    w,
                    (!self.prov.is_none()).then(|| prov::get(&self.ann, r, self.prov)),
                )
            })
            .collect()
    }

    /// The negative conditions that witnesses name ([`prov::Absence::node`]): each
    /// number with its operator, the variables it binds and the pattern that must have
    /// no match.
    pub fn conditions(&self) -> Vec<(u32, String)> {
        let mut out = Vec::new();
        if !self.prov.is_none() {
            self.root.conditions(&self.vars, &mut out);
        }
        out
    }

    /// The quads that fact keys name, read through the circuit's snapshot and access:
    /// each key with its subject, predicate, object and graph (`None`: the default
    /// graph), or `None` when the snapshot holds no quad of the circuit's patterns with
    /// that key, such as a quad removed since.
    #[allow(clippy::type_complexity)]
    pub fn resolve_facts(
        &self,
        keys: &[FactKey],
        control: &Control,
    ) -> Result<Vec<(FactKey, Option<([Term; 3], Option<Term>)>)>> {
        self.resolve_scan(keys, control, &mut 0, &mut self.scratch_lease())
    }

    /// [`resolve_facts`](Self::resolve_facts) with the number of quads its scans
    /// visited, which tests read.
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn resolve_counted(
        &self,
        keys: &[FactKey],
        control: &Control,
    ) -> (
        Result<Vec<(FactKey, Option<([Term; 3], Option<Term>)>)>>,
        u64,
    ) {
        let mut scanned = 0;
        let r = self.resolve_scan(keys, control, &mut scanned, &mut self.scratch_lease());
        (r, scanned)
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn resolve_scan(
        &self,
        keys: &[FactKey],
        control: &Control,
        scanned: &mut u64,
        credit: &mut super::budget::ScratchLease,
    ) -> Result<Vec<(FactKey, Option<([Term; 3], Option<Term>)>)>> {
        let slots = std::mem::size_of::<(FactKey, Option<([Term; 3], Option<Term>)>)>();
        credit.try_reserve((keys.len() as u64).saturating_mul(slots as u64))?;
        let mut scan = credit.sibling();
        // Allow for the two open-addressed tables, their load factors
        // and the next power of two in bucket counts.
        let index = std::mem::size_of::<(FactKey, [Id; 4])>() + std::mem::size_of::<FactKey>() + 2;
        scan.try_reserve((keys.len().max(4) as u64).saturating_mul(4 * index as u64))?;
        let mut found: FxHashMap<FactKey, [Id; 4]> = FxHashMap::default();
        let Some(snap) = self
            .pending_version()
            .map(|v| &v.snap)
            .or(self.snap.as_ref())
            .cloned()
        else {
            return Ok(keys.iter().map(|k| (*k, None)).collect());
        };
        let wanted: rustc_hash::FxHashSet<FactKey> = keys.iter().copied().collect();
        // Pattern constants and quads here are snapshot ids. The circuit's
        // local dictionary is unnecessary for this read-only scan.
        let mut terms = Terms::default();
        let vis = Vis::new(self.access.as_ref(), &snap);
        let p = Pass::new(
            snap.clone(),
            None,
            &[],
            &[],
            &mut terms,
            &vis,
            self.access.clone(),
            control,
            &self.vars,
        );
        // quads are hashed as the scan visits them, and the scan stops once every key
        // is found
        let mut seen = 0u64;
        for b in self.root.bgps() {
            if found.len() == wanted.len() {
                break;
            }
            let r = b.visit(&p, super::pass::Which::New, &mut |q| {
                seen += 1;
                if seen.is_multiple_of(1024) {
                    control.check()?;
                }
                let mut scratch = scan.sibling();
                let mut key = |i| {
                    p.terms
                        .key_budgeted(&snap, i, &mut scratch)
                        .map(Option::unwrap_or_default)
                };
                let g = (q[3] != Id::DEFAULT_GRAPH).then(|| key(q[3])).transpose()?;
                let k = FactKey::of_keys(&key(q[0])?, &key(q[1])?, &key(q[2])?, g.as_deref());
                if wanted.contains(&k) {
                    found.insert(k, q);
                }
                Ok(found.len() < wanted.len())
            });
            #[cfg(test)]
            {
                *scanned = p.scanned.get();
            }
            r?;
        }
        let _ = &scanned;
        drop(p);
        let mut term = |i| terms.term_budgeted(&snap, i, credit);
        let mut out = Vec::with_capacity(keys.len());
        for k in keys {
            let fact = if let Some(q) = found.get(k) {
                let g = if q[3] == Id::DEFAULT_GRAPH {
                    None
                } else {
                    term(q[3])?
                };
                match (term(q[0])?, term(q[1])?, term(q[2])?) {
                    (Some(s), Some(p), Some(o)) if q[3] == Id::DEFAULT_GRAPH || g.is_some() => {
                        Some(([s, p, o], g))
                    }
                    _ => None,
                }
            } else {
                None
            };
            out.push((*k, fact));
        }
        Ok(out)
    }

    /// The names of the result's columns.
    #[doc(hidden)]
    pub fn columns_charged(&self, lease: &mut super::budget::ScratchLease) -> Result<Vec<String>> {
        let bytes = self.root.schema.len() * std::mem::size_of::<String>()
            + self
                .root
                .schema
                .iter()
                .map(|&v| self.vars[v as usize].len())
                .sum::<usize>();
        lease.try_reserve(bytes as u64)?;
        Ok(self.columns())
    }

    pub fn columns(&self) -> Vec<String> {
        self.root
            .schema
            .iter()
            .map(|&v| self.vars[v as usize].clone())
            .collect()
    }

    pub fn plan(&self) -> PlanNode {
        self.root.plan(&self.vars)
    }

    /// Approximate retained bytes of the published immutable view version. The local
    /// term key backings it shares with the circuit's dictionary are left out, since
    /// [`Terms::bytes`] accounts for them. A version that a rebuild left without such a
    /// dictionary keeps them alive alone, so they count here until it drops.
    pub fn version_bytes(&self) -> u64 {
        self.version.as_ref().map_or(0, |v| {
            let shared = if self.shares_version_keys(v) {
                v.terms.key_storage_bytes()
            } else {
                0
            };
            v.retained_bytes().saturating_sub(shared)
        })
    }

    /// Whether `version`'s term table shares its key backings with the circuit's
    /// dictionary. A dictionary only appends keys, and a version freezes all of them, so
    /// its first and last keys decide.
    fn shares_version_keys(&self, version: &ViewVersion) -> bool {
        let Some(last) = version.terms.len().checked_sub(1) else {
            return true;
        };
        let same = |i: usize| match (version.terms.key_bytes(i), self.terms.key_bytes(i)) {
            (Some(a), Some(b)) => std::ptr::eq(a.as_ptr(), b.as_ptr()),
            _ => false,
        };
        same(0) && same(last)
    }

    /// Whether a new version may keep `prev`'s term table: it freezes every key of the
    /// circuit's dictionary and shares their backings.
    fn reuses_version_terms(&self, prev: &ViewVersion) -> bool {
        prev.terms.len() == self.terms.key_count() && self.shares_version_keys(prev)
    }

    pub(crate) fn published_bytes(&self) -> u64 {
        self.version
            .as_ref()
            .map_or(0, |version| version.published_bytes())
    }

    /// The mask is already charged through its preparation parent, and
    /// detached publications own their credit independently.
    fn accounted_bytes(&self) -> u64 {
        (self.root.bytes() + self.non_operator_bytes()).saturating_sub(self.detached_bytes())
    }

    fn detached_bytes(&self) -> u64 {
        if !self.budget.backs_publication() {
            return 0;
        }
        let version = if self.version_pool.is_some() {
            self.version_bytes()
        } else {
            0
        };
        version.saturating_add(self.terms.detached_bytes())
    }

    fn publication_installed(&self) {
        self.budget.set_publication_local(self.detached_bytes());
    }

    /// The approximate memory of the state and the result.
    pub fn bytes(&self) -> u64 {
        self.root.bytes()
            + self.non_operator_bytes()
            + self.evidence_mask.as_ref().map_or(0, |m| m.bytes)
    }

    fn non_operator_bytes(&self) -> u64 {
        self.result.bytes(self.root.schema.len())
            + self.terms.bytes()
            + self.version_bytes()
            + self.ann.result_bytes(self.root.schema.len())
            + self.facts.bytes()
            + self
                .reset_moves
                .as_ref()
                .map_or(0, |m| m.bytes(self.columns_len()))
            + self.slots.as_ref().map_or(0, SlotIndex::bytes)
    }

    fn columns_len(&self) -> usize {
        self.root
            .ordered()
            .and_then(|rows| rows.cols())
            .map_or(self.root.schema.len(), <[_]>::len)
    }

    /// The rows the next published table holds: the window's runs when the query
    /// orders its result, or else the result's rows of positive weight.
    fn version_row_count(&self) -> usize {
        if let Some(rows) = self.root.ordered() {
            rows.row_count()
        } else {
            self.result.iter().filter(|&(_, w)| w > 0).count()
        }
    }

    /// The scratch bytes [`Self::for_each_published_row`] allocates to project away the
    /// window's hidden sort keys.
    fn projection_scratch(&self) -> u64 {
        self.root
            .ordered()
            .and_then(|rows| rows.cols())
            .map_or(0, |cols| (cols.len() * std::mem::size_of::<Id>()) as u64)
    }

    /// Visit the rows the published table holds, in window order when the query orders
    /// its result.
    fn for_each_published_row(&self, f: &mut dyn FnMut(&[Id], i64)) {
        if let Some(rows) = self.root.ordered() {
            let cols = rows.cols();
            let mut buf = Vec::with_capacity(cols.map_or(0, <[_]>::len));
            let _ = rows.for_each_row(
                |r, n| -> std::result::Result<(), std::convert::Infallible> {
                    if n > 0 {
                        match cols {
                            None => f(r, n),
                            Some(cols) => {
                                buf.clear();
                                buf.extend(cols.iter().map(|c| c.map_or(Id::UNDEF, |i| r[i])));
                                f(&buf, n);
                            }
                        }
                    }
                    Ok(())
                },
            );
            return;
        }
        for (r, w) in self.result.iter() {
            if w > 0 {
                f(r, w);
            }
        }
    }

    /// Visit the rows of an ordered result from position `pos` on while `f` returns
    /// `true`, as [`Ordered::for_rows_from`](super::ops::Ordered::for_rows_from) does.
    fn for_published_rows_from(
        &self,
        pos: u64,
        place: &std::cell::Cell<(usize, u64)>,
        f: &mut dyn FnMut(&[Id], i64) -> bool,
    ) {
        let Some(rows) = self.root.ordered() else {
            return;
        };
        let cols = rows.cols();
        let mut buf = Vec::with_capacity(cols.map_or(0, <[_]>::len));
        rows.for_rows_from(pos, place, |r, n| match cols {
            None => f(r, n),
            Some(cols) => {
                buf.clear();
                buf.extend(cols.iter().map(|c| c.map_or(Id::UNDEF, |i| r[i])));
                f(&buf, n)
            }
        });
    }

    /// Choose how the next table is made. A pass's `changes` let it copy only the pages
    /// they touch of the current version's table. Without them, or when the changes
    /// reach a large share of the rows, every row goes to new pages. The plan's scratch
    /// is charged to `scratch`.
    fn plan_table<'a>(
        &self,
        changes: Option<&'a Changes>,
        scratch: &mut super::budget::ScratchLease,
    ) -> Result<TablePlan<'a>> {
        let fresh = |this: &Self| TablePlan::Fresh {
            rows: this.version_row_count(),
            delta: &[],
            changed: FxHashSet::default(),
        };
        let (Some(changes), Some(prev)) = (changes, self.version.as_ref()) else {
            return Ok(fresh(self));
        };
        let old = &prev.table;
        if self.ordered() {
            scratch.try_reserve(published::ordered_plan_scratch(old.pages().len()))?;
            let place = std::cell::Cell::default();
            let moved = self
                .root
                .ordered()
                .and_then(|rows| rows.window_moves())
                .and_then(|moves| {
                    OrderedPlan::from_moves(old, moves, |pos, f| {
                        self.for_published_rows_from(pos, &place, f);
                    })
                });
            if let Some(plan) = moved {
                return Ok(TablePlan::Ordered(plan));
            }
            let mut planner = OrderedPlanner::new(old);
            self.for_each_published_row(&mut |ids, n| planner.push(ids, n));
            return Ok(TablePlan::Ordered(planner.finish(old)));
        }
        let Some(index) = self.slots.as_ref() else {
            return Ok(fresh(self));
        };
        if changes.len() > (old.len() / 4).max(VIEW_PAGE_ROWS) {
            return Ok(fresh(self));
        }
        scratch.try_reserve(published::slot_plan_scratch(changes.len()))?;
        Ok(match SlotPlan::new(old, index, changes, &self.result) {
            Some(plan) => TablePlan::Slots(plan),
            None => fresh(self),
        })
    }

    /// Projected new allocation bytes needed to publish a [`ViewVersion`] by `plan`
    /// (matching [`Self::version_bytes`] for newly allocated pieces, and the slot index's
    /// growth).
    fn projected_version_alloc_bytes(
        &self,
        reuse_terms: bool,
        plan: &TablePlan<'_>,
    ) -> Result<u64> {
        let overflow = || super::budget::budget_error(sparkles_budget::ParentRefused::Overflow);
        let width = self.root.schema.len();
        let width_u64 = u64::try_from(width).map_err(|_| overflow())?;
        let (table_bytes, index_bytes) = match plan {
            TablePlan::Fresh { rows, .. } => {
                let pages = published::uniform_pages_bytes(width, *rows)?;
                let spine = ViewTable::spine_bytes_for(published::uniform_page_count(*rows), false);
                let index = if self.ordered() || !SlotIndex::worth(*rows) {
                    0
                } else {
                    SlotIndex::bytes_for(*rows)
                };
                (pages.checked_add(spine).ok_or_else(overflow)?, index)
            }
            TablePlan::Slots(plan) => (plan.alloc_bytes()?, plan.index_alloc_bytes()),
            TablePlan::Ordered(plan) => (plan.alloc_bytes()?, 0),
        };
        let has_pool = self.version_pool.is_some();
        let table_total = if has_pool {
            table_bytes.checked_add(16).ok_or_else(overflow)?
        } else {
            table_bytes
        };
        let cols_bytes = if self.version.is_some() {
            0
        } else {
            let names: u64 = self.root.schema.iter().try_fold(0u64, |acc, &v| {
                let len = u64::try_from(self.vars[v as usize].len()).map_err(|_| overflow())?;
                acc.checked_add(len).ok_or_else(overflow)
            })?;
            let slots = width_u64
                .checked_mul(std::mem::size_of::<String>() as u64)
                .ok_or_else(overflow)?;
            let base = slots.checked_add(names).ok_or_else(overflow)?;
            if has_pool {
                base.checked_add((32 + std::mem::size_of::<PublishedBytes>()) as u64)
                    .ok_or_else(overflow)?
            } else {
                base
            }
        };
        let reusing_terms = self
            .version
            .as_ref()
            .is_some_and(|prev| reuse_terms && self.reuses_version_terms(prev));
        let terms_bytes = if reusing_terms {
            0
        } else {
            self.terms.projected_frozen_bytes(has_pool)?
        };
        let version_hdr = if has_pool {
            (std::mem::size_of::<ViewVersion>() + 16 + std::mem::size_of::<PublishedBytes>() + 16)
                as u64
        } else {
            (std::mem::size_of::<ViewVersion>() + 64) as u64
        };
        version_hdr
            .checked_add(cols_bytes)
            .and_then(|n| n.checked_add(terms_bytes))
            .and_then(|n| n.checked_add(table_total))
            .and_then(|n| n.checked_add(index_bytes))
            .ok_or_else(overflow)
    }

    fn publish_fresh_version_budgeted(&mut self) -> Result<()> {
        self.publish_version_budgeted(false, None, 0)
    }

    fn publish_version_budgeted(
        &mut self,
        reuse_terms: bool,
        changes: Option<&Changes>,
        growth: u64,
    ) -> Result<()> {
        if !self.keep_result || self.snap.is_none() {
            self.version = None;
            self.slots = None;
            self.publication_installed();
            return Ok(());
        }
        #[cfg(test)]
        {
            self.version_publish_attempts += 1;
        }
        let mut scratch = self.budget.scratch_lease();
        scratch.try_reserve(self.projection_scratch())?;
        // a table that may lack the result's latest changes is made again from every row
        let indexed = changes.filter(|_| reuse_terms && !self.version_stale);
        let mut plan = self.plan_table(indexed, &mut scratch)?;
        if let TablePlan::Fresh {
            rows,
            delta,
            changed,
        } = &mut plan
            && !self.ordered()
            && let Some(changes) = changes
        {
            // Append-only rewrites and single-row changes need no table.
            // Only index keys that could shadow a row of the committed bag.
            let mut shadowed = 0;
            for (row, weight) in changes {
                let old = self.result.get(row);
                shadowed += usize::from(old > 0);
                *rows = *rows - usize::from(old > 0) + usize::from(old + weight > 0);
            }
            if shadowed != 0 && changes.len() > 1 {
                use sparkles_budget::sizes::{table_bytes_for, table_capacity};
                scratch.try_reserve(table_bytes_for::<&[Id]>(table_capacity(shadowed)) as u64)?;
                changed.reserve(shadowed);
                for (row, _) in changes {
                    if self.result.get(row) > 0 {
                        changed.insert(&row[..]);
                    }
                }
            }
            *delta = changes;
        }
        let alloc_bytes = self.projected_version_alloc_bytes(reuse_terms, &plan)?;
        let target = self
            .accounted_bytes()
            .checked_add(alloc_bytes)
            .and_then(|n| n.checked_add(growth))
            .ok_or_else(|| super::budget::budget_error(sparkles_budget::ParentRefused::Overflow))?;
        self.budget.try_reserve_pass_to_cover(target)?;
        self.publish_version_with_plan(reuse_terms, plan);
        drop(scratch);
        self.publication_installed();
        Ok(())
    }

    /// Make and install the next version by `plan`, whose bytes are admitted.
    fn publish_version_with_plan(&mut self, reuse_terms: bool, plan: TablePlan<'_>) {
        let Some(snap) = self.snap.clone().filter(|_| self.keep_result) else {
            self.version = None;
            self.slots = None;
            return;
        };
        #[cfg(test)]
        {
            self.version_allocs += 1;
        }
        let pool = self.version_pool.as_ref();
        let credit = |bytes| self.budget.detach_publication(bytes);
        let (columns, published_columns) = if let Some(prev) = &self.version {
            (prev.columns.clone(), prev.published_columns.clone())
        } else {
            let columns: Arc<[String]> = Arc::from_iter(
                self.root
                    .schema
                    .iter()
                    .map(|&v| self.vars[v as usize].clone()),
            );
            let bytes = columns.len() * std::mem::size_of::<String>()
                + columns.iter().map(String::capacity).sum::<usize>()
                + 32
                + std::mem::size_of::<PublishedBytes>();
            (
                columns,
                pool.map(|p| Arc::new(PublishedBytes::new(p, bytes as u64, credit(bytes as u64)))),
            )
        };
        let terms = match self.version.as_ref() {
            Some(prev) if reuse_terms && self.reuses_version_terms(prev) => prev.terms.clone(),
            _ => {
                let mut terms = self.terms.snapshot_in(pool, credit);
                terms.published = pool.map(|p| {
                    let bytes = terms.table_bytes() + 16;
                    PublishedBytes::new(p, bytes, credit(bytes))
                });
                Arc::new(terms)
            }
        };
        // Each new page carries its own charge, so a page that later versions share
        // returns its bytes only when the last version holding it drops.
        let seal = |mut page: ViewPage| {
            page.published = pool.map(|p| {
                let bytes = page.retained_bytes();
                PublishedBytes::new(p, bytes, credit(bytes))
            });
            Arc::new(page)
        };
        let share = |mut table: ViewTable| {
            table.published = pool.map(|p| {
                let bytes = table.spine_bytes() + 16;
                PublishedBytes::new(p, bytes, credit(bytes))
            });
            Arc::new(table)
        };
        let width = self.root.schema.len();
        let (table, slots) = match plan {
            TablePlan::Fresh {
                rows,
                delta,
                changed,
            } => {
                let table = share(published::fresh_table(
                    width,
                    rows,
                    |f| {
                        if delta.is_empty() {
                            self.for_each_published_row(f);
                            return;
                        }
                        for (row, w) in self.result.iter() {
                            let replaced = match delta {
                                [(key, _)] => key == row,
                                _ => changed.contains(&row[..]),
                            };
                            if w > 0 && !replaced {
                                f(row, w);
                            }
                        }
                        for (row, weight) in delta {
                            let w = self.result.get(row) + weight;
                            if w > 0 {
                                f(row, w);
                            }
                        }
                    },
                    seal,
                ));
                let slots = if self.ordered() || !SlotIndex::worth(rows) {
                    None
                } else {
                    SlotIndex::build(&table)
                };
                (table, slots)
            }
            TablePlan::Slots(plan) => {
                let mut slots = self.slots.take();
                let table = plan.apply(&mut slots, seal, share);
                (table, slots)
            }
            TablePlan::Ordered(plan) => {
                let place = std::cell::Cell::default();
                let table =
                    share(plan.apply(|pos, f| self.for_published_rows_from(pos, &place, f), seal));
                (table, None)
            }
        };
        let published = self.version_charge();
        self.slots = slots;
        self.version_stale = false;
        self.version = Some(Arc::new(ViewVersion {
            columns,
            commit: self.applied,
            snap,
            terms,
            table,
            evaluated_under: None,
            published,
            published_columns,
        }));
    }

    fn version_charge(&self) -> Option<Arc<PublishedBytes>> {
        self.version_pool.as_ref().map(|p| {
            let bytes = (std::mem::size_of::<ViewVersion>()
                + 16
                + std::mem::size_of::<PublishedBytes>()
                + 16) as u64;
            Arc::new(PublishedBytes::new(
                p,
                bytes,
                self.budget.detach_publication(bytes),
            ))
        })
    }

    pub(crate) fn set_version_pool(&mut self, pool: Option<Arc<AtomicU64>>) -> Result<()> {
        if let Some(pool) = pool {
            return self.attach_version_pool(pool, || Ok(()));
        }
        self.version_pool = None;
        self.version = None;
        self.slots = None;
        self.publication_installed();
        self.budget.abort_pass(self.accounted_bytes());
        Ok(())
    }

    pub(crate) fn attach_version_pool(
        &mut self,
        pool: Arc<AtomicU64>,
        persist: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        // A live-only circuit already has a version, so preserve it if new publication
        // admission fails when the first named view attaches.
        // The old index stays allocated until the attach commits or fails, so its charge
        // moves from the state to a lease that it keeps until then.
        let mut old_slots_lease = self
            .budget
            .move_state_to_scratch(self.slots.as_ref().map_or(0, SlotIndex::bytes))?;
        let mut scratch = self.budget.scratch_lease();
        let old_pool = self.version_pool.replace(pool);
        let old_bytes = self.version_bytes();
        let old_version = self.version.take();
        let old_slots = self.slots.take();
        self.publication_installed();
        let publish = (|| {
            if self.snap.is_none() {
                return Ok(());
            }
            scratch.try_reserve(self.projection_scratch())?;
            let plan = TablePlan::Fresh {
                rows: self.version_row_count(),
                delta: &[],
                changed: FxHashSet::default(),
            };
            let bytes = self.projected_version_alloc_bytes(false, &plan)?;
            let old_live_bytes = if old_pool.is_none() { old_bytes } else { 0 };
            let target = self
                .accounted_bytes()
                .saturating_add(old_live_bytes)
                .saturating_add(bytes);
            self.budget.try_reserve_pass_to_cover(target).map(|()| {
                self.publish_version_with_plan(false, plan);
                self.publication_installed();
            })
        })();
        let committed = publish
            .and_then(|()| self.budget.commit_pass(self.accounted_bytes()))
            .and_then(|()| persist());
        drop(scratch);
        if let Err(error) = committed {
            self.version_pool = old_pool;
            self.version = old_version;
            self.slots = old_slots;
            self.publication_installed();
            // the restored index's charge returns to the state with it
            let bytes = old_slots_lease.bytes();
            self.budget
                .handle()
                .move_scratch_to_pass(&mut old_slots_lease, bytes);
            self.budget.abort_pass(self.accounted_bytes());
            return Err(error);
        }
        drop(old_version);
        drop(old_slots);
        drop(old_slots_lease);
        Ok(())
    }

    /// Advance the version's commit and snapshot without copying rows or terms,
    /// pre-admitting any newly allocated version state against `self.budget`.
    fn bump_version_budgeted(&mut self, commit: u64, snap: Arc<Snapshot>) -> Result<()> {
        if !self.keep_result {
            self.version = None;
            self.publication_installed();
            return Ok(());
        }
        if self.version_stale {
            return self.publish_fresh_version_budgeted();
        }
        if let Some(prev) = self.version.as_ref() {
            let hdr = if self.version_pool.is_some() {
                (std::mem::size_of::<ViewVersion>()
                    + 16
                    + std::mem::size_of::<PublishedBytes>()
                    + 16) as u64
            } else {
                (std::mem::size_of::<ViewVersion>() + 64) as u64
            };
            let target = self.accounted_bytes().checked_add(hdr).ok_or_else(|| {
                super::budget::budget_error(sparkles_budget::ParentRefused::Overflow)
            })?;
            self.budget.try_reserve_pass_to_cover(target)?;
            let mut version = (**prev).clone();
            version.commit = commit;
            version.snap = snap;
            version.published = self.version_charge();
            self.version = Some(Arc::new(version));
            self.publication_installed();
            Ok(())
        } else {
            self.publish_fresh_version_budgeted()
        }
    }

    /// Update the published commit after checkpoint recovery or a skipped pass.
    pub(crate) fn set_applied(&mut self, commit: u64) -> Result<()> {
        let previous = std::mem::replace(&mut self.applied, commit);
        if let Some(snap) = &self.snap
            && self
                .version
                .as_ref()
                .is_none_or(|version| version.commit != commit)
        {
            let version = self.version.clone();
            if let Err(error) = self
                .bump_version_budgeted(commit, snap.clone())
                .and_then(|()| self.budget.commit_pass(self.accounted_bytes()))
            {
                self.applied = previous;
                self.version = version;
                self.publication_installed();
                self.budget.abort_pass(self.accounted_bytes());
                return Err(error);
            }
        }
        Ok(())
    }

    fn skip_to(&mut self, snap: Arc<Snapshot>) -> Result<ChargedAdvance> {
        let commit = snap.commit;
        let previous = self.snap.replace(snap);
        if let Err(error) = self.set_applied(commit) {
            self.snap = previous;
            return Err(error);
        }
        Ok(ChargedAdvance::Skipped)
    }

    /// Active support-aware evidence visibility key when this circuit was last evaluated.
    pub(crate) fn evidence_key(&self) -> Option<&str> {
        self.evidence_key.as_deref()
    }

    /// Managed publication generation when this circuit was last evaluated.
    pub(crate) fn managed_generation(&self) -> u64 {
        self.managed_generation
    }

    /// Coherent `(managed_generation, evidence_key)` stamp from the latest evaluation.
    pub(crate) fn evidence_stamp(&self) -> super::live::EvidenceStamp {
        super::live::EvidenceStamp {
            managed_gen: self.managed_generation,
            key: self.evidence_key.clone(),
            order: self.ordered().then_some(self.order_id),
        }
    }

    /// The name of the order of an ordered result's rows.
    pub(crate) fn order_id(&self) -> Option<u64> {
        self.ordered().then_some(self.order_id)
    }

    /// Record the evidence stamp restored alongside a recovered checkpoint or rebased result.
    pub(crate) fn set_evidence_stamp(&mut self, stamp: super::live::EvidenceStamp) {
        self.managed_generation = stamp.managed_gen;
        self.evidence_key = stamp.key;
    }

    /// Move the evidence stamp out alongside a rebased circuit's retained result.
    pub(crate) fn take_evidence_stamp(&mut self) -> super::live::EvidenceStamp {
        super::live::EvidenceStamp {
            managed_gen: std::mem::take(&mut self.managed_generation),
            key: self.evidence_key.take(),
            order: None,
        }
    }

    fn pass<'a>(
        &'a mut self,
        snap: Arc<Snapshot>,
        old: Option<Arc<Snapshot>>,
        added: &'a [[Id; 4]],
        removed: &'a [[Id; 4]],
        vis: &'a Vis,
        control: &'a Control,
    ) -> Result<(Pass<'a>, &'a mut Node)> {
        self.budget.set_local_limit(self.max_memory_bytes);
        let budget_handle = self.budget.handle();
        let pool = self.pool.clone();
        let mut p = Pass::new(
            snap,
            old,
            added,
            removed,
            &mut self.terms,
            vis,
            self.access.clone(),
            control,
            &self.vars,
        );
        p.max_memory_bytes = self.max_memory_bytes;
        p.budget = Some(budget_handle);
        p.pool = pool;
        p.base = self.base.clone();
        // Initialization delegates to the query engine. Only the native
        // delta needs IDs, with the same alias semantics as Ctx::graph_id.
        if self.merged_bgp && p.old.is_some() {
            let mut ids = [Id::UNDEF; crate::inference::MERGE_LIMIT];
            for (slot, graph) in ids
                .iter_mut()
                .zip(&self.inference.as_ref().unwrap().default_graph_extra)
            {
                if graph == sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI {
                    *slot = Id::DEFAULT_GRAPH;
                    continue;
                }
                let mut lease = p.scratch_lease();
                *slot = p
                    .new
                    .lookup_iri_controlled(
                        graph,
                        &mut |bytes| lease.try_set(bytes as u64),
                        &mut || p.check_control(),
                    )?
                    .unwrap_or(Id::UNDEF);
            }
            p.merged_graphs = Some(ids);
        }
        if !self.inferred_plan || self.merged_bgp {
            p.inference = self.inference.clone();
        }
        if let Some(m) = self.aggregate_errors {
            p.aggregate_errors = m;
        }
        p.prov = self.prov;
        if !self.prov.is_none() {
            p.facts = Some(std::cell::RefCell::new(&mut self.facts));
        }
        Ok((p, &mut self.root))
    }

    /// Run the root's delta, with annotations when the circuit keeps them, pre-admitting
    /// consolidation and returning leases reconciled to the returned buffers.
    #[allow(clippy::type_complexity)]
    fn run_delta(
        root: &mut Node,
        p: &mut Pass,
    ) -> Result<(
        Changes,
        super::budget::ScratchLease,
        Option<(AChanges, super::budget::ScratchLease)>,
    )> {
        p.log_paths = true;
        let width = root.schema.len();
        let budget = p.budget_handle();
        if p.prov.is_none() {
            let raw = root.delta(p)?;
            let mut out_lease = p.take_output_lease();
            let out = consolidate_budgeted(raw, width, budget, &mut out_lease)?;
            return Ok((out, out_lease, None));
        }
        let raw = root.delta_a(p)?;
        let raw_lease = p.take_output_lease();
        let (w, w_lease, a, a_lease) = split_budgeted(raw, width, budget, raw_lease)?;
        Ok((w, w_lease, Some((a, a_lease))))
    }

    /// Admit every new key before installing a consolidated delta. The
    /// previous keys remain live until the publication commits.
    fn result_growth(&self, out: &Changes) -> u64 {
        if !self.keep_result {
            return 0;
        }
        let added = out.iter().filter(|(r, _)| self.result.get(r) == 0).count();
        (added as u64).saturating_mul(super::zset::row_bytes(self.root.schema.len()))
    }

    /// Move build output rows into `self.result`, transferring moved row payload credit
    /// from `out_lease` into `pass_bytes` and pre-admitting hash-table slot growth.
    fn install_build_result_budgeted(
        &mut self,
        out: Changes,
        out_lease: &mut super::budget::ScratchLease,
        check: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        if !self.keep_result {
            drop(out);
            return Ok(());
        }
        let width = self.root.schema.len();
        let r_bytes = super::zset::row_bytes(width);
        let row_payload = (width as u64) * 8;
        let handle = self.budget.handle();
        let mut pass_reserved = 0u64;
        let mut z = ZSet::new();
        for (i, (r, w)) in out.into_iter().enumerate() {
            if i.is_multiple_of(256) {
                check()?;
            }
            if w == 0 {
                continue;
            }
            if z.get(&r) == 0 {
                let needed = (z.len() as u64 + 1).saturating_mul(r_bytes);
                if needed > pass_reserved {
                    let delta = needed - pass_reserved;
                    let moved = handle.move_scratch_to_pass(out_lease, delta.min(row_payload));
                    let rem = delta - moved;
                    if rem > 0 {
                        handle.try_reserve_pass(rem)?;
                    }
                    pass_reserved = needed;
                }
            }
            z.add(r, w);
            let cur = z.bytes(width);
            if cur < pass_reserved {
                handle.release_pass(pass_reserved - cur);
                pass_reserved = cur;
            }
        }
        check()?;
        self.result = z;
        Ok(())
    }

    /// Add the annotations' changes to the result's, pre-admitting retained annotation
    /// map growth before mutating `self.ann`.
    fn absorb_budgeted(
        &mut self,
        a: Option<AChanges>,
        mut undo: Option<&mut prov::ResultUndo>,
    ) -> Result<()> {
        let Some(a) = a else {
            return Ok(());
        };
        if !self.keep_result {
            return Ok(());
        }
        let width = self.root.schema.len();
        let base = self.ann.result_bytes(width);
        let mut pass_reserved = 0u64;
        let handle = self.budget.handle();
        for (r, _, d) in a {
            if d.is_zero() {
                continue;
            }
            // On the first logged write, the working copy has only enough
            // room for its live entries. Later updates use its actual capacity.
            let first = undo
                .as_ref()
                .is_some_and(|log| !log.entries.contains_key(&r));
            let extra = super::ops::annotation_growth_for(
                &self.ann,
                &r,
                &d,
                first,
                self.prov.max_witnesses(),
            );
            let target = self.ann.result_bytes(width).saturating_add(extra);
            let needed = target.saturating_sub(base);
            if needed > pass_reserved {
                handle.try_reserve_pass(needed - pass_reserved)?;
                pass_reserved = needed;
            }
            if let Some(log) = &mut undo {
                self.ann.absorb_logged(r, d, self.prov, log, first)?;
            } else {
                prov::absorb_row_state(&mut self.ann, &r, d, self.prov);
            }
            let needed = self.ann.result_bytes(width).saturating_sub(base);
            if needed < pass_reserved {
                handle.release_pass(pass_reserved - needed);
                pass_reserved = needed;
            }
        }
        Ok(())
    }

    /// Evaluate the circuit from scratch at `snap`.
    pub fn build(&mut self, snap: Arc<Snapshot>, control: &Control) -> Result<()> {
        let result = self.build_inner(snap, control, None);
        self.drain_standalone();
        result
    }

    /// Build a transient circuit for eager row decoding. Only shared views need an
    /// immutable version, so a fallback keeps the installed result and term dictionary.
    pub(super) fn build_for_read(
        &mut self,
        snap: Arc<Snapshot>,
        control: &Control,
        checks: super::pass::BuildChecks<'_>,
    ) -> Result<()> {
        let result = self.build_inner(snap, control, Some(checks));
        self.drain_standalone();
        result
    }

    /// Evaluate the query at `snap`. A failure leaves the state empty, and a circuit that
    /// a failed pass left waiting for a rebuild still waits for one, so that the next
    /// pass evaluates the query again instead of applying changes to the empty state.
    fn build_inner(
        &mut self,
        snap: Arc<Snapshot>,
        control: &Control,
        read_checks: Option<super::pass::BuildChecks<'_>>,
    ) -> Result<()> {
        let pending = self.rebuild_pending;
        let result = self.build_state(snap, control, read_checks);
        match &result {
            Ok(()) => {
                self.rebuild_pending = false;
                self.order_id = new_order_id();
            }
            Err(_) => self.rebuild_pending = pending,
        }
        result
    }

    /// Install the schema-dependent tree before either building or decoding
    /// its state. Recovery only uses a schema at the checkpoint's own commit.
    pub(crate) fn prepare_inference(&mut self, snap: &Snapshot, control: &Control) -> Result<()> {
        if let (Some(query), Some(inf)) = (&self.inferred_query, &self.inference) {
            let plan =
                crate::inference::inferred_plan(query, inf, snap, control, self.prov.is_none())?;
            self.merged_bgp = plan.as_ref().is_some_and(|(_, merged)| *merged);
            self.inferred_plan = plan.is_some();
            let plan = match plan {
                Some((plan, _)) => plan,
                None => crate::compile(query, Some(inf.reason()))?,
            };
            let planned = Self::new(plan, self.access.clone());
            if self.columns() != planned.columns() {
                return Err(crate::error(
                    "view-failed",
                    "inference changed the result columns",
                ));
            }
            self.vars = planned.vars;
            self.root = planned.root;
            self.template_columns = planned.template_columns;
            self.footprint = planned.footprint;
            if !self.prov.is_none() {
                self.set_provenance(self.prov)?;
            }
        }
        Ok(())
    }

    fn build_state(
        &mut self,
        snap: Arc<Snapshot>,
        control: &Control,
        read_checks: Option<super::pass::BuildChecks<'_>>,
    ) -> Result<()> {
        self.clear_moves();
        self.root.clear();
        self.result = ZSet::new();
        self.terms = Terms::default();
        self.ann = AnnMap::default();
        self.facts.clear();
        self.evidence_mask = None;
        self.version = None;
        self.slots = None;
        self.publication_installed();
        self.prepare_inference(&snap, control)?;
        // the schema may have changed in changes no pass saw
        self.resolved = None;
        self.schema_resolved = None;
        self.budget.shrink_state_to(0);
        // An accumulator over stateless operators keeps neither result rows nor
        // operator state, so building it needs no full scan of the store.
        if !self.keep_result && self.prov.is_none() && self.root.is_stateless() {
            if let Err(e) = control.check() {
                self.clear_state();
                return Err(e);
            }
            if self.access.as_ref().is_some_and(|a| !a.reads_everything()) {
                (self.managed_generation, self.evidence_key) = snap.evidence_visibility_stamp();
            }
            self.applied = snap.commit;
            self.snap = Some(snap);
            self.last = PassStats::default();
            return Ok(());
        }
        // Freeze the live evidence configuration and its managed generation once before
        // deciding whether to mask so `evidence_key`, `managed_generation`, and every
        // downstream evaluation (including `Pass::ctx` expression masking and
        // `Pass::evaluate` recomputes on the no-policy path) observe the exact same
        // `ManagedVersion`. Unrestricted circuits skip pinning so they add zero overhead.
        // Keep the original unpinned `snap` in `self.snap` for subsequent drift detection.
        let mut prepared_mask = None;
        let (ev_gen, ev_key, eval_snap) =
            match self.access.as_ref().filter(|a| !a.reads_everything()) {
                Some(a) => {
                    let frozen_snap = snap.pin_live_evidence();
                    let ev_gen = frozen_snap.managed_generation();
                    let ev_key = frozen_snap.evidence_visibility_key();
                    let eval_snap = if frozen_snap.has_evidence_projection_or_unavailable() {
                        self.budget.set_local_limit(self.max_memory_bytes);
                        let local_limit = self
                            .budget
                            .handle()
                            .remaining_local()
                            .or(self.max_memory_bytes)
                            .unwrap_or(u64::MAX);
                        let (parent, grant) = self
                            .budget
                            .handle()
                            .preparation_parent(self.pool.as_ref())?;
                        let prep = sparkles_core::access::Preparation::with_parent(
                            control.clone(),
                            local_limit,
                            parent,
                            grant,
                        )?;
                        let prep = if let Some(checks) = read_checks {
                            (checks.check)()?;
                            prep.with_query_controls(
                                None,
                                Some(checks.cancellation.clone()),
                                control.deadline,
                            )?
                        } else {
                            prep
                        };
                        let prepared = if crate::runtime::support::patterned(a) {
                            sparkles_core::view_contract::bridge::prepare_view_read(
                                a,
                                &frozen_snap,
                                &prep,
                            )?
                        } else {
                            a.masked_controlled(&frozen_snap, &prep)?
                        };
                        let masked = prepared.snapshot_arc();
                        prepared_mask = Some(crate::runtime::support::BuildMask {
                            view: prepared,
                            bytes: prep.limit() - prep.available_bytes(),
                        });
                        masked
                    } else {
                        frozen_snap
                    };
                    (ev_gen, ev_key, eval_snap)
                }
                None => (0, None, snap.clone()),
            };
        #[cfg(test)]
        circuit_test_hook(CircuitTestPhase::AfterBuildSample);
        let vis = Vis::new(self.access.as_ref(), &eval_snap);
        let (mut p, root) = self.pass(eval_snap, None, &[], &[], &vis, control)?;
        p.build_checks = read_checks;
        let width = root.schema.len();
        let budget = p.budget_handle();
        let res = if p.prov.is_none() {
            root.init(&mut p).map(|out| {
                let out_lease = p.take_output_lease();
                (out, out_lease, None)
            })
        } else {
            root.init_a(&mut p).and_then(|a| {
                let raw_lease = p.take_output_lease();
                let (w, w_lease, a, a_lease) = split_budgeted(a, width, budget, raw_lease)?;
                Ok((w, w_lease, Some((a, a_lease))))
            })
        };
        let stats = p.stats;
        #[cfg(test)]
        let (scanned, estimated) = (p.scanned.get(), p.estimated.get());
        drop(p);
        if self.keep_result
            && read_checks.is_none()
            && self
                .access
                .as_deref()
                .is_some_and(crate::runtime::support::patterned)
        {
            self.evidence_mask = prepared_mask.take().map(Arc::new);
        }
        drop(prepared_mask);
        let (out, mut out_lease, ann) = match res {
            Ok(v) => v,
            Err(e) => {
                self.clear_state();
                return Err(e);
            }
        };
        #[cfg(test)]
        {
            self.build_scanned = scanned;
            self.build_estimated = estimated;
        }
        let mut check = || {
            if let Some(checks) = read_checks {
                control.check()?;
                (checks.check)()?;
            }
            Ok(())
        };
        if let Err(e) = self.install_build_result_budgeted(out, &mut out_lease, &mut check) {
            drop(ann);
            self.clear_state();
            drop(out_lease);
            return Err(e);
        }
        // `out` has been consumed and dropped by `install_build_result_budgeted`.
        drop(out_lease);
        self.ann.clear();
        if let Some((a, a_lease)) = ann {
            let res = self.absorb_budgeted(Some(a), None);
            drop(a_lease);
            if let Err(e) = res {
                self.clear_state();
                return Err(e);
            }
        }
        let prev_applied = self.applied;
        self.applied = snap.commit;
        self.snap = Some(snap);
        self.evidence_key = ev_key;
        self.managed_generation = ev_gen;
        self.last = stats;
        let finish = (|| {
            let bytes = if read_checks.is_some() {
                check()?;
                let bytes = (self.root.bytes_checked(&mut check)? + self.non_operator_bytes())
                    .saturating_sub(self.detached_bytes());
                check()?;
                bytes
            } else {
                self.publish_fresh_version_budgeted()?;
                self.accounted_bytes()
            };
            self.budget.commit_pass(bytes)
        })();
        if let Err(e) = finish {
            self.applied = prev_applied;
            self.clear_state();
            return Err(e);
        }
        Ok(())
    }

    /// Move the state to the id space of `to` (a new generation, or terms the store
    /// now holds that the circuit held as local ids), through the checkpoint encoding.
    fn remap(&mut self, from: &Arc<Snapshot>, to: &Arc<Snapshot>) -> Result<()> {
        let (body, lease) = self.encode_charged(from)?;
        let result = self.retaining_publication(|c| c.decode_inner(&body, to));
        drop(body);
        drop(lease);
        result
    }

    /// The state as checkpoint bytes, its terms read from `snap`.
    pub fn encode(&self, snap: &Snapshot) -> Result<Vec<u8>> {
        let body = self.encode_charged(snap).map(|(body, _lease)| body);
        self.drain_standalone();
        body
    }

    pub(crate) fn encode_charged(
        &self,
        snap: &Snapshot,
    ) -> Result<(Vec<u8>, super::budget::ScratchLease)> {
        if self.rebuild_pending {
            return Err(Error::Corrupt(
                "cannot checkpoint an incremental view pending rebuild after a failed pass".into(),
            ));
        }
        let mut w = Writer::with_admission(snap, &self.terms, self.scratch_lease());
        w.zset(&self.result)?;
        self.root.save(&mut w)?;
        if !self.prov.is_none() {
            prov::save_map(&mut w, &self.ann)?;
        }
        w.finish_charged()
    }

    /// Load a state written by [`encode`](Self::encode) into the id space of `snap`.
    pub fn decode(&mut self, body: &[u8], snap: &Arc<Snapshot>) -> Result<()> {
        self.budget.set_local_limit(self.max_memory_bytes);
        let mut body_lease = self.budget.scratch_lease();
        let result = body_lease
            .try_reserve(body.len() as u64)
            .and_then(|()| self.decode_with_input_charged(body, snap));
        drop(body_lease);
        self.drain_standalone();
        result
    }

    /// Like [`decode`](Self::decode), when the caller already holds a [`ScratchLease`]
    /// covering `body` for its lifetime (such as a pre-admitted checkpoint file buffer).
    pub(crate) fn decode_with_input_charged(
        &mut self,
        body: &[u8],
        snap: &Arc<Snapshot>,
    ) -> Result<()> {
        self.budget.set_local_limit(self.max_memory_bytes);
        if self.rebuild_pending {
            return self.retaining_publication(|c| c.decode_inner(body, snap));
        }
        self.decode_inner(body, snap)
    }

    fn retaining_publication<T>(&mut self, run: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        // Decoding replaces all state. Keep the publication (including its
        // dictionary backings) charged independently until it succeeds.
        let held = self.hold_publication()?;
        let result = run(self);
        if result.is_err() {
            self.restore_published(held);
        }
        result
    }

    fn decode_inner(&mut self, body: &[u8], snap: &Arc<Snapshot>) -> Result<()> {
        self.root.clear();
        self.result = ZSet::new();
        self.terms = Terms::default();
        self.ann = AnnMap::default();
        self.facts.clear();
        self.evidence_mask = None;
        self.version = None;
        self.slots = None;
        self.rebuild_pending = false;
        self.publication_installed();
        self.budget.shrink_state_to(0);
        let budget_handle = self.budget.handle();
        let decoded = (|| {
            let mut terms = Terms::default();
            let mut r = Reader::with_budget(body, snap, &mut terms, Some(budget_handle))?;
            self.result = r.zset()?;
            self.root.load(&mut r)?;
            if !self.prov.is_none() {
                self.ann = prov::load_map(&mut r, self.prov)?;
            }
            // ids change with the id space
            self.facts.clear();
            if !r.done() {
                return Err(Error::Corrupt("a view's state has trailing bytes".into()));
            }
            self.terms = terms;
            Ok(())
        })();
        if let Err(e) = decoded {
            self.clear_state();
            return Err(e);
        }
        self.snap = Some(snap.clone());
        self.resolved = None;
        self.schema_resolved = None;
        if let Err(e) = self.publish_fresh_version_budgeted() {
            self.clear_state();
            return Err(e);
        }
        if let Err(e) = self.budget.commit_pass(self.accounted_bytes()) {
            self.clear_state();
            return Err(e);
        }
        Ok(())
    }

    /// Evaluate again at `d.snapshot` and return the change of the result.
    pub fn reset(&mut self, d: &DeltaSet, control: &Control) -> Result<Changes> {
        let result = self.reset_charged(d, control).map(|(diff, _lease)| diff);
        self.drain_standalone();
        result
    }

    /// Like [`reset`](Self::reset), returning the [`ScratchLease`] covering the diff
    /// vector so the caller keeps it charged while consuming it.
    pub(crate) fn reset_charged(
        &mut self,
        d: &DeltaSet,
        control: &Control,
    ) -> Result<(Changes, super::budget::ScratchLease)> {
        let snap = d.snapshot.clone();
        if !self.keep_result {
            // no result to compare with: the change is not known
            self.build_inner(snap, control, None)?;
            return Ok((Vec::new(), self.budget.scratch_lease()));
        }
        if self.rebuild_pending {
            return self.rebuild_against_published(snap, control);
        }
        // the old result in the new id space, to compare with
        if let Some(prev) = self.snap.clone()
            && (prev.generation.uid != snap.generation.uid || !self.terms.is_empty())
        {
            self.remap(&prev, &snap)?;
        }
        let from = self.applied;
        self.budget.set_local_limit(self.max_memory_bytes);
        let mut old_order = self.capture_order();
        let old_order_id = self.order_id;
        let width = self.root.schema.len();
        let before_bytes =
            self.result
                .bytes(width)
                .saturating_add(self.terms.bytes().saturating_sub(
                    if self.budget.backs_publication() {
                        self.terms.detached_bytes()
                    } else {
                        0
                    },
                ));
        // Declare `before_lease` before `before` and `old_terms` so Rust drops payloads
        // strictly before releasing their scratch credit on every exit path.
        let before_lease = self.budget.move_state_to_scratch(before_bytes)?;
        let before = std::mem::take(&mut self.result);
        let old_terms = std::mem::take(&mut self.terms);
        self.build_inner(snap.clone(), control, None)?;
        let mut diff_lease = self.budget.scratch_lease();
        let diff = if old_terms.is_empty() {
            let diff = Self::minus_budgeted(
                &self.result,
                &before,
                width,
                &mut diff_lease,
                &Control::none(),
            )?;
            drop(old_terms);
            drop(before);
            drop(before_lease);
            diff
        } else {
            // local ids of the old result must mean what the new ones mean
            let mut remapped_lease = self.budget.scratch_lease();
            let mut before_keys = ZSet::new();
            let rekey = |terms: &mut Terms, r: &Row| -> Row {
                r.iter()
                    .map(|&i| {
                        if i.tag() == sparkles_core::id::Tag::Local {
                            old_terms
                                .term(&snap, i)
                                .map_or(Id::UNDEF, |t| terms.intern(&snap, &t))
                        } else {
                            i
                        }
                    })
                    .collect()
            };
            if let Some((rows, _)) = &mut old_order {
                for (row, _) in rows {
                    *row = rekey(&mut self.terms, row);
                }
            }
            for (idx, (r, w)) in before.iter().enumerate() {
                let row = rekey(&mut self.terms, r);
                let next_bytes =
                    (before_keys.len() as u64 + 1).saturating_mul(super::zset::row_bytes(width));
                if next_bytes > remapped_lease.bytes() {
                    remapped_lease.try_set(next_bytes)?;
                }
                before_keys.add(row, w);
                if idx % 1024 == 1023 {
                    self.budget.try_set_state(self.accounted_bytes())?;
                }
            }
            self.budget.try_set_state(self.accounted_bytes())?;
            drop(old_terms);
            drop(before);
            drop(before_lease);
            let diff = Self::minus_budgeted(
                &self.result,
                &before_keys,
                width,
                &mut diff_lease,
                &Control::none(),
            )?;
            drop(before_keys);
            drop(remapped_lease);
            diff
        };
        if let Err(e) = self.budget.try_set_state(self.accounted_bytes()) {
            drop(diff);
            drop(diff_lease);
            return Err(e);
        }
        if let Some((old, lease)) = old_order {
            self.report_reset_moves(&old, lease, (from, old_order_id), control);
        }
        Ok((diff, diff_lease))
    }

    /// Report the moves from the rows `old` to those of the evaluation that has just
    /// ended. The order then keeps its name `order_id`, since a client that applies the
    /// moves holds the new order. Without the memory for them the order has a new name.
    ///
    /// It also has one when the rows moved although the commit `from` is still the
    /// circuit's. A client that names that commit and the old order may hold the rows of
    /// either evaluation, and nothing else would tell it that they moved.
    fn report_reset_moves(
        &mut self,
        old: &[(Row, u64)],
        lease: super::budget::ScratchLease,
        (from, order_id): (u64, u64),
        control: &Control,
    ) {
        let Some(moves) = self.order_since(old, lease, control) else {
            return;
        };
        let moved = !(moves.removed.is_empty() && moves.added.is_empty());
        self.reset_moves = Some(moves);
        if self.budget.try_set_state(self.accounted_bytes()).is_ok() {
            if !(moved && from == self.applied) {
                self.order_id = order_id;
            }
        } else {
            self.reset_moves = None;
        }
    }

    /// The rows of an ordered result in order, without its hidden key columns, for an
    /// evaluation that then reports the moves from them. `None` when the operators do
    /// not hold the result's order or the budget does not hold a copy.
    fn capture_order(&self) -> Option<(Vec<(Row, u64)>, super::budget::ScratchLease)> {
        let ordered = self.root.ordered()?;
        let cols = ordered.cols();
        let n = ordered.row_count();
        let bytes = n as u64
            * (std::mem::size_of::<(Row, u64)>() as u64
                + super::zset::row_bytes(self.columns_len()));
        let mut lease = self.budget.scratch_lease();
        lease.try_reserve(bytes).ok()?;
        let mut rows = Vec::with_capacity(n);
        let mut copies = 0i64;
        let _ = ordered.for_each_row(|row, n| {
            copies += n;
            let row = cols.map_or_else(
                || row.clone(),
                |cols| {
                    cols.iter()
                        .map(|c| c.map_or(Id::UNDEF, |i| row[i]))
                        .collect()
                },
            );
            rows.push((row, n as u64));
            Ok::<_, std::convert::Infallible>(())
        });
        // a circuit that took over another's result has not evaluated its own order
        (copies == self.result.total()).then_some((rows, lease))
    }

    /// The moves from the captured rows `old` to the ordered result's.
    fn order_since(
        &self,
        old: &[(Row, u64)],
        mut lease: super::budget::ScratchLease,
        control: &Control,
    ) -> Option<Moves> {
        let (new, _held) = self.capture_order()?;
        let width = self.columns_len();
        sequence_moves(&mut || control.check(), old, &new, width, &mut lease).ok()
    }

    fn hold_publication(&mut self) -> Result<HeldPublication> {
        // The version's charge follows it out of the state while the evaluation runs.
        // Its key backings go with it, since the evaluation drops the dictionary that
        // paid for them while the version keeps them alive.
        let held_bytes = if self.budget.backs_publication() && self.version_pool.is_some() {
            0
        } else {
            self.version.as_ref().map_or(0, |v| v.retained_bytes())
        };
        let bytes = held_bytes.saturating_add(self.ann.result_bytes(self.root.schema.len()));
        let lease = self.budget.move_state_to_scratch(bytes)?;
        Ok(HeldPublication {
            version: self.version.take(),
            annotations: std::mem::take(&mut self.ann),
            applied: self.applied,
            lease,
        })
    }

    /// Evaluate the query again after a failed pass, and compare the new result with the
    /// last version a pass published. A retry can itself fail after clearing the
    /// result, so only the publication is a stable baseline. The published version stays
    /// with the circuit until the evaluation and the comparison succeed, so that a
    /// failure, such as a cancelled evaluation or comparison, discards the rebuild's
    /// state and leaves the rebuild pending and readers on the last version, and the next
    /// attempt compares with the same version.
    fn rebuild_against_published(
        &mut self,
        snap: Arc<Snapshot>,
        control: &Control,
    ) -> Result<(Changes, super::budget::ScratchLease)> {
        self.budget.set_local_limit(self.max_memory_bytes);
        let order_id = self.order_id;
        let held = self.hold_publication()?;
        self.slots = None;
        self.publication_installed();
        if let Err(e) = self.build_inner(snap.clone(), control, None) {
            self.restore_published(held);
            return Err(e);
        }
        let diff = self
            .minus_published(held.version.as_deref(), &snap, control)
            .and_then(|diff| control.check().map(|()| diff));
        match diff {
            Ok((diff, lease, old)) => {
                if let Some((old, old_lease)) = old {
                    self.report_reset_moves(&old, old_lease, (held.applied, order_id), control);
                }
                Ok((diff, lease))
            }
            Err(e) => {
                // the rebuilt state and the keys the comparison added go with the
                // version the rebuild published
                self.clear_state();
                self.order_id = order_id;
                self.restore_published(held);
                Err(e)
            }
        }
    }

    /// The new result minus the rows of `published`, whose ids are moved to the new id
    /// space: its local ids, and after a new generation its store ids, go through their
    /// terms. Each decoded term and each key the new dictionary gains is admitted before
    /// it is allocated, and `control` is checked as the rows are read. For an ordered
    /// result the version's rows come back in order beside the difference, unless the
    /// budget does not hold them.
    #[allow(clippy::type_complexity)]
    fn minus_published(
        &mut self,
        published: Option<&ViewVersion>,
        snap: &Arc<Snapshot>,
        control: &Control,
    ) -> Result<(
        Changes,
        super::budget::ScratchLease,
        Option<(Vec<(Row, u64)>, super::budget::ScratchLease)>,
    )> {
        use sparkles_core::id::Tag;
        let width = self.root.schema.len();
        let mut order = published.filter(|_| self.ordered()).and_then(|v| {
            let mut lease = self.budget.scratch_lease();
            let row = std::mem::size_of::<(Row, u64)>() as u64 + super::zset::row_bytes(width);
            lease.try_reserve(v.table.len() as u64 * row).ok()?;
            Some((Vec::with_capacity(v.table.len()), lease))
        });
        let mut before_lease = self.budget.scratch_lease();
        // the dictionary's growth, which joins the state once every row is read
        let mut keys_lease = self.budget.scratch_lease();
        let mut decode_lease = self.budget.scratch_lease();
        let mut temp_lease = self.budget.scratch_lease();
        let mut before = ZSet::new();
        if let Some(v) = published {
            let same_generation = v.snap.generation.uid == snap.generation.uid;
            let terms = &mut self.terms;
            let mut remap = |i: Id| -> Result<Id> {
                let through_term = match i.tag() {
                    Tag::Local => true,
                    Tag::Vocab | Tag::Delta => !same_generation,
                    _ => false,
                };
                if !through_term {
                    return Ok(i);
                }
                let term = v.terms.term_budgeted(&v.snap, i, &mut decode_lease)?;
                let id = match &term {
                    None => Ok(Id::UNDEF),
                    Some(t) => terms.intern_budgeted(
                        snap,
                        t,
                        |grow, n| {
                            if grow {
                                temp_lease.try_reserve(n as u64)
                            } else {
                                temp_lease.release(n as u64);
                                Ok(())
                            }
                        },
                        |grow, n| {
                            if grow {
                                keys_lease.try_reserve(n as u64)
                            } else {
                                keys_lease.release(n as u64);
                                Ok(())
                            }
                        },
                        || super::budget::budget_error(sparkles_budget::ParentRefused::Overflow),
                    ),
                };
                drop(term);
                decode_lease.release(decode_lease.bytes());
                id
            };
            for (idx, (r, w)) in v.table.iter().enumerate() {
                if idx.is_multiple_of(1024) {
                    #[cfg(test)]
                    circuit_test_hook(CircuitTestPhase::CompareRows);
                    control.check()?;
                }
                let next_bytes =
                    (before.len() as u64 + 1).saturating_mul(super::zset::row_bytes(width));
                if next_bytes > before_lease.bytes() {
                    before_lease.try_set(next_bytes)?;
                }
                let row = r.iter().map(|&i| remap(i)).collect::<Result<Row>>()?;
                if let Some((rows, _)) = &mut order {
                    rows.push((row.clone(), w.unsigned_abs()));
                }
                before.add(row, w);
            }
        }
        control.check()?;
        let keys = keys_lease.bytes();
        self.budget
            .handle()
            .move_scratch_to_pass(&mut keys_lease, keys);
        self.budget.commit_pass(self.accounted_bytes())?;
        let mut diff_lease = self.budget.scratch_lease();
        let diff = Self::minus_budgeted(&self.result, &before, width, &mut diff_lease, control)?;
        drop(before);
        drop(before_lease);
        Ok((diff, diff_lease, order))
    }

    /// Put back the version that a rebuild after a failed pass compared with, when the
    /// rebuild failed: readers keep reading it, the next pass evaluates the query again,
    /// and the version it publishes is made from every row. The version holds its key
    /// backings alone, so [`Self::version_bytes`] keeps them charged until it drops.
    fn restore_published(&mut self, mut held: HeldPublication) {
        self.applied = held.applied;
        self.version = held.version;
        self.ann = held.annotations;
        self.require_rebuild();
        self.publication_installed();
        // the version's charge returns to the state with it
        let bytes = held.lease.bytes();
        self.budget
            .handle()
            .move_scratch_to_pass(&mut held.lease, bytes);
        self.budget.abort_pass(self.accounted_bytes());
    }

    /// The rows of `now` minus the rows of `before`, checking `control` as they are read.
    fn minus_budgeted(
        now: &ZSet,
        before: &ZSet,
        width: usize,
        lease: &mut super::budget::ScratchLease,
        control: &Control,
    ) -> Result<Changes> {
        let mut out = Changes::new();
        let row_sz = (width as u64) * 8;
        let slot_sz = std::mem::size_of::<(Row, i64)>() as u64;
        let mut push = |out: &mut Changes, row: &Row, w: i64| -> Result<()> {
            let next_cap = sparkles_budget::sizes::vec_grown(
                out.capacity(),
                out.len(),
                1,
                std::mem::size_of::<(Row, i64)>(),
            );
            let need = (next_cap as u64)
                .saturating_mul(slot_sz)
                .saturating_add((out.len() as u64 + 1).saturating_mul(row_sz));
            if need > lease.bytes() {
                lease.try_set(need)?;
            }
            out.push((row.clone(), w));
            Ok(())
        };
        for (idx, (r, w)) in now.iter().enumerate() {
            if idx.is_multiple_of(1024) {
                control.check()?;
            }
            let d = w - before.get(r);
            if d != 0 {
                push(&mut out, r, d)?;
            }
        }
        for (idx, (r, w)) in before.iter().enumerate() {
            if idx.is_multiple_of(1024) {
                control.check()?;
            }
            if now.get(r) == 0 {
                push(&mut out, r, -w)?;
            }
        }
        Ok(out)
    }

    /// Apply the net changes `d` (whose `after` must be the circuit's commit).
    pub fn advance(&mut self, d: &DeltaSet, control: &Control) -> Result<Advance> {
        let result = self
            .advance_charged(d, control)
            .map(|advance| match advance {
                ChargedAdvance::Skipped => Advance::Skipped,
                ChargedAdvance::Changed(out, _lease) => Advance::Changed(out),
                ChargedAdvance::Reset(out, _lease) => Advance::Reset(out),
            });
        self.drain_standalone();
        result
    }

    /// Keep the last publication for comparison. The next pass must replace
    /// the entire operator tree and result before publishing again.
    pub(crate) fn require_rebuild(&mut self) {
        self.slots = None;
        self.version_stale = true;
        self.rebuild_pending = true;
    }

    /// Apply the output of a delta pass to persistent result and annotation state while
    /// pre-admitting growth and keeping `out_lease` attached to the returned `Changes`.
    #[allow(clippy::type_complexity)]
    fn finish_delta_pass(
        &mut self,
        res: Result<(
            Changes,
            super::budget::ScratchLease,
            Option<(AChanges, super::budget::ScratchLease)>,
        )>,
        snap: Arc<Snapshot>,
        stats: PassStats,
        remapped: bool,
        paths_logged: bool,
    ) -> Result<ChargedAdvance> {
        let mut annotations = prov::ResultUndo::new(self.scratch_lease());
        let prev_applied = self.applied;
        let prev_snap = self.snap.clone();
        let prev_last = self.last;
        let mut prev_version = self.version.clone();
        let result = res.and_then(|(out, out_lease, ann)| {
            if let Some((a, _lease)) = ann {
                self.absorb_budgeted(Some(a), Some(&mut annotations))?;
            }
            let growth = self.result_growth(&out);
            let commit = snap.commit;
            self.applied = commit;
            self.snap = Some(snap.clone());
            self.last = stats;
            #[cfg(test)]
            circuit_test_hook(CircuitTestPhase::BeforeDeltaPublication);
            // A window can move tied rows without changing the bag.
            if out.is_empty() && !remapped && (!self.ordered() || self.window_still()) {
                self.bump_version_budgeted(commit, snap)?;
            } else {
                self.publish_version_budgeted(!remapped, Some(&out), growth)?;
            }
            self.budget
                .commit_pass(self.accounted_bytes().saturating_add(growth))?;
            drop(prev_version.take());
            if self.keep_result {
                for (row, weight) in &out {
                    self.result.add_borrowed(row, *weight);
                }
            }
            Ok(ChargedAdvance::Changed(out, out_lease))
        });
        if paths_logged {
            self.root
                .finish_paths(result.is_ok(), &self.budget.handle());
        }
        if result.is_err() {
            annotations.cover_rollback(&self.budget.handle());
        }
        self.ann.finish_logged(annotations, result.is_ok());
        if result.is_err() {
            self.applied = prev_applied;
            self.snap = prev_snap;
            self.last = prev_last;
            self.version = prev_version;
            self.publication_installed();
            // Cached fact IDs can be recomputed. Release any from the failed pass.
            self.facts.clear();
            // Stateful siblings may have consumed a prefix of the delta.
            self.require_rebuild();
            self.budget.abort_pass(self.accounted_bytes());
        } else {
            // Deleted keys and their annotations stayed live through commit.
            self.budget.shrink_state_to(self.accounted_bytes());
        }
        result
    }

    fn support_gated_footprint(&self, snap: &Snapshot) -> bool {
        use sparkles_core::access::triples::evidence::EvidenceConfig;

        let cfg =
            match sparkles_core::view_contract::bridge::snapshot_evidence_projection_config(snap) {
                EvidenceConfig::Active(cfg) => cfg,
                EvidenceConfig::Unavailable(_) => return true,
                EvidenceConfig::None => return false,
            };
        let access = self.access.as_ref().expect("restricted circuit");
        let union = snap.union_default_graph
            || self
                .snap
                .as_ref()
                .is_some_and(|prev| prev.union_default_graph);
        cfg.settings.policies.values().any(|policy| {
            access.read.allows_named_iri(&policy.output)
                && (self.footprint.all
                    || self.footprint.entries.iter().any(|entry| match &entry.g {
                        FGraph::Any | FGraph::Named => true,
                        FGraph::Default => union,
                        FGraph::Graph(Term::NamedNode(graph)) => graph.as_str() == policy.output,
                        FGraph::Graph(_) => false,
                    }))
        })
    }

    /// Like [`advance`](Self::advance), keeping the returned [`Changes`] vector covered
    /// by its [`ScratchLease`] until the caller finishes consuming and drops it.
    pub(crate) fn advance_charged(
        &mut self,
        d: &DeltaSet,
        control: &Control,
    ) -> Result<ChargedAdvance> {
        self.advance_indexed(d, control, None)
    }

    /// A reset requested by advance still has readers on the old version.
    /// Preserve their baseline even if rebuilding or comparing is cancelled.
    fn reset_for_advance(&mut self, d: &DeltaSet, control: &Control) -> Result<ChargedAdvance> {
        let result = if self.keep_result && self.version.is_some() {
            self.rebuild_against_published(d.snapshot.clone(), control)
        } else {
            self.reset_charged(d, control)
        };
        if result.is_err() {
            self.require_rebuild();
        }
        result.map(|(diff, lease)| ChargedAdvance::Reset(diff, lease))
    }

    pub(crate) fn advance_indexed(
        &mut self,
        d: &DeltaSet,
        control: &Control,
        index: Option<(
            &super::footprint::PredicateIndex,
            &parking_lot::Mutex<super::footprint::Subscriptions>,
        )>,
    ) -> Result<ChargedAdvance> {
        self.clear_moves();
        let snap = d.snapshot.clone();
        // A failed pass may have updated stateful siblings. Rebuild them
        // before consuming any more changes from the last applied commit.
        if !d.complete || self.rebuild_pending {
            return self.reset_for_advance(d, control);
        }
        if let Some(prev) = self.snap.clone()
            && (prev.generation.uid != snap.generation.uid
                || (!self.terms.is_empty()
                    && (prev.dvocab_len..snap.dvocab_len).any(|i| {
                        snap.generation
                            .dvocab
                            .with_unlocked_key(i, |key| self.terms.find_local_key(key).is_some())
                            .unwrap_or(false)
                    })))
        {
            // Remapping can succeed and the delta still fail. Keep the
            // original snapshot and term table until both have committed.
            let (body, lease) = self.encode_charged(&prev)?;
            return self.retaining_publication(move |c| {
                c.decode_inner(&body, &snap)?;
                drop(body);
                drop(lease);
                c.advance_mapped(d, control, index, true)
            });
        }
        self.advance_mapped(d, control, index, false)
    }

    fn advance_mapped(
        &mut self,
        d: &DeltaSet,
        control: &Control,
        index: Option<(
            &super::footprint::PredicateIndex,
            &parking_lot::Mutex<super::footprint::Subscriptions>,
        )>,
        remapped: bool,
    ) -> Result<ChargedAdvance> {
        let snap = d.snapshot.clone();
        let ev_restricted = self.access.as_ref().is_some_and(|a| !a.reads_everything());
        let (mut eval_snap, new_gen, new_ev_key) = if ev_restricted {
            let frozen = snap.pin_live_evidence();
            let new_gen = frozen.managed_generation();
            let new_ev_key = frozen.evidence_visibility_key();
            (frozen, new_gen, new_ev_key)
        } else {
            (snap.clone(), 0, None)
        };
        let whole = super::runtime::whole_reason(self.access.as_ref()).is_some();
        // With an unchanged evidence configuration, a stateless accumulator can
        // count deltas when its footprint excludes policy outputs. A change to the managed stamp
        // still requires rebuilding, including when an output was just unprotected.
        let stamp_changed = self.evidence_key != new_ev_key || self.managed_generation != new_gen;
        let needs_masked_reset = new_ev_key.is_some()
            && (self.keep_result
                || !self.prov.is_none()
                || !self.root.is_stateless()
                || whole
                || self.inference.is_some()
                || self.support_gated_footprint(&eval_snap));
        if ev_restricted && (stamp_changed || needs_masked_reset) {
            return self.reset_for_advance(d, control);
        }
        if new_ev_key.is_some() {
            // Only this pass has proved its footprint cannot read the policy output.
            // Expression contexts can then use the ordinary mask without reading it.
            sparkles_core::view_contract::bridge::snapshot_pin_evidence_none(&mut eval_snap);
        }
        #[cfg(test)]
        circuit_test_hook(CircuitTestPhase::AfterAdvanceSample);
        let vis = Vis::new(self.access.as_ref(), &eval_snap);
        // protections that depend on the data make the whole query one `recompute`
        // node, and a change anywhere, even in a graph the principal cannot read, can
        // change what they hide: every change runs the pass. Inference makes the whole
        // query one `recompute` node too, which runs when the changes touch its
        // footprint over the inferred data.
        if self.inferred_query.is_some()
            && let Some(inf) = &self.inference
            && inf.rdfs.is_some()
        {
            if !self
                .schema_resolved
                .as_ref()
                .is_some_and(|r| r.current(&snap))
            {
                self.schema_resolved = Some(inf.schema_footprint().resolve(&snap));
            }
            if self
                .schema_resolved
                .as_ref()
                .unwrap()
                .touches(d.added.iter().chain(&d.removed))
            {
                return self.reset_for_advance(d, control);
            }
        }
        if whole || (self.inference.is_some() && !self.inferred_plan) {
            let skip = match &self.inference {
                Some(inf) if !whole => {
                    if d.added.is_empty() && d.removed.is_empty() {
                        true
                    } else {
                        if !self
                            .schema_resolved
                            .as_ref()
                            .is_some_and(|r| r.current(&snap))
                        {
                            self.schema_resolved = Some(inf.schema_footprint().resolve(&snap));
                        }
                        let schema = self.schema_resolved.as_ref().expect("resolved above");
                        if schema.touches(d.added.iter().chain(d.removed.iter())) {
                            // the schema the data's footprint was read with is gone
                            self.resolved = None;
                            false
                        } else if self.dataset.is_some() {
                            false
                        } else {
                            if !self.resolved.as_ref().is_some_and(|r| r.current(&snap)) {
                                // no schema change: the schema at `snap` is the one before
                                // the changes
                                self.resolved = Some(
                                    inf.data_footprint(&self.pattern, false, &snap)?
                                        .resolve(&snap),
                                );
                            }
                            let data = self.resolved.as_ref().expect("resolved above");
                            !data.touches(
                                d.added
                                    .iter()
                                    .chain(d.removed.iter())
                                    .filter(|q| vis.visible(&eval_snap, q)),
                            )
                        }
                    }
                }
                _ => {
                    d.added.is_empty()
                        && d.removed.is_empty()
                        && self.evidence_key == new_ev_key
                        && (!ev_restricted || self.managed_generation == new_gen)
                }
            };
            if skip {
                return self.skip_to(snap);
            }
            let old = d.old_with(control)?;
            let (mut p, root) =
                self.pass(eval_snap, Some(old), &d.added, &d.removed, &vis, control)?;
            p.full = true;
            let res = Self::run_delta(root, &mut p);
            let (stats, paths_logged) = (p.stats, p.paths_logged);
            drop(p);
            let out = self.finish_delta_pass(res, snap, stats, remapped, paths_logged)?;
            self.evidence_key = new_ev_key;
            self.managed_generation = new_gen;
            return Ok(out);
        }
        if !self.resolved.as_ref().is_some_and(|r| r.current(&snap)) {
            self.resolved = Some(if self.merged_bgp {
                self.footprint.resolve_with(&snap, |t| {
                    let mut lease = self.scratch_lease();
                    snap.lookup_term_controlled(
                        t,
                        &mut |bytes| lease.try_set(bytes as u64),
                        &mut || control.check(),
                    )
                })?
            } else {
                self.footprint.resolve(&snap)
            });
        }
        if let Some((index, subscriptions)) = index
            && !index.routes(self.resolved.as_mut().unwrap(), subscriptions)
            && (!snap.union_default_graph
                || vis.everything()
                || !self.root.depends_on_default_existence())
        {
            return self.skip_to(snap);
        }
        // An unrestricted view reads the shared delta in place, so a view whose
        // footprint the changes miss copies none of them.
        let (added, removed): (Quads<'_>, Quads<'_>) = if vis.everything() {
            (Cow::Borrowed(&d.added), Cow::Borrowed(&d.removed))
        } else {
            (
                Cow::Owned(
                    d.added
                        .iter()
                        .filter(|q| vis.visible(&eval_snap, q))
                        .copied()
                        .collect(),
                ),
                Cow::Owned(
                    d.removed
                        .iter()
                        .filter(|q| vis.visible(&eval_snap, q))
                        .copied()
                        .collect(),
                ),
            )
        };
        let touched = self
            .resolved
            .as_ref()
            .expect("resolved above")
            .touches(added.iter().chain(removed.iter()));
        // Constant ends of `*` depend on whether the union exists, even
        // when no named quad from this commit passed the reader's filter.
        let check_union = !touched
            && snap.union_default_graph
            && !vis.everything()
            && self.root.depends_on_default_existence()
            && d.added
                .iter()
                .chain(&d.removed)
                .any(|q| q[3] != Id::DEFAULT_GRAPH);
        if !touched && !check_union {
            return self.skip_to(snap);
        }
        let old = d.old_with(control)?;
        let (mut p, root) = self.pass(eval_snap, Some(old), &added, &removed, &vis, control)?;
        let res = Self::run_delta(root, &mut p);
        let (stats, paths_logged) = (p.stats, p.paths_logged);
        drop(p);
        self.finish_delta_pass(res, snap, stats, remapped, paths_logged)
    }

    /// Resume an unrestricted subscriber from the cell's immutable BGP
    /// plan. A single pattern needs no joins against the old snapshot.
    /// The cell's frontier, term dictionary and result stay untouched.
    #[allow(clippy::type_complexity)]
    pub(crate) fn resume_bgp(
        &self,
        d: &DeltaSet,
        control: &Control,
    ) -> Option<(Vec<(Vec<Option<Term>>, i64)>, super::budget::ScratchLease)> {
        let snap = self.snap.as_ref()?;
        if !d.complete
            || d.snapshot.commit != self.applied
            || snap.commit != self.applied
            || !Arc::ptr_eq(&snap.generation, &d.snapshot.generation)
            || d.snapshot.union_default_graph
            || snap.union_default_graph
            || self.inference.is_some()
            || self.access.is_some()
            || self.dataset.is_some()
            || self.evidence_mask.is_some()
            || !self.prov.is_none()
            || self.kind != Kind::Select
        {
            return None;
        }
        let (bgp, cols) = match &self.root.op {
            Op::Project(project) => (project.inner.as_bgp()?, Some(project.cols.as_slice())),
            Op::Bgp(bgp) => (&**bgp, None),
            _ => return None,
        };
        // Keep the replay bounded. A wider plan uses the old-snapshot
        // fallback, as does a delta with too many derivations to sort.
        let changed = d.added.len().saturating_add(d.removed.len());
        if bgp.pats.len() != 1 || changed > crate::live::QUEUE_ROWS.min(4096) {
            return None;
        }
        let mut scratch = self.scratch_lease();
        // One resolved pattern, four binding slots, the output lease
        // vector and the previous output buffer during geometric growth.
        // delta_rows leases variable-sized lookup keys separately.
        let overlap = changed * std::mem::size_of::<(Row, i64)>();
        scratch.try_reserve((1024 + overlap) as u64).ok()?;
        let vis = Vis::new(None, snap);
        let mut terms = Terms::default();
        let mut pass = Pass::new(
            d.snapshot.clone(),
            None,
            &d.added,
            &d.removed,
            &mut terms,
            &vis,
            None,
            control,
            &self.vars,
        );
        pass.budget = Some(self.budget.handle());
        pass.max_memory_bytes = self.max_memory_bytes;
        let mut rows = bgp.delta_rows(&mut pass).ok()?;
        let cmp = |a: &Row, b: &Row| match cols {
            Some(cols) => cols
                .iter()
                .flatten()
                .map(|&i| a[i])
                .cmp(cols.iter().flatten().map(|&i| b[i])),
            None => a.cmp(b),
        };
        rows.sort_unstable_by(|a, b| cmp(&a.0, &b.0));
        let mut lease = self.scratch_lease();
        let slot = std::mem::size_of::<(Vec<Option<Term>>, i64)>();
        lease.try_reserve((rows.len() * slot) as u64).ok()?;
        let mut out = Vec::with_capacity(rows.len());
        for group in rows.chunk_by(|a, b| cmp(&a.0, &b.0).is_eq()) {
            control.check().ok()?;
            let weight = group.iter().map(|r| r.1).sum::<i64>();
            if weight != 0 {
                out.push((
                    self.decode_row_budgeted(snap, cols, &group[0].0, &mut lease)
                        .ok()?,
                    weight,
                ));
            }
        }
        Some((out, lease))
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn rows_charged(
        &self,
    ) -> Result<(Vec<(Vec<Option<Term>>, i64)>, super::budget::ScratchLease)> {
        self.rows_charged_checked(&|| Ok(()))
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn rows_charged_checked(
        &self,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<(Vec<(Vec<Option<Term>>, i64)>, super::budget::ScratchLease)> {
        let mut lease = self.budget.scratch_lease();
        if let Some(version) = self.pending_version() {
            let mut out = Vec::new();
            for (i, (row, w)) in version.table.iter().enumerate() {
                if i.is_multiple_of(256) {
                    check()?;
                }
                reserve_vec_slot(&out, &mut lease)?;
                out.push((Self::published_terms(version, row, &mut lease)?, w));
            }
            return Ok((out, lease));
        }
        let Some(snap) = &self.snap else {
            return Ok((Vec::new(), lease));
        };
        let mut out = Vec::new();
        let mut push_decoded = |cols, row: &Row, w: i64| -> Result<()> {
            if out.len().is_multiple_of(256) {
                check()?;
            }
            reserve_vec_slot(&out, &mut lease)?;
            let decoded = self.decode_row_budgeted(snap, cols, row, &mut lease)?;
            out.push((decoded, w));
            Ok(())
        };
        if let Some(rows) = self.root.ordered() {
            let cols = rows.cols();
            rows.for_each_row_checked(check, |row, n| push_decoded(cols, row, n))?;
        } else {
            for (row, w) in self.result.iter() {
                push_decoded(None, row, w)?;
            }
        }
        Ok((out, lease))
    }

    // An ordered operator may already have refilled its window when a
    // sibling fails. Every reader must then use the last published order.
    fn pending_version(&self) -> Option<&ViewVersion> {
        self.version.as_deref().filter(|_| self.rebuild_pending)
    }

    fn published_terms(
        version: &ViewVersion,
        row: &[Id],
        lease: &mut super::budget::ScratchLease,
    ) -> Result<Vec<Option<Term>>> {
        lease.try_reserve((row.len() * size_of::<Option<Term>>()) as u64)?;
        row.iter()
            .map(|&id| version.terms.term_budgeted(&version.snap, id, lease))
            .collect()
    }

    /// Decode one row after admitting each term's owned representation.
    pub(crate) fn decode_row_budgeted(
        &self,
        snap: &Snapshot,
        cols: Option<&[Option<usize>]>,
        row: &Row,
        lease: &mut super::budget::ScratchLease,
    ) -> Result<Vec<Option<Term>>> {
        let width = cols.map_or(row.len(), <[_]>::len);
        lease.try_reserve((width * std::mem::size_of::<Option<Term>>()) as u64)?;
        let mut out = Vec::with_capacity(width);
        for col in 0..width {
            let id = cols
                .map_or(Some(col), |cols| cols[col])
                .map_or(Id::UNDEF, |i| row[i]);
            out.push(self.terms.term_budgeted(snap, id, lease)?);
        }
        Ok(out)
    }

    /// Number of rows in the ordered window, when this circuit is an ordered window.
    pub(crate) fn ordered_row_count(&self) -> Option<usize> {
        let rows = self.root.ordered()?;
        Some(
            self.pending_version()
                .map_or_else(|| rows.row_count(), |v| v.table.len()),
        )
    }

    /// Total number of removed + added move runs from the latest ordered-window pass.
    pub(crate) fn moves_row_count(&self) -> Option<usize> {
        let (m, _) = self.latest_moves()?;
        Some(m.removed.len().saturating_add(m.added.len()))
    }

    /// Decode the circuit's current result into [`super::live::LiveRow`]s incrementally
    /// under a [`super::budget::ScratchLease`].
    pub(crate) fn live_rows_budgeted(
        &self,
    ) -> Result<(Arc<[super::live::LiveRow]>, super::budget::ScratchLease)> {
        let mut lease = self.budget.scratch_lease();
        if let Some(version) = self.pending_version() {
            let mut out = Vec::new();
            let mut at = 0;
            for (row, w) in version.table.iter() {
                reserve_vec_slot(&out, &mut lease)?;
                let count = w.unsigned_abs();
                out.push(super::live::LiveRow {
                    terms: Self::published_terms(version, row, &mut lease)?,
                    count,
                    position: self.ordered().then_some(at),
                });
                at += count;
            }
            return Ok((into_arc_rows(out, &mut lease)?, lease));
        }
        let Some(snap) = &self.snap else {
            return Ok((Arc::from(Vec::new()), lease));
        };
        let mut out = Vec::new();
        let ordered = self.ordered();
        let mut at = 0u64;
        let mut push_row = |cols, row: &Row, w: i64| -> Result<()> {
            let position = ordered.then_some(at);
            let count = w.unsigned_abs();
            at += count;
            self.push_live_row(&mut out, (snap, cols, row), (count, position), &mut lease)
        };
        if let Some(rows) = self.root.ordered() {
            let cols = rows.cols();
            rows.for_each_row(|row, n| push_row(cols, row, n))?;
        } else {
            for (row, w) in self.result.iter() {
                push_row(None, row, w)?;
            }
        }
        Ok((into_arc_rows(out, &mut lease)?, lease))
    }

    fn push_live_row(
        &self,
        out: &mut Vec<super::live::LiveRow>,
        (snap, cols, row): (&Snapshot, Option<&[Option<usize>]>, &Row),
        (count, position): (u64, Option<u64>),
        lease: &mut super::budget::ScratchLease,
    ) -> Result<()> {
        reserve_vec_slot(out, lease)?;
        let terms = self.decode_row_budgeted(snap, cols, row, lease)?;
        out.push(super::live::LiveRow {
            terms,
            count,
            position,
        });
        Ok(())
    }

    /// The moves of the latest pass or evaluation, and the columns of the result among
    /// those of their rows.
    #[allow(clippy::type_complexity)]
    fn latest_moves(&self) -> Option<(&Moves, Option<&[Option<usize>]>)> {
        if self.rebuild_pending {
            return None;
        }
        if let Some(moves) = &self.reset_moves {
            return Some((moves, None));
        }
        let rows = self.root.ordered()?;
        Some((rows.moves()?, rows.cols()))
    }

    /// Decode the latest moves for the replay history: each run's row with its copies,
    /// negative for a removed run, and the position of its first copy.
    #[allow(clippy::type_complexity)]
    pub(crate) fn moves_history_budgeted(
        &self,
    ) -> Result<
        Option<(
            Vec<(Vec<Option<Term>>, i64)>,
            Vec<u64>,
            super::budget::ScratchLease,
        )>,
    > {
        let Some(((moves, cols), snap)) = self.latest_moves().zip(self.snap.as_ref()) else {
            return Ok(None);
        };
        let n = moves.removed.len() + moves.added.len();
        let slot = std::mem::size_of::<(Vec<Option<Term>>, i64)>() + std::mem::size_of::<u64>();
        let mut lease = self.budget.scratch_lease();
        lease.try_reserve((n * slot) as u64)?;
        let mut rows = Vec::with_capacity(n);
        let mut positions = Vec::with_capacity(n);
        for (runs, sign) in [(&moves.removed, -1i64), (&moves.added, 1)] {
            for (pos, row, count) in runs {
                let row = self.decode_row_budgeted(snap, cols, row, &mut lease)?;
                rows.push((row, sign * *count as i64));
                positions.push(*pos);
            }
        }
        Ok(Some((rows, positions, lease)))
    }

    /// Decode the ordered window's latest moves with their positions.
    pub(crate) fn moves_live_budgeted(&self) -> Result<Option<LiveDiffRows>> {
        let Some(((moves, cols), snap)) = self.latest_moves().zip(self.snap.as_ref()) else {
            return Ok(None);
        };
        let mut lease = self.budget.scratch_lease();
        let (mut removed, mut added) = (Vec::new(), Vec::new());
        for (out, rows) in [(&mut removed, &moves.removed), (&mut added, &moves.added)] {
            for (pos, row, count) in rows {
                self.push_live_row(out, (snap, cols, row), (*count, Some(*pos)), &mut lease)?;
            }
        }
        Self::finish_live_diff(removed, added, lease)
    }

    /// Decode compact unordered changes into the live event's removed and added rows.
    pub(crate) fn diff_live_budgeted(&self, c: &Changes) -> Result<Option<LiveDiffRows>> {
        let Some(snap) = &self.snap else {
            return Ok(None);
        };
        let mut lease = self.budget.scratch_lease();
        let (mut removed, mut added) = (Vec::new(), Vec::new());
        for (row, w) in c {
            let out = match w.cmp(&0) {
                std::cmp::Ordering::Less => &mut removed,
                std::cmp::Ordering::Greater => &mut added,
                std::cmp::Ordering::Equal => continue,
            };
            self.push_live_row(out, (snap, None, row), (w.unsigned_abs(), None), &mut lease)?;
        }
        Self::finish_live_diff(removed, added, lease)
    }

    fn finish_live_diff(
        removed: Vec<super::live::LiveRow>,
        added: Vec<super::live::LiveRow>,
        mut lease: super::budget::ScratchLease,
    ) -> Result<Option<LiveDiffRows>> {
        if removed.is_empty() && added.is_empty() {
            return Ok(None);
        }
        let removed = into_arc_rows(removed, &mut lease)?;
        let added = into_arc_rows(added, &mut lease)?;
        Ok(Some((removed, added, lease)))
    }

    /// The terms of rows of the result.
    pub fn decode_rows(&self, rows: &[(Row, i64)]) -> Vec<(Vec<Option<Term>>, i64)> {
        let Some(snap) = &self.snap else {
            return Vec::new();
        };
        rows.iter()
            .map(|(r, w)| (r.iter().map(|&i| self.terms.term(snap, i)).collect(), *w))
            .collect()
    }

    /// The whole result as terms, in the window's order when the query orders it.
    pub fn rows(&self) -> Vec<(Vec<Option<Term>>, i64)> {
        if let Some(rows) = self.ordered_rows() {
            return rows;
        }
        if let Some(version) = self.pending_version() {
            return version.to_view_rows().rows;
        }
        let Some(snap) = &self.snap else {
            return Vec::new();
        };
        self.result
            .iter()
            .map(|(row, w)| (self.decode_projected(snap, None, row), w))
            .collect()
    }

    /// Whether the result is an ordered window whose rows have positions (spec F13
    /// §4.4).
    pub fn ordered(&self) -> bool {
        self.root.ordered().is_some()
    }

    fn decode_projected(
        &self,
        snap: &Snapshot,
        cols: Option<&[Option<usize>]>,
        row: &[Id],
    ) -> Vec<Option<Term>> {
        match cols {
            None => row.iter().map(|&id| self.terms.term(snap, id)).collect(),
            Some(cols) => cols
                .iter()
                .map(|c| c.and_then(|i| self.terms.term(snap, row[i])))
                .collect(),
        }
    }

    /// The rows of an ordered window in order, each with its copies.
    pub fn ordered_rows(&self) -> Option<Vec<(Vec<Option<Term>>, i64)>> {
        let ordered = self.root.ordered()?;
        let cols = ordered.cols();
        if let Some(version) = self.pending_version() {
            return Some(version.to_view_rows().rows);
        }
        let mut rows = Vec::new();
        if let Some(snap) = &self.snap {
            let _ = ordered.for_each_row(|row, n| {
                rows.push((self.decode_projected(snap, cols, row), n));
                Ok::<_, std::convert::Infallible>(())
            });
        }
        Some(rows)
    }

    /// The rows that entered and left an ordered window in the latest pass, each with
    /// its position and copies: `None` when the pass did not reach the window.
    #[allow(clippy::type_complexity)]
    pub fn moves(
        &self,
    ) -> Option<(
        Vec<(u64, Vec<Option<Term>>, u64)>,
        Vec<(u64, Vec<Option<Term>>, u64)>,
    )> {
        let (m, cols) = self.latest_moves()?;
        let snap = self.snap.as_ref()?;
        let side = |v: &[(u64, Row, u64)]| {
            v.iter()
                .map(|(pos, row, n)| (*pos, self.decode_projected(snap, cols, row), *n))
                .collect()
        };
        Some((side(&m.removed), side(&m.added)))
    }

    /// The latest pass reached the result's ordered window and left every row at its
    /// place: no copy entered or left the window, and the rows that stay keep their
    /// relative order, so the window reads as before.
    fn window_still(&self) -> bool {
        self.root
            .ordered()
            .and_then(|rows| rows.moves())
            .is_some_and(|m| m.removed.is_empty() && m.added.is_empty())
    }

    fn clear_moves(&mut self) {
        if self.root.clear_moves() | self.reset_moves.take().is_some() {
            self.budget.shrink_state_to(self.accounted_bytes());
        }
    }
}

/// A name for an order that no circuit of this or another process has used.
fn new_order_id() -> u64 {
    use std::hash::BuildHasher;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // the process's random hash keys tell processes apart
    static KEYS: OnceLock<std::hash::RandomState> = OnceLock::new();
    KEYS.get_or_init(Default::default).hash_one(n)
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CircuitTestPhase {
    AfterBuildSample,
    AfterAdvanceSample,
    BeforeDeltaPublication,
    /// before each batch of published rows a rebuild compares with
    CompareRows,
}

#[cfg(test)]
type CircuitTestHookFn = Box<dyn FnMut(CircuitTestPhase) + 'static>;

#[cfg(test)]
thread_local! {
    static CIRCUIT_TEST_HOOK: std::cell::RefCell<Option<CircuitTestHookFn>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn circuit_test_hook(phase: CircuitTestPhase) {
    CIRCUIT_TEST_HOOK.with(|slot| {
        if let Some(cb) = slot.borrow_mut().as_mut() {
            cb(phase);
        }
    });
}

#[cfg(test)]
#[path = "circuit_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "published_tests.rs"]
mod published_tests;
