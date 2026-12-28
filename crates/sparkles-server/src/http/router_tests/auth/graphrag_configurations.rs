//! Named GraphRAG report configurations for distinct audiences (spec C22b): their
//! principals, projections, guards and review histories stay apart on every route, and
//! the names of hidden ones do not show.

use super::graphrag::build_helpers;
use super::*;
use crate::models::mock;
use serde_json::{Value, json};

const EXTERNAL: &str = "urn:x-sparkles:graphrag:external";
const INTERNAL: &str = "urn:x-sparkles:graphrag:internal";

/// `tadmin` administers the dataset, `twrite` writes it without restrictions, `tint`
/// reads the public and the internal graph and `tpub` the public one only. The last two
/// may read every reports graph that the guard proves for them.
fn users() -> String {
    let reader = |name: &str, graphs: &str| {
        format!(
            r#"
[[users]]
name = "{name}"
password = "{pw}"
[[users.grants]]
dataset = "rag"
level = "read"
graphs = [{graphs}, "urn:x-sparkles:graphrag:*"]
"#,
            pw = user_pw(name)
        )
    };
    format!(
        r#"
[[users]]
name = "tadmin"
password = "{admin}"
datasets = {{ rag = "admin" }}

[[users]]
name = "twrite"
password = "{write}"
datasets = {{ rag = "write" }}
{int}{public}"#,
        admin = user_pw("tadmin"),
        write = user_pw("twrite"),
        int = reader("tint", r#""urn:g:pub", "urn:g:int""#),
        public = reader("tpub", r#""urn:g:pub""#),
    )
}

/// Four people who know each other in the public graph, and four in the internal one.
fn data() -> String {
    let mut t = String::new();
    for (g, c) in [("pub", "public"), ("int", "secret")] {
        t.push_str(&format!("<urn:g:{g}> {{\n"));
        for i in 0..4 {
            t.push_str(&format!(
                "<http://ex/{c}{i}> <http://www.w3.org/2000/01/rdf-schema#label> \"{c} {i}\" .\n"
            ));
            for j in (i + 1)..4 {
                t.push_str(&format!(
                    "<http://ex/{c}{i}> <http://ex/knows> <http://ex/{c}{j}> .\n"
                ));
            }
        }
        t.push_str("}\n");
    }
    t
}

fn entry(principal: &str, reports: &str) -> Value {
    json!({
        "principal": principal,
        // each principal's grants narrow the same projection
        "projection": { "graphs": ["urn:g:*"] },
        "levels": 1,
        "minCommunitySize": 3,
        "reportsGraph": reports,
    })
}

fn configurations(default: &str) -> Value {
    json!({
        "defaultConfiguration": default,
        "configurations": {
            "external": entry("tpub", EXTERNAL),
            "internal": entry("tint", INTERNAL),
        }
    })
}

struct Rag {
    s: AuthServer,
    mock: mock::MockModel,
}

impl Rag {
    fn new() -> Rag {
        let s = build_with_dataset(
            users(),
            "rag",
            DbType::Persistent,
            &data(),
            oxrdfio::RdfFormat::TriG,
        );
        let mock = mock::MockModel::start(|r, _| (200, mock::openai(&build_helpers::answer(r))));
        s.state
            .models
            .store(Some(mock_models(&mock.url(), "p", &["community"], true)));
        let ds = s.state.get("rag").unwrap();
        crate::settings::store_runtime(
            &s.state,
            &ds,
            &crate::settings::ASSISTANT,
            &json!({ "send": "rows" }),
        )
        .unwrap();
        Rag { s, mock }
    }

    async fn req(
        &self,
        user: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, String) {
        let r = call(
            &self.s.app,
            method,
            path,
            &[
                ("authorization", &b(user)),
                ("content-type", "application/json"),
            ],
            &body.map(|v| v.to_string()).unwrap_or_default(),
        )
        .await;
        (r.status, r.text().to_string())
    }

    async fn json(&self, user: &str, method: &str, path: &str, body: Option<Value>) -> Value {
        let (s, t) = self.req(user, method, path, body).await;
        assert!(s.is_success(), "{user} {method} {path}: {s} {t}");
        serde_json::from_str(&t).unwrap()
    }

    async fn configure(&self, v: Value) -> Value {
        self.json(
            "tadmin",
            "PUT",
            "/api/v1/datasets/rag/settings/graphrag",
            Some(v),
        )
        .await
    }

    /// Run to the end, and return the task with the prompts it sent.
    async fn run(&self, what: &str) -> (crate::state::Task, Vec<String>) {
        let before = self.mock.requests().len();
        let t = self
            .json(
                "tadmin",
                "POST",
                &format!("/api/v1/datasets/rag/ai/graphrag/{what}"),
                Some(json!({ "confirm": true })),
            )
            .await;
        let t = wait_task(&self.s.state, t["id"].as_str().unwrap()).await;
        let sent = self.mock.requests()[before..]
            .iter()
            .map(mock::prompt_of)
            .collect();
        (t, sent)
    }

    async fn communities(&self, user: &str, config: &str) -> Vec<Value> {
        let v = self
            .json(
                user,
                "GET",
                &format!("/api/v1/datasets/rag/ai/graphrag/communities?config={config}"),
                None,
            )
            .await;
        v["communities"].as_array().unwrap().clone()
    }
}

/// C22b A1 to A3: one dataset has reports for two audiences. Each run reads as its own
/// principal, a caller sees only the reports whose sources they may read, and a hidden
/// configuration answers as one that does not exist.
#[tokio::test(flavor = "multi_thread")]
async fn audiences_read_only_their_own_reports() {
    let f = Rag::new();
    f.configure(configurations("external")).await;
    let (t, sent) = f.run("build").await;
    assert_eq!(t.state, "done", "{t:?}");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent.iter()
            .all(|p| p.contains("public") && !p.contains("secret")),
        "{sent:?}"
    );
    let (t, sent) = f.run("build?config=internal").await;
    assert_eq!(t.state, "done", "{t:?}");
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent.iter().any(|p| p.contains("secret")), "{sent:?}");

    // the communities of the two are distinct, even over the same members
    let ext = f.communities("tint", "external").await;
    let int = f.communities("tint", "internal").await;
    assert_eq!((ext.len(), int.len()), (1, 2));
    assert!(int.iter().all(|c| c["iri"] != ext[0]["iri"]));

    let st = f
        .json("tint", "GET", "/api/v1/datasets/rag/ai/graphrag", None)
        .await;
    assert_eq!(st["configuration"]["name"], "external", "{st}");
    assert_eq!(st["configurations"].as_array().unwrap().len(), 2, "{st}");
    let st = f
        .json("tpub", "GET", "/api/v1/datasets/rag/ai/graphrag", None)
        .await;
    assert_eq!(st["available"], true, "{st}");
    let names: Vec<&str> = st["configurations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["external"], "{st}");

    // hidden and missing answer alike on every route, whatever the caller asks
    let c = enc(int[0]["iri"].as_str().unwrap());
    let r = int[0]["report"]["iri"].clone();
    for (method, path, body) in [
        ("GET", String::new(), None),
        ("GET", "/communities".into(), None),
        ("GET", format!("/community?iri={c}"), None),
        (
            "POST",
            "/memberships".into(),
            Some(json!({ "nodes": ["http://ex/secret0"] })),
        ),
        (
            "POST",
            "/review".into(),
            Some(json!({ "report": r, "status": "reviewed" })),
        ),
        ("POST", "/build".into(), Some(json!({}))),
        ("POST", "/confirm".into(), Some(json!({ "task": "1" }))),
    ] {
        let sep = if path.contains('?') { '&' } else { '?' };
        let at = |name: &str| format!("/$/graphrag/rag{path}{sep}config={name}");
        let hidden = f.req("tpub", method, &at("internal"), body.clone()).await;
        let none = f.req("tpub", method, &at("nosuch"), body).await;
        // all but the number of the request
        let answer = |(s, t): &(StatusCode, String)| {
            let mut v: Value = serde_json::from_str(t).unwrap();
            if let Some(m) = v.as_object_mut() {
                m.remove("requestId");
            }
            (*s, v.to_string())
        };
        assert_eq!(answer(&hidden), answer(&none), "{method} {path}");
        for word in ["internal", "secret", INTERNAL] {
            assert!(!hidden.1.contains(word), "{method} {path}: {}", hidden.1);
        }
    }
    // nor do the settings name them
    let (s, _) = f
        .req(
            "tpub",
            "GET",
            "/api/v1/datasets/rag/settings/graphrag",
            None,
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, all) = f
        .req("tpub", "GET", "/api/v1/datasets/rag/settings", None)
        .await;
    assert!(
        s == StatusCode::FORBIDDEN || !all.contains("internal"),
        "{all}"
    );
    // the graph itself stays guarded in SPARQL
    let q = |g: &str| {
        format!(
            "/rag/sparql?query={}",
            enc(&format!(
                "SELECT (COUNT(*) AS ?n) {{ GRAPH <{g}> {{ ?s ?p ?o }} }}"
            ))
        )
    };
    let count = |user: &'static str, g: &'static str| {
        let f = &f;
        async move {
            let r = call(
                &f.s.app,
                "GET",
                &q(g),
                &[("authorization", &b(user)), ("accept", "text/csv")],
                "",
            )
            .await;
            r.text()
                .lines()
                .nth(1)
                .unwrap()
                .trim()
                .parse::<u64>()
                .unwrap()
        }
    };
    assert_eq!(count("tpub", INTERNAL).await, 0);
    assert!(count("tpub", EXTERNAL).await > 0);
    assert!(count("tint", INTERNAL).await > 0);
}

/// The default is explicit: a caller who may not read it gets no other configuration in
/// its place, and only an administrator starts or manages runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_hidden_default_is_not_replaced() {
    let f = Rag::new();
    f.configure(configurations("internal")).await;
    f.run("build").await;
    f.run("build?config=external").await;
    let st = f
        .json("tpub", "GET", "/api/v1/datasets/rag/ai/graphrag", None)
        .await;
    assert_eq!(st["available"], false, "{st}");
    assert_eq!(
        (&st["reportsGraph"], &st["enabled"]),
        (&json!(""), &json!(false))
    );
    assert!(st.get("configuration").is_none(), "{st}");
    let v = f
        .json(
            "tpub",
            "GET",
            "/api/v1/datasets/rag/ai/graphrag/communities",
            None,
        )
        .await;
    assert_eq!(v, json!({ "available": false, "communities": [] }));
    assert_eq!(f.communities("tpub", "external").await.len(), 1);
    // the inbox reads the default configuration and names it only where it is proven
    let (_, inbox) = f.req("tpub", "GET", "/$/evidence/rag/inbox", None).await;
    assert!(!inbox.contains(INTERNAL), "{inbox}");

    for user in ["tint", "twrite"] {
        for route in ["build", "refresh", "confirm", "migrate"] {
            let (s, t) = f
                .req(
                    user,
                    "POST",
                    &format!("/api/v1/datasets/rag/ai/graphrag/{route}?config=external"),
                    Some(json!({})),
                )
                .await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{user} {route}: {t}");
        }
    }
    let (s, t) = f
        .req(
            "tadmin",
            "GET",
            "/api/v1/datasets/rag/ai/graphrag?config=nosuch",
            None,
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{t}");
    assert!(t.contains("unknown-configuration"), "{t}");
}

/// A review of one configuration's report changes no other configuration, and a later
/// refresh of either keeps both histories.
#[tokio::test(flavor = "multi_thread")]
async fn review_histories_stay_apart() {
    let f = Rag::new();
    f.configure(configurations("external")).await;
    f.run("build").await;
    f.run("build?config=internal").await;
    let ext = f.communities("tadmin", "external").await;
    let int = f.communities("tadmin", "internal").await;
    let report = ext[0]["report"]["iri"].clone();
    let review = |q: &'static str, body: Value| {
        let f = &f;
        async move {
            let path = format!("/api/v1/datasets/rag/ai/graphrag/review{q}");
            f.req("twrite", "POST", &path, Some(body)).await
        }
    };
    // the report of one configuration is not one of the other's
    let body = json!({ "report": report, "title": "Edited" });
    let (s, _) = review("?config=internal", body.clone()).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, t) = review("", body).await;
    assert_eq!(s, StatusCode::OK, "{t}");
    let rejected = int[0]["report"]["iri"].clone();
    let body = json!({ "report": rejected, "status": "rejected" });
    let (s, t) = review("?config=internal", body).await;
    assert_eq!(s, StatusCode::OK, "{t}");

    for what in ["refresh", "refresh?config=internal"] {
        let (t, sent) = f.run(what).await;
        assert_eq!((t.state.as_str(), sent.len()), ("done", 0), "{t:?}");
    }
    let counts = |v: &Value| {
        ["unreviewed", "reviewed", "rejected"].map(|s| v["reports"][s].as_u64().unwrap())
    };
    let st = f
        .json("tadmin", "GET", "/api/v1/datasets/rag/ai/graphrag", None)
        .await;
    assert_eq!(counts(&st), [0, 1, 0], "{st}");
    let st = f
        .json(
            "tadmin",
            "GET",
            "/api/v1/datasets/rag/ai/graphrag?config=internal",
            None,
        )
        .await;
    assert_eq!(counts(&st), [1, 0, 1], "{st}");
    let now = f.communities("tadmin", "external").await;
    assert_eq!(now[0]["report"]["title"], "Edited");
    assert_eq!(now[0]["iri"], ext[0]["iri"]);
}

/// A dataset with one configuration keeps its files and answers, and its migration keeps
/// its reports, its state and what the day has used (spec C22b §5, A5).
#[tokio::test(flavor = "multi_thread")]
async fn a_migration_keeps_reports_state_and_charges() {
    let f = Rag::new();
    let mut single = entry("tint", "urn:x-sparkles:graphrag:reports");
    single["enabled"] = true.into();
    f.configure(single).await;
    let db =
        f.s.state
            .get("rag")
            .unwrap()
            .store
            .root()
            .unwrap()
            .to_path_buf();
    let version = |file: &str| {
        let v: Value = serde_json::from_slice(&std::fs::read(db.join(file)).unwrap()).unwrap();
        v["version"].as_u64().or(v["format"].as_u64())
    };
    f.run("build").await;
    // what an older release wrote is what this one still writes
    assert_eq!(version("graphrag.json"), Some(1));
    assert_eq!(version("graphrag/state.json"), Some(3));
    assert_eq!(version("graphrag/ledger.json"), Some(1));
    let before = f
        .json("tadmin", "GET", "/api/v1/datasets/rag/ai/graphrag", None)
        .await;
    for k in ["configuration", "configurations"] {
        assert!(before.get(k).is_none(), "{before}");
    }
    assert!(before["budget"].get("configuration").is_none(), "{before}");
    // the single form reads as the configuration `default`
    let named = f
        .json(
            "tadmin",
            "GET",
            "/api/v1/datasets/rag/ai/graphrag?config=default",
            None,
        )
        .await;
    assert_eq!(named["reports"], before["reports"]);

    let state = std::fs::read(db.join("graphrag/state.json")).unwrap();
    let m = f
        .json(
            "tadmin",
            "POST",
            "/api/v1/datasets/rag/ai/graphrag/migrate",
            Some(json!({})),
        )
        .await;
    assert_eq!(m["migrated"], true, "{m}");
    assert_eq!(m["configurations"][0]["name"], "default", "{m}");
    assert_eq!(version("graphrag.json"), Some(2));
    assert_eq!(
        std::fs::read(db.join("graphrag/state.json")).unwrap(),
        state
    );
    let after = f
        .json("tadmin", "GET", "/api/v1/datasets/rag/ai/graphrag", None)
        .await;
    for k in ["reports", "levels", "lastBuild", "reportsGraph"] {
        assert_eq!(after[k], before[k], "{k}: {after}");
    }
    assert_eq!(after["budget"]["usedToday"], before["budget"]["usedToday"]);
    assert_eq!(
        after["budget"]["configuration"]["usedToday"],
        before["budget"]["usedToday"]
    );
    // nothing changed, so a refresh sends nothing, and it records the configuration
    let (t, sent) = f.run("refresh").await;
    assert_eq!((t.state.as_str(), sent.len()), ("done", 0), "{t:?}");
    assert_eq!(version("graphrag/state.json"), Some(4));
    let m = f
        .json(
            "tadmin",
            "POST",
            "/api/v1/datasets/rag/ai/graphrag/migrate",
            Some(json!({})),
        )
        .await;
    assert_eq!(m["migrated"], false, "{m}");

    // a second configuration has a state of its own, under its identity
    let cur = f
        .json(
            "tadmin",
            "GET",
            "/api/v1/datasets/rag/settings/graphrag",
            None,
        )
        .await;
    let mut v = cur["effective"].clone();
    v["configurations"]["external"] = entry("tpub", EXTERNAL);
    let r = f.configure(v).await;
    let id = r["configurations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "external")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.run("build?config=external").await;
    let own = format!("graphrag/configurations/{id}/state.json");
    assert_eq!(version(&own), Some(4));
    assert_eq!(version("graphrag/ledger.json"), Some(2));

    // a state of an unknown version stops its own configuration only, and stays
    std::fs::write(db.join(&own), r#"{"version": 99}"#).unwrap();
    let (t, sent) = f.run("refresh?config=external").await;
    assert_eq!((t.state.as_str(), sent.len()), ("failed", 0), "{t:?}");
    assert_eq!(version(&own), Some(99));
    let (t, _) = f.run("refresh").await;
    assert_eq!(t.state, "done", "{t:?}");
}

/// The overview's reason for withheld reports follows the caller's coverage of the graph that
/// the default configuration names, not of the built-in one, and a caller without coverage
/// cannot tell a withheld graph from any other that is closed to them.
#[tokio::test(flavor = "multi_thread")]
async fn a_withheld_overview_follows_the_coverage_of_its_own_graph() {
    const BUILT_IN: &str = "urn:x-sparkles:graphrag:reports";
    const KEPT: &str = "urn:x-sparkles:graphrag:kept";
    const ABSENT: &str = "urn:x-sparkles:graphrag:absent";
    let top = || json!({ "by": { "reports": {} } });
    let named = |graph: &str| json!({ "by": { "reports": { "graph": graph } } });
    // the default configuration has a graph of its own, and the other one the built-in graph;
    // `tpub` is proven for the reports of `external` only, and `tint` for both
    for (default, other, own, reason) in [
        ("internal", "external", INTERNAL, "access"),
        ("external", "internal", EXTERNAL, "none"),
    ] {
        let f = Rag::new();
        let mut v = configurations(default);
        v["configurations"][other]["reportsGraph"] = json!(BUILT_IN);
        f.configure(v).await;
        for what in ["build".to_string(), format!("build?config={other}")] {
            let (t, _) = f.run(&what).await;
            assert_eq!(t.state, "done", "{default}, {what}: {t:?}");
        }
        let ds = f.s.state.get("rag").unwrap();
        let write = |text: String| {
            sparkles::sparql::update::update(&ds.store, &text, &Default::default()).unwrap();
        };
        let ask = |user: &'static str, body: Value| {
            let f = &f;
            async move {
                f.json(
                    user,
                    "POST",
                    "/api/v1/datasets/rag/graph/groups",
                    Some(body),
                )
                .await
            }
        };
        write(format!("COPY <{own}> TO <{KEPT}>"));
        // which graphs each of the two is proven for
        for (user, body, shown) in [
            ("tint", top(), true),
            ("tint", named(BUILT_IN), true),
            ("tpub", top(), reason == "none"),
            ("tpub", named(BUILT_IN), reason == "access"),
        ] {
            let a = ask(user, body.clone()).await;
            assert_eq!(a["available"], shown, "{default}, {user}, {body}: {a}");
        }
        let id = ask("tint", top()).await["groups"][0]["id"].clone();
        assert!(id.is_string());

        // a record of another owner withholds the graph and leaves its footprints covered
        write(format!(
            "INSERT DATA {{ GRAPH <{own}> {{ <urn:somebody> <{}> \"{}\" }} }}",
            crate::graphrag::guard::gr("reportConfiguration"),
            "6f1f3c1e-5d0b-4c39-9a55-0d7a6e1c2b3f"
        ));
        let requests = [top(), named(own), json!({ "within": { "group": id } })];
        for (user, expected) in [("tadmin", "none"), ("tint", "none"), ("tpub", reason)] {
            for body in &requests {
                let a = ask(user, body.clone()).await;
                let at = format!("{default}, {user}, {body}: {a}");
                assert_eq!(a["available"], false, "{at}");
                assert_eq!(a["unavailable"], expected, "{at}");
                assert_eq!(
                    a["within"],
                    json!({ "reports": { "level": 0 }, "size": 0 }),
                    "{at}"
                );
                assert!(!a.to_string().contains(own), "{at}");
            }
        }
        // the copy is not covered by a footprint, and the last graph does not exist
        let mut closed = vec![named(KEPT), named(ABSENT)];
        if reason == "access" {
            closed.extend(requests);
        } else {
            closed.push(named(BUILT_IN));
        }
        let first = ask("tpub", closed[0].clone()).await;
        assert_eq!(first["unavailable"], "access", "{default}: {first}");
        for body in &closed[1..] {
            let a = ask("tpub", body.clone()).await;
            assert_eq!(a.to_string(), first.to_string(), "{default}, {body}");
        }
    }
}

/// The interfaces that take no configuration yet read the default one, and refuse a
/// `config` instead of ignoring it.
#[tokio::test(flavor = "multi_thread")]
async fn other_interfaces_read_the_default_and_refuse_a_selection() {
    let f = Rag::new();
    f.configure(configurations("external")).await;
    f.run("build").await;
    f.run("build?config=internal").await;
    let server = crate::mcp::McpServer::new(f.s.state.clone(), crate::mcp::McpConfig::default());
    let tool = |name: &str, args: Value| {
        let mut call = crate::mcp::Call {
            arrived: std::time::Instant::now(),
            cancel: Default::default(),
            request_id: "t".into(),
            principal: f
                .s
                .auth()
                .user_principal("tint")
                .unwrap()
                .with_guard(f.s.state.graphrag_guard.clone(), f.s.state.access_epoch()),
            headers: None,
            held: None,
            grant: None,
            preparation: None,
            stored_writes: None,
        };
        let Value::Object(mut m) = args else {
            unreachable!()
        };
        m.insert("dataset".into(), "rag".into());
        server
            .run_now(name, m, &mut call)
            .map(|o| o.into_json_value())
    };
    let v = tool("community_reports", json!({})).unwrap();
    assert_eq!(v["reports"].as_array().unwrap().len(), 1, "{v}");
    for (name, args) in [
        ("community_reports", json!({ "config": "internal" })),
        ("recall", json!({ "query": "x", "config": "internal" })),
    ] {
        assert!(tool(name, args).is_err(), "{name}");
    }
}
