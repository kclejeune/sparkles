use super::*;
use crate::access::GuardDecision;
use crate::access::triples::{Caller, Protection};
use crate::store::{Store, StoreOptions};
use std::collections::BTreeMap;

#[test]
fn valid_time_selection_rejects_reversed_or_zero_length_intervals() {
    assert!(ValidTimeSelection::Any.validate().is_ok());
    assert!(
        ValidTimeSelection::At { instant_ms: 100 }
            .validate()
            .is_ok()
    );
    assert!(
        ValidTimeSelection::Between {
            start_ms: 100,
            end_ms: 200
        }
        .validate()
        .is_ok()
    );
    let zero = ValidTimeSelection::Between {
        start_ms: 100,
        end_ms: 100,
    }
    .validate()
    .unwrap_err();
    assert!(zero.to_string().contains("temporal-selector-invalid"));
    let rev = ValidTimeSelection::Between {
        start_ms: 200,
        end_ms: 100,
    }
    .validate()
    .unwrap_err();
    assert!(rev.to_string().contains("temporal-selector-invalid"));
}

#[test]
fn verdict_policy_never_silently_treats_unknown_as_outside() {
    assert!(
        TemporalVerdict::Outside.matches(VerdictPolicy::OutsideOnly {
            include_unknown: false
        })
    );
    assert!(
        !TemporalVerdict::Unknown.matches(VerdictPolicy::OutsideOnly {
            include_unknown: false
        })
    );
    assert!(
        TemporalVerdict::Unknown.matches(VerdictPolicy::OutsideOnly {
            include_unknown: true
        })
    );
    assert!(TemporalVerdict::Definite.matches(VerdictPolicy::DefiniteOnly));
    assert!(!TemporalVerdict::Possible.matches(VerdictPolicy::DefiniteOnly));
    assert!(TemporalVerdict::Possible.matches(VerdictPolicy::DefiniteOrPossible));
    assert!(TemporalVerdict::Unknown.matches(VerdictPolicy::IncludeUnknown));
}

#[test]
fn bitemporal_first_available_cutoff_never_exceeds_commit_time() {
    let sel = BitemporalSelection {
        max_first_available_ms: Some(5_000),
        ..Default::default()
    };
    assert_eq!(sel.effective_first_available_cutoff(2_000), 2_000);
    assert!(sel.admits_first_available(2_000, 2_000));
    assert!(!sel.admits_first_available(2_001, 2_000));

    let tighter = BitemporalSelection {
        max_first_available_ms: Some(1_000),
        ..Default::default()
    };
    assert_eq!(tighter.effective_first_available_cutoff(2_000), 1_000);
    assert!(tighter.admits_first_available(1_000, 2_000));
    assert!(!tighter.admits_first_available(1_500, 2_000));
}

#[test]
fn parse_rfc3339_ms_validates_calendar_offsets_leap_seconds_and_precision() {
    // Valid UTC, offsets, leap-year Feb 29, and exact millisecond/trailing-zero fractions.
    let base = parse_rfc3339_ms("2026-01-01T00:00:00Z").unwrap();
    assert_eq!(parse_rfc3339_ms("2026-01-01t00:00:00z"), Some(base));
    assert_eq!(parse_rfc3339_ms("2026-01-01T02:00:00+02:00"), Some(base));
    assert_eq!(parse_rfc3339_ms("2025-12-31T22:00:00-02:00"), Some(base));
    assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00.5Z"), Some(base + 500));
    assert_eq!(
        parse_rfc3339_ms("2026-01-01T00:00:00.123000Z"),
        Some(base + 123)
    );
    assert!(parse_rfc3339_ms("2024-02-29T12:00:00Z").is_some());
    assert!(parse_rfc3339_ms("2000-02-29T12:00:00Z").is_some());

    // Invalid calendar dates.
    assert_eq!(parse_rfc3339_ms("2026-02-30T00:00:00Z"), None);
    assert_eq!(parse_rfc3339_ms("2023-02-29T00:00:00Z"), None);
    assert_eq!(parse_rfc3339_ms("1900-02-29T00:00:00Z"), None);
    assert_eq!(parse_rfc3339_ms("2026-04-31T00:00:00Z"), None);
    assert_eq!(parse_rfc3339_ms("2026-00-10T00:00:00Z"), None);
    assert_eq!(parse_rfc3339_ms("2026-13-10T00:00:00Z"), None);

    // Leap seconds are explicitly rejected rather than rolled forward.
    assert_eq!(parse_rfc3339_ms("2016-12-31T23:59:60Z"), None);

    // Invalid offsets and URL-decoded space in place of `+` or `T`.
    assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00+24:00"), None);
    assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00+01:60"), None);
    assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00 02:00"), None);
    assert_eq!(parse_rfc3339_ms("2026-01-01 00:00:00Z"), None);
    assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00"), None);

    // Non-zero sub-millisecond precision is rejected instead of rounded.
    assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00.0001Z"), None);
    assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00.1234Z"), None);
    assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00.Z"), None);
}

#[test]
fn active_grants_enforces_operation_kind_target_identity_and_epoch_fence() {
    let ds_a = Uuid::new_v4();
    let br_a = Uuid::new_v4();
    let ds_b = Uuid::new_v4();

    // Read-only grants over all readable graphs never expose write access.
    let ro = ActiveGrants::read_only(
        Some("user:reader".into()),
        Arc::new(GraphAccess::all()),
        None,
        None,
    )
    .bound_to(ds_a, br_a);
    assert_eq!(ro.operation, GrantOperation::ReadOnly);
    assert_eq!(ro.access.write, Graphs::none());
    assert!(!ro.access.writable_iri("http://ex/g"));
    assert!(matches!(
        ro.check_write_operation(),
        Err(Error::NotPermitted(_))
    ));
    assert!(ro.check_target(ds_a, br_a).is_ok());
    assert!(matches!(
        ro.check_target(ds_b, br_a),
        Err(Error::NotPermitted(_))
    ));

    // Epoch drift detection.
    let registry = AuthorityRegistry::default();
    let grants = ActiveGrants::read_write(
        Some("user:alice".into()),
        Arc::new(GraphAccess::all()),
        Some(registry.generation()),
        Some(1 << 20),
    );
    assert!(grants.requires_authority_fence());
    assert_eq!(grants.verify_epoch(&registry).unwrap(), Some(0));
    let hold = grants.begin_authorized_hold(&registry).unwrap().unwrap();
    assert_eq!(hold.generation(), 0);
    drop(hold);

    drop(registry.begin_update());
    assert!(matches!(
        grants.verify_epoch(&registry),
        Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
    ));
    assert!(matches!(
        grants.begin_authorized_hold(&registry),
        Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
    ));

    let odd = ActiveGrants::read_write(None, Arc::new(GraphAccess::all()), Some(1), None);
    assert!(matches!(
        odd.verify_epoch(&registry),
        Err(Error::Managed(m)) if m.kind == ManagedErrorKind::AuthorityChanged
    ));
}

#[test]
fn active_grants_controlled_preparation_never_falls_back_for_unsupported_guard() {
    struct Uncontrolled;
    impl GuardDecision for Uncontrolled {
        fn exempt(&self, _snap: &Arc<Snapshot>) -> Vec<String> {
            vec!["urn:x-guarded:a".into()]
        }
    }
    let store = Store::in_memory(StoreOptions::default());
    let access = Arc::new(GraphAccess::graphs(
        Graphs::All.guarded_by(
            "urn:x-guarded:*",
            super::super::Decider(Arc::new(Uncontrolled)),
        ),
        Graphs::none(),
    ));
    let grants = ActiveGrants::read_only(None, access, None, Some(1 << 20));
    let prep = Preparation::new(crate::task::Control::none(), 1 << 20).unwrap();
    let err = match grants.prepare_controlled(&store.snapshot(), &prep) {
        Ok(_) => panic!("uncontrolled guard provider must fail closed"),
        Err(e) => e,
    };
    assert!(matches!(err, Error::Unsupported(_)));
}

#[test]
fn compose_graph_access_preserves_narrower_graphs_and_triple_protections() {
    let prot_a = Arc::new(Protection {
        name: "secret".into(),
        predicates: Some(vec!["http://ex/secret".into()]),
        classes: None,
        subclasses: false,
        graphs: None,
        pattern: None,
        prefixes: BTreeMap::new(),
        hide_inferences: true,
    });
    let restricted = GraphAccess::with_triples(
        Graphs::Only(GraphRule::new(["http://ex/a/*"], &[])),
        Graphs::Only(GraphRule::new(["http://ex/a/1"], &[])),
        TripleRules {
            rules: vec![Rule {
                protection: prot_a.clone(),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller {
                user: Some("alice".into()),
                roles: vec![],
                groups: vec![],
            },
            limits: Limits::default(),
        },
    );
    let broad = GraphAccess::all();
    let composed = compose_graph_access(&restricted, &broad).unwrap();
    assert!(composed.readable(Some(&oxrdf::Term::NamedNode(
        oxrdf::NamedNode::new_unchecked("http://ex/a/1")
    ))));
    assert!(!composed.readable(Some(&oxrdf::Term::NamedNode(
        oxrdf::NamedNode::new_unchecked("http://ex/b/1")
    ))));
    assert!(composed.writable_iri("http://ex/a/1"));
    assert!(!composed.writable_iri("http://ex/a/2"));
    assert!(composed.triples.is_some());

    // Different callers fail closed.
    let other_caller = GraphAccess::with_triples(
        Graphs::All,
        Graphs::All,
        TripleRules {
            rules: vec![Rule {
                protection: prot_a,
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller {
                user: Some("bob".into()),
                roles: vec![],
                groups: vec![],
            },
            limits: Limits::default(),
        },
    );
    assert!(matches!(
        compose_graph_access(&restricted, &other_caller),
        Err(Error::Unsupported(_))
    ));

    // Duplicate protections on the right (and left) must intersect every lift set
    // rather than discarding later rules sharing the same protection.
    let g1 = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("http://ex/g1"));
    let g2 = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("http://ex/g2"));
    let g3 = oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("http://ex/g3"));
    let shared_prot = Arc::new(Protection {
        name: "secret-p".into(),
        predicates: Some(vec!["http://ex/secret".into()]),
        classes: None,
        subclasses: false,
        graphs: None,
        pattern: None,
        prefixes: std::collections::BTreeMap::new(),
        hide_inferences: false,
    });
    let caller = Caller {
        user: Some("alice".into()),
        roles: vec![],
        groups: vec![],
    };
    let left_dup = GraphAccess::with_triples(
        Graphs::All,
        Graphs::All,
        TripleRules {
            rules: vec![Rule {
                protection: shared_prot.clone(),
                read: Graphs::Only(GraphRule::new(["http://ex/g1", "http://ex/g2"], &[])),
                write: Graphs::Only(GraphRule::new(["http://ex/g1", "http://ex/g2"], &[])),
            }],
            caller: caller.clone(),
            limits: Limits::default(),
        },
    );
    let right_dup = GraphAccess::with_triples(
        Graphs::All,
        Graphs::All,
        TripleRules {
            rules: vec![
                // First right rule lifts g1 and g2.
                Rule {
                    protection: shared_prot.clone(),
                    read: Graphs::Only(GraphRule::new(["http://ex/g1", "http://ex/g2"], &[])),
                    write: Graphs::Only(GraphRule::new(["http://ex/g1", "http://ex/g2"], &[])),
                },
                // Second right rule with the same protection lifts only g2 (denying g1).
                Rule {
                    protection: shared_prot.clone(),
                    read: Graphs::Only(GraphRule::new(["http://ex/g2", "http://ex/g3"], &[])),
                    write: Graphs::Only(GraphRule::new(["http://ex/g2", "http://ex/g3"], &[])),
                },
            ],
            caller,
            limits: Limits::default(),
        },
    );
    let composed_dup = compose_graph_access(&left_dup, &right_dup).unwrap();
    let rules = composed_dup.triples.as_ref().expect("triple rules kept");
    assert!(
        rules.hides_quad("http://ex/secret", Some(&g1)),
        "g1 must remain hidden because right's second duplicate rule does not lift it"
    );
    assert!(
        !rules.hides_quad("http://ex/secret", Some(&g2)),
        "g2 is lifted by every rule on both sides"
    );
    assert!(
        rules.hides_quad("http://ex/secret", Some(&g3)),
        "g3 is not lifted by the left rule"
    );
    // Check write enforcement directly through WriteCheck.
    let store = Store::in_memory(crate::store::StoreOptions::default());
    let snap = store.snapshot();
    let mut guard = crate::access::triples::WriteCheck::new(rules, snap)
        .unwrap()
        .expect("write check");
    let undef = [
        crate::id::Id::UNDEF,
        crate::id::Id::UNDEF,
        crate::id::Id::UNDEF,
        crate::id::Id::UNDEF,
    ];
    assert!(
        matches!(
            guard.check(undef, "http://ex/secret", Some(&g1)),
            Err(Error::NotPermitted(_))
        ),
        "write in g1 must be denied by composed duplicate right rules"
    );
    assert!(
        guard.check(undef, "http://ex/secret", Some(&g2)).is_ok(),
        "write in g2 must be allowed because every rule lifts g2"
    );
    assert!(
        matches!(
            guard.check(undef, "http://ex/secret", Some(&g3)),
            Err(Error::NotPermitted(_))
        ),
        "write in g3 must be denied because left does not lift g3"
    );
}

#[test]
fn completeness_status_retains_both_fallbacks_and_partials() {
    let mut status = CompletenessStatus::complete();
    assert!(status.is_complete());
    status.add_fallback(
        FallbackKind::UnactivatedEvidenceProfile,
        "unactivated store",
    );
    status.add_fallback(
        FallbackKind::LegacyReviewedOnlyHideInferred,
        "legacy reviewedOnly",
    );
    status.add_partial(
        PartialReason::MembersTruncated,
        Some("cluster cap reached".into()),
    );
    assert!(!status.is_complete());
    assert!(status.is_fallback());
    assert!(status.is_partial());
    assert!(status.has_fallback(FallbackKind::UnactivatedEvidenceProfile));
    assert!(status.has_fallback(FallbackKind::LegacyReviewedOnlyHideInferred));
    assert!(status.has_partial(PartialReason::MembersTruncated));
    assert_eq!(status.fallbacks.len(), 2);
    assert_eq!(status.partials.len(), 1);
}

#[test]
fn narrow_graphs_intersects_exact_and_subsumed_patterns_and_refuses_disjoint_wildcards() {
    let broad = Graphs::Only(GraphRule::new(["http://ex/*", "default"], &[]));
    let sub = Graphs::Only(GraphRule::new(["http://ex/a/*", "http://other/1"], &[]));
    let narrowed = intersect_graphs(&broad, &sub).unwrap();
    assert!(narrowed.allows_iri("http://ex/a/1"));
    assert!(!narrowed.allows_iri("http://ex/b/1"));
    assert!(!narrowed.allows_iri("http://other/1"));
    assert!(!narrowed.default_graph());

    let left = Graphs::Only(GraphRule::new(["http://ex/*"], &[]));
    let right = Graphs::Only(GraphRule::new(["*/public"], &[]));
    assert!(matches!(
        intersect_graphs(&left, &right),
        Err(Error::Unsupported(_))
    ));
}

fn dt(s: &str) -> Literal {
    Literal::new_typed_literal(s, xsd::DATE_TIME)
}

fn ms(s: &str) -> i64 {
    parse_rfc3339_ms(s).expect("rfc3339")
}

fn normalized() -> crate::evidence::NormalizationInput {
    crate::evidence::NormalizationInput {
        status: NormalizationStatus::Normalized,
        method: oxrdf::NamedNode::new_unchecked("https://example.org/norm"),
        method_version: "1".into(),
        calendar: oxrdf::NamedNode::new_unchecked(VT_GREGORIAN),
        timezone_policy: None,
        tzdb_version: None,
        fold_choice: None,
    }
}

fn known(earliest: &str, latest: &str) -> BoundaryInput {
    BoundaryInput::Known {
        earliest: dt(earliest),
        latest: dt(latest),
        precision: oxrdf::NamedNode::new_unchecked("urn:x-sparkles:valid-time:Second"),
        source_value: earliest.into(),
    }
}

#[test]
fn evaluate_validity_enforces_c27_a1_through_a6() {
    let exact = ValidityInput {
        start: known("2026-01-01T02:00:00+02:00", "2026-01-01T02:00:00+02:00"),
        end: known("2026-02-01T00:00:00Z", "2026-02-01T00:00:00Z"),
        normalization: normalized(),
    };
    assert_eq!(
        evaluate_validity(Some(&exact), &ValidTimeSelection::Any).unwrap(),
        None
    );
    assert_eq!(
        evaluate_validity(
            Some(&exact),
            &ValidTimeSelection::At {
                instant_ms: ms("2026-01-01T00:00:00Z")
            }
        )
        .unwrap(),
        Some(TemporalVerdict::Definite)
    );
    assert_eq!(
        evaluate_validity(
            Some(&exact),
            &ValidTimeSelection::At {
                instant_ms: ms("2026-02-01T00:00:00Z")
            }
        )
        .unwrap(),
        Some(TemporalVerdict::Outside)
    );
    assert_eq!(
        evaluate_validity(
            Some(&exact),
            &ValidTimeSelection::Between {
                start_ms: ms("2026-02-01T00:00:00Z"),
                end_ms: ms("2026-03-01T00:00:00Z")
            }
        )
        .unwrap(),
        Some(TemporalVerdict::Outside)
    );

    let uncertain = ValidityInput {
        start: known("2026-01-01T00:00:00Z", "2026-01-10T00:00:00Z"),
        end: known("2026-02-01T00:00:00Z", "2026-02-10T00:00:00Z"),
        normalization: normalized(),
    };
    assert_eq!(
        evaluate_validity(
            Some(&uncertain),
            &ValidTimeSelection::At {
                instant_ms: ms("2026-01-05T00:00:00Z")
            }
        )
        .unwrap(),
        Some(TemporalVerdict::Possible)
    );
    assert_eq!(
        evaluate_validity(
            Some(&uncertain),
            &ValidTimeSelection::At {
                instant_ms: ms("2026-01-15T00:00:00Z")
            }
        )
        .unwrap(),
        Some(TemporalVerdict::Definite)
    );
    assert_eq!(
        evaluate_validity(
            Some(&uncertain),
            &ValidTimeSelection::At {
                instant_ms: ms("2025-12-31T23:59:59Z")
            }
        )
        .unwrap(),
        Some(TemporalVerdict::Outside)
    );

    let unknown_end = ValidityInput {
        start: known("2026-01-01T00:00:00Z", "2026-01-01T00:00:00Z"),
        end: BoundaryInput::Unknown { source_value: None },
        normalization: normalized(),
    };
    assert_eq!(
        evaluate_validity(
            Some(&unknown_end),
            &ValidTimeSelection::At {
                instant_ms: ms("2025-12-31T00:00:00Z")
            }
        )
        .unwrap(),
        Some(TemporalVerdict::Outside)
    );
    assert_eq!(
        evaluate_validity(
            Some(&unknown_end),
            &ValidTimeSelection::At {
                instant_ms: ms("2026-01-15T00:00:00Z")
            }
        )
        .unwrap(),
        Some(TemporalVerdict::Unknown)
    );

    let unbounded_start = ValidityInput {
        start: BoundaryInput::Unbounded { source_value: None },
        end: known("2026-02-01T00:00:00Z", "2026-02-01T00:00:00Z"),
        normalization: normalized(),
    };
    assert_eq!(
        evaluate_validity(
            Some(&unbounded_start),
            &ValidTimeSelection::At {
                instant_ms: ms("2020-01-01T00:00:00Z")
            }
        )
        .unwrap(),
        Some(TemporalVerdict::Definite)
    );

    let mut unsupported_cal = exact.clone();
    unsupported_cal.normalization.status = NormalizationStatus::UnsupportedCalendar;
    assert_eq!(
        evaluate_validity(
            Some(&unsupported_cal),
            &ValidTimeSelection::At {
                instant_ms: ms("2026-01-15T00:00:00Z")
            }
        )
        .unwrap(),
        Some(TemporalVerdict::Unknown)
    );
    assert_eq!(
        evaluate_validity(
            None,
            &ValidTimeSelection::At {
                instant_ms: ms("2026-01-15T00:00:00Z")
            }
        )
        .unwrap(),
        Some(TemporalVerdict::Unknown)
    );
}
