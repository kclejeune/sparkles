//! Identity proposals, their reviews and resolution maps (spec C25 §6 and §9).
//!
//! Each test states the map it expects independently of the operations, as the
//! `ev:resolvesTo` pairs the output graph must hold, and compares the store with it
//! after every step.

use crate::common::evidence::{
    CLAIMS, DECISIONS, EV, IDENTITY, MAP, MAPS, SOURCES, Target, all, configured_memory,
    count_class as count, decision, err_code as code, identity_input, iri, key,
    mask_predicate as masking, mask_predicate_with_limits, mask_predicates_in, matching_policy,
    method, propose_all, read_all_write_graphs, read_graphs_write_all, review_at_head,
};
use oxrdf::NamedNode;
use sparkles::Dataset;
use sparkles::access::triples::Limits;
use sparkles::access::{GraphAccess, Graphs};
use sparkles::evidence::{
    self, DecisionInput, Disposition, EvidenceInput, IdentityInput, IdentityRelation,
    ProposeOptions, RecordVersion, ReviewOptions, Reviewed, Settings,
};
use sparkles::task::Control;
use std::sync::Arc;

const HIDDEN: &str = "urn:ev:identity-restricted";

fn settings(version: u32) -> Settings {
    settings_with(version, &[IDENTITY, HIDDEN, SOURCES, CLAIMS])
}

fn settings_with(version: u32, boundary: &[&str]) -> Settings {
    Settings {
        enabled: true,
        source_records: vec![SOURCES.into()],
        proposals: vec![CLAIMS.into()],
        decisions: vec![DECISIONS.into()],
        identity: vec![IDENTITY.into(), HIDDEN.into(), MAPS.into()],
        projections: vec![MAP.into()],
        matching_policies: [(
            "people".to_string(),
            matching_policy(version, boundary, DECISIONS, MAPS, MAP),
        )]
        .into_iter()
        .collect(),
        ..Settings::default()
    }
}

fn configured() -> Dataset {
    configured_memory(&settings(1))
}

fn e(n: &str) -> NamedNode {
    iri(&format!("urn:person:{n}"))
}

fn proposal(
    occurrence: &str,
    relation: IdentityRelation,
    entities: &[&str],
    preferred: Option<&str>,
) -> IdentityInput {
    identity_input(
        "p",
        occurrence,
        entities.iter().map(|n| e(n)).collect(),
        relation,
        preferred.map(e),
        "urn:matcher",
        Some(method("urn:method:names")),
    )
}

fn propose_in(ds: &Dataset, graph: &str, input: IdentityInput) -> Target {
    let mut o = ProposeOptions::new(iri("urn:principal:matcher"));
    o.identity_graph = Some(iri(graph));
    let p = propose_all(
        ds,
        &EvidenceInput {
            identities: vec![input],
            ..Default::default()
        },
        &o,
    )
    .unwrap();
    let r = p.records.iter().find(|r| r.key == "p").unwrap();
    assert_eq!(r.kind, evidence::RecordKind::IdentityProposal);
    assert_eq!(r.graph, iri(graph));
    (r.iri.clone(), r.digest)
}

fn matched(ds: &Dataset, occurrence: &str, entities: &[&str], preferred: Option<&str>) -> Target {
    propose_in(
        ds,
        IDENTITY,
        proposal(
            occurrence,
            IdentityRelation::PossibleMatch,
            entities,
            preferred,
        ),
    )
}

fn distinct(ds: &Dataset, occurrence: &str, entities: &[&str]) -> Target {
    propose_in(
        ds,
        IDENTITY,
        proposal(
            occurrence,
            IdentityRelation::DistinctEntities,
            entities,
            None,
        ),
    )
}

fn reviewer() -> ReviewOptions {
    ReviewOptions::new(iri("urn:principal:reviewer"))
}

fn review_as(
    ds: &Dataset,
    decisions: &[DecisionInput],
    o: &ReviewOptions,
    access: Option<Arc<GraphAccess>>,
    version: u32,
) -> sparkles::Result<Reviewed> {
    review_at_head(ds, "people", version, decisions, o, access)
}

fn review(ds: &Dataset, decisions: &[DecisionInput]) -> sparkles::Result<Reviewed> {
    review_as(ds, decisions, &reviewer(), all(), 1)
}

fn accept(ds: &Dataset, k: &str, t: &Target) -> NamedNode {
    review(ds, &[decision(k, t, Disposition::Accepted, None)])
        .unwrap()
        .decisions[0]
        .iri
        .clone()
}

/// The output graph as sorted `member representative` pairs of local names.
fn map(ds: &Dataset) -> Vec<String> {
    let mut out: Vec<String> = ds
        .select(&format!(
            "SELECT ?s ?o WHERE {{ GRAPH <{MAP}> {{ ?s <{EV}resolvesTo> ?o }} }}"
        ))
        .unwrap()
        .iter()
        .map(|r| {
            let local = |v: &str| v.trim_matches(['<', '>']).replace("urn:person:", "");
            format!(
                "{} {}",
                local(&r.get("s").unwrap().to_string()),
                local(&r.get("o").unwrap().to_string())
            )
        })
        .collect();
    out.sort();
    // the graph holds nothing but the map
    let all = ds
        .select(&format!(
            "SELECT * WHERE {{ GRAPH <{MAP}> {{ ?s ?p ?o }} }}"
        ))
        .unwrap()
        .len();
    assert_eq!(
        all,
        out.len(),
        "the output graph holds only resolvesTo triples"
    );
    out
}

fn pairs(v: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = v.iter().map(|s| s.to_string()).collect();
    v.sort();
    v
}

/// A9: a merge joins clusters, a split reverses one match and restores the earlier
/// map, and every proposal, decision and revision remains.
#[test]
fn merges_and_splits_follow_the_accepted_decisions() {
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    let bc = matched(&ds, "bc", &["b", "c"], None);
    // a proposal alone changes nothing
    assert!(map(&ds).is_empty());
    assert!(
        !ds.ask("ASK { GRAPH ?g { ?x <http://www.w3.org/2002/07/owl#sameAs> ?y } }")
            .unwrap()
    );
    let first = review(&ds, &[decision("ab", &ab, Disposition::Accepted, None)]).unwrap();
    assert_eq!(map(&ds), pairs(&["a a", "b a"]));
    let change = first.changed.map.clone().unwrap();
    assert_eq!(change.number, 1);
    assert!(change.previous.is_none());
    assert_eq!(change.entities, vec![e("a"), e("b")]);
    assert_eq!(first.map_revision, Some(change.revision.clone()));
    let dab = first.decisions[0].iri.clone();
    // a transitive merge
    let second = review(&ds, &[decision("bc", &bc, Disposition::Accepted, None)]).unwrap();
    assert_eq!(map(&ds), pairs(&["a a", "b a", "c a"]));
    let change2 = second.changed.map.clone().unwrap();
    assert_eq!(change2.number, 2);
    assert_eq!(change2.previous, Some(change.revision.clone()));
    assert_eq!(change2.entities, vec![e("c")]);
    let before_split = map(&ds);
    // a split: rejecting a~b leaves b~c
    let split = review(
        &ds,
        &[decision("ab2", &ab, Disposition::Rejected, Some(&dab))],
    )
    .unwrap();
    assert_eq!(map(&ds), pairs(&["b b", "c b"]));
    let change3 = split.changed.map.clone().unwrap();
    assert_eq!(change3.number, 3);
    assert_eq!(change3.previous, Some(change2.revision.clone()));
    assert_eq!(change3.decisions_ended, vec![dab.clone()]);
    assert!(change3.decisions_added.is_empty());
    assert_eq!(change3.entities, vec![e("a"), e("b"), e("c")]);
    // accepting it again restores the earlier map
    review(
        &ds,
        &[decision(
            "ab3",
            &ab,
            Disposition::Accepted,
            Some(&split.decisions[0].iri),
        )],
    )
    .unwrap();
    assert_eq!(map(&ds), before_split);
    // nothing was edited in place
    assert_eq!(count(&ds, "IdentityProposal", IDENTITY), 2);
    assert_eq!(count(&ds, "ReviewDecision", DECISIONS), 4);
    assert_eq!(count(&ds, "ResolutionMap", MAPS), 4);
    // the revision chain names what each revision added and ended
    let chain = ds
        .select(&format!(
            "SELECT ?n ?prev WHERE {{ GRAPH <{MAPS}> {{ ?m a <{EV}ResolutionMap> ; <{EV}mapRevision> ?n . OPTIONAL {{ ?m <http://www.w3.org/ns/prov#wasRevisionOf> ?prev }} }} }} ORDER BY ?n"
        ))
        .unwrap();
    assert_eq!(chain.len(), 4);
    assert!(chain.iter().skip(1).all(|r| r.get("prev").is_some()));
}

/// The representative is the smallest preferred entity of the cluster's matches, or
/// its smallest member, whatever order the decisions came in.
#[test]
fn representatives_are_deterministic() {
    let ds = configured();
    let cd = matched(&ds, "cd", &["d", "c"], Some("d"));
    let bd = matched(&ds, "bd", &["b", "d"], None);
    accept(&ds, "cd", &cd);
    assert_eq!(map(&ds), pairs(&["c d", "d d"]));
    accept(&ds, "bd", &bd);
    assert_eq!(map(&ds), pairs(&["b d", "c d", "d d"]));
    // a smaller preferred entity changes the representative
    let ab = matched(&ds, "ab", &["a", "b"], Some("b"));
    let r = review(&ds, &[decision("ab", &ab, Disposition::Accepted, None)]).unwrap();
    assert_eq!(map(&ds), pairs(&["a b", "b b", "c b", "d b"]));
    assert_eq!(
        r.changed.map.unwrap().entities,
        vec![e("a"), e("b"), e("c"), e("d")]
    );
    // one batch in the other order gives the same map
    let other = configured();
    let cd = matched(&other, "cd", &["d", "c"], Some("d"));
    let bd = matched(&other, "bd", &["b", "d"], None);
    let ab = matched(&other, "ab", &["a", "b"], Some("b"));
    review(
        &other,
        &[
            decision("ab", &ab, Disposition::Accepted, None),
            decision("bd", &bd, Disposition::Accepted, None),
            decision("cd", &cd, Disposition::Accepted, None),
        ],
    )
    .unwrap();
    assert_eq!(map(&other), map(&ds));
}

/// Decisions that change no accepted decision write no revision.
#[test]
fn rejections_and_requests_for_evidence_write_no_revision() {
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    let r = review(
        &ds,
        &[decision("ab", &ab, Disposition::NeedsEvidence, None)],
    )
    .unwrap();
    assert!(r.committed && r.changed.map.is_none() && r.map_revision.is_none());
    let r2 = review(
        &ds,
        &[decision(
            "ab2",
            &ab,
            Disposition::Rejected,
            Some(&r.decisions[0].iri),
        )],
    )
    .unwrap();
    assert!(r2.changed.map.is_none());
    assert_eq!(count(&ds, "ResolutionMap", MAPS), 0);
    assert!(map(&ds).is_empty());
    // an accepted separation changes the decisions the map follows, but not the map
    let xy = distinct(&ds, "xy", &["x", "y"]);
    let r3 = review(&ds, &[decision("xy", &xy, Disposition::Accepted, None)]).unwrap();
    let change = r3.changed.map.unwrap();
    assert_eq!(change.number, 1);
    assert!(change.entities.is_empty());
    assert!(map(&ds).is_empty());
}

/// An accepted separation keeps its entities in different clusters, in either order,
/// and a split with a separation in one request is decided on its final decisions.
#[test]
fn separations_refuse_joining_and_allow_splits() {
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    let bc = matched(&ds, "bc", &["b", "c"], None);
    let ac = distinct(&ds, "ac", &["a", "c"]);
    let dab = accept(&ds, "ab", &ab);
    accept(&ds, "ac", &ac);
    let head = ds.store().head_commit().seq;
    assert_eq!(
        code(review(
            &ds,
            &[decision("bc", &bc, Disposition::Accepted, None)]
        )),
        "identity-conflict"
    );
    assert_eq!(
        ds.store().head_commit().seq,
        head,
        "a refusal writes nothing"
    );
    // the other order: the separation meets an existing cluster
    let other = configured();
    let ab2 = matched(&other, "ab", &["a", "b"], None);
    let bc2 = matched(&other, "bc", &["b", "c"], None);
    let ac2 = distinct(&other, "ac", &["a", "c"]);
    accept(&other, "ab", &ab2);
    accept(&other, "bc", &bc2);
    assert_eq!(
        code(review(
            &other,
            &[decision("ac", &ac2, Disposition::Accepted, None)]
        )),
        "identity-conflict"
    );
    // joining and separating in one request conflicts as well
    let third = configured();
    let ab3 = matched(&third, "ab", &["a", "b"], None);
    let ab3d = distinct(&third, "abd", &["a", "b"]);
    assert_eq!(
        code(review(
            &third,
            &[
                decision("ab", &ab3, Disposition::Accepted, None),
                decision("abd", &ab3d, Disposition::Accepted, None),
            ]
        )),
        "identity-conflict"
    );
    // a split that reverses a~b and accepts b~c, with a~c separate, is allowed
    let r = review(
        &ds,
        &[
            decision("ab2", &ab, Disposition::Rejected, Some(&dab)),
            decision("bc", &bc, Disposition::Accepted, None),
        ],
    )
    .unwrap();
    assert_eq!(map(&ds), pairs(&["b b", "c b"]));
    assert_eq!(r.changed.map.unwrap().decisions_ended, vec![dab]);
}

/// A14: retries and replays never duplicate decisions or revisions, a stale head or
/// precondition writes nothing, and a dry run previews without writing.
#[test]
fn retries_replays_and_stale_requests() {
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    let mut o = reviewer();
    o.idempotency_key = Some("k".into());
    o.if_head = Some(ds.store().head_commit().seq);
    let d = [decision("ab", &ab, Disposition::Accepted, None)];
    // a dry run first
    let mut dry = o.clone();
    dry.dry_run = true;
    let preview = review_as(&ds, &d, &dry, all(), 1).unwrap();
    assert!(!preview.committed && preview.preview.is_some());
    assert!(map(&ds).is_empty());
    assert_eq!(count(&ds, "ResolutionMap", MAPS), 0);
    let first = review_as(&ds, &d, &o, all(), 1).unwrap();
    assert!(first.committed);
    let again = review_as(&ds, &d, &o, all(), 1).unwrap();
    assert!(again.replayed && !again.committed);
    assert_eq!(again.commit, first.commit);
    assert_eq!(again.decisions[0].iri, first.decisions[0].iri);
    assert_eq!(again.map_revision, first.map_revision);
    assert_eq!(count(&ds, "ResolutionMap", MAPS), 1);
    assert_eq!(count(&ds, "ReviewDecision", DECISIONS), 1);
    assert_eq!(
        code(review_as(
            &ds,
            &[decision("ab", &ab, Disposition::Rejected, None)],
            &o,
            all(),
            1
        )),
        "idempotency-conflict"
    );
    // without a key the same decision is stale
    assert_eq!(code(review(&ds, &d)), "decision-superseded");
    // a stale head, digest and policy version
    let bc = matched(&ds, "bc", &["b", "c"], None);
    let mut stale = reviewer();
    stale.if_head = Some(first.commit);
    let head = ds.store().head_commit().seq;
    assert_eq!(
        code(review_as(
            &ds,
            &[decision("bc", &bc, Disposition::Accepted, None)],
            &stale,
            all(),
            1
        )),
        "head-changed"
    );
    assert_eq!(
        code(review(
            &ds,
            &[decision(
                "bc",
                &(bc.0.clone(), ab.1),
                Disposition::Accepted,
                None
            )]
        )),
        "target-changed"
    );
    assert_eq!(
        code(review_as(
            &ds,
            &[decision("bc", &bc, Disposition::Accepted, None)],
            &reviewer(),
            all(),
            2
        )),
        "policy-changed"
    );
    assert_eq!(ds.store().head_commit().seq, head);
    assert_eq!(map(&ds), pairs(&["a a", "b a"]));
}

struct Refuse;

impl evidence::AuthorityFence for Refuse {
    fn enter(&self) -> sparkles::Result<Box<dyn std::any::Any>> {
        Err(sparkles::managed::ManagedError::error(
            sparkles::managed::ManagedErrorKind::AuthorityChanged,
            "revoked",
        ))
    }
}

/// A14: an operation refused at its publication publishes nothing, and a cancelled
/// one never starts.
#[test]
fn an_interrupted_review_publishes_nothing() {
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    let head = ds.store().head_commit().seq;
    let mut o = reviewer();
    o.authority = Some(Arc::new(Refuse));
    assert_eq!(
        code(review_as(
            &ds,
            &[decision("ab", &ab, Disposition::Accepted, None)],
            &o,
            all(),
            1
        )),
        "authority-changed"
    );
    let control = Control::none();
    control.cancel.cancel();
    let mut o = reviewer();
    o.if_head = Some(head);
    assert!(
        evidence::review(
            None,
            &ds,
            &ds,
            "people",
            1,
            &[decision("ab", &ab, Disposition::Accepted, None)],
            &o,
            &mut |_, _| all(),
            &control,
        )
        .is_err()
    );
    assert_eq!(ds.store().head_commit().seq, head);
    assert!(map(&ds).is_empty());
    assert_eq!(count(&ds, "ReviewDecision", DECISIONS), 0);
    // the same request then succeeds once
    accept(&ds, "ab", &ab);
    assert_eq!(map(&ds), pairs(&["a a", "b a"]));
}

/// A caller whose view hides the preferred entities of the restricted identity graph.
fn masking_preferred_entities() -> Option<Arc<GraphAccess>> {
    Some(mask_predicates_in(
        "preferred",
        &[&format!("{EV}preferredEntity")],
        Some(&[HIDDEN]),
        Graphs::All,
        Graphs::All,
        Limits::default(),
    ))
}

/// A11: a reviewer who cannot read a proposal that its clusters depend on is refused
/// exactly as for an unreadable target, and one who cannot read an identity graph of
/// the boundary is refused before anything is read.
#[test]
fn hidden_proposals_answer_as_an_unavailable_target() {
    let ds = configured();
    let ab = propose_in(
        &ds,
        HIDDEN,
        proposal(
            "ab",
            IdentityRelation::PossibleMatch,
            &["a", "b"],
            Some("a"),
        ),
    );
    accept(&ds, "ab", &ab);
    let bc = matched(&ds, "bc", &["b", "c"], None);
    let head = ds.store().head_commit().seq;
    let answer = |target: Target, access: Option<Arc<GraphAccess>>| {
        let e = review_as(
            &ds,
            &[decision("x", &target, Disposition::Accepted, None)],
            &reviewer(),
            access,
            1,
        )
        .unwrap_err();
        (e.code().to_string(), e.to_string())
    };
    let missing_target = (iri("urn:uuid:00000000-0000-4000-8000-000000000000"), bc.1);
    // an identity graph of the boundary the caller cannot read refuses every review
    let without_graph = read_graphs_write_all(&[SOURCES, CLAIMS, IDENTITY, MAPS, DECISIONS, MAP]);
    let hidden = answer(bc.clone(), without_graph.clone());
    let missing = answer(missing_target.clone(), without_graph);
    assert_eq!(hidden.0, "not-permitted", "{hidden:?}");
    assert_eq!(hidden, missing);
    // an effective proposal whose triples the caller's view masks
    let hidden = answer(bc.clone(), masking_preferred_entities());
    let missing = answer(missing_target, masking_preferred_entities());
    assert_eq!(hidden.0, "evidence-unavailable");
    assert_eq!(hidden, missing);
    assert_eq!(ds.store().head_commit().seq, head);
    // a reviewer who reads every identity graph accepts
    accept(&ds, "bc", &bc);
    assert_eq!(map(&ds), pairs(&["a a", "b a", "c a"]));
}

/// A masked proposal that no decision accepts takes no part in a cluster, so it
/// neither refuses the review nor counts toward its bounds.
#[test]
fn a_masked_proposal_without_effect_is_left_out() {
    let ds = configured();
    let bd = propose_in(
        &ds,
        HIDDEN,
        proposal(
            "bd",
            IdentityRelation::PossibleMatch,
            &["b", "d"],
            Some("d"),
        ),
    );
    let bc = matched(&ds, "bc", &["b", "c"], None);
    review_as(
        &ds,
        &[decision("bc", &bc, Disposition::Accepted, None)],
        &reviewer(),
        masking_preferred_entities(),
        1,
    )
    .unwrap();
    assert_eq!(map(&ds), pairs(&["b b", "c b"]));
    assert_ne!(bd.0, bc.0);
}

/// Grants: a reviewer needs update and read grants on the decisions, maps and output
/// graphs.
#[test]
fn a_reviewer_without_grants_is_refused() {
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    let mut o = reviewer();
    o.write = read_all_write_graphs(&[DECISIONS, MAP]);
    let e = review_as(
        &ds,
        &[decision("ab", &ab, Disposition::Accepted, None)],
        &o,
        all(),
        1,
    )
    .unwrap_err();
    assert!(matches!(e, sparkles::Error::NotPermitted(_)), "{e:?}");
    let unreadable = read_graphs_write_all(&[IDENTITY, DECISIONS, MAP]);
    let e = review_as(
        &ds,
        &[decision("ab", &ab, Disposition::Accepted, None)],
        &reviewer(),
        unreadable,
        1,
    )
    .unwrap_err();
    assert!(matches!(e, sparkles::Error::NotPermitted(_)), "{e:?}");
    assert!(map(&ds).is_empty());
}

/// The managed-write integrity acceptance for identity records and maps.
#[test]
fn direct_edits_of_identity_graphs_are_refused() {
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    accept(&ds, "ab", &ab);
    for g in [IDENTITY, MAPS, MAP, DECISIONS] {
        let e = ds
            .update(&format!("DELETE WHERE {{ GRAPH <{g}> {{ ?s ?p ?o }} }}"))
            .unwrap_err();
        assert_eq!(e.code(), "profile-managed-graph", "{g}");
        let e = ds
            .update(&format!(
                "INSERT DATA {{ GRAPH <{g}> {{ <urn:person:x> <{EV}resolvesTo> <urn:person:a> }} }}"
            ))
            .unwrap_err();
        assert_eq!(e.code(), "profile-managed-graph", "{g}");
    }
    assert_eq!(map(&ds), pairs(&["a a", "b a"]));
}

/// A detach and new protection of a map graph makes the map unavailable, and a
/// cleared maps graph with a populated output does as well.
#[test]
fn a_changed_protection_makes_the_map_unavailable() {
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    let cd = matched(&ds, "cd", &["c", "d"], None);
    accept(&ds, "ab", &ab);
    evidence::detach(&ds, MAPS).unwrap();
    ds.update(&format!("CLEAR GRAPH <{MAPS}>")).unwrap();
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
    let head = ds.store().head_commit().seq;
    assert_eq!(
        code(review(
            &ds,
            &[decision("cd", &cd, Disposition::Accepted, None)]
        )),
        "projection-unavailable"
    );
    assert_eq!(
        code(evidence::resolve_entities(
            &ds,
            &ds,
            "people",
            &[e("a")],
            all(),
            &Control::none()
        )),
        "projection-unavailable"
    );
    assert_eq!(ds.store().head_commit().seq, head);
    // a changed protection of the output graph
    let other = configured();
    let ab = matched(&other, "ab", &["a", "b"], None);
    let cd = matched(&other, "cd", &["c", "d"], None);
    accept(&other, "ab", &ab);
    evidence::detach(&other, MAP).unwrap();
    evidence::configure(&other, &settings(1), &Control::none()).unwrap();
    assert_eq!(
        code(review(
            &other,
            &[decision("cd", &cd, Disposition::Accepted, None)]
        )),
        "projection-unavailable"
    );
}

/// Policy versions: decisions under an earlier version stay effective.
#[test]
fn decisions_of_an_earlier_policy_version_stay_effective() {
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    let bc = matched(&ds, "bc", &["b", "c"], None);
    accept(&ds, "ab", &ab);
    evidence::configure(&ds, &settings(2), &Control::none()).unwrap();
    review_as(
        &ds,
        &[decision("bc", &bc, Disposition::Accepted, None)],
        &reviewer(),
        all(),
        2,
    )
    .unwrap();
    assert_eq!(map(&ds), pairs(&["a a", "b a", "c a"]));
}

/// The resolution read answers the selected entity, the cluster and the decisions
/// that join it, and refuses a caller that cannot read the map.
#[test]
fn resolution_reads_the_current_map() {
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    let bc = matched(&ds, "bc", &["b", "c"], None);
    let dab = accept(&ds, "ab", &ab);
    let dbc = accept(&ds, "bc", &bc);
    let r = evidence::resolve_entities(
        &ds,
        &ds,
        "people",
        &[e("c"), e("z")],
        all(),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(r.number, 2);
    assert!(r.revision.is_some());
    assert_eq!(r.entities[0].representative, e("a"));
    assert_eq!(r.entities[0].members, vec![e("a"), e("b"), e("c")]);
    assert!(r.entities[0].members_complete);
    let mut expected = vec![dab, dbc];
    expected.sort();
    assert_eq!(r.entities[0].decisions, expected);
    // an entity the map does not name resolves to itself
    assert_eq!(r.entities[1].representative, e("z"));
    assert_eq!(r.entities[1].members, vec![e("z")]);
    assert!(r.entities[1].decisions.is_empty());
    let unreadable = read_graphs_write_all(&[IDENTITY, DECISIONS, MAPS]);
    assert!(matches!(
        evidence::resolve_entities(&ds, &ds, "people", &[e("a")], unreadable, &Control::none()),
        Err(sparkles::Error::NotPermitted(_))
    ));
    assert!(
        evidence::resolve_entities(&ds, &ds, "nobody", &[e("a")], all(), &Control::none()).is_err()
    );
    assert!(evidence::resolve_entities(&ds, &ds, "people", &[], all(), &Control::none()).is_err());
}

/// Proposals refuse malformed entity sets, and a review policy and a matching policy
/// each review only their own kind of record.
#[test]
fn proposals_and_policies_keep_their_kinds() {
    let ds = configured();
    let mut o = ProposeOptions::new(iri("urn:principal:matcher"));
    o.identity_graph = Some(iri(IDENTITY));
    for bad in [
        proposal("one", IdentityRelation::PossibleMatch, &["a"], None),
        proposal("twice", IdentityRelation::PossibleMatch, &["a", "a"], None),
        proposal(
            "outside",
            IdentityRelation::PossibleMatch,
            &["a", "b"],
            Some("c"),
        ),
        proposal(
            "distinct",
            IdentityRelation::DistinctEntities,
            &["a", "b"],
            Some("a"),
        ),
    ] {
        let e = evidence::propose(
            None,
            &ds,
            &ds,
            &EvidenceInput {
                identities: vec![bad],
                ..Default::default()
            },
            &o,
            &mut |_, _| all(),
            &Control::none(),
        )
        .unwrap_err();
        assert_eq!(e.code(), "invalid", "{e}");
    }
    // the order of the entities does not change the proposal's identity or digest
    let x = matched(&ds, "same", &["a", "b"], None);
    let y = matched(&ds, "same", &["b", "a"], None);
    assert_eq!(x, y);
    // a proposal is not a claim: the resolver answers a record of another kind as a
    // conflict with the kinds the review expects
    let mut claims = settings(1);
    claims.supports = vec!["urn:ev:supports".into()];
    claims.projections.push("urn:ev:accepted".into());
    claims.policies.insert(
        "claims".into(),
        evidence::Policy {
            version: 1,
            admitted_kinds: vec![evidence::ClaimKind::Reported],
            required_scope: Vec::new(),
            conflicts: evidence::ConflictMode::Refuse,
            boundary: vec![CLAIMS.into(), SOURCES.into()],
            decisions: DECISIONS.into(),
            supports: "urn:ev:supports".into(),
            output: "urn:ev:accepted".into(),
        },
    );
    evidence::configure(&ds, &claims, &Control::none()).unwrap();
    let mut o = reviewer();
    o.if_head = Some(ds.store().head_commit().seq);
    assert_eq!(
        code(evidence::review(
            None,
            &ds,
            &ds,
            "claims",
            1,
            &[decision("x", &x, Disposition::Accepted, None)],
            &o,
            &mut |_, _| all(),
            &Control::none(),
        )),
        "immutable-record-conflict"
    );
}

/// The proposals, decisions and map revisions the operations write conform to the
/// profile's shapes.
#[cfg(feature = "shacl")]
#[test]
fn written_records_conform_to_the_profile_shapes() {
    use oxrdfio::RdfFormat;
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], Some("b"));
    let xy = distinct(&ds, "xy", &["x", "y"]);
    let d = accept(&ds, "ab", &ab);
    accept(&ds, "xy", &xy);
    review(
        &ds,
        &[decision("ab2", &ab, Disposition::Rejected, Some(&d))],
    )
    .unwrap();
    let copy = Dataset::memory();
    let mut nt = String::new();
    for g in [IDENTITY, DECISIONS, MAPS] {
        for t in ds
            .construct(&format!(
                "CONSTRUCT {{ ?s ?p ?o }} WHERE {{ GRAPH <{g}> {{ ?s ?p ?o }} }}"
            ))
            .unwrap()
            .iter()
        {
            nt.push_str(&format!("{t} .\n"));
        }
    }
    copy.load_str(&nt, RdfFormat::NTriples).unwrap();
    let shapes = sparkles_shacl::Shapes::parse(
        evidence::profile(1).unwrap().shapes,
        RdfFormat::Turtle,
        None,
    )
    .unwrap();
    let report = copy
        .validation()
        .shacl(&shapes, &Default::default())
        .unwrap();
    assert!(report.conforms, "{report:?}");
    for class in ["IdentityProposal", "ReviewDecision", "ResolutionMap"] {
        assert!(
            copy.ask(&format!("ASK {{ ?x a <{EV}{class}> }}")).unwrap(),
            "{class}"
        );
    }
}

/// A review on a branch changes the branch's map only.
#[test]
fn a_review_on_a_branch_changes_its_map_only() {
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    ds.store()
        .create_branch("draft", &Default::default())
        .unwrap();
    let branch = ds.branch("draft").unwrap();
    let mut o = reviewer();
    o.if_head = Some(branch.store().head_commit().seq);
    evidence::review(
        None,
        &ds,
        &branch,
        "people",
        1,
        &[decision("ab", &ab, Disposition::Accepted, None)],
        &o,
        &mut |_, _| all(),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(map(&branch), pairs(&["a a", "b a"]));
    assert!(map(&ds).is_empty());
    let r = evidence::resolve_entities(&ds, &branch, "people", &[e("b")], all(), &Control::none())
        .unwrap();
    assert_eq!(r.entities[0].representative, e("a"));
}

/// A map is built from the identity graphs of its boundary. Removing one of them, or
/// detaching and protecting it again, leaves the map following matches that are no
/// longer read, so reviews and reads answer `projection-unavailable` and change
/// nothing until the boundary is restored. A graph added to the boundary is accepted.
#[test]
fn a_changed_boundary_makes_the_map_unavailable() {
    let ds = configured();
    let ab = propose_in(
        &ds,
        HIDDEN,
        proposal(
            "ab",
            IdentityRelation::PossibleMatch,
            &["a", "b"],
            Some("b"),
        ),
    );
    accept(&ds, "ab", &ab);
    let bc = matched(&ds, "bc", &["b", "c"], Some("c"));
    assert_eq!(map(&ds), pairs(&["a b", "b b"]));
    let refused = |ds: &Dataset| {
        let head = ds.store().head_commit().seq;
        assert_eq!(
            code(review(
                ds,
                &[decision("bc", &bc, Disposition::Accepted, None)]
            )),
            "projection-unavailable"
        );
        assert_eq!(
            code(evidence::resolve_entities(
                ds,
                ds,
                "people",
                &[e("a")],
                all(),
                &Control::none()
            )),
            "projection-unavailable"
        );
        assert_eq!(ds.store().head_commit().seq, head);
        assert_eq!(map(ds), pairs(&["a b", "b b"]));
    };
    // removed from the boundary
    evidence::configure(
        &ds,
        &settings_with(1, &[IDENTITY, SOURCES, CLAIMS]),
        &Control::none(),
    )
    .unwrap();
    refused(&ds);
    // restored
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
    // the smallest preferred entity of the restored cluster
    accept(&ds, "bc", &bc);
    assert_eq!(map(&ds), pairs(&["a b", "b b", "c b"]));

    // detached and protected again, so its proposals no longer authenticate
    let other = configured();
    let ab = propose_in(
        &other,
        HIDDEN,
        proposal(
            "ab",
            IdentityRelation::PossibleMatch,
            &["a", "b"],
            Some("b"),
        ),
    );
    accept(&other, "ab", &ab);
    let bc = matched(&other, "bc", &["b", "c"], Some("c"));
    evidence::detach(&other, HIDDEN).unwrap();
    evidence::configure(&other, &settings(1), &Control::none()).unwrap();
    let head = other.store().head_commit().seq;
    assert_eq!(
        code(review(
            &other,
            &[decision("bc", &bc, Disposition::Accepted, None)]
        )),
        "projection-unavailable"
    );
    assert_eq!(other.store().head_commit().seq, head);
    assert_eq!(map(&other), pairs(&["a b", "b b"]));

    // a graph added to the boundary keeps the map available
    let added = Dataset::memory();
    evidence::configure(
        &added,
        &settings_with(1, &[IDENTITY, SOURCES, CLAIMS]),
        &Control::none(),
    )
    .unwrap();
    let ab = matched(&added, "ab", &["a", "b"], None);
    accept(&added, "ab", &ab);
    evidence::configure(&added, &settings(1), &Control::none()).unwrap();
    let cd = propose_in(
        &added,
        HIDDEN,
        proposal("cd", IdentityRelation::PossibleMatch, &["b", "d"], None),
    );
    accept(&added, "cd", &cd);
    assert_eq!(map(&added), pairs(&["a a", "b a", "d a"]));
}

/// A resolution read of every member of one long cluster reads the cluster once.
#[test]
fn a_resolution_of_every_member_reads_its_cluster_once() {
    let ds = configured();
    let names: Vec<String> = (0..100).map(|i| format!("m{i:03}")).collect();
    let mut decisions = Vec::new();
    for (i, w) in names.windows(2).enumerate() {
        let t = matched(&ds, &format!("chain{i}"), &[&w[0], &w[1]], None);
        decisions.push(decision(&format!("d{i}"), &t, Disposition::Accepted, None));
    }
    review(&ds, &decisions).unwrap();
    let entities: Vec<NamedNode> = names.iter().map(|n| e(n)).collect();
    let r =
        evidence::resolve_entities(&ds, &ds, "people", &entities, all(), &Control::none()).unwrap();
    assert_eq!(r.entities.len(), 100);
    for x in &r.entities {
        assert_eq!(x.representative, e("m000"));
        assert_eq!(x.members.len(), 100);
        assert_eq!(x.decisions.len(), 99);
    }
}

fn masking_with_limit(
    predicate: &str,
    graph: &str,
    max_hidden: Option<u64>,
) -> Option<Arc<GraphAccess>> {
    let mut limits = Limits::default();
    if let Some(max_hidden) = max_hidden {
        limits.max_hidden = max_hidden;
    }
    mask_predicate_with_limits(predicate, graph, limits)
}

/// More proposals naming an entity than one review reads, all hidden from the
/// caller, answer exactly as an unavailable target and report no count of their own,
/// while the same store read in full answers `incomplete-evidence`.
#[test]
fn hidden_proposals_beyond_the_bound_report_no_count() {
    let ds = configured();
    let mut o = ProposeOptions::new(iri("urn:principal:matcher"));
    o.identity_graph = Some(iri(HIDDEN));
    // one more than the bound, so that the caller's masked view stays within the
    // resolution budget
    for batch in 0..11 {
        let size = if batch == 10 { 1 } else { 1000 };
        let identities = (0..size)
            .map(|i| {
                let n = batch * 1000 + i;
                let mut p = proposal(
                    &format!("hidden{n}"),
                    IdentityRelation::PossibleMatch,
                    &["b", &format!("h{n}")],
                    Some("b"),
                );
                p.key = key(&format!("p{n}"));
                p
            })
            .collect();
        evidence::propose(
            None,
            &ds,
            &ds,
            &EvidenceInput {
                identities,
                ..Default::default()
            },
            &o,
            &mut |_, _| all(),
            &Control::none(),
        )
        .unwrap();
    }
    let bc = matched(&ds, "bc", &["b", "c"], None);
    // the caller cannot see which entities the hidden proposals name
    let masked = masking(&format!("{EV}entity"), HIDDEN);
    let answer = |target: Target, access: Option<Arc<GraphAccess>>| {
        let e = review_as(
            &ds,
            &[decision("x", &target, Disposition::Accepted, None)],
            &reviewer(),
            access,
            1,
        )
        .unwrap_err();
        (e.code().to_string(), e.to_string())
    };
    let hidden = answer(bc.clone(), masked.clone());
    let missing = answer(
        (iri("urn:uuid:00000000-0000-4000-8000-000000000000"), bc.1),
        masked,
    );
    // With this many hidden triples the resolution budget of the caller's view refuses
    // first, for any target alike, and a smaller hidden set reaches the clusters, which
    // answer as the target being unavailable. Either way the two answers are the same.
    assert_eq!(hidden, missing);
    assert_eq!(answer(bc, all()).0, "incomplete-evidence");
    assert!(map(&ds).is_empty());
}

/// A mask over a revision's boundary protections cannot hide that the map was built
/// from a graph that has left the boundary.
#[test]
fn a_masked_revision_is_refused_by_the_resolution_read() {
    let ds = configured();
    let ab = propose_in(
        &ds,
        HIDDEN,
        proposal("ab", IdentityRelation::PossibleMatch, &["a", "b"], None),
    );
    accept(&ds, "ab", &ab);
    let masked = masking(&format!("{EV}boundaryProtection"), MAPS);
    let read = |access: Option<Arc<GraphAccess>>| {
        evidence::resolve_entities(&ds, &ds, "people", &[e("a")], access, &Control::none())
    };
    // a masked latest revision is refused even before the boundary changes
    assert_eq!(code(read(masked.clone())), "projection-unavailable");
    assert_eq!(read(all()).unwrap().entities[0].representative, e("a"));
    evidence::configure(
        &ds,
        &settings_with(1, &[IDENTITY, SOURCES, CLAIMS]),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(code(read(masked)), "projection-unavailable");
    assert_eq!(code(read(all())), "projection-unavailable");
}

/// When the caller's view splits a cluster, each requested entity answers the
/// decisions of the component it reaches, whatever else the request names and in
/// whatever order.
#[test]
fn a_resolution_answers_each_entity_as_alone() {
    let ds = configured();
    let ab = propose_in(
        &ds,
        HIDDEN,
        proposal("ab", IdentityRelation::PossibleMatch, &["a", "b"], None),
    );
    let bc = matched(&ds, "bc", &["b", "c"], None);
    accept(&ds, "ab", &ab);
    let dbc = accept(&ds, "bc", &bc);
    let masked = masking(&format!("{EV}entity"), HIDDEN);
    let decisions = |entities: &[&str]| -> Vec<Vec<NamedNode>> {
        let entities: Vec<NamedNode> = entities.iter().map(|n| e(n)).collect();
        evidence::resolve_entities(
            &ds,
            &ds,
            "people",
            &entities,
            masked.clone(),
            &Control::none(),
        )
        .unwrap()
        .entities
        .into_iter()
        .map(|x| x.decisions)
        .collect()
    };
    let b = decisions(&["b"]).remove(0);
    assert_eq!(b, vec![dbc]);
    assert_eq!(decisions(&["a", "b"])[1], b);
    assert_eq!(decisions(&["b", "a"])[0], b);
    assert_eq!(decisions(&["a"])[0], decisions(&["b", "a"])[1]);
}

/// A proposal or decision the caller's view hides any triple of takes no part in what
/// the resolution read answers, even when the hidden triple is not one the cluster
/// needs: the read neither counts the proposal toward a cluster nor reveals the
/// decision that accepts it.
#[test]
fn a_resolution_leaves_out_masked_proposals_and_decisions() {
    let ds = configured();
    let ab = propose_in(
        &ds,
        HIDDEN,
        proposal("ab", IdentityRelation::PossibleMatch, &["a", "b"], None),
    );
    let bc = matched(&ds, "bc", &["b", "c"], None);
    let dab = accept(&ds, "ab", &ab);
    let dbc = accept(&ds, "bc", &bc);
    let read = |entities: &[&str], access: Option<Arc<GraphAccess>>| {
        let entities: Vec<NamedNode> = entities.iter().map(|n| e(n)).collect();
        evidence::resolve_entities(&ds, &ds, "people", &entities, access, &Control::none())
            .unwrap()
            .entities
    };
    let mut both = vec![dab.clone(), dbc.clone()];
    both.sort();
    assert_eq!(read(&["b"], all())[0].decisions, both);
    // the restricted proposal's attribution is hidden, so it joins nothing
    let attribution = masking("http://www.w3.org/ns/prov#wasAttributedTo", HIDDEN);
    assert_eq!(
        read(&["b"], attribution.clone())[0].decisions,
        vec![dbc.clone()]
    );
    assert_eq!(
        read(&["a"], attribution.clone())[0].decisions,
        Vec::<NamedNode>::new()
    );
    assert_eq!(read(&["a", "b"], attribution)[1].decisions, vec![dbc]);
    // every decision's target digest is hidden, so no decision is revealed
    let decisions = masking(&format!("{EV}targetDigest"), DECISIONS);
    let r = read(&["b"], decisions);
    assert!(r[0].decisions.is_empty(), "{r:?}");
    // the map itself is read in the caller's view
    assert_eq!(r[0].representative, e("a"));
    // decision targets the view hides are not counted, so they cannot reach a bound
    let targets = masking(&format!("{EV}target"), DECISIONS);
    let r = read(&["b"], targets);
    assert!(r[0].decisions.is_empty(), "{r:?}");
}

/// Removing an identity graph from the boundary makes the map unavailable; an
/// administered rebuild recomputes the clusters in the new boundary, rewrites the output
/// graph atomically, records the new boundary in a fresh map revision, conforms to the
/// v1 shapes, supports dry-run and idempotent replay, exposes changed identities for
/// dependents and restores reviews and reads.
#[test]
fn rebuilding_after_boundary_removal_recomputes_clusters_and_restores_operations() {
    let ds = configured();
    let ab = propose_in(
        &ds,
        HIDDEN,
        proposal(
            "ab",
            IdentityRelation::PossibleMatch,
            &["a", "b"],
            Some("b"),
        ),
    );
    let bc = matched(&ds, "bc", &["b", "c"], Some("c"));
    let de = matched(&ds, "de", &["d", "e"], None);
    let ef = propose_in(
        &ds,
        HIDDEN,
        proposal("ef", IdentityRelation::PossibleMatch, &["e", "f"], None),
    );
    let dab = accept(&ds, "ab", &ab);
    let dbc = accept(&ds, "bc", &bc);
    let dde = accept(&ds, "de", &de);
    let r4 = review(&ds, &[decision("ef", &ef, Disposition::Accepted, None)]).unwrap();
    let def = r4.decisions[0].iri.clone();
    let rev4 = r4.map_revision.clone().unwrap();
    assert_eq!(map(&ds), pairs(&["a b", "b b", "c b", "d d", "e d", "f d"]));

    // An assessment that consumes rev4 so we can verify dependents discovery after rebuild.
    let mut po = ProposeOptions::new(iri("urn:principal:analyst"));
    po.proposal_graph = Some(iri(CLAIMS));
    let assessed = evidence::propose(
        None,
        &ds,
        &ds,
        &EvidenceInput {
            assessments: vec![evidence::AssessmentInput {
                version: RecordVersion::V1,
                key: key("a1"),
                occurrence_key: key("a1"),
                target: evidence::RecordRef::Existing(ab.0.clone()),
                conclusion: oxrdf::Term::NamedNode(iri("urn:conclusion:ok")),
                method: evidence::MethodRef {
                    method: iri("urn:method:check"),
                    version: key("1"),
                },
                configuration_digest: format!("sha256:{}", "1".repeat(64)).parse().unwrap(),
                evaluated_at: oxrdf::Literal::new_typed_literal(
                    "2026-01-02T00:00:00Z",
                    oxrdf::vocab::xsd::DATE_TIME,
                ),
                attributed_evaluator: iri("urn:analyst"),
                scope: Default::default(),
                inputs: vec![evidence::RecordRef::Existing(rev4.clone())],
                confidence: None,
            }],
            ..Default::default()
        },
        &po,
        &mut |_, _| all(),
        &Control::none(),
    )
    .unwrap();
    let assessment = assessed.records[0].iri.clone();

    // Remove HIDDEN from the boundary -> projection-unavailable.
    evidence::configure(
        &ds,
        &settings_with(1, &[IDENTITY, SOURCES, CLAIMS]),
        &Control::none(),
    )
    .unwrap();
    let cg = matched(&ds, "cg", &["c", "g"], None);
    assert_eq!(
        code(review(
            &ds,
            &[decision("cg", &cg, Disposition::Accepted, None)]
        )),
        "projection-unavailable"
    );
    assert_eq!(
        code(evidence::resolve_entities(
            &ds,
            &ds,
            "people",
            &[e("b")],
            all(),
            &Control::none()
        )),
        "projection-unavailable"
    );

    // Dry run previews the rebuild without committing or changing the map.
    let head = ds.store().head_commit().seq;
    let mut dry = ReviewOptions::new(iri("urn:principal:admin"));
    dry.dry_run = true;
    dry.if_head = Some(head);
    let preview =
        evidence::rebuild_resolution_map(&ds, &ds, "people", Some(1), &dry, &Control::none())
            .unwrap();
    assert!(!preview.committed);
    assert!(!preview.replayed);
    assert!(preview.preview.is_some());
    assert_eq!(preview.number, 5);
    assert_eq!(preview.previous.as_ref(), Some(&rev4));
    assert_eq!(preview.boundary, vec![iri(IDENTITY)]);
    assert_eq!(ds.store().head_commit().seq, head);
    assert_eq!(
        code(evidence::resolve_entities(
            &ds,
            &ds,
            "people",
            &[e("b")],
            all(),
            &Control::none()
        )),
        "projection-unavailable"
    );

    // Actual rebuild with idempotency key.
    let mut admin = ReviewOptions::new(iri("urn:principal:admin"));
    admin.idempotency_key = Some("rebuild-after-boundary-removal".into());
    admin.if_head = Some(head);
    let rebuilt =
        evidence::rebuild_resolution_map(&ds, &ds, "people", Some(1), &admin, &Control::none())
            .unwrap();
    assert!(rebuilt.committed);
    assert!(!rebuilt.replayed);
    assert_eq!(rebuilt.number, 5);
    assert_eq!(rebuilt.previous.as_ref(), Some(&rev4));
    assert_eq!(rebuilt.boundary, vec![iri(IDENTITY)]);
    let mc = rebuilt.changed.map.as_ref().unwrap();
    assert_eq!(mc.revision, rebuilt.revision);
    assert_eq!(mc.previous.as_ref(), Some(&rev4));
    assert!(mc.decisions_added.is_empty());
    let mut expected_ended = vec![dab, def];
    expected_ended.sort();
    assert_eq!(mc.decisions_ended, expected_ended);
    assert_eq!(map(&ds), pairs(&["b c", "c c", "d d", "e d"]));

    // Replay returns the first receipt with empty changed.
    let replayed =
        evidence::rebuild_resolution_map(&ds, &ds, "people", Some(1), &admin, &Control::none())
            .unwrap();
    assert!(!replayed.committed);
    assert!(replayed.replayed);
    assert_eq!(replayed.operation, rebuilt.operation);
    assert_eq!(replayed.commit, rebuilt.commit);
    assert_eq!(replayed.revision, rebuilt.revision);
    assert_eq!(replayed.number, 5);
    assert_eq!(replayed.previous.as_ref(), Some(&rev4));
    assert_eq!(replayed.boundary, vec![iri(IDENTITY)]);
    assert_eq!(replayed.changed, evidence::Changed::default());

    // Different payload under same idempotency key -> idempotency-conflict.
    assert_eq!(
        code(evidence::rebuild_resolution_map(
            &ds,
            &ds,
            "people",
            None,
            &admin,
            &Control::none()
        )),
        "idempotency-conflict"
    );

    // Dependents of the rebuilt operation's changed identities find the assessment on rev4.
    let deps = evidence::find_dependents(
        &ds,
        &ds,
        &rebuilt.changed.identities(),
        false,
        all(),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(deps.dependents.len(), 1);
    assert_eq!(deps.dependents[0].assessment, assessment);
    assert_eq!(deps.dependents[0].on, rev4);

    // Resolution reads succeed in the new boundary.
    let resolved = evidence::resolve_entities(
        &ds,
        &ds,
        "people",
        &[e("a"), e("b"), e("d"), e("f")],
        all(),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(resolved.revision.as_ref(), Some(&rebuilt.revision));
    assert_eq!(resolved.number, 5);
    assert_eq!(resolved.entities[0].representative, e("a"));
    assert_eq!(resolved.entities[0].members, vec![e("a")]);
    assert!(resolved.entities[0].decisions.is_empty());
    assert_eq!(resolved.entities[1].representative, e("c"));
    assert_eq!(resolved.entities[1].members, vec![e("b"), e("c")]);
    assert_eq!(resolved.entities[1].decisions, vec![dbc]);
    assert_eq!(resolved.entities[2].representative, e("d"));
    assert_eq!(resolved.entities[2].members, vec![e("d"), e("e")]);
    assert_eq!(resolved.entities[2].decisions, vec![dde]);
    assert_eq!(resolved.entities[3].representative, e("f"));

    // Subsequent reviews succeed and chain from the rebuilt revision.
    let r6 = review(&ds, &[decision("cg", &cg, Disposition::Accepted, None)]).unwrap();
    assert_eq!(r6.changed.map.as_ref().unwrap().number, 6);
    assert_eq!(
        r6.changed.map.as_ref().unwrap().previous.as_ref(),
        Some(&rebuilt.revision)
    );
    assert_eq!(map(&ds), pairs(&["b c", "c c", "d d", "e d", "g c"]));

    // Written ResolutionMap records conform to the profile v1 SHACL shapes.
    #[cfg(feature = "shacl")]
    {
        let copy = Dataset::memory();
        let mut nt = String::new();
        for g in [IDENTITY, DECISIONS, MAPS] {
            for t in ds
                .construct(&format!(
                    "CONSTRUCT {{ ?s ?p ?o }} WHERE {{ GRAPH <{g}> {{ ?s ?p ?o }} }}"
                ))
                .unwrap()
                .iter()
            {
                nt.push_str(&format!("{t} .\n"));
            }
        }
        copy.load_str(&nt, oxrdfio::RdfFormat::NTriples).unwrap();
        let shapes = sparkles_shacl::Shapes::parse(
            evidence::profile(1).unwrap().shapes,
            oxrdfio::RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let report = copy
            .validation()
            .shacl(&shapes, &Default::default())
            .unwrap();
        assert!(report.conforms, "SHACL violations: {report:?}");
    }
}

/// Detaching and re-protecting an identity graph in the boundary invalidates its earlier
/// proposals, so rebuild drops them, records the new protection nonce in the fresh map
/// revision, and allows new proposals in that graph to be reviewed normally.
#[test]
fn rebuilding_after_detached_and_reprotected_identity_graph_restores_map() {
    let ds = configured();
    let ab = propose_in(
        &ds,
        HIDDEN,
        proposal(
            "ab",
            IdentityRelation::PossibleMatch,
            &["a", "b"],
            Some("b"),
        ),
    );
    let cd = matched(&ds, "cd", &["c", "d"], None);
    let dab = accept(&ds, "ab", &ab);
    let dcd = accept(&ds, "cd", &cd);
    assert_eq!(map(&ds), pairs(&["a b", "b b", "c c", "d c"]));

    evidence::detach(&ds, HIDDEN).unwrap();
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
    assert_eq!(
        code(evidence::resolve_entities(
            &ds,
            &ds,
            "people",
            &[e("c")],
            all(),
            &Control::none()
        )),
        "projection-unavailable"
    );

    let rebuilt = evidence::rebuild_resolution_map(
        &ds,
        &ds,
        "people",
        None,
        &ReviewOptions::new(iri("urn:principal:admin")),
        &Control::none(),
    )
    .unwrap();
    assert!(rebuilt.committed);
    assert_eq!(rebuilt.number, 3);
    assert_eq!(rebuilt.boundary, vec![iri(IDENTITY), iri(HIDDEN)]);
    assert_eq!(
        rebuilt.changed.map.as_ref().unwrap().decisions_ended,
        vec![dab]
    );
    assert_eq!(map(&ds), pairs(&["c c", "d c"]));

    // New proposal in the re-protected graph authenticates and reviews cleanly.
    let xy = propose_in(
        &ds,
        HIDDEN,
        proposal("xy", IdentityRelation::PossibleMatch, &["x", "y"], None),
    );
    let dxy = accept(&ds, "xy", &xy);
    assert_eq!(map(&ds), pairs(&["c c", "d c", "x x", "y x"]));
    let resolved = evidence::resolve_entities(
        &ds,
        &ds,
        "people",
        &[e("c"), e("y")],
        all(),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(resolved.entities[0].decisions, vec![dcd]);
    assert_eq!(resolved.entities[1].decisions, vec![dxy]);
}

/// Rebuilding recovers from a detached and re-protected output graph (stripping arbitrary
/// quads written while detached), maps graph (whether cleared or kept), and decisions graph.
#[test]
fn rebuilding_recovers_after_output_maps_or_decisions_protection_change() {
    // 1. Detached output graph edited with stray quads (named nodes, blank subject, blank
    //    object, triple term containing a blank node, and CDT list containing a blank node),
    //    then re-protected.
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    accept(&ds, "ab", &ab);
    evidence::detach(&ds, MAP).unwrap();
    ds.update(&format!(
        "INSERT DATA {{ GRAPH <{MAP}> {{ \
            <urn:person:z> <urn:bogus> \"junk\" . \
            <urn:person:a> <{EV}resolvesTo> <urn:person:z> . \
            _:b0 <urn:bogus> \"bnode-subj\" . \
            <urn:person:z> <urn:bogus> _:b1 . \
            <urn:person:z> <urn:reifies> <<( _:b2 <urn:p> \"v\" )>> . \
            <urn:person:z> <urn:list> \"[_:b3, 1]\"^^<http://w3id.org/awslabs/neptune/SPARQL-CDTs/List> \
        }} }}"
    ))
    .unwrap();
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
    assert_eq!(
        code(evidence::resolve_entities(
            &ds,
            &ds,
            "people",
            &[e("a")],
            all(),
            &Control::none()
        )),
        "projection-unavailable"
    );
    let head = ds.store().head_commit().seq;
    let mut dry_opts = ReviewOptions::new(iri("urn:principal:admin"));
    dry_opts.dry_run = true;
    let dry =
        evidence::rebuild_resolution_map(&ds, &ds, "people", None, &dry_opts, &Control::none())
            .unwrap();
    assert!(!dry.committed);
    assert_eq!(dry.changed.removed.len(), 6);
    assert_eq!(
        dry.preview
            .as_ref()
            .unwrap()
            .commit
            .as_ref()
            .unwrap()
            .deleted,
        6,
        "dry-run must physically delete all 6 detached quads including blank-node quads"
    );
    assert_eq!(ds.store().head_commit().seq, head);

    let r = evidence::rebuild_resolution_map(
        &ds,
        &ds,
        "people",
        None,
        &ReviewOptions::new(iri("urn:principal:admin")),
        &Control::none(),
    )
    .unwrap();
    assert!(r.committed);
    assert_eq!(r.number, 2);
    assert!(r.previous.is_some());
    assert_eq!(r.changed.removed.len(), 6);
    assert_eq!(map(&ds), pairs(&["a a", "b a"]));
    let remaining_quads = ds
        .construct(&format!(
            "CONSTRUCT {{ ?s ?p ?o }} WHERE {{ GRAPH <{MAP}> {{ ?s ?p ?o }} }}"
        ))
        .unwrap()
        .len();
    assert_eq!(
        remaining_quads, 2,
        "output graph must hold ONLY the 2 recomputed resolvesTo triples with no surviving blank-node quads"
    );

    // 2. Detached maps graph (not cleared) then re-protected -> starts a new authenticated
    //    chain at the next revision number.
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    let dab = accept(&ds, "ab", &ab);
    evidence::detach(&ds, MAPS).unwrap();
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
    assert_eq!(
        code(evidence::resolve_entities(
            &ds,
            &ds,
            "people",
            &[e("a")],
            all(),
            &Control::none()
        )),
        "projection-unavailable"
    );
    let r = evidence::rebuild_resolution_map(
        &ds,
        &ds,
        "people",
        None,
        &ReviewOptions::new(iri("urn:principal:admin")),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(r.number, 2);
    assert!(r.previous.is_none());
    assert_eq!(r.changed.map.as_ref().unwrap().decisions_added, vec![dab]);
    assert_eq!(map(&ds), pairs(&["a a", "b a"]));
    let cd = matched(&ds, "cd", &["c", "d"], None);
    accept(&ds, "cd", &cd);
    assert_eq!(map(&ds), pairs(&["a a", "b a", "c c", "d c"]));

    // 3. Detached maps graph cleared, then re-protected -> rebuild mints revision 1.
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    let dab = accept(&ds, "ab", &ab);
    evidence::detach(&ds, MAPS).unwrap();
    ds.update(&format!("CLEAR GRAPH <{MAPS}>")).unwrap();
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
    let r = evidence::rebuild_resolution_map(
        &ds,
        &ds,
        "people",
        None,
        &ReviewOptions::new(iri("urn:principal:admin")),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(r.number, 1);
    assert!(r.previous.is_none());
    assert_eq!(r.changed.map.as_ref().unwrap().decisions_added, vec![dab]);
    assert_eq!(map(&ds), pairs(&["a a", "b a"]));

    // 4. Detached decisions graph re-protected -> old decisions no longer authenticate,
    //    rebuild clears the output graph and records a fresh revision.
    let ds = configured();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    let dab = accept(&ds, "ab", &ab);
    evidence::detach(&ds, DECISIONS).unwrap();
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
    let r = evidence::rebuild_resolution_map(
        &ds,
        &ds,
        "people",
        None,
        &ReviewOptions::new(iri("urn:principal:admin")),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(r.number, 2);
    assert_eq!(r.changed.map.as_ref().unwrap().decisions_ended, vec![dab]);
    assert!(map(&ds).is_empty());
    let resolved =
        evidence::resolve_entities(&ds, &ds, "people", &[e("a")], all(), &Control::none()).unwrap();
    assert_eq!(resolved.entities[0].representative, e("a"));
}

/// Preconditions, access refusals, separation conflicts on re-added boundary graphs,
/// branch independence and persistent restart/reopen durability.
#[test]
fn rebuilding_checks_preconditions_conflicts_branch_and_restart_durability() {
    let ds = configured();
    let ab_hidden = propose_in(
        &ds,
        HIDDEN,
        proposal("ab", IdentityRelation::PossibleMatch, &["a", "b"], None),
    );
    accept(&ds, "ab", &ab_hidden);

    // Preconditions: unknown policy, stale policy version, stale head, masked/missing grants.
    let admin = ReviewOptions::new(iri("urn:principal:admin"));
    assert!(
        evidence::rebuild_resolution_map(&ds, &ds, "nobody", None, &admin, &Control::none())
            .is_err()
    );
    assert_eq!(
        code(evidence::rebuild_resolution_map(
            &ds,
            &ds,
            "people",
            Some(99),
            &admin,
            &Control::none()
        )),
        "policy-changed"
    );
    let mut stale = admin.clone();
    stale.if_head = Some(0);
    assert_eq!(
        code(evidence::rebuild_resolution_map(
            &ds,
            &ds,
            "people",
            None,
            &stale,
            &Control::none()
        )),
        "head-changed"
    );
    let mut masked_opts = admin.clone();
    masked_opts.write = masking(&format!("{EV}entity"), HIDDEN);
    assert!(matches!(
        evidence::rebuild_resolution_map(&ds, &ds, "people", None, &masked_opts, &Control::none()),
        Err(sparkles::Error::NotPermitted(_))
    ));
    let mut narrow_opts = admin.clone();
    narrow_opts.write = read_graphs_write_all(&[IDENTITY, DECISIONS, MAPS, MAP]);
    assert!(matches!(
        evidence::rebuild_resolution_map(&ds, &ds, "people", None, &narrow_opts, &Control::none()),
        Err(sparkles::Error::NotPermitted(_))
    ));

    // Authority fence refusal writes nothing.
    let head = ds.store().head_commit().seq;
    let mut fenced = admin.clone();
    fenced.authority = Some(Arc::new(Refuse));
    assert_eq!(
        code(evidence::rebuild_resolution_map(
            &ds,
            &ds,
            "people",
            None,
            &fenced,
            &Control::none()
        )),
        "authority-changed"
    );
    assert_eq!(ds.store().head_commit().seq, head);

    // Re-adding a previously removed boundary graph whose accepted match conflicts with a
    // separation accepted in the meantime makes reads and unrelated reviews refuse with
    // projection-unavailable, and rebuild refuse with identity-conflict.
    evidence::configure(
        &ds,
        &settings_with(1, &[IDENTITY, SOURCES, CLAIMS]),
        &Control::none(),
    )
    .unwrap();
    evidence::rebuild_resolution_map(&ds, &ds, "people", None, &admin, &Control::none()).unwrap();
    assert!(map(&ds).is_empty());
    let ab_apart = distinct(&ds, "ab-apart", &["a", "b"]);
    accept(&ds, "apart", &ab_apart);
    let cd_unrelated = matched(&ds, "cd-unrelated", &["c", "d"], None);
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
    let head = ds.store().head_commit().seq;
    assert_eq!(
        code(evidence::resolve_entities(
            &ds,
            &ds,
            "people",
            &[e("a")],
            all(),
            &Control::none()
        )),
        "projection-unavailable"
    );
    assert_eq!(
        code(review(
            &ds,
            &[decision("cd", &cd_unrelated, Disposition::Accepted, None)]
        )),
        "projection-unavailable"
    );
    assert_eq!(ds.store().head_commit().seq, head);
    assert_eq!(
        code(evidence::rebuild_resolution_map(
            &ds,
            &ds,
            "people",
            None,
            &admin,
            &Control::none()
        )),
        "identity-conflict"
    );
    assert_eq!(ds.store().head_commit().seq, head);

    // Non-conflicting re-add: removing HIDDEN, rebuilding, and re-adding HIDDEN requires a
    // rebuild before reads or reviews can resume, and the rebuild restores the earlier match.
    let readd = configured();
    let ab_r = propose_in(
        &readd,
        HIDDEN,
        proposal("ab-r", IdentityRelation::PossibleMatch, &["a", "b"], None),
    );
    let cd_r = matched(&readd, "cd-r", &["c", "d"], None);
    let ef_r = matched(&readd, "ef-r", &["e", "f"], None);
    let dab_r = accept(&readd, "ab", &ab_r);
    accept(&readd, "cd", &cd_r);
    evidence::configure(
        &readd,
        &settings_with(1, &[IDENTITY, SOURCES, CLAIMS]),
        &Control::none(),
    )
    .unwrap();
    let mut rb_opts = admin.clone();
    rb_opts.idempotency_key = Some("replay-across-version".into());
    let rb_v1 = evidence::rebuild_resolution_map(
        &readd,
        &readd,
        "people",
        Some(1),
        &rb_opts,
        &Control::none(),
    )
    .unwrap();
    assert_eq!(map(&readd), pairs(&["c c", "d c"]));

    // Idempotency replay succeeds even after the policy version is bumped to 2, returning
    // the original receipt (policy_version == 1), while a different payload conflicts and a
    // new key with version 1 returns policy-changed.
    evidence::configure(
        &readd,
        &settings_with(2, &[IDENTITY, SOURCES, CLAIMS]),
        &Control::none(),
    )
    .unwrap();
    let replayed = evidence::rebuild_resolution_map(
        &readd,
        &readd,
        "people",
        Some(1),
        &rb_opts,
        &Control::none(),
    )
    .unwrap();
    assert!(replayed.replayed);
    assert!(!replayed.committed);
    assert_eq!(replayed.commit, rb_v1.commit);
    assert_eq!(replayed.revision, rb_v1.revision);
    assert_eq!(replayed.policy_version, 1);
    assert_eq!(replayed.changed, evidence::Changed::default());
    assert_eq!(
        code(evidence::rebuild_resolution_map(
            &readd,
            &readd,
            "people",
            Some(2),
            &rb_opts,
            &Control::none()
        )),
        "idempotency-conflict"
    );
    let mut new_key = admin.clone();
    new_key.idempotency_key = Some("fresh-key-stale-version".into());
    assert_eq!(
        code(evidence::rebuild_resolution_map(
            &readd,
            &readd,
            "people",
            Some(1),
            &new_key,
            &Control::none()
        )),
        "policy-changed"
    );

    // Re-add HIDDEN at version 2 -> reads and unrelated reviews refuse with
    // projection-unavailable until rebuild restores ab_r.
    evidence::configure(&readd, &settings(2), &Control::none()).unwrap();
    let readd_head = readd.store().head_commit().seq;
    assert_eq!(
        code(evidence::resolve_entities(
            &readd,
            &readd,
            "people",
            &[e("a")],
            all(),
            &Control::none()
        )),
        "projection-unavailable"
    );
    assert_eq!(
        code(evidence::review(
            None,
            &readd,
            &readd,
            "people",
            2,
            &[decision("ef", &ef_r, Disposition::Accepted, None)],
            &{
                let mut o = ReviewOptions::new(iri("urn:principal:reviewer"));
                o.if_head = Some(readd_head);
                o
            },
            &mut |_, _| all(),
            &Control::none(),
        )),
        "projection-unavailable"
    );
    assert_eq!(readd.store().head_commit().seq, readd_head);
    let restored = evidence::rebuild_resolution_map(
        &readd,
        &readd,
        "people",
        Some(2),
        &admin,
        &Control::none(),
    )
    .unwrap();
    assert!(restored.committed);
    assert_eq!(
        restored.changed.map.as_ref().unwrap().decisions_added,
        vec![dab_r.clone()]
    );
    assert_eq!(map(&readd), pairs(&["a a", "b a", "c c", "d c"]));
    let resolved =
        evidence::resolve_entities(&readd, &readd, "people", &[e("a")], all(), &Control::none())
            .unwrap();
    assert_eq!(resolved.entities[0].members, vec![e("a"), e("b")]);
    assert_eq!(resolved.entities[0].decisions, vec![dab_r]);

    // Persistent dataset: branch rebuild and restart/reopen durability.
    let dir = tempfile::tempdir().unwrap();
    let rev_main;
    {
        let pds = Dataset::open(dir.path()).unwrap();
        evidence::configure(&pds, &settings(1), &Control::none()).unwrap();
        let ab = propose_in(
            &pds,
            HIDDEN,
            proposal("ab", IdentityRelation::PossibleMatch, &["a", "b"], None),
        );
        let cd = matched(&pds, "cd", &["c", "d"], None);
        accept(&pds, "ab", &ab);
        accept(&pds, "cd", &cd);
        pds.create_branch("dev", &Default::default()).unwrap();
        let dev = pds.branch("dev").unwrap();
        evidence::configure(
            &pds,
            &settings_with(1, &[IDENTITY, SOURCES, CLAIMS]),
            &Control::none(),
        )
        .unwrap();
        // Rebuild on dev independently of main.
        let r_dev =
            evidence::rebuild_resolution_map(&pds, &dev, "people", None, &admin, &Control::none())
                .unwrap();
        assert!(r_dev.committed);
        assert_eq!(r_dev.number, 3);
        // Main is still unavailable until rebuilt too.
        assert_eq!(
            code(evidence::resolve_entities(
                &pds,
                &pds,
                "people",
                &[e("c")],
                all(),
                &Control::none()
            )),
            "projection-unavailable"
        );
        let r_main =
            evidence::rebuild_resolution_map(&pds, &pds, "people", None, &admin, &Control::none())
                .unwrap();
        rev_main = r_main.revision;
    }
    // Reopen from disk and verify map, reads and reviews survive restart.
    let reopened = Dataset::open(dir.path()).unwrap();
    let res = evidence::resolve_entities(
        &reopened,
        &reopened,
        "people",
        &[e("a"), e("c")],
        all(),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(res.revision.as_ref(), Some(&rev_main));
    assert_eq!(res.number, 3);
    assert_eq!(res.entities[0].representative, e("a"));
    assert_eq!(res.entities[1].representative, e("c"));
    assert_eq!(res.entities[1].members, vec![e("c"), e("d")]);
    let de = matched(&reopened, "de", &["d", "e"], None);
    accept(&reopened, "de", &de);
    assert_eq!(map(&reopened), pairs(&["c c", "d c", "e c"]));
}

/// Detached `maps` graphs with revision numbering gaps (including gaps jumped by
/// exponential probing such as 1, 2, [missing 3], 4 or 1, 2, 3, [missing 4], 5, 6, 7) or
/// stray/partial subjects at minted revision slots refuse with `immutable-record-conflict`
/// and write nothing.
#[test]
fn rebuilding_refuses_maps_numbering_gaps_and_stray_minted_slots() {
    let admin = ReviewOptions::new(iri("urn:principal:admin"));

    // 1. Gap at 3 among revisions 1, 2, 3, 4 (exponential probe 1, 2, 4 jumps over 3).
    let ds = configured();
    let mut revs = Vec::new();
    for i in 0..4 {
        let p = matched(
            &ds,
            &format!("m{i}"),
            &[&format!("a{i}"), &format!("b{i}")],
            None,
        );
        let r = review(&ds, &[decision("x", &p, Disposition::Accepted, None)]).unwrap();
        revs.push(r.map_revision.unwrap());
    }
    evidence::detach(&ds, MAPS).unwrap();
    ds.update(&format!(
        "DELETE WHERE {{ GRAPH <{MAPS}> {{ <{}> ?p ?o }} }}",
        revs[2].as_str()
    ))
    .unwrap();
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
    let head = ds.store().head_commit().seq;
    assert_eq!(
        code(evidence::rebuild_resolution_map(
            &ds,
            &ds,
            "people",
            None,
            &admin,
            &Control::none()
        )),
        "immutable-record-conflict"
    );
    assert_eq!(ds.store().head_commit().seq, head);

    // 2. Gap at 4 among revisions 1..=7 (exponential probe stops at 3).
    let ds2 = configured();
    let mut revs2 = Vec::new();
    for i in 0..7 {
        let p = matched(
            &ds2,
            &format!("n{i}"),
            &[&format!("c{i}"), &format!("d{i}")],
            None,
        );
        let r = review(&ds2, &[decision("x", &p, Disposition::Accepted, None)]).unwrap();
        revs2.push(r.map_revision.unwrap());
    }
    evidence::detach(&ds2, MAPS).unwrap();
    ds2.update(&format!(
        "DELETE WHERE {{ GRAPH <{MAPS}> {{ <{}> ?p ?o }} }}",
        revs2[3].as_str()
    ))
    .unwrap();
    evidence::configure(&ds2, &settings(1), &Control::none()).unwrap();
    let head2 = ds2.store().head_commit().seq;
    assert_eq!(
        code(evidence::rebuild_resolution_map(
            &ds2,
            &ds2,
            "people",
            None,
            &admin,
            &Control::none()
        )),
        "immutable-record-conflict"
    );
    assert_eq!(ds2.store().head_commit().seq, head2);

    // 3. Stray untyped triple at minted slot 2 while slot 1 is absent (would otherwise let
    //    rebuild mint rev 1 and immediately break `latest()`).
    let ds3 = configured();
    let p1 = matched(&ds3, "p1", &["e1", "f1"], None);
    let p2 = matched(&ds3, "p2", &["e2", "f2"], None);
    review(&ds3, &[decision("x", &p1, Disposition::Accepted, None)]).unwrap();
    let rev2 = review(&ds3, &[decision("x", &p2, Disposition::Accepted, None)])
        .unwrap()
        .map_revision
        .unwrap();
    evidence::detach(&ds3, MAPS).unwrap();
    ds3.update(&format!("CLEAR GRAPH <{MAPS}>")).unwrap();
    ds3.update(&format!(
        "INSERT DATA {{ GRAPH <{MAPS}> {{ <{}> <urn:bogus> \"stray\" }} }}",
        rev2.as_str()
    ))
    .unwrap();
    evidence::configure(&ds3, &settings(1), &Control::none()).unwrap();
    let head3 = ds3.store().head_commit().seq;
    assert_eq!(
        code(evidence::rebuild_resolution_map(
            &ds3,
            &ds3,
            "people",
            None,
            &admin,
            &Control::none()
        )),
        "immutable-record-conflict"
    );
    assert_eq!(ds3.store().head_commit().seq, head3);

    // 4. Deleted intermediate revision 3 among 1..=4 replaced by a junk-only subject at
    //    revision 3's minted IRI must still refuse as a numbering gap with no commit.
    let ds4 = configured();
    let mut revs4 = Vec::new();
    for i in 0..4 {
        let p = matched(
            &ds4,
            &format!("j{i}"),
            &[&format!("g{i}"), &format!("h{i}")],
            None,
        );
        let r = review(&ds4, &[decision("x", &p, Disposition::Accepted, None)]).unwrap();
        revs4.push(r.map_revision.unwrap());
    }
    evidence::detach(&ds4, MAPS).unwrap();
    ds4.update(&format!(
        "DELETE WHERE {{ GRAPH <{MAPS}> {{ <{}> ?p ?o }} }}",
        revs4[2].as_str()
    ))
    .unwrap();
    ds4.update(&format!(
        "INSERT DATA {{ GRAPH <{MAPS}> {{ <{}> <urn:junk> \"occupant\" }} }}",
        revs4[2].as_str()
    ))
    .unwrap();
    evidence::configure(&ds4, &settings(1), &Control::none()).unwrap();
    let head4 = ds4.store().head_commit().seq;
    assert_eq!(
        code(evidence::rebuild_resolution_map(
            &ds4,
            &ds4,
            "people",
            None,
            &admin,
            &Control::none()
        )),
        "immutable-record-conflict"
    );
    assert_eq!(ds4.store().head_commit().seq, head4);

    // 5. Deleted intermediate revision 3 replaced by a subject with rdf:type and
    //    ev:reviewPolicy preserved but an incorrectly typed ev:mapRevision literal
    //    (`"3"@en` instead of `xsd:integer`) must refuse without committing.
    let ds5 = configured();
    let mut revs5 = Vec::new();
    for i in 0..4 {
        let p = matched(
            &ds5,
            &format!("t{i}"),
            &[&format!("k{i}"), &format!("l{i}")],
            None,
        );
        let r = review(&ds5, &[decision("x", &p, Disposition::Accepted, None)]).unwrap();
        revs5.push(r.map_revision.unwrap());
    }
    let policy_iri = sparkles_core::evidence::review::policy_iri("people");
    evidence::detach(&ds5, MAPS).unwrap();
    ds5.update(&format!(
        "DELETE WHERE {{ GRAPH <{MAPS}> {{ <{}> ?p ?o }} }}",
        revs5[2].as_str()
    ))
    .unwrap();
    ds5.update(&format!(
        "INSERT DATA {{ GRAPH <{MAPS}> {{ <{}> a <{EV}ResolutionMap> ; <{EV}reviewPolicy> <{}> ; <{EV}mapRevision> \"3\"@en }} }}",
        revs5[2].as_str(),
        policy_iri.as_str()
    ))
    .unwrap();
    evidence::configure(&ds5, &settings(1), &Control::none()).unwrap();
    let head5 = ds5.store().head_commit().seq;
    assert_eq!(
        code(evidence::rebuild_resolution_map(
            &ds5,
            &ds5,
            "people",
            None,
            &admin,
            &Control::none()
        )),
        "immutable-record-conflict"
    );
    assert_eq!(ds5.store().head_commit().seq, head5);

    // 6. Deleted intermediate revision 3 replaced by a subject carrying an extra
    //    ev:reviewPolicy value alongside the expected policy must also refuse.
    let ds6 = configured();
    let mut revs6 = Vec::new();
    for i in 0..4 {
        let p = matched(
            &ds6,
            &format!("u{i}"),
            &[&format!("m{i}"), &format!("n{i}")],
            None,
        );
        let r = review(&ds6, &[decision("x", &p, Disposition::Accepted, None)]).unwrap();
        revs6.push(r.map_revision.unwrap());
    }
    evidence::detach(&ds6, MAPS).unwrap();
    ds6.update(&format!(
        "DELETE WHERE {{ GRAPH <{MAPS}> {{ <{}> ?p ?o }} }}",
        revs6[2].as_str()
    ))
    .unwrap();
    ds6.update(&format!(
        "INSERT DATA {{ GRAPH <{MAPS}> {{ <{}> a <{EV}ResolutionMap> ; <{EV}reviewPolicy> <{}>, <urn:policy:other> ; <{EV}mapRevision> 3 }} }}",
        revs6[2].as_str(),
        policy_iri.as_str()
    ))
    .unwrap();
    evidence::configure(&ds6, &settings(1), &Control::none()).unwrap();
    let head6 = ds6.store().head_commit().seq;
    assert_eq!(
        code(evidence::rebuild_resolution_map(
            &ds6,
            &ds6,
            "people",
            None,
            &admin,
            &Control::none()
        )),
        "immutable-record-conflict"
    );
    assert_eq!(ds6.store().head_commit().seq, head6);
}

/// Adding a new identity graph with more than 10,000 unreviewed proposals when the policy
/// already holds more than 10,000 unrelated historical decisions keeps the map available
/// for ordinary reads and reviews.
#[test]
fn added_boundary_graph_with_over_bound_unreviewed_proposals_and_unrelated_decisions_keeps_map_available()
 {
    let ds = Dataset::memory();
    evidence::configure(
        &ds,
        &settings_with(1, &[IDENTITY, SOURCES, CLAIMS]),
        &Control::none(),
    )
    .unwrap();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    accept(&ds, "ab", &ab);
    assert_eq!(map(&ds), pairs(&["a a", "b a"]));

    // Build 10,500 unrelated historical decisions in DECISIONS targeting proposals in
    // IDENTITY (21 batches of 500 rejected decisions) and 10,500 unreviewed proposals in
    // HIDDEN (21 batches of 500).
    for batch in 0..21usize {
        let mut id_inputs = Vec::with_capacity(500);
        let mut hidden_inputs = Vec::with_capacity(500);
        for j in 0..500usize {
            let idx = batch * 500 + j;
            id_inputs.push(identity_input(
                &format!("p{j}"),
                &format!("hist-{idx}"),
                vec![e(&format!("hx{idx}")), e(&format!("hy{idx}"))],
                IdentityRelation::PossibleMatch,
                None,
                "urn:matcher",
                Some(method("urn:method:names")),
            ));
            hidden_inputs.push(identity_input(
                &format!("h{j}"),
                &format!("new-{idx}"),
                vec![e(&format!("nx{idx}")), e(&format!("ny{idx}"))],
                IdentityRelation::PossibleMatch,
                None,
                "urn:matcher",
                Some(method("urn:method:names")),
            ));
        }
        let mut o_id = ProposeOptions::new(iri("urn:principal:matcher"));
        o_id.identity_graph = Some(iri(IDENTITY));
        let proposed = propose_all(
            &ds,
            &EvidenceInput {
                identities: id_inputs,
                ..Default::default()
            },
            &o_id,
        )
        .unwrap();
        let decs: Vec<DecisionInput> = proposed
            .records
            .iter()
            .filter(|r| r.kind == evidence::RecordKind::IdentityProposal)
            .map(|r| {
                decision(
                    &r.key,
                    &(r.iri.clone(), r.digest),
                    Disposition::Rejected,
                    None,
                )
            })
            .collect();
        review(&ds, &decs).unwrap();

        let mut o_hid = ProposeOptions::new(iri("urn:principal:matcher"));
        o_hid.identity_graph = Some(iri(HIDDEN));
        propose_all(
            &ds,
            &EvidenceInput {
                identities: hidden_inputs,
                ..Default::default()
            },
            &o_hid,
        )
        .unwrap();
    }

    // Add HIDDEN to the boundary. Neither the >10,000 unrelated historical decisions nor
    // the >10,000 unreviewed proposals in HIDDEN may make the map unavailable.
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
    let res =
        evidence::resolve_entities(&ds, &ds, "people", &[e("a")], all(), &Control::none()).unwrap();
    assert_eq!(res.entities[0].representative, e("a"));
    assert_eq!(res.entities[0].members, vec![e("a"), e("b")]);

    let cd = matched(&ds, "cd", &["c", "d"], None);
    accept(&ds, "cd", &cd);
    assert_eq!(map(&ds), pairs(&["a a", "b a", "c c", "d c"]));
}

/// Two-state non-disclosure regression for a triple-masked acceptance on a re-added
/// boundary graph: a caller whose view masks proposals in the added graph or decisions in
/// the policy's decisions graph receives the exact same `projection-unavailable` refusal
/// on unrelated reads and reviews whether or not the added graph holds a hidden current
/// acceptance, and cannot publish a stale map revision, while an unrestricted caller
/// keeps availability when no acceptance exists and still refuses a stale map.
#[test]
fn triple_masked_caller_cannot_infer_hidden_acceptance_on_added_boundary_graph() {
    let admin = ReviewOptions::new(iri("urn:principal:admin"));

    // State 1: HIDDEN removed, rebuilt, then re-added with an unreviewed proposal only.
    let s1 = configured();
    let _unreviewed = propose_in(
        &s1,
        HIDDEN,
        proposal("ab-1", IdentityRelation::PossibleMatch, &["a", "b"], None),
    );
    let cd1 = matched(&s1, "cd", &["c", "d"], None);
    let ef1 = matched(&s1, "ef", &["e", "f"], None);
    accept(&s1, "cd", &cd1);
    evidence::configure(
        &s1,
        &settings_with(1, &[IDENTITY, SOURCES, CLAIMS]),
        &Control::none(),
    )
    .unwrap();
    evidence::rebuild_resolution_map(&s1, &s1, "people", None, &admin, &Control::none()).unwrap();
    evidence::configure(&s1, &settings(1), &Control::none()).unwrap();

    // State 2: Identical visible state, except HIDDEN holds a live accepted proposal.
    let s2 = configured();
    let ab2 = propose_in(
        &s2,
        HIDDEN,
        proposal("ab-2", IdentityRelation::PossibleMatch, &["a", "b"], None),
    );
    let cd2 = matched(&s2, "cd", &["c", "d"], None);
    let ef2 = matched(&s2, "ef", &["e", "f"], None);
    accept(&s2, "ab", &ab2);
    accept(&s2, "cd", &cd2);
    evidence::configure(
        &s2,
        &settings_with(1, &[IDENTITY, SOURCES, CLAIMS]),
        &Control::none(),
    )
    .unwrap();
    evidence::rebuild_resolution_map(&s2, &s2, "people", None, &admin, &Control::none()).unwrap();
    evidence::configure(&s2, &settings(1), &Control::none()).unwrap();

    // Unrestricted caller: State 1 stays available, State 2 refuses as stale.
    let ok1 =
        evidence::resolve_entities(&s1, &s1, "people", &[e("c")], all(), &Control::none()).unwrap();
    assert_eq!(ok1.entities[0].representative, e("c"));
    assert_eq!(
        code(evidence::resolve_entities(
            &s2,
            &s2,
            "people",
            &[e("c")],
            all(),
            &Control::none()
        )),
        "projection-unavailable"
    );

    let err_pair = |r: sparkles::Result<evidence::EntityResolution>| {
        let e = r.unwrap_err();
        (e.code().to_string(), e.to_string())
    };
    let review_err_pair = |ds: &Dataset, target: &Target, access: Option<Arc<GraphAccess>>| {
        let head = ds.store().head_commit().seq;
        let mut opts = ReviewOptions::new(iri("urn:principal:reviewer"));
        opts.if_head = Some(head);
        let r = evidence::review(
            None,
            ds,
            ds,
            "people",
            1,
            &[decision("ef", target, Disposition::Accepted, None)],
            &opts,
            &mut |_, _| access.clone(),
            &Control::none(),
        );
        let e = r.unwrap_err();
        assert_eq!(ds.store().head_commit().seq, head);
        (e.code().to_string(), e.to_string())
    };

    // Both a proposal mask on HIDDEN and a decision mask on DECISIONS — including a tight
    // `max_hidden = 1` ceiling that State 1 stays within and State 2's hidden decision
    // rows would otherwise cross during mask preparation — must produce byte-identical
    // `projection-unavailable` refusals across State 1 and State 2 with a matching-map
    // message that does not claim a detachment or claim supports failure.
    for mask in [
        masking(&format!("{EV}entity"), HIDDEN),
        masking(&format!("{EV}disposition"), DECISIONS),
        masking_with_limit(&format!("{EV}disposition"), DECISIONS, Some(1)),
    ] {
        let r1 = err_pair(evidence::resolve_entities(
            &s1,
            &s1,
            "people",
            &[e("c")],
            mask.clone(),
            &Control::none(),
        ));
        let r2 = err_pair(evidence::resolve_entities(
            &s2,
            &s2,
            "people",
            &[e("c")],
            mask.clone(),
            &Control::none(),
        ));
        assert_eq!(r1.0, "projection-unavailable");
        assert!(
            r1.1.contains("resolution map")
                && !r1.1.contains("supports")
                && !r1.1.contains("detached and protected again"),
            "unexpected refusal message: {}",
            r1.1
        );
        assert_eq!(r1, r2);

        let w1 = review_err_pair(&s1, &ef1, mask.clone());
        let w2 = review_err_pair(&s2, &ef2, mask);
        assert_eq!(w1.0, "projection-unavailable");
        assert_eq!(w1, w2);
        assert_eq!(w1, r1);
    }

    // After an admin rebuild records HIDDEN on the latest revision, masked reads resume
    // under normal limits, while the tight `max_hidden = 1` limit on State 2 actually
    // crosses the hidden-quad budget (proving the pre-rebuild refusal ran before mask
    // preparation).
    evidence::rebuild_resolution_map(&s2, &s2, "people", None, &admin, &Control::none()).unwrap();
    let resumed = evidence::resolve_entities(
        &s2,
        &s2,
        "people",
        &[e("c")],
        masking(&format!("{EV}entity"), HIDDEN),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(resumed.entities[0].representative, e("c"));
    assert_eq!(resumed.entities[0].members, vec![e("c"), e("d")]);
    let post_rebuild_limited = evidence::resolve_entities(
        &s2,
        &s2,
        "people",
        &[e("c")],
        masking_with_limit(&format!("{EV}disposition"), DECISIONS, Some(1)),
        &Control::none(),
    )
    .unwrap_err();
    assert!(
        matches!(
            post_rebuild_limited,
            sparkles::Error::BudgetExceeded(ref b)
                if b.kind == sparkles_core::error::BudgetKind::HiddenQuads
        ),
        "expected HiddenQuads after rebuild under max_hidden=1, got {post_rebuild_limited:?}"
    );
}

/// Adding a populated graph holding thousands of unrelated quads plus one current-epoch
/// unreviewed proposal keeps reads and reviews available, and still refuses once an
/// accepted decision exists for that proposal.
#[test]
fn added_boundary_graph_with_many_unrelated_quads_and_few_proposals() {
    let ds = Dataset::memory();
    let admin = ReviewOptions::new(iri("urn:principal:admin"));
    evidence::configure(
        &ds,
        &settings_with(1, &[IDENTITY, SOURCES, CLAIMS]),
        &Control::none(),
    )
    .unwrap();
    let ab = matched(&ds, "ab", &["a", "b"], None);
    accept(&ds, "ab", &ab);

    // Populate HIDDEN with 5,000 unrelated quads while it is detached, then re-protect
    // it with one current-epoch unreviewed proposal and add it to the boundary.
    evidence::detach(&ds, HIDDEN).unwrap();
    let mut inserts = String::from("INSERT DATA { GRAPH <");
    inserts.push_str(HIDDEN);
    inserts.push_str("> { ");
    for i in 0..5_000usize {
        inserts.push_str(&format!("<urn:bg:s{i}> <urn:bg:p> <urn:bg:o{i}> . "));
    }
    inserts.push_str("} }");
    ds.update(&inserts).unwrap();
    evidence::configure(
        &ds,
        &settings_with(1, &[IDENTITY, SOURCES, CLAIMS]),
        &Control::none(),
    )
    .unwrap();
    let xy = propose_in(
        &ds,
        HIDDEN,
        proposal("xy", IdentityRelation::PossibleMatch, &["x", "y"], None),
    );
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();

    // Reads and reviews stay available because the added graph has no accepted proposal.
    let res =
        evidence::resolve_entities(&ds, &ds, "people", &[e("a")], all(), &Control::none()).unwrap();
    assert_eq!(res.entities[0].representative, e("a"));
    let cd = matched(&ds, "cd", &["c", "d"], None);
    accept(&ds, "cd", &cd);
    assert_eq!(map(&ds), pairs(&["a a", "b a", "c c", "d c"]));

    // Accept the proposal on HIDDEN, remove HIDDEN and rebuild, then add HIDDEN back
    // (still carrying its 5,000 unrelated quads plus the accepted proposal). Both reads
    // and reviews must now refuse, and the refused review must leave the head intact.
    accept(&ds, "xy", &xy);
    assert_eq!(map(&ds), pairs(&["a a", "b a", "c c", "d c", "x x", "y x"]));
    evidence::configure(
        &ds,
        &settings_with(1, &[IDENTITY, SOURCES, CLAIMS]),
        &Control::none(),
    )
    .unwrap();
    evidence::rebuild_resolution_map(&ds, &ds, "people", None, &admin, &Control::none()).unwrap();
    let ef = matched(&ds, "ef", &["e", "f"], None);
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();

    assert_eq!(
        code(evidence::resolve_entities(
            &ds,
            &ds,
            "people",
            &[e("x")],
            all(),
            &Control::none()
        )),
        "projection-unavailable"
    );
    let head = ds.store().head_commit().seq;
    let mut review_opts = ReviewOptions::new(iri("urn:principal:reviewer"));
    review_opts.if_head = Some(head);
    assert_eq!(
        code(evidence::review(
            None,
            &ds,
            &ds,
            "people",
            1,
            &[decision("ef", &ef, Disposition::Accepted, None)],
            &review_opts,
            &mut |_, _| all(),
            &Control::none(),
        )),
        "projection-unavailable"
    );
    assert_eq!(ds.store().head_commit().seq, head);

    // Rebuilding restores reads and includes the accepted proposal from HIDDEN.
    evidence::rebuild_resolution_map(&ds, &ds, "people", None, &admin, &Control::none()).unwrap();
    assert_eq!(map(&ds), pairs(&["a a", "b a", "c c", "d c", "x x", "y x"]));
    let restored =
        evidence::resolve_entities(&ds, &ds, "people", &[e("y")], all(), &Control::none()).unwrap();
    assert_eq!(restored.entities[0].representative, e("x"));
}

#[cfg(feature = "shacl")]
#[test]
fn representation_uses_protected_reviews_and_the_pinned_domain_graph() {
    use sparkles::evidence::{
        BranchPin, PolicyTarget, ReadContractRequest, StatePin, representation,
    };
    let (_dir, ds) = crate::common::evidence::persistent_with_history(Some(&settings(1)));
    ds.update("PREFIX sr: <urn:x-sparkles:representation:>
        INSERT DATA { GRAPH <urn:anchors> {
          <urn:person:a> a sr:Entity ; sr:profileVersion 1 ; sr:entityKind sr:Person ; sr:domainScope <urn:one> .
          <urn:person:b> a sr:Entity ; sr:profileVersion 1 ; sr:entityKind sr:Person ; sr:domainScope <urn:one> .
          <urn:person:c> a sr:Entity ; sr:profileVersion 1 ; sr:entityKind sr:Account ; sr:domainScope <urn:one> .
          <urn:person:d> a sr:Entity ; sr:profileVersion 1 ; sr:entityKind sr:Person ; sr:domainScope <urn:two> .
        } }").unwrap();
    let ab = matched(&ds, "ab", &["a", "b"], Some("b"));
    let bc = matched(&ds, "bc", &["b", "c"], None);
    let ad = matched(&ds, "ad", &["a", "d"], None);
    accept(&ds, "ad", &ad);
    let dab = accept(&ds, "ab", &ab);
    let mut req = ReadContractRequest::default();
    req.policies.matching_policy = Some(PolicyTarget::versioned("people", 1));
    let domain = representation::Selection {
        graph: "urn:anchors".into(),
        scope: "urn:one".into(),
        ontology: "urn:ontology:1".into(),
        mapping: "urn:mapping:1".into(),
        normalization: "urn:time:1".into(),
        claims: Default::default(),
        any_of: Default::default(),
    };
    let read = |r: &ReadContractRequest| representation::resolve(&ds, &ds, r, &domain);
    let first = read(&req).unwrap();
    let mut old = req.clone();
    old.pin = StatePin::at_commit(BranchPin::main(), first.metadata.coordinates.commit);
    assert_eq!(first.payload.components.len(), 2);
    assert_eq!(
        first.payload.components[0].representative.as_deref(),
        Some("urn:person:a")
    );
    let cause = first
        .payload
        .constraints
        .iter()
        .find(|c| c.proposal == ab.0.as_str())
        .unwrap();
    assert_eq!(cause.decisions[0].iri, dab.as_str());
    assert!(
        first
            .payload
            .constraints
            .iter()
            .any(|c| c.excluded && c.proposal == ad.0.as_str())
    );
    let dbc = accept(&ds, "bc", &bc);
    let conflict = read(&req).unwrap().payload;
    assert_eq!(conflict.components.len(), 1);
    assert!(conflict.components[0].representative.is_none());
    assert!(conflict.components[0].conflicts.contains("kind-conflict"));
    assert_eq!(conflict.components[0].constraints.len(), 2);
    assert_eq!(
        conflict.components[0].connecting_decisions,
        [dab.as_str().to_owned(), dbc.as_str().to_owned()].into()
    );
    assert_eq!(conflict.configuration, first.payload.configuration);
    review(
        &ds,
        &[decision("undo", &bc, Disposition::Rejected, Some(&dbc))],
    )
    .unwrap();
    assert_eq!(read(&req).unwrap().payload.components.len(), 2);
    assert_eq!(read(&old).unwrap().payload, first.payload);
    old.bitemporal.max_first_available_ms = Some(cause.decisions[0].available_ms - 1);
    assert!(read(&old).is_err());
    ds.update("INSERT DATA { GRAPH <urn:anchors> { <urn:person:a> <urn:forged> 1 } }")
        .unwrap();
    assert!(read(&req).is_err());
}

#[cfg(feature = "shacl")]
#[test]
fn maintained_entity_assessment_requires_live_temporal_support() {
    exercise_maintained_entity(None);
}

#[cfg(feature = "shacl")]
#[test]
fn maintained_entity_refresh_refuses_registry_only_policy_changes() {
    for policy in ["people", "main", "normalization"] {
        exercise_maintained_entity(Some(policy));
    }
}

#[cfg(feature = "shacl")]
fn exercise_maintained_entity(policy_change: Option<&str>) {
    use crate::common::evidence::{
        affected, claim_batch, jan_validity, persistent_with_history, record_of, standard_settings,
        withdraw_one,
    };
    use sparkles::evidence::{
        BitemporalSelection, Polarity, PolicyTarget, TemporalVerdict, ValidTimeSelection,
        representation,
    };
    use sparkles::jobs::{
        Caller, Definition,
        analysis::{Conclusion, Executor, Freshness, Plan},
    };
    let (_dir, ds) = persistent_with_history(Some(&standard_settings(1)));
    let owner = Caller::admin(iri("urn:analyst"));
    let mut jobs_settings = sparkles::jobs::Settings {
        enabled: true,
        ..Default::default()
    };
    jobs_settings.definitions.insert(
        "match".into(),
        Definition::analysis("urn:analyst".into(), vec!["urn:anchors".into()]),
    );
    let jobs = ds.jobs();
    jobs.configure(&jobs_settings).unwrap();
    ds.update("PREFIX sr: <urn:x-sparkles:representation:>
        INSERT DATA { GRAPH <urn:anchors> {
          <urn:person:a> a sr:Entity ; sr:profileVersion 1 ; sr:entityKind sr:Person ; sr:domainScope <urn:one> .
        } }").unwrap();
    let input = claim_batch(
        "source",
        "claim",
        affected(),
        Polarity::Positive,
        "urn:author",
        "content",
        Some(jan_validity()),
    );
    let mut options = ProposeOptions::new(iri("urn:importer"));
    options.proposal_graph = Some(iri(CLAIMS));
    let proposed = propose_all(&ds, &input, &options).unwrap();
    let target = record_of(&proposed, "claim");
    let decided = review_at_head(
        &ds,
        "main",
        1,
        &[decision("d", &target, Disposition::Accepted, None)],
        &reviewer(),
        all(),
    )
    .unwrap();
    let other = claim_batch(
        "other",
        "second",
        affected(),
        Polarity::Positive,
        "urn:second",
        "independent",
        Some(jan_validity()),
    );
    let second = record_of(&propose_all(&ds, &other, &options).unwrap(), "claim");
    review_at_head(
        &ds,
        "main",
        1,
        &[decision("other", &second, Disposition::Accepted, None)],
        &reviewer(),
        all(),
    )
    .unwrap();
    let plan = Plan {
        executor: Executor::Entities {
            selection: Box::new(representation::Selection {
                graph: "urn:anchors".into(),
                scope: "urn:one".into(),
                ontology: "urn:ontology:1".into(),
                mapping: "urn:map:1".into(),
                normalization: "urn:norm:1".into(),
                claims: [target.0.as_str().to_string()].into(),
                any_of: Default::default(),
            }),
            matching: PolicyTarget::versioned("people", 1),
            review: Some(PolicyTarget::versioned("main", 1)),
            temporal: BitemporalSelection {
                valid_time: ValidTimeSelection::At {
                    instant_ms: evidence::parse_rfc3339_ms("2026-01-12T10:00:00Z").unwrap(),
                },
                ..Default::default()
            },
        },
        automatic: true,
        valid_for_ms: None,
        destination: None,
    };
    let submitted = jobs
        .submit_analysis("match", &plan, "initial", &owner)
        .unwrap();
    let c = jobs.claim(&[], &owner).unwrap().unwrap();
    let candidate = jobs.compute_analysis(&c, &owner, &Control::none()).unwrap();
    jobs.publish_analysis(&c, uuid::Uuid::new_v4(), &candidate, &owner)
        .unwrap();
    let initial = jobs.analysis("match", &owner).unwrap().unwrap();
    assert_eq!(initial.freshness, Freshness::Current);
    let Conclusion::Entities { resolution } = initial.assessment.unwrap().conclusion else {
        panic!()
    };
    assert_eq!(
        resolution.supports[0].decision,
        decided.decisions[0].iri.as_str()
    );
    assert_eq!(
        resolution.supports[0].source_revision,
        record_of(&proposed, "rev").0.as_str()
    );
    assert_eq!(
        resolution.supports[0].verdict,
        Some(TemporalVerdict::Definite)
    );
    if policy_change == Some("normalization") {
        let mut corrected = plan.clone();
        let Executor::Entities { selection, .. } = &mut corrected.executor else {
            unreachable!()
        };
        selection.normalization = "urn:norm:2".into();
        let before = ds.head_commit().seq;
        let replacement = jobs
            .submit_analysis("match", &corrected, "correction", &owner)
            .unwrap();
        assert_eq!(
            jobs.analysis("match", &owner).unwrap().unwrap().freshness,
            Freshness::Stale
        );
        let next = jobs.claim(&[], &owner).unwrap().unwrap();
        assert_eq!(next.run, replacement.run);
        let candidate = jobs
            .compute_analysis(&next, &owner, &Control::none())
            .unwrap();
        jobs.publish_analysis(&next, uuid::Uuid::new_v4(), &candidate, &owner)
            .unwrap();
        let prior = jobs.analysis_status(c.run, &owner).unwrap().unwrap();
        assert_eq!(prior.manifest, initial.manifest);
        assert_eq!(prior.freshness, Freshness::Superseded);
        let installed = jobs.analysis("match", &owner).unwrap().unwrap();
        assert_eq!(installed.manifest.plan, corrected);
        assert_eq!(installed.freshness, Freshness::Current);
        assert_eq!(ds.head_commit().seq, before);
        return;
    }
    if let Some(policy) = policy_change {
        let head = ds.store().head_commit().seq;
        let mut changed = standard_settings(1);
        if policy == "people" {
            changed.matching_policies.get_mut(policy).unwrap().version = 2;
        } else {
            changed.policies.get_mut(policy).unwrap().version = 2;
        }
        evidence::configure(&ds, &changed, &Control::none()).unwrap();
        assert_eq!(ds.store().head_commit().seq, head);
        let refresh = jobs.reconcile_analysis("match", &owner).unwrap().unwrap();
        let replacement = jobs.claim(&[], &owner).unwrap().unwrap();
        assert_eq!(refresh.run, replacement.run);
        assert!(
            jobs.compute_analysis(&replacement, &owner, &Control::none())
                .is_err()
        );
        let installed = jobs.analysis("match", &owner).unwrap().unwrap();
        assert_eq!(installed.manifest.run, submitted.run);
        assert_eq!(installed.freshness, Freshness::Stale);
        return;
    }
    let february = claim_batch(
        "february",
        "third",
        affected(),
        Polarity::Positive,
        "urn:third",
        "third",
        Some(crate::common::evidence::validity_range(
            "2026-02-01T00:00:00Z",
            "2026-03-01T00:00:00Z",
        )),
    );
    let third = record_of(&propose_all(&ds, &february, &options).unwrap(), "claim");
    review_at_head(
        &ds,
        "main",
        1,
        &[decision("feb", &third, Disposition::Accepted, None)],
        &reviewer(),
        all(),
    )
    .unwrap();
    withdraw_one(&ds, &target, &reviewer()).unwrap();
    // A mandatory occurrence cannot disappear, but the same explicit
    // alternatives still have one live, authenticated source.
    let Executor::Entities {
        selection,
        temporal,
        matching,
        review,
    } = &plan.executor
    else {
        unreachable!()
    };
    let mut alternative = selection.clone();
    alternative.any_of = std::mem::take(&mut alternative.claims);
    alternative.any_of.insert(second.0.as_str().to_owned());
    alternative.any_of.insert(third.0.as_str().to_owned());
    let mut request = evidence::ReadContractRequest {
        bitemporal: *temporal,
        ..Default::default()
    };
    request.policies.matching_policy = Some(matching.clone());
    request.policies.review_policy = review.clone();
    let surviving = representation::resolve(&ds, &ds, &request, &alternative)
        .unwrap()
        .payload;
    assert_eq!(surviving.supports.len(), 1);
    assert_eq!(surviving.supports[0].claim, second.0.as_str());
    assert_ne!(surviving.input_digest, resolution.input_digest);
    let mut hidden = request.clone();
    hidden.grants.access =
        masking("http://www.w3.org/1999/02/22-rdf-syntax-ns#type", CLAIMS).unwrap();
    assert!(representation::resolve(&ds, &ds, &hidden, &alternative).is_err());
    let mut uncovered = alternative.clone();
    uncovered.any_of.remove(second.0.as_str());
    assert!(representation::resolve(&ds, &ds, &request, &uncovered).is_err());
    let mut missing = alternative.clone();
    missing.any_of.insert("urn:missing".into());
    assert!(representation::resolve(&ds, &ds, &request, &missing).is_err());
    alternative.any_of.remove(third.0.as_str());
    alternative.claims.insert(third.0.as_str().to_owned());
    assert!(representation::resolve(&ds, &ds, &request, &alternative).is_err());
    assert_eq!(
        jobs.analysis("match", &owner).unwrap().unwrap().freshness,
        Freshness::Stale
    );
    assert!(jobs.reconcile_analysis("match", &owner).unwrap().is_some());
    assert!(jobs.reconcile_analysis("match", &owner).unwrap().is_none());
    let replacement = jobs.claim(&[], &owner).unwrap().unwrap();
    assert!(
        jobs.compute_analysis(&replacement, &owner, &Control::none())
            .is_err()
    );
    assert_eq!(
        jobs.analysis("match", &owner)
            .unwrap()
            .unwrap()
            .manifest
            .run,
        submitted.run
    );
}
