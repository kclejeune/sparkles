use super::*;
use oxrdfio::RdfFormat;
use sparkles::sparql::results::SolutionsFormat;
use sparkles_http::jena_formats;

#[tokio::test]
async fn negotiation_respects_exclusions_and_form_across_execution_modes() {
    let s = server();
    for mode in ["auto", "streaming"] {
        let query = |text: &str, accept: &str, extra: &str| {
            Request::post(format!("/ds/sparql?execution={mode}{extra}"))
                .header(header::CONTENT_TYPE, "application/sparql-query")
                .header(header::ACCEPT, accept)
                .body(Body::from(text.to_owned()))
                .unwrap()
        };
        const GRAPH: &str = "CONSTRUCT { <urn:s> <urn:p> <urn:o> } WHERE {}";
        let r = send(
            &s.app,
            query(
                GRAPH,
                "text/turtle;q=0, text/*;q=0.4, application/n-triples;q=0.7, */*;q=0.5",
                "",
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{mode} {}", r.text());
        assert_eq!(r.content_type, "application/n-triples");
        let quads = oxrdfio::RdfParser::from_format(RdfFormat::NTriples)
            .for_reader(r.body.as_slice())
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(quads.len(), 1);
        let r = send(
            &s.app,
            query(
                "CONSTRUCT { ?s <urn:p> <urn:o> } WHERE { VALUES ?s { <urn:a> <urn:b> } }",
                "application/n-triples",
                "&send=1",
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{mode} {}", r.text());
        let quads = oxrdfio::RdfParser::from_format(RdfFormat::NTriples)
            .for_reader(r.body.as_slice())
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(quads.len(), 2, "{mode}");
        let r = send(
            &s.app,
            query(GRAPH, "application/x-sparkles+json", "&format=nt"),
        )
        .await;
        assert_eq!(r.content_type, "application/n-triples");
        let r = send(&s.app, query(GRAPH, "text/turtle", "&format=sparkles")).await;
        assert_eq!(r.content_type, SolutionsFormat::Sparkles.media_type());
        assert!(r.json().is_object());
        let r = send(
            &s.app,
            query("ASK {}", "application/sparql-results+json;q=0, */*", ""),
        )
        .await;
        assert_ne!(r.content_type, SolutionsFormat::Json.media_type());
        assert_eq!(r.status, StatusCode::OK);
        let r = send(
            &s.app,
            query(
                "ASK {}",
                &format!(
                    "{}, application/sparql-results+json;q=.5",
                    jena_formats::RESULTS_THRIFT
                ),
                "",
            ),
        )
        .await;
        assert_eq!(r.content_type, SolutionsFormat::Json.media_type());
        assert_eq!(r.json()["boolean"], true);
        for (text, media, extra) in [
            ("ASK {}", jena_formats::RESULTS_THRIFT, ""),
            ("SELECT * {}", "text/turtle", ""),
            (GRAPH, "application/sparql-results+json", ""),
            (GRAPH, "*/*;q=0", ""),
            (GRAPH, "application/rdf+protobuf", "&force-accept"),
            ("SELECT * {}", jena_formats::RESULTS_THRIFT, "&force-accept"),
        ] {
            let r = send(&s.app, query(text, media, extra)).await;
            assert_eq!(
                r.status,
                StatusCode::NOT_ACCEPTABLE,
                "{mode} {media} {}",
                r.text()
            );
        }
    }
}

#[tokio::test]
async fn jena_select_protobuf_falls_back_only_for_a_lone_positive_range() {
    let s = server();
    const PROTOBUF: &str = "application/sparql-results+protobuf";
    for mode in ["auto", "streaming"] {
        let uri = format!("/ds/sparql?execution={mode}&query=SELECT%20*%20%7B%7D");
        let r = get_accept(&s.app, &uri, Some(PROTOBUF)).await;
        assert_eq!(r.status, StatusCode::OK, "{mode} {}", r.text());
        assert_eq!(r.content_type, SolutionsFormat::Json.media_type());
        assert_eq!(r.json()["results"]["bindings"], serde_json::json!([{}]));

        let xml = format!("{PROTOBUF}, application/sparql-results+xml;q=.5");
        let r = get_accept(&s.app, &uri, Some(&xml)).await;
        assert_eq!(r.content_type, SolutionsFormat::Xml.media_type());
        let ask = format!("/ds/sparql?execution={mode}&query=ASK%20%7B%7D");
        let r = get_accept(&s.app, &ask, Some(PROTOBUF)).await;
        assert_eq!(r.status, StatusCode::NOT_ACCEPTABLE, "{mode} ASK");
        for accept in [
            format!("{PROTOBUF};q=0"),
            format!("{PROTOBUF}, application/sparql-results+json;q=0"),
            format!("{PROTOBUF}, */*;q=0"),
        ] {
            let r = get_accept(&s.app, &uri, Some(&accept)).await;
            assert_eq!(r.status, StatusCode::NOT_ACCEPTABLE, "{mode} {accept}");
        }
    }
}

#[tokio::test]
async fn dataset_exports_require_scope_for_triples() {
    let s = server();
    for uri in ["/ds/data", "/ds/data?format=ttl"] {
        let r = get_accept(&s.app, uri, Some("text/turtle")).await;
        assert_eq!(r.status, StatusCode::NOT_ACCEPTABLE);
    }
    let r = get_accept(&s.app, "/ds/data?default", Some("text/turtle")).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = get_accept(&s.app, "/ds/data?default&graph=urn:g", None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn atomic_documents_have_separate_blank_nodes_and_one_commit() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let head = ds.store.head_commit().seq;
    let upload = |second| {
        multipart(
            "/ds/upload?graph=urn:g&receipt=true",
            &[
                ("file", Some("a.nt"), "_:x <urn:p> <urn:y> .\n"),
                ("file", Some("b.nt"), second),
            ],
        )
    };
    let bad = send(&s.app, upload("bad .")).await;
    assert!(!bad.status.is_success());
    assert_eq!(ds.store.head_commit().seq, head);
    let reply = send(&s.app, upload("_:x <urn:p> <urn:y> .\n")).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let doc = reply.json();
    assert_eq!(doc["commit"]["seq"], head + 1);
    assert_eq!(doc["branch"], "main");
    assert_eq!(doc["count"], 2);
    assert_eq!(doc["inputCount"], 2);
    let graph = get_accept(
        &s.app,
        "/ds/data?graph=urn:g",
        Some("application/n-triples"),
    )
    .await;
    let nodes = oxrdfio::RdfParser::from_format(RdfFormat::NTriples)
        .for_reader(graph.body.as_slice())
        .map(|q| q.unwrap().subject)
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(nodes.len(), 2);
}

#[tokio::test]
async fn repeated_ranges_and_overrides_choose_the_actual_writer() {
    let s = server();
    for mode in ["auto", "streaming"] {
        let request = |text: &'static str, extra: &str, ranges: &[&str]| {
            let mut req = Request::post(format!("/ds/sparql?execution={mode}{extra}"))
                .header(header::CONTENT_TYPE, "application/sparql-query");
            for range in ranges {
                req = req.header(header::ACCEPT, *range);
            }
            req.body(Body::from(text)).unwrap()
        };
        const SELECT: &str = "SELECT ?x { VALUES ?x { <urn:é> } }";
        let r = send(&s.app, request(SELECT, "", &["text/*", "TEXT/CSV;Q=0"])).await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(r.content_type, SolutionsFormat::Tsv.media_type());
        assert_eq!(r.text().lines().collect::<Vec<_>>(), ["?x", "<urn:é>"]);
        let r = send(&s.app, request(SELECT, "&results=json", &["*/*;q=0"])).await;
        assert_eq!(r.content_type, SolutionsFormat::Json.media_type());
        assert_eq!(r.json()["results"]["bindings"][0]["x"]["value"], "urn:é");

        const GRAPH: &str = "CONSTRUCT { <urn:s> <urn:p> <urn:o> } WHERE {}";
        let r = send(&s.app, request(GRAPH, "", &["application/x-protobuf"])).await;
        assert_eq!(r.content_type, "application/rdf+protobuf");
        let canonical = send(&s.app, request(GRAPH, "&output=protobuf", &["*/*;q=0"])).await;
        assert_eq!(canonical.body, r.body);
        let excluded = send(
            &s.app,
            request(
                GRAPH,
                "",
                &["application/x-protobuf", "application/rdf+protobuf;q=0"],
            ),
        )
        .await;
        assert_eq!(excluded.status, StatusCode::NOT_ACCEPTABLE);
    }
}

#[tokio::test]
async fn a_dataset_wildcard_retains_named_graphs_and_a_scoped_dump_projects_only_that_graph() {
    let s = server();
    let r = get_accept(&s.app, "/ds/data", Some("application/trig;q=0, */*")).await;
    assert_eq!(r.content_type, "application/n-quads");
    let all = oxrdfio::RdfParser::from_format(RdfFormat::NQuads)
        .for_reader(r.body.as_slice())
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let named: Vec<_> = all
        .iter()
        .filter(|q| !q.graph_name.is_default_graph())
        .collect();
    assert_eq!(named.len(), 2);
    assert!(all.len() > named.len());

    let r = get_accept(
        &s.app,
        "/ds/data?graph=http%3A%2F%2Fexample.org%2Fg1&format=nt",
        Some("*/*;q=0"),
    )
    .await;
    assert_eq!(r.content_type, "application/n-triples");
    let graph = oxrdfio::RdfParser::from_format(RdfFormat::NTriples)
        .for_reader(r.body.as_slice())
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(graph.len(), named.len());
    for q in graph {
        assert!(q.graph_name.is_default_graph());
        assert!(
            named.iter().any(|n| n.subject == q.subject
                && n.predicate == q.predicate
                && n.object == q.object)
        );
    }
}
