//! Cypher under access control (F01 §9): the names, the rows and the returned nodes come
//! from the caller's graph view, and the endpoint is the `query` endpoint of grants.

use super::*;
use serde_json::json;

const DATA: &str = r#"@prefix ex: <http://ex/> .
<http://ex/a/1> { ex:ann a ex:Person ; ex:name "Ann" . ex:ben a ex:Person ; ex:name "Ben" . }
<http://ex/b/1> { ex:ann ex:KNOWS ex:ben ; ex:salary 100 ; a ex:Boss . }
"#;

fn users() -> String {
    format!(
        r#"
[[users]]
name = "cfull"
password = "{full}"
datasets = {{ cy = "read" }}

[[users]]
name = "ca"
password = "{a}"
[[users.grants]]
dataset = "cy"
level = "read"
graphs = ["http://ex/a/*"]

[[users]]
name = "cquery"
password = "{query}"
[[users.grants]]
dataset = "cy"
level = "read"
endpoints = ["query"]

[[users]]
name = "cgsp"
password = "{gsp}"
[[users.grants]]
dataset = "cy"
level = "read"
endpoints = ["gsp-r"]
"#,
        full = user_pw("cfull"),
        a = user_pw("ca"),
        query = user_pw("cquery"),
        gsp = user_pw("cgsp"),
    )
}

fn server() -> AuthServer {
    let s = build_extra(users());
    let ds = s.state.attach("cy", DbType::Mem, None).unwrap();
    load_rdf(&ds.store, DATA, oxrdfio::RdfFormat::TriG);
    s
}

/// Run a query over the union of the graphs that `user` may read.
async fn ask(app: &Router, user: &str, query: &str) -> R {
    let body = json!({
        "query": query,
        "default-graph-uri": "urn:x-arq:UnionGraph",
    });
    post_json_user(app, user, "/api/v1/datasets/cy/cypher", &body.to_string()).await
}

fn values(r: &R) -> J {
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()["data"]["values"].clone()
}

/// A16.
#[tokio::test]
async fn a_hidden_graph_does_not_exist() {
    let s = server();
    let knows = "MATCH ()-[:KNOWS]->() RETURN count(*)";
    let r = ask(&s.app, "cfull", knows).await;
    assert_eq!(values(&r), json!([[1]]));
    assert_eq!(r.json()["notifications"], json!([]));

    let hidden = ask(&s.app, "ca", knows).await;
    assert_eq!(values(&hidden), json!([[0]]));
    let missing = ask(&s.app, "ca", &knows.replace("KNOWS", "KNEWS")).await;
    assert_eq!(values(&missing), json!([[0]]));
    let notes = hidden.json()["notifications"].to_string();
    assert!(notes.contains("unknown-name"), "{notes}");
    assert_eq!(
        notes,
        missing.json()["notifications"]
            .to_string()
            .replace("KNEWS", "KNOWS")
    );

    let ann = "MATCH (n:Person {name: 'Ann'}) RETURN n";
    let r = ask(&s.app, "cfull", ann).await;
    assert_eq!(
        values(&r),
        json!([[{ "elementId": "http://ex/ann", "labels": ["Boss", "Person"],
                  "properties": { "name": "Ann", "salary": 100 } }]])
    );
    let r = ask(&s.app, "ca", ann).await;
    assert_eq!(
        values(&r),
        json!([[{ "elementId": "http://ex/ann", "labels": ["Person"],
                  "properties": { "name": "Ann" } }]])
    );
}

#[tokio::test]
async fn the_query_endpoint_of_grants_covers_cypher() {
    let s = server();
    let r = ask(&s.app, "cquery", "RETURN 1").await;
    assert_eq!(values(&r), json!([[1]]));
    let r = ask(&s.app, "cgsp", "RETURN 1").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let settings = json!({ "namespace": "http://ex/" }).to_string();
    let r = call(
        &s.app,
        "GET",
        "/api/v1/datasets/cy/settings/cypher",
        &[("authorization", &b("cfull"))],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = put_json_user(
        &s.app,
        "cfull",
        "/api/v1/datasets/cy/settings/cypher",
        &settings,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
}
