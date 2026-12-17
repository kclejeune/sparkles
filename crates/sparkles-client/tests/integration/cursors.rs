use axum::{Router, routing::any};
use sparkles_client::{Client, CursorError, CursorLimits, CursorStep};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn fixture(media: &'static str, data: String) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(any(move || {
        let body = data.clone();
        async move { ([("content-type", media)], body) }
    }));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    base
}

#[tokio::test]
async fn retained_aliases_fill_the_byte_window_and_resume_in_order() {
    let x = "a".repeat(4096);
    let data = format!("?a\t?alias\t?i\t?empty\n\"{x}\"\t\"{x}\"\t1\t\n\"{x}\"\t\"{x}\"\t2\t\n");
    let base = fixture("text/tab-separated-values", data).await;
    let ds = Client::new(&base).unwrap().dataset("ds");
    let rows = ds.select("SELECT * {}").await.unwrap();
    let mut cursor = rows
        .bounded(CursorLimits {
            max_rows: 10,
            max_bytes: 10_000,
        })
        .unwrap();
    assert_eq!(cursor.variables().len(), 4);
    let page = cursor.collect_page().await.unwrap();
    assert_eq!(page.len(), 1);
    let first = page[0].clone();
    drop(page);
    assert!(first.charged_bytes() >= 8192);
    assert!(first.as_ref().get("empty").is_none());
    assert_eq!(first.as_ref().get("a"), first.as_ref().get("alias"));
    assert!(matches!(
        cursor
            .detach_term(first.as_ref().get("a").unwrap())
            .unwrap(),
        CursorStep::Full
    ));
    let CursorStep::Item(frame) = cursor.detach_bytes(b"encoded").unwrap() else {
        panic!()
    };
    assert_eq!(
        cursor.retained(),
        (2, first.charged_bytes() + frame.charged_bytes())
    );
    let CursorStep::Item(term) = cursor
        .detach_term(first.as_ref().get("i").unwrap())
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(cursor.retained().0, 3);
    assert!(matches!(cursor.pull().await.unwrap(), CursorStep::Full));
    drop(first);
    let page = cursor.collect_page().await.unwrap();
    assert!(cursor.is_closed());
    assert_eq!(
        page[0].as_ref().get("i"),
        Some(&sparkles_client::oxrdf::Literal::from(2).into())
    );
    drop(page);
    assert_eq!(cursor.retained().0, 2);
    assert_eq!(frame.as_ref(), b"encoded");
    assert_eq!(
        term.as_ref(),
        &sparkles_client::oxrdf::Literal::from(1).into()
    );
    drop((term, frame));
    assert_eq!(cursor.retained(), (0, 0));
    let mut cursor = ds
        .select("SELECT * {}")
        .await
        .unwrap()
        .bounded(CursorLimits {
            max_rows: 1,
            max_bytes: 5000,
        })
        .unwrap();
    assert!(matches!(
        cursor.pull().await,
        Err(CursorError::TooLarge { .. })
    ));
    assert!(cursor.is_closed());
}

#[tokio::test]
async fn full_consumer_does_not_poll_stalled_response_and_close_releases_it() {
    let base = fixture("text/tab-separated-values", "?s\n<urn:first>\n".into()).await;
    let mut sample = Client::new(&base)
        .unwrap()
        .dataset("ds")
        .select("SELECT * {}")
        .await
        .unwrap()
        .bounded(CursorLimits {
            max_rows: 2,
            max_bytes: 2048,
        })
        .unwrap();
    let charge = sample.collect_page().await.unwrap()[0].charged_bytes();
    for (max_rows, max_bytes) in [(1, 2048), (4, charge), (4, charge + 1)] {
        stalled_after_first(CursorLimits {
            max_rows,
            max_bytes,
        })
        .await;
    }
}

async fn stalled_after_first(limits: CursorLimits) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let peer = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0; 8192];
        socket.read_exact(&mut buf[..1]).await.unwrap();
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/tab-separated-values\r\nContent-Length: 1000000\r\n\r\n?s\n<urn:first>\n").await.unwrap();
        while let Ok(n) = socket.read(&mut buf).await {
            if n == 0 {
                break;
            }
        }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        let rows = Client::new(&base)
            .unwrap()
            .dataset("ds")
            .select("SELECT * {}")
            .await
            .unwrap();
        let mut cursor = rows.bounded(limits).unwrap();
        let page = cursor.collect_page().await.unwrap();
        assert!(matches!(cursor.pull().await.unwrap(), CursorStep::Full));
        cursor.close();
        cursor.close();
        assert!(matches!(cursor.pull().await.unwrap(), CursorStep::End));
        peer.await.unwrap();
        assert_eq!(
            page[0].as_ref().get("s").unwrap().to_string(),
            "<urn:first>"
        );
        drop(page);
        assert_eq!(cursor.retained(), (0, 0));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn graph_names_count_and_blocking_pages_release_credit() {
    let data = format!("<urn:s> <urn:p> <urn:o> <urn:{}> .\n", "x".repeat(8192));
    let base = fixture("application/n-quads", data).await;
    let mut quads = Client::new(&base)
        .unwrap()
        .dataset("ds")
        .get_dataset()
        .await
        .unwrap()
        .bounded(CursorLimits {
            max_rows: 1,
            max_bytes: 1024,
        })
        .unwrap();
    assert!(matches!(
        quads.pull().await,
        Err(CursorError::TooLarge { .. })
    ));
    #[cfg(feature = "blocking")]
    tokio::task::spawn_blocking(move || {
        let client = sparkles_client::blocking::Client::new(&base).unwrap();
        let mut triples = client
            .dataset("ds")
            .construct("CONSTRUCT {} WHERE {}")
            .unwrap()
            .bounded(CursorLimits {
                max_rows: 1,
                max_bytes: 1024,
            })
            .unwrap();
        let page = triples.collect_page().unwrap();
        assert_eq!(page.len(), 1);
        triples.close();
        assert_eq!(page[0].as_ref().predicate.as_str(), "urn:p");
        drop(page);
        assert_eq!(triples.retained(), (0, 0));
    })
    .await
    .unwrap();
}
