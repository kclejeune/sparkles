//! Read receipts over HTTP (spec C35): `receipt=true` on the query and Graph Store
//! routes, in the header or in the Sparkles JSON metadata.

use super::*;
use axum::http::HeaderMap;
use serde_json::json;
use sparkles::read_receipt::ReadReceiptV1;

const JSON: &str = "application/sparql-results+json";
const NATIVE: &str = "application/x-sparkles+json";
const ALL: &str = "SELECT ?s { ?s <urn:p> ?o } ORDER BY ?s";

/// A dataset `ds` of `n` triples whose outbound calls may reach this machine.
fn server_of(n: usize) -> Server {
    let s = server_with(
        StoreOptions::default(),
        |st| st.outbound.allow_private = true,
        Some(("ds", DbType::Mem)),
    );
    let data: String = (0..n)
        .map(|i| format!("<urn:subject:of:the:receipt:tests:{i:06}> <urn:p> \"{i}\" .\n"))
        .collect();
    load_rdf(
        &s.state.get("ds").unwrap().store,
        &data,
        oxrdfio::RdfFormat::NTriples,
    );
    s
}

async fn read(
    app: &Router,
    path: &str,
    params: &str,
    query: &str,
    accept: &str,
) -> (Resp, HeaderMap) {
    let uri = format!("{path}?{params}&query={}", enc(query));
    let (r, h) = send_with_headers(app, "GET", &uri, &[("accept", accept)], "").await;
    assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text());
    (r, h)
}

/// The receipt in the header, which also reads as the envelope's Rust type.
fn header_receipt(h: &HeaderMap) -> Option<J> {
    let text = h.get("sparkles-read-receipt")?.to_str().unwrap();
    serde_json::from_str::<ReadReceiptV1>(text).unwrap();
    Some(serde_json::from_str(text).unwrap())
}

#[tokio::test]
async fn a_receipt_is_sent_when_asked_for() {
    let s = server_of(3);
    for params in ["", "receipt=false"] {
        let (_, h) = read(&s.app, "/ds/sparql", params, ALL, JSON).await;
        assert!(header_receipt(&h).is_none());
        let (r, h) = read(&s.app, "/ds/sparql", params, ALL, NATIVE).await;
        assert!(header_receipt(&h).is_none());
        assert!(r.json()["meta"].get("readReceipt").is_none());
    }
    for path in ["/ds/sparql", "/ds/query", "/ds"] {
        let (_, h) = read(&s.app, path, "receipt=true", ALL, JSON).await;
        let receipt = header_receipt(&h).unwrap();
        assert_eq!(receipt["version"], 1);
        assert_eq!(receipt["dataset"], "ds");
        assert_eq!(receipt["branch"], "main");
        assert_eq!(receipt["commit"], commit_header(&h));
        assert_eq!(receipt["evidenceSource"], "asserted");
        assert_eq!(
            receipt["effectiveReasoning"],
            json!({ "profile": "none", "freshness": "notApplicable" })
        );
        assert_eq!(receipt["completionStatus"], "complete");
        assert!(receipt["caps"].get("rows").is_none());
        assert_eq!(receipt["caps"]["timeMs"], 30_000);
    }
    // a failed read has none
    let uri = "/ds/sparql?receipt=true&query=SELECT";
    let (r, h) = send_h(&s.app, empty_req("GET", uri)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(header_receipt(&h).is_none());
}

#[tokio::test]
async fn the_native_format_has_the_receipt_in_its_metadata() {
    let s = server_of(3);
    let (_, h) = read(&s.app, "/ds/sparql", "receipt=true", ALL, JSON).await;
    let expected = header_receipt(&h).unwrap();
    let (r, h) = read(&s.app, "/ds/sparql", "receipt=true", ALL, NATIVE).await;
    assert!(header_receipt(&h).is_none());
    let meta = &r.json()["meta"];
    assert_eq!(meta["readReceipt"], expected);
    assert_eq!(meta["readReceipt"]["commit"], meta["commit"]);
    assert_eq!(meta["readReceipt"]["datasetId"], meta["datasetId"]);
}

#[tokio::test]
async fn a_send_limit_truncates() {
    let s = server_of(3);
    for (send, status) in [(2, "truncated"), (50, "complete")] {
        let params = format!("receipt=true&send={send}");
        let (_, h) = read(&s.app, "/ds/sparql", &params, ALL, JSON).await;
        let header = header_receipt(&h).unwrap();
        let (r, _) = read(&s.app, "/ds/sparql", &params, ALL, NATIVE).await;
        for receipt in [&header, &r.json()["meta"]["readReceipt"]] {
            assert_eq!(receipt["completionStatus"], status, "{receipt}");
            assert_eq!(receipt["caps"]["rows"], send, "{receipt}");
        }
    }
    // `LIMIT` is part of the question and `send` does not apply to ASK
    let limit = format!("{ALL} LIMIT 1");
    let (_, h) = read(&s.app, "/ds/sparql", "receipt=true", &limit, JSON).await;
    assert_eq!(header_receipt(&h).unwrap()["completionStatus"], "complete");
    let ask = "ASK { ?s ?p ?o }";
    let (_, h) = read(&s.app, "/ds/sparql", "receipt=true&send=1", ask, JSON).await;
    let receipt = header_receipt(&h).unwrap();
    assert_eq!(receipt["completionStatus"], "complete");
    assert!(receipt["caps"].get("rows").is_none());
}

/// A header leaves before the end of a long answer, so it makes no claim about an end
/// that can still be cut. The metadata of the native format follows the rows.
#[tokio::test(flavor = "multi_thread")]
async fn a_streamed_answer_makes_no_early_claim() {
    let s = server_of(30_000);
    let q = "SELECT ?s ?o { ?s <urn:p> ?o }";
    let (_, h) = read(&s.app, "/ds/sparql", "receipt=true", q, JSON).await;
    assert_eq!(header_receipt(&h).unwrap()["completionStatus"], "complete");
    let limited = "receipt=true&send=29000";
    let (_, h) = read(&s.app, "/ds/sparql", limited, q, JSON).await;
    assert!(header_receipt(&h).is_none());
    let (r, _) = read(&s.app, "/ds/sparql", limited, q, NATIVE).await;
    let receipt = &r.json()["meta"]["readReceipt"];
    assert_eq!(receipt["completionStatus"], "truncated");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_service_failure_is_partial() {
    let s = server_of(3);
    // a port that was free a moment ago refuses the call
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let q = format!(
        "SELECT * {{ ?s <urn:p> ?o SERVICE SILENT <http://127.0.0.1:{port}/sparql> {{ ?s ?p ?x }} }}"
    );
    let (_, h) = read(&s.app, "/ds/sparql", "receipt=true", &q, JSON).await;
    let receipt = header_receipt(&h).unwrap();
    assert_eq!(receipt["evidenceSource"], "external");
    assert_eq!(receipt["completionStatus"], "partial");
    let (r, _) = read(&s.app, "/ds/sparql", "receipt=true", &q, NATIVE).await;
    assert_eq!(
        r.json()["meta"]["readReceipt"]["completionStatus"],
        "partial"
    );
}

#[tokio::test]
async fn a_receipt_names_the_branch_and_the_past_commit() {
    let dir = tempfile::tempdir().unwrap();
    let (_st, app) = branches::setup(dir.path()).await;
    let r = post_json_body(&app, "/api/v1/datasets/ds/branches", r#"{"name":"dev"}"#).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let branch = r.json()["id"].clone();
    let q = "ASK { ?s ?p ?o }";
    let (_, h) = read(&app, "/ds/sparql", "receipt=true", q, JSON).await;
    let main = header_receipt(&h).unwrap();
    assert_eq!(main["branchId"], main["datasetId"]);
    let (_, h) = read(&app, "/ds/sparql", "receipt=true&branch=dev", q, JSON).await;
    let dev = header_receipt(&h).unwrap();
    assert_eq!(dev["dataset"], "ds");
    assert_eq!(dev["datasetId"], main["datasetId"]);
    assert_eq!(dev["branch"], "dev");
    assert_eq!(dev["branchId"], branch);
    let (_, h) = read(&app, "/ds/sparql", "receipt=true&at=1", q, JSON).await;
    assert_eq!(header_receipt(&h).unwrap()["commit"], 1);
}

#[tokio::test]
async fn a_graph_store_read_has_a_receipt() {
    let s = server_of(3);
    let uri = "/ds/data?default&receipt=true";
    for method in ["GET", "HEAD"] {
        let (r, h) = send_h(&s.app, empty_req(method, uri)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let receipt = header_receipt(&h).unwrap();
        assert_eq!(receipt["commit"], commit_header(&h));
        assert_eq!(receipt["evidenceSource"], "asserted");
        assert_eq!(receipt["completionStatus"], "complete");
    }
    let (_, h) = send_h(&s.app, empty_req("GET", "/ds/data?default")).await;
    assert!(header_receipt(&h).is_none());
    let etag = h["etag"].to_str().unwrap();
    let (r, h) = send_with_headers(&s.app, "GET", uri, &[("if-none-match", etag)], "").await;
    assert_eq!(r.status, StatusCode::NOT_MODIFIED);
    assert!(header_receipt(&h).is_none());
}

#[cfg(feature = "reasoning")]
#[tokio::test]
async fn a_receipt_agrees_with_the_inference_header() {
    const DATA: &str = "@prefix ex: <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:C rdfs:subClassOf ex:B . ex:x a ex:C .";
    const B: &str = "SELECT ?s { ?s a <http://ex.org/B> }";
    let dir = tempfile::tempdir().unwrap();
    let st = open_app_state(dir.path(), StoreOptions::default(), |_| {});
    st.create("t", DbType::Persistent).unwrap();
    let ds = st.get("t").unwrap();
    load_rdf(&ds.store, DATA, oxrdfio::RdfFormat::Turtle);
    let app = router(st.clone());
    let read = |params: &'static str| read(&app, "/t/sparql", params, B, JSON);

    let (_, h) = read("receipt=true&reasoning=demand&reasoningProfile=rdfs-simple").await;
    let receipt = header_receipt(&h).unwrap();
    assert_eq!(receipt["evidenceSource"], "derived");
    assert_eq!(
        receipt["effectiveReasoning"],
        json!({ "profile": "rdfs-simple", "freshness": "fresh" })
    );

    let request = sparkles::reasoning::ReasonRequest::default();
    ds.dataset.reasoning().run(&request).unwrap();
    let (_, h) = read("receipt=true").await;
    assert!(!h.contains_key("sparkles-inferences"));
    let receipt = header_receipt(&h).unwrap();
    assert_eq!(receipt["evidenceSource"], "materialized");
    assert_eq!(receipt["effectiveReasoning"]["freshness"], "fresh");
    let materialized = commit_header(&h);

    load_rdf(
        &ds.store,
        "<http://ex.org/y> a <http://ex.org/C> .",
        oxrdfio::RdfFormat::Turtle,
    );
    let (_, h) = read("receipt=true").await;
    assert_eq!(h["sparkles-inferences"], "stale; commits-since=1");
    let receipt = header_receipt(&h).unwrap();
    assert_eq!(receipt["evidenceSource"], "materialized");
    assert_eq!(receipt["effectiveReasoning"]["freshness"], "stale");
    assert_eq!(receipt["effectiveReasoning"]["commitsSince"], 1);

    // the record describes the head, so a past state's inferences are of an unknown run
    let past = format!("/t/sparql?receipt=true&at={materialized}&query={}", enc(B));
    let (r, h) = send_h(&app, empty_req("GET", &past)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let reasoning = header_receipt(&h).unwrap()["effectiveReasoning"].clone();
    assert_eq!(reasoning["profile"], "unknown");
    assert_eq!(reasoning["freshness"], "unknown");
    assert!(reasoning.get("commitsSince").is_none());

    let (_, h) = read("receipt=true&reasoning=false").await;
    let receipt = header_receipt(&h).unwrap();
    assert_eq!(receipt["evidenceSource"], "asserted");
    assert_eq!(receipt["effectiveReasoning"]["profile"], "none");
}

/// A dataset `t` whose class hierarchy makes `ex:x` an instance of `ex:B`, with its
/// materialization when `run` is set.
#[cfg(feature = "reasoning")]
fn classes(run: bool) -> (tempfile::TempDir, Arc<AppState>, Router) {
    let dir = tempfile::tempdir().unwrap();
    let st = open_app_state(dir.path(), StoreOptions::default(), |_| {});
    st.create("t", DbType::Persistent).unwrap();
    let ds = st.get("t").unwrap();
    let data = "@prefix ex: <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:C rdfs:subClassOf ex:B . ex:x a ex:C .";
    load_rdf(&ds.store, data, oxrdfio::RdfFormat::Turtle);
    if run {
        let request = sparkles::reasoning::ReasonRequest::default();
        ds.dataset.reasoning().run(&request).unwrap();
    }
    let app = router(st.clone());
    (dir, st, app)
}

/// A dataset clause or a protocol dataset replaces the default graph that the inferences
/// join, so neither the receipt nor `Sparkles-Inferences` mentions them.
#[cfg(feature = "reasoning")]
#[tokio::test]
async fn a_named_dataset_leaves_the_inferences_out() {
    let (_dir, st, app) = classes(true);
    // the inferences are stale, which the header says when a read includes them
    let more = "<http://ex.org/y> a <http://ex.org/C> .";
    let ds = st.get("t").unwrap();
    load_rdf(&ds.store, more, oxrdfio::RdfFormat::Turtle);
    let ask = "ASK { ?s ?p ?o }";
    let other = enc("http://ex.org/g");
    let inferred = enc("urn:x-sparkles:inferred");
    let union = enc("urn:x-arq:UnionGraph");
    for (params, query, source) in [
        (String::new(), ask, "materialized"),
        (
            String::new(),
            "ASK FROM <http://ex.org/g> { ?s ?p ?o }",
            "asserted",
        ),
        (
            String::new(),
            "ASK FROM <urn:x-sparkles:inferred> { ?s ?p ?o }",
            "materialized",
        ),
        (format!("default-graph-uri={other}"), ask, "asserted"),
        (format!("named-graph-uri={other}"), ask, "asserted"),
        (format!("default-graph-uri={inferred}"), ask, "materialized"),
        (format!("default-graph-uri={union}"), ask, "materialized"),
        (
            format!("default-graph-uri={union}&reasoning=false"),
            ask,
            "asserted",
        ),
    ] {
        let params = format!("receipt=true&{params}");
        let (_, h) = read(&app, "/t/sparql", &params, query, JSON).await;
        let receipt = header_receipt(&h).unwrap();
        assert_eq!(receipt["evidenceSource"], source, "{params} {query}");
        assert_eq!(
            h.contains_key("sparkles-inferences"),
            source == "materialized",
            "{params} {query}"
        );
    }
}

/// The vocabulary keeps the inferred graph's IRI after the graph is cleared, and a triple
/// can mention it, so only the graph's quads make a read one of inferences.
#[cfg(feature = "reasoning")]
#[tokio::test]
async fn an_absent_inferred_graph_is_no_evidence() {
    const NAMED: &str = "SELECT * { GRAPH ?g { ?s ?p ?o } }";
    async fn source(app: &Router, query: &str) -> J {
        let (_, h) = read(app, "/t/sparql", "receipt=true", query, JSON).await;
        header_receipt(&h).unwrap()["evidenceSource"].clone()
    }
    let (_dir, st, app) = classes(false);
    let ds = st.get("t").unwrap();
    ds.dataset
        .update("INSERT DATA { <urn:s> <urn:p> <urn:x-sparkles:inferred> }")
        .unwrap();
    assert_eq!(source(&app, NAMED).await, "asserted");

    let request = sparkles::reasoning::ReasonRequest::default();
    ds.dataset.reasoning().run(&request).unwrap();
    assert_eq!(source(&app, NAMED).await, "materialized");
    assert_eq!(source(&app, "ASK { ?s ?p ?o }").await, "materialized");
    let export = "/t/data?graph=union&receipt=true";
    let (_, h) = send_h(&app, empty_req("GET", export)).await;
    assert_eq!(
        header_receipt(&h).unwrap()["evidenceSource"],
        "materialized"
    );

    // the record outlives the graph's quads
    ds.dataset
        .update("CLEAR GRAPH <urn:x-sparkles:inferred>")
        .unwrap();
    assert!(ds.dataset.reasoning().record().is_some());
    for query in [NAMED, "ASK { ?s ?p ?o }"] {
        assert_eq!(source(&app, query).await, "asserted", "{query}");
    }
    let (_, h) = send_h(&app, empty_req("GET", export)).await;
    assert_eq!(header_receipt(&h).unwrap()["evidenceSource"], "asserted");
}

/// The receipt and `Sparkles-Inferences` state one decision, which does not follow from the
/// options alone, and a read that asks for no receipt has the same header.
#[cfg(feature = "reasoning")]
#[tokio::test]
async fn the_inference_header_follows_what_a_read_could_see() {
    const PLAIN: &str = "ASK { ?s ?p ?o }";
    const FROM: &str = "ASK FROM <urn:x-sparkles:inferred> { ?s ?p ?o }";
    const GRAPH: &str = "ASK { GRAPH <urn:x-sparkles:inferred> { ?s ?p ?o } }";
    const EVERY: &str = "SELECT * { graph ?g { ?s ?p ?o } }";
    let (_dir, st, app) = classes(true);
    let ds = st.get("t").unwrap();
    ds.dataset
        .update("INSERT DATA { <http://ex.org/y> a <http://ex.org/C> }")
        .unwrap();
    let check = async |params: &str, query: &str, header: Option<&str>| {
        for execution in ["auto", "streaming"] {
            let params = format!("execution={execution}&{params}");
            let asked = format!("receipt=true&{params}");
            let (_, h) = read(&app, "/t/sparql", &asked, query, JSON).await;
            let receipt = header_receipt(&h).unwrap();
            let reasoning = &receipt["effectiveReasoning"];
            let what = format!("{params} {query}: {receipt}");
            if header.is_some() {
                assert_eq!(receipt["evidenceSource"], "materialized", "{what}");
                assert_eq!(reasoning["freshness"], "stale", "{what}");
                assert_eq!(reasoning["commitsSince"], 1, "{what}");
            } else {
                assert_eq!(receipt["evidenceSource"], "asserted", "{what}");
                assert_eq!(reasoning["profile"], "none", "{what}");
            }
            let (_, unasked) = read(&app, "/t/sparql", &params, query, JSON).await;
            for h in [&h, &unasked] {
                let sent = h.get("sparkles-inferences").map(|v| v.to_str().unwrap());
                assert_eq!(sent, header, "{what}");
            }
        }
    };
    let stale = Some("stale; commits-since=1");
    // the overlay is off, and the query names the graph itself
    check("reasoning=false", PLAIN, None).await;
    for query in [FROM, GRAPH, EVERY] {
        check("reasoning=false", query, stale).await;
    }
    check("", PLAIN, stale).await;

    // the overlay is on and adds nothing, although the record stays and is stale
    ds.dataset
        .update("CLEAR GRAPH <urn:x-sparkles:inferred>")
        .unwrap();
    ds.dataset
        .update("INSERT DATA { <http://ex.org/z> a <http://ex.org/C> }")
        .unwrap();
    assert!(ds.dataset.reasoning().record().is_some());
    for params in ["", "reasoning=true", "reasoning=false"] {
        for query in [PLAIN, FROM, GRAPH, EVERY] {
            check(params, query, None).await;
        }
    }
}

/// The executor compares a past state with the head's record, which a later run under
/// another profile replaced. Neither its profile nor its freshness is the past state's.
#[cfg(feature = "reasoning")]
#[tokio::test]
async fn a_later_run_does_not_relabel_a_past_auto_read() {
    const B: &str = "SELECT ?s { ?s a <http://ex.org/B> }";
    let (_dir, st, app) = classes(true);
    let ds = st.get("t").unwrap();
    ds.dataset
        .set_query_reasoning(Some(sparkles::reasoning::QuerySetting {
            stale: Some("allow".into()),
            ..Default::default()
        }))
        .unwrap();
    let insert = |name: &str| {
        ds.dataset
            .update(&format!(
                "INSERT DATA {{ <http://ex.org/{name}> a <http://ex.org/C> }}"
            ))
            .unwrap();
    };
    insert("y");
    let past = ds.store.snapshot().commit;
    insert("z");
    let check = async |freshness: &str| {
        for execution in ["auto", "streaming"] {
            let params = format!("receipt=true&reasoning=auto&execution={execution}&at={past}");
            let (r, h) = read(&app, "/t/sparql", &params, B, JSON).await;
            assert_eq!(
                r.json()["results"]["bindings"].as_array().unwrap().len(),
                1,
                "{}",
                r.text()
            );
            let receipt = header_receipt(&h).unwrap();
            assert_eq!(receipt["commit"], past);
            assert_eq!(receipt["evidenceSource"], "materialized");
            assert_eq!(
                receipt["effectiveReasoning"],
                json!({ "profile": "unknown", "freshness": freshness }),
                "{execution}"
            );
            assert_eq!(h["sparkles-inferences"], freshness, "{execution}");
        }
    };
    // the record is still that of the run whose inferences the past state holds
    check("stale").await;
    let request = sparkles::reasoning::ReasonRequest {
        profile: sparkles_reasoner::Profile::RdfsSimple,
        ..Default::default()
    };
    ds.dataset.reasoning().run(&request).unwrap();
    let record = ds.dataset.reasoning().record().unwrap();
    assert_eq!(record.profile, "rdfs-simple");
    assert!(record.commit.unwrap() > past);
    check("unknown").await;
}

/// A DESCRIBE derives while its answer is written, which is after the receipt is made.
#[cfg(feature = "reasoning")]
#[tokio::test]
async fn a_described_resource_counts_its_derived_facts() {
    let (_dir, _st, app) = classes(false);
    let params = "receipt=true&reasoning=demand&reasoningProfile=rdfs-simple";
    let query = "DESCRIBE <http://ex.org/x>";
    for execution in ["auto", "streaming"] {
        let params = format!("{params}&execution={execution}");
        let (r, h) = read(&app, "/t/sparql", &params, query, "application/n-triples").await;
        assert!(r.text().contains("<http://ex.org/B>"), "{}", r.text());
        let receipt = header_receipt(&h).unwrap();
        assert_eq!(receipt["evidenceSource"], "derived", "{execution}");
        assert_eq!(receipt["effectiveReasoning"]["profile"], "rdfs-simple");
        let (r, _) = read(&app, "/t/sparql", &params, query, NATIVE).await;
        assert_eq!(r.json()["meta"]["readReceipt"], receipt, "{execution}");
    }
}
