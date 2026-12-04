use super::*;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};

const PREFIX: &str = "@prefix ex: <http://ex.org/> . @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . @prefix owl: <http://www.w3.org/2002/07/owl#> . ";
fn session(ttl: &str, profile: Profile) -> Session {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            format!("{PREFIX}{ttl}").into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let reasoner = QueryReasoner::new(profile, &Extras::default(), Inputs::default()).unwrap();
    let mut session = Session::new(
        reasoner.shared.clone(),
        SessionRequest {
            snap: store.snapshot(),
            readable: None,
            stop: Arc::new(|| Ok(())),
            max_memory: None,
            memory_parent: None,
            no_cache: true,
        },
    )
    .unwrap();
    session.make_graph().unwrap();
    session
}
fn dense() -> Session {
    session(
        "ex:ann ex:owns ex:rex . rdf:type rdfs:domain owl:SymmetricProperty . ex:Pet rdf:type ex:rex .",
        Profile::OwlRl,
    )
}

#[test]
fn compact_strategy_selects_measured_dense_fixture() {
    let session = dense();
    let rdf_type = session
        .terms
        .id_for(&Term::NamedNode(oxrdf::vocab::rdf::TYPE.into_owned()))
        .unwrap();
    let roots = demand::schema_roots(
        &Vocab::of(session.compiled.rules(), &session.terms),
        rdf_type,
    );
    let keys: Vec<_> = roots.iter().map(|(key, _)| *key).collect();
    let program = session
        .transform(session.compiled.rules(), &keys, Pass::Schema)
        .unwrap();
    let expanded = program.stages.iter().map(|stage| stage.rules.len()).sum();
    eprintln!(
        "COMPACT_SELECTION schema_rules={expanded} original_rules={}",
        session.compiled.rules().len()
    );
    assert!(session.prefer_compact(expanded).unwrap());
    assert!(!session.prefer_compact(4095).unwrap());
}

#[test]
fn compact_strategy_preserves_memory_fact_iteration_and_control_limits() {
    let mut session = dense();
    assert!(session.prefer_compact(8192).unwrap());
    session.budget = Budget::new(Some(1024));
    assert!(!session.prefer_compact(8192).unwrap());
    session.budget = Budget::unlimited();
    Arc::get_mut(&mut session.shared).unwrap().max_derived = 1;
    assert!(!session.prefer_compact(8192).unwrap());
    Arc::get_mut(&mut session.shared).unwrap().max_derived = DEFAULT_MAX_DERIVED;
    Arc::get_mut(&mut session.shared).unwrap().max_iterations = 1;
    assert!(!session.prefer_compact(8192).unwrap());
    Arc::get_mut(&mut session.shared).unwrap().max_iterations = usize::MAX;
    session.stop = Arc::new(|| Err(Error::Cancelled));
    assert!(matches!(
        session.prefer_compact(8192),
        Err(Error::Cancelled)
    ));
}

#[test]
fn compact_strategy_keeps_large_views_and_prior_magic_streaming() {
    let ttl: String = (0..65).map(|n| format!("ex:s ex:p ex:o{n} .")).collect();
    assert!(!session(&ttl, Profile::OwlRl).prefer_compact(8192).unwrap());
    let ttl: String = (0..22)
        .map(|n| format!("ex:s{n} ex:p{n} ex:o{n} ."))
        .collect();
    assert!(!session(&ttl, Profile::OwlRl).prefer_compact(8192).unwrap());
    assert!(
        !session("ex:s ex:p ex:o . ex:p rdfs:domain ex:C .", Profile::OwlRl)
            .prefer_compact(8192)
            .unwrap()
    );
    let mut session = dense();
    session.hidden.insert(999);
    assert!(!session.prefer_compact(8192).unwrap());
}

#[test]
fn compact_strategy_excludes_negation_generators_actions_and_list_writers() {
    for rule in [
        "[r: (?s ex:p ?o), noValue(?s, ex:q) -> (?s ex:r ?o)]",
        "[r: (?s ex:p ?o), makeTemp(?x) -> (?s ex:r ?x)]",
        "[r: (?s ex:p ?o), makeSkolem(?x, ?s) -> (?s ex:r ?x)]",
        "[r: (?s ex:p ?o), now(?x) -> (?s ex:r ?x)]",
        "[r: (?s ex:p ?o), sum(?o, 1, ?x) -> (?s ex:r ?x)]",
        "[r: (?s ex:p ?o), listNotContains(?o, ?s) -> (?s ex:r ?o)]",
        "[r: (?s ex:p ?o) -> (?s rdf:first ?o)]",
    ] {
        let s = session(
            "ex:s ex:p ex:o .",
            Profile::Rules(format!("@prefix ex: <http://ex.org/> . {rule}")),
        );
        assert!(!finite_positive(s.compiled.rules(), &s.terms), "{rule}");
    }
    let s = session("", Profile::OwlRl);
    let mut rule = s.compiled.rules()[0].clone_shallow();
    rule.head = vec![CHead::Action(
        crate::builtins::HeadAction::ListMapAsSubject,
        Vec::new(),
    )];
    assert!(!finite_positive(&[rule], &s.terms));
    let mut wildcard = s.compiled.rules()[0].clone_shallow();
    wildcard.head = vec![CHead::Triple(Slot::Any, Slot::Const(1), Slot::Const(2))];
    assert!(!finite_positive(&[wildcard], &s.terms));
}

#[test]
fn compact_session_reuses_one_closure_and_invalidates_overlay_proof_order() {
    let mut session = session(
        "ex:s ex:p ex:o . rdf:type rdfs:subPropertyOf rdf:type .",
        Profile::OwlRl,
    );
    let term = |iri: &str| Term::NamedNode(oxrdf::NamedNode::new_unchecked(iri));
    let target = [
        term("http://www.w3.org/1999/02/22-rdf-syntax-ns#nil"),
        term("http://www.w3.org/1999/02/22-rdf-syntax-ns#type"),
        term("http://www.w3.org/1999/02/22-rdf-syntax-ns#List"),
    ];
    let demand = crate::explain::demand_of(&target);
    let budget = session.budget.clone();
    session.derive_all(std::slice::from_ref(&demand)).unwrap();
    assert!(session.compact && session.compact_done);
    assert!(!session.compact_round_overflow);
    assert!(session.compact_round_count > 1);
    assert!(
        session.compact_rounds[..session.compact_round_count]
            .windows(2)
            .all(|ends| ends[0] < ends[1])
    );
    let inferred = session
        .graph()
        .unwrap()
        .inferred_since(session.graph().unwrap().offset());
    let rounds = session.compact_rounds;
    session.derive_all(&[demand]).unwrap();
    assert!(session.compact_done);
    assert_eq!(session.compact_rounds, rounds);
    assert_eq!(
        session
            .graph()
            .unwrap()
            .inferred_since(session.graph().unwrap().offset()),
        inferred
    );
    assert!(Arc::ptr_eq(&budget, &session.budget));
    let extra = [
        term("http://ex.org/new"),
        term("http://ex.org/p"),
        term("http://ex.org/o"),
    ]
    .map(|term| session.terms.id_for(&term).unwrap());
    session.add_facts(vec![extra]).unwrap();
    assert!(!session.compact_done && !session.compact);
    assert!(session.parts().unwrap().compact_rounds.is_empty());
    assert!(Arc::ptr_eq(&budget, &session.budget));
}

#[test]
fn compact_strategy_bounds_original_rule_count_and_width() {
    let mut session = dense();
    // Keep this structural strategy control on valid compiler-owned fixtures.
    let mut warnings = WorkingWarnings::new(&session.budget);
    let many = crate::parse_rules(&"[(?s ?p ?o) -> (?o ?p ?s)]\n".repeat(257)).unwrap();
    session.compiled = Compiled::Profile(
        engine::compile_info(&many, &session.terms, &mut warnings, true).unwrap(),
    );
    assert!(!session.prefer_compact(50_000).unwrap());
    let wide =
        crate::parse_rules(&format!("[{} -> (?s ?p ?o)]", "(?s ?p ?o) ".repeat(65))).unwrap();
    session.compiled = Compiled::Profile(
        engine::compile_info(&wide, &session.terms, &mut warnings, true).unwrap(),
    );
    assert!(!session.prefer_compact(8192).unwrap());
}

#[test]
fn compact_strategy_preserves_structural_list_origins_in_every_position() {
    for triple in [
        "rdf:first ex:p ex:o .",
        "ex:s rdf:first ex:o .",
        "ex:s ex:p rdf:first .",
        "rdf:rest ex:p ex:o .",
        "ex:s ex:p rdf:rest .",
    ] {
        let data = format!("rdf:type rdfs:subPropertyOf rdf:type . {triple}");
        assert!(
            !session(&data, Profile::OwlRl).prefer_compact(8192).unwrap(),
            "{triple}"
        );
    }
    for head in [
        "rdf:first ex:p ?o",
        "?s ex:p rdf:first",
        "rdf:rest ex:p ?o",
        "?s ex:p rdf:rest",
    ] {
        let rule = format!("@prefix ex: <http://ex.org/> . [r: (?s ex:p ?o) -> ({head})]");
        let s = session("ex:s ex:p ex:o .", Profile::Rules(rule));
        assert!(!finite_positive(s.compiled.rules(), &s.terms), "{head}");
    }
}

#[test]
fn compact_strategy_observes_overlay_feedback_and_list_refusal() {
    let mut session = session("ex:ann ex:owns ex:rex .", Profile::OwlRl);
    assert!(!session.prefer_compact(8192).unwrap());
    let term = |iri: &str| Term::NamedNode(oxrdf::NamedNode::new_unchecked(iri));
    let feedback = [
        term("http://www.w3.org/1999/02/22-rdf-syntax-ns#type"),
        term("http://www.w3.org/2000/01/rdf-schema#domain"),
        term("http://www.w3.org/2002/07/owl#SymmetricProperty"),
    ]
    .map(|term| session.terms.id_for(&term).unwrap());
    session.add_facts(vec![feedback]).unwrap();
    assert!(session.prefer_compact(8192).unwrap());
    let structural = [
        term("http://ex.org/s"),
        term("http://ex.org/p"),
        term("http://www.w3.org/1999/02/22-rdf-syntax-ns#first"),
    ]
    .map(|term| session.terms.id_for(&term).unwrap());
    session.add_facts(vec![structural]).unwrap();
    assert!(!session.prefer_compact(8192).unwrap());
}

#[test]
fn compact_retry_after_failed_evaluation_does_not_claim_initial_round_order() {
    let mut session = session(
        "ex:s ex:p ex:o . rdf:type rdfs:subPropertyOf rdf:type .",
        Profile::OwlRl,
    );
    let term = |iri: &str| Term::NamedNode(oxrdf::NamedNode::new_unchecked(iri));
    let target = [
        term("http://www.w3.org/1999/02/22-rdf-syntax-ns#nil"),
        term("http://www.w3.org/1999/02/22-rdf-syntax-ns#type"),
        term("http://www.w3.org/1999/02/22-rdf-syntax-ns#List"),
    ];
    session
        .prepare(&[crate::explain::demand_of(&target)], false)
        .unwrap();
    session.ensure_program().unwrap();
    assert!(session.compact);
    Arc::get_mut(&mut session.shared).unwrap().max_iterations = 1;
    assert!(session.derive(vec![(0, Vec::new())]).is_err());
    assert!(!session.compact_done);
    assert!(
        session
            .graph()
            .unwrap()
            .inferred_since(session.graph().unwrap().offset())
            > 0
    );
    Arc::get_mut(&mut session.shared).unwrap().max_iterations = usize::MAX;
    session.derive(vec![(0, Vec::new())]).unwrap();
    assert!(session.compact_done);
    assert!(session.parts().unwrap().compact_rounds.is_empty());
}

#[test]
fn compact_control_profiles_select_the_real_compact_plan() {
    let simple = "ex:s ex:p ex:o . rdf:type rdfs:subPropertyOf rdf:type .";
    let edges = "ex:s ex:edge ex:a . ex:a ex:edge ex:o . ex:s ex:edge ex:b . ex:b ex:edge ex:o . rdf:type rdfs:subPropertyOf rdf:type .";
    for (name, data, rules) in [
        (
            "later",
            simple,
            "[r-long1: (?s ex:p ?o) -> (?s ex:x ?o)] [r-long2: (?s ex:x ?o) -> (?s ex:q ?o)] [r-short: (?s ex:p ?o) -> (?s ex:q ?o)]",
        ),
        (
            "excluded-root",
            simple,
            "[r-short: (?s ex:p ?o) -> (?s ex:q ?o)] [early: (?s ex:q ?o) -> (?s ex:x ?o)] [late1: (?s ex:p ?o) -> (?s ex:u ?o)] [late2: (?s ex:u ?o) -> (?s ex:v ?o)] [late3: (?s ex:v ?o) -> (?s ex:x ?o)] [alt: (?s ex:x ?o) -> (?s ex:q ?o)]",
        ),
        (
            "cycle",
            simple,
            "[r-short: (?s ex:p ?o) -> (?s ex:q ?o)] [cycle1: (?s ex:q ?o) -> (?s ex:x ?o)] [cycle2: (?s ex:x ?o) -> (?s ex:q ?o)]",
        ),
        (
            "first-round",
            simple,
            "[first: (?s ex:p ?o) -> (?s ex:q ?o)] [second: (?s ex:p ?o) -> (?s ex:q ?o)]",
        ),
        (
            "same-rule",
            edges,
            "[choose: (?s ex:edge ?m), (?m ex:edge ?o) -> (?s ex:q ?o)]",
        ),
    ] {
        let profile = Profile::Rules(format!(
            "{}\n@prefix ex: <http://ex.org/> .\n{rules}",
            include_str!("../rules/owl-rl.rules")
        ));
        let mut session = session(data, profile);
        let target = ["s", "q", "o"].map(|name| {
            Term::NamedNode(oxrdf::NamedNode::new_unchecked(format!(
                "http://ex.org/{name}"
            )))
        });
        session
            .prepare(&[crate::explain::demand_of(&target)], false)
            .unwrap();
        session.ensure_program().unwrap();
        assert!(
            session.compact,
            "control profile {name} bypassed the compact plan"
        );
    }
}
