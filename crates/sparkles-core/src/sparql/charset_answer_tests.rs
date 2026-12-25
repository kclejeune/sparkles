//! Counts per predicate of a class answered from the exact characteristic sets
//! (`charset_answers`, see [`super::patternplan::class_sets`]): every answer equals the
//! generic operators' answer, and the sets are read only when they are exact for the
//! snapshot and the query's graphs.

use super::cursor::{CursorOptions, FallbackPolicy, select_cursor};
use super::opt_tests::{PREFIXES, has_desc, has_op, load, solutions, update};
use super::*;
use crate::io::RdfFormat;
use crate::store::{CompactOptions, PartialMode, Snapshot, Store, StoreOptions};
use std::sync::Arc;

const SPK: &str = "PREFIX spk: <urn:x-sparkles:> ";

/// What the plan of a class-set answer says.
const MARK: &str = "characteristic sets";

fn opts(opt: Optimizations) -> QueryOptions {
    QueryOptions {
        optimizations: Some(opt),
        no_cache: true,
        ..Default::default()
    }
}

fn run_on(snap: &Arc<Snapshot>, text: &str, o: &QueryOptions) -> QueryResult {
    let text = format!("{PREFIXES}{SPK}{text}");
    query(snap.clone(), &text, o).unwrap_or_else(|e| panic!("{text}: {e}"))
}

/// The answer of `text` with every optimization, checked against the generic operators
/// and against every optimization but the class sets; `sets` says whether the plan must
/// answer from the sets.
fn same_on(snap: &Arc<Snapshot>, text: &str, sets: bool) -> Vec<String> {
    same_checked(snap, text, Some(sets))
}

/// [`same_on`], with `None` checking the answer only.
fn same_checked(snap: &Arc<Snapshot>, text: &str, sets: Option<bool>) -> Vec<String> {
    let fast = run_on(snap, text, &opts(Optimizations::ALL));
    let slow = run_on(snap, text, &opts(Optimizations::NONE));
    let without = run_on(
        snap,
        text,
        &opts(Optimizations::ALL.disable("charset_answers").unwrap()),
    );
    assert_eq!(solutions(&fast), solutions(&slow), "{text}");
    assert_eq!(solutions(&fast), solutions(&without), "{text}");
    let used = has_desc(fast.plan(), MARK);
    if let Some(sets) = sets {
        assert_eq!(used, sets, "{text}: {:#?}", fast.plan());
    }
    if used {
        // the input is never read
        let pc = find(fast.plan(), "PatternCount").expect("a pattern count");
        assert!(pc.children.is_empty(), "{text}: {:#?}", fast.plan());
        assert!(
            !has_op(fast.plan(), "IndexScan"),
            "{text}: {:#?}",
            fast.plan()
        );
    }
    assert!(!has_desc(slow.plan(), MARK));
    assert!(!has_desc(without.plan(), MARK));
    solutions(&fast)
}

fn same(s: &Store, text: &str, sets: bool) -> Vec<String> {
    same_on(&s.snapshot(), text, sets)
}

fn find<'a>(p: &'a PlanInfo, op: &str) -> Option<&'a PlanInfo> {
    if p.operator == op {
        return Some(p);
    }
    p.children.iter().find_map(|c| find(c, op))
}

/// The shapes the class sets answer.
const EXACT: &[&str] = &[
    "SELECT DISTINCT ?p WHERE { ?s a ex:Film . ?s ?p ?o }",
    "SELECT DISTINCT ?p WHERE { ?s a ex:Film ; ?p ?o }",
    "SELECT ?p (COUNT(DISTINCT ?s) AS ?c) WHERE { ?s a ex:Film . ?s ?p ?o } GROUP BY ?p",
    "SELECT ?p (COUNT(?s) AS ?c) WHERE { ?s a ex:Film . ?s ?p ?o } GROUP BY ?p",
    "SELECT ?p (COUNT(*) AS ?c) WHERE { ?s a ex:Film . ?s ?p ?o } GROUP BY ?p",
    "SELECT ?p (COUNT(*) AS ?n) (COUNT(DISTINCT ?s) AS ?d) (COUNT(?s) AS ?m) WHERE { ?s a ex:Film . ?s ?p [] } GROUP BY ?p",
    "SELECT ?p (COUNT(DISTINCT ?s) AS ?c) WHERE { ?s a ex:Person . ?s ?p ?o } GROUP BY ?p ORDER BY DESC(?c) ?p",
    "SELECT ?p WHERE { ?s a ex:Person . ?s ?p ?o } GROUP BY ?p",
    "SELECT ?p (COUNT(?s) AS ?n) (COUNT(*) AS ?m) WHERE { ?s a ex:Film . ?s spk:hasPredicate ?p } GROUP BY ?p",
    "SELECT ?p (COUNT(DISTINCT ?s) AS ?c) WHERE { ?s a ex:Film . ?s ?p ?o } GROUP BY ?p HAVING(COUNT(DISTINCT ?s) > 100)",
];

/// Near misses that the class sets must not answer, on any store.
const MISSES: &[&str] = &[
    // the input is more than the class
    "SELECT ?p (COUNT(DISTINCT ?s) AS ?c) WHERE { ?s a ex:Film ; ex:p0 ?x . ?s ?p ?o } GROUP BY ?p",
    // a variable class
    "SELECT ?p (COUNT(DISTINCT ?s) AS ?c) WHERE { ?s a ?k . ?s ?p ?o } GROUP BY ?p",
    // another predicate than rdf:type
    "SELECT ?p (COUNT(DISTINCT ?s) AS ?c) WHERE { ?s ex:p0 ex:Film . ?s ?p ?o } GROUP BY ?p",
    // ?o used elsewhere
    "SELECT ?p (COUNT(DISTINCT ?s) AS ?c) WHERE { ?s a ex:Film . ?s ?p ?o . ?o a ex:Person } GROUP BY ?p",
    // every subject
    "SELECT ?p (COUNT(?s) AS ?c) WHERE { ?s ?p ?o } GROUP BY ?p",
    // COUNT(DISTINCT *) and counts of another variable
    "SELECT ?p (COUNT(DISTINCT *) AS ?c) WHERE { ?s a ex:Film . ?s ?p ?o } GROUP BY ?p",
    "SELECT ?p (COUNT(?o) AS ?c) WHERE { ?s a ex:Film . ?s ?p ?o } GROUP BY ?p",
    // a class the store does not have
    "SELECT ?p (COUNT(DISTINCT ?s) AS ?c) WHERE { ?s a ex:Nothing . ?s ?p ?o } GROUP BY ?p",
    "SELECT DISTINCT ?p WHERE { ?s a ex:Nothing . ?s ?p ?o }",
    // a literal or a predicate as the class
    "SELECT DISTINCT ?p WHERE { ?s a 7 . ?s ?p ?o }",
];

/// Films with subsets of five predicates, several values per predicate, two classes on
/// some films, people and literals, all in the default graph.
fn films(n: usize) -> String {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..n {
        ttl.push_str(&format!("ex:f{i} a ex:Film .\n"));
        if i % 4 == 0 {
            ttl.push_str(&format!("ex:f{i} a ex:Work .\n"));
        }
        for b in 0..5 {
            if (i >> b) & 1 == 1 || (i % 7 == b) {
                // several triples of one predicate: COUNT(*) differs from COUNT(DISTINCT ?s)
                for v in 0..=(i % 3) {
                    ttl.push_str(&format!("ex:f{i} ex:p{b} {} .\n", (i + v) % 13));
                }
            }
        }
        if i % 5 == 0 {
            ttl.push_str(&format!("ex:f{i} ex:year {} .\n", 1950 + i % 70));
        }
        if i % 3 == 0 {
            ttl.push_str(&format!(
                "ex:u{i} a ex:Person ; ex:knows ex:f{i} ; ex:name \"u{i}\" .\n"
            ));
        }
    }
    ttl
}

fn check(s: &Store, sets: bool) {
    for q in EXACT {
        same(s, q, sets);
    }
    for q in MISSES {
        same(s, q, false);
    }
}

#[test]
fn first_load_answers_by_scanning_until_sets_are_built() {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[crate::io::Source::from_bytes(
        films(30).into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    assert!(!s.snapshot().delta.is_empty());
    let expected = same(&s, EXACT[0], false);
    assert!(!expected.is_empty());
    s.compact().unwrap();
    assert_eq!(same(&s, EXACT[0], true), expected);
}

#[test]
fn exact_sets_answer_class_counts() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, &films(600), RdfFormat::Turtle);
    let snap = s.snapshot();
    assert!(snap.delta.is_empty());
    assert_eq!(snap.generation.stats.charset_others, 0);
    check(&s, true);
    // rdf:type is a predicate of the class, and the class items never are
    let list = same(
        &s,
        "SELECT DISTINCT ?p WHERE { ?s a ex:Film . ?s ?p ?o }",
        true,
    );
    assert!(
        list.iter().any(|r| r.contains("22-rdf-syntax-ns#type")),
        "{list:?}"
    );
    assert!(
        !list
            .iter()
            .any(|r| r.contains("knows") || r.contains("name")),
        "{list:?}"
    );
    for r in &list {
        assert!(
            r.starts_with("<http://"),
            "a predicate that is no IRI: {list:?}"
        );
    }
    // COUNT(*) and COUNT(?s) count triples, COUNT(DISTINCT ?s) subjects
    let r = run_on(&snap, EXACT[5], &opts(Optimizations::ALL));
    assert!(has_desc(r.plan(), MARK));
    let int = |t: &Option<oxrdf::Term>| -> i64 {
        match t {
            Some(oxrdf::Term::Literal(l)) => l.value().parse().unwrap(),
            other => panic!("{other:?}"),
        }
    };
    let mut more = 0;
    for row in r.test_application_rows() {
        let (n, d, m) = (int(&row[1]), int(&row[2]), int(&row[3]));
        assert_eq!(n, m, "{row:?}");
        assert!(n >= d && d > 0, "{row:?}");
        more += usize::from(n > d);
    }
    assert!(more >= 5, "several values per predicate");
    // rdf:type of a film with two classes counts both triples, its subject once
    let r = run_on(
        &snap,
        "SELECT ?p (COUNT(*) AS ?c) (COUNT(DISTINCT ?s) AS ?d) WHERE { ?s a ex:Work . ?s ?p ?o } GROUP BY ?p",
        &opts(Optimizations::ALL),
    );
    assert!(has_desc(r.plan(), MARK));
    let ty = r
        .test_application_rows()
        .into_iter()
        .find(|row| {
            row[0].as_ref().map(|t| t.to_string())
                == Some("<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>".into())
        })
        .unwrap();
    assert_eq!((int(&ty[1]), int(&ty[2])), (300, 150));
    // the plan names the sets, and the switch turns them off
    let r = run_on(&snap, EXACT[2], &opts(Optimizations::ALL));
    assert!(has_desc(r.plan(), "exact"), "{:#?}", r.plan());
}

fn a_delta_falls_back_until_compaction(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("db"), options()).unwrap();
    load(&s, &films(400), RdfFormat::Turtle);
    s.compact().unwrap();
    check(&s, true);
    let q = EXACT[3];
    let before = same(&s, q, true);
    // a film loses two predicates and gains one no film had: the sets are stale
    update(
        &s,
        "DELETE DATA { ex:f1 ex:p0 1 . ex:f1 ex:p1 1 } ; INSERT DATA { ex:f1 ex:knows ex:f2 . ex:u3 a ex:Film }",
    );
    assert!(!s.snapshot().delta.is_empty());
    let after = same(&s, q, false);
    assert_ne!(before, after);
    check(&s, false);
    // a partial compaction keeps the sets exact
    let rep = s
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Always),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rep.mode, "partial", "{rep:?}");
    assert_eq!(same(&s, q, true), after);
    check(&s, true);
    // and so does a full one, also after a reopen
    update(
        &s,
        "DELETE WHERE { ex:f2 ?p ?o } ; INSERT DATA { ex:f5 ex:brandNew 1 }",
    );
    check(&s, false);
    s.compact().unwrap();
    check(&s, true);
    drop(s);
    let s = Store::open(&dir.path().join("db"), options()).unwrap();
    check(&s, true);
}

crate::store::for_each_layout!(a_delta_falls_back_until_compaction);

#[test]
fn a_transaction_view_falls_back() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, &films(200), RdfFormat::Turtle);
    let head = s.snapshot();
    let mut t = s.write();
    t.insert([
        head.lookup_iri("http://ex.org/f11").unwrap(),
        head.lookup_iri("http://ex.org/p0").unwrap(),
        crate::id::Id::from_i64(99).unwrap(),
        crate::id::Id::DEFAULT_GRAPH,
    ])
    .unwrap();
    let snap = Arc::new(t.view());
    for q in EXACT {
        same_on(&snap, q, false);
    }
    drop(t);
}

#[test]
fn graph_scopes() {
    // named graphs only: the default graph is empty and the union holds every quad
    let mut trig = String::from("@prefix ex: <http://ex.org/> .\n");
    trig.push_str("ex:g1 {\n");
    trig.push_str(&films(150).replace("@prefix ex: <http://ex.org/> .\n", ""));
    trig.push_str("}\nex:g2 { ex:f1 ex:p9 1 . ex:f1 ex:p0 1 . ex:z a ex:Film ; ex:p0 4 . }\n");
    let s = Store::in_memory(StoreOptions::default());
    load(&s, &trig, RdfFormat::TriG);
    let union = |q: &str| {
        q.replace("WHERE {", "WHERE { GRAPH <urn:x-arq:UnionGraph> {")
            .replace(" }", " } }")
    };
    // the default graph has no quad, and the sets count the named ones
    for q in EXACT {
        same(&s, q, false);
    }
    // the union of two graphs: distinct subjects and predicates only, since a triple in
    // both graphs (ex:f1 ex:p0 1) is one solution but two quads
    let distinct = [EXACT[0], EXACT[2], EXACT[6], EXACT[7]];
    for q in distinct {
        let rows = same(&s, &union(q), true);
        assert!(!rows.is_empty(), "{q}");
    }
    let p9 = same(&s, &union(EXACT[0]), true);
    assert!(p9.iter().any(|r| r.contains("p9")), "{p9:?}");
    for q in [EXACT[3], EXACT[4], EXACT[5], EXACT[8]] {
        same(&s, &union(q), false);
    }
    // one named graph that holds every quad: FROM it, or the union, answers every count
    let one = Store::in_memory(StoreOptions::default());
    let mut trig = String::from("@prefix ex: <http://ex.org/> .\nex:g1 {\n");
    trig.push_str(&films(150).replace("@prefix ex: <http://ex.org/> .\n", ""));
    trig.push_str("}\n");
    load(&one, &trig, RdfFormat::TriG);
    for q in EXACT {
        same(&one, &union(q), true);
        same(
            &one,
            &q.replace("WHERE", "FROM <http://ex.org/g1> WHERE"),
            true,
        );
        // another graph's FROM selects no quad of the sets
        same(
            &one,
            &q.replace("WHERE", "FROM <http://ex.org/g2> WHERE"),
            false,
        );
    }
    // quads in the default graph and a named graph: neither scope holds them all
    let mixed = Store::in_memory(StoreOptions::default());
    let mut trig = films(150);
    trig.push_str("ex:g { ex:f1 ex:p9 1 . }\n");
    load(&mixed, &trig, RdfFormat::TriG);
    for q in EXACT {
        same(&mixed, q, false);
        same(&mixed, &union(q), false);
    }
}

#[test]
fn union_default_graph_store() {
    let s = Store::in_memory(StoreOptions {
        union_default_graph: true,
        ..Default::default()
    });
    let mut trig = String::from("@prefix ex: <http://ex.org/> .\nex:g1 {\n");
    trig.push_str(&films(150).replace("@prefix ex: <http://ex.org/> .\n", ""));
    trig.push_str("}\n");
    load(&s, &trig, RdfFormat::TriG);
    check(&s, true);
}

#[test]
fn views_inference_and_history_fall_back() {
    use crate::access::{Caller, GraphAccess, Graphs, Limits, Protection, Rule, TripleRules};
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(
        &dir.path().join("db"),
        StoreOptions {
            history_max_generations: 4,
            ..Default::default()
        },
    )
    .unwrap();
    load(&s, &films(200), RdfFormat::Turtle);
    check(&s, true);
    // RDFS on read: people are films by the domain of ex:knows
    let schema = super::rdfs::RdfsSchema::from_triples(&[oxrdf::Triple::new(
        oxrdf::NamedNode::new_unchecked("http://ex.org/knows"),
        oxrdf::NamedNode::new_unchecked("http://www.w3.org/2000/01/rdf-schema#domain"),
        oxrdf::NamedNode::new_unchecked("http://ex.org/Film"),
    )]);
    let rdfs = Some(Arc::new(super::rdfs::RdfsOnRead::fixed(schema)));
    let on_read = |opt| QueryOptions {
        rdfs: rdfs.clone(),
        ..opts(opt)
    };
    for q in EXACT {
        let fast = run_on(&s.snapshot(), q, &on_read(Optimizations::ALL));
        let slow = run_on(&s.snapshot(), q, &on_read(Optimizations::NONE));
        assert!(!has_desc(fast.plan(), MARK), "{q}: {:#?}", fast.plan());
        assert_eq!(solutions(&fast), solutions(&slow), "{q}");
    }
    let inferred = run_on(&s.snapshot(), EXACT[0], &on_read(Optimizations::ALL));
    assert!(solutions(&inferred).iter().any(|r| r.contains("knows")));
    // a protection hiding a predicate: a masked snapshot
    let protection = Protection {
        name: "hide-p3".into(),
        predicates: Some(vec!["http://ex.org/p3".into()]),
        classes: None,
        subclasses: false,
        graphs: None,
        pattern: None,
        prefixes: Default::default(),
        hide_inferences: false,
    };
    let rules = TripleRules {
        rules: vec![Rule {
            protection: Arc::new(protection),
            read: Graphs::none(),
            write: Graphs::none(),
        }],
        caller: Caller::default(),
        limits: Limits::default(),
    };
    let o = QueryOptions {
        graphs: Some(Arc::new(GraphAccess::with_triples(
            Graphs::All,
            Graphs::All,
            rules,
        ))),
        no_cache: true,
        ..Default::default()
    };
    for q in EXACT {
        let r = run_on(&s.snapshot(), q, &o);
        assert!(!has_desc(r.plan(), MARK), "{q}: {:#?}", r.plan());
        assert!(!solutions(&r).iter().any(|r| r.contains("p3>")), "{q}");
    }
    // a graph view without triple rules answers as the generic operators do
    let o = QueryOptions {
        graphs: Some(Arc::new(GraphAccess::graphs(Graphs::All, Graphs::All))),
        no_cache: true,
        ..Default::default()
    };
    let none = QueryOptions {
        optimizations: Some(Optimizations::NONE),
        ..o.clone()
    };
    for q in EXACT {
        let fast = run_on(&s.snapshot(), q, &o);
        let slow = run_on(&s.snapshot(), q, &none);
        assert_eq!(solutions(&fast), solutions(&slow), "{q}");
    }
    // a past state
    let at = s.head_commit().seq;
    update(&s, "INSERT DATA { ex:f1 ex:fresh 1 . ex:f2 a ex:Person }");
    let (past, _) = s
        .snapshot_at(
            &crate::history::At::Commit(at),
            &crate::history::HistoryOptions::default(),
        )
        .unwrap();
    assert!(past.historical);
    for q in EXACT {
        same_on(&past, q, false);
    }
}

#[test]
fn cursors_answer_from_the_sets() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, &films(300), RdfFormat::Turtle);
    let rows = |text: &str, opt: Optimizations, fallback| -> (Vec<String>, String) {
        let text = format!("{PREFIXES}{SPK}{text}");
        let c = CursorOptions {
            batch_rows: 3,
            fallback,
            ..Default::default()
        };
        let mut cur = select_cursor(s.snapshot(), &text, &opts(opt), &c)
            .unwrap_or_else(|e| panic!("{text}: {e}"));
        let mut out = Vec::new();
        while let Some(b) = cur.next_batch().unwrap() {
            for i in 0..b.len() {
                out.push(format!("{:?}", b.row(i).unwrap()));
            }
        }
        out.sort();
        (out, cur.plan_json().unwrap())
    };
    for q in EXACT {
        let (fast, plan) = rows(q, Optimizations::ALL, FallbackPolicy::RejectMaterialization);
        assert!(plan.contains(MARK), "{q}: {plan}");
        let (slow, _) = rows(q, Optimizations::NONE, FallbackPolicy::AllowMaterialization);
        assert_eq!(fast, slow, "{q}");
    }
}

fn has_cached(p: &PlanInfo) -> bool {
    p.cached || p.children.iter().any(has_cached)
}

/// The result cache keys the class and the measures apart, and a repeated query is
/// answered from it.
#[test]
fn the_result_cache_keeps_classes_apart() {
    let s = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    load(&s, &films(200), RdfFormat::Turtle);
    let cached = QueryOptions::default();
    let a = run_on(&s.snapshot(), EXACT[2], &cached);
    assert!(has_desc(a.plan(), MARK), "{:#?}", a.plan());
    let b = run_on(
        &s.snapshot(),
        &EXACT[2].replace("ex:Film", "ex:Work"),
        &cached,
    );
    let c = run_on(&s.snapshot(), EXACT[3], &cached);
    assert_ne!(solutions(&a), solutions(&b));
    assert_ne!(solutions(&a), solutions(&c));
    for (q, r) in [
        (EXACT[2].to_string(), &a),
        (EXACT[2].replace("ex:Film", "ex:Work"), &b),
        (EXACT[3].to_string(), &c),
    ] {
        let slow = run_on(&s.snapshot(), &q, &opts(Optimizations::NONE));
        assert_eq!(solutions(r), solutions(&slow), "{q}");
    }
    let again = run_on(&s.snapshot(), EXACT[2], &cached);
    assert_eq!(solutions(&again), solutions(&a));
    assert!(has_cached(again.plan()), "{:#?}", again.plan());
    assert!(s.result_cache().hits() > 0);
}

/// Two classes whose IRIs repeat the name of the query's subject variable: the cache
/// renames the generated-looking name inside the IRIs as well as in variable positions,
/// so the plans' texts are one, and the count's key names the class by its id.
#[test]
fn the_result_cache_keeps_classes_with_variable_names_apart() {
    let s = Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    let (a, b) = ("aaaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbbb");
    let mut ttl = String::new();
    for i in 0..20 {
        ttl.push_str(&format!("<urn:a{i}> a <urn:class?{a}> ; <urn:pa> {i} .\n"));
    }
    for i in 0..30 {
        ttl.push_str(&format!(
            "<urn:b{i}> a <urn:class?{b}> ; <urn:pb> {i} ; <urn:pc> {i}, {} .\n",
            i + 100
        ));
    }
    load(&s, &ttl, RdfFormat::Turtle);
    let text = |v: &str| {
        format!(
            "SELECT ?p (COUNT(?{v}) AS ?c) WHERE {{ ?{v} a <urn:class?{v}> . ?{v} ?p ?o }} GROUP BY ?p"
        )
    };
    let cached = QueryOptions::default();
    let first = run_on(&s.snapshot(), &text(a), &cached);
    assert!(has_desc(first.plan(), MARK), "{:#?}", first.plan());
    let other = run_on(&s.snapshot(), &text(b), &cached);
    assert!(has_desc(other.plan(), MARK), "{:#?}", other.plan());
    assert_ne!(solutions(&first), solutions(&other));
    for (v, r) in [(a, &first), (b, &other)] {
        let slow = run_on(&s.snapshot(), &text(v), &opts(Optimizations::NONE));
        assert_eq!(solutions(r), solutions(&slow), "{v}");
    }
    let again = run_on(&s.snapshot(), &text(a), &cached);
    assert_eq!(solutions(&again), solutions(&first));
    assert!(has_cached(again.plan()), "{:#?}", again.plan());
}

/// An application callback registered for `rdf:type` computes the solutions of the
/// class pattern, so the sets do not answer in its place: a callback that refuses every
/// call finds no instance.
#[test]
fn a_callback_for_rdf_type_is_not_answered_by_the_sets() {
    use super::extensions::{
        ArgumentShape, ExtensionRegistry, PropertyContext, PropertyDescriptor, PropertyFunction,
        PropertyInput, PropertyPosition, PropertyStream, ScalarError,
    };
    struct Refuses;
    impl PropertyFunction for Refuses {
        fn open<'q>(
            &self,
            _: PropertyContext<'q>,
            _: PropertyInput,
        ) -> std::result::Result<Box<dyn PropertyStream + 'q>, ScalarError> {
            Err(ScalarError::Expression)
        }
    }
    let s = Store::in_memory(StoreOptions::default());
    load(&s, &films(60), RdfFormat::Turtle);
    let snap = s.snapshot();
    same_on(&snap, EXACT[0], true);
    let mut r = ExtensionRegistry::builder();
    r.register_property(
        PropertyDescriptor::new(
            oxrdf::vocab::rdf::TYPE.as_str(),
            ArgumentShape::Term,
            ArgumentShape::Term,
            vec![PropertyPosition::Object(0)],
            vec![PropertyPosition::Subject(0)],
            Refuses,
        )
        .unwrap(),
    )
    .unwrap();
    let o = QueryOptions {
        extensions: Some(r.build()),
        ..opts(Optimizations::ALL)
    };
    for q in EXACT {
        let r = run_on(&snap, q, &o);
        assert!(!has_desc(r.plan(), MARK), "{q}: {:#?}", r.plan());
        assert!(
            has_op(r.plan(), "RegisteredPropertyFunction"),
            "{q}: {:#?}",
            r.plan()
        );
        // the callback refuses every call, so no instance is found
        assert!(solutions(&r).iter().all(|row| !row.contains("http")), "{q}");
    }
}

/// A class with one instance among many characteristic sets is planned generically: the
/// sets would be searched once per set for one instance's predicates. A subject with
/// many classes keeps them all in one set, whose class items the sum does not read.
#[test]
fn a_selective_class_among_many_sets_is_planned_generically() {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = films(400);
    ttl.push_str("ex:one ex:p0 1 ; ex:p1 2");
    for c in 0..3000 {
        ttl.push_str(&format!(" ; a ex:C{c}"));
    }
    ttl.push_str(" .\n");
    load(&s, &ttl, RdfFormat::Turtle);
    let snap = s.snapshot();
    assert!(snap.generation.stats.charsets.len() > 16);
    for q in EXACT.iter().filter(|q| q.contains("ex:Film")) {
        same_on(&snap, &q.replace("ex:Film", "ex:C7"), false);
    }
    // the films still are answered from the sets, alongside the one large set
    same_on(&snap, EXACT[2], true);
}

/// The class sets answer without reading the instances: on a store whose class has many
/// instances the fast plan reads no index and runs well under the generic plan.
#[test]
fn the_sets_answer_without_a_scan() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s, &films(20_000), RdfFormat::Turtle);
    let snap = s.snapshot();
    for q in [EXACT[0], EXACT[2], EXACT[3]] {
        same_on(&snap, q, true);
        let time = |o: &QueryOptions| {
            (0..5)
                .map(|_| {
                    let t = std::time::Instant::now();
                    run_on(&snap, q, o);
                    t.elapsed()
                })
                .min()
                .unwrap()
        };
        let fast = time(&opts(Optimizations::ALL));
        let without = time(&opts(
            Optimizations::ALL.disable("charset_answers").unwrap(),
        ));
        // generous: the sets touch a few dozen sets, the fallback 20,000 films
        assert!(
            fast < without,
            "{q}: {fast:?} with the sets, {without:?} without"
        );
    }
}
