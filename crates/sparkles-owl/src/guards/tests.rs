use super::*;
use crate::ofn_read;
use std::cell::Cell;

fn compiled(axioms: &str, options: &GuardOptions) -> (Vec<Axiom>, Result<Guards, GuardError>) {
    let o = ofn_read::parse(&format!("Prefix(:=<http://ex.org/>) Ontology({axioms})")).unwrap();
    let axioms = o.axioms;
    let given: Vec<&Axiom> = axioms.iter().collect();
    let next = Cell::new(0);
    let g = compile(
        &given,
        options,
        &|_, _| {
            next.set(next.get() + 1);
            Ok(format!("urn:x-guard:{}", next.get()))
        },
        &|| false,
        &|_| true,
    );
    (axioms, g)
}

/// The shapes of `axioms`, without their messages, after a check that they are Turtle.
fn guards(axioms: &str) -> Guards {
    let mut g = compiled(axioms, &GuardOptions::default()).1.unwrap();
    let triples = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::Turtle)
        .for_slice(g.turtle.as_bytes())
        .collect::<Result<Vec<_>, _>>();
    if let Err(e) = triples {
        panic!("{e}: {}", g.turtle);
    }
    let mut text = String::new();
    for part in g.turtle.split("sh:message ") {
        text.push_str(match text.is_empty() {
            true => part,
            false => part.split_once(" ; ").unwrap().1,
        });
    }
    g.turtle = text.split_whitespace().collect::<Vec<_>>().join(" ");
    g
}

#[track_caller]
fn holds(g: &Guards, parts: &[&str]) {
    for p in parts {
        assert!(g.turtle.contains(p), "{p} is not in {}", g.turtle);
    }
}

#[track_caller]
fn skipped(axiom: &str, reason: &'static str) {
    let g = guards(axiom);
    assert_eq!(g.shapes, 0, "{}", g.turtle);
    assert_eq!(g.enforced, 0);
    assert_eq!(
        g.left,
        [Left {
            axiom: 0,
            reason,
            partial: false
        }],
        "{axiom}"
    );
}

#[test]
fn domains_and_ranges_target_the_ends_of_a_property() {
    let g = guards(
        "ObjectPropertyDomain(:teaches :Professor)
         ObjectPropertyRange(:teaches :Course)",
    );
    assert_eq!((g.shapes, g.enforced, g.left.len()), (2, 2, 0));
    holds(
        &g,
        &[
            "sh:targetSubjectsOf <http://ex.org/teaches> ; sh:class <http://ex.org/Professor> ;",
            "sh:targetObjectsOf <http://ex.org/teaches> ; sh:class <http://ex.org/Course> ;",
        ],
    );
    let g = guards("ObjectPropertyDomain(ObjectInverseOf(:teaches) :Course)");
    holds(&g, &["sh:targetObjectsOf <http://ex.org/teaches> ;"]);
}

#[test]
fn a_data_range_admits_the_derived_datatypes() {
    let g = guards("DataPropertyRange(:age xsd:nonNegativeInteger)");
    holds(
        &g,
        &[
            "sh:targetObjectsOf <http://ex.org/age>",
            "[ sh:datatype <http://www.w3.org/2001/XMLSchema#nonNegativeInteger> ; ]",
            "[ sh:datatype <http://www.w3.org/2001/XMLSchema#unsignedByte> ; ]",
        ],
    );
    assert!(!g.turtle.contains("#integer>"), "{}", g.turtle);
    let g = guards("DataPropertyRange(:age xsd:boolean)");
    holds(
        &g,
        &["sh:datatype <http://www.w3.org/2001/XMLSchema#boolean> ;"],
    );
    assert!(!g.turtle.contains("sh:or"));
    let g = guards("DataPropertyRange(:size owl:real)");
    holds(&g, &["#real>", "#rational>", "#decimal>", "#byte>"]);
}

#[test]
fn facets_become_bounds_and_an_anchored_pattern() {
    let g = guards(
        "DataPropertyRange(:code DatatypeRestriction(xsd:string xsd:length \"4\"^^xsd:integer
             xsd:pattern \"[A-Z]+\"))",
    );
    holds(
        &g,
        &[
            "sh:minLength 4 ;",
            "sh:maxLength 4 ;",
            "sh:pattern \"^([A-Z]+)$\" ;",
        ],
    );
    skipped(
        "DataPropertyRange(:code DatatypeRestriction(xsd:string xsd:pattern \"^a\"))",
        FACET,
    );
}

#[test]
fn cardinalities_and_quantifiers_constrain_a_named_class() {
    let g = guards(
        "SubClassOf(:Course ObjectIntersectionOf(
             ObjectMinCardinality(1 :taughtBy) ObjectMaxCardinality(3 :taughtBy :Professor)
             ObjectAllValuesFrom(:taughtBy :Person) ObjectSomeValuesFrom(:partOf :Programme)
             ObjectHasValue(:at :Campus) DataExactCardinality(1 :title)))",
    );
    assert_eq!((g.shapes, g.left.len()), (1, 0));
    holds(
        &g,
        &[
            "sh:targetClass <http://ex.org/Course> ;",
            "sh:property [ sh:path <http://ex.org/taughtBy> ; sh:qualifiedValueShape [ sh:nodeKind sh:BlankNodeOrIRI ; ] ; sh:qualifiedMinCount 1 ; ]",
            "sh:qualifiedValueShape [ sh:class <http://ex.org/Professor> ; ] ; sh:qualifiedMaxCount 3 ;",
            "sh:path <http://ex.org/taughtBy> ; sh:class <http://ex.org/Person> ; ]",
            "sh:qualifiedValueShape [ sh:class <http://ex.org/Programme> ; ] ; sh:qualifiedMinCount 1 ;",
            "sh:hasValue <http://ex.org/Campus> ;",
            "sh:path <http://ex.org/title> ; sh:qualifiedValueShape [ sh:nodeKind sh:Literal ; ] ; sh:qualifiedMinCount 1 ; sh:qualifiedMaxCount 1 ;",
        ],
    );
}

#[test]
fn functional_properties_have_one_value() {
    let g = guards("FunctionalObjectProperty(:head) InverseFunctionalObjectProperty(:head)");
    holds(
        &g,
        &[
            "sh:targetSubjectsOf <http://ex.org/head> ; sh:property [ sh:path <http://ex.org/head> ; sh:qualifiedValueShape [ sh:nodeKind sh:BlankNodeOrIRI ; ] ; sh:qualifiedMaxCount 1 ; ]",
            "sh:targetObjectsOf <http://ex.org/head> ; sh:property [ sh:path [ sh:inversePath <http://ex.org/head> ] ; sh:maxCount 1 ; ]",
        ],
    );
}

#[test]
fn a_count_takes_the_values_of_its_kind_of_property_alone() {
    // no literal is an individual, and a literal passes the complement of a class
    let g = guards(
        "SubClassOf(:A ObjectMinCardinality(2 :p ObjectComplementOf(:B)))
         SubClassOf(:A ObjectMaxCardinality(1 :q ObjectAllValuesFrom(:r :B)))
         SubClassOf(:A DataMaxCardinality(3 :d))
         FunctionalDataProperty(:e)",
    );
    assert_eq!((g.shapes, g.left.len()), (4, 0));
    holds(
        &g,
        &[
            "[ sh:nodeKind sh:BlankNodeOrIRI ; sh:not [ sh:class <http://ex.org/B> ; ] ; ] ; sh:qualifiedMinCount 2 ;",
            "[ sh:nodeKind sh:BlankNodeOrIRI ; sh:property [ sh:path <http://ex.org/r> ; sh:class <http://ex.org/B> ; ] ; ] ; sh:qualifiedMaxCount 1 ;",
            "[ sh:nodeKind sh:Literal ; ] ; sh:qualifiedMaxCount 3 ;",
            "[ sh:nodeKind sh:Literal ; ] ; sh:qualifiedMaxCount 1 ;",
        ],
    );
    // a filler of resources and an inverse path need no test of the kind
    let g = guards(
        "SubClassOf(:A ObjectMinCardinality(2 :p ObjectOneOf(:x :y)))
         SubClassOf(:A ObjectMinCardinality(2 ObjectInverseOf(:p)))",
    );
    assert!(!g.turtle.contains("nodeKind"), "{}", g.turtle);
    // a node whose only value is a literal is not what the left side describes
    let g = guards("SubClassOf(ObjectSomeValuesFrom(:p owl:Thing) :A)");
    holds(
        &g,
        &[
            "sh:targetSubjectsOf <http://ex.org/p> ; sh:or ( [ sh:not [ sh:property [",
            "sh:nodeKind sh:BlankNodeOrIRI",
        ],
    );
}

#[test]
fn disjoint_classes_share_one_shape() {
    let g = guards("DisjointClasses(:A :B :C)");
    assert_eq!((g.shapes, g.left.len()), (1, 0));
    holds(
        &g,
        &[
            "sh:targetClass <http://ex.org/A> ; sh:targetClass <http://ex.org/B> ;",
            "sh:xone ( [ sh:class <http://ex.org/A> ; ] [ sh:class <http://ex.org/B> ; ] [ sh:class <http://ex.org/C> ; ] ) ;",
        ],
    );
    // an operand that its target selects too widely passes when no operand holds
    let g = guards("DisjointClasses(:A ObjectSomeValuesFrom(:p :B))");
    holds(
        &g,
        &[
            "sh:targetSubjectsOf <http://ex.org/p> ;",
            "sh:not [ sh:or (",
        ],
    );
    // two complements share nodes that no target selects
    let g = guards("DisjointClasses(:A ObjectComplementOf(:B) ObjectComplementOf(:C))");
    assert_eq!(g.left[0].reason, UNTARGETED);
    assert!(g.left[0].partial);
}

#[test]
fn a_repeated_operand_has_no_instances() {
    let g = guards("DisjointClasses(:A :A)");
    assert_eq!(g.shapes, 1);
    holds(&g, &["sh:targetClass <http://ex.org/A> ; sh:in () ;"]);
}

#[test]
fn a_disjoint_union_covers_its_class() {
    let g = guards("DisjointUnion(:Person :Student :Staff)");
    assert_eq!((g.shapes, g.left.len()), (2, 0));
    holds(
        &g,
        &[
            "sh:targetClass <http://ex.org/Person> ; sh:or ( [ sh:class <http://ex.org/Staff> ; ] [ sh:class <http://ex.org/Student> ; ] ) ;",
        ],
    );
}

#[test]
fn disjoint_and_asymmetric_properties_share_no_value() {
    let g = guards("AsymmetricObjectProperty(:partOf)");
    holds(
        &g,
        &[
            "sh:path [ sh:inversePath <http://ex.org/partOf> ] ; sh:disjoint <http://ex.org/partOf> ;",
        ],
    );
    let g = guards("DisjointObjectProperties(:p :q :r)");
    assert_eq!(g.shapes, 2);
    let g = guards("DisjointObjectProperties(ObjectInverseOf(:p) ObjectInverseOf(:q))");
    assert!(!g.turtle.contains("inversePath"), "{}", g.turtle);
}

#[test]
fn a_definition_enforces_its_conditions_and_not_its_converse() {
    let g = guards(
        "EquivalentClasses(:Parent ObjectIntersectionOf(:Person ObjectSomeValuesFrom(:child :Person)))",
    );
    assert_eq!((g.shapes, g.enforced), (1, 1));
    holds(
        &g,
        &[
            "sh:targetClass <http://ex.org/Parent>",
            "sh:qualifiedMinCount 1",
        ],
    );
    assert_eq!(g.left.len(), 1);
    assert!(g.left[0].partial);
    skipped("EquivalentClasses(:A :B)", HIERARCHY);
}

#[test]
fn an_intersection_on_the_left_is_a_condition() {
    let g = guards(
        "SubClassOf(ObjectIntersectionOf(:Course DataHasValue(:level \"phd\"))
             ObjectSomeValuesFrom(:taughtBy owl:Thing))",
    );
    holds(
        &g,
        &[
            "sh:targetClass <http://ex.org/Course> ; sh:or ( [ sh:not [ sh:property [",
            "sh:hasValue \"phd\" ;",
            "[ sh:property [ sh:path <http://ex.org/taughtBy> ; sh:qualifiedValueShape [ sh:nodeKind sh:BlankNodeOrIRI ; ] ; sh:qualifiedMinCount 1 ; ] ; ] ) ;",
        ],
    );
}

#[test]
fn what_no_shape_enforces_is_listed_with_its_reason() {
    skipped("SubClassOf(:A :B)", HIERARCHY);
    skipped("SubClassOf(owl:Thing :B)", UNTARGETED);
    skipped("SubClassOf(ObjectComplementOf(:A) :B)", UNTARGETED);
    skipped("SubClassOf(:A owl:Thing)", TRIVIAL);
    skipped("SubClassOf(:A ObjectHasSelf(:p))", SELF);
    skipped("TransitiveObjectProperty(:p)", INFERS);
    skipped("SubObjectPropertyOf(:p :q)", INFERS);
    skipped("IrreflexiveObjectProperty(:p)", SELF);
    skipped("HasKey(:A () (:id))", KEY);
    skipped(
        "SubClassOf(:A ObjectSomeValuesFrom(owl:topObjectProperty :B))",
        BUILTIN,
    );
    let g = guards("ClassAssertion(:A :a) Declaration(Class(:A))");
    assert_eq!((g.shapes, g.left.len()), (0, 0));
}

#[test]
fn a_part_that_cannot_compile_leaves_the_rest_enforced() {
    let g =
        guards("SubClassOf(:A ObjectIntersectionOf(ObjectHasSelf(:p) ObjectMinCardinality(2 :q)))");
    assert_eq!(g.shapes, 1);
    assert_eq!(
        g.left,
        [Left {
            axiom: 0,
            reason: SELF,
            partial: true
        }]
    );
    // a disjunct cannot be left out, since the shape would then reject what the axiom allows
    skipped(
        "SubClassOf(:A ObjectUnionOf(ObjectHasSelf(:p) ObjectMinCardinality(2 :q)))",
        SELF,
    );
}

#[test]
fn text_from_the_ontology_is_escaped() {
    let quote = Axiom::from(AxiomKind::SubClassOf(
        Class::new("http://ex.org/A").into(),
        ClassExpression::DataHasValue(
            DataProperty::new("http://ex.org/p"),
            Literal::simple("a \" ] . <x>\n"),
        ),
    ));
    let bad = Axiom::sub_class_of(
        Class::new("http://ex.org/A> a <http://ex.org/B"),
        ClassExpression::some(
            ObjectProperty::new("http://ex.org/p"),
            Class::new(vocab::OWL_THING),
        ),
    );
    let g = compile(
        &[&quote, &bad],
        &GuardOptions {
            severity: GuardSeverity::Warning,
            ..Default::default()
        },
        &|_, i| Ok(format!("urn:x-guard:{i}")),
        &|| false,
        &|_| true,
    )
    .unwrap();
    assert_eq!(g.shapes, 1);
    assert_eq!(g.left[0].reason, IRI);
    let quads: Vec<_> = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::Turtle)
        .for_slice(g.turtle.as_bytes())
        .collect::<Result<_, _>>()
        .unwrap();
    // the shape and its property are both warnings
    let severities = quads
        .iter()
        .filter(|q| q.predicate.as_str().ends_with("#severity"));
    assert_eq!(severities.count(), 2);
}

#[test]
fn bounds_and_controls_end_a_compilation() {
    let text = "FunctionalObjectProperty(:p) FunctionalObjectProperty(:q)";
    let one = GuardOptions {
        max_shapes: 1,
        ..Default::default()
    };
    assert_eq!(compiled(text, &one).1, Err(GuardError::Shapes(1)));
    let short = GuardOptions {
        max_bytes: 100,
        ..Default::default()
    };
    assert_eq!(compiled(text, &short).1, Err(GuardError::Bytes(100)));

    let classes: String = (0..5000).map(|i| format!(" :C{i}")).collect();
    let (axioms, whole) = compiled(
        &format!("DisjointClasses({classes})"),
        &GuardOptions::default(),
    );
    let whole = whole.unwrap();
    assert_eq!(whole.shapes, 1);
    let given: Vec<&Axiom> = axioms.iter().collect();
    let run = |stop: &dyn Fn() -> bool, admit: &dyn Fn(usize) -> bool| {
        compile(
            &given,
            &GuardOptions::default(),
            &|_, _| Ok("urn:x-guard:1".into()),
            stop,
            admit,
        )
    };
    // one large axiom is stopped inside it
    let polls = Cell::new(0);
    let stop = || {
        polls.set(polls.get() + 1);
        polls.get() > 10
    };
    assert_eq!(run(&stop, &|_| true), Err(GuardError::Stopped));
    assert_eq!(polls.get(), 11);
    let peak = Cell::new(0);
    run(&|| false, &|bytes| {
        peak.set(peak.get().max(bytes));
        true
    })
    .unwrap();
    assert!(peak.get() >= whole.turtle.len());
    assert_eq!(
        run(&|| false, &|bytes| bytes < peak.get()),
        Err(GuardError::Memory)
    );
}
