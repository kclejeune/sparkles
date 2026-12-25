//! The acceptance examples of spec F01 §14 that need no server, on the data of that
//! section. A test is named after its example.

use serde_json::{Map, Value as J, json};
use sparkles_core::Error;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::store::Store;
use sparkles_cypher::settings::{NameMap, Settings};
use sparkles_cypher::{
    CypherError, FactsCache, Format, MultiValued, Options, QueryResultsFormat, prepare,
};
use std::sync::Arc;

const DATA: &str = r#"PREFIX ex: <http://example.org/>
ex:alice a ex:Person ; ex:name "Alice" ; ex:age 34 .
ex:bob   a ex:Person ; ex:name "Bob" , "Robert" ; ex:age 41 .
ex:carol a ex:Person , ex:Manager ; ex:name "Carol" .
ex:dave  a ex:Person ; ex:name "Dave" .
ex:acme  a ex:Company ; ex:name "ACME"@en , "ACME GmbH"@de .

ex:alice ex:KNOWS ex:bob {| ex:since 2019 |} .
ex:bob   ex:KNOWS ex:carol .
ex:carol ex:KNOWS ex:dave .
ex:carol ex:WORKS_FOR ex:acme ~ ex:job1 {| ex:role "Engineer" |} .
ex:carol ex:WORKS_FOR ex:acme ~ ex:job2 {| ex:role "Advisor" |} .
"#;
const LEADS: &str = "\nex:carol ex:LEADS ex:acme ~ ex:job1 .\n";

struct Db {
    store: Store,
    facts: FactsCache,
    settings: Arc<Settings>,
}

fn db_with(text: &str, namespace: Option<&str>) -> Db {
    let store = Store::in_memory(Default::default());
    store
        .load(&[Source::from_bytes(
            text.as_bytes().to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    Db {
        store,
        facts: FactsCache::default(),
        settings: Arc::new(Settings {
            namespace: namespace.map(str::to_string),
            ..Default::default()
        }),
    }
}

fn db(more: &str) -> Db {
    db_with(&format!("{DATA}{more}"), Some("http://example.org/"))
}

fn object(v: J) -> Map<String, J> {
    match v {
        J::Object(o) => o,
        J::Null => Map::new(),
        v => panic!("not an object: {v}"),
    }
}

impl Db {
    fn ask(&self, query: &str, parameters: J, options: &Options) -> Result<J, CypherError> {
        let answer = prepare(
            self.store.snapshot(),
            &self.facts,
            self.settings.clone(),
            query,
            &object(parameters),
            options,
        )?
        .run(true)?;
        let bytes = answer.write(Vec::new(), Format::Json, json!({}), false)?;
        Ok(serde_json::from_slice(&bytes).unwrap())
    }

    fn get(&self, query: &str) -> J {
        self.ask(query, J::Null, &Options::default())
            .unwrap_or_else(|e| panic!("{query}: {e}"))
    }

    fn rows(&self, query: &str) -> Vec<J> {
        rows(&self.get(query))
    }

    fn sparql(&self, query: &str) -> String {
        prepare(
            self.store.snapshot(),
            &self.facts,
            self.settings.clone(),
            query,
            &Map::new(),
            &Options::default(),
        )
        .unwrap_or_else(|e| panic!("{query}: {e}"))
        .sparql()
    }

    fn formatted(&self, query: &str, format: QueryResultsFormat) -> String {
        let answer = prepare(
            self.store.snapshot(),
            &self.facts,
            self.settings.clone(),
            query,
            &Map::new(),
            &Options::default(),
        )
        .unwrap()
        .run(false)
        .unwrap();
        let bytes = answer
            .write(Vec::new(), Format::Sparql(format), J::Null, false)
            .unwrap();
        String::from_utf8(bytes).unwrap()
    }

    /// The error body of a refused query.
    fn refusal(&self, query: &str, options: &Options) -> J {
        match self.ask(query, J::Null, options) {
            Err(CypherError::Query(d)) => d.to_json(),
            Err(e) => panic!("{query}: {e}"),
            Ok(v) => panic!("{query} was answered: {v}"),
        }
    }
}

fn rows(answer: &J) -> Vec<J> {
    answer["data"]["values"].as_array().unwrap().clone()
}

/// The rows in the order of their text, for an answer without an order.
fn sorted(mut rows: Vec<J>) -> Vec<J> {
    rows.sort_by_key(J::to_string);
    rows
}

fn codes(answer: &J) -> Vec<&str> {
    answer["notifications"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["code"].as_str().unwrap())
        .collect()
}

fn first_strict() -> Options {
    Options {
        strict: true,
        ..Default::default()
    }
}

#[test]
fn a1_labels_and_properties() {
    let a = db("").get("MATCH (p:Person) WHERE p.age > 35 RETURN p.name");
    assert_eq!(a["data"]["fields"], json!(["p.name"]));
    assert_eq!(rows(&a), [json!(["Bob"])]);
    assert_eq!(codes(&a), ["multi-valued-property"]);
    let n = &a["notifications"][0];
    assert!(n["message"].as_str().unwrap().contains("name"), "{n}");
    assert_eq!(n["position"]["line"], 1);
}

#[test]
fn a2_multi_valued_properties() {
    let db = db("");
    assert_eq!(
        db.rows("MATCH (p {name: 'Robert'}) RETURN p.name"),
        [json!(["Bob"])]
    );
    assert_eq!(
        db.rows("MATCH (p {name: 'Robert'}) RETURN p"),
        [json!([{
            "elementId": "http://example.org/bob",
            "labels": ["Person"],
            "properties": {"age": 41, "name": ["Bob", "Robert"]},
        }])]
    );
    let error = Options {
        multi_valued: Some(MultiValued::Error),
        ..Default::default()
    };
    let e = db.refusal("MATCH (p {name: 'Robert'}) RETURN p.name", &error);
    assert_eq!(e["code"], "cypher-multi-valued-property");
    let a = db
        .ask(
            "MATCH (p {name: 'Robert'}) RETURN elementId(p)",
            J::Null,
            &error,
        )
        .unwrap();
    assert_eq!(rows(&a), [json!(["http://example.org/bob"])]);
}

#[test]
fn a3_language_preference() {
    let db = db("");
    for (language, name) in [("de", "ACME GmbH"), ("en", "ACME")] {
        let o = Options {
            languages: Some(vec![language.into()]),
            ..Default::default()
        };
        let a = db
            .ask("MATCH (c:Company) RETURN c.name", J::Null, &o)
            .unwrap();
        assert_eq!(rows(&a), [json!([name])], "{language}");
        assert!(codes(&a).is_empty(), "{language}: {a}");
    }
}

#[test]
fn a4_relationship_properties() {
    let r = db("").rows("MATCH (a)-[k:KNOWS]->(b) RETURN a.name, b.name, k.since ORDER BY k.since");
    assert_eq!(r[0], json!(["Alice", "Bob", 2019]));
    assert_eq!(
        sorted(r[1..].to_vec()),
        [
            json!(["Bob", "Carol", null]),
            json!(["Carol", "Dave", null])
        ]
    );
}

const JOB1: &str = "<<( <http://example.org/job1> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <http://example.org/carol> <http://example.org/WORKS_FOR> <http://example.org/acme> )>> )>>";

#[test]
fn a5_parallel_relationships() {
    let db = db("");
    let from = "MATCH (:Person {name: 'Carol'})-[w:WORKS_FOR]->(c)";
    assert_eq!(
        db.rows(&format!("{from} RETURN w.role ORDER BY w.role")),
        [json!(["Advisor"]), json!(["Engineer"])]
    );
    assert_eq!(db.rows(&format!("{from} RETURN count(w)")), [json!([2])]);
    assert_eq!(
        sorted(db.rows(&format!("{from} RETURN elementId(w)"))),
        [json!([JOB1]), json!([JOB1.replace("job1", "job2")])]
    );
}

#[test]
fn a6_identity_of_unannotated_relationships() {
    assert_eq!(
        db("").rows("MATCH (:Person {name: 'Bob'})-[k]->(m) RETURN elementId(k), type(k)"),
        [json!([
            "<<( <http://example.org/bob> <http://example.org/KNOWS> <http://example.org/carol> )>>",
            "KNOWS"
        ])]
    );
}

#[test]
fn a7_optional_match_and_null_ordering() {
    let db = db("");
    let q = "MATCH (p:Person) OPTIONAL MATCH (p)-[:WORKS_FOR]->(c) RETURN p.name, c.name ORDER BY c.name";
    let nulls = [
        json!(["Alice", null]),
        json!(["Bob", null]),
        json!(["Dave", null]),
    ];
    let carol = [json!(["Carol", "ACME"]), json!(["Carol", "ACME"])];
    let up = db.rows(q);
    assert_eq!(up[..2], carol);
    assert_eq!(sorted(up[2..].to_vec()), nulls);
    let down = db.rows(&format!("{q} DESC"));
    assert_eq!(sorted(down[..3].to_vec()), nulls);
    assert_eq!(down[3..], carol);
}

#[test]
fn a8_with_and_aggregation() {
    let db = db("");
    assert_eq!(
        db.rows(
            "MATCH (p:Person)-[:KNOWS]->(f) WITH p, count(f) AS n WHERE n >= 1 RETURN p.name, n ORDER BY p.name"
        ),
        [json!(["Alice", 1]), json!(["Bob", 1]), json!(["Carol", 1])]
    );
    assert_eq!(
        db.rows("MATCH (p:Person) RETURN avg(p.height)"),
        [json!([null])]
    );
}

#[test]
fn a9_bounded_variable_length() {
    let db = db("");
    let q = "MATCH (:Person {name: 'Alice'})-[:KNOWS*1..3]->(x) RETURN x.name";
    assert_eq!(
        sorted(db.rows(q)),
        [json!(["Bob"]), json!(["Carol"]), json!(["Dave"])]
    );
    let sparql = db.sparql(q);
    assert!(sparql.matches("UNION").count() >= 2, "{sparql}");
    let e = db.refusal(&q.replace("1..3", "1..20"), &Options::default());
    assert_eq!(e["code"], "cypher-path-too-long");
}

#[test]
fn a10_unbounded_variable_length() {
    let db = db("ex:alice ex:KNOWS ex:carol .");
    let from = "MATCH (:Person {name: 'Alice'})-[:KNOWS*]->(x)";
    let all = [json!(["Bob"]), json!(["Carol"]), json!(["Dave"])];
    let q = format!("{from} RETURN DISTINCT x.name");
    assert_eq!(sorted(db.rows(&q)), all);
    let sparql = db.sparql(&q);
    assert!(sparql.contains("(<http://example.org/KNOWS>)+"), "{sparql}");
    assert!(!codes(&db.get(&q)).contains(&"path-multiplicity"));
    let a = db.get(&format!("{from} RETURN x.name"));
    assert_eq!(sorted(rows(&a)), all);
    assert!(codes(&a).contains(&"path-multiplicity"), "{a}");
    let e = db.refusal(&format!("{from} RETURN elementId(x)"), &first_strict());
    assert_eq!(e["code"], "cypher-unbounded-path");
    for o in [Options::default(), first_strict()] {
        let e = db.refusal("MATCH p = (a)-[:KNOWS*]->(b) RETURN p", &o);
        assert_eq!(e["code"], "cypher-unbounded-path");
    }
}

const FOAF: &str = r#"PREFIX foaf: <http://xmlns.com/foaf/0.1/>
<http://e/a> a foaf:Person ; foaf:name "Ann" ; foaf:knows <http://e/b> .
<http://e/b> a foaf:Person ; foaf:name "Ben" .
"#;

#[test]
fn a11_names() {
    let options = Options {
        prefixes: vec![("foaf".into(), "http://xmlns.com/foaf/0.1/".into())],
        ..Default::default()
    };
    let one = db_with(FOAF, None);
    let q = "MATCH (p:Person)-[:knows]->(f) RETURN f.name";
    assert_eq!(
        rows(&one.ask(q, J::Null, &options).unwrap()),
        [json!(["Ben"])]
    );
    let two = db_with(
        &format!("{FOAF}<http://e/c> a <http://schema.example/Person> ."),
        None,
    );
    let e = two.refusal(q, &options);
    assert_eq!(e["code"], "cypher-ambiguous-name");
    let text = e.to_string();
    for iri in [
        "http://xmlns.com/foaf/0.1/Person",
        "http://schema.example/Person",
    ] {
        assert!(text.contains(iri), "{text}");
    }
    for db in [&one, &two] {
        for name in ["`<http://xmlns.com/foaf/0.1/Person>`", "foaf::Person"] {
            let a = db
                .ask(
                    &format!("MATCH (p:{name}) RETURN count(p)"),
                    J::Null,
                    &options,
                )
                .unwrap();
            assert_eq!(rows(&a), [json!([2])], "{name}");
        }
    }
    let a = one
        .ask("MATCH (p:Nobody) RETURN p", J::Null, &options)
        .unwrap();
    assert!(rows(&a).is_empty());
    assert_eq!(codes(&a), ["unknown-name"]);
    let e = one.refusal("MATCH (p:nope::Person) RETURN p", &options);
    assert_eq!(e["code"], "cypher-unknown-prefix");
}

/// Every name that `labels`, `type` and `keys` show means the same IRI in a new query.
#[test]
fn a12_names_round_trip() {
    fn names(rows: Vec<J>, out: &mut std::collections::BTreeSet<String>) {
        for row in rows {
            match &row[0] {
                J::String(s) => {
                    out.insert(s.clone());
                }
                J::Array(a) => out.extend(a.iter().map(|s| s.as_str().unwrap().to_string())),
                v => panic!("not a name: {v}"),
            }
        }
    }
    let namespaced = db(LEADS);
    let local = db_with(
        &format!("{FOAF}<http://e/c> a <http://schema.example/Person> ."),
        None,
    );
    for (db, least) in [(&namespaced, 9), (&local, 4)] {
        let mut labels = Default::default();
        names(db.rows("MATCH (n) RETURN labels(n)"), &mut labels);
        let mut keys = Default::default();
        names(db.rows("MATCH (n) RETURN keys(n)"), &mut keys);
        let mut types = Default::default();
        names(db.rows("MATCH ()-[r]->() RETURN type(r)"), &mut types);
        assert!(
            labels.len() + keys.len() + types.len() >= least,
            "{labels:?} {keys:?} {types:?}"
        );
        for (names, query) in [
            (&labels, "MATCH (n:NAME) RETURN count(n) > 0"),
            (
                &keys,
                "MATCH (n) WHERE n.NAME IS NOT NULL RETURN count(n) > 0",
            ),
            (&types, "MATCH ()-[r:NAME]->() RETURN count(r) > 0"),
        ] {
            for name in names {
                let q = query.replace("NAME", &format!("`{}`", name.replace('`', "``")));
                let a = db.get(&q);
                assert_eq!(rows(&a), [json!([true])], "{q}");
                assert!(!codes(&a).contains(&"unknown-name"), "{q}");
            }
        }
    }
}

#[test]
fn a13_read_only() {
    let db = db("");
    let before = db.store.snapshot().commit;
    for (q, feature) in [
        ("CREATE (n:Person {name: 'Eve'})", "CREATE"),
        ("MATCH (n) DETACH DELETE n", "DELETE"),
        ("MERGE (n:Person)", "MERGE"),
        ("MATCH (n) SET n.age = 1", "SET"),
        ("MATCH (n) REMOVE n.age", "REMOVE"),
        ("LOAD CSV FROM 'x' AS row RETURN row", "LOAD CSV"),
    ] {
        let e = db.refusal(q, &Options::default());
        assert_eq!(e["code"], "cypher-unsupported", "{q}: {e}");
        let named = e["feature"].as_str().unwrap();
        assert!(named.contains(feature), "{q}: {e}");
    }
    assert_eq!(db.store.snapshot().commit, before);
}

#[test]
fn a14_parameters() {
    let db = db("");
    let a = db
        .ask(
            "MATCH (p:Person) WHERE p.name = $n RETURN p",
            json!({"n": "Alice\" }) RETURN 1 //"}),
            &Options::default(),
        )
        .unwrap();
    assert!(rows(&a).is_empty());
    let a = db
        .ask(
            "UNWIND $rows AS row MATCH (p:Person {name: row.name}) RETURN p.age",
            json!({"rows": [{"name": "Alice"}, {"name": "Bob"}]}),
            &Options::default(),
        )
        .unwrap();
    assert_eq!(sorted(rows(&a)), [json!([34]), json!([41])]);
    let e = db.refusal("RETURN $missing", &Options::default());
    assert_eq!(e["code"], "cypher-parameter");
}

#[test]
fn a15_null_semantics() {
    assert_eq!(
        db("").rows(
            "RETURN null = null AS a, 1 = 'a' AS b, null OR true AS c, 7 / 2 AS d, 7 / 2.0 AS e"
        ),
        [json!([null, false, true, 3, 3.5])]
    );
}

/// The terms of the SPARQL formats (A17 without its server).
#[test]
fn a17_sparql_formats() {
    let db = db("");
    let subjects = |q: &str| -> Vec<String> {
        let j: J = serde_json::from_str(&db.formatted(q, QueryResultsFormat::Json)).unwrap();
        let mut out: Vec<String> = j["results"]["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                assert_eq!(b["k"]["type"], "triple", "{b}");
                b["k"]["value"]["subject"]["value"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        out.sort();
        out
    };
    assert_eq!(
        subjects("MATCH (:Person {name: 'Carol'})-[k:WORKS_FOR]->(c) RETURN k"),
        ["http://example.org/job1", "http://example.org/job2"]
    );
    assert_eq!(
        subjects("MATCH (:Person {name: 'Bob'})-[k]->(m) RETURN k"),
        ["http://example.org/bob"]
    );
    let csv = db.formatted(
        "MATCH (p:Person {name: 'Alice'}) RETURN p, p.age AS age",
        QueryResultsFormat::Csv,
    );
    assert_eq!(csv, "p,age\r\nhttp://example.org/alice,34\r\n");
}

#[test]
fn a18_budgets() {
    let db = db("");
    let q = "MATCH (a), (b), (c) RETURN count(*)";
    let run = |query| {
        db.ask(
            q,
            J::Null,
            &Options {
                query,
                ..Default::default()
            },
        )
    };
    assert!(matches!(
        run(QueryOptions {
            max_rows_produced: Some(5),
            ..Default::default()
        }),
        Err(CypherError::Engine(Error::BudgetExceeded(_)))
    ));
    assert!(matches!(
        run(QueryOptions {
            timeout: Some(std::time::Duration::ZERO),
            ..Default::default()
        }),
        Err(CypherError::Engine(Error::Timeout))
    ));
    assert!(matches!(
        run(QueryOptions {
            cancel: Some(Arc::new(true.into())),
            ..Default::default()
        }),
        Err(CypherError::Engine(Error::Cancelled))
    ));
}

#[test]
fn a20_one_reifier_of_two_triples() {
    let db = db(LEADS);
    let from = "MATCH (:Person {name: 'Carol'})-[r:WORKS_FOR|LEADS]->(c)";
    let all = db.rows(&format!("{from} RETURN elementId(r), r.role"));
    assert_eq!(all.len(), 3);
    let ids: std::collections::BTreeSet<&str> =
        all.iter().map(|r| r[0].as_str().unwrap()).collect();
    assert_eq!(ids.len(), 3);
    assert_eq!(all.iter().filter(|r| r[1] == "Engineer").count(), 2);
    assert_eq!(
        db.rows(&format!("{from} RETURN count(DISTINCT r)")),
        [json!([3])]
    );
    for id in ids {
        let a = db
            .ask(
                &format!("{from} WHERE elementId(r) = $id RETURN elementId(r)"),
                json!({"id": id}),
                &Options::default(),
            )
            .unwrap();
        assert_eq!(rows(&a), [json!([id])]);
    }
    assert_eq!(
        db.rows("MATCH (a:Person)-[r]->(b:Company)<-[s]-(a) RETURN count(*)"),
        [json!([6])]
    );
}

#[test]
fn a21_a_reifier_as_a_node() {
    let db = db(LEADS);
    let job = "http://example.org/job1";
    assert_eq!(
        db.rows("MATCH (n {role: 'Engineer'}) RETURN elementId(n)"),
        [json!([job])]
    );
    for (q, id) in [
        ("MATCH ()-[r]->() WHERE elementId(r) = $id RETURN r", job),
        ("MATCH (n) WHERE elementId(n) = $id RETURN n", JOB1),
    ] {
        let a = db.ask(q, json!({"id": id}), &Options::default()).unwrap();
        assert!(rows(&a).is_empty(), "{q}: {a}");
    }
}

#[test]
fn a22_equality() {
    let db = db("");
    assert_eq!(
        db.rows("RETURN 1 = 1.0 AS a, 1 <> 1.0 AS b, 1 IN [1.0] AS c"),
        [json!([true, false, true])]
    );
    for q in [
        "MATCH (p:Person {age: 34.0}) RETURN p.name",
        "MATCH (p:Person) WHERE p.age = 34.0 RETURN p.name",
        "MATCH (p:Person) WHERE p.age = $age RETURN p.name",
    ] {
        let a = db
            .ask(q, json!({"age": 34.0}), &Options::default())
            .unwrap();
        assert_eq!(rows(&a), [json!(["Alice"])], "{q}");
    }
    assert_eq!(
        sorted(db.rows("UNWIND [34.0, 41] AS a MATCH (p:Person {age: a}) RETURN elementId(p)")),
        [
            json!(["http://example.org/alice"]),
            json!(["http://example.org/bob"])
        ]
    );
    assert!(
        db.rows("MATCH (c:Company {name: 'ACME'}) RETURN c")
            .is_empty()
    );
    assert_eq!(
        db.rows("MATCH (c:Company) WHERE toString(c.name) = 'ACME' RETURN elementId(c)"),
        [json!(["http://example.org/acme"])]
    );
}

/// A name of the settings' map wins over the namespace.
#[test]
fn a_mapped_name_is_its_iri() {
    let mut db = db("");
    db.settings = Arc::new(Settings {
        namespace: Some("http://example.org/".into()),
        names: NameMap {
            labels: [("Human".to_string(), "http://example.org/Person".to_string())].into(),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(db.rows("MATCH (n:Human) RETURN count(n)"), [json!([4])]);
}

#[test]
fn explain_and_profile() {
    let db = db("");
    let prepared = |q: &str| {
        prepare(
            db.store.snapshot(),
            &db.facts,
            db.settings.clone(),
            q,
            &Map::new(),
            &Options::default(),
        )
        .unwrap()
    };
    let bytes = prepared("EXPLAIN MATCH (p:Person) RETURN p.name")
        .explain()
        .unwrap()
        .write(Vec::new())
        .unwrap();
    let j: J = serde_json::from_slice(&bytes).unwrap();
    assert!(j["sparql"].as_str().unwrap().contains("SELECT"), "{j}");
    assert!(j["algebra"].is_string() && j["plan"].is_object(), "{j}");
    let bytes = prepared("PROFILE MATCH (p:Person) RETURN p.name")
        .run(true)
        .unwrap()
        .write(Vec::new(), Format::Json, json!({}), true)
        .unwrap();
    let j: J = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(rows(&j).len(), 4);
    assert!(j["plan"].is_object() && j["sparql"].is_string(), "{j}");
}
