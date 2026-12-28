//! The dataset's query defaults over HTTP: RDFS on read and the materialized inferences
//! reach `/{ds}/sparql` and a stored query's run as they reach the library's queries,
//! and `reasoning=false` leaves the inferences and RDFS on read out.

use super::*;
use sparkles::reasoning::rdfs::NewSchema;
use sparkles::reasoning::{INFERRED_GRAPH, ReasoningRecord};

const ASK: &str = "ASK { <http://example.org/alice> a <http://example.org/Person> }";

/// The answer over HTTP (a query, and a stored query's run) and in the library.
async fn answers(s: &Server, extra: &str) -> (bool, bool, bool) {
    let q = percent_encoding::utf8_percent_encode(ASK, percent_encoding::NON_ALPHANUMERIC);
    let http = ask_bool(&s.app, &format!("/ds/sparql?query={q}{extra}"), None).await;
    let stored = ask_bool(
        &s.app,
        &format!("/api/v1/datasets/ds/stored-queries/alice/run?{extra}"),
        None,
    )
    .await;
    let lib = s.state.get("ds").unwrap().dataset.ask(ASK).unwrap();
    (http, stored, lib)
}

fn store_query(s: &Server) {
    let def = serde_json::from_value(serde_json::json!({ "query": ASK })).unwrap();
    s.state
        .get("ds")
        .unwrap()
        .dataset
        .queries()
        .put("alice", def, Default::default())
        .unwrap();
}

#[tokio::test]
async fn configured_rdfs_reaches_http_and_stored_queries() {
    // DATA has ex:Student rdfs:subClassOf ex:Person and ex:alice a ex:Student
    let s = server();
    store_query(&s);
    assert_eq!(answers(&s, "").await, (false, false, false));
    let ds = s.state.get("ds").unwrap();
    ds.dataset
        .reasoning()
        .rdfs()
        .set(NewSchema::Graph("default".into()))
        .unwrap();
    assert_eq!(answers(&s, "").await, (true, true, true));
    // `reasoning=false` reads the asserted data alone, so RDFS on read is off for the query,
    // which the inferred-edge lens of the UI compares against (U10 §3.1)
    let (http, stored, _) = answers(&s, "&reasoning=false").await;
    assert_eq!((http, stored), (false, false));
    ds.dataset.reasoning().rdfs().reset().unwrap();
    assert_eq!(answers(&s, "").await, (false, false, false));
}

#[tokio::test]
async fn materialized_inferences_reach_http_and_stored_queries() {
    let s = server();
    store_query(&s);
    let ds = s.state.get("ds").unwrap();
    ds.dataset
        .load_str_into(
            "<http://example.org/alice> a <http://example.org/Person> .",
            sparkles::io::RdfFormat::Turtle,
            INFERRED_GRAPH,
        )
        .unwrap();
    assert_eq!(answers(&s, "").await, (false, false, false));
    ds.dataset
        .state()
        .set_reasoning(Some(ReasoningRecord {
            profile: "rdfs".into(),
            ..Default::default()
        }))
        .unwrap();
    assert_eq!(answers(&s, "").await, (true, true, true));
    // `reasoning=false` leaves them out of the query and of the stored query's run
    let (http, stored, _) = answers(&s, "&reasoning=false").await;
    assert_eq!((http, stored), (false, false));
}

/// A stored query's run takes the request parameters that the UI's query page sends with
/// it, `execution`, `reasoningProfile` and `maxDerived`, without reading them as values of
/// the query's parameters, and derives on demand with the profile they name.
#[tokio::test]
async fn stored_query_runs_take_the_query_time_reasoning_parameters() {
    // DATA has ex:Student rdfs:subClassOf ex:Person and ex:alice a ex:Student
    let s = server();
    store_query(&s);
    let (_, stored, _) = answers(&s, "&execution=auto").await;
    assert!(!stored);
    let (http, stored, _) = answers(
        &s,
        "&execution=auto&reasoning=demand&reasoningProfile=rdfs&maxDerived=1000",
    )
    .await;
    assert_eq!((http, stored), (true, true));
}

#[tokio::test]
async fn graph_scope_pins_union_and_protocol_dataset_across_formats() {
    async fn run(s: &Server, params: &str, accept: &str) -> (String, String, String) {
        let (r, h) = send_h(
            &s.app,
            Request::post(format!("/ds/sparql?{params}"))
                .header(header::CONTENT_TYPE, "application/sparql-query")
                .header(header::ACCEPT, accept)
                .body(Body::from("SELECT DISTINCT ?s WHERE { ?s ?p ?o }"))
                .unwrap(),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        (
            h["sparkles-commit"].to_str().unwrap().into(),
            h["sparkles-graph-scope"].to_str().unwrap().into(),
            r.text(),
        )
    }

    let native = "application/x-sparkles+json";
    let mut scopes = Vec::new();
    for union_default_graph in [false, true] {
        let s = server_with(
            StoreOptions {
                union_default_graph,
                ..Default::default()
            },
            |_| {},
            Some(("ds", DbType::Mem)),
        );
        load_rdf(
            &s.state.get("ds").unwrap().store,
            DATA,
            oxrdfio::RdfFormat::TriG,
        );
        let (commit, scope, rows) = run(&s, "execution=auto", native).await;
        assert_eq!(rows.contains("example.org/dave"), union_default_graph);
        assert_eq!(scope, format!("union={union_default_graph}"));
        scopes.push((commit.clone(), scope.clone()));

        let graphs = "default-graph-uri=urn:empty&default-graph-uri=http://example.org/g1&named-graph-uri=urn:n";
        let (_, selected, rows) = run(&s, graphs, native).await;
        assert!(rows.contains("example.org/dave"));
        assert_ne!(scope, selected);
        for mode in ["streaming", "auto"] {
            let params = format!("at=commit:{commit}&execution={mode}&{graphs}");
            let (at, export, csv) = run(&s, &params, "text/csv").await;
            assert_eq!(commit, at);
            assert_eq!(selected, export);
            assert!(csv.contains("example.org/dave"));
        }
        for changed in [
            "default-graph-uri=urn:empty&default-graph-uri=http://example.org/g1",
            "default-graph-uri=urn:empty&named-graph-uri=http://example.org/g1&named-graph-uri=urn:n",
        ] {
            assert_ne!(selected, run(&s, changed, "text/csv").await.1);
        }
    }
    assert_eq!(scopes[0].0, scopes[1].0);
    assert_ne!(scopes[0].1, scopes[1].1);
}

#[cfg(feature = "reasoning")]
#[tokio::test]
async fn false_disables_both_inference_sources_at_the_requested_commit() {
    let s = server_with_type(DbType::Persistent);
    let ds = &s.state.get("ds").unwrap().dataset;
    let query = "SELECT ?s WHERE { ?s a <http://example.org/Person> } ORDER BY ?s";
    ds.queries()
        .put(
            "people",
            serde_json::from_value(serde_json::json!({"query":query})).unwrap(),
            Default::default(),
        )
        .unwrap();
    ds.reasoning().run(&Default::default()).unwrap();
    ds.reasoning()
        .rdfs()
        .set(NewSchema::Graph("default".into()))
        .unwrap();
    let at = ds.snapshot().commit;
    ds.update("INSERT DATA { <urn:eve> a <http://example.org/Student> }")
        .unwrap();
    let q = percent_encoding::utf8_percent_encode(query, percent_encoding::NON_ALPHANUMERIC);
    for path in [
        format!("/ds/sparql?query={q}"),
        "/api/v1/datasets/ds/stored-queries/people/run?".into(),
    ] {
        for execution in ["streaming", "auto"] {
            for (history, inferred) in [("".to_owned(), 3), (format!("&at=commit:{at}"), 2)] {
                for (override_, expected) in [
                    ("", inferred),
                    ("&reasoning=false", 1),
                    ("&reasoning=true", inferred),
                ] {
                    let uri = format!("{path}&execution={execution}{history}{override_}");
                    let (r, headers) =
                        send_h(&s.app, Request::get(&uri).body(Body::empty()).unwrap()).await;
                    assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text());
                    let result = r.json();
                    let rows = result["results"]["bindings"].as_array().unwrap();
                    assert_eq!(rows.len(), expected, "{uri}: {result}");
                    if expected == 1 {
                        assert_eq!(rows[0]["s"]["value"], "http://example.org/bob");
                        assert!(!headers.contains_key("sparkles-inferences"));
                        assert!(!headers.contains_key("sparkles-reasoning"));
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn false_excludes_inferred_triples_from_the_default_union() {
    let s = server_with(
        StoreOptions {
            union_default_graph: true,
            result_cache_min_ms: 0.0,
            ..Default::default()
        },
        |_| {},
        Some(("ds", DbType::Persistent)),
    );
    let ds = &s.state.get("ds").unwrap().dataset;
    let query = "SELECT ?s { ?s a <urn:Person> } ORDER BY ?s";
    ds.queries()
        .put(
            "people",
            serde_json::from_value(serde_json::json!({"query":query})).unwrap(),
            Default::default(),
        )
        .unwrap();
    ds.update("INSERT DATA { GRAPH <urn:people> { <urn:b> a <urn:Person> } }")
        .unwrap();
    ds.load_str_into(
        "<urn:a> a <urn:Person> .",
        sparkles::io::RdfFormat::Turtle,
        INFERRED_GRAPH,
    )
    .unwrap();
    let at = ds.snapshot().commit;
    ds.update("INSERT DATA { GRAPH <urn:other> { <urn:c> a <urn:Person> } }")
        .unwrap();
    let q = percent_encoding::utf8_percent_encode(query, percent_encoding::NON_ALPHANUMERIC);
    for path in [
        format!("/ds/sparql?query={q}"),
        "/api/v1/datasets/ds/stored-queries/people/run?".into(),
    ] {
        let (baseline, headers) =
            send_h(&s.app, Request::get(&path).body(Body::empty()).unwrap()).await;
        assert_eq!(
            baseline.json()["results"]["bindings"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        for execution in ["streaming", "auto"] {
            for (history, expected) in [
                ("".to_owned(), vec!["urn:b", "urn:c"]),
                (format!("&at=commit:{at}"), vec!["urn:b"]),
            ] {
                let uri = format!("{path}&execution={execution}{history}&reasoning=false");
                let (r, scope) =
                    send_h(&s.app, Request::get(&uri).body(Body::empty()).unwrap()).await;
                assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text());
                assert_ne!(
                    headers["sparkles-graph-scope"],
                    scope["sparkles-graph-scope"]
                );
                let result = r.json();
                let rows = result["results"]["bindings"].as_array().unwrap();
                let names: Vec<_> = rows
                    .iter()
                    .map(|r| r["s"]["value"].as_str().unwrap())
                    .collect();
                assert_eq!(names, expected, "{uri}");
            }
        }
    }
}

#[tokio::test]
async fn rdfs_graph_store_and_describe_use_the_selected_graph_and_distinct_tags() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    ds.dataset
        .load_str_into(
            "<urn:x> a <http://example.org/Student> .",
            sparkles::io::RdfFormat::Turtle,
            "urn:school",
        )
        .unwrap();
    ds.dataset
        .reasoning()
        .rdfs()
        .set(NewSchema::Graph("default".into()))
        .unwrap();
    let before = ds.store.head_commit().seq;
    for (path, subject) in [
        ("/ds/data?default", "http://example.org/alice"),
        ("/ds/data?graph=urn:school", "urn:x"),
        ("/ds/data?graph=union", "urn:x"),
        ("/ds/data?", "urn:x"),
        ("/ds/sparql?query=DESCRIBE%20%3Curn%3Ax%3E", "urn:x"),
    ] {
        let mut tags = Vec::new();
        for enabled in [true, false] {
            let accept = if path == "/ds/data?" {
                "application/n-quads"
            } else {
                "application/n-triples"
            };
            let (r, h) = send_h(
                &s.app,
                Request::get(format!("{path}&rdfs={enabled}"))
                    .header(header::ACCEPT, accept)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.text());
            assert_eq!(
                r.text()
                    .lines()
                    .any(|line| line.starts_with(&format!("<{subject}> "))
                        && line.contains("<http://example.org/Person>")),
                enabled,
                "{path}: {}",
                r.text()
            );
            if path.starts_with("/ds/data") {
                tags.push(h[header::ETAG].clone());
                if path.contains("school") {
                    assert!(!r.text().contains("alice"));
                }
                if path == "/ds/data?" && enabled {
                    assert!(r.text().lines().any(|line| line.starts_with("<urn:x> ")
                        && line.contains("Person> <urn:school>")));
                }
            }
        }
        if !tags.is_empty() {
            assert_ne!(tags[0], tags[1]);
        }
    }
    assert_eq!(ds.store.head_commit().seq, before);
}

#[tokio::test]
async fn streaming_rdfs_graph_export_completes_without_self_cancellation() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let mut nt = String::new();
    // Emit well over STREAM_AFTER (64 KiB) so graph_body switches to streaming and returns
    // the response before the graph cursor finishes producing inferred triples.
    for i in 0..1200 {
        nt.push_str(&format!(
            "<http://example.org/student/{i:04}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/Student> .\n"
        ));
    }
    ds.dataset
        .load_str(&nt, sparkles::io::RdfFormat::NTriples)
        .unwrap();
    ds.dataset
        .reasoning()
        .rdfs()
        .set(NewSchema::Graph("default".into()))
        .unwrap();
    let (r, _h) = send_h(
        &s.app,
        Request::get("/ds/data?default&rdfs=true")
            .header(header::ACCEPT, "application/n-triples")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let body = r.text();
    assert!(
        body.len() > 64 * 1024,
        "expected streamed body > 64 KiB, got {} bytes",
        body.len()
    );
    let inferred = body
        .lines()
        .filter(|line| {
            line.starts_with("<http://example.org/student/")
                && line.contains("<http://example.org/Person>")
        })
        .count();
    assert_eq!(
        inferred, 1200,
        "streamed RDFS export must produce all 1200 inferred triples without self-cancelling"
    );
}
