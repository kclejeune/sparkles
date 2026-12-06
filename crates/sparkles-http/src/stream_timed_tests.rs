use super::*;
use futures_util::StreamExt;

fn timeouts() -> Timeouts {
    Timeouts {
        idle: Duration::from_millis(30),
        transfer: None,
    }
}
async fn timed<F>(
    timeouts: Timeouts,
    limit: Option<u64>,
    write: F,
) -> (axum::body::Body, Abort, oneshot::Receiver<StreamEnd>)
where
    F: FnOnce(&mut LimitedWriter<SwitchWriter>) -> sparkles::Result<()> + Send + 'static,
{
    let (send, end) = oneshot::channel();
    let result = serialize_inner_timed(1, false, limit, None, Some(timeouts), write, move |e| {
        let _ = send.send(e);
    })
    .await
    .unwrap_or_else(|error| {
        panic!(
            "timed fixture failed before streaming: {} {}",
            error.0, error.1
        )
    });
    match result {
        Serialized::Timed { body, abort } => (body, abort, end),
        _ => panic!("fixture must actually switch to streaming"),
    }
}
async fn ended(end: oneshot::Receiver<StreamEnd>) -> StreamEnd {
    tokio::time::timeout(Duration::from_secs(5), end)
        .await
        .expect("producer and its owned timer must stop")
        .unwrap()
}
// Dropping a test future must unblock its real producer before runtime shutdown.
struct Release(Option<std::sync::mpsc::Sender<()>>);
impl Drop for Release {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn normal_eof_follows_timer_join_and_real_producer_report() {
    let (body, _, end) = timed(timeouts(), None, |w| {
        w.write_all(b"hello")?;
        Ok(())
    })
    .await;
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let report = ended(end).await;
    assert_eq!(bytes, b"hello"[..]);
    assert!(report.error.is_none());
    assert!(!report.disconnected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn final_unread_tail_expires_and_late_binding_observes_abort() {
    let (body, abort, end) = timed(timeouts(), None, |w| {
        w.write_all(b"tail")?;
        Ok(())
    })
    .await;
    let report = ended(end).await;
    let called = Arc::new(AtomicBool::new(false));
    let observed = called.clone();
    abort.bind_observation(move || {
        observed.store(true, Ordering::Relaxed);
    });
    let failed = axum::body::to_bytes(body, usize::MAX).await.is_err();
    assert!(matches!(report.error, Some(Error::Timeout)));
    assert!(!report.disconnected);
    assert!(failed);
    assert!(called.load(Ordering::Relaxed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_timer_expires_while_real_producer_is_busy() {
    let (release, wait) = std::sync::mpsc::channel();
    let release = Release(Some(release));
    let (body, abort, mut end) = timed(timeouts(), None, move |w| {
        w.write_all(b"queued")?;
        wait.recv().unwrap();
        w.write_all(b"after work")?;
        Ok(())
    })
    .await;
    let (signal, aborted) = oneshot::channel();
    abort.bind_admission(move || {
        let _ = signal.send(());
    });
    let independent = tokio::time::timeout(Duration::from_secs(2), aborted)
        .await
        .is_ok();
    let producer_still_owned = matches!(end.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    drop(release);
    let report = ended(end).await;
    let failed = axum::body::to_bytes(body, usize::MAX).await.is_err();
    assert!(independent);
    assert!(
        producer_still_owned,
        "logical abort must not manufacture producer completion"
    );
    assert!(matches!(report.error, Some(Error::Timeout)));
    assert!(failed);
}

async fn empty_while_busy(transfer: Option<Duration>) -> (bool, StreamEnd, bool) {
    let (release, wait) = std::sync::mpsc::channel();
    let release = Release(Some(release));
    let (body, abort, end) = timed(
        Timeouts {
            transfer,
            ..timeouts()
        },
        None,
        move |w| {
            w.write_all(b"ok")?;
            wait.recv().unwrap();
            w.write_all(b"done")?;
            Ok(())
        },
    )
    .await;
    let aborted = Arc::new(AtomicBool::new(false));
    let marker = aborted.clone();
    abort.bind_observation(move || marker.store(true, Ordering::Relaxed));
    let mut body = body.into_data_stream();
    let first = body.next().await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    let expired = aborted.load(Ordering::Relaxed);
    drop(release);
    let mut failed = false;
    let mut bytes = first.to_vec();
    while let Some(chunk) = body.next().await {
        match chunk {
            Ok(chunk) => bytes.extend_from_slice(&chunk),
            Err(_) => {
                failed = true;
                break;
            }
        }
    }
    let end = ended(end).await;
    if !failed {
        assert_eq!(bytes, b"okdone");
    }
    (expired, end, failed)
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_computing_queue_does_not_use_idle_as_compute_timeout() {
    let (expired, report, failed) = empty_while_busy(None).await;
    assert!(!expired && !failed);
    assert!(report.error.is_none());
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn absolute_transfer_limit_expires_with_empty_computing_queue() {
    let (expired, report, failed) = empty_while_busy(Some(Duration::from_millis(50))).await;
    assert!(expired && failed);
    assert!(matches!(report.error, Some(Error::Timeout)));
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn budget_error_precedes_idle_and_is_never_rewritten() {
    let (body, _, end) = timed(timeouts(), Some(20), |w| {
        w.write_all(b"prefix")?;
        w.write_all(&[b'x'; 100])?;
        Ok(())
    })
    .await;
    let report = ended(end).await;
    let failed = axum::body::to_bytes(body, usize::MAX).await.is_err();
    assert!(matches!(report.error, Some(Error::BudgetExceeded(_))));
    assert!(failed);
    assert!(!report.disconnected);
}
/// The budget flush of a cursor body under the body timers, as the server runs every
/// cursor request. A reader that has stopped reading holds the flush only until the
/// idle timer, and the body ends as a budget failure that reports only the bytes that
/// reached the channel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timed_budget_cut_with_a_stalled_reader_stays_a_budget_failure() {
    let (send, end) = oneshot::channel();
    let control = StreamControl::new(Default::default(), None, Default::default(), None);
    // as in the untimed test, the budget cuts a chunk while the channel is full
    let sent = 101 + (CHUNK * (CHANNEL_CAP - 1)) as u64;
    let limit = sent + (CHUNK / 2) as u64;
    let result = serialize_inner_timed(
        100,
        false,
        Some(limit),
        Some(control),
        Some(Timeouts {
            idle: Duration::from_millis(200),
            transfer: None,
        }),
        |w: &mut LimitedWriter<SwitchWriter>| -> sparkles::Result<()> {
            let chunk = [b'x'; 4096];
            for _ in 0..10_000 {
                w.write_all(&chunk)?;
            }
            Ok(())
        },
        move |e| {
            let _ = send.send(e);
        },
    )
    .await;
    let Ok(Serialized::Timed {
        body,
        abort: _abort,
    }) = result
    else {
        panic!("expected a timed stream");
    };
    let report = ended(end).await;
    assert!(
        matches!(report.error, Some(Error::BudgetExceeded(_))),
        "the idle timer must not replace the budget error: {:?}",
        report.error
    );
    assert_eq!(report.bytes, sent, "the unsent chunk must not be reported");
    assert!(axum::body::to_bytes(body, usize::MAX).await.is_err());
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writer_unwind_is_failed_transfer_and_owned_timer_joins() {
    let (body, _, end) = timed(timeouts(), None, |w| {
        w.write_all(b"prefix")?;
        panic!("injected writer unwind");
    })
    .await;
    let failed = axum::body::to_bytes(body, usize::MAX).await.is_err();
    let report = ended(end).await;
    assert!(failed);
    assert!(
        report
            .error
            .unwrap()
            .to_string()
            .contains("producer stopped unexpectedly")
    );
}
/// A handler that went away before the switch to streaming leaves the timed handoff
/// failed and the body uncommitted, so its report gives no rows, though the writer
/// recorded its rows in the ledger.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_handoff_reports_no_rows() {
    use sparkles::sparql::results as res;
    let store = sparkles::store::Store::in_memory(Default::default());
    let r = sparkles::sparql::query(
        store.snapshot(),
        "SELECT ?x WHERE { VALUES ?x { 1 2 3 } }",
        &Default::default(),
    )
    .unwrap();
    let (gate_tx, gate) = std::sync::mpsc::channel::<()>();
    let release = Release(Some(gate_tx));
    let (send, end) = oneshot::channel();
    let mut serialized = Box::pin(serialize_inner_timed(
        1,
        false,
        None,
        None,
        Some(timeouts()),
        move |w: &mut LimitedWriter<SwitchWriter>| {
            let _ = gate.recv();
            let rows = res::RowCount::with_ledger(w.get_ref().ledger());
            res::write(
                res::Source::Result(&r),
                res::WriteOptions::new(res::Format::Solutions(res::SolutionsFormat::Tsv), &rows),
                w,
            )
            .map(|_| ())
        },
        move |e| {
            let _ = send.send(e);
        },
    ));
    // the producer starts and waits at the gate, and the handler goes away
    assert!(futures_util::poll!(serialized.as_mut()).is_pending());
    drop(serialized);
    drop(release);
    let report = ended(end).await;
    assert!(report.error.is_some());
    assert!(!report.committed);
    assert_eq!(report.rows, None);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_body_cancels_and_joins_producer_timer() {
    let (body, _, end) = timed(timeouts(), None, |w| {
        w.write_all(&vec![b'x'; CHUNK * (CHANNEL_CAP + 4)])?;
        Ok(())
    })
    .await;
    drop(body);
    let report = ended(end).await;
    assert!(report.error.is_some());
    assert!(report.disconnected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_writer_unwind_reports_error_and_joins_timer() {
    let control = StreamControl::new(Default::default(), None, Default::default(), None);
    let mut w = LimitedWriter::new(
        SwitchWriter::new_in_place_cursor(1, control.clone()),
        None,
        None,
    );
    w.write_all(b"prefix").unwrap();
    let (send, end) = oneshot::channel();
    let res = finish_handoff_controlled(
        w,
        control,
        timeouts(),
        Instant::now(),
        |switched, _w| {
            switched?;
            panic!("injected handoff writer unwind");
        },
        move |e| {
            let _ = send.send(e);
        },
    )
    .await;
    let Ok(Serialized::Timed { body, .. }) = res else {
        panic!("expected timed stream after handoff switch");
    };
    let failed = axum::body::to_bytes(body, usize::MAX).await.is_err();
    let report = ended(end).await;
    assert!(failed, "panicking handoff producer must abort body");
    assert!(report.committed);
    // Initial chunk is capped at threshold + 1 (2 bytes); remaining 4 bytes never sent.
    assert_eq!(report.bytes, 2);
    assert!(
        report
            .error
            .unwrap()
            .to_string()
            .contains("producer stopped unexpectedly")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_pre_switch_timeout_and_cancel_fail_pre_commit() {
    for is_timeout in [true, false] {
        let cancel = Arc::new(AtomicBool::new(!is_timeout));
        let deadline = is_timeout.then(|| Instant::now() - Duration::from_secs(1));
        let control = StreamControl::new(cancel, deadline, Default::default(), None);
        // Buffer over threshold before handoff while control is not yet expired/cancelled,
        // by using a fresh uncancelled control to fill, then swapping in the expired one.
        let mut sw = SwitchWriter::new_in_place_cursor(
            10,
            StreamControl::new(Default::default(), None, Default::default(), None),
        );
        sw.write_all(&[b'a'; 64]).unwrap();
        sw.control = Some(control.clone());
        let w = LimitedWriter::new(sw, None, None);
        let (send, end) = oneshot::channel();
        let observed_err = Arc::new(std::sync::Mutex::new(None::<String>));
        let observed = observed_err.clone();
        let res = finish_handoff_controlled(
            w,
            control,
            timeouts(),
            Instant::now(),
            move |switched, _w| {
                if let Err(e) = switched {
                    *observed.lock().unwrap() = Some(format!("{e:?}"));
                    return Err(e);
                }
                Ok(())
            },
            move |e| {
                let _ = send.send(e);
            },
        )
        .await;
        let report = ended(end).await;
        assert!(!report.committed, "must fail pre-commit, not send 200 OK");
        assert_eq!(report.rows, None);
        if is_timeout {
            assert!(matches!(res, Err(ApiError(StatusCode::REQUEST_TIMEOUT, _))));
            assert!(matches!(report.error, Some(Error::Timeout)));
            assert_eq!(
                observed_err.lock().unwrap().as_deref(),
                Some("Timeout"),
                "switched error must be classified before fail_output"
            );
        } else {
            assert!(res.is_err());
            assert!(matches!(report.error, Some(Error::Cancelled)));
            assert_eq!(
                observed_err.lock().unwrap().as_deref(),
                Some("Cancelled"),
                "switched error must be classified before fail_output"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_failed_initial_send_reports_zero_bytes_and_zero_rows() {
    use crate::algo::probe::{CURRENT, Gate, Probe, Release};
    use sparkles::sparql::results as res;

    let store = sparkles::store::Store::in_memory(Default::default());
    let r = sparkles::sparql::query(
        store.snapshot(),
        "SELECT ?x WHERE { VALUES ?x { 1 2 3 } }",
        &Default::default(),
    )
    .unwrap();
    let control = StreamControl::new(Default::default(), None, Default::default(), None);
    let sw = SwitchWriter::new_in_place_cursor(1, control.clone());
    let ledger = sw.ledger();
    let mut w = LimitedWriter::new(sw, None, None);
    let rows = res::RowCount::with_ledger(ledger);
    res::write(
        res::Source::Result(&r),
        res::WriteOptions::new(res::Format::Solutions(res::SolutionsFormat::Tsv), &rows),
        &mut w,
    )
    .unwrap();
    assert_eq!(rows.get(), 3);
    assert!(w.written() > 1);

    let gate = Arc::new(Gate::default());
    let _release = Release(gate.clone());
    let probe = Probe {
        producer: Some(gate.clone()),
        ..Default::default()
    };
    let (send, end) = oneshot::channel();
    let serialized = CURRENT
        .scope(
            probe,
            finish_handoff_controlled(
                w,
                control,
                timeouts(),
                Instant::now(),
                |switched, _w| switched,
                move |e| {
                    let _ = send.send(e);
                },
            ),
        )
        .await;
    let Ok(Serialized::Timed { body, .. }) = serialized else {
        panic!("expected timed stream");
    };
    tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
        .await
        .unwrap();
    // Drop the receiver before the first chunk enqueues.
    drop(body);
    gate.release();
    let report = ended(end).await;
    assert!(report.committed);
    assert!(report.disconnected);
    assert_eq!(report.bytes, 0, "failed initial send must report 0 bytes");
    assert_eq!(
        report.rows,
        Some(0),
        "failed initial send must report 0 rows"
    );
    assert_eq!(
        report.outcome(),
        (Some(sparkles_runtime::obs::Outcome::Cancelled), None)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_disconnect_after_partial_prefix_counts_only_complete_rows() {
    use crate::algo::probe::{CURRENT, Gate, Probe, Release};
    use sparkles::sparql::results as res;

    let store = sparkles::store::Store::in_memory(Default::default());
    let result = sparkles::sparql::query(
        store.snapshot(),
        "SELECT ?x WHERE { VALUES ?x { <urn:a> <urn:b> <urn:c> } } ORDER BY ?x",
        &Default::default(),
    )
    .unwrap();
    let control = StreamControl::new(Default::default(), None, Default::default(), None);
    let prefix = b"?x";
    let sw = SwitchWriter::new_in_place_cursor(prefix.len() - 1, control.clone());
    let rows = res::RowCount::with_ledger(sw.ledger());
    let mut writer = LimitedWriter::new(sw, None, None);
    res::write(
        res::Source::Result(&result),
        res::WriteOptions::new(res::Format::Solutions(res::SolutionsFormat::Tsv), &rows),
        &mut writer,
    )
    .unwrap();
    assert_eq!(rows.get(), 3);

    let gate = Arc::new(Gate::default());
    let _release = Release(gate.clone());
    let (send, end) = oneshot::channel();
    let serialized = CURRENT
        .scope(
            Probe {
                queued_producer: Some(gate.clone()),
                ..Default::default()
            },
            finish_handoff_controlled(
                writer,
                control,
                timeouts(),
                Instant::now(),
                |switched, _| switched,
                move |report| {
                    let _ = send.send(report);
                },
            ),
        )
        .await;
    let Ok(Serialized::Timed { body, .. }) = serialized else {
        panic!("expected timed stream");
    };
    tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
        .await
        .unwrap();
    let mut body = body.into_data_stream();
    assert_eq!(body.next().await.unwrap().unwrap().as_ref(), prefix);
    drop(body);
    gate.release();

    let report = ended(end).await;
    assert!(report.committed && report.disconnected);
    assert_eq!(report.bytes, prefix.len() as u64);
    assert_eq!(report.rows, Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_initial_chunk_is_bounded_and_overflow_drains_in_chunks() {
    let control = StreamControl::new(Default::default(), None, Default::default(), None);
    let threshold = 100usize;
    let total = threshold + CHUNK * 3 + 17;
    let payload: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
    let mut w = LimitedWriter::new(
        SwitchWriter::new_in_place_cursor(threshold, control.clone()),
        None,
        None,
    );
    w.write_all(&payload).unwrap();
    let (send, end) = oneshot::channel();
    let Ok(Serialized::Timed { body, .. }) = finish_handoff_controlled(
        w,
        control,
        timeouts(),
        Instant::now(),
        |switched, _w| switched,
        move |e| {
            let _ = send.send(e);
        },
    )
    .await
    else {
        panic!("expected timed stream");
    };
    let mut stream = body.into_data_stream();
    let mut chunks = Vec::new();
    let mut out = Vec::new();
    while let Some(item) = stream.next().await {
        let bytes = item.unwrap();
        chunks.push(bytes.len());
        out.extend_from_slice(&bytes);
    }
    let report = ended(end).await;
    assert!(report.error.is_none());
    assert_eq!(report.bytes, total as u64);
    assert_eq!(out, payload);
    assert_eq!(
        chunks[0],
        threshold + 1,
        "initial handoff chunk must not exceed threshold + 1"
    );
    for (idx, &len) in chunks.iter().enumerate().skip(1) {
        assert!(
            len <= CHUNK,
            "post-switch chunk {idx} had {len} bytes > CHUNK ({CHUNK})"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_switch_initial_chunk_does_not_pin_oversized_backing_allocation() {
    let control = StreamControl::new(Default::default(), None, Default::default(), None);
    let threshold = 100usize;
    let max_first = threshold + 1;
    let total = threshold + CHUNK * 4 + 17;
    let payload: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
    let mut w = LimitedWriter::new(
        SwitchWriter::new_in_place_cursor(threshold, control.clone()),
        None,
        None,
    );
    w.write_all(&payload).unwrap();
    let (send, end) = oneshot::channel();
    let Ok(Serialized::Timed { body, .. }) = finish_handoff_controlled(
        w,
        control,
        timeouts(),
        Instant::now(),
        |switched, _w| switched,
        move |e| {
            let _ = send.send(e);
        },
    )
    .await
    else {
        panic!("expected timed stream");
    };
    let mut stream = body.into_data_stream();
    let mut chunks = Vec::new();
    while let Some(item) = stream.next().await {
        chunks.push(item.unwrap());
    }
    let report = ended(end).await;
    assert!(report.error.is_none());
    assert_eq!(report.bytes, total as u64);
    assert!(chunks.len() >= 2);

    // Keep all later chunks alive while checking that `first` owns an independent,
    // bounded backing allocation rather than pinning the oversized `Vec<u8>`.
    let first = chunks.remove(0);
    assert_eq!(first.len(), max_first);
    let first_mut = first.try_into_mut().expect(
        "initial handoff chunk must own its backing allocation independently of later chunks",
    );
    assert!(
        first_mut.capacity() <= max_first,
        "initial handoff chunk retained oversized backing capacity {} (max_first={max_first})",
        first_mut.capacity()
    );

    let mut reassembled = first_mut.to_vec();
    for piece in chunks {
        let len = piece.len();
        let piece_mut = piece
            .try_into_mut()
            .expect("overflow handoff chunk must own its backing allocation independently");
        assert!(
            piece_mut.capacity() <= CHUNK,
            "overflow chunk retained oversized backing capacity {} (CHUNK={CHUNK})",
            piece_mut.capacity()
        );
        assert_eq!(piece_mut.len(), len);
        reassembled.extend_from_slice(&piece_mut);
    }
    assert_eq!(reassembled, payload);
}
