//! The acceptance examples of spec F01 §14 that need no server, on the data of that
//! section. A test is named after its example.

use serde_json::{Map, Value as J, json};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{QueryOptions, QueryTelemetry};
use sparkles_core::store::Store;
use sparkles_core::{BudgetKind, Error};
use sparkles_cypher::settings::{NameMap, Settings};
use sparkles_cypher::{
    CypherError, FactsCache, Format, MultiValued, Options, Prepared, QueryResultsFormat, Scalar,
    Value, prepare,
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
        let mut answer = prepare(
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

    fn prepared(&self, query: &str, limits: QueryOptions) -> Result<Prepared, CypherError> {
        prepare(
            self.store.snapshot(),
            &self.facts,
            self.settings.clone(),
            query,
            &Map::new(),
            &Options {
                query: limits,
                ..Default::default()
            },
        )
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
        let mut answer = prepare(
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
    // a candidate is a prefixed name where a prefix is declared, and else an IRI
    assert_eq!(
        e["candidates"],
        json!(["<http://schema.example/Person>", "foaf:Person"])
    );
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

// ----------------------------------------------------- limits and the cursor ------

/// The limit that stopped a query.
fn stopped<T>(r: Result<T, CypherError>) -> Option<BudgetKind> {
    match r {
        Err(CypherError::Engine(Error::BudgetExceeded(b))) => Some(b.kind),
        _ => None,
    }
}

fn memory(bytes: u64) -> QueryOptions {
    QueryOptions {
        max_memory_bytes: Some(bytes),
        ..Default::default()
    }
}

#[test]
fn constants_are_admitted_before_they_are_built() {
    let db = db("");
    let ten = QueryOptions {
        max_rows: Some(10),
        ..Default::default()
    };
    let unwind = "UNWIND range(1, 1000000) AS x RETURN count(x)";
    assert_eq!(
        stopped(db.prepared(unwind, ten.clone())),
        Some(BudgetKind::Rows)
    );
    assert!(
        db.prepared("UNWIND range(1, 10) AS x RETURN count(x)", ten)
            .is_ok()
    );
    let limit = 4 << 20;
    for q in [unwind, "RETURN size(range(1, 1000000))"] {
        assert_eq!(
            stopped(db.prepared(q, memory(limit))),
            Some(BudgetKind::Memory),
            "{q}"
        );
    }
    let options = Options {
        query: memory(limit),
        ..Default::default()
    };
    let list: Vec<u32> = (0..200_000).collect();
    let long = db.ask(
        "UNWIND $list AS x RETURN count(x)",
        json!({ "list": list }),
        &options,
    );
    assert_eq!(stopped(long), Some(BudgetKind::Memory));
    // the limit is enough for a query without them
    let a = db
        .ask(
            "UNWIND $list AS x MATCH (p:Person) RETURN count(x)",
            json!({ "list": [1, 2] }),
            &options,
        )
        .unwrap();
    assert_eq!(rows(&a), [json!([8])]);
}

/// Eighty nodes, each with a text of 100 kB.
fn heavy() -> Db {
    let mut text = String::from("PREFIX ex: <http://example.org/>\n");
    for i in 0..80 {
        let long = format!("{i:03}").repeat(33_334);
        text += &format!("ex:n{i} a ex:Big ; ex:text \"{long}\" .\n");
    }
    db_with(&text, Some("http://example.org/"))
}

#[test]
fn the_memory_limit_covers_the_whole_request() {
    let db = heavy();
    let limit = 4 << 20;
    // the nodes alone fit, and their properties do not
    let ids = db
        .prepared("MATCH (n:Big) RETURN n", memory(limit))
        .and_then(|p| p.run(false))
        .unwrap();
    assert_eq!(ids.len(), 80);
    drop(ids);
    for q in [
        "MATCH (n:Big) RETURN n",
        "MATCH (n:Big) RETURN n.text",
        "MATCH (n:Big) RETURN {text: n.text}",
    ] {
        let whole = db.prepared(q, memory(limit)).and_then(|p| p.run(true));
        assert_eq!(stopped(whole), Some(BudgetKind::Memory), "{q}");
        // a consumer that lets each batch go needs the memory of one
        let mut cursor = db.prepared(q, memory(limit)).unwrap().open().unwrap();
        let mut count = 0;
        while let Some(batch) = cursor.next_batch(1).unwrap_or_else(|e| panic!("{q}: {e}")) {
            count += batch.len();
        }
        assert_eq!(count, 80, "{q}");
        let peak = cursor.stats().mem_peak_bytes;
        assert!((100_000..=limit).contains(&peak), "{q}: {peak}");
    }
}

#[test]
fn a_cursor_resumes_with_typed_rows() {
    let db = db("");
    let mut cursor = db
        .prepared(
            "MATCH (p:Person) RETURN p, p.age AS age ORDER BY p.name",
            QueryOptions::default(),
        )
        .unwrap()
        .open()
        .unwrap();
    assert_eq!(cursor.fields(), ["p", "age"]);
    let batch = cursor.next_batch(1).unwrap().unwrap();
    let [row] = batch.rows() else {
        panic!("one row was asked for");
    };
    let [Value::Node(alice), Value::Literal(age)] = row.as_slice() else {
        panic!("not a node and a number: {row:?}");
    };
    assert_eq!(alice.element_id(), "http://example.org/alice");
    assert_eq!(alice.labels().collect::<Vec<_>>(), ["Person"]);
    let keys: Vec<&str> = alice.properties().iter().map(|(k, _)| &**k).collect();
    assert_eq!(keys, ["age", "name"]);
    assert_eq!(Scalar::of(age), Scalar::Integer(34));
    assert_eq!(cursor.stats().emitted_rows, 1);

    // looking ahead loses no row
    assert!(cursor.has_more().unwrap());
    assert!(cursor.has_more().unwrap());
    let batch = cursor.next_batch(2).unwrap().unwrap();
    let ids: Vec<String> = batch
        .rows()
        .iter()
        .map(|r| match &r[0] {
            Value::Node(n) => n.element_id(),
            v => panic!("not a node: {v:?}"),
        })
        .collect();
    assert_eq!(ids, ["http://example.org/bob", "http://example.org/carol"]);
    let last = cursor.next_batch(100).unwrap().unwrap();
    assert_eq!(last.len(), 1);
    assert_eq!(last.rows()[0][1], Value::Null);
    assert!(!cursor.has_more().unwrap());
    assert!(cursor.next_batch(100).unwrap().is_none());
    assert_eq!(cursor.stats().emitted_rows, 4);
}

#[test]
fn a_cursor_can_be_discarded() {
    let db = db("");
    let mut cursor = db
        .prepared("MATCH (p:Person) RETURN p", QueryOptions::default())
        .unwrap()
        .open()
        .unwrap();
    assert_eq!(cursor.next_batch(1).unwrap().unwrap().len(), 1);
    cursor.close();
    assert!(cursor.next_batch(1).unwrap().is_none());
    assert!(!cursor.has_more().unwrap());
}

#[test]
fn relationships_paths_and_maps_are_typed() {
    let db = db("");
    let answer = db
        .prepared(
            "MATCH p = (a:Person {name: 'Alice'})-[k:KNOWS]->(b) RETURN k, p, {to: b, ids: [1, null]} AS m",
            QueryOptions::default(),
        )
        .unwrap()
        .run(true)
        .unwrap();
    let all: Vec<&[Value]> = answer.rows().collect();
    let [[Value::Relationship(k), Value::Path(p), Value::Map(m)]] = all.as_slice() else {
        panic!("{all:?}");
    };
    assert_eq!(k.kind(), "KNOWS");
    assert_eq!(k.start_element_id(), "http://example.org/alice");
    assert_eq!(k.end_element_id(), "http://example.org/bob");
    assert_eq!(k.properties().len(), 1);
    assert_eq!(&*k.properties()[0].0, "since");
    assert_eq!(p.nodes().count(), 2);
    assert_eq!(p.relationships().count(), 1);
    assert_eq!(p.elements().len(), 3);
    assert!(matches!(&m[0], (name, Value::Node(_)) if &**name == "to"));
    assert!(
        matches!(&m[1], (_, Value::List(l)) if matches!(&**l, [Value::Literal(_), Value::Null]))
    );
}

/// The deadline is one point in time for the names, the query and every pull.
#[test]
fn the_timeout_counts_from_the_start() {
    let db = db("");
    let limits = QueryOptions {
        timeout: Some(std::time::Duration::from_millis(200)),
        ..Default::default()
    };
    let late = db
        .prepared("MATCH (p:Person) RETURN p", limits)
        .and_then(|p| {
            std::thread::sleep(std::time::Duration::from_millis(250));
            p.run(true)
        });
    assert!(matches!(late, Err(CypherError::Engine(Error::Timeout))));
}

// ---------------------------------------------------------- matching and null ------

#[test]
fn a_predicate_walks_parallel_relationships() {
    let db = db("");
    assert_eq!(
        db.rows("MATCH (a:Person) WHERE exists((a)-[:WORKS_FOR*2]-(a)) RETURN a.name"),
        [json!(["Carol"])]
    );
    // one relationship is not walked twice
    assert!(
        db.rows("MATCH (a:Person) WHERE exists((a)-[:KNOWS*2]-(a)) RETURN a.name")
            .is_empty()
    );
}

#[test]
fn conditions_share_one_choice_of_a_value() {
    let db = db("");
    for q in [
        "MATCH (n:Person) WHERE n.name = 'Bob' AND n.name = 'Robert' RETURN elementId(n)",
        "MATCH (n:Person {name: 'Bob'}) WHERE n.name = 'Robert' RETURN elementId(n)",
        "MATCH (n:Person) WHERE n.name = 'Bob' AND n.name STARTS WITH 'R' RETURN elementId(n)",
        "UNWIND ['Bob'] AS x MATCH (n:Person) WHERE n.name = x AND n.name = 'Robert' RETURN elementId(n)",
    ] {
        assert!(db.rows(q).is_empty(), "{q}");
    }
    let bob = [json!(["http://example.org/bob"])];
    for q in [
        "MATCH (n:Person) WHERE n.name = 'Bob' AND n.name STARTS WITH 'B' RETURN elementId(n)",
        "MATCH (n:Person) WHERE n.name = 'Robert' AND n.age = 41 RETURN elementId(n)",
        "MATCH (n:Person {name: 'Robert'}) RETURN elementId(n)",
    ] {
        assert_eq!(db.rows(q), bob, "{q}");
    }
}

/// SPARQL compares an integer with an `xsd:float` as floats, which round.
#[test]
fn a_join_finds_every_equal_number() {
    let db = db_with(
        r#"PREFIX ex: <http://example.org/>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
ex:x a ex:T ; ex:id "x" ; ex:v "16777216"^^xsd:float .
ex:y a ex:T ; ex:id "y" ; ex:v 16777217 .
ex:z a ex:T ; ex:id "z" ; ex:v 16777219 .
"#,
        Some("http://example.org/"),
    );
    let equal = [json!(["x"]), json!(["y"])];
    assert_eq!(
        sorted(db.rows("UNWIND [16777217] AS k MATCH (n:T) WHERE n.v = k RETURN n.id")),
        equal
    );
    for from in ["x", "y"] {
        let q = format!(
            "MATCH (a:T {{id: '{from}'}}) WITH a.v AS k MATCH (n:T) WHERE n.v = k RETURN n.id"
        );
        assert_eq!(sorted(db.rows(&q)), equal, "{q}");
    }
    assert_eq!(
        db.rows("UNWIND [16777219] AS k MATCH (n:T) WHERE n.v = k RETURN n.id"),
        [json!(["z"])]
    );
}

#[test]
fn the_ends_of_a_null_relationship_are_null() {
    let db = db("");
    let dave = "MATCH (a:Person {name: 'Dave'})";
    for (pattern, end) in [
        ("(a)-[r:KNOWS]->(b)", "startNode"),
        ("(a)<-[r:WORKS_FOR]-(b)", "endNode"),
    ] {
        for with in ["", " WITH r"] {
            let from = format!("{dave} OPTIONAL MATCH {pattern}{with}");
            for value in ["", ".name", ".age"] {
                let q = format!("{from} RETURN {end}(r){value}");
                assert_eq!(db.rows(&q), [json!([null])], "{q}");
            }
            for f in ["properties", "keys", "labels", "elementId"] {
                let q = format!("{from} RETURN {f}({end}(r))");
                assert_eq!(db.rows(&q), [json!([null])], "{q}");
            }
            let q = format!("{from} RETURN {end}(r) IS NULL AS n");
            assert_eq!(db.rows(&q), [json!([true])], "{q}");
        }
    }
    assert_eq!(
        db.rows(
            "MATCH (a:Person {name: 'Alice'}) OPTIONAL MATCH (a)-[r:KNOWS]->(b) RETURN startNode(r).name, endNode(r).age"
        ),
        [json!(["Alice", 41])]
    );
}

#[test]
fn live_progress_counts_the_rows_of_the_answer_alone() {
    let db = db("");
    let telemetry = Arc::new(QueryTelemetry::new());
    let options = Options {
        query: QueryOptions {
            telemetry: Some(telemetry.clone()),
            ..Default::default()
        },
        ..Default::default()
    };
    // the labels and the properties of one node are more rows than the answer has
    let answer = db
        .ask("MATCH (c:Company) RETURN c", J::Null, &options)
        .unwrap();
    assert_eq!(rows(&answer).len(), 1);
    assert_eq!(telemetry.rows_emitted(), 1);
}

/// Each level of a nested list escapes the ones inside it, so its text doubles.
#[test]
fn a_deeply_nested_list_is_refused_before_it_is_written() {
    let db = db("");
    let mut nested = json!(["a"]);
    for _ in 0..60 {
        nested = json!([nested]);
    }
    let limited = Options {
        query: memory(4 << 20),
        ..Default::default()
    };
    for options in [Options::default(), limited] {
        for q in [
            "UNWIND [$list] AS x RETURN count(x)",
            "MATCH (p:Person) WHERE p.name IN [$list] RETURN p.name",
            "RETURN 1 AS x UNION RETURN $list AS x",
        ] {
            let r = db.ask(q, json!({ "list": nested }), &options);
            assert_eq!(stopped(r), Some(BudgetKind::Memory), "{q}");
        }
    }
    // JSON nests lists without escapes, and a SPARQL format writes each as a literal
    let name = format!("{}p.name{}", "[".repeat(60), "]".repeat(60));
    for (q, want) in [
        ("RETURN $list".to_string(), json!([nested])),
        (
            "RETURN [{a: $list}]".to_string(),
            json!([[{ "a": nested }]]),
        ),
        (
            format!("MATCH (p:Person {{name: 'Alice'}}) RETURN {name}"),
            json!([(0..60).fold(json!("Alice"), |v, _| json!([v]))]),
        ),
    ] {
        let parameters = json!({ "list": nested });
        let a = db.ask(&q, parameters.clone(), &Options::default()).unwrap();
        assert_eq!(rows(&a), [want], "{q}");
        let written = prepare(
            db.store.snapshot(),
            &db.facts,
            db.settings.clone(),
            &q,
            &object(parameters),
            &Options::default(),
        )
        .unwrap()
        .run(false)
        .and_then(|mut a| {
            let format = Format::Sparql(QueryResultsFormat::Json);
            a.write(Vec::new(), format, J::Null, false)
        });
        // the text of a map has no escapes before it is an element of a list
        if q.contains('{') && !q.contains("name") {
            assert!(written.is_ok(), "{q}");
        } else {
            assert_eq!(stopped(written), Some(BudgetKind::Memory), "{q}");
        }
    }
    let shallow = db.ask(
        "UNWIND [$list] AS x RETURN x",
        json!({ "list": [["a", [1, null]]] }),
        &Options::default(),
    );
    assert_eq!(rows(&shallow.unwrap()), [json!([[["a", [1, null]]]])]);
}

/// A projection that names one list or map twice doubles it, and a chain of them is short
/// text for a value without end.
#[test]
fn a_doubling_projection_is_refused() {
    let db = db("");
    let chain = |start: &str, step: &str, end: &str| format!("{start}{}{end}", step.repeat(100));
    for q in [
        chain("WITH ['a'] AS a", " WITH [a, a] AS a", " RETURN a"),
        chain(
            "WITH ['a'] AS a",
            " WITH [a, a] AS a",
            " UNWIND [a] AS x RETURN count(x)",
        ),
        chain("WITH {x: 1} AS a", " WITH {x: a, y: a} AS a", " RETURN a"),
        chain(
            "WITH {x: 1} AS a",
            " WITH {x: a, y: a} AS a",
            " UNWIND [a] AS x RETURN count(x)",
        ),
    ] {
        let r = db.ask(&q, J::Null, &Options::default());
        assert_eq!(stopped(r), Some(BudgetKind::Memory), "{q}");
    }
    // a map of nodes is copied by each projection
    let q = chain(
        "MATCH (p:Person) WITH {x: p} AS a",
        " WITH {x: a, y: a} AS a",
        " RETURN 1",
    );
    let options = Options {
        query: memory(4 << 20),
        ..Default::default()
    };
    let r = db.ask(&q, J::Null, &options);
    assert_eq!(stopped(r), Some(BudgetKind::Memory));

    let deep = chain("WITH ['a'] AS a", &" WITH [a] AS a".repeat(10), " RETURN 1");
    assert!(matches!(
        db.ask(&deep, J::Null, &Options::default()),
        Err(CypherError::Query(d)) if d.detail == "NestingTooDeep"
    ));
}

/// A value made of parts that are small enough one by one is bounded as a whole.
#[test]
fn a_returned_value_is_bounded_with_all_its_parts() {
    let db = db("");
    let chain = |start: &str, step: &str, times: usize, end: &str| {
        format!("{start}{}{end}", step.repeat(times))
    };
    let doubled = |end: &str| chain("WITH ['x'] AS a", " WITH [a, a] AS a", 28, end);
    // one row of an UNWIND, which only the rows of the answer can count
    let row = |end: &str| {
        chain(
            "WITH {x: 'x'} AS a",
            " WITH [a, a] AS a",
            18,
            &format!(" UNWIND [{{v: a}}] AS m RETURN {end}"),
        )
    };
    for q in [
        doubled(" UNWIND [1] AS x RETURN [x, a, a, a]"),
        doubled(" UNWIND [1] AS x RETURN {x: x, a: a, b: [a, a]}"),
        doubled(" MATCH (p:Person) RETURN p {.name, a: a, b: a}"),
        row(&format!("[{}]", vec!["m"; 2000].join(", "))),
    ] {
        let r = db.ask(&q, J::Null, &Options::default());
        assert_eq!(stopped(r), Some(BudgetKind::Memory), "{q}");
    }
    assert_eq!(db.rows(&row("[1, 'x']")), [json!([[1, "x"]])]);

    // the levels of a constant and of the maps around it count together
    let deep = |levels: usize| {
        chain(
            &chain("WITH [1] AS a", " WITH [a] AS a", 399, ""),
            " WITH {x: m} AS m",
            levels,
            " RETURN m",
        )
        .replacen(
            " WITH {x: m} AS m",
            " MATCH (p:Person {name: 'Alice'}) WITH {p: p, a: a} AS m",
            1,
        )
    };
    assert!(matches!(
        db.ask(&deep(200), J::Null, &Options::default()),
        Err(CypherError::Query(d)) if d.detail == "NestingTooDeep"
    ));

    // Cypher JSON can write this list, and a SPARQL format refuses it at once
    let written = db
        .prepared(&doubled(" RETURN a"), QueryOptions::default())
        .unwrap()
        .run(false)
        .and_then(|mut a| {
            let format = Format::Sparql(QueryResultsFormat::Json);
            a.write(Vec::new(), format, J::Null, false)
        });
    assert_eq!(stopped(written), Some(BudgetKind::Memory));
}

#[test]
fn a_long_membership_list_is_admitted_first() {
    let db = db("");
    let options = Options {
        query: memory(16 << 20),
        ..Default::default()
    };
    let list: Vec<u32> = (0..100_000).collect();
    let q = "MATCH (p:Person) WHERE p.age IN $list RETURN count(p)";
    let r = db.ask(q, json!({ "list": list }), &options);
    assert_eq!(stopped(r), Some(BudgetKind::Memory));
    let a = db.ask(q, json!({ "list": [34, 41] }), &options).unwrap();
    assert_eq!(rows(&a), [json!([2])]);
}

#[test]
fn an_end_of_a_relationship_shares_the_choice_of_its_node() {
    let db = db("");
    for q in [
        "MATCH (a:Person)-[r:KNOWS]->() WHERE a.name = 'Bob' AND startNode(r).name = 'Robert' RETURN a.age",
        "MATCH (a:Person)<-[r:KNOWS]-() WHERE endNode(r).name = 'Robert' AND a.name = 'Bob' RETURN a.age",
        "MATCH (a:Person {name: 'Bob'})-[r:KNOWS]->() WHERE startNode(r).name = 'Robert' RETURN a.age",
        "MATCH (a:Person)-[r:KNOWS]-(b:Person {name: 'Carol'}) WHERE a.name = 'Bob' AND startNode(r).name = 'Robert' RETURN a.age",
        "MATCH (a:Person)-[r:KNOWS]-(b:Person) WHERE a.name = 'Bob' AND startNode(r).name = 'Robert' AND b.name = 'Carol' RETURN a.age",
        "MATCH (a:Person) OPTIONAL MATCH (a)-[r:KNOWS]->() WITH a, r WHERE a.name = 'Bob' AND startNode(r).name = 'Robert' RETURN a.age",
        "MATCH (a:Person) OPTIONAL MATCH (a)-[r:KNOWS]->() WITH a, startNode(r) AS n WHERE a.name = 'Bob' AND n.name = 'Robert' RETURN a.age",
    ] {
        assert!(db.rows(q).is_empty(), "{q}");
    }
    let bob = [json!([41])];
    for q in [
        "MATCH (a:Person)-[r:KNOWS]->() WHERE a.name = 'Bob' AND startNode(r).name = 'Bob' RETURN a.age",
        "MATCH (a:Person)-[r:KNOWS]->() WHERE a.name = 'Robert' AND startNode(r).name STARTS WITH 'R' RETURN a.age",
        "MATCH (a:Person)-[r:KNOWS]->(b) WHERE a.name = 'Bob' AND endNode(r).name = 'Carol' RETURN a.age",
        "MATCH (a:Person)-[r:KNOWS]-(b) WHERE a.name = 'Bob' AND startNode(r).name = 'Alice' RETURN a.age",
        "MATCH (a:Person)-[r:KNOWS]-(b) WHERE a.name = 'Robert' AND startNode(r).name = 'Robert' RETURN a.age",
        "MATCH (a:Person) OPTIONAL MATCH (a)-[r:KNOWS]->() WITH a, r WHERE a.name = 'Bob' AND startNode(r).name = 'Bob' RETURN a.age",
    ] {
        assert_eq!(db.rows(q), bob, "{q}");
    }
}

/// Two variables of one row can hold one node, whose value is chosen once.
#[test]
fn variables_that_hold_one_node_share_its_choice() {
    let db = db("ex:bob ex:LIKES ex:bob .\n");
    for pattern in [
        "(a:Person)-[:KNOWS*0]->(b)",
        "(b:Person)<-[:KNOWS*0]-(a)",
        "(a:Person)-[:KNOWS*0..1]->(b)",
        "(a:Person)-[:KNOWS*0..]->(b)",
        "(a:Person)-[:LIKES]->(b)",
        "(a:Person)-[:LIKES]-(b)",
        "(a:Person), (b:Person)",
    ] {
        let rows = |filter: &str| {
            db.rows(&format!(
                "MATCH {pattern} WHERE {filter} RETURN DISTINCT a.age, b.age"
            ))
        };
        let both = [json!([41, 41])];
        assert!(
            rows("a.name = 'Bob' AND b.name = 'Robert'").is_empty(),
            "{pattern}"
        );
        assert!(
            rows("a.name = 'Bob' AND b.name STARTS WITH 'Rob'").is_empty(),
            "{pattern}"
        );
        assert!(
            rows("a.age = 41 AND b.age = 41 AND a.name <> b.name").is_empty(),
            "{pattern}"
        );
        assert_eq!(rows("a.name = 'Bob' AND b.name = 'Bob'"), both, "{pattern}");
        assert_eq!(
            rows("a.name = 'Robert' AND b.name STARTS WITH 'Rob'"),
            both,
            "{pattern}"
        );
    }
    // different nodes choose apart
    assert_eq!(
        db.rows("MATCH (a:Person)-[:KNOWS*0..1]->(b) WHERE a.name = 'Alice' AND b.name = 'Robert' RETURN a.age, b.age"),
        [json!([34, 41])]
    );
    assert_eq!(
        db.rows("MATCH (a:Person)-[:KNOWS]->(b)-[:KNOWS]->(c) WHERE a.name = 'Alice' AND b.name = 'Bob' AND c.name = 'Carol' RETURN b.age"),
        [json!([41])]
    );
}

/// Each pair of the variables is compared, so the comparisons are admitted, and they form
/// a tree that the engine can walk.
#[test]
fn many_variables_that_read_one_property_are_compared_in_a_flat_tree() {
    // the parser bounds the depth of an expression, so the conjunction is balanced
    fn all(tests: &[String]) -> String {
        match tests {
            [test] => test.clone(),
            tests => {
                let (a, b) = tests.split_at(tests.len() / 2);
                format!("({} AND {})", all(a), all(b))
            }
        }
    }
    let db = db("");
    let query = |n: usize, test: &str| {
        let nodes: Vec<String> = (0..n).map(|i| format!("(n{i}:Person)")).collect();
        let tests: Vec<String> = (0..n).map(|i| format!("n{i}.{test}")).collect();
        format!(
            "MATCH {} WHERE {} RETURN count(*)",
            nodes.join(", "),
            all(&tests)
        )
    };
    let name = "name STARTS WITH 'B'";
    db.prepared(&query(100, name), QueryOptions::default())
        .unwrap()
        .explain()
        .unwrap();
    // the same query without comparisons fits, since a person has one age
    db.prepared(&query(300, "age > 40"), memory(16 << 20))
        .unwrap();
    let r = db.prepared(&query(300, name), memory(16 << 20));
    assert_eq!(stopped(r), Some(BudgetKind::Memory));
}

/// A row draws `rand()` for the test of one node or for the test of two, not for both.
#[test]
fn a_random_condition_is_drawn_once() {
    let db = db("");
    for q in [
        "UNWIND range(1, 4000) AS i MATCH (a:Person)-[:KNOWS*0]->(b) WHERE a.name = 'Alice' AND (b.name = 'never' OR (i > 0 AND rand() < 0.5)) RETURN count(*)",
        // a join on the value would draw it once more
        "UNWIND range(1, 4000) AS i MATCH (b:Person) WHERE b.age = 34 AND b.name = CASE WHEN i > 0 AND rand() < 0.5 THEN 'Alice' ELSE 'never' END RETURN count(*)",
    ] {
        let found = db.rows(q)[0][0].as_u64().unwrap();
        // two draws would keep 1000 rows, and a deviation of 300 is over nine sigma
        assert!((1700..=2300).contains(&found), "{found}: {q}");
    }
}

/// The clock moves while a long query is compiled, and its timestamps are one.
#[test]
fn a_query_has_one_timestamp() {
    let db = db("");
    // building the list takes longer than a tick of the clock
    let rows = db.rows(
        "WITH timestamp() AS a, range(1, 1000000) AS l RETURN a, timestamp() AS b, timestamp() - a AS c",
    );
    assert!(rows[0][0].is_i64());
    assert_eq!(rows, [json!([rows[0][0], rows[0][0], 0])]);
}

/// A join on a property with several values meets each of them.
#[test]
fn a_comparison_with_an_earlier_node_reads_every_value() {
    let db =
        db("ex:bobby a ex:Child ; ex:name \"Robert\" .\nex:rob a ex:Child ; ex:name \"Bob\" .\n");
    assert_eq!(
        sorted(db.rows(
            "MATCH (a:Person {age: 41}) MATCH (c:Child) WHERE c.name = a.name RETURN c.name"
        )),
        [json!(["Bob"]), json!(["Robert"])]
    );
}

#[test]
fn membership_in_the_keys_of_null_is_null() {
    let db = db("");
    let dave = "MATCH (a:Person {name: 'Dave'}) OPTIONAL MATCH (a)-[r:KNOWS]->(b)";
    for with in ["", " WITH r, b"] {
        for of in ["r", "b", "startNode(r)", "endNode(r)"] {
            for test in [
                format!("'name' IN keys({of})"),
                format!("NOT 'name' IN keys({of})"),
                format!("'nothing' IN keys({of})"),
            ] {
                let q = format!("{dave}{with} RETURN {test} AS x");
                assert_eq!(db.rows(&q), [json!([null])], "{q}");
            }
        }
    }
    for q in [
        format!("{dave} WITH a, r WHERE 'name' IN keys(startNode(r)) RETURN a.name"),
        format!("{dave} WITH a, r WHERE NOT 'name' IN keys(startNode(r)) RETURN a.name"),
    ] {
        assert!(db.rows(&q).is_empty(), "{q}");
    }
    assert_eq!(
        db.rows(
            "MATCH (a:Person {name: 'Alice'})-[r:KNOWS]->(b) RETURN 'name' IN keys(startNode(r)), 'role' IN keys(b), 'since' IN keys(r), NOT 'name' IN keys(r)"
        ),
        [json!([true, false, true, true])]
    );
    // several values are one key, which is no reason for a notification
    let a = db.get("MATCH (b:Person {age: 41}) RETURN 'name' IN keys(b)");
    assert_eq!(rows(&a), [json!([true])]);
    assert!(codes(&a).is_empty(), "{a}");
}

/// A row that waits in the cursor does not outlast the request.
#[test]
fn looking_ahead_stops_with_the_request() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let db = db("");
    let cancel = Arc::new(AtomicBool::new(false));
    let limits = QueryOptions {
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let mut cursor = db
        .prepared("MATCH (p:Person) RETURN p", limits)
        .unwrap()
        .open()
        .unwrap();
    assert!(cursor.has_more().unwrap());
    cancel.store(true, Ordering::Relaxed);
    assert!(matches!(
        cursor.has_more(),
        Err(CypherError::Engine(Error::Cancelled))
    ));
    assert!(cursor.next_batch(1).is_err());

    let limits = QueryOptions {
        deadline: Some(std::time::Instant::now() + std::time::Duration::from_secs(2)),
        ..Default::default()
    };
    let mut cursor = db
        .prepared("MATCH (p:Person) RETURN p", limits)
        .unwrap()
        .open()
        .unwrap();
    assert!(cursor.has_more().unwrap());
    std::thread::sleep(std::time::Duration::from_millis(2100));
    assert!(matches!(
        cursor.has_more(),
        Err(CypherError::Engine(Error::Timeout))
    ));
}

/// Each query and the openCypher detail of its refusal.
fn refusals(db: &Db, cases: &[(&str, &str)]) {
    for (q, detail) in cases {
        let e = db.refusal(q, &Options::default());
        assert_eq!(e["openCypher"]["detail"], *detail, "{q}: {e}");
    }
}

/// A mistake in the query is reported before a pattern that Sparkles cannot run.
#[test]
fn a_mistake_comes_before_a_refused_path() {
    let db = db("");
    refusals(
        &db,
        &[
            ("MATCH (r)-[r*]-(b) RETURN b", "VariableTypeConflict"),
            ("MATCH (a)-[r*]->(b), (r) RETURN a", "VariableTypeConflict"),
            (
                "MATCH p = (a)-[*]->(b), (p) RETURN a",
                "VariableTypeConflict",
            ),
            ("MATCH (a)-[:KNOWS*..99]->(b) RETURN c", "UndefinedVariable"),
        ],
    );
    for (q, code) in [
        ("MATCH (a)-[r*]->(b) RETURN r", "cypher-unbounded-path"),
        ("MATCH p = (a)-[*]->(b) RETURN p", "cypher-unbounded-path"),
        (
            "MATCH (a)-[:KNOWS*..99]->(b) RETURN b",
            "cypher-path-too-long",
        ),
    ] {
        let e = db.refusal(q, &Options::default());
        assert_eq!(e["code"], code, "{q}: {e}");
    }
}

#[test]
fn syntax_errors_have_the_details_of_opencypher() {
    refusals(
        &db(""),
        &[
            ("MATCH (n $props) RETURN n", "InvalidParameterUse"),
            (
                "MATCH ()-[r:KNOWS $props]->() RETURN r",
                "InvalidParameterUse",
            ),
            (
                "MATCH (a)-[:KNOWS..]->(b) RETURN b",
                "InvalidRelationshipPattern",
            ),
            ("MATCH (n) RETURN (n)-[:KNOWS]->()", "UnexpectedSyntax"),
            (
                "MATCH (n) WITH [(n)-->()] AS x RETURN x",
                "UnexpectedSyntax",
            ),
            (
                "MATCH (n) WITH [1, (n)-->()] AS x RETURN x",
                "UnexpectedSyntax",
            ),
            ("MATCH (n) RETURN [p = (n)-->()]", "UnexpectedSyntax"),
            ("RETURN {1a: 1}", "UnexpectedSyntax"),
            ("RETURN {ok: 1, 1a: 2}", "UnexpectedSyntax"),
            ("RETURN {ok: [1, 2], 1a: 2}", "UnexpectedSyntax"),
            // no key of a map, so the number is what is wrong
            ("RETURN {ok: [1, 1a]}", "InvalidNumberLiteral"),
            ("RETURN {ok: 1a}", "InvalidNumberLiteral"),
            ("RETURN 1 # 2", "UnexpectedSyntax"),
            // the other side of a comparison with an unknown property is still read
            (
                "MATCH (n) WHERE n.nothing = m.name RETURN n",
                "UndefinedVariable",
            ),
        ],
    );
    for q in [
        "MATCH (n) RETURN [(n)-->() | 1]",
        "MATCH (n) RETURN [(n)-->(m) WHERE m.age > 1 | m.age]",
        "MATCH (n) RETURN [p = (n)-->() | p]",
    ] {
        let e = db("").refusal(q, &Options::default());
        assert_eq!(e["code"], "cypher-unsupported", "{q}: {e}");
    }
    // a pattern in a condition is no value
    let db = db("");
    assert_eq!(
        db.rows(
            "MATCH (p:Person) WHERE NOT (p)-[:KNOWS]->() AND ((p)<-[:KNOWS]-() OR false) RETURN p.name"
        ),
        [json!(["Dave"])]
    );
}

#[test]
fn an_aggregate_stands_beside_grouping_keys_alone() {
    let db = db("");
    refusals(
        &db,
        &[
            (
                "MATCH (p:Person) RETURN p.age + count(*)",
                "AmbiguousAggregationExpression",
            ),
            (
                "MATCH (p:Person) RETURN p.age + p.height, p.age + p.height + count(*)",
                "AmbiguousAggregationExpression",
            ),
            (
                "MATCH (p:Person) WITH p.name AS n, p.age + count(*) AS c RETURN n, c",
                "AmbiguousAggregationExpression",
            ),
            (
                "MATCH (p:Person) RETURN q.age + count(*)",
                "UndefinedVariable",
            ),
            (
                "MATCH (p:Person) RETURN count(*) AS c ORDER BY p.age + count(*)",
                "UndefinedVariable",
            ),
            // the constant is a key, but the name does not stand in it
            (
                "MATCH (p:Person) RETURN 1 AS k, count(*) AS c ORDER BY p.age + count(*) + 1",
                "UndefinedVariable",
            ),
            (
                "MATCH (p:Person) RETURN p.age + 1, count(*) AS c ORDER BY p.age + 1 + count(*)",
                "AmbiguousAggregationExpression",
            ),
            (
                "MATCH (p:Person) RETURN DISTINCT p.name AS n ORDER BY p.age",
                "UndefinedVariable",
            ),
        ],
    );
    let bob = "MATCH (p:Person {age: 41})";
    for q in [
        "RETURN p.age, p.age + count(*)",
        "WITH p.age AS age RETURN age, age + count(*)",
        "RETURN p.age, p.age + count(*) ORDER BY p.age + count(*)",
    ] {
        assert_eq!(db.rows(&format!("{bob} {q}")), [json!([41, 42])], "{q}");
    }
}

#[test]
fn lists_compare_and_sort_by_their_elements() {
    let db = db("");
    assert_eq!(
        db.rows(
            "RETURN [1, 2] = [1, 2], [1] = [1.0], [1] = [1, 2], [1, null] = [1, null], [1, null] = [2, null], [1] = 1"
        ),
        [json!([true, true, false, null, false, false])]
    );
    assert_eq!(
        db.rows("RETURN [1, 2] < [1, 3], [1, 2] > [1], [1, 2] < [1, null], [1] < ['a']"),
        [json!([true, true, null, null])]
    );
    // a list with a null is not equal to itself, whatever the compiler knows of its type
    let mixed = "UNWIND [[null], [1], 1, 'a', null] AS x WITH x";
    assert_eq!(
        sorted(db.rows(&format!("{mixed} WHERE x = x RETURN x"))),
        [json!(["a"]), json!([1]), json!([[1]])]
    );
    assert_eq!(
        db.rows("UNWIND [[1], 2] AS x UNWIND [[1.0], 3] AS y WITH x, y WHERE x = y RETURN x"),
        [json!([[1]])]
    );
    assert_eq!(
        db.rows(&format!("{mixed} WHERE x < [2] RETURN x")),
        [json!([[1]])]
    );
    assert_eq!(
        db.rows(&format!("{mixed} RETURN x ORDER BY x")),
        [
            json!([[1]]),
            json!([[null]]),
            json!(["a"]),
            json!([1]),
            json!([null])
        ]
    );
    let lists = "UNWIND [[2], ['a'], [], [1, 'b'], null, [1], [null, 1], [10]] AS l";
    let mut up = vec![
        json!([[]]),
        json!([["a"]]),
        json!([[1]]),
        json!([[1, "b"]]),
        json!([[2]]),
        json!([[10]]),
        json!([[null, 1]]),
        json!([null]),
    ];
    assert_eq!(db.rows(&format!("{lists} RETURN l ORDER BY l")), up);
    up.reverse();
    assert_eq!(db.rows(&format!("{lists} RETURN l ORDER BY l DESC")), up);
    assert_eq!(
        db.rows(&format!("{lists} RETURN min(l), max(l)")),
        [json!([[], [null, 1]])]
    );
}

/// The schema procedures of spec F29 §8.2: the names of the view, alone and inside a
/// query.
#[test]
fn schema_procedures_list_the_names_of_the_view() {
    let db = db("");
    assert_eq!(
        db.rows("CALL db.labels()"),
        [json!(["Company"]), json!(["Manager"]), json!(["Person"])]
    );
    assert_eq!(db.get("CALL db.labels")["data"]["fields"], json!(["label"]));
    // a predicate is a type for its nodes and a key for its literals
    assert_eq!(
        db.rows("CALL db.relationshipTypes()"),
        [json!(["KNOWS"]), json!(["WORKS_FOR"])]
    );
    assert_eq!(
        db.rows("CALL db.propertyKeys() YIELD *"),
        [
            json!(["age"]),
            json!(["name"]),
            json!(["role"]),
            json!(["since"])
        ]
    );
    let joined = db.get(
        "MATCH (m:Manager) CALL db.labels() YIELD label AS l WHERE l STARTS WITH 'P' \
         RETURN m.name AS name, l",
    );
    assert_eq!(joined["data"]["fields"], json!(["name", "l"]));
    assert_eq!(rows(&joined), [json!(["Carol", "Person"])]);
    assert_eq!(
        db.rows("CALL db.labels() YIELD label RETURN count(*) AS n"),
        [json!([3])]
    );
    refusals(
        &db,
        &[
            ("CALL db.labels() RETURN 1", "UnexpectedSyntax"),
            ("CALL db.labels(1)", "InvalidNumberOfArguments"),
            ("CALL db.labels() YIELD name", "UndefinedVariable"),
            ("CALL db.indexes()", "UnsupportedFeature"),
            (
                "MATCH (label) CALL db.labels() YIELD label RETURN 1",
                "VariableAlreadyBound",
            ),
        ],
    );
}

/// A parameter with a Cypher type keeps the type that JSON cannot say.
#[test]
fn typed_parameters_keep_their_types() {
    use oxrdf::{Literal, NamedNode};
    use sparkles_cypher::Parameter;
    let db = db("ex:alice ex:born \"1990-05-01\"^^<http://www.w3.org/2001/XMLSchema#date> .\n");
    let date = Literal::new_typed_literal(
        "1990-05-01",
        NamedNode::new("http://www.w3.org/2001/XMLSchema#date").unwrap(),
    );
    let list = [
        ("d".into(), Parameter::Literal(Arc::new(date.clone()))),
        ("x".into(), Parameter::Float(f64::INFINITY)),
        ("n".into(), Parameter::Integer(i64::MIN)),
        (
            "m".into(),
            Parameter::Map(vec![(
                "l".into(),
                Parameter::List(vec![
                    Parameter::Null,
                    Parameter::Boolean(true),
                    Parameter::String("a".into()),
                    Parameter::Literal(Arc::new(date)),
                ]),
            )]),
        ),
    ];
    let run = |query: &str| -> Vec<Vec<String>> {
        prepare(
            db.store.snapshot(),
            &db.facts,
            db.settings.clone(),
            query,
            &list[..],
            &Options::default(),
        )
        .and_then(|p| p.run(true))
        .unwrap()
        .rows()
        .map(|r| {
            r.iter()
                .map(|v| match v {
                    Value::Literal(l) => l.to_string(),
                    v => format!("{v:?}"),
                })
                .collect()
        })
        .collect()
    };
    assert_eq!(
        run("MATCH (p:Person) WHERE p.born = $d RETURN p.name, $d"),
        [[
            "\"Alice\"",
            "\"1990-05-01\"^^<http://www.w3.org/2001/XMLSchema#date>"
        ]]
    );
    assert_eq!(
        run("RETURN $x, $n, $n = -9223372036854775808"),
        [[
            "\"INF\"^^<http://www.w3.org/2001/XMLSchema#double>",
            "\"-9223372036854775808\"^^<http://www.w3.org/2001/XMLSchema#integer>",
            "\"true\"^^<http://www.w3.org/2001/XMLSchema#boolean>"
        ]]
    );
    assert!(run("RETURN $m.l AS l")[0][0].contains("1990-05-01"));
    assert_eq!(run("UNWIND $m.l AS v RETURN v").len(), 4);
}
