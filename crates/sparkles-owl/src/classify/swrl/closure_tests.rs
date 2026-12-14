use super::*;
use crate::ofn_read;
use std::sync::atomic::{AtomicUsize, Ordering};

fn role(name: &str) -> ObjectPropertyExpression {
    ObjectPropertyExpression::Property(ObjectProperty::new(format!("urn:{name}")))
}

fn names(n: usize) -> Vec<NamedIndividual> {
    (0..n)
        .map(|i| NamedIndividual::new(format!("urn:i{i}")))
        .collect()
}

fn individual(i: usize) -> Individual {
    Individual::named(format!("urn:i{i}"))
}

fn parse(body: &str) -> Vec<K> {
    let doc = ofn_read::parse(&format!(
        "Prefix(:=<urn:>) Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>) Ontology({body})"
    ))
    .unwrap();
    doc.axioms.into_iter().map(|a| a.kind).collect()
}

fn scratch<'m>(meter: &'m Meter<'m>, limits: &'m Limits) -> Scratch<'m> {
    Scratch {
        meter,
        limits,
        work: Cell::new(0),
    }
}

#[test]
fn swrl_paths_match_positive_length_reference_on_every_three_vertex_graph() {
    let p = role("p");
    let q = role("q");
    let inds = names(3);
    let limits = Limits::default();
    let meter = Meter::new(None);
    for mask in 0..512 {
        let mut axioms = vec![
            K::TransitiveObjectProperty(p.inverse()),
            K::SubObjectPropertyOf(
                SubObjectPropertyExpression::Chain(vec![p.inverse(), p.clone(), p.inverse()]),
                q.inverse(),
            ),
        ];
        let mut reach = [[false; 3]; 3];
        for (a, row) in reach.iter_mut().enumerate() {
            for (b, cell) in row.iter_mut().enumerate() {
                if mask & (1 << (a * 3 + b)) != 0 {
                    *cell = true;
                    axioms.push(K::ObjectPropertyAssertion(
                        p.clone(),
                        individual(a),
                        individual(b),
                    ));
                }
            }
        }
        // Floyd-Warshall with no initial diagonal. The inverse head
        // reverses the three-step composition a -> x <- y -> b.
        for k in 0..3 {
            for a in 0..3 {
                for b in 0..3 {
                    reach[a][b] |= reach[a][k] && reach[k][b];
                }
            }
        }
        let s = scratch(&meter, &limits);
        let refs = axioms.iter().collect::<Vec<_>>();
        let facts = Facts::build(&inds, &Saturation::new(), &refs, &s)
            .unwrap()
            .unwrap();
        for a in 0..3 {
            for b in 0..3 {
                let chain =
                    (0..3).any(|x| (0..3).any(|y| reach[a][x] && reach[y][x] && reach[y][b]));
                assert_eq!(
                    facts.has_obj_edge(&p, a, b),
                    reach[a][b],
                    "p({a},{b}) mask={mask}"
                );
                assert_eq!(
                    facts.has_obj_edge(&q, a, b),
                    chain,
                    "q({a},{b}) mask={mask}"
                );
            }
        }
        drop(facts);
        assert_eq!(meter.live(), 0);
    }
}

#[test]
fn swrl_late_union_rekeys_both_endpoints_types_literals_and_disjointness() {
    let axioms = parse(
        r#"
        DifferentIndividuals(:i4 :i6)
        ClassAssertion(:A :i4)
        DataPropertyAssertion(:d :i4 "01"^^xsd:integer)
        SubDataPropertyOf(:d :e)
        SubDataPropertyOf(:e :d)
        ObjectPropertyAssertion(:left :i5 :i4)
        ObjectPropertyAssertion(:right :i6 :i3)
        SubObjectPropertyOf(ObjectPropertyChain(:left ObjectInverseOf(:right)) ObjectInverseOf(:hit))
        InverseFunctionalObjectProperty(:g)
        ObjectPropertyAssertion(:g :i4 :i2)
        ObjectPropertyAssertion(:g :i3 :i1)
        FunctionalObjectProperty(:f)
        ObjectPropertyAssertion(:f :i0 :i1)
        ObjectPropertyAssertion(:a :i0 :i5)
        ObjectPropertyAssertion(:b :i5 :i2)
        SubObjectPropertyOf(ObjectPropertyChain(:a :b) :f)
        DLSafeRule(Body(ObjectPropertyAtom(ObjectInverseOf(:hit) :i5 Variable(:x))
                        DataPropertyAtom(:e :i3 "1.0"^^xsd:decimal)
                        DifferentIndividualsAtom(:i3 Variable(:x)))
                   Head(ClassAtom(:Derived Variable(:x))))
    "#,
    );
    let inds = names(7);
    let limits = Limits::default();
    let meter = Meter::new(None);
    for reverse in [false, true] {
        let s = scratch(&meter, &limits);
        let mut refs: Vec<_> = axioms.iter().collect();
        if reverse {
            refs.reverse();
        }
        let facts = Facts::build(&inds, &Saturation::new(), &refs, &s)
            .unwrap()
            .unwrap();
        assert!(facts.same(1, 2) && facts.same(3, 4));
        assert_eq!(facts.diff(3, 6, &s).unwrap(), Some(true));
        assert_eq!(
            facts
                .has_class_expr(3, &C::Class(Class::new("urn:A")), &s)
                .unwrap(),
            Some(true)
        );
        assert!(facts.has_obj_edge(&role("hit"), 6, 5));
        assert!(facts.has_obj_edge(&role("left"), 5, 3));
        assert_eq!(facts.data_for("urn:e", 3).len(), 1);
        for (lex, dt, equal) in [("1.0", "decimal", true), ("1.0", "double", false)] {
            let lit = Literal::typed(lex, &format!("http://www.w3.org/2001/XMLSchema#{dt}"));
            assert_eq!(
                facts.has_data_edge("urn:e", 3, &lit, &s).unwrap(),
                Some(equal)
            );
        }
        let K::DlSafeRule(rule) = axioms.last().unwrap() else {
            panic!()
        };
        let mut out = Vec::new();
        let mut held = Held::new(&meter);
        assert!(eval_rule_forward(rule, &facts, &s, &mut out, &mut held, 10).unwrap());
        assert_eq!(
            out,
            vec![K::ClassAssertion(
                C::Class(Class::new("urn:Derived")),
                individual(6)
            )]
        );
        drop((out, held, facts));
        assert_eq!(meter.live(), 0);
    }
}

#[test]
fn swrl_anonymous_intermediate_only_binds_after_equality_to_a_name() {
    let mut axioms = parse("
        ObjectPropertyAssertion(:p :i0 _:m)
        ObjectPropertyAssertion(:q _:m :i2)
        SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r)
        DLSafeRule(Body(ObjectPropertyAtom(:p :i0 Variable(:x)) ObjectPropertyAtom(:q Variable(:x) :i2))
                   Head(ClassAtom(:Derived Variable(:x))))");
    let inds = names(3);
    let limits = Limits::default();
    let meter = Meter::new(None);
    let K::ObjectPropertyAssertion(_, _, blank) = &axioms[0] else {
        panic!()
    };
    let alias = K::SameIndividual(BTreeSet::from([individual(1), blank.clone()]));
    for named in [false, true] {
        if named {
            axioms.push(alias.clone());
        }
        let s = scratch(&meter, &limits);
        let refs = axioms.iter().collect::<Vec<_>>();
        let facts = Facts::build(&inds, &Saturation::new(), &refs, &s)
            .unwrap()
            .unwrap();
        assert!(facts.has_obj_edge(&role("r"), 0, 2));
        let K::DlSafeRule(rule) = &axioms[3] else {
            panic!()
        };
        let mut out = Vec::new();
        let mut held = Held::new(&meter);
        assert!(eval_rule_forward(rule, &facts, &s, &mut out, &mut held, 10).unwrap());
        assert_eq!(out.len(), usize::from(named));
        if named {
            assert_eq!(
                out[0],
                K::ClassAssertion(C::Class(Class::new("urn:Derived")), individual(1))
            );
        }
    }
    assert_eq!(meter.live(), 0);
}

#[test]
fn swrl_aliases_and_sparse_paths_fit_linear_input_work() {
    let n = 512;
    let inds = names(2 * n);
    let mut rows = vec![
        K::SameIndividual((0..n).map(individual).collect()),
        K::ObjectPropertyAssertion(role("same"), individual(0), individual(1)),
        K::TransitiveObjectProperty(role("sparse")),
        K::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(vec![role("sparse"), role("sparse").inverse()]),
            role("loop"),
        ),
    ];
    for i in (n..2 * n).step_by(2) {
        rows.push(K::ObjectPropertyAssertion(
            role("sparse"),
            individual(i),
            individual(i + 1),
        ));
    }
    let refs = rows.iter().collect::<Vec<_>>();
    let meter = Meter::new(None);
    let limits = Limits::default();
    let s = scratch(&meter, &limits);
    s.work.set(SWRL_WORK_BUDGET - 64 * n);
    let facts = Facts::build(&inds, &Saturation::new(), &refs, &s)
        .unwrap()
        .unwrap();
    assert_eq!(facts.objects.get(&role("same")).unwrap().edges.len(), 1);
    assert!(facts.has_obj_edge(&role("same"), n - 1, n - 2));
    assert_eq!(facts.objects.get(&role("loop")).unwrap().edges.len(), n / 2);
    assert_eq!(
        facts.objects.get(&role("sparse")).unwrap().edges.len(),
        n / 2
    );
}

#[test]
fn swrl_closure_stops_and_releases_during_traversal_and_admission() {
    let inds = names(48);
    let mut rows = vec![K::TransitiveObjectProperty(role("p"))];
    for i in 0..inds.len() {
        rows.push(K::ObjectPropertyAssertion(
            role("p"),
            individual(i),
            individual((i + 1) % inds.len()),
        ));
    }
    let refs = rows.iter().collect::<Vec<_>>();
    let sat = Saturation::new();
    let limits = Limits::default();
    let meter = Meter::new_with_live(None, 17);
    let s = scratch(&meter, &limits);
    let facts = Facts::build(&inds, &sat, &refs, &s).unwrap().unwrap();
    assert_eq!(facts.objects.get(&role("p")).unwrap().edges.len(), 48 * 48);
    drop(facts);
    let total = s.work.get();
    assert_eq!(meter.live(), 17);
    for available in [0, total / 2, total - 1] {
        s.work.set(SWRL_WORK_BUDGET - available);
        assert!(Facts::build(&inds, &sat, &refs, &s).unwrap().is_none());
        assert_eq!(s.work.get(), SWRL_WORK_BUDGET + 1);
        assert_eq!(meter.live(), 17);
    }
    for cap in [18, meter.peak() / 2, meter.peak() - 1] {
        let admit = |bytes| bytes <= cap;
        let limited = Meter::new_with_live(Some(&admit), 17);
        let s = scratch(&limited, &limits);
        assert!(matches!(
            Facts::build(&inds, &sat, &refs, &s),
            Err(Error::Memory { .. })
        ));
        assert_eq!(limited.live(), 17);
    }
    for at in [1, total / 64, total / 32] {
        let calls = AtomicUsize::new(0);
        let limits = Limits {
            cancelled: Some(Arc::new(move || {
                calls.fetch_add(1, Ordering::Relaxed) + 1 == at
            })),
            ..Limits::default()
        };
        let s = scratch(&meter, &limits);
        assert!(matches!(
            Facts::build(&inds, &sat, &refs, &s),
            Err(Error::Cancelled)
        ));
        assert_eq!(s.work.get(), at * 32);
        assert_eq!(meter.live(), 17);
    }
}

#[test]
fn swrl_closure_runs_past_old_round_limits() {
    let mut body =
        String::from("ObjectPropertyAssertion(:p0 :i0 :i1) DataPropertyAssertion(:d0 :i0 \"v\")");
    for i in (0..48).rev() {
        let j = i + 1;
        body.push_str(&format!(
            " SubObjectPropertyOf(:p{i} :p{j}) SubDataPropertyOf(:d{i} :d{j})"
        ));
    }
    let rows = parse(&body);
    let refs = rows.iter().collect::<Vec<_>>();
    let inds = names(2);
    let meter = Meter::new(None);
    let limits = Limits::default();
    let s = scratch(&meter, &limits);
    let facts = Facts::build(&inds, &Saturation::new(), &refs, &s)
        .unwrap()
        .unwrap();
    assert!(facts.has_obj_edge(&role("p48"), 0, 1));
    assert_eq!(
        facts
            .has_data_edge("urn:d48", 0, &Literal::simple("v"), &s)
            .unwrap(),
        Some(true)
    );
    s.work.set(SWRL_WORK_BUDGET - 1);
    assert_eq!(
        facts
            .has_data_edge("urn:d48", 0, &Literal::simple("v"), &s)
            .unwrap(),
        None
    );
}
