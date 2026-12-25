//! The tools and protocol features of C11 Phase 3 over the same JSON-RPC client as the
//! other tools: path search, DESCRIBE modes, GraphQL, completions, subscriptions and
//! tasks.

use super::*;

/// A chain `ex:a → ex:b → ex:c → ex:d` of `ex:next`, with a shortcut `ex:a ex:jump ex:c`.
const CHAIN: &str = r#"@prefix ex: <http://ex.org/> .
ex:a ex:next ex:b . ex:b ex:next ex:c . ex:c ex:next ex:d .
ex:a ex:jump ex:c .
"#;

#[tokio::test(flavor = "multi_thread")]
async fn find_paths() {
    let mut c = Client::start(server_with(&[("t", &[CHAIN])], McpConfig::default()));
    let s = c
        .structured(
            "find_paths",
            json!({"source": "ex:a", "target": "ex:d", "predicates": ["ex:next"]}),
        )
        .await;
    assert_eq!(s["algorithm"], "shortest");
    assert_eq!(s["commit"], 1);
    assert_eq!(
        s["paths"],
        json!([{"source": "ex:a", "target": "ex:d", "length": 3, "cost": 3,
            "edges": ["ex:a ex:next ex:b", "ex:b ex:next ex:c", "ex:c ex:next ex:d"]}])
    );
    assert_eq!(s["prefixes"], json!({"ex": "http://ex.org/"}));
    // every predicate: the shortcut makes it shorter
    let s = c
        .structured("find_paths", json!({"source": "ex:a", "target": "ex:d"}))
        .await;
    assert_eq!(s["paths"][0]["length"], 2);
    // all paths up to 3 edges
    let s = c
        .structured(
            "find_paths",
            json!({"source": "ex:a", "target": "ex:d", "algorithm": "all", "maxLength": 3}),
        )
        .await;
    assert_eq!(s["paths"].as_array().unwrap().len(), 2, "{s}");
    // one end only: the nodes reachable from it, at most `limit`
    let s = c
        .structured(
            "find_paths",
            json!({"source": "ex:a", "predicates": ["ex:next"], "limit": 2}),
        )
        .await;
    let ends: Vec<&str> = s["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["target"].as_str().unwrap())
        .collect();
    assert_eq!(ends, ["ex:b", "ex:c"]);
    assert_eq!(s["limited"], true);
    // backwards from the target
    let s = c
        .structured(
            "find_paths",
            json!({"target": "ex:c", "predicates": ["ex:next"], "direction": "forward"}),
        )
        .await;
    let starts: Vec<&str> = s["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["source"].as_str().unwrap())
        .collect();
    assert_eq!(starts, ["ex:b", "ex:a"]);
    // errors
    let (t, e) = c.error("find_paths", json!({})).await;
    assert!(t.starts_with("source or target is required"), "{t}");
    assert_eq!(e["code"], "bad-argument");
    let (t, _) = c
        .error(
            "find_paths",
            json!({"source": "ex:a", "target": "ex:d", "algorithm": "all"}),
        )
        .await;
    assert!(t.contains("path:maxLength"), "{t}");
    let (_, e) = c
        .error(
            "find_paths",
            json!({"source": "ex:a", "target": "ex:d", "predicates": ["not an iri"]}),
        )
        .await;
    assert_eq!(e["code"], "bad-argument");
}

/// `ex:a` reaches `ex:d` through the hub `ex:h` in two edges, or along a chain of
/// `ex:next` in three. The hub has six edges, and `ex:tag` links both ends to a class.
const HUB: &str = r#"@prefix ex: <http://ex.org/> .
ex:a ex:next ex:b . ex:b ex:next ex:c . ex:c ex:next ex:d .
ex:a ex:near ex:h . ex:h ex:near ex:d .
ex:h ex:near ex:x1 , ex:x2 , ex:x3 , ex:x4 .
ex:a ex:tag ex:T . ex:d ex:tag ex:T .
"#;

#[tokio::test(flavor = "multi_thread")]
async fn find_paths_skips_predicates_and_hubs() {
    let mut c = Client::start(server_with(&[("t", &[HUB])], McpConfig::default()));
    let length = |s: &Value| s["paths"][0]["length"].clone();
    let both = json!({"source": "ex:a", "target": "ex:d", "direction": "both"});
    let with = |extra: Value| {
        let mut a = both.clone();
        a.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        a
    };
    // both ways, the class and the hub are each two edges
    let s = c.structured("find_paths", both.clone()).await;
    assert_eq!(length(&s), 2);
    let s = c
        .structured(
            "find_paths",
            with(json!({"excludePredicates": ["ex:tag"], "algorithm": "allShortest"})),
        )
        .await;
    assert_eq!(
        s["paths"],
        json!([{"source": "ex:a", "target": "ex:d", "length": 2, "cost": 2,
            "edges": ["ex:a ex:near ex:h", "ex:h ex:near ex:d"]}])
    );
    // the hub has six edges both ways
    let s = c
        .structured(
            "find_paths",
            with(json!({"excludePredicates": ["ex:tag"], "maxDegree": 5})),
        )
        .await;
    assert_eq!(length(&s), 3, "{s}");
    let s = c
        .structured(
            "find_paths",
            with(json!({"excludePredicates": ["ex:tag"], "maxDegree": 6})),
        )
        .await;
    assert_eq!(length(&s), 2, "{s}");
    // errors
    let (t, e) = c
        .error(
            "find_paths",
            with(json!({"predicates": ["ex:next"], "excludePredicates": ["ex:tag"]})),
        )
        .await;
    assert!(t.contains("not both"), "{t}");
    assert_eq!(e["code"], "bad-argument");
    let (t, _) = c.error("find_paths", with(json!({"maxDegree": 0}))).await;
    assert!(t.contains("maxDegree"), "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn graph_algorithm() {
    let mut c = Client::start(server_with(&[("t", &[CHAIN])], McpConfig::default()));
    let s = c
        .structured(
            "graph_algorithm",
            json!({"algorithm": "pageRank", "predicates": ["ex:next"], "limit": 2}),
        )
        .await;
    assert_eq!(s["columns"], json!(["node", "score"]));
    assert_eq!(s["rows"].as_array().unwrap().len(), 2, "{s}");
    assert_eq!(s["limited"], true);
    assert_eq!(s["summary"]["nodes"], 4, "{s}");
    // the best node of a chain is its end
    assert_eq!(s["rows"][0][0], "ex:d");
    let s = c
        .structured(
            "graph_algorithm",
            json!({"algorithm": "wcc", "direction": "undirected"}),
        )
        .await;
    assert_eq!(s["rows"].as_array().unwrap().len(), 4);
    assert_eq!(s["limited"], false);
    // errors
    let (_, e) = c
        .error("graph_algorithm", json!({"algorithm": "nope"}))
        .await;
    assert_eq!(e["code"], "bad-argument");
    let (_, e) = c
        .error(
            "graph_algorithm",
            json!({"algorithm": "wcc", "projection": "p", "predicates": ["ex:next"]}),
        )
        .await;
    assert_eq!(e["code"], "bad-argument");
    let (_, e) = c
        .error(
            "graph_algorithm",
            json!({"algorithm": "wcc", "params": {"limit": 5}}),
        )
        .await;
    assert_eq!(e["code"], "bad-argument");
}

#[tokio::test(flavor = "multi_thread")]
async fn graph_algorithm_refuses_injected_source() {
    let mut c = Client::start(server_with(&[("t", &[CHAIN])], McpConfig::default()));
    for source in [
        "ex:a> ; algo:node ?n0 } ?node ?score ?summary } #",
        "ex:a b",
        "<http://ex/a>b>",
    ] {
        let (_, e) = c
            .error(
                "graph_algorithm",
                json!({"algorithm": "bfs", "predicates": ["ex:next"], "params": {"source": source}}),
            )
            .await;
        assert_eq!(e["code"], "bad-argument", "{source}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn list_changes() {
    let server = fixture_server();
    let ds = server.state.get("t").unwrap();
    let update = |u: &str| {
        let opts = sparkles::sparql::QueryOptions {
            write: sparkles::guard::WriteOptions {
                message: Some("rename".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        sparkles::sparql::update::update(
            &ds.store,
            &format!("PREFIX ex: <http://ex.org/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> {u}"),
            &opts,
        )
        .unwrap();
    };
    update(
        "DELETE DATA { ex:bob rdfs:label \"Bob\" } ; INSERT DATA { ex:bob rdfs:label \"Robert\" }",
    );
    update("INSERT DATA { ex:carol a ex:Person }");
    let mut c = Client::start(server);
    // the labels bob has had
    let s = c
        .structured(
            "list_changes",
            json!({"subjects": ["ex:bob"], "predicates": ["rdfs:label"]}),
        )
        .await;
    let rows: Vec<(String, String, u64)> = s["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["op"].as_str().unwrap().to_string(),
                c["quad"].as_str().unwrap().to_string(),
                c["commit"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (
                "add".to_string(),
                "ex:bob rdfs:label \"Bob\"".to_string(),
                1
            ),
            (
                "remove".to_string(),
                "ex:bob rdfs:label \"Bob\"".to_string(),
                2
            ),
            (
                "add".to_string(),
                "ex:bob rdfs:label \"Robert\"".to_string(),
                2
            ),
        ],
        "{s}"
    );
    assert_eq!(s["changes"][1]["message"], "rename");
    assert_eq!(s["head"], 3);
    // newest first, additions only, from commit 2 on, by object
    let s = c
        .structured(
            "list_changes",
            json!({"objects": ["ex:Person"], "op": "add", "from": 2, "order": "desc", "limit": 1}),
        )
        .await;
    assert_eq!(
        s["changes"][0]["quad"], "ex:carol rdf:type ex:Person",
        "{s}"
    );
    assert_eq!(s["truncated"], false);
    let s = c
        .structured("list_changes", json!({"objects": ["\"Robert\""]}))
        .await;
    assert_eq!(s["changes"].as_array().unwrap().len(), 1, "{s}");
    let (_, e) = c.error("list_changes", json!({"from": "yesterday"})).await;
    assert_eq!(e["code"], "bad-argument");
}

#[tokio::test(flavor = "multi_thread")]
async fn describe_modes() {
    let ttl = r#"@prefix ex: <http://ex.org/> .
ex:alice ex:knows ex:bob ; ex:address [ ex:city "Paris" ] .
ex:carol ex:knows ex:alice .
"#;
    let mut c = Client::start(server_with(&[("t", &[FIXTURE, ttl])], McpConfig::default()));
    let s = c
        .structured(
            "describe_resource",
            json!({"iri": "ex:alice", "mode": "cbd", "direction": "outgoing"}),
        )
        .await;
    let d = &s["description"];
    assert_eq!(d["mode"], "cbd");
    let triples: Vec<&str> = d["triples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap())
        .collect();
    // the concise bounded description follows the blank node
    assert!(triples.contains(&"ex:alice ex:knows ex:bob"), "{triples:?}");
    assert!(
        triples.iter().any(|t| t.ends_with("ex:city \"Paris\"")),
        "{triples:?}"
    );
    assert!(!triples.iter().any(|t| t.starts_with("ex:carol")));
    assert_eq!(d["truncated"], false);
    // a blank node of an earlier result
    let address = triples
        .iter()
        .find_map(|t| t.strip_prefix("ex:alice ex:address "))
        .unwrap()
        .to_string();
    let s = c
        .structured(
            "describe_resource",
            json!({"iri": address, "mode": "outgoing", "direction": "outgoing"}),
        )
        .await;
    assert_eq!(
        s["description"]["triples"],
        json!([format!("{address} ex:city \"Paris\"")])
    );
    // the symmetric one adds the incoming triples
    let s = c
        .structured(
            "describe_resource",
            json!({"iri": "ex:alice", "mode": "scbd"}),
        )
        .await;
    assert!(
        s["description"]["triples"]
            .as_array()
            .unwrap()
            .contains(&json!("ex:carol ex:knows ex:alice")),
        "{s}"
    );
    // capped by maxTriples
    let s = c
        .structured(
            "describe_resource",
            json!({"iri": "ex:alice", "mode": "outgoing", "maxTriples": 1}),
        )
        .await;
    assert_eq!(s["description"]["triples"].as_array().unwrap().len(), 1);
    assert_eq!(s["description"]["truncated"], true);
    // without mode there is no description
    let s = c
        .structured("describe_resource", json!({"iri": "ex:alice"}))
        .await;
    assert!(s.get("description").is_none());
    let (_, e) = c
        .error(
            "describe_resource",
            json!({"iri": "ex:alice", "mode": "all"}),
        )
        .await;
    assert_eq!(e["code"], "bad-argument");
}

#[cfg(feature = "graphql")]
#[tokio::test(flavor = "multi_thread")]
async fn graphql_query() {
    let server = fixture_server();
    let mut c = Client::start(server.clone());
    let names = |r: &Value| -> Vec<String> {
        r["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    };
    // no schema installed: the tool is neither listed nor callable
    let r = c.request(1, "tools/list", json!({"_meta": m()})).await;
    assert!(!names(&r).contains(&"graphql_query".to_string()));
    let r = c
        .request(
            2,
            "tools/call",
            json!({"_meta": m(), "name": "graphql_query", "arguments": {"query": "{ x }"}}),
        )
        .await;
    assert_eq!(r["error"]["code"], -32602, "{r}");
    let ds = server.state.get("t").unwrap();
    let sdl = "extend schema @rdf(vocab: \"http://ex.org/\") @prefix(name: \"ex\", iri: \"http://ex.org/\")\ntype Person { age: Int knows: [Person!]! }\n";
    ds.graphql
        .put(
            sparkles_graphql::Config::new(sdl.to_string()),
            Default::default(),
            &|_, _, _| true,
        )
        .unwrap();
    let r = c.request(3, "tools/list", json!({"_meta": m()})).await;
    let listed = names(&r);
    assert!(listed.contains(&"graphql_query".to_string()), "{listed:?}");
    let d = c.structured("list_datasets", json!({})).await;
    assert_eq!(d["datasets"][0]["graphql"], true);
    // without query: the API schema
    let sdl = c.text("graphql_query", json!({})).await;
    assert!(sdl.contains("type Person"), "{sdl}");
    let out: Value = serde_json::from_str(
        &c.text(
            "graphql_query",
            json!({"query": "{ allPerson(orderBy: [AGE_ASC]) { totalCount nodes { id age knows { id } } } }"}),
        )
        .await,
    )
    .unwrap();
    assert_eq!(out["dataset"], "t");
    assert_eq!(out["commit"], 1);
    let all = &out["data"]["allPerson"];
    assert_eq!(all["totalCount"], 2, "{out}");
    assert_eq!(all["nodes"][0]["id"], "http://ex.org/bob");
    assert_eq!(all["nodes"][1]["knows"][0]["id"], "http://ex.org/bob");
    // variables
    let out: Value = serde_json::from_str(
        &c.text(
            "graphql_query",
            json!({"query": "query($a: Int) { allPerson(filter: { age: { gt: $a } }) { totalCount } }", "variables": {"a": 26}}),
        )
        .await,
    )
    .unwrap();
    assert_eq!(out["data"]["allPerson"]["totalCount"], 1, "{out}");
    let (_, e) = c.error("graphql_query", json!({"query": "{ nope }"})).await;
    assert_eq!(e["code"], "graphql-error");
}

/// A stored GraphQL query is a tool of its own, whose arguments are its variables, and the
/// only GraphQL a dataset with `persistedOnly` runs for a caller without admin.
#[cfg(feature = "graphql")]
#[tokio::test(flavor = "multi_thread")]
async fn stored_graphql_tools() {
    let server = fixture_server();
    let ds = server.state.get("t").unwrap();
    let sdl = "extend schema @rdf(vocab: \"http://ex.org/\") @prefix(name: \"ex\", iri: \"http://ex.org/\")\ntype Person { age: Int knows: [Person!]! }\n";
    let mut config = sparkles_graphql::Config::new(sdl.to_string());
    let install = |config: sparkles_graphql::Config| {
        ds.graphql
            .put(config, Default::default(), &|_, _, _| true)
            .unwrap();
    };
    install(config.clone());
    put_query(
        &ds,
        "older_than",
        json!({"language": "graphql", "description": "People older than an age",
               "query": "query($min: Int!, $ids: [ID!]) { allPerson(filter: { age: { gt: $min }, id: { in: $ids } }) { totalCount nodes { id } } }"}),
    );
    let mut c = Client::start(server.clone());
    let r = c.request(1, "tools/list", json!({"_meta": m()})).await;
    let tools = r["result"]["tools"].as_array().unwrap().clone();
    let tool = tools
        .iter()
        .find(|t| t["name"].as_str().unwrap().ends_with("older_than"))
        .unwrap_or_else(|| panic!("{r}"));
    let schema = &tool["inputSchema"];
    assert_eq!(schema["properties"]["min"]["type"], "integer", "{schema}");
    assert_eq!(schema["required"], json!(["min"]));
    assert!(schema["properties"]["maxBytes"].is_object(), "{schema}");
    assert!(
        tool["description"].as_str().unwrap().contains("GraphQL"),
        "{tool}"
    );
    let name = tool["name"].as_str().unwrap().to_string();
    let run = async |c: &mut Client, args: Value| -> Value {
        serde_json::from_str(&c.text(&name, args).await).unwrap()
    };
    let out = run(&mut c, json!({"min": 26})).await;
    assert_eq!(out["data"]["allPerson"]["totalCount"], 1, "{out}");
    let out = run(&mut c, json!({"min": 0, "ids": ["ex:bob"]})).await;
    assert_eq!(
        out["data"]["allPerson"]["nodes"],
        json!([{"id": "http://ex.org/bob"}]),
        "{out}"
    );
    config.persisted_only = true;
    install(config);
    let out = run(&mut c, json!({"min": 26})).await;
    assert_eq!(out["data"]["allPerson"]["totalCount"], 1, "{out}");
}

/// Save a stored query of `ds`.
fn put_query(ds: &crate::state::Dataset, name: &str, def: Value) {
    let d: sparkles::stored::Definition = serde_json::from_value(def).unwrap();
    ds.queries
        .put(
            name,
            d,
            sparkles::stored::Change::default(),
            sparkles::stored::Viewer::TRUSTED,
        )
        .unwrap();
}

/// `completion/complete` of argument `arg` of `reference`.
async fn complete(c: &mut Client, reference: Value, arg: &str, value: &str, ctx: Value) -> Value {
    let r = c
        .request(
            40,
            "completion/complete",
            json!({"_meta": m(), "ref": reference, "argument": {"name": arg, "value": value},
                   "context": {"arguments": ctx}}),
        )
        .await;
    r.get("result")
        .map_or(r.clone(), |res| res["completion"].clone())
}

#[tokio::test(flavor = "multi_thread")]
async fn completions() {
    let server = server_with(
        &[
            ("alpha", &[FIXTURE]),
            ("beta", &[FIXTURE]),
            ("other", &[CHAIN]),
        ],
        McpConfig::default(),
    );
    let alpha = server.state.get("alpha").unwrap();
    sparkles::sparql::update::update(
        &alpha.store,
        "INSERT DATA { GRAPH <http://ex.org/g/one> { <http://ex.org/x> <http://ex.org/y> 1 } GRAPH <http://ex.org/g/two> { <http://ex.org/x> <http://ex.org/y> 2 } GRAPH <http://other.org/g> { <http://ex.org/x> <http://ex.org/y> 3 } }",
        &sparkles::sparql::QueryOptions::default(),
    )
    .unwrap();
    put_query(
        &alpha,
        "older",
        json!({"query": "SELECT ?p WHERE { ?p <http://ex.org/age> ?a FILTER(?a >= ?min && ?a <= ?max) OPTIONAL { ?p <http://ex.org/label> ?label } }",
               "parameters": {"min": {"type": "integer"}, "max": {"type": "integer"}, "label": {"type": "string", "required": false}}}),
    );
    put_query(&alpha, "everything", json!({"query": "ASK { ?s ?p ?o }"}));
    let mut c = Client::start(server);
    let prompt = |name: &str| json!({"type": "ref/prompt", "name": name});
    // dataset names
    let r = complete(&mut c, prompt("explore_dataset"), "dataset", "", json!({})).await;
    assert_eq!(
        r,
        json!({"values": ["alpha", "beta", "other"], "total": 3, "hasMore": false})
    );
    let r = complete(&mut c, prompt("answer_question"), "dataset", "b", json!({})).await;
    assert_eq!(r["values"], json!(["beta"]));
    // resource templates
    let r = complete(
        &mut c,
        json!({"type": "ref/resource", "uri": "sparkles://{dataset}/schema"}),
        "dataset",
        "o",
        json!({}),
    )
    .await;
    assert_eq!(r["values"], json!(["other"]));
    // stored queries: only the datasets that have some, then their names
    let r = complete(&mut c, prompt("run_stored_query"), "dataset", "", json!({})).await;
    assert_eq!(r["values"], json!(["alpha"]));
    let r = complete(
        &mut c,
        json!({"type": "ref/resource", "uri": "sparkles://{dataset}/queries/{query}"}),
        "query",
        "",
        json!({"dataset": "alpha"}),
    )
    .await;
    assert_eq!(r["values"], json!(["everything", "older"]));
    // parameter names, leaving out those already given
    let ctx = json!({"dataset": "alpha", "query": "older"});
    let r = complete(
        &mut c,
        prompt("run_stored_query"),
        "arguments",
        "",
        ctx.clone(),
    )
    .await;
    assert_eq!(r["values"], json!(["label=", "max=", "min="]));
    let r = complete(
        &mut c,
        prompt("run_stored_query"),
        "arguments",
        "min=3, m",
        ctx,
    )
    .await;
    assert_eq!(r["values"], json!(["min=3, max="]));
    // named graphs, by the typed start of their IRI
    let ctx = json!({"dataset": "alpha"});
    let r = complete(
        &mut c,
        prompt("explore_dataset"),
        "graph",
        "http://ex.org/",
        ctx.clone(),
    )
    .await;
    assert_eq!(
        r["values"],
        json!(["http://ex.org/g/one", "http://ex.org/g/two"])
    );
    let r = complete(&mut c, prompt("explore_dataset"), "graph", "", ctx.clone()).await;
    assert_eq!(r["total"], 3);
    // prefixes
    let r = complete(&mut c, prompt("explain_term"), "term", "rd", ctx).await;
    assert_eq!(r["values"], json!(["rdf:", "rdfs:"]));
    // free text and unknown references
    let r = complete(
        &mut c,
        prompt("answer_question"),
        "question",
        "Who",
        json!({"dataset": "alpha"}),
    )
    .await;
    assert_eq!(r["values"], json!([]));
    let r = complete(&mut c, prompt("nope"), "dataset", "", json!({})).await;
    assert_eq!(r["error"]["code"], -32602, "{r}");
    let r = complete(&mut c, prompt("explore_dataset"), "query", "", json!({})).await;
    assert_eq!(r["error"]["code"], -32602, "{r}");

    // the new prompts and the stored-query resource
    let r = c
        .request(
            41,
            "prompts/get",
            json!({"_meta": m(), "name": "run_stored_query",
                   "arguments": {"dataset": "alpha", "query": "older", "arguments": "min=3"}}),
        )
        .await;
    let text = r["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(text.contains("with the tool alpha__older"), "{text}");
    assert!(text.contains("- max (integer, required)"), "{text}");
    assert!(text.contains("Use these arguments: min=3"), "{text}");
    let r = c
        .request(
            42,
            "resources/read",
            json!({"_meta": m(), "uri": "sparkles://alpha/queries/older"}),
        )
        .await;
    let q: Value =
        serde_json::from_str(r["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        (q["tool"].clone(), q["version"].clone()),
        (json!("alpha__older"), json!(1))
    );
    let r = c.request(43, "resources/list", json!({"_meta": m()})).await;
    let uris: Vec<&str> = r["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["uri"].as_str().unwrap())
        .collect();
    assert!(uris.contains(&"sparkles://alpha/queries/older"), "{uris:?}");
}

/// A server whose subscriptions look for changes every 20 ms.
fn quick_server() -> McpServer {
    server_with(
        &[("t", &[FIXTURE])],
        McpConfig {
            watch_interval: Duration::from_millis(20),
            ..McpConfig::default()
        },
    )
}

/// The next message that is not `notifications/subscriptions/acknowledged`.
async fn next_change(c: &mut Client) -> Value {
    loop {
        let v = c
            .recv_within(Duration::from_secs(10))
            .await
            .expect("no notification");
        if v["method"] != "notifications/subscriptions/acknowledged" {
            return v;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn subscriptions_listen() {
    let server = quick_server();
    let ds = server.state.get("t").unwrap();
    let mut c = Client::start(server.clone());
    c.send(
        json!({"jsonrpc": "2.0", "id": 9, "method": "subscriptions/listen", "params": {
        "_meta": m(),
        "notifications": {"toolsListChanged": true, "resourcesListChanged": true,
            "resourceSubscriptions": ["sparkles://t/schema", "sparkles://elsewhere/schema"]}}}),
    )
    .await;
    let ack = c.recv().await;
    assert_eq!(
        ack["method"], "notifications/subscriptions/acknowledged",
        "{ack}"
    );
    // the acknowledgment comes before the subscription takes its first look
    tokio::time::sleep(Duration::from_millis(200)).await;
    // a stored query added changes the tool list
    put_query(&ds, "everything", json!({"query": "ASK { ?s ?p ?o }"}));
    let n = next_change(&mut c).await;
    assert_eq!(n["method"], "notifications/tools/list_changed", "{n}");
    // a commit updates the schema resource
    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA { <http://ex.org/carol> a <http://ex.org/Person> }",
        &sparkles::sparql::QueryOptions::default(),
    )
    .unwrap();
    let n = next_change(&mut c).await;
    assert_eq!(n["method"], "notifications/resources/updated", "{n}");
    assert_eq!(n["params"]["uri"], "sparkles://t/schema");
    // a dataset created changes the resource list
    server.state.attach("u", DbType::Mem, None).unwrap();
    let n = next_change(&mut c).await;
    assert_eq!(n["method"], "notifications/resources/list_changed", "{n}");
    // the stored query removed: the tool list again
    ds.queries
        .delete("everything", None, sparkles::stored::Viewer::TRUSTED)
        .unwrap();
    let n = next_change(&mut c).await;
    assert_eq!(n["method"], "notifications/tools/list_changed", "{n}");
    // cancelled: no more notifications, and the stream's slot is free again
    c.send(
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 9}}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    put_query(&ds, "again", json!({"query": "ASK { ?s ?p ?o }"}));
    while let Some(v) = c.recv_within(Duration::from_millis(300)).await {
        assert_ne!(v["method"], "notifications/tools/list_changed", "{v}");
    }
    assert_eq!(
        server.shared.subscriptions.available_permits(),
        super::notify::MAX_SUBSCRIPTIONS
    );
    // the capabilities announce the notifications
    let r = c
        .request(10, "server/discover", json!({"_meta": m()}))
        .await;
    let caps = &r["result"]["capabilities"];
    assert_eq!(caps["tools"]["listChanged"], true, "{caps}");
    assert_eq!(caps["resources"]["subscribe"], true, "{caps}");
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_get_list_changes() {
    let server = quick_server();
    let ds = server.state.get("t").unwrap();
    let mut c = Client::start(server);
    let r = c
        .request(
            1,
            "initialize",
            json!({"protocolVersion": "2025-11-25", "capabilities": {},
                   "clientInfo": {"name": "t", "version": "1"}}),
        )
        .await;
    let caps = &r["result"]["capabilities"];
    assert_eq!(caps["tools"]["listChanged"], true, "{caps}");
    // the legacy era has no subscriptions to resources
    assert!(caps["resources"].get("subscribe").is_none(), "{caps}");
    c.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    put_query(&ds, "everything", json!({"query": "ASK { ?s ?p ?o }"}));
    let n = c
        .recv_within(Duration::from_secs(10))
        .await
        .expect("no notification");
    assert_eq!(n["method"], "notifications/tools/list_changed", "{n}");
}

/// `_meta` of a modern request from a client that supports tasks.
fn m_tasks() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {
            "extensions": {"io.modelcontextprotocol/tasks": {}}
        }
    })
}

/// Poll `tasks/get` until the task ends.
async fn finished(c: &mut Client, id: &str) -> Value {
    for i in 0..600 {
        let r = c
            .request(
                500 + i,
                "tasks/get",
                json!({"_meta": m_tasks(), "taskId": id}),
            )
            .await;
        let task = r["result"].clone();
        if ["completed", "failed", "cancelled"].contains(&task["status"].as_str().unwrap_or("")) {
            return task;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("task {id} did not end");
}

#[tokio::test(flavor = "multi_thread")]
async fn tasks() {
    let server = server_with(
        &[("t", &[&numbers(3000)])],
        McpConfig {
            task_after: Duration::from_millis(0),
            ..McpConfig::default()
        },
    );
    let mut c = Client::start(server.clone());
    // the extension is announced
    let r = c.request(1, "server/discover", json!({"_meta": m()})).await;
    assert!(
        r["result"]["capabilities"]["extensions"]["io.modelcontextprotocol/tasks"].is_object(),
        "{r}"
    );
    // Keep the query waiting until the task is returned, even if the planner
    // can answer this aggregate before the zero-duration timer is polled.
    let slots = server
        .shared
        .slots
        .acquire_many(server.cfg().max_concurrent as u32)
        .await
        .unwrap();
    let slow = "SELECT (COUNT(*) AS ?n) WHERE { ?a ex:v ?x . ?b ex:v ?y }";
    let r = c
        .request(
            2,
            "tools/call",
            json!({"_meta": m_tasks(), "name": "sparql_query", "arguments": {"query": slow}}),
        )
        .await;
    let res = &r["result"];
    assert_eq!(res["resultType"], "task", "{r}");
    let id = res["taskId"].as_str().unwrap().to_string();
    assert_eq!(res["status"], "working");
    drop(slots);
    let task = finished(&mut c, &id).await;
    assert_eq!(task["status"], "completed", "{task}");
    let text = task["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.ends_with("9000000"), "{text}");
    // a task stopped with tasks/cancel
    let slower = "SELECT * WHERE { ?a ex:v ?x . ?b ex:v ?y . ?c ex:v ?z }";
    let r = c
        .request(
            3,
            "tools/call",
            json!({"_meta": m_tasks(), "name": "sparql_query",
                   "arguments": {"query": slower, "exactTotal": true, "timeoutSeconds": 60}}),
        )
        .await;
    let id = r["result"]["taskId"].as_str().unwrap().to_string();
    let r = c
        .request(4, "tasks/cancel", json!({"_meta": m_tasks(), "taskId": id}))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let task = finished(&mut c, &id).await;
    assert_eq!(task["status"], "cancelled", "{task}");
    // the engine stopped: every slot is free again
    for _ in 0..100 {
        if server.shared.slots.available_permits() == server.cfg().max_concurrent {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        server.shared.slots.available_permits(),
        server.cfg().max_concurrent
    );
    // an unknown task
    let r = c
        .request(
            5,
            "tasks/get",
            json!({"_meta": m_tasks(), "taskId": "nope"}),
        )
        .await;
    assert_eq!(r["error"]["code"], -32602, "{r}");
    // a client without the extension gets the result itself
    let r = c
        .request(
            6,
            "tools/call",
            json!({"_meta": m(), "name": "sparql_query", "arguments": {"query": slow}}),
        )
        .await;
    assert_eq!(r["result"]["resultType"], "complete", "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn tasks_belong_to_their_caller() {
    let tasks = super::tasks::Tasks::default();
    let work = tokio::spawn(async { rmcp::model::CallToolResult::success(Vec::new()) });
    let task = tasks.start("alice".into(), work, Arc::default());
    assert!(tasks.get("alice", &task.task_id).is_ok());
    assert!(tasks.get("bob", &task.task_id).is_err());
    assert!(tasks.cancel("bob", &task.task_id).is_err());
}

/// The resources a client lists.
async fn resource_uris(c: &mut Client, id: u64) -> Vec<String> {
    let r = c.request(id, "resources/list", json!({"_meta": m()})).await;
    r["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["uri"].as_str().unwrap().to_string())
        .collect()
}

/// The memory review resource: listed for a dataset with memory settings, read as the
/// open items of the inbox, and updated for a subscriber when a count changes.
#[tokio::test(flavor = "multi_thread")]
async fn memory_review_resource() {
    let server = quick_server();
    let ds = server.state.get("t").unwrap();
    let uri = "sparkles://t/memory/review";
    let load = |n: u32| {
        let trig = format!(
            "<https://example.org/memory/agents/a/sessions/s{n}> {{
  <http://ex.org/ana> <http://ex.org/knows> <http://ex.org/p{n}> .
  <urn:r{n}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <http://ex.org/ana> <http://ex.org/knows> <http://ex.org/p{n}> )>> ;
     <http://www.w3.org/ns/prov#generatedAtTime> \"2026-10-08T12:00:00Z\"^^<http://www.w3.org/2001/XMLSchema#dateTime> .
}}"
        );
        ds.store
            .load(&[sparkles::io::Source::from_bytes(
                trig.into_bytes(),
                sparkles::io::RdfFormat::TriG,
                None,
            )])
            .unwrap();
    };
    let mut c = Client::start(server.clone());
    // without memory settings, no resource
    assert!(!resource_uris(&mut c, 1).await.contains(&uri.to_string()));
    crate::settings::store_runtime(
        &server.state,
        &ds,
        &crate::settings::MEMORY,
        &json!({"agentGraphs": ["https://example.org/memory/agents/*"]}),
    )
    .unwrap();
    load(1);
    super::memory::pending::refresh(&server.state, &ds, None);
    assert!(resource_uris(&mut c, 2).await.contains(&uri.to_string()));
    let r = c
        .request(3, "resources/read", json!({"_meta": m(), "uri": uri}))
        .await;
    let v: Value =
        serde_json::from_str(r["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(v["open"], 1, "{v}");
    assert_eq!(
        v["kinds"]["session"]["oldest"], "2026-10-08T12:00:00.000Z",
        "{v}"
    );
    // a subscriber hears of a new open item
    c.send(
        json!({"jsonrpc": "2.0", "id": 9, "method": "subscriptions/listen", "params": {
        "_meta": m(), "notifications": {"resourceSubscriptions": [uri]}}}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    load(2);
    super::memory::pending::refresh(&server.state, &ds, None);
    let n = next_change(&mut c).await;
    assert_eq!(n["method"], "notifications/resources/updated", "{n}");
    assert_eq!(n["params"]["uri"], uri);
}

#[cfg(feature = "reasoning")]
#[tokio::test(flavor = "multi_thread")]
async fn explain_inference() {
    const DATA: &str = r#"@prefix ex: <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:Cat rdfs:subClassOf ex:Animal . ex:tom a ex:Cat .
"#;
    let srv = server_with(&[("t", &[DATA])], McpConfig::default());
    srv.state
        .get("t")
        .unwrap()
        .dataset
        .reasoning()
        .run(&sparkles::reasoning::ReasonRequest::default())
        .unwrap();
    let mut c = Client::start(srv);
    let s = c
        .structured("explain_inference", json!({"triple": "ex:tom a ex:Animal"}))
        .await;
    assert_eq!(s["entailed"], true, "{s}");
    assert_eq!(s["source"], "materialized");
    assert_eq!(s["trees"][0]["rule"]["name"], "rdfs9");
    assert_eq!(
        s["summaries"][0],
        "ex:tom a ex:Animal because ex:tom a ex:Cat (asserted) and ex:Cat rdfs:subClassOf ex:Animal (asserted), by rdfs9"
    );
    let s = c
        .structured("explain_inference", json!({"triple": "ex:tom a ex:Plant"}))
        .await;
    assert_eq!(s["entailed"], false, "{s}");
    let why_not = c
        .structured(
            "explain_inference",
            json!({"triple":"ex:tom a ex:Animal","mode":"whyNot"}),
        )
        .await;
    assert_eq!(why_not["mode"], "whyNot");
    assert_eq!(why_not["entailed"], true);
    let missing = c
        .structured(
            "explain_inference",
            json!({"triple":"ex:tom a ex:Plant","mode":"whyNot","maxDepth":2,"maxHypotheses":3}),
        )
        .await;
    assert_eq!(missing["entailed"], false);
    assert!(
        !missing["hypotheses"].as_array().unwrap().is_empty(),
        "{missing}"
    );
    let empty = c
        .structured("why_empty", json!({"query":"ASK { ex:tom a ex:Plant }"}))
        .await;
    assert_eq!(empty["first"]["whyNot"]["mode"], "whyNot", "{empty}");
    let (t, _) = c
        .error("explain_inference", json!({"triple": "ex:tom a"}))
        .await;
    assert!(t.contains("does not parse"), "{t}");
}

#[cfg(feature = "reasoning")]
#[tokio::test(flavor = "multi_thread")]
async fn entailment_diff_reads_branch_states_without_writing() {
    let server = server_with(
        &[(
            "t",
            &[
                "@prefix ex:<http://ex.org/>. @prefix rdfs:<http://www.w3.org/2000/01/rdf-schema#>. ex:Manager rdfs:subClassOf ex:Employee.",
            ],
        )],
        McpConfig::default(),
    );
    let dataset = server.state.get("t").unwrap();
    dataset
        .dataset
        .create_branch("feature", &Default::default())
        .unwrap();
    let branch = dataset.dataset.branch("feature").unwrap();
    branch
        .load_str(
            "<http://ex.org/alice> a <http://ex.org/Manager>.",
            sparkles::io::RdfFormat::Turtle,
        )
        .unwrap();
    let head = dataset.store.snapshot().commit;
    let branch_head = branch.store().snapshot().commit;
    let mut client = Client::start(server);
    let result = client
        .structured(
            "entailment_diff",
            json!({"from":"main","to":"feature","profile":"rdfs-simple"}),
        )
        .await;
    assert_eq!(result["added"], 1, "{result}");
    assert_eq!(result["removed"], 0);
    assert_eq!(dataset.store.snapshot().commit, head);
    assert_eq!(branch.store().snapshot().commit, branch_head);
}

#[cfg(feature = "reasoning")]
#[tokio::test(flavor = "multi_thread")]
async fn review_adapters_entailment_diff_honors_the_effective_mcp_memory_ceiling() {
    // The request root fits under the MCP ceiling, and the diff does not.
    let cfg = McpConfig {
        query_memory_bytes: Some(512),
        ..Default::default()
    };
    let mut state = AppState::standalone(StoreOptions::default(), cfg.max_timeout);
    state.read_only = true;
    state.limits.query_memory_bytes = Some(1 << 30);
    let state = Arc::new(state);
    let dataset = state.attach("t", DbType::Mem, None).unwrap();
    load(&dataset, "<urn:s> <urn:p> <urn:o> .");
    let head = dataset.store.snapshot().commit;
    let mut client = Client::start(McpServer::new(state, cfg));
    let result = client
        .call(
            "entailment_diff",
            json!({"from":"head","to":"head","profile":"rules","rules":""}),
        )
        .await;
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(dataset.store.snapshot().commit, head);
}

/// `sparql_query` and `explain_query` take the query-time reasoning modes of the SPARQL
/// endpoints, with their profile and fact limit, and say what a query derived (spec F17
/// §2.1, §2.3).
#[cfg(feature = "reasoning")]
#[tokio::test(flavor = "multi_thread")]
async fn query_tools_take_query_time_reasoning() {
    const DATA: &str = r#"@prefix ex: <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:Cat rdfs:subClassOf ex:Animal . ex:tom a ex:Cat .
ex:kittenOf rdfs:subPropertyOf ex:childOf . ex:tom ex:kittenOf ex:mother .
"#;
    let srv = server_with(&[("t", &[DATA])], McpConfig::default());
    let dataset = srv.state.get("t").unwrap();
    let mut c = Client::start(srv);
    let q = "SELECT ?x { ?x a ex:Animal }";
    for mode in ["demand", "auto"] {
        let args = json!({"query":q, "reasoning":mode, "reasoningProfile":"rdfs-simple"});
        let checked = c.structured("check_query", args.clone()).await;
        assert_eq!(checked["ok"], true, "{checked}");
        let diagnosis = c.structured("why_empty", args).await;
        assert_eq!(diagnosis["empty"], false, "{diagnosis}");
    }
    let asserted = c
        .structured("why_empty", json!({"query": q, "reasoning":false}))
        .await;
    assert_eq!(asserted["empty"], true, "{asserted}");
    let t = c
        .text(
            "sparql_query",
            json!({"query": q, "reasoning": "demand", "reasoningProfile": "rdfs"}),
        )
        .await;
    assert!(t.contains("ex:tom"), "{t}");
    assert!(t.starts_with("# reasoning: demand; derived="), "{t}");
    let j = c
        .text(
            "sparql_query",
            json!({"query": q, "reasoning": "demand", "reasoningProfile": "rdfs", "format": "json"}),
        )
        .await;
    let j: Value = serde_json::from_str(&j).unwrap();
    assert!(
        j["reasoning"].as_str().unwrap().starts_with("demand;"),
        "{j}"
    );
    assert_eq!(j["rows"].as_array().unwrap().len(), 1, "{j}");
    // the asserted data alone has no animal, and says nothing of reasoning
    let t = c
        .text("sparql_query", json!({"query": q, "reasoning": false}))
        .await;
    assert!(!t.contains("ex:tom") && !t.contains("# reasoning"), "{t}");
    let (t, _) = c
        .error(
            "sparql_query",
            json!({"query": q, "reasoning": "sometimes"}),
        )
        .await;
    assert!(t.contains("reasoning must be"), "{t}");
    let (t, _) = c
        .error(
            "sparql_query",
            json!({"query": q, "reasoning": "demand", "reasoningProfile": "rdfs", "maxDerived": 0}),
        )
        .await;
    assert!(t.contains("maxDerived"), "{t}");
    let (t, _) = c
        .error(
            "sparql_query",
            json!({"query": q, "reasoning": false, "reasoningProfile": "rdfs"}),
        )
        .await;
    assert!(t.contains("reasoningProfile"), "{t}");
    let (t, _) = c
        .error(
            "sparql_query",
            json!({"query": q, "reasoning": "demand", "reasoningProfile": "no-such"}),
        )
        .await;
    assert!(t.contains("profile"), "{t}");
    let e = c
        .structured(
            "explain_query",
            json!({"query": q, "reasoning": "demand", "reasoningProfile": "rdfs"}),
        )
        .await;
    assert!(e["plan"].as_str().unwrap().contains("Derive"), "{e}");
    // over a fresh materialization `auto` reads it and derives nothing
    dataset
        .dataset
        .reasoning()
        .run(&sparkles::reasoning::ReasonRequest::default())
        .unwrap();
    let t = c
        .text("sparql_query", json!({"query": q, "reasoning": "auto"}))
        .await;
    assert!(t.contains("ex:tom") && !t.contains("# reasoning"), "{t}");
    for query in [q, "SELECT ?x { ?x ex:childOf ex:mother }"] {
        let args = json!({"query":query, "reasoning":"auto"});
        let checked = c.structured("check_query", args.clone()).await;
        assert_eq!(checked["ok"], true, "{checked}");
        assert!(
            checked["issues"]
                .as_array()
                .unwrap()
                .iter()
                .all(|issue| !matches!(
                    issue["code"].as_str(),
                    Some("unknown-class" | "unknown-predicate")
                )),
            "{checked}"
        );
        let diagnosis = c.structured("why_empty", args).await;
        assert_eq!(diagnosis["empty"], false, "{diagnosis}");
    }
    let missing = c
        .structured(
            "why_empty",
            json!({"query":"SELECT ?x { ex:mother ex:childOf ?x }","reasoning":"auto"}),
        )
        .await;
    assert_eq!(missing["empty"], true);
    assert_eq!(missing["first"]["issues"], json!([]), "{missing}");
}

/// The line that says what query-time reasoning derived counts toward `maxBytes`.
#[cfg(feature = "reasoning")]
#[tokio::test(flavor = "multi_thread")]
async fn the_reasoning_line_fits_max_bytes() {
    let mut data = String::from(
        "@prefix ex: <http://ex.org/> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
         ex:Cat rdfs:subClassOf ex:Animal .\n",
    );
    for i in 0..400 {
        data.push_str(&format!("ex:cat{i} a ex:Cat .\n"));
    }
    let srv = server_with(&[("t", &[data.as_str()])], McpConfig::default());
    let mut c = Client::start(srv);
    for (format, query) in [
        ("table", "SELECT ?x { ?x a ex:Animal }"),
        ("table", "ASK { ex:cat1 a ex:Animal }"),
        ("json", "SELECT ?x { ?x a ex:Animal }"),
    ] {
        let t = c
            .text(
                "sparql_query",
                json!({"query": query, "reasoning": "demand", "reasoningProfile": "rdfs",
                       "maxRows": 1000, "maxBytes": 1024, "format": format}),
            )
            .await;
        assert!(t.len() <= 1024, "{format} {query}: {} bytes", t.len());
        assert!(t.contains("demand; derived="), "{t}");
    }
}

#[test]
fn demo21_e4_profile_cancellation_and_result_budget() {
    let disabled = server_with(
        &[],
        McpConfig {
            disabled: ["find_paths".to_string()].into(),
            ..Default::default()
        },
    );
    for name in crate::mcp::composite::NAMES {
        assert!(!disabled.offers(name));
    }
    let server = server_with(
        &[("t", &[CHAIN])],
        McpConfig {
            only: Some(["explain_path".to_owned()].into()),
            max_bytes: 100,
            ..Default::default()
        },
    );
    assert!(server.offers("explain_path"));
    assert!(!server.offers("recommend"));
    assert!(!server.offers("shape_template"));
    let rejected = |cancelled| {
        let mut call = Call {
            arrived: Instant::now(),
            cancel: Arc::new(AtomicBool::new(cancelled)),
            request_id: "demo21".into(),
            principal: Principal::local(),
            headers: None,
            held: None,
            grant: None,
            preparation: None,
            stored_writes: None,
        };
        server
            .run_now(
                "explain_path",
                json!({"source":"ex:a","target":"ex:c"})
                    .as_object()
                    .unwrap()
                    .clone(),
                &mut call,
            )
            .err()
            .unwrap()
    };
    assert_eq!(rejected(true).code.as_ref(), "cancelled");
    assert_eq!(rejected(false).code.as_ref(), "budget-result-bytes");
}

#[test]
fn demo21_e4_bounded_paths_keep_other_components_and_full_iris() {
    let long = format!("urn:e4:{}", "b".repeat(510));
    let mut graph = format!(
        r#"
        <urn:e4:a> <urn:e4:next> <{long}> ; <urn:e4:vec> "[1,0]"^^<urn:x-sparkles:vector> .
        <{long}> <urn:e4:next> <urn:e4:0> ; <urn:e4:vec> "[0.9,0.1]"^^<urn:x-sparkles:vector> .
        <urn:e4:6> <urn:e4:vec> "[0.7,0.3]"^^<urn:x-sparkles:vector> .
        <urn:e4:12> <urn:e4:next> <urn:e4:a> .
    "#
    );
    for i in 0..12 {
        graph.push_str(&format!(
            "<urn:e4:{i}> <urn:e4:next> <urn:e4:{}> .\n",
            i + 1
        ));
    }
    let server = server_with(&[("t", &[&graph])], McpConfig::default());
    let run = |tool: &str, mut args: Value| {
        let mut call = Call {
            arrived: Instant::now(),
            cancel: Arc::new(AtomicBool::new(false)),
            request_id: "bounded".into(),
            principal: Principal::local(),
            headers: None,
            held: None,
            grant: None,
            preparation: None,
            stored_writes: None,
        };
        server.prepare_call(&mut call).unwrap();
        args["source"] = json!("urn:e4:a");
        args["predicates"] = json!(["urn:e4:next"]);
        args["limit"] = json!(20);
        let value = crate::mcp::tools::Tools {
            server: &server,
            call: &call,
        }
        .composite_with_limit(tool, args.as_object().unwrap().clone(), 4)
        .unwrap()
        .into_json_value();
        assert_eq!(value["status"], "partial", "{value}");
        value
    };
    let impact = run("impact_analysis", json!({}));
    assert_eq!(impact["paths"]["visitLimitReached"], true, "{impact}");
    assert!(
        !impact["reachability"]["rows"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let explain = run("explain_path", json!({"target":long}));
    assert_eq!(explain["forward"]["paths"][0]["length"], 1, "{explain}");
    assert_eq!(explain["reverse"]["visitLimitReached"], true, "{explain}");
    let rec = run("recommend", json!({"vectorPredicate":"urn:e4:vec"}));
    let hits = &rec["recommendations"];
    assert_eq!(hits[0]["iri"], format!("<{long}>"));
    assert_eq!(hits[0]["connection"]["paths"][0]["length"], 1, "{hits}");
    assert_eq!(hits[1]["connection"]["visitLimitReached"], true, "{hits}");
}

#[test]
fn demo21_e4_memory_and_deadline_fail_the_whole_composition() {
    for expired in [false, true] {
        let server = server_with(
            &[("t", &[CHAIN])],
            McpConfig {
                query_memory_bytes: Some(if expired { 1 << 24 } else { 1 }),
                ..Default::default()
            },
        );
        let mut call = Call {
            arrived: Instant::now(),
            cancel: Arc::new(AtomicBool::new(false)),
            request_id: "fatal".into(),
            principal: Principal::local(),
            headers: None,
            held: None,
            grant: None,
            preparation: None,
            stored_writes: None,
        };
        if expired {
            call.arrived -= std::time::Duration::from_secs(65);
        }
        let err = server
            .run_now(
                "explain_path",
                json!({"source":"ex:a","target":"ex:c"})
                    .as_object()
                    .unwrap()
                    .clone(),
                &mut call,
            )
            .err()
            .unwrap();
        assert_eq!(
            err.code.as_ref(),
            if expired { "timeout" } else { "budget-memory" }
        );
    }
}
