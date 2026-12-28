//! Only loopback providers are used. A single worker runs the search, so a
//! stalled call must release both the worker and its query pool grant.
use sparkles::outbound::OutboundPolicy;
use sparkles::oxrdf::NamedNode;
use sparkles::sparql::pool::QueryPool;
use sparkles::vector::{
    VectorIndexConfig,
    embed::{EmbeddingConfig, Environment},
};
use sparkles::{Dataset, Error, HybridSearch, QueryRequest, VectorQuery, VectorSearch};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum Scenario {
    Deadline,
    CancelBody,
    CancelBackoff,
    DeadlineBackoff,
}

fn controlled_search(scenario: Scenario, hybrid: bool) -> sparkles::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/embeddings", listener.local_addr()?);
    let ds = Dataset::memory();
    // Ensure the search predicate resolves even before the embedding worker runs.
    ds.update("INSERT DATA { <urn:emb> a <urn:predicate> }")?;
    let indexes = ds.indexes().vector();
    indexes.set_embedding_environment(Some(Environment {
        outbound: OutboundPolicy {
            allow_private: true,
            ..Default::default()
        },
        ..Default::default()
    }));
    let mut config = VectorIndexConfig::new("urn:emb", 2);
    let mut embedding = EmbeddingConfig::new(&endpoint, "test").from_predicates(&["urn:input"]);
    embedding.timeout_secs = 5.0;
    embedding.max_retries = 1;
    config.embedding = Some(embedding);
    indexes.put("docs", config)?;
    assert_eq!(indexes.wait("docs").unwrap().state, "ready");
    if hybrid {
        ds.update(
            r#"INSERT DATA { <urn:a> <http://www.w3.org/2000/01/rdf-schema#label> "blue" }"#,
        )?;
        ds.indexes().text().enable(Default::default())?;
    }
    let read = ds.read_snapshot();
    let search = VectorSearch::new(
        NamedNode::new("urn:emb").unwrap(),
        VectorQuery::Text("not cached".into()),
        1,
    );
    let cancel = Arc::new(AtomicBool::new(false));
    let pool = QueryPool::new(64 << 20);
    let mut req = QueryRequest::default().cancel(cancel.clone());
    req.options_mut().pool = Some(pool.clone());
    let (done, rx) = mpsc::channel();
    let start = Instant::now();
    let worker = std::thread::spawn(move || {
        if matches!(scenario, Scenario::Deadline) {
            req = req.deadline(start + Duration::from_millis(500));
        } else if matches!(scenario, Scenario::DeadlineBackoff) {
            req.options_mut().timeout = Some(Duration::from_millis(500));
        }
        let answer = if hybrid {
            read.search_hybrid(
                &HybridSearch {
                    vector: search,
                    text: "blue".into(),
                    predicates: vec![],
                    text_limit: 2,
                    limit: 1,
                },
                &req,
            )
        } else {
            read.search_vector(&search, &req)
        };
        let _ = done.send(answer);
    });
    // Bound the accept too, so a failure before dispatch cannot hang the test.
    listener.set_nonblocking(true)?;
    let stream = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    !worker.is_finished() && start.elapsed() < Duration::from_secs(3),
                    "provider not reached: {:?}",
                    rx.try_recv()
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(e.into()),
        }
    };
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut peer = BufReader::new(stream);
    let mut len = 0;
    loop {
        let mut header = String::new();
        assert_ne!(peer.read_line(&mut header)?, 0);
        if header.trim().is_empty() {
            break;
        }
        if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            len = value.trim().parse().unwrap();
        }
    }
    assert!(len > 0);
    peer.read_exact(&mut vec![0; len])?;
    assert!(pool.granted() > 0);
    match scenario {
        Scenario::Deadline => {}
        Scenario::CancelBody => {
            peer.get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 200\r\n\r\n{")?;
        }
        Scenario::CancelBackoff | Scenario::DeadlineBackoff => {
            peer.get_mut().write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        }
    }
    if matches!(scenario, Scenario::CancelBackoff | Scenario::CancelBody) {
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        cancel.store(true, Ordering::Release);
    }
    let answer = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("query still occupied the worker");
    worker.join().unwrap();
    if matches!(scenario, Scenario::Deadline | Scenario::DeadlineBackoff) {
        assert!(matches!(answer, Err(Error::Timeout)), "{answer:?}");
    } else {
        assert!(matches!(answer, Err(Error::Cancelled)), "{answer:?}");
    }
    assert_eq!(pool.granted(), 0);
    assert!(pool.try_grant(pool.capacity()).is_some());
    assert_eq!(peer.read(&mut [0])?, 0, "provider connection still open");
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    Ok(())
}

#[test]
fn stalled_provider_obeys_absolute_deadline() -> sparkles::Result<()> {
    controlled_search(Scenario::Deadline, false)
}

#[test]
fn cancellation_stops_a_stalled_body() -> sparkles::Result<()> {
    controlled_search(Scenario::CancelBody, false)
}

#[test]
fn cancellation_interrupts_provider_retry_after() -> sparkles::Result<()> {
    controlled_search(Scenario::CancelBackoff, false)
}

#[cfg(feature = "text")]
#[test]
fn hybrid_text_vector_uses_the_same_deadline() -> sparkles::Result<()> {
    controlled_search(Scenario::Deadline, true)
}

#[test]
fn relative_timeout_interrupts_retry_after() -> sparkles::Result<()> {
    controlled_search(Scenario::DeadlineBackoff, false)
}
