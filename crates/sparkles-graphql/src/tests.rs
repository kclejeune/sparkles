use super::*;
use serde_json::json;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};

const DATA: &str = r#"
@prefix ex: <http://example.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
ex:Employee rdfs:subClassOf ex:Person .
ex:p1 a ex:Person ; ex:name "Ann" ; ex:age 31 ; ex:email "ann@a.org", "ann@b.org" ;
  ex:knows ex:p2, ex:p3 ; ex:worksFor ex:o1 ;
  rdfs:label "Ann"@en, "Anne"@fr .
ex:p2 a ex:Employee ; ex:name "Bob" ; ex:age 25 ; ex:knows ex:p1 ; rdfs:label "Bob"@en .
ex:p3 a ex:Person ; ex:name "Cy" ; ex:age 45 ; ex:knows ex:p1 ; ex:worksFor ex:o1 .
ex:o1 a ex:Org ; ex:name "Acme" ; ex:population 3000000000 .
"#;

pub(crate) const SDL: &str = r#"
schema @rdf(vocab: "http://example.org/") @prefix(name: "ex", iri: "http://example.org/")
  @prefix(name: "rdfs", iri: "http://www.w3.org/2000/01/rdf-schema#") { query: Query }
type Person @rdf(iri: "ex:Person") {
  name: String
  age: Int
  email: [String!]!
  knows: [Person!]!
  knownBy: [Person!]! @rdf(iri: "ex:knows", inverse: true)
  worksFor: Org
  label: String @rdf(iri: "rdfs:label")
}
type Employee @rdf(iri: "ex:Employee") { name: String }
type Org { name: String population: Integer }
"#;

fn store() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        DATA.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn compiled(sdl: &str) -> Compiled {
    // without a Query type, the server generates one
    let sdl = sdl.replace(" { query: Query }", "");
    let sdl = if sdl.contains("extend schema") {
        sdl
    } else {
        sdl.replacen("schema @rdf", "extend schema @rdf", 1)
    };
    match Compiled::new(Config::new(sdl), 1, &|_, _, _| false) {
        Ok((c, _)) => c,
        Err(e) => panic!("{}", e.message()),
    }
}

fn run(c: &Compiled, s: &Store, q: &str) -> J {
    let r = execute_on(
        c,
        s.snapshot(),
        &Request {
            query: q.into(),
            ..Default::default()
        },
        &Options {
            explain: true,
            ..Default::default()
        },
    );
    r.body
}

#[test]
fn smoke() {
    let c = compiled(SDL);
    let s = store();
    let b = run(
        &c,
        &s,
        r#"{ person(id: "ex:p1") { id name age email knows { name } worksFor { name population } } }"#,
    );
    assert_eq!(
        b["data"],
        json!({ "person": {
            "id": "http://example.org/p1", "name": "Ann", "age": 31,
            "email": ["ann@a.org", "ann@b.org"],
            "knows": [{ "name": "Bob" }, { "name": "Cy" }],
            "worksFor": { "name": "Acme", "population": "3000000000" }
        }}),
        "{b:#}"
    );
}

fn data(b: &J) -> &J {
    assert!(b.get("errors").is_none(), "{b:#}");
    &b["data"]
}

fn codes(b: &J) -> Vec<String> {
    b["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| e["extensions"]["code"].as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn connections_and_pages() {
    let c = compiled(SDL);
    let s = store();
    let b = run(
        &c,
        &s,
        "{ allPerson(first: 2) { totalCount nodes { id } pageInfo { hasNextPage hasPreviousPage endCursor } } }",
    );
    let d = data(&b);
    assert_eq!(d["allPerson"]["totalCount"], 3, "{b:#}");
    assert_eq!(
        d["allPerson"]["nodes"],
        json!([{ "id": "http://example.org/p1" }, { "id": "http://example.org/p2" }])
    );
    assert_eq!(d["allPerson"]["pageInfo"]["hasNextPage"], true);
    assert_eq!(d["allPerson"]["pageInfo"]["hasPreviousPage"], false);
    let end = d["allPerson"]["pageInfo"]["endCursor"]
        .as_str()
        .unwrap()
        .to_string();
    let b = run(
        &c,
        &s,
        &format!(
            "{{ allPerson(first: 2, after: \"{end}\") {{ nodes {{ id }} pageInfo {{ hasNextPage hasPreviousPage }} }} }}"
        ),
    );
    let d = data(&b);
    assert_eq!(
        d["allPerson"]["nodes"],
        json!([{ "id": "http://example.org/p3" }])
    );
    assert_eq!(d["allPerson"]["pageInfo"]["hasNextPage"], false);
    assert_eq!(d["allPerson"]["pageInfo"]["hasPreviousPage"], true);
    // last without before reads the count
    let b = run(
        &c,
        &s,
        "{ allPerson(last: 1) { edges { node { id } cursor } } }",
    );
    assert_eq!(
        data(&b)["allPerson"]["edges"][0]["node"]["id"],
        "http://example.org/p3"
    );
    // a cursor of another field is refused
    let b = run(
        &c,
        &s,
        &format!("{{ allOrg(after: \"{end}\") {{ nodes {{ id }} }} }}"),
    );
    assert_eq!(codes(&b), ["CURSOR_INVALID"], "{b:#}");
}

#[test]
fn filters_and_orders() {
    let c = compiled(SDL);
    let s = store();
    let b = run(
        &c,
        &s,
        r#"{ allPerson(filter: { age: { gt: 30 }, knows: { name: { eq: "Ann" } } }) { nodes { name } } }"#,
    );
    assert_eq!(
        data(&b)["allPerson"]["nodes"],
        json!([{ "name": "Cy" }]),
        "{b:#}"
    );
    let b = run(
        &c,
        &s,
        r#"{ allPerson(filter: { name: { eq: "Ann\" } UNION { ?s ?p ?o } #" } }) { nodes { name } } }"#,
    );
    assert_eq!(data(&b)["allPerson"]["nodes"], json!([]));
    let b = run(
        &c,
        &s,
        r#"{ allPerson(orderBy: [AGE_DESC]) { nodes { name } } }"#,
    );
    assert_eq!(
        data(&b)["allPerson"]["nodes"],
        json!([{ "name": "Cy" }, { "name": "Ann" }, { "name": "Bob" }])
    );
    let b = run(
        &c,
        &s,
        r#"{ allPerson(filter: { or: [{ name: { startsWith: "B" } }, { not: { age: { lt: 40 } } }] }) { nodes { name } } }"#,
    );
    assert_eq!(
        data(&b)["allPerson"]["nodes"],
        json!([{ "name": "Bob" }, { "name": "Cy" }]),
        "{b:#}"
    );
    let b = run(
        &c,
        &s,
        r#"{ allPerson(filter: { not: { worksFor: {} } }) { nodes { name } } }"#,
    );
    assert_eq!(
        data(&b)["allPerson"]["nodes"],
        json!([{ "name": "Bob" }]),
        "{b:#}"
    );
    // a single object stands for a list of one
    for op in ["and", "or"] {
        let q = format!(
            r#"{{ allPerson(filter: {{ {op}: {{ name: {{ eq: "Bob" }} }} }}) {{ nodes {{ name }} }} }}"#
        );
        let b = run(&c, &s, &q);
        assert_eq!(
            data(&b)["allPerson"]["nodes"],
            json!([{ "name": "Bob" }]),
            "{b:#}"
        );
    }
    let b = run(
        &c,
        &s,
        r#"{ person(id: "ex:p1") { knows(orderBy: [NAME_DESC], first: 1) { name } knownBy { name } email(orderBy: DESC, first: 1) } }"#,
    );
    assert_eq!(
        data(&b)["person"],
        json!({ "knows": [{ "name": "Cy" }], "knownBy": [{ "name": "Bob" }, { "name": "Cy" }], "email": ["ann@b.org"] }),
        "{b:#}"
    );
}

#[test]
fn languages_numbers_and_lookups() {
    let c = compiled(SDL);
    let s = store();
    let b = run(
        &c,
        &s,
        r#"{ allPerson { nodes { fr: label(lang: ["fr", "en"]) de: label(lang: ["de"]) } } }"#,
    );
    assert_eq!(
        data(&b)["allPerson"]["nodes"],
        json!([{ "fr": "Anne", "de": null }, { "fr": "Bob", "de": null }, { "fr": null, "de": null }]),
        "{b:#}"
    );
    // a lookup of a node of another type, or of none, is null
    let b = run(
        &c,
        &s,
        r#"{ a: person(id: "ex:o1") { id } b: person(id: "ex:nobody") { id } c: employee(id: "ex:p2") { name } d: person(id: "ex:p2") { name } }"#,
    );
    assert_eq!(
        data(&b),
        &json!({ "a": null, "b": null, "c": { "name": "Bob" }, "d": { "name": "Bob" } })
    );
    let b = run(&c, &s, r#"{ person(id: "nope") { id } }"#);
    assert_eq!(codes(&b), ["BAD_USER_INPUT"]);
    let b = run(
        &c,
        &s,
        r#"{ node(id: "ex:o1") { __typename id ... on Org { name } } x: node(id: "ex:Employee") { __typename ... on Resource { _types } } }"#,
    );
    assert_eq!(
        data(&b),
        &json!({ "node": { "__typename": "Org", "id": "http://example.org/o1", "name": "Acme" },
                 "x": { "__typename": "Resource", "_types": [] } }),
        "{b:#}"
    );
}

#[test]
fn multiple_values_and_errors() {
    let c = compiled(SDL);
    let s = store();
    sparkles_core::sparql::update::update(
        &s,
        "INSERT DATA { <http://example.org/p3> <http://example.org/name> \"Cyrus\" }",
        &Default::default(),
    )
    .unwrap();
    let b = run(&c, &s, "{ allPerson { nodes { name } } }");
    assert_eq!(codes(&b), ["MULTIPLE_VALUES"], "{b:#}");
    assert_eq!(
        b["errors"][0]["path"],
        json!(["allPerson", "nodes", 2, "name"])
    );
    assert_eq!(b["data"]["allPerson"]["nodes"][2]["name"], J::Null);
    assert_eq!(b["data"]["allPerson"]["nodes"][0]["name"], "Ann");
    let strict = compiled(&SDL.replace("  name: String\n  age", "  name: String!\n  age"));
    let b = run(&strict, &s, "{ allPerson { nodes { name } } }");
    assert_eq!(codes(&b), ["MULTIPLE_VALUES"], "{b:#}");
    assert_eq!(b["data"]["allPerson"], J::Null, "{b:#}");
    let min = compiled(&SDL.replace(
        "  name: String\n  age",
        "  name: String @single(onMany: MIN)\n  age",
    ));
    let b = run(&min, &s, "{ person(id: \"ex:p3\") { name } }");
    assert_eq!(data(&b)["person"]["name"], "Cy");
    // Int over a value outside 32 bits
    let big = compiled(&SDL.replace("population: Integer", "population: Int"));
    let b = run(&big, &s, "{ allOrg { nodes { population } } }");
    assert_eq!(codes(&b), ["INVALID_VALUE"], "{b:#}");
}

#[test]
fn limits() {
    let c = compiled(SDL);
    let s = store();
    let b = run(
        &c,
        &s,
        "{ allPerson(first: 1000) { nodes { knows(first: 1000) { name } } } }",
    );
    assert_eq!(codes(&b), ["QUERY_TOO_COMPLEX"], "{b:#}");
    assert_eq!(b["errors"][0]["extensions"]["estimate"], 1001000);
    assert_eq!(b["errors"][0]["extensions"]["limit"], 100000);
    assert!(b.get("data").is_none());
    let b = run(&c, &s, "{ allPerson(first: -1) { nodes { name } } }");
    assert_eq!(codes(&b), ["BAD_USER_INPUT"]);
    let b = run(&c, &s, "mutation { x }");
    assert_eq!(codes(&b), ["GRAPHQL_VALIDATION_FAILED"]);
    let b = run(&c, &s, "{ allPerson { ");
    assert_eq!(codes(&b), ["GRAPHQL_PARSE_FAILED"]);
}

#[test]
fn protocol_limits_document_bytes_and_validation() {
    let c = compiled(SDL);
    let s = store();
    let repeated = "query { ...A ...A } fragment A on Query { __typename }";
    assert_eq!(data(&run(&c, &s, repeated))["__typename"], "Query");
    let mut query = String::from("{ __typename } #");
    query.push_str(&" ".repeat(MAX_DOCUMENT_BYTES - query.len()));
    assert_eq!(data(&run(&c, &s, &query))["__typename"], "Query");
    query.push(' ');
    for (document, code) in [
        (query.as_str(), "GRAPHQL_PARSE_FAILED"),
        ("{ person(id: ) { name } }", "GRAPHQL_PARSE_FAILED"),
        (
            "query { ...A } fragment A on Query { ...B } fragment B on Query { ...A }",
            "GRAPHQL_VALIDATION_FAILED",
        ),
        (
            r#"{ __type(name: "Person") { fields { type { fields { type { fields { name } } } } } } }"#,
            "QUERY_TOO_COMPLEX",
        ),
    ] {
        let body = run(&c, &s, document);
        assert_eq!(codes(&body), [code], "{body}");
        assert!(body.get("data").is_none());
        assert!(
            body["errors"][0]["message"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
    }
}

fn run_with_limits(c: &Compiled, s: &Store, query: &str, limits: plan::Limits) -> Response {
    execute_on(
        c,
        s.snapshot(),
        &Request {
            query: query.into(),
            ..Default::default()
        },
        &Options {
            limits,
            ..Default::default()
        },
    )
}

#[test]
fn protocol_limits_selection_depth_and_aliased_groups() {
    let c = compiled(SDL);
    let s = store();
    let limits = plan::Limits {
        max_depth: 2,
        max_groups: 2,
        ..Default::default()
    };
    let execute = |query: &str| run_with_limits(&c, &s, query, limits);
    let ok = execute(r#"{ a: person(id: "ex:p1") { name } b: person(id: "ex:p2") { name } }"#);
    assert_eq!(
        data(&ok.body),
        &json!({"a":{"name":"Ann"}, "b":{"name":"Bob"}})
    );
    for (query, path, depth) in [
        (
            r#"{ person(id: "ex:p1") { worksFor { name } } }"#,
            "person.worksFor.name",
            json!(3),
        ),
        (
            r#"{ a: person(id: "ex:p1") { id } b: person(id: "ex:p2") { id } c: person(id: "ex:p3") { id } }"#,
            "c",
            J::Null,
        ),
    ] {
        let r = execute(query);
        assert_eq!(codes(&r.body), ["QUERY_TOO_COMPLEX"], "{}", r.body);
        let details = &r.body["errors"][0]["extensions"];
        assert_eq!(details["limit"], 2);
        assert_eq!(details["estimate"], 3);
        assert_eq!(details["path"], path);
        assert_eq!(details["depth"], depth);
        assert!(r.body.get("data").is_none());
        assert_eq!(r.groups, 0);
    }
}

#[test]
fn protocol_limits_count_each_alias_of_the_same_node() {
    let c = compiled(SDL);
    let s = store();
    let limits = plan::Limits {
        max_nodes: 2,
        max_groups: 4,
        ..Default::default()
    };
    let two = r#"a: person(id: "ex:p1") { name } b: person(id: "ex:p1") { name }"#;
    let ok = run_with_limits(&c, &s, &format!("{{ {two} }}"), limits);
    assert_eq!(
        data(&ok.body),
        &json!({"a":{"name":"Ann"}, "b":{"name":"Ann"}})
    );

    let three = format!(r#"{{ {two} c: person(id: "ex:p1") {{ name }} }}"#);
    let refused = run_with_limits(&c, &s, &three, limits);
    assert_eq!(
        codes(&refused.body),
        ["QUERY_TOO_COMPLEX"],
        "{}",
        refused.body
    );
    let details = &refused.body["errors"][0]["extensions"];
    assert_eq!(details["estimate"], 3);
    assert_eq!(details["limit"], limits.max_nodes);
    assert!(refused.body.get("data").is_none());
    assert_eq!(refused.groups, 0);
    assert_eq!(refused.commit, None);
}

#[test]
fn protocol_limits_first_and_last_share_the_page_ceiling() {
    let c = compiled(SDL);
    let s = store();
    let limits = plan::Limits {
        max_first: 2,
        ..Default::default()
    };
    for (arg, names) in [("first", ["Ann", "Bob"]), ("last", ["Bob", "Cy"])] {
        let page = |size: u32| {
            let query = format!("{{ allPerson({arg}: {size}) {{ nodes {{ name }} }} }}");
            run_with_limits(&c, &s, &query, limits)
        };
        let ok = page(limits.max_first);
        assert_eq!(
            data(&ok.body)["allPerson"]["nodes"],
            json!([{"name":names[0]}, {"name":names[1]}]),
            "{arg}"
        );
        let refused = page(limits.max_first + 1);
        assert_eq!(
            codes(&refused.body),
            ["BAD_USER_INPUT"],
            "{arg}: {}",
            refused.body
        );
        assert_eq!(
            refused.body["errors"][0]["extensions"]["limit"],
            limits.max_first
        );
        assert!(refused.body.get("data").is_none());
        assert_eq!(refused.groups, 0);
    }
}

fn groups(c: &Compiled, s: &Store, q: &str) -> usize {
    let r = execute_on(
        c,
        s.snapshot(),
        &Request {
            query: q.into(),
            ..Default::default()
        },
        &Options {
            // the estimate of A5 is 1,000 + 1,000 × 100 = 101,000 nodes
            limits: plan::Limits {
                max_nodes: 200_000,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    assert!(r.body.get("errors").is_none(), "{:#}", r.body);
    r.groups
}

#[test]
fn groups_do_not_grow_with_nodes() {
    let c = compiled(SDL);
    let s = store();
    let q = "{ allPerson(first: 1000) { nodes { name knows { name } } } }";
    assert_eq!(groups(&c, &s, q), 2);
    let q = "{ allPerson(first: 1000) { nodes { name email knows { name } } } }";
    assert_eq!(groups(&c, &s, q), 3);
}

#[test]
fn explained_sparql_returns_the_group_rows() {
    let c = compiled(SDL);
    let s = store();
    let b = run(
        &c,
        &s,
        r#"{ allPerson(filter: { age: { gte: 25 } }, orderBy: [NAME_ASC]) { totalCount nodes { name email knows(first: 1) { name label(lang: ["en"]) } } } }"#,
    );
    let plan = b["extensions"]["sparkles"]["plan"]
        .as_array()
        .unwrap()
        .clone();
    assert!(plan.len() >= 4, "{b:#}");
    for g in plan {
        let text = g["sparql"].as_str().unwrap();
        let r = sparkles_core::sparql::query(s.snapshot(), text, &Default::default())
            .unwrap_or_else(|e| panic!("{text}: {e}"));
        assert_eq!(r.len() as u64, g["rows"].as_u64().unwrap(), "{text}");
    }
}

#[test]
fn introspection() {
    let c = compiled(SDL);
    let s = store();
    let b = run(
        &c,
        &s,
        "{ __schema { queryType { name } types { name } } __type(name: \"Person\") { fields { name } } }",
    );
    let d = data(&b);
    assert_eq!(d["__schema"]["queryType"]["name"], "Query");
    assert!(d["__type"]["fields"].as_array().unwrap().len() >= 7);
    let mut cfg = c.config.clone();
    cfg.introspection = false;
    let off = Compiled::new(cfg, 2, &|_, _, _| true).unwrap().0;
    let reader = Options {
        admin: false,
        ..Default::default()
    };
    let ask = |q: &str| {
        execute_on(
            &off,
            s.snapshot(),
            &Request {
                query: q.into(),
                ..Default::default()
            },
            &reader,
        )
        .body
    };
    assert_eq!(
        codes(&ask("{ __schema { queryType { name } } }")),
        ["GRAPHQL_VALIDATION_FAILED"]
    );
    assert_eq!(ask("{ __typename }")["data"]["__typename"], "Query");
}

const ABSTRACT_DATA: &str = r#"
@prefix ex: <http://example.org/> .
ex:p1 a ex:Person ; ex:name "Ann" ; ex:member ex:o1, ex:p2 ;
  ex:address [ a ex:Address ; ex:city "Paris" ; ex:country ex:fr ] .
ex:p2 a ex:Person ; ex:name "Bob" .
ex:o1 a ex:Org ; ex:name "Acme" .
ex:fr a ex:Country ; ex:name "France" .
ex:x ex:member ex:thing .
ex:thing a ex:Unmapped .
"#;

const ABSTRACT_SDL: &str = r#"
extend schema @rdf(vocab: "http://example.org/") @prefix(name: "ex", iri: "http://example.org/")
interface Agent { name: String }
type Person implements Agent { name: String member: [Member!]! agents: [Agent!]! @rdf(iri: "ex:member") address: Address }
type Org implements Agent { name: String }
union Member = Person | Org
type Address { city: String country: Country }
type Country { name: String }
"#;

#[test]
fn interfaces_unions_and_blank_nodes() {
    let c = compiled(ABSTRACT_SDL);
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        ABSTRACT_DATA.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let b = run(
        &c,
        &s,
        r#"{ person(id: "ex:p1") {
             member { __typename ... on Person { name } ... on Org { oname: name } }
             agents { __typename name }
             address { id city country { name } } } }"#,
    );
    let d = data(&b);
    assert_eq!(
        d["person"]["member"],
        json!([{ "__typename": "Org", "oname": "Acme" }, { "__typename": "Person", "name": "Bob" }]),
        "{b:#}"
    );
    assert_eq!(
        d["person"]["agents"],
        json!([{ "__typename": "Org", "name": "Acme" }, { "__typename": "Person", "name": "Bob" }])
    );
    assert_eq!(d["person"]["address"]["country"]["name"], "France");
    // a blank node is looked up by its label
    let id = d["person"]["address"]["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("_:"), "{id}");
    let b = run(
        &c,
        &s,
        &format!("{{ address(id: \"{id}\") {{ city }} node(id: \"{id}\") {{ __typename }} }}"),
    );
    assert_eq!(
        data(&b),
        &json!({ "address": { "city": "Paris" }, "node": { "__typename": "Address" } })
    );
    // a node of no possible type is an error under a union
    let b = run(&c, &s, r#"{ node(id: "ex:thing") { __typename } }"#);
    assert_eq!(data(&b)["node"]["__typename"], "Resource");
}

#[test]
fn mapping_errors_name_their_lines() {
    let bad = "type Person { name: String }\ntype Org @rdf(iri: \"foo:Org\") { name: String }\n";
    let e = Compiled::new(Config::new(bad), 1, &|_, _, _| true)
        .err()
        .unwrap();
    let msg = e.message();
    assert!(msg.contains("line 1") && msg.contains("vocab"), "{msg}");
    assert!(
        msg.contains("line 2") && msg.contains("undeclared prefix"),
        "{msg}"
    );
    let bad = "extend schema @rdf(vocab: \"http://x.org/\")\ntype PersonFilter { a: String }\ntype Person { id: ID! @rdf(iri: \"http://x.org/id\") b(x: Int): String c: Int @rdf(inverse: true) }\n";
    let msg = Compiled::new(Config::new(bad), 1, &|_, _, _| true)
        .err()
        .unwrap()
        .message();
    assert!(msg.contains("PersonFilter"), "{msg}");
    let bad = "extend schema @rdf(vocab: \"http://x.org/\")\ntype Person { id: ID! @rdf(iri: \"http://x.org/id\") b(x: Int): String c: Int @rdf(inverse: true) }\n";
    let msg = Compiled::new(Config::new(bad), 1, &|_, _, _| true)
        .err()
        .unwrap()
        .message();
    assert!(msg.contains("Person.id"), "{msg}");
    assert!(msg.contains("declares arguments"), "{msg}");
    assert!(msg.contains("inverse"), "{msg}");
    // a non-null field the guard does not back is a warning
    let ok =
        "extend schema @rdf(vocab: \"http://x.org/\")\ntype Person { name: String! age: Int! }\n";
    let (_, warnings) = Compiled::new(Config::new(ok), 1, &|_, p, _| p.ends_with("name")).unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].starts_with("Person.age"), "{warnings:?}");
}

// ------------------------------------------------------------------- mutations ------

fn writable(sdl: &str) -> Compiled {
    writable_in(sdl, None, None)
}

fn writable_in(sdl: &str, data_graph: Option<&str>, graph: Option<&str>) -> Compiled {
    let mut cfg = Config::new(sdl.replace(" { query: Query }", "").replacen(
        "schema @rdf",
        "extend schema @rdf",
        1,
    ));
    if let Some(d) = data_graph {
        cfg.data_graph = sparkles_core::guard::config::DataGraphSel::Named(d.into());
    }
    cfg.mutations = Some(Mutations {
        graph: graph.map(str::to_string),
    });
    match Compiled::new(cfg, 1, &|_, _, _| false) {
        Ok((c, _)) => c,
        Err(e) => panic!("{}", e.message()),
    }
}

fn change_as(
    c: &Compiled,
    s: &Store,
    q: &str,
    w: sparkles_core::guard::WriteOptions,
) -> sparkles_core::Result<Response> {
    let req = Request {
        query: q.into(),
        ..Default::default()
    };
    mutate(c, s, &req, &Options::default(), w)
}

fn change(c: &Compiled, s: &Store, q: &str) -> J {
    change_as(c, s, q, Default::default()).unwrap().body
}

/// A refused mutation: its codes, and nothing committed.
fn refused(c: &Compiled, s: &Store, q: &str) -> Vec<String> {
    let (head, quads) = (s.snapshot().commit, s.snapshot().len());
    let r = change_as(c, s, q, Default::default()).unwrap();
    assert!(r.receipt.is_none(), "{:#}", r.body);
    assert!(r.body.get("data").is_none(), "{:#}", r.body);
    assert_eq!((s.snapshot().commit, s.snapshot().len()), (head, quads));
    codes(&r.body)
}

fn ask(s: &Store, q: &str) -> bool {
    let q = format!(
        "PREFIX ex: <http://example.org/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> ASK {{ {q} }}"
    );
    let r = sparkles_core::sparql::query(s.snapshot(), &q, &Default::default()).unwrap();
    r.boolean
}

#[test]
fn mutations_are_off_by_default() {
    let c = compiled(SDL);
    assert!(!c.api_sdl.contains("type Mutation"));
    let s = store();
    let q = r#"mutation { deletePerson(id: "ex:p1") }"#;
    assert_eq!(refused(&c, &s, q), ["GRAPHQL_VALIDATION_FAILED"]);
    // and a schema that has them does not run them as queries
    let c = writable(SDL);
    assert!(
        c.api_sdl
            .contains("createPerson(input: PersonCreateInput!)")
    );
    let b = run(&c, &s, q);
    assert_eq!(codes(&b), ["GRAPHQL_VALIDATION_FAILED"], "{b:#}");
    assert!(ask(&s, "ex:p1 a ex:Person"));
}

#[test]
fn create_update_delete() {
    let (c, s) = (writable(SDL), store());
    let head = s.snapshot().commit;
    let r = change_as(
        &c,
        &s,
        r#"mutation {
          createPerson(input: { id: "ex:p9", name: "Dee", age: 50, email: ["d@x.org", "d@x.org"],
                                knows: ["ex:p1", "ex:p9"], knownBy: ["ex:p2"], worksFor: "ex:o1" }) {
            id name age email knows { name } knownBy { name } worksFor { name }
          }
        }"#,
        Default::default(),
    )
    .unwrap();
    assert_eq!(
        data(&r.body)["createPerson"],
        json!({
            "id": "http://example.org/p9", "name": "Dee", "age": 50, "email": ["d@x.org"],
            "knows": [{ "name": "Ann" }, { "name": "Dee" }],
            "knownBy": [{ "name": "Bob" }, { "name": "Dee" }],
            "worksFor": { "name": "Acme" }
        })
    );
    let receipt = r.receipt.unwrap();
    assert!(receipt.committed);
    assert_eq!(receipt.commit.seq, head + 1);
    assert_eq!(r.body["extensions"]["sparkles"]["commit"], head + 1);
    assert_eq!(
        r.body["extensions"]["sparkles"]["receipt"]["commit"]["seq"],
        head + 1
    );
    assert!(ask(
        &s,
        "ex:p9 a ex:Person ; ex:age 50 . ex:p2 ex:knows ex:p9"
    ));

    // omitted fields stay, null clears, and a list is replaced or edited
    let b = change(
        &c,
        &s,
        r#"mutation {
          updatePerson(id: "ex:p1", input: { age: 32, worksFor: null,
              email: { add: ["new@a.org"], remove: ["ann@b.org", "nobody@x.org"] },
              knows: { set: ["ex:p3"] } }) {
            name age email knows { name } worksFor { name }
          }
        }"#,
    );
    assert_eq!(
        data(&b)["updatePerson"],
        json!({ "name": "Ann", "age": 32, "email": ["ann@a.org", "new@a.org"],
                "knows": [{ "name": "Cy" }], "worksFor": null })
    );
    assert!(!ask(&s, "ex:p1 ex:age 31"));

    // a deleted node leaves no triple, incoming links included
    let b = change(&c, &s, r#"mutation { deletePerson(id: "ex:p1") }"#);
    assert_eq!(data(&b)["deletePerson"], "http://example.org/p1");
    assert!(!ask(&s, "{ ex:p1 ?p ?o } UNION { ?s ?p ex:p1 }"));

    // without an id the server mints one
    let b = change(
        &c,
        &s,
        r#"mutation { createOrg(input: { name: "New", population: "3000000000" }) { id population } }"#,
    );
    let o = &data(&b)["createOrg"];
    assert!(o["id"].as_str().unwrap().starts_with("urn:uuid:"), "{b:#}");
    assert_eq!(o["population"], "3000000000");
}

/// A mutation's nested connection is read from the commit it makes, where the cursors of
/// an earlier commit mean nothing. Those are refused before anything is written.
#[test]
fn mutations_answer_nested_connections_without_cursors() {
    let (c, s) = (writable(SDL), store());
    let b = change(
        &c,
        &s,
        r#"mutation { updatePerson(id: "ex:p1", input: { age: 32 }) {
             age knowsConnection(first: 1) { totalCount edges { cursor node { name } } pageInfo { hasNextPage } } } }"#,
    );
    let conn = &data(&b)["updatePerson"]["knowsConnection"];
    assert_eq!(conn["totalCount"], 2, "{b:#}");
    assert_eq!(conn["edges"][0]["node"]["name"], "Bob");
    assert_eq!(conn["pageInfo"]["hasNextPage"], true);
    let at = conn["edges"][0]["cursor"].as_str().unwrap();
    // a query goes on from the commit of the mutation
    let b = run(
        &c,
        &s,
        &format!(
            r#"{{ person(id: "ex:p1") {{ knowsConnection(first: 1, after: "{at}") {{ nodes {{ name }} }} }} }}"#
        ),
    );
    assert_eq!(
        data(&b)["person"]["knowsConnection"]["nodes"],
        json!([{ "name": "Cy" }])
    );
    for arg in ["first: 1, after", "last: 1, before"] {
        let q = format!(
            r#"mutation {{ updatePerson(id: "ex:p1", input: {{ age: 33 }}) {{ knowsConnection({arg}: "{at}") {{ nodes {{ name }} }} }} }}"#
        );
        assert_eq!(refused(&c, &s, &q), ["CURSOR_INVALID"], "{arg}");
    }
}

#[test]
fn mutations_of_a_request_are_one_write() {
    let (c, s) = (writable(SDL), store());
    // a later field sees the ones before it, and one commit has them all
    let head = s.snapshot().commit;
    let b = change(
        &c,
        &s,
        r#"mutation {
          o: createOrg(input: { id: "ex:o9", name: "Nine" }) { name }
          p: updatePerson(id: "ex:p2", input: { worksFor: "ex:o9" }) { worksFor { name } }
          x: updateOrg(id: "ex:o9", input: { name: "Ten" }) { name }
        }"#,
    );
    // every selection is answered from the commit
    assert_eq!(
        data(&b),
        &json!({ "o": { "name": "Ten" }, "p": { "worksFor": { "name": "Ten" } }, "x": { "name": "Ten" } })
    );
    assert_eq!(s.snapshot().commit, head + 1);
    // a failure undoes the fields before it
    let b = change_as(
        &c,
        &s,
        r#"mutation { a: createOrg(input: { id: "ex:oa" }) { id }
                      b: deleteOrg(id: "ex:nobody") }"#,
        Default::default(),
    )
    .unwrap()
    .body;
    assert_eq!(codes(&b), ["NOT_FOUND"], "{b:#}");
    assert_eq!(b["errors"][0]["path"], json!(["b"]));
    assert!(!ask(&s, "ex:oa ?p ?o"));
}

#[test]
fn mutations_check_nodes_links_and_values() {
    let (c, s) = (writable(SDL), store());
    for (q, code) in [
        (
            r#"createPerson(input: { id: "ex:p1" }) { id }"#,
            "ALREADY_EXISTS",
        ),
        (
            r#"createPerson(input: { id: "_:b0" }) { id }"#,
            "BAD_USER_INPUT",
        ),
        (
            r#"updatePerson(id: "ex:o1", input: { name: "x" }) { id }"#,
            "NOT_FOUND",
        ),
        (r#"deletePerson(id: "ex:o1")"#, "NOT_FOUND"),
        // a link to a missing node, and to one of another type
        (
            r#"createPerson(input: { worksFor: "ex:none" }) { id }"#,
            "NOT_FOUND",
        ),
        (
            r#"updatePerson(id: "ex:p1", input: { worksFor: "ex:p2" }) { id }"#,
            "NOT_FOUND",
        ),
        (
            r#"updatePerson(id: "ex:p1", input: { email: { set: [], add: ["x"] } }) { id }"#,
            "BAD_USER_INPUT",
        ),
        (
            r#"updatePerson(id: "ex:p1", input: { email: { add: ["x"], remove: ["x"] } }) { id }"#,
            "BAD_USER_INPUT",
        ),
        // a String would drop the languages of the labels
        (
            r#"updatePerson(id: "ex:p1", input: { label: "x" }) { id }"#,
            "BAD_USER_INPUT",
        ),
        (
            r#"createPerson(input: { nope: 1 }) { id }"#,
            "GRAPHQL_VALIDATION_FAILED",
        ),
    ] {
        assert_eq!(
            refused(&c, &s, &format!("mutation {{ {q} }}")),
            [code],
            "{q}"
        );
    }
}

#[test]
fn language_values() {
    let sdl = r#"schema @rdf(vocab: "http://example.org/")
  @prefix(name: "ex", iri: "http://example.org/")
  @prefix(name: "rdfs", iri: "http://www.w3.org/2000/01/rdf-schema#")
type Person { label: LangString @rdf(iri: "rdfs:label") }
"#;
    let (c, s) = (writable(sdl), store());
    let set = |v: &str| {
        let q = format!(
            r#"mutation {{ updatePerson(id: "ex:p1", input: {{ label: {v} }}) {{ id }} }}"#
        );
        data(&change(&c, &s, &q));
    };
    // one value per language
    set(r#"{ value: "Annie", language: "en" }"#);
    assert!(ask(&s, r#"ex:p1 rdfs:label "Annie"@en, "Anne"@fr"#));
    assert!(!ask(&s, r#"ex:p1 rdfs:label "Ann"@en"#));
    set("null");
    assert!(!ask(&s, "ex:p1 rdfs:label ?l"));
}

#[test]
fn a_mutation_that_changes_nothing_does_not_commit() {
    let (c, s) = (writable(SDL), store());
    let head = s.snapshot().commit;
    let r = change_as(
        &c,
        &s,
        r#"mutation { updatePerson(id: "ex:p1", input: { name: "Ann", email: { set: ["ann@b.org", "ann@a.org"] } }) { name } }"#,
        Default::default(),
    )
    .unwrap();
    assert_eq!(data(&r.body)["updatePerson"]["name"], "Ann");
    assert!(!r.receipt.unwrap().committed);
    assert_eq!(s.snapshot().commit, head);
}

#[test]
fn blank_nodes_are_changed_in_place() {
    let (c, s) = (writable(SDL), store());
    sparkles_core::sparql::update::update(
        &s,
        "PREFIX ex: <http://example.org/> INSERT DATA { [] a ex:Org ; ex:name \"Blank\" }",
        &Default::default(),
    )
    .unwrap();
    let b = run(
        &c,
        &s,
        r#"{ allOrg(filter: { name: { eq: "Blank" } }) { nodes { id } } }"#,
    );
    let id = data(&b)["allOrg"]["nodes"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(id.starts_with("_:"), "{id}");
    let b = change(
        &c,
        &s,
        &format!(
            r#"mutation {{ updateOrg(id: "{id}", input: {{ name: "Named" }}) {{ id name }}
                           updatePerson(id: "ex:p2", input: {{ worksFor: "{id}" }}) {{ worksFor {{ id }} }} }}"#
        ),
    );
    assert_eq!(
        data(&b),
        &json!({ "updateOrg": { "id": id, "name": "Named" }, "updatePerson": { "worksFor": { "id": id } } })
    );
    assert!(ask(
        &s,
        r#"ex:p2 ex:worksFor ?o . ?o ex:name "Named" . FILTER(isBlank(?o))"#
    ));
    assert!(!ask(&s, r#"?o ex:name "Blank""#));
}

#[test]
fn a_named_write_graph() {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        br#"@prefix ex: <http://example.org/> .
ex:g { ex:p1 a ex:Person ; ex:name "Ann" }
ex:h { ex:p1 ex:age 31 . ex:p2 a ex:Person ; ex:name "Bob" }"#
            .to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    let c = writable_in(SDL, Some("union"), Some("http://example.org/g"));
    let b = change(
        &c,
        &s,
        r#"mutation { updatePerson(id: "ex:p1", input: { name: "Anna" }) { name age } }"#,
    );
    assert_eq!(
        data(&b)["updatePerson"],
        json!({ "name": "Anna", "age": 31 })
    );
    assert!(ask(&s, r#"GRAPH ex:g { ex:p1 ex:name "Anna" }"#));
    // a value or a member of another graph cannot be replaced or removed
    for q in [
        r#"mutation { updatePerson(id: "ex:p1", input: { age: 40 }) { age } }"#,
        r#"mutation { deletePerson(id: "ex:p2") }"#,
    ] {
        assert_eq!(refused(&c, &s, q), ["CONFLICT"], "{q}");
    }
    let b = change(
        &c,
        &s,
        r#"mutation { createOrg(input: { id: "ex:o1", name: "O" }) { name } }"#,
    );
    assert_eq!(data(&b)["createOrg"]["name"], "O");
    assert!(ask(&s, "GRAPH ex:g { ex:o1 a ex:Org }"));
}

#[test]
fn write_options_apply_to_mutations() {
    use sparkles_core::Error;
    use sparkles_core::guard::WriteOptions;
    let (c, s) = (writable(SDL), store());
    let head = s.snapshot().commit;
    let q = r#"mutation { deletePerson(id: "ex:p1") }"#;
    let past = WriteOptions {
        deadline: Some(Instant::now()),
        ..Default::default()
    };
    assert!(matches!(change_as(&c, &s, q, past), Err(Error::Timeout)));
    let cancelled = WriteOptions {
        cancel: Some(Arc::new(std::sync::atomic::AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(matches!(
        change_as(&c, &s, q, cancelled),
        Err(Error::Cancelled)
    ));
    assert_eq!(s.snapshot().commit, head);
    assert!(ask(&s, "ex:p1 a ex:Person"));
}

#[test]
fn concurrent_creates_of_one_node() {
    let (c, s) = (writable(SDL), store());
    let n = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..8)
            .map(|i| {
                let (c, s) = (&c, &s);
                scope.spawn(move || {
                    let q = format!(
                        r#"mutation {{ createOrg(input: {{ id: "ex:race", name: "n{i}" }}) {{ id }} }}"#
                    );
                    change_as(c, s, &q, Default::default())
                        .unwrap()
                        .receipt
                        .is_some()
                })
            })
            .collect();
        runs.into_iter()
            .filter_map(|r| r.join().unwrap().then_some(()))
            .count()
    });
    assert_eq!(n, 1);
}

/// A refused mutation with variables: its codes, and nothing committed.
fn refused_with(c: &Compiled, s: &Store, q: &str, vars: J) -> Vec<String> {
    let (head, quads) = (s.snapshot().commit, s.snapshot().len());
    let req = Request {
        query: q.into(),
        variables: vars.as_object().unwrap().clone(),
        ..Default::default()
    };
    let r = mutate(c, s, &req, &Options::default(), Default::default()).unwrap();
    assert!(r.receipt.is_none(), "{q}: {:#}", r.body);
    assert!(r.body.get("data").is_none(), "{q}: {:#}", r.body);
    assert_eq!((s.snapshot().commit, s.snapshot().len()), (head, quads));
    codes(&r.body)
}

#[test]
fn missing_and_null_arguments_are_refused_before_the_write() {
    let sdl = SDL.replace("label: String @rdf", "tag: RDFTerm label: LangString @rdf");
    let (c, s) = (writable(&sdl), store());
    // a variable with a default may stand where a value is needed, and still be null
    for q in [
        "mutation($v: PersonCreateInput = {}) { createPerson(input: $v) { id } }",
        r#"mutation($v: PersonUpdateInput = {}) { updatePerson(id: "ex:p1", input: $v) { id } }"#,
        r#"mutation($v: ID = "ex:p1") { deletePerson(id: $v) }"#,
        r#"mutation($v: String = "x") { updatePerson(id: "ex:p1", input: { label: { value: $v, language: "en" } }) { id } }"#,
        r#"mutation($v: String = "x") { createPerson(input: { id: "ex:n", tag: { kind: "LITERAL", value: $v } }) { id } }"#,
        r#"mutation($v: String = "x") { updatePerson(id: "ex:p1", input: { email: { set: ["a", $v] } }) { id } }"#,
        // a field before the one at fault is not written either
        r#"mutation($v: ID = "ex:p1") { createOrg(input: { id: "ex:first" }) { id } ... on Mutation { deletePerson(id: $v) } }"#,
    ] {
        assert_eq!(
            refused_with(&c, &s, q, json!({ "v": null })),
            ["BAD_USER_INPUT"],
            "{q}"
        );
    }
    // the same requests run with their defaults
    let b = change(
        &c,
        &s,
        r#"mutation($v: String = "Annie") { updatePerson(id: "ex:p1", input: { label: { value: $v, language: "en" } }) { id } }"#,
    );
    data(&b);
    assert!(ask(&s, r#"ex:p1 rdfs:label "Annie"@en"#));
}

#[test]
fn ids_are_strings_and_single_fields_take_one_value() {
    let (c, s) = (writable(SDL), store());
    for q in [
        // `ID` admits integers, which name no node
        "createPerson(input: { id: 5 }) { id }",
        r#"updatePerson(id: 5, input: { name: "x" }) { id }"#,
        "deletePerson(id: 5)",
        "createPerson(input: { worksFor: 5 }) { id }",
        // `Integer` is a custom scalar, which passes validation with any value
        r#"updateOrg(id: "ex:o1", input: { population: [] }) { id }"#,
        r#"updateOrg(id: "ex:o1", input: { population: [1, 2] }) { id }"#,
        r#"updateOrg(id: "ex:o1", input: { population: [1] }) { id }"#,
        "createOrg(input: { population: [1, 2] }) { id }",
    ] {
        assert_eq!(
            refused(&c, &s, &format!("mutation {{ {q} }}")),
            ["BAD_USER_INPUT"],
            "{q}"
        );
    }
    let q = "mutation($v: Integer) { updateOrg(id: \"ex:o1\", input: { population: $v }) { id } }";
    assert_eq!(
        refused_with(&c, &s, q, json!({ "v": [1, 2] })),
        ["BAD_USER_INPUT"]
    );
    assert!(ask(&s, "ex:o1 ex:population 3000000000"));
}

#[test]
fn a_removed_value_does_not_stay_in_another_graph() {
    let store = || {
        let s = Store::in_memory(StoreOptions::default());
        s.load(&[Source::from_bytes(
            br#"@prefix ex: <http://example.org/> .
ex:g { ex:p1 a ex:Person ; ex:name "Ann" ; ex:email "a", "b" ; ex:knows ex:p2 . ex:p2 a ex:Person }
ex:h { ex:p1 ex:name "Ann" ; ex:email "b" ; ex:knows ex:p2 }"#
                .to_vec(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
        s
    };
    let c = writable_in(SDL, Some("union"), Some("http://example.org/g"));
    let q = |input: &str| {
        format!(
            r#"mutation {{ updatePerson(id: "ex:p1", input: {{ {input} }}) {{ name email }} }}"#
        )
    };
    // the write graph and the other one have the same value
    let s = store();
    for input in [
        r#"name: "Anna""#,
        "name: null",
        r#"email: { remove: ["b"] }"#,
        r#"email: { add: ["c"], remove: ["b"] }"#,
        r#"email: { set: ["a"] }"#,
        "email: { set: [] }",
        "email: null",
        r#"knows: { remove: ["ex:p2"] }"#,
    ] {
        assert_eq!(refused(&c, &s, &q(input)), ["CONFLICT"], "{input}");
    }
    let inverse = r#"mutation { updatePerson(id: "ex:p2", input: { knownBy: null }) { id } }"#;
    assert_eq!(refused(&c, &s, inverse), ["CONFLICT"]);
    // a value that stays, and one of the write graph alone
    for (input, emails) in [
        (
            r#"name: "Ann", email: { set: ["b", "a"] }"#,
            json!(["a", "b"]),
        ),
        (r#"email: { remove: ["a", "none"] }"#, json!(["b"])),
        (r#"email: { set: ["b", "c"] }"#, json!(["b", "c"])),
    ] {
        let b = change(&c, &store(), &q(input));
        assert_eq!(
            data(&b)["updatePerson"],
            json!({ "name": "Ann", "email": emails }),
            "{input}"
        );
    }
}

#[test]
fn a_mutation_stays_within_its_memory() {
    use sparkles_core::sparql::pool::QueryPool;
    use sparkles_core::{BudgetKind, Error};
    let (c, s) = (writable(SDL), store());
    let head = s.snapshot().commit;
    let grant = Arc::new(QueryPool::new(1 << 30).empty_grant());
    let mut opts = Options::default();
    opts.query.max_memory_bytes = Some(4 << 20);
    opts.query.grant = Some(grant.clone());
    let emails = |n: usize| -> Vec<String> {
        (0..n)
            .map(|i| format!("{i}{}", "x".repeat(1 << 16)))
            .collect()
    };
    let req = |n: usize| Request {
        query:
            r#"mutation($e: [String!]) { createPerson(input: { id: "ex:big", email: $e }) { id } }"#
                .into(),
        variables: json!({ "e": emails(n) }).as_object().unwrap().clone(),
        ..Default::default()
    };
    // 8 MiB of values
    match mutate(&c, &s, &req(128), &opts, Default::default()) {
        Err(Error::BudgetExceeded(b)) => assert_eq!(b.kind, BudgetKind::Memory),
        r => panic!("{:?}", r.map(|r| r.body)),
    }
    assert_eq!(s.snapshot().commit, head);
    assert_eq!(grant.used(), 0);
    let r = mutate(&c, &s, &req(8), &opts, Default::default()).unwrap();
    assert!(r.receipt.is_some_and(|r| r.committed), "{:#}", r.body);
    assert_eq!(grant.used(), 0);

    // a delete does not decode the values it removes
    let long = "y".repeat(2 << 20);
    sparkles_core::sparql::update::update(
        &s,
        &format!("PREFIX ex: <http://example.org/> INSERT DATA {{ ex:big ex:email \"{long}\" }}"),
        &Default::default(),
    )
    .unwrap();
    opts.query.max_memory_bytes = Some(1 << 20);
    let req = Request {
        query: r#"mutation { deletePerson(id: "ex:big") }"#.into(),
        ..Default::default()
    };
    let r = mutate(&c, &s, &req, &opts, Default::default()).unwrap();
    assert_eq!(data(&r.body)["deletePerson"], "http://example.org/big");
    assert!(!ask(&s, "ex:big ?p ?o"));
    assert_eq!(grant.used(), 0);
}

#[test]
fn every_use_of_a_variable_counts_against_the_memory() {
    use sparkles_core::sparql::pool::QueryPool;
    use sparkles_core::{BudgetKind, Error};
    let (c, s) = (writable(SDL), store());
    let head = s.snapshot().commit;
    let grant = Arc::new(QueryPool::new(1 << 30).empty_grant());
    let mut opts = Options::default();
    opts.query.max_memory_bytes = Some(4 << 20);
    opts.query.grant = Some(grant.clone());
    let run = |body: &str| {
        let req = Request {
            query: format!("mutation($v: String!) {{ {body} }}"),
            variables: json!({ "v": "x".repeat(1 << 18) })
                .as_object()
                .unwrap()
                .clone(),
            ..Default::default()
        };
        mutate(&c, &s, &req, &opts, Default::default())
    };
    // 256 KiB, named 64 times for one distinct value
    let update = |n: usize| {
        let values = vec!["$v"; n].join(", ");
        format!(r#"updatePerson(id: "ex:p1", input: {{ email: {{ add: [{values}] }} }}) {{ id }}"#)
    };
    // and in the filters of the selections
    let fields: String = (0..30)
        .map(|i| format!("k{i}: knows(filter: {{ name: {{ eq: $v }} }}) {{ id }} "))
        .collect();
    let filters = format!(r#"updatePerson(id: "ex:p1", input: {{ name: "Zoe" }}) {{ {fields} }}"#);
    for body in [update(64), filters] {
        match run(&body) {
            Err(Error::BudgetExceeded(b)) => assert_eq!(b.kind, BudgetKind::Memory),
            r => panic!("{:?}", r.map(|r| codes(&r.body))),
        }
        assert_eq!(s.snapshot().commit, head);
        assert_eq!(grant.used(), 0);
    }
    // two uses fit
    let r = run(&update(2)).unwrap();
    assert!(r.receipt.is_some_and(|r| r.committed));
    assert_eq!(grant.used(), 0);
}

#[test]
fn expanded_iris_count_against_the_memory() {
    use sparkles_core::sparql::pool::QueryPool;
    use sparkles_core::{BudgetKind, Error};
    // ids of a few bytes that expand to 32 KiB
    let long = format!("http://example.org/{}/", "x".repeat(1 << 15));
    let sdl = SDL.replacen(
        "@prefix(name: \"ex\"",
        &format!("@prefix(name: \"long\", iri: \"{long}\") @prefix(name: \"ex\""),
        1,
    );
    let (c, s) = (writable(&sdl), store());
    let head = s.snapshot().commit;
    let grant = Arc::new(QueryPool::new(1 << 30).empty_grant());
    let mut opts = Options::default();
    opts.query.max_memory_bytes = Some(4 << 20);
    opts.query.grant = Some(grant.clone());
    let run = |body: &str| {
        let req = Request {
            query: format!("mutation {{ {body} }}"),
            ..Default::default()
        };
        mutate(&c, &s, &req, &opts, Default::default())
    };
    let ids = |n: usize| {
        let ids: Vec<String> = (0..n).map(|i| format!("\"long:{i}\"")).collect();
        ids.join(", ")
    };
    let filter = |n: usize| {
        format!(
            r#"createPerson(input: {{ id: "ex:n" }}) {{ knows(filter: {{ id: {{ in: [{}] }} }}) {{ id }} }}"#,
            ids(n)
        )
    };
    let roots: String = (0..40)
        .map(|i| format!(r#"c{i}: createPerson(input: {{ id: "long:{i}" }}) {{ id }} "#))
        .collect();
    let links = format!(
        r#"updatePerson(id: "ex:p1", input: {{ knows: {{ add: [{}] }} }}) {{ id }}"#,
        ids(200)
    );
    for body in [filter(200), roots, links] {
        match run(&body) {
            Err(Error::BudgetExceeded(b)) => assert_eq!(b.kind, BudgetKind::Memory),
            r => panic!("{:?}", r.map(|r| codes(&r.body))),
        }
        assert_eq!(s.snapshot().commit, head);
        assert_eq!(grant.used(), 0);
    }
    // a few fit
    let r = run(&filter(2)).unwrap();
    assert!(r.receipt.is_some_and(|r| r.committed));
    assert_eq!(grant.used(), 0);
}

#[test]
fn invalid_filters_are_refused_before_the_write() {
    let (c, s) = (writable(SDL), store());
    for filter in [
        "{ id: { eq: 5 } }",
        r#"{ id: { in: ["ex:p2", "no iri"] } }"#,
        "{ not: { id: { eq: 5 } } }",
        "{ or: [{ name: { eq: \"Bob\" } }, { knows: { id: { eq: 5 } } }] }",
        r#"{ worksFor: { population: { gt: "many" } } }"#,
        // a single object stands for a list of one
        "{ and: { id: { eq: 5 } } }",
        "{ or: { id: { eq: 5 } } }",
        "{ not: { and: { knows: { or: { id: { eq: 5 } } } } } }",
    ] {
        for q in [
            format!(
                r#"updatePerson(id: "ex:p1", input: {{ name: "Zoe" }}) {{ knows(filter: {filter}) {{ id }} }}"#
            ),
            // a node without links never runs the filter's group
            format!(
                r#"createPerson(input: {{ id: "ex:n" }}) {{ knows {{ knows(filter: {filter}) {{ id }} }} }}"#
            ),
        ] {
            assert_eq!(
                refused(&c, &s, &format!("mutation {{ {q} }}")),
                ["BAD_USER_INPUT"],
                "{q}"
            );
        }
    }
    let b = change(
        &c,
        &s,
        r#"mutation { updatePerson(id: "ex:p1", input: { name: "Zoe" }) { knows(filter: { id: { eq: "ex:p2" } }) { id } } }"#,
    );
    assert_eq!(
        data(&b)["updatePerson"]["knows"],
        json!([{ "id": "http://example.org/p2" }])
    );
}

#[test]
fn a_mutation_stops_when_it_is_cancelled() {
    use sparkles_core::Error;
    use sparkles_core::guard::{Precondition, WriteOptions};
    use std::sync::atomic::{AtomicBool, Ordering};
    let (c, s) = (writable(SDL), store());
    let (head, quads) = (s.snapshot().commit, s.snapshot().len());
    // while the values are prepared, before the one that is no id
    let mut ids: Vec<String> = (0..2000).map(|i| format!("ex:n{i}")).collect();
    ids.push("no id".into());
    let q = format!(
        r#"mutation {{ updatePerson(id: "ex:p1", input: {{ knows: {{ add: {ids:?} }} }}) {{ id }} }}"#
    );
    assert_eq!(refused(&c, &s, &q), ["BAD_USER_INPUT"]);
    let cancelled = WriteOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(matches!(
        change_as(&c, &s, &q, cancelled),
        Err(Error::Cancelled)
    ));
    // once the transaction is open
    let flag = Arc::new(AtomicBool::new(false));
    let seen = flag.clone();
    let w = WriteOptions {
        cancel: Some(flag.clone()),
        precondition: Some(Precondition::new(move |_| {
            seen.store(true, Ordering::SeqCst);
            Ok(())
        })),
        ..Default::default()
    };
    let q = r#"mutation { updatePerson(id: "ex:p1", input: { email: { set: ["z"] } }) { id }
                          deletePerson(id: "ex:p2") }"#;
    assert!(matches!(change_as(&c, &s, q, w), Err(Error::Cancelled)));
    assert!(flag.load(Ordering::SeqCst));
    assert_eq!((s.snapshot().commit, s.snapshot().len()), (head, quads));
}

#[test]
fn write_access_is_checked_before_the_writer_lock() {
    use sparkles_core::Error;
    use sparkles_core::access::{GraphAccess, Graphs};
    use sparkles_core::guard::{Precondition, WriteOptions};
    use std::sync::atomic::{AtomicBool, Ordering};
    let (c, s) = (writable(SDL), store());
    let admitted = Arc::new(AtomicBool::new(false));
    let seen = admitted.clone();
    let w = WriteOptions {
        graphs: Some(Arc::new(GraphAccess::graphs(Graphs::All, Graphs::none()))),
        precondition: Some(Precondition::new(move |_| {
            seen.store(true, Ordering::SeqCst);
            Ok(())
        })),
        ..Default::default()
    };
    // the node does not exist, which a caller who cannot write is not told
    let e = change_as(&c, &s, r#"mutation { deletePerson(id: "ex:none") }"#, w);
    match e {
        Err(Error::NotPermitted(m)) => assert!(m.contains("write access"), "{m}"),
        r => panic!("{:?}", r.map(|r| r.body)),
    }
    assert!(!admitted.load(Ordering::SeqCst));
}

#[test]
fn a_mutation_has_one_deadline_and_one_row_count() {
    let c = writable(SDL);
    let req = |q: &str| Request {
        query: q.into(),
        ..Default::default()
    };
    let rename =
        r#"mutation { updatePerson(id: "ex:p1", input: { name: "Zoe", email: { add: ["z"] } })"#;
    let nested = "{ id name email knows { name email knows { name email } } }";
    let q = format!("{rename} {nested} }}");
    // without a deadline of its own, the write has that of the request's reads
    let s = store();
    let head = s.snapshot().commit;
    let mut opts = Options::default();
    opts.query.timeout = Some(Duration::ZERO);
    assert!(matches!(
        mutate(&c, &s, &req(&q), &opts, Default::default()),
        Err(sparkles_core::Error::Timeout)
    ));
    assert_eq!(s.snapshot().commit, head);

    // an absolute deadline holds as well, also beside a later one of the write
    opts.query.timeout = None;
    opts.query.deadline = Some(Instant::now());
    for deadline in [None, Some(Instant::now() + Duration::from_secs(600))] {
        let w = sparkles_core::guard::WriteOptions {
            deadline,
            ..Default::default()
        };
        assert!(matches!(
            mutate(&c, &s, &req(&q), &opts, w),
            Err(sparkles_core::Error::Timeout)
        ));
    }
    assert_eq!(s.snapshot().commit, head);

    // the fewest rows with which a request succeeds
    let fewest = |run: &dyn Fn(&Options) -> bool| {
        (1..5000)
            .find(|n| {
                let mut opts = Options::default();
                opts.query.max_rows_produced = Some(*n);
                run(&opts)
            })
            .expect("a limit that is enough")
    };
    let clean = |r: sparkles_core::Result<Response>| r.is_ok_and(|r| r.body["errors"].is_null());
    let changed = store();
    change(&c, &changed, &format!("{rename} {{ id }} }}"));
    let selection = req(&format!(r#"{{ person(id: "ex:p1") {nested} }}"#));
    let read = fewest(&|o| clean(Ok(execute_on(&c, changed.snapshot(), &selection, o))));
    let short = req(&format!("{rename} {{ id }} }}"));
    let write = fewest(&|o| clean(mutate(&c, &store(), &short, o, Default::default())));
    let both = fewest(&|o| clean(mutate(&c, &store(), &req(&q), o, Default::default())));
    assert!(both > read.max(write), "{both} rows for {read} and {write}");
    // the rows run out in the selections, after the commit
    let s = store();
    let mut opts = Options::default();
    opts.query.max_rows_produced = Some(both - 1);
    let r = mutate(&c, &s, &req(&q), &opts, Default::default()).unwrap();
    assert_eq!(codes(&r.body), ["BUDGET_EXCEEDED"], "{:#}", r.body);
    assert!(r.receipt.is_some_and(|r| r.committed));
    assert!(ask(&s, r#"ex:p1 ex:name "Zoe""#));
}

#[test]
fn a_config_without_mutations_keeps_format_1() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graphql.json");
    let cat = Catalog::open(Some(dir.path())).unwrap();
    let format = || -> J {
        serde_json::from_slice::<J>(&std::fs::read(&path).unwrap()).unwrap()["format"].clone()
    };
    let cfg =
        Config::new("extend schema @rdf(vocab: \"http://example.org/\") type Org { name: String }");
    cat.put(cfg.clone(), Default::default(), &|_, _, _| true)
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(format(), 1);
    let cfg = Config {
        mutations: Some(Default::default()),
        ..cfg
    };
    cat.put(cfg, Default::default(), &|_, _, _| true)
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(format(), 2);
    let again = Catalog::open(Some(dir.path())).unwrap();
    assert!(again.get(None).unwrap().config.mutations.is_some());
}

/// The text of a storage failure stays out of the response, and an error that the caller
/// can act on keeps its message.
#[test]
fn engine_failures_are_redacted() {
    use sparkles_core::Error;
    let marker = "/srv/marker-secret/databases/org";
    for e in [
        Error::Io(std::io::Error::other(marker)),
        Error::Corrupt(marker.into()),
        Error::Locked {
            path: marker.into(),
            pid: Some(1),
        },
    ] {
        let e = GqlError::from_engine(e);
        assert_eq!(e.code, Code::Internal);
        assert_eq!(e.message, sparkles_core::error::INTERNAL_MESSAGE);
        assert!(!e.to_json().to_string().contains("marker-secret"));
    }
    let e = GqlError::from_engine(Error::invalid("the pattern is wrong"));
    assert_eq!(e.code, Code::BadUserInput);
    assert_eq!(e.message, "the pattern is wrong");
}

/// `parents` people who each know `known` others.
fn crowd(parents: usize, known: usize) -> Store {
    let mut ttl = String::from("@prefix ex: <http://example.org/> .\n");
    for i in 0..parents {
        ttl.push_str(&format!(
            "ex:c{i:04} a ex:Person ; ex:name \"C{i}\" ; ex:age {} .\n",
            i % 50
        ));
        for k in 1..=known {
            ttl.push_str(&format!(
                "ex:c{i:04} ex:knows ex:c{:04} .\n",
                (i + k) % parents
            ));
        }
    }
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        ttl.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

/// The rows each fetch group of kind `kind` returned.
fn rows_of(b: &J, kind: &str) -> Vec<u64> {
    b["extensions"]["sparkles"]["plan"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|g| g["kind"] == kind)
        .map(|g| g["rows"].as_u64().unwrap())
        .collect()
}

#[test]
fn a_child_group_reads_a_window_per_parent() {
    let c = compiled(SDL);
    let s = crowd(1000, 40);
    let b = run(
        &c,
        &s,
        "{ allPerson(first: 1000) { nodes { name knows(first: 10) { name } } } }",
    );
    let nodes = data(&b)["allPerson"]["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1000);
    assert!(
        nodes
            .iter()
            .all(|n| n["knows"].as_array().unwrap().len() == 10)
    );
    // the 40,000 edges are not rows of the group
    assert_eq!(rows_of(&b, "child"), [10_000]);
    // a connection reads one row more per parent for hasNextPage, and one count
    let b = run(
        &c,
        &s,
        "{ allPerson(first: 100) { nodes { knowsConnection(first: 2, orderBy: [AGE_DESC]) { totalCount nodes { age } pageInfo { hasNextPage } } } } }",
    );
    let one = &data(&b)["allPerson"]["nodes"][0]["knowsConnection"];
    assert_eq!(one["totalCount"], 40);
    assert_eq!(one["nodes"], json!([{"age": 40}, {"age": 39}]));
    assert_eq!(one["pageInfo"]["hasNextPage"], true);
    assert_eq!(rows_of(&b, "child"), [300]);
}

#[test]
fn nested_groups_stay_under_the_budgets() {
    let c = compiled(SDL);
    let s = crowd(300, 40);
    let q = "{ allPerson(first: 300) { nodes { knowsConnection(first: 5) { totalCount nodes { name } } } } }";
    let with = |query: sparkles_core::sparql::QueryOptions| {
        execute_on(
            &c,
            s.snapshot(),
            &Request {
                query: q.into(),
                ..Default::default()
            },
            &Options {
                query,
                ..Default::default()
            },
        )
        .body
    };
    data(&with(Default::default()));
    for (budget, query) in [
        (
            "rows-produced",
            sparkles_core::sparql::QueryOptions {
                max_rows_produced: Some(400),
                ..Default::default()
            },
        ),
        (
            "memory",
            sparkles_core::sparql::QueryOptions {
                max_memory_bytes: Some(4096),
                ..Default::default()
            },
        ),
    ] {
        let b = with(query);
        assert_eq!(codes(&b), ["BUDGET_EXCEEDED"], "{b:#}");
        assert_eq!(b["errors"][0]["extensions"]["budget"], budget, "{b:#}");
    }
}

#[test]
fn nested_cursors_belong_to_a_parent_and_a_field() {
    let c = compiled(SDL);
    let s = store();
    let b = run(
        &c,
        &s,
        r#"{ person(id: "ex:p1") { knowsConnection(first: 1) { edges { cursor node { name } } pageInfo { hasNextPage } } } }"#,
    );
    let conn = &data(&b)["person"]["knowsConnection"];
    assert_eq!(conn["edges"][0]["node"]["name"], "Bob");
    let at = conn["edges"][0]["cursor"].as_str().unwrap().to_string();
    let next = |id: &str, field: &str| {
        run(
            &c,
            &s,
            &format!(
                "{{ person(id: \"{id}\") {{ {field}(first: 1, after: \"{at}\") {{ nodes {{ name }} }} }} }}"
            ),
        )
    };
    assert_eq!(
        data(&next("ex:p1", "knowsConnection"))["person"]["knowsConnection"]["nodes"],
        json!([{ "name": "Cy" }])
    );
    assert_eq!(codes(&next("ex:p2", "knowsConnection")), ["CURSOR_INVALID"]);
    assert_eq!(
        codes(&next("ex:p1", "knownByConnection")),
        ["CURSOR_INVALID"]
    );
    // a parent without values has an empty connection
    let b = run(
        &c,
        &s,
        r#"{ org(id: "ex:o1") { name } person(id: "ex:p2") { knownByConnection(filter: {age: {gt: 90}}) { totalCount nodes { id } pageInfo { hasNextPage hasPreviousPage startCursor } } } }"#,
    );
    assert_eq!(
        data(&b)["person"]["knownByConnection"],
        json!({ "totalCount": 0, "nodes": [], "pageInfo": { "hasNextPage": false, "hasPreviousPage": false, "startCursor": null } })
    );
}

/// A nested cursor names its parent, and a root cursor names none.
#[test]
fn a_cursor_names_a_parent_exactly_when_it_is_nested() {
    let c = compiled(SDL);
    let s = store();
    let b = run(
        &c,
        &s,
        r#"{ allPerson(first: 1) { pageInfo { endCursor } }
             person(id: "ex:p1") { knowsConnection(first: 1) { pageInfo { endCursor } } } }"#,
    );
    let d = data(&b);
    let root = &d["allPerson"]["pageInfo"]["endCursor"];
    let nested = &d["person"]["knowsConnection"]["pageInfo"]["endCursor"];
    let with = |cursor: &J, parent: Option<&str>| {
        let mut x = cursor::decode(cursor.as_str().unwrap()).unwrap();
        assert_ne!(x.p.is_some(), parent.is_some());
        x.p = parent.map(str::to_string);
        cursor::encode(&x)
    };
    for k in ["after", "before"] {
        let root_page = |at: &str| {
            run(
                &c,
                &s,
                &format!(r#"{{ allPerson({k}: "{at}") {{ totalCount }} }}"#),
            )
        };
        let nested_page = |at: &str| {
            run(
                &c,
                &s,
                &format!(
                    r#"{{ person(id: "ex:p1") {{ knowsConnection({k}: "{at}") {{ totalCount }} }} }}"#
                ),
            )
        };
        data(&root_page(root.as_str().unwrap()));
        data(&nested_page(nested.as_str().unwrap()));
        let forged = with(root, Some("http://example.org/p1"));
        assert_eq!(codes(&root_page(&forged)), ["CURSOR_INVALID"]);
        assert_eq!(codes(&nested_page(&with(nested, None))), ["CURSOR_INVALID"]);
    }
}

/// Types that implement one interface may read a field from different predicates and in
/// different directions.
#[test]
fn an_interface_field_reads_the_mapping_of_each_type() {
    let c = compiled(
        r#"
extend schema @rdf(vocab: "http://example.org/") @prefix(name: "ex", iri: "http://example.org/")
interface Holder { name: String items: [Item!]! main: Item }
type Box implements Holder { name: String items: [Item!]! @rdf(iri: "ex:holds") main: Item @rdf(iri: "ex:first") }
type Shelf implements Holder { name: String items: [Item!]! @rdf(iri: "ex:on", inverse: true) main: Item @rdf(iri: "ex:best") }
type Item { name: String }
type Room { holders: [Holder!]! @rdf(iri: "ex:holder") }
"#,
    );
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        br#"@prefix ex: <http://example.org/> .
ex:room a ex:Room ; ex:holder ex:box , ex:shelf .
ex:box a ex:Box ; ex:name "box" ; ex:holds ex:a , ex:b ; ex:first ex:a ; ex:best ex:d .
ex:shelf a ex:Shelf ; ex:name "shelf" ; ex:holds ex:a ; ex:first ex:a ; ex:best ex:d .
ex:c ex:on ex:shelf . ex:d ex:on ex:shelf . ex:e ex:on ex:shelf .
ex:a a ex:Item ; ex:name "A" . ex:b a ex:Item ; ex:name "B" . ex:c a ex:Item ; ex:name "C" .
ex:d a ex:Item ; ex:name "D" . ex:e a ex:Item ; ex:name "E" ."#
            .to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let b = run(
        &c,
        &s,
        r#"{ room(id: "ex:room") { holders { name main { name } items { name }
             itemsConnection(first: 1) { totalCount nodes { name } pageInfo { endCursor } } } } }"#,
    );
    let holders = data(&b)["room"]["holders"].clone();
    let want = [
        ("box", "A", vec!["A", "B"], "ex:box"),
        ("shelf", "D", vec!["C", "D", "E"], "ex:shelf"),
    ];
    for (h, (name, main, items, id)) in holders.as_array().unwrap().iter().zip(&want) {
        let named = |names: &[&str]| -> J { names.iter().map(|n| json!({ "name": n })).collect() };
        assert_eq!(h["name"], *name, "{b:#}");
        assert_eq!(h["main"]["name"], *main, "{b:#}");
        assert_eq!(h["items"], named(items), "{b:#}");
        assert_eq!(h["itemsConnection"]["totalCount"], items.len(), "{b:#}");
        assert_eq!(h["itemsConnection"]["nodes"], named(&items[..1]), "{b:#}");
        // the cursor of each type pages its own list through the interface
        let at = h["itemsConnection"]["pageInfo"]["endCursor"]
            .as_str()
            .unwrap();
        let page = |id: &str| {
            run(
                &c,
                &s,
                &format!(
                    r#"{{ node(id: "{id}") {{ ... on Holder {{ itemsConnection(after: "{at}") {{ nodes {{ name }} }} }} }} }}"#
                ),
            )
        };
        let b = page(id);
        assert_eq!(
            data(&b)["node"]["itemsConnection"]["nodes"],
            named(&items[1..]),
            "{b:#}"
        );
        let other = if *id == "ex:box" {
            "ex:shelf"
        } else {
            "ex:box"
        };
        assert_eq!(codes(&page(other)), ["CURSOR_INVALID"]);
    }
}

/// Two types may read one predicate into different target types. The cursor of each pages
/// its own list where the parent is known by its id alone.
#[test]
fn a_cursor_tells_the_targets_of_one_predicate_apart() {
    let c = compiled(
        r#"
extend schema @rdf(vocab: "http://example.org/") @prefix(name: "ex", iri: "http://example.org/")
type Shop { items: [Product!]! @rdf(iri: "ex:item") }
type Library { items: [Book!]! @rdf(iri: "ex:item") }
type Product { name: String }
type Book { name: String }
"#,
    );
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        br#"@prefix ex: <http://example.org/> .
ex:shop a ex:Shop ; ex:item ex:a , ex:b .
ex:library a ex:Library ; ex:item ex:c , ex:d .
ex:a a ex:Product ; ex:name "A" . ex:b a ex:Product ; ex:name "B" .
ex:c a ex:Book ; ex:name "C" . ex:d a ex:Book ; ex:name "D" ."#
            .to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let page = |id: &str, args: &str| {
        let part =
            format!("itemsConnection({args}) {{ nodes {{ name }} pageInfo {{ endCursor }} }}");
        run(
            &c,
            &s,
            &format!(
                r#"{{ node(id: "{id}") {{ ... on Shop {{ {part} }} ... on Library {{ {part} }} }} }}"#
            ),
        )
    };
    for (id, other, first, second) in [
        ("ex:shop", "ex:library", "A", "B"),
        ("ex:library", "ex:shop", "C", "D"),
    ] {
        let b = page(id, "first: 1");
        let list = &data(&b)["node"]["itemsConnection"];
        assert_eq!(list["nodes"], json!([{ "name": first }]), "{b:#}");
        let at = list["pageInfo"]["endCursor"].as_str().unwrap();
        let args = format!(r#"first: 1, after: "{at}""#);
        let b = page(id, &args);
        let list = &data(&b)["node"]["itemsConnection"];
        assert_eq!(list["nodes"], json!([{ "name": second }]), "{b:#}");
        assert_eq!(codes(&page(other, &args)), ["CURSOR_INVALID"]);
    }
}

/// Blank nodes are parents and values like IRIs, which the seed carries as ids.
#[test]
fn blank_nodes_have_nested_connections() {
    let c = compiled(SDL);
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        br#"@prefix ex: <http://example.org/> .
_:a a ex:Person ; ex:name "A" ; ex:knows _:b , ex:c .
_:b a ex:Person ; ex:name "B" ; ex:knows _:a .
ex:c a ex:Person ; ex:name "C" ."#
            .to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let b = run(
        &c,
        &s,
        "{ allPerson(orderBy: [NAME_ASC]) { nodes { name knowsConnection(orderBy: [NAME_ASC], first: 1) { totalCount nodes { name knows { name } } } } } }",
    );
    assert_eq!(
        data(&b)["allPerson"]["nodes"],
        json!([
            { "name": "A", "knowsConnection": { "totalCount": 2, "nodes": [{ "name": "B", "knows": [{ "name": "A" }] }] } },
            { "name": "B", "knowsConnection": { "totalCount": 1, "nodes": [{ "name": "A", "knows": [{ "name": "B" }, { "name": "C" }] }] } },
            { "name": "C", "knowsConnection": { "totalCount": 0, "nodes": [] } },
        ]),
        "{b:#}"
    );
}

/// RDFS on read derives a statement once per rule, and a window counts it once.
#[test]
fn windows_count_a_derived_edge_once() {
    use sparkles_core::sparql::rdfs::RdfsOnRead;
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        br#"@prefix ex: <http://example.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:likes rdfs:subPropertyOf ex:knows .
ex:a a ex:Person ; ex:likes ex:b, ex:c ; ex:knows ex:b, ex:c, ex:d .
ex:b a ex:Person ; ex:name "B" . ex:c a ex:Person ; ex:name "C" . ex:d a ex:Person ; ex:name "D" ."#
            .to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let c = compiled(SDL);
    let r = execute_on(
        &c,
        s.snapshot(),
        &Request {
            query: r#"{ person(id: "ex:a") {
                 knows(first: 2) { name }
                 knowsConnection(first: 2, offset: 1) { totalCount nodes { name } pageInfo { hasNextPage } } } }"#
                .into(),
            ..Default::default()
        },
        &Options {
            query: sparkles_core::sparql::QueryOptions {
                rdfs: Some(Arc::new(RdfsOnRead::new(
                    sparkles_core::sparql::rdfs::SchemaSource::Graph(None),
                ))),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    assert_eq!(
        data(&r.body)["person"],
        json!({
            "knows": [{ "name": "B" }, { "name": "C" }],
            "knowsConnection": {
                "totalCount": 3,
                "nodes": [{ "name": "C" }, { "name": "D" }],
                "pageInfo": { "hasNextPage": false }
            }
        })
    );
}
