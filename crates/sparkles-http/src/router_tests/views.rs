//! Incremental views and live queries over HTTP (spec F13 §2).

use super::*;
use futures_util::StreamExt;

const TEAM: &str = "PREFIX ex: <http://example.org/> SELECT ?who (COUNT(?x) AS ?n) WHERE { ?who a ?x } GROUP BY ?who";

fn req(method: &str, uri: &str, body: &str) -> Request<Body> {
    json_req(method, uri, body)
}

#[tokio::test]
async fn views_are_defined_read_and_removed() {
    let s = server();
    let body = serde_json::json!({ "query": TEAM }).to_string();
    let r = send(&s.app, req("PUT", "/$/views/ds/types", &body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let j = r.json();
    assert!(j["plan"].is_object(), "{j}");
    assert!(j["task"].is_string());
    // a read waits for the first evaluation
    let q = "PREFIX view: <urn:x-sparkles:view#> SELECT ?who ?n WHERE { SERVICE view:read { [] view:name \"types\" ; view:bind ?who, ?n } } ORDER BY ?who";
    let r = send(
        &s.app,
        Request::get(format!("/ds/sparql?query={}", enc(q)))
            .header("accept", "application/sparql-results+json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let rows = r.json()["results"]["bindings"].as_array().unwrap().len();
    assert_eq!(rows, 2, "{}", r.text());
    let r = send(&s.app, req("GET", "/$/views/ds", "")).await;
    let j = r.json();
    assert_eq!(j["views"][0]["name"], "types");
    assert_eq!(j["views"][0]["state"], "current", "{j}");
    let r = send(&s.app, req("GET", "/$/views/ds/types", "")).await;
    assert_eq!(r.json()["columns"], serde_json::json!(["who", "n"]));
    let r = send(&s.app, req("POST", "/$/views/ds/types/rebuild", "")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let r = send(&s.app, req("DELETE", "/$/views/ds/types", "")).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = send(&s.app, req("GET", "/$/views/ds/types", "")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["code"], "view-not-found");
}

#[tokio::test]
async fn views_refuse_what_they_cannot_keep() {
    let s = server();
    for (body, code) in [
        (
            serde_json::json!({ "query": "SELECT (NOW() AS ?t) WHERE {}" }),
            "not-incremental",
        ),
        (
            serde_json::json!({ "query": TEAM, "mode": "graph" }),
            "unsupported-option",
        ),
        (
            serde_json::json!({ "query": TEAM, "keepCommits": 5 }),
            "unsupported-option",
        ),
    ] {
        let r = send(&s.app, req("PUT", "/$/views/ds/v", &body.to_string())).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
        assert_eq!(r.json()["code"], code, "{}", r.text());
    }
    let r = send(
        &s.app,
        req(
            "PUT",
            "/$/views/ds/v",
            r#"{"query":"SELECT * {}","colour":1}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let q = "PREFIX view: <urn:x-sparkles:view#> SELECT * WHERE { SERVICE view:read { [] view:name \"nope\" ; view:bind ?x } }";
    let r = send(
        &s.app,
        Request::get(format!("/ds/sparql?query={}", enc(q)))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

/// The next event's type, data and optional checkpoint.
async fn next(
    body: &mut axum::body::BodyDataStream,
    buf: &mut String,
) -> (String, String, Option<String>) {
    loop {
        if let Some(end) = buf.find("\n\n") {
            let ev: String = buf.drain(..end + 2).collect();
            let field = |k: &str| {
                ev.lines()
                    .filter_map(|l| l.strip_prefix(k))
                    .map(|v| v.strip_prefix(' ').unwrap_or(v))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if !field("event:").is_empty() {
                let id = ev.lines().find_map(|l| l.strip_prefix("id:"));
                return (
                    field("event:"),
                    field("data:"),
                    id.map(|v| v.trim().to_string()),
                );
            }
            continue;
        }
        let chunk = tokio::time::timeout(Duration::from_secs(10), body.next())
            .await
            .expect("an event within 10 s")
            .expect("the stream is open")
            .unwrap();
        buf.push_str(&String::from_utf8_lossy(&chunk));
    }
}

#[tokio::test]
async fn live_queries_stream_snapshots_and_diffs() {
    let s = server();
    let q = "PREFIX ex: <http://example.org/> SELECT ?p WHERE { ?p a ex:Person }";
    let res = s
        .app
        .clone()
        .oneshot(
            Request::get(format!("/ds/live?query={}", enc(q)))
                .header("accept", "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let mut body = res.into_body().into_data_stream();
    let mut buf = String::new();
    let (ev, data, id) = next(&mut body, &mut buf).await;
    assert_eq!(ev, "snapshot");
    let j: J = serde_json::from_str(&data).unwrap();
    assert_eq!(j["vars"], serde_json::json!(["p"]));
    assert_eq!(j["rows"].as_array().unwrap().len(), 1, "{j}");
    assert_eq!(j["more"], false);
    let start = j["commit"].as_u64().unwrap();
    assert_eq!(id, Some(start.to_string()));
    s.state
        .get("ds")
        .unwrap()
        .dataset
        .update("PREFIX ex: <http://example.org/> INSERT DATA { ex:erin a ex:Person }")
        .unwrap();
    let (ev, data, id) = next(&mut body, &mut buf).await;
    assert_eq!(ev, "diff");
    let j: J = serde_json::from_str(&data).unwrap();
    assert_eq!(id, Some(j["commit"].to_string()));
    assert_eq!(j["from"], start);
    assert_eq!(
        j["added"][0]["values"][0]["value"],
        "http://example.org/erin"
    );
    assert_eq!(j["removed"].as_array().unwrap().len(), 0);
    drop(body);
    // The completed id takes precedence over the URL cursor at the new head.
    let res = s
        .app
        .clone()
        .oneshot(
            Request::get(format!("/ds/live?query={}&after={}", enc(q), j["commit"]))
                .header("last-event-id", start.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let mut body = res.into_body().into_data_stream();
    let mut buf = String::new();
    let (ev, data, _) = next(&mut body, &mut buf).await;
    assert!(ev == "diff" || ev == "reset", "{ev} {data}");
    // a query outside the fragment is refused before the stream starts
    let r = send(
        &s.app,
        Request::get(format!(
            "/ds/live?query={}",
            enc("SELECT (RAND() AS ?r) {}")
        ))
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn live_cancelled_coalesced_diff_keeps_the_snapshot_checkpoint() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let q = "SELECT ?p WHERE { ?p <urn:coalesce> ?o }";
    let witness = ds.dataset.live(q, &Default::default()).unwrap();
    witness.try_next().unwrap();
    let res = s
        .app
        .clone()
        .oneshot(
            Request::get(format!("/ds/live?query={}&coalesceMs=10", enc(q)))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let mut body = res.into_body().into_data_stream();
    let mut buf = String::new();
    let (kind, data, id) = next(&mut body, &mut buf).await;
    let empty: J = serde_json::from_str(&data).unwrap();
    assert_eq!(kind, "snapshot");
    assert_eq!(empty["more"], false);
    assert_eq!(empty["rows"], serde_json::json!([]));
    assert_eq!(id, Some(empty["commit"].to_string()));

    // Queue two distinct passes before polling the HTTP body. Together they
    // cancel out, so the client still holds the initial empty snapshot.
    for op in ["INSERT", "DELETE"] {
        ds.dataset
            .update(&format!("{op} DATA {{ <urn:a> <urn:coalesce> 1 }}"))
            .unwrap();
        let pass = tokio::time::timeout(Duration::from_secs(10), witness.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pass.commit(), Some(ds.store.head_commit().seq));
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(100), body.next())
            .await
            .is_err()
    );
    ds.dataset
        .update("INSERT DATA { <urn:b> <urn:coalesce> 2, 3 }")
        .unwrap();
    let (kind, data, id) = next(&mut body, &mut buf).await;
    let diff: J = serde_json::from_str(&data).unwrap();
    assert_eq!(kind, "diff");
    assert_eq!(diff["from"], empty["commit"]);
    assert_eq!(diff["added"][0]["count"], 2);
    assert_eq!(id, Some(ds.store.head_commit().seq.to_string()));
}

/// A client's complete answer is a bag. The pending bag belongs to one
/// connection only, even if the next connection starts at the same commit.
type Bag = std::collections::BTreeMap<String, u64>;

fn apply_rows(bag: &mut Bag, rows: &J, remove: bool) {
    for row in rows.as_array().unwrap() {
        let key = row["values"][0]["value"].as_str().unwrap();
        let count = row.get("count").map_or(1, |n| n.as_u64().unwrap());
        assert!(count > 0);
        if remove {
            let n = bag.get_mut(key).unwrap();
            *n = n.checked_sub(count).unwrap();
            if *n == 0 {
                bag.remove(key);
            }
        } else {
            *bag.entry(key.to_owned()).or_default() += count;
        }
    }
}

async fn exact_bag(s: &Server, q: &str) -> Bag {
    let mut result = Bag::new();
    for key in people(s, q).await {
        *result.entry(key).or_default() += 1;
    }
    result
}

#[tokio::test]
async fn live_reconnect_only_checkpoints_complete_replacements() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let select = "SELECT ?p WHERE { ?p <urn:page> ?o }";
    // An ordered window always resets on resume, even with replay history.
    let ordered = format!("{select} ORDER BY ?p LIMIT 30000");
    ds.dataset
        .update("INSERT DATA { <urn:old> <urn:page> 1, 2 }")
        .unwrap();
    let start = ds.store.head_commit().seq;
    let original = exact_bag(&s, &ordered).await;
    assert_eq!(original["urn:old"], 2);
    let rows: String = (0..20_025)
        .map(|i| format!("<urn:r{i}> <urn:page> \"v\" .\n"))
        .collect();
    load_rdf(&ds.store, &rows, oxrdfio::RdfFormat::NTriples);
    ds.dataset
        .update(
            "DELETE DATA { <urn:old> <urn:page> 1, 2 } ; INSERT DATA { <urn:r0> <urn:page> 1, 2 }",
        )
        .unwrap();

    for (kind, q, cursor, mut complete) in [
        ("snapshot", select, String::new(), Bag::new()),
        (
            "reset",
            ordered.as_str(),
            format!("&after=commit:{start}"),
            original,
        ),
    ] {
        let uri = format!("/ds/live?query={}{cursor}", enc(q));
        let mut last_id: Option<u64> = None;
        // Keep a second subscriber to observe when the circuit catches up,
        // without assuming that a write and its incremental pass are synchronous.
        let witness = ds.dataset.live(q, &Default::default()).unwrap();
        witness.try_next().unwrap();
        let cuts = [1, 2, 1, 2, 3, 1, 2, 3];
        for (attempt, pages) in cuts.into_iter().enumerate() {
            let previous = complete.clone();
            let mut request = Request::get(&uri);
            if let Some(id) = last_id {
                request = request.header("last-event-id", id.to_string());
            }
            let res = s
                .app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let mut body = res.into_body().into_data_stream();
            let mut buf = String::new();
            let mut pending = Bag::new();
            let head = ds.store.head_commit().seq;
            if kind == "snapshot"
                && let Some(id) = last_id
            {
                // Disconnecting immediately after the terminal page must
                // resume with a diff against that exact bag.
                let (event, data, checkpoint) = next(&mut body, &mut buf).await;
                let j: J = serde_json::from_str(&data).unwrap();
                assert_eq!(event, "diff");
                assert_eq!(j["from"], id);
                assert_eq!(j["commit"], head);
                assert_eq!(checkpoint, Some(head.to_string()));
                apply_rows(&mut complete, &j["removed"], true);
                apply_rows(&mut complete, &j["added"], false);
                assert_eq!(complete, exact_bag(&s, q).await);
                break;
            }
            for page in 1..=pages {
                let (event, data, id) = next(&mut body, &mut buf).await;
                assert_eq!(event, kind);
                let j: J = serde_json::from_str(&data).unwrap();
                assert_eq!(j["commit"], head);
                assert_eq!(j["more"], page < 3);
                apply_rows(&mut pending, &j["rows"], false);
                if let Some(id) = id {
                    assert_eq!(page, 3);
                    assert_eq!(id, head.to_string());
                    complete = std::mem::take(&mut pending);
                    last_id = Some(head);
                } else {
                    assert!(page < 3);
                    assert_eq!(complete, previous);
                }
            }
            drop(body);
            if pages == 3 {
                assert_eq!(complete, exact_bag(&s, q).await);
                assert!(complete["urn:r0"] >= 3);
            }
            if attempt + 1 == cuts.len() {
                break;
            }
            // Change multiplicities without changing the size of the bag.
            ds.dataset.update(&format!(
                "DELETE DATA {{ <urn:r{}> <urn:page> \"v\" }} ; INSERT DATA {{ <urn:r0> <urn:page> <urn:{kind}{attempt}> }}",
                1 + attempt + if kind == "reset" { 10 } else { 0 }
            )).unwrap();
            let head = ds.store.head_commit().seq;
            tokio::time::timeout(Duration::from_secs(10), async {
                while witness.recv().await.unwrap().commit().unwrap() < head {}
            })
            .await
            .unwrap();
        }
    }
}

/// The SPARQL JSON bindings of `q` at the query endpoint, as sorted values of `?p`.
async fn people(s: &Server, q: &str) -> Vec<String> {
    let r = send(
        &s.app,
        Request::get(format!("/ds/sparql?query={}", enc(q)))
            .header("accept", "application/sparql-results+json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let mut v: Vec<String> = r.json()["results"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["p"]["value"].as_str().unwrap().to_string())
        .collect();
    v.sort();
    v
}

/// With RDFS on read, a view and a live query evaluate their query again with it and
/// say so, and turning it off switches them back without ending the stream.
#[tokio::test]
async fn views_and_live_queries_run_with_rdfs_on_read() {
    let s = server();
    let r = send(&s.app, req("PUT", "/$/rdfs/ds", r#"{"graph":"default"}"#)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let q = "PREFIX ex: <http://example.org/> SELECT ?p WHERE { ?p a ex:Person }";
    let body = serde_json::json!({ "query": q }).to_string();
    let r = send(&s.app, req("PUT", "/$/views/ds/people", &body)).await;
    assert!(r.status.is_success(), "{}", r.text());
    let read = "PREFIX view: <urn:x-sparkles:view#> SELECT ?p WHERE { SERVICE view:read { [] view:name \"people\" ; view:bind ?p } }";
    assert_eq!(people(&s, read).await, people(&s, q).await);
    assert_eq!(people(&s, q).await.len(), 2);
    let r = send(&s.app, req("GET", "/$/views/ds/people", "")).await;
    let j = r.json();
    assert_eq!(j["evaluation"], "recompute", "{j}");
    assert_eq!(j["evaluationReason"], "RDFS on read", "{j}");
    let r = send(&s.app, req("GET", "/$/views/ds", "")).await;
    assert_eq!(r.json()["views"][0]["evaluation"], "recompute");

    let res = s
        .app
        .clone()
        .oneshot(
            Request::get(format!("/ds/live?query={}", enc(q)))
                .header("accept", "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let mut stream = res.into_body().into_data_stream();
    let mut buf = String::new();
    let (ev, data, _) = next(&mut stream, &mut buf).await;
    assert_eq!(ev, "snapshot");
    let j: J = serde_json::from_str(&data).unwrap();
    assert_eq!(j["rows"].as_array().unwrap().len(), 2, "{j}");
    s.state
        .get("ds")
        .unwrap()
        .dataset
        .update("PREFIX ex: <http://example.org/> INSERT DATA { ex:erin a ex:Student }")
        .unwrap();
    let (ev, data, _) = next(&mut stream, &mut buf).await;
    assert_eq!(ev, "diff", "{data}");
    let j: J = serde_json::from_str(&data).unwrap();
    assert_eq!(
        j["added"][0]["values"][0]["value"],
        "http://example.org/erin"
    );
    assert_eq!(people(&s, read).await, people(&s, q).await);

    // RDFS on read off: the students leave the stream and the view
    let r = send(&s.app, req("DELETE", "/$/rdfs/ds", "")).await;
    assert!(r.status.is_success(), "{}", r.text());
    let (ev, data, _) = next(&mut stream, &mut buf).await;
    assert_eq!(ev, "diff", "{data}");
    let j: J = serde_json::from_str(&data).unwrap();
    assert_eq!(j["removed"].as_array().unwrap().len(), 2, "{j}");
    assert_eq!(people(&s, read).await, ["http://example.org/bob"]);
    let r = send(&s.app, req("GET", "/$/views/ds/people", "")).await;
    let j = r.json();
    assert_eq!(j["evaluation"], "incremental", "{j}");
    assert!(j.get("evaluationReason").is_none(), "{j}");
}

/// A read-only server refuses to rebuild a view, which would resume a restored or
/// cloned view and rewrite its definition (review of item 220).
#[tokio::test]
async fn a_read_only_server_refuses_rebuilds() {
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    drop(st.create("ds", DbType::Mem).unwrap());
    st.read_only = true;
    let app = router(Arc::new(st));
    let r = send(&app, req("POST", "/$/views/ds/v/rebuild", "")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
}

/// An internal circuit that server code attached (spec F13 §3.6) is not a view: the
/// routes neither list, read, rebuild nor remove it, `SERVICE view:read` and a view
/// of the same name do not reach it, and the metrics name no view for it.
#[tokio::test]
async fn internal_circuits_stay_out_of_the_routes() {
    use sparkles::incr::{InternalAccess, InternalSpec};
    let s = server();
    let ds = s.state.datasets()["ds"].clone();
    let c = ds
        .dataset
        .attach_internal(
            InternalSpec::accumulator("internal", "SELECT ?s ?p ?o WHERE { ?s ?p ?o }", ["s"]),
            InternalAccess::everything(),
        )
        .unwrap();
    let start = c.commit();
    let r = send(&s.app, req("GET", "/$/views/ds", "")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["views"], serde_json::json!([]), "{}", r.text());
    for (method, uri) in [
        ("GET", "/$/views/ds/internal"),
        ("DELETE", "/$/views/ds/internal"),
        ("POST", "/$/views/ds/internal/rebuild"),
    ] {
        let r = send(&s.app, req(method, uri, "")).await;
        assert_eq!(
            r.status,
            StatusCode::NOT_FOUND,
            "{method} {uri}: {}",
            r.text()
        );
        assert_eq!(r.json()["code"], "view-not-found");
    }
    let q = "PREFIX view: <urn:x-sparkles:view#> SELECT * WHERE { SERVICE view:read { [] view:name \"internal\" ; view:bind ?s, ?p, ?o } }";
    let r = send(
        &s.app,
        Request::get(format!("/ds/sparql?query={}", enc(q)))
            .header("accept", "application/sparql-results+json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    // a view of the same name and question is another object, and removing it leaves
    // the internal circuit counting
    let body = serde_json::json!({ "query": "SELECT ?s ?p ?o WHERE { ?s ?p ?o }" }).to_string();
    let r = send(&s.app, req("PUT", "/$/views/ds/internal", &body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = send(&s.app, req("DELETE", "/$/views/ds/internal", "")).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = send(
        &s.app,
        Request::post("/ds/update")
            .header("content-type", "application/sparql-update")
            .body(Body::from("INSERT DATA { <http://ex/n> <http://ex/p> 1 }"))
            .unwrap(),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    assert!(c.wait(ds.store.head_commit().seq, Duration::from_secs(10)));
    let counts = c.counts(start).unwrap();
    assert!(counts.complete(), "{counts:?}");
    assert_eq!(counts.keys.len(), 1, "{counts:?}");
    let r = send(&s.app, req("GET", "/$/metrics", "")).await;
    assert!(!r.text().contains("view=\"internal\""), "{}", r.text());
}

/// No route or MCP tool of the server constructs an internal circuit's access: only
/// server code that attaches an internal circuit names it.
#[test]
fn no_route_constructs_internal_access() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let crates_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    let runtime_src = crates_dir.join("sparkles-runtime/src");
    let mcp_src = crates_dir.join("sparkles-mcp/src");
    let mut files = Vec::new();
    for dir in [
        runtime_src.join("http"),
        runtime_src.join("auth"),
        mcp_src.join("mcp"),
    ] {
        walk(&dir, &mut files);
    }
    files.push(runtime_src.join("http.rs"));
    for f in files {
        if f.components().any(|c| c.as_os_str() == "router_tests") {
            continue;
        }
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(
            !text.contains("InternalAccess") && !text.contains("attach_internal"),
            "{} names an internal circuit's access",
            f.display()
        );
    }
}

#[tokio::test]
async fn live_wide_ordered_pages_pin_one_commit_and_reset_oversized_changes() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let literal = "w".repeat(600_000);
    let insert = |i| format!(r#"<urn:s{i}> <urn:wide> "{literal}{i}" ."#);
    ds.dataset
        .update(&format!("INSERT DATA {{ {} {} }}", insert(1), insert(2)))
        .unwrap();
    let q = "SELECT ?s ?v WHERE { ?s <urn:wide> ?v } ORDER BY ?s LIMIT 4";
    let open = |after: &str| {
        s.app.clone().oneshot(
            Request::get(format!("/ds/live?query={}{}", enc(q), after))
                .body(Body::empty())
                .unwrap(),
        )
    };
    let mut body = open("").await.unwrap().into_body().into_data_stream();
    let mut buf = String::new();
    let (event, data, id) = next(&mut body, &mut buf).await;
    assert_eq!(event, "snapshot");
    let first: J = serde_json::from_str(&data).unwrap();
    assert_eq!(first["rows"][0]["position"], 0);
    assert_eq!(first["more"], true);
    assert!(id.is_none());
    ds.dataset
        .update(&format!("INSERT DATA {{ {} {} }}", insert(3), insert(4)))
        .unwrap();
    let (event, data, id) = next(&mut body, &mut buf).await;
    let second: J = serde_json::from_str(&data).unwrap();
    assert_eq!(event, "snapshot");
    assert_eq!(second["commit"], first["commit"]);
    assert_eq!(second["rows"][0]["position"], 1);
    assert_eq!(second["more"], false);
    assert_eq!(id.unwrap(), first["commit"].to_string());
    for position in 0..4 {
        let (event, data, id) = next(&mut body, &mut buf).await;
        let reset: J = serde_json::from_str(&data).unwrap();
        assert_eq!(event, "reset");
        assert_eq!(reset["rows"][0]["position"], position);
        assert_eq!(
            reset["rows"][0]["values"][0]["value"],
            format!("urn:s{}", position + 1)
        );
        assert_eq!(reset["more"], position != 3);
        assert_eq!(id.is_some(), position == 3);
    }
    drop(body);
    let mut stale = open("&after=999999999")
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    let frame = stale.next().await.unwrap().unwrap();
    assert!(frame.starts_with(b"event: reset"));
    let held = || {
        sparkles_runtime::server_memory::report(&s.state)["http"]["responseBytes"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(held(), frame.len() as u64);
    drop(stale);
    assert_eq!(held(), frame.len() as u64);
    drop(frame);
    assert_eq!(held(), 0);
}

#[tokio::test]
async fn live_response_pressure_expires_without_acknowledging_a_partial_snapshot() {
    let s = server();
    let open = || {
        s.app.clone().oneshot(
            Request::get(format!("/ds/live?query={}&after=999999999", enc(TEAM)))
                .body(Body::empty())
                .unwrap(),
        )
    };
    let response = open().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let capacity =
        sparkles_runtime::server_memory::report(&s.state)["http"]["capacityBytesPerClass"]
            .as_u64()
            .unwrap() as usize;
    let held = s
        .state
        .admission
        .response_meter()
        .reserve(capacity)
        .unwrap();
    let mut body = response.into_body().into_data_stream();
    let mut buf = String::new();
    let (kind, data, id) = next(&mut body, &mut buf).await;
    assert_eq!(kind, "error");
    assert_eq!(
        serde_json::from_str::<J>(&data).unwrap()["code"],
        "over-budget"
    );
    assert_eq!(id, None);
    assert!(body.next().await.is_none());
    drop(held);
    let mut retry = open().await.unwrap().into_body().into_data_stream();
    let (kind, data, id) = next(&mut retry, &mut buf).await;
    let event = serde_json::from_str::<J>(&data).unwrap();
    assert_eq!(kind, "reset");
    assert_eq!(event["more"], false);
    assert_eq!(event["rows"].as_array().unwrap().len(), 2);
    assert_eq!(id.unwrap(), event["commit"].to_string());
}
