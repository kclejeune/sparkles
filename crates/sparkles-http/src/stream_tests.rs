use super::*;
use std::sync::Mutex;

/// Both query routes report a body's rows by one rule: none for a body that failed
/// before it was committed, whatever its writer counted, then the delivered rows, the
/// rows written whole and the complete count, in that order (items 828 and 243).
#[test]
fn the_reported_rows_follow_the_commit_and_the_error() {
    let end = |committed, error: bool, rows| StreamEnd {
        bytes: 0,
        serialize_ms: 0.0,
        error: error.then_some(Error::Cancelled),
        disconnected: false,
        rows,
        committed,
    };
    // an error response sent no rows, also when the buffer had whole rows in it
    assert_eq!(
        end(false, true, Some(3)).reported_rows(Some(5), Some(9)),
        None
    );
    assert_eq!(end(false, true, None).reported_rows(Some(5), Some(9)), None);
    assert_eq!(
        end(true, true, Some(3)).reported_rows(Some(5), Some(9)),
        Some(3)
    );
    assert_eq!(
        end(true, true, None).reported_rows(Some(5), Some(9)),
        Some(5)
    );
    assert_eq!(end(true, true, None).reported_rows(None, Some(9)), Some(9));
    assert_eq!(
        end(true, false, Some(3)).reported_rows(Some(5), Some(9)),
        Some(9)
    );
}

/// A send that enqueued and then failed its check counts the rows that end in its
/// chunk, and its error comes back from the next write, flush or send, also when the
/// serializer writes nothing more (item 243).
#[test]
fn a_send_that_enqueued_and_then_failed_counts_its_rows() {
    let store = sparkles::store::Store::in_memory(Default::default());
    let r = sparkles::sparql::query(
        store.snapshot(),
        "SELECT ?x WHERE { VALUES ?x { 1 2 3 } }",
        &Default::default(),
    )
    .unwrap();
    let mut sw = SwitchWriter::new(1 << 20, None);
    let rows = sparkles::sparql::results::RowCount::with_ledger(sw.ledger());
    use sparkles::sparql::results as res;
    res::write(
        res::Source::Result(&r),
        res::WriteOptions::new(res::Format::Solutions(res::SolutionsFormat::Tsv), &rows),
        &mut sw,
    )
    .unwrap();
    assert_eq!(rows.get(), 3);
    assert_eq!(sw.ledger().delivered(), Some(0), "nothing was sent");
    let len = sw.buf.len();
    sw.enqueued(len, Err(io::Error::new(io::ErrorKind::TimedOut, "aborted")));
    assert_eq!(sw.ledger().delivered(), Some(3));
    for _ in 0..2 {
        assert_eq!(sw.send_chunk().unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(sw.write(b"x").unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(sw.flush().unwrap_err().kind(), io::ErrorKind::TimedOut);
    }
}

fn ends() -> (
    Arc<Mutex<Vec<StreamEnd>>>,
    impl FnOnce(StreamEnd) + Send + 'static,
) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    (seen, move |e| s.lock().unwrap().push(e))
}

fn write_n(
    n: usize,
    fail_after: Option<usize>,
) -> impl FnOnce(&mut LimitedWriter<SwitchWriter>) -> sparkles::Result<()> + Send + 'static {
    move |w| {
        for i in 0..n {
            if fail_after == Some(i) {
                return Err(Error::invalid("boom"));
            }
            w.write_all(b"0123456789")?;
        }
        Ok(())
    }
}

#[tokio::test]
async fn small_bodies_are_whole() {
    let (seen, on_end) = ends();
    match serialize_with(100, None, write_n(5, None), on_end).await {
        Ok(Serialized::Whole { body, .. }) => assert_eq!(body.len(), 50),
        _ => panic!("expected a whole body"),
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn quick_trial_accepts_the_byte_boundary_and_preserves_real_errors() {
    let write = |w: &mut LimitedWriter<SwitchWriter>| {
        w.write_all(&[b'x'; 100])?;
        Ok(())
    };
    let Ok(Some(Serialized::Whole { body, .. })) = try_serialize_now(100, None, &write) else {
        panic!("exactly the threshold should remain whole");
    };
    assert_eq!(body, vec![b'x'; 100]);
    assert!(matches!(try_serialize_now(99, None, &write), Ok(None)));
    assert!(matches!(
        try_serialize_now(100, Some(50), &write),
        Err(ApiError(StatusCode::INSUFFICIENT_STORAGE, _))
    ));
    let fail = |_: &mut LimitedWriter<SwitchWriter>| Err(Error::invalid("boom"));
    assert!(matches!(
        try_serialize_now(100, None, &fail),
        Err(ApiError(StatusCode::BAD_REQUEST, _))
    ));
}

#[tokio::test]
async fn quick_large_answer_retries_once_as_a_bounded_stream() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let size = STREAM_AFTER + CHUNK * 8 + 17;
    let input = vec![b'x'; size];
    let (seen, on_end) = ends();
    let Ok(Serialized::Streamed(body)) = serialize_quick(
        None,
        move |w| {
            count.fetch_add(1, Ordering::Relaxed);
            w.write_all(&input)?;
            Ok(())
        },
        on_end,
    )
    .await
    else {
        panic!("few cells with huge bytes must stream");
    };
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert_eq!(
        axum::body::to_bytes(body, usize::MAX).await.unwrap().len(),
        size
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].bytes, size as u64);
    assert!(seen[0].error.is_none() && !seen[0].disconnected);
}

#[tokio::test]
async fn large_bodies_stream_and_report_their_end() {
    let (seen, on_end) = ends();
    let Ok(Serialized::Streamed(body)) =
        serialize_with(100, None, write_n(20_000, None), on_end).await
    else {
        panic!("expected a stream");
    };
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    assert_eq!(bytes.len(), 200_000);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].bytes, 200_000);
    assert!(seen[0].error.is_none() && !seen[0].disconnected);
}

// A serializer can issue one write_all for a very large literal. Bound each
// underlying write even then, and apply channel backpressure before consuming
// the rest of that literal.
async fn single_large_write() -> (
    mpsc::Receiver<Chunk>,
    tokio::task::JoinHandle<io::Result<()>>,
    usize,
) {
    let (signal, outcome) = oneshot::channel();
    let size = CHUNK * (CHANNEL_CAP + 4) + 17;
    let producer = tokio::task::spawn_blocking(move || {
        let mut w = SwitchWriter::new(100, Some(signal));
        w.write_all(&vec![b'x'; size])?;
        w.send_chunk()
    });
    let Outcome::Stream(rx) = outcome.await.unwrap() else {
        panic!("expected a stream");
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while rx.len() < CHANNEL_CAP && !producer.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("producer should fill the bounded channel");
    (rx, producer, size)
}

#[tokio::test]
async fn a_single_large_write_has_bounded_chunks_and_backpressure() {
    let (mut rx, producer, size) = single_large_write().await;
    assert_eq!(rx.len(), CHANNEL_CAP);
    assert!(
        !producer.is_finished(),
        "the full channel must block writes"
    );
    let mut bytes = Vec::new();
    let mut chunks = 0;
    while let Some(chunk) = rx.recv().await {
        let chunk = chunk.unwrap();
        assert!(chunk.len() <= if chunks == 0 { 101 } else { CHUNK });
        bytes.extend_from_slice(&chunk);
        chunks += 1;
    }
    producer.await.unwrap().unwrap();
    assert_eq!(bytes, vec![b'x'; size]);
}

#[tokio::test]
async fn disconnect_interrupts_a_single_large_write() {
    let (rx, producer, _) = single_large_write().await;
    assert_eq!(rx.len(), CHANNEL_CAP);
    assert!(!producer.is_finished());
    drop(rx);
    let error = tokio::time::timeout(std::time::Duration::from_secs(5), producer)
        .await
        .expect("disconnect must unblock the producer")
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}

#[tokio::test]
async fn errors_before_the_switch_are_responses() {
    let (_, on_end) = ends();
    let r = serialize_with(100, None, write_n(20, Some(3)), on_end).await;
    assert!(matches!(r, Err(ApiError(StatusCode::BAD_REQUEST, _))));
    // so is a result-size budget exceeded while still buffering
    let (_, on_end) = ends();
    let r = serialize_with(100, Some(50), write_n(20, None), on_end).await;
    assert!(matches!(
        r,
        Err(ApiError(StatusCode::INSUFFICIENT_STORAGE, _))
    ));
}

#[tokio::test]
async fn errors_after_the_switch_abort_the_body() {
    let (seen, on_end) = ends();
    let Ok(Serialized::Streamed(body)) =
        serialize_with(100, None, write_n(20_000, Some(10_000)), on_end).await
    else {
        panic!("expected a stream");
    };
    assert!(axum::body::to_bytes(body, usize::MAX).await.is_err());
    let seen = seen.lock().unwrap();
    assert!(seen[0].error.is_some() && !seen[0].disconnected);
}

#[tokio::test]
async fn a_dropped_body_stops_the_serializer() {
    let (seen, on_end) = ends();
    let Ok(Serialized::Streamed(body)) =
        serialize_with(100, None, write_n(10_000_000, None), on_end).await
    else {
        panic!("expected a stream");
    };
    drop(body);
    for _ in 0..200 {
        if !seen.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let seen = seen.lock().unwrap();
    assert!(seen[0].disconnected, "the serializer should notice");
    assert!(seen[0].bytes < 100_000_000);
}

/// A cursor body cut by the result-size budget sends what it had buffered before it
/// aborts. A reader that has stopped reading holds that send only to the stall
/// bound, and the body still ends as a budget failure that reports only the bytes
/// that reached the channel.
#[tokio::test]
async fn a_budget_cut_with_a_stalled_reader_stays_a_budget_failure() {
    let (seen, on_end) = ends();
    let control = StreamControl::new(
        Default::default(),
        None,
        Default::default(),
        Some(Duration::from_millis(150)),
    );
    // The switch sends the first 101 bytes and `CHANNEL_CAP - 1` full chunks fill the
    // channel, so the budget cuts the next chunk halfway while the channel is full.
    let sent = 101 + (CHUNK * (CHANNEL_CAP - 1)) as u64;
    let limit = sent + (CHUNK / 2) as u64;
    let started = Instant::now();
    let Ok(Serialized::Streamed(body)) = serialize_inner(
        100,
        false,
        Some(limit),
        Some(control),
        write_n(10_000_000, None),
        on_end,
    )
    .await
    else {
        panic!("expected a stream");
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while seen.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a stalled reader must not hold the budget flush past the stall bound");
    assert!(started.elapsed() >= Duration::from_millis(150));
    {
        let seen = seen.lock().unwrap();
        assert!(
            matches!(seen[0].error, Some(Error::BudgetExceeded(_))),
            "the failed flush must not replace the budget error: {:?}",
            seen[0].error
        );
        assert_eq!(seen[0].bytes, sent, "the unsent chunk must not be reported");
    }
    let received = axum::body::to_bytes(body, usize::MAX).await;
    assert!(received.is_err(), "a cut body must not end successfully");
}

#[tokio::test]
async fn a_reader_that_stalls_past_the_stall_bound_times_out() {
    let (seen, on_end) = ends();
    let control = StreamControl::new(
        Default::default(),
        None,
        Default::default(),
        Some(Duration::from_millis(150)),
    );
    let waits = control.clone();
    let Ok(Serialized::Streamed(body)) = serialize_inner(
        100,
        false,
        None,
        Some(control),
        write_n(10_000_000, None),
        on_end,
    )
    .await
    else {
        panic!("expected a stream");
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while seen.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a stalled reader must not hold the producer past the stall bound");
    assert!(matches!(
        seen.lock().unwrap()[0].error,
        Some(Error::Timeout)
    ));
    assert!(waits.wait_ms() > 0.0);
    assert!(
        axum::body::to_bytes(body, usize::MAX).await.is_err(),
        "a late timeout must abort even when the data channel was full"
    );
}

#[tokio::test]
async fn controlled_waits_do_not_count_against_the_deadline() {
    use futures_util::StreamExt;
    let (seen, on_end) = ends();
    let control = StreamControl::new(
        Default::default(),
        Some(Instant::now() + Duration::from_millis(150)),
        Default::default(),
        Some(Duration::from_secs(1)),
    );
    let Ok(Serialized::Streamed(body)) = serialize_inner(
        100,
        false,
        None,
        Some(control),
        write_n(400_000, None),
        on_end,
    )
    .await
    else {
        panic!("expected a stream");
    };
    // a reader that takes a chunk every 10 ms needs far longer than the deadline
    let began = Instant::now();
    let mut stream = body.into_data_stream();
    let mut bytes = 0;
    while let Some(chunk) = stream.next().await {
        bytes += chunk
            .expect("a slow steady reader gets the whole body")
            .len();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(bytes, 4_000_000);
    assert!(began.elapsed() > Duration::from_millis(300));
    tokio::time::timeout(Duration::from_secs(5), async {
        while seen.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the stream ends");
    assert!(seen.lock().unwrap()[0].error.is_none());
}

#[tokio::test]
async fn controlled_waits_observe_cancellation_and_report_only_once() {
    let (seen, on_end) = ends();
    let cancel = Arc::new(AtomicBool::new(false));
    let Ok(Serialized::Streamed(body)) = serialize_inner(
        100,
        false,
        None,
        Some(StreamControl::new(
            cancel.clone(),
            None,
            Default::default(),
            None,
        )),
        write_n(10_000_000, None),
        on_end,
    )
    .await
    else {
        panic!("expected a stream")
    };
    cancel.store(true, Ordering::Relaxed);
    assert!(axum::body::to_bytes(body, usize::MAX).await.is_err());
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(matches!(seen[0].error, Some(Error::Cancelled)));
}

/// A cursor graph written in Turtle or N-Triples keeps the kind of the I/O error that
/// stops it, so a deadline that passes mid-stream is reported as a timeout and a
/// cancellation as a cancellation, as in the other graph writers. The failure comes
/// after the first batch's flush, at the first write after it, which the serializer
/// makes while it writes a later statement.
#[tokio::test]
async fn a_cursor_graph_stream_is_classified_by_the_error_that_stops_it() {
    use sparkles::sparql::results as res;
    /// Trips the failure at its first write after a flush.
    struct Trip<'w> {
        inner: &'w mut LimitedWriter<SwitchWriter>,
        flushed: bool,
        trip: Option<Box<dyn FnOnce() + 'w>>,
    }
    impl Write for Trip<'_> {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            if self.flushed
                && let Some(trip) = self.trip.take()
            {
                trip();
            }
            self.inner.write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.flushed = true;
            self.inner.flush()
        }
    }
    let store = sparkles::store::Store::in_memory(Default::default());
    let data = (0..5000)
        .map(|i| format!("<urn:s:{i}> <urn:p> \"value {i}\" .\n"))
        .collect::<String>();
    store
        .load(&[sparkles::io::Source::from_bytes(
            data.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    for format in [oxrdfio::RdfFormat::Turtle, oxrdfio::RdfFormat::NTriples] {
        for timeout in [true, false] {
            let (seen, on_end) = ends();
            let cancel = Arc::new(AtomicBool::new(false));
            // the deadline has passed, and a pause too long to represent holds it off
            // until the trip clears the pause
            let pause = Arc::new(AtomicU64::new(u64::MAX));
            let control = StreamControl::new(
                cancel.clone(),
                timeout.then(Instant::now),
                pause.clone(),
                None,
            );
            let mut cursor = sparkles::sparql::graph_cursor(
                store.snapshot(),
                "CONSTRUCT { ?s <urn:q> ?o } WHERE { ?s <urn:p> ?o }",
                &Default::default(),
                &sparkles::sparql::CursorOptions {
                    batch_rows: 100,
                    ..Default::default()
                },
            )
            .unwrap();
            let taken = Arc::new(AtomicU64::new(0));
            let tripped = Arc::new(AtomicBool::new(false));
            let (taken_in, tripped_in) = (taken.clone(), tripped.clone());
            let write = move |w: &mut LimitedWriter<SwitchWriter>| {
                // the response switches to streaming before the graph is written
                w.write_all(&[b'#'; 200])?;
                w.write_all(b"\n")?;
                let rows = res::RowCount::with_ledger(w.get_ref().ledger());
                let mut trip = Trip {
                    inner: w,
                    flushed: false,
                    trip: Some(Box::new(move || {
                        tripped_in.store(true, Ordering::Relaxed);
                        if timeout {
                            pause.store(0, Ordering::Relaxed);
                        } else {
                            cancel.store(true, Ordering::Relaxed);
                        }
                    })),
                };
                let written = res::write(
                    res::Source::Graph(&mut cursor),
                    res::WriteOptions::new(res::Format::Rdf(format), &rows),
                    &mut trip,
                );
                taken_in.store(rows.get(), Ordering::Relaxed);
                written.map(|_| ())
            };
            let Ok(Serialized::Streamed(body)) =
                serialize_inner(100, false, None, Some(control), write, on_end).await
            else {
                panic!("expected a stream");
            };
            assert!(axum::body::to_bytes(body, usize::MAX).await.is_err());
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 1);
            let error = &seen[0].error;
            if timeout {
                assert!(
                    matches!(error, Some(Error::Timeout)),
                    "{format:?}: {error:?}"
                );
            } else {
                assert!(
                    matches!(error, Some(Error::Cancelled)),
                    "{format:?}: {error:?}"
                );
            }
            // the first batch was written and flushed, and the failure came later
            assert!(tripped.load(Ordering::Relaxed), "{format:?} {timeout}");
            let taken = taken.load(Ordering::Relaxed);
            assert!(
                (100..5000).contains(&taken),
                "{format:?} {timeout}: {taken}"
            );
        }
    }
}

#[tokio::test]
async fn controlled_early_errors_preserve_budget_status_and_report() {
    let (seen, on_end) = ends();
    let r = serialize_inner(
        100,
        false,
        Some(50),
        Some(StreamControl::new(
            Default::default(),
            None,
            Default::default(),
            None,
        )),
        write_n(20, None),
        on_end,
    )
    .await;
    assert!(matches!(
        r,
        Err(ApiError(StatusCode::INSUFFICIENT_STORAGE, _))
    ));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(matches!(seen[0].error, Some(Error::BudgetExceeded(_))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completed_unread_bodies_leave_execution_and_blocking_slots_available() {
    let (ended, mut completions) = mpsc::unbounded_channel();
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut stalled = Vec::new();
        for _ in 0..130 {
            let ended = ended.clone();
            let response = serialize_inner_timed(
                1,
                false,
                None,
                None,
                Some(Timeouts::default()),
                |w| {
                    w.write_all(b"ab")?;
                    Ok(())
                },
                move |_| {
                    ended.send(()).unwrap();
                },
            )
            .await
            .unwrap_or_else(|e| panic!("{}", e.1));
            assert!(matches!(response, Serialized::Timed { .. }));
            stalled.push(response);
        }
        let fast = serialize_inner_timed(
            5,
            false,
            None,
            None,
            Some(Timeouts::default()),
            |w| {
                w.write_all(b"fast")?;
                Ok(())
            },
            |_| {},
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.1));
        assert!(matches!(fast, Serialized::Whole { .. }));
        assert!(completions.try_recv().is_err());
        drop(stalled);
        for _ in 0..130 {
            completions.recv().await.unwrap();
        }
    })
    .await
    .expect("terminal waits cannot occupy producer slots");
}

#[test]
fn wide_in_place_rows_cannot_allocate_past_their_response_credit() {
    use sparkles_runtime::state::AppState;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap();
    let cap = sparkles_runtime::server_memory::report(&state)["http"]["capacityBytesPerClass"]
        .as_u64()
        .unwrap() as usize;
    let meter = state.admission.response_meter();
    let _held = meter.reserve(cap - CHUNK).unwrap();
    let control = StreamControl::new(Default::default(), None, Default::default(), None);
    let mut sw = SwitchWriter::new_in_place_cursor(CHUNK - 1, control);
    sw.response = Some(meter.reserve(0).unwrap());
    let error = sw.write_all(&vec![b'x'; CHUNK * 3]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::OutOfMemory);
    assert_eq!(sw.prefix.len(), 1);
    assert_eq!(sw.buf.capacity(), 0);
    assert!(meter.reserve(1).is_err());
    drop(sw);
    assert!(meter.reserve(CHUNK).is_ok());
}

#[test]
fn the_switch_byte_never_doubles_the_initial_response_allocation() {
    let dir = tempfile::tempdir().unwrap();
    let state = sparkles_runtime::state::AppState::new(
        dir.path(),
        Default::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    let mut sw = SwitchWriter::new(STREAM_AFTER, None);
    sw.response = Some(state.admission.response_meter().reserve(0).unwrap());
    sw.append(&vec![b'x'; STREAM_AFTER]).unwrap();
    let allocated = sw.buf.capacity();
    sw.append(b"\n").unwrap();
    assert_eq!(sw.buf.capacity(), allocated);
    assert_eq!(sw.response.as_ref().unwrap().bytes(), STREAM_AFTER + 1);
}

/// The error that ends a streamed body keeps the kind of the failure and its text, also
/// below the errors of the layers around the body.
#[tokio::test]
async fn a_late_failure_keeps_its_kind() {
    type Fail = fn() -> Error;
    let budget: Fail = || {
        Error::BudgetExceeded(sparkles::Budget {
            kind: sparkles::BudgetKind::Memory,
            limit: 1,
            requested: 2,
        })
    };
    let cases: [(Fail, StatusCode); 4] = [
        (budget, StatusCode::INSUFFICIENT_STORAGE),
        (|| Error::Timeout, StatusCode::REQUEST_TIMEOUT),
        (|| Error::invalid("boom"), StatusCode::BAD_REQUEST),
        (
            || Error::Corrupt("boom".into()),
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ];
    for (fail, status) in cases {
        let (_seen, on_end) = ends();
        let write = move |w: &mut LimitedWriter<SwitchWriter>| {
            w.write_all(&[b'x'; 1000])?;
            Err(fail())
        };
        let Ok(Serialized::Streamed(body)) = serialize_with(100, None, write, on_end).await else {
            panic!("the body should stream");
        };
        let body = axum::body::Body::from_stream(body.into_data_stream());
        let error = axum::body::to_bytes(body, usize::MAX).await.unwrap_err();
        assert!(error.to_string().contains(&fail().to_string()), "{error}");
        let failure = producer_failure(&error).expect("the failure of the producer");
        assert_eq!(ApiError::from(failure).0, status);
    }
    let other = io::Error::other("connection reset");
    assert!(producer_failure(&other).is_none());
}
