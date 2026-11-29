use super::{
    Classifier, Error, Limits, ROOTED_TOP_CASES_TEST, TOP_CASES_COUNTING_SCANS, dl_top_cases,
    top_case_plan, with_split_knobs,
};
use crate::{model::*, ofn_read};

fn with_top_cases<R>(f: impl FnOnce() -> R) -> R {
    with_switch(true, f)
}

fn with_switch<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);

    impl Drop for Reset {
        fn drop(&mut self) {
            ROOTED_TOP_CASES_TEST.with(|value| value.set(self.0));
        }
    }

    let _reset = Reset(ROOTED_TOP_CASES_TEST.with(|value| value.replace(Some(on))));
    f()
}

const HORN_LEAF: &str = "ClassAssertion(:A :a)
          DifferentIndividuals(:a :b)
          SubClassOf(:A ObjectUnionOf(ObjectOneOf(:a) :B))
          SubClassOf(:A ObjectSomeValuesFrom(owl:topObjectProperty :B))
          SubClassOf(:A ObjectUnionOf(ObjectOneOf(:ghost) ObjectSomeValuesFrom(owl:topObjectProperty :B)))
          SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty :B) :G)";

fn parse(body: &str) -> Vec<AxiomKind> {
    ofn_read::parse(&format!(
        "Prefix(:=<urn:test:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)\nOntology(\n{body}\n)"
    ))
    .unwrap()
    .axioms
    .into_iter()
    .map(|a| a.kind)
    .collect()
}

/// Whether [`top_case_plan`] gives a plan, and how many times it read the axioms for one
/// that needs counting.
fn plan_and_scans(on: bool, body: &str, limits: &Limits) -> (Result<bool, Error>, usize) {
    let axioms = parse(body);
    let refs: Vec<&AxiomKind> = axioms.iter().collect();
    TOP_CASES_COUNTING_SCANS.with(|n| n.set(0));
    let plan = with_switch(on, || top_case_plan(&refs, limits).map(|p| p.is_some()));
    (plan, TOP_CASES_COUNTING_SCANS.with(|n| n.get()))
}

/// The axioms are read for one that needs counting only when the switch is on and the
/// planner has accepted them, so a run with only the equality splits and an input over the
/// planner's bound skip the read, and a stop reaches the planner's poll first (roadmap item
/// 896).
#[test]
fn the_counting_read_follows_the_switch_and_the_planner() {
    let counting = Limits {
        rooted: true,
        rooted_merge: true,
        rooted_eq_split: true,
        counting: true,
        ..Limits::default()
    };
    let functional = format!("{HORN_LEAF}\nFunctionalObjectProperty(:r)");
    let wide = (0..129)
        .map(|i| format!("SubClassOf(:C{i} :D{i})"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(parse(&wide).len(), 129);
    // the switch is off, with the equality splits on
    for body in [HORN_LEAF, &functional] {
        let (plan, scans) = plan_and_scans(false, body, &counting);
        assert!(!plan.unwrap());
        assert_eq!(scans, 0, "{body}");
    }
    // more axioms than the planner takes
    let (plan, scans) = plan_and_scans(true, &wide, &counting);
    assert!(!plan.unwrap());
    assert_eq!(scans, 0);
    // an accepted input is read once, and an axiom that needs counting keeps it whole
    let (plan, scans) = plan_and_scans(true, HORN_LEAF, &counting);
    assert!(plan.unwrap());
    assert_eq!(scans, 1);
    let (plan, scans) = plan_and_scans(true, &functional, &counting);
    assert!(!plan.unwrap());
    assert_eq!(scans, 1);
    // without counting there is nothing to read
    let uncounted = Limits {
        counting: false,
        ..counting.clone()
    };
    let (plan, scans) = plan_and_scans(true, &functional, &uncounted);
    assert!(plan.unwrap());
    assert_eq!(scans, 0);
    // a stop that came first ends the planning, with or without an axiom that counts
    let stopped = Limits {
        deadline: Some(std::time::Instant::now() - std::time::Duration::from_secs(1)),
        ..counting.clone()
    };
    for body in [HORN_LEAF, &functional] {
        let (plan, scans) = plan_and_scans(true, body, &stopped);
        assert!(matches!(plan, Err(Error::Timeout)), "{body}: {plan:?}");
        assert_eq!(scans, 0, "{body}");
    }
}

/// A data property domain whose object cardinality needs counting under data attempts
/// keeps the top-case planner from switching counting off (roadmap items 896 and 1386).
#[test]
fn a_counting_data_property_domain_declines_top_case_splitting_when_data_attempts_are_enabled() {
    let body = "DataPropertyDomain(:d ObjectMinCardinality(2 :r :B))
        DataPropertyAssertion(:d :a \"1\"^^xsd:integer)
        EquivalentClasses(:B ObjectOneOf(:b))
        SubClassOf(:U ObjectUnionOf(:V :W))
        SubClassOf(:A ObjectSomeValuesFrom(owl:topObjectProperty :B))
        SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty :B) :G)";
    let counting_with_data = Limits {
        rooted: true,
        rooted_merge: true,
        counting: true,
        tierd_data: true,
        ..Limits::default()
    };
    let (plan, scans) = plan_and_scans(true, body, &counting_with_data);
    assert!(
        !plan.unwrap(),
        "top-case splitting must decline so counting stays enabled for DataPropertyDomain"
    );
    assert_eq!(scans, 1);

    // Without data attempts, DataPropertyDomain does not activate counting, so the
    // top-case plan remains eligible.
    let counting_without_data = Limits {
        tierd_data: false,
        ..counting_with_data.clone()
    };
    let (plan, scans) = plan_and_scans(true, body, &counting_without_data);
    assert!(plan.unwrap());
    assert_eq!(scans, 1);

    // End-to-end: classifying with top cases, rooted counting, and data attempts enabled
    // must not enter top-case splitting (which would force counting=false downstream).
    let doc = ofn_read::parse(&format!(
        "Prefix(:=<urn:test:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) \
         Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)\nOntology(\n{body}\n)"
    ))
    .unwrap();
    with_top_cases(|| {
        with_split_knobs(Some(0), None, None, None, || {
            let mut classifier = Classifier::new();
            classifier.add(doc.axioms.iter());
            let out = classifier.classify(&counting_with_data).unwrap();
            assert_eq!(out.stats.dl_rooted_splits, 0);
        });
    });
}

#[test]
fn dual_modalities_share_a_case_and_keep_repeated_disjoint_operands() {
    let doc = ofn_read::parse(
        "Prefix(:=<urn:test:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
        Ontology(
          Declaration(NamedIndividual(:a))
          Declaration(NamedIndividual(:b))
          SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty :B) :G)
          SubClassOf(ObjectAllValuesFrom(ObjectInverseOf(owl:topObjectProperty) ObjectComplementOf(:B)) :H)
          DisjointClasses(ObjectSomeValuesFrom(owl:topObjectProperty :B)
                          ObjectSomeValuesFrom(owl:topObjectProperty :C))
        )",
    )
    .unwrap();
    let axioms: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let plan = dl_top_cases::Plan::prepare(&axioms, &limits)
        .unwrap()
        .unwrap();
    assert_eq!(
        plan.leaves(),
        4,
        "B and its universal dual share one decision"
    );
    let branch = plan
        .branch(
            &axioms,
            &[
                NamedIndividual::new("urn:test:a"),
                NamedIndividual::new("urn:test:b"),
            ],
            &[],
            3,
            &limits,
        )
        .unwrap();
    let top = ClassExpression::Class(Class::thing());
    assert!(branch.iter().any(|a| {
        matches!(a.as_ref(), AxiomKind::DisjointClasses(cs)
            if cs.len() == 2 && cs.iter().all(|c| c == &top))
    }));
}

#[test]
fn a_completed_horn_leaf_contributes_to_the_original_answer() {
    let doc = ofn_read::parse(
        "Prefix(:=<urn:test:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
        Ontology(
          ClassAssertion(:A :a)
          DifferentIndividuals(:a :b)
          SubClassOf(:A ObjectUnionOf(ObjectOneOf(:a) :B))
          SubClassOf(:A ObjectSomeValuesFrom(owl:topObjectProperty :B))
          SubClassOf(:A ObjectUnionOf(ObjectOneOf(:ghost) ObjectSomeValuesFrom(owl:topObjectProperty :B)))
          SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty :B) :G)
        )",
    )
    .unwrap();
    // the top cases split a rooted run without counting, and a run that may count but
    // has no axiom that needs counting is such a run (roadmap item 896)
    for counting in [false, true] {
        let limits = Limits {
            rooted: true,
            rooted_merge: true,
            counting,
            ..Limits::default()
        };
        with_top_cases(|| {
            with_split_knobs(Some(0), None, None, None, || {
                let mut classifier = Classifier::new();
                classifier.add(doc.axioms.iter());
                let out = classifier.classify(&limits).unwrap();
                assert!(out.complete, "counting {counting}");
                assert!(out.consistent, "counting {counting}");
                assert_eq!(out.stats.dl_rooted_splits, 1, "counting {counting}");
                assert_eq!(out.stats.dl_rooted_leaves, 2, "counting {counting}");
                let g = Class::new("urn:test:G");
                assert!(out.taxonomy.is_subclass(&Class::thing(), &g));
                assert!(
                    classifier
                        .describe(&g)
                        .unwrap()
                        .instances
                        .contains(&NamedIndividual::new("urn:test:ghost"))
                );
            });
        });
    }
}

#[test]
fn a_proved_role_range_anchors_its_membership_cases() {
    let doc = ofn_read::parse(
        "Prefix(:=<urn:test:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
        Ontology(
          SubClassOf(owl:Thing ObjectAllValuesFrom(:r1 :C))
          SubClassOf(:C ObjectOneOf(:a :b))
          SubObjectPropertyOf(:r0 :r1)
          SubClassOf(ObjectAllValuesFrom(:r0 :S) ObjectOneOf(:a))
          HasKey(owl:Thing (:r0 :r1) ())
          HasKey(:K (:r0) ())
        )",
    )
    .unwrap();
    let axioms: Vec<_> = doc
        .axioms
        .iter()
        .map(|a| std::borrow::Cow::Borrowed(&a.kind))
        .collect();
    let limits = Limits::default();
    let simplified = super::dl_top_rewrite::simplify(&axioms, &limits).unwrap();
    let r0 = ObjectPropertyExpression::from(ObjectProperty::new("urn:test:r0"));
    let retained_keys: Vec<_> = simplified
        .iter()
        .filter_map(|a| match a.as_ref() {
            AxiomKind::HasKey(c, roles, _) => Some((c, roles)),
            _ => None,
        })
        .collect();
    assert_eq!(retained_keys.len(), 1);
    assert_eq!(retained_keys[0].0, &ClassExpression::Class(Class::thing()));
    assert_eq!(retained_keys[0].1, &[r0.clone()].into_iter().collect());

    assert_eq!(
        super::dl_top_rewrite::members(&simplified, &limits).unwrap(),
        4
    );
    let branch = super::dl_top_rewrite::assign(&simplified, 0, &limits).unwrap();
    let names = [
        Individual::named("urn:test:a"),
        Individual::named("urn:test:b"),
    ];
    let cover = ClassExpression::ObjectOneOf(names.iter().cloned().collect());
    assert!(
        branch
            .iter()
            .any(|a| { a.as_ref() == &AxiomKind::ObjectPropertyRange(r0.clone(), cover.clone()) })
    );
    let without_s = ClassExpression::not(ClassExpression::or(
        names
            .into_iter()
            .map(|n| ClassExpression::ObjectHasValue(r0.clone(), n)),
    ));
    assert!(
        branch
            .iter()
            .any(|a| { matches!(a.as_ref(), AxiomKind::SubClassOf(lhs, _) if lhs == &without_s) })
    );
}
