//! Schema discovery and profiling under graph-level and triple-level access views.

use sparkles_core::access::{
    Caller, GraphAccess, GraphRule, Graphs, Limits, Protection, Rule, TripleRules,
};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::update::update;
use sparkles_core::store::{Store, StoreOptions};
use std::sync::Arc;

const PREFIXES: &str = "@prefix ex: <http://ex/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix spk: <urn:x-sparkles:> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
";

const INFERRED: &str = "urn:x-sparkles:inferred";
const EX: &str = "http://ex/";

const BASE: &[(&str, &str)] = &[
    (
        "",
        r#"ex:s0 a ex:C1 ; ex:p ex:s1 ; rdfs:label "fox in the default" ; ex:n 1 .
           ex:s1 ex:p ex:s2 ."#,
    ),
    (
        "http://ex/a/1",
        r#"ex:s1 a ex:C1 ; ex:p ex:s3 ; rdfs:label "brown fox one" ; ex:n 2 ;
             ex:emb "[1, 0, 0]"^^spk:vector .
           ex:s3 ex:p ex:s4 .
           ex:pt1 geo:asWKT "POINT(1 1)"^^geo:wktLiteral ."#,
    ),
    (
        "http://ex/a/2",
        r#"ex:s2 a ex:C2 ; ex:p ex:s0 ; ex:q "x" ; rdfs:label "quick fox two" ;
             ex:emb "[0.9, 0.1, 0]"^^spk:vector .
           ex:s0 a ex:C1 ."#,
    ),
    (
        "http://ex/b/1",
        r#"ex:s4 a ex:C1 , ex:C2 ; ex:p ex:s5 ; ex:secret "hidden" ; ex:n 3 ;
             rdfs:label "hidden fox bee" ; ex:emb "[1, 0, 0]"^^spk:vector .
           ex:s2 ex:p ex:s4 .
           ex:s1 ex:p ex:s3 .
           ex:s0 a ex:C2 .
           ex:pt2 geo:asWKT "POINT(2 2)"^^geo:wktLiteral ."#,
    ),
    (INFERRED, r#"ex:s4 a ex:C3 . ex:s0 ex:q "inferred" ."#),
    (
        "_:bg",
        r#"ex:s5 ex:p ex:s0 ; rdfs:label "fox in a blank graph" ."#,
    ),
];

const DELTA_INSERT: &[(&str, &str)] = &[
    (
        "http://ex/b/1",
        "ex:s6 a ex:C1 ; ex:p ex:s0 . ex:s0 ex:p ex:s6 .",
    ),
    (
        "http://ex/a/1",
        "ex:s6 a ex:C2 . ex:s5 a ex:C1 . ex:s6 ex:n 4 .",
    ),
    ("", r#"ex:s6 ex:q "d" ."#),
    ("http://ex/b/2", "ex:s0 a ex:C1 ."),
];
const DELTA_DELETE: &[(&str, &str)] = &[
    ("http://ex/a/2", r#"ex:s2 ex:q "x" ."#),
    ("http://ex/b/1", "ex:s4 a ex:C2 ."),
];

const SPARQL_PREFIXES: &str = "PREFIX ex: <http://ex/> \
    PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> \
    PREFIX spk: <urn:x-sparkles:> \
    PREFIX text: <http://jena.apache.org/text#> \
    PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
    PREFIX geof: <http://www.opengis.net/def/function/geosparql/> ";

fn trig(parts: &[(&str, &str)], keep: &dyn Fn(&str) -> bool) -> String {
    let mut s = PREFIXES.to_string();
    for (g, body) in parts.iter().filter(|(g, _)| keep(g)) {
        match *g {
            "" => s.push_str(body),
            g if g.starts_with("_:") => s.push_str(&format!("{g} {{ {body} }}")),
            g => s.push_str(&format!("<{g}> {{ {body} }}")),
        }
        s.push('\n');
    }
    s
}

fn data_block(parts: &[(&str, &str)], keep: &dyn Fn(&str) -> bool) -> String {
    parts
        .iter()
        .filter(|(g, _)| keep(g))
        .map(|(g, body)| match *g {
            "" => body.to_string(),
            g => format!("GRAPH <{g}> {{ {body} }}"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn store(keep: &dyn Fn(&str) -> bool, union: bool) -> Store {
    let s = Store::in_memory(StoreOptions {
        union_default_graph: union,
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    s.load(&[Source::from_bytes(
        trig(BASE, keep).into_bytes(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    s.compact().unwrap();
    let ins = data_block(DELTA_INSERT, keep);
    if !ins.is_empty() {
        update(
            &s,
            &format!("{SPARQL_PREFIXES} INSERT DATA {{ {ins} }}"),
            &QueryOptions::default(),
        )
        .unwrap();
    }
    let del = data_block(DELTA_DELETE, keep);
    if !del.is_empty() {
        update(
            &s,
            &format!("{SPARQL_PREFIXES} DELETE DATA {{ {del} }}"),
            &QueryOptions::default(),
        )
        .unwrap();
    }
    s
}

fn view(names: &[&str]) -> Arc<GraphAccess> {
    let r = Graphs::Only(GraphRule::new(names, &[INFERRED]));
    Arc::new(GraphAccess {
        read: r.clone(),
        write: r,
        triples: None,
        views: Default::default(),
    })
}

fn prot(name: &str) -> Protection {
    Protection {
        name: name.into(),
        predicates: None,
        classes: None,
        subclasses: true,
        graphs: None,
        pattern: None,
        prefixes: [("ex".to_string(), EX.to_string())].into(),
        hide_inferences: false,
    }
}

fn salaries() -> Protection {
    let mut p = prot("salaries");
    p.predicates = Some(vec![format!("{EX}salary")]);
    p
}

fn fixture() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        r#"
        <http://ex/alice> <http://ex/salary> "100"^^<http://www.w3.org/2001/XMLSchema#integer> .
        <http://ex/alice> <http://ex/name> "Alice" .
        <http://ex/bob> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex/InPatient> .
        <http://ex/bob> <http://ex/name> "Bob" .
        <http://ex/InPatient> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex/Patient> .
        <http://ex/d1> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex/Doc> .
        <http://ex/d1> <http://ex/owner> "carol" .
        <http://ex/d1> <http://ex/title> "Carol's" .
        <http://ex/d2> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex/Doc> .
        <http://ex/d2> <http://ex/owner> "dave" .
        <http://ex/d2> <http://ex/title> "Dave's" .
        <http://ex/bob> <http://ex/salary> "200"^^<http://www.w3.org/2001/XMLSchema#integer> <http://ex/g> .
        "#
        .as_bytes()
        .to_vec(),
        RdfFormat::NQuads,
        None,
    )])
    .unwrap();
    s
}

fn writer(protections: &[(Protection, Graphs, Graphs)], user: &str) -> QueryOptions {
    let rules = TripleRules {
        rules: protections
            .iter()
            .map(|(p, read, write)| Rule {
                protection: Arc::new(p.clone()),
                read: read.clone(),
                write: write.clone(),
            })
            .collect(),
        caller: Caller {
            user: Some(user.into()),
            ..Default::default()
        },
        limits: Limits::default(),
    };
    QueryOptions {
        graphs: Some(Arc::new(GraphAccess::with_triples(
            Graphs::All,
            Graphs::All,
            rules,
        ))),
        ..Default::default()
    }
}

#[test]
fn schema_reports_cover_the_view() {
    use sparkles_schema::{GraphSelection, SchemaError, SchemaOptions, SchemaReport, discover};
    let full = store(&|_| true, false);
    let keep = |g: &str| g.is_empty() || g.starts_with("http://ex/a/");
    let expected = store(&keep, false);
    let v = view(&["default", "http://ex/a/*"]);
    for sel in ["union", "default", "http://ex/a/1"] {
        let sel = GraphSelection::parse(sel).unwrap();
        let got = discover(
            &full.snapshot(),
            &SchemaOptions {
                graph: sel.clone(),
                graphs: Some(v.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let want = discover(
            &expected.snapshot(),
            &SchemaOptions {
                graph: sel.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        let j = |r: &SchemaReport| {
            serde_json::json!({
                "triples": r.totals.triples,
                "classes": r.classes,
                "predicates": r.predicates,
            })
        };
        assert_eq!(j(&got), j(&want), "{}", sel.name());
    }
    // a hidden graph is reported like a missing one
    for g in ["http://ex/b/1", "http://ex/b/9"] {
        let r = discover(
            &full.snapshot(),
            &SchemaOptions {
                graph: GraphSelection::parse(g).unwrap(),
                graphs: Some(v.clone()),
                ..Default::default()
            },
        );
        assert!(matches!(r, Err(SchemaError::NoSuchGraph(_))), "{g}");
    }
}

/// Schema reports count the triples the view sees.
#[test]
fn schema_reports_through_a_view() {
    let s = fixture();
    let none = Graphs::none();
    let staff = writer(&[(salaries(), none.clone(), none.clone())], "x");
    let opts = sparkles_schema::SchemaOptions {
        graph: sparkles_schema::GraphSelection::Union,
        graphs: staff.graphs.clone(),
        ..Default::default()
    };
    let r = sparkles_schema::discover(&s.snapshot(), &opts).unwrap();
    let text = format!("{:?}", r.predicates);
    assert!(!text.contains("salary"), "{text}");
    let full = sparkles_schema::discover(
        &s.snapshot(),
        &sparkles_schema::SchemaOptions {
            graph: sparkles_schema::GraphSelection::Union,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(format!("{:?}", full.predicates).contains("salary"));
}

/// Class profiles count the triples the view sees.
#[test]
fn class_profiles_through_a_view() {
    let s = fixture();
    let none = Graphs::none();
    let staff = writer(&[(salaries(), none.clone(), none.clone())], "x");
    let profile = |graphs| {
        let p = sparkles_schema::profile::profiles(
            &s.snapshot(),
            &sparkles_schema::profile::ProfileOptions {
                schema: sparkles_schema::SchemaOptions {
                    graph: sparkles_schema::GraphSelection::Union,
                    graphs,
                    ..Default::default()
                },
                classes: Vec::new(),
            },
        )
        .unwrap();
        format!("{:?}", serde_json::to_value(&p.classes).unwrap())
    };
    let seen = profile(staff.graphs.clone());
    assert!(!seen.contains("salary"), "{seen}");
    assert!(profile(None).contains("salary"));
}
