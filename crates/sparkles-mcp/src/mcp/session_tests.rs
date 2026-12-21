use super::*;

#[test]
fn standalone_common_stream_replays_queued_notifications_without_last_event_id() {
    let mut cfg = SessionConfig::default();
    cfg.sse_retry = Some(Duration::from_secs(3));
    let (_handle, mut worker) =
        create_credited_session("s1".into(), cfg, 30.0, CancellationToken::new());
    // Emit a common notification before the first standalone GET opens.
    let notif = ServerJsonRpcMessage::notification(
        ServerNotification::ToolListChangedNotification(Default::default()),
    );
    worker.handle_server_message(notif).unwrap();

    let queue = worker.establish_common_channel().unwrap().into_queue();
    let mut events = Vec::new();
    {
        let mut q = queue.inner.lock();
        while let Some(ev) = q.items.pop_front() {
            events.push(String::from_utf8_lossy(&ev.bytes).into_owned());
        }
    }
    assert_eq!(
        events.len(),
        2,
        "expected priming + queued notification: {events:?}"
    );
    assert!(events[0].contains("id: 0"), "{events:?}");
    assert!(
        events[1].contains("notifications/tools/list_changed"),
        "{events:?}"
    );
}

#[test]
fn full_sse_queue_closes_without_blocking_and_teardown_discards_buffered_frames() {
    let queue = SharedSseQueue::new(2);
    let mk = |idx: usize| CreditedSseEvent {
        index: idx,
        bytes: Bytes::from_static(b"data: {}\n\n"),
        terminal: false,
        on_cancel: None,
    };
    assert!(queue.try_push(mk(0)));
    assert!(queue.try_push(mk(1)));
    // Third push overflows capacity: closes & discards immediately instead of blocking.
    assert!(!queue.try_push(mk(2)));
    assert!(queue.is_closed());
    assert!(queue.inner.lock().items.is_empty());

    let queue2 = SharedSseQueue::new(4);
    assert!(queue2.try_push(mk(0)));
    assert_eq!(queue2.inner.lock().items.len(), 1);
    queue2.close_and_discard();
    assert!(queue2.is_closed());
    assert!(queue2.inner.lock().items.is_empty());
}

fn drain_queue_strings(queue: &SharedSseQueue) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(ev) = queue.pop_one() {
        out.push(String::from_utf8_lossy(&ev.bytes).into_owned());
    }
    out
}

#[test]
fn stale_last_event_id_does_not_poison_common_or_disrupt_inflight_request() {
    let mut cfg = SessionConfig::default();
    cfg.channel_capacity = 2; // replay ring capacity = 3
    cfg.sse_retry = Some(Duration::from_secs(3));
    let (_handle, mut worker) =
        create_credited_session("s2".into(), cfg, 30.0, CancellationToken::new());

    // Push 4 common notifications (indices 1..=4); ring keeps [2, 3, 4], so index 0 is stale.
    for _ in 0..4 {
        let notif = ServerJsonRpcMessage::notification(
            ServerNotification::ToolListChangedNotification(Default::default()),
        );
        worker.handle_server_message(notif).unwrap();
    }
    assert!(worker.common.tx.is_closed());

    // Stale Last-Event-ID "0" must fail with InvalidEventId and leave `common.tx` CLOSED.
    let err = worker.resume("0".parse().unwrap()).err().unwrap();
    assert!(matches!(err, CreditedSessionError::InvalidEventId));
    assert!(
        worker.common.tx.is_closed(),
        "failed common resume must not install an open primary queue"
    );

    // Next standalone GET without Last-Event-ID must become primary (replaying [2, 3, 4]),
    // NOT a silent shadow stream!
    let primary = worker.establish_common_channel().unwrap();
    assert!(!worker.common.tx.is_closed());
    let replayed = drain_queue_strings(primary.queue.as_ref().unwrap());
    assert_eq!(
        replayed.len(),
        4,
        "expected priming + 3 retained notifications: {replayed:?}"
    );
    // Dropping `CreditedSseReceiver` without transferring to `CreditedSseBody` closes primary.
    drop(primary);
    assert!(
        worker.common.tx.is_closed(),
        "dropping abandoned CreditedSseReceiver must close primary queue"
    );

    // Now test an IN-FLIGHT request-wise stream: stale Last-Event-ID must NOT disrupt
    // the live stream, which still receives the eventual terminal response.
    let (http_id, live_rx) = worker.alloc_request_wise_channel();
    let req_id = RequestId::Number(42);
    let req = JsonRpcRequest {
        jsonrpc: Default::default(),
        id: req_id.clone(),
        request: ClientRequest::PingRequest(Default::default()),
    };
    worker.register_request(&req, Some(http_id));
    // Drain priming (index 0) and push 4 intermediate progress/cancel notifications so
    // index 0 rolls off the ring while the request is STILL in-flight.
    let _ = drain_queue_strings(live_rx.queue.as_ref().unwrap());
    for i in 1..=4usize {
        let ch = worker.tx_router.get_mut(&http_id).unwrap();
        let (idx, eid) = ch.channel.alloc_index();
        assert_eq!(idx, i);
        let ev = CreditedSseEvent {
            index: idx,
            bytes: Bytes::from(format!("data: {{\"n\":{i}}}\nid: {eid}\n\n")),
            terminal: false,
            on_cancel: None,
        };
        assert!(ch.channel.send_event(ev));
        // Drain live queue so it stays open and active.
        let _ = drain_queue_strings(live_rx.queue.as_ref().unwrap());
    }
    assert!(
        !worker
            .tx_router
            .get(&http_id)
            .unwrap()
            .channel
            .tx
            .is_closed()
    );

    // Stale resume at "0/<http_id>" must fail with InvalidEventId and leave `live_rx` open.
    let err = worker
        .resume(format!("0/{http_id}").parse().unwrap())
        .err()
        .unwrap();
    assert!(matches!(err, CreditedSessionError::InvalidEventId));
    assert!(
        !live_rx.queue.as_ref().unwrap().is_closed(),
        "failed request resume must not close active live stream"
    );

    // Delivering the terminal response still reaches `live_rx`.
    let resp = ServerJsonRpcMessage::response(rmcp::model::ServerResult::empty(()), req_id);
    worker.handle_server_message(resp).unwrap();
    let delivered = drain_queue_strings(live_rx.queue.as_ref().unwrap());
    assert_eq!(delivered.len(), 1, "{delivered:?}");
    assert!(delivered[0].contains("\"id\":42"), "{delivered:?}");
}

#[test]
fn sse_overflow_preserves_replay_and_recovers_terminal_response() {
    let mut cfg = SessionConfig::default();
    cfg.channel_capacity = 2; // live queue capacity = 2, replay ring capacity = 3
    cfg.sse_retry = Some(Duration::from_secs(3));
    let (_handle, mut worker) =
        create_credited_session("s3".into(), cfg, 30.0, CancellationToken::new());

    // Case 1: Exact overflow on the `(C + 1)`-th unread event (index 3 = terminal).
    let (http_id, live_rx) = worker.alloc_request_wise_channel();
    let req_id = RequestId::Number(7);
    let req = JsonRpcRequest {
        jsonrpc: Default::default(),
        id: req_id.clone(),
        request: ClientRequest::PingRequest(Default::default()),
    };
    worker.register_request(&req, Some(http_id));
    // Client reads priming (index 0), then stalls.
    let initial = drain_queue_strings(live_rx.queue.as_ref().unwrap());
    assert_eq!(initial.len(), 1);
    for i in 1..=2usize {
        let ch = worker.tx_router.get_mut(&http_id).unwrap();
        let (idx, eid) = ch.channel.alloc_index();
        assert_eq!(idx, i);
        assert!(ch.channel.send_event(CreditedSseEvent {
            index: idx,
            bytes: Bytes::from(format!("data: {{\"step\":{i}}}\nid: {eid}\n\n")),
            terminal: false,
            on_cancel: None,
        }));
    }
    // Terminal response (index 3) overflows the stalled 2-slot live queue and closes it.
    worker
        .handle_server_message(ServerJsonRpcMessage::response(
            rmcp::model::ServerResult::empty(()),
            req_id,
        ))
        .unwrap();
    assert!(live_rx.queue.as_ref().unwrap().is_closed());
    drop(live_rx);

    // Reconnect from "0/<http_id>": replay ring kept [1, 2, 3], zero gap!
    let (_, resumed) = worker
        .resume(format!("0/{http_id}").parse().unwrap())
        .expect("exact overflow must remain replayable from last read event");
    let events = drain_queue_strings(resumed.queue.as_ref().unwrap());
    assert_eq!(
        events.len(),
        3,
        "expected events 1, 2, and terminal 3: {events:?}"
    );
    assert!(events[2].contains("\"id\":7"), "{events:?}");
    drop(resumed);

    // Case 2: Heavy overflow (> C + 1 intermediate events roll off before terminal).
    let (http_id2, live_rx2) = worker.alloc_request_wise_channel();
    let req_id2 = RequestId::Number(8);
    let req2 = JsonRpcRequest {
        jsonrpc: Default::default(),
        id: req_id2.clone(),
        request: ClientRequest::PingRequest(Default::default()),
    };
    worker.register_request(&req2, Some(http_id2));
    let _ = drain_queue_strings(live_rx2.queue.as_ref().unwrap());
    for i in 1..=6usize {
        let ch = worker.tx_router.get_mut(&http_id2).unwrap();
        let (idx, eid) = ch.channel.alloc_index();
        let _ = ch.channel.send_event(CreditedSseEvent {
            index: idx,
            bytes: Bytes::from(format!("data: {{\"step\":{i}}}\nid: {eid}\n\n")),
            terminal: false,
            on_cancel: None,
        });
    }
    worker
        .handle_server_message(ServerJsonRpcMessage::response(
            rmcp::model::ServerResult::empty(()),
            req_id2,
        ))
        .unwrap();
    drop(live_rx2);

    // Even after intermediate notifications rolled off, resuming the completed request
    // from "0/<http_id2>" still delivers the retained terminal response!
    let (_, resumed2) = worker
        .resume(format!("0/{http_id2}").parse().unwrap())
        .expect("completed request terminal response must remain recoverable after gap");
    let events2 = drain_queue_strings(resumed2.queue.as_ref().unwrap());
    assert!(
        events2.iter().any(|e| e.contains("\"id\":8")),
        "expected terminal response for id 8 in {events2:?}"
    );
    // Bogus future index is still rejected with InvalidEventId.
    let err = worker
        .resume(format!("999/{http_id2}").parse().unwrap())
        .err()
        .unwrap();
    assert!(matches!(err, CreditedSessionError::InvalidEventId));
}

#[test]
fn duplicate_inflight_request_stream_returns_32600_without_breaking_original() {
    let mut cfg = SessionConfig::default();
    cfg.sse_retry = Some(Duration::from_secs(3));
    let (_handle, mut worker) =
        create_credited_session("s4".into(), cfg, 30.0, CancellationToken::new());

    let req_id = RequestId::Number(99);
    let (orig_http_id, orig_rx) = worker.alloc_request_wise_channel();
    let req = JsonRpcRequest {
        jsonrpc: Default::default(),
        id: req_id.clone(),
        request: ClientRequest::PingRequest(Default::default()),
    };
    worker.register_request(&req, Some(orig_http_id));
    assert!(worker.is_in_flight(&req_id));

    // Duplicate in-flight RequestId gets an immediate -32600 error stream.
    let (_dup_http_id, dup_rx) = worker.reject_duplicate_request_stream(req_id.clone());
    let dup_events = drain_queue_strings(dup_rx.queue.as_ref().unwrap());
    assert!(
        dup_events
            .iter()
            .any(|e| e.contains("-32600") && e.contains("duplicate in-flight request id")),
        "expected -32600 duplicate rejection: {dup_events:?}"
    );

    // Original request channel stays intact and still receives its response.
    worker
        .handle_server_message(ServerJsonRpcMessage::response(
            rmcp::model::ServerResult::empty(()),
            req_id,
        ))
        .unwrap();
    let orig_events = drain_queue_strings(orig_rx.queue.as_ref().unwrap());
    assert!(
        orig_events.iter().any(|e| e.contains("\"id\":99")),
        "expected original response for id 99: {orig_events:?}"
    );
}

#[test]
fn replacement_sse_queues_stay_aligned_with_replay_ring_on_overflow() {
    let mut cfg = SessionConfig::default();
    cfg.channel_capacity = 2; // live queue capacity = 2, replay ring capacity = 3
    cfg.sse_retry = Some(Duration::from_secs(3));
    let (_handle, mut worker) =
        create_credited_session("s5".into(), cfg, 30.0, CancellationToken::new());

    // Case 1: Common stream replacement after a full ring [1, 2, 3].
    let notif = || {
        ServerJsonRpcMessage::notification(ServerNotification::ToolListChangedNotification(
            Default::default(),
        ))
    };
    for _ in 0..3 {
        worker.handle_server_message(notif()).unwrap();
    }
    let primary = worker.establish_common_channel().unwrap();
    let initial = drain_queue_strings(primary.queue.as_ref().unwrap());
    assert_eq!(
        initial.len(),
        4,
        "expected priming + backlog [1, 2, 3]: {initial:?}"
    );
    // Client read through index 3 and now stalls. Indices 4 & 5 fill the 2-slot live
    // queue; index 6 overflows and closes it while ring retains [4, 5, 6].
    worker.handle_server_message(notif()).unwrap();
    assert!(!primary.queue.as_ref().unwrap().is_closed());
    worker.handle_server_message(notif()).unwrap();
    assert!(!primary.queue.as_ref().unwrap().is_closed());
    worker.handle_server_message(notif()).unwrap();
    assert!(
        primary.queue.as_ref().unwrap().is_closed(),
        "replacement common queue must overflow at channel_capacity + 1 unread events"
    );
    drop(primary);

    let (_, resumed) = worker
        .resume("3".parse().unwrap())
        .expect("common overflow after replacement must stay replayable from index 3");
    let replayed = drain_queue_strings(resumed.queue.as_ref().unwrap());
    assert_eq!(replayed.len(), 3, "expected [4, 5, 6]: {replayed:?}");
    assert!(replayed[0].contains("id: 4\n"), "{replayed:?}");
    assert!(replayed[2].contains("id: 6\n"), "{replayed:?}");

    // Second overflow after a `resume("3")` replacement must also remain gap-free.
    worker.handle_server_message(notif()).unwrap();
    worker.handle_server_message(notif()).unwrap();
    assert!(!resumed.queue.as_ref().unwrap().is_closed());
    worker.handle_server_message(notif()).unwrap();
    assert!(resumed.queue.as_ref().unwrap().is_closed());
    drop(resumed);

    let (_, resumed2) = worker
        .resume("6".parse().unwrap())
        .expect("common overflow after resume must stay replayable from index 6");
    let replayed2 = drain_queue_strings(resumed2.queue.as_ref().unwrap());
    assert_eq!(replayed2.len(), 3, "expected [7, 8, 9]: {replayed2:?}");
    assert!(replayed2[0].contains("id: 7\n"), "{replayed2:?}");
    assert!(replayed2[2].contains("id: 9\n"), "{replayed2:?}");
    drop(resumed2);

    // Case 2: In-flight request stream overflow after a successful resume.
    let (http_id, live_rx) = worker.alloc_request_wise_channel();
    let req_id = RequestId::Number(17);
    let req = JsonRpcRequest {
        jsonrpc: Default::default(),
        id: req_id.clone(),
        request: ClientRequest::PingRequest(Default::default()),
    };
    worker.register_request(&req, Some(http_id));
    let _ = drain_queue_strings(live_rx.queue.as_ref().unwrap()); // priming index 0
    for step in 1..=3usize {
        let ch = worker.tx_router.get_mut(&http_id).unwrap();
        let (idx, eid) = ch.channel.alloc_index();
        assert_eq!(idx, step);
        let pushed = ch.channel.send_event(CreditedSseEvent {
            index: idx,
            bytes: Bytes::from(format!("data: {{\"step\":{step}}}\nid: {eid}\n\n")),
            terminal: false,
            on_cancel: None,
        });
        assert_eq!(pushed, step < 3);
    }
    assert!(live_rx.queue.as_ref().unwrap().is_closed());
    drop(live_rx);

    let (_, req_resumed) = worker
        .resume(format!("0/{http_id}").parse().unwrap())
        .expect("in-flight request resume from 0 must succeed");
    let got = drain_queue_strings(req_resumed.queue.as_ref().unwrap());
    assert_eq!(got.len(), 3, "expected [1, 2, 3]: {got:?}");
    assert!(got[2].contains(&format!("id: 3/{http_id}\n")), "{got:?}");

    // Client stalls at index 3 while request stays in-flight; 4 & 5 queue, 6 overflows.
    for step in 4..=6usize {
        let ch = worker.tx_router.get_mut(&http_id).unwrap();
        let (idx, eid) = ch.channel.alloc_index();
        assert_eq!(idx, step);
        let pushed = ch.channel.send_event(CreditedSseEvent {
            index: idx,
            bytes: Bytes::from(format!("data: {{\"step\":{step}}}\nid: {eid}\n\n")),
            terminal: false,
            on_cancel: None,
        });
        assert_eq!(
            pushed,
            step < 6,
            "resumed in-flight request queue must overflow on step 6"
        );
    }
    assert!(req_resumed.queue.as_ref().unwrap().is_closed());
    drop(req_resumed);

    let (_, req_resumed2) = worker
        .resume(format!("3/{http_id}").parse().unwrap())
        .expect("in-flight request overflow after resume must stay replayable from index 3");
    let got2 = drain_queue_strings(req_resumed2.queue.as_ref().unwrap());
    assert_eq!(got2.len(), 3, "expected [4, 5, 6]: {got2:?}");
    assert!(got2[0].contains(&format!("id: 4/{http_id}\n")), "{got2:?}");
    assert!(got2[2].contains(&format!("id: 6/{http_id}\n")), "{got2:?}");
    drop(req_resumed2);
}

#[test]
fn replacement_sse_preserves_replay_when_live_events_arrive_before_or_mid_read() {
    let mut cfg = SessionConfig::default();
    cfg.channel_capacity = 2; // live queue capacity = 2, replay ring capacity = 3
    cfg.sse_retry = Some(Duration::from_secs(3));
    let (_handle, mut worker) =
        create_credited_session("s6".into(), cfg, 30.0, CancellationToken::new());

    let notif = || {
        ServerJsonRpcMessage::notification(ServerNotification::ToolListChangedNotification(
            Default::default(),
        ))
    };

    // --- Case 1a: Common stream, live event arrives BEFORE the first replay read ---
    // Fill ring with [4, 5, 6] by pushing 6 notifications while primary is closed.
    for _ in 0..6 {
        worker.handle_server_message(notif()).unwrap();
    }
    let (_, resumed_before_read) = worker
        .resume("3".parse().unwrap())
        .expect("resume from 3 with ring [4, 5, 6] must succeed");
    let q = resumed_before_read.queue.as_ref().unwrap();
    // Live event 7 arrives before the body is first polled (ring evicts 4 -> [5, 6, 7]):
    // must NOT discard [4, 5, 6] or prematurely close the replacement!
    worker.handle_server_message(notif()).unwrap();
    assert!(
        !q.is_closed(),
        "first live event before replay read must be admitted without closing replacement"
    );
    // Live event 8 (ring [6, 7, 8]): still fits within live capacity 2.
    worker.handle_server_message(notif()).unwrap();
    assert!(!q.is_closed());
    // Live event 9 (ring [7, 8, 9]): overflows live capacity 2 -> closes queue, discards
    // live [7, 8] + 9, and KEEPS unread replay prefix [4, 5, 6] deliverable before EOF!
    worker.handle_server_message(notif()).unwrap();
    assert!(q.is_closed());
    let delivered = drain_queue_strings(q);
    assert_eq!(
        delivered.len(),
        3,
        "unread replay prefix [4, 5, 6] must remain deliverable on live overflow: {delivered:?}"
    );
    assert!(delivered[0].contains("id: 4\n"), "{delivered:?}");
    assert!(delivered[2].contains("id: 6\n"), "{delivered:?}");
    drop(resumed_before_read);

    // Client advanced to 6; reconnecting from 6 replays [7, 8, 9] with zero gap!
    let (_, resumed_mid_read) = worker
        .resume("6".parse().unwrap())
        .expect("reconnect from 6 after replay-prefix delivery must succeed");
    let q_mid = resumed_mid_read.queue.as_ref().unwrap();

    // --- Case 1b: Common stream, live traffic arrives MIDWAY through replay backlog ---
    // Read only event 7 (leaving [8, 9] unread in the replay prefix).
    let ev7 = String::from_utf8_lossy(&q_mid.pop_one().unwrap().bytes).into_owned();
    assert!(ev7.contains("id: 7\n"), "{ev7:?}");
    // Emit live 10 and 11 (admitted), then 12 (overflows live capacity 2).
    worker.handle_server_message(notif()).unwrap(); // 10
    assert!(!q_mid.is_closed());
    worker.handle_server_message(notif()).unwrap(); // 11
    assert!(!q_mid.is_closed());
    worker.handle_server_message(notif()).unwrap(); // 12 -> overflow
    assert!(q_mid.is_closed());
    // Remaining replay prefix [8, 9] is still delivered cleanly before EOF.
    let rest = drain_queue_strings(q_mid);
    assert_eq!(rest.len(), 2, "expected remaining replay [8, 9]: {rest:?}");
    assert!(rest[0].contains("id: 8\n"), "{rest:?}");
    assert!(rest[1].contains("id: 9\n"), "{rest:?}");
    drop(resumed_mid_read);

    // Reconnect from 9 -> replays [10, 11, 12] gap-free!
    // Also verify non-overflowing live arrival before first read delivers [10, 11, 12, 13].
    let (_, resumed_seamless) = worker
        .resume("9".parse().unwrap())
        .expect("reconnect from 9 must succeed");
    worker.handle_server_message(notif()).unwrap(); // 13 (live, non-overflowing)
    assert!(!resumed_seamless.queue.as_ref().unwrap().is_closed());
    let seamless = drain_queue_strings(resumed_seamless.queue.as_ref().unwrap());
    assert_eq!(seamless.len(), 4, "expected [10, 11, 12, 13]: {seamless:?}");
    assert!(seamless[0].contains("id: 10\n"), "{seamless:?}");
    assert!(seamless[3].contains("id: 13\n"), "{seamless:?}");
    drop(resumed_seamless);

    // --- Case 2a: In-flight request stream, live traffic BEFORE first replay read ---
    let (http_id, live_rx) = worker.alloc_request_wise_channel();
    let req_id = RequestId::Number(88);
    let req = JsonRpcRequest {
        jsonrpc: Default::default(),
        id: req_id.clone(),
        request: ClientRequest::PingRequest(Default::default()),
    };
    worker.register_request(&req, Some(http_id));
    let _ = drain_queue_strings(live_rx.queue.as_ref().unwrap()); // priming 0
    for step in 1..=3usize {
        let ch = worker.tx_router.get_mut(&http_id).unwrap();
        let (idx, eid) = ch.channel.alloc_index();
        assert_eq!(idx, step);
        let pushed = ch.channel.send_event(CreditedSseEvent {
            index: idx,
            bytes: Bytes::from(format!("data: {{\"step\":{step}}}\nid: {eid}\n\n")),
            terminal: false,
            on_cancel: None,
        });
        assert_eq!(pushed, step < 3);
    }
    drop(live_rx);

    let (_, req_before_read) = worker
        .resume(format!("0/{http_id}").parse().unwrap())
        .expect("in-flight resume from 0 with [1, 2, 3] must succeed");
    let rq = req_before_read.queue.as_ref().unwrap();
    // Before first replay read, emit live 4, 5 (admitted), then 6 (overflows live cap 2).
    for step in 4..=6usize {
        let ch = worker.tx_router.get_mut(&http_id).unwrap();
        let (idx, eid) = ch.channel.alloc_index();
        assert_eq!(idx, step);
        let pushed = ch.channel.send_event(CreditedSseEvent {
            index: idx,
            bytes: Bytes::from(format!("data: {{\"step\":{step}}}\nid: {eid}\n\n")),
            terminal: false,
            on_cancel: None,
        });
        assert_eq!(pushed, step < 6);
    }
    assert!(rq.is_closed());
    let req_delivered = drain_queue_strings(rq);
    assert_eq!(
        req_delivered.len(),
        3,
        "in-flight unread replay [1, 2, 3] must survive live overflow: {req_delivered:?}"
    );
    assert!(
        req_delivered[0].contains(&format!("id: 1/{http_id}\n")),
        "{req_delivered:?}"
    );
    assert!(
        req_delivered[2].contains(&format!("id: 3/{http_id}\n")),
        "{req_delivered:?}"
    );
    drop(req_before_read);

    // --- Case 2b: In-flight request stream, live traffic MIDWAY through replay ---
    let (_, req_mid_read) = worker
        .resume(format!("3/{http_id}").parse().unwrap())
        .expect("in-flight reconnect from 3 must succeed");
    let rq_mid = req_mid_read.queue.as_ref().unwrap();
    // Client reads event 4 (leaving replay [5, 6] unread).
    let ev4 = String::from_utf8_lossy(&rq_mid.pop_one().unwrap().bytes).into_owned();
    assert!(ev4.contains(&format!("id: 4/{http_id}\n")), "{ev4:?}");
    // Emit live 7, 8 (admitted), then terminal response 9 (overflows live capacity 2).
    for step in 7..=8usize {
        let ch = worker.tx_router.get_mut(&http_id).unwrap();
        let (idx, eid) = ch.channel.alloc_index();
        assert_eq!(idx, step);
        assert!(ch.channel.send_event(CreditedSseEvent {
            index: idx,
            bytes: Bytes::from(format!("data: {{\"step\":{step}}}\nid: {eid}\n\n")),
            terminal: false,
            on_cancel: None,
        }));
    }
    assert!(!rq_mid.is_closed());
    worker
        .handle_server_message(ServerJsonRpcMessage::response(
            rmcp::model::ServerResult::empty(()),
            req_id,
        ))
        .unwrap();
    assert!(rq_mid.is_closed());
    let mid_rest = drain_queue_strings(rq_mid);
    assert_eq!(
        mid_rest.len(),
        2,
        "remaining replay [5, 6] must still deliver before EOF: {mid_rest:?}"
    );
    assert!(
        mid_rest[0].contains(&format!("id: 5/{http_id}\n")),
        "{mid_rest:?}"
    );
    assert!(
        mid_rest[1].contains(&format!("id: 6/{http_id}\n")),
        "{mid_rest:?}"
    );
    drop(req_mid_read);

    // Final reconnect from 6 recovers [7, 8, terminal 9] gap-free!
    let (_, req_final) = worker
        .resume(format!("6/{http_id}").parse().unwrap())
        .expect("final reconnect from 6 must recover [7, 8, terminal 9]");
    let final_events = drain_queue_strings(req_final.queue.as_ref().unwrap());
    assert_eq!(
        final_events.len(),
        3,
        "expected [7, 8, terminal 9]: {final_events:?}"
    );
    assert!(
        final_events[0].contains(&format!("id: 7/{http_id}\n")),
        "{final_events:?}"
    );
    assert!(final_events[2].contains("\"id\":88"), "{final_events:?}");
    drop(req_final);
}

#[tokio::test]
async fn superseded_common_sse_discards_unread_replay_before_and_after_session_delete() {
    use http_body_util::BodyExt;

    let mut cfg = SessionConfig::default();
    cfg.channel_capacity = 2; // live queue capacity = 2, replay ring capacity = 3
    cfg.sse_retry = Some(Duration::from_secs(3));
    let shutdown = CancellationToken::new();
    let (_handle, mut worker) =
        create_credited_session("s7".into(), cfg.clone(), 30.0, shutdown.clone());

    let notif = || {
        ServerJsonRpcMessage::notification(ServerNotification::ToolListChangedNotification(
            Default::default(),
        ))
    };

    // Populate replay ring with [4, 5, 6] while initial primary is closed.
    for _ in 0..6 {
        worker.handle_server_message(notif()).unwrap();
    }
    // Open common stream #1 from 3 -> preloads replay prefix [4, 5, 6].
    let (_, rx1) = worker
        .resume("3".parse().unwrap())
        .expect("resume from 3 must preload [4, 5, 6]");
    let mut body1 = CreditedSseBody::new(rx1, None, shutdown.clone());

    // Trigger live overflow (7, 8 admitted; 9 overflows) while body1 stays unread:
    // body1's queue closes with its replay prefix [4, 5, 6] still buffered.
    for _ in 0..3 {
        worker.handle_server_message(notif()).unwrap();
    }
    assert!(worker.common.tx.is_closed());

    // An invalid `Last-Event-ID` replacement attempt must be rejected without
    // discarding body1's still-draining replay prefix.
    assert!(matches!(
        worker.resume("99".parse().unwrap()),
        Err(CreditedSessionError::InvalidEventId)
    ));

    // Now supersede the closed primary with a new standalone GET while body1 is still
    // alive and unread. The superseded queue must be discarded immediately so body1
    // yields EOF with zero frames.
    let rx2 = worker
        .establish_common_channel()
        .expect("replacement standalone GET must succeed");
    let mut body2 = CreditedSseBody::new(rx2, None, shutdown.clone());
    assert!(
        body1.frame().await.is_none(),
        "superseded common SSE body must discard unread replay prefix and return EOF"
    );

    // Delete/expire the session while body2 is still alive and unread (with priming +
    // [7, 8, 9] buffered). Both body1 and body2 must emit nothing after teardown.
    drop(worker);
    assert!(
        body1.frame().await.is_none(),
        "superseded body must stay closed after session deletion"
    );
    assert!(
        body2.frame().await.is_none(),
        "active replacement body must discard unread replay on session deletion"
    );

    // Also verify direct session deletion while an unreplaced overflowed common stream
    // is still holding its unread replay prefix discards that prefix immediately.
    let (_handle2, mut worker2) = create_credited_session("s8".into(), cfg, 30.0, shutdown.clone());
    for _ in 0..6 {
        worker2.handle_server_message(notif()).unwrap();
    }
    let (_, rx3) = worker2.resume("3".parse().unwrap()).unwrap();
    let mut body3 = CreditedSseBody::new(rx3, None, shutdown);
    for _ in 0..3 {
        worker2.handle_server_message(notif()).unwrap();
    }
    assert!(worker2.common.tx.is_closed());
    drop(worker2);
    assert!(
        body3.frame().await.is_none(),
        "overflowed common SSE body must not emit unread replay after session deletion"
    );
}
