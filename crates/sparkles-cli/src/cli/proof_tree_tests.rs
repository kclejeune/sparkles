use super::*;
use oxrdf::{Literal, NamedNode, Term};
use serde_json::json;
use sparkles::explain::{Derivation, DerivationKind, RelationAtom, RuleRef, finish};
use sparkles::reasoning::explain::derivation_json;

const SUB: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";

fn iri(s: &str) -> Term {
    let full = if s.contains(':') {
        s.to_owned()
    } else {
        format!("http://ex.org/{s}")
    };
    NamedNode::new_unchecked(full).into()
}
fn fact(s: &str, p: &str, o: &str) -> [Term; 3] {
    [iri(s), iri(p), iri(o)]
}
fn leaf(s: &str, p: &str, o: &str) -> Derivation {
    Derivation::asserted(fact(s, p, o), Some("default".into()))
}
fn rule(name: &str, profile: &str) -> RuleRef {
    RuleRef {
        name: name.into(),
        profile: profile.into(),
        owl2rl: None,
    }
}
fn sco(s: &str, from: &str, to: &str, premise: Derivation) -> Derivation {
    Derivation::derived(
        fact(s, RDF_TYPE, to),
        rule("cax-sco", "owl-rl"),
        vec![leaf(from, SUB, to), premise],
    )
}
fn render(mut trees: Vec<Derivation>, max_depth: u32, extra: J) -> String {
    finish(&mut trees, max_depth);
    let mut answer = json!({"mode":"why","entailed":true,"commit":4,"more":false,
            "trees": trees.iter().map(derivation_json).collect::<Vec<_>>()});
    for (k, v) in extra.as_object().into_iter().flatten() {
        answer[k] = v.clone();
    }
    let asked = triple_json(&trees[0].triple);
    ProofTree::new([("ex".into(), "http://ex.org/".into())]).explanation(&asked, &answer)
}

#[test]
fn a_chain_nests_each_rule_under_its_fact() {
    let cat = sco("tom", "Cat", "Mammal", leaf("tom", RDF_TYPE, "Cat"));
    let tree = sco("tom", "Mammal", "Animal", cat);
    assert_eq!(
        render(vec![tree], 32, json!({})),
        "\
ex:tom a ex:Animal
└─ via cax-sco (subclass membership) [owl-rl]
   ├─ asserted: ex:Mammal rdfs:subClassOf ex:Animal [graph: default]
   └─ ex:tom a ex:Mammal
      └─ via cax-sco (subclass membership) [owl-rl]
         ├─ asserted: ex:Cat rdfs:subClassOf ex:Mammal [graph: default]
         └─ asserted: ex:tom a ex:Cat [graph: default]

depth 2, from commit 4
"
    );
}

#[test]
fn a_shared_premise_is_proved_once() {
    let base = || sco("tom", "Cat", "Pet", leaf("tom", RDF_TYPE, "Cat"));
    let tree = Derivation::derived(
        fact("tom", RDF_TYPE, "Friend"),
        rule("mine", "custom"),
        vec![
            sco("tom", "Pet", "Tame", base()),
            sco("tom", "Pet", "Loved", base()),
        ],
    );
    let text = render(vec![tree], 32, json!({}));
    assert_eq!(
        text,
        "\
ex:tom a ex:Friend
└─ via mine [custom]
   ├─ ex:tom a ex:Tame
   │  └─ via cax-sco (subclass membership) [owl-rl]
   │     ├─ asserted: ex:Pet rdfs:subClassOf ex:Tame [graph: default]
   │     └─ ex:tom a ex:Pet
   │        └─ via cax-sco (subclass membership) [owl-rl]
   │           ├─ asserted: ex:Cat rdfs:subClassOf ex:Pet [graph: default]
   │           └─ asserted: ex:tom a ex:Cat [graph: default]
   └─ ex:tom a ex:Loved
      └─ via cax-sco (subclass membership) [owl-rl]
         ├─ asserted: ex:Pet rdfs:subClassOf ex:Loved [graph: default]
         └─ ex:tom a ex:Pet (*)

depth 3, from commit 4
(*) the proof of this fact is shown above
"
    );
}

#[test]
fn the_depth_limit_marks_the_cut() {
    let mut tree = leaf("tom", RDF_TYPE, "C0");
    for i in 0..5 {
        tree = sco("tom", &format!("C{i}"), &format!("C{}", i + 1), tree);
    }
    let text = render(vec![tree], 1, json!({}));
    assert!(text.contains("   └─ ex:tom a ex:C4 …\n"), "{text}");
    assert!(text.contains("raise --max-depth"), "{text}");
    assert!(!text.contains("ex:C3"), "{text}");
}

#[test]
fn asserted_axiomatic_and_empty_answers() {
    assert_eq!(
        render(vec![leaf("tom", "knows", "ann")], 32, json!({})),
        "asserted: ex:tom ex:knows ex:ann [graph: default]\n\ndepth 0, from commit 4\n"
    );
    let mut named = leaf("tom", "knows", "ann");
    named.graph = Some("http://ex.org/g".into());
    assert!(render(vec![named], 32, json!({})).contains("[graph: ex:g]"));
    let axiom = Derivation::derived(fact("p", "q", "r"), rule("rdfs8", "rdfs"), vec![]);
    assert!(render(vec![axiom], 32, json!({})).starts_with("axiom: ex:p ex:q ex:r [rdfs8 [rdfs]]"));
    let asked = triple_json(&fact("tom", RDF_TYPE, "Plant"));
    let none = ProofTree::new([("ex".into(), "http://ex.org/".into())])
        .explanation(&asked, &json!({"mode":"why","commit":4,"entailed":false}));
    assert_eq!(
        none,
        "ex:tom a ex:Plant\n└─ no derivation from facts you can read was found\n"
    );
}

#[test]
fn an_answer_that_is_no_explanation_is_refused() {
    let tree = derivation_json(&sco("tom", "Cat", "Pet", leaf("tom", RDF_TYPE, "Cat")));
    let t = triple_json(&fact("tom", RDF_TYPE, "Cat"));
    let hypothesis = json!({"missing":[t],"placeholders":[],"tree":tree});
    for (mode, answer) in [
        ("why", json!({"mode":"why","entailed":true,"trees":[tree]})),
        ("why", json!({"mode":"why","entailed":false})),
        ("whyNot", json!({"mode":"whyNot","entailed":true})),
        (
            "whyNot",
            json!({"mode":"whyNot","entailed":false,"complete":true,"hypotheses":[]}),
        ),
        (
            "whyNot",
            json!({"mode":"whyNot","entailed":false,"complete":true,"hypotheses":[hypothesis]}),
        ),
    ] {
        check_answer(mode, &answer).unwrap_or_else(|e| panic!("{answer}: {e}"));
    }
    let mut deep = tree.clone();
    deep["premises"][1]["triple"]["o"] = json!({"value":"x"});
    for (mode, answer) in [
        ("why", J::Null),
        ("why", json!({})),
        ("why", json!([])),
        ("why", json!({"status":"ok"})),
        ("why", json!({"mode":"why"})),
        ("why", json!({"mode":"whyNot","entailed":false})),
        ("why", json!({"mode":"why","entailed":true})),
        ("why", json!({"mode":"why","entailed":true,"trees":[]})),
        ("why", json!({"mode":"why","entailed":true,"trees":[{}]})),
        ("why", json!({"mode":"why","entailed":true,"trees":[deep]})),
        ("whyNot", json!({"mode":"whyNot","entailed":false})),
        (
            "whyNot",
            json!({"mode":"whyNot","entailed":false,"complete":true,
                    "hypotheses":[{"missing":[{}],"tree":tree}]}),
        ),
    ] {
        assert!(check_answer(mode, &answer).is_err(), "{answer}");
    }
}

#[test]
fn a_nested_field_that_is_no_list_is_refused() {
    let mut tree = derivation_json(&sco(
        "tom",
        "Cat",
        "Pet",
        sco("tom", "Kitten", "Cat", leaf("tom", RDF_TYPE, "Kitten")),
    ));
    tree["builtins"] = json!([{"call":"notEqual(1, 2)","holds":true}]);
    tree["premises"][0]["relation"] = json!({"name":"near","args":[term_json(&iri("a"))]});
    let missing = triple_json(&fact("tom", RDF_TYPE, "Kitten"));
    let why = json!({"mode":"why","entailed":true,"trees":[tree]});
    let why_not = json!({"mode":"whyNot","entailed":false,"complete":true,
            "rules":[{"name":"r","blockedBy":[{"call":"notEqual(1, 1)"}]}],
            "hypotheses":[{"missing":[missing],"placeholders":["y1"],"tree":tree}]});
    for (mode, answer, paths) in [
        (
            "why",
            &why,
            &[
                "/trees",
                "/trees/0/premises",
                "/trees/0/premises/1/premises",
                "/trees/0/premises/0/relation",
                "/trees/0/premises/0/relation/args",
                "/trees/0/builtins",
                "/trees/0/builtins/0",
            ][..],
        ),
        (
            "whyNot",
            &why_not,
            &[
                "/rules",
                "/rules/0/blockedBy",
                "/rules/0/blockedBy/0",
                "/hypotheses",
                "/hypotheses/0/missing",
                "/hypotheses/0/placeholders",
                "/hypotheses/0/placeholders/0",
                "/hypotheses/0/tree/premises",
                "/hypotheses/0/tree/premises/1/premises",
            ][..],
        ),
    ] {
        check_answer(mode, answer).unwrap_or_else(|e| panic!("{answer}: {e}"));
        for path in paths {
            for bad in [json!(false), json!(3), json!({}), J::Null] {
                let mut broken = answer.clone();
                *broken.pointer_mut(path).unwrap() = bad.clone();
                assert!(check_answer(mode, &broken).is_err(), "{path} = {bad}");
            }
        }
        for path in paths.iter().filter(|p| !p.ends_with("/placeholders/0")) {
            let mut broken = answer.clone();
            *broken.pointer_mut(path).unwrap() = json!("invalid");
            assert!(check_answer(mode, &broken).is_err(), "{path}");
        }
    }
    // an answer that needs none of its lists still has to hold valid entries
    for (mode, answer) in [
        ("why", json!({"mode":"why","entailed":false,"trees":"none"})),
        (
            "whyNot",
            json!({"mode":"whyNot","entailed":true,"hypotheses":false}),
        ),
        (
            "whyNot",
            json!({"mode":"whyNot","entailed":true,"hypotheses":[{"missing":false}]}),
        ),
        (
            "whyNot",
            json!({"mode":"whyNot","entailed":false,"complete":true,"hypotheses":[],"rules":[null]}),
        ),
        (
            "whyNot",
            json!({"mode":"whyNot","entailed":false,"complete":true,"hypotheses":[],"rules":["r"]}),
        ),
        (
            "whyNot",
            json!({"mode":"whyNot","entailed":false,"complete":true,"hypotheses":[],"rules":[false]}),
        ),
    ] {
        assert!(check_answer(mode, &answer).is_err(), "{answer}");
    }
}

#[test]
fn unicode_and_unsafe_names_stay_readable() {
    let tree = Derivation::derived(
        [
            iri("Zürich"),
            iri("http://other.test/v/größe"),
            Literal::new_simple_literal("a \"q\"\n\u{1b}[2J\u{202e}é").into(),
        ],
        rule("r", "custom"),
        vec![
            leaf("urn:x", "a/b", "日本"),
            Derivation::asserted(
                [
                    iri("x"),
                    iri("n"),
                    Literal::new_typed_literal(
                        "007",
                        NamedNode::new_unchecked(format!("{XSD}integer")),
                    )
                    .into(),
                ],
                None,
            ),
            leaf("http://ex.org/", "p", "o"),
        ],
    );
    assert_eq!(
        render(vec![tree], 32, json!({})),
        "\
ex:Zürich ns1:größe \"a \\\"q\\\"\\n\\u001B[2J\\u202Eé\"
└─ via r [custom]
   ├─ asserted: <urn:x> ns2:b ex:日本 [graph: default]
   ├─ asserted: ex:x ex:n 007 [RDFS-on-read schema]
   └─ asserted: <http://ex.org/> ex:p ex:o [graph: default]

depth 1, from commit 4
prefix ns1: <http://other.test/v/>
prefix ns2: <http://ex.org/a/>
"
    );
}

#[test]
fn builtins_relations_partial_and_stale_answers() {
    let mut part = Derivation::derived(
        fact("reach", "reach", "reach"),
        rule("reach", "custom"),
        vec![],
    );
    part.kind = DerivationKind::Unexplained;
    part.relation = Some(RelationAtom {
        name: "reach".into(),
        args: vec![iri("a"), iri("b")],
    });
    let mut tree = Derivation::derived(fact("a", "p", "b"), rule("r", "custom"), vec![part]);
    tree.builtins = vec!["notEqual(<http://ex.org/a>, <http://ex.org/b>)".into()];
    let text = render(
        vec![tree],
        32,
        json!({"partial":true,"reason":"timeout","stale":true}),
    );
    assert!(
        text.contains("├─ where notEqual(ex:a, ex:b)\n   └─ reach(ex:a, ex:b) [not explained"),
        "{text}"
    );
    assert!(
        text.contains("the derivation is partial: timeout"),
        "{text}"
    );
    assert!(text.contains("the inferences are stale"), "{text}");
}

#[test]
fn several_derivations_are_numbered() {
    let one = || sco("tom", "Cat", "Animal", leaf("tom", RDF_TYPE, "Cat"));
    let text = render(vec![one(), one()], 32, json!({"more":true}));
    assert!(text.starts_with("derivation 1 of 2+\nex:tom"), "{text}");
    assert!(text.contains("\n\nderivation 2 of 2+\nex:tom"), "{text}");
    assert!(text.contains("raise --max-trees"), "{text}");
}

#[test]
fn why_not_marks_the_missing_facts() {
    let mut gap = leaf("tom", RDF_TYPE, "Cat");
    gap.missing = true;
    let missing = triple_json(&gap.triple);
    let tree = derivation_json(&sco("tom", "Cat", "Pet", gap));
    let asked = triple_json(&fact("tom", RDF_TYPE, "Pet"));
    let names = [("ex".to_owned(), "http://ex.org/".to_owned())];
    let text = ProofTree::new(names).explanation(
            &asked,
            &json!({"mode":"whyNot","entailed":false,"complete":false,"rules":[],
                "hypotheses":[{"missing":[missing],"placeholders":[],"tree":tree,"inconsistent":false}]}),
        );
    assert!(text.starts_with("ex:tom a ex:Pet\n└─ not entailed\n\nhypothesis 1 of 1: 1 missing fact would entail it\n+ ex:tom a ex:Cat\n\nex:tom a ex:Pet\n"), "{text}");
    assert!(text.contains("└─ missing: ex:tom a ex:Cat\n"), "{text}");
    assert!(!text.contains("any resource"), "{text}");
    assert!(text.contains("the search is incomplete"), "{text}");
}

#[test]
fn why_not_lists_missing_facts_that_the_tree_does_not_reach() {
    let hole = || Term::from(oxrdf::BlankNode::new_unchecked("y1"));
    let owns = [iri("tom"), iri("owns"), hole()];
    let toy = [hole(), iri(RDF_TYPE), iri("Toy")];
    let missing = [triple_json(&owns), triple_json(&toy)];
    let gap = |t: &[Term; 3]| {
        let mut d = Derivation::asserted(t.clone(), None);
        d.missing = true;
        d
    };
    let mid = Derivation::derived(
        fact("tom", RDF_TYPE, "Owner"),
        rule("r", "custom"),
        vec![gap(&owns), gap(&toy)],
    );
    // one tree is cut by the depth limit and the other by the search budget
    let mut cut = vec![sco("tom", "Owner", "Pet", mid.clone())];
    finish(&mut cut, 1);
    let mut partial = sco("tom", "Owner", "Pet", mid);
    partial.premises[1].kind = DerivationKind::Unexplained;
    partial.premises[1].premises.clear();
    for tree in [&cut[0], &partial] {
        let text = ProofTree::new([("ex".into(), "http://ex.org/".into())]).explanation(
            &triple_json(&fact("tom", RDF_TYPE, "Pet")),
            &json!({"mode":"whyNot","entailed":false,"complete":true,"rules":[],
                    "hypotheses":[{"missing":missing,"placeholders":["y1"],
                        "tree":derivation_json(tree),"inconsistent":false}]}),
        );
        assert!(!text.contains("missing: "), "{text}");
        assert!(
            text.contains(
                "2 missing facts would entail it\n+ ex:tom ex:owns _:y1\n+ _:y1 a ex:Toy\n\
                     note: _:y1 stands for any resource that satisfies these facts\n"
            ),
            "{text}"
        );
    }
}

#[test]
fn supports_list_schema_and_assertions() {
    let t = |s: &str, p: &str, o: &str| {
        json!([term_json(&iri(s)), term_json(&iri(p)), term_json(&iri(o))])
    };
    let report = json!({"results":[{"finding":{"check":"cax-dw","focus":term_json(&iri("x"))},
            "complete":false,"justifications":[{"facts":[
                {"triple":t("A", SUB, "B"),"graph":"default","role":"schema"},
                {"triple":t("x", RDF_TYPE, "A"),"graph":term_json(&iri("g")),"role":"assertion"}]}]}]});
    assert_eq!(
        ProofTree::new([("ex".into(), "http://ex.org/".into())]).justifications(&report),
        "\
justification for cax-dw at ex:x
├─ schema: ex:A rdfs:subClassOf ex:B [graph: default]
└─ asserted: ex:x a ex:A [graph: ex:g]
note: support search incomplete
"
    );
}

#[test]
fn styled_proof_tree_renders_badges_rules_prefixes_and_sanitizes() {
    use crate::cli::style::strip_ansi;

    let mut leaf_evil = leaf("tom", RDF_TYPE, "Cat");
    leaf_evil.triple[2] = Literal::new_simple_literal("Cat\x1b[31m\x07\u{202e}\u{2028}").into();
    let tree = Derivation::derived(
        fact("tom", RDF_TYPE, "http://other.test/v/Animal"),
        rule("cax-sco", "owl-rl"),
        vec![leaf("Cat", SUB, "http://other.test/v/Animal"), leaf_evil],
    );
    let mut trees = vec![tree];
    finish(&mut trees, 32);
    let answer = json!({
        "mode": "why",
        "entailed": true,
        "commit": 7,
        "more": false,
        "trees": trees.iter().map(derivation_json).collect::<Vec<_>>(),
    });
    let asked = triple_json(&trees[0].triple);

    let plain_out =
        ProofTree::render_with_style([("ex".into(), "http://ex.org/".into())], Style::plain())
            .explanation(&asked, &answer);
    assert!(!plain_out.contains('\x1b'));
    assert!(!plain_out.contains('\x07'));
    assert!(!plain_out.contains('\u{202e}'));
    assert!(!plain_out.contains('\u{2028}'));

    let styled_out =
        ProofTree::render_with_style([("ex".into(), "http://ex.org/".into())], Style::styled())
            .explanation(&asked, &answer);
    assert!(styled_out.contains("\x1b[1;32m✓ Entailed\x1b[0m"));
    assert!(styled_out.contains("\x1b[1;35msubclass membership\x1b[0m"));
    assert!(styled_out.contains("\x1b[2mcax-sco\x1b[0m"));
    assert!(styled_out.contains("\x1b[32masserted:\x1b[0m"));
    assert!(styled_out.contains("\x1b[36m[graph: default]\x1b[0m"));
    assert!(styled_out.contains("\x1b[2mPrefixes:\x1b[0m"));
    let stripped = strip_ansi(&styled_out);
    assert!(!stripped.contains('\x1b'));
    assert!(!stripped.contains('\x07'));
    assert!(stripped.contains("\\u001B[31m"));
    assert!(stripped.contains("\\u202E"));
    assert!(stripped.contains("\\u2028"));
    assert!(stripped.contains("Prefixes:\n  ns1: <http://other.test/v/>\n"));

    let not_entailed =
        ProofTree::render_with_style([("ex".into(), "http://ex.org/".into())], Style::styled())
            .explanation(&asked, &json!({"mode": "why", "entailed": false}));
    assert!(not_entailed.contains("\x1b[1;31m✗ Not entailed\x1b[0m"));
}

#[test]
fn styled_why_not_highlights_hypotheses_and_dashed_missing_links() {
    use crate::cli::style::strip_ansi;

    let mut gap = leaf("tom", RDF_TYPE, "Cat");
    gap.missing = true;
    let missing = triple_json(&gap.triple);
    let tree = derivation_json(&sco("tom", "Cat", "Pet", gap));
    let asked = triple_json(&fact("tom", RDF_TYPE, "Pet"));
    let answer = json!({
        "mode": "whyNot",
        "entailed": false,
        "complete": true,
        "rules": [],
        "hypotheses": [{
            "missing": [missing],
            "placeholders": [],
            "tree": tree,
            "inconsistent": false
        }]
    });

    let styled =
        ProofTree::render_with_style([("ex".into(), "http://ex.org/".into())], Style::styled())
            .explanation(&asked, &answer);
    assert!(styled.contains("\x1b[1;31m✗ Not entailed\x1b[0m"));
    assert!(styled.contains("\x1b[1;33m⚠ 1 hypothesis\x1b[0m"));
    assert!(styled.contains("\x1b[1;33m? +\x1b[0m"));
    assert!(styled.contains("\x1b[33m└┄ \x1b[0m"));
    assert!(styled.contains("\x1b[1;33m? missing:\x1b[0m"));
    let stripped = strip_ansi(&styled);
    assert!(stripped.contains("✗ Not entailed  ex:tom a ex:Pet  ⚠ 1 hypothesis\n"));
    assert!(stripped.contains("└┄ ? missing: ex:tom a ex:Cat\n"));
}

#[test]
fn grouped_justifications_group_tbox_and_abox_in_plain_and_styled_modes() {
    use crate::cli::style::strip_ansi;

    let t = |s: &str, p: &str, o: &str| {
        json!([term_json(&iri(s)), term_json(&iri(p)), term_json(&iri(o))])
    };
    let report = json!({
        "results": [{
            "finding": {"check": "cax-dw", "focus": term_json(&iri("x"))},
            "complete": false,
            "justifications": [{
                "facts": [
                    {"triple": t("A", SUB, "B"), "graph": "default", "role": "schema"},
                    {"triple": t("x", RDF_TYPE, "A"), "graph": term_json(&iri("g")), "role": "assertion"}
                ]
            }]
        }]
    });

    let plain_grouped =
        ProofTree::render_with_style([("ex".into(), "http://ex.org/".into())], Style::plain())
            .justifications_grouped(&report);
    assert!(!plain_grouped.contains('\x1b'));
    assert_eq!(
        plain_grouped,
        "\
✗ cax-dw at ex:x
├─ TBox axioms
│  └─ ex:A rdfs:subClassOf ex:B [graph: default]
└─ ABox assertions
   └─ ex:x a ex:A [graph: ex:g]
note: support search incomplete
"
    );

    let styled =
        ProofTree::render_with_style([("ex".into(), "http://ex.org/".into())], Style::styled())
            .justifications(&report);
    assert!(styled.contains("\x1b[1;31m✗ cax-dw\x1b[0m"));
    assert!(styled.contains("\x1b[1;35mTBox axioms\x1b[0m"));
    assert!(styled.contains("\x1b[1;36mABox assertions\x1b[0m"));
    assert_eq!(strip_ansi(&styled), plain_grouped);
}

#[test]
fn mermaid_renders_why_why_not_justifications_and_escapes_special_chars() {
    let cat = sco("tom", "Cat", "Mammal", leaf("tom", RDF_TYPE, "Cat"));
    let mut trees = vec![sco("tom", "Mammal", "Animal", cat)];
    finish(&mut trees, 32);
    let answer = json!({
        "mode": "why",
        "entailed": true,
        "commit": 4,
        "more": false,
        "trees": trees.iter().map(derivation_json).collect::<Vec<_>>(),
    });
    let asked = triple_json(&trees[0].triple);
    let mmd = ProofTree::new([("ex".into(), "http://ex.org/".into())])
        .explanation_mermaid(&asked, &answer);
    assert!(mmd.starts_with("flowchart TD\n"), "{mmd}");
    assert!(mmd.contains(":::asserted"), "{mmd}");
    assert!(mmd.contains(":::rule"), "{mmd}");
    assert!(mmd.contains(":::conclusion"), "{mmd}");
    assert!(mmd.contains(" --> "), "{mmd}");
    assert!(mmd.contains("classDef rule "), "{mmd}");

    // --why-not with dashed missing node
    let mut gap = leaf("tom", RDF_TYPE, "Cat");
    gap.missing = true;
    let missing = triple_json(&gap.triple);
    let why_not = json!({
        "mode": "whyNot",
        "entailed": false,
        "complete": true,
        "rules": [],
        "hypotheses": [{
            "missing": [missing],
            "placeholders": [],
            "tree": derivation_json(&sco("tom", "Cat", "Pet", gap)),
            "inconsistent": false
        }]
    });
    let wn_mmd = ProofTree::new([("ex".into(), "http://ex.org/".into())])
        .explanation_mermaid(&triple_json(&fact("tom", RDF_TYPE, "Pet")), &why_not);
    assert!(wn_mmd.starts_with("flowchart TD\n"), "{wn_mmd}");
    assert!(
        wn_mmd.contains("subgraph H1[\"Hypothesis 1: 1 missing fact\"]"),
        "{wn_mmd}"
    );
    assert!(wn_mmd.contains("? Hypothetical:"), "{wn_mmd}");
    assert!(wn_mmd.contains(":::hypothetical"), "{wn_mmd}");
    assert!(!wn_mmd.contains("✓"), "{wn_mmd}");
    assert!(wn_mmd.contains(":::missing"), "{wn_mmd}");
    assert!(wn_mmd.contains(" -.-> "), "{wn_mmd}");
    assert!(wn_mmd.contains("stroke-dasharray"), "{wn_mmd}");

    // Escaping quotes, brackets, parens, semicolons, and controls in Mermaid labels
    let evil_tree = Derivation::derived(
        [
            iri("tom"),
            iri("label"),
            Literal::new_simple_literal("a \"q\" [x] (y) {z}; #tag <ok> `cmd` | \x1b[31m\nend")
                .into(),
        ],
        rule("r", "custom"),
        vec![],
    );
    let mut evil_trees = vec![evil_tree];
    finish(&mut evil_trees, 32);
    let evil_answer = json!({
        "mode": "why",
        "entailed": true,
        "trees": evil_trees.iter().map(derivation_json).collect::<Vec<_>>(),
    });
    let evil_mmd = ProofTree::new([("ex".into(), "http://ex.org/".into())])
        .explanation_mermaid(&triple_json(&evil_trees[0].triple), &evil_answer);
    assert!(!evil_mmd.contains('\x1b'), "{evil_mmd}");
    assert!(evil_mmd.contains("&quot;"), "{evil_mmd}");
    assert!(evil_mmd.contains("#91;x#93;"), "{evil_mmd}");
    assert!(evil_mmd.contains("#40;y#41;"), "{evil_mmd}");
    assert!(evil_mmd.contains("#123;z#125;"), "{evil_mmd}");
    assert!(evil_mmd.contains("#59;"), "{evil_mmd}");
    assert!(evil_mmd.contains("&lt;ok&gt;"), "{evil_mmd}");

    // Justifications Mermaid
    let t = |s: &str, p: &str, o: &str| {
        json!([term_json(&iri(s)), term_json(&iri(p)), term_json(&iri(o))])
    };
    let report = json!({
        "results": [{
            "finding": {"check": "cax-dw", "focus": term_json(&iri("x"))},
            "justifications": [{
                "facts": [
                    {"triple": t("A", SUB, "B"), "graph": "default", "role": "schema"},
                    {"triple": t("x", RDF_TYPE, "A"), "graph": "default", "role": "assertion"}
                ]
            }]
        }]
    });
    let just_mmd =
        ProofTree::new([("ex".into(), "http://ex.org/".into())]).justifications_mermaid(&report);
    assert!(just_mmd.starts_with("flowchart TD\n"), "{just_mmd}");
    assert!(just_mmd.contains(":::tbox"), "{just_mmd}");
    assert!(just_mmd.contains(":::abox"), "{just_mmd}");
    assert!(just_mmd.contains(":::finding"), "{just_mmd}");
}

#[test]
fn mermaid_preserves_single_hypothesis_inconsistency_incomplete_and_stale_partial_notes() {
    let mut gap = leaf("tom", RDF_TYPE, "Cat");
    gap.missing = true;
    let missing = triple_json(&gap.triple);
    let asked = triple_json(&fact("tom", RDF_TYPE, "Pet"));

    // Single-hypothesis whyNot with inconsistency + incomplete search
    let why_not_inconsistent = json!({
        "mode": "whyNot",
        "entailed": false,
        "complete": false,
        "commit": 9,
        "rules": [],
        "hypotheses": [{
            "missing": [missing.clone()],
            "placeholders": [],
            "tree": derivation_json(&sco("tom", "Cat", "Pet", gap.clone())),
            "inconsistent": true
        }]
    });
    let mmd = ProofTree::new([("ex".into(), "http://ex.org/".into())])
        .explanation_mermaid(&asked, &why_not_inconsistent);
    assert!(
        mmd.contains("subgraph H1[\"Hypothesis 1: 1 missing fact\"]"),
        "{mmd}"
    );
    assert!(mmd.contains("? Hypothetical: ex:tom a ex:Pet"), "{mmd}");
    assert!(mmd.contains(":::hypothetical"), "{mmd}");
    assert!(!mmd.contains("✓"), "{mmd}");
    assert!(mmd.contains("Inconsistency warning"), "{mmd}");
    assert!(mmd.contains("Search incomplete"), "{mmd}");
    assert!(mmd.contains("%% commit: 9"), "{mmd}");

    // Single-hypothesis whyNot with unknown consistency (inconsistent: null)
    let why_not_unknown = json!({
        "mode": "whyNot",
        "entailed": false,
        "complete": true,
        "rules": [],
        "hypotheses": [{
            "missing": [missing],
            "placeholders": [],
            "tree": derivation_json(&sco("tom", "Cat", "Pet", gap)),
            "inconsistent": null
        }]
    });
    let mmd_unknown = ProofTree::new([("ex".into(), "http://ex.org/".into())])
        .explanation_mermaid(&asked, &why_not_unknown);
    assert!(
        mmd_unknown.contains("consistency check is incomplete"),
        "{mmd_unknown}"
    );

    // Stale + partial + readAtHead why explanation
    let mut trees = vec![sco("tom", "Cat", "Pet", leaf("tom", RDF_TYPE, "Cat"))];
    finish(&mut trees, 32);
    let stale_partial = json!({
        "mode": "why",
        "entailed": true,
        "commit": 11,
        "partial": true,
        "reason": "timeout",
        "stale": true,
        "readAtHead": true,
        "trees": trees.iter().map(derivation_json).collect::<Vec<_>>(),
    });
    let sp_mmd = ProofTree::new([("ex".into(), "http://ex.org/".into())])
        .explanation_mermaid(&asked, &stale_partial);
    assert!(sp_mmd.contains("Partial derivation: timeout"), "{sp_mmd}");
    assert!(sp_mmd.contains("Stale inferences"), "{sp_mmd}");
    assert!(sp_mmd.contains("History fallback"), "{sp_mmd}");
    assert!(sp_mmd.contains(":::warning"), "{sp_mmd}");

    // Incomplete justification and stale diagnostics report
    let t = |s: &str, p: &str, o: &str| {
        json!([term_json(&iri(s)), term_json(&iri(p)), term_json(&iri(o))])
    };
    let incomplete_just = json!({
        "complete": false,
        "scope": {"inferences": {"included": true, "stale": true}},
        "results": [{
            "finding": {"check": "cax-dw", "focus": term_json(&iri("x"))},
            "complete": false,
            "justifications": [{
                "facts": [{"triple": t("x", RDF_TYPE, "A"), "graph": "default", "role": "assertion"}]
            }]
        }]
    });
    let ij_mmd = ProofTree::new([("ex".into(), "http://ex.org/".into())])
        .justifications_mermaid(&incomplete_just);
    assert!(ij_mmd.contains("Support search incomplete"), "{ij_mmd}");
    assert!(ij_mmd.contains("Stale inferences"), "{ij_mmd}");
}

#[test]
fn mermaid_resolves_shared_premises_across_trees_and_marks_unresolved_shared_refs() {
    // Two trees sharing the same derived premise `ex:tom a ex:Pet` across the answer.
    let shared_base = || sco("tom", "Cat", "Pet", leaf("tom", RDF_TYPE, "Cat"));
    let tree1 = Derivation::derived(
        fact("tom", RDF_TYPE, "Animal"),
        rule("cax-sco", "owl-rl"),
        vec![leaf("Pet", SUB, "Animal"), shared_base()],
    );
    let tree2 = Derivation::derived(
        fact("tom", RDF_TYPE, "Animal"),
        rule("custom-alt", "custom"),
        vec![leaf("Pet", "alias", "Animal"), shared_base()],
    );
    let mut trees = vec![tree1, tree2];
    finish(&mut trees, 32);
    let answer = json!({
        "mode": "why",
        "entailed": true,
        "trees": trees.iter().map(derivation_json).collect::<Vec<_>>(),
    });
    let asked = triple_json(&fact("tom", RDF_TYPE, "Animal"));
    let mmd = ProofTree::new([("ex".into(), "http://ex.org/".into())])
        .explanation_mermaid(&asked, &answer);

    // `ex:tom a ex:Pet` must be emitted ONCE as a derived node and referenced by both rules.
    let pet_node_defs: Vec<&str> = mmd
        .lines()
        .filter(|l| l.contains("[\"ex:tom a ex:Pet\"]:::derived"))
        .collect();
    assert_eq!(
        pet_node_defs.len(),
        1,
        "expected 1 shared derived node, got:\n{mmd}"
    );
    let pet_id = pet_node_defs[0].trim().split('[').next().unwrap();
    let outgoing_from_pet = mmd
        .lines()
        .filter(|l| l.trim().starts_with(&format!("{pet_id} --> ")))
        .count();
    assert_eq!(
        outgoing_from_pet, 2,
        "expected shared premise {pet_id} to feed both trees, got:\n{mmd}"
    );

    // If only Tree 2 is rendered alone (so the referenced shared ID is unavailable),
    // it must be labeled explicitly as a shared reference rather than an unsupported derived node.
    let orphan_answer = json!({
        "mode": "why",
        "entailed": true,
        "trees": [derivation_json(&trees[1])],
    });
    let orphan_mmd = ProofTree::new([("ex".into(), "http://ex.org/".into())])
        .explanation_mermaid(&asked, &orphan_answer);
    assert!(
        orphan_mmd.contains("shared ref #40;*#41;: ex:tom a ex:Pet\"]:::shared"),
        "expected explicit shared ref node, got:\n{orphan_mmd}"
    );
    assert!(
        !orphan_mmd.contains("[\"ex:tom a ex:Pet\"]:::derived"),
        "must not emit unresolved shared premise as ordinary derived node:\n{orphan_mmd}"
    );
}

#[test]
fn justifications_mermaid_preserves_combined_diagnostics_metadata_and_empty_facts() {
    let t = |s: &str, p: &str, o: &str| {
        json!([term_json(&iri(s)), term_json(&iri(p)), term_json(&iri(o))])
    };
    let combined = json!({
        "status": "incomplete",
        "justificationsComplete": false,
        "scope": {
            "inferences": {
                "included": true,
                "stale": true,
                "commitsSince": 2
            }
        },
        "checks": [
            {"id": "disjoint-classes", "status": "truncated", "findings": 1},
            {"id": "unsatisfiable-class", "status": "timeout", "findings": 0}
        ],
        "findings": [
            {
                "check": "disjoint-classes",
                "rule": "cax-dw",
                "focus": term_json(&iri("x")),
                "justification": {
                    "facts": [
                        {"triple": t("A", SUB, "B"), "graph": "default", "role": "schema"},
                        {"triple": t("x", RDF_TYPE, "A"), "graph": "default", "role": "assertion"}
                    ]
                },
                "justificationComplete": false
            },
            {
                "check": "thing-empty",
                "rule": "cls-nothing",
                "focus": term_json(&iri("y")),
                "justification": {"facts": []},
                "justificationComplete": true
            }
        ]
    });
    let mmd =
        ProofTree::new([("ex".into(), "http://ex.org/".into())]).justifications_mermaid(&combined);
    assert!(mmd.starts_with("flowchart TD\n"), "{mmd}");
    assert!(mmd.contains(":::tbox"), "{mmd}");
    assert!(mmd.contains(":::abox"), "{mmd}");
    assert!(
        mmd.contains("Rule program #40;no asserted facts#41;"),
        "{mmd}"
    );
    assert!(mmd.contains("Support search incomplete"), "{mmd}");
    assert!(mmd.contains("Diagnostics incomplete"), "{mmd}");
    assert!(mmd.contains("Check disjoint-classes truncated"), "{mmd}");
    assert!(mmd.contains("Check unsatisfiable-class timed out"), "{mmd}");
    assert!(
        mmd.contains("Stale inferences #40;2 commits behind#41;"),
        "{mmd}"
    );

    // Unknown freshness (`stale: null`) also produces a stale-inferences warning.
    let unknown_freshness = json!({
        "status": "violations-found",
        "scope": {"inferences": {"included": true, "stale": null}},
        "findings": []
    });
    let unknown_mmd = ProofTree::new([]).justifications_mermaid(&unknown_freshness);
    assert!(
        unknown_mmd.contains("Stale inferences #40;freshness unknown#41;"),
        "{unknown_mmd}"
    );
}
