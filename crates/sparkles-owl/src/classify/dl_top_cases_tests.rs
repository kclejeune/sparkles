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

    // Cardinality restrictions inside short-circuited ObjectUnionOf / ObjectIntersectionOf
    // still decline the planner (Neon P2-2).
    let card_union = parse(
        "Declaration(NamedIndividual(:a0))
         SubClassOf(:C0 ObjectUnionOf(ObjectHasValue(owl:topObjectProperty :a0)
                                      ObjectMinCardinality(2 :r :C0)))",
    );
    let card_union_refs: Vec<&AxiomKind> = card_union.iter().collect();
    assert!(
        dl_top_cases::Plan::prepare(&card_union_refs, &limits)
            .unwrap()
            .is_none()
    );
    let card_inter = parse(
        "Declaration(NamedIndividual(:a0))
         SubClassOf(ObjectIntersectionOf(ObjectComplementOf(ObjectHasValue(owl:topObjectProperty :a0))
                                         ObjectMinCardinality(2 :r :C0))
                    :C0)",
    );
    let card_inter_refs: Vec<&AxiomKind> = card_inter.iter().collect();
    assert!(
        dl_top_cases::Plan::prepare(&card_inter_refs, &limits)
            .unwrap()
            .is_none()
    );

    // ObjectHasSelf(owl:topObjectProperty) (direct and inverse), ObjectAllValuesFrom(top, ¬{a0}),
    // and tautological ObjectPropertyDomain / ObjectPropertyRange fold before goal collection.
    let extra_taut = parse(
        "Declaration(NamedIndividual(:a0))
         Declaration(Class(:C0))
         Declaration(Class(:C2))
         Declaration(ObjectProperty(:r))
         SubClassOf(:C0 ObjectHasSelf(owl:topObjectProperty))
         SubClassOf(:C0 ObjectHasSelf(ObjectInverseOf(owl:topObjectProperty)))
         SubClassOf(ObjectAllValuesFrom(owl:topObjectProperty ObjectComplementOf(ObjectOneOf(:a0))) :C0)
         ObjectPropertyDomain(:r ObjectHasValue(owl:topObjectProperty :a0))
         ObjectPropertyRange(:r ObjectHasSelf(owl:topObjectProperty))
         ClassAssertion(:C2 :a0)
         ClassAssertion(ObjectSomeValuesFrom(owl:topObjectProperty :C2) :a0)",
    );
    let extra_refs: Vec<&AxiomKind> = extra_taut.iter().collect();
    let extra_plan = dl_top_cases::Plan::prepare(&extra_refs, &limits)
        .unwrap()
        .expect("tautological self/all/domain/range plan stays eligible");
    assert_eq!(extra_plan.depth(), 0);
    assert_eq!(extra_plan.leaves(), 1);
    let extra_branch = extra_plan
        .branch(
            &extra_refs,
            &[NamedIndividual::new("urn:test:a0")],
            &[Class::new("urn:test:C0"), Class::new("urn:test:C2")],
            0,
            &limits,
        )
        .unwrap();
    assert!(
        !extra_branch.iter().any(|a| matches!(
            a.as_ref(),
            AxiomKind::SubClassOf(..)
                | AxiomKind::ObjectPropertyDomain(..)
                | AxiomKind::ObjectPropertyRange(..)
        )),
        "tautological self, negated-nominal universal, domain, and range axioms must drop cleanly"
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
            use super::Tier;
            use super::admission_test::{MergePhase, with_merge_probe};
            use parking_lot::Mutex;
            use std::sync::Arc;

            let mut kb = Classifier::new();
            kb.add(subbranch_doc.axioms.iter());
            let base = with_switch(false, || kb.classify(&limits).unwrap());

            let restarts_seen = Arc::new(Mutex::new(Vec::<usize>::new()));
            let fallbacks = Arc::new(Mutex::new(Vec::<(usize, usize, usize)>::new()));
            let leaf_events = Arc::new(Mutex::new(Vec::<(
                usize,
                bool,
                bool,
                Tier,
                usize,
                usize,
                usize,
            )>::new()));
            let r_ev = restarts_seen.clone();
            let f_ev = fallbacks.clone();
            let l_ev = leaf_events.clone();

            let mut kt = Classifier::new();
            kt.add(subbranch_doc.axioms.iter());
            let top = with_merge_probe(
                move |phase| match phase {
                    MergePhase::MergeRestart { restarts } => r_ev.lock().push(restarts),
                    MergePhase::TopFallback {
                        depth,
                        cases,
                        neq_len,
                    } => f_ev.lock().push((depth, cases, neq_len)),
                    MergePhase::SplitLeafDone {
                        depth,
                        top_case,
                        consistent,
                        tier,
                        work,
                        spent,
                        neq_len,
                    } => l_ev
                        .lock()
                        .push((depth, top_case, consistent, tier, work, spent, neq_len)),
                    _ => {}
                },
                || with_switch(true, || kt.classify(&limits).unwrap()),
            );

            assert!(base.complete && top.complete);
            assert_eq!(base.consistent, top.consistent);
            assert!(
                top.stats.dl_rooted_splits >= 2,
                "expected equality split plus sub-branch top-case fallback, got {}",
                top.stats.dl_rooted_splits
            );
            assert!(
                top.stats.dl_rooted_restarts >= 1,
                "expected sibling merge restart before sub-branch fallback, got {}",
                top.stats.dl_rooted_restarts
            );
            assert!(
                !restarts_seen.lock().is_empty(),
                "expected MergeRestart event in first child"
            );
            let fbs = fallbacks.lock().clone();
            assert!(
                fbs.iter()
                    .any(|&(depth, cases, neq_len)| depth >= 1 && cases >= 2 && neq_len >= 1),
                "expected sub-branch TopFallback at depth>=1 with cases>=2 and non-empty neq, got {fbs:?}"
            );
            let leaves = leaf_events.lock().clone();
            assert_eq!(
                leaves.len(),
                top.stats.dl_rooted_leaves,
                "every completed leaf must emit SplitLeafDone"
            );
            let sub_top_leaves: Vec<_> = leaves
                .iter()
                .copied()
                .filter(|&(depth, top_case, ..)| depth >= 1 && top_case)
                .collect();
            assert!(
                sub_top_leaves.len() >= 2,
                "expected at least two sub-branch top_case leaves, got {sub_top_leaves:?}"
            );
            assert!(
                sub_top_leaves
                    .iter()
                    .any(|&(_, _, _, _, _, _, neq_len)| neq_len >= 1),
                "projected non-empty neq must reach the sub-branch top_case children of B_ne: {sub_top_leaves:?}"
            );
            // Every leaf spawned by the sub-branch fallback with non-empty neq must carry it.
            let b_ne_top_leaves: Vec<_> = sub_top_leaves
                .iter()
                .copied()
                .filter(|&(_, _, _, _, _, _, neq_len)| neq_len >= 1)
                .collect();
            assert!(
                b_ne_top_leaves.len() >= 2,
                "expected all sibling cases under B_ne to inherit non-empty neq, got {sub_top_leaves:?}"
            );
            let leaf_work_sum: usize = leaves.iter().map(|&(_, _, _, _, work, _, _)| work).sum();
            assert_eq!(
                leaf_work_sum, top.stats.dl_work,
                "recorded dl_work must equal the sum of completed leaf work"
            );
            let final_prefix = leaves.last().expect("at least one leaf").5;
            assert_eq!(
                final_prefix, top.stats.dl_rooted_spent,
                "recorded dl_rooted_spent must match the final prefix after sibling completion"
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

    // Part C: a multi-case universal-property plan where the first leaf triggers a rooted
    // merge restart (`restarts >= 1`) and a sibling top-case leaf simplifies to pure Horn/EL
    // (`tier != Tier::Disjunctive`) and completes cleanly after the restart.
    let horn_after_restart_doc = ofn_read::parse(
        "Prefix(:=<urn:test:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
        Ontology(
          Declaration(Class(:A))
          Declaration(Class(:B))
          Declaration(Class(:C))
          Declaration(Class(:G))
          Declaration(NamedIndividual(:a))
          Declaration(NamedIndividual(:b))
          Declaration(NamedIndividual(:c))
          SubClassOf(:A ObjectUnionOf(ObjectOneOf(:b) :C ObjectSomeValuesFrom(owl:topObjectProperty :B)))
          ClassAssertion(:A :a)
          ClassAssertion(ObjectComplementOf(:C) :a)
          SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty :B) :G)
          DifferentIndividuals(:b :c)
        )",
    )
    .unwrap();
    let har_classes = [
        Class::new("urn:test:A"),
        Class::new("urn:test:B"),
        Class::new("urn:test:C"),
        Class::new("urn:test:G"),
    ];
    let har_limits = Limits {
        rooted_eq_split: false,
        ..limits
    };
    dl_rules::with_shared_facts_override(true, || {
        with_split_knobs(Some(0), None, None, None, || {
            use super::Tier;
            use super::admission_test::{MergePhase, with_merge_probe};
            use parking_lot::Mutex;
            use std::sync::Arc;

            let mut kb = Classifier::new();
            kb.add(horn_after_restart_doc.axioms.iter());
            let base = with_switch(false, || kb.classify(&har_limits).unwrap());

            let leaves_c = Arc::new(Mutex::new(Vec::<(
                usize,
                bool,
                bool,
                Tier,
                usize,
                usize,
                usize,
            )>::new()));
            let lc = leaves_c.clone();
            let mut kt = Classifier::new();
            kt.add(horn_after_restart_doc.axioms.iter());
            let top = with_merge_probe(
                move |phase| {
                    if let MergePhase::SplitLeafDone {
                        depth,
                        top_case,
                        consistent,
                        tier,
                        work,
                        spent,
                        neq_len,
                    } = phase
                    {
                        lc.lock()
                            .push((depth, top_case, consistent, tier, work, spent, neq_len));
                    }
                },
                || with_switch(true, || kt.classify(&har_limits).unwrap()),
            );
            assert!(base.complete && top.complete);
            assert_eq!(base.consistent, top.consistent);
            assert!(
                top.stats.dl_rooted_restarts >= 1,
                "expected merge restart in the first top-case leaf, got {}",
                top.stats.dl_rooted_restarts
            );
            let lc = leaves_c.lock().clone();
            assert!(
                lc.iter()
                    .any(|&(_, top_case, _, tier, _, _, _)| top_case && tier != Tier::Disjunctive),
                "expected a completed non-rooted (Horn/EL) top_case leaf after sibling merge restart, got {lc:?}"
            );
            assert_eq!(
                closed_subsumptions(&base.taxonomy, &har_classes),
                closed_subsumptions(&top.taxonomy, &har_classes)
            );
            for c in &har_classes {
                assert_eq!(
                    kb.describe(c).unwrap().instances,
                    kt.describe(c).unwrap().instances,
                    "instances mismatch for {c:?}"
                );
            }
        });
    });
}

/// Neon P1-1 fail-first regression: on a forked `B_eq` `top_case` leaf, a `dl_reduce`
/// decline or non-retained `Plan::Ready` fallback must abort with `split_ineligible`
/// instead of clearing `self.merge` / `self.canon_want`, setting `self.merge_disabled`,
/// and answering Horn/EL without the branch equality.
#[test]
fn forked_top_case_dl_reduce_decline_and_non_retained_never_drop_branch_equality() {
    use super::admission_test::{MergePhase, PlanKind, with_merge_probe};
    use super::{AttemptProvenance, Saturation, SplitBranchCfg};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let a = NamedIndividual::new("urn:test:a");
    let b = NamedIndividual::new("urn:test:b");

    // Part A: pure Horn leaf with HasKey and a clash only under `a == b`. When `dl_reduce`
    // declines under a tight budget, `run` must abort via `split_ineligible` rather than
    // clearing `merge`/`canon_want` and reporting the leaf consistent.
    let horn_key = parse(
        "HasKey(:K (:r) ())
         ClassAssertion(:P :a)
         ClassAssertion(:Q :b)
         DisjointClasses(:P :Q)",
    );
    let horn_refs: Vec<_> = horn_key.iter().collect();
    let mut sat = Saturation::new();
    sat.merge.union_named(&a, &b, 0, &mut |_| true).unwrap();
    sat.merge
        .build_canon(0, &Limits::default(), &mut |_| true)
        .ok()
        .expect("build_canon");
    sat.split_cfg = Some(SplitBranchCfg {
        mode: dl_rules::SplitMode::Disabled,
        probe: 0,
        top_probe: 0,
        top_probe_total: false,
        epoch: 1,
        forked: true,
        top_case: true,
        orig_individuals: Arc::default(),
        neq: Vec::new(),
    });
    let in_plan = Arc::new(AtomicBool::new(false));
    let in_plan_charge = in_plan.clone();
    let in_plan_probe = in_plan.clone();
    let outcome = Arc::new(parking_lot::Mutex::new(None));
    let outcome_probe = outcome.clone();
    let limits = Limits {
        rooted: true,
        rooted_merge: true,
        rooted_eq_split: true,
        threads: 1,
        charge: Some(Arc::new(move |_| !in_plan_charge.load(Ordering::Acquire))),
        ..Limits::default()
    };
    let result = with_merge_probe(
        move |phase| match phase {
            MergePhase::PlanStart { .. } => in_plan_probe.store(true, Ordering::Release),
            MergePhase::PlanDone { outcome, .. } => {
                in_plan_probe.store(false, Ordering::Release);
                *outcome_probe.lock() = Some(outcome);
            }
            _ => {}
        },
        || {
            sat.run(
                &horn_refs,
                None,
                0,
                &limits,
                &Arc::new(AtomicUsize::new(0)),
                &mut 0,
                false,
                AttemptProvenance::Ineligible,
            )
        },
    );
    assert_eq!(*outcome.lock(), Some(PlanKind::Declined));
    assert!(
        matches!(result, Err(Error::Memory { .. })),
        "forked top_case leaf must abort on dl_reduce decline instead of returning {result:?}"
    );
    assert!(sat.split_ineligible);
    assert!(
        !sat.merge_disabled,
        "forked top_case decline must not leak merge_disabled across sibling branches"
    );

    // Part B: non-retained `Plan::Ready` fallback (`horn_share` when `counting == false`) on
    // a forked `B_eq` `top_case` leaf must likewise abort via `split_ineligible` without
    // clearing `merge`/`canon_want` or leaking `merge_disabled`.
    let share_key = parse(
        "HasKey(:K (:r) ())
         FunctionalObjectProperty(:f)
         SubClassOf(:A ObjectUnionOf(:B :C))
         ClassAssertion(:A :a)
         ClassAssertion(:P :a)
         ClassAssertion(:Q :b)
         DisjointClasses(:P :Q)",
    );
    let share_refs: Vec<_> = share_key.iter().collect();
    let mut sat2 = Saturation::new();
    sat2.merge.union_named(&a, &b, 0, &mut |_| true).unwrap();
    sat2.merge
        .build_canon(0, &Limits::default(), &mut |_| true)
        .ok()
        .expect("build_canon");
    sat2.split_cfg = Some(SplitBranchCfg {
        mode: dl_rules::SplitMode::Disabled,
        probe: 0,
        top_probe: 0,
        top_probe_total: false,
        epoch: 1,
        forked: true,
        top_case: true,
        orig_individuals: Arc::default(),
        neq: Vec::new(),
    });
    let outcome2 = Arc::new(parking_lot::Mutex::new(None));
    let outcome2_probe = outcome2.clone();
    let limits2 = Limits {
        rooted: true,
        rooted_merge: true,
        rooted_eq_split: true,
        counting: false,
        threads: 1,
        ..Limits::default()
    };
    let result2 = with_merge_probe(
        move |phase| {
            if let MergePhase::PlanDone { outcome, .. } = phase {
                *outcome2_probe.lock() = Some(outcome);
            }
        },
        || {
            sat2.run(
                &share_refs,
                None,
                0,
                &limits2,
                &Arc::new(AtomicUsize::new(0)),
                &mut 0,
                false,
                AttemptProvenance::Ineligible,
            )
        },
    );
    assert_eq!(*outcome2.lock(), Some(PlanKind::Ready));
    assert!(
        matches!(result2, Err(Error::Memory { .. })),
        "forked top_case leaf must abort on non-retained Plan::Ready instead of returning {result2:?}"
    );
    assert!(sat2.split_ineligible);
    assert!(
        !sat2.merge_disabled,
        "forked top_case non-retained fallback must not leak merge_disabled"
    );

    // Part C: end-to-end classification through `Saturation::classify` where a root named
    // equality split shares a single-case `top_case` onto `B_eq` containing `HasKey` and
    // `dl_reduce` declines on `B_eq`. The driver must abort via `SplitExcludedAbort`
    // rather than letting `B_eq` drop `a == b` and answer as consistent in EL/Horn.
    let e2e = parse(
        "Declaration(Class(:Z))
         Declaration(Class(:G))
         Declaration(Class(:K))
         Declaration(Class(:P))
         Declaration(Class(:Q))
         Declaration(ObjectProperty(:r))
         Declaration(NamedIndividual(:a))
         Declaration(NamedIndividual(:b))
         Declaration(NamedIndividual(:c))
         Declaration(NamedIndividual(:z))
         ClassAssertion(:Z :z)
         ClassAssertion(ObjectSomeValuesFrom(owl:topObjectProperty :Z) :a)
         SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty :Z) :G)
         ClassAssertion(ObjectOneOf(:b :c) :a)
         HasKey(:K (:r) ())
         ClassAssertion(:P :a)
         ClassAssertion(:Q :b)
         DisjointClasses(:P :Q)",
    );
    let e2e_refs: Vec<_> = e2e.iter().collect();
    let saw_fork = Arc::new(AtomicBool::new(false));
    let saw_fork_probe = saw_fork.clone();
    let in_child_plan = Arc::new(AtomicBool::new(false));
    let in_child_plan_probe = in_child_plan.clone();
    let in_child_plan_charge = in_child_plan.clone();
    let saw_excluded_abort = Arc::new(AtomicBool::new(false));
    let saw_excluded_abort_probe = saw_excluded_abort.clone();
    let e2e_lim = Limits {
        rooted: true,
        rooted_merge: true,
        rooted_eq_split: true,
        threads: 1,
        charge: Some(Arc::new(move |_| {
            !in_child_plan_charge.load(Ordering::Acquire)
        })),
        ..Limits::default()
    };
    let mut sat3 = Saturation::new();
    let _e2e_res = with_merge_probe(
        move |phase| match phase {
            MergePhase::SplitFork { .. } => saw_fork_probe.store(true, Ordering::Release),
            MergePhase::PlanStart { .. } if saw_fork_probe.load(Ordering::Acquire) => {
                in_child_plan_probe.store(true, Ordering::Release);
            }
            MergePhase::PlanDone { .. } => {
                in_child_plan_probe.store(false, Ordering::Release);
            }
            MergePhase::SplitExcludedAbort { .. } => {
                saw_excluded_abort_probe.store(true, Ordering::Release);
            }
            _ => {}
        },
        || {
            with_top_cases(|| {
                with_split_knobs(Some(0), None, None, None, || {
                    sat3.classify(&e2e_refs, None, &e2e_lim)
                })
            })
        },
    );
    assert!(
        saw_fork.load(Ordering::Acquire),
        "e2e fixture must take a named equality split with single-case top sharing"
    );
    assert!(
        saw_excluded_abort.load(Ordering::Acquire),
        "e2e forked top_case dl_reduce decline must trigger SplitExcludedAbort"
    );
}

/// Sol P2-1 / Neon P2-1 fail-first regression: `SplitChoice::TopProperty` must debit
/// `excluded_copy_bytes(&self.excluded)` into the split ledger after `self.reset_empty()`,
/// so a tight `max_memory` cap refuses the top-property fork before cloning child state.
#[test]
fn top_property_handoff_charges_retained_exclusions_before_cloning() {
    use super::Saturation;
    use super::admission_test::{MergePhase, SplitAllocSite, with_merge_probe};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let pad = "e".repeat(32 * 1024);
    let body = format!(
        "{HORN_LEAF}\nFunctionalObjectProperty(:r_{pad})\nSubObjectPropertyOf(ObjectPropertyChain(:s :s) :r_{pad})"
    );
    let axioms = parse(&body);
    let refs: Vec<&AxiomKind> = axioms.iter().collect();
    let base_lim = Limits {
        threads: 1,
        counting: false,
        tierd_data: false,
        rooted: true,
        rooted_merge: true,
        rooted_eq_split: false,
        ..Limits::default()
    };

    // Confirm the planner accepts this fixture and compute its exact scratch allowance.
    let scratch = dl_top_cases::Plan::prepare(&refs, &base_lim)
        .unwrap()
        .expect("plan must accept non-simple functional role with no_top_uses")
        .scratch();

    // First run unconstrained to confirm `self.excluded` (> 32 KiB) is debited at TopHandoff.
    let handoff_prop = Arc::new(AtomicUsize::new(0));
    let handoff_prop_probe = handoff_prop.clone();
    let mut sat_meas = Saturation::new();
    let out_meas = with_merge_probe(
        move |phase| {
            if let MergePhase::SplitAlloc {
                site: SplitAllocSite::TopHandoff,
                proposed,
                admitted: true,
            } = phase
            {
                handoff_prop_probe.fetch_max(proposed, Ordering::AcqRel);
            }
        },
        || {
            with_top_cases(|| {
                with_split_knobs(Some(0), None, None, None, || {
                    sat_meas.classify(&refs, None, &base_lim).unwrap()
                })
            })
        },
    );
    assert!(!out_meas.complete);
    assert!(!sat_meas.excluded().is_empty());
    let excl_bytes = super::excluded_copy_bytes(&sat_meas.excluded);
    assert!(
        excl_bytes > 32 * 1024,
        "expected > 32 KiB retained exclusion, got {excl_bytes}"
    );
    assert!(
        handoff_prop.load(Ordering::Acquire) >= excl_bytes,
        "TopProperty TopHandoff proposed ({}) must include live self.excluded ({excl_bytes})",
        handoff_prop.load(Ordering::Acquire)
    );

    // Cap `max_memory` at `scratch + excl_bytes / 2`. During the root probe, peak memory is
    // well below `scratch`, so the probe reaches `STOP_SPLIT`. At `TopProperty`, outer ledger
    // bytes without `self.excluded` are only a few KiB, so omitting `self.excluded` admits
    // `scratch` and clones child frames, whereas debiting `self.excluded` refuses BEFORE any
    // child frame starts.
    let cap = scratch + excl_bytes / 2;
    let after_stop = Arc::new(AtomicBool::new(false));
    let after_stop_probe = after_stop.clone();
    let post_stop_plans = Arc::new(AtomicUsize::new(0));
    let post_stop_plans_probe = post_stop_plans.clone();
    let capped_lim = Limits {
        max_memory: Some(cap),
        ..base_lim
    };
    let mut sat_cap = Saturation::new();
    let out_cap = with_merge_probe(
        move |phase| match phase {
            MergePhase::SatStop { stop, .. } if stop == super::saturate::STOP_SPLIT => {
                after_stop_probe.store(true, Ordering::Release);
            }
            MergePhase::PlanStart { .. } if after_stop_probe.load(Ordering::Acquire) => {
                post_stop_plans_probe.fetch_add(1, Ordering::AcqRel);
            }
            _ => {}
        },
        || {
            with_top_cases(|| {
                with_split_knobs(Some(0), None, None, None, || {
                    sat_cap.classify(&refs, None, &capped_lim)
                })
            })
        },
    );
    assert!(
        after_stop.load(Ordering::Acquire),
        "fixture must reach STOP_SPLIT (TopProperty)"
    );
    match out_cap {
        Err(Error::Memory { .. }) => {}
        Ok(out) => {
            assert!(
                out.stats.dl_over_budget && out.stats.outside_el.taken == 0 && !out.complete,
                "tight max_memory during TopProperty handoff must refuse Tier D split (dl_over_budget=true), got {out:?}"
            );
        }
        Err(other) => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(
        post_stop_plans.load(Ordering::Acquire),
        0,
        "TopProperty must refuse BEFORE cloning children and starting any child run"
    );
}

/// Neon P2-2 & P3-2 regressions: tight-budget `Error::Memory` refusal in `clone_split_neq`
/// and single-case hub-free sharing, plus caching of single-case range-membership checks.
#[test]
fn tight_budget_refuses_clone_split_neq_and_single_case_sharing() {
    use super::admission_test::{MergePhase, SplitAllocSite, with_merge_probe};
    use super::{Saturation, SplitLedger, clone_split_neq};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    // Part A: `clone_split_neq` pre-admits exact byte cost and refuses cleanly under tight cap.
    let pair = vec![(
        NamedIndividual::new("urn:test:a"),
        NamedIndividual::new("urn:test:b"),
    )];
    let exact_est = std::mem::size_of::<(NamedIndividual, NamedIndividual)>()
        + pair[0].0.as_str().len()
        + pair[0].1.as_str().len();
    let tight_lim = Limits {
        max_memory: Some(exact_est - 1),
        ..Limits::default()
    };
    let admitted = Arc::new(AtomicUsize::new(0));
    let ledger = SplitLedger {
        held_base: 0,
        live: AtomicUsize::new(0),
        canon: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
        admitted: &admitted,
        limits: &tight_lim,
        lock: parking_lot::Mutex::new(()),
    };
    let saw_refused = Arc::new(AtomicBool::new(false));
    let saw_refused_probe = saw_refused.clone();
    let cloned = with_merge_probe(
        move |phase| {
            if matches!(
                phase,
                MergePhase::SplitAlloc {
                    site: SplitAllocSite::TopCloneNeq,
                    admitted: false,
                    ..
                }
            ) {
                saw_refused_probe.store(true, Ordering::Release);
            }
        },
        || clone_split_neq(&pair, &ledger),
    );
    assert!(
        cloned.is_err(),
        "clone_split_neq must refuse when max_memory is below exact byte cost"
    );
    assert!(saw_refused.load(Ordering::Acquire));

    // Also verify end-to-end sub-branch TopProperty fallback hits `TopCloneNeq` with non-empty neq.
    let subbranch_axioms = parse(
        "Declaration(Class(:A))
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
         ClassAssertion(:A :a)",
    );
    let sub_refs: Vec<_> = subbranch_axioms.iter().collect();
    let saw_clone_neq = Arc::new(AtomicUsize::new(0));
    let saw_clone_neq_probe = saw_clone_neq.clone();
    let sub_lim = Limits {
        threads: 1,
        rooted: true,
        rooted_merge: true,
        rooted_eq_split: true,
        dl_work: Some(524_288),
        ..Limits::default()
    };
    dl_rules::with_shared_facts_override(true, || {
        with_split_knobs(Some(0), None, None, None, || {
            let mut sat = Saturation::new();
            let out = with_merge_probe(
                move |phase| {
                    if let MergePhase::SplitAlloc {
                        site: SplitAllocSite::TopCloneNeq,
                        proposed,
                        admitted: true,
                    } = phase
                    {
                        saw_clone_neq_probe.fetch_max(proposed, Ordering::AcqRel);
                    }
                },
                || with_top_cases(|| sat.classify(&sub_refs, None, &sub_lim).unwrap()),
            );
            assert!(out.complete);
            assert!(
                saw_clone_neq.load(Ordering::Acquire) > 0,
                "sub-branch TopProperty fallback must pre-admit non-empty neq via TopCloneNeq"
            );
        });
    });

    // Part B: tight-budget `Error::Memory` refusal in single-case hub-free sharing.
    let single_axioms = parse(
        "Declaration(Class(:A))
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
         SubClassOf(ObjectIntersectionOf(:A :B) :C)",
    );
    let single_refs: Vec<_> = single_axioms.iter().collect();
    let single_proposed = Arc::new(AtomicUsize::new(0));
    let single_proposed_probe = single_proposed.clone();
    dl_rules::with_shared_facts_override(true, || {
        with_split_knobs(Some(0), None, None, None, || {
            let mut sat = Saturation::new();
            let out = with_merge_probe(
                move |phase| {
                    if let MergePhase::SplitAlloc {
                        site: SplitAllocSite::TopSingleCaseScratch,
                        proposed,
                        admitted: true,
                    } = phase
                    {
                        single_proposed_probe.fetch_max(proposed, Ordering::AcqRel);
                    }
                },
                || with_top_cases(|| sat.classify(&single_refs, None, &sub_lim).unwrap()),
            );
            assert!(out.complete);
            let prop = single_proposed.load(Ordering::Acquire);
            assert!(prop > 0, "expected TopSingleCaseScratch admission");

            let refused = Arc::new(AtomicBool::new(false));
            let refused_probe = refused.clone();
            let capped = Limits {
                max_memory: Some(prop - 1),
                ..sub_lim.clone()
            };
            let mut sat_cap = Saturation::new();
            let res = with_merge_probe(
                move |phase| {
                    if matches!(
                        phase,
                        MergePhase::SplitAlloc {
                            site: SplitAllocSite::TopSingleCaseScratch,
                            admitted: false,
                            ..
                        }
                    ) {
                        refused_probe.store(true, Ordering::Release);
                    }
                },
                || with_top_cases(|| sat_cap.classify(&single_refs, None, &capped)),
            );
            match res {
                Err(Error::Memory { .. }) => {}
                Ok(out) => {
                    assert!(
                        out.stats.dl_over_budget
                            && out.stats.outside_el.taken == 0
                            && !out.complete,
                        "single-case sharing under max_memory={} must refuse Tier D split, got {out:?}",
                        prop - 1
                    );
                }
                Err(other) => panic!("unexpected error: {other:?}"),
            }
            assert!(
                refused.load(Ordering::Acquire),
                "refusal must occur at TopSingleCaseScratch"
            );
        });
    });

    // Part C (Neon P3-2): when `plan.leaves() == 1` has range-membership splits (`members > 1`),
    // single-case hub-free eligibility is cached so repeated equality splits do not recompute it.
    let multi_member_axioms = parse(
        "Declaration(Class(:C))
         Declaration(Class(:S))
         Declaration(Class(:D))
         Declaration(Class(:B))
         Declaration(ObjectProperty(:r0))
         Declaration(NamedIndividual(:a))
         Declaration(NamedIndividual(:b))
         Declaration(NamedIndividual(:c))
         Declaration(NamedIndividual(:d))
         SubClassOf(owl:Thing ObjectAllValuesFrom(:r0 :C))
         SubClassOf(:C ObjectOneOf(:a))
         SubClassOf(ObjectAllValuesFrom(:r0 :S) :D)
         ClassAssertion(:B :a)
         ClassAssertion(ObjectSomeValuesFrom(owl:topObjectProperty :B) :a)
         ClassAssertion(ObjectOneOf(:a :b) :c)
         ClassAssertion(ObjectOneOf(:a :b) :d)",
    );
    let mm_refs: Vec<_> = multi_member_axioms.iter().collect();
    let mm_plan = dl_top_cases::Plan::prepare(&mm_refs, &sub_lim)
        .unwrap()
        .expect("plan eligible");
    assert_eq!(mm_plan.leaves(), 1);
    let checks = Arc::new(AtomicUsize::new(0));
    let checks_probe = checks.clone();
    dl_rules::with_shared_facts_override(true, || {
        with_split_knobs(Some(0), None, Some(2), Some(8), || {
            let mut sat = Saturation::new();
            let out = with_merge_probe(
                move |phase| {
                    if matches!(
                        phase,
                        MergePhase::SplitAlloc {
                            site: SplitAllocSite::TopSingleCaseScratch,
                            ..
                        }
                    ) {
                        checks_probe.fetch_add(1, Ordering::AcqRel);
                    }
                },
                || with_top_cases(|| sat.classify(&mm_refs, None, &sub_lim).unwrap()),
            );
            assert!(out.complete);
            assert!(
                out.stats.dl_rooted_splits >= 2,
                "fixture must perform multiple equality splits, got {}",
                out.stats.dl_rooted_splits
            );
            assert_eq!(
                checks.load(Ordering::Acquire),
                1,
                "single-case range-membership check must be cached after the first equality split"
            );
        });
    });
}
