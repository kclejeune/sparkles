//! `spk:hybridSearch`: a `text:query` ranking and a `spk:vectorSearch` ranking fused by
//! reciprocal rank fusion.

use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{QueryOptions, query};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::text::TextConfig;

const DATA: &str = r#"
@prefix ex: <http://example.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix spk: <urn:x-sparkles:> .
ex:a a ex:Doc ; rdfs:label "brown fox" ; ex:emb "[1, 0]"^^spk:vector .
ex:b a ex:Doc ; rdfs:label "brown bear" ; ex:emb "[0.8, 0.6]"^^spk:vector .
ex:c rdfs:label "red fox" ; ex:emb "[0, 1]"^^spk:vector .
ex:d a ex:Doc ; ex:emb "[0.6, 0.8]"^^spk:vector .
ex:e rdfs:label "brown" .
ex:g1 { ex:x rdfs:label "brown" ; ex:emb "[1, 0]"^^spk:vector . }
ex:g2 { ex:x rdfs:label "brown fox" . }
"#;

const P: &str = "PREFIX ex: <http://example.org/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> PREFIX spk: <urn:x-sparkles:> ";

fn store(cfg: Option<TextConfig>) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        DATA.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    if let Some(cfg) = cfg {
        s.enable_text(cfg).unwrap();
    }
    s
}

/// Rows in result order as "name value …", numbers to 6 digits.
fn rows(s: &Store, q: &str) -> Vec<String> {
    rows_with_options(s, q, &QueryOptions::default())
}

fn rows_with_options(s: &Store, q: &str, options: &QueryOptions) -> Vec<String> {
    let r = query(s.snapshot(), &format!("{P}{q}"), options).unwrap_or_else(|e| panic!("{q}: {e}"));
    r.rows()
        .unwrap()
        .iter()
        .map(|row| row.values().to_vec())
        .collect::<Vec<_>>()
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|t| match t {
                    None => "-".to_string(),
                    Some(oxrdf::Term::NamedNode(n)) => {
                        n.as_str().rsplit('/').next().unwrap().into()
                    }
                    Some(oxrdf::Term::Literal(l)) => match l.value().parse::<f64>() {
                        Ok(x) => format!("{}", (x * 1e6).round() / 1e6),
                        Err(_) => l.value().to_string(),
                    },
                    Some(t) => t.to_string(),
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

fn err(s: &Store, q: &str) -> String {
    query(s.snapshot(), &format!("{P}{q}"), &QueryOptions::default())
        .err()
        .unwrap_or_else(|| panic!("{q}: no error"))
        .to_string()
}

fn r6(x: f64) -> String {
    format!("{}", (x * 1e6).round() / 1e6)
}

/// A hybrid call in the default graph with the given text list, vector list and rest.
fn hybrid(text: &str, vector: &str, rest: &str) -> String {
    format!(
        "SELECT ?s ?score ?tr ?vr {{ (?s ?score ?tr ?vr) spk:hybridSearch (({text}) ({vector}) {rest}) }} ORDER BY DESC(?score) ?s"
    )
}

#[test]
fn fuses_both_rankings_with_missing_items() {
    let s = store(Some(TextConfig::default()));
    // text "brown": e first (the shortest literal), a and b tie; vector [1,0]: a, b, d, c
    let r = rows(
        &s,
        &hybrid("rdfs:label \"brown\"", "ex:emb \"[1,0]\"^^spk:vector", ""),
    );
    let k = 60.0;
    assert_eq!(
        r,
        [
            format!("a {} 2 1", r6(1.0 / (k + 2.0) + 1.0 / (k + 1.0))),
            format!("b {} 2 2", r6(2.0 / (k + 2.0))),
            // only in the text ranking, or only in the vector ranking: one rank unbound
            format!("e {} 1 -", r6(1.0 / (k + 1.0))),
            format!("d {} - 3", r6(1.0 / (k + 3.0))),
            format!("c {} - 4", r6(1.0 / (k + 4.0))),
        ]
    );
    // the result joins like any other pattern
    assert_eq!(
        rows(
            &s,
            "SELECT ?s { ?s a ex:Doc . (?s ?score) spk:hybridSearch ((rdfs:label \"brown\") (ex:emb \"[1,0]\"^^spk:vector)) } ORDER BY DESC(?score)"
        ),
        ["a", "b", "d"]
    );
    // a plain query string is the text list without predicates
    assert_eq!(
        rows(
            &s,
            "SELECT ?s { (?s ?score) spk:hybridSearch (\"brown\" (ex:emb \"[1,0]\"^^spk:vector) 2) } ORDER BY DESC(?score)"
        ),
        ["a", "b"]
    );
    // the plan names both searches and the fusion
    let (_, info) = sparkles_core::sparql::explain(
        s.snapshot(),
        &format!(
            "{P}{}",
            hybrid("rdfs:label \"brown\"", "ex:emb \"[1,0]\"^^spk:vector", "")
        ),
        &QueryOptions::default(),
    )
    .unwrap();
    let plan = serde_json::to_string(&info).unwrap();
    assert!(plan.contains("HybridSearch"), "{plan}");
    assert!(plan.contains("brown") && plan.contains("rrf 60"), "{plan}");
    assert!(!plan.contains("spkhybrid"), "{plan}");
    // inside OPTIONAL
    assert_eq!(
        rows(
            &s,
            "SELECT ?s ?tr { ?s a ex:Doc OPTIONAL { (?s ?score ?tr) spk:hybridSearch ((rdfs:label \"bear\") (ex:emb \"[0,1]\"^^spk:vector 1)) } } ORDER BY ?s"
        ),
        ["a -", "b 1", "d -"]
    );
}

#[test]
fn ties_share_ranks_and_break_by_term() {
    let s = store(Some(TextConfig::default()));
    // vector [0,1]: c, d, b, a; text "brown": e, then a and b tied
    let q = hybrid("rdfs:label \"brown\"", "ex:emb \"[0,1]\"^^spk:vector", "");
    let r = rows(&s, &q);
    assert_eq!(r[0], format!("b {} 2 3", r6(1.0 / 62.0 + 1.0 / 63.0)));
    assert_eq!(r[1], format!("a {} 2 4", r6(1.0 / 62.0 + 1.0 / 64.0)));
    // c (vector rank 1) and e (text rank 1) tie on the fused score
    assert!(
        r[2..4].iter().any(|x| x.starts_with("c ")) && r[2..4].iter().any(|x| x.starts_with("e ")),
        "{r:?}"
    );
    assert_eq!(r[2].split(' ').nth(1), r[3].split(' ').nth(1));
    // a limit that cuts between them keeps the same one every time
    let cut = |s: &Store| {
        rows(
            s,
            "SELECT ?s { (?s ?score) spk:hybridSearch ((rdfs:label \"brown\") (ex:emb \"[0,1]\"^^spk:vector) 3) }",
        )
    };
    let first = cut(&s);
    assert_eq!(first.len(), 3);
    for _ in 0..5 {
        assert_eq!(cut(&s), first);
    }
}

#[test]
fn depths_limits_and_options() {
    let s = store(Some(TextConfig::default()));
    // the text list's limit and the vector list's k are their depths
    assert_eq!(
        sorted(rows(
            &s,
            &hybrid(
                "rdfs:label \"brown\" 1",
                "ex:emb \"[1,0]\"^^spk:vector 2",
                ""
            )
        )),
        [
            format!("a {} - 1", r6(1.0 / 61.0)),
            format!("b {} - 2", r6(1.0 / 62.0)),
            format!("e {} 1 -", r6(1.0 / 61.0)),
        ]
    );
    // the limit counts subjects
    let q = hybrid("rdfs:label \"brown\"", "ex:emb \"[1,0]\"^^spk:vector", "2");
    assert_eq!(rows(&s, &q).len(), 2);
    // rrf:0 scores 1 / rank; a weight of 0 keeps the list's subjects, with nothing from it
    assert_eq!(
        rows(
            &s,
            &hybrid(
                "rdfs:label \"brown\"",
                "ex:emb \"[1,0]\"^^spk:vector",
                "\"rrf:0\" \"weights:0,2\""
            )
        ),
        [
            "a 2 2 1".to_string(),
            "b 1 2 2".into(),
            format!("d {} - 3", r6(2.0 / 3.0)),
            "c 0.5 - 4".into(),
            "e 0 1 -".into(),
        ]
    );
    // euclidean: a lower distance ranks first
    assert_eq!(
        rows(
            &s,
            &hybrid(
                "rdfs:label \"nothing\"",
                "ex:emb \"[1,0]\"^^spk:vector 4 \"metric:euclidean\"",
                ""
            )
        )
        .iter()
        .map(|r| r.split(' ').next().unwrap().to_string())
        .collect::<Vec<_>>(),
        ["a", "b", "d", "c"]
    );
    // a constant subject keeps its row of the fused ranking
    assert_eq!(
        rows(
            &s,
            "SELECT ?score ?tr ?vr { (ex:b ?score ?tr ?vr) spk:hybridSearch ((rdfs:label \"brown\") (ex:emb \"[1,0]\"^^spk:vector) 1) }"
        ),
        [format!("{} 2 2", r6(2.0 / 62.0))]
    );
    // an entity query, and options of the vector list
    assert_eq!(
        rows(
            &s,
            "SELECT ?s ?vr { (?s ?score [] ?vr) spk:hybridSearch ((rdfs:label \"zebra\") (ex:emb ex:a 2 \"exact:true\")) } ORDER BY ?vr"
        ),
        ["a 1", "b 2"]
    );
}

#[test]
fn several_hits_of_a_subject_and_graphs() {
    let s = store(Some(TextConfig::default()));
    // under GRAPH ?g the rankings are per subject and graph
    assert_eq!(
        rows(
            &s,
            "SELECT ?s ?g ?tr ?vr { GRAPH ?g { (?s ?score ?tr ?vr) spk:hybridSearch ((rdfs:label \"brown\") (ex:emb \"[1,0]\"^^spk:vector)) } } ORDER BY DESC(?score)"
        ),
        ["x g1 1 1", "x g2 2 -"]
    );
    // a subject with several matching literals takes its best rank, once
    let multi = Store::in_memory(StoreOptions::default());
    multi
        .load(&[Source::from_bytes(
            br#"@prefix ex: <http://example.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix spk: <urn:x-sparkles:> .
ex:m rdfs:label "brown" ; rdfs:comment "a brown and brown bear in brown woods" ; ex:emb "[0, 1]"^^spk:vector .
ex:n rdfs:label "brown dog" ; ex:emb "[1, 0]"^^spk:vector .
"#
            .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    multi.enable_text(TextConfig::default()).unwrap();
    let r = rows(
        &multi,
        &hybrid("\"brown\"", "ex:emb \"[1,0]\"^^spk:vector", ""),
    );
    assert_eq!(r.len(), 2, "{r:?}");
    assert!(
        r.contains(&format!("m {} 1 2", r6(1.0 / 61.0 + 1.0 / 62.0))),
        "{r:?}"
    );
    assert!(
        r.contains(&format!("n {} 2 1", r6(1.0 / 62.0 + 1.0 / 61.0))),
        "{r:?}"
    );
}

#[test]
fn budgets_and_errors() {
    // a depth above maxHits counts as none: more hits than maxHits is a budget error
    let s = store(Some(TextConfig {
        max_hits: 2,
        ..Default::default()
    }));
    let e = err(
        &s,
        &hybrid("rdfs:label \"brown\"", "ex:emb \"[1,0]\"^^spk:vector", ""),
    );
    assert!(e.contains("budget") || e.contains("limit"), "{e}");
    assert_eq!(
        rows(
            &s,
            &hybrid("rdfs:label \"brown\" 2", "ex:emb \"[1,0]\"^^spk:vector", "")
        )
        .len(),
        5,
        "e and one of a and b by text, a to d by vector"
    );
    let s = store(Some(TextConfig::default()));
    let v = "ex:emb \"[1,0]\"^^spk:vector";
    for (q, msg) in [
        (hybrid("\"brown\"", v, "0"), "limit"),
        (hybrid("\"brown\"", v, "10001"), "limit"),
        (
            hybrid("\"brown\"", "ex:emb \"[1,0]\"^^spk:vector 10001", ""),
            "k must be",
        ),
        (hybrid("\"brown\"", v, "\"rrf:-1\""), "rrf"),
        (hybrid("\"brown\"", v, "\"weights:1\""), "weights"),
        (hybrid("\"brown\"", v, "\"weights:0,0\""), "weights"),
        (hybrid("\"brown\"", v, "\"what:1\""), "unexpected"),
        (hybrid("\"brown\"", v, "3 3"), "twice"),
        (hybrid("\"brown\" \"highlight:\"", v, ""), "highlight"),
        (
            hybrid(
                "\"brown\"",
                "ex:emb \"[1,0]\"^^spk:vector \"candidates:join\"",
                "",
            ),
            "candidates:join",
        ),
        (hybrid("\"brown\"", "ex:emb", ""), "vector list"),
        (hybrid("\"brown\" ?x", v, ""), "constants"),
        (
            "SELECT ?s { (?s ?score) spk:hybridSearch ((\"brown\") (ex:emb ?q)) }".into(),
            "vector query variable ?q is not bound",
        ),
        (
            "SELECT ?s { (?s ?score) spk:hybridSearch ((rdfs:label ?t) (ex:emb ?q)) }".into(),
            "text query variable ?t is not bound",
        ),
        (
            "SELECT ?s { (?s ?score) spk:hybridSearch (\"brown\" \"x\") }".into(),
            "expected",
        ),
        (
            "SELECT ?s { (?s 1) spk:hybridSearch (\"brown\" (ex:emb \"[1,0]\"^^spk:vector)) }"
                .into(),
            "must be a variable",
        ),
    ] {
        let e = err(&s, &q);
        assert!(e.contains(msg), "{q}: {e}");
    }
    // without a full-text index
    let plain = store(None);
    let e = err(&plain, &hybrid("\"brown\"", v, ""));
    assert!(e.contains("no full-text index"), "{e}");
}

/// Query values bound by the group: one fusion per value (or pair of values), each the
/// fusion its constants give; `candidates:join` ranks only the group's subjects.
#[test]
fn queries_bound_by_the_group() {
    let s = store(Some(TextConfig::default()));
    for v in ["\"[1,0]\"^^spk:vector", "\"[0,1]\"^^spk:vector", "ex:d"] {
        let constant = rows(&s, &hybrid("\"brown\"", &format!("ex:emb {v} 3"), "3"));
        let bound = rows(
            &s,
            &format!(
                "SELECT ?s ?score ?tr ?vr {{ VALUES ?q {{ {v} }} (?s ?score ?tr ?vr) spk:hybridSearch ((\"brown\") (ex:emb ?q 3) 3) }} ORDER BY DESC(?score) ?s"
            ),
        );
        assert_eq!(bound, constant, "{v}");
    }
    for t in ["brown", "fox", "red OR bear"] {
        let constant = rows(
            &s,
            &hybrid(
                &format!("rdfs:label \"{t}\""),
                "ex:emb \"[1,0]\"^^spk:vector",
                "4",
            ),
        );
        let bound = rows(
            &s,
            &format!(
                "SELECT ?s ?score ?tr ?vr {{ VALUES ?t {{ \"{t}\" }} (?s ?score ?tr ?vr) spk:hybridSearch ((rdfs:label ?t) (ex:emb \"[1,0]\"^^spk:vector) 4) }} ORDER BY DESC(?score) ?s"
            ),
        );
        assert_eq!(bound, constant, "{t}");
    }
    // several pairs at once: each row gets its own pair's fusion
    let r = rows(
        &s,
        "SELECT ?t ?s { VALUES (?t ?q) { (\"brown\" \"[1,0]\"^^spk:vector) (\"red\" \"[0,1]\"^^spk:vector) } \
         (?s ?score) spk:hybridSearch ((?t) (ex:emb ?q 1) 1) }",
    );
    assert_eq!(sorted(r), ["brown a", "red c"]);
    // a value that is not a string or a vector matches nothing in that list
    let r = rows(
        &s,
        "SELECT ?s ?tr ?vr { VALUES ?t { 7 } (?s ?score ?tr ?vr) spk:hybridSearch ((?t) (ex:emb \"[0,1]\"^^spk:vector 1) 2) }",
    );
    assert_eq!(r, ["c - 1"]);
    // candidates:join: the vector ranking among the documents only
    let r = rows(
        &s,
        "SELECT ?s ?tr ?vr { ?s a ex:Doc . (?s ?score ?tr ?vr) spk:hybridSearch ((\"brown\") (ex:emb \"[0,1]\"^^spk:vector 2 \"candidates:join\") 5) } ORDER BY ?s",
    );
    assert_eq!(
        r,
        ["a 2 -", "b 2 2", "d - 1"],
        "e is first by text, but not a document"
    );
    let plan = query(
        s.snapshot(),
        &format!(
            "{P}SELECT ?s {{ VALUES ?q {{ \"[1,0]\"^^spk:vector \"[0,1]\"^^spk:vector }} (?s ?score) spk:hybridSearch ((\"brown\") (ex:emb ?q)) }}"
        ),
        &QueryOptions::default(),
    )
    .unwrap()
    .plan()
    .clone();
    fn has(p: &sparkles_core::sparql::PlanInfo, needle: &str) -> bool {
        p.description.contains(needle) || p.children.iter().any(|c| has(c, needle))
    }
    assert!(has(&plan, "[2 fusions]"), "{plan:#?}");
}

#[test]
fn masked_rankings_and_outer_pages_match_the_visible_documents() {
    use sparkles_core::access::{GraphAccess, Graphs, Protection, Rule, TripleRules};
    use std::sync::Arc;

    let s = store(Some(TextConfig::default()));
    // Mask the best text hit (e) and the best vector hit (c) before either
    // ranking takes its depth. The remaining labels of a and b tie.
    let docs = Protection {
        name: "documents".into(),
        predicates: None,
        classes: None,
        subclasses: false,
        graphs: None,
        pattern: Some("?s a <http://example.org/Doc>".into()),
        prefixes: Default::default(),
        hide_inferences: false,
    };
    let access = GraphAccess::with_triples(
        Graphs::All,
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(docs),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Default::default(),
            limits: Default::default(),
        },
    );
    let opts = QueryOptions {
        graphs: Some(Arc::new(access)),
        no_cache: true,
        ..Default::default()
    };
    let q = hybrid(
        "rdfs:label \"brown\" 2",
        "ex:emb \"[0,1]\"^^spk:vector 3",
        "3",
    );
    let expected = [
        format!("b {} 1 2", r6(1.0 / 61.0 + 1.0 / 62.0)),
        format!("a {} 1 3", r6(1.0 / 61.0 + 1.0 / 63.0)),
        format!("d {} - 1", r6(1.0 / 61.0)),
    ];
    assert_eq!(rows_with_options(&s, &q, &opts), expected);
    for (offset, limit) in [(0, 1), (1, 2), (2, 2), (3, 1)] {
        let page = format!("{q} LIMIT {limit} OFFSET {offset}");
        assert_eq!(
            rows_with_options(&s, &page, &opts),
            expected[offset..(offset + limit).min(expected.len())],
            "{page}"
        );
    }
}

#[test]
fn unbound_query_rows_never_inherit_another_fusion() {
    let s = store(Some(TextConfig::default()));
    assert_eq!(
        rows(
            &s,
            r#"SELECT ?s { VALUES ?q { "[1,0]"^^spk:vector UNDEF }
               (?s ?score) spk:hybridSearch (("brown") (ex:emb ?q 1) 1) }"#,
        ),
        ["a"]
    );
    let values = r#""[1,0]"^^spk:vector UNDEF "#.repeat(10);
    let mut cursor = sparkles_core::sparql::select_cursor(
        s.snapshot(),
        &format!(
            r#"{P}SELECT ?s {{ VALUES ?q {{ {values} }}
               (?s ?score) spk:hybridSearch (("brown") (ex:emb ?q 1) 1) }}"#
        ),
        &QueryOptions::default(),
        &sparkles_core::sparql::CursorOptions {
            batch_rows: 3,
            ..Default::default()
        },
    )
    .unwrap();
    let mut count = 0;
    while let Some(batch) = cursor.next_batch().unwrap() {
        count += batch.len();
    }
    assert_eq!(count, 10);

    // A missing subject still joins every hit for its pair. A missing query
    // value excludes the row from both candidate selection and the rejoin.
    let q = r#"SELECT ?n ?s ?vr {
        VALUES (?n ?s ?t ?q) {
            (1 ex:b "zzz" "[1,0]"^^spk:vector)
            (2 UNDEF "zzz" "[1,0]"^^spk:vector)
            (3 ex:a UNDEF "[1,0]"^^spk:vector)
            (4 UNDEF "zzz" UNDEF)
            (5 ex:c "zzz" "[0,1]"^^spk:vector)
            (6 UNDEF UNDEF UNDEF)
            (7 ex:b "zzz" "[1,0]"^^spk:vector)
        }
        (?s ?score ?tr ?vr) spk:hybridSearch ((?t) (ex:emb ?q 2 "candidates:join") 2)
    } ORDER BY ?n"#;
    assert_eq!(rows(&s, q), ["1 b 1", "2 b 1", "5 c 1", "7 b 1"]);
}

/// Rows of the group that repeat a pair of query values add no hits to its rankings. Each
/// of them still joins with the pair's fused rows.
#[test]
fn repeated_bindings_keep_ranks_ties_and_multiplicities() {
    let s = store(Some(TextConfig::default()));
    let vector = "\"[0.8,0.6]\"^^spk:vector";
    let select = "SELECT ?s ?score ?tr ?vr";
    let exact = |q: &str| {
        let r = query(s.snapshot(), &format!("{P}{q}"), &QueryOptions::default()).unwrap();
        sorted(
            r.rows()
                .unwrap()
                .iter()
                .map(|row| format!("{:?}", row.values()))
                .collect(),
        )
    };
    for (values, call) in [
        // a variable vector, and a variable text query with it
        (
            format!("VALUES ?q {{ {vector} }}"),
            "((\"brown\") (ex:emb ?q 4) 5)",
        ),
        (
            format!("VALUES (?t ?q) {{ (\"brown\" {vector}) }}"),
            "((?t) (ex:emb ?q 4) 5 \"weights:1,0.5\")",
        ),
        (
            "VALUES ?q { ex:d }".into(),
            "((\"fox\") (ex:emb ?q \"metric:euclidean\") 5)",
        ),
        // candidates that repeat, and one that is in neither ranking
        (
            "VALUES ?s { ex:b ex:a ex:b ex:d ex:zzz ex:a }".into(),
            "((\"brown\") (ex:emb \"[0,1]\"^^spk:vector 3 \"candidates:join\") 5)",
        ),
        // an unbound candidate joins every hit and adds no candidate
        (
            "VALUES ?s { ex:b UNDEF ex:d UNDEF }".into(),
            "((\"brown\") (ex:emb \"[0,1]\"^^spk:vector 3 \"candidates:join\") 5)",
        ),
        (
            format!(
                "VALUES (?s ?q) {{ (ex:b {vector}) (ex:a {vector}) (ex:b ex:d) (UNDEF ex:d) }}"
            ),
            "((\"brown\") (ex:emb ?q 3 \"candidates:join\") 5)",
        ),
    ] {
        let search = format!("(?s ?score ?tr ?vr) spk:hybridSearch {call}");
        let once = exact(&format!("{select} {{ {values} {search} }}"));
        assert!(!once.is_empty(), "{call}");
        for copies in [2, 40] {
            let n = (0..copies).map(|i| i.to_string()).collect::<Vec<_>>();
            let text = format!(
                "{select} {{ {values} VALUES ?n {{ {} }} {search} }}",
                n.join(" ")
            );
            let expected = once
                .iter()
                .flat_map(|row| std::iter::repeat_n(row.clone(), copies))
                .collect::<Vec<_>>();
            assert_eq!(exact(&text), expected, "{copies} copies: {call}");
            let mut cursor = sparkles_core::sparql::select_cursor(
                s.snapshot(),
                &format!("{P}{text}"),
                &QueryOptions::default(),
                &sparkles_core::sparql::CursorOptions {
                    batch_rows: 7,
                    ..Default::default()
                },
            )
            .unwrap();
            let mut actual = Vec::new();
            while let Some(batch) = cursor.next_batch().unwrap() {
                actual.extend(
                    (0..batch.len()).map(|i| format!("{:?}", batch.row(i).unwrap().values())),
                );
            }
            assert_eq!(sorted(actual), expected, "cursor: {text}");
        }
    }
    // tied vector scores share a rank whatever order the candidates are given in
    let tied = |order: &str| {
        rows(
            &s,
            &format!(
                "SELECT ?s ?vr {{ VALUES ?s {{ {order} }} (?s ?score ?tr ?vr) spk:hybridSearch \
                 ((\"zzz\") (ex:emb \"[1,1]\"^^spk:vector 4 \"candidates:join\") 5) }} ORDER BY ?s"
            ),
        )
    };
    assert_eq!(tied("ex:a ex:b ex:c ex:d"), ["a 3", "b 1", "c 3", "d 1"]);
    assert_eq!(
        tied("ex:d ex:c ex:b ex:a ex:c"),
        ["a 3", "b 1", "c 3", "c 3", "d 1"]
    );
}

/// Pairs of query values that repeat a text or a vector give each pair its own fusion,
/// with the rankings reused (no budget) and searched again (a memory budget).
#[test]
fn repeated_query_values_across_pairs_match_single_calls() {
    let s = store(Some(TextConfig::default()));
    let texts = ["brown", "fox", "red"];
    let vectors = ["[1,0]", "[0,1]", "[0.8,0.6]"];
    let mut pairs = Vec::new();
    let mut expected = Vec::new();
    for (i, t) in texts.iter().enumerate() {
        for v in vectors.iter().skip(i % 2) {
            pairs.push(format!("(\"{t}\" \"{v}\"^^spk:vector)"));
            let one = rows(
                &s,
                &format!(
                    "SELECT ?s ?score ?tr ?vr {{ (?s ?score ?tr ?vr) spk:hybridSearch \
                     ((\"{t}\") (ex:emb \"{v}\"^^spk:vector 3) 4) }}"
                ),
            );
            expected.extend(one.into_iter().map(|row| format!("{t} {v} {row}")));
        }
    }
    let text = format!(
        "{P}SELECT (CONCAT(?t, \" \", STR(?q)) AS ?pair) ?s ?score ?tr ?vr {{ \
         VALUES (?t ?q) {{ {} }} (?s ?score ?tr ?vr) spk:hybridSearch ((?t) (ex:emb ?q 3) 4) }}",
        pairs.join(" ")
    );
    let expected = sorted(expected);
    assert_eq!(sorted(rows(&s, text.strip_prefix(P).unwrap())), expected);
    let limited = query(
        s.snapshot(),
        &text,
        &QueryOptions {
            max_memory_bytes: Some(4 << 20),
            ..Default::default()
        },
    )
    .unwrap();
    let unlimited = query(s.snapshot(), &text, &QueryOptions::default()).unwrap();
    let exact = |result: &sparkles_core::sparql::QueryResult| {
        sorted(
            result
                .rows()
                .unwrap()
                .iter()
                .map(|row| format!("{:?}", row.values()))
                .collect(),
        )
    };
    assert_eq!(exact(&limited), exact(&unlimited));
}

/// The intermediate vector hits do not grow with the rows that repeat a query value, so
/// they stay within a row budget that holds the answer.
#[test]
fn repeated_bindings_do_not_multiply_the_vector_hits() {
    let s = Store::in_memory(StoreOptions::default());
    let mut data = String::from("@prefix spk: <urn:x-sparkles:> .\n");
    for i in 0..100 {
        data += &format!(
            "<urn:s{i}> <http://www.w3.org/2000/01/rdf-schema#label> \"fox\" ; <http://example.org/emb> \"[1, {i}]\"^^spk:vector .\n"
        );
    }
    s.load(&[Source::from_bytes(data.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();
    s.enable_text(TextConfig::default()).unwrap();
    let n = (0..100)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let text = format!(
        "{P}SELECT ?n ?s {{ VALUES ?q {{ \"[1,0]\"^^spk:vector }} VALUES ?n {{ {n} }} \
         (?s ?score) spk:hybridSearch ((\"fox\") (ex:emb ?q 100) 2) }}"
    );
    let r = query(
        s.snapshot(),
        &text,
        &QueryOptions {
            max_rows: Some(1_000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r.len(), 200);
    fn hits(p: &sparkles_core::sparql::PlanInfo) -> Option<u64> {
        p.counters
            .as_ref()
            .and_then(|c| c.get("vectorHits"))
            .and_then(|v| v.as_u64())
            .or_else(|| p.children.iter().find_map(hits))
    }
    assert_eq!(hits(r.plan()), Some(100));
    for query_text in [
        text.replace("ex:emb", "ex:unknown"),
        text.replace("\"[1,0]\"^^spk:vector", "ex:unknown"),
    ] {
        let r = query(s.snapshot(), &query_text, &QueryOptions::default()).unwrap();
        assert_eq!(r.len(), 200);
        assert_eq!(hits(r.plan()), Some(0), "{query_text}");
    }
}
