use super::*;

fn ontology(body: &str) -> Vec<Axiom> {
    let text = format!(
        "Prefix(:=<urn:shapes:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) \
         Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>) \
         Prefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>) Ontology({body})"
    );
    crate::ofn_read::parse(&text)
        .unwrap()
        .axioms
        .into_iter()
        .collect()
}

fn class(n: &str) -> Class {
    Class::new(format!("urn:shapes:{n}"))
}

fn run(body: &str, limits: &Limits) -> (Classification, Saturation) {
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut s = Saturation::new();
    let out = s.classify(&rows, None, limits).unwrap();
    (out, s)
}

/// One thread with the bounds on, which a test build leaves off.
fn default() -> Limits {
    Limits {
        threads: 1,
        bounds: true,
        ..Limits::default()
    }
}

/// The answer of `body` with the bounds, which must be certified by `runs` complete
/// runs, be the same at one and four threads under both expansions, and equal the
/// answer of `same`, an ontology that the classifier reads without the bounds.
fn certified(body: &str, same: &str, runs: usize) -> Classification {
    let (reference, whole) = run(same, &default());
    assert!(reference.complete, "the reference is complete");
    assert_eq!(reference.stats.shape_runs, 0);
    let (without, _) = run(
        body,
        &Limits {
            bounds: false,
            ..default()
        },
    );
    assert!(!without.complete && !without.stats.shape_certified);
    let mut first = None;
    for threads in [1, 4] {
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            let (out, sat) = run(
                body,
                &Limits {
                    threads,
                    expansion,
                    strict: true,
                    bounds: true,
                    ..Limits::default()
                },
            );
            assert!(out.complete && out.incomplete.is_empty());
            assert!(out.stats.shape_certified);
            assert_eq!(out.stats.shape_runs, runs);
            assert!(sat.excluded().is_empty());
            assert_eq!(out.consistency, reference.consistency);
            assert_eq!(out.taxonomy, reference.taxonomy);
            assert_eq!(sat.realization(), whole.realization());
            first.get_or_insert(out);
        }
    }
    first.unwrap()
}

/// The answer of `body`, which the bounds must leave as the run gave it.
fn declined(body: &str) -> Classification {
    let (out, sat) = run(body, &default());
    assert!(!out.complete && !out.stats.shape_certified);
    assert!(!sat.excluded().is_empty());
    out
}

#[test]
fn an_undefined_datatype_as_a_range_is_any_value() {
    let out = certified(
        "DataPropertyRange(:d :Unit) DataPropertyDomain(:d :Measured)
         SubClassOf(:Length DataSomeValuesFrom(:d xsd:string))
         ClassAssertion(:Length :l)",
        "DataPropertyDomain(:d :Measured)
         SubClassOf(:Length DataSomeValuesFrom(:d xsd:string))
         ClassAssertion(:Length :l)",
        1,
    );
    assert!(
        out.taxonomy
            .is_subclass(&class("Length"), &class("Measured"))
    );
    // on the right of an inclusion the datatype may hold every value, so the
    // restriction is satisfiable and gives the domain
    certified(
        "SubClassOf(:A DataSomeValuesFrom(:d :Unit)) DataPropertyDomain(:d :B)",
        "SubClassOf(:A DataSomeValuesFrom(:d rdfs:Literal)) DataPropertyDomain(:d :B)",
        1,
    );
}

#[test]
fn an_undefined_datatype_on_the_left_alone_is_empty() {
    // the datatype may be empty, so the inclusion says nothing
    certified(
        "SubClassOf(DataSomeValuesFrom(:d :Unit) :C) SubClassOf(:A :B)
         SubClassOf(:A DataSomeValuesFrom(:d xsd:string))",
        "SubClassOf(:A :B) Declaration(Class(:C))
         SubClassOf(:A DataSomeValuesFrom(:d xsd:string))",
        1,
    );
}

#[test]
fn an_undefined_datatype_on_both_sides_declines_when_the_readings_differ() {
    // `:Unit` may or may not hold a string, so `:D` is below `:C` in one reading only
    let out = declined(
        "EquivalentClasses(:C DataSomeValuesFrom(:d :Unit))
         SubClassOf(:D DataSomeValuesFrom(:d xsd:string))",
    );
    assert_eq!(out.stats.shape_runs, 2);
    assert!(!out.taxonomy.is_subclass(&class("D"), &class("C")));
    // without such a class the two readings agree
    certified(
        "EquivalentClasses(:C DataSomeValuesFrom(:d :Unit)) SubClassOf(:C :B)",
        "SubClassOf(:C DataSomeValuesFrom(:d rdfs:Literal)) SubClassOf(:C :B)",
        2,
    );
}

#[test]
fn a_literal_of_a_datatype_outside_the_map_is_some_value() {
    let out = certified(
        "DataPropertyDomain(:d :Dated) SubClassOf(:Dated :Thing)
         DataPropertyAssertion(:d :a \"2010-10-21T19:15:25Z\"^^<xsd:dateTime>)
         DataPropertyAssertion(:d :b \"NULL\"^^rdfs:Literal)
         DataPropertyAssertion(:d :c \"x\"^^:Code)
         NegativeDataPropertyAssertion(:d :e \"y\"^^:Code)
         ClassAssertion(:Other :e)",
        "DataPropertyDomain(:d :Dated) SubClassOf(:Dated :Thing)
         ClassAssertion(DataSomeValuesFrom(:d rdfs:Literal) :a)
         ClassAssertion(DataSomeValuesFrom(:d rdfs:Literal) :b)
         ClassAssertion(DataSomeValuesFrom(:d rdfs:Literal) :c)
         ClassAssertion(:Other :e)",
        2,
    );
    assert_eq!(out.consistency, Consistency::Consistent);
    // the range of the property takes the literal whose datatype names one of the map
    certified(
        "DataPropertyRange(:d xsd:dateTime) DataPropertyDomain(:d :Dated)
         DataPropertyAssertion(:d :a \"2010-10-21T19:15:25Z\"^^<xsd:dateTime>)",
        "DataPropertyRange(:d xsd:dateTime) DataPropertyDomain(:d :Dated)
         ClassAssertion(DataSomeValuesFrom(:d rdfs:Literal) :a)",
        2,
    );
}

#[test]
fn a_literal_that_the_axioms_tell_apart_declines() {
    // the two values may be one, which the upper bound's two strings are not
    let out = declined(
        "FunctionalDataProperty(:d)
         DataPropertyAssertion(:d :a \"x\"^^:Code) DataPropertyAssertion(:d :a \"y\"^^:Code)",
    );
    assert_eq!(out.stats.shape_runs, 2);
    assert!(out.consistent);
    // the value may be an integer, which the upper bound's string is not
    let out =
        declined("DataPropertyRange(:d xsd:integer) DataPropertyAssertion(:d :a \"x\"^^:Code)");
    assert!(out.consistent);
    // a property without a value: every reading is inconsistent, as the lower bound is
    let (out, _) = run(
        "DataPropertyRange(:d DataComplementOf(rdfs:Literal))
         DataPropertyAssertion(:d :a \"x\"^^:Code)",
        &default(),
    );
    assert!(out.complete && out.stats.shape_certified && !out.consistent);
    assert_eq!(out.stats.shape_runs, 1);
}

#[test]
fn a_pattern_is_bounded_by_its_datatype_and_one_string() {
    let out = certified(
        "SubClassOf(:Amino DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern \"[A-Z]\")))
         SubClassOf(:Codon DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern \"([ACGT]{3})+\")))
         SubClassOf(:Score ObjectUnionOf(DataSomeValuesFrom(:d xsd:double) DataSomeValuesFrom(:d xsd:float)))
         DataPropertyDomain(:d :Valued)",
        "SubClassOf(:Amino DataSomeValuesFrom(:d xsd:string))
         SubClassOf(:Codon DataSomeValuesFrom(:d xsd:string))
         SubClassOf(:Score ObjectUnionOf(DataSomeValuesFrom(:d xsd:double) DataSomeValuesFrom(:d xsd:float)))
         DataPropertyDomain(:d :Valued)",
        2,
    );
    assert!(out.taxonomy.is_subclass(&class("Amino"), &class("Valued")));
    assert!(out.taxonomy.is_subclass(&class("Score"), &class("Valued")));
}

#[test]
fn a_pattern_that_the_axioms_tell_apart_declines() {
    // no string matches, so the class is empty, which only the upper bound shows
    let out = declined(
        "SubClassOf(:A DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern \"[^\\\\s\\\\S]\")))
         SubClassOf(:A :B)",
    );
    assert_eq!(out.stats.shape_runs, 2);
    // two patterns without a common string on a functional property: the class is
    // empty, which the lower bound does not show
    declined(
        "FunctionalDataProperty(:d)
         SubClassOf(:A DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern \"a\")))
         SubClassOf(:A DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern \"b\")))",
    );
    // two patterns with a common string that the upper bound does not pick
    declined(
        "FunctionalDataProperty(:d)
         SubClassOf(:A DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern \"a+\")))
         SubClassOf(:A DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern \"a*\")))",
    );
    // a pattern on the left: a string value may or may not match it
    declined(
        "SubClassOf(DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern \"a+\")) :C)
         SubClassOf(:A DataHasValue(:d \"b\"))",
    );
}

#[test]
fn a_run_without_such_a_construct_starts_no_bound() {
    // a defined datatype stands for its definition
    let (out, _) = run(
        "DatatypeDefinition(:Small DatatypeRestriction(xsd:integer xsd:maxInclusive \"9\"^^xsd:integer))
         DataPropertyRange(:d :Small) SubClassOf(:A DataHasValue(:d \"10\"^^xsd:integer))",
        &default(),
    );
    assert_eq!(out.stats.shape_runs, 0);
    assert!(!out.stats.shape_certified);
    // an axiom left out for another reason
    let (out, _) = run(
        "SubClassOf(:A DataHasValue(:d \"x\"^^xsd:integer)) SubClassOf(:A :B)",
        &default(),
    );
    assert!(!out.complete);
    assert_eq!(out.stats.shape_runs, 0);
}

#[test]
fn the_rewrites_keep_the_polarity_of_each_position() {
    let defined = FxHashSet::default();
    let unit = || R::Datatype(Datatype::new("urn:shapes:Unit"));
    let some = |r: R| C::DataSomeValuesFrom(vec![DataProperty::new("urn:shapes:d")], r);
    let most = |r: R| C::DataMaxCardinality(1, DataProperty::new("urn:shapes:d"), Some(r));
    let a = C::Class(class("A"));
    let lower = |ax: &K| {
        let mut wide = BTreeSet::new();
        let mut out = Vec::new();
        Rewrite {
            upper: false,
            defined: &defined,
            wide: &mut wide,
            left: EXPR_NODES,
        }
        .axiom(ax, &mut out)
        .unwrap();
        (out, wide.len())
    };
    // on the right an existential grows and a maximum shrinks its range
    let (out, wide) = lower(&K::SubClassOf(a.clone(), some(unit())));
    assert_eq!(out, [K::SubClassOf(a.clone(), some(any_value()))]);
    assert_eq!(wide, 1);
    let (out, wide) = lower(&K::SubClassOf(a.clone(), most(unit())));
    assert_eq!(out, [K::SubClassOf(a.clone(), most(no_value()))]);
    assert_eq!(wide, 0);
    // on the left and under a complement the directions are exchanged
    let (out, _) = lower(&K::SubClassOf(some(unit()), a.clone()));
    assert_eq!(out, [K::SubClassOf(some(no_value()), a.clone())]);
    let (out, _) = lower(&K::SubClassOf(most(unit()), a.clone()));
    assert_eq!(out, [K::SubClassOf(most(any_value()), a.clone())]);
    let (out, _) = lower(&K::SubClassOf(
        a.clone(),
        C::ObjectComplementOf(Box::new(some(unit()))),
    ));
    assert_eq!(
        out,
        [K::SubClassOf(
            a.clone(),
            C::ObjectComplementOf(Box::new(some(no_value())))
        )]
    );
    let (out, _) = lower(&K::SubClassOf(
        a.clone(),
        some(R::ComplementOf(Box::new(unit()))),
    ));
    assert_eq!(
        out,
        [K::SubClassOf(
            a.clone(),
            some(R::ComplementOf(Box::new(no_value())))
        )]
    );
    // a literal the upper bound reads as one of the map
    let l = Literal::typed("7", "xsd:int");
    assert!(unvalued(&l));
    assert_eq!(
        pick(&l),
        Literal::typed("7", "http://www.w3.org/2001/XMLSchema#int")
    );
    assert_eq!(
        pick(&Literal::typed("seven", "xsd:int")),
        Literal::simple("seven")
    );
    assert_eq!(
        pick(&Literal::typed("NULL", crate::vocab::RDFS_LITERAL)),
        Literal::simple("NULL")
    );
    assert!(!unvalued(&Literal::simple("a")));
    assert!(!unvalued(&Literal::lang("a", "en").unwrap()));
}
