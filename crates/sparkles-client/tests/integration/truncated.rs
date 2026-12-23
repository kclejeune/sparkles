//! A Sparkles server that fails after a streamed response has started aborts the
//! transfer: the connection closes without the final chunk. The rows before the cut are
//! well formed, so the client must report the transfer error rather than a shorter answer.

use sparkles_client::{Client, Execution, QueryOptions};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Answer every request with `content_type`, one chunk holding `body`, and then a closed
/// connection. Each request's head is kept in `seen`.
async fn cutting_server(
    content_type: &'static str,
    body: &'static str,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let heads = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let heads = heads.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    request.extend_from_slice(&buf[..n]);
                }
                heads
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&request).into_owned());
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\n\
                     x-request-id: cut-off\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
                // no terminating zero-length chunk: the transfer is cut off
            });
        }
    });
    (base, seen)
}

#[tokio::test]
async fn a_cut_off_graph_answer_is_an_error() {
    let (base, _) = cutting_server(
        "application/n-triples",
        "<urn:s> <urn:p> <urn:o> .\n<urn:s> <urn:p> <urn:o2> .\n",
    )
    .await;
    let client = Client::new(&base).unwrap();
    let mut triples = client
        .dataset("ds")
        .construct("CONSTRUCT {?s ?p ?o} WHERE {?s ?p ?o}")
        .await
        .unwrap();
    let mut read = 0;
    let mut failed = false;
    while let Some(t) = triples.next().await {
        match t {
            Ok(_) => read += 1,
            Err(e) => {
                assert_eq!(e.request_id(), Some("cut-off"));
                failed = true;
                break;
            }
        }
    }
    assert!(
        failed,
        "a truncated N-Triples body ended cleanly after {read} triples"
    );
}

#[tokio::test]
async fn a_cut_off_select_answer_is_an_error() {
    let (base, seen) = cutting_server(
        "application/sparql-results+json",
        r#"{"head":{"vars":["s"]},"results":{"bindings":[{"s":{"type":"uri","value":"urn:s"}}"#,
    )
    .await;
    let client = Client::new(&base).unwrap();
    let ds = client.dataset("ds");
    let opts = QueryOptions::new()
        .execution(Execution::Auto)
        .aggregate_errors(sparkles_client::AggregateErrors::Spec);
    let result = ds.query_with("SELECT ?s WHERE {?s ?p ?o}", &opts).await;
    let failed = match result.and_then(|r| r.into_solutions()) {
        Err(e) => {
            assert_eq!(e.request_id(), Some("cut-off"));
            true
        }
        Ok(mut solutions) => {
            let mut failed = false;
            while let Some(s) = solutions.next().await {
                if let Err(e) = s {
                    assert_eq!(e.request_id(), Some("cut-off"));
                    failed = true;
                    break;
                }
            }
            failed
        }
    };
    assert!(failed, "a truncated JSON body ended cleanly");
    // the mode reaches the server
    assert!(seen.lock().unwrap()[0].contains("execution=auto"));
    assert!(seen.lock().unwrap()[0].contains("aggregate-errors=spec"));
}

/// Split even the UTF-8 code points between HTTP chunks. The transport itself
/// finishes normally, so a truncated term must fail in the parser.
async fn chunked_response(media: &'static str, data: String) -> Client {
    use axum::{Router, body::Body, routing::any};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(any(move || {
        let bytes = data.clone().into_bytes();
        async move {
            let chunks = bytes.into_iter().map(|b| Ok::<_, std::io::Error>(vec![b]));
            (
                [("content-type", media)],
                Body::from_stream(futures_util::stream::iter(chunks)),
            )
        }
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Client::new(&base).unwrap()
}

#[tokio::test]
async fn split_solutions_and_quads_match_the_file_reader() {
    use sparkles_client::oxrdf::Term;
    let cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../testsuite/consolidation/results.json"
    ))
    .unwrap();
    let select = "SELECT * WHERE {}";
    let json = "application/sparql-results+json";
    let nq = "application/n-quads";
    let client = chunked_response(json, cases["solutions"].to_string()).await;
    let rows = client
        .dataset("ds")
        .select(select)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows[0].get("absent").is_none());
    assert!(matches!(rows[0].get("s"), Some(Term::Literal(l)) if l.value() == "café"));
    let client = chunked_response(nq, cases["quads"].as_str().unwrap().into()).await;
    let quads = client
        .dataset("ds")
        .get_dataset()
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(quads.len(), 2);
    assert!(matches!(quads[1].object, Term::Triple(_)));
    assert_eq!(rows[1].get("s"), Some(&quads[1].object));
    let client = chunked_response(json, cases["badSolutions"].as_str().unwrap().into()).await;
    let rows = client.dataset("ds").select(select).await.unwrap();
    assert!(rows.collect().await.is_err());
    let client = chunked_response(nq, cases["badQuads"].as_str().unwrap().into()).await;
    let quads = client.dataset("ds").get_dataset().await.unwrap();
    assert!(quads.collect().await.is_err());
}
