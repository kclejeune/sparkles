use super::*;
use crate::handles::ontology::classify::ClassifyRequest;
use serde_json::json;
use sparkles_owl::ObjectProperty;
use sparkles_owl::classify::Classifier;
use std::sync::Arc;

fn ex(local: &str) -> String {
    format!("http://ex.org/{local}")
}

fn c(local: &str) -> Class {
    Class::new(ex(local))
}

/// A dataset whose default graph holds the axioms of a functional-style document.
fn dataset(axioms: &str) -> Dataset {
    let doc = sparkles_owl::ofn_read::parse(&format!(
        "Prefix(:=<http://ex.org/>) Ontology(<http://ex.org/o> {axioms})"
    ))
    .unwrap();
    let ds = Dataset::memory();
    ds.update(
        "PREFIX : <http://ex.org/> INSERT DATA { :o a <http://www.w3.org/2002/07/owl#Ontology> }",
    )
    .unwrap();
    ds.ontology()
        .graph("default")
        .edit(|e| {
            for ax in &doc.axioms {
                e.add(ax.clone())?;
            }
            Ok(())
        })
        .unwrap();
    ds
}

fn query(ds: &Dataset, text: &str) -> DlQueryAnswer {
    let h = ds.ontology();
    let req = OntologyRequest::default();
    let opts = h.anchored(&Default::default()).unwrap();
    let o = h.open(&req, &opts).unwrap();
    let e = match h
        .parse_manchester(&o, text, What::ClassExpression, &opts)
        .unwrap()
    {
        Parsed::ClassExpression(e) => e,
        _ => unreachable!(),
    };
    h.dl_query_opened(o, &req, &DlQueryRequest::new(e), &opts)
        .unwrap()
}

const UNI: &str = "
    Declaration(Class(:Person)) Declaration(Class(:Professor)) Declaration(Class(:Course))
    Declaration(Class(:Teacher)) Declaration(Class(:Student)) Declaration(Class(:Lecturer))
    Declaration(Class(:Department)) Declaration(Class(:Unicorn))
    Declaration(ObjectProperty(:teaches)) Declaration(ObjectProperty(:partOf))
    AnnotationAssertion(rdfs:label :teaches \"teaches\")
    AnnotationAssertion(rdfs:label :Course \"Course\")
    SubClassOf(:Professor :Person)
    SubClassOf(:Professor ObjectSomeValuesFrom(:teaches :Course))
    SubClassOf(:Lecturer :Person)
    SubClassOf(:Lecturer ObjectSomeValuesFrom(:teaches :Course))
    SubClassOf(:Student :Person)
    EquivalentClasses(:Teacher ObjectIntersectionOf(:Person ObjectSomeValuesFrom(:teaches :Course)))
    SubClassOf(:Unicorn ObjectIntersectionOf(:Professor :Student))
    DisjointClasses(:Professor :Student)
    ClassAssertion(:Professor :ada)
    ObjectPropertyAssertion(:teaches :bob :logic)
    ClassAssertion(:Course :logic)
    ClassAssertion(:Person :bob)
";

#[test]
fn el_answers_from_the_kept_classifier() {
    let ds = dataset(UNI);
    let a = query(&ds, "Person and teaches some Course");
    assert_eq!(a.reasoning.engine, DlEngine::El);
    assert!(a.reasoning.complete, "{:?}", a.reasoning.gaps);
    assert!(a.incremental);
    assert_eq!(a.satisfiable, Some(true));
    assert_eq!(a.equivalents, Some(vec![c("Teacher")]));
    assert_eq!(a.direct_superclasses, Some(vec![c("Person")]));
    assert_eq!(a.superclasses, Some(vec![c("Person"), Class::thing()]));
    assert_eq!(
        a.direct_subclasses,
        Some(vec![c("Lecturer"), c("Professor")])
    );
    assert_eq!(a.subclasses, Some(vec![c("Lecturer"), c("Professor")]));
    // the instances come from a classification with the assertions
    assert_eq!(
        a.instances,
        Some(vec![
            Individual::named(ex("ada")),
            Individual::named(ex("bob"))
        ])
    );
    assert_eq!(a.consistent, Some(true));
    // an unsatisfiable expression is equivalent to owl:Nothing
    let u = query(&ds, "Professor and Student");
    assert_eq!(u.satisfiable, Some(false));
    assert_eq!(u.equivalents, Some(vec![c("Unicorn"), Class::nothing()]));
    assert_eq!(u.subclasses, Some(vec![]));
}

#[test]
fn a_query_leaves_the_kept_classification_as_it_was() {
    let ds = dataset(UNI);
    let h = ds.ontology();
    let req = OntologyRequest::default();
    // the dataset keeps the classification of the terminology alone
    let tbox = ClassifyRequest {
        assertions: false,
        ..Default::default()
    };
    let before = h.classify(&req, &tbox, &Default::default()).unwrap();
    for text in [
        "teaches some Course",
        "Person and teaches some Course",
        "Thing",
    ] {
        query(&ds, text);
    }
    let after = h.classify(&req, &tbox, &Default::default()).unwrap();
    assert!(after.reused);
    assert_eq!(
        before.classification.taxonomy.axioms(),
        after.classification.taxonomy.axioms()
    );
    // a classification at a later commit, after queries, equals a full one
    ds.update("PREFIX : <http://ex.org/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> INSERT DATA { :Lecturer rdfs:subClassOf :Teacher }")
        .unwrap();
    query(&ds, "teaches some Course");
    let later = h
        .classify(&req, &ClassifyRequest::default(), &Default::default())
        .unwrap();
    let opened = h.open(&req, &Default::default()).unwrap();
    let mut full = Classifier::of(opened.ontology.axioms.keys());
    let full = full.classify(&Default::default()).unwrap();
    assert_eq!(
        later.classification.taxonomy.axioms(),
        full.taxonomy.axioms()
    );
    assert!(
        !later
            .classification
            .taxonomy
            .classes()
            .any(|k| k.as_str() == QUERY_CLASS)
    );
}

#[test]
fn el_answers_match_the_taxonomy_for_every_named_class() {
    let ds = dataset(&format!(
        "{UNI}
         SubObjectPropertyOf(ObjectPropertyChain(:teaches :partOf) :teaches)
         TransitiveObjectProperty(:partOf)
         SubClassOf(:Course ObjectSomeValuesFrom(:partOf :Department))
         EquivalentClasses(:DeptTeacher ObjectSomeValuesFrom(:teaches :Department))
         EquivalentClasses(:Tutor :Teacher)"
    ));
    let h = ds.ontology();
    let req = OntologyRequest::default();
    let cl = h
        .classify(&req, &ClassifyRequest::default(), &Default::default())
        .unwrap();
    let t = &cl.classification.taxonomy;
    let firsts = |ns: Vec<usize>| -> Vec<Class> {
        let mut v: Vec<Class> = ns
            .into_iter()
            .flat_map(|n| t.node(n).classes.clone())
            .collect();
        v.sort();
        v
    };
    for class in t.classes().cloned().collect::<Vec<_>>() {
        if t.is_unsatisfiable(&class) {
            continue;
        }
        let a = query(&ds, &format!("<{}>", class.as_str()));
        let n = t.node_of(&class).unwrap();
        // the equivalents of the expression `<C>` include C itself
        let mut eq: Vec<Class> = t.equivalents(&class).to_vec();
        eq.sort();
        assert_eq!(a.equivalents.as_ref().unwrap(), &eq, "{class:?}");
        assert_eq!(
            a.direct_superclasses.as_ref().unwrap(),
            &firsts(t.node(n).parents.clone()),
            "{class:?}"
        );
        assert_eq!(
            a.superclasses.as_ref().unwrap(),
            &firsts(t.ancestors(n)),
            "{class:?}"
        );
        assert_eq!(
            a.direct_subclasses.as_ref().unwrap(),
            &firsts(t.node(n).children.clone()),
            "{class:?}"
        );
        assert_eq!(
            a.subclasses.as_ref().unwrap(),
            &firsts(t.descendants(n)),
            "{class:?}"
        );
    }
}

#[test]
fn a_range_that_meets_an_individual_reaches_it() {
    // range(r) = C and r(a, b) put b in C, so Y ⊑ ∃s.{b} ⊑ ∃s.C with the assertions,
    // which the class answers do not read, and the terminology alone leaves b out of C
    let ds = dataset(
        "Declaration(Class(:C)) Declaration(Class(:Y)) Declaration(ObjectProperty(:r)) Declaration(ObjectProperty(:s))
         ObjectPropertyRange(:r :C)
         ObjectPropertyAssertion(:r :a :b)
         SubClassOf(:Y ObjectHasValue(:s :b))",
    );
    let a = query(&ds, "s some C");
    assert_eq!(a.reasoning.engine, DlEngine::El);
    assert_eq!(a.subclasses, Some(vec![]));
    assert!(a.reasoning.complete, "{:?}", a.reasoning.gaps);
    assert_eq!(a.reasoning.instances_complete, Some(true));
    // with the assertions, b is in C and an individual that reaches b is in ∃s.C
    let ds = dataset(
        "Declaration(Class(:C)) Declaration(ObjectProperty(:r)) Declaration(ObjectProperty(:s))
         ObjectPropertyRange(:r :C)
         ObjectPropertyAssertion(:r :a :b)
         ObjectPropertyAssertion(:s :d :b)",
    );
    let a = query(&ds, "s some C");
    assert!(a.reasoning.complete, "{:?}", a.reasoning.gaps);
    assert_eq!(a.instances, Some(vec![Individual::named(ex("d"))]));
}

#[test]
fn a_query_class_with_individuals_and_nominals_reads_its_world() {
    // T ≡ ∃r.{b} ⊓ ∃s.{b} puts b in C by range(r) = C where T has an instance, so
    // T ⊑ ∃s.C ≡ X holds in T's world only, and an expression below T is below X
    let ds = dataset(
        "Declaration(Class(:C)) Declaration(Class(:X)) Declaration(Class(:Y)) Declaration(Class(:T))
         Declaration(Class(:W)) Declaration(ObjectProperty(:r)) Declaration(ObjectProperty(:s))
         SubClassOf(:Y ObjectHasValue(:r :b))
         ObjectPropertyRange(:r :C)
         EquivalentClasses(:X ObjectSomeValuesFrom(:s :C))
         EquivalentClasses(:T ObjectIntersectionOf(ObjectHasValue(:r :b) ObjectHasValue(:s :b)))
         SubClassOf(:W ObjectHasValue(:s :b))
         ObjectPropertyAssertion(:s :d :b)",
    );
    let a = query(&ds, "Y and s value b");
    assert!(a.reasoning.complete, "{:?}", a.reasoning.gaps);
    assert_eq!(
        a.superclasses,
        Some(vec![c("T"), c("X"), c("Y"), Class::thing()])
    );
    assert_eq!(a.direct_superclasses, Some(vec![c("T"), c("Y")]));
    // d reaches b, which is in C only where something is in T, as d is not
    assert_eq!(a.instances, Some(vec![]));
    let x = query(&ds, "s some C");
    assert_eq!(x.equivalents, Some(vec![c("X")]));
    assert_eq!(x.subclasses, Some(vec![c("T")]));
    assert_eq!(x.instances, Some(vec![]));
    let b = query(&ds, "{b}");
    assert_eq!(b.superclasses, Some(vec![Class::thing()]));
    assert_eq!(b.instances, Some(vec![Individual::named(ex("b"))]));
    let s = query(&ds, "s value b");
    assert_eq!(s.subclasses, Some(vec![c("T"), c("W")]));
    assert_eq!(s.instances, Some(vec![Individual::named(ex("d"))]));
}

#[test]
fn outside_el_the_rl_rules_answer_by_demand() {
    let ds = dataset(
        "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:D)) Declaration(Class(:E))
         Declaration(ObjectProperty(:p))
         SubClassOf(:A :B)
         SubClassOf(:D :B)
         ClassAssertion(:A :x)
         ClassAssertion(:D :y)
         ObjectPropertyAssertion(:p :z :x)",
    );
    let a = query(&ds, "A or D");
    assert_eq!(a.reasoning.engine, DlEngine::Rl);
    assert!(
        a.reasoning.why.contains("outside OWL 2 EL"),
        "{}",
        a.reasoning.why
    );
    assert!(!a.reasoning.complete);
    assert_eq!(a.subclasses, Some(vec![c("A"), c("D")]));
    assert_eq!(a.direct_subclasses, Some(vec![c("A"), c("D")]));
    assert_eq!(
        a.instances,
        Some(vec![Individual::named(ex("x")), Individual::named(ex("y"))])
    );
    assert_eq!(a.reasoning.instances_complete, Some(true));
    assert_eq!(a.satisfiable, None);
    // an expression the RL rules take only as a subclass is reported for the
    // superclasses
    assert!(
        a.reasoning
            .gaps
            .iter()
            .any(|g| g.axiom.is_none() && g.message.contains("superclass")),
        "{:?}",
        a.reasoning.gaps
    );
    let only = query(&ds, "p only A");
    assert_eq!(only.reasoning.engine, DlEngine::Rl);
    // an ontology with an axiom outside OWL 2 EL is answered by the RL rules too
    let ds = dataset(
        "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(ObjectProperty(:p))
         SubClassOf(:A ObjectAllValuesFrom(:p :B))
         SubClassOf(:B :A)",
    );
    let a = query(&ds, "B");
    assert_eq!(a.reasoning.engine, DlEngine::Rl);
    assert!(a.reasoning.why.contains("1 axiom"), "{}", a.reasoning.why);
    assert_eq!(a.superclasses, Some(vec![c("A"), Class::thing()]));
}

#[test]
fn the_reasoning_can_be_named() {
    let ds = dataset(UNI);
    let h = ds.ontology();
    let mut q = DlQueryRequest::new(ClassExpression::some(
        ObjectProperty::new(ex("teaches")),
        c("Course"),
    ));
    q.reasoning = DlReasoning::Rl;
    q.answers = DlAnswers::none();
    q.answers.set("subclasses").unwrap();
    let a = h
        .dl_query(&OntologyRequest::default(), &q, &Default::default())
        .unwrap();
    assert_eq!(a.reasoning.engine, DlEngine::Rl);
    assert!(a.equivalents.is_none() && a.instances.is_none());
    // the RL rules derive the subsumptions through the told existentials
    let subs = a.subclasses.unwrap();
    assert!(
        subs.contains(&c("Professor")) && subs.contains(&c("Teacher")),
        "{subs:?}"
    );
    q.reasoning = DlReasoning::El;
    q.expression = ClassExpression::all(ObjectProperty::new(ex("teaches")), c("Course"));
    let e = h
        .dl_query(&OntologyRequest::default(), &q, &Default::default())
        .err()
        .unwrap();
    assert!(e.to_string().contains("outside OWL 2 EL"), "{e}");
}

#[test]
fn manchester_errors_carry_their_span_and_candidates() {
    let ds = dataset(
        "Declaration(Class(:Course)) Declaration(Class(<http://other.org/Course>))
         Declaration(ObjectProperty(:teaches))",
    );
    let h = ds.ontology();
    let o = h
        .open(&OntologyRequest::default(), &Default::default())
        .unwrap();
    let e = h
        .parse_manchester(
            &o,
            "teaches some Course",
            What::ClassExpression,
            &Default::default(),
        )
        .unwrap_err();
    let Error::Component(c) = &e else {
        panic!("{e:?}")
    };
    assert_eq!(c.code, "invalid-manchester");
    let f = c
        .source
        .as_ref()
        .unwrap()
        .downcast_ref::<ManchesterFailure>()
        .unwrap();
    let j = f.json();
    assert_eq!(j["reason"], "ambiguous");
    assert_eq!(
        (j["start"].clone(), j["end"].clone()),
        (json!(13), json!(19))
    );
    assert_eq!(j["candidates"].as_array().unwrap().len(), 2);
}

#[test]
fn the_wire_operations_answer() {
    let ds = dataset(UNI);
    let j = crate::handles::ontology::wire::call(
        &ds,
        "dlQuery",
        &json!({"expression": "teaches some Course", "answers": ["subclasses", "equivalents"]}),
        &Default::default(),
    )
    .unwrap();
    assert_eq!(j["reasoning"]["engine"], "el");
    assert_eq!(j["expression"]["manchester"], "teaches some Course");
    assert_eq!(
        j["subclasses"],
        json!([ex("Lecturer"), ex("Professor"), ex("Teacher")])
    );
    assert!(j.get("instances").is_none());
    assert_eq!(j["counts"]["subclasses"], 3);
    let p = crate::handles::ontology::wire::call(
        &ds,
        "parse",
        &json!({"text": "Professor SubClassOf teaches some Course", "as": "axiom"}),
        &Default::default(),
    )
    .unwrap();
    assert_eq!(p["value"]["type"], "SubClassOf");
    // a bare local name reads, and the dataset has no prefix for the IRI it renders
    assert_eq!(
        p["manchester"],
        "<http://ex.org/Professor> SubClassOf teaches some Course"
    );
    let e = crate::handles::ontology::wire::call(
        &ds,
        "dlQuery",
        &json!({"expression": "teaches some", }),
        &Default::default(),
    )
    .unwrap_err();
    assert!(e.to_string().contains("characters 12 to 12"), "{e}");
}

/// A query of Manchester `text` with the engine, the answers and the options given.
fn query_with(
    ds: &Dataset,
    text: &str,
    reasoning: DlReasoning,
    answers: &[&str],
    opts: &QueryOptions,
) -> Result<AdmittedDlQueryAnswer> {
    let h = ds.ontology();
    let req = OntologyRequest::default();
    let opts = h.anchored(opts)?;
    let o = h.open(&req, &opts)?;
    let e = match h.parse_manchester(&o, text, What::ClassExpression, &opts)? {
        Parsed::ClassExpression(e) => e,
        _ => unreachable!(),
    };
    let mut q = DlQueryRequest::new(e);
    q.reasoning = reasoning;
    q.answers = DlAnswers::none();
    for a in answers {
        q.answers.set(a)?;
    }
    h.dl_query_opened_admitted(o, &req, &q, &opts)
}

#[test]
fn the_rl_copy_is_charged_to_the_memory_grant() {
    let ds = dataset("Declaration(Class(:A)) SubClassOf(:A ObjectUnionOf(:B :C))");
    let pool = sparkles_core::sparql::pool::QueryPool::new(1024);
    let grant = Arc::new(pool.try_grant(1024).unwrap());
    let opts = QueryOptions {
        grant: Some(grant.clone()),
        ..Default::default()
    };
    let Err(e) = query_with(&ds, "A", DlReasoning::Rl, &["superclasses"], &opts) else {
        panic!("an exhausted grant answered");
    };
    assert!(
        matches!(
            e,
            Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::ServerMemory,
                ..
            })
        ),
        "{e}"
    );
    // a grant large enough is charged while the copy lives and released after
    let pool = sparkles_core::sparql::pool::QueryPool::new(64 << 20);
    let grant = Arc::new(pool.try_grant(64 << 20).unwrap());
    let opts = QueryOptions {
        grant: Some(grant.clone()),
        ..Default::default()
    };
    query_with(&ds, "A", DlReasoning::Rl, &["superclasses"], &opts).unwrap();
    assert_eq!(grant.used(), 0);
}

#[test]
fn a_chain_of_four_gives_the_rl_instances() {
    // prp-spo2 covers chains of every length, so r(a, e) and the domain C are derived
    // for a chain of four and no gap is reported for the chain
    let ds = dataset(
        "Declaration(Class(:C)) Declaration(ObjectProperty(:r))
         Declaration(ObjectProperty(:p1)) Declaration(ObjectProperty(:p2))
         Declaration(ObjectProperty(:p3)) Declaration(ObjectProperty(:p4))
         SubObjectPropertyOf(ObjectPropertyChain(:p1 :p2 :p3 :p4) :r)
         ObjectPropertyDomain(:r :C)
         ObjectPropertyAssertion(:p1 :a :b) ObjectPropertyAssertion(:p2 :b :c)
         ObjectPropertyAssertion(:p3 :c :d) ObjectPropertyAssertion(:p4 :d :e)",
    );
    let a = query_with(
        &ds,
        "C",
        DlReasoning::Rl,
        &["instances"],
        &Default::default(),
    )
    .unwrap();
    assert_eq!(a.instances, Some(vec![Individual::named(ex("a"))]));
    assert!(
        !a.reasoning
            .gaps
            .iter()
            .any(|g| g.rule.as_deref() == Some("prp-spo2")),
        "{:?}",
        a.reasoning.gaps
    );
}

#[test]
fn rl_superclasses_alone_leave_out_the_class_itself() {
    let ds = dataset("Declaration(Class(:A)) Declaration(Class(:B)) SubClassOf(:A :B)");
    let a = query_with(
        &ds,
        "A",
        DlReasoning::Rl,
        &["superclasses", "directSuperclasses"],
        &Default::default(),
    )
    .unwrap();
    assert_eq!(a.direct_superclasses, Some(vec![c("B")]));
    assert!(!a.superclasses.as_ref().unwrap().contains(&c("A")));
    assert_eq!(a.equivalents, None);
}

#[test]
fn a_declared_individual_is_an_instance_of_what_holds_for_everything() {
    let ds = dataset(
        "Declaration(Class(:A)) Declaration(NamedIndividual(:a))
         SubClassOf(<http://www.w3.org/2002/07/owl#Thing> :A)",
    );
    let a = query_with(
        &ds,
        "A",
        DlReasoning::El,
        &["instances"],
        &Default::default(),
    )
    .unwrap();
    assert_eq!(a.instances, Some(vec![Individual::named(ex("a"))]));
}

#[test]
fn names_only_assertions_hold_are_read() {
    // :k is a class and, through an assertion only, an individual too
    let ds = dataset(
        "Declaration(Class(:C)) Declaration(Class(:k)) Declaration(ObjectProperty(:p))
         ClassAssertion(:C :a) ObjectPropertyAssertion(:p :a :b) ObjectPropertyAssertion(:p :b :k)
         AnnotationAssertion(rdfs:label :b \"Ada Lovelace\")
         ObjectPropertyAssertion(:p :a <http://ex.org/ΟΣ>)",
    );
    for text in [
        "p value a",
        "p value b",
        "p value b and p value k",
        "k and p value k",
        // the lookup's own rules: names in another case, and labels with escapes
        "p value B",
        "p value 'Ada Lovelace'",
        "p value 'Ada\\u0020Lovelace'",
        // a final sigma lowers differently from the letter alone
        "p value ΟΣ",
        "p value ος",
    ] {
        let a = query_with(
            &ds,
            text,
            DlReasoning::Auto,
            &["subclasses"],
            &Default::default(),
        )
        .unwrap_or_else(|e| panic!("{text}: {e}"));
        assert_eq!(a.reasoning.engine, DlEngine::El, "{text}");
    }
    let Err(e) = query_with(
        &ds,
        "p value nobody",
        DlReasoning::Auto,
        &[],
        &Default::default(),
    ) else {
        panic!("an unknown individual read");
    };
    assert!(e.to_string().contains("nobody"), "{e}");
}

#[test]
fn a_name_many_assertions_share_reads_as_ambiguous_within_a_bound() {
    // one entity, then two per assertion, so the bound falls inside an assertion
    let members: String = (0..200)
        .map(|n| {
            format!(
                "ObjectPropertyAssertion(:q <http://ex.org/g/{}/member> <http://ex.org/g/{}/member>) ",
                2 * n,
                2 * n + 1
            )
        })
        .collect();
    let ds = dataset(&format!(
        "Declaration(Class(:C)) Declaration(ObjectProperty(:p)) Declaration(ObjectProperty(:q))
         ClassAssertion(:C <http://ex.org/g/x/member>) {members}"
    ));
    let h = ds.ontology();
    let opts = h.anchored(&Default::default()).unwrap();
    let o = h.open(&OntologyRequest::default(), &opts).unwrap();
    let Err(Error::Component(c)) =
        h.parse_manchester(&o, "p value member", What::ClassExpression, &opts)
    else {
        panic!("a name 401 individuals share read");
    };
    let j = c
        .source
        .as_ref()
        .unwrap()
        .downcast_ref::<ManchesterFailure>()
        .unwrap()
        .json();
    assert_eq!(j["reason"], "ambiguous");
    let n = j["candidates"].as_array().unwrap().len();
    assert!((2..=256).contains(&n), "{n} candidates");
}

#[test]
fn a_query_refused_threads_leaves_the_kept_state_as_it_was() {
    let ds = dataset(
        "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:Z)) SubClassOf(:A :B)",
    );
    let h = ds.ontology();
    let req = OntologyRequest::default();
    let c = |s: &str| Class::new(format!("http://ex.org/{s}"));
    let a = h
        .classify(&req, &ClassifyRequest::default(), &Default::default())
        .unwrap();
    assert!(a.classification.taxonomy.is_subclass(&c("A"), &c("B")));
    ds.update(
        "PREFIX : <http://ex.org/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
         DELETE DATA { :A rdfs:subClassOf :B }",
    )
    .unwrap();
    // a query whose wait for threads ends at the deadline gives the saturation nothing
    crate::handles::ontology::classify::REFUSE_ADMISSION.with(|r| r.set(true));
    let Err(e) = query_with(
        &ds,
        "Z",
        DlReasoning::Auto,
        &["subclasses"],
        &Default::default(),
    ) else {
        panic!("a refused query answered");
    };
    assert!(matches!(e, Error::Timeout), "{e}");
    let b = h
        .classify(&req, &ClassifyRequest::default(), &Default::default())
        .unwrap();
    assert!(!b.classification.taxonomy.is_subclass(&c("A"), &c("B")));
    let q = query(&ds, "B");
    assert_eq!(q.subclasses, Some(vec![]));
}

#[test]
fn the_kept_taxonomy_counts_beside_a_query_saturation() {
    let ds = dataset(UNI);
    let h = ds.ontology();
    // the dataset keeps the classification of the terminology alone
    h.classify(
        &OntologyRequest::default(),
        &ClassifyRequest {
            assertions: false,
            ..Default::default()
        },
        &Default::default(),
    )
    .unwrap();
    let kept = || {
        ds.state()
            .classify_cache
            .lock()
            .slot(false, false)
            .entry
            .as_ref()
            .map(|e| e.taxonomy_memory())
    };
    let before = kept().unwrap();
    assert!(before > 0);
    query(&ds, "teaches some Course");
    assert_eq!(kept(), Some(before));
}

#[test]
fn dl663_dataset_dl_query_returns_the_named_source() {
    let ds = dataset(
        "Declaration(ObjectProperty(:r)) Declaration(ObjectProperty(:t))
         Declaration(Class(:C)) Declaration(Class(:D))
         Declaration(NamedIndividual(:a)) Declaration(NamedIndividual(:b))
         Declaration(NamedIndividual(:c))
         SubObjectPropertyOf(ObjectPropertyChain(:r owl:topObjectProperty) :t)
         ObjectPropertyDomain(:t :D)
         ObjectPropertyAssertion(:r :a :b)
         ClassAssertion(:C :c)",
    );
    let answer = query(&ds, "D");
    assert_eq!(answer.reasoning.engine, DlEngine::El);
    assert!(!answer.reasoning.complete);
    assert_eq!(answer.reasoning.instances_complete, Some(false));
    assert!(matches!(&answer.reasoning.gaps[..], [gap] if gap.partial
        && gap.message == "used in part: property chains through the top object property"));
    assert_eq!(
        answer.instances,
        Some(vec![Individual::named(ex("a"))]),
        "dl663 missing: Dataset DL query source instance",
    );
    // EL-only mode reproduces ELK and omits the top-chain domain projection.
    let h = ds.ontology();
    let req = OntologyRequest::default();
    let mut q = DlQueryRequest::new(ClassExpression::Class(c("D")));
    q.el_only = true;
    let elk = h.dl_query(&req, &q, &Default::default()).unwrap();
    assert_eq!(elk.reasoning.engine, DlEngine::El);
    assert!(elk.reasoning.el_only);
    assert!(!elk.reasoning.complete);
    assert_eq!(elk.instances, Some(vec![]));
    println!("dl663 ok: Dataset DL query source instance");
}

#[test]
fn el_only_dl_query_reproduces_elk_and_keeps_full_cache_intact() {
    let ds = dataset(
        "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C)) Declaration(Class(:D))
         Declaration(ObjectProperty(:r))
         SubClassOf(:A ObjectSomeValuesFrom(:r :B))
         SubClassOf(:A ObjectAllValuesFrom(:r :C))
         SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B :C)) :D)",
    );
    let h = ds.ontology();
    let req = OntologyRequest::default();
    // Warm the full kept classification first.
    let full = h
        .classify(&req, &ClassifyRequest::default(), &Default::default())
        .unwrap();
    assert!(full.classification.taxonomy.is_subclass(&c("A"), &c("D")));

    let expr = ClassExpression::some(
        ObjectProperty::new(ex("r")),
        ClassExpression::ObjectIntersectionOf(
            [
                ClassExpression::Class(c("B")),
                ClassExpression::Class(c("C")),
            ]
            .into_iter()
            .collect(),
        ),
    );

    // Default classifier with reasoning=el runs the Horn rules and finds :A.
    let mut q_horn = DlQueryRequest::new(expr.clone());
    q_horn.reasoning = DlReasoning::El;
    q_horn.answers.instances = false;
    let horn = h.dl_query(&req, &q_horn, &Default::default()).unwrap();
    assert_eq!(horn.reasoning.engine, DlEngine::El);
    assert!(!horn.reasoning.el_only);
    assert!(horn.reasoning.complete);
    assert_eq!(horn.subclasses, Some(vec![c("A")]));

    // el_only=true with either Auto or El runs OWL 2 EL rules alone, omits :A, and reports the gap.
    for reasoning in [DlReasoning::Auto, DlReasoning::El] {
        let mut q_elk = DlQueryRequest::new(expr.clone());
        q_elk.reasoning = reasoning;
        q_elk.el_only = true;
        q_elk.answers.instances = false;
        let elk = h.dl_query(&req, &q_elk, &Default::default()).unwrap();
        assert_eq!(elk.reasoning.engine, DlEngine::El);
        assert!(elk.reasoning.el_only);
        assert!(!elk.reasoning.complete);
        assert_eq!(elk.reasoning.gaps.len(), 1);
        assert_eq!(elk.subclasses, Some(vec![]));
        assert!(elk.incremental);
    }

    // The EL-only DL queries must not have clobbered the full kept classification.
    let reused = h
        .classify(&req, &ClassifyRequest::default(), &Default::default())
        .unwrap();
    assert!(reused.reused);
    assert_eq!(reused.publication.id, full.publication.id);

    // el_only=true with reasoning=rl is refused.
    let mut bad_rl = DlQueryRequest::new(expr);
    bad_rl.reasoning = DlReasoning::Rl;
    bad_rl.el_only = true;
    assert!(matches!(
        h.dl_query(&req, &bad_rl, &Default::default()),
        Err(Error::Invalid(_))
    ));

    // el_only=true with an expression outside OWL 2 EL is refused under both Auto and El,
    // advising callers to leave out elOnly and use reasoning=auto or rl.
    let non_el = ClassExpression::ObjectAllValuesFrom(
        ObjectProperty::new(ex("r")).into(),
        Box::new(ClassExpression::Class(c("C"))),
    );
    for reasoning in [DlReasoning::Auto, DlReasoning::El] {
        let mut bad_expr = DlQueryRequest::new(non_el.clone());
        bad_expr.reasoning = reasoning;
        bad_expr.el_only = true;
        let err = h
            .dl_query(&req, &bad_expr, &Default::default())
            .err()
            .expect("expected EL-only refusal");
        assert!(matches!(err, Error::Invalid(_)), "{reasoning:?}: {err}");
        let msg = err.to_string();
        assert!(
            msg.contains("leave out elOnly and use reasoning=auto or rl"),
            "{reasoning:?}: {msg}"
        );
    }

    // Explicit reasoning=el with el_only=false preserves its existing diagnostic.
    let mut explicit_el = DlQueryRequest::new(non_el);
    explicit_el.reasoning = DlReasoning::El;
    let err = h
        .dl_query(&req, &explicit_el, &Default::default())
        .err()
        .expect("expected explicit EL refusal");
    assert!(matches!(err, Error::Invalid(_)), "{err}");
    assert!(
        err.to_string().contains("ask for reasoning=rl or auto"),
        "{err}"
    );
}

#[test]
fn rl_direct_refuses_pair_storage_after_select_and_releases_it() {
    use crate::reasoning::memory::Memory;
    use std::sync::atomic::{AtomicU64, Ordering};

    let ds = Dataset::memory();
    let iris: Vec<_> = (0..12).map(|i| format!("urn:class:{i:02}")).collect();
    let classes: Vec<_> = iris.iter().map(String::as_str).collect();
    let mut insert = String::from("INSERT DATA {");
    for (i, a) in classes.iter().enumerate() {
        for b in &classes[i + 1..] {
            write!(
                insert,
                "<{a}> <{}> <{b}> .",
                sparkles_owl::vocab::RDFS_SUB_CLASS_OF
            )
            .unwrap();
        }
    }
    insert.push('}');
    ds.update(&insert).unwrap();
    let opts = QueryOptions::default();
    let unrestricted = Arc::new(parking_lot::Mutex::new(Memory::new(None, None)));
    assert_eq!(
        rl_direct(
            &private_rl_snapshot(&ds),
            &opts,
            &unrestricted,
            &classes,
            true
        )
        .unwrap(),
        [classes[0]]
    );

    let live = Arc::new(AtomicU64::new(0));
    let parent = sparkles_budget::MemoryDomain::new().parent(
        {
            let live = live.clone();
            move |bytes| {
                live.try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                    used.checked_add(bytes).filter(|&used| used <= 2048)
                })
                .map(|_| ())
                .map_err(|used| sparkles_budget::ParentRefused::Limit {
                    limit: 2048,
                    requested: used.saturating_add(bytes),
                    scope: sparkles_budget::Scope::Work,
                })
            }
        },
        {
            let live = live.clone();
            move |bytes| {
                live.fetch_sub(bytes, Ordering::Relaxed);
            }
        },
    );
    // The nested SELECT is unrestricted here, so only the receiving pair set can
    // hit the 2 KiB cap after the VALUES string has been prepared.
    let work = Arc::new(parking_lot::Mutex::new(Memory::new(None, Some(parent))));
    assert!(
        matches!(rl_direct(&private_rl_snapshot(&ds), &opts, &work, &classes, true), Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::ServerMemory)
    );
    assert!(work.lock().bytes() > 1024);
    drop(work);
    assert_eq!(live.load(Ordering::Relaxed), 0);
}

#[test]
fn bounded_private_rl_select_uses_a_noncacheable_snapshot() {
    let ds = dataset(
        "Declaration(Class(:A)) Declaration(Class(:C))
         SubClassOf(:A :C) EquivalentClasses(:X ObjectIntersectionOf(:A :C))
         ClassAssertion(:A :a)",
    );
    let view = ds
        .inference_view(ReasoningMode::Demand(Demand {
            profile: Some(sparkles_reasoner::Profile::OwlRl),
            max_derived: None,
        }))
        .unwrap();
    let snapshot = private_rl_snapshot(&ds);
    assert!(!snapshot.cacheable);
    let opts = QueryOptions {
        no_cache: true,
        ..view.query_options()
    };
    let select = format!("SELECT ?x WHERE {{ ?x a <{}> }}", ex("C"));
    let probe = crate::sparql::query(snapshot.clone(), &select, &opts).unwrap();
    let limit = probe.mem_peak_bytes + (1 << 20);
    drop(probe);
    let work = Arc::new(parking_lot::Mutex::new(Memory::new(Some(limit), None)));
    let mut rows = 0;
    rl_select(&snapshot, &opts, &work, &select, |_, _| {
        rows += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(rows, 1);
}

#[test]
fn rl_query_owns_class_lists_and_gaps_until_the_answer_drops() {
    let ds = dataset("Declaration(Class(:A)) SubClassOf(:A ObjectUnionOf(:B :C))");
    let pool = sparkles_core::sparql::pool::QueryPool::new(128 << 20);
    let grant = Arc::new(pool.empty_grant());
    let opts = QueryOptions {
        grant: Some(grant.clone()),
        no_cache: true,
        ..Default::default()
    };
    let handle = ds.ontology();
    let opened = handle.open(&OntologyRequest::default(), &opts).unwrap();
    let input_bytes = grant.used();
    let answer = query_with(
        &ds,
        "A",
        DlReasoning::Rl,
        &["equivalents", "directSuperclasses"],
        &opts,
    )
    .unwrap();
    assert!(!answer.reasoning.gaps.is_empty());
    assert!(
        grant.used() > input_bytes * 2,
        "the two cold inputs and answer all have credit"
    );
    let held = grant.used();
    let detached = answer.clone();
    assert!(std::ptr::eq::<DlQueryAnswer>(&*answer, &*detached));
    assert!(std::ptr::eq(
        answer.reasoning.gaps.as_ptr(),
        detached.reasoning.gaps.as_ptr(),
    ));
    drop(answer);
    assert_eq!(grant.used(), held);
    assert!(!detached.reasoning.gaps.is_empty());
    drop(detached);
    assert_eq!(grant.used(), input_bytes);
    drop(opened);
    assert_eq!(grant.used(), 0);
}

#[test]
fn admitted_vocabulary_holds_credit_and_overlaps_dl_query() {
    let mut axioms = String::from("Declaration(ObjectProperty(:partOf))\n");
    for i in 0..40 {
        axioms.push_str(&format!(
            "Declaration(Class(:C{i:02})) SubClassOf(:C{i:02} ObjectSomeValuesFrom(:partOf :C00))\n"
        ));
    }
    let ds = dataset(&axioms);
    let pool = sparkles_core::sparql::pool::QueryPool::new(128 << 20);
    let grant = Arc::new(pool.empty_grant());
    let opts = QueryOptions {
        grant: Some(grant.clone()),
        no_cache: true,
        ..Default::default()
    };
    let handle = ds.ontology();
    let req = OntologyRequest::default();
    let opened = handle.open(&req, &opts).unwrap();
    let opened_bytes = grant.used();
    assert!(opened_bytes > 0);

    // Parse Manchester and verify AdmittedVocabulary keeps its credit live on the grant
    let (parsed, vocab) = handle
        .parse_manchester_with_vocabulary(&opened, "partOf some C00", What::ClassExpression, &opts)
        .unwrap();
    let vocab_bytes = vocab.admitted_bytes();
    assert!(vocab_bytes > 0);
    assert!(
        grant.used() >= opened_bytes + vocab_bytes,
        "AdmittedVocabulary must hold its credit while live: used={}, opened={}, vocab={}",
        grant.used(),
        opened_bytes,
        vocab_bytes
    );

    let expr = match parsed {
        Parsed::ClassExpression(c) => c,
        _ => unreachable!(),
    };
    let q = DlQueryRequest::new(expr);

    // Local max_memory_bytes overlap: a cap just above vocab_bytes + opened.request_bytes
    // succeeds for vocabulary alone, but fails when DL query runs with vocab still held.
    let combined_limit = opened.request_bytes + vocab_bytes + 512;
    let tight_dl_opts = QueryOptions {
        max_memory_bytes: Some(combined_limit.saturating_sub(vocab_bytes)),
        no_cache: true,
        ..Default::default()
    };
    let opened_for_tight = handle
        .open(
            &req,
            &QueryOptions {
                no_cache: true,
                ..Default::default()
            },
        )
        .unwrap();
    let overlap_err = handle
        .dl_query_opened_admitted(opened_for_tight, &req, &q, &tight_dl_opts)
        .err()
        .expect("overlapping vocab + DL query must fail under tight combined cap");
    assert!(
        matches!(overlap_err, Error::BudgetExceeded(_)),
        "{overlap_err:?}"
    );

    // Run DL query while holding vocab on the shared grant, then drop in order and verify 0 leak
    let answer = handle
        .dl_query_opened_admitted(opened, &req, &q, &opts)
        .unwrap();
    assert!(grant.used() > vocab_bytes);
    drop(vocab);
    assert!(grant.used() > 0);
    drop(answer);
    assert_eq!(grant.used(), 0);
}

#[test]
fn rl_keeps_the_base_but_rolls_back_each_query_definition() {
    let ds = dataset("SubClassOf(:A :B) SubClassOf(:C :D)");
    let query = |name| {
        query_with(
            &ds,
            name,
            DlReasoning::Rl,
            &["superclasses"],
            &Default::default(),
        )
        .unwrap()
    };
    let first = query("A");
    let mapping = &first.opened.ontology;
    let id = || {
        mapping
            .rl
            .lock()
            .as_ref()
            .unwrap()
            .dataset
            .store()
            .dataset_id()
    };
    let base = id();
    let second = query("C");
    assert_eq!(id(), base);
    assert!(Arc::ptr_eq(mapping, &second.opened.ontology));
    assert!(!second.superclasses.as_ref().unwrap().contains(&c("B")));
    assert!(second.superclasses.as_ref().unwrap().contains(&c("D")));
    assert!(
        mapping
            .rl
            .lock()
            .as_ref()
            .unwrap()
            .dataset
            .snapshot()
            .lookup_iri(QUERY_CLASS)
            .is_none()
    );
}
