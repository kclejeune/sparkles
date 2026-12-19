//! Rule programs through the public paths (item 839, Phase 5): a rule text with
//! `.decl`, relation atoms, `not` and `head :- body.` clauses (spec C24 §6.2) is
//! materialized, maintained, explained, given witnesses and answered at query time.

use oxrdf::{GraphName, NamedNode, Quad, Term, Triple};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{QueryOptions, QueryResult, query};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::explain::{
    DemandInput, Derivation, ExplainInput, ExplainOptions, Explained, explain, explain_demand,
};
use sparkles_reasoner::query::QueryReasoner;
use sparkles_reasoner::whynot::{WhyNot, WhyNotOptions, why_not};
use sparkles_reasoner::{
    Cache, ChaseMode, Extras, INFERRED_GRAPH, Incremental, InferredLimitExceeded, Inputs,
    MemoryLimitExceeded, Method, Profile, ReasonOptions, ReasonReport, chasebench, infer,
    materialize_incremental, parse_rules, rules_text,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const EX: &str = "http://ex.org/";
const PREFIXES: &str = "@prefix ex: <http://ex.org/> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
";

/// Property chains and keys of any length as rule text, after `owl2rl.rls`, with the
/// chain's subject first: `chain(x, h, r, y)` says that the properties of the chain axiom
/// of `h` before its list cell `r` lead from `x` to `y`, and `keyed(x, y, c, r)` that `x`
/// and `y` of class `c` share the values of the key's properties before `r`.
const CHAINS_AND_KEYS: &str = "@prefix ex: <http://ex.org/> .
.decl chain(x, h, rest, y)
.decl keyed(x, y, c, rest)
chain(?x, ?h, ?r, ?y) :- (?h owl:propertyChainAxiom ?l), (?l rdf:first ?p), (?l rdf:rest ?r), (?x ?p ?y).
chain(?x, ?h, ?r2, ?z) :- chain(?x, ?h, ?r, ?y), (?r rdf:first ?p), (?r rdf:rest ?r2), (?y ?p ?z).
[chain-end: chain(?x, ?h, rdf:nil, ?y) -> (?x ?h ?y)]
keyed(?x, ?y, ?c, ?r) :- (?c owl:hasKey ?l), (?l rdf:first ?p), (?l rdf:rest ?r), (?x rdf:type ?c), (?y rdf:type ?c), (?x ?p ?v), (?y ?p ?v), notEqual(?x, ?y).
keyed(?x, ?y, ?c, ?r2) :- keyed(?x, ?y, ?c, ?r), (?r rdf:first ?p), (?r rdf:rest ?r2), (?x ?p ?v), (?y ?p ?v).
(?x owl:sameAs ?y) :- keyed(?x, ?y, ?c, rdf:nil).
";

fn store(ttl: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        format!("{PREFIXES}{ttl}").into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn iri(l: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("{EX}{l}"))
}

fn ex(l: &str) -> Term {
    Term::NamedNode(iri(l))
}

fn change(s: &Store, add: &[Triple], del: &[Triple]) {
    let quad = |t: &Triple| {
        Quad::new(
            t.subject.clone(),
            t.predicate.clone(),
            t.object.clone(),
            GraphName::DefaultGraph,
        )
    };
    let mut txn = s.write();
    let mut labels = Default::default();
    for t in del {
        let q = txn.encode_quad(&quad(t), &mut labels).unwrap();
        txn.delete(q).unwrap();
    }
    for t in add {
        let q = txn.encode_quad(&quad(t), &mut labels).unwrap();
        txn.insert(q).unwrap();
    }
    txn.commit().unwrap();
}

fn t(s: &str, p: &str, o: &str) -> Triple {
    Triple::new(iri(s), iri(p), ex(o))
}

fn rules(text: &str) -> Profile {
    Profile::Rules(text.to_string())
}

fn reason(s: &Store, p: &Profile, since: Option<u64>, cache: Option<&Cache>) -> ReasonReport {
    reason_with(s, p, since, cache, &ReasonOptions::default())
}

fn reason_with(
    s: &Store,
    p: &Profile,
    since: Option<u64>,
    cache: Option<&Cache>,
    opts: &ReasonOptions,
) -> ReasonReport {
    materialize_incremental(s, p, &Extras::default(), Incremental { since, cache }, opts)
        .unwrap_or_else(|e| panic!("{e:#}"))
}

fn commit(r: &ReasonReport) -> u64 {
    r.receipt.as_ref().map(|r| r.commit.seq).unwrap_or(0)
}

fn rows(r: &QueryResult) -> BTreeSet<String> {
    r.rows()
        .unwrap()
        .iter()
        .map(|row| {
            row.values()
                .iter()
                .map(|t| t.as_ref().map_or("UNDEF".into(), |t| t.to_string()))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

/// The triples of the inferred graph.
fn inferred(s: &Store) -> BTreeSet<String> {
    let q = format!("SELECT ?s ?p ?o WHERE {{ GRAPH <{INFERRED_GRAPH}> {{ ?s ?p ?o }} }}");
    rows(&query(s.snapshot(), &q, &QueryOptions::default()).unwrap())
}

/// A chain of `n` properties `ex:c{n}_1 … ex:c{n}_n` for `ex:h{n}`, walked by
/// `ex:a{n}_0 … ex:a{n}_n`, with a branch at the second step.
fn chain_data(n: usize) -> String {
    let props: Vec<String> = (1..=n).map(|i| format!("ex:c{n}_{i}")).collect();
    let mut ttl = format!("ex:h{n} owl:propertyChainAxiom ( {} ) .\n", props.join(" "));
    for i in 1..=n {
        ttl.push_str(&format!("ex:a{n}_{} ex:c{n}_{i} ex:a{n}_{i} .\n", i - 1));
    }
    ttl.push_str(&format!("ex:a{n}_1 ex:c{n}_2 ex:b{n} .\n"));
    ttl
}

/// What the chain of `chain_data(n)` gives: `a_0 h a_n`, and `a_0 h b` when `n` is 2.
fn chain_facts(n: usize) -> BTreeSet<String> {
    let mut want = BTreeSet::from([format!("<{EX}a{n}_0> <{EX}h{n}> <{EX}a{n}_{n}>")]);
    if n == 2 {
        want.insert(format!("<{EX}a2_0> <{EX}h2> <{EX}b2>"));
    }
    want
}

fn with_pred(all: &BTreeSet<String>, p: &str) -> BTreeSet<String> {
    all.iter()
        .filter(|r| r.split(' ').nth(1) == Some(p))
        .cloned()
        .collect()
}

/// Chains of 2, 3, 4, 5 and 8 properties: one program covers every length, and at
/// lengths 2 and 3 it agrees with `owl-rl`'s rules per length.
#[test]
fn chains_of_any_length() {
    let lengths = [2, 3, 4, 5, 8];
    let data: String = lengths.iter().map(|&n| chain_data(n)).collect();
    let s = store(&data);
    let r = reason(&s, &rules(CHAINS_AND_KEYS), None, None);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let got = inferred(&s);
    for n in lengths {
        let h = format!("<{EX}h{n}>");
        assert_eq!(with_pred(&got, &h), chain_facts(n), "length {n}");
    }
    // no relation fact reaches the dataset
    assert!(
        got.iter().all(|r| !r.contains("urn:x-sparkles:rel:")),
        "{got:?}"
    );
    let owl = store(&data);
    reason(&owl, &Profile::OwlRl, None, None);
    let rl = inferred(&owl);
    for n in [2, 3] {
        let h = format!("<{EX}h{n}>");
        assert_eq!(with_pred(&rl, &h), chain_facts(n), "owl-rl at length {n}");
    }
}

/// A key of 5 properties with literal and IRI values derives `owl:sameAs` only for the
/// individuals that share every value.
#[test]
fn keys_of_any_length() {
    let s = store(
        "ex:K owl:hasKey ( ex:k1 ex:k2 ex:k3 ex:k4 ex:k5 ) .
         ex:x a ex:K ; ex:k1 1 ; ex:k2 'two' ; ex:k3 ex:v3 ; ex:k4 4 ; ex:k5 ex:v5 .
         ex:y a ex:K ; ex:k1 1 ; ex:k2 'two' ; ex:k3 ex:v3 ; ex:k4 4 ; ex:k5 ex:v5 .
         ex:z a ex:K ; ex:k1 1 ; ex:k2 'two' ; ex:k3 ex:v3 ; ex:k4 4 ; ex:k5 ex:other .",
    );
    reason(&s, &rules(CHAINS_AND_KEYS), None, None);
    let same = with_pred(&inferred(&s), "<http://www.w3.org/2002/07/owl#sameAs>");
    let want = BTreeSet::from([
        format!("<{EX}x> <http://www.w3.org/2002/07/owl#sameAs> <{EX}y>"),
        format!("<{EX}y> <http://www.w3.org/2002/07/owl#sameAs> <{EX}x>"),
    ]);
    assert_eq!(same, want);
}

/// Spec C24 §6.2's ancestors, with stratified negation: `unrelated` holds for the
/// people of the data that are not ancestors of `ex:n0`'s descendants' line.
#[test]
fn ancestors_with_negation() {
    let text = "@prefix ex: <http://ex.org/> .
.decl ancestor(a, d)
.decl person(x)
ancestor(?a, ?d) :- (?a ex:parent ?d).
ancestor(?a, ?d) :- (?a ex:parent ?m), ancestor(?m, ?d).
person(?x) :- (?x rdf:type ex:Person).
(?x ex:unrelatedTo ex:n0) :- person(?x), not ancestor(?x, ex:n0), not ancestor(ex:n0, ?x), notEqual(?x, ex:n0).
(?a ex:ancestorOf ?d) :- ancestor(?a, ?d).
";
    let s = store(
        "ex:n2 ex:parent ex:n1 . ex:n1 ex:parent ex:n0 . ex:n0 ex:parent ex:m .
         ex:n0 a ex:Person . ex:n1 a ex:Person . ex:n2 a ex:Person . ex:m a ex:Person .
         ex:q a ex:Person .",
    );
    let r = reason(&s, &rules(text), None, None);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let got = inferred(&s);
    let unrelated = with_pred(&got, &format!("<{EX}unrelatedTo>"));
    assert_eq!(
        unrelated,
        BTreeSet::from([format!("<{EX}q> <{EX}unrelatedTo> <{EX}n0>")])
    );
    assert_eq!(with_pred(&got, &format!("<{EX}ancestorOf>")).len(), 6);
}

/// Kept and cache-free updates of a chain program equal full runs: one keeps its closure
/// in memory, and one reads it back from a persistent dataset, which holds no relation
/// fact, so the update rebuilds the relation first. A negated relation changes both when a blocker
/// arrives and when its last support goes away.
#[test]
fn updates_equal_full_runs() {
    for kept in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let s = if kept {
            store(&chain_data(4))
        } else {
            let s = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
            s.load(&[Source::from_bytes(
                format!("{PREFIXES}{}", chain_data(4)).into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
            s
        };
        let cache = Cache::default();
        let cache = kept.then_some(&cache);
        let p = rules(CHAINS_AND_KEYS);
        let r = reason(&s, &p, None, cache);
        let since = commit(&r);
        // a second path through the chain, and the first path broken
        change(
            &s,
            &[t("a4_0", "c4_1", "d1"), t("d1", "c4_2", "a4_2")],
            &[t("a4_1", "c4_2", "a4_2")],
        );
        let r = reason(&s, &p, Some(since), cache);
        assert_eq!(
            r.method,
            Method::Incremental,
            "kept {kept}: {:?}",
            r.fallback
        );
        let source = r.changes.as_ref().map(|c| c.source.clone());
        assert_eq!(
            source.as_deref(),
            Some(if kept { "memory" } else { "store" })
        );
        let got = inferred(&s);
        // the same data, materialized in full
        let mut ttl = chain_data(4).replace("ex:a4_1 ex:c4_2 ex:a4_2 .\n", "");
        ttl.push_str("ex:a4_0 ex:c4_1 ex:d1 . ex:d1 ex:c4_2 ex:a4_2 .\n");
        let fresh = store(&ttl);
        reason(&fresh, &p, None, None);
        assert_eq!(got, inferred(&fresh), "kept {kept}");
        assert!(got.contains(&format!("<{EX}a4_0> <{EX}h4> <{EX}a4_4>")));
        // a delete alone: the chain's last step goes, and with it the chain's fact, which
        // only the relation facts of the chain connect to the deleted one
        let since = commit(&r);
        change(&s, &[], &[t("a4_3", "c4_4", "a4_4")]);
        let r = reason(&s, &p, Some(since), cache);
        assert_eq!(
            r.method,
            Method::Incremental,
            "kept {kept}: {:?}",
            r.fallback
        );
        let got = inferred(&s);
        let fresh = store(&ttl.replace("ex:a4_3 ex:c4_4 ex:a4_4 .\n", ""));
        reason(&fresh, &p, None, None);
        assert_eq!(got, inferred(&fresh), "kept {kept}, after the delete");
        assert!(
            !got.contains(&format!("<{EX}a4_0> <{EX}h4> <{EX}a4_4>")),
            "kept {kept}: {got:?}"
        );
    }
    let negating = "@prefix ex: <http://ex.org/> .
.decl r(x)
r(?x) :- (?x ex:p ?y).
(?x ex:q ex:none) :- (?x rdf:type ex:T), not r(?x).
";
    let s = store("ex:a a ex:T . ex:b a ex:T . ex:a ex:p ex:c .");
    let cache = Cache::default();
    let r = reason(&s, &rules(negating), None, Some(&cache));
    let since = commit(&r);
    assert_eq!(
        with_pred(&inferred(&s), &format!("<{EX}q>")),
        BTreeSet::from([format!("<{EX}b> <{EX}q> <{EX}none>")])
    );
    change(&s, &[t("b", "p", "c")], &[]);
    let r = reason(&s, &rules(negating), Some(since), Some(&cache));
    assert_eq!(r.method, Method::Incremental, "{:?}", r.fallback);
    assert!(with_pred(&inferred(&s), &format!("<{EX}q>")).is_empty());
    let since = commit(&r);
    change(&s, &[], &[t("b", "p", "c")]);
    let r = reason(&s, &rules(negating), Some(since), Some(&cache));
    assert_eq!(r.method, Method::Incremental, "{:?}", r.fallback);
    assert_eq!(with_pred(&inferred(&s), &format!("<{EX}q>")).len(), 1);
}

fn why(s: &Store, p: &Profile, t: [Term; 3]) -> Explained {
    let snap = s.snapshot();
    let inferred = snap.lookup_iri(INFERRED_GRAPH);
    explain(
        &ExplainInput {
            snap,
            profile: p,
            extras: &Extras::default(),
            inputs: &[sparkles_core::id::Id::DEFAULT_GRAPH],
            inferred,
        },
        &t,
        &ExplainOptions::default(),
    )
    .unwrap_or_else(|e| panic!("{e:#}"))
}

fn tree(e: Explained) -> Derivation {
    match e {
        Explained::Found { mut trees, .. } => trees.remove(0),
        other => panic!("no tree: {other:?}"),
    }
}

fn relation_names(d: &Derivation, out: &mut BTreeSet<String>) {
    if let Some(r) = &d.relation {
        out.insert(r.name.clone());
    }
    for p in &d.premises {
        relation_names(p, out);
    }
}

/// An explanation through a chain shows relation nodes, with the rule names, lines and
/// variable names of the rule text.
#[test]
fn explanations_pass_relations() {
    let s = store(&chain_data(4));
    let p = rules(CHAINS_AND_KEYS);
    reason(&s, &p, None, None);
    let d = tree(why(&s, &p, [ex("a4_0"), ex("h4"), ex("a4_4")]));
    assert_eq!(d.rule.as_ref().unwrap().name, "chain-end");
    let mut names = BTreeSet::new();
    relation_names(&d, &mut names);
    assert_eq!(names, BTreeSet::from(["chain".to_string()]));
    let bound: BTreeSet<&str> = d.bindings.iter().map(|(n, _)| n.as_str()).collect();
    assert!(bound.contains("x") && bound.contains("y"), "{bound:?}");
}

/// A Jena rule inside a rule program keeps its variable names in explanations, and a
/// relation rule's constants that the store does not hold are compiled over the
/// explanation's own terms.
#[test]
fn explanations_of_mixed_programs() {
    let text = "@prefix ex: <http://ex.org/> .
.decl tag(x, t)
tag(?x, ?t) :- (?x ex:p ?y), strConcat('a', 'b', ?t).
[copy: (?x ex:q ?who) -> (?x ex:r ?who)]
(?x ex:tagged ?t) :- tag(?x, ?t).
";
    let s = store("ex:i ex:p ex:j . ex:i ex:q ex:k .");
    let p = rules(text);
    reason(&s, &p, None, None);
    let d = tree(why(&s, &p, [ex("i"), ex("r"), ex("k")]));
    let bound: BTreeSet<&str> = d.bindings.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(bound, BTreeSet::from(["x", "who"]));
    let lit = Term::Literal(oxrdf::Literal::new_simple_literal("ab"));
    let d = tree(why(&s, &p, [ex("i"), ex("tagged"), lit]));
    let mut names = BTreeSet::new();
    relation_names(&d, &mut names);
    assert_eq!(names, BTreeSet::from(["tag".to_string()]));
}

/// Witnesses of a fact derived through a relation are sets of input facts.
#[test]
fn witnesses_pass_relations() {
    let s = store(&chain_data(2));
    let cache = Cache::default();
    let opts = ReasonOptions {
        witnesses: Some(8),
        ..Default::default()
    };
    let r = reason_with(&s, &rules(CHAINS_AND_KEYS), None, Some(&cache), &opts);
    let w = r.witnesses.expect("witnesses");
    assert!(w.built && w.truncated == 0, "{w:?}");
    let got = cache
        .witnesses(&Triple::new(iri("a2_0"), iri("h2"), ex("b2")))
        .expect("kept");
    assert_eq!(got.annotation.witnesses.len(), 1);
}

fn demand(r: &QueryReasoner) -> QueryOptions {
    QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        reasoning: Some(r.provider()),
        ..Default::default()
    }
}

/// Query-time answers over a rule program equal the materialization, for a bound
/// subject, a bound object and a free pattern.
#[test]
fn query_time_answers_equal_materialization() {
    let data: String = [2, 4, 5].iter().map(|&n| chain_data(n)).collect();
    let p = rules(CHAINS_AND_KEYS);
    let s = store(&data);
    let r = QueryReasoner::new(p.clone(), &Extras::default(), Inputs::default()).unwrap();
    let m = store(&data);
    reason(&m, &p, None, None);
    let mat = QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    for q in [
        "SELECT ?y WHERE { ex:a4_0 ex:h4 ?y }",
        "SELECT ?x WHERE { ?x ex:h5 ex:a5_5 }",
        "SELECT ?x ?y WHERE { ?x ex:h2 ?y }",
        "SELECT ?x ?p ?y WHERE { ?x ?p ?y }",
    ] {
        let got = rows(&query(s.snapshot(), q, &demand(&r)).unwrap());
        let want = rows(&query(m.snapshot(), q, &mat).unwrap());
        assert_eq!(got, want, "{q}");
        assert!(!got.is_empty(), "{q}");
    }
}

/// The parsed rules of a program read back from [`rules_text`].
#[test]
fn rule_text_round_trips() {
    let parsed = parse_rules(CHAINS_AND_KEYS).unwrap();
    let again = parse_rules(&rules_text(&parsed)).unwrap();
    let strip = |rs: &[sparkles_reasoner::Rule]| -> Vec<String> {
        rs.iter().map(ToString::to_string).collect()
    };
    assert_eq!(strip(&parsed), strip(&again));
}

/// A program that does not stratify, and a non-weakly-acyclic existential program (C24
/// §10 A10), are refused with their reasons.
#[test]
fn refused_programs() {
    let s = store("ex:a ex:p ex:b .");
    let cyclic = "@prefix ex: <http://ex.org/> .
.decl r(x)
r(?x) :- (?x ex:p ?y), not r(?y).
";
    let e = materialize_incremental(
        &s,
        &rules(cyclic),
        &Extras::default(),
        Incremental::default(),
        &ReasonOptions::default(),
    )
    .unwrap_err();
    let msg = format!("{e:#}");
    assert!(
        msg.contains("not stratified") && msg.contains("'rule@line 3'"),
        "{msg}"
    );
    // C24 §10 A10: feeding the existential advisor back into ex:Student is not weakly acyclic
    let cyclic_tgd = "@prefix ex: <http://ex.org/> .
.decl advisor(s, a)
[adv: (?s rdf:type ex:Student) -> advisor(?s, ?a)]
(?a rdf:type ex:Student) :- advisor(?s, ?a).
";
    let e = materialize_incremental(
        &s,
        &rules(cyclic_tgd),
        &Extras::default(),
        Incremental::default(),
        &ReasonOptions::default(),
    )
    .unwrap_err();
    let msg = format!("{e:#}");
    assert!(
        msg.contains("'adv'") && msg.contains("not weakly acyclic"),
        "{msg}"
    );
}

/// The `advisor` existential program (C24 §6.5 & §10 A10) materializes one distinct
/// blank-node advisor per student without leaking internal relation facts.
#[test]
fn advisor_existential_materializes() {
    let s = store("ex:alice a ex:Student . ex:bob a ex:Student .");
    let existential = "@prefix ex: <http://ex.org/> .
.decl advisor(s, a)
[adv: (?s rdf:type ex:Student) -> advisor(?s, ?a)]
(?s ex:hasAdvisor ?a) :- advisor(?s, ?a).
";
    let r = reason(&s, &rules(existential), None, None);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert_eq!(r.inferred, 2);
    let q =
        format!("SELECT ?s ?a WHERE {{ GRAPH <{INFERRED_GRAPH}> {{ ?s <{EX}hasAdvisor> ?a }} }}");
    let res = query(s.snapshot(), &q, &QueryOptions::default()).unwrap();
    let pairs: Vec<(Term, Term)> = res
        .rows()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row.values()[0].clone().unwrap(),
                row.values()[1].clone().unwrap(),
            )
        })
        .collect();
    assert_eq!(pairs.len(), 2, "{pairs:?}");
    let mut by_student: BTreeMap<String, Term> = BTreeMap::new();
    for (st, adv) in pairs {
        assert!(matches!(adv, Term::BlankNode(_)), "expected bnode: {adv:?}");
        by_student.insert(st.to_string(), adv);
    }
    assert_eq!(by_student.len(), 2);
    let adv_a = &by_student[&format!("<{EX}alice>")];
    let adv_b = &by_student[&format!("<{EX}bob>")];
    assert_ne!(adv_a, adv_b, "distinct students must get distinct advisors");
    assert!(
        inferred(&s)
            .iter()
            .all(|row| !row.contains("urn:x-sparkles:rel:"))
    );
}

/// Wildcards in every column of relations of arity 3 and 4, in positive and negated atoms,
/// against the same program with named variables and projections in their place: a full
/// run, query-time answers and kept and cache-free updates agree, and C24 §6.2's
/// `not cousin(ex:n10, ?d, ?_)` reads every value of the last column.
const WILD: &str = "@prefix ex: <http://ex.org/> .
.decl link(x, m, y)
.decl quad(x, m, c, y)
link(?x, ?m, ?y) :- (?x ex:p ?m), (?m ex:q ?y).
quad(?x, ?m, ?c, ?y) :- link(?x, ?m, ?y), (?m ex:c ?c).
(?x ex:hop ?y) :- link(?x, ?_, ?y).
(?x ex:start ex:yes) :- link(?x, ?_, ?_).
(?y ex:end ex:yes) :- link(?_, ?_, ?y).
(?m ex:mid ?c) :- quad(?_, ?m, ?c, ?_).
(?x ex:ends ?y) :- quad(?x, ?_, ?_, ?y).
(?x ex:lonely ex:yes) :- (?x rdf:type ex:T), not link(?x, ?_, ?_).
(?x ex:noMid ex:yes) :- (?x rdf:type ex:T), not link(?_, ?x, ?_).
(?x ex:noEnd ?z) :- (?x rdf:type ex:T), (?z rdf:type ex:T), not link(?x, ?_, ?z).
(?x ex:noC ?c) :- (?x rdf:type ex:T), (?c rdf:type ex:C), not quad(?x, ?_, ?c, ?_).
(?x ex:noTail ?y) :- (?x rdf:type ex:T), (?y rdf:type ex:T), not quad(?_, ?x, ?_, ?y).
";

/// [`WILD`] with named variables for the positive wildcards and a projection relation for
/// each negated atom.
const NAMED: &str = "@prefix ex: <http://ex.org/> .
.decl link(x, m, y)
.decl quad(x, m, c, y)
.decl lx(x)
.decl lm(m)
.decl lxy(x, y)
.decl qxc(x, c)
.decl qmy(m, y)
link(?x, ?m, ?y) :- (?x ex:p ?m), (?m ex:q ?y).
quad(?x, ?m, ?c, ?y) :- link(?x, ?m, ?y), (?m ex:c ?c).
lx(?x) :- link(?x, ?a, ?b).
lm(?m) :- link(?a, ?m, ?b).
lxy(?x, ?y) :- link(?x, ?a, ?y).
qxc(?x, ?c) :- quad(?x, ?a, ?c, ?b).
qmy(?m, ?y) :- quad(?a, ?m, ?b, ?y).
(?x ex:hop ?y) :- link(?x, ?w1, ?y).
(?x ex:start ex:yes) :- link(?x, ?w1, ?w2).
(?y ex:end ex:yes) :- link(?w1, ?w2, ?y).
(?m ex:mid ?c) :- quad(?w1, ?m, ?c, ?w2).
(?x ex:ends ?y) :- quad(?x, ?w1, ?w2, ?y).
(?x ex:lonely ex:yes) :- (?x rdf:type ex:T), not lx(?x).
(?x ex:noMid ex:yes) :- (?x rdf:type ex:T), not lm(?x).
(?x ex:noEnd ?z) :- (?x rdf:type ex:T), (?z rdf:type ex:T), not lxy(?x, ?z).
(?x ex:noC ?c) :- (?x rdf:type ex:T), (?c rdf:type ex:C), not qxc(?x, ?c).
(?x ex:noTail ?y) :- (?x rdf:type ex:T), (?y rdf:type ex:T), not qmy(?x, ?y).
";

const WILD_DATA: &str = "ex:a ex:p ex:b . ex:b ex:q ex:c . ex:b ex:q ex:d .
ex:c ex:p ex:d . ex:d ex:q ex:a . ex:b ex:c ex:k1 . ex:d ex:c ex:k2 . ex:d ex:c ex:k1 .
ex:a a ex:T . ex:b a ex:T . ex:c a ex:T . ex:d a ex:T . ex:e a ex:T .
ex:k1 a ex:C . ex:k2 a ex:C . ex:k3 a ex:C .";

#[test]
fn wildcards_in_later_columns() {
    let full = |text: &str, ttl: &str| {
        let s = store(ttl);
        let r = reason(&s, &rules(text), None, None);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        inferred(&s)
    };
    let got = full(WILD, WILD_DATA);
    assert_eq!(got, full(NAMED, WILD_DATA));
    // a check of the reference itself on a few facts
    let has = |s: &str, p: &str, o: &str| got.contains(&format!("<{EX}{s}> <{EX}{p}> <{EX}{o}>"));
    assert!(has("a", "hop", "c") && has("a", "hop", "d") && has("c", "hop", "a"));
    assert!(has("e", "lonely", "yes") && !has("a", "lonely", "yes"));
    assert!(has("a", "noMid", "yes") && !has("b", "noMid", "yes"));
    assert!(has("a", "noEnd", "a") && !has("a", "noEnd", "c"));
    assert!(has("a", "noC", "k3") && !has("a", "noC", "k1") && !has("c", "noC", "k2"));
    assert!(has("b", "noTail", "a") && !has("b", "noTail", "c") && !has("d", "noTail", "a"));
    assert!(has("d", "mid", "k2") && has("b", "mid", "k1"));
    assert!(has("a", "ends", "c") && has("c", "ends", "a") && !has("a", "ends", "a"));
    // explanations through wildcard atoms, positive and negated
    let es = store(WILD_DATA);
    reason(&es, &rules(WILD), None, None);
    for (s, p, o) in [
        ("a", "hop", "c"),
        ("d", "mid", "k2"),
        ("a", "ends", "d"),
        ("e", "lonely", "yes"),
        ("b", "noTail", "a"),
    ] {
        let d = tree(why(&es, &rules(WILD), [ex(s), ex(p), ex(o)]));
        assert!(d.rule.is_some(), "{s} {p} {o}: {d:?}");
    }
    // query time, for a bound subject, a bound object and a free pattern of each property
    let reasoner = QueryReasoner::new(rules(WILD), &Extras::default(), Inputs::default()).unwrap();
    let s = store(WILD_DATA);
    let m = store(WILD_DATA);
    reason(&m, &rules(WILD), None, None);
    let mat = QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    for p in [
        "hop", "start", "end", "mid", "ends", "lonely", "noMid", "noEnd", "noC", "noTail",
    ] {
        for q in [
            format!("SELECT ?x ?y WHERE {{ ?x ex:{p} ?y }}"),
            format!("SELECT ?y WHERE {{ ex:a ex:{p} ?y }}"),
            format!("SELECT ?y WHERE {{ ex:b ex:{p} ?y }}"),
            format!("SELECT ?x WHERE {{ ?x ex:{p} ex:a }}"),
            format!("SELECT ?x WHERE {{ ?x ex:{p} ex:k3 }}"),
            format!("SELECT ?x WHERE {{ ?x ex:{p} ex:yes }}"),
        ] {
            let at_query = rows(&query(s.snapshot(), &q, &demand(&reasoner)).unwrap());
            let want = rows(&query(m.snapshot(), &q, &mat).unwrap());
            assert_eq!(at_query, want, "{q}");
        }
    }
    // updates of the positive part, kept and from the store, equal full runs
    let positive: String = WILD
        .lines()
        .filter(|l| !l.contains(" not "))
        .map(|l| format!("{l}\n"))
        .collect();
    for kept in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let s = if kept {
            store(WILD_DATA)
        } else {
            let s = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
            s.load(&[Source::from_bytes(
                format!("{PREFIXES}{WILD_DATA}").into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
            s
        };
        let cache = Cache::default();
        let cache = kept.then_some(&cache);
        let p = rules(&positive);
        let since = commit(&reason(&s, &p, None, cache));
        change(
            &s,
            &[t("e", "p", "b"), t("b", "c", "k3")],
            &[t("b", "q", "c"), t("d", "c", "k2")],
        );
        let r = reason(&s, &p, Some(since), cache);
        assert_eq!(
            r.method,
            Method::Incremental,
            "kept {kept}: {:?}",
            r.fallback
        );
        let mut ttl = WILD_DATA
            .replace("ex:b ex:q ex:c . ", "")
            .replace("ex:d ex:c ex:k2 . ", "");
        ttl.push_str(" ex:e ex:p ex:b . ex:b ex:c ex:k3 .");
        assert_ne!(ttl, WILD_DATA);
        assert_eq!(inferred(&s), full(&positive, &ttl), "kept {kept}");
    }
}

/// A rule program that includes the OWL rule set, under any of its names, is refused on
/// every path, with and without `not`, and the include alone still runs. A program with
/// `<rdfs>` runs.
#[test]
fn programs_refuse_the_owl_include() {
    let s = store("ex:a ex:p ex:b . ex:C rdfs:subClassOf ex:D . ex:a a ex:C . ex:t a ex:T .");
    let body = ".decl r(x)\nr(?x) :- (?x ex:p ?y).";
    for (set, head) in [
        ("owl-rl", "(?x rdf:type ex:B) :- r(?x)."),
        (
            "owl-rl",
            "(?x rdf:type ex:B) :- (?x rdf:type ex:T), not r(?x).",
        ),
        ("OWLMicro", "(?x rdf:type ex:B) :- r(?x)."),
        (
            "owl",
            "(?x rdf:type ex:B) :- (?x rdf:type ex:T), not (?x ex:q ex:yes).",
        ),
    ] {
        let text = format!("@prefix ex: <http://ex.org/> .\n@include <{set}> .\n{body}\n{head}\n");
        let p = rules(&text);
        let e = materialize_incremental(
            &s,
            &p,
            &Extras::default(),
            Incremental::default(),
            &ReasonOptions::default(),
        )
        .unwrap_err();
        let lower = set.to_ascii_lowercase();
        let want =
            format!("a rule program, with relation atoms or 'not', cannot include <{lower}>");
        assert!(format!("{e:#}").contains(&want), "{set}: {e:#}");
        let e = QueryReasoner::new(p.clone(), &Extras::default(), Inputs::default())
            .err()
            .expect("refused at query time");
        assert!(format!("{e:#}").contains(&want), "{set}: {e:#}");
        let snap = s.snapshot();
        let e = explain(
            &ExplainInput {
                snap,
                profile: &p,
                extras: &Extras::default(),
                inputs: &[sparkles_core::id::Id::DEFAULT_GRAPH],
                inferred: None,
            },
            &[
                ex("a"),
                Term::NamedNode(oxrdf::vocab::rdf::TYPE.into_owned()),
                ex("B"),
            ],
            &ExplainOptions::default(),
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains(&want), "{set}: {e:#}");
    }
    let jena = "@prefix ex: <http://ex.org/> .\n@include <owl-rl> .\n[b: (?x ex:p ?y) -> (?x rdf:type ex:B)]\n";
    reason(&s, &rules(jena), None, None);
    let text = format!(
        "@prefix ex: <http://ex.org/> .\n@include <rdfs> .\n{body}\n(?x rdf:type ex:C) :- r(?x).\n"
    );
    let s = store("ex:a ex:p ex:b . ex:C rdfs:subClassOf ex:D .");
    let r = reason(&s, &rules(&text), None, None);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert!(inferred(&s).contains(&format!(
        "<{EX}a> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <{EX}D>"
    )));
    // with `not`, rdfs's rules over every predicate read the negating rule's own facts,
    // so the program does not stratify
    let text = format!(
        "@prefix ex: <http://ex.org/> .\n@include <rdfs> .\n{body}\n(?x rdf:type ex:B) :- (?x rdf:type ex:T), not r(?x).\n"
    );
    let e = materialize_incremental(
        &s,
        &rules(&text),
        &Extras::default(),
        Incremental::default(),
        &ReasonOptions::default(),
    )
    .unwrap_err();
    assert!(format!("{e:#}").contains("not stratified"), "{e:#}");
    // a negated relation that reads no triple stratifies beside rdfs
    let text = "@include <rdfs> .
.decl r(x)
[seed: -> r(<urn:a>)]
[out: not r(<urn:b>) -> (<urn:b> <urn:ok> <urn:yes>)]
";
    let s = store("ex:a ex:p ex:b .");
    let r = reason(&s, &rules(text), None, None);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert!(inferred(&s).contains("<urn:b> <urn:ok> <urn:yes>"));
}

/// The chain program of the reasoning guide, as the guide writes it.
#[test]
fn the_guides_chain_program() {
    let text = "@prefix ex: <http://ex.org/> .
.decl chain(x, h, rest, y)
chain(?x, ?h, ?r, ?y) :- (?h owl:propertyChainAxiom ?l), (?l rdf:first ?p), (?l rdf:rest ?r), (?x ?p ?y).
chain(?x, ?h, ?r2, ?z) :- chain(?x, ?h, ?r, ?y), (?r rdf:first ?p), (?r rdf:rest ?r2), (?y ?p ?z).
(?x ?h ?y) :- chain(?x, ?h, rdf:nil, ?y).
";
    let lengths = [2, 3, 5];
    let data: String = lengths.iter().map(|&n| chain_data(n)).collect();
    let s = store(&data);
    let r = reason(&s, &rules(text), None, None);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let got = inferred(&s);
    for n in lengths {
        assert_eq!(
            with_pred(&got, &format!("<{EX}h{n}>")),
            chain_facts(n),
            "length {n}"
        );
    }
}

/// Why-not through a rule program: the chain's missing last step is the hypothesis, and
/// the candidate is the rule of the chain's end.
#[test]
fn why_not_through_a_relation() {
    let data = chain_data(3).replace("ex:a3_2 ex:c3_3 ex:a3_3 .\n", "");
    let s = store(&data);
    let p = rules(CHAINS_AND_KEYS);
    let qr = QueryReasoner::new(p, &Extras::default(), Inputs::default()).unwrap();
    let w = why_not(
        &DemandInput {
            reasoner: &qr,
            snap: s.snapshot(),
            readable: None,
        },
        &[ex("a3_0"), ex("h3"), ex("a3_3")],
        &WhyNotOptions::default(),
    )
    .unwrap_or_else(|e| panic!("{e:#}"));
    let WhyNot::NotEntailed {
        rules, hypotheses, ..
    } = w
    else {
        panic!("entailed: {w:?}");
    };
    assert!(
        rules.iter().any(|c| c.rule.name == "chain-end"),
        "{rules:?}"
    );
    let want = vec![[ex("a3_2"), ex("c3_3"), ex("a3_3")]];
    assert!(
        hypotheses.iter().any(|h| h.missing == want),
        "{:?}",
        hypotheses.iter().map(|h| &h.missing).collect::<Vec<_>>()
    );
}

/// A default geometry is explained through a rule program, over the materialized closure
/// and on demand.
#[test]
fn default_geometries_through_a_program() {
    let geo = "http://www.opengis.net/ont/geosparql#";
    let s = store(&format!("<{EX}f> <{geo}hasGeometry> <{EX}g> ."));
    let extras = Extras {
        geo_default_geometry: true,
        ..Default::default()
    };
    let p = rules(CHAINS_AND_KEYS);
    materialize_incremental(
        &s,
        &p,
        &extras,
        Incremental::default(),
        &ReasonOptions::default(),
    )
    .unwrap();
    let t = [
        ex("f"),
        Term::NamedNode(NamedNode::new_unchecked(format!("{geo}hasDefaultGeometry"))),
        ex("g"),
    ];
    let snap = s.snapshot();
    let inferred = snap.lookup_iri(INFERRED_GRAPH);
    let e = explain(
        &ExplainInput {
            snap: snap.clone(),
            profile: &p,
            extras: &extras,
            inputs: &[sparkles_core::id::Id::DEFAULT_GRAPH],
            inferred,
        },
        &t,
        &ExplainOptions::default(),
    )
    .unwrap_or_else(|e| panic!("{e:#}"));
    assert_eq!(tree(e).rule.unwrap().name, "geo-default-geometry");
    let qr = QueryReasoner::new(p.clone(), &extras, Inputs::default()).unwrap();
    let e = explain_demand(
        &DemandInput {
            reasoner: &qr,
            snap,
            readable: None,
        },
        &t,
        &ExplainOptions::default(),
    )
    .unwrap_or_else(|e| panic!("{e:#}"));
    assert_eq!(tree(e).rule.unwrap().name, "geo-default-geometry");
}

// ==================================================== Existential Chase Tests ====

/// Query `(s, p, o)` triples from `INFERRED_GRAPH` as structured `Triple`s.
fn inferred_triples(s: &Store) -> Vec<Triple> {
    let q = format!("SELECT ?s ?p ?o WHERE {{ GRAPH <{INFERRED_GRAPH}> {{ ?s ?p ?o }} }}");
    let res = query(s.snapshot(), &q, &QueryOptions::default()).unwrap();
    res.rows()
        .unwrap()
        .iter()
        .map(|row| {
            let s = match row.values()[0].clone().unwrap() {
                Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
                Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
                other => panic!("unexpected subject: {other:?}"),
            };
            let Term::NamedNode(p) = row.values()[1].clone().unwrap() else {
                panic!("unexpected predicate");
            };
            let o = row.values()[2].clone().unwrap();
            Triple::new(s, p, o)
        })
        .collect()
}

/// Triple-only existential Datalog rules (both `?a` and `!a` spellings) materialize and
/// survive `rules_text` printing and reparsing without falling back to the Jena compiler.
#[test]
fn triple_only_existential_and_round_trip() {
    let data = "ex:alice a ex:Student . ex:bob a ex:Student .";
    for text in [
        "@prefix ex: <http://ex.org/> .\n(?s ex:hasAdvisor ?a) :- (?s rdf:type ex:Student).\n",
        "@prefix ex: <http://ex.org/> .\n(?s ex:hasAdvisor !a) :- (?s rdf:type ex:Student).\n",
        "@prefix ex: <http://ex.org/> .\n[adv: (?s rdf:type ex:Student) -> (?s ex:hasAdvisor !a)]\n",
    ] {
        // Direct run and printed/reparsed round-trip must both materialize 2 triples.
        let parsed = parse_rules(text).unwrap();
        let reparsed_text = rules_text(&parsed);
        for program_text in [text.to_string(), reparsed_text] {
            let s = store(data);
            let r = reason(&s, &rules(&program_text), None, None);
            assert!(r.warnings.is_empty(), "{program_text}: {:?}", r.warnings);
            assert_eq!(r.inferred, 2, "{program_text}");
            let ts = inferred_triples(&s);
            assert_eq!(ts.len(), 2);
            assert!(ts.iter().all(|tr| matches!(tr.object, Term::BlankNode(_))));
            assert_ne!(ts[0].object, ts[1].object);
        }
    }
}

/// Conjunctive head sharing an existential variable: two SEPARATE partial witnesses
/// (`alice hasAdvisor bob` and `carol a Advisor`) must NOT suppress firing! The rule must
/// fire and emit ONE shared blank node satisfying BOTH head atoms simultaneously.
#[test]
fn conjunctive_heads_partial_witnesses_do_not_suppress_firing() {
    let text = "@prefix ex: <http://ex.org/> .
(?s ex:hasAdvisor ?a), (?a rdf:type ex:Advisor) :- (?s rdf:type ex:Student).
";
    // alice has bob as advisor (bob is NOT an Advisor), and carol IS an Advisor (not alice's).
    // dave already has a SINGLE joint witness (eve is both dave's advisor and an Advisor).
    let s = store(
        "ex:alice a ex:Student ; ex:hasAdvisor ex:bob .
         ex:carol a ex:Advisor .
         ex:dave a ex:Student ; ex:hasAdvisor ex:eve .
         ex:eve a ex:Advisor .",
    );
    let r = reason(&s, &rules(text), None, None);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let ts = inferred_triples(&s);
    // Only alice fires, producing 2 triples sharing one blank node; dave is suppressed!
    assert_eq!(ts.len(), 2, "{ts:?}");
    let adv_triple = ts
        .iter()
        .find(|tr| tr.predicate == iri("hasAdvisor"))
        .expect("hasAdvisor triple");
    let type_triple = ts
        .iter()
        .find(|tr| tr.predicate == oxrdf::vocab::rdf::TYPE)
        .expect("rdf:type triple");
    assert_eq!(
        adv_triple.subject,
        oxrdf::NamedOrBlankNode::NamedNode(iri("alice"))
    );
    let Term::BlankNode(b) = &adv_triple.object else {
        panic!("expected blank node advisor, got {:?}", adv_triple.object);
    };
    assert_eq!(
        type_triple.subject,
        oxrdf::NamedOrBlankNode::BlankNode(b.clone()),
        "both head atoms must share the same invented blank node"
    );
    assert_eq!(type_triple.object, ex("Advisor"));
}

/// Witness suppression works uniformly for:
/// 1. asserted base facts,
/// 2. facts derived by Datalog rules in the same stratum (Datalog-first), and
/// 3. facts emitted by an earlier existential rule in program order.
#[test]
fn witness_suppression_from_asserted_datalog_and_earlier_rule() {
    let text = "@prefix ex: <http://ex.org/> .
# Datalog rule derives advisor + type for ex:bob before existential rules run
(?s ex:hasAdvisor ?p) :- (?s ex:mentor ?p).
(?p rdf:type ex:Advisor) :- (?s ex:mentor ?p).
# Earlier existential rule gives ex:carol an advisor + type (plus a phdAdv tag)
(?s ex:hasAdvisor ?a), (?a rdf:type ex:Advisor), (?s ex:phdAdv ?a) :- (?s rdf:type ex:PhDStudent).
# Later existential rule over all Students must be suppressed for alice (asserted),
# bob (Datalog-derived), and carol (earlier existential rule), firing ONLY for dave.
(?s ex:hasAdvisor ?a), (?a rdf:type ex:Advisor) :- (?s rdf:type ex:Student).
";
    let s = store(
        "ex:alice a ex:Student ; ex:hasAdvisor ex:prof1 . ex:prof1 a ex:Advisor .
         ex:bob a ex:Student ; ex:mentor ex:prof2 .
         ex:carol a ex:Student , ex:PhDStudent .
         ex:dave a ex:Student .",
    );
    let r = reason(&s, &rules(text), None, None);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let ts = inferred_triples(&s);
    // alice: 0 inferred triples (asserted witness suppressed the rule)
    // bob: 2 inferred triples from Datalog (prof2 + Advisor), NO blank-node advisor
    // carol: 3 inferred triples from earlier PhDStudent rule (hasAdvisor + Advisor + phdAdv),
    //        NOT a second advisor from the Student rule
    // dave: 2 inferred triples from Student rule (hasAdvisor + Advisor)
    assert_eq!(ts.len(), 7, "{ts:?}");
    let adv_for = |name: &str| -> Vec<&Term> {
        ts.iter()
            .filter(|tr| {
                tr.subject == oxrdf::NamedOrBlankNode::NamedNode(iri(name))
                    && tr.predicate == iri("hasAdvisor")
            })
            .map(|tr| &tr.object)
            .collect()
    };
    assert!(adv_for("alice").is_empty(), "alice must be suppressed");
    assert_eq!(adv_for("bob"), vec![&ex("prof2")]);
    assert_eq!(adv_for("carol").len(), 1, "carol must get only one advisor");
    assert_eq!(adv_for("dave").len(), 1, "dave must get one advisor");
    assert!(matches!(adv_for("carol")[0], Term::BlankNode(_)));
    assert!(matches!(adv_for("dave")[0], Term::BlankNode(_)));
    assert_ne!(adv_for("carol")[0], adv_for("dave")[0]);
}

/// Repeated frontier variables AND repeated existential variables (`pair(?x, ?e, ?e)`):
/// a fact with two distinct values `pair(a, u, v)` (`u != v`) must NOT satisfy a repeated
/// existential `?e`, while `pair(b, u, u)` DOES satisfy it.
#[test]
fn repeated_variables_frontier_and_existential() {
    let text = "@prefix ex: <http://ex.org/> .
.decl pair(x, a, b)
pair(?x, ?u, ?v) :- (?x ex:left ?u), (?x ex:right ?v).
pair(?x, ?e, ?e), (?x ex:same ?x), (?x ex:witness ?e) :- (?x rdf:type ex:Item).
";
    let s = store(
        "ex:a a ex:Item ; ex:left ex:u ; ex:right ex:v .
         ex:b a ex:Item ; ex:left ex:w ; ex:right ex:w ; ex:same ex:b ; ex:witness ex:w .",
    );
    let r = reason(&s, &rules(text), None, None);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let ts = inferred_triples(&s);
    // `ex:b` is completely satisfied (pair(b, w, w), (b same b), (b witness w));
    // `ex:a` has pair(a, u, v) with u != v so it MUST fire, adding (a same a) and (a witness _:n).
    assert_eq!(ts.len(), 2, "{ts:?}");
    assert!(ts.iter().any(
        |tr| tr.subject == oxrdf::NamedOrBlankNode::NamedNode(iri("a"))
            && tr.predicate == iri("same")
            && tr.object == ex("a")
    ));
    assert!(ts.iter().any(
        |tr| tr.subject == oxrdf::NamedOrBlankNode::NamedNode(iri("a"))
            && tr.predicate == iri("witness")
            && matches!(tr.object, Term::BlankNode(_))
    ));
}

/// Empty frontier TGDs: multiple body triggers collapse to one existential firing, an
/// asserted witness suppresses firing, and zero-body existential axioms fire once.
#[test]
fn empty_frontier_and_axiom_tgd() {
    let text = "@prefix ex: <http://ex.org/> .
(?a ex:linked ?b) :- (?x rdf:type ex:Trigger).
(?c rdf:type ex:Root) :- .
";
    // Three triggers -> empty frontier fires ONCE for `ex:linked` and ONCE for `ex:Root`.
    let s = store("ex:t1 a ex:Trigger . ex:t2 a ex:Trigger . ex:t3 a ex:Trigger .");
    let r = reason(&s, &rules(text), None, None);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let ts = inferred_triples(&s);
    assert_eq!(ts.len(), 2, "{ts:?}");
    assert_eq!(
        ts.iter().filter(|tr| tr.predicate == iri("linked")).count(),
        1
    );
    assert_eq!(
        ts.iter()
            .filter(|tr| tr.predicate == oxrdf::vocab::rdf::TYPE && tr.object == ex("Root"))
            .count(),
        1
    );

    // When both heads already have asserted witnesses, neither rule fires.
    let s2 = store(
        "ex:t1 a ex:Trigger . ex:t2 a ex:Trigger .
         ex:u ex:linked ex:v .
         ex:existingRoot a ex:Root .",
    );
    let r2 = reason(&s2, &rules(text), None, None);
    assert_eq!(r2.inferred, 0);
}

/// Duplicate body matches projecting onto the same frontier tuple emit only ONE invented
/// null per frontier tuple in both Restricted and SemiOblivious modes.
#[test]
fn duplicate_body_matches_single_null_per_frontier() {
    let text = "@prefix ex: <http://ex.org/> .
(?s ex:hasAdvisor ?a) :- (?s ex:enrolled ?c).
";
    let data = "ex:alice ex:enrolled ex:c1 , ex:c2 , ex:c3 , ex:c4 , ex:c5 .
                ex:bob ex:enrolled ex:c1 , ex:c2 .";
    for mode in [ChaseMode::Restricted, ChaseMode::SemiOblivious] {
        let s = store(data);
        let opts = ReasonOptions {
            chase_mode: mode,
            ..Default::default()
        };
        let r = reason_with(&s, &rules(text), None, None, &opts);
        assert!(r.warnings.is_empty(), "{mode:?}: {:?}", r.warnings);
        assert_eq!(
            r.inferred, 2,
            "{mode:?}: 5+2 body matches over 2 students must yield 2 advisors"
        );
    }
}

/// Zero-arity relations participate in existential bodies and heads cleanly.
#[test]
fn zero_arity_relations_with_existentials() {
    let text = "@prefix ex: <http://ex.org/> .
.decl hasStudent()
.decl seeded()
hasStudent() :- (?s rdf:type ex:Student).
seeded(), (?x rdf:type ex:Cohort) :- hasStudent().
(?x ex:active ex:yes) :- seeded(), (?x rdf:type ex:Cohort).
";
    let s = store("ex:alice a ex:Student . ex:bob a ex:Student .");
    let r = reason(&s, &rules(text), None, None);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let ts = inferred_triples(&s);
    assert_eq!(ts.len(), 2, "{ts:?}");
    let cohort = ts
        .iter()
        .find(|tr| tr.predicate == oxrdf::vocab::rdf::TYPE && tr.object == ex("Cohort"))
        .expect("Cohort triple");
    let active = ts
        .iter()
        .find(|tr| tr.predicate == iri("active"))
        .expect("active triple");
    assert_eq!(cohort.subject, active.subject);
}

/// Existential rules stratify cleanly with lower-stratum negation AND feed higher-stratum
/// negation once their stratum completes.
#[test]
fn existential_with_lower_stratum_negation() {
    let text = "@prefix ex: <http://ex.org/> .
.decl exempt(s)
.decl advised(s)
# Stratum 0
exempt(?s) :- (?s ex:status ex:Graduated).
# Stratum 1: existential rule negating Stratum 0
(?s ex:hasAdvisor ?a) :- (?s rdf:type ex:Student), not exempt(?s).
advised(?s) :- (?s ex:hasAdvisor ?a).
# Stratum 2: negating relation derived from Stratum 1's existential output
(?s ex:needsFollowup ex:no) :- (?s rdf:type ex:Student), not advised(?s).
";
    let s = store(
        "ex:alice a ex:Student .
         ex:bob a ex:Student ; ex:status ex:Graduated .",
    );
    let r = reason(&s, &rules(text), None, None);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let ts = inferred_triples(&s);
    // alice gets an advisor; bob is exempt so gets no advisor and instead gets needsFollowup=no.
    assert_eq!(ts.len(), 2, "{ts:?}");
    assert!(ts.iter().any(
        |tr| tr.subject == oxrdf::NamedOrBlankNode::NamedNode(iri("alice"))
            && tr.predicate == iri("hasAdvisor")
            && matches!(tr.object, Term::BlankNode(_))
    ));
    assert!(ts.iter().any(
        |tr| tr.subject == oxrdf::NamedOrBlankNode::NamedNode(iri("bob"))
            && tr.predicate == iri("needsFollowup")
            && tr.object == ex("no")
    ));
}

/// Restricted chase suppresses triggers already satisfied by asserted or derived facts,
/// whereas Semi-Oblivious chase fires for every distinct `(rule_id, frontier_tuple)`
/// without the witness probe, producing strictly more facts on partially-witnessed data.
#[test]
fn restricted_vs_semi_oblivious_differing_fact_counts() {
    let text = "@prefix ex: <http://ex.org/> .
(?s ex:hasAdvisor ?a), (?a rdf:type ex:Advisor) :- (?s rdf:type ex:Student).
";
    // alice already has a complete witness; bob does not.
    let data = "ex:alice a ex:Student ; ex:hasAdvisor ex:prof . ex:prof a ex:Advisor .
                ex:bob a ex:Student .";
    let s_rest = store(data);
    let r_rest = reason_with(
        &s_rest,
        &rules(text),
        None,
        None,
        &ReasonOptions {
            chase_mode: ChaseMode::Restricted,
            ..Default::default()
        },
    );
    let s_so = store(data);
    let r_so = reason_with(
        &s_so,
        &rules(text),
        None,
        None,
        &ReasonOptions {
            chase_mode: ChaseMode::SemiOblivious,
            ..Default::default()
        },
    );
    // Restricted fires only for bob (2 triples); Semi-Oblivious fires for both alice & bob (4 triples).
    assert_eq!(r_rest.inferred, 2);
    assert_eq!(r_so.inferred, 4);
    assert!(r_so.inferred > r_rest.inferred);
}

/// Multi-thread determinism across 1, 4, and 16 threads in both Restricted and
/// SemiOblivious modes: identical inferred triples (exact blank node labels from `infer`
/// and identical materialized graphs).
#[test]
fn existential_chase_determinism_across_1_4_16_threads() {
    let mut ttl = String::new();
    for i in 0..160 {
        ttl.push_str(&format!(
            "ex:s{i} a ex:Student ; ex:dept ex:d{} .\n",
            i % 13
        ));
        if i % 5 == 0 {
            ttl.push_str(&format!(
                "ex:s{i} ex:hasAdvisor ex:prof{i} . ex:prof{i} a ex:Advisor .\n"
            ));
        }
    }
    let text = "@prefix ex: <http://ex.org/> .
.decl assign(s, d, a)
assign(?s, ?d, ?a), (?s ex:hasAdvisor ?a), (?a rdf:type ex:Advisor) :- (?s rdf:type ex:Student), (?s ex:dept ?d).
(?a ex:inDept ?d) :- assign(?s, ?d, ?a).
";
    let p = rules(text);
    for mode in [ChaseMode::Restricted, ChaseMode::SemiOblivious] {
        let mut baseline: Option<Vec<String>> = None;
        for threads in [1usize, 4, 16] {
            let s = store(&ttl);
            let opts = ReasonOptions {
                threads: Some(threads),
                chase_mode: mode,
                ..Default::default()
            };
            let (triples, rep) = infer(s.snapshot(), &p, &opts).unwrap();
            assert!(
                rep.warnings.is_empty(),
                "{mode:?} t={threads}: {:?}",
                rep.warnings
            );
            let mut rendered: Vec<String> = triples.iter().map(ToString::to_string).collect();
            rendered.sort();
            match &baseline {
                None => baseline = Some(rendered),
                Some(want) => {
                    assert_eq!(
                        &rendered, want,
                        "non-deterministic output for {mode:?} at threads={threads}"
                    );
                }
            }
        }
    }
}

/// Exact `max_inferred` boundary (succeeds at exact count, refuses at exact - 1 without
/// mutating the store), tight `max_memory` budget refusal, and cancellation polling during
/// a long unsuccessful witness probe.
#[test]
fn existential_exact_fact_limit_budget_and_cancellation() {
    let text = "@prefix ex: <http://ex.org/> .
(?s ex:hasAdvisor ?a), (?a rdf:type ex:Advisor) :- (?s rdf:type ex:Student).
";
    // 3 students * 2 triples = 6 triples exact.
    let data = "ex:s1 a ex:Student . ex:s2 a ex:Student . ex:s3 a ex:Student .";

    // Exact boundary succeeds.
    let s_ok = store(data);
    let r_ok = reason_with(
        &s_ok,
        &rules(text),
        None,
        None,
        &ReasonOptions {
            max_inferred: 6,
            ..Default::default()
        },
    );
    assert_eq!(r_ok.inferred, 6);

    // One below exact boundary fails with InferredLimitExceeded and changes nothing.
    let s_fail = store(data);
    let err = materialize_incremental(
        &s_fail,
        &rules(text),
        &Extras::default(),
        Incremental::default(),
        &ReasonOptions {
            max_inferred: 5,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        err.is::<InferredLimitExceeded>(),
        "expected InferredLimitExceeded, got {err:#}"
    );
    assert!(
        inferred(&s_fail).is_empty(),
        "failed run must not write inferred triples"
    );

    // Tight memory budget fails cleanly with MemoryLimitExceeded.
    let mut many = String::new();
    for i in 0..400 {
        many.push_str(&format!("ex:s{i} a ex:Student .\n"));
    }
    let s_mem = store(&many);
    let err = materialize_incremental(
        &s_mem,
        &rules(text),
        &Extras::default(),
        Incremental::default(),
        &ReasonOptions {
            max_memory: Some(16 * 1024),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        err.is::<MemoryLimitExceeded>() || format!("{err:#}").contains("memory"),
        "expected memory refusal, got {err:#}"
    );

    // Cancellation during a long unsuccessful witness probe stops promptly!
    // Build a dense 40-node bipartite graph for `e1` and `e2` with NO completing `e3` edge,
    // so a 3-hop conjunctive witness probe explores 40 * 40 * 40 = 64,000+ steps per trigger.
    let mut probe_data = String::from("ex:root a ex:Start .\n");
    for i in 0..45 {
        probe_data.push_str(&format!("ex:root ex:e1 ex:a{i} .\n"));
        for j in 0..45 {
            probe_data.push_str(&format!("ex:a{i} ex:e2 ex:b{j} .\n"));
            probe_data.push_str(&format!("ex:b{j} ex:e3 ex:c{i} .\n"));
        }
    }
    let probe_rules = "@prefix ex: <http://ex.org/> .
(?x ex:e1 ?u), (?u ex:e2 ?v), (?v ex:e3 ?w), (?w ex:goal ex:never) :- (?x rdf:type ex:Start).
";
    let s_cancel = store(&probe_data);
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(5));
        cancel_bg.store(true, Ordering::Relaxed);
    });
    let err = infer(
        s_cancel.snapshot(),
        &rules(probe_rules),
        &ReasonOptions {
            cancel: Some(cancel),
            threads: Some(1),
            ..Default::default()
        },
    )
    .unwrap_err();
    stopper.join().unwrap();
    assert!(
        format!("{err:#}").contains("cancelled"),
        "expected cancellation error, got {err:#}"
    );
}

/// Deleting an asserted witness and rerunning `materialize_incremental` falls back to full
/// re-derivation and synthesizes a replacement blank-node witness.
#[test]
fn deletion_of_asserted_witness_triggers_replacement_on_rerun() {
    let text = "@prefix ex: <http://ex.org/> .
(?s ex:hasAdvisor ?a), (?a rdf:type ex:Advisor) :- (?s rdf:type ex:Student).
";
    let s = store(
        "ex:alice a ex:Student ; ex:hasAdvisor ex:prof .
         ex:prof a ex:Advisor .",
    );
    let p = rules(text);
    // Run 1: asserted witness suppresses firing.
    let r1 = reason(&s, &p, None, None);
    assert_eq!(r1.inferred, 0);
    let c1 = commit(&r1);

    // Delete the asserted witness link `(ex:alice ex:hasAdvisor ex:prof)`.
    change(&s, &[], &[t("alice", "hasAdvisor", "prof")]);

    // Run 2: incremental request falls back to Full and creates a replacement blank node!
    let r2 = reason(&s, &p, Some(c1), None);
    assert_eq!(r2.method, Method::Full);
    assert_eq!(r2.inferred, 2);
    let ts = inferred_triples(&s);
    let adv = ts
        .iter()
        .find(|tr| tr.predicate == iri("hasAdvisor"))
        .expect("replacement advisor");
    assert_eq!(
        adv.subject,
        oxrdf::NamedOrBlankNode::NamedNode(iri("alice"))
    );
    assert!(matches!(adv.object, Term::BlankNode(_)));
}

/// Characterization test: existing Jena blank-node facilities (`makeSkolem`, `makeInstance`,
/// `makeTemp`, `_:label` rule blank constants) and unbound-head Jena bracket rules keep
/// their exact behavior unchanged.
#[test]
fn jena_blank_node_compatibility_characterization() {
    // 1. makeSkolem & makeInstance produce the SAME blank node for the same arguments.
    let skolem_rules = "@prefix ex: <http://ex.org/> .
[sk1: (?x rdf:type ex:A), makeSkolem(?b, ?x) -> (?x ex:s1 ?b)]
[sk2: (?x rdf:type ex:A), makeInstance(?b, ?x) -> (?x ex:s2 ?b)]
";
    let s1 = store("ex:a a ex:A .");
    let r1 = reason(&s1, &rules(skolem_rules), None, None);
    assert!(r1.warnings.is_empty(), "{:?}", r1.warnings);
    let ts1 = inferred_triples(&s1);
    assert_eq!(ts1.len(), 2);
    let o1 = &ts1
        .iter()
        .find(|t| t.predicate == iri("s1"))
        .unwrap()
        .object;
    let o2 = &ts1
        .iter()
        .find(|t| t.predicate == iri("s2"))
        .unwrap()
        .object;
    assert!(matches!(o1, Term::BlankNode(_)));
    assert_eq!(o1, o2, "makeSkolem and makeInstance share Skolem keying");

    // 2. makeTemp produces fresh blank nodes per output variable and per rule, distinct
    //    from makeSkolem and rule blank constants.
    let temp_rules = "@prefix ex: <http://ex.org/> .
[mt1: (?x rdf:type ex:A), makeTemp(?b1, ?b2) -> (?x ex:t1 ?b1), (?x ex:t2 ?b2)]
[mt2: (?x rdf:type ex:A), makeTemp(?b) -> (?x ex:t3 ?b)]
";
    let s2 = store("ex:a a ex:A .");
    let r2 = reason(&s2, &rules(temp_rules), None, None);
    assert!(r2.warnings.is_empty());
    let ts2 = inferred_triples(&s2);
    assert_eq!(ts2.len(), 3);
    let t1 = &ts2
        .iter()
        .find(|t| t.predicate == iri("t1"))
        .unwrap()
        .object;
    let t2 = &ts2
        .iter()
        .find(|t| t.predicate == iri("t2"))
        .unwrap()
        .object;
    let t3 = &ts2
        .iter()
        .find(|t| t.predicate == iri("t3"))
        .unwrap()
        .object;
    assert!(matches!(t1, Term::BlankNode(_)));
    assert!(matches!(t2, Term::BlankNode(_)));
    assert!(matches!(t3, Term::BlankNode(_)));
    assert_ne!(t1, t2);
    assert_ne!(t1, t3);
    assert_ne!(t2, t3);

    // 3. `_:label` rule blank constant reuses the same blank node across all instances.
    let const_rules = "@prefix ex: <http://ex.org/> .
[rb: (?x rdf:type ex:A) -> (?x ex:tag _:shared)]
";
    let s3 = store("ex:a a ex:A . ex:b a ex:A .");
    let r3 = reason(&s3, &rules(const_rules), None, None);
    assert!(r3.warnings.is_empty());
    let ts3 = inferred_triples(&s3);
    assert_eq!(ts3.len(), 2);
    assert!(matches!(ts3[0].object, Term::BlankNode(_)));
    assert_eq!(ts3[0].object, ts3[1].object);

    // 4. Plain Jena bracket rule with unbound head `?z` is skipped with a warning (not chase).
    let jena_unbound = "@prefix ex: <http://ex.org/> .
[ju: (?x ex:p ?y) -> (?x ex:q ?z)]
";
    let s4 = store("ex:a ex:p ex:b .");
    let r4 = reason(&s4, &rules(jena_unbound), None, None);
    assert_eq!(r4.inferred, 0);
    assert!(
        r4.warnings
            .iter()
            .any(|w| w.contains("ju") && w.contains("not bound")),
        "{:?}",
        r4.warnings
    );
}

/// End-to-end ChaseBench TGD scenario parsed via `chasebench::parse_tgds`: conjunctive
/// source-to-target and target TGDs with arity-3 relations and quoted constants, verified
/// in both Restricted and SemiOblivious modes (including non-weakly-acyclic option).
#[test]
fn chasebench_tgd_scenario_end_to_end() {
    let tgds = r#"
        # Source-to-target mapping with conjunctive existential head (arity-3 relation)
        src_patient(P, Name) -> treatment(P, T, "general"), physician(T, Name, Spec) .
        # Target TGD sharing existential across two heads
        physician(T, Name, Spec) -> dept_member(T, D), dept_info(D, Spec) .
    "#;
    let prog = chasebench::parse_tgds(tgds).unwrap();
    let extra = "
        src_patient(?p, ?n) :- (?p rdf:type ex:Patient), (?p ex:name ?n).
        treatment(?p, ?t, ?k) :- (?p ex:treatedBy ?t), (?t ex:kind ?k).
        physician(?t, ?n, ?s) :- (?t ex:handles ?n), (?t ex:spec ?s).
        (?p ex:treatedBy ?t) :- treatment(?p, ?t, ?k).
        (?t ex:inDept ?d) :- dept_member(?t, ?d).
        (?d ex:specialty ?s) :- dept_info(?d, ?s).
    ";
    let rule_text = prog.to_rule_text("@prefix ex: <http://ex.org/> .", extra);

    // p1 already has a full asserted witness for treatment + physician; p2 does not.
    let data = r#"
        ex:p1 a ex:Patient ; ex:name "Alice" ; ex:treatedBy ex:doc1 .
        ex:doc1 ex:kind "general" ; ex:handles "Alice" ; ex:spec "cardio" .
        ex:p2 a ex:Patient ; ex:name "Bob" .
    "#;
    let s_rest = store(data);
    let r_rest = reason(&s_rest, &rules(&rule_text), None, None);
    assert!(r_rest.warnings.is_empty(), "{:?}", r_rest.warnings);
    let ts_rest = inferred_triples(&s_rest);
    // p1: treatment/physician already satisfied -> only fires target TGD for doc1 -> 2 triples (inDept + specialty)
    // p2: fires st-TGD -> treatedBy (1) + fires target TGD -> inDept (1) + specialty (1) => 3 triples
    // Total: 5 inferred triples.
    assert_eq!(ts_rest.len(), 5, "{ts_rest:?}");

    // SemiOblivious fires st-TGD for p1 as well -> strictly more inferred triples.
    let s_so = store(data);
    let r_so = reason_with(
        &s_so,
        &rules(&rule_text),
        None,
        None,
        &ReasonOptions {
            chase_mode: ChaseMode::SemiOblivious,
            ..Default::default()
        },
    );
    assert!(
        r_so.inferred > r_rest.inferred,
        "{} vs {}",
        r_so.inferred,
        r_rest.inferred
    );

    // Non-weakly-acyclic cycle (`Student -> Course -> Student`) that terminates in 1 round
    // under Restricted chase because the student who triggered `Course` immediately serves
    // as the witness for the second rule!
    let cyclic_terminating = "@prefix ex: <http://ex.org/> .
(?s ex:takes ?c), (?c rdf:type ex:Course) :- (?s rdf:type ex:Student).
(?s ex:takes ?c), (?s rdf:type ex:Student) :- (?c rdf:type ex:Course).
";
    let s_cyc = store("ex:alice a ex:Student .");
    // Default (`require_weakly_acyclic: true`) refuses it.
    assert!(
        materialize_incremental(
            &s_cyc,
            &rules(cyclic_terminating),
            &Extras::default(),
            Incremental::default(),
            &ReasonOptions::default(),
        )
        .is_err()
    );
    // With `require_weakly_acyclic: false`, Restricted chase terminates cleanly in 2 triples!
    let r_cyc = reason_with(
        &s_cyc,
        &rules(cyclic_terminating),
        None,
        None,
        &ReasonOptions {
            require_weakly_acyclic: false,
            ..Default::default()
        },
    );
    assert!(r_cyc.warnings.is_empty(), "{:?}", r_cyc.warnings);
    assert_eq!(r_cyc.inferred, 2);
}

/// P0-2 + P1-4 regression: existential rules with `listMapAsObject` / `listMapAsSubject`
/// head actions must replay when `rdf:first`/`rdf:rest` list cells arrive in later rounds
/// in both Restricted and SemiOblivious modes, and weak acyclicity must reject cycles
/// through frontier variables used only in a head action's list argument.
#[test]
fn existential_list_head_action_replays_on_list_delta_and_checks_acyclicity() {
    let text_obj = "@prefix ex: <http://ex.org/> .
[r_chase: (?x ex:hasList ?l) -> (?x ex:witness !w) listMapAsObject(?x, ex:item, ?l)]
[r_build: (?x ex:witness ?w), (?x ex:hasList ?l), (?x ex:lateMember ?m) -> (?l rdf:first ?m) (?l rdf:rest rdf:nil)]
";
    let data_obj = "ex:s1 ex:hasList ex:list1 ; ex:lateMember ex:v1 .";
    for mode in [ChaseMode::Restricted, ChaseMode::SemiOblivious] {
        let s = store(data_obj);
        let rep = reason_with(
            &s,
            &rules(text_obj),
            None,
            None,
            &ReasonOptions {
                chase_mode: mode,
                ..Default::default()
            },
        );
        assert!(rep.warnings.is_empty(), "{mode:?}: {:?}", rep.warnings);
        let ts = inferred_triples(&s);
        assert!(
            ts.iter().any(
                |t| t.subject == oxrdf::NamedOrBlankNode::NamedNode(iri("s1"))
                    && t.predicate == iri("item")
                    && t.object == Term::NamedNode(iri("v1"))
            ),
            "{mode:?}: expected late list member (ex:s1 ex:item ex:v1) in {ts:?}"
        );
    }

    let text_subj = "@prefix ex: <http://ex.org/> .
[r_chase: (?x ex:hasList ?l) -> (?x ex:witness !w) listMapAsSubject(?l, ex:markedBy, ?x)]
[r_build: (?x ex:witness ?w), (?x ex:hasList ?l), (?x ex:lateMember ?m) -> (?l rdf:first ?m) (?l rdf:rest rdf:nil)]
";
    for mode in [ChaseMode::Restricted, ChaseMode::SemiOblivious] {
        let s = store(data_obj);
        let rep = reason_with(
            &s,
            &rules(text_subj),
            None,
            None,
            &ReasonOptions {
                chase_mode: mode,
                ..Default::default()
            },
        );
        assert!(rep.warnings.is_empty(), "{mode:?}: {:?}", rep.warnings);
        let ts = inferred_triples(&s);
        assert!(
            ts.iter().any(
                |t| t.subject == oxrdf::NamedOrBlankNode::NamedNode(iri("v1"))
                    && t.predicate == iri("markedBy")
                    && t.object == Term::NamedNode(iri("s1"))
            ),
            "{mode:?}: expected late list member (ex:v1 ex:markedBy ex:s1) in {ts:?}"
        );
    }

    // P1-4 end-to-end: existential rule whose list-action variable `?l` feeds a cycle
    // through `!e` must be rejected by weak acyclicity.
    let cyclic_list_frontier = "@prefix ex: <http://ex.org/> .
[loop: (?l ex:tag ex:go) -> (!e ex:tag ex:go) listMapAsObject(ex:root, ex:item, ?l)]
";
    let s_cyc = store("ex:l0 ex:tag ex:go .");
    let err = materialize_incremental(
        &s_cyc,
        &rules(cyclic_list_frontier),
        &Extras::default(),
        Incremental::default(),
        &ReasonOptions::default(),
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("weakly acyclic"),
        "expected weak-acyclicity refusal, got {err:#}"
    );
}

/// P0-3 regression: a 512-atom connected conjunctive head probe runs iteratively on an
/// explicit budget-metered stack without overflowing a 2 MiB thread stack, both when a
/// full witness chain exists and when it is absent (plus rejects under a tight budget).
#[test]
fn existential_deep_conjunctive_head_uses_iterative_metered_stack() {
    const DEPTH: usize = 512;

    let handle = std::thread::Builder::new()
        .name("deep-chase-probe".into())
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let mut head_atoms = Vec::with_capacity(DEPTH);
            head_atoms.push("edge(?x, ?e0)".to_string());
            for i in 1..DEPTH {
                head_atoms.push(format!("edge(?e{}, ?e{})", i - 1, i));
            }
            let rule_text = format!(
                "@prefix ex: <http://ex.org/> .\n\
                 .decl edge(a, b)\n\
                 edge(?a, ?b) :- (?a ex:e ?b).\n\
                 {} :- (?x rdf:type ex:Start).\n\
                 (?a ex:out ?b) :- edge(?a, ?b).\n",
                head_atoms.join(", ")
            );
            let parsed = rules(&rule_text);

            // 1. Full 512-edge witness chain already exists -> probe walks all 512 frames
            //    iteratively and fires 0 new triples.
            let mut ttl_full = String::from("ex:n0 a ex:Start .\n");
            for i in 0..DEPTH {
                ttl_full.push_str(&format!("ex:n{i} ex:e ex:n{} .\n", i + 1));
            }
            let s_full = store(&ttl_full);
            let (_triples, rep_full) =
                infer(s_full.snapshot(), &parsed, &ReasonOptions::default()).unwrap();
            assert!(rep_full.warnings.is_empty(), "{:?}", rep_full.warnings);
            // Only the 512 `ex:out` projections of existing edges should be derived (no new nulls).
            assert_eq!(rep_full.inferred, DEPTH as u64);

            // 2. Truncated 511-edge chain -> probe walks 511 frames, backtracks, and fires
            //    the existential rule to derive a fresh 512-edge chain.
            let mut ttl_short = String::from("ex:n0 a ex:Start .\n");
            for i in 0..(DEPTH - 1) {
                ttl_short.push_str(&format!("ex:n{i} ex:e ex:n{} .\n", i + 1));
            }
            let s_short = store(&ttl_short);
            let (_triples, rep_short) =
                infer(s_short.snapshot(), &parsed, &ReasonOptions::default()).unwrap();
            assert!(rep_short.warnings.is_empty(), "{:?}", rep_short.warnings);
            assert_eq!(rep_short.inferred, ((DEPTH - 1) + DEPTH) as u64);

            // 3. Tight memory budget rejects the explicit probe stack cleanly.
            let err = infer(
                s_full.snapshot(),
                &parsed,
                &ReasonOptions {
                    max_memory: Some(128 * 1024),
                    ..Default::default()
                },
            )
            .unwrap_err();
            assert!(
                err.is::<MemoryLimitExceeded>() || format!("{err:#}").contains("memory"),
                "expected memory refusal on deep probe stack, got {err:#}"
            );
        })
        .expect("spawn 2 MiB stack thread");

    handle
        .join()
        .expect("deep witness probe must not overflow 2 MiB stack");
}

/// P1-5 regression: tight memory budget when EVERY frontier already has a witness (so
/// zero triples are emitted) must still pre-admit all parallel witness-check buffers and
/// wide (>4-var) frontier keys before allocating.
#[test]
fn existential_tight_budget_when_all_frontiers_already_have_witnesses() {
    let mut ttl = String::new();
    for i in 0..256 {
        ttl.push_str(&format!(
            "ex:s{i} a ex:S ; ex:k1 ex:a{i} ; ex:k2 ex:b{i} ; ex:k3 ex:c{i} ; ex:k4 ex:d{i} ; ex:w ex:w{i} .\n\
             ex:w{i} ex:m1 ex:a{i} ; ex:m2 ex:b{i} ; ex:m3 ex:c{i} ; ex:m4 ex:d{i} .\n"
        ));
    }
    // 5-variable wide frontier (?s, ?k1, ?k2, ?k3, ?k4) where every frontier already has
    // a complete witness `ex:w{i}` -> 0 triples should be emitted under ample budget, and
    // tight budget must fail cleanly with MemoryLimitExceeded before allocating.
    let text = "@prefix ex: <http://ex.org/> .
(?s ex:w ?w), (?w ex:m1 ?k1), (?w ex:m2 ?k2), (?w ex:m3 ?k3), (?w ex:m4 ?k4)
    :- (?s rdf:type ex:S), (?s ex:k1 ?k1), (?s ex:k2 ?k2), (?s ex:k3 ?k3), (?s ex:k4 ?k4).
";
    let p = rules(text);
    let s = store(&ttl);

    let (triples, rep) = infer(
        s.snapshot(),
        &p,
        &ReasonOptions {
            threads: Some(4),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(rep.warnings.is_empty(), "{:?}", rep.warnings);
    assert!(triples.is_empty(), "all frontiers already had witnesses");

    let err = infer(
        s.snapshot(),
        &p,
        &ReasonOptions {
            threads: Some(4),
            max_memory: Some(12 * 1024),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        err.is::<MemoryLimitExceeded>() || format!("{err:#}").contains("memory"),
        "expected tight-budget memory refusal, got {err:#}"
    );
}

/// P1-7 regression: blank-node frontiers produced by `makeSkolem(?k, ?x)` must be sorted
/// deterministically by their canonical Skolem key (never raw worker-arrival local IDs),
/// yielding identical chase-null assignment across 1, 4, and 16 threads.
#[test]
fn existential_makeskolem_blank_node_frontier_determinism_across_1_4_16_threads() {
    let mut ttl = String::new();
    for i in 0..160 {
        ttl.push_str(&format!("ex:item{i:03} a ex:Item .\n"));
    }
    // Rule 1 creates a `makeSkolem` blank node `?k` in parallel across workers.
    // Rule 2 has ONLY the blank node `?k` as its frontier variable and invents `!w`.
    // Rule 3 projects each `ex:item{i}` to its assigned `!w` so any frontier-order drift
    // across thread counts immediately shows up in the `(ex:item{i} ex:assigned ?w)` labels!
    // Rule 4 tests nested `makeSkolem(?k2, ?k)` as a sole blank-node frontier as well.
    let text = "@prefix ex: <http://ex.org/> .
[r1: (?x rdf:type ex:Item), makeSkolem(?k, ?x) -> (?x ex:sk ?k)]
[r2: (?x ex:sk ?k) -> (?k ex:has !w)]
[r3: (?x ex:sk ?k), (?k ex:has ?w) -> (?x ex:assigned ?w)]
[r4: (?x ex:sk ?k), makeSkolem(?k2, ?k) -> (?x ex:sk2 ?k2)]
[r5: (?x ex:sk2 ?k2) -> (?k2 ex:has2 !w2)]
[r6: (?x ex:sk2 ?k2), (?k2 ex:has2 ?w2) -> (?x ex:assigned2 ?w2)]
";
    let p = rules(text);
    for mode in [ChaseMode::Restricted, ChaseMode::SemiOblivious] {
        let mut baseline: Option<Vec<(String, String, String)>> = None;
        for threads in [1usize, 4, 16] {
            let s = store(&ttl);
            let (triples, rep) = infer(
                s.snapshot(),
                &p,
                &ReasonOptions {
                    threads: Some(threads),
                    chase_mode: mode,
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(
                rep.warnings.is_empty(),
                "{mode:?} t={threads}: {:?}",
                rep.warnings
            );
            let mut assigned: Vec<(String, String, String)> = triples
                .iter()
                .filter(|t| t.predicate == iri("assigned") || t.predicate == iri("assigned2"))
                .map(|t| {
                    (
                        t.subject.to_string(),
                        t.predicate.to_string(),
                        t.object.to_string(),
                    )
                })
                .collect();
            assigned.sort();
            assert_eq!(assigned.len(), 320);
            match &baseline {
                None => baseline = Some(assigned),
                Some(want) => assert_eq!(
                    &assigned, want,
                    "blank-node frontier order drifted for {mode:?} at threads={threads}"
                ),
            }
        }
    }
}

/// P1-3 regression: 35-stage nested `makeSkolem` chains exceed any depth-32 cutoff and
/// must still sort deterministically across 1, 4, and 16 threads without falling back to
/// worker-arrival local IDs.
#[test]
fn existential_deep_35_stage_makeskolem_frontier_determinism_across_1_4_16_threads() {
    const STAGES: usize = 35;
    const ITEMS: usize = 96;

    let mut ttl = String::new();
    for i in 0..ITEMS {
        ttl.push_str(&format!("ex:item{i:03} a ex:Item .\n"));
    }
    let mut text = String::from("@prefix ex: <http://ex.org/> .\n");
    text.push_str("[s0: (?x rdf:type ex:Item), makeSkolem(?k, ?x) -> (?x ex:sk0 ?k)]\n");
    for stage in 1..STAGES {
        let prev = stage - 1;
        text.push_str(&format!(
            "[s{stage}: (?x ex:sk{prev} ?p), makeSkolem(?k, ?p) -> (?x ex:sk{stage} ?k)]\n"
        ));
    }
    let last = STAGES - 1;
    text.push_str(&format!(
        "[chase: (?x ex:sk{last} ?k) -> (?k ex:has !w)]\n\
         [proj: (?x ex:sk{last} ?k), (?k ex:has ?w) -> (?x ex:assigned ?w)]\n"
    ));

    let p = rules(&text);
    for mode in [ChaseMode::Restricted, ChaseMode::SemiOblivious] {
        let mut baseline: Option<Vec<(String, String, String)>> = None;
        for threads in [1usize, 4, 16] {
            let s = store(&ttl);
            let (triples, rep) = infer(
                s.snapshot(),
                &p,
                &ReasonOptions {
                    threads: Some(threads),
                    chase_mode: mode,
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(
                rep.warnings.is_empty(),
                "{mode:?} t={threads}: {:?}",
                rep.warnings
            );
            let mut assigned: Vec<(String, String, String)> = triples
                .iter()
                .filter(|t| t.predicate == iri("assigned"))
                .map(|t| {
                    (
                        t.subject.to_string(),
                        t.predicate.to_string(),
                        t.object.to_string(),
                    )
                })
                .collect();
            assigned.sort();
            assert_eq!(assigned.len(), ITEMS);
            match &baseline {
                None => baseline = Some(assigned),
                Some(want) => assert_eq!(
                    &assigned, want,
                    "35-stage makeSkolem frontier order drifted for {mode:?} at threads={threads}"
                ),
            }
        }
    }
}

/// P1-8 regression: `@include <owl> .` combined with a range-restricted triple-only `:-`
/// Datalog clause succeeds end-to-end on the OWL-RL path and derives both OWL and Datalog
/// triples.
#[test]
fn owl_include_with_range_restricted_triple_datalog_clause_succeeds() {
    let text = "@prefix ex: <http://ex.org/> .
@include <owl> .
(?s ex:q ?o) :- (?s ex:p ?o).
";
    let data = "
        ex:p a owl:SymmetricProperty .
        ex:a ex:p ex:b .
    ";
    let s = store(data);
    let rep = reason(&s, &rules(text), None, None);
    assert!(rep.warnings.is_empty(), "{:?}", rep.warnings);
    let ts = inferred_triples(&s);
    // OWL symmetry derives `(ex:b ex:p ex:a)`, and the Datalog clause derives both
    // `(ex:a ex:q ex:b)` and `(ex:b ex:q ex:a)`.
    assert!(
        ts.iter().any(
            |t| t.subject == oxrdf::NamedOrBlankNode::NamedNode(iri("a"))
                && t.predicate == iri("q")
                && t.object == Term::NamedNode(iri("b"))
        ),
        "missing (ex:a ex:q ex:b) in {ts:?}"
    );
    assert!(
        ts.iter().any(
            |t| t.subject == oxrdf::NamedOrBlankNode::NamedNode(iri("b"))
                && t.predicate == iri("q")
                && t.object == Term::NamedNode(iri("a"))
        ),
        "missing (ex:b ex:q ex:a) in {ts:?}"
    );
}
