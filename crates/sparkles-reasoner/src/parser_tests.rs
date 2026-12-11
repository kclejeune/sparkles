use super::*;

fn iri(s: &str) -> Node {
    Node::Const(Term::NamedNode(NamedNode::new_unchecked(s)))
}

#[test]
fn named_rule_with_builtin() {
    let rules = parse_rules(
        "@prefix ex: <http://ex.org/> .\n\
             # a comment\n\
             [r1: (?a ex:p ?b), (?b ex:q ?c) notEqual(?a, ?c) -> (?a ex:r ?c)]",
    )
    .unwrap();
    assert_eq!(rules.len(), 1);
    let r = &rules[0];
    assert_eq!(r.name.as_deref(), Some("r1"));
    assert_eq!(r.line, 3);
    assert_eq!(r.direction, Direction::Forward);
    assert_eq!(r.body.len(), 3);
    assert_eq!(r.head.len(), 1);
    match &r.body[0] {
        Clause::Triple(t) => {
            assert_eq!(t.subject, Node::Var("a".into()));
            assert_eq!(t.predicate, iri("http://ex.org/p"));
        }
        other => panic!("{other:?}"),
    }
    match &r.body[2] {
        Clause::Builtin(b) => {
            assert_eq!(b.name, "notEqual");
            assert_eq!(b.args, vec![Node::Var("a".into()), Node::Var("c".into())]);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn unnamed_bare_axioms_and_terms() {
    let text = r#"
            // line comment
            [ (?x rdf:type owl:Class) -> (?x rdfs:subClassOf owl:Thing) ]
            (?a <http://ex.org/p> ?b) -> (?b <http://ex.org/p> ?a) .
            -> (<http://ex.org/a> rdfs:label 'hi'@en) .
            -> (<http://ex.org/a> <http://ex.org/n> '1'^^xsd:int) .
            -> (<http://ex.org/a> <http://ex.org/n> 42), (<http://ex.org/a> <http://ex.org/n> -1.5) .
            [w: (?a _ ?b) (?b * "x\"y") -> (?a <http://ex.org/r> ?b)]
        "#;
    let rules = parse_rules(text).unwrap();
    assert_eq!(rules.len(), 6);
    assert!(rules[0].name.is_none());
    assert!(rules[2].body.is_empty());
    let Clause::Triple(t) = &rules[2].head[0] else {
        panic!()
    };
    assert_eq!(
        t.object,
        Node::Const(Term::Literal(
            Literal::new_language_tagged_literal_unchecked("hi", "en")
        ))
    );
    let Clause::Triple(t) = &rules[3].head[0] else {
        panic!()
    };
    assert_eq!(
        t.object,
        Node::Const(Term::Literal(Literal::new_typed_literal("1", xsd::INT)))
    );
    let Clause::Triple(t) = &rules[4].head[0] else {
        panic!()
    };
    assert_eq!(
        t.object,
        Node::Const(Term::Literal(Literal::new_typed_literal(
            "42",
            xsd::INTEGER
        )))
    );
    let Clause::Triple(t) = &rules[4].head[1] else {
        panic!()
    };
    assert_eq!(
        t.object,
        Node::Const(Term::Literal(Literal::new_typed_literal(
            "-1.5",
            xsd::DOUBLE
        )))
    );
    let Clause::Triple(t) = &rules[5].body[0] else {
        panic!()
    };
    assert_eq!(t.predicate, Node::Any);
    let Clause::Triple(t) = &rules[5].body[1] else {
        panic!()
    };
    assert_eq!(
        t.object,
        Node::Const(Term::Literal(Literal::new_simple_literal("x\"y")))
    );
}

#[test]
fn backward_and_nested() {
    let rules = parse_rules(
        "[b: (?a rdfs:subClassOf ?c) <- (?a rdfs:subClassOf ?b), (?b rdfs:subClassOf ?c)]\n\
             [n: (?p rdf:type owl:SymmetricProperty) -> [sym: (?x ?p ?y) <- (?y ?p ?x)]]",
    )
    .unwrap();
    assert_eq!(rules[0].direction, Direction::Backward);
    assert_eq!(rules[0].head.len(), 1);
    assert_eq!(rules[0].body.len(), 2);
    let Clause::Rule(n) = &rules[1].head[0] else {
        panic!()
    };
    assert_eq!(n.name.as_deref(), Some("sym"));
    assert_eq!(n.direction, Direction::Backward);
    // display roundtrip
    let again = parse_rules(&rules[1].to_string()).unwrap();
    assert_eq!(again[0].to_string(), rules[1].to_string());
    assert_eq!(again[0].body, rules[1].body);
}

#[test]
fn functor_terms() {
    let rules =
        parse_rules("[(?C owl:onProperty ?P) -> (?C owl:equivalentClass some(?P, ?D))]").unwrap();
    let Clause::Triple(t) = &rules[0].head[0] else {
        panic!()
    };
    assert!(matches!(&t.object, Node::Functor(n, a) if n == "some" && a.len() == 2));
}

#[test]
fn include_builtin_sets() {
    let rules = parse_rules(
        "@include <rdfs>.\n[x: (?a <http://ex.org/p> ?b) -> (?b <http://ex.org/p> ?a)]",
    )
    .unwrap();
    assert!(rules.len() > 10);
    assert_eq!(rules.last().unwrap().name.as_deref(), Some("x"));
}

#[test]
fn errors_have_positions() {
    let e = parse_rules("[r: (?a ex:p ?b) -> (?a ?b)]").unwrap_err();
    assert_eq!(e.line, 1);
    assert!(e.message.contains("unknown prefix 'ex:'"), "{e}");

    let e = parse_rules("\n\n[r: (?a <http://x/p> ?b) -> (?a ?b)]").unwrap_err();
    assert_eq!((e.line, e.column), (3, 29));
    assert!(e.message.contains("2 nodes"), "{e}");

    let e = parse_rules("[r: (?a <http://x/p> ?b) (?b <http://x/p> ?c)]").unwrap_err();
    assert!(e.message.contains("no '->'"), "{e}");

    let e = parse_rules("[r: (?a <http://x/p ?b) -> (?a <http://x/p> ?b)]").unwrap_err();
    assert!(e.message.contains("IRI"), "{e}");

    let e = parse_rules("[r: (?a <http://x/p> 'abc) -> ]").unwrap_err();
    assert!(e.message.contains("unterminated string"), "{e}");

    let e = parse_rules("[r: (?a <http://x/p> ?b) -> (?b <http://x/p> ?a)").unwrap_err();
    assert!(e.message.contains("missing ']'"), "{e}");

    let e = parse_rules("@include <http://example.org/my.rules> .").unwrap_err();
    assert!(e.message.contains("@include"), "{e}");

    let e = parse_rules("[r: (?a <http://x/p> ?b) foo -> (?a <http://x/p> ?b)]").unwrap_err();
    assert!(e.message.contains("builtin name 'foo'"), "{e}");

    let e =
        parse_rules("[r: (?a <http://x/p> ?b) -> (?a <http://x/p> ?b) -> (?b <http://x/p> ?a)]")
            .unwrap_err();
    assert!(e.message.contains("only one"), "{e}");

    let e = parse_rules("@frobnicate <x> .").unwrap_err();
    assert!(e.message.contains("unknown directive"), "{e}");
}

const P: &str = "@prefix ex: <http://ex.org/> .\n";

fn program(text: &str) -> Vec<Rule> {
    parse_rules(&format!("{P}{text}")).unwrap_or_else(|e| panic!("{e}"))
}

fn refused(text: &str) -> String {
    parse_rules(&format!("{P}{text}")).unwrap_err().message
}

/// `.decl`, relation atoms before and after their declaration, `not` of both kinds,
/// `:-` clauses and relations of arity 0 and 5 (spec C24 §6.2).
#[test]
fn rule_programs() {
    let rs = program(
        "r(?x, ?y) :- (?x ex:p ?y).
             .decl r(a, b)
             .decl flag()
             .decl five(a, b, c, d, e)
             flag() :- (ex:a ex:p ex:b).
             [w: (?x ex:p ?y), not r(?y, ?x), not (?y ex:q ?x), flag() -> five(?x, ?y, ?x, ?y, ?x)]
             (?x ex:s ?y) :- five(?x, ?y, ?_, _, ?x), not r(?x, ?_).",
    );
    assert!(uses_program(&rs));
    assert_eq!(rs.len(), 4);
    assert!(matches!(&rs[0].head[0], Clause::Relation(a) if a.name == "r" && a.args.len() == 2));
    assert_eq!(rs[0].direction, Direction::Forward);
    assert!(matches!(&rs[1].head[0], Clause::Relation(a) if a.args.is_empty()));
    let w = &rs[2];
    assert!(matches!(&w.body[1], Clause::Not(c) if matches!(&**c, Clause::Relation(_))));
    assert!(matches!(&w.body[2], Clause::Not(c) if matches!(&**c, Clause::Triple(_))));
    // `?_` is anonymous in relation atoms and negated atoms
    let Clause::Relation(five) = &rs[3].body[0] else {
        panic!()
    };
    assert_eq!(five.args[2], Node::Any);
    assert_eq!(five.args[3], Node::Any);
    let Clause::Not(n) = &rs[3].body[1] else {
        panic!()
    };
    let Clause::Relation(r) = &**n else { panic!() };
    assert_eq!(r.args[1], Node::Any);
    // Jena rules alone are no program, and keep `?_` a variable
    let jena = program("[j: (?x ex:p ?_) -> (?x ex:q ?_)]");
    assert!(!uses_program(&jena));
    let Clause::Triple(t) = &jena[0].body[0] else {
        panic!()
    };
    assert_eq!(t.object, Node::Var("_".into()));
    // the program reads back from its text
    let again = parse_rules(&rules_text(&rs)).unwrap();
    let show = |rs: &[Rule]| rs.iter().map(|r| r.to_string()).collect::<Vec<_>>();
    assert_eq!(show(&rs), show(&again));
}

#[test]
fn rule_program_refusals() {
    for (text, want) in [
        (".decl r(a) .decl r(a, b)", "declared with 2 columns"),
        (".decl noValue(a)", "name of a builtin"),
        (".decl not(a)", "name of a builtin or a keyword"),
        (".decl listMapAsSubject(a)", "name of a builtin"),
        (".decl ex:r(a)", "not an identifier"),
        (
            ".decl r(a) r(?x) :- (?x ex:p ?y), r(?x, ?y).",
            "has 1 columns, and an atom gives it 2",
        ),
        (
            "[n: (?x ex:p ?y), not s(?x) -> (?x ex:q ?y)]",
            "'s' is not declared",
        ),
        ("s(?x) :- (?x ex:p ?y).", "'s' is not declared"),
        (
            ".decl r(a, b) r(?x, ?_) :- (?x ex:p ?y).",
            "anonymous argument",
        ),
        (
            ".decl r(a, b) [h: (?x ex:p ?y) -> r(?x, _)]",
            "anonymous argument",
        ),
        ("(?x ex:q _) :- (?x ex:p ?y).", "anonymous argument"),
        ("(?x ex:q ?_) :- (?x ex:p ?y).", "anonymous argument"),
        ("(?x ex:q !_) :- (?x ex:p ?y).", "anonymous existential"),
        (
            "(?x ex:q ?z) :- (!x ex:p ?y).",
            "cannot appear in a rule body",
        ),
        (
            "[e: (?x ex:p !y) -> (?x ex:q !y)]",
            "cannot appear in a rule body",
        ),
        ("[n: (?x ex:p ?y) -> not (?x ex:q ?y)]", "head"),
        ("?- (?x ex:p ?y).", "item 72"),
        ("[n: (?x ex:p ?y) :- (?x ex:q ?y)]", "':-'"),
        (".decl r(a) r(?x) :- (?x ex:p ?y)", "missing '.'"),
        (
            "@hybrid jena .\n.decl r(a) [h: (?x ex:p ?y) -> [(?x ex:q ?y) <- r(?x)]]",
            "relation atom or 'not'",
        ),
    ] {
        let got = refused(text);
        assert!(got.contains(want), "{text}: {got}");
    }
    // a bracket rule with an unbound head variable stays Jena's, which the compiler
    // skips with a warning
    let rs = program("[j: (?x ex:p ?y) -> (?x ex:q ?z)]");
    assert!(!uses_program(&rs));
}

#[test]
fn existential_datalog_and_explicit_markers_round_trip() {
    // Triple-only Datalog existential rule, conjunctive TGD head, and explicit `!a`
    // spelling all mark `uses_program` and survive printing and reparsing.
    let rs = program(
        "(?s ex:hasAdvisor ?a) :- (?s rdf:type ex:Student).
         (?s ex:hasAdvisor !a), (?a rdf:type ex:Advisor) :- (?s rdf:type ex:PhD).
         [ex_br: (?s rdf:type ex:Undergrad) -> (?s ex:hasAdvisor !a)]
         .decl adv(s, a)
         adv(?s, ?a), (?a rdf:type ex:Advisor) :- (?s rdf:type ex:Student).",
    );
    assert_eq!(rs.len(), 4);
    assert!(uses_program(&rs));
    for r in &rs {
        assert!(uses_program(std::slice::from_ref(r)), "{r}");
    }
    assert!(rs[0].datalog && rs[0].existentials.is_empty());
    assert!(rs[1].datalog && rs[1].existentials == vec!["a"]);
    assert!(!rs[2].datalog && rs[2].existentials == vec!["a"]);
    assert!(rs[3].datalog && rs[3].head.len() == 2);

    let printed = rules_text(&rs);
    let again = parse_rules(&printed).unwrap();
    assert_eq!(rs.len(), again.len());
    assert!(uses_program(&again));
    for (a, b) in rs.iter().zip(&again) {
        assert_eq!(a.to_string(), b.to_string());
        assert_eq!(a.datalog, b.datalog);
        assert_eq!(a.existentials, b.existentials);
        assert_eq!(a.body, b.body);
        assert_eq!(a.head, b.head);
        assert!(uses_program(std::slice::from_ref(b)));
    }
}

/// An included rule set's rules carry its name. The RDFS rule sets do not use the new
/// syntax, and the OWL rule set uses it only for its own relations (item 517), so a text
/// that includes it and adds Jena rules may, and one with relations of its own may not.
#[test]
fn includes_are_named() {
    let rs = program("@include <rdfs> .\n.decl r(a)\nr(?x) :- (?x rdf:type ex:C).");
    assert!(
        rs[..rs.len() - 1]
            .iter()
            .all(|r| r.include.as_deref() == Some("rdfs"))
    );
    assert_eq!(rs.last().unwrap().include, None);
    for text in [crate::RDFS_RULES, crate::RDFS_SIMPLE_RULES] {
        assert!(!uses_program(&parse_rules(text).unwrap()));
    }
    let owl = parse_rules(crate::OWL_RL_RULES).unwrap();
    assert!(uses_program(&owl) && owl_program(&owl));
    let jena = program("@include <owl-rl> .\n[j: (?x ex:p ?y) -> (?y ex:q ?x)]");
    assert!(uses_program(&jena) && owl_program(&jena));
    check_program_includes(&jena).unwrap();
    let own = program("@include <owl> .\n.decl r(a)\nr(?x) :- (?x rdf:type ex:C).");
    assert!(!owl_program(&own));
    let e = check_program_includes(&own).unwrap_err().to_string();
    assert!(e.contains("cannot include <owl>"), "{e}");
    // a rule of the user's that only looks like one of the set's is the user's own
    let copy = program(".decl chainCell(c)\n[prp-spo2-cell: (?p ex:chain ?l) -> chainCell(?l)]");
    assert!(!owl_program(&copy));

    // P1-8 regression: range-restricted triple-only `:-` Datalog clauses without
    // existentials preserve OWL-RL include dispatch (`owl_program` and
    // `check_program_includes`).
    let owl_datalog = program("@include <owl> .\n(?s ex:q ?o) :- (?s ex:p ?o).");
    assert!(uses_program(&owl_datalog));
    assert!(owl_program(&owl_datalog));
    check_program_includes(&owl_datalog).unwrap();

    // A triple-only `:-` clause WITH an unbound existential head variable is still
    // treated as a rule program and refused with `@include <owl>`.
    let owl_existential = program("@include <owl> .\n(?s ex:q ?e) :- (?s ex:p ?o).");
    assert!(uses_program(&owl_existential));
    assert!(!owl_program(&owl_existential));
    let e = check_program_includes(&owl_existential)
        .unwrap_err()
        .to_string();
    assert!(e.contains("cannot include <owl>"), "{e}");

    // A standalone range-restricted triple-only `:-` clause does not set `uses_program`.
    let plain_datalog = program("(?s ex:q ?o) :- (?s ex:p ?o).");
    assert!(!uses_program(&plain_datalog));
}

#[test]
fn mixed_question_and_bang_existentials_round_trip_identically() {
    // P2-9 regression: mixed `?a`, `!b`, `!a` spellings in one head must record
    // `Rule::existentials` in canonical head-appearance order so `rules_text` ->
    // `parse_rules` produces identical `Rule` metadata.
    let rs = program(
        "(?x ex:r1 ?a), (?x ex:r2 !b), (?a ex:r3 !a) :- (?x rdf:type ex:C).
         [br: (?x rdf:type ex:C) -> (?x ex:r1 ?a) (?x ex:r2 !b) (?a ex:r3 !a)]",
    );
    assert_eq!(rs.len(), 2);
    assert_eq!(rs[0].existentials, vec!["a", "b"]);
    assert_eq!(rs[1].existentials, vec!["a", "b"]);

    let printed = rules_text(&rs);
    let again = parse_rules(&printed).unwrap();
    assert_eq!(rs.len(), again.len());
    for (a, b) in rs.iter().zip(&again) {
        assert_eq!(a.to_string(), b.to_string());
        assert_eq!(a.datalog, b.datalog);
        assert_eq!(a.existentials, b.existentials);
        assert_eq!(a.body, b.body);
        assert_eq!(a.head, b.head);
    }
}
