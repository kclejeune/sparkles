use super::super::tests::{class, ontology};
use super::*;
use std::sync::Arc;

const BASE: &str = "
    EquivalentClasses(:Palette ObjectOneOf(:red :blue :green :yellow :orange :purple))
    EquivalentClasses(:Other ObjectComplementOf(:Science))
    DisjointUnion(:Discipline :Science :Arts :Law)
    SubClassOf(:Other :Discipline)
    ClassAssertion(:Person :p)
";

fn certificate(extra: &str) -> Check<()> {
    let axioms = ontology(&format!("{BASE} {extra}"));
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let kb = Schema::read(&rows, &s)?;
    prove(&kb, &s)?;
    Ok(())
}

#[test]
fn choices_are_not_proofs_of_named_types_or_subsumptions() {
    let axioms = ontology(&format!("{BASE}
        SubClassOf(:Warm :Palette)
        DifferentIndividuals(:red :blue :green :yellow :orange :purple)
        SameIndividual(:red :scarlet)
        SameIndividual(:personAlias :p)
        SameIndividual(:first :second)
        EquivalentClasses(:Person ObjectUnionOf(:Man :Woman))
        DisjointClasses(:Man :Woman)
        ReflexiveObjectProperty(:knows)
        EquivalentClasses(:Aware ObjectIntersectionOf(:Person ObjectHasSelf(:knows)))
        EquivalentClasses(:Fan ObjectIntersectionOf(:Person ObjectHasValue(:likes :red)))
        EquivalentClasses(:Hobby ObjectIntersectionOf(:Person ObjectSomeValuesFrom(:likes :Palette)))
        EquivalentClasses(:Many ObjectIntersectionOf(:Person ObjectMinCardinality(3 :likes :Palette)))
        ObjectPropertyAssertion(:likes :p :scarlet)
        ObjectPropertyAssertion(:likes :p :blue)
        ObjectPropertyAssertion(:likes :p :green)
        ObjectPropertyRange(:major ObjectUnionOf(:Arts :Science :Law))
        ObjectPropertyAssertion(:major :p :law)
    "));
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let out = sat
        .classify(
            &rows,
            None,
            &Limits {
                bounds: true,
                ..Limits::default()
            },
        )
        .unwrap();
    assert!(out.complete && out.stats.bounds_certified && sat.excluded().is_empty());
    assert_eq!(out.consistency, Consistency::Consistent);
    assert!(out.taxonomy.top().classes.contains(&class("Discipline")));
    for (a, b) in [
        ("Arts", "Other"),
        ("Fan", "Hobby"),
        ("Many", "Hobby"),
        ("Person", "Aware"),
    ] {
        assert!(out.taxonomy.is_subclass(&class(a), &class(b)), "{a} {b}");
    }
    assert!(!out.taxonomy.is_subclass(&class("Hobby"), &class("Fan")));
    let types = sat.realization().unwrap().types;
    let (_, p) = types
        .iter()
        .find(|(n, _)| n.as_str() == "urn:bounds:p")
        .unwrap();
    for t in ["Many", "Fan", "Aware"] {
        assert!(p.contains(&class(t)), "{t}");
    }
    for t in ["Woman", "Man", "Science", "Other"] {
        assert!(!p.contains(&class(t)), "{t}");
    }
    for name in ["first", "second", "personAlias"] {
        let (_, row) = types
            .iter()
            .find(|(n, _)| n.as_str() == format!("urn:bounds:{name}"))
            .unwrap();
        assert!(row.contains(&class("Discipline")));
        assert_eq!(row.contains(&class("Many")), name == "personAlias");
    }
    assert!(types.iter().all(|(_, ts)| !ts.contains(&class("Warm"))));
}

#[test]
fn explicit_and_implicit_role_closures_and_string_constraints() {
    certificate(r#"
        EquivalentDataProperties(:id :code)
        FunctionalDataProperty(:id)
        HasKey(:Person () (:id))
        DataPropertyAssertion(:code :p "p")
        DataPropertyDomain(:code :Person)
        DataPropertyAssertion(:id :q "q")
        DisjointDataProperties(:code :other)
        InverseObjectProperties(:entry :enteredBy)
        FunctionalObjectProperty(:entry)
        ObjectPropertyAssertion(:entry :p :college)
        ClassAssertion(:School :college)
        EquivalentClasses(:Enrolled ObjectIntersectionOf(:Person ObjectExactCardinality(1 :entry :School)))
        EquivalentClasses(:PartTime ObjectIntersectionOf(:Person ObjectMaxCardinality(1 :course :Course)))
        EquivalentClasses(:Restricted ObjectIntersectionOf(:School ObjectAllValuesFrom(:member :Woman)))
        DisjointClasses(:Woman :Man)
        SymmetricObjectProperty(:near)
        TransitiveObjectProperty(:near)
        ObjectPropertyDomain(:near :Place)
        ObjectPropertyAssertion(:near :a :b)
        ObjectPropertyAssertion(:near :b :c)
        SubObjectPropertyOf(ObjectPropertyChain(:enteredBy :likes) :has)
        ObjectPropertyAssertion(:likes :p :red)
        ObjectPropertyRange(:has :Palette)
    "#).unwrap();
}

#[test]
fn conflicts_and_unproved_distinctness_decline() {
    for extra in [
        "ClassAssertion(:Science :x) ClassAssertion(:Other :x)",
        "SameIndividual(:u :v) DifferentIndividuals(:u :v)",
        "NegativeObjectPropertyAssertion(:r :a :c) TransitiveObjectProperty(:r) ObjectPropertyAssertion(:r :a :b) ObjectPropertyAssertion(:r :b :c)",
        "IrreflexiveObjectProperty(:p) ReflexiveObjectProperty(:p)",
        "SubObjectPropertyOf(ObjectPropertyChain(:r ObjectInverseOf(:r)) :s) IrreflexiveObjectProperty(:s) ObjectPropertyAssertion(:r :x :y)",
        "DisjointObjectProperties(:s :r) SubObjectPropertyOf(:r :s) ObjectPropertyAssertion(:r :a :b)",
        "AsymmetricObjectProperty(:p) SymmetricObjectProperty(:p) ObjectPropertyAssertion(:p :a :b)",
        "InverseFunctionalObjectProperty(:r) ObjectPropertyAssertion(:r :a :v) ObjectPropertyAssertion(:r :b :v)",
        r#"HasKey(:Person () (:id)) DataPropertyAssertion(:id :p "x") DataPropertyAssertion(:id :q "x")"#,
        r#"FunctionalDataProperty(:id) DataPropertyAssertion(:id :p "x") DataPropertyAssertion(:id :p "y")"#,
        r#"DisjointDataProperties(:id :code) SubDataPropertyOf(:code :id) DataPropertyAssertion(:code :p "x")"#,
        "EquivalentClasses(:Many ObjectMinCardinality(2 :likes :Palette)) ObjectPropertyAssertion(:likes :p :red) ObjectPropertyAssertion(:likes :p :blue)",
        "ClassAssertion(ObjectComplementOf(:Other) :p)",
        "SubClassOf(:Person owl:Nothing)",
    ] {
        assert!(matches!(certificate(extra), Err(Stop::Decline)), "{extra}");
    }
}

#[test]
fn refusal_and_stop_during_model_construction_are_distinct() {
    let axioms = ontology(BASE);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let kb = Schema::read(&rows, &s).unwrap();
    let denied = Meter::new(Some(&|_| false));
    let refused = Scratch {
        meter: &denied,
        limits: s.limits,
        work: Cell::new(0),
    };
    assert!(matches!(
        prove(&kb, &refused),
        Err(Stop::Caller(Error::Memory { .. }))
    ));
    assert_eq!(denied.mark(), 0);
    let limits = Limits {
        cancelled: Some(Arc::new(|| true)),
        ..Limits::default()
    };
    let stopped = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    assert!(matches!(
        prove(&kb, &stopped),
        Err(Stop::Caller(Error::Cancelled))
    ));
    assert_eq!(stopped.work.get(), 32);
    let limits = Limits {
        deadline: Some(Instant::now()),
        ..Limits::default()
    };
    let timed = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    assert!(matches!(
        prove(&kb, &timed),
        Err(Stop::Caller(Error::Timeout))
    ));
    assert_eq!(timed.work.get(), 32);
}

#[test]
fn finite_projection_preserves_empty_and_assertion_only_properties() {
    let axioms = ontology(&format!(
        r#"{BASE}
        SubObjectPropertyOf(:r :s)
        DisjointObjectProperties(:r :s)
        ObjectPropertyAssertion(:onlyHere :p :red)
        DataPropertyAssertion(:tag :p "red")"#
    ));
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let session = Session {
        limits: &Limits::default(),
        admitted: &Arc::new(AtomicUsize::new(0)),
        held: 0,
        peak: Cell::new(0),
        defer: Cell::new(false),
    };
    let (_, stats) = attempt(&mut sat, &rows, &session).unwrap();
    assert!(stats.bounds_certified);
    let mut empty = None;
    let mut only_here = false;
    let mut tag = false;
    for object in [true, false] {
        assert_eq!(
            sat.visit_property_hierarchy(object, &mut |p, bottom, up| {
                match p {
                    "urn:bounds:r" if object => {
                        empty = Some(bottom);
                        let mut found = false;
                        for q in up {
                            found |= q == "urn:bounds:s";
                        }
                        assert!(found);
                    }
                    "urn:bounds:onlyHere" if object => only_here = true,
                    "urn:bounds:tag" if !object => tag = true,
                    _ => {}
                }
                true
            }),
            Some(true)
        );
    }
    assert_eq!(empty, Some(true));
    assert!(only_here && tag);
}

#[test]
fn finite_projection_releases_large_string_closure_before_exact_run() {
    use std::fmt::Write;
    let mut body = BASE.to_owned();
    for i in 0..4096 {
        writeln!(body, r#"DataPropertyAssertion(:tag :p "v{i}")"#).unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let kb = Schema::read(&rows, &s).unwrap();
    assert!(meter.live() < meter.peak() / 4, "data closure retained");
    let before = meter.live();
    let lower = prove(&kb, &s).unwrap();
    assert_eq!(meter.live(), before + vec_bytes(&lower));
    drop((kb, lower));
    meter.settle(0, 0, 0);
    let projected = checked_projection(&rows, &s).unwrap();
    assert_eq!(meter.live(), vec_bytes(&projected) + heap(&projected));
    drop(projected);
    let mut sat = Saturation::new();
    let cap = sat.pre_plan_live_bytes_poll(0, s.limits).unwrap() + meter.peak();
    let session = Session {
        limits: &Limits {
            max_memory: Some(cap),
            ..Limits::default()
        },
        admitted: &Arc::new(AtomicUsize::new(0)),
        held: 0,
        peak: Cell::new(0),
        defer: Cell::new(false),
    };
    let (_, stats) = attempt(&mut sat, &rows, &session).unwrap();
    assert!(stats.bounds_certified && stats.peak_memory <= cap);
}
