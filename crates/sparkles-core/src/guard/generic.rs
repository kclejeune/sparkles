//! Shared write-time validation commit-guard state machine ([`GenericCommitGuard`]).
//!
//! Both `sparkles-shacl` and `sparkles-shex` enforce write-time validation over the same
//! commit lifecycle:
//!
//! - tracking the published schema/model, baseline summary, exact head counts and in-flight
//!   [`Pending`] states (either one at a time or queued speculatively under group commit),
//! - counting decisions, recording recent checks/rejections and timing full validations,
//! - ensuring dry-run checks mutate no counters, history, baseline or pending state,
//! - writing `validation-status.json` on publication and invalidating cached head state on
//!   bypasses or unjudged commits.
//!
//! Engine-specific compilation, incremental target/typing propagation, persisted auxiliary
//! caches (such as ShEx's `validation-typing.bin`) and configuration schemas remain in each
//! validator crate via [`GuardEngine`].

use super::config::{
    Baseline, BaselinePolicy, CONFIG_FILE, CheckHistory, Counters, DecisionCounts, STATUS_FILE,
    StatusFile, remove_files,
};
use super::quality::{Listed, QualityDelta, QualityLog, Staged, Totals};
use super::{
    Candidate, CommitGuard, GuardLanguage, GuardMode, GuardStatus, Severity, ValidationSummary,
    WriteOptions,
};
use crate::commit::CommitInfo;
use crate::error::Result;
use crate::store::{Snapshot, Store};
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Which pre-state report can be used for grandfather comparison.
#[derive(Clone, Copy)]
pub enum Before<'a, M> {
    /// Initial configuration establishes a baseline, including existing violations.
    Establish,
    Known(&'a Arc<Snapshot>, &'a M),
    /// A bypass left an unparseable pre-schema; no result is proven grandfathered.
    Unproven,
}

/// Exact head validation state tracked across commits.
pub trait ExactState: Clone + Send + 'static {
    /// The commit sequence number this exact state describes.
    fn commit(&self) -> u64;
    /// A copy of this state carried forward to `seq` (for skipped commits).
    fn with_commit(&self, seq: u64) -> Self;
}

/// One candidate commit checked and awaiting publication.
pub struct Pending<M, X, D = ()> {
    pub seq: u64,
    pub model: Option<M>,
    pub baseline: Baseline,
    pub exact: Option<X>,
    pub extra: D,
    /// what the commit adds to the quality record
    pub quality: Staged,
}

/// Pending entry associated with a [`GuardEngine`].
pub type EnginePending<E> =
    Pending<<E as GuardEngine>::Model, <E as GuardEngine>::Exact, <E as GuardEngine>::Extra>;

/// The result of validating a candidate commit.
pub struct GuardCheck<M, X, D = ()> {
    pub summary: ValidationSummary,
    pub exact: Option<X>,
    pub model: Option<M>,
    pub extra: D,
    /// the results the write changed, when [`EvalContext::records`]
    pub quality: Option<Box<QualityDelta>>,
}

/// Decision returned by [`GuardEngine::evaluate`] for one candidate commit.
pub enum CheckAction<M, X, D = ()> {
    /// The write cannot affect validation results; carry forward the head state.
    Skipped,
    /// The shapes or schema graph failed to parse or compile; reject the write.
    ShapesError(String),
    /// The candidate was validated and produced a summary and updated exact state.
    Checked(Box<GuardCheck<M, X, D>>),
}

/// Context passed into [`GuardEngine::evaluate`].
pub struct EvalContext<'a> {
    seq: u64,
    live: bool,
    mode: GuardMode,
    baseline_policy: BaselinePolicy,
    timeout_seconds: f64,
    report_limit: usize,
    last_full: &'a AtomicU64,
    records: bool,
}

impl<'a> EvalContext<'a> {
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn live(&self) -> bool {
        self.live
    }

    pub fn mode(&self) -> GuardMode {
        self.mode
    }

    pub fn grandfather(&self) -> bool {
        self.baseline_policy == BaselinePolicy::Grandfather
    }

    pub fn deadline(&self, t0: Instant, o: &WriteOptions) -> Instant {
        deadline(self.timeout_seconds, t0, o)
    }

    pub fn limit(&self, o: &WriteOptions) -> usize {
        report_limit(self.report_limit, o)
    }

    /// Whether the commit's results go into the quality record.
    pub fn records(&self) -> bool {
        self.records
    }

    /// Record the duration of a full validation, ignoring dry runs.
    pub fn record_full_millis(&self, ms: u64) {
        if self.live {
            self.last_full.store(ms, Ordering::Relaxed);
        }
    }
}

/// Engine-specific behaviour plugged into [`GenericCommitGuard`].
pub trait GuardEngine: Send + Sync + 'static {
    type Model: Clone + Send + Sync + 'static;
    type Exact: ExactState;
    type Extra: Send + 'static;

    const LANGUAGE: GuardLanguage;
    const SPECULATIVE: bool = false;

    fn mode(&self) -> GuardMode;

    fn threshold(&self) -> Severity {
        Severity::Violation
    }

    fn baseline_policy(&self) -> BaselinePolicy;

    fn timeout_seconds(&self) -> f64;

    fn report_limit(&self) -> usize;

    fn skip_extra(&self) -> Self::Extra;

    fn evaluate(
        &self,
        candidate: &Candidate<'_>,
        ctx: &EvalContext<'_>,
        model: &Self::Model,
        base_baseline: Option<&Baseline>,
        base_exact: Option<Self::Exact>,
    ) -> Result<CheckAction<Self::Model, Self::Exact, Self::Extra>>;

    fn on_committed(
        &self,
        _seq: u64,
        _extra: Self::Extra,
        _model_updated: bool,
        _persist: Option<&(PathBuf, String)>,
    ) {
    }

    fn on_committed_unknown(&self, _seq: u64, _persist: Option<&(PathBuf, String)>) {}

    fn on_bypassed(&self, _seq: u64, _persist: Option<&(PathBuf, String)>) {}

    fn on_close(
        &self,
        _head: &CommitInfo,
        _snapshot: &Snapshot,
        _persist: Option<&(PathBuf, String)>,
        _model: &Self::Model,
    ) {
    }

    fn on_rekey(&self, _old: &Snapshot, _new: &Snapshot) {}
}

/// Shared commit-guard state machine parameterized over an engine adapter `E`.
pub struct GenericCommitGuard<E: GuardEngine> {
    engine: E,
    model: RwLock<E::Model>,
    /// States of commits checked and not yet published, in commit order.
    pending: Mutex<Vec<EnginePending<E>>>,
    baseline: Mutex<Option<Baseline>>,
    exact: Mutex<Option<E::Exact>>,
    counters: DecisionCounts,
    last_full: AtomicU64,
    history: CheckHistory,
    /// Database directory and SHA-256 of its `validation.json`, when persistent.
    persist: Option<(PathBuf, String)>,
    /// the results of each validated commit, unless the configuration turns them off
    quality: OnceLock<Arc<QualityLog>>,
    /// the results the guard was established with, until it has a record
    established: Mutex<Option<(u64, Listed, Totals)>>,
}

impl<E: GuardEngine> GenericCommitGuard<E> {
    pub fn new(engine: E, model: E::Model, persist: Option<(PathBuf, String)>) -> Self {
        Self {
            engine,
            model: RwLock::new(model),
            pending: Mutex::new(Vec::new()),
            baseline: Mutex::new(None),
            exact: Mutex::new(None),
            counters: DecisionCounts::default(),
            last_full: AtomicU64::new(u64::MAX),
            history: CheckHistory::default(),
            persist,
            quality: OnceLock::new(),
            established: Mutex::new(None),
        }
    }

    pub fn engine(&self) -> &E {
        &self.engine
    }

    pub fn engine_mut(&mut self) -> &mut E {
        &mut self.engine
    }

    pub fn model(&self) -> E::Model {
        self.model.read().clone()
    }

    pub fn baseline(&self) -> Option<Baseline> {
        self.baseline.lock().clone()
    }

    pub fn exact(&self) -> Option<E::Exact> {
        self.exact.lock().clone()
    }

    pub fn set_baseline(&self, baseline: Option<Baseline>) {
        *self.baseline.lock() = baseline;
    }

    pub fn set_exact(&self, exact: Option<E::Exact>) {
        *self.exact.lock() = exact;
    }

    pub fn counters(&self) -> Counters {
        self.counters.get()
    }

    pub fn history(&self) -> &CheckHistory {
        &self.history
    }

    pub fn persist(&self) -> Option<&(PathBuf, String)> {
        self.persist.as_ref()
    }

    pub fn set_persist(&mut self, persist: Option<(PathBuf, String)>) {
        self.persist = persist;
    }

    /// The quality record of this guard.
    pub fn quality(&self) -> Option<&Arc<QualityLog>> {
        self.quality.get()
    }

    /// Keep the results the guard was established with at `commit` for its record.
    pub fn establish_quality(&self, commit: u64, results: Listed, totals: Totals) {
        *self.established.lock() = Some((commit, results, totals));
    }

    /// Record the results of every commit in `log`, starting with those the guard was
    /// established with. `config` identifies the guard's configuration. A guard that has
    /// a record keeps it.
    pub fn attach_quality(&self, log: Arc<QualityLog>, config: &str) {
        if self.quality.get().is_some() {
            return;
        }
        match self.established.lock().take() {
            Some((commit, results, totals)) => log.establish(commit, config, results, totals),
            None => log.set_expected(config),
        }
        let _ = self.quality.set(log);
    }

    pub fn record_full_millis(&self, ms: u64) {
        self.last_full.store(ms, Ordering::Relaxed);
    }

    pub fn last_full_millis(&self) -> Option<u64> {
        let last = self.last_full.load(Ordering::Relaxed);
        (last != u64::MAX).then_some(last)
    }

    pub fn grandfather(&self) -> bool {
        self.engine.baseline_policy() == BaselinePolicy::Grandfather
    }

    pub fn deadline(&self, t0: Instant, o: &WriteOptions) -> Instant {
        deadline(self.engine.timeout_seconds(), t0, o)
    }

    pub fn limit(&self, o: &WriteOptions) -> usize {
        report_limit(self.engine.report_limit(), o)
    }

    pub fn rejects_initial(&self, summary: &ValidationSummary) -> bool {
        rejects_initial(self.engine.mode(), self.engine.baseline_policy(), summary)
    }

    /// Lock the in-flight pending queue (for engine-internal inspection and tests).
    pub fn pending(&self) -> parking_lot::MutexGuard<'_, Vec<EnginePending<E>>> {
        self.pending.lock()
    }

    /// Create an independent detached fork with a fresh validation state.
    pub fn fork_with(&self, engine: E, model: E::Model) -> Self {
        Self::new(engine, model, None)
    }

    /// Promote a detached guard into a persistent guard, preserving counters, history,
    /// baseline and exact state while clearing any un-published pending queue.
    pub fn retain_persistent(
        &self,
        engine: E,
        root: &Path,
        hash: String,
        head: u64,
    ) -> (Self, Option<StatusFile>) {
        let baseline = self.baseline.lock().clone();
        let exact = self.exact.lock().clone();
        let status = baseline
            .as_ref()
            .filter(|b| b.commit == head && b.conforms.is_some() && exact.is_some())
            .map(|b| StatusFile::of(b, &hash));
        let guard = Self {
            engine,
            model: RwLock::new(self.model()),
            pending: Mutex::new(Vec::new()),
            baseline: Mutex::new(baseline),
            exact: Mutex::new(exact),
            counters: self.counters.clone(),
            last_full: AtomicU64::new(self.last_full.load(Ordering::Relaxed)),
            history: self.history.clone(),
            persist: Some((root.to_path_buf(), hash)),
            quality: self.quality.clone(),
            established: Mutex::new(self.established.lock().take()),
        };
        (guard, status)
    }

    /// Discard a candidate's staged state when another guard refused it.
    pub fn discard_pending(&self, seq: u64) {
        self.pending.lock().retain(|p| p.seq < seq);
    }

    /// What the guard knows of the state at commit `base`: the model in force, and the
    /// baseline and exact state when known. Speculative commits read from in-flight
    /// pending entries before falling back to published state.
    fn state_at(&self, base: u64) -> (E::Model, Option<Baseline>, Option<E::Exact>) {
        let pending = self.pending.lock();
        let model = if E::SPECULATIVE {
            pending
                .iter()
                .rev()
                .filter(|p| p.seq <= base)
                .find_map(|p| p.model.clone())
                .unwrap_or_else(|| self.model.read().clone())
        } else {
            self.model.read().clone()
        };
        if E::SPECULATIVE
            && let Some(p) = pending.iter().find(|p| p.seq == base)
        {
            return (model, Some(p.baseline.clone()), p.exact.clone());
        }
        // A baseline of another commit says nothing of this one: a write that bypassed
        // the guard sits between them.
        let baseline = self.baseline.lock().clone().map(|b| {
            if b.commit == base {
                b
            } else {
                Baseline {
                    conforms: None,
                    ..b
                }
            }
        });
        let exact = self.exact.lock().clone().filter(|e| e.commit() == base);
        (model, baseline, exact)
    }

    /// Whether the quality record knows the results at commit `base`, published or in
    /// flight. A guard without a record needs none.
    fn quality_knows(&self, base: u64) -> bool {
        let Some(q) = self.quality.get() else {
            return true;
        };
        let pending = self.pending.lock();
        if E::SPECULATIVE
            && let Some(p) = pending.iter().find(|p| p.seq == base)
        {
            return !matches!(p.quality, Staged::Nothing);
        }
        q.knows(base)
    }

    fn stage(&self, p: EnginePending<E>) {
        let mut pending = self.pending.lock();
        if E::SPECULATIVE {
            pending.retain(|q| q.seq < p.seq);
        } else {
            pending.clear();
        }
        pending.push(p);
    }

    fn skipped(
        &self,
        seq: u64,
        live: bool,
        baseline: Option<Baseline>,
        exact: Option<E::Exact>,
        known: bool,
    ) -> ValidationSummary {
        let summary = skipped_summary(
            E::LANGUAGE,
            self.engine.mode(),
            self.engine.threshold(),
            self.engine.report_limit(),
        );
        if !live {
            return summary;
        }
        self.counters.count(GuardStatus::Skipped);
        let baseline = baseline.map(|b| Baseline { commit: seq, ..b });
        let exact = exact.map(|e| e.with_commit(seq));
        if let Some(baseline) = baseline {
            self.stage(Pending {
                seq,
                model: None,
                baseline,
                exact,
                extra: self.engine.skip_extra(),
                quality: if self.quality.get().is_some() && known {
                    Staged::Carry
                } else {
                    Staged::Nothing
                },
            });
        } else {
            self.discard_pending(seq);
        }
        summary
    }
}

impl<E: GuardEngine> CommitGuard for GenericCommitGuard<E> {
    fn check(&self, c: &Candidate<'_>) -> Result<ValidationSummary> {
        let seq = c.base.commit + 1;
        // A dry run validates like a write and records nothing: no counters, no history,
        // no state for the next commit.
        let live = c.opts.dry_run.is_none();
        let (model, base_baseline, mut base_exact) = self.state_at(c.base.commit);
        // a difference can only be recorded against a recorded state: without one the
        // write is validated in full, and its results start the record again
        let known = self.quality_knows(c.base.commit);
        if live && !known {
            base_exact = None;
        }
        let ctx = EvalContext {
            seq,
            live,
            mode: self.engine.mode(),
            baseline_policy: self.engine.baseline_policy(),
            timeout_seconds: self.engine.timeout_seconds(),
            report_limit: self.engine.report_limit(),
            last_full: &self.last_full,
            records: live && self.quality.get().is_some(),
        };
        match self
            .engine
            .evaluate(c, &ctx, &model, base_baseline.as_ref(), base_exact.clone())?
        {
            CheckAction::Skipped => Ok(self.skipped(seq, live, base_baseline, base_exact, known)),
            CheckAction::ShapesError(err) => {
                let summary = shapes_error_summary(
                    E::LANGUAGE,
                    self.engine.mode(),
                    self.engine.threshold(),
                    self.engine.report_limit(),
                    err,
                );
                if live {
                    self.counters.count(GuardStatus::Rejected);
                    self.history.record(c.kind, &summary);
                }
                Ok(summary)
            }
            CheckAction::Checked(checked) => {
                let checked = *checked;
                let summary = checked.summary;
                if !live {
                    return Ok(summary);
                }
                self.counters.count(summary.status);
                self.history.record(c.kind, &summary);
                if summary.status != GuardStatus::Rejected {
                    self.stage(Pending {
                        seq,
                        model: checked.model,
                        baseline: baseline_of(&summary, seq),
                        exact: checked.exact,
                        extra: checked.extra,
                        quality: checked
                            .quality
                            .map_or(Staged::Nothing, |d| Staged::Delta(d, Totals::of(&summary))),
                    });
                }
                Ok(summary)
            }
        }
    }

    fn committed(&self, seq: u64) {
        // State moves from in-flight commits to published state under the pending lock so
        // concurrent checks read a consistent handoff.
        let mut pending = self.pending.lock();
        let at = pending
            .iter()
            .position(|p| p.seq == seq)
            .map(|i| pending.remove(i));
        if E::SPECULATIVE {
            // A state kept for an earlier commit belongs to one that was never published.
            pending.retain(|p| p.seq > seq);
        } else {
            pending.clear();
        }
        match at {
            Some(p) => {
                let model_updated = if let Some(m) = p.model {
                    *self.model.write() = m;
                    true
                } else {
                    false
                };
                *self.baseline.lock() = Some(p.baseline.clone());
                *self.exact.lock() = p.exact.clone();
                self.engine
                    .on_committed(seq, p.extra, model_updated, self.persist.as_ref());
                // before the pending lock is released, so a concurrent check finds the
                // state in flight or in the record
                if let Some(q) = self.quality.get() {
                    q.committed(seq, p.quality);
                }
                drop(pending);
                if let (Some((root, hash)), Some(_)) = (&self.persist, &p.exact)
                    && let Err(e) = StatusFile::of(&p.baseline, hash).write(root)
                {
                    tracing::warn!(
                        target: "sparkles::guard::generic",
                        "cannot write {STATUS_FILE}: {e}"
                    );
                }
            }
            // A commit the guard did not judge: the state is unknown.
            None => {
                if let Some(b) = self.baseline.lock().as_mut() {
                    b.commit = seq;
                    b.conforms = None;
                }
                *self.exact.lock() = None;
                self.engine.on_committed_unknown(seq, self.persist.as_ref());
                if let Some(q) = self.quality.get() {
                    q.unjudged(seq);
                }
            }
        }
    }

    fn bypassed(&self, seq: u64) {
        self.discard_pending(seq);
        self.counters.count(GuardStatus::Bypassed);
        if let Some(b) = self.baseline.lock().as_mut() {
            b.conforms = None;
        }
        *self.exact.lock() = None;
        self.engine.on_bypassed(seq, self.persist.as_ref());
        if let Some(q) = self.quality.get() {
            q.bypassing(seq);
        }
    }

    fn speculative(&self) -> bool {
        E::SPECULATIVE
    }

    fn close(&self, head: &CommitInfo, snapshot: &Snapshot) {
        let model = self.model();
        self.engine
            .on_close(head, snapshot, self.persist.as_ref(), &model);
        if let Some(q) = self.quality.get() {
            q.sync();
        }
    }

    fn quality(&self, language: GuardLanguage) -> Option<Arc<QualityLog>> {
        self.quality
            .get()
            .filter(|_| language == E::LANGUAGE)
            .cloned()
    }

    fn rekey(&self, old: &Snapshot, new: &Snapshot) {
        self.engine.on_rekey(old, new);
    }

    fn describe(&self) -> String {
        describe_guard(E::LANGUAGE, self.engine.mode())
    }

    fn language(&self) -> GuardLanguage {
        E::LANGUAGE
    }
}

/// Compute the effective validation deadline from the configured timeout and per-write option.
pub fn deadline(timeout_seconds: f64, t0: Instant, o: &WriteOptions) -> Instant {
    let d = t0 + Duration::from_secs_f64(timeout_seconds);
    o.deadline.map_or(d, |x| d.min(x))
}

/// Clamp the effective report limit to `1..=10_000`.
pub fn report_limit(default_limit: usize, o: &WriteOptions) -> usize {
    o.report_limit.unwrap_or(default_limit).clamp(1, 10_000)
}

/// Decide the guard status from the mode, blocking count and optional grandfather introduced count.
pub fn decide_status(mode: GuardMode, blocking: u64, introduced: Option<u64>) -> GuardStatus {
    match (introduced.unwrap_or(blocking) > 0, mode) {
        (true, GuardMode::Reject) => GuardStatus::Rejected,
        (true, _) => GuardStatus::Warned,
        (false, _) => GuardStatus::Passed,
    }
}

/// Whether installing a guard with `mode` and `baseline` rejects an initial state with `summary`.
pub fn rejects_initial(
    mode: GuardMode,
    baseline: BaselinePolicy,
    summary: &ValidationSummary,
) -> bool {
    mode == GuardMode::Reject && baseline.is_strict() && summary.blocking > 0
}

/// Build the baseline snapshot from a validation summary at `commit`.
pub fn baseline_of(s: &ValidationSummary, commit: u64) -> Baseline {
    Baseline {
        commit,
        conforms: Some(s.blocking == 0),
        blocking: s.blocking,
        total: s.total,
        by_severity: s.by_severity,
        millis: s.millis,
    }
}

/// Standard human-readable description for a guard.
pub fn describe_guard(language: GuardLanguage, mode: GuardMode) -> String {
    format!(
        "write-time {} validation ({})",
        language.title(),
        match mode {
            GuardMode::Reject => "reject",
            GuardMode::Warn => "warn",
            GuardMode::Off => "off",
        }
    )
}

/// Empty summary for a skipped write.
pub fn skipped_summary(
    language: GuardLanguage,
    mode: GuardMode,
    threshold: Severity,
    limit: usize,
) -> ValidationSummary {
    let mut s = ValidationSummary::empty(GuardStatus::Skipped, mode, threshold);
    s.language = language;
    s.limit = limit;
    s
}

/// Rejection summary for a shapes/schema parsing or compilation error.
pub fn shapes_error_summary(
    language: GuardLanguage,
    mode: GuardMode,
    threshold: Severity,
    limit: usize,
    error: String,
) -> ValidationSummary {
    let mut s = ValidationSummary::empty(GuardStatus::Rejected, mode, threshold);
    s.language = language;
    s.limit = limit;
    s.shapes_error = Some(error);
    s
}

/// Multiset difference for grandfather mode: for each item of `after`, whether it blocks
/// (`after_blocks`) and is not cancelled by an equal-keyed item of `before` matching
/// `before_includes`.
pub fn new_blocking_multiset<T, K, FKey, FBefore, FAfter>(
    after: &[T],
    before: &[T],
    mut key: FKey,
    mut before_includes: FBefore,
    mut after_blocks: FAfter,
) -> Vec<bool>
where
    K: Eq + Hash,
    FKey: FnMut(&T) -> K,
    FBefore: FnMut(&T) -> bool,
    FAfter: FnMut(&T) -> bool,
{
    let mut left: FxHashMap<K, usize> = FxHashMap::default();
    for r in before {
        if before_includes(r) {
            *left.entry(key(r)).or_default() += 1;
        }
    }
    after
        .iter()
        .map(|r| {
            if !after_blocks(r) {
                return false;
            }
            match left.get_mut(&key(r)) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    false
                }
                _ => true,
            }
        })
        .collect()
}

/// Read `<root>/validation.json` bytes, returning `Ok(None)` when absent.
pub fn read_config_bytes(root: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let path = root.join(CONFIG_FILE);
    match std::fs::read(&path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Pair a checked configuration with the digest used by its saved status.
/// The language parser sees the exact bytes hashed, even if the file is replaced.
pub fn read_config_hashed<C, E: From<std::io::Error>>(
    root: &Path,
    parse: impl FnOnce(&Path, &[u8]) -> std::result::Result<C, E>,
) -> std::result::Result<Option<(C, String)>, E> {
    let Some(bytes) = read_config_bytes(root)? else {
        return Ok(None);
    };
    let config = parse(&root.join(CONFIG_FILE), &bytes)?;
    Ok(Some((config, super::config::sha256_hex(&bytes))))
}

/// Remove a store's guard and its persisted validation and status files.
pub fn remove_guard_config(store: &Store, root: Option<&Path>) -> Result<()> {
    let previous = store.guard();
    store.set_guard(None);
    store.set_guard_required(false);
    if let Some(r) = root {
        remove_files(r, &[])?;
    }
    super::quality::retire_unused(previous.as_deref(), &[]);
    super::quality::remove_unused(root, &[]);
    if let Some(r) = root {
        StatusFile::remove(r)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commit::CommitKind;
    use crate::guard::Changes;
    use crate::preview::DryRun;
    use crate::store::StoreOptions;
    use std::sync::atomic::AtomicUsize;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct MockExact {
        commit: u64,
        count: u64,
    }

    impl ExactState for MockExact {
        fn commit(&self) -> u64 {
            self.commit
        }

        fn with_commit(&self, seq: u64) -> Self {
            Self {
                commit: seq,
                ..*self
            }
        }
    }

    enum MockPlan {
        Pass(u64),
        Reject(u64),
        Skip,
        ShapesErr(&'static str),
        UpdateModel(u32),
    }

    struct MockEngine {
        mode: GuardMode,
        baseline: BaselinePolicy,
        plan: Mutex<MockPlan>,
        committed_calls: AtomicUsize,
        unknown_calls: AtomicUsize,
        bypass_calls: AtomicUsize,
    }

    impl MockEngine {
        fn new(mode: GuardMode, plan: MockPlan) -> Self {
            Self {
                mode,
                baseline: BaselinePolicy::Strict,
                plan: Mutex::new(plan),
                committed_calls: AtomicUsize::new(0),
                unknown_calls: AtomicUsize::new(0),
                bypass_calls: AtomicUsize::new(0),
            }
        }

        fn set_plan(&self, plan: MockPlan) {
            *self.plan.lock() = plan;
        }
    }

    impl GuardEngine for MockEngine {
        type Model = u32;
        type Exact = MockExact;
        type Extra = u32;

        const LANGUAGE: GuardLanguage = GuardLanguage::Shacl;
        const SPECULATIVE: bool = true;

        fn mode(&self) -> GuardMode {
            self.mode
        }

        fn baseline_policy(&self) -> BaselinePolicy {
            self.baseline
        }

        fn timeout_seconds(&self) -> f64 {
            5.0
        }

        fn report_limit(&self) -> usize {
            50
        }

        fn skip_extra(&self) -> Self::Extra {
            0
        }

        fn evaluate(
            &self,
            _candidate: &Candidate<'_>,
            ctx: &EvalContext<'_>,
            _model: &Self::Model,
            _base_baseline: Option<&Baseline>,
            _base_exact: Option<Self::Exact>,
        ) -> Result<CheckAction<Self::Model, Self::Exact, Self::Extra>> {
            match &*self.plan.lock() {
                MockPlan::Skip => Ok(CheckAction::Skipped),
                MockPlan::ShapesErr(msg) => Ok(CheckAction::ShapesError((*msg).to_string())),
                MockPlan::Pass(n) => {
                    ctx.record_full_millis(12);
                    let mut s = ValidationSummary::empty(
                        GuardStatus::Passed,
                        self.mode,
                        Severity::Violation,
                    );
                    s.millis = 12;
                    Ok(CheckAction::Checked(Box::new(GuardCheck {
                        summary: s,
                        exact: Some(MockExact {
                            commit: ctx.seq(),
                            count: *n,
                        }),
                        model: None,
                        extra: 1,
                        quality: None,
                    })))
                }
                MockPlan::Reject(n) => {
                    let mut s = ValidationSummary::empty(
                        GuardStatus::Rejected,
                        self.mode,
                        Severity::Violation,
                    );
                    s.conforms = false;
                    s.blocking = *n;
                    s.total = *n;
                    Ok(CheckAction::Checked(Box::new(GuardCheck {
                        summary: s,
                        exact: Some(MockExact {
                            commit: ctx.seq(),
                            count: *n,
                        }),
                        model: None,
                        extra: 2,
                        quality: None,
                    })))
                }
                MockPlan::UpdateModel(m) => {
                    let s = ValidationSummary::empty(
                        GuardStatus::Passed,
                        self.mode,
                        Severity::Violation,
                    );
                    Ok(CheckAction::Checked(Box::new(GuardCheck {
                        summary: s,
                        exact: Some(MockExact {
                            commit: ctx.seq(),
                            count: 0,
                        }),
                        model: Some(*m),
                        extra: *m,
                        quality: None,
                    })))
                }
            }
        }

        fn on_committed(
            &self,
            _seq: u64,
            _extra: Self::Extra,
            _model_updated: bool,
            _persist: Option<&(PathBuf, String)>,
        ) {
            self.committed_calls.fetch_add(1, Ordering::Relaxed);
        }

        fn on_committed_unknown(&self, _seq: u64, _persist: Option<&(PathBuf, String)>) {
            self.unknown_calls.fetch_add(1, Ordering::Relaxed);
        }

        fn on_bypassed(&self, _seq: u64, _persist: Option<&(PathBuf, String)>) {
            self.bypass_calls.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn candidate<'a>(snap: &'a Arc<Snapshot>, opts: &'a WriteOptions) -> Candidate<'a> {
        Candidate {
            base: snap,
            view: snap.clone(),
            kind: CommitKind::Update,
            changes: Changes::Log(&[]),
            opts,
        }
    }

    #[test]
    fn generic_guard_lifecycle_and_dry_run_isolation() {
        let store = Store::in_memory(StoreOptions::default());
        let snap = Arc::new(store.snapshot());
        let guard = GenericCommitGuard::new(
            MockEngine::new(GuardMode::Reject, MockPlan::Pass(0)),
            1,
            None,
        );

        // Dry run records nothing.
        let dry_opts = WriteOptions {
            dry_run: Some(DryRun::default()),
            ..Default::default()
        };
        let dry = guard.check(&candidate(&snap, &dry_opts)).unwrap();
        assert_eq!(dry.status, GuardStatus::Passed);
        assert_eq!(guard.counters().passed, 0);
        assert!(guard.pending().is_empty());
        assert_eq!(guard.last_full_millis(), None);

        // Live check stages pending and updates counters/history.
        let live_opts = WriteOptions::default();
        let res = guard.check(&candidate(&snap, &live_opts)).unwrap();
        assert_eq!(res.status, GuardStatus::Passed);
        assert_eq!(guard.counters().passed, 1);
        assert_eq!(guard.pending().len(), 1);
        assert_eq!(guard.last_full_millis(), Some(12));

        // Commit publishes baseline & exact and invokes on_committed.
        let seq = snap.commit + 1;
        guard.committed(seq);
        assert!(guard.pending().is_empty());
        assert_eq!(guard.baseline().unwrap().commit, seq);
        assert_eq!(guard.baseline().unwrap().conforms, Some(true));
        assert_eq!(
            guard.exact(),
            Some(MockExact {
                commit: seq,
                count: 0
            })
        );
        assert_eq!(guard.engine().committed_calls.load(Ordering::Relaxed), 1);

        // Model update stays staged until committed.
        guard.engine().set_plan(MockPlan::UpdateModel(9));
        let _ = guard.check(&candidate(&snap, &live_opts)).unwrap();
        assert_eq!(guard.model(), 1);
        guard.committed(seq);
        assert_eq!(guard.model(), 9);

        // Skipped commit carries baseline/exact forward without altering conforms.
        guard.engine().set_plan(MockPlan::Skip);
        let skipped = guard.check(&candidate(&snap, &live_opts)).unwrap();
        assert_eq!(skipped.status, GuardStatus::Skipped);
        assert_eq!(guard.counters().skipped, 1);
        guard.committed(seq);
        assert!(guard.pending().is_empty());

        // Rejection does not stage pending.
        guard.engine().set_plan(MockPlan::Reject(3));
        let rej = guard.check(&candidate(&snap, &live_opts)).unwrap();
        assert_eq!(rej.status, GuardStatus::Rejected);
        assert!(guard.pending().is_empty());
        assert_eq!(guard.counters().rejected, 1);

        // ShapesError rejects with shapes_error populated.
        guard.engine().set_plan(MockPlan::ShapesErr("bad turtle"));
        let err = guard.check(&candidate(&snap, &live_opts)).unwrap();
        assert_eq!(err.status, GuardStatus::Rejected);
        assert_eq!(err.shapes_error.as_deref(), Some("bad turtle"));
        assert_eq!(guard.counters().rejected, 2);

        // Bypass clears exact and marks baseline conforms = None.
        guard.bypassed(seq + 1);
        assert_eq!(guard.baseline().unwrap().conforms, None);
        assert!(guard.exact().is_none());
        assert_eq!(guard.counters().bypassed, 1);
        assert_eq!(guard.engine().bypass_calls.load(Ordering::Relaxed), 1);

        // Unjudged commit updates commit seq and keeps conforms = None.
        guard.committed(seq + 2);
        assert_eq!(guard.baseline().unwrap().commit, seq + 2);
        assert_eq!(guard.baseline().unwrap().conforms, None);
        assert_eq!(guard.engine().unknown_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn multiset_diff_tracks_multiplicity_and_blocking_filter() {
        // Items are (key, blocks).
        let before = vec![("a", true), ("a", true), ("b", false), ("c", true)];
        let after = vec![
            ("a", true),
            ("a", true),
            ("a", true),
            ("b", true),
            ("d", false),
        ];
        let diff = new_blocking_multiset(&after, &before, |x| x.0, |x| x.1, |x| x.1);
        // First two ("a", true) cancel with before; third ("a", true) is new;
        // ("b", true) did not block in before so it is new; ("d", false) does not block.
        assert_eq!(diff, vec![false, false, true, true, false]);
        // A decrease leaves both surviving copies grandfathered, but the
        // removed c is new when the edit is reversed.
        let reverse = new_blocking_multiset(&before, &after, |x| x.0, |x| x.1, |x| x.1);
        assert_eq!(reverse, vec![false, false, false, true]);
    }
}
