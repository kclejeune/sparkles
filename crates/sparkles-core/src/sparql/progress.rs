//! Live progress of one query's operators (spec U04 §3).
//!
//! A caller that wants to watch a query sets [`QueryOptions::progress`] to a new
//! [`Progress`] and reads [`Progress::snapshot`] from any thread while the query runs.
//! The cursor executor registers its plan before the first row, under the ids that the
//! executed plan is written with, and then reports each pull of each operator.
//!
//! Costs are kept as a ledger. A query pulls its operators on one thread at a time and
//! their pulls nest, so at each entry to and return from an operator, everything spent
//! since the previous event belongs to the operator that was on top. The time, processor
//! time, memory and spilled bytes of the operators therefore add up to those of the query,
//! and the operator that is running now is known at any moment, also while a sort or a join
//! build is still reading its input.
//!
//! An operator of a query without progress holds `None`, so each of its pulls tests one
//! discriminant and reads no clock.
//!
//! What a watched query keeps for its readers, the plan as JSON and one node per operator,
//! is admitted to the query's memory budget before it is allocated. A query whose budget
//! has no room for its plan is refused like any other. What it would only add while it
//! runs or when it ends is left out instead. The bytes stay admitted until the progress is
//! [released](Progress::release) or dropped, since a response that nobody reads can keep a
//! progress long after its cursor and the query's context are gone.
//!
//! [`QueryOptions::progress`]: super::QueryOptions::progress

use super::ctx::Ctx;
use super::cursor::{CursorPlan, CursorStatus};
use super::exec::{MAX_ID_DEPTH, PlanInfo};
use super::pool::PoolGrant;
use super::query_memory::QueryMemoryLease;
use crate::Error;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::value::RawValue;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

/// The most operators one query tracks. The work of any others, and of operators below
/// [`MAX_ID_DEPTH`] levels, counts for the nearest tracked operator above them.
pub const MAX_NODES: usize = 10_000;
/// How many operators [`ProgressSnapshot::hotspots`] ranks.
pub const MAX_HOTSPOTS: usize = 5;
/// The share of the time so far above which an operator is marked hot.
pub const HOT_SHARE: f64 = 0.5;
/// How many times its estimate an operator's rows must reach to be marked.
pub const MISESTIMATE_RATIO: f64 = 10.0;
/// The bytes that operators found while the query runs are admitted by.
const GROWTH: u64 = 16 << 10;
/// How many times its size writing a plan takes: a text that grows by doubling while it is
/// copied to its new place.
const WRITING: u64 = 3;

/// How a query ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// Its consumer got everything that it asked for.
    Ok,
    /// It was cancelled, or its consumer went away before the end.
    Cancelled,
    Timeout,
    Budget,
    Error,
}

impl Outcome {
    /// The outcome of a query that failed with `error`.
    pub fn of(error: &Error) -> Self {
        match error {
            Error::Cancelled => Self::Cancelled,
            Error::Timeout => Self::Timeout,
            Error::BudgetExceeded(_) => Self::Budget,
            _ => Self::Error,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeState {
    /// It has not been asked for a row.
    Waiting,
    /// It has been asked for rows and has not ended.
    Running,
    Done,
    /// The query ended, or can end, without running it.
    Skipped,
}

impl NodeState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Running => "running",
            Self::Done => "done",
            Self::Skipped => "skipped",
        }
    }
}

/// What one operator has done so far.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeProgress {
    /// The operator's path in the plan, such as `0.1.2`, as the plan writes it.
    pub id: Arc<str>,
    /// The operator's name, which the plan has under the same id.
    #[serde(skip)]
    pub operator: Arc<str>,
    pub state: NodeState,
    /// The rows it has produced.
    pub rows: u64,
    /// The batches it has handed to its parent. An operator that an eager kernel ran has
    /// none of its own.
    pub batches: u64,
    /// When it was first asked for a row, since the query started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<f64>,
    /// The time spent in the operator itself, without the operators below it.
    pub self_ms: f64,
    /// The time spent in the operator and those below it.
    pub total_ms: f64,
    /// The processor time of the thread that ran the operator itself, up to its last
    /// report. Work that it handed to other threads is not included. `None` where the
    /// platform has no such clock, and in a view that hides data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_ms: Option<f64>,
    /// The query memory the operator holds, up to its last report. Like the fields below,
    /// it is `None` in a view that hides data, as the executed plan has no counters there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_peak_bytes: Option<u64>,
    /// The bytes it wrote to spill files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spilled_bytes: Option<u64>,
    /// How much of its index range a scan has read, from 0 to 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fraction: Option<f64>,
    /// How many times its estimate its rows are, once that is [`MISESTIMATE_RATIO`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub over_estimate: Option<f64>,
}

/// An operator that takes a large part of the query's time.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hotspot {
    pub id: Arc<str>,
    pub operator: Arc<str>,
    pub self_ms: f64,
    /// Its part of the time of all operators so far, from 0 to 1.
    pub share: f64,
    /// Whether the share is over [`HOT_SHARE`], which holds for at most one operator.
    pub hot: bool,
}

/// The state of a query at one moment. All of it was read under one lock.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressSnapshot {
    /// The planned tree while the query runs, and the executed one once it has ended.
    /// `None` until the query is planned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<Arc<RawValue>>,
    /// The operators in the order of the plan, each before those below it.
    pub nodes: Vec<NodeProgress>,
    /// The operators that take the most time of their own, the slowest first.
    pub hotspots: Vec<Hotspot>,
    /// The solutions or triples handed to the consumer.
    pub rows_sent: u64,
    /// The part of the query's memory that the operators hold.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator_memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spilled_bytes: Option<u64>,
    /// The time since the query started, and once it has ended the time it took.
    pub elapsed_ms: u64,
    /// `None` while the query runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
}

/// The live progress of one query (see the [module documentation](self)). It follows the
/// first query that runs with it, and later ones, such as an in-process SERVICE call with
/// a copy of the options, run without progress.
#[derive(Debug)]
pub struct Progress {
    started: Instant,
    claimed: AtomicBool,
    live: Mutex<Live>,
}

#[derive(Debug, Default)]
struct Live {
    plan: Option<Arc<RawValue>>,
    plan_lease: Option<QueryMemoryLease>,
    /// The caller's view hides data, so the counters the plan leaves out stay out.
    redacted: bool,
    nodes: Vec<Node>,
    /// The bytes of `nodes`, and what of them the query's budget admitted. A ledger without
    /// a query, as unit tests build it, has no bound of its own.
    node_bytes: u64,
    admitted: u64,
    node_leases: Vec<QueryMemoryLease>,
    /// The query that admits more nodes, without keeping it.
    ctx: Option<Weak<Ctx>>,
    /// What the leases held, once the query has ended (see [`Progress::settle`]).
    idle: Option<PoolGrant>,
    /// The operators being pulled, each below the one before it.
    active: Vec<u32>,
    last: Option<Reading>,
    rows_sent: u64,
    outcome: Option<Outcome>,
    ended: Option<Instant>,
    /// The end was published, and nothing changes any more.
    sealed: bool,
}

#[derive(Debug)]
struct Node {
    id: Arc<str>,
    operator: Arc<str>,
    estimate: f64,
    parent: Option<u32>,
    depth: usize,
    children: Vec<u32>,
    /// A cursor operator reports to it. The others are run by the kernel of a parent.
    tracked: bool,
    /// Its kernel's own counts were taken over.
    adopted: bool,
    state: NodeState,
    rows: u64,
    batches: u64,
    started: Option<Instant>,
    own: Duration,
    cpu: Duration,
    /// Signed, since an operator may free what an operator without a node charged.
    memory: i64,
    memory_peak: i64,
    spilled: u64,
    fraction: Option<f64>,
}

/// The meters at one event.
#[derive(Clone, Copy, Debug)]
struct Reading {
    wall: Instant,
    thread: ThreadId,
    cpu: Option<Duration>,
    memory: u64,
    spilled: u64,
}

impl Reading {
    fn take(ctx: &Ctx) -> Self {
        #[cfg(test)]
        READINGS.set(READINGS.get() + 1);
        Self {
            wall: Instant::now(),
            thread: std::thread::current().id(),
            cpu: processor::now(),
            memory: ctx.live_bytes(),
            spilled: ctx.spill.as_ref().map_or(0, |spill| spill.written_bytes()),
        }
    }
}

/// The processor time of the calling thread, on the platforms for which `rustix` has
/// `ClockId::ThreadCPUTime`.
#[cfg(all(
    unix,
    not(any(
        target_os = "horizon",
        target_os = "illumos",
        target_os = "netbsd",
        target_os = "redox",
        target_os = "solaris",
        target_os = "vita"
    ))
))]
mod processor {
    use std::time::Duration;

    pub(super) const MEASURED: bool = true;

    pub(super) fn now() -> Option<Duration> {
        let now = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
        Some(Duration::new(
            u64::try_from(now.tv_sec).ok()?,
            u32::try_from(now.tv_nsec).ok()?,
        ))
    }
}

#[cfg(not(all(
    unix,
    not(any(
        target_os = "horizon",
        target_os = "illumos",
        target_os = "netbsd",
        target_os = "redox",
        target_os = "solaris",
        target_os = "vita"
    ))
)))]
mod processor {
    use std::time::Duration;

    pub(super) const MEASURED: bool = false;

    pub(super) fn now() -> Option<Duration> {
        None
    }
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

impl Progress {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            started: Instant::now(),
            claimed: AtomicBool::new(false),
            live: Mutex::default(),
        })
    }

    /// Take the progress for the query that starts. `false` when another query has it.
    pub(super) fn claim(&self) -> bool {
        !self.claimed.swap(true, Ordering::Relaxed)
    }

    /// Register the planned tree. `plan` is described before anything ran, on a stack
    /// that fits its depth. Returns the handle of its root, or the refusal of a budget
    /// that has no room for the plan and its operators.
    pub(super) fn plan(
        self: &Arc<Self>,
        ctx: &Arc<Ctx>,
        plan: &CursorPlan,
    ) -> crate::Result<Option<Handle>> {
        let Some(bytes) = written_bytes(plan) else {
            return Ok(None);
        };
        if self.live.lock().sealed {
            return Ok(None);
        }
        let mut count = 0;
        let node_bytes = tree_bytes(plan, 1, 1, &mut count);
        let node_lease = ctx.output_lease(node_bytes)?;
        let mut plan_lease = ctx.output_lease(bytes.saturating_mul(WRITING))?;
        let Some(json) = raw(plan) else {
            return Ok(None);
        };
        plan_lease.resize(ctx.mem_limit, bytes)?;
        let mut live = self.live.lock();
        if live.sealed {
            return Ok(None);
        }
        live.redacted = ctx.should_redact_plan();
        live.nodes = Vec::with_capacity(count);
        live.node_bytes = 0;
        live.admitted = node_bytes;
        live.node_leases = vec![node_lease];
        live.ctx = Some(Arc::downgrade(ctx));
        live.add(None, 0, plan);
        live.plan = Some(json);
        live.plan_lease = Some(plan_lease);
        drop(live);
        Ok(Some(Handle::new(self, ctx, 0)))
    }

    pub(super) fn sent(&self, rows: u64) {
        let mut live = self.live.lock();
        if !live.sealed {
            live.rows_sent = rows;
        }
    }

    /// The query failed, before or while it ran. A failure after its last row, such as a
    /// result over its size limit, replaces the outcome `ok`.
    pub(super) fn fail(&self, error: &Error) {
        let mut live = self.live.lock();
        if !live.sealed && matches!(live.outcome, None | Some(Outcome::Ok)) {
            live.end(Outcome::of(error));
        }
    }

    /// The consumer has everything that it asked for, although the operators have more, such
    /// as the first row of an ASK. A cursor that is closed without this was abandoned.
    pub(super) fn satisfied(&self) {
        let mut live = self.live.lock();
        if !live.sealed && live.outcome.is_none() {
            live.end(Outcome::Ok);
        }
    }

    /// The query ended with the executed `plan`, whose counts replace the live ones, on a
    /// stack that fits the plan's depth. The planned tree stays when the budget has no room
    /// to write the executed one.
    pub(super) fn finish(&self, ctx: &Ctx, plan: &CursorPlan, status: CursorStatus) {
        if self.live.lock().sealed {
            return;
        }
        let executed = written_bytes(plan).and_then(|bytes| {
            let mut lease = ctx.optional_lease(bytes.saturating_mul(WRITING))?;
            let json = raw(plan)?;
            lease.resize(ctx.mem_limit, bytes).ok()?;
            Some((json, lease))
        });
        let mut live = self.live.lock();
        if live.sealed {
            return;
        }
        if live.outcome.is_none() {
            live.end(match status {
                CursorStatus::Failed => Outcome::Error,
                // nothing said that its consumer had enough
                CursorStatus::Stopped => Outcome::Cancelled,
                _ => Outcome::Ok,
            });
        }
        if !live.nodes.is_empty() {
            live.settle(0, plan);
        }
        for node in &mut live.nodes {
            node.memory = 0;
        }
        if live.outcome == Some(Outcome::Ok) {
            live.satisfy();
        }
        live.active.clear();
        live.last = None;
        let planned = executed.map(|(json, lease)| {
            live.plan = Some(json);
            live.plan_lease.replace(lease)
        });
        drop(live);
        drop(planned);
        self.settle(ctx);
    }

    /// Hold what this keeps by a grant of its own, now that the query of `ctx` is over. The
    /// query's grant and ledger can then go with its context, however long the progress
    /// stays. When the pool has no room for both at once, the query's are kept instead.
    /// Without a pool the leases stay as they are.
    fn settle(&self, ctx: &Ctx) {
        let Some(pool) = ctx.grant().map(|grant| grant.pool()) else {
            return;
        };
        let held = self.live.lock().leased();
        if held == 0 {
            return;
        }
        let idle = pool.empty_grant();
        if idle.charge(held).is_err() {
            return;
        }
        idle.trim_to_used();
        let mut live = self.live.lock();
        // a release in the meantime left nothing to hold
        if live.leased() != held {
            drop(live);
            return;
        }
        live.idle = Some(idle);
        let leases = live.take_leases();
        drop(live);
        drop(leases);
    }

    /// Record the `outcome` that the query's caller settled on. It replaces the one that the
    /// cursor saw, as the caller knows more: a response can fail after its last row, and a
    /// preview has enough rows when its cursor is closed. Once the progress is
    /// [sealed](Self::seal) it changes nothing.
    pub fn conclude(&self, outcome: Outcome) {
        let mut live = self.live.lock();
        if live.sealed {
            return;
        }
        live.end(outcome);
        if outcome == Outcome::Ok {
            live.satisfy();
        }
    }

    /// The cursor is gone. A query that has not ended was given up by its consumer.
    fn dropped(&self, ctx: &Ctx) {
        let mut live = self.live.lock();
        if !live.sealed && live.outcome.is_none() {
            live.end(Outcome::Cancelled);
        }
        drop(live);
        self.settle(ctx);
    }

    /// Settle the outcome for good, before the end is published. Nothing that the query
    /// still does changes a later snapshot.
    ///
    /// `gone` says that the reader went away before it had the whole answer, which makes a
    /// query `cancelled` that had no failure of its own. Of the others, one without an
    /// outcome ends as cancelled when it was `cancelled` or was planned, and as an error
    /// when it never came to a plan.
    pub fn seal(&self, gone: bool, cancelled: bool) {
        let mut live = self.live.lock();
        if live.sealed {
            return;
        }
        let outcome = match live.outcome {
            None if gone || cancelled || live.plan.is_some() => Outcome::Cancelled,
            None => Outcome::Error,
            Some(Outcome::Ok) if gone => Outcome::Cancelled,
            Some(outcome) => outcome,
        };
        live.end(outcome);
        live.sealed = true;
    }

    /// Settle `failure` as the outcome for good, in one step, so that nothing the query
    /// reports meanwhile replaces it. A progress that is [sealed](Self::seal) stays as it is.
    pub fn seal_failed(&self, failure: Outcome) {
        let mut live = self.live.lock();
        if !live.sealed {
            live.end(failure);
            live.sealed = true;
        }
    }

    /// Give back the memory that the query was charged for this progress, once its keeper
    /// accounts for its [`retained_bytes`](Self::retained_bytes) or drops it. Seal it
    /// first, so that it does not grow any more.
    pub fn release(&self) {
        let mut live = self.live.lock();
        let held = (live.take_leases(), live.idle.take());
        drop(live);
        drop(held);
    }

    /// The bytes that this progress holds, for a caller that keeps it after the query.
    pub fn retained_bytes(&self) -> u64 {
        let live = self.live.lock();
        let plan = live.plan.as_ref().map_or(0, |plan| plan.get().len() as u64);
        size_of::<Self>() as u64 + plan + live.node_bytes
    }

    /// Whether the query is planned, so that a snapshot has its tree.
    pub fn is_planned(&self) -> bool {
        self.live.lock().plan.is_some()
    }

    pub fn snapshot(&self) -> ProgressSnapshot {
        let now = Instant::now();
        self.live.lock().snapshot(self.started, now)
    }
}

/// Reports one operator's pulls (see [`Progress`]).
#[derive(Clone)]
pub(super) struct Handle {
    progress: Arc<Progress>,
    ctx: Arc<Ctx>,
    node: u32,
}

/// What an operator's pull came to.
pub(super) struct Pulled<'a> {
    /// The rows the operator has produced in all.
    pub rows: usize,
    pub done: bool,
    /// The charged bytes of the batch it hands to its parent, if it produced one.
    pub batch: Option<u64>,
    pub fraction: Option<f64>,
    /// The operators that its eager kernel ran, once it has.
    pub kernel: &'a [PlanInfo],
}

impl Handle {
    /// The handle of `node`, which a cursor operator now reports to. The end can be
    /// published between the plan and this, and then the node stays as it was.
    fn new(progress: &Arc<Progress>, ctx: &Arc<Ctx>, node: u32) -> Self {
        let mut live = progress.live.lock();
        if !live.sealed {
            live.nodes[node as usize].tracked = true;
        }
        drop(live);
        Self {
            progress: progress.clone(),
            ctx: ctx.clone(),
            node,
        }
    }

    /// The handle of the `index`th child in the plan, unless it is beyond the limits.
    pub(super) fn child(&self, index: usize) -> Option<Self> {
        let node = {
            let live = self.progress.live.lock();
            *live.nodes[self.node as usize].children.get(index)?
        };
        Some(Self::new(&self.progress, &self.ctx, node))
    }

    pub(super) fn progress(&self) -> &Arc<Progress> {
        &self.progress
    }

    pub(super) fn ctx(&self) -> &Ctx {
        &self.ctx
    }

    /// The operator starts to work. What was spent since the last event is its parent's.
    pub(super) fn enter(&self) {
        let now = Reading::take(&self.ctx);
        let mut live = self.progress.live.lock();
        if live.sealed {
            return;
        }
        live.charge(now);
        live.active.push(self.node);
        let node = &mut live.nodes[self.node as usize];
        if node.state == NodeState::Waiting {
            node.state = NodeState::Running;
            node.started = Some(now.wall);
        }
    }

    /// The operator returns to its parent, which takes over the batch.
    pub(super) fn exit(&self, pulled: Pulled<'_>) {
        let now = Reading::take(&self.ctx);
        let mut live = self.progress.live.lock();
        if live.sealed {
            return;
        }
        live.leave(self.node, now, pulled.batch);
        live.nodes[self.node as usize].fraction = pulled.fraction;
        live.counts(self.node, pulled.rows as u64, pulled.done);
        live.adopt(self.node, pulled.kernel);
    }

    /// The operator let go of what it held, without producing anything.
    pub(super) fn released(&self) {
        let now = Reading::take(&self.ctx);
        let mut live = self.progress.live.lock();
        if !live.sealed {
            live.leave(self.node, now, None);
        }
    }

    /// A parent read the operator's input itself.
    pub(super) fn counted(&self, rows: usize, done: bool) {
        let mut live = self.progress.live.lock();
        if !live.sealed {
            live.counts(self.node, rows as u64, done);
        }
    }

    /// The operator will not run.
    pub(super) fn skipped(&self) {
        let mut live = self.progress.live.lock();
        if !live.sealed {
            live.nodes[self.node as usize].state = NodeState::Skipped;
        }
    }
}

/// The progress of a cursor whose drop ends the query, if nothing ended it before. The
/// memory stays charged for whoever still holds the progress.
pub(super) struct Owner(pub Handle);

impl Drop for Owner {
    fn drop(&mut self) {
        self.0.progress.dropped(&self.0.ctx);
    }
}

fn raw(plan: &CursorPlan) -> Option<Arc<RawValue>> {
    serde_json::value::to_raw_value(plan).ok().map(Arc::from)
}

/// The size of the text that [`raw`] writes, which this does not keep.
fn written_bytes(plan: &CursorPlan) -> Option<u64> {
    struct Count(u64);
    impl std::io::Write for Count {
        fn write(&mut self, text: &[u8]) -> std::io::Result<usize> {
            self.0 += text.len() as u64;
            Ok(text.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, plan).ok()?;
    Some(count.0)
}

/// The bytes of a node: its place in a vector that grows by doubling, its place in its
/// parent, and the two names with their counters.
fn node_bytes(id: usize, operator: &str) -> u64 {
    (2 * size_of::<Node>() + id + operator.len() + 64) as u64
}

/// The bytes of the nodes that [`Live::add`] makes of `plan`, whose id has `id` bytes, and
/// how many they are.
fn tree_bytes<P: Planned>(plan: &P, depth: usize, id: usize, count: &mut usize) -> u64 {
    if *count == MAX_NODES || depth > MAX_ID_DEPTH {
        return 0;
    }
    *count += 1;
    let mut bytes = node_bytes(id, plan.info().operator.as_str());
    for (index, child) in plan.below().iter().enumerate() {
        let digits = index.checked_ilog10().unwrap_or(0) as usize + 1;
        bytes += tree_bytes(child, depth + 1, id + 1 + digits, count);
    }
    bytes
}

/// A plan node of the cursor's tree or of an eager kernel's.
trait Planned: Sized {
    fn info(&self) -> &PlanInfo;
    fn below(&self) -> &[Self];
}

impl Planned for CursorPlan {
    fn info(&self) -> &PlanInfo {
        &self.operator
    }
    fn below(&self) -> &[Self] {
        &self.children
    }
}

impl Planned for PlanInfo {
    fn info(&self) -> &PlanInfo {
        self
    }
    fn below(&self) -> &[Self] {
        &self.children
    }
}

impl Live {
    /// The bytes that the query's ledger holds for this.
    fn leased(&self) -> u64 {
        self.plan_lease
            .iter()
            .chain(&self.node_leases)
            .map(|lease| lease.bytes)
            .sum()
    }

    /// Take the leases out, for the caller to drop without the lock.
    fn take_leases(&mut self) -> (Option<QueryMemoryLease>, Vec<QueryMemoryLease>) {
        (
            self.plan_lease.take(),
            std::mem::take(&mut self.node_leases),
        )
    }

    /// Admit `bytes` more of nodes, unless the query's budget has no room for them.
    fn admit(&mut self, bytes: u64) -> bool {
        if self.sealed || self.idle.is_some() {
            return false;
        }
        let used = self.node_bytes + bytes;
        if let Some(ctx) = &self.ctx
            && used > self.admitted
        {
            let step = (used - self.admitted).max(GROWTH);
            // optional, so that a refusal leaves no trace in the query that it watches
            let Some(lease) = ctx.upgrade().and_then(|ctx| ctx.optional_lease(step)) else {
                return false;
            };
            self.node_leases.push(lease);
            self.admitted += step;
            if let Some(last) = &mut self.last {
                // it is no operator's
                last.memory += step;
            }
        }
        self.node_bytes = used;
        true
    }

    /// What did not reach its end had enough rows, and what did not start was not needed.
    fn satisfy(&mut self) {
        for node in &mut self.nodes {
            node.state = match node.state {
                NodeState::Running => NodeState::Done,
                NodeState::Waiting => NodeState::Skipped,
                state => state,
            };
        }
    }

    /// Add `plan` below `parent` with everything under it, within the limits.
    fn add<P: Planned>(&mut self, parent: Option<u32>, index: usize, plan: &P) -> Option<u32> {
        let depth = parent.map_or(1, |p| self.nodes[p as usize].depth + 1);
        if self.nodes.len() == MAX_NODES || depth > MAX_ID_DEPTH {
            return None;
        }
        let info = plan.info();
        let node = self.nodes.len() as u32;
        let id: Arc<str> = match parent {
            None => "0".into(),
            Some(p) => format!("{}.{index}", self.nodes[p as usize].id).into(),
        };
        if !self.admit(node_bytes(id.len(), info.operator.as_str())) {
            return None;
        }
        self.nodes.push(Node {
            id,
            operator: info.operator.as_str().into(),
            estimate: info.estimated_rows,
            parent,
            depth,
            children: Vec::new(),
            tracked: false,
            adopted: false,
            state: if info.fidelity().skipped.is_some() {
                NodeState::Skipped
            } else {
                NodeState::Waiting
            },
            rows: 0,
            batches: 0,
            started: None,
            own: Duration::ZERO,
            cpu: Duration::ZERO,
            memory: 0,
            memory_peak: 0,
            spilled: 0,
            fraction: None,
        });
        if let Some(p) = parent {
            self.nodes[p as usize].children.push(node);
        }
        for (index, child) in plan.below().iter().enumerate() {
            if self.add(Some(node), index, child).is_none() {
                break;
            }
        }
        Some(node)
    }

    /// Give everything since the last event to the operator on top.
    fn charge(&mut self, now: Reading) {
        if let (Some(&top), Some(last)) = (self.active.last(), self.last) {
            let node = &mut self.nodes[top as usize];
            node.own += now.wall.saturating_duration_since(last.wall);
            if let (Some(before), Some(after)) = (last.cpu, now.cpu)
                && last.thread == now.thread
            {
                node.cpu += after.saturating_sub(before);
            }
            node.hold(now.memory as i64 - last.memory as i64);
            node.spilled += now.spilled.saturating_sub(last.spilled);
        }
        self.last = Some(now);
    }

    fn leave(&mut self, node: u32, now: Reading, batch: Option<u64>) {
        self.charge(now);
        if let Some(at) = self.active.iter().rposition(|&n| n == node) {
            self.active.truncate(at);
        }
        if let Some(bytes) = batch {
            let bytes = i64::try_from(bytes).unwrap_or(i64::MAX);
            let from = &mut self.nodes[node as usize];
            from.batches += 1;
            from.memory -= bytes;
            if let Some(&to) = self.active.last() {
                self.nodes[to as usize].hold(bytes);
            }
        }
        if self.active.is_empty() {
            // the consumer's time and memory are no operator's
            self.last = None;
        }
    }

    fn counts(&mut self, node: u32, rows: u64, done: bool) {
        let node = &mut self.nodes[node as usize];
        node.rows = rows;
        if done && node.state != NodeState::Skipped {
            node.state = NodeState::Done;
        } else if !done && node.state == NodeState::Done {
            // a parent reads it again
            node.state = NodeState::Running;
        }
    }

    /// Take over the counts of the operators that `owner`'s kernel ran itself, once, and
    /// move their time from the owner to them.
    fn adopt<P: Planned>(&mut self, owner: u32, plans: &[P]) {
        let mut moved = Duration::ZERO;
        for (index, plan) in plans.iter().enumerate() {
            let child = self.nodes[owner as usize].children.get(index).copied();
            if let Some(child) = child.filter(|&c| !self.nodes[c as usize].tracked) {
                moved += self.adopt_node(child, plan);
            }
        }
        let node = &mut self.nodes[owner as usize];
        node.own = node.own.saturating_sub(moved);
    }

    /// Take over the counts of an untracked node and those below it. Returns the time to
    /// move from the operator that ran them, none when it was moved before.
    fn adopt_node<P: Planned>(&mut self, node: u32, plan: &P) -> Duration {
        let info = plan.info();
        let mut below = Duration::ZERO;
        for (index, child) in plan.below().iter().enumerate() {
            let known = self.nodes[node as usize].children.get(index).copied();
            // a kernel may choose the operators below it when it runs
            if let Some(known) = known.or_else(|| self.add(Some(node), index, &Bare(child.info())))
            {
                below += self.adopt_node(known, child);
            }
        }
        let n = &mut self.nodes[node as usize];
        if *n.operator != *info.operator {
            n.operator = info.operator.as_str().into();
            n.estimate = info.estimated_rows;
        }
        if info.fidelity().skipped.is_some() {
            n.state = NodeState::Skipped;
            return below;
        }
        if info.actual_rows < 0 {
            return below;
        }
        n.rows = info.actual_rows as u64;
        n.state = NodeState::Done;
        if std::mem::replace(&mut n.adopted, true) {
            return Duration::ZERO;
        }
        let total = Duration::try_from_secs_f64(info.time_ms / 1000.0).unwrap_or_default();
        n.own = total.saturating_sub(below);
        n.own + below
    }

    /// Bring a tracked node and those below it to the counts of the executed plan.
    fn settle(&mut self, node: u32, plan: &CursorPlan) {
        let info = &plan.operator;
        let n = &mut self.nodes[node as usize];
        if info.fidelity().skipped.is_some() {
            n.state = NodeState::Skipped;
        } else {
            n.rows = u64::try_from(info.actual_rows).unwrap_or(0);
            if plan.complete {
                n.state = NodeState::Done;
            } else if n.rows > 0 && n.state == NodeState::Waiting {
                n.state = NodeState::Running;
            }
        }
        // children the operator chose when it ran, such as the plan of a view's rebuild
        for index in self.nodes[node as usize].children.len()..plan.children.len() {
            if self
                .add(Some(node), index, &Bare(&plan.children[index].operator))
                .is_none()
            {
                break;
            }
        }
        for (index, child) in plan.children.iter().enumerate() {
            match self.nodes[node as usize].children.get(index).copied() {
                Some(c) if self.nodes[c as usize].tracked => self.settle(c, child),
                _ => {}
            }
        }
        self.adopt(node, &plan.children);
    }

    fn end(&mut self, outcome: Outcome) {
        self.outcome = Some(outcome);
        self.ended.get_or_insert_with(Instant::now);
    }

    fn snapshot(&self, started: Instant, now: Instant) -> ProgressSnapshot {
        let now = self.ended.unwrap_or(now);
        // the time since the last event, which the operator on top will be charged
        let current = self
            .active
            .last()
            .zip(self.last)
            .map(|(&top, last)| (top, now.saturating_duration_since(last.wall)));
        let own = |i: usize| {
            self.nodes[i].own
                + current
                    .filter(|&(top, _)| top as usize == i)
                    .map_or(Duration::ZERO, |(_, spent)| spent)
        };
        // every node follows its parent
        let mut totals: Vec<Duration> = (0..self.nodes.len()).map(own).collect();
        let time: Duration = totals.iter().sum();
        for i in (1..self.nodes.len()).rev() {
            if let Some(parent) = self.nodes[i].parent {
                let total = totals[i];
                totals[parent as usize] += total;
            }
        }
        let shown = |value: u64| (!self.redacted).then_some(value);
        let nodes = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| NodeProgress {
                id: n.id.clone(),
                operator: n.operator.clone(),
                state: n.state,
                rows: n.rows,
                batches: n.batches,
                started_ms: n
                    .started
                    .map(|at| millis(at.saturating_duration_since(started))),
                self_ms: millis(own(i)),
                total_ms: millis(totals[i]),
                cpu_ms: (n.tracked && processor::MEASURED && !self.redacted).then(|| millis(n.cpu)),
                memory_bytes: shown(n.memory.max(0) as u64).filter(|_| n.tracked),
                memory_peak_bytes: shown(n.memory_peak as u64).filter(|_| n.tracked),
                spilled_bytes: shown(n.spilled).filter(|_| n.tracked),
                fraction: n.fraction.filter(|_| !self.redacted),
                over_estimate: n.over_estimate(),
            })
            .collect();
        let mut slowest: Vec<usize> = (0..self.nodes.len())
            .filter(|&i| own(i) > Duration::ZERO)
            .collect();
        slowest.sort_by_key(|&i| (std::cmp::Reverse(own(i)), i));
        slowest.truncate(MAX_HOTSPOTS);
        let hotspots = slowest
            .into_iter()
            .map(|i| {
                let share = own(i).as_secs_f64() / time.as_secs_f64();
                Hotspot {
                    id: self.nodes[i].id.clone(),
                    operator: self.nodes[i].operator.clone(),
                    self_ms: millis(own(i)),
                    share,
                    hot: share > HOT_SHARE,
                }
            })
            .collect();
        ProgressSnapshot {
            plan: self.plan.clone(),
            nodes,
            hotspots,
            rows_sent: self.rows_sent,
            operator_memory_bytes: shown(
                self.nodes.iter().map(|n| n.memory).sum::<i64>().max(0) as u64
            ),
            spilled_bytes: shown(self.nodes.iter().map(|n| n.spilled).sum()),
            elapsed_ms: now.saturating_duration_since(started).as_millis() as u64,
            outcome: self.outcome,
        }
    }
}

/// A plan node without those below it, which [`Live::adopt_node`] adds as it meets them.
struct Bare<'a>(&'a PlanInfo);

impl Planned for Bare<'_> {
    fn info(&self) -> &PlanInfo {
        self.0
    }
    fn below(&self) -> &[Self] {
        &[]
    }
}

impl Node {
    fn hold(&mut self, bytes: i64) {
        self.memory = self.memory.saturating_add(bytes);
        self.memory_peak = self.memory_peak.max(self.memory);
    }

    fn over_estimate(&self) -> Option<f64> {
        // a hidden estimate is negative
        if self.estimate < 0.0 || self.state == NodeState::Skipped {
            return None;
        }
        let ratio = self.rows as f64 / self.estimate.max(1.0);
        (ratio >= MISESTIMATE_RATIO).then_some(ratio)
    }
}

#[cfg(test)]
thread_local! {
    /// How often this thread read the meters.
    static READINGS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[path = "progress_tests.rs"]
mod tests;
