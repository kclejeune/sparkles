//! GraphQL under access control (C03 §10.2): every fetch group runs with the caller's
//! graph view and protections of triples, and the `graphql` endpoint of grants, which a
//! `query` grant covers.

use super::*;
use serde_json::json;

/// The dataset `gq`: three members of `ex:T` in three named graphs.
const DATA: &str = r#"@prefix ex: <http://ex/> .
<http://ex/c/1> { ex:d a ex:T ; ex:p "default" . }
<http://ex/a/1> { ex:a1 a ex:T ; ex:p "alpha" ; ex:q ex:b1, ex:d . }
<http://ex/b/1> { ex:b1 a ex:T ; ex:p "secret" ; ex:q ex:a1 . }
"#;

const SDL: &str = r#"extend schema @rdf(vocab: "http://ex/") @prefix(name: "ex", iri: "http://ex/")
type T { p: String q: [T!]! qOf: [T!]! @rdf(iri: "ex:q", inverse: true) }
"#;

const QUERY: &str = "{ allT(filter: { or: [{ p: { startsWith: \"a\" } }, { q: {} }, { p: { eq: \"default\" } }] }) { totalCount nodes { id p q { id p } qOf { id } } } }";

fn users() -> String {
    format!(
        r#"
[[users]]
name = "qfull"
password = "{qfull}"
datasets = {{ gq = "read", hr = "read" }}

[[users]]
name = "qa"
password = "{qa}"
[[users.grants]]
dataset = "gq"
level = "read"
graphs = ["http://ex/a/*"]

[[users]]
name = "qgql"
password = "{qgql}"
[[users.grants]]
dataset = "gq"
level = "read"
endpoints = ["graphql"]

[[users]]
name = "qquery"
password = "{qquery}"
[[users.grants]]
dataset = "gq"
level = "read"
endpoints = ["query"]
"#,
        qfull = user_pw("qfull"),
        qa = user_pw("qa"),
        qgql = user_pw("qgql"),
        qquery = user_pw("qquery"),
    )
}

fn install(ds: &sparkles_runtime::state::Dataset, sdl: &str, data_graph: &str) {
    let mut cfg = sparkles_graphql::Config::new(sdl);
    cfg.data_graph = sparkles::guard::config::DataGraphSel::Named(data_graph.into());
    ds.graphql
        .put(cfg, Default::default(), &|_, _, _| true)
        .unwrap_or_else(|e| panic!("{}", e.message()));
}

fn server() -> AuthServer {
    let s = build_extra(format!("{}\n{}", users(), super::triples::users()));
    let ds = s.state.attach("gq", DbType::Mem, None).unwrap();
    load_rdf(&ds.store, DATA, oxrdfio::RdfFormat::TriG);
    install(&ds, SDL, "union");
    let hr = s.state.attach("hr", DbType::Mem, None).unwrap();
    load_rdf(&hr.store, super::triples::DATA, oxrdfio::RdfFormat::Turtle);
    install(
        &hr,
        r#"extend schema @rdf(vocab: "http://ex/") @prefix(name: "ex", iri: "http://ex/")
type Doc { title: String owner: String }
type Patient { name: String }
"#,
        "default",
    );
    s
}

async fn gql(app: &Router, ds: &str, user: &str, q: &str) -> R {
    post_json_user(
        app,
        user,
        &format!("/{ds}/graphql"),
        &json!({ "query": q }).to_string(),
    )
    .await
}

/// The data of a response, without its extensions.
fn data(r: &R) -> J {
    let j = r.json();
    assert!(j.get("errors").is_none(), "{j:#}");
    j["data"].clone()
}

#[tokio::test]
async fn groups_run_with_the_callers_graph_view() {
    let s = server();
    let full = data(&gql(&s.app, "gq", "qfull", QUERY).await);
    assert_eq!(full["allT"]["totalCount"], 3, "{full:#}");
    let a = data(&gql(&s.app, "gq", "qa", QUERY).await);
    // the same answer as over a store that holds only the graphs of the view
    let only = sparkles::store::Store::in_memory(Default::default());
    only.load(&[Source::from_bytes(
        b"@prefix ex: <http://ex/> .\n<http://ex/a/1> { ex:a1 a ex:T ; ex:p \"alpha\" ; ex:q ex:b1, ex:d . }"
            .to_vec(),
        oxrdfio::RdfFormat::TriG,
        None,
    )])
    .unwrap();
    let mut cfg = sparkles_graphql::Config::new(SDL);
    cfg.data_graph = sparkles::guard::config::DataGraphSel::Named("union".into());
    let (c, _) = sparkles_graphql::Compiled::new(cfg, 1, &|_, _, _| true).unwrap();
    let want = sparkles_graphql::execute_on(
        &c,
        only.snapshot(),
        &sparkles_graphql::Request {
            query: QUERY.into(),
            ..Default::default()
        },
        &Default::default(),
    );
    assert_eq!(a, want.body["data"], "{a:#}");
    assert_eq!(a["allT"]["totalCount"], 1);
    // a hidden node and a missing one look the same
    let q = r#"{ a: t(id: "http://ex/b1") { id } b: t(id: "http://ex/nobody") { id } }"#;
    assert_eq!(
        data(&gql(&s.app, "gq", "qa", q).await),
        json!({ "a": null, "b": null })
    );
    assert_eq!(
        data(&gql(&s.app, "gq", "qfull", q).await),
        json!({ "a": { "id": "http://ex/b1" }, "b": null })
    );
}

#[tokio::test]
async fn the_graphql_endpoint_of_grants() {
    let s = server();
    let q = "{ allT { totalCount } }";
    for user in ["qgql", "qquery", "qfull"] {
        let r = gql(&s.app, "gq", user, q).await;
        assert_eq!(r.status, StatusCode::OK, "{user}: {}", r.text());
        assert_eq!(data(&r)["allT"]["totalCount"], 3);
    }
    // a grant of the graphql endpoint alone does not reach SPARQL
    let r = call(
        &s.app,
        "GET",
        "/gq/sparql?query=ASK%7B%7D",
        &[("authorization", &b("qgql"))],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    // the schema is readable through the endpoint too
    let r = call(
        &s.app,
        "GET",
        "/gq/graphql/schema",
        &[("authorization", &b("qgql"))],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.text().contains("type T implements Node"), "{}", r.text());
    // changing the configuration needs admin
    let r = call(
        &s.app,
        "PUT",
        "/$/graphql/gq",
        &[
            ("authorization", &b("qfull")),
            ("content-type", "application/graphql"),
        ],
        SDL,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn protections_of_triples_apply() {
    let s = server();
    let q = "{ allDoc { nodes { id title } } allPatient { totalCount nodes { name } } }";
    let carol = data(&gql(&s.app, "hr", "tcarol", q).await);
    assert_eq!(
        carol,
        json!({ "allDoc": { "nodes": [{ "id": "http://ex/d1", "title": "carol's" }] },
                "allPatient": { "totalCount": 0, "nodes": [] } }),
    );
    let doc = data(&gql(&s.app, "hr", "tdoc", q).await);
    assert_eq!(
        doc["allPatient"]["nodes"],
        json!([{ "name": "Bob" }]),
        "{doc:#}"
    );
    assert_eq!(doc["allDoc"]["nodes"], json!([]));
    let admin = data(&gql(&s.app, "hr", "tadmin", q).await);
    assert_eq!(admin["allDoc"]["nodes"].as_array().unwrap().len(), 2);
}

/// Accounts that write `gq`: over the whole dataset, over the graph of `ex:a1`, through
/// the `graphql` endpoint alone, and on the branch `dev` alone.
fn writers() -> String {
    format!(
        r#"
[[users]]
name = "wfull"
password = "{wfull}"
datasets = {{ gq = "write" }}

[[users]]
name = "wa"
password = "{wa}"
[[users.grants]]
dataset = "gq"
level = "read"
[[users.grants]]
dataset = "gq"
level = "write"
graphs = ["http://ex/a/*"]

[[users]]
name = "wgql"
password = "{wgql}"
[[users.grants]]
dataset = "gq"
level = "write"
endpoints = ["graphql"]

[[users]]
name = "wdev"
password = "{wdev}"
[[users.grants]]
dataset = "gq"
level = "read"
[[users.grants]]
dataset = "gq"
level = "write"
branches = ["dev"]
"#,
        wfull = user_pw("wfull"),
        wa = user_pw("wa"),
        wgql = user_pw("wgql"),
        wdev = user_pw("wdev"),
    )
}

fn install_writable(ds: &sparkles_runtime::state::Dataset, graph: &str) {
    let mut cfg = sparkles_graphql::Config::new(SDL);
    cfg.data_graph = sparkles::guard::config::DataGraphSel::Named("union".into());
    cfg.mutations = Some(sparkles_graphql::Mutations {
        graph: Some(graph.into()),
    });
    ds.graphql
        .put(cfg, Default::default(), &|_, _, _| true)
        .unwrap_or_else(|e| panic!("{}", e.message()));
}

/// `gq` with mutations on `graph`.
fn writable(kind: DbType, graph: &str) -> AuthServer {
    let s = build_extra(format!("{}\n{}", users(), writers()));
    let ds = match kind {
        DbType::Persistent => s.state.create("gq", kind).unwrap(),
        kind => s.state.attach("gq", kind, None).unwrap(),
    };
    load_rdf(&ds.store, DATA, oxrdfio::RdfFormat::TriG);
    install_writable(&ds, graph);
    s
}

#[tokio::test]
async fn mutations_need_write_access_through_the_update_endpoint() {
    let s = writable(DbType::Mem, "http://ex/a/1");
    let ds = s.state.get("gq").unwrap();
    let head = || ds.store.head_commit().seq;
    let before = head();
    let q = r#"mutation { updateT(id: "ex:a1", input: { p: "new" }) { p } }"#;
    // read access runs queries only, and a grant of `graphql` does not let one write
    for user in ["qfull", "qa", "qgql", "qquery", "wgql"] {
        let r = gql(&s.app, "gq", user, q).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{user}: {}", r.text());
    }
    let r = gql(&s.app, "gq", "wgql", "{ allT { totalCount } }").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(head(), before);
    for (user, seq) in [("wfull", before + 1), ("wa", before + 2)] {
        let q = q.replace("new", user);
        let r = gql(&s.app, "gq", user, &q).await;
        assert_eq!(r.status, StatusCode::OK, "{user}: {}", r.text());
        assert_eq!(data(&r)["updateT"]["p"], *user);
        assert_eq!(head(), seq);
    }
}

#[tokio::test]
async fn mutations_write_only_the_graphs_of_a_grant() {
    let s = writable(DbType::Mem, "http://ex/b/1");
    let ds = s.state.get("gq").unwrap();
    let before = ds.store.head_commit().seq;
    for q in [
        r#"mutation { updateT(id: "ex:b1", input: { p: "new" }) { p } }"#,
        r#"mutation { createT(input: { id: "ex:n", p: "new" }) { p } }"#,
        r#"mutation { deleteT(id: "ex:b1") }"#,
    ] {
        let r = gql(&s.app, "gq", "wa", q).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{q}: {}", r.text());
        assert!(r.json()["error"].is_string(), "{q}: {}", r.text());
        assert_eq!(ds.store.head_commit().seq, before);
    }
    // the receipt of a restricted writer has no counts of the other graphs
    let s = writable(DbType::Mem, "http://ex/a/1");
    let q = r#"mutation { updateT(id: "ex:a1", input: { p: "new" }) { p } }"#;
    let counts = |r: &R| {
        r.json()["extensions"]["sparkles"]["receipt"]["commit"]
            .get("quads")
            .is_some()
    };
    assert!(!counts(&gql(&s.app, "gq", "wa", q).await));
    let q = q.replace("new", "newer");
    assert!(counts(&gql(&s.app, "gq", "wfull", &q).await));
}

#[tokio::test]
async fn mutations_follow_branch_grants() {
    let s = writable(DbType::Persistent, "http://ex/a/1");
    let ds = s.state.get("gq").unwrap();
    ds.store.create_branch("dev", &Default::default()).unwrap();
    install_writable(
        &s.state.branch_dataset(&ds, "dev").unwrap(),
        "http://ex/a/1",
    );
    let before = ds.store.head_commit().seq;
    let q = r#"mutation { updateT(id: "ex:a1", input: { p: "new" }) { p } }"#;
    let r = gql(&s.app, "gq", "wdev", q).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let r = gql(&s.app, "gq@dev", "wdev", q).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(data(&r)["updateT"]["p"], "new");
    assert_eq!(ds.store.head_commit().seq, before);
}
