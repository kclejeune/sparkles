//! `reasoning=auto` (spec F17 §4): a query reads the materialized inferences for the
//! patterns they can answer cheaply and derives the others on demand.
//!
//! [`AutoReasoner`] wraps the dataset's query-time reasoner. When a query starts, it
//! decides for the snapshot the query reads whether the materialized inferences can
//! answer at all: the materialization must have the query-time profile, rules and input
//! graphs, be fresh at the snapshot's commit (C08's freshness), and be readable by the
//! caller. A pattern then reads the materialization unless a backward rule lies in its
//! cone, and derives otherwise (`sparkles_core::sparql::reasoning::choose`). With no
//! backward rule in the program, as under `rdfs` and `owl-rl`, the query starts no
//! session at all ([`ReasoningProvider::reads_all`]). A stale materialization is never read
//! unless the dataset's setting says `"stale": "allow"`, and then the response carries
//! `Sparkles-Inferences`.
//!
//! [`Limited`] wraps either reasoner with the setting's `maxMillis` budget.

use crate::Dataset;
use crate::reasoning::freshness::checked_snapshot_freshness;
use parking_lot::Mutex;
use sparkles_core::error::{ComponentError, Error, Result};
use sparkles_core::sparql::reasoning::{
    Demand, DemandInfo, Derived, EmptyRun, Materialization, MaterializedRead, ReadWarning,
    ReasoningProvider, ReasoningSession, Report, SessionPolicy, SessionRead, SessionRequest,
};
use sparkles_reasoner::query::QueryReasoner;
use sparkles_reasoner::{Extras, Inputs, Profile, RouteDecision, RouteIntent};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// The provider of `reasoning=auto` for one dataset.
pub struct AutoReasoner {
    inner: QueryReasoner,
    dataset: Dataset,
    /// read a stale materialization and say so (spec F17 §4.2)
    stale_allow: bool,
}

/// What [`AutoReasoner`] decided about the materialized inferences for one snapshot.
struct Decision {
    materialization: Materialization,
    warning: Option<ReadWarning>,
    /// set when the run that wrote the snapshot's inferences inferred nothing
    empty_run: Option<EmptyRun>,
}

impl AutoReasoner {
    /// `auto` over `inner`, the dataset's query-time reasoner, for `dataset`, whose
    /// materialization record and freshness decide what the inferred graph can answer.
    pub fn new(inner: QueryReasoner, dataset: Dataset, stale_allow: bool) -> AutoReasoner {
        AutoReasoner {
            inner,
            dataset,
            stale_allow,
        }
    }

    /// The query-time reasoner that derives what is not read.
    pub fn reasoner(&self) -> &QueryReasoner {
        &self.inner
    }

    /// Whether the materialized inferences can answer the query that `req` starts (spec
    /// F17 §4.1 and §4.2).
    fn materialization(&self, req: &SessionRead) -> Result<Decision> {
        let derive = |reason: String| {
            Ok(Decision {
                materialization: Materialization::Derive { reason },
                warning: None,
                empty_run: None,
            })
        };
        // The reason reaches the caller in the plan, so these checks come before the
        // record, of which a caller who may not read the inferences learns nothing.
        // Bounded proofs can be missing even for a fresh input union. A
        // support mask proves soundness, never completeness. Derive from
        // this caller's masked inputs even when stale reads are allowed.
        if req.readable.as_ref().is_some_and(|a| a.requires_support()) {
            return derive("the caller requires visible inference support".into());
        }
        // a caller whose protections hide the inferences cannot read the graph (C12b)
        if let Some(readable) = &req.readable
            && !readable.allows_named_iri(crate::reasoning::INFERRED_GRAPH)
        {
            return derive("the caller cannot read the inferred graph".to_string());
        }
        let Some(record) = self.dataset.reasoning_record_with(&*req.stop)? else {
            return derive("no materialization".to_string());
        };
        let profile = self.inner.profile().name();
        if record.profile != profile {
            return derive(format!(
                "the materialization has the profile {} and the query {profile}",
                record.profile
            ));
        }
        let same_rules = match (record.profile(), record.extras()) {
            (Ok(p), Ok(e)) => &p == self.inner.profile() && &e == self.inner.extras(),
            _ => false,
        };
        if !same_rules {
            return derive("the materialization's rules differ from the query's".to_string());
        }
        if record.run_inputs().ok().as_ref() != Some(self.inner.inputs()) {
            return derive(
                "the materialization's input graphs differ from the query's".to_string(),
            );
        }
        // backward rules beside negation or fresh terms: the two sources do not combine
        if let Some(why) = self.inner.mixing_hazard() {
            return derive(why);
        }
        // Stale reads require a readable materialization on this exact view.
        if record.storage.is_some()
            && (record.storage.as_deref() != Some("layer")
                || record.commit != Some(req.snap.commit)
                || req.snap.derived_layer().is_none())
        {
            return derive("the derived layer is unavailable for this snapshot".into());
        }
        let f = checked_snapshot_freshness(&record, self.dataset.store(), &req.snap, &*req.stop)?;
        // a run that finished after the snapshot's commit did not write what the read sees
        let empty_run = if record.inferred == 0 {
            match record.ended_by(self.dataset.store(), req.snap.commit) {
                Some(true) => Some(EmptyRun::Placed),
                Some(false) => None,
                None => Some(EmptyRun::Unplaced),
            }
        } else {
            None
        };
        let (materialization, warning) = match f.stale {
            Some(false) => (Materialization::Fresh, None),
            Some(true) | None => {
                let mut reason = if f.stale.is_some() {
                    "the materialization is stale".to_string()
                } else {
                    "the freshness of the materialization is unknown".to_string()
                };
                // the detail counts commits, some of which a restricted caller cannot see
                if let Some(why) = f.reason.as_ref().filter(|_| req.readable.is_none()) {
                    reason.push_str(&format!(" ({why})"));
                }
                if self.stale_allow {
                    let warning = if f.stale.is_some() {
                        ReadWarning::Stale
                    } else {
                        ReadWarning::Unknown
                    };
                    (Materialization::StaleRead { reason }, Some(warning))
                } else {
                    (Materialization::Derive { reason }, None)
                }
            }
        };
        Ok(Decision {
            materialization,
            warning,
            empty_run,
        })
    }
}

impl ReasoningProvider for AutoReasoner {
    fn label(&self) -> String {
        format!("auto, profile {}", self.inner.profile().name())
    }

    fn profile(&self) -> Option<String> {
        Some(self.inner.profile().name().to_string())
    }

    fn auto(&self) -> bool {
        true
    }

    /// A materialization that can answer answers every pattern when the rules hold no
    /// backward rule, so the query starts no session.
    fn reads_all(&self, req: &SessionRequest) -> Option<Materialization> {
        self.materialized_read(req).map(|read| read.decision)
    }

    fn materialized_read(&self, req: &SessionRequest) -> Option<MaterializedRead> {
        self.checked_materialized_read(req).ok().flatten()
    }

    fn checked_materialized_read(&self, req: &SessionRequest) -> Result<Option<MaterializedRead>> {
        if self.inner.has_backward_rules() {
            return Ok(None);
        }
        let decided = self.materialization(&SessionRead::from(req))?;
        Ok(matches!(
            decided.materialization,
            Materialization::Fresh | Materialization::StaleRead { .. }
        )
        .then_some(MaterializedRead {
            decision: decided.materialization,
            warnings: Vec::new(),
            warning: decided.warning,
            empty_run: decided.empty_run,
            profile: None,
        }))
    }

    fn rewrites(&self) -> bool {
        self.inner.rewrites()
    }

    fn rewrite(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
    ) -> Result<Option<sparkles_core::sparql::reasoning::Rewritten>> {
        self.inner.rewrite(query, bound, req)
    }

    fn rewrite_guarded(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        self.inner.rewrite_guarded(query, bound, req)
    }

    fn rewrite_guarded_with_extensions(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
        extensions: Option<&sparkles_core::sparql::extensions::ExtensionRegistry>,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        self.inner
            .rewrite_guarded_with_extensions(query, bound, req, extensions)
    }

    fn rewrite_on_store_default(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
        extensions: Option<&sparkles_core::sparql::extensions::ExtensionRegistry>,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        self.inner
            .rewrite_on_store_default(query, bound, req, extensions)
    }

    fn start(&self, req: SessionRequest) -> Result<Box<dyn ReasoningSession>> {
        let decided = self.materialization(&SessionRead::from(&req))?;
        let inner = self.inner.start(req)?;
        Ok(Box::new(AutoSession { inner, decided }))
    }
}

/// The session of [`AutoReasoner`]: the query-time reasoner's, with the decision about
/// the materialized inferences.
struct AutoSession {
    inner: Box<dyn ReasoningSession>,
    decided: Decision,
}

impl ReasoningSession for AutoSession {
    fn description_seed(&self, term: &oxrdf::Term) -> Result<Option<u64>> {
        self.inner.description_seed(term)
    }

    fn intensional(
        &self,
        s: Option<&oxrdf::Term>,
        p: Option<&oxrdf::Term>,
        o: Option<&oxrdf::Term>,
    ) -> Result<bool> {
        self.inner.intensional(s, p, o)
    }

    fn prepare(&mut self, demands: &[Demand], estimates: bool) -> Result<Vec<DemandInfo>> {
        self.inner.prepare(demands, estimates)
    }

    fn derive(&mut self, seeds: Vec<(usize, Vec<u64>)>) -> Result<Derived> {
        self.inner.derive(seeds)
    }

    fn report(&self) -> Report {
        self.inner.report()
    }

    fn read_warning(&self) -> Option<ReadWarning> {
        self.decided.warning
    }

    fn read_empty_run(&self) -> Option<EmptyRun> {
        self.decided.empty_run
    }

    fn materialization(&self) -> Materialization {
        self.decided.materialization.clone()
    }
}

/// A provider under the dataset setting's `budget.maxMillis` (spec F17 §2.2): a
/// derivation that runs longer fails with `422` and the code `reasoning-budget`, as a
/// derivation past the other limits does (§8). Rewriting, checking a materialized
/// read and running the session each have their own allowance.
pub struct Limited {
    inner: Arc<dyn ReasoningProvider>,
    max: Duration,
}

impl Limited {
    /// `inner` with at most `max_millis` of derivation per query.
    pub fn new(inner: Arc<dyn ReasoningProvider>, max_millis: u64) -> Limited {
        Limited {
            inner,
            max: Duration::from_millis(max_millis),
        }
    }
}

impl Limited {
    /// `stop`, which also fails once `max` has passed from now.
    fn limit(
        &self,
        stop: Arc<dyn Fn() -> Result<()> + Send + Sync>,
    ) -> Arc<dyn Fn() -> Result<()> + Send + Sync> {
        let started = Instant::now();
        let max = self.max;
        Arc::new(move || -> Result<()> {
            stop()?;
            if started.elapsed() > max {
                return Err(Error::Component(Box::new(ComponentError::new(
                    "reasoner",
                    sparkles_reasoner::query::BUDGET_CODE,
                    format!(
                        "query-time reasoning passed the dataset's budget of {} ms of derivation",
                        max.as_millis()
                    ),
                ))));
            }
            Ok(())
        })
    }

    fn probe<T>(
        &self,
        req: &SessionRequest,
        read: impl FnOnce(&SessionRequest) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let req = SessionRequest {
            snap: req.snap.clone(),
            readable: req.readable.clone(),
            stop: self.limit(req.stop.clone()),
            max_memory: req.max_memory,
            memory_parent: req.memory_parent.clone(),
            no_cache: req.no_cache,
        };
        (req.stop)()?;
        let result = read(&req)?;
        (req.stop)()?;
        Ok(result)
    }
}

impl ReasoningProvider for Limited {
    fn label(&self) -> String {
        self.inner.label()
    }

    fn profile(&self) -> Option<String> {
        self.inner.profile()
    }

    fn rewriting_profile(&self) -> Option<String> {
        self.inner.rewriting_profile()
    }

    fn auto(&self) -> bool {
        self.inner.auto()
    }

    fn materialized_read_needs_parent(&self) -> bool {
        self.inner.materialized_read_needs_parent()
    }

    fn checked_materialized_read(&self, req: &SessionRequest) -> Result<Option<MaterializedRead>> {
        self.probe(req, |req| self.inner.checked_materialized_read(req))
    }

    fn materialized_read(&self, req: &SessionRequest) -> Option<MaterializedRead> {
        self.checked_materialized_read(req).ok().flatten()
    }

    fn reads_all(&self, req: &SessionRequest) -> Option<Materialization> {
        self.probe(req, |req| Ok(self.inner.reads_all(req)))
            .ok()
            .flatten()
    }

    fn reads_all_with_warnings(
        &self,
        req: &SessionRequest,
    ) -> Option<(Materialization, Vec<String>)> {
        self.probe(req, |req| Ok(self.inner.reads_all_with_warnings(req)))
            .ok()
            .flatten()
    }

    fn rewrites(&self) -> bool {
        self.inner.rewrites()
    }

    fn rewrite(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
    ) -> Result<Option<sparkles_core::sparql::reasoning::Rewritten>> {
        // the OWL 2 QL rewriting reads the terminology and can grow, so it has the same
        // allowance as a derivation
        let req = SessionRequest {
            snap: req.snap.clone(),
            readable: req.readable.clone(),
            stop: self.limit(req.stop.clone()),
            max_memory: req.max_memory,
            memory_parent: req.memory_parent.clone(),
            no_cache: req.no_cache,
        };
        let rewritten = self.inner.rewrite(query, bound, &req)?;
        // the terminology's parsing has no checks of its own, so the allowance is checked
        // once more before the rewritten query is planned
        (req.stop)()?;
        Ok(rewritten)
    }

    fn rewrite_guarded(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        let req = SessionRequest {
            snap: req.snap.clone(),
            readable: req.readable.clone(),
            stop: self.limit(req.stop.clone()),
            max_memory: req.max_memory,
            memory_parent: req.memory_parent.clone(),
            no_cache: req.no_cache,
        };
        let rewritten = self.inner.rewrite_guarded(query, bound, &req)?;
        (req.stop)()?;
        Ok(rewritten)
    }

    fn rewrite_guarded_with_extensions(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
        extensions: Option<&sparkles_core::sparql::extensions::ExtensionRegistry>,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        let req = SessionRequest {
            snap: req.snap.clone(),
            readable: req.readable.clone(),
            stop: self.limit(req.stop.clone()),
            max_memory: req.max_memory,
            memory_parent: req.memory_parent.clone(),
            no_cache: req.no_cache,
        };
        let rewritten = self
            .inner
            .rewrite_guarded_with_extensions(query, bound, &req, extensions)?;
        (req.stop)()?;
        Ok(rewritten)
    }

    fn rewrite_on_store_default(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
        extensions: Option<&sparkles_core::sparql::extensions::ExtensionRegistry>,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        let req = SessionRequest {
            snap: req.snap.clone(),
            readable: req.readable.clone(),
            stop: self.limit(req.stop.clone()),
            max_memory: req.max_memory,
            memory_parent: req.memory_parent.clone(),
            no_cache: req.no_cache,
        };
        let rewritten = self
            .inner
            .rewrite_on_store_default(query, bound, &req, extensions)?;
        (req.stop)()?;
        Ok(rewritten)
    }

    fn start(&self, mut req: SessionRequest) -> Result<Box<dyn ReasoningSession>> {
        req.stop = self.limit(req.stop.clone());
        self.inner.start(req)
    }
}

#[derive(PartialEq)]
struct CachedRouteKey {
    dataset_id: uuid::Uuid,
    generation: u64,
    commit: u64,
    access_key: Option<String>,
    mask_id: Option<u64>,
    mask_key: Option<String>,
    fresh_materialized: Option<Profile>,
}

struct CachedQueryRoute {
    key: CachedRouteKey,
    decision: RouteDecision,
}

/// Query-time provider for `--profile auto` (`ProfileRequest::Auto`): resolves the
/// entailment profile per query against the query's pinned, access-filtered snapshot.
///
/// For schemas in `QL ∩ RL` when `allow_materialized` is true and a fresh matching
/// materialization exists, prefers the fresh materialization instead of rewriting under
/// `owl-ql` (Fable steer #7). For schemas with OWL axioms outside RL, derives under
/// `owl-rl` and discloses the outside-RL coverage in [`Report::warnings`] instead of
/// failing (Fable steer #5).
pub struct AutoProfileProvider {
    dataset: Dataset,
    inputs: Inputs,
    extras: Extras,
    allow_materialized: bool,
    stale_allow: bool,
    max_derived: Option<usize>,
    max_union: Option<usize>,
    pool: Option<Arc<crate::sparql::pool::QueryPool>>,
    rdfs_simple: OnceLock<QueryReasoner>,
    rdfs: OnceLock<QueryReasoner>,
    owl_rl: OnceLock<QueryReasoner>,
    owl_ql: OnceLock<QueryReasoner>,
    cached: Mutex<Option<CachedQueryRoute>>,
}

impl AutoProfileProvider {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        dataset: Dataset,
        inputs: Inputs,
        extras: Extras,
        allow_materialized: bool,
        stale_allow: bool,
        max_derived: Option<usize>,
        max_union: Option<usize>,
        pool: Option<Arc<crate::sparql::pool::QueryPool>>,
    ) -> Self {
        AutoProfileProvider {
            dataset,
            inputs,
            extras,
            allow_materialized,
            stale_allow,
            max_derived,
            max_union,
            pool,
            rdfs_simple: OnceLock::new(),
            rdfs: OnceLock::new(),
            owl_rl: OnceLock::new(),
            owl_ql: OnceLock::new(),
            cached: Mutex::new(None),
        }
    }

    fn fresh_matching_materialized_profile(&self, req: &SessionRead) -> Result<Option<Profile>> {
        if !self.allow_materialized {
            return Ok(None);
        }
        let Some(record) = self.dataset.reasoning_record_with(&*req.stop)? else {
            return Ok(None);
        };
        if record.run_inputs().ok().as_ref() != Some(&self.inputs) {
            return Ok(None);
        }
        if record.extras().ok().as_ref() != Some(&self.extras) {
            return Ok(None);
        }
        if let Some(readable) = &req.readable
            && !readable.allows_named_iri(crate::reasoning::INFERRED_GRAPH)
        {
            return Ok(None);
        }
        // Only apply the QL ∩ RL fresh-materialization preference when the
        // materialization is actually fresh (never when stale, even if stale reads are
        // allowed).
        let f = checked_snapshot_freshness(&record, self.dataset.store(), &req.snap, &*req.stop)?;
        if !matches!(f.stale, Some(false)) {
            return Ok(None);
        }
        Ok(record.profile().ok())
    }

    /// Resolve `ProfileRequest::Auto` against the pinned, access-filtered snapshot in `req`.
    pub fn resolve(&self, req: &SessionRequest) -> Result<RouteDecision> {
        self.resolve_prepared(&self.prepare(req)?)
    }

    fn prepare(&self, req: &SessionRequest) -> Result<SessionRead> {
        if req.memory_parent.is_none()
            && let Some(pool) = &self.pool
        {
            return SessionRequest {
                snap: req.snap.clone(),
                readable: req.readable.clone(),
                stop: req.stop.clone(),
                max_memory: req.max_memory,
                memory_parent: Some(pool.work_parent()),
                no_cache: req.no_cache,
            }
            .prepare_read_only();
        }
        req.prepare_read_only()
    }

    pub(crate) fn resolve_prepared(&self, req: &SessionRead) -> Result<RouteDecision> {
        let snap = &req.snap;
        let access = &req.readable;
        let fresh_mat = self.fresh_matching_materialized_profile(req)?;
        let triple_masked = snap.has_mask() || access.as_ref().is_some_and(|a| a.hides_triples());
        let cacheable = snap.cacheable && !req.no_cache && !triple_masked;
        let cache_key = cacheable.then(|| {
            let access_key = access.as_ref().map(SessionPolicy::read_key);
            CachedRouteKey {
                dataset_id: snap.dataset_id,
                generation: snap.generation.uid,
                commit: snap.commit,
                access_key,
                mask_id: snap.mask_id(),
                mask_key: snap.mask_key().map(str::to_string),
                fresh_materialized: fresh_mat.clone(),
            }
        });
        if let Some(key) = &cache_key
            && let Some(guard) = self.cached.try_lock()
            && let Some(c) = guard.as_ref()
            && c.key == *key
        {
            return Ok(c.decision.clone());
        }
        let parent = req
            .memory_parent
            .clone()
            .or_else(|| self.pool.as_ref().map(|p| p.work_parent()));
        let stop = || (req.stop)().map_err(anyhow::Error::new);
        let decision = sparkles_reasoner::router::route_session(
            req,
            &self.inputs,
            RouteIntent::QueryOnly {
                allow_materialized: self.allow_materialized,
                fresh_materialized_profile: fresh_mat,
            },
            parent,
            &stop,
        )
        .map_err(|e| match e.downcast::<Error>() {
            Ok(core) => core,
            Err(other) => {
                if let Some(me) = other.downcast_ref::<sparkles_reasoner::MemoryLimitExceeded>() {
                    Error::Component(Box::new(ComponentError::new(
                        "reasoner",
                        sparkles_reasoner::query::BUDGET_CODE,
                        me.to_string(),
                    )))
                } else {
                    Error::invalid(other.to_string())
                }
            }
        })?;
        if let Some(key) = cache_key
            && let Some(mut guard) = self.cached.try_lock()
        {
            *guard = Some(CachedQueryRoute {
                key,
                decision: decision.clone(),
            });
        }
        Ok(decision)
    }

    fn build_reasoner(&self, profile: Profile) -> Result<QueryReasoner> {
        let mut r = QueryReasoner::new(profile, &self.extras, self.inputs.clone())
            .map_err(crate::handles::from_anyhow)?;
        if let Some(n) = self.max_derived {
            r = r.with_max_derived(n);
        }
        if let Some(n) = self.max_union {
            r = r.with_max_union(n);
        }
        if let Some(pool) = &self.pool {
            r = r.with_pool(pool.clone());
        }
        Ok(r)
    }

    fn reasoner_for(&self, profile: &Profile) -> Result<QueryReasoner> {
        let slot = match profile {
            Profile::RdfsSimple => Some(&self.rdfs_simple),
            Profile::Rdfs => Some(&self.rdfs),
            Profile::OwlRl => Some(&self.owl_rl),
            Profile::OwlQl => Some(&self.owl_ql),
            _ => None,
        };
        if let Some(slot) = slot {
            if let Some(existing) = slot.get() {
                return Ok(existing.clone());
            }
            let built = self.build_reasoner(profile.clone())?;
            let _ = slot.set(built.clone());
            return Ok(built);
        }
        self.build_reasoner(profile.clone())
    }
}

impl ReasoningProvider for AutoProfileProvider {
    fn label(&self) -> String {
        if self.allow_materialized {
            "auto, profile auto".to_string()
        } else {
            "demand, profile auto".to_string()
        }
    }

    /// Only a query routed to OWL 2 QL is rewritten.
    fn rewriting_profile(&self) -> Option<String> {
        Some(Profile::OwlQl.name().to_string())
    }

    fn auto(&self) -> bool {
        self.allow_materialized
    }

    fn reads_all(&self, req: &SessionRequest) -> Option<Materialization> {
        self.reads_all_with_warnings(req).map(|(m, _)| m)
    }

    fn reads_all_with_warnings(
        &self,
        req: &SessionRequest,
    ) -> Option<(Materialization, Vec<String>)> {
        self.materialized_read(req)
            .map(|read| (read.decision, read.warnings))
    }

    fn materialized_read(&self, req: &SessionRequest) -> Option<MaterializedRead> {
        self.checked_materialized_read(req).ok().flatten()
    }

    fn materialized_read_needs_parent(&self) -> bool {
        self.allow_materialized
    }

    fn checked_materialized_read(&self, req: &SessionRequest) -> Result<Option<MaterializedRead>> {
        if !self.allow_materialized {
            return Ok(None);
        }
        let req = self.prepare(req)?;
        let decision = self.resolve_prepared(&req)?;
        if decision.resolved_profile == Profile::OwlQl {
            return Ok(None);
        }
        let qr = self.reasoner_for(&decision.resolved_profile)?;
        if qr.has_backward_rules() {
            return Ok(None);
        }
        let decided =
            AutoReasoner::new(qr, self.dataset.clone(), self.stale_allow).materialization(&req)?;
        if !matches!(
            decided.materialization,
            Materialization::Fresh | Materialization::StaleRead { .. }
        ) {
            return Ok(None);
        }
        Ok(Some(MaterializedRead {
            decision: decided.materialization,
            warnings: decision.warnings,
            warning: decided.warning,
            empty_run: decided.empty_run,
            profile: Some(decision.resolved_profile.name().to_string()),
        }))
    }

    fn rewrites(&self) -> bool {
        true
    }

    fn rewrite(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
    ) -> Result<Option<sparkles_core::sparql::reasoning::Rewritten>> {
        Ok(self
            .rewrite_guarded_with_extensions(query, bound, req, None)?
            .map(sparkles_core::sparql::reasoning::GuardedRewritten::into_rewritten))
    }

    fn rewrite_guarded(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        self.rewrite_guarded_with_extensions(query, bound, req, None)
    }

    fn rewrite_guarded_with_extensions(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
        extensions: Option<&sparkles_core::sparql::extensions::ExtensionRegistry>,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        let req = self.prepare(req)?;
        let decision = self.resolve_prepared(&req)?;
        if decision.resolved_profile != Profile::OwlQl {
            return Ok(None);
        }
        let qr = self.reasoner_for(&Profile::OwlQl)?;
        qr.rewrite_read(query, bound, &req, extensions)
    }

    fn rewrite_on_store_default(
        &self,
        query: &spargebra::Query,
        bound: &[(String, oxrdf::Term)],
        req: &SessionRequest,
        extensions: Option<&sparkles_core::sparql::extensions::ExtensionRegistry>,
    ) -> Result<Option<sparkles_core::sparql::reasoning::GuardedRewritten>> {
        let req = self.prepare(req)?;
        let decision = self.resolve_prepared(&req)?;
        if decision.resolved_profile != Profile::OwlQl {
            return Ok(None);
        }
        let qr = self.reasoner_for(&Profile::OwlQl)?;
        qr.rewrite_scoped(query, bound, &req, extensions, true)
    }

    fn start(&self, req: SessionRequest) -> Result<Box<dyn ReasoningSession>> {
        let req = self.prepare(&req)?;
        let decision = self.resolve_prepared(&req)?;
        let qr = self.reasoner_for(&decision.resolved_profile)?;
        let inner: Box<dyn ReasoningSession> =
            if self.allow_materialized && decision.resolved_profile != Profile::OwlQl {
                let auto = AutoReasoner::new(qr, self.dataset.clone(), self.stale_allow);
                let decided = auto.materialization(&req)?;
                Box::new(AutoSession {
                    inner: auto.inner.start_read(req)?,
                    decided,
                })
            } else {
                qr.start_read(req)?
            };
        Ok(Box::new(RoutedSession {
            inner,
            profile: decision.resolved_profile.name().to_string(),
            extra_warnings: decision.warnings,
        }))
    }
}

struct RoutedSession {
    inner: Box<dyn ReasoningSession>,
    profile: String,
    extra_warnings: Vec<String>,
}

impl ReasoningSession for RoutedSession {
    fn description_seed(&self, term: &oxrdf::Term) -> Result<Option<u64>> {
        self.inner.description_seed(term)
    }

    fn intensional(
        &self,
        s: Option<&oxrdf::Term>,
        p: Option<&oxrdf::Term>,
        o: Option<&oxrdf::Term>,
    ) -> Result<bool> {
        self.inner.intensional(s, p, o)
    }

    fn prepare(&mut self, demands: &[Demand], estimates: bool) -> Result<Vec<DemandInfo>> {
        self.inner.prepare(demands, estimates)
    }

    fn derive(&mut self, seeds: Vec<(usize, Vec<u64>)>) -> Result<Derived> {
        self.inner.derive(seeds)
    }

    fn report(&self) -> Report {
        let mut r = self.inner.report();
        r.warnings.extend(self.extra_warnings.iter().cloned());
        r
    }

    fn read_warning(&self) -> Option<ReadWarning> {
        self.inner.read_warning()
    }

    fn read_empty_run(&self) -> Option<EmptyRun> {
        self.inner.read_empty_run()
    }

    fn materialization(&self) -> Materialization {
        self.inner.materialization()
    }

    fn profile(&self) -> Option<String> {
        Some(self.profile.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reasoning::{QuerySetting, ReasonRequest, ReasoningMode};
    use sparkles_reasoner::ProfileRequest;

    #[test]
    fn a_restricted_reason_tells_of_no_hidden_commit_or_record() {
        use crate::access::{GraphAccess, GraphRule, Graphs};
        let ds = Dataset::memory();
        let load = |text: &str| ds.load_str(text, crate::io::RdfFormat::Turtle).unwrap();
        load("<urn:A> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> .");
        let reason = |graphs: Option<&[&str]>| {
            let reasoner =
                QueryReasoner::new(Profile::Rdfs, &Extras::default(), Inputs::default()).unwrap();
            let req = SessionRequest {
                snap: ds.snapshot(),
                readable: graphs.map(|names| {
                    let read = Graphs::Only(GraphRule::new(names, &[]));
                    Arc::new(GraphAccess::graphs(read, Graphs::none()))
                }),
                stop: Arc::new(|| Ok(())),
                max_memory: None,
                memory_parent: None,
                no_cache: true,
            };
            let auto = AutoReasoner::new(reasoner, ds.clone(), true);
            match auto
                .materialization(&SessionRead::from(&req))
                .unwrap()
                .materialization
            {
                Materialization::Derive { reason } | Materialization::StaleRead { reason } => {
                    reason
                }
                other => panic!("{other:?}"),
            }
        };
        let hidden = reason(Some(&["default"]));
        ds.reasoning().run(&ReasonRequest::default()).unwrap();
        load("<urn:x> a <urn:A> .");
        assert_eq!(
            reason(None),
            "the materialization is stale (1 commit since materialization)"
        );
        assert_eq!(
            reason(Some(&["default", crate::reasoning::INFERRED_GRAPH])),
            "the materialization is stale"
        );
        // the same before and after the run
        assert_eq!(hidden, "the caller cannot read the inferred graph");
        assert_eq!(reason(Some(&["default"])), hidden);
    }

    #[test]
    fn query_auto_profile_prefers_fresh_materialization_for_ql_rl_overlap_and_rewrites_ql_outside_rl()
     {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.load_str(
            r#"
            @prefix owl: <http://www.w3.org/2002/07/owl#> .
            @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
            @prefix ex: <http://example.org/> .
            ex:Dog a owl:Class ; rdfs:subClassOf ex:Animal .
            ex:Animal a owl:Class .
            ex:fido a ex:Dog .
            "#,
            crate::io::RdfFormat::Turtle,
        )
        .unwrap();

        // Set query-time profile to `auto` with `default = auto`.
        ds.set_query_reasoning(Some(QuerySetting {
            default: Some("auto".into()),
            profile: Some("auto".into()),
            ..Default::default()
        }))
        .unwrap();

        // Before materialization: QL ∩ RL resolves to `owl-ql`.
        let status_before = ds
            .query_routing_status(&crate::sparql::QueryOptions::default())
            .unwrap()
            .unwrap();
        assert_eq!(status_before["requestedProfile"], "auto");
        assert_eq!(status_before["resolvedProfile"], "owl-ql");

        // Materialize with `--profile auto` -> resolves to `owl-rl`.
        let mat = ds
            .reasoning()
            .run(&ReasonRequest {
                profile_request: Some(ProfileRequest::Auto),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(mat.record.profile, "owl-rl");
        assert_eq!(mat.record.requested_profile.as_deref(), Some("auto"));

        // Now with fresh matching `owl-rl` materialization and `default = auto`:
        // Fable steer #7 prefers the fresh `owl-rl` materialization!
        let status_after = ds
            .query_routing_status(&crate::sparql::QueryOptions::default())
            .unwrap()
            .unwrap();
        assert_eq!(status_after["resolvedProfile"], "owl-rl");
        let view = ds.inference_view(ds.default_reasoning_mode()).unwrap();
        let ask_animal = ds
            .query_with(
                "ASK { <http://example.org/fido> a <http://example.org/Animal> }",
                &view.query_options(),
            )
            .unwrap();
        assert!(ask_animal.boolean);

        // Add right-hand existential `Dog ⊑ ∃hasPart.Tail` (in QL \ RL).
        ds.load_str(
            r#"
            @prefix owl: <http://www.w3.org/2002/07/owl#> .
            @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
            @prefix ex: <http://example.org/> .
            ex:Tail a owl:Class .
            ex:hasPart a owl:ObjectProperty .
            ex:Dog rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:hasPart ; owl:someValuesFrom ex:Tail ] .
            "#,
            crate::io::RdfFormat::Turtle,
        )
        .unwrap();
        // Re-materialize (Row 2 -> owl-rl with outside-RL disclosure).
        let mat2 = ds.reasoning().run(&mat.record.rerun().unwrap()).unwrap();
        assert_eq!(mat2.record.profile, "owl-rl");
        assert_eq!(mat2.record.outside_rl_axioms, Some(1));

        // Even with a fresh `owl-rl` materialization, query-time `auto` chooses `owl-ql`
        // because the schema has an axiom outside RL that QL covers!
        let status_ql = ds
            .query_routing_status(&crate::sparql::QueryOptions::default())
            .unwrap()
            .unwrap();
        assert_eq!(status_ql["resolvedProfile"], "owl-ql");
        let view_ql = ds
            .inference_view(ReasoningMode::Demand(Default::default()))
            .unwrap();
        let ask = ds
            .query_with(
                "ASK { <http://example.org/fido> <http://example.org/hasPart> ?t }",
                &view_ql.query_options(),
            )
            .unwrap();
        assert!(ask.boolean);
    }

    #[test]
    fn query_auto_profile_outside_ql_and_rl_discloses_instead_of_failing() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        // RHS union `A ⊑ B ⊔ C` is outside both QL and RL.
        ds.load_str(
            r#"
            @prefix owl: <http://www.w3.org/2002/07/owl#> .
            @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
            @prefix ex: <http://example.org/> .
            ex:A a owl:Class ; rdfs:subClassOf [ a owl:Class ; owl:unionOf ( ex:B ex:C ) ] ; rdfs:subClassOf ex:Super .
            ex:B a owl:Class .
            ex:C a owl:Class .
            ex:Super a owl:Class .
            ex:x a ex:A .
            "#,
            crate::io::RdfFormat::Turtle,
        )
        .unwrap();
        ds.set_query_reasoning(Some(QuerySetting {
            default: Some("demand".into()),
            profile: Some("auto".into()),
            ..Default::default()
        }))
        .unwrap();

        // Fable steer #5: never fails with hybrid-query-unavailable; resolves to `owl-rl`
        // and answers RL entailments while recording outsideRlAxioms.
        let status = ds
            .query_routing_status(&crate::sparql::QueryOptions::default())
            .unwrap()
            .unwrap();
        assert_eq!(status["resolvedProfile"], "owl-rl");
        assert_eq!(status["outsideRlAxioms"], 1);
        let view = ds.inference_view(ds.default_reasoning_mode()).unwrap();
        let ask = ds
            .query_with(
                "ASK { <http://example.org/x> a <http://example.org/Super> }",
                &view.query_options(),
            )
            .unwrap();
        assert!(ask.boolean);
    }

    struct CommitGuard(u64);

    impl sparkles_core::access::GuardDecision for CommitGuard {
        fn exempt(&self, snap: &Arc<sparkles_core::store::Snapshot>) -> Vec<String> {
            if snap.commit > self.0 {
                vec!["urn:guarded".into()]
            } else {
                Vec::new()
            }
        }

        fn exempt_controlled(
            &self,
            snap: &sparkles_core::access::GuardSnapshot<'_>,
            prep: &sparkles_core::access::Preparation,
        ) -> Result<sparkles_core::access::Exemptions> {
            let mut exemptions = sparkles_core::access::Exemptions::new(prep)?;
            if snap.commit() > self.0 {
                exemptions.push("urn:guarded")?;
            }
            Ok(exemptions)
        }
    }

    #[test]
    fn status_and_routing_refuse_guard_decisions_from_an_earlier_commit() {
        use sparkles_core::access::{Decider, GraphAccess, Graphs};
        use sparkles_reasoner::GraphRef;
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.load_str(
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
               @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
               GRAPH <urn:guarded> {
                 <urn:A> a owl:Class ; rdfs:subClassOf <urn:B> .
                 <urn:B> a owl:Class .
               }"#,
            crate::io::RdfFormat::TriG,
        )
        .unwrap();
        let inputs = Inputs {
            data_graphs: vec![GraphRef::Default, GraphRef::Named("urn:guarded".into())],
            ..Default::default()
        };
        let setting = QuerySetting {
            default: Some("demand".into()),
            profile: Some("auto".into()),
            inputs: Some(serde_json::to_value(&inputs).unwrap()),
            ..Default::default()
        };
        ds.set_query_reasoning(Some(setting.clone())).unwrap();
        let a = ds.snapshot();
        let policy = Arc::new(GraphAccess::graphs(
            Graphs::All.guarded_by("urn:guarded", Decider(Arc::new(CommitGuard(a.commit)))),
            Graphs::none(),
        ));
        let opts = |graphs| crate::sparql::QueryOptions {
            graphs: Some(graphs),
            ..Default::default()
        };
        let stale = opts(policy.bound(&a));
        assert_eq!(
            ds.query_routing_status(&stale).unwrap().unwrap()["resolvedProfile"],
            "rdfs-simple"
        );
        ds.load_str("<urn:x> <urn:p> <urn:y> .", crate::io::RdfFormat::Turtle)
            .unwrap();
        let b = ds.snapshot();
        let fresh = opts(policy.bound(&b));
        let undecided = opts(policy.clone());
        let mismatch = |e: Error| {
            assert!(
                e.to_string().contains("bound to a different snapshot"),
                "{e}"
            )
        };
        mismatch(ds.query_routing_status(&stale).unwrap_err());
        mismatch(ds.owl_ql_status(&stale).unwrap_err());
        let status = ds.query_routing_status(&undecided).unwrap().unwrap();
        assert_eq!(status["resolvedProfile"], "owl-ql");
        assert_eq!(status, ds.query_routing_status(&fresh).unwrap().unwrap());
        let ql = ds.owl_ql_status(&undecided).unwrap().unwrap();
        assert_eq!(ql["checkedAt"], b.commit);
        assert_eq!(ql, ds.owl_ql_status(&fresh).unwrap().unwrap());
        let provider = AutoProfileProvider::new(
            ds.clone(),
            inputs,
            Extras::default(),
            false,
            false,
            None,
            None,
            None,
        );
        let mut req = SessionRequest {
            snap: b,
            readable: stale.graphs.clone(),
            stop: Arc::new(|| Ok(())),
            max_memory: None,
            memory_parent: None,
            no_cache: false,
        };
        mismatch(provider.resolve(&req).unwrap_err());
        req.readable = Some(policy);
        assert_eq!(
            provider.resolve(&req).unwrap().resolved_profile,
            Profile::OwlQl
        );
        ds.set_query_reasoning(Some(QuerySetting {
            profile: Some("owl-ql".into()),
            ..setting
        }))
        .unwrap();
        mismatch(ds.owl_ql_status(&stale).unwrap_err());
        assert_eq!(
            ds.owl_ql_status(&undecided).unwrap(),
            ds.owl_ql_status(&fresh).unwrap()
        );
    }

    fn same_as_policy() -> Arc<crate::access::GraphAccess> {
        use crate::access::triples::{Caller, Limits, Protection, Rule, TripleRules};
        use crate::access::{GraphAccess, Graphs};

        Arc::new(GraphAccess::with_triples(
            Graphs::All,
            Graphs::All,
            TripleRules {
                rules: vec![Rule {
                    protection: Arc::new(Protection {
                        name: "hide-same-as".into(),
                        predicates: Some(vec!["http://www.w3.org/2002/07/owl#sameAs".into()]),
                        classes: None,
                        subclasses: false,
                        graphs: None,
                        pattern: None,
                        prefixes: Default::default(),
                        hide_inferences: false,
                    }),
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: Caller::default(),
                limits: Limits::default(),
            },
        ))
    }

    fn restricted_read() -> (Dataset, SessionRequest, Arc<crate::sparql::pool::QueryPool>) {
        let ds = Dataset::memory();
        ds.load_str(
            "<urn:a> <http://www.w3.org/2002/07/owl#sameAs> <urn:b> .",
            crate::io::RdfFormat::Turtle,
        )
        .unwrap();
        let pool = crate::sparql::pool::QueryPool::new(64 << 20);
        let req = SessionRequest {
            snap: ds.snapshot(),
            readable: Some(same_as_policy()),
            stop: Arc::new(|| Ok(())),
            max_memory: Some(32 << 20),
            memory_parent: Some(pool.work_parent()),
            no_cache: true,
        };
        (ds, req, pool)
    }

    #[test]
    fn legacy_guard_requires_an_existing_binding_and_never_retries() {
        use sparkles_core::access::{Decider, GraphAccess, Graphs, GuardDecision};
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Legacy(AtomicUsize);
        impl GuardDecision for Legacy {
            fn exempt(&self, _: &Arc<sparkles_core::store::Snapshot>) -> Vec<String> {
                self.0.fetch_add(1, Ordering::Relaxed);
                vec!["urn:guarded".to_owned()]
            }
        }
        let (_ds, mut req, pool) = restricted_read();
        let provider = Arc::new(Legacy(AtomicUsize::new(0)));
        let policy = Arc::new(GraphAccess::graphs(
            Graphs::All.guarded_by("urn:guarded", Decider(provider.clone())),
            Graphs::none(),
        ));
        req.readable = Some(policy.clone());
        assert!(matches!(
            req.prepare_read_only(),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(provider.0.load(Ordering::Relaxed), 0);
        req.readable = Some(policy.bound(&req.snap));
        assert_eq!(provider.0.load(Ordering::Relaxed), 1);
        let read = req.prepare_read_only().unwrap();
        assert!(
            read.readable
                .as_ref()
                .unwrap()
                .allows_named_iri("urn:guarded")
        );
        assert_eq!(provider.0.load(Ordering::Relaxed), 1);
        drop(read);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn detached_session_payloads_retain_preparation_credit() {
        let (ds, input, pool) = restricted_read();
        ds.load_str("<urn:a> <urn:p> <urn:b> .", crate::io::RdfFormat::Turtle)
            .unwrap();
        let input = SessionRequest {
            snap: ds.snapshot(),
            no_cache: false,
            ..input
        };
        let baseline = pool.granted();
        let mut prepared = input.prepare_read_only().unwrap();
        let live = pool.granted();
        let policy = prepared.readable.clone().unwrap();
        let snap = prepared.snap.clone();
        let delta = snap.delta.clone();
        prepared.stop = Arc::new(|| Ok(()));
        drop(prepared);
        drop(input);
        assert!(live > baseline);
        assert_eq!(pool.granted(), live);
        assert!(policy.hides_triples());
        drop(policy);
        assert_eq!(snap.hidden_quad_count(), 1);
        assert!(pool.granted() > baseline);
        drop(snap);
        assert!(pool.granted() > baseline);
        let keys = delta
            .ins
            .iter()
            .chain(&delta.del)
            .find(|s| !s.is_empty())
            .unwrap()
            .clone();
        drop(delta);
        assert!(!keys.is_empty());
        assert!(pool.granted() > baseline);
        drop(keys);
        assert_eq!(pool.granted(), baseline);

        // A policy alone must retain its bound copies, even without a mask.
        let request = SessionRequest {
            snap: ds.snapshot(),
            readable: Some(Arc::new(crate::access::GraphAccess::graphs(
                crate::access::Graphs::Only(crate::access::GraphRule::new(["default"], &[])),
                crate::access::Graphs::none(),
            ))),
            stop: Arc::new(|| Ok(())),
            memory_parent: Some(pool.work_parent()),
            max_memory: None,
            no_cache: false,
        };
        let policy = request.prepare_read_only().unwrap().readable.unwrap();
        drop(request);
        assert!(policy.allows_default());
        assert!(pool.granted() > baseline);
        drop(policy);
        assert_eq!(pool.granted(), baseline);
    }

    #[test]
    fn prepared_read_keeps_credit_until_selected_session_drops() {
        let (ds, input, pool) = restricted_read();
        let provider = AutoProfileProvider::new(
            ds,
            Inputs::default(),
            Extras::default(),
            false,
            false,
            None,
            None,
            None,
        );
        let baseline = pool.granted();
        let prepared = provider.prepare(&input).unwrap();
        assert!(prepared.snap.has_mask());
        assert!(prepared.no_cache);
        assert!(prepared.readable.is_some());
        let charged = pool.granted() - baseline;
        assert!(charged > 0);
        assert_eq!(
            prepared.max_memory,
            Some(input.max_memory.unwrap() - charged)
        );
        drop(input);
        assert_eq!(pool.granted(), baseline + charged);

        let route = provider.resolve_prepared(&prepared).unwrap();
        assert_eq!(route.resolved_profile, Profile::RdfsSimple);
        let selected = provider.reasoner_for(&route.resolved_profile).unwrap();
        assert_eq!(pool.granted(), baseline + charged);
        // The session also reserves work bytes, so its balance alone cannot
        // establish that it kept the prepared view alive.
        let stop = Arc::downgrade(&prepared.stop);
        let session = selected.start_read(prepared).unwrap();
        assert!(stop.upgrade().is_some());
        assert!(pool.granted() >= baseline + charged);
        drop(session);
        assert!(stop.upgrade().is_none());
        assert_eq!(pool.granted(), baseline);
    }

    #[test]
    fn prepared_read_stop_forwards_late_reasoning_budget_error() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let (_ds, mut input, pool) = restricted_read();
        let expired = Arc::new(AtomicBool::new(false));
        let flag = expired.clone();
        input.stop = Arc::new(move || {
            if flag.load(Ordering::Relaxed) {
                return Err(Error::Component(Box::new(ComponentError::new(
                    "reasoner",
                    sparkles_reasoner::query::BUDGET_CODE,
                    "derivation deadline elapsed",
                ))));
            }
            Ok(())
        });
        let baseline = pool.granted();
        let prepared = input.prepare_read_only().unwrap();
        let live = pool.granted();
        assert!(live > baseline);
        let stop = prepared.stop.clone();
        drop(prepared);
        drop(input);
        assert_eq!(pool.granted(), live);
        stop().unwrap();
        expired.store(true, Ordering::Relaxed);
        assert!(matches!(
            stop(),
            Err(Error::Component(e))
                if e.component == "reasoner"
                    && e.code == sparkles_reasoner::query::BUDGET_CODE
                    && e.message == "derivation deadline elapsed"
        ));
        assert_eq!(pool.granted(), live);
        drop(stop);
        assert_eq!(pool.granted(), baseline);
    }

    #[test]
    fn access_control_isolates_routing_status_and_route_cache() {
        use crate::access::{GraphAccess, GraphRule, Graphs};
        use sparkles_core::sparql::reasoning::SessionRequest;
        use sparkles_reasoner::{GraphRef, Inputs};

        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();

        // Default graph has only rdfs-simple schema; named graph <http://example.org/secret>
        // holds an OWL schema triple (TransitiveProperty -> owl-rl).
        ds.load_str(
            r#"
            @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
            @prefix ex: <http://example.org/> .
            ex:Child rdfs:subClassOf ex:Parent .
            ex:x a ex:Child .
            "#,
            crate::io::RdfFormat::Turtle,
        )
        .unwrap();
        ds.load_str(
            r#"
            @prefix owl: <http://www.w3.org/2002/07/owl#> .
            @prefix ex: <http://example.org/> .
            GRAPH <http://example.org/secret> {
                ex:partOf a owl:TransitiveProperty .
            }
            "#,
            crate::io::RdfFormat::TriG,
        )
        .unwrap();

        let inputs = Inputs {
            data_graphs: vec![
                GraphRef::Default,
                GraphRef::Named("http://example.org/secret".into()),
            ],
            ..Default::default()
        };
        ds.set_query_reasoning(Some(QuerySetting {
            default: Some("demand".into()),
            profile: Some("auto".into()),
            inputs: Some(serde_json::to_value(&inputs).unwrap()),
            ..Default::default()
        }))
        .unwrap();

        // 1. Unrestricted status sees the secret graph's OWL schema -> owl-rl.
        let unrestricted_status = ds
            .query_routing_status(&crate::sparql::QueryOptions::default())
            .unwrap()
            .unwrap();
        assert_eq!(unrestricted_status["resolvedProfile"], "owl-rl");
        assert_eq!(unrestricted_status["accessScope"], "all");

        // 2. Graph-restricted caller (default graph only) sees only rdfs-simple.
        let default_only = Arc::new(GraphAccess {
            read: Graphs::Only(GraphRule {
                default_graph: true,
                ..Default::default()
            }),
            write: Graphs::none(),
            triples: None,
            views: Default::default(),
        });
        let restricted_opts = crate::sparql::QueryOptions {
            graphs: Some(default_only.clone()),
            ..Default::default()
        };
        let restricted_status = ds.query_routing_status(&restricted_opts).unwrap().unwrap();
        assert_eq!(restricted_status["resolvedProfile"], "rdfs-simple");
        assert_eq!(restricted_status["accessScope"], "restricted");

        // 3. Shared AutoProfileProvider cache must isolate unrestricted vs restricted callers
        //    and never let a restricted caller read or poison the unrestricted cache.
        let provider = AutoProfileProvider::new(
            ds.clone(),
            inputs.clone(),
            Extras::default(),
            false,
            false,
            None,
            None,
            None,
        );
        let mk_req = |snap: Arc<sparkles_core::store::Snapshot>,
                      readable: Option<Arc<GraphAccess>>,
                      no_cache: bool| SessionRequest {
            snap,
            readable,
            stop: Arc::new(|| Ok(())),
            max_memory: None,
            memory_parent: None,
            no_cache,
        };
        let snap = ds.snapshot();
        // Warm unrestricted cache -> owl-rl.
        let d1 = provider
            .resolve(&mk_req(snap.clone(), None, false))
            .unwrap();
        assert_eq!(d1.resolved_profile, Profile::OwlRl);
        // Restricted caller MUST NOT hit unrestricted cache -> rdfs-simple.
        let d2 = provider
            .resolve(&mk_req(snap.clone(), Some(default_only.clone()), false))
            .unwrap();
        assert_eq!(d2.resolved_profile, Profile::RdfsSimple);
        // Unrestricted caller afterwards MUST NOT be poisoned -> still owl-rl.
        let d3 = provider
            .resolve(&mk_req(snap.clone(), None, false))
            .unwrap();
        assert_eq!(d3.resolved_profile, Profile::OwlRl);

        // 4. Triple-level access mask (with hide_inferences: false so reads_all() is still true!)
        //    hiding an OWL predicate in the default graph MUST mask the snapshot in both
        //    query_routing_status and AutoProfileProvider::resolve and bypass the cache.
        let dir2 = tempfile::tempdir().unwrap();
        let ds2 = Dataset::open(dir2.path()).unwrap();
        ds2.load_str(
            r#"
            @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
            @prefix owl: <http://www.w3.org/2002/07/owl#> .
            @prefix ex: <http://example.org/> .
            ex:Child rdfs:subClassOf ex:Parent .
            ex:a owl:sameAs ex:b .
            "#,
            crate::io::RdfFormat::Turtle,
        )
        .unwrap();
        ds2.set_query_reasoning(Some(QuerySetting {
            default: Some("demand".into()),
            profile: Some("auto".into()),
            ..Default::default()
        }))
        .unwrap();
        let hide_same_as = same_as_policy();
        assert!(hide_same_as.reads_all());
        assert!(!hide_same_as.reads_everything());

        let status_unmasked = ds2
            .query_routing_status(&crate::sparql::QueryOptions::default())
            .unwrap()
            .unwrap();
        assert_eq!(status_unmasked["resolvedProfile"], "owl-rl");
        assert_eq!(status_unmasked["accessScope"], "all");

        let status_masked = ds2
            .query_routing_status(&crate::sparql::QueryOptions {
                graphs: Some(hide_same_as.clone()),
                ..Default::default()
            })
            .unwrap()
            .unwrap();
        assert_eq!(status_masked["resolvedProfile"], "rdfs-simple");
        assert_eq!(status_masked["accessScope"], "restricted");

        // Shared provider with triple-masked caller must neither read nor poison unrestricted cache.
        let provider2 = AutoProfileProvider::new(
            ds2.clone(),
            Inputs::default(),
            Extras::default(),
            false,
            false,
            None,
            None,
            None,
        );
        let snap2 = ds2.snapshot();
        // Warm unrestricted cache.
        assert_eq!(
            provider2
                .resolve(&mk_req(snap2.clone(), None, false))
                .unwrap()
                .resolved_profile,
            Profile::OwlRl
        );
        // Masked snapshot passed with readable: None (as when reads_all() was true) MUST bypass cache.
        let masked_snap2 = hide_same_as.masked(&snap2).unwrap();
        assert!(masked_snap2.has_mask());
        assert_eq!(
            provider2
                .resolve(&mk_req(masked_snap2.clone(), None, false))
                .unwrap()
                .resolved_profile,
            Profile::RdfsSimple
        );
        // Unmasked snapshot with readable: Some(hide_same_as) MUST mask internally and bypass cache.
        assert_eq!(
            provider2
                .resolve(&mk_req(snap2.clone(), Some(hide_same_as.clone()), false))
                .unwrap()
                .resolved_profile,
            Profile::RdfsSimple
        );
        // Core decides guards on the original snapshot before applying a mask.
        let guarded = Arc::new(GraphAccess {
            read: Graphs::All.guarded_by(
                "urn:guarded",
                sparkles_core::access::Decider(Arc::new(CommitGuard(0))),
            ),
            write: Graphs::none(),
            triples: hide_same_as.triples.clone(),
            views: Default::default(),
        });
        let bound = guarded.bound(&snap2);
        let masked = bound.masked(&snap2).unwrap();
        let paired = mk_req(masked, Some(bound), false);
        assert_eq!(
            provider2.resolve(&paired).unwrap().resolved_profile,
            Profile::RdfsSimple
        );

        // Cancel from inside permission preparation. No routing work runs here.
        let mut interrupted = mk_req(snap2.clone(), Some(hide_same_as.clone()), true);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        interrupted.stop = Arc::new(move || {
            if calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 16 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(
            interrupted.prepare_read_only(),
            Err(Error::Cancelled)
        ));

        // A warmed entry can answer under a limit that refuses every cold route.
        let mut tiny = mk_req(snap2.clone(), None, false);
        tiny.max_memory = Some(1);
        assert_eq!(
            provider2.resolve(&tiny).unwrap().resolved_profile,
            Profile::OwlRl
        );
        tiny.no_cache = true;
        assert!(provider2.resolve(&tiny).is_err());
        tiny.no_cache = false;
        tiny.snap = masked_snap2.clone();
        assert!(provider2.resolve(&tiny).is_err());
        let mut uncacheable = (*snap2).clone();
        uncacheable.cacheable = false;
        tiny.snap = Arc::new(uncacheable);
        assert!(provider2.resolve(&tiny).is_err());
        // Unrestricted cache entry remains intact and unpoisoned.
        assert_eq!(
            provider2
                .resolve(&mk_req(snap2.clone(), None, false))
                .unwrap()
                .resolved_profile,
            Profile::OwlRl
        );
        // Non-cacheable snapshot and no_cache=true also bypass cache cleanly.
        let mut uncacheable_snap = (*snap2).clone();
        uncacheable_snap.cacheable = false;
        assert_eq!(
            provider2
                .resolve(&mk_req(Arc::new(uncacheable_snap), None, false))
                .unwrap()
                .resolved_profile,
            Profile::OwlRl
        );
        assert_eq!(
            provider2
                .resolve(&mk_req(snap2, None, true))
                .unwrap()
                .resolved_profile,
            Profile::OwlRl
        );

        // Identical exemptions can produce the same mask key on a later
        // commit. Only guards bound to the actual source remain valid.
        ds2.load_str("<urn:c> <urn:p> <urn:d> .", crate::io::RdfFormat::Turtle)
            .unwrap();
        let later = ds2.snapshot();
        let valid = guarded.bound(&later);
        let mask = valid.masked(&later).unwrap();
        let mismatched = mk_req(mask.clone(), paired.readable, false);
        let error = provider2.resolve(&mismatched).unwrap_err();
        assert!(
            error.to_string().contains("bound to a different snapshot"),
            "{error}"
        );
        assert_eq!(
            provider2
                .resolve(&mk_req(mask, Some(valid), false))
                .unwrap()
                .resolved_profile,
            Profile::RdfsSimple
        );
    }

    #[test]
    fn materialized_fast_path_propagates_outside_rl_disclosure_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        // RHS union `A ⊑ B ⊔ C` is outside both QL and RL -> Row 2 resolves to owl-rl with warning.
        ds.load_str(
            r#"
            @prefix owl: <http://www.w3.org/2002/07/owl#> .
            @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
            @prefix ex: <http://example.org/> .
            ex:A a owl:Class ; rdfs:subClassOf [ a owl:Class ; owl:unionOf ( ex:B ex:C ) ] ; rdfs:subClassOf ex:Super .
            ex:B a owl:Class .
            ex:C a owl:Class .
            ex:Super a owl:Class .
            ex:x a ex:A .
            "#,
            crate::io::RdfFormat::Turtle,
        )
        .unwrap();

        let mat = ds
            .reasoning()
            .run(&ReasonRequest {
                profile_request: Some(ProfileRequest::Auto),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(mat.record.profile, "owl-rl");
        assert_eq!(mat.record.outside_rl_axioms, Some(1));

        ds.set_query_reasoning(Some(QuerySetting {
            default: Some("auto".into()),
            profile: Some("auto".into()),
            ..Default::default()
        }))
        .unwrap();

        // Execute on the materialized fast path (fresh matching owl-rl materialization, default=auto).
        let view = ds.inference_view(ds.default_reasoning_mode()).unwrap();
        let res = ds
            .query_with(
                "ASK { <http://example.org/x> a <http://example.org/Super> }",
                &view.query_options(),
            )
            .unwrap();
        assert!(res.boolean);
        assert!(
            res.plan()
                .warnings
                .iter()
                .any(|w| w.message.contains("outside OWL 2 RL")),
            "expected outside-RL disclosure warning on materialized fast path, got: {:?}",
            res.plan().warnings
        );
        assert_eq!(res.read_warning(), None);

        // The limited automatic-profile provider must forward both kinds of
        // metadata without resolving the profile again for the header.
        let mut record = mat.record;
        record.commit = None;
        ds.state().set_reasoning(Some(record)).unwrap();
        ds.set_query_reasoning(Some(QuerySetting {
            default: Some("auto".into()),
            profile: Some("auto".into()),
            stale: Some("allow".into()),
            budget: crate::reasoning::setting::Budget {
                max_millis: Some(30_000),
                ..Default::default()
            },
            ..Default::default()
        }))
        .unwrap();
        let mut opts = ds
            .inference_view(ds.default_reasoning_mode())
            .unwrap()
            .query_options();
        opts.no_cache = true;
        let unknown = ds
            .query_with(
                "ASK { <http://example.org/x> a <http://example.org/Super> }",
                &opts,
            )
            .unwrap();
        assert!(unknown.boolean);
        assert_eq!(unknown.read_warning(), Some(ReadWarning::Unknown));
        assert!(
            unknown
                .plan()
                .warnings
                .iter()
                .any(|w| w.message.contains("outside OWL 2 RL"))
        );
    }

    #[test]
    fn stale_allow_derives_when_the_layer_was_invalidated() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.load_str("<urn:A> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> . <urn:x> a <urn:A> .",crate::io::RdfFormat::Turtle).unwrap();
        ds.set_query_reasoning(Some(QuerySetting {
            default: Some("auto".into()),
            profile: Some("rdfs-simple".into()),
            stale: Some("allow".into()),
            ..Default::default()
        }))
        .unwrap();
        ds.reasoning()
            .run(&ReasonRequest {
                storage: sparkles_reasoner::Storage::Layer,
                profile: Profile::RdfsSimple,
                ..Default::default()
            })
            .unwrap();
        assert!(ds.store().snapshot().derived_layer().is_some());
        ds.load_str("<urn:y> a <urn:A> .", crate::io::RdfFormat::Turtle)
            .unwrap();
        assert!(ds.store().snapshot().derived_layer().is_none());
        let opts = ds
            .inference_view(ds.default_reasoning_mode())
            .unwrap()
            .query_options();
        let result = ds.query_with("ASK { <urn:y> a <urn:B> }", &opts).unwrap();
        assert!(result.boolean);
        assert_eq!(result.read_warning(), None);
    }

    #[test]
    fn stale_materialization_does_not_trigger_ql_rl_fresh_preference_even_when_stale_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.load_str(
            r#"
            @prefix owl: <http://www.w3.org/2002/07/owl#> .
            @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
            @prefix ex: <http://example.org/> .
            ex:Dog a owl:Class ; rdfs:subClassOf ex:Animal .
            ex:Animal a owl:Class .
            ex:fido a ex:Dog .
            "#,
            crate::io::RdfFormat::Turtle,
        )
        .unwrap();

        ds.set_query_reasoning(Some(QuerySetting {
            default: Some("auto".into()),
            profile: Some("auto".into()),
            stale: Some("allow".into()),
            ..Default::default()
        }))
        .unwrap();

        // Materialize with auto -> fresh owl-rl.
        let mat = ds
            .reasoning()
            .run(&ReasonRequest {
                profile_request: Some(ProfileRequest::Auto),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(mat.record.profile, "owl-rl");

        // Fresh materialization: QL ∩ RL prefers owl-rl.
        let fresh_status = ds
            .query_routing_status(&crate::sparql::QueryOptions::default())
            .unwrap()
            .unwrap();
        assert_eq!(fresh_status["resolvedProfile"], "owl-rl");

        // Add a new ABox triple, making the materialization stale.
        ds.load_str(
            r#"
            @prefix ex: <http://example.org/> .
            ex:rex a ex:Dog .
            "#,
            crate::io::RdfFormat::Turtle,
        )
        .unwrap();

        // Even with stale="allow", stale materialization MUST NOT trigger the QL ∩ RL
        // fresh-materialization preference: query-time auto must route to owl-ql!
        let stale_status = ds
            .query_routing_status(&crate::sparql::QueryOptions::default())
            .unwrap()
            .unwrap();
        assert_eq!(stale_status["resolvedProfile"], "owl-ql");

        // Querying under default=auto rewrites with owl-ql and sees ex:rex a ex:Animal!
        let view = ds.inference_view(ds.default_reasoning_mode()).unwrap();
        let ask = ds
            .query_with(
                "ASK { <http://example.org/rex> a <http://example.org/Animal> }",
                &view.query_options(),
            )
            .unwrap();
        assert!(ask.boolean);
    }
}
