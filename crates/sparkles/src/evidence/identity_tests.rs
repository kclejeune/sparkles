use super::*;
use crate::access::triples::{Caller, Limits, Protection, Rule, TripleRules};
use crate::access::{GraphRule, Graphs};
use crate::evidence::{
    EvidenceInput, IdentityInput, MethodRef, ProposeOptions, RecordKey, RecordVersion,
};

const IDENTITY: &str = "urn:ev:identity";
const HIDDEN: &str = "urn:ev:identity-restricted";

fn n(s: &str) -> NamedNode {
    NamedNode::new_unchecked(s)
}

fn configured() -> Dataset {
    let ds = Dataset::memory();
    let settings = Settings {
        enabled: true,
        source_records: vec!["urn:ev:sources".into()],
        proposals: vec!["urn:ev:claims".into()],
        decisions: vec!["urn:ev:decisions".into()],
        identity: vec![IDENTITY.into(), HIDDEN.into(), "urn:ev:maps".into()],
        projections: vec!["urn:ev:map".into()],
        matching_policies: [(
            "people".to_string(),
            MatchingPolicy {
                version: 1,
                boundary: vec![IDENTITY.into(), HIDDEN.into()],
                decisions: "urn:ev:decisions".into(),
                maps: "urn:ev:maps".into(),
                output: "urn:ev:map".into(),
            },
        )]
        .into_iter()
        .collect(),
        ..Settings::default()
    };
    crate::evidence::configure(&ds, &settings, &Control::none()).unwrap();
    ds
}

fn propose(
    ds: &Dataset,
    graph: &str,
    occurrence: &str,
    entities: &[&str],
) -> (NamedNode, sparkles_core::evidence::Sha256Digest) {
    let mut o = ProposeOptions::new(n("urn:principal:matcher"));
    o.identity_graph = Some(n(graph));
    let p = crate::evidence::propose(
        None,
        ds,
        ds,
        &EvidenceInput {
            identities: vec![IdentityInput {
                version: RecordVersion::V1,
                key: RecordKey::new("p").unwrap(),
                occurrence_key: RecordKey::new(occurrence).unwrap(),
                entities: entities.iter().map(|e| n(e)).collect(),
                relation: IdentityRelation::PossibleMatch,
                preferred: None,
                attributed_author: n("urn:matcher"),
                method: Some(MethodRef {
                    method: n("urn:method"),
                    version: RecordKey::new("1").unwrap(),
                }),
            }],
            ..Default::default()
        },
        &o,
        &mut |_, _| Some(Arc::new(GraphAccess::all())),
        &Control::none(),
    )
    .unwrap();
    (p.records[0].iri.clone(), p.records[0].digest)
}

/// The caller's view hides which entities the restricted graph's proposals name.
fn masked() -> Option<Arc<GraphAccess>> {
    Some(Arc::new(GraphAccess::with_triples(
        Graphs::All,
        Graphs::All,
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(Protection {
                    name: "entities".into(),
                    predicates: Some(vec![ev("entity")]),
                    classes: None,
                    subclasses: false,
                    graphs: Some(Graphs::Only(GraphRule::new([HIDDEN], &[]))),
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
    )))
}

/// A caller whose view hides `predicate` in `graph`.
fn hiding(predicate: &str, graph: &str) -> Option<Arc<GraphAccess>> {
    Some(Arc::new(GraphAccess::with_triples(
        Graphs::All,
        Graphs::All,
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(Protection {
                    name: "hidden".into(),
                    predicates: Some(vec![predicate.to_string()]),
                    classes: None,
                    subclasses: false,
                    graphs: Some(Graphs::Only(GraphRule::new([graph], &[]))),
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
    )))
}

/// A decision about `target` under the matching policy.
fn decide(
    ds: &Dataset,
    target: &(NamedNode, sparkles_core::evidence::Sha256Digest),
    disposition: Disposition,
    supersedes: Option<&NamedNode>,
) -> NamedNode {
    let (settings, bytes) = settings_of(ds).unwrap();
    let mut options = Options::new(n("urn:principal:reviewer"));
    options.if_head = Some(ds.store().head_commit().seq);
    review(
        IdentityReviewInput {
            catalog: None,
            main: ds,
            logical: ds,
            request: Request {
                name: "people",
                policy: settings.matching_policies.get("people").unwrap(),
                settings: &settings,
                settings_bytes: &bytes,
                version: 1,
                if_head: ds.store().head_commit().seq,
                candidates: MAX_EVIDENCE,
            },
            decisions: &[DecisionInput {
                key: "x".into(),
                target: target.0.clone(),
                target_digest: target.1,
                disposition,
                supersedes: supersedes.cloned(),
            }],
            options: &options,
            control: &Control::none(),
        },
        &mut |_, _| Some(Arc::new(GraphAccess::all())),
    )
    .unwrap()
    .decisions[0]
        .iri
        .clone()
}

/// More decisions of a proposal than the read takes, all with their targets hidden
/// from the caller, are not counted: the read answers without them instead of
/// refusing with a bound that counts hidden triples. The same store read in full
/// reaches the bound. A lookup that enumerated decisions at the unmasked head would
/// refuse in both cases.
#[test]
fn hidden_decisions_beyond_the_bound_are_not_counted() {
    let ds = configured();
    let ab = propose(&ds, IDENTITY, "ab", &["urn:a", "urn:b"]);
    let first = decide(&ds, &ab, Disposition::Accepted, None);
    let second = decide(&ds, &ab, Disposition::Rejected, Some(&first));
    decide(&ds, &ab, Disposition::Accepted, Some(&second));
    let read = |access: Option<Arc<GraphAccess>>| {
        resolve_bounded(
            &ds,
            &ds,
            "people",
            &[n("urn:b")],
            access,
            &Control::none(),
            2,
        )
    };
    let hidden = read(hiding(&ev("target"), "urn:ev:decisions")).unwrap();
    assert!(hidden.entities[0].decisions.is_empty(), "{hidden:?}");
    assert_eq!(hidden.entities[0].members.len(), 2);
    assert_eq!(
        read(Some(Arc::new(GraphAccess::all()))).unwrap_err().code(),
        "incomplete-evidence"
    );
}

/// The answer of an acceptance of `target` under a bound of `candidates`.
fn answer(
    ds: &Dataset,
    target: &(NamedNode, sparkles_core::evidence::Sha256Digest),
    candidates: usize,
    access: Option<Arc<GraphAccess>>,
) -> Result<Reviewed> {
    let (settings, bytes) = settings_of(ds)?;
    let mut options = Options::new(n("urn:principal:reviewer"));
    options.if_head = Some(ds.store().head_commit().seq);
    review(
        IdentityReviewInput {
            catalog: None,
            main: ds,
            logical: ds,
            request: Request {
                name: "people",
                policy: settings.matching_policies.get("people").unwrap(),
                settings: &settings,
                settings_bytes: &bytes,
                version: 1,
                if_head: ds.store().head_commit().seq,
                candidates,
            },
            decisions: &[DecisionInput {
                key: "x".into(),
                target: target.0.clone(),
                target_digest: target.1,
                disposition: Disposition::Accepted,
                supersedes: None,
            }],
            options: &options,
            control: &Control::none(),
        },
        &mut |_, _| access.clone(),
    )
}

/// More proposals naming an entity than the bound, hidden from the caller, answer
/// exactly as an unavailable target, and the same store read in full answers
/// `incomplete-evidence`. Without the recount in the caller's view the masked review
/// would answer `incomplete-evidence` too and disclose the hidden count.
#[test]
fn hidden_candidates_beyond_the_bound_answer_as_an_unavailable_target() {
    let ds = configured();
    for i in 0..3 {
        propose(
            &ds,
            HIDDEN,
            &format!("h{i}"),
            &["urn:b", &format!("urn:h{i}")],
        );
    }
    let bc = propose(&ds, IDENTITY, "bc", &["urn:b", "urn:c"]);
    let missing = (n("urn:uuid:00000000-0000-4000-8000-000000000000"), bc.1);
    let pair = |r: Result<Reviewed>| {
        let e = r.unwrap_err();
        (e.code().to_string(), e.to_string())
    };
    let hidden = pair(answer(&ds, &bc, 2, masked()));
    assert_eq!(hidden.0, "evidence-unavailable", "{hidden:?}");
    assert_eq!(hidden, pair(answer(&ds, &missing, 2, masked())));
    let all = Some(Arc::new(GraphAccess::all()));
    assert_eq!(
        pair(answer(&ds, &bc, 2, all.clone())).0,
        "incomplete-evidence"
    );
    // within the bound the masked proposals have no effect and are left out
    assert!(answer(&ds, &bc, 10, masked()).unwrap().committed);
}

#[test]
fn retained_identifiers_are_bounded() {
    let g = |s: &str| (NamedNode::new_unchecked(s), None);
    let m = MapGraphs {
        name: "people".into(),
        policy_iri: rv::policy_iri("people"),
        version: 1,
        decisions: g("urn:d"),
        maps: g("urn:m"),
        output: g("urn:o"),
        boundary: Vec::new(),
        proposals: Vec::new(),
    };
    let mut c = Clusters::new(&m, BTreeMap::new());
    assert_eq!(c.limit, RETAINED_BYTES);
    c.limit = 100;
    c.retain(60).unwrap();
    c.retain(40).unwrap();
    let e = c.retain(1).unwrap_err();
    assert_eq!(e.code(), "incomplete-evidence");
    // the targets' facts are charged to the same allowance before the clusters
    let mut bytes = 0;
    retain(&mut bytes, 10, 10).unwrap();
    assert_eq!(
        retain(&mut bytes, 10, 1).unwrap_err().code(),
        "incomplete-evidence"
    );
    let f = Facts {
        relation: Some(IdentityRelation::PossibleMatch),
        entities: vec![
            NamedNode::new_unchecked("urn:a"),
            NamedNode::new_unchecked("urn:bb"),
        ],
        preferred: Some(NamedNode::new_unchecked("urn:a")),
    };
    assert_eq!(fact_bytes(&f), 5 + 6 + 5);
}

#[test]
fn rebuild_local_budget_maps_to_incomplete_evidence_and_preserves_other_errors() {
    // Local preparation memory exhaustion maps to `incomplete-evidence` (HTTP 422)
    // with a memory-specific message, while server-pool exhaustion, cancellation and
    // timeout stay distinct.
    let local_err: Result<()> = Err(Error::BudgetExceeded(sparkles_core::Budget {
        kind: sparkles_core::BudgetKind::Memory,
        limit: 1024,
        requested: 2048,
    }));
    let mapped = map_local_budget(local_err).unwrap_err();
    assert_eq!(mapped.code(), "incomplete-evidence");
    assert!(
        mapped
            .to_string()
            .contains("memory allowance of 1024 bytes"),
        "{mapped}"
    );
    assert!(
        !mapped.to_string().contains("records"),
        "memory exhaustion must not report a record-count limit: {mapped}"
    );
    assert!(matches!(
        mapped,
        Error::Managed(ref m) if m.kind == ManagedErrorKind::IncompleteEvidence && m.status() == 422
    ));

    let fold_err = incomplete_limit("resolution map revision entries", MAX_EVIDENCE * 10);
    assert_eq!(fold_err.code(), "incomplete-evidence");
    assert!(
        fold_err.to_string().contains("100000 records"),
        "{fold_err}"
    );
    let output_err = incomplete_limit("triples of the output graph", MAX_OUTPUT_TRIPLES);
    assert_eq!(output_err.code(), "incomplete-evidence");
    assert!(
        output_err.to_string().contains("1000000 records"),
        "{output_err}"
    );

    let server_err: Result<()> = Err(Error::BudgetExceeded(sparkles_core::Budget {
        kind: sparkles_core::BudgetKind::ServerMemory,
        limit: 1024,
        requested: 2048,
    }));
    assert!(matches!(
        map_local_budget(server_err),
        Err(Error::BudgetExceeded(b)) if b.kind == sparkles_core::BudgetKind::ServerMemory
    ));
    assert!(matches!(
        map_local_budget::<()>(Err(Error::Cancelled)),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        map_local_budget::<()>(Err(Error::Timeout)),
        Err(Error::Timeout)
    ));

    // Detached output graph with a large literal that exceeds a small local preparation
    // allowance must refuse with `incomplete-evidence` without committing.
    let ds = configured();
    let ab = propose(&ds, IDENTITY, "ab", &["urn:a", "urn:b"]);
    decide(&ds, &ab, Disposition::Accepted, None);
    crate::evidence::detach(&ds, "urn:ev:map").unwrap();
    let big = "x".repeat(32 * 1024);
    ds.update(&format!(
        "INSERT DATA {{ GRAPH <urn:ev:map> {{ <urn:z> <urn:big> \"{big}\" }} }}"
    ))
    .unwrap();
    let (settings, _) = settings_of(&ds).unwrap();
    crate::evidence::configure(&ds, &settings, &Control::none()).unwrap();
    let head = ds.store().head_commit().seq;
    let admin = Options::new(n("urn:principal:admin"));

    // Under a 16 KiB local preparation cap, decoding the 32 KiB literal refuses before
    // retaining it, returning `incomplete-evidence` (HTTP 422) and writing nothing.
    let err = rebuild_bounded(RebuildRequest {
        main: &ds,
        logical: &ds,
        policy_name: "people",
        policy_version: None,
        options: &admin,
        control: &Control::none(),
        reads_bytes: 16 * 1024,
        retained_limit: RETAINED_BYTES,
    })
    .unwrap_err();
    assert_eq!(err.code(), "incomplete-evidence", "{err}");
    assert!(err.to_string().contains("memory allowance"), "{err}");
    assert_eq!(ds.store().head_commit().seq, head);

    // Pre-cancelled entry check returns Error::Cancelled with no commit.
    let cancelled = Control::none();
    cancelled.cancel.cancel();
    let err = rebuild_bounded(RebuildRequest {
        main: &ds,
        logical: &ds,
        policy_name: "people",
        policy_version: None,
        options: &admin,
        control: &cancelled,
        reads_bytes: READS_BYTES,
        retained_limit: RETAINED_BYTES,
    })
    .unwrap_err();
    assert!(matches!(err, Error::Cancelled), "{err:?}");
    assert_eq!(ds.store().head_commit().seq, head);

    // Cancellation triggered mid-planning (after output diff completes, before staging)
    // must hit the staging checkpoint and return Error::Cancelled with no commit.
    let mid_cancel = Control::none();
    let cancel_handle = mid_cancel.cancel.clone();
    let mut diff_reached = false;
    let mut on_after_diff = || {
        diff_reached = true;
        cancel_handle.cancel();
    };
    let err = rebuild_inner(
        RebuildRequest {
            main: &ds,
            logical: &ds,
            policy_name: "people",
            policy_version: None,
            options: &admin,
            control: &mid_cancel,
            reads_bytes: READS_BYTES,
            retained_limit: RETAINED_BYTES,
        },
        RebuildHooks {
            on_after_diff: Some(&mut on_after_diff),
            on_before_publish: None,
        },
    )
    .unwrap_err();
    assert!(
        diff_reached,
        "cancellation must occur after planning/diff started"
    );
    assert!(matches!(err, Error::Cancelled), "{err:?}");
    assert_eq!(ds.store().head_commit().seq, head);

    // Under the normal allowance the rebuild succeeds and strips the large literal.
    let ok = rebuild_bounded(RebuildRequest {
        main: &ds,
        logical: &ds,
        policy_name: "people",
        policy_version: None,
        options: &admin,
        control: &Control::none(),
        reads_bytes: READS_BYTES,
        retained_limit: RETAINED_BYTES,
    })
    .unwrap();
    assert!(ok.committed);
    assert_eq!(ok.changed.removed.len(), 1);
}

/// Compaction switches the store generation at the same commit and renumbers delta
/// and base vocabulary IDs. Fencing `publish` on `generation.uid` refuses stale
/// physical `raw_deletes` with retryable `head-changed` and writes nothing, and a
/// retry after compaction strips all detached quads cleanly.
#[test]
fn rebuild_refuses_compaction_generation_switch_before_publish() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let settings = Settings {
        enabled: true,
        source_records: vec!["urn:ev:sources".into()],
        proposals: vec!["urn:ev:claims".into()],
        decisions: vec!["urn:ev:decisions".into()],
        identity: vec![IDENTITY.into(), HIDDEN.into(), "urn:ev:maps".into()],
        projections: vec!["urn:ev:map".into()],
        matching_policies: [(
            "people".to_string(),
            MatchingPolicy {
                version: 1,
                boundary: vec![IDENTITY.into(), HIDDEN.into()],
                decisions: "urn:ev:decisions".into(),
                maps: "urn:ev:maps".into(),
                output: "urn:ev:map".into(),
            },
        )]
        .into_iter()
        .collect(),
        ..Settings::default()
    };
    crate::evidence::configure(&ds, &settings, &Control::none()).unwrap();
    let ab = propose(&ds, IDENTITY, "ab", &["urn:a", "urn:b"]);
    decide(&ds, &ab, Disposition::Accepted, None);
    crate::evidence::detach(&ds, "urn:ev:map").unwrap();
    ds.update(
        "INSERT DATA { GRAPH <urn:ev:map> { \
            <urn:z> <urn:bogus> \"junk\" . \
            _:b0 <urn:bogus> \"bnode-subj\" . \
            <urn:z> <urn:bogus> _:b1 . \
            <urn:z> <urn:reifies> <<( _:b2 <urn:p> \"v\" )>> \
        } }",
    )
    .unwrap();
    crate::evidence::configure(&ds, &settings, &Control::none()).unwrap();
    let head_before = ds.store().snapshot();
    let admin = Options::new(n("urn:principal:admin"));

    let mut compacted_at_same_commit = false;
    let mut on_before_publish = || {
        ds.store().compact().unwrap();
        let after = ds.store().snapshot();
        assert_eq!(after.commit, head_before.commit);
        assert_ne!(after.generation.uid, head_before.generation.uid);
        compacted_at_same_commit = true;
    };
    let err = rebuild_inner(
        RebuildRequest {
            main: &ds,
            logical: &ds,
            policy_name: "people",
            policy_version: None,
            options: &admin,
            control: &Control::none(),
            reads_bytes: READS_BYTES,
            retained_limit: RETAINED_BYTES,
        },
        RebuildHooks {
            on_after_diff: None,
            on_before_publish: Some(&mut on_before_publish),
        },
    )
    .unwrap_err();
    assert!(compacted_at_same_commit);
    assert_eq!(err.code(), "head-changed", "{err}");
    assert_eq!(ds.store().head_commit().seq, head_before.commit);

    // Retrying on the compacted generation succeeds and strips all 4 detached quads.
    let ok = rebuild(&ds, &ds, "people", None, &admin, &Control::none()).unwrap();
    assert!(ok.committed);
    assert_eq!(ok.changed.removed.len(), 4);
    let remaining = ds
        .construct("CONSTRUCT { ?s ?p ?o } WHERE { GRAPH <urn:ev:map> { ?s ?p ?o } }")
        .unwrap()
        .len();
    assert_eq!(
        remaining, 2,
        "retry after compaction must leave only the 2 recomputed resolvesTo triples"
    );
}

/// Output diff staging (removal vectors, unsorted removal sort, insertion vectors,
/// moved-entity set and vector conversion) is charged to the shared preparation
/// reservation: a cap that admits decoding the diff still rejects unadmitted staging
/// for both removal-heavy and insertion-heavy rebuilds.
#[test]
fn rebuild_staging_budget_rejects_unadmitted_removals_and_insertions() {
    let admin = Options::new(n("urn:principal:admin"));

    // 1. Removal-heavy path with unsorted detached resolvesTo quads.
    let ds = configured();
    let ab = propose(&ds, IDENTITY, "ab", &["urn:a", "urn:b"]);
    decide(&ds, &ab, Disposition::Accepted, None);
    crate::evidence::detach(&ds, "urn:ev:map").unwrap();
    let mut insert_triples = String::new();
    for i in (0..80).rev() {
        let pad = "p".repeat(120);
        insert_triples.push_str(&format!(
            "<urn:stale:{pad}:{i:03}> <{RESOLVES_TO}> <urn:rep:{pad}:{i:03}> .\n"
        ));
    }
    ds.update(&format!(
        "INSERT DATA {{ GRAPH <urn:ev:map> {{ {insert_triples} }} }}"
    ))
    .unwrap();
    let (settings, _) = settings_of(&ds).unwrap();
    crate::evidence::configure(&ds, &settings, &Control::none()).unwrap();
    let head = ds.store().head_commit().seq;

    // Find the smallest cap (in 4 KiB steps) that admits diff decoding (`diff_reached`),
    // and verify staging still refuses under that tight cap with no commit.
    let mut saw_staging_refusal = false;
    for step in 1..=64u64 {
        let cap = step * 4096;
        let mut diff_reached = false;
        let mut on_after_diff = || {
            diff_reached = true;
        };
        let res = rebuild_inner(
            RebuildRequest {
                main: &ds,
                logical: &ds,
                policy_name: "people",
                policy_version: None,
                options: &admin,
                control: &Control::none(),
                reads_bytes: cap,
                retained_limit: RETAINED_BYTES,
            },
            RebuildHooks {
                on_after_diff: Some(&mut on_after_diff),
                on_before_publish: None,
            },
        );
        if diff_reached {
            let err = res.expect_err("tight cap after diff must reject removal staging");
            assert_eq!(err.code(), "incomplete-evidence", "{err}");
            assert!(err.to_string().contains("memory allowance"), "{err}");
            assert_eq!(ds.store().head_commit().seq, head);
            saw_staging_refusal = true;
            break;
        }
        assert_eq!(res.unwrap_err().code(), "incomplete-evidence");
        assert_eq!(ds.store().head_commit().seq, head);
    }
    assert!(
        saw_staging_refusal,
        "expected a cap that admits diff decoding and rejects removal staging"
    );
    let ok = rebuild(&ds, &ds, "people", None, &admin, &Control::none()).unwrap();
    assert!(ok.committed);
    assert_eq!(ok.changed.removed.len(), 80);

    // 2. Insertion-heavy path: cleared output graph with many desired resolvesTo triples.
    let ds2 = configured();
    let pad = "q".repeat(120);
    for i in 0..40 {
        let p = propose(
            &ds2,
            IDENTITY,
            &format!("ins{i}"),
            &[
                &format!("urn:ins:{pad}:a:{i:03}"),
                &format!("urn:ins:{pad}:b:{i:03}"),
            ],
        );
        decide(&ds2, &p, Disposition::Accepted, None);
    }
    crate::evidence::detach(&ds2, "urn:ev:map").unwrap();
    ds2.update("CLEAR GRAPH <urn:ev:map>").unwrap();
    let (settings2, _) = settings_of(&ds2).unwrap();
    crate::evidence::configure(&ds2, &settings2, &Control::none()).unwrap();
    let head2 = ds2.store().head_commit().seq;

    let mut saw_insert_staging_refusal = false;
    for step in 1..=64u64 {
        let cap = step * 4096;
        let mut diff_reached = false;
        let mut on_after_diff = || {
            diff_reached = true;
        };
        let res = rebuild_inner(
            RebuildRequest {
                main: &ds2,
                logical: &ds2,
                policy_name: "people",
                policy_version: None,
                options: &admin,
                control: &Control::none(),
                reads_bytes: cap,
                retained_limit: RETAINED_BYTES,
            },
            RebuildHooks {
                on_after_diff: Some(&mut on_after_diff),
                on_before_publish: None,
            },
        );
        if diff_reached {
            let err = res.expect_err("tight cap after diff must reject insertion staging");
            assert_eq!(err.code(), "incomplete-evidence", "{err}");
            assert!(err.to_string().contains("memory allowance"), "{err}");
            assert_eq!(ds2.store().head_commit().seq, head2);
            saw_insert_staging_refusal = true;
            break;
        }
        assert_eq!(res.unwrap_err().code(), "incomplete-evidence");
        assert_eq!(ds2.store().head_commit().seq, head2);
    }
    assert!(
        saw_insert_staging_refusal,
        "expected a cap that admits empty output diff and rejects insertion staging"
    );
    let ok2 = rebuild(&ds2, &ds2, "people", None, &admin, &Control::none()).unwrap();
    assert!(ok2.committed);
    assert_eq!(ok2.changed.inserted.len(), 80);
}

/// A replacement revision that ends `k` prior acceptances and adds `k` disjoint
/// acceptances stays within `max_effective` even when the transient union `2k`
/// exceeds `max_effective`, while a state whose post-transition size exceeds
/// `max_effective` is still refused.
#[test]
fn fold_previous_effective_allows_replacement_transition_at_cap() {
    let ds = configured();
    let mut prior = Vec::new();
    let mut set_a = BTreeSet::new();
    for i in 0..3 {
        let p = propose(
            &ds,
            IDENTITY,
            &format!("a{i}"),
            &[&format!("urn:a{i}"), &format!("urn:b{i}")],
        );
        let d = decide(&ds, &p, Disposition::Accepted, None);
        set_a.insert(d.clone());
        prior.push((p, d));
    }
    let mut next_targets = Vec::new();
    for i in 0..3 {
        next_targets.push(propose(
            &ds,
            IDENTITY,
            &format!("b{i}"),
            &[&format!("urn:c{i}"), &format!("urn:d{i}")],
        ));
    }
    // One review batch supersedes all 3 prior acceptances (ending them) and accepts
    // 3 disjoint new proposals, publishing revision 4 with ends=3 and adds=3.
    let (settings, settings_bytes) = settings_of(&ds).unwrap();
    let mut batch_inputs = Vec::with_capacity(6);
    for (i, (p, prev_d)) in prior.iter().enumerate() {
        batch_inputs.push(DecisionInput {
            key: format!("end{i}"),
            target: p.0.clone(),
            target_digest: p.1,
            disposition: Disposition::Rejected,
            supersedes: Some(prev_d.clone()),
        });
    }
    for (i, p) in next_targets.iter().enumerate() {
        batch_inputs.push(DecisionInput {
            key: format!("add{i}"),
            target: p.0.clone(),
            target_digest: p.1,
            disposition: Disposition::Accepted,
            supersedes: None,
        });
    }
    let mut opts = Options::new(n("urn:principal:reviewer"));
    opts.if_head = Some(ds.store().head_commit().seq);
    let reviewed = review(
        IdentityReviewInput {
            catalog: None,
            main: &ds,
            logical: &ds,
            request: Request {
                name: "people",
                policy: settings.matching_policies.get("people").unwrap(),
                settings: &settings,
                settings_bytes: &settings_bytes,
                version: 1,
                if_head: ds.store().head_commit().seq,
                candidates: MAX_EVIDENCE,
            },
            decisions: &batch_inputs,
            options: &opts,
            control: &Control::none(),
        },
        &mut |_, _| Some(Arc::new(GraphAccess::all())),
    )
    .unwrap();
    let rev4 = reviewed.map_revision.clone().unwrap();
    let map_change = reviewed.changed.map.as_ref().unwrap();
    assert_eq!(map_change.number, 4);
    assert_eq!(map_change.decisions_ended.len(), 3);
    assert_eq!(map_change.decisions_added.len(), 3);
    let set_b: BTreeSet<NamedNode> = map_change.decisions_added.iter().cloned().collect();

    // Fold revision 4 under cap 4 (before=3, after=3, transient union=6 > 4).
    let op = Uuid::new_v4();
    let cap = capability(&ds, op, &settings_bytes).unwrap();
    let m = MapGraphs::new(
        "people",
        settings.matching_policies.get("people").unwrap(),
        &settings,
        &|g| cap.protection(g),
    )
    .unwrap();
    let head = ds.store().snapshot();
    let prep = crate::access::Preparation::new(Control::none(), READS_BYTES).unwrap();
    let mut state = State {
        reads: Reads::new(&prep, &head),
        seen: None,
        claim_graphs: Vec::new(),
        superseded: BTreeSet::new(),
        withdrawn: BTreeSet::new(),
    };
    let mut retained = 0usize;
    let folded = fold_previous_effective_bounded(
        &mut state,
        &m,
        &rev4,
        &mut retained,
        RETAINED_BYTES,
        4,
        &Control::none(),
    )
    .unwrap();
    assert_eq!(folded, set_b);
    assert!(folded.is_disjoint(&set_a));

    // Publish revision 5 from the admissible 3-decision state at rev4: end 1 decision
    // from `set_b` and accept 3 new proposals so the post-state alone has 5 effective
    // decisions (exceeding cap 4 while rev1..rev4 all stay within cap 4).
    let mut third_targets = Vec::new();
    for i in 0..3 {
        third_targets.push(propose(
            &ds,
            IDENTITY,
            &format!("c{i}"),
            &[&format!("urn:e{i}"), &format!("urn:f{i}")],
        ));
    }
    let ended_b0 = map_change.decisions_added[0].clone();
    let mut batch5 = vec![DecisionInput {
        key: "end_b0".into(),
        target: next_targets[0].0.clone(),
        target_digest: next_targets[0].1,
        disposition: Disposition::Rejected,
        supersedes: Some(ended_b0.clone()),
    }];
    for (i, p) in third_targets.iter().enumerate() {
        batch5.push(DecisionInput {
            key: format!("add_c{i}"),
            target: p.0.clone(),
            target_digest: p.1,
            disposition: Disposition::Accepted,
            supersedes: None,
        });
    }
    let mut opts5 = Options::new(n("urn:principal:reviewer"));
    opts5.if_head = Some(ds.store().head_commit().seq);
    let reviewed5 = review(
        IdentityReviewInput {
            catalog: None,
            main: &ds,
            logical: &ds,
            request: Request {
                name: "people",
                policy: settings.matching_policies.get("people").unwrap(),
                settings: &settings,
                settings_bytes: &settings_bytes,
                version: 1,
                if_head: ds.store().head_commit().seq,
                candidates: MAX_EVIDENCE,
            },
            decisions: &batch5,
            options: &opts5,
            control: &Control::none(),
        },
        &mut |_, _| Some(Arc::new(GraphAccess::all())),
    )
    .unwrap();
    let rev5 = reviewed5.map_revision.clone().unwrap();
    let map_change5 = reviewed5.changed.map.as_ref().unwrap();
    assert_eq!(map_change5.number, 5);
    assert_eq!(map_change5.decisions_ended.len(), 1);
    assert_eq!(map_change5.decisions_added.len(), 3);
    let mut set_c = set_b.clone();
    assert!(set_c.remove(&ended_b0));
    set_c.extend(map_change5.decisions_added.iter().cloned());
    assert_eq!(set_c.len(), 5);

    let head5 = ds.store().snapshot();
    let mut state5 = State {
        reads: Reads::new(&prep, &head5),
        seen: None,
        claim_graphs: Vec::new(),
        superseded: BTreeSet::new(),
        withdrawn: BTreeSet::new(),
    };
    // Under cap 4, rev1..rev4 are admissible, and rev5's post-state of 5 must refuse.
    let mut retained5_fail = 0usize;
    let err5 = fold_previous_effective_bounded(
        &mut state5,
        &m,
        &rev5,
        &mut retained5_fail,
        RETAINED_BYTES,
        4,
        &Control::none(),
    )
    .unwrap_err();
    assert_eq!(err5.code(), "incomplete-evidence", "{err5}");
    assert!(err5.to_string().contains("4 records"), "{err5}");

    // Under cap 5, rev5 folds to the exact 5 effective decisions.
    let mut retained5_ok = 0usize;
    let folded5 = fold_previous_effective_bounded(
        &mut state5,
        &m,
        &rev5,
        &mut retained5_ok,
        RETAINED_BYTES,
        5,
        &Control::none(),
    )
    .unwrap();
    assert_eq!(folded5, set_c);

    // Under cap 2, rev3 already exceeds the cap before reaching rev4.
    let mut retained2 = 0usize;
    let err = fold_previous_effective_bounded(
        &mut state,
        &m,
        &rev4,
        &mut retained2,
        RETAINED_BYTES,
        2,
        &Control::none(),
    )
    .unwrap_err();
    assert_eq!(err.code(), "incomplete-evidence", "{err}");
    assert!(err.to_string().contains("2 records"), "{err}");
}

/// Scanning newly added boundary graphs with many unreviewed proposals streams over
/// physical IDs without growing `Reads.ids`, so multiple added graphs never exhaust
/// a small preparation reads cache (preventing spurious HTTP 507).
#[test]
fn added_boundary_graphs_do_not_exhaust_reads_cache() {
    let extras = ["urn:ev:extra-1", "urn:ev:extra-2", "urn:ev:extra-3"];
    let ds = Dataset::memory();
    let base_settings = |boundary: Vec<String>| Settings {
        enabled: true,
        source_records: vec!["urn:ev:sources".into()],
        proposals: vec!["urn:ev:claims".into()],
        decisions: vec!["urn:ev:decisions".into()],
        identity: vec![
            IDENTITY.into(),
            extras[0].into(),
            extras[1].into(),
            extras[2].into(),
            "urn:ev:maps".into(),
        ],
        projections: vec!["urn:ev:map".into()],
        matching_policies: [(
            "people".to_string(),
            MatchingPolicy {
                version: 1,
                boundary,
                decisions: "urn:ev:decisions".into(),
                maps: "urn:ev:maps".into(),
                output: "urn:ev:map".into(),
            },
        )]
        .into_iter()
        .collect(),
        ..Settings::default()
    };
    crate::evidence::configure(&ds, &base_settings(vec![IDENTITY.into()]), &Control::none())
        .unwrap();
    let ab = propose(&ds, IDENTITY, "ab", &["urn:a", "urn:b"]);
    decide(&ds, &ab, Disposition::Accepted, None);

    // Populate 3 extra identity graphs with 100 unreviewed proposals each (300 total).
    for (gi, g) in extras.iter().enumerate() {
        let mut o = ProposeOptions::new(n("urn:principal:matcher"));
        o.identity_graph = Some(n(g));
        let mut identities = Vec::with_capacity(100);
        for i in 0..100 {
            identities.push(IdentityInput {
                version: RecordVersion::V1,
                key: RecordKey::new(format!("p{i}")).unwrap(),
                occurrence_key: RecordKey::new(format!("g{gi}-{i}")).unwrap(),
                entities: vec![
                    n(&format!("urn:u:{gi}:{i}:a")),
                    n(&format!("urn:u:{gi}:{i}:b")),
                ],
                relation: IdentityRelation::PossibleMatch,
                preferred: None,
                attributed_author: n("urn:matcher"),
                method: Some(MethodRef {
                    method: n("urn:method"),
                    version: RecordKey::new("1").unwrap(),
                }),
            });
        }
        crate::evidence::propose(
            None,
            &ds,
            &ds,
            &EvidenceInput {
                identities,
                ..Default::default()
            },
            &o,
            &mut |_, _| Some(Arc::new(GraphAccess::all())),
            &Control::none(),
        )
        .unwrap();
    }
    // Add all 3 graphs to the boundary.
    crate::evidence::configure(
        &ds,
        &base_settings(vec![
            IDENTITY.into(),
            extras[0].into(),
            extras[1].into(),
            extras[2].into(),
        ]),
        &Control::none(),
    )
    .unwrap();

    // A tight 16 KiB preparation budget would overflow `Reads.ids` if each proposal
    // were cached, returning BudgetExceeded (HTTP 507); streaming physical IDs keeps
    // the map available.
    let res = resolve_with_reads_bytes(
        &ds,
        &ds,
        "people",
        &[n("urn:a")],
        Some(Arc::new(GraphAccess::all())),
        &Control::none(),
        16 * 1024,
    )
    .unwrap();
    assert_eq!(res.entities[0].representative, n("urn:a"));
    assert_eq!(res.entities[0].members, vec![n("urn:a"), n("urn:b")]);
}
