//! F22 private, full-recompute analyses. The C26 input hold and immutable
//! manifest belong to one run. The latest requested run and the installed
//! assessment are separate pointers in the same protected control state.
//! A failed refresh never overwrites an assessment. No raw worker output is
//! accepted and no result becomes an admitted business triple.

use super::ledger::{self, Ledger, Run, now_ms};
use super::ops::Staging;
use super::{
    Caller, Claimed, Definition, DeliveryInput, Failure, Jobs, KIND_ANALYSIS, Publication,
    Published, Submission, SubmissionFence, Submitted, canonical_json, digest_hex,
};
use crate::access::Preparation;
use crate::history::{At, HistoryOptions};
use crate::managed::OwnerKind;
use crate::store::{ChangesOptions, HoldPublication, WriteTxn};
use crate::task::Control;
use crate::{Error, Result};
use oxrdf::{GraphName, NamedNode};
use serde::{Deserialize, Serialize};
use sparkles_core::control::ControlState;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const MEMORY: u64 = 64 << 20;
const DELIVERY_VERSION: u32 = 1;
// Version 1 could only record a relative lifetime. A missing expiresMs
// did not establish that the observation graph had no pending deadline.
const MANIFEST_VERSION: u32 = 2;

/// One clock for every observation and relative deadline of this pin.
/// Queueing behind the writer cannot move the evaluation horizon.
pub(super) struct Timing {
    pub evaluated_ms: i64,
    pub observation_expiry: Option<i64>,
}

/// Version 1 never consumes inferred graphs. A count reads the entire declared
/// graph set, including absent rows. A resolution also depends on C25 lifecycle
/// and configuration changes, so it uses the whole dataset as its footprint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Executor {
    Count {
        predicate: Option<String>,
    },
    #[cfg(feature = "shacl")]
    Entities {
        selection: Box<crate::evidence::representation::Selection>,
        matching: crate::evidence::PolicyTarget,
        review: Option<crate::evidence::PolicyTarget>,
        temporal: crate::evidence::BitemporalSelection,
    },
}

/// The payload of an analysis submission. A changed plan creates a new
/// definition revision. The job's configured principal owns its results.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Plan {
    pub executor: Executor,
    #[serde(default)]
    pub automatic: bool,
    pub valid_for_ms: Option<u64>,
    pub destination: Option<String>,
}

impl Plan {
    pub(super) fn parse(value: &serde_json::Value, def: &Definition) -> Result<Self> {
        let plan: Self = serde_json::from_value(value.clone())
            .map_err(|e| Error::invalid(format!("analysis plan: {e}")))?;
        if def.graphs.iter().any(|g| {
            matches!(
                g.as_str(),
                "urn:x-arq:UnionGraph"
                    | "urn:x-arq:DefaultGraph"
                    | crate::access::triples::INFERRED_GRAPH
            )
        }) || plan
            .valid_for_ms
            .is_some_and(|n| !(1000..=i64::MAX as u64).contains(&n))
            || plan
                .destination
                .as_ref()
                .is_some_and(|d| !super::valid_name(d))
        {
            return Err(Error::invalid(
                "unsupported analysis input, deadline or destination",
            ));
        }
        match &plan.executor {
            Executor::Count { predicate } => {
                if predicate
                    .as_ref()
                    .is_some_and(|p| NamedNode::new(p.as_str()).is_err())
                {
                    return Err(Error::invalid("an analysis predicate must be an IRI"));
                }
            }
            #[cfg(feature = "shacl")]
            Executor::Entities {
                selection,
                matching,
                review,
                temporal,
            } => {
                selection.validate()?;
                temporal.validate()?;
                if !def.graphs.contains(&selection.graph)
                    || matching.expected_version.is_none()
                    || ((!selection.claims.is_empty() || !selection.any_of.is_empty())
                        && review.as_ref().and_then(|r| r.expected_version).is_none())
                    || temporal.clock_ms.is_some()
                    || plan.destination.is_some()
                {
                    return Err(Error::invalid(
                        "an entity analysis needs a declared graph, pinned policy versions and private output",
                    ));
                }
            }
        }
        Ok(plan)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum ReadFootprint {
    /// The whole of every declared graph, including absent facts.
    DeclaredGraphs,
    /// The application graph and all dependencies of the protected view.
    Dataset,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    pub profile_version: u32,
    pub run: Uuid,
    pub dataset: Uuid,
    pub branch: Uuid,
    pub commit: u64,
    pub registry_revision: u64,
    pub definition: String,
    pub job_revision: String,
    pub revision: String,
    pub principal: String,
    pub graphs: Vec<String>,
    pub footprint: ReadFootprint,
    pub submitted_seq: u64,
    pub evaluated_ms: i64,
    pub expires_ms: Option<i64>,
    pub plan: Plan,
    pub previous: Option<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Conclusion {
    Count {
        value: u64,
    },
    #[cfg(feature = "shacl")]
    Entities {
        resolution: Box<crate::evidence::representation::Resolution>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Assessment {
    pub run: Uuid,
    pub conclusion: Conclusion,
    pub checked_commit: u64,
    pub material_digest: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Freshness {
    Current,
    Stale,
    Unknown,
    Superseded,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub manifest: Manifest,
    pub assessment: Option<Assessment>,
    pub freshness: Freshness,
    pub checked_commit: u64,
    pub head: u64,
}

/// Only the registered evaluator can construct a publishable artifact.
#[derive(Clone, Debug)]
pub struct Candidate {
    manifest: Manifest,
    assessment: Arc<Assessment>,
    digest: String,
    notify: bool,
    verified: Option<(u64, Arc<[u8]>)>,
}

impl Candidate {
    pub(super) fn digest(&self) -> &str {
        &self.digest
    }

    pub(super) fn check_clock(&self) -> Result<()> {
        if needs_refresh(&self.manifest, now_ms()) {
            return Err(unverified());
        }
        Ok(())
    }
}

fn needs_refresh(m: &Manifest, now: i64) -> bool {
    // Treat old pins as stale even if their relative lifetime has not elapsed.
    // The automatic reconciler replaces them once, under the usual lease fence.
    m.profile_version == 1 || m.expires_ms.is_some_and(|deadline| now >= deadline)
}

/// A lost retention hold cannot be retried against its old generation.
/// The runtime records this reason on the terminal attempt for reconciliation.
pub const LOST_PIN: &str = "analysis-input-unverified: input hold was lost";

fn unverified() -> Error {
    Error::Conflict("analysis-input-unverified: recompute from a new pin".into())
}

pub(super) fn authorize(caller: &Caller) -> Result<()> {
    if !caller.admin || caller.read.is_some() || caller.write.is_some() {
        return Err(Error::NotPermitted(
            "analysis requires the unrestricted defining administrator".into(),
        ));
    }
    Ok(())
}

pub(super) fn owns(
    settings: &super::Settings,
    name: &str,
    principal: &str,
    caller: &Caller,
) -> bool {
    authorize(caller).is_ok()
        && principal == caller.principal.as_str()
        && settings.definitions.get(name).is_some_and(|def| {
            def.kind == KIND_ANALYSIS && def.submitters.iter().any(|p| p == principal)
        })
}

fn target(name: &str) -> Vec<u8> {
    format!("jobs/analysis/target/{name}").into_bytes()
}
fn current(name: &str) -> Vec<u8> {
    format!("jobs/analysis/current/{name}").into_bytes()
}
fn input(id: Uuid) -> Vec<u8> {
    format!("jobs/analysis/manifest/{id}").into_bytes()
}
fn result(id: Uuid) -> Vec<u8> {
    format!("jobs/analysis/result/{id}").into_bytes()
}

/// Refuse an analysis record of a kind, version or shape this build does not read.
pub(super) fn validate_record(key: &[u8], value: &[u8]) -> Result<()> {
    let is = |kind: &str| key.starts_with(format!("jobs/analysis/{kind}/").as_bytes());
    if is("target") || is("current") {
        ledger::decode::<Uuid>(key, value).map(drop)
    } else if is("manifest") {
        let id = ledger::uuid_at_end(key, b"jobs/analysis/manifest/")?;
        check_manifest(&ledger::decode(key, value)?, id)
    } else if is("result") {
        ledger::decode::<Assessment>(key, value).map(drop)
    } else {
        Err(ledger::corrupt(
            key,
            "the analysis record is of an unknown kind",
        ))
    }
}

fn read<T: serde::de::DeserializeOwned>(state: &ControlState, key: &[u8]) -> Result<Option<T>> {
    state.get(key).map(|v| ledger::decode(key, v)).transpose()
}

pub(super) fn manifest(state: &ControlState, id: Uuid) -> Result<Manifest> {
    let m: Manifest = read(state, &input(id))?.ok_or_else(unverified)?;
    check_manifest(&m, id)?;
    Ok(m)
}

/// Refuse a manifest of a profile this build does not read, or of another run than `id`.
fn check_manifest(m: &Manifest, id: Uuid) -> Result<()> {
    if !matches!(m.profile_version, 1 | MANIFEST_VERSION) || m.run != id {
        return Err(Error::Corrupt(
            "unsupported or mismatched analysis manifest".into(),
        ));
    }
    Ok(())
}

/// Keep the installed and requested revisions independently of the terminal
/// horizon. Older artifacts age out with their run families.
pub(super) fn collectible(state: &ControlState, run: &Run) -> Result<Option<Vec<Vec<u8>>>> {
    if read::<Uuid>(state, &target(&run.definition))? == Some(run.id)
        || read::<Uuid>(state, &current(&run.definition))? == Some(run.id)
    {
        return Ok(None);
    }
    Ok(Some(vec![input(run.id), result(run.id)]))
}

impl Jobs {
    /// Refuse while the newest requested run of the analysis `name` has not ended. The
    /// answer does not depend on who owns the run and does not identify it.
    pub(super) fn require_idle_analysis(&self, name: &str) -> Result<()> {
        let state = self.published()?;
        if let Some(id) = read::<Uuid>(&state, &target(name))?
            && Ledger::new(&state)
                .run_header(id)?
                .is_some_and(|r| !r.state.terminal())
        {
            return Err(Error::Conflict(format!(
                "a run of the analysis {name:?} has not ended; let it end or cancel it first"
            )));
        }
        Ok(())
    }

    pub(super) fn stage_analysis(
        &self,
        t: &mut WriteTxn<'_>,
        state: &ControlState,
        st: &Staging<'_>,
    ) -> Result<()> {
        let stamp = t.control_stamp()?;
        let store = self.ds.store();
        let name = &st.s.definition;
        let plan = Plan::parse(&st.s.payload, st.def)?;
        let timing = st.timing.as_ref().ok_or_else(unverified)?;
        let requested = read::<Uuid>(state, &target(name))?;
        if !st.durable_submitter
            || st.inputs.len() != 1
            || st.inputs[0].seq != stamp.head
            || st.inputs[0].branch_id != store.branch_id()
        {
            return Err(unverified());
        }
        // Automatic refreshes carry the exact durable timer inspected by
        // reconciliation. A client-supplied key alone is never a timer fence.
        if let Some(expected) = st.refresh {
            if !self.same_origin(expected)
                || expected.definition != *name
                || expected.job_revision != st.revision
                || expected.plan != plan
                || expected.principal != st.caller.principal.as_str()
                || requested != Some(expected.run)
                || manifest(state, expected.run)? != *expected
                || state.origin()?.is_some()
                || Ledger::new(state)
                    .recovery()?
                    .is_some_and(|r| expected.submitted_seq <= r.checkpoint_seq)
            {
                return Err(unverified());
            }
        } else if st.s.idempotency_key.starts_with("analysis-refresh/") {
            return Err(Error::invalid("reserved analysis refresh key"));
        }
        if st.predecessor.is_some_and(|p| requested != Some(p)) {
            return Err(Error::Conflict(
                "another run of the analysis was requested since the expected predecessor".into(),
            ));
        }
        if timing
            .observation_expiry
            .is_some_and(|d| d <= stamp.time_ms)
            || st.s.retry_of.is_some_and(|id| requested != Some(id))
        {
            return Err(unverified());
        }
        if let Some(id) = requested
            && Ledger::new(state)
                .run_header(id)?
                .is_none_or(|r| !r.state.terminal())
        {
            return Err(Error::Conflict(
                "an analysis generation is already pending".into(),
            ));
        }
        let m = Manifest {
            profile_version: MANIFEST_VERSION,
            run: st.run,
            dataset: self.ds.dataset_id(),
            branch: store.branch_id(),
            commit: stamp.head,
            registry_revision: self.settings()?.revision,
            definition: name.clone(),
            job_revision: st.revision.into(),
            revision: digest_hex(&canonical_json(&serde_json::json!([
                name,
                st.revision,
                plan
            ]))),
            principal: st.caller.principal.as_str().into(),
            graphs: st.def.graphs.clone(),
            footprint: match plan.executor {
                Executor::Count { .. } => ReadFootprint::DeclaredGraphs,
                #[cfg(feature = "shacl")]
                Executor::Entities { .. } => ReadFootprint::Dataset,
            },
            submitted_seq: stamp.seq,
            evaluated_ms: timing.evaluated_ms,
            expires_ms: plan
                .valid_for_ms
                .map(|ms| timing.evaluated_ms.saturating_add(ms as i64))
                .into_iter()
                .chain(timing.observation_expiry)
                .min(),
            plan,
            previous: read(state, &current(name))?,
        };
        t.control_put(&input(st.run), ledger::encode(&m))?;
        t.control_put(&target(name), ledger::encode(&st.run))
    }

    /// Submit with an implicit, store-selected main-branch pin. A repeated key
    /// returns the same run even after the head has moved.
    pub fn submit_analysis(
        &self,
        name: &str,
        plan: &Plan,
        key: &str,
        caller: &Caller,
    ) -> Result<Submitted> {
        let settings = self.settings()?;
        let def = settings
            .settings
            .definitions
            .get(name)
            .filter(|d| d.kind == KIND_ANALYSIS)
            .ok_or_else(unverified)?;
        let s = Submission::new(
            name,
            serde_json::to_value(plan).expect("plan serializes"),
            key,
        );
        self.submit_at_revision(&s, &def.revision(), caller)
    }

    /// Evaluate only the persisted plan, without trusting fields returned by a
    /// worker or keeping the writer open during the scan.
    pub fn compute_analysis(
        &self,
        claim: &Claimed,
        caller: &Caller,
        control: &Control,
    ) -> Result<Candidate> {
        authorize(caller)?;
        control.check()?;
        self.check_lease_live(claim.run, &claim.token, None, caller)?;
        let state = self.published()?;
        let m = manifest(&state, claim.run)?;
        if m.principal != caller.principal.as_str()
            || needs_refresh(&m, now_ms())
            || !self.same_origin(&m)
        {
            return Err(unverified());
        }
        let conclusion = match &m.plan.executor {
            Executor::Count { predicate } => {
                let opts = HistoryOptions {
                    cancel: Some(control.cancel.flag()),
                    deadline: control.deadline,
                };
                let (snap, _, bytes) = self.ds.store().snapshot_at_limited_bytes(
                    &At::Commit(m.commit),
                    &opts,
                    MEMORY,
                )?;
                let prep = Preparation::new(control.clone(), MEMORY)?;
                let _pin = prep.reserve(bytes)?;
                let pred = predicate
                    .as_ref()
                    .map(|p| prep.lookup_iri(&snap, p))
                    .transpose()?;
                let mut value = 0;
                for graph in &m.graphs {
                    if let Some(g) = prep.lookup_iri(&snap, graph)? {
                        prep.scan(&snap, sparkles_core::index::Perm::Gspo, &[g.0], |q| {
                            if pred.is_none_or(|p| p == Some(q[1])) {
                                value += 1;
                            }
                            Ok(true)
                        })?;
                    }
                }
                Conclusion::Count { value }
            }
            #[cfg(feature = "shacl")]
            Executor::Entities {
                selection,
                matching,
                review,
                temporal,
            } => {
                use crate::evidence::{self, ReadContractRequest, StatePin};
                let mut request = ReadContractRequest {
                    // Registry-only changes can leave the data commit fixed.
                    // A historical pin would resurrect its old policy generation.
                    pin: StatePin::head(),
                    bitemporal: *temporal,
                    control: control.clone(),
                    preparation_bytes: MEMORY,
                    ..Default::default()
                };
                request.bitemporal.clock_ms = Some(m.evaluated_ms);
                request.policies.matching_policy = Some(matching.clone());
                request.policies.review_policy = review.clone();
                let view =
                    evidence::representation::resolve(&self.ds, &self.ds, &request, selection)?;
                if view.metadata.coordinates.commit != m.commit
                    || !view.metadata.completeness.is_complete()
                    || !view.metadata.retained_evidence.authenticated
                {
                    return Err(unverified());
                }
                let resolution = view.payload;
                if resolution
                    .components
                    .iter()
                    .any(|c| c.representative.is_none())
                    || resolution.supports.iter().any(|s| {
                        s.verdict
                            .is_some_and(|v| v != evidence::TemporalVerdict::Definite)
                    })
                {
                    return Err(unverified());
                }
                Conclusion::Entities {
                    resolution: Box::new(resolution),
                }
            }
        };
        control.check()?;
        let material_digest = digest_hex(&ledger::encode(&(&m.revision, &conclusion)));
        let previous = m
            .previous
            .map(|id| read::<Assessment>(&state, &result(id)))
            .transpose()?
            .flatten();
        let notify = previous.is_none_or(|a| a.material_digest != material_digest);
        let assessment = Assessment {
            run: m.run,
            checked_commit: m.commit,
            conclusion,
            material_digest,
        };
        let encoded = ledger::encode(&assessment);
        sparkles_core::control::check_entry(&result(m.run), Some(&encoded))?;
        Ok(Candidate {
            manifest: m,
            assessment: Arc::new(assessment),
            digest: digest_hex(&encoded),
            notify,
            verified: None,
        })
    }

    fn same_origin(&self, m: &Manifest) -> bool {
        m.dataset == self.ds.dataset_id() && m.branch == self.ds.store().branch_id()
    }

    // Check a bounded contiguous prefix outside the writer. The writer
    // compares the resulting frontier with its own base before installation.
    fn frontier(&self, m: &Manifest, from: u64, head: u64) -> Freshness {
        if !self.same_origin(m) || from > head {
            return Freshness::Unknown;
        }
        if head == from {
            return Freshness::Current;
        }
        if m.footprint == ReadFootprint::Dataset {
            return Freshness::Stale;
        }
        if head - from > 128 {
            return Freshness::Unknown;
        }
        let options = ChangesOptions {
            max_commits: (head - from) as usize,
            max_quads: 4096,
            deadline: Some(Instant::now() + Duration::from_millis(250)),
            ..Default::default()
        };
        let Ok(page) = self.ds.store().changes(from, &options) else {
            return Freshness::Unknown;
        };
        let mut checked = from;
        for c in page.commits {
            if c.commit.seq != checked + 1 || !c.complete() {
                return Freshness::Unknown;
            }
            let mut count = 0;
            for (_, q) in c.iter() {
                count += 1;
                if let GraphName::NamedNode(g) = q.graph_name
                    && m.graphs.iter().any(|input| input == g.as_str())
                {
                    return Freshness::Stale;
                }
            }
            if count != c.added + c.removed {
                return Freshness::Unknown;
            }
            checked = c.commit.seq;
        }
        if checked == head {
            Freshness::Current
        } else {
            Freshness::Unknown
        }
    }

    /// Inspect an immutable revision under the original unrestricted principal.
    /// A status read proves freshness again, even before a refresh tick.
    pub fn analysis_status(&self, id: Uuid, caller: &Caller) -> Result<Option<Status>> {
        self.analysis_status_at(id, caller, now_ms())
    }

    fn analysis_status_at(&self, id: Uuid, caller: &Caller, clock: i64) -> Result<Option<Status>> {
        if authorize(caller).is_err() {
            return Ok(None);
        }
        let state = self.published()?;
        if state.get(&input(id)).is_none() {
            return Ok(None);
        }
        let m = manifest(&state, id)?;
        if m.principal != caller.principal.as_str() || !self.same_origin(&m) {
            return Ok(None);
        }
        let settings = self.settings()?;
        if !owns(&settings.settings, &m.definition, &m.principal, caller) {
            return Ok(None);
        }
        let head = self.ds.head_commit().seq;
        let a = read::<Assessment>(&state, &result(id))?;
        let mut checked = a.as_ref().map_or(m.commit, |a| a.checked_commit);
        let latest: Uuid = read(&state, &target(&m.definition))?.ok_or_else(unverified)?;
        let freshness = if a.is_some() && read::<Uuid>(&state, &current(&m.definition))? != Some(id)
        {
            Freshness::Superseded
        } else if state.origin()?.is_some()
            || Ledger::new(&state)
                .recovery()?
                .is_some_and(|r| m.submitted_seq <= r.checkpoint_seq)
        {
            Freshness::Unknown
        } else if needs_refresh(&m, clock)
            || m.registry_revision != settings.revision
            || settings.revisions.get(&m.definition) != Some(&m.job_revision)
            || manifest(&state, latest)?.revision != m.revision
        {
            Freshness::Stale
        } else if a.is_none() {
            Freshness::Unknown
        } else {
            let verdict = self.frontier(&m, checked, head);
            if verdict == Freshness::Current {
                checked = head;
            }
            verdict
        };
        Ok(Some(Status {
            manifest: m,
            assessment: a,
            freshness,
            checked_commit: checked,
            head,
        }))
    }

    /// Read the installed pointer, including a previous result left stale by
    /// an unsuccessful replacement.
    pub fn analysis(&self, name: &str, caller: &Caller) -> Result<Option<Status>> {
        let state = self.published()?;
        match read::<Uuid>(&state, &current(name))? {
            Some(id) => self.analysis_status(id, caller),
            None => Ok(None),
        }
    }

    pub fn publish_analysis(
        &self,
        claim: &Claimed,
        operation: Uuid,
        candidate: &Candidate,
        caller: &Caller,
    ) -> Result<Published> {
        self.publish_analysis_with_fence(claim, operation, candidate, caller, || Ok(()))
    }

    pub fn publish_analysis_with_fence<G>(
        &self,
        claim: &Claimed,
        operation: Uuid,
        candidate: &Candidate,
        caller: &Caller,
        authorize_now: impl Fn() -> Result<G>,
    ) -> Result<Published> {
        authorize(caller)?;
        let m = &candidate.manifest;
        if claim.run != m.run || m.principal != caller.principal.as_str() || !self.same_origin(m) {
            return Err(unverified());
        }
        let mut p = Publication::new(operation);
        let head = self.ds.head_commit().seq;
        let mut c = candidate.clone();
        if self.frontier(m, m.commit, head) == Freshness::Current {
            // Serialize the verified artifact outside the writer. The receipt
            // digest still describes the original candidate across retries.
            if head != m.commit {
                Arc::make_mut(&mut c.assessment).checked_commit = head;
            }
            c.verified = Some((head, ledger::encode(c.assessment.as_ref())));
        }
        if c.notify
            && let Some(destination) = &m.plan.destination
        {
            p.deliveries.push(DeliveryInput {
                destination: destination.clone(),
                event_type: "analysis-transition".into(),
                schema_version: DELIVERY_VERSION,
                stream: Some(m.definition.clone()),
                payload: serde_json::json!({"run": m.run, "previous":m.previous}),
            });
        }
        p.analysis = Some(Box::new(c));
        self.publish_with_delivery_fence(
            m.run,
            &claim.token,
            &p,
            caller,
            &super::DeliveryReadAccess::All,
            |_| authorize_now(),
        )
    }

    /// Compute and publish a claimed analysis within `limit`, or record why the attempt
    /// failed and return that error. `authorize_now` runs right before the publication
    /// commits. An error of the call itself means that the attempt's end was not recorded.
    pub fn evaluate_analysis_with_fence<G>(
        &self,
        claim: &Claimed,
        caller: &Caller,
        limit: Duration,
        authorize_now: impl Fn() -> Result<G>,
    ) -> Result<Option<Error>> {
        let mut control = Control::none();
        control.deadline = Some(Instant::now() + limit);
        let Err(error) = self
            .compute_analysis(claim, caller, &control)
            .and_then(|candidate| {
                self.publish_analysis_with_fence(
                    claim,
                    Uuid::new_v4(),
                    &candidate,
                    caller,
                    authorize_now,
                )
            })
        else {
            return Ok(None);
        };
        // A committed operation survives a lost acknowledgement. The
        // now-fenced attempt cannot fail or overwrite that publication.
        let failure = Failure {
            transient: matches!(
                error,
                Error::WriterBusy | Error::Cancelled | Error::Timeout | Error::Io(_)
            ),
            reason: match &error {
                Error::Conflict(message) if message == LOST_PIN => LOST_PIN,
                _ => "analysis recomputation or publication refused",
            }
            .into(),
            retry_after_ms: None,
        };
        self.fail(claim.run, &claim.token, &failure, None, caller)?;
        Ok(Some(error))
    }

    pub(super) fn stage_assessment(
        &self,
        t: &mut WriteTxn<'_>,
        state: &ControlState,
        run: &Run,
        c: &Candidate,
    ) -> Result<HoldPublication> {
        let m = &c.manifest;
        let stamp = t.control_stamp()?;
        let (verified, bytes) = c.verified.as_ref().ok_or_else(unverified)?;
        if *verified != stamp.head
            || m.run != run.id
            || !self.same_origin(m)
            || m.job_revision != run.revision
            || m.registry_revision != self.settings()?.revision
            || m.principal != run.principal.as_str()
            || manifest(state, run.id)? != *m
            || read::<Uuid>(state, &target(&m.definition))? != Some(run.id)
            || read::<Uuid>(state, &current(&m.definition))? != m.previous
            || state.get(&result(run.id)).is_some()
            || Ledger::new(state)
                .recovery()?
                .is_some_and(|r| m.submitted_seq <= r.checkpoint_seq)
        {
            return Err(unverified());
        }
        let hold = self
            .ds
            .store()
            .hold_publication(OwnerKind::Jobs, run.id, &run.inputs)
            .map_err(|_| Error::Conflict(LOST_PIN.into()))?;
        t.control_put(&result(run.id), bytes.clone())?;
        t.control_put(&current(&m.definition), ledger::encode(&run.id))?;
        Ok(hold)
    }
}

impl Jobs {
    /// Cheap dispatch probe. No settings parse, history scan or writer on
    /// datasets with no analysis submissions.
    pub fn has_analyses(&self) -> bool {
        self.ds
            .store()
            .control_state()
            .is_some_and(|s| s.prefix(b"jobs/analysis/target/").next().is_some())
    }

    /// Reconcile one durable target. The immutable manifest supplies both the
    /// last examined frontier and the expiry timer. A newer request coalesces
    /// intervening changes. Its run ID fences a late timer from the old revision.
    pub fn reconcile_analysis(&self, name: &str, caller: &Caller) -> Result<Option<Submitted>> {
        self.reconcile_analysis_with_fence(name, caller, || Ok(()))
    }

    /// Recheck the live dataset authority at admission, after waiting for
    /// the writer. Claim and publication independently fence the worker lease.
    pub fn reconcile_analysis_with_fence<G>(
        &self,
        name: &str,
        caller: &Caller,
        authorize_now: impl FnOnce() -> Result<G>,
    ) -> Result<Option<Submitted>> {
        let clock = now_ms();
        authorize(caller)?;
        let state = self.published()?;
        let Some(id) = read::<Uuid>(&state, &target(name))? else {
            return Ok(None);
        };
        let mut ledger = Ledger::new(&state);
        let run = ledger.run_header(id)?.ok_or_else(unverified)?;
        if state.origin()?.is_some()
            || ledger
                .recovery()?
                .is_some_and(|r| run.submitted_seq <= r.checkpoint_seq)
        {
            return Ok(None);
        }
        if !run.state.terminal()
            || run.state == super::State::Cancelled
            || run.principal != caller.principal
        {
            return Ok(None);
        }
        let Some(status) = self.analysis_status_at(id, caller, clock)? else {
            return Ok(None);
        };
        let m = status.manifest;
        let settings = self.settings()?;
        if !settings.settings.enabled || settings.revisions.get(name) != Some(&m.job_revision) {
            // A replacement configuration needs its own explicit plan.
            return Ok(None);
        }
        if !m.plan.automatic
            || status.freshness == Freshness::Current
            || (run.state == super::State::Failed
                && run.reason.as_deref() != Some(LOST_PIN)
                && status.head == m.commit
                && settings.revision == m.registry_revision
                && !needs_refresh(&m, clock))
        {
            return Ok(None);
        }
        let request = Submission::new(
            name,
            serde_json::to_value(&m.plan).expect("plan serializes"),
            &format!("analysis-refresh/{id}"),
        );
        self.submit_checked(
            &request,
            caller,
            true,
            &SubmissionFence {
                revision: Some(m.job_revision.clone()),
                ..Default::default()
            },
            Some(&m),
            authorize_now,
        )
        .map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_requires_physical_named_graphs() {
        let plan = serde_json::json!({"executor": {"kind":"count"}});
        for graph in [
            "urn:x-arq:UnionGraph",
            "urn:x-arq:DefaultGraph",
            crate::access::triples::INFERRED_GRAPH,
        ] {
            let def = Definition::analysis("urn:owner".into(), vec!["urn:g".into(), graph.into()]);
            assert!(Plan::parse(&plan, &def).is_err(), "{graph}");
        }
        let def = Definition::analysis("urn:owner".into(), vec!["urn:g".into()]);
        Plan::parse(&plan, &def).unwrap();
    }
}
