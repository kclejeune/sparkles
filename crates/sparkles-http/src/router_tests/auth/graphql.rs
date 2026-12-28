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
    let (ds, branch) = ds.split_once('@').unwrap_or((ds, "main"));
    post_json_user(
        app,
        user,
        &format!("/api/v1/datasets/{ds}/graphql?branch={branch}"),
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
        "/api/v1/datasets/gq/graphql/schema",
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
        "/api/v1/datasets/gq/graphql/config",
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

/// Nested windows, connections and counts see the edges and nodes of the caller's view.
#[tokio::test]
async fn nested_connections_run_with_the_callers_view() {
    let s = server();
    let q = r#"{ t(id: "http://ex/a1") {
        q(first: 5) { id p }
        qConnection(first: 1) { totalCount nodes { id p } pageInfo { hasNextPage } }
        qOfConnection { totalCount nodes { id } }
        last: qConnection(last: 1) { nodes { id } pageInfo { hasPreviousPage } } } }"#;
    assert_eq!(
        data(&gql(&s.app, "gq", "qfull", q).await)["t"],
        json!({
            "q": [{ "id": "http://ex/b1", "p": "secret" }, { "id": "http://ex/d", "p": "default" }],
            "qConnection": { "totalCount": 2, "nodes": [{ "id": "http://ex/b1", "p": "secret" }], "pageInfo": { "hasNextPage": true } },
            "qOfConnection": { "totalCount": 1, "nodes": [{ "id": "http://ex/b1" }] },
            "last": { "nodes": [{ "id": "http://ex/d" }], "pageInfo": { "hasPreviousPage": true } },
        })
    );
    // the edges of ex:a1 are in the view, as SPARQL shows them, and the values of its
    // nodes and the edge back from the other graph are not
    assert_eq!(
        data(&gql(&s.app, "gq", "qa", q).await)["t"],
        json!({
            "q": [{ "id": "http://ex/b1", "p": null }, { "id": "http://ex/d", "p": null }],
            "qConnection": { "totalCount": 2, "nodes": [{ "id": "http://ex/b1", "p": null }], "pageInfo": { "hasNextPage": true } },
            "qOfConnection": { "totalCount": 0, "nodes": [] },
            "last": { "nodes": [{ "id": "http://ex/d" }], "pageInfo": { "hasPreviousPage": true } },
        })
    );
    // a filter, its count and the flags of its page say nothing of a hidden value
    let secret = r#"{ t(id: "http://ex/a1") { qConnection(first: 1, filter: { p: { startsWith: "s" } }) { totalCount nodes { id } pageInfo { hasNextPage } } } }"#;
    for (user, n, nodes) in [
        ("qfull", 1, json!([{ "id": "http://ex/b1" }])),
        ("qa", 0, json!([])),
    ] {
        assert_eq!(
            data(&gql(&s.app, "gq", user, secret).await)["t"]["qConnection"],
            json!({ "totalCount": n, "nodes": nodes, "pageInfo": { "hasNextPage": false } }),
            "{user}"
        );
    }
    // a cursor from a wider view gives nothing of that view away
    let cursor = data(
        &gql(
            &s.app,
            "gq",
            "qfull",
            r#"{ t(id: "http://ex/b1") { qConnection(first: 1) { pageInfo { endCursor } } } }"#,
        )
        .await,
    )["t"]["qConnection"]["pageInfo"]["endCursor"]
        .as_str()
        .unwrap()
        .to_string();
    let after = format!(
        r#"{{ t(id: "http://ex/b1") {{ qConnection(first: 5, after: "{cursor}") {{ totalCount nodes {{ id }} }} }} }}"#
    );
    assert_eq!(
        data(&gql(&s.app, "gq", "qa", &after).await),
        json!({ "t": null })
    );
    assert_eq!(
        data(&gql(&s.app, "gq", "qfull", &after).await)["t"]["qConnection"],
        json!({ "totalCount": 1, "nodes": [] })
    );
}

/// Protections of triples hold inside a nested connection: a visible edge names its node,
/// and a filter and its count see nothing of the node that is hidden.
#[tokio::test]
async fn nested_connections_follow_the_protections() {
    let s = server();
    let hr = s.state.get("hr").unwrap();
    sparkles::sparql::update::update(
        &hr.store,
        "PREFIX ex: <http://ex/> INSERT DATA { ex:shelf a ex:Shelf ; ex:holds ex:d1, ex:d2 }",
        &Default::default(),
    )
    .unwrap();
    install(
        &hr,
        r#"extend schema @rdf(vocab: "http://ex/") @prefix(name: "ex", iri: "http://ex/")
type Doc { title: String }
type Shelf { holds: [Doc!]! }
"#,
        "default",
    );
    let q = "{ allShelf { nodes { holdsConnection(filter: { title: { exists: true } }) { totalCount nodes { id } } } } }";
    for (user, want) in [
        ("tadmin", json!(["http://ex/d1", "http://ex/d2"])),
        ("tcarol", json!(["http://ex/d1"])),
        ("tdoc", json!([])),
    ] {
        let d = data(&gql(&s.app, "hr", user, q).await);
        let conn = &d["allShelf"]["nodes"][0]["holdsConnection"];
        let ids: Vec<&J> = conn["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| &n["id"])
            .collect();
        assert_eq!(json!(ids), want, "{user}: {d:#}");
        assert_eq!(conn["totalCount"], ids.len(), "{user}: {d:#}");
    }
}

/// `persistedOnly` admits the dataset's stored queries and refuses other documents of
/// callers without admin, and a stored query runs with the grants of its caller.
#[tokio::test]
async fn stored_queries_and_persisted_only() {
    use sparkles::stored::{Change, Definition, Viewer};
    let s = server();
    let ds = s.state.get("gq").unwrap();
    let put = |name: &str, extra: J, v: Viewer<'_>| {
        let mut def = json!({ "language": "graphql", "query": "query($p: String) { allT(filter: { p: { startsWith: $p } }) { totalCount nodes { id } } }" });
        def.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let def: Definition = serde_json::from_value(def).unwrap();
        ds.dataset
            .queries()
            .put_as(name, def, Change::default(), v)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    };
    put("ts", json!({}), Viewer::TRUSTED);
    put(
        "mine",
        json!({ "visibility": "private", "owner": "user:qfull" }),
        Viewer::TRUSTED.with_owner(Some("user:qfull")),
    );
    let run = async |user: &str, name: &str| {
        call(
            &s.app,
            "GET",
            &format!("/api/v1/datasets/gq/stored-queries/{name}/run"),
            &[("authorization", &b(user))],
            "",
        )
        .await
    };
    let by_extension = async |user: &str, name: &str| {
        post_json_user(
            &s.app,
            user,
            "/api/v1/datasets/gq/graphql",
            &json!({ "extensions": { "sparkles": { "storedQuery": name } } }).to_string(),
        )
        .await
    };
    let check_stored = async || {
        for (user, n) in [("qfull", 3), ("qa", 1), ("qgql", 3), ("qquery", 3)] {
            assert_eq!(
                data(&run(user, "ts").await)["allT"]["totalCount"],
                n,
                "{user}"
            );
            assert_eq!(
                data(&by_extension(user, "ts").await)["allT"]["totalCount"],
                n,
                "{user}"
            );
        }
        // a private query of another user is a missing one
        assert_eq!(run("qa", "mine").await.status, StatusCode::NOT_FOUND);
        assert_eq!(
            by_extension("qa", "mine").await.status,
            StatusCode::NOT_FOUND
        );
    };
    check_stored().await;
    assert_eq!(data(&run("qfull", "mine").await)["allT"]["totalCount"], 3);

    let mut cfg = sparkles_graphql::Config::new(SDL);
    cfg.data_graph = sparkles::guard::config::DataGraphSel::Named("union".into());
    cfg.persisted_only = true;
    ds.dataset.graphql().put(cfg, Default::default()).unwrap();
    check_stored().await;
    let codes = |r: &R| r.json()["errors"][0]["extensions"]["code"].clone();
    for user in ["qfull", "qa", "qgql", "qquery"] {
        let r = gql(&s.app, "gq", user, "{ allT { totalCount } }").await;
        assert_eq!(
            codes(&r),
            "PERSISTED_QUERY_REQUIRED",
            "{user}: {}",
            r.text()
        );
        assert!(r.json().get("data").is_none());
    }
    // nobody reviewed a private query
    assert_eq!(
        codes(&run("qfull", "mine").await),
        "PERSISTED_QUERY_REQUIRED"
    );
}

/// Write access does not admit a mutation that `persistedOnly` keeps from its caller.
#[tokio::test]
async fn persisted_only_refuses_the_mutations_of_writers() {
    let s = writable(DbType::Mem, "http://ex/a/1");
    let ds = s.state.get("gq").unwrap();
    let mut cfg = ds.dataset.graphql().get(None).unwrap().config;
    cfg.persisted_only = true;
    ds.dataset.graphql().put(cfg, Default::default()).unwrap();
    let before = ds.store.head_commit().seq;
    let q = r#"mutation { updateT(id: "ex:a1", input: { p: "new" }) { p } }"#;
    let r = gql(&s.app, "gq", "wfull", q).await;
    assert_eq!(
        r.json()["errors"][0]["extensions"]["code"],
        "PERSISTED_QUERY_REQUIRED",
        "{}",
        r.text()
    );
    assert_eq!(ds.store.head_commit().seq, before);
}

/// A branch has its own schema and data: a grant limited to branches reads those alone,
/// and nested connections see the branch's edges.
#[tokio::test]
async fn branches_answer_with_their_own_data() {
    let s = build_extra(format!(
        r#"
[[users]]
name = "bowner"
password = "{bowner}"
datasets = {{ gb = "admin" }}

[[users]]
name = "bdevs"
password = "{bdevs}"
[[users.grants]]
dataset = "gb"
level = "read"
branches = ["dev*"]
"#,
        bowner = user_pw("bowner"),
        bdevs = user_pw("bdevs"),
    ));
    let main = s.state.attach("gb", DbType::Persistent, None).unwrap();
    load_rdf(&main.store, DATA, oxrdfio::RdfFormat::TriG);
    install(&main, SDL, "union");
    let r = post_json_user(
        &s.app,
        "bowner",
        "/api/v1/datasets/gb/branches",
        r#"{"name":"dev"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let dev = s.state.branch_dataset(&main, "dev").unwrap();
    install(&dev, SDL, "union");
    sparkles::sparql::update::update(
        &dev.store,
        "PREFIX ex: <http://ex/> INSERT DATA { GRAPH <http://ex/a/1> { ex:n a ex:T . ex:a1 ex:q ex:n } }",
        &Default::default(),
    )
    .unwrap();
    let q = r#"{ t(id: "http://ex/a1") { qConnection(last: 1) { totalCount nodes { id } } } }"#;
    let of = |r: &R| data(r)["t"]["qConnection"].clone();
    let on_dev = json!({ "totalCount": 3, "nodes": [{ "id": "http://ex/n" }] });
    let on_main = json!({ "totalCount": 2, "nodes": [{ "id": "http://ex/d" }] });
    assert_eq!(of(&gql(&s.app, "gb", "bowner", q).await), on_main);
    assert_eq!(of(&gql(&s.app, "gb@dev", "bowner", q).await), on_dev);
    assert_eq!(of(&gql(&s.app, "gb@dev", "bdevs", q).await), on_dev);
    // main is not of the grant, and nothing of it answers
    let r = gql(&s.app, "gb", "bdevs", q).await;
    assert!(
        matches!(r.status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{}: {}",
        r.status,
        r.text()
    );
    assert!(!r.text().contains("http://ex/d"), "{}", r.text());
}
