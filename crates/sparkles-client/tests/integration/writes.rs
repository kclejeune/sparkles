//! Streaming request bodies against a receiver that records only complete requests.
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Uri},
    response::Response,
};
use futures_util::{StreamExt, stream};
use sparkles_client::{
    CancellationToken, Client, Dataset, Error, Load, PatchBody, PatchFormat, RdfBody, RdfFormat,
    UploadOptions, UploadPart,
    oxrdf::{Literal, NamedNode, Quad, Triple},
};
use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

const RECEIPT: &str = r#"{"dataset":"ds","datasetId":"12345678-1234-1234-1234-123456789012","committed":true,"commit":{"seq":7,"ref":"commit:7","kind":"upload","generation":"gen-1","bulk":true},"aborted":false,"inserted":1,"deleted":0}"#;
const REFUSED: &str = r#"{"writeOutcome":"not-committed","retryable":true}"#;

struct Sent {
    uri: Uri,
    headers: HeaderMap,
    bytes: Bytes,
}
type Log = Arc<Mutex<Vec<Sent>>>;

async fn mock(status: u16, reply: impl Into<Bytes>) -> (Dataset, Log) {
    mock_with_branch(status, reply, None).await
}

async fn mock_with_branch(
    status: u16,
    reply: impl Into<Bytes>,
    branch: Option<&'static str>,
) -> (Dataset, Log) {
    let log = Log::default();
    let reply = reply.into();
    let app = Router::new()
        .fallback(axum::routing::post(
            move |State(log): State<Log>, uri: Uri, headers: HeaderMap, bytes: Bytes| {
                let reply = reply.clone();
                async move {
                    let mut log = log.lock().unwrap();
                    log.push(Sent {
                        uri,
                        headers,
                        bytes,
                    });
                    let (code, body) = if log.len() == 1 {
                        (status, reply)
                    } else {
                        (200, Bytes::from_static(RECEIPT.as_bytes()))
                    };
                    let mut response = Response::builder().status(code);
                    if let Some(branch) = branch {
                        response = response.header("sparkles-branch", branch);
                    }
                    response
                        .header("content-type", "application/json")
                        .header("retry-after", "0")
                        .header("location", "/ds/redirected")
                        .body(axum::body::Body::from(body))
                        .unwrap()
                }
            },
        ))
        .with_state(log.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = Client::new(format!("http://{}", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (client.dataset("ds"), log)
}

#[tokio::test]
async fn one_shot_and_staged_writes_obey_refusal_and_redirect_rules() {
    for (code, reply, replay, attempts) in [
        (503, REFUSED, false, 1),
        (503, REFUSED, true, 2),
        (429, REFUSED, true, 2),
        (
            503,
            r#"{"writeOutcome":"unknown","retryable":true}"#,
            true,
            1,
        ),
        (307, REFUSED, true, 1),
        (308, REFUSED, true, 1),
    ] {
        let (ds, log) = mock(code, reply).await;
        let bytes = vec![42; 131073];
        let patch = PatchBody::reader(std::io::Cursor::new(bytes.clone()), PatchFormat::Binary);
        let mut opts = UploadOptions::new();
        if replay {
            opts = opts.stage_for_replay(bytes.len() as u64);
        }
        let result = ds.load_with(Load::Patch(patch.clone()), &opts).await;
        if attempts == 2 {
            assert_eq!(result.unwrap().commit_seq, Some(7));
        } else {
            assert_eq!(result.unwrap_err().status(), Some(code));
        }
        assert!(matches!(
            ds.load_with(Load::Patch(patch), &opts).await,
            Err(Error::Config(_))
        ));
        let sent = log.lock().unwrap();
        assert_eq!(sent.len(), attempts);
        for request in sent.iter() {
            assert_eq!(request.bytes, bytes);
            assert_eq!(
                request.headers["content-type"],
                "application/rdf-patch+thrift"
            );
            assert_eq!(request.uri, "/api/v1/datasets/ds/patch?receipt=true");
        }
    }
}

fn triple(value: &str) -> Triple {
    Triple::new(
        NamedNode::new("urn:s").unwrap(),
        NamedNode::new("urn:p").unwrap(),
        Literal::new_simple_literal(value),
    )
}

#[tokio::test]
async fn streamed_terms_keep_escapes_graphs_and_one_commit() {
    let (ds, log) = mock(200, RECEIPT).await;
    let term = triple(&"x\n\"".repeat(24000));
    let quad = Quad::new(
        term.subject.clone(),
        term.predicate.clone(),
        term.object.clone(),
        NamedNode::new("urn:g").unwrap(),
    );
    let triples = RdfBody::triple_stream(stream::iter([Ok(term.clone()), Ok(triple("end"))]));
    let quads = RdfBody::quad_stream(stream::iter([Ok(quad.clone())]));
    for body in [triples, quads, RdfBody::quads([&quad])] {
        let r = ds
            .load_with(Load::Rdf(body), &UploadOptions::new())
            .await
            .unwrap();
        assert_eq!(r.committed, Some(true));
    }
    let sent = log.lock().unwrap();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0].uri, "/ds/data?receipt=true&default=");
    assert_eq!(sent[0].bytes, format!("{term} .\n{} .\n", triple("end")));
    for request in &sent[1..] {
        assert_eq!(request.uri, "/ds/data?receipt=true");
        assert_eq!(request.bytes, format!("{quad} .\n"));
        assert_eq!(request.headers["content-type"], "application/n-quads");
    }
}

#[tokio::test]
async fn staging_cancellation_deadline_and_producer_failure_do_not_send() {
    let (ds, log) = mock(200, RECEIPT).await;
    let opts = UploadOptions::new().stage_for_replay(100);
    let body = RdfBody::triple_stream(stream::iter([
        Ok(triple("a")),
        Err(io::Error::other("producer failed")),
    ]));
    let err = ds.load_with(Load::Rdf(body), &opts).await.unwrap_err();
    assert!(matches!(err, Error::Io { .. }) && err.to_string().contains("producer failed"));
    let token = CancellationToken::new();
    let cancel = token.clone();
    let stalled = stream::once(async move {
        cancel.cancel();
        Ok(triple("first"))
    })
    .chain(stream::pending());
    let body = RdfBody::triple_stream(stalled);
    let err = ds
        .load_with(Load::Rdf(body), &opts.clone().cancel(token))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Cancelled));
    let body = RdfBody::quad_stream(stream::pending());
    let err = ds
        .load_with(Load::Rdf(body), &opts.deadline(Duration::from_millis(20)))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Deadline(_)));
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn multipart_readers_share_one_budget_and_veto_replay_together() {
    let parts = || {
        ["a.nt", "b.nt"]
            .map(|name| {
                let body = RdfBody::reader(&b"abc"[..], RdfFormat::NTriples);
                UploadPart::document(name, name, body).unwrap()
            })
            .to_vec()
    };
    let (ds, log) = mock(503, REFUSED).await;
    let too_small = UploadOptions::new().stage_for_replay(5);
    let error = ds.upload(parts(), &too_small).await.unwrap_err();
    assert!(error.to_string().contains("staging limit"));
    assert!(log.lock().unwrap().is_empty());
    let err = ds.upload(parts(), &UploadOptions::new()).await.unwrap_err();
    assert_eq!(err.status(), Some(503));
    assert_eq!(log.lock().unwrap().len(), 1);
    let (ds, log) = mock(503, REFUSED).await;
    ds.upload(parts(), &UploadOptions::new().stage_for_replay(6))
        .await
        .unwrap();
    let sent = log.lock().unwrap();
    assert_eq!(sent.len(), 2);
    for r in sent.iter() {
        assert_eq!(r.uri, "/api/v1/datasets/ds/upload?receipt=true");
        // Parse multipart parts using the request's boundary so a random hex boundary
        // containing "abc" cannot affect the payload count.
        let content_type = r.headers["content-type"].to_str().unwrap();
        let boundary = content_type
            .split("boundary=")
            .nth(1)
            .unwrap()
            .trim_matches('"');
        let delimiter = format!("--{boundary}");
        let body = std::str::from_utf8(&r.bytes).unwrap();
        let payloads: Vec<&str> = body
            .split(&delimiter)
            .filter_map(|part| {
                part.split_once("\r\n\r\n")
                    .map(|(_, p)| p.trim_end_matches("\r\n"))
            })
            .collect();
        assert_eq!(payloads, vec!["abc", "abc"]);
    }
}

#[tokio::test]
async fn inconsistent_patch_receipts_are_unknown_without_replay() {
    for invalid in [
        RECEIPT.replace("\"aborted\":false", "\"aborted\":true"),
        RECEIPT.replace("\"ds\"", "\"another\""),
        RECEIPT.replace("\"deleted\":0", "\"deleted\":null"),
    ] {
        let (ds, log) = mock(200, invalid).await;
        let body = PatchBody::bytes("TA .", PatchFormat::Text);
        let err = ds
            .load_with(Load::Patch(body), &UploadOptions::new())
            .await
            .unwrap_err();
        assert!(matches!(err, Error::UnknownReceipt { .. }));
        assert_eq!(log.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn cancelling_an_in_flight_stream_drops_the_producer_without_an_eof() {
    let (ds, log) = mock(200, RECEIPT).await;
    let (dropped, done) = tokio::sync::oneshot::channel::<()>();
    let token = CancellationToken::new();
    let cancel = token.clone();
    let stream = stream::iter([Ok(triple("start"))]).chain(stream::once(async move {
        cancel.cancel();
        let _keep = dropped;
        std::future::pending().await
    }));
    let opts = UploadOptions::new()
        .cancel(token)
        .deadline(Duration::from_secs(5));
    let result = ds
        .load_with(Load::Rdf(RdfBody::triple_stream(stream)), &opts)
        .await;
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(
        tokio::time::timeout(Duration::from_secs(2), done)
            .await
            .unwrap()
            .is_err()
    );
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn typed_bytes_and_borrowed_terms_can_be_reopened_after_spilling() {
    let (ds, log) = mock(200, RECEIPT).await;
    let body = RdfBody::bytes("compressed", RdfFormat::Turtle)
        .content_encoding("zstd")
        .unwrap();
    ds.load_with(Load::Rdf(body), &UploadOptions::new().graph("urn:g"))
        .await
        .unwrap();
    let triple = triple("value");
    let body = RdfBody::triples(std::iter::repeat_n(&triple, 4096));
    for _ in 0..2 {
        ds.load_with(Load::Rdf(body.clone()), &UploadOptions::new())
            .await
            .unwrap();
    }
    let sent = log.lock().unwrap();
    assert_eq!(sent[0].headers["content-encoding"], "zstd");
    assert_eq!(sent[0].uri, "/ds/data?receipt=true&graph=urn%3Ag");
    assert_eq!(sent[1].bytes, format!("{triple} .\n").repeat(4096));
    assert_eq!(sent[1].bytes, sent[2].bytes);
}

#[tokio::test]
async fn non_main_writes_require_branch_evidence_without_replaying() {
    for (input, expected) in [
        (
            Load::Rdf(RdfBody::bytes("data", RdfFormat::Turtle)),
            "/ds%40review/data?receipt=true&default=",
        ),
        (
            Load::Multipart(vec![UploadPart::bytes("a.ttl", "data")]),
            "/api/v1/datasets/ds/upload?branch=review&receipt=true",
        ),
        (
            Load::Patch(PatchBody::bytes("TA .", PatchFormat::Text)),
            "/api/v1/datasets/ds/patch?branch=review&receipt=true",
        ),
    ] {
        let (ds, log) = mock(200, RECEIPT).await;
        let review = ds.client().dataset("ds@review");
        let error = review
            .load_with(input, &UploadOptions::new())
            .await
            .unwrap_err();
        assert!(matches!(error, Error::UnknownReceipt { .. }));
        let sent = log.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].uri, expected);
    }
    for (reply, header) in [
        (RECEIPT.replace("\"ds\"", "\"ds@review\""), None),
        (
            RECEIPT.replace("\"ds\"", "\"ds\",\"branch\":\"review\""),
            None,
        ),
        (RECEIPT.into(), Some("review")),
    ] {
        let (ds, log) = mock_with_branch(200, reply, header).await;
        ds.client()
            .dataset("ds@review")
            .load_with(
                Load::Rdf(RdfBody::bytes("data", RdfFormat::Turtle)),
                &UploadOptions::new(),
            )
            .await
            .unwrap();
        assert_eq!(log.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn aborted_patch_receipts_require_zero_changes() {
    for (inserted, deleted) in [(1, 0), (0, 1)] {
        let mut aborted: serde_json::Value = serde_json::from_str(RECEIPT).unwrap();
        aborted["aborted"] = true.into();
        aborted["committed"] = false.into();
        aborted["inserted"] = inserted.into();
        aborted["deleted"] = deleted.into();
        let (ds, log) = mock(200, aborted.to_string()).await;
        let result = ds
            .load_with(
                Load::Patch(PatchBody::bytes("TA .", PatchFormat::Text)),
                &UploadOptions::new(),
            )
            .await;
        assert!(matches!(result, Err(Error::UnknownReceipt { .. })));
        assert_eq!(log.lock().unwrap().len(), 1);
    }
}
