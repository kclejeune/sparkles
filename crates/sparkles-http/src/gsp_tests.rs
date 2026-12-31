use super::*;
use sparkles::access::{Caller, GraphAccess, Graphs, Limits, Protection, Rule, TripleRules};
use sparkles::sparql::pool::QueryPool;
use sparkles::store::StoreOptions;

#[test]
fn tabular_lookup_retains_mask_memory_reservation_until_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let st = AppState::new(
        dir.path(),
        StoreOptions::default(),
        std::time::Duration::from_secs(30),
    )
    .unwrap();
    let ds = st
        .attach("ds", sparkles_runtime::state::DbType::Mem, None)
        .unwrap();
    let mut nt = String::new();
    for i in 0..256 {
        nt.push_str(&format!("<urn:s:{i}> <urn:secret> \"v{i}\" .\n"));
    }
    ds.store
        .load(&[sparkles::io::Source::from_bytes(
            nt.into_bytes(),
            sparkles::io::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let triple_rules = TripleRules {
        rules: vec![Rule {
            protection: Arc::new(Protection {
                name: "secret".into(),
                predicates: Some(vec!["urn:secret".into()]),
                classes: None,
                subclasses: false,
                graphs: None,
                pattern: None,
                prefixes: Default::default(),
                hide_inferences: false,
            }),
            read: Graphs::none(),
            write: Graphs::none(),
        }],
        caller: Caller::default(),
        limits: Limits::default(),
    };
    let access = GraphAccess::with_triples(Graphs::All, Graphs::All, triple_rules);
    let pool = QueryPool::new(16 << 20);
    let grant = Arc::new(pool.empty_grant());
    assert_eq!(grant.used(), 0);
    let prepared = match tabular_lookup(
        &st,
        &ds,
        Some(Arc::new(access)),
        &sparkles::guard::WriteOptions::default(),
        Some(&grant),
    ) {
        Ok(p) => p,
        Err(_) => panic!("tabular_lookup should succeed"),
    };
    assert!(
        prepared._prepared.as_ref().is_some_and(|p| p.has_mask()),
        "expected masked prepared view"
    );
    assert!(
        grant.used() > 0,
        "mask reservation must remain charged while PreparedLookup is alive"
    );
    drop(prepared);
    assert_eq!(
        grant.used(),
        0,
        "mask reservation must release when PreparedLookup drops"
    );
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn gsp_intersects_deadlines_and_rejects_overflow() {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let first = start + Duration::from_secs(1);
    let mut opts = sparkles::sparql::QueryOptions {
        timeout: Some(Duration::from_secs(1)),
        deadline: Some(start + Duration::from_secs(30)),
        ..Default::default()
    };
    anchor_deadline(&mut opts, start).unwrap();
    assert_eq!(opts.deadline, Some(first));
    anchor_deadline(&mut opts, first).unwrap();
    assert_eq!(opts.deadline, Some(first));
    opts.timeout = Some(Duration::MAX);
    assert!(anchor_deadline(&mut opts, start).is_err());
}

fn gsp_fixture() -> (tempfile::TempDir, Arc<AppState>, Arc<Dataset>) {
    let dir = tempfile::tempdir().unwrap();
    let st = Arc::new(
        AppState::new(
            dir.path(),
            StoreOptions::default(),
            std::time::Duration::from_secs(30),
        )
        .unwrap(),
    );
    let ds = st
        .attach("ds", sparkles_runtime::state::DbType::Mem, None)
        .unwrap();
    (dir, st, ds)
}

#[tokio::test]
async fn gsp_preparation_consumes_the_serialization_timeout() {
    use std::time::{Duration, Instant};
    let (_dir, st, ds) = gsp_fixture();
    let snap = ds.store.snapshot();
    let mut opts = sparkles::sparql::QueryOptions {
        timeout: Some(Duration::from_millis(40)),
        deadline: Some(Instant::now() + Duration::from_secs(30)),
        ..Default::default()
    };
    // Model a second spent preparing the snapshot without depending on a timer.
    anchor_deadline(&mut opts, Instant::now() - Duration::from_secs(1)).unwrap();
    let receipt = read_receipt::of_export(&ds, &snap, None, false, &opts, None, None);
    assert_eq!(receipt.caps.time_ms, Some(40));
    for fmt in [RdfFormat::NQuads, RdfFormat::RdfXml] {
        let (cancel, guard) = cancel_on_drop();
        opts.cancel = Some(cancel);
        let result = graph_body(
            st.clone(),
            ds.clone(),
            snap.clone(),
            Export::Dataset,
            OutFormat::Rdf(fmt),
            None,
            None,
            opts.clone(),
            guard,
        )
        .await;
        let Err(err) = result else {
            panic!("expected timeout for {fmt:?}")
        };
        assert_eq!(err.into_response().status(), StatusCode::REQUEST_TIMEOUT);
    }
}

fn load_stream_fixture(ds: &Dataset) {
    let value = "x".repeat(4096);
    let nt: String = (0..1024)
        .map(|i| format!("<urn:s{i}> <urn:p> \"{value}\" .\n"))
        .collect();
    ds.store
        .load(&[sparkles::io::Source::from_bytes(
            nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
}

#[tokio::test]
async fn gsp_unread_stream_obeys_request_deadline_and_cancellation() {
    use sparkles::sparql::progress::Outcome;
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    let (_dir, st, ds) = gsp_fixture();
    load_stream_fixture(&ds);
    // Four MiB cannot fit in the initial buffer and the bounded channel.
    let bound = Duration::from_secs(3);
    assert!(stream_timeouts(&st).idle > bound);
    for cancel_early in [false, true] {
        let (cancel, guard) = cancel_on_drop();
        let opts = sparkles::sparql::QueryOptions {
            cancel: Some(cancel.clone()),
            timeout: Some(if cancel_early {
                Duration::from_secs(30)
            } else {
                Duration::from_millis(500)
            }),
            ..Default::default()
        };
        let (body, whole, abort) = graph_body(
            st.clone(),
            ds.clone(),
            ds.store.snapshot(),
            Export::Dataset,
            OutFormat::Rdf(RdfFormat::NQuads),
            None,
            None,
            opts,
            guard,
        )
        .await
        .unwrap_or_else(|e| panic!("GSP failed with {}", e.0));
        assert!(whole.is_none());
        let (send, recv) = tokio::sync::oneshot::channel();
        abort.unwrap().bind_registration(move |cause| {
            let _ = send.send(cause);
        });
        if cancel_early {
            cancel.store(true, Ordering::Release);
        }
        let outcome = tokio::time::timeout(bound, recv)
            .await
            .expect("unread GSP response stalled")
            .unwrap();
        assert_eq!(
            outcome,
            if cancel_early {
                Outcome::Cancelled
            } else {
                Outcome::Timeout
            }
        );
        assert!(cancel.load(Ordering::Acquire));
        drop(body);
    }
}

#[tokio::test]
async fn gsp_stream_holds_cancellation_until_the_reader_disconnects() {
    use std::sync::atomic::Ordering;
    let (_dir, st, ds) = gsp_fixture();
    load_stream_fixture(&ds);
    let (cancel, guard) = cancel_on_drop();
    let opts = sparkles::sparql::QueryOptions {
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let (body, whole, _) = graph_body(
        st,
        ds.clone(),
        ds.store.snapshot(),
        Export::Dataset,
        OutFormat::Rdf(RdfFormat::NQuads),
        None,
        None,
        opts,
        guard,
    )
    .await
    .unwrap_or_else(|e| panic!("GSP failed with {}", e.0));
    assert!(whole.is_none());
    assert!(!cancel.load(Ordering::Acquire));
    drop(body);
    assert!(cancel.load(Ordering::Acquire));
}
