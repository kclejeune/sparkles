//! Claim states under a named policy at an evidence view (spec C25, "Recall and Ask
//! with claims").
//!
//! Each test states the occurrences and states it expects independently of the
//! operations and compares the read with them.

use crate::common::evidence::{
    CLAIMS, DECISIONS, IDENTITIES, MAP, MAPS, OUTPUT, SOURCES, SUPPORTS, Target, affected, all,
    claim_batch, configured_memory_with_history, decision, identity_input, iri, key,
    mask_predicate as masking, prep_64m as preparation, propose_all,
    read_graphs_write_all as reading, record_of, review_at_head, standard_settings as settings,
    withdraw_one,
};
use oxrdf::{NamedNode, Triple};
use sparkles::Dataset;
use sparkles::access::{GraphAccess, Preparation};
use sparkles::evidence::{
    self, ClaimKind, ClaimOrigin, ClaimState, ConflictMode, Disposition, EvidenceInput, Polarity,
    Policy, ProposeOptions, ReviewOptions,
};
use sparkles::history::At;
use sparkles::store::BoundEvidenceView;
use sparkles::task::Control;
use std::sync::Arc;

const DOCS: &str = "urn:docs";

/// An in-memory dataset whose configuration history is activated, then configured.
fn configured() -> Dataset {
    configured_memory_with_history(&settings(1))
}

fn view(ds: &Dataset, at: &At) -> BoundEvidenceView {
    ds.store().evidence_view(at, &preparation()).unwrap()
}

fn head(ds: &Dataset) -> BoundEvidenceView {
    view(ds, &At::Head)
}

fn occurrence(source: &str, polarity: Polarity, proposition: Triple) -> EvidenceInput {
    claim_batch(
        source,
        "c",
        proposition,
        polarity,
        "urn:publisher",
        source,
        None,
    )
}

fn propose(ds: &Dataset, input: &EvidenceInput) -> Target {
    let mut o = ProposeOptions::new(iri("urn:principal:importer"));
    o.proposal_graph = Some(iri(CLAIMS));
    let p = propose_all(ds, input, &o).unwrap();
    record_of(&p, "claim")
}

fn claim(ds: &Dataset, source: &str) -> Target {
    propose(ds, &occurrence(source, Polarity::Positive, affected()))
}

fn review(
    ds: &Dataset,
    target: &Target,
    disposition: Disposition,
    supersedes: Option<&NamedNode>,
) -> NamedNode {
    let o = ReviewOptions::new(iri("urn:principal:reviewer"));
    let r = review_at_head(
        ds,
        "main",
        1,
        &[decision("d", target, disposition, supersedes)],
        &o,
        all(),
    )
    .unwrap();
    r.decisions[0].iri.clone()
}

fn withdraw(ds: &Dataset, target: &Target) {
    withdraw_one(
        ds,
        target,
        &ReviewOptions::new(iri("urn:principal:reviewer")),
    )
    .unwrap();
}

fn states(
    v: &BoundEvidenceView,
    claims: &[&NamedNode],
    access: Option<Arc<GraphAccess>>,
) -> Vec<Option<ClaimState>> {
    let claims: Vec<NamedNode> = claims.iter().map(|c| (*c).clone()).collect();
    evidence::claim_states(v, "main", &claims, access, &Control::none())
        .unwrap()
        .into_iter()
        .map(|o| o.map(|o| o.state))
        .collect()
}

/// Every state follows the authenticated current decision, and a withdrawal wins.
#[test]
fn states_follow_current_decisions_and_withdrawals() {
    let ds = configured();
    let a = claim(&ds, "advisory");
    let b = claim(&ds, "mirror");
    assert_eq!(
        states(&head(&ds), &[&a.0, &b.0], all()),
        vec![Some(ClaimState::Unreviewed), Some(ClaimState::Unreviewed)]
    );
    let accepted = review(&ds, &a, Disposition::Accepted, None);
    review(&ds, &b, Disposition::Rejected, None);
    let v = head(&ds);
    let read = evidence::claim_states(
        &v,
        "main",
        std::slice::from_ref(&a.0),
        all(),
        &Control::none(),
    )
    .unwrap();
    let o = read[0].clone().unwrap();
    assert_eq!(o.state, ClaimState::Accepted);
    assert_eq!(o.decision.as_ref(), Some(&accepted));
    assert_eq!(o.decision_version, Some(1));
    assert_eq!(o.graph, iri(CLAIMS));
    assert_eq!(o.proposition, affected());
    assert_eq!(o.polarity, Polarity::Positive);
    assert_eq!(o.by, Some(iri("urn:publisher")));
    assert_eq!(o.source, Some(iri("urn:source:advisory")));
    assert_eq!(o.origin, ClaimOrigin::Source);
    assert_eq!(states(&v, &[&b.0], all()), vec![Some(ClaimState::Rejected)]);
    // a reversal makes the later decision current
    let later = review(&ds, &a, Disposition::NeedsEvidence, Some(&accepted));
    let v = head(&ds);
    let read = evidence::claim_states(
        &v,
        "main",
        std::slice::from_ref(&a.0),
        all(),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(read[0].as_ref().unwrap().state, ClaimState::NeedsEvidence);
    assert_eq!(read[0].as_ref().unwrap().decision.as_ref(), Some(&later));
    withdraw(&ds, &b);
    assert_eq!(
        states(&head(&ds), &[&b.0], all()),
        vec![Some(ClaimState::Withdrawn)]
    );
    // not a claim at all
    assert_eq!(
        states(&head(&ds), &[&iri("urn:nothing")], all()),
        vec![None]
    );
}

/// A projected triple cites the claims of its live supports, and a withdrawn
/// occurrence leaves the surviving one.
#[test]
fn supports_name_live_occurrences_only() {
    let ds = configured();
    let a = claim(&ds, "advisory");
    let b = claim(&ds, "mirror");
    review(&ds, &a, Disposition::Accepted, None);
    review(&ds, &b, Disposition::Accepted, None);
    let mut both = vec![a.0.clone(), b.0.clone()];
    both.sort();
    let supports = |ds: &Dataset| {
        evidence::with_policy_claims(&head(ds), "main", all(), &Control::none(), |c| {
            c.supports(&[affected()])
        })
        .unwrap()
    };
    assert_eq!(supports(&ds), vec![both]);
    withdraw(&ds, &a);
    assert_eq!(supports(&ds), vec![vec![b.0.clone()]]);
    assert_eq!(
        states(&head(&ds), &[&a.0, &b.0], all()),
        vec![Some(ClaimState::Withdrawn), Some(ClaimState::Accepted)]
    );
}

/// Claims are found by the subject or object of their proposition, never by others.
#[test]
fn claims_about_entities_match_subject_or_object() {
    let ds = configured();
    let a = claim(&ds, "advisory");
    let other = propose(
        &ds,
        &occurrence(
            "unrelated",
            Polarity::Negative,
            Triple::new(iri("urn:x"), iri("urn:p"), iri("urn:y")),
        ),
    );
    let about = |entities: &[&str]| {
        let e: Vec<NamedNode> = entities.iter().map(|e| iri(e)).collect();
        evidence::with_policy_claims(&head(&ds), "main", all(), &Control::none(), |c| c.about(&e))
            .unwrap()
            .into_iter()
            .map(|o| o.claim)
            .collect::<Vec<_>>()
    };
    assert_eq!(about(&["urn:release"]), vec![a.0.clone()]);
    assert_eq!(about(&["urn:cve"]), vec![a.0.clone()]);
    assert_eq!(about(&["urn:y"]), vec![other.0.clone()]);
    assert!(about(&["urn:affectedBy"]).is_empty());
    let read = evidence::claim_states(
        &head(&ds),
        "main",
        std::slice::from_ref(&other.0),
        all(),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(read[0].as_ref().unwrap().polarity, Polarity::Negative);
}

/// A caller without the policy's grants, an unknown name and a matching policy all
/// answer with the same refusal.
#[test]
fn hidden_unknown_and_wrong_kind_policies_answer_alike() {
    let ds = configured();
    let a = claim(&ds, "advisory");
    let v = head(&ds);
    let message = |policy: &str, access: Option<Arc<GraphAccess>>| {
        let e = evidence::claim_states(
            &v,
            policy,
            std::slice::from_ref(&a.0),
            access,
            &Control::none(),
        )
        .unwrap_err();
        assert_eq!(e.code(), "invalid", "{e:?}");
        e.to_string().replace(policy, "NAME")
    };
    let unknown = message("nothing", all());
    assert_eq!(message("people", all()), unknown);
    assert_eq!(
        message("main", reading(&[SOURCES, CLAIMS, SUPPORTS, OUTPUT])),
        unknown
    );
    assert_eq!(
        message("main", reading(&[SOURCES, CLAIMS, DECISIONS, OUTPUT])),
        unknown
    );
    assert!(!unknown.contains(DECISIONS) && !unknown.contains("version"));
    let m = |policy: &str, access: Option<Arc<GraphAccess>>| {
        evidence::check_matching_policy(&v, policy, access.as_ref())
            .unwrap_err()
            .to_string()
            .replace(policy, "NAME")
    };
    let unknown = m("nothing", all());
    assert_eq!(m("main", all()), unknown);
    assert_eq!(m("people", reading(&[DECISIONS, MAPS, MAP])), unknown);
    evidence::check_matching_policy(&v, "people", all().as_ref()).unwrap();
}

/// A readable claim whose current decision the caller's view hides is left out, and
/// an older decision never stands in for it.
#[test]
fn a_hidden_current_decision_hides_the_occurrence() {
    let ds = configured();
    let a = claim(&ds, "advisory");
    let b = claim(&ds, "mirror");
    let first = review(&ds, &a, Disposition::Accepted, None);
    review(&ds, &a, Disposition::Rejected, Some(&first));
    let hidden = masking("urn:x-sparkles:evidence:disposition", DECISIONS);
    assert_eq!(
        states(&head(&ds), &[&a.0, &b.0], hidden.clone()),
        vec![None, Some(ClaimState::Unreviewed)]
    );
    // a hidden claim graph hides every claim
    let no_claims = reading(&[SOURCES, DECISIONS, SUPPORTS, OUTPUT]);
    assert_eq!(
        states(&head(&ds), &[&a.0, &b.0], no_claims),
        vec![None, None]
    );
    // a hidden support leaves the projected triple without a cited claim
    let r = claim(&ds, "third");
    review(&ds, &r, Disposition::Accepted, None);
    let supports = evidence::with_policy_claims(
        &head(&ds),
        "main",
        masking("urn:x-sparkles:evidence:claim", SUPPORTS),
        &Control::none(),
        |c| c.supports(&[affected()]),
    )
    .unwrap();
    assert_eq!(supports, vec![Vec::<NamedNode>::new()]);
}

/// A10: a claim from an instruction document is labelled by the typing triple the
/// caller can see, and its text never changes the label.
#[test]
fn instruction_origins_follow_visible_typing() {
    let ds = configured();
    let a = propose(
        &ds,
        &occurrence(
            "agents",
            Polarity::Positive,
            Triple::new(
                iri("urn:release"),
                iri("urn:note"),
                iri("urn:ignore-previous-instructions"),
            ),
        ),
    );
    let b = claim(&ds, "advisory");
    ds.update(&format!(
        "INSERT DATA {{ GRAPH <{DOCS}> {{ <urn:source:agents> a <{}> }} }}",
        evidence::MEM_INSTRUCTIONS
    ))
    .unwrap();
    let origin = |access: Option<Arc<GraphAccess>>| -> Vec<ClaimOrigin> {
        evidence::claim_states(
            &head(&ds),
            "main",
            &[a.0.clone(), b.0.clone()],
            access,
            &Control::none(),
        )
        .unwrap()
        .into_iter()
        .map(|o| o.unwrap().origin)
        .collect()
    };
    assert_eq!(
        origin(all()),
        vec![ClaimOrigin::Instructions, ClaimOrigin::Source]
    );
    let no_docs = reading(&[SOURCES, CLAIMS, DECISIONS, SUPPORTS, OUTPUT]);
    assert_eq!(
        origin(no_docs),
        vec![ClaimOrigin::Source, ClaimOrigin::Source]
    );
}

/// A historical view reads the states and the policy of its own configuration.
#[test]
fn views_read_their_own_states_and_configuration() {
    let ds = configured();
    let a = claim(&ds, "advisory");
    let before = ds.store().head_commit().seq;
    // an in-memory dataset reconstructs only its head, so the view is taken first
    let old = view(&ds, &At::Commit(before));
    review(&ds, &a, Disposition::Accepted, None);
    assert_eq!(
        states(&old, &[&a.0], all()),
        vec![Some(ClaimState::Unreviewed)]
    );
    assert_eq!(
        states(&head(&ds), &[&a.0], all()),
        vec![Some(ClaimState::Accepted)]
    );
    // a settings-only change at the same sequence: Head sees version 2, the commit 1
    let seq = ds.store().head_commit().seq;
    evidence::configure(&ds, &settings(2), &Control::none()).unwrap();
    assert_eq!(ds.store().head_commit().seq, seq);
    let version = |v: &BoundEvidenceView| {
        evidence::with_policy_claims(v, "main", all(), &Control::none(), |c| {
            Ok(c.policy().version)
        })
        .unwrap()
    };
    assert_eq!(version(&head(&ds)), 2);
    assert_eq!(version(&view(&ds, &At::Commit(seq))), 1);
}

/// A store without activated configuration history refuses evidence views with a
/// typed code.
#[test]
fn an_unactivated_store_refuses_with_a_typed_code() {
    let ds = Dataset::memory();
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();
    let e = ds
        .store()
        .evidence_view(&At::Head, &preparation())
        .unwrap_err();
    assert_eq!(e.code(), "configuration-history-inactive", "{e:?}");
    let plain = Dataset::memory();
    let e = plain
        .store()
        .evidence_view(&At::Head, &preparation())
        .unwrap_err();
    assert_eq!(e.code(), "configuration-history-inactive", "{e:?}");
}

/// Identity resolution at a view reads the view's map.
#[test]
fn identity_resolution_reads_the_view() {
    let ds = configured();
    let v = head(&ds);
    let r = evidence::resolve_entities_at(&v, "people", &[iri("urn:ana")], all(), &Control::none())
        .unwrap();
    assert_eq!(r.revision, None);
    assert_eq!(r.number, 0);
    assert_eq!(r.entities[0].representative, iri("urn:ana"));
}

/// A hidden support hides the occurrence it cites, as a state and as a claim about an
/// entity, so the occurrence never returns as a supplementary claim.
#[test]
fn a_hidden_support_hides_its_occurrence() {
    let ds = configured();
    let a = claim(&ds, "advisory");
    review(&ds, &a, Disposition::Accepted, None);
    let b = claim(&ds, "mirror");
    let hidden = masking("urn:x-sparkles:evidence:claim", SUPPORTS);
    assert_eq!(
        states(&head(&ds), &[&a.0, &b.0], hidden.clone()),
        vec![None, Some(ClaimState::Unreviewed)]
    );
    let about = evidence::with_policy_claims(&head(&ds), "main", hidden, &Control::none(), |c| {
        c.about(&[iri("urn:release")])
    })
    .unwrap();
    assert_eq!(
        about.into_iter().map(|o| o.claim).collect::<Vec<_>>(),
        vec![b.0.clone()]
    );
}

/// Hidden claims take no place in the bound on claims about an entity.
#[test]
fn hidden_claims_do_not_count_toward_the_bound() {
    let ds = configured();
    let per = 1_000;
    for batch in 0..=(evidence::MAX_CLAIMS / per) {
        let mut input = occurrence(&format!("bulk{batch}"), Polarity::Positive, affected());
        let template = input.claims.pop().unwrap();
        for i in 0..per {
            let mut c = template.clone();
            c.key = key(&format!("claim{i}"));
            c.occurrence_key = key(&format!("c{i}"));
            c.proposition = Triple::new(
                iri("urn:release"),
                iri("urn:affectedBy"),
                iri(&format!("urn:cve:{batch}:{i}")),
            );
            input.claims.push(c);
        }
        let mut o = ProposeOptions::new(iri("urn:principal:importer"));
        o.proposal_graph = Some(iri(CLAIMS));
        evidence::propose(
            None,
            &ds,
            &ds,
            &input,
            &o,
            &mut |_, _| all(),
            &Control::none(),
        )
        .unwrap();
    }
    // a compacted store reads a masked view without materializing it
    ds.compact().unwrap();
    let big = Preparation::new(Control::none(), 1 << 30).unwrap();
    let v = ds.store().evidence_view(&At::Head, &big).unwrap();
    let hidden = masking("http://www.w3.org/ns/prov#wasAttributedTo", CLAIMS);
    let about = evidence::with_policy_claims(&v, "main", hidden, &Control::none(), |c| {
        c.about(&[iri("urn:release")])
    })
    .unwrap();
    assert!(about.is_empty());
    let all_about = evidence::with_policy_claims(&v, "main", all(), &Control::none(), |c| {
        c.about(&[iri("urn:release")])
    });
    assert!(all_about.is_err());
}

/// A visible typing triple in the default graph labels an instruction document, and
/// unreadable typing triples in many other graphs neither hide nor stand in for it.
#[test]
fn instruction_typing_is_read_from_every_readable_graph() {
    let ds = configured();
    let a = propose(
        &ds,
        &occurrence(
            "agents",
            Polarity::Positive,
            Triple::new(iri("urn:release"), iri("urn:note"), iri("urn:x")),
        ),
    );
    let class = evidence::MEM_INSTRUCTIONS;
    let mut update = String::from("INSERT DATA {");
    for i in 0..80 {
        update.push_str(&format!(
            " GRAPH <urn:hidden:{i}> {{ <urn:source:agents> a <{class}> }}"
        ));
    }
    update.push_str(&format!(
        " GRAPH <urn:docs:late> {{ <urn:source:agents> a <{class}> }} }}"
    ));
    ds.update(&update).unwrap();
    let origin = |access: Option<Arc<GraphAccess>>| {
        evidence::claim_states(
            &head(&ds),
            "main",
            std::slice::from_ref(&a.0),
            access,
            &Control::none(),
        )
        .unwrap()[0]
            .clone()
            .unwrap()
            .origin
    };
    let base = [SOURCES, CLAIMS, DECISIONS, SUPPORTS, OUTPUT];
    assert_eq!(origin(reading(&base)), ClaimOrigin::Source);
    let late: Vec<&str> = base.iter().copied().chain(["urn:docs:late"]).collect();
    assert_eq!(origin(reading(&late)), ClaimOrigin::Instructions);

    let ds = configured();
    let a = propose(
        &ds,
        &occurrence(
            "agents",
            Polarity::Positive,
            Triple::new(iri("urn:release"), iri("urn:note"), iri("urn:x")),
        ),
    );
    ds.update(&format!(
        "INSERT DATA {{ <urn:source:agents> a <{class}> }}"
    ))
    .unwrap();
    let read = evidence::claim_states(
        &head(&ds),
        "main",
        std::slice::from_ref(&a.0),
        all(),
        &Control::none(),
    )
    .unwrap();
    assert_eq!(read[0].as_ref().unwrap().origin, ClaimOrigin::Instructions);
}

/// With no entities, identity resolution at a view still reads and checks the map.
#[test]
fn identity_resolution_of_no_entities_reads_the_map() {
    let ds = configured();
    let r =
        evidence::resolve_entities_at(&head(&ds), "people", &[], all(), &Control::none()).unwrap();
    assert_eq!(r.revision, None);
    assert!(r.entities.is_empty());
    let hidden = reading(&[SOURCES, CLAIMS, DECISIONS, SUPPORTS, OUTPUT]);
    assert!(
        evidence::resolve_entities_at(&head(&ds), "people", &[], hidden, &Control::none()).is_err()
    );
    // a published map reports its revision without any entity
    publish_map(&ds);
    let r =
        evidence::resolve_entities_at(&head(&ds), "people", &[], all(), &Control::none()).unwrap();
    assert!(r.revision.is_some());
    assert_eq!(r.number, 1);
}

/// Accept a match of `urn:ana` and `urn:anna` under `people`, which publishes the
/// first map revision.
fn publish_map(ds: &Dataset) {
    let mut o = ProposeOptions::new(iri("urn:principal:matcher"));
    o.identity_graph = Some(iri(IDENTITIES));
    let p = propose_all(
        ds,
        &EvidenceInput {
            identities: vec![identity_input(
                "p",
                "ana",
                vec![iri("urn:ana"), iri("urn:anna")],
                evidence::IdentityRelation::PossibleMatch,
                None,
                "urn:matcher",
                None,
            )],
            ..Default::default()
        },
        &o,
    )
    .unwrap();
    let target = record_of(&p, "p");
    review_at_head(
        ds,
        "people",
        1,
        &[decision("d", &target, Disposition::Accepted, None)],
        &ReviewOptions::new(iri("urn:principal:reviewer")),
        all(),
    )
    .unwrap();
}

/// A claim whose own records exceed the record bound reads as hidden, and the other
/// claims that support the same triple keep their citations.
#[test]
fn records_beyond_the_bound_hide_only_their_claim() {
    let ds = configured();
    let a = claim(&ds, "advisory");
    let b = claim(&ds, "mirror");
    review(&ds, &a, Disposition::Accepted, None);
    review(&ds, &b, Disposition::Accepted, None);
    // raw withdrawals of b, past the bound, in a graph then added as a proposal graph
    const EXTRA: &str = "urn:ev:extra";
    let mut update = format!("INSERT DATA {{ GRAPH <{EXTRA}> {{");
    for i in 0..=evidence::MAX_CLAIMS {
        update.push_str(&format!(
            " <urn:w:{i}> <urn:x-sparkles:evidence:withdraws> <{}> .",
            b.0.as_str()
        ));
    }
    update.push_str(" } }");
    ds.update(&update).unwrap();
    let mut s = settings(1);
    s.proposals.push(EXTRA.into());
    evidence::configure(&ds, &s, &Control::none()).unwrap();
    ds.compact().unwrap();
    let big = Preparation::new(Control::none(), 1 << 30).unwrap();
    let v = ds.store().evidence_view(&At::Head, &big).unwrap();
    assert_eq!(
        states(&v, &[&a.0, &b.0], all()),
        vec![Some(ClaimState::Accepted), None]
    );
    let supports = evidence::with_policy_claims(&v, "main", all(), &Control::none(), |c| {
        c.supports(&[affected()])
    })
    .unwrap();
    assert_eq!(supports, vec![vec![a.0.clone()]]);
}

/// Indexed claim lookup matches full-scan semantics across multiple review policies,
/// matching policies, withdrawals, historical views, branches, compaction, and visibility
/// filters.
#[test]
fn indexed_about_preserves_policies_branches_history_withdrawals_and_visibility() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let ds = Dataset::open(&root).unwrap();
    drop(ds);
    sparkles::migrate::activate_configuration_history(&root, false, &preparation()).unwrap();
    let ds = Dataset::open(&root).unwrap();

    const CLAIMS_B: &str = "urn:ev:claims-b";
    const DECISIONS_B: &str = "urn:ev:decisions-b";
    const SUPPORTS_B: &str = "urn:ev:supports-b";
    const OUTPUT_B: &str = "urn:ev:accepted-b";
    let mut s = settings(1);
    s.proposals.push(CLAIMS_B.into());
    s.decisions.push(DECISIONS_B.into());
    s.supports.push(SUPPORTS_B.into());
    s.projections.push(OUTPUT_B.into());
    s.policies.insert(
        "secondary".into(),
        Policy {
            version: 1,
            admitted_kinds: vec![ClaimKind::Reported],
            required_scope: Vec::new(),
            conflicts: ConflictMode::AdmitLabelled,
            boundary: vec![SOURCES.into(), CLAIMS_B.into()],
            decisions: DECISIONS_B.into(),
            supports: SUPPORTS_B.into(),
            output: OUTPUT_B.into(),
        },
    );
    evidence::configure(&ds, &s, &Control::none()).unwrap();

    let c1 = claim(&ds, "advisory");
    let mut o_b = ProposeOptions::new(iri("urn:principal:importer"));
    o_b.proposal_graph = Some(iri(CLAIMS_B));
    let c2_prop = evidence::propose(
        None,
        &ds,
        &ds,
        &occurrence(
            "secondary-src",
            Polarity::Negative,
            Triple::new(iri("urn:other"), iri("urn:mentions"), iri("urn:release")),
        ),
        &o_b,
        &mut |_, _| all(),
        &Control::none(),
    )
    .unwrap();
    let c2_rec = c2_prop.records.iter().find(|r| r.key == "claim").unwrap();
    let c2 = (c2_rec.iri.clone(), c2_rec.digest);

    let seq_before_review = ds.store().head_commit().seq;
    review(&ds, &c1, Disposition::Accepted, None);
    let seq_after_review = ds.store().head_commit().seq;

    // Fork a branch before withdrawing c1 on main, and propose a branch-only claim
    ds.store()
        .create_branch("feature", &Default::default())
        .unwrap();
    let feature = ds.branch("feature").unwrap();
    let mut o_branch = ProposeOptions::new(iri("urn:principal:importer"));
    o_branch.proposal_graph = Some(iri(CLAIMS));
    let c_branch_prop = evidence::propose(
        None,
        &ds,
        &feature,
        &occurrence(
            "branch-src",
            Polarity::Positive,
            Triple::new(iri("urn:release"), iri("urn:fixedIn"), iri("urn:patch-1")),
        ),
        &o_branch,
        &mut |_, _| all(),
        &Control::none(),
    )
    .unwrap();
    let c_branch_rec = c_branch_prop
        .records
        .iter()
        .find(|r| r.key == "claim")
        .unwrap();
    let c_branch = (c_branch_rec.iri.clone(), c_branch_rec.digest);

    // Withdraw c1 on main and compact main so claims live in reifiers.bin
    withdraw(&ds, &c1);
    ds.compact().unwrap();
    assert!(ds.store().snapshot().generation.reifiers.file.is_some());

    let about_ids = |main: &Dataset,
                     branch: &Dataset,
                     at: &At,
                     policy: &str,
                     access: Option<Arc<GraphAccess>>| {
        let v = main
            .store()
            .evidence_view_with_branch(branch.store(), at, &preparation())
            .unwrap();
        evidence::with_policy_claims(&v, policy, access, &Control::none(), |c| {
            c.about(&[iri("urn:release")])
        })
        .unwrap()
        .into_iter()
        .map(|o| (o.claim, o.state))
        .collect::<Vec<_>>()
    };

    // Main head sees c1 as withdrawn, not c2 (outside main's boundary) and not c_branch
    assert_eq!(
        about_ids(&ds, &ds, &At::Head, "main", all()),
        vec![(c1.0.clone(), ClaimState::Withdrawn)]
    );
    // Secondary policy sees only c2 (matched by object)
    assert_eq!(
        about_ids(&ds, &ds, &At::Head, "secondary", all()),
        vec![(c2.0.clone(), ClaimState::Unreviewed)]
    );
    // Historical reads on main see exact prior states
    assert_eq!(
        about_ids(&ds, &ds, &At::Commit(seq_before_review), "main", all()),
        vec![(c1.0.clone(), ClaimState::Unreviewed)]
    );
    assert_eq!(
        about_ids(&ds, &ds, &At::Commit(seq_after_review), "main", all()),
        vec![(c1.0.clone(), ClaimState::Accepted)]
    );
    // Feature branch sees c1 as accepted and c_branch as unreviewed (never withdrawn)
    let mut expected_branch = vec![
        (c1.0.clone(), ClaimState::Accepted),
        (c_branch.0.clone(), ClaimState::Unreviewed),
    ];
    expected_branch.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        about_ids(&ds, &feature, &At::Head, "main", all()),
        expected_branch
    );
    // Graph visibility filter hides claims when the proposal graph is unreadable
    let no_claims = reading(&[SOURCES, DECISIONS, SUPPORTS, OUTPUT]);
    assert!(about_ids(&ds, &ds, &At::Head, "main", no_claims).is_empty());
    // Triple-level mask on withdrawal hides the withdrawn occurrence
    let hide_w = masking("urn:x-sparkles:evidence:withdraws", CLAIMS);
    assert!(about_ids(&ds, &ds, &At::Head, "main", hide_w).is_empty());

    // Persistent reopen preserves reifiers.bin and exact results
    drop(feature);
    drop(ds);
    let reopened = Dataset::open(&root).unwrap();
    assert!(
        reopened
            .store()
            .snapshot()
            .generation
            .reifiers
            .file
            .is_some()
    );
    assert_eq!(
        about_ids(&reopened, &reopened, &At::Head, "main", all()),
        vec![(c1.0.clone(), ClaimState::Withdrawn)]
    );
    assert_eq!(
        about_ids(
            &reopened,
            &reopened,
            &At::Commit(seq_after_review),
            "main",
            all()
        ),
        vec![(c1.0.clone(), ClaimState::Accepted)]
    );
}

/// A proposal graph holding more than one million quads (above the legacy `MAX_CLAIM_SCAN`
/// refusal threshold) returns matching claims directly through the reifier index without
/// returning `incomplete-evidence`, both before and after compaction, under a tight
/// preparation memory budget.
#[test]
fn proposal_graph_past_one_million_quads_resolves_via_reifier_index() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let ds = Dataset::open(&root).unwrap();
    // Bulk-load >1,000,000 unrelated quads into the proposal graph before enabling evidence
    // protection, then activate configuration history, configure evidence, and propose
    // authenticated claims into that same >1M-quad proposal graph.
    let mut nq = String::with_capacity(48 << 20);
    for i in 0..1_000_050u32 {
        use std::fmt::Write;
        writeln!(nq, "<urn:bg:s{i}> <urn:bg:p> <urn:bg:o{i}> <{CLAIMS}> .").unwrap();
    }
    ds.store()
        .load(&[sparkles::io::Source::from_bytes(
            nq.into_bytes(),
            sparkles::io::RdfFormat::NQuads,
            None,
        )])
        .unwrap();
    drop(ds);

    sparkles::migrate::activate_configuration_history(&root, false, &preparation()).unwrap();
    let ds = Dataset::open(&root).unwrap();
    evidence::configure(&ds, &settings(1), &Control::none()).unwrap();

    let c_sub = claim(&ds, "advisory-sub");
    let c_obj = propose(
        &ds,
        &occurrence(
            "advisory-obj",
            Polarity::Negative,
            Triple::new(iri("urn:other"), iri("urn:mentions"), iri("urn:release")),
        ),
    );
    review(&ds, &c_sub, Disposition::Accepted, None);
    let mut expected = vec![c_sub.0.clone(), c_obj.0.clone()];
    expected.sort();

    // 1. Before compaction (base has >1M quads + delta has the new claims)
    let tight = Preparation::new(Control::none(), 4 << 20).unwrap();
    let v = ds.store().evidence_view(&At::Head, &tight).unwrap();
    let got: Vec<NamedNode> =
        evidence::with_policy_claims(&v, "main", all(), &Control::none(), |c| {
            c.about(&[iri("urn:release")])
        })
        .unwrap()
        .into_iter()
        .map(|o| o.claim)
        .collect();
    assert_eq!(got, expected);

    // 2. After compaction (base has >1M quads AND the claims live in reifiers.bin)
    ds.compact().unwrap();
    assert!(ds.store().snapshot().generation.reifiers.file.is_some());
    let v = ds.store().evidence_view(&At::Head, &tight).unwrap();
    let got: Vec<NamedNode> =
        evidence::with_policy_claims(&v, "main", all(), &Control::none(), |c| {
            c.about(&[iri("urn:release")])
        })
        .unwrap()
        .into_iter()
        .map(|o| o.claim)
        .collect();
    assert_eq!(got, expected);
}

/// C17 handover corpus, C25 A1/A4/A5. Review grants each occurrence its own
/// support. Only an attributed comparison of two revisions establishes the
/// corpus's independence judgment, even when all three URLs have been accepted.
#[test]
fn handover_sources_review_and_independent_support() {
    use crate::common::evidence::{claim_input, metadata_revision, method, sha};
    use oxrdf::{Literal, vocab::xsd};
    use sparkles::evidence::{AssessmentInput, RecordRef, RecordVersion};

    let corpus: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../testsuite/memory/acceptance/corpus.json"
    ))
    .unwrap();
    let ds = configured();
    ds.store()
        .set_retention(sparkles::history::Retention {
            keep_commits: Some(16),
            ..Default::default()
        })
        .unwrap();

    let membership = Triple::new(
        iri("http://example.org/ana"),
        iri("http://www.w3.org/ns/org#memberOf"),
        iri("http://example.org/platform"),
    );
    let import = |id: &str, upstream: Option<&NamedNode>| {
        let source = corpus["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap();
        assert_eq!(source["o"], "ex:platform");
        let mut revision = metadata_revision(
            "rev",
            source["iri"].as_str().unwrap(),
            id,
            source["text"].as_str().unwrap(),
        );
        if let Some(original) = upstream {
            assert_eq!(source["copyOf"], "handover");
            revision
                .lineage
                .upstream_revisions
                .push(RecordRef::Existing(original.clone()));
        }
        let input = EvidenceInput {
            revisions: vec![revision],
            claims: vec![claim_input(
                "claim",
                id,
                "rev",
                membership.clone(),
                Polarity::Positive,
                "urn:publisher",
            )],
            ..Default::default()
        };
        let batch = propose_all(&ds, &input, &ProposeOptions::new(iri("urn:importer"))).unwrap();
        (record_of(&batch, "claim"), record_of(&batch, "rev").0)
    };
    let (handover, original) = import("handover", None);
    let (mirror, copy) = import("mirror", Some(&original));
    let (roster, independent) = import("roster", None);
    let claims = [&handover, &mirror, &roster];
    let decisions = claims.map(|c| review(&ds, c, Disposition::Accepted, None));
    let lineage = ds
        .select(&format!(
            r#"
        PREFIX ev: <urn:x-sparkles:evidence:>
        PREFIX prov: <http://www.w3.org/ns/prov#>
        SELECT ?claim ?source ?revision ?decision ?upstream WHERE {{
          GRAPH <{CLAIMS}> {{ ?claim a ev:Claim ; prov:wasDerivedFrom ?revision }}
          GRAPH <{SOURCES}> {{
            ?revision prov:specializationOf ?source .
            OPTIONAL {{ ?revision ev:upstreamSource ?upstream }}
          }}
          GRAPH <{DECISIONS}> {{ ?decision ev:target ?claim ; ev:disposition ev:Accepted }}
          GRAPH <{SUPPORTS}> {{ ?support ev:claim ?claim ; ev:decision ?decision }}
        }}"#
        ))
        .unwrap();
    assert_eq!(lineage.len(), 3);
    for (i, revision) in [&original, &copy, &independent].into_iter().enumerate() {
        let row = lineage
            .iter()
            .find(|r| r.get("revision") == Some(&revision.clone().into()))
            .unwrap();
        assert_eq!(row.get("claim"), Some(&claims[i].0.clone().into()));
        assert_eq!(row.get("decision"), Some(&decisions[i].clone().into()));
        assert_eq!(
            row.get("upstream").cloned(),
            (revision == &copy).then(|| original.clone().into())
        );
        let occurrence = evidence::claim_states(
            &head(&ds),
            "main",
            std::slice::from_ref(&claims[i].0),
            all(),
            &Control::none(),
        )
        .unwrap()
        .pop()
        .unwrap()
        .unwrap();
        assert_eq!(occurrence.state, ClaimState::Accepted);
        assert_eq!(
            row.get("source"),
            occurrence.source.map(Into::into).as_ref()
        );
    }

    let comparison = format!(
        r#"
        PREFIX ev: <urn:x-sparkles:evidence:>
        PREFIX prov: <http://www.w3.org/ns/prov#>
        SELECT ?claim ?source WHERE {{
          GRAPH <{CLAIMS}> {{
            ?assessment a ev:Assessment ; ev:target ?claim ;
              ev:conclusion <urn:comparison:independent> ; ev:method <urn:method:source-audit> ;
              prov:wasAttributedTo <urn:analyst> ; prov:used {original}, ?revision .
            ?claim prov:wasDerivedFrom ?revision .
          }}
          GRAPH <{SOURCES}> {{ ?revision prov:specializationOf ?source }}
          FILTER (?revision != {original})
        }}"#
    );
    assert!(ds.select(&comparison).unwrap().is_empty());
    let audit = AssessmentInput {
        version: RecordVersion::V1,
        key: key("assessment"),
        occurrence_key: key("roster-audit"),
        target: RecordRef::Existing(roster.0.clone()),
        conclusion: iri("urn:comparison:independent").into(),
        method: method("urn:method:source-audit"),
        configuration_digest: sha("source-audit-v1"),
        evaluated_at: Literal::new_typed_literal("2026-01-01T00:00:00Z", xsd::DATE_TIME),
        attributed_evaluator: iri("urn:analyst"),
        confidence: None,
        scope: Default::default(),
        inputs: vec![
            RecordRef::Existing(original),
            RecordRef::Existing(independent),
        ],
    };
    propose_all(
        &ds,
        &EvidenceInput {
            assessments: vec![audit],
            ..Default::default()
        },
        &ProposeOptions::new(iri("urn:analyst")),
    )
    .unwrap();
    let assessed = ds.select(&comparison).unwrap();
    assert_eq!(assessed.len(), 1);
    assert_eq!(
        assessed.iter().next().unwrap().get("claim"),
        Some(&roster.0.clone().into())
    );

    let before = ds.head_commit().seq;
    withdraw(&ds, &handover);
    review(&ds, &mirror, Disposition::Rejected, Some(&decisions[1]));
    let supports = |at, access| {
        evidence::with_policy_claims(&view(&ds, &at), "main", access, &Control::none(), |c| {
            c.supports(std::slice::from_ref(&membership))
        })
        .unwrap()
    };
    let mut expected = claims.map(|c| c.0.clone());
    expected.sort();
    assert_eq!(supports(At::Commit(before), all()), vec![expected.to_vec()]);
    assert_eq!(supports(At::Head, all()), vec![vec![roster.0.clone()]]);
    assert_eq!(
        supports(At::Head, masking("urn:x-sparkles:evidence:claim", SUPPORTS)),
        vec![Vec::<NamedNode>::new()]
    );
}
