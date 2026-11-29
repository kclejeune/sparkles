use super::{
    Classifier, Error, Limits, ROOTED_TOP_CASES_TEST, TOP_CASES_COUNTING_SCANS, dl_rules,
    dl_top_cases, top_case_plan, with_split_knobs,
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

fn closed_subsumptions(tax: &super::Taxonomy, classes: &[Class]) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for a in classes {
        for b in classes {
            if a != b && tax.is_subclass(a, b) {
                pairs.push((a.as_str().to_owned(), b.as_str().to_owned()));
            }
        }
    }
    pairs.sort();
    pairs
}

fn unsat_classes(tax: &super::Taxonomy, classes: &[Class]) -> Vec<String> {
    let mut unsat: Vec<_> = classes
        .iter()
        .filter(|c| tax.is_subclass(c, &Class::nothing()))
        .map(|c| c.as_str().to_owned())
        .collect();
    unsat.sort();
    unsat
}

/// Tautological universal-property axioms (such as `∀top.C0 ⊑ ... ∨ ∃top.{a1}` in s2-g2-153)
/// fold before goal collection so they never invent spurious case splits, while keeping
/// cardinality rejection and repeated `DisjointClasses` operands intact (roadmap item 1500).
#[test]
fn tautological_top_axioms_fold_before_goal_collection() {
    let axioms = parse(
        "Declaration(NamedIndividual(:a0))
         Declaration(NamedIndividual(:a1))
         Declaration(NamedIndividual(:a3))
         SubClassOf(ObjectAllValuesFrom(owl:topObjectProperty :C0)
                    ObjectUnionOf(ObjectIntersectionOf(:C4 :C0)
                                  ObjectHasValue(owl:topObjectProperty :a1)))
         ClassAssertion(:C2 :a3)
         ClassAssertion(ObjectSomeValuesFrom(owl:topObjectProperty :C2) :a0)",
    );
    let refs: Vec<&AxiomKind> = axioms.iter().collect();
    let limits = Limits::default();
    let plan = dl_top_cases::Plan::prepare(&refs, &limits)
        .unwrap()
        .expect("plan remains eligible to eliminate the universal-property hub");
    assert_eq!(plan.depth(), 0);
    assert_eq!(plan.leaves(), 1);
    let branch = plan
        .branch(
            &refs,
            &[
                NamedIndividual::new("urn:test:a0"),
                NamedIndividual::new("urn:test:a1"),
                NamedIndividual::new("urn:test:a3"),
            ],
            &[
                Class::new("urn:test:C0"),
                Class::new("urn:test:C2"),
                Class::new("urn:test:C4"),
            ],
            0,
            &limits,
        )
        .unwrap();
    assert!(
        !branch
            .iter()
            .any(|a| matches!(a.as_ref(), AxiomKind::SubClassOf(..))),
        "tautological top inclusion is dropped cleanly without scanning dead goals"
    );

    // Repeated constant-true operands in DisjointClasses keep their multiplicity (inconsistent).
    let disj = parse(
        "Declaration(NamedIndividual(:a0))
         Declaration(NamedIndividual(:a1))
         DisjointClasses(ObjectHasValue(owl:topObjectProperty :a0)
                         ObjectHasValue(owl:topObjectProperty :a1))",
    );
    let disj_refs: Vec<&AxiomKind> = disj.iter().collect();
    let disj_plan = dl_top_cases::Plan::prepare(&disj_refs, &limits)
        .unwrap()
        .unwrap();
    let disj_branch = disj_plan
        .branch(
            &disj_refs,
            &[
                NamedIndividual::new("urn:test:a0"),
                NamedIndividual::new("urn:test:a1"),
            ],
            &[],
            0,
            &limits,
        )
        .unwrap();
    let top = ClassExpression::Class(Class::thing());
    assert!(disj_branch.iter().any(|a| {
        matches!(a.as_ref(), AxiomKind::DisjointClasses(cs)
            if cs.len() == 2 && cs.iter().all(|c| c == &top))
    }));

    // Cardinality restrictions inside a tautological inclusion still decline the planner.
    let card = parse(
        "Declaration(NamedIndividual(:a0))
         SubClassOf(ObjectMinCardinality(2 :r :C0)
                    ObjectHasValue(owl:topObjectProperty :a0))",
    );
    let card_refs: Vec<&AxiomKind> = card.iter().collect();
    assert!(
        dl_top_cases::Plan::prepare(&card_refs, &limits)
            .unwrap()
            .is_none()
    );
}

/// On s2-g2-156, the deeper universal-property probe lets the existing rooted path finish
/// directly without branching into universal-property cases (roadmap item 1500).
#[test]
fn cheaper_probe_avoids_top_case_split_on_s2_g2_156() {
    let doc = ofn_read::parse(
        "Prefix(:=<http://example.org/d#>)
        Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
        Ontology(<http://example.org/d#g>
          Declaration(Class(:C0))
          Declaration(Class(:C1))
          Declaration(Class(:C2))
          Declaration(Class(:C3))
          Declaration(Class(:C4))
          Declaration(ObjectProperty(:r0))
          Declaration(ObjectProperty(:r1))
          Declaration(NamedIndividual(:a0))
          Declaration(NamedIndividual(:a1))
          Declaration(NamedIndividual(:a2))
          Declaration(NamedIndividual(:a3))
          SubClassOf(ObjectAllValuesFrom(:r1 ObjectSomeValuesFrom(:r0 :C1)) ObjectSomeValuesFrom(:r0 :C3))
          SubClassOf(ObjectSomeValuesFrom(:r1 :C0) ObjectIntersectionOf(ObjectOneOf(:a3) ObjectHasValue(:r1 :a2)))
          SubClassOf(:C1 :C0)
          SubClassOf(ObjectIntersectionOf(ObjectAllValuesFrom(owl:topObjectProperty :C4) ObjectUnionOf(:C4 :C2)) ObjectIntersectionOf(ObjectIntersectionOf(:C0 :C4) :C0))
          SubClassOf(:C3 ObjectUnionOf(:C2 :C4))
          HasKey(:C1 (:r1) ())
          ClassAssertion(:C4 :a0)
          ClassAssertion(ObjectComplementOf(:C2) :a0)
          ClassAssertion(ObjectSomeValuesFrom(ObjectInverseOf(:r0) :C4) :a3)
          ClassAssertion(ObjectAllValuesFrom(ObjectInverseOf(:r0) :C1) :a3)
          ClassAssertion(ObjectHasValue(:r0 :a0) :a3)
          ObjectPropertyAssertion(:r1 :a3 :a1)
          ObjectPropertyAssertion(:r0 :a2 :a0)
          ObjectPropertyAssertion(:r0 :a3 :a1)
          ObjectPropertyAssertion(:r1 :a1 :a1)
          EquivalentClasses(:C3 ObjectOneOf(:a1 :a0))
        )",
    )
    .unwrap();
    let limits = Limits {
        threads: 1,
        rooted: true,
        rooted_merge: true,
        rooted_eq_split: true,
        dl_work: Some(524_288),
        ..Limits::default()
    };
    let classes: Vec<_> = (0..5)
        .map(|i| Class::new(format!("http://example.org/d#C{i}")))
        .collect();
    dl_rules::with_shared_facts_override(true, || {
        let base = with_switch(false, || {
            let mut k = Classifier::new();
            k.add(doc.axioms.iter());
            k.classify(&limits).unwrap()
        });
        let top = with_switch(true, || {
            let mut k = Classifier::new();
            k.add(doc.axioms.iter());
            k.classify(&limits).unwrap()
        });
        assert!(base.complete && top.complete);
        assert_eq!(base.consistent, top.consistent);
        assert_eq!(
            unsat_classes(&base.taxonomy, &classes),
            unsat_classes(&top.taxonomy, &classes)
        );
        assert_eq!(
            closed_subsumptions(&base.taxonomy, &classes),
            closed_subsumptions(&top.taxonomy, &classes)
        );
        let top_work = top.stats.dl_work + top.stats.dl_rooted_spent;
        let base_work = base.stats.dl_work + base.stats.dl_rooted_spent;
        assert_eq!(top.stats.dl_rooted_splits, 0);
        assert_eq!(top_work, base_work);
        assert!(
            top_work < 30_000,
            "s2-g2-156 should finish cheaply without top-case explosion, got {top_work}"
        );
    });
}

/// On s2-g2-209 under a split-triggering probe, the classifier retains the cheap named
/// equality split before trying universal-property cases (roadmap item 1500).
#[test]
fn cheap_named_equality_split_retained_before_top_cases_on_s2_g2_209() {
    let doc = ofn_read::parse(
        "Prefix(:=<http://example.org/d#>)
        Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
        Ontology(<http://example.org/d#g>
          Declaration(Class(:C0))
          Declaration(Class(:C1))
          Declaration(Class(:C2))
          Declaration(Class(:C3))
          Declaration(Class(:C4))
          Declaration(ObjectProperty(:r0))
          Declaration(ObjectProperty(:r1))
          Declaration(NamedIndividual(:a0))
          Declaration(NamedIndividual(:a1))
          Declaration(NamedIndividual(:a2))
          Declaration(NamedIndividual(:a3))
          SubClassOf(ObjectSomeValuesFrom(:r0 ObjectSomeValuesFrom(owl:topObjectProperty :C0)) :C0)
          SubClassOf(ObjectIntersectionOf(:C1 ObjectUnionOf(:C2 :C0)) ObjectIntersectionOf(ObjectSomeValuesFrom(owl:topObjectProperty :C1) ObjectIntersectionOf(:C2 :C3)))
          SubClassOf(:C4 ObjectSomeValuesFrom(owl:topObjectProperty :C3))
          SubClassOf(ObjectHasValue(ObjectInverseOf(:r0) :a3) :C2)
          SubClassOf(ObjectComplementOf(:C2) :C3)
          SubClassOf(:C1 ObjectUnionOf(:C4 :C3))
          HasKey(:C3 (:r0) ())
          ClassAssertion(ObjectComplementOf(:C0) :a3)
          ClassAssertion(ObjectUnionOf(:C1 :C2) :a3)
          ObjectPropertyAssertion(:r0 :a0 :a0)
          ObjectPropertyAssertion(:r1 :a3 :a1)
          ObjectPropertyAssertion(:r0 :a3 :a2)
          ObjectPropertyAssertion(:r0 :a0 :a1)
          SubObjectPropertyOf(:r0 :r1)
          EquivalentClasses(:C2 ObjectOneOf(:a1 :a3))
        )",
    )
    .unwrap();
    let limits = Limits {
        threads: 1,
        rooted: true,
        rooted_merge: true,
        rooted_eq_split: true,
        dl_work: Some(524_288),
        ..Limits::default()
    };
    let classes: Vec<_> = (0..5)
        .map(|i| Class::new(format!("http://example.org/d#C{i}")))
        .collect();
    dl_rules::with_shared_facts_override(true, || {
        with_split_knobs(Some(8_192), None, None, None, || {
            let base = with_switch(false, || {
                let mut k = Classifier::new();
                k.add(doc.axioms.iter());
                k.classify(&limits).unwrap()
            });
            let top = with_switch(true, || {
                let mut k = Classifier::new();
                k.add(doc.axioms.iter());
                k.classify(&limits).unwrap()
            });
            assert!(base.complete && top.complete);
            assert_eq!(base.consistent, top.consistent);
            assert_eq!(
                unsat_classes(&base.taxonomy, &classes),
                unsat_classes(&top.taxonomy, &classes)
            );
            assert_eq!(
                closed_subsumptions(&base.taxonomy, &classes),
                closed_subsumptions(&top.taxonomy, &classes)
            );
            let top_work = top.stats.dl_work + top.stats.dl_rooted_spent;
            let base_work = base.stats.dl_work + base.stats.dl_rooted_spent;
            assert_eq!(top.stats.dl_rooted_splits, 1);
            assert_eq!(top.stats.dl_rooted_leaves, 2);
            assert_eq!(top_work, base_work);
            assert!(
                top_work < 30_000,
                "s2-g2-209 should keep the cheap named equality split, got {top_work}"
            );
        });
    });
}

/// A named equality split on a single-case universal-property plan shares that split onto
/// the hub-free single case, and a multi-case plan can fall back to universal-property
/// cases on a child branch carrying its partition and disequalities, including completing a
/// Horn/EL leaf after a sibling merge restart (roadmap item 1500).
#[test]
fn single_case_sharing_and_subbranch_top_fallback_preserve_exact_answers() {
    let limits = Limits {
        threads: 1,
        rooted: true,
        rooted_merge: true,
        rooted_eq_split: true,
        dl_work: Some(524_288),
        ..Limits::default()
    };

    // Part A: single-case plan (plan.leaves() == 1) shares an equality split directly onto
    // the hub-free single case without adding extra branches.
    let single_doc = ofn_read::parse(
        "Prefix(:=<urn:test:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
        Ontology(
          Declaration(Class(:A))
          Declaration(Class(:B))
          Declaration(Class(:C))
          Declaration(Class(:G))
          Declaration(NamedIndividual(:a))
          Declaration(NamedIndividual(:b))
          Declaration(NamedIndividual(:c))
          ClassAssertion(:B :b)
          ClassAssertion(ObjectOneOf(:b :c) :a)
          ClassAssertion(ObjectSomeValuesFrom(owl:topObjectProperty :B) :a)
          SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty :B) :G)
          SubClassOf(:A ObjectUnionOf(ObjectOneOf(:b) ObjectOneOf(:c)))
          SubClassOf(ObjectIntersectionOf(:A :B) :C)
        )",
    )
    .unwrap();
    let single_classes = [
        Class::new("urn:test:A"),
        Class::new("urn:test:B"),
        Class::new("urn:test:C"),
        Class::new("urn:test:G"),
    ];
    dl_rules::with_shared_facts_override(true, || {
        with_split_knobs(Some(0), None, None, None, || {
            let mut kb = Classifier::new();
            kb.add(single_doc.axioms.iter());
            let base = with_switch(false, || kb.classify(&limits).unwrap());

            let mut kt = Classifier::new();
            kt.add(single_doc.axioms.iter());
            let top = with_switch(true, || kt.classify(&limits).unwrap());

            assert!(base.complete && top.complete);
            assert_eq!(base.consistent, top.consistent);
            assert_eq!(top.stats.dl_rooted_splits, 1);
            assert_eq!(top.stats.dl_rooted_leaves, 2);
            assert_eq!(
                closed_subsumptions(&base.taxonomy, &single_classes),
                closed_subsumptions(&top.taxonomy, &single_classes)
            );
            for c in &single_classes {
                assert_eq!(
                    kb.describe(c).unwrap().instances,
                    kt.describe(c).unwrap().instances,
                    "instances mismatch for {c:?}"
                );
            }
        });
    });

    // Part B: multi-case plan takes an equality split at depth 0, triggers a merge restart
    // in the first child, and falls back to universal-property cases (including a Horn/EL
    // leaf) in a sibling child with non-empty `neq`.
    let subbranch_doc = ofn_read::parse(
        "Prefix(:=<urn:test:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
        Ontology(
          Declaration(Class(:A))
          Declaration(Class(:B))
          Declaration(Class(:G))
          Declaration(Class(:M))
          Declaration(NamedIndividual(:a))
          Declaration(NamedIndividual(:b))
          Declaration(NamedIndividual(:c))
          Declaration(NamedIndividual(:d))
          ClassAssertion(ObjectOneOf(:b :c) :a)
          ClassAssertion(:M :a)
          SubClassOf(ObjectIntersectionOf(:M ObjectOneOf(:b)) ObjectOneOf(:d))
          SubClassOf(:A ObjectUnionOf(ObjectOneOf(:a) :B))
          SubClassOf(:A ObjectSomeValuesFrom(owl:topObjectProperty :B))
          SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty :B) :G)
          ClassAssertion(:A :a)
        )",
    )
    .unwrap();
    let sub_classes = [
        Class::new("urn:test:A"),
        Class::new("urn:test:B"),
        Class::new("urn:test:G"),
        Class::new("urn:test:M"),
    ];
    dl_rules::with_shared_facts_override(true, || {
        with_split_knobs(Some(0), None, None, None, || {
            let mut kb = Classifier::new();
            kb.add(subbranch_doc.axioms.iter());
            let base = with_switch(false, || kb.classify(&limits).unwrap());

            let mut kt = Classifier::new();
            kt.add(subbranch_doc.axioms.iter());
            let top = with_switch(true, || kt.classify(&limits).unwrap());

            assert!(base.complete && top.complete);
            assert_eq!(base.consistent, top.consistent);
            assert!(
                top.stats.dl_rooted_splits >= 2,
                "expected equality split plus sub-branch top-case fallback, got {}",
                top.stats.dl_rooted_splits
            );
            assert_eq!(
                closed_subsumptions(&base.taxonomy, &sub_classes),
                closed_subsumptions(&top.taxonomy, &sub_classes)
            );
            for c in &sub_classes {
                assert_eq!(
                    kb.describe(c).unwrap().instances,
                    kt.describe(c).unwrap().instances,
                    "instances mismatch for {c:?}"
                );
            }
        });
    });
}
