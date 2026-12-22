//! A01 version 1 over the protected C25 records of a single retained view.
//! The application graph supplies anchors and kinds only. The C25 projection
//! is checked for integrity but its preferred representative has no A01 role.

use super::{G, MapGraphs, State, ev, facts, latest};
use crate::evidence::{
    ClaimState, Disposition, IdentityRelation, MAX_CLAIMS, PreparedReadContract,
    ReadContractEnvelope, ReadContractRequest, TemporalVerdict, contract, prepare_read_contract,
};
use crate::{Dataset, Error, Result};
use oxrdf::{NamedNode, Term};
use serde::{Deserialize, Serialize};
use sparkles_core::evidence::review::MAX_EVIDENCE;
use sparkles_core::evidence::write::Reads;
use std::collections::{BTreeMap, BTreeSet};

const SR: &str = "urn:x-sparkles:representation:";
const TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

/// The versioned domain selection. Claims are mandatory source-backed occurrences,
/// never hints that can silently disappear from a complete view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Selection {
    pub graph: String,
    pub scope: String,
    pub ontology: String,
    pub mapping: String,
    pub normalization: String,
    pub claims: BTreeSet<String>,
    /// When present, at least one of these additional occurrences must be
    /// accepted. The caller declares alternatives, never inferred independence.
    #[serde(default)]
    pub any_of: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Support {
    pub graph: String,
    pub claim: String,
    pub source: String,
    pub source_revision: String,
    pub decision_version: u32,
    pub decision_available_ms: i64,
    pub decision: String,
    pub first_available_ms: i64,
    pub verdict: Option<TemporalVerdict>,
}

/// An authenticated terminal decision and its disposition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Decision {
    pub iri: String,
    pub disposition: String,
    pub available_ms: i64,
}

/// Compact n-ary constraint, including undecided proposals and scope exclusions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Constraint {
    pub graph: String,
    pub proposal: String,
    pub available_ms: i64,
    pub members: BTreeSet<String>,
    pub distinct: bool,
    pub excluded: bool,
    pub decisions: Vec<Decision>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Component {
    pub members: BTreeSet<String>,
    pub representative: Option<String>,
    pub conflicts: BTreeSet<String>,
    /// Accepted positive decisions needed by every assignment or conflict.
    pub connecting_decisions: BTreeSet<String>,
    /// Only the additional terminal decisions that caused each conflict.
    pub conflict_decisions: BTreeMap<String, BTreeSet<String>>,
    /// Each ID refers to the complete membership and decisions in the view.
    pub constraints: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Resolution {
    pub selection: Selection,
    pub input_digest: String,
    pub configuration: crate::history::ConfigurationIdentity,
    pub first_available_cutoff_ms: i64,
    pub map_revision: Option<String>,
    pub kinds: BTreeMap<String, String>,
    pub supports: Vec<Support>,
    pub constraints: Vec<Constraint>,
    pub components: Vec<Component>,
}

fn missing() -> Error {
    Error::invalid("incomplete-input: a required protected record or anchor is unavailable")
}

impl Selection {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.claims.len().saturating_add(self.any_of.len()) > MAX_CLAIMS
            || !self.claims.is_disjoint(&self.any_of)
        {
            return Err(missing());
        }
        for iri in [
            &self.graph,
            &self.scope,
            &self.ontology,
            &self.mapping,
            &self.normalization,
        ]
        .into_iter()
        .chain(&self.claims)
        .chain(&self.any_of)
        {
            NamedNode::new(iri.as_str())
                .map_err(|_| Error::invalid("invalid-domain-record: expected an IRI"))?;
        }
        if matches!(
            self.graph.as_str(),
            "urn:x-arq:UnionGraph"
                | "urn:x-arq:DefaultGraph"
                | crate::access::triples::INFERRED_GRAPH
        ) {
            return Err(Error::invalid(
                "an entity selection requires a named application graph",
            ));
        }
        Ok(())
    }
}

/// Validate the actual pinned graph with the shipped shapes, then apply the
/// matching policy of the same view. A masked boundary cannot yield a complete map.
/// An as-known request must pin a view no later than its availability cutoff so
/// a later supersession cannot erase the decision that was live at the cutoff.
pub fn resolve(
    main: &Dataset,
    logical: &Dataset,
    request: &ReadContractRequest,
    selection: &Selection,
) -> Result<ReadContractEnvelope<Resolution>> {
    selection.validate()?;
    let mut read = prepare_read_contract(main, logical, request)?;
    let view = read.prepared_view();
    if view.hides_triples() || !view.allows_read_iri(&selection.graph) {
        return Err(Error::NotPermitted(
            "a complete entity boundary is required".into(),
        ));
    }
    if read
        .coordinates()
        .commit_time_ms
        .is_none_or(|ts| !read.admits_first_available(ts))
    {
        return Err(missing());
    }
    let policy = read
        .metadata()
        .matching_policy
        .as_ref()
        .ok_or_else(missing)?;
    let settings = read.recorded_settings.as_ref().ok_or_else(missing)?;
    let p = settings
        .matching_policies
        .get(&policy.name)
        .ok_or_else(missing)?;
    let owner = read
        .evidence_view()
        .and_then(|v| v.owner(crate::managed::OwnerKind::Evidence))
        .ok_or_else(missing)?;
    let m = MapGraphs::new(&policy.name, p, settings, &|graph| {
        owner
            .protections
            .get(graph)
            .copied()
            .filter(|_| owner.graphs.iter().any(|g| g == graph))
    })?;
    m.protected()?;
    if m.proposals.iter().any(|g| g.1.is_none())
        || m.boundary
            .iter()
            .any(|g| !view.allows_read_iri(g.0.as_str()))
    {
        return Err(missing());
    }
    let reviews = read.metadata().review_policy.as_ref().and_then(|r| {
        let g = &settings.policies.get(&r.name)?.decisions;
        let nonce = owner.protections.get(g).copied()?;
        (owner.graphs.contains(g) && view.allows_read_iri(g))
            .then(|| (NamedNode::new_unchecked(g), nonce))
    });
    let snap = view.snapshot_arc();
    let prep = read.preparation();
    let shapes = sparkles_shacl::Shapes::parse(
        crate::shared_entity::profile(1).unwrap().shapes,
        oxrdfio::RdfFormat::Turtle,
        None,
    )
    .map_err(|e| Error::invalid(e.to_string()))?;
    let opts = sparkles_shacl::ValidateOptions {
        data_graph: Some(selection.graph.clone()),
        deadline: request.control.deadline,
        cancellation: Some(crate::task::Cancellation::from_flags([request
            .control
            .cancel
            .flag()])),
        parallel: false,
        max_results: Some(1),
        query_memory: Some(prep.available_bytes()),
        query_memory_parent: Some(prep.memory_parent()?),
        ..Default::default()
    };
    if !sparkles_shacl::validate(&snap, &shapes, &opts)
        .map_err(|_| {
            request
                .control
                .check()
                .err()
                .unwrap_or_else(|| Error::invalid("invalid-domain-record: SHACL validation failed"))
        })?
        .conforms
    {
        return Err(Error::invalid(
            "invalid-domain-record: entity graph violates A01 shapes",
        ));
    }
    let mut state = State {
        reads: Reads::from_prepared(prep, view),
        seen: None,
        claim_graphs: Vec::new(),
        superseded: BTreeSet::new(),
        withdrawn: BTreeSet::new(),
    };
    let revision = latest(
        &mut state,
        read.coordinates().dataset_id,
        &m,
        false,
        &request.control,
    )?;
    let mut held = prep.reserve(0)?;
    let (entities, more) = state.reads.subjects_up_to_held(
        TYPE,
        &Term::NamedNode(NamedNode::new_unchecked(format!("{SR}Entity"))),
        &selection.graph,
        MAX_EVIDENCE,
        &mut held,
    )?;
    if more || entities.is_empty() {
        return Err(missing());
    }
    let mut kinds = BTreeMap::new();
    let mut outside = BTreeSet::new();
    let domain = (NamedNode::new_unchecked(&selection.graph), None);
    for e in entities {
        prep.check()?;
        let scope = state
            .iri(&e, &format!("{SR}domainScope"), &domain)?
            .ok_or_else(missing)?;
        if scope.as_str() == selection.scope {
            let kind = state
                .iri(&e, &format!("{SR}entityKind"), &domain)?
                .ok_or_else(missing)?;
            kinds.insert(e.into_string(), kind.into_string());
        } else {
            outside.insert(e.into_string());
        }
    }
    if kinds.is_empty() {
        return Err(missing());
    }
    let mut constraints = Vec::new();
    let mut remaining = MAX_EVIDENCE;
    for g in &m.proposals {
        let (proposals, more) = state.reads.subjects_up_to_held(
            TYPE,
            &Term::NamedNode(NamedNode::new_unchecked(ev("IdentityProposal"))),
            g.0.as_str(),
            remaining,
            &mut held,
        )?;
        if more {
            return Err(missing());
        }
        remaining -= proposals.len();
        for proposal in proposals {
            prep.check()?;
            let available_ms = receipt(&read, &mut state, &proposal, g, "IdentityProposal")?;
            let f = facts(&mut state, &proposal, g)?;
            if !f.entities.iter().any(|e| kinds.contains_key(e.as_str())) {
                continue;
            }
            if f.entities
                .iter()
                .any(|e| !kinds.contains_key(e.as_str()) && !outside.contains(e.as_str()))
            {
                return Err(missing());
            }
            held.grow_by(super::fact_bytes(&f) as u64 + 256)?;
            let mut decisions = Vec::new();
            for d in state.current(&proposal, &m.policy_iri, &m.decisions)? {
                remaining = remaining.checked_sub(1).ok_or_else(missing)?;
                held.grow_by(d.as_str().len() as u64 + 128)?;
                let disposition = state.disposition(&d, &m.decisions)?.ok_or_else(missing)?;
                decisions.push(Decision {
                    available_ms: receipt(&read, &mut state, &d, &m.decisions, "ReviewDecision")?,
                    iri: d.into_string(),
                    disposition: disposition.name().into(),
                });
            }
            decisions.sort_by(|a, b| a.iri.cmp(&b.iri));
            constraints.push(Constraint {
                graph: g.0.as_str().to_owned(),
                proposal: proposal.into_string(),
                available_ms,
                excluded: f.entities.iter().any(|e| outside.contains(e.as_str())),
                members: f.entities.into_iter().map(NamedNode::into_string).collect(),
                distinct: f.relation.ok_or_else(missing)? == IdentityRelation::DistinctEntities,
                decisions,
            });
        }
    }
    constraints.sort_by(|a, b| a.proposal.cmp(&b.proposal));
    if constraints
        .windows(2)
        .any(|pair| pair[0].proposal == pair[1].proposal)
    {
        return Err(Error::invalid(
            "immutable-record-conflict: duplicate proposal identity",
        ));
    }
    let components = components(&kinds, &constraints, &request.control, &mut held)?;
    drop(state);
    let ids = selection
        .claims
        .union(&selection.any_of)
        .map(|s| NamedNode::new_unchecked(s.as_str()))
        .collect::<Vec<_>>();
    let mut supports = Vec::new();
    if !ids.is_empty() {
        let (g, nonce) = reviews.ok_or_else(missing)?;
        let rows = read.select_claim_states(&ids, |id| selection.any_of.contains(id.as_str()))?;
        let mut reads = Reads::from_prepared(read.preparation(), read.prepared_view());
        let mut covered = selection.any_of.is_empty();
        for entry in rows {
            let row = entry.ok_or_else(missing)?;
            let occ = row.occurrence;
            let alternative = selection.any_of.contains(occ.claim.as_str());
            if occ.state != ClaimState::Accepted {
                if alternative {
                    continue;
                }
                return Err(missing());
            }
            let decision = occ.decision.ok_or_else(missing)?;
            let decision_available_ms = contract::verify_authenticated_receipt_time(
                &mut reads,
                decision.as_str(),
                &ev("ReviewDecision"),
                g.as_str(),
                Some(nonce),
            )?
            .ok_or_else(missing)?;
            if !read.admits_first_available(decision_available_ms) {
                if alternative {
                    continue;
                }
                return Err(missing());
            }
            covered |= alternative;
            supports.push(Support {
                graph: occ.graph.into_string(),
                claim: occ.claim.into_string(),
                source_revision: occ.revision.ok_or_else(missing)?.into_string(),
                decision: decision.into_string(),
                source: occ.source.ok_or_else(missing)?.into_string(),
                decision_version: occ.decision_version.ok_or_else(missing)?,
                decision_available_ms,
                first_available_ms: row.first_available_ms.ok_or_else(missing)?,
                verdict: row.temporal_verdict,
            });
        }
        if !covered {
            return Err(missing());
        }
    }
    let configuration = read
        .metadata()
        .retained_evidence
        .configuration
        .ok_or_else(missing)?;
    let first_available_cutoff_ms = read.metadata().first_available_cutoff_ms;
    let map_revision = revision.map(|r| r.iri.into_string());
    let coordinates = read.coordinates();
    let policy_key = |r: &crate::evidence::ResolvedPolicyRef| (r.iri.to_string(), r.version);
    let inputs = (
        "A01/1",
        selection,
        configuration,
        coordinates.logical_branch_id,
        coordinates.commit,
        read.metadata().matching_policy.as_ref().map(policy_key),
        read.metadata().review_policy.as_ref().map(policy_key),
        request.bitemporal.valid_time,
        request.bitemporal.verdict_policy,
        first_available_cutoff_ms,
        &map_revision,
        &kinds,
        &supports,
        &constraints,
    );
    // Hash the sorted records without retaining a second serialized copy.
    struct DigestWriter(sparkles_core::jobs::Sha256Stream);
    impl std::io::Write for DigestWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut digest = DigestWriter(Default::default());
    serde_json::to_writer(&mut digest, &inputs).expect("typed entity manifest serializes");
    request.control.check()?;
    let input_digest = format!("sha256:{}", digest.0.finalize_hex());
    read.into_envelope(Resolution {
        input_digest,
        configuration,
        first_available_cutoff_ms,
        selection: selection.clone(),
        map_revision,
        kinds,
        supports,
        constraints,
        components,
    })
}

fn receipt(
    read: &PreparedReadContract,
    state: &mut State<'_>,
    id: &NamedNode,
    g: &G,
    kind: &str,
) -> Result<i64> {
    contract::verify_authenticated_receipt_time(
        &mut state.reads,
        id.as_str(),
        &ev(kind),
        g.0.as_str(),
        g.1,
    )?
    .filter(|ts| read.admits_first_available(*ts))
    .ok_or_else(missing)
}

// Each positive hyperedge connects through its first member. Traverse each
// constraint once, then count separation members per component without pairs.
fn components(
    kinds: &BTreeMap<String, String>,
    constraints: &[Constraint],
    control: &crate::task::Control,
    held: &mut crate::access::Reservation,
) -> Result<Vec<Component>> {
    let mut adjacent = BTreeMap::<&str, Vec<&str>>::new();
    let accepted = |c: &Constraint| {
        c.decisions
            .iter()
            .any(|d| d.disposition == Disposition::Accepted.name())
    };
    for c in constraints
        .iter()
        .filter(|c| !c.excluded && !c.distinct && accepted(c))
    {
        control.check()?;
        let first = c.members.first().ok_or_else(missing)?.as_str();
        for entity in c.members.iter().skip(1) {
            adjacent.entry(first).or_default().push(entity);
            adjacent.entry(entity).or_default().push(first);
        }
    }
    let mut out = Vec::new();
    let mut index = BTreeMap::new();
    for (e, kind) in kinds {
        control.check()?;
        if index.contains_key(e.as_str()) {
            continue;
        }
        let mut members = BTreeSet::new();
        let mut conflicts = BTreeSet::new();
        let mut todo = vec![e.as_str()];
        while let Some(node) = todo.pop() {
            control.check()?;
            if index.insert(node, out.len()).is_some() {
                continue;
            }
            members.insert(node.to_owned());
            if kinds[node] != *kind {
                conflicts.insert("kind-conflict".into());
            }
            if let Some(neighbours) = adjacent.get(node) {
                todo.extend(neighbours);
            }
        }
        out.push(Component {
            members,
            conflicts,
            connecting_decisions: BTreeSet::new(),
            conflict_decisions: BTreeMap::new(),
            representative: None,
            constraints: BTreeSet::new(),
        });
    }
    for c in constraints.iter().filter(|c| !c.excluded) {
        control.check()?;
        let mut touched = BTreeMap::<usize, usize>::new();
        let disagreement = c
            .decisions
            .windows(2)
            .any(|p| p[0].disposition != p[1].disposition);
        for entity in &c.members {
            let id = index[entity.as_str()];
            let component = &mut out[id];
            let count = touched.entry(id).or_default();
            *count += 1;
            let first = *count == 1;
            if first {
                held.grow_by(c.proposal.len() as u64 + 96)?;
                component.constraints.insert(c.proposal.clone());
            }
            let cause = if *count == 2 && c.distinct && accepted(c) {
                Some("distinct-conflict")
            } else if first && disagreement {
                Some("decision-conflict")
            } else {
                None
            };
            if let Some(code) = cause {
                component.conflicts.insert(code.into());
            }
            if cause.is_none() && (!first || c.distinct) {
                continue;
            }
            for d in &c.decisions {
                let positive = d.disposition == Disposition::Accepted.name();
                if first && !c.distinct && positive {
                    held.grow_by(d.iri.len() as u64 + 96)?;
                    component.connecting_decisions.insert(d.iri.clone());
                }
                if let Some(code) = cause
                    && (code == "decision-conflict" || positive)
                {
                    held.grow_by(d.iri.len() as u64 + 96)?;
                    component
                        .conflict_decisions
                        .entry(code.into())
                        .or_default()
                        .insert(d.iri.clone());
                }
            }
        }
    }
    for c in &mut out {
        if c.conflicts.is_empty() {
            c.representative = c.members.first().cloned();
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contradictory_separation_reports_only_the_components_it_touches() {
        let control = crate::task::Control::none();
        let prep = crate::access::Preparation::new(control.clone(), 1 << 20).unwrap();
        let types = ["a", "b", "c", "d"]
            .map(|id| (id.to_owned(), "person".to_owned()))
            .into();
        let decision = |id: &str, disposition: Disposition| Decision {
            iri: id.into(),
            disposition: disposition.name().into(),
            available_ms: 0,
        };
        let positive = Constraint {
            graph: "urn:g".into(),
            proposal: "p1".into(),
            available_ms: 0,
            members: ["a".into(), "b".into()].into(),
            distinct: false,
            excluded: false,
            decisions: vec![decision("join", Disposition::Accepted)],
        };
        let separate = Constraint {
            proposal: "p2".into(),
            members: ["a".into(), "b".into(), "c".into()].into(),
            distinct: true,
            decisions: vec![
                decision("yes", Disposition::Accepted),
                decision("no", Disposition::Rejected),
            ],
            ..positive.clone()
        };
        let rows = components(
            &types,
            &[positive, separate],
            &control,
            &mut prep.reserve(0).unwrap(),
        )
        .unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].connecting_decisions, ["join".into()].into());
        assert_eq!(
            rows[0].conflict_decisions["distinct-conflict"],
            ["yes".into()].into()
        );
        for row in &rows[..2] {
            assert!(row.representative.is_none());
            assert_eq!(
                row.conflict_decisions["decision-conflict"],
                ["no".into(), "yes".into()].into()
            );
        }
        assert!(!rows[1].conflicts.contains("distinct-conflict"));
        assert_eq!(rows[2].representative.as_deref(), Some("d"));
    }
}
