use super::*;
use std::sync::Arc;

#[test]
fn budget_identities_bounds_large_shared_cluster_across_reports() {
    let rep = NamedNode::new_unchecked("http://example.org/entity/m000");
    let members: Arc<[NamedNode]> = (0..500)
        .map(|i| NamedNode::new_unchecked(format!("http://example.org/entity/m{i:03}")))
        .collect::<Vec<_>>()
        .into();
    let mut doc = ResolutionDoc::new("people", 1);
    let mut report_ents = Vec::new();
    for i in 0..200 {
        let iri = format!("http://example.org/entity/m{i:03}");
        doc.entities.insert(
            iri.clone(),
            ResolvedDoc {
                representative: rep.clone(),
                members: Arc::clone(&members),
                complete: true,
                named: true,
            },
        );
        report_ents.push(iri);
    }
    // Three reports each referencing all 200 members of the same 500-member cluster
    // (800 identity copies total -> 400,000 raw member IRIs if unbounded).
    let reports = vec![report_ents.clone(), report_ents.clone(), report_ents];
    let cap = budget_identities(
        &doc,
        &reports,
        MAX_IDENTITY_MEMBER_ENTRIES,
        MAX_IDENTITY_BYTES,
    )
    .unwrap();
    assert!(cap < 500, "expected budget truncation, got cap={cap}");
    assert!(
        cap * 800 <= MAX_IDENTITY_MEMBER_ENTRIES,
        "cap {cap} exceeds aggregate member budget"
    );
    let item = identity_json(
        "http://example.org/entity/m001",
        &doc.entities["http://example.org/entity/m001"],
        cap,
    );
    assert_eq!(item["members"].as_array().unwrap().len(), cap);
    assert_eq!(item["membersComplete"], false);

    // If even bare entity -> representative entries exceed max_bytes, refuse with 422.
    let err = budget_identities(&doc, &reports, MAX_IDENTITY_MEMBER_ENTRIES, 1024).unwrap_err();
    assert_eq!(err.code.as_ref(), "incomplete-evidence");
    assert_eq!(err.status, 422);
}

#[test]
fn report_enumeration_scan_and_eligibility_plans_are_bounded() {
    const REPORTS: &str = "urn:x-sparkles:graphrag:reports";
    let gr = crate::graphrag::guard::gr;
    let (c_cls, lv, rep, stat, rp) = (
        gr("Community"),
        gr("level"),
        gr("report"),
        gr("status"),
        gr("reviewPolicy"),
    );
    let main_iri = "urn:ev:policy:main";

    let build_store = |count: usize| -> sparkles::store::Store {
        let store = sparkles::store::Store::in_memory(sparkles::store::StoreOptions::default());
        let prep =
            sparkles::access::Preparation::new(sparkles::task::Control::none(), 64 << 20).unwrap();
        store.activate_memory_configuration_history(&prep).unwrap();
        let mut trig = format!("<{REPORTS}> {{\n");
        for i in 0..count {
            trig.push_str(&format!(
                "  <urn:c:{i:04}> a <{c_cls}> ; <{lv}> 0 ; <{rep}> <urn:r:{i:04}> .\n  <urn:r:{i:04}> <{stat}> \"reviewed\" ; <{rp}> <{main_iri}> .\n"
            ));
        }
        trig.push_str("}\n");
        store
            .load(&[sparkles::io::Source::from_bytes(
                trig.into_bytes(),
                sparkles::io::RdfFormat::TriG,
                None,
            )])
            .unwrap();
        store
    };

    fn assert_streaming_no_joins(plan: &sparkles::sparql::CursorPlan) {
        assert!(
            !plan.materializes,
            "unexpected materialization at {}",
            plan.operator.operator
        );
        assert!(
            !plan.full_input_before_output,
            "unexpected blocking operator {}",
            plan.operator.operator
        );
        assert!(
            !matches!(
                plan.operator.operator.as_str(),
                "Distinct" | "HashJoin" | "MergeJoin" | "IndexJoin" | "CartesianProduct"
            ),
            "unexpected join/distinct operator {} in plan: {plan:?}",
            plan.operator.operator
        );
        for child in &plan.children {
            assert_streaming_no_joins(child);
        }
    }

    fn assert_index_anchor_no_growing_state(plan: &sparkles::sparql::CursorPlan) {
        assert!(
            !plan.growing_state,
            "unexpected growing state at {}",
            plan.operator.operator
        );
        for child in &plan.children {
            assert_index_anchor_no_growing_state(child);
        }
    }

    let scan_opts = report_cursor_opts();
    let q_opts = sparkles::sparql::QueryOptions {
        max_memory_bytes: Some(256 << 10),
        ..sparkles::sparql::QueryOptions::default()
    };
    let mut source_q_opts = q_opts.clone();
    source_q_opts.graphs = Some(Arc::new(sparkles::access::GraphAccess::all()));

    let small = build_store(50);
    let large = build_store(2_000);

    let open_cursor = |store: &sparkles::store::Store,
                       bound_source: bool,
                       sparql: &str|
     -> sparkles::sparql::QueryCursor {
        if bound_source {
            let prep =
                sparkles::access::Preparation::new(sparkles::task::Control::none(), 64 << 20)
                    .unwrap();
            let view = store
                .evidence_view(&sparkles::history::At::Head, &prep)
                .unwrap();
            sparkles::sparql::select_source_cursor(
                view.read_source(),
                store,
                sparql,
                &source_q_opts,
                &scan_opts,
            )
            .unwrap()
        } else {
            sparkles::sparql::select_cursor(store.snapshot(), sparql, &q_opts, &scan_opts).unwrap()
        }
    };

    for bound_source in [false, true] {
        for filter in [
            Filter {
                reviewed_only: false,
                review_policy_iri: Some(main_iri),
            },
            Filter {
                reviewed_only: false,
                review_policy_iri: None,
            },
            Filter {
                reviewed_only: true,
                review_policy_iri: None,
            },
        ] {
            let plans = candidate_anchor_plans(REPORTS, 0, filter).unwrap();
            for anchor in &plans {
                let run_anchor = |store: &sparkles::store::Store, expected: usize| -> u64 {
                    let mut seen: std::collections::HashSet<String> =
                        std::collections::HashSet::new();
                    let mut max_peak = 0u64;
                    let mut idx = 0;
                    while let Some(sparql) = anchor.scan_sparql(idx) {
                        let mut cursor = open_cursor(store, bound_source, sparql);
                        assert_streaming_no_joins(cursor.plan());
                        if matches!(anchor, AnchorPlan::Report { .. }) {
                            assert_index_anchor_no_growing_state(cursor.plan());
                        }
                        while let Some(batch) = cursor.next_batch().unwrap() {
                            for row in 0..batch.len() {
                                if let Some(owned) = batch.term(row, 0).unwrap()
                                    && let Term::NamedNode(n) = owned.as_term()
                                {
                                    assert!(
                                        seen.insert(n.as_str().to_string()),
                                        "duplicate row from single-predicate anchor scan: {n}"
                                    );
                                }
                            }
                        }
                        max_peak = max_peak.max(cursor.stats().mem_peak_bytes);
                        idx += 1;
                    }
                    assert_eq!(seen.len(), expected);
                    max_peak
                };

                let small_peak = run_anchor(&small, 50);
                let large_peak = run_anchor(&large, 2_000);
                assert!(
                    large_peak <= 64 << 10,
                    "anchor scan peak memory grew unexpectedly (bound_source={bound_source}): {large_peak} bytes (50-report peak: {small_peak})"
                );
                assert!(
                    large_peak <= small_peak.saturating_add(16 << 10),
                    "anchor scan peak memory should remain O(1) across 40x growth (bound_source={bound_source}): small={small_peak}, large={large_peak}"
                );
            }

            // Inspect grounded eligibility lookup plans on both snapshot and
            // bound-source routes (under tight 256 KiB memory and RejectMaterialization),
            // verifying O(1) memory across 50 vs 2,000 reports.
            let sample_reps: Vec<NamedNode> = (0..REPORT_BATCH)
                .map(|i| NamedNode::new_unchecked(format!("urn:r:{i:04}")))
                .collect();
            let sample_comms: Vec<NamedNode> = (0..REPORT_BATCH)
                .map(|i| NamedNode::new_unchecked(format!("urn:c:{i:04}")))
                .collect();

            for (name, sparql) in [
                (
                    "report_props",
                    build_report_props_lookup_sparql(REPORTS, &sample_reps[..PROP_LOOKUP_BATCH]),
                ),
                (
                    "report_communities",
                    build_report_communities_lookup_sparql(REPORTS, &sample_reps),
                ),
                (
                    "community_props",
                    build_community_props_lookup_sparql(
                        REPORTS,
                        &sample_comms[..PROP_LOOKUP_BATCH],
                    ),
                ),
                (
                    "community_reports",
                    build_community_reports_lookup_sparql(REPORTS, &sample_comms),
                ),
            ] {
                let run_elig = |store: &sparkles::store::Store| -> u64 {
                    let mut cursor = open_cursor(store, bound_source, &sparql);
                    assert_streaming_no_joins(cursor.plan());
                    let mut rows = 0usize;
                    while let Some(batch) = cursor.next_batch().unwrap() {
                        rows += batch.len();
                    }
                    assert!(
                        rows > 0,
                        "expected grounded eligibility query {name} to return rows"
                    );
                    cursor.stats().mem_peak_bytes
                };
                let small_elig_peak = run_elig(&small);
                let large_elig_peak = run_elig(&large);
                assert!(
                    large_elig_peak <= 200 << 10,
                    "grounded eligibility query {name} exceeded 200 KiB (bound_source={bound_source}): {large_elig_peak}"
                );
                assert!(
                    large_elig_peak <= small_elig_peak.saturating_add(16 << 10),
                    "grounded eligibility query {name} memory grew across 40x store growth (bound_source={bound_source}): small={small_elig_peak}, large={large_elig_peak}"
                );
            }
        }
    }

    // Contrast: the legacy multi-pattern `SELECT DISTINCT ?r` query retains growing
    // state (DISTINCT/join) on the same 2,000-report store.
    let old_sparql = format!(
        "SELECT DISTINCT ?r WHERE {{ GRAPH <{REPORTS}> {{ VALUES ?status {{ \"reviewed\" \"unreviewed\" \"stale\" }} ?c a <{c_cls}> ; <{lv}> ?l ; <{rep}> ?r . FILTER(?l = 0) ?r <{stat}> ?status ; <{rp}> <{main_iri}> . }} }}"
    );
    let old_cursor = sparkles::sparql::select_cursor(
        large.snapshot(),
        &old_sparql,
        &sparkles::sparql::QueryOptions::default(),
        &sparkles::sparql::CursorOptions {
            batch_rows: 16,
            batch_bytes: 256 << 10,
            fallback: sparkles::sparql::FallbackPolicy::AllowMaterialization,
        },
    )
    .unwrap();
    fn has_growing_distinct_or_join(plan: &sparkles::sparql::CursorPlan) -> bool {
        (plan.growing_state
            && matches!(
                plan.operator.operator.as_str(),
                "Distinct" | "HashJoin" | "MergeJoin"
            ))
            || plan.children.iter().any(has_growing_distinct_or_join)
    }
    assert!(
        has_growing_distinct_or_join(old_cursor.plan()),
        "expected legacy SELECT DISTINCT join to carry growing state: {:?}",
        old_cursor.plan()
    );
}

#[test]
fn report_enumeration_delivers_each_eligible_report_exactly_once() {
    const REPORTS: &str = "urn:x-sparkles:graphrag:reports";
    let gr = crate::graphrag::guard::gr;
    let (c_cls, lv, rep, stat, rp, edit_of) = (
        gr("Community"),
        gr("level"),
        gr("report"),
        gr("status"),
        gr("reviewPolicy"),
        gr("editOf"),
    );
    let main_iri = "urn:ev:policy:main";
    let other_iri = "urn:ev:policy:other";

    let st = crate::configure_builder(crate::state::AppStateBuilder::standalone(
        Default::default(),
        std::time::Duration::from_secs(30),
    ))
    .build_standalone();
    let ds = st.attach("enum", crate::state::DbType::Mem, None).unwrap();
    let prep =
        sparkles::access::Preparation::new(sparkles::task::Control::none(), 64 << 20).unwrap();
    ds.dataset
        .store()
        .activate_memory_configuration_history(&prep)
        .unwrap();

    let mut trig = format!("<{REPORTS}> {{\n");
    // Duplicate community links separated by > REPORT_BATCH (16) communities so they
    // land in different batches under the Level anchor.
    trig.push_str(&format!(
        "  <urn:c:0000-dup-a> a <{c_cls}> ; <{lv}> 0 ; <{rep}> <urn:r:dup-comm> .\n  <urn:c:zzzz-dup-b> a <{c_cls}> ; <{lv}> 0 ; <{rep}> <urn:r:dup-comm> .\n  <urn:r:dup-comm> <{stat}> \"reviewed\" ; <{rp}> <{main_iri}> .\n"
    ));
    // Report with multiple admitted statuses ("reviewed" and "stale").
    trig.push_str(&format!(
        "  <urn:c:0001-multi> a <{c_cls}> ; <{lv}> 0 ; <{rep}> <urn:r:multi-stat> .\n  <urn:r:multi-stat> <{stat}> \"reviewed\", \"stale\" ; <{rp}> <{main_iri}> .\n"
    ));
    // Community with duplicate equal-valued numeric level literals (xsd:integer + xsd:int).
    trig.push_str(&format!(
        "  <urn:c:0002-typed> a <{c_cls}> ; <{lv}> 0, \"0\"^^<http://www.w3.org/2001/XMLSchema#int> ; <{rep}> <urn:r:typed-lv> .\n  <urn:r:typed-lv> <{stat}> \"reviewed\" ; <{rp}> <{main_iri}> ; <{edit_of}> <urn:r:rev-000> .\n"
    ));
    // Language-tagged status literals: `"unreviewed"@en` must not act as a prior
    // admitted status on the `"reviewed"` scan, and `"reviewed"@en` alone must not
    // admit a report under any anchor family.
    trig.push_str(&format!(
        "  <urn:c:0003-lang-ok> a <{c_cls}> ; <{lv}> 0 ; <{rep}> <urn:r:lang-plus-plain> .\n  <urn:r:lang-plus-plain> <{stat}> \"unreviewed\"@en, \"reviewed\" ; <{rp}> <{main_iri}> .\n"
    ));
    trig.push_str(&format!(
        "  <urn:c:0004-lang-only> a <{c_cls}> ; <{lv}> 0 ; <{rep}> <urn:r:lang-only> .\n  <urn:r:lang-only> <{stat}> \"reviewed\"@en ; <{rp}> <{main_iri}> .\n"
    ));
    // 24 filler eligible level-0 communities so dup-a and dup-b span multiple batches.
    for i in 0..24 {
        trig.push_str(&format!(
            "  <urn:c:0010-fill-{i:02}> a <{c_cls}> ; <{lv}> 0 ; <{rep}> <urn:r:fill-{i:02}> .\n  <urn:r:fill-{i:02}> <{stat}> \"reviewed\" ; <{rp}> <{main_iri}> .\n"
        ));
    }
    // Excluded reports: other policy, rejected, failed, other level, and 120 retained
    // unlinked same-policy revisions (exceeding a 100-row budget).
    trig.push_str(&format!(
        "  <urn:c:other-p> a <{c_cls}> ; <{lv}> 0 ; <{rep}> <urn:r:other-p> .\n  <urn:r:other-p> <{stat}> \"reviewed\" ; <{rp}> <{other_iri}> .\n"
    ));
    trig.push_str(&format!(
        "  <urn:c:rej> a <{c_cls}> ; <{lv}> 0 ; <{rep}> <urn:r:rej> .\n  <urn:r:rej> <{stat}> \"rejected\" ; <{rp}> <{main_iri}> .\n"
    ));
    trig.push_str(&format!(
        "  <urn:c:fail> a <{c_cls}> ; <{lv}> 0 ; <{rep}> <urn:r:fail> .\n  <urn:r:fail> <{stat}> \"failed\" ; <{rp}> <{main_iri}> .\n"
    ));
    trig.push_str(&format!(
        "  <urn:c:lvl1> a <{c_cls}> ; <{lv}> 1 ; <{rep}> <urn:r:lvl1> .\n  <urn:r:lvl1> <{stat}> \"reviewed\" ; <{rp}> <{main_iri}> .\n"
    ));
    for i in 0..120 {
        trig.push_str(&format!(
            "  <urn:r:rev-{i:03}> <{stat}> \"reviewed\" ; <{rp}> <{main_iri}> .\n"
        ));
    }
    trig.push_str("}\n");
    ds.store
        .load(&[sparkles::io::Source::from_bytes(
            trig.into_bytes(),
            sparkles::io::RdfFormat::TriG,
            None,
        )])
        .unwrap();

    let mut expected_policied: Vec<String> = vec![
        "urn:r:dup-comm".into(),
        "urn:r:lang-plus-plain".into(),
        "urn:r:multi-stat".into(),
        "urn:r:typed-lv".into(),
    ];
    for i in 0..24 {
        expected_policied.push(format!("urn:r:fill-{i:02}"));
    }
    expected_policied.sort();

    let mut expected_unpolicied = expected_policied.clone();
    expected_unpolicied.push("urn:r:other-p".into());
    expected_unpolicied.sort();

    let cursor_opts = report_cursor_opts();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let opts_open = sparkles::sparql::QueryOptions {
        deadline: Some(deadline),
        ..sparkles::sparql::QueryOptions::default()
    };
    let opts_tight = sparkles::sparql::QueryOptions {
        max_rows: Some(100),
        deadline: Some(deadline),
        ..sparkles::sparql::QueryOptions::default()
    };
    let timed_prep = sparkles::access::Preparation::new(
        sparkles::task::Control {
            deadline: Some(deadline),
            ..sparkles::task::Control::none()
        },
        64 << 20,
    )
    .unwrap();

    for bound_source in [false, true] {
        let make_reader = |opts: sparkles::sparql::QueryOptions| -> Reader {
            if bound_source {
                let view = ds
                    .dataset
                    .store()
                    .evidence_view(&sparkles::history::At::Head, &timed_prep)
                    .unwrap();
                Reader::from_evidence(view, ds.dataset.clone(), opts, deadline, false)
            } else {
                Reader::from_snapshot(ds.store.snapshot(), opts, deadline, false)
            }
        };

        let r_open = make_reader(opts_open.clone());
        for (filter, expected) in [
            (
                Filter {
                    reviewed_only: false,
                    review_policy_iri: Some(main_iri),
                },
                &expected_policied,
            ),
            (
                Filter {
                    reviewed_only: false,
                    review_policy_iri: None,
                },
                &expected_unpolicied,
            ),
        ] {
            // Verify every single candidate anchor family individually delivers every
            // eligible report strictly once (no duplicates, no excluded reports).
            for anchor in candidate_anchor_plans(REPORTS, 0, filter).unwrap() {
                let mut delivered: Vec<String> = Vec::new();
                enumerate_eligible_reports(
                    &r_open,
                    REPORTS,
                    0,
                    filter,
                    &anchor,
                    &cursor_opts,
                    &mut |batch| {
                        delivered.extend(batch.iter().map(|n| n.as_str().to_string()));
                        Ok(())
                    },
                )
                .unwrap();
                assert_eq!(
                    delivered.len(),
                    expected.len(),
                    "duplicate or missing report delivery (bound_source={bound_source}): {delivered:?}"
                );
                delivered.sort();
                assert_eq!(&delivered, expected);
            }

            // Under `max_rows = 100` (< 120 retained revisions), narrowest-anchor
            // selection eliminates the broader Policy/Status scans and succeeds via
            // the Level anchor with exact single delivery.
            let r_tight = make_reader(opts_tight.clone());
            let winner = select_narrowest_anchor(
                &r_tight,
                candidate_anchor_plans(REPORTS, 0, filter).unwrap(),
                &cursor_opts,
            )
            .unwrap()
            .expect("expected non-empty winning anchor");
            assert!(matches!(winner, AnchorPlan::Level { .. }));
            let mut delivered: Vec<String> = Vec::new();
            enumerate_eligible_reports(
                &r_tight,
                REPORTS,
                0,
                filter,
                &winner,
                &cursor_opts,
                &mut |batch| {
                    delivered.extend(batch.iter().map(|n| n.as_str().to_string()));
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(delivered.len(), expected.len());
            delivered.sort();
            assert_eq!(&delivered, expected);
        }
    }
}

#[test]
fn select_narrowest_anchor_eliminates_budget_failing_earlier_racer() {
    const REPORTS: &str = "urn:x-sparkles:graphrag:reports";
    let gr = crate::graphrag::guard::gr;
    let (c_cls, lv, mem, rep, stat, rp, cites_rep) = (
        gr("Community"),
        gr("level"),
        gr("member"),
        gr("report"),
        gr("status"),
        gr("reviewPolicy"),
        gr("citesReport"),
    );
    let main_iri = "urn:ev:policy:main";
    let other_iri = "urn:ev:policy:other";

    let st = crate::configure_builder(crate::state::AppStateBuilder::standalone(
        Default::default(),
        std::time::Duration::from_secs(30),
    ))
    .build_standalone();
    let ds = st.attach("race", crate::state::DbType::Mem, None).unwrap();
    let prep =
        sparkles::access::Preparation::new(sparkles::task::Control::none(), 64 << 20).unwrap();
    ds.dataset
        .store()
        .activate_memory_configuration_history(&prep)
        .unwrap();

    // 120 level-0 communities (100 under `main`, 20 under `other`, all `"reviewed"`):
    // under `max_rows = 100` with `REPORT_BATCH = 16`, Turn 7 causes Racer 0 (`Level`,
    // 120 rows) and Racer 2 (`Status`, 120 rows) to exceed `max_rows` and be
    // eliminated while Racer 1 (`Policy`, 100 rows) returns rows 97..=100 and needs
    // Turn 8 to hit EOF. Attach > 100 `gr:member` and `gr:citesReport` triples to
    // verify predicate-pinned lookups stay within the same 100-row cap.
    let mut trig = format!("<{REPORTS}> {{\n");
    let mut expected: Vec<String> = Vec::with_capacity(100);
    for i in 0..100 {
        trig.push_str(&format!(
            "  <urn:c:main-{i:03}> a <{c_cls}> ; <{lv}> 0 ; <{rep}> <urn:r:main-{i:03}> .\n  <urn:r:main-{i:03}> <{stat}> \"reviewed\" ; <{rp}> <{main_iri}> .\n"
        ));
        expected.push(format!("urn:r:main-{i:03}"));
    }
    for i in 0..150 {
        trig.push_str(&format!(
            "  <urn:c:main-000> <{mem}> <urn:ent:m-{i:03}> .\n  <urn:r:main-000> <{cites_rep}> <urn:r:cited-{i:03}> .\n"
        ));
    }
    for i in 0..20 {
        trig.push_str(&format!(
            "  <urn:c:other-{i:03}> a <{c_cls}> ; <{lv}> 0 ; <{rep}> <urn:r:other-{i:03}> .\n  <urn:r:other-{i:03}> <{stat}> \"reviewed\" ; <{rp}> <{other_iri}> .\n"
        ));
    }
    trig.push_str("}\n");
    ds.store
        .load(&[sparkles::io::Source::from_bytes(
            trig.into_bytes(),
            sparkles::io::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    expected.sort();

    let filter = Filter {
        reviewed_only: false,
        review_policy_iri: Some(main_iri),
    };
    let cursor_opts = report_cursor_opts();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let opts_100 = sparkles::sparql::QueryOptions {
        max_rows: Some(100),
        deadline: Some(deadline),
        ..sparkles::sparql::QueryOptions::default()
    };
    let opts_50 = sparkles::sparql::QueryOptions {
        max_rows: Some(50),
        deadline: Some(deadline),
        ..sparkles::sparql::QueryOptions::default()
    };
    let timed_prep = sparkles::access::Preparation::new(
        sparkles::task::Control {
            deadline: Some(deadline),
            ..sparkles::task::Control::none()
        },
        64 << 20,
    )
    .unwrap();

    for bound_source in [false, true] {
        let make_reader = |opts: sparkles::sparql::QueryOptions| -> Reader {
            if bound_source {
                let view = ds
                    .dataset
                    .store()
                    .evidence_view(&sparkles::history::At::Head, &timed_prep)
                    .unwrap();
                Reader::from_evidence(view, ds.dataset.clone(), opts, deadline, false)
            } else {
                Reader::from_snapshot(ds.store.snapshot(), opts, deadline, false)
            }
        };

        let r_100 = make_reader(opts_100.clone());
        let winner = select_narrowest_anchor(
            &r_100,
            candidate_anchor_plans(REPORTS, 0, filter).unwrap(),
            &cursor_opts,
        )
        .unwrap()
        .expect("expected policy anchor to survive elimination of Level and Status");
        assert!(
            matches!(
                &winner,
                AnchorPlan::Report { scans } if scans.len() == 1 && scans[0].status_scan.is_none()
            ),
            "expected Policy anchor to win after Level elimination (bound_source={bound_source})"
        );

        let mut delivered: Vec<String> = Vec::new();
        enumerate_eligible_reports(
            &r_100,
            REPORTS,
            0,
            filter,
            &winner,
            &cursor_opts,
            &mut |batch| {
                delivered.extend(batch.iter().map(|n| n.as_str().to_string()));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(delivered.len(), expected.len());
        delivered.sort();
        assert_eq!(&delivered, &expected);

        // When every candidate exceeds `max_rows`, the race returns a row-budget error.
        let r_50 = make_reader(opts_50.clone());
        let err = match select_narrowest_anchor(
            &r_50,
            candidate_anchor_plans(REPORTS, 0, filter).unwrap(),
            &cursor_opts,
        ) {
            Err(e) => e,
            Ok(_) => panic!("expected row-budget error when all racers exceed max_rows=50"),
        };
        assert!(is_row_budget_error(&err), "unexpected error: {err:?}");
    }
}
