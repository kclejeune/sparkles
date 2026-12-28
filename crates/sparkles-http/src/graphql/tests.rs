//! The GraphQL endpoint over HTTP: the acceptance examples of C03 that need the server
//! (drafts, installs, pages across commits, status codes, budgets, explanation).

use crate::router;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value as J, json};
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use sparkles_runtime::state::{AppState, DbType};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

/// An internal error of a GraphQL response is redacted and names the request, and an
/// error that the caller can act on is left as it is.
#[test]
fn internal_errors_are_redacted_and_name_the_request() {
    use sparkles_graphql::GqlError;
    let marker = "/srv/marker-secret/databases/org";
    let mut body = json!({"errors": [
        GqlError::from_engine(sparkles::Error::Corrupt(marker.into())).to_json(),
        GqlError::from_engine(sparkles::Error::invalid("the pattern is wrong")).to_json(),
    ]});
    super::add_request_id(&mut body, Some("req-7"));
    assert!(!body.to_string().contains("marker-secret"), "{body}");
    let [internal, user] = body["errors"].as_array().unwrap().as_slice() else {
        panic!("{body}");
    };
    assert_eq!(internal["message"], sparkles::error::INTERNAL_MESSAGE);
    assert_eq!(internal["extensions"]["code"], "INTERNAL_SERVER_ERROR");
    assert_eq!(internal["extensions"]["requestId"], "req-7");
    assert_eq!(user["message"], "the pattern is wrong");
    assert!(user["extensions"].get("requestId").is_none(), "{body}");
}

/// A mutation that fails unexpectedly is redacted and names the request, and a refusal
/// that the caller can act on keeps its message.
#[tokio::test]
async fn a_failed_mutation_is_redacted_and_names_the_request() {
    let marker = "/srv/marker-secret/databases/org";
    let refused = async |e: sparkles::Error| {
        let r = super::refusal(e.into(), "application/json", Some("req-7"));
        let status = r.status();
        let bytes = axum::body::to_bytes(r.into_body(), 64 << 10).await.unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    };
    let (status, text) = refused(sparkles::Error::Corrupt(marker.into())).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
    assert!(!text.contains("marker-secret"), "{text}");
    let body: J = serde_json::from_str(&text).unwrap();
    let e = &body["errors"][0];
    assert_eq!(e["message"], sparkles::error::INTERNAL_MESSAGE);
    assert_eq!(e["extensions"]["code"], "INTERNAL_SERVER_ERROR");
    assert_eq!(e["extensions"]["requestId"], "req-7");

    let (status, text) = refused(sparkles::Error::invalid("the pattern is wrong")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    let body: J = serde_json::from_str(&text).unwrap();
    let e = &body["errors"][0];
    assert_eq!(e["message"], "the pattern is wrong");
    assert!(e["extensions"].get("requestId").is_none(), "{text}");
}

/// The `org` fixture: 40 people with one name each, an age, zero to three emails, people
/// they know, an employer and English and French labels; employees are people; one org
/// has a population over 32 bits.
fn data() -> String {
    let mut s = String::from(
        "@prefix ex: <http://example.org/> .\n@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         ex:Employee rdfs:subClassOf ex:Person .\n\
         ex:o1 a ex:Org ; ex:name \"Acme\" ; ex:population 3000000000 .\n\
         ex:o2 a ex:Org ; ex:name \"Beta\" ; ex:population 12 .\n",
    );
    for i in 1..=40 {
        let class = if i % 5 == 0 {
            "ex:Employee"
        } else {
            "ex:Person"
        };
        let name = if i == 3 {
            "Ann".to_string()
        } else {
            format!("P{i:02}")
        };
        s.push_str(&format!(
            "ex:p{i:02} a {class} ; ex:name \"{name}\" ; ex:age {} ; ex:worksFor ex:o{} ; ex:knows ex:p{:02}",
            20 + i,
            1 + i % 2,
            1 + i % 40
        ));
        if i % 7 == 0 {
            s.push_str(", ex:p03");
        }
        for e in 0..(i % 4) {
            s.push_str(&format!(" ; ex:email \"p{i}.{e}@x.org\""));
        }
        s.push_str(&format!(" ; rdfs:label \"p{i}\"@en"));
        if i % 2 == 0 {
            s.push_str(&format!(", \"p{i} fr\"@fr"));
        }
        s.push_str(" .\n");
    }
    s
}

#[cfg(feature = "shacl")]
const SHAPES: &str = r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
  sh:property [ sh:path ex:age ; sh:datatype xsd:integer ; sh:maxCount 1 ] ;
  sh:property [ sh:path ex:knows ; sh:class ex:Person ] .
ex:EmployeeShape a sh:NodeShape ; sh:targetClass ex:Employee ;
  sh:property [ sh:path ex:worksFor ; sh:class ex:Org ; sh:maxCount 1 ] .
"#;

struct Server {
    _dir: tempfile::TempDir,
    state: Arc<AppState>,
    app: Router,
}

fn server() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
    );
    let ds = state.create("org", DbType::Persistent).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            data().into_bytes(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let app = router(state.clone());
    Server {
        _dir: dir,
        state,
        app,
    }
}

struct Resp {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: String,
}

impl Resp {
    fn json(&self) -> J {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }
    fn header(&self, h: &str) -> String {
        self.headers
            .get(h)
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default()
    }
    fn codes(&self) -> Vec<String> {
        self.json()["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| e["extensions"]["code"].as_str().unwrap_or("").to_string())
            .collect()
    }
}

async fn send(app: &Router, req: Request<Body>) -> Resp {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    Resp {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

async fn get(app: &Router, uri: &str) -> Resp {
    send(app, Request::get(uri).body(Body::empty()).unwrap()).await
}

async fn put(app: &Router, uri: &str, ct: &str, body: &str) -> Resp {
    send(
        app,
        Request::put(uri)
            .header(header::CONTENT_TYPE, ct)
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

async fn gql_with(app: &Router, query: &str, params: &str, accept: &str) -> Resp {
    send(
        app,
        Request::post(format!("/api/v1/datasets/org/graphql{params}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, accept)
            .body(Body::from(json!({ "query": query }).to_string()))
            .unwrap(),
    )
    .await
}

async fn gql(app: &Router, query: &str) -> Resp {
    gql_with(app, query, "", "application/json").await
}

const SDL: &str = r#"extend schema
  @rdf(vocab: "http://example.org/")
  @prefix(name: "ex", iri: "http://example.org/")
  @prefix(name: "rdfs", iri: "http://www.w3.org/2000/01/rdf-schema#")
type Person {
  name: String
  age: Int
  email: [String!]!
  knows: [Person!]!
  worksFor: Org
  label: String @rdf(iri: "rdfs:label")
}
type Employee { name: String }
type Org { name: String population: Integer }
"#;

async fn install(app: &Router, sdl: &str) -> Resp {
    put(
        app,
        "/api/v1/datasets/org/graphql/config",
        "application/graphql",
        sdl,
    )
    .await
}

#[tokio::test]
async fn drafts_installs_and_versions() {
    let s = server();
    // no schema yet
    let r = gql(&s.app, "{ __typename }").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert!(
        r.json()["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("/api/v1/datasets/org/graphql/config/draft")
    );
    // A1: from the guard's shapes, only the enforced name is non-null. A build without
    // SHACL has no guard, so the installs below use the draft of the data.
    #[cfg(feature = "shacl")]
    let shapes_draft = {
        let r = put(
            &s.app,
            "/api/v1/datasets/org/settings/validation",
            "application/json",
            &json!({ "mode": "reject", "shapes": { "inline": SHAPES } }).to_string(),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let r = get(
            &s.app,
            "/api/v1/datasets/org/graphql/config/draft?source=shapes",
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let sdl = &r.body;
        assert!(
            sdl.contains("type Person @rdf(iri: \"ex:Person\")"),
            "{sdl}"
        );
        assert!(sdl.contains("name: String! @rdf"), "{sdl}");
        assert!(sdl.contains("age: Int @rdf"), "{sdl}");
        assert_eq!(
            sdl.lines()
                .filter(|l| l.contains("! @") && !l.contains("]! @"))
                .count(),
            1,
            "{sdl}"
        );
        assert!(sdl.contains("type Employee"), "{sdl}");
        r.body.clone()
    };
    // A2: from the data
    let r = get(
        &s.app,
        "/api/v1/datasets/org/graphql/config/draft?source=observed",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let sdl = &r.body;
    assert!(sdl.contains("name: String @rdf(iri: \"ex:name\")"), "{sdl}");
    assert!(
        sdl.contains("observed at most one value per instance"),
        "{sdl}"
    );
    assert!(sdl.contains("email: [String!]!"), "{sdl}");
    assert!(sdl.contains("knows: [Person!]!"), "{sdl}");
    assert!(sdl.contains("population: Integer"), "{sdl}");
    let j = get(
        &s.app,
        "/api/v1/datasets/org/graphql/config/draft?source=observed&format=json",
    )
    .await
    .json();
    assert_eq!(j["source"], "observed");
    assert!(j["types"].as_array().unwrap().len() >= 3);
    #[cfg(not(feature = "shacl"))]
    let shapes_draft = get(
        &s.app,
        "/api/v1/datasets/org/graphql/config/draft?source=observed",
    )
    .await
    .body;
    // A3: the shapes draft installs as version 1
    let r = install(&s.app, &shapes_draft).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(r.json()["version"], 1);
    assert_eq!(r.json()["warnings"], json!([]), "{}", r.body);
    // a non-null field no guard backs is a warning
    let r = install(
        &s.app,
        &shapes_draft.replace("age: Int @rdf", "age: Int! @rdf"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["version"], 2);
    let w = r.json()["warnings"].to_string();
    assert!(w.contains("Person.age"), "{w}");
    // the same configuration again adds no version
    let again = get(&s.app, "/api/v1/datasets/org/graphql/config").await;
    let r = put(
        &s.app,
        "/api/v1/datasets/org/graphql/config",
        "application/json",
        &again.body,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["changed"], false);
    assert_eq!(again.header("etag"), "\"v2\"");
    let v = get(&s.app, "/api/v1/datasets/org/graphql/config/versions")
        .await
        .json();
    assert_eq!(v["versions"].as_array().unwrap().len(), 2);
    // an invalid schema names its line
    let r = install(&s.app, "type Person { name: String }\n type X { y: Nope }").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["errors"][0]["line"].is_number(), "{}", r.body);
    // the file is kept in the database directory
    let root = s
        .state
        .get("org")
        .unwrap()
        .store
        .root()
        .unwrap()
        .to_path_buf();
    assert!(root.join("graphql.json").exists());
    let r = send(
        &s.app,
        Request::delete("/api/v1/datasets/org/graphql/config")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(!root.join("graphql.json").exists());
}

#[tokio::test]
async fn queries_pages_and_status_codes() {
    let s = server();
    assert_eq!(install(&s.app, SDL).await.status, StatusCode::CREATED);
    // A4
    let r = gql(
        &s.app,
        r#"{ person(id: "http://example.org/p03") { id name age } }"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.json()["data"],
        json!({ "person": { "id": "http://example.org/p03", "name": "Ann", "age": 23 } })
    );
    let commit = r.header("sparkles-commit");
    assert!(!commit.is_empty());
    assert_eq!(
        r.json()["extensions"]["sparkles"]["commit"].to_string(),
        commit
    );
    // A9
    let r = gql(
        &s.app,
        r#"{ allPerson(first: 2, orderBy: [AGE_ASC]) { nodes { fr: label(lang: ["fr", "en"]) de: label(lang: ["de"]) } } }"#,
    )
    .await;
    assert_eq!(
        r.json()["data"]["allPerson"]["nodes"],
        json!([{ "fr": "p1", "de": null }, { "fr": "p2 fr", "de": null }]),
        "{}",
        r.body
    );
    // A6: pages read the commit of their cursor
    let r = gql(
        &s.app,
        "{ allPerson(first: 2) { nodes { id } pageInfo { endCursor } } }",
    )
    .await;
    let page1 = r.json();
    let end = page1["data"]["allPerson"]["pageInfo"]["endCursor"]
        .as_str()
        .unwrap()
        .to_string();
    let ds = s.state.get("org").unwrap();
    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA { <http://example.org/a00> a <http://example.org/Person> }",
        &Default::default(),
    )
    .unwrap();
    let next = format!("{{ allPerson(first: 2, after: \"{end}\") {{ nodes {{ id }} }} }}");
    let r = gql(&s.app, &next).await;
    assert_eq!(
        r.json()["data"]["allPerson"]["nodes"],
        json!([{ "id": "http://example.org/p03" }, { "id": "http://example.org/p04" }]),
        "{}",
        r.body
    );
    assert_eq!(r.header("sparkles-commit"), commit);
    // the head has the new person first
    let r = gql(&s.app, "{ allPerson(first: 1) { nodes { id } } }").await;
    assert_eq!(
        r.json()["data"]["allPerson"]["nodes"][0]["id"],
        "http://example.org/a00"
    );
    // after a compaction drops the commit, the change log still rebuilds it
    ds.store.compact().unwrap();
    let r = gql(&s.app, &next).await;
    assert_eq!(r.header("sparkles-commit"), commit, "{}", r.body);
    // without the log, the cursor has expired
    ds.store
        .set_change_log_settings(sparkles::store::ChangeLogSettings {
            enabled: Some(false),
            ..Default::default()
        })
        .unwrap();
    let r = gql(&s.app, &next).await;
    assert_eq!(r.codes(), ["CURSOR_EXPIRED"], "{}", r.body);
    // A11: limits are 422 under graphql-response+json and 200 under json
    let big = "{ allPerson(first: 1000) { nodes { knows(first: 1000) { name } } } }";
    let r = gql_with(&s.app, big, "", "application/graphql-response+json").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        r.header("content-type"),
        "application/graphql-response+json"
    );
    assert_eq!(r.json()["errors"][0]["extensions"]["estimate"], 1001000);
    assert!(r.json().get("data").is_none());
    let r = gql(&s.app, big).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.codes(), ["QUERY_TOO_COMPLEX"]);
    let r = gql_with(
        &s.app,
        "{ allPerson {",
        "",
        "application/graphql-response+json",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.codes(), ["GRAPHQL_PARSE_FAILED"]);
    // A15: mutations
    let r = gql_with(
        &s.app,
        "mutation { x }",
        "",
        "application/graphql-response+json",
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.codes(), ["GRAPHQL_VALIDATION_FAILED"]);
    let r = get(
        &s.app,
        "/api/v1/datasets/org/graphql?query=mutation%20%7B%20x%20%7D",
    )
    .await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
    // GET with variables
    let r = get(
        &s.app,
        "/api/v1/datasets/org/graphql?query=query%20Q(%24id%3A%20ID!)%20%7B%20person(id%3A%20%24id)%20%7B%20name%20%7D%20%7D&variables=%7B%22id%22%3A%22http%3A%2F%2Fexample.org%2Fp03%22%7D",
    )
    .await;
    assert_eq!(r.json()["data"]["person"]["name"], "Ann", "{}", r.body);
    // a body that is not JSON
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/org/graphql")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{"))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.codes(), ["BAD_REQUEST"]);
    // A14: the standard introspection query is deeper than maxDepth
    let r = gql(&s.app, INTROSPECTION).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.json().get("errors").is_none(), "{}", r.body);
    assert!(
        r.json()["data"]["__schema"]["types"]
            .as_array()
            .unwrap()
            .len()
            > 20
    );
    // the API schema
    let r = get(&s.app, "/api/v1/datasets/org/graphql/schema").await;
    assert!(r.body.contains("allPerson("), "{}", r.body);
    assert!(!r.body.contains("@rdf"), "{}", r.body);
}

#[tokio::test]
async fn budgets_explanation_and_metrics() {
    let s = server();
    assert_eq!(install(&s.app, SDL).await.status, StatusCode::CREATED);
    // A12
    let r = gql_with(
        &s.app,
        "{ allPerson(first: 1000) { nodes { name email knows(first: 10) { name } } } }",
        "?max-rows-produced=10",
        "application/json",
    )
    .await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.body);
    assert_eq!(r.codes(), ["BUDGET_EXCEEDED"]);
    let e = &r.json()["errors"][0]["extensions"];
    assert_eq!(e["budget"], "rows-produced");
    assert!(e["limit"].is_number() && e["requested"].is_number(), "{e}");
    assert!(r.json().get("data").is_none());
    // A5 and A17: two groups, and each group's SPARQL returns its rows on /org/sparql
    let r = gql_with(
        &s.app,
        "{ allPerson(first: 1000) { nodes { name knows(first: 10) { name } } } }",
        "?explain=true",
        "application/json",
    )
    .await;
    let j = r.json();
    assert!(j.get("errors").is_none(), "{j:#}");
    let plan = j["extensions"]["sparkles"]["plan"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(plan.len(), 2);
    assert_eq!(j["extensions"]["sparkles"]["groups"], 2);
    for g in plan {
        let q: String =
            form_urlencoded::byte_serialize(g["sparql"].as_str().unwrap().as_bytes()).collect();
        let r = send(
            &s.app,
            Request::get(format!("/org/sparql?query={q}"))
                .header(header::ACCEPT, "application/sparql-results+json")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let n = r.json()["results"]["bindings"].as_array().unwrap().len();
        assert_eq!(n as u64, g["rows"].as_u64().unwrap(), "{g}");
    }
    let m = get(&s.app, "/$/metrics").await.body;
    assert!(
        m.contains("sparkles_graphql_groups_bucket{dataset=\"org\",le=\"2\"}"),
        "{m}"
    );
    assert!(m.contains("operation=\"graphql\""));
}

const INTROSPECTION: &str = r#"
query IntrospectionQuery {
  __schema {
    queryType { name } mutationType { name } subscriptionType { name }
    types { ...FullType }
    directives { name description locations args { ...InputValue } }
  }
}
fragment FullType on __Type {
  kind name description
  fields(includeDeprecated: true) { name description args { ...InputValue } type { ...TypeRef } isDeprecated deprecationReason }
  inputFields { ...InputValue }
  interfaces { ...TypeRef }
  enumValues(includeDeprecated: true) { name description isDeprecated deprecationReason }
  possibleTypes { ...TypeRef }
}
fragment InputValue on __InputValue { name description type { ...TypeRef } defaultValue }
fragment TypeRef on __Type {
  kind name
  ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name } } } } } } }
}
"#;

/// An installed schema that no longer compiles is the server's failure, and a schema that
/// a caller sends is the caller's.
#[tokio::test]
async fn a_broken_installed_schema_is_an_internal_error() {
    let Server {
        _dir: dir,
        state,
        app,
    } = server();
    assert_eq!(install(&app, SDL).await.status, StatusCode::CREATED);
    let broken = &SDL.replace("population: Integer", "population: MarkerSecret");
    let r = install(&app, broken).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert!(r.body.contains("MarkerSecret"), "{}", r.body);
    drop((app, state));

    let file = dir.path().join("databases/org/graphql.json");
    let mut doc: J = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    doc["versions"][0]["config"]["sdl"] = json!(broken);
    std::fs::write(&file, doc.to_string()).unwrap();
    let state = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30));
    let app = router(Arc::new(state.unwrap()));
    for r in [
        gql(&app, "{ __typename }").await,
        get(&app, "/api/v1/datasets/org/graphql/schema").await,
    ] {
        assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
        assert_eq!(r.json()["code"], "internal");
        assert!(r.json()["requestId"].is_string(), "{}", r.body);
        assert!(!r.body.contains("MarkerSecret"), "{}", r.body);
    }
}

#[tokio::test]
async fn wire_limit_keeps_nested_pages_and_partial_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mut state =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    let ds = state.create("org", DbType::Persistent).unwrap();
    let fixture = format!(
        "{}\nex:p01 ex:name \"other\" . ex:p02 ex:email \"{}\" .",
        data(),
        "Ω".repeat(70_000)
    );
    ds.store
        .load(&[Source::from_bytes(
            fixture.into_bytes(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let query =
        "{ allPerson(first: 8) { nodes { name email knows(first: 1) { email(first: 1) } } } }";
    let app = router(Arc::new(state));
    assert_eq!(install(&app, SDL).await.status, StatusCode::CREATED);
    let original = gql(&app, query).await;
    assert_eq!(original.codes(), ["MULTIPLE_VALUES"]);
    let j = original.json();
    let nodes = j["data"]["allPerson"]["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 8);
    assert!(
        nodes
            .iter()
            .all(|n| n["knows"].as_array().unwrap().len() == 1)
    );
    assert!(original.body.len() > 140_000);
    drop(app);
    drop(ds);
    for delta in [0, 1] {
        state =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        state.limits.max_result_bytes = Some(original.body.len() as u64 - delta);
        let r = gql(&router(Arc::new(state)), query).await;
        if delta == 0 {
            assert_eq!(r.json(), j);
        } else {
            assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE);
            assert_eq!(
                r.json()["errors"][0]["extensions"]["budget"],
                "result-bytes"
            );
            assert!(r.json().get("data").is_none());
        }
    }
}

// ------------------------------------------------------------------- mutations ------

const GRAPHQL_JSON: &str = super::GRAPHQL_RESPONSE;

/// [`SDL`] with mutations on the default graph.
async fn install_writable(app: &Router) {
    let r = put(
        app,
        "/api/v1/datasets/org/graphql/config",
        "application/json",
        &json!({ "sdl": SDL, "mutations": {} }).to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
}

async fn mutate(app: &Router, uri: &str, query: &str, headers: &[(&str, &str)]) -> Resp {
    let mut req = Request::post(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, GRAPHQL_JSON);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let body = json!({ "query": query }).to_string();
    send(app, req.body(Body::from(body)).unwrap()).await
}

fn head(s: &Server) -> u64 {
    s.state.get("org").unwrap().store.head_commit().seq
}

const RENAME: &str = r#"mutation { updatePerson(id: "ex:p01", input: { name: "Zed" }) { name } }"#;

#[tokio::test]
async fn mutations_over_http() {
    let s = server();
    // off until the configuration has them
    install(&s.app, SDL).await;
    let r = mutate(&s.app, "/api/v1/datasets/org/graphql", RENAME, &[]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(r.codes(), ["GRAPHQL_VALIDATION_FAILED"]);
    let r = put(
        &s.app,
        "/api/v1/datasets/org/graphql/config",
        "application/json",
        &json!({ "sdl": SDL, "mutations": {} }).to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let before = head(&s);
    let r = mutate(
        &s.app,
        "/api/v1/datasets/org/graphql",
        r#"mutation {
          createPerson(input: { id: "ex:new", name: "New", worksFor: "ex:o1" }) { id worksFor { name } }
          updatePerson(id: "ex:p01", input: { knows: { add: ["ex:new"] } }) { knows { id } }
          deletePerson(id: "ex:p02")
        }"#,
        &[("sparkles-commit-message", "three changes")],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let j = r.json();
    assert!(j.get("errors").is_none(), "{j:#}");
    assert_eq!(j["data"]["createPerson"]["worksFor"]["name"], "Acme");
    // p01 knew p02, which is gone
    assert_eq!(
        j["data"]["updatePerson"]["knows"],
        json!([{ "id": "http://example.org/new" }])
    );
    assert_eq!(j["data"]["deletePerson"], "http://example.org/p02");
    assert_eq!(head(&s), before + 1);
    assert_eq!(r.header("sparkles-commit"), (before + 1).to_string());
    let receipt = &j["extensions"]["sparkles"]["receipt"];
    assert_eq!(receipt["dataset"], "org");
    assert_eq!(receipt["branch"], "main");
    assert_eq!(receipt["commit"]["message"], "three changes");
    // GET never writes
    let r = get(
        &s.app,
        "/api/v1/datasets/org/graphql?query=mutation%7BdeletePerson(id:%22ex:p03%22)%7D",
    )
    .await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED, "{}", r.body);
    // a missing node follows the rules of the media type
    let q = r#"mutation { deletePerson(id: "ex:none") }"#;
    let r = mutate(&s.app, "/api/v1/datasets/org/graphql", q, &[]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(r.codes(), ["NOT_FOUND"]);
    let r = gql(&s.app, q).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.codes(), ["NOT_FOUND"]);
    assert_eq!(head(&s), before + 1);
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn a_rejected_mutation_rolls_back() {
    let s = server();
    install_writable(&s.app).await;
    let r = put(
        &s.app,
        "/api/v1/datasets/org/settings/validation",
        "application/json",
        &json!({ "mode": "reject", "shapes": { "inline": SHAPES } }).to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let before = head(&s);
    // the first field conforms, the second leaves a person without a name
    let q = r#"mutation {
      a: createPerson(input: { id: "ex:ok", name: "Ok" }) { id }
      b: createPerson(input: { id: "ex:bad" }) { id }
    }"#;
    for accept in ["application/json", GRAPHQL_JSON] {
        let r = gql_with(&s.app, q, "", accept).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
        assert!(r.header("content-type").starts_with(accept));
        assert!(!r.header("sparkles-validation").is_empty());
        assert_eq!(r.codes(), ["VALIDATION_REJECTED"]);
        let j = r.json();
        assert!(j.get("data").is_none(), "{j:#}");
        assert!(
            j["errors"][0]["extensions"]["validation"]["results"].is_array(),
            "{j:#}"
        );
        assert!(!r.body.contains("_turtle"));
    }
    assert_eq!(head(&s), before);
    let r = gql(&s.app, r#"{ person(id: "ex:ok") { id } }"#).await;
    assert_eq!(r.json()["data"]["person"], J::Null);
    // the shapes hold for the whole request: a later field can repair an earlier one
    let r = mutate(
        &s.app,
        "/api/v1/datasets/org/graphql",
        r#"mutation {
          a: createPerson(input: { id: "ex:late" }) { name }
          b: updatePerson(id: "ex:late", input: { name: "Late" }) { name }
        }"#,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["data"]["a"]["name"], "Late");
    assert!(!r.header("sparkles-validation").is_empty());
}

#[tokio::test]
async fn mutation_preconditions_and_dry_runs() {
    let s = server();
    install_writable(&s.app).await;
    let tag = |s: &Server| {
        let ds = s.state.get("org").unwrap();
        format!(
            "\"{}.{}\"",
            ds.store.dataset_id(),
            ds.store.head_commit().seq
        )
    };
    let old = get(&s.app, "/org/data?default").await.header("etag");
    assert!(!old.is_empty(), "no ETag; the head is {}", tag(&s));
    // a dry run reports and commits nothing
    let before = head(&s);
    let r = mutate(
        &s.app,
        "/api/v1/datasets/org/graphql?dryRun=true",
        RENAME,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.header("sparkles-dry-run"), "true");
    assert_eq!(head(&s), before);
    let r = mutate(
        &s.app,
        "/api/v1/datasets/org/graphql",
        RENAME,
        &[("if-match", &old)],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["data"]["updatePerson"]["name"], "Zed");
    // the head has moved, so the same tag is refused
    let q = r#"mutation { deletePerson(id: "ex:p01") }"#;
    let r = mutate(
        &s.app,
        "/api/v1/datasets/org/graphql",
        q,
        &[("if-match", &old)],
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.body);
    assert_eq!(r.codes(), ["PRECONDITION_FAILED"]);
    assert_eq!(head(&s), before + 1);
    // `If-None-Match` is no precondition of its own, as for an update
    let r = mutate(
        &s.app,
        "/api/v1/datasets/org/graphql?dryRun=true",
        RENAME,
        &[("if-none-match", "*")],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let now = get(&s.app, "/org/data?default").await.header("etag");
    let r = mutate(
        &s.app,
        "/api/v1/datasets/org/graphql",
        q,
        &[("if-match", "*"), ("if-none-match", &now)],
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.body);
    assert_eq!(head(&s), before + 1);
    // a mutation has no past to change
    let r = mutate(&s.app, "/api/v1/datasets/org/graphql?at=1", q, &[]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    // a result over the limit comes after the commit, so the receipt is kept
    let long = "x".repeat(1_200_000);
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/org/graphql?max-result-mb=1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "query": "mutation($n: String!) { updatePerson(id: \"ex:p01\", input: { name: $n }) { name } }",
                    "variables": { "n": long },
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.codes(), ["BUDGET_EXCEEDED"]);
    let j = r.json();
    assert_eq!(
        j["extensions"]["sparkles"]["receipt"]["commit"]["seq"],
        before + 2
    );
    assert_eq!(head(&s), before + 2);
}

#[tokio::test]
async fn mutations_stay_on_their_branch() {
    let s = server();
    install_writable(&s.app).await;
    let ds = s.state.get("org").unwrap();
    ds.store.create_branch("dev", &Default::default()).unwrap();
    // each branch has a configuration of its own
    let r = put(
        &s.app,
        "/api/v1/datasets/org/graphql/config?branch=dev",
        "application/json",
        &json!({ "sdl": SDL, "mutations": {} }).to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let main = head(&s);
    let r = mutate(
        &s.app,
        "/api/v1/datasets/org/graphql?branch=dev",
        RENAME,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let j = r.json();
    assert_eq!(j["data"]["updatePerson"]["name"], "Zed", "{j:#}");
    assert_eq!(j["extensions"]["sparkles"]["receipt"]["branch"], "dev");
    assert_eq!(head(&s), main);
    let name = r#"{ person(id: "ex:p01") { name } }"#;
    let r = gql(&s.app, name).await;
    assert_eq!(r.json()["data"]["person"]["name"], "P01");
    let r = gql_with(&s.app, name, "?branch=dev", GRAPHQL_JSON).await;
    assert_eq!(r.json()["data"]["person"]["name"], "Zed");
}

/// A mutation waits for the writer of a branch while the branch gets another name, for
/// which the caller was never authorized.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_renamed_before_publication_refuses_the_mutation() {
    async fn until(ready: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while !ready() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the request did not reach the writer");
    }
    let s = server();
    let main = s.state.get("org").unwrap();
    main.store
        .create_branch("dev", &Default::default())
        .unwrap();
    let r = put(
        &s.app,
        "/api/v1/datasets/org/graphql/config?branch=dev",
        "application/json",
        &json!({ "sdl": SDL, "mutations": {} }).to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let dev = s.state.branch_dataset(&main, "dev").unwrap();
    let before = dev.store.head_commit().seq;

    let holder = dev.clone();
    let (locked, acquired) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let writer = tokio::task::spawn_blocking(move || {
        let _txn = holder.store.write();
        locked.send(()).unwrap();
        released.recv_timeout(Duration::from_secs(60)).unwrap();
    });
    acquired.await.unwrap();
    let app = s.app.clone();
    let request = tokio::spawn(async move {
        mutate(&app, "/api/v1/datasets/org/graphql?branch=dev", RENAME, &[]).await
    });
    until(|| dev.store.writers_waiting() > 0).await;
    let owner = main.clone();
    let renamed =
        tokio::task::spawn_blocking(move || owner.store.rename_branch("dev", "moved").unwrap());
    until(|| {
        dev.store
            .branch_identity()
            .is_some_and(|(name, _)| name == "moved")
    })
    .await;
    release.send(()).unwrap();
    writer.await.unwrap();
    renamed.await.unwrap();

    let r = request.await.unwrap();
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.body);
    assert_eq!(r.codes(), ["PRECONDITION_FAILED"]);
    assert!(!r.body.contains("receipt"), "{}", r.body);
    assert_eq!(dev.store.head_commit().seq, before);

    // under its new name, the branch takes the write, and the receipt and the headers agree
    let r = mutate(
        &s.app,
        "/api/v1/datasets/org/graphql?branch=moved",
        RENAME,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.json()["extensions"]["sparkles"]["receipt"]["branch"],
        "moved"
    );
    assert_eq!(r.header("sparkles-branch"), "moved");
    assert_eq!(
        r.header("sparkles-branch-id"),
        dev.store.branch_id().to_string()
    );
    assert_eq!(dev.store.head_commit().seq, before + 1);
}

#[tokio::test]
async fn a_read_only_server_refuses_mutations() {
    let mut s = server();
    install_writable(&s.app).await;
    // a second server over the same installed schema
    let Server { _dir, state, app } = s;
    drop(app);
    let mut state = Arc::try_unwrap(state).unwrap_or_else(|_| panic!("the state is shared"));
    state.read_only = true;
    let state = Arc::new(state);
    s = Server {
        _dir,
        app: router(state.clone()),
        state,
    };
    let before = head(&s);
    let r = mutate(&s.app, "/api/v1/datasets/org/graphql", RENAME, &[]).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(
        r.json()["errors"][0]["message"],
        "server is read-only",
        "{}",
        r.body
    );
    assert_eq!(head(&s), before);
    let r = gql(&s.app, "{ allPerson { totalCount } }").await;
    assert_eq!(r.json()["data"]["allPerson"]["totalCount"], 40);
}

async fn delete(app: &Router, uri: &str) -> Resp {
    send(app, Request::delete(uri).body(Body::empty()).unwrap()).await
}

async fn post(app: &Router, uri: &str, body: J) -> Resp {
    send(
        app,
        Request::post(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

/// A16: a stored GraphQL query runs by name on both routes, and a schema that would break
/// it is refused unless forced.
#[tokio::test]
async fn stored_graphql_queries() {
    let s = server();
    let doc = "query People($name: String!, $n: Int = 5) { allPerson(first: $n, filter: { name: { eq: $name } }) { totalCount nodes { name knowsConnection(first: 1) { totalCount } } } }";
    let def = json!({ "language": "graphql", "document": doc, "description": "People by name" })
        .to_string();
    let uri = "/api/v1/datasets/org/stored-queries/PeopleNamed";
    // a definition is checked against the installed schema
    let r = put(&s.app, uri, "application/json", &def).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(install(&s.app, SDL).await.status, StatusCode::CREATED);
    let r = put(
        &s.app,
        uri,
        "application/json",
        &json!({ "language": "graphql", "query": "{ nope }" }).to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let r = put(&s.app, uri, "application/json", &def).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    // its answer can be sent back
    let got = get(&s.app, uri).await;
    // it has no SPARQL form, and the listing keeps it apart from the SPARQL definitions
    assert!(got.json().get("kind").is_none(), "{}", got.body);
    let listed = get(&s.app, "/api/v1/datasets/org/stored-queries")
        .await
        .json();
    assert_eq!(listed["queries"], json!([]), "{listed:#}");
    assert_eq!(listed["graphql"][0]["name"], "PeopleNamed", "{listed:#}");
    assert!(listed["graphql"][0].get("query").is_none());
    assert_eq!(got.json()["language"], "graphql");
    let r = put(&s.app, uri, "application/json", &got.body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    let want = json!({ "allPerson": { "totalCount": 1, "nodes": [{ "name": "Ann", "knowsConnection": { "totalCount": 1 } }] } });
    let r = get(
        &s.app,
        "/api/v1/datasets/org/stored-queries/PeopleNamed/run?name=Ann&n=2",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["data"], want, "{}", r.body);
    assert_eq!(r.header("sparkles-query-version"), "1");
    assert!(!r.header("sparkles-query-digest").is_empty());
    let r = post(
        &s.app,
        "/api/v1/datasets/org/stored-queries/PeopleNamed/run",
        json!({ "name": "Ann", "n": 2 }),
    )
    .await;
    assert_eq!(r.json()["data"], want, "{}", r.body);
    let named = |name: &str| json!({ "sparkles": { "storedQuery": name } });
    let r = post(
        &s.app,
        "/api/v1/datasets/org/graphql",
        json!({ "extensions": named("PeopleNamed"), "variables": { "name": "Ann" } }),
    )
    .await;
    assert_eq!(r.json()["data"], want, "{}", r.body);
    assert_eq!(r.header("sparkles-query-version"), "1");
    let enc =
        |v: J| -> String { form_urlencoded::byte_serialize(v.to_string().as_bytes()).collect() };
    let r = get(
        &s.app,
        &format!(
            "/api/v1/datasets/org/graphql?extensions={}&variables={}",
            enc(named("PeopleNamed")),
            enc(json!({ "name": "Ann" }))
        ),
    )
    .await;
    assert_eq!(r.json()["data"], want, "{}", r.body);
    // a missing required variable and an unknown one
    for q in ["", "?name=Ann&other=1", "?name=Ann&n=x"] {
        let r = get(
            &s.app,
            &format!("/api/v1/datasets/org/stored-queries/PeopleNamed/run{q}"),
        )
        .await;
        assert!(!r.codes().is_empty(), "{q}: {}", r.body);
    }
    for (body, status) in [
        (
            json!({ "query": "{ __typename }", "extensions": named("PeopleNamed") }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "extensions": named("Nobody") }),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({ "extensions": { "sparkles": { "storedQuery": 1 } } }),
            StatusCode::BAD_REQUEST,
        ),
        // an APQ hash is an extension this server ignores, so the document is missing
        (
            json!({ "extensions": { "persistedQuery": { "version": 1, "sha256Hash": "ab" } } }),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let r = post(&s.app, "/api/v1/datasets/org/graphql", body).await;
        assert_eq!(r.status, status, "{}", r.body);
    }
    // a SPARQL definition is not a GraphQL one
    let r = put(
        &s.app,
        "/api/v1/datasets/org/stored-queries/sparql",
        "application/json",
        &json!({ "query": "ASK { ?s ?p ?o }" }).to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let r = post(
        &s.app,
        "/api/v1/datasets/org/graphql",
        json!({ "extensions": named("sparql") }),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);

    // a schema without Person.name breaks it
    let without = SDL.replacen("  name: String\n", "", 1);
    assert_ne!(without, SDL);
    let r = install(&s.app, &without).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert!(r.body.contains("PeopleNamed"), "{}", r.body);
    assert!(!r.body.contains("sparql"), "{}", r.body);
    let r = delete(&s.app, "/api/v1/datasets/org/graphql/config").await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(
        get(&s.app, "/api/v1/datasets/org/graphql/config")
            .await
            .header("etag"),
        "\"v1\""
    );
    let r = put(
        &s.app,
        "/api/v1/datasets/org/graphql/config?force=true",
        "application/graphql",
        &without,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let run = Request::get("/api/v1/datasets/org/stored-queries/PeopleNamed/run?name=Ann")
        .header(header::ACCEPT, "application/graphql-response+json")
        .body(Body::empty())
        .unwrap();
    let r = send(&s.app, run).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.codes(), ["STORED_QUERY_INVALID"]);
    // the query is broken already, so it no longer holds the schema
    let r = install(&s.app, &without.replace("  age: Int\n", "")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // the first schema runs it again
    assert_eq!(install(&s.app, SDL).await.status, StatusCode::OK);
    let r = get(
        &s.app,
        "/api/v1/datasets/org/stored-queries/PeopleNamed/run?name=Ann",
    )
    .await;
    assert_eq!(r.json()["data"], want, "{}", r.body);
    let r = delete(&s.app, "/api/v1/datasets/org/graphql/config?force=true").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.body);
    // both routes answer alike, for either media type
    for accept in ["application/json", "application/graphql-response+json"] {
        let named = Request::get("/api/v1/datasets/org/stored-queries/PeopleNamed/run?name=Ann");
        let by_extension = Request::get(format!(
            "/api/v1/datasets/org/graphql?extensions={}&variables={}",
            enc(json!({ "sparkles": { "storedQuery": "PeopleNamed" } })),
            enc(json!({ "name": "Ann" }))
        ));
        for run in [named, by_extension] {
            let run = run.header(header::ACCEPT, accept).body(Body::empty());
            let r = send(&s.app, run.unwrap()).await;
            assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
            assert_eq!(r.codes(), ["STORED_QUERY_INVALID"], "{}", r.body);
            let e = &r.json()["errors"][0];
            assert_eq!(e["extensions"]["storedQuery"], "PeopleNamed", "{e}");
        }
    }
    // a hidden or unknown name and a document answer as before
    for body in [
        json!({ "extensions": { "sparkles": { "storedQuery": "Nobody" } } }),
        json!({ "query": "{ __typename }" }),
        json!({}),
    ] {
        let r = post(&s.app, "/api/v1/datasets/org/graphql", body).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    }
}

#[tokio::test]
async fn resolved_graphql_waits_on_reads_and_fences_mutations() {
    let s = server();
    install_writable(&s.app).await;
    let uri = "/api/v1/datasets/org/graphql?minCommit=999999&minCommitWait=0";
    let r = mutate(&s.app, uri, "{ __typename }", &[]).await;
    assert_eq!(r.json()["code"], "commit-not-visible", "{}", r.body);
    let r = mutate(&s.app, uri, RENAME, &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    s.state.replication.inject_startup_fence("org");
    let r = mutate(&s.app, uri, RENAME, &[]).await;
    assert_eq!(r.json()["code"], "replica-conversion-failed");
    s.state.replication.clear_startup_fence("org");
    s.state
        .get("org")
        .unwrap()
        .store
        .set_role(sparkles::replication::Role::Demoted)
        .unwrap();
    let r = mutate(&s.app, uri, RENAME, &[]).await;
    assert_eq!(r.json()["code"], "demoted", "{}", r.body);
}
