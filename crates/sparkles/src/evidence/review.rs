//! Review decisions, accepted projections and withdrawals (spec C25 §5 and §6).
//!
//! [`review`] appends immutable decisions about exact claim and assessment revisions
//! under one named review policy. An acceptance of a positive claim that the policy
//! admits records an acceptance support in the policy's supports graph and projects the
//! claim's proposition into the policy's output graph. [`withdraw`] records that claim
//! occurrences are withdrawn. Neither edits a record in place.
//!
//! A support is live while its decision is current, which means no authenticated
//! decision supersedes it, and its claim has no authenticated withdrawal. A projected
//! triple stays in the output graph while one live support owns it, so two occurrences
//! of one proposition each own one support, and withdrawing or reversing one of them
//! leaves the triple to the other.
//!
//! Every read of an operation happens at one head: the head must be the expected one
//! before the reads start, and the branch writer refuses the commit unless that head is
//! still its base, so the reads and the commit see the same state. The operation is one
//! commit of the evidence owner, made as [`super::propose`] makes it, with the caller's
//! authority checked right before publication. A review or withdrawal records no new
//! stored-fact reference, so it takes no source hold.

use super::propose::{
    AuthorityFence, READS_BYTES, check_authority, managed, publish_hook, settings_of,
};
use super::resolve::{RecordRequest, Resolution, unavailable};
use crate::access::GraphAccess;
use crate::managed::{ManagedErrorKind, ManagedWrite, OwnerKind};
use crate::task::Control;
use crate::{Catalog, Dataset, Error, Result};
use oxrdf::{GraphName, NamedNode, NamedOrBlankNode, Quad, Term, Triple};
use sparkles_core::evidence::review::{
    self as rv, Batch, DecisionInput, Disposition, MAX_DECISIONS, MAX_EVIDENCE, ProjectionNonces,
    WithdrawalInput,
};
use sparkles_core::evidence::write::{Reads, Stamp, operation_id, operation_iri};
use sparkles_core::evidence::{
    BlankAnchor, ClaimKind, ConflictMode, GraphIdentity, Policy, RecordKind, Settings,
    StoredFactRef,
};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use uuid::Uuid;

pub use sparkles_core::evidence::review::{POLICY_PREFIX, policy_iri};

#[path = "claims.rs"]
pub mod claims;
#[path = "dependents.rs"]
pub mod dependents;
#[path = "history.rs"]
pub(crate) mod history;
#[path = "legacy_replay.rs"]
mod legacy_replay;
use legacy_replay::LegacyPublisher;

#[path = "identity.rs"]
pub mod identity;

const EV: &str = "urn:x-sparkles:evidence:";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const RDF_REIFIES: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies";
const PROV_WAS_REVISION_OF: &str = "http://www.w3.org/ns/prov#wasRevisionOf";
const PROV_WAS_GENERATED_BY: &str = "http://www.w3.org/ns/prov#wasGeneratedBy";
const PROV_USED: &str = "http://www.w3.org/ns/prov#used";

fn ev(local: &str) -> String {
    format!("{EV}{local}")
}

fn conflict_mode_iri(mode: ConflictMode) -> String {
    ev(match mode {
        ConflictMode::Refuse => "Refuse",
        ConflictMode::AdmitLabelled => "AdmitLabelled",
    })
}

/// What a review or withdrawal shares with a proposal: the caller and the commit.
#[derive(Clone)]
pub struct Options {
    /// The authenticated principal, the reviewer or withdrawer of record.
    pub principal: NamedNode,
    /// Makes a retry with the same payload return the first receipt.
    pub idempotency_key: Option<String>,
    /// Publish only while this commit is the branch head. A review requires it.
    pub if_head: Option<u64>,
    /// Check and preview the write without committing it.
    pub dry_run: bool,
    pub message: Option<Arc<str>>,
    pub author: Option<Arc<str>>,
    /// What the caller may write on the branch, `None` for every graph.
    pub write: Option<Arc<GraphAccess>>,
    /// The caller's authority, checked right before publication.
    pub authority: Option<Arc<dyn AuthorityFence>>,
}

impl Options {
    pub fn new(principal: NamedNode) -> Options {
        Options {
            principal,
            idempotency_key: None,
            if_head: None,
            dry_run: false,
            message: None,
            author: None,
            write: None,
            authority: None,
        }
    }
}

/// A projected triple added to or removed from an output graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionChange {
    pub output: NamedNode,
    pub triple: Triple,
}

/// The identities an operation changed, for consumers that track dependent results.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changed {
    /// Supports this operation recorded.
    pub supports_added: Vec<NamedNode>,
    /// Supports that stopped being live because a decision was superseded or a claim
    /// withdrawn.
    pub supports_ended: Vec<NamedNode>,
    /// Triples projected into an output graph.
    pub inserted: Vec<ProjectionChange>,
    /// Triples removed from an output graph because no live support owns them, or
    /// because a resolution map no longer maps an entity so.
    pub removed: Vec<ProjectionChange>,
    /// The new revision of a resolution map, when a review of identity proposals
    /// changed which decisions the map follows.
    pub map: Option<MapChange>,
}

impl Changed {
    /// The record identities whose dependents may need review: the supports that
    /// ended, and for a new map revision the revision it follows and the decisions
    /// whose effect ended. Claims an operation withdrew and decisions it superseded are
    /// named in its own result. The result is sorted and has no duplicates, ready for
    /// [`dependents::dependents`].
    pub fn identities(&self) -> Vec<NamedNode> {
        let mut out: BTreeSet<NamedNode> = self.supports_ended.iter().cloned().collect();
        if let Some(map) = &self.map {
            out.extend(map.previous.iter().cloned());
            out.extend(map.decisions_ended.iter().cloned());
        }
        out.into_iter().collect()
    }
}

/// A new revision of a matching policy's resolution map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapChange {
    pub policy: NamedNode,
    pub revision: NamedNode,
    /// The revision's number, from 1.
    pub number: u64,
    /// The revision it follows, whose consumers may need review.
    pub previous: Option<NamedNode>,
    /// The accepted decisions that became effective.
    pub decisions_added: Vec<NamedNode>,
    /// The accepted decisions whose effect ended.
    pub decisions_ended: Vec<NamedNode>,
    /// The entities whose selected entity changed, sorted.
    pub entities: Vec<NamedNode>,
}

/// One recorded decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decided {
    pub key: String,
    pub iri: NamedNode,
    pub target: NamedNode,
    pub disposition: Disposition,
    pub supersedes: Option<NamedNode>,
    /// The acceptance support the decision recorded, when it projected its claim.
    pub support: Option<NamedNode>,
    /// Why an acceptance did not project, `None` when it projected or is no acceptance.
    pub not_projected: Option<&'static str>,
    /// The contrary links and claims an `admitLabelled` policy admitted it against.
    pub conflicts: Vec<NamedNode>,
}

/// The outcome of [`review`].
#[derive(Debug)]
pub struct Reviewed {
    pub operation: NamedNode,
    pub committed: bool,
    pub replayed: bool,
    pub commit: u64,
    pub branch: Uuid,
    pub decisions: Vec<Decided>,
    /// What changed. A replay reports nothing here.
    pub changed: Changed,
    /// The resolution map revision the operation published, also for a replay.
    pub map_revision: Option<NamedNode>,
    pub preview: Option<Box<crate::preview::Preview>>,
}

/// One withdrawal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WithdrawnClaim {
    pub key: String,
    /// The withdrawal record, `None` when the claim was already withdrawn.
    pub iri: Option<NamedNode>,
    pub target: NamedNode,
    /// Whether an earlier withdrawal had already withdrawn the claim.
    pub existing: bool,
}

/// The outcome of [`withdraw`].
#[derive(Debug)]
pub struct Withdrawn {
    pub operation: NamedNode,
    pub committed: bool,
    pub replayed: bool,
    pub commit: u64,
    pub branch: Uuid,
    pub withdrawals: Vec<WithdrawnClaim>,
    pub changed: Changed,
    pub preview: Option<Box<crate::preview::Preview>>,
}

/// The outcome of [`reconcile_projection`].
#[derive(Debug)]
pub struct ReconciledProjection {
    pub operation: NamedNode,
    pub committed: bool,
    pub replayed: bool,
    pub commit: u64,
    pub branch: Uuid,
    pub policy: NamedNode,
    pub policy_version: u32,
    /// The output graph recorded in the projection record.
    pub output: NamedNode,
    /// The active projection record that carries the policy's current protections, or the
    /// projection record selected by the original operation on a replay.
    pub projection: NamedNode,
    /// The live authenticated acceptance supports vouched for under the current
    /// protections, sorted by IRI. Empty on a replay.
    pub vouched_supports: Vec<NamedNode>,
    /// What changed in the output graph. A replay reports nothing here.
    pub changed: Changed,
    pub preview: Option<Box<crate::preview::Preview>>,
}

// ------------------------------------------------------------------- reads -------

/// A graph and its current protection nonce.
type G = (NamedNode, Option<Uuid>);

/// A resolution outcome about a record the caller must be able to read answers as its
/// decision's target being unavailable, so that it discloses nothing about the record.
fn hidden(key: &str, e: Error) -> Error {
    match &e {
        Error::Managed(m)
            if matches!(
                m.code,
                "evidence-unavailable"
                    | "origin-not-reproduced"
                    | "immutable-record-conflict"
                    | "span-mismatch"
                    | "unanchored-evidence"
            ) =>
        {
            unavailable(key)
        }
        _ => e,
    }
}

fn incomplete(what: &str) -> Error {
    managed(
        ManagedErrorKind::IncompleteEvidence,
        format!("{what} exceed {MAX_EVIDENCE} records, so nothing was written"),
    )
}

/// The derived state an operation reads at its head.
struct State<'a> {
    reads: Reads<'a>,
    /// The caller's view of the head when its access hides triples.
    seen: Option<Reads<'a>>,
    /// The proposal graphs, where claims and their withdrawals are.
    claim_graphs: Vec<G>,
    /// Decisions this operation supersedes.
    superseded: BTreeSet<NamedNode>,
    /// Claims this operation withdraws.
    withdrawn: BTreeSet<NamedNode>,
}

impl State<'_> {
    fn typed(&mut self, s: &NamedNode, g: &G, kind: RecordKind) -> Result<bool> {
        Ok(self.reads.contains(
            s.as_str(),
            RDF_TYPE,
            &Term::NamedNode(NamedNode::new_unchecked(super::resolve::kind_iri(kind))),
            g.0.as_str(),
        )? && self.reads.authenticated(s.as_str(), g.0.as_str(), g.1)?)
    }

    fn subjects(&mut self, p: &str, o: &Term, g: &G, what: &str) -> Result<Vec<NamedNode>> {
        let (v, more) = self
            .reads
            .subjects_up_to(p, o, g.0.as_str(), MAX_EVIDENCE)?;
        if more {
            return Err(incomplete(what));
        }
        Ok(v)
    }

    fn subjects_held(
        &mut self,
        p: &str,
        o: &Term,
        g: &G,
        what: &str,
        held: &mut crate::access::Reservation,
    ) -> Result<Vec<NamedNode>> {
        let (v, more) = self
            .reads
            .subjects_up_to_held(p, o, g.0.as_str(), MAX_EVIDENCE, held)?;
        if more {
            return Err(incomplete(what));
        }
        Ok(v)
    }

    /// Up to [`MAX_EVIDENCE`] subjects of `?s p o` in `g`, and whether more exist. The
    /// caller resolves them in order before it reports the bound, so that a hidden
    /// record is refused before a count that includes it is reported.
    fn candidates(&mut self, p: &str, o: &Term, g: &G) -> Result<(Vec<NamedNode>, bool)> {
        self.reads.subjects_up_to(p, o, g.0.as_str(), MAX_EVIDENCE)
    }

    /// Refuse as `key`'s unavailable target unless every triple of `s` in `g` is in the
    /// caller's view, which hides none when its access has no triple protections.
    fn visible(&mut self, key: &str, s: &NamedNode, g: &NamedNode) -> Result<()> {
        if self.masked(s, g)? {
            return Err(unavailable(key));
        }
        Ok(())
    }

    /// Whether the caller's view hides a triple of `s` in `g`.
    fn masked(&mut self, s: &NamedNode, g: &NamedNode) -> Result<bool> {
        let Some(seen) = self.seen.as_mut() else {
            return Ok(false);
        };
        seen.hides_subject_in_graph(s.as_str(), g.as_str())
    }

    fn iri(&mut self, s: &NamedNode, p: &str, g: &G) -> Result<Option<NamedNode>> {
        Ok(match self.reads.single(s.as_str(), p, g.0.as_str())? {
            Some(Term::NamedNode(n)) => Some(n),
            _ => None,
        })
    }

    fn text(&mut self, s: &NamedNode, p: &str, g: &G) -> Result<Option<String>> {
        Ok(match self.reads.single(s.as_str(), p, g.0.as_str())? {
            Some(Term::Literal(l)) => Some(l.value().to_string()),
            _ => None,
        })
    }

    /// Whether an authenticated decision in `decisions` supersedes `d`, or this
    /// operation does.
    fn is_superseded(&mut self, d: &NamedNode, decisions: &G) -> Result<bool> {
        if self.superseded.contains(d) {
            return Ok(true);
        }
        for later in self.subjects(
            &ev("supersedes"),
            &Term::NamedNode(d.clone()),
            decisions,
            "decisions",
        )? {
            if self.typed(&later, decisions, RecordKind::ReviewDecision)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The current decisions of `target` under `policy` in `decisions`: authenticated
    /// decisions that nothing supersedes. A target has at most one.
    fn current(
        &mut self,
        target: &NamedNode,
        policy: &NamedNode,
        decisions: &G,
    ) -> Result<Vec<NamedNode>> {
        let mut out = Vec::new();
        for d in self.subjects(
            &ev("target"),
            &Term::NamedNode(target.clone()),
            decisions,
            "decisions",
        )? {
            if self.typed(&d, decisions, RecordKind::ReviewDecision)?
                && self.reads.contains(
                    d.as_str(),
                    &ev("reviewPolicy"),
                    &Term::NamedNode(policy.clone()),
                    decisions.0.as_str(),
                )?
                && !self.is_superseded(&d, decisions)?
            {
                out.push(d);
            }
        }
        Ok(out)
    }

    fn disposition(&mut self, d: &NamedNode, decisions: &G) -> Result<Option<Disposition>> {
        Ok(self
            .iri(d, &ev("disposition"), decisions)?
            .and_then(|i| Disposition::from_iri(i.as_str())))
    }

    /// The authenticated withdrawal of `claim` in its graph `g`, if any.
    fn withdrawal(&mut self, claim: &NamedNode, g: &G) -> Result<Option<NamedNode>> {
        for w in self.subjects(
            &ev("withdraws"),
            &Term::NamedNode(claim.clone()),
            g,
            "withdrawals",
        )? {
            if self.typed(&w, g, RecordKind::Withdrawal)? {
                return Ok(Some(w));
            }
        }
        Ok(None)
    }

    /// Whether `claim` is withdrawn in one of the proposal graphs, also by this
    /// operation.
    fn is_withdrawn(&mut self, claim: &NamedNode) -> Result<bool> {
        if self.withdrawn.contains(claim) {
            return Ok(true);
        }
        for g in self.claim_graphs.clone() {
            let g = &g;
            if self.withdrawal(claim, g)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether `claim` authenticates as an `ev:Claim` in one of the configured proposal
    /// graphs under that graph's current protection.
    fn claim_authenticated(&mut self, claim: &NamedNode) -> Result<bool> {
        for g in self.claim_graphs.clone() {
            if self.typed(claim, &g, RecordKind::Claim)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the support `s` in `p.supports` is live. Requires the supported claim
    /// itself to authenticate in a configured proposal graph under its current protection
    /// so a proposal-graph detach and re-protection cannot invalidate an earlier
    /// withdrawal and revive a withdrawn claim during ordinary writes or reconciliation.
    fn live(&mut self, s: &NamedNode, p: &PolicyGraphs) -> Result<bool> {
        if !self.typed(s, &p.supports, RecordKind::AcceptanceSupport)? {
            return Ok(false);
        }
        let Some(d) = self.iri(s, &ev("decision"), &p.supports)? else {
            return Ok(false);
        };
        if !self.typed(&d, &p.decisions, RecordKind::ReviewDecision)?
            || self.is_superseded(&d, &p.decisions)?
        {
            return Ok(false);
        }
        let Some(claim) = self.iri(s, &ev("claim"), &p.supports)? else {
            return Ok(false);
        };
        if self.withdrawn.contains(&claim) {
            return Ok(false);
        }
        if !self.claim_authenticated(&claim)? {
            return Ok(false);
        }
        Ok(!self.is_withdrawn(&claim)?)
    }

    /// The supported triple of the support `s` when it projects into `p.output`.
    fn supported(&mut self, s: &NamedNode, p: &PolicyGraphs) -> Result<Option<Triple>> {
        if !self.reads.contains(
            s.as_str(),
            &ev("output"),
            &Term::NamedNode(p.output.0.clone()),
            p.supports.0.as_str(),
        )? {
            return Ok(None);
        }
        Ok(
            match self
                .reads
                .single(s.as_str(), &ev("supportedTriple"), p.supports.0.as_str())?
            {
                Some(Term::Triple(t)) => Some(*t),
                _ => None,
            },
        )
    }

    /// The authenticated supports in `p.supports` whose `predicate` is `object`.
    fn supports_by(
        &mut self,
        predicate: &str,
        object: &NamedNode,
        p: &PolicyGraphs,
    ) -> Result<Vec<NamedNode>> {
        let mut out = Vec::new();
        for s in self.subjects(
            predicate,
            &Term::NamedNode(object.clone()),
            &p.supports,
            "supports",
        )? {
            if self.typed(&s, &p.supports, RecordKind::AcceptanceSupport)? {
                out.push(s);
            }
        }
        Ok(out)
    }

    /// Whether a live support in `p.supports` owns `triple` in `p.output`.
    fn owned(&mut self, triple: &Triple, p: &PolicyGraphs) -> Result<bool> {
        for s in self.subjects(
            &ev("supportedTriple"),
            &Term::Triple(Box::new(triple.clone())),
            &p.supports,
            "supports",
        )? {
            if self.supported(&s, p)?.as_ref() == Some(triple) && self.live(&s, p)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// A reconciliation publishes in one graph. Prefer its generating or reuse edge.
    /// A withdrawn generating edge can leave the created record's receipt intact.
    fn replay_projection(
        &mut self,
        op: &NamedNode,
        policy: &NamedNode,
        graphs: &[G],
        legacy: Option<&LegacyPublisher>,
    ) -> Result<Option<(NamedNode, G)>> {
        let receipt = ev("availabilityReceipt");
        let mut linked = None;
        for predicate in [PROV_WAS_GENERATED_BY, PROV_USED, &receipt] {
            if predicate == receipt && linked.is_some() {
                break;
            }
            for g in graphs {
                let mut held = self.reads.preparation().reserve(0)?;
                let candidates = if predicate == PROV_USED {
                    if let Some(publisher) = legacy {
                        publisher.used.iter().cloned().collect()
                    } else {
                        let (mut targets, more) = self.reads.objects_up_to_held(
                            op.as_str(),
                            predicate,
                            g.0.as_str(),
                            1,
                            &mut held,
                        )?;
                        if more {
                            return Err(ambiguous_legacy_replay());
                        }
                        match targets.pop() {
                            Some(Term::NamedNode(r)) => vec![r],
                            _ => Vec::new(),
                        }
                    }
                } else {
                    self.subjects_held(
                        predicate,
                        &Term::NamedNode(op.clone()),
                        g,
                        "projections",
                        &mut held,
                    )?
                };
                for r in candidates {
                    if let Some(publisher) = legacy {
                        if !self.legacy_projection_matches(&r, policy, publisher, predicate, op)? {
                            continue;
                        }
                    } else if !self.typed(&r, g, RecordKind::Projection)?
                        || self.iri(&r, &ev("reviewPolicy"), g)?.as_ref() != Some(policy)
                        || (predicate == PROV_WAS_GENERATED_BY
                            && self.reads.receipt_of(&r, &g.0)?.as_ref() != Some(op))
                    {
                        continue;
                    }
                    if linked
                        .as_ref()
                        .is_some_and(|(prior, graph)| prior != &r || graph != g)
                    {
                        return Err(ambiguous_legacy_replay());
                    }
                    linked = Some((r, g.clone()));
                }
            }
        }
        Ok(linked)
    }

    /// All `ev:Projection` records of `p.policy_iri` in `p.supports`, and the subset
    /// superseded through `prov:wasRevisionOf` by a currently authenticated projection
    /// record of the same policy. Retained record IRIs are charged to `held`.
    fn policy_projections_held(
        &mut self,
        p: &PolicyGraphs,
        held: &mut crate::access::Reservation,
    ) -> Result<(Vec<NamedNode>, BTreeSet<NamedNode>)> {
        let policy = Term::NamedNode(p.policy_iri.clone());
        let class = Term::NamedNode(NamedNode::new_unchecked(ev("Projection")));
        let review_policy = ev("reviewPolicy");
        let (records, more) = self.reads.subjects_matching_up_to_held(
            &[(RDF_TYPE, &class), (review_policy.as_str(), &policy)],
            p.supports.0.as_str(),
            MAX_EVIDENCE,
            held,
        )?;
        if more {
            return Err(incomplete("projections"));
        }
        let mut superseded = BTreeSet::new();
        for r in &records {
            if !self
                .reads
                .authenticated(r.as_str(), p.supports.0.as_str(), p.supports.1)?
            {
                continue;
            }
            let mut priors_held = self.reads.preparation().reserve(0)?;
            let (priors, more) = self.reads.objects_up_to_held(
                r.as_str(),
                PROV_WAS_REVISION_OF,
                p.supports.0.as_str(),
                MAX_EVIDENCE,
                &mut priors_held,
            )?;
            if more {
                return Err(incomplete("projections"));
            }
            for prior in priors {
                if let Term::NamedNode(n) = prior
                    && !superseded.contains(&n)
                {
                    held.grow_by((n.as_str().len() as u64).saturating_add(96))?;
                    superseded.insert(n);
                }
            }
        }
        Ok((records, superseded))
    }

    /// All `ev:Projection` records of `p.policy_iri` in `p.supports`, and the subset
    /// superseded through `prov:wasRevisionOf` by a currently authenticated projection
    /// record of the same policy.
    fn policy_projections(
        &mut self,
        p: &PolicyGraphs,
    ) -> Result<(Vec<NamedNode>, BTreeSet<NamedNode>)> {
        let mut held = self.reads.preparation().reserve(0)?;
        self.policy_projections_held(p, &mut held)
    }

    /// Whether projection record `r` authenticates under `p.supports`'s current
    /// protection and records the current protection nonces of `p`'s decisions,
    /// supports and output graphs.
    fn projection_matches_nonces(&mut self, r: &NamedNode, p: &PolicyGraphs) -> Result<bool> {
        let Some(now) = p.nonces().map(|n| [n.decisions, n.supports, n.output]) else {
            return Ok(false);
        };
        if !self
            .reads
            .authenticated(r.as_str(), p.supports.0.as_str(), p.supports.1)?
        {
            return Ok(false);
        }
        for (predicate, expected) in rv::NONCE_PREDICATES.iter().zip(now) {
            let recorded = self
                .text(r, predicate, &p.supports)?
                .and_then(|v| Uuid::parse_str(&v).ok());
            if recorded != Some(expected) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether projection record `r` matches `p`'s output graph and conflict mode.
    fn projection_matches_policy(&mut self, r: &NamedNode, p: &PolicyGraphs) -> Result<bool> {
        Ok(
            self.iri(r, &ev("output"), &p.supports)? == Some(p.output.0.clone())
                && self
                    .iri(r, &ev("conflictMode"), &p.supports)?
                    .is_some_and(|m| m.as_str() == conflict_mode_iri(p.mode)),
        )
    }

    /// Whether active projection record `r` authenticates under `p`'s current supports
    /// protection at `version` while recording a different output graph or conflict mode.
    /// That signals a same-version policy change (including swapping continuously
    /// protected outputs or `(decisions, output)` pairs between policies) rather than a
    /// detach and new protection.
    fn projection_same_version_drift(
        &mut self,
        r: &NamedNode,
        p: &PolicyGraphs,
        version: u32,
    ) -> Result<bool> {
        let Some(sup_nonce) = p.supports.1 else {
            return Ok(false);
        };
        if !self
            .reads
            .authenticated(r.as_str(), p.supports.0.as_str(), p.supports.1)?
        {
            return Ok(false);
        }
        let recorded_sup = self
            .text(r, rv::NONCE_PREDICATES[1], &p.supports)?
            .and_then(|v| Uuid::parse_str(&v).ok());
        if recorded_sup != Some(sup_nonce) {
            return Ok(false);
        }
        if self.text(r, &ev("policyVersion"), &p.supports)?.as_deref()
            != Some(version.to_string().as_str())
        {
            return Ok(false);
        }
        Ok(!self.projection_matches_policy(r, p)?)
    }

    /// Refuse when any continuously protected managed graph holds an active,
    /// authenticated `ev:Projection` record showing same-version drift for `p`
    /// (either `p` moved supports without raising its version, including across
    /// graph role changes that retain protection, or another currently configured
    /// review policy at its current version still owns `p.output` under unchanged
    /// protections).
    fn check_same_version_drift(
        &self,
        dataset_id: Uuid,
        p: &PolicyGraphs,
        policy_version: u32,
        settings: &Settings,
        managed_graphs: &[(&str, Uuid)],
        control: &Control,
    ) -> Result<()> {
        let rivals: Vec<(&str, u32)> = settings
            .policies
            .iter()
            .filter(|(name, _)| name.as_str() != p.name.as_str())
            .map(|(name, other)| (name.as_str(), other.version))
            .collect();
        if self.reads.has_same_version_projection_drift(
            dataset_id,
            p.name.as_str(),
            policy_version,
            p.supports.0.as_str(),
            p.output.0.as_str(),
            p.output.1,
            managed_graphs,
            &rivals,
            control,
        )? {
            return Err(same_version_policy_changed(&p.name));
        }
        Ok(())
    }

    /// Refuse when `p.output` holds continuously authenticated evidence-owner operation
    /// history under its unchanged protection nonce (as when a former record-role graph
    /// was reassigned as a dedicated projection output without detaching it first),
    /// while ignoring ordinary and support-projected RDF assertions in the output.
    fn check_output_record_history(&self, p: &PolicyGraphs) -> Result<()> {
        if p.output_projection_only {
            return Ok(());
        }
        if self
            .reads
            .has_published_operation_in_output(p.output.0.as_str(), p.output.1)?
        {
            return Err(managed(
                ManagedErrorKind::ImmutableRecordConflict,
                format!(
                    "policy {}: output graph <{}> holds continuously authenticated evidence records; detach it before reassigning it as a projection output",
                    p.name,
                    p.output.0.as_str()
                ),
            ));
        }
        Ok(())
    }

    /// Refuse when an active projection record of the policy was written under
    /// protections that are no longer the current ones, so that its supports no longer
    /// authenticate while its output still holds their triples, or when the output
    /// holds triples and no active projection record of the policy exists. Returns
    /// whether an active record of `p`'s version already exists with the content
    /// `planned` would give it.
    fn check_projection(
        &mut self,
        p: &PolicyGraphs,
        planned: Option<(u32, &sparkles_core::evidence::write::PlannedRecord)>,
    ) -> Result<bool> {
        let (records, superseded) = self.policy_projections(p)?;
        let active: Vec<NamedNode> = records
            .iter()
            .filter(|r| !superseded.contains(*r))
            .cloned()
            .collect();
        if !records.is_empty() && active.is_empty() {
            return Err(projection_unavailable(&p.name));
        }
        let mut existing = false;
        for r in &active {
            if let Some((version, _)) = planned
                && self.projection_same_version_drift(r, p, version)?
            {
                return Err(same_version_policy_changed(&p.name));
            }
            if !self.projection_matches_nonces(r, p)? {
                return Err(projection_unavailable(&p.name));
            }
            if let Some((version, planned_rec)) = planned {
                if *r == planned_rec.iri {
                    let digest = self
                        .text(r, &ev("recordDigest"), &p.supports)?
                        .and_then(|d| d.parse().ok());
                    if digest != Some(planned_rec.digest) {
                        return Err(same_version_policy_changed(&p.name));
                    }
                    existing = true;
                } else if self.text(r, &ev("policyVersion"), &p.supports)?.as_deref()
                    == Some(version.to_string().as_str())
                {
                    if !self.projection_matches_policy(r, p)? {
                        return Err(same_version_policy_changed(&p.name));
                    }
                    existing = true;
                }
            }
        }
        // An output that holds triples without a verifiable projection lost its
        // lineage, as when the supports graph was detached and cleared.
        if active.is_empty() && self.reads.graph_nonempty(p.output.0.as_str())? {
            return Err(projection_unavailable(&p.name));
        }
        Ok(existing)
    }
}

fn projection_unavailable(policy: &str) -> Error {
    managed(
        ManagedErrorKind::ProjectionUnavailable,
        format!(
            "policy {policy}: a graph of its projection was detached and protected again, so its supports no longer authenticate; the projection must be reconciled first"
        ),
    )
}

fn same_version_policy_changed(policy: &str) -> Error {
    managed(
        ManagedErrorKind::ProjectionUnavailable,
        format!(
            "policy {policy}: its supports, output or conflict mode changed without a new version; raise the policy's version"
        ),
    )
}

/// One policy's graphs and their current nonces.
struct PolicyGraphs {
    name: String,
    policy_iri: NamedNode,
    mode: ConflictMode,
    decisions: G,
    supports: G,
    output: G,
    output_projection_only: bool,
    boundary: Vec<G>,
}

impl PolicyGraphs {
    fn new(name: &str, policy: &Policy, cap: &ManagedWrite) -> Result<Self> {
        let g = |iri: &str| -> Result<G> {
            let n = NamedNode::new(iri).map_err(|e| Error::invalid(format!("graph: {e}")))?;
            let nonce = cap.protection(iri);
            Ok((n, nonce))
        };
        Ok(PolicyGraphs {
            name: name.to_string(),
            policy_iri: rv::policy_iri(name),
            mode: policy.conflicts,
            decisions: g(&policy.decisions)?,
            supports: g(&policy.supports)?,
            output: g(&policy.output)?,
            output_projection_only: cap.is_projection_only(&policy.output),
            boundary: policy
                .boundary
                .iter()
                .map(|b| g(b))
                .collect::<Result<_>>()?,
        })
    }

    /// The graphs of `policy` with the nonces `nonce` gives, as an evidence view's
    /// configuration records them.
    fn with_nonces(
        name: &str,
        policy: &Policy,
        nonce: &dyn Fn(&str) -> Option<Uuid>,
    ) -> Result<Self> {
        let g = |iri: &str| -> Result<G> {
            let n = NamedNode::new(iri).map_err(|e| Error::invalid(format!("graph: {e}")))?;
            Ok((n, nonce(iri)))
        };
        Ok(PolicyGraphs {
            name: name.to_string(),
            policy_iri: rv::policy_iri(name),
            mode: policy.conflicts,
            decisions: g(&policy.decisions)?,
            supports: g(&policy.supports)?,
            output: g(&policy.output)?,
            output_projection_only: false,
            boundary: policy
                .boundary
                .iter()
                .map(|b| g(b))
                .collect::<Result<_>>()?,
        })
    }

    fn nonces(&self) -> Option<ProjectionNonces> {
        Some(ProjectionNonces {
            decisions: self.decisions.1?,
            supports: self.supports.1?,
            output: self.output.1?,
        })
    }

    /// Refuse unless the decisions, supports and output graphs are protected.
    fn protected(&self) -> Result<ProjectionNonces> {
        for (g, n) in [&self.decisions, &self.supports, &self.output] {
            if n.is_none() {
                return Err(managed(
                    ManagedErrorKind::UnsupportedProfile,
                    format!(
                        "graph <{}> is not protected by the evidence profile; record the evidence settings again",
                        g.as_str()
                    ),
                ));
            }
        }
        Ok(self.nonces().expect("protected"))
    }
}

/// Refuse unless `access` lets the caller write `g`.
fn writable(access: Option<&Arc<GraphAccess>>, g: &NamedNode) -> Result<()> {
    let term = Term::NamedNode(g.clone());
    match access {
        Some(a) if !a.writable(Some(&term)) => Err(GraphAccess::refused(Some(&term))),
        _ => Ok(()),
    }
}

/// Refuse unless `access` lets the caller read `g`.
fn readable(access: Option<&Arc<GraphAccess>>, g: &NamedNode) -> Result<()> {
    let term = Term::NamedNode(g.clone());
    match access {
        Some(a) if a.readable(Some(&term)) => Ok(()),
        _ => Err(Error::NotPermitted(format!(
            "read access to graph {term} required"
        ))),
    }
}

/// The current name of `logical`'s branch.
fn branch_name(main: &Dataset, logical: &Dataset) -> Result<Option<String>> {
    if logical.store().is_branch() {
        main.store()
            .listed_branch_name(logical.store().branch_id(), &Default::default())
    } else {
        Ok(Some(crate::branch::MAIN.to_string()))
    }
}

/// The stored fact an evidence reference record `r` in `g` names, if it names one.
fn stored_fact_of(state: &mut State<'_>, r: &NamedNode, g: &G) -> Result<Option<StoredFactRef>> {
    let Some(dataset) = state.text(r, &ev("datasetId"), g)? else {
        return Ok(None);
    };
    let bad = || {
        Error::invalid(format!(
            "<{}> is not a well-formed stored-fact reference",
            r.as_str()
        ))
    };
    let uuid = |v: Option<String>| v.and_then(|v| Uuid::parse_str(&v).ok()).ok_or_else(bad);
    let dataset = uuid(Some(dataset))?;
    let branch = uuid(state.text(r, &ev("branchId"), g)?)?;
    let commit = state
        .text(r, &ev("commit"), g)?
        .and_then(|c| c.parse().ok())
        .ok_or_else(bad)?;
    let graph = match state.iri(r, &ev("graphKind"), g)? {
        Some(k) if k.as_str() == ev("DefaultGraph") => GraphIdentity::Default,
        Some(k) if k.as_str() == ev("NamedGraph") => {
            GraphIdentity::Named(state.iri(r, &ev("graph"), g)?.ok_or_else(bad)?)
        }
        _ => return Err(bad()),
    };
    let expected = match state
        .reads
        .single(r.as_str(), &ev("expectedTriple"), g.0.as_str())?
    {
        Some(Term::Triple(t)) => *t,
        _ => return Err(bad()),
    };
    let anchor = match (
        state.iri(r, &ev("reifier"), g)?,
        state.iri(r, &ev("skolemMap"), g)?,
    ) {
        (Some(x), None) => Some(BlankAnchor::Reifier(x)),
        (None, Some(x)) => Some(BlankAnchor::ImportMap(x)),
        _ => None,
    };
    Ok(Some(StoredFactRef {
        dataset,
        branch,
        commit,
        graph,
        expected,
        anchor,
    }))
}

/// The resolution of the records a decision depends on, within one evidence budget.
struct Evidence<'r, 'c> {
    resolution: &'r mut Resolution,
    catalog: Option<&'c Catalog>,
    main: &'c Dataset,
    logical: &'c Dataset,
    access: Option<Arc<GraphAccess>>,
    read: &'r mut dyn FnMut(&Dataset, &str) -> Option<Arc<GraphAccess>>,
    count: usize,
}

impl Evidence<'_, '_> {
    fn charge(&mut self) -> Result<()> {
        self.count += 1;
        if self.count > MAX_EVIDENCE {
            return Err(incomplete("the evidence of the decisions"));
        }
        Ok(())
    }

    /// The record `iri` of one of `kinds`, readable by the caller.
    fn record(
        &mut self,
        key: &str,
        iri: &NamedNode,
        kinds: &[RecordKind],
    ) -> Result<super::resolve::VerifiedRecord> {
        self.charge()?;
        self.resolution.record(
            key,
            self.main,
            self.logical,
            self.access.clone(),
            &RecordRequest {
                iri: iri.clone(),
                kinds: kinds.to_vec(),
                content_digest: None,
            },
        )
    }

    fn fact(&mut self, key: &str, fact: &StoredFactRef) -> Result<()> {
        self.charge()?;
        let read = &mut *self.read;
        match self.catalog {
            Some(c) if fact.dataset != self.main.dataset_id() => {
                self.resolution.stored_fact(key, c, fact, read)?;
            }
            _ => {
                self.resolution.stored_fact_in(key, self.main, fact, read)?;
            }
        }
        Ok(())
    }

    /// Every authenticated evidence link of `target` in `boundary`, which the caller
    /// must be able to read with its reference and what that reference names. Returns
    /// the links whose relation is `ev:Contradicts`. A record the caller cannot read
    /// answers as `key`'s target being unavailable.
    fn links(
        &mut self,
        state: &mut State<'_>,
        key: &str,
        target: &NamedNode,
        boundary: &[G],
    ) -> Result<Vec<NamedNode>> {
        let mut contrary = Vec::new();
        for g in boundary {
            let (candidates, more) =
                state.candidates(&ev("target"), &Term::NamedNode(target.clone()), g)?;
            for link in candidates {
                if !state.typed(&link, g, RecordKind::EvidenceLink)? {
                    continue;
                }
                self.record(key, &link, &[RecordKind::EvidenceLink])
                    .map_err(|e| hidden(key, e))?;
                state.visible(key, &link, &g.0)?;
                if state
                    .iri(&link, &ev("relation"), g)?
                    .is_some_and(|r| r.as_str() == ev("Contradicts"))
                {
                    contrary.push(link.clone());
                }
                let Some(reference) = state.iri(&link, &ev("evidence"), g)? else {
                    return Err(unavailable(key));
                };
                let found = self
                    .record(key, &reference, &[RecordKind::EvidenceRef])
                    .map_err(|e| hidden(key, e))?;
                state.visible(key, &reference, &found.graph)?;
                let rg: G = (found.graph.clone(), None);
                if let Some(fact) = stored_fact_of(state, &reference, &rg)? {
                    self.fact(key, &fact).map_err(|e| hidden(key, e))?;
                }
                for (p, kind) in [
                    ("sourceRevision", RecordKind::SourceRevision),
                    ("rendition", RecordKind::Rendition),
                    ("passage", RecordKind::Passage),
                ] {
                    if let Some(r) = state.iri(&reference, &ev(p), &rg)? {
                        let named = self.record(key, &r, &[kind]).map_err(|e| hidden(key, e))?;
                        state.visible(key, &r, &named.graph)?;
                    }
                }
            }
            if more {
                return Err(incomplete("the evidence links of a target"));
            }
        }
        Ok(contrary)
    }
}

/// What the store records about a claim that the projection rules read.
struct ClaimFacts {
    proposition: Option<Triple>,
    kind: Option<ClaimKind>,
    positive: bool,
    negative: bool,
}

fn claim_facts(state: &mut State<'_>, claim: &NamedNode, g: &G) -> Result<ClaimFacts> {
    let proposition = match state
        .reads
        .single(claim.as_str(), RDF_REIFIES, g.0.as_str())?
    {
        Some(Term::Triple(t)) => Some(*t),
        _ => None,
    };
    let kind = state.iri(claim, &ev("claimKind"), g)?.and_then(|k| {
        [
            ("Reported", ClaimKind::Reported),
            ("Observation", ClaimKind::Observation),
            ("Hypothesis", ClaimKind::Hypothesis),
            ("Preference", ClaimKind::Preference),
        ]
        .into_iter()
        .find(|(n, _)| ev(n) == k.as_str())
        .map(|(_, k)| k)
    });
    let polarity = state.iri(claim, &ev("polarity"), g)?;
    Ok(ClaimFacts {
        proposition,
        kind,
        positive: polarity
            .as_ref()
            .is_some_and(|p| p.as_str() == ev("Positive")),
        negative: polarity.is_some_and(|p| p.as_str() == ev("Negative")),
    })
}

/// The output-graph quads of `triple`.
fn output_quad(triple: &Triple, output: &NamedNode) -> Quad {
    Quad::new(
        triple.subject.clone(),
        triple.predicate.clone(),
        triple.object.clone(),
        GraphName::NamedNode(output.clone()),
    )
}

// ------------------------------------------------------------------ commit -------

struct Commit {
    commit: u64,
    committed: bool,
    timestamp_ms: Option<i64>,
    preview: Option<Box<crate::preview::Preview>>,
}

struct PublishCommit<'a> {
    main: &'a Dataset,
    logical: &'a Dataset,
    capability: ManagedWrite,
    expected: u64,
    expected_generation: Option<u64>,
    batch: &'a Batch,
    skip: &'a [bool],
    raw_deletes: &'a [[sparkles_core::id::Id; 4]],
    changes: &'a [(Quad, bool)],
    options: &'a Options,
    control: &'a Control,
}

/// Publish `batch`, `raw_deletes` (physical quad IDs from the snapshot at `expected` in
/// `expected_generation`) and `changes` as one commit of the evidence owner, from the
/// head `expected` that the operation read.
fn publish(req: PublishCommit<'_>) -> Result<Commit> {
    let PublishCommit {
        main,
        logical,
        capability,
        expected,
        expected_generation,
        batch,
        skip,
        raw_deletes,
        changes,
        options,
        control,
    } = req;
    debug_assert!(
        raw_deletes.is_empty() || expected_generation.is_some(),
        "physical raw_deletes require fencing expected_generation"
    );
    let store = logical.store();
    let (release, before_publish) = publish_hook(options.authority.clone(), || Ok(None));
    let opts = crate::guard::WriteOptions {
        deadline: control.deadline,
        cancel: Some(control.cancel.flag()),
        message: options.message.clone(),
        author: options.author.clone(),
        graphs: options.write.clone(),
        dry_run: options.dry_run.then(crate::preview::DryRun::default),
        before_publish: Some(before_publish),
        ..Default::default()
    };
    let mut t = store.try_write_with(crate::commit::CommitKind::Transaction, opts)?;
    t.set_managed(capability)?;
    // The reads were made at `expected`; any later commit could change their answers.
    if t.base().commit != expected {
        return Err(managed(
            ManagedErrorKind::HeadChanged,
            format!(
                "the head of the branch moved from commit {expected} to {} while the operation read it; retry",
                t.base().commit
            ),
        ));
    }
    // Physical-ID deletions belong to `expected_generation`; a compaction at the same
    // commit switches generations and renumbers vocabulary IDs.
    if let Some(expected_gen) = expected_generation
        && t.base().generation.uid != expected_gen
    {
        return Err(managed(
            ManagedErrorKind::HeadChanged,
            format!(
                "the store generation changed at commit {expected} while the operation read it; retry"
            ),
        ));
    }
    let head = t.base().commit;
    let (seq, time_ms) = t.managed_stamp()?;
    let quads = {
        let capability = t.managed().expect("capability set");
        batch.quads(
            &Stamp {
                dataset: main.dataset_id(),
                branch: store.branch_id(),
                commit: seq,
                time_ms,
            },
            |g| capability.record_protection(g.as_str()),
            skip,
        )?
    };
    let mut labels = std::collections::HashMap::new();
    for (i, q) in quads.iter().enumerate() {
        control.cancel.check()?;
        if i & 0xff == 0 {
            control.check()?;
        }
        let ids = t.encode_quad(q, &mut labels)?;
        t.insert(ids)?;
    }
    // Physical-ID deletions target exact stored quads from `expected` without re-interning,
    // so blank nodes, triple terms and composite literals containing blank nodes are removed.
    for (i, ids) in raw_deletes.iter().enumerate() {
        control.cancel.check()?;
        if i & 0xff == 0 {
            control.check()?;
        }
        if !t.delete(*ids)? {
            return Err(managed(
                ManagedErrorKind::HeadChanged,
                "the output graph changed while the operation prepared deletions; retry",
            ));
        }
        store.failpoint("evidence-reconcile-after-delete");
    }
    for (i, (q, insert)) in changes.iter().enumerate() {
        control.cancel.check()?;
        if i & 0xff == 0 {
            control.check()?;
        }
        let ids = t.encode_quad(q, &mut labels)?;
        if *insert {
            t.insert(ids)?;
        } else {
            t.delete(ids)?;
        }
    }
    if options.dry_run {
        check_authority(options.authority.as_ref())?;
    }
    let committed = t.commit();
    drop(release);
    match committed {
        Err(Error::DryRun(preview)) => {
            check_authority(options.authority.as_ref())?;
            Ok(Commit {
                commit: head,
                committed: false,
                timestamp_ms: store.commit(head).map(|c| c.timestamp_ms),
                preview: Some(preview),
            })
        }
        Err(e) => Err(e),
        Ok(receipt) => Ok(Commit {
            commit: receipt.commit.seq,
            committed: receipt.committed,
            timestamp_ms: Some(receipt.commit.timestamp_ms),
            preview: None,
        }),
    }
}

/// The operation identity of a request and whether a key names it.
fn operation(main: &Dataset, options: &Options) -> Result<Uuid> {
    match options.idempotency_key.as_deref() {
        Some(k) if k.is_empty() || k.len() > 256 => {
            Err(Error::invalid("idempotencyKey has 1 to 256 bytes"))
        }
        Some(k) => Ok(operation_id(main.dataset_id(), &options.principal, k)),
        None => Ok(Uuid::new_v4()),
    }
}

struct ReplayedOp {
    commit: u64,
    branch: Option<Uuid>,
    ended_at_ms: Option<i64>,
}

/// What a repeated key means: the first receipt, or a conflict.
fn replayed(
    found: Option<sparkles_core::evidence::write::RecordedOperation>,
    batch: &Batch,
) -> Result<Option<ReplayedOp>> {
    let Some(found) = found else {
        return Ok(None);
    };
    if !found.authenticated {
        return Err(managed(
            ManagedErrorKind::ImmutableRecordConflict,
            format!(
                "operation <{}> was recorded outside the evidence profile's protection",
                batch.operation_iri.as_str()
            ),
        ));
    }
    if found.payload_digest != Some(batch.payload_digest) {
        return Err(managed(
            ManagedErrorKind::IdempotencyConflict,
            "this idempotency key was used with a different payload",
        ));
    }
    let ended_at_ms = found
        .ended_at
        .as_ref()
        .and_then(|l| crate::access::parse_rfc3339_ms(l.value()));
    Ok(Some(ReplayedOp {
        commit: found.commit.unwrap_or_default(),
        branch: found.branch,
        ended_at_ms,
    }))
}

fn check_store(main: &Dataset, logical: &Dataset) -> Result<()> {
    if main.store().is_branch() || logical.store().owner_dataset_id() != main.dataset_id() {
        return Err(Error::invalid(
            "an operation names the dataset's main store and one of its branches",
        ));
    }
    Ok(())
}

/// The capability, checked against the settings the operation planned with.
fn capability(logical: &Dataset, operation: Uuid, settings_bytes: &[u8]) -> Result<ManagedWrite> {
    let capability = logical
        .store()
        .managed_writer(OwnerKind::Evidence, operation)?;
    if capability.settings().as_deref() != Some(settings_bytes) {
        return Err(Error::Conflict(
            "the evidence settings changed while the operation was prepared; retry".into(),
        ));
    }
    Ok(capability)
}

fn unique<'a>(what: &str, items: impl Iterator<Item = (&'a str, &'a NamedNode)>) -> Result<()> {
    let mut keys = BTreeSet::new();
    let mut targets = BTreeSet::new();
    for (i, (key, target)) in items.enumerate() {
        if key.is_empty() || key.len() > 256 {
            return Err(Error::invalid(format!(
                "{what}[{i}].key has 1 to 256 bytes"
            )));
        }
        if !keys.insert(key) {
            return Err(Error::invalid(format!(
                "{what}[{i}].key: the key is used twice"
            )));
        }
        if !targets.insert(target.as_str()) {
            return Err(Error::invalid(format!(
                "{what}[{i}].target: the request names the target twice"
            )));
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ review -------

/// The review state of one decision, between its checks and its records.
struct Pending {
    is_claim: bool,
    facts: Option<ClaimFacts>,
    not_projected: Option<&'static str>,
    /// Contrary links and the negative claims of the same proposition with their graphs.
    contrary_links: Vec<NamedNode>,
    negative_claims: Vec<NamedNode>,
}

/// Review result paired with the exact commit timestamp and policy definition bound by
/// the operation's settings capability (or proved from the original configuration/records
/// on replay; `None` when replay metadata cannot prove the original policy).
pub(super) struct ReviewReceipt {
    pub(super) reviewed: Reviewed,
    pub(super) commit_time_ms: Option<i64>,
    pub(super) policy: Option<super::contract::ResolvedPolicyRef>,
}

/// Withdrawal result paired with its authoritative commit or replay timestamp.
pub(super) struct WithdrawReceipt {
    pub(super) withdrawn: Withdrawn,
    pub(super) commit_time_ms: Option<i64>,
}

fn hidden_or_missing_policy(name: &str) -> Error {
    Error::invalid(format!(
        "policy: no policy {name} is available to the caller"
    ))
}

struct ReplayPolicyInfo {
    policy: super::contract::ResolvedPolicyRef,
    decisions: NamedNode,
    supports: Option<NamedNode>,
    maps: Option<NamedNode>,
}

/// Inputs of [`resolve_replay_policy`].
struct ReplayPolicyQuery<'a> {
    main: &'a Dataset,
    logical: &'a Dataset,
    origin_branch: Uuid,
    commit: u64,
    policy_name: &'a str,
    policy_version: u32,
    preparation: &'a crate::access::Preparation,
    visibility: &'a PreparedReplayVisibility<'a>,
}

/// Resolve the original policy metadata for a contract review replay from the bound
/// historical configuration at `(origin_branch, At::Commit(commit))`.
///
/// Looks up `policy_name` and `policy_version` across both historical policy maps
/// (`policies` and `matching_policies`) so the original policy kind is determined by the
/// historical configuration rather than the retry-time configuration. Proves full
/// original policy visibility across every required graph of the historical policy
/// (refusing with `hidden_or_missing_policy` if any required original graph is hidden
/// from the caller). When historical configuration is unavailable (pruned, inactive,
/// `LegacyUnbound` pre-activation commit, or foreign lineage), omits the optional policy
/// reference (`Ok(None)`) rather than returning unproved metadata or reading unmasked
/// records, while preserving the authenticated replay itself.
fn resolve_replay_policy(query: ReplayPolicyQuery<'_>) -> Result<Option<ReplayPolicyInfo>> {
    let ReplayPolicyQuery {
        main,
        logical,
        origin_branch,
        commit,
        policy_name,
        policy_version,
        preparation,
        visibility,
    } = query;
    let origin_store = if origin_branch == logical.store().branch_id() {
        Some(logical.store())
    } else if origin_branch == main.dataset_id() {
        Some(main.store())
    } else {
        None
    };
    let Some(origin_store) = origin_store else {
        return Ok(None);
    };
    match main.store().evidence_view_with_branch(
        origin_store,
        &crate::history::At::Commit(commit),
        preparation,
    ) {
        Ok(orig_view) => {
            let (orig_settings, _held) =
                claims::recorded_settings_controlled(&orig_view, preparation)?;
            if !orig_settings.enabled {
                return Ok(None);
            }
            if let Some(orig_policy) = orig_settings.policies.get(policy_name) {
                if orig_policy.version != policy_version {
                    return Ok(None);
                }
                for g in [
                    &orig_policy.decisions,
                    &orig_policy.supports,
                    &orig_policy.output,
                ] {
                    if !visibility.graph_visible(g) {
                        return Err(hidden_or_missing_policy(policy_name));
                    }
                }
                let output = NamedNode::new(orig_policy.output.as_str())
                    .map_err(|e| Error::invalid(format!("policy output graph: {e}")))?;
                let decisions = NamedNode::new(orig_policy.decisions.as_str())
                    .map_err(|e| Error::invalid(format!("policy decisions graph: {e}")))?;
                let supports = NamedNode::new(orig_policy.supports.as_str())
                    .map_err(|e| Error::invalid(format!("policy supports graph: {e}")))?;
                return Ok(Some(ReplayPolicyInfo {
                    policy: super::contract::ResolvedPolicyRef {
                        name: policy_name.to_string(),
                        iri: policy_iri(policy_name),
                        version: orig_policy.version,
                        output,
                        kind: super::contract::PolicyKind::Review,
                    },
                    decisions,
                    supports: Some(supports),
                    maps: None,
                }));
            }
            if let Some(orig_mp) = orig_settings.matching_policies.get(policy_name) {
                if orig_mp.version != policy_version {
                    return Ok(None);
                }
                for g in identity::required_graphs(&orig_settings, orig_mp) {
                    if !visibility.graph_visible(&g) {
                        return Err(hidden_or_missing_policy(policy_name));
                    }
                }
                let output = NamedNode::new(orig_mp.output.as_str())
                    .map_err(|e| Error::invalid(format!("matching policy output graph: {e}")))?;
                let decisions = NamedNode::new(orig_mp.decisions.as_str())
                    .map_err(|e| Error::invalid(format!("matching policy decisions graph: {e}")))?;
                let maps = NamedNode::new(orig_mp.maps.as_str())
                    .map_err(|e| Error::invalid(format!("matching policy maps graph: {e}")))?;
                return Ok(Some(ReplayPolicyInfo {
                    policy: super::contract::ResolvedPolicyRef {
                        name: policy_name.to_string(),
                        iri: policy_iri(policy_name),
                        version: orig_mp.version,
                        output,
                        kind: super::contract::PolicyKind::Matching,
                    },
                    decisions,
                    supports: None,
                    maps: Some(maps),
                }));
            }
            Ok(None)
        }
        Err(Error::HistoryGone(_)) => Ok(None),
        Err(Error::Managed(m))
            if m.kind == ManagedErrorKind::ConfigurationHistoryInactive
                || (m.kind == ManagedErrorKind::EvidenceUnavailable
                    && m.message.contains("explicitly unbound")) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

struct ReplayVisibility<'a, 'm> {
    access: Option<&'a Arc<GraphAccess>>,
    write_access: Option<&'a Arc<GraphAccess>>,
    head: &'a Arc<crate::store::Snapshot>,
    mask_preparation: &'m crate::access::Preparation,
}

struct PreparedReplayVisibility<'m> {
    read_view: Option<crate::access::PreparedView>,
    write_view: Option<crate::access::PreparedView>,
    mask_preparation: &'m crate::access::Preparation,
}

impl<'m> ReplayVisibility<'_, 'm> {
    /// Validate both caller grants against `self.head` (refusing any graph-only or
    /// triple-masked `GraphAccess::bound` grant bound to a different snapshot) and
    /// evaluate any undecided guards against `self.head` under `self.mask_preparation`.
    fn prepare(&self) -> Result<PreparedReplayVisibility<'m>> {
        let map_err = |e: Error| match e {
            Error::Unsupported(m) => managed(ManagedErrorKind::IncompleteEvidence, m),
            e => e,
        };
        let read_view = self
            .access
            .map(|a| {
                a.masked_controlled(self.head, self.mask_preparation)
                    .map_err(map_err)
            })
            .transpose()?;
        let write_view = self
            .write_access
            .map(|w| {
                w.masked_controlled(self.head, self.mask_preparation)
                    .map_err(map_err)
            })
            .transpose()?;
        Ok(PreparedReplayVisibility {
            read_view,
            write_view,
            mask_preparation: self.mask_preparation,
        })
    }
}

impl PreparedReplayVisibility<'_> {
    fn graph_visible(&self, graph: &str) -> bool {
        let term = Term::NamedNode(NamedNode::new_unchecked(graph));
        let read_ok = self
            .read_view
            .as_ref()
            .is_some_and(|v| v.readable(Some(&term)));
        let write_ok = self
            .write_view
            .as_ref()
            .is_none_or(|v| v.readable(Some(&term)));
        read_ok && write_ok
    }

    fn check_writable(&self, g: &NamedNode) -> Result<()> {
        let term = Term::NamedNode(g.clone());
        match self.write_view.as_ref() {
            Some(v) if !v.writable(Some(&term)) => Err(GraphAccess::refused(Some(&term))),
            _ => Ok(()),
        }
    }

    fn check_readable(&self, g: &NamedNode) -> Result<()> {
        let term = Term::NamedNode(g.clone());
        match self.read_view.as_ref() {
            Some(v) if v.readable(Some(&term)) => Ok(()),
            _ => Err(Error::NotPermitted(format!(
                "read access to graph {term} required"
            ))),
        }
    }

    fn into_read_view(self) -> Option<crate::access::PreparedView> {
        self.read_view
    }

    fn masked_reads(&self) -> (Option<Reads<'_>>, Option<Reads<'_>>) {
        let read_seen = self
            .read_view
            .as_ref()
            .filter(|v| v.hides_triples())
            .map(|v| Reads::from_prepared(self.mask_preparation, v));
        let write_seen = self
            .write_view
            .as_ref()
            .filter(|v| v.hides_triples())
            .map(|v| Reads::from_prepared(self.mask_preparation, v));
        (read_seen, write_seen)
    }
}

fn triple_visible_in_views(
    read_seen: &mut Option<Reads<'_>>,
    write_seen: &mut Option<Reads<'_>>,
    subject: &str,
    predicate: &str,
    object: &Term,
    graph: &str,
) -> Result<bool> {
    if let Some(reads) = read_seen.as_mut()
        && !reads.contains(subject, predicate, object, graph)?
    {
        return Ok(false);
    }
    if let Some(reads) = write_seen.as_mut()
        && !reads.contains(subject, predicate, object, graph)?
    {
        return Ok(false);
    }
    Ok(true)
}

struct ReplayDecisionsRequest<'a> {
    main: &'a Dataset,
    options: &'a Options,
    control: &'a Control,
    settings: &'a Settings,
    capability: &'a ManagedWrite,
    records: &'a [G],
    policy_name: &'a str,
    policy_version: u32,
    operation: Uuid,
    probe_operation_iri: &'a NamedNode,
    decisions: &'a [DecisionInput],
    expected_decisions: Option<&'a G>,
    visibility: Option<&'a PreparedReplayVisibility<'a>>,
}

fn verify_replayed_review_decisions(
    state: &mut State<'_>,
    req: ReplayDecisionsRequest<'_>,
    expected_supports: Option<&G>,
) -> Result<Vec<Decided>> {
    let ReplayDecisionsRequest {
        main,
        options,
        control,
        settings,
        capability,
        records,
        policy_name,
        policy_version,
        operation,
        probe_operation_iri,
        decisions,
        expected_decisions,
        visibility,
    } = req;
    let (mut read_seen, mut write_seen) = visibility
        .map(PreparedReplayVisibility::masked_reads)
        .unwrap_or((None, None));
    let support_graphs: Vec<G> = match expected_supports {
        Some(sup) => vec![sup.clone()],
        None => settings
            .supports
            .iter()
            .map(|g| (NamedNode::new_unchecked(g), capability.protection(g)))
            .collect(),
    };
    let decision_class = Term::NamedNode(NamedNode::new_unchecked(
        sparkles_core::evidence::resolve::kind_iri(RecordKind::ReviewDecision),
    ));
    let support_class = Term::NamedNode(NamedNode::new_unchecked(
        sparkles_core::evidence::resolve::kind_iri(RecordKind::AcceptanceSupport),
    ));
    let op_term = Term::NamedNode(probe_operation_iri.clone());
    let mut out = Vec::with_capacity(decisions.len());
    for d in decisions {
        let placeholder_graph = expected_decisions.map(|g| &g.0).unwrap_or(&records[0].0);
        let iri = rv::decision_record(
            main.dataset_id(),
            &options.principal,
            operation,
            policy_name,
            policy_version,
            d,
            None,
            placeholder_graph,
            control,
        )?
        .iri;
        let (decision_graph, recorded_digest) = match state.reads.record(&iri, records)? {
            sparkles_core::evidence::write::ExistingRecord::Present { graph, .. }
                if expected_decisions.is_none()
                    && settings.decisions.iter().any(|g| g == graph.as_str())
                    && visibility.is_some_and(|v| !v.graph_visible(graph.as_str())) =>
            {
                return Err(hidden_or_missing_policy(policy_name));
            }
            sparkles_core::evidence::write::ExistingRecord::Present {
                graph,
                digest,
                authenticated: true,
            } if expected_decisions.map_or_else(
                || settings.decisions.iter().any(|g| g == graph.as_str()),
                |exp| graph == exp.0,
            ) =>
            {
                let dec_g = (graph.clone(), capability.protection(graph.as_str()));
                (dec_g, digest)
            }
            _ => {
                return Err(managed(
                    ManagedErrorKind::ImmutableRecordConflict,
                    format!(
                        "{}: decision <{}> from replayed operation <{}> is not authenticated",
                        d.key,
                        iri.as_str(),
                        probe_operation_iri.as_str()
                    ),
                ));
            }
        };
        if visibility.is_some()
            && (!triple_visible_in_views(
                &mut read_seen,
                &mut write_seen,
                iri.as_str(),
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                &decision_class,
                decision_graph.0.as_str(),
            )? || !triple_visible_in_views(
                &mut read_seen,
                &mut write_seen,
                iri.as_str(),
                &ev("availabilityReceipt"),
                &op_term,
                decision_graph.0.as_str(),
            )?)
        {
            return Err(hidden_or_missing_policy(policy_name));
        }
        // Read the authenticated decision's projectionNote (if any) and verify
        // the stored decision digest and receipt match this exact operation.
        let (note_objs, note_more) = state.reads.objects_up_to(
            iri.as_str(),
            &ev("projectionNote"),
            decision_graph.0.as_str(),
            2,
        )?;
        let not_projected = if note_more {
            return Err(managed(
                ManagedErrorKind::ImmutableRecordConflict,
                format!(
                    "{}: decision <{}> from replayed operation <{}> has multiple projection notes",
                    d.key,
                    iri.as_str(),
                    probe_operation_iri.as_str()
                ),
            ));
        } else {
            match note_objs.as_slice() {
                [] => None,
                [Term::Literal(l)]
                    if l.datatype().as_str() == "http://www.w3.org/2001/XMLSchema#string" =>
                {
                    let Some(note) = NOTES.iter().copied().find(|k| *k == l.value()) else {
                        return Err(managed(
                            ManagedErrorKind::ImmutableRecordConflict,
                            format!(
                                "{}: decision <{}> from replayed operation <{}> has an unknown projection note",
                                d.key,
                                iri.as_str(),
                                probe_operation_iri.as_str()
                            ),
                        ));
                    };
                    if visibility.is_some()
                        && !triple_visible_in_views(
                            &mut read_seen,
                            &mut write_seen,
                            iri.as_str(),
                            &ev("projectionNote"),
                            &Term::Literal(l.clone()),
                            decision_graph.0.as_str(),
                        )?
                    {
                        return Err(hidden_or_missing_policy(policy_name));
                    }
                    Some(note)
                }
                _ => {
                    return Err(managed(
                        ManagedErrorKind::ImmutableRecordConflict,
                        format!(
                            "{}: decision <{}> from replayed operation <{}> has an invalid projection note",
                            d.key,
                            iri.as_str(),
                            probe_operation_iri.as_str()
                        ),
                    ));
                }
            }
        };
        let expected_decision = rv::decision_record(
            main.dataset_id(),
            &options.principal,
            operation,
            policy_name,
            policy_version,
            d,
            not_projected,
            &decision_graph.0,
            control,
        )?;
        if recorded_digest != Some(expected_decision.digest)
            || !state.typed(&iri, &decision_graph, RecordKind::ReviewDecision)?
            || state.reads.receipt_of(&iri, &decision_graph.0)? != Some(probe_operation_iri.clone())
        {
            return Err(managed(
                ManagedErrorKind::ImmutableRecordConflict,
                format!(
                    "{}: decision <{}> from replayed operation <{}> is not authenticated",
                    d.key,
                    iri.as_str(),
                    probe_operation_iri.as_str()
                ),
            ));
        }
        // Every accepted decision that did not produce a support (including
        // accepted assessments) carries an authenticated `ev:projectionNote`.
        // Therefore an accepted decision without a projection note MUST still
        // have its authenticated acceptance support from this operation.
        let expected_support = d.disposition == Disposition::Accepted && not_projected.is_none();
        let support = rv::support_iri(main.dataset_id(), &options.principal, &iri, control)?;
        let (present, support_graph) = match state.reads.record(&support, &support_graphs)? {
            sparkles_core::evidence::write::ExistingRecord::Present { graph, .. }
                if expected_supports.is_none()
                    && visibility.is_some_and(|v| !v.graph_visible(graph.as_str())) =>
            {
                return Err(hidden_or_missing_policy(policy_name));
            }
            sparkles_core::evidence::write::ExistingRecord::Present {
                graph,
                authenticated: true,
                ..
            } if expected_support => {
                let sup_g = (graph.clone(), capability.protection(graph.as_str()));
                if !state.typed(&support, &sup_g, RecordKind::AcceptanceSupport)?
                    || state.reads.receipt_of(&support, &sup_g.0)?
                        != Some(probe_operation_iri.clone())
                {
                    return Err(managed(
                        ManagedErrorKind::ImmutableRecordConflict,
                        format!(
                            "{}: support <{}> from replayed operation <{}> is missing or not authenticated",
                            d.key,
                            support.as_str(),
                            probe_operation_iri.as_str()
                        ),
                    ));
                }
                if visibility.is_some()
                    && (!triple_visible_in_views(
                        &mut read_seen,
                        &mut write_seen,
                        support.as_str(),
                        "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                        &support_class,
                        sup_g.0.as_str(),
                    )? || !triple_visible_in_views(
                        &mut read_seen,
                        &mut write_seen,
                        support.as_str(),
                        &ev("availabilityReceipt"),
                        &op_term,
                        sup_g.0.as_str(),
                    )?)
                {
                    return Err(hidden_or_missing_policy(policy_name));
                }
                (true, Some(sup_g))
            }
            sparkles_core::evidence::write::ExistingRecord::Absent if !expected_support => {
                (false, None)
            }
            _ => {
                return Err(managed(
                    ManagedErrorKind::ImmutableRecordConflict,
                    format!(
                        "{}: support <{}> from replayed operation <{}> is missing or not authenticated",
                        d.key,
                        support.as_str(),
                        probe_operation_iri.as_str()
                    ),
                ));
            }
        };
        let conflicts = if let Some(sup_g) = &support_graph {
            let (v, _) = state.reads.objects_up_to(
                support.as_str(),
                &ev("conflictsWith"),
                sup_g.0.as_str(),
                MAX_EVIDENCE,
            )?;
            let nodes = canonical(
                v.into_iter()
                    .filter_map(|t| match t {
                        Term::NamedNode(n) => Some(n),
                        _ => None,
                    })
                    .collect(),
            );
            if visibility.is_some() {
                for conflict in &nodes {
                    if !triple_visible_in_views(
                        &mut read_seen,
                        &mut write_seen,
                        support.as_str(),
                        &ev("conflictsWith"),
                        &Term::NamedNode(conflict.clone()),
                        sup_g.0.as_str(),
                    )? {
                        return Err(hidden_or_missing_policy(policy_name));
                    }
                }
            }
            nodes
        } else {
            Vec::new()
        };
        out.push(Decided {
            key: d.key.clone(),
            iri,
            target: d.target.clone(),
            disposition: d.disposition,
            supersedes: d.supersedes.clone(),
            support: present.then_some(support),
            not_projected,
            conflicts,
        });
    }
    Ok(out)
}

fn verify_replayed_matching_decisions(
    state: &mut State<'_>,
    req: ReplayDecisionsRequest<'_>,
    expected_maps: Option<&G>,
    preparation: &crate::access::Preparation,
) -> Result<(Vec<Decided>, Option<NamedNode>)> {
    let ReplayDecisionsRequest {
        main,
        options,
        control,
        settings,
        capability,
        records,
        policy_name,
        policy_version,
        operation,
        probe_operation_iri,
        decisions,
        expected_decisions,
        visibility,
    } = req;
    let (mut read_seen, mut write_seen) = visibility
        .map(PreparedReplayVisibility::masked_reads)
        .unwrap_or((None, None));
    let decision_class = Term::NamedNode(NamedNode::new_unchecked(
        sparkles_core::evidence::resolve::kind_iri(RecordKind::ReviewDecision),
    ));
    let op_term = Term::NamedNode(probe_operation_iri.clone());
    let mut out = Vec::with_capacity(decisions.len());
    let mut decision_graphs = Vec::with_capacity(decisions.len());
    for d in decisions {
        let placeholder_graph = expected_decisions.map(|g| &g.0).unwrap_or(&records[0].0);
        let iri = rv::decision_record(
            main.dataset_id(),
            &options.principal,
            operation,
            policy_name,
            policy_version,
            d,
            None,
            placeholder_graph,
            control,
        )?
        .iri;
        let dec_g = match state.reads.record(&iri, records)? {
            sparkles_core::evidence::write::ExistingRecord::Present { graph, .. }
                if expected_decisions.is_none()
                    && settings.decisions.iter().any(|g| g == graph.as_str())
                    && visibility.is_some_and(|v| !v.graph_visible(graph.as_str())) =>
            {
                return Err(hidden_or_missing_policy(policy_name));
            }
            sparkles_core::evidence::write::ExistingRecord::Present {
                graph,
                authenticated: true,
                ..
            } if expected_decisions.map_or_else(
                || settings.decisions.iter().any(|g| g == graph.as_str()),
                |exp| graph == exp.0,
            ) =>
            {
                let dec_g = (graph.clone(), capability.protection(graph.as_str()));
                if !state.typed(&iri, &dec_g, RecordKind::ReviewDecision)? {
                    return Err(managed(
                        ManagedErrorKind::ImmutableRecordConflict,
                        format!(
                            "{}: decision <{}> from replayed operation <{}> is not authenticated",
                            d.key,
                            iri.as_str(),
                            probe_operation_iri.as_str()
                        ),
                    ));
                }
                if visibility.is_some()
                    && (!triple_visible_in_views(
                        &mut read_seen,
                        &mut write_seen,
                        iri.as_str(),
                        "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                        &decision_class,
                        dec_g.0.as_str(),
                    )? || !triple_visible_in_views(
                        &mut read_seen,
                        &mut write_seen,
                        iri.as_str(),
                        &ev("availabilityReceipt"),
                        &op_term,
                        dec_g.0.as_str(),
                    )?)
                {
                    return Err(hidden_or_missing_policy(policy_name));
                }
                dec_g
            }
            _ => {
                return Err(managed(
                    ManagedErrorKind::ImmutableRecordConflict,
                    format!(
                        "{}: decision <{}> from replayed operation <{}> is not authenticated",
                        d.key,
                        iri.as_str(),
                        probe_operation_iri.as_str()
                    ),
                ));
            }
        };
        decision_graphs.push(dec_g);
        out.push(Decided {
            key: d.key.clone(),
            iri,
            target: d.target.clone(),
            disposition: d.disposition,
            supersedes: d.supersedes.clone(),
            support: None,
            not_projected: None,
            conflicts: Vec::new(),
        });
    }
    // The revision the first answer published, recorded with its receipt. When historical
    // configuration is unavailable (`expected_maps == None`), search only protected
    // identity-role graphs (every eligible `MatchingPolicy::maps` location with a live
    // protection nonce, excluding detached graphs) so moving `MatchingPolicy::maps`
    // preserves `map_revision` for authorized callers while refusing uniformly whenever
    // the map graph or its publication association is hidden.
    let map_graphs: Vec<G> = match expected_maps {
        Some(mg) => vec![mg.clone()],
        None => settings
            .identity
            .iter()
            .filter_map(|g| {
                let protection = capability.protection(g)?;
                Some((NamedNode::new_unchecked(g), Some(protection)))
            })
            .collect(),
    };
    let map_class = Term::NamedNode(NamedNode::new_unchecked(
        sparkles_core::evidence::resolve::kind_iri(RecordKind::ResolutionMap),
    ));
    let mut map_revision: Option<NamedNode> = None;
    let receipt_pred = ev("availabilityReceipt");
    for mg in &map_graphs {
        let mut held = preparation.reserve(0)?;
        let (published, more) = state.reads.subjects_matching_up_to_held(
            &[
                (receipt_pred.as_str(), &op_term),
                (
                    "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                    &map_class,
                ),
            ],
            mg.0.as_str(),
            2,
            &mut held,
        )?;
        if (!published.is_empty() || more)
            && visibility.is_some_and(|v| !v.graph_visible(mg.0.as_str()))
        {
            return Err(hidden_or_missing_policy(policy_name));
        }
        for s in published {
            if visibility.is_some() {
                let has_prov_gen = state.reads.contains(
                    s.as_str(),
                    "http://www.w3.org/ns/prov#wasGeneratedBy",
                    &op_term,
                    mg.0.as_str(),
                )?;
                if !triple_visible_in_views(
                    &mut read_seen,
                    &mut write_seen,
                    s.as_str(),
                    "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                    &map_class,
                    mg.0.as_str(),
                )? || !triple_visible_in_views(
                    &mut read_seen,
                    &mut write_seen,
                    s.as_str(),
                    receipt_pred.as_str(),
                    &op_term,
                    mg.0.as_str(),
                )? || (has_prov_gen
                    && !triple_visible_in_views(
                        &mut read_seen,
                        &mut write_seen,
                        s.as_str(),
                        "http://www.w3.org/ns/prov#wasGeneratedBy",
                        &op_term,
                        mg.0.as_str(),
                    )?)
                {
                    return Err(hidden_or_missing_policy(policy_name));
                }
            }
            if !state.reads.authenticated(s.as_str(), mg.0.as_str(), mg.1)? {
                return Err(managed(
                    ManagedErrorKind::ImmutableRecordConflict,
                    format!(
                        "map revision <{}> from replayed operation <{}> is not authenticated",
                        s.as_str(),
                        probe_operation_iri.as_str()
                    ),
                ));
            }
            if visibility.is_some()
                && !triple_visible_in_views(
                    &mut read_seen,
                    &mut write_seen,
                    s.as_str(),
                    "http://www.w3.org/ns/prov#wasGeneratedBy",
                    &op_term,
                    mg.0.as_str(),
                )?
            {
                return Err(hidden_or_missing_policy(policy_name));
            }
            if let Some(prev) = &map_revision
                && prev != &s
            {
                return Err(managed(
                    ManagedErrorKind::ImmutableRecordConflict,
                    format!(
                        "replayed operation <{}> published multiple map revisions",
                        probe_operation_iri.as_str()
                    ),
                ));
            }
            map_revision = Some(s);
        }
        if more {
            return Err(managed(
                ManagedErrorKind::ImmutableRecordConflict,
                format!(
                    "replayed operation <{}> published multiple map revisions",
                    probe_operation_iri.as_str()
                ),
            ));
        }
    }
    if map_revision.is_none() {
        // A matching review publishes a `ResolutionMap` revision if and only if it adds
        // an accepted decision or supersedes a prior accepted decision (see
        // `identity::review_with_stamp`). When no authenticated revision was found in any
        // protected candidate graph, verify whether the replayed operation published one:
        // - If proven required (e.g. an acceptance or a superseded acceptance), fail
        //   closed even when the original maps graph was detached and removed from
        //   `settings.identity`.
        // - If proven unnecessary (e.g. a rejection superseding no acceptance), preserve
        //   `map_revision: None` even when an unrelated identity graph is detached.
        // - If a superseded decision's disposition cannot be verified, fail closed unless
        //   an exact protected `expected_maps` graph was already verified empty.
        enum ExpectedMap {
            None,
            Required,
            Unknown,
        }
        let mut expected = if decisions
            .iter()
            .any(|d| d.disposition == Disposition::Accepted)
        {
            ExpectedMap::Required
        } else {
            ExpectedMap::None
        };
        if matches!(expected, ExpectedMap::None) {
            for (d, dec_g) in decisions.iter().zip(&decision_graphs) {
                let Some(prior) = &d.supersedes else {
                    continue;
                };
                // Authenticate the superseded decision in the same decisions graph that
                // holds `d` (matching `identity::review_with_stamp` publication checks),
                // so unrelated graphs mentioning `prior` never cause ambiguity.
                if !state
                    .reads
                    .authenticated(prior.as_str(), dec_g.0.as_str(), dec_g.1)?
                    || !state.typed(prior, dec_g, RecordKind::ReviewDecision)?
                {
                    expected = ExpectedMap::Unknown;
                    continue;
                }
                let Some(disp_iri) = state.iri(prior, &ev("disposition"), dec_g)? else {
                    expected = ExpectedMap::Unknown;
                    continue;
                };
                if visibility.is_some()
                    && (!triple_visible_in_views(
                        &mut read_seen,
                        &mut write_seen,
                        prior.as_str(),
                        "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                        &decision_class,
                        dec_g.0.as_str(),
                    )? || !triple_visible_in_views(
                        &mut read_seen,
                        &mut write_seen,
                        prior.as_str(),
                        &ev("disposition"),
                        &Term::NamedNode(disp_iri.clone()),
                        dec_g.0.as_str(),
                    )?)
                {
                    return Err(hidden_or_missing_policy(policy_name));
                }
                match Disposition::from_iri(disp_iri.as_str()) {
                    Some(Disposition::Accepted) => {
                        expected = ExpectedMap::Required;
                        break;
                    }
                    Some(_) => {}
                    None => expected = ExpectedMap::Unknown,
                }
            }
        }
        match expected {
            ExpectedMap::None => {}
            ExpectedMap::Required => {
                return Err(managed(
                    ManagedErrorKind::ImmutableRecordConflict,
                    format!(
                        "map revision from replayed operation <{}> is missing or not authenticated",
                        probe_operation_iri.as_str()
                    ),
                ));
            }
            ExpectedMap::Unknown => {
                let exact_protected_maps = expected_maps.is_some_and(|mg| mg.1.is_some());
                if !exact_protected_maps {
                    return Err(managed(
                        ManagedErrorKind::ImmutableRecordConflict,
                        format!(
                            "map revision from replayed operation <{}> cannot be verified",
                            probe_operation_iri.as_str()
                        ),
                    ));
                }
            }
        }
    }
    Ok((out, map_revision))
}

pub(super) struct ReviewRequest<'a> {
    pub(super) catalog: Option<&'a Catalog>,
    pub(super) main: &'a Dataset,
    pub(super) logical: &'a Dataset,
    pub(super) policy_name: &'a str,
    pub(super) policy_version: u32,
    pub(super) decisions: &'a [DecisionInput],
    pub(super) options: &'a Options,
    pub(super) control: &'a Control,
}

/// Append `decisions` under the review policy `policy_name` of the evidence settings, as
/// one commit of the evidence owner on `logical`, which is `main` or one of its branches.
/// `read` is asked what the caller may read on a dataset and branch, by their current
/// names, as [`Resolution::all`] describes.
///
/// `options.if_head` is required, and every read is made at that head. The caller needs
/// update and read grants on the policy's decisions, supports and output graphs, read
/// access to each target and, for an acceptance, to every evidence link of the target
/// with its reference and what that names, and to every negative claim of the same
/// proposition in the policy's evidence boundary. Such a record it cannot read answers
/// as the target being unavailable.
///
/// Refusals, which write nothing: invalid input, `policy-changed` for another policy
/// version, `head-changed`, `evidence-unavailable` for a target that is unreadable,
/// missing or outside the policy's boundary, `target-changed` for another target digest,
/// `decision-superseded` when `supersedes` is not the target's current decision,
/// `target-withdrawn` for an acceptance of a withdrawn claim, `evidence-conflict` for an
/// acceptance a `refuse` policy meets with contrary evidence, `projection-unavailable`
/// when a protection of the policy's projection changed, `idempotency-conflict` and
/// `authority-changed`.
#[allow(clippy::too_many_arguments)]
pub fn review(
    catalog: Option<&Catalog>,
    main: &Dataset,
    logical: &Dataset,
    policy_name: &str,
    policy_version: u32,
    decisions: &[DecisionInput],
    options: &Options,
    read: &mut dyn FnMut(&Dataset, &str) -> Option<Arc<GraphAccess>>,
    control: &Control,
) -> Result<Reviewed> {
    review_inner(
        ReviewRequest {
            catalog,
            main,
            logical,
            policy_name,
            policy_version,
            decisions,
            options,
            control,
        },
        read,
        false,
    )
    .map(|r| r.reviewed)
}

pub(super) fn review_for_contract(
    req: ReviewRequest<'_>,
    read: &mut dyn FnMut(&Dataset, &str) -> Option<Arc<GraphAccess>>,
) -> Result<ReviewReceipt> {
    review_inner(req, read, true)
}

fn review_inner(
    req: ReviewRequest<'_>,
    read: &mut dyn FnMut(&Dataset, &str) -> Option<Arc<GraphAccess>>,
    uniform_policy_refusal: bool,
) -> Result<ReviewReceipt> {
    let ReviewRequest {
        catalog,
        main,
        logical,
        policy_name,
        policy_version,
        decisions,
        options,
        control,
    } = req;
    control.check()?;
    check_store(main, logical)?;
    let Some(if_head) = options.if_head else {
        return Err(Error::invalid(
            "ifHead: a review names the branch head it was prepared at",
        ));
    };
    if decisions.is_empty() || decisions.len() > MAX_DECISIONS {
        return Err(Error::invalid(format!(
            "decisions: a review holds 1 to {MAX_DECISIONS} decisions"
        )));
    }
    unique(
        "decisions",
        decisions.iter().map(|d| (d.key.as_str(), &d.target)),
    )?;
    let (settings, settings_bytes) = settings_of(main)?;
    if !settings.enabled {
        return Err(managed(
            ManagedErrorKind::UnsupportedProfile,
            "the evidence profile is not enabled in this dataset",
        ));
    }
    let access = match branch_name(main, logical)? {
        Some(b) => read(main, &b),
        None => None,
    };
    let store = logical.store();
    let branch = store.branch_id();
    let head = store.snapshot();
    // Validate snapshot bindings and bind undecided guards against the selected head
    // before checking current policy graph visibility or disclosing policy versions.
    let mask_preparation =
        crate::access::Preparation::new(control.clone(), super::resolve::MEMORY_BYTES)?;
    let prepared_vis = if uniform_policy_refusal {
        Some(
            ReplayVisibility {
                access: access.as_ref(),
                write_access: options.write.as_ref(),
                head: &head,
                mask_preparation: &mask_preparation,
            }
            .prepare()?,
        )
    } else {
        None
    };
    if let Some(matching) = settings.matching_policies.get(policy_name) {
        if let Some(vis) = prepared_vis.as_ref() {
            for g in identity::required_graphs(&settings, matching) {
                if !vis.graph_visible(&g) {
                    return Err(hidden_or_missing_policy(policy_name));
                }
            }
        }
        return identity::review_with_stamp(
            identity::IdentityReviewInput {
                catalog,
                main,
                logical,
                request: identity::Request {
                    name: policy_name,
                    policy: matching,
                    settings: &settings,
                    settings_bytes: &settings_bytes,
                    version: policy_version,
                    if_head,
                    candidates: MAX_EVIDENCE,
                },
                decisions,
                options,
                control,
            },
            identity::IdentityReviewStamp {
                access,
                head,
                mask_preparation: &mask_preparation,
                prepared_vis,
                uniform_policy_refusal,
            },
            read,
        );
    }
    let Some(policy) = settings.policies.get(policy_name) else {
        return Err(if uniform_policy_refusal {
            hidden_or_missing_policy(policy_name)
        } else {
            Error::invalid(format!(
                "policy: the evidence settings name no review policy {policy_name}"
            ))
        });
    };
    if let Some(vis) = prepared_vis.as_ref() {
        for g in [&policy.decisions, &policy.supports, &policy.output] {
            if !vis.graph_visible(g) {
                return Err(hidden_or_missing_policy(policy_name));
            }
        }
    }
    if policy.version != policy_version {
        return Err(managed(
            ManagedErrorKind::PolicyChanged,
            format!(
                "policyVersion: policy {policy_name} is at version {}, not {policy_version}",
                policy.version
            ),
        ));
    }
    let output = NamedNode::new(policy.output.as_str())
        .map_err(|e| Error::invalid(format!("policy output graph: {e}")))?;
    let resolved_policy = super::contract::ResolvedPolicyRef {
        name: policy_name.to_string(),
        iri: policy_iri(policy_name),
        version: policy.version,
        output,
        kind: super::contract::PolicyKind::Review,
    };
    let operation = operation(main, options)?;
    let payload = rv::review_payload_digest(policy_name, policy_version, decisions, control)?;
    for g in [&policy.decisions, &policy.supports, &policy.output] {
        let g = NamedNode::new(g.as_str()).map_err(|e| Error::invalid(e.to_string()))?;
        if let Some(vis) = prepared_vis.as_ref() {
            vis.check_writable(&g)?;
            vis.check_readable(&g)?;
        } else {
            writable(options.write.as_ref(), &g)?;
            readable(access.as_ref(), &g)?;
        }
    }
    let capability = capability(logical, operation, &settings_bytes)?;
    let p = PolicyGraphs::new(policy_name, policy, &capability)?;
    let nonces = p.protected()?;
    let preparation = crate::access::Preparation::new(control.clone(), READS_BYTES)?;
    // The preconditions read the stored decisions; this operation's supersessions
    // count once they have all been checked.
    let mut state = State {
        reads: Reads::new(&preparation, &head),
        seen: None,
        claim_graphs: claim_graphs(&settings, &capability),
        superseded: BTreeSet::new(),
        withdrawn: BTreeSet::new(),
    };
    let records = record_graph_nonces(&settings, &capability);
    // A repeated key answers the first receipt before anything else is read.
    if options.idempotency_key.is_some() {
        let probe = Batch {
            operation,
            operation_iri: operation_iri(operation),
            payload_digest: payload,
            principal: options.principal.clone(),
            idempotency_key: options.idempotency_key.clone(),
            used: None,
            graphs: Vec::new(),
            records: Vec::new(),
        };
        let found = state.reads.operation(&probe.operation_iri, &records)?;
        if let Some(ReplayedOp {
            commit,
            branch: recorded_branch,
            ended_at_ms,
        }) = replayed(found, &probe)?
        {
            check_authority(options.authority.as_ref())?;
            let origin_branch = recorded_branch.unwrap_or(branch);
            if prepared_vis.is_none() {
                if let Some(a) = access.as_deref() {
                    a.validate_bound_snapshot(&head)?;
                }
                if let Some(w) = options.write.as_deref() {
                    w.validate_bound_snapshot(&head)?;
                }
            }
            let replay_info = if let Some(vis) = prepared_vis.as_ref() {
                resolve_replay_policy(ReplayPolicyQuery {
                    main,
                    logical,
                    origin_branch,
                    commit,
                    policy_name,
                    policy_version,
                    preparation: &preparation,
                    visibility: vis,
                })?
            } else {
                None
            };
            let (out, map_revision) = match &replay_info {
                Some(info) if info.policy.kind == super::contract::PolicyKind::Matching => {
                    let dec_g = (
                        info.decisions.clone(),
                        capability.protection(info.decisions.as_str()),
                    );
                    let maps_node = info.maps.clone().unwrap_or_else(|| p.supports.0.clone());
                    let maps_g = (maps_node.clone(), capability.protection(maps_node.as_str()));
                    verify_replayed_matching_decisions(
                        &mut state,
                        ReplayDecisionsRequest {
                            main,
                            options,
                            control,
                            settings: &settings,
                            capability: &capability,
                            records: &records,
                            policy_name,
                            policy_version,
                            operation,
                            probe_operation_iri: &probe.operation_iri,
                            decisions,
                            expected_decisions: Some(&dec_g),
                            visibility: prepared_vis.as_ref(),
                        },
                        Some(&maps_g),
                        &preparation,
                    )?
                }
                Some(info) => {
                    let dec_g = (
                        info.decisions.clone(),
                        capability.protection(info.decisions.as_str()),
                    );
                    let sup_g = info
                        .supports
                        .as_ref()
                        .map(|sup| (sup.clone(), capability.protection(sup.as_str())));
                    let out = verify_replayed_review_decisions(
                        &mut state,
                        ReplayDecisionsRequest {
                            main,
                            options,
                            control,
                            settings: &settings,
                            capability: &capability,
                            records: &records,
                            policy_name,
                            policy_version,
                            operation,
                            probe_operation_iri: &probe.operation_iri,
                            decisions,
                            expected_decisions: Some(&dec_g),
                            visibility: prepared_vis.as_ref(),
                        },
                        sup_g.as_ref().or(Some(&p.supports)),
                    )?;
                    (out, None)
                }
                None => {
                    let expected_dec = (!uniform_policy_refusal).then_some(&p.decisions);
                    let expected_sup = (!uniform_policy_refusal).then_some(&p.supports);
                    let out = verify_replayed_review_decisions(
                        &mut state,
                        ReplayDecisionsRequest {
                            main,
                            options,
                            control,
                            settings: &settings,
                            capability: &capability,
                            records: &records,
                            policy_name,
                            policy_version,
                            operation,
                            probe_operation_iri: &probe.operation_iri,
                            decisions,
                            expected_decisions: expected_dec,
                            visibility: prepared_vis.as_ref(),
                        },
                        expected_sup,
                    )?;
                    (out, None)
                }
            };
            let receipt = ReviewReceipt {
                reviewed: Reviewed {
                    operation: probe.operation_iri,
                    committed: false,
                    replayed: true,
                    commit,
                    branch: origin_branch,
                    decisions: out,
                    changed: Changed::default(),
                    map_revision,
                    preview: None,
                },
                commit_time_ms: ended_at_ms,
                policy: replay_info.map(|info| info.policy),
            };
            check_authority(options.authority.as_ref())?;
            return Ok(receipt);
        }
    }
    if head.commit != if_head {
        return Err(managed(
            ManagedErrorKind::HeadChanged,
            format!(
                "ifHead: the head of the branch is commit {}, not {if_head}",
                head.commit
            ),
        ));
    }
    let masked = match prepared_vis {
        Some(vis) if access.as_deref().is_some_and(|a| !a.reads_everything()) => {
            vis.into_read_view()
        }
        Some(_) => None,
        None => caller_view(access.as_ref(), &head, &mask_preparation)?,
    };
    state.seen = masked
        .as_ref()
        .map(|v| Reads::from_prepared(&mask_preparation, v));
    state.check_projection(&p, None)?;
    let mut resolution = Resolution::new(control.clone())?;
    let mut evidence = Evidence {
        resolution: &mut resolution,
        catalog,
        main,
        logical,
        access: access.clone(),
        read,
        count: 0,
    };
    let retained = crate::access::Preparation::new(control.clone(), super::resolve::MEMORY_BYTES)?;
    let mut held = Vec::new();
    let mut pending = Vec::with_capacity(decisions.len());
    for d in decisions {
        control.check()?;
        let target = evidence.record(
            &d.key,
            &d.target,
            &[RecordKind::Claim, RecordKind::Assessment],
        )?;
        let Some(tg) = p.boundary.iter().find(|(g, _)| *g == target.graph).cloned() else {
            return Err(unavailable(&d.key));
        };
        if target.record_digest != Some(d.target_digest) {
            return Err(managed(
                ManagedErrorKind::TargetChanged,
                format!(
                    "{}: the target's record digest is not the one the review names",
                    d.key
                ),
            ));
        }
        let current = state.current(&d.target, &p.policy_iri, &p.decisions)?;
        if current.len() > 1 {
            return Err(managed(
                ManagedErrorKind::ImmutableRecordConflict,
                format!("{}: the target has more than one current decision", d.key),
            ));
        }
        if current.first() != d.supersedes.as_ref() {
            return Err(managed(
                ManagedErrorKind::DecisionSuperseded,
                format!(
                    "{}: supersedes does not name the target's current decision under policy {policy_name}",
                    d.key
                ),
            ));
        }
        let is_claim = target.kind == RecordKind::Claim;
        let accepted = d.disposition == Disposition::Accepted;
        if accepted {
            state.visible(&d.key, &d.target, &tg.0)?;
        }
        if accepted && is_claim && state.withdrawal(&d.target, &tg)?.is_some() {
            return Err(managed(
                ManagedErrorKind::TargetWithdrawn,
                format!("{}: the claim occurrence was withdrawn", d.key),
            ));
        }
        let mut item = Pending {
            is_claim,
            facts: None,
            not_projected: None,
            contrary_links: Vec::new(),
            negative_claims: Vec::new(),
        };
        if accepted {
            item.contrary_links = evidence.links(&mut state, &d.key, &d.target, &p.boundary)?;
        }
        if accepted && is_claim {
            let facts = claim_facts(&mut state, &d.target, &tg)?;
            item.not_projected = if !facts.positive {
                Some(NOTES[0])
            } else if !facts
                .kind
                .is_some_and(|k| policy.admitted_kinds.contains(&k))
            {
                Some(NOTES[1])
            } else if facts.proposition.is_none() {
                Some(NOTES[2])
            } else {
                let mut missing = None;
                for predicate in &policy.required_scope {
                    let (v, _) = state.reads.objects_up_to(
                        d.target.as_str(),
                        predicate,
                        tg.0.as_str(),
                        1,
                    )?;
                    if v.is_empty() {
                        missing = Some(NOTES[3]);
                        break;
                    }
                }
                missing
            };
            if item.not_projected.is_none() {
                // every negative occurrence of the same proposition in the boundary
                // can change the answer, so the reviewer must be able to read it
                let tt = Term::Triple(Box::new(facts.proposition.clone().expect("checked")));
                for g in &p.boundary {
                    let (candidates, more) = state.candidates(RDF_REIFIES, &tt, g)?;
                    for other in candidates {
                        if other == d.target || !state.typed(&other, g, RecordKind::Claim)? {
                            continue;
                        }
                        if !claim_facts(&mut state, &other, g)?.negative {
                            continue;
                        }
                        evidence
                            .record(&d.key, &other, &[RecordKind::Claim])
                            .map_err(|e| hidden(&d.key, e))?;
                        state.visible(&d.key, &other, &g.0)?;
                        if state.withdrawal(&other, g)?.is_none() {
                            item.negative_claims.push(other);
                        }
                    }
                    if more {
                        return Err(incomplete("the claims of a proposition"));
                    }
                }
            }
            if let Some(t) = &facts.proposition {
                // the proposition is kept until the commit, and copied for its support
                // and output changes
                let bytes = (t.to_string().len() as u64).saturating_mul(4);
                held.push(
                    retained
                        .reserve(bytes)
                        .map_err(|_| incomplete("the propositions of the acceptances"))?,
                );
            }
            item.facts = Some(facts);
        } else if accepted {
            item.not_projected = Some(NOTES[4]);
        }
        pending.push(item);
    }
    drop(evidence);
    state.superseded = decisions
        .iter()
        .filter_map(|d| d.supersedes.clone())
        .collect();
    // Conflicts are decided against the batch's final decisions, so the order of the
    // decisions in the request cannot change the answer.
    let in_batch: BTreeMap<&NamedNode, Disposition> = decisions
        .iter()
        .map(|d| (&d.target, d.disposition))
        .collect();
    let mut conflicts: Vec<Vec<NamedNode>> = Vec::with_capacity(decisions.len());
    for (d, item) in decisions.iter().zip(&pending) {
        let mut found = item.contrary_links.clone();
        if d.disposition == Disposition::Accepted && item.is_claim && item.not_projected.is_none() {
            for other in &item.negative_claims {
                let rejected = match in_batch.get(other) {
                    Some(disposition) => *disposition == Disposition::Rejected,
                    None => {
                        let current = state.current(other, &p.policy_iri, &p.decisions)?;
                        match current.first() {
                            Some(c) => {
                                state.disposition(c, &p.decisions)? == Some(Disposition::Rejected)
                            }
                            None => false,
                        }
                    }
                };
                if !rejected {
                    found.push(other.clone());
                }
            }
        } else {
            found.clear();
        }
        if !found.is_empty() && p.mode == ConflictMode::Refuse {
            return Err(managed(
                ManagedErrorKind::EvidenceConflict,
                format!(
                    "{}: contrary evidence meets the acceptance, and policy {policy_name} refuses conflicts",
                    d.key
                ),
            ));
        }
        conflicts.push(canonical(found));
    }
    // The records.
    let mut batch = Batch {
        operation,
        operation_iri: operation_iri(operation),
        payload_digest: payload,
        principal: options.principal.clone(),
        idempotency_key: options.idempotency_key.clone(),
        used: None,
        graphs: vec![p.decisions.0.clone()],
        records: Vec::new(),
    };
    let mut decided = Vec::with_capacity(decisions.len());
    let mut changed = Changed::default();
    let mut touched: Vec<Triple> = Vec::new();
    let mut owned_now: HashSet<Triple> = HashSet::new();
    for ((d, item), found) in decisions.iter().zip(&pending).zip(conflicts) {
        let note = item
            .not_projected
            .filter(|_| d.disposition == Disposition::Accepted);
        let record = rv::decision_record(
            main.dataset_id(),
            &options.principal,
            operation,
            policy_name,
            policy_version,
            d,
            note,
            &p.decisions.0,
            control,
        )?;
        let iri = record.iri.clone();
        batch.records.push(record);
        // the supports of the superseded decision end with it
        if let Some(prior) = &d.supersedes {
            for s in state.supports_by(&ev("decision"), prior, &p)? {
                let Some(t) = state.supported(&s, &p)? else {
                    continue;
                };
                // live apart from this operation's supersessions
                let mut superseded = std::mem::take(&mut state.superseded);
                let before = state.live(&s, &p);
                std::mem::swap(&mut state.superseded, &mut superseded);
                if before? {
                    changed.supports_ended.push(s);
                    touched.push(t);
                }
            }
        }
        let mut support = None;
        let projected =
            d.disposition == Disposition::Accepted && item.is_claim && item.not_projected.is_none();
        if projected {
            let triple = item
                .facts
                .as_ref()
                .and_then(|f| f.proposition.clone())
                .expect("checked");
            let s = rv::support_record(
                main.dataset_id(),
                &options.principal,
                &format!("{}.support", d.key),
                &iri,
                &d.target,
                policy_name,
                &p.output.0,
                &triple,
                &found,
                &p.supports.0,
                control,
            )?;
            support = Some(s.iri.clone());
            changed.supports_added.push(s.iri.clone());
            batch.records.push(s);
            owned_now.insert(triple.clone());
            touched.push(triple);
        }
        decided.push(Decided {
            key: d.key.clone(),
            iri,
            target: d.target.clone(),
            disposition: d.disposition,
            supersedes: d.supersedes.clone(),
            support,
            not_projected: if d.disposition == Disposition::Accepted {
                item.not_projected
            } else {
                None
            },
            conflicts: if projected { found } else { Vec::new() },
        });
    }
    let mut skip = vec![false; batch.records.len()];
    if !changed.supports_added.is_empty() {
        let record = rv::projection_record(
            main.dataset_id(),
            policy_name,
            policy_version,
            &p.output.0,
            p.mode,
            nonces,
            &p.supports.0,
            control,
        )?;
        let protected_graphs = protected_managed_graphs(&settings, &capability);
        let protected_refs: Vec<(&str, Uuid)> = protected_graphs
            .iter()
            .map(|(g, n)| (g.as_str(), *n))
            .collect();
        state.check_same_version_drift(
            main.dataset_id(),
            &p,
            policy_version,
            &settings,
            &protected_refs,
            control,
        )?;
        state.check_output_record_history(&p)?;
        let existing = state.check_projection(&p, Some((policy_version, &record)))?;
        batch.records.push(record);
        skip.push(existing);
        batch.graphs.push(p.supports.0.clone());
        batch.graphs.sort();
        batch.graphs.dedup();
    }
    let changes = output_changes(&mut state, &p, touched, &owned_now, &mut changed)?;
    check_identities(&mut state, &batch, &records, &skip)?;
    drop(state);
    let committed = publish(PublishCommit {
        main,
        logical,
        capability,
        expected: if_head,
        expected_generation: None,
        batch: &batch,
        skip: &skip,
        raw_deletes: &[],
        changes: &changes,
        options,
        control,
    })?;
    drop(held);
    Ok(ReviewReceipt {
        reviewed: Reviewed {
            operation: batch.operation_iri.clone(),
            committed: committed.committed,
            replayed: false,
            commit: committed.commit,
            branch,
            decisions: decided,
            changed,
            map_revision: None,
            preview: committed.preview,
        },
        commit_time_ms: committed.timestamp_ms,
        policy: Some(resolved_policy),
    })
}

/// `conflicts` sorted by IRI without repeats, the order a recorded support's
/// `ev:conflictsWith` is answered in.
fn canonical(mut conflicts: Vec<NamedNode>) -> Vec<NamedNode> {
    conflicts.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    conflicts.dedup();
    conflicts
}

/// The reasons an acceptance does not project its claim, as `ev:projectionNote` records
/// them.
const NOTES: [&str; 5] = [
    "the claim is not positive",
    "the policy does not admit the claim's kind",
    "the claim reifies no ground triple",
    "the claim lacks a scope the policy requires",
    "only claims are projected",
];

/// The caller's controlled view of `head` when its access hides triples, `None` when
/// the unmasked head shows exactly what it may read in a readable graph.
fn caller_view(
    access: Option<&Arc<GraphAccess>>,
    head: &Arc<crate::store::Snapshot>,
    preparation: &crate::access::Preparation,
) -> Result<Option<crate::access::PreparedView>> {
    match access.filter(|a| !a.reads_everything()) {
        None => Ok(None),
        Some(a) => a
            .masked_controlled(head, preparation)
            .map(Some)
            .map_err(|e| match e {
                Error::Unsupported(m) => managed(ManagedErrorKind::IncompleteEvidence, m),
                e => e,
            }),
    }
}

/// The caller's controlled view over an evidence view when its access restricts reads.
fn caller_view_evidence(
    access: Option<&Arc<GraphAccess>>,
    view: &sparkles_core::store::BoundEvidenceView,
    preparation: &crate::access::Preparation,
) -> Result<Option<crate::access::PreparedView>> {
    match access.filter(|a| !a.reads_everything()) {
        None => Ok(None),
        Some(a) => view
            .prepare_view(a.clone(), preparation)
            .map(Some)
            .map_err(|e| match e {
                Error::Unsupported(m) => managed(ManagedErrorKind::IncompleteEvidence, m),
                e => e,
            }),
    }
}

/// The proposal graphs of `settings`, where claims and their withdrawals are.
fn claim_graphs(settings: &Settings, capability: &ManagedWrite) -> Vec<G> {
    settings
        .proposals
        .iter()
        .filter_map(|g| NamedNode::new(g.as_str()).ok())
        .map(|g| {
            let n = capability.protection(g.as_str());
            (g, n)
        })
        .collect()
}

fn protected_managed_graphs(settings: &Settings, capability: &ManagedWrite) -> Vec<(String, Uuid)> {
    settings
        .managed_graphs()
        .into_iter()
        .filter(|g| !capability.is_projection_only(g))
        .filter_map(|g| capability.protection(&g).map(|n| (g, n)))
        .collect()
}

/// The non-`projection_only` projection graphs of `settings` with their current
/// protection nonces under `capability` (former record graphs moved into `projections`
/// without detaching, or legacy pre-format-4 outputs not yet upgraded). Dedicated
/// `projection_only` outputs never accepted `publish_quads` and are skipped.
fn projection_graph_nonces(settings: &Settings, capability: &ManagedWrite) -> Vec<G> {
    settings
        .projections
        .iter()
        .filter(|g| !capability.is_projection_only(g))
        .filter_map(|g| NamedNode::new(g.as_str()).ok())
        .map(|g| {
            let n = capability.protection(g.as_str());
            (g, n)
        })
        .collect()
}

fn ambiguous_legacy_replay() -> Error {
    managed(
        ManagedErrorKind::ImmutableRecordConflict,
        "the original reconciliation receipt cannot be identified in legacy projection history",
    )
}

/// Refuse when a record identity the operation mints already has content in a record
/// graph, unless `skip` leaves it out as an equal authenticated record, so that content
/// planted under a predictable identity is never authenticated by a later write.
fn check_identities(
    state: &mut State<'_>,
    batch: &Batch,
    records: &[G],
    skip: &[bool],
) -> Result<()> {
    use sparkles_core::evidence::write::ExistingRecord;
    for (i, r) in batch.records.iter().enumerate() {
        if skip.get(i).copied().unwrap_or(false) {
            continue;
        }
        if !matches!(state.reads.record(&r.iri, records)?, ExistingRecord::Absent) {
            return Err(managed(
                ManagedErrorKind::ImmutableRecordConflict,
                format!(
                    "{}: <{}> is already recorded with other content",
                    r.key,
                    r.iri.as_str()
                ),
            ));
        }
    }
    Ok(())
}

/// The insertions and deletions in `p.output` that leave exactly the triples a live
/// support owns among `touched`, given that this operation's new supports own
/// `owned_now`.
fn output_changes(
    state: &mut State<'_>,
    p: &PolicyGraphs,
    mut touched: Vec<Triple>,
    owned_now: &HashSet<Triple>,
    changed: &mut Changed,
) -> Result<Vec<(Quad, bool)>> {
    // a stable order, so that a preview and the changes list are deterministic
    touched.sort_by_cached_key(|t| t.to_string());
    touched.dedup();
    let mut out = Vec::new();
    for t in touched {
        let owned = owned_now.contains(&t) || state.owned(&t, p)?;
        let NamedOrBlankNode::NamedNode(s) = &t.subject else {
            continue;
        };
        let present = state.reads.contains(
            s.as_str(),
            t.predicate.as_str(),
            &t.object,
            p.output.0.as_str(),
        )?;
        let change = ProjectionChange {
            output: p.output.0.clone(),
            triple: t.clone(),
        };
        if owned && !present {
            out.push((output_quad(&t, &p.output.0), true));
            changed.inserted.push(change);
        } else if !owned && present {
            out.push((output_quad(&t, &p.output.0), false));
            changed.removed.push(change);
        }
    }
    Ok(out)
}

/// The record-role graphs of `settings` with their nonces under `capability`.
fn record_graph_nonces(settings: &Settings, capability: &ManagedWrite) -> Vec<G> {
    super::propose::record_graphs(settings)
        .into_iter()
        .map(|g| {
            let n = capability.protection(g.as_str());
            (g, n)
        })
        .collect()
}

// ---------------------------------------------------------------- withdraw -------

/// Withdraw the claim occurrences `withdrawals` as one commit of the evidence owner on
/// `logical`. Each withdrawal is a record in the claim's own graph with
/// `prov:invalidatedAtTime`, the commit's time, and makes no contrary claim. The
/// supports of the claims stop being live, and each projected triple left without a
/// live support leaves its output graph. A claim that is already withdrawn is reported
/// as existing and not withdrawn again.
///
/// The caller needs update grants on each claim's graph, read access to each claim, and
/// read and update grants on the output graph and read grants on the decisions and
/// supports graphs of every review policy, since a support admitted under an earlier
/// policy version ends with its claim whatever the boundary is now.
/// `options.if_head` is optional, and the head the reads were made at must still be the
/// head when the commit is made, or the answer is `head-changed`.
///
/// Refusals, which write nothing: invalid input, `head-changed`,
/// `evidence-unavailable`, `target-changed`, `projection-unavailable`,
/// `idempotency-conflict` and `authority-changed`.
pub fn withdraw(
    main: &Dataset,
    logical: &Dataset,
    withdrawals: &[WithdrawalInput],
    options: &Options,
    read: &mut dyn FnMut(&Dataset, &str) -> Option<Arc<GraphAccess>>,
    control: &Control,
) -> Result<Withdrawn> {
    withdraw_for_contract(main, logical, withdrawals, options, read, control).map(|r| r.withdrawn)
}

pub(super) fn withdraw_for_contract(
    main: &Dataset,
    logical: &Dataset,
    withdrawals: &[WithdrawalInput],
    options: &Options,
    read: &mut dyn FnMut(&Dataset, &str) -> Option<Arc<GraphAccess>>,
    control: &Control,
) -> Result<WithdrawReceipt> {
    control.check()?;
    check_store(main, logical)?;
    if withdrawals.is_empty() || withdrawals.len() > MAX_DECISIONS {
        return Err(Error::invalid(format!(
            "withdrawals: a request holds 1 to {MAX_DECISIONS} withdrawals"
        )));
    }
    unique(
        "withdrawals",
        withdrawals.iter().map(|w| (w.key.as_str(), &w.target)),
    )?;
    let (settings, settings_bytes) = settings_of(main)?;
    if !settings.enabled {
        return Err(managed(
            ManagedErrorKind::UnsupportedProfile,
            "the evidence profile is not enabled in this dataset",
        ));
    }
    let operation = operation(main, options)?;
    let payload = rv::withdrawal_payload_digest(withdrawals, control)?;
    let access = match branch_name(main, logical)? {
        Some(b) => read(main, &b),
        None => None,
    };
    let capability = capability(logical, operation, &settings_bytes)?;
    let store = logical.store();
    let branch = store.branch_id();
    let head = store.snapshot();
    let preparation = crate::access::Preparation::new(control.clone(), READS_BYTES)?;
    let mut state = State {
        reads: Reads::new(&preparation, &head),
        seen: None,
        claim_graphs: claim_graphs(&settings, &capability),
        superseded: BTreeSet::new(),
        withdrawn: withdrawals.iter().map(|w| w.target.clone()).collect(),
    };
    let records = record_graph_nonces(&settings, &capability);
    let mut resolution = Resolution::new(control.clone())?;
    // Each claim, readable by the caller and of the digest the request names.
    let mut graphs: BTreeMap<String, NamedNode> = BTreeMap::new();
    let mut targets = Vec::with_capacity(withdrawals.len());
    for w in withdrawals {
        control.check()?;
        let found = resolution.record(
            &w.key,
            main,
            logical,
            access.clone(),
            &RecordRequest {
                iri: w.target.clone(),
                kinds: vec![RecordKind::Claim],
                content_digest: None,
            },
        )?;
        if found.record_digest != Some(w.target_digest) {
            return Err(managed(
                ManagedErrorKind::TargetChanged,
                format!(
                    "{}: the claim's record digest is not the one the withdrawal names",
                    w.key
                ),
            ));
        }
        writable(options.write.as_ref(), &found.graph)?;
        graphs.insert(found.graph.as_str().to_string(), found.graph.clone());
        targets.push(found.graph);
    }
    // Every policy, decided statically: a support admitted under an earlier version
    // whose boundary no longer holds the claim's graph still ends with the claim.
    let mut policies = Vec::new();
    for (name, policy) in &settings.policies {
        let p = PolicyGraphs::new(name, policy, &capability)?;
        writable(options.write.as_ref(), &p.output.0)?;
        for g in [&p.decisions.0, &p.supports.0, &p.output.0] {
            readable(access.as_ref(), g)?;
        }
        policies.push(p);
    }
    let mut batch = Batch {
        operation,
        operation_iri: operation_iri(operation),
        payload_digest: payload,
        principal: options.principal.clone(),
        idempotency_key: options.idempotency_key.clone(),
        used: None,
        graphs: graphs.values().cloned().collect(),
        records: Vec::new(),
    };
    if options.idempotency_key.is_some() {
        let found = state.reads.operation(&batch.operation_iri, &records)?;
        if let Some(ReplayedOp {
            commit,
            branch: recorded_branch,
            ended_at_ms,
        }) = replayed(found, &batch)?
        {
            let mut out = Vec::new();
            for (w, g) in withdrawals.iter().zip(&targets) {
                let r = rv::withdrawal_record(
                    main.dataset_id(),
                    &options.principal,
                    operation,
                    w,
                    g,
                    control,
                )?;
                let protected: G = (g.clone(), capability.protection(g.as_str()));
                let ours = match state.reads.record(&r.iri, &records)? {
                    sparkles_core::evidence::write::ExistingRecord::Present {
                        graph,
                        digest,
                        authenticated: true,
                    } if graph == *g && digest == Some(r.digest) => true,
                    sparkles_core::evidence::write::ExistingRecord::Absent => {
                        if state.withdrawal(&w.target, &protected)?.is_none() {
                            return Err(managed(
                                ManagedErrorKind::ImmutableRecordConflict,
                                format!(
                                    "{}: withdrawal for <{}> from replayed operation <{}> is not authenticated",
                                    w.key,
                                    w.target.as_str(),
                                    batch.operation_iri.as_str()
                                ),
                            ));
                        }
                        false
                    }
                    _ => {
                        return Err(managed(
                            ManagedErrorKind::ImmutableRecordConflict,
                            format!(
                                "{}: withdrawal <{}> from replayed operation <{}> is not authenticated",
                                w.key,
                                r.iri.as_str(),
                                batch.operation_iri.as_str()
                            ),
                        ));
                    }
                };
                out.push(WithdrawnClaim {
                    key: w.key.clone(),
                    iri: ours.then_some(r.iri),
                    target: w.target.clone(),
                    existing: !ours,
                });
            }
            check_authority(options.authority.as_ref())?;
            return Ok(WithdrawReceipt {
                withdrawn: Withdrawn {
                    operation: batch.operation_iri,
                    committed: false,
                    replayed: true,
                    commit,
                    branch: recorded_branch.unwrap_or(branch),
                    withdrawals: out,
                    changed: Changed::default(),
                    preview: None,
                },
                commit_time_ms: ended_at_ms,
            });
        }
    }
    if let Some(expected) = options.if_head
        && head.commit != expected
    {
        return Err(managed(
            ManagedErrorKind::HeadChanged,
            format!(
                "ifHead: the head of the branch is commit {}, not {expected}",
                head.commit
            ),
        ));
    }
    for p in &policies {
        p.protected()?;
        state.check_projection(p, None)?;
    }
    for g in &batch.graphs {
        if capability.protection(g.as_str()).is_none() {
            return Err(managed(
                ManagedErrorKind::UnsupportedProfile,
                format!(
                    "graph <{}> is not protected by the evidence profile; record the evidence settings again",
                    g.as_str()
                ),
            ));
        }
    }
    let mut out = Vec::with_capacity(withdrawals.len());
    for (w, g) in withdrawals.iter().zip(&targets) {
        let protected: G = (g.clone(), capability.protection(g.as_str()));
        if state.withdrawal(&w.target, &protected)?.is_some() {
            out.push(WithdrawnClaim {
                key: w.key.clone(),
                iri: None,
                target: w.target.clone(),
                existing: true,
            });
            continue;
        }
        let r = rv::withdrawal_record(
            main.dataset_id(),
            &options.principal,
            operation,
            w,
            g,
            control,
        )?;
        out.push(WithdrawnClaim {
            key: w.key.clone(),
            iri: Some(r.iri.clone()),
            target: w.target.clone(),
            existing: false,
        });
        batch.records.push(r);
    }
    // The supports that were live before, which the withdrawals end.
    let mut changed = Changed::default();
    let mut changes = Vec::new();
    for p in &policies {
        let mut touched = Vec::new();
        for w in out.iter().filter(|w| !w.existing) {
            for s in state.supports_by(&ev("claim"), &w.target, p)? {
                let Some(t) = state.supported(&s, p)? else {
                    continue;
                };
                // live apart from this operation's withdrawals
                let before = {
                    let mut withdrawn = std::mem::take(&mut state.withdrawn);
                    let live = state.live(&s, p);
                    std::mem::swap(&mut state.withdrawn, &mut withdrawn);
                    live?
                };
                if before {
                    changed.supports_ended.push(s);
                    touched.push(t);
                }
            }
        }
        changes.extend(output_changes(
            &mut state,
            p,
            touched,
            &HashSet::new(),
            &mut changed,
        )?);
    }
    let skip = vec![false; batch.records.len()];
    check_identities(&mut state, &batch, &records, &skip)?;
    drop(state);
    let committed = publish(PublishCommit {
        main,
        logical,
        capability,
        expected: head.commit,
        expected_generation: None,
        batch: &batch,
        skip: &skip,
        raw_deletes: &[],
        changes: &changes,
        options,
        control,
    })?;
    Ok(WithdrawReceipt {
        withdrawn: Withdrawn {
            operation: batch.operation_iri.clone(),
            committed: committed.committed,
            replayed: false,
            commit: committed.commit,
            branch,
            withdrawals: out,
            changed,
            preview: committed.preview,
        },
        commit_time_ms: committed.timestamp_ms,
    })
}

// ------------------------------------------------------ reconcile projection -----

fn readable_optional(access: Option<&Arc<GraphAccess>>, g: &NamedNode) -> Result<()> {
    let term = Term::NamedNode(g.clone());
    match access {
        Some(a) if !a.readable(Some(&term)) => Err(Error::NotPermitted(format!(
            "read access to graph {term} required"
        ))),
        _ => Ok(()),
    }
}

fn budget_to_incomplete(e: Error) -> Error {
    match e {
        Error::BudgetExceeded(b) if b.kind != crate::error::BudgetKind::ServerMemory => managed(
            ManagedErrorKind::IncompleteEvidence,
            "the projection's records exceed the memory allowance, so nothing was written",
        ),
        other => other,
    }
}

fn cmp_subject(a: &NamedOrBlankNode, b: &NamedOrBlankNode) -> std::cmp::Ordering {
    match (a, b) {
        (NamedOrBlankNode::NamedNode(a), NamedOrBlankNode::NamedNode(b)) => {
            a.as_str().cmp(b.as_str())
        }
        (NamedOrBlankNode::NamedNode(_), NamedOrBlankNode::BlankNode(_)) => {
            std::cmp::Ordering::Less
        }
        (NamedOrBlankNode::BlankNode(_), NamedOrBlankNode::NamedNode(_)) => {
            std::cmp::Ordering::Greater
        }
        (NamedOrBlankNode::BlankNode(a), NamedOrBlankNode::BlankNode(b)) => {
            a.as_str().cmp(b.as_str())
        }
    }
}

fn cmp_literal(a: &oxrdf::Literal, b: &oxrdf::Literal) -> std::cmp::Ordering {
    fn dir_tag(l: &oxrdf::Literal) -> u8 {
        match l.direction() {
            None => 0,
            Some(oxrdf::BaseDirection::Ltr) => 1,
            Some(oxrdf::BaseDirection::Rtl) => 2,
        }
    }
    a.value()
        .cmp(b.value())
        .then_with(|| a.language().cmp(&b.language()))
        .then_with(|| dir_tag(a).cmp(&dir_tag(b)))
        .then_with(|| a.datatype().as_str().cmp(b.datatype().as_str()))
}

fn cmp_term(a: &Term, b: &Term) -> std::cmp::Ordering {
    fn tag(t: &Term) -> u8 {
        match t {
            Term::Literal(_) => 0,
            Term::NamedNode(_) => 1,
            Term::Triple(_) => 2,
            Term::BlankNode(_) => 3,
        }
    }
    tag(a).cmp(&tag(b)).then_with(|| match (a, b) {
        (Term::Literal(a), Term::Literal(b)) => cmp_literal(a, b),
        (Term::NamedNode(a), Term::NamedNode(b)) => a.as_str().cmp(b.as_str()),
        (Term::Triple(a), Term::Triple(b)) => cmp_triple(a, b),
        (Term::BlankNode(a), Term::BlankNode(b)) => a.as_str().cmp(b.as_str()),
        _ => std::cmp::Ordering::Equal,
    })
}

fn cmp_triple(a: &Triple, b: &Triple) -> std::cmp::Ordering {
    cmp_subject(&a.subject, &b.subject)
        .then_with(|| a.predicate.as_str().cmp(b.predicate.as_str()))
        .then_with(|| cmp_term(&a.object, &b.object))
}

/// Reconcile a review policy's accepted projection after a detach and new protection of
/// its decisions, supports or output graph, as one commit of the evidence owner on
/// `logical` (`main` or one of its branches).
///
/// Rebuilds the policy's output graph to hold exactly the triples owned by live
/// authenticated acceptance supports of the policy whose claims authenticate in a
/// configured proposal graph and have no authenticated withdrawal, or empties it when
/// none vouch. Records the current protection nonces in a fresh `ev:Projection` record
/// in the policy's supports graph that supersedes any prior unsuperseded projection
/// records of the policy, or reuses the active projection record (linking the operation
/// through `prov:used` for keyed replays) when the protections and output already match.
///
/// `policy_version` is optional; when supplied it must equal the policy's current
/// version or the operation refuses with `policy-changed`. `options.if_head` is
/// optional, and the head read must still be the writer's base when committing. The
/// caller needs update grants on the policy's supports and output graphs and unmasked
/// read grants on the policy's decisions, supports and output graphs and on every
/// configured proposal graph.
///
/// Refusals, which write nothing: invalid input (including a matching policy), missing
/// or masked grants, `unsupported-profile` when the profile is disabled or one of the
/// policy's graphs is still detached, `policy-changed`, `head-changed`,
/// `idempotency-conflict`, `immutable-record-conflict`, `incomplete-evidence`,
/// `projection-unavailable` when the policy's output or conflict mode changed without
/// raising its version under unchanged protections, and `authority-changed`.
pub fn reconcile_projection(
    main: &Dataset,
    logical: &Dataset,
    policy_name: &str,
    policy_version: Option<u32>,
    options: &Options,
    access: Option<Arc<GraphAccess>>,
    control: &Control,
) -> Result<ReconciledProjection> {
    reconcile_projection_with_budget(ReconcileBudgetRequest {
        main,
        logical,
        policy_name,
        policy_version,
        options,
        access,
        control,
        memory_bytes: super::resolve::MEMORY_BYTES,
    })
}

struct ReconcileBudgetRequest<'a> {
    main: &'a Dataset,
    logical: &'a Dataset,
    policy_name: &'a str,
    policy_version: Option<u32>,
    options: &'a Options,
    access: Option<Arc<GraphAccess>>,
    control: &'a Control,
    memory_bytes: u64,
}

fn reconcile_projection_with_budget(
    req: ReconcileBudgetRequest<'_>,
) -> Result<ReconciledProjection> {
    let ReconcileBudgetRequest {
        main,
        logical,
        policy_name,
        policy_version,
        options,
        access,
        control,
        memory_bytes,
    } = req;
    control.check()?;
    let preparation = crate::access::Preparation::new(control.clone(), memory_bytes)
        .map_err(budget_to_incomplete)?;
    let (reconciled, _response_held) = reconcile_projection_prepared(
        main,
        logical,
        policy_name,
        policy_version,
        options,
        access,
        &preparation,
        control,
    )?;
    Ok(reconciled)
}

/// Like [`reconcile_projection`], sharing a caller-owned [`crate::access::Preparation`]
/// (which may carry a server memory-pool grant) and returning the reservation that covers
/// the returned outcome and its formatted JSON response so HTTP callers keep it charged
/// until serialization finishes.
#[allow(clippy::too_many_arguments)]
pub fn reconcile_projection_prepared(
    main: &Dataset,
    logical: &Dataset,
    policy_name: &str,
    policy_version: Option<u32>,
    options: &Options,
    access: Option<Arc<GraphAccess>>,
    preparation: &crate::access::Preparation,
    control: &Control,
) -> Result<(ReconciledProjection, crate::access::Reservation)> {
    control.check()?;
    check_store(main, logical)?;
    let (settings, settings_bytes) = settings_of(main)?;
    if !settings.enabled {
        return Err(managed(
            ManagedErrorKind::UnsupportedProfile,
            "the evidence profile is not enabled in this dataset",
        ));
    }
    if settings.matching_policies.contains_key(policy_name) {
        return Err(Error::invalid(format!(
            "policy: {policy_name} is a matching policy, not a review policy"
        )));
    }
    let Some(policy) = settings.policies.get(policy_name) else {
        return Err(Error::invalid(format!(
            "policy: the evidence settings name no review policy {policy_name}"
        )));
    };
    if let Some(expected) = policy_version
        && policy.version != expected
    {
        return Err(managed(
            ManagedErrorKind::PolicyChanged,
            format!(
                "policyVersion: policy {policy_name} is at version {}, not {expected}",
                policy.version
            ),
        ));
    }
    let operation = operation(main, options)?;
    let payload = rv::reconcile_payload_digest(policy_name, policy_version, control)?;
    if access.as_ref().is_some_and(|a| a.hides_triples()) {
        return Err(Error::NotPermitted(
            "reconciling a projection requires unmasked access to its graphs".into(),
        ));
    }
    for g in [&policy.supports, &policy.output] {
        let g = NamedNode::new(g.as_str()).map_err(|e| Error::invalid(e.to_string()))?;
        writable(options.write.as_ref(), &g)?;
    }
    for g in [&policy.decisions, &policy.supports, &policy.output]
        .into_iter()
        .chain(settings.proposals.iter())
    {
        let g = NamedNode::new(g.as_str()).map_err(|e| Error::invalid(e.to_string()))?;
        readable_optional(access.as_ref(), &g)?;
    }
    let capability = capability(logical, operation, &settings_bytes)?;
    let p = PolicyGraphs::new(policy_name, policy, &capability)?;
    let nonces = p.protected()?;
    let store = logical.store();
    let branch = store.branch_id();
    let head = store.snapshot();

    struct ReconcileReady {
        batch: Batch,
        projection: NamedNode,
        vouched_supports: Vec<NamedNode>,
        changed: Changed,
        insert_quads: Vec<(Quad, bool)>,
        delete_ids: Vec<[sparkles_core::id::Id; 4]>,
        _vouched_held: crate::access::Reservation,
        _output_held: crate::access::Reservation,
        _diff_held: crate::access::Reservation,
        _batch_held: crate::access::Reservation,
        response_held: crate::access::Reservation,
    }

    enum ReconcilePlan {
        Replayed(Box<ReconciledProjection>, crate::access::Reservation),
        Ready(Box<ReconcileReady>),
    }

    let plan = (|| -> Result<ReconcilePlan> {
        let mut state = State {
            reads: Reads::new(preparation, &head),
            seen: None,
            claim_graphs: claim_graphs(&settings, &capability),
            superseded: BTreeSet::new(),
            withdrawn: BTreeSet::new(),
        };
        let record_graphs = record_graph_nonces(&settings, &capability);
        let projection_graphs = projection_graph_nonces(&settings, &capability);
        let op_iri = operation_iri(operation);
        if let Some(key) = &options.idempotency_key {
            let probe = Batch {
                operation,
                operation_iri: op_iri.clone(),
                payload_digest: payload,
                principal: options.principal.clone(),
                idempotency_key: options.idempotency_key.clone(),
                used: None,
                graphs: Vec::new(),
                records: Vec::new(),
            };
            let mut found = state
                .reads
                .operation(&probe.operation_iri, &record_graphs)?;
            // Reconciliation writes its operation only to the supports graph. A
            // record-role copy settles the key before any mixed-history output is read.
            let mut legacy_publisher = None;
            if found.is_none()
                && let Some((operation, publisher)) = state.legacy_publisher(
                    &projection_graphs,
                    &settings,
                    &capability,
                    main.dataset_id(),
                    &probe,
                    key,
                )?
            {
                found = Some(operation);
                legacy_publisher = Some(publisher);
            }
            if let Some(ReplayedOp {
                commit,
                branch: recorded_branch,
                ..
            }) = replayed(found, &probe)?
            {
                let mut publishers = Vec::new();
                if let Some(publisher) = &legacy_publisher {
                    readable_optional(access.as_ref(), &publisher.graph.0)?;
                    publishers.push(publisher.graph.clone());
                } else {
                    for g in &record_graphs {
                        if state.reads.has_operation(op_iri.as_str(), g.0.as_str())? {
                            readable_optional(access.as_ref(), &g.0)?;
                            publishers.push(g.clone());
                        }
                    }
                }
                let linked = state.replay_projection(
                    &op_iri,
                    &p.policy_iri,
                    &publishers,
                    legacy_publisher.as_ref(),
                )?;
                let (projection, proj_graph) = match linked {
                    Some(link) => link,
                    None if legacy_publisher.is_some() => return Err(ambiguous_legacy_replay()),
                    None => {
                        let mut proj_held = preparation.reserve(0)?;
                        let (all_proj, superseded_proj) =
                            state.policy_projections_held(&p, &mut proj_held)?;
                        let active_proj: Vec<NamedNode> = all_proj
                            .into_iter()
                            .filter(|r| !superseded_proj.contains(r))
                            .collect();
                        let mut chosen = None;
                        for r in &active_proj {
                            if state.text(r, &ev("policyVersion"), &p.supports)?.as_deref()
                                == Some(policy.version.to_string().as_str())
                            {
                                chosen = Some(r.clone());
                                break;
                            }
                        }
                        let proj = chosen.or_else(|| active_proj.into_iter().next()).unwrap_or(
                            rv::reconciled_projection_iri(
                                main.dataset_id(),
                                policy_name,
                                policy.version,
                                nonces,
                                operation,
                                control,
                            )?,
                        );
                        (proj, p.supports.clone())
                    }
                };
                let (recorded_version, recorded_output) = if let Some(publisher) = &legacy_publisher
                {
                    state.legacy_projection_metadata(&projection, publisher)?
                } else {
                    let version = state
                        .text(&projection, &ev("policyVersion"), &proj_graph)?
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(policy.version);
                    let output = state
                        .iri(&projection, &ev("output"), &proj_graph)?
                        .unwrap_or_else(|| p.output.0.clone());
                    (version, output)
                };
                let replay_resp_bytes = (op_iri.as_str().len() as u64)
                    .saturating_add(p.policy_iri.as_str().len() as u64)
                    .saturating_add(recorded_output.as_str().len() as u64)
                    .saturating_add(projection.as_str().len() as u64)
                    .saturating_mul(2)
                    .saturating_add(1024);
                let response_held = preparation.reserve(replay_resp_bytes)?;
                return Ok(ReconcilePlan::Replayed(
                    Box::new(ReconciledProjection {
                        operation: op_iri,
                        committed: false,
                        replayed: true,
                        commit,
                        branch: recorded_branch.unwrap_or(branch),
                        policy: p.policy_iri.clone(),
                        policy_version: recorded_version,
                        output: recorded_output,
                        projection,
                        vouched_supports: Vec::new(),
                        changed: Changed::default(),
                        preview: None,
                    }),
                    response_held,
                ));
            }
        }
        if let Some(expected) = options.if_head
            && head.commit != expected
        {
            return Err(managed(
                ManagedErrorKind::HeadChanged,
                format!(
                    "ifHead: the head of the branch is commit {}, not {expected}",
                    head.commit
                ),
            ));
        }
        // Catch same-version supports/output swaps and role changes across all
        // continuously protected managed graphs before scanning or planning changes.
        let protected_graphs = protected_managed_graphs(&settings, &capability);
        let protected_refs: Vec<(&str, Uuid)> = protected_graphs
            .iter()
            .map(|(g, n)| (g.as_str(), *n))
            .collect();
        state.check_same_version_drift(
            main.dataset_id(),
            &p,
            policy.version,
            &settings,
            &protected_refs,
            control,
        )?;
        state.check_output_record_history(&p)?;
        // Existing projection records of this policy, and which remain unsuperseded.
        let mut proj_held = preparation.reserve(0)?;
        let (existing_projections, superseded_projections) =
            state.policy_projections_held(&p, &mut proj_held)?;
        let mut active_projections: Vec<NamedNode> = existing_projections
            .into_iter()
            .filter(|r| !superseded_projections.contains(r))
            .collect();
        let version_str = policy.version.to_string();
        let mut all_active_valid = !active_projections.is_empty();
        let mut current_for_version = None;
        for r in &active_projections {
            if state.projection_same_version_drift(r, &p, policy.version)? {
                return Err(same_version_policy_changed(&p.name));
            }
            if state.projection_matches_nonces(r, &p)? {
                if state.text(r, &ev("policyVersion"), &p.supports)?.as_deref()
                    == Some(version_str.as_str())
                {
                    current_for_version = Some(r.clone());
                }
            } else {
                all_active_valid = false;
            }
        }
        let already_valid_current = if all_active_valid {
            current_for_version
        } else {
            None
        };

        // Collect every live authenticated acceptance support for this policy and output.
        let mut vouched_held = preparation.reserve(0)?;
        let mut vouched_supports = Vec::new();
        let mut vouched_triples: Vec<Triple> = Vec::new();
        let mut vouched_set: HashSet<Triple> = HashSet::new();
        {
            let mut candidates_held = preparation.reserve(0)?;
            let candidates = state.subjects_held(
                &ev("output"),
                &Term::NamedNode(p.output.0.clone()),
                &p.supports,
                "supports",
                &mut candidates_held,
            )?;
            for s in candidates {
                control.check()?;
                if !state.reads.contains(
                    s.as_str(),
                    &ev("reviewPolicy"),
                    &Term::NamedNode(p.policy_iri.clone()),
                    p.supports.0.as_str(),
                )? {
                    continue;
                }
                // `State::live` enforces current claim authentication and withdrawal
                // absence consistently across reconciliation and ordinary writes.
                if !state.live(&s, &p)? {
                    continue;
                }
                let Some(d) = state.iri(&s, &ev("decision"), &p.supports)? else {
                    continue;
                };
                if !state.reads.contains(
                    d.as_str(),
                    &ev("reviewPolicy"),
                    &Term::NamedNode(p.policy_iri.clone()),
                    p.decisions.0.as_str(),
                )? || state.disposition(&d, &p.decisions)? != Some(Disposition::Accepted)
                {
                    continue;
                }
                let Some(triple) = state.supported(&s, &p)? else {
                    continue;
                };
                if !matches!(triple.subject, NamedOrBlankNode::NamedNode(_)) {
                    continue;
                }
                let triple_est = sparkles_core::evidence::write::triple_bytes(&triple);
                let bytes = (s.as_str().len() as u64)
                    .saturating_add(160)
                    .saturating_add(triple_est.saturating_mul(2));
                vouched_held.grow_by(bytes)?;
                vouched_supports.push(s);
                if vouched_set.insert(triple.clone()) {
                    vouched_triples.push(triple);
                }
            }
        }
        vouched_supports.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        vouched_supports.dedup();
        vouched_triples.sort_by(cmp_triple);

        // Compare the output graph's current quads against the vouched triples.
        let mut output_held = preparation.reserve(0)?;
        let (existing_output, more_output) = state.reads.graph_quads_up_to(
            p.output.0.as_str(),
            claims::MAX_CLAIM_SCAN,
            &mut output_held,
        )?;
        if more_output {
            return Err(managed(
                ManagedErrorKind::IncompleteEvidence,
                format!(
                    "the output graph holds more than {} triples, so nothing was written",
                    claims::MAX_CLAIM_SCAN
                ),
            ));
        }
        let mut diff_held = preparation.reserve(0)?;
        let output_len = p.output.0.as_str().len() as u64;
        let base_resp = (op_iri.as_str().len() as u64)
            .saturating_add(p.policy_iri.as_str().len() as u64)
            .saturating_add(output_len)
            .saturating_mul(2)
            .saturating_add(2048);
        let mut response_held = preparation.reserve(base_resp)?;
        for s in &vouched_supports {
            // Rust NamedNode plus JSON string entry in `vouchedSupports`.
            response_held.grow_by(
                (s.as_str().len() as u64)
                    .saturating_mul(2)
                    .saturating_add(64),
            )?;
        }
        let mut max_nt_scratch: u64 = 0;
        let mut present_vouched: HashSet<Triple> = HashSet::new();
        let mut to_delete: Vec<([sparkles_core::id::Id; 4], Triple)> = Vec::new();
        for (ids, triple) in existing_output {
            control.check()?;
            if vouched_set.contains(&triple) {
                diff_held.grow_by(
                    (std::mem::size_of::<Triple>() as u64)
                        .saturating_mul(2)
                        .saturating_add(64),
                )?;
                present_vouched.insert(triple);
            } else {
                let triple_est = sparkles_core::evidence::write::triple_bytes(&triple);
                let nt_len = sparkles_core::evidence::write::ntriples_triple_bytes(&triple);
                let json_len =
                    sparkles_core::evidence::write::json_escaped_ntriples_triple_bytes(&triple);
                if nt_len > max_nt_scratch {
                    response_held.grow_by(nt_len - max_nt_scratch)?;
                    max_nt_scratch = nt_len;
                }
                let staging_bytes = (std::mem::size_of::<([sparkles_core::id::Id; 4], Triple)>()
                    as u64)
                    .saturating_mul(2)
                    .saturating_add(std::mem::size_of::<[sparkles_core::id::Id; 4]>() as u64)
                    .saturating_add(64);
                diff_held.grow_by(staging_bytes)?;
                // Retained `ProjectionChange` plus serialized JSON entry `{"output":"...","triple":"..."}`.
                let resp_bytes = (std::mem::size_of::<ProjectionChange>() as u64)
                    .saturating_add(triple_est)
                    .saturating_add(json_len)
                    .saturating_add(output_len.saturating_mul(2))
                    .saturating_add(96);
                response_held.grow_by(resp_bytes)?;
                to_delete.push((ids, triple));
            }
        }
        control.check()?;
        to_delete.sort_by(|a, b| cmp_triple(&a.1, &b.1).then_with(|| a.0.cmp(&b.0)));

        let mut to_insert: Vec<Triple> = Vec::new();
        for triple in &vouched_triples {
            control.check()?;
            if !present_vouched.contains(triple) {
                let triple_est = sparkles_core::evidence::write::triple_bytes(triple);
                let nt_len = sparkles_core::evidence::write::ntriples_triple_bytes(triple);
                let json_len =
                    sparkles_core::evidence::write::json_escaped_ntriples_triple_bytes(triple);
                if nt_len > max_nt_scratch {
                    response_held.grow_by(nt_len - max_nt_scratch)?;
                    max_nt_scratch = nt_len;
                }
                let ins_bytes = (std::mem::size_of::<Triple>() as u64)
                    .saturating_add(std::mem::size_of::<(Quad, bool)>() as u64)
                    .saturating_add(triple_est.saturating_mul(2))
                    .saturating_add(output_len.saturating_mul(2))
                    .saturating_add(64);
                diff_held.grow_by(ins_bytes)?;
                let resp_bytes = (std::mem::size_of::<ProjectionChange>() as u64)
                    .saturating_add(triple_est)
                    .saturating_add(json_len)
                    .saturating_add(output_len.saturating_mul(2))
                    .saturating_add(96);
                response_held.grow_by(resp_bytes)?;
                to_insert.push(triple.clone());
            }
        }

        let mut changed = Changed::default();
        let mut insert_quads = Vec::with_capacity(to_insert.len());
        for t in to_insert {
            control.check()?;
            insert_quads.push((output_quad(&t, &p.output.0), true));
            changed.inserted.push(ProjectionChange {
                output: p.output.0.clone(),
                triple: t,
            });
        }
        let mut delete_ids = Vec::with_capacity(to_delete.len());
        for (ids, t) in to_delete {
            control.check()?;
            delete_ids.push(ids);
            changed.removed.push(ProjectionChange {
                output: p.output.0.clone(),
                triple: t,
            });
        }

        let mut batch = Batch {
            operation,
            operation_iri: op_iri,
            payload_digest: payload,
            principal: options.principal.clone(),
            idempotency_key: options.idempotency_key.clone(),
            used: None,
            graphs: vec![p.supports.0.clone()],
            records: Vec::new(),
        };
        let mut batch_held = preparation.reserve(0)?;
        let projection = if let Some(existing_proj) = already_valid_current
            && insert_quads.is_empty()
            && delete_ids.is_empty()
        {
            batch.used = Some(existing_proj.clone());
            existing_proj
        } else {
            active_projections.sort_by(|a, b| a.as_str().cmp(b.as_str()));
            active_projections.dedup();
            // Charge both the owned `PlannedRecord` triples (plus `record_digest`
            // scratch) and the duplicate `Vec<Quad>` that `publish` materializes via
            // `batch.quads(...)` before allocating them.
            let supports_len = p.supports.0.as_str().len() as u64;
            batch_held.grow_by(supports_len.saturating_mul(24).saturating_add(8192))?;
            for pred in &active_projections {
                let pred_bytes = (pred.as_str().len() as u64)
                    .saturating_mul(2)
                    .saturating_add(supports_len.saturating_mul(2))
                    .saturating_add((std::mem::size_of::<Triple>() as u64).saturating_mul(2))
                    .saturating_add((std::mem::size_of::<Quad>() as u64).saturating_mul(3))
                    .saturating_add(768);
                batch_held.grow_by(pred_bytes)?;
            }
            let record = rv::reconciled_projection_record(
                main.dataset_id(),
                policy_name,
                policy.version,
                &p.output.0,
                p.mode,
                nonces,
                operation,
                &active_projections,
                &p.supports.0,
                control,
            )?;
            let iri = record.iri.clone();
            batch.records.push(record);
            let skip = [false];
            check_identities(&mut state, &batch, &record_graphs, &skip)?;
            for (g, nonce) in &projection_graphs {
                if state.reads.has_published_record_in_output(
                    &iri,
                    g.as_str(),
                    *nonce,
                    main.dataset_id(),
                )? {
                    return Err(managed(
                        ManagedErrorKind::ImmutableRecordConflict,
                        format!(
                            "projection: <{}> is already recorded with other content",
                            iri.as_str()
                        ),
                    ));
                }
            }
            iri
        };
        drop(active_projections);
        drop(proj_held);
        // Preadmit the projection IRI's Rust and JSON bytes before publication so
        // committed responses never need another fallible reservation after publish.
        response_held.grow_by((projection.as_str().len() as u64).saturating_mul(2))?;
        Ok(ReconcilePlan::Ready(Box::new(ReconcileReady {
            batch,
            projection,
            vouched_supports,
            changed,
            insert_quads,
            delete_ids,
            _vouched_held: vouched_held,
            _output_held: output_held,
            _diff_held: diff_held,
            _batch_held: batch_held,
            response_held,
        })))
    })()
    .map_err(budget_to_incomplete)?;

    let ReconcileReady {
        batch,
        projection,
        vouched_supports,
        changed,
        insert_quads,
        delete_ids,
        _vouched_held,
        _output_held,
        _diff_held,
        _batch_held,
        response_held,
    } = match plan {
        ReconcilePlan::Ready(ready) => *ready,
        ReconcilePlan::Replayed(replayed, response_held) => return Ok((*replayed, response_held)),
    };
    let skip = vec![false; batch.records.len()];
    logical
        .store()
        .failpoint("evidence-reconcile-before-publish");
    let committed = publish(PublishCommit {
        main,
        logical,
        capability,
        expected: head.commit,
        expected_generation: Some(head.generation.uid),
        batch: &batch,
        skip: &skip,
        raw_deletes: &delete_ids,
        changes: &insert_quads,
        options,
        control,
    })?;
    logical
        .store()
        .failpoint("evidence-reconcile-after-publish");
    drop(_batch_held);
    drop(_diff_held);
    drop(_output_held);
    drop(_vouched_held);
    Ok((
        ReconciledProjection {
            operation: batch.operation_iri,
            committed: committed.committed,
            replayed: false,
            commit: committed.commit,
            branch,
            policy: p.policy_iri,
            policy_version: policy.version,
            output: p.output.0,
            projection,
            vouched_supports,
            changed,
            preview: committed.preview,
        },
        response_held,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence;

    #[test]
    fn reconcile_maps_raw_read_budget_exhaustion_to_incomplete_evidence() {
        let ds = Dataset::memory();
        let settings = Settings {
            enabled: true,
            source_records: vec!["urn:ev:sources".into()],
            proposals: vec!["urn:ev:claims".into()],
            decisions: vec!["urn:ev:decisions".into()],
            supports: vec!["urn:ev:supports".into()],
            projections: vec!["urn:ev:accepted".into()],
            policies: [(
                "main".to_string(),
                Policy {
                    version: 1,
                    admitted_kinds: vec![ClaimKind::Reported],
                    required_scope: Vec::new(),
                    conflicts: ConflictMode::Refuse,
                    boundary: vec!["urn:ev:sources".into(), "urn:ev:claims".into()],
                    decisions: "urn:ev:decisions".into(),
                    supports: "urn:ev:supports".into(),
                    output: "urn:ev:accepted".into(),
                },
            )]
            .into_iter()
            .collect(),
            ..Settings::default()
        };
        evidence::configure(&ds, &settings, &Control::none()).unwrap();
        // Detach SUPPORTS and insert 80 unauthenticated long-IRI candidate subjects
        // (~80 KiB total) so candidate scanning exhausts a 48 KiB budget AFTER
        // Preparation::new succeeds (CONTEXT_BYTES = 256).
        evidence::detach(&ds, "urn:ev:supports").unwrap();
        let mut nq = String::new();
        for i in 0..80 {
            nq.push_str(&format!(
                "<urn:sup:{i}:{}> <{EV}output> <urn:ev:accepted> <urn:ev:supports> .\n",
                "s".repeat(1024)
            ));
        }
        ds.load_str(&nq, oxrdfio::RdfFormat::NQuads).unwrap();
        evidence::configure(&ds, &settings, &Control::none()).unwrap();

        let budget: u64 = 48 << 10;
        assert!(
            crate::access::Preparation::new(Control::none(), budget).is_ok(),
            "test budget must admit the Preparation constructor so State reads hit it"
        );
        let opts = Options::new(NamedNode::new("urn:reviewer").unwrap());
        let err = reconcile_projection_with_budget(ReconcileBudgetRequest {
            main: &ds,
            logical: &ds,
            policy_name: "main",
            policy_version: Some(1),
            options: &opts,
            access: None,
            control: &Control::none(),
            memory_bytes: budget,
        })
        .unwrap_err();
        assert_eq!(err.code(), "incomplete-evidence", "{err}");
    }

    #[test]
    fn reconcile_charges_supersession_lineage_record_and_publication_copies() {
        let ds = Dataset::memory();
        let settings = Settings {
            enabled: true,
            source_records: vec!["urn:ev:sources".into()],
            proposals: vec!["urn:ev:claims".into()],
            decisions: vec!["urn:ev:decisions".into()],
            supports: vec!["urn:ev:supports".into()],
            projections: vec!["urn:ev:accepted".into()],
            policies: [(
                "main".to_string(),
                Policy {
                    version: 1,
                    admitted_kinds: vec![ClaimKind::Reported],
                    required_scope: Vec::new(),
                    conflicts: ConflictMode::Refuse,
                    boundary: vec!["urn:ev:sources".into(), "urn:ev:claims".into()],
                    decisions: "urn:ev:decisions".into(),
                    supports: "urn:ev:supports".into(),
                    output: "urn:ev:accepted".into(),
                },
            )]
            .into_iter()
            .collect(),
            ..Settings::default()
        };
        evidence::configure(&ds, &settings, &Control::none()).unwrap();
        // Detach SUPPORTS and plant 100 unauthenticated long-IRI projection predecessors
        // (~102 KiB of IRI text) so the initial scan fits in 440 KiB, while building the
        // `prov:wasRevisionOf` record and reserving its publication `Vec<Quad>` copy
        // exceeds 440 KiB and refuses cleanly before writing.
        evidence::detach(&ds, "urn:ev:supports").unwrap();
        let policy_iri = rv::policy_iri("main");
        let mut nq = String::new();
        for i in 0..100 {
            let pred = format!("urn:proj:{i}:{}", "p".repeat(1024));
            nq.push_str(&format!(
                "<{pred}> <{RDF_TYPE}> <{EV}Projection> <urn:ev:supports> .\n\
                 <{pred}> <{EV}reviewPolicy> <{}> <urn:ev:supports> .\n",
                policy_iri.as_str()
            ));
        }
        ds.load_str(&nq, oxrdfio::RdfFormat::NQuads).unwrap();
        evidence::configure(&ds, &settings, &Control::none()).unwrap();

        let tight: u64 = 440 << 10;
        // Confirm the projection scan alone fits inside `tight`, proving the refusal below
        // comes from charging the supersession lineage record and publication copies.
        {
            let (_, settings_bytes) = settings_of(&ds).unwrap();
            let cap = capability(&ds, Uuid::new_v4(), &settings_bytes).unwrap();
            let p = PolicyGraphs::new("main", &settings.policies["main"], &cap).unwrap();
            let snap = ds.store().snapshot();
            let prep = crate::access::Preparation::new(Control::none(), tight).unwrap();
            let mut st = State {
                reads: Reads::new(&prep, &snap),
                seen: None,
                claim_graphs: claim_graphs(&settings, &cap),
                superseded: BTreeSet::new(),
                withdrawn: BTreeSet::new(),
            };
            let mut proj_held = prep.reserve(0).unwrap();
            let (recs, _) = st.policy_projections_held(&p, &mut proj_held).unwrap();
            assert_eq!(recs.len(), 100);
        }

        let head = ds.store().head_commit().seq;
        let opts = Options::new(NamedNode::new("urn:reviewer").unwrap());
        let err = reconcile_projection_with_budget(ReconcileBudgetRequest {
            main: &ds,
            logical: &ds,
            policy_name: "main",
            policy_version: Some(1),
            options: &opts,
            access: None,
            control: &Control::none(),
            memory_bytes: tight,
        })
        .unwrap_err();
        assert_eq!(err.code(), "incomplete-evidence", "{err}");
        assert_eq!(ds.store().head_commit().seq, head);

        // With enough allowance, reconciliation succeeds and supersedes all 100 predecessors.
        let rec = reconcile_projection_with_budget(ReconcileBudgetRequest {
            main: &ds,
            logical: &ds,
            policy_name: "main",
            policy_version: Some(1),
            options: &opts,
            access: None,
            control: &Control::none(),
            memory_bytes: 2 << 20,
        })
        .unwrap();
        assert!(rec.committed);
    }
}
