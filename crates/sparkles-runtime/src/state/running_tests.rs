use super::*;

fn query(id: &str) -> Arc<Query> {
    Arc::new(Query {
        id: id.into(),
        principal: "user:bob".into(),
        registration: id.into(),
        access_id: "bob".into(),
        dataset: "wiki".into(),
        branch: "main".into(),
        started_at: chrono::Utc::now(),
        started: Instant::now(),
        cancel: Default::default(),
        timeout: None,
        memory_limit: None,
        metadata: OnceLock::new(),
        telemetry: Default::default(),
        watch: None,
    })
}

/// A registered query that reports to the progress it returns.
fn registered(registry: &Arc<RunningQueries>, id: &str) -> (Registration, Arc<Progress>) {
    let progress = Progress::new();
    let watch = Watch::new(&Principal::local(), "wiki", progress.clone());
    let mut query = query(id);
    let entry = Arc::get_mut(&mut query).unwrap();
    entry.watch = Some(watch);
    let cancel = entry.cancel.clone();
    let key = (query.access_id.clone(), query.id.clone());
    registry.entries.lock().insert(key.clone(), query.clone());
    let registration = Registration {
        registry: registry.clone(),
        key,
        watched: Some(Arc::downgrade(&query)),
        abort: None,
        rewrite: None,
        waiting: false,
        disconnect: CancelOnDrop(cancel),
    };
    (registration, progress)
}

/// What a producer that finds its reader gone sees and reports.
struct Producer {
    cancel: Arc<AtomicBool>,
    progress: Arc<Progress>,
}

impl Drop for Producer {
    fn drop(&mut self) {
        assert!(self.cancel.load(Ordering::Relaxed));
        assert_eq!(self.progress.snapshot().outcome, Some(Outcome::Cancelled));
        self.progress.conclude(Outcome::Error);
    }
}

#[test]
fn a_client_that_leaves_before_the_answer_cancels_its_query_first() {
    let registry = Arc::new(RunningQueries::default());
    let (mut registration, progress) = registered(&registry, "early");
    let producer = Producer {
        cancel: registration.disconnect.0.clone(),
        progress: progress.clone(),
    };
    let mut request = Box::pin(registration.waiting(async move {
        let _producer = producer;
        std::future::pending::<()>().await;
    }));
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(request.as_mut().poll(&mut context).is_pending());
    assert_eq!(progress.snapshot().outcome, None);
    drop(request);
    drop(registration);
    // neither the producer nor anything after it changed the published end
    progress.conclude(Outcome::Ok);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Cancelled));
    assert!(registry.entries.lock().is_empty());
    assert_eq!(ids(&registry.ended.lock()), ["early"]);
}

#[test]
fn a_client_that_leaves_an_unread_answer_cancels_its_query_first() {
    let registry = Arc::new(RunningQueries::default());
    let (mut registration, progress) = registered(&registry, "unread");
    let producer = Producer {
        cancel: registration.disconnect.0.clone(),
        progress: progress.clone(),
    };
    // the cursor has ended, and its answer waits for the client
    progress.conclude(Outcome::Ok);
    registration.answering();
    drop(registration);
    drop(producer);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Cancelled));
    assert_eq!(ids(&registry.ended.lock()), ["unread"]);

    // a failure that came first stays the outcome
    let (mut registration, progress) = registered(&registry, "late");
    progress.conclude(Outcome::Budget);
    registration.answering();
    drop(registration);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Budget));
}

#[test]
fn an_answer_that_was_read_keeps_the_outcome_of_its_query() {
    let registry = Arc::new(RunningQueries::default());
    for (id, failure, outcome) in [
        ("read", None, Outcome::Ok),
        ("stalled", Some(Outcome::Timeout), Outcome::Timeout),
    ] {
        let (mut registration, progress) = registered(&registry, id);
        progress.conclude(Outcome::Ok);
        registration.answering();
        registration.answered(failure);
        drop(registration);
        progress.conclude(Outcome::Error);
        assert_eq!(progress.snapshot().outcome, Some(outcome), "{id}");
    }
    // one that never came to a plan failed, unless it was cancelled
    let (registration, progress) = registered(&registry, "broken");
    drop(registration);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Error));
    let (registration, progress) = registered(&registry, "stopped");
    registration.disconnect.0.store(true, Ordering::Relaxed);
    drop(registration);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Cancelled));
}

#[test]
fn an_aborted_transfer_ends_its_query_while_its_body_is_held() {
    for late in [false, true] {
        let registry = Arc::new(RunningQueries::default());
        let (mut held, progress) = registered(&registry, "stalled");
        let query = held.watched.as_ref().unwrap().upgrade().unwrap();
        let ended = query.watch.as_ref().unwrap().ended();
        progress.conclude(Outcome::Ok);
        let abort = StreamAbort::default();
        if late {
            abort.fire(Outcome::Timeout);
        }
        held.end_on(&abort);
        held.answering();
        assert_eq!(*ended.borrow(), late);
        abort.fire(Outcome::Timeout);
        assert!(*ended.borrow());
        assert!(registry.entries.lock().is_empty());
        assert_eq!(ids(&registry.ended.lock()), ["stalled"]);

        // the body goes later, and leaves a new query with the same ID alone
        let (next, _) = registered(&registry, "stalled");
        drop(held);
        assert_eq!(progress.snapshot().outcome, Some(Outcome::Timeout));
        assert_eq!(registry.entries.lock().len(), 1);
        assert_eq!(ids(&registry.ended.lock()), ["stalled"]);
        drop(next);
        assert!(registry.entries.lock().is_empty());
    }
    // the end of a body that was dropped first stays
    let registry = Arc::new(RunningQueries::default());
    let (mut left, progress) = registered(&registry, "left");
    let abort = StreamAbort::default();
    left.end_on(&abort);
    left.answering();
    drop(left);
    abort.fire(Outcome::Timeout);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Cancelled));
    assert_eq!(ids(&registry.ended.lock()), ["left"]);
}

#[test]
fn a_held_body_does_not_keep_an_evicted_query() {
    for aborted in [true, false] {
        let registry = Arc::new(RunningQueries::default());
        let (mut held, progress) = registered(&registry, "stalled");
        let query = held.watched.clone().unwrap();
        let profile = Arc::downgrade(&progress);
        drop(progress);
        let abort = StreamAbort::default();
        held.end_on(&abort);
        held.answering();
        // either the body or the signal outlives the end
        let held = if aborted {
            abort.fire(Outcome::Timeout);
            Some(held)
        } else {
            drop(held);
            None
        };
        assert_eq!(ids(&registry.ended.lock()), ["stalled"]);
        assert!(query.upgrade().is_some());

        let gone = registry
            .ended
            .lock()
            .keep(self::query("big"), MAX_ENDED_BYTES);
        assert_eq!(gone.len(), 1);
        drop(gone);
        assert!(query.upgrade().is_none());
        assert!(profile.upgrade().is_none());
        drop(held);
        abort.fire(Outcome::Timeout);
        assert_eq!(ids(&registry.ended.lock()), ["big"]);
    }
}

#[test]
fn a_body_dropped_during_its_abort_keeps_the_cause() {
    // while the abort is announced
    let registry = Arc::new(RunningQueries::default());
    let (mut held, progress) = registered(&registry, "announced");
    progress.conclude(Outcome::Ok);
    let abort = StreamAbort::default();
    held.end_on(&abort);
    held.answering();
    let (end, during) = (progress.clone(), Arc::new(Mutex::new(None)));
    let seen = during.clone();
    abort.bind_admission(move || {
        drop(held);
        *seen.lock() = end.snapshot().outcome;
    });
    abort.fire(Outcome::Timeout);
    assert_eq!(*during.lock(), Some(Outcome::Timeout));
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Timeout));
    assert_eq!(ids(&registry.ended.lock()), ["announced"]);

    // and once it is decided, before it is announced
    let (mut held, progress) = registered(&registry, "decided");
    progress.conclude(Outcome::Ok);
    let abort = StreamAbort::default();
    held.end_on(&abort);
    held.answering();
    // the cause is there as soon as the failure is
    assert!(abort.latch_failure(Outcome::Timeout, Outcome::Cancelled));
    drop(held);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Timeout));
    abort.fire(Outcome::Cancelled);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Timeout));
    assert_eq!(ids(&registry.ended.lock()), ["announced", "decided"]);
}

/// A producer finds the cancellation flag of an aborted transfer and reports a
/// cancelled query, at any moment while the timeout is made its end.
#[test]
fn a_producer_does_not_replace_the_cause_of_an_abort() {
    // between the failure that the body reports and its drop
    let registry = Arc::new(RunningQueries::default());
    let (mut held, progress) = registered(&registry, "polled");
    held.answering();
    held.answered(Some(Outcome::Timeout));
    progress.conclude(Outcome::Cancelled);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Timeout));
    drop(held);
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Timeout));

    // while the signal or the drop of the body ends the query
    for round in 0..500 {
        let (mut held, progress) = registered(&registry, "raced");
        let abort = StreamAbort::default();
        held.end_on(&abort);
        held.answering();
        let (started, stop) = (AtomicBool::new(false), AtomicBool::new(false));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    progress.conclude(Outcome::Cancelled);
                    started.store(true, Ordering::Relaxed);
                }
            });
            while !started.load(Ordering::Relaxed) {
                std::thread::yield_now();
            }
            if round % 2 == 0 {
                abort.fire(Outcome::Timeout);
            } else {
                abort.latch_failure(Outcome::Timeout, Outcome::Cancelled);
            }
            drop(held);
            stop.store(true, Ordering::Relaxed);
        });
        assert_eq!(progress.snapshot().outcome, Some(Outcome::Timeout));
    }
}

/// A registered query whose answer a layer rewrites.
fn rewritten(registry: &Arc<RunningQueries>, id: &str) -> (Rewrite, Registration, Arc<Progress>) {
    let (mut registration, progress) = registered(registry, id);
    let rewrite = Rewrite::default();
    assert!(rewrite.0.lock().follow(Followed {
        registry: registry.clone(),
        key: registration.key.clone(),
        query: registration.watched.clone().unwrap(),
        cancel: registration.disconnect.0.clone(),
    }));
    registration.rewrite = Some(rewrite.0.clone());
    progress.conclude(Outcome::Ok);
    registration.answering();
    (rewrite, registration, progress)
}

#[test]
fn a_rewritten_answer_ends_its_query_as_the_rewrite_ends() {
    let registry = Arc::new(RunningQueries::default());
    for (id, failure, outcome) in [
        ("written", None, Outcome::Ok),
        ("large", Some(Outcome::Budget), Outcome::Budget),
    ] {
        let (rewrite, mut body, progress) = rewritten(&registry, id);
        body.answered(None);
        drop(body);
        // the query is still active, and nobody cancelled it
        assert_eq!(registry.entries.lock().len(), 1, "{id}");
        assert!(!rewrite.cancel().unwrap().load(Ordering::Relaxed), "{id}");
        rewrite.answered(failure);
        drop(rewrite);
        assert!(registry.entries.lock().is_empty(), "{id}");
        assert_eq!(progress.snapshot().outcome, Some(outcome), "{id}");
    }
    // one that fails while it reads the answer cancels the producer after the end
    let (rewrite, body, progress) = rewritten(&registry, "unread");
    let cancel = rewrite.cancel().unwrap();
    rewrite.answered(Some(Outcome::Budget));
    assert!(!cancel.load(Ordering::Relaxed));
    drop(body);
    assert!(cancel.load(Ordering::Relaxed));
    assert_eq!(progress.snapshot().outcome, Some(Outcome::Budget));
    assert_eq!(ids(&registry.ended.lock()), ["written", "large", "unread"]);
}

#[test]
fn a_client_that_leaves_during_a_rewrite_cancels_its_query() {
    let registry = Arc::new(RunningQueries::default());
    for read in [false, true] {
        let (rewrite, mut body, progress) = rewritten(&registry, "left");
        let cancel = rewrite.cancel().unwrap();
        if read {
            body.answered(None);
        }
        drop(body);
        assert_eq!(registry.entries.lock().is_empty(), !read);
        drop(rewrite);
        assert!(cancel.load(Ordering::Relaxed));
        assert!(registry.entries.lock().is_empty());
        assert_eq!(progress.snapshot().outcome, Some(Outcome::Cancelled));
    }
}

#[test]
fn an_answer_that_is_not_rewritten_ends_its_query_with_its_body() {
    let registry = Arc::new(RunningQueries::default());
    // the body is dropped before and after the layer lets go of it
    for before in [true, false] {
        let (rewrite, mut body, progress) = rewritten(&registry, "plain");
        body.answered(None);
        if before {
            drop(body);
            rewrite.release();
        } else {
            rewrite.release();
            assert_eq!(registry.entries.lock().len(), 1);
            drop(rewrite);
            assert_eq!(registry.entries.lock().len(), 1);
            drop(body);
        }
        assert!(registry.entries.lock().is_empty());
        assert_eq!(progress.snapshot().outcome, Some(Outcome::Ok));
    }
}

#[test]
fn an_ended_query_keeps_the_figures_of_its_end() {
    let registry = Arc::new(RunningQueries::default());
    let (registration, _) = registered(&registry, "gone");
    let query = registration.watched.as_ref().unwrap().upgrade().unwrap();
    let telemetry = query.telemetry.clone();
    telemetry.set_phase(QueryPhase::Sorting);
    telemetry.set_rows_emitted(3);
    telemetry.set_memory_bytes(4096);
    let running = Figures {
        phase: QueryPhase::Sorting,
        rows_emitted: 3,
        memory_bytes: 4096,
    };
    assert_eq!(query.figures(), running);
    drop(registration);
    // the producer unwinds after the end
    telemetry.set_phase(QueryPhase::Streaming);
    telemetry.set_rows_emitted(5);
    telemetry.set_memory_bytes(8192);
    assert_eq!(ids(&registry.ended.lock()), ["gone"]);
    let ended = Figures {
        memory_bytes: 0,
        ..running
    };
    assert_eq!(query.figures(), ended);
}

fn ids(ended: &Ended) -> Vec<&str> {
    ended.queries.iter().map(|k| k.query.id.as_str()).collect()
}

#[test]
fn ended_queries_are_bounded_by_their_bytes() {
    let mut ended = Ended::default();
    let part = MAX_ENDED_BYTES / 4;
    for id in ["a", "b", "c", "d"] {
        assert!(ended.keep(query(id), part).is_empty());
    }
    assert_eq!(ended.bytes, MAX_ENDED_BYTES);
    // the oldest go until the new one fits
    let gone = ended.keep(query("e"), part + 1);
    assert_eq!(gone.len(), 2);
    assert_eq!(ids(&ended), ["c", "d", "e"]);
    assert_eq!(ended.bytes, 3 * part + 1);
    // one over the whole bound is not kept, and the others stay
    assert_eq!(ended.keep(query("f"), MAX_ENDED_BYTES + 1).len(), 1);
    assert_eq!(ids(&ended), ["c", "d", "e"]);
    // one that takes it all leaves nothing else
    assert_eq!(ended.keep(query("g"), MAX_ENDED_BYTES).len(), 3);
    assert_eq!(ids(&ended), ["g"]);
    assert_eq!(ended.bytes, MAX_ENDED_BYTES);
}

#[test]
fn ended_queries_are_bounded_by_their_number_and_age() {
    let mut ended = Ended::default();
    for n in 0..MAX_ENDED + 3 {
        ended.keep(query(&n.to_string()), 10);
    }
    assert_eq!(ended.queries.len(), MAX_ENDED);
    assert_eq!(ended.bytes, 10 * MAX_ENDED as u64);
    assert_eq!(ended.queries[0].query.id, "3");
    if let Some(past) = Instant::now().checked_sub(KEEP_ENDED) {
        ended.queries[0].at = past;
        assert_eq!(ended.forget().len(), 1);
        assert_eq!(ended.bytes, 10 * (MAX_ENDED as u64 - 1));
    }
}
