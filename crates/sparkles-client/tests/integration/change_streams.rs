//! Change feeds as event streams and as RDF Patches.

use crate::admin_mock::{DS, start};
use axum::body::Body;
use axum::response::Response;
use oxrdf::NamedNode;
use sparkles_client::{At, CancellationToken, ChangesOptions, Error, Graph, PatchFormat};
use std::time::Duration;

fn commit(seq: u64) -> String {
    format!(
        "event: commit\nid: {seq}\ndata: {{\"commit\":{{\"bulk\":false,\"generation\":\"g\",\"kind\":\"update\",\"parent\":null,\"ref\":\"commit:{seq}\",\"seq\":{seq}}},\"added\":1,\"removed\":0,\"complete\":true,\"changes\":[{{\"op\":\"A\",\"subject\":\"<urn:s>\",\"predicate\":\"<urn:p>\",\"object\":\"\\\"é\\\"\",\"graph\":null}}]}}\n\n"
    )
}

#[tokio::test]
async fn a_stream_lists_commits_and_tells_where_to_go_on() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds@topic");
    // a cursor event passes commits that do not touch the graph
    mock.events(
        format!(
            ":\n\n{}{}id: 9\n\nevent: commit\nid: 10\n",
            commit(5),
            commit(6)
        ),
        false,
    );
    let options = ChangesOptions::new()
        .after(At::Commit(4))
        .limit(50)
        .graph(NamedNode::new("urn:g").unwrap());
    let mut stream = ds.changes_stream(&options).await.unwrap();
    assert_eq!(stream.position(), Some(4));
    assert_eq!(stream.meta().status, 200);
    let first = stream.next().await.unwrap().unwrap();
    assert_eq!(first.commit.seq, 5);
    assert_eq!(first.changes.unwrap()[0].object, "\"é\"");
    assert_eq!(stream.position(), Some(5));
    assert_eq!(stream.next().await.unwrap().unwrap().commit.seq, 6);
    // the last event has no blank line, so it does not count
    assert!(stream.next().await.is_none());
    assert!(stream.next().await.is_none());
    assert_eq!(stream.position(), Some(9));
    let seen = mock.request();
    assert_eq!(seen.accept, "text/event-stream");
    assert_eq!(
        seen.line,
        format!("GET {DS}/change-feed?branch=topic&after=commit:4&limit=50&graph=urn:g")
    );
}

#[tokio::test]
async fn an_error_event_is_a_status_error_that_ends_the_stream() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    for (code, status) in [
        ("access-changed", 409),
        ("history-gone", 410),
        ("changes-too-large", 507),
        ("over-budget", 503),
        ("new", 500),
    ] {
        let failure = format!("event: error\ndata: {{\"error\":\"stop\",\"code\":\"{code}\"}}\n\n");
        mock.events(format!("{}{failure}{}", commit(5), commit(6)), false);
        let options = ChangesOptions::new();
        let mut stream = ds.changes_stream(&options).await.unwrap();
        assert_eq!(stream.position(), None);
        assert!(stream.next().await.unwrap().is_ok());
        let error = stream.next().await.unwrap().unwrap_err();
        assert_eq!((error.status(), error.code()), (Some(status), Some(code)));
        assert!(stream.next().await.is_none());
        assert_eq!(stream.position(), Some(5));
    }
}

#[tokio::test]
async fn a_malformed_event_does_not_move_the_position() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    mock.events(
        format!("{}event: commit\nid: 6\ndata: {{\n\n", commit(5)),
        false,
    );
    let mut stream = ds.changes_stream(&ChangesOptions::new()).await.unwrap();
    stream.next().await.unwrap().unwrap();
    let error = stream.next().await.unwrap().unwrap_err();
    assert!(matches!(error, Error::Parse { .. }), "{error:?}");
    assert!(stream.next().await.is_none());
    assert_eq!(stream.position(), Some(5));
}

#[tokio::test]
async fn cancellation_deadlines_and_idle_limits_end_an_open_stream() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");

    let token = CancellationToken::new();
    mock.events(commit(5), true);
    let options = ChangesOptions::new().cancel(token.clone());
    let mut stream = ds.changes_stream(&options).await.unwrap();
    stream.next().await.unwrap().unwrap();
    // A dropped call loses nothing.
    let quiet = tokio::time::timeout(Duration::from_millis(50), stream.next()).await;
    assert!(quiet.is_err());
    token.cancel();
    let error = stream.next().await.unwrap().unwrap_err();
    assert!(matches!(error, Error::Cancelled), "{error:?}");
    assert!(stream.next().await.is_none());
    assert_eq!(stream.position(), Some(5));

    let limit = Duration::from_millis(300);
    mock.events(commit(5), true);
    let options = ChangesOptions::new().deadline(limit);
    let mut stream = ds.changes_stream(&options).await.unwrap();
    stream.next().await.unwrap().unwrap();
    let error = stream.next().await.unwrap().unwrap_err();
    assert!(
        matches!(error, Error::Deadline(d) if d == limit),
        "{error:?}"
    );

    mock.events(commit(5), true);
    let options = ChangesOptions::new().transfer_idle_timeout(limit);
    let mut stream = ds.changes_stream(&options).await.unwrap();
    stream.next().await.unwrap().unwrap();
    let error = stream.next().await.unwrap().unwrap_err();
    assert!(
        matches!(error, Error::TransferIdle(d) if d == limit),
        "{error:?}"
    );
}

#[tokio::test]
async fn cancellation_and_deadlines_hold_back_commits_that_have_arrived() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let both = format!("{}{}", commit(5), commit(6));

    let token = CancellationToken::new();
    mock.events(both.clone(), true);
    let options = ChangesOptions::new().cancel(token.clone());
    let mut stream = ds.changes_stream(&options).await.unwrap();
    assert_eq!(stream.next().await.unwrap().unwrap().commit.seq, 5);
    token.cancel();
    let error = stream.next().await.unwrap().unwrap_err();
    assert!(matches!(error, Error::Cancelled), "{error:?}");
    assert!(stream.next().await.is_none());
    assert_eq!(stream.position(), Some(5));

    let limit = Duration::from_millis(500);
    mock.events(both, true);
    let options = ChangesOptions::new().deadline(limit);
    let mut stream = ds.changes_stream(&options).await.unwrap();
    assert_eq!(stream.next().await.unwrap().unwrap().commit.seq, 5);
    tokio::time::sleep(limit).await;
    let error = stream.next().await.unwrap().unwrap_err();
    assert!(
        matches!(error, Error::Deadline(d) if d == limit),
        "{error:?}"
    );
    assert!(stream.next().await.is_none());
    assert_eq!(stream.position(), Some(5));
}

#[tokio::test]
async fn a_stream_refuses_what_it_cannot_do() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    for options in [
        ChangesOptions::new().wait(Duration::from_secs(1)),
        ChangesOptions::new().graph(Graph::Union),
    ] {
        let error = ds.changes_stream(&options).await.unwrap_err();
        assert!(matches!(error, Error::Config(_)), "{error:?}");
    }
    assert_eq!(mock.count(), 0);

    mock.json(200, "{}");
    let error = ds.changes_stream(&ChangesOptions::new()).await.unwrap_err();
    assert!(matches!(error, Error::MediaType(_)), "{error:?}");
    mock.json(403, r#"{"error":"no","code":"forbidden"}"#);
    let error = ds.changes_stream(&ChangesOptions::new()).await.unwrap_err();
    assert_eq!(error.code(), Some("forbidden"));
}

#[tokio::test]
async fn a_page_arrives_as_rdf_patches() {
    const PATCH: &str = "TX .\nA <urn:s> <urn:p> \"1\" .\nTC .\n";
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    for (format, media) in [
        (PatchFormat::Text, "application/rdf-patch"),
        (PatchFormat::Binary, "application/rdf-patch+thrift"),
    ] {
        let reply = Response::builder()
            .header("content-type", media)
            .header("sparkles-changes-next", "8")
            .body(Body::from(PATCH));
        mock.respond(reply.unwrap());
        let options = ChangesOptions::new()
            .after(At::Commit(4))
            .wait(Duration::from_secs(2))
            .graph(Graph::Default);
        let page = ds.changes_patch(&options, format).await.unwrap();
        assert_eq!((page.position(), page.format()), (Some(8), format));
        assert_eq!(page.collect().await.unwrap(), PATCH.as_bytes());
        let seen = mock.request();
        assert_eq!(seen.accept, media);
        assert_eq!(
            seen.line,
            format!("GET {DS}/change-feed?after=commit:4&wait=2&graph=default")
        );
    }
    mock.json(507, r#"{"error":"large","code":"changes-too-large"}"#);
    let error = ds
        .changes_patch(&ChangesOptions::new(), PatchFormat::Text)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some("changes-too-large"));
}

#[cfg(feature = "blocking")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_blocking_forms_are_iterators() {
    use sparkles_client::AdminOptions;
    use sparkles_client::ontology::SearchRequest;

    let (client, mock) = start().await;
    mock.events(format!("{}{}", commit(5), commit(6)), false);
    mock.push(200, "application/rdf-patch", Body::from("TX .\nTC .\n"));
    mock.json(200, r#"{"requests":[]}"#);
    mock.json(204, "");
    mock.json(200, r#"{"dataset":"ds","commit":1,"graphs":[],"query":"a","results":[],"limit":1,"offset":0,"more":false,"index":"x"}"#);
    let count = mock.clone();
    tokio::task::spawn_blocking(move || {
        let client = sparkles_client::blocking::Client::from_async(client).unwrap();
        let ds = client.dataset("ds");
        let mut stream = ds.changes_stream(&ChangesOptions::new()).unwrap();
        let seqs: Vec<_> = stream.by_ref().map(|c| c.unwrap().commit.seq).collect();
        assert_eq!(seqs, [5, 6]);
        assert_eq!(stream.position(), Some(6));
        let page = ds
            .changes_patch(&ChangesOptions::new(), PatchFormat::Text)
            .unwrap();
        let bytes: Vec<u8> = page.flat_map(|chunk| chunk.unwrap().to_vec()).collect();
        assert_eq!(bytes, b"TX .\nTC .\n");
        let options = AdminOptions::new();
        assert!(ds.merge_requests(&options).unwrap().is_empty());
        let claim = sparkles_client::jobs::JobClaim::default();
        assert!(ds.claim_job(&claim, &options).unwrap().is_none());
        let page = client
            .ontology()
            .search_with("ds", &SearchRequest::new("a"), &options)
            .unwrap();
        assert!(!page.more);
    })
    .await
    .unwrap();
    assert_eq!(count.count(), 5);
}

#[tokio::test]
async fn a_typeahead_cancels_a_stale_search() {
    use sparkles_client::AdminOptions;
    use sparkles_client::ontology::SearchRequest;

    let (client, mock) = start().await;
    mock.push(
        200,
        "application/json",
        Body::from_stream(futures_util::stream::pending::<
            Result<Vec<u8>, std::io::Error>,
        >()),
    );
    let token = CancellationToken::new();
    let options = AdminOptions::new().cancel(token.clone());
    let ontology = client.ontology();
    let query = SearchRequest::new("au");
    let (result, ()) = tokio::join!(ontology.search_with("ds", &query, &options), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        token.cancel();
    });
    assert!(matches!(result.unwrap_err(), Error::Cancelled));
    assert_eq!(
        mock.request().line,
        format!("GET {DS}/ontology/search?q=au")
    );
}
