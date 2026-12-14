//! Differential tests of the closure operators (spec F23, roadmap item 485): every run
//! with the operators derives exactly the facts, generalized ones included, that the
//! same run derives with transitive and equivalence rules evaluated as ordinary rules.

use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::{Profile, ReasonOptions, bench_derive, infer};
use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard};

/// The batch size of the closure operators is process-wide, so the tests that set it run
/// one at a time.
fn batch_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

const PREFIXES: &str = "@prefix ex: <http://ex.org/> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
";

fn store(ttl: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        format!("{PREFIXES}{ttl}").into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap_or_else(|e| panic!("{e:#}\n{ttl}"));
    s
}

fn options(closures: bool) -> ReasonOptions {
    ReasonOptions {
        closure_operators: closures,
        ..ReasonOptions::default()
    }
}

/// (derived facts, iterations, order-free digest) of a run.
fn derive(s: &Store, p: &Profile, closures: bool) -> (usize, usize, u64) {
    let (n, it, digest, _) = bench_derive(s.snapshot(), p, &options(closures), &|| {})
        .unwrap_or_else(|e| panic!("{e:#}"));
    (n, it, digest)
}

fn facts(s: &Store, p: &Profile, closures: bool) -> BTreeSet<String> {
    let (ts, _) = infer(s.snapshot(), p, &options(closures)).unwrap();
    ts.iter().map(|t| t.to_string()).collect()
}

/// Both runs derive the same facts; returns the iterations of (operators, rules).
fn same(s: &Store, p: &Profile, what: &str) -> (usize, usize) {
    let (n1, i1, d1) = derive(s, p, true);
    let (n0, i0, d0) = derive(s, p, false);
    if (n1, d1) != (n0, d0) {
        let (a, b) = (facts(s, p, true), facts(s, p, false));
        let extra: Vec<_> = a.difference(&b).take(10).collect();
        let missing: Vec<_> = b.difference(&a).take(10).collect();
        panic!(
            "{what}, {}: the operators derive {n1} facts and the rules {n0}\nonly with operators: {extra:#?}\nonly with rules: {missing:#?}",
            p.name()
        );
    }
    (i1, i0)
}

/// xorshift, so that the cases do not depend on a crate
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }
}

/// A random ontology with its data: class and property hierarchies with cycles,
/// transitive, symmetric and inverse properties, equivalences, sameAs among individuals
/// and with literals (some with equal values), and property chains.
fn random_ontology(seed: u64) -> String {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let classes = 3 + r.below(8);
    let props = 2 + r.below(5);
    let inds = 4 + r.below(20);
    let mut t = String::new();
    let c = |i: u64| format!("ex:C{i}");
    let p = |i: u64| format!("ex:p{i}");
    let x = |i: u64| format!("ex:i{i}");
    for _ in 0..r.below(2 * classes + 1) {
        t += &format!(
            "{} rdfs:subClassOf {} .\n",
            c(r.below(classes)),
            c(r.below(classes))
        );
    }
    if r.chance(30) {
        t += &format!(
            "{} owl:equivalentClass {} .\n",
            c(r.below(classes)),
            c(r.below(classes))
        );
    }
    for _ in 0..r.below(props + 1) {
        t += &format!(
            "{} rdfs:subPropertyOf {} .\n",
            p(r.below(props)),
            p(r.below(props))
        );
    }
    for i in 0..props {
        if r.chance(50) {
            t += &format!("{} a owl:TransitiveProperty .\n", p(i));
        }
        if r.chance(30) {
            t += &format!("{} a owl:SymmetricProperty .\n", p(i));
        }
        if r.chance(15) {
            t += &format!("{} owl:inverseOf {} .\n", p(i), p(r.below(props)));
        }
        if r.chance(15) {
            t += &format!("{} rdfs:domain {} .\n", p(i), c(r.below(classes)));
        }
        if r.chance(10) {
            t += &format!("{} a owl:FunctionalProperty .\n", p(i));
        }
    }
    if r.chance(25) {
        t += &format!(
            "{} owl:propertyChainAxiom ( {} {} ) .\n",
            p(r.below(props)),
            p(r.below(props)),
            p(r.below(props))
        );
    }
    if r.chance(20) {
        t += &format!(
            "{} owl:equivalentProperty {} .\n",
            p(r.below(props)),
            p(r.below(props))
        );
    }
    if r.chance(20) {
        let k = r.below(props);
        t += &format!(
            "{} owl:someValuesFrom {} ; owl:onProperty {} .\n",
            c(r.below(classes)),
            c(r.below(classes)),
            p(k)
        );
    }
    for _ in 0..r.below(3 * inds + 1) {
        t += &format!(
            "{} {} {} .\n",
            x(r.below(inds)),
            p(r.below(props)),
            x(r.below(inds))
        );
    }
    for _ in 0..r.below(inds) {
        t += &format!("{} a {} .\n", x(r.below(inds)), c(r.below(classes)));
    }
    for _ in 0..r.below(inds / 2 + 1) {
        t += &format!("{} owl:sameAs {} .\n", x(r.below(inds)), x(r.below(inds)));
    }
    if r.chance(15) {
        // literals in a sameAs class, sometimes two with equal values and distinct ids
        let lit = [
            "\"1\"^^xsd:integer",
            "\"01\"^^xsd:integer",
            "\"a\"",
            "\"2\"^^xsd:integer",
        ];
        for _ in 0..1 + r.below(3) {
            t += &format!(
                "{} owl:sameAs {} .\n",
                x(r.below(inds)),
                lit[r.below(lit.len() as u64) as usize]
            );
        }
    }
    if r.chance(15) {
        t += &format!(
            "{} {} \"{}\"^^xsd:integer .\n",
            x(r.below(inds)),
            p(r.below(props)),
            r.below(3)
        );
    }
    t
}

#[test]
fn random_ontologies_close_as_the_rules_do() {
    let mut fewer = 0;
    let cases: u64 = std::env::var("SPARKLES_CLOSURE_RULE_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(80);
    for seed in 0..cases {
        let ttl = random_ontology(seed);
        let s = store(&ttl);
        for p in [Profile::OwlRl, Profile::Rdfs, Profile::RdfsSimple] {
            let (with, without) = same(&s, &p, &format!("seed {seed}\n{ttl}"));
            assert!(
                with <= without + 1,
                "seed {seed}, {}: {with} iterations with operators, {without} without",
                p.name()
            );
            fewer += (with < without) as usize;
        }
    }
    // the operators reach the fixpoint in fewer iterations somewhere
    assert!(fewer > 0);
}

/// A rule program that derives a few new edges of a large relation late in the run, so
/// that the operator updates its closure from the new edges only.
#[test]
fn late_edges_update_the_closure() {
    let rules = "
[t: (?a <http://ex.org/r> ?b), (?b <http://ex.org/r> ?c) -> (?a <http://ex.org/r> ?c)]
[l: (?a <http://ex.org/link> ?b), (?a <http://ex.org/flag> ?f) -> (?a <http://ex.org/r> ?b)]
[f: (?a <http://ex.org/r> ?b), (?b <http://ex.org/mark> ?m) -> (?b <http://ex.org/flag> ?m)]
";
    for seed in 0..20u64 {
        let mut r = Rng(seed * 7919 + 13);
        let n = 30 + r.below(40);
        let mut t = String::new();
        for i in 0..n {
            // a long chain with a few back edges and side branches
            t += &format!("ex:n{i} ex:r ex:n{} .\n", i + 1);
            if r.chance(8) {
                t += &format!("ex:n{i} ex:r ex:n{} .\n", r.below(n));
            }
            if r.chance(20) {
                t += &format!("ex:n{} ex:link ex:m{} .\n", r.below(n), r.below(n));
            }
            if r.chance(10) {
                t += &format!("ex:m{} ex:r ex:n{} .\n", r.below(n), r.below(n));
            }
            if r.chance(10) {
                t += &format!("ex:n{i} ex:mark ex:x .\n");
            }
        }
        let s = store(&t);
        same(
            &s,
            &Profile::Rules(rules.into()),
            &format!("seed {seed}\n{t}"),
        );
    }
}

/// Literal subjects in a relation whose transitive rule filters `notEqual`, which compares
/// literal values: the operator gives the rule back to the evaluator and the result is the
/// rules' fixpoint.
#[test]
fn literal_values_in_filtered_relations() {
    let rules = "
[s: (?x <http://ex.org/s> ?y) -> (?y <http://ex.org/r> ?x)]
[k: (?x <http://ex.org/k> ?y) -> (?x <http://ex.org/r> ?y)]
[t: (?a <http://ex.org/r> ?b), (?b <http://ex.org/r> ?c), notEqual(?a, ?c) -> (?a <http://ex.org/r> ?c)]
[eq: (?x <http://ex.org/e> ?y), notEqual(?x, ?y) -> (?y <http://ex.org/e> ?x)]
[eqt: (?a <http://ex.org/e> ?b), (?b <http://ex.org/e> ?c), notEqual(?a, ?c) -> (?a <http://ex.org/e> ?c)]
";
    let cases = [
        // "1" -> "2" -> "01" -> "02" through literal subjects: ("1", "02") is not derived
        "ex:a ex:s \"1\"^^xsd:integer . ex:a ex:k \"2\"^^xsd:integer .
         ex:b ex:s \"2\"^^xsd:integer . ex:b ex:k \"01\"^^xsd:integer .
         ex:c ex:s \"01\"^^xsd:integer . ex:c ex:k \"02\"^^xsd:integer .",
        // an equivalence class with two literals of equal value
        "ex:a ex:e \"1\"^^xsd:integer . ex:a ex:e \"01\"^^xsd:integer . ex:b ex:e ex:a .",
        // literals of distinct values stay with the operator
        "ex:a ex:e \"1\"^^xsd:integer . ex:a ex:e \"2\"^^xsd:integer . ex:b ex:e ex:a .
         ex:a ex:s \"x\" . ex:b ex:k ex:a .",
    ];
    for t in cases {
        let s = store(t);
        same(&s, &Profile::Rules(rules.into()), t);
    }
    // and the OWL 2 RL sameAs rules with literals of equal value
    let s = store(
        "ex:a owl:sameAs \"1\"^^xsd:integer . ex:a owl:sameAs \"01\"^^xsd:integer .
         ex:b owl:sameAs ex:a . ex:b ex:p ex:c .",
    );
    same(&s, &Profile::OwlRl, "sameAs with equal literal values");
}

/// Cliques of a symmetric and transitive property, as OWL2Bench's hasSameHomeTownWith
/// builds them, and a long subClassOf chain.
#[test]
fn cliques_and_chains() {
    let mut t = String::from("ex:home a owl:SymmetricProperty , owl:TransitiveProperty .\n");
    for g in 0..5 {
        for i in 0..20 {
            t += &format!("ex:g{g}p{i} ex:home ex:g{g}p{} .\n", (i * 7 + 3) % 20);
        }
    }
    for i in 0..200 {
        t += &format!("ex:C{i} rdfs:subClassOf ex:C{} .\n", i + 1);
    }
    t += "ex:C200 rdfs:subClassOf ex:C100 .\n ex:x a ex:C0 .\n";
    let s = store(&t);
    for p in [Profile::OwlRl, Profile::Rdfs, Profile::RdfsSimple] {
        let (with, without) = same(&s, &p, "cliques and chains");
        assert!(
            with < without,
            "{}: {with} vs {without} iterations",
            p.name()
        );
    }
}

/// An operator's pairs reach the graph in batches (roadmap item 865). With batches of a
/// thousand pairs, a transitive chain of 300 classes, five transitive cliques and a
/// `sameAs` clique of 150 nodes derive the facts the rules derive, in the order one merge
/// of each closure gives them, so every fact keeps its id.
#[test]
fn batched_closures_keep_the_facts_and_their_order() {
    let mut t = String::from("ex:home a owl:SymmetricProperty , owl:TransitiveProperty .\n");
    for g in 0..5 {
        for i in 0..20 {
            t += &format!("ex:g{g}p{i} ex:home ex:g{g}p{} .\n", (i * 7 + 3) % 20);
        }
    }
    for i in 0..300 {
        t += &format!("ex:C{i} rdfs:subClassOf ex:C{} .\n", i + 1);
    }
    for i in 0..150 {
        t += &format!("ex:s{i} owl:sameAs ex:s{} .\n", (i + 1) % 150);
    }
    t += "ex:x a ex:C0 .\n";
    let s = store(&t);
    let p = Profile::OwlRl;
    let _one = batch_lock();
    let (whole, _) = infer(s.snapshot(), &p, &options(true)).unwrap();
    sparkles_reasoner::set_closure_batch(1000);
    let batched = infer(s.snapshot(), &p, &options(true));
    sparkles_reasoner::set_closure_batch(0);
    let (batched, _) = batched.unwrap();
    assert!(whole.len() > 60_000, "{} facts", whole.len());
    assert_eq!(batched.len(), whole.len());
    let first = batched.iter().zip(&whole).position(|(a, b)| a != b);
    assert_eq!(
        first, None,
        "the batched run's facts differ from id {first:?} on"
    );
    let rules: BTreeSet<String> = facts(&s, &p, false);
    let ours: BTreeSet<String> = batched.iter().map(|t| t.to_string()).collect();
    assert_eq!(ours, rules);
}

/// An equivalence operator that meets two literals of equal value in a class gives its
/// rules back before it emits a pair, so a clean class before that one is not merged
/// first: with a batch of one pair, which would merge each pair at once, the run derives
/// the same facts in the same order as with the default batch. The clean class's nodes
/// get the lower term ids, so the operator visits it before the class with the literals.
#[test]
fn a_fallback_merges_nothing_first() {
    let s = store(
        "ex:a1 owl:sameAs ex:a2 . ex:a2 owl:sameAs ex:a3 . ex:a3 owl:sameAs ex:a4 .
ex:z1 owl:sameAs \"1\"^^xsd:integer . ex:z1 owl:sameAs \"01\"^^xsd:integer .
ex:x a ex:C .\n",
    );
    let p = Profile::OwlRl;
    let _one = batch_lock();
    let (whole, _) = infer(s.snapshot(), &p, &options(true)).unwrap();
    sparkles_reasoner::set_closure_batch(1);
    let single = infer(s.snapshot(), &p, &options(true));
    sparkles_reasoner::set_closure_batch(0);
    let (single, _) = single.unwrap();
    assert_eq!(
        single, whole,
        "the batch of one merges a class before the fallback"
    );
    let rules: BTreeSet<String> = facts(&s, &p, false);
    let ours: BTreeSet<String> = whole.iter().map(|t| t.to_string()).collect();
    assert_eq!(ours, rules);
}

/// A rule program with `noValue` keeps the ordinary evaluation, whose result depends on
/// the order of derivation.
#[test]
fn non_monotonic_programs_keep_the_rules() {
    let rules = "
[t: (?a <http://ex.org/r> ?b), (?b <http://ex.org/r> ?c) -> (?a <http://ex.org/r> ?c)]
[n: (?a <http://ex.org/r> ?b), noValue(?a, <http://ex.org/r>, <http://ex.org/z>) -> (?a <http://ex.org/q> ?b)]
";
    let s = store("ex:a ex:r ex:b . ex:b ex:r ex:c . ex:c ex:r ex:z .");
    let (with, without) = same(&s, &Profile::Rules(rules.into()), "noValue");
    assert_eq!(with, without);
}

/// A list test whose result changes as derived list facts arrive keeps the ordinary
/// evaluation: the operators would derive `(a r d)` an iteration earlier, build the list
/// before the flag, and lose `q`.
#[test]
fn delayed_lists_keep_the_rules() {
    let rules = "
@prefix ex: <http://ex.org/> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
[t: (?a ex:r ?b), (?b ex:r ?c) -> (?a ex:r ?c)]
[mk: (ex:a ex:r ex:d) -> (ex:L rdf:first ex:x), (ex:L rdf:rest rdf:nil)]
[fl: (ex:a ex:r ex:c) -> (ex:a ex:flag ex:on)]
[qq: (ex:a ex:flag ex:on), listNotContains(ex:L, ex:x) -> (ex:a ex:q ex:yes)]
";
    let s = store("ex:a ex:r ex:b . ex:b ex:r ex:c . ex:c ex:r ex:d .");
    let p = Profile::Rules(rules.into());
    let (with, without) = same(&s, &p, "listNotContains");
    assert_eq!(with, without);
    assert!(
        facts(&s, &p, true)
            .iter()
            .any(|f| f.contains("http://ex.org/q")),
        "q is derived as the rules derive it"
    );
}

/// One source with many successors in distinct components closes in linear time: the
/// successors of a component are deduplicated with a stamp, not a search. With a search,
/// 400,000 successors took 12.9 s in a release build, and with the stamp 0.85 s.
#[test]
fn wide_fan_out_is_linear() {
    let mut t = String::new();
    for i in 0..400_000 {
        t += &format!("ex:s ex:r ex:l{i} .\n");
    }
    let s = store(&t);
    let p = Profile::Rules(
        "[t: (?a <http://ex.org/r> ?b), (?b <http://ex.org/r> ?c) -> (?a <http://ex.org/r> ?c)]"
            .into(),
    );
    let start = std::time::Instant::now();
    let (n, _, _) = derive(&s, &p, true);
    assert_eq!(n, 0);
    let took = start.elapsed();
    assert!(took.as_secs() < 10, "the closure of a star took {took:?}");
}

/// A program that builds lists in rule heads and reads them keeps the ordinary
/// evaluation: the list builtins read the first `rdf:first` of a list, which depends on
/// when each is derived.
#[test]
fn lists_built_by_rules_keep_the_rules() {
    for read in [
        "listMember(ex:L, ?m) -> (ex:out ex:q ?m)",
        "listContains(ex:L, ex:x) -> (ex:out ex:q ex:x)",
    ] {
        let rules = format!(
            "
@prefix ex: <http://ex.org/> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
[t: (?a ex:r ?b), (?b ex:r ?c) -> (?a ex:r ?c)]
[mk1: (ex:a ex:r ex:d) -> (ex:L rdf:first ex:x)]
[mk2: (ex:a ex:r ex:c) -> (ex:L rdf:first ex:y)]
[q: (ex:a ex:r ?z), {read}]
"
        );
        let s = store("ex:a ex:r ex:b . ex:b ex:r ex:c . ex:c ex:r ex:d . ex:L rdf:rest rdf:nil .");
        let p = Profile::Rules(rules);
        let (with, without) = same(&s, &p, read);
        assert_eq!(with, without, "{read}");
    }
}

/// A program that reads lists and derives list facts through a variable predicate starts
/// again without operators once such a fact appears, so it derives what the rules do.
#[test]
fn lists_derived_through_properties_start_again() {
    let rules = "
@prefix ex: <http://ex.org/> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
[t: (?a ex:r ?b), (?b ex:r ?c) -> (?a ex:r ?c)]
[sp: (?p ex:sub ?q), (?x ?p ?y) -> (?x ?q ?y)]
[mk1: (ex:a ex:r ex:d) -> (ex:L ex:f ex:x)]
[mk2: (ex:a ex:r ex:c) -> (ex:L ex:f ex:y)]
[q: (ex:L rdf:rest rdf:nil), listMember(ex:L, ?m) -> (ex:out ex:q ?m)]
";
    let s = store(
        "ex:a ex:r ex:b . ex:b ex:r ex:c . ex:c ex:r ex:d . ex:L rdf:rest rdf:nil .
         ex:f ex:sub rdf:first .",
    );
    let p = Profile::Rules(rules.into());
    let (with, without) = same(&s, &p, "derived rdf:first");
    assert_eq!(with, without, "the run started again without operators");
    // OWL 2 RL reads lists too, and its prp-spo1 derives rdf:first from a subproperty
    let s = store(
        "ex:f rdfs:subPropertyOf rdf:first . ex:L ex:f ex:x . ex:L rdf:rest rdf:nil .
         ex:C owl:intersectionOf ex:L . ex:i a ex:x .
         ex:t a owl:TransitiveProperty . ex:a ex:t ex:b . ex:b ex:t ex:c .",
    );
    let (with, without) = same(&s, &Profile::OwlRl, "rdf:first through rdfs:subPropertyOf");
    assert_eq!(with, without, "the run started again without operators");
}

/// Two SCCs share two exits into a diamond. The singleton at the far end has
/// no return path. A late edge closes a separate cycle via a subproperty.
#[test]
fn directed_components_match_the_rule_evaluator() {
    let s = store(
        r#"
        ex:r a owl:TransitiveProperty .
        ex:a ex:r ex:b, ex:c, ex:d .
        ex:b ex:r ex:a, ex:c, ex:d .
        ex:c ex:r ex:d, ex:left .
        ex:d ex:r ex:c, ex:right .
        ex:left ex:r ex:end .
        ex:right ex:r ex:end .
        ex:end ex:r "value" .
        ex:loop ex:r ex:loop .
        ex:u ex:r ex:v . ex:v ex:r ex:w . ex:w ex:sub ex:u .
        ex:sub rdfs:subPropertyOf ex:r .
        ex:alias owl:sameAs ex:b .
        ex:A rdfs:subClassOf ex:B, ex:C .
        ex:B rdfs:subClassOf ex:D . ex:C rdfs:subClassOf ex:D .
        ex:D rdfs:subClassOf ex:B .
        ex:p rdfs:subPropertyOf ex:q . ex:q rdfs:subPropertyOf ex:p, ex:sub .
        ex:item a ex:A ; ex:p ex:a .
        "#,
    );
    for p in [Profile::OwlRl, Profile::Rdfs, Profile::RdfsSimple] {
        assert_eq!(facts(&s, &p, true), facts(&s, &p, false), "{}", p.name());
    }
    let p = Profile::Rules(
        "[t: (?a <http://ex.org/r> ?b), (?b <http://ex.org/r> ?c) -> (?a <http://ex.org/r> ?c)]"
            .into(),
    );
    let got = facts(&s, &p, true);
    assert_eq!(got, facts(&s, &p, false));
    for name in ["a", "b", "c", "d", "left", "right", "end", "u", "v", "w"] {
        let node = format!("<http://ex.org/{name}>");
        assert_eq!(
            got.contains(&format!("{node} <http://ex.org/r> {node}")),
            matches!(name, "a" | "b" | "c" | "d"),
            "{name}"
        );
    }
}

#[test]
fn directed_cycle_chain_and_mixed_components_match_the_rules() {
    let path = "ex:a ex:r ex:b . ex:b ex:r ex:c . ex:c ex:r ex:d . ex:d ex:r ex:e .";
    for extra in [
        "ex:e ex:r ex:a .",
        "",
        "ex:b ex:r ex:a . ex:d ex:r ex:c .",
        "ex:e ex:r ex:a . ex:a ex:r ex:a, ex:d . ex:c ex:r ex:b .",
    ] {
        let s = store(&format!("{path} {extra}"));
        for filter in ["", ", notEqual(?x, ?z)"] {
            let p = Profile::Rules(format!(
                "@prefix ex: <http://ex.org/>. [tr: (?x ex:r ?y), (?y ex:r ?z){filter} -> (?x ex:r ?z)]"
            ));
            assert_eq!(
                facts(&s, &p, true),
                facts(&s, &p, false),
                "{extra} {filter}"
            );
        }
    }
}
