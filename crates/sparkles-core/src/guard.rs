//! Write guards: checks that run on a transaction's post-state under the writer lock,
//! before anything is written, and may reject the commit. `sparkles-shacl` and
//! `sparkles-shex` provide write-time SHACL and ShEx validation as guards; the store only
//! knows this interface (and reads `mode` from [`config::CONFIG_FILE`]).

pub mod config;
pub mod generic;
pub mod introduced;
pub mod precondition;
pub mod quality;

pub use generic::{
    Before, CheckAction, EvalContext, ExactState, GenericCommitGuard, GuardCheck, GuardEngine,
    Pending,
};
pub use precondition::{HeadPrecondition, WriteGuardContract};

use crate::commit::{CommitInfo, CommitKind};
use crate::error::Result;
use crate::id::Id;
use crate::store::Snapshot;
use serde::Serialize;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Settings files with their contents, named as a database directory would name them.
pub type SettingsFiles = Vec<(String, Vec<u8>)>;

/// A check run before every commit of a store.
pub trait CommitGuard: Send + Sync {
    /// Validate the candidate state. A summary with status [`GuardStatus::Rejected`]
    /// aborts the commit (the store turns it into [`crate::Error::Rejected`]); an error
    /// aborts it too.
    fn check(&self, c: &Candidate<'_>) -> Result<ValidationSummary>;
    /// Called for a commit the guard saw once its write is durable and just before the
    /// store publishes its snapshot (with its sequence number), so a writer that waits
    /// for the publication checks against the state the commit left.
    fn committed(&self, _seq: u64) {}
    /// Called when a write bypassed the guard. `seq` is the commit number the
    /// bypassing write will take.
    fn bypassed(&self, _seq: u64) {}
    /// Whether the guard can check a commit against a state whose commit is not yet
    /// durable, and keep track of the states of the commits in flight until each is
    /// published ([`committed`](Self::committed) is called in commit order, possibly
    /// after the next commit was checked). A guard that cannot has its commits checked
    /// against the durable head, one group commit at a time.
    fn speculative(&self) -> bool {
        false
    }
    /// Called when the store closes cleanly, under the writer lock, with the head commit
    /// and the snapshot that shows it, so a guard can keep what it knows of the head for
    /// the next open. It must not call a method of the store that takes the writer lock,
    /// and its failures are its own to log. During catalog disposal it may look up
    /// datasets. A catalog management call made from it on the disposing thread is
    /// refused at once with a `catalog-disposing` conflict. It can queue the call with
    /// `sparkles::Catalog::defer`, which runs it on the same thread after the disposing
    /// call releases the catalog. Deferred calls live only in memory, so the guard's
    /// work must be idempotent. Members
    /// closed during unwinding can skip this clean-close checkpoint; required
    /// resource shutdown and root exclusion still apply.
    fn close(&self, _head: &CommitInfo, _snapshot: &Snapshot) {}
    /// Called after a compaction published `new`, which holds the data of `old` with
    /// renumbered terms, while the writer lock is still held. A guard that keeps ids
    /// translates them (or forgets them).
    fn rekey(&self, _old: &Snapshot, _new: &Snapshot) {}
    /// The files that configure this guard in a database directory, for a copy of an
    /// in-memory store: [`config::CONFIG_FILE`] first, then the shapes or schema file it
    /// names. `None` when the guard has no such configuration, and the copy then has no
    /// guard. An error refuses the copy. It is called with the store's writer lock held,
    /// so it must not wait for that lock.
    fn settings_files(&self) -> Result<Option<SettingsFiles>> {
        Ok(None)
    }
    /// A short description, for errors and status.
    fn describe(&self) -> String;
    /// The summary of an authorized bypass, including any constituent guards.
    fn bypass_summary(&self) -> ValidationSummary {
        let mut summary =
            ValidationSummary::empty(GuardStatus::Bypassed, GuardMode::Off, Severity::Violation);
        summary.language = self.language();
        summary
    }
    /// The quality record the guard of `language` keeps.
    fn quality(&self, _language: GuardLanguage) -> Option<Arc<quality::QualityLog>> {
        None
    }
    /// The shape language this guard validates with.
    fn language(&self) -> GuardLanguage {
        GuardLanguage::Shacl
    }
}

/// Sees the outcome of every guard decision of a store (for metrics and logs): the
/// summary of a check (including rejections) or of a bypass, or the error that aborted
/// the check, with the time the check took. `language` is the installed guard's (SHACL
/// when a required guard is missing).
pub trait GuardObserver: Send + Sync {
    fn observe(
        &self,
        language: GuardLanguage,
        kind: CommitKind,
        outcome: std::result::Result<&ValidationSummary, &crate::Error>,
        elapsed: Duration,
    );
}

/// A commit about to happen.
pub struct Candidate<'a> {
    /// the committed state the transaction started from
    pub base: &'a Snapshot,
    /// the state after the transaction (uncommitted)
    pub view: Arc<Snapshot>,
    pub kind: CommitKind,
    pub changes: Changes<'a>,
    pub opts: &'a WriteOptions,
}

/// What a transaction changed.
#[derive(Clone, Copy)]
pub enum Changes<'a> {
    /// effective inserts (`1`) and deletes (`2`) of the WAL path
    Log(&'a [(u8, [Id; 4])]),
    /// a transaction committed by a rebuild: its small changes plus a bulk batch
    Rebuilt {
        log: &'a [(u8, [Id; 4])],
        bulk: &'a [[Id; 4]],
    },
    /// a rebuild from sources (bulk loads): anything may have changed
    Unknown,
}

impl Changes<'_> {
    /// The graph ids touched, or `None` when unknown.
    pub fn graphs(&self) -> Option<Vec<u64>> {
        let mut g: Vec<u64> = match self {
            Changes::Log(log) => log.iter().map(|(_, q)| q[3].0).collect(),
            Changes::Rebuilt { log, bulk } => log
                .iter()
                .map(|(_, q)| q[3].0)
                .chain(bulk.iter().map(|q| q[3].0))
                .collect(),
            Changes::Unknown => return None,
        };
        g.sort_unstable();
        g.dedup();
        Some(g)
    }
}

/// Per-write options for guards.
#[derive(Clone, Debug, Default)]
pub struct WriteOptions {
    /// skip the guard (counted and logged; callers decide who may)
    pub bypass_validation: bool,
    /// the request's deadline (a guard also applies its own budget)
    pub deadline: Option<Instant>,
    pub cancel: Option<Arc<AtomicBool>>,
    /// Additional cancellation sources, intersected with `cancel`.
    pub cancellation: Option<crate::task::Cancellation>,
    /// results carried in a summary (the guard's default if `None`)
    pub report_limit: Option<usize>,
    /// Optional SHACL nodes to check in full on a dry run's candidate.
    pub preview_focus: Option<Arc<[oxrdf::Term]>>,
    /// the message recorded with the commit (see
    /// [`annotations::validate_message`](crate::annotations::validate_message))
    pub message: Option<Arc<str>>,
    /// who makes the write, recorded with its changes in the change log (a server
    /// records its authenticated caller)
    pub author: Option<Arc<str>>,
    /// checked once the writer lock is held, before anything is written
    pub precondition: Option<Precondition>,
    /// Fail with [`Error::WriterBusy`](crate::Error::WriterBusy) instead of waiting for
    /// another write. With group commit this also covers a running fence, queued commits
    /// and a commit that would be grouped, since a grouped commit waits for its fence. On a
    /// store whose group commit has failed, the write fails with
    /// [`Error::Poisoned`](crate::Error::Poisoned), which no retry can fix.
    pub no_wait: bool,
    /// The graphs the write may change (`None`: every graph). An insert or delete in
    /// another graph fails with [`Error::NotPermitted`](crate::Error::NotPermitted)
    /// before the quad is looked up.
    pub graphs: Option<Arc<crate::access::GraphAccess>>,
    /// Preview the write instead of committing it: it runs as it would, then ends with
    /// [`Error::DryRun`](crate::Error::DryRun) where it would have committed, and
    /// nothing is written (see [`crate::preview`]). Guards see it on
    /// [`Candidate::opts`] and must record nothing for such a check.
    pub dry_run: Option<crate::preview::DryRun>,
    /// With `dry_run`, preview the write as the first commit of a branch that does not
    /// exist yet and would start at this branch's head, so the protection of this branch
    /// does not refuse it. A form's check of a session branch it has not created uses it
    /// (spec U02 §2.6). Without `dry_run` it does nothing.
    pub preview_as_new_branch: bool,
    /// Maximum input rows of a candidate bulk rebuild, including retained rows.
    /// Applies only to a dry run.
    pub max_bulk_preview_quads: Option<u64>,
    /// Run after the write is parsed, indexed and validated, right before it is
    /// published, for a transaction and for a bulk rebuild. An `Err` abandons the write,
    /// and nothing is published. The Python bindings use it to run the main thread's
    /// signal handlers before a load from a file object commits.
    pub before_publish: Option<PublishHook>,
    /// Receives the phase, the fraction done and the predicted time remaining of a load or
    /// a replace (see [`LoadObserver`](crate::task::LoadObserver)). Other writes ignore it.
    pub load_progress: Option<crate::task::LoadObserver>,
}

/// Metadata tied to the reserved sequence of a data commit.
#[doc(hidden)]
pub trait CommitIntent: Sync {
    /// Check permission under the writer before persisting an intent and
    /// again after its sync. A refusal after sync retires the intent.
    fn check(&self) -> Result<()> {
        Ok(())
    }
    /// Persist the metadata for `seq`. Once called, failure or unwind leaves the
    /// sequence unavailable until reopen.
    fn persist(&self, seq: u64) -> Result<()>;
    /// Durably withdraw what [`persist`](Self::persist) wrote, after the write was
    /// refused before anything of it was published. Success makes `seq` available
    /// again, and failure leaves it unavailable until reopen.
    fn retire(&self, seq: u64) -> Result<()>;
}

#[doc(hidden)]
pub type CommitHook<'a> = &'a dyn CommitIntent;

type PublishHookFn = Arc<dyn Fn() -> Result<()> + Send + Sync>;

/// The check of [`WriteOptions::before_publish`].
///
/// Ordinary hooks created with [`PublishHook::new`] run without holding
/// `BranchSet::metadata_publish_gate`, so hooks that acquire source-hold publication
/// locks (such as jobs and evidence) never invert lock order with branch deletion.
/// Hooks created with [`PublishHook::branch_metadata`] run under
/// `metadata_publish_gate.read()` after any ordinary hooks, keeping a single global lock
/// order (`writer -> holds.publishing -> holds.state -> metadata_publish_gate -> table`)
/// even when hooks are composed.
#[derive(Clone)]
pub struct PublishHook {
    ordinary: Option<PublishHookFn>,
    branch_metadata: Option<PublishHookFn>,
    stage_load_prefixes: bool,
}

impl PublishHook {
    pub fn new(f: impl Fn() -> Result<()> + Send + Sync + 'static) -> PublishHook {
        PublishHook {
            ordinary: Some(Arc::new(f)),
            branch_metadata: None,
            stage_load_prefixes: false,
        }
    }

    /// A publish hook that inspects live branch metadata (such as scratch/handoff
    /// membership, review-queue marks, or branch names) and must serialize against
    /// concurrent branch metadata updates, renames, and deletions via
    /// `BranchSet::metadata_publish_gate`.
    pub fn branch_metadata(f: impl Fn() -> Result<()> + Send + Sync + 'static) -> PublishHook {
        PublishHook {
            ordinary: None,
            branch_metadata: Some(Arc::new(f)),
            stage_load_prefixes: false,
        }
    }

    /// Compose two publish hooks while preserving the phase boundary: all ordinary hooks
    /// run before `metadata_publish_gate` is acquired, and all branch-metadata hooks run
    /// after it is acquired.
    pub fn compose(first: PublishHook, second: PublishHook) -> PublishHook {
        fn chain(a: Option<PublishHookFn>, b: Option<PublishHookFn>) -> Option<PublishHookFn> {
            match (a, b) {
                (Some(a), Some(b)) => Some(Arc::new(move || {
                    a()?;
                    b()
                })),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            }
        }
        PublishHook {
            ordinary: chain(first.ordinary, second.ordinary),
            branch_metadata: chain(first.branch_metadata, second.branch_metadata),
            stage_load_prefixes: first.stage_load_prefixes || second.stage_load_prefixes,
        }
    }

    /// Whether this hook has a branch-metadata phase requiring `metadata_publish_gate`.
    pub(crate) fn has_branch_metadata(&self) -> bool {
        self.branch_metadata.is_some()
    }

    /// Run only the ordinary (non-metadata-gated) phase.
    pub(crate) fn run_ordinary(&self) -> Result<()> {
        if let Some(f) = &self.ordinary {
            f()?;
        }
        Ok(())
    }

    /// Run only the branch-metadata phase (caller holds `metadata_publish_gate.read()`).
    pub(crate) fn run_branch_metadata(&self) -> Result<()> {
        if let Some(f) = &self.branch_metadata {
            f()?;
        }
        Ok(())
    }
}

impl std::fmt::Debug for PublishHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublishHook")
            .field("ordinary", &self.ordinary.is_some())
            .field("branch_metadata", &self.branch_metadata.is_some())
            .finish()
    }
}

/// A check of the committed state that a write depends on (an HTTP `If-Match`, say).
/// The store runs it with the writer lock held, on the head snapshot, so no other
/// commit can come between the check and the write. An `Err` (usually
/// [`Error::PreconditionFailed`](crate::Error::PreconditionFailed)) stops the write
/// before anything is written.
#[derive(Clone)]
pub struct Precondition(pub Arc<PreconditionFn>);

/// The check a [`Precondition`] runs.
pub type PreconditionFn = dyn Fn(&Snapshot) -> Result<()> + Send + Sync;

impl Precondition {
    pub fn new(f: impl Fn(&Snapshot) -> Result<()> + Send + Sync + 'static) -> Precondition {
        Precondition(Arc::new(f))
    }

    pub fn check(&self, head: &Snapshot) -> Result<()> {
        (self.0)(head)
    }
}

impl std::fmt::Debug for Precondition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Precondition")
    }
}

impl WriteOptions {
    /// The tracker of the load that these options run in.
    pub(crate) fn load_tracker(&self) -> Option<&Arc<crate::task::LoadTracker>> {
        self.load_progress.as_ref()?.tracker()
    }

    /// Run `load` with options that track it as one load of `input`, when these options
    /// observe loads. A load that runs as a step of a tracked one is not tracked
    /// on its own.
    pub(crate) fn track_load<T, E>(
        &self,
        input: impl FnOnce() -> crate::task::LoadInput,
        load: impl FnOnce(&WriteOptions) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let Some(observer) = &self.load_progress else {
            return load(self);
        };
        let Some((observer, tracker)) = observer.start(input) else {
            return load(self);
        };
        let tracked = WriteOptions {
            load_progress: Some(observer),
            ..self.clone()
        };
        tracker.begin(crate::task::LoadPhase::Parsing);
        let result = load(&tracked);
        match result {
            Ok(_) => tracker.done(),
            // A stream that the caller still holds must not report after the failure.
            Err(_) => tracker.fail(),
        }
        result
    }

    /// Publish a transactional load's prefixes with its data. This internal opt-in
    /// remains callable by external crates. Set it after installing any replacement
    /// publish hook. Cloning the options and composing hooks preserve it.
    #[doc(hidden)]
    pub fn stage_transactional_load_prefixes(&mut self) {
        self.before_publish
            .get_or_insert(PublishHook {
                ordinary: None,
                branch_metadata: None,
                stage_load_prefixes: false,
            })
            .stage_load_prefixes = true;
    }

    pub(crate) fn stages_transactional_load_prefixes(&self) -> bool {
        self.before_publish
            .as_ref()
            .is_some_and(|hook| hook.stage_load_prefixes)
    }

    /// [`Error::Cancelled`](crate::Error::Cancelled) once `cancel` is set,
    /// [`Error::Timeout`](crate::Error::Timeout) past the deadline: loads, replaces and
    /// the wait for the writer lock stop there, before anything is published.
    pub fn check(&self) -> Result<()> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(crate::Error::Cancelled);
        }
        if let Some(cancellation) = &self.cancellation {
            cancellation.check()?;
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(crate::Error::Timeout);
        }
        Ok(())
    }

    /// [`check`](Self::check), then the [`before_publish`](Self::before_publish) hook,
    /// then `check` again, since the hook may wait past the deadline or a cancellation:
    /// the last check of a write before it is published. A write with a
    /// [`CommitIntent`] runs `check` once more after persisting it.
    pub fn check_publish(&self) -> Result<()> {
        self.check()?;
        if let Some(hook) = &self.before_publish {
            hook.run_ordinary()?;
            self.check()?;
            hook.run_branch_metadata()?;
            self.check()?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GuardStatus {
    Passed,
    Warned,
    Rejected,
    Skipped,
    Bypassed,
}

impl GuardStatus {
    pub fn name(self) -> &'static str {
        match self {
            GuardStatus::Passed => "passed",
            GuardStatus::Warned => "warned",
            GuardStatus::Rejected => "rejected",
            GuardStatus::Skipped => "skipped",
            GuardStatus::Bypassed => "bypassed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuardMode {
    Reject,
    Warn,
    Off,
}

/// The shape language of a dataset's write-time validation (`language` in
/// `validation.json`; SHACL when absent).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuardLanguage {
    #[default]
    Shacl,
    Shex,
    Combined,
}

impl GuardLanguage {
    pub const ALL: [GuardLanguage; 3] = [Self::Shacl, Self::Shex, Self::Combined];

    /// `shacl` or `shex` (the `language` label of the validation metrics).
    pub fn name(self) -> &'static str {
        match self {
            GuardLanguage::Shacl => "shacl",
            GuardLanguage::Shex => "shex",
            GuardLanguage::Combined => "combined",
        }
    }

    /// `SHACL` or `ShEx`, for messages.
    pub fn title(self) -> &'static str {
        match self {
            GuardLanguage::Shacl => "SHACL",
            GuardLanguage::Shex => "ShEx",
            GuardLanguage::Combined => "SHACL and ShEx",
        }
    }

    /// The position in [`GuardLanguage::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Strategy {
    Full,
    Incremental,
    None,
}

/// A result severity, ranked `Violation` > `Warning` > `Info`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Violation,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SeverityCounts {
    pub violation: u64,
    pub warning: u64,
    pub info: u64,
}

/// What a guard found about one candidate commit.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationSummary {
    /// the guard's language; a ShEx guard's results are result-map entries, one per
    /// nonconformant association, each counted as a violation
    pub language: GuardLanguage,
    pub status: GuardStatus,
    pub mode: GuardMode,
    pub strategy: Strategy,
    pub threshold: Severity,
    /// `sh:conforms`: no results at all
    pub conforms: bool,
    /// results at or above the threshold
    pub blocking: u64,
    pub total: u64,
    pub by_severity: SeverityCounts,
    pub limit: usize,
    pub truncated: bool,
    pub millis: u64,
    /// the first `limit` results (blocking first), as JSON
    pub results: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shapes_error: Option<String>,
    /// grandfather mode: the blocking results the write introduced (those the state
    /// before it did not have), which alone decide
    #[serde(skip_serializing_if = "Option::is_none")]
    pub introduced: Option<u64>,
    /// the focus nodes validated (an incremental validation lists the results of these
    /// alone; the counts are those of the whole state)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_nodes: Option<u64>,
    /// An independent complete report for the requested dry-run nodes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused: Option<Box<serde_json::Value>>,
    /// why the write, or some shape, was validated in full instead of incrementally
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    /// the same results as a Turtle `sh:ValidationReport`, for rejections
    #[serde(skip)]
    pub report_turtle: Option<String>,
    /// Individual decisions in configuration order for a combined guard.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub guards: Vec<ValidationSummary>,
}

impl ValidationSummary {
    /// A summary with no findings (of a SHACL guard; set `language` for another).
    pub fn empty(status: GuardStatus, mode: GuardMode, threshold: Severity) -> ValidationSummary {
        ValidationSummary {
            language: GuardLanguage::Shacl,
            status,
            mode,
            strategy: Strategy::None,
            threshold,
            conforms: true,
            blocking: 0,
            total: 0,
            by_severity: SeverityCounts::default(),
            limit: 0,
            truncated: false,
            millis: 0,
            results: Vec::new(),
            shapes_error: None,
            introduced: None,
            focus_nodes: None,
            focused: None,
            fallback: None,
            report_turtle: None,
            guards: Vec::new(),
        }
    }

    /// Aggregate decisions on one candidate state. Child report limits, findings and
    /// policies stay with their corresponding sections.
    pub fn combined(guards: Vec<Self>) -> Self {
        let mut summary = Self::empty(GuardStatus::Skipped, GuardMode::Off, Severity::Violation);
        summary.language = GuardLanguage::Combined;
        let rank = |status| match status {
            GuardStatus::Skipped => 0,
            GuardStatus::Bypassed => 1,
            GuardStatus::Passed => 2,
            GuardStatus::Warned => 3,
            GuardStatus::Rejected => 4,
        };
        for g in &guards {
            if rank(g.status) > rank(summary.status) {
                summary.status = g.status;
            }
            if g.mode == GuardMode::Reject || summary.mode == GuardMode::Off {
                summary.mode = g.mode;
            }
            if g.strategy == Strategy::Full || summary.strategy == Strategy::None {
                summary.strategy = g.strategy;
            }
            summary.conforms &= g.conforms && g.shapes_error.is_none();
            summary.blocking = summary.blocking.saturating_add(g.blocking);
            summary.total = summary.total.saturating_add(g.total);
            summary.by_severity.violation = summary
                .by_severity
                .violation
                .saturating_add(g.by_severity.violation);
            summary.by_severity.warning = summary
                .by_severity
                .warning
                .saturating_add(g.by_severity.warning);
            summary.by_severity.info = summary.by_severity.info.saturating_add(g.by_severity.info);
            summary.limit = summary.limit.saturating_add(g.limit);
            summary.truncated |= g.truncated;
            summary.millis = summary.millis.saturating_add(g.millis);
        }
        summary.guards = guards;
        summary
    }

    /// Whether any guard has blocking results under its own baseline policy.
    pub fn blocks(&self) -> bool {
        if self.guards.is_empty() {
            self.introduced.unwrap_or(self.blocking) > 0
        } else {
            self.guards.iter().any(Self::blocks)
        }
    }

    /// `Sparkles-Validation` header value (an RFC 9651 Dictionary). A ShEx guard's adds
    /// `lang=shex` after `strategy`. A combined header adds `lang=combined` and the
    /// status of each constituent. A standalone SHACL header has no `lang`.
    pub fn header(&self) -> String {
        let mode = match self.mode {
            GuardMode::Reject => "reject",
            GuardMode::Warn => "warn",
            GuardMode::Off => "off",
        };
        let strategy = match self.strategy {
            Strategy::Full => "full",
            Strategy::Incremental => "incremental",
            Strategy::None => "none",
        };
        let lang = match self.language {
            GuardLanguage::Shacl => "",
            GuardLanguage::Shex => ", lang=shex",
            GuardLanguage::Combined => ", lang=combined",
        };
        let introduced = match self.introduced {
            Some(n) => format!(", introduced={n}"),
            None => String::new(),
        };
        let mut header = format!(
            "status={}, mode={}, strategy={}{lang}, blocking={}{introduced}, total={}, violations={}, warnings={}, infos={}, ms={}",
            self.status.name(),
            mode,
            strategy,
            self.blocking,
            self.total,
            self.by_severity.violation,
            self.by_severity.warning,
            self.by_severity.info,
            self.millis
        );
        use std::fmt::Write as _;
        for guard in &self.guards {
            let _ = write!(
                header,
                ", {}-status={}",
                guard.language.name(),
                guard.status.name()
            );
        }
        header
    }
}

/// A commit a guard rejected: nothing was written.
#[derive(Clone, Debug)]
pub struct Rejection {
    pub summary: ValidationSummary,
    /// the head, unchanged
    pub head: u64,
    pub kind: CommitKind,
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.summary.language == GuardLanguage::Combined {
            return write!(f, "write-time validation failed; nothing was committed");
        }
        if self.summary.language == GuardLanguage::Shex {
            let n = self.summary.introduced.unwrap_or(self.summary.blocking);
            let new = if self.summary.introduced.is_some() {
                "new "
            } else {
                ""
            };
            return match &self.summary.shapes_error {
                Some(e) => write!(
                    f,
                    "ShEx validation failed: the schema cannot be used ({e}); nothing was committed"
                ),
                None => write!(
                    f,
                    "ShEx validation failed: {n} {new}nonconformant association{}; nothing was committed",
                    if n == 1 { "" } else { "s" }
                ),
            };
        }
        match &self.summary.shapes_error {
            Some(e) => write!(
                f,
                "SHACL validation failed: the shapes graph cannot be read ({e}); nothing was committed"
            ),
            None => write!(
                f,
                "SHACL validation failed: {} {}blocking result{} (threshold {}); nothing was committed",
                self.summary.introduced.unwrap_or(self.summary.blocking),
                if self.summary.introduced.is_some() {
                    "new "
                } else {
                    ""
                },
                if self.summary.introduced.unwrap_or(self.summary.blocking) == 1 {
                    ""
                } else {
                    "s"
                },
                match self.summary.threshold {
                    Severity::Violation => "violation",
                    Severity::Warning => "warning",
                    Severity::Info => "info",
                }
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transactional_load_prefixes_survive_clone_and_composition_in_either_order() {
        for flagged_first in [false, true] {
            let events = Arc::new(std::sync::Mutex::new(Vec::new()));
            let record = |phase: &'static str| {
                let events = events.clone();
                move || {
                    events.lock().unwrap().push(phase);
                    Ok(())
                }
            };
            let mut opts = WriteOptions {
                before_publish: Some(PublishHook::branch_metadata(record("metadata"))),
                ..Default::default()
            };
            assert!(!opts.stages_transactional_load_prefixes());
            opts.stage_transactional_load_prefixes();
            let flagged = opts.clone().before_publish.unwrap();
            let ordinary = PublishHook::new(record("ordinary"));
            opts.before_publish = Some(if flagged_first {
                PublishHook::compose(flagged, ordinary)
            } else {
                PublishHook::compose(ordinary, flagged)
            });
            assert!(opts.stages_transactional_load_prefixes());
            opts.check_publish().unwrap();
            assert_eq!(events.lock().unwrap().as_slice(), ["ordinary", "metadata"]);
        }
    }

    #[test]
    fn combined_blocking_uses_each_guards_baseline() {
        let mut shacl =
            ValidationSummary::empty(GuardStatus::Passed, GuardMode::Reject, Severity::Violation);
        shacl.blocking = 3;
        shacl.introduced = Some(0);
        let mut shex = shacl.clone();
        shex.language = GuardLanguage::Shex;
        let mut combined = ValidationSummary::combined(vec![shacl, shex]);
        assert_eq!(combined.blocking, 6);
        assert!(!combined.blocks());
        combined.guards[1].introduced = Some(1);
        assert!(combined.blocks());
        combined.guards[1].introduced = None;
        assert!(combined.blocks());
    }

    #[test]
    fn shex_summaries() {
        let mut s = ValidationSummary::empty(
            GuardStatus::Rejected,
            GuardMode::Reject,
            Severity::Violation,
        );
        s.strategy = Strategy::Full;
        s.blocking = 3;
        assert!(
            s.header()
                .starts_with("status=rejected, mode=reject, strategy=full, blocking=3,")
        );
        s.language = GuardLanguage::Shex;
        assert!(
            s.header()
                .starts_with("status=rejected, mode=reject, strategy=full, lang=shex, blocking=3,"),
            "{}",
            s.header()
        );
        let r = Rejection {
            summary: s,
            head: 1,
            kind: CommitKind::Transaction,
        };
        assert_eq!(
            r.to_string(),
            "ShEx validation failed: 3 nonconformant associations; nothing was committed"
        );
        assert_eq!(
            serde_json::to_value(&r.summary).unwrap()["language"],
            "shex"
        );
    }
}

// ---------------------------------------------------------------------------
// Merge gates (spec C31, roadmap item 1136)
// ---------------------------------------------------------------------------

/// The managed graph that holds the run record of each gated merge. Merges never carry
/// it from one branch to another, so a record exists only on the branch whose gated merge
/// wrote it.
pub const RUNS_GRAPH: &str = "urn:x-sparkles:checks:runs";

/// The result of one required suite evaluated on a merge candidate.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SuiteVerdict {
    pub suite_iri: String,
    /// the revision the branch pins
    pub revision: String,
    pub passed: bool,
    /// the IRIs of the checks that block the suite
    pub blocked: Vec<String>,
    /// why the suite could not be judged at all, such as `suite-missing`,
    /// `suite-invalid` or `suite-revision-mismatch`. Such a failure cannot be
    /// overridden.
    pub error: Option<String>,
    /// the suite's report (`SuiteReport::to_json` of the runner), or the error
    pub report_json: serde_json::Value,
}

/// An administrator's override of a failed gate, bound to the exact source and target
/// heads of one merge (`MergeOptions::expect_source` and `expect_target` must be set)
/// and to the checks it names.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateOverride {
    /// who overrides, as the caller authenticated them
    pub principal: String,
    pub reason: String,
    /// the IRIs of the blocking checks the override accepts. Every blocking check must
    /// be named.
    pub checks: Vec<String>,
}

/// What a merge gate found about one merge candidate.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GateVerdict {
    pub passed: bool,
    pub suites: Vec<SuiteVerdict>,
    /// the override that let a failed gate merge
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overridden: Option<GateOverride>,
    /// The source and target branches and heads the verdict is about, which an override
    /// must name. The merge sets them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<crate::branch::NamedCommitRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<crate::branch::NamedCommitRef>,
}

impl GateVerdict {
    /// The verdict as JSON: `passed`, `overridden` and each suite's report.
    pub fn to_json(&self) -> serde_json::Value {
        let at = |c: &Option<crate::branch::NamedCommitRef>| {
            c.as_ref().map(|c| {
                serde_json::json!({ "branch": c.branch, "branchId": c.branch_id, "seq": c.seq })
            })
        };
        serde_json::json!({
            "passed": self.passed,
            "overridden": self.overridden,
            "source": at(&self.source),
            "target": at(&self.target),
            "suites": self.suites.iter().map(|s| serde_json::json!({
                "suite": s.suite_iri,
                "revision": s.revision,
                "passed": s.passed,
                "blocked": s.blocked,
                "error": s.error,
                "report": s.report_json,
            })).collect::<Vec<_>>(),
        })
    }
}

impl std::fmt::Display for GateVerdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let failed: Vec<String> = self
            .suites
            .iter()
            .filter(|s| !s.passed)
            .map(|s| match &s.error {
                Some(code) => format!("<{}> ({code})", s.suite_iri),
                None => format!("<{}> (blocked by {})", s.suite_iri, s.blocked.join(", ")),
            })
            .collect();
        if failed.is_empty() {
            write!(f, "all required gate suites passed")
        } else {
            write!(
                f,
                "{} required gate suite(s) failed: {}",
                failed.len(),
                failed.join("; ")
            )
        }
    }
}

/// Resource bounds for each gate check.
#[derive(Clone, Debug, Default)]
pub struct GateOptions {
    pub deadline: Option<Instant>,
    pub cancel: Option<Arc<AtomicBool>>,
    pub timeout_per_check: Option<Duration>,
    /// The caller's resource limits, which lower the gate's own finite defaults.
    pub limits: GateLimits,
}

/// The resource limits a caller, such as a server, sets on the checks of a merge gate.
/// Each field that is set lowers the gate's own finite default, and a field that is
/// `None` keeps that default. The gate runs under the target's writer lock, so it never
/// runs unbounded.
#[derive(Clone, Debug, Default)]
pub struct GateLimits {
    /// Dataset gate settings, before the caller's query limits are applied.
    pub settings: Option<GateSettings>,
    /// the estimated memory of one query's intermediate results
    pub max_memory_bytes: Option<u64>,
    /// the rows of any intermediate result of one query
    pub max_rows: Option<usize>,
    /// the rows all operators of one check's queries produce together
    pub max_rows_produced: Option<u64>,
    /// the validation results one check retains
    pub max_results: Option<usize>,
    /// the estimated bytes of the retained results of one check
    pub max_report_bytes: Option<u64>,
    /// a server-wide memory pool the gate's queries take their memory from
    pub pool: Option<Arc<crate::sparql::pool::QueryPool>>,
}

/// Finite merge gate budgets, shared by HTTP requests and background tasks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GateSettings {
    pub timeout_ms: u64,
    pub check_timeout_ms: u64,
    pub query_memory_bytes: u64,
    pub max_rows: usize,
    pub max_rows_produced: u64,
    pub max_results: usize,
    pub max_report_bytes: u64,
    pub gate_report_bytes: usize,
}

/// The merge a run record describes.
#[derive(Clone, Debug)]
pub struct GateRecordContext {
    /// Random namespace installed before the first trusted record.
    pub namespace: uuid::Uuid,
    pub source: crate::branch::NamedCommitRef,
    /// the target head the merge commit follows
    pub target: crate::branch::NamedCommitRef,
    /// milliseconds since the Unix epoch
    pub at_millis: i64,
}

/// A check that runs required gate suites on a merge candidate and may refuse the
/// merge. Installed on a store beside the write guard. The write guard's
/// `bypass_validation` does not reach this gate.
pub trait MergeGate: Send + Sync {
    /// Run the required suites on the candidate. `base` is the state the merge starts
    /// from, which holds the suite graphs and shapes. `candidate` is the uncommitted
    /// merge result. `required` lists the suite IRIs and their pinned revisions from
    /// `branches.json`.
    fn check(
        &self,
        base: &Arc<Snapshot>,
        candidate: &Arc<Snapshot>,
        required: &[crate::store::RequiredSuite],
        opts: &GateOptions,
    ) -> Result<GateVerdict>;

    /// The quads of the run record of a merge the verdict lets through, all in
    /// [`RUNS_GRAPH`]. They are written in the merge commit itself.
    fn record(&self, verdict: &GateVerdict, ctx: &GateRecordContext) -> Result<Vec<oxrdf::Quad>>;
}
