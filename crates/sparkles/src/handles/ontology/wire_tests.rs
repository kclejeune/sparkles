use super::*;
use std::fmt::Write as _;

fn large_subclass_dataset(n: usize) -> Dataset {
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
             @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
             ex:Root a owl:Class .\n",
    );
    for i in 0..n {
        let _ = writeln!(ttl, "ex:C{i} a owl:Class ; rdfs:subClassOf ex:Root .");
    }
    let ds = Dataset::memory();
    ds.load_str(&ttl, oxrdfio::RdfFormat::Turtle).unwrap();
    ds
}

#[test]
fn axiom_page_stops_mid_scan_when_cancelled() {
    let ds = large_subclass_dataset(800);
    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    let o = ds.ontology().open(&req, &opts).unwrap();
    assert!(o.ontology.axioms.len() >= 1000);
    let q = AxiomQuery {
        limit: 1,
        ..Default::default()
    };

    let mut full_polls = 0usize;
    let full = axiom_page_with_poll(&o, &q, &opts, || {
        full_polls += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(full.items.len(), 1);
    assert!(
        full_polls >= 4,
        "expected >= 4 poll windows, got {full_polls}"
    );

    let mut stopped_polls = 0usize;
    let Err(err) = axiom_page_with_poll(&o, &q, &opts, || {
        stopped_polls += 1;
        if stopped_polls == 2 {
            return Err(Error::Cancelled);
        }
        Ok(())
    }) else {
        panic!("mid-scan cancellation must stop axiom_page");
    };
    assert!(matches!(err, Error::Cancelled), "got {err:?}");
    assert_eq!(stopped_polls, 2);
    assert!(stopped_polls < full_polls);
}

#[test]
fn entity_body_stops_mid_structural_scan_and_render_when_cancelled() {
    let ds = large_subclass_dataset(800);
    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    let o = ds.ontology().open(&req, &opts).unwrap();
    let axiom_count = o.ontology.axioms.len();
    assert!(axiom_count >= 1000);
    let r = renderer(&ds);
    let q = EntityQuery {
        iri: "http://ex.org/Root".to_string(),
        kind: Some(EntityKind::Class),
        assertions: false,
        limit: 1,
    };

    let mut full_structural_polls = 0usize;
    let mut full_render_polls = 0usize;
    let body = entity_body_with_poll("t", &o, &req, &r, &q, &opts, |phase| {
        match phase {
            EntityBodyPhase::StructuralScan => full_structural_polls += 1,
            EntityBodyPhase::Render => full_render_polls += 1,
            EntityBodyPhase::AnnotationsScan
            | EntityBodyPhase::OperandScan
            | EntityBodyPhase::AssertionPrepass => {}
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(body["class"]["subClasses"].as_array().unwrap().len(), 800);
    assert!(
        full_structural_polls >= 5,
        "expected >= 5 structural-scan polls, got {full_structural_polls}"
    );
    assert!(
        full_render_polls >= 4,
        "expected >= 4 render polls, got {full_render_polls}"
    );

    // Cancel strictly inside the Class structural scan (3rd structural poll = idx 256,
    // after 1 pre-kind poll and 1 idx==0 poll), before rendering starts.
    let mut structural_polls = 0usize;
    let mut render_polls = 0usize;
    let err = entity_body_with_poll("t", &o, &req, &r, &q, &opts, |phase| {
        match phase {
            EntityBodyPhase::StructuralScan => {
                structural_polls += 1;
                if structural_polls == 3 {
                    return Err(Error::Cancelled);
                }
            }
            EntityBodyPhase::Render => render_polls += 1,
            EntityBodyPhase::AnnotationsScan
            | EntityBodyPhase::OperandScan
            | EntityBodyPhase::AssertionPrepass => {}
        }
        Ok(())
    })
    .expect_err("mid-structural-scan cancellation must stop entity_body");
    assert!(matches!(err, Error::Cancelled), "got {err:?}");
    assert_eq!(structural_polls, 3);
    assert!(structural_polls < full_structural_polls);
    assert_eq!(render_polls, 0, "must stop before rendering starts");

    // Cancel strictly inside the subClasses render loop (2nd render poll = idx 256),
    // after the full structural scan completes.
    let mut structural_polls = 0usize;
    let mut render_polls = 0usize;
    let err = entity_body_with_poll("t", &o, &req, &r, &q, &opts, |phase| {
        match phase {
            EntityBodyPhase::StructuralScan => structural_polls += 1,
            EntityBodyPhase::Render => {
                render_polls += 1;
                if render_polls == 2 {
                    return Err(Error::Cancelled);
                }
            }
            EntityBodyPhase::AnnotationsScan
            | EntityBodyPhase::OperandScan
            | EntityBodyPhase::AssertionPrepass => {}
        }
        Ok(())
    })
    .expect_err("mid-render cancellation must stop entity_body");
    assert!(matches!(err, Error::Cancelled), "got {err:?}");
    assert_eq!(structural_polls, full_structural_polls);
    assert_eq!(render_polls, 2);
    assert!(render_polls < full_render_polls);
}

#[test]
fn entity_body_stops_mid_wide_disjoint_operand_scan_when_cancelled() {
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
             @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
             ex:Target a owl:Class .\n\
             [] a owl:AllDisjointClasses ; owl:members ( ",
    );
    for _ in 0..800 {
        ttl.push_str("ex:Target ");
    }
    ttl.push_str(") .\n");
    let ds = Dataset::memory();
    ds.load_str(&ttl, oxrdfio::RdfFormat::Turtle).unwrap();
    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    let o = ds.ontology().open(&req, &opts).unwrap();
    assert_eq!(
        o.ontology.axioms.len(),
        2,
        "expected declaration + single wide AllDisjointClasses axiom"
    );
    let r = renderer(&ds);
    let q = EntityQuery {
        iri: "http://ex.org/Target".to_string(),
        kind: Some(EntityKind::Class),
        assertions: false,
        limit: 1,
    };

    let mut full_operand_polls = 0usize;
    let body = entity_body_with_poll("t", &o, &req, &r, &q, &opts, |phase| {
        if phase == EntityBodyPhase::OperandScan {
            full_operand_polls += 1;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        body["class"]["disjointClasses"].as_array().unwrap().len(),
        1
    );
    assert!(
        full_operand_polls >= 4,
        "expected >= 4 operand-scan polls for 800-member disjointness list, got {full_operand_polls}"
    );

    let mut operand_polls = 0usize;
    let mut render_polls = 0usize;
    let err = entity_body_with_poll("t", &o, &req, &r, &q, &opts, |phase| {
        match phase {
            EntityBodyPhase::OperandScan => {
                operand_polls += 1;
                if operand_polls == 2 {
                    return Err(Error::Cancelled);
                }
            }
            EntityBodyPhase::Render => render_polls += 1,
            EntityBodyPhase::AnnotationsScan
            | EntityBodyPhase::StructuralScan
            | EntityBodyPhase::AssertionPrepass => {}
        }
        Ok(())
    })
    .expect_err("mid-operand-scan cancellation must stop entity_body");
    assert!(matches!(err, Error::Cancelled), "got {err:?}");
    assert_eq!(operand_polls, 2);
    assert!(operand_polls < full_operand_polls);
    assert_eq!(render_polls, 0, "must stop before rendering starts");
}

#[test]
fn entity_body_stops_mid_wide_disjoint_union_head_when_cancelled() {
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
             @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
             ex:Head a owl:Class .\n\
             ex:Member a owl:Class .\n\
             ex:Head owl:disjointUnionOf _:l1 , _:l2 .\n\
             _:l1 rdf:first ex:Member ; rdf:rest ( ",
    );
    let mut list = String::new();
    for _ in 0..800 {
        list.push_str("ex:Member ");
    }
    ttl.push_str(&list);
    ttl.push_str(") .\n_:l2 rdf:first ex:Member ; rdf:rest ( ");
    ttl.push_str(&list);
    ttl.push_str(") .\n[] a owl:Axiom ; owl:annotatedSource ex:Head ; owl:annotatedProperty owl:disjointUnionOf ; owl:annotatedTarget _:l2 ; rdfs:comment \"dup\" .\n");
    let ttl = format!(
        "@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n{ttl}"
    );
    let ds = Dataset::memory();
    ds.load_str(&ttl, oxrdfio::RdfFormat::Turtle).unwrap();
    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    let o = ds.ontology().open(&req, &opts).unwrap();
    assert_eq!(
        o.ontology.axioms.len(),
        4,
        "expected two declarations + two structurally equal DisjointUnion axioms with distinct annotations"
    );
    let r = renderer(&ds);
    let q = EntityQuery {
        iri: "http://ex.org/Head".to_string(),
        kind: Some(EntityKind::Class),
        assertions: false,
        limit: 1,
    };

    let mut full_operand_polls = 0usize;
    let mut full_render_polls = 0usize;
    let body = entity_body_with_poll("t", &o, &req, &r, &q, &opts, |phase| {
        match phase {
            EntityBodyPhase::OperandScan => full_operand_polls += 1,
            EntityBodyPhase::Render => full_render_polls += 1,
            EntityBodyPhase::AnnotationsScan
            | EntityBodyPhase::StructuralScan
            | EntityBodyPhase::AssertionPrepass => {}
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        body["class"]["disjointUnions"].as_array().unwrap().len(),
        1,
        "duplicate wide unions must deduplicate to one entry"
    );
    assert_eq!(
        body["class"]["disjointUnions"][0].as_array().unwrap().len(),
        801
    );
    assert!(
        full_operand_polls >= 4,
        "expected >= 4 deduplication comparison polls via iters_eq_polled, got {full_operand_polls}"
    );
    assert!(
        full_render_polls >= 5,
        "expected >= 5 render polls for 801-member disjointUnionOf, got {full_render_polls}"
    );

    // Cancel strictly inside iters_eq_polled deduplication (2nd operand poll = index 256).
    let mut operand_polls = 0usize;
    let err = entity_body_with_poll("t", &o, &req, &r, &q, &opts, |phase| {
        if phase == EntityBodyPhase::OperandScan {
            operand_polls += 1;
            if operand_polls == 2 {
                return Err(Error::Cancelled);
            }
        }
        Ok(())
    })
    .expect_err("mid-deduplication cancellation must stop entity_body");
    assert!(matches!(err, Error::Cancelled), "got {err:?}");
    assert_eq!(operand_polls, 2);
    assert!(operand_polls < full_operand_polls);

    // Cancel strictly inside member rendering (3rd render poll).
    let mut render_polls = 0usize;
    let err = entity_body_with_poll("t", &o, &req, &r, &q, &opts, |phase| {
        if phase == EntityBodyPhase::Render {
            render_polls += 1;
            if render_polls == 3 {
                return Err(Error::Cancelled);
            }
        }
        Ok(())
    })
    .expect_err("mid-disjoint-union-member render cancellation must stop entity_body");
    assert!(matches!(err, Error::Cancelled), "got {err:?}");
    assert_eq!(render_polls, 3);
    assert!(render_polls < full_render_polls);
}

#[test]
fn entity_body_asserted_streams_stop_mid_eager_prepass_with_no_matches() {
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
             @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
             ex:Root a owl:Class .\n\
             ex:EmptyClass a owl:Class .\n\
             ex:Lonely a owl:NamedIndividual .\n",
    );
    for i in 0..800 {
        let _ = writeln!(ttl, "ex:C{i} a owl:Class ; rdfs:subClassOf ex:Root .");
    }
    let ds = Dataset::memory();
    ds.load_str(&ttl, oxrdfio::RdfFormat::Turtle).unwrap();
    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    let o = ds.ontology().open(&req, &opts).unwrap();
    let scan_windows = o.ontology.axioms.len().div_ceil(256);
    assert!(scan_windows >= 4);
    let r = renderer(&ds);

    // Class report with assertions=true and zero matching instances must poll during
    // Opened::instances's eager axiom prepass and stop before visiting all axioms.
    let class_q = EntityQuery {
        iri: "http://ex.org/EmptyClass".to_string(),
        kind: Some(EntityKind::Class),
        assertions: true,
        limit: 1,
    };
    let mut full_class_prepass = 0usize;
    entity_body_with_poll("t", &o, &req, &r, &class_q, &opts, |phase| {
        if phase == EntityBodyPhase::AssertionPrepass {
            full_class_prepass += 1;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(full_class_prepass, scan_windows);
    let mut class_prepass = 0usize;
    let mut class_render = 0usize;
    let err = entity_body_with_poll("t", &o, &req, &r, &class_q, &opts, |phase| {
        match phase {
            EntityBodyPhase::AssertionPrepass => {
                class_prepass += 1;
                if class_prepass == 2 {
                    return Err(Error::Cancelled);
                }
            }
            EntityBodyPhase::Render => class_render += 1,
            EntityBodyPhase::AnnotationsScan
            | EntityBodyPhase::StructuralScan
            | EntityBodyPhase::OperandScan => {}
        }
        Ok(())
    })
    .expect_err("mid-prepass cancellation must stop asserted class report");
    assert!(matches!(err, Error::Cancelled), "got {err:?}");
    assert_eq!(class_prepass, 2);
    assert!(class_prepass < full_class_prepass);
    assert_eq!(class_render, 0);

    // Individual report with assertions=true and zero matching assertions must poll
    // across all three eager prepasses: types_of, property_assertions, and equalities.
    let ind_q = EntityQuery {
        iri: "http://ex.org/Lonely".to_string(),
        kind: Some(EntityKind::NamedIndividual),
        assertions: true,
        limit: 1,
    };
    let mut full_ind_prepass = 0usize;
    entity_body_with_poll("t", &o, &req, &r, &ind_q, &opts, |phase| {
        if phase == EntityBodyPhase::AssertionPrepass {
            full_ind_prepass += 1;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        full_ind_prepass,
        3 * scan_windows,
        "expected exact poll count across types_of + property_assertions + equalities"
    );
    for target in [2, scan_windows + 2, 2 * scan_windows + 2] {
        let mut ind_prepass = 0usize;
        let err = entity_body_with_poll("t", &o, &req, &r, &ind_q, &opts, |phase| {
            if phase == EntityBodyPhase::AssertionPrepass {
                ind_prepass += 1;
                if ind_prepass == target {
                    return Err(Error::Cancelled);
                }
            }
            Ok(())
        })
        .expect_err("mid-prepass cancellation must stop asserted individual report");
        assert!(matches!(err, Error::Cancelled), "got {err:?}");
        assert_eq!(ind_prepass, target);
    }

    // Public wrapper with relative timeout=0 must anchor before prepass polling,
    // even for an individual missing from the dictionary.
    let missing = Individual::named("http://ex.org/NotInDictionary");
    let zero_timeout = QueryOptions {
        timeout: Some(std::time::Duration::ZERO),
        ..Default::default()
    };
    let err = o
        .equalities(&missing, &zero_timeout, |_, _| Ok(true))
        .expect_err("relative timeout=0 must expire during equalities prepass");
    assert!(matches!(err, Error::Timeout), "got {err:?}");
}

#[test]
fn entity_body_asserted_wide_all_different_stops_mid_operand_scan() {
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
             @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
             ex:I0 a owl:NamedIndividual .\n\
             [] a owl:AllDifferent ; owl:distinctMembers ( ex:I0 ",
    );
    for i in 1..800 {
        let _ = write!(ttl, "ex:I{i} ");
    }
    ttl.push_str(") .\n");
    let ds = Dataset::memory();
    ds.load_str(&ttl, oxrdfio::RdfFormat::Turtle).unwrap();
    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    let o = ds.ontology().open(&req, &opts).unwrap();
    let r = renderer(&ds);

    // With limit=1, the report borrows the eager DifferentIndividuals axiom and
    // stops after reaching limit=1 without walking all 800 members.
    let q_limited = EntityQuery {
        iri: "http://ex.org/I0".to_string(),
        kind: Some(EntityKind::NamedIndividual),
        assertions: true,
        limit: 1,
    };
    let mut limited_polls = 0usize;
    let body = entity_body_with_poll("t", &o, &req, &r, &q_limited, &opts, |phase| {
        if phase == EntityBodyPhase::AssertionPrepass {
            limited_polls += 1;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        body["namedIndividual"]["differentIndividuals"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(body["truncated"], true);
    let scan_windows = o.ontology.axioms.len().div_ceil(256);
    assert_eq!(
        limited_polls,
        3 * scan_windows + 1,
        "limit=1 must stop after first operand poll without scanning remaining 799 members"
    );

    // With limit=1000, cancelling mid-operand-scan inside the wide AllDifferent
    // stops before rendering.
    let q_wide = EntityQuery {
        iri: "http://ex.org/I0".to_string(),
        kind: Some(EntityKind::NamedIndividual),
        assertions: true,
        limit: 1000,
    };
    let mut full_wide_polls = 0usize;
    entity_body_with_poll("t", &o, &req, &r, &q_wide, &opts, |phase| {
        if phase == EntityBodyPhase::AssertionPrepass {
            full_wide_polls += 1;
        }
        Ok(())
    })
    .unwrap();
    assert!(
        full_wide_polls >= 3 * scan_windows + 4,
        "expected >= 4 operand polls inside 800-member AllDifferent, got {full_wide_polls}"
    );
    let stop_at = 3 * scan_windows + 2;
    let mut wide_polls = 0usize;
    let mut render_polls = 0usize;
    let err = entity_body_with_poll("t", &o, &req, &r, &q_wide, &opts, |phase| {
        match phase {
            EntityBodyPhase::AssertionPrepass => {
                wide_polls += 1;
                if wide_polls == stop_at {
                    return Err(Error::Cancelled);
                }
            }
            EntityBodyPhase::Render => render_polls += 1,
            EntityBodyPhase::AnnotationsScan
            | EntityBodyPhase::StructuralScan
            | EntityBodyPhase::OperandScan => {}
        }
        Ok(())
    })
    .expect_err("mid-operand-scan cancellation must stop wide AllDifferent");
    assert!(matches!(err, Error::Cancelled), "got {err:?}");
    assert_eq!(wide_polls, stop_at);
    assert!(wide_polls < full_wide_polls);
    assert_eq!(render_polls, 0);
}

#[test]
fn refactor_edits_nested_only_sources_and_rejects_mixed_edits() {
    for term in [r#""value"^^<urn:old>"#, "<<( <urn:q> <urn:old> <urn:o> )>>"] {
        let ds = Dataset::memory();
        ds.load_str(
            &format!("<urn:s> <urn:p> {term} ."),
            oxrdfio::RdfFormat::Turtle,
        )
        .unwrap();
        let mut edit =
            json!({"refactor":{"op":"rename", "iri":"urn:old", "replacement":"urn:new"}});
        let opts = QueryOptions::default();
        let reply = call(&ds, "edit", &edit, &opts).unwrap();
        assert_eq!(reply["commit"], ds.store().snapshot().commit);
        let expected = term.replace("urn:old", "urn:new");
        assert!(
            ds.query(&format!("ASK {{ <urn:s> <urn:p> {expected} }}"))
                .unwrap()
                .boolean
        );
        edit["add"] = json!([]);
        assert!(
            call(&ds, "edit", &edit, &opts)
                .unwrap_err()
                .to_string()
                .contains("only graph selectors")
        );
    }
}

#[test]
fn document_rendering_obeys_the_combined_escaped_output_budget_and_deadline() {
    let opts = QueryOptions::default();
    let text = r#"Class: <urn:A> Annotations: rdfs:label "a \"quote\"" SubClassOf: <urn:B>"#;
    let body = document_body(text, &opts).unwrap();
    let size = serde_json::to_vec(&body).unwrap().len();
    assert_eq!(document_bounded(text, &opts, size).unwrap(), body);
    assert!(document_bounded(text, &opts, size - 1).is_err());
    let expired = QueryOptions {
        deadline: Some(std::time::Instant::now()),
        ..Default::default()
    };
    assert!(matches!(document_body(text, &expired), Err(Error::Timeout)));
    let cancelled = QueryOptions {
        cancel: Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            true,
        ))),
        ..Default::default()
    };
    assert!(matches!(
        document_body(text, &cancelled),
        Err(Error::Cancelled)
    ));
}

#[test]
fn the_metadata_of_a_read_is_measured_before_it_is_copied() {
    use sparkles_reasoner::inputs::Import;
    let long = "g".repeat(5000);
    let inferences = super::super::Inferences {
        profile: "owl-rl".into(),
        graph: 0,
        stale: Some(true),
        commits_since: Some(3),
        reason: Some(long.clone()),
    };
    let req = OntologyRequest {
        inferences: true,
        ..Default::default()
    };
    for n in [0, 1, 7, 300] {
        let graphs: Vec<GraphRef> = (0..n)
            .map(|i| GraphRef::Named(format!("http://ex.org/{long}{i}")))
            .collect();
        let imports: Vec<Import> = (0..n)
            .map(|i| Import {
                iri: format!("http://ex.org/{long}{i}"),
                location: None,
                graph: (i % 2 == 0).then(|| long.clone()),
            })
            .collect();
        let warnings = vec![long.clone(); n];
        for (graphs, imports, warnings) in [
            (&graphs[..], &imports[..0], &warnings[..0]),
            (&graphs[..0], &imports[..], &warnings[..0]),
            (&graphs[..0], &imports[..0], &warnings[..]),
            (&graphs[..], &imports[..], &warnings[..]),
        ] {
            let view = ReadView {
                commit: 1,
                graphs,
                imports,
                closure: &[],
                warnings,
                inferences: Some(&inferences),
            };
            let written = tree_bytes(&read_json("d", &view, &req));
            assert!(read_bytes("d", &view, &req) >= written, "{n}: {written}");
        }
    }
}
