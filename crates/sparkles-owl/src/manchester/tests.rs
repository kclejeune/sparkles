use super::*;
use proptest::prelude::*;

const EX: &str = "http://ex.org/";
const OTHER: &str = "http://other.org/";

fn c(s: &str) -> Class {
    Class::new(format!("{EX}{s}"))
}
fn op(s: &str) -> ObjectProperty {
    ObjectProperty::new(format!("{EX}{s}"))
}
fn dp(s: &str) -> DataProperty {
    DataProperty::new(format!("{EX}{s}"))
}
fn ind(s: &str) -> Individual {
    Individual::named(format!("{EX}{s}"))
}
fn xsd(s: &str) -> Datatype {
    Datatype::new(format!("{}{s}", vocab::XSD))
}

/// A small university vocabulary with labels, a label shared by two classes and a
/// name that is both a class and an object property.
fn uni() -> Vocabulary {
    let mut v = Vocabulary::new([("ex", EX), ("other", OTHER)]);
    for (s, label) in [
        ("Person", None),
        ("Professor", Some("Professor")),
        ("GraduateStudent", Some("Graduate student")),
        ("Course", Some("Course")),
        ("Department", Some("Department")),
        ("Advised", None),
    ] {
        v.add_entity(Entity::Class(c(s)));
        if let Some(l) = label {
            v.add_label(&format!("{EX}{s}"), l);
        }
    }
    v.add_entity(Entity::Class(Class::new(format!("{OTHER}Lecture"))));
    v.add_label(&format!("{OTHER}Lecture"), "Course");
    for (s, label) in [
        ("teaches", "teaches"),
        ("partOf", "part of"),
        ("advisor", "has advisor"),
    ] {
        v.add_entity(Entity::ObjectProperty(op(s)));
        v.add_label(&format!("{EX}{s}"), label);
    }
    // punned: a class and an object property
    v.add_entity(Entity::ObjectProperty(op("Advised")));
    for s in ["age", "name"] {
        v.add_entity(Entity::DataProperty(dp(s)));
    }
    for (s, label) in [("ada", "Ada Lovelace"), ("bob", "Bob")] {
        v.add_entity(Entity::NamedIndividual(NamedIndividual::new(format!(
            "{EX}{s}"
        ))));
        v.add_label(&format!("{EX}{s}"), label);
    }
    v
}

fn ce(text: &str) -> ClassExpression {
    class_expression(text, &uni()).unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn err(text: &str) -> Error {
    class_expression(text, &uni()).expect_err(text)
}

#[test]
fn names() {
    assert_eq!(ce("Person"), c("Person").into());
    assert_eq!(ce("ex:Person"), c("Person").into());
    assert_eq!(ce("<http://ex.org/Person>"), c("Person").into());
    assert_eq!(ce("'Graduate student'"), c("GraduateStudent").into());
    assert_eq!(ce("GraduateStudent"), c("GraduateStudent").into());
    // a name typed in another case
    assert_eq!(ce("person"), c("Person").into());
    assert_eq!(ce("Thing"), Class::thing().into());
    assert_eq!(ce("owl:Nothing"), Class::nothing().into());
    // an IRI the vocabulary does not know is taken as the kind the place wants
    assert_eq!(ce("ex:New"), c("New").into());
}

#[test]
fn precedence() {
    let p = || ClassExpression::Class(c("Person"));
    let q = || ClassExpression::Class(c("Professor"));
    let d = || ClassExpression::Class(c("Department"));
    assert_eq!(
        ce("Person and Professor or Department"),
        ClassExpression::or([ClassExpression::and([p(), q()]), d()])
    );
    assert_eq!(
        ce("Person and (Professor or Department)"),
        ClassExpression::and([p(), ClassExpression::or([q(), d()])])
    );
    // a restriction's filler is a primary
    assert_eq!(
        ce("teaches some ex:Course and Person"),
        ClassExpression::and([ClassExpression::some(op("teaches"), c("Course")), p()])
    );
    assert_eq!(
        ce("not Person and Professor"),
        ClassExpression::and([ClassExpression::not(p()), q()])
    );
    assert_eq!(
        ce("Person that teaches some ex:Course"),
        ce("Person and teaches some ex:Course")
    );
    assert_eq!(ce("((Person))"), p());
    assert_eq!(ce("Person and Person"), p());
}

#[test]
fn restrictions() {
    let t = || ObjectPropertyExpression::Property(op("teaches"));
    let course = || Box::new(ClassExpression::Class(c("Course")));
    assert_eq!(
        ce("'part of' only Department"),
        ClassExpression::all(op("partOf"), c("Department"))
    );
    assert_eq!(
        ce("inverse teaches some Professor"),
        ClassExpression::some(
            ObjectPropertyExpression::InverseOf(op("teaches")),
            c("Professor")
        )
    );
    assert_eq!(
        ce("inverse (teaches) some Professor"),
        ce("inverse teaches some Professor")
    );
    assert_eq!(
        ce("teaches value 'Ada Lovelace'"),
        ClassExpression::ObjectHasValue(t(), ind("ada"))
    );
    assert_eq!(
        ce("teaches value _:x"),
        ClassExpression::ObjectHasValue(t(), Individual::anonymous("x"))
    );
    assert_eq!(ce("teaches Self"), ClassExpression::ObjectHasSelf(t()));
    assert_eq!(
        ce("teaches min 2 ex:Course"),
        ClassExpression::ObjectMinCardinality(2, t(), Some(course()))
    );
    assert_eq!(
        ce("teaches max 1"),
        ClassExpression::ObjectMaxCardinality(1, t(), None)
    );
    assert_eq!(
        ce("teaches exactly 3 ex:Course and Person"),
        ClassExpression::and([
            ClassExpression::ObjectExactCardinality(3, t(), Some(course())),
            c("Person").into()
        ])
    );
    assert_eq!(
        ce("{'Ada Lovelace', Bob}"),
        ClassExpression::ObjectOneOf([ind("ada"), ind("bob")].into_iter().collect())
    );
    assert_eq!(
        ce("teaches some (teaches some ex:Course)"),
        ClassExpression::some(
            op("teaches"),
            ClassExpression::some(op("teaches"), c("Course"))
        )
    );
}

#[test]
fn data() {
    let age = || vec![dp("age")];
    let facet = |f: &str, v: &str| FacetRestriction {
        facet: crate::model::iri(format!("{}{f}", vocab::XSD)),
        value: Literal::typed(v, vocab::XSD_INTEGER),
    };
    assert_eq!(
        ce("age some xsd:integer"),
        ClassExpression::DataSomeValuesFrom(age(), DataRange::Datatype(xsd("integer")))
    );
    assert_eq!(ce("age some integer"), ce("age some xsd:integer"));
    assert_eq!(
        ce("age some integer[>= 18, < 65]"),
        ClassExpression::DataSomeValuesFrom(
            age(),
            DataRange::DatatypeRestriction(
                xsd("integer"),
                [facet("minInclusive", "18"), facet("maxExclusive", "65")]
                    .into_iter()
                    .collect()
            )
        )
    );
    assert_eq!(
        ce("age some integer[<5,>2]"),
        ClassExpression::DataSomeValuesFrom(
            age(),
            DataRange::DatatypeRestriction(
                xsd("integer"),
                [facet("maxExclusive", "5"), facet("minExclusive", "2")]
                    .into_iter()
                    .collect()
            )
        )
    );
    assert_eq!(
        ce("name value \"Ada\"@en"),
        ClassExpression::DataHasValue(dp("name"), Literal::lang("Ada", "en").unwrap())
    );
    assert_eq!(
        ce("name only {\"a\", \"b\"}"),
        ClassExpression::DataAllValuesFrom(
            vec![dp("name")],
            DataRange::OneOf(
                [Literal::simple("a"), Literal::simple("b")]
                    .into_iter()
                    .collect()
            )
        )
    );
    assert_eq!(
        ce("age value 1.5"),
        ClassExpression::DataHasValue(dp("age"), Literal::typed("1.5", vocab::XSD_DECIMAL))
    );
    assert_eq!(
        ce("age value 2.5e3f"),
        ClassExpression::DataHasValue(dp("age"), Literal::typed("2.5e3", vocab::XSD_FLOAT))
    );
    assert_eq!(
        ce("age value \"7\"^^xsd:short"),
        ClassExpression::DataHasValue(
            dp("age"),
            Literal::typed("7", &format!("{}short", vocab::XSD))
        )
    );
    assert_eq!(
        ce("age value true"),
        ClassExpression::DataHasValue(dp("age"), Literal::typed("true", vocab::XSD_BOOLEAN))
    );
    assert_eq!(
        ce("age min 1 not (integer or string)"),
        ClassExpression::DataMinCardinality(
            1,
            dp("age"),
            Some(DataRange::ComplementOf(Box::new(DataRange::UnionOf(
                [
                    DataRange::Datatype(xsd("integer")),
                    DataRange::Datatype(xsd("string"))
                ]
                .into_iter()
                .collect()
            ))))
        )
    );
    assert_eq!(
        ce("name value \"line\\nbreak \\\"q\\\" \\u00e9 \\ud83d\\ude00\""),
        ClassExpression::DataHasValue(dp("name"), Literal::simple("line\nbreak \"q\" é 😀"))
    );
    // a property the vocabulary does not know takes the kind its filler has
    assert_eq!(
        ce("ex:height some xsd:decimal"),
        ClassExpression::DataSomeValuesFrom(
            vec![dp("height")],
            DataRange::Datatype(xsd("decimal"))
        )
    );
    assert_eq!(
        ce("ex:knows some Person"),
        ClassExpression::some(op("knows"), c("Person"))
    );
}

#[test]
fn punned_property_is_decided_by_filler() {
    assert_eq!(
        ce("Advised some Person"),
        ClassExpression::some(op("Advised"), c("Person"))
    );
    assert_eq!(ce("Advised"), c("Advised").into());
}

#[test]
fn errors_have_spans() {
    let e = err("teaches some Cours");
    assert_eq!(e.kind, ErrorKind::Unknown);
    assert_eq!((e.span.start, e.span.end), (13, 18));
    assert!(e.message.contains("'Cours'"), "{}", e.message);

    let e = err("Course");
    assert_eq!(e.kind, ErrorKind::Ambiguous);
    assert_eq!(e.candidates.len(), 2);
    assert!(
        e.message.contains("ex:Course") && e.message.contains("other:Lecture"),
        "{}",
        e.message
    );
    assert_eq!((e.span.start, e.span.end), (0, 6));

    let e = err("Person and teaches");
    assert_eq!(e.kind, ErrorKind::Kind);
    assert_eq!((e.span.start, e.span.end), (11, 18));
    assert_eq!(
        e.candidates[0].entity,
        Entity::ObjectProperty(op("teaches"))
    );

    let e = err("Person and");
    assert_eq!(e.kind, ErrorKind::Syntax);
    assert_eq!((e.span.start, e.span.end), (10, 10));

    let e = err("(Person or Professor");
    assert_eq!((e.span.start, e.span.end), (20, 20));
    assert!(e.message.contains("')'"));

    let e = err("Person Professor");
    assert_eq!((e.span.start, e.span.end), (7, 16));

    assert_eq!(err("age Self").kind, ErrorKind::Kind);
    assert!(err("teaches min x").message.contains("cardinality"));

    let e = err("name value \"open");
    assert_eq!((e.span.start, e.span.end), (11, 16));

    assert_eq!(err("").kind, ErrorKind::Syntax);
    assert_eq!(err("   ").kind, ErrorKind::Syntax);

    // the span is in UTF-16 code units for a browser
    let text = "'Grad é😀' some Person";
    let e = class_expression(text, &uni()).unwrap_err();
    let j = e.json(text);
    assert_eq!(j["reason"], "unknown");
    assert_eq!(
        (j["start"].as_u64(), j["end"].as_u64()),
        (Some(0), Some(10))
    );
}

#[test]
fn deep_nesting_is_refused() {
    let text = format!("{}Person{}", "(".repeat(300), ")".repeat(300));
    assert!(err(&text).message.contains("nests"));
}

#[test]
fn a_long_lookahead_costs_no_stack() {
    // the filler of a property of unknown kind is looked at before it is read, and a
    // recursive look at 100,000 `not`s overflowed the stack
    // an unknown prefixed name reads as a property of either kind, so its filler
    // decides, and the reader then refuses the nesting
    for opening in ["not ", "("] {
        let text = format!("ex:nobody some {}Person", opening.repeat(100_000));
        let e = err(&text);
        assert!(e.message.contains("nests"), "{opening}: {e}");
    }
}

fn ax(text: &str) -> Axiom {
    axiom(text, &uni()).unwrap_or_else(|e| panic!("{text}: {e}"))
}

#[test]
fn axioms() {
    use AxiomKind as A;
    let t = || ObjectPropertyExpression::Property(op("teaches"));
    assert_eq!(
        ax("Professor SubClassOf teaches some ex:Course"),
        Axiom::sub_class_of(
            c("Professor"),
            ClassExpression::some(op("teaches"), c("Course"))
        )
    );
    assert_eq!(
        ax("Professor and Person SubClassOf Person"),
        Axiom::sub_class_of(
            ClassExpression::and([c("Professor").into(), c("Person").into()]),
            c("Person")
        )
    );
    assert_eq!(
        ax("Professor EquivalentTo teaches some ex:Course"),
        Axiom::equivalent_classes([
            c("Professor").into(),
            ClassExpression::some(op("teaches"), c("Course"))
        ])
    );
    assert_eq!(
        ax("Professor DisjointWith Department"),
        Axiom::disjoint_classes([c("Professor").into(), c("Department").into()])
    );
    assert_eq!(
        ax("'Ada Lovelace' Type Professor"),
        Axiom::class_assertion(c("Professor"), ind("ada"))
    );
    assert_eq!(
        ax("teaches SubPropertyOf 'part of'"),
        Axiom::new(A::SubObjectPropertyOf(
            SubObjectPropertyExpression::Expression(t()),
            ObjectPropertyExpression::Property(op("partOf"))
        ))
    );
    assert_eq!(
        ax("teaches o 'part of' SubPropertyOf teaches"),
        Axiom::new(A::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(vec![
                t(),
                ObjectPropertyExpression::Property(op("partOf"))
            ]),
            t()
        ))
    );
    assert_eq!(
        ax("teaches SubPropertyChain teaches o teaches"),
        ax("teaches o teaches SubPropertyOf teaches")
    );
    assert_eq!(
        ax("teaches InverseOf inverse 'part of'"),
        Axiom::new(A::InverseObjectProperties(
            t(),
            ObjectPropertyExpression::InverseOf(op("partOf"))
        ))
    );
    assert_eq!(
        ax("teaches Domain Professor"),
        Axiom::new(A::ObjectPropertyDomain(t(), c("Professor").into()))
    );
    assert_eq!(
        ax("age Range integer[>= 0]"),
        Axiom::new(A::DataPropertyRange(
            dp("age"),
            DataRange::DatatypeRestriction(
                xsd("integer"),
                [FacetRestriction {
                    facet: crate::model::iri(format!("{}minInclusive", vocab::XSD)),
                    value: Literal::typed("0", vocab::XSD_INTEGER),
                }]
                .into_iter()
                .collect()
            )
        ))
    );
    assert_eq!(
        ax("age SubPropertyOf name"),
        Axiom::new(A::SubDataPropertyOf(dp("age"), dp("name")))
    );
    assert_eq!(
        ax("Transitive 'part of'"),
        Axiom::new(A::TransitiveObjectProperty(
            ObjectPropertyExpression::Property(op("partOf"))
        ))
    );
    assert_eq!(
        ax("Functional age"),
        Axiom::new(A::FunctionalDataProperty(dp("age")))
    );
    assert_eq!(
        ax("Functional inverse teaches"),
        Axiom::new(A::FunctionalObjectProperty(
            ObjectPropertyExpression::InverseOf(op("teaches"))
        ))
    );
    assert_eq!(
        ax("Bob teaches 'Ada Lovelace'"),
        Axiom::new(A::ObjectPropertyAssertion(t(), ind("bob"), ind("ada")))
    );
    assert_eq!(
        ax("Bob not age 3"),
        Axiom::new(A::NegativeDataPropertyAssertion(
            dp("age"),
            ind("bob"),
            Literal::typed("3", vocab::XSD_INTEGER)
        ))
    );
    assert_eq!(
        ax("Bob SameAs 'Ada Lovelace'"),
        Axiom::new(A::SameIndividual(
            [ind("bob"), ind("ada")].into_iter().collect()
        ))
    );
    let e = axiom("Professor SubClassOf", &uni()).unwrap_err();
    assert!(e.message.contains("right"), "{}", e.message);
    let e = axiom("teaches o teaches EquivalentTo teaches", &uni()).unwrap_err();
    assert!(e.message.contains("chain"), "{}", e.message);
    let e = axiom("Professor Domain Person", &uni()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Kind);
}

#[test]
fn a_label_two_kinds_share_is_not_written() {
    // a restriction's property reads both property kinds, so a label an object and a
    // data property share would not read back
    let mut v = uni();
    v.add_entity(Entity::ObjectProperty(op("shares")));
    v.add_label(&format!("{EX}shares"), "shared");
    v.add_entity(Entity::DataProperty(dp("sharedValue")));
    v.add_label(&format!("{EX}sharedValue"), "shared");
    let e = ClassExpression::some(op("shares"), c("Person"));
    let text = Renderer::of_vocabulary(&v).class_expression(&e);
    assert!(text.starts_with("ex:shares"), "{text}");
    assert_eq!(class_expression(&text, &v).unwrap(), e);
}

#[test]
fn renders_labels_quoted_and_round_trips() {
    let v = uni();
    let r = Renderer::of_vocabulary(&v);
    let e = ClassExpression::and([
        ClassExpression::some(op("partOf"), c("GraduateStudent")),
        ClassExpression::not(c("Course")),
        ClassExpression::DataHasValue(dp("name"), Literal::lang("x'y", "en").unwrap()),
    ]);
    let text = r.class_expression(&e);
    // the two classes labelled Course are written by their prefixed names
    assert!(text.contains("not ex:Course"), "{text}");
    assert!(
        text.contains("('part of' some 'Graduate student')"),
        "{text}"
    );
    assert_eq!(class_expression(&text, &v).unwrap(), e);
    assert_eq!(quote_name("Ada"), "Ada");
    assert_eq!(quote_name("and"), "'and'");
    assert_eq!(quote_name("it's"), "'it\\'s'");
    assert_eq!(quote_name("12 monkeys"), "'12 monkeys'");
    assert_eq!(quote_name("a:b"), "'a:b'");
    let mut v2 = uni();
    v2.add_entity(Entity::ObjectProperty(op("its")));
    v2.add_label(&format!("{EX}its"), "it's");
    assert_eq!(
        class_expression("'it\\'s' some Person", &v2).unwrap(),
        ClassExpression::some(op("its"), c("Person"))
    );
}

#[test]
fn of_ontology_reads_labels_and_kinds() {
    let doc = crate::ofn_read::parse(
        "Prefix(:=<http://ex.org/>)
         Ontology(
           Declaration(Class(:Cell))
           Declaration(ObjectProperty(:partOf))
           AnnotationAssertion(rdfs:label :partOf \"part of\"@en)
           AnnotationAssertion(<http://www.w3.org/2004/02/skos/core#prefLabel> :Cell \"living cell\")
         )",
    )
    .unwrap();
    let triples = crate::ofn_read::triples(&doc, &mut crate::write::counter("b"));
    let o = crate::read::read_graph(triples, Default::default());
    let v = Vocabulary::of_ontology(&o, doc.prefixes.clone());
    assert_eq!(
        class_expression("'part of' some 'living cell'", &v).unwrap(),
        ClassExpression::some(op("partOf"), c("Cell"))
    );
    assert_eq!(class_expression(":Cell", &v).unwrap(), c("Cell").into());
}

// ------------------------------------------------------------------ round trips ------

fn st_ope() -> BoxedStrategy<ObjectPropertyExpression> {
    (
        prop::sample::select(vec!["teaches", "partOf", "advisor", "Advised"]),
        any::<bool>(),
    )
        .prop_map(|(p, inv)| {
            if inv {
                ObjectPropertyExpression::InverseOf(op(p))
            } else {
                ObjectPropertyExpression::Property(op(p))
            }
        })
        .boxed()
}

fn st_literal() -> BoxedStrategy<Literal> {
    prop_oneof![
        "[a-z '\"\\\\é\n]{0,6}".prop_map(Literal::simple),
        ("[a-z ]{0,4}", prop::sample::select(vec!["en", "fr-CA"]))
            .prop_map(|(s, l)| Literal::lang(s, l).unwrap()),
        (-50i64..50).prop_map(|n| Literal::typed(n.to_string(), vocab::XSD_INTEGER)),
        (0u32..100, 0u32..100)
            .prop_map(|(a, b)| Literal::typed(format!("{a}.{b}"), vocab::XSD_DECIMAL)),
        any::<bool>().prop_map(|b| Literal::typed(b.to_string(), vocab::XSD_BOOLEAN)),
        "[0-9]{1,3}".prop_map(|s| Literal::typed(s, &format!("{}short", vocab::XSD))),
    ]
    .boxed()
}

fn st_data_range() -> BoxedStrategy<DataRange> {
    let base: BoxedStrategy<DataRange> = prop_oneof![
        prop::sample::select(vec!["integer", "string", "dateTime"])
            .prop_map(|s| DataRange::Datatype(xsd(s))),
        prop::collection::btree_set(st_literal(), 1..3).prop_map(DataRange::OneOf),
        (
            prop::sample::select(vec!["minInclusive", "maxExclusive", "length", "pattern"]),
            -5i64..5
        )
            .prop_map(|(f, n)| DataRange::DatatypeRestriction(
                xsd("integer"),
                [FacetRestriction {
                    facet: crate::model::iri(format!("{}{f}", vocab::XSD)),
                    value: Literal::typed(n.to_string(), vocab::XSD_INTEGER),
                }]
                .into_iter()
                .collect()
            )),
    ]
    .boxed();
    base.prop_recursive(2, 6, 2, |inner| {
        prop_oneof![
            inner
                .clone()
                .prop_map(|r| DataRange::ComplementOf(Box::new(r))),
            prop::collection::btree_set(inner.clone(), 2..3).prop_map(DataRange::UnionOf),
            prop::collection::btree_set(inner, 2..3).prop_map(DataRange::IntersectionOf),
        ]
        .boxed()
    })
    .prop_filter("n-ary ranges of two", |r| match r {
        DataRange::UnionOf(s) | DataRange::IntersectionOf(s) => s.len() >= 2,
        _ => true,
    })
    .boxed()
}

fn leaf() -> BoxedStrategy<ClassExpression> {
    prop_oneof![
        prop::sample::select(vec![
            "Person",
            "Professor",
            "GraduateStudent",
            "Department",
            "New"
        ])
        .prop_map(|s| ClassExpression::Class(c(s))),
        Just(ClassExpression::Class(Class::thing())),
        Just(ClassExpression::Class(Class::new(format!(
            "{OTHER}Lecture"
        )))),
        prop::collection::btree_set(prop::sample::select(vec!["ada", "bob"]).prop_map(ind), 1..3)
            .prop_map(ClassExpression::ObjectOneOf),
        (st_ope(), prop::sample::select(vec!["ada", "bob"]))
            .prop_map(|(p, i)| ClassExpression::ObjectHasValue(p, ind(i))),
        st_ope().prop_map(ClassExpression::ObjectHasSelf),
        (prop::sample::select(vec!["age", "name"]), st_data_range())
            .prop_map(|(p, r)| ClassExpression::DataSomeValuesFrom(vec![dp(p)], r)),
        (prop::sample::select(vec!["age", "name"]), st_literal())
            .prop_map(|(p, l)| ClassExpression::DataHasValue(dp(p), l)),
        (0u32..4, prop::option::of(st_data_range()))
            .prop_map(|(n, r)| ClassExpression::DataMaxCardinality(n, dp("age"), r)),
    ]
    .boxed()
}

fn expression() -> BoxedStrategy<ClassExpression> {
    leaf()
        .prop_recursive(4, 24, 3, |inner| {
            prop_oneof![
                prop::collection::btree_set(inner.clone(), 2..4)
                    .prop_map(ClassExpression::ObjectIntersectionOf),
                prop::collection::btree_set(inner.clone(), 2..4)
                    .prop_map(ClassExpression::ObjectUnionOf),
                inner.clone().prop_map(ClassExpression::not),
                (st_ope(), inner.clone()).prop_map(|(p, c)| ClassExpression::some(p, c)),
                (st_ope(), inner.clone()).prop_map(|(p, c)| ClassExpression::all(p, c)),
                (0u32..5, st_ope(), prop::option::of(inner)).prop_map(|(n, p, c)| {
                    ClassExpression::ObjectMinCardinality(n, p, c.map(Box::new))
                }),
            ]
            .boxed()
        })
        .prop_filter("n-ary expressions of two", |e| match e {
            ClassExpression::ObjectIntersectionOf(s) | ClassExpression::ObjectUnionOf(s) => {
                s.len() >= 2
            }
            _ => true,
        })
        .boxed()
}

fn axiom_strategy() -> BoxedStrategy<Axiom> {
    prop_oneof![
        (expression(), expression()).prop_map(|(a, b)| Axiom::sub_class_of(a, b)),
        (expression(), expression())
            .prop_filter("two classes", |(a, b)| a != b)
            .prop_map(|(a, b)| Axiom::equivalent_classes([a, b])),
        (expression(), prop::sample::select(vec!["ada", "bob"]))
            .prop_map(|(a, i)| Axiom::class_assertion(a, ind(i))),
        (st_ope(), expression())
            .prop_map(|(p, c)| Axiom::new(AxiomKind::ObjectPropertyRange(p, c))),
        st_data_range().prop_map(|r| Axiom::new(AxiomKind::DataPropertyRange(dp("age"), r))),
        (st_ope(), st_ope()).prop_map(|(a, b)| Axiom::new(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(vec![a, b]),
            ObjectPropertyExpression::Property(op("teaches"))
        ))),
        (st_literal(), prop::sample::select(vec!["age", "name"]))
            .prop_map(|(l, p)| Axiom::new(AxiomKind::DataPropertyAssertion(dp(p), ind("bob"), l))),
    ]
    .boxed()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    #[test]
    fn class_expressions_round_trip(e in expression(), labels in any::<bool>()) {
        let v = uni();
        let r = if labels {
            Renderer::of_vocabulary(&v)
        } else {
            Renderer::new(v.prefixes().iter().cloned())
        };
        let text = r.class_expression(&e);
        let back = class_expression(&text, &v);
        prop_assert_eq!(back.as_ref().ok(), Some(&e), "text: {} error: {:?}", text, back.clone().err());
    }

    #[test]
    fn axioms_round_trip(a in axiom_strategy(), labels in any::<bool>()) {
        let v = uni();
        let r = if labels {
            Renderer::of_vocabulary(&v)
        } else {
            Renderer::new(v.prefixes().iter().cloned())
        };
        let text = r.axiom(&a).expect("a form");
        let back = axiom(&text, &v);
        prop_assert_eq!(back.as_ref().ok(), Some(&a), "text: {} error: {:?}", text, back.clone().err());
    }

    #[test]
    fn arbitrary_text_never_panics(s in "[ -~é]{0,40}") {
        let v = uni();
        let _ = class_expression(&s, &v);
        let _ = axiom(&s, &v);
        let _ = data_range(&s, &v);
    }
}

#[test]
fn punned_property_choose_prefers_exact_match_over_folded_across_kinds() {
    // Regression test for R3-1 / R4: `ex:p` is both an object property and a data property;
    // `right` matches a data property exactly while `RIGHT` matches an object property only
    // after case folding. Exact match across all candidate property kinds must outrank a
    // folded object-property match in both unbounded and bounded parsers.
    let mut v = Vocabulary::new([("ex", "http://ex.org/")]);
    v.add_entity(Entity::ObjectProperty(ObjectProperty::new(
        "http://ex.org/p",
    )));
    v.add_entity(Entity::DataProperty(DataProperty::new("http://ex.org/p")));
    v.add_entity(Entity::ObjectProperty(ObjectProperty::new(
        "http://ex.org/RIGHT",
    )));
    v.add_entity(Entity::DataProperty(DataProperty::new(
        "http://ex.org/right",
    )));

    let expected = Axiom::new(AxiomKind::SubDataPropertyOf(
        DataProperty::new("http://ex.org/p"),
        DataProperty::new("http://ex.org/right"),
    ));
    assert_eq!(axiom("ex:p SubPropertyOf right", &v).unwrap(), expected);
    assert_eq!(
        axiom_bounded("ex:p SubPropertyOf right", &v, 4096)
            .unwrap()
            .0,
        expected
    );
}

#[test]
fn bounded_diagnostics_omit_candidates_and_bound_long_ontology_labels() {
    // Regression test for R3-2 / R4: ambiguous and wrong-kind errors in bounded mode must
    // not copy full ontology labels into the error message or clone them into `candidates`.
    let mut v = Vocabulary::new([("ex", "http://ex.org/")]);
    let huge_label_a = format!("Alpha {}", "A".repeat(20_000));
    let huge_label_b = format!("Beta {}", "B".repeat(20_000));
    v.add_entity(Entity::Class(Class::new("http://ex.org/a/Dup")));
    v.add_label("http://ex.org/a/Dup", &huge_label_a);
    v.add_entity(Entity::Class(Class::new("http://ex.org/b/Dup")));
    v.add_label("http://ex.org/b/Dup", &huge_label_b);
    v.add_entity(Entity::ObjectProperty(ObjectProperty::new(
        "http://ex.org/ObjP",
    )));
    v.add_label("http://ex.org/ObjP", &huge_label_a);

    // Unbounded parser retains rich candidates.
    let rich_err = class_expression("Dup", &v).unwrap_err();
    assert_eq!(rich_err.kind, ErrorKind::Ambiguous);
    assert_eq!(rich_err.candidates.len(), 2);

    // Bounded parser bounds message and omits unused candidates.
    let BoundedError::Parse { error: amb_err, .. } =
        class_expression_bounded("Dup", &v, 4096).unwrap_err()
    else {
        panic!("expected bounded ambiguous parse error");
    };
    assert_eq!(amb_err.kind, ErrorKind::Ambiguous);
    assert!(
        amb_err.candidates.is_empty(),
        "bounded diagnostics must omit unused candidates"
    );
    assert!(
        amb_err.message.len() <= 512,
        "bounded ambiguous message too long: {}",
        amb_err.message.len()
    );
    assert!(
        amb_err.message.capacity() <= 640,
        "bounded ambiguous message over-allocated: {}",
        amb_err.message.capacity()
    );

    let BoundedError::Parse {
        error: kind_err, ..
    } = class_expression_bounded("ObjP", &v, 4096).unwrap_err()
    else {
        panic!("expected bounded kind parse error");
    };
    assert_eq!(kind_err.kind, ErrorKind::Kind);
    assert!(
        kind_err.candidates.is_empty(),
        "bounded kind diagnostics must omit unused candidates"
    );
    assert!(kind_err.message.len() <= 512);
}

#[test]
fn bounded_syntax_errors_stay_within_512_byte_limit() {
    // Regression test for R5-P2: syntax errors (`done`, `expected`, invalid IRI, invalid
    // number, invalid language tag) must never format unbounded token/IRI/literal text.
    let mut v = Vocabulary::new([
        ("ex", "http://ex.org/"),
        ("bad", &format!("not a valid scheme/{}/", "b".repeat(4_000))),
    ]);
    v.add_entity(Entity::Class(Class::new("http://ex.org/Short")));
    v.add_entity(Entity::AnnotationProperty(AnnotationProperty::new(
        "http://ex.org/ann",
    )));

    // 1. Long trailing word in `done()` after resolving only a short class.
    let long_trailing = format!("Short {}", "w".repeat(10_000));
    let BoundedError::Parse { error: e_done, .. } =
        class_expression_bounded(&long_trailing, &v, 256).unwrap_err()
    else {
        panic!("expected syntax error for long trailing word");
    };
    assert_eq!(e_done.kind, ErrorKind::Syntax);
    assert!(
        e_done.message.len() <= 512,
        "done msg: {}",
        e_done.message.len()
    );
    assert!(
        e_done.message.capacity() <= 640,
        "done cap: {}",
        e_done.message.capacity()
    );
    assert!(e_done.message.contains("does not continue"));

    // 2. Long unexpected string literal in `expected()` (also tests debug-escape streaming).
    let long_str = format!("Short and \"{}\"", "q\n".repeat(5_000));
    let BoundedError::Parse { error: e_exp, .. } =
        class_expression_bounded(&long_str, &v, 256).unwrap_err()
    else {
        panic!("expected syntax error for long unexpected literal");
    };
    assert_eq!(e_exp.kind, ErrorKind::Syntax);
    assert!(
        e_exp.message.len() <= 512,
        "expected msg: {}",
        e_exp.message.len()
    );
    assert!(
        e_exp.message.capacity() <= 640,
        "expected cap: {}",
        e_exp.message.capacity()
    );

    // 3. Long invalid expanded IRI in `resolve()` and `iri()`.
    let BoundedError::Parse { error: e_iri, .. } =
        class_expression_bounded("bad:X", &v, 10_000).unwrap_err()
    else {
        panic!("expected syntax error for invalid expanded IRI");
    };
    assert_eq!(e_iri.kind, ErrorKind::Syntax);
    assert!(
        e_iri.message.len() <= 512,
        "iri msg: {}",
        e_iri.message.len()
    );
    assert!(e_iri.message.contains("invalid IRI"));

    let BoundedError::Parse {
        error: e_ann_iri, ..
    } = axiom_bounded("ann Domain bad:X", &v, 10_000).unwrap_err()
    else {
        panic!("expected syntax error for invalid annotation domain IRI");
    };
    assert_eq!(e_ann_iri.kind, ErrorKind::Syntax);
    assert!(
        e_ann_iri.message.len() <= 512,
        "ann iri msg: {}",
        e_ann_iri.message.len()
    );
    assert!(e_ann_iri.message.contains("invalid IRI"));

    // 4. Long invalid number literal and long invalid language tag in `literal()`.
    let long_num = format!("1{}", "a".repeat(5_000));
    let BoundedError::Parse { error: e_num, .. } = literal_bounded(&long_num, &v, 256).unwrap_err()
    else {
        panic!("expected syntax error for long invalid number");
    };
    assert_eq!(e_num.kind, ErrorKind::Syntax);
    assert!(
        e_num.message.len() <= 512,
        "num msg: {}",
        e_num.message.len()
    );

    let long_lang = format!("\"hi\"@{}", "a".repeat(5_000));
    let BoundedError::Parse { error: e_lang, .. } =
        literal_bounded(&long_lang, &v, 256).unwrap_err()
    else {
        panic!("expected syntax error for long invalid language tag");
    };
    assert_eq!(e_lang.kind, ErrorKind::Syntax);
    assert!(
        e_lang.message.len() <= 512,
        "lang msg: {}",
        e_lang.message.len()
    );
}

#[test]
fn lookahead_uses_borrowed_prefix_components_across_hash_boundaries() {
    // Regression test for R5-P2: `Vocabulary::kinds_concat` must match across short,
    // 64-byte-boundary, and multi-chunk IRIs without allocating prefix expansions during
    // punned-property lookahead under a long default namespace.
    let ns_short = "http://ex.org/";
    let ns_64 = format!("http://ex.org/{}/", "a".repeat(44)); // 14 + 44 + 1 = 59; + "Exact" = 64
    // Omit a trailing `/`/`#` so `BigDt` is NOT indexed under `self.names` by `local_name`,
    // forcing both `BigDt` (hit) and `Cls` (miss) through the empty-prefix fallback stage.
    let ns_long = format!("http://ex.org/{}_", "z".repeat(20_000));
    let dt_64 = format!("{ns_64}Exact");
    assert_eq!(dt_64.len(), 64);
    let dt_long = format!("{ns_long}BigDt");

    let mut v = Vocabulary::new([
        ("ex", ns_short),
        ("b64", ns_64.as_str()),
        ("", ns_long.as_str()),
    ]);
    v.add_entity(Entity::ObjectProperty(ObjectProperty::new(
        "http://ex.org/p",
    )));
    v.add_entity(Entity::DataProperty(DataProperty::new("http://ex.org/p")));
    v.add_entity(Entity::Class(Class::new("http://ex.org/Cls")));
    v.add_entity(Entity::Datatype(Datatype::new(&dt_64)));
    v.add_entity(Entity::Datatype(Datatype::new(&dt_long)));

    assert_eq!(v.kinds_concat(ns_short, "Cls"), &[EntityKind::Class]);
    assert_eq!(v.kinds_concat(&ns_64, "Exact"), &[EntityKind::Datatype]);
    assert_eq!(v.kinds_concat(&ns_long, "BigDt"), &[EntityKind::Datatype]);
    assert!(v.kinds_concat(&ns_long, "Missing").is_empty());

    // Punned `p some Cls` with a 20 KiB default namespace: `data_ahead` checks `Cls` as a
    // datatype via `lookup_kinds` without allocating `<default_ns>Cls`, then resolves `Cls`
    // as an object restriction within a tight 256-byte budget.
    let (ce_cls, used_cls) = class_expression_bounded("p some Cls", &v, 256).unwrap();
    assert_eq!(
        ce_cls,
        ClassExpression::some(
            ObjectProperty::new("http://ex.org/p"),
            Class::new("http://ex.org/Cls"),
        )
    );
    assert!(
        used_cls < 128,
        "lookahead must not charge unexpanded default namespace: used={used_cls}"
    );

    // Prefixed datatype at the exact 64-byte chunk boundary selects the data restriction.
    let (ce_b64, _) = class_expression_bounded("p some b64:Exact", &v, 256).unwrap();
    assert_eq!(
        ce_b64,
        ClassExpression::DataSomeValuesFrom(
            vec![DataProperty::new("http://ex.org/p")],
            DataRange::Datatype(Datatype::new(&dt_64)),
        )
    );

    // Datatype reachable via the 20 KiB default namespace: lookahead identifies it as a
    // datatype without allocating, and actual resolution enforces the budget.
    let err = class_expression_bounded("p some BigDt", &v, 256).unwrap_err();
    assert!(
        matches!(err, BoundedError::Budget { .. }),
        "resolving 20 KiB datatype via default prefix must still trip budget: {err:?}"
    );
    let (ce_big, used_big) = class_expression_bounded("p some BigDt", &v, 30_000).unwrap();
    assert_eq!(
        ce_big,
        ClassExpression::DataSomeValuesFrom(
            vec![DataProperty::new("http://ex.org/p")],
            DataRange::Datatype(Datatype::new(&dt_long)),
        )
    );
    assert!(used_big >= dt_long.len());
}

#[test]
fn parse_with_stops_during_lex_parse_and_before_return() {
    let mut v = Vocabulary::new([("ex", "http://ex.org/")]);
    for i in 0..80 {
        let iri = format!("http://ex.org/ns{i}/Dup");
        v.add_entity(Entity::Class(Class::new(&iri)));
        v.add_label(&iri, &format!("Label {i}"));
    }
    v.add_entity(Entity::Class(Class::new("http://ex.org/A")));

    // 1) Stop during lexing of a long token stream
    let long_expr = (0..120).map(|_| "A").collect::<Vec<_>>().join(" and ");
    let mut lex_checks = 0usize;
    let err = parse_with(
        &long_expr,
        What::ClassExpression,
        &v,
        || {
            lex_checks += 1;
            if lex_checks == 2 {
                Err("stopped-in-lex")
            } else {
                Ok(())
            }
        },
        |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(err, "stopped-in-lex");

    // 2) Stop during ambiguity candidate materialization (never masks stop behind parse error)
    let mut amb_checks = 0usize;
    let err = parse_with(
        "Dup",
        What::ClassExpression,
        &v,
        || {
            amb_checks += 1;
            // After lex checks (2) + whole (1) + resolve (1), trip during candidate loop
            if amb_checks >= 5 {
                Err("stopped-in-ambiguity")
            } else {
                Ok(())
            }
        },
        |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(err, "stopped-in-ambiguity");

    // 3) Memory admission refusal during ambiguity candidate materialization
    let mut admitted = 0usize;
    let err = parse_with(
        "Dup",
        What::ClassExpression,
        &v,
        || Ok(()),
        |bytes| {
            admitted += bytes;
            if admitted > 1024 {
                Err("memory-exceeded")
            } else {
                Ok(())
            }
        },
    )
    .unwrap_err();
    assert_eq!(err, "memory-exceeded");

    // 4) Stop check right before returning success
    let mut final_checks = 0usize;
    let mut total_checks = 0usize;
    parse_with(
        "A",
        What::ClassExpression,
        &v,
        || {
            total_checks += 1;
            Ok::<(), ()>(())
        },
        |_| Ok(()),
    )
    .unwrap()
    .unwrap();
    assert!(total_checks >= 4);
    let err = parse_with(
        "A",
        What::ClassExpression,
        &v,
        || {
            final_checks += 1;
            if final_checks == total_checks {
                Err("stopped-before-return")
            } else {
                Ok(())
            }
        },
        |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(err, "stopped-before-return");
}

#[test]
fn parse_with_admits_prefixed_annotation_iri_and_stops_during_bucket_lookup() {
    let long_ns = format!("http://ex.org/{}/", "n".repeat(16_384));
    let mut v = Vocabulary::new([("ex", "http://ex.org/"), ("big", long_ns.as_str())]);
    v.add_entity(Entity::AnnotationProperty(AnnotationProperty::new(
        "http://ex.org/label",
    )));
    for i in 0..128 {
        let iri = format!("http://ex.org/ns{i}/Dup");
        v.add_entity(Entity::Class(Class::new(&iri)));
    }

    // 1) Short prefixed annotation range fits lexer budget (< 2 KiB), but its expanded
    //    16 KiB IRI is rejected by `Parser::iri` BEFORE allocating the expanded string.
    let mut admitted = 0usize;
    let err = parse_with(
        "ex:label Range big:T",
        What::Axiom,
        &v,
        || Ok(()),
        |bytes| {
            admitted += bytes;
            if admitted > 2048 {
                Err("iri-budget-exceeded")
            } else {
                Ok(())
            }
        },
    )
    .unwrap_err();
    assert_eq!(err, "iri-budget-exceeded");
    assert!(
        admitted > 16_384,
        "controller must see the full expanded IRI length before expansion: admitted={admitted}"
    );

    // 2) Large same-name bucket: stop INSIDE `charge_names_budget` while traversing the
    //    bucket (well before all 128 entities are allocated or ambiguity formatting runs).
    let mut bucket_admits = 0usize;
    let err = parse_with(
        "Dup",
        What::ClassExpression,
        &v,
        || Ok(()),
        |bytes| {
            bucket_admits += 1;
            if bucket_admits >= 5 {
                Err("stopped-during-bucket-lookup")
            } else {
                let _ = bytes;
                Ok(())
            }
        },
    )
    .unwrap_err();
    assert_eq!(err, "stopped-during-bucket-lookup");
    assert!(
        bucket_admits < 10,
        "must stop early during bucket traversal, not after allocating all 128 entities: {bucket_admits}"
    );

    // Also verify `check()` stops inside `charge_names_budget` on the 32-entry poll stride.
    let mut checks = 0usize;
    let err = parse_with(
        "Dup",
        What::ClassExpression,
        &v,
        || {
            checks += 1;
            // lex start (1) + lex end (2) + whole (3) + resolve (4) + bucket idx 0 (5) + idx 32 (6)
            if checks == 6 {
                Err("stopped-in-bucket-check")
            } else {
                Ok(())
            }
        },
        |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(err, "stopped-in-bucket-check");
}

#[test]
fn parse_with_counts_overlapping_iri_copies_and_polls_punned_lookahead() {
    let long_ns = format!("http://ex.org/{}/", "n".repeat(16_384));
    let long_iri = format!("{long_ns}T");
    let mut v = Vocabulary::new([("ex", "http://ex.org/"), ("big", long_ns.as_str())]);
    v.add_entity(Entity::Class(Class::new("http://ex.org/C")));
    v.add_entity(Entity::AnnotationProperty(AnnotationProperty::new(
        "http://ex.org/label",
    )));
    v.add_entity(Entity::ObjectProperty(ObjectProperty::new(&long_iri)));
    v.add_entity(Entity::DataProperty(DataProperty::new(&long_iri)));
    v.add_entity(Entity::ObjectProperty(ObjectProperty::new(
        "http://ex.org/p",
    )));
    v.add_entity(Entity::DataProperty(DataProperty::new("http://ex.org/p")));
    for i in 0..128 {
        v.add_entity(Entity::Class(Class::new(format!(
            "http://ex.org/ns{i}/Dup"
        ))));
    }

    // 1) Overlapping copies on a punned prefixed property (`big:T` as ObjectProperty +
    //    DataProperty): budget covers 1 copy (20 KiB) but not expanded + 2 owned entities
    //    (~48 KiB) -> refuses before constructing the overlapping copies.
    let mut admitted = 0usize;
    let err = parse_with(
        "big:T Range ex:C",
        What::Axiom,
        &v,
        || Ok(()),
        |bytes| {
            admitted += bytes;
            if admitted > 24_000 {
                Err("overlap-punned-refused")
            } else {
                Ok(())
            }
        },
    )
    .unwrap_err();
    assert_eq!(err, "overlap-punned-refused");
    assert!(
        admitted >= 48_000,
        "must charge expanded string + both owned entity copies: admitted={admitted}"
    );

    // 2) Overlapping copies in `Parser::iri` (`ex:label Range big:T`): budget covers 1 copy
    //    (20 KiB) but not the expanded string + owned NamedNode (~32 KiB).
    let mut iri_admitted = 0usize;
    let err = parse_with(
        "ex:label Range big:T",
        What::Axiom,
        &v,
        || Ok(()),
        |bytes| {
            iri_admitted += bytes;
            if iri_admitted > 24_000 {
                Err("overlap-annotation-iri-refused")
            } else {
                Ok(())
            }
        },
    )
    .unwrap_err();
    assert_eq!(err, "overlap-annotation-iri-refused");
    assert!(
        iri_admitted >= 32_000,
        "Parser::iri must charge both expanded string and owned Iri: {iri_admitted}"
    );

    // 3) Cancellation observed DURING punned-filler `data_ahead` / `lookup_kinds_with`
    //    before `resolve` even runs on the `Dup` bucket.
    let mut lookahead_checks = 0usize;
    let mut lookahead_admits = 0usize;
    let err = parse_with(
        "ex:p some Dup",
        What::ClassExpression,
        &v,
        || {
            lookahead_checks += 1;
            // After lex + whole + prop resolve of `ex:p`, `data_ahead` enters `lookup_kinds_with`
            // on the 128-entry `Dup` bucket and polls every 32 entries without admitting `Dup`.
            if lookahead_checks == 8 {
                Err("stopped-in-punned-lookahead")
            } else {
                Ok(())
            }
        },
        |bytes| {
            lookahead_admits += bytes;
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(err, "stopped-in-punned-lookahead");
    assert!(
        lookahead_admits < 4096,
        "must stop during lookahead before admitting the 128-entry Dup bucket: {lookahead_admits}"
    );

    // 4) Wrong-kind prefixed IRI (`big:OnlyProp` declared only as ObjectProperty, parsed
    //    as ClassExpression): `by_iri` does not allocate a wasted `Found::Unknown.iri`
    //    string when `others` is non-empty, so 2 copies (expanded + 1 Entity) are charged.
    let only_prop_iri = format!("{long_ns}OnlyProp");
    v.add_entity(Entity::ObjectProperty(ObjectProperty::new(&only_prop_iri)));
    let mut wrong_kind_admitted = 0usize;
    let err = parse_with(
        "big:OnlyProp",
        What::ClassExpression,
        &v,
        || Ok(()),
        |bytes| {
            wrong_kind_admitted += bytes;
            if wrong_kind_admitted > 24_000 {
                Err("wrong-kind-2copy-refused")
            } else {
                Ok(())
            }
        },
    )
    .unwrap_err();
    assert_eq!(err, "wrong-kind-2copy-refused");
    assert!(
        wrong_kind_admitted >= 32_000,
        "wrong-kind prefixed lookup must admit expanded + Entity copy before allocation: {wrong_kind_admitted}"
    );

    // 5) Name-resolved annotation IRI (`ap Domain 'Destination'` with a 16 KiB IRI behind
    //    the short label): `Parser::iri` moves the resolved `NamedNode` out of `es` without
    //    cloning the IRI string or the token, so a single admitted copy suffices.
    let ap_iri = format!("{EX}ap");
    let dest_iri = format!("{long_ns}Destination");
    v.add_entity(Entity::AnnotationProperty(AnnotationProperty::new(&ap_iri)));
    v.add_entity(Entity::Class(Class::new(&dest_iri)));
    v.add_label(&dest_iri, "Destination");
    let mut ann_admitted = 0usize;
    // The admission callback cannot see an unadmitted clone, so the test allocator
    // counts every byte the parse requests. Inputs are built before measuring.
    let (parsed, sample) = crate::classify::measure_allocations(|| {
        parse_with(
            "ap Domain 'Destination'",
            What::Axiom,
            &v,
            || Ok(()),
            |bytes| {
                ann_admitted += bytes;
                // Tight enough to fail if a second 16 KiB IRI copy were admitted,
                // while allowing the single admitted resolution of `Destination`.
                if ann_admitted > 24_000 {
                    Err("ann-second-copy-exceeded")
                } else {
                    Ok(())
                }
            },
        )
    });
    let requested = sample.requested_alloc_bytes + sample.requested_realloc_bytes;
    assert!(
        requested < 2 * dest_iri.len(),
        "annotation domain must allocate one resolved IRI copy, not clone it: {requested} bytes requested for a {} byte IRI",
        dest_iri.len()
    );
    let parsed =
        parsed.expect("annotation domain with moved IRI must fit within single-copy budget");
    match parsed {
        Ok(Parsed::Axiom(ax)) => match ax.kind {
            AxiomKind::AnnotationPropertyDomain(p, dom) => {
                assert_eq!(p.0.as_str(), ap_iri);
                assert_eq!(dom.as_str(), dest_iri);
            }
            other => panic!("expected AnnotationPropertyDomain, got {other:?}"),
        },
        other => panic!("expected Parsed::Axiom, got {other:?}"),
    }
    assert!(
        (16_000..=24_000).contains(&ann_admitted),
        "annotation domain must admit one resolved IRI copy: {ann_admitted}"
    );
}
