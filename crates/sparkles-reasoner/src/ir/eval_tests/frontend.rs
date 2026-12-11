//! The rule frontend (item 839's plan, §22.3): a rule text with relations compiles to a
//! program whose Jena rules are the Jena compiler's.

use super::*;
use crate::engine::frontend;
use crate::parser::parse_rules;

fn terms() -> Terms {
    let s = Store::in_memory(StoreOptions::default());
    Terms::new(s.snapshot())
}

/// A Jena rule inside a program is the IR of what `engine::compile` makes of it, with its
/// variable names, and the program's rules carry their lines and parsed indices.
#[test]
fn jena_rules_compile_as_the_jena_compiler_does() {
    let text = "@prefix ex: <http://ex.org/> .
.decl r(x)
[j: (?a ex:p ?b), notEqual(?a, ?b) -> (?b ex:q ?a)]
r(?x) :- (?x ex:q ?y).
[k: (?a ex:s ?b) -> [(?b ex:t ?a) <- (?a ex:u ?b)]]
";
    let rules = parse_rules(text).unwrap();
    let t = terms();
    let mut w = WorkingWarnings::new(&t.budget());
    let info = frontend::compile(&rules, &t, &mut w, false).unwrap();
    let jena = parse_rules(
        "@prefix ex: <http://ex.org/> .
[j: (?a ex:p ?b), notEqual(?a, ?b) -> (?b ex:q ?a)]",
    )
    .unwrap();
    let compiled = engine::compile_info(&jena, &t, &mut w, false).unwrap();
    let mut want = Rule::from_crule(&compiled.rules()[0]);
    want.vars = compiled.infos()[0].vars.clone();
    let mut got = info.program.rules[0].clone();
    for l in &mut got.body {
        if let Literal::Builtin(b) = l {
            b.origin = Some(0);
        }
    }
    assert_eq!(got, want);
    assert_eq!(info.program.rules[0].vars, vec!["a", "b"]);
    // the nested backward rule is skipped by a materialization, as Jena's compiler does
    assert_eq!(info.program.rules.len(), 3);
    assert_eq!(info.lines, vec![(3, 0), (4, 1), (5, 2)]);
}

/// Two identical builtin calls in different rules keep different occurrences, which
/// analysis witnesses and explanations name.
#[test]
fn builtin_occurrences_are_distinct() {
    let text = "@prefix ex: <http://ex.org/> .
.decl r(x, n)
r(?x, ?n) :- (?x ex:p ?y), makeTemp(?n).
r(?x, ?n) :- (?x ex:p ?y), makeTemp(?n).
[j: (?x ex:q ?y), makeTemp(?n) -> (?x ex:t ?n)]
";
    let rules = parse_rules(text).unwrap();
    let t = terms();
    let mut w = WorkingWarnings::new(&t.budget());
    let info = frontend::compile(&rules, &t, &mut w, false).unwrap();
    let origins: Vec<Option<usize>> = info
        .program
        .rules
        .iter()
        .flat_map(|r| r.body.iter())
        .filter_map(|l| match l {
            Literal::Builtin(b) => Some(b.origin),
            _ => None,
        })
        .collect();
    assert_eq!(origins, vec![Some(0), Some(1), Some(2)]);
}

/// A program that includes `owl-rl` is refused, and a relation head variable that the
/// body does not bind is an existential, which the run refuses.
#[test]
fn included_rules_and_existentials() {
    let text = "@prefix ex: <http://ex.org/> .
@include <owl-rl> .
.decl r(x)
r(?x) :- (?x ex:p ?y).
(?x ex:q ex:none) :- (?x rdf:type ex:T), not r(?x).
";
    let rules = parse_rules(text).unwrap();
    let t = terms();
    let mut w = WorkingWarnings::new(&t.budget());
    // a program does not include the OWL rule set (rule_programs.rs tests every path)
    let e = frontend::compile(&rules, &t, &mut w, false)
        .err()
        .expect("refused");
    assert!(
        format!("{e:#}").contains("cannot include <owl-rl>"),
        "{e:#}"
    );
    let text = "@prefix ex: <http://ex.org/> .
.decl r(x, y)
[e: (?x ex:p ?z) -> r(?x, ?y)]
";
    let rules = parse_rules(text).unwrap();
    let mut w = WorkingWarnings::new(&t.budget());
    let info = frontend::compile(&rules, &t, &mut w, false).unwrap();
    assert_eq!(info.program.rules[0].exists.len(), 1);
    let lowered = info.program.lower(&t.budget()).unwrap();
    assert!(lowered.has_existentials());
    assert_eq!(lowered.chase[0].len(), 1);
    assert_eq!(lowered.chase[0][0].frontier, vec![0]);
    assert_eq!(lowered.chase[0][0].exists, vec![2]);
    assert!(
        info.program
            .lower_without_existentials(&t.budget())
            .is_err()
    );
}

/// Triple-only existential Datalog clauses and explicit `!var` rules dispatch to the IR
/// frontend, normalize `!a` and `?a` to the same existential slot, and reject bound
/// explicit existentials, unsafe negated variables, and existential RDF predicates.
#[test]
fn existential_frontend_dispatch_and_validation() {
    let t = terms();
    let mut w = WorkingWarnings::new(&t.budget());

    // `?a` and `!a` compile to the exact same existential slot and frontier order.
    let r_q = parse_rules(
        "@prefix ex: <http://ex.org/> .\n(?s ex:hasAdvisor ?a), (?a rdf:type ex:Advisor) :- (?s rdf:type ex:Student).",
    )
    .unwrap();
    let r_bang = parse_rules(
        "@prefix ex: <http://ex.org/> .\n(?s ex:hasAdvisor !a), (?a rdf:type ex:Advisor) :- (?s rdf:type ex:Student).",
    )
    .unwrap();
    let i_q = frontend::compile(&r_q, &t, &mut w, false).unwrap();
    let i_bang = frontend::compile(&r_bang, &t, &mut w, false).unwrap();
    assert_eq!(i_q.program.rules[0].exists, i_bang.program.rules[0].exists);
    assert_eq!(
        i_q.program.rules[0].logical_frontier(),
        i_bang.program.rules[0].logical_frontier()
    );
    assert_eq!(i_q.program.rules[0].exists.len(), 1);

    // Reject bound existential name (`!s` bound by body).
    let bound = parse_rules(
        "@prefix ex: <http://ex.org/> .\n.decl advisor(s, a)\nadvisor(?s, !s) :- (?s rdf:type ex:Student).",
    )
    .unwrap();
    let e = frontend::compile(&bound, &t, &mut w, false)
        .err()
        .expect("bound existential must be refused");
    assert!(format!("{e:#}").contains("bound by the body"), "{e:#}");

    // Reject unsafe negated variable.
    let unsafe_neg = parse_rules(
        "@prefix ex: <http://ex.org/> .\n(?s ex:hasAdvisor ?a) :- (?s rdf:type ex:Student), not (?s ex:blocked ?u).",
    )
    .unwrap();
    let e = frontend::compile(&unsafe_neg, &t, &mut w, false)
        .err()
        .expect("unsafe negated var must be refused");
    assert!(format!("{e:#}").contains("negated atom"), "{e:#}");

    // Reject existential RDF predicate.
    let ex_pred = parse_rules(
        "@prefix ex: <http://ex.org/> .\n(?s ?p ?o) :- (?s rdf:type ex:Student), (?o rdf:type ex:Advisor).",
    )
    .unwrap();
    let e = frontend::compile(&ex_pred, &t, &mut w, false)
        .err()
        .expect("existential predicate must be refused");
    assert!(format!("{e:#}").contains("predicate position"), "{e:#}");

    // Reject explicit existential RDF predicate.
    let ex_pred_bang = parse_rules(
        "@prefix ex: <http://ex.org/> .\n(?s !p ?o) :- (?s rdf:type ex:Student), (?o rdf:type ex:Advisor).",
    )
    .unwrap();
    let e = frontend::compile(&ex_pred_bang, &t, &mut w, false)
        .err()
        .expect("explicit existential predicate must be refused");
    assert!(format!("{e:#}").contains("predicate position"), "{e:#}");
}

/// A query session over a rule text: a demand whose cone holds a backward rule is not
/// read from a materialization, while one of forward rules is, which the infos' parsed
/// indices decide, and the compiler's warnings reach the session's report.
#[test]
fn sessions_read_the_rule_text() {
    use crate::query::QueryReasoner;
    use crate::{Extras, Inputs, Profile};
    use sparkles_core::sparql::reasoning::{Demand, DemandTerm, ReasoningSession, SessionRequest};
    let text = "@prefix ex: <http://ex.org/> .
.decl r(x)
r(?x) :- (?x ex:p ?y).
[f: r(?x) -> (?x ex:f ex:yes)]
[b: (?x ex:b ex:yes) <- r(?x)]
[skip: (?x ex:p ?y), noSuchBuiltin(?x) -> (?x ex:g ?y)]
";
    let s = Store::in_memory(StoreOptions::default());
    let qr = QueryReasoner::new(
        Profile::Rules(text.into()),
        &Extras::default(),
        Inputs::default(),
    )
    .unwrap();
    let req = SessionRequest {
        snap: s.snapshot(),
        readable: None,
        stop: std::sync::Arc::new(|| Ok(())),
        max_memory: None,
        memory_parent: None,
        no_cache: true,
    };
    let mut session = qr.test_session(req, true).unwrap();
    let iri = |l: &str| {
        oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(format!(
            "http://ex.org/{l}"
        )))
    };
    let d = |p: &str| Demand {
        s: DemandTerm::Var,
        p: DemandTerm::Const(iri(p)),
        o: DemandTerm::Var,
    };
    let infos = session.prepare(&[d("f"), d("b")], false).unwrap();
    assert!(infos[0].materialized, "{:?}", infos[0].rules);
    assert!(!infos[1].materialized, "{:?}", infos[1].rules);
    let report = session.report();
    assert!(
        report.warnings.iter().any(|w| w.contains("noSuchBuiltin")),
        "{:?}",
        report.warnings
    );
}

/// The frontend charges the IR rules before it builds them: wide relation atoms over a
/// small budget are refused as a memory error, not built past the budget.
#[test]
fn wide_programs_are_charged_first() {
    let cols: Vec<String> = (0..60).map(|i| format!("c{i}")).collect();
    let vars: Vec<String> = (0..60).map(|i| format!("?v{}", i % 2)).collect();
    let mut text = format!(
        "@prefix ex: <http://ex.org/> .\n.decl wide({})\n",
        cols.join(", ")
    );
    for i in 0..200 {
        text.push_str(&format!(
            "[w{i}: (?v0 ex:p ?v1) -> wide({})]\n",
            vars.join(", ")
        ));
    }
    let rules = parse_rules(&text).unwrap();
    let budget = crate::budget::Budget::new(Some(256 << 10));
    let t = terms();
    t.set_budget(&budget).unwrap();
    let mut w = WorkingWarnings::new(&budget);
    let e = frontend::compile(&rules, &t, &mut w, false)
        .err()
        .expect("refused");
    assert!(
        crate::budget::BudgetFailure::from_anyhow(&e).is_some(),
        "{e:#}"
    );
    assert!(budget.peak() <= 256 << 10, "{}", budget.peak());
}

/// A Jena rule's `noValue` in a program with a negated atom reads complete lower strata,
/// and the warning names the rule, and the included rule set when the rule came from one.
#[test]
fn stratified_novalue_warnings_name_the_rule_and_its_set() {
    let text = "@prefix ex: <http://ex.org/> .
.decl r(x)
[nv: (?x ex:p ?y), noValue(?x, ex:q, ex:yes) -> (?x ex:s ex:yes)]
[own: (?x ex:p ?y), noValue(?x, ex:t, ex:yes) -> (?x ex:u ex:yes)]
r(?x) :- (?x ex:p ?y), not (?x ex:blocked ex:yes).
";
    let mut rules = parse_rules(text).unwrap();
    rules[0].include = Some("rdfs".into());
    let t = terms();
    let mut w = WorkingWarnings::new(&t.budget());
    let info = frontend::compile(&rules, &t, &mut w, false).unwrap();
    let mut g = Graph::default();
    let mut w = WorkingWarnings::new(&t.budget());
    engine::run_program(&mut g, &info.program, &t, &limits(), &mut w).unwrap();
    let got = w.as_slice().to_vec();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(
        got[0].starts_with(
            "the noValue of rule 'nv' of the included rule set <rdfs> reads complete lower strata"
        ),
        "{got:?}"
    );
    assert!(
        got[1].starts_with("the noValue of rule 'own' reads complete lower strata"),
        "{got:?}"
    );
}
