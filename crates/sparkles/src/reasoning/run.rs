//! Materializing inferences (feature `reasoning`): the run that `ds.reasoning().run`
//! makes, the record it leaves, and the diagnostics of a dataset.

use super::freshness::{Freshness, checked_snapshot_freshness};
use super::{ReasoningRecord, RunChanges, RunInfo};
use crate::Dataset;
use crate::dataset::{RecordedReasoning, reasoning_strings_bytes};
use crate::error::{ComponentError, Error, Result};
use crate::handles::from_anyhow;
use crate::sparql::QueryOptions;
use crate::store::Store;
use crate::task::Control;
use sparkles_reasoner::diagnostics::{DiagnoseOptions, DiagnosticsReport};
use sparkles_reasoner::inputs::Fetched;
use sparkles_reasoner::{Extras, ImportMode, Inputs, Profile, ProfileRequest, ReasonReport};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// A materialization (see [`Reasoning::run`](crate::handles::Reasoning::run)).
#[derive(Clone, Debug)]
pub struct ReasonRequest {
    pub storage: sparkles_reasoner::Storage,
    pub profile: Profile,
    /// Optional profile selector (`Auto` or explicit [`Profile`]). When `None`,
    /// [`profile`](Self::profile) is treated as an explicit profile request.
    pub profile_request: Option<ProfileRequest>,
    /// Optional promotion ceiling bounding upward promotion for `ProfileRequest::Auto`
    /// materializations (for example, keeping scheduled reruns at or below the previous
    /// resolved profile).
    pub promotion_ceiling: Option<Profile>,
    /// Whether [`promotion_ceiling`](Self::promotion_ceiling) is an explicitly configured
    /// ceiling to persist on the resulting [`ReasoningRecord`]. Scheduled reruns set this
    /// to `false` so their ephemeral default ceiling (the last resolved profile) is enforced
    /// for the run without permanently pinning `ReasoningRecord::promotion_ceiling`.
    pub persist_promotion_ceiling: bool,
    pub extras: Extras,
    /// the graphs the run reads; the default graph and its imports by default
    pub inputs: Inputs,
    /// update the previous materialization from the changes since it, when it can be
    pub incremental: bool,
    /// load again the imports that earlier runs fetched
    pub refresh_imports: bool,
    /// stop, and fail with a `superseded` error, as soon as a write waits for the
    /// writer lock that the run holds (for runs that a later run replaces anyway)
    pub yield_to_writers: bool,
    /// The rules that loading imports follows: the outbound policy, the file-load
    /// rules, the timeouts and the response ceiling of a SPARQL `LOAD`. Its `cancel` is
    /// the run's.
    pub load: QueryOptions,
    /// Threads for rule evaluation, at most those of the reasoning pool
    /// ([`set_reason_threads`](crate::reasoning::set_reason_threads)). `None` uses the
    /// whole pool.
    pub threads: Option<usize>,
    /// The estimated heap a run may use, in bytes, before it fails: its derived facts,
    /// local terms, candidates, caches, previous closure and write buffers (see
    /// [`sparkles_reasoner::ReasonOptions::max_memory`]). `None` sets no limit.
    pub max_memory: Option<usize>,
    /// The derived triples a run may produce before it fails with the code
    /// [`INFERRED_LIMIT`]. `None` takes [`sparkles_reasoner::DEFAULT_MAX_INFERRED`], 50
    /// million, and `Some(usize::MAX)` sets no limit.
    pub max_inferred: Option<usize>,
}

impl ReasonRequest {
    /// The effective [`ProfileRequest`] of this materialization request.
    pub fn effective_profile_request(&self) -> ProfileRequest {
        self.profile_request
            .clone()
            .unwrap_or_else(|| ProfileRequest::Explicit(self.profile.clone()))
    }
}

impl Default for ReasonRequest {
    /// RDFS over the default graph, incrementally when the record allows it.
    fn default() -> ReasonRequest {
        ReasonRequest {
            storage: Default::default(),
            profile: Profile::Rdfs,
            profile_request: None,
            promotion_ceiling: None,
            persist_promotion_ceiling: true,
            extras: Extras::default(),
            inputs: Inputs::default(),
            incremental: true,
            refresh_imports: false,
            yield_to_writers: false,
            load: QueryOptions::default(),
            threads: None,
            max_memory: None,
            max_inferred: None,
        }
    }
}

/// What a materialization did, and the record it left. The application owns these
/// values. The dataset keeps its own record and credit for its warnings and fetched names.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ReasonOutcome {
    pub report: ReasonReport,
    pub record: ReasoningRecord,
    /// Writer hold time of this materialization, excluding competing runs.
    pub writer_hold_ns: u64,
}

/// The error code of a run superseded by a later publication, a clear or a waiting write
/// ([`ReasonRequest::yield_to_writers`]).
pub const SUPERSEDED: &str = "superseded";

/// The error code of a run that passed its limit of inferred triples
/// ([`ReasonRequest::max_inferred`]).
pub const INFERRED_LIMIT: &str = "inferred-limit";

/// Materialize the inferences of `req` into `ds`, then record the run: the data first,
/// then the record, so a crash in between reads as stale.
pub(crate) fn run(ds: &Dataset, req: &ReasonRequest, ctl: &Control) -> Result<ReasonOutcome> {
    run_guarded(ds, req, ctl, || true)
}

/// The server repeats its opening, configuration and authority checks
/// before fetching imports and under the writer immediately before commit.
#[doc(hidden)]
pub fn run_guarded(
    ds: &Dataset,
    req: &ReasonRequest,
    ctl: &Control,
    current: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<ReasonOutcome> {
    run_guarded_with_support(ds, req, ctl, current, false)
}

/// Serve a protection that needs alternative witnesses in addition to the
/// compact first derivation. Other materializations pay no antichain cost.
#[doc(hidden)]
pub fn run_guarded_with_support(
    ds: &Dataset,
    req: &ReasonRequest,
    ctl: &Control,
    current: impl Fn() -> bool + Send + Sync + 'static,
    supported: bool,
) -> Result<ReasonOutcome> {
    ctl.check()?;
    let current = Arc::new(current);
    let conflict = || {
        Error::Component(Box::new(ComponentError::new(
            "reasoner",
            SUPERSEDED,
            "reasoning inputs or authority changed",
        )))
    };
    if !current() {
        return Err(conflict());
    }
    let state = ds.state();
    let store: &Store = &state.store;
    let cancel = ctl.cancel.flag();
    let collecting = state.pending_imports.lock().collecting.clone();
    let (fetched, fetch_memory, initial) =
        if req.inputs.imports == ImportMode::Fetch || req.refresh_imports {
            ctl.progress.report(0.02, "fetching imports");
            let mut qopts = req.load.clone();
            qopts.cancel = Some(cancel.clone());
            qopts.deadline = ctl.deadline.into_iter().chain(qopts.deadline).min();
            qopts.max_memory_bytes = req
                .max_memory
                .map(|bytes| bytes as u64)
                .into_iter()
                .chain(qopts.max_memory_bytes)
                .min();
            if qopts.pool.is_none() && qopts.grant.is_none() {
                qopts.pool = state.pool.clone();
            }
            let (initial, pending) = {
                let journal = state.pending_imports.lock();
                let pending = if req.refresh_imports {
                    journal.loaded.refresh_names(&mut qopts)?
                } else {
                    Default::default()
                };
                (state.recorded_reasoning(), pending)
            };
            let recorded = initial
                .value
                .as_ref()
                .filter(|_| req.refresh_imports)
                .map_or(&[][..], |r| r.fetched_imports.as_slice());
            let refresh = recorded.iter().map(String::as_str).chain(
                pending
                    .names()
                    .filter(|name| !recorded.iter().any(|iri| iri == name)),
            );
            // Import errors can become warnings. Use cancellation, which
            // stops traversal, and preserve the reason for the caller.
            let revoked = Arc::new(AtomicBool::new(false));
            let check_import = || {
                ctl.check()?;
                if !current() {
                    revoked.store(true, Ordering::Release);
                    return Err(Error::Cancelled);
                }
                Ok(())
            };
            // A refresh runs DROP and LOAD in one transaction. The update
            // checks cancellation after waiting for the writer and before
            // each operation, including the LOAD that opens the source.
            if req.refresh_imports {
                let current = current.clone();
                let revoked = revoked.clone();
                let authority = crate::task::Cancellation::from_check(move || {
                    if current() {
                        return false;
                    }
                    revoked.store(true, Ordering::Release);
                    true
                });
                qopts.cancellation = Some(match qopts.cancellation.take() {
                    Some(other) => other.combine(&authority),
                    None => authority,
                });
            }
            let (fetched, memory) = sparkles_reasoner::inputs::fetch_imports_classified(
                store,
                &req.inputs,
                refresh,
                &qopts,
                |iri, update, opts| ds.load_reasoning_import(iri, update, opts, &check_import),
            )
            .map_err(|e| {
                if revoked.load(Ordering::Acquire) {
                    conflict()
                } else {
                    from_anyhow(e.context("fetching imports"))
                }
            })?;
            (fetched, Some(memory), initial)
        } else {
            (Fetched::default(), None, state.recorded_reasoning())
        };
    let pinned = req.yield_to_writers.then(|| store.snapshot());
    ctl.progress.report(0.05, "loading triples");
    // the reasoner reports progress only once it holds the writer lock
    let locked = Arc::new(AtomicBool::new(false));
    let progress: sparkles_reasoner::ProgressFn = {
        let locked = locked.clone();
        let p = ctl.progress.clone();
        Arc::new(move |f, msg: &str| {
            locked.store(true, Ordering::Relaxed);
            p.report(f, msg);
        })
    };
    let max_memory = req.max_memory.map(|limit| {
        limit.saturating_sub(fetch_memory.as_ref().map_or(0, |memory| memory.bytes()))
    });
    let effective_req = req.effective_profile_request();
    let (threads, workers) = super::reason_workers(req.threads);
    let mut opts = sparkles_reasoner::ReasonOptions {
        storage: req.storage,
        witnesses: (supported && !matches!(effective_req.explicit(), Some(Profile::ShaclAf(_))))
            .then_some(sparkles_reasoner::DEFAULT_MAX_WITNESSES),
        progress: Some(progress),
        cancel: Some(cancel),
        inputs: req.inputs.clone(),
        threads,
        max_memory,
        memory_parent: state.pool.as_ref().map(|p| p.work_parent()),
        max_inferred: req
            .max_inferred
            .unwrap_or(sparkles_reasoner::DEFAULT_MAX_INFERRED),
        pool: workers,
        // the input graphs' axioms outside OWL 2 RL, in the state the run reads
        inspect: rl_inspector(ds, req, &effective_req, ctl, max_memory),
        promotion_ceiling: req.promotion_ceiling.clone(),
        ..Default::default()
    };
    // A yielding refresh can do the profile and ontology scans without
    // blocking edits. Consume their results only on that same snapshot.
    // The forced path resolves directly on its locked base.
    if let Some(base) = &pinned {
        if effective_req.is_auto() {
            use sparkles_reasoner::router::{RouteIntent, RouteOptions, route_request_with_memory};
            // a graph left out here could choose a profile that the run then keeps
            let inputs =
                sparkles_reasoner::inputs::try_resolve(base, &req.inputs, &|| Ok(ctl.check()?))
                    .map_err(from_anyhow)?;
            let decision = route_request_with_memory(
                base,
                &inputs,
                &inputs.try_ids(base).map_err(from_anyhow)?,
                &effective_req,
                RouteIntent::Materialize,
                &RouteOptions {
                    promotion_ceiling: req.promotion_ceiling.clone(),
                },
                max_memory,
                opts.memory_parent.clone(),
                &|| Ok(ctl.check()?),
            )
            .map_err(from_anyhow)?;
            let base = base.clone();
            opts.resolve_profile = Some(Arc::new(move |snap, _| {
                anyhow::ensure!(Arc::ptr_eq(snap, &base), "reasoning snapshot changed");
                Ok(decision.clone())
            }));
        }
        if let Some(inspect) = opts.inspect.take() {
            let warnings = inspect(base).map_err(from_anyhow)?;
            let base = base.clone();
            opts.inspect = Some(Arc::new(move |snap| {
                anyhow::ensure!(Arc::ptr_eq(snap, &base), "reasoning snapshot changed");
                Ok(warnings.clone())
            }));
        }
    }
    let replaced = || {
        pinned
            .as_ref()
            .is_some_and(|base| !Arc::ptr_eq(base, &store.snapshot()))
    };
    if !current() || replaced() {
        return Err(conflict());
    }
    let superseded = AtomicBool::new(false);
    let mut changed = false;
    let done = AtomicBool::new(false);
    let mut prepared = None;
    let result = std::thread::scope(|s| {
        struct SignalDone<'a>(&'a AtomicBool);
        impl Drop for SignalDone<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let _signal = SignalDone(&done);
        if req.yield_to_writers {
            // a newer write waiting for the lock supersedes this run
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    // before that, the waiting writer may be this run itself
                    if locked.load(Ordering::Relaxed) && store.writers_waiting() > 0 {
                        superseded.store(true, Ordering::Relaxed);
                        ctl.cancel.cancel();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            });
        }
        let since = if req.incremental {
            incremental_since(state.read_reasoning().as_ref(), store)
        } else {
            None
        };
        let inc = sparkles_reasoner::Incremental {
            since,
            cache: Some(&state.closure),
        };
        sparkles_reasoner::materialize_request_prepared_with_memory(
            store,
            &effective_req,
            &req.extras,
            inc,
            &opts,
            |resolved, warnings, work| {
                // A yielding run may have waited behind a write after its
                // imports and incremental base were selected. A forced run
                // derives directly from the writer's own current base.
                if !current() || replaced() {
                    changed = true;
                    anyhow::bail!("reasoning inputs or authority changed");
                }
                let mut journal = state.pending_imports.lock();
                let current = state.recorded_reasoning();
                let recorded = [&initial, &current].map(|owner| {
                    owner
                        .value
                        .as_ref()
                        .map_or(&[][..], |r| r.fetched_imports.as_slice())
                });
                let strings = prepare_record_strings(
                    state,
                    resolved,
                    recorded,
                    &journal.loaded,
                    &fetched,
                    warnings,
                    work,
                )?;
                drop(collecting);
                prepared = Some((
                    journal.prepare_run(),
                    strings,
                    store.reasoning_writer_sample(),
                ));
                Ok(())
            },
        )
    });
    let report = match result {
        Ok(r) => r,
        Err(_) if changed || replaced() => return Err(conflict()),
        Err(_) if superseded.load(Ordering::Relaxed) => {
            return Err(Error::Component(Box::new(ComponentError::new(
                "reasoner",
                SUPERSEDED,
                "superseded by a write",
            ))));
        }
        Err(_) if ctl.cancel.is_cancelled() => return Err(Error::Cancelled),
        Err(e) => return Err(run_error(e)),
    };
    drop(initial);
    drop(fetched);
    drop(fetch_memory);
    let (
        run,
        PreparedRecordStrings {
            warnings,
            fetched_imports,
            memory,
            claims,
            _claim_memory,
        },
        sample,
    ) = prepared.expect("materialization prepared its record before committing");
    let persisted_ceiling = if req.persist_promotion_ceiling {
        req.promotion_ceiling.clone()
    } else if effective_req.is_auto() {
        state
            .read_reasoning()
            .as_ref()
            .and_then(|r| r.parsed_promotion_ceiling().ok().flatten())
    } else {
        None
    };
    let mut record = recorded_request_with_warnings(
        &effective_req,
        persisted_ceiling.as_ref(),
        &req.extras,
        &report,
        store,
        warnings,
    );
    record.set_modes(req.storage);
    record_input_metadata(&mut record, &req.inputs, &report);
    record.fetched_imports = fetched_imports;
    // a run keeps the dataset's automatic re-run setting
    record.auto = state.read_reasoning().as_ref().and_then(|r| r.auto.clone());
    let outcome = record.clone();
    state.set_reasoning_admitted(record, memory, claims, run)?;
    ctl.progress.report(1.0, "materialized");
    Ok(ReasonOutcome {
        report,
        record: outcome,
        writer_hold_ns: sample.load(Ordering::Acquire),
    })
}

/// The error of a failed run, with the code [`INFERRED_LIMIT`] when it derived too much.
fn run_error(e: anyhow::Error) -> Error {
    match e.downcast_ref::<sparkles_reasoner::InferredLimitExceeded>() {
        Some(l) => Error::Component(Box::new(
            ComponentError::new("reasoner", INFERRED_LIMIT, l.to_string()).with_source(l.clone()),
        )),
        None => from_anyhow(e),
    }
}

/// Preview the inferred graph change of `req` without publishing data, a record or a
/// closure (see [`Reasoning::preview`](crate::handles::Reasoning::preview)).
pub fn preview(
    ds: &Dataset,
    req: &ReasonRequest,
    dry: crate::preview::DryRun,
    ctl: &Control,
) -> Result<crate::preview::Preview> {
    ctl.check()?;
    if req.inputs.imports == ImportMode::Fetch || req.refresh_imports {
        return Err(Error::invalid(
            "a dry run cannot fetch or refresh imports, which are writes of their own",
        ));
    }
    if req.storage == sparkles_reasoner::Storage::Layer {
        return Err(Error::invalid("a dry run requires graph storage"));
    }
    let state = ds.state();
    let store: &Store = &state.store;
    let (threads, workers) = super::reason_workers(req.threads);
    let progress = ctl.progress.clone();
    // The reasoner stops only for a flag, so a deadline sets one, in every wait and phase
    // of the run and without cancelling the caller's.
    let relay = ctl
        .deadline
        .map(|_| super::analysis::AnalysisControl::for_run(ctl));
    let cancel = relay
        .as_ref()
        .map_or_else(|| ctl.cancel.flag(), |relay| relay.cancel.clone());
    let opts = sparkles_reasoner::ReasonOptions {
        dry_run: true,
        preview: dry.clone(),
        storage: req.storage,
        progress: Some(Arc::new(move |f, msg: &str| progress.report(f, msg))),
        cancel: Some(cancel),
        inputs: req.inputs.clone(),
        threads,
        max_memory: req.max_memory,
        memory_parent: state.pool.as_ref().map(|p| p.work_parent()),
        max_inferred: req
            .max_inferred
            .unwrap_or(sparkles_reasoner::DEFAULT_MAX_INFERRED),
        pool: workers,
        promotion_ceiling: req.promotion_ceiling.clone(),
        ..Default::default()
    };
    let since = if req.incremental {
        incremental_since(state.read_reasoning().as_ref(), store)
    } else {
        None
    };
    // The kept closure belongs to the published state. A preview reads the saved one
    // instead, so that its candidate closure never replaces it.
    let result = sparkles_reasoner::materialize_request_incremental(
        store,
        &req.effective_profile_request(),
        &req.extras,
        sparkles_reasoner::Incremental { since, cache: None },
        &opts,
    );
    match result {
        // An incremental run without a change can finish without opening a write.
        Ok(_) => store
            .try_write_with(
                crate::commit::CommitKind::Reason,
                crate::guard::WriteOptions {
                    cancel: Some(ctl.cancel.flag()),
                    deadline: ctl.deadline,
                    ..Default::default()
                },
            )?
            .preview(dry),
        Err(e) => {
            ctl.check()?;
            // the limit is the request's, so passing it is no malformed request
            match e.downcast_ref::<sparkles_reasoner::MemoryLimitExceeded>() {
                Some(limit) => Err(super::analysis::budget(limit.to_string())),
                None => crate::preview::catch::<()>(Err(run_error(e))),
            }
        }
    }
}

struct PreparedRecordStrings {
    warnings: Vec<String>,
    fetched_imports: Vec<String>,
    memory: Option<sparkles_budget::MemoryLease>,
    claims: Vec<super::imports::NameClaim>,
    _claim_memory: Option<sparkles_budget::MemoryLease>,
}

fn prepare_record_strings(
    state: &crate::dataset::DatasetState,
    resolved: &sparkles_reasoner::inputs::Resolved,
    recorded: [&[String]; 2],
    pending: &super::imports::PendingImports,
    fetched: &Fetched,
    warnings: &[String],
    work: &mut sparkles_reasoner::PreparationMemory<'_>,
) -> Result<PreparedRecordStrings> {
    // The resolver supplies the names actually read. Only a previous record,
    // committed journal entry or successful fetch establishes LOAD provenance.
    let names = resolved
        .imports
        .iter()
        .filter(|i| {
            i.graph.is_some()
                && (recorded.iter().any(|names| names.contains(&i.iri))
                    || fetched.fetched.contains(&i.iri)
                    || pending.contains(&i.iri))
        })
        .map(|i| &i.iri);
    let warning_count = fetched.warnings.len() + warnings.len();
    let warnings = fetched.warnings.iter().chain(warnings);
    let count = names.clone().count();
    let bytes = reasoning_strings_bytes(warning_count, warnings.clone().map(String::len))
        + reasoning_strings_bytes(count, names.clone().map(String::len));
    let mut claims = Vec::new();
    let mut claim_memory = None;
    let pool = state.pool.as_ref();
    let mut memory = match RecordedReasoning::reserve(pool, bytes) {
        Ok(memory) => memory,
        Err(error) => {
            let Some(pool) = pool.filter(|p| p.domain_stats().retained_capacity != 0) else {
                return Err(error);
            };
            if count == 0 {
                return Err(error);
            }
            claim_memory = work
                .reserve(count * size_of::<super::imports::NameClaim>())
                .map_err(super::parent_error)?;
            claims = Vec::with_capacity(count);
            let mut reused = 0;
            for name in names.clone() {
                if let Some(claim) = pending.claim(name, work)? {
                    reused += claim.bytes();
                    claims.push(claim);
                }
            }
            if claims.is_empty() {
                return Err(error);
            }
            state.store.failpoint("reasoning-import-copies-claimed");
            RecordedReasoning::reserve(
                Some(pool),
                bytes - reused + (claims.len() * size_of::<sparkles_budget::MemoryLease>()) as u64,
            )?
        }
    };
    let mut saved_warnings = Vec::with_capacity(warning_count);
    saved_warnings.extend(warnings.cloned());
    let mut fetched_imports = Vec::with_capacity(count);
    fetched_imports.extend(names.cloned());
    fetched_imports.sort_unstable();
    fetched_imports.dedup();
    if let Some(lease) = &mut memory {
        let actual = reasoning_strings_bytes(
            saved_warnings.capacity(),
            saved_warnings.iter().map(String::capacity),
        ) + reasoning_strings_bytes(
            fetched_imports.capacity(),
            fetched_imports.iter().map(String::capacity),
        );
        lease
            .shrink(bytes - actual)
            .expect("unused duplicate name credit");
    }
    Ok(PreparedRecordStrings {
        warnings: saved_warnings,
        fetched_imports,
        memory,
        claims,
        _claim_memory: claim_memory,
    })
}

/// The warnings of spec F21 §7 for an `owl-rl` run: the axioms of its inputs outside
/// OWL 2 RL and those whose rules the rule subset lacks. Other profiles have none, and
/// so does a library built without the `ontology` feature.
fn rl_inspector(
    ds: &Dataset,
    req: &ReasonRequest,
    effective_req: &ProfileRequest,
    ctl: &Control,
    max_memory: Option<usize>,
) -> Option<sparkles_reasoner::InspectFn> {
    #[cfg(feature = "ontology")]
    if matches!(effective_req, ProfileRequest::Explicit(Profile::OwlRl)) {
        let opts = QueryOptions {
            cancel: Some(ctl.cancel.flag()),
            deadline: ctl.deadline,
            max_memory_bytes: max_memory.map(|bytes| bytes as u64),
            pool: ds.pool().cloned(),
            ..Default::default()
        };
        return Some(crate::handles::ontology::rl_inspector(
            ds.store(),
            &req.inputs,
            opts,
        ));
    }
    let _ = (ds, req, effective_req, ctl, max_memory);
    None
}

/// The record of a materialization.
pub fn recorded(
    profile: &Profile,
    extras: &Extras,
    report: &ReasonReport,
    store: &Store,
) -> ReasoningRecord {
    let request = ProfileRequest::Explicit(profile.clone());
    recorded_request_with_warnings(
        &request,
        None,
        extras,
        report,
        store,
        report.warnings.clone(),
    )
}

/// The record of a materialization started from a [`ProfileRequest`] (`Auto` or explicit).
pub fn recorded_request(
    request: &ProfileRequest,
    promotion_ceiling: Option<&Profile>,
    extras: &Extras,
    report: &ReasonReport,
    store: &Store,
) -> ReasoningRecord {
    recorded_request_with_warnings(
        request,
        promotion_ceiling,
        extras,
        report,
        store,
        report.warnings.clone(),
    )
}

fn recorded_request_with_warnings(
    request: &ProfileRequest,
    promotion_ceiling: Option<&Profile>,
    extras: &Extras,
    report: &ReasonReport,
    store: &Store,
    warnings: Vec<String>,
) -> ReasoningRecord {
    let receipt = report.receipt.as_ref();
    let legacy_profile = match request {
        // the options of `shacl-af` travel in its text form, which a re-run reads back
        ProfileRequest::Explicit(Profile::ShaclAf(c)) => c.text(),
        _ if !report.profile.is_empty() => report.profile.clone(),
        ProfileRequest::Explicit(p) => p.name().to_string(),
        ProfileRequest::Auto => report
            .resolved_profile
            .clone()
            .unwrap_or_else(|| report.profile.clone()),
    };
    let resolved_profile = match request {
        ProfileRequest::Explicit(Profile::ShaclAf(_)) => legacy_profile.clone(),
        _ => report
            .resolved_profile
            .clone()
            .unwrap_or_else(|| legacy_profile.clone()),
    };
    let requested_profile = report
        .requested_profile
        .clone()
        .unwrap_or_else(|| request.persisted_name());
    ReasoningRecord {
        reasoning_format: 3,
        profile: legacy_profile,
        requested_profile: Some(requested_profile),
        resolved_profile: Some(resolved_profile),
        router_version: report.router_version,
        route_reasons: report.route_reasons.clone(),
        source_commit: report.source_commit,
        program_digest: report.program_digest.clone(),
        outside_rl_axioms: report.outside_rl_axioms,
        promotion_ceiling: promotion_ceiling.map(|p| p.name().to_string()),
        inferred: report.inferred,
        at: crate::builder::now_rfc3339(),
        // the run's own commit, or the head it read when it changed nothing
        commit: receipt.map(|r| r.commit.seq),
        position_source: receipt.map(|_| "commit".to_string()),
        // Receipts identify the dataset family. The recorded position belongs to
        // this branch's independent commit sequence, which freshness validates.
        dataset_id: Some(store.dataset_id().to_string()),
        rules: match request {
            ProfileRequest::Explicit(Profile::Rules(t)) => Some(t.clone()),
            _ => None,
        },
        vocabularies: extras.names(),
        geo_default_geometry: extras.geo_default_geometry,
        warnings,
        millis: Some(report.millis),
        inherited_stale: false,
        auto: None,
        run: Some(run_info(report)),
        ..Default::default()
    }
}

/// Record a run's input graphs: the configuration (unless it is the default), the graphs
/// read and watched and the imports (unless the run read the default graph alone), and
/// the imports fetched by it or by earlier runs that it still imports.
pub fn record_inputs(
    record: &mut ReasoningRecord,
    inputs: &Inputs,
    report: &ReasonReport,
    fetched: Vec<String>,
) {
    record_input_metadata(record, inputs, report);
    let Some(r) = &report.inputs else {
        return;
    };
    let mut f: Vec<String> = fetched
        .into_iter()
        .filter(|iri| r.imports.iter().any(|i| &i.iri == iri && i.graph.is_some()))
        .collect();
    f.sort();
    f.dedup();
    record.fetched_imports = f;
}

fn record_input_metadata(record: &mut ReasoningRecord, inputs: &Inputs, report: &ReasonReport) {
    if *inputs != Inputs::default() {
        record.inputs = serde_json::to_value(inputs).ok();
    }
    let Some(r) = &report.inputs else {
        return;
    };
    let names = |g: Vec<sparkles_reasoner::GraphRef>| -> Vec<String> {
        g.iter().map(|g| g.as_str().to_string()).collect()
    };
    if !r.default_only() || !r.imports.is_empty() || !r.also_read.is_empty() {
        record.input_graphs = Some(names(r.graphs.clone()));
        record.watched_graphs = Some(names(r.watched()));
        record.imports = r
            .imports
            .iter()
            .filter_map(|i| serde_json::to_value(i).ok())
            .collect();
    }
}

/// How a run materialized, for its record.
pub fn run_info(report: &ReasonReport) -> RunInfo {
    RunInfo {
        method: report.method.as_str().to_string(),
        fallback: report.fallback.clone(),
        inferred_added: report.inferred_added,
        inferred_removed: report.inferred_removed,
        changes: report.changes.as_ref().map(|c| RunChanges {
            explicit_added: c.base_added,
            explicit_removed: c.base_removed,
            checked: c.checked,
            removed: c.removed,
            derived: c.derived,
            source: c.source.clone(),
        }),
        peak_bytes: report.peak_bytes,
        base_scans: report.base_scans,
        threads: report.threads as u64,
        max_rounds: report.max_rounds.map(|n| n as u64),
        rule_groups: report
            .rule_groups
            .iter()
            .map(|g| super::RuleGroupInfo {
                shape_order: g.shape_order,
                order: g.order,
                rules: g.rules as u64,
                rounds: g.rounds as u64,
            })
            .collect(),
        requested_profile: report.requested_profile.clone(),
        resolved_profile: report.resolved_profile.clone(),
        router_version: report.router_version,
        route_reasons: report.route_reasons.clone(),
        source_commit: report.source_commit,
        program_digest: report.program_digest.clone(),
        previous_profile: report.previous_profile.clone(),
    }
}

/// The commit of the recorded materialization that a run can update incrementally: the
/// record's own commit, when the record belongs to this dataset.
pub fn incremental_since(record: Option<&ReasoningRecord>, store: &Store) -> Option<u64> {
    let record = record?;
    if record.inherited_stale
        || record.position_source.as_deref() != Some("commit")
        || record.dataset_id.as_deref() != Some(store.dataset_id().to_string().as_str())
    {
        return None;
    }
    record.commit
}

/// One line on how a run went: `incremental: 3 explicit triples added, 1 removed; …`.
pub fn run_text(report: &ReasonReport) -> String {
    let graph = format!(
        "inferred graph +{} -{}",
        report.inferred_added, report.inferred_removed
    );
    match (&report.changes, &report.fallback) {
        (Some(c), _) => format!(
            "incremental: {} explicit triples added, {} removed; {} derived triples removed, {} added; {graph}",
            c.base_added, c.base_removed, c.removed, c.derived
        ),
        (None, Some(why)) => format!(
            "full, {} iterations, because {why}; {graph}",
            report.iterations
        ),
        (None, None) => format!("full, {} iterations; {graph}", report.iterations),
    }
}

impl ReasoningRecord {
    /// The profile the record re-runs, with its custom rules.
    pub fn profile(&self) -> Result<Profile> {
        if self.profile == "rules" {
            return match &self.rules {
                Some(t) => Ok(Profile::Rules(t.clone())),
                None => Err(Error::invalid(
                    "the recorded custom rules are not available to re-run",
                )),
            };
        }
        self.profile
            .parse()
            .map_err(|e: sparkles_reasoner::UnknownProfile| Error::invalid(e.to_string()))
    }

    /// The extras the record re-runs.
    pub fn extras(&self) -> Result<Extras> {
        Extras::parse(&self.vocabularies, self.geo_default_geometry)
            .map_err(|e| Error::invalid(e.to_string()))
    }

    /// The input graphs the record re-runs.
    pub fn run_inputs(&self) -> Result<Inputs> {
        match &self.inputs {
            None => Ok(Inputs::default()),
            Some(j) => serde_json::from_value(j.clone()).map_err(|e| Error::invalid(e.to_string())),
        }
    }

    /// The profile selector the record re-runs (`Auto` if originally requested as `"auto"`,
    /// or explicit [`Profile`] for legacy and explicit records).
    pub fn profile_request(&self) -> Result<ProfileRequest> {
        if self
            .requested_profile
            .as_deref()
            .is_some_and(|p| p.trim().eq_ignore_ascii_case("auto"))
        {
            return Ok(ProfileRequest::Auto);
        }
        self.profile().map(ProfileRequest::Explicit)
    }

    /// The promotion ceiling persisted on the record, if any.
    pub fn parsed_promotion_ceiling(&self) -> Result<Option<Profile>> {
        match self.promotion_ceiling.as_deref() {
            None => Ok(None),
            Some(s) => sparkles_reasoner::parse_promotion_ceiling(s).map_err(Error::invalid),
        }
    }

    pub fn set_modes(&mut self, storage: sparkles_reasoner::Storage) {
        self.storage = (storage == sparkles_reasoner::Storage::Layer).then(|| "layer".into());
        self.equality = None;
        self.reasoning_format = if self.storage.is_some() { 4 } else { 3 };
    }

    pub fn storage_mode(&self) -> Result<sparkles_reasoner::Storage> {
        match self.storage.as_deref() {
            None | Some("graph") => Ok(sparkles_reasoner::Storage::Graph),
            Some("layer") => Ok(sparkles_reasoner::Storage::Layer),
            Some(_) => Err(Error::invalid("unknown inference storage")),
        }
    }

    /// The request that runs the record's profile selector, extras and inputs again.
    /// An `auto` record restores `ProfileRequest::Auto` so the next run re-routes.
    pub fn rerun(&self) -> Result<ReasonRequest> {
        let profile_request = self.profile_request()?;
        let profile = self.profile()?;
        Ok(ReasonRequest {
            storage: self.storage_mode()?,
            profile,
            profile_request: Some(profile_request),
            promotion_ceiling: self.parsed_promotion_ceiling()?,
            extras: self.extras()?,
            inputs: self.run_inputs()?,
            ..ReasonRequest::default()
        })
    }
}

/// Inconsistency checks of a dataset's current state.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Diagnostics {
    pub report: DiagnosticsReport,
    /// the commit the checks read
    pub commit: u64,
    /// the recorded profile and the inferences' freshness at that commit, when the
    /// checks read the inferences
    pub inferences: Option<(String, Freshness)>,
}

/// The diagnostics of `store`'s current state, with the freshness of the inferences
/// that `record` describes when `opts.inferences` reads them.
pub fn diagnose(
    store: &Store,
    record: Option<&ReasoningRecord>,
    opts: &DiagnoseOptions,
) -> Result<Diagnostics> {
    diagnose_with(store, record, None, opts)
}

/// The profiles whose rules are sound for OWL 2: the literal typings of their generalized
/// facts join the diagnostics.
const SOUND_PROFILES: &[&str] = &["rdfs", "rdfs-simple", "owl-rl"];

/// [`diagnose`], with the closure `cache` keeps. When `opts.inferences` reads the
/// inferences of a built-in profile, `literal-not-in-datatype` also reads the literal
/// typings of the generalized facts of the materialization `record` describes, from that
/// closure or else from those a persistent dataset saved. They are read only when that
/// check runs, and the time they take counts toward `opts.timeout`.
pub fn diagnose_with(
    store: &Store,
    record: Option<&ReasoningRecord>,
    cache: Option<&sparkles_reasoner::Cache>,
    opts: &DiagnoseOptions,
) -> Result<Diagnostics> {
    let controls = sparkles_reasoner::diagnostics::DiagnosticControls {
        memory_parent: opts.grant.as_ref().map(|g| g.memory_parent()),
        ..Default::default()
    };
    diagnose_snapshot_with(store, record, cache, opts, store.snapshot(), &controls)
}

/// Diagnose an already retained view under a parent request's controls.
pub(crate) fn diagnose_snapshot_with(
    store: &Store,
    record: Option<&ReasoningRecord>,
    cache: Option<&sparkles_reasoner::Cache>,
    opts: &DiagnoseOptions,
    snap: Arc<crate::store::Snapshot>,
    controls: &sparkles_reasoner::diagnostics::DiagnosticControls,
) -> Result<Diagnostics> {
    let start = std::time::Instant::now();
    let timeout = opts.timeout;
    let commit = snap.commit;
    let checked = opts.checks.is_empty()
        || opts
            .checks
            .iter()
            .any(|c| c == sparkles_reasoner::diagnostics::LITERAL_NOT_IN_DATATYPE);
    let typings = match record {
        Some(r) if checked && opts.inferences && SOUND_PROFILES.contains(&r.profile.as_str()) => {
            let mut typing_controls = controls.clone();
            if typing_controls.memory_parent.is_none() {
                typing_controls.memory_parent = opts.grant.as_ref().map(|g| g.memory_parent());
            }
            match r.commit {
                Some(c) => match sparkles_reasoner::literal_typings_controlled_guarded(
                    store,
                    c,
                    cache,
                    &typing_controls,
                ) {
                    Ok(t) => t,
                    Err(e) => {
                        if let Some(core) = e.downcast_ref::<Error>()
                            && matches!(
                                core,
                                Error::Cancelled
                                    | Error::BudgetExceeded(crate::Budget {
                                        kind: crate::BudgetKind::ServerMemory,
                                        ..
                                    })
                            )
                        {
                            return Err(from_anyhow(e));
                        }
                        tracing::warn!("reading the literal typings of the inferences: {e:#}");
                        None
                    }
                },
                None => None,
            }
        }
        _ => None,
    };
    // the checks have what is left of the timeout
    let left;
    let opts = match opts.timeout {
        Some(t) => {
            left = DiagnoseOptions {
                timeout: Some(t.saturating_sub(start.elapsed())),
                ..opts.clone()
            };
            &left
        }
        _ => opts,
    };
    let report = sparkles_reasoner::diagnostics::diagnose_controlled(
        snap.clone(),
        opts,
        typings.as_deref(),
        controls,
    )
    .map_err(|error| {
        // a report that passes its own memory limit is a reasoning budget refusal,
        // not a malformed request
        match error.downcast_ref::<sparkles_reasoner::MemoryLimitExceeded>() {
            Some(limit) => super::analysis::budget(limit.to_string()),
            None => from_anyhow(error),
        }
    })?;
    let inferences = if let Some(r) = record.filter(|_| opts.inferences) {
        let check_parent = || {
            if controls
                .cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Relaxed))
            {
                return Err(Error::Cancelled);
            }
            if controls
                .deadline
                .is_some_and(|deadline| std::time::Instant::now() >= deadline)
            {
                return Err(Error::Timeout);
            }
            Ok(())
        };
        let check = || {
            check_parent()?;
            if timeout.is_some_and(|duration| start.elapsed() >= duration) {
                return Err(Error::Timeout);
            }
            Ok(())
        };
        let freshness = match checked_snapshot_freshness(r, store, &snap, &check) {
            // The report owns its check outcomes and their precedence. Its own
            // timeout only stops further work on optional freshness metadata.
            Err(Error::Timeout) => {
                check_parent()?;
                Freshness {
                    stale: None,
                    commits_since: None,
                    reason: Some(
                        "the diagnostics timeout expired before freshness was established".into(),
                    ),
                }
            }
            result => result?,
        };
        Some((r.profile.clone(), freshness))
    } else {
        None
    };
    Ok(Diagnostics {
        report,
        commit,
        inferences,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revocation_while_an_import_is_in_flight_aborts_its_own_commit() {
        use std::sync::{Barrier, atomic::AtomicUsize};
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("import.ttl");
        std::fs::write(&source, "<urn:new> <urn:p> <urn:o> .").unwrap();
        // Before fetching, under the writer before the intent, and
        // immediately after the intent has been persisted.
        for revoke_at in [2, 3, 4] {
            let ds = Dataset::memory();
            ds.update("INSERT DATA { <urn:o> <http://www.w3.org/2002/07/owl#imports> <urn:doc> }")
                .unwrap();
            let mut req = ReasonRequest::default();
            req.inputs.imports = ImportMode::Fetch;
            req.inputs
                .location_mapping
                .names
                .insert("urn:doc".into(), format!("file://{}", source.display()));
            let previous = ds.snapshot();
            let checks = AtomicUsize::new(0);
            let allowed = Arc::new(AtomicBool::new(true));
            let gate = Arc::new(Barrier::new(2));
            std::thread::scope(|scope| {
                let run = scope.spawn(|| {
                    let allowed = allowed.clone();
                    let gate = gate.clone();
                    run_guarded(&ds, &req, &Control::none(), move || {
                        if checks.fetch_add(1, Ordering::Relaxed) + 1 == revoke_at {
                            gate.wait();
                            gate.wait();
                        }
                        allowed.load(Ordering::Acquire)
                    })
                });
                gate.wait();
                allowed.store(false, Ordering::Release);
                gate.wait();
                assert!(
                    matches!(run.join().unwrap(), Err(Error::Component(c)) if c.code == SUPERSEDED)
                );
            });
            assert_eq!(ds.snapshot().commit, previous.commit);
            assert_eq!(ds.snapshot().len(), previous.len());
            assert!(ds.reasoning().record().is_none());
            let outcome = ds.reasoning().run(&req).unwrap();
            assert_eq!(outcome.record.fetched_imports, ["urn:doc"]);
            assert!(outcome.writer_hold_ns > 0);
        }
    }

    #[test]
    fn a_cancelled_preview_leaves_the_queue_of_a_held_writer() {
        stop_previews_behind_a_held_writer(None);
    }

    #[test]
    fn a_preview_past_its_deadline_leaves_the_queue_of_a_held_writer() {
        stop_previews_behind_a_held_writer(Some(Duration::from_millis(500)));
    }

    /// Stop previews that wait for the writer, by their deadline alone or by cancelling.
    fn stop_previews_behind_a_held_writer(timeout: Option<Duration>) {
        let ds = Dataset::memory();
        ds.update(
            "INSERT DATA { <urn:C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> . \
             <urn:x> a <urn:C> }",
        )
        .unwrap();
        let req = ReasonRequest::default();
        // before a first run, for an update of its closure, and for one without a change
        for step in 0..3 {
            if step > 0 {
                ds.reasoning().run(&req).unwrap();
            }
            if step == 1 {
                ds.update("INSERT DATA { <urn:y> a <urn:C> }").unwrap();
            }
            let head = ds.snapshot().commit;
            let mut writer = Some(ds.store().write());
            // The update of a closure first compares commits, and reading the head for that
            // waits for the writer without counting as a waiting write.
            let reading = Arc::new(AtomicBool::new(false));
            let hook = reading.clone();
            ds.store().set_failpoint(
                "head-commit-waiting",
                Some(Arc::new(move |_| hook.store(true, Ordering::Release))),
            );
            std::thread::scope(|scope| {
                let ctl = Control {
                    deadline: timeout.map(|limit| std::time::Instant::now() + limit),
                    ..Control::none()
                };
                let preview = {
                    let ctl = ctl.clone();
                    let (ds, req) = (&ds, &req);
                    scope.spawn(move || ds.reasoning().preview(req, Default::default(), &ctl))
                };
                let end = std::time::Instant::now() + Duration::from_secs(20);
                while ds.store().writers_waiting() == 0
                    && !reading.load(Ordering::Acquire)
                    && !preview.is_finished()
                {
                    if std::time::Instant::now() >= end {
                        // the scope joins the preview, which ends once the lock is free
                        drop(writer.take());
                        panic!("{step}: the preview never waited");
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                if timeout.is_none() {
                    ctl.cancel.cancel();
                }
                while !preview.is_finished() {
                    if std::time::Instant::now() >= end {
                        // the scope joins the preview, which ends once the lock is free
                        drop(writer.take());
                        panic!("the stopped preview still waits for the writer");
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                let result = preview.join().unwrap();
                let stopped = match timeout {
                    None => matches!(result, Err(Error::Cancelled)),
                    Some(_) => matches!(result, Err(Error::Timeout)),
                };
                assert!(stopped, "{step}: {result:?}");
                // the caller's own flag is left alone
                assert_eq!(ctl.cancel.is_cancelled(), timeout.is_none());
            });
            drop(writer);
            assert_eq!(ds.snapshot().commit, head);
        }
    }

    #[test]
    fn a_refresh_revoked_while_waiting_for_the_writer_never_opens_its_source() {
        use std::net::TcpListener;
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("initial.ttl");
        std::fs::write(&path, "<urn:original> <urn:p> <urn:o> .").unwrap();
        let ds = Dataset::memory();
        ds.update("INSERT DATA { <urn:o> <http://www.w3.org/2002/07/owl#imports> <urn:doc> }")
            .unwrap();
        let mut req = ReasonRequest::default();
        req.inputs.imports = ImportMode::Fetch;
        req.inputs
            .location_mapping
            .names
            .insert("urn:doc".into(), format!("file://{}", path.display()));
        ds.reasoning().run(&req).unwrap();
        let before = ds.snapshot();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        req.refresh_imports = true;
        req.load.outbound.allow_private = true;
        req.load.outbound.timeout = Duration::from_secs(2);
        req.inputs.location_mapping.names.insert(
            "urn:doc".into(),
            format!("http://{}/refresh.ttl", listener.local_addr().unwrap()),
        );
        let allowed = Arc::new(AtomicBool::new(true));
        let writer = ds.store().write();
        std::thread::scope(|scope| {
            let current = allowed.clone();
            let run = scope.spawn(|| {
                run_guarded(&ds, &req, &Control::none(), move || {
                    current.load(Ordering::Acquire)
                })
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while ds.store().writers_waiting() == 0 && Instant::now() < deadline {
                std::thread::yield_now();
            }
            let waiting = ds.store().writers_waiting();
            allowed.store(false, Ordering::Release);
            drop(writer);
            assert!(waiting > 0, "refresh must have reached the writer");
            assert!(
                matches!(run.join().unwrap(), Err(Error::Component(c)) if c.code == SUPERSEDED)
            );
        });
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(ds.snapshot().commit, before.commit);
        assert_eq!(ds.snapshot().len(), before.len());
    }

    #[test]
    fn pinned_profile_scan_rejects_a_racing_edit_before_publication() {
        let ds = Dataset::memory();
        ds.update("INSERT DATA { <urn:a> a <urn:C> }").unwrap();
        let req = ReasonRequest {
            profile_request: Some(ProfileRequest::Auto),
            yield_to_writers: true,
            ..Default::default()
        };
        let first = AtomicBool::new(true);
        let writer = ds.clone();
        let run = run_guarded(&ds, &req, &Control::none(), move || {
            if !first.swap(false, Ordering::Relaxed) {
                writer.update("INSERT DATA { <urn:C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> }").unwrap();
            }
            true
        });
        assert!(matches!(run, Err(Error::Component(c)) if c.code == SUPERSEDED));
        assert!(ds.reasoning().record().is_none());
        assert_eq!(ds.store().reasoning_writer_ns(), 0);
        ds.reasoning().run(&req).unwrap();
        assert_eq!(
            ds.reasoning()
                .freshness_at(ds.snapshot().commit)
                .unwrap()
                .stale,
            Some(false)
        );
    }

    #[test]
    fn guarded_run_rejects_revocation_at_publication_and_keeps_previous_record() {
        let ds = Dataset::memory();
        ds.update(
            "INSERT DATA { <urn:C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> }",
        )
        .unwrap();
        let previous = ds.reasoning().run(&Default::default()).unwrap().record;
        ds.update("INSERT DATA { <urn:a> a <urn:C> }").unwrap();
        let before = ds.snapshot().commit;
        let checks = std::sync::atomic::AtomicUsize::new(0);
        let refused = run_guarded(&ds, &Default::default(), &Control::none(), move || {
            checks.fetch_add(1, Ordering::Relaxed) < 2
        });
        assert!(matches!(refused, Err(Error::Component(c)) if c.code == SUPERSEDED));
        assert_eq!(ds.snapshot().commit, before);
        assert_eq!(ds.reasoning().record().unwrap().commit, previous.commit);
        assert!(ds.store().reasoning_writer_ns() > 0);
        ds.reasoning().run(&Default::default()).unwrap();
        assert!(ds.snapshot().commit > before);
    }

    #[test]
    fn report_timeout_preserves_check_outcomes_and_parent_errors() {
        let ds = Dataset::memory();
        ds.update("INSERT DATA { <urn:a> a <urn:C> . <urn:C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> }").unwrap();
        let record = ds.reasoning().run(&Default::default()).unwrap().record;
        assert_eq!(record.commit, Some(ds.snapshot().commit));
        let opts = DiagnoseOptions {
            checks: vec!["disjoint-classes".into()],
            inferences: true,
            timeout: Some(Duration::ZERO),
            ..Default::default()
        };
        let run = |controls| {
            diagnose_snapshot_with(
                ds.store(),
                Some(&record),
                None,
                &opts,
                ds.snapshot(),
                &controls,
            )
        };
        let result = run(Default::default()).unwrap();
        assert_eq!(result.report.status.name(), "incomplete");
        assert_eq!(result.report.checks.len(), 1);
        assert_eq!(result.report.checks[0].status.name(), "timeout");
        let (profile, freshness) = result.inferences.unwrap();
        assert_eq!(profile, record.profile);
        assert_eq!((freshness.stale, freshness.commits_since), (None, None));
        use sparkles_reasoner::diagnostics::DiagnosticControls;
        assert!(matches!(
            run(DiagnosticControls {
                deadline: Some(std::time::Instant::now()),
                ..Default::default()
            }),
            Err(Error::Timeout)
        ));
        assert!(matches!(
            run(DiagnosticControls {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..Default::default()
            }),
            Err(Error::Cancelled)
        ));
    }

    #[test]
    fn retained_diagnostics_and_profile_distinguish_compaction_from_adoption() {
        use crate::reasoning::auto::AutoProfileProvider;
        use crate::replication::{PrimaryRef, Role};
        use crate::sparql::reasoning::SessionRequest;
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path().join("store")).unwrap();
        ds.load_str(
            "@prefix owl: <http://www.w3.org/2002/07/owl#> .
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
             @prefix ex: <http://example.org/> .
             ex:Dog a owl:Class ; rdfs:subClassOf ex:Animal .
             ex:Animal a owl:Class . ex:fido a ex:Dog .",
            crate::io::RdfFormat::Turtle,
        )
        .unwrap();
        let record = ds
            .reasoning()
            .run(&ReasonRequest {
                profile_request: Some(ProfileRequest::Auto),
                ..Default::default()
            })
            .unwrap()
            .record;
        assert_eq!(record.profile, "owl-rl");
        let pinned = ds.snapshot();
        assert_eq!(record.commit, Some(pinned.commit));
        let provider = AutoProfileProvider::new(
            ds.clone(),
            record.run_inputs().unwrap(),
            record.extras().unwrap(),
            true,
            true,
            None,
            None,
            None,
        );
        let examine = |snap: Arc<crate::store::Snapshot>| {
            let d = diagnose_snapshot_with(
                ds.store(),
                Some(&record),
                None,
                &DiagnoseOptions {
                    checks: vec!["disjoint-classes".into()],
                    inferences: true,
                    ..Default::default()
                },
                snap.clone(),
                &Default::default(),
            )
            .unwrap();
            let route = provider
                .resolve(&SessionRequest {
                    snap,
                    readable: None,
                    stop: Arc::new(|| Ok(())),
                    max_memory: None,
                    memory_parent: None,
                    no_cache: false,
                })
                .unwrap();
            (d.inferences.unwrap().1.stale, route.resolved_profile)
        };
        ds.store().compact().unwrap();
        assert_ne!(ds.snapshot().generation.uid, pinned.generation.uid);
        assert_eq!(examine(pinned.clone()), (Some(false), Profile::OwlRl));
        let stage = dir.path().join("stage");
        {
            let capture = ds.store().replication_capture("i17-retained").unwrap();
            for file in &capture.files {
                let path = stage.join(&file.path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let mut bytes = vec![0; file.len as usize];
                let mut offset = 0;
                while offset < bytes.len() {
                    let read = file.read_at(offset as u64, &mut bytes[offset..]).unwrap();
                    assert_ne!(read, 0);
                    offset += read;
                }
                std::fs::write(path, bytes).unwrap();
            }
        }
        ds.set_role(Role::Replica {
            primary: PrimaryRef {
                url: "http://127.0.0.1:3030".into(),
                dataset: "ds".into(),
            },
        })
        .unwrap();
        ds.store().adopt_generation(&stage).unwrap();
        assert_eq!(ds.snapshot().commit, pinned.commit);
        assert_eq!(examine(ds.snapshot()), (Some(false), Profile::OwlRl));
        assert_eq!(examine(pinned), (Some(true), Profile::OwlQl));
    }

    #[cfg(feature = "failpoints")]
    #[test]
    fn expiry_during_freshness_keeps_the_violation_and_its_evidence() {
        use crate::store::{ChangeLogReadEvent, set_changelog_read_observer};
        let ds = Dataset::memory();
        ds.update("INSERT DATA { <urn:C> <http://www.w3.org/2002/07/owl#disjointWith> <urn:D> . <urn:x> a <urn:C>, <urn:D> }").unwrap();
        let record = ReasoningRecord {
            commit: Some(ds.snapshot().commit),
            dataset_id: Some(ds.dataset_id().to_string()),
            position_source: Some("commit".into()),
            watched_graphs: Some(vec!["urn:watch".into()]),
            profile: "rdfs".into(),
            ..Default::default()
        };
        ds.update("INSERT DATA { GRAPH <urn:watch> { <urn:y> a <urn:C> } }")
            .unwrap();
        ds.store().flush_change_log().unwrap();
        let timeout = Duration::from_secs(1);
        let opts = DiagnoseOptions {
            checks: vec!["disjoint-classes".into()],
            inferences: true,
            timeout: Some(timeout),
            ..Default::default()
        };
        let reached = Arc::new(AtomicBool::new(false));
        let seen = reached.clone();
        set_changelog_read_observer(Some(Arc::new(move |event| {
            if event == ChangeLogReadEvent::CandidateCheck && !seen.swap(true, Ordering::Relaxed) {
                std::thread::sleep(timeout);
            }
        })));
        let result = diagnose(ds.store(), Some(&record), &opts);
        set_changelog_read_observer(None);
        assert!(reached.load(Ordering::Relaxed));
        let d = result.unwrap();
        assert_eq!(d.report.status.name(), "violations-found");
        assert_eq!(d.report.checks[0].status.name(), "violations");
        assert_eq!(d.report.findings.len(), 1);
        assert!(!d.report.findings[0].evidence.is_empty());
        assert_eq!(d.inferences.unwrap().1.stale, None);
    }

    #[cfg(feature = "failpoints")]
    #[test]
    fn diagnostic_cancellation_reaches_the_freshness_scan() {
        use crate::store::{ChangeLogReadEvent, set_changelog_read_observer};
        let ds = Dataset::memory();
        ds.update("INSERT DATA { GRAPH <urn:watch> { <urn:x> a <urn:C> } }")
            .unwrap();
        ds.store().flush_change_log().unwrap();
        let record = ReasoningRecord {
            commit: Some(0),
            dataset_id: Some(ds.dataset_id().to_string()),
            position_source: Some("commit".into()),
            watched_graphs: Some(vec!["urn:watch".into()]),
            profile: "rdfs".into(),
            ..Default::default()
        };
        let opts = DiagnoseOptions {
            checks: vec!["disjoint-classes".into()],
            inferences: true,
            ..Default::default()
        };
        let flag = Arc::new(AtomicBool::new(false));
        let controls = sparkles_reasoner::diagnostics::DiagnosticControls {
            cancel: Some(flag.clone()),
            ..Default::default()
        };
        let cancel = flag.clone();
        set_changelog_read_observer(Some(Arc::new(move |event| {
            if event == ChangeLogReadEvent::CandidateCheck {
                cancel.store(true, Ordering::Relaxed);
            }
        })));
        let result = diagnose_snapshot_with(
            ds.store(),
            Some(&record),
            None,
            &opts,
            ds.snapshot(),
            &controls,
        );
        set_changelog_read_observer(None);
        assert!(flag.load(Ordering::Relaxed));
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    }

    #[test]
    fn ephemeral_scheduled_ceiling_is_not_persisted_on_demotion() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.load_str(
            r#"
            @prefix owl: <http://www.w3.org/2002/07/owl#> .
            @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
            @prefix ex: <http://example.org/> .
            ex:Dog a owl:Class ; rdfs:subClassOf ex:Animal .
            ex:fido a ex:Dog .
            "#,
            crate::io::RdfFormat::Turtle,
        )
        .unwrap();

        // 1. Initial auto run with no explicit ceiling -> owl-rl, promotion_ceiling = None.
        let r1 = ds
            .reasoning()
            .run(&ReasonRequest {
                profile_request: Some(ProfileRequest::Auto),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r1.record.profile, "owl-rl");
        assert_eq!(r1.record.promotion_ceiling, None);

        // 2. Remove the OWL declaration so schema demotes to rdfs-simple, then simulate a
        //    scheduled rerun whose ephemeral default ceiling is the last resolved profile.
        ds.update(
            "DELETE DATA { <http://example.org/Dog> a <http://www.w3.org/2002/07/owl#Class> }",
        )
        .unwrap();
        let r2 = ds
            .reasoning()
            .run(&ReasonRequest {
                profile_request: Some(ProfileRequest::Auto),
                promotion_ceiling: r1.record.profile().ok(),
                persist_promotion_ceiling: false,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r2.record.profile, "rdfs-simple");
        assert_eq!(
            r2.record.promotion_ceiling, None,
            "ephemeral scheduled ceiling must not be persisted into ReasoningRecord"
        );

        // 3. Re-add the OWL declaration: the next scheduled rerun defaults its ephemeral
        //    ceiling to the new last resolved profile (`rdfs-simple`), bounding upward
        //    promotion without persisting a ceiling.
        ds.load_str(
            r#"
            @prefix owl: <http://www.w3.org/2002/07/owl#> .
            @prefix ex: <http://example.org/> .
            ex:Dog a owl:Class .
            "#,
            crate::io::RdfFormat::Turtle,
        )
        .unwrap();
        let r3 = ds
            .reasoning()
            .run(&ReasonRequest {
                profile_request: Some(ProfileRequest::Auto),
                promotion_ceiling: r2.record.profile().ok(),
                persist_promotion_ceiling: false,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r3.record.profile, "rdfs-simple");
        assert_eq!(r3.record.promotion_ceiling, None);
        assert!(
            r3.record
                .route_reasons
                .iter()
                .any(|s| s == "promotion-capped-by-ceiling")
        );

        // 4. A manual rerun (`record.rerun()`) has no unintended pinned ceiling and promotes
        //    to owl-rl.
        let r4 = ds.reasoning().run(&r3.record.rerun().unwrap()).unwrap();
        assert_eq!(r4.record.profile, "owl-rl");
        assert_eq!(r4.record.promotion_ceiling, None);

        // 5. An explicitly configured ceiling IS persisted and preserved across scheduled reruns.
        let r5 = ds
            .reasoning()
            .run(&ReasonRequest {
                profile_request: Some(ProfileRequest::Auto),
                promotion_ceiling: Some(Profile::Rdfs),
                persist_promotion_ceiling: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r5.record.profile, "rdfs");
        assert_eq!(r5.record.promotion_ceiling.as_deref(), Some("rdfs"));

        let r6 = ds
            .reasoning()
            .run(&ReasonRequest {
                profile_request: Some(ProfileRequest::Auto),
                promotion_ceiling: Some(Profile::Rdfs),
                persist_promotion_ceiling: false,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r6.record.profile, "rdfs");
        assert_eq!(r6.record.promotion_ceiling.as_deref(), Some("rdfs"));
    }

    #[test]
    fn configured_shacl_af_record_profile_equals_resolved_profile() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.load_str(
            r#"
            @prefix sh: <http://www.w3.org/ns/shacl#> .
            @prefix ex: <http://example.org/> .
            GRAPH <http://example.org/shapes> {
                ex:S a sh:NodeShape ;
                    sh:targetClass ex:A ;
                    sh:rule [
                        a sh:TripleRule ;
                        sh:subject sh:this ;
                        sh:predicate <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> ;
                        sh:object ex:B ;
                    ] .
            }
            ex:x a ex:A .
            "#,
            crate::io::RdfFormat::TriG,
        )
        .unwrap();

        let shacl_profile: Profile = "shacl-af?shapes=http://example.org/shapes&max-rounds=5"
            .parse()
            .unwrap();
        let expected_text = match &shacl_profile {
            Profile::ShaclAf(c) => c.text(),
            other => panic!("expected ShaclAf, got {other:?}"),
        };
        assert_ne!(expected_text, "shacl-af");

        let outcome = ds
            .reasoning()
            .run(&ReasonRequest {
                profile: shacl_profile.clone(),
                profile_request: Some(ProfileRequest::Explicit(shacl_profile.clone())),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(outcome.report.profile, expected_text);
        assert_eq!(outcome.record.profile, expected_text);
        assert_eq!(
            outcome.record.resolved_profile.as_deref(),
            Some(outcome.record.profile.as_str())
        );
        assert_eq!(
            outcome.record.requested_profile.as_deref(),
            Some(outcome.record.profile.as_str())
        );
        assert_eq!(
            outcome.report.resolved_profile.as_deref(),
            Some(expected_text.as_str())
        );

        use sparkles_reasoner::contract::{
            MaintainedDerivation, MaintenanceRequest, ReasonerMaintainer,
        };
        let mut maintainer = ReasonerMaintainer::new_request(
            ProfileRequest::Explicit(shacl_profile.clone()),
            Extras::default(),
            Default::default(),
        );
        for _ in 0..2 {
            let result = maintainer
                .maintain(ds.store(), &MaintenanceRequest::default())
                .unwrap();
            let report = result.reason_report.unwrap();
            assert_eq!(report.profile, expected_text);
            assert_eq!(
                report.resolved_profile.as_deref(),
                Some(report.profile.as_str())
            );
            assert_eq!(report.previous_profile, None);
        }

        // Also verify recorded_request enforces equality even if a caller passes a legacy report
        // whose resolved_profile was shortened to "shacl-af".
        let legacy_report = ReasonReport {
            profile: "shacl-af".to_string(),
            resolved_profile: Some("shacl-af".to_string()),
            ..Default::default()
        };
        let rec = recorded_request(
            &ProfileRequest::Explicit(shacl_profile),
            None,
            &Extras::default(),
            &legacy_report,
            ds.store(),
        );
        assert_eq!(rec.profile, expected_text);
        assert_eq!(rec.resolved_profile.as_deref(), Some(rec.profile.as_str()));
    }
}
